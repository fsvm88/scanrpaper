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

## 1. Scan settings are hardcoded

**Status:** open
scantpaper/gscan2pdf behavior: full settings panel — device, resolution, color mode, source (flatbed/ADF), paper size, all user-selectable before scanning.
scanrpaper status: `SCAN_MODE`/`SCAN_RESOLUTION_DPI` constants in `src/app.rs` (Color, 300dpi). Device is selectable (dropdown), nothing else is. Planned for Phase 2.

## 2. Single page only, no document model

**Status:** open
scantpaper/gscan2pdf behavior: scan many pages across one or more passes into a single multi-page document; thumbnail strip to reorder/delete/rotate before export.
scanrpaper status: one scan replaces the previous preview entirely; nothing is retained as a "document." Planned for Phase 2 (`architecture.md`'s page/document model).

## 3. Scan output silently overwrites the previous file

**Status:** open — correctness gap, not just missing polish
scantpaper/gscan2pdf behavior: explicit save/export step, always to a user-chosen or session-tracked path.
scanrpaper status: every scan saves to a fixed path (`<cwd>/scanrpaper-scan.png`) with no confirmation — two scans in a row silently discard the first with no warning. Violates `principles.md`'s "never lose, silently corrupt, or silently drop a page." Acceptable only because this is a throwaway Phase 1 spike path; must not survive into Phase 2's real save/export flow.

## 4. No scan progress reporting

**Status:** open
scantpaper/gscan2pdf behavior: progress indication during a scan/OCR pass.
scanrpaper status: a static "Scanning…" status line with no progress fraction; see `architecture.md`'s open questions for the `Subscription`-based shape this would need. Not a correctness issue at ~6s per scan on this device, but ADF batches will make it one.

## 5. No OCR, no PDF/DjVu export

**Status:** open
scantpaper/gscan2pdf behavior: core value proposition — searchable PDF/DjVu output.
scanrpaper status: PNG only. Planned Phase 4 (`roadmap.md`).
