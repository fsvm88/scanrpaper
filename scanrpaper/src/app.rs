// SPDX-License-Identifier: GPL-3.0-only

use crate::config::{Config, CustomPaper, ScanProfile};
use crate::djvu;
use crate::document::{
    Adjustments, CropRect, Document, PageStatistics, SplitDirection, TextWord,
    cap_resumable_sessions, find_resumable_sessions,
};
use crate::export::{self, ImageExportFormat};
use crate::fl;
use crate::ocr;
use crate::sane::{
    DeviceInfo, GeometryBoundsMm, PaperGeometry, SaneContext, SaneError, ScanCapabilities,
    ScanOutcome, ScanRequest,
};
use crate::unpaper::{self, Edges, UnpaperError, UnpaperOptions};
use cosmic::app::context_drawer;
use cosmic::cosmic_config::{self, CosmicConfigEntry};
use cosmic::iced::alignment::{Horizontal, Vertical};
use cosmic::iced::widget::Stack;
use cosmic::iced::{Alignment, Background, Border, Color, Length, Subscription};
use cosmic::prelude::*;
use cosmic::widget::{self, about::About, icon, menu};
use image::DynamicImage;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Fallback preview width for "Fit" when layout offers no finite size to
/// fit into (see `fit_scale`); normally Fit uses the pane's real size.
const PREVIEW_WIDTH: f32 = 500.0;

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const APP_ICON: &[u8] = include_bytes!("../resources/icons/hicolor/scalable/apps/icon.svg");
const THUMBNAIL_SIZE: u32 = 120;
/// Wide enough for "N previous sessions detected"; see where it's used.
const SESSION_DROPDOWN_WIDTH: f32 = 240.0;

/// A built-in, localized paper size — always a top-left-anchored rectangle
/// (no left/top offset). Supplemented, not edited in place, by
/// user-defined `config::CustomPaper` entries from the paper-size editor
/// (`Message::EditPaperSizes`) — unlike scantpaper's `dialog/paperlist.py`,
/// where the built-ins are just the default seed values of one fully
/// user-editable list, keeping them as a separate `const` here avoids
/// needing `fl!()`-key renaming/deletion UI for entries the user didn't
/// create.
struct PaperFormat {
    name_key: &'static str,
    width_mm: f64,
    height_mm: f64,
}

const PAPER_FORMATS: &[PaperFormat] = &[
    PaperFormat {
        name_key: "paper-a3",
        width_mm: 297.0,
        height_mm: 420.0,
    },
    PaperFormat {
        name_key: "paper-a4",
        width_mm: 210.0,
        height_mm: 297.0,
    },
    PaperFormat {
        name_key: "paper-us-letter",
        width_mm: 216.0,
        height_mm: 279.0,
    },
    PaperFormat {
        name_key: "paper-us-legal",
        width_mm: 216.0,
        height_mm: 356.0,
    },
];

/// One entry in the paper-size dropdown: a built-in (localized name, always
/// anchored at `0, 0`) or a user-defined `CustomPaper` (raw name, arbitrary
/// offset) from `Config::custom_papers`. Unifies the two into one type so
/// `supported_paper_formats_for`/`paper_geometry_for` don't need to handle
/// them separately.
enum PaperFormatRef<'a> {
    Builtin(&'static PaperFormat),
    Custom(&'a CustomPaper),
}

impl PaperFormatRef<'_> {
    fn width_mm(&self) -> f64 {
        match self {
            Self::Builtin(f) => f.width_mm,
            Self::Custom(f) => f.width_mm,
        }
    }

    fn height_mm(&self) -> f64 {
        match self {
            Self::Builtin(f) => f.height_mm,
            Self::Custom(f) => f.height_mm,
        }
    }

    fn left_mm(&self) -> f64 {
        match self {
            Self::Builtin(_) => 0.0,
            Self::Custom(f) => f.left_mm,
        }
    }

    fn top_mm(&self) -> f64 {
        match self {
            Self::Builtin(_) => 0.0,
            Self::Custom(f) => f.top_mm,
        }
    }

    /// `fl!()` requires a string literal, not `format.name_key`, so
    /// built-ins are mapped to their literal `fl!()` call by hand; custom
    /// papers use their raw user-typed name as-is.
    fn label(&self) -> String {
        match self {
            Self::Builtin(f) => match f.name_key {
                "paper-a3" => fl!("paper-a3"),
                "paper-a4" => fl!("paper-a4"),
                "paper-us-letter" => fl!("paper-us-letter"),
                "paper-us-legal" => fl!("paper-us-legal"),
                other => other.to_string(),
            },
            Self::Custom(f) => f.name.clone(),
        }
    }
}

/// Matches scantpaper's `PAPER_TOLERANCE` (`dialog/scan.py`) — millimeters
/// of slack allowed when checking whether a device's scan-area bounds can
/// fit a given paper size, absorbing rounding in the device's reported
/// range.
const PAPER_TOLERANCE_MM: f64 = 1.0;

/// Fallback scan resolution when no device/resolution is selected yet, and
/// the preferred entry in `capabilities.resolutions` when picking a
/// default on device connect — matches scantpaper's own default.
const DEFAULT_DPI: i32 = 300;

/// Size for the small toolbar icon buttons (move-page/rotate/delete/zoom)
/// — 22 bumped 10% per explicit user direction, for better legibility.
const ICON_SIZE: u16 = 24;

/// Fallback OCR language (ISO 639-2, tesseract's own code) when no
/// language is selected yet, and the preferred entry in `ocr_languages`
/// when picking a default on startup.
const DEFAULT_OCR_LANGUAGE: &str = "eng";

/// Which entry in a freshly (re)loaded `ocr_languages` list should be
/// selected by default: `DEFAULT_OCR_LANGUAGE` if installed, otherwise the
/// first available language, or none at all if the list is empty.
fn default_ocr_language_index(languages: &[String]) -> Option<usize> {
    languages
        .iter()
        .position(|lang| lang == DEFAULT_OCR_LANGUAGE)
        .or(if languages.is_empty() { None } else { Some(0) })
}

/// The `tesseract`/`ocrmypdf` `-l`/`--language` value for a set of selected
/// `languages` indices — both accept `+`-joined multi-language codes (e.g.
/// `eng+deu`, confirmed by running each directly against `ocr-sample.png`),
/// so this sorts the selected indices (giving a deterministic,
/// `languages`-list-ordered join) and joins their codes. `None` when
/// nothing is selected or resolves to a valid language, matching the old
/// single-`Option<usize>` field's behavior.
fn join_ocr_languages(languages: &[String], selected: &HashSet<usize>) -> Option<String> {
    let mut indices: Vec<usize> = selected.iter().copied().collect();
    indices.sort_unstable();
    let codes: Vec<&str> = indices
        .into_iter()
        .filter_map(|index| languages.get(index).map(String::as_str))
        .collect();
    (!codes.is_empty()).then(|| codes.join("+"))
}

/// Indices of the odd-numbered pages in a `page_count`-page document,
/// 1-based — matching scantpaper's own `select_odd_even` (page 1, index
/// 0, is odd). See `Message::SelectOddPages`.
fn odd_page_indices(page_count: usize) -> HashSet<usize> {
    (0..page_count)
        .filter(|index| (index + 1) % 2 == 1)
        .collect()
}

/// The even-numbered counterpart to [`odd_page_indices`].
fn even_page_indices(page_count: usize) -> HashSet<usize> {
    (0..page_count)
        .filter(|index| (index + 1) % 2 == 0)
        .collect()
}

/// Every index in `0..page_count` not currently in `selected` — the
/// bulk-selection "Invert" helper (`Message::InvertSelection`).
fn inverted_selection(page_count: usize, selected: &HashSet<usize>) -> HashSet<usize> {
    (0..page_count)
        .filter(|index| !selected.contains(index))
        .collect()
}

/// The `PAPER_FORMATS` + `custom_papers` entries that fit within
/// `bounds` — matching scantpaper's `scanner/options.py`'s
/// `supports_paper` (the no-`page-height`/`page-width` branch — see
/// `sane::geometry_bounds_mm`'s doc comment for why scanrpaper only reads
/// the four primitive geometry options, not those two redundant
/// convenience ones), generalized to also check a nonzero `left_mm`/
/// `top_mm` offset fits within `bounds`' top-left range (built-ins are
/// always `0, 0`, so this is a no-op for them). Returns empty if `bounds`
/// is `None` (device doesn't expose millimeter geometry at all).
fn supported_paper_formats_for(
    bounds: Option<GeometryBoundsMm>,
    custom_papers: &[CustomPaper],
) -> Vec<PaperFormatRef<'_>> {
    let Some(bounds) = bounds else {
        return Vec::new();
    };
    PAPER_FORMATS
        .iter()
        .map(PaperFormatRef::Builtin)
        .chain(custom_papers.iter().map(PaperFormatRef::Custom))
        .filter(|format| {
            bounds.min_tl_x <= format.left_mm() + PAPER_TOLERANCE_MM
                && bounds.min_tl_y <= format.top_mm() + PAPER_TOLERANCE_MM
                && bounds.max_br_x + PAPER_TOLERANCE_MM >= format.left_mm() + format.width_mm()
                && bounds.max_br_y + PAPER_TOLERANCE_MM >= format.top_mm() + format.height_mm()
        })
        .collect()
}

/// Resolves the paper-size dropdown's selected index (`0` = "Manual",
/// `i > 0` = the `i`-th entry of `supported_paper_formats_for(bounds,
/// custom_papers)`) into the `PaperGeometry` a scan should request —
/// `None` for "Manual" or an out-of-range index (e.g. stale after a
/// device switch shrank the supported list).
fn paper_geometry_for(
    selected: usize,
    bounds: Option<GeometryBoundsMm>,
    custom_papers: &[CustomPaper],
) -> Option<PaperGeometry> {
    let format = selected.checked_sub(1).and_then(|i| {
        supported_paper_formats_for(bounds, custom_papers)
            .into_iter()
            .nth(i)
    })?;
    Some(PaperGeometry {
        left_mm: format.left_mm(),
        top_mm: format.top_mm(),
        width_mm: format.width_mm(),
        height_mm: format.height_mm(),
    })
}

/// Canonical ordering for the TIFF-compression dropdown — both the display
/// labels and the index<->`TiffCompression` mapping are derived from this
/// single array (`.position()`/`.get()`), rather than two hand-written,
/// independently-maintained `match`es that could silently drift apart.
const TIFF_COMPRESSIONS: [export::TiffCompression; 3] = [
    export::TiffCompression::None,
    export::TiffCompression::Lzw,
    export::TiffCompression::Deflate,
];

/// `fl!()` requires a string literal, not a variable, so this maps each
/// `TiffCompression` variant to its literal `fl!()` call by hand — same
/// constraint as `PaperFormatRef::label`.
fn tiff_compression_label(compression: export::TiffCompression) -> String {
    match compression {
        export::TiffCompression::None => fl!("tiff-compression-none"),
        export::TiffCompression::Lzw => fl!("tiff-compression-lzw"),
        export::TiffCompression::Deflate => fl!("tiff-compression-deflate"),
    }
}

/// The top-level error type for anything that crosses a `Message` boundary
/// (every `*Finished` message carries `Result<T, AppError>`, uniformly —
/// even where a single subsystem call is the only possible failure, so
/// that a `spawn_blocking` panic, which can happen at any of these call
/// sites and isn't attributable to any one subsystem, has one consistent
/// place to land rather than needing its own variant duplicated into
/// `SaneError`/`UnpaperError`/`ExportError`). Every non-`Arc`-wrapped leaf
/// underneath here (`image::ImageError`, `std::io::Error`,
/// `tiff::TiffError`, `libsane::Error`, ...) isn't `Clone`, and
/// `cosmic::Application::Message` must be — wrapping each subsystem error
/// in `Arc` (rather than deriving `Clone` on the subsystem error enums
/// themselves) is what makes that work without giving up structure: a
/// caller can still match `AppError::Sane(err)` and inspect `*err`.
#[derive(Debug, Clone, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Sane(Arc<SaneError>),
    #[error("{0}")]
    Unpaper(Arc<UnpaperError>),
    #[error("{0}")]
    Export(Arc<export::ExportError>),
    #[error("{0}")]
    Djvu(Arc<djvu::DjvuError>),
    #[error("{0}")]
    Ocr(Arc<ocr::OcrError>),
    #[error("{0}")]
    Io(Arc<std::io::Error>),
    #[error("page {page} could not be loaded: {source}")]
    PageLoadFailed {
        page: usize,
        source: Arc<std::io::Error>,
    },
    #[error("background task panicked: {0}")]
    TaskPanicked(String),
}

/// Which sub-step of a multi-page PDF/DjVu export `Message::ExportProgress`
/// reports on — see `export_with_optional_ocr`/`export_djvu_with_optional_ocr`.
/// Only steps with a real per-page signal get a variant here (writing
/// pages, OCR); the single-subprocess-call `qpdf` encrypt step has none
/// and isn't represented — its status text is left as whatever the
/// previous phase last set, matching `gaps.md` #1's own framing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExportPhase {
    WritingPages,
    RunningOcr,
    /// `export::encrypt_pdf`'s single `qpdf` subprocess call has no
    /// progress hook of any kind (`gaps.md` #1) — this phase carries no
    /// meaningful fraction, just an indeterminate "Encrypting…" label so
    /// the status text doesn't sit on stale text from whichever phase ran
    /// before it while `qpdf` runs (typically sub-second, but still a
    /// real gap when it isn't).
    Encrypting,
}

/// Loads every page's fully-processed image (rotation/crop/adjustments
/// applied) from `document`, for export. Unlike thumbnail refreshing (a
/// soft, purely visual degradation if one thumbnail can't be built), a
/// failed page here must not be silently skipped: every export format
/// (PDF/DjVu/images/TIFF/text) would otherwise produce a document that's
/// silently missing that page, with no indication anything went wrong —
/// the exact "lost a scan" failure mode this project treats as
/// unacceptable (see `CLAUDE.md`). Fails the whole export instead, naming
/// the page that couldn't be loaded. A free function (not an `AppModel`
/// method) so it's unit-testable without constructing a full `AppModel`.
fn load_all_pages(document: &Document) -> Result<Vec<DynamicImage>, AppError> {
    (0..document.pages().len())
        .map(|index| {
            document
                .load_page_image(index)
                .map_err(|source| AppError::PageLoadFailed {
                    page: index + 1,
                    source: Arc::new(source),
                })
        })
        .collect()
}

/// The application model stores app-specific state used to describe its interface and
/// drive its logic.
pub struct AppModel {
    /// Application state which is managed by the COSMIC runtime.
    core: cosmic::Core,
    /// Display a context drawer with the designated page if defined.
    context_page: ContextPage,
    /// The about page for this app.
    about: About,
    /// Handle to the in-memory ring buffer `logging::init()` set up before
    /// this app started — read by the "Debug log" context page.
    debug_log: crate::logging::DebugLog,
    /// Key bindings for the application's menu bar.
    key_binds: HashMap<menu::KeyBind, MenuAction>,
    /// Configuration data that persists between application runs.
    config: Config,
    /// Handle used to write `config` back to disk (`config` itself is just
    /// data — `CosmicConfigEntry::write_entry` needs this separately-held
    /// I/O context). `None` if `cosmic_config::Config::new` failed (e.g. no
    /// writable config directory); profile save/delete becomes a no-op
    /// rather than a crash in that case.
    config_handler: Option<cosmic_config::Config>,
    /// Name typed into the "save profile" field, not yet saved.
    profile_name_input: String,
    /// Index into `config.profiles` of the profile shown in the dropdown.
    selected_profile: Option<usize>,
    /// Mode/resolution a profile asked for, applied once `CapabilitiesLoaded`
    /// for the matching device lands (profile selection triggers a device
    /// switch, which is async — see `Message::SelectProfile`).
    pending_profile_settings: Option<(String, i32)>,
    /// Where new session directories are created (see `Document::new`).
    sessions_base_dir: PathBuf,
    /// The process's single SANE session — see ADR 0004 for why this must
    /// not be created fresh per operation.
    sane_context: Arc<SaneContext>,
    /// SANE devices discovered by the last refresh.
    devices: Vec<DeviceInfo>,
    /// Index into `devices` of the currently selected scanner.
    selected_device: Option<usize>,
    /// Whether the start view (scanner/session picker) is showing instead
    /// of the workspace. True on launch; dismissed by choosing a device,
    /// resuming a session, or the auto-skip rule in `DevicesLoaded`
    /// (exactly one device and nothing resumable). Deliberately a stage
    /// in this one window, not a second window, and never re-entered
    /// during a run: an unplugged scanner keeps the workspace showing the
    /// stale device name (as before this field existed), and switching
    /// devices happens in the Scanner card.
    setup_view: bool,
    /// Mode/resolution values the selected device actually supports.
    capabilities: ScanCapabilities,
    selected_mode: Option<usize>,
    selected_resolution: Option<usize>,
    /// Index into the paper-size dropdown (`0` = "Manual", the default —
    /// resets the device's scan area to its full bounds; `i > 0` picks the
    /// `i`-th entry of `PAPER_FORMATS` + `config.custom_papers` that fits
    /// `capabilities.geometry_bounds_mm`, see `paper_geometry_for`/
    /// `supported_paper_formats`). The dropdown itself is only shown when
    /// at least one entry fits the selected device's bounds — a device
    /// exposing millimeter geometry too small for any of them (or none at
    /// all) never shows a dropdown with only "Manual" in it.
    selected_paper_size: usize,
    /// Draft rows for the paper-size editor dialog (`Message::
    /// EditPaperSizes` opens it, seeded from `config.custom_papers`;
    /// `Message::ApplyPaperSizes`/`CancelPaperSizes` closes it, applying or
    /// discarding the draft). `None` when the editor isn't open — doubles
    /// as the `dialog()` visibility flag, same pattern as
    /// `confirm_new_session`.
    editing_paper_sizes: Option<Vec<CustomPaper>>,
    /// Whether a device listing, capability query, scan, or export is in flight.
    busy: bool,
    /// Running `0.0..=1.0` fraction of the in-flight scan, if any — drives
    /// the "Scanning… NN%" status text. `None` outside of `StartScan`.
    scan_progress: Option<f32>,
    /// Human-readable status line.
    status: String,
    /// The current multi-page scan session.
    document: Document,
    /// Index into `document.pages()` of the page shown in the main preview
    /// and acted on by the per-page tools (crop/adjust/split/rotate) —
    /// "the active page." Distinct from `selected_pages` below: clicking a
    /// thumbnail's image sets this without touching the bulk selection, so
    /// bulk operations (delete-selected, select-odd/even/invert) never
    /// interfere with which page the tools panel is showing.
    selected_page: Option<usize>,
    /// Indices checked for a bulk operation (currently just delete) via
    /// each thumbnail's own checkbox, or the select-all/none/invert/odd/
    /// even helpers. No ctrl/shift-click chording — iced's click events
    /// don't expose modifier state to a `widget::button::on_press` closure
    /// without extra plumbing, so a per-thumbnail checkbox is the simpler,
    /// equally-discoverable alternative for this first pass (see
    /// `gaps.md` #9).
    selected_pages: HashSet<usize>,
    /// Cached small previews, one per page, kept in sync with `document`.
    /// Reflects the full pipeline (rotation + crop + adjustments). Starts
    /// as loading placeholders and fills in incrementally as
    /// `Message::ThumbnailReady` arrives from the background decode task
    /// — see `refresh_thumbnails`.
    thumbnails: Vec<widget::image::Handle>,
    /// Bumped by `invalidate_thumbnails` every time `thumbnails` is reset
    /// (a fresh `refresh_thumbnails` call, or a document swap that clears
    /// it outright). Tags each in-flight decode task and its
    /// `ThumbnailReady` messages, so results from a superseded refresh —
    /// e.g. the user deletes a page, or swaps documents, while the
    /// previous refresh is still decoding — land nowhere instead of
    /// overwriting a newer, differently-indexed thumbnail list.
    thumbnail_generation: u64,
    /// Tags each in-flight background blank/dark-page statistics scan
    /// (`Message::SelectBlankPages`/`SelectDarkPages`, via
    /// `spawn_page_selection_scan`). Bumped both when a new scan starts
    /// (cancelling a previous still-running one) and by
    /// `invalidate_thumbnails` (any document mutation can change which
    /// pages match, or shift/remove indices a scan already committed to
    /// computing against) — either way, a scan whose generation no
    /// longer matches has its whole result discarded rather than
    /// partially applied, so `selected_pages` is never left holding a
    /// selection computed against a document that no longer exists in
    /// that shape.
    selection_generation: u64,
    /// Cached preview of `selected_page` with only rotation applied — the
    /// crop/adjustment editing view shows the whole page (with a crop
    /// overlay rectangle), not the already-cropped result.
    preview: Option<widget::image::Handle>,
    /// Pixel dimensions of `preview`, for scaling the crop overlay and
    /// clamping crop inputs.
    preview_size: Option<(u32, u32)>,
    /// Explicit preview zoom factor (1.0 = 100%/native pixels). `None`
    /// means "fit the page to the preview pane" (`fit_scale`), the
    /// default — matches scantpaper's zoom-to-fit-by-default behavior.
    zoom: Option<f32>,
    /// The scale the last "Fit" layout actually used. Written from the
    /// preview's `widget::responsive` closure — the only place the pane's
    /// real size is known — so Zoom In/Out starting from Fit step from the
    /// scale on screen. A `Cell` because layout only has `&self`.
    last_fit_scale: std::cell::Cell<f32>,
    /// Non-empty session directories found under `sessions_base_dir` at
    /// startup, other than the fresh one just created for this launch —
    /// see `document::find_resumable_sessions`. Most-recent first.
    resumable_sessions: Vec<PathBuf>,
    /// Index into `resumable_sessions` selected in the "resume session"
    /// dropdown.
    selected_resumable_session: Option<usize>,
    /// Whether the `unpaper` binary was found on `$PATH` at startup.
    unpaper_available: bool,
    /// Pending options for the next "Clean up" run, persists across pages.
    unpaper_options: UnpaperOptions,
    show_unpaper_panel: bool,
    /// Whether the crop/adjustments tool sections in the right sidebar are
    /// expanded — same collapsed-by-default pattern as `show_unpaper_panel`,
    /// applied to the other two per-page tool panels once the sidebar
    /// switched from always-showing everything to one button per tool.
    show_crop_panel: bool,
    show_adjustments_panel: bool,
    show_split_panel: bool,
    /// Typed-but-uncommitted text per `numeric_field` — while a draft
    /// exists the field's text input shows it; `CommitNumericField`
    /// parses/clamps/applies and removes it. Unparseable input just
    /// drops the draft, reverting the display to the current value.
    numeric_drafts: NumericDrafts,
    /// In-progress crop drag on the preview overlay — `Some` only while
    /// the button is held with the crop panel open; `CropDragReleased`
    /// commits the rect (above a minimum size) through `SetCrop`.
    crop_drag: Option<CropDrag>,
    /// Whether the left sidebar's bulk-selection panel (All/None/Invert/
    /// Odd/Even/Blank/Dark + thresholds) is expanded — same collapsed-by-
    /// default pattern as the right sidebar's per-page tool panels,
    /// applied here once the row stopped fitting the sidebar at a glance
    /// (per explicit user feedback: "don't know where to put them").
    show_select_panel: bool,
    split_direction: SplitDirection,
    /// `None` until the user (or a direction change) sets an explicit
    /// value — the panel then falls back to the current axis length / 2,
    /// matching scantpaper's own `split_dialog` default.
    split_position: Option<u32>,
    /// Whether `ocrmypdf` was found on `$PATH` at startup.
    ocr_available: bool,
    /// Installed tesseract language codes (`ocr::list_languages`).
    ocr_languages: Vec<String>,
    /// Indices into `ocr_languages` currently selected — tesseract and
    /// ocrmypdf both accept multiple languages joined with `+` (e.g.
    /// `eng+deu`, confirmed against both invocations directly), so this is
    /// a set rather than the single `Option<usize>` it used to be. See
    /// `selected_ocr_language_string`.
    selected_ocr_languages: HashSet<usize>,
    ocr_enabled: bool,
    /// Whether the per-page text-layer editor (`gaps.md` #10) is expanded
    /// — same collapsed-by-default pattern as the other per-page tool
    /// panels.
    show_text_layer_panel: bool,
    /// Whether the djvulibre tools were found on `$PATH` at startup.
    djvu_available: bool,
    /// Whether `qpdf` was found on `$PATH` at startup.
    qpdf_available: bool,
    /// PDF encrypt password — session-only, deliberately never persisted to
    /// `Config`/disk, unlike `Config::pdf_encrypt_enabled`.
    pdf_encrypt_password: String,
    /// Which per-format export-settings modal (`dialog()`) is currently
    /// open, if any.
    export_dialog: Option<ExportDialogKind>,
    /// Human-readable names of optional external tools not found at
    /// startup (`unpaper`, `ocrmypdf`, `djvulibre`) — drives a small
    /// warning banner explaining why the corresponding UI is greyed out,
    /// rather than leaving the user to guess. Mirrors scantpaper's
    /// dependency-check pattern (`session_mixins.py`'s `_check_dependencies`),
    /// but doesn't add any new detection: it just surfaces the
    /// `*_available` checks each feature already gates itself on.
    missing_dependencies: Vec<String>,
    /// Set by `Message::NewSession` when the current session has pages,
    /// instead of clearing it immediately — drives a confirmation dialog
    /// (`dialog()`) so an accidental click can't discard scanned pages.
    confirm_new_session: bool,
    /// Set by `Message::DeleteResumableSession` instead of deleting
    /// immediately — same confirmation-dialog pattern as
    /// `confirm_new_session`, since this permanently removes a session's
    /// scanned pages from disk rather than just leaving them unreferenced.
    confirm_delete_session: bool,
    /// Set by `Message::ResumeSession` when the current session has pages:
    /// the same "are you leaving these pages?" question `NewSession` asks.
    confirm_resume_session: bool,
    /// Set by `Message::AskDeletePages`; drives the delete-pages dialog.
    confirm_delete_pages: Option<PageDeleteTarget>,
}

/// Identifies one typeable numeric field — the key for its in-flight
/// draft text (`AppModel::numeric_drafts`) and the dispatch tag for
/// committing it (`Message::CommitNumericField`). One variant per
/// `numeric_field` call site; the two dialogs (paper-size editor,
/// export) keep their plain spin_buttons for now.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum NumericField {
    CropX,
    CropY,
    CropWidth,
    CropHeight,
    SplitPosition,
    Brightness,
    Contrast,
    UnsharpenSigma,
    UnsharpenThreshold,
    ThresholdCutoff,
    BlankThreshold,
    DarkThreshold,
    UnpaperMarginV,
    UnpaperMarginH,
    UnpaperWhiteThreshold,
    UnpaperBlackThreshold,
}

/// Typed-but-uncommitted text per `numeric_field`, keyed by field.
pub type NumericDrafts = HashMap<NumericField, String>;

/// An in-progress crop drag on the preview overlay. `Pressed` between
/// mousedown and the first move carries no anchor yet (iced's
/// `mouse_area::on_press` is position-less — the anchor arrives with the
/// first `on_move`); `Dragging` holds the anchor and the live rect, both
/// in image-space pixels.
#[derive(Clone, Copy, Debug)]
pub enum CropDrag {
    Pressed,
    Dragging { anchor: (u32, u32), rect: CropRect },
}

/// Messages emitted by the application and its widgets.
#[derive(Debug, Clone)]
pub enum Message {
    Surface(cosmic::surface::Action<Message>),
    LaunchUrl(String),
    ToggleContextPage(ContextPage),
    UpdateConfig(Config),
    RefreshDevices,
    DevicesLoaded(Result<Vec<DeviceInfo>, AppError>),
    OcrLanguagesLoaded(Result<Vec<String>, AppError>),
    SelectDevice(usize),
    CapabilitiesLoaded(Result<ScanCapabilities, AppError>),
    SelectMode(usize),
    SelectResolution(usize),
    SelectPaperSize(usize),
    EditPaperSizes,
    AddCustomPaperSize,
    RemoveCustomPaperSize(usize),
    SetCustomPaperName(usize, String),
    SetCustomPaperWidth(usize, u32),
    SetCustomPaperHeight(usize, u32),
    SetCustomPaperLeft(usize, u32),
    SetCustomPaperTop(usize, u32),
    ApplyPaperSizes,
    CancelPaperSizes,
    StartScan,
    ScanProgress(f32),
    ScanFinished(Result<ScanOutcome, AppError>),
    SelectPage(usize),
    /// One page's background-decoded thumbnail, tagged with the
    /// generation it was decoded for — see `AppModel::thumbnail_generation`.
    ThumbnailReady {
        generation: u64,
        index: usize,
        handle: widget::image::Handle,
    },
    RotatePage {
        clockwise: bool,
    },
    DeletePage,
    MovePageUp,
    MovePageDown,
    NewSession,
    ConfirmNewSession,
    CancelNewSession,
    ExportPdf,
    ExportPathChosen(Option<f32>, Option<String>, Option<PathBuf>),
    ExportProgress(ExportPhase, f32),
    ExportFinished(Result<PathBuf, AppError>),
    SetCrop(CropRect),
    ClearCrop,
    SetAdjustments(Adjustments),
    ToggleUnpaperPanel,
    ToggleCropPanel,
    ToggleAdjustmentsPanel,
    ToggleSplitPanel,
    ToggleSelectPanel,
    SetSplitDirection(SplitDirection),
    SetSplitPosition(u32),
    SplitPage,
    ToggleSelectPage(usize),
    SelectAllPages,
    SelectNoPages,
    InvertSelection,
    SelectOddPages,
    SelectEvenPages,
    SelectBlankPages,
    SelectDarkPages,
    /// The full result of a background blank/dark-page scan, tagged with
    /// the generation it was computed for — see
    /// `AppModel::selection_generation`.
    PageSelectionScanFinished {
        generation: u64,
        matched: HashSet<usize>,
    },
    SetBlankThreshold(f32),
    SetDarkThreshold(f32),
    DeleteSelectedPages,
    /// Asks before deleting: the toolbar's trash icon and Delete Selected
    /// send this, and the dialog's confirm sends `DeletePage` or
    /// `DeleteSelectedPages`. There is no undo (gaps.md #4).
    AskDeletePages(PageDeleteTarget),
    CancelDeletePages,
    ToggleTextLayerPanel,
    RunPageOcr,
    PageOcrFinished(Result<Vec<TextWord>, AppError>),
    SetTextWord(usize, String),
    ClearTextLayer,
    SetUnpaperOptions(UnpaperOptions),
    RunUnpaper,
    UnpaperFinished(Result<DynamicImage, AppError>),
    SetOcrEnabled(bool),
    ToggleOcrLanguage(usize),
    ExportDjvu,
    ExportDjvuPathChosen(Option<PathBuf>),
    ExportDjvuFinished(Result<PathBuf, AppError>),
    ExportImages(ImageExportFormat),
    ExportImagesPathChosen(ImageExportFormat, Option<PathBuf>),
    ExportImagesFinished(Result<Vec<PathBuf>, AppError>),
    ExportTiff,
    ExportTiffPathChosen(export::TiffCompression, Option<PathBuf>),
    ExportTiffFinished(Result<PathBuf, AppError>),
    ExportText,
    ExportTextPathChosen(Option<PathBuf>),
    ExportTextFinished(Result<PathBuf, AppError>),
    SetProfileNameInput(String),
    SaveProfile,
    SelectProfile(usize),
    DeleteProfile,
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ZoomActualSize,
    SetJpegQuality(u8),
    SetTiffCompression(export::TiffCompression),
    SetViewAfterExport(bool),
    SetFilenameTemplate(String),
    SelectResumableSession(usize),
    /// Typed text in a `numeric_field` (`SetCrop`-style steppers stay
    /// alongside; this is the text-entry half). Stored as a draft until
    /// submit — see `NumericDrafts`.
    SetNumericDraft(NumericField, String),
    /// Enter pressed in a `numeric_field`: parse the draft, clamp it into
    /// the field's range, apply it through the same message the steppers
    /// use, and drop the draft. Unparseable input just drops the draft
    /// (the field reverts to the current value).
    CommitNumericField(NumericField),
    /// Crop drag on the preview overlay, only live while the crop panel
    /// is open: press (position-less — iced's `mouse_area` gives none),
    /// move in image-space pixels, release (commits via `SetCrop`).
    CropDragPressed,
    CropDragMoved(u32, u32),
    CropDragReleased,
    /// One-click resume from the start view: selects the session, then
    /// runs `ResumeSession` — the workspace's two-step (pick in the
    /// dropdown, then press Resume) collapsed to the row's own button.
    ResumeSessionAt(usize),
    /// Same collapse for the start view's per-row delete: selects the
    /// session, then runs `DeleteResumableSession` (which still asks for
    /// confirmation before touching disk).
    DeleteSessionAt(usize),
    ResumeSession,
    /// Resumes the selected session after the user confirmed leaving a
    /// current session that has pages (`confirm_resume_session`).
    ConfirmResumeSession,
    CancelResumeSession,
    DeleteResumableSession,
    ConfirmDeleteResumableSession,
    CancelDeleteResumableSession,
    SetPdfDownsampleEnabled(bool),
    SetPdfDownsampleDpi(u32),
    SetPdfEncryptEnabled(bool),
    SetPdfEncryptPassword(String),
    OpenExportDialog(ExportDialogKind),
    CloseExportDialog,
    SetDocTitle(String),
    SetDocAuthor(String),
    SetDocSubject(String),
    SetDocKeywords(String),
}

