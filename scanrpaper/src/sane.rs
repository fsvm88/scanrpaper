// SPDX-License-Identifier: GPL-3.0-only

//! Blocking SANE access via `libsane`. Every method here does a blocking
//! C-library call and must only be run on a blocking-friendly thread (e.g.
//! `tokio::task::spawn_blocking`), never on the UI/executor thread directly.
//!
//! [`SaneContext`] holds a single `Sane` instance for the whole app
//! lifetime — see ADR 0004. The escl backend crashes if `sane_init`/
//! `sane_exit` (which `libsane-rs` ties to `Sane::init`/`Drop`) runs more
//! than once per process, so we must not create-and-drop a fresh `Sane` per
//! operation the way a naive per-call design would.

use std::ffi::CString;
use std::sync::Mutex;

use image::{DynamicImage, GrayImage, RgbImage};
use libsane::options::DeviceOptionConstraint;
use libsane::scan::{DecodedImage, DecodedImageFormat, FrameDecoder};
use libsane::{ControlInfo, DeviceHandle, Fixed, NoAuth, Sane, SaneString, Value, WithSane};

/// Everything that can go wrong talking to SANE. `libsane::Error` itself
/// wraps a real `Status` enum (`DeviceBusy`/`CoverOpen`/`Jammed`/`NoDocs`/
/// `AccessDenied`/...) — genuinely useful to match on for a friendlier UI
/// message someday (e.g. "please close the scanner lid") — so it's kept
/// as its own transparent variant rather than flattened into a string.
/// The remaining variants are scanrpaper's own option-lookup/decode logic
/// errors, which `libsane::Error` has no representation for at all.
#[derive(Debug, thiserror::Error)]
pub enum SaneError {
    #[error(transparent)]
    Sane(#[from] libsane::Error),
    // `libsane::Error`'s `Display` is just `sane_strstatus`'s raw text
    // ("Invalid argument", "Device busy", ...) with no indication of
    // which device or call produced it — confirmed interactively as a
    // real usability gap: a `sane_open` failure on a flaky network
    // scanner surfaced as a bare "Error: Invalid argument" with nothing
    // to go on. `sane_open` (`connect`) is the one call in
    // `describe_options`/`scan` that can fail this opaquely on a normal
    // device (the rest are pure in-process option lookups), so it gets
    // its own variant carrying the device name.
    #[error("failed to open device {device_name:?}: {source}")]
    Connect {
        device_name: String,
        #[source]
        source: libsane::Error,
    },
    #[error("value {value:?} contains an embedded nul byte: {source}")]
    InvalidCString {
        value: String,
        #[source]
        source: std::ffi::NulError,
    },
    #[error("no `{name}` option on device")]
    OptionNotFound { name: String },
    #[error("`{name}` option disappeared")]
    OptionDisappeared { name: String },
    #[error("`{name}` has unexpected value type {value_type:?}, not Int/Fixed")]
    UnexpectedValueType {
        name: String,
        value_type: libsane::ValueType,
    },
    #[error("`{name}` option has no string-list constraint")]
    NotStringList { name: String },
    #[error("`{name}` option has no numeric constraint")]
    NotNumeric { name: String },
    #[error(transparent)]
    FrameDecode(#[from] libsane::scan::FrameDecodeError),
    #[error("scan finished without producing a complete frame")]
    IncompleteFrame,
    #[error("scanned RGB buffer had the wrong size for its dimensions")]
    InvalidRgbBuffer,
    #[error("scanned grayscale buffer had the wrong size for its dimensions")]
    InvalidGrayBuffer,
}

/// Owns the process's single SANE session. `Sane<NoAuth>` is `!Sync`, so
/// the `Mutex` also serializes access, matching the SANE C API's
/// single-caller-at-a-time contract. All access happens inside one
/// blocking call per method (never across an `.await`), so there is no
/// re-entrant locking and no deadlock risk.
pub struct SaneContext {
    sane: Mutex<Sane<NoAuth>>,
}

impl SaneContext {
    pub fn new() -> Result<Self, SaneError> {
        let (sane, _version) = Sane::init_no_auth()?;
        Ok(SaneContext {
            sane: Mutex::new(sane),
        })
    }

    /// Locks `self.sane`, recovering from poisoning instead of propagating
    /// it. A panic while the lock is held (e.g. an unforeseen FFI edge
    /// case — this codebase has hit one for real before, see
    /// `find_option`'s `SANE_TYPE_GROUP` guard) would otherwise poison the
    /// mutex permanently: since `SaneContext` lives for the whole process
    /// (ADR 0004), that would turn one bad scan into every future scan
    /// failing for the rest of the session. There's no partial-mutation
    /// invariant on the `Sane` handle itself that a panicked-mid-call
    /// state could violate in a way we need to protect against — the
    /// worst case is the *next* call errors out normally (surfaced as a
    /// `Result::Err` the UI already handles), not a second panic.
    fn lock(&self) -> std::sync::MutexGuard<'_, Sane<NoAuth>> {
        self.sane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn list_devices(&self) -> Result<Vec<DeviceInfo>, SaneError> {
        tracing::info!("listing SANE devices");
        let sane = self.lock();
        // local_only=false: our Brother scanner is eSCL-over-WiFi only, so a
        // local-only search would silently never find it (or any other
        // network scanner).
        let devices = match sane.get_devices_as_vec(false) {
            Ok(devices) => devices,
            Err(err) => {
                tracing::error!("listing SANE devices failed: {err}");
                return Err(err.into());
            }
        };
        let devices: Vec<DeviceInfo> = devices
            .iter()
            .map(|d| DeviceInfo {
                name: d.name().to_string(),
                vendor: d.vendor().to_string(),
                model: d.model().to_string(),
            })
            .collect();
        tracing::info!("found {} SANE device(s)", devices.len());
        Ok(devices)
    }

    pub fn describe_options(&self, device_name: &str) -> Result<ScanCapabilities, SaneError> {
        tracing::info!("describing options for device {device_name:?}");
        let sane = self.lock();
        let sane_device_name = to_sane_string(device_name)?;
        let mut device = sane.connect(&sane_device_name).map_err(|source| {
            tracing::error!("failed to open device {device_name:?}: {source}");
            SaneError::Connect {
                device_name: device_name.to_string(),
                source,
            }
        })?;

        Ok(ScanCapabilities {
            modes: option_string_values(&mut device, "mode")?,
            resolutions: option_numeric_values(&mut device, "resolution")?,
            geometry_bounds_mm: geometry_bounds_mm(&mut device),
        })
    }

    /// Scans, calling `on_progress` with a running `0.0..=1.0` fraction
    /// (of the current frame's expected byte count) as data arrives — SANE
    /// exposes progress only implicitly, via how much of a frame has been
    /// read against `FrameParameters`' declared size, not as an explicit
    /// percentage API. Reads in `CHUNK_SIZE` pieces (`FrameReader::read_frame`)
    /// instead of `read_full_frame` specifically to get these checkpoints;
    /// a hand-scanner with unknown height (`params.lines == None`) would
    /// have no total to report against, but that never applies to our
    /// flatbed/eSCL devices, which always know their height upfront.
    pub fn scan(
        &self,
        request: &ScanRequest,
        mut on_progress: impl FnMut(f32),
    ) -> Result<ScanOutcome, SaneError> {
        const CHUNK_SIZE: usize = 64 * 1024;

        tracing::info!(
            "starting scan on {:?} (mode={}, resolution={})",
            request.device_name,
            request.mode,
            request.resolution
        );

        let sane = self.lock();
        let device_name = to_sane_string(&request.device_name)?;
        let mut device = sane.connect(&device_name).map_err(|source| {
            tracing::error!("failed to open device {:?}: {source}", request.device_name);
            SaneError::Connect {
                device_name: request.device_name.clone(),
                source,
            }
        })?;

        let mut warnings = Vec::new();
        if let Some(w) = set_string_option(&mut device, "mode", &request.mode)? {
            warnings.push(w);
        }
        if let Some(w) = set_numeric_option(&mut device, "resolution", request.resolution)? {
            warnings.push(w);
        }
        // SANE geometry options are stateful on the device/backend side —
        // confirmed empirically against the `sane-test` backend below —
        // they are NOT reset to their full range just because this scan's
        // request doesn't mention them. So `request.geometry: None` must
        // still explicitly (re)set `tl-x`/`tl-y`/`br-x`/`br-y` to the
        // device's full bounds, not skip touching them, or a scan
        // following a paper-size-constrained one would silently stay
        // cropped even after the user switches back to "Manual".
        let geometry = request.geometry.or_else(|| {
            geometry_bounds_mm(&mut device).map(|bounds| PaperGeometry {
                left_mm: bounds.min_tl_x,
                top_mm: bounds.min_tl_y,
                width_mm: bounds.max_br_x - bounds.min_tl_x,
                height_mm: bounds.max_br_y - bounds.min_tl_y,
            })
        });
        if let Some(geometry) = geometry {
            for (name, value) in [
                ("tl-x", geometry.left_mm),
                ("tl-y", geometry.top_mm),
                ("br-x", geometry.left_mm + geometry.width_mm),
                ("br-y", geometry.top_mm + geometry.height_mm),
            ] {
                if let Some(w) = set_fixed_option(&mut device, name, value)? {
                    warnings.push(w);
                }
            }
            // Some backends treat page-width/page-height as the
            // authoritative page-size options rather than deriving it from
            // tl-x/br-x — mirrors scantpaper's own `_set_paper`
            // (`dialog/scan.py`), which sets these unconditionally when
            // present. Only attempted when active+mm-unit+range-
            // constrained (`range_mm`'s own checks), so a device that
            // exposes these as read-only/auto-computed info fields is left
            // alone rather than risking a hard error on an unsettable
            // option.
            for (name, value) in [
                ("page-width", geometry.left_mm + geometry.width_mm),
                ("page-height", geometry.top_mm + geometry.height_mm),
            ] {
                if range_mm(&mut device, name).is_some()
                    && let Some(w) = set_fixed_option(&mut device, name, value)?
                {
                    warnings.push(w);
                }
            }
        }

        let mut reader = device.scan_blocking();
        let mut buf = Vec::new();
        let mut chunk = vec![0u8; CHUNK_SIZE];
        let mut decoder = FrameDecoder::builder()
            .decode_black_and_white_as_bytes(true)
            .build();

        while let Some(mut frame_reader) = reader.next_frame()? {
            let params = frame_reader.parameters();
            let total_bytes = params
                .lines
                .map(|lines| u64::from(lines) * u64::from(params.bytes_per_line));

            buf.clear();
            let mut read_bytes: u64 = 0;
            loop {
                match frame_reader.read_frame(&mut chunk) {
                    Ok(n) => {
                        // `n <= chunk.len()` per `read_frame`'s contract;
                        // `min` keeps a misbehaving backend from panicking us.
                        let n = n.min(chunk.len());
                        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
                        read_bytes += n as u64;
                        if let Some(total) = total_bytes.filter(|&total| total > 0) {
                            on_progress((read_bytes as f32 / total as f32).min(1.0));
                        }
                    }
                    Err(err) if err.sys_status() == libsane::sys::Status::Eof => break,
                    Err(err) => return Err(err.into()),
                }
            }
            decoder.write(&buf, frame_reader.parameters())?;
        }

        let image = decoder.into_image().map_err(|_| {
            tracing::error!(
                "scan on {:?} ended with an incomplete frame",
                request.device_name
            );
            SaneError::IncompleteFrame
        })?;

        tracing::info!(
            "scan on {:?} finished ({} warning(s))",
            request.device_name,
            warnings.len()
        );

        Ok(ScanOutcome {
            image: decoded_image_to_dynamic(image)?,
            warnings,
        })
    }
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub name: String,
    pub vendor: String,
    pub model: String,
}

/// The `mode`/`resolution` values a device actually supports, read from its
/// SANE option constraints rather than assumed.
#[derive(Debug, Clone, Default)]
pub struct ScanCapabilities {
    pub modes: Vec<String>,
    pub resolutions: Vec<i32>,
    /// The device's scannable area, if it exposes `tl-x`/`tl-y`/`br-x`/`br-y`
    /// as active millimeter-unit options — `None` disables the paper-size
    /// selector rather than guessing (e.g. a device exposing those options
    /// in pixels instead of mm, which this doesn't attempt to convert).
    pub geometry_bounds_mm: Option<GeometryBoundsMm>,
}

/// A device's scannable area, read from its `tl-x`/`tl-y`/`br-x`/`br-y`
/// SANE option ranges — the minimum top-left offset and maximum
/// bottom-right extent it will accept, in millimeters.
#[derive(Debug, Clone, Copy)]
pub struct GeometryBoundsMm {
    pub min_tl_x: f64,
    pub min_tl_y: f64,
    pub max_br_x: f64,
    pub max_br_y: f64,
}

/// A scan-area request in millimeters, matching scantpaper's paper-format
/// convention (`{x: width, y: height, l: left offset, t: top offset}`) —
/// see `dialog/scan.py`'s `_set_paper`.
#[derive(Debug, Clone, Copy)]
pub struct PaperGeometry {
    pub left_mm: f64,
    pub top_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
}

fn option_string_values<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
) -> Result<Vec<String>, SaneError> {
    let index = find_option(device, name).ok_or_else(|| SaneError::OptionNotFound {
        name: name.to_string(),
    })?;
    let opt = device
        .option(index)
        .ok_or_else(|| SaneError::OptionDisappeared {
            name: name.to_string(),
        })?;
    match opt.constraint() {
        Some(DeviceOptionConstraint::ListString(values)) => {
            Ok(values.map(|s| s.to_string()).collect())
        }
        _ => Err(SaneError::NotStringList {
            name: name.to_string(),
        }),
    }
}

/// Most thinned-out entries `range_values` will list for one range
/// option (standard resolutions are merged in on top, see below).
const MAX_RANGE_VALUES: usize = 256;

/// Resolutions people actually pick. `range_values` always keeps those
/// a range allows, however it thins the rest.
const STANDARD_DPI: [i32; 13] = [
    75, 100, 150, 200, 240, 300, 400, 600, 1200, 2400, 4800, 9600, 19200,
];

/// Expands a SANE range constraint (`min..=max` in steps of `quant`;
/// `quant <= 0` means "any value", treated as 1) into a dropdown list.
/// The only numeric option expanded this way is `resolution`.
///
/// The step is widened to a whole multiple of `quant` when needed so the
/// list stays within `MAX_RANGE_VALUES`: a backend reporting, say,
/// 50..=9600 dpi in steps of 1 would otherwise produce ~9,500 entries,
/// and a tiny fixed-point `quant` millions. Thinning alone would drop
/// 300 and 600 dpi (50 + 38k never lands on them), so every
/// `STANDARD_DPI` value inside the range and on the backend's grid is
/// merged back in. Inverted or non-finite bounds give an empty list.
fn range_values(min: f64, max: f64, quant: f64) -> Vec<i32> {
    if !(min.is_finite() && max.is_finite()) || min > max {
        return Vec::new();
    }
    let quant = if quant.is_finite() && quant > 0.0 {
        quant
    } else {
        1.0
    };
    let steps = ((max - min) / quant).floor();
    let stride = (steps / (MAX_RANGE_VALUES - 1) as f64).ceil().max(1.0);
    let step = quant * stride;
    let mut values: Vec<i32> = (0..MAX_RANGE_VALUES)
        .map(|i| min + i as f64 * step)
        .take_while(|value| *value <= max)
        .map(|value| value as i32)
        .collect();
    let on_grid = |dpi: f64| {
        let k = (dpi - min) / quant;
        (k - k.round()).abs() < 1e-6
    };
    values.extend(
        STANDARD_DPI
            .iter()
            .copied()
            .filter(|&dpi| (min..=max).contains(&f64::from(dpi)) && on_grid(f64::from(dpi))),
    );
    values.sort_unstable();
    // Fixed-point steps below 1 can truncate to the same integer, and a
    // standard value may already be on the thinned grid.
    values.dedup();
    values
}

fn option_numeric_values<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
) -> Result<Vec<i32>, SaneError> {
    let index = find_option(device, name).ok_or_else(|| SaneError::OptionNotFound {
        name: name.to_string(),
    })?;
    let opt = device
        .option(index)
        .ok_or_else(|| SaneError::OptionDisappeared {
            name: name.to_string(),
        })?;
    match opt.constraint() {
        Some(DeviceOptionConstraint::ListInt(values)) => Ok(values.to_vec()),
        Some(DeviceOptionConstraint::ListFixed(values)) => {
            Ok(values.iter().map(|f| f64::from(*f) as i32).collect())
        }
        Some(DeviceOptionConstraint::RangeInt { min, max, quant }) => Ok(range_values(
            f64::from(min),
            f64::from(max),
            f64::from(quant),
        )),
        Some(DeviceOptionConstraint::RangeFixed { min, max, quant }) => Ok(range_values(
            f64::from(min),
            f64::from(max),
            f64::from(quant),
        )),
        _ => Err(SaneError::NotNumeric {
            name: name.to_string(),
        }),
    }
}

