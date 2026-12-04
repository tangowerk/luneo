//! Info panel painting: top strip (workspaces, clock, load, network, battery), right column
//! (needs + notices), incoming toasts and the closed-state marker (M1 mockup,
//! docs/design-tokens.md). Pure layout; surfaces and state live in `app`/`ui`.

use luneo_render::{Canvas, Font, Rgba, SpanStyle};

use crate::items::{self, Item, Kind, Urgency};
use crate::status::Load;
use crate::sysbus::{NetKind, SysState};
use crate::theme::{ICON_FONT, Theme};

pub const STRIP_H: f32 = 36.0;
pub const COL_W: f32 = 380.0;
/// Strip → column distance.
const COL_GAP: f32 = 8.0;
/// Toasts sit a bit higher than the column (no strip above them).
const TOAST_TOP: f32 = 30.0;
const TOAST_GAP: f32 = 8.0;
/// Tallest notification preview image.
const PREVIEW_MAX_H: f32 = 160.0;
/// Room kept free below the column.
const COL_BOTTOM: f32 = 72.0;

const I_BAT_ALERT: &str = "\u{f0083}";
const I_BAT_CHARGING: &str = "\u{f0084}";
const I_WIFI: [&str; 5] = ["\u{f092f}", "\u{f091f}", "\u{f0922}", "\u{f0925}", "\u{f0928}"];
const I_WIFI_OFF: &str = "\u{f05aa}";
const I_ETHERNET: &str = "\u{f0200}";
const I_LAN_OFF: &str = "\u{f0319}";
const I_VPN: &str = "\u{f0483}";
const I_VPN_OFF: &str = "\u{f099e}";
const I_CPU: &str = "\u{f061a}";
const I_MEM: &str = "\u{f035b}";
const I_BELL: &str = "\u{f009a}";
const I_AGENT: &str = "\u{f06a9}";
const I_CLOSE: &str = "\u{f0156}";
const I_BELL_OFF: &str = "\u{f009b}";
/// Body text shown per notification (characters).
const BODY_MAX: usize = 320;

/// Battery icon for a percentage (md-battery_10 … md-battery).
fn battery_icon(p: u8, charging: bool) -> String {
    if charging {
        return I_BAT_CHARGING.into();
    }
    if p <= 5 {
        return I_BAT_ALERT.into();
    }
    let step = ((p as u32 + 5) / 10).clamp(1, 10);
    char::from_u32(if step == 10 { 0xf0079 } else { 0xf007a + step - 1 }).map_or_else(String::new, String::from)
}

fn item_icon(it: &Item) -> &'static str {
    match it.source.as_str() {
        "battery" => I_BAT_ALERT,
        "network" => I_LAN_OFF,
        "vpn" => I_VPN_OFF,
        "load" if it.id.ends_with("memory") => I_MEM,
        "load" => I_CPU,
        s if s.contains("agent") || s.contains("claude") => I_AGENT,
        _ => I_BELL,
    }
}

/// What a click at a spot means.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Workspace(i64),
    Item(String),
    Dismiss(String),
    ClearAll,
    /// Marker: open the panel.
    Open,
    /// Palette list row (index into the shown list).
    Row(usize),
    /// Notification action button (item id, action key).
    Action(String, String),
    /// Reply button of a notification.
    Reply(String),
    /// Hyperlink in a notification body.
    Link(String),
    /// Entry of the open notification menu.
    Menu(usize),
    /// Media row button.
    Media(crate::media::Cmd),
    /// Agent pill: show the hidden test monitor previews.
    Preview,
    /// Side column: restore a minimized window (address).
    Restore(String),
    /// Side column: lookup row (index into the filtered rows).
    Bind(usize),
}

/// Per-row interaction state of the column (keyboard mode).
#[derive(Default, Clone, Debug)]
pub struct RowUi {
    /// Notification whose menu is open: (item id, entry labels, selected entry).
    pub menu: Option<(String, Vec<String>, usize)>,
    /// Inline reply being typed: (item id, text).
    pub reply: Option<(String, String)>,
    /// Active media player (media row on top).
    pub media: Option<crate::media::View>,
}

#[derive(Default, Clone, Debug)]
pub struct Hits(Vec<([f32; 4], Hit)>);

impl Hits {
    pub fn push(&mut self, x: f32, y: f32, w: f32, h: f32, hit: Hit) {
        self.0.push(([x, y, w, h], hit));
    }
    /// Region below all others (picked only where nothing else is).
    pub fn push_under(&mut self, x: f32, y: f32, w: f32, h: f32, hit: Hit) {
        self.0.insert(0, ([x, y, w, h], hit));
    }
    /// Last (topmost) region containing the point.
    pub fn at(&self, x: f32, y: f32) -> Option<&Hit> {
        self.0.iter().rev().find(|(r, _)| x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]).map(|(_, h)| h)
    }
}

