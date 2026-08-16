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

/// Owns the process's single SANE session. `Sane<NoAuth>` is `!Sync`, so
/// the `Mutex` also serializes access, matching the SANE C API's
/// single-caller-at-a-time contract. All access happens inside one
/// blocking call per method (never across an `.await`), so there is no
/// re-entrant locking and no deadlock risk.
pub struct SaneContext {
    sane: Mutex<Sane<NoAuth>>,
}

impl SaneContext {
    pub fn new() -> Result<Self, String> {
        let (sane, _version) = Sane::init_no_auth().map_err(|e| e.to_string())?;
        Ok(SaneContext {
            sane: Mutex::new(sane),
        })
    }

    pub fn list_devices(&self) -> Result<Vec<DeviceInfo>, String> {
        let sane = self.sane.lock().unwrap();
        // local_only=false: our Brother scanner is eSCL-over-WiFi only, so a
        // local-only search would silently never find it (or any other
        // network scanner).
        let devices = sane.get_devices_as_vec(false).map_err(|e| e.to_string())?;
        Ok(devices
            .iter()
            .map(|d| DeviceInfo {
                name: d.name().to_string(),
                vendor: d.vendor().to_string(),
                model: d.model().to_string(),
            })
            .collect())
    }

    pub fn describe_options(&self, device_name: &str) -> Result<ScanCapabilities, String> {
        let sane = self.sane.lock().unwrap();
        let sane_device_name = to_sane_string(device_name)?;
        let mut device = sane.connect(&sane_device_name).map_err(|e| e.to_string())?;

        Ok(ScanCapabilities {
            modes: option_string_values(&mut device, "mode")?,
            resolutions: option_numeric_values(&mut device, "resolution")?,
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
    ) -> Result<ScanOutcome, String> {
        const CHUNK_SIZE: usize = 64 * 1024;

        let sane = self.sane.lock().unwrap();
        let device_name = to_sane_string(&request.device_name)?;
        let mut device = sane.connect(&device_name).map_err(|e| e.to_string())?;

        let mut warnings = Vec::new();
        if let Some(w) = set_string_option(&mut device, "mode", &request.mode)? {
            warnings.push(w);
        }
        if let Some(w) = set_numeric_option(&mut device, "resolution", request.resolution)? {
            warnings.push(w);
        }

        let mut reader = device.scan_blocking();
        let mut buf = Vec::new();
        let mut chunk = vec![0u8; CHUNK_SIZE];
        let mut decoder = FrameDecoder::builder()
            .decode_black_and_white_as_bytes(true)
            .build();

        while let Some(mut frame_reader) = reader.next_frame().map_err(|e| e.to_string())? {
            let params = frame_reader.parameters();
            let total_bytes = params
                .lines
                .map(|lines| u64::from(lines) * u64::from(params.bytes_per_line));

            buf.clear();
            let mut read_bytes: u64 = 0;
            loop {
                match frame_reader.read_frame(&mut chunk) {
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        read_bytes += n as u64;
                        if let Some(total) = total_bytes.filter(|&total| total > 0) {
                            on_progress((read_bytes as f32 / total as f32).min(1.0));
                        }
                    }
                    Err(err) if err.sys_status() == libsane::sys::Status::Eof => break,
                    Err(err) => return Err(err.to_string()),
                }
            }
            decoder
                .write(&buf, frame_reader.parameters())
                .map_err(|e| format!("failed to decode scanned frame: {e:?}"))?;
        }

        let image = decoder
            .into_image()
            .map_err(|_| "scan finished without producing a complete frame".to_string())?;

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
}

fn option_string_values<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
) -> Result<Vec<String>, String> {
    let index = find_option(device, name).ok_or_else(|| format!("no `{name}` option on device"))?;
    let opt = device
        .option(index)
        .ok_or_else(|| format!("`{name}` option disappeared"))?;
    match opt.constraint() {
        Some(DeviceOptionConstraint::ListString(values)) => {
            Ok(values.map(|s| s.to_string()).collect())
        }
        _ => Err(format!("`{name}` option has no string-list constraint")),
    }
}

fn option_numeric_values<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
) -> Result<Vec<i32>, String> {
    let index = find_option(device, name).ok_or_else(|| format!("no `{name}` option on device"))?;
    let opt = device
        .option(index)
        .ok_or_else(|| format!("`{name}` option disappeared"))?;
    match opt.constraint() {
        Some(DeviceOptionConstraint::ListInt(values)) => Ok(values.to_vec()),
        Some(DeviceOptionConstraint::ListFixed(values)) => {
            Ok(values.iter().map(|f| f64::from(*f) as i32).collect())
        }
        Some(DeviceOptionConstraint::RangeInt { min, max, quant }) => {
            let step = if quant <= 0 { 1 } else { quant } as usize;
            Ok((min..=max).step_by(step).collect())
        }
        Some(DeviceOptionConstraint::RangeFixed { min, max, quant }) => {
            let (min, max) = (f64::from(min), f64::from(max));
            let step = f64::from(quant);
            let step = if step <= 0.0 { 1.0 } else { step };
            let count = ((max - min) / step).floor() as i32 + 1;
            Ok((0..count.max(1))
                .map(|i| (min + f64::from(i) * step) as i32)
                .collect())
        }
        _ => Err(format!("`{name}` option has no numeric constraint")),
    }
}