/// Which per-format export-settings modal (`dialog()`) is open, if any —
/// set by the export-quick-row buttons, which no longer export directly
/// (see `Message::OpenExportDialog`). `Document` covers both PDF and DjVu:
/// they share the same metadata fields, so pressing either button opens
/// one modal with both "Export as PDF"/"Export as DjVu" actions rather
/// than duplicating the metadata inputs across two near-identical dialogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportDialogKind {
    Png,
    Jpeg,
    Tiff,
    Document,
    Text,
}

/// Create a COSMIC application from the app model
impl cosmic::Application for AppModel {
    /// The async executor that will be used to run your application's commands.
    type Executor = cosmic::executor::Default;

    /// Data that your application receives to its init method.
    type Flags = crate::logging::DebugLog;

    /// Messages which the application and its widgets will emit.
    type Message = Message;

    /// Unique identifier in RDNN (reverse domain name notation) format.
    const APP_ID: &'static str = "io.github.fsvm88.scanrpaper";

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    /// Initializes the application with any given flags and startup commands.
    fn init(
        core: cosmic::Core,
        debug_log: Self::Flags,
    ) -> (Self, Task<cosmic::Action<Self::Message>>) {
        // Create the about widget
        let about = About::default()
            .name(fl!("app-title"))
            .icon(widget::icon::from_svg_bytes(APP_ICON))
            .version(env!("CARGO_PKG_VERSION"))
            .links([(fl!("repository"), REPOSITORY)])
            .license(env!("CARGO_PKG_LICENSE"))
            // GPLv3 section 5(d)'s "Appropriate Legal Notices": copyright,
            // no warranty, and where the license is. Plus credit to the
            // projects whose design this follows.
            .license_url("https://www.gnu.org/licenses/gpl-3.0.html")
            .comments(format!(
                "{}\n\n{}",
                fl!("about-credits"),
                fl!("about-warranty")
            ))
            .copyright(fl!("about-copyright"));

        let sessions_base_dir = dirs::data_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("scanrpaper")
            .join("sessions");
        let document = Document::new(&sessions_base_dir).unwrap_or_else(|err| {
            tracing::error!(
                "failed to create session directory under {sessions_base_dir:?}: {err}"
            );
            std::process::exit(1);
        });
        tracing::info!("started session {:?}", document.session_dir());
        // Capped at startup: every launch that scans a page and quits
        // without exporting leaves a real resumable session behind
        // forever otherwise (see `cap_resumable_sessions`'s doc comment).
        let mut resumable_sessions =
            find_resumable_sessions(&sessions_base_dir, document.session_dir());
        cap_resumable_sessions(&mut resumable_sessions);
        let sane_context = Arc::new(SaneContext::new().unwrap_or_else(|err| {
            tracing::error!("failed to initialize SANE: {err}");
            std::process::exit(1);
        }));

        // Optional configuration file for an application. `config_handler`
        // is kept around (not just the loaded `config` data) so profile
        // save/delete can write back to it later.
        let config_handler = cosmic_config::Config::new(Self::APP_ID, Config::VERSION)
            .inspect_err(|err| {
                tracing::error!("settings unavailable, nothing will be saved this session: {err}");
            })
            .ok();
        let config = config_handler
            .as_ref()
            .map(|handler| match Config::get_entry(handler) {
                Ok(config) => config,
                Err((errors, config)) => {
                    // Unreadable keys fall back to their defaults; say which.
                    for err in &errors {
                        tracing::warn!("settings: using default for an unreadable entry: {err}");
                    }
                    config
                }
            })
            .unwrap_or_default();

        // Construct the app model with the runtime's core.
        let mut app = AppModel {
            core,
            context_page: ContextPage::default(),
            about,
            debug_log,
            key_binds: HashMap::new(),
            config,
            config_handler,
            profile_name_input: String::new(),
            selected_profile: None,
            pending_profile_settings: None,
            sessions_base_dir,
            sane_context,
            devices: Vec::new(),
            selected_device: None,
            setup_view: true,
            capabilities: ScanCapabilities::default(),
            selected_mode: None,
            selected_resolution: None,
            selected_paper_size: 0,
            editing_paper_sizes: None,
            busy: false,
            scan_progress: None,
            status: fl!("status-idle"),
            document,
            selected_page: None,
            selected_pages: HashSet::new(),
            thumbnails: Vec::new(),
            thumbnail_generation: 0,
            selection_generation: 0,
            preview: None,
            preview_size: None,
            zoom: None,
            last_fit_scale: std::cell::Cell::new(1.0),
            resumable_sessions,
            selected_resumable_session: None,
            unpaper_available: unpaper::is_available(),
            unpaper_options: UnpaperOptions::default(),
            show_unpaper_panel: false,
            show_split_panel: false,
            show_select_panel: false,
            split_direction: SplitDirection::Vertical,
            split_position: None,
            show_crop_panel: false,
            show_adjustments_panel: false,
            numeric_drafts: HashMap::new(),
            crop_drag: None,
            ocr_available: ocr::is_available(),
            ocr_languages: Vec::new(),
            selected_ocr_languages: HashSet::new(),
            ocr_enabled: false,
            show_text_layer_panel: false,
            djvu_available: djvu::is_available(),
            qpdf_available: export::qpdf_available(),
            pdf_encrypt_password: String::new(),
            export_dialog: None,
            missing_dependencies: Vec::new(),
            confirm_new_session: false,
            confirm_delete_session: false,
            confirm_resume_session: false,
            confirm_delete_pages: None,
        };
        if !app.unpaper_available {
            app.missing_dependencies.push("unpaper".to_string());
        }
        if !app.ocr_available {
            app.missing_dependencies
                .push("tesseract/ocrmypdf".to_string());
        }
        if !app.djvu_available {
            app.missing_dependencies.push("djvulibre".to_string());
        }
        if !app.qpdf_available {
            app.missing_dependencies.push("qpdf".to_string());
        }
        // Create a startup command that sets the window title.
        let title_command = app.update_title();
        let refresh_command = app.update(Message::RefreshDevices);
        // `tesseract --list-langs` is a subprocess call — shelling out
        // synchronously here (as an earlier version of this code did)
        // blocks the whole window from appearing until it returns, on top
        // of whatever else is holding up startup. Loaded the same
        // spawn_blocking-then-message way `RefreshDevices` already is,
        // rather than blocking `init` on it.
        let ocr_languages_command = if app.ocr_available {
            cosmic::task::future(async move {
                let result = match tokio::task::spawn_blocking(ocr::list_languages).await {
                    Ok(inner) => inner.map_err(|err| AppError::Ocr(Arc::new(err))),
                    Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                };
                Message::OcrLanguagesLoaded(result)
            })
        } else {
            Task::none()
        };

        (
            app,
            Task::batch([title_command, refresh_command, ocr_languages_command]),
        )
    }

    /// Elements to pack at the start of the header bar.
    fn header_start(&self) -> Vec<Element<'_, Self::Message>> {
        let menu_bar = menu::bar(vec![menu::Tree::with_children(
            menu::root(fl!("view")).apply(Element::from),
            menu::items(
                &self.key_binds,
                vec![
                    menu::Item::Button(fl!("about"), None, MenuAction::About),
                    menu::Item::Button(fl!("debug-log"), None, MenuAction::DebugLog),
                ],
            ),
        )])
        // Without these two, libcosmic draws the menu inside the window and
        // a click on an item only closes the menu: the item's message never
        // reaches `update` (seen hands-on, log #52). libcosmic's own
        // `responsive_menu_bar` always passes both.
        .on_surface_action(Message::Surface)
        .window_id_maybe(self.core.main_window_id());

