//! luneo's renderer: instanced SDF quads and text on Vulkan, rendered into dmabufs the
//! compositor accepts, synchronised with explicit sync (one timeline per image).
//!
//! Usage per frame: [`Renderer::canvas`] → draw in logical coordinates → [`Renderer::render`]
//! into the [`ImagePool`] of the surface → hand the returned [`Frame`] to the compositor.
//! Text up to [`ATLAS_MAX_PX`] (logical) comes from a hinted bitmap atlas, larger text is drawn
//! from the glyph outlines on the GPU.
//!
//! Images are textures in a bindless array, each uploaded at exactly the pixel size it is drawn
//! at. The caller names an image by an opaque key; [`Canvas::image`] draws it if present and
//! otherwise notes the (key, size) in [`Renderer::take_missing`], so the caller can decode it
//! (off the frame path) and hand the pixels to [`Renderer::put_image`].

mod atlas;
pub mod theme;
pub mod saver;
pub mod wopr;
mod land;
pub mod marks;
mod gpu;
mod probe;
mod shm;
mod vector;

pub use probe::{Present, RenderPath};

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::time::Duration;

use cosmic_text::{Attrs, Buffer, CacheKey, Family, FeatureTag, FontFeatures, FontSystem, Metrics, Shaping, Style, SwashCache, Weight, fontdb};
use gpu::{Buf, Gpu, Grave, Push, Target, Tex};

/// Largest logical font size drawn from the bitmap atlas (the author's blind A/B in M2b).
pub const ATLAS_MAX_PX: f32 = 14.0;

/// [`ATLAS_MAX_PX`], or `LUNEO_ATLAS_MAX_PX` for text comparisons (0: all vector, 99: all bitmap).
fn atlas_max_px() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("LUNEO_ATLAS_MAX_PX").ok().and_then(|v| v.parse().ok()).unwrap_or(ATLAS_MAX_PX))
}

/// DRM fourcc of the images (`AR24`).
pub const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");

/// RGBA colour, straight (not premultiplied) alpha.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const fn hex(v: u32) -> Rgba {
        Rgba((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)
    }
    pub const fn with_alpha(self, a: f32) -> Rgba {
        Rgba(self.0, self.1, self.2, (a * 255.0) as u8)
    }
}

/// Text style in logical units.
#[derive(Clone, Copy, Debug)]
pub struct Font {
    pub family: &'static str,
    pub size: f32,
    pub weight: u16,
}

/// Attributes of `f` for everything but digits.
fn base_attrs(f: Font) -> Attrs<'static> {
    Attrs::new().family(Family::Name(f.family)).weight(Weight(f.weight))
}

/// `a` with tabular figures: digits keep one width, so a ticking clock or a changing percentage
/// doesn't shift the text around it (Adwaita Sans' digits are proportional, B-028; a no-op for
/// monospace fonts). For digits only: the feature also widens the hyphen ("USB - C").
fn tabular(a: Attrs<'static>) -> Attrs<'static> {
    let mut feats = FontFeatures::new();
    feats.enable(FeatureTag::new(b"tnum"));
    a.font_features(feats)
}

/// `text` cut into runs of digits and of everything else: (run, is digits).
fn digit_runs(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let digits = rest.chars().next()?.is_ascii_digit();
        let end = rest.find(|c: char| c.is_ascii_digit() != digits).unwrap_or(rest.len());
        let (run, tail) = rest.split_at(end);
        rest = tail;
        Some((run, digits))
    })
}

/// Style of one span in [`Canvas::rich_at`].
#[derive(Clone, Copy, Debug)]
pub struct SpanStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub color: Rgba,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Inst {
    rect: [f32; 4],
    color: [f32; 4],
    a: [f32; 4],
    b: [f32; 4],
}

/// An image at one physical size: (caller's key, width, height).
pub type ImageKey = (u64, u32, u32);

struct ImgEntry {
    slot: u32,
    bytes: usize,
    /// Canvas count at the last draw (LRU).
    used: u64,
    /// Kept out of [`Renderer::trim_images`] (backgrounds).
    pinned: bool,
}

/// Everything a frame's content touches (borrowed by [`Canvas`]).
struct Content {
    /// Every corner is square ([`Renderer::set_square`]).
    square: bool,
    fonts: FontSystem,
    swash: SwashCache,
    vector: vector::GlyphCache,
    atlas: atlas::Atlas,
    insts: Vec<Inst>,
    /// Clip changes: from instance `.0` on, draw only inside `.1` (physical x, y, w, h; None: all).
    clips: Vec<(u32, Option<[i32; 4]>)>,
    images: HashMap<ImageKey, ImgEntry>,
    missing: Vec<ImageKey>,
    canvases: u64,
    /// Free texture slots.
    free_slots: Vec<u32>,
    /// Images put since the last frame: (slot, w, h, pixels).
    uploads: Vec<(u32, u32, u32, Vec<u8>)>,
    /// Whether a font has colour glyph tables (emoji).
    color_fonts: HashMap<fontdb::ID, bool>,
    /// Colour glyphs as images: (image key, left, top); None when the glyph has no colour image.
    color_glyphs: HashMap<CacheKey, Option<(ImageKey, i32, i32)>>,
    next_color: u64,
}

/// Memory held for text, for measurements.
#[derive(Debug, Clone, Copy)]
pub struct Stats {
    pub atlas_glyphs: usize,
    pub atlas_bytes: usize,
    pub vector_bytes: usize,
    pub gpu_text_bytes: usize,
    pub images: usize,
    pub image_bytes: usize,
}

pub struct Renderer {
    gpu: Gpu,
    c: Content,
    glyph_buf: Option<Buf>,
    glyphs_uploaded: usize,
    atlas_buf: Option<Buf>,
    atlas_uploaded: usize,
    next_id: u64,
    /// Texture per slot.
    texs: Vec<Option<Tex>>,
    /// Freed resources waiting for the GPU to pass a submit; slots return after that.
    graves: Vec<(u64, Grave, Option<u32>)>,
}

/// One rendered image. `new` is set the first time an image is presented.
pub struct Frame {
    pub id: u64,
    pub new: Option<NewImage>,
    pub acquire: u64,
    pub release: u64,
}

/// Most images [`Renderer::try_render`] keeps per surface size: two in practice, more only
/// while the compositor holds on to them.
pub const MAX_IMAGES: usize = 4;

