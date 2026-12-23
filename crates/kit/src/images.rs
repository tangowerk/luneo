//! Images for luneo's surfaces: freedesktop icon theme lookup, PNG/JPEG/SVG files and raw
//! notification pixels. Painting names an image by a key ([`Images::icon`], [`Images::file`],
//! [`Images::raw`]); the renderer reports keys it lacks at a pixel size, a worker thread decodes
//! and rasterises them at exactly that size (premultiplied RGBA), and the loop uploads them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::SystemTime;

use luneo_render::ImageKey;
use resvg::tiny_skia::{FilterQuality, IntSize, Pixmap, PixmapPaint, Transform};

/// Largest image file read (notification images come from any app).
pub const MAX_FILE: u64 = 32 << 20;
/// Largest source side in pixels.
pub const MAX_SIDE: u32 = 8192;
/// Raw sources are kept at most this large (longest side) after arrival.
const RAW_KEEP: u32 = 1024;
/// GPU budget for images; least recently drawn ones go first.
pub const BUDGET: usize = 16 << 20;

/// Decoded pixels: premultiplied RGBA, `w`×`h`.
pub struct Raw {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl std::fmt::Debug for Raw {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Raw({}x{})", self.w, self.h)
    }
}

#[derive(Clone)]
pub enum Src {
    /// Icon theme name (or a path, when it contains a '/').
    Icon(String),
    File(PathBuf),
    Raw(Arc<Raw>),
}

/// How a source fills the requested box.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Fit {
    /// Whole image, centred, transparent margins.
    Contain,
    /// Fills the box, centre cropped.
    Cover,
    /// An app tile of the frame (B-199 Q22b): the icon reduced to a one-colour glyph in its
    /// accent colour, on a dark tile of that colour (square; the painter rounds the corners).
    Glyph,
}

struct Job {
    key: ImageKey,
    src: Src,
    fit: Fit,
    theme: String,
    /// Colour symbolic icons are drawn in.
    symbolic: &'static str,
}

pub struct Done {
    pub key: ImageKey,
    pub px: Option<Vec<u8>>,
}

/// Registry of image sources plus the loading state (lives in `App`).
#[derive(Default)]
pub struct Images {
    reg: RefCell<HashMap<u64, (Src, Fit)>>,
    next_raw: u64,
    pending: HashSet<ImageKey>,
    failed: HashSet<ImageKey>,
    worker: Option<mpsc::Sender<Job>>,
    /// Icon theme override from the config (empty: system setting).
    pub theme_override: String,
    /// Colour of symbolic icons: light grey on dark themes, dark grey on light ones (B-022).
    pub symbolic: &'static str,
    theme: Option<String>,
    dconf: Option<SystemTime>,
}

/// Raw (notification) image keys: top bit set, below the renderer's colour glyph keys.
pub fn is_raw(k: u64) -> bool {
    k >> 62 == 0b10
}

fn hash_key(tag: &str, s: &str, fit: Fit) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (tag, s, fit).hash(&mut h);
    h.finish() & !(1 << 63) // the top bit marks raw images
}

impl Images {
    /// Key of a themed icon (name, absolute path or file:// URI), fitted whole.
    pub fn icon(&self, name: &str) -> u64 {
        let src = match name.strip_prefix("file://") {
            Some(p) => Src::File(PathBuf::from(p)),
            None if name.starts_with('/') => Src::File(PathBuf::from(name)),
            None => Src::Icon(name.to_string()),
        };
        let k = hash_key("icon", name, Fit::Contain);
        self.reg.borrow_mut().entry(k).or_insert((src, Fit::Contain));
        k
    }

    /// Key of an app's frame tile (B-199): its themed icon (name or path) as a one-colour glyph.
    pub fn glyph(&self, name: &str) -> u64 {
        let src = match name.strip_prefix("file://") {
            Some(p) => Src::File(PathBuf::from(p)),
            None if name.starts_with('/') => Src::File(PathBuf::from(name)),
            None => Src::Icon(name.to_string()),
        };
        let k = hash_key("icon", name, Fit::Glyph);
        self.reg.borrow_mut().entry(k).or_insert((src, Fit::Glyph));
        k
    }

    /// Key of an image file, filling its box.
    pub fn file(&self, path: &Path) -> u64 {
        let k = hash_key("file", &path.to_string_lossy(), Fit::Cover);
        self.reg.borrow_mut().entry(k).or_insert((Src::File(path.to_path_buf()), Fit::Cover));
        k
    }

    /// Key of an image file with an explicit fit.
    pub fn file_fit(&self, path: &Path, fit: Fit) -> u64 {
        let k = hash_key("file", &path.to_string_lossy(), fit);
        self.reg.borrow_mut().entry(k).or_insert((Src::File(path.to_path_buf()), fit));
        k
    }

    /// Key of raw pixels (one per call), filling its box.
    pub fn raw(&mut self, raw: Raw) -> u64 {
        self.next_raw += 1;
        let k = (1 << 63) | self.next_raw;
        self.reg.borrow_mut().insert(k, (Src::Raw(Arc::new(raw)), Fit::Cover));
        k
    }