/// Reads a device's scannable-area bounds from its `tl-x`/`tl-y`/`br-x`/
/// `br-y` options, mirroring scantpaper's `scanner/options.py`'s
/// `parse_geometry`. `tl-x`/`tl-y`/`br-x`/`br-y` are required — a device
/// missing any of them, or exposing them outside mm units, simply doesn't
/// get the paper-size selector, rather than this guessing a DPI-based
/// conversion that could be wrong (same as scantpaper's own
/// `supports_paper`, which has the identical precondition). When the
/// device *also* exposes `page-width`/`page-height` (mm, active), their
/// max is preferred over the `br-x`/`br-y`-range-derived one — mirroring
/// `parse_geometry`'s own preference for those, and covering the case
/// where a backend reports a tighter/more-authoritative page limit there
/// than in its raw `br-x`/`br-y` range.
fn geometry_bounds_mm<S: WithSane>(device: &mut DeviceHandle<S>) -> Option<GeometryBoundsMm> {
    let (min_tl_x, _) = range_mm(device, "tl-x")?;
    let (min_tl_y, _) = range_mm(device, "tl-y")?;
    let (_, max_br_x) = range_mm(device, "br-x")?;
    let (_, max_br_y) = range_mm(device, "br-y")?;
    let max_br_x = range_mm(device, "page-width").map_or(max_br_x, |(_, max)| max);
    let max_br_y = range_mm(device, "page-height").map_or(max_br_y, |(_, max)| max);
    Some(GeometryBoundsMm {
        min_tl_x,
        min_tl_y,
        max_br_x,
        max_br_y,
    })
}

