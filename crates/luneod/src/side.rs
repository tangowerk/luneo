//! Side column of the info panel (M10), left of the column: minimized windows as rows with a
//! snapshot, then the lookup (binds, palette prefixes, overlay keys). Shown with the panel.

use luneo_render::Canvas;

use crate::lookup::{self, Group, Row};
use crate::minimize::Min;
use crate::panel::{self, COL_W, Hit, Hits};
use crate::theme::Theme;

const THUMB_W: f32 = 112.0;
const THUMB_H: f32 = 70.0;
const MIN_ROW: f32 = THUMB_H + 12.0;
const ROW: f32 = 24.0;
const GROUP_ROW: f32 = 22.0;
const QUERY_H: f32 = 30.0;
const FOOT: f32 = 30.0;

#[derive(Default)]
pub struct State {
    /// Keyboard focus is here (else on the column).
    pub focus: bool,
    /// Selection over minimized rows, then the filtered lookup rows.
    pub sel: usize,
    pub query: String,
    /// First lookup row shown.
    pub scroll: usize,
    pub groups: Vec<Group>,
    /// Lookup rows that fit last time (for keeping the selection visible).
    pub fits: usize,
}

/// What the side column paints.
pub struct View<'a> {
    pub min: &'a [Min],
    pub icons: Vec<Option<u64>>,
    pub st: &'a State,
    /// Keyboard mode (selection and caret shown).
    pub keyboard: bool,
}

/// Selected lookup row (filtered), if the selection is in the lookup.
pub fn selected_row<'a>(st: &'a State, n_min: usize) -> Option<&'a Row> {
    let rows = lookup::filter(&st.groups, &st.query);
    st.sel.checked_sub(n_min).and_then(|i| rows.get(i).map(|r| r.1))
}

/// Chips of a row: their total width.
fn chips_w(c: &mut Canvas, t: &Theme, keys: &[String]) -> f32 {
    let f = panel::num(t, t.fs_label, false);
    keys.iter().map(|k| c.measure(k, f) + 10.0 + 4.0).sum::<f32>() - 4.0
}

/// Key chips right-aligned at `right`.
fn chips(c: &mut Canvas, t: &Theme, keys: &[String], right: f32, cy: f32) {
    let f = panel::num(t, t.fs_label, false);
    let total = chips_w(c, t, keys);
    let mut x = right - total;
    let r = (t.radius * 0.4).min(4.0);
    for k in keys {
        let w = c.measure(k, f) + 10.0;
        c.rrect(x, cy - 9.0, w, 18.0, r, t.surface_2);
        c.border(x, cy - 9.0, w, 18.0, r, t.border, t.line_strong);
        c.rect(x + r, cy + 8.0, w - 2.0 * r, 1.0, t.line_strong);
        c.text(x + 5.0, cy, k, f, t.muted);
        x += w + 4.0;
    }
}

/// One minimized window row. Returns its height.
fn min_row(c: &mut Canvas, t: &Theme, m: &Min, icon: Option<u64>, x: f32, y: f32, w: f32) -> f32 {
    let pad = t.pad;
    let (tx, ty) = (x + pad, y + 6.0);
    let r = (t.radius * 0.5).min(8.0);
    c.rrect(tx, ty, THUMB_W, THUMB_H, r, t.surface_2);
    if !m.snap.is_some_and(|k| c.image(tx, ty, THUMB_W, THUMB_H, r, k)) {
        let s = 30.0;
        panel::app_icon(c, t, tx + (THUMB_W - s) / 2.0, ty + (THUMB_H - s) / 2.0, s, icon, &m.class);
    }
    c.border(tx, ty, THUMB_W, THUMB_H, r, t.border, t.line);
    let mx = tx + THUMB_W + 10.0;
    let mw = x + w - pad - mx;
    let cy = y + MIN_ROW / 2.0;
    panel::app_icon(c, t, mx, cy - 10.0 - 9.0, 18.0, icon, &m.class);
    let tf = panel::ui(t, t.fs_body, false);
    let title = if m.title.is_empty() { m.class.clone() } else { m.title.clone() };
    let tl = panel::fit(c, &title, tf, mw - 24.0);
    c.text(mx + 24.0, cy - 10.0, &tl, tf, t.text);
    let sub = if m.from.is_empty() { m.class.clone() } else { format!("{} · from ws {}", m.class, m.from) };
    let sf = panel::num(t, t.fs_small, false);
    let sl = panel::fit(c, &sub, sf, mw);
    c.text(mx, cy + 12.0, &sl, sf, t.muted);
    MIN_ROW
}