    /// Key of raw pixels as an app tile of the frame.
    pub fn raw_glyph(&mut self, raw: Raw) -> u64 {
        let k = self.raw(raw);
        if let Some(e) = self.reg.borrow_mut().get_mut(&k) {
            e.1 = Fit::Glyph;
        }
        k
    }

    /// Drops raw images whose key `keep` rejects (their notifications are gone).
    pub fn retain_raw(&mut self, keep: impl Fn(u64) -> bool) {
        self.reg.borrow_mut().retain(|k, _| !is_raw(*k) || keep(*k));
        self.failed.retain(|k| !is_raw(k.0) || keep(k.0));
    }

    /// The icon theme in effect (config override, else the GTK setting, else hicolor).
    /// Re-read when the dconf database changed. Returns true when it changed.
    pub fn refresh_theme(&mut self) -> bool {
        let want = if !self.theme_override.is_empty() {
            self.theme_override.clone()
        } else {
            let db = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/dconf/user"));
            let m = db.and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
            if self.theme.is_some() && m == self.dconf {
                return false;
            }
            self.dconf = m;
            system_theme()
        };
        if self.theme.as_deref() == Some(want.as_str()) {
            return false;
        }
        let changed = self.theme.is_some();
        self.theme = Some(want);
        changed
    }

    /// Forgets icon images after a theme change (they're reloaded on the next draw); returns
    /// nothing to drop from the renderer itself, the caller does that.
    pub fn theme_changed(&mut self) {
        self.failed.clear();
        self.pending.clear();
    }

    /// Whether `key` is a themed icon (for dropping after a theme change).
    pub fn is_icon(&self, key: u64) -> bool {
        matches!(self.reg.borrow().get(&key), Some((Src::Icon(_), _)))
    }

    /// Queues the renderer's missing images; returns whether a worker must be started.
    pub fn request(&mut self, missing: Vec<ImageKey>) -> bool {
        let mut need_start = false;
        for k in missing {
            if self.pending.contains(&k) || self.failed.contains(&k) {
                continue;
            }
            let Some((src, fit)) = self.reg.borrow().get(&k.0).cloned() else { continue };
            if self.theme.is_none() {
                self.refresh_theme();
            }
            let job = Job { key: k, src, fit, theme: self.theme.clone().unwrap_or_else(|| "hicolor".into()), symbolic: if self.symbolic.is_empty() { SYMBOLIC_LIGHT } else { self.symbolic } };
            match &self.worker {
                Some(tx) if tx.send(job).is_ok() => {
                    self.pending.insert(k);
                }
                _ => need_start = true,
            }
        }
        need_start
    }