/// The `(min, max)` of a numeric option's range constraint, only if the
/// option is active and its unit is millimeters.
fn range_mm<S: WithSane>(device: &mut DeviceHandle<S>, name: &str) -> Option<(f64, f64)> {
    let index = find_option(device, name)?;
    let opt = device.option(index)?;
    if opt.unit() != libsane::sys::Unit::Mm {
        return None;
    }
    if opt
        .capabilities()
        .contains(libsane::options::DeviceOptionCapabilities::CAP_INACTIVE)
    {
        return None;
    }
    match opt.constraint()? {
        DeviceOptionConstraint::RangeFixed { min, max, .. } => {
            Some((f64::from(min), f64::from(max)))
        }
        DeviceOptionConstraint::RangeInt { min, max, .. } => Some((f64::from(min), f64::from(max))),
        DeviceOptionConstraint::ListInt(_)
        | DeviceOptionConstraint::ListFixed(_)
        | DeviceOptionConstraint::ListString(_)
        | DeviceOptionConstraint::Unsupported { .. } => None,
    }
}

#[derive(Debug, Clone)]
pub struct ScanRequest {
    pub device_name: String,
    /// One of the device's `mode` option values, e.g. "Color", "Gray", "Lineart".
    pub mode: String,
    /// DPI, must be one of the device's `resolution` option values.
    pub resolution: i32,
    /// Requested scan area, if the user picked a paper size — `None` leaves
    /// the device's `tl-x`/`tl-y`/`br-x`/`br-y` options untouched (its
    /// existing/default scan area, same as before this field existed).
    pub geometry: Option<PaperGeometry>,
}

