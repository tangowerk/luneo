//! Variant A: own renderer (tiny-skia for shapes, cosmic-text + swash for text).

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, fontdb};
use spike_common::{Draw, Font, Model, Painter, Rgba, Surf, Theme, paint_surface, palette};
use tiny_skia::{FillRule, Paint, PathBuilder, PixmapMut, Rect, Transform};

/// Only the fonts the themes use are loaded; no system-wide font scan.
const FONT_FILES: &[&str] = &[
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf",
    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
];

struct Own {
    fonts: FontSystem,
    glyphs: SwashCache,
}

impl Own {
    fn new() -> Self {
        let mut db = fontdb::Database::new();
        for f in FONT_FILES {
            db.load_font_file(f).ok();
        }
        Own { fonts: FontSystem::new_with_locale_and_db("en-US".into(), db), glyphs: SwashCache::new() }
    }
}

/// A frame being painted: logical coordinates, scaled to physical pixels internally.
struct Canvas<'a> {
    px: PixmapMut<'a>,
    s: f32,
    fonts: &'a mut FontSystem,
    glyphs: &'a mut SwashCache,
    /// Global opacity multiplier (old notifications).
    alpha: f32,
}

fn paint_of(c: Rgba, alpha: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c.0, c.1, c.2, (c.3 as f32 * alpha) as u8);
    p.anti_alias = true;
    p
}

impl Canvas<'_> {
    fn layout(&mut self, text: &str, f: Font, wrap: Option<f32>, line_h: f32) -> Buffer {
        let s = self.s;
        let mut buf = Buffer::new(self.fonts, Metrics::new(f.size * s, f.size * line_h * s));
        buf.set_size(wrap.map(|w| w * s), None);
        let weight = if f.bold { Weight::BOLD } else { Weight::NORMAL };
        let attrs = Attrs::new().family(Family::Name(f.family)).weight(weight);
        buf.set_text(text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(self.fonts, false);
        buf
    }

}

impl Draw for Canvas<'_> {
    fn set_alpha(&mut self, a: f32) {
        self.alpha = a;
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba) {
        let s = self.s;
        if let Some(r) = Rect::from_xywh(x * s, y * s, w * s, h * s) {
            self.px.fill_rect(r, &paint_of(c, self.alpha), Transform::identity(), None);
        }
    }

    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        if r <= 0.5 || w <= 0.0 {
            return self.rect(x, y, w, h, c);
        }
        let s = self.s;
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
        let r = (r * s).min(w / 2.0).min(h / 2.0);
        let k = 0.447_715 * r; // (1 - 0.5523) * r: cubic circle approximation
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
        if let Some(path) = pb.finish() {
            self.px.fill_path(&path, &paint_of(c, self.alpha), FillRule::Winding, Transform::identity(), None);
        }
    }

    /// Hairline outline (straight sides only; corners are small at these radii).
    fn rrect_border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba) {
        let r = r.min(w / 2.0).min(h / 2.0);
        self.rect(x + r, y, w - 2.0 * r, bw, c);
        self.rect(x + r, y + h - bw, w - 2.0 * r, bw, c);
        self.rect(x, y + r, bw, h - 2.0 * r, c);
        self.rect(x + w - bw, y + r, bw, h - 2.0 * r, c);
    }

    fn measure(&mut self, text: &str, f: Font) -> f32 {
        let buf = self.layout(text, f, None, 1.3);
        buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max) / self.s
    }

    #[allow(clippy::too_many_arguments)]
    fn text_at(&mut self, x: f32, top: f32, text: &str, f: Font, c: Rgba, wrap: Option<f32>, line_h: f32) -> (f32, f32) {
        let s = self.s;
        let buf = self.layout(text, f, wrap, line_h);
        let (ox, oy) = ((x * s).round(), (top * s).round());
        let (pw, ph) = (self.px.width() as i32, self.px.height() as i32);
        let alpha = c.3 as f32 / 255.0 * self.alpha;
        let mut wmax: f32 = 0.0;
        let mut hmax: f32 = 0.0;
        for run in buf.layout_runs() {
            wmax = wmax.max(run.line_w);
            hmax = run.line_top + run.line_height;
            for g in run.glyphs {
                let pg = g.physical((ox, oy + run.line_y), 1.0);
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
        (wmax / s, hmax / s)
    }
}

impl Painter for Own {
    fn paint(&mut self, which: Surf, model: &Model, theme: Theme, w: u32, h: u32, scale: f64, rgba: &mut [u8]) {
        let Some(px) = PixmapMut::from_bytes(rgba, w, h) else { return };
        let s = scale as f32;
        let p = palette(theme);
        let mut c = Canvas { px, s, fonts: &mut self.fonts, glyphs: &mut self.glyphs, alpha: 1.0 };
        let (lw, lh) = (w as f32 / s, h as f32 / s);
        paint_surface(&mut c, which, model, &p, lw, lh)
    }
}

fn main() {
    spike_common::run("own", Own::new());
}