    /// Starts the worker; results arrive on `events`.
    pub fn start(&mut self, events: calloop::channel::Sender<Done>) -> Result<(), String> {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("luneo-images".into())
            .spawn(move || run(rx, events))
            .map_err(|e| e.to_string())?;
        self.worker = Some(tx);
        Ok(())
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub fn theme(&self) -> Option<&str> {
        self.theme.as_deref()
    }

    pub fn is_failed(&self, key: ImageKey) -> bool {
        self.failed.contains(&key)
    }

    pub fn failed_count(&self) -> usize {
        self.failed.len()
    }

    /// A result came in; returns the pixels to upload.
    pub fn done(&mut self, d: Done) -> Option<Vec<u8>> {
        self.pending.remove(&d.key);
        if d.px.is_none() {
            self.failed.insert(d.key);
        }
        d.px
    }
}

/// The GTK icon theme: gsettings, else settings.ini, else hicolor.
fn system_theme() -> String {
    let out = luneo_proto::spawn::command("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .stderr(std::process::Stdio::null())
        .output();
    if let Ok(o) = out {
        let s = String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_string();
        if o.status.success() && !s.is_empty() {
            return s;
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    for f in [".config/gtk-4.0/settings.ini", ".config/gtk-3.0/settings.ini"] {
        if let Ok(t) = std::fs::read_to_string(home.join(f))
            && let Some(v) = t.lines().find_map(|l| l.trim().strip_prefix("gtk-icon-theme-name").map(|r| r.trim_start_matches([' ', '=']).trim().to_string()))
            && !v.is_empty()
        {
            return v;
        }
    }
    "hicolor".into()
}

// ---------------------------------------------------------------------------------------------
// Worker

fn run(rx: mpsc::Receiver<Job>, events: calloop::channel::Sender<Done>) {
    let mut themes = Themes::default();
    let mut next = rx.recv().ok();
    while let Some(job) = next {
        let (w, h) = (job.key.1, job.key.2);
        let px = load(&mut themes, &job, w, h).map_err(|e| if !e.is_empty() { eprintln!("image: {e}") }).ok();
        if events.send(Done { key: job.key, px }).is_err() {
            return;
        }
        next = match rx.try_recv() {
            Ok(j) => Some(j),
            Err(mpsc::TryRecvError::Disconnected) => None,
            Err(mpsc::TryRecvError::Empty) => {
                // Decoding (a wallpaper, or a thumbnail of a large file) leaves tens of MB free
                // in this thread's arena; give them back once the queue is drained.
                // SAFETY: malloc_trim only releases free heap memory.
                unsafe { libc::malloc_trim(0) };
                rx.recv().ok()
            }
        };
    }
}

fn load(themes: &mut Themes, job: &Job, w: u32, h: u32) -> Result<Vec<u8>, String> {
    if job.fit == Fit::Glyph {
        let side = ((w.min(h) as f32) * GLYPH_SIZE).round().max(1.0) as u32;
        let inner = Job { key: job.key, src: job.src.clone(), fit: Fit::Contain, theme: job.theme.clone(), symbolic: SYMBOLIC_LIGHT };
        let px = load(themes, &inner, side, side)?;
        return Ok(glyph_tile(&px, side, w, h));
    }
    let path = match &job.src {
        Src::Raw(r) => return Ok(fit_pixmap(to_pixmap(r)?, w, h, job.fit).take()),
        Src::File(p) => p.clone(),
        Src::Icon(name) => {
            themes.set(&job.theme);
            // Logged once per name (an app's tiles ask at several sizes).
            let known = themes.missing(name);
            themes.find(name, w.max(h)).ok_or_else(|| if known { String::new() } else { format!("icon {name}: not found") })?
        }
    };
    let mut data = read_limited(&path)?;
    let is_svg = path.extension().is_some_and(|e| e == "svg" || e == "svgz") || data.starts_with(b"<");
    if is_svg && path.file_stem().is_some_and(|n| n.to_string_lossy().ends_with("-symbolic")) {
        data = recolour_symbolic(&data, job.symbolic);
    }
    let pm = if is_svg {
        svg(&data, w, h, job.fit)?
    } else {
        let pm = match decode_jpeg_rgb(&data, w, h, job.fit) {
            Some(pm) => pm?,
            None => into_pixmap(decode_premul(&data)?)?,
        };
        drop(data);
        fit_pixmap(pm, w, h, job.fit)
    };
    Ok(pm.take())
}

pub fn read_limited(path: &Path) -> Result<Vec<u8>, String> {
    let e = |err: std::io::Error| format!("{}: {err}", path.display());
    let m = std::fs::metadata(path).map_err(e)?;
    if !m.is_file() || m.len() > MAX_FILE {
        return Err(format!("{}: not a file or larger than {} MB", path.display(), MAX_FILE >> 20));
    }
    std::fs::read(path).map_err(e)
}

/// Source size of an image file without decoding it (None for SVG or unknown formats).
pub fn probe(path: &Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let m = std::fs::metadata(path).ok()?;
    if !m.is_file() || m.len() > MAX_FILE {
        return None;
    }
    let mut head = vec![0u8; 64 * 1024];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    head.truncate(n);
    if head.starts_with(b"\x89PNG") && head.len() >= 24 {
        let w = u32::from_be_bytes(head[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(head[20..24].try_into().ok()?);
        return Some((w, h));
    }
    if head.starts_with(&[0xff, 0xd8]) {
        // Walk the markers to the first SOFn.
        let mut i = 2;
        while i + 9 < head.len() {
            if head[i] != 0xff {
                return None;
            }
            let marker = head[i + 1];
            let len = u16::from_be_bytes([head[i + 2], head[i + 3]]) as usize;
            if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                let h = u16::from_be_bytes([head[i + 5], head[i + 6]]) as u32;
                let w = u16::from_be_bytes([head[i + 7], head[i + 8]]) as u32;
                return Some((w, h));
            }
            i += 2 + len;
        }
    }
    None
}

/// Decodes PNG or JPEG into straight RGBA.
fn decode(data: &[u8]) -> Result<Raw, String> {
    if data.starts_with(b"\x89PNG") {
        let mut dec = png::Decoder::new(std::io::Cursor::new(data));
        dec.set_transformations(png::Transformations::normalize_to_color8());
        let mut r = dec.read_info().map_err(|e| format!("png: {e}"))?;
        let (w, h) = r.info().size();
        check_side(w, h)?;
        let mut buf = vec![0; r.output_buffer_size().ok_or("png: too large")?];
        let info = r.next_frame(&mut buf).map_err(|e| format!("png: {e}"))?;
        buf.truncate(info.buffer_size());
        let px = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => return Err("png: indexed after expansion".into()),
        };
        return Ok(Raw { w, h, px });
    }
    if data.starts_with(&[0xff, 0xd8]) {
        use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(MAX_SIDE as usize).set_max_height(MAX_SIDE as usize);
        let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), opts);
        let px = d.decode().map_err(|e| format!("jpeg: {e:?}"))?;
        let (w, h) = d.dimensions().ok_or("jpeg: no size")?;
        return Ok(Raw { w: w as u32, h: h as u32, px });
    }
    Err("unknown image format".into())
}

/// A JPEG decoded as RGB (3 bytes a pixel, opaque: no premultiplying) and, when it gets reduced
/// by more than half anyway, halved straight into the RGBA pixmap: an 8K wallpaper peaks at
/// about 140 MB instead of 330 (B-070). None: not a JPEG.
fn decode_jpeg_rgb(data: &[u8], w: u32, h: u32, fit: Fit) -> Option<Result<Pixmap, String>> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    if !data.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    Some((|| {
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB).set_max_width(MAX_SIDE as usize).set_max_height(MAX_SIDE as usize);
        let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), opts);
        let rgb = d.decode().map_err(|e| format!("jpeg: {e:?}"))?;
        let (sw, sh) = d.dimensions().ok_or("jpeg: no size")?;
        let (sw, sh) = (sw as u32, sh as u32);
        check_side(sw, sh)?;
        if rgb.len() < sw as usize * sh as usize * 3 {
            return Err("jpeg: short pixel data".into());
        }
        let scale = match fit {
            Fit::Contain | Fit::Glyph => (w as f32 / sw as f32).min(h as f32 / sh as f32),
            Fit::Cover => (w as f32 / sw as f32).max(h as f32 / sh as f32),
        };
        let half = scale < 0.5 && sw > 1 && sh > 1;
        let (ow, oh) = if half { (sw / 2, sh / 2) } else { (sw, sh) };
        let mut pm = Pixmap::new(ow, oh).ok_or("jpeg: bad size")?;
        let out = pm.data_mut();
        let row = sw as usize * 3;
        for y in 0..oh as usize {
            for x in 0..ow as usize {
                let o = (y * ow as usize + x) * 4;
                if half {
                    let (a, b) = (2 * y * row + 6 * x, (2 * y + 1) * row + 6 * x);
                    for c in 0..3 {
                        let v = rgb[a + c] as u32 + rgb[a + 3 + c] as u32 + rgb[b + c] as u32 + rgb[b + 3 + c] as u32;
                        out[o + c] = ((v + 2) / 4) as u8;
                    }
                } else {
                    let i = y * row + 3 * x;
                    out[o..o + 3].copy_from_slice(&rgb[i..i + 3]);
                }
                out[o + 3] = 255;
            }
        }
        Ok(pm)
    })())
}

