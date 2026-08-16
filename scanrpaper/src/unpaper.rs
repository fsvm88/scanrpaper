// SPDX-License-Identifier: GPL-3.0-only

//! Shells out to the external `unpaper` binary for scan cleanup (deskew,
//! black-area/noise filtering) — matching scantpaper's own approach.
//! `unpaper` is a mature C command-line tool with no library API to bind
//! against, so shelling out (as scantpaper does via `subprocess.run`) is
//! the only real option; reimplementing its algorithms is out of scope.
//! See `ai-docs/tech-stack.md`.
//!
//! `unpaper` only reads/writes PNM (`.pbm`/`.pgm`/`.ppm`), never PNG, so
//! this module round-trips each call through PNM temp files, cleaned up
//! before returning either way.
//!
//! This does a blocking subprocess call and blocking file I/O — like
//! `sane.rs`, must only run on a blocking-friendly thread.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use image::codecs::pnm::{PnmEncoder, PnmSubtype, SampleEncoding};
use image::{DynamicImage, ImageEncoder};

/// True if `unpaper` is on `$PATH` and runs. Callers should grey out
/// cleanup UI rather than let a scan attempt fail — mirrors scantpaper's
/// own availability check (`app_window.py`).
pub fn is_available() -> bool {
    Command::new("unpaper")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// v1 subset of unpaper's ~16 options (the rest — border scan/align/margin,
/// grayfilter, blurfilter, thresholds — are deferred to a later pass, see
/// `ai-docs/roadmap.md`). `Default` matches unpaper's own defaults: every
/// filter runs unless explicitly disabled via a `--no-*` flag.
#[derive(Debug, Clone, Copy)]
pub struct UnpaperOptions {
    pub deskew: bool,
    pub blackfilter: bool,
    pub noisefilter: bool,
}

impl Default for UnpaperOptions {
    fn default() -> Self {
        UnpaperOptions {
            deskew: true,
            blackfilter: true,
            noisefilter: true,
        }
    }
}

/// Runs `image` through `unpaper` with `options`, returning the cleaned
/// result. Not part of the non-destructive parameter pipeline in
/// `document.rs` — unlike crop/rotation/adjustments, unpaper's output can't
/// be meaningfully re-parametrized as a few numeric fields, so callers
/// treat this as a one-shot transform (see `Document::apply_unpaper`).
pub fn clean(image: &DynamicImage, options: &UnpaperOptions) -> Result<DynamicImage, String> {
    let (in_path, out_path) = temp_paths();
    let result = clean_inner(image, options, &in_path, &out_path);
    let _ = std::fs::remove_file(&in_path);
    let _ = std::fs::remove_file(&out_path);
    result
}

fn clean_inner(
    image: &DynamicImage,
    options: &UnpaperOptions,
    in_path: &Path,
    out_path: &Path,
) -> Result<DynamicImage, String> {
    let mut in_file = std::fs::File::create(in_path).map_err(|err| err.to_string())?;
    write_classic_pnm(image, &mut in_file)?;
    drop(in_file);

    let mut command = Command::new("unpaper");
    if !options.deskew {
        command.arg("--no-deskew");
    }
    if !options.blackfilter {
        command.arg("--no-blackfilter");
    }
    if !options.noisefilter {
        command.arg("--no-noisefilter");
    }
    command.arg("--overwrite").arg(in_path).arg(out_path);

    let output = command
        .output()
        .map_err(|err| format!("failed to run unpaper: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("unpaper failed: {stderr}"));
    }

    image::open(out_path).map_err(|err| err.to_string())
}

/// Writes `image` as a classic binary PGM/PPM (`P5`/`P6`), the only PNM
/// variants `unpaper` accepts (per its `man` page: `.pbm`/`.pgm`/`.ppm`).
/// `image`'s own `DynamicImage::write_to(..., ImageFormat::Pnm)` picks its
/// "Dynamic" header strategy by default, which for an 8-bit grayscale
/// image (e.g. a page with `Adjustments::threshold` applied) writes the
/// newer arbitrary-map `P7`/PAM format instead — `unpaper` doesn't accept
/// that, so the subtype must be chosen explicitly (same fix as `djvu.rs`'s
/// `write_classic_pnm`, discovered there first).
fn write_classic_pnm(image: &DynamicImage, writer: &mut impl std::io::Write) -> Result<(), String> {
    let encoder = PnmEncoder::new(writer);
    let result = match image {
        DynamicImage::ImageLuma8(gray) => encoder
            .with_subtype(PnmSubtype::Graymap(SampleEncoding::Binary))
            .write_image(
                gray.as_raw(),
                gray.width(),
                gray.height(),
                image::ExtendedColorType::L8,
            ),
        _ => {
            let rgb = image.to_rgb8();
            encoder
                .with_subtype(PnmSubtype::Pixmap(SampleEncoding::Binary))
                .write_image(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
        }
    };
    result.map_err(|err| err.to_string())
}

fn temp_paths() -> (PathBuf, PathBuf) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let temp_dir = std::env::temp_dir();
    (
        temp_dir.join(format!("scanrpaper-unpaper-{pid}-{unique}-in.pnm")),
        temp_dir.join(format!("scanrpaper-unpaper-{pid}-{unique}-out.pnm")),
    )
}