        vec![menu_bar.into()]
    }

    /// Display a context drawer if the context page is requested.
    fn context_drawer(&self) -> Option<context_drawer::ContextDrawer<'_, Self::Message>> {
        if !self.core.window.show_context {
            return None;
        }

        Some(match self.context_page {
            ContextPage::About => context_drawer::about(
                &self.about,
                |url| Message::LaunchUrl(url.to_string()),
                Message::ToggleContextPage(ContextPage::About),
            ),
            ContextPage::DebugLog => context_drawer::context_drawer(
                widget::scrollable(
                    widget::text::monotext(self.debug_log.snapshot()).width(Length::Fill),
                )
                .height(Length::Fill),
                Message::ToggleContextPage(ContextPage::DebugLog),
            )
            .title(fl!("debug-log")),
        })
    }

    /// Display a confirmation dialog when `Message::NewSession` would
    /// discard the current session's pages, when
    /// `Message::DeleteResumableSession` would permanently remove a
    /// session's files from disk, or the paper-size editor
    /// (`Message::EditPaperSizes`) when it's open — mutually exclusive,
    /// each gated on its own model field.
    fn dialog(&self) -> Option<Element<'_, Self::Message>> {
        if self.confirm_new_session {
            return Some(
                widget::dialog()
                    .title(fl!("new-session-confirm-title"))
                    .body(fl!("new-session-confirm-body"))
                    .primary_action(
                        widget::button::destructive(fl!("new-session-confirm-discard"))
                            .on_press(Message::ConfirmNewSession),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::CancelNewSession),
                    )
                    .into(),
            );
        }

        if let Some(target) = self.confirm_delete_pages {
            let (count, confirm) = match target {
                PageDeleteTarget::Current => (1, Message::DeletePage),
                PageDeleteTarget::Selected => {
                    (self.selected_pages.len(), Message::DeleteSelectedPages)
                }
            };
            return Some(
                widget::dialog()
                    .title(fl!("delete-pages-confirm-title", count = count))
                    .body(fl!("delete-pages-confirm-body", count = count))
                    .primary_action(
                        widget::button::destructive(fl!("delete-pages-confirm-delete"))
                            .on_press(confirm),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel"))
                            .on_press(Message::CancelDeletePages),
                    )
                    .into(),
            );
        }

        if self.confirm_resume_session {
            return Some(
                widget::dialog()
                    .title(fl!("resume-session-confirm-title"))
                    .body(fl!("resume-session-confirm-body"))
                    .primary_action(
                        widget::button::suggested(fl!("resume-session-confirm-resume"))
                            .on_press(Message::ConfirmResumeSession),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel"))
                            .on_press(Message::CancelResumeSession),
                    )
                    .into(),
            );
        }

        if self.confirm_delete_session {
            let label = self
                .selected_resumable_session
                .and_then(|index| self.resumable_sessions.get(index))
                .map(|dir| Document::session_label(dir))
                .unwrap_or_default();
            return Some(
                widget::dialog()
                    .title(fl!("delete-session-confirm-title"))
                    .body(fl!("delete-session-confirm-body", session = label))
                    .primary_action(
                        widget::button::destructive(fl!("delete-session-confirm-delete"))
                            .on_press(Message::ConfirmDeleteResumableSession),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel"))
                            .on_press(Message::CancelDeleteResumableSession),
                    )
                    .into(),
            );
        }

        if let Some(kind) = self.export_dialog {
            return Some(self.export_dialog_view(kind));
        }

        let editing = self.editing_paper_sizes.as_ref()?;
        let space_s = cosmic::theme::spacing().space_s;

        let mut rows = widget::column::with_capacity(editing.len() + 1).spacing(space_s);
        for (index, paper) in editing.iter().enumerate() {
            rows = rows.push(
                widget::column::with_capacity(3)
                    .push(
                        widget::row::with_capacity(2)
                            .push(
                                widget::text_input(fl!("paper-name-placeholder"), &paper.name)
                                    .on_input(move |text| Message::SetCustomPaperName(index, text))
                                    .width(Length::Fill),
                            )
                            .push(
                                widget::button::destructive(fl!("paper-remove"))
                                    .on_press(Message::RemoveCustomPaperSize(index)),
                            )
                            .spacing(space_s)
                            .align_y(Alignment::Center),
                    )
                    .push(
                        widget::row::with_capacity(2)
                            .push(widget::spin_button(
                                paper.width_mm.round().to_string(),
                                fl!("paper-width"),
                                paper.width_mm.round() as u32,
                                1,
                                1,
                                2000,
                                move |value| Message::SetCustomPaperWidth(index, value),
                            ))
                            .push(widget::spin_button(
                                paper.height_mm.round().to_string(),
                                fl!("paper-height"),
                                paper.height_mm.round() as u32,
                                1,
                                1,
                                2000,
                                move |value| Message::SetCustomPaperHeight(index, value),
                            ))
                            .spacing(space_s),
                    )
                    .push(
                        widget::row::with_capacity(2)
                            .push(widget::spin_button(
                                paper.left_mm.round().to_string(),
                                fl!("paper-left"),
                                paper.left_mm.round() as u32,
                                1,
                                0,
                                2000,
                                move |value| Message::SetCustomPaperLeft(index, value),
                            ))
                            .push(widget::spin_button(
                                paper.top_mm.round().to_string(),
                                fl!("paper-top"),
                                paper.top_mm.round() as u32,
                                1,
                                0,
                                2000,
                                move |value| Message::SetCustomPaperTop(index, value),
                            ))
                            .spacing(space_s),
                    )
                    .spacing(space_s),
            );
        }
        rows = rows
            .push(widget::button::standard(fl!("paper-add")).on_press(Message::AddCustomPaperSize));

        Some(
            widget::dialog()
                .title(fl!("paper-editor-title"))
                .control(widget::scrollable(rows).height(Length::Fixed(300.0)))
                .primary_action(
                    widget::button::suggested(fl!("apply")).on_press(Message::ApplyPaperSizes),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::CancelPaperSizes),
                )
                .into(),
        )
    }

    /// Describes the interface based on the current state of the application model.
    fn view(&self) -> Element<'_, Self::Message> {
        if self.setup_view {
            return self.start_view();
        }
        let space_s = cosmic::theme::spacing().space_s;

        // Both the panes row and the outer column need an explicit
        // `Length::Fill`, not just their FillPortion/Fill children: a
        // Row/Column's own default width is Shrink, and without this the
        // whole `panes` row (and everything under it, including the right
        // sidebar) sized itself to content instead of the window — the
        // right sidebar looked pinned to a fixed width off to the side no
        // matter how wide the window got, even though its own
        // `Length::FillPortion(2)` was correct in isolation (confirmed via
        // an interactive screenshot).
        let panes = widget::row::with_capacity(3)
            .push(self.left_sidebar())
            .push(self.center_pane())
            .push(self.right_sidebar())
            .spacing(space_s)
            .width(Length::Fill)
            .height(Length::Fill);

        // A small margin around the whole window content — previously the
        // sidebars/panes touched the window's left/right/bottom edges
        // directly, with only the top bar having its own internal padding.
        widget::column::with_capacity(2)
            .push(self.top_bar())
            .push(panes)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(space_s)
            .into()
    }

    /// Register subscriptions for this application.
    fn subscription(&self) -> Subscription<Self::Message> {
        self.core()
            .watch_config::<Config>(Self::APP_ID)
            .map(|update| Message::UpdateConfig(update.config))
    }

    /// Handles messages emitted by the application and its widgets.
    fn update(&mut self, message: Self::Message) -> Task<cosmic::Action<Self::Message>> {
        match message {
            Message::ToggleContextPage(context_page) => {
                if self.context_page == context_page {
                    self.core.window.show_context = !self.core.window.show_context;
                } else {
                    self.context_page = context_page;
                    self.core.window.show_context = true;
                }
            }

            Message::UpdateConfig(config) => {
                self.config = config;
            }

            Message::LaunchUrl(url) => match open::that_detached(&url) {
                Ok(()) => {}
                Err(err) => {
                    tracing::error!("failed to open {url:?}: {err}");
                }
            },

            Message::RefreshDevices => {
                self.busy = true;
                self.status = fl!("status-listing");
                let sane_context = self.sane_context.clone();
                return cosmic::task::future(async move {
                    let result = match tokio::task::spawn_blocking(move || {
                        sane_context.list_devices()
                    })
                    .await
                    {
                        Ok(inner) => inner.map_err(|err| AppError::Sane(Arc::new(err))),
                        Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                    };
                    Message::DevicesLoaded(result)
                });
            }

            Message::DevicesLoaded(result) => {
                self.busy = false;
                match result {
                    Ok(devices) => {
                        // Start view's auto-skip rule: exactly one device
                        // and nothing resumable — there's nothing to ask,
                        // so go straight to the workspace with it
                        // selected. Otherwise leave `selected_device`
                        // unset so the start view asks: zero devices have
                        // nothing to select, several make the choice
                        // matter, and a lone device alongside resumable
                        // sessions means resuming may be the actual
                        // intent. (This used to reset to device 0 on
                        // every listing, even a manual refresh with a
                        // different device already chosen — keeping an
                        // existing selection is the friendlier read of
                        // the same refresh.)
                        if start_view_auto_skips(devices.len(), self.resumable_sessions.len()) {
                            self.selected_device = Some(0);
                            self.setup_view = false;
                        }
                        self.status = if devices.is_empty() {
                            fl!("no-devices")
                        } else {
                            fl!("status-idle")
                        };
                        self.devices = devices;
                        if let Some(index) = self.selected_device {
                            return self.update(Message::SelectDevice(index));
                        }
                    }
                    Err(err) => {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::OcrLanguagesLoaded(result) => {
                match result {
                    Ok(languages) => {
                        self.selected_ocr_languages =
                            default_ocr_language_index(&languages).into_iter().collect();
                        self.ocr_languages = languages;
                    }
                    Err(_) => {
                        // Non-fatal: OCR export just has no language to pick
                        // from until the next successful refresh — same
                        // "degrade the feature, don't derail the whole
                        // startup" treatment `DevicesLoaded`'s error arm
                        // gives a failed device listing.
                        self.ocr_languages = Vec::new();
                        self.selected_ocr_languages = HashSet::new();
                    }
                }
            }

            Message::SelectDevice(index) => {
                self.selected_device = Some(index);
                self.setup_view = false;
                self.capabilities = ScanCapabilities::default();
                self.selected_mode = None;
                self.selected_resolution = None;
                self.selected_paper_size = 0;
                let Some(device) = self.devices.get(index) else {
                    return Task::none();
                };
                let device_name = device.name.clone();
                self.busy = true;
                let sane_context = self.sane_context.clone();
                return cosmic::task::future(async move {
                    let result = match tokio::task::spawn_blocking(move || {
                        sane_context.describe_options(&device_name)
                    })
                    .await
                    {
                        Ok(inner) => inner.map_err(|err| AppError::Sane(Arc::new(err))),
                        Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                    };
                    Message::CapabilitiesLoaded(result)
                });
            }

            Message::CapabilitiesLoaded(result) => {
                self.busy = false;
                match result {
                    Ok(capabilities) => {
                        if let Some((mode, resolution)) = self.pending_profile_settings.take() {
                            self.selected_mode = capabilities.modes.iter().position(|m| *m == mode);
                            self.selected_resolution =
                                nearest_resolution(&capabilities.resolutions, resolution);
                        } else {
                            self.selected_mode =
                                capabilities.modes.iter().position(|m| m == "Color");
                            self.selected_resolution =
                                nearest_resolution(&capabilities.resolutions, DEFAULT_DPI);
                        }
                        if self.selected_mode.is_none() && !capabilities.modes.is_empty() {
                            self.selected_mode = Some(0);
                        }
                        self.capabilities = capabilities;
                    }
                    Err(err) => {
                        self.pending_profile_settings = None;
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::SelectMode(index) => {
                self.selected_mode = Some(index);
            }

            Message::SelectResolution(index) => {
                self.selected_resolution = Some(index);
            }

            Message::SelectPaperSize(index) => {
                self.selected_paper_size = index;
            }

            Message::EditPaperSizes => {
                self.editing_paper_sizes = Some(self.config.custom_papers.clone());
            }

            Message::AddCustomPaperSize => {
                if let Some(editing) = self.editing_paper_sizes.as_mut() {
                    let base_name = fl!("paper-default-name");
                    let mut name = base_name.clone();
                    let mut version = 2;
                    while editing.iter().any(|paper| paper.name == name) {
                        name = format!("{base_name} ({version})");
                        version += 1;
                    }
                    editing.push(CustomPaper {
                        name,
                        width_mm: 210.0,
                        height_mm: 297.0,
                        left_mm: 0.0,
                        top_mm: 0.0,
                    });
                }
            }

            Message::RemoveCustomPaperSize(index) => {
                if let Some(editing) = self.editing_paper_sizes.as_mut()
                    && index < editing.len()
                {
                    editing.remove(index);
                }
            }

            Message::SetCustomPaperName(index, name) => {
                if let Some(paper) = self
                    .editing_paper_sizes
                    .as_mut()
                    .and_then(|editing| editing.get_mut(index))
                {
                    paper.name = name;
                }
            }

            Message::SetCustomPaperWidth(index, value) => {
                if let Some(paper) = self
                    .editing_paper_sizes
                    .as_mut()
                    .and_then(|editing| editing.get_mut(index))
                {
                    paper.width_mm = f64::from(value);
                }
            }

            Message::SetCustomPaperHeight(index, value) => {
                if let Some(paper) = self
                    .editing_paper_sizes
                    .as_mut()
                    .and_then(|editing| editing.get_mut(index))
                {
                    paper.height_mm = f64::from(value);
                }
            }

            Message::SetCustomPaperLeft(index, value) => {
                if let Some(paper) = self
                    .editing_paper_sizes
                    .as_mut()
                    .and_then(|editing| editing.get_mut(index))
                {
                    paper.left_mm = f64::from(value);
                }
            }

            Message::SetCustomPaperTop(index, value) => {
                if let Some(paper) = self
                    .editing_paper_sizes
                    .as_mut()
                    .and_then(|editing| editing.get_mut(index))
                {
                    paper.top_mm = f64::from(value);
                }
            }

            Message::ApplyPaperSizes => {
                if let Some(editing) = self.editing_paper_sizes.take() {
                    self.config.custom_papers = editing;
                    self.persist_config();
                    // The supported-format list this index was chosen
                    // against may have just changed shape (sizes
                    // added/removed/resized) — reset to Manual rather than
                    // silently keeping a stale index pointed at a
                    // different paper size than the user picked.
                    self.selected_paper_size = 0;
                }
            }

            Message::CancelPaperSizes => {
                self.editing_paper_sizes = None;
            }

            Message::SetProfileNameInput(text) => {
                self.profile_name_input = text;
            }

            Message::SaveProfile => {
                let name = self.profile_name_input.trim().to_string();
                let device = self.selected_device.and_then(|i| self.devices.get(i));
                let mode = self
                    .selected_mode
                    .and_then(|i| self.capabilities.modes.get(i));
                let resolution = self
                    .selected_resolution
                    .and_then(|i| self.capabilities.resolutions.get(i));
                if !name.is_empty()
                    && let (Some(device), Some(mode), Some(resolution)) = (device, mode, resolution)
                {
                    let profile = ScanProfile {
                        name,
                        device_name: device.name.clone(),
                        mode: mode.clone(),
                        resolution: *resolution,
                    };
                    let index = match self
                        .config
                        .profiles
                        .iter()
                        .position(|p| p.name == profile.name)
                    {
                        Some(index) => {
                            if let Some(existing) = self.config.profiles.get_mut(index) {
                                *existing = profile;
                            }
                            index
                        }
                        None => {
                            self.config.profiles.push(profile);
                            self.config.profiles.len() - 1
                        }
                    };
                    // Show the profile just saved, instead of a dropdown with
                    // nothing selected (log #52). Its settings are the current
                    // ones, so there's nothing to apply.
                    self.selected_profile = Some(index);
                    self.persist_config();
                    self.profile_name_input.clear();
                }
            }

            Message::SelectProfile(index) => {
                self.selected_profile = Some(index);
                let Some(profile) = self.config.profiles.get(index) else {
                    return Task::none();
                };
                let Some(device_index) = self
                    .devices
                    .iter()
                    .position(|d| d.name == profile.device_name)
                else {
                    self.status = fl!("status-error", message = "profile-device-not-found");
                    return Task::none();
                };
                self.pending_profile_settings = Some((profile.mode.clone(), profile.resolution));
                return self.update(Message::SelectDevice(device_index));
            }

            Message::DeleteProfile => {
                if let Some(index) = self.selected_profile.take()
                    && index < self.config.profiles.len()
                {
                    self.config.profiles.remove(index);
                    self.persist_config();
                }
            }

            Message::ZoomIn => {
                self.zoom = Some((self.zoom_scale() * ZOOM_STEP).min(ZOOM_MAX));
            }
            Message::ZoomOut => {
                self.zoom = Some((self.zoom_scale() / ZOOM_STEP).max(ZOOM_MIN));
            }
            Message::ZoomFit => {
                self.zoom = None;
            }
            Message::ZoomActualSize => {
                self.zoom = Some(1.0);
            }
            Message::SetJpegQuality(quality) => {
                self.config.jpeg_quality = quality.clamp(1, 100);
                self.persist_config();
            }
            Message::SetTiffCompression(compression) => {
                self.config.tiff_compression = compression;
                self.persist_config();
            }
            Message::SetViewAfterExport(enabled) => {
                self.config.view_after_export = enabled;
                self.persist_config();
            }
            Message::SetFilenameTemplate(template) => {
                self.config.filename_template = template;
                self.persist_config();
            }
            Message::SetPdfDownsampleEnabled(enabled) => {
                self.config.pdf_downsample_enabled = enabled;
                self.persist_config();
            }
            Message::SetPdfDownsampleDpi(dpi) => {
                self.config.pdf_downsample_dpi = dpi.max(1);
                self.persist_config();
            }
            Message::SetPdfEncryptEnabled(enabled) => {
                self.config.pdf_encrypt_enabled = enabled;
                self.persist_config();
            }
            Message::SetPdfEncryptPassword(password) => {
                self.pdf_encrypt_password = password;
            }
            Message::OpenExportDialog(kind) => {
                self.export_dialog = Some(kind);
            }
            Message::CloseExportDialog => {
                self.export_dialog = None;
            }
            // No `persist_config()` here, deliberately — these fire on
            // every keystroke, and a synchronous full-config disk write
            // per character made the Title/Author/Subject/Keywords fields
            // noticeably laggy to type in (confirmed interactively: >300ms
            // per character). `record_metadata_history` already persists
            // once an export actually fires (see its doc comment) — these
            // setters piling on their own eager write on top of that
            // defeated the whole point of deferring it.
            Message::SetDocTitle(title) => {
                self.config.doc_title = title;
            }
            Message::SetDocAuthor(author) => {
                self.config.doc_author = author;
            }
            Message::SetDocSubject(subject) => {
                self.config.doc_subject = subject;
            }
            Message::SetDocKeywords(keywords) => {
                self.config.doc_keywords = keywords;
            }

            Message::StartScan => {
                let Some(request) = self.build_scan_request() else {
                    return Task::none();
                };

                self.busy = true;
                self.scan_progress = Some(0.0);
                self.status = fl!("status-scanning-progress", percent = 0);
                let sane_context = self.sane_context.clone();

                // Progress updates and the final result both flow through
                // one channel: `scan`'s `on_progress` callback pushes
                // `ScanProgress` from inside `spawn_blocking` as bytes
                // arrive, and once that closure returns (dropping its
                // sender) the stream is closed and chained onto awaiting
                // the `spawn_blocking` JoinHandle for the final
                // `ScanFinished` — same panic-safety as the plain
                // `.await.unwrap_or_else(...)` pattern used elsewhere,
                // just spread across a `Task::stream` instead of one
                // `Task::future`.
                let (tx, rx) = futures::channel::mpsc::unbounded();
                let handle = tokio::task::spawn_blocking(move || {
                    sane_context.scan(&request, move |fraction| {
                        let _ = tx.unbounded_send(Message::ScanProgress(fraction));
                    })
                });
                let finished = futures::stream::once(async move {
                    let result = match handle.await {
                        Ok(inner) => inner.map_err(|err| AppError::Sane(Arc::new(err))),
                        Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                    };
                    Message::ScanFinished(result)
                });
                return cosmic::task::stream(futures::stream::StreamExt::chain(rx, finished));
            }

            Message::ScanProgress(fraction) => {
                self.scan_progress = Some(fraction);
                self.status = fl!(
                    "status-scanning-progress",
                    percent = ((fraction * 100.0).round() as i32)
                );
            }

            Message::ScanFinished(result) => {
                self.busy = false;
                self.scan_progress = None;
                match result {
                    Ok(outcome) => return self.add_scanned_page(outcome),
                    Err(err) => {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::SelectPage(index) => {
                self.selected_page = Some(index);
                self.refresh_preview();
            }

            Message::ThumbnailReady {
                generation,
                index,
                handle,
            } => {
                apply_generational_update(
                    &mut self.thumbnails,
                    self.thumbnail_generation,
                    generation,
                    index,
                    handle,
                );
            }

            Message::RotatePage { clockwise } => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.rotate(index, clockwise) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    self.refresh_preview();
                    return self.refresh_thumbnails();
                }
            }

            Message::AskDeletePages(target) => {
                self.confirm_delete_pages = Some(target);
            }

            Message::CancelDeletePages => {
                self.confirm_delete_pages = None;
            }

            Message::DeletePage => {
                self.confirm_delete_pages = None;
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.remove(index) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    let page_count = self.document.pages().len();
                    self.selected_page = (page_count > 0).then(|| index.min(page_count - 1));
                    // Any single-page reorder invalidates the bulk
                    // selection's indices (see `selected_pages`'s doc
                    // comment) — cleared rather than re-indexed, to keep
                    // this simple for a first pass.
                    self.selected_pages.clear();
                    self.refresh_preview();
                    return self.refresh_thumbnails();
                }
            }

            Message::MovePageUp => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.move_up(index) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    self.selected_page = Some(index.saturating_sub(1));
                    self.selected_pages.clear();
                    self.refresh_preview();
                    return self.refresh_thumbnails();
                }
            }

            Message::MovePageDown => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.move_down(index) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    self.selected_page =
                        Some((index + 1).min(self.document.pages().len().saturating_sub(1)));
                    self.selected_pages.clear();
                    self.refresh_preview();
                    return self.refresh_thumbnails();
                }
            }

            Message::NewSession => {
                if self.document.pages().is_empty() {
                    return self.update(Message::ConfirmNewSession);
                }
                self.confirm_new_session = true;
            }

            Message::ConfirmNewSession => {
                self.confirm_new_session = false;
                match Document::new(&self.sessions_base_dir) {
                    Ok(document) => {
                        if !self.document.pages().is_empty() {
                            self.resumable_sessions
                                .insert(0, self.document.session_dir().to_path_buf());
                            cap_resumable_sessions(&mut self.resumable_sessions);
                        }
                        tracing::info!("started session {:?}", document.session_dir());
                        self.document = document;
                        self.selected_page = None;
                        self.selected_pages.clear();
                        self.invalidate_thumbnails();
                        self.preview = None;
                        self.preview_size = None;
                        self.status = fl!("status-idle");
                    }
                    Err(err) => {
                        tracing::error!("failed to start a new session: {err}");
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::CancelNewSession => {
                self.confirm_new_session = false;
            }

            Message::SelectResumableSession(index) => {
                self.selected_resumable_session = Some(index);
            }

            Message::ResumeSessionAt(index) => {
                self.selected_resumable_session = Some(index);
                return self.update(Message::ResumeSession);
            }

            Message::DeleteSessionAt(index) => {
                self.selected_resumable_session = Some(index);
                return self.update(Message::DeleteResumableSession);
            }

            Message::ResumeSession => {
                if self.selected_resumable_session.is_some() && !self.document.pages().is_empty() {
                    self.confirm_resume_session = true;
                    return Task::none();
                }
                return self.update(Message::ConfirmResumeSession);
            }

            Message::CancelResumeSession => {
                self.confirm_resume_session = false;
            }

            Message::ConfirmResumeSession => {
                self.confirm_resume_session = false;
                if let Some(session_dir) = self
                    .selected_resumable_session
                    .and_then(|index| self.resumable_sessions.get(index))
                    .cloned()
                {
                    match Document::load(session_dir.clone()) {
                        Ok(document) => {
                            tracing::info!("resumed session {session_dir:?}");
                            self.setup_view = false;
                            let previous = std::mem::replace(&mut self.document, document);
                            swap_resumable_session(
                                &mut self.resumable_sessions,
                                &session_dir,
                                (!previous.pages().is_empty())
                                    .then(|| previous.session_dir().to_path_buf()),
                            );
                            self.selected_resumable_session = None;
                            self.selected_page = Some(0);
                            self.selected_pages.clear();
                            self.refresh_preview();
                            self.status = fl!("status-idle");
                            return self.refresh_thumbnails();
                        }
                        Err(err) => {
                            tracing::error!("failed to resume session {session_dir:?}: {err}");
                            self.status = fl!("status-error", message = err.to_string());
                        }
                    }
                }
            }

            Message::DeleteResumableSession => {
                if self.selected_resumable_session.is_some() {
                    self.confirm_delete_session = true;
                }
            }

            Message::ConfirmDeleteResumableSession => {
                self.confirm_delete_session = false;
                if let Some(session_dir) = self
                    .selected_resumable_session
                    .and_then(|index| self.resumable_sessions.get(index))
                    .cloned()
                {
                    match crate::document::delete_session(&session_dir) {
                        Ok(()) => {
                            tracing::info!("deleted session {session_dir:?}");
                            self.resumable_sessions.retain(|dir| *dir != session_dir);
                            self.selected_resumable_session = None;
                            self.status = fl!("status-idle");
                        }
                        Err(err) => {
                            tracing::error!("failed to delete session {session_dir:?}: {err}");
                            self.status = fl!("status-error", message = err.to_string());
                        }
                    }
                }
            }

            Message::CancelDeleteResumableSession => {
                self.confirm_delete_session = false;
            }

            Message::ExportPdf => {
                self.export_dialog = None;
                self.record_metadata_history();
                self.busy = true;
                self.status = fl!("status-exporting");
                let file_name = self.document_file_name("pdf");
                let downsample_dpi = self
                    .config
                    .pdf_downsample_enabled
                    .then_some(self.config.pdf_downsample_dpi as f32);
                let encrypt_password = (self.qpdf_available
                    && self.config.pdf_encrypt_enabled
                    && !self.pdf_encrypt_password.is_empty())
                .then(|| self.pdf_encrypt_password.clone());
                return cosmic::task::future(async move {
                    let dialog = cosmic::dialog::file_chooser::save::Dialog::new()
                        .title(fl!("export-dialog-title", format = "PDF"))
                        .file_name(file_name);
                    let path = match dialog.save_file().await {
                        Ok(response) => response
                            .url()
                            .and_then(|url| url.to_file_path().ok())
                            .map(|path| with_default_extension(path, "pdf")),
                        Err(_) => None,
                    };
                    Message::ExportPathChosen(downsample_dpi, encrypt_password, path)
                });
            }

            Message::ExportPathChosen(downsample_dpi, encrypt_password, path) => {
                let Some(path) = path else {
                    self.busy = false;
                    self.status = fl!("status-idle");
                    return Task::none();
                };
                let pages = match self.load_all_pages() {
                    Ok(pages) => pages,
                    Err(err) => {
                        self.busy = false;
                        self.status = fl!("status-error", message = err.to_string());
                        return Task::none();
                    }
                };
                let dpi = self
                    .selected_resolution
                    .and_then(|index| self.capabilities.resolutions.get(index))
                    .copied()
                    .unwrap_or(DEFAULT_DPI) as f32;
                let ocr_language = (self.ocr_available && self.ocr_enabled)
                    .then(|| self.selected_ocr_language_string())
                    .flatten();
                let metadata = self.document_metadata();
                let stored_text_layers: Vec<Option<Vec<TextWord>>> = self
                    .document
                    .pages()
                    .iter()
                    .map(|page| page.text_layer.clone())
                    .collect();

                // Same progress-then-result channel shape as `StartScan`
                // (see its comment) — `export_with_optional_ocr`'s
                // `on_progress` pushes `ExportProgress` from inside
                // `spawn_blocking` as each phase advances.
                let (tx, rx) = futures::channel::mpsc::unbounded();
                let handle = tokio::task::spawn_blocking(move || {
                    let options = PdfExportOptions {
                        downsample_dpi,
                        metadata: &metadata,
                        ocr_language: ocr_language.as_deref(),
                        encrypt_password: encrypt_password.as_deref(),
                        stored_text_layers: &stored_text_layers,
                    };
                    export_with_optional_ocr(
                        &pages,
                        dpi,
                        &path,
                        &options,
                        &mut |phase, fraction| {
                            let _ = tx.unbounded_send(Message::ExportProgress(phase, fraction));
                        },
                    )
                });
                let finished = futures::stream::once(async move {
                    let result = match handle.await {
                        Ok(inner) => inner,
                        Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                    };
                    Message::ExportFinished(result)
                });
                return cosmic::task::stream(futures::stream::StreamExt::chain(rx, finished));
            }

            Message::ExportProgress(phase, fraction) => {
                let percent = (fraction * 100.0).round() as i32;
                self.status = match phase {
                    ExportPhase::WritingPages => {
                        fl!("status-export-writing-progress", percent = percent)
                    }
                    ExportPhase::RunningOcr => {
                        fl!("status-export-ocr-progress", percent = percent)
                    }
                    ExportPhase::Encrypting => fl!("status-export-encrypting"),
                };
            }

            Message::ExportFinished(result) => {
                self.busy = false;
                match result {
                    Ok(path) => {
                        self.status = fl!("status-exported", path = path.display().to_string());
                        self.open_after_export(&path);
                    }
                    Err(err) => {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::SetCrop(crop) => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.set_crop(index, Some(crop)) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    return self.refresh_thumbnails();
                }
            }

            Message::ClearCrop => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.set_crop(index, None) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    return self.refresh_thumbnails();
                }
            }

            Message::SetAdjustments(adjustments) => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.set_adjustments(index, adjustments) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    return self.refresh_thumbnails();
                }
            }

            Message::ToggleUnpaperPanel => {
                self.show_unpaper_panel = !self.show_unpaper_panel;
            }

            Message::ToggleCropPanel => {
                self.show_crop_panel = !self.show_crop_panel;
            }

            Message::ToggleAdjustmentsPanel => {
                self.show_adjustments_panel = !self.show_adjustments_panel;
            }

            Message::ToggleSplitPanel => {
                self.show_split_panel = !self.show_split_panel;
            }

            Message::ToggleSelectPanel => {
                self.show_select_panel = !self.show_select_panel;
            }

            Message::SetSplitDirection(direction) => {
                self.split_direction = direction;
                // Clamp any explicit position into the new axis's range
                // rather than resetting it — matches scantpaper's
                // `changed_split_direction`, which only changes the spin
                // button's range on a direction switch.
                if let (Some(position), Some(index)) = (self.split_position, self.selected_page)
                    && let Ok((width, height)) = self.document.rotated_dimensions(index)
                {
                    let max = match direction {
                        SplitDirection::Vertical => width,
                        SplitDirection::Horizontal => height,
                    };
                    self.split_position = Some(position.min(max.saturating_sub(1).max(1)));
                }
            }

            Message::SetSplitPosition(position) => {
                self.split_position = Some(position);
            }

            Message::SplitPage => {
                if let Some(index) = self.selected_page {
                    let position = self.split_position.unwrap_or_else(|| {
                        self.document
                            .rotated_dimensions(index)
                            .map(|(width, height)| match self.split_direction {
                                SplitDirection::Vertical => width / 2,
                                SplitDirection::Horizontal => height / 2,
                            })
                            .unwrap_or(0)
                    });
                    if let Err(err) =
                        self.document
                            .split_page(index, self.split_direction, position)
                    {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    self.split_position = None;
                    self.selected_pages.clear();
                    self.refresh_preview();
                    return self.refresh_thumbnails();
                }
            }

            Message::ToggleSelectPage(index) => {
                if !self.selected_pages.remove(&index) {
                    self.selected_pages.insert(index);
                }
            }

            Message::SelectAllPages => {
                self.selected_pages = (0..self.document.pages().len()).collect();
            }

            Message::SelectNoPages => {
                self.selected_pages.clear();
            }

            Message::InvertSelection => {
                self.selected_pages =
                    inverted_selection(self.document.pages().len(), &self.selected_pages);
            }

            Message::SelectOddPages => {
                self.selected_pages = odd_page_indices(self.document.pages().len());
            }

            Message::SelectEvenPages => {
                self.selected_pages = even_page_indices(self.document.pages().len());
            }

            Message::SelectBlankPages => {
                let threshold = self.config.blank_threshold;
                return self.spawn_page_selection_scan(move |stats| stats.std_dev <= threshold);
            }

            Message::SelectDarkPages => {
                let threshold = self.config.dark_threshold;
                return self.spawn_page_selection_scan(move |stats| stats.mean <= threshold);
            }

            Message::PageSelectionScanFinished {
                generation,
                matched,
            } => {
                apply_generational_replace(
                    &mut self.selected_pages,
                    self.selection_generation,
                    generation,
                    matched,
                );
            }

            Message::SetBlankThreshold(threshold) => {
                self.config.blank_threshold = threshold.clamp(0.0, 1.0);
                self.persist_config();
            }

            Message::SetDarkThreshold(threshold) => {
                self.config.dark_threshold = threshold.clamp(0.0, 1.0);
                self.persist_config();
            }

            Message::DeleteSelectedPages => {
                self.confirm_delete_pages = None;
                if !self.selected_pages.is_empty() {
                    let indices: Vec<usize> = self.selected_pages.iter().copied().collect();
                    if let Err(err) = self.document.remove_many(&indices) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    self.selected_pages.clear();
                    let page_count = self.document.pages().len();
                    self.selected_page = self
                        .selected_page
                        .filter(|_| page_count > 0)
                        .map(|index| index.min(page_count - 1));
                    self.refresh_preview();
                    return self.refresh_thumbnails();
                }
            }

            Message::ToggleTextLayerPanel => {
                self.show_text_layer_panel = !self.show_text_layer_panel;
            }

            Message::RunPageOcr => {
                let Some(index) = self.selected_page else {
                    return Task::none();
                };
                let Ok(image) = self.document.load_page_image(index) else {
                    return Task::none();
                };
                let language = self
                    .selected_ocr_language_string()
                    .unwrap_or_else(|| DEFAULT_OCR_LANGUAGE.to_string());
                self.busy = true;
                self.status = fl!("status-ocr-running");
                return cosmic::task::future(async move {
                    let result = match tokio::task::spawn_blocking(move || {
                        ocr::word_boxes(&image, &language)
                    })
                    .await
                    {
                        Ok(inner) => inner.map_err(|err| AppError::Ocr(Arc::new(err))),
                        Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                    };
                    Message::PageOcrFinished(result)
                });
            }

            Message::PageOcrFinished(result) => {
                self.busy = false;
                match result {
                    Ok(words) => {
                        if let Some(index) = self.selected_page {
                            if let Err(err) = self.document.set_text_layer(index, Some(words)) {
                                self.status = fl!("status-error", message = err.to_string());
                            } else {
                                self.status = fl!("status-idle");
                            }
                        }
                    }
                    Err(err) => {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::SetTextWord(word_index, text) => {
                if let Some(index) = self.selected_page
                    && let Err(err) = self.document.set_text_word(index, word_index, text)
                {
                    self.status = fl!("status-error", message = err.to_string());
                }
            }

            Message::ClearTextLayer => {
                if let Some(index) = self.selected_page
                    && let Err(err) = self.document.set_text_layer(index, None)
                {
                    self.status = fl!("status-error", message = err.to_string());
                }
            }

            Message::SetUnpaperOptions(options) => {
                self.unpaper_options = options;
            }

            Message::SetNumericDraft(field, text) => {
                self.numeric_drafts.insert(field, text);
            }

            Message::CommitNumericField(field) => {
                // No draft = submit on an untouched field; nothing to do.
                let Some(text) = self.numeric_drafts.remove(&field) else {
                    return Task::none();
                };
                // Every arm falls back to the field's current value when
                // the draft doesn't parse — reverting the display, not
                // guessing. Clamping matches the ± steppers' ranges. One
                // flat, exhaustive match: a new `NumericField` variant is a
                // compile error here, not a runtime `unreachable!`.
                match field {
                    NumericField::CropX => {
                        return self.commit_crop_field(|crop, max_w, _| {
                            crop.x = parse_clamped_u32(&text, 0, max_w.saturating_sub(1))
                                .unwrap_or(crop.x);
                        });
                    }
                    NumericField::CropY => {
                        return self.commit_crop_field(|crop, _, max_h| {
                            crop.y = parse_clamped_u32(&text, 0, max_h.saturating_sub(1))
                                .unwrap_or(crop.y);
                        });
                    }
                    NumericField::CropWidth => {
                        return self.commit_crop_field(|crop, max_w, _| {
                            crop.width = parse_clamped_u32(&text, 1, max_w).unwrap_or(crop.width);
                        });
                    }
                    NumericField::CropHeight => {
                        return self.commit_crop_field(|crop, _, max_h| {
                            crop.height = parse_clamped_u32(&text, 1, max_h).unwrap_or(crop.height);
                        });
                    }
                    NumericField::SplitPosition => {
                        let Some(index) = self.selected_page else {
                            return Task::none();
                        };
                        let Ok((width, height)) = self.document.rotated_dimensions(index) else {
                            return Task::none();
                        };
                        let max = match self.split_direction {
                            SplitDirection::Vertical => width,
                            SplitDirection::Horizontal => height,
                        }
                        .saturating_sub(1)
                        .max(1);
                        let position = parse_clamped_u32(&text, 1, max)
                            .unwrap_or_else(|| self.split_position.unwrap_or(max / 2));
                        return self.update(Message::SetSplitPosition(position));
                    }
                    NumericField::Brightness => {
                        return self.commit_adjustment_field(|adjustments| {
                            adjustments.brightness = parse_clamped(&text, -255.0, 255.0)
                                .map(|value| value.round() as i32)
                                .unwrap_or(adjustments.brightness);
                        });
                    }
                    NumericField::Contrast => {
                        return self.commit_adjustment_field(|adjustments| {
                            adjustments.contrast = parse_clamped(&text, -100.0, 100.0)
                                .map(|value| value as f32)
                                .unwrap_or(adjustments.contrast);
                        });
                    }
                    NumericField::UnsharpenSigma => {
                        return self.commit_adjustment_field(|adjustments| {
                            let (sigma, threshold) = adjustments.unsharpen.unwrap_or((1.0, 5));
                            let sigma = parse_clamped(&text, 0.0, 10.0)
                                .map(|value| value as f32)
                                .unwrap_or(sigma);
                            adjustments.unsharpen = Some((sigma, threshold));
                        });
                    }
                    NumericField::UnsharpenThreshold => {
                        return self.commit_adjustment_field(|adjustments| {
                            let (sigma, threshold) = adjustments.unsharpen.unwrap_or((1.0, 5));
                            let threshold = parse_clamped(&text, 0.0, 255.0)
                                .map(|value| value.round() as i32)
                                .unwrap_or(threshold);
                            adjustments.unsharpen = Some((sigma, threshold));
                        });
                    }
                    NumericField::ThresholdCutoff => {
                        return self.commit_adjustment_field(|adjustments| {
                            let cutoff = parse_clamped(&text, 0.0, 255.0)
                                .map(|value| value.round() as u8)
                                .unwrap_or(adjustments.threshold.unwrap_or(128));
                            adjustments.threshold = Some(cutoff);
                        });
                    }
                    NumericField::BlankThreshold => {
                        if let Some(value) = parse_clamped(&text, 0.0, 1.0) {
                            return self.update(Message::SetBlankThreshold(value as f32));
                        }
                    }
                    NumericField::DarkThreshold => {
                        if let Some(value) = parse_clamped(&text, 0.0, 1.0) {
                            return self.update(Message::SetDarkThreshold(value as f32));
                        }
                    }
                    NumericField::UnpaperMarginV => {
                        let mut options = self.unpaper_options;
                        let (margin_v, margin_h) = options.border_margin;
                        options.border_margin = (
                            parse_clamped(&text, 0.0, 1000.0).unwrap_or(margin_v),
                            margin_h,
                        );
                        return self.update(Message::SetUnpaperOptions(options));
                    }
                    NumericField::UnpaperMarginH => {
                        let mut options = self.unpaper_options;
                        let (margin_v, margin_h) = options.border_margin;
                        options.border_margin = (
                            margin_v,
                            parse_clamped(&text, 0.0, 1000.0).unwrap_or(margin_h),
                        );
                        return self.update(Message::SetUnpaperOptions(options));
                    }
                    NumericField::UnpaperWhiteThreshold => {
                        let mut options = self.unpaper_options;
                        options.white_threshold =
                            parse_clamped(&text, 0.0, 1.0).unwrap_or(options.white_threshold);
                        return self.update(Message::SetUnpaperOptions(options));
                    }
                    NumericField::UnpaperBlackThreshold => {
                        let mut options = self.unpaper_options;
                        options.black_threshold =
                            parse_clamped(&text, 0.0, 1.0).unwrap_or(options.black_threshold);
                        return self.update(Message::SetUnpaperOptions(options));
                    }
                }
            }

            Message::CropDragPressed => {
                // Gated on the crop panel: dragging the preview is a crop
                // tool, not a general gesture — with the panel closed the
                // press must stay inert (and `mouse_area` handlers aren't
                // even attached then; this is belt-and-braces for a press
                // that raced a panel toggle).
                if self.show_crop_panel {
                    self.crop_drag = Some(CropDrag::Pressed);
                }
            }

            Message::CropDragMoved(x, y) => {
                let Some(drag) = &mut self.crop_drag else {
                    return Task::none();
                };
                match drag {
                    CropDrag::Pressed => {
                        *drag = CropDrag::Dragging {
                            anchor: (x, y),
                            rect: CropRect {
                                x,
                                y,
                                width: 1,
                                height: 1,
                            },
                        };
                    }
                    CropDrag::Dragging { anchor, rect } => {
                        *rect = normalized_crop_rect(*anchor, (x, y));
                    }
                }
            }

            Message::CropDragReleased => {
                if let Some(CropDrag::Dragging { rect, .. }) = self.crop_drag.take()
                    && rect.width >= MIN_CROP_DRAG_PX
                    && rect.height >= MIN_CROP_DRAG_PX
                {
                    return self.update(Message::SetCrop(rect));
                }
            }

            Message::RunUnpaper => {
                let Some(index) = self.selected_page else {
                    return Task::none();
                };
                let Ok(image) = self.document.load_page_base_image(index) else {
                    return Task::none();
                };
                let options = self.unpaper_options;
                self.busy = true;
                self.status = fl!("status-cleaning");
                return cosmic::task::future(async move {
                    let result =
                        match tokio::task::spawn_blocking(move || unpaper::clean(&image, &options))
                            .await
                        {
                            Ok(inner) => inner.map_err(|err| AppError::Unpaper(Arc::new(err))),
                            Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                        };
                    Message::UnpaperFinished(result)
                });
            }

            Message::UnpaperFinished(result) => {
                self.busy = false;
                match result {
                    Ok(image) => {
                        if let Some(index) = self.selected_page {
                            if let Err(err) = self.document.apply_unpaper(index, &image) {
                                self.status = fl!("status-error", message = err.to_string());
                            } else {
                                self.status = fl!("status-idle");
                            }
                            self.refresh_preview();
                            return self.refresh_thumbnails();
                        }
                    }
                    Err(err) => {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::SetOcrEnabled(enabled) => {
                self.ocr_enabled = enabled;
            }

            Message::ToggleOcrLanguage(index) => {
                if !self.selected_ocr_languages.remove(&index) {
                    self.selected_ocr_languages.insert(index);
                }
            }

            Message::ExportDjvu => {
                self.export_dialog = None;
                self.record_metadata_history();
                self.busy = true;
                self.status = fl!("status-exporting");
                let file_name = self.document_file_name("djvu");
                return cosmic::task::future(async move {
                    let dialog = cosmic::dialog::file_chooser::save::Dialog::new()
                        .title(fl!("export-dialog-title", format = "DjVu"))
                        .file_name(file_name);
                    let path = match dialog.save_file().await {
                        Ok(response) => response
                            .url()
                            .and_then(|url| url.to_file_path().ok())
                            .map(|path| with_default_extension(path, "djvu")),
                        Err(_) => None,
                    };
                    Message::ExportDjvuPathChosen(path)
                });
            }

            Message::ExportDjvuPathChosen(path) => {
                let Some(path) = path else {
                    self.busy = false;
                    self.status = fl!("status-idle");
                    return Task::none();
                };
                let pages = match self.load_all_pages() {
                    Ok(pages) => pages,
                    Err(err) => {
                        self.busy = false;
                        self.status = fl!("status-error", message = err.to_string());
                        return Task::none();
                    }
                };
                let dpi = self
                    .selected_resolution
                    .and_then(|index| self.capabilities.resolutions.get(index))
                    .copied()
                    .unwrap_or(DEFAULT_DPI) as f32;
                let ocr_language = (self.ocr_available && self.ocr_enabled)
                    .then(|| self.selected_ocr_language_string())
                    .flatten();
                let metadata = self.document_metadata();
                let stored_text_layers: Vec<Option<Vec<TextWord>>> = self
                    .document
                    .pages()
                    .iter()
                    .map(|page| page.text_layer.clone())
                    .collect();

                let (tx, rx) = futures::channel::mpsc::unbounded();
                let handle = tokio::task::spawn_blocking(move || {
                    export_djvu_with_optional_ocr(
                        &pages,
                        dpi,
                        &path,
                        &metadata,
                        ocr_language.as_deref(),
                        &stored_text_layers,
                        &mut |phase, fraction| {
                            let _ = tx.unbounded_send(Message::ExportProgress(phase, fraction));
                        },
                    )
                });
                let finished = futures::stream::once(async move {
                    let result = match handle.await {
                        Ok(inner) => inner,
                        Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                    };
                    Message::ExportDjvuFinished(result)
                });
                return cosmic::task::stream(futures::stream::StreamExt::chain(rx, finished));
            }

            Message::ExportDjvuFinished(result) => {
                self.busy = false;
                match result {
                    Ok(path) => {
                        self.status = fl!("status-exported", path = path.display().to_string());
                        self.open_after_export(&path);
                    }
                    Err(err) => {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::ExportImages(format) => {
                self.export_dialog = None;
                self.busy = true;
                self.status = fl!("status-exporting");
                let extension = match format {
                    ImageExportFormat::Png => "png",
                    ImageExportFormat::Jpeg { .. } => "jpg",
                };
                let file_name = self.document_file_name(extension);
                return cosmic::task::future(async move {
                    let dialog = cosmic::dialog::file_chooser::save::Dialog::new()
                        .title(fl!(
                            "export-dialog-title",
                            format = extension.to_uppercase()
                        ))
                        .file_name(file_name);
                    let path = match dialog.save_file().await {
                        Ok(response) => response
                            .url()
                            .and_then(|url| url.to_file_path().ok())
                            .map(|path| with_default_extension(path, extension)),
                        Err(_) => None,
                    };
                    Message::ExportImagesPathChosen(format, path)
                });
            }

            Message::ExportImagesPathChosen(format, path) => {
                let Some(path) = path else {
                    self.busy = false;
                    self.status = fl!("status-idle");
                    return Task::none();
                };
                let pages = match self.load_all_pages() {
                    Ok(pages) => pages,
                    Err(err) => {
                        self.busy = false;
                        self.status = fl!("status-error", message = err.to_string());
                        return Task::none();
                    }
                };
                return cosmic::task::future(async move {
                    let result = match tokio::task::spawn_blocking(move || {
                        export::write_images(&pages, format, &path)
                    })
                    .await
                    {
                        Ok(inner) => inner.map_err(|err| AppError::Export(Arc::new(err))),
                        Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                    };
                    Message::ExportImagesFinished(result)
                });
            }

            Message::ExportImagesFinished(result) => {
                self.busy = false;
                match result {
                    Ok(paths) => {
                        // `write_images` refuses an empty document, but don't
                        // bet a panic on it: fall back to no folder.
                        let folder = paths
                            .first()
                            .map(|path| path.parent().unwrap_or(path).to_path_buf())
                            .unwrap_or_default();
                        self.status = fl!(
                            "status-exported-images",
                            count = (paths.len() as i32),
                            path = folder.display().to_string()
                        );
                        self.open_after_export(&folder);
                    }
                    Err(err) => {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::ExportTiff => {
                self.export_dialog = None;
                self.busy = true;
                self.status = fl!("status-exporting");
                let compression = self.config.tiff_compression;
                let file_name = self.document_file_name("tiff");
                return cosmic::task::future(async move {
                    let dialog = cosmic::dialog::file_chooser::save::Dialog::new()
                        .title(fl!("export-dialog-title", format = "TIFF"))
                        .file_name(file_name);
                    let path = match dialog.save_file().await {
                        Ok(response) => response
                            .url()
                            .and_then(|url| url.to_file_path().ok())
                            .map(|path| with_default_extension(path, "tiff")),
                        Err(_) => None,
                    };
                    Message::ExportTiffPathChosen(compression, path)
                });
            }

            Message::ExportTiffPathChosen(compression, path) => {
                let Some(path) = path else {
                    self.busy = false;
                    self.status = fl!("status-idle");
                    return Task::none();
                };
                let pages = match self.load_all_pages() {
                    Ok(pages) => pages,
                    Err(err) => {
                        self.busy = false;
                        self.status = fl!("status-error", message = err.to_string());
                        return Task::none();
                    }
                };
                return cosmic::task::future(async move {
                    let result = match tokio::task::spawn_blocking(move || {
                        export_tiff(&pages, &path, compression)
                    })
                    .await
                    {
                        Ok(inner) => inner,
                        Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                    };
                    Message::ExportTiffFinished(result)
                });
            }

            Message::ExportTiffFinished(result) => {
                self.busy = false;
                match result {
                    Ok(path) => {
                        self.status = fl!("status-exported", path = path.display().to_string());
                        self.open_after_export(&path);
                    }
                    Err(err) => {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }

            Message::ExportText => {
                self.export_dialog = None;
                self.busy = true;
                self.status = fl!("status-exporting");
                let file_name = self.document_file_name("txt");
                return cosmic::task::future(async move {
                    let dialog = cosmic::dialog::file_chooser::save::Dialog::new()
                        .title(fl!("export-dialog-title", format = fl!("export-text")))
                        .file_name(file_name);
                    let path = match dialog.save_file().await {
                        Ok(response) => response
                            .url()
                            .and_then(|url| url.to_file_path().ok())
                            .map(|path| with_default_extension(path, "txt")),
                        Err(_) => None,
                    };
                    Message::ExportTextPathChosen(path)
                });
            }

            Message::ExportTextPathChosen(path) => {
                let Some(path) = path else {
                    self.busy = false;
                    self.status = fl!("status-idle");
                    return Task::none();
                };
                let pages = match self.load_all_pages() {
                    Ok(pages) => pages,
                    Err(err) => {
                        self.busy = false;
                        self.status = fl!("status-error", message = err.to_string());
                        return Task::none();
                    }
                };
                let dpi = self
                    .selected_resolution
                    .and_then(|index| self.capabilities.resolutions.get(index))
                    .copied()
                    .unwrap_or(DEFAULT_DPI) as f32;
                let language = self
                    .selected_ocr_language_string()
                    .unwrap_or_else(|| DEFAULT_OCR_LANGUAGE.to_string());

                return cosmic::task::future(async move {
                    let result = match tokio::task::spawn_blocking(move || {
                        export_text(&pages, dpi, &language, &path)
                    })
                    .await
                    {
                        Ok(inner) => inner,
                        Err(join_err) => Err(AppError::TaskPanicked(join_err.to_string())),
                    };
                    Message::ExportTextFinished(result)
                });
            }

            Message::ExportTextFinished(result) => {
                self.busy = false;
                match result {
                    Ok(path) => {
                        self.status = fl!("status-exported", path = path.display().to_string());
                        self.open_after_export(&path);
                    }
                    Err(err) => {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                }
            }
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
        }
        Task::none()
    }
}

/// Multiplicative step applied by the Zoom In/Out buttons.
const ZOOM_STEP: f32 = 1.25;
const ZOOM_MIN: f32 = 0.1;
/// Capped well under typical GPU 2D-texture size limits (usually
/// 8192-16384px per side) — a 600dpi legal-size scan is already ~5100px
/// wide, so 2.0x (~200%) leaves headroom without risking a texture that's
/// too large to upload on lower-end hardware.
const ZOOM_MAX: f32 = 2.0;

/// The width to give the preview's content so a page narrower than the
/// pane can be centered in it: the pane width (less a pixel of float
/// slack, as in `fit_scale`) or the content's own width, whichever is
/// larger. `None` for an unbounded layout pass, where there is no pane
/// width to center in.
fn centered_width(available: f32, content: f32) -> Option<f32> {
    available
        .is_finite()
        .then(|| (available - 1.0).max(content))
}

/// The "Fit" zoom: the largest scale at which a `base` (width, height)
/// pixel image fits entirely inside `available` — both dimensions, not
/// just width — after `padding` on every side, clamped to the zoom range.
/// `available` comes from `widget::responsive` at layout time, so this
/// tracks the real pane size (window resizes, sidebars). A non-finite
/// `available` (an unbounded layout pass) falls back to `PREVIEW_WIDTH`.
fn fit_scale(base: (u32, u32), available: cosmic::iced::Size, padding: f32) -> f32 {
    let (base_w, base_h) = (base.0.max(1) as f32, base.1.max(1) as f32);
    if !available.width.is_finite() || !available.height.is_finite() {
        return (PREVIEW_WIDTH / base_w).clamp(ZOOM_MIN, ZOOM_MAX);
    }
    // One extra pixel of slack so float rounding in `base * scale` never
    // overflows the viewport by a hair and summons a scrollbar.
    let width = (available.width - 2.0 * padding - 1.0).max(1.0);
    let height = (available.height - 2.0 * padding - 1.0).max(1.0);
    (width / base_w)
        .min(height / base_h)
        .clamp(ZOOM_MIN, ZOOM_MAX)
}

#[cfg(test)]
mod suggestion_matches_probe {
    use super::suggestion_matches;

    fn history() -> Vec<String> {
        [
            "Tax return 2025",
            "tax receipts",
            "Invoice",
            "Tax return 2024",
        ]
        .map(String::from)
        .to_vec()
    }

    #[test]
    fn empty_value_suggests_nothing() {
        assert!(suggestion_matches("", &history()).is_empty());
    }

    #[test]
    fn matches_are_case_insensitive_substrings_in_history_order() {
        assert_eq!(
            suggestion_matches("TAX", &history()),
            ["Tax return 2025", "tax receipts", "Tax return 2024"]
        );
    }

    #[test]
    fn an_exact_repeat_of_the_value_is_not_suggested() {
        assert_eq!(
            suggestion_matches("Invoice", &history()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn at_most_eight_suggestions() {
        let many: Vec<String> = (0..20).map(|n| format!("doc {n}")).collect();
        assert_eq!(suggestion_matches("doc", &many).len(), 8);
    }
}

#[cfg(test)]
mod fit_scale_probe {
    use super::{PREVIEW_WIDTH, ZOOM_MAX, ZOOM_MIN, centered_width, fit_scale};
    use cosmic::iced::Size;

    #[test]
    fn a_narrow_page_is_widened_to_the_pane_for_centering() {
        assert_eq!(centered_width(1000.0, 400.0), Some(999.0));
    }

    #[test]
    fn a_page_wider_than_the_pane_keeps_its_width() {
        assert_eq!(centered_width(1000.0, 2400.0), Some(2400.0));
    }

    #[test]
    fn an_unbounded_pane_does_not_center() {
        assert_eq!(centered_width(f32::INFINITY, 400.0), None);
    }

    #[test]
    fn a_tall_page_is_limited_by_height() {
        // A4-ish portrait page in a wide, short pane: height decides.
        let scale = fit_scale((2480, 3508), Size::new(1200.0, 801.0), 0.0);
        assert!((3508.0 * scale - 800.0).abs() < 0.01, "scale {scale}");
        assert!(2480.0 * scale <= 1199.0);
    }

    #[test]
    fn a_wide_page_is_limited_by_width() {
        let scale = fit_scale((3508, 2480), Size::new(801.0, 1200.0), 0.0);
        assert!((3508.0 * scale - 800.0).abs() < 0.01, "scale {scale}");
        assert!(2480.0 * scale <= 1199.0);
    }

    #[test]
    fn padding_is_taken_off_both_sides() {
        let scale = fit_scale((1000, 1000), Size::new(521.0, 2000.0), 10.0);
        assert!((1000.0 * scale - 500.0).abs() < 0.01, "scale {scale}");
    }

    #[test]
    fn result_is_clamped_to_the_zoom_range() {
        assert_eq!(
            fit_scale((10, 10), Size::new(5000.0, 5000.0), 0.0),
            ZOOM_MAX
        );
        assert_eq!(
            fit_scale((100_000, 100_000), Size::new(50.0, 50.0), 0.0),
            ZOOM_MIN
        );
    }

    #[test]
    fn unbounded_space_falls_back_to_the_fixed_preview_width() {
        let scale = fit_scale((1000, 1400), Size::new(f32::INFINITY, f32::INFINITY), 0.0);
        assert_eq!(scale, PREVIEW_WIDTH / 1000.0);
    }
}

impl AppModel {
    /// Top bar: the missing-dependencies notice (when tools are absent)
    /// above three titled cards — Sessions, Profiles, Scanner — and a
    /// divider before the panes. Cards, not bare rows: these same three
    /// groups used to be undifferentiated rows of controls that read as
    /// one wall of dropdowns (confirmed via an interactive screenshot);
    /// shading each group as a cosmic-settings-style card makes its
    /// extent obvious at a glance. Sessions and Profiles share the first
    /// line — neither group is wide enough to need a dedicated one, but
    /// each in its own labeled card so the two concerns (documents in
    /// progress vs. scanner presets) read as separate blocks instead of
    /// one blended row; Scanner gets the entire line below because device
    /// names can be long ("Brother DCP-L3520CDW" over eSCL) and its row
    /// already carries Refresh + four more controls.
    fn top_bar(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;

        let device_names = device_labels(&self.devices);
        let resolution_names: Vec<String> = self
            .capabilities
            .resolutions
            .iter()
            .map(|dpi| format!("{dpi} dpi"))
            .collect();
        let paper_formats = self.supported_paper_formats();
        let paper_size_names: Vec<String> = std::iter::once(fl!("paper-manual"))
            .chain(paper_formats.iter().map(|format| format.label()))
            .collect();

        // Resume-a-crashed-session, inside the Sessions card: a dropdown
        // of "YYYY-MM-DD HH:MM:SS" timestamps (`Document::session_label`)
        // when any exist, otherwise a plain disabled-looking label — never
        // an empty gap where the control would otherwise be.
        let resume_widget: Element<'_, Message> = if self.resumable_sessions.is_empty() {
            widget::text::body(fl!("no-crashed-session")).into()
        } else {
            let session_labels: Vec<String> = self
                .resumable_sessions
                .iter()
                .map(|dir| Document::session_label(dir))
                .collect();
            let sessions_placeholder =
                fl!("crashed-sessions-detected", count = session_labels.len());
            widget::row::with_capacity(3)
                .push(
                    widget::dropdown::popup_dropdown(
                        session_labels,
                        self.selected_resumable_session,
                        Message::SelectResumableSession,
                        cosmic::iced::window::Id::RESERVED,
                        Message::Surface,
                        |message| message,
                    )
                    .placeholder(sessions_placeholder)
                    // Fixed, not Shrink: picking a session swaps the long
                    // placeholder for a short date, and a shrinking
                    // dropdown slid the red Delete button under the spot
                    // where Resume had been (log #52).
                    .width(Length::Fixed(SESSION_DROPDOWN_WIDTH)),
                )
                .push(
                    widget::button::standard(fl!("resume-session-button")).on_press_maybe(
                        (!self.busy && self.selected_resumable_session.is_some())
                            .then_some(Message::ResumeSession),
                    ),
                )
                .push(
                    widget::button::destructive(fl!("delete-session-button")).on_press_maybe(
                        (!self.busy && self.selected_resumable_session.is_some())
                            .then_some(Message::DeleteResumableSession),
                    ),
                )
                .spacing(space_s)
                .align_y(Alignment::Center)
                .into()
        };

        let profile_names: Vec<String> = self
            .config
            .profiles
            .iter()
            .map(|p| p.name.clone())
            .collect();
        let sessions_card = titled_card(
            fl!("sessions-section"),
            widget::row::with_capacity(2)
                .push(
                    widget::button::suggested(fl!("new-session"))
                        .on_press_maybe((!self.busy).then_some(Message::NewSession)),
                )
                .push(resume_widget)
                .spacing(space_s)
                .align_y(Alignment::Center),
            Length::Shrink,
        );
        let profiles_card = titled_card(
            fl!("profiles-section"),
            widget::row::with_capacity(4)
                .push(dropdown_or_placeholder(
                    profile_names,
                    self.selected_profile,
                    fl!("no-profiles"),
                    Message::SelectProfile,
                ))
                .push(
                    widget::text_input(fl!("profile-name-placeholder"), &self.profile_name_input)
                        .on_input(Message::SetProfileNameInput)
                        // ~40 characters wide — a profile name is a short
                        // label ("Home flatbed color"), not a paragraph.
                        .width(Length::Fixed(240.0)),
                )
                .push(
                    widget::button::suggested(fl!("save-profile")).on_press_maybe(
                        (!self.profile_name_input.trim().is_empty()
                            && self.selected_device.is_some())
                        .then_some(Message::SaveProfile),
                    ),
                )
                .push(
                    widget::button::destructive(fl!("delete-profile")).on_press_maybe(
                        self.selected_profile
                            .is_some()
                            .then_some(Message::DeleteProfile),
                    ),
                )
                .spacing(space_s)
                .align_y(Alignment::Center),
            Length::Shrink,
        );

        // Scanner card — full row width (see this method's doc comment).
        let scanner_card = titled_card(
            fl!("scanner-label"),
            widget::row::with_capacity(6)
                .push(
                    widget::button::text(fl!("refresh-devices"))
                        .class(warning_button_style())
                        .on_press_maybe((!self.busy).then_some(Message::RefreshDevices)),
                )
                .push(dropdown_or_placeholder(
                    device_names.clone(),
                    self.selected_device,
                    fl!("no-devices"),
                    Message::SelectDevice,
                ))
                .push_maybe((!device_names.is_empty()).then(|| {
                    dropdown_or_placeholder(
                        self.capabilities.modes.clone(),
                        self.selected_mode,
                        fl!("no-scan-mode"),
                        Message::SelectMode,
                    )
                }))
                .push_maybe((!device_names.is_empty()).then(|| {
                    let dropdown = dropdown_or_placeholder(
                        resolution_names,
                        self.selected_resolution,
                        fl!("no-resolution"),
                        Message::SelectResolution,
                    );
                    // The device takes any value in a range, but only the
                    // standard steps are listed (ADR 0006): say so.
                    match self.capabilities.resolution_range {
                        Some((min, max)) => widget::tooltip(
                            dropdown,
                            widget::text::body(fl!(
                                "resolution-range-tooltip",
                                min = min,
                                max = max
                            )),
                            widget::tooltip::Position::Bottom,
                        )
                        .into(),
                        None => dropdown,
                    }
                }))
                // Shown whenever the device has a scan area, even if no paper
                // size fits it yet: the editor is how a fitting custom size
                // gets added, so hiding it with the dropdown left no way in
                // (log #52).
                .push_maybe(self.capabilities.geometry_bounds_mm.is_some().then(|| {
                    widget::row::with_capacity(2)
                        .push_maybe((!paper_formats.is_empty()).then(|| {
                            widget::dropdown::popup_dropdown(
                                paper_size_names,
                                Some(self.selected_paper_size),
                                Message::SelectPaperSize,
                                cosmic::iced::window::Id::RESERVED,
                                Message::Surface,
                                |message| message,
                            )
                        }))
                        .push(
                            widget::button::standard(fl!("paper-edit"))
                                .on_press(Message::EditPaperSizes),
                        )
                        .spacing(space_s)
                        .align_y(Alignment::Center)
                }))
                .spacing(space_s)
                .align_y(Alignment::Center),
            Length::Fill,
        );

        let mut bar = widget::column::with_capacity(3).spacing(space_s);
        if !self.missing_dependencies.is_empty() {
            bar = bar.push(widget::text::body(fl!(
                "missing-dependencies",
                tools = self.missing_dependencies.join(", ")
            )));
        }
        bar.push(
            widget::row::with_capacity(3)
                .push(sessions_card)
                .push(widget::Space::new().width(Length::Fill))
                .push(profiles_card)
                // Fill, not Shrink: the spacer between the two cards only
                // gets any width if the row itself claims the window's
                // (see the panes comment in `view` for the underlying
                // iced behavior).
                .width(Length::Fill)
                .spacing(space_s)
                .align_y(Alignment::Center),
        )
        .push(scanner_card)
        .push(widget::divider::horizontal::default())
        .width(Length::Fill)
        .into()
    }

    /// The start view shown while `setup_view` is set: pick a scanner for
    /// a new session, or resume a previous one — instead of landing on
    /// the workspace's three rows of controls over empty sidebars. A
    /// stage in this one window, not a second window: everything it needs
    /// is already in the model, and libcosmic's multi-window mode would
    /// double the state surface (a second view closure, focus/surface
    /// plumbing, cross-window sync) for no gain. Auto-skipped entirely by
    /// `DevicesLoaded` when exactly one device exists and nothing is
    /// resumable.
    fn start_view(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;

        // One row per discovered device — the row's Choose button is the
        // action. (A whole-row custom button would need the same
        // outer-widget width dance as the Scan button for no extra
        // clarity; see `left_sidebar`'s scan-button comment.)
        let mut device_rows = widget::column::with_capacity(self.devices.len());
        let labels = device_labels(&self.devices);
        if self.devices.is_empty() {
            device_rows = device_rows.push(widget::text::body(fl!("no-devices")));
        }
        for (index, label) in labels.into_iter().enumerate() {
            device_rows = device_rows.push(
                widget::row::with_capacity(2)
                    .push(widget::text::body(label).width(Length::Fill))
                    .push(
                        widget::button::suggested(fl!("setup-choose"))
                            .on_press_maybe((!self.busy).then_some(Message::SelectDevice(index))),
                    )
                    .spacing(space_s)
                    .align_y(Alignment::Center),
            );
        }
        let scanner_card = titled_card(
            fl!("scanner-label"),
            widget::column::with_capacity(2)
                .push(device_rows.spacing(space_s))
                .push(
                    widget::button::text(fl!("refresh-devices"))
                        .class(warning_button_style())
                        .on_press_maybe((!self.busy).then_some(Message::RefreshDevices)),
                )
                .spacing(space_s),
            Length::Fill,
        );

        let mut start_column = widget::column::with_capacity(5)
            .push(widget::text::title2(fl!("setup-title")))
            .push(widget::text::body(fl!("setup-subtitle")))
            .push(scanner_card)
            .spacing(space_s);

        // Resumable sessions, one row each: label, then one-click
        // Resume/Delete (`ResumeSessionAt`/`DeleteSessionAt` select the
        // row's session, then run the same handlers the workspace's
        // dropdown-driven buttons do — delete still confirms).
        if !self.resumable_sessions.is_empty() {
            let mut session_rows = widget::column::with_capacity(self.resumable_sessions.len());
            for (index, dir) in self.resumable_sessions.iter().enumerate() {
                session_rows = session_rows.push(
                    widget::row::with_capacity(3)
                        .push(widget::text::body(Document::session_label(dir)).width(Length::Fill))
                        .push(
                            widget::button::standard(fl!("resume-session-button")).on_press_maybe(
                                (!self.busy).then_some(Message::ResumeSessionAt(index)),
                            ),
                        )
                        .push(
                            widget::button::destructive(fl!("delete-session-button"))
                                .on_press_maybe(
                                    (!self.busy).then_some(Message::DeleteSessionAt(index)),
                                ),
                        )
                        .spacing(space_s)
                        .align_y(Alignment::Center),
                );
            }
            start_column = start_column.push(titled_card(
                fl!("sessions-section"),
                session_rows.spacing(space_s),
                Length::Fill,
            ));
        }

        // Listing progress and errors surface here — the only status
        // line the start view needs.
        start_column = start_column.push(widget::text::body(self.status.clone()));

        widget::container(start_column)
            .max_width(640)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .padding(space_s)
            .into()
    }

    /// Left sidebar: the Scan button (deliberately huge — it's what
    /// builds the page list, so it reads naturally above the list it's
    /// about to fill, and it should be unmissable rather than reading
    /// like just another button), the page count, the bulk-selection
    /// panel and the scrollable thumbnail list it acts on, and the move
    /// up/down controls for the selected page at the bottom, next to the
    /// list they act on (Rotate/Delete live on the preview toolbar — see
    /// `preview_toolbar`'s doc comment).
    fn left_sidebar(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_xs = cosmic::theme::spacing().space_xs;
        let space_xxs = cosmic::theme::spacing().space_xxs;

        // --- Page thumbnails ---
        // Each row pairs a bulk-selection checkbox with the existing
        // click-to-preview thumbnail button — see `selected_pages`'s doc
        // comment for why this is a separate control rather than
        // ctrl/shift-click on the thumbnail itself.
        let mut thumbnail_list = widget::column::with_capacity(self.thumbnails.len())
            .spacing(space_s)
            .padding(space_s);
        for (index, handle) in self.thumbnails.iter().enumerate() {
            let is_selected = self.selected_page == Some(index);
            let is_checked = self.selected_pages.contains(&index);
            thumbnail_list = thumbnail_list.push(
                widget::row::with_capacity(2)
                    .push(
                        widget::checkbox(is_checked)
                            .on_toggle(move |_| Message::ToggleSelectPage(index)),
                    )
                    .push(
                        widget::button::custom(
                            widget::image(handle.clone())
                                .width(Length::Fixed(THUMBNAIL_SIZE as f32))
                                .height(Length::Fixed(THUMBNAIL_SIZE as f32)),
                        )
                        // `Image`, not `Suggested`/`Standard`: those are
                        // pill-shaped (radius_xl), which on a square
                        // thumbnail draws a round accent blob over the
                        // page. `Image` has small corners and marks the
                        // selected page with an accent border instead.
                        .class(cosmic::theme::Button::Image)
                        .selected(is_selected)
                        .padding(space_xxs)
                        .on_press(Message::SelectPage(index)),
                    )
                    .spacing(space_s)
                    .align_y(Alignment::Center),
            );
        }

        // NOT `widget::button::suggested(...).width(Length::Fill)` — that
        // text-button builder's `.width()` setter only reaches the *inner*
        // label row (see `text::Button`'s `From` impl, which builds that
        // row with `.width(builder.width)` but then wraps it in
        // `super::custom(row)`, a fresh outer button whose own width stays
        // the default `Length::Shrink`); the clickable/background area
        // never actually grew, confirmed by both an interactive screenshot
        // and reading the library source after the visual fix didn't take.
        // `widget::button::custom` is the low-level constructor whose own
        // `.width()` really does apply to the outer widget.
        //
        // A small horizontal margin (the outer container's padding) keeps
        // the button's rounded corners clear of the sidebar's straight
        // edge, instead of the two meeting flush — and a small, snug inner
        // padding (not `space_l`, which read as too tall once the button
        // was actually huge/full-width) keeps the height to just enough
        // buffer around the text.
        let scan_button = widget::container(
            widget::button::custom(
                widget::text::title3(fl!("scan-button"))
                    .align_x(Horizontal::Center)
                    .width(Length::Fill),
            )
            .class(cosmic::theme::Button::Suggested)
            .padding(space_xxs)
            .width(Length::Fill)
            .on_press_maybe((!self.busy && self.can_scan()).then_some(Message::StartScan)),
        )
        .padding(cosmic::iced::Padding::from([0.0, f32::from(space_xs)]))
        .width(Length::Fill);

        let sidebar = widget::column::with_capacity(5)
            .push(scan_button)
            .push(widget::text::body(fl!(
                "page-count",
                count = self.document.pages().len()
            )))
            .push(section_toggle(
                fl!("select-section"),
                self.show_select_panel,
                Message::ToggleSelectPanel,
            ))
            .push_maybe(self.show_select_panel.then(|| {
                card_frame(selection_row(
                    space_s,
                    self.selected_pages.len(),
                    self.tools_enabled(),
                    self.config.blank_threshold,
                    self.config.dark_threshold,
                    &self.numeric_drafts,
                ))
            }))
            .push(widget::scrollable(thumbnail_list).height(Length::Fill))
            .width(Length::Fill)
            .spacing(space_s);

        // Centered, not left-aligned, to match the export row's centering
        // at the bottom of the right sidebar.
        let sidebar = sidebar.push(
            widget::container(move_page_row(
                space_s,
                self.selected_page,
                self.document.pages().len(),
            ))
            .width(Length::Fill)
            .align_x(Horizontal::Center),
        );

        widget::container(sidebar)
            .width(Length::Fixed(260.0))
            .height(Length::Fill)
            .into()
    }

    /// The scrollable page preview (with crop/split overlays) for the
    /// center pane, laid out for `available` — the pane's real size from
    /// `widget::responsive`, used to resolve the "Fit" zoom.
    fn image_area(&self, available: cosmic::iced::Size, space_s: u16) -> Element<'_, Message> {
        let mut image_area = widget::column::with_capacity(1).padding(space_s);
        // The displayed page width, padding included, once known.
        let mut content_width = None;

        if let Some(handle) = &self.preview {
            let index = self.selected_page.unwrap_or(0);
            // Fit is resolved here, at layout time, against the size
            // `widget::responsive` hands us — `PREVIEW_WIDTH` alone (the
            // old behavior) ignored the pane entirely, so "Fit" never
            // actually fit.
            let scale = match self.zoom {
                Some(zoom) => zoom,
                None => {
                    let fit = fit_scale(
                        self.preview_size.unwrap_or((1, 1)),
                        available,
                        f32::from(space_s),
                    );
                    self.last_fit_scale.set(fit);
                    fit
                }
            };

            // `.get(index)` rather than `[index]`: `self.preview`/
            // `selected_page` are normally kept in sync with
            // `document.pages()` by every mutating message handler (see
            // `refresh_preview`), but `view()` runs every frame — a
            // future handler that forgets that pairing should degrade to
            // skipping the overlay, not panic and take down the whole GUI.
            if let Some(page) = self.document.pages().get(index) {
                let (base_w, base_h) = self.preview_size.unwrap_or((1, 1));
                // Clamped like `load_page_image` does, so the overlay and
                // fields show the crop that export will actually apply.
                let crop = page
                    .crop
                    .and_then(|crop| crop.clamped_to(base_w, base_h))
                    .unwrap_or(CropRect {
                        x: 0,
                        y: 0,
                        width: base_w,
                        height: base_h,
                    });
                let split_line = self.show_split_panel.then(|| {
                    let max = match self.split_direction {
                        SplitDirection::Vertical => base_w,
                        SplitDirection::Horizontal => base_h,
                    };
                    let position = self
                        .split_position
                        .unwrap_or(max / 2)
                        .min(max.saturating_sub(1).max(1));
                    (self.split_direction, position)
                });
                content_width = Some(base_w as f32 * scale + 2.0 * f32::from(space_s));
                // While a crop drag is live its rect renders instead of
                // the committed crop; the drag handlers themselves only
                // attach while the crop panel is open.
                let drag_rect = match self.crop_drag {
                    Some(CropDrag::Dragging { rect, .. }) => Some(rect),
                    Some(CropDrag::Pressed) | None => None,
                };
                image_area = image_area.push(page_overlay(
                    handle,
                    base_w,
                    base_h,
                    crop,
                    scale,
                    split_line,
                    self.show_crop_panel,
                    drag_rect,
                ));
            }
        } else {
            image_area = image_area.push(widget::text::body(fl!("no-page-selected")));
        }

        // A two-way scrollable lays its content out from the left edge, so
        // a page narrower than the pane sat flush left. Widening the
        // content to the pane and centering inside it fixes that; a page
        // wider than the pane keeps its own width and scrolls as before.
        let image_area = match content_width.and_then(|w| centered_width(available.width, w)) {
            Some(width) => widget::container(image_area)
                .width(Length::Fixed(width))
                .align_x(Horizontal::Center)
                .into(),
            None => Element::from(image_area),
        };

        widget::container(
            widget::scrollable(image_area)
                .direction(cosmic::iced::widget::scrollable::Direction::Both {
                    vertical: cosmic::iced::widget::scrollable::Scrollbar::new(),
                    horizontal: cosmic::iced::widget::scrollable::Scrollbar::new(),
                })
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Center)
        .align_y(Vertical::Top)
        .into()
    }

    /// Center pane: the current page's preview with its crop/split
    /// overlays, and the preview toolbar (Rotate/Delete + zoom) pinned to
    /// the bottom of the pane — a sibling of the scrollable image area,
    /// not a row inside it, so it stays at a predictable spot regardless
    /// of scroll position or how tall the page is (at anything less than
    /// "Fit" zoom, the toolbar used to sit wherever the image happened to
    /// end — confirmed via an interactive screenshot).
    fn center_pane(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;

        // `responsive` so the preview can size itself to the pane: its
        // closure runs during layout with the space actually available.
        let image_scroll = widget::container(widget::responsive(move |available| {
            self.image_area(available, space_s)
        }))
        .width(Length::Fill)
        .height(Length::Fill);

        let mut center_column = widget::column::with_capacity(2).push(image_scroll);
        if self.preview.is_some() {
            center_column = center_column.push(
                widget::container(preview_toolbar(space_s, self.selected_page, self.zoom))
                    .width(Length::Fill)
                    .padding(space_s)
                    .align_x(Horizontal::Center),
            );
        }

        widget::container(center_column)
            .width(Length::FillPortion(3))
            .height(Length::Fill)
            .into()
    }

    /// Right sidebar: the status line, then the per-page tool panels
    /// (crop/adjustments/split/unpaper/OCR), then — pinned below the
    /// scrollable tools, since exporting is a document-level action
    /// rather than a per-page one — the export cluster. The status line
    /// and each expanded tool panel are shaded as cards (`card_frame`)
    /// so several open panels still read as separate groups, and the
    /// export cluster is a titled card so it reads as its own block
    /// rather than the tail of the per-page tools above it.
    fn right_sidebar(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;

        // Bottom padding matters here specifically: this column sits
        // inside a scrollable, so without it the last row (the unpaper
        // "Clean up…" toggle) sits flush against the scroll viewport's
        // bottom edge once scrolled all the way down — confirmed via an
        // interactive screenshot.
        let mut tools = widget::column::with_capacity(8)
            .spacing(space_s)
            .padding(space_s);

        // The status line shaded as a card so it reads as a distinct
        // element at the top of the sidebar instead of a stray label the
        // eye skips over.
        tools = tools.push(card_frame(widget::text::body(self.status.clone())));

        // --- Per-page tools (crop/adjustments/split/unpaper/OCR) ---
        if let Some(_handle) = &self.preview {
            let index = self.selected_page.unwrap_or(0);
            // See the matching `.get(index)` in `center_pane` for why
            // this isn't `[index]`.
            if let Some(page) = self.document.pages().get(index) {
                let (base_w, base_h) = self.preview_size.unwrap_or((1, 1));
                // Clamped like `load_page_image` does, so the overlay and
                // fields show the crop that export will actually apply.
                let crop = page
                    .crop
                    .and_then(|crop| crop.clamped_to(base_w, base_h))
                    .unwrap_or(CropRect {
                        x: 0,
                        y: 0,
                        width: base_w,
                        height: base_h,
                    });

                tools = tools.push(section_toggle(
                    fl!("crop-section"),
                    self.show_crop_panel,
                    Message::ToggleCropPanel,
                ));
                if self.show_crop_panel {
                    tools = tools.push(card_frame(crop_controls_row(
                        space_s,
                        base_w,
                        base_h,
                        crop,
                        &self.numeric_drafts,
                    )));
                }

                tools = tools.push(section_toggle(
                    fl!("adjustments-section"),
                    self.show_adjustments_panel,
                    Message::ToggleAdjustmentsPanel,
                ));
                if self.show_adjustments_panel {
                    tools = tools.push(card_frame(adjustments_panel(
                        space_s,
                        page.adjustments,
                        &self.numeric_drafts,
                    )));
                }

                tools = tools.push(section_toggle(
                    fl!("split-section"),
                    self.show_split_panel,
                    Message::ToggleSplitPanel,
                ));
                if self.show_split_panel
                    && let Ok((width, height)) = self.document.rotated_dimensions(index)
                {
                    let max = match self.split_direction {
                        SplitDirection::Vertical => width,
                        SplitDirection::Horizontal => height,
                    };
                    let position = self
                        .split_position
                        .unwrap_or(max / 2)
                        .min(max.saturating_sub(1).max(1));
                    tools = tools.push(card_frame(split_controls_row(
                        space_s,
                        self.split_direction,
                        position,
                        max,
                        &self.numeric_drafts,
                    )));
                }

                if self.unpaper_available {
                    tools = tools.push(unpaper_panel(
                        space_s,
                        self.show_unpaper_panel,
                        self.busy,
                        self.unpaper_options,
                        &self.numeric_drafts,
                    ));
                }

                if self.ocr_available {
                    tools = tools.push(section_toggle(
                        fl!("text-layer-section"),
                        self.show_text_layer_panel,
                        Message::ToggleTextLayerPanel,
                    ));
                    if self.show_text_layer_panel {
                        tools = tools.push(card_frame(text_layer_panel(
                            space_s,
                            self.busy,
                            self.ocr_enabled,
                            &self.ocr_languages,
                            &self.selected_ocr_languages,
                            page.text_layer.clone(),
                        )));
                    }
                }
            }
        }

        // Quick-export cluster, pinned to the bottom of the right sidebar
        // (below the scrollable per-page tools, not inside it) — one
        // button per format. Each just opens that format's settings modal
        // (`dialog()`'s `export_dialog` branches) rather than exporting
        // immediately; the modal's own "Export" action does what these
        // used to do directly. Used to live at the far right of the top
        // bar, but the device/mode/resolution/paper-size dropdowns already
        // fill that row once a real device is selected — there was no
        // room left for it there (confirmed via an interactive
        // screenshot: the row demanded more width than the window had).
        // `flex_row`, not a fixed `row`, for the same reason as the left
        // sidebar's bulk-selection buttons: six buttons don't fit the
        // sidebar's width on one line.
        // PDF and DjVu share one button/dialog (`ExportDialogKind::Document`
        // already offered both "Export as PDF"/"Export as DjVu" actions in
        // one modal — see its doc comment) — labeling the launcher button
        // "PDF" while it also produced DjVu was the actual mismatch this
        // fixes, not a functional change to the dialog itself.
        // Cosmic's default text-button metrics (height 32/space_l, padding
        // [0, 16]/space_s, font 14, line-height 20) bumped 15% per explicit
        // user direction, for a more prominent export cluster.
        let export_button = |label: String, message: Option<Message>| {
            widget::button::standard(label)
                .height(Length::Fixed(37.0))
                .padding([0.0, 18.0])
                .font_size(16)
                .line_height(23)
                .on_press_maybe(message)
        };
        let mut export_buttons: Vec<Element<'static, Message>> = vec![
            export_button(
                if self.djvu_available {
                    fl!("export-pdf-djvu")
                } else {
                    fl!("export-pdf")
                },
                (!self.busy && !self.document.is_empty())
                    .then_some(Message::OpenExportDialog(ExportDialogKind::Document)),
            )
            .into(),
            export_button(
                fl!("export-tiff"),
                (!self.busy && !self.document.is_empty())
                    .then_some(Message::OpenExportDialog(ExportDialogKind::Tiff)),
            )
            .into(),
            export_button(
                fl!("export-png"),
                (!self.busy && !self.document.is_empty())
                    .then_some(Message::OpenExportDialog(ExportDialogKind::Png)),
            )
            .into(),
            export_button(
                fl!("export-jpeg"),
                (!self.busy && !self.document.is_empty())
                    .then_some(Message::OpenExportDialog(ExportDialogKind::Jpeg)),
            )
            .into(),
        ];
        if self.ocr_available {
            export_buttons.push(
                export_button(
                    fl!("export-text"),
                    (!self.busy && !self.document.is_empty())
                        .then_some(Message::OpenExportDialog(ExportDialogKind::Text)),
                )
                .into(),
            );
        }
        let export_quick_row = widget::flex_row(export_buttons)
            .row_spacing(space_s)
            .column_spacing(space_s)
            .width(Length::Fill)
            .justify_content(widget::JustifyContent::CENTER);

        // Vertical-only, not `Direction::Both`: a scrollable with horizontal
        // scrolling enabled hands its content an *unbounded* width limit
        // (iced's `scrollable::layout` — horizontal scrolling means content
        // may be wider than the viewport, so it can't also be width-clamped
        // to it), which made every `Length::Fill` inside this sidebar
        // collapse to its natural minimum width instead of stretching —
        // the actual cause of the sidebar staying narrow after widening its
        // container (confirmed via an interactive screenshot: labels were
        // wrapping into a column a few characters wide despite a much wider
        // window). Nothing in this sidebar needs to scroll sideways.
        widget::container(
            widget::column::with_capacity(2)
                .push(
                    widget::scrollable(tools.width(Length::Fill))
                        .direction(cosmic::iced::widget::scrollable::Direction::Vertical(
                            cosmic::iced::widget::scrollable::Scrollbar::new(),
                        ))
                        .width(Length::Fill)
                        .height(Length::Fill),
                )
                .push(widget::divider::horizontal::default())
                .push(titled_card(
                    fl!("export-section"),
                    export_quick_row,
                    Length::Fill,
                ))
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::FillPortion(2))
        .height(Length::Fill)
        .into()
    }

    /// The PDF/DjVu metadata (Title/Author/Subject/Keywords) currently set
    /// in `Config`, as a `DocumentMetadata` ready to hand to `write_pdf`/
    /// `djvu::set_metadata` — `doc_keywords` is comma-separated in storage
    /// (a plain text field in the export modal), split and trimmed here.
    /// Subject falls back to Title when left empty (see
    /// `doc-subject-placeholder`, "Subject (= Title if empty)") — most
    /// scans don't need a distinct subject, and an empty one otherwise
    /// looked like the field was simply ignored by the exported file.
    fn document_metadata(&self) -> export::DocumentMetadata {
        export::DocumentMetadata {
            title: self.config.doc_title.clone(),
            author: self.config.doc_author.clone(),
            subject: effective_subject(&self.config.doc_subject, &self.config.doc_title),
            keywords: self
                .config
                .doc_keywords
                .split(',')
                .map(str::trim)
                .filter(|keyword| !keyword.is_empty())
                .map(str::to_string)
                .collect(),
        }
    }

    /// Records the current non-empty `doc_*` field values into their
    /// matching `_history` list (most-recent first, deduplicated, capped)
    /// — called once an export actually fires (`Message::ExportPdf`/
    /// `ExportDjvu`), not on every keystroke, matching when scantpaper's
    /// own suggestion lists grow (`dialog/save.py`'s `add_to_suggestions`,
    /// called from the same setters the save action itself uses).
    fn record_metadata_history(&mut self) {
        const MAX_HISTORY: usize = 10;
        fn record(history: &mut Vec<String>, value: &str) {
            if value.is_empty() {
                return;
            }
            history.retain(|past| past != value);
            history.insert(0, value.to_string());
            history.truncate(MAX_HISTORY);
        }
        let (title, author, subject, keywords) = (
            self.config.doc_title.clone(),
            self.config.doc_author.clone(),
            self.config.doc_subject.clone(),
            self.config.doc_keywords.clone(),
        );
        record(&mut self.config.doc_title_history, &title);
        record(&mut self.config.doc_author_history, &author);
        record(&mut self.config.doc_subject_history, &subject);
        record(&mut self.config.doc_keywords_history, &keywords);
        self.persist_config();
    }

    /// Writes the sticky export/scan settings (`Config`) to disk. The one
    /// path for every config write. Best-effort: a save failure shouldn't
    /// block the setting from taking effect for the rest of the session.
    /// It is logged, though, since otherwise the user would only find out
    /// next launch that profiles or paper sizes didn't stick.
    fn persist_config(&self) {
        if let Some(handler) = &self.config_handler
            && let Err(err) = self.config.write_entry(handler)
        {
            tracing::error!("failed to save settings: {err}");
        }
    }

    /// The scale factor the preview/crop-overlay is currently rendered at:
    /// the explicit `zoom` factor if set, otherwise the scale the last Fit
    /// layout computed (see `last_fit_scale`).
    fn zoom_scale(&self) -> f32 {
        self.zoom.unwrap_or_else(|| self.last_fit_scale.get())
    }

    /// Launches the default viewer/file-manager on `path` if the user has
    /// enabled "view after export". Best-effort, since this is a
    /// convenience on top of an export that already succeeded, but a
    /// failure is logged (e.g. no handler registered for the type).
    fn open_after_export(&self, path: &Path) {
        if self.config.view_after_export
            && let Err(err) = open::that_detached(path)
        {
            tracing::warn!("could not open {path:?} after export: {err}");
        }
    }

    /// The fallback export filename, used by `document_file_name` when the
    /// Title is empty: `filename_template` expanded against the current
    /// local date/time, plus `extension`.
    fn default_file_name(&self, extension: &str) -> String {
        format!(
            "{}.{extension}",
            expand_filename_template(&self.config.filename_template, chrono::Local::now())
        )
    }

    /// The default filename offered in every export's save dialog:
    /// the Title field (`doc-title-placeholder`, "Title (also default
    /// filename)"), sanitized for filesystem-unsafe characters — see
    /// `sanitize_title_for_file_name`. Falls back to `default_file_name`'s
    /// template-based name when the title is empty or sanitizes down to
    /// nothing, so an untitled export still gets a sensible name.
    fn document_file_name(&self, extension: &str) -> String {
        sanitize_title_for_file_name(&self.config.doc_title)
            .map(|stem| format!("{stem}.{extension}"))
            .unwrap_or_else(|| self.default_file_name(extension))
    }

    /// The `tesseract`/`ocrmypdf` `-l`/`--language` value for the current
    /// `selected_ocr_languages` selection. See `join_ocr_languages`.
    fn selected_ocr_language_string(&self) -> Option<String> {
        join_ocr_languages(&self.ocr_languages, &self.selected_ocr_languages)
    }

    fn can_scan(&self) -> bool {
        self.selected_device.is_some()
            && self.selected_mode.is_some()
            && self.selected_resolution.is_some()
    }

    /// Whether page/tool actions (bulk-select, and by extension anything
    /// gated the same way) should be enabled: a device is selected, or the
    /// document already has pages — the latter covers a resumed session,
    /// which needs no scanner at all to work with. Scan itself has its own
    /// separate, stricter gate (`can_scan`, which also requires mode/
    /// resolution) — this one is deliberately looser since it's not
    /// asking "can I scan right now," just "is there anything to act on
    /// or about to be."
    fn tools_enabled(&self) -> bool {
        self.selected_device.is_some() || !self.document.pages().is_empty()
    }

    fn build_scan_request(&self) -> Option<ScanRequest> {
        let device = self.devices.get(self.selected_device?)?;
        let mode = self.capabilities.modes.get(self.selected_mode?)?;
        let resolution = *self
            .capabilities
            .resolutions
            .get(self.selected_resolution?)?;
        let geometry = paper_geometry_for(
            self.selected_paper_size,
            self.capabilities.geometry_bounds_mm,
            &self.config.custom_papers,
        );
        Some(ScanRequest {
            device_name: device.name.clone(),
            mode: mode.clone(),
            resolution,
            geometry,
        })
    }

    /// Builds the per-format export-settings modal for `dialog()`'s
    /// `export_dialog` branch. `Document` covers both PDF and DjVu (see
    /// `ExportDialogKind`'s doc comment) — its two format buttons stand in
    /// for the usual single `primary_action`, with Cancel alongside them
    /// in `.control()` rather than `.secondary_action()`, since the dialog
    /// widget only exposes one slot for each.
    fn export_dialog_view(&self, kind: ExportDialogKind) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let filename_field = |extension: &str| {
            // The name the save dialog will actually offer: every export
            // names its file after the Title when one is set (log #52:
            // TIFF used to offer an old template name while PDF used the
            // title).
            let preview = self.document_file_name(extension);
            widget::column::with_capacity(3)
                .push(widget::text::body(fl!("filename-template")))
                .push(
                    widget::text_input(
                        fl!("filename-template-placeholder"),
                        &self.config.filename_template,
                    )
                    .on_input(Message::SetFilenameTemplate),
                )
                .push(widget::text::caption(fl!(
                    "filename-template-preview",
                    example = preview
                )))
                .spacing(space_s)
        };
        let view_after_export_checkbox = || {
            widget::checkbox(self.config.view_after_export)
                .label(fl!("view-after-export"))
                .on_toggle(Message::SetViewAfterExport)
        };
        let cancel_button =
            || widget::button::standard(fl!("cancel")).on_press(Message::CloseExportDialog);

        match kind {
            ExportDialogKind::Png => widget::dialog()
                .title(fl!("export-dialog-png-title"))
                .control(
                    widget::column::with_capacity(2)
                        .push(filename_field("png"))
                        .push(view_after_export_checkbox())
                        .spacing(space_s),
                )
                .primary_action(
                    widget::button::suggested(fl!("export-action"))
                        .on_press(Message::ExportImages(ImageExportFormat::Png)),
                )
                .secondary_action(cancel_button())
                .into(),

            ExportDialogKind::Jpeg => widget::dialog()
                .title(fl!("export-dialog-jpeg-title"))
                .control(
                    widget::column::with_capacity(3)
                        .push(filename_field("jpg"))
                        .push(
                            widget::row::with_capacity(2)
                                .push(widget::text::body(fl!("jpeg-quality")))
                                .push(widget::spin_button(
                                    self.config.jpeg_quality.to_string(),
                                    "jpeg quality",
                                    self.config.jpeg_quality,
                                    5,
                                    1,
                                    100,
                                    Message::SetJpegQuality,
                                ))
                                .spacing(space_s)
                                .align_y(Alignment::Center),
                        )
                        .push(view_after_export_checkbox())
                        .spacing(space_s),
                )
                .primary_action(widget::button::suggested(fl!("export-action")).on_press(
                    Message::ExportImages(ImageExportFormat::Jpeg {
                        quality: self.config.jpeg_quality,
                    }),
                ))
                .secondary_action(cancel_button())
                .into(),

            ExportDialogKind::Tiff => {
                let tiff_compression_labels: Vec<String> = TIFF_COMPRESSIONS
                    .iter()
                    .map(|compression| tiff_compression_label(*compression))
                    .collect();
                widget::dialog()
                    .title(fl!("export-dialog-tiff-title"))
                    .control(
                        widget::column::with_capacity(3)
                            .push(filename_field("tiff"))
                            .push(widget::dropdown::popup_dropdown(
                                tiff_compression_labels,
                                TIFF_COMPRESSIONS.iter().position(|compression| {
                                    *compression == self.config.tiff_compression
                                }),
                                |index| {
                                    Message::SetTiffCompression(
                                        TIFF_COMPRESSIONS.get(index).copied().unwrap_or_default(),
                                    )
                                },
                                cosmic::iced::window::Id::RESERVED,
                                Message::Surface,
                                |message| message,
                            ))
                            .push(view_after_export_checkbox())
                            .spacing(space_s),
                    )
                    .primary_action(
                        widget::button::suggested(fl!("export-action"))
                            .on_press(Message::ExportTiff),
                    )
                    .secondary_action(cancel_button())
                    .into()
            }

            ExportDialogKind::Text => widget::dialog()
                .title(fl!("export-dialog-text-title"))
                .control(
                    widget::column::with_capacity(2)
                        .push(filename_field("txt"))
                        .push(view_after_export_checkbox())
                        .spacing(space_s),
                )
                .primary_action(
                    widget::button::suggested(fl!("export-action")).on_press(Message::ExportText),
                )
                .secondary_action(cancel_button())
                .into(),

            ExportDialogKind::Document => {
                // No `filename_field` here, unlike the other dialogs: the
                // Title field below doubles as the filename source (see
                // `document_file_name`) instead of the free-standing
                // template field, since a PDF/DjVu's title is almost
                // always what the file should be named too.
                let mut fields = widget::column::with_capacity(8)
                    .push(text_input_with_suggestions(
                        fl!("doc-title-placeholder"),
                        &self.config.doc_title,
                        &self.config.doc_title_history,
                        Message::SetDocTitle,
                    ))
                    .push(text_input_with_suggestions(
                        fl!("doc-author-placeholder"),
                        &self.config.doc_author,
                        &self.config.doc_author_history,
                        Message::SetDocAuthor,
                    ))
                    .push(text_input_with_suggestions(
                        fl!("doc-subject-placeholder"),
                        &self.config.doc_subject,
                        &self.config.doc_subject_history,
                        Message::SetDocSubject,
                    ))
                    .push(text_input_with_suggestions(
                        fl!("doc-keywords-placeholder"),
                        &self.config.doc_keywords,
                        &self.config.doc_keywords_history,
                        Message::SetDocKeywords,
                    ))
                    .push(
                        widget::checkbox(self.config.pdf_downsample_enabled)
                            .label(fl!("pdf-downsample"))
                            .on_toggle(Message::SetPdfDownsampleEnabled),
                    )
                    .push(widget::spin_button(
                        self.config.pdf_downsample_dpi.to_string(),
                        "pdf downsample dpi",
                        self.config.pdf_downsample_dpi,
                        25,
                        1,
                        1200,
                        Message::SetPdfDownsampleDpi,
                    ))
                    .spacing(space_s);

                if self.qpdf_available {
                    fields = fields
                        .push(
                            widget::checkbox(self.config.pdf_encrypt_enabled)
                                .label(fl!("pdf-encrypt"))
                                .on_toggle(Message::SetPdfEncryptEnabled),
                        )
                        .push(
                            widget::text_input(
                                fl!("pdf-encrypt-password-placeholder"),
                                &self.pdf_encrypt_password,
                            )
                            .password()
                            .on_input(Message::SetPdfEncryptPassword),
                        );
                }

                fields = fields.push(view_after_export_checkbox());

                let mut actions = widget::row::with_capacity(3)
                    .push(
                        widget::button::suggested(fl!("export-as-pdf"))
                            .on_press(Message::ExportPdf),
                    )
                    .spacing(space_s);
                if self.djvu_available {
                    actions = actions.push(
                        widget::button::suggested(fl!("export-as-djvu"))
                            .on_press(Message::ExportDjvu),
                    );
                }
                actions = actions.push(cancel_button());

                widget::dialog()
                    .title(fl!("export-dialog-document-title"))
                    .control(fields.push(actions))
                    .into()
            }
        }
    }

    /// The `PAPER_FORMATS` + `config.custom_papers` entries that fit
    /// within the selected device's scan-area bounds. See
    /// `supported_paper_formats_for` (the free function this wraps) for
    /// the actual logic and its unit tests.
    fn supported_paper_formats(&self) -> Vec<PaperFormatRef<'_>> {
        supported_paper_formats_for(
            self.capabilities.geometry_bounds_mm,
            &self.config.custom_papers,
        )
    }

    /// `CommitNumericField` for one crop field: `edit` adjusts the
    /// selected page's crop (or the whole page, if none is set yet) given
    /// the page's rotated width/height, then it goes through `SetCrop`,
    /// which clamps the rect as a whole.
    fn commit_crop_field(
        &mut self,
        edit: impl FnOnce(&mut CropRect, u32, u32),
    ) -> Task<cosmic::Action<Message>> {
        let Some(index) = self.selected_page else {
            return Task::none();
        };
        let Some(current) = self.document.pages().get(index).map(|page| page.crop) else {
            return Task::none();
        };
        let Ok((max_w, max_h)) = self.document.rotated_dimensions(index) else {
            return Task::none();
        };
        let mut crop = current.unwrap_or(CropRect {
            x: 0,
            y: 0,
            width: max_w,
            height: max_h,
        });
        edit(&mut crop, max_w, max_h);
        cosmic::Application::update(self, Message::SetCrop(crop))
    }

    /// `CommitNumericField` for one adjustment field: `edit` changes the
    /// selected page's adjustments, then they go through `SetAdjustments`.
    fn commit_adjustment_field(
        &mut self,
        edit: impl FnOnce(&mut Adjustments),
    ) -> Task<cosmic::Action<Message>> {
        let Some(mut adjustments) = self
            .selected_page
            .and_then(|index| self.document.pages().get(index))
            .map(|page| page.adjustments)
        else {
            return Task::none();
        };
        edit(&mut adjustments);
        cosmic::Application::update(self, Message::SetAdjustments(adjustments))
    }

    /// Persists a completed scan as the document's next page. Runs on the
    /// UI thread synchronously: unlike the multi-second SANE calls (which go
    /// through `spawn_blocking`), a page's PNG write + manifest rename is a
    /// few local-disk milliseconds, not worth another round-trip through the
    /// blocking-task pool.
    fn add_scanned_page(&mut self, outcome: ScanOutcome) -> Task<cosmic::Action<Message>> {
        match self.document.add_page(&outcome.image) {
            Ok(()) => {
                let index = self.document.pages().len() - 1;
                self.selected_page = Some(index);
                let session = self
                    .document
                    .session_dir()
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.status = fl!(
                    "status-page-added",
                    page = (index + 1).to_string(),
                    session = session
                );
                if !outcome.warnings.is_empty() {
                    self.status.push_str(" — ");
                    self.status.push_str(&outcome.warnings.join("; "));
                }
                self.refresh_preview();
                self.refresh_thumbnails()
            }
            Err(err) => {
                self.status = fl!("status-error", message = err.to_string());
                Task::none()
            }
        }
    }

    /// Loads every page's fully-processed image, for export. See
    /// `load_all_pages` (the free function this wraps) for why a failed
    /// page fails the whole export rather than being silently dropped,
    /// and for its unit tests.
    fn load_all_pages(&self) -> Result<Vec<DynamicImage>, AppError> {
        load_all_pages(&self.document)
    }

    /// Bumps `thumbnail_generation` and resets `thumbnails` to loading
    /// placeholders sized to the current page count. The single seam every
    /// mutation site goes through — including the plain `thumbnails.clear()`
    /// a new/resumed session used to do directly — so a decode result from
    /// a since-superseded refresh can never land on a newer, differently
    /// laid-out document (see `thumbnail_generation`'s doc comment).
    fn invalidate_thumbnails(&mut self) -> u64 {
        self.thumbnail_generation += 1;
        self.thumbnails = vec![loading_thumbnail_handle(); self.document.pages().len()];
        // Any document mutation can change which pages a blank/dark scan
        // would match, or shift/remove the indices it's computing
        // against — bumped here too so a same-generation-otherwise scan
        // still in flight has its result discarded rather than applied
        // against a document that's since changed shape. See
        // `selection_generation`'s doc comment.
        self.selection_generation += 1;
        self.thumbnail_generation
    }

    /// Rebuilds `thumbnails` in the background. One `spawn_blocking` task
    /// decodes pages sequentially — deliberately not one task per page,
    /// since a page's decoded RGBA buffer is tens of MB and a large
    /// document would otherwise hold that many in flight at once, the
    /// exact memory regression this pipeline exists to avoid — and streams
    /// each result back as `Message::ThumbnailReady` as soon as it's
    /// ready, same `spawn_blocking` + channel shape as `StartScan`'s
    /// progress stream. The UI stays responsive throughout, and thumbnails
    /// fill in top-to-bottom rather than all appearing at once at the end.
    ///
    /// A page whose image can't be loaded still gets a (distinct, darker)
    /// placeholder handle rather than being dropped, so the list stays
    /// index-aligned with `document.pages()` (a dropped entry used to
    /// shift every later checkbox/image pairing). Export refuses to run on
    /// such a document (`load_all_pages`); this only degrades the preview.
    fn refresh_thumbnails(&mut self) -> Task<cosmic::Action<Message>> {
        let generation = self.invalidate_thumbnails();
        if self.document.pages().is_empty() {
            return Task::none();
        }

        let document = self.document.clone();
        let (tx, rx) = futures::channel::mpsc::unbounded();
        tokio::task::spawn_blocking(move || {
            for index in 0..document.pages().len() {
                let handle = match document.load_page_image(index) {
                    Ok(image) => to_thumbnail_handle(&image),
                    Err(err) => {
                        tracing::error!("failed to build thumbnail for page {}: {err}", index + 1);
                        error_thumbnail_handle()
                    }
                };
                let _ = tx.unbounded_send(Message::ThumbnailReady {
                    generation,
                    index,
                    handle,
                });
            }
        });
        cosmic::task::stream(rx)
    }

    /// Runs `matches` against every page's `PageStatistics` in the
    /// background (`Document::page_statistics` decodes the page fresh and
    /// walks every pixel twice — real work for a large document, not
    /// worth blocking the UI thread for) and replaces `selected_pages`
    /// with the full match set once the whole scan completes.
    ///
    /// Deliberately one shot, not incremental like `refresh_thumbnails`:
    /// the previous, synchronous version replaced `selected_pages`
    /// atomically, and an incremental per-page insert would risk leaving
    /// a *partial* selection behind if a document mutation invalidated
    /// the scan partway through — something the old code could never
    /// produce. Bumping `selection_generation` here, and again in
    /// `invalidate_thumbnails`, means a stale result is discarded whole
    /// rather than partially applied — see `selection_generation`'s doc
    /// comment.
    fn spawn_page_selection_scan(
        &mut self,
        matches: impl Fn(PageStatistics) -> bool + Send + 'static,
    ) -> Task<cosmic::Action<Message>> {
        self.selection_generation += 1;
        let generation = self.selection_generation;
        if self.document.pages().is_empty() {
            self.selected_pages.clear();
            return Task::none();
        }

        let document = self.document.clone();
        cosmic::task::future(async move {
            let matched = tokio::task::spawn_blocking(move || {
                (0..document.pages().len())
                    .filter(|&index| document.page_statistics(index).is_ok_and(&matches))
                    .collect()
            })
            .await
            .unwrap_or_default();
            Message::PageSelectionScanFinished {
                generation,
                matched,
            }
        })
    }

    fn refresh_preview(&mut self) {
        let base = self
            .selected_page
            .and_then(|index| self.document.load_page_base_image(index).ok());
        self.preview_size = base.as_ref().map(|image| (image.width(), image.height()));
        self.preview = base.as_ref().map(to_handle);
    }

    /// Updates the header and window titles.
    pub fn update_title(&mut self) -> Task<cosmic::Action<Message>> {
        if let Some(id) = self.core.main_window_id() {
            self.set_window_title(fl!("app-title"), id)
        } else {
            Task::none()
        }
    }
}

/// The "how to export this PDF" knobs read from the export-settings modal
/// — bundled since `export_with_optional_ocr` threading them as five
/// separate parameters alongside `pages`/`dpi`/`path` tripped clippy's
/// `too_many_arguments`.
struct PdfExportOptions<'a> {
    downsample_dpi: Option<f32>,
    metadata: &'a export::DocumentMetadata,
    ocr_language: Option<&'a str>,
    encrypt_password: Option<&'a str>,
    stored_text_layers: &'a [Option<Vec<TextWord>>],
}

/// Writes the image-only PDF, then optionally runs it through
/// `ocr::add_text_layer`. Either way `path` (the user's chosen export
/// target) is only ever written once, atomically, via a same-directory
/// temp-file-then-rename (matching `document.rs`'s manifest-write
/// pattern) — a failed OCR pass never leaves a partial file at `path` or
/// destroys a pre-existing file there.
fn export_with_optional_ocr(
    pages: &[DynamicImage],
    dpi: f32,
    path: &Path,
    options: &PdfExportOptions<'_>,
    on_progress: &mut dyn FnMut(ExportPhase, f32),
) -> Result<PathBuf, AppError> {
    let image_only = temp_sibling_path(path, "image");
    crate::export::write_pdf(
        pages,
        dpi,
        options.downsample_dpi,
        &image_only,
        options.metadata,
        options.stored_text_layers,
        &mut |fraction| {
            on_progress(ExportPhase::WritingPages, fraction);
        },
    )
    .map_err(|err| AppError::Export(Arc::new(err)))?;

    let unencrypted = if let Some(language) = options.ocr_language {
        let searchable = temp_sibling_path(path, "searchable");
        let ocr_result = ocr::add_text_layer(
            &image_only,
            &searchable,
            language,
            pages.len(),
            &mut |fraction| on_progress(ExportPhase::RunningOcr, fraction),
        );
        let _ = std::fs::remove_file(&image_only);
        ocr_result.map_err(|err| AppError::Ocr(Arc::new(err)))?;
        searchable
    } else {
        image_only
    };

    let Some(password) = options.encrypt_password else {
        std::fs::rename(&unencrypted, path).map_err(|err| AppError::Io(Arc::new(err)))?;
        return Ok(path.to_path_buf());
    };

    on_progress(ExportPhase::Encrypting, 0.0);
    let encrypted = temp_sibling_path(path, "encrypted");
    let encrypt_result = crate::export::encrypt_pdf(&unencrypted, &encrypted, password);
    let _ = std::fs::remove_file(&unencrypted);
    encrypt_result.map_err(|err| AppError::Export(Arc::new(err)))?;
    std::fs::rename(&encrypted, path).map_err(|err| AppError::Io(Arc::new(err)))?;
    Ok(path.to_path_buf())
}

/// Writes the DjVu document, then optionally embeds a text layer via
/// `djvu::add_text_layer` (an in-place mutation of the temp file, unlike
/// the PDF path's separate-output-file OCR step). Either way `path` is
/// only ever written once, atomically — a failed OCR pass never leaves a
/// partial file at `path` or destroys a pre-existing file there.
fn export_djvu_with_optional_ocr(
    pages: &[DynamicImage],
    dpi: f32,
    path: &Path,
    metadata: &export::DocumentMetadata,
    ocr_language: Option<&str>,
    stored_text_layers: &[Option<Vec<TextWord>>],
    on_progress: &mut dyn FnMut(ExportPhase, f32),
) -> Result<PathBuf, AppError> {
    let temp = temp_sibling_path(path, "djvu");
    djvu::write_djvu(pages, dpi, &temp, metadata, &mut |fraction| {
        on_progress(ExportPhase::WritingPages, fraction);
    })
    .map_err(|err| AppError::Djvu(Arc::new(err)))?;

    // `djvu::add_text_layer`'s own progress already blends its internal
    // OCR + per-page djvused-embed phases into one 0..1 fraction (see its
    // doc comment) — reported here under one `RunningOcr` label rather
    // than a third UI phase, since OCR dominates that fraction's wall
    // clock and the embed tail is fast.
    if let Some(language) = ocr_language
        && let Err(err) = djvu::add_text_layer(
            &temp,
            pages,
            dpi,
            language,
            stored_text_layers,
            &mut |fraction| {
                on_progress(ExportPhase::RunningOcr, fraction);
            },
        )
    {
        let _ = std::fs::remove_file(&temp);
        return Err(AppError::Djvu(Arc::new(err)));
    }

    std::fs::rename(&temp, path).map_err(|err| AppError::Io(Arc::new(err)))?;
    Ok(path.to_path_buf())
}

/// Expands `template` (a `chrono` strftime-style pattern, e.g.
/// `scan-%Y%m%d`) against `now`. `chrono`'s `DateTime::format(..).to_string()`
/// panics on an invalid/unrecognized `%` specifier (confirmed empirically —
/// its `Display` impl returns an `Err` that `ToString`'s blanket impl
/// unwraps) — since `template` comes from free-text user input, that's
/// validated first via `StrftimeItems::parse()`, falling back to the raw
/// template unmodified (still a usable filename stem) rather than crashing
/// the app on a stray or mistyped `%`.
fn expand_filename_template(template: &str, now: chrono::DateTime<chrono::Local>) -> String {
    if chrono::format::StrftimeItems::new(template)
        .parse()
        .is_err()
    {
        return template.to_string();
    }
    now.format(template).to_string()
}

/// The PDF/DjVu Subject metadata value to actually export: `subject` if
/// set, otherwise `title` (see `doc-subject-placeholder`, "Subject (=
/// Title if empty)").
fn effective_subject(subject: &str, title: &str) -> String {
    if subject.is_empty() {
        title.to_string()
    } else {
        subject.to_string()
    }
}

/// Sanitizes a document title into a filesystem-safe filename stem for
/// `AppModel::document_file_name` — strips `/ \ : * ? " < > |` and control
/// characters (the union of what POSIX and Windows/exFAT both reject,
/// since an exported file may end up copied across filesystems),
/// collapsing each run of stripped/whitespace characters to a single
/// space, then trims leading/trailing whitespace and dots (a bare
/// trailing dot is itself invalid on some filesystems). Returns `None`
/// when nothing usable is left, so the caller can fall back to a
/// template-based name instead of an empty one.
fn sanitize_title_for_file_name(title: &str) -> Option<String> {
    let mut result = String::with_capacity(title.len());
    let mut last_was_space = false;
    for c in title.chars() {
        let is_unsafe =
            matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control();
        if is_unsafe || c.is_whitespace() {
            if !last_was_space {
                result.push(' ');
            }
            last_was_space = true;
        } else {
            result.push(c);
            last_was_space = false;
        }
    }
    let trimmed = result.trim().trim_matches('.').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
mod thumbnail_update_probe {
    // Regression coverage for `apply_generational_update`, the seam
    // `Message::ThumbnailReady` goes through. Last session's M2 bug was
    // thumbnails shifting out of alignment with `document.pages()` via a
    // dropped `filter_map` entry; this is the same user-visible failure
    // mode (a background result landing at the wrong slot, or landing at
    // all after the document it was decoded for is gone) reintroduced by
    // a different mechanism — async delivery racing a delete/reorder or a
    // document swap.
    use super::apply_generational_update;

    #[test]
    fn a_current_generation_result_lands_at_its_index() {
        let mut items = vec![0, 0, 0];
        let applied = apply_generational_update(&mut items, 1, 1, 1, 42);
        assert!(applied);
        assert_eq!(items, vec![0, 42, 0]);
    }

    #[test]
    fn a_stale_generation_result_is_dropped() {
        // Simulates a decode task from a superseded refresh (the document
        // changed again before it finished) still delivering a message.
        let mut items = vec![0, 0, 0];
        let applied = apply_generational_update(&mut items, 2, 1, 1, 42);
        assert!(!applied);
        assert_eq!(
            items,
            vec![0, 0, 0],
            "a stale result must not overwrite a live slot"
        );
    }

    #[test]
    fn an_out_of_range_index_is_dropped_instead_of_panicking() {
        // Simulates a delete shrinking the vec while a same-generation
        // decode for a since-removed page's index is still in flight.
        let mut items = vec![0, 0, 0];
        let applied = apply_generational_update(&mut items, 1, 1, 5, 42);
        assert!(!applied);
        assert_eq!(items, vec![0, 0, 0]);
    }
}

#[cfg(test)]
mod parse_clamped_probe {
    // The commit path for every typeable numeric field funnels through
    // `parse_clamped` — pin the contract: parse, reject non-finite,
    // clamp rather than reject in-range-but-extreme input.
    use super::parse_clamped;

    #[test]
    fn plain_integers_and_floats_parse() {
        assert_eq!(parse_clamped("42", 0.0, 100.0), Some(42.0));
        assert_eq!(parse_clamped(" 7 ", 0.0, 100.0), Some(7.0));
        assert_eq!(parse_clamped("0.125", 0.0, 1.0), Some(0.125));
    }

    #[test]
    fn out_of_range_clamps_instead_of_reverting() {
        assert_eq!(parse_clamped("3000", 0.0, 255.0), Some(255.0));
        assert_eq!(parse_clamped("-10", 0.0, 255.0), Some(0.0));
    }

    #[test]
    fn unparseable_or_non_finite_is_none() {
        assert_eq!(parse_clamped("12px", 0.0, 255.0), None);
        assert_eq!(parse_clamped("", 0.0, 255.0), None);
        assert_eq!(parse_clamped("nan", 0.0, 255.0), None);
        assert_eq!(parse_clamped("inf", 0.0, 255.0), None);
    }
}

#[cfg(test)]
mod normalized_crop_rect_probe {
    // The crop drag's live-rect math: corners ordered regardless of drag
    // direction, size never zero, and the whole rect stays in the
    // coordinate space the callers already clamped points into.
    use super::normalized_crop_rect;

    #[test]
    fn drags_in_any_direction_normalize_to_positive_rects() {
        let a = normalized_crop_rect((10, 10), (50, 30));
        assert_eq!((a.x, a.y, a.width, a.height), (10, 10, 41, 21));
        let b = normalized_crop_rect((50, 30), (10, 10));
        assert_eq!((b.x, b.y, b.width, b.height), (10, 10, 41, 21));
    }

    #[test]
    fn zero_extent_drag_yields_a_one_pixel_rect() {
        let r = normalized_crop_rect((7, 9), (7, 9));
        assert_eq!((r.x, r.y, r.width, r.height), (7, 9, 1, 1));
    }
}

#[cfg(test)]
mod start_view_auto_skip_probe {
    // Pins the start view's auto-skip rule — a user-approved product
    // decision (skip only when exactly one device exists and nothing is
    // resumable; ask in every other case), not an implementation detail
    // free to drift.
    use super::start_view_auto_skips;

    #[test]
    fn one_device_and_nothing_resumable_skips() {
        assert!(start_view_auto_skips(1, 0));
    }

    #[test]
    fn a_lone_device_alongside_resumable_sessions_still_asks() {
        assert!(!start_view_auto_skips(1, 1));
        assert!(!start_view_auto_skips(1, 5));
    }

    #[test]
    fn zero_or_several_devices_still_ask() {
        assert!(!start_view_auto_skips(0, 0));
        assert!(!start_view_auto_skips(2, 0));
        assert!(!start_view_auto_skips(3, 2));
    }
}

#[cfg(test)]
mod page_selection_scan_probe {
    // Regression coverage for `apply_generational_replace`, the seam
    // `Message::PageSelectionScanFinished` goes through. Unlike
    // `apply_generational_update`'s per-slot writes, this seam exists
    // specifically to avoid ever exposing a *partial* selection — a
    // stale result must leave the target completely untouched, not
    // half-applied.
    use super::apply_generational_replace;
    use std::collections::HashSet;

    #[test]
    fn a_current_generation_result_replaces_the_target() {
        let mut selected: HashSet<usize> = [0].into_iter().collect();
        let matched: HashSet<usize> = [1, 2].into_iter().collect();
        let applied = apply_generational_replace(&mut selected, 3, 3, matched.clone());
        assert!(applied);
        assert_eq!(selected, matched);
    }

    #[test]
    fn a_stale_generation_result_is_dropped_without_touching_the_target() {
        // Simulates a document mutation (or a newer scan starting)
        // invalidating a scan whose result arrives after the fact — the
        // previous selection, whatever it was, must survive untouched
        // rather than being partially or wholly replaced by stale data.
        let mut selected: HashSet<usize> = [0, 4].into_iter().collect();
        let stale_matched: HashSet<usize> = [1, 2].into_iter().collect();
        let applied = apply_generational_replace(&mut selected, 4, 3, stale_matched);
        assert!(!applied);
        assert_eq!(
            selected,
            [0, 4].into_iter().collect(),
            "a stale result must not touch the existing selection, not even partially"
        );
    }
}

#[cfg(test)]
mod load_all_pages_probe {
    use super::{Document, load_all_pages};

    fn temp_base_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-load-all-pages-test-{}-{name}",
            std::process::id()
        ))
    }

    fn fixture_image() -> image::DynamicImage {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        image::open(fixture).expect("open fixture")
    }

    #[test]
    fn loads_every_page_in_order_on_the_happy_path() {
        let base_dir = temp_base_dir("happy");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("create document");
        document.add_page(&fixture_image()).expect("add page 1");
        document.add_page(&fixture_image()).expect("add page 2");

        let pages = load_all_pages(&document).expect("both pages should load");
        assert_eq!(pages.len(), 2);

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn a_missing_page_file_fails_the_whole_load_instead_of_silently_dropping_it() {
        // Regression test: `load_all_pages` used to be a `filter_map(...ok())`
        // that silently produced a shorter `Vec` when one page failed to
        // load, so every export (PDF/DjVu/images/TIFF/text) would silently
        // ship a document missing that page. Simulates a corrupted/missing
        // page file (e.g. disk issue between scan and export) by deleting
        // page 2's PNG straight off disk, bypassing `Document`'s own API.
        let base_dir = temp_base_dir("missing-file");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("create document");
        document.add_page(&fixture_image()).expect("add page 1");
        document.add_page(&fixture_image()).expect("add page 2");
        document.add_page(&fixture_image()).expect("add page 3");
        std::fs::remove_file(document.session_dir().join("0002.png"))
            .expect("delete page 2's file to simulate corruption");

        let result = load_all_pages(&document);
        match result {
            Err(super::AppError::PageLoadFailed { page: 2, .. }) => {}
            other => panic!(
                "expected AppError::PageLoadFailed {{ page: 2, .. }}, got {other:?} \
                 (a missing page file should fail the whole load, not silently return \
                 a 2-page Vec)"
            ),
        }

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}

#[cfg(test)]
mod paper_size_probe {
    use super::{
        CustomPaper, GeometryBoundsMm, PAPER_FORMATS, PaperFormatRef, paper_geometry_for,
        supported_paper_formats_for,
    };

    fn builtin_name_key(format: &PaperFormatRef) -> &'static str {
        match format {
            PaperFormatRef::Builtin(f) => f.name_key,
            PaperFormatRef::Custom(_) => panic!("expected a builtin format"),
        }
    }

    #[test]
    fn no_bounds_supports_no_paper_sizes() {
        assert!(supported_paper_formats_for(None, &[]).is_empty());
    }

    #[test]
    fn a4_scanner_supports_a4_and_letter_but_not_a3_or_legal() {
        // A4-sized flatbed: 210x297mm scan area, no left/top offset —
        // realistic for a common consumer scanner.
        let bounds = GeometryBoundsMm {
            min_tl_x: 0.0,
            min_tl_y: 0.0,
            max_br_x: 210.0,
            max_br_y: 297.0,
        };
        let names: Vec<&str> = supported_paper_formats_for(Some(bounds), &[])
            .iter()
            .map(builtin_name_key)
            .collect();
        assert_eq!(names, vec!["paper-a4"]);
    }

    #[test]
    fn tolerance_absorbs_rounding_just_under_the_exact_size() {
        // 0.5mm under A4's exact 210x297 should still count as "fits" —
        // matches scantpaper's PAPER_TOLERANCE (1mm) absorbing device
        // rounding, not a real physical constraint.
        let bounds = GeometryBoundsMm {
            min_tl_x: 0.0,
            min_tl_y: 0.0,
            max_br_x: 209.5,
            max_br_y: 296.5,
        };
        let names: Vec<&str> = supported_paper_formats_for(Some(bounds), &[])
            .iter()
            .map(builtin_name_key)
            .collect();
        assert_eq!(names, vec!["paper-a4"]);
    }

    #[test]
    fn a3_scanner_supports_every_default_format() {
        let bounds = GeometryBoundsMm {
            min_tl_x: 0.0,
            min_tl_y: 0.0,
            max_br_x: 297.0,
            max_br_y: 420.0,
        };
        assert_eq!(
            supported_paper_formats_for(Some(bounds), &[]).len(),
            PAPER_FORMATS.len()
        );
    }

    #[test]
    fn nonzero_minimum_top_left_offset_excludes_every_format() {
        // A device that can't scan flush to the top-left corner (min tl-x/y
        // > 0) can't honor scanrpaper's fixed l=0,t=0 built-in paper
        // formats at all, even with a generous bottom-right bound.
        let bounds = GeometryBoundsMm {
            min_tl_x: 5.0,
            min_tl_y: 5.0,
            max_br_x: 500.0,
            max_br_y: 500.0,
        };
        assert!(supported_paper_formats_for(Some(bounds), &[]).is_empty());
    }

    #[test]
    fn index_zero_is_manual_and_requests_no_geometry() {
        let bounds = GeometryBoundsMm {
            min_tl_x: 0.0,
            min_tl_y: 0.0,
            max_br_x: 297.0,
            max_br_y: 420.0,
        };
        assert!(paper_geometry_for(0, Some(bounds), &[]).is_none());
        assert!(paper_geometry_for(0, None, &[]).is_none());
    }

    #[test]
    fn nonzero_index_maps_to_the_matching_supported_format_in_list_order() {
        // A4-sized bounds support only A4 (see
        // `a4_scanner_supports_a4_and_letter_but_not_a3_or_legal`) — index
        // 1 is that single supported entry.
        let bounds = GeometryBoundsMm {
            min_tl_x: 0.0,
            min_tl_y: 0.0,
            max_br_x: 210.0,
            max_br_y: 297.0,
        };
        let geometry = paper_geometry_for(1, Some(bounds), &[]).expect("index 1 should resolve");
        assert_eq!(geometry.left_mm, 0.0);
        assert_eq!(geometry.top_mm, 0.0);
        assert_eq!(geometry.width_mm, 210.0);
        assert_eq!(geometry.height_mm, 297.0);
    }

    #[test]
    fn out_of_range_index_requests_no_geometry_instead_of_panicking() {
        // Can happen if a device switch shrinks the supported-format list
        // while a higher index was still selected from the previous device.
        let bounds = GeometryBoundsMm {
            min_tl_x: 0.0,
            min_tl_y: 0.0,
            max_br_x: 210.0,
            max_br_y: 297.0,
        };
        assert!(paper_geometry_for(99, Some(bounds), &[]).is_none());
    }

    #[test]
    fn custom_paper_with_offset_is_included_when_bounds_allow_it() {
        // A 40x40mm custom size anchored at (20, 20) needs a device whose
        // scan area reaches (60, 60), not just 40x40 from the origin —
        // proves the fit check accounts for a nonzero left/top offset, not
        // just width/height.
        let custom = CustomPaper {
            name: "Sticker".to_string(),
            width_mm: 40.0,
            height_mm: 40.0,
            left_mm: 20.0,
            top_mm: 20.0,
        };
        let too_small = GeometryBoundsMm {
            min_tl_x: 0.0,
            min_tl_y: 0.0,
            max_br_x: 50.0,
            max_br_y: 50.0,
        };
        assert!(
            supported_paper_formats_for(Some(too_small), std::slice::from_ref(&custom)).is_empty()
        );

        let big_enough = GeometryBoundsMm {
            min_tl_x: 0.0,
            min_tl_y: 0.0,
            max_br_x: 60.0,
            max_br_y: 60.0,
        };
        let geometry = paper_geometry_for(1, Some(big_enough), std::slice::from_ref(&custom))
            .expect("custom paper should resolve at index 1");
        assert_eq!(geometry.left_mm, 20.0);
        assert_eq!(geometry.top_mm, 20.0);
        assert_eq!(geometry.width_mm, 40.0);
        assert_eq!(geometry.height_mm, 40.0);
    }
}

#[cfg(test)]
mod filename_template_probe {
    use super::expand_filename_template;
    use chrono::TimeZone;

    fn fixed_now() -> chrono::DateTime<chrono::Local> {
        chrono::Local
            .with_ymd_and_hms(2026, 8, 17, 9, 5, 3)
            .unwrap()
    }

    #[test]
    fn plain_string_with_no_percent_codes_round_trips_unchanged() {
        assert_eq!(expand_filename_template("scan", fixed_now()), "scan");
    }

    #[test]
    fn strftime_codes_expand_against_the_given_time() {
        assert_eq!(
            expand_filename_template("scan-%Y%m%d-%H%M%S", fixed_now()),
            "scan-20260817-090503"
        );
    }

    #[test]
    fn invalid_percent_specifier_falls_back_to_the_raw_template_instead_of_panicking() {
        // `chrono`'s own formatter panics on `.to_string()` for a bad
        // specifier (confirmed empirically, see this function's doc
        // comment) — this test exists specifically to catch a regression
        // back to calling `.format(template).to_string()` unvalidated.
        assert_eq!(
            expand_filename_template("scan-%Q-bad", fixed_now()),
            "scan-%Q-bad"
        );
        assert_eq!(
            expand_filename_template("trailing-percent-%", fixed_now()),
            "trailing-percent-%"
        );
    }
}

#[cfg(test)]
mod effective_subject_probe {
    use super::effective_subject;

    #[test]
    fn empty_subject_falls_back_to_title() {
        assert_eq!(effective_subject("", "My Title"), "My Title");
    }

    #[test]
    fn non_empty_subject_is_used_as_is() {
        assert_eq!(effective_subject("My Subject", "My Title"), "My Subject");
    }

    #[test]
    fn both_empty_yields_empty() {
        assert_eq!(effective_subject("", ""), "");
    }
}

#[cfg(test)]
mod sanitize_title_for_file_name_probe {
    use super::sanitize_title_for_file_name;

    #[test]
    fn plain_title_passes_through_unchanged() {
        assert_eq!(
            sanitize_title_for_file_name("2026 Tax Return"),
            Some("2026 Tax Return".to_string())
        );
    }

    #[test]
    fn unsafe_characters_collapse_to_a_single_space() {
        assert_eq!(
            sanitize_title_for_file_name("Invoice: \"Q1/Q2\" <final>?"),
            Some("Invoice Q1 Q2 final".to_string())
        );
    }

    #[test]
    fn leading_trailing_whitespace_and_dots_are_trimmed() {
        assert_eq!(
            sanitize_title_for_file_name("  .Report.  "),
            Some("Report".to_string())
        );
    }

    #[test]
    fn empty_or_all_unsafe_title_returns_none() {
        assert_eq!(sanitize_title_for_file_name(""), None);
        assert_eq!(sanitize_title_for_file_name("   "), None);
        assert_eq!(sanitize_title_for_file_name("///:::"), None);
    }
}

#[cfg(test)]
mod ocr_language_selection_probe {
    use super::default_ocr_language_index;

    #[test]
    fn prefers_the_default_language_even_when_not_first_in_the_list() {
        let languages = vec!["deu".to_string(), "eng".to_string(), "spa".to_string()];
        assert_eq!(default_ocr_language_index(&languages), Some(1));
    }

    #[test]
    fn falls_back_to_the_first_language_when_the_default_is_not_installed() {
        let languages = vec!["deu".to_string(), "spa".to_string()];
        assert_eq!(default_ocr_language_index(&languages), Some(0));
    }

    #[test]
    fn selects_nothing_when_no_languages_are_installed() {
        assert_eq!(default_ocr_language_index(&[]), None);
    }
}

#[cfg(test)]
mod join_ocr_languages_probe {
    use super::join_ocr_languages;
    use std::collections::HashSet;

    #[test]
    fn no_selection_is_none() {
        let languages = vec!["eng".to_string(), "deu".to_string()];
        assert_eq!(join_ocr_languages(&languages, &HashSet::new()), None);
    }

    #[test]
    fn single_selection_is_just_that_code() {
        let languages = vec!["eng".to_string(), "deu".to_string()];
        assert_eq!(
            join_ocr_languages(&languages, &HashSet::from([0])),
            Some("eng".to_string())
        );
    }

    #[test]
    fn multiple_selections_join_in_list_order_regardless_of_selection_order() {
        let languages = vec!["eng".to_string(), "deu".to_string(), "spa".to_string()];
        assert_eq!(
            join_ocr_languages(&languages, &HashSet::from([2, 0])),
            Some("eng+spa".to_string())
        );
    }

    #[test]
    fn out_of_range_indices_are_silently_dropped() {
        let languages = vec!["eng".to_string()];
        assert_eq!(
            join_ocr_languages(&languages, &HashSet::from([0, 99])),
            Some("eng".to_string())
        );
        assert_eq!(join_ocr_languages(&languages, &HashSet::from([99])), None);
    }
}

#[cfg(test)]
mod page_selection_probe {
    use super::{even_page_indices, inverted_selection, odd_page_indices};
    use std::collections::HashSet;

    #[test]
    fn odd_pages_are_1_based_so_index_0_is_odd() {
        assert_eq!(odd_page_indices(5), HashSet::from([0, 2, 4]));
    }

    #[test]
    fn even_pages_are_the_complement_within_the_document() {
        assert_eq!(even_page_indices(5), HashSet::from([1, 3]));
    }

    #[test]
    fn odd_and_even_partition_every_page_with_no_overlap() {
        let odd = odd_page_indices(7);
        let even = even_page_indices(7);
        assert!(odd.is_disjoint(&even));
        assert_eq!(odd.union(&even).count(), 7);
    }

    #[test]
    fn empty_document_selects_nothing_for_either_parity() {
        assert!(odd_page_indices(0).is_empty());
        assert!(even_page_indices(0).is_empty());
    }

    #[test]
    fn invert_selects_exactly_the_complement() {
        let selected = HashSet::from([0, 2]);
        assert_eq!(inverted_selection(5, &selected), HashSet::from([1, 3, 4]));
    }

    #[test]
    fn inverting_an_empty_selection_selects_every_page() {
        assert_eq!(
            inverted_selection(3, &HashSet::new()),
            HashSet::from([0, 1, 2])
        );
    }

    #[test]
    fn inverting_a_full_selection_selects_nothing() {
        assert!(inverted_selection(3, &HashSet::from([0, 1, 2])).is_empty());
    }
}

/// A hidden, PID-unique temp path next to `path` (same directory, so the
/// later `rename` is atomic on the same filesystem).
fn temp_sibling_path(path: &Path, suffix: &str) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("scan.pdf");
    path.with_file_name(format!(".{file_name}.{suffix}-{}.tmp", std::process::id()))
}

/// Writes a multi-page TIFF via `temp_sibling_path`-then-rename, the same
/// single-file atomicity as `export_with_optional_ocr`/
/// `export_djvu_with_optional_ocr`.
fn export_tiff(
    pages: &[DynamicImage],
    path: &Path,
    compression: export::TiffCompression,
) -> Result<PathBuf, AppError> {
    let temp = temp_sibling_path(path, "tiff");
    export::write_tiff(pages, &temp, compression).map_err(|err| AppError::Export(Arc::new(err)))?;
    std::fs::rename(&temp, path).map_err(|err| AppError::Io(Arc::new(err)))?;
    Ok(path.to_path_buf())
}

/// OCRs every page (`ocr::extract_text`) and concatenates the results into
/// one plain-text file, form-feed-separated between pages (`pdftotext`'s
/// own page-separator convention, so the output stays consistent with
/// what running `pdftotext` on the PDF/DjVu export would itself produce).
/// Same temp-sibling-then-rename atomicity as the other export paths.
fn export_text(
    pages: &[DynamicImage],
    dpi: f32,
    language: &str,
    path: &Path,
) -> Result<PathBuf, AppError> {
    let mut text = String::new();
    for (index, image) in pages.iter().enumerate() {
        if index > 0 {
            text.push('\x0c');
        }
        let page_text =
            ocr::extract_text(image, dpi, language).map_err(|err| AppError::Ocr(Arc::new(err)))?;
        text.push_str(&page_text);
    }

    let temp = temp_sibling_path(path, "text");
    std::fs::write(&temp, text).map_err(|err| AppError::Io(Arc::new(err)))?;
    std::fs::rename(&temp, path).map_err(|err| AppError::Io(Arc::new(err)))?;
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod export_ocr {
    use super::{PdfExportOptions, export_with_optional_ocr};
    use crate::export;

    /// Confirms `export_with_optional_ocr` never leaves a partial file at
    /// the destination when OCR fails, and that the happy path produces a
    /// searchable PDF at exactly the target path with no leftover temp
    /// files — the crash-safety property the temp-then-rename design
    /// exists for. No real scanner needed.
    #[test]
    fn atomic_export_leaves_no_partial_or_leftover_files() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture).unwrap();
        let dir =
            std::env::temp_dir().join(format!("scanrpaper-export-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // Happy path with OCR.
        let target = dir.join("out.pdf");
        let options = PdfExportOptions {
            downsample_dpi: None,
            metadata: &export::DocumentMetadata::default(),
            ocr_language: Some("eng"),
            encrypt_password: None,
            stored_text_layers: &[],
        };
        let result = export_with_optional_ocr(
            std::slice::from_ref(&image),
            200.0,
            &target,
            &options,
            &mut |_, _| {},
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(target.exists());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("out.pdf")]);
        println!("happy path: only out.pdf remains: {leftovers:?}");

        // Failure path: bogus language code should make ocrmypdf fail, and
        // the target must not exist (never written) or be corrupted.
        let target2 = dir.join("fail.pdf");
        let options = PdfExportOptions {
            downsample_dpi: None,
            metadata: &export::DocumentMetadata::default(),
            ocr_language: Some("not-a-real-lang"),
            encrypt_password: None,
            stored_text_layers: &[],
        };
        let result = export_with_optional_ocr(&[image], 200.0, &target2, &options, &mut |_, _| {});
        assert!(result.is_err());
        assert!(
            !target2.exists(),
            "target must not exist after a failed OCR pass"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            leftovers,
            vec![std::ffi::OsString::from("out.pdf")],
            "failed OCR pass must not leave temp files behind"
        );
        println!("failure path: no partial/leftover files, target untouched");

        // Happy path with encryption (no OCR this time): same atomicity
        // guarantee must hold for the encrypt-then-rename step too.
        let image_for_encrypt = image::open(fixture).unwrap();
        let target3 = dir.join("encrypted.pdf");
        let options = PdfExportOptions {
            downsample_dpi: None,
            metadata: &export::DocumentMetadata::default(),
            ocr_language: None,
            encrypt_password: Some("s3cr3t"),
            stored_text_layers: &[],
        };
        let mut phases_seen = Vec::new();
        let result = export_with_optional_ocr(
            std::slice::from_ref(&image_for_encrypt),
            200.0,
            &target3,
            &options,
            &mut |phase, _| phases_seen.push(phase),
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(target3.exists());
        assert!(
            phases_seen.contains(&super::ExportPhase::Encrypting),
            "expected an Encrypting phase notification (gaps.md #1), got {phases_seen:?}"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        let mut leftovers = leftovers;
        leftovers.sort();
        assert_eq!(
            leftovers,
            vec![
                std::ffi::OsString::from("encrypted.pdf"),
                std::ffi::OsString::from("out.pdf"),
            ],
            "encrypted export must leave exactly its target file, no temps"
        );
        println!("encryption happy path: only encrypted.pdf added: {leftovers:?}");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The real point of `gaps.md` #10's PDF export wiring, exercised
    /// end to end through the actual export entry point (not just
    /// `write_pdf` in isolation): a 2-page document where page 1 has a
    /// stored (corrected) `text_layer` and page 2 has none must, after a
    /// real `--skip-text`-driven `ocrmypdf` pass, come out with page 1's
    /// correction intact *and* page 2 still genuinely fresh-OCR'd — not
    /// silently dropped by `--skip-text`, and not overwritten either.
    #[test]
    fn a_stored_text_layer_survives_skip_text_while_the_other_page_still_gets_fresh_ocr() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "scanrpaper-export-skiptext-probe-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let target = dir.join("mixed.pdf");
        let corrected = vec![crate::document::TextWord {
            text: "XCORRECTEDX".to_string(),
            x: 20,
            y: 20,
            width: 200,
            height: 60,
            confidence: 99.0,
        }];
        let stored_text_layers = vec![Some(corrected), None];
        let options = PdfExportOptions {
            downsample_dpi: None,
            metadata: &export::DocumentMetadata::default(),
            ocr_language: Some("eng"),
            encrypt_password: None,
            stored_text_layers: &stored_text_layers,
        };
        let result = export_with_optional_ocr(
            &[image.clone(), image],
            200.0,
            &target,
            &options,
            &mut |_, _| {},
        );
        assert!(result.is_ok(), "{result:?}");

        let output = std::process::Command::new("pdftotext")
            .arg(&target)
            .arg("-")
            .output()
            .expect("run pdftotext");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains("XCORRECTEDX"),
            "page 1's stored correction must survive, got {text:?}"
        );
        assert!(
            text.to_uppercase().contains("HELLO"),
            "page 2 must still be genuinely fresh-OCR'd, got {text:?}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod export_djvu {
    use super::export_djvu_with_optional_ocr;
    use crate::export;

    /// Same crash-safety property as `export_ocr`'s test, for the DjVu
    /// path: `export_djvu_with_optional_ocr` never leaves a partial file
    /// at the destination when the text-layer pass fails, and the happy
    /// path produces a searchable DjVu at exactly the target path with no
    /// leftover temp files. No real scanner needed.
    #[test]
    fn atomic_export_leaves_no_partial_or_leftover_files() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocr-sample.png");
        let image = image::open(fixture).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "scanrpaper-djvu-export-probe-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // Happy path with OCR.
        let target = dir.join("out.djvu");
        let result = export_djvu_with_optional_ocr(
            std::slice::from_ref(&image),
            200.0,
            &target,
            &export::DocumentMetadata::default(),
            Some("eng"),
            &[],
            &mut |_, _| {},
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(target.exists());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("out.djvu")]);
        println!("happy path: only out.djvu remains: {leftovers:?}");

        // Failure path: bogus language code should make the OCR step
        // fail, and the target must not exist (never written).
        let target2 = dir.join("fail.djvu");
        let result = export_djvu_with_optional_ocr(
            &[image],
            200.0,
            &target2,
            &export::DocumentMetadata::default(),
            Some("not-a-real-lang"),
            &[],
            &mut |_, _| {},
        );
        assert!(result.is_err());
        assert!(
            !target2.exists(),
            "target must not exist after a failed OCR pass"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            leftovers,
            vec![std::ffi::OsString::from("out.djvu")],
            "failed OCR pass must not leave temp files behind"
        );
        println!("failure path: no partial/leftover files, target untouched");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A tooltipped icon button, shared by the header toolbar and the left
/// sidebar's page-ops row.
fn icon_button(
    name: &'static str,
    tooltip: String,
) -> widget::button::IconButton<'static, Message> {
    widget::button::icon(icon::from_name(name)).tooltip(tooltip)
}

/// Bulk-selection helpers (all/none/invert/odd/even) plus a bulk-delete
/// button, above the thumbnail list they act on — separate from
/// `page_ops_row`'s single-page rotate/move/delete, which keeps acting on
/// `selected_page` only. Text buttons, not icons: the bundled Cosmic icon
/// theme only ships `edit-select-all-symbolic`, not equivalents for
/// none/invert/odd/even, and relying on icons that may not resolve on
/// every user's system was judged worse than short text labels for a
/// first pass (see `gaps.md` #9).
fn selection_row(
    space_s: u16,
    selected_count: usize,
    tools_enabled: bool,
    blank_threshold: f32,
    dark_threshold: f32,
    drafts: &NumericDrafts,
) -> Element<'static, Message> {
    // `flex_row` wraps buttons onto multiple lines as needed, instead of
    // the fixed-width `row` + horizontal-`scrollable` this used to be —
    // at the sidebar's actual width that combination clipped most of
    // these rows rather than scrolling them usably (confirmed via an
    // interactive screenshot: "Blank thr…" cut off mid-label, later rows
    // overlapping the thumbnail list below). Disabled (not hidden) when
    // `tools_enabled` is false — see `AppModel::tools_enabled`'s doc
    // comment for what that means and why.
    let helpers_row: Element<'static, Message> = widget::flex_row(vec![
        widget::button::standard(fl!("select-all"))
            .on_press_maybe(tools_enabled.then_some(Message::SelectAllPages))
            .into(),
        widget::button::standard(fl!("select-none"))
            .on_press_maybe(tools_enabled.then_some(Message::SelectNoPages))
            .into(),
        widget::button::standard(fl!("select-invert"))
            .on_press_maybe(tools_enabled.then_some(Message::InvertSelection))
            .into(),
        widget::button::standard(fl!("select-odd"))
            .on_press_maybe(tools_enabled.then_some(Message::SelectOddPages))
            .into(),
        widget::button::standard(fl!("select-even"))
            .on_press_maybe(tools_enabled.then_some(Message::SelectEvenPages))
            .into(),
        widget::button::standard(fl!("select-blank"))
            .on_press_maybe(tools_enabled.then_some(Message::SelectBlankPages))
            .into(),
        widget::button::standard(fl!("select-dark"))
            .on_press_maybe(tools_enabled.then_some(Message::SelectDarkPages))
            .into(),
    ])
    .row_spacing(space_s)
    .column_spacing(space_s)
    .width(Length::Fill)
    .into();

    // Blank/dark thresholds, 0.0..=1.0 — same scale and defaults as
    // scantpaper's own "Blank threshold"/"Dark threshold" preferences
    // (see `Document::page_statistics`'s doc comment for why this is
    // normalized rather than a literal 0-255 port). Each on its own row
    // — a `flex_row` sharing one line for both wrapped its label onto a
    // line by itself at the sidebar's actual width, reading as more
    // broken than a deliberate two-row layout.
    let thresholds_row: Element<'static, Message> = widget::column::with_capacity(2)
        .push(
            widget::row::with_capacity(2)
                .push(widget::text::body(fl!("blank-threshold")))
                .push(numeric_field(
                    space_s,
                    NumericField::BlankThreshold,
                    format!("{blank_threshold:.3}"),
                    drafts.get(&NumericField::BlankThreshold),
                    Some(Message::SetBlankThreshold(
                        (blank_threshold - 0.005).max(0.0),
                    )),
                    Some(Message::SetBlankThreshold(
                        (blank_threshold + 0.005).min(1.0),
                    )),
                ))
                .spacing(space_s)
                .align_y(Alignment::Center),
        )
        .push(
            widget::row::with_capacity(2)
                .push(widget::text::body(fl!("dark-threshold")))
                .push(numeric_field(
                    space_s,
                    NumericField::DarkThreshold,
                    format!("{dark_threshold:.3}"),
                    drafts.get(&NumericField::DarkThreshold),
                    Some(Message::SetDarkThreshold((dark_threshold - 0.01).max(0.0))),
                    Some(Message::SetDarkThreshold((dark_threshold + 0.01).min(1.0))),
                ))
                .spacing(space_s)
                .align_y(Alignment::Center),
        )
        .spacing(space_s)
        .into();

    widget::column::with_capacity(3)
        .push(helpers_row)
        .push(thresholds_row)
        .push(
            widget::button::destructive(fl!("delete-selected", count = selected_count))
                .width(Length::Fill)
                .on_press_maybe(
                    (selected_count > 0)
                        .then_some(Message::AskDeletePages(PageDeleteTarget::Selected)),
                ),
        )
        .spacing(space_s)
        .into()
}

/// Reorder for the selected page — grouped with the page list and
/// thumbnails at the bottom of the left sidebar, since these act on
/// whichever page is selected in that list. Disabled, not hidden, when
/// nothing is selected, so the row doesn't jump around. Rotate/Delete used
/// to live here too; they moved to the center preview's toolbar (see
/// `preview_toolbar`) since they act on and are more naturally discovered
/// right next to the page they affect, rather than in a sidebar list of
/// thumbnails.
fn move_page_row(
    space_s: u16,
    selected: Option<usize>,
    page_count: usize,
) -> Element<'static, Message> {
    let sized =
        |name: &'static str, tooltip: String| icon_button(name, tooltip).icon_size(ICON_SIZE);

    widget::row::with_capacity(2)
        .push(
            sized("go-up-symbolic", fl!("move-page-up")).on_press_maybe(
                selected
                    .filter(|&index| index > 0)
                    .map(|_| Message::MovePageUp),
            ),
        )
        .push(
            sized("go-down-symbolic", fl!("move-page-down")).on_press_maybe(
                selected
                    .filter(|&index| index + 1 < page_count)
                    .map(|_| Message::MovePageDown),
            ),
        )
        .spacing(space_s)
        .align_y(Alignment::Center)
        .into()
}

/// Rotate/Delete plus the zoom controls, centered below the page preview —
/// Rotate/Delete moved here from the left sidebar's page-ops row (see
/// `move_page_row`'s doc comment) since they act on the page being
/// previewed right above them, and grouping every per-page-preview action
/// in one toolbar reads more clearly than splitting it between the sidebar
/// and the preview itself. Every action here is an icon button, including
/// "actual size" (`zoom-original-symbolic`) — it used to be a `standard`
/// text button reading "100%", which stood out as chrome-heavy next to
/// every other icon-only glyph in the row (confirmed via an interactive
/// screenshot); the live scale readout next to Zoom Out/In is the only
/// plain text left, since it's a running value rather than an action.
fn preview_toolbar(
    space_s: u16,
    selected: Option<usize>,
    zoom: Option<f32>,
) -> Element<'static, Message> {
    let sized =
        |name: &'static str, tooltip: String| icon_button(name, tooltip).icon_size(ICON_SIZE);

    widget::row::with_capacity(8)
        .push(
            sized("object-rotate-left-symbolic", fl!("rotate-left"))
                .on_press_maybe(selected.map(|_| Message::RotatePage { clockwise: false })),
        )
        .push(
            sized("object-rotate-right-symbolic", fl!("rotate-right"))
                .on_press_maybe(selected.map(|_| Message::RotatePage { clockwise: true })),
        )
        .push(
            sized("edit-delete-symbolic", fl!("delete-page")).on_press_maybe(
                selected.map(|_| Message::AskDeletePages(PageDeleteTarget::Current)),
            ),
        )
        .push(widget::divider::vertical::default().height(Length::Fixed(24.0)))
        .push(sized("zoom-out-symbolic", fl!("zoom-out")).on_press(Message::ZoomOut))
        // In Fit mode the label says so rather than showing a percentage:
        // the fit scale is only known at layout time, after this toolbar
        // is built, so a number here would lag a resize by one frame.
        // Fixed width, centered, so the buttons on either side don't
        // shift as the label changes between "Fit", "50%" and "400%".
        .push(
            widget::text::body(match zoom {
                Some(scale) => format!("{:.0}%", scale * 100.0),
                None => fl!("zoom-fit"),
            })
            .width(Length::Fixed(48.0))
            .align_x(Horizontal::Center),
        )
        .push(sized("zoom-in-symbolic", fl!("zoom-in")).on_press(Message::ZoomIn))
        .push(sized("zoom-fit-best-symbolic", fl!("zoom-fit")).on_press(Message::ZoomFit))
        .push(
            // Not an icon: `zoom-original-symbolic` (the Cosmic icon
            // theme's own asset, not a rendering glitch) is literally a
            // "1" glyph inside a small frame — visually crude and
            // inconsistent with the magnifying-glass-style icons around
            // it (confirmed via an interactive screenshot). A borderless
            // "1:1" text glyph reads as part of the same icon row without
            // needing an icon asset that doesn't really exist here.
            widget::button::text("1:1")
                .tooltip(fl!("zoom-actual-size"))
                .on_press(Message::ZoomActualSize),
        )
        .spacing(space_s)
        .align_y(Alignment::Center)
        .into()
}

/// A standalone toggle button for one of the right sidebar's collapsible
/// per-page tool sections (crop/adjustments/split/unpaper/text-layer) — the
/// button is always shown, its option panel only when expanded (see
/// `Message::ToggleCropPanel`/`ToggleAdjustmentsPanel`/`ToggleUnpaperPanel`).
/// Carries an open/closed glyph (▸/▾) so a collapsed section reads as
/// collapsed rather than looking like a plain action button with no
/// indication anything is hidden underneath.
fn section_toggle(label: String, is_open: bool, message: Message) -> Element<'static, Message> {
    let glyph = if is_open { "▾" } else { "▸" };
    widget::button::standard(format!("{label} {glyph}"))
        .on_press(message)
        .into()
}

/// Right-aligns a panel's "execute" action (Split/Apply/Run OCR) — the
/// control that actually does something to the page, as opposed to the
/// live-updating fields above it — so it reads as a distinct, deliberate
/// step at the end of the panel rather than just another left-aligned
/// row blending into the option list.
fn panel_action_row<'a>(action: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    widget::container(action.into())
        .width(Length::Fill)
        .align_x(Horizontal::Right)
        .into()
}

/// Parses user-typed text as a finite number clamped into
/// `min..=max`. `None` = unparseable — the caller keeps the previous
/// value and drops the draft rather than guessing what "1e999" or "12px"
/// meant. Integral callers round the result.
fn parse_clamped(text: &str, min: f64, max: f64) -> Option<f64> {
    let value: f64 = text.trim().parse().ok()?;
    value.is_finite().then(|| value.clamp(min, max))
}

/// Index of `target` in `resolutions`, or of the closest listed value
/// (the lower one on a tie) when it isn't listed exactly; `None` only
/// for an empty list. A profile saved against another device, or a
/// device whose range doesn't include 300 dpi, then still gets a
/// sensible resolution, not entry 0 or nothing.
fn nearest_resolution(resolutions: &[i32], target: i32) -> Option<usize> {
    resolutions
        .iter()
        .enumerate()
        .min_by_key(|&(_, &dpi)| (dpi.abs_diff(target), dpi))
        .map(|(index, _)| index)
}

/// `parse_clamped` for a whole-pixel field: rounds, and since the clamp
/// bounds are themselves `u32`, the cast back can't truncate or wrap.
fn parse_clamped_u32(text: &str, min: u32, max: u32) -> Option<u32> {
    parse_clamped(text, f64::from(min), f64::from(max)).map(|value| value.round() as u32)
}

/// The live rect for a crop drag from `anchor` to `point` (both
/// image-space): corners ordered, size always at least 1px so a
/// click-without-drag still yields a visible (if tiny) rect — the
/// minimum-size guard on release, not this helper, filters accidents.
fn normalized_crop_rect(anchor: (u32, u32), point: (u32, u32)) -> CropRect {
    CropRect {
        x: anchor.0.min(point.0),
        y: anchor.1.min(point.1),
        width: anchor.0.abs_diff(point.0) + 1,
        height: anchor.1.abs_diff(point.1) + 1,
    }
}

/// Releases below this size (in image-space px per axis) are treated as
/// accidental clicks, not crop intents — a click shouldn't shrink the
/// crop to nothing.
const MIN_CROP_DRAG_PX: u32 = 4;

/// A numeric control the user can type into: `[−] [text input] [+]`.
/// libcosmic's `spin_button` renders its value as a static label —
/// clicking it does nothing, so reaching a value not on the step grid
/// meant dozens of clicks — so every main-window numeric control gets a
/// real text entry, keeping ± steppers (precomputed by the caller, which
/// owns the value/step/range math) for nudging. Typed text lands in
/// `AppModel::numeric_drafts` via `SetNumericDraft` and is committed on
/// Enter via `CommitNumericField`; until then the input shows the draft,
/// otherwise the formatted current value.
fn numeric_field<'a>(
    space_s: u16,
    field: NumericField,
    value_display: String,
    draft: Option<&String>,
    step_down: Option<Message>,
    step_up: Option<Message>,
) -> Element<'a, Message> {
    let text = draft.cloned().unwrap_or(value_display);
    widget::row::with_capacity(3)
        .push(widget::button::standard("−").on_press_maybe(step_down))
        .push(
            widget::text_input("", text)
                // Wide enough for the largest value each field range
                // can hold (e.g. "-255", "1000", "0.005"), narrow enough
                // that two fields plus labels fit the sidebar row.
                .width(Length::Fixed(76.0))
                .on_input(move |value| Message::SetNumericDraft(field, value))
                .on_submit(move |_| Message::CommitNumericField(field)),
        )
        .push(widget::button::standard("+").on_press_maybe(step_up))
        .spacing(space_s)
        .align_y(Alignment::Center)
        .into()
}

/// The shared cosmic-settings-style card look: the theme's component
/// background — one step elevated from the window background, the same
/// shade libcosmic's own card widget uses for its default `card_1` — plus
/// a 1px divider border, so grouped controls read as one obvious block
/// instead of floating directly on the window.
fn card_container_style(theme: &cosmic::Theme) -> widget::container::Style {
    let cosmic = theme.cosmic();
    widget::container::Style {
        background: Some(cosmic.background(false).component.hover.into()),
        border: Border {
            color: cosmic.bg_component_divider().into(),
            width: 1.0,
            radius: cosmic.corner_radii.radius_m.into(),
        },
        ..Default::default()
    }
}

/// Wraps an expanded panel's content in a card — the open/closed glyph on
/// its `section_toggle` says a section is open, but gave no visual
/// grouping to *which* controls belong to it once several sections were
/// open at once (confirmed via an interactive screenshot:
/// crop/adjustments/split all open at once read as one undifferentiated
/// list). A 1px border alone grouped them but still read flat; the shaded
/// card (`card_container_style`) makes each panel's extent obvious.
fn card_frame<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    widget::container(content.into())
        .padding(cosmic::theme::spacing().space_s)
        .class(cosmic::theme::Container::custom(card_container_style))
        .into()
}

/// A titled card for top-level control groups (top bar, export cluster):
/// a small heading above the group's controls, the whole thing shaded via
/// `card_container_style`. `width` is the card's own — `Length::Fill` for
/// groups that should claim the full row (Scanner, Export), `Length::
/// Shrink` for ones sized to their controls (Sessions, Profiles).
fn titled_card<'a>(
    title: String,
    content: impl Into<Element<'a, Message>>,
    width: Length,
) -> Element<'a, Message> {
    widget::container(
        widget::column::with_capacity(2)
            .push(widget::text::title4(title))
            .push(content.into())
            .spacing(cosmic::theme::spacing().space_xs),
    )
    .padding(cosmic::theme::spacing().space_s)
    .width(width)
    .class(cosmic::theme::Container::custom(card_container_style))
    .into()
}

/// "Refresh" isn't destructive (red) or a primary action (blue) — it's a
/// heads-up that the device list is about to change — so it gets cosmic's
/// dedicated `warning_button` palette instead, which no `theme::Button`
/// variant exposes directly (only Standard/Suggested/Destructive/Text/
/// Link/Transparent do); `Button::Custom` is the fleet's own way to reach
/// a theme component the enum doesn't cover (see e.g. cosmic-files'
/// `tab::button_style`).
fn warning_button_style() -> cosmic::theme::Button {
    fn style(cosmic: &cosmic::cosmic_theme::Theme, color: Color) -> widget::button::Style {
        let mut style = widget::button::Style::new();
        style.background = Some(Background::Color(color));
        style.text_color = Some(cosmic.warning_button.on.into());
        style.border_radius = cosmic.corner_radii.radius_xl.into();
        style
    }

    cosmic::theme::Button::Custom {
        active: Box::new(|_focused, theme| {
            let cosmic = theme.cosmic();
            style(cosmic, cosmic.warning_button.base.into())
        }),
        disabled: Box::new(|theme| {
            let cosmic = theme.cosmic();
            style(cosmic, cosmic.warning_button.base.into())
        }),
        hovered: Box::new(|_focused, theme| {
            let cosmic = theme.cosmic();
            style(cosmic, cosmic.warning_button.hover.into())
        }),
        pressed: Box::new(|_focused, theme| {
            let cosmic = theme.cosmic();
            style(cosmic, cosmic.warning_button.pressed.into())
        }),
    }
}

/// A text input for a metadata field (`ExportDialogKind::Document`'s
/// Title/Author/Subject/Keywords), with a filtered-as-you-type dropdown of
/// `history` entries underneath — scantpaper's own save dialog offers the
/// same per-field entry-completion (`dialog/save.py`'s `_meta_*_widget`s).
/// No standalone "autocomplete text input" widget exists in libcosmic, so
/// this composes the two widgets already proven reliable this session:
/// `text_input` for typing, and the layer-shell-backed `popup_dropdown`
/// (not the in-scene `dropdown()` — see this session's Wayland fix) for
/// picking a suggestion, which fires the same `make_message` the text
/// input's own `on_input` uses. The dropdown only appears once there's a
/// non-empty match, so an empty/fresh field or one with no history shows
/// just the input.
///
/// The returned tree has the **same shape on every keystroke** — always
/// `column[text_input, slot]`, the slot holding either the dropdown or an
/// empty `Space`. iced matches widget state to widgets by position and
/// type, so returning a bare `text_input` when there were no matches and
/// a `column` when there were swapped the widget at that position the
/// moment the first letter was typed (or a match appeared/disappeared),
/// discarding the input's state — focus included. That was the "loses
/// focus on every letter" bug.
fn text_input_with_suggestions<'a>(
    placeholder: String,
    value: &'a str,
    history: &'a [String],
    make_message: fn(String) -> Message,
) -> Element<'a, Message> {
    let input = widget::text_input(placeholder, value).on_input(make_message);
    let matches = suggestion_matches(value, history);
    let slot: Element<'a, Message> = if matches.is_empty() {
        widget::Space::new()
            .width(Length::Shrink)
            .height(Length::Fixed(0.0))
            .into()
    } else {
        let space_s = cosmic::theme::spacing().space_s;
        widget::container(
            widget::dropdown::popup_dropdown(
                matches.clone(),
                None,
                move |index| make_message(matches.get(index).cloned().unwrap_or_default()),
                cosmic::iced::window::Id::RESERVED,
                Message::Surface,
                |message| message,
            )
            .placeholder(fl!("suggestions-placeholder")),
        )
        .padding(cosmic::iced::Padding {
            top: f32::from(space_s),
            ..cosmic::iced::Padding::ZERO
        })
        .into()
    };
    widget::column::with_capacity(2)
        .push(input)
        .push(slot)
        .into()
}

