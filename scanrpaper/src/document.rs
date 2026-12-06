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

/// Which axis `Document::split_page` divides a page along.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SplitDirection {
    #[default]
    Vertical,
    Horizontal,
}

/// Per-page pixel statistics — see [`Document::page_statistics`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageStatistics {
    pub mean: f32,
    pub std_dev: f32,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl CropRect {
    /// This rect forced inside a `max_w`×`max_h` image and at least 1×1:
    /// the origin is pulled inside, then the size is trimmed to fit.
    /// `None` for a zero-sized image, which has no valid crop at all.
    /// Used both when a crop is set and when one is applied, since a
    /// stored rect can go stale: rotation swaps the page's width and
    /// height without touching the crop, and the manifest is read
    /// from disk.
    pub fn clamped_to(self, max_w: u32, max_h: u32) -> Option<CropRect> {
        if max_w == 0 || max_h == 0 {
            return None;
        }
        let x = self.x.min(max_w - 1);
        let y = self.y.min(max_h - 1);
        Some(CropRect {
            x,
            y,
            width: self.width.clamp(1, max_w - x),
            height: self.height.clamp(1, max_h - y),
        })
    }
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

/// One OCR'd word, in page-pixel coordinates (same space as `CropRect`) —
/// the persisted, user-correctable unit `gaps.md` #10's text-layer editor
/// works on. `confidence` is tesseract's own native 0-100 scale (its TSV
/// output's `conf` column), kept as-is rather than normalized, since it's
/// only ever displayed/thresholded, never combined with unrelated 0-1
/// statistics the way `PageStatistics`'s numbers are.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TextWord {
    pub text: String,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    pub file_name: String,
    pub rotation: Rotation,
    #[serde(default)]
    pub crop: Option<CropRect>,
    #[serde(default)]
    pub adjustments: Adjustments,
    /// OCR word boxes for this page, if it's been run through the text-layer
    /// editor — `None` until the user explicitly requests it (OCR is a real
    /// subprocess cost, not run implicitly). Corrections made in the editor
    /// live here, in page-pixel coordinates matching `crop`'s space.
    #[serde(default)]
    pub text_layer: Option<Vec<TextWord>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Manifest {
    pages: Vec<Page>,
}

/// A scan session: a directory on disk holding one PNG per page plus a
/// manifest recording order and per-page rotation.
///
/// `Clone` is cheap and deliberate: this struct is metadata only (a path
/// plus small `Page` records), never decoded image bytes, so handing a
/// clone to a background thumbnail-decode task (`app.rs`'s
/// `refresh_thumbnails`) costs nothing more than cloning a `PathBuf` and a
/// `Vec<Page>`.
#[derive(Clone)]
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
        fs::create_dir_all(base_dir)?;
        // Never reuse a directory: a second session started within the same
        // second (two app instances, New Session right after launch) used
        // to adopt the first one's directory and reset its manifest,
        // orphaning its pages and later overwriting `page-1.png`. Each
        // session claims a fresh directory, suffixed on a name clash.
        let mut attempt = 0u32;
        let session_dir = loop {
            let name = match attempt {
                0 => format!("session-{session_name}"),
                n => format!("session-{session_name}-{n}"),
            };
            let candidate = base_dir.join(name);
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists && attempt < 1000 => {
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        };
        let document = Document {
            session_dir,
            pages: Vec::new(),
        };
        document.persist_manifest()?;
        Ok(document)
    }

    /// Reopens an existing session from its manifest — used both by the
    /// Phase 6 "resume session" UI (`app.rs`'s `Message::ResumeSession`,
    /// via `find_resumable_sessions` below) and the crash-recovery
    /// verification from Phase 2.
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

    /// A short, human-readable label for a session directory: its start
    /// time, parsed from the `session-<unix-seconds>` directory-name
    /// convention `Document::new` uses (falling back to the raw directory
    /// name if that ever changes).
    pub fn session_label(session_dir: &Path) -> String {
        let name = session_dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("session");
        name.strip_prefix("session-")
            // `session-<secs>` or, after a same-second clash, `session-<secs>-<n>`.
            .and_then(|rest| rest.split('-').next())
            .and_then(|secs| secs.parse::<i64>().ok())
            .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
            .map(|utc| {
                utc.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| name.to_string())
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
        // Re-clamped here, not just in `set_crop`: see `CropRect::clamped_to`.
        // Without it a stale rect could crop to a 0-pixel image.
        if let Some(crop) = page
            .crop
            .and_then(|crop| crop.clamped_to(image.width(), image.height()))
        {
            image = image.crop_imm(crop.x, crop.y, crop.width, crop.height);
        }
        Ok(page.adjustments.apply(image))
    }

    /// Per-channel mean/standard-deviation of a page's pixel values (RGB,
    /// averaged across the three channels), normalized to `0.0..=1.0` —
    /// the statistic the blank/dark-page selectors compare against a
    /// user-configurable threshold. Computed fresh on every call, no
    /// caching (unlike scantpaper's own `analyse_time`-vs-`dirty_time`
    /// cache) — narrows the gap rather than closing it outright; worth
    /// revisiting if this ever shows up as slow on a large document.
    ///
    /// Normalizes to `0.0..=1.0` rather than matching scantpaper's raw
    /// PIL `ImageStat.Stat` output (0-255 for an 8-bit image) —
    /// scantpaper's own default thresholds (`Blank threshold` 0.005,
    /// `Dark threshold` 0.12) and its Preferences dialog's `SpinButton::
    /// new_with_range(0, 1, ...)` only make sense on a 0..1 scale, so this
    /// normalizes to match the *intended* semantics its own defaults
    /// imply, not a literal port of the raw-255-scale comparison.
    pub fn page_statistics(&self, index: usize) -> io::Result<PageStatistics> {
        let image = self.load_page_image(index)?;
        let rgb = image.to_rgb8();
        let pixel_count = (rgb.width() as u64 * rgb.height() as u64) as f64;
        if pixel_count == 0.0 {
            return Ok(PageStatistics {
                mean: 0.0,
                std_dev: 0.0,
            });
        }

        let mut sum = [0.0f64; 3];
        for pixel in rgb.pixels() {
            for (channel, sum) in pixel.0.iter().zip(sum.iter_mut()) {
                *sum += *channel as f64;
            }
        }
        let mean = sum.map(|s| s / pixel_count);

        let mut variance_sum = [0.0f64; 3];
        for pixel in rgb.pixels() {
            for ((channel, mean), variance_sum) in
                pixel.0.iter().zip(mean).zip(variance_sum.iter_mut())
            {
                let delta = *channel as f64 - mean;
                *variance_sum += delta * delta;
            }
        }
        let std_dev = variance_sum.map(|s| (s / pixel_count).sqrt());

        let mean_avg = mean.iter().sum::<f64>() / 3.0 / 255.0;
        let std_dev_avg = std_dev.iter().sum::<f64>() / 3.0 / 255.0;
        Ok(PageStatistics {
            mean: mean_avg as f32,
            std_dev: std_dev_avg as f32,
        })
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
        let file_name = format!("{:04}.png", self.next_page_file_number());
        image
            .save(self.session_dir.join(&file_name))
            .map_err(io::Error::other)?;
        self.pages.push(Page {
            file_name,
            rotation: Rotation::None,
            crop: None,
            adjustments: Adjustments::default(),
            text_layer: None,
        });
        self.persist_manifest()
    }

    /// One past the highest plain-numbered page file any page currently
    /// references — deliberately **not** `pages.len() + 1`. Deleting a
    /// middle page shrinks `len()` below the largest number already in
    /// use, so a len-derived name would land on a file another surviving
    /// page still references and overwrite its PNG with the new scan —
    /// silently destroying an already-scanned page's pixels, the exact
    /// data loss this project treats as unacceptable. Names written by
    /// `apply_unpaper`/`split_page` carry `-cleaned-`/`-split-` infixes
    /// and don't parse as plain numbers; skipping them is safe because
    /// they can only collide with *unreferenced* orphan files (the
    /// originals those operations deliberately leave behind), which are
    /// fair game to overwrite.
    fn next_page_file_number(&self) -> u32 {
        self.pages
            .iter()
            .filter_map(|page| {
                page.file_name
                    .strip_suffix(".png")
                    .and_then(|stem| stem.parse::<u32>().ok())
            })
            .max()
            .unwrap_or(0)
            + 1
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
            page.crop = crop.and_then(|c| c.clamped_to(max_w, max_h));
        }
        self.persist_manifest()
    }

    pub fn set_adjustments(&mut self, index: usize, adjustments: Adjustments) -> io::Result<()> {
        if let Some(page) = self.pages.get_mut(index) {
            page.adjustments = adjustments;
        }
        self.persist_manifest()
    }

    /// Sets (or clears, with `None`) a page's stored OCR text layer —
    /// `Message::RunPageOcr`'s result, or wholesale cleared if the user
    /// re-runs OCR and discards the previous words.
    pub fn set_text_layer(
        &mut self,
        index: usize,
        text_layer: Option<Vec<TextWord>>,
    ) -> io::Result<()> {
        if let Some(page) = self.pages.get_mut(index) {
            page.text_layer = text_layer;
        }
        self.persist_manifest()
    }

    /// Corrects one word's text in place, keeping its box/confidence —
    /// the actual "fix a misrecognized word" action `gaps.md` #10 calls
    /// out as the point of the text-layer editor.
    pub fn set_text_word(
        &mut self,
        index: usize,
        word_index: usize,
        text: String,
    ) -> io::Result<()> {
        if let Some(word) = self
            .pages
            .get_mut(index)
            .and_then(|page| page.text_layer.as_mut())
            .and_then(|words| words.get_mut(word_index))
        {
            word.text = text;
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
        let Some(page) = self.pages.get_mut(index) else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such page"));
        };
        page.file_name = file_name;
        page.rotation = Rotation::None;
        page.crop = None;
        page.adjustments = Adjustments::default();
        page.text_layer = None;
        self.persist_manifest()
    }

    /// Splits page `index` into two at `position` along `direction`,
    /// replacing it in place with the first half and inserting the second
    /// half immediately after — matching scantpaper's own `do_split_page`
    /// ordering (`request.data` inserts the new page before replacing the
    /// original, so the split always reads left-to-right/top-to-bottom in
    /// page order).
    ///
    /// Splits the page's fully-rendered image (`load_page_image` —
    /// rotation, crop, and adjustments already applied), not the raw base
    /// file: scantpaper's own `Page.image_object` *is* the working copy it
    /// mutates directly, but scanrpaper deliberately keeps every transform
    /// non-destructively layered on an untouched base PNG, so splitting
    /// the raw file at `position` would split the wrong image whenever the
    /// page is rotated or already cropped. Both halves are written as new
    /// files with rotation/crop/adjustments reset to default — the same
    /// "new baseline" pattern [`Document::apply_unpaper`] already
    /// established, since the pixels are already fully realized in the new
    /// files.
    ///
    /// `position` is clamped to `[1, axis_len - 1]` so neither half is
    /// ever zero-sized. No text-layer split: scanrpaper stores no per-page
    /// OCR text layer to carry over (OCR output goes straight into an
    /// export — see `gaps.md` #8).
    pub fn split_page(
        &mut self,
        index: usize,
        direction: SplitDirection,
        position: u32,
    ) -> io::Result<()> {
        if index >= self.pages.len() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such page"));
        }
        let image = self.load_page_image(index)?;
        let (width, height) = (image.width(), image.height());
        let (first, second) = match direction {
            SplitDirection::Vertical => {
                let position = position.clamp(1, width.saturating_sub(1).max(1));
                (
                    image.crop_imm(0, 0, position, height),
                    image.crop_imm(position, 0, width - position, height),
                )
            }
            SplitDirection::Horizontal => {
                let position = position.clamp(1, height.saturating_sub(1).max(1));
                (
                    image.crop_imm(0, 0, width, position),
                    image.crop_imm(0, position, width, height - position),
                )
            }
        };

        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let first_name = format!("{:04}-split-{unique}-a.png", index + 1);
        let second_name = format!("{:04}-split-{unique}-b.png", index + 1);
        first
            .save(self.session_dir.join(&first_name))
            .map_err(io::Error::other)?;
        second
            .save(self.session_dir.join(&second_name))
            .map_err(io::Error::other)?;

        // Neither half inherits a stored text_layer: its word-box
        // coordinates are relative to the pre-split page, and re-cropping
        // them per half (rather than simply dropping them) isn't
        // implemented yet — the user re-runs OCR on either half instead.
        let Some(page) = self.pages.get_mut(index) else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such page"));
        };
        *page = Page {
            file_name: first_name,
            rotation: Rotation::None,
            crop: None,
            adjustments: Adjustments::default(),
            text_layer: None,
        };
        self.pages.insert(
            index + 1,
            Page {
                file_name: second_name,
                rotation: Rotation::None,
                crop: None,
                adjustments: Adjustments::default(),
                text_layer: None,
            },
        );
        self.persist_manifest()
    }

    pub fn remove(&mut self, index: usize) -> io::Result<()> {
        if index < self.pages.len() {
            self.pages.remove(index);
        }
        self.persist_manifest()
    }

    /// Removes every page at an index in `indices` (out-of-range indices
    /// ignored), persisting the manifest once rather than once per page —
    /// the bulk-selection counterpart to [`Document::remove`]. Removes
    /// highest-index-first internally so earlier removals never shift the
    /// meaning of an index still queued for removal.
    pub fn remove_many(&mut self, indices: &[usize]) -> io::Result<()> {
        let mut sorted: Vec<usize> = indices.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        for &index in sorted.iter().rev() {
            if index < self.pages.len() {
                self.pages.remove(index);
            }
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

/// Every non-empty session directory under `base_dir` other than
/// `exclude` (the fresh session `Document::new` just created for this
/// launch) — i.e. every scan session from a prior run that was never
/// explicitly exported-and-abandoned or resumed, since scanrpaper has no
/// "close this session" action that would otherwise distinguish "finished
/// with this" from "crashed/quit before finishing." Sorted most-recent
/// first (by the `session-<unix-seconds>` directory name, descending).
/// Directories with a missing/unparseable manifest or zero pages are
/// silently skipped, not surfaced as errors — a session with nothing
/// scanned yet has nothing worth resuming.
pub fn find_resumable_sessions(base_dir: &Path, exclude: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(base_dir) else {
        return Vec::new();
    };

    let mut sessions: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path != exclude)
        .filter(|path| {
            fs::read(path.join(MANIFEST_FILE))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok())
                .is_some_and(|manifest| !manifest.pages.is_empty())
        })
        .collect();

    sessions.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    sessions
}