/// Why [`Renderer::try_render`] produced no frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    /// Every image is still held by the compositor: skip this frame and draw again later.
    Busy,
    /// The Vulkan device is lost: drop the renderer (and its pools) and create a new one.
    Lost,
    /// Any other GPU error (out of memory, …); nothing was submitted.
    Failed(String),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderError::Busy => f.write_str("all images busy"),
            RenderError::Lost => f.write_str("device lost"),
            RenderError::Failed(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for RenderError {}

impl From<ash::vk::Result> for RenderError {
    fn from(r: ash::vk::Result) -> RenderError {
        if r == ash::vk::Result::ERROR_DEVICE_LOST { RenderError::Lost } else { RenderError::Failed(r.to_string()) }
    }
}

/// An image to import once as wl_buffer (`w`×`h` physical pixels, ARGB8888 premultiplied).
pub struct NewImage {
    pub w: u32,
    pub h: u32,
    pub buf: NewBuffer,
}

/// How a [`NewImage`] is shared with the compositor (one kind per renderer, see [`Renderer::path`]).
pub enum NewBuffer {
    /// linux-dmabuf buffer plus timeline (drm-syncobj).
    Dmabuf {
        modifier: u64,
        /// (fd, offset, stride) per memory plane.
        planes: Vec<(OwnedFd, u32, u32)>,
        /// DRM syncobj fd of the image's timeline semaphore.
        timeline: OwnedFd,
    },
    /// wl_shm pool of `size` bytes over `fd`, one buffer at offset 0 (wl_shm format argb8888).
    /// The frame is complete when [`Renderer::try_render`] returns; report the compositor's
    /// wl_buffer.release with [`Renderer::buffer_released`].
    Shm { fd: OwnedFd, stride: u32, size: u32 },
}

struct Slot {
    id: u64,
    target: Target,
}

/// The images of one surface (two in practice: one shown, one being drawn).
#[derive(Default)]
pub struct ImagePool {
    slots: Vec<Slot>,
    freed: Vec<u64>,
    /// [`Renderer::try_render_now`]: since when every image of the size is held (it grows after
    /// [`BUSY_GROW`] instead of blocking).
    busy_since: Option<std::time::Instant>,
}

/// How long [`Renderer::try_render_now`] answers Busy before it adds an image anyway.
const BUSY_GROW: Duration = Duration::from_millis(100);
/// Images up to this many pixels are added at once when all are held (a third small buffer
/// costs less than a skipped frame).
const SMALL_PX: u64 = 1 << 20;

impl ImagePool {
    /// Image ids that are gone: destroy their wl_buffer and timeline.
    pub fn take_freed(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.freed)
    }
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

impl Renderer {
    /// `main_device`: the compositor's dev_t from linux-dmabuf feedback (None: it has none);
    /// `modifiers`: the ARGB8888 modifiers it accepts on that device. Only `font_files` are
    /// loaded. Picks the device and path ([`Renderer::path`]): dmabuf on the compositor's GPU
    /// when it can, else wl_shm on any device with the core features.
    pub fn new(main_device: Option<u64>, modifiers: &[u64], font_files: &[&str]) -> Result<Renderer, String> {
        let gpu = Gpu::new(main_device, modifiers)?;
        let mut db = fontdb::Database::new();
        for f in font_files {
            if let Err(e) = db.load_font_file(f) {
                eprintln!("luneo-render: font {f}: {e}");
            }
        }
        db.load_font_source(fontdb::Source::Binary(std::sync::Arc::new(theme::TERMINAL_FONT_DATA)));
        Ok(Renderer {
            gpu,
            c: Content {
                fonts: FontSystem::new_with_locale_and_db("en-US".into(), db),
                swash: SwashCache::new(),
                vector: vector::GlyphCache::default(),
                atlas: atlas::Atlas::default(),
                insts: Vec::new(),
                clips: Vec::new(),
                images: HashMap::new(),
                missing: Vec::new(),
                canvases: 0,
                free_slots: (0..gpu::MAX_TEX).rev().collect(),
                uploads: Vec::new(),
                color_fonts: HashMap::new(),
                color_glyphs: HashMap::new(),
                next_color: 0,
                square: false,
            },
            glyph_buf: None,
            glyphs_uploaded: 0,
            atlas_buf: None,
            atlas_uploaded: 0,
            next_id: 0,
            texs: (0..gpu::MAX_TEX).map(|_| None).collect(),
            graves: Vec::new(),
        })
    }

    /// Draws every corner square from now on, whatever radius is asked for (a theme with radius 0).
    pub fn set_square(&mut self, on: bool) {
        self.c.square = on;
    }

    /// The device and the way frames reach the compositor.
    pub fn path(&self) -> &RenderPath {
        &self.gpu.path
    }

    /// Starts a new frame at `scale` (physical pixels per logical pixel).
    pub fn canvas(&mut self, scale: f32) -> Canvas<'_> {
        /// Frames a shaped run stays cached without being used (every surface's frame counts).
        const SHAPE_AGES: u64 = 240;
        self.c.insts.clear();
        self.c.clips.clear();
        self.c.canvases += 1;
        // Shaped runs are kept between frames (the same labels are measured and drawn again and again); what no
        // frame used for a while goes.
        self.c.fonts.shape_run_cache.trim(SHAPE_AGES);
        Canvas { c: &mut self.c, s: scale, alpha: 1.0, dx: 0.0, dy: 0.0 }
    }

    /// Starts a frame with `kept`'s content already drawn, for additions on top (no layout or
    /// text shaping again). None when the scale differs or an image it drew is gone (trimmed):
    /// paint the whole frame instead.
    /// `tails` are checked the same way (drawn later with [`Canvas::append`]).
    pub fn canvas_from(&mut self, kept: &Kept, tails: &[&Kept], scale: f32) -> Option<Canvas<'_>> {
        let all = || std::iter::once(kept).chain(tails.iter().copied());
        if all().any(|k| k.scale != scale || k.images.iter().any(|(key, slot)| self.c.images.get(key).is_none_or(|e| e.slot != *slot))) {
            return None;
        }
        self.c.canvases += 1;
        let now = self.c.canvases;
        for k in all() {
            for (key, _) in &k.images {
                if let Some(e) = self.c.images.get_mut(key) {
                    e.used = now;
                }
            }
        }
        self.c.insts.clear();
        self.c.insts.extend_from_slice(&kept.insts);
        self.c.clips.clear();
        self.c.clips.extend_from_slice(&kept.clips);
        Some(Canvas { c: &mut self.c, s: scale, alpha: 1.0, dx: 0.0, dy: 0.0 })
    }

    /// Instance ranges with their clip: (first, count, clip).
    fn segments(&self) -> Vec<(u32, u32, Option<[i32; 4]>)> {
        segments(&self.c.clips, self.c.insts.len() as u32)
    }

    pub fn stats(&self) -> Stats {
        Stats {
            atlas_glyphs: self.c.atlas.glyphs(),
            atlas_bytes: self.c.atlas.data.len(),
            vector_bytes: self.c.vector.data.len() * 16,
            gpu_text_bytes: self.glyph_buf.as_ref().map_or(0, |b| b.size) + self.atlas_buf.as_ref().map_or(0, |b| b.size),
            images: self.c.images.len(),
            image_bytes: self.c.images.values().map(|e| e.bytes).sum(),
        }
    }

    /// A fingerprint of the frame painted so far (instances, clips, pending image uploads): equal
    /// for two frames that would show the same pixels (frame audit, B-195).
    /// Cheap (a multiply per word): it runs before every frame.
    pub fn content_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |v: u64| h = (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
        for i in &self.c.insts {
            for v in i.rect.iter().chain(&i.color).chain(&i.a).chain(&i.b) {
                mix(v.to_bits() as u64);
            }
        }
        for (at, clip) in &self.c.clips {
            mix(*at as u64);
            for v in clip.unwrap_or([-1; 4]) {
                mix(v as u32 as u64);
            }
        }
        mix(self.c.uploads.len() as u64);
        h
    }

    /// The frame painted so far hides everything under a `w`x`h` px surface: its first shape is an opaque, square,
    /// unclipped box over all of it (what comes later is blended over that and can't uncover it).
    pub fn covers(&self, w: u32, h: u32) -> bool {
        let clipped = self.c.clips.iter().any(|(at, clip)| *at == 0 && clip.is_some());
        self.c.insts.first().is_some_and(|i| !clipped && covers(i, w as f32, h as f32))
    }

    /// Images [`Canvas::image`] asked for but doesn't have, each once until put.
    pub fn take_missing(&mut self) -> Vec<ImageKey> {
        std::mem::take(&mut self.c.missing)
    }

    /// Adds (or replaces) an image: `px` is premultiplied RGBA, `w`×`h` as in `key`.
    /// Uploaded with the next frame. Returns false when all slots are taken.
    pub fn put_image(&mut self, key: ImageKey, px: Vec<u8>) -> bool {
        assert_eq!(px.len(), (key.1 * key.2 * 4) as usize, "image size");
        self.collect_graves();
        self.drop_image(key);
        let Some(slot) = self.c.free_slots.pop() else { return false };
        let bytes = px.len();
        self.c.uploads.push((slot, key.1, key.2, px));
        self.c.images.insert(key, ImgEntry { slot, bytes, used: self.c.canvases, pinned: false });
        true
    }

    /// Keys of all images held.
    pub fn image_keys(&self) -> Vec<ImageKey> {
        self.c.images.keys().copied().collect()
    }

    pub fn has_image(&self, key: ImageKey) -> bool {
        self.c.images.contains_key(&key)
    }

    /// Frees an image (once the GPU is done with frames that use it).
    pub fn drop_image(&mut self, key: ImageKey) {
        let Some(e) = self.c.images.remove(&key) else { return };
        if let Some(i) = self.c.uploads.iter().position(|u| u.0 == e.slot) {
            self.c.uploads.swap_remove(i);
            self.c.free_slots.push(e.slot);
        } else if let Some(t) = self.texs[e.slot as usize].take() {
            self.graves.push((self.gpu.submitted(), Grave::Tex(t), Some(e.slot)));
        }
    }

    /// Keeps an image out of trimming (or gives it back to it).
    pub fn pin_image(&mut self, key: ImageKey, pinned: bool) {
        if let Some(e) = self.c.images.get_mut(&key) {
            e.pinned = pinned;
        }
    }

    /// Frees the least recently drawn unpinned images until they take at most `budget` bytes;
    /// images drawn in the latest `keep` canvases stay. Returns the dropped keys.
    pub fn trim_images(&mut self, budget: usize, keep: u64) -> Vec<ImageKey> {
        let mut total: usize = self.c.images.values().filter(|e| !e.pinned).map(|e| e.bytes).sum();
        if total <= budget {
            return Vec::new();
        }
        let mut by_age: Vec<(u64, ImageKey, usize)> =
            self.c.images.iter().filter(|(_, e)| !e.pinned).map(|(k, e)| (e.used, *k, e.bytes)).collect();
        by_age.sort_unstable();
        let mut dropped = Vec::new();
        for (used, k, bytes) in by_age {
            if total <= budget || used + keep > self.c.canvases {
                break;
            }
            self.drop_image(k);
            total -= bytes;
            dropped.push(k);
        }
        dropped
    }

    fn collect_graves(&mut self) {
        if self.graves.is_empty() {
            return;
        }
        let done = self.gpu.completed();
        let mut i = 0;
        while i < self.graves.len() {
            if self.graves[i].0 <= done {
                let (_, g, slot) = self.graves.swap_remove(i);
                self.gpu.bury(g);
                self.c.free_slots.extend(slot);
            } else {
                i += 1;
            }
        }
    }

    /// Submits pending image uploads (before the frame that draws them, on the same queue).
    fn flush_uploads(&mut self) {
        self.collect_graves();
        if self.c.uploads.is_empty() {
            return;
        }
        let ups = std::mem::take(&mut self.c.uploads);
        let items: Vec<(u32, u32, &[u8], u32)> = ups.iter().map(|(slot, w, h, px)| (*w, *h, px.as_slice(), *slot)).collect();
        match self.gpu.upload_textures(&items) {
            Ok((texs, graves, value)) => {
                for t in texs {
                    let slot = t.slot as usize;
                    self.texs[slot] = Some(t);
                }
                self.graves.extend(graves.into_iter().map(|g| (value, g, None)));
            }
            Err(e) => {
                eprintln!("luneo-render: image upload: {e}");
                let slots: Vec<u32> = ups.iter().map(|u| u.0).collect();
                self.c.images.retain(|_, e| !slots.contains(&e.slot));
                self.c.free_slots.extend(slots);
            }
        }
    }

    /// Appends new text data to its GPU buffer; grows the buffer (after the GPU is idle) when full.
    fn upload<T: Copy>(gpu: &Gpu, buf: &mut Option<Buf>, uploaded: &mut usize, data: &[T]) {
        let item = std::mem::size_of::<T>();
        let need = data.len().max(1) * item;
        if buf.as_ref().is_none_or(|b| b.size < need) {
            if let Some(old) = buf.take() {
                gpu.wait_idle();
                gpu.destroy_buf(old);
            }
            *buf = Some(gpu.create_buf(need.next_power_of_two().max(64 * 1024)).expect("text buffer"));
            *uploaded = 0;
        }
        if *uploaded < data.len() {
            gpu.write_buf(buf.as_ref().unwrap(), *uploaded, &data[*uploaded..]);
            *uploaded = data.len();
        }
    }

    /// Renders the canvas content into an image of `pool` (`w`×`h` physical pixels).
    /// GPU work is submitted, not waited for. Panics on GPU errors; prefer [`Renderer::try_render`].
    pub fn render(&mut self, pool: &mut ImagePool, w: u32, h: u32) -> Frame {
        self.render_in(pool, w, h, MAX_IMAGES, true).unwrap_or_else(|e| panic!("luneo-render: {e}"))
    }

    /// Like [`Renderer::render`], but returns GPU errors instead of panicking. When every image of
    /// this size is still held by the compositor it waits up to 100 ms for the oldest, then adds one
    /// up to [`MAX_IMAGES`]; at that limit it draws into the oldest anyway (a compositor that never
    /// reports releases must not stop the surface). [`RenderError::Lost`] means the device is gone:
    /// recreate the renderer.
    pub fn try_render(&mut self, pool: &mut ImagePool, w: u32, h: u32) -> Result<Frame, RenderError> {
        self.render_in(pool, w, h, MAX_IMAGES, true)
    }

    /// Like [`Renderer::try_render`], but never blocks the caller's event loop: with every image
    /// held, a small surface gets another image at once, a large one answers
    /// [`RenderError::Busy`] (draw again a moment later) and grows only after 100 ms of that.
    pub fn try_render_now(&mut self, pool: &mut ImagePool, w: u32, h: u32) -> Result<Frame, RenderError> {
        self.render_in(pool, w, h, MAX_IMAGES, false)
    }

    fn render_in(&mut self, pool: &mut ImagePool, w: u32, h: u32, max: usize, block: bool) -> Result<Frame, RenderError> {
        self.flush_uploads();
        Self::upload(&self.gpu, &mut self.glyph_buf, &mut self.glyphs_uploaded, &self.c.vector.data);
        Self::upload(&self.gpu, &mut self.atlas_buf, &mut self.atlas_uploaded, &self.c.atlas.data);
        let gpu = &self.gpu;
        let fits = |s: &Slot| (s.target.w, s.target.h) == (w, h);

        // Retire images with a stale size once the compositor let go of them, and extra images
        // of this size (grown while all were busy) once another free one remains.
        let mut free_fit = pool.slots.iter().filter(|s| fits(s) && gpu.is_free(&s.target)).count();
        let mut n_fit = pool.slots.iter().filter(|s| fits(s)).count();
        let mut i = 0;
        while i < pool.slots.len() {
            let s = &pool.slots[i];
            let extra = fits(s) && n_fit > 2 && free_fit > 1;
            if (!fits(s) || extra) && gpu.is_free(&s.target) {
                if extra {
                    n_fit -= 1;
                    free_fit -= 1;
                }
                let s = pool.slots.swap_remove(i);
                pool.freed.push(s.id);
                gpu.destroy_target(s.target);
            } else {
                i += 1;
            }
        }
        // Reuse a released image of the right size, else create one (double buffering in practice).
        let mut idx = pool.slots.iter().position(|s| fits(s) && gpu.is_free(&s.target));
        if idx.is_none() && n_fit >= 2 {
            // All busy: wait for the oldest one (lowest id) before growing.
            let oldest = (0..pool.slots.len()).filter(|&i| fits(&pool.slots[i])).min_by_key(|&i| pool.slots[i].id);
            let i = oldest.unwrap();
            // At the limit the oldest image is drawn into anyway, as before the limit existed: a
            // compositor that never reports releases (implicit sync in a nested Hyprland) must not
            // stop the surface for good. Below it, a new image is cheaper than tearing.
            // wl_shm: releases come as Wayland events, which can't arrive while we block here.
            let wait = if gpu.path.present == Present::Shm || !block { Duration::ZERO } else { Duration::from_millis(100) };
            if gpu.try_wait_free(&pool.slots[i].target, wait)? || n_fit >= max {
                idx = Some(i);
            } else if !block && (w as u64 * h as u64) > SMALL_PX {
                let since = *pool.busy_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() < BUSY_GROW {
                    return Err(RenderError::Busy);
                }
            }
        }
        pool.busy_since = None;
        let (idx, new) = match idx {
            Some(i) => (i, None),
            None => {
                let (target, buf) = gpu.create_target(w, h).map_err(RenderError::Failed)?;
                let new = NewImage { w, h, buf };
                self.next_id += 1;
                pool.slots.push(Slot { id: self.next_id, target });
                (pool.slots.len() - 1, Some(new))
            }
        };

        // On an error from draw_into nothing was submitted. A new image was never handed out:
        // drop it (the caller wouldn't know its buffer on the next frame).
        let (acquire, release) = match self.draw_into(&mut pool.slots[idx], w, h) {
            Ok(points) => points,
            Err(e) => {
                if new.is_some() {
                    let s = pool.slots.swap_remove(idx);
                    self.gpu.destroy_target(s.target);
                }
                return Err(e);
            }
        };
        // wl_shm: the pixels must be in the shared file before the commit.
        if let Err(e) = self.gpu.finish_shm(&pool.slots[idx].target, acquire, Duration::from_secs(2)) {
            // Submitted but not drawn: the device is lost (finish_shm waited for the GPU to go
            // idle). Nothing runs on it any more, so the image can go; a reused one is marked
            // free again, since no wl_buffer was committed that the compositor could release.
            if new.is_some() {
                let s = pool.slots.swap_remove(idx);
                self.gpu.destroy_target(s.target);
            } else {
                self.gpu.host_release(&pool.slots[idx].target);
            }
            return Err(e.into());
        }
        Ok(Frame { id: pool.slots[idx].id, new, acquire, release })
    }

    /// Fills the instance buffer of the free image `slot` and submits its frame.
    fn draw_into(&self, slot: &mut Slot, w: u32, h: u32) -> Result<(u64, u64), RenderError> {
        let gpu = &self.gpu;
        let insts = &self.c.insts;
        let n = insts.len();
        if n > 0 {
            let need = n * std::mem::size_of::<Inst>();
            if slot.target.insts.as_ref().is_none_or(|b| b.size < need) {
                if let Some(old) = slot.target.insts.take() {
                    gpu.destroy_buf(old); // the image is free: no frame uses it
                }
                let size = need.next_power_of_two().max(4096);
                slot.target.insts = Some(gpu.create_buf(size).map_err(RenderError::Failed)?);
            }
            gpu.write_buf(slot.target.insts.as_ref().unwrap(), 0, insts);
        }
        let segs = self.segments();
        let push = Push {
            size: [w as f32, h as f32],
            insts: slot.target.insts.as_ref().map_or(0, |b| b.addr),
            glyphs: self.glyph_buf.as_ref().map_or(0, |b| b.addr),
            atlas: self.atlas_buf.as_ref().map_or(0, |b| b.addr),
        };
        let points = gpu.render(&mut slot.target, [0.0; 4], |_, cmd| {
            if n > 0 {
                gpu.draw(cmd, w, h, &push, &segs);
            }
        })?;
        Ok(points)
    }

    /// Renders the canvas content offscreen and returns it as premultiplied RGBA8
    /// (`w`×`h` physical pixels). Blocks; for snapshots and tests, not for the frame path.
    pub fn snapshot(&mut self, w: u32, h: u32) -> Result<Vec<u8>, String> {
        self.flush_uploads();
        Self::upload(&self.gpu, &mut self.glyph_buf, &mut self.glyphs_uploaded, &self.c.vector.data);
        Self::upload(&self.gpu, &mut self.atlas_buf, &mut self.atlas_uploaded, &self.c.atlas.data);
        let n = self.c.insts.len();
        let insts = (n > 0)
            .then(|| {
                let b = self.gpu.create_buf((n * std::mem::size_of::<Inst>()).max(4096))?;
                self.gpu.write_buf(&b, 0, &self.c.insts);
                Ok::<_, String>(b)
            })
            .transpose()?;
        let segs = self.segments();
        let push = Push {
            size: [w as f32, h as f32],
            insts: insts.as_ref().map_or(0, |b| b.addr),
            glyphs: self.glyph_buf.as_ref().map_or(0, |b| b.addr),
            atlas: self.atlas_buf.as_ref().map_or(0, |b| b.addr),
        };
        let gpu = &self.gpu;
        let mut px = gpu.snapshot(w, h, |cmd| {
            if n > 0 {
                gpu.draw(cmd, w, h, &push, &segs);
            }
        })?;
        if let Some(b) = insts {
            gpu.destroy_buf(b);
        }
        for p in px.as_chunks_mut::<4>().0 {
            p.swap(0, 2); // BGRA → RGBA
        }
        Ok(px)
    }

    /// Implicit-sync fallback (compositor without drm-syncobj): waits until frame `id` of
    /// `pool` is drawn up to `acquire`.
    pub fn wait_drawn(&self, pool: &ImagePool, id: u64, acquire: u64, timeout: Duration) -> bool {
        pool.slots.iter().find(|s| s.id == id).is_none_or(|s| self.gpu.wait_point(&s.target, acquire, timeout))
    }

    /// Implicit-sync fallback and wl_shm: the compositor released image `id` (wl_buffer.release).
    pub fn buffer_released(&self, pool: &ImagePool, id: u64) {
        if let Some(s) = pool.slots.iter().find(|s| s.id == id) {
            self.gpu.host_release(&s.target);
        }
    }

    /// Frees the images of `pool` nobody uses, down to one: a surface that stands still shows one image, the spare
    /// one of the last change only takes memory (the next frame makes it again). Ids as with [`Renderer::release`].
    pub fn trim(&mut self, pool: &mut ImagePool) {
        let mut i = 0;
        while i < pool.slots.len() && pool.slots.len() > 1 {
            if self.gpu.is_free(&pool.slots[i].target) {
                let s = pool.slots.swap_remove(i);
                pool.freed.push(s.id);
                self.gpu.destroy_target(s.target);
            } else {
                i += 1;
            }
        }
    }

    /// Frees all images of `pool`: its surface goes. Waits only until our own drawing into them is done: the
    /// compositor holds the memory of a shown one itself, and lets go of it when it hears that the surface is gone,
    /// which is after this. Their ids appear in [`ImagePool::take_freed`].
    pub fn release(&mut self, pool: &mut ImagePool) {
        for s in &pool.slots {
            self.gpu.wait_own(&s.target, Duration::from_millis(100));
        }
        for s in pool.slots.drain(..) {
            pool.freed.push(s.id);
            self.gpu.destroy_target(s.target);
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.gpu.wait_idle();
        if let Some(b) = self.glyph_buf.take() {
            self.gpu.destroy_buf(b);
        }
        if let Some(b) = self.atlas_buf.take() {
            self.gpu.destroy_buf(b);
        }
        for (_, g, _) in self.graves.drain(..) {
            self.gpu.bury(g);
        }
        for t in self.texs.iter_mut().filter_map(Option::take) {
            self.gpu.bury(Grave::Tex(t));
        }
    }
}

