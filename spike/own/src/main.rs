//! Variant A: own renderer (tiny-skia for shapes, cosmic-text + swash for text).

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, fontdb};
use spike_common::{
    ICON_BATTERY, ICON_SHIELD, ICON_WIFI, Model, Painter, Palette, Rgba, Surf, Theme, palette,
};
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

/// Text style in logical units.
#[derive(Clone, Copy)]
struct Font {
    family: &'static str,
    size: f32,
    bold: bool,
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

    /// Logical width of a single line of text.
    fn measure(&mut self, text: &str, f: Font) -> f32 {
        let buf = self.layout(text, f, None, 1.3);
        buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max) / self.s
    }

    /// Draws text with the top of its first line box at `top`. Returns (width, height) logical.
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

    /// Single line centred vertically on `cy`; returns logical width.
    fn text(&mut self, x: f32, cy: f32, text: &str, f: Font, c: Rgba) -> f32 {
        self.text_at(x, cy - f.size * 1.3 / 2.0, text, f, c, None, 1.3).0
    }
}

fn ui(p: &Palette, size: f32, bold: bool) -> Font {
    Font { family: p.font_ui, size, bold }
}
fn num(p: &Palette, size: f32, bold: bool) -> Font {
    Font { family: p.font_num, size, bold }
}
fn icon(size: f32) -> Font {
    Font { family: "JetBrainsMono Nerd Font", size, bold: false }
}

fn label(p: &Palette, t: &str) -> String {
    if p.label_upper { t.to_uppercase() } else { t.to_string() }
}

fn paint_strip(c: &mut Canvas, m: &Model, p: &Palette, w: f32, h: f32) {
    if p.ember_forms {
        c.rect(0.0, 0.0, w, h, p.surface);
        c.rect(0.0, h - 1.0, w, 1.0, p.line);
    } else {
        c.rrect(0.0, 0.0, w, h, p.radius, p.surface);
        c.rrect_border(0.0, 0.0, w, h, p.radius, 1.0, p.line);
    }
    let cy = h / 2.0;

    // Workspaces (left)
    let mut x = 8.0;
    for ws in &m.workspaces {
        let nf = num(p, p.fs_body, ws.current);
        let tf = ui(p, p.fs_body, ws.current);
        let n = ws.num.to_string();
        let name_w = if ws.name.is_empty() { 0.0 } else { 6.0 + c.measure(ws.name, tf) };
        let item_w = 20.0 + c.measure(&n, nf) + name_w;
        let (ncol, tcol) = if ws.current {
            (p.active, p.active)
        } else if ws.has_windows {
            (p.muted, p.text)
        } else {
            (p.faint, p.muted)
        };
        if ws.current {
            if p.ember_forms {
                c.rect(x, h - 6.0, item_w, 2.0, p.active);
            } else {
                c.rrect(x, cy - 13.0, item_w, 26.0, p.radius * 0.7, p.surface_hi);
            }
        }
        let tx = x + 10.0 + c.text(x + 10.0, cy, &n, nf, ncol);
        if !ws.name.is_empty() {
            c.text(tx + 6.0, cy, ws.name, tf, tcol);
        }
        x += item_w + 4.0;
    }

    // Clock (centre)
    let cf = num(p, p.fs_body, true);
    let cw = c.measure(&m.clock, cf);
    c.text((w - cw) / 2.0, cy, &m.clock, cf, if p.ember_forms { p.accent } else { p.text });

    // System (right), laid out right to left
    let mut x = w - 14.0;
    let bat = format!("{}%", m.battery);
    let bf = num(p, p.fs_body, false);
    x -= c.measure(&bat, bf);
    c.text(x, cy, &bat, bf, p.muted);
    for (ic, step) in [(ICON_BATTERY, 22.0), (ICON_WIFI, 30.0), (ICON_SHIELD, 30.0)] {
        x -= step;
        c.text(x, cy, ic, icon(16.0), p.muted);
    }
    for meter in m.meters.iter().rev() {
        x -= 14.0 + 34.0;
        c.rrect(x, cy - 2.0, 34.0, 4.0, 2.0, p.line_strong);
        let fill = if meter.hot { p.warn } else if p.ember_forms { p.accent } else { p.text };
        c.rrect(x, cy - 2.0, 34.0 * meter.value, 4.0, 2.0, fill);
        let lf = ui(p, p.fs_small, true);
        x -= 5.0 + c.measure(meter.label, lf);
        c.text(x, cy, meter.label, lf, if meter.hot { p.warn } else { p.text });
    }
}