/// Shadow room around a box: (side, top, below).
pub fn shadow_room(t: &Theme) -> (f32, f32, f32) {
    match t.shadow {
        Some(s) => (s.blur * 0.6, (s.blur * 0.6 - s.dy).max(0.0), s.blur * 0.6 + s.dy),
        None => (0.0, 0.0, 0.0),
    }
}

pub(crate) fn shadow(c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, h: f32, r: f32) {
    if let Some(s) = t.shadow {
        c.shadow(x, y + s.dy, w, h, r, s.blur * 0.5, s.color);
    }
}

/// Strip surface height (full output width).
pub fn strip_surface_h(t: &Theme) -> u32 {
    let (_, _, below) = shadow_room(t);
    (t.strip_inset + STRIP_H + below.max(t.motion.enter_y)).ceil() as u32
}

/// Top margin of the column surface and the box position inside it.
pub fn column_top(t: &Theme) -> f32 {
    let (_, top, _) = shadow_room(t);
    (t.strip_inset + STRIP_H + COL_GAP - top).max(0.0)
}

/// Column surface width; the box sits at `shadow side` and ends `strip_inset` before the edge.
pub fn column_surface_w(t: &Theme) -> u32 {
    let (side, _, _) = shadow_room(t);
    (side + COL_W + t.strip_inset).ceil() as u32
}

/// Side column surface (M10): sits left of the column with `COL_GAP` between the boxes.
/// Returns (surface width, right margin).
pub fn side_surface(t: &Theme) -> (u32, i32) {
    let (side, _, _) = shadow_room(t);
    ((2.0 * side + COL_W).ceil() as u32, (t.strip_inset + COL_W + COL_GAP - side).round() as i32)
}

/// Largest column box height on an output of logical height `out_h`.
pub fn column_max_h(t: &Theme, out_h: f32) -> f32 {
    (out_h - column_top(t) - COL_BOTTOM).max(120.0)
}

/// Column box position inside the column surface.
pub fn column_box(t: &Theme) -> (f32, f32) {
    let (side, _, _) = shadow_room(t);
    (side, t.strip_inset + STRIP_H + COL_GAP - column_top(t))
}

/// Toast stack position inside the toast surface.
pub fn toast_box(t: &Theme) -> (f32, f32) {
    let (side, _, _) = shadow_room(t);
    (side, t.strip_inset + TOAST_TOP - toast_top(t))
}

pub fn toast_top(t: &Theme) -> f32 {
    let (_, top, _) = shadow_room(t);
    (t.strip_inset + TOAST_TOP - top).max(0.0)
}

pub(crate) fn label(t: &Theme, s: &str) -> String {
    if t.label_upper { s.to_uppercase() } else { s.to_string() }
}

pub(crate) fn ui(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } }
}

pub(crate) fn num(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_num, size, weight: if strong { t.weight_strong } else { 400 } }
}

pub fn icon(size: f32) -> Font {
    Font { family: ICON_FONT, size, weight: 400 }
}

/// Letter tile for apps without an icon.
pub fn monogram(c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, name: &str) {
    c.rrect(x, y, size, size, (size * 0.28).min(t.radius.max(4.0)), t.surface_hi);
    let letter: String = name.chars().find(|ch| ch.is_alphanumeric()).map(|ch| ch.to_uppercase().collect()).unwrap_or_else(|| "?".into());
    let f = ui(t, (size * 0.46).round(), true);
    let w = c.measure(&letter, f);
    c.text(x + (size - w) / 2.0, y + size / 2.0, &letter, f, t.accent);
}

/// An app icon (image key), or the monogram of `name` while it is missing.
pub fn app_icon(c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, key: Option<u64>, name: &str) {
    if !key.is_some_and(|k| c.image(x, y, size, size, 0.0, k)) {
        monogram(c, t, x, y, size, name);
    }
}

/// Height of a preview image in a text column of width `w`.
fn preview_h(img: &crate::notify::NImage, w: f32) -> f32 {
    (w * img.h as f32 / img.w as f32).clamp(24.0, PREVIEW_MAX_H).round()
}

pub(crate) fn enter(c: &mut Canvas, t: &Theme, vis: f32) {
    c.set_alpha(vis);
    c.set_offset(0.0, -(1.0 - vis) * t.motion.enter_y);
}

pub(crate) fn leave(c: &mut Canvas) {
    c.set_alpha(1.0);
    c.set_offset(0.0, 0.0);
}

// ---------------------------------------------------------------------------------------------
// Strip

#[derive(Clone, Debug)]
pub struct WsView {
    pub id: i64,
    pub label: String,
    pub windows: i64,
    /// Active on its monitor.
    pub active: bool,
    /// Active on the focused monitor.
    pub focused: bool,
}

pub struct StripView<'a> {
    /// Workspaces per monitor, in monitor order.
    pub groups: Vec<Vec<WsView>>,
    pub clock: &'a str,
    pub load: &'a Load,
    pub sys: Option<&'a SysState>,
}

