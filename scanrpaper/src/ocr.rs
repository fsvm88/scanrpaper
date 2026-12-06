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

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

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
    #[error("failed to write temp image for word-box OCR: {0}")]
    WriteTempImage(#[source] image::ImageError),
    #[error("tesseract tsv output failed: {stderr}")]
    WordBoxesFailed { stderr: String },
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
    let languages: Vec<String> = stdout
        .lines()
        .skip(1) // "List of available languages in ..." header
        .map(str::trim)
        .filter(|line| !line.is_empty() && *line != "osd")
        .map(str::to_string)
        .collect();
    tracing::info!(
        "found {} installed OCR language(s): {languages:?}",
        languages.len()
    );
    Ok(languages)
}

/// Runs `ocrmypdf` on `input` (an image-only PDF), writing a searchable
/// copy to `output`. `--output-type pdf` keeps the result a plain PDF
/// rather than `ocrmypdf`'s default PDF/A, which pulls in color-profile
/// embedding/validation we don't need.
///
/// `page_count` is `input`'s page count (callers already know it, since
/// they just wrote it) and `on_progress` is called with the fraction of
/// pages `ocrmypdf` has *started* OCR'ing so far — the only per-page
/// signal it exposes when driven as a subprocess rather than scantpaper's
/// approach of importing it as a library and hooking its Python
/// `ProgressBar` plugin API (`savethread.py`'s `SaveThreadProgressBar`),
/// which isn't reachable from outside a Python process. `--verbose 1`'s
/// debug log is not a stable, documented interface — see
/// `parse_ocrmypdf_progress_line`'s doc comment and its pinned-format
/// test for how that risk is contained. Pass `&mut |_| {}` to ignore.
pub fn add_text_layer(
    input: &Path,
    output: &Path,
    language: &str,
    page_count: usize,
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), OcrError> {
    tracing::info!(
        "running ocrmypdf on {input:?} -> {output:?} (language={language}, {page_count} page(s))"
    );
    let mut child = Command::new("ocrmypdf")
        .arg("--verbose")
        .arg("1")
        .arg("--language")
        .arg(language)
        .arg("--output-type")
        .arg("pdf")
        .arg("--skip-text")
        .arg(input)
        .arg(output)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(OcrError::SpawnOcrmypdf)?;

    // ocrmypdf's own debug log is all it prints to stderr at `-v 1`
    // (confirmed empirically, not assumed) — captured in full into
    // `stderr_log` regardless of whether any line matches the progress
    // pattern, so `ToolFailed`'s error message is unaffected by whether
    // progress-tracking recognizes this ocrmypdf version's log format.
    // Always `Some` (stderr is piped just above), but if it ever weren't,
    // fail the OCR step rather than panic, and reap the child.
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(OcrError::ToolFailed {
            stderr: "ocrmypdf stderr was not captured".to_string(),
        });
    };
    let mut stderr_log = String::new();
    let mut pages_started = HashSet::new();
    for line in BufReader::new(stderr).lines() {
        let Ok(line) = line else { break };
        if page_count > 0
            && let Some(page) = parse_ocrmypdf_progress_line(&line)
            && pages_started.insert(page)
        {
            on_progress(pages_started.len() as f32 / page_count as f32);
        }
        stderr_log.push_str(&line);
        stderr_log.push('\n');
    }

    let status = child.wait().map_err(OcrError::SpawnOcrmypdf)?;
    if !status.success() {
        tracing::error!("ocrmypdf on {input:?} failed: {stderr_log}");
        return Err(OcrError::ToolFailed { stderr: stderr_log });
    }
    tracing::info!("ocrmypdf on {input:?} finished");
    Ok(())
}