fn check_side(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!("image {w}x{h} outside 1..{MAX_SIDE}"));
    }
    Ok(())
}

/// Straight RGBA (`Raw`) → premultiplied pixmap. Raw images from [`raw_from_hint`] are already
/// premultiplied and pass through.
fn to_pixmap(r: &Raw) -> Result<Pixmap, String> {
    check_side(r.w, r.h)?;
    let size = IntSize::from_wh(r.w, r.h).ok_or("bad size")?;
    Pixmap::from_vec(r.px.clone(), size).ok_or_else(|| "bad pixel data".into())
}

/// [`to_pixmap`] taking the pixels over (no copy: a decoded 8K image is 132 MB, B-070).
fn into_pixmap(r: Raw) -> Result<Pixmap, String> {
    check_side(r.w, r.h)?;
    let size = IntSize::from_wh(r.w, r.h).ok_or("bad size")?;
    Pixmap::from_vec(r.px, size).ok_or_else(|| "bad pixel data".into())
}

/// Premultiplies straight RGBA in place.
fn premultiply(px: &mut [u8]) {
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u16;
        if a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u16 * a + 127) / 255) as u8;
            }
        }
    }
}

/// Halves a pixmap (2×2 box average, premultiplied).
fn halve(src: &Pixmap) -> Pixmap {
    let (w, h) = ((src.width() / 2).max(1), (src.height() / 2).max(1));
    let mut out = Pixmap::new(w, h).unwrap();
    let s = src.data();
    let sw = src.width() as usize;
    let (mx, my) = (src.width() as usize - 1, src.height() as usize - 1);
    let d = out.data_mut();
    for y in 0..h as usize {
        for x in 0..w as usize {
            let (x0, y0) = ((2 * x).min(mx), (2 * y).min(my));
            let (x1, y1) = ((2 * x + 1).min(mx), (2 * y + 1).min(my));
            for c in 0..4 {
                let v = s[(y0 * sw + x0) * 4 + c] as u32
                    + s[(y0 * sw + x1) * 4 + c] as u32
                    + s[(y1 * sw + x0) * 4 + c] as u32
                    + s[(y1 * sw + x1) * 4 + c] as u32;
                d[(y * w as usize + x) * 4 + c] = ((v + 2) / 4) as u8;
            }
        }
    }
    out
}

/// Scales `src` into a `w`×`h` pixmap per `fit` (box-halving first for big reductions; each
/// step frees the bigger one, B-070).
fn fit_pixmap(src: Pixmap, w: u32, h: u32, fit: Fit) -> Pixmap {
    let scale = |sw: f32, sh: f32| match fit {
        Fit::Contain | Fit::Glyph => (w as f32 / sw).min(h as f32 / sh),
        Fit::Cover => (w as f32 / sw).max(h as f32 / sh),
    };
    let mut s;
    let mut cur = src;
    loop {
        s = scale(cur.width() as f32, cur.height() as f32);
        if s >= 0.5 || cur.width() <= 1 || cur.height() <= 1 {
            break;
        }
        cur = halve(&cur);
    }
    let mut out = Pixmap::new(w, h).unwrap();
    let (cw, ch) = (cur.width() as f32 * s, cur.height() as f32 * s);
    let (dx, dy) = ((w as f32 - cw) / 2.0, (h as f32 - ch) / 2.0);
    let exact = (s - 1.0).abs() < 1e-3 && dx.fract() == 0.0 && dy.fract() == 0.0;
    let paint = PixmapPaint { quality: if exact { FilterQuality::Nearest } else { FilterQuality::Bicubic }, ..Default::default() };
    out.draw_pixmap(0, 0, cur.as_ref(), &paint, Transform::from_row(s, 0.0, 0.0, s, dx, dy), None);
    out
}