pub fn paint_strip(c: &mut Canvas, t: &Theme, v: &StripView, surface_w: f32, vis: f32) -> Hits {
    let mut hits = Hits::default();
    enter(c, t, vis);
    let inset = t.strip_inset;
    let (x0, y0, w, h) = (inset, inset, surface_w - 2.0 * inset, STRIP_H);
    if inset == 0.0 {
        c.rect(x0, y0, w, h, t.surface);
        c.rect(x0, y0 + h - t.border, w, t.border, t.line);
    } else {
        shadow(c, t, x0, y0, w, h, t.radius);
        c.rrect(x0, y0, w, h, t.radius, t.surface);
        c.border(x0, y0, w, h, t.radius, t.border, t.line);
    }
    let cy = y0 + h / 2.0;

    // Workspaces, grouped per monitor.
    let mut x = x0 + 8.0;
    for (gi, group) in v.groups.iter().enumerate() {
        if gi > 0 {
            c.rect(x + 4.0, cy - 8.0, t.border, 16.0, t.line_strong);
            x += 12.0;
        }
        for ws in group {
            let strong = ws.active;
            let nf = num(t, t.fs_body, strong);
            let tf = ui(t, t.fs_body, strong);
            let n = ws.id.to_string();
            let name_w = if ws.label.is_empty() { 0.0 } else { 6.0 + c.measure(&ws.label, tf) };
            let item_w = 20.0 + c.measure(&n, nf) + name_w;
            let mark = if ws.focused { t.active } else { t.text };
            let (ncol, tcol) = if ws.active {
                (mark, mark)
            } else if ws.windows > 0 {
                (t.muted, t.text)
            } else {
                (t.faint, t.muted)
            };
            if ws.active {
                if t.ws_underline {
                    c.rect(x, y0 + h - 6.0, item_w, 2.0, if ws.focused { t.active } else { t.line_strong });
                } else {
                    let fill = if ws.focused { t.surface_hi } else { t.surface_2 };
                    c.rrect(x, cy - 13.0, item_w, 26.0, t.radius * 0.7, fill);
                }
            }
            let tx = x + 10.0 + c.text(x + 10.0, cy, &n, nf, ncol);
            if !ws.label.is_empty() {
                c.text(tx + 6.0, cy, &ws.label, tf, tcol);
            }
            hits.push(x, y0, item_w, h, Hit::Workspace(ws.id));
            x += item_w + 4.0;
        }
    }
    let ws_end = x;

    // Clock, centred.
    let cf = num(t, t.fs_body, true);
    let cw = c.measure(v.clock, cf);
    let clock_x = (x0 + (w - cw) / 2.0).max(ws_end + 12.0);
    c.text(clock_x, cy, v.clock, cf, if t.accent_figures { t.accent } else { t.text });

    // System, right to left: battery, network, VPN, meters.
    let mut x = x0 + w - 14.0;
    if let Some(b) = v.sys.and_then(|s| s.battery.as_ref()) {
        let s = format!("{}%", b.percent);
        let bf = num(t, t.fs_body, false);
        x -= c.measure(&s, bf);
        let low = !b.plugged && b.percent <= 15;
        let col = if low { t.warn } else { t.muted };
        c.text(x, cy, &s, bf, col);
        x -= 22.0;
        c.text(x, cy, &battery_icon(b.percent, b.charging), icon(16.0), col);
        x -= 14.0;
    }
    if let Some(n) = v.sys.and_then(|s| s.net.as_ref()) {
        let (ic, col) = match (n.connected(), n.kind) {
            (true, NetKind::Wifi) => {
                let i = n.strength.map_or(4, |s| ((s as usize + 12) / 25).clamp(1, 4));
                (I_WIFI[i], t.muted)
            }
            (true, _) => (I_ETHERNET, t.muted),
            (false, NetKind::Wifi) => (I_WIFI_OFF, t.warn),
            (false, _) => (I_LAN_OFF, if n.unknown() { t.faint } else { t.warn }),
        };
        x -= 18.0;
        c.text(x, cy, ic, icon(16.0), col);
        x -= 12.0;
    }
    if v.sys.is_some_and(|s| s.vpns.iter().any(|v| v.up)) {
        x -= 18.0;
        c.text(x, cy, I_VPN, icon(16.0), t.accent);
        x -= 12.0;
    }
    let mut meters = vec![("C", v.load.cpu.value), ("R", v.load.ram.value)];
    if let Some(g) = v.load.gpu {
        meters.push(("G", g.value));
    }
    for (name, value) in meters.into_iter().rev() {
        let hot = value >= 0.85;
        x -= 34.0;
        let tr = t.radius_pill.min(2.0);
        c.rrect(x, cy - 2.0, 34.0, 4.0, tr, t.line_strong);
        let fill = if hot { t.warn } else if t.accent_figures { t.accent } else { t.text };
        if value > 0.0 {
            c.rrect(x, cy - 2.0, (34.0 * value).max(2.0), 4.0, tr, fill);
        }
        let lf = ui(t, t.fs_small, true);
        x -= 5.0 + c.measure(name, lf);
        c.text(x, cy, name, lf, if hot { t.warn } else { t.text });
        x -= 14.0;
    }
    leave(c);
    hits
}

