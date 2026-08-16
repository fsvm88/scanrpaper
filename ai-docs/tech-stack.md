# Tech stack

> **Contents:** Candidate and committed crates/libraries for SANE access, imaging, OCR, and PDF/DjVu export, plus the libcosmic UI toolkit.
> **When to read:** Adding a dependency; checking what's already committed.
>
> **Status:** nothing is committed yet (as of 2026-08-16) — this file lists candidates pending the first real implementation work. Mark a choice **[committed]** and back it with an ADR or a note here once code depends on it.

## Language

**Rust**, entire system — see `vision.md` for rationale (memory safety, single-binary packaging, no interpreter runtime).

## UI

- **`libcosmic`** — **[chosen, per user direction]** the application UI toolkit, built on `iced`. Elm-architecture (Message/update/view). Younger and less documented than Gtk3 (gscan2pdf's toolkit) or mature `iced` apps — expect to read libcosmic's own source/examples more than usual.
- `iced` — the underlying toolkit libcosmic wraps; relevant directly for anything libcosmic doesn't yet expose (custom widgets, subscriptions for async work).

## Scanner access (SANE)

Candidates, none committed yet:

- `sane-scan` — Rust bindings to libsane. Check maintenance status/API coverage before committing.
- Hand-rolled FFI over `libsane` via `bindgen` — fallback if no maintained binding crate covers what's needed (SANE's C API is small and stable, so this is a reasonable fallback, not a last resort).

System requirement either way: `sane` / `sane-backends` installed (provides `libsane` and the actual scanner drivers).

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
