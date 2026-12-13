//! The pointer image on DRM outputs (W5): named cursors from the XCursor theme
//! ($XCURSOR_THEME, $XCURSOR_SIZE, default 24), a client's cursor surface as it is. In the
//! nested backend the host draws the cursor (backend.rs).

use std::collections::HashMap;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::input::pointer::CursorIcon;
use smithay::utils::{Logical, Point, Transform};

pub struct Image {
    pub buffer: MemoryRenderBuffer,
    /// Hotspot in logical pixels.
    pub hotspot: Point<i32, Logical>,
}

pub struct Cursors {
    theme: String,
    size: u32,
    /// By icon name and integer scale.
    cache: HashMap<(String, u32), Option<Image>>,
}

impl Cursors {
    pub fn new() -> Cursors {
        let theme = std::env::var("XCURSOR_THEME").ok().filter(|t| !t.is_empty()).unwrap_or_else(|| "default".into());
        let size = std::env::var("XCURSOR_SIZE").ok().and_then(|s| s.parse().ok()).unwrap_or(24);
        Cursors { theme, size, cache: HashMap::new() }
    }

    /// The image of a named cursor at an output's scale (rounded up): from the theme, else the
    /// theme's default arrow, else a built-in arrow.
    pub fn get(&mut self, icon: CursorIcon, scale: f64) -> &Image {
        let s = scale.ceil().max(1.0) as u32;
        let key = (icon.name().to_string(), s);
        if !self.cache.contains_key(&key) {
            let img = load(&self.theme, icon.name(), self.size, s)
                .or_else(|| icon.alt_names().iter().find_map(|n| load(&self.theme, n, self.size, s)));
            self.cache.insert(key.clone(), img);
        }
        if self.cache.get(&key).is_some_and(|i| i.is_some()) {
            return self.cache[&key].as_ref().unwrap();
        }
        let dkey = ("default".to_string(), s);
        if !self.cache.get(&dkey).is_some_and(|i| i.is_some()) {
            let img = load(&self.theme, "default", self.size, s)
                .or_else(|| load(&self.theme, "left_ptr", self.size, s))
                .unwrap_or_else(|| builtin(self.size, s));
            self.cache.insert(dkey.clone(), Some(img));
        }
        self.cache[&dkey].as_ref().unwrap()
    }
}

/// The first frame of a theme's cursor in the size closest to `size * scale`.
fn load(theme: &str, name: &str, size: u32, scale: u32) -> Option<Image> {
    let path = xcursor::CursorTheme::load(theme).load_icon(name)?;
    let data = std::fs::read(path).ok()?;
    let images = xcursor::parser::parse_xcursor(&data)?;
    let want = size * scale;
    let best = images.iter().min_by_key(|i| (i.size as i64 - want as i64).abs())?;
    let nominal = best.size;
    let frame = images.iter().find(|i| i.size == nominal)?;
    // In file order the pixels are ARGB8888 little endian (B G R A in memory), premultiplied.
    let buffer = MemoryRenderBuffer::from_slice(
        &frame.pixels_rgba,
        Fourcc::Argb8888,
        (frame.width as i32, frame.height as i32),
        scale as i32,
        Transform::Normal,
        None,
    );
    let hotspot = Point::from(((frame.xhot / scale) as i32, (frame.yhot / scale) as i32));
    Some(Image { buffer, hotspot })
}

/// A plain arrow when no cursor theme is installed: white with a black edge.
fn builtin(size: u32, scale: u32) -> Image {
    let n = (size * scale) as usize;
    let mut px = vec![0u8; n * n * 4];
    for y in 0..n {
        // The arrow: rows widen to 2/3 of the height, then a stem.
        let w = if y < n * 2 / 3 { y / 2 + 1 } else { 0 };
        for x in 0..w.min(n) {
            let edge = x == 0 || x + 1 == w || y + 1 == n * 2 / 3;
            let v = if edge { 0 } else { 255 };
            let i = (y * n + x) * 4;
            px[i..i + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let buffer = MemoryRenderBuffer::from_slice(&px, Fourcc::Argb8888, (n as i32, n as i32), scale as i32, Transform::Normal, None);
    Image { buffer, hotspot: Point::from((0, 0)) }
}
