//! Drawing the annotations through [`Paint`]: the Vulkan canvas on screen and tiny-skia for the
//! export share this code, so the saved file shows what the editor showed.

use luneo_render::{Font, Rgba};

use crate::model::{HIGHLIGHT_PER_WIDTH, MARKER_PER_WIDTH, Obj, Shape, TEXT_PER_WIDTH};

/// Drawing operations, in the painter's logical units.
pub trait Paint {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba);
    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba);
    #[allow(clippy::too_many_arguments)]
    fn border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba);
    /// Round-capped line.
    fn line(&mut self, a: (f32, f32), b: (f32, f32), w: f32, c: Rgba);
    /// Connected round-joined line through `pts` (one path: no double blending at the joints).
    fn polyline(&mut self, pts: &[(f32, f32)], w: f32, c: Rgba);
    fn triangle(&mut self, p: [(f32, f32); 3], c: Rgba);
    /// Text with its first line's top at `top`; returns (width, height).
    fn text_at(&mut self, x: f32, top: f32, text: &str, f: Font, c: Rgba) -> (f32, f32);
    fn measure(&mut self, text: &str, f: Font) -> (f32, f32);
}

/// Image px → painter units: `o + p * k`.
#[derive(Clone, Copy, Debug)]
pub struct Xf {
    pub k: f32,
    pub ox: f32,
    pub oy: f32,
}

impl Xf {
    pub fn p(&self, p: (f32, f32)) -> (f32, f32) {
        (self.ox + p.0 * self.k, self.oy + p.1 * self.k)
    }
    pub fn r(&self, r: [f32; 4]) -> [f32; 4] {
        [self.ox + r[0] * self.k, self.oy + r[1] * self.k, r[2] * self.k, r[3] * self.k]
    }
}

/// Source pixels (straight RGBA) for pixelation.
pub struct Src<'a> {
    pub w: u32,
    pub h: u32,
    pub px: &'a [u8],
}

pub const TEXT_FAMILY: &str = "Adwaita Sans";

pub fn text_font(o: &Obj, k: f32) -> Font {
    Font { family: TEXT_FAMILY, size: o.width * TEXT_PER_WIDTH * k, weight: 700 }
}

/// Black or white, whichever reads better on `c`.
pub fn on_color(c: Rgba) -> Rgba {
    let l = 0.299 * c.0 as f32 + 0.587 * c.1 as f32 + 0.114 * c.2 as f32;
    if l > 150.0 { Rgba::hex(0x111111) } else { Rgba::hex(0xffffff) }
}

/// Pixelation block size (image px) for an image of this unit; at least 12 (unreadable text).
pub fn block(unit: f32) -> u32 {
    ((12.0 * unit).round() as u32).max(12)
}

/// Draws one object; `caret`: a text object being typed. Returns a text object's size in
/// painter units (for hit testing).
pub fn draw_obj(p: &mut dyn Paint, o: &Obj, xf: Xf, src: &Src, unit: f32, caret: bool) -> Option<(f32, f32)> {
    let k = xf.k;
    let w = o.width * k;
    match &o.shape {
        Shape::Arrow { from, to } => {
            let (a, b) = (xf.p(*from), xf.p(*to));
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = (dx * dx + dy * dy).sqrt();
            if len < 0.5 {
                return None;
            }
            let (ux, uy) = (dx / len, dy / len);
            let head = (w * 3.2 + 4.0 * k).min(len * 0.6);
            let half = head * 0.6;
            let base = (b.0 - ux * head, b.1 - uy * head);
            // Shaft ends inside the head so the round cap doesn't poke out.
            let shaft_end = (b.0 - ux * head * 0.6, b.1 - uy * head * 0.6);
            p.line(a, shaft_end, w, o.color);
            p.triangle([b, (base.0 - uy * half, base.1 + ux * half), (base.0 + uy * half, base.1 - ux * half)], o.color);
        }
        Shape::Rect { r } => {
            let r = xf.r(*r);
            p.border(r[0] - w / 2.0, r[1] - w / 2.0, r[2] + w, r[3] + w, w * 0.8, w, o.color);
        }
        Shape::Pen { pts } => {
            let q: Vec<_> = pts.iter().map(|&pt| xf.p(pt)).collect();
            p.polyline(&q, w, o.color);
        }
        Shape::Highlight { from, to } => {
            let c = o.color.with_alpha(0.38);
            p.line(xf.p(*from), xf.p(*to), o.width * HIGHLIGHT_PER_WIDTH * k, c);
        }
        Shape::Text { at, text } => {
            let f = text_font(o, k);
            let (x, y) = xf.p(*at);
            let shown = if text.is_empty() && caret { " " } else { text.as_str() };
            let (tw, th) = p.text_at(x, y, shown, f, o.color);
            if caret {
                let lines = text.split('\n').count().max(1) as f32;
                let lh = th / lines;
                let last = text.rsplit('\n').next().unwrap_or("");
                let lw = if last.is_empty() { 0.0 } else { p.measure(last, f).0 };
                p.rect(x + lw + 1.0, y + lh * (lines - 1.0) + lh * 0.12, (f.size / 14.0).max(1.5), lh * 0.76, o.color);
            }
            return Some((tw, th));
        }
        Shape::Number { at, n } => {
            let (cx, cy) = xf.p(*at);
            let r = o.width * MARKER_PER_WIDTH * k;
            p.rrect(cx - r, cy - r, 2.0 * r, 2.0 * r, r, o.color);
            let f = Font { family: TEXT_FAMILY, size: r * 1.15, weight: 700 };
            let label = n.to_string();
            let (tw, th) = p.measure(&label, f);
            p.text_at(cx - tw / 2.0, cy - th / 2.0, &label, f, on_color(o.color));
        }
        Shape::Pixelate { r } => pixelate(p, *r, xf, src, unit),
    }
    None
}