/// Collects one frame: logical coordinates in, physical pixels out.
/// A canvas's content up to a mark, kept to be drawn again with something new on top
/// ([`Renderer::canvas_from`]): for small animations on a large, otherwise unchanged surface.
#[derive(Clone)]
pub struct Kept {
    insts: Vec<Inst>,
    clips: Vec<(u32, Option<[i32; 4]>)>,
    /// Images drawn, with the texture slot the instances point at.
    images: Vec<(ImageKey, u32)>,
    scale: f32,
}

pub struct Canvas<'a> {
    c: &'a mut Content,
    s: f32,
    alpha: f32,
    dx: f32,
    dy: f32,
}

impl Canvas<'_> {
    /// Square corners from here on, or round ones as asked for; gives what was before. For what must look the same in
    /// every theme (see [`Renderer::set_square`]).
    pub fn square(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.c.square, on)
    }

    pub fn scale(&self) -> f32 {
        self.s
    }

    /// Draws what follows only inside the box (logical), until `unclip` (no nesting).
    pub fn clip(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let s = self.s;
        let (x0, y0) = (((x + self.dx) * s).floor() as i32, ((y + self.dy) * s).floor() as i32);
        let (x1, y1) = (((x + w + self.dx) * s).ceil() as i32, ((y + h + self.dy) * s).ceil() as i32);
        self.c.clips.push((self.c.insts.len() as u32, Some([x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)])));
    }

    pub fn unclip(&mut self) {
        self.c.clips.push((self.c.insts.len() as u32, None));
    }

    /// Global opacity multiplier for everything drawn afterwards.
    pub fn set_alpha(&mut self, a: f32) {
        self.alpha = a;
    }

    /// The current opacity multiplier.
    pub fn alpha(&self) -> f32 {
        self.alpha
    }

    /// Position in the draw order, for [`Canvas::under`].
    pub fn mark(&self) -> usize {
        self.c.insts.len()
    }

    /// Keeps what was drawn from `from` to the end, without clips, to be put on top of another
    /// frame again ([`Canvas::append`]; check it with [`Renderer::canvas_from`]).
    pub fn keep_tail(&self, from: usize) -> Kept {
        let insts = self.c.insts[from.min(self.c.insts.len())..].to_vec();
        Kept { images: self.images_of(&insts), insts, clips: Vec::new(), scale: self.s }
    }

    /// Draws a kept tail ([`Canvas::keep_tail`]) again.
    pub fn append(&mut self, k: &Kept) {
        self.c.insts.extend_from_slice(&k.insts);
    }

    fn images_of(&self, insts: &[Inst]) -> Vec<(ImageKey, u32)> {
        let mut slots: Vec<u32> = insts.iter().filter(|i| i.a[0] == 3.0).map(|i| i.a[2] as u32).collect();
        slots.sort_unstable();
        slots.dedup();
        self.c.images.iter().filter(|(_, e)| slots.binary_search(&e.slot).is_ok()).map(|(k, e)| (*k, e.slot)).collect()
    }

    /// Keeps what was drawn before `mark` (see [`Kept`]). Clip changes after the mark are left
    /// out: call [`Canvas::unclip`] before taking the mark so additions draw unclipped.
    pub fn keep(&self, mark: usize) -> Kept {
        let insts = self.c.insts[..mark.min(self.c.insts.len())].to_vec();
        let clips = self.c.clips.iter().filter(|(at, _)| *at as usize <= mark).copied().collect();
        Kept { images: self.images_of(&insts), insts, clips, scale: self.s }
    }

    /// Throws away everything drawn since `mark` (content that turned out not to fit).
    pub fn discard(&mut self, mark: usize) {
        self.c.insts.truncate(mark);
        // Clip changes after the mark go with the instances (the last one still counts for what follows).
        let m = mark as u32;
        if let Some(k) = self.c.clips.iter().position(|(at, _)| *at > m) {
            let last = self.c.clips.last().map(|c| c.1);
            self.c.clips.truncate(k);
            if let Some(state) = last {
                self.c.clips.push((m, state));
            }
        }
    }

    /// Draws with `f` beneath everything drawn since `mark` (backgrounds whose size is known
    /// only after the content was laid out).
    pub fn under(&mut self, mark: usize, f: impl FnOnce(&mut Self)) {
        let before = self.c.insts.len();
        let clips_before = self.c.clips.len();
        f(self);
        let added = self.c.insts.len() - before;
        if mark < before {
            self.c.insts[mark..].rotate_right(added);
            shift_clips(&mut self.c.clips, clips_before, mark as u32, before as u32, added as u32);
        }
    }

    /// Logical offset added to everything drawn afterwards (enter/leave slides).
    pub fn set_offset(&mut self, dx: f32, dy: f32) {
        (self.dx, self.dy) = (dx, dy);
    }

    fn color(&self, c: Rgba) -> [f32; 4] {
        let a = c.3 as f32 / 255.0 * self.alpha;
        [c.0 as f32 / 255.0 * a, c.1 as f32 / 255.0 * a, c.2 as f32 / 255.0 * a, a]
    }

    #[allow(clippy::too_many_arguments)]
    fn shape(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, blur: f32, c: Rgba) {
        if w <= 0.0 || h <= 0.0 || c.3 == 0 {
            return;
        }
        let s = self.s;
        // Soft ones (shadows, glows) keep their shape.
        let r = if self.c.square && blur == 0.0 { 0.0 } else { r };
        let b = [(x + self.dx) * s, (y + self.dy) * s, w * s, h * s];
        let g = blur * s;
        let rect = [b[0] - g, b[1] - g, b[2] + 2.0 * g, b[3] + 2.0 * g];
        let color = self.color(c);
        self.c.insts.push(Inst { rect, color, a: [0.0, r * s, bw * s, g], b });
    }

    /// Physical pixel size an image of logical size `w`×`h` is drawn at.
    pub fn image_px(&self, w: f32, h: f32) -> (u32, u32) {
        (((w * self.s).round() as u32).max(1), ((h * self.s).round() as u32).max(1))
    }

    /// Draws image `key` into the box (placed on whole physical pixels), corners rounded by
    /// `r`. Returns false (and notes it as missing) when the image isn't there yet.
    pub fn image(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, key: u64) -> bool {
        self.image_fx(x, y, w, h, r, key, 0.0)
    }

    /// As [`Canvas::image`] with a worn-tape look of strength `vhs` (0: none; colour channels
    /// drift apart, scanlines, one torn line whose place follows the value).
    #[allow(clippy::too_many_arguments)]
    pub fn image_fx(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, key: u64, vhs: f32) -> bool {
        let (pw, ph) = self.image_px(w, h);
        let k = (key, pw, ph);
        let now = self.c.canvases;
        let Some(e) = self.c.images.get_mut(&k) else {
            if !self.c.missing.contains(&k) {
                self.c.missing.push(k);
            }
            return false;
        };
        e.used = now;
        let s = self.s;
        let r = if self.c.square { 0.0 } else { r };
        let b = [((x + self.dx) * s).round(), ((y + self.dy) * s).round(), pw as f32, ph as f32];
        let a = self.alpha;
        self.c.insts.push(Inst { rect: b, color: [a, a, a, a], a: [3.0, r * s, e.slot as f32, vhs.max(0.0)], b });
        true
    }

    /// Procedural background over the box: gradient `top` → `bottom` (opaque), a soft `glow`
    /// above the centre (its alpha is the strength), cloudy variation and grain.
    #[allow(clippy::too_many_arguments)]
    pub fn backdrop(&mut self, x: f32, y: f32, w: f32, h: f32, top: Rgba, bottom: Rgba, glow: Rgba) {
        let s = self.s;
        let b = [(x + self.dx) * s, (y + self.dy) * s, w * s, h * s];
        let g = self.color(glow);
        self.c.insts.push(Inst { rect: b, color: self.color(top), a: [4.0, g[0], g[1], g[2]], b: self.color(bottom) });
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba) {
        self.shape(x, y, w, h, 0.0, 0.0, 0.0, c);
    }

    /// The music visualizer's outrun scene over the rounded box: dusk sky, a striped sun at
    /// `sun` (x, y, radius), a neon grid floor below `horizon` running toward the viewer
    /// (`phase` 0..1 per grid line), glowing horizon. `kick` and `level` (0..1) make it pulse.
    #[allow(clippy::too_many_arguments)]
    pub fn outrun(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, accent: Rgba, phase: f32, kick: f32, level: f32, sun: (f32, f32, f32), horizon: f32) {
        let s = self.s;
        let (dx, dy) = (self.dx, self.dy);
        let rect = [(x + dx) * s, (y + dy) * s, w * s, h * s];
        let color = [accent.0 as f32 / 255.0, accent.1 as f32 / 255.0, accent.2 as f32 / 255.0, r * s];
        let b = [(sun.0 + dx) * s, (sun.1 + dy) * s, sun.2 * s, (horizon + dy) * s];
        self.c.insts.push(Inst { rect, color, a: [8.0, phase, kick, level], b });
    }

    /// Space behind the islands over the box (opaque, B-131): stars in three depths and a nebula
    /// in the hues `a` and `b` (`nebula` 0..1 its strength). `cam` is the sky point at the box's
    /// centre (logical px), `zoom` the camera's scale: nearer stars move and zoom more.
    #[allow(clippy::too_many_arguments)]
    pub fn space(&mut self, x: f32, y: f32, w: f32, h: f32, cam: (f32, f32), zoom: f32, a: Rgba, b: Rgba, nebula: f32) {
        let s = self.s;
        let rect = [(x + self.dx) * s, (y + self.dy) * s, w * s, h * s];
        let c = |c: Rgba| [c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0];
        let (ca, cb) = (c(a), c(b));
        // Far from the origin f32 loses the stars' sub-pixel places: wrap the camera.
        let wrap = |v: f32| v.rem_euclid(262_144.0);
        // b.w carries the canvas alpha (thousandths, integer part) and the nebula (fraction).
        let al = (self.alpha.clamp(0.0, 1.0) * 1000.0).round();
        self.c.insts.push(Inst {
            rect,
            color: [ca[0], ca[1], ca[2], s],
            a: [9.0, wrap(cam.0), wrap(cam.1), zoom],
            b: [cb[0], cb[1], cb[2], al + nebula.clamp(0.0, 0.999)],
        });
    }

    /// One island's nebula over the box (B-131): fades out towards the box's edge and adds onto
    /// what lies below. `cam` is the sky point at the box's centre (logical px).
    #[allow(clippy::too_many_arguments)]
    pub fn nebula(&mut self, x: f32, y: f32, w: f32, h: f32, cam: (f32, f32), zoom: f32, a: Rgba, b: Rgba, strength: f32) {
        let s = self.s;
        let rect = [(x + self.dx) * s, (y + self.dy) * s, w * s, h * s];
        let c = |c: Rgba| [c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0];
        let (ca, cb) = (c(a), c(b));
        let wrap = |v: f32| v.rem_euclid(262_144.0);
        let al = (self.alpha.clamp(0.0, 1.0) * 1000.0).round();
        self.c.insts.push(Inst {
            rect,
            color: [ca[0], ca[1], ca[2], s],
            a: [10.0, wrap(cam.0), wrap(cam.1), zoom],
            b: [cb[0], cb[1], cb[2], al + strength.clamp(0.0, 0.999)],
        });
    }

    /// A misty glow around the box (an agent's window): `reach` logical px wide, fading out and
    /// fraying into noise towards its edge; `seed` picks the noise (stable per window).
    #[allow(clippy::too_many_arguments)]
    pub fn glow(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, reach: f32, seed: f32, c: Rgba) {
        if w <= 0.0 || h <= 0.0 || c.3 == 0 || reach <= 0.0 {
            return;
        }
        let s = self.s;
        let b = [(x + self.dx) * s, (y + self.dy) * s, w * s, h * s];
        let g = reach * s;
        let rect = [b[0] - g, b[1] - g, b[2] + 2.0 * g, b[3] + 2.0 * g];
        let color = self.color(c);
        self.c.insts.push(Inst { rect, color, a: [11.0, r * s, g, seed.rem_euclid(97.0)], b });
    }

    /// Line from (x0, y0) to (x1, y1) of width `w` with round caps.
    #[allow(clippy::too_many_arguments)]
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, c: Rgba) {
        if w <= 0.0 || c.3 == 0 {
            return;
        }
        let s = self.s;
        let (ax, ay, bx, by) = ((x0 + self.dx) * s, (y0 + self.dy) * s, (x1 + self.dx) * s, (y1 + self.dy) * s);
        let hw = w * s / 2.0;
        let m = hw + 1.0;
        let rect = [ax.min(bx) - m, ay.min(by) - m, (ax - bx).abs() + 2.0 * m, (ay - by).abs() + 2.0 * m];
        let color = self.color(c);
        self.c.insts.push(Inst { rect, color, a: [5.0, hw, 0.0, 0.0], b: [ax, ay, bx, by] });
    }

    /// Ring segment (gauge arc) around (cx, cy) of radius `r` and width `w`, with butt ends, from
    /// angle `a0` to `a1` (radians, counter-clockwise from the +x axis, y pointing up as on paper;
    /// `a1 - a0` at most pi). A gauge's upper half: `a0 = pi * (1 - fraction)`, `a1 = pi`.
    #[allow(clippy::too_many_arguments)]
    pub fn arc(&mut self, cx: f32, cy: f32, r: f32, w: f32, a0: f32, a1: f32, c: Rgba) {
        if w <= 0.0 || r <= 0.0 || c.3 == 0 || a1 <= a0 {
            return;
        }
        let s = self.s;
        let (px, py) = ((cx + self.dx) * s, (cy + self.dy) * s);
        let (pr, hw) = (r * s, w * s / 2.0);
        let m = pr + hw + 1.0;
        let color = self.color(c);
        self.c.insts.push(Inst { rect: [px - m, py - m, 2.0 * m, 2.0 * m], color, a: [7.0, a0, a1, 0.0], b: [px, py, pr, hw] });
    }

    /// Filled triangle.
    pub fn triangle(&mut self, p: [(f32, f32); 3], c: Rgba) {
        if c.3 == 0 {
            return;
        }
        let s = self.s;
        let q = p.map(|(x, y)| ((x + self.dx) * s, (y + self.dy) * s));
        let x0 = q.iter().map(|p| p.0).fold(f32::MAX, f32::min) - 1.0;
        let y0 = q.iter().map(|p| p.1).fold(f32::MAX, f32::min) - 1.0;
        let x1 = q.iter().map(|p| p.0).fold(f32::MIN, f32::max) + 1.0;
        let y1 = q.iter().map(|p| p.1).fold(f32::MIN, f32::max) + 1.0;
        let color = self.color(c);
        self.c.insts.push(Inst {
            rect: [x0, y0, x1 - x0, y1 - y0],
            color,
            a: [6.0, q[2].0, q[2].1, 0.0],
            b: [q[0].0, q[0].1, q[1].0, q[1].1],
        });
    }

    /// Draws image `key`, held at `px` physical pixels, scaled into any box (the GPU filters):
    /// for motion (zooming window pictures). Notes it as missing at `px` when it isn't there.
    #[allow(clippy::too_many_arguments)]
    pub fn image_scaled(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, key: u64, px: (u32, u32)) -> bool {
        let k = (key, px.0, px.1);
        let now = self.c.canvases;
        let Some(e) = self.c.images.get_mut(&k) else {
            if !self.c.missing.contains(&k) {
                self.c.missing.push(k);
            }
            return false;
        };
        e.used = now;
        let s = self.s;
        let b = [(x + self.dx) * s, (y + self.dy) * s, w * s, h * s];
        let a = self.alpha;
        self.c.insts.push(Inst { rect: b, color: [a, a, a, a], a: [3.0, r * s, e.slot as f32, 0.0], b });
        true
    }

    pub fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        self.shape(x, y, w, h, r, 0.0, 0.0, c);
    }

    /// Outline of width `bw` inside the rounded rect.
    #[allow(clippy::too_many_arguments)]
    pub fn border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba) {
        self.shape(x, y, w, h, r, bw, 0.0, c);
    }

    /// Soft shadow of a rounded rect; the edge fades over `blur` on both sides.
    #[allow(clippy::too_many_arguments)]
    pub fn shadow(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, blur: f32, c: Rgba) {
        self.shape(x, y, w, h, r, 0.0, blur.max(0.01), c);
    }

    fn layout(&mut self, text: &str, f: Font, wrap: Option<f32>, line_h: f32) -> Buffer {
        let s = self.s;
        let fonts = &mut self.c.fonts;
        let mut buf = Buffer::new(fonts, Metrics::new(f.size * theme::font_scale(f.family) * s, f.size * line_h * s));
        buf.set_size(wrap.map(|w| w * s), None);
        let attrs = base_attrs(f);
        if text.bytes().any(|b| b.is_ascii_digit()) {
            let tab = tabular(attrs.clone());
            let runs = digit_runs(text).map(|(s, d)| (s, if d { tab.clone() } else { attrs.clone() }));
            buf.set_rich_text(runs, &attrs, Shaping::Advanced, None);
        } else {
            buf.set_text(text, &attrs, Shaping::Advanced, None);
        }
        buf.shape_until_scroll(fonts, false);
        buf
    }

    /// Logical width of a single line.
    pub fn measure(&mut self, text: &str, f: Font) -> f32 {
        let buf = self.layout(text, f, None, 1.3);
        buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max) / self.s
    }

    /// Single line centred vertically on `cy`; returns the logical width.
    pub fn text(&mut self, x: f32, cy: f32, text: &str, f: Font, c: Rgba) -> f32 {
        self.text_at(x, cy - f.size * 1.3 / 2.0, text, f, c, None, 1.3).0
    }

    /// Text with the top of its first line box at `top`, optionally wrapped at `wrap`.
    /// Returns (width, height) in logical pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn text_at(&mut self, x: f32, top: f32, text: &str, f: Font, c: Rgba, wrap: Option<f32>, line_h: f32) -> (f32, f32) {
        let buf = self.layout(text, f, wrap, line_h);
        let colors = [self.color(c)];
        self.draw_buffer(&buf, x, top, f, &colors)
    }

    /// Styled spans laid out as one paragraph (like [`Canvas::text_at`]). Returns (width,
    /// height, boxes): one logical rect per span piece on a line, tagged with the span index
    /// (for underlines already drawn, and for hit regions such as links).
    #[allow(clippy::too_many_arguments)]
    pub fn rich_at(
        &mut self,
        x: f32,
        top: f32,
        spans: &[(&str, SpanStyle)],
        f: Font,
        wrap: Option<f32>,
        line_h: f32,
    ) -> (f32, f32, Vec<(usize, [f32; 4])>) {
        let s = self.s;
        let mut buf = Buffer::new(&mut self.c.fonts, Metrics::new(f.size * theme::font_scale(f.family) * s, f.size * line_h * s));
        buf.set_size(wrap.map(|w| w * s), None);
        let base = base_attrs(f);
        let attrs = spans.iter().enumerate().flat_map(|(i, (t, st))| {
            let mut a = base.clone().metadata(i);
            if st.bold {
                a = a.weight(Weight(f.weight.max(700)));
            }
            if st.italic {
                a = a.style(Style::Italic);
            }
            digit_runs(t).map(move |(s, d)| (s, if d { tabular(a.clone()) } else { a.clone() }))
        });
        buf.set_rich_text(attrs, &base, Shaping::Advanced, None);
        buf.shape_until_scroll(&mut self.c.fonts, false);
        let colors: Vec<[f32; 4]> = spans.iter().map(|(_, st)| self.color(st.color)).collect();
        let (w, h) = self.draw_buffer(&buf, x, top, f, &colors);
        // Pieces per line and span: underline + boxes.
        let mut boxes = Vec::new();
        for run in buf.layout_runs() {
            let mut cur: Option<(usize, f32, f32)> = None;
            let flush = |cur: Option<(usize, f32, f32)>, boxes: &mut Vec<(usize, [f32; 4])>| {
                if let Some((i, x0, x1)) = cur {
                    boxes.push((i, [x + x0 / s, top + run.line_top / s, (x1 - x0) / s, run.line_height / s]));
                }
            };
            for g in run.glyphs {
                match &mut cur {
                    Some((i, _, x1)) if *i == g.metadata => *x1 = g.x + g.w,
                    _ => {
                        flush(cur.take(), &mut boxes);
                        cur = Some((g.metadata, g.x, g.x + g.w));
                    }
                }
            }
            flush(cur, &mut boxes);
        }
        for (i, r) in &boxes {
            if let Some((_, st)) = spans.get(*i)
                && st.underline
            {
                let base_y = r[1] + (r[3] + f.size) / 2.0 + 1.0;
                let t = (f.size / 14.0).max(1.0 / s);
                self.rect(r[0], base_y.min(r[1] + r[3] - t), r[2], t, st.color);
            }
        }
        (w, h, boxes)
    }

    fn draw_buffer(&mut self, buf: &Buffer, x: f32, top: f32, f: Font, colors: &[[f32; 4]]) -> (f32, f32) {
        let s = self.s;
        let (ox, oy) = (((x + self.dx) * s).round(), ((top + self.dy) * s).round());
        let bitmap = f.size * theme::font_scale(f.family) <= atlas_max_px();
        let Content { fonts, swash, vector, atlas, insts, color_fonts, color_glyphs, next_color, free_slots, uploads, images, canvases, .. } =
            &mut *self.c;
        let (mut wmax, mut hmax) = (0.0f32, 0.0f32);
        for run in buf.layout_runs() {
            wmax = wmax.max(run.line_w);
            hmax = run.line_top + run.line_height;
            for g in run.glyphs {
                let color = colors.get(g.metadata).or(colors.first()).copied().unwrap_or_default();
                let is_color = *color_fonts.entry(g.font_id).or_insert_with(|| {
                    fonts.get_font(g.font_id, g.font_weight).is_some_and(|f| {
                        let f = f.as_swash();
                        [b"CBDT", b"COLR", b"sbix"].iter().any(|t| f.table(swash::tag_from_bytes(t)).is_some())
                    })
                });
                if is_color {
                    // Emoji: the font's colour image as a texture, faded with the text's alpha.
                    let pg = g.physical((ox, oy + run.line_y), 1.0);
                    let known = color_glyphs.get(&pg.cache_key).copied();
                    let cg = match known {
                        Some(Some(cg)) if images.contains_key(&cg.0) => Some(cg),
                        Some(None) => None,
                        _ => {
                            let cg = color_glyph(fonts, swash, pg.cache_key, next_color, free_slots, uploads, images, *canvases);
                            color_glyphs.insert(pg.cache_key, cg);
                            cg
                        }
                    };
                    let Some((key, left, gtop)) = cg else { continue };
                    let Some(e) = images.get_mut(&key) else { continue };
                    e.used = *canvases;
                    let rect = [(pg.x + left) as f32, (pg.y - gtop) as f32, key.1 as f32, key.2 as f32];
                    let a = color[3];
                    insts.push(Inst { rect, color: [a, a, a, a], a: [3.0, 0.0, e.slot as f32, 0.0], b: rect });
                    continue;
                }
                if bitmap {
                    // Same placement as the CPU renderer: subpixel bins in x, whole pixels in y.
                    let pg = g.physical((ox, oy + run.line_y), 1.0);
                    let Some(bm) = atlas.get(fonts, swash, pg.cache_key) else { continue };
                    let rect = [(pg.x + bm.left) as f32, (pg.y - bm.top) as f32, bm.w as f32, bm.h as f32];
                    insts.push(Inst { rect, color, a: [2.0, bm.offset as f32, bm.w as f32, 0.0], b: [0.0; 4] });
                } else {
                    let Some(info) = vector.get(fonts, g.font_id, g.glyph_id, g.font_weight) else { continue };
                    let gx = ox + g.x + g.font_size * g.x_offset;
                    let gy = (oy + run.line_y + g.y - g.font_size * g.y_offset).trunc();
                    let ppe = g.font_size / info.upem;
                    let [x0, y0, x1, y1] = info.bbox;
                    let rect = [gx + x0 * ppe - 1.0, gy - y1 * ppe - 1.0, (x1 - x0) * ppe + 2.0, (y1 - y0) * ppe + 2.0];
                    insts.push(Inst { rect, color, a: [1.0, info.header as f32, ppe, 0.0], b: [gx, gy, 0.0, 0.0] });
                }
            }
        }
        (wmax / s, hmax / s)
    }
}

