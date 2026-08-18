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

#[derive(Debug, Default, Clone, CosmicConfigEntry, PartialEq)]
#[version = 1]
pub struct Config {
    pub profiles: Vec<ScanProfile>,
    pub custom_papers: Vec<CustomPaper>,
}
