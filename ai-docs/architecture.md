# Architecture

> **Contents:** High-level system structure — pipeline stages from SANE device to exported document, and how the UI sits on top.
> **When to read:** Orienting to the codebase; deciding which crate/module a change belongs in.

**Status:** sketch, partially validated. As of 2026-08-16, a single `scanrpaper` binary crate (from `cosmic-app-template`) implements the SANE device layer and a minimal scan session inline (`src/sane.rs`), driven directly from the UI (`src/app.rs`) — no crate split yet, no page/document model, no image operations, no OCR, no format writer beyond a raw PNG save. Confirmed end-to-end against a real network scanner (Brother DCP-L3520CDW over eSCL): device discovery, a fixed-settings scan (Color/300dpi), and display + save all work, with the UI staying responsive throughout (see "Blocking SANE calls" below, now resolved).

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

## Blocking SANE calls inside the libcosmic/iced UI (resolved 2026-08-16)

`libsane`'s calls (`init_no_auth`, `connect`, option get/set, `scan_blocking`'s frame reads) are all blocking C-library calls under the hood and must never run on the UI/executor thread. Shape implemented in `src/app.rs`:

- Every SANE operation (`RefreshDevices`, `StartScan`) is a one-shot command: `Message::update` returns `cosmic::task::future(async move { ... })`, and inside that async block the actual blocking work runs via `tokio::task::spawn_blocking(...)`, which the app's `tokio`-backed executor runs on a separate OS thread pool. `spawn_blocking`'s result is mapped to a completion `Message` (`DevicesLoaded`, `ScanFinished`).
- No persistent background thread or raw `mpsc` channel was needed for this milestone — there's no live progress reporting yet, just "operation in flight" (`busy: bool` disables buttons) to "done". A progress bar during a scan (SANE's `sane_get_parameters`/frame-count-based progress) would need a `Subscription`-based channel instead; deferred until it's actually wanted (Phase 2/3).
- Verified against real hardware: triggered a full scan (Brother DCP-L3520CDW over eSCL, ~6s) and captured a `cosmic-screenshot` mid-scan (confirmed by timing it against the output PNG being present but still 0 bytes — i.e. `image::save()` had started but not finished). The captured frame shows the window's status text updated to "Scanning…" with the rest of the desktop rendered normally around it — direct evidence the event loop kept processing and redrawing (a blocked loop would show the pre-scan "Ready" frame, not "Scanning…") rather than just "the process didn't deadlock."

## Open structural questions

- How much of the image-operation pipeline should be async/off the UI thread vs. synchronous — depends on typical page size and how libcosmic/iced wants to handle long-running work (task/subscription patterns). Not yet resolved.
- Whether OCR and export can start incrementally per-page during a multi-page ADF scan, or must wait for the full session — affects perceived responsiveness on long batches. Not yet resolved.
- Whether/when to add live scan progress (would need a `Subscription`-driven channel, see above) — not needed until a scan takes long enough for "Scanning…" to feel unresponsive on its own.
- `libsane-rs` guards a process-global singleton (`HAS_INSTANCE`): each of our operations constructs and drops its own `Sane` instance. This only works today because `busy` serializes RefreshDevices/StartScan so no two operations run concurrently. ADF multi-page scanning, or querying options while a scan is in flight, will hit this immediately — needs a real owner (the dedicated-thread shape from the "Blocking SANE calls" section, generalized beyond one-shot commands) before Phase 2's multi-page work.
- `sane.rs`'s `set_string_option`/`set_numeric_option` discard the `ControlInfo`/`OwnedValue` that `libsane-rs`'s `DeviceOption::set()` returns. `ControlInfo::INEXACT` means the backend silently substituted a different value than requested (e.g. an unsupported resolution rounded to the nearest supported one) — currently unnoticed. Harmless today (300dpi is a known-valid enumerated value for this device), not harmless once resolution/mode become user-selectable (Phase 2) — surface `INEXACT` back to the UI then.