/// Rasterizes a colour glyph (premultiplied RGBA) and queues it as an image. None: no colour
/// image for the glyph, or no free texture slot.
#[allow(clippy::too_many_arguments)]
fn color_glyph(
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    key: CacheKey,
    next: &mut u64,
    free_slots: &mut Vec<u32>,
    uploads: &mut Vec<(u32, u32, u32, Vec<u8>)>,
    images: &mut HashMap<ImageKey, ImgEntry>,
    now: u64,
) -> Option<(ImageKey, i32, i32)> {
    let img = swash.get_image_uncached(fonts, key)?;
    let (w, h) = (img.placement.width, img.placement.height);
    if img.content != cosmic_text::SwashContent::Color || w == 0 || h == 0 {
        return None;
    }
    let mut px = img.data;
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
    let slot = free_slots.pop()?;
    *next += 1;
    let k = (COLOR_GLYPH_KEYS | *next, w, h);
    uploads.push((slot, w, h, px));
    images.insert(k, ImgEntry { slot, bytes: (w * h * 4) as usize, used: now, pinned: false });
    Some((k, img.placement.left, img.placement.top))
}

/// Image keys of colour glyphs: the two top bits set (callers' keys must not use that range).
pub const COLOR_GLYPH_KEYS: u64 = 0b11 << 62;

