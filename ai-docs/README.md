# ai-docs

> **Contents:** Index of all project documentation. Start here to find any doc.
> **When to read:** First stop in any new conversation; use as a map to deeper files.

Project knowledge for **scanrpaper**, a Rust/libcosmic rewrite of gscan2pdf. Conversation context is ephemeral; this folder is the project's long-term memory.

For *behavioral* expectations on the assistant, see `../CLAUDE.md`. This folder is for project content.

## Foundation

- [`vision.md`](vision.md) — what we're building, why a rewrite, and what "done" looks like.
- [`principles.md`](principles.md) — how we approach the work (reference vs. port, parity rules).
- [`glossary.md`](glossary.md) — terminology (SANE, scan-source concepts, gscan2pdf-specific terms), single source of truth.
- [`architecture.md`](architecture.md) — high-level system structure (a sketch; will evolve).
- [`tech-stack.md`](tech-stack.md) — Rust crates for SANE, imaging, OCR, PDF/DjVu, and libcosmic/iced UI notes.
- [`roadmap.md`](roadmap.md) — coarse phasing toward feature parity.

## Living archives

- [`research/`](research/) — notes on how gscan2pdf itself behaves/is built, by topic. Cite source file/line in the gscan2pdf tree.
- [`decisions/`](decisions/) — ADRs, numbered sequentially.
- [`gaps.md`](gaps.md) — features gscan2pdf has that scanrpaper doesn't yet (or ever won't, with reasons). `engineering-log.md` — closed items moved here once decided, so `gaps.md` stays open-only.

## Conventions

- New terms → define in `glossary.md` first, then link.
- Non-obvious decisions → ADR in `decisions/`.
- Notes on gscan2pdf's own behavior → topic file in `research/`, cited to source.
- Foundation docs describe what *is* or what was just decided. Speculation goes in `research/`, clearly marked.
- One topic, one file. Avoid scattering related material across many docs.
