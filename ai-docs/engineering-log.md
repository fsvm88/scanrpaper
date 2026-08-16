# Engineering log

> **Contents:** Closed gap items, moved verbatim from `gaps.md` once decided (implemented/accepted or explicitly ruled out-of-scope).
> **When to read:** Checking whether a parity gap was already resolved and how.

## 1. Scan settings are hardcoded

**Status:** closed (Phase 2, 2026-08-16)
scantpaper/gscan2pdf behavior: full settings panel — device, resolution, color mode, source (flatbed/ADF), paper size, all user-selectable before scanning.
scanrpaper status: `sane::describe_options` reads the device's real `mode`/`resolution` option constraints; `app.rs` populates two dropdowns from them, replacing the Phase 1 `SCAN_MODE`/`SCAN_RESOLUTION_DPI` constants. Source (flatbed/ADF) and paper size remain unimplemented — not re-opened as a gap yet since this device is flatbed-only; revisit if/when ADF hardware is tested.

## 2. Single page only, no document model

**Status:** closed (Phase 2, 2026-08-16)
scantpaper/gscan2pdf behavior: scan many pages across one or more passes into a single multi-page document; thumbnail strip to reorder/delete/rotate before export.
scanrpaper status: `document.rs`'s `Document` (file-based, PNG-per-page + JSON manifest, see ADR-adjacent design note in `architecture.md`) backs a thumbnail strip with per-page rotate/delete/move-up/move-down in `app.rs`. Verified against real hardware: 3-page scan session, all mutations reflected in `manifest.json` after each change.

## 3. Scan output silently overwrites the previous file

**Status:** closed (Phase 2, 2026-08-16)
scantpaper/gscan2pdf behavior: explicit save/export step, always to a user-chosen or session-tracked path.
scanrpaper status: every scan is appended as a new page (`NNNN.png`) inside a timestamped session directory (`Document::new`); nothing is overwritten. "New Session" starts a fresh document explicitly. Crash-safety verified: `kill -9` mid-session, restart, `Document::load` recovers all prior pages and images intact.

## 4. No PDF export

**Status:** closed (Phase 2, 2026-08-16)
scantpaper/gscan2pdf behavior: core value proposition — searchable PDF/DjVu output.
scanrpaper status: `export.rs`'s `write_pdf` (via `printpdf`, ADR 0003) places each page image on a PDF page sized to its true pixel dimensions/DPI, applying stored rotation. Verified against real hardware: scanned page exported and inspected with `pdfinfo`/`pdftoppm` — correct page count, size, and legible content. No OCR text layer yet (Phase 4) and no DjVu writer — see `gaps.md` #5, narrowed.