type Clips = Vec<(u32, Option<[i32; 4]>)>;

/// Instance ranges with their clip: (first, count, scissor).
/// An opaque box without round corners, border or blur over all of `w`x`h` px.
fn covers(i: &Inst, w: f32, h: f32) -> bool {
    let [x, y, rw, rh] = i.rect;
    let plain = i.a == [0.0; 4] && i.color[3] >= 1.0;
    plain && x <= 0.01 && y <= 0.01 && x + rw >= w - 0.01 && y + rh >= h - 0.01
}

fn segments(clips: &Clips, n: u32) -> Vec<(u32, u32, Option<[i32; 4]>)> {
    let mut out = Vec::new();
    let (mut start, mut clip) = (0u32, None);
    for &(at, c) in clips {
        if at > start {
            out.push((start, at - start, clip));
        }
        start = at.max(start);
        clip = c;
    }
    if n > start {
        out.push((start, n - start, clip));
    }
    out
}

/// `Canvas::under` moved `added` instances (drawn after the `clips_before`-th clip change, at
/// `before`..) to `mark`: clip changes follow their instances.
fn shift_clips(clips: &mut Clips, clips_before: usize, mark: u32, before: u32, added: u32) {
    for (k, (at, _)) in clips.iter_mut().enumerate() {
        if k >= clips_before {
            *at = *at - before + mark;
        } else if *at > mark || (*at == mark && added > 0) {
            *at += added;
        }
    }
    let mut moved: Vec<_> = clips.drain(clips_before..).collect();
    if !moved.is_empty() {
        // After the inserted run, the clip that was in force at `mark` again.
        let at_mark = clips.iter().rev().find(|(at, _)| *at <= mark).and_then(|c| c.1);
        moved.push((mark + added, at_mark));
    }
    let pos = clips.iter().position(|(at, _)| *at > mark).unwrap_or(clips.len());
    clips.splice(pos..pos, moved);
}

