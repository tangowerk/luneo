//! Glyph atlas for small text: hinted swash bitmaps (the same rasterization as the CPU renderer),
//! stored back to back in one byte buffer. Glyphs are placed on whole pixels, so the shader reads
//! texels directly (no sampler, no packing). Data is only ever appended, like the vector glyphs.

use std::collections::HashMap;

use cosmic_text::{CacheKey, FontSystem, SwashCache, SwashContent};

#[derive(Clone, Copy)]
pub(crate) struct Bitmap {
    pub offset: u32,
    pub w: u32,
    pub h: u32,
    pub left: i32,
    pub top: i32,
}

#[derive(Default)]
pub(crate) struct Atlas {
    map: HashMap<CacheKey, Option<Bitmap>>,
    pub data: Vec<u8>,
}

impl Atlas {
    /// The glyph's bitmap, rasterized on first use (None for empty or colour glyphs).
    pub fn get(&mut self, fonts: &mut FontSystem, swash: &mut SwashCache, key: CacheKey) -> Option<Bitmap> {
        if let Some(v) = self.map.get(&key) {
            return *v;
        }
        let v = swash.get_image_uncached(fonts, key).and_then(|img| {
            let (w, h) = (img.placement.width, img.placement.height);
            if img.content != SwashContent::Mask || w == 0 || h == 0 {
                return None; // colour emoji are not supported yet
            }
            let offset = self.data.len() as u32;
            self.data.extend_from_slice(&img.data[..(w * h) as usize]);
            Some(Bitmap { offset, w, h, left: img.placement.left, top: img.placement.top })
        });
        self.map.insert(key, v);
        v
    }

    pub fn glyphs(&self) -> usize {
        self.map.len()
    }
}
