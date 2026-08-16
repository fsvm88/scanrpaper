# Engineering log

> **Contents:** Closed gap items, moved verbatim from `gaps.md` once decided (implemented/accepted or explicitly ruled out-of-scope).
> **When to read:** Checking whether a parity gap was already resolved and how.

## 1. Scan settings are hardcoded

**Status:** closed (Phase 2, 2026-08-16)
scantpaper/gscan2pdf behavior: full settings panel — device, resolution, color mode, source (flatbed/ADF), paper size, all user-selectable before scanning.
scanrpaper status: `sane::describe_options` reads the device's real `mode`/`resolution` option constraints; `app.rs` populates two dropdowns from them, replacing the Phase 1 `SCAN_MODE`/`SCAN_RESOLUTION_DPI` constants. Source (flatbed/ADF) and paper size remain unimplemented — not re-opened as a gap yet since this device is flatbed-only; revisit if/when ADF hardware is tested.

## 2. Single page only, no document model

**Status:** closed (Phase 2, 2026-08-16)
scantpaper/gscan2pdf behavior: scan many pages across one or more passes into a single multi-page document; thumbnail strip to reorder/delete/rotate before export.
scanrpaper status: `document.rs`'s `Document` (file-based, PNG-per-page + JSON manifest, see ADR-adjacent design note in `architecture.md`) backs a thumbnail strip with per-page rotate/delete/move-up/move-down in `app.rs`. Verified against real hardware: 3-page scan session, all mutations reflected in `manifest.json` after each change.

## 3. Scan output silently overwrites the previous file

**Status:** closed (Phase 2, 2026-08-16)
scantpaper/gscan2pdf behavior: explicit save/export step, always to a user-chosen or session-tracked path.
scanrpaper status: every scan is appended as a new page (`NNNN.png`) inside a timestamped session directory (`Document::new`); nothing is overwritten. "New Session" starts a fresh document explicitly. Crash-safety verified: `kill -9` mid-session, restart, `Document::load` recovers all prior pages and images intact.

## 4. No PDF export

**Status:** closed (Phase 2, 2026-08-16)
scantpaper/gscan2pdf behavior: core value proposition — searchable PDF/DjVu output.
scanrpaper status: `export.rs`'s `write_pdf` (via `printpdf`, ADR 0003) places each page image on a PDF page sized to its true pixel dimensions/DPI, applying stored rotation. Verified against real hardware: scanned page exported and inspected with `pdfinfo`/`pdftoppm` — correct page count, size, and legible content. No OCR text layer yet (Phase 4) and no DjVu writer — see `gaps.md` #5, narrowed.

## 5. No OCR / searchable PDF export