// ---------------------------------------------------------------------------------------------
// Column

/// Small text button right-aligned at `right`; returns its left edge.
fn button(c: &mut Canvas, t: &Theme, right: f32, cy: f32, s: &str, primary: bool) -> f32 {
    let f = ui(t, t.fs_small, primary);
    let bw = c.measure(s, f) + 20.0;
    let bh = 24.0;
    let x = right - bw;
    let r = (t.radius * 0.7).min(8.0);
    if primary {
        c.rrect(x, cy - bh / 2.0, bw, bh, r, t.accent);
    } else {
        c.rrect(x, cy - bh / 2.0, bw, bh, r, t.surface_2);
        c.border(x, cy - bh / 2.0, bw, bh, r, t.border, t.line_strong);
    }
    c.text(x + 10.0, cy, s, f, if primary { t.on_accent } else { t.text });
    x
}

/// Close glyph right-aligned at `right`; returns (left edge, hit rect).
fn close_glyph(c: &mut Canvas, t: &Theme, right: f32, cy: f32) -> (f32, [f32; 4]) {
    let x = right - 14.0;
    c.text(x, cy, I_CLOSE, icon(14.0), t.muted);
    (x, [x - 6.0, cy - 12.0, 26.0, 24.0])
}

/// One `needs` row (46 px). Returns its height.
fn needs_row(c: &mut Canvas, t: &Theme, it: &Item, x: f32, y: f32, w: f32, hits: &mut Hits) -> f32 {
    let pad = t.pad;
    let rh = 46.0;
    let cy = y + rh / 2.0;
    let urgent = it.urgency == Urgency::Urgent;
    c.text(x + pad, cy, item_icon(it), icon(18.0), if urgent { t.warn } else { t.accent });
    let mut right = x + w - pad;
    hits.push(x, y, w, rh, Hit::Item(it.id.clone()));
    if it.dismissable {
        let (l, r) = close_glyph(c, t, right, cy);
        hits.push(r[0], r[1], r[2], r[3], Hit::Dismiss(it.id.clone()));
        right = l - 10.0;
    }
    if it.target.is_some() {
        right = button(c, t, right, cy, it.action.as_deref().unwrap_or("Jump"), false) - 10.0;
    }
    let tx = x + pad + 28.0;
    let _ = right;
    let title_col = if urgent { t.warn } else { t.text };
    if it.body.is_empty() {
        c.text(tx, cy, &it.title, ui(t, t.fs_body, false), title_col);
    } else {
        c.text(tx, cy - 9.0, &it.title, ui(t, t.fs_body, false), title_col);
        c.text(tx, cy + 9.0, &it.body, num(t, t.fs_small, false), t.muted);
    }
    rh
}