/// Up to 8 `history` entries containing `value` (case-insensitive),
/// excluding an exact repeat of `value` itself. Empty `value` → none: the
/// dropdown only appears once the user has started typing.
fn suggestion_matches(value: &str, history: &[String]) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    let needle = value.to_lowercase();
    history
        .iter()
        .filter(|past| past.as_str() != value && past.to_lowercase().contains(&needle))
        .take(8)
        .cloned()
        .collect()
}

/// A `widget::dropdown` when `items` is non-empty, otherwise a plain body
/// label naming why it's empty (e.g. "No scanner detected") — an empty
/// `widget::dropdown` renders as a blank, unlabeled chevron stub with no
/// indication of what's missing (confirmed via a real screenshot in
/// `engineering-log.md` #22). Same pattern the resume-session dropdown
/// (`view()`'s `resume_widget`) already used; generalized here so every
/// dropdown that can legitimately be empty (device/mode/resolution,
/// profile, OCR language) gets the same treatment instead of duplicating
/// the if/else at each call site.
fn dropdown_or_placeholder(
    items: Vec<String>,
    selected: Option<usize>,
    placeholder: String,
    on_selected: impl Fn(usize) -> Message + Send + Sync + 'static,
) -> Element<'static, Message> {
    if items.is_empty() {
        widget::text::body(placeholder).into()
    } else {
        // `widget::dropdown`'s in-scene iced overlay is unreliable under
        // Wayland (needed several clicks to open, closed inconsistently —
        // confirmed interactively). cosmic-settings never uses it; every
        // dropdown there goes through `popup_dropdown`, which opens a real
        // layer-shell popup surface instead of an iced overlay, so input
        // routes through the compositor like any other window. `parent_id`
        // is accepted but unused by every cosmic-settings call site either
        // (always passed as `Id::RESERVED`), and since `Message` here is
        // already the app's top-level message there's nothing to map.
        widget::dropdown::popup_dropdown(
            items,
            selected,
            on_selected,
            cosmic::iced::window::Id::RESERVED,
            Message::Surface,
            |message| message,
        )
        .into()
    }
}

