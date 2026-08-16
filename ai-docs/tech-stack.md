# Tech stack

> **Contents:** Candidate and committed crates/libraries for SANE access, imaging, OCR, and PDF/DjVu export, plus the libcosmic UI toolkit.
> **When to read:** Adding a dependency; checking what's already committed.
>
> **Status:** nothing is committed yet (as of 2026-08-16) — this file lists candidates pending the first real implementation work. Mark a choice **[committed]** and back it with an ADR or a note here once code depends on it.

## Language

**Rust**, entire system — see `vision.md` for rationale (memory safety, single-binary packaging, no interpreter runtime).

## UI

- **`libcosmic`** — **[chosen, per user direction]** the application UI toolkit, built on `iced`. Elm-architecture (Message/update/view). Younger and less documented than Gtk3/GTK3 (gscan2pdf's and scantpaper's toolkit) or mature `iced` apps — expect to read libcosmic's own source/examples more than usual. **Exception to the "pin versions" convention:** consumed as a git dependency (no crates.io releases) — pin by git `rev`, not a version string; record the pinned rev here once Step 5 (workspace scaffold) lands.
- `iced` — the underlying toolkit libcosmic wraps; relevant directly for anything libcosmic doesn't yet expose (custom widgets, subscriptions for async work).

## Scanner access (SANE)

- **`libsane-rs`** — **[committed]**, see `decisions/0001-sane-binding.md`. Rust bindings to libsane. Consumed as a git dependency (no crates.io release) — same "pin versions" exception as libcosmic above:
  ```toml
  libsane = { git = "https://github.com/ColinTimBarndt/libsane-rs", rev = "0df1248078da394ae0c4f40f4a34806e1a44cd31" }
  ```
  Not adopted: `sane-scan` (crates.io) — its bindgen (0.59.2, unmaintained since 2023) fails to build against SANE 1.4.0's headers (anonymous-union bindgen panic). Fallback if `libsane-rs` proves insufficient: hand-rolled FFI over `libsane` via `bindgen` directly (SANE's C API is small and stable, so this is a reasonable fallback, not a last resort).

System requirement either way: `sane` / `sane-backends` installed (provides `libsane` and the actual scanner drivers). Confirmed locally: `sane-backends` 1.4.0.

## Imaging

Candidates, none committed yet:

- `image` — pure-Rust decode/encode for common raster formats, likely the base type for in-memory page images.
- `imageproc` — rotate/threshold/basic filters on top of `image`; check whether it covers deskew or whether that needs a dedicated algorithm/crate.
- unpaper-equivalent cleanup: gscan2pdf shells out to the standalone `unpaper` binary. Options: shell out similarly (simplest, matches gscan2pdf exactly), or reimplement the specific operations needed with `image`/`imageproc`. Decide once the feature is scoped — note the call in an ADR.

## OCR

- **tesseract** — gscan2pdf's default engine; matching it is the default plan. Binding candidates: `leptess` (wraps `libtesseract` + `libleptonica`), or direct FFI. Check maintenance status before committing.

System requirement: `tesseract` + language data (`tesseract-ocr`, `tesseract-data-<lang>`) if a binding wraps the system library rather than vendoring.

## PDF / DjVu export

Candidates, none committed yet:

- PDF writing: `printpdf` or `lopdf` — need a searchable-text-layer story (embedding positioned OCR text under/over the image), check which crate supports that cleanly before choosing.
- DjVu writing: no mature pure-Rust crate known yet — likely shells out to `djvulibre` tools (`cjb2`/`c44`/`djvm`, as gscan2pdf itself does) rather than reimplementing DjVu encoding. Confirm and note as an ADR once export is built.

## Concurrency / runtime

Not yet decided — depends on how libcosmic/iced wants async work structured (subscriptions vs. a bundled `tokio` runtime for SANE I/O and OCR calls, which are both blocking C-library calls). Revisit once the SANE and OCR layers exist.
