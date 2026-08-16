# 0004 — Hold one `Sane` instance for the app's lifetime

**Status:** accepted, 2026-08-16.

## Context

Phase 2's multi-page scanning feature crashed (SIGSEGV) on the *second* scan
in a single running process, but never on the first. `journalctl`'s captured
backtrace bottomed out in `libpoppler-glib.so.8`'s `poppler_document_new_from_bytes`,
called from the escl backend's `get_PDF_data` → `sane_escl_start`. Immediately
preceding the crash:

```
GLib-GObject-CRITICAL: cannot register existing type 'PopplerDocument'
GLib-CRITICAL: g_once_init_leave_pointer: assertion 'result != 0' failed
GLib-GObject-CRITICAL: g_object_new_with_properties: assertion 'G_TYPE_IS_OBJECT (object_type)' failed
```

Root cause: `libsane-escl.so.1` parses the Brother device's PDF-wrapped eSCL
scan response via `libpoppler-glib`, which registers the `PopplerDocument`
GObject type once per process via `g_once_init`. Our `sane.rs` (Phase 1 and
early Phase 2) called `Sane::init_no_auth()` fresh inside every function —
`list_devices`, `describe_options`, and `scan` each constructed their own
`Sane` and let it drop at function end. `libsane-rs` ties `sane_exit()` to
`Sane`'s `Drop` impl (`init_exit.rs:151`), so every one of those calls did a
full `sane_init()`/`sane_exit()` cycle at the SANE C library level. Each
`sane_exit()` unloads the escl backend (`dlclose`), including its
`libpoppler-glib` dependency; the next `sane_init()` reloads it and tries to
re-register `PopplerDocument` — which GObject's global type registry refuses
the second time, corrupting state that then crashes on the actual PDF parse.

Confirmed by inspection of `libsane-rs`'s `init_exit.rs` (`Drop for Sane<A>`
calls `sys::sane_exit()` unconditionally) and by the fix below resolving the
crash on real hardware (3 sequential scans in one process, previously
crashing on the 2nd).

This is the same class of issue as [[0002]] (`libsane-rs`/backend
interaction bug surfaced only by real hardware) but the fix lives in our
call pattern, not in a value-safety guard.

## Decision

`sane.rs` now exposes `SaneContext`, which owns a single `Sane<NoAuth>`
behind a `std::sync::Mutex` (`Sane<A>` is `!Sync`, `Send` iff `A: Send`; the
mutex both provides the required `Sync` and serializes access per SANE's
single-caller contract). `AppModel` creates one `SaneContext` in `init()`,
wrapped in `Arc`, and clones the `Arc` into each `spawn_blocking` closure
instead of calling free functions that each built their own `Sane`. The C
library is now initialized exactly once for the process's lifetime, matching
the SANE spec's own "call `sane_init` once, `sane_exit` once" contract
(`libsane-rs`'s per-call pattern in its own examples is what led us into
this — it works for backends that don't dlopen a GObject-registering
library, but not for escl on this device).

`connect()` returns a `DeviceHandle<&Self>` borrowing the locked `Sane`;
every `SaneContext` method does all its work (option setting, scanning,
decoding) inside the lock and returns only owned data (`Vec<DeviceInfo>`,
`ScanCapabilities`, `ScanOutcome`), so no borrow escapes the lock scope.

## What would invalidate this

- If `libsane-rs` changes `Sane`'s `Drop` behavior, or exposes a way to
  reinitialize the escl backend specifically without a full process-wide
  `sane_exit`, this workaround could be relaxed.
- Worth reporting upstream against `sane-escl` (or `libsane-rs`'s
  documentation) that repeated `sane_init`/`sane_exit` cycles in one process
  are unsafe with this backend — not filed yet as of this ADR.