/// Applies one background result tagged with the generation it was
/// produced for, dropping it instead if it's stale (superseded by a later
/// `invalidate_thumbnails` call) or out of range (a delete/reorder raced
/// ahead of it and shrank the vec). Returns whether it was applied.
/// Generic over `T` — not `widget::image::Handle` specifically — purely so
/// this seam is unit-testable without needing `Handle` equality; the only
/// real caller is `Message::ThumbnailReady`.
fn apply_generational_update<T>(
    items: &mut [T],
    current_generation: u64,
    message_generation: u64,
    index: usize,
    value: T,
) -> bool {
    if message_generation != current_generation {
        return false;
    }
    let Some(slot) = items.get_mut(index) else {
        return false;
    };
    *slot = value;
    true
}

/// Applies one whole-value background result tagged with the generation
/// it was computed for, dropping it instead if stale (superseded by a
/// later `spawn_page_selection_scan` call or document mutation). Returns
/// whether it was applied. A separate function from
/// `apply_generational_update` rather than a shared abstraction over
/// both: that one targets one slot in a slice by index, this one
/// replaces the whole target in one atomic write — deliberately, so a
/// stale scan can never leave `selected_pages` holding a partial result
/// (see `spawn_page_selection_scan`'s doc comment). The only real caller
/// is `Message::PageSelectionScanFinished`.
fn apply_generational_replace<T>(
    target: &mut T,
    current_generation: u64,
    message_generation: u64,
    value: T,
) -> bool {
    if message_generation != current_generation {
        return false;
    }
    *target = value;
    true
}

