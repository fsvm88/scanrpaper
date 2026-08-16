# Roadmap

> **Contents:** Coarse phasing toward gscan2pdf feature parity.
> **When to read:** Deciding what to build next; checking whether a feature request is in scope for the current phase.

Coarse, not a sprint plan — see `gaps.md` for the fine-grained, living list of parity gaps.

## Phase 0 — project setup (current)

- Instructions and `ai-docs/` skeleton (this).
- Cargo workspace scaffold.
- Pick and commit the SANE binding, confirm it can enumerate a real or test-mode (`sane-test` backend) device.

## Phase 1 — minimal scan-to-file loop

- SANE device discovery, open a session, run a scan at a fixed resolution/mode.
- Single-page in-memory image, save to a plain image file (PNG). No UI polish, no OCR, no multi-page yet — prove the SANE→image path end to end, ideally headless/CLI before the libcosmic shell exists.

## Phase 2 — libcosmic shell + page manager

- Minimal libcosmic app: device/settings panel, scan button, single preview.
- Page/document model with multi-page support: scan multiple pages into one session, thumbnail strip, reorder/delete/rotate.
- Export multi-page document as PDF (image-only, no text layer yet).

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
