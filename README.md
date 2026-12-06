# scanrpaper

Scan a stack of paper into a searchable PDF or DjVu. scanrpaper is a
desktop frontend for [SANE](http://www.sane-project.org/), written in Rust
with [libcosmic](https://github.com/pop-os/libcosmic).

It is a reimplementation of
[gscan2pdf](https://sourceforge.net/projects/gscan2pdf/) and its Python
successor [scantpaper](https://github.com/carygravel/scantpaper), both by
Jeffrey Ratcliffe. They set the feature set and the day-to-day workflow
that scanrpaper aims to match; the code is written from scratch. scanrpaper
is an independent project, not affiliated with or endorsed by either.

![The main window: a scanned invoice, its page list, and the OCR panel listing recognized words](scanrpaper/resources/screenshot.png)

> **Status: early.** It works end to end (scan, edit, OCR, export), but it
> has been tested against a single real scanner (a Brother network
> scanner over eSCL) and SANE's virtual `test` backend. There are no
> releases or packages yet. Known gaps are listed in
> [`ai-docs/gaps.md`](ai-docs/gaps.md).

## Features

- **Scanning:** any SANE device. Mode and resolution come from what the
  device reports; built-in and custom paper sizes; saved scan profiles.
  Scanners that accept any resolution in a range are offered the standard
  steps (75, 100, 150, 200, 240, 300, 400, 600, 1200 dpi, …).
- **Sessions:** every page is written to disk as it is scanned, so a crash
  or a closed window loses nothing. The last few sessions can be resumed;
  they are a working area, not storage, and older ones are cleaned up
  ([ADR 0007](ai-docs/decisions/0007-resumable-sessions-are-temporary.md)).
- **Page editing:** reorder, rotate, delete, split, crop (typed or dragged
  on the preview), brightness, contrast, negate, unsharp mask, threshold.
  Edits are non-destructive: the original scan is kept and edits can be
  reset.
- **Clean-up** with [unpaper](https://github.com/unpaper/unpaper): deskew,
  black/gray/noise/blur filters, mask and border detection.
- **Selection helpers:** all, none, invert, odd, even, blank pages, dark
  pages.
- **OCR** with [tesseract](https://github.com/tesseract-ocr/tesseract),
  in any installed language. Each page's recognized text can be reviewed
  and corrected before export.
- **Export:**
  - PDF, optionally searchable, with title/author/subject/keywords,
    downsampling, and password protection;
  - DjVu, optionally searchable;
  - multi-page TIFF (none, LZW or Deflate compression);
  - PNG or JPEG, one file per page;
  - plain text from the OCR layer.

  File names default to the document title or a date template.

## Requirements

Runtime:

| Package (Debian/Ubuntu name) | Needed for |
|---|---|
| `libsane1` (and your scanner's SANE backend) | scanning |
| `tesseract-ocr` + language packs, `ocrmypdf` | OCR and searchable export |
| `poppler-utils` | searchable DjVu |
| `djvulibre-bin` | DjVu export |
| `unpaper` | clean-up |
| `qpdf` | PDF passwords |

Only SANE is required. If an optional tool is missing, the app says so at
startup and disables the features that need it.

A Wayland or X11 desktop is needed; COSMIC is the primary target, but
libcosmic apps run on other desktops too.

## Building

You need a recent stable Rust toolchain (edition 2024) and these build
dependencies (Debian/Ubuntu names):

```sh
sudo apt-get install libsane-dev clang libclang-dev pkg-config \
    libxkbcommon-dev libwayland-dev
```

Then:

```sh
cargo run --release
```

The `scanrpaper/justfile` also has `just install`, plus recipes for
vendored builds aimed at distribution packagers.

To try it without a scanner, point SANE at its built-in `test` backend:

```sh
SANE_CONFIG_DIR=scanrpaper/tests/fixtures/sane-test-config cargo run --release
```

## Development

`./scripts/ci.sh` runs what CI runs: `cargo fmt --check`,
`cargo clippy -- -D warnings`, the build, and the tests. The tests use
SANE's `test` backend and a small committed image, so they need no scanner
or real documents, but they do need the runtime tools above. Don't run
them while the app is open against a real scanner: SANE can block the
second process (see `ai-docs/gaps.md` #7).

Design notes, decisions and the engineering log live in
[`ai-docs/`](ai-docs/README.md). Most of the code was written with an AI
coding assistant (Claude Code), and those docs double as its working
notes.

## License

Copyright © 2026 Fabio Scaccabarozzi

scanrpaper is free software: you can redistribute it and/or modify it
under the terms of the GNU General Public License version 3, as published
by the Free Software Foundation. It is distributed WITHOUT ANY WARRANTY.
See [LICENSE](LICENSE) for the full text.

This is the same license as gscan2pdf and scantpaper.
