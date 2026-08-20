// SPDX-License-Identifier: GPL-3.0-only

use cosmic::cosmic_config::{self, CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use serde::{Deserialize, Serialize};

/// A saved device + mode + resolution combination, applied in one step via
/// the scan-settings profile dropdown — matches scantpaper's named scan
/// profiles (`scanner/profile.py`), scoped down to the settings scanrpaper
/// itself has (no paper size / full option-table editing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanProfile {
    pub name: String,
    pub device_name: String,
    pub mode: String,
    pub resolution: i32,
}

/// A user-defined paper size (`dialog/paperlist.py`'s per-row model in
/// scantpaper), added to the fixed built-in set (`app.rs`'s `PAPER_FORMATS`)
/// rather than editing it in place — see `app.rs`'s paper-size editor for
/// why. `left_mm`/`top_mm` let a custom size describe an offset scan area
/// (e.g. a receipt scanned in one corner of a flatbed), unlike the built-ins
/// which are always anchored at `0, 0`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomPaper {
    pub name: String,
    pub width_mm: f64,
    pub height_mm: f64,
    pub left_mm: f64,
    pub top_mm: f64,
}

#[derive(Debug, Clone, CosmicConfigEntry, PartialEq)]
#[version = 1]
pub struct Config {
    pub profiles: Vec<ScanProfile>,
    pub custom_papers: Vec<CustomPaper>,
    /// Sticky export settings — everything shown in the per-format export
    /// dialogs (`app.rs`'s `dialog()`) except the PDF encrypt password,
    /// which is deliberately session-only (see `AppModel::
    /// pdf_encrypt_password`) and never lands here.
    pub filename_template: String,
    pub pdf_downsample_enabled: bool,
    pub pdf_downsample_dpi: u32,
    pub pdf_encrypt_enabled: bool,
    pub jpeg_quality: u8,
    pub tiff_compression: crate::export::TiffCompression,
    pub view_after_export: bool,
    pub doc_title: String,
    pub doc_author: String,
    pub doc_subject: String,
    /// Comma-separated; split and trimmed at export time.
    pub doc_keywords: String,
    /// Previously-used values for the matching `doc_*` field, most-recent
    /// first — offered as filtered suggestions while typing (`app.rs`'s
    /// `text_input_with_suggestions`), same idea as scantpaper's per-field
    /// entry-completion history. Recorded on actual export, not on every
    /// keystroke — see `AppModel::record_metadata_history`.
    pub doc_title_history: Vec<String>,
    pub doc_author_history: Vec<String>,
    pub doc_subject_history: Vec<String>,
    pub doc_keywords_history: Vec<String>,
    /// Thresholds for the "Blank"/"Dark" page-selection helpers
    /// (`document::Document::page_statistics`), 0.0..=1.0. Same defaults
    /// as scantpaper's own `Blank threshold`/`Dark threshold` preferences.
    pub blank_threshold: f32,
    pub dark_threshold: f32,
}

// `#[derive(Default)]` would zero every field, but `CosmicConfigEntry::
// get_entry` seeds missing keys (fresh install, or an existing config from
// before a field was added) from `Config::default()` — so the export
// settings' actual defaults have to live here, not just in `AppModel`'s
// former field initializers.
impl Default for Config {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            custom_papers: Vec::new(),
            filename_template: "scan".to_string(),
            pdf_downsample_enabled: false,
            pdf_downsample_dpi: 150,
            pdf_encrypt_enabled: false,
            jpeg_quality: 85,
            tiff_compression: crate::export::TiffCompression::default(),
            view_after_export: false,
            doc_title: String::new(),
            doc_author: String::new(),
            doc_subject: String::new(),
            doc_keywords: String::new(),
            doc_title_history: Vec::new(),
            doc_author_history: Vec::new(),
            doc_subject_history: Vec::new(),
            doc_keywords_history: Vec::new(),
            blank_threshold: 0.005,
            dark_threshold: 0.12,
        }
    }
}
