# Vision

> **Contents:** What scanrpaper is, why it exists as a rewrite, what "feature parity" means here, and what we are not building.
> **When to read:** Evaluating whether a proposed feature fits the project; deciding how closely to follow gscan2pdf's behavior.

**scanrpaper** is a Rust application that lets a user drive a SANE-supported scanner (flatbed or ADF) to produce a multi-page, optionally OCR'd, searchable PDF or DjVu — the same job [gscan2pdf](https://gitlab.gnome.org/World/gscan2pdf) (Debian package `scantpaper`) has done since 2006. The UI is built on [libcosmic](https://github.com/pop-os/libcosmic), the toolkit behind the COSMIC desktop, rather than Gtk3.

## Why a rewrite

- gscan2pdf's Perl/Gtk3 stack is showing its age: Gtk3 is legacy, Perl-Gtk bindings are a thin and increasingly unmaintained layer, and the codebase predates modern async/threading idioms.
- A memory-safe, single-binary, no-runtime-interpreter implementation is easier to package, sandbox, and maintain long-term.
- libcosmic gives a modern, native-feeling UI on Linux (especially COSMIC/Pop!_OS) with an actively developed toolkit, without giving up cross-desktop portability (it runs anywhere iced runs).

## What "feature parity" means

gscan2pdf is the *behavioral reference*, not a porting template (see `principles.md`). Concretely, scanrpaper aims to eventually support what a working gscan2pdf user actually relies on:

- Scanner discovery and configuration via SANE (device list, resolution, scan mode, source/ADF, paper size).
- Preview scan, then full-resolution scan, with a page-thumbnail manager (reorder, delete, rotate, renumber pages).
- Per-page image operations: rotate, crop, deskew, threshold/brightness/contrast, unpaper-style cleanup.
- OCR via a pluggable engine (tesseract, matching gscan2pdf's default) producing a searchable text layer.
- Multi-format export: PDF (with OCR text layer), DjVu, and plain image formats (PNG/JPEG/TIFF).
- Batch/session workflow: scan many pages across possibly multiple scan passes into one document, save, resume.
- Sane defaults and a "just scan" happy path that doesn't require touching settings for the common case.

We are not committed to matching every menu item gscan2pdf has accumulated over two decades — see `gaps.md` for explicit scope calls as they're made.

## What we are *not* building

- A general-purpose image editor. Image operations exist only insofar as they serve the scan-to-document workflow.
- A document management system (search, tagging, library across many documents) — scanrpaper produces documents, it doesn't archive them.
- A mobile or web app. Desktop Linux (with libcosmic/iced's portability as a bonus, not a goal) is the target.
- A fork that stays wire-compatible with gscan2pdf's config files or Perl plugin API. Config format and extensibility are free to be redesigned.

## Operating constraints

- **Local execution**, no network dependency for the core scan → OCR → save loop.
- **SANE is the scanner abstraction layer**, same as gscan2pdf — we do not talk to scanner hardware/drivers directly.
- **Depends on system libraries** where wrapping is the pragmatic choice (SANE, tesseract, and likely leptonica/poppler-adjacent tooling for PDF/DjVu) — see `tech-stack.md` for what's committed.
