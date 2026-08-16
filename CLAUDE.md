# scanrpaper — instructions

**scanrpaper** is a Rust rewrite of the gscan2pdf lineage — a document-scanning frontend for SANE that turns a stack of paper into a searchable PDF or DjVu. Two upstreams exist, same author, same lineage, different implementations:

- **[scantpaper v3](https://github.com/carygravel/scantpaper)** (Python/GTK3) — the actively maintained rewrite, and this project's **primary** behavioral/architectural reference.
- **[gscan2pdf v2](https://sourceforge.net/projects/gscan2pdf/)** (Perl/Gtk3, `git://git.code.sf.net/p/gscan2pdf/code`) — the original, now a transitional package upstream. **Secondary** reference, for historical rationale or where v3 is silent.

This is a **clone-and-modernize** project: match the gscan2pdf/scantpaper feature set and day-to-day workflow, implemented in idiomatic Rust with [libcosmic](https://github.com/pop-os/libcosmic) for the UI.

This file describes **how to behave** on this project. Project content — vision, architecture, terminology, decisions — lives in `ai-docs/`. Read `ai-docs/README.md` first to navigate.

## Mindset

- **Product clone, not research.** The destination is known: gscan2pdf's feature set, refined. Optimize for correctness and a workflow that feels at least as fast as the original, not for exploring novel designs. When gscan2pdf and "the idiomatic Rust/libcosmic way" conflict on *behavior*, behavior parity wins by default for anything a user would notice; implementation is free to diverge.
- **Reference, don't transliterate.** scantpaper/gscan2pdf are the *behavioral spec* (what scanning options exist, what OCR/deskew/threshold operations do, how the page-manager workflow behaves), not a porting template. Read scantpaper's Python/GTK3 codebase (primary) and gscan2pdf v2's Perl/Gtk3 codebase (secondary, historical — check it when v3 is silent or when a v3 design choice needs older context) to understand intent, then design the Rust/libcosmic equivalent on its own terms.
- **Real hardware, real files.** This is a tool people scan tax documents with. Robustness, correctness, and not corrupting/losing a scan matter from day one — unlike a research prototype, "small ugly demo" is not an acceptable end state for anything that touches user data. It's fine to grow features incrementally, but each landed feature should work reliably, not just on the happy path.
- **libcosmic is a live target.** It's younger and less documented than Gtk. Where the ecosystem has a gap, prefer in this order: (1) use libcosmic/iced's built-in widget, (2) compose from existing widgets, (3) FFI/wrap a mature C/Rust lib (SANE, tesseract, poppler/leptonica), (4) write from scratch only when the surface is small and well-understood.

## Documentation discipline

Everything durable belongs in `ai-docs/`. Treat docs as the project's long-term memory; conversation context is not.

- Non-obvious decisions get a short ADR in `ai-docs/decisions/NNNN-title.md` (sequentially numbered). Capture *why*, alternatives considered, and what would invalidate the decision.
- Notes on gscan2pdf's existing behavior (how a feature works, edge cases, file formats) land in `ai-docs/research/<topic>.md` — cite the source file/line in the gscan2pdf tree when referencing its behavior.
- Update `ai-docs/architecture.md` when system structure changes. It is the canonical mental model.
- Define new terms in `ai-docs/glossary.md` once and link from elsewhere.
- Keep `ai-docs/README.md` as the working index of what's where.
- **Don't write speculative architecture into the foundation docs.** Speculation goes in `research/`, clearly marked. Foundation docs describe what *is* or what was just decided.
- Honesty about state: if a subsystem is a stub or a feature is unimplemented relative to gscan2pdf, say so plainly (`ai-docs/gaps.md`). Aspirational docs are a liability here more than most projects, since users will hit the gap.

## Code conventions

- `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test` before declaring work done — or just run `./scripts/ci.sh`, which runs exactly these (see "Continuous integration" below).
- New deps: name 2–3 alternatives, pick one, justify in an ADR or `tech-stack.md` if non-obvious. Pin versions.
- Workspace layout: a top-level Cargo workspace; split crates along architectural boundaries (`sane` backend, image pipeline, OCR, PDF/DjVu writers, UI) once those boundaries are real. Don't pre-create empty crates.
- Tests scale with stakes: unit tests for image-processing and format-writing logic (deterministic, easy to fixture); integration tests for the SANE backend where a virtual/test scanner (`sane-test` backend) can substitute for real hardware; UI is smoke-tested manually until a libcosmic testing story exists.
- Public APIs of shared crates get rustdoc. Internal modules: only when *why* is non-obvious.
- No feature flags or compatibility shims for hypothetical future needs — this project has no external users yet. Change code directly.

## Continuous integration

`.github/workflows/ci.yml` runs on every push/PR: `scripts/ci.sh` (fmt --check, clippy -D warnings, build, test), after installing the system packages the build needs (SANE headers, libclang for bindgen, libcosmic's own xkbcommon/wayland deps — see the workflow's comments for why each one is there).

- **Run it locally without CI**: `./scripts/ci.sh` runs the exact same checks CI does — no Docker needed, fastest iteration loop.
- **Run the actual workflow locally**: `act` (nektos/act) replays the real YAML in Docker. `.actrc` pins the runner image to `catthehacker/ubuntu:act-latest` (has apt/build tooling the default minimal act image lacks), so a bare `act` just works.
- **No real scanner in CI.** `sane.rs`'s `sane_test_backend` test module exercises `SaneContext` (device list, option-constraint discovery, a full scan) against SANE's built-in `test` backend (`man sane-test`) via a fixture `SANE_CONFIG_DIR` (`scanrpaper/tests/fixtures/sane-test-config/dll.conf`) instead of real hardware — the `sane-test`-backend integration testing this file's "Code conventions" section called for, now implemented.
- **No real OCR fixture data needed either.** `ocr.rs`'s `ocr_pipeline_probe`/`app.rs`'s `export_ocr` (PDF) and `djvu.rs`'s `djvu_pipeline_probe`/`app.rs`'s `export_djvu` (DjVu) test modules exercise the full write → OCR → embed pipeline against the same small synthetic text image (`scanrpaper/tests/fixtures/ocr-sample.png`) committed to the repo — same "permanent, hardware/data-independent test" pattern as the SANE one above.

## Codebase memory (MCP)

This repo is indexed in the `codebase-memory` MCP server (project name `home-user-projects-fsvm88-scanrpaper`) — use it for structural exploration (`search_graph`, `trace_path`, `get_code_snippet`, `query_graph`, `get_architecture`) before falling back to grep, per that server's own tool guidance.

- **Keep the index current.** After a session with substantive code changes (new files, renamed modules, non-trivial refactors), re-run `index_repository` on `/home/user/projects/fsvm88/scanrpaper` so the graph doesn't drift from the tree. Small edits within already-indexed files don't need a re-index (the server watches and auto-refreshes in the background per its own instructions) — but always check `index_status`/`check_index_coverage` before trusting the graph on a file you're about to act on, and re-index on demand if it looks stale.
- Excluded by design: `.git`, `reference/` (the vendored scantpaper/gscan2pdf checkouts — not our code), `target/`, `.claude/`. That's intentional, not a gap.

## Working with the user

- Exploratory prompts ("how should we…", "what about X") get a recommendation + the main trade-off in a few sentences, not a finished plan. Wait for the go-ahead before implementing.
- Before adding a new external dependency or starting a new top-level subsystem, name what's coming and check.
- Updates and end-of-turn summaries stay short. Diffs and docs speak for themselves.
- This is a one-developer project. There is no team to coordinate with, no external users yet, no SLAs — but treat scanned-document integrity as if there were.

## Session resume

If the user says **"resume scanrpaper prompt"** (or a close variation: "resume", "where were we"), read `.claude/session-state.md` end-to-end and continue from where the previous session left off, if that file exists yet. After reading, state briefly where things stand and either ask for direction or proceed with the queued next step.

When wrapping a session at a logical break point (a substantive set of edits has been committed), update `.claude/session-state.md` so the next resume is accurate.

## File-system landmarks

- `CLAUDE.md` — this file (symlinked as `AGENTS.md`).
- `ai-docs/` — project knowledge. Start at `ai-docs/README.md`.
- `.claude/session-state.md` — last-known session state; read on "resume scanrpaper prompt" (created once a session first needs it).
- `crates/` — main system code, once it exists.
