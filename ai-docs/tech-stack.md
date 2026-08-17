# Tech stack

> **Contents:** Candidate and committed crates/libraries for SANE access, imaging, OCR, and PDF/DjVu export, plus the libcosmic UI toolkit.
> **When to read:** Adding a dependency; checking what's already committed.
>
> **Status:** UI, SANE (with live scan progress), PNG/PNM imaging, the file-based document model, PDF export (image-only and searchable), DjVu export (image-only and searchable), crop/pixel adjustments, `unpaper`-based cleanup, and OCR are all committed (as of 2026-08-16, Phase 6 in progress). Mark a choice **[committed]** and back it with an ADR or a note here once code depends on it.

## Language

**Rust**, entire system — see `vision.md` for rationale (memory safety, single-binary packaging, no interpreter runtime).

## UI

- **`libcosmic`** — **[committed]** the application UI toolkit, built on `iced`. Elm-architecture (Message/update/view). Younger and less documented than Gtk3/GTK3 (gscan2pdf's and scantpaper's toolkit) or mature `iced` apps — expect to read libcosmic's own source/examples more than usual. **Exception to the "pin versions" convention:** consumed as a git dependency (no crates.io releases) — pinned by git `rev`, not a version string:
  ```toml
  libcosmic = { git = "https://github.com/pop-os/libcosmic.git", rev = "1f8d8786940cc6db59d412153c5a03f69a20375c" }
  ```
  Scaffolded via `cargo generate gh:pop-os/cosmic-app-template`, wrapped in a workspace (root `Cargo.toml`, `members = ["scanrpaper"]`) so future crates (SANE wrapper, document model, etc., see `architecture.md`) are sibling additions, not a restructuring.
- `iced` — the underlying toolkit libcosmic wraps; relevant directly for anything libcosmic doesn't yet expose (custom widgets, subscriptions for async work).

## Scanner access (SANE)

- **`libsane-rs`** — **[committed]**, see `decisions/0001-sane-binding.md`. Rust bindings to libsane. Consumed as a git dependency (no crates.io release) — same "pin versions" exception as libcosmic above:
  ```toml
  libsane = { git = "https://github.com/ColinTimBarndt/libsane-rs", rev = "0df1248078da394ae0c4f40f4a34806e1a44cd31" }
  ```
  Not adopted: `sane-scan` (crates.io) — its bindgen (0.59.2, unmaintained since 2023) fails to build against SANE 1.4.0's headers (anonymous-union bindgen panic). Fallback if `libsane-rs` proves insufficient: hand-rolled FFI over `libsane` via `bindgen` directly (SANE's C API is small and stable, so this is a reasonable fallback, not a last resort).

System requirement either way: `sane` / `sane-backends` installed (provides `libsane` and the actual scanner drivers). Confirmed locally: `sane-backends` 1.4.0.

## Imaging