/// A completed scan plus any warnings about requested settings the device
/// silently substituted (SANE `ControlInfo::INEXACT`) — e.g. an unsupported
/// resolution rounded to the nearest one it actually has.
#[derive(Debug, Clone)]
pub struct ScanOutcome {
    pub image: DynamicImage,
    pub warnings: Vec<String>,
}

fn to_sane_string(s: &str) -> Result<SaneString, SaneError> {
    let cstring = CString::new(s).map_err(|source| SaneError::InvalidCString {
        value: s.to_string(),
        source,
    })?;
    Ok(SaneString::from_cstr(&cstring))
}

/// Finds a device option by name. SANE option 0 is always the option-count
/// pseudo-option, so real options start at 1.
///
/// `SANE_TYPE_GROUP` (and `SANE_TYPE_BUTTON`) entries are visual separators,
/// not values, and the SANE spec allows their `name` pointer to be null —
/// libsane-rs's `DeviceOption::name()` does not guard against that and
/// segfaults on `strlen(NULL)`. `ValueType::is_value()` filters those out
/// before `.name()` is ever called. Confirmed against a real device: the
/// escl backend for a Brother DCP-L3520CDW has a "Geometry" group between
/// its value options and crashed here before this guard was added.
///
/// Iterates `1..count`, where `count` comes from option 0 (SANE's "number
/// of options" option, per the spec). It is read directly rather than
/// through libsane-rs's `option_count()`, which panics (`expect`/`panic!`/
/// `unwrap`) if option 0 is missing or unreadable. Indices are never
/// probed past `count`: libsane-rs hands them straight to the C backend,
/// and a backend that doesn't bounds-check would read out of bounds. A
/// backend with no readable count reads as "option not found".
/// `MAX_OPTIONS` caps an absurd count.
fn find_option<S: WithSane>(device: &mut DeviceHandle<S>, name: &str) -> Option<u32> {
    const MAX_OPTIONS: u32 = 4096;
    let count = match device.option(0)?.get() {
        Ok(Some(libsane::OwnedValue::Int(count))) => u32::try_from(count).ok()?,
        _ => return None,
    };
    (1..count.min(MAX_OPTIONS)).find(|&i| {
        device
            .option(i)
            .is_some_and(|opt| opt.type_().is_value() && opt.name().to_string() == name)
    })
}

