// SPDX-License-Identifier: GPL-3.0-only

//! DjVu export via the external `djvulibre` tools (`c44`, `cjb2`, `djvm`,
//! `djvused`) — matching scantpaper's own shell-out approach; DjVu has no
//! meaningful Rust library to bind against. See `ai-docs/tech-stack.md`.
//! Each page is compressed via `cjb2` (bitonal JB2 encoder) if its pixels
//! are already pure black/white (e.g. `Adjustments::threshold` output),
//! `c44` (IW44 wavelet encoder) otherwise — matching scantpaper's own
//! per-page choice.
//!
//! The searchable text layer reuses the existing OCR-PDF pipeline
//! (`export::write_pdf` + `ocr::add_text_layer`) rather than binding
//! tesseract a second time: word/line/paragraph boxes are recovered from
//! the OCR'd PDF via `pdftotext -bbox-layout` (poppler-utils), converted
//! to DjVu's text sexp format, and embedded with `djvused`'s `set-txt`.
//!
//! This does blocking subprocess calls and blocking file I/O — like
//! `unpaper.rs`/`ocr.rs`, must only run on a blocking-friendly thread.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use image::codecs::pnm::{PnmEncoder, PnmSubtype, SampleEncoding};
use image::{DynamicImage, ImageEncoder};

/// PDF/PostScript points per inch — the unit `pdftotext -bbox-layout` reports
/// word-box coordinates in, converted to pixels via `dpi` in
/// `TextPage::to_djvu_sexp`. Matches `export.rs`'s `MM_PER_INCH` naming
/// convention for the equivalent millimeter conversion factor.
const POINTS_PER_INCH: f32 = 72.0;

