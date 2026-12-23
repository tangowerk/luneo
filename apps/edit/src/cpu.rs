//! CPU painter for the export: tiny-skia shapes, cosmic-text + swash text, at the image's own
//! pixel size (one painter unit = one image pixel).

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, fontdb};
use luneo_render::{Font, Rgba};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint as SkPaint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::paint::Paint;

pub struct Fonts {
    fonts: FontSystem,
    glyphs: SwashCache,
}

impl Fonts {
    pub fn new(files: &[&str]) -> Fonts {
        let mut db = fontdb::Database::new();
        for f in files {
            db.load_font_file(f).ok();
        }
        db.load_font_source(fontdb::Source::Binary(std::sync::Arc::new(luneo_render::theme::TERMINAL_FONT_DATA)));
        Fonts { fonts: FontSystem::new_with_locale_and_db("en-US".into(), db), glyphs: SwashCache::new() }
    }
}

pub struct Canvas<'a> {
    pub px: &'a mut Pixmap,
    pub fonts: &'a mut Fonts,
}

fn sk(c: Rgba) -> SkPaint<'static> {
    let mut p = SkPaint::default();
    p.set_color_rgba8(c.0, c.1, c.2, c.3);
    p.anti_alias = true;
    p
}

fn rpath(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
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

impl Canvas<'_> {
    fn layout(&mut self, text: &str, f: Font) -> Buffer {
        let fonts = &mut self.fonts.fonts;
        let mut buf = Buffer::new(fonts, Metrics::new(f.size * luneo_render::theme::font_scale(f.family), f.size * 1.25));
        buf.set_size(None, None);
        let attrs = Attrs::new().family(Family::Name(f.family)).weight(Weight(f.weight));
        buf.set_text(text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(fonts, false);
        buf
    }

    fn stroke(&mut self, pts: &[(f32, f32)], w: f32, c: Rgba) {
        let mut pb = PathBuilder::new();
        let Some(first) = pts.first() else { return };
        pb.move_to(first.0, first.1);
        if pts.len() == 1 {
            pb.line_to(first.0 + 0.01, first.1);
        }
        for p in &pts[1..] {
            pb.line_to(p.0, p.1);
        }
        let Some(path) = pb.finish() else { return };
        let st = Stroke { width: w, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
        self.px.stroke_path(&path, &sk(c), &st, Transform::identity(), None);
    }
}

impl Paint for Canvas<'_> {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba) {
        if let Some(r) = Rect::from_xywh(x, y, w, h) {
            let mut p = sk(c);
            p.anti_alias = false;
            self.px.fill_rect(r, &p, Transform::identity(), None);
        }
    }

    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        if let Some(p) = rpath(x, y, w, h, r) {
            self.px.fill_path(&p, &sk(c), FillRule::Winding, Transform::identity(), None);
        }
    }

    fn border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba) {
        let half = bw / 2.0;
        if let Some(p) = rpath(x + half, y + half, w - bw, h - bw, (r - half).max(0.0)) {
            let stroke = Stroke { width: bw, ..Stroke::default() };
            self.px.stroke_path(&p, &sk(c), &stroke, Transform::identity(), None);
        }
    }

    fn line(&mut self, a: (f32, f32), b: (f32, f32), w: f32, c: Rgba) {
        self.stroke(&[a, b], w, c);
    }

    fn polyline(&mut self, pts: &[(f32, f32)], w: f32, c: Rgba) {
        self.stroke(pts, w, c);
    }

    fn triangle(&mut self, p: [(f32, f32); 3], c: Rgba) {
        let mut pb = PathBuilder::new();
        pb.move_to(p[0].0, p[0].1);
        pb.line_to(p[1].0, p[1].1);
        pb.line_to(p[2].0, p[2].1);
        pb.close();
        if let Some(path) = pb.finish() {
            self.px.fill_path(&path, &sk(c), FillRule::Winding, Transform::identity(), None);
        }
    }

    fn measure(&mut self, text: &str, f: Font) -> (f32, f32) {
        let buf = self.layout(text, f);
        let w = buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max);
        (w, text.split('\n').count().max(1) as f32 * f.size * 1.25)
    }

    fn text_at(&mut self, x: f32, top: f32, text: &str, f: Font, c: Rgba) -> (f32, f32) {
        let buf = self.layout(text, f);
        let (ox, oy) = (x.round() as i32, top.round() as i32);
        let (pw, ph) = (self.px.width() as i32, self.px.height() as i32);
        let alpha = c.3 as f32 / 255.0;
        let mut wmax: f32 = 0.0;
        let Fonts { fonts, glyphs } = &mut *self.fonts;
        for run in buf.layout_runs() {
            wmax = wmax.max(run.line_w);
            for g in run.glyphs {
                let pg = g.physical((ox as f32, oy as f32 + run.line_y), 1.0);
                let Some(img) = glyphs.get_image(fonts, pg.cache_key) else { continue };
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
        (wmax, text.split('\n').count().max(1) as f32 * f.size * 1.25)
    }
}