/// Coarse blocks, averaged from the original pixels, aligned to a grid from the image origin.
fn pixelate(p: &mut dyn Paint, r: [f32; 4], xf: Xf, src: &Src, unit: f32) {
    let b = block(unit) as i64;
    let x0 = (r[0].max(0.0) as i64).div_euclid(b) * b;
    let y0 = (r[1].max(0.0) as i64).div_euclid(b) * b;
    let x1 = ((r[0] + r[2]).min(src.w as f32).ceil() as i64).min(src.w as i64);
    let y1 = ((r[1] + r[3]).min(src.h as f32).ceil() as i64).min(src.h as i64);
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let (bx1, by1) = ((x + b).min(src.w as i64), (y + b).min(src.h as i64));
            let mut acc = [0u64; 3];
            let mut n = 0u64;
            for yy in y..by1 {
                let row = (yy as usize) * src.w as usize * 4;
                for xx in x..bx1 {
                    let i = row + xx as usize * 4;
                    acc[0] += src.px[i] as u64;
                    acc[1] += src.px[i + 1] as u64;
                    acc[2] += src.px[i + 2] as u64;
                    n += 1;
                }
            }
            if n > 0 {
                let c = Rgba((acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8, 255);
                let q = xf.r([x as f32, y as f32, (bx1 - x) as f32, (by1 - y) as f32]);
                // Snap to whole units so neighbouring blocks leave no seams.
                let (qx, qy) = (q[0].floor(), q[1].floor());
                p.rect(qx, qy, (q[0] + q[2]).ceil() - qx, (q[1] + q[3]).ceil() - qy, c);
            }
            x += b;
        }
        y += b;
    }
}

/// Pixelations first (they cover pixels), then everything else in order. Returns the text
/// boxes in image px: (object index, width, height).
pub fn draw_doc(p: &mut dyn Paint, objs: &[Obj], xf: Xf, src: &Src, unit: f32, editing: Option<usize>) -> Vec<(usize, f32, f32)> {
    for o in objs.iter().filter(|o| matches!(o.shape, Shape::Pixelate { .. })) {
        draw_obj(p, o, xf, src, unit, false);
    }
    let mut boxes = Vec::new();
    for (i, o) in objs.iter().enumerate().filter(|(_, o)| !matches!(o.shape, Shape::Pixelate { .. })) {
        if let Some((w, h)) = draw_obj(p, o, xf, src, unit, editing == Some(i)) {
            boxes.push((i, w / xf.k, h / xf.k));
        }
    }
    boxes
}

impl Paint for luneo_render::Canvas<'_> {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba) {
        luneo_render::Canvas::rect(self, x, y, w, h, c)
    }
    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        // The picture is the same in every theme, as the export draws it.
        let was = self.square(false);
        luneo_render::Canvas::rrect(self, x, y, w, h, r, c);
        self.square(was);
    }
    fn border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba) {
        // The picture is the same in every theme, as the export draws it.
        let was = self.square(false);
        luneo_render::Canvas::border(self, x, y, w, h, r, bw, c);
        self.square(was);
    }
    fn line(&mut self, a: (f32, f32), b: (f32, f32), w: f32, c: Rgba) {
        luneo_render::Canvas::line(self, a.0, a.1, b.0, b.1, w, c)
    }
    fn polyline(&mut self, pts: &[(f32, f32)], w: f32, c: Rgba) {
        // Opaque strokes: overlapping capsules look like round joins.
        match pts {
            [] => {}
            [a] => luneo_render::Canvas::line(self, a.0, a.1, a.0, a.1, w, c),
            _ => {
                for s in pts.windows(2) {
                    luneo_render::Canvas::line(self, s[0].0, s[0].1, s[1].0, s[1].1, w, c);
                }
            }
        }
    }
    fn triangle(&mut self, p: [(f32, f32); 3], c: Rgba) {
        luneo_render::Canvas::triangle(self, p, c)
    }
    fn text_at(&mut self, x: f32, top: f32, text: &str, f: Font, c: Rgba) -> (f32, f32) {
        luneo_render::Canvas::text_at(self, x, top, text, f, c, None, 1.25)
    }
    fn measure(&mut self, text: &str, f: Font) -> (f32, f32) {
        // Lay out without drawing: alpha 0 skips nothing in text, so measure line by line.
        let w = text.split('\n').map(|l| luneo_render::Canvas::measure(self, l, f)).fold(0.0, f32::max);
        (w, text.split('\n').count().max(1) as f32 * f.size * 1.25)
    }
}
