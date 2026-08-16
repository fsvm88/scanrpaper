# Principles

> **Contents:** Working heuristics: reference-not-template, parity-for-behavior-not-implementation, modular by pipeline stage, correctness-first, honesty about gaps, idiomatic-libcosmic.
> **When to read:** Deciding how to implement something; resolving a tradeoff where no ADR exists.

How we approach the work. These are heuristics, not laws — but a violation should be deliberate and noted.

## Reference, not template

- Two upstreams, same lineage: **scantpaper v3** (Python/GTK3, primary — actively maintained, already solved v2's architectural problems like PDF/A and many-page documents) and **gscan2pdf v2** (Perl/Gtk3, secondary — historical rationale, or where v3 is silent). See `vision.md` for the split.
- Read their source to understand *what* a feature does and *why* (edge cases it handles, format quirks it works around) — cite file/line in `research/` notes, against the local clones under `reference/` (see `research/README.md`).
- Do not mirror scantpaper's Python module structure, gscan2pdf's Perl module structure, either one's Gtk3 widget tree, or either one's threading model in Rust. Design the Rust/libcosmic equivalent from the requirement, not from the implementation.
- When a behavior is itself an accident of history (a workaround for a SANE backend bug from years ago, an artifact of a Gtk2→Gtk3 or v2→v3 migration) rather than a deliberate feature, we're free to drop it — note the call in `gaps.md` or an ADR rather than silently diverging. Where the two upstreams disagree, prefer scantpaper's (more recent, more deliberate) behavior unless there's a specific reason not to.

## Parity is about behavior, not menus

- Match what the user experiences (can I scan, preview, reorder pages, OCR, export to searchable PDF) before matching every settings-dialog checkbox.
- A feature gscan2pdf has that scanrpaper lacks is a documented gap (`gaps.md`), not silent scope creep in the other direction.
- Where libcosmic idioms naturally produce a *better* interaction than gscan2pdf's Gtk3 dialogs (e.g., a different settings layout), prefer the better interaction — parity is about capability, not pixel-for-pixel UI cloning.

## Modularity around pipeline stage

- Subsystems carve along the scan pipeline's functional joints: SANE device/session, page/image model, image operations (rotate/crop/deskew/threshold), OCR, format writers (PDF/DjVu/image), UI. Not around implementation convenience.
- Each stage should be usable headless/scriptable in principle, even though the near-term deliverable is the GUI app — keep business logic out of UI event handlers.
- Interfaces between stages are the most important thing to get *roughly* right early; internals can churn freely.

## Correctness first, for anything that touches a scan

- A scanned page is often irreplaceable (the original paper may be shredded, mailed back, or gone). Never lose, silently corrupt, or silently drop a page. Prefer explicit errors surfaced to the user over best-effort recovery that could hide data loss.
- It's fine for a feature to be *missing* (see `gaps.md`); it's not fine for a present feature to be unreliable on the happy path.
- Format-writing (PDF/DjVu) correctness is validated against real readers (a PDF viewer, `djview`/`ddjvu`), not just "the writer didn't panic."

## Honesty about state

- Docs reflect reality. If a pipeline stage is a stub, say so. If OCR only works for one language/engine so far, say so.
- `gaps.md` stays current — it's the map of "what gscan2pdf can do that scanrpaper can't yet," and it's what keeps parity claims honest.

## Idiomatic libcosmic/iced, not Gtk-shaped Rust

- Model UI state the iced/Elm-architecture way (Message, update, view) — don't force a Gtk-signal-handler mental model into it.
- Prefer libcosmic's built-in widgets/theming over hand-rolled ones; only reach for iced-level custom widgets when libcosmic genuinely lacks the primitive.