/// Permanently removes a resumable session's directory (manifest and every
/// page file in it) from disk. Used by `app.rs`'s `Message::
/// ConfirmDeleteResumableSession`, which gates this behind a confirmation
/// dialog since it's unrecoverable — unlike `Message::NewSession`, which
/// only stops referencing a session's directory, never deletes it.
///
/// Refuses any directory not named `session-*` (the shape `Document::new`
/// creates), as a guard on a recursive delete that sits next to the
/// user's scans: a bug that passed the sessions base directory, or some
/// other path, gets an error instead of wiping it.
pub fn delete_session(session_dir: &Path) -> io::Result<()> {
    let is_session_dir = session_dir
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("session-"));
    if !is_session_dir {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to delete {session_dir:?}: not a session directory"),
        ));
    }
    fs::remove_dir_all(session_dir)
}

/// How many resumable sessions `cap_resumable_sessions` keeps around.
/// Deliberately small: sessions are temporary, not storage (ADR 0007).
pub const MAX_RESUMABLE_SESSIONS: usize = 5;

/// Keeps at most `MAX_RESUMABLE_SESSIONS` entries in `sessions` (assumed
/// already sorted most-recent first, as `find_resumable_sessions` returns
/// them), permanently deleting every session beyond that cap from disk.
/// Without this, "scan a page, quit without exporting" repeated across
/// many app launches left an ever-growing pile of resumable sessions with
/// no way to age out — confirmed as real user-visible clutter in the
/// "N previous sessions detected" dropdown. Best-effort: a delete failure
/// for one directory is logged and skipped rather than aborting the
/// rest, same trade-off `persist_config` makes.
pub fn cap_resumable_sessions(sessions: &mut Vec<PathBuf>) {
    while sessions.len() > MAX_RESUMABLE_SESSIONS {
        if let Some(oldest) = sessions.pop()
            && let Err(err) = delete_session(&oldest)
        {
            tracing::warn!("could not delete old session {oldest:?}: {err}");
        }
    }
}