/// Glyph side against its tile.
const GLYPH_SIZE: f32 = 0.6;
/// The tile is the glyph colour at this strength over black (the mockup's 16 %).
const GLYPH_TILE: f32 = 0.16;

/// The accent colour of an icon (premultiplied RGBA): the mean of its colourful pixels weighted
/// by alpha and saturation, brightened to a readable level; light grey for a grey icon.
fn icon_accent(px: &[u8]) -> [f32; 3] {
    let (mut sum, mut wsum) = ([0.0f32; 3], 0.0f32);
    for p in px.as_chunks::<4>().0 {
        let a = p[3] as f32 / 255.0;
        if a < 0.5 {
            continue;
        }
        let c = [p[0] as f32 / 255.0 / a, p[1] as f32 / 255.0 / a, p[2] as f32 / 255.0 / a];
        let (mx, mn) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
        let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
        let wt = a * sat * sat * mx;
        for i in 0..3 {
            sum[i] += c[i] * wt;
        }
        wsum += wt;
    }
    if wsum < 1.0 {
        return [0.78, 0.78, 0.78];
    }
    let c = sum.map(|v| v / wsum);
    let mx = c[0].max(c[1]).max(c[2]).max(1e-3);
    // Brighten so the strongest channel sits near 90 %: dark brand colours stay readable on black.
    c.map(|v| (v / mx * 0.9).min(1.0))
}

/// A frame tile `w`×`h` with the icon `px` (`side`² premultiplied) as a one-colour glyph in its
/// centre: shape from the icon's alpha, inner detail from its brightness (darker parts fainter).
fn glyph_tile(px: &[u8], side: u32, w: u32, h: u32) -> Vec<u8> {
    let acc = icon_accent(px);
    let bg = acc.map(|v| v * GLYPH_TILE);
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..w * h {
        out.extend_from_slice(&[(bg[0] * 255.0) as u8, (bg[1] * 255.0) as u8, (bg[2] * 255.0) as u8, 255]);
    }
    // Brightness range of the opaque part.
    let lum = |p: &[u8]| {
        let a = p[3] as f32 / 255.0;
        (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 255.0 / a.max(1e-3)
    };
    let (mut lo, mut hi) = (1.0f32, 0.0f32);
    for p in px.as_chunks::<4>().0.iter().filter(|p| p[3] >= 128) {
        let l = lum(p);
        lo = lo.min(l);
        hi = hi.max(l);
    }
    let span = if hi - lo > 0.15 { hi - lo } else { 0.0 };
    let (ox, oy) = ((w.saturating_sub(side)) / 2, (h.saturating_sub(side)) / 2);
    for y in 0..side.min(h) {
        for x in 0..side.min(w) {
            let p = &px[((y * side + x) * 4) as usize..][..4];
            if p[3] == 0 {
                continue;
            }
            let shade = if span > 0.0 { 0.45 + 0.55 * ((lum(p) - lo) / span).clamp(0.0, 1.0) } else { 1.0 };
            let a = p[3] as f32 / 255.0 * shade;
            let o = &mut out[(((oy + y) * w + ox + x) * 4) as usize..][..3];
            for i in 0..3 {
                o[i] = ((acc[i] * a + bg[i] * (1.0 - a)) * 255.0).round() as u8;
            }
        }
    }
    out
}

/// Symbolic icon colour on dark surfaces.
pub const SYMBOLIC_LIGHT: &str = "#c8c8c8";
/// Symbolic icon colour on light surfaces.
pub const SYMBOLIC_DARK: &str = "#3a3b3f";

/// Symbolic icons are drawn in Adwaita's dark foreground (meant to be recoloured by GTK): drawn
/// in `colour` instead (light grey on luneo's dark surfaces, dark grey on light ones).
fn recolour_symbolic(data: &[u8], colour: &str) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(data) else { return data.to_vec() };
    let mut t = text.to_string();
    for dark in ["#2e3434", "#2e3436", "#222222", "#241f31", "#232323", "currentColor"] {
        t = t.replace(dark, colour);
    }
    t.into_bytes()
}

fn svg(data: &[u8], w: u32, h: u32, fit: Fit) -> Result<Pixmap, String> {
    let tree = resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default()).map_err(|e| format!("svg: {e}"))?;
    let size = tree.size();
    let (sw, sh) = (size.width(), size.height());
    let s = match fit {
        Fit::Contain | Fit::Glyph => (w as f32 / sw).min(h as f32 / sh),
        Fit::Cover => (w as f32 / sw).max(h as f32 / sh),
    };
    let (dx, dy) = ((w as f32 - sw * s) / 2.0, (h as f32 - sh * s) / 2.0);
    let mut pm = Pixmap::new(w, h).ok_or("svg: bad size")?;
    resvg::render(&tree, Transform::from_row(s, 0.0, 0.0, s, dx, dy), &mut pm.as_mut());
    Ok(pm)
}

