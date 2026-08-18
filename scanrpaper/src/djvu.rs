// SPDX-License-Identifier: GPL-3.0-only

//! DjVu export via the external `djvulibre` tools (`c44`, `djvm`,
//! `djvused`) — matching scantpaper's own shell-out approach; DjVu has no
//! meaningful Rust library to bind against. See `ai-docs/tech-stack.md`.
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

/// Compresses each page (always via `c44`'s IW44 encoder — see
/// `ai-docs/gaps.md` for why `cjb2`'s bitonal encoder isn't used even for
/// already-thresholded pages) and merges them into one DjVu document.
/// `on_progress` is called with the fraction of pages compressed so far
/// (real per-page progress, each page its own `c44` subprocess call) —
/// pass `&mut |_| {}` to ignore.
pub fn write_djvu(
    pages: &[DynamicImage],
    dpi: f32,
    path: &Path,
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), DjvuError> {
    if pages.is_empty() {
        return Err(DjvuError::NoPages);
    }

    let total = pages.len();
    let mut page_files = Vec::with_capacity(total);
    let result = (|| {
        for (index, image) in pages.iter().enumerate() {
            page_files.push(compress_page(image, dpi)?);
            on_progress((index + 1) as f32 / total as f32);
        }
        merge_pages(&page_files, path)
    })();

    for file in &page_files {
        let _ = std::fs::remove_file(file);
    }
    result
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

fn compress_page(image: &DynamicImage, dpi: f32) -> Result<PathBuf, DjvuError> {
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
pub fn add_text_layer(
    djvu_path: &Path,
    pages: &[DynamicImage],
    dpi: f32,
    language: &str,
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), DjvuError> {
    let (image_pdf, ocr_pdf) = temp_pair("djvu-ocr", "pdf", "ocr.pdf");
    let result = add_text_layer_inner(
        djvu_path,
        pages,
        dpi,
        language,
        &image_pdf,
        &ocr_pdf,
        on_progress,
    );
    let _ = std::fs::remove_file(&image_pdf);
    let _ = std::fs::remove_file(&ocr_pdf);
    result
}

const OCR_PHASE_WEIGHT: f32 = 0.7;

fn add_text_layer_inner(
    djvu_path: &Path,
    pages: &[DynamicImage],
    dpi: f32,
    language: &str,
    image_pdf: &Path,
    ocr_pdf: &Path,
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), DjvuError> {
    crate::export::write_pdf(pages, dpi, None, image_pdf, &mut |_| {})?;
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
        let sexp = text_page.to_djvu_sexp(dpi);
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
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        let Some(tag_end) = rest[start..].find('>') else {
            break;
        };
        let attrs = &rest[start..start + tag_end];
        let body_start = start + tag_end + 1;
        let Some(close_offset) = rest[body_start..].find(&close) else {
            break;
        };
        let body = &rest[body_start..body_start + close_offset];
        elements.push((attrs, body));
        rest = &rest[body_start + close_offset + close.len()..];
    }
    elements
}

fn attr_f32(tag: &str, name: &str) -> Option<f32> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = start + tag[start..].find('"')?;
    tag[start..end].parse().ok()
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
            &mut |fraction| compress_progress.push(fraction),
        )
        .expect("write_djvu");
        assert_eq!(
            compress_progress,
            vec![1.0],
            "single-page compress should report exactly one progress update, at 100%"
        );

        let mut text_layer_progress = Vec::new();
        add_text_layer(&djvu_path, &[image], 200.0, "eng", &mut |fraction| {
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
}