#[cfg(test)]
mod text_layer_probe {
    use super::{Document, TextWord};
    use image::{DynamicImage, Rgb, RgbImage};
    use std::path::PathBuf;

    fn temp_base_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-text-layer-test-{}-{name}",
            std::process::id()
        ))
    }

    fn word(text: &str) -> TextWord {
        TextWord {
            text: text.to_string(),
            x: 1,
            y: 2,
            width: 3,
            height: 4,
            confidence: 90.0,
        }
    }

    #[test]
    fn set_text_layer_persists_across_a_reload() {
        let base_dir = temp_base_dir("persist");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&DynamicImage::ImageRgb8(RgbImage::from_pixel(
                4,
                4,
                Rgb([0, 0, 0]),
            )))
            .expect("add page");

        document
            .set_text_layer(0, Some(vec![word("hello"), word("world")]))
            .expect("set_text_layer");

        let reloaded = Document::load(document.session_dir().to_path_buf()).expect("reload");
        assert_eq!(
            reloaded.pages()[0].text_layer,
            Some(vec![word("hello"), word("world")])
        );

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn set_text_word_corrects_one_words_text_without_touching_its_box() {
        let base_dir = temp_base_dir("correct");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&DynamicImage::ImageRgb8(RgbImage::from_pixel(
                4,
                4,
                Rgb([0, 0, 0]),
            )))
            .expect("add page");
        document
            .set_text_layer(0, Some(vec![word("helo"), word("world")]))
            .expect("set_text_layer");

        document
            .set_text_word(0, 0, "hello".to_string())
            .expect("set_text_word");

        let words = document.pages()[0].text_layer.as_ref().expect("text_layer");
        assert_eq!(words[0].text, "hello");
        assert_eq!(words[0].x, 1, "box must be unaffected by a text correction");
        assert_eq!(words[1].text, "world", "the other word must be unaffected");

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn set_text_word_out_of_range_is_a_silent_no_op_not_a_panic() {
        let base_dir = temp_base_dir("out-of-range");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&DynamicImage::ImageRgb8(RgbImage::from_pixel(
                4,
                4,
                Rgb([0, 0, 0]),
            )))
            .expect("add page");
        document
            .set_text_layer(0, Some(vec![word("hello")]))
            .expect("set_text_layer");

        document
            .set_text_word(0, 99, "oops".to_string())
            .expect("out-of-range word_index");
        document
            .set_text_word(99, 0, "oops".to_string())
            .expect("out-of-range page index");

        assert_eq!(
            document.pages()[0].text_layer.as_ref().unwrap()[0].text,
            "hello"
        );

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn new_pages_start_with_no_text_layer() {
        let base_dir = temp_base_dir("fresh");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&DynamicImage::ImageRgb8(RgbImage::from_pixel(
                4,
                4,
                Rgb([0, 0, 0]),
            )))
            .expect("add page");

        assert!(document.pages()[0].text_layer.is_none());

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}