/// The `image-data` hint (iiibiiay) as premultiplied RGBA, shrunk to [`RAW_KEEP`].
pub fn raw_from_hint(w: i32, h: i32, stride: i32, alpha: bool, bps: i32, channels: i32, data: &[u8]) -> Option<Raw> {
    let (w, h, stride) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?, usize::try_from(stride).ok()?);
    let ch = channels as usize;
    if bps != 8 || !(ch == 3 || ch == 4) || (ch == 4) != alpha || check_side(w, h).is_err() {
        return None;
    }
    if stride < w as usize * ch || data.len() < stride * (h as usize - 1) + w as usize * ch {
        return None;
    }
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let row = &data[y * stride..y * stride + w as usize * ch];
        if ch == 4 {
            px.extend_from_slice(row);
        } else {
            px.extend(row.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]));
        }
    }
    premultiply(&mut px);
    let mut raw = Raw { w, h, px };
    while raw.w.max(raw.h) > RAW_KEEP {
        let pm = halve(&to_pixmap(&raw).ok()?);
        raw = Raw { w: pm.width(), h: pm.height(), px: pm.take() };
    }
    Some(raw)
}

/// Decoded file pixels become premultiplied before scaling.
fn decode_premul(data: &[u8]) -> Result<Raw, String> {
    let mut r = decode(data)?;
    premultiply(&mut r.px);
    Ok(r)
}

// ---------------------------------------------------------------------------------------------
// Icon themes (freedesktop icon theme spec, simplified: scale = pixel size × dir scale)

#[derive(Clone, Copy, PartialEq)]
enum DirType {
    Fixed,
    Scalable,
    Threshold,
}

struct Dir {
    path: String,
    /// Pixel size (Size × Scale).
    size: u32,
    min: u32,
    max: u32,
    threshold: u32,
    kind: DirType,
}

struct Theme {
    /// Theme dirs under each base dir that exist.
    roots: Vec<PathBuf>,
    dirs: Vec<Dir>,
    inherits: Vec<String>,
}

#[derive(Default)]
struct Themes {
    name: String,
    chain: Vec<Theme>,
    memo: HashMap<(String, u32), Option<PathBuf>>,
}

fn base_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(h) = &home {
        v.push(h.join(".icons"));
    }
    match std::env::var_os("XDG_DATA_HOME") {
        Some(d) if !d.is_empty() => v.push(PathBuf::from(d).join("icons")),
        _ => v.extend(home.map(|h| h.join(".local/share/icons"))),
    }
    let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|s| !s.is_empty()).unwrap_or("/usr/local/share:/usr/share".into());
    v.extend(dirs.split(':').filter(|s| !s.is_empty()).map(|d| PathBuf::from(d).join("icons")));
    v.dedup();
    v
}

fn load_theme(name: &str, bases: &[PathBuf]) -> Option<Theme> {
    let roots: Vec<PathBuf> = bases.iter().map(|b| b.join(name)).filter(|p| p.is_dir()).collect();
    let index = roots.iter().find_map(|r| std::fs::read_to_string(r.join("index.theme")).ok())?;
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut cur = String::new();
    for line in index.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            cur = line[1..line.len() - 1].to_string();
        } else if let Some((k, v)) = line.split_once('=') {
            sections.entry(cur.clone()).or_default().insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let head = sections.get("Icon Theme")?;
    let list = |k: &str| head.get(k).map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>()).unwrap_or_default();
    let mut names = list("Directories");
    names.extend(list("ScaledDirectories"));
    let mut dirs = Vec::new();
    for d in names {
        let Some(s) = sections.get(&d) else { continue };
        let num = |k: &str| s.get(k).and_then(|v| v.parse::<u32>().ok());
        let Some(size) = num("Size") else { continue };
        let scale = num("Scale").unwrap_or(1).max(1);
        let kind = match s.get("Type").map(String::as_str) {
            Some("Fixed") => DirType::Fixed,
            Some("Scalable") => DirType::Scalable,
            _ => DirType::Threshold,
        };
        dirs.push(Dir {
            path: d,
            size: size * scale,
            min: num("MinSize").unwrap_or(size) * scale,
            max: num("MaxSize").unwrap_or(size) * scale,
            threshold: num("Threshold").unwrap_or(2) * scale,
            kind,
        });
    }
    Some(Theme { roots, dirs, inherits: list("Inherits") })
}

impl Dir {
    /// 0 = matches; else how far off (enlarging counts four times).
    fn distance(&self, px: u32) -> u32 {
        let (lo, hi) = match self.kind {
            DirType::Fixed => (self.size, self.size),
            DirType::Scalable => (self.min, self.max),
            DirType::Threshold => (self.size.saturating_sub(self.threshold), self.size + self.threshold),
        };
        if px < lo {
            lo - px
        } else if px > hi {
            (px - hi) * 4
        } else {
            0
        }
    }
}

