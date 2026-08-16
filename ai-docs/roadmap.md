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

## Phase 5 — DjVu export + polish toward parity

- DjVu image export (`cjb2`/`c44`/`djvm` shell-outs, matching scantpaper) and its own text-layer mechanism (`djvused`'s `set-txt`), deferred from Phase 4.
- Batch/ADF workflows (duplex, multi-pass sessions), scan presets/profiles, remaining gscan2pdf conveniences tracked in `gaps.md`.
- Packaging (Flatpak and/or distro packages) — revisit once the app is usable end to end.

Phases are sequential in intent but not a hard gate — e.g., Phase 2's UI work will likely start before Phase 1 is fully polished. Update this file when a phase boundary meaningfully shifts.
