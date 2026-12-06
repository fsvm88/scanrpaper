# Gaps

> **Contents:** Open, undecided list of features gscan2pdf has that scanrpaper doesn't yet — or explicit scope calls that it never will. Keeps parity claims honest.
> **When to read:** Before claiming a feature area is "done"; when triaging what to build next.

Format for an entry:

```
## N. Short title

**Status:** open | out-of-scope (reason)
gscan2pdf/scantpaper behavior: ...
scanrpaper status: ...
```

Closed items move verbatim to `engineering-log.md` so this file stays open-only. Already moved there (entry numbers stay stable for cross-references): #1 → log #46, #2 → log #30, #6 → log #20, #8 → log #38; the landed slices of #9 → log #39/#41/#42 and of #10 → log #43/#44/#45.

## 3. No ADF/duplex

**Status:** open — the "resume last session" half of this entry closed in Phase 6, see `engineering-log.md` #18
scantpaper/gscan2pdf behavior: scan source selectable (flatbed vs. ADF, simplex vs. duplex).
scanrpaper status: only flatbed tested (no ADF hardware on hand). Resuming a prior session no longer needs its own gap entry — see `engineering-log.md` #18, which generalized `Document::load` into a full "resume any abandoned session" UI, not just the literal last one.

## 4. No undo/redo history

**Status:** reconsidering — potentially back in scope (2026-08-20), not yet scoped or started
scantpaper/gscan2pdf behavior: every edit (crop, threshold, rotate, unpaper, ...) is versioned in a linear undo/redo history (SQLite-backed `action_id`), so any prior state can be revisited.
scanrpaper status: crop/rotation/brightness/contrast/negate/unsharpen/threshold are non-destructive parameters always re-applied fresh to the untouched scanned PNG (`document.rs`) — "undo" is changing a parameter back, not stepping through history. `unpaper` cleanup is the one destructive exception (it repoints the page at a new file, per `document.rs`'s `apply_unpaper`) but never destroys the original scanned file. Originally chosen over an undo/redo log per explicit user direction (Phase 3), mirroring the SQLite-vs-files call from Phase 2 (see `roadmap.md`'s Phase 3 entry). User has now said this could be brought in scope (2026-08-20) — reopened, but not yet re-scoped: needs a real look at what it'd touch (page-list model, image-op parameters, unpaper's destructive repoint, the text-layer editor's per-word edits) before implementation starts. Revisit with a proper scoping pass, not a quick add-on.

## 5. unpaper: layout/double-page/mask options not exposed, no drag-to-crop

