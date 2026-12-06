# scanrpaper (crate)

The application crate. What the app does, how to build it and its license
are in the [project README](../README.md); this file covers packaging and
translations.

## The justfile

[`justfile`](./justfile) recipes, for the [just](https://github.com/casey/just)
command runner, run from this directory:

- `just` builds a release binary (`just build-release`)
- `just run` builds and runs it
- `just install` installs the binary, desktop entry, AppStream metainfo and
  icon; `just uninstall` removes them
- `just check` runs clippy
- `just vendor` / `just build-vendored` build from vendored dependencies

The desktop entry and metainfo are generated at build time into
`target/xdgen/` from `resources/` plus the translated name and comment in
`i18n/` (see `build.rs`).

## Packaging

Vendor the dependencies on the host, then build offline from the tarball,
installing under a staging root:

```sh
just vendor
just build-vendored
just rootdir=debian/scanrpaper prefix=/usr install
```

## Translations

UI strings use [Fluent](https://projectfluent.org/) and live in
[`i18n/`](./i18n). To add a language, copy `i18n/en` to
`i18n/<ISO 639-1 code>` and translate the messages; any message left out
falls back to English.
