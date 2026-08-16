# 0001 — SANE binding: `libsane-rs` over `sane-scan`

**Status:** accepted, 2026-08-16.

## Context

`tech-stack.md` listed two Rust SANE binding candidates, neither committed: `sane-scan` (crates.io, aQaTL, last release 0.1.2 / March 2023) and `libsane-rs` (GitHub, ColinTimBarndt, no crates.io release). The local machine has `sane-backends` 1.4.0 installed. Needed to confirm at least one candidate actually builds and runs against it before Phase 1 work depends on it.

## What was tried

- `sane-scan = "0.1"` against the installed SANE headers: **fails to build**. Its vendored `bindgen` (0.59.2) panics on an anonymous union in `/usr/include/sane/sane.h` at a `union_(unnamed_at_...)` identifier — the SANE 1.4.0 header layout isn't handled by that bindgen version, and the crate hasn't been updated since 2023 to pick up a newer one.
- `libsane = { git = "https://github.com/ColinTimBarndt/libsane-rs" }`: **builds cleanly** (bindgen 0.69.5 handles the same header without issue). Ran its bundled `list_devices` example: correctly printed `Version: 1.4.0`, `Lib Version: 1.0.0`, and an empty device list (matches `scanimage -L` — no scanner attached at spike time). Also ships a `scan_a_page` example, a good API-shape match for Phase 1's Step 6/7 (device → open → options → scan loop).

## Decision

Use `libsane-rs` as the SANE binding. Pin by git rev rather than tracking a branch (it has no crates.io release), per `tech-stack.md`'s stated exception to the "pin versions" rule for git-only deps:

```toml
libsane = { git = "https://github.com/ColinTimBarndt/libsane-rs", rev = "0df1248078da394ae0c4f40f4a34806e1a44cd31" }
```

## What would invalidate this

- `sane-scan` ships a bindgen bump and starts building again — worth re-checking periodically since it *is* on crates.io (simpler dependency story), but not worth blocking on.
- `libsane-rs` proves to have API gaps once real multi-page/ADF scanning is attempted (Phase 1 Step 6/7 will surface this quickly) — fall back to hand-rolled `bindgen` FFI per `tech-stack.md`'s stated fallback order.