**Status:** open (narrowed — see `engineering-log.md` #10, #25; `--layout double` researched and deliberately deferred, 2026-08-20)
scantpaper/gscan2pdf behavior: unpaper dialog exposes ~16 options across 3 tabs (layout single/double + writing direction, deskew direction, border scan/align/margin, mask scan/center, black/gray/noise/blur filters, thresholds); crop is an interactive draggable rectangle on the page canvas.
scanrpaper status: `unpaper.rs`'s `UnpaperOptions` now covers deskew (with scan-direction edges), black/gray/noise/blur filters, mask scan/center, border scan/align/margin, and white/black thresholds — the "Filters"+"Deskew"+"Border" tabs' worth of scantpaper's dialog, in full. Still missing: `--layout`/`--output-pages`/`--direction`. Checked `man unpaper` before deciding whether to add it (2026-08-20): `--layout double` is a genuine 1-input→2-output transform (splits a two-facing-page sheet into two separate output images, with its own per-half auto-mask-detection via `--mask-scan-points`) — a different shape from every other `UnpaperOptions` field, since `unpaper::clean()` is strictly 1-image-in-1-image-out today; wiring it in would need `document.rs`-level page-list mutation (replace + insert) similar to `split_page`'s own scope, not just another cleanup flag. It also substantially overlaps with the already-shipped split-page feature (`engineering-log.md` #38) — a user who wants "my double-page scan split into two pages" already has a tool for exactly that, just without unpaper's own auto-mask-detection built into the split. Given the overlap and the real (not small) implementation scope, deliberately not implemented as a quick add-on; would need its own scoping pass as a real feature (something like "split via unpaper" combining the two) if a concrete need surfaces, not bundled into a general-sweep session. `--direction` (RTL writing-direction, feeds `--layout`'s auto-mask-points) has no purpose independent of `--layout` being implemented first. Crop is numeric-fields-only with a live visual overlay, not a draggable rectangle — an explicit scope call for the first Phase 3 pass to avoid unproven libcosmic/iced canvas-drag territory; expand once there's a concrete need.

## 7. Running the app and `cargo test`/`./scripts/ci.sh` concurrently can deadlock

**Status:** known limitation, not planned to fix
Discovered during Phase 6 interactive verification (2026-08-17): with a real `scanrpaper` instance running (holding its own live `SaneContext`/`sane_init` session against real hardware), a concurrent `cargo test` run blocked indefinitely — confirmed via `strace` as a genuine futex wait, not a slow op — specifically on `sane::sane_test_backend::lists_describes_and_scans_test_backend_device`, even though that test's fixture `SANE_CONFIG_DIR` only lists the synthetic `test` backend, isolated from real hardware by design. Killing the running app instance let the test pass instantly (<0.01s) on retry. Root cause is presumed to be in `libsane`'s own `dll` meta-backend or a system-wide SANE lock, not scanrpaper's own code — a second `sane_init()` call from any process appears to serialize against an already-open session from another process, regardless of which backends each process configures. Not filing as a scanrpaper bug to fix (out of our control, and ADR 0004 already establishes "one `SaneContext` per process, not recreated per operation" as the right internal pattern) — just a note for future sessions: don't run `cargo test`/`./scripts/ci.sh` while a real `scanrpaper` instance is open against real hardware, or the `sane_test_backend` test will hang.

## 9. Multi-page-selection helpers and cut/copy/paste

**Status:** open, narrowed — only the two OCR-state selectors remain; cut/copy/paste is an explicit out-of-scope call
gscan2pdf/scantpaper behavior: `edit_menu_mixins.py` provides selection helpers beyond individual clicks — select all, select odd/select even (`select_odd_even`, by 1-based page number parity), invert selection, select pages modified since their last OCR pass (`select_modified_since_ocr`, comparing each page's dirty/OCR timestamps), select pages with no OCR output at all (`select_no_ocr`), plus cut/copy/paste via an in-app clipboard (not the OS clipboard), pasted after the last-selected page or at the end.
scanrpaper status: multi-select core (per-thumbnail checkbox, separate from the single active page), select all/none/invert/odd/even, bulk delete, and the blank/dark selectors (`Document::page_statistics`, normalized 0..1, thresholds in `Config`; no caching, unlike scantpaper's analyse-time check) all landed — see log #39/#41. Cut/copy/paste also landed once (log #42) but was removed again the same day by commit 471634d, per explicit user direction: move-up/move-down page reordering covers the same ground — a deliberate out-of-scope call, do not cite #42 as evidence it exists. Still genuinely open: `select_no_ocr`/`select_modified_since_ocr` only — both need per-page OCR state scanrpaper doesn't track (a stored text layer's presence/timestamp would cover it; see #10), so they stay parked until that model changes.

## 10. OCR text-layer editor

**Status:** open, narrowed — only the interactive canvas overlay remains
gscan2pdf/scantpaper behavior: `canvas.py`'s `Canvas` (a `Gtk.DrawingArea` subclass) renders a page's OCR word boxes as an interactive overlay in a dedicated "Text layer" panel (`app_window.py`, `t_canvas`), color-coded by per-word confidence (`get_color_for_confidence`, a configurable min/max-confidence gradient) so low-confidence words are visually obvious at a glance. Boxes can be sorted by confidence or by reading-order position, and (per `Bbox`'s confidence-tracking setter) edited in place — correcting a misrecognized word's text updates what gets embedded in the exported searchable PDF/DjVu, rather than only being able to accept or discard OCR wholesale.
scanrpaper status: everything except the canvas overlay landed — the persisted/correctable layer itself (log #43: `document::Page::text_layer`, populated by `ocr::word_boxes`' direct `tesseract ... tsv` run — the only invocation reporting per-word confidence — edited via the "Text layer…" panel's confidence-colored per-word rows), DjVu export wiring (log #44), and PDF export wiring (log #45: invisible `printpdf` text + `--skip-text` passthrough, with the width-cap font-size fix). Known related limitation: `split_page` drops a page's stored text layer rather than re-cropping word boxes per half (`document.rs`'s own comment) — the user re-runs OCR on either half. Still genuinely open: the interactive canvas overlay only (drag/resize word boxes, confidence/reading-order sort, scantpaper's continuous gradient vs. our three-band coloring) — deferred until there's a verified way to click-test one (`engineering-log.md` #40).