#[cfg(test)]
mod page_statistics_probe {
    use super::Document;
    use image::{DynamicImage, Rgb, RgbImage};
    use std::path::PathBuf;

    fn temp_base_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-page-statistics-test-{}-{name}",
            std::process::id()
        ))
    }

    #[test]
    fn a_solid_white_page_has_zero_std_dev_and_a_mean_of_one() {
        let base_dir = temp_base_dir("white");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&DynamicImage::ImageRgb8(RgbImage::from_pixel(
                20,
                20,
                Rgb([255, 255, 255]),
            )))
            .expect("add page");

        let stats = document.page_statistics(0).expect("page_statistics");
        assert_eq!(stats.std_dev, 0.0, "a uniform page has zero variance");
        assert!(
            (stats.mean - 1.0).abs() < 1e-6,
            "pure white should normalize to mean 1.0, got {}",
            stats.mean
        );

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn a_solid_black_page_has_zero_std_dev_and_a_mean_of_zero() {
        let base_dir = temp_base_dir("black");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&DynamicImage::ImageRgb8(RgbImage::from_pixel(
                20,
                20,
                Rgb([0, 0, 0]),
            )))
            .expect("add page");

        let stats = document.page_statistics(0).expect("page_statistics");
        assert_eq!(stats.std_dev, 0.0);
        assert_eq!(stats.mean, 0.0);

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn a_half_black_half_white_page_has_high_std_dev_and_mid_mean() {
        let base_dir = temp_base_dir("checker");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&DynamicImage::ImageRgb8(RgbImage::from_fn(
                20,
                20,
                |x, _y| {
                    if x < 10 {
                        Rgb([0, 0, 0])
                    } else {
                        Rgb([255, 255, 255])
                    }
                },
            )))
            .expect("add page");

        let stats = document.page_statistics(0).expect("page_statistics");
        assert!(
            (stats.mean - 0.5).abs() < 1e-6,
            "half black/half white should average to mean 0.5, got {}",
            stats.mean
        );
        assert!(
            stats.std_dev > 0.4,
            "a half/half split should have high std_dev, got {}",
            stats.std_dev
        );

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn out_of_range_index_returns_an_error_instead_of_panicking() {
        let base_dir = temp_base_dir("out-of-range");
        let _ = std::fs::remove_dir_all(&base_dir);
        let document = Document::new(&base_dir).expect("new document");

        assert!(document.page_statistics(0).is_err());

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}

