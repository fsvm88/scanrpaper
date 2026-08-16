// SPDX-License-Identifier: GPL-3.0-only

//! Image-only PDF export (Phase 4 adds an OCR text layer). Pages round-trip
//! through PNG bytes rather than `Image::from_dynamic_image` because
//! `printpdf` pins a different major `image` version than we do — see ADR
//! 0003.

use std::fs::File;
use std::io::{BufWriter, Cursor};
use std::path::Path;

use image::DynamicImage;
use printpdf::{Image, ImageTransform, Mm, PdfDocument, PdfLayerIndex, PdfPageIndex};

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
