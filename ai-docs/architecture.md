# Architecture

> **Contents:** High-level system structure — pipeline stages from SANE device to exported document, and how the UI sits on top.
> **When to read:** Orienting to the codebase; deciding which crate/module a change belongs in.

**Status:** sketch. No code exists yet (as of 2026-08-16); this is the intended shape, to be corrected against reality as crates are built.

## Pipeline stages

```
 SANE device  →  Scan session  →  Page/Document model  →  Image operations  →  OCR  →  Format writer  →  file on disk
                                         ▲                        │
                                         └────────── UI (libcosmic) ──────────────────┘
```

- **SANE device layer.** Enumerates SANE devices, opens a session, reads/writes scan options (resolution, mode, source, ADF/duplex), pulls scanned image data. Thin wrapper over the SANE C API.
- **Scan session.** Drives one scan (preview or full-resolution) to completion, handles ADF multi-page feed loops, surfaces progress/errors to the UI.
- **Page/Document model.** In-memory representation of the document being built: an ordered list of pages, each with image data, OCR text (once run), and per-page transform state (rotation, crop). This is what the page-thumbnail manager UI reflects and mutates.
- **Image operations.** Rotate, crop, deskew, threshold/brightness/contrast, unpaper-style cleanup. Operate on a page's image data, producing a new image (non-destructive relative to the original scan where feasible).
- **OCR.** Runs the configured engine (tesseract by default, see `tech-stack.md`) over a page's image, producing positioned text for the searchable layer.
- **Format writer.** Serializes the document model (images + OCR text layer) to PDF, DjVu, or plain image files.
- **UI (libcosmic).** Elm-architecture (Message/update/view) app shell around the above: device/scan-settings panel, page-thumbnail strip, image-operation controls, export dialog. Holds no business logic itself — delegates to the stages above.

## Crate layout

Not yet created — `CLAUDE.md` says don't pre-create empty crates. Expected eventual split, once each boundary is real (see `roadmap.md` for sequencing):

- `scanrpaper-sane` — SANE device/session wrapper.
- `scanrpaper-document` — page/document model, image operations.
- `scanrpaper-ocr` — OCR engine integration.
- `scanrpaper-export` — PDF/DjVu/image format writers.
- `scanrpaper` (or `scanrpaper-ui`) — libcosmic application binary, wiring the above together.

## Open structural questions

- How much of the image-operation pipeline should be async/off the UI thread vs. synchronous — depends on typical page size and how libcosmic/iced wants to handle long-running work (task/subscription patterns). Not yet resolved.
- Whether OCR and export can start incrementally per-page during a multi-page ADF scan, or must wait for the full session — affects perceived responsiveness on long batches. Not yet resolved.