#[cfg(test)]
mod remove_many_probe {
    use super::Document;
    use image::{DynamicImage, Rgb, RgbImage};
    use std::path::PathBuf;

    fn temp_base_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-remove-many-test-{}-{name}",
            std::process::id()
        ))
    }

    fn tagged_page(tag: u8) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_pixel(2, 2, Rgb([tag, tag, tag])))
    }

    #[test]
    fn removes_every_requested_index_in_one_manifest_write() {
        let base_dir = temp_base_dir("basic");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        for tag in 0..5u8 {
            document.add_page(&tagged_page(tag)).expect("add page");
        }

        // Remove pages 1 and 3 (0-based) — should leave 0, 2, 4 in order,
        // regardless of the order `indices` is passed in.
        document.remove_many(&[3, 1]).expect("remove_many");

        assert_eq!(document.pages().len(), 3);
        let remaining: Vec<u8> = (0..3)
            .map(|i| {
                document
                    .load_page_image(i)
                    .expect("load page")
                    .to_rgb8()
                    .get_pixel(0, 0)
                    .0[0]
            })
            .collect();
        assert_eq!(remaining, vec![0, 2, 4]);

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn duplicate_and_out_of_range_indices_are_handled_gracefully() {
        let base_dir = temp_base_dir("dup-oob");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document.add_page(&tagged_page(0)).expect("add page");
        document.add_page(&tagged_page(1)).expect("add page");

        document
            .remove_many(&[0, 0, 99])
            .expect("remove_many with duplicate and out-of-range indices");

        assert_eq!(document.pages().len(), 1);
        assert_eq!(
            document
                .load_page_image(0)
                .expect("load page")
                .to_rgb8()
                .get_pixel(0, 0)
                .0[0],
            1
        );

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn empty_indices_is_a_no_op() {
        let base_dir = temp_base_dir("empty");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document.add_page(&tagged_page(0)).expect("add page");

        document
            .remove_many(&[])
            .expect("remove_many with no indices");

        assert_eq!(document.pages().len(), 1);

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}

#[cfg(test)]
mod add_page_naming_probe {
    use super::Document;
    use image::{DynamicImage, Rgb, RgbImage};
    use std::path::PathBuf;

    fn temp_base_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-add-page-naming-test-{}-{name}",
            std::process::id()
        ))
    }

    fn tagged_page(tag: u8) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_pixel(2, 2, Rgb([tag, tag, tag])))
    }

    fn first_pixel(document: &Document, index: usize) -> u8 {
        document
            .load_page_image(index)
            .expect("load page")
            .to_rgb8()
            .get_pixel(0, 0)
            .0[0]
    }

    /// Regression test: `add_page` used to derive its filename from
    /// `pages.len() + 1`, so deleting a middle page and scanning again
    /// reused the deleted page's successor's name — overwriting a
    /// still-referenced PNG and silently destroying that scan's pixels.
    #[test]
    fn rescanning_after_a_delete_never_overwrites_a_referenced_page_file() {
        let base_dir = temp_base_dir("delete-rescan");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        for tag in 0..3u8 {
            document.add_page(&tagged_page(tag)).expect("add page");
        }
        // Pages are now [0001.png = 0, 0002.png = 1, 0003.png = 2]; drop
        // the middle one so len() shrinks below the largest number in use.
        document.remove(1).expect("remove middle");

        document
            .add_page(&tagged_page(9))
            .expect("re-add after delete");

        assert_eq!(document.pages().len(), 3);
        assert_eq!(
            first_pixel(&document, 0),
            0,
            "earliest page must be untouched"
        );
        assert_eq!(
            first_pixel(&document, 1),
            2,
            "the surviving later page must keep its own pixels — its file \
             was the collision target under the old len()+1 naming"
        );
        assert_eq!(first_pixel(&document, 2), 9, "new page holds the new scan");

        // The damage (when it happened) was invisible until reload too:
        // the manifest kept pointing at the overwritten file. Prove the
        // fix survives one.
        let reloaded = Document::load(document.session_dir().to_path_buf()).expect("reload");
        assert_eq!(first_pixel(&reloaded, 1), 2);
        assert_eq!(first_pixel(&reloaded, 2), 9);

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    /// Deleting the *last* page is the case where old len()+1 naming
    /// happened to be safe; pin that removing pages can never make
    /// `add_page` reuse any referenced name by also exercising a tail
    /// delete plus rescan.
    #[test]
    fn rescanning_after_a_tail_delete_also_gets_a_fresh_name() {
        let base_dir = temp_base_dir("tail-delete-rescan");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        for tag in 0..3u8 {
            document.add_page(&tagged_page(tag)).expect("add page");
        }
        document.remove(2).expect("remove last");

        document
            .add_page(&tagged_page(7))
            .expect("re-add after tail delete");

        assert_eq!(document.pages().len(), 3);
        assert_eq!(first_pixel(&document, 1), 1);
        assert_eq!(first_pixel(&document, 2), 7);

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    /// The no-delete path keeps the canonical `NNNN.png` scheme in scan
    /// order — `app.rs`'s `load_all_pages_probe` (and any user habit)
    /// relies on fresh sessions numbering from 0001 upward.
    #[test]
    fn fresh_sessions_still_number_files_from_one_in_scan_order() {
        let base_dir = temp_base_dir("canonical");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        for tag in 0..3u8 {
            document.add_page(&tagged_page(tag)).expect("add page");
        }

        let names: Vec<&str> = document
            .pages()
            .iter()
            .map(|page| page.file_name.as_str())
            .collect();
        assert_eq!(names, vec!["0001.png", "0002.png", "0003.png"]);

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}

#[cfg(test)]
mod crop_clamp_probe {
    use super::{CropRect, Document};
    use image::{DynamicImage, RgbImage};

    fn rect(x: u32, y: u32, width: u32, height: u32) -> CropRect {
        CropRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn an_in_bounds_rect_is_unchanged() {
        assert_eq!(
            rect(10, 20, 30, 40).clamped_to(100, 100),
            Some(rect(10, 20, 30, 40))
        );
    }

    #[test]
    fn an_origin_on_the_far_edge_still_keeps_one_pixel() {
        // The old `set_crop` clamp allowed x == width, giving width 0.
        assert_eq!(
            rect(100, 100, 50, 50).clamped_to(100, 100),
            Some(rect(99, 99, 1, 1))
        );
    }

    #[test]
    fn an_oversized_or_zero_size_is_trimmed_into_range() {
        assert_eq!(
            rect(60, 0, 500, 0).clamped_to(100, 80),
            Some(rect(60, 0, 40, 1))
        );
    }

    #[test]
    fn a_zero_sized_image_has_no_crop() {
        assert_eq!(rect(0, 0, 1, 1).clamped_to(0, 10), None);
    }

    /// The stale-crop case: a crop near the bottom of a portrait page,
    /// then a rotation makes the page shorter than the crop's `y`. The
    /// render must still produce a real, non-empty image.
    #[test]
    fn a_crop_made_stale_by_rotation_still_renders_a_non_empty_page() {
        let base_dir =
            std::env::temp_dir().join(format!("scanrpaper-crop-clamp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&DynamicImage::ImageRgb8(RgbImage::new(40, 100)))
            .expect("add page");
        document
            .set_crop(0, Some(rect(0, 80, 40, 20)))
            .expect("set crop");
        document.rotate(0, true).expect("rotate");

        let image = document.load_page_image(0).expect("load");
        assert!(image.width() >= 1 && image.height() >= 1);
        assert!(image.width() <= 100 && image.height() <= 40);
        std::fs::remove_dir_all(&base_dir).ok();
    }
}

#[cfg(test)]
mod split_page_probe {
    use super::{Document, SplitDirection};
    use image::{DynamicImage, Rgb, RgbImage};
    use std::path::PathBuf;

    fn temp_base_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-split-page-test-{}-{name}",
            std::process::id()
        ))
    }

    /// A plain solid-color page — content doesn't matter for tests that
    /// only check page count/ordering, not split correctness.
    fn solid_page(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_pixel(width, height, Rgb([128, 128, 128])))
    }

    fn vertical_halves(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |x, _y| {
            if x < width / 2 {
                Rgb([0, 0, 0])
            } else {
                Rgb([255, 255, 255])
            }
        }))
    }

    fn horizontal_halves(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |_x, y| {
            if y < height / 2 {
                Rgb([0, 0, 0])
            } else {
                Rgb([255, 255, 255])
            }
        }))
    }

    #[test]
    fn vertical_split_replaces_the_page_and_inserts_the_second_half_after_it() {
        let base_dir = temp_base_dir("vertical");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&vertical_halves(10, 6))
            .expect("add page");

        document
            .split_page(0, SplitDirection::Vertical, 5)
            .expect("split_page");

        assert_eq!(document.pages().len(), 2);
        let first = document.load_page_image(0).expect("load first half");
        let second = document.load_page_image(1).expect("load second half");
        assert_eq!((first.width(), first.height()), (5, 6));
        assert_eq!((second.width(), second.height()), (5, 6));
        assert_eq!(first.to_rgb8().get_pixel(0, 0), &Rgb([0, 0, 0]));
        assert_eq!(second.to_rgb8().get_pixel(0, 0), &Rgb([255, 255, 255]));
        // Both halves start with no leftover rotation/crop/adjustments —
        // the "new baseline" `apply_unpaper` already established.
        assert!(document.pages()[0].crop.is_none());
        assert!(document.pages()[1].crop.is_none());

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn horizontal_split_divides_top_and_bottom() {
        let base_dir = temp_base_dir("horizontal");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&horizontal_halves(6, 10))
            .expect("add page");

        document
            .split_page(0, SplitDirection::Horizontal, 5)
            .expect("split_page");

        assert_eq!(document.pages().len(), 2);
        let first = document.load_page_image(0).expect("load first half");
        let second = document.load_page_image(1).expect("load second half");
        assert_eq!((first.width(), first.height()), (6, 5));
        assert_eq!((second.width(), second.height()), (6, 5));
        assert_eq!(first.to_rgb8().get_pixel(0, 0), &Rgb([0, 0, 0]));
        assert_eq!(second.to_rgb8().get_pixel(0, 0), &Rgb([255, 255, 255]));

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn splitting_a_second_page_inserts_immediately_after_it_not_at_the_end() {
        let base_dir = temp_base_dir("insert-position");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document.add_page(&solid_page(4, 4)).expect("add page 0");
        document
            .add_page(&vertical_halves(10, 6))
            .expect("add page 1");
        document.add_page(&solid_page(4, 4)).expect("add page 2");

        document
            .split_page(1, SplitDirection::Vertical, 5)
            .expect("split_page");

        assert_eq!(document.pages().len(), 4);
        // page 0 unchanged, pages 1+2 are the split halves, page 3 is the
        // original page 2 shifted down.
        let split_first = document.load_page_image(1).expect("split first half");
        let split_second = document.load_page_image(2).expect("split second half");
        assert_eq!((split_first.width(), split_first.height()), (5, 6));
        assert_eq!((split_second.width(), split_second.height()), (5, 6));

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn position_is_clamped_so_neither_half_is_ever_zero_sized() {
        let base_dir = temp_base_dir("clamp");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");
        document
            .add_page(&vertical_halves(10, 6))
            .expect("add page");

        document
            .split_page(0, SplitDirection::Vertical, 0)
            .expect("split_page with position 0");

        assert_eq!(document.pages().len(), 2);
        let first = document.load_page_image(0).expect("load first half");
        let second = document.load_page_image(1).expect("load second half");
        assert_eq!(first.width(), 1, "position 0 should clamp up to 1");
        assert_eq!(second.width(), 9);

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn out_of_range_index_returns_an_error_instead_of_panicking() {
        let base_dir = temp_base_dir("out-of-range");
        let _ = std::fs::remove_dir_all(&base_dir);
        let mut document = Document::new(&base_dir).expect("new document");

        assert!(document.split_page(0, SplitDirection::Vertical, 5).is_err());

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}

#[cfg(test)]
mod resumable_sessions_probe {
    use super::{
        Document, Manifest, Page, Rotation, cap_resumable_sessions, delete_session,
        find_resumable_sessions,
    };
    use std::path::PathBuf;

    #[test]
    fn session_label_parses_the_unix_timestamp_in_the_directory_name() {
        // 1755590400 = 2025-08-19T08:00:00Z
        assert_eq!(
            Document::session_label(std::path::Path::new("/tmp/sessions/session-1755590400")),
            chrono::DateTime::from_timestamp(1755590400, 0)
                .unwrap()
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        );
    }

    #[test]
    fn session_label_falls_back_to_the_raw_directory_name_when_unparseable() {
        assert_eq!(
            Document::session_label(std::path::Path::new("/tmp/sessions/not-a-session-dir")),
            "not-a-session-dir"
        );
    }

    fn temp_base_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "scanrpaper-resumable-sessions-test-{}-{name}",
            std::process::id()
        ))
    }

    fn write_session(base_dir: &std::path::Path, name: &str, page_count: usize) -> PathBuf {
        let session_dir = base_dir.join(name);
        std::fs::create_dir_all(&session_dir).expect("create session dir");
        let pages = (0..page_count)
            .map(|i| Page {
                file_name: format!("{i:04}.png"),
                rotation: Rotation::None,
                crop: None,
                adjustments: super::Adjustments::default(),
                text_layer: None,
            })
            .collect();
        let manifest = Manifest { pages };
        let bytes = serde_json::to_vec_pretty(&manifest).expect("serialize manifest");
        std::fs::write(session_dir.join(super::MANIFEST_FILE), bytes).expect("write manifest");
        session_dir
    }

    #[test]
    fn excludes_the_current_session_and_empty_or_manifestless_sessions_sorted_newest_first() {
        let base_dir = temp_base_dir("basic");
        let _ = std::fs::remove_dir_all(&base_dir);

        let current = write_session(&base_dir, "session-3", 0); // the "just created" session
        let older = write_session(&base_dir, "session-1", 2);
        let newer = write_session(&base_dir, "session-2", 1);
        write_session(&base_dir, "session-4", 0); // abandoned but empty — never scanned
        std::fs::create_dir_all(base_dir.join("session-5")).expect("create dir"); // no manifest at all

        let found = find_resumable_sessions(&base_dir, &current);

        assert_eq!(found, vec![newer, older]);

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn missing_base_dir_returns_empty_rather_than_erroring() {
        let base_dir = temp_base_dir("missing");
        let _ = std::fs::remove_dir_all(&base_dir);

        assert!(find_resumable_sessions(&base_dir, &base_dir.join("session-x")).is_empty());
    }

    #[test]
    fn delete_session_refuses_a_directory_not_named_like_a_session() {
        let base_dir = temp_base_dir("delete-guard");
        let _ = std::fs::remove_dir_all(&base_dir);
        std::fs::create_dir_all(base_dir.join("keep")).expect("create dir");
        assert!(delete_session(&base_dir).is_err());
        assert!(delete_session(&base_dir.join("keep")).is_err());
        assert!(base_dir.join("keep").exists());
        std::fs::remove_dir_all(&base_dir).ok();
    }

    #[test]
    fn delete_session_removes_the_directory_and_its_contents() {
        let base_dir = temp_base_dir("delete");
        let _ = std::fs::remove_dir_all(&base_dir);

        let session_dir = write_session(&base_dir, "session-1", 2);
        std::fs::write(
            session_dir.join("0000.png"),
            b"not a real png, just a probe file",
        )
        .expect("write page file");
        assert!(session_dir.is_dir());

        delete_session(&session_dir).expect("delete session");

        assert!(!session_dir.exists());

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn cap_resumable_sessions_keeps_only_the_most_recent_and_deletes_the_rest_from_disk() {
        let base_dir = temp_base_dir("cap");
        let _ = std::fs::remove_dir_all(&base_dir);

        // 7 sessions, already sorted most-recent-first as
        // `find_resumable_sessions` would return them.
        let mut sessions: Vec<PathBuf> = (1..=7)
            .rev()
            .map(|n| write_session(&base_dir, &format!("session-{n}"), 1))
            .collect();
        let kept: Vec<PathBuf> = sessions[..5].to_vec();
        let dropped: Vec<PathBuf> = sessions[5..].to_vec();

        cap_resumable_sessions(&mut sessions);

        assert_eq!(sessions, kept);
        for dir in &kept {
            assert!(dir.exists(), "{dir:?} should still exist");
        }
        for dir in &dropped {
            assert!(!dir.exists(), "{dir:?} should have been deleted");
        }

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn cap_resumable_sessions_is_a_no_op_at_or_under_the_cap() {
        let base_dir = temp_base_dir("under-cap");
        let _ = std::fs::remove_dir_all(&base_dir);

        let mut sessions: Vec<PathBuf> = (1..=3)
            .rev()
            .map(|n| write_session(&base_dir, &format!("session-{n}"), 1))
            .collect();
        let original = sessions.clone();

        cap_resumable_sessions(&mut sessions);

        assert_eq!(sessions, original);
        for dir in &original {
            assert!(dir.exists());
        }

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}

#[cfg(test)]
mod new_session_dir_probe {
    use super::Document;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A session directory that already exists under the name the next
    /// session would take keeps its manifest and pages.
    #[test]
    fn a_new_session_never_adopts_an_existing_directory() {
        let base = std::env::temp_dir().join(format!("scanrpaper-newdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        // Cover the second we're in and the next, in case it ticks over.
        let manifest = r#"{"pages":[{"file_name":"page-1.png","rotation":"None"}]}"#;
        for secs in [now, now + 1] {
            let dir = base.join(format!("session-{secs}"));
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("manifest.json"), manifest).unwrap();
        }

        let first = Document::new(&base).unwrap();
        let second = Document::new(&base).unwrap();

        assert_ne!(first.session_dir(), second.session_dir());
        for secs in [now, now + 1] {
            let dir = base.join(format!("session-{secs}"));
            assert_ne!(first.session_dir(), dir);
            assert_eq!(
                std::fs::read_to_string(dir.join("manifest.json")).unwrap(),
                manifest
            );
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_suffixed_session_is_labelled_with_its_time() {
        let plain = std::path::Path::new("/x/session-1796594948");
        let suffixed = std::path::Path::new("/x/session-1796594948-2");
        assert_eq!(
            Document::session_label(suffixed),
            Document::session_label(plain)
        );
        assert_ne!(Document::session_label(plain), "session-1796594948");
    }
}