/// Recognizes ocrmypdf `--verbose 1`'s
/// `"    <page> Running: ['tesseract', ...]"` log line, the point at
/// which it starts OCR'ing one page, and extracts `<page>`. This is an
/// internal debug log, not a documented/stable API — confirmed
/// empirically (not assumed) that: it's the *only* per-page signal
/// available when driving `ocrmypdf` as a subprocess (no progress bar is
/// printed at default verbosity when stderr isn't a tty, and library-only
/// hooks like scantpaper's `ProgressBar` plugin aren't reachable from a
/// subprocess); pages can start out of order under `ocrmypdf`'s default
/// concurrency (observed `1, 3, 2` for a 3-page document), so callers
/// must track a *set* of seen page numbers, not assume monotonically
/// increasing ones; and a later, unrelated `"Page <n>"` line (no
/// `Running: ['tesseract'` suffix, printed once per page during a final
/// Ghostscript PDF/A pass) does not match this pattern, so it can't
/// double-count. If a future `ocrmypdf` version changes this log format,
/// this simply stops matching — `add_text_layer`'s progress reporting
/// stalls but the export itself is unaffected, since `stderr_log`
/// capture and the exit-status check don't depend on parsing succeeding.
/// `progress_line_probe` pins the exact format this was verified against.
fn parse_ocrmypdf_progress_line(line: &str) -> Option<u32> {
    let trimmed = line.trim_start();
    let (number, rest) = trimmed.split_once(' ')?;
    if rest.starts_with("Running: ['tesseract'") {
        number.parse().ok()
    } else {
        None
    }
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
    crate::export::write_pdf(
        std::slice::from_ref(image),
        dpi,
        None,
        image_only,
        &crate::export::DocumentMetadata::default(),
        &[],
        &mut |_| {},
    )?;
    add_text_layer(image_only, searchable, language, 1, &mut |_| {})?;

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

/// Per-word OCR results (text, box, confidence) for a single page image —
/// the data the text-layer editor (`gaps.md` #10) shows and lets the user
/// correct. A genuinely different tesseract invocation than the rest of
/// this module: `add_text_layer`/`extract_text` go through `ocrmypdf`
/// (which embeds text but never reports per-word confidence at all), so
/// this calls `tesseract` directly for its `tsv` output format — the only
/// one that carries a confidence column. Confirmed against this crate's
/// own `ocr-sample.png` fixture before writing the parser (see
/// `word_boxes_probe`): tesseract's diagnostic
/// `"Estimating resolution as N"` line goes to stderr, not stdout, so
/// stdout is clean TSV starting with the header row.
pub fn word_boxes(
    image: &DynamicImage,
    language: &str,
) -> Result<Vec<crate::document::TextWord>, OcrError> {
    let temp_dir = std::env::temp_dir();
    let pid = std::process::id();
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp_image = temp_dir.join(format!("scanrpaper-ocr-wordboxes-{pid}-{unique}.png"));

    let result = word_boxes_inner(image, language, &temp_image);
    let _ = std::fs::remove_file(&temp_image);
    result
}

fn word_boxes_inner(
    image: &DynamicImage,
    language: &str,
    temp_image: &Path,
) -> Result<Vec<crate::document::TextWord>, OcrError> {
    image.save(temp_image).map_err(OcrError::WriteTempImage)?;

    let output = Command::new("tesseract")
        .arg(temp_image)
        .arg("stdout")
        .arg("-l")
        .arg(language)
        .arg("--psm")
        .arg("3")
        .arg("tsv")
        .output()
        .map_err(OcrError::SpawnTesseract)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(OcrError::WordBoxesFailed { stderr });
    }
    Ok(parse_word_boxes_tsv(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Parses tesseract's `tsv` output format, keeping only level-5 rows
/// (individual words — levels 1-4 are page/block/paragraph/line summary
/// rows with `conf = -1` and no text). Malformed/short lines are skipped
/// rather than erroring — the header row itself doesn't parse as data and
/// is expected to be skipped this way, not treated as a fatal case.
fn parse_word_boxes_tsv(tsv: &str) -> Vec<crate::document::TextWord> {
    tsv.lines()
        .filter_map(|line| {
            let columns: Vec<&str> = line.split('\t').collect();
            // level, page, block, par, line, word, left, top, width,
            // height, conf, text
            let [
                level,
                _,
                _,
                _,
                _,
                _,
                x,
                y,
                width,
                height,
                confidence,
                text,
                ..,
            ] = columns.as_slice()
            else {
                return None;
            };
            // `trim`: tesseract reports whitespace-only "words" (seen as
            // " " boxes on a stripe pattern, log #52), which only add blank
            // rows to the text-layer editor and the exported text layer.
            if *level != "5" || text.trim().is_empty() {
                return None;
            }
            Some(crate::document::TextWord {
                text: (*text).to_string(),
                x: x.parse().ok()?,
                y: y.parse().ok()?,
                width: width.parse().ok()?,
                height: height.parse().ok()?,
                confidence: confidence.parse().ok()?,
            })
        })
        .collect()
}

#[cfg(test)]
mod word_boxes_probe {
    use super::{parse_word_boxes_tsv, word_boxes};

    #[test]
    fn whitespace_only_words_are_dropped() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                    5\t1\t1\t1\t1\t1\t0\t0\t787\t393\t95\t \n\
                    5\t1\t1\t1\t1\t2\t10\t10\t50\t20\t91\tInvoice\n";
        let words = parse_word_boxes_tsv(tsv);
        assert_eq!(words.len(), 1);
        assert_eq!(words.first().map(|w| w.text.as_str()), Some("Invoice"));
    }

    /// Pinned against the real `tesseract ocr-sample.png stdout --psm 3
    /// tsv` output captured against this crate's own fixture — proves the
    /// parser keeps only level-5 (word) rows and skips the header/
    /// page/block/para/line summary rows, without needing a real
    /// `tesseract` invocation for this specific assertion.
    #[test]
    fn parses_only_level_5_word_rows_from_real_captured_output() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                    1\t1\t0\t0\t0\t0\t0\t0\t400\t100\t-1\t\n\
                    2\t1\t1\t0\t0\t0\t120\t38\t159\t20\t-1\t\n\
                    3\t1\t1\t1\t0\t0\t120\t38\t159\t20\t-1\t\n\
                    4\t1\t1\t1\t1\t0\t120\t38\t159\t20\t-1\t\n\
                    5\t1\t1\t1\t1\t1\t120\t38\t74\t16\t90.629539\tHELLO\n\
                    5\t1\t1\t1\t1\t2\t200\t38\t79\t20\t88.491943\tWORLD\n";

        let words = parse_word_boxes_tsv(tsv);

        assert_eq!(words.len(), 2, "only the two level-5 rows should parse");
        assert_eq!(words[0].text, "HELLO");
        assert_eq!(words[0].x, 120);
        assert_eq!(words[0].y, 38);
        assert_eq!(words[0].width, 74);
        assert_eq!(words[0].height, 16);
        assert!((words[0].confidence - 90.629_54).abs() < 1e-3);
        assert_eq!(words[1].text, "WORLD");
    }

    #[test]
    fn extracts_words_with_boxes_and_confidence_from_the_sample_fixture() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture).expect("open fixture");

        let words = word_boxes(&image, "eng").expect("word_boxes");

        assert!(
            words.iter().any(|w| w.text.eq_ignore_ascii_case("hello")),
            "expected a HELLO word among {words:?}"
        );
        for word in &words {
            assert!(
                (0.0..=100.0).contains(&word.confidence),
                "confidence out of tesseract's 0-100 range: {word:?}"
            );
            assert!(word.width > 0 && word.height > 0, "empty box: {word:?}");
        }
    }
}