impl Themes {
    fn set(&mut self, name: &str) {
        if self.name == name && !self.chain.is_empty() {
            return;
        }
        self.name = name.to_string();
        self.memo.clear();
        self.chain.clear();
        let bases = base_dirs();
        let mut todo = vec![name.to_string()];
        let mut seen: Vec<String> = Vec::new();
        while let Some(n) = (!todo.is_empty()).then(|| todo.remove(0)) {
            if seen.contains(&n) {
                continue;
            }
            seen.push(n.clone());
            if let Some(t) = load_theme(&n, &bases) {
                todo.extend(t.inherits.iter().filter(|i| *i != "hicolor").cloned());
                self.chain.push(t);
            }
        }
        // hicolor, then Adwaita as the last stage (GTK's own fallback; its legacy icons too).
        for last in ["hicolor", "Adwaita", "AdwaitaLegacy"] {
            if !seen.iter().any(|s| s == last)
                && let Some(t) = load_theme(last, &bases)
            {
                seen.push(last.to_string());
                self.chain.push(t);
            }
        }
    }

    /// Best file for icon `name` at `px` pixels: the closest size in the first theme of the
    /// chain that has it, then unthemed pixmaps.
    fn find(&mut self, name: &str, px: u32) -> Option<PathBuf> {
        if let Some(r) = self.memo.get(&(name.to_string(), px)) {
            return r.clone();
        }
        // A name missing at one size misses at every size (the search walks the same folders).
        if self.missing(name) {
            return None;
        }
        let r = fallbacks(name).iter().find_map(|n| self.search(n, px));
        self.memo.insert((name.to_string(), px), r.clone());
        if r.is_none() {
            self.memo.insert((name.to_string(), 0), None);
        }
        r
    }

    /// Whether `name` was looked for already and isn't in the theme chain.
    fn missing(&self, name: &str) -> bool {
        matches!(self.memo.get(&(name.to_string(), 0)), Some(None))
    }