/// Paints the side box at (x, y); returns its height and hits. `max_h` bounds it; the lookup
/// fills the rest. Updates `fits` (lookup rows shown) through the returned value.
pub fn paint(c: &mut Canvas, t: &Theme, v: &View, x: f32, y: f32, max_h: f32, vis: f32) -> (f32, Hits, usize) {
    let mut hits = Hits::default();
    panel::enter(c, t, vis);
    let w = COL_W;
    let pad = t.pad;
    let start = c.mark();
    let lf = panel::ui(t, t.fs_label, false);
    let sf = panel::ui(t, t.fs_small, false);
    let mut cy = y;
    let n_min = v.min.len();
    let sel = (v.keyboard && v.st.focus).then_some(v.st.sel);

    if n_min > 0 {
        cy += pad + 8.0;
        c.text(x + pad, cy, &panel::label(t, "Minimized"), lf, t.muted);
        let n = n_min.to_string();
        let nf = panel::num(t, t.fs_label, false);
        let nw = c.measure(&n, nf);
        c.text(x + w - pad - nw, cy, &n, nf, t.faint);
        cy += 8.0;
        // At most half the box for minimized windows.
        let room = ((max_h / 2.0 - (cy - y)) / MIN_ROW).floor().max(1.0) as usize;
        let first = sel.filter(|s| *s < n_min).map_or(0, |s| s.saturating_sub(room - 1));
        for (i, m) in v.min.iter().enumerate().skip(first).take(room) {
            let mk = c.mark();
            let h = min_row(c, t, m, v.icons.get(i).copied().flatten(), x, cy, w);
            if sel == Some(i) {
                panel::selection(c, t, mk, x, cy, w, h);
            }
            hits.push(x, cy, w, h, Hit::Restore(m.address.clone()));
            cy += h;
        }
        if n_min > room {
            c.text(x + pad, cy + 8.0, &format!("+{} more", n_min - room), sf, t.muted);
            cy += 20.0;
        }
        cy += 6.0;
        c.rect(x, cy, w, t.border, t.line);
    }

    // Lookup
    let rows = lookup::filter(&v.st.groups, &v.st.query);
    let total = lookup::count(&v.st.groups);
    cy += 18.0;
    c.text(x + pad, cy, &panel::label(t, "Lookup"), lf, t.muted);
    let cnt = if v.st.query.is_empty() { format!("{total} entries") } else { format!("{} of {total}", rows.len()) };
    let nf = panel::num(t, t.fs_label, false);
    let cw = c.measure(&cnt, nf);
    c.text(x + w - pad - cw, cy, &cnt, nf, t.faint);
    cy += 12.0;
    let qr = t.radius_pill.min(QUERY_H / 2.0);
    c.rrect(x + pad, cy, w - 2.0 * pad, QUERY_H, qr, t.surface_2);
    c.border(x + pad, cy, w - 2.0 * pad, QUERY_H, qr, t.border, t.line_strong);
    let qcy = cy + QUERY_H / 2.0;
    c.text(x + pad + 10.0, qcy, "\u{f0349}", panel::icon(14.0), t.muted);
    let qx = x + pad + 30.0;
    let bf = panel::ui(t, t.fs_small + 1.0, false);
    if v.st.query.is_empty() {
        c.text(qx, qcy, "Type to filter binds, prefixes, keys…", bf, t.faint);
        if v.keyboard && v.st.focus {
            c.rect(qx - 2.0, qcy - 8.0, 1.0, 16.0, t.accent);
        }
    } else {
        let qw = c.measure(&v.st.query, bf);
        c.text(qx, qcy, &v.st.query, bf, t.text);
        if v.keyboard {
            c.rect(qx + qw + 1.0, qcy - 8.0, 1.0, 16.0, t.accent);
        }
    }
    cy += QUERY_H + 6.0;

    let limit = y + max_h - FOOT;
    let scroll = v.st.scroll.min(rows.len().saturating_sub(1));
    let mut shown = 0;
    let mut last_group = "";
    let rf = panel::ui(t, t.fs_small + 1.0, false);
    for (i, (g, r)) in rows.iter().enumerate().skip(scroll) {
        let need = ROW + if *g != last_group { GROUP_ROW } else { 0.0 };
        if cy + need > limit {
            break;
        }
        if *g != last_group {
            c.text(x + pad, cy + GROUP_ROW / 2.0 + 2.0, &panel::label(t, g), lf, t.faint);
            cy += GROUP_ROW;
            last_group = g;
        }
        let mk = c.mark();
        let rcy = cy + ROW / 2.0;
        let kw = chips_w(c, t, &r.keys);
        let name_w = w - 2.0 * pad - kw - 10.0 - if r.focus { 18.0 } else { 0.0 };
        let nl = panel::fit(c, &r.name, rf, name_w);
        highlighted(c, t, &nl, &v.st.query, x + pad, rcy, rf);
        if r.focus {
            let nw = c.measure(&nl, rf);
            c.text(x + pad + nw + 6.0, rcy, "\u{f0450}", panel::icon(12.0), t.accent);
        }
        chips(c, t, &r.keys, x + w - pad, rcy);
        if sel == Some(n_min + i) {
            panel::selection(c, t, mk, x, cy, w, ROW);
        }
        hits.push(x, cy, w, ROW, Hit::Bind(i));
        cy += ROW;
        shown += 1;
    }
    if rows.is_empty() {
        c.text(x + pad, cy + ROW / 2.0, "No match", rf, t.muted);
        cy += ROW;
    }
    // Footer
    let more = rows.len().saturating_sub(scroll + shown);
    let fill = more > 0 || scroll > 0;
    if fill {
        cy = cy.max(limit);
    }
    cy += 4.0;
    c.rect(x, cy, w, t.border, t.line);
    let fcy = cy + (FOOT - 4.0) / 2.0;
    let ff = panel::ui(t, t.fs_label, false);
    let hint = if !v.keyboard {
        "Super+Space: keyboard"
    } else if v.st.query.is_empty() {
        "Type to filter · Enter runs"
    } else {
        "Enter runs · Esc clears"
    };
    c.text(x + pad, fcy, hint, ff, t.faint);
    if more > 0 {
        let m = format!("↓ {more} more");
        let mw = c.measure(&m, ff);
        c.text(x + w - pad - mw, fcy, &m, ff, t.faint);
    }
    cy += FOOT - 4.0;

    let h = (cy - y).ceil();
    c.under(start, |c| {
        panel::shadow(c, t, x, y, w, h, t.radius);
        c.rrect(x, y, w, h, t.radius, t.surface);
        c.border(x, y, w, h, t.radius, t.border, t.line);
        if t.strip_inset == 0.0 {
            c.rect(x + t.border, y, w - 2.0 * t.border, t.border, t.surface);
        }
    });
    panel::leave(c);
    (h, hits, shown)
}

/// Text with the first case-insensitive match of `q` in the accent colour.
fn highlighted(c: &mut Canvas, t: &Theme, s: &str, q: &str, x: f32, cy: f32, f: luneo_render::Font) {
    let q = q.trim();
    let lower = s.to_lowercase();
    // Byte offsets only line up when lower-casing kept the length.
    let at = (!q.is_empty() && lower.len() == s.len()).then(|| lower.find(&q.to_lowercase())).flatten();
    let Some(i) = at.filter(|i| s.is_char_boundary(*i) && s.is_char_boundary(i + q.len())) else {
        c.text(x, cy, s, f, t.text);
        return;
    };
    let (a, rest) = s.split_at(i);
    let (m, b) = rest.split_at(q.len());
    c.text(x, cy, a, f, t.text);
    let x2 = x + c.measure(a, f);
    c.text(x2, cy, m, f, t.accent);
    let x3 = x2 + c.measure(m, f);
    c.text(x3, cy, b, f, t.text);
}
