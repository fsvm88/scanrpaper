# 0003 — PDF export crate: `printpdf` over `lopdf`

**Status:** accepted, 2026-08-16.

## Context

Phase 2 needs image-only PDF export: place each scanned page on a PDF page sized to match its true pixel dimensions and DPI (matching scantpaper's `img2pdf`-based approach — see the scantpaper research summarized in the Phase 2 plan). Candidates from `tech-stack.md`: `printpdf` (higher-level) and `lopdf` (lower-level, more control).

## What was tried

Spiked `printpdf = "0.7"` with `features = ["embedded_images"]`: generated a synthetic 900×600px test image (a checkerboard, standing in for a scanned page) tagged at 300 DPI, built a one-page PDF via `PdfDocument::new(title, Mm(page_w), Mm(page_h), layer_name)` sized from the image's pixel dimensions and DPI, and placed the image with `Image::add_to_layer(layer, ImageTransform { dpi: Some(300.0), ..Default::default() })` — `printpdf` computes point-per-pixel scaling from the given DPI itself (`src/image.rs`'s `add_to_layer`), so no manual pixel→point math was needed beyond computing the page size the same way.

Verified with real PDF tooling (not just "it didn't error"): `pdfinfo` reported the output page size as 216×144pt, which is exactly 900px/300dpi × 600px/300dpi in inches × 72 — confirming the DPI-aware placement is correct, not just "some PDF got written." `pdftoppm -r 150` re-rendered the PDF back to a PNG and the checkerboard pattern came back undistorted and filling the page, confirming visual correctness too.

**Real integration snag, worked around:** `printpdf` 0.7 pins `image = "0.24.3"` internally, which conflicts with our own `image = "0.25"` (`Cargo.toml`, used by `sane.rs`/`document.rs`) — `image`'s `DynamicImage` is a different, incompatible type across that major-version boundary, so `Image::from_dynamic_image(&DynamicImage)` can't take our `DynamicImage` directly. Worked around by **not** using `from_dynamic_image`: encode our page to PNG bytes with our own `image` 0.25 (`DynamicImage::write_to(..., ImageFormat::Png)`), then hand those bytes to `printpdf::image_crate::codecs::png::PngDecoder` (printpdf's own vendored `image` 0.24, reached via its `image_crate` re-export) and `Image::try_from(decoder)`. This is exactly the pattern printpdf's own `examples/image.rs` uses (decoder → `Image::try_from`), so it's not a workaround-of-a-workaround — it's the crate's intended API shape; only the "which decoder" choice (PNG bytes we already have, vs. loading a fresh file) is specific to our case. Also needed `use ::image::...` (not `use image::...`) in files that also `use printpdf::*`, since printpdf re-exports its vendored `image` crate as a `image` module under that glob, shadowing the top-level `image` crate name.

## Decision

Use `printpdf = { version = "0.7", features = ["embedded_images"] }`. Not adopted: `lopdf` directly — `printpdf` already gets us correct DPI-aware image placement with a handful of lines and is itself built on `lopdf` under the hood (confirmed via `cargo build`'s dependency graph), so hand-rolling the same placement math against `lopdf`'s lower-level API would just re-derive what `printpdf` already provides.

Page-encode path for `document.rs`/`export.rs`: always go through PNG-bytes → `printpdf`'s own PNG decoder, never `from_dynamic_image`, to avoid the version-mismatch trap above. Worth revisiting if `printpdf` ever bumps its `image` dependency to 0.25+.

## What would invalidate this

- OCR text-layer export (Phase 4) needs invisible positioned text, not just images — confirm `printpdf`'s text/font API covers PDF render-mode-3 (invisible) text runs at arbitrary positions before assuming this crate carries through unchanged into Phase 4; if it can't, that's a Phase 4 ADR, not a reason to revisit this one.
- If `printpdf` synced its `image` dependency to 0.25+, the PNG-bytes-roundtrip workaround becomes unnecessary (simplify then, not required now).

## Amendment — 2026-12-06: `printpdf` 0.7 → 0.13

`printpdf` 0.8+ replaced the layer-based API (`PdfDocument::new(title, w, h, layer)` / `add_to_layer` / `use_text`) with an ops-based one: a `PdfDocument` holding `Vec<PdfPage>`, each page a `Vec<Op>`; images are registered with `doc.add_image(&RawImage)` and placed with `Op::UseXobject`. The decision itself (printpdf over hand-rolled `lopdf`) stands. What changed, all verified against the 0.13.1 source rather than assumed:

- **The image-version workaround is gone.** 0.13 depends on `image = "0.25"`, matching ours, so pages go straight through `RawImage::from_dynamic_image` — the PNG-bytes round-trip and the `printpdf::image_crate` error variants were removed, as this ADR anticipated. `image` 0.24 and `tiff` 0.9 dropped out of the dependency tree with it.
- **Placement is now done in exact points.** Page boxes and the image's size both come from one `page_size_pt` (`pixels * 72 / dpi`). The image is placed with `XObjectTransform { no_auto_scale: true, scale_x, scale_y }`, not `dpi: Some(dpi)`, because printpdf's own pixel→pt path (`Px::into_pt`, and `PdfPage::new`'s `Mm` → `Pt`) goes through millimetres with a truncated factor. That lands a few 1e-5 pt off (900 px @ 300 dpi → 216.00002 pt), and `pdftoppm` at native DPI then rounds the page up by one pixel. That is cosmetic, but it's a visible white sliver. `pdf_lossless_probe::the_image_fills_its_page_exactly` renders a solid-color page at its own DPI and checks exact dimensions plus non-white edges; it fails (601×451 vs 600×450) under the `dpi`-based placement. Not checked whether 0.7 had the same rounding.
- **New trap, now pinned by a test: the default save options are lossy.** `PdfSaveOptions::default()` carries `image_optimization: Some(ImageOptimizationOptions::default())`, which re-encodes color images as JPEG (quality 0.85) and nearest-neighbour downscales any image over 2 MB uncompressed. `write_pdf` passes `image_optimization: None` (raw pixels, then Flate-compressed losslessly by the default `optimize: true` pass). `export.rs`'s `pdf_lossless_probe` exports a 3.2 MB color page and requires a pixel-exact round trip through `pdfimages -png`; it fails under the default options (confirmed by temporarily reverting). Builtin-Helvetica text is mapped to WinAnsi: `invisible_text_probe::non_ascii_words_round_trip_exactly` pins accented words, `ß` and `€` through `pdftotext`. Characters outside WinAnsi (e.g. Greek, CJK) were not tested and can't be shown by a standard font.
- **Invisible text** uses `Op::SetTextRenderingMode { mode: TextRenderingMode::Invisible }` with builtin Helvetica, one `BT … ET` per word. That's required, not stylistic: `Op::SetTextCursor` is written as a *relative* `Td`, so several cursor moves inside one text object would accumulate. Builtin fonts are only written into the file when some page's ops select them, so the "no unused font object on image-only exports" property holds without the old explicit lazy `add_builtin_font`.
- **Saving**: `PdfDocument::save_writer` documents that it does not report the writer's I/O errors, so `write_pdf` calls `save()` (returns bytes; non-fatal issues go to a warnings vec, logged via `tracing`) and writes the file itself, so a full disk still fails the export. `ExportError::WritePdf` now wraps `std::io::Error`.
- Metadata goes through `doc.metadata.info`; keywords are still joined with a bare `","`, so the PDF/DjVu keyword-separator difference noted in `engineering-log.md` remains.
- Features: `default-features = false, features = ["images"]` (the default `html` feature pulls in the azul layout engine, which we don't use).