    fn search(&self, name: &str, px: u32) -> Option<PathBuf> {
        if name.is_empty() || name.contains('/') {
            return None;
        }
        for t in &self.chain {
            let mut dirs: Vec<&Dir> = t.dirs.iter().collect();
            dirs.sort_by_key(|d| (d.distance(px), d.kind != DirType::Scalable));
            for d in dirs {
                for root in &t.roots {
                    for ext in ["png", "svg"] {
                        let p = root.join(&d.path).join(format!("{name}.{ext}"));
                        if p.is_file() {
                            return Some(p);
                        }
                    }
                }
            }
        }
        let mut pix: Vec<PathBuf> = base_dirs();
        pix.push(PathBuf::from("/usr/share/pixmaps"));
        for b in pix {
            for ext in ["png", "svg"] {
                let p = b.join(format!("{name}.{ext}"));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        None
    }
}

/// Names tried for icon `name`, like GTK: the name (and lower case), then shorter names
/// (`camera-photo-x` → `camera-photo` → `camera`), then the symbolic or full variant.
fn fallbacks(name: &str) -> Vec<String> {
    let mut v = vec![name.to_string()];
    let lower = name.to_lowercase();
    if lower != name {
        v.push(lower.clone());
    }
    let after_name = v.len();
    let base = lower.strip_suffix("-symbolic").unwrap_or(&lower);
    let mut cut = base;
    while let Some(i) = cut.rfind('-') {
        cut = &cut[..i];
        if !cut.is_empty() {
            v.push(cut.to_string());
        }
    }
    if lower.ends_with("-symbolic") {
        v.insert(after_name, base.to_string());
    } else {
        v.push(format!("{base}-symbolic"));
    }
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbolic_icons_turn_light() {
        let out = recolour_symbolic(b"<svg><g fill=\"#2e3434\"><path fill=\"currentColor\"/></g></svg>", SYMBOLIC_LIGHT);
        assert_eq!(String::from_utf8(out).unwrap(), "<svg><g fill=\"#c8c8c8\"><path fill=\"#c8c8c8\"/></g></svg>");
    }

    /// Peak memory of decoding a big wallpaper (B-070): `LUNEO_8K=file.jpg cargo test -p luneod
    /// wallpaper_peak -- --nocapture`.
    #[test]
    fn wallpaper_peak() {
        let Some(f) = std::env::var_os("LUNEO_8K") else { return };
        let hwm = || std::fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("VmHWM")).unwrap().to_string();
        eprintln!("before {}", hwm());
        let data = std::fs::read(f).unwrap();
        let pm = fit_pixmap(decode_jpeg_rgb(&data, 3440, 1440, Fit::Cover).unwrap().unwrap(), 3440, 1440, Fit::Cover);
        eprintln!("after {} ({}x{})", hwm(), pm.width(), pm.height());
    }

    #[test]
    fn jpeg_rgb_path_matches_rgba() {
        // A 4x2 JPEG (two colours) halves to the same picture as the RGBA path.
        let mut img = Vec::new();
        let enc = jpeg_encoder::Encoder::new(&mut img, 100);
        let px: Vec<u8> = (0..8).flat_map(|i| if i % 4 < 2 { [200u8, 40, 40] } else { [40, 40, 200] }).collect();
        enc.encode(&px, 4, 2, jpeg_encoder::ColorType::Rgb).unwrap();
        let a = fit_pixmap(decode_jpeg_rgb(&img, 1, 1, Fit::Cover).unwrap().unwrap(), 2, 1, Fit::Cover);
        let b = fit_pixmap(into_pixmap(decode_premul(&img).unwrap()).unwrap(), 2, 1, Fit::Cover);
        for (x, y) in a.data().iter().zip(b.data()) {
            assert!((*x as i32 - *y as i32).abs() <= 3, "{:?} vs {:?}", a.data(), b.data());
        }
    }

    #[test]
    fn missing_icons_fall_back() {
        if !std::path::Path::new("/usr/share/icons/Adwaita/index.theme").exists() {
            return;
        }
        let mut t = Themes::default();
        t.set("hicolor");
        // Only Adwaita has it (as a symbolic icon), under a shorter name.
        let p = t.find("camera-photo-burst", 48).expect("fallback");
        assert!(p.to_string_lossy().contains("camera-photo"), "{}", p.display());
    }

    #[test]
    fn icon_fallback_names() {
        assert_eq!(fallbacks("camera-photo"), ["camera-photo", "camera", "camera-photo-symbolic"]);
        assert_eq!(fallbacks("Foo-Bar"), ["Foo-Bar", "foo-bar", "foo", "foo-bar-symbolic"]);
        assert_eq!(fallbacks("audio-volume-high-symbolic"), ["audio-volume-high-symbolic", "audio-volume-high", "audio-volume", "audio"]);
        assert_eq!(fallbacks("kitty"), ["kitty", "kitty-symbolic"]);
    }

    #[test]
    fn raw_hint_converts_and_premultiplies() {
        // 2x1 RGBA with stride 12 (padding), one half-transparent pixel.
        let data = [255, 0, 0, 255, 0, 255, 0, 128, 9, 9, 9, 9];
        let r = raw_from_hint(2, 1, 12, true, 8, 4, &data).unwrap();
        assert_eq!(r.px, vec![255, 0, 0, 255, 0, 128, 0, 128]);
        assert!(raw_from_hint(2, 1, 4, true, 8, 4, &data).is_none(), "stride too small");
        let rgb = raw_from_hint(1, 1, 3, false, 8, 3, &[1, 2, 3]).unwrap();
        assert_eq!(rgb.px, vec![1, 2, 3, 255]);
    }

    #[test]
    fn fit_cover_crops_and_contain_pads() {
        let mut src = Pixmap::new(4, 2).unwrap();
        src.fill(resvg::tiny_skia::Color::WHITE);
        let c = fit_pixmap(src.clone(), 2, 2, Fit::Cover);
        assert!(c.data().chunks(4).all(|p| p[3] == 255));
        let p = fit_pixmap(src, 2, 2, Fit::Contain);
        assert_eq!(p.data()[3], 0, "top row is margin");
    }

    #[test]
    fn dir_distance_prefers_shrinking() {
        let d = |size| Dir { path: String::new(), size, min: size, max: size, threshold: 2, kind: DirType::Fixed };
        assert!(d(48).distance(43) < d(32).distance(43));
        assert_eq!(Dir { kind: DirType::Scalable, min: 8, max: 512, ..d(48) }.distance(43), 0);
    }

    /// A premultiplied `side`² icon: an opaque disc of `rgb` with a darker centre, transparent around.
    fn disc(side: u32, rgb: [u8; 3]) -> Vec<u8> {
        let mut px = vec![0u8; (side * side * 4) as usize];
        let c = side as f32 / 2.0;
        for y in 0..side {
            for x in 0..side {
                let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
                if d < c * 0.9 {
                    let k = if d < c * 0.3 { 0.4 } else { 1.0 };
                    let i = ((y * side + x) * 4) as usize;
                    px[i..i + 4].copy_from_slice(&[(rgb[0] as f32 * k) as u8, (rgb[1] as f32 * k) as u8, (rgb[2] as f32 * k) as u8, 255]);
                }
            }
        }
        px
    }

    #[test]
    fn glyph_tiles_take_the_icon_colour() {
        let acc = icon_accent(&disc(20, [200, 40, 40]));
        assert!(acc[0] > 0.85 && acc[1] < 0.3 && acc[2] < 0.3, "{acc:?}");
        // A grey icon gets light grey, not a random hue.
        assert_eq!(icon_accent(&disc(20, [90, 90, 90])), [0.78, 0.78, 0.78]);
        let (side, w) = (18, 30);
        let t = glyph_tile(&disc(side, [200, 40, 40]), side, w, w);
        assert_eq!(t.len(), (w * w * 4) as usize);
        assert!(t.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "the tile is opaque");
        let px = |x: u32, y: u32| t[((y * w + x) * 4) as usize];
        // Corner: the dark tile; ring: full glyph colour; centre: the darker part, fainter.
        assert!(px(0, 0) < 40);
        assert!(px(w / 2 + 6, w / 2) > 180);
        let centre = px(w / 2, w / 2);
        assert!(centre > px(0, 0) && centre < px(w / 2 + 6, w / 2), "{centre}");
    }
}