/// Sets an option, returning a human-readable warning if the device
/// reported `ControlInfo::INEXACT` — it silently substituted a different
/// value than requested (e.g. an unsupported resolution rounded to the
/// nearest one it actually supports).
fn set_string_option<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
    value: &str,
) -> Result<Option<String>, SaneError> {
    let index = find_option(device, name).ok_or_else(|| SaneError::OptionNotFound {
        name: name.to_string(),
    })?;
    let sane_value = to_sane_string(value)?;
    let mut opt = device
        .option(index)
        .ok_or_else(|| SaneError::OptionDisappeared {
            name: name.to_string(),
        })?;
    let (info, actual) = opt.set(Value::String(sane_value.as_ref()))?;
    Ok(inexact_warning(info, name, value, &actual))
}

fn set_numeric_option<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
    value: i32,
) -> Result<Option<String>, SaneError> {
    let index = find_option(device, name).ok_or_else(|| SaneError::OptionNotFound {
        name: name.to_string(),
    })?;
    let value_type = device
        .option(index)
        .ok_or_else(|| SaneError::OptionDisappeared {
            name: name.to_string(),
        })?
        .type_();
    let mut opt = device
        .option(index)
        .ok_or_else(|| SaneError::OptionDisappeared {
            name: name.to_string(),
        })?;
    let sane_value = match value_type {
        libsane::ValueType::Fixed => Value::Fixed(Fixed::new(value as f64)),
        libsane::ValueType::Int => Value::Int(value),
        value_type => {
            return Err(SaneError::UnexpectedValueType {
                name: name.to_string(),
                value_type,
            });
        }
    };
    let (info, actual) = opt.set(sane_value)?;
    Ok(inexact_warning(info, name, &value.to_string(), &actual))
}