#[cfg(test)]
mod clip_tests {
    use super::*;

    #[test]
    fn under_keeps_clips_on_their_instances() {
        // 10 instances: 0..4 free, 4..7 clipped to R, 7..10 free; then 3 inserted under all at 0.
        let r = Some([1, 2, 3, 4]);
        let mut clips: Clips = vec![(4, r), (7, None)];
        shift_clips(&mut clips, 2, 0, 10, 3);
        let segs = segments(&clips, 13);
        assert_eq!(segs, vec![(0, 7, None), (7, 3, r), (10, 3, None)]);
    }

    #[test]
    fn clips_inside_under_move_with_it() {
        // 5 instances, then 2 drawn inside `under` clipped to R, inserted at 1.
        let r = Some([0, 0, 9, 9]);
        let mut clips: Clips = vec![(5, r)];
        shift_clips(&mut clips, 0, 1, 5, 2);
        let segs = segments(&clips, 7);
        assert_eq!(segs, vec![(0, 1, None), (1, 2, r), (3, 4, None)]);
    }
}

#[cfg(test)]
mod tnum_tests {
    use super::*;

    fn width(fonts: &mut FontSystem, text: &str, attrs: &Attrs) -> f32 {
        let mut buf = Buffer::new(fonts, Metrics::new(20.0, 26.0));
        buf.set_text(text, attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(fonts, false);
        buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
    }

    #[test]
    fn only_a_plain_opaque_box_over_everything_covers() {
        let full = Inst { rect: [0.0, 0.0, 100.0, 50.0], color: [0.0, 0.0, 0.0, 1.0], a: [0.0; 4], b: [0.0; 4] };
        assert!(covers(&full, 100.0, 50.0));
        assert!(!covers(&full, 101.0, 50.0), "a strip stays free");
        assert!(!covers(&Inst { color: [0.0, 0.0, 0.0, 0.9], ..full }, 100.0, 50.0), "Glass");
        assert!(!covers(&Inst { a: [0.0, 8.0, 0.0, 0.0], ..full }, 100.0, 50.0), "round corners");
        assert!(!covers(&Inst { a: [3.0, 0.0, 0.0, 0.0], ..full }, 100.0, 50.0), "a picture");
    }

    #[test]
    fn digit_runs_cover_the_text() {
        let runs = |s| digit_runs(s).collect::<Vec<_>>();
        assert_eq!(runs("USB-C 45 %"), [("USB-C ", false), ("45", true), (" %", false)]);
        assert_eq!(runs("16:48"), [("16", true), (":", false), ("48", true)]);
        assert_eq!(runs("ü2"), [("ü", false), ("2", true)]);
        assert!(runs("").is_empty());
    }

    #[test]
    fn digits_are_tabular() {
        let mut fonts = FontSystem::new();
        let f = Font { family: "Adwaita Sans", size: 20.0, weight: 400 };
        let plain = Attrs::new().family(Family::Name(f.family));
        if (width(&mut fonts, "1111", &plain) - width(&mut fonts, "4444", &plain)).abs() < 0.5 {
            return; // font missing or already tabular
        }
        let a = tabular(base_attrs(f));
        assert!((width(&mut fonts, "1111", &a) - width(&mut fonts, "4444", &a)).abs() < 0.5);
    }
}
