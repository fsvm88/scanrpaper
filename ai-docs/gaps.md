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

## 3. No ADF/duplex, no "resume last session" UI

**Status:** open
scantpaper/gscan2pdf behavior: scan source selectable (flatbed vs. ADF, simplex vs. duplex); reopening the app resumes the last in-progress session.
scanrpaper status: only flatbed tested (no ADF hardware on hand); `Document::load` exists and is exercised by the crash-recovery verification in `engineering-log.md` #3, but no UI wires it up as a "resume" button — every launch starts a fresh session.

## 4. No undo/redo history

**Status:** out-of-scope (explicit decision, Phase 3)
scantpaper/gscan2pdf behavior: every edit (crop, threshold, rotate, unpaper, ...) is versioned in a linear undo/redo history (SQLite-backed `action_id`), so any prior state can be revisited.
scanrpaper status: crop/rotation/brightness/contrast/negate/unsharpen/threshold are non-destructive parameters always re-applied fresh to the untouched scanned PNG (`document.rs`) — "undo" is changing a parameter back, not stepping through history. `unpaper` cleanup is the one destructive exception (it repoints the page at a new file, per `document.rs`'s `apply_unpaper`) but never destroys the original scanned file. Chosen over an undo/redo log per explicit user direction, mirroring the SQLite-vs-files call from Phase 2 (see `roadmap.md`'s Phase 3 entry) — revisit only if a real workflow need for arbitrary history surfaces.

## 5. unpaper: only 3 of ~16 options exposed, no drag-to-crop

**Status:** open
scantpaper/gscan2pdf behavior: unpaper dialog exposes ~16 options across 3 tabs (deskew direction, border scan/align/margin, black/gray/noise/blur filters, thresholds); crop is an interactive draggable rectangle on the page canvas.
scanrpaper status: `unpaper.rs`'s `UnpaperOptions` covers deskew/blackfilter/noisefilter only (v1 subset, sane defaults for the rest) — border scan/align/margin, grayfilter, blurfilter, and threshold tuning are not yet exposed. Crop is numeric-fields-only with a live visual overlay, not a draggable rectangle — both were explicit scope calls for the first Phase 3 pass to avoid unproven libcosmic/iced canvas-drag territory; expand once there's a concrete need.
