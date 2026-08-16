# Vision

> **Contents:** What scanrpaper is, why it exists as a rewrite, what "feature parity" means here, and what we are not building.
> **When to read:** Evaluating whether a proposed feature fits the project; deciding how closely to follow gscan2pdf's behavior.

**scanrpaper** is a Rust application that lets a user drive a SANE-supported scanner (flatbed or ADF) to produce a multi-page, optionally OCR'd, searchable PDF or DjVu — the same job this app's lineage has done since 2006. The UI is built on [libcosmic](https://github.com/pop-os/libcosmic), the toolkit behind the COSMIC desktop, rather than Gtk3.

## Two upstreams, one lineage

Same author, two implementations, not two names for the same thing:

- **[scantpaper v3](https://github.com/carygravel/scantpaper)** (Python/GTK3) — a ground-up rewrite of the original, and this project's **primary** reference. Its README states it exists to fix v2's architectural limits: no PDF/A support, poor handling of many-page documents, tedious crash recovery. It addresses these with SQLite-backed document storage — directly relevant prior art for scanrpaper's own document model (`architecture.md`).
- **[gscan2pdf v2](https://sourceforge.net/projects/gscan2pdf/)** (Perl/Gtk3, source at `git://git.code.sf.net/p/gscan2pdf/code`) — the original 2006-era app. Now a transitional package upstream (Debian/Ubuntu ship `gscan2pdf` as a dummy pointing at `scantpaper`). **Secondary** reference: historical rationale, or where v3 is silent.

Both trees are cloned locally under `reference/` (gitignored) — see `research/README.md` for paths and the citation convention.

## Why a rewrite

- The Perl/Gtk3 stack (v2) and even the newer Python/GTK3 stack (v3) run on an interpreter with a thin native-toolkit binding layer; Gtk3 itself is legacy.
- A memory-safe, single-binary, no-runtime-interpreter implementation is easier to package, sandbox, and maintain long-term.
- libcosmic gives a modern, native-feeling UI on Linux (especially COSMIC/Pop!_OS) with an actively developed toolkit, without giving up cross-desktop portability (it runs anywhere iced runs).

## What "feature parity" means

scantpaper/gscan2pdf are the *behavioral reference*, not a porting template (see `principles.md`). Concretely, scanrpaper aims to eventually support what a working user of either actually relies on:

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