/// The start view's auto-skip rule: with exactly one discovered device
/// and nothing resumable, there is nothing to ask — `DevicesLoaded`
/// selects the device and dismisses the start view outright. Any other
/// combination (zero or several devices; a lone device alongside
/// resumable sessions) leaves the choice to the start view. Kept a pure
/// function so the rule — a user-approved product decision, not an
/// implementation detail — is pinned by test.
fn start_view_auto_skips(device_count: usize, resumable_count: usize) -> bool {
    device_count == 1 && resumable_count == 0
}

/// Updates the resumable-session list when `resumed` becomes the open
/// session: `resumed` leaves the list, and `outgoing` (the session being
/// left, when it has pages) goes to the front. Removing first means a swap
/// never pushes the list over `MAX_RESUMABLE_SESSIONS`, so it can't make
/// `cap_resumable_sessions` delete the oldest session from disk.
fn swap_resumable_session(
    sessions: &mut Vec<std::path::PathBuf>,
    resumed: &std::path::Path,
    outgoing: Option<std::path::PathBuf>,
) {
    sessions.retain(|dir| dir != resumed);
    if let Some(outgoing) = outgoing {
        sessions.insert(0, outgoing);
        cap_resumable_sessions(sessions);
    }
}

/// Adds `.extension` to a save path whose name doesn't already end in it
/// (case-insensitive; `.jpeg` counts as `jpg` and `.tif` as `tiff`), so a
/// name typed without one ("receipt") still gets a usable file (log #52).
/// If that longer name already exists, the path is returned unchanged:
/// the file chooser's overwrite prompt only covered the name as typed, so
/// appending must never replace a file the user wasn't asked about.
fn with_default_extension(path: std::path::PathBuf, extension: &str) -> std::path::PathBuf {
    let has_extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case(extension)
                || (extension == "jpg" && ext.eq_ignore_ascii_case("jpeg"))
                || (extension == "tiff" && ext.eq_ignore_ascii_case("tif"))
        });
    if has_extension {
        return path;
    }
    let Some(name) = path.file_name() else {
        return path;
    };
    let mut name = name.to_os_string();
    name.push(".");
    name.push(extension);
    let candidate = path.with_file_name(name);
    if candidate.exists() { path } else { candidate }
}

