# research/

Notes on how **scantpaper v3** (primary reference) and **gscan2pdf v2** (secondary reference) behave or are built, one file per topic (e.g. `sane-scan-options.md`, `pdf-text-layer-format.md`). See `../vision.md` for why there are two upstreams and `../principles.md` ("Reference, not template") for the citation convention.

## Local reference trees

Both upstreams are cloned locally, outside git history (`.gitignore`'d — large foreign-language trees don't belong in this repo):

- `reference/scantpaper` — `git clone https://github.com/carygravel/scantpaper reference/scantpaper` (primary; Python/GTK3).
- `reference/gscan2pdf` — `git clone git://git.code.sf.net/p/gscan2pdf/code reference/gscan2pdf` (secondary; Perl/Gtk3).

If either directory is missing in a fresh checkout, re-run the corresponding clone command before citing file/line references against it.

Empty so far — no research notes yet.
