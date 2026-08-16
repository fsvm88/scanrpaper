// SPDX-License-Identifier: GPL-3.0-only

//! On-disk document/session model. Every scanned page is written to its own
//! PNG file immediately (never held only in memory), and the page list is
//! tracked in a JSON manifest written via write-temp-then-atomic-rename, so
//! a crash mid-write can never leave a corrupt manifest — at worst it loses
//! the one page whose manifest write was in flight, never an earlier one.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use image::DynamicImage;
use serde::{Deserialize, Serialize};

const MANIFEST_FILE: &str = "manifest.json";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum Rotation {
    #[default]
    None,
    Clockwise90,
    Clockwise180,
    Clockwise270,
}

impl Rotation {
    pub fn clockwise(self) -> Self {
        match self {
            Rotation::None => Rotation::Clockwise90,
            Rotation::Clockwise90 => Rotation::Clockwise180,
            Rotation::Clockwise180 => Rotation::Clockwise270,
            Rotation::Clockwise270 => Rotation::None,
        }
    }

    pub fn counter_clockwise(self) -> Self {
        match self {
            Rotation::None => Rotation::Clockwise270,
            Rotation::Clockwise90 => Rotation::None,
            Rotation::Clockwise180 => Rotation::Clockwise90,
            Rotation::Clockwise270 => Rotation::Clockwise180,
        }
    }

    pub fn apply(self, image: &DynamicImage) -> DynamicImage {
        match self {
            Rotation::None => image.clone(),
            Rotation::Clockwise90 => image.rotate90(),
            Rotation::Clockwise180 => image.rotate180(),
            Rotation::Clockwise270 => image.rotate270(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    pub file_name: String,
    pub rotation: Rotation,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Manifest {
    pages: Vec<Page>,
}

/// A scan session: a directory on disk holding one PNG per page plus a
/// manifest recording order and per-page rotation.
pub struct Document {
    session_dir: PathBuf,
    pages: Vec<Page>,
}

impl Document {
    /// Starts a new, empty session under `base_dir` (created if needed),
    /// named from the current time so concurrent/repeated sessions never
    /// collide.
    pub fn new(base_dir: &Path) -> io::Result<Document> {
        let session_name = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let session_dir = base_dir.join(format!("session-{session_name}"));
        fs::create_dir_all(&session_dir)?;
        let document = Document {
            session_dir,
            pages: Vec::new(),
        };
        document.persist_manifest()?;
        Ok(document)
    }

    /// Reopens an existing session from its manifest. Not wired into the UI
    /// this phase (no "resume last session" button yet) — exercised via the
    /// Phase 2 crash-recovery verification step instead, and ready for that
    /// UI whenever it's added.
    #[allow(dead_code)]
    pub fn load(session_dir: PathBuf) -> io::Result<Document> {
        let bytes = fs::read(session_dir.join(MANIFEST_FILE))?;
        let manifest: Manifest = serde_json::from_slice(&bytes)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        Ok(Document {
            session_dir,
            pages: manifest.pages,
        })
    }

    pub fn session_dir(&self) -> &Path {
        &self.session_dir
    }

    pub fn pages(&self) -> &[Page] {
        &self.pages
    }

    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// Loads a page's image from disk with its stored rotation applied.
    pub fn load_page_image(&self, index: usize) -> io::Result<DynamicImage> {
        let page = self
            .pages
            .get(index)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such page"))?;
        let image = image::open(self.session_dir.join(&page.file_name))
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        Ok(page.rotation.apply(&image))
    }

    /// Saves `image` as the next page and persists the manifest.
    pub fn add_page(&mut self, image: &DynamicImage) -> io::Result<()> {
        let file_name = format!("{:04}.png", self.pages.len() + 1);
        image
            .save(self.session_dir.join(&file_name))
            .map_err(io::Error::other)?;
        self.pages.push(Page {
            file_name,
            rotation: Rotation::None,
        });
        self.persist_manifest()
    }

    pub fn rotate(&mut self, index: usize, clockwise: bool) -> io::Result<()> {
        if let Some(page) = self.pages.get_mut(index) {
            page.rotation = if clockwise {
                page.rotation.clockwise()
            } else {
                page.rotation.counter_clockwise()
            };
        }
        self.persist_manifest()
    }

    pub fn remove(&mut self, index: usize) -> io::Result<()> {
        if index < self.pages.len() {
            self.pages.remove(index);
        }
        self.persist_manifest()
    }

    pub fn move_up(&mut self, index: usize) -> io::Result<()> {
        if index > 0 && index < self.pages.len() {
            self.pages.swap(index - 1, index);
        }
        self.persist_manifest()
    }

    pub fn move_down(&mut self, index: usize) -> io::Result<()> {
        if index + 1 < self.pages.len() {
            self.pages.swap(index, index + 1);
        }
        self.persist_manifest()
    }

    fn persist_manifest(&self) -> io::Result<()> {
        let manifest = Manifest {
            pages: self.pages.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;

        let tmp_path = self.session_dir.join(format!("{MANIFEST_FILE}.tmp"));
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);

        fs::rename(&tmp_path, self.session_dir.join(MANIFEST_FILE))
    }
}