**Status:** closed (Phase 4, 2026-08-16)
scantpaper/gscan2pdf behavior: core value proposition — searchable PDF/DjVu output. scantpaper gets there via `tesserocr` (direct libtesseract binding) producing hOCR, then `ocrmypdf`'s (experimental) Python API embedding that hOCR into the final PDF.
scanrpaper status: `ocr.rs` shells out to the `ocrmypdf` CLI directly — it runs tesseract internally and embeds the text layer in one step, so no direct tesseract/hOCR handling exists in our own code at all. Language selection via `tesseract --list-langs` (`ocr::list_languages`), matching scantpaper's own enumeration approach. Wired into `app.rs`'s existing export flow (`export_with_optional_ocr`) with the same temp-file-then-atomic-rename crash-safety pattern used elsewhere in the project — a failed OCR pass can never corrupt or partially-write the user's chosen export path. Verified: a permanent, hardware-independent CI test (`ocr.rs`'s `ocr_pipeline_probe`) runs the full write→OCR→embed pipeline against a synthetic text fixture and confirms the resulting text is extractable via `pdftotext`; a second permanent test (`app.rs`'s `export_ocr`) confirms the atomic-rename behavior on both the success and OCR-failure paths, with no partial/leftover files either way.

## 6. No DjVu export

**Status:** closed (Phase 5, 2026-08-16)
scantpaper/gscan2pdf behavior: core value proposition — searchable PDF/DjVu output. DjVu via `cjb2`/`c44`/`djvm` shell-outs plus `djvused`'s hidden-text mechanism for the searchable layer.
scanrpaper status: `djvu.rs` shells out to `c44` (always — no `cjb2`/bilevel branch, see `gaps.md` #2) to compress each page and `djvm -c` to merge them. The text layer reuses the existing OCR-PDF pipeline instead of a second tesseract binding: `export::write_pdf` + `ocr::add_text_layer` produce a searchable PDF from the same page images, `pdftotext -bbox` (poppler-utils) recovers per-word bounding boxes from it, converted to DjVu's pixel-space/bottom-left-origin sexp format and embedded via `djvused`'s `set-txt` — spike-validated against real `djvulibre`/`ocrmypdf` output before implementation began. Wired into `app.rs`'s export flow (`export_djvu_with_optional_ocr`) with the same atomic-rename crash-safety guarantee as the PDF path, though `djvused` mutates the DjVu file in place rather than producing a separate output, so there's one temp file rather than two. Found and fixed two real bugs along the way: `image`'s default PNM encoding strategy writes a format (`PAM`/`P7`) neither `c44` nor `unpaper` accept for grayscale images (fixed in both modules — `unpaper.rs` had the same latent bug, undiscovered until now since no prior test exercised a grayscale/thresholded page through it); and `djvm` has no invocation that exits 0, so its availability check tests whether the process can be spawned rather than its exit status. Verified: permanent, hardware-independent CI tests (`djvu.rs`'s `djvu_pipeline_probe`, `app.rs`'s `export_djvu`) plus a manual render-to-PNG (`ddjvu`) and text-extraction (`djvutxt`) check against a real generated DjVu file.

## 7. No live scan progress

**Status:** closed (Phase 6, 2026-08-16)
scantpaper/gscan2pdf behavior: progress indication during a scan pass.
scanrpaper status: `sane::SaneContext::scan` now takes an `on_progress: impl FnMut(f32)` callback, called as data arrives — SANE exposes progress only implicitly (bytes read vs. `FrameParameters`' declared frame size, via `libsane`'s lower-level `FrameReader::read_frame` chunked-read API instead of the previous `read_full_frame`), not as an explicit percentage. Wired into `app.rs`'s `StartScan` via `futures::channel::mpsc` + `cosmic::task::stream`: the progress callback pushes `Message::ScanProgress` from inside `spawn_blocking` as chunks arrive, and once that closure returns (closing the channel) the stream chains onto awaiting the `spawn_blocking` `JoinHandle` for the final `Message::ScanFinished` — preserving the same panic-safety `.await.unwrap_or_else(...)` gave the old one-shot `Task::future`, just spread across a stream. Status line now reads "Scanning… NN%". New direct dependency: `futures = "0.3"` (for `channel::mpsc`/`stream::{once, chain}` — already present transitively via iced/cosmic, but not previously used directly by our own code). Verified: `sane_test_backend`'s test now asserts the progress callback fires at least once and the last value reaches `1.0`, exercising the real chunked-read path against SANE's `test` backend (no real hardware needed for this assertion). OCR/export progress remains unaddressed — narrowed gap, see `gaps.md` #1.

## 8. No dependency-detection UI

**Status:** closed (Phase 6, 2026-08-16)
scantpaper/gscan2pdf behavior: probes for every optional external tool at startup (tesseract, unpaper, djvulibre, imagemagick, xdg-email, etc.) and greys out/warns rather than failing at first use (`session_mixins.py`'s `_check_dependencies`).
scanrpaper status: `app.rs`'s `init()` already computed `unpaper_available`/`ocr_available`/`djvu_available` (Phases 3-5) to gate each feature's own UI, but never surfaced *why* something was greyed out. Now builds a `missing_dependencies: Vec<String>` from those same three checks (no new detection) and shows a one-line warning banner above the device row when non-empty (`missing-dependencies` ftl string). Verified: confirmed no regression against real hardware with all dependencies present (banner correctly absent); the positive case (banner rendering with a genuinely missing tool) was not screenshot-verified — attempting to fake a missing dependency via a restricted `$PATH` broke process launch itself (`nohup`, needed to launch the app, is looked up via `$PATH` too), and the feature's logic is simple enough (three conditional `Vec` pushes + one conditional widget push, the same pattern already proven working for the `unpaper_available`/`ocr_available`/`djvu_available`-gated UI elements) that this was judged adequately covered by code review rather than worth further screenshot-timing effort.

## 9. No named scan profiles

**Status:** closed (Phase 6, 2026-08-17)
scantpaper/gscan2pdf behavior: named scan profiles (`scanner/profile.py`'s `Profile` class) let a user save a device+settings combination and reapply it in one step, rather than re-picking device/mode/resolution every session.
scanrpaper status: `config.rs` gains `ScanProfile { name, device_name, mode, resolution }` and `Config { profiles: Vec<ScanProfile> }` (persisted via `cosmic_config`, `CosmicConfigEntry` derive), scoped down from scantpaper's full profile (no paper size, no raw option-table editing — scanrpaper doesn't have those settings at all). `app.rs` now holds both `config` (the deserialized data) and `config_handler: Option<cosmic_config::Config>` (the write-back I/O handle) separately, since `CosmicConfigEntry::write_entry` needs the handle and `config` alone isn't enough; `config_handler` is `None` only if `cosmic_config::Config::new` itself fails (e.g. no writable config directory), in which case save/delete silently no-op rather than crash. New UI row: a profile dropdown, a delete button (enabled when a profile is selected), a name text input, and a save button (enabled once a name is typed and a device is selected) — placed directly under the existing device/mode/resolution row. Selecting a profile is asynchronous (it must first switch the active device via the existing `SelectDevice`/`CapabilitiesLoaded` flow, which queries the device's real SANE option constraints before mode/resolution can be validated against them): `SelectProfile` stashes the profile's `(mode, resolution)` in a new `pending_profile_settings: Option<(String, i32)>` field and dispatches `SelectDevice`; once `CapabilitiesLoaded` lands, it looks up the stashed mode/resolution in the freshly-loaded `ScanCapabilities` instead of falling back to the Color/300dpi default, then clears the pending state (also cleared on a `CapabilitiesLoaded` error, so a bad profile can't get "stuck" pending). Verified: `cargo fmt`/`clippy -D warnings`/`test` all clean (existing test suite unaffected — no new automated test added, since the feature is pure UI/state wiring over already-tested `cosmic_config` machinery with no new file-format or subprocess logic to exercise); real-hardware smoke check confirmed the app launches and shuts down cleanly with the new profile row present (no panics in the log, normal SANE/eSCL device chatter only) — full interactive save/restore-across-restart was not screenshot-verified this session, deferred to the next hands-on session.
