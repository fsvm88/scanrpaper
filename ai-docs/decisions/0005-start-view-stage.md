# 0005 — Start view as an in-window stage, not a second window

Date: 2026-08-24

## Context

The app used to launch straight into the workspace: three rows of
controls (sessions, profiles, scanner) over empty sidebars. Nothing
asked "which scanner?" or "resume that crashed session?" — the user had
to know where those controls lived before doing anything. gscan2pdf,
the behavioral reference, prompts for a device at startup, so a start
stage is lineage-consistent, not novelty.

Two design axes had to be settled:

1. **Window topology.** libcosmic supports real multi-window apps
   (`multi_window` feature: per-window view closures, focus/surface
   plumbing, cross-window state).
2. **When to ask.** Always show the picker, or skip it when the choice
   is trivial?

## Decision

- **Single-window stage.** `AppModel::setup_view` (bool, true on launch)
  switches `view()` between `start_view()` (centered picker: one Choose
  button per discovered device, one Resume/Delete row per resumable
  session) and the workspace. Dismissed by `SelectDevice`,
  `ResumeSession`, or the auto-skip rule; never re-entered mid-run — an
  unplugged scanner keeps the workspace showing the stale device name
  (unchanged pre-existing behavior), and switching devices happens in
  the Scanner card.
- **Auto-skip rule** (`start_view_auto_skips`, unit-pinned): skip the
  ask only when exactly one device is discovered *and* nothing is
  resumable. Zero devices (nothing to pick, show the error + refresh),
  several devices (choice matters), or a lone device alongside
  resumable sessions (resuming may be the actual intent) all ask.

## Alternatives considered

- **True second window** (setup window → close, open workspace window):
  rejected. Everything the picker needs is already in `AppModel`; the
  `multi_window` feature would double the view/state surface, add
  focus/surface plumbing, and buy nothing the stage doesn't. Revisit
  only if a concrete second-window need appears (e.g. detached export
  progress).
- **Always auto-select the first device** (the old `DevicesLoaded`
  behavior): rejected — with several devices the choice matters, and
  with resumable sessions present, resuming may be why the app opened.
  Side benefit of the change: a manual device refresh no longer resets
  the selection to device 0 behind the user's back.
- **Modal dialog over the workspace** (gscan2pdf's literal shape):
  rejected — the workspace behind an empty document is dead weight; a
  dedicated stage presents the two actual options (scan / resume)
  without pretending a workspace exists yet.

## What would invalidate it

- A libcosmic testing story that makes multi-window state cheap would
  remove the main argument against real windows.
- If the app gains document-open/import (a workspace with content but
  no scanner becomes meaningful), the start view's "no New Session
  button" choice should be revisited.
