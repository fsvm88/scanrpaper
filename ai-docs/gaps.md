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

## 1. Export progress reporting: `qpdf` encrypt step has no percent

**Status:** open (narrowed — see `engineering-log.md` #29)
scantpaper/gscan2pdf behavior: progress indication during a scan/OCR pass. scantpaper drives `ocrmypdf` as an imported Python library and hooks its `ProgressBar` plugin API (`savethread.py`'s `SaveThreadProgressBar`) for real per-page OCR progress.
scanrpaper status: live scan progress was already done (`engineering-log.md` #7). Export progress landed in `engineering-log.md` #29: PDF/DjVu page-writing (`export::write_pdf`, `djvu::write_djvu`) and OCR (`ocr::add_text_layer`, scraping `ocrmypdf --verbose 1`'s stderr log for per-page markers — the best available signal when driving it as a subprocess rather than importing it as scantpaper does) now report real percentages via `Message::ExportProgress`. The one step still without incremental progress is `qpdf` PDF encryption (`export::encrypt_pdf`) — a single subprocess call with no progress hook of any kind, typically sub-second, left showing whatever the prior phase's status text was rather than its own indeterminate label. Plain image (`write_images`)/TIFF (`write_tiff`) export deliberately weren't instrumented (fast, fixed-size loops — a bar that jumps 0→100 was judged not worth the complexity, see that entry).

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

## 7. Running the app and `cargo test`/`./scripts/ci.sh` concurrently can deadlock

**Status:** known limitation, not planned to fix
Discovered during Phase 6 interactive verification (2026-08-17): with a real `scanrpaper` instance running (holding its own live `SaneContext`/`sane_init` session against real hardware), a concurrent `cargo test` run blocked indefinitely — confirmed via `strace` as a genuine futex wait, not a slow op — specifically on `sane::sane_test_backend::lists_describes_and_scans_test_backend_device`, even though that test's fixture `SANE_CONFIG_DIR` only lists the synthetic `test` backend, isolated from real hardware by design. Killing the running app instance let the test pass instantly (<0.01s) on retry. Root cause is presumed to be in `libsane`'s own `dll` meta-backend or a system-wide SANE lock, not scanrpaper's own code — a second `sane_init()` call from any process appears to serialize against an already-open session from another process, regardless of which backends each process configures. Not filing as a scanrpaper bug to fix (out of our control, and ADR 0004 already establishes "one `SaneContext` per process, not recreated per operation" as the right internal pattern) — just a note for future sessions: don't run `cargo test`/`./scripts/ci.sh` while a real `scanrpaper` instance is open against real hardware, or the `sane_test_backend` test will hang.

## 8. Split-page dialog

**Status:** closed (Phase 6, 2026-08-20) — see `engineering-log.md` #38
scantpaper/gscan2pdf behavior: `tools_menu_mixins.py`'s `split_dialog` turns one page into two. A modal dialog offers a page range (defaulting to the current selection), a vertical/horizontal direction toggle, and a position spin button (defaulting to the midpoint) whose live drag on the page canvas updates a preview divider line. On Apply, `docthread.py`'s `do_split_page` crops the source image into two halves at that position, replaces the original page in place with the first half, and inserts the second half as a new page immediately after it — any existing OCR text-layer bbox tree is cropped and split the same way rather than discarded, so a page that already has a searchable text layer keeps one on both halves. Typical use: a scanner that captures two facing book pages as one image, split back into two.
scanrpaper status: single-page split (`document.rs`'s `split_page`, a right-sidebar "Split…" panel matching the crop/adjust precedent) implemented — numeric position field + live divider-line preview, no draggable divider, no page-range/multi-page batch split (scanrpaper has no multi-select yet, `gaps.md` #9), no OCR text-layer carryover (scanrpaper stores no per-page text layer at all, so there's nothing to carry).

## 9. Multi-page-selection helpers and cut/copy/paste

**Status:** closed except for two items with no scanrpaper equivalent yet (Phase 6, 2026-08-20) — see `engineering-log.md` #39/#41/#42
scantpaper/gscan2pdf behavior: `edit_menu_mixins.py` provides selection helpers beyond individual clicks — select all, select odd/select even (`select_odd_even`, by 1-based page number parity), invert selection, select pages modified since their last OCR pass (`select_modified_since_ocr`, comparing each page's dirty/OCR timestamps), select pages with no OCR output at all (`select_no_ocr`), and two image-analysis-driven selectors: select blank pages and select dark pages (`analyse`/`select_blank_pages`/`select_dark_pages`), which compute each page's per-channel mean/std-dev — lazily, cached, only recomputed if the page changed since its last analysis — and compare against user-configurable "Blank threshold"/"Dark threshold" settings. Once pages are selected, `cut_selection`/`copy_selection`/`paste_selection` move or duplicate them via an in-app clipboard (not the OS clipboard), pasted after the last-selected page or at the end.

scanrpaper status update (#41): blank/dark-page selectors landed — `document::Document::page_statistics` computes per-channel RGB mean/std-dev, normalized to `0.0..=1.0` (see that method's doc comment for why this deliberately diverges from scantpaper's raw 0-255 PIL output: its own defaults and Preferences `SpinButton` range only make sense on 0..1). "Blank"/"Dark" buttons added next to the existing select-all/none/invert/odd/even row, plus threshold spin_buttons (`Config::blank_threshold`/`dark_threshold`, defaults 0.005/0.12 matching scantpaper's own). No caching (scantpaper's `analyse_time`-vs-`dirty_time` check skipped — recomputes every press; narrows rather than closes the gap, worth revisiting if this proves slow on large documents).

scanrpaper status update (#42): cut/copy/paste landed — `document::Document::paste_pages` clones `Page` structs (no file copy needed; see its doc comment for why that's always safe here) at a destination index; `AppModel::clipboard` holds the in-app (not OS) clipboard, cleared on `NewSession`/`ResumeSession` since a `Page`'s `file_name` only resolves within its own session directory. Cut/Copy/Paste buttons added to the selection row. Closes this gap except: `select_no_ocr`/`select_modified_since_ocr` (still no scanrpaper equivalent — no per-page OCR state stored at all, unrelated to this session's work and not planned unless the OCR text-layer editor, `gaps.md` #10, ever adds one).
scanrpaper status: core multi-select landed — a per-thumbnail checkbox (`selected_pages: HashSet<usize>`, separate from the single "active page" the preview/tools act on) plus select all/none/invert/odd/even and bulk delete. The original "unproven libcosmic widget" concern turned out not to apply: scanrpaper's thumbnail list was already hand-rolled (not a library multi-select widget), so the selection model composes the same way. No ctrl/shift-click chording (iced's `on_press` can't see click-time modifier state without extra event-subscription plumbing not yet built) — a per-row checkbox instead, a deliberate scope trade-off, not a limitation to fix later. Still open: the two image-analysis selectors (blank/dark pages — per-channel mean/stddev vs. configurable thresholds), the two OCR-state selectors (no equivalent yet — scanrpaper stores no per-page OCR state at all, same gap `gaps.md` #8's split-page entry already noted), and cut/copy/paste (no in-app clipboard exists).

## 10. OCR text-layer/annotation editor

**Status:** open — not started
scantpaper/gscan2pdf behavior: `canvas.py`'s `Canvas` (a `Gtk.DrawingArea` subclass) renders a page's OCR word boxes as an interactive overlay in a dedicated "Text layer" panel (`app_window.py`, `t_canvas`), color-coded by per-word confidence (`get_color_for_confidence`, a configurable min/max-confidence gradient) so low-confidence words are visually obvious at a glance. Boxes can be sorted by confidence or by reading-order position, and (per `Bbox`'s confidence-tracking setter) edited in place — correcting a misrecognized word's text updates what gets embedded in the exported searchable PDF/DjVu, rather than only being able to accept or discard OCR wholesale.
scanrpaper status: no text-layer visualization or editing exists. OCR output goes straight from `ocrmypdf`/`pdftotext` into the export pipeline (`ocr.rs`, `djvu.rs`'s `TextPage`/`TextWord`/`TextLine`/`TextPara`) and is never surfaced to the user or stored per-page — a misrecognized word can't be fixed without external tooling. Needs both a new UI surface (word-box overlay + confidence coloring) and a data-model change (`document.rs`'s `Page` would need to persist a corrigible text layer instead of the export path calling OCR fresh each time), so this is the highest-risk item of the three — new interactive-canvas infrastructure *and* a document-model change together.
