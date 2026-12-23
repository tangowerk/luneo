//! CPU fallback renderer (tiny-skia shapes, cosmic-text + swash text) for when Vulkan is not
//! available: the lock screen must come up on any machine. Draws into an RGBA pixmap that is
//! copied into an XRGB8888 wl_shm buffer.

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, fontdb};
use luneo_render::{Font, Rgba};
use tiny_skia::{FillRule, Paint as SkPaint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::view::Paint;

pub struct Cpu {
    fonts: FontSystem,
    glyphs: SwashCache,
}

impl Cpu {
    pub fn new(font_files: &[&str]) -> Cpu {
        let mut db = fontdb::Database::new();
        for f in font_files {
            db.load_font_file(f).ok();
        }
        db.load_font_source(fontdb::Source::Binary(std::sync::Arc::new(luneo_render::theme::TERMINAL_FONT_DATA)));
        Cpu { fonts: FontSystem::new_with_locale_and_db("en-US".into(), db), glyphs: SwashCache::new() }
    }

    /// Paints a `w`×`h` frame at `scale` and writes it as XRGB8888 (little-endian BGRX) to `out`.
    pub fn paint(&mut self, w: u32, h: u32, scale: f32, out: &mut [u8], f: impl FnOnce(&mut dyn Paint, f32, f32)) {
        let Some(mut px) = Pixmap::new(w, h) else { return };
        {
            let mut c = Canvas { px: &mut px, s: scale, fonts: &mut self.fonts, glyphs: &mut self.glyphs };
            f(&mut c, w as f32 / scale, h as f32 / scale);
        }
        for (o, i) in out.chunks_exact_mut(4).zip(px.data().chunks_exact(4)) {
            o[0] = i[2];
            o[1] = i[1];
            o[2] = i[0];
            o[3] = 255;
        }
    }
}

struct Canvas<'a> {
    px: &'a mut Pixmap,
    s: f32,
    fonts: &'a mut FontSystem,
    glyphs: &'a mut SwashCache,
}

fn sk(c: Rgba) -> SkPaint<'static> {
    let mut p = SkPaint::default();
    p.set_color_rgba8(c.0, c.1, c.2, c.3);
    p.anti_alias = true;
    p
}

impl Canvas<'_> {
    fn path(&self, x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
        let s = self.s;
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
        let r = (r * s).min(w / 2.0).min(h / 2.0).max(0.0);
        let k = 0.447_715 * r;
        let mut pb = PathBuilder::new();
        pb.move_to(x + r, y);
        pb.line_to(x + w - r, y);
        pb.cubic_to(x + w - k, y, x + w, y + k, x + w, y + r);
        pb.line_to(x + w, y + h - r);
        pb.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - r, y + h);
        pb.line_to(x + r, y + h);
        pb.cubic_to(x + k, y + h, x, y + h - k, x, y + h - r);
        pb.line_to(x, y + r);
        pb.cubic_to(x, y + k, x + k, y, x + r, y);
        pb.close();
        pb.finish()
    }

    fn layout(&mut self, text: &str, f: Font) -> Buffer {
        let s = self.s;
        let mut buf = Buffer::new(self.fonts, Metrics::new(f.size * luneo_render::theme::font_scale(f.family) * s, f.size * 1.3 * s));
        buf.set_size(None, None);
        let attrs = Attrs::new().family(Family::Name(f.family)).weight(Weight(f.weight));
        buf.set_text(text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(self.fonts, false);
        buf
    }
}

impl Paint for Canvas<'_> {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba) {
        let s = self.s;
        if let Some(r) = Rect::from_xywh(x * s, y * s, w * s, h * s) {
            self.px.fill_rect(r, &sk(c), Transform::identity(), None);
        }
    }

    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        if let Some(p) = self.path(x, y, w, h, r) {
            self.px.fill_path(&p, &sk(c), FillRule::Winding, Transform::identity(), None);
        }
    }

    fn border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba) {
        let half = bw / 2.0;
        if let Some(p) = self.path(x + half, y + half, w - bw, h - bw, (r - half).max(0.0)) {
            let stroke = Stroke { width: bw * self.s, ..Stroke::default() };
            self.px.stroke_path(&p, &sk(c), &stroke, Transform::identity(), None);
        }
    }

    fn measure(&mut self, text: &str, f: Font) -> f32 {
        let buf = self.layout(text, f);
        buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max) / self.s
    }

    fn text(&mut self, x: f32, cy: f32, text: &str, f: Font, c: Rgba) -> f32 {
        let s = self.s;
        let top = cy - f.size * 1.3 / 2.0;
        let buf = self.layout(text, f);
        let (ox, oy) = ((x * s).round() as i32, (top * s).round() as i32);
        let (pw, ph) = (self.px.width() as i32, self.px.height() as i32);
        let alpha = c.3 as f32 / 255.0;
        let mut wmax: f32 = 0.0;
        for run in buf.layout_runs() {
            wmax = wmax.max(run.line_w);
            for g in run.glyphs {
                let pg = g.physical((ox as f32, oy as f32 + run.line_y), 1.0);
                let Some(img) = self.glyphs.get_image(self.fonts, pg.cache_key) else { continue };
                if img.content != SwashContent::Mask {
                    continue;
                }
                let (gx, gy) = (pg.x + img.placement.left, pg.y - img.placement.top);
                let (gw, gh) = (img.placement.width as i32, img.placement.height as i32);
                let data = self.px.data_mut();
                for row in 0..gh {
                    let py = gy + row;
                    if py < 0 || py >= ph {
                        continue;
                    }
                    for col in 0..gw {
                        let pxx = gx + col;
                        if pxx < 0 || pxx >= pw {
                            continue;
                        }
                        let m = img.data[(row * gw + col) as usize] as f32 / 255.0 * alpha;
                        if m <= 0.0 {
                            continue;
                        }
                        // Premultiplied destination (tiny-skia), straight source colour.
                        let o = ((py * pw + pxx) * 4) as usize;
                        let inv = 1.0 - m;
                        data[o] = (c.0 as f32 * m + data[o] as f32 * inv) as u8;
                        data[o + 1] = (c.1 as f32 * m + data[o + 1] as f32 * inv) as u8;
                        data[o + 2] = (c.2 as f32 * m + data[o + 2] as f32 * inv) as u8;
                        data[o + 3] = (255.0 * m + data[o + 3] as f32 * inv) as u8;
                    }
                }
            }
        }
        wmax / s
    }
}
