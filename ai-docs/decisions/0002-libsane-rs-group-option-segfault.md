# 0002 — Work around a `libsane-rs` segfault on `SANE_TYPE_GROUP` options

**Status:** accepted (workaround), 2026-08-16.

## Context

While wiring `libsane-rs` into the app (`src/sane.rs`'s `set_string_option`/`set_numeric_option`, used to set `mode` and `resolution` before scanning), the app SIGSEGV'd on the very first real scan attempt against the Brother DCP-L3520CDW (eSCL network backend).

`journalctl` (systemd-coredump's captured backtrace) pinpointed the crash: `libsane::string::SaneStr::from_ptr` → `core::ffi::c_str::strlen` on a null pointer, called from `DeviceOption::name()`, called from our `find_option` helper while iterating every option index `1..count` looking for one named `"mode"`.

Root cause: the SANE API spec allows `SANE_TYPE_GROUP` (and `SANE_TYPE_BUTTON`) option descriptors — visual separators like escl's "Geometry" group, not real values — to have a null `name` field; only `title` is meaningful for a group. `libsane-rs`'s `DeviceOption::name()` calls `SaneStr::from_ptr` unconditionally, with no null check, so calling `.name()` on a group entry is UB (here, a segfault via `strlen(NULL)`).

## Decision

Guard every `.name()` call in `find_option` behind `opt.type_().is_value()` first (`ValueType::is_value()` is a `libsane-rs`-provided helper, true only for `Bool | Int | Fixed | String` — i.e. real value options, never `Group`/`Button`/`Unknown`). `.type_()` only reads the descriptor's `type_` field directly (no string handling), so it's safe to call unconditionally.

```rust
device.option(i).is_some_and(|opt| opt.type_().is_value() && opt.name().to_string() == name)
```

This is a workaround in our code, not a fix to the crate. Confirmed: after the guard, device enumeration, option setting, and a full scan against the real Brother scanner complete without crashing.

## What would invalidate this

- If `libsane-rs` fixes `DeviceOption::name()` to check for null upstream (e.g. returning `Option<&SaneStr>`), this workaround becomes redundant but stays harmless — worth simplifying away then.
- Consider reporting this upstream (ColinTimBarndt/libsane-rs) — a safe-looking public API (`name()` takes no `unsafe`, isn't documented as having preconditions beyond "the device has not been closed") that segfaults on spec-legal backend data is a real soundness gap, not just an ergonomics issue. Not filed yet as of this ADR.
