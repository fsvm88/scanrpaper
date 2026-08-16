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

#[derive(Debug, Default, Clone, CosmicConfigEntry, Eq, PartialEq)]
#[version = 1]
pub struct Config {
    pub profiles: Vec<ScanProfile>,
}