/// Everything that can go wrong writing a DjVu document or embedding its
/// text layer. Wraps `export::ExportError`/`ocr::OcrError` transparently
/// (both stages reuse those modules' own pipelines) rather than
/// re-stringifying them, so a caller matching on the underlying cause
/// still can.
#[derive(Debug, thiserror::Error)]
pub enum DjvuError {
    #[error("no pages to export")]
    NoPages,
    #[error("failed to write temp PNM input file: {0}")]
    WriteInput(#[source] std::io::Error),
    #[error("failed to encode image as PNM: {0}")]
    Encode(#[source] image::ImageError),
    #[error("failed to run c44: {0}")]
    SpawnC44(#[source] std::io::Error),
    #[error("c44 failed: {stderr}")]
    C44Failed { stderr: String },
    #[error("failed to run cjb2: {0}")]
    SpawnCjb2(#[source] std::io::Error),
    #[error("cjb2 failed: {stderr}")]
    Cjb2Failed { stderr: String },
    #[error("failed to run djvm: {0}")]
    SpawnDjvm(#[source] std::io::Error),
    #[error("djvm failed: {stderr}")]
    DjvmFailed { stderr: String },
    #[error("failed to run pdftotext: {0}")]
    SpawnPdftotext(#[source] std::io::Error),
    #[error("pdftotext failed: {stderr}")]
    PdftotextFailed { stderr: String },
    #[error("failed to write temp hidden-text file: {0}")]
    WriteText(#[source] std::io::Error),
    #[error("failed to write temp metadata file: {0}")]
    WriteMetadata(#[source] std::io::Error),
    #[error("failed to run djvused: {0}")]
    SpawnDjvused(#[source] std::io::Error),
    #[error("djvused failed on page {page}: {stderr}")]
    DjvusedFailed { page: usize, stderr: String },
    #[error(transparent)]
    Export(#[from] crate::export::ExportError),
    #[error(transparent)]
    Ocr(#[from] crate::ocr::OcrError),
}

/// True if the djvulibre tools are on `$PATH`. `djvm` stands in for the
/// whole set — they're installed together as one package everywhere that
/// matters, same single-binary-check precedent as `unpaper::is_available`.
/// Checks that the process could be *spawned*, not its exit status:
/// unlike `unpaper`/`ocrmypdf`, `djvm` has no invocation (`--version`,
/// `--help`, or no args at all) that exits 0 — it always prints its usage
/// text and exits 1 unless given a real command. `Command::output()`
/// itself only fails (`Err`) when the binary can't be found/executed, so
/// that's the actual signal to check here.
pub fn is_available() -> bool {
    Command::new("djvm").output().is_ok()
}

/// Compresses each page (`cjb2` for pixel-content-detected bitonal pages,
/// `c44` otherwise — see `compress_page`) and merges them into one DjVu
/// document. `on_progress` is called with the fraction of pages
/// compressed so far (real per-page progress, each page its own `c44`/
/// `cjb2` subprocess call) — pass `&mut |_| {}` to ignore.
pub fn write_djvu(
    pages: &[DynamicImage],
    dpi: f32,
    path: &Path,
    metadata: &crate::export::DocumentMetadata,
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), DjvuError> {
    if pages.is_empty() {
        return Err(DjvuError::NoPages);
    }
    tracing::info!("writing DjVu to {path:?} ({} page(s))", pages.len());

    let total = pages.len();
    let mut page_files = Vec::with_capacity(total);
    let result = (|| {
        for (index, image) in pages.iter().enumerate() {
            page_files.push(compress_page(image, dpi)?);
            on_progress((index + 1) as f32 / total as f32);
        }
        merge_pages(&page_files, path)?;
        set_metadata(path, metadata)
    })();

    for file in &page_files {
        let _ = std::fs::remove_file(file);
    }
    match &result {
        Ok(()) => tracing::info!("wrote DjVu to {path:?}"),
        Err(err) => tracing::error!("failed to write DjVu to {path:?}: {err}"),
    }
    result
}

/// Sets the document's Title/Author/Subject/Keywords via `djvused`'s
/// `set-meta`, applied to page 1 of the merged document (same `select N;
/// <command> <tmpfile>` shell-out shape as the per-page `set-txt` calls in
/// `add_text_layer_inner` — DjVu has no separate document-level metadata
/// slot distinct from a component page's). Fields left empty are simply
/// omitted from the metadata file rather than written as empty strings.
fn set_metadata(path: &Path, metadata: &crate::export::DocumentMetadata) -> Result<(), DjvuError> {
    let fields = [
        ("title", metadata.title.as_str()),
        ("author", metadata.author.as_str()),
        ("subject", metadata.subject.as_str()),
    ];
    let keywords = metadata.keywords.join(", ");
    let mut contents = String::new();
    for (key, value) in fields
        .into_iter()
        .chain(std::iter::once(("keywords", keywords.as_str())))
    {
        if value.is_empty() {
            continue;
        }
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        let _ = writeln!(contents, "{key}\t\"{escaped}\"");
    }
    if contents.is_empty() {
        return Ok(());
    }

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    let meta_path = std::env::temp_dir().join(format!(
        "scanrpaper-djvu-meta-{}-{unique}.djvused",
        std::process::id(),
    ));
    std::fs::write(&meta_path, contents).map_err(DjvuError::WriteMetadata)?;

    let script = format!("select 1; set-meta {}", meta_path.display());
    let output = Command::new("djvused")
        .arg(path)
        .arg("-e")
        .arg(&script)
        .arg("-s")
        .output();
    let _ = std::fs::remove_file(&meta_path);
    let output = output.map_err(DjvuError::SpawnDjvused)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(DjvuError::DjvusedFailed { page: 1, stderr });
    }
    Ok(())
}

/// Writes `image` as a classic binary PGM/PPM (`P5`/`P6`), the only PNM
/// variants `c44` (and `unpaper`) accept. `image`'s own
/// `DynamicImage::write_to(..., ImageFormat::Pnm)` picks its "Dynamic"
/// header strategy by default, which for an 8-bit grayscale image (e.g. a
/// page with `Adjustments::threshold` applied) writes the newer
/// arbitrary-map `P7`/PAM format instead — `c44` rejects that outright
/// ("Not a JPEG file: starts with 0x50 0x37"), so the subtype must be
/// chosen explicitly.
fn write_classic_pnm(
    image: &DynamicImage,
    writer: &mut impl std::io::Write,
) -> Result<(), DjvuError> {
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
    result.map_err(DjvuError::Encode)
}

/// Picks `cjb2` (bitonal JB2, better compression) when `image`'s pixels
/// are already pure black/white, `c44` (IW44 wavelet) otherwise — matching
/// scantpaper/gscan2pdf's own per-page choice (see `gaps.md` #2, now
/// closed). Detected from actual pixel content via `bitonal_pixels`, not
/// a separate "was thresholded" flag threaded through from
/// `Adjustments`: by the time a page reaches here it's just pixel data,
/// and content-detection also picks up any other genuinely bitonal
/// source, not only `Adjustments::threshold` output.
fn compress_page(image: &DynamicImage, dpi: f32) -> Result<PathBuf, DjvuError> {
    match bitonal_pixels(image) {
        Some(gray) => compress_bitonal_page(gray, dpi),
        None => compress_iw44_page(image, dpi),
    }
}

/// True if `image` is 8-bit grayscale with every sample exactly `0` or
/// `255` — the signature `document.rs`'s `Adjustments::threshold` leaves
/// behind (see its doc comment: darkest channel below cutoff -> `0`,
/// otherwise `255`), and the general "already-thresholded/black-and-white"
/// test scantpaper/gscan2pdf use to prefer `cjb2` over `c44`.
fn bitonal_pixels(image: &DynamicImage) -> Option<&image::GrayImage> {
    let DynamicImage::ImageLuma8(gray) = image else {
        return None;
    };
    gray.as_raw()
        .iter()
        .all(|&sample| sample == 0 || sample == 255)
        .then_some(gray)
}

fn compress_bitonal_page(gray: &image::GrayImage, dpi: f32) -> Result<PathBuf, DjvuError> {
    let (pbm_path, djvu_path) = temp_pair("page", "pbm", "djvu");

    let mut file = std::fs::File::create(&pbm_path).map_err(DjvuError::WriteInput)?;
    write_pbm(gray, &mut file).map_err(DjvuError::WriteInput)?;
    drop(file);

    let output = Command::new("cjb2")
        .arg("-dpi")
        .arg((dpi.round() as i32).to_string())
        .arg(&pbm_path)
        .arg(&djvu_path)
        .output()
        .map_err(DjvuError::SpawnCjb2)?;
    let _ = std::fs::remove_file(&pbm_path);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(DjvuError::Cjb2Failed { stderr });
    }
    Ok(djvu_path)
}

/// Writes `gray` as a binary PBM (`P4`), the 1-bit-per-pixel format
/// `cjb2` requires. Hand-rolled rather than via `image`'s own PNM
/// encoder: its `PnmSubtype::Bitmap` expects samples already scaled to
/// `0`/`1` (its `check_sample_values` rejects `0`/`255` against a
/// bitmap header's implied max value of `1` — confirmed by reading
/// `image`'s encoder source, not assumed), and hand-packing 8
/// pixels/byte MSB-first is a small enough format not to need fighting
/// that. PBM's `1` bit means black — the opposite sense of `image`'s own
/// `0` = black convention `Adjustments::threshold` produces — so bits
/// are inverted here, not just packed.
fn write_pbm(gray: &image::GrayImage, writer: &mut impl std::io::Write) -> std::io::Result<()> {
    let (width, height) = (gray.width(), gray.height());
    writeln!(writer, "P4")?;
    writeln!(writer, "{width} {height}")?;
    let row_bytes = (width as usize).div_ceil(8);
    let mut row = vec![0u8; row_bytes];
    for y in 0..height {
        row.fill(0);
        for x in 0..width {
            if gray.get_pixel(x, y).0[0] == 0 {
                row[x as usize / 8] |= 0x80 >> (x % 8);
            }
        }
        writer.write_all(&row)?;
    }
    Ok(())
}

fn compress_iw44_page(image: &DynamicImage, dpi: f32) -> Result<PathBuf, DjvuError> {
    let (pnm_path, djvu_path) = temp_pair("page", "pnm", "djvu");

    let mut file = std::fs::File::create(&pnm_path).map_err(DjvuError::WriteInput)?;
    write_classic_pnm(image, &mut file)?;
    drop(file);

    let output = Command::new("c44")
        .arg("-dpi")
        .arg((dpi.round() as i32).to_string())
        .arg(&pnm_path)
        .arg(&djvu_path)
        .output()
        .map_err(DjvuError::SpawnC44)?;
    let _ = std::fs::remove_file(&pnm_path);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(DjvuError::C44Failed { stderr });
    }
    Ok(djvu_path)
}

fn merge_pages(page_files: &[PathBuf], path: &Path) -> Result<(), DjvuError> {
    let output = Command::new("djvm")
        .arg("-c")
        .arg(path)
        .args(page_files)
        .output()
        .map_err(DjvuError::SpawnDjvm)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(DjvuError::DjvmFailed { stderr });
    }
    Ok(())
}

/// Embeds a searchable text layer into an already-written DjVu document,
/// by running `pages` through the existing OCR-PDF pipeline and converting
/// the resulting word boxes to DjVu's text sexp format. `pages`/`dpi` must
/// be the same page images `djvu_path` was built from.
///
/// `on_progress` is called with the fraction complete across this
/// function's two real per-page phases — OCR (`ocr::add_text_layer`,
/// weighted 0.0..0.7, since it dominates wall-clock) and embedding each
/// page's text zones via `djvused` (weighted 0.7..1.0) — skipping the
/// fast internal image-only-PDF write in between, which isn't worth its
/// own visible phase. Pass `&mut |_| {}` to ignore.
/// `stored_text_layers`, if given a `Some(words)` at a page's index, uses
/// those words to build that page's DjVu text zones instead of the fresh
/// OCR result for it — the export half of `gaps.md` #10's text-layer
/// editor, so a correction made there actually shows up in the exported
/// DjVu. OCR still runs across every page regardless (skipping it
/// per-page would mean juggling `ocrmypdf --pages` ranges for no real
/// benefit here — the fresh result for a page with a stored layer is
/// simply computed and then discarded, a known inefficiency, not a
/// correctness issue). An empty slice (or one shorter than `pages`, as
/// existing callers with no text-layer editor use pass) behaves exactly
/// as before: every page uses its fresh OCR result.
pub fn add_text_layer(
    djvu_path: &Path,
    pages: &[DynamicImage],
    dpi: f32,
    language: &str,
    stored_text_layers: &[Option<Vec<crate::document::TextWord>>],
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), DjvuError> {
    let temp_pdfs = temp_pair("djvu-ocr", "pdf", "ocr.pdf");
    let result = add_text_layer_inner(
        djvu_path,
        pages,
        dpi,
        language,
        stored_text_layers,
        &temp_pdfs,
        on_progress,
    );
    let _ = std::fs::remove_file(&temp_pdfs.0);
    let _ = std::fs::remove_file(&temp_pdfs.1);
    result
}

const OCR_PHASE_WEIGHT: f32 = 0.7;

fn add_text_layer_inner(
    djvu_path: &Path,
    pages: &[DynamicImage],
    dpi: f32,
    language: &str,
    stored_text_layers: &[Option<Vec<crate::document::TextWord>>],
    (image_pdf, ocr_pdf): &(PathBuf, PathBuf),
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), DjvuError> {
    crate::export::write_pdf(
        pages,
        dpi,
        None,
        image_pdf,
        &crate::export::DocumentMetadata::default(),
        &[],
        &mut |_| {},
    )?;
    crate::ocr::add_text_layer(image_pdf, ocr_pdf, language, pages.len(), &mut |fraction| {
        on_progress(fraction * OCR_PHASE_WEIGHT);
    })?;

    let output = Command::new("pdftotext")
        .arg("-bbox-layout")
        .arg(ocr_pdf)
        .arg("-")
        .output()
        .map_err(DjvuError::SpawnPdftotext)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(DjvuError::PdftotextFailed { stderr });
    }
    let bbox_xml = String::from_utf8_lossy(&output.stdout);
    let text_pages = parse_bbox_pages(&bbox_xml);

    // Per-call unique counter, not just pid+page-index: two concurrent
    // `add_text_layer` calls (e.g. two tests running in parallel) on their
    // first page would otherwise both compute the exact same txt_path and
    // race each other's write/remove.
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let embed_total = text_pages.len();
    for (index, text_page) in text_pages.iter().enumerate() {
        let stored = stored_text_layers
            .get(index)
            .and_then(|words| words.as_ref());
        let sexp = match (stored, pages.get(index)) {
            (Some(words), Some(page)) => {
                stored_words_to_djvu_sexp(words, page.width(), page.height())
            }
            (Some(_), None) | (None, _) => text_page.to_djvu_sexp(dpi),
        };
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let txt_path = std::env::temp_dir().join(format!(
            "scanrpaper-djvu-txt-{}-{unique}-{index}.djvused",
            std::process::id(),
        ));
        std::fs::write(&txt_path, sexp).map_err(DjvuError::WriteText)?;

        let page_number = index + 1;
        let script = format!("select {page_number}; set-txt {}", txt_path.display());
        let output = Command::new("djvused")
            .arg(djvu_path)
            .arg("-e")
            .arg(&script)
            .arg("-s")
            .output();
        let _ = std::fs::remove_file(&txt_path);
        let output = output.map_err(DjvuError::SpawnDjvused)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            return Err(DjvuError::DjvusedFailed {
                page: page_number,
                stderr,
            });
        }
        if embed_total > 0 {
            on_progress(
                OCR_PHASE_WEIGHT
                    + (1.0 - OCR_PHASE_WEIGHT) * (index + 1) as f32 / embed_total as f32,
            );
        }
    }
    Ok(())
}

struct TextWord {
    x_min: f32,
    y_min: f32,
    x_max: f32,
    y_max: f32,
    text: String,
}

struct TextLine {
    x_min: f32,
    y_min: f32,
    x_max: f32,
    y_max: f32,
    words: Vec<TextWord>,
}

struct TextPara {
    x_min: f32,
    y_min: f32,
    x_max: f32,
    y_max: f32,
    lines: Vec<TextLine>,
}

struct TextPage {
    width_pt: f32,
    height_pt: f32,
    paras: Vec<TextPara>,
}

impl TextPage {
    /// Converts to DjVu's hidden-text sexp format: `page > para > line >
    /// word`, mirroring the `block`/`line`/`word` hierarchy
    /// `pdftotext -bbox-layout` reports (DjVu has no `block` zone type, so
    /// blocks map to `para` — see `reference/gscan2pdf`'s
    /// `Bboxtree::to_djvu_txt`, which recognizes the same
    /// page/column/para/line/word set). Points -> pixels (via `dpi`,
    /// expected to already be baked into the *same* `dpi` this page's
    /// DjVu image was compressed at) and top-left -> DjVu's bottom-left
    /// origin.
    fn to_djvu_sexp(&self, dpi: f32) -> String {
        let scale = dpi / POINTS_PER_INCH;
        let width_px = (self.width_pt * scale).round() as i32;
        let height_px = (self.height_pt * scale).round() as i32;
        let to_px = |x_min: f32, y_min: f32, x_max: f32, y_max: f32| -> (i32, i32, i32, i32) {
            let x1 = (x_min * scale).round() as i32;
            let x2 = (x_max * scale).round() as i32;
            let y1 = height_px - (y_max * scale).round() as i32;
            let y2 = height_px - (y_min * scale).round() as i32;
            (x1, y1, x2, y2)
        };

        let mut sexp = format!("(page 0 0 {width_px} {height_px}\n");
        for para in &self.paras {
            let (px1, py1, px2, py2) = to_px(para.x_min, para.y_min, para.x_max, para.y_max);
            let _ = writeln!(sexp, " (para {px1} {py1} {px2} {py2}");
            for line in &para.lines {
                let (lx1, ly1, lx2, ly2) = to_px(line.x_min, line.y_min, line.x_max, line.y_max);
                let _ = writeln!(sexp, "  (line {lx1} {ly1} {lx2} {ly2}");
                for word in &line.words {
                    let (wx1, wy1, wx2, wy2) =
                        to_px(word.x_min, word.y_min, word.x_max, word.y_max);
                    let escaped = word.text.replace('\\', "\\\\").replace('"', "\\\"");
                    let _ = writeln!(sexp, "   (word {wx1} {wy1} {wx2} {wy2} \"{escaped}\")");
                }
                sexp.push_str("  )\n");
            }
            sexp.push_str(" )\n");
        }
        sexp.push_str(")\n");
        sexp
    }
}

/// Builds a DjVu hidden-text sexp directly from a stored, possibly
/// user-corrected `document::TextWord` list — see `add_text_layer`'s doc
/// comment. Already in page-pixel coordinates (`ocr::word_boxes` derives
/// them from the same page image DjVu compresses, unlike `TextPage`'s
/// PDF-point coordinates, which need `dpi`-scaling) — only the
/// top-left-to-bottom-left origin flip is needed. No para/line grouping:
/// `TextWord` is a flat per-word list with no block/line structure
/// (unlike `TextPage`, built from `pdftotext -bbox-layout`'s hierarchy),
/// so every word becomes its own single-word `line` zone directly under
/// `page` — DjVu's text search/selection behaves the same either way,
/// only the zone tree's shape differs.
fn stored_words_to_djvu_sexp(
    words: &[crate::document::TextWord],
    width_px: u32,
    height_px: u32,
) -> String {
    let mut sexp = format!("(page 0 0 {width_px} {height_px}\n");
    for word in words {
        // Clamped into the page: a stored text layer comes back from the
        // manifest on disk and can be user-edited, so a box hanging off
        // the page (or `x + width` overflowing) must not wrap into
        // negative or garbage DjVu coordinates.
        let x1 = word.x.min(width_px);
        let x2 = word.x.saturating_add(word.width).min(width_px);
        let top = word.y.min(height_px);
        let bottom = word.y.saturating_add(word.height).min(height_px);
        // DjVu's origin is bottom-left; both are <= height_px, so no underflow.
        let y1 = height_px - bottom;
        let y2 = height_px - top;
        let escaped = word.text.replace('\\', "\\\\").replace('"', "\\\"");
        let _ = writeln!(sexp, " (line {x1} {y1} {x2} {y2}");
        let _ = writeln!(sexp, "  (word {x1} {y1} {x2} {y2} \"{escaped}\")");
        sexp.push_str(" )\n");
    }
    sexp.push_str(")\n");
    sexp
}

/// Parses `pdftotext -bbox-layout`'s fixed, self-produced output format
/// (`page > flow > block > line > word`; `flow` is skipped, DjVu's zone
/// tree has no equivalent). No XML crate — this is a small, entirely-
/// controlled format (we generate the input via our own `pdftotext` call
/// above), not arbitrary untrusted XML. Lines/paragraphs with no words
/// (a layout quirk poppler occasionally emits) are dropped rather than
/// embedded as empty zones.
fn parse_bbox_pages(xml: &str) -> Vec<TextPage> {
    extract_elements(xml, "page")
        .into_iter()
        .map(|(page_tag, page_body)| {
            let width_pt = attr_f32(page_tag, "width").unwrap_or(0.0);
            let height_pt = attr_f32(page_tag, "height").unwrap_or(0.0);
            let paras = extract_elements(page_body, "block")
                .into_iter()
                .filter_map(|(block_tag, block_body)| {
                    let lines = extract_elements(block_body, "line")
                        .into_iter()
                        .filter_map(|(line_tag, line_body)| {
                            let words = extract_elements(line_body, "word")
                                .into_iter()
                                .map(|(word_tag, word_body)| TextWord {
                                    x_min: attr_f32(word_tag, "xMin").unwrap_or(0.0),
                                    y_min: attr_f32(word_tag, "yMin").unwrap_or(0.0),
                                    x_max: attr_f32(word_tag, "xMax").unwrap_or(0.0),
                                    y_max: attr_f32(word_tag, "yMax").unwrap_or(0.0),
                                    text: unescape_xml(word_body),
                                })
                                .collect::<Vec<_>>();
                            if words.is_empty() {
                                return None;
                            }
                            Some(TextLine {
                                x_min: attr_f32(line_tag, "xMin").unwrap_or(0.0),
                                y_min: attr_f32(line_tag, "yMin").unwrap_or(0.0),
                                x_max: attr_f32(line_tag, "xMax").unwrap_or(0.0),
                                y_max: attr_f32(line_tag, "yMax").unwrap_or(0.0),
                                words,
                            })
                        })
                        .collect::<Vec<_>>();
                    if lines.is_empty() {
                        return None;
                    }
                    Some(TextPara {
                        x_min: attr_f32(block_tag, "xMin").unwrap_or(0.0),
                        y_min: attr_f32(block_tag, "yMin").unwrap_or(0.0),
                        x_max: attr_f32(block_tag, "xMax").unwrap_or(0.0),
                        y_max: attr_f32(block_tag, "yMax").unwrap_or(0.0),
                        lines,
                    })
                })
                .collect();
            TextPage {
                width_pt,
                height_pt,
                paras,
            }
        })
        .collect()
}

/// Extracts every non-nested `<tag ...>body</tag>` element from `text`
/// (siblings of the same tag name only — none of `page`/`block`/`line`/
/// `word` nest within themselves in `pdftotext -bbox-layout` output), as
/// `(attrs, body)` pairs where `attrs` is the open tag's raw attribute
/// text and `body` is the raw inner content.
fn extract_elements<'a>(text: &'a str, tag: &str) -> Vec<(&'a str, &'a str)> {
    let open = format!("<{tag} ");
    let close = format!("</{tag}>");
    let mut elements = Vec::new();
    // `split_once` rather than `find` + byte-index slicing: it can't
    // panic on an index inside a multi-byte character, whatever text
    // `pdftotext` emits.
    let mut rest = text;
    while let Some((_, after_open)) = rest.split_once(open.as_str()) {
        let Some((attrs, after_attrs)) = after_open.split_once('>') else {
            break;
        };
        let Some((body, after_close)) = after_attrs.split_once(close.as_str()) else {
            break;
        };
        elements.push((attrs, body));
        rest = after_close;
    }
    elements
}

fn attr_f32(tag: &str, name: &str) -> Option<f32> {
    let needle = format!("{name}=\"");
    let (_, after) = tag.split_once(needle.as_str())?;
    let (value, _) = after.split_once('"')?;
    value.parse().ok()
}

fn unescape_xml(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn temp_pair(prefix: &str, ext_a: &str, ext_b: &str) -> (PathBuf, PathBuf) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let temp_dir = std::env::temp_dir();
    (
        temp_dir.join(format!("scanrpaper-{prefix}-{pid}-{unique}-a.{ext_a}")),
        temp_dir.join(format!("scanrpaper-{prefix}-{pid}-{unique}-b.{ext_b}")),
    )
}

#[cfg(test)]
mod stored_words_sexp_probe {
    use super::stored_words_to_djvu_sexp;
    use crate::document::TextWord;

    fn word(x: u32, y: u32, width: u32, height: u32) -> TextWord {
        TextWord {
            text: "w".to_string(),
            x,
            y,
            width,
            height,
            confidence: 90.0,
        }
    }

    #[test]
    fn an_in_page_word_flips_to_a_bottom_left_origin() {
        let sexp = stored_words_to_djvu_sexp(&[word(10, 20, 30, 5)], 100, 200);
        assert!(sexp.contains("(word 10 175 40 180 \"w\")"), "{sexp}");
    }

    /// A box hanging off the page, and one whose `x + width` would
    /// overflow `u32`, both stay inside `0..=width`/`0..=height`
    /// instead of wrapping to negative or huge coordinates.
    #[test]
    fn off_page_and_overflowing_boxes_are_clamped_into_the_page() {
        let sexp = stored_words_to_djvu_sexp(
            &[word(90, 190, 50, 50), word(u32::MAX - 1, 0, 10, 10)],
            100,
            200,
        );
        assert!(sexp.contains("(word 90 0 100 10 \"w\")"), "{sexp}");
        assert!(sexp.contains("(word 100 190 100 200 \"w\")"), "{sexp}");
        assert!(!sexp.contains('-'), "no negative coordinates: {sexp}");
    }
}

#[cfg(test)]
mod text_layout {
    use super::parse_bbox_pages;

    /// Two `<block>`s each holding two `<line>`s should round-trip into
    /// two `para` zones of two `line` zones apiece — not collapsed into
    /// one flat `line` covering the whole page, which is what this
    /// module replaced.
    #[test]
    fn groups_words_by_line_and_paragraph() {
        let xml = r#"
<doc>
 <page width="200.0" height="100.0">
  <flow>
   <block xMin="0" yMin="0" xMax="100" yMax="40">
    <line xMin="0" yMin="0" xMax="50" yMax="20">
     <word xMin="0" yMin="0" xMax="20" yMax="20">Hello</word>
     <word xMin="25" yMin="0" xMax="50" yMax="20">World</word>
    </line>
    <line xMin="0" yMin="20" xMax="40" yMax="40">
     <word xMin="0" yMin="20" xMax="40" yMax="40">Second</word>
    </line>
   </block>
   <block xMin="0" yMin="50" xMax="60" yMax="70">
    <line xMin="0" yMin="50" xMax="60" yMax="70">
     <word xMin="0" yMin="50" xMax="60" yMax="70">Other</word>
    </line>
   </block>
  </flow>
 </page>
</doc>
"#;
        let pages = parse_bbox_pages(xml);
        assert_eq!(pages.len(), 1);
        let page = &pages[0];
        assert_eq!(page.paras.len(), 2, "expected two paragraph zones");
        assert_eq!(
            page.paras[0].lines.len(),
            2,
            "expected two lines in the first paragraph"
        );
        assert_eq!(page.paras[0].lines[0].words.len(), 2);
        assert_eq!(page.paras[0].lines[1].words.len(), 1);
        assert_eq!(page.paras[1].lines.len(), 1);

        let sexp = page.to_djvu_sexp(72.0);
        assert_eq!(sexp.matches("(para").count(), 2);
        assert_eq!(sexp.matches("(line").count(), 3);
        assert_eq!(sexp.matches("(word").count(), 4);
    }
}

#[cfg(test)]
mod bitonal_compression_probe {
    use super::{bitonal_pixels, write_djvu, write_pbm};
    use image::DynamicImage;
    use std::process::Command;

    #[test]
    fn detects_pure_black_and_white_luma8_as_bitonal() {
        let image = DynamicImage::ImageLuma8(image::GrayImage::from_fn(4, 4, |x, _| {
            image::Luma([if x % 2 == 0 { 0 } else { 255 }])
        }));
        assert!(bitonal_pixels(&image).is_some());
    }

    #[test]
    fn a_single_midtone_pixel_disqualifies_a_page_as_bitonal() {
        let mut gray = image::GrayImage::from_pixel(4, 4, image::Luma([0]));
        gray.put_pixel(1, 1, image::Luma([128]));
        assert!(bitonal_pixels(&DynamicImage::ImageLuma8(gray)).is_none());
    }

    #[test]
    fn color_images_are_never_bitonal_regardless_of_pixel_values() {
        let rgb = image::RgbImage::from_pixel(4, 4, image::Rgb([0, 0, 0]));
        assert!(bitonal_pixels(&DynamicImage::ImageRgb8(rgb)).is_none());
    }

    /// Round-trips a hand-built pattern through `write_pbm` and back via
    /// `image`'s own PBM (P4) decoder — confirms the hand-packed bits
    /// land in the right place (including a non-byte-aligned width, which
    /// exercises the row-padding path) and that PBM's `1` = black is
    /// correctly inverted from `image`'s `0` = black convention.
    #[test]
    fn write_pbm_round_trips_through_images_own_pbm_decoder() {
        // 5px wide: not a multiple of 8, so each row needs one padding
        // bit — the case most likely to break an off-by-one in packing.
        let gray = image::GrayImage::from_fn(5, 3, |x, y| {
            image::Luma([if (x + y) % 2 == 0 { 0 } else { 255 }])
        });
        let mut pbm_bytes = Vec::new();
        write_pbm(&gray, &mut pbm_bytes).expect("write_pbm");

        let decoded = image::load_from_memory_with_format(&pbm_bytes, image::ImageFormat::Pnm)
            .expect("decode PBM back")
            .to_luma8();
        assert_eq!(decoded.dimensions(), gray.dimensions());
        for y in 0..gray.height() {
            for x in 0..gray.width() {
                assert_eq!(
                    decoded.get_pixel(x, y),
                    gray.get_pixel(x, y),
                    "mismatch at ({x}, {y})"
                );
            }
        }
    }

    /// A page whose pixels are already pure black/white must compress via
    /// `cjb2` (visible as an `Sjbz`/JB2 chunk in `djvudump`), while an
    /// ordinary grayscale page in the same document must still compress
    /// via `c44` (`BG44`/IW44 chunks) — proves `compress_page`'s
    /// per-page dispatch actually takes effect end to end, and that
    /// `djvm -c` accepts merging the two different encodings into one
    /// document (confirmed separately by hand before writing this test).
    #[test]
    fn mixed_bitonal_and_grayscale_pages_each_get_the_right_encoder() {
        let bitonal = DynamicImage::ImageLuma8(image::GrayImage::from_fn(64, 64, |x, y| {
            image::Luma([if (x / 8 + y / 8) % 2 == 0 { 0 } else { 255 }])
        }));
        let grayscale = DynamicImage::ImageLuma8(image::GrayImage::from_fn(64, 64, |x, _| {
            image::Luma([(x * 4) as u8])
        }));

        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let djvu_path = temp_dir.join(format!("scanrpaper-djvu-bitonal-test-{pid}.djvu"));

        write_djvu(
            &[bitonal, grayscale],
            200.0,
            &djvu_path,
            &crate::export::DocumentMetadata::default(),
            &mut |_| {},
        )
        .expect("write_djvu");

        let output = Command::new("djvudump")
            .arg(&djvu_path)
            .output()
            .expect("run djvudump");
        let dump = String::from_utf8_lossy(&output.stdout);
        assert!(
            dump.contains("Sjbz"),
            "expected a JB2 (Sjbz) chunk for the bitonal page, got:\n{dump}"
        );
        assert!(
            dump.contains("BG44"),
            "expected an IW44 (BG44) chunk for the grayscale page, got:\n{dump}"
        );

        let _ = std::fs::remove_file(&djvu_path);
    }
}

#[cfg(test)]
mod metadata_probe {
    use super::write_djvu;
    use std::process::Command;

    fn fixture() -> image::DynamicImage {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        image::open(path).expect("open fixture")
    }

    /// Confirms `write_djvu` -> `set_metadata` actually lands the
    /// Title/Author/Subject/Keywords in the document, not just that the
    /// `djvused set-meta` shell-out exits successfully — reads them back
    /// with `djvused -e "select 1; print-meta"`, `djvused`'s own
    /// metadata-read command.
    #[test]
    fn title_author_subject_and_keywords_round_trip_through_djvused() {
        let path = std::env::temp_dir().join(format!(
            "scanrpaper-djvu-metadata-test-{}.djvu",
            std::process::id()
        ));
        let metadata = crate::export::DocumentMetadata {
            title: "My Test Title".to_string(),
            author: "Jane Author".to_string(),
            subject: "A Test Subject".to_string(),
            keywords: vec!["alpha".to_string(), "beta".to_string()],
        };

        write_djvu(
            std::slice::from_ref(&fixture()),
            200.0,
            &path,
            &metadata,
            &mut |_| {},
        )
        .expect("write_djvu");

        let output = Command::new("djvused")
            .arg(&path)
            .arg("-e")
            .arg("select 1; print-meta")
            .output()
            .expect("run djvused print-meta");
        let printed = String::from_utf8_lossy(&output.stdout);

        assert!(
            printed.contains(r#"title	"My Test Title""#),
            "expected title in print-meta output, got:\n{printed}"
        );
        assert!(
            printed.contains(r#"author	"Jane Author""#),
            "expected author in print-meta output, got:\n{printed}"
        );
        assert!(
            printed.contains(r#"subject	"A Test Subject""#),
            "expected subject in print-meta output, got:\n{printed}"
        );
        assert!(
            printed.contains(r#"keywords	"alpha, beta""#),
            "expected keywords in print-meta output, got:\n{printed}"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// Empty `DocumentMetadata` (a fresh session's default) must not crash
    /// `write_djvu`, and `set_metadata`'s early return (all fields empty)
    /// must leave the document with no metadata section at all rather
    /// than an empty-but-present one.
    #[test]
    fn empty_metadata_is_skipped_without_error() {
        let path = std::env::temp_dir().join(format!(
            "scanrpaper-djvu-metadata-empty-test-{}.djvu",
            std::process::id()
        ));

        write_djvu(
            std::slice::from_ref(&fixture()),
            200.0,
            &path,
            &crate::export::DocumentMetadata::default(),
            &mut |_| {},
        )
        .expect("write_djvu");

        let output = Command::new("djvused")
            .arg(&path)
            .arg("-e")
            .arg("select 1; print-meta")
            .output()
            .expect("run djvused print-meta");
        let printed = String::from_utf8_lossy(&output.stdout);
        assert!(
            printed.trim().is_empty(),
            "expected no metadata for an all-empty DocumentMetadata, got:\n{printed}"
        );

        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod djvu_pipeline_probe {
    use super::{add_text_layer, write_djvu};
    use std::process::Command;

    /// CI/local smoke test — no real scanner needed. Exercises the full
    /// write-compress-merge -> OCR -> pdftotext-bbox -> embed pipeline
    /// against a fixture image with clean synthetic text, then confirms
    /// the text is actually extractable from the resulting DjVu via
    /// `djvutxt`.
    #[test]
    fn writes_and_ocrs_sample_djvu() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture).expect("open fixture");

        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let djvu_path = temp_dir.join(format!("scanrpaper-djvu-test-{pid}.djvu"));

        let mut compress_progress = Vec::new();
        write_djvu(
            std::slice::from_ref(&image),
            200.0,
            &djvu_path,
            &crate::export::DocumentMetadata::default(),
            &mut |fraction| compress_progress.push(fraction),
        )
        .expect("write_djvu");
        assert_eq!(
            compress_progress,
            vec![1.0],
            "single-page compress should report exactly one progress update, at 100%"
        );

        let mut text_layer_progress = Vec::new();
        add_text_layer(&djvu_path, &[image], 200.0, "eng", &[], &mut |fraction| {
            text_layer_progress.push(fraction);
        })
        .expect("add_text_layer");
        assert_eq!(
            text_layer_progress.last().copied(),
            Some(1.0),
            "text-layer embedding should finish at 100% progress"
        );

        let output = Command::new("djvutxt")
            .arg(&djvu_path)
            .output()
            .expect("run djvutxt");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.to_uppercase().contains("HELLO"),
            "expected extractable OCR text containing HELLO, got {text:?}"
        );

        let _ = std::fs::remove_file(&djvu_path);
    }

    /// The actual point of `gaps.md` #10's export wiring: a page with a
    /// stored (here, deliberately "corrected") `text_layer` must embed
    /// *that* text, not whatever fresh OCR would have produced — proven
    /// by using a word the real OCR pass could never produce
    /// ("XCORRECTEDX") and confirming it's what `djvutxt` extracts.
    #[test]
    fn a_stored_text_layer_overrides_the_fresh_ocr_result() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture).expect("open fixture");

        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let djvu_path = temp_dir.join(format!("scanrpaper-djvu-override-test-{pid}.djvu"));

        write_djvu(
            std::slice::from_ref(&image),
            200.0,
            &djvu_path,
            &crate::export::DocumentMetadata::default(),
            &mut |_| {},
        )
        .expect("write_djvu");

        let corrected = vec![crate::document::TextWord {
            text: "XCORRECTEDX".to_string(),
            x: 10,
            y: 10,
            width: 100,
            height: 30,
            confidence: 99.0,
        }];
        add_text_layer(
            &djvu_path,
            &[image],
            200.0,
            "eng",
            &[Some(corrected)],
            &mut |_| {},
        )
        .expect("add_text_layer");

        let output = Command::new("djvutxt")
            .arg(&djvu_path)
            .output()
            .expect("run djvutxt");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains("XCORRECTEDX"),
            "expected the stored correction, got {text:?}"
        );
        assert!(
            !text.to_uppercase().contains("HELLO"),
            "the fresh OCR result must not have been used instead: {text:?}"
        );

        let _ = std::fs::remove_file(&djvu_path);
    }
}
