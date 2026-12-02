//! Info panel layout shared by all renderers, so every variant draws exactly the same thing.
//! Coordinates are logical pixels; the renderer scales.

use crate::{ICON_BATTERY, ICON_SHIELD, ICON_WIFI, Model, Palette, Rgba};

/// Text style in logical units.
#[derive(Clone, Copy)]
pub struct Font {
    pub family: &'static str,
    pub size: f32,
    pub bold: bool,
}

/// Drawing primitives a renderer provides.
pub trait Draw {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba);
    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba);
    /// Outline of width `bw` inside the rounded rect.
    #[allow(clippy::too_many_arguments)]
    fn rrect_border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba);
    /// Logical width of a single line of text.
    fn measure(&mut self, text: &str, f: Font) -> f32;
    /// Draws text with the top of its first line box at `top`. Returns (width, height) logical.
    #[allow(clippy::too_many_arguments)]
    fn text_at(&mut self, x: f32, top: f32, text: &str, f: Font, c: Rgba, wrap: Option<f32>, line_h: f32) -> (f32, f32);
    /// Global opacity multiplier (old notifications).
    fn set_alpha(&mut self, a: f32);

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

pub fn paint_strip(c: &mut impl Draw, m: &Model, p: &Palette, w: f32, h: f32) {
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
fn button(c: &mut impl Draw, p: &Palette, right: f32, cy: f32, t: &str, primary: bool) -> f32 {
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

pub fn paint_column(c: &mut impl Draw, m: &Model, p: &Palette, w: f32, h: f32) {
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
        c.set_alpha(if n.old { 0.6 } else { 1.0 });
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
        c.set_alpha(1.0);
        y = bottom + 10.0;
    }
}


/// Paints one surface; `SPIKE_TEXT_SAMPLE` replaces the column with a text sample
/// (11–14 px, mono and sans, regular and bold) for comparing text rendering.
pub fn paint_surface(c: &mut impl Draw, which: crate::Surf, m: &Model, p: &Palette, w: f32, h: f32) {
    match which {
        crate::Surf::Strip => paint_strip(c, m, p, w, h),
        crate::Surf::Column if std::env::var_os("SPIKE_TEXT_SAMPLE").is_some() => paint_text_sample(c, p, w, h),
        crate::Surf::Column => paint_column(c, m, p, w, h),
    }
}

fn paint_text_sample(c: &mut impl Draw, p: &Palette, w: f32, h: f32) {
    c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 255));
    let mut y = 10.0;
    for size in [11.0, 12.0, 13.0, 14.0] {
        for family in ["JetBrainsMono Nerd Font", "Adwaita Sans"] {
            for bold in [false, true] {
                let f = Font { family, size, bold };
                c.text_at(10.0, y, "Move the call to 3 pm? ~/luneo 0:42 · Wg", f, p.text, None, 1.3);
                y += size * 1.3 + 3.0;
            }
        }
        y += 4.0;
    }
}