/// Button right-aligned at `right`; returns its left edge.
fn button(c: &mut Canvas, p: &Palette, right: f32, cy: f32, t: &str, primary: bool) -> f32 {
    let f = ui(p, p.fs_small, primary);
    let bw = c.measure(t, f) + 20.0;
    let bh = 24.0;
    let x = right - bw;
    if primary {
        c.rrect(x, cy - bh / 2.0, bw, bh, p.radius.min(8.0), p.accent);
    } else {
        c.rrect_border(x, cy - bh / 2.0, bw, bh, p.radius.min(8.0), 1.0, p.line_strong);
    }
    c.text(x + 10.0, cy, t, f, if primary { p.on_accent } else { p.text });
    x
}

fn paint_column(c: &mut Canvas, m: &Model, p: &Palette, w: f32, h: f32) {
    c.rrect(0.0, 0.0, w, h, p.radius, p.surface);
    c.rrect_border(0.0, 0.0, w, h, p.radius, 1.0, p.line);
    let pad = p.pad;
    let lf = ui(p, p.fs_label, false);
    let mut y = pad + 8.0;

    c.text(pad, y, &label(p, "Needs you"), lf, p.muted);
    y += 10.0;
    for need in &m.needs {
        let cy = y + 22.0;
        c.text(pad, cy, need.icon, icon(18.0), p.accent);
        c.text(pad + 28.0, cy - 9.0, need.title, ui(p, p.fs_body, false), p.text);
        c.text(pad + 28.0, cy + 9.0, need.detail, num(p, p.fs_small, false), p.muted);
        button(c, p, w - pad, cy, need.action, false);
        y += 46.0;
    }
    y += 6.0;
    c.rect(0.0, y, w, 1.0, p.line);
    y += 18.0;

    c.text(pad, y, &label(p, "Notifications"), lf, p.muted);
    let sf = ui(p, p.fs_small, false);
    let caw = c.measure("Clear all", sf);
    c.text(w - pad - caw, y, "Clear all", sf, p.muted);
    y += 10.0;

    for (i, n) in m.notifs.iter().enumerate() {
        if i > 0 {
            c.rect(pad, y, w - 2.0 * pad, 1.0, p.line);
        }
        c.alpha = if n.old { 0.6 } else { 1.0 };
        let top = y + 10.0;
        c.rrect(pad, top, 34.0, 34.0, p.radius, p.surface_hi);
        c.text(pad + 9.0, top + 17.0, n.icon, icon(16.0), if n.old { p.muted } else { p.accent });
        let tx = pad + 34.0 + 12.0;
        c.text(tx, top + 9.0, n.title, ui(p, p.fs_body, true), p.text);
        let mf = ui(p, p.fs_label, false);
        let meta = label(p, n.meta);
        let mw = c.measure(&meta, mf);
        c.text(w - pad - mw, top + 9.0, &meta, mf, p.muted);
        let (_, bh) = c.text_at(tx, top + 20.0, n.body, ui(p, p.fs_body, false), p.text, Some(w - tx - pad), 1.4);
        let mut bottom = top + 20.0 + bh;
        if !n.old {
            let cy = bottom + 20.0;
            let later_x = button(c, p, w - pad, cy, "Later", false);
            button(c, p, later_x - 6.0, cy, "Reply", true);
            bottom = cy + 12.0;
        }
        c.alpha = 1.0;
        y = bottom + 10.0;
    }
}

impl Painter for Own {
    fn paint(&mut self, which: Surf, model: &Model, theme: Theme, w: u32, h: u32, scale: f64, rgba: &mut [u8]) {
        let Some(px) = PixmapMut::from_bytes(rgba, w, h) else { return };
        let s = scale as f32;
        let p = palette(theme);
        let mut c = Canvas { px, s, fonts: &mut self.fonts, glyphs: &mut self.glyphs, alpha: 1.0 };
        let (lw, lh) = (w as f32 / s, h as f32 / s);
        match which {
            Surf::Strip => paint_strip(&mut c, model, &p, lw, lh),
            Surf::Column => paint_column(&mut c, model, &p, lw, lh),
        }
    }
}

fn main() {
    spike_common::run("own", Own::new());
}
