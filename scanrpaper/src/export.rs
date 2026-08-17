// SPDX-License-Identifier: GPL-3.0-only

//! Image-only PDF export (Phase 4 adds an OCR text layer), plus plain
//! per-page image (PNG/JPEG) and multi-page TIFF export (Phase 6). PDF
//! pages round-trip through PNG bytes rather than `Image::from_dynamic_image`
//! because `printpdf` pins a different major `image` version than we do —
//! see ADR 0003.

use std::fs::File;
use std::io::{BufWriter, Cursor};
use std::path::{Path, PathBuf};

use image::DynamicImage;
use printpdf::{Image, ImageTransform, Mm, PdfDocument, PdfLayerIndex, PdfPageIndex};
use tiff::encoder::{TiffEncoder, colortype};

pub fn write_pdf(pages: &[DynamicImage], dpi: f32, path: &Path) -> Result<(), String> {
    let mut pages = pages.iter();
    let first = pages
        .next()
        .ok_or_else(|| "no pages to export".to_string())?;

    let (page_w_mm, page_h_mm) = page_size_mm(first, dpi);
    let (doc, page_id, layer_id) = PdfDocument::new(
        "scanrpaper document",
        Mm(page_w_mm),
        Mm(page_h_mm),
        "Layer 1",
    );
    place_image(&doc, page_id, layer_id, first, dpi)?;

    for image in pages {
        let (page_w_mm, page_h_mm) = page_size_mm(image, dpi);
        let (page_id, layer_id) = doc.add_page(Mm(page_w_mm), Mm(page_h_mm), "Layer 1");
        place_image(&doc, page_id, layer_id, image, dpi)?;
    }

    let mut writer = BufWriter::new(File::create(path).map_err(|err| err.to_string())?);
    doc.save(&mut writer).map_err(|err| err.to_string())
}

fn page_size_mm(image: &DynamicImage, dpi: f32) -> (f32, f32) {
    const MM_PER_INCH: f32 = 25.4;
    (
        image.width() as f32 / dpi * MM_PER_INCH,
        image.height() as f32 / dpi * MM_PER_INCH,
    )
}

fn place_image(
    doc: &printpdf::PdfDocumentReference,
    page_id: PdfPageIndex,
    layer_id: PdfLayerIndex,
    image: &DynamicImage,
    dpi: f32,
) -> Result<(), String> {
    let mut png_bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .map_err(|err| err.to_string())?;

    let decoder = printpdf::image_crate::codecs::png::PngDecoder::new(Cursor::new(&png_bytes))
        .map_err(|err| err.to_string())?;
    let pdf_image = Image::try_from(decoder).map_err(|err| err.to_string())?;

    let layer = doc.get_page(page_id).get_layer(layer_id);
    pdf_image.add_to_layer(
        layer,
        ImageTransform {
            dpi: Some(dpi),
            ..Default::default()
        },
    );
    Ok(())
}

/// Which raster format to export pages as (`ImageFormat::Jpeg` never
/// applies to a page with alpha — `image`'s own JPEG encoder rejects it, so
/// callers must have already flattened/converted such pages upstream if
/// that's ever a real case; scanrpaper's own scan pipeline never produces
/// alpha).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageExportFormat {
    Png,
    Jpeg,
}

impl ImageExportFormat {
    fn extension(self) -> &'static str {
        match self {
            ImageExportFormat::Png => "png",
            ImageExportFormat::Jpeg => "jpg",
        }
    }

    fn image_format(self) -> image::ImageFormat {
        match self {
            ImageExportFormat::Png => image::ImageFormat::Png,
            ImageExportFormat::Jpeg => image::ImageFormat::Jpeg,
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
) -> Result<Vec<PathBuf>, String> {
    if pages.is_empty() {
        return Err("no pages to export".to_string());
    }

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
        if let Err(err) = page.save_with_format(temp_path, format.image_format()) {
            for written in &temp_paths {
                let _ = std::fs::remove_file(written);
            }
            return Err(err.to_string());
        }
    }

    for (temp_path, final_path) in temp_paths.iter().zip(&final_paths) {
        std::fs::rename(temp_path, final_path).map_err(|err| err.to_string())?;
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

/// Writes every page into one multi-page TIFF (one IFD per page, all
/// uncompressed `RGB8`/`Gray8` — matching scantpaper's own default of no
/// TIFF compression unless the user picks one, which scanrpaper doesn't
/// yet expose, see `ai-docs/gaps.md`). Grayscale pages (e.g. thresholded
/// pages) are written as single-channel `Gray8` rather than upconverted to
/// RGB, avoiding a 3x size bump for no benefit.
pub fn write_tiff(pages: &[DynamicImage], path: &Path) -> Result<(), String> {
    if pages.is_empty() {
        return Err("no pages to export".to_string());
    }
    let mut writer = BufWriter::new(File::create(path).map_err(|err| err.to_string())?);
    let mut encoder = TiffEncoder::new(&mut writer).map_err(|err| err.to_string())?;
    for image in pages {
        match image {
            DynamicImage::ImageLuma8(gray) => encoder
                .write_image::<colortype::Gray8>(gray.width(), gray.height(), gray.as_raw())
                .map_err(|err| err.to_string())?,
            _ => {
                let rgb = image.to_rgb8();
                encoder
                    .write_image::<colortype::RGB8>(rgb.width(), rgb.height(), rgb.as_raw())
                    .map_err(|err| err.to_string())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod format_matrix_probe {
    use super::{ImageExportFormat, write_images, write_tiff};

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
        let written = write_images(&pages, ImageExportFormat::Jpeg, &path).expect("write");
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
    fn writes_multi_page_tiff_with_one_ifd_per_page() {
        let path = temp_path("multi.tiff");
        let pages = vec![fixture(), fixture()];
        write_tiff(&pages, &path).expect("write_tiff");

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
}
