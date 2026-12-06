# Roadmap

> **Contents:** Coarse phasing toward gscan2pdf feature parity.
> **When to read:** Deciding what to build next; checking whether a feature request is in scope for the current phase.

Coarse, not a sprint plan — see `gaps.md` for the fine-grained, living list of parity gaps.

## Phase 0 — project setup ✅ done (2026-08-16)

- Instructions and `ai-docs/` skeleton.
- Cargo workspace scaffold (`cosmic-app-template`-generated `scanrpaper` binary crate).
- Picked and committed the SANE binding (`libsane-rs`, ADR 0001), confirmed against a real network scanner (Brother DCP-L3520CDW over eSCL) — no `sane-test` needed since real hardware was available from the start.

## Phase 1 — minimal scan-to-file loop ✅ done (2026-08-16), merged with Phase 2's shell

Per user direction, built directly as a libcosmic app rather than CLI-first:

- SANE device discovery (`escl` network backend included — `local_only=false` is required, see `sane.rs`), a scan at fixed settings (Color/300dpi), single-page in-memory image, displayed in the window and saved to PNG.
- UI stays responsive during a real scan (`spawn_blocking` + `cosmic::task::future`, see `architecture.md`).
- Found and fixed a real `libsane-rs` bug along the way: iterating option descriptors blindly segfaults on `SANE_TYPE_GROUP` entries (null `name` pointer) — see `sane.rs`'s `find_option`.

## Phase 2 — page manager ✅ done (2026-08-16)

- Device/resolution/mode settings UI, sourced from the device's real SANE option constraints (`sane::describe_options`) rather than hardcoded.
- File-based page/document model (`document.rs`): PNG-per-page + JSON manifest, atomic-rename writes, multi-page support (thumbnail strip, reorder/delete/rotate). Chosen over SQLite per explicit user direction — see `tech-stack.md`.
- Export multi-page document as PDF (`export.rs`, `printpdf`, image-only, no text layer yet).
- Found and fixed a real crash along the way: repeated `Sane::init_no_auth()`/`Drop` cycles (one per operation) corrupt the escl backend's `libpoppler-glib` GObject type registration, crashing on the 2nd scan in a process. Fixed with a single process-lifetime `SaneContext` — see ADR 0004.
- Verified against real hardware: 3-page scan session, per-page rotate/reorder/delete reflected in `manifest.json`, `kill -9` crash-recovery via `Document::load`, and PDF export inspected with `pdfinfo`/`pdftoppm`.

## Phase 3 — image operations ✅ done (2026-08-16)