/// Like `set_numeric_option`, but for millimeter geometry values that may
/// be fractional (`tl-x`/`tl-y`/`br-x`/`br-y`) rather than always-integer
/// mode/resolution values.
fn set_fixed_option<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
    value: f64,
) -> Result<Option<String>, SaneError> {
    let index = find_option(device, name).ok_or_else(|| SaneError::OptionNotFound {
        name: name.to_string(),
    })?;
    let value_type = device
        .option(index)
        .ok_or_else(|| SaneError::OptionDisappeared {
            name: name.to_string(),
        })?
        .type_();
    let mut opt = device
        .option(index)
        .ok_or_else(|| SaneError::OptionDisappeared {
            name: name.to_string(),
        })?;
    let sane_value = match value_type {
        libsane::ValueType::Fixed => Value::Fixed(Fixed::new(value)),
        libsane::ValueType::Int => Value::Int(value.round() as i32),
        value_type => {
            return Err(SaneError::UnexpectedValueType {
                name: name.to_string(),
                value_type,
            });
        }
    };
    let (info, actual) = opt.set(sane_value)?;
    Ok(inexact_warning(info, name, &value.to_string(), &actual))
}

/// Formats a warning if `info` reports the device substituted a different
/// value than requested. Devices (this escl backend included) sometimes set
/// `ControlInfo::INEXACT` even when the value it reports back is textually
/// identical to what was requested — comparing the normalized values (not
/// just checking the flag) avoids a misleading warning in that case.
fn inexact_warning(
    info: ControlInfo,
    name: &str,
    requested: &str,
    actual: &libsane::OwnedValue,
) -> Option<String> {
    if !info.contains(ControlInfo::INEXACT) {
        return None;
    }
    let actual_str = match actual {
        libsane::OwnedValue::String(s) => s.to_string(),
        libsane::OwnedValue::Int(i) => i.to_string(),
        libsane::OwnedValue::Fixed(f) => f64::from(*f).to_string(),
        libsane::OwnedValue::Bool(b) => b.to_string(),
    };
    (actual_str != requested)
        .then(|| format!("`{name}` requested {requested:?}, device set {actual_str:?} instead"))
}

fn decoded_image_to_dynamic(image: DecodedImage) -> Result<DynamicImage, SaneError> {
    let DecodedImage {
        format,
        width,
        height,
        data,
    } = image;

    match format {
        DecodedImageFormat::Rgb { .. } => RgbImage::from_raw(width, height, data)
            .map(DynamicImage::ImageRgb8)
            .ok_or(SaneError::InvalidRgbBuffer),
        DecodedImageFormat::Gray { .. } | DecodedImageFormat::BlackAndWhite => {
            GrayImage::from_raw(width, height, data)
                .map(DynamicImage::ImageLuma8)
                .ok_or(SaneError::InvalidGrayBuffer)
        }
    }
}

/// CI/local smoke test against SANE's `test` backend (`man sane-test`) — no
/// real scanner needed. Exercises the same `SaneContext` code path real
/// hardware does: device enumeration, option-constraint discovery (the
/// test backend's `resolution` option is a `RangeFixed`, unlike our
/// Brother device's `ListInt` — this is what caught `option_numeric_values`
/// missing that branch entirely, now fixed above), and a full scan.
#[cfg(test)]
mod range_values_probe {
    use super::{MAX_RANGE_VALUES, STANDARD_DPI, range_values};

