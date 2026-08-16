# Architecture

> **Contents:** High-level system structure — pipeline stages from SANE device to exported document, and how the UI sits on top.
> **When to read:** Orienting to the codebase; deciding which crate/module a change belongs in.

**Status:** sketch, partially validated. As of 2026-08-16 (Phase 5), a single `scanrpaper` binary crate (from `cosmic-app-template`) implements the SANE device layer (`src/sane.rs`), a file-based multi-page document/session model with non-destructive image operations (`src/document.rs`), `unpaper`-based cleanup (`src/unpaper.rs`), OCR/searchable-PDF export via `ocrmypdf` (`src/ocr.rs`), image PDF export (`src/export.rs`), and DjVu export via `djvulibre` (`src/djvu.rs`), driven directly from the UI (`src/app.rs`) — no crate split yet. Confirmed end-to-end against a real network scanner (Brother DCP-L3520CDW over eSCL): device discovery, device-sourced mode/resolution settings, a multi-page scan session, crash recovery (`kill -9` mid-session, `Document::load` recovers all pages), crop/brightness/contrast/threshold (with lossless reset back to the untouched scan), `unpaper` cleanup, and PDF/DjVu export (image-only and searchable) all work, with the UI staying responsive throughout (see "Blocking SANE calls" below, now resolved). OCR/searchable-export is additionally covered by permanent, hardware-independent CI tests (`ocr.rs`'s and `djvu.rs`'s `*_pipeline_probe` modules, `app.rs`'s `export_ocr`/`export_djvu` atomic-rename tests, see "Continuous integration" in `CLAUDE.md`).

## Pipeline stages

```
 SANE device  →  Scan session  →  Page/Document model  →  Image operations  →  OCR  →  Format writer  →  file on disk
                                         ▲                        │
                                         └────────── UI (libcosmic) ──────────────────┘
```

- **SANE device layer.** Enumerates SANE devices, opens a session, reads/writes scan options (resolution, mode, source, ADF/duplex), pulls scanned image data. Thin wrapper over the SANE C API.
- **Scan session.** Drives one scan (preview or full-resolution) to completion, handles ADF multi-page feed loops, surfaces progress/errors to the UI.
- **Page/Document model.** In-memory representation of the document being built: an ordered list of pages, each with image data, OCR text (once run), and per-page transform state (rotation, crop). This is what the page-thumbnail manager UI reflects and mutates.
- **Image operations.** Rotate, crop, threshold/brightness/contrast/negate/unsharpen: non-destructive parameters on `document.rs`'s `Page` (`Rotation`/`CropRect`/`Adjustments`), always re-applied fresh to the untouched scanned PNG in a fixed pipeline order at load/export time — never baked into the file on disk. Deskew and noise/black-area filtering are the one exception: `unpaper.rs` shells out to the external `unpaper` binary (no reimplementation, matching scantpaper), and its output is destructive by nature (an external transform, not a small numeric parameter) — applying it writes a new page file and repoints `Page::file_name` at it, but the original scanned file is deliberately never deleted, so it stays recoverable on disk even though it's no longer referenced.
- **OCR.** `ocr.rs` shells out to `ocrmypdf` (see `tech-stack.md`), which runs tesseract internally — no direct tesseract/hOCR handling in our own code. Not a step in the document model's own pipeline (unlike rotation/crop/adjustments): it's a post-process over the already-written image-only PDF, not something that produces per-page in-memory state.
- **Format writer.** `export.rs` writes the image-only PDF; `ocr.rs` optionally post-processes it into a searchable one (`app.rs`'s `export_with_optional_ocr`, temp-file-then-atomic-rename so a failed OCR pass never corrupts or partially-writes the destination). `djvu.rs` writes DjVu the same way (`c44`/`djvm`), with its own OCR step (`app.rs`'s `export_djvu_with_optional_ocr`) reusing the PDF-OCR pipeline internally to recover word boxes via `pdftotext -bbox`, then embedding them via `djvused` — an in-place mutation of the temp DjVu file, unlike the PDF path's separate-output-file OCR step, so the atomic-rename shape differs slightly (single temp file, not two) even though the crash-safety guarantee is identical.
- **UI (libcosmic).** Elm-architecture (Message/update/view) app shell around the above: device/scan-settings panel, page-thumbnail strip, image-operation controls, export dialog. Holds no business logic itself — delegates to the stages above.

## Crate layout

Not yet created — `CLAUDE.md` says don't pre-create empty crates. Expected eventual split, once each boundary is real (see `roadmap.md` for sequencing):

- `scanrpaper-sane` — SANE device/session wrapper.
- `scanrpaper-document` — page/document model, image operations.
- `scanrpaper-ocr` — OCR engine integration.
- `scanrpaper-export` — PDF/DjVu/image format writers.
- `scanrpaper` (or `scanrpaper-ui`) — libcosmic application binary, wiring the above together.

## Blocking SANE calls inside the libcosmic/iced UI (resolved 2026-08-16)

`libsane`'s calls (`init_no_auth`, `connect`, option get/set, `scan_blocking`'s frame reads) are all blocking C-library calls under the hood and must never run on the UI/executor thread. Shape implemented in `src/app.rs`:

- Every SANE operation (`RefreshDevices`, `StartScan`) is a one-shot command: `Message::update` returns `cosmic::task::future(async move { ... })`, and inside that async block the actual blocking work runs via `tokio::task::spawn_blocking(...)`, which the app's `tokio`-backed executor runs on a separate OS thread pool. `spawn_blocking`'s result is mapped to a completion `Message` (`DevicesLoaded`, `ScanFinished`).
- No persistent background thread or raw `mpsc` channel was needed for this milestone — there's no live progress reporting yet, just "operation in flight" (`busy: bool` disables buttons) to "done". A progress bar during a scan (SANE's `sane_get_parameters`/frame-count-based progress) would need a `Subscription`-based channel instead; deferred until it's actually wanted (Phase 2/3).
- Verified against real hardware: triggered a full scan (Brother DCP-L3520CDW over eSCL, ~6s) and captured a `cosmic-screenshot` mid-scan (confirmed by timing it against the output PNG being present but still 0 bytes — i.e. `image::save()` had started but not finished). The captured frame shows the window's status text updated to "Scanning…" with the rest of the desktop rendered normally around it — direct evidence the event loop kept processing and redrawing (a blocked loop would show the pre-scan "Ready" frame, not "Scanning…") rather than just "the process didn't deadlock."

## Open structural questions

- **Partially resolved (2026-08-16, Phase 3):** crop/brightness/contrast/negate/unsharpen/threshold run synchronously on the UI thread (matching the Phase 2 rotation precedent) — a single-page pixel op at typical flatbed resolutions (2500×3500-ish) is fast enough not to need `spawn_blocking`. `unpaper.rs`'s cleanup, being an external subprocess call, does go through `spawn_blocking` — it's unambiguously slow enough to need it. Still open: whether a future higher-resolution/ADF-batch workload changes this calculus for the synchronous ops.
- **Resolved (2026-08-16, Phase 4):** OCR isn't tied to scanning at all — `ocrmypdf` runs once, at export time, over the already-assembled image-only PDF (not per-page during the scan), so "incremental per-page OCR during a multi-page ADF scan" doesn't apply to this design. Whether *export itself* should start incrementally during a long ADF scan (rather than only once scanning finishes) is still open, but unrelated to OCR specifically now.
- Whether/when to add live scan progress (would need a `Subscription`-driven channel, see above) — not needed until a scan takes long enough for "Scanning…" to feel unresponsive on its own.
- **libcosmic/iced overlay pattern (Phase 3):** the crop rectangle overlay uses `iced::widget::Stack` (imported directly via `cosmic::iced::widget::Stack` — libcosmic's own `widget` module doesn't re-export the `stack` free function, only the type) layering the preview image with a `container` sized/padded to the scaled crop rect. No drag/pointer handling — the rectangle is recomputed from the numeric crop fields on every `view()`. This is the first place the app reaches past `cosmic::widget` into raw `iced::widget`; worth remembering as the pattern for any future overlay/canvas need.
- **Resolved (2026-08-16, Phase 2, see ADR 0004):** `libsane-rs` ties `sane_exit()` to `Sane`'s `Drop`. Constructing-and-dropping a fresh `Sane` per operation (the Phase 1 shape) does a full `sane_init`/`sane_exit` cycle every call, which unloads/reloads the escl backend's `libpoppler-glib` dependency each time — the second such cycle corrupts GObject's type registry and crashes on the next real scan. Fixed by `sane::SaneContext`, which owns one `Sane<NoAuth>` behind a `Mutex` for the app's whole lifetime; `AppModel` holds it as `Arc<SaneContext>` and clones the `Arc` into each `spawn_blocking` closure. Confirmed against real hardware: 3 sequential scans in one process, previously crashing on the 2nd.
- `sane.rs`'s `set_string_option`/`set_numeric_option` now surface `ControlInfo::INEXACT` (the backend silently substituting a different value than requested) as a warning string threaded through `ScanOutcome::warnings` and shown in the status line — resolved as part of Phase 2's device-sourced mode/resolution UI.