- Crop, brightness, contrast, negate, unsharpen, and threshold (binarization) as non-destructive per-page parameters (`document.rs`'s `CropRect`/`Adjustments`), extending the existing `Rotation` pattern — always re-applied fresh to the untouched scanned PNG in a fixed pipeline order, no undo/redo history, per explicit user direction.
- Crop UI: numeric x/y/width/height inputs (`widget::spin_button`) plus a live, non-interactive rectangle drawn over the pre-crop preview (`iced::widget::Stack` + a bordered `container`), so the user can visually verify the crop region — no draggable/pointer-based selection.
- `unpaper`-based cleanup (`unpaper.rs`): deskew, blackfilter, noisefilter (v1 subset of unpaper's ~16 options) via subprocess shell-out, matching scantpaper's own approach. Output is written as a new page file, never overwriting the original scan — the pristine scan stays recoverable on disk even after cleanup.
- Found and fixed a real bug along the way (pre-existing since Phase 1, unrelated to Phase 3's own changes): the escl backend reports `ControlInfo::INEXACT` on `mode`/`resolution` even when the value it echoes back is identical to what was requested, producing a misleading "device set X instead" warning on every scan. Fixed by comparing normalized values, not just the flag, in `sane::inexact_warning`.
- Verified against real hardware: crop/threshold/reset round-tripped losslessly (resetting parameters restores a pixel-identical image to the original scan), `unpaper` cleanup ran against a real page (original file confirmed still on disk afterward), and the crop overlay's on-screen position was confirmed via `cosmic-screenshot` against known crop coordinates.

## Phase 4 — OCR + searchable export ✅ done (2026-08-16)

- OCR + searchable-text-layer PDF export via `ocr.rs`, shelling out to `ocrmypdf` (which runs tesseract internally and embeds the text layer in one step) rather than binding libtesseract ourselves — see `tech-stack.md` for the rationale, grounded in how scantpaper itself relies on `ocrmypdf` for the embedding half even though it does its own tesseract binding for OCR.
- Language selection: a dropdown populated from `tesseract --list-langs` (`ocr::list_languages`), matching scantpaper's own enumeration approach.
- Export wired atomically (`app.rs`'s `export_with_optional_ocr`): the image-only PDF and the OCR pass both write to same-directory temp files first, only the final rename touches the user's chosen path — a failed OCR pass never corrupts or partially-writes the destination.
- DjVu export (image and text-layer) explicitly deferred — no foundation exists yet (no DjVu image export at all), and its mechanism (`djvused` hidden-text) is unrelated to the PDF/`ocrmypdf` path built here. Moved to Phase 5.
- Verified: a permanent, hardware-independent CI test (`ocr.rs`'s `ocr_pipeline_probe`) exercises the full write→OCR→embed pipeline against a synthetic text fixture and confirms the text is extractable via `pdftotext`; a second permanent test (`app.rs`'s `export_ocr`) confirms the atomic-rename behavior on both success and OCR-failure paths.

## Phase 5 — DjVu export ✅ done (2026-08-16)

- DjVu image export (`djvu.rs`): `c44` (IW44) compresses each page, `djvm -c` merges into one document, matching scantpaper/gscan2pdf's own shell-out approach — no mature Rust DjVu crate exists. `cjb2` (bitonal JB2) not adopted even for thresholded pages, see `gaps.md`.
- DjVu text layer: rather than a second tesseract binding, reuses the existing OCR-PDF pipeline (`export::write_pdf` + `ocr::add_text_layer`) and recovers word boxes from it via `pdftotext -bbox`, converts to DjVu's sexp hidden-text format, embeds via `djvused`'s `set-txt` — spike-validated before committing to the approach (see the Phase 5 plan/ADR-adjacent design note).
- Export wired atomically (`app.rs`'s `export_djvu_with_optional_ocr`), same crash-safety guarantee as the PDF path (a failed OCR pass never corrupts or partially-writes the destination), though the shape differs slightly: `djvused` mutates the DjVu file in place rather than producing a separate output file, so there's one temp file, not two.
- Found and fixed two real bugs along the way: (1) `image`'s default PNM "Dynamic" header strategy writes PAM (`P7`) for 8-bit grayscale images, which neither `c44` nor `unpaper` accept (classic PGM/`P5` only) — fixed in both `djvu.rs` and `unpaper.rs` (the latter had the same latent bug, just never exercised until a grayscale/thresholded-page test hit it); (2) `djvm` has no invocation that exits 0 (always prints usage and exits 1 without a real command), so `djvu::is_available()` checks that the process could be *spawned* rather than its exit status.
- Verified: permanent, hardware-independent CI tests (`djvu.rs`'s `djvu_pipeline_probe`, `app.rs`'s `export_djvu`) exercise the full write→compress→merge→OCR→embed pipeline and the atomic-rename crash-safety property; a real DjVu was also rendered to PNG (`ddjvu`) and its text extracted (`djvutxt`) for visual/manual confirmation.

## Phase 6 — polish toward parity ✅ done (2026-08-23)

A broad survey of scantpaper's full feature set (menus/dialogs beyond what
earlier phases already covered) turned this from "a few remaining items"
into a real backlog. Landed as a sequence of small, independently
verified/committed slices rather than one big change — each sub-item below
got its own commit once implemented+tested+doc-updated. The phase's sweep
is complete as of the 2026-08-23 review session; what remains is either
blocked (ADF: no hardware; canvas overlay: no click-testing) or tracked in
**Backlog** below and `gaps.md`.

**Delivered so far:**
- ✅ Live scan progress (`sane::SaneContext::scan`'s `on_progress`
  callback, `cosmic::task::stream`-based UI wiring) — see
  `engineering-log.md` #7.
- ✅ Dependency-detection startup banner — see `engineering-log.md` #8.
- ✅ Named scan profiles — see `engineering-log.md` #9.
- ✅ Full unpaper option set (border scan/align/margin, gray/blur filters,
  deskew-scan-direction, black/white thresholds) — see `engineering-log.md`
  #10.
- ✅ Export format matrix: plain image (PNG/JPEG per-page), plain text (OCR
  dump), TIFF — see `engineering-log.md` #11.
- ✅ Three-pane UI layout (left sidebar/center/right sidebar) replacing the
  single non-scrolling column — see `engineering-log.md` #13.
- ✅ Zoom controls (100% / fit / in / out) on the page preview — see
  `engineering-log.md` #13.
- ✅ TIFF compression choice (None/LZW/Deflate) and JPEG export quality —
  see `engineering-log.md` #14. PDF downsample/`qpdf` encryption still
  open, narrowed in `gaps.md` #6.
- ✅ "View file after export" preference (auto-launch the default
  viewer/file-manager via the already-present `open` crate) — see
  `engineering-log.md` #15.
- ✅ Filename templating (strftime-only — no `%D`-prefixed
  author/title/subject/keywords metadata codes, since scanrpaper has no
  document-metadata UI at all yet) for default export filenames — see
  `engineering-log.md` #17.
- ✅ Crash-session recovery: a "Resume a previous session" dropdown +
  button appear at startup whenever prior non-empty session directories
  exist under `sessions_base_dir` — see `engineering-log.md` #18. Narrows
  `gaps.md` #3 (folded into a new entry there).
- ✅ PDF downsample DPI (pure Rust, `image`'s own resize, no new
  dependency) — see `engineering-log.md` #19. `qpdf`-based encryption
  deliberately deferred (user chose downsample-only over adding a new
  external tool dependency this round) — narrowed in `gaps.md` #6.
- ✅ PDF encryption via `qpdf` (new external tool dependency, confirmed
  with the user first per `CLAUDE.md`) — see `engineering-log.md` #20.
  Closes `gaps.md` #6.
- ✅ Unsaved-work guard on "New Session" (a confirmation dialog when the
  current session has pages) — see `engineering-log.md` #21. The quit-guard
  half remains out of reach with this libcosmic version (see that entry).
- ✅ Paper-size selector integrated into the scan dialog (A3/A4/US
  Letter/US Legal + Manual, mm-based `tl-x`/`tl-y`/`br-x`/`br-y`) — see
  `engineering-log.md` #22. Verified against the `sane-test` fixture
  backend (including a real silent-crop bug the tests caught and a fix
  landed for); no real-hardware verification yet. Narrowed scope (no
  paper-size editor, no `page-height`/`page-width` reading) tracked as
  `gaps.md` #8.
- ✅ SANE `page-height`/`page-width` geometry fallback — see
  `engineering-log.md` #26. Narrows `gaps.md` #8; not verified against
  real hardware or the `sane-test` fixture (neither exposes these
  options).
- ✅ DjVu text-layer line/paragraph grouping (`pdftotext -bbox-layout`,
  real `page > para > line > word` zones instead of one flat `line`) —
  see `engineering-log.md` #27. Narrows `gaps.md` #2 to just the `cjb2`
  bitonal-compression half.
- ✅ Paper-size editor: an "Edit paper sizes…" dialog (add/remove/edit
  name + width/height/left/top mm) backed by a new persisted
  `Config::custom_papers`, supplementing (not replacing) the fixed
  built-in A3/A4/US Letter/US Legal set — see `engineering-log.md` #28.
  Closes `gaps.md` #8. Not interactively click-verified (only a static
  pre-scan screenshot); worth a hands-on pass next session.
- ✅ Export progress reporting: real per-page percentages for PDF/DjVu
  page-writing and OCR (scraping `ocrmypdf --verbose 1`'s stderr for a
  per-page signal, verified against real out-of-order concurrency, not
  just a captured static log) — see `engineering-log.md` #29. Narrows
  `gaps.md` #1 to just the `qpdf` encrypt step, which has no progress
  hook of any kind.
- ✅ DjVu `cjb2` bitonal compression: pages with pixel content already
  pure black/white (e.g. `Adjustments::threshold` output) now compress
  via `cjb2` instead of `c44`, detected from actual pixel data rather
  than a threaded-through flag — see `engineering-log.md` #30. Closes
  `gaps.md` #2 entirely.
- ✅ UI rework toward gscan2pdf's own layout: top bar for scanner/profile
  settings + resume/quick-export clusters, dedup'd right sidebar with
  collapsed-by-default Crop…/Adjust… panels — see `engineering-log.md`
  #31. Not a parity-gap item; an ergonomics pass, not yet click-verified.
- ✅ Session deletion, empty-dropdown placeholders, async OCR-language
  load — three user-reported fixes — see `engineering-log.md` #32.
- ✅ Resume-dropdown session count folded into its placeholder text, and
  every dropdown switched to `popup_dropdown()` to fix repeated-click-to-open
  under Wayland — see `engineering-log.md` #33.
- ✅ "New Session" moved to the top bar, "Scan" to the left sidebar — see
  `engineering-log.md` #34.
- ✅ Per-format export settings modals (PDF/TIFF/PNG/JPEG/DjVu/Text), plus
  PDF/DjVu document metadata (Title/Author/Subject/Keywords) — see
  `engineering-log.md` #35. Closes the "no document-metadata UI" gap noted
  in #17.
- ✅ PDF/DjVu metadata round-trip tests (`pdfinfo`/`djvused print-meta`) —
  see `engineering-log.md` #37. Closes #35's test-coverage gap; found a
  real PDF-vs-DjVu keyword-separator inconsistency, noted there.
- ✅ Per-field sticky suggestions (history dropdown) on the metadata text
  inputs — see `engineering-log.md` #36. Not click-verified.
- ✅ Split-page dialog: single-page split (numeric position field, direction
  toggle, live divider-line preview, no drag yet) — see
  `engineering-log.md` #38. Closes `gaps.md` #8. Pre-scan window
  screenshot-verified once a display became available later the same
  session; the Split… panel itself is still not click-verified
  (`ydotoold` not running, needs root).
- ✅ Multi-page-selection core: per-thumbnail checkbox multi-select
  (separate from the single "active page"), select all/none/invert/odd/
  even, bulk delete — see `engineering-log.md` #39. Partially closes
  `gaps.md` #9 (user-scoped: blank/dark-page analysis, OCR-state
  selectors, and cut/copy/paste deliberately deferred). Not
  screenshot/click-verified — a `cosmic-screenshot` attempt hung this
  session even with a live display.
- ✅ Blank/dark-page selectors: `Document::page_statistics`
  (mean/std-dev, normalized to `0.0..=1.0`), "Blank"/"Dark" buttons +
  configurable thresholds (`Config::blank_threshold`/`dark_threshold`) —
  see `engineering-log.md` #41. Further narrows `gaps.md` #9. Not
  screenshot/click-verified.
- Removed (was ✅): cut/copy/paste in-app clipboard — landed per
  `engineering-log.md` #42 (`Document::paste_pages`, `AppModel::clipboard`)
  and removed again later the same phase by commit 471634d, per explicit
  user direction: move-up/move-down reordering covers the same ground.
  Deliberate out-of-scope call, not a regression — see the correction in
  `gaps.md` #9.
- ✅ OCR text-layer editor (persisted layer + correction UI): `document::
  Page::text_layer`, `ocr::word_boxes` (direct `tesseract ... tsv`, the
  only invocation that reports per-word confidence), a "Text layer…"
  panel with an editable per-word list — see `engineering-log.md` #43.
  Narrows `gaps.md` #10.
- ✅ DjVu export wiring for the text-layer editor: `djvu::add_text_layer`
  now uses a page's stored/corrected `text_layer`, when present, instead
  of a fresh OCR result — proven end to end (a real export embeds a
  correction real OCR could never produce, and `djvutxt` extracts it) —
  see `engineering-log.md` #44. Narrows `gaps.md` #10 further. PDF export
  wiring researched and confirmed to need real new work (`ocrmypdf` has
  no supported way to accept external OCR text as input — writing
  scanrpaper's own invisible-text PDF layer via `printpdf` is the likely
  path), not just plumbing like the DjVu side turned out to be. Not
  screenshot/click-verified.
- ✅ PDF export wiring for the text-layer editor: `export::write_pdf`
  embeds a page's stored/corrected words as invisible text via `printpdf`
  (`TextRenderingMode::Invisible`, a lazily-added Helvetica builtin font);
  callers pass `ocrmypdf --skip-text` so pre-corrected pages pass through
  untouched while every other page still gets fresh OCR — see
  `engineering-log.md` #45. Caught and fixed a real bug along the way
  (font sizing from box height alone let text overflow the page edge,
  silently clipping the last character(s) in `pdftotext` extraction).
  Closes `gaps.md` #10 except the interactive canvas overlay. Not
  screenshot/click-verified (no UI of its own — covered by pipeline
  tests).
- ✅ Indeterminate status during the `qpdf` encrypt step: a new
  `ExportPhase::Encrypting` fires an "Encrypting…" status label right
  before the (progress-hook-less) `qpdf` call, so the status text is
  never left stale from whichever phase ran before it — see
  `engineering-log.md` #46. Closes `gaps.md` #1 entirely.
- ✅ Review-hardening slice (2026-08-23, closes Phase 6): fixed a real
  data-loss bug (`add_page`'s `len()+1` filename could overwrite a
  still-referenced page's PNG after deleting a middle page — regression-
  tested, test proven to fail against the old naming), made thumbnails
  stay index-aligned when a page image fails to load (placeholder instead
  of silent drop), and reconciled docs that still claimed cut/copy/paste
  shipped after commit 471634d deliberately removed it — see
  `engineering-log.md` #47. 93 → 96 tests.

**Backlog** (ordered, not all committed to — re-prioritize as needed):
- Interactive canvas box overlay (drag/resize word boxes, confidence/
  reading-order sort) for the text-layer editor — deferred until there's
  a verified way to click-test it (`engineering-log.md` #40).
- Batch/ADF workflows (duplex, multi-pass sessions) — still blocked on not
  having ADF hardware to verify against; SANE option wiring can follow the
  existing `describe_options` pattern once there's a way to test it.
- Thumbnail/statistics performance at scale (`engineering-log.md` #47's
  deferred M3): `refresh_thumbnails` re-decodes and re-encodes every page
  on each mutation (rotate/crop/adjust/scan/split) synchronously on the UI
  thread, and the blank/dark selectors compute full-image statistics inline;
  fine for small documents, jank-prone at 50+ pages of 600dpi. Incremental
  thumbnail updates plus moving loads/stats into `spawn_blocking`; needs a
  scoping pass before large-document use.

**Out of scope for now:** Packaging (Flatpak and/or distro packages) —
removed from scope per explicit user direction, 2026-08-20 (previously
"revisit once the feature set is closer to settled"; now not planned at
all until the user reopens it).

Phases are sequential in intent but not a hard gate — e.g., Phase 2's UI work will likely start before Phase 1 is fully polished. Update this file when a phase boundary meaningfully shifts.