- **`image`** (`default-features = false, features = ["png", "pnm", "jpeg"]`) — **[committed]** pure-Rust decode/encode, the base type (`DynamicImage`) for in-memory page images. `pnm` added in Phase 3 solely so `unpaper.rs`/`djvu.rs` can round-trip through the PNM format `unpaper`/`c44` themselves read/write (neither supports PNG). `jpeg` added in Phase 6 for `export.rs`'s `write_images` (plain JPEG export) — note `image`'s own `codecs::tiff` is deliberately *not* enabled, see "PDF / DjVu / TIFF / image / text export" below. **Gotcha found in Phase 5:** `DynamicImage::write_to(..., ImageFormat::Pnm)`'s default "Dynamic" header strategy writes the newer arbitrary-map `P7`/PAM format for 8-bit grayscale images (e.g. `Adjustments::threshold` output) instead of classic binary PGM (`P5`) — `unpaper` and `c44` both reject PAM outright. Both modules now use `PnmEncoder::with_subtype(PnmSubtype::Graymap(SampleEncoding::Binary))` (or `Pixmap` for color) explicitly instead of the convenience `write_to` call.
- **Crop/brightness/contrast/negate/unsharpen/threshold** — **[committed]**, Phase 3, `document.rs`'s `Adjustments`/`CropRect` + `image`'s own `DynamicImage::{crop_imm, brighten, adjust_contrast, unsharpen, invert}` methods. Threshold (binarization) is hand-rolled (`image` has no built-in threshold op) as a per-pixel `min(r,g,b) < cutoff` comparison, matching scantpaper's `do_threshold` semantics. `imageproc` was not needed — `image`'s own API covered every v1 operation.
- **`unpaper`** (external binary, not a Rust dependency) — **[committed]**, Phase 3, `unpaper.rs`. Shells out to the system `unpaper` CLI (matching scantpaper's own `subprocess.run` approach — `unpaper` has no library API to bind against) for deskew/blackfilter/noisefilter; PNM temp files round-trip each call. System requirement: `unpaper` on `$PATH` (confirmed locally: 7.0.0). UI greys out cleanup when absent (`unpaper::is_available()`, checked at startup) rather than failing a scan attempt.

## OCR

- **`ocrmypdf`** (external CLI, not a Rust dependency) — **[committed]**, Phase 4, `ocr.rs`. Runs tesseract internally and embeds the searchable text layer directly into a PDF in one step (`ocrmypdf --language <lang> --output-type pdf <in> <out>`) — no direct tesseract/libtesseract binding in our own code at all. Not adopted: `leptess` (direct libtesseract binding) + hand-rolled hOCR-driven invisible-text embedding via `printpdf` — more native (no extra runtime dependency beyond tesseract itself), but real engineering risk getting text positioning to align with the image, and scantpaper itself doesn't hand-roll this either (see below). System requirement: `ocrmypdf` and `tesseract` + language data (`tesseract-ocr`, `tesseract-ocr-<lang>`) on `$PATH`. Confirmed locally: `ocrmypdf` 17.10.0, `tesseract` 5.5.3.
  - Language enumeration shells out separately to `tesseract --list-langs` (`ocr::list_languages`) — matches scantpaper's own approach, which shells out for this even though it uses a direct libtesseract binding (`tesserocr`) for the OCR itself.
  - scantpaper's actual embedding mechanism (researched before choosing this path): tesseract is invoked via `tesserocr` to produce hOCR, which is then run through `ocrmypdf`'s Python API (`_hocr_to_ocr_pdf`, explicitly marked *experimental* in ocrmypdf's own docs) — i.e. scantpaper itself relies on `ocrmypdf` for the actual invisible-text embedding, it just supplies the hOCR itself rather than letting `ocrmypdf` run tesseract. We let `ocrmypdf` do both, which is simpler and avoids depending on an experimental API surface.

## PDF / DjVu / TIFF / image / text export

- **`printpdf`** (`features = ["embedded_images"]`) — **[committed]**, see `decisions/0003-pdf-crate.md`. Image-only export (`export.rs`): each page placed on a PDF page sized to its true pixel dimensions/DPI. Not adopted: `lopdf` (lower-level, more manual work for the same result). Pins its own `image = "0.24.3"`, conflicting with our `image = "0.25"` — worked around by round-tripping page images through PNG bytes and decoding with `printpdf::image_crate`'s own decoder (see the ADR). Searchable-text-layer story is handled by `ocrmypdf` post-processing the image-only PDF (see "OCR" above), not by `printpdf` itself.
- **`djvulibre`** (external CLI tools `c44`/`djvm`/`djvused`, not a Rust dependency) — **[committed]**, Phase 5, `djvu.rs`. No mature Rust crate exists for DjVu; shells out matching scantpaper/gscan2pdf's own approach. `c44` (IW44 wavelet encoder) compresses each page — always, even for already-thresholded pages; `cjb2` (bitonal JB2 encoder) was **not** adopted for that case, since `cjb2` needs true 1-bit PBM input and `image` has no native 1-bit `DynamicImage` variant to produce one from our `Adjustments::threshold`-produced `Luma8` pages (see `gaps.md`). `djvm -c` merges per-page files into one document.
  - **Text layer**: DjVu's hidden-text mechanism (`djvused`'s `select N; set-txt <file>` — a sexp tree, not hOCR) needs positioned word data, but Phase 4 deliberately avoided a direct tesseract binding. Reused the existing OCR-PDF pipeline instead of adding a second one: `export::write_pdf` + `ocr::add_text_layer` produce a searchable PDF from the same page images, then `pdftotext -bbox` (poppler-utils) recovers per-word bounding boxes (points, top-left origin) from that PDF, converted to DjVu's pixel-space/bottom-left-origin sexp format and embedded via `djvused`. All words on a page are grouped under one `line` zone rather than real visual line breaks — `pdftotext -bbox` gives a flat word list, not line/paragraph structure; DjVu text search/selection works off the word-level tree regardless.
  - System requirement: `djvulibre` (Arch) / `djvulibre-bin` (Debian/Ubuntu) on `$PATH`. Confirmed locally: DjVuLibre 3.5.30.
  - `djvu::is_available()` checks that `djvm` can be **spawned**, not its exit status — unlike `unpaper`/`ocrmypdf`, `djvm` has no invocation (`--version`, `--help`, or bare) that exits 0; it always prints usage and exits 1 without a real command. `Command::output()` itself only errors when the binary can't be found/executed, which is the actual signal needed here.
- **`tiff`** (pinned `0.9`) — **[committed]**, Phase 6, `export.rs`'s `write_tiff`. Direct dependency rather than `image`'s own `codecs::tiff`: `image`'s `TiffEncoder` only writes a single frame, and scantpaper's own `.tif` export is one multi-page file, not one file per page — `tiff::encoder::TiffEncoder::write_image` called once per page (each call appends a new IFD) gives true multi-page output. No new supply-chain surface: `tiff` was already pulled in transitively at the same `0.9.1` via `printpdf`'s pinned `image = "0.24.3"` (see above), this just makes it a direct, explicitly-versioned dependency of our own code. Alternatives considered: enabling `image`'s `tiff` feature and writing one `.tif` per page like the PNG/JPEG path — rejected as a behavior regression from scantpaper's single-file convention for no benefit (the dependency was going to be in the tree regardless).
- **Plain PNG/JPEG export** — **[committed]**, Phase 6, `export.rs`'s `write_images`. No new dependency — reuses `image`'s own PNG/JPEG encoders (`jpeg` feature added, see "Imaging" above). One page reuses the user's chosen filename exactly; multiple pages get a zero-padded `_NNN` suffix, matching scantpaper's own multi-page-image naming (`file_menu_mixins.py`'s `_save_image`).
- **Plain text export** — **[committed]**, Phase 6, `ocr.rs`'s `extract_text` + `app.rs`'s `export_text`. No new OCR mechanism: reuses the existing write-image-PDF → `ocrmypdf` pipeline (see "OCR" above), then runs plain `pdftotext` (not `-bbox`) over the result and returns the text instead of embedding it. Multi-page output is one `.txt` file, pages joined by a form feed (`\x0c`) — `pdftotext`'s own page-separator convention on a multi-page PDF, kept for consistency even though each page here is OCR'd (and thus form-feed-joined) independently rather than via one multi-page PDF.

## Session/document persistence

- **`serde`** + **`serde_json`** — **[committed]**. `document.rs`'s `Manifest` (page order, per-page rotation) serializes to `manifest.json` inside each session directory, written via temp-file-then-atomic-`rename()` for crash safety. Chosen over SQLite (scantpaper's approach) per explicit user direction: less complexity, no binary-format corruption risk, and the atomic-rename pattern gives the same all-or-nothing durability without a DB dependency.

## App configuration

- **`cosmic_config`** (re-exported via `cosmic::cosmic_config`, `cosmic-app-template` scaffold) — **[committed]**. `config.rs`'s `Config` (`#[derive(CosmicConfigEntry)]`) persists `profiles: Vec<ScanProfile>` (Phase 6, named scan profiles) to a per-app RON file. `app.rs` holds the loaded `Config` and the `cosmic_config::Config` I/O handle (`config_handler`) as two separate fields — the derive's `write_entry`/`get_entry` need the handle, not just the deserialized data — and treats a handle-construction failure (`Config::new` returning `Err`, e.g. no writable config dir) as `config_handler: None`, making profile save/delete a silent no-op rather than a crash.

## Concurrency / runtime

- **`tokio`** (`features = ["full"]`, pulled in by the `cosmic-app-template` scaffold) — **[committed]**. libcosmic/iced's executor is tokio-backed; blocking SANE/OCR/DjVu calls run via `tokio::task::spawn_blocking` from a `cosmic::task::future(async move { ... })` (or `cosmic::task::stream`, for `StartScan`'s progress — see below) command, keeping the UI thread free. See `architecture.md`'s "Blocking SANE calls" section.
- **`futures`** (default features) — **[committed]**, Phase 6, `app.rs`'s `StartScan`. Already present transitively (iced/cosmic pull `futures-channel`/`futures-util`/`futures-core`), added as a direct dependency for `channel::mpsc::unbounded` and `stream::{once, StreamExt::chain}` — the plumbing behind live scan progress (`cosmic::task::stream` needs an actual `Stream`, which an `UnboundedReceiver` provides natively, chained with a `stream::once` that awaits the `spawn_blocking` `JoinHandle` for the final message).
