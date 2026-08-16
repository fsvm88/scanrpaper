// SPDX-License-Identifier: GPL-3.0-only

//! Blocking SANE access via `libsane`. Every function here does a blocking
//! C-library call and must only be run on a blocking-friendly thread (e.g.
//! `tokio::task::spawn_blocking`), never on the UI/executor thread directly.

use std::ffi::CString;

use image::{DynamicImage, GrayImage, RgbImage};
use libsane::scan::{DecodedImage, DecodedImageFormat, FrameDecoder};
use libsane::{DeviceHandle, Fixed, Sane, SaneString, Value, WithSane};

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub name: String,
    pub vendor: String,
    pub model: String,
}

pub fn list_devices() -> Result<Vec<DeviceInfo>, String> {
    let (sane, _version) = Sane::init_no_auth().map_err(|e| e.to_string())?;
    // local_only=false: our Brother scanner is eSCL-over-WiFi only, so a
    // local-only search would silently never find it (or any other network
    // scanner).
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

#[derive(Debug, Clone)]
pub struct ScanRequest {
    pub device_name: String,
    /// One of the device's `mode` option values, e.g. "Color", "Gray", "Lineart".
    pub mode: String,
    /// DPI, must be one of the device's `resolution` option values.
    pub resolution: i32,
}

pub fn scan(request: &ScanRequest) -> Result<DynamicImage, String> {
    let (sane, _version) = Sane::init_no_auth().map_err(|e| e.to_string())?;

    let device_name = to_sane_string(&request.device_name)?;
    let mut device = sane.connect(&device_name).map_err(|e| e.to_string())?;

    set_string_option(&mut device, "mode", &request.mode)?;
    set_numeric_option(&mut device, "resolution", request.resolution)?;

    let mut reader = device.scan_blocking();
    let mut buf = Vec::new();
    let mut decoder = FrameDecoder::builder()
        .decode_black_and_white_as_bytes(true)
        .build();

    while let Some(mut frame_reader) = reader.next_frame().map_err(|e| e.to_string())? {
        buf.clear();
        frame_reader
            .read_full_frame(&mut buf)
            .map_err(|e| e.to_string())?;
        decoder
            .write(&buf, frame_reader.parameters())
            .map_err(|e| format!("failed to decode scanned frame: {e:?}"))?;
    }

    let image = decoder
        .into_image()
        .map_err(|_| "scan finished without producing a complete frame".to_string())?;

    decoded_image_to_dynamic(image)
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

fn set_string_option<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
    value: &str,
) -> Result<(), String> {
    let index = find_option(device, name).ok_or_else(|| format!("no `{name}` option on device"))?;
    let sane_value = to_sane_string(value)?;
    let mut opt = device
        .option(index)
        .ok_or_else(|| format!("`{name}` option disappeared"))?;
    opt.set(Value::String(sane_value.as_ref()))
        .map(|_| ())
        .map_err(|e| format!("failed to set `{name}` to {value:?}: {e}"))
}

fn set_numeric_option<S: WithSane>(
    device: &mut DeviceHandle<S>,
    name: &str,
    value: i32,
) -> Result<(), String> {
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
    opt.set(sane_value)
        .map(|_| ())
        .map_err(|e| format!("failed to set `{name}` to {value}: {e}"))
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