#[cfg(test)]
mod ocr_pipeline_probe {
    use super::add_text_layer;
    use crate::export::{DocumentMetadata, write_pdf};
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

        write_pdf(
            &[image],
            200.0,
            None,
            &image_only,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .expect("write_pdf");
        let mut progress_calls = Vec::new();
        add_text_layer(&image_only, &searchable, "eng", 1, &mut |fraction| {
            progress_calls.push(fraction);
        })
        .expect("add_text_layer");
        assert_eq!(
            progress_calls,
            vec![1.0],
            "single-page OCR should report exactly one progress update, at 100%"
        );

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

    /// Runs the real `ocrmypdf` subprocess over a genuine multi-page PDF
    /// (default concurrency, not `--jobs 1`) — the case
    /// `parse_ocrmypdf_progress_line`'s doc comment says arrives
    /// out-of-order. Confirms `add_text_layer`'s progress reporting
    /// survives that in practice, not just against a hand-captured log:
    /// more than one distinct update fires (real per-page granularity,
    /// not one lump 0->1 jump) and the final update is exactly 1.0.
    #[test]
    fn multi_page_ocr_reports_incremental_progress_under_real_concurrency() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture).expect("open fixture");
        let pages = vec![image.clone(), image.clone(), image];

        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let image_only = temp_dir.join(format!("scanrpaper-ocr-multi-test-{pid}-image.pdf"));
        let searchable = temp_dir.join(format!("scanrpaper-ocr-multi-test-{pid}-searchable.pdf"));

