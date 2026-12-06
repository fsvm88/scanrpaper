# 0007 — Resumable sessions are temporary; the cap of 5 deletes the rest

Date: 2026-12-06

## Context

Each run of the app writes its pages into a session directory under
`~/.local/share/scanrpaper/sessions/`. Sessions left with pages
(crash, quit without exporting, New Session, Resume) are offered for
resuming. `cap_resumable_sessions` keeps the newest
`MAX_RESUMABLE_SESSIONS` (5) and permanently deletes older ones, even
ones whose pages were never exported. The exploratory UI pass (log
#52) flagged that as possible data loss.

## Decision

Keep the cap, deliberately (user decision, 2026-12-06). Sessions are a
working area and crash-recovery buffer, not storage: the durable result
of a scan is the exported PDF/DjVu/image file. A cap stops sessions
from being used as a trash bin or long-term archive, and keeps the
session list short enough to read.

The UI already says what happens to a session when it is left: New
Session and Resume say its pages "move to the list of previous
sessions", and deleting a session from the list asks first.

## Alternatives considered

- **Never delete; keep everything until the user deletes it:** the
  directory grows without bound and invites using sessions as storage.
- **Delete only exported sessions:** needs export tracking per session,
  and still lets unexported sessions pile up forever.
- **Warn before a session is aged out:** possible later; not needed for
  the intended use.

## What would invalidate this

Users losing scans they meant to keep because they relied on sessions
as storage. Then the first step is making the limit visible (say so in
the session list), before raising or removing it.
