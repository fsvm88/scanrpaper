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

## Phase 3 — image operations

- Deskew, crop, threshold/brightness/contrast, rotate — as both automatic (on-scan) and manual (user-triggered) operations.
- unpaper-equivalent cleanup (scope per `tech-stack.md`'s open question).

## Phase 4 — OCR + searchable export

- tesseract integration, language selection.
- Searchable-text-layer PDF export.
- DjVu export.

## Phase 5 — polish toward parity

- Batch/ADF workflows (duplex, multi-pass sessions), scan presets/profiles, remaining gscan2pdf conveniences tracked in `gaps.md`.
- Packaging (Flatpak and/or distro packages) — revisit once the app is usable end to end.

Phases are sequential in intent but not a hard gate — e.g., Phase 2's UI work will likely start before Phase 1 is fully polished. Update this file when a phase boundary meaningfully shifts.
