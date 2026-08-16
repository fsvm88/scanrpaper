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

## 1. No scan progress reporting

**Status:** open
scantpaper/gscan2pdf behavior: progress indication during a scan/OCR pass.
scanrpaper status: a static "Scanning…" status line with no progress fraction; see `architecture.md`'s open questions for the `Subscription`-based shape this would need. Not a correctness issue at ~6-20s per scan on this device, but ADF batches will make it one.

## 2. No OCR, no DjVu export

**Status:** open
scantpaper/gscan2pdf behavior: core value proposition — searchable PDF/DjVu output.
scanrpaper status: image-only PDF export works (`export.rs`, see `engineering-log.md` #4); no OCR text layer, no DjVu writer. Planned Phase 4 (`roadmap.md`).

## 3. No ADF/duplex, no "resume last session" UI

**Status:** open
scantpaper/gscan2pdf behavior: scan source selectable (flatbed vs. ADF, simplex vs. duplex); reopening the app resumes the last in-progress session.
scanrpaper status: only flatbed tested (no ADF hardware on hand); `Document::load` exists and is exercised by the crash-recovery verification in `engineering-log.md` #3, but no UI wires it up as a "resume" button — every launch starts a fresh session.