/// `s` shortened with "…" to fit `max_w`.
pub(crate) fn fit(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
    if c.measure(s, f) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let t: String = chars[..mid].iter().collect::<String>() + "…";
        if c.measure(&t, f) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

/// Small secondary button with its left edge at `x`; returns its width.
fn button_at(c: &mut Canvas, t: &Theme, x: f32, cy: f32, s: &str, primary: bool) -> f32 {
    let f = ui(t, t.fs_small, primary);
    let bw = c.measure(s, f) + 20.0;
    let r = (t.radius * 0.7).min(8.0);
    if primary {
        c.rrect(x, cy - 12.0, bw, 24.0, r, t.accent);
    } else {
        c.rrect(x, cy - 12.0, bw, 24.0, r, t.surface_2);
        c.border(x, cy - 12.0, bw, 24.0, r, t.border, t.line_strong);
    }
    c.text(x + 10.0, cy, s, f, if primary { t.on_accent } else { t.text });
    bw
}

/// Notification body: styled spans or plain text, capped at [`BODY_MAX`] characters.
/// Returns its height; link pieces go to `links`.
#[allow(clippy::too_many_arguments)]
fn body(c: &mut Canvas, t: &Theme, it: &Item, x: f32, top: f32, w: f32, links: &mut Vec<([f32; 4], String)>) -> f32 {
    let f = ui(t, t.fs_body, false);
    let spans = it.notif.as_ref().map(|n| n.spans.as_slice()).unwrap_or(&[]);
    if spans.is_empty() {
        let text: String = if it.body.chars().count() > BODY_MAX {
            it.body.chars().take(BODY_MAX).collect::<String>() + "…"
        } else {
            it.body.clone()
        };
        return c.text_at(x, top, &text, f, t.text, Some(w), 1.4).1;
    }
    let mut left = BODY_MAX;
    let mut cut: Vec<(String, SpanStyle)> = Vec::new();
    for sp in spans {
        if left == 0 {
            break;
        }
        let n = sp.text.chars().count();
        let mut text: String = sp.text.chars().take(left).collect();
        left = left.saturating_sub(n);
        if left == 0 && n > text.chars().count() {
            text.push('…');
        }
        let color = if sp.link.is_some() { t.accent } else { t.text };
        cut.push((text, SpanStyle { bold: sp.b, italic: sp.i, underline: sp.u || sp.link.is_some(), color }));
    }
    let refs: Vec<(&str, SpanStyle)> = cut.iter().map(|(s, st)| (s.as_str(), *st)).collect();
    let (_, h, boxes) = c.rich_at(x, top, &refs, f, Some(w), 1.4);
    for (i, r) in boxes {
        if let Some(url) = spans.get(i).and_then(|s| s.link.clone()) {
            links.push((r, url));
        }
    }
    h
}

/// One notice (notification style). Returns its height.
#[allow(clippy::too_many_arguments)]
fn notice_row(c: &mut Canvas, t: &Theme, it: &Item, x: f32, y: f32, w: f32, hits: &mut Hits, ru: &RowUi) -> f32 {
    let pad = t.pad;
    let n = it.notif.as_deref();
    let old = it.read && it.urgency != Urgency::Urgent;
    c.set_alpha(if old { 0.6 } else { 1.0 });
    let mut top_hits: Vec<([f32; 4], Hit)> = Vec::new();
    let top = y + 10.0;
    let avatar = n.and_then(|n| n.image).filter(|i| i.avatar);
    match n {
        Some(n) if avatar.is_some() => {
            let a = avatar.unwrap();
            if !c.image(x + pad, top, 34.0, 34.0, 17.0, a.key) {
                c.rrect(x + pad, top, 34.0, 34.0, 17.0, t.surface_hi);
            }
            // App icon as a small badge on the avatar.
            if let Some(k) = n.icon {
                let (bx, by) = (x + pad + 20.0, top + 20.0);
                let m = c.mark();
                if c.image(bx, by, 16.0, 16.0, 0.0, k) {
                    c.under(m, |c| c.rrect(bx - 1.0, by - 1.0, 18.0, 18.0, 9.0, t.surface));
                }
            }
        }
        Some(n) if n.icon.is_some() || !n.app.is_empty() => app_icon(c, t, x + pad, top, 34.0, n.icon, &n.app),
        _ => {
            c.rrect(x + pad, top, 34.0, 34.0, t.radius, t.surface_hi);
            let ic_col = if it.urgency == Urgency::Urgent { t.warn } else if old { t.muted } else { t.accent };
            c.text(x + pad + 9.0, top + 17.0, item_icon(it), icon(16.0), ic_col);
        }
    }
    let tx = x + pad + 34.0 + 12.0;
    let tw = x + w - tx - pad;
    let (cl, cr) = close_glyph(c, t, x + w - pad, top + 9.0);
    let mf = ui(t, t.fs_label, false);
    let meta = label(t, &format!("{} · {}", fit(c, &it.source, mf, 120.0), items::age(it.created)));
    let mw = c.measure(&meta, mf);
    c.text(cl - 8.0 - mw, top + 9.0, &meta, mf, t.muted);
    let tf = ui(t, t.fs_body, true);
    let title = fit(c, &it.title, tf, (cl - 16.0 - mw - tx).max(40.0));
    c.text(tx, top + 9.0, &title, tf, t.text);
    let mut bottom = top + 20.0;
    if !it.body.is_empty() {
        let mut links = Vec::new();
        bottom += body(c, t, it, tx, top + 20.0, tw, &mut links);
        top_hits.extend(links.into_iter().map(|(r, u)| (r, Hit::Link(u))));
    }
    if let Some(img) = n.and_then(|n| n.image).filter(|i| !i.avatar) {
        let ph = preview_h(&img, tw);
        let r = (t.radius * 0.7).min(8.0);
        if !c.image(tx, bottom + 8.0, tw, ph, r, img.key) {
            c.rrect(tx, bottom + 8.0, tw, ph, r, t.surface_hi);
        }
        bottom += 8.0 + ph;
    }
    if let Some(v) = n.and_then(|n| n.value) {
        let pf = num(t, t.fs_small, false);
        let pct = format!("{v}%");
        let pw = c.measure("100%", pf);
        let bw = tw - pw - 10.0;
        let cy = bottom + 12.0;
        let r = t.radius_pill.min(2.0);
        c.rrect(tx, cy - 2.0, bw, 4.0, r, t.line_strong);
        if v > 0 {
            c.rrect(tx, cy - 2.0, (bw * v as f32 / 100.0).max(2.0), 4.0, r, t.accent);
        }
        c.text(tx + bw + 10.0, cy, &pct, pf, t.muted);
        bottom = cy + 6.0;
    }
    let replying = ru.reply.as_ref().filter(|(id, _)| *id == it.id);
    if let (Some((_, text)), Some(n)) = (replying, n) {
        let cy = bottom + 22.0;
        let fh = 28.0;
        let r = (t.radius * 0.7).min(8.0);
        c.rrect(tx, cy - fh / 2.0, tw, fh, r, t.surface_2);
        c.border(tx, cy - fh / 2.0, tw, fh, r, t.border, t.accent);
        let f = ui(t, t.fs_body, false);
        let shown = if text.is_empty() { n.reply.clone().unwrap_or_default() } else { text.clone() };
        // Keep the end of long input visible.
        let mut vis: String = shown.clone();
        while vis.chars().count() > 1 && c.measure(&vis, f) > tw - 24.0 {
            vis = vis.chars().skip(1).collect();
        }
        let vw = c.text(tx + 10.0, cy, &vis, f, if text.is_empty() { t.faint } else { t.text });
        let cx = if text.is_empty() { tx + 10.0 } else { tx + 10.0 + vw + 1.0 };
        c.rect(cx, cy - 8.0, 1.5, 16.0, t.accent);
        bottom = cy + fh / 2.0;
    } else if let Some(n) = n {
        // Action buttons (and Reply), as many as fit in one line.
        let mut bx = tx;
        let cy = bottom + 20.0;
        let mut any = false;
        let mut btns: Vec<(&str, Hit)> =
            n.actions.iter().map(|a| (a.label.as_str(), Hit::Action(it.id.clone(), a.key.clone()))).collect();
        if n.reply.is_some() {
            btns.insert(0, ("Reply", Hit::Reply(it.id.clone())));
        }
        for (i, (lbl, hit)) in btns.into_iter().enumerate() {
            let f = ui(t, t.fs_small, i == 0);
            let need = c.measure(lbl, f) + 20.0;
            if bx + need > tx + tw {
                break;
            }
            let bw = button_at(c, t, bx, cy, lbl, i == 0 && !old);
            top_hits.push(([bx, cy - 12.0, bw, 24.0], hit));
            bx += bw + 8.0;
            any = true;
        }
        if any {
            bottom = cy + 12.0;
        }
    } else if it.target.is_some() && !old {
        let cy = bottom + 20.0;
        button(c, t, x + w - pad, cy, it.action.as_deref().unwrap_or("Open"), true);
        bottom = cy + 12.0;
    }
    if let Some((_, entries, sel)) = ru.menu.as_ref().filter(|(id, _, _)| *id == it.id) {
        bottom += 8.0;
        let f = ui(t, t.fs_body, false);
        for (i, e) in entries.iter().enumerate() {
            let ey = bottom;
            if i == *sel {
                c.rrect(tx - 6.0, ey, tw + 12.0, 26.0, (t.radius * 0.7).min(8.0), t.surface_hi);
                c.rect(tx - 6.0, ey + 5.0, 2.0, 16.0, t.accent);
            }
            c.text(tx + 4.0, ey + 13.0, e, f, if i == *sel { t.text } else { t.muted });
            top_hits.push(([tx - 6.0, ey, tw + 12.0, 26.0], Hit::Menu(i)));
            bottom += 26.0;
        }
    }
    c.set_alpha(1.0);
    let h = bottom + 10.0 - y;
    hits.push(x, y, w, h, Hit::Item(it.id.clone()));
    for (r, hit) in top_hits {
        hits.push(r[0], r[1], r[2], r[3], hit);
    }
    hits.push(cr[0], cr[1], cr[2], cr[3], Hit::Dismiss(it.id.clone()));
    h
}

pub(crate) fn selection(c: &mut Canvas, t: &Theme, mark: usize, x: f32, y: f32, w: f32, h: f32) {
    if t.selection_edge {
        c.rect(x, y, 2.0, h, t.accent);
    } else {
        c.under(mark, |c| c.rect(x + t.border, y, w - 2.0 * t.border, h, t.surface_hi));
    }
}

/// Paints the column box at (x, y) and returns its height (content decides, up to `max_h`).
/// `items` sorted (needs first); `sel` indexes into them.
#[allow(clippy::too_many_arguments)]
/// Media row: cover, title and artist, previous / play-pause / next. Returns its height.
fn media_row(c: &mut Canvas, t: &Theme, v: &crate::media::View, x: f32, y: f32, w: f32, hits: &mut Hits) -> f32 {
    use crate::media::Cmd;
    let pad = t.pad;
    let s = 40.0;
    let h = s + 2.0 * pad;
    let (cx, cy) = (x + pad, y + pad);
    let r = (t.radius * 0.5).min(8.0);
    c.rrect(cx, cy, s, s, r, t.surface_2);
    if !v.cover.is_some_and(|k| c.image(cx, cy, s, s, r, k)) {
        let g = "\u{f075a}";
        let gw = c.measure(g, icon(18.0));
        c.text(cx + (s - gw) / 2.0, cy + s / 2.0, g, icon(18.0), t.muted);
    }
    // Buttons from the right: next, play/pause, previous.
    let mid = y + h / 2.0;
    let bs = 30.0;
    let mut bx = x + w - pad - bs;
    for (glyph, cmd) in [("\u{f04ad}", Cmd::Next), (if v.playing { "\u{f03e4}" } else { "\u{f040a}" }, Cmd::PlayPause), ("\u{f04ae}", Cmd::Previous)] {
        let f = icon(if cmd == Cmd::PlayPause { 20.0 } else { 16.0 });
        let gw = c.measure(glyph, f);
        let col = if cmd == Cmd::PlayPause { t.accent } else { t.text };
        c.text(bx + (bs - gw) / 2.0, mid, glyph, f, col);
        hits.push(bx, mid - bs / 2.0, bs, bs, Hit::Media(cmd));
        bx -= bs + 2.0;
    }
    let tx = cx + s + 12.0;
    let tw = bx + bs - 6.0 - tx;
    let tf = ui(t, t.fs_body, true);
    let af = ui(t, t.fs_small, false);
    let title = if v.title.is_empty() { v.player.clone() } else { v.title.clone() };
    let sub = if v.artist.is_empty() { v.player.clone() } else { v.artist.clone() };
    let tl = fit(c, &title, tf, tw);
    c.text(tx, mid - t.fs_body * 0.62, &tl, tf, t.text);
    let sl = fit(c, &sub, af, tw);
    c.text(tx, mid + t.fs_small * 0.78, &sl, af, t.muted);
    h
}

pub fn paint_column(
    c: &mut Canvas,
    t: &Theme,
    items: &[&Item],
    sel: Option<usize>,
    x: f32,
    y: f32,
    max_h: f32,
    vis: f32,
    ru: &RowUi,
) -> (f32, Hits) {
    let mut hits = Hits::default();
    enter(c, t, vis);
    let w = COL_W;
    let pad = t.pad;
    let start = c.mark();
    let lf = ui(t, t.fs_label, false);
    let mut cy = y;
    let needs: Vec<(usize, &&Item)> = items.iter().enumerate().filter(|(_, i)| i.kind == Kind::Needs).collect();
    let notices: Vec<(usize, &&Item)> = items.iter().enumerate().filter(|(_, i)| i.kind == Kind::Notice).collect();
    let limit = y + max_h - 30.0;
    let mut hidden = 0;

    if let Some(v) = &ru.media {
        cy += media_row(c, t, v, x, cy, w, &mut hits);
        if !items.is_empty() {
            c.rect(x, cy, w, t.border, t.line);
        }
    }
    if items.is_empty() {
        cy += pad + 8.0;
        c.text(x + pad, cy + 6.0, "All clear", ui(t, t.fs_body, false), t.muted);
        cy += 24.0;
    }
    if !needs.is_empty() {
        cy += pad + 8.0;
        c.text(x + pad, cy, &label(t, "Needs you"), lf, t.muted);
        cy += 8.0;
        for (i, it) in &needs {
            if cy + 46.0 > limit {
                hidden += 1;
                continue;
            }
            let m = c.mark();
            let h = needs_row(c, t, it, x, cy, w, &mut hits);
            if sel == Some(*i) {
                selection(c, t, m, x, cy, w, h);
            }
            cy += h;
        }
    }
    if !notices.is_empty() {
        if !needs.is_empty() {
            cy += 6.0;
            c.rect(x, cy, w, t.border, t.line);
        }
        cy += 18.0;
        c.text(x + pad, cy, &label(t, "Notifications"), lf, t.muted);
        let sf = ui(t, t.fs_small, false);
        let caw = c.measure("Clear all", sf);
        c.text(x + w - pad - caw, cy, "Clear all", sf, t.muted);
        hits.push(x + w - pad - caw - 6.0, cy - 10.0, caw + 12.0, 20.0, Hit::ClearAll);
        cy += 8.0;
        for (n, (i, it)) in notices.iter().enumerate() {
            if cy + 60.0 > limit {
                hidden += 1;
                continue;
            }
            if n > 0 {
                c.rect(x + pad, cy, w - 2.0 * pad, t.border, t.line);
            }
            let m = c.mark();
            let h = notice_row(c, t, it, x, cy, w, &mut hits, ru);
            if sel == Some(*i) {
                selection(c, t, m, x, cy, w, h);
            }
            cy += h;
        }
    }
    if hidden > 0 {
        cy += 4.0;
        c.text(x + pad, cy + 8.0, &format!("+{hidden} more"), ui(t, t.fs_small, false), t.muted);
        cy += 20.0;
    }
    cy += 6.0;
    let h = (cy - y).ceil();
    let flush = t.strip_inset == 0.0;
    c.under(start, |c| {
        shadow(c, t, x, y, w, h, t.radius);
        c.rrect(x, y, w, h, t.radius, t.surface);
        c.border(x, y, w, h, t.radius, t.border, t.line);
        if flush {
            // Ember: the column hangs from the strip (mockup: no top border).
            c.rect(x + t.border, y, w - 2.0 * t.border, t.border, t.surface);
        }
    });
    leave(c);
    (h, hits)
}

// ---------------------------------------------------------------------------------------------
// Toasts

/// Paints toast cards stacked from (x, y); returns the total height.
pub fn paint_toasts(c: &mut Canvas, t: &Theme, items: &[&Item], x: f32, y: f32, vis: f32) -> (f32, Hits) {
    let mut hits = Hits::default();
    enter(c, t, vis);
    let mut cy = y;
    for it in items {
        let start = c.mark();
        let mut card_hits = Hits::default();
        let h = match it.kind {
            Kind::Needs => {
                let mut it2 = (*it).clone();
                it2.dismissable = true; // a toast can always be closed
                needs_row(c, t, &it2, x, cy, COL_W, &mut card_hits)
            }
            Kind::Notice => notice_row(c, t, it, x, cy, COL_W, &mut card_hits, &RowUi::default()),
        };
        let border = if it.urgency == Urgency::Urgent { t.warn } else { t.line };
        c.under(start, |c| {
            shadow(c, t, x, cy, COL_W, h, t.radius);
            c.rrect(x, cy, COL_W, h, t.radius, t.surface);
            c.border(x, cy, COL_W, h, t.radius, t.border, border);
        });
        hits.0.extend(card_hits.0);
        cy += h + TOAST_GAP;
    }
    leave(c);
    ((cy - y - TOAST_GAP).max(0.0), hits)
}

// ---------------------------------------------------------------------------------------------
// Marker

/// Distance of the marker from the top-right corner.
pub fn marker_margin(t: &Theme) -> i32 {
    if t.strip_inset == 0.0 { 0 } else { 6 }
}

/// Marker box size (w, h) for `count`.
pub fn marker_size(c: &mut Canvas, t: &Theme, dots: usize, count: usize, dnd: bool) -> (f32, f32) {
    let f = num(t, t.fs_label, true);
    let cw = if count > 0 { c.measure(&count.to_string(), f) } else { -5.0 };
    let dw = if dnd { 18.0 } else { 0.0 };
    ((8.0 + dw + dots as f32 * 13.0 + cw + 8.0).ceil(), 24.0)
}

#[allow(clippy::too_many_arguments)]
pub fn paint_marker(
    c: &mut Canvas,
    t: &Theme,
    normal: bool,
    urgent: bool,
    count: usize,
    dnd: bool,
    rec: bool,
    w: f32,
    h: f32,
) -> Hits {
    let mut hits = Hits::default();
    let r = t.radius_pill.min(h / 2.0);
    c.rrect(0.0, 0.0, w, h, r, t.surface);
    c.border(0.0, 0.0, w, h, r, t.border, t.line);
    let cy = h / 2.0;
    let mut x = 8.0;
    if dnd {
        c.text(x - 1.0, cy, I_BELL_OFF, icon(14.0), t.muted);
        x += 18.0;
    }
    let dot = |c: &mut Canvas, x: f32, col: Rgba| c.rrect(x, cy - 3.5, 7.0, 7.0, 3.5, col);
    if rec {
        dot(c, x, crate::capture::video::REC_RED);
        x += 13.0;
    }
    if normal {
        dot(c, x, t.accent);
        x += 13.0;
    }
    if urgent {
        dot(c, x, t.warn);
        x += 13.0;
    }
    if count > 0 {
        c.text(x, cy, &count.to_string(), num(t, t.fs_label, true), t.muted);
    }
    hits.push(0.0, 0.0, w, h, Hit::Open);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_icons_cover_range() {
        for p in 0..=100 {
            assert!(!battery_icon(p, false).is_empty(), "{p}");
        }
        assert_eq!(battery_icon(100, false), "\u{f0079}");
        assert_eq!(battery_icon(50, false), "\u{f007e}");
    }

    #[test]
    fn hits_pick_topmost() {
        let mut h = Hits::default();
        h.push(0.0, 0.0, 100.0, 50.0, Hit::Item("a".into()));
        h.push(80.0, 0.0, 20.0, 20.0, Hit::Dismiss("a".into()));
        assert_eq!(h.at(90.0, 10.0), Some(&Hit::Dismiss("a".into())));
        assert_eq!(h.at(10.0, 10.0), Some(&Hit::Item("a".into())));
        assert_eq!(h.at(200.0, 10.0), None);
    }
}