        write_pdf(
            &pages,
            200.0,
            None,
            &image_only,
            &DocumentMetadata::default(),
            &[],
            &mut |_| {},
        )
        .expect("write_pdf");
        let mut progress_calls = Vec::new();
        add_text_layer(
            &image_only,
            &searchable,
            "eng",
            pages.len(),
            &mut |fraction| {
                progress_calls.push(fraction);
            },
        )
        .expect("add_text_layer");

        assert!(
            progress_calls.len() > 1,
            "expected more than one progress update across 3 pages, got {progress_calls:?}"
        );
        assert_eq!(
            progress_calls.last().copied(),
            Some(1.0),
            "the last progress update must reach 100%, got {progress_calls:?}"
        );
        assert!(
            progress_calls.windows(2).all(|w| w[1] > w[0]),
            "each update should move strictly forward (a HashSet-backed \
             \"distinct pages seen\" count can't regress), got {progress_calls:?}"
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

#[cfg(test)]
mod progress_line_probe {
    use super::parse_ocrmypdf_progress_line;

    /// Pins the exact `ocrmypdf 17.10.0 --verbose 1` stderr lines captured
    /// by hand-running it (default concurrency, 3 pages) against a real
    /// multi-page PDF before this parser was written — see
    /// `add_text_layer`'s doc comment. Real progress lines arrive
    /// out of order under concurrency (`1, 3, 2` here) and each page's
    /// number appears exactly once in this form.
    const CAPTURED_LOG: &[&str] = &[
        "ocrmypdf 17.10.0",
        "Running: ['tesseract', '--version']",
        "Gathering info with 1 thread workers",
        "Using Tesseract OpenMP thread limit 3",
        "    1 Running: ['tesseract', '-l', 'eng', '000001_ocr.png', '000001_ocr_hocr', 'hocr', 'txt']",
        "    3 Running: ['tesseract', '-l', 'eng', '000003_ocr.png', '000003_ocr_hocr', 'hocr', 'txt']",
        "    2 Running: ['tesseract', '-l', 'eng', '000002_ocr.png', '000002_ocr_hocr', 'hocr', 'txt']",
        "Parsing 3 pages with HocrParser",
        "Postprocessing...",
        // The final Ghostscript PDF/A pass reprints bare "Page N" lines —
        // same page numbers, unrelated format, must NOT match (or
        // progress would double-count/overshoot 100%).
        "Processing pages 1 through 3.",
        "Page 1",
        "Page 2",
        "Page 3",
        "Auto mode: produced PDF/A via Ghostscript",
    ];

    #[test]
    fn extracts_page_numbers_only_from_the_per_page_ocr_invocation_line() {
        let pages: Vec<u32> = CAPTURED_LOG
            .iter()
            .filter_map(|line| parse_ocrmypdf_progress_line(line))
            .collect();
        assert_eq!(
            pages,
            vec![1, 3, 2],
            "must extract exactly the three real per-page lines, in the \
             (possibly out-of-order) sequence they appear, and not the \
             later bare \"Page N\" lines from the PDF/A pass"
        );
    }

    #[test]
    fn ignores_the_non_numbered_version_check_line() {
        // No leading page number at all — must not panic on the missing
        // number or misparse "Running:" itself as one.
        assert_eq!(
            parse_ocrmypdf_progress_line("Running: ['tesseract', '--version']"),
            None
        );
    }
}
