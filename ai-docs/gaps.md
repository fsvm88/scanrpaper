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

Closed items move verbatim to `engineering-log.md` so this file stays open-only.

## 1. No OCR/export progress reporting

**Status:** open
scantpaper/gscan2pdf behavior: progress indication during a scan/OCR pass.
scanrpaper status: live scan progress is done (`sane::SaneContext::scan`'s `on_progress` callback, see `engineering-log.md` #7) — the status line now reads "Scanning… NN%", computed from bytes read against the frame's declared size. Export (`ocrmypdf`/`djvused`, both single subprocess calls with no incremental byte-progress hook) still shows a static "Exporting…"/"Cleaning up…" with no fraction. Not a correctness issue at a few seconds per page, but multi-page OCR exports will make it one.

## 2. DjVu: no bitonal (`cjb2`) compression, no real line-grouping in the text layer

**Status:** open
scantpaper/gscan2pdf behavior: picks `cjb2` (bitonal JB2 encoder, better compression ratio) for already-thresholded/black-and-white pages and `c44` (IW44) otherwise; the hidden-text layer preserves real line/paragraph structure (from hOCR's own hierarchy).
scanrpaper status: `djvu.rs` always uses `c44`, even for `Adjustments::threshold`-produced pages — `cjb2` needs true 1-bit PBM input and `image` has no native 1-bit `DynamicImage` variant to produce one from a `Luma8` page (see `tech-stack.md`). Pages still compress and render correctly via `c44`, just not at JB2's specialized bitonal ratio. Separately, the text layer wraps all of a page's words in one `line` zone rather than real visual line breaks, since `pdftotext -bbox` (the word-box source, see `engineering-log.md` #6) gives a flat word list, not line/paragraph structure — DjVu text search/selection still works correctly off the word-level tree regardless.

## 3. No ADF/duplex

**Status:** open — the "resume last session" half of this entry closed in Phase 6, see `engineering-log.md` #18
scantpaper/gscan2pdf behavior: scan source selectable (flatbed vs. ADF, simplex vs. duplex).
scanrpaper status: only flatbed tested (no ADF hardware on hand). Resuming a prior session no longer needs its own gap entry — see `engineering-log.md` #18, which generalized `Document::load` into a full "resume any abandoned session" UI, not just the literal last one.

## 4. No undo/redo history

**Status:** out-of-scope (explicit decision, Phase 3)
scantpaper/gscan2pdf behavior: every edit (crop, threshold, rotate, unpaper, ...) is versioned in a linear undo/redo history (SQLite-backed `action_id`), so any prior state can be revisited.
scanrpaper status: crop/rotation/brightness/contrast/negate/unsharpen/threshold are non-destructive parameters always re-applied fresh to the untouched scanned PNG (`document.rs`) — "undo" is changing a parameter back, not stepping through history. `unpaper` cleanup is the one destructive exception (it repoints the page at a new file, per `document.rs`'s `apply_unpaper`) but never destroys the original scanned file. Chosen over an undo/redo log per explicit user direction, mirroring the SQLite-vs-files call from Phase 2 (see `roadmap.md`'s Phase 3 entry) — revisit only if a real workflow need for arbitrary history surfaces.

## 5. unpaper: layout/double-page/mask options not exposed, no drag-to-crop

**Status:** open (narrowed — see `engineering-log.md` #10, #25)
scantpaper/gscan2pdf behavior: unpaper dialog exposes ~16 options across 3 tabs (layout single/double + writing direction, deskew direction, border scan/align/margin, mask scan/center, black/gray/noise/blur filters, thresholds); crop is an interactive draggable rectangle on the page canvas.
scanrpaper status: `unpaper.rs`'s `UnpaperOptions` now covers deskew (with scan-direction edges), black/gray/noise/blur filters, mask scan/center, border scan/align/margin, and white/black thresholds — the "Filters"+"Deskew"+"Border" tabs' worth of scantpaper's dialog, in full. Still missing: `--layout`/`--output-pages`/`--direction` (double-sided-sheet splitting and RTL writing direction — a document-layout concern, not a per-cleanup setting, so likely belongs with a future double-page-scan feature rather than here). Crop is numeric-fields-only with a live visual overlay, not a draggable rectangle — an explicit scope call for the first Phase 3 pass to avoid unproven libcosmic/iced canvas-drag territory; expand once there's a concrete need.

## 8. No paper-size editor; fixed `l=0,t=0` offsets

**Status:** open — narrowed from the roadmap's "paper-size selector" item, closed in Phase 6, see `engineering-log.md` #22, #26
scantpaper/gscan2pdf behavior: `dialog/paperlist.py`'s `PaperList` lets the user add/edit/remove custom paper sizes (name, width, height, left/top offset), persisted to `Paper` config; `scanner/options.py`'s `parse_geometry` also reads `page-height`/`page-width` options where a backend exposes them, preferring their max over the `tl-x`/`br-x`-range-derived one; `dialog/scan.py`'s `_set_paper` sets `page-height`/`page-width` (when present and active) alongside `tl-x`/`tl-y`/`br-x`/`br-y` whenever applying a paper size.
scanrpaper status: the paper-size dropdown added in Phase 6 (`app.rs`'s `PAPER_FORMATS`/`SelectPaperSize`) hardcodes the same four default sizes scantpaper ships (A3/A4/US Letter/US Legal, `config.py`'s `Paper` defaults) with no add/edit/remove UI — a user who needs a custom size has no path to one. All four formats are fixed at `l=0,t=0` (top-left-anchored), matching the defaults but with no way to override. `sane::geometry_bounds_mm`/`scan()` now also read and set `page-width`/`page-height` (see `engineering-log.md` #26) matching scantpaper's own behavior exactly — but note that even in scantpaper, `tl-x`/`tl-y`/`br-x`/`br-y` remain a hard precondition for the paper-size selector to appear at all (`supports_paper`'s own check requires them); a backend exposing *only* `page-height`/`page-width` with no `tl-x`/etc wouldn't get a selector in either implementation, so this was never really a scanrpaper-specific gap. Unverified against real hardware — no device scanrpaper has been tested against (the `sane-test` fixture backend included) exposes `page-height`/`page-width` at all, so the new code paths are exercised only by inspection/type-checking, not a real or fixture scan.

## 7. Running the app and `cargo test`/`./scripts/ci.sh` concurrently can deadlock

**Status:** known limitation, not planned to fix
Discovered during Phase 6 interactive verification (2026-08-17): with a real `scanrpaper` instance running (holding its own live `SaneContext`/`sane_init` session against real hardware), a concurrent `cargo test` run blocked indefinitely — confirmed via `strace` as a genuine futex wait, not a slow op — specifically on `sane::sane_test_backend::lists_describes_and_scans_test_backend_device`, even though that test's fixture `SANE_CONFIG_DIR` only lists the synthetic `test` backend, isolated from real hardware by design. Killing the running app instance let the test pass instantly (<0.01s) on retry. Root cause is presumed to be in `libsane`'s own `dll` meta-backend or a system-wide SANE lock, not scanrpaper's own code — a second `sane_init()` call from any process appears to serialize against an already-open session from another process, regardless of which backends each process configures. Not filing as a scanrpaper bug to fix (out of our control, and ADR 0004 already establishes "one `SaneContext` per process, not recreated per operation" as the right internal pattern) — just a note for future sessions: don't run `cargo test`/`./scripts/ci.sh` while a real `scanrpaper` instance is open against real hardware, or the `sane_test_backend` test will hang.