    #[test]
    fn a_coarse_range_lists_every_step() {
        assert_eq!(range_values(75.0, 300.0, 75.0), vec![75, 150, 225, 300]);
    }

    #[test]
    fn a_fine_range_is_thinned_but_stays_on_the_grid() {
        let values = range_values(50.0, 9600.0, 1.0);
        let extra = STANDARD_DPI.len();
        assert!(
            values.len() <= MAX_RANGE_VALUES + extra,
            "{} values",
            values.len()
        );
        assert_eq!(values.first(), Some(&50));
        assert!(values.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(*values.last().unwrap() > 9500);
    }

    /// Thinning 50..=9600 by 38 would otherwise skip 300 and 600, and
    /// the app then defaulted to the first entry (50 dpi).
    #[test]
    fn thinning_keeps_the_standard_resolutions() {
        for (min, max) in [(50.0, 9600.0), (1.0, 1200.0)] {
            let values = range_values(min, max, 1.0);
            for dpi in [75, 100, 150, 200, 300, 600, 1200] {
                assert!(values.contains(&dpi), "{dpi} missing from {min}..={max}");
            }
        }
    }

    #[test]
    fn off_grid_standard_resolutions_are_not_invented() {
        // 50, 125, 200, ...: 100 and 300 aren't settable here, 200 and 650 are.
        let values = range_values(50.0, 1200.0, 75.0);
        assert!(values.contains(&200) && values.contains(&650));
        assert!(!values.contains(&100) && !values.contains(&300));
    }

    #[test]
    fn a_tiny_fixed_point_step_stays_bounded() {
        let values = range_values(0.0, 1200.0, 0.0001);
        assert!(values.len() <= MAX_RANGE_VALUES + STANDARD_DPI.len());
        assert!(values.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn a_non_positive_quant_means_any_value() {
        assert_eq!(range_values(1.0, 4.0, 0.0), vec![1, 2, 3, 4]);
    }

    #[test]
    fn inverted_or_non_finite_bounds_list_nothing() {
        assert!(range_values(10.0, 5.0, 1.0).is_empty());
        assert!(range_values(f64::NAN, 5.0, 1.0).is_empty());
    }
}

#[cfg(test)]
mod sane_test_backend {
    use super::{PaperGeometry, SaneContext, ScanRequest};

    const FIXTURE_CONFIG_DIR: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/sane-test-config"
    );

    /// Runs `scan_against_test_backend` in a child copy of this test
    /// binary whose `SANE_CONFIG_DIR` points at a fixture `dll.conf`
    /// containing only `test`, so SANE loads solely the virtual test
    /// backend (no real hardware probing). The variable is set on the
    /// child at spawn, not with `std::env::set_var` here: that is
    /// `unsafe` because it races other threads reading the environment,
    /// and the test harness runs tests (e.g. `std::env::temp_dir()`
    /// users) on parallel threads.
    #[test]
    fn lists_describes_and_scans_test_backend_device() {
        let exe = std::env::current_exe().expect("test binary path");
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "sane::sane_test_backend::scan_against_test_backend",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SANE_CONFIG_DIR", FIXTURE_CONFIG_DIR)
            .output()
            .expect("spawn child test process");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child SANE test failed:\n{stdout}\n{stderr}"
        );
    }

    /// The real SANE test body; only meaningful with the fixture
    /// `SANE_CONFIG_DIR` set, which `lists_describes_and_scans_test_backend_device`
    /// does for it. `#[ignore]`d so a plain `cargo test` doesn't run it
    /// against whatever SANE config the environment has.
    #[test]
    #[ignore = "spawned by lists_describes_and_scans_test_backend_device"]
    fn scan_against_test_backend() {
        assert_eq!(
            std::env::var_os("SANE_CONFIG_DIR").as_deref(),
            Some(std::ffi::OsStr::new(FIXTURE_CONFIG_DIR)),
            "run via lists_describes_and_scans_test_backend_device"
        );

        let context = SaneContext::new().expect("SANE init against the test backend");
        let devices = context.list_devices().expect("list_devices");
        let device = devices
            .iter()
            .find(|d| d.name.starts_with("test:"))
            .expect("sane-test backend should expose at least one `test:` device");

        let capabilities = context
            .describe_options(&device.name)
            .expect("describe_options");
        assert!(
            capabilities.modes.iter().any(|m| m == "Gray"),
            "test backend should support Gray mode, got {:?}",
            capabilities.modes
        );
        assert!(
            !capabilities.resolutions.is_empty(),
            "test backend's resolution range should yield at least one value"
        );
        let bounds = capabilities
            .geometry_bounds_mm
            .expect("test backend should expose mm-unit tl-x/tl-y/br-x/br-y geometry options");
        // `resolutions[0]` is the range's minimum, which the test backend's
        // default 200x200mm area rounds down to a handful of pixels either
        // way — too coarse to tell a full-area scan apart from a
        // quarter-area one below. Pick the highest resolution instead so
        // the pixel-count comparison actually has resolution to show a
        // difference.
        let resolution = *capabilities
            .resolutions
            .iter()
            .max()
            .expect("test backend's resolution range should yield at least one value");

        let mut progress_updates = Vec::new();
        // Explicitly request the device's full bounds (rather than relying
        // on whatever its un-set default happens to be) so the comparison
        // below against a half-size request is apples to apples — both
        // scans go through the same `geometry`-setting code path.
        let full_geometry = PaperGeometry {
            left_mm: bounds.min_tl_x,
            top_mm: bounds.min_tl_y,
            width_mm: bounds.max_br_x - bounds.min_tl_x,
            height_mm: bounds.max_br_y - bounds.min_tl_y,
        };
        let outcome = context
            .scan(
                &ScanRequest {
                    device_name: device.name.clone(),
                    mode: "Gray".to_string(),
                    resolution,
                    geometry: Some(full_geometry),
                },
                |fraction| progress_updates.push(fraction),
            )
            .expect("scan against the test backend");
        assert!(outcome.image.width() > 0 && outcome.image.height() > 0);
        assert!(
            !progress_updates.is_empty(),
            "expected at least one progress callback during the scan"
        );
        assert!(
            (progress_updates.last().copied().unwrap_or(0.0) - 1.0).abs() < f32::EPSILON,
            "expected the final progress update to reach 1.0, got {progress_updates:?}"
        );

        // Requesting a half-width/half-height scan area via `geometry`
        // should produce a proportionally smaller image than the full-area
        // scan above — the actual behavioral proof that
        // `ScanRequest::geometry` reaches the device's
        // tl-x/tl-y/br-x/br-y options and constrains the physical scan,
        // not just that setting them didn't error.
        let half_geometry = PaperGeometry {
            width_mm: full_geometry.width_mm / 2.0,
            height_mm: full_geometry.height_mm / 2.0,
            ..full_geometry
        };
        let half_outcome = context
            .scan(
                &ScanRequest {
                    device_name: device.name.clone(),
                    mode: "Gray".to_string(),
                    resolution,
                    geometry: Some(half_geometry),
                },
                |_| {},
            )
            .expect("scan with a constrained geometry against the test backend");
        assert!(
            half_outcome.image.width() < outcome.image.width()
                && half_outcome.image.height() < outcome.image.height(),
            "a half-width/half-height geometry request should scan a smaller image \
             (full: {}x{}, constrained: {}x{})",
            outcome.image.width(),
            outcome.image.height(),
            half_outcome.image.width(),
            half_outcome.image.height()
        );

        // The real risk this feature could get wrong: does switching back
        // to "Manual" (`geometry: None`) actually restore a larger scan
        // area, or does the device (behind the process-lifetime
        // `SaneContext`/`connect()` — see ADR 0004) silently keep the
        // previous scan's tl-x/tl-y/br-x/br-y around? If it did, a user
        // picking A4 then switching back to Manual would get a silently
        // cropped scan even though the UI shows "Manual" selected. This
        // doesn't assert the restored size exactly matches the explicit
        // `full_geometry` scan above — the test backend's un-set
        // `tl-x`/`br-x` defaults aren't necessarily its option-range
        // maximum, confirmed empirically — only that `None` doesn't stay
        // stuck at the smaller `half_geometry` size just scanned.
        let restored_outcome = context
            .scan(
                &ScanRequest {
                    device_name: device.name.clone(),
                    mode: "Gray".to_string(),
                    resolution,
                    geometry: None,
                },
                |_| {},
            )
            .expect(
                "scan after a constrained geometry, with geometry: None, against the test backend",
            );
        assert!(
            restored_outcome.image.width() > half_outcome.image.width()
                && restored_outcome.image.height() > half_outcome.image.height(),
            "a `geometry: None` scan following a constrained one should scan a larger area, \
             not silently stay cropped at the previous request's size \
             (constrained: {}x{}, after reverting to Manual: {}x{})",
            half_outcome.image.width(),
            half_outcome.image.height(),
            restored_outcome.image.width(),
            restored_outcome.image.height()
        );
    }
}
