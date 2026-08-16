# Tech stack

> **Contents:** Candidate and committed crates/libraries for SANE access, imaging, OCR, and PDF/DjVu export, plus the libcosmic UI toolkit.
> **When to read:** Adding a dependency; checking what's already committed.
>
> **Status:** UI, SANE, PNG/PNM imaging, the file-based document model, PDF export (image-only and searchable), crop/pixel adjustments, `unpaper`-based cleanup, and OCR are committed (as of 2026-08-16, Phase 4). DjVu export remains a candidate pending implementation. Mark a choice **[committed]** and back it with an ADR or a note here once code depends on it.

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

- **`image`** (`default-features = false, features = ["png", "pnm"]`) — **[committed]** pure-Rust decode/encode, the base type (`DynamicImage`) for in-memory page images. `pnm` added in Phase 3 solely so `unpaper.rs` can round-trip through the PNM format `unpaper` itself reads/writes (it doesn't support PNG).
- **Crop/brightness/contrast/negate/unsharpen/threshold** — **[committed]**, Phase 3, `document.rs`'s `Adjustments`/`CropRect` + `image`'s own `DynamicImage::{crop_imm, brighten, adjust_contrast, unsharpen, invert}` methods. Threshold (binarization) is hand-rolled (`image` has no built-in threshold op) as a per-pixel `min(r,g,b) < cutoff` comparison, matching scantpaper's `do_threshold` semantics. `imageproc` was not needed — `image`'s own API covered every v1 operation.
- **`unpaper`** (external binary, not a Rust dependency) — **[committed]**, Phase 3, `unpaper.rs`. Shells out to the system `unpaper` CLI (matching scantpaper's own `subprocess.run` approach — `unpaper` has no library API to bind against) for deskew/blackfilter/noisefilter; PNM temp files round-trip each call. System requirement: `unpaper` on `$PATH` (confirmed locally: 7.0.0). UI greys out cleanup when absent (`unpaper::is_available()`, checked at startup) rather than failing a scan attempt.

## OCR

- **`ocrmypdf`** (external CLI, not a Rust dependency) — **[committed]**, Phase 4, `ocr.rs`. Runs tesseract internally and embeds the searchable text layer directly into a PDF in one step (`ocrmypdf --language <lang> --output-type pdf <in> <out>`) — no direct tesseract/libtesseract binding in our own code at all. Not adopted: `leptess` (direct libtesseract binding) + hand-rolled hOCR-driven invisible-text embedding via `printpdf` — more native (no extra runtime dependency beyond tesseract itself), but real engineering risk getting text positioning to align with the image, and scantpaper itself doesn't hand-roll this either (see below). System requirement: `ocrmypdf` and `tesseract` + language data (`tesseract-ocr`, `tesseract-ocr-<lang>`) on `$PATH`. Confirmed locally: `ocrmypdf` 17.10.0, `tesseract` 5.5.3.
  - Language enumeration shells out separately to `tesseract --list-langs` (`ocr::list_languages`) — matches scantpaper's own approach, which shells out for this even though it uses a direct libtesseract binding (`tesserocr`) for the OCR itself.
  - scantpaper's actual embedding mechanism (researched before choosing this path): tesseract is invoked via `tesserocr` to produce hOCR, which is then run through `ocrmypdf`'s Python API (`_hocr_to_ocr_pdf`, explicitly marked *experimental* in ocrmypdf's own docs) — i.e. scantpaper itself relies on `ocrmypdf` for the actual invisible-text embedding, it just supplies the hOCR itself rather than letting `ocrmypdf` run tesseract. We let `ocrmypdf` do both, which is simpler and avoids depending on an experimental API surface.

## PDF / DjVu export

- **`printpdf`** (`features = ["embedded_images"]`) — **[committed]**, see `decisions/0003-pdf-crate.md`. Image-only export (`export.rs`): each page placed on a PDF page sized to its true pixel dimensions/DPI. Not adopted: `lopdf` (lower-level, more manual work for the same result). Pins its own `image = "0.24.3"`, conflicting with our `image = "0.25"` — worked around by round-tripping page images through PNG bytes and decoding with `printpdf::image_crate`'s own decoder (see the ADR). Searchable-text-layer story is handled by `ocrmypdf` post-processing the image-only PDF (see "OCR" above), not by `printpdf` itself.
- DjVu writing: no mature pure-Rust crate known yet — likely shells out to `djvulibre` tools (`cjb2`/`c44`/`djvm`, as gscan2pdf/scantpaper themselves do) rather than reimplementing DjVu encoding; DjVu's hidden-text layer is a separate mechanism from PDF's (`djvused`'s `set-txt`, not `ocrmypdf`). Confirm and note as an ADR once export is built — deferred out of Phase 4 since no DjVu image export exists yet either.

## Session/document persistence

- **`serde`** + **`serde_json`** — **[committed]**. `document.rs`'s `Manifest` (page order, per-page rotation) serializes to `manifest.json` inside each session directory, written via temp-file-then-atomic-`rename()` for crash safety. Chosen over SQLite (scantpaper's approach) per explicit user direction: less complexity, no binary-format corruption risk, and the atomic-rename pattern gives the same all-or-nothing durability without a DB dependency.

## Concurrency / runtime

- **`tokio`** (`features = ["full"]`, pulled in by the `cosmic-app-template` scaffold) — **[committed]**. libcosmic/iced's executor is tokio-backed; blocking SANE calls run via `tokio::task::spawn_blocking` from a `cosmic::task::future(async move { ... })` command, keeping the UI thread free. See `architecture.md`'s "Blocking SANE calls" section. The same pattern is the default plan for OCR calls (also blocking C-library calls) once that lands.
