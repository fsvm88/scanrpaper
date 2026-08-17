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
use image::codecs::jpeg::JpegEncoder;
use printpdf::{Image, ImageTransform, Mm, PdfDocument, PdfLayerIndex, PdfPageIndex};
use tiff::encoder::compression::{Deflate, Lzw, Uncompressed};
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

/// TIFF compression scheme for `write_tiff` — mirrors the three choices
/// scantpaper's save dialog offers for TIFF (`file_menu_mixins.py`'s
/// compression combo: none/lzw/zip). `tiff`'s `Compressor` enum can't be
/// used directly here since it doesn't implement the `Compression` trait
/// itself (each concrete algorithm has its own associated `COMPRESSION_METHOD`
/// tag) — hence the explicit match per color type/compression pair below.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TiffCompression {
    #[default]
    None,
    Lzw,
    Deflate,
}

/// Writes every page into one multi-page TIFF (one IFD per page).
/// Grayscale pages (e.g. thresholded pages) are written as single-channel
/// `Gray8` rather than upconverted to RGB, avoiding a 3x size bump for no
/// benefit.
pub fn write_tiff(
    pages: &[DynamicImage],
    path: &Path,
    compression: TiffCompression,
) -> Result<(), String> {
    if pages.is_empty() {
        return Err("no pages to export".to_string());
    }
    let mut writer = BufWriter::new(File::create(path).map_err(|err| err.to_string())?);
    let mut encoder = TiffEncoder::new(&mut writer).map_err(|err| err.to_string())?;
    for image in pages {
        match image {
            DynamicImage::ImageLuma8(gray) => match compression {
                TiffCompression::None => encoder
                    .write_image_with_compression::<colortype::Gray8, _>(
                        gray.width(),
                        gray.height(),
                        Uncompressed,
                        gray.as_raw(),
                    ),
                TiffCompression::Lzw => encoder
                    .write_image_with_compression::<colortype::Gray8, _>(
                        gray.width(),
                        gray.height(),
                        Lzw,
                        gray.as_raw(),
                    ),
                TiffCompression::Deflate => encoder
                    .write_image_with_compression::<colortype::Gray8, _>(
                        gray.width(),
                        gray.height(),
                        Deflate::default(),
                        gray.as_raw(),
                    ),
            }
            .map_err(|err| err.to_string())?,
            _ => {
                let rgb = image.to_rgb8();
                match compression {
                    TiffCompression::None => encoder
                        .write_image_with_compression::<colortype::RGB8, _>(
                            rgb.width(),
                            rgb.height(),
                            Uncompressed,
                            rgb.as_raw(),
                        ),
                    TiffCompression::Lzw => encoder
                        .write_image_with_compression::<colortype::RGB8, _>(
                            rgb.width(),
                            rgb.height(),
                            Lzw,
                            rgb.as_raw(),
                        ),
                    TiffCompression::Deflate => encoder
                        .write_image_with_compression::<colortype::RGB8, _>(
                            rgb.width(),
                            rgb.height(),
                            Deflate::default(),
                            rgb.as_raw(),
                        ),
                }
                .map_err(|err| err.to_string())?;
            }
        }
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
