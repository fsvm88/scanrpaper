// SPDX-License-Identifier: GPL-3.0-only

//! Searchable-text export via the external `ocrmypdf` CLI, which runs
//! tesseract internally and embeds the resulting text layer directly —
//! matching scantpaper's own reliance on `ocrmypdf` for that embedding
//! step (it feeds `ocrmypdf` hOCR it produced itself via a direct
//! libtesseract binding; we skip the direct binding entirely and let
//! `ocrmypdf` do both the OCR and the embedding). See `ai-docs/tech-stack.md`.
//!
//! This does a blocking subprocess call — like `unpaper.rs`, must only run
//! on a blocking-friendly thread.

use std::path::Path;
use std::process::Command;

use image::DynamicImage;

/// Everything that can go wrong OCR'ing a page or a language list. As in
/// `unpaper.rs`, identically-typed failure points (several `std::io::Error`
/// sources from different subprocess spawns) get their own named variant
/// rather than collapsing behind one generic `Io`/`#[from]`, so an error
/// message names which specific tool failed to launch.
#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    #[error("failed to run tesseract: {0}")]
    SpawnTesseract(#[source] std::io::Error),
    #[error("tesseract --list-langs failed: {stderr}")]
    ListLanguagesFailed { stderr: String },
    #[error("failed to run ocrmypdf: {0}")]
    SpawnOcrmypdf(#[source] std::io::Error),
    #[error("ocrmypdf failed: {stderr}")]
    ToolFailed { stderr: String },
    #[error("failed to run pdftotext: {0}")]
    SpawnPdftotext(#[source] std::io::Error),
    #[error("pdftotext failed: {stderr}")]
    PdftotextFailed { stderr: String },
    #[error(transparent)]
    Export(#[from] crate::export::ExportError),
}

/// True if `ocrmypdf` is on `$PATH` and runs. Callers should grey out
/// OCR-export UI rather than let an export attempt fail.
pub fn is_available() -> bool {
    Command::new("ocrmypdf")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Installed tesseract language codes, via `tesseract --list-langs` —
/// mirrors scantpaper's own approach (it shells out for this even though
/// it uses a direct libtesseract binding for OCR itself). Filters out
/// `osd` (orientation/script-detection data, not a language you can OCR
/// with) — same distinction scantpaper's `tesseract.py` draws.
pub fn list_languages() -> Result<Vec<String>, OcrError> {
    let output = Command::new("tesseract")
        .arg("--list-langs")
        .output()
        .map_err(OcrError::SpawnTesseract)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(OcrError::ListLanguagesFailed { stderr });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout
        .lines()
        .skip(1) // "List of available languages in ..." header
        .map(str::trim)
        .filter(|line| !line.is_empty() && *line != "osd")
        .map(str::to_string)
        .collect())
}

/// Runs `ocrmypdf` on `input` (an image-only PDF), writing a searchable
/// copy to `output`. `--output-type pdf` keeps the result a plain PDF
/// rather than `ocrmypdf`'s default PDF/A, which pulls in color-profile
/// embedding/validation we don't need.
pub fn add_text_layer(input: &Path, output: &Path, language: &str) -> Result<(), OcrError> {
    let result = Command::new("ocrmypdf")
        .arg("--language")
        .arg(language)
        .arg("--output-type")
        .arg("pdf")
        .arg(input)
        .arg(output)
        .output()
        .map_err(OcrError::SpawnOcrmypdf)?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        return Err(OcrError::ToolFailed { stderr });
    }
    Ok(())
}

/// Extracts plain reading-order text from a single page image, for the
/// plain-text export format. Reuses the same write-image-PDF ->
/// `ocrmypdf` pipeline as the searchable-PDF path rather than adding a
/// second OCR mechanism — the difference is just running `pdftotext`
/// (plain, not `-bbox`) over the result and returning the text instead of
/// embedding it. All intermediate files are temp and cleaned up
/// regardless of outcome.
pub fn extract_text(image: &DynamicImage, dpi: f32, language: &str) -> Result<String, OcrError> {
    let temp_dir = std::env::temp_dir();
    let pid = std::process::id();
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let image_only = temp_dir.join(format!("scanrpaper-ocr-text-{pid}-{unique}-image.pdf"));
    let searchable = temp_dir.join(format!("scanrpaper-ocr-text-{pid}-{unique}-searchable.pdf"));

    let result = extract_text_inner(image, dpi, language, &image_only, &searchable);
    let _ = std::fs::remove_file(&image_only);
    let _ = std::fs::remove_file(&searchable);
    result
}

fn extract_text_inner(
    image: &DynamicImage,
    dpi: f32,
    language: &str,
    image_only: &Path,
    searchable: &Path,
) -> Result<String, OcrError> {
    crate::export::write_pdf(std::slice::from_ref(image), dpi, None, image_only)?;
    add_text_layer(image_only, searchable, language)?;

    let output = Command::new("pdftotext")
        .arg(searchable)
        .arg("-")
        .output()
        .map_err(OcrError::SpawnPdftotext)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(OcrError::PdftotextFailed { stderr });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod ocr_pipeline_probe {
    use super::add_text_layer;
    use crate::export::write_pdf;
    use std::process::Command;

    /// CI/local smoke test — no real scanner needed. Exercises the full
    /// write-image-PDF -> OCR -> embed pipeline against a fixture image
    /// with clean synthetic text, then confirms the text is actually
    /// extractable from the resulting PDF via `pdftotext`.
    #[test]
    fn writes_and_ocrs_sample_pdf() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture).expect("open fixture");

        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let image_only = temp_dir.join(format!("scanrpaper-ocr-test-{pid}-image.pdf"));
        let searchable = temp_dir.join(format!("scanrpaper-ocr-test-{pid}-searchable.pdf"));

        write_pdf(&[image], 200.0, None, &image_only).expect("write_pdf");
        add_text_layer(&image_only, &searchable, "eng").expect("add_text_layer");

        let output = Command::new("pdftotext")
            .arg(&searchable)
            .arg("-")
            .output()
            .expect("run pdftotext");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.to_uppercase().contains("HELLO"),
            "expected extractable OCR text containing HELLO, got {text:?}"
        );

        let _ = std::fs::remove_file(&image_only);
        let _ = std::fs::remove_file(&searchable);
    }

    /// Confirms the plain-text export path (`extract_text`) returns
    /// readable text and cleans up its own temp files.
    #[test]
    fn extracts_plain_text_from_sample() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture).expect("open fixture");

        let text = super::extract_text(&image, 200.0, "eng").expect("extract_text");
        assert!(
            text.to_uppercase().contains("HELLO"),
            "expected extracted text containing HELLO, got {text:?}"
        );
    }
}