/// "Vendor Model" for each device, with the SANE device name added in
/// parentheses when two devices would otherwise read the same: one
/// scanner reachable through two backends (USB and eSCL, say) or two
/// units of one model were indistinguishable (log #52).
fn device_labels(devices: &[crate::sane::DeviceInfo]) -> Vec<String> {
    let plain: Vec<String> = devices
        .iter()
        .map(|d| format!("{} {}", d.vendor, d.model))
        .collect();
    plain
        .iter()
        .zip(devices)
        .map(|(label, device)| {
            if plain.iter().filter(|other| *other == label).count() > 1 {
                format!("{label} ({})", device.name)
            } else {
                label.clone()
            }
        })
        .collect()
}

fn to_handle(image: &DynamicImage) -> widget::image::Handle {
    let rgba = image.to_rgba8();
    widget::image::Handle::from_rgba(rgba.width(), rgba.height(), rgba.into_raw())
}

fn to_thumbnail_handle(image: &DynamicImage) -> widget::image::Handle {
    let rgba = thumbnail_rgba(image);
    widget::image::Handle::from_rgba(rgba.width(), rgba.height(), rgba.into_raw())
}

/// The page scaled to fit a `THUMBNAIL_SIZE` square, keeping its shape.
/// `DynamicImage::thumbnail`, not `imageops::thumbnail`: the latter resizes
/// to exactly the size given, which squashed every non-square page (any
/// A4 scan) into a square (log #52).
fn thumbnail_rgba(image: &DynamicImage) -> image::RgbaImage {
    image.thumbnail(THUMBNAIL_SIZE, THUMBNAIL_SIZE).to_rgba8()
}

fn solid_thumbnail_handle(gray: u8) -> widget::image::Handle {
    widget::image::Handle::from_rgba(
        THUMBNAIL_SIZE,
        THUMBNAIL_SIZE,
        vec![gray; (THUMBNAIL_SIZE as usize) * (THUMBNAIL_SIZE as usize) * 4],
    )
}

/// A lighter-gray stand-in shown for a page whose thumbnail hasn't
/// finished decoding yet — see `refresh_thumbnails`. Deliberately distinct
/// from `error_thumbnail_handle`'s darker gray: unlike the old synchronous
/// version, "still loading" is now a real, persistent, user-visible state,
/// not just an instant before a decode result — conflating it with "failed
/// to load" would make a slow page indistinguishable from a broken one.
fn loading_thumbnail_handle() -> widget::image::Handle {
    solid_thumbnail_handle(200)
}

/// A darker-gray stand-in for a page whose image couldn't be loaded — see
/// `refresh_thumbnails` for why a placeholder, not a dropped entry.
fn error_thumbnail_handle() -> widget::image::Handle {
    solid_thumbnail_handle(120)
}

/// The page preview at a fixed display width, with the current crop
/// rectangle and (when the split panel is open) a divider line drawn on
/// top (scaled from image-pixel space to display space) — a live,
/// non-interactive visual check for the numeric crop/split inputs beside
/// it. No drag/pointer handling for either overlay. Both share one
/// `Stack` (rather than each building their own `Stack` around a second
/// copy of the image) since two separately-stacked images would render
/// the page twice, once per overlay.
#[allow(clippy::too_many_arguments)]
fn page_overlay(
    handle: &widget::image::Handle,
    base_w: u32,
    base_h: u32,
    crop: CropRect,
    scale: f32,
    split_line: Option<(SplitDirection, u32)>,
    crop_drag_enabled: bool,
    drag_rect: Option<CropRect>,
) -> Element<'static, Message> {
    let display_w = base_w as f32 * scale;
    let display_h = base_h as f32 * scale;

    let image_widget = widget::image(handle.clone())
        .width(Length::Fixed(display_w))
        .height(Length::Fixed(display_h));

    // While a drag is in progress its live rect replaces the committed
    // one — the red outline tracks the cursor, and the committed crop
    // only changes on release (above `MIN_CROP_DRAG_PX`).
    let shown = drag_rect.unwrap_or(crop);

    let rect = cosmic::iced::widget::container(
        widget::Space::new()
            .width(Length::Fixed((shown.width as f32 * scale).max(1.0)))
            .height(Length::Fixed((shown.height as f32 * scale).max(1.0))),
    )
    .style(|_theme| cosmic::iced::widget::container::Style {
        border: Border {
            color: Color::from_rgb(1.0, 0.2, 0.2),
            width: 2.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    });

    let positioned_crop = cosmic::iced::widget::container(rect)
        .width(Length::Fixed(display_w))
        .height(Length::Fixed(display_h))
        .padding(cosmic::iced::Padding {
            top: shown.y as f32 * scale,
            left: shown.x as f32 * scale,
            right: 0.0,
            bottom: 0.0,
        });

    let mut stack = Stack::new().push(image_widget).push(positioned_crop);

    if let Some((direction, position)) = split_line {
        const LINE_THICKNESS: f32 = 2.0;
        let position = position as f32 * scale;
        let line = cosmic::iced::widget::container(widget::Space::new()).style(|_theme| {
            cosmic::iced::widget::container::Style {
                background: Some(Color::from_rgb(0.2, 0.6, 1.0).into()),
                ..Default::default()
            }
        });
        let (line, padding) = match direction {
            SplitDirection::Vertical => (
                line.width(Length::Fixed(LINE_THICKNESS))
                    .height(Length::Fixed(display_h)),
                cosmic::iced::Padding {
                    top: 0.0,
                    left: position,
                    right: 0.0,
                    bottom: 0.0,
                },
            ),
            SplitDirection::Horizontal => (
                line.width(Length::Fixed(display_w))
                    .height(Length::Fixed(LINE_THICKNESS)),
                cosmic::iced::Padding {
                    top: position,
                    left: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                },
            ),
        };
        let positioned_line = cosmic::iced::widget::container(line)
            .width(Length::Fixed(display_w))
            .height(Length::Fixed(display_h))
            .padding(padding);
        stack = stack.push(positioned_line);
    }

    // Crop-panel-open only: dragging on the preview draws a new crop
    // rect. iced's `mouse_area` gives no position on press/release (its
    // `on_press`/`on_release` are static messages), so the anchor comes
    // from the first `on_move` after the press and the release commits
    // whatever rect the last move produced. `on_move`'s `Point` is
    // widget-relative (`cursor.position_in(layout.bounds())`), so
    // dividing by `scale` yields image-space pixels directly. The
    // crosshair cursor advertises the tool while the panel is open.
    if crop_drag_enabled {
        return widget::mouse_area(stack)
            .interaction(cosmic::iced::mouse::Interaction::Crosshair)
            .on_press(Message::CropDragPressed)
            .on_release(Message::CropDragReleased)
            .on_move(move |point| {
                let x = (point.x.max(0.0) / scale) as u32;
                let y = (point.y.max(0.0) / scale) as u32;
                Message::CropDragMoved(
                    x.min(base_w.saturating_sub(1)),
                    y.min(base_h.saturating_sub(1)),
                )
            })
            .into();
    }

    stack.into()
}

