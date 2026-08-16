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

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Non-destructive pixel adjustments, applied fresh to the untouched
/// scanned PNG on every load — never baked in, same rationale as
/// [`Rotation`]. `Default` is a no-op pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Adjustments {
    /// `image::DynamicImage::brighten`'s native range; 0 = no change.
    pub brightness: i32,
    /// `image::DynamicImage::adjust_contrast`'s native range; 0.0 = no change.
    pub contrast: f32,
    pub negate: bool,
    /// `(sigma, threshold)` for `image::DynamicImage::unsharpen`; `None` = off.
    pub unsharpen: Option<(f32, i32)>,
    /// Binarization cutoff (0-255); `None` = off. See [`Adjustments::apply`].
    pub threshold: Option<u8>,
}

impl Default for Adjustments {
    fn default() -> Self {
        Adjustments {
            brightness: 0,
            contrast: 0.0,
            negate: false,
            unsharpen: None,
            threshold: None,
        }
    }
}

impl Adjustments {
    fn apply(&self, image: DynamicImage) -> DynamicImage {
        let mut image = image;
        if self.brightness != 0 {
            image = image.brighten(self.brightness);
        }
        if self.contrast != 0.0 {
            image = image.adjust_contrast(self.contrast);
        }
        if let Some((sigma, threshold)) = self.unsharpen {
            image = image.unsharpen(sigma, threshold);
        }
        if self.negate {
            image.invert();
        }
        if let Some(cutoff) = self.threshold {
            image = threshold_image(&image, cutoff);
        }
        image
    }
}

/// Binarizes `image`: a pixel becomes black if its darkest channel is below
/// `cutoff`, white otherwise. Matches scantpaper's `do_threshold`
/// (`min(R,G,B)` compared against a cutoff derived from a 0-100 threshold
/// slider) — produces a `Luma8` image rather than true 1-bit packing, since
/// `image` has no 1-bit type and PDF export doesn't need one.
fn threshold_image(image: &DynamicImage, cutoff: u8) -> DynamicImage {
    let rgb = image.to_rgb8();
    let mut out = image::GrayImage::new(rgb.width(), rgb.height());
    for (src, dst) in rgb.pixels().zip(out.pixels_mut()) {
        let darkest = src.0[0].min(src.0[1]).min(src.0[2]);
        dst.0[0] = if darkest < cutoff { 0 } else { 255 };
    }
    DynamicImage::ImageLuma8(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    pub file_name: String,
    pub rotation: Rotation,
    #[serde(default)]
    pub crop: Option<CropRect>,
    #[serde(default)]
    pub adjustments: Adjustments,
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

    /// Loads a page's image from disk with only rotation applied — the
    /// image crop/adjustment coordinates are relative to. Used for the crop
    /// UI's overlay, which needs to show the whole page, not the cropped
    /// result.
    pub fn load_page_base_image(&self, index: usize) -> io::Result<DynamicImage> {
        Ok(self.load_page_base(index)?.1)
    }

    /// Loads a page's image from disk with rotation, crop, and pixel
    /// adjustments applied fresh, in that fixed order — the file on disk is
    /// never mutated by any of these, only read.
    pub fn load_page_image(&self, index: usize) -> io::Result<DynamicImage> {
        let (page, base) = self.load_page_base(index)?;
        let mut image = base;
        if let Some(crop) = page.crop {
            image = image.crop_imm(crop.x, crop.y, crop.width, crop.height);
        }
        Ok(page.adjustments.apply(image))
    }

    /// Dimensions of a page after rotation but before crop/adjustments —
    /// what crop coordinates are relative to, and what the UI should clamp
    /// crop inputs against.
    pub fn rotated_dimensions(&self, index: usize) -> io::Result<(u32, u32)> {
        let (_, image) = self.load_page_base(index)?;
        Ok((image.width(), image.height()))
    }

    fn load_page_base(&self, index: usize) -> io::Result<(&Page, DynamicImage)> {
        let page = self
            .pages
            .get(index)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such page"))?;
        let image = image::open(self.session_dir.join(&page.file_name))
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        Ok((page, page.rotation.apply(&image)))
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
            crop: None,
            adjustments: Adjustments::default(),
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

    /// Sets or clears (`None`) a page's crop rectangle, clamping it to the
    /// page's rotated (pre-crop) dimensions so a stale rect from before a
    /// rotation can never crop outside the image.
    pub fn set_crop(&mut self, index: usize, crop: Option<CropRect>) -> io::Result<()> {
        let (max_w, max_h) = self.rotated_dimensions(index)?;
        if let Some(page) = self.pages.get_mut(index) {
            page.crop = crop.map(|c| CropRect {
                x: c.x.min(max_w),
                y: c.y.min(max_h),
                width: c.width.min(max_w.saturating_sub(c.x)),
                height: c.height.min(max_h.saturating_sub(c.y)),
            });
        }
        self.persist_manifest()
    }

    pub fn set_adjustments(&mut self, index: usize, adjustments: Adjustments) -> io::Result<()> {
        if let Some(page) = self.pages.get_mut(index) {
            page.adjustments = adjustments;
        }
        self.persist_manifest()
    }

    /// Saves `cleaned` (unpaper's output) as a new file and repoints the
    /// page at it, resetting crop/adjustments since the cleaned image is
    /// the new baseline. The original scanned file is deliberately **not**
    /// deleted — it becomes unreferenced but stays recoverable on disk,
    /// matching the project's never-lose-a-scan principle.
    pub fn apply_unpaper(&mut self, index: usize, cleaned: &DynamicImage) -> io::Result<()> {
        if index >= self.pages.len() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such page"));
        }
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let file_name = format!("{:04}-cleaned-{unique}.png", index + 1);
        cleaned
            .save(self.session_dir.join(&file_name))
            .map_err(io::Error::other)?;
        let page = &mut self.pages[index];
        page.file_name = file_name;
        page.rotation = Rotation::None;
        page.crop = None;
        page.adjustments = Adjustments::default();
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
