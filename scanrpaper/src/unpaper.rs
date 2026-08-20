// SPDX-License-Identifier: GPL-3.0-only

//! Shells out to the external `unpaper` binary for scan cleanup (deskew,
//! border scan/align, black/gray/noise/blur filtering) — matching
//! scantpaper's own approach.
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

/// Everything that can go wrong running `unpaper` cleanup. Distinct
/// variants for what are structurally the same underlying error type
/// (`WriteInput`/`Spawn` both wrap `std::io::Error`; `Encode`/`Decode`
/// both wrap `image::ImageError`) are kept separate rather than merged
/// via `#[from]`, so a caller/log message can tell "couldn't write the
/// temp file" apart from "couldn't launch unpaper" instead of both
/// collapsing into one generic `Io` variant.
#[derive(Debug, thiserror::Error)]
pub enum UnpaperError {
    #[error("failed to write temp PNM input file: {0}")]
    WriteInput(#[source] std::io::Error),
    #[error("failed to encode image as PNM: {0}")]
    Encode(#[source] image::ImageError),
    #[error("failed to run unpaper: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("unpaper failed: {stderr}")]
    ToolFailed { stderr: String },
    #[error("failed to decode unpaper's output: {0}")]
    Decode(#[source] image::ImageError),
}

/// True if `unpaper` is on `$PATH` and runs. Callers should grey out
/// cleanup UI rather than let a scan attempt fail — mirrors scantpaper's
/// own availability check (`app_window.py`).
pub fn is_available() -> bool {
    Command::new("unpaper")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Which edges of a page to use for a directional scan (deskew source edges
/// or border-align target edges) — mirrors scantpaper's `unpaper.py`
/// `CheckButtonGroup` options, which unpaper's CLI takes as a
/// comma-separated `left,top,right,bottom` subset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Edges {
    pub left: bool,
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
}

impl Edges {
    /// unpaper's own `--deskew-scan-direction` default (`man unpaper`).
    pub fn left_right() -> Self {
        Edges {
            left: true,
            right: true,
            ..Edges::default()
        }
    }

    fn to_cli_value(self) -> Option<String> {
        let mut parts = Vec::with_capacity(4);
        if self.left {
            parts.push("left");
        }
        if self.top {
            parts.push("top");
        }
        if self.right {
            parts.push("right");
        }
        if self.bottom {
            parts.push("bottom");
        }
        (!parts.is_empty()).then(|| parts.join(","))
    }
}

/// Full option set covering unpaper's deskew, border scan/align/margin, and
/// black/gray/noise/blur filters/thresholds (`man unpaper`) — the subset
/// scantpaper's own `unpaper.py` dialog exposes (its `layout`/`output-pages`/
/// `direction` options are document-layout concerns handled elsewhere in
/// scanrpaper, not per-cleanup settings, so aren't mirrored here).
/// `Default` matches unpaper's own defaults: every filter runs unless
/// explicitly disabled via a `--no-*` flag, and border-align is off (no
/// edges selected) until the user picks one.
#[derive(Debug, Clone, Copy)]
pub struct UnpaperOptions {
    pub deskew: bool,
    pub deskew_scan_direction: Edges,
    pub blackfilter: bool,
    pub grayfilter: bool,
    pub noisefilter: bool,
    pub blurfilter: bool,
    pub border_scan: bool,
    pub border_align: Edges,
    /// (vertical, horizontal) distance to keep from the sheet edge when
    /// aligning a border area — only meaningful when `border_align` is
    /// non-empty.
    pub border_margin: (f64, f64),
    pub white_threshold: f64,
    pub black_threshold: f64,
    /// Whether to auto-detect the page mask around unpaper's
    /// `--mask-scan-point` (which defaults to the whole sheet under
    /// unpaper's own default `--layout single`, so this is meaningful even
    /// though scanrpaper never passes `--layout` itself). `--mask` masks
    /// set explicitly would still apply if disabled — scanrpaper never
    /// sets any, so disabling this effectively turns off masking entirely.
    pub mask_scan: bool,
    /// Whether to auto-center each detected mask. Only has an effect when
    /// `--layout` is in play, which — per unpaper's own default (`single`,
    /// `man unpaper`) — it always implicitly is here.
    pub mask_center: bool,
}

impl Default for UnpaperOptions {
    fn default() -> Self {
        UnpaperOptions {
            deskew: true,
            deskew_scan_direction: Edges::left_right(),
            blackfilter: true,
            grayfilter: true,
            noisefilter: true,
            blurfilter: true,
            border_scan: true,
            border_align: Edges::default(),
            border_margin: (0.0, 0.0),
            white_threshold: 0.9,
            black_threshold: 0.33,
            mask_scan: true,
            mask_center: true,
        }
    }
}

/// Runs `image` through `unpaper` with `options`, returning the cleaned
/// result. Not part of the non-destructive parameter pipeline in
/// `document.rs` — unlike crop/rotation/adjustments, unpaper's output can't
/// be meaningfully re-parametrized as a few numeric fields, so callers
/// treat this as a one-shot transform (see `Document::apply_unpaper`).
pub fn clean(image: &DynamicImage, options: &UnpaperOptions) -> Result<DynamicImage, UnpaperError> {
    tracing::info!("running unpaper");
    let (in_path, out_path) = temp_paths();
    let result = clean_inner(image, options, &in_path, &out_path);
    let _ = std::fs::remove_file(&in_path);
    let _ = std::fs::remove_file(&out_path);
    match &result {
        Ok(_) => tracing::info!("unpaper finished"),
        Err(err) => tracing::error!("unpaper failed: {err}"),
    }
    result
}

fn clean_inner(
    image: &DynamicImage,
    options: &UnpaperOptions,
    in_path: &Path,
    out_path: &Path,
) -> Result<DynamicImage, UnpaperError> {
    let mut in_file = std::fs::File::create(in_path).map_err(UnpaperError::WriteInput)?;
    write_classic_pnm(image, &mut in_file)?;
    drop(in_file);

    let mut command = Command::new("unpaper");
    if !options.deskew {
        command.arg("--no-deskew");
    } else if let Some(direction) = options.deskew_scan_direction.to_cli_value() {
        command.arg("--deskew-scan-direction").arg(direction);
    }
    if !options.blackfilter {
        command.arg("--no-blackfilter");
    }
    if !options.grayfilter {
        command.arg("--no-grayfilter");
    }
    if !options.noisefilter {
        command.arg("--no-noisefilter");
    }
    if !options.blurfilter {
        command.arg("--no-blurfilter");
    }
    if !options.mask_scan {
        command.arg("--no-mask-scan");
    }
    if !options.mask_center {
        command.arg("--no-mask-center");
    }
    if !options.border_scan {
        command.arg("--no-border-scan");
    }
    if let Some(align) = options.border_align.to_cli_value() {
        let (vertical, horizontal) = options.border_margin;
        command
            .arg("--border-align")
            .arg(align)
            .arg("--border-margin")
            .arg(format!("{vertical},{horizontal}"));
    }
    command
        .arg("--white-threshold")
        .arg(options.white_threshold.to_string())
        .arg("--black-threshold")
        .arg(options.black_threshold.to_string());
    command.arg("--overwrite").arg(in_path).arg(out_path);

    let output = command.output().map_err(UnpaperError::Spawn)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(UnpaperError::ToolFailed { stderr });
    }

    image::open(out_path).map_err(UnpaperError::Decode)
}

/// Writes `image` as a classic binary PGM/PPM (`P5`/`P6`), the only PNM
/// variants `unpaper` accepts (per its `man` page: `.pbm`/`.pgm`/`.ppm`).
/// `image`'s own `DynamicImage::write_to(..., ImageFormat::Pnm)` picks its
/// "Dynamic" header strategy by default, which for an 8-bit grayscale
/// image (e.g. a page with `Adjustments::threshold` applied) writes the
/// newer arbitrary-map `P7`/PAM format instead — `unpaper` doesn't accept
/// that, so the subtype must be chosen explicitly (same fix as `djvu.rs`'s
/// `write_classic_pnm`, discovered there first).
fn write_classic_pnm(
    image: &DynamicImage,
    writer: &mut impl std::io::Write,
) -> Result<(), UnpaperError> {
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
    result.map_err(UnpaperError::Encode)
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

#[cfg(test)]
mod unpaper_pipeline_probe {
    use super::{Edges, UnpaperOptions, clean};

    fn fixture() -> image::DynamicImage {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        image::open(path).expect("open fixture")
    }

    /// CI/local smoke test — no real scanner needed. Runs the real `unpaper`
    /// binary with its own defaults (deskew + all filters, no border-align)
    /// against a small synthetic page and confirms it succeeds and returns
    /// a decodable image.
    #[test]
    fn cleans_sample_with_default_options() {
        let result = clean(&fixture(), &UnpaperOptions::default());
        let cleaned = result.expect("unpaper should accept the default flag set");
        assert!(cleaned.width() > 0 && cleaned.height() > 0);
    }

    /// Exercises every flag added beyond the original 3-option v1 subset
    /// (`grayfilter`/`blurfilter`/`border_scan`/`border_align`+`border_margin`/
    /// `deskew_scan_direction`/thresholds/`mask_scan`/`mask_center`) in one
    /// non-default combination, confirming `unpaper` accepts the full flag
    /// set this module can build.
    #[test]
    fn cleans_sample_with_full_option_set() {
        let options = UnpaperOptions {
            deskew: true,
            deskew_scan_direction: Edges {
                left: true,
                top: true,
                right: false,
                bottom: false,
            },
            blackfilter: false,
            grayfilter: false,
            noisefilter: false,
            blurfilter: false,
            border_scan: false,
            border_align: Edges {
                left: true,
                top: true,
                right: true,
                bottom: true,
            },
            border_margin: (5.0, 5.0),
            white_threshold: 0.8,
            black_threshold: 0.4,
            mask_scan: false,
            mask_center: false,
        };

        let result = clean(&fixture(), &options);
        let cleaned = result.expect("unpaper should accept the full flag set");
        assert!(cleaned.width() > 0 && cleaned.height() > 0);
    }
}