/// Numeric x/y/width/height crop controls, clamped to the page's rotated
/// (pre-crop) dimensions. Two rows (x/y, then width/height) rather than
/// one — four label+numeric-field pairs plus a button don't fit a
/// fixed-width sidebar as a single row. Each field is typeable (see
/// `numeric_field`); the ± steppers step by `STEP`, clamped.
fn crop_controls_row(
    space_s: u16,
    base_w: u32,
    base_h: u32,
    crop: CropRect,
    drafts: &NumericDrafts,
) -> Element<'static, Message> {
    const STEP: u32 = 10;
    let max_w = base_w.max(1);
    let max_h = base_h.max(1);

    let xy_row = widget::row::with_capacity(4)
        .push(widget::text::body("X"))
        .push(numeric_field(
            space_s,
            NumericField::CropX,
            crop.x.to_string(),
            drafts.get(&NumericField::CropX),
            Some(Message::SetCrop(CropRect {
                x: crop.x.saturating_sub(STEP),
                ..crop
            })),
            Some(Message::SetCrop(CropRect {
                x: (crop.x + STEP).min(max_w.saturating_sub(1)),
                ..crop
            })),
        ))
        .push(widget::text::body("Y"))
        .push(numeric_field(
            space_s,
            NumericField::CropY,
            crop.y.to_string(),
            drafts.get(&NumericField::CropY),
            Some(Message::SetCrop(CropRect {
                y: crop.y.saturating_sub(STEP),
                ..crop
            })),
            Some(Message::SetCrop(CropRect {
                y: (crop.y + STEP).min(max_h.saturating_sub(1)),
                ..crop
            })),
        ))
        .spacing(space_s)
        .align_y(Alignment::Center);

    let wh_row = widget::row::with_capacity(4)
        .push(widget::text::body("W"))
        .push(numeric_field(
            space_s,
            NumericField::CropWidth,
            crop.width.to_string(),
            drafts.get(&NumericField::CropWidth),
            Some(Message::SetCrop(CropRect {
                width: crop.width.saturating_sub(STEP).max(1),
                ..crop
            })),
            Some(Message::SetCrop(CropRect {
                width: (crop.width + STEP).min(max_w),
                ..crop
            })),
        ))
        .push(widget::text::body("H"))
        .push(numeric_field(
            space_s,
            NumericField::CropHeight,
            crop.height.to_string(),
            drafts.get(&NumericField::CropHeight),
            Some(Message::SetCrop(CropRect {
                height: crop.height.saturating_sub(STEP).max(1),
                ..crop
            })),
            Some(Message::SetCrop(CropRect {
                height: (crop.height + STEP).min(max_h),
                ..crop
            })),
        ))
        .spacing(space_s)
        .align_y(Alignment::Center);

    widget::column::with_capacity(3)
        .push(xy_row)
        .push(wh_row)
        .push(widget::button::standard(fl!("clear-crop")).on_press(Message::ClearCrop))
        .spacing(space_s)
        .into()
}

/// One toggle button per installed OCR language — libcosmic has no
/// multi-select dropdown widget, and tesseract/ocrmypdf both accept
/// `+`-joined multi-language codes (confirmed directly against both), so
/// multiple languages are just multiple buttons in the `Suggested` state
/// at once, the same visual pattern already used for the split panel's
/// Vertical/Horizontal direction buttons. Falls back to the
/// `no-ocr-languages` placeholder text when nothing is installed.
fn ocr_language_toggle_row(
    space_s: u16,
    languages: &[String],
    selected: &HashSet<usize>,
) -> Element<'static, Message> {
    if languages.is_empty() {
        return widget::text::body(fl!("no-ocr-languages")).into();
    }
    let buttons: Vec<Element<'static, Message>> = languages
        .iter()
        .enumerate()
        .map(|(index, language)| {
            widget::button::standard(language.clone())
                .class(if selected.contains(&index) {
                    cosmic::theme::Button::Suggested
                } else {
                    cosmic::theme::Button::Standard
                })
                .on_press(Message::ToggleOcrLanguage(index))
                .into()
        })
        .collect();
    widget::flex_row(buttons)
        .row_spacing(space_s)
        .column_spacing(space_s)
        .width(Length::Fill)
        .into()
}

/// Direction toggle + typeable position field for the split panel,
/// mirroring `crop_controls_row`'s numeric-field-first approach (see
/// `gaps.md` #8) — the draggable divider is still future work, just the
/// live `page_overlay` line plus this. `max` is the current axis length
/// (page width for `Vertical`, height for `Horizontal`), already
/// resolved by the caller since it depends on which direction is
/// selected.
fn split_controls_row(
    space_s: u16,
    direction: SplitDirection,
    position: u32,
    max: u32,
    drafts: &NumericDrafts,
) -> Element<'static, Message> {
    let direction_row = widget::row::with_capacity(2)
        .push(
            widget::button::standard(fl!("split-vertical"))
                .class(if direction == SplitDirection::Vertical {
                    cosmic::theme::Button::Suggested
                } else {
                    cosmic::theme::Button::Standard
                })
                .on_press(Message::SetSplitDirection(SplitDirection::Vertical)),
        )
        .push(
            widget::button::standard(fl!("split-horizontal"))
                .class(if direction == SplitDirection::Horizontal {
                    cosmic::theme::Button::Suggested
                } else {
                    cosmic::theme::Button::Standard
                })
                .on_press(Message::SetSplitDirection(SplitDirection::Horizontal)),
        )
        .spacing(space_s);

    let position_row = widget::row::with_capacity(2)
        .push(widget::text::body(fl!("split-position")))
        .push(numeric_field(
            space_s,
            NumericField::SplitPosition,
            position.to_string(),
            drafts.get(&NumericField::SplitPosition),
            Some(Message::SetSplitPosition(
                position.saturating_sub(10).max(1),
            )),
            Some(Message::SetSplitPosition(
                (position + 10).min(max.saturating_sub(1).max(1)),
            )),
        ))
        .spacing(space_s)
        .align_y(Alignment::Center);

    widget::column::with_capacity(3)
        .push(direction_row)
        .push(position_row)
        .push(panel_action_row(
            widget::button::suggested(fl!("split-apply")).on_press(Message::SplitPage),
        ))
        .spacing(space_s)
        .into()
}

/// Brightness/contrast/negate/unsharpen/threshold controls. Each control
/// sends the whole updated `Adjustments`, matching `Message::SetAdjustments`.
fn adjustments_panel(
    space_s: u16,
    adjustments: Adjustments,
    drafts: &NumericDrafts,
) -> Element<'static, Message> {
    let (unsharpen_sigma, unsharpen_threshold) = adjustments.unsharpen.unwrap_or((1.0, 5));
    let threshold_cutoff = adjustments.threshold.unwrap_or(128);

    let brightness_row = widget::row::with_capacity(2)
        .push(widget::text::body(fl!("brightness")))
        .push(numeric_field(
            space_s,
            NumericField::Brightness,
            adjustments.brightness.to_string(),
            drafts.get(&NumericField::Brightness),
            Some(Message::SetAdjustments(Adjustments {
                brightness: adjustments.brightness.saturating_sub(5),
                ..adjustments
            })),
            Some(Message::SetAdjustments(Adjustments {
                brightness: (adjustments.brightness + 5).min(255),
                ..adjustments
            })),
        ))
        .spacing(space_s)
        .align_y(Alignment::Center);

    let contrast_row = widget::row::with_capacity(2)
        .push(widget::text::body(fl!("contrast")))
        .push(numeric_field(
            space_s,
            NumericField::Contrast,
            format!("{:.0}", adjustments.contrast),
            drafts.get(&NumericField::Contrast),
            Some(Message::SetAdjustments(Adjustments {
                contrast: (adjustments.contrast - 5.0).max(-100.0),
                ..adjustments
            })),
            Some(Message::SetAdjustments(Adjustments {
                contrast: (adjustments.contrast + 5.0).min(100.0),
                ..adjustments
            })),
        ))
        .spacing(space_s)
        .align_y(Alignment::Center);

    let negate_row = widget::row::with_capacity(1).push(
        widget::checkbox(adjustments.negate)
            .label(fl!("negate"))
            .on_toggle(move |negate| {
                Message::SetAdjustments(Adjustments {
                    negate,
                    ..adjustments
                })
            }),
    );

    // Checkbox on its own line, the two spin_buttons on a second line below
    // — checkbox+label+2 spin_buttons on one row doesn't fit a fixed-width
    // sidebar (confirmed by an interactive screenshot: the second
    // spin_button's "+" was clipped at the sidebar edge).
    let unsharpen_row = widget::column::with_capacity(2)
        .push(
            widget::checkbox(adjustments.unsharpen.is_some())
                .label(fl!("unsharpen"))
                .on_toggle(move |enabled| {
                    Message::SetAdjustments(Adjustments {
                        unsharpen: enabled.then_some((unsharpen_sigma, unsharpen_threshold)),
                        ..adjustments
                    })
                }),
        )
        .push(
            widget::row::with_capacity(2)
                .push(numeric_field(
                    space_s,
                    NumericField::UnsharpenSigma,
                    format!("{unsharpen_sigma:.1}"),
                    drafts.get(&NumericField::UnsharpenSigma),
                    Some(Message::SetAdjustments(Adjustments {
                        unsharpen: Some(((unsharpen_sigma - 0.5).max(0.0), unsharpen_threshold)),
                        ..adjustments
                    })),
                    Some(Message::SetAdjustments(Adjustments {
                        unsharpen: Some(((unsharpen_sigma + 0.5).min(10.0), unsharpen_threshold)),
                        ..adjustments
                    })),
                ))
                .push(numeric_field(
                    space_s,
                    NumericField::UnsharpenThreshold,
                    unsharpen_threshold.to_string(),
                    drafts.get(&NumericField::UnsharpenThreshold),
                    Some(Message::SetAdjustments(Adjustments {
                        unsharpen: Some((unsharpen_sigma, (unsharpen_threshold - 5).max(0))),
                        ..adjustments
                    })),
                    Some(Message::SetAdjustments(Adjustments {
                        unsharpen: Some((unsharpen_sigma, (unsharpen_threshold + 5).min(255))),
                        ..adjustments
                    })),
                ))
                .spacing(space_s)
                .align_y(Alignment::Center),
        )
        .spacing(space_s);

    let threshold_row = widget::row::with_capacity(2)
        .push(
            widget::checkbox(adjustments.threshold.is_some())
                .label(fl!("threshold"))
                .on_toggle(move |enabled| {
                    Message::SetAdjustments(Adjustments {
                        threshold: enabled.then_some(threshold_cutoff),
                        ..adjustments
                    })
                }),
        )
        .push(numeric_field(
            space_s,
            NumericField::ThresholdCutoff,
            threshold_cutoff.to_string(),
            drafts.get(&NumericField::ThresholdCutoff),
            Some(Message::SetAdjustments(Adjustments {
                threshold: Some(threshold_cutoff.saturating_sub(5)),
                ..adjustments
            })),
            Some(Message::SetAdjustments(Adjustments {
                threshold: Some(threshold_cutoff.saturating_add(5)),
                ..adjustments
            })),
        ))
        .spacing(space_s)
        .align_y(Alignment::Center);

    widget::column::with_capacity(5)
        .push(brightness_row)
        .push(contrast_row)
        .push(negate_row)
        .push(unsharpen_row)
        .push(threshold_row)
        .spacing(space_s)
        .into()
}

/// A row of four "left/top/right/bottom" edge checkboxes, used for both
/// deskew-scan-direction and border-align — each toggle sends the whole
/// updated `Edges` through `on_change`.
fn edges_row<'a>(
    space_s: u16,
    edges: Edges,
    on_change: impl Fn(Edges) -> Message + Clone + 'static,
) -> Element<'a, Message> {
    let with_left = {
        let on_change = on_change.clone();
        widget::checkbox(edges.left)
            .label(fl!("edge-left"))
            .on_toggle(move |left| on_change(Edges { left, ..edges }))
    };
    let with_top = {
        let on_change = on_change.clone();
        widget::checkbox(edges.top)
            .label(fl!("edge-top"))
            .on_toggle(move |top| on_change(Edges { top, ..edges }))
    };
    let with_right = {
        let on_change = on_change.clone();
        widget::checkbox(edges.right)
            .label(fl!("edge-right"))
            .on_toggle(move |right| on_change(Edges { right, ..edges }))
    };
    let with_bottom = widget::checkbox(edges.bottom)
        .label(fl!("edge-bottom"))
        .on_toggle(move |bottom| on_change(Edges { bottom, ..edges }));

    // A 2x2 grid, not one row of 4 — four checkboxes on one line don't fit
    // a fixed-width sidebar (confirmed by an interactive screenshot of a
    // sibling row overflowing at the same width).
    widget::column::with_capacity(2)
        .push(
            widget::row::with_capacity(2)
                .push(with_left)
                .push(with_top)
                .spacing(space_s)
                .align_y(Alignment::Center),
        )
        .push(
            widget::row::with_capacity(2)
                .push(with_right)
                .push(with_bottom)
                .spacing(space_s)
                .align_y(Alignment::Center),
        )
        .spacing(space_s)
        .into()
}

/// Confidence -> text color for the text-layer word list: three bands
/// (red/amber/green) rather than scantpaper's own continuous
/// min-confidence..max-confidence gradient (`Canvas::get_color_for_
/// confidence`) — a coarser, simpler first pass (`gaps.md` #10) that
/// still makes a badly-recognized word visually obvious at a glance,
/// this feature's actual point.
fn confidence_color(confidence: f32) -> Color {
    if confidence < 60.0 {
        Color::from_rgb(0.9, 0.2, 0.2)
    } else if confidence < 85.0 {
        Color::from_rgb(0.85, 0.6, 0.0)
    } else {
        Color::from_rgb(0.2, 0.7, 0.2)
    }
}

/// The per-page OCR text-layer editor (`gaps.md` #10): a "Run OCR" button
/// and, once a page has a stored `text_layer`, one row per word — a
/// confidence-colored label plus an editable `text_input` that fires
/// `Message::SetTextWord` on change, the actual "fix a misrecognized
/// word" action the gap calls out. Deliberately not an interactive
/// canvas overlay with draggable/resizable boxes (`canvas.py`'s `Bbox`):
/// this environment currently has no working way to click-test one (see
/// `engineering-log.md` #40), and a plain editable list needs no pointer
/// precision at all to use or to verify — the numeric-field-first
/// precedent this phase has used throughout (crop, split) applied to a
/// list instead of an overlay.
fn text_layer_panel(
    space_s: u16,
    busy: bool,
    ocr_enabled: bool,
    ocr_languages: &[String],
    selected_ocr_languages: &HashSet<usize>,
    text_layer: Option<Vec<TextWord>>,
) -> Element<'static, Message> {
    let mut column = widget::column::with_capacity(4).spacing(space_s);

    // The OCR enable/language controls live here, not as a permanently
    // visible block elsewhere in the sidebar — this panel is the one
    // place OCR settings actually matter (export-time embedding and the
    // "Run OCR" button below both read them), so joining them was a
    // direct fix for "don't know where to put them" feedback like the
    // bulk-selection row got (see `Message::ToggleSelectPanel`).
    column = column
        .push(
            widget::checkbox(ocr_enabled)
                .label(fl!("ocr-enable"))
                .on_toggle(Message::SetOcrEnabled),
        )
        .push(ocr_language_toggle_row(
            space_s,
            ocr_languages,
            selected_ocr_languages,
        ));

    column = column.push(panel_action_row(
        widget::row::with_capacity(2)
            .push_maybe(text_layer.is_some().then(|| {
                widget::button::standard(fl!("clear-text-layer")).on_press(Message::ClearTextLayer)
            }))
            .push(
                widget::button::suggested(fl!("run-page-ocr"))
                    .on_press_maybe((!busy).then_some(Message::RunPageOcr)),
            )
            .spacing(space_s),
    ));

    if busy {
        column = column.push(widget::text::body(fl!("status-ocr-running")));
    } else if let Some(words) = text_layer {
        if words.is_empty() {
            column = column.push(widget::text::body(fl!("text-layer-empty")));
        } else {
            let mut word_rows = widget::column::with_capacity(words.len()).spacing(space_s);
            for (index, word) in words.into_iter().enumerate() {
                let confidence = word.confidence;
                word_rows = word_rows.push(
                    widget::row::with_capacity(2)
                        .push(
                            widget::text::body(format!("{confidence:.0}%"))
                                .class(cosmic::theme::Text::Color(confidence_color(confidence))),
                        )
                        .push(
                            widget::text_input(fl!("text-word-placeholder"), word.text)
                                .on_input(move |text| Message::SetTextWord(index, text))
                                .width(Length::Fill),
                        )
                        .spacing(space_s)
                        .align_y(Alignment::Center),
                );
            }
            column = column.push(widget::scrollable(word_rows).height(Length::Fixed(200.0)));
        }
    }

    column.into()
}

/// The "Clean up" (unpaper) panel: a toggle button and, when expanded, the
/// full deskew/border/filter/threshold option set (`man unpaper`) plus an
/// Apply button. Every control sends the whole updated `UnpaperOptions`,
/// matching `Message::SetUnpaperOptions`.
fn unpaper_panel(
    space_s: u16,
    expanded: bool,
    busy: bool,
    options: UnpaperOptions,
    drafts: &NumericDrafts,
) -> Element<'static, Message> {
    let toggle = section_toggle(fl!("clean-up"), expanded, Message::ToggleUnpaperPanel);

    let mut column = widget::column::with_capacity(2)
        .push(toggle)
        .spacing(space_s);

    if expanded {
        // Stacked vertically, not one row of 5 checkboxes — doesn't fit a
        // fixed-width sidebar (same overflow class as the rows below).
        let filters_row = widget::column::with_capacity(7)
            .push(
                widget::checkbox(options.deskew)
                    .label(fl!("unpaper-deskew"))
                    .on_toggle(move |deskew| {
                        Message::SetUnpaperOptions(UnpaperOptions { deskew, ..options })
                    }),
            )
            .push(
                widget::checkbox(options.blackfilter)
                    .label(fl!("unpaper-blackfilter"))
                    .on_toggle(move |blackfilter| {
                        Message::SetUnpaperOptions(UnpaperOptions {
                            blackfilter,
                            ..options
                        })
                    }),
            )
            .push(
                widget::checkbox(options.grayfilter)
                    .label(fl!("unpaper-grayfilter"))
                    .on_toggle(move |grayfilter| {
                        Message::SetUnpaperOptions(UnpaperOptions {
                            grayfilter,
                            ..options
                        })
                    }),
            )
            .push(
                widget::checkbox(options.noisefilter)
                    .label(fl!("unpaper-noisefilter"))
                    .on_toggle(move |noisefilter| {
                        Message::SetUnpaperOptions(UnpaperOptions {
                            noisefilter,
                            ..options
                        })
                    }),
            )
            .push(
                widget::checkbox(options.blurfilter)
                    .label(fl!("unpaper-blurfilter"))
                    .on_toggle(move |blurfilter| {
                        Message::SetUnpaperOptions(UnpaperOptions {
                            blurfilter,
                            ..options
                        })
                    }),
            )
            .push(
                widget::checkbox(options.mask_scan)
                    .label(fl!("unpaper-mask-scan"))
                    .on_toggle(move |mask_scan| {
                        Message::SetUnpaperOptions(UnpaperOptions {
                            mask_scan,
                            ..options
                        })
                    }),
            )
            .push(
                widget::checkbox(options.mask_center)
                    .label(fl!("unpaper-mask-center"))
                    .on_toggle(move |mask_center| {
                        Message::SetUnpaperOptions(UnpaperOptions {
                            mask_center,
                            ..options
                        })
                    }),
            )
            .spacing(space_s);

        let deskew_direction_row = widget::column::with_capacity(2)
            .push(widget::text::body(fl!("unpaper-deskew-direction")))
            .push(edges_row(
                space_s,
                options.deskew_scan_direction,
                move |deskew_scan_direction| {
                    Message::SetUnpaperOptions(UnpaperOptions {
                        deskew_scan_direction,
                        ..options
                    })
                },
            ))
            .spacing(space_s);

        let border_row = widget::column::with_capacity(3)
            .push(
                widget::checkbox(options.border_scan)
                    .label(fl!("unpaper-border-scan"))
                    .on_toggle(move |border_scan| {
                        Message::SetUnpaperOptions(UnpaperOptions {
                            border_scan,
                            ..options
                        })
                    }),
            )
            .push(widget::text::body(fl!("unpaper-border-align")))
            .push(edges_row(
                space_s,
                options.border_align,
                move |border_align| {
                    Message::SetUnpaperOptions(UnpaperOptions {
                        border_align,
                        ..options
                    })
                },
            ))
            .spacing(space_s);

        let (margin_v, margin_h) = options.border_margin;
        let margin_row = widget::column::with_capacity(2)
            .push(widget::text::body(fl!("unpaper-border-margin")))
            .push(
                widget::row::with_capacity(2)
                    .push(numeric_field(
                        space_s,
                        NumericField::UnpaperMarginV,
                        format!("{margin_v:.0}"),
                        drafts.get(&NumericField::UnpaperMarginV),
                        Some(Message::SetUnpaperOptions(UnpaperOptions {
                            border_margin: ((margin_v - 1.0).max(0.0), margin_h),
                            ..options
                        })),
                        Some(Message::SetUnpaperOptions(UnpaperOptions {
                            border_margin: ((margin_v + 1.0).min(1000.0), margin_h),
                            ..options
                        })),
                    ))
                    .push(numeric_field(
                        space_s,
                        NumericField::UnpaperMarginH,
                        format!("{margin_h:.0}"),
                        drafts.get(&NumericField::UnpaperMarginH),
                        Some(Message::SetUnpaperOptions(UnpaperOptions {
                            border_margin: (margin_v, (margin_h - 1.0).max(0.0)),
                            ..options
                        })),
                        Some(Message::SetUnpaperOptions(UnpaperOptions {
                            border_margin: (margin_v, (margin_h + 1.0).min(1000.0)),
                            ..options
                        })),
                    ))
                    .spacing(space_s)
                    .align_y(Alignment::Center),
            )
            .spacing(space_s);

        let threshold_row = widget::column::with_capacity(2)
            .push(
                widget::row::with_capacity(2)
                    .push(widget::text::body(fl!("unpaper-white-threshold")))
                    .push(numeric_field(
                        space_s,
                        NumericField::UnpaperWhiteThreshold,
                        format!("{:.2}", options.white_threshold),
                        drafts.get(&NumericField::UnpaperWhiteThreshold),
                        Some(Message::SetUnpaperOptions(UnpaperOptions {
                            white_threshold: (options.white_threshold - 0.01).max(0.0),
                            ..options
                        })),
                        Some(Message::SetUnpaperOptions(UnpaperOptions {
                            white_threshold: (options.white_threshold + 0.01).min(1.0),
                            ..options
                        })),
                    ))
                    .spacing(space_s)
                    .align_y(Alignment::Center),
            )
            .push(
                widget::row::with_capacity(2)
                    .push(widget::text::body(fl!("unpaper-black-threshold")))
                    .push(numeric_field(
                        space_s,
                        NumericField::UnpaperBlackThreshold,
                        format!("{:.2}", options.black_threshold),
                        drafts.get(&NumericField::UnpaperBlackThreshold),
                        Some(Message::SetUnpaperOptions(UnpaperOptions {
                            black_threshold: (options.black_threshold - 0.01).max(0.0),
                            ..options
                        })),
                        Some(Message::SetUnpaperOptions(UnpaperOptions {
                            black_threshold: (options.black_threshold + 0.01).min(1.0),
                            ..options
                        })),
                    ))
                    .spacing(space_s)
                    .align_y(Alignment::Center),
            )
            .spacing(space_s);

        let apply_row = panel_action_row(
            widget::button::suggested(fl!("apply"))
                .on_press_maybe((!busy).then_some(Message::RunUnpaper)),
        );

        let panel_content = widget::column::with_capacity(6)
            .push(filters_row)
            .push(deskew_direction_row)
            .push(border_row)
            .push(margin_row)
            .push(threshold_row)
            .push(apply_row)
            .spacing(space_s);

        column = column.push(card_frame(panel_content));
    }

    column.into()
}

/// The context page to display in the context drawer.
/// Which pages a pending delete-pages confirmation is about.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PageDeleteTarget {
    /// The page shown in the preview (the toolbar's trash icon).
    Current,
    /// Every checked page (Select… → Delete Selected).
    Selected,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum ContextPage {
    #[default]
    About,
    DebugLog,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuAction {
    About,
    DebugLog,
}

impl menu::action::MenuAction for MenuAction {
    type Message = Message;

    fn message(&self) -> Self::Message {
        match self {
            MenuAction::About => Message::ToggleContextPage(ContextPage::About),
            MenuAction::DebugLog => Message::ToggleContextPage(ContextPage::DebugLog),
        }
    }
}

#[cfg(test)]
mod nearest_resolution_probe {
    use super::nearest_resolution;

    #[test]
    fn an_exact_match_wins() {
        assert_eq!(nearest_resolution(&[75, 150, 300, 600], 300), Some(2));
    }

    #[test]
    fn a_missing_value_picks_the_closest_and_the_lower_on_a_tie() {
        assert_eq!(nearest_resolution(&[50, 88, 316, 582], 300), Some(2));
        assert_eq!(nearest_resolution(&[200, 400], 300), Some(0));
    }

    #[test]
    fn an_empty_list_has_no_resolution() {
        assert_eq!(nearest_resolution(&[], 300), None);
    }
}

#[cfg(test)]
mod swap_resumable_session_probe {
    use super::swap_resumable_session;
    use crate::document::MAX_RESUMABLE_SESSIONS;
    use std::path::PathBuf;

    fn dirs(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn the_session_left_goes_to_the_front_and_the_resumed_one_leaves() {
        let mut sessions = dirs(&["b", "c"]);
        swap_resumable_session(&mut sessions, &PathBuf::from("b"), Some("a".into()));
        assert_eq!(sessions, dirs(&["a", "c"]));
    }

    #[test]
    fn an_empty_session_left_is_not_listed() {
        let mut sessions = dirs(&["b", "c"]);
        swap_resumable_session(&mut sessions, &PathBuf::from("b"), None);
        assert_eq!(sessions, dirs(&["c"]));
    }

    #[test]
    fn a_swap_on_a_full_list_deletes_nothing() {
        // Names that aren't `session-*`, so if the cap did try to delete one,
        // `delete_session` would refuse rather than touch the disk; the list
        // length is what this test checks.
        let full: Vec<String> = (0..MAX_RESUMABLE_SESSIONS)
            .map(|i| format!("s{i}"))
            .collect();
        let mut sessions: Vec<PathBuf> = full.iter().map(PathBuf::from).collect();
        swap_resumable_session(&mut sessions, &PathBuf::from("s2"), Some("new".into()));
        assert_eq!(sessions.len(), MAX_RESUMABLE_SESSIONS);
        assert_eq!(sessions.first(), Some(&PathBuf::from("new")));
        assert_eq!(
            sessions.last(),
            Some(&PathBuf::from(format!("s{}", MAX_RESUMABLE_SESSIONS - 1)))
        );
    }
}

#[cfg(test)]
mod thumbnail_probe {
    use super::{THUMBNAIL_SIZE, thumbnail_rgba};
    use image::{DynamicImage, RgbImage};

    #[test]
    fn a_portrait_page_keeps_its_shape() {
        // A4 at 100 dpi.
        let page = DynamicImage::ImageRgb8(RgbImage::new(827, 1169));
        let thumb = thumbnail_rgba(&page);
        assert_eq!(thumb.height(), THUMBNAIL_SIZE);
        assert_eq!(thumb.width(), 85);
    }

    #[test]
    fn a_landscape_page_keeps_its_shape() {
        let page = DynamicImage::ImageRgb8(RgbImage::new(800, 400));
        let thumb = thumbnail_rgba(&page);
        assert_eq!(
            (thumb.width(), thumb.height()),
            (THUMBNAIL_SIZE, THUMBNAIL_SIZE / 2)
        );
    }
}

#[cfg(test)]
mod default_extension_probe {
    use super::with_default_extension;
    use std::path::PathBuf;

    #[test]
    fn a_name_without_an_extension_gets_one() {
        let dir = std::env::temp_dir();
        let path = dir.join("scanrpaper-ext-probe-missing");
        assert_eq!(
            with_default_extension(path, "pdf"),
            dir.join("scanrpaper-ext-probe-missing.pdf")
        );
    }

    #[test]
    fn a_matching_extension_is_kept_whatever_its_case() {
        for (name, ext) in [
            ("a.PDF", "pdf"),
            ("a.jpeg", "jpg"),
            ("a.tif", "tiff"),
            ("a.txt", "txt"),
        ] {
            assert_eq!(
                with_default_extension(PathBuf::from(name), ext),
                PathBuf::from(name)
            );
        }
    }

    #[test]
    fn another_extension_gets_the_right_one_added() {
        assert_eq!(
            with_default_extension(PathBuf::from("/nonexistent-dir/report.v2"), "pdf"),
            PathBuf::from("/nonexistent-dir/report.v2.pdf")
        );
    }

    #[test]
    fn an_existing_file_under_the_longer_name_is_never_targeted() {
        let dir = std::env::temp_dir().join(format!("scanrpaper-ext-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("receipt.pdf"), b"keep me").unwrap();
        let chosen = dir.join("receipt");
        assert_eq!(with_default_extension(chosen.clone(), "pdf"), chosen);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod device_labels_probe {
    use super::device_labels;
    use crate::sane::DeviceInfo;

    fn device(name: &str, vendor: &str, model: &str) -> DeviceInfo {
        DeviceInfo {
            name: name.into(),
            vendor: vendor.into(),
            model: model.into(),
        }
    }

    #[test]
    fn distinct_devices_keep_plain_labels() {
        let devices = [
            device("test:0", "Noname", "frontend-tester"),
            device("escl:x", "HP", "OfficeJet"),
        ];
        assert_eq!(
            device_labels(&devices),
            ["Noname frontend-tester", "HP OfficeJet"]
        );
    }

    #[test]
    fn devices_that_read_the_same_show_their_sane_names() {
        let devices = [
            device("test:0", "Noname", "frontend-tester"),
            device("test:1", "Noname", "frontend-tester"),
            device("escl:x", "HP", "OfficeJet"),
        ];
        assert_eq!(
            device_labels(&devices),
            [
                "Noname frontend-tester (test:0)",
                "Noname frontend-tester (test:1)",
                "HP OfficeJet"
            ]
        );
    }
}