#[derive(Debug, Clone)]
pub struct ScanRequest {
    pub device_name: String,
    /// One of the device's `mode` option values, e.g. "Color", "Gray", "Lineart".
    pub mode: String,
    /// DPI, must be one of the device's `resolution` option values.
    pub resolution: i32,
}

/// A completed scan plus any warnings about requested settings the device
/// silently substituted (SANE `ControlInfo::INEXACT`) — e.g. an unsupported
/// resolution rounded to the nearest one it actually has.
#[derive(Debug, Clone)]
pub struct ScanOutcome {
    pub image: DynamicImage,
    pub warnings: Vec<String>,
}

fn to_sane_string(s: &str) -> Result<SaneString, String> {
    let cstring = CString::new(s).map_err(|e| e.to_string())?;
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
fn find_option<S: WithSane>(device: &mut DeviceHandle<S>, name: &str) -> Option<u32> {
    let count = device.option_count() as u32;
    (1..count).find(|&i| {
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
) -> Result<Option<String>, String> {
    let index = find_option(device, name).ok_or_else(|| format!("no `{name}` option on device"))?;
    let sane_value = to_sane_string(value)?;
    let mut opt = device
        .option(index)
        .ok_or_else(|| format!("`{name}` option disappeared"))?;
    let (info, actual) = opt
        .set(Value::String(sane_value.as_ref()))
        .map_err(|e| format!("failed to set `{name}` to {value:?}: {e}"))?;
    Ok(inexact_warning(info, name, value, &actual))
}

fn set_numeric_option<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
    value: i32,
) -> Result<Option<String>, String> {
    let index = find_option(device, name).ok_or_else(|| format!("no `{name}` option on device"))?;
    let value_type = device
        .option(index)
        .ok_or_else(|| format!("`{name}` option disappeared"))?
        .type_();
    let mut opt = device
        .option(index)
        .ok_or_else(|| format!("`{name}` option disappeared"))?;
    let sane_value = match value_type {
        libsane::ValueType::Fixed => Value::Fixed(Fixed::new(value as f64)),
        _ => Value::Int(value),
    };
    let (info, actual) = opt
        .set(sane_value)
        .map_err(|e| format!("failed to set `{name}` to {value}: {e}"))?;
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

fn decoded_image_to_dynamic(image: DecodedImage) -> Result<DynamicImage, String> {
    let DecodedImage {
        format,
        width,
        height,
        data,
    } = image;

    match format {
        DecodedImageFormat::Rgb { .. } => RgbImage::from_raw(width, height, data)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| "scanned RGB buffer had the wrong size for its dimensions".to_string()),
        DecodedImageFormat::Gray { .. } | DecodedImageFormat::BlackAndWhite => {
            GrayImage::from_raw(width, height, data)
                .map(DynamicImage::ImageLuma8)
                .ok_or_else(|| {
                    "scanned grayscale buffer had the wrong size for its dimensions".to_string()
                })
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
mod sane_test_backend {
    use super::{SaneContext, ScanRequest};
    use std::sync::Once;

    /// Points `SANE_CONFIG_DIR` at a fixture `dll.conf` containing only
    /// `test`, so `Sane::init_no_auth()` loads solely the virtual test
    /// backend — no real hardware probing. Must run before any
    /// `SaneContext::new()` call in this process; `Once`-guarded since
    /// this is the only test in the binary that touches SANE.
    fn use_test_backend() {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let config_dir = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/sane-test-config"
            );
            // SAFETY: single-threaded `Once`-guarded call before any other
            // test in this binary touches SANE or reads this variable.
            unsafe { std::env::set_var("SANE_CONFIG_DIR", config_dir) };
        });
    }

    #[test]
    fn lists_describes_and_scans_test_backend_device() {
        use_test_backend();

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

        let mut progress_updates = Vec::new();
        let outcome = context
            .scan(
                &ScanRequest {
                    device_name: device.name.clone(),
                    mode: "Gray".to_string(),
                    resolution: capabilities.resolutions[0],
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
    }
}
