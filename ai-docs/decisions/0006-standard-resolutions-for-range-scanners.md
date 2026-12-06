# 0006 — Range-resolution scanners get the standard steps, not a number field

Date: 2026-12-06

## Context

SANE backends describe `resolution` in one of two ways: a list of
values (our Brother DCP-L3520CDW over eSCL: `ListInt`) or a range
`min..=max` in steps of `quant` (SANE's `test` backend: 1..=1200, step 1;
many USB backends do the same). Until now `range_values` listed every
value in the range, thinned to at most 256 entries plus the standard
DPIs. The dropdown then read "96, 100, 101, 106, 111, …": hundreds of
entries, nearly all useless (log #52).

gscan2pdf/scantpaper show a range option as a spin box. Nothing here
has needed an arbitrary resolution yet, and it isn't clear we want to
support one at all.

## Decision

A range scanner is treated like a list scanner: we detect the range
(the `RangeInt`/`RangeFixed` branch of `option_numeric_values`, logged
at info level) and offer only the standard resolutions
(`STANDARD_DPI`: 75, 100, 150, 200, 240, 300, 400, 600, 1200, 2400,
4800, 9600, 19200) that fall inside the range and on the backend's
grid. If none fits, the range's two ends are offered, so a working
device never ends up with an empty list. A saved profile whose
resolution isn't offered falls back to the nearest one
(`nearest_resolution`).

The resolution dropdown gets a tooltip saying so ("This scanner
accepts any resolution from 1 to 1200 dpi. Only the standard steps are
listed."), driven by `ScanCapabilities::resolution_range`.

No number field / spin box for now.

## Alternatives considered

- **Number field (gscan2pdf's spin box):** exact parity, but adds a
  second control shape for one option, and needs clamping and
  grid-snapping UI. Deferred, not rejected.
- **Thinned full list (previous behaviour):** bounded, but still
  hundreds of mostly meaningless entries.
- **Snap each standard value to the nearest grid point:** keeps the
  list populated on odd grids, at the cost of showing values like 125
  in place of 100. Unnecessary until such a grid turns up.

## What would invalidate this

A user who needs a non-standard resolution (e.g. a backend whose
optical resolution isn't on the standard list, or a grid that excludes
most standard values so only the range ends are offered). Then revisit
the number field.
