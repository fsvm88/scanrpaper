// SPDX-License-Identifier: GPL-3.0-only

//! Image-only PDF export (Phase 4 adds an OCR text layer), plus plain
//! per-page image (PNG/JPEG) and multi-page TIFF export (Phase 6). PDF
//! writing goes through `printpdf` — see ADR 0003.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;
use printpdf::{
    BuiltinFont, Op, PdfDocument, PdfFontHandle, PdfPage, PdfParseErrorSeverity, PdfSaveOptions,
    Point, Pt, RawImage, Rect, TextItem, TextRenderingMode, XObjectTransform,
};
use tiff::encoder::{Compression, DeflateLevel, TiffEncoder, colortype};

/// PDF/DjVu document metadata (Title/Author/Subject/Keywords) — set by the
/// export settings modal (`app.rs`'s `dialog()`), sticky across sessions
/// via `Config`. Shared between `write_pdf` and `djvu::set_metadata` since
/// both formats expose the same fields.
#[derive(Debug, Clone, Default)]
pub struct DocumentMetadata {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: Vec<String>,
}

/// Everything that can go wrong writing a PDF/image/TIFF export or
/// encrypting a PDF.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("no pages to export")]
    NoPages,
    #[error("failed to create output file: {0}")]
    CreateFile(#[source] std::io::Error),
    #[error("failed to encode image: {0}")]
    Encode(#[source] image::ImageError),
    /// printpdf reports this as a bare message (`RawImage::from_dynamic_image`
    /// returns `Result<_, String>`), so there's no source error to keep.
    #[error("failed to embed image in PDF: {0}")]
    EmbedImage(String),
    #[error("failed to write PDF: {0}")]
    WritePdf(#[source] std::io::Error),
    #[error("failed to run qpdf: {0}")]
    SpawnQpdf(#[source] std::io::Error),
    #[error("qpdf failed: {stderr}")]
    EncryptFailed { stderr: String },
    #[error("failed to stage files for qpdf: {0}")]
    StageForQpdf(#[source] std::io::Error),
    #[error("failed to rename temp file into place: {0}")]
    Rename(#[source] std::io::Error),
    #[error("failed to create TIFF encoder: {0}")]
    CreateTiffEncoder(#[source] tiff::TiffError),
    #[error("failed to write TIFF page: {0}")]
    WriteTiffPage(#[source] tiff::TiffError),
}

/// `downsample_dpi`, if lower than `dpi` (the scan's native resolution),
/// shrinks each page's pixel data to that target resolution before
/// embedding — trading image quality for file size, same as scantpaper's
/// own downsample option (`page.py`'s `write_image_for_pdf`, which only
/// ever shrinks, never upsamples, and keeps the *physical* page size
/// unchanged by scaling pixels and DPI together). `None`, or a value that
/// isn't lower than `dpi`, embeds pages at native resolution unchanged.
///
/// `on_progress` is called with the fraction of pages written so far
/// (after each page, so `1/total` .. `1.0`) — real per-page progress,
/// unlike the single-subprocess-call OCR/encrypt steps callers may chain
/// after this. Pass `&mut |_| {}` to ignore.
///
/// `stored_text_layers`, if given a `Some(words)` at a page's index,
/// embeds those words as invisible (searchable/selectable, not visibly
/// rendered) text directly on that page — the PDF half of `gaps.md` #10's
/// export wiring, so a correction made in the text-layer editor actually
/// shows up in the exported PDF. `ocrmypdf` itself has no supported way
/// to accept externally-supplied OCR text as input (confirmed via
/// `ocrmypdf --help`, not assumed — `--sidecar` is output-only), so this
/// writes the invisible text layer directly via `printpdf` rather than
/// going through it, matching the shape of `ocrmypdf`'s own "sandwich"
/// mode (a real image page with an invisible text layer stacked on top).
/// Callers that then run `ocr::add_text_layer` over the result must pass
/// `--skip-text` (see that function) so `ocrmypdf` doesn't error out
/// finding text on a page it didn't produce itself, and instead passes
/// pre-text-layered pages through unchanged while still OCR'ing every
/// other page fresh. An empty slice (or one shorter than `pages`, as
/// every caller without a text-layer editor result passes) embeds no
/// invisible text — this behaves exactly as it always has.
pub fn write_pdf(
    pages: &[DynamicImage],
    dpi: f32,
    downsample_dpi: Option<f32>,
    path: &Path,
    metadata: &DocumentMetadata,
    stored_text_layers: &[Option<Vec<crate::document::TextWord>>],
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), ExportError> {
    let total = pages.len();
    tracing::info!("writing PDF to {path:?} ({total} page(s))");
    if pages.is_empty() {
        return Err(ExportError::NoPages);
    }

    let title = if metadata.title.is_empty() {
        "scanrpaper document"
    } else {
        &metadata.title
    };
    let mut doc = PdfDocument::new(title);
    doc.metadata.info.author = metadata.author.clone();
    doc.metadata.info.subject = metadata.subject.clone();
    doc.metadata.info.keywords = metadata.keywords.clone();

    let mut pdf_pages = Vec::with_capacity(total);
    for (index, image) in pages.iter().enumerate() {
        let (effective_image, effective_dpi) = effective_image_and_dpi(image, dpi, downsample_dpi);
        let (page_w_pt, page_h_pt) = page_size_pt(&effective_image, effective_dpi);
        let image_id = doc.add_image(&to_raw_image(effective_image)?);
        // The image is scaled to the page size ourselves rather than via
        // `dpi`: printpdf's own pixel->pt conversion (`Px::into_pt`) goes
        // through millimetres and lands a few 1e-5 pt off (900px @ 300dpi
        // -> 216.00002pt), so renderers at native DPI round the page up
        // by a pixel. With `no_auto_scale`, PDF's unit image square is
        // scaled by exactly `scale_x`/`scale_y` — the same numbers as the
        // page box, so the image fills its page exactly.
        let mut ops = vec![Op::UseXobject {
            id: image_id,
            transform: XObjectTransform {
                no_auto_scale: true,
                scale_x: Some(page_w_pt),
                scale_y: Some(page_h_pt),
                ..Default::default()
            },
        }];
        // A standard font is only written into the file if some page's
        // ops actually select it, so a plain image-only export (the
        // overwhelming common case) gets no unused font object.
        if let Some(words) = stored_text_layers.get(index).and_then(Option::as_ref) {
            push_invisible_text(&mut ops, words, dpi, page_h_pt);
        }
        // Boxes set in points directly: `PdfPage::new` takes `Mm`, and the
        // mm round-trip has the same few-1e-5-pt error as above.
        let page_box = Rect::from_wh(Pt(page_w_pt), Pt(page_h_pt));
        pdf_pages.push(PdfPage {
            media_box: page_box.clone(),
            trim_box: page_box.clone(),
            crop_box: page_box,
            ops,
        });
        on_progress((index + 1) as f32 / total as f32);
    }
    doc.with_pages(pdf_pages);

    // `image_optimization: None` is load-bearing: printpdf's default
    // re-encodes color images as JPEG (quality 0.85) and nearest-neighbour
    // downscales any image over 2 MB uncompressed — silent, lossy
    // degradation of the scan. `None` writes raw pixels, which the
    // (default-on) `optimize` pass then Flate-compresses losslessly.
    let options = PdfSaveOptions {
        image_optimization: None,
        ..Default::default()
    };
    let mut warnings = Vec::new();
    let bytes = doc.save(&options, &mut warnings);
    for warning in &warnings {
        match warning.severity {
            PdfParseErrorSeverity::Info => tracing::debug!("printpdf: {}", warning.msg),
            PdfParseErrorSeverity::Warning => tracing::warn!("printpdf: {}", warning.msg),
            PdfParseErrorSeverity::Error => tracing::error!("printpdf: {}", warning.msg),
        }
    }

    // Written here rather than via `PdfDocument::save_writer`, which
    // documents that it does not report the writer's I/O errors — a full
    // disk must fail the export, not leave a truncated PDF behind.
    let mut file = File::create(path).map_err(ExportError::CreateFile)?;
    match file.write_all(&bytes).and_then(|()| file.flush()) {
        Ok(()) => {
            tracing::info!("wrote PDF to {path:?}");
            Ok(())
        }
        Err(err) => {
            tracing::error!("failed to write PDF to {path:?}: {err}");
            Err(ExportError::WritePdf(err))
        }
    }
}

/// Converts a page to printpdf's pixel buffer. Scanned pages are always
/// `Luma8`/`Rgb8` (`sane.rs`), which `RawImage::from_dynamic_image` takes
/// as-is; anything else (e.g. a 16-bit image) is narrowed to the matching
/// 8-bit layout first, since that's all `from_dynamic_image` accepts.
fn to_raw_image(image: std::borrow::Cow<'_, DynamicImage>) -> Result<RawImage, ExportError> {
    let image = match image.into_owned() {
        image @ (DynamicImage::ImageLuma8(_)
        | DynamicImage::ImageLumaA8(_)
        | DynamicImage::ImageRgb8(_)
        | DynamicImage::ImageRgba8(_)) => image,
        other => {
            let color = other.color();
            match (color.has_color(), color.has_alpha()) {
                (true, true) => DynamicImage::ImageRgba8(other.to_rgba8()),
                (true, false) => DynamicImage::ImageRgb8(other.to_rgb8()),
                (false, true) => DynamicImage::ImageLumaA8(other.to_luma_alpha8()),
                (false, false) => DynamicImage::ImageLuma8(other.to_luma8()),
            }
        }
    };
    RawImage::from_dynamic_image(image).map_err(ExportError::EmbedImage)
}

/// Appends ops embedding `words` on one page as invisible (searchable/
/// selectable, not visibly rendered) text — see `write_pdf`'s doc comment.
/// `dpi` must be the *original* (pre-downsample) DPI the word boxes were
/// captured at, since `document::TextWord` coordinates are in that native
/// pixel space regardless of whether this particular page ended up
/// downsampled for export (downsampling shrinks pixels but keeps the
/// physical page size, so word positions converted via the original `dpi`
/// still land in the right place in points). Font size is derived from each
/// word's own box height, not a fixed value — an approximation of true
/// glyph metrics (this is invisible text; only search/copy positioning is
/// affected, not appearance), same spirit as `ocrmypdf`'s own "sandwich"
/// mode.
///
/// Each word gets its own text object (`BT … ET`): printpdf writes
/// `SetTextCursor` as `Td`, which moves *relative* to the current line
/// start, so several cursor moves inside one text object would accumulate.
/// A fresh `BT` resets the text matrix, making each `Td` absolute.
fn push_invisible_text(
    ops: &mut Vec<Op>,
    words: &[crate::document::TextWord],
    dpi: f32,
    page_h_pt: f32,
) {
    const POINTS_PER_INCH: f32 = 72.0;

    ops.push(Op::SaveGraphicsState);
    for word in words {
        if word.text.is_empty() {
            continue;
        }
        let x_pt = word.x as f32 / dpi * POINTS_PER_INCH;
        let y_pt_from_top = (word.y + word.height) as f32 / dpi * POINTS_PER_INCH;
        let y_pt = (page_h_pt - y_pt_from_top).max(0.0);

        // Font size from box height alone can render *wider* than the
        // box — Helvetica's average glyph width is roughly 0.6x its
        // point size, so a tall-but-short word (e.g. one all-caps
        // letter) sized purely by height can overflow past the page's
        // right edge, and poppler-based readers (confirmed empirically
        // against a real `pdftotext` extraction, not assumed) silently
        // drop whatever text falls outside the page rather than erroring
        // — losing the tail of the word rather than failing loudly. Sized
        // down to whichever of height- or width-derived size is smaller.
        let box_width_pt = word.width as f32 / dpi * POINTS_PER_INCH;
        let char_count = word.text.chars().count().max(1) as f32;
        const AVG_CHAR_WIDTH_FACTOR: f32 = 0.6;
        let font_size_from_height = word.height as f32 / dpi * POINTS_PER_INCH;
        let font_size_from_width = box_width_pt / (char_count * AVG_CHAR_WIDTH_FACTOR);
        let font_size_pt = font_size_from_height.min(font_size_from_width).max(1.0);

        ops.extend([
            Op::StartTextSection,
            Op::SetTextRenderingMode {
                mode: TextRenderingMode::Invisible,
            },
            Op::SetFont {
                font: PdfFontHandle::Builtin(BuiltinFont::Helvetica),
                size: Pt(font_size_pt),
            },
            Op::SetTextCursor {
                pos: Point {
                    x: Pt(x_pt),
                    y: Pt(y_pt),
                },
            },
            Op::ShowText {
                items: vec![TextItem::Text(word.text.clone())],
            },
            Op::EndTextSection,
        ]);
    }
    ops.push(Op::RestoreGraphicsState);
}

/// Whether the `qpdf` binary was found on `$PATH` — same `--version`-
/// exits-0 check as `unpaper::is_available`/`ocr::is_available`.
pub fn qpdf_available() -> bool {
    std::process::Command::new("qpdf")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Encrypts `input` into `output` via `qpdf`, AES-256, using `password`
/// as both the user (open) and owner (permissions) password — scanrpaper
/// has no permissions-matrix UI, so one "protect this file" password
/// matches scantpaper's own simplified case (`savethread.py`'s
/// `_encrypt_pdf`, which this mirrors flag-for-flag, including
/// `--allow-insecure`, which bypasses `qpdf`'s refusal to produce certain
/// legacy-but-still-widely-supported encryption combinations).
///
/// **Known limitation, inherited from matching scantpaper's own
/// approach**: the password is passed as a `qpdf` command-line argument,
/// which is visible to other local users via `ps`/`/proc` for the
/// process's short lifetime — acceptable for this tool's threat model
/// (protecting a PDF in transit/at rest from casual access, not from a
/// co-resident adversary who can already read `/proc`), same as
/// scantpaper's own behavior.
///
/// `qpdf` never sees `input` or `output` directly: it works on copies in
/// a private staging directory (`QpdfStaging`). Ubuntu 26.04 confines
/// `qpdf` with an AppArmor profile (`/etc/apparmor.d/qpdf`) that only
/// lets it touch `*.pdf`/`*.json`/`*.qdf` files under `$HOME`, `/tmp`,
/// `/var/tmp`, `/mnt` and `/media`. Our hidden `*.tmp` sibling paths
/// failed that with "Permission denied", and so would any export folder
/// outside those roots. See `engineering-log.md` #50.
pub fn encrypt_pdf(input: &Path, output: &Path, password: &str) -> Result<(), ExportError> {
    // Deliberately never logs `password` itself.
    tracing::info!("encrypting {input:?} -> {output:?} via qpdf");
    let staging = QpdfStaging::new().map_err(ExportError::StageForQpdf)?;
    std::fs::copy(input, staging.input()).map_err(ExportError::StageForQpdf)?;
    let result = std::process::Command::new("qpdf")
        .arg("--encrypt")
        .arg(format!("--owner-password={password}"))
        .arg(format!("--user-password={password}"))
        .arg("--bits=256")
        .arg("--allow-insecure")
        .arg("--")
        .arg(staging.input())
        .arg(staging.output())
        .output()
        .map_err(ExportError::SpawnQpdf)?;

    if result.status.success() {
        std::fs::copy(staging.output(), output).map_err(ExportError::StageForQpdf)?;
        tracing::info!("encrypted {output:?}");
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        tracing::error!("qpdf encryption of {input:?} failed: {stderr}");
        Err(ExportError::EncryptFailed { stderr })
    }
}

/// A fresh, owner-only (0700) directory in the system temp dir holding
/// `input.pdf`/`output.pdf` for one `qpdf` run, removed on drop. Names end
/// in `.pdf` and live under `/tmp` (the usual `std::env::temp_dir()`) so
/// Ubuntu's AppArmor profile for `qpdf` allows them; see `encrypt_pdf`.
/// `create_dir` fails rather than reuse an existing path, so another
/// local user can't plant a directory or symlink for us to write into.
struct QpdfStaging {
    dir: PathBuf,
}

impl QpdfStaging {
    fn new() -> std::io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let dir = std::env::temp_dir().join(format!(
            "scanrpaper-qpdf-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self { dir })
    }

    fn input(&self) -> PathBuf {
        self.dir.join("input.pdf")
    }

    fn output(&self) -> PathBuf {
        self.dir.join("output.pdf")
    }
}

impl Drop for QpdfStaging {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.dir) {
            tracing::warn!("could not remove qpdf staging dir {:?}: {err}", self.dir);
        }
    }
}

/// Resizes `image` down to `downsample_dpi` (returning the new effective
/// DPI alongside it) when that's set and lower than `dpi`; otherwise
/// returns `image` unchanged (borrowed, no copy) at its native `dpi`.
fn effective_image_and_dpi<'a>(
    image: &'a DynamicImage,
    dpi: f32,
    downsample_dpi: Option<f32>,
) -> (std::borrow::Cow<'a, DynamicImage>, f32) {
    match downsample_dpi {
        Some(target) if target > 0.0 && target < dpi => {
            let scale = target / dpi;
            let width = ((image.width() as f32 * scale).round() as u32).max(1);
            let height = ((image.height() as f32 * scale).round() as u32).max(1);
            let resized = image.resize_exact(width, height, image::imageops::FilterType::Lanczos3);
            (std::borrow::Cow::Owned(resized), target)
        }
        _ => (std::borrow::Cow::Borrowed(image), dpi),
    }
}

/// Page size in points, `pixels * 72 / dpi` — used for both the page boxes
/// and the image's scale in `write_pdf`, so the two always agree exactly.
fn page_size_pt(image: &DynamicImage, dpi: f32) -> (f32, f32) {
    const POINTS_PER_INCH: f32 = 72.0;
    (
        image.width() as f32 * POINTS_PER_INCH / dpi,
        image.height() as f32 * POINTS_PER_INCH / dpi,
    )
}

#[cfg(test)]
mod pdf_encrypt_probe {
    use super::{DocumentMetadata, QpdfStaging, encrypt_pdf, write_pdf};
    use std::process::Command;

    /// What Ubuntu's AppArmor profile for `qpdf` needs (see
    /// `encrypt_pdf`): `.pdf` names under the temp dir. Also private, and
    /// gone once the run is over.
    #[test]
    fn qpdf_staging_is_private_pdf_named_and_cleaned_up() {
        use std::os::unix::fs::PermissionsExt;

        let staging = QpdfStaging::new().unwrap();
        let dir = staging.dir.clone();
        assert!(dir.starts_with(std::env::temp_dir()));
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "mode {mode:o}");
        for path in [staging.input(), staging.output()] {
            assert_eq!(path.parent(), Some(dir.as_path()));
            assert_eq!(path.extension().and_then(|e| e.to_str()), Some("pdf"));
            assert!(!path.file_name().unwrap().to_str().unwrap().starts_with('.'));
        }
        std::fs::write(staging.input(), b"x").unwrap();
        drop(staging);
        assert!(!dir.exists(), "staging dir must be removed on drop");
    }

    /// The case that failed on Ubuntu 26.04: input and output are hidden
    /// `*.tmp` siblings, the shape `export_with_optional_ocr` uses.
    #[test]
    fn encrypting_between_hidden_tmp_paths_works() {
        let image = image::DynamicImage::new_luma8(40, 40);
        let input = temp_path("hidden-in")
            .with_file_name(format!(".scanrpaper-enc-{}.image.tmp", std::process::id()));
        let output = input.with_file_name(format!(
            ".scanrpaper-enc-{}.encrypted.tmp",
            std::process::id()
        ));
        write_pdf(
            &[image],
            100.0,
            None,
            &input,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .unwrap();
        let result = encrypt_pdf(&input, &output, "pw");
        let written = output.exists();
        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);
        result.unwrap();
        assert!(written);
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-pdf-encrypt-test-{}-{name}",
            std::process::id()
        ))
    }

    #[test]
    fn encrypted_pdf_requires_the_password_to_open() {
        let fixture_path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture_path).expect("open fixture");
        let plain_path = temp_path("plain.pdf");
        let encrypted_path = temp_path("encrypted.pdf");

        write_pdf(
            &[image],
            300.0,
            None,
            &plain_path,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .expect("write_pdf");
        encrypt_pdf(&plain_path, &encrypted_path, "s3cr3t-password").expect("encrypt_pdf");

        let without_password = Command::new("pdftotext")
            .arg(&encrypted_path)
            .arg("-")
            .output()
            .expect("run pdftotext without password");
        assert!(
            !without_password.status.success(),
            "expected opening the encrypted PDF without a password to fail"
        );

        let with_password = Command::new("pdftotext")
            .arg("-upw")
            .arg("s3cr3t-password")
            .arg(&encrypted_path)
            .arg("-")
            .output()
            .expect("run pdftotext with password");
        assert!(
            with_password.status.success(),
            "expected opening the encrypted PDF with the correct password to succeed, stderr: {}",
            String::from_utf8_lossy(&with_password.stderr)
        );

        let _ = std::fs::remove_file(&plain_path);
        let _ = std::fs::remove_file(&encrypted_path);
    }
}

#[cfg(test)]
mod invisible_text_probe {
    use super::write_pdf;
    use crate::document::TextWord;

    fn fixture() -> image::DynamicImage {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        image::open(path).expect("open fixture")
    }

    /// The actual point of `gaps.md` #10's PDF export wiring: a stored
    /// `TextWord` must show up as real, extractable text in the written
    /// PDF, not just compile without error. Uses a word real OCR of the
    /// fixture could never produce ("XCORRECTEDX") so a false pass (the
    /// assertion accidentally matching leftover/unrelated text) isn't
    /// possible, and checks via `pdftotext` — an independent reader, not
    /// this crate's own code.
    #[test]
    fn a_stored_text_word_is_extractable_from_the_written_pdf() {
        let path = std::env::temp_dir().join(format!(
            "scanrpaper-invisible-text-test-{}.pdf",
            std::process::id()
        ));
        let word = TextWord {
            text: "XCORRECTEDX".to_string(),
            x: 20,
            y: 20,
            width: 200,
            height: 60,
            confidence: 99.0,
        };

        write_pdf(
            &[fixture()],
            300.0,
            None,
            &path,
            &super::DocumentMetadata::default(),
            &[Some(vec![word])],
            &mut |_| {},
        )
        .expect("write_pdf");

        let output = std::process::Command::new("pdftotext")
            .arg(&path)
            .arg("-")
            .output()
            .expect("run pdftotext");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains("XCORRECTEDX"),
            "expected the stored word to be extractable, got {text:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// Non-ASCII words (accents, `€`) are everyday content on the
    /// documents this tool scans, and the builtin Helvetica path has to
    /// map them into its single-byte encoding — `pdftotext` must read
    /// each one back exactly, not as mojibake or with characters dropped.
    #[test]
    fn non_ascii_words_round_trip_exactly() {
        let path = std::env::temp_dir().join(format!(
            "scanrpaper-invisible-text-non-ascii-test-{}.pdf",
            std::process::id()
        ));
        let texts = ["perché", "città", "€1.234,00", "Größe"];
        let words: Vec<TextWord> = texts
            .iter()
            .enumerate()
            .map(|(index, text)| TextWord {
                text: (*text).to_string(),
                x: 20,
                y: 20 + index as u32 * 80,
                width: 300,
                height: 60,
                confidence: 99.0,
            })
            .collect();

        write_pdf(
            &[fixture()],
            300.0,
            None,
            &path,
            &super::DocumentMetadata::default(),
            &[Some(words)],
            &mut |_| {},
        )
        .expect("write_pdf");

        let output = std::process::Command::new("pdftotext")
            .arg(&path)
            .arg("-")
            .output()
            .expect("run pdftotext");
        let text = String::from_utf8_lossy(&output.stdout);
        for expected in texts {
            assert!(
                text.contains(expected),
                "expected {expected:?} to round-trip, got {text:?}"
            );
        }

        let _ = std::fs::remove_file(&path);
    }

    /// A page with `None` (no stored text layer, the common case) must
    /// render exactly as before — no font added, no invisible text, no
    /// change in behavior. Confirms `pdftotext` finds nothing (the fixture
    /// image contains rendered text, but with no OCR pass at all there is
    /// no text *layer* to extract from an otherwise image-only PDF).
    #[test]
    fn no_stored_layer_embeds_no_text_at_all() {
        let path = std::env::temp_dir().join(format!(
            "scanrpaper-invisible-text-none-test-{}.pdf",
            std::process::id()
        ));

        write_pdf(
            &[fixture()],
            300.0,
            None,
            &path,
            &super::DocumentMetadata::default(),
            &[None],
            &mut |_| {},
        )
        .expect("write_pdf");

        let output = std::process::Command::new("pdftotext")
            .arg(&path)
            .arg("-")
            .output()
            .expect("run pdftotext");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.trim().is_empty(),
            "expected no extractable text with no stored layer, got {text:?}"
        );

        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod pdf_metadata_probe {
    use super::{DocumentMetadata, write_pdf};
    use std::process::Command;

    fn fixture() -> image::DynamicImage {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        image::open(path).expect("open fixture")
    }

    /// Confirms `write_pdf` actually plumbs `DocumentMetadata` through to
    /// the file's DocInfo dictionary, not just that `printpdf`'s builder
    /// calls compile and don't panic — reads the written PDF back with
    /// `pdfinfo` (poppler-utils, already a test-time dependency, see
    /// `pdf_downsample_probe` above) and checks each field round-trips.
    #[test]
    fn title_author_subject_and_keywords_round_trip_through_pdfinfo() {
        let path = std::env::temp_dir().join(format!(
            "scanrpaper-pdf-metadata-test-{}.pdf",
            std::process::id()
        ));
        let metadata = DocumentMetadata {
            title: "My Test Title".to_string(),
            author: "Jane Author".to_string(),
            subject: "A Test Subject".to_string(),
            keywords: vec!["alpha".to_string(), "beta".to_string()],
        };

        write_pdf(
            &[fixture()],
            300.0,
            None,
            &path,
            &metadata,
            &[],
            &mut |_| {},
        )
        .expect("write_pdf");

        let output = Command::new("pdfinfo")
            .arg(&path)
            .output()
            .expect("run pdfinfo");
        let info = String::from_utf8_lossy(&output.stdout);
        let field = |name: &str| -> String {
            info.lines()
                .find(|line| line.starts_with(name))
                .unwrap_or_else(|| panic!("no {name} line in pdfinfo output:\n{info}"))
                .split_once(':')
                .map(|(_, value)| value.trim().to_string())
                .expect("field line has a colon")
        };

        assert_eq!(field("Title"), metadata.title);
        assert_eq!(field("Author"), metadata.author);
        assert_eq!(field("Subject"), metadata.subject);
        assert_eq!(
            field("Keywords"),
            "alpha,beta",
            "printpdf joins keywords with a bare comma, no space"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// Empty `DocumentMetadata` (the default a fresh session starts with)
    /// must not crash `write_pdf`, and must fall back to the placeholder
    /// title rather than writing an empty Title field — matches the
    /// `metadata.title.is_empty()` branch in `write_pdf` itself.
    #[test]
    fn empty_metadata_falls_back_to_the_placeholder_title() {
        let path = std::env::temp_dir().join(format!(
            "scanrpaper-pdf-metadata-empty-test-{}.pdf",
            std::process::id()
        ));

        write_pdf(
            &[fixture()],
            300.0,
            None,
            &path,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .expect("write_pdf");

        let output = Command::new("pdfinfo")
            .arg(&path)
            .output()
            .expect("run pdfinfo");
        let info = String::from_utf8_lossy(&output.stdout);
        let title_line = info
            .lines()
            .find(|line| line.starts_with("Title"))
            .unwrap_or_else(|| panic!("no Title line in pdfinfo output:\n{info}"));
        assert!(
            title_line.contains("scanrpaper document"),
            "expected the placeholder title, got: {title_line}"
        );

        let _ = std::fs::remove_file(&path);
    }
}

/// Guards against printpdf's default `PdfSaveOptions`, which re-encode
/// color images as JPEG and nearest-neighbour downscale anything over 2 MB
/// uncompressed (see `write_pdf`). The shared `ocr-sample.png` fixture is
/// small and grayscale, so it would sail past both — this uses a color page
/// above that threshold, with per-pixel noise JPEG can't reproduce exactly.
#[cfg(test)]
mod pdf_lossless_probe {
    use super::{DocumentMetadata, write_pdf};
    use image::{DynamicImage, RgbImage};
    use std::process::Command;

    #[test]
    fn a_large_color_page_is_embedded_pixel_for_pixel() {
        // 1200x900 RGB8 = 3.24 MB uncompressed, past printpdf's 2 MB default.
        let page = DynamicImage::ImageRgb8(RgbImage::from_fn(1200, 900, |x, y| {
            let n = x
                .wrapping_mul(2_654_435_761)
                .wrapping_add(y.wrapping_mul(40_503));
            image::Rgb([(n >> 3) as u8, (n >> 11) as u8, (n >> 19) as u8])
        }));
        let dir = std::env::temp_dir().join(format!(
            "scanrpaper-pdf-lossless-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let pdf_path = dir.join("page.pdf");

        write_pdf(
            std::slice::from_ref(&page),
            300.0,
            None,
            &pdf_path,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .expect("write_pdf");

        let list = Command::new("pdfimages")
            .arg("-list")
            .arg(&pdf_path)
            .output()
            .expect("run pdfimages -list");
        let list = String::from_utf8_lossy(&list.stdout);
        let row: Vec<&str> = list
            .lines()
            .nth(2)
            .unwrap_or_else(|| panic!("no image row in: {list:?}"))
            .split_whitespace()
            .collect();
        // columns: page num type width height color comp bpc enc ...
        assert_eq!((row[3], row[4]), ("1200", "900"), "image was rescaled");
        assert_eq!(row[8], "image", "expected Flate (lossless), got {}", row[8]);

        let prefix = dir.join("extracted");
        let status = Command::new("pdfimages")
            .arg("-png")
            .arg(&pdf_path)
            .arg(&prefix)
            .status()
            .expect("run pdfimages -png");
        assert!(status.success());
        let extracted = image::open(dir.join("extracted-000.png")).expect("open extracted image");
        assert!(
            extracted.to_rgb8() == page.to_rgb8(),
            "embedded pixels differ from the source page"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Placement: rendered at the export DPI, the page must be exactly the
    /// source's pixel size and the image must fill it edge to edge. A
    /// solid color page makes any white margin (mis-scaled or rounded-up
    /// page box) show up on the outermost rows/columns. 150 dpi, not 300,
    /// so a non-default DPI is exercised too.
    #[test]
    fn the_image_fills_its_page_exactly() {
        const COLOR: [u8; 3] = [200, 40, 30];
        let page = DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 450, image::Rgb(COLOR)));
        let dir = std::env::temp_dir().join(format!(
            "scanrpaper-pdf-placement-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let pdf_path = dir.join("page.pdf");

        write_pdf(
            std::slice::from_ref(&page),
            150.0,
            None,
            &pdf_path,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .expect("write_pdf");

        let status = Command::new("pdftoppm")
            .args(["-r", "150", "-png", "-singlefile"])
            .arg(&pdf_path)
            .arg(dir.join("rendered"))
            .status()
            .expect("run pdftoppm");
        assert!(status.success());
        let rendered = image::open(dir.join("rendered.png"))
            .expect("open rendered page")
            .to_rgb8();
        assert_eq!(rendered.dimensions(), (600, 450), "page size off");

        let (w, h) = rendered.dimensions();
        let edges = (0..w)
            .flat_map(|x| [(x, 0), (x, h - 1)])
            .chain((0..h).flat_map(|y| [(0, y), (w - 1, y)]));
        for (x, y) in edges {
            let pixel = rendered.get_pixel(x, y).0;
            assert!(
                pixel.iter().zip(COLOR).all(|(a, b)| a.abs_diff(b) <= 8),
                "edge pixel ({x}, {y}) is {pixel:?}, expected ~{COLOR:?}"
            );
        }

        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod pdf_downsample_probe {
    use super::{DocumentMetadata, write_pdf};
    use std::process::Command;

    fn fixture() -> image::DynamicImage {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        image::open(path).expect("open fixture")
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-pdf-downsample-test-{}-{name}",
            std::process::id()
        ))
    }

    /// Reads the width/height of the first embedded image via `pdfimages
    /// -list` (poppler-utils, already a test-time dependency elsewhere in
    /// this codebase — see `ocr.rs`'s use of `pdftotext`).
    fn embedded_image_dimensions(path: &std::path::Path) -> (u32, u32) {
        let output = Command::new("pdfimages")
            .arg("-list")
            .arg(path)
            .output()
            .expect("run pdfimages");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let data_row = stdout
            .lines()
            .nth(2) // header, separator, then the first image row
            .unwrap_or_else(|| panic!("no image row in pdfimages -list output: {stdout:?}"));
        let columns: Vec<&str> = data_row.split_whitespace().collect();
        // columns: page num type width height color comp bpc enc interp object ID ...
        let width: u32 = columns[3].parse().expect("parse width");
        let height: u32 = columns[4].parse().expect("parse height");
        (width, height)
    }

    #[test]
    fn downsampling_shrinks_the_embedded_image_but_keeps_the_page_size() {
        let native_path = temp_path("native.pdf");
        let downsampled_path = temp_path("downsampled.pdf");

        write_pdf(
            &[fixture()],
            300.0,
            None,
            &native_path,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .expect("write_pdf native");
        write_pdf(
            &[fixture()],
            300.0,
            Some(150.0),
            &downsampled_path,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .expect("write_pdf downsampled");

        let (native_w, native_h) = embedded_image_dimensions(&native_path);
        let (downsampled_w, downsampled_h) = embedded_image_dimensions(&downsampled_path);
        assert_eq!(
            (native_w, native_h),
            (fixture().width(), fixture().height())
        );
        assert_eq!(
            (downsampled_w, downsampled_h),
            (fixture().width() / 2, fixture().height() / 2),
            "300dpi -> 150dpi should exactly halve pixel dimensions"
        );

        let native_info = Command::new("pdfinfo")
            .arg(&native_path)
            .output()
            .expect("run pdfinfo");
        let downsampled_info = Command::new("pdfinfo")
            .arg(&downsampled_path)
            .output()
            .expect("run pdfinfo");
        let page_size_line = |output: &std::process::Output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .find(|line| line.starts_with("Page size"))
                .map(str::to_string)
                .expect("Page size line in pdfinfo output")
        };
        assert_eq!(
            page_size_line(&native_info),
            page_size_line(&downsampled_info),
            "downsampling must not change the physical page size"
        );

        let _ = std::fs::remove_file(&native_path);
        let _ = std::fs::remove_file(&downsampled_path);
    }

    #[test]
    fn downsample_dpi_higher_than_native_is_a_no_op() {
        let path = temp_path("no-op.pdf");
        write_pdf(
            &[fixture()],
            150.0,
            Some(300.0),
            &path,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .expect("write_pdf");

        let (width, height) = embedded_image_dimensions(&path);
        assert_eq!((width, height), (fixture().width(), fixture().height()));

        let _ = std::fs::remove_file(&path);
    }
}

/// Which raster format to export pages as (`ImageFormat::Jpeg` never
/// applies to a page with alpha — `image`'s own JPEG encoder rejects it, so
/// callers must have already flattened/converted such pages upstream if
/// that's ever a real case; scanrpaper's own scan pipeline never produces
/// alpha). JPEG carries its own quality (1-100, `image`'s encoder clamps
/// internally) rather than threading a separate parameter through
/// `write_images` that PNG would have to ignore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageExportFormat {
    Png,
    Jpeg { quality: u8 },
}

impl ImageExportFormat {
    fn extension(self) -> &'static str {
        match self {
            ImageExportFormat::Png => "png",
            ImageExportFormat::Jpeg { .. } => "jpg",
        }
    }
}

/// Writes each page as a standalone PNG/JPEG file, all-or-nothing: every
/// page is first written to a hidden temp sibling of its final path, and
/// only once every page has encoded successfully are the temp files
/// renamed into place (same atomicity intent as `app.rs`'s single-file
/// PDF/DjVu exports, generalized to a whole page set instead of one file).
/// A single page reuses `base_path` exactly; multiple pages get a
/// zero-padded `_NNN` suffix before the extension, matching scantpaper's
/// own multi-page-image naming (`file_menu_mixins.py`'s `_save_image`).
pub fn write_images(
    pages: &[DynamicImage],
    format: ImageExportFormat,
    base_path: &Path,
) -> Result<Vec<PathBuf>, ExportError> {
    if pages.is_empty() {
        return Err(ExportError::NoPages);
    }
    tracing::info!(
        "writing {} page(s) as {format:?} starting at {base_path:?}",
        pages.len()
    );

    let final_paths = page_paths(pages.len(), format, base_path);
    let pid = std::process::id();
    let temp_paths: Vec<PathBuf> = final_paths
        .iter()
        .map(|path| {
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("scan");
            path.with_file_name(format!(".{file_name}.image-{pid}.tmp"))
        })
        .collect();

    for (page, temp_path) in pages.iter().zip(&temp_paths) {
        let result = match format {
            ImageExportFormat::Png => page.save_with_format(temp_path, image::ImageFormat::Png),
            ImageExportFormat::Jpeg { quality } => File::create(temp_path)
                .map_err(image::ImageError::IoError)
                .and_then(|file| {
                    JpegEncoder::new_with_quality(BufWriter::new(file), quality).encode_image(page)
                }),
        };
        if let Err(err) = result {
            for written in &temp_paths {
                let _ = std::fs::remove_file(written);
            }
            return Err(ExportError::Encode(err));
        }
    }

    for (temp_path, final_path) in temp_paths.iter().zip(&final_paths) {
        std::fs::rename(temp_path, final_path).map_err(ExportError::Rename)?;
    }
    Ok(final_paths)
}

fn page_paths(count: usize, format: ImageExportFormat, base_path: &Path) -> Vec<PathBuf> {
    if count == 1 {
        return vec![base_path.to_path_buf()];
    }
    let stem = base_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("scan");
    let width = count.to_string().len();
    let extension = format.extension();
    (1..=count)
        .map(|number| base_path.with_file_name(format!("{stem}_{number:0width$}.{extension}")))
        .collect()
}

/// TIFF compression scheme for `write_tiff` — mirrors the three choices
/// scantpaper's save dialog offers for TIFF (`file_menu_mixins.py`'s
/// compression combo: none/lzw/zip). Our own type rather than `tiff`'s
/// `Compression` because this one is persisted in `Config` (serde) and
/// deliberately limited to the three choices scantpaper exposes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TiffCompression {
    #[default]
    None,
    Lzw,
    Deflate,
}

impl TiffCompression {
    fn to_tiff(self) -> Compression {
        match self {
            TiffCompression::None => Compression::Uncompressed,
            TiffCompression::Lzw => Compression::Lzw,
            // `Balanced` (zlib level 6) is what `Deflate::default()` used
            // under tiff 0.9, so output size/speed is unchanged.
            TiffCompression::Deflate => Compression::Deflate(DeflateLevel::Balanced),
        }
    }
}

/// Writes every page into one multi-page TIFF (one IFD per page).
/// Grayscale pages (e.g. thresholded pages) are written as single-channel
/// `Gray8` rather than upconverted to RGB, avoiding a 3x size bump for no
/// benefit.
pub fn write_tiff(
    pages: &[DynamicImage],
    path: &Path,
    compression: TiffCompression,
) -> Result<(), ExportError> {
    if pages.is_empty() {
        return Err(ExportError::NoPages);
    }
    tracing::info!(
        "writing TIFF to {path:?} ({} page(s), {compression:?})",
        pages.len()
    );
    let mut writer = BufWriter::new(File::create(path).map_err(ExportError::CreateFile)?);
    let mut encoder = TiffEncoder::new(&mut writer)
        .map_err(ExportError::CreateTiffEncoder)?
        .with_compression(compression.to_tiff());
    for image in pages {
        match image {
            DynamicImage::ImageLuma8(gray) => {
                encoder.write_image::<colortype::Gray8>(gray.width(), gray.height(), gray.as_raw())
            }
            _ => {
                let rgb = image.to_rgb8();
                encoder.write_image::<colortype::RGB8>(rgb.width(), rgb.height(), rgb.as_raw())
            }
        }
        .map_err(ExportError::WriteTiffPage)?;
    }
    Ok(())
}

#[cfg(test)]
mod format_matrix_probe {
    use super::{ImageExportFormat, TiffCompression, write_images, write_tiff};
    use image::DynamicImage;

    fn fixture() -> image::DynamicImage {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        image::open(path).expect("open fixture")
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-export-test-{}-{name}",
            std::process::id()
        ))
    }

    #[test]
    fn writes_single_page_png_at_the_exact_chosen_path() {
        let path = temp_path("single.png");
        let written = write_images(&[fixture()], ImageExportFormat::Png, &path).expect("write");
        assert_eq!(written, vec![path.clone()]);
        image::open(&path).expect("decode written png");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn writes_multi_page_jpeg_with_numbered_suffixes() {
        let path = temp_path("multi.jpg");
        let pages = vec![fixture(), fixture(), fixture()];
        let written =
            write_images(&pages, ImageExportFormat::Jpeg { quality: 85 }, &path).expect("write");
        assert_eq!(written.len(), 3);
        for (index, page_path) in written.iter().enumerate() {
            assert!(
                page_path
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .contains(&format!("_{}", index + 1)),
                "expected page {index} filename to contain its 1-based number, got {page_path:?}"
            );
            image::open(page_path).expect("decode written jpeg");
            let _ = std::fs::remove_file(page_path);
        }
    }

    #[test]
    fn jpeg_quality_setting_actually_changes_the_encoded_output() {
        let low_path = temp_path("quality-low.jpg");
        let high_path = temp_path("quality-high.jpg");
        write_images(
            &[fixture()],
            ImageExportFormat::Jpeg { quality: 5 },
            &low_path,
        )
        .expect("write low quality");
        write_images(
            &[fixture()],
            ImageExportFormat::Jpeg { quality: 100 },
            &high_path,
        )
        .expect("write high quality");

        let low_size = std::fs::metadata(&low_path)
            .expect("stat low quality")
            .len();
        let high_size = std::fs::metadata(&high_path)
            .expect("stat high quality")
            .len();
        assert!(
            low_size < high_size,
            "expected quality=5 ({low_size} bytes) to be smaller than quality=100 ({high_size} bytes)"
        );

        let _ = std::fs::remove_file(&low_path);
        let _ = std::fs::remove_file(&high_path);
    }

    #[test]
    fn writes_multi_page_tiff_with_one_ifd_per_page() {
        let path = temp_path("multi.tiff");
        let pages = vec![fixture(), fixture()];
        write_tiff(&pages, &path, TiffCompression::None).expect("write_tiff");

        let file = std::fs::File::open(&path).expect("open written tiff");
        let mut decoder = tiff::decoder::Decoder::new(file).expect("decode tiff header");
        let mut page_count = 1;
        while decoder.more_images() {
            decoder.next_image().expect("advance to next tiff image");
            page_count += 1;
        }
        assert_eq!(page_count, pages.len());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn writes_lzw_and_deflate_compressed_tiff_pages_that_decode_back_correctly() {
        let page = fixture();
        // `write_tiff` writes `ImageLuma8` pages as single-channel Gray8
        // rather than upconverting to RGB (see its doc comment) — the
        // fixture is itself grayscale, so the expected bytes must match
        // that same single-channel path, not an RGB8 round-trip.
        let expected: Vec<u8> = match &page {
            DynamicImage::ImageLuma8(gray) => gray.as_raw().clone(),
            _ => page.to_rgb8().into_raw(),
        };
        let (width, height) = (page.width(), page.height());

        for compression in [TiffCompression::Lzw, TiffCompression::Deflate] {
            let path = temp_path(&format!("compressed-{compression:?}.tiff"));
            write_tiff(std::slice::from_ref(&page), &path, compression).expect("write_tiff");

            let file = std::fs::File::open(&path).expect("open written tiff");
            let mut decoder = tiff::decoder::Decoder::new(file).expect("decode tiff header");
            assert_eq!(
                decoder.dimensions().expect("tiff dimensions"),
                (width, height)
            );
            let tiff::decoder::DecodingResult::U8(pixels) =
                decoder.read_image().expect("decode tiff pixels")
            else {
                panic!("expected 8-bit tiff pixels");
            };
            assert_eq!(pixels, expected);

            let _ = std::fs::remove_file(&path);
        }
    }
}
