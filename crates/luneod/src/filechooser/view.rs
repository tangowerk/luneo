//! The file chooser's surface: drawing, keys and the pointer (layout as in
//! mockups/b173-filechooser: head with the typed text, path line, places | list | details,
//! footer with type, choices, name and buttons, key line).

use std::time::{Duration, Instant};

use luneo_render::{Canvas, Font, Rgba};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use super::{Dlg, Focus, Kind, current, full, model, pickable, preview};
use crate::app::{App, Input, KeyIn, Role, Spec};

/// Preferred size (logical px); smaller outputs shrink it.
pub const W: f32 = 1000.0;
pub const H: f32 = 620.0;
const HEAD: f32 = 50.0;
const CRUMBS: f32 = 28.0;
const COLS: f32 = 22.0;
const ROW: f32 = 26.0;
const KEYS: f32 = 24.0;
const LINE: f32 = 40.0;
const PLACES: f32 = 200.0;
const DETAILS: f32 = 240.0;
const PAD: f32 = 14.0;
/// Two clicks on one row within this time open it.
const DOUBLE: Duration = Duration::from_millis(400);
const MAX: usize = 1024;

/// What a click hits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Place(usize),
    Row(usize),
    Filter(usize),
    Choice(usize),
    Name,
    Cancel,
    Primary,
    AskNo,
    AskYes,
}

fn role(d: &Dlg) -> Role {
    Role::FileChooser(d.out.clone())
}

fn foot_h(d: &Dlg) -> f32 {
    if d.req.kind == Kind::Save { 2.0 * LINE + 8.0 } else { LINE + 8.0 }
}

/// The list's area: x, y, w, h.
fn list_rect(d: &Dlg) -> [f32; 4] {
    let x = PLACES;
    let y = HEAD + CRUMBS + COLS;
    let w = d.size.0 - PLACES - DETAILS;
    let h = d.size.1 - y - foot_h(d) - KEYS;
    [x, y, w, h]
}

/// Rows that fit in the list (one less while the "Everywhere" heading takes a line).
pub fn rows_fit(d: &Dlg) -> usize {
    let n = (list_rect(d)[3] / ROW).floor().max(1.0) as usize;
    if d.shown.len() > d.nlocal { n.saturating_sub(1).max(1) } else { n }
}

/// Maps (or updates) the surface and paints it.
pub fn show(app: &mut App) {
    let Some(d) = app.ui.fc.open.as_ref() else { return };
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::LEFT,
        size: (d.size.0 as u32, d.size.1 as u32),
        margin: [d.at.1 as i32, 0, 0, d.at.0 as i32],
        keyboard: KeyboardInteractivity::Exclusive,
        input: true,
        namespace: "luneo-filechooser",
        output: Some(d.out.clone()),
        tiny: false,
    };
    app.place(role(d), spec);
    draw(app);
}

fn f(t: &crate::theme::Theme, px: f32, strong: bool) -> Font {
    crate::draw::ui(t, px.max(3.0), strong)
}

fn fit(c: &mut Canvas, s: &str, font: Font, w: f32) -> String {
    crate::draw::fit(c, s, font, w.max(0.0))
}

/// `s` shortened to `w` at (x, cy); returns its width.
fn put(c: &mut Canvas, x: f32, cy: f32, s: &str, font: Font, w: f32, col: Rgba) -> f32 {
    let s = fit(c, s, font, w);
    c.text(x, cy, &s, font, col)
}

fn primary_label(d: &Dlg) -> String {
    if !d.req.accept.is_empty() {
        return d.req.accept.clone();
    }
    match d.req.kind {
        Kind::Open if d.req.directory => "Choose this folder".into(),
        Kind::Open if d.marks.len() > 1 => format!("Open {}", d.marks.len()),
        Kind::Open => "Open".into(),
        Kind::Save | Kind::SaveFiles => "Save".into(),
    }
}

fn default_title(d: &Dlg) -> &'static str {
    match d.req.kind {
        Kind::Open if d.req.directory => "Choose a folder",
        Kind::Open if d.req.multiple => "Choose files",
        Kind::Open => "Choose a file",
        Kind::Save => "Save as",
        Kind::SaveFiles => "Save files into",
    }
}

pub fn draw(app: &mut App) {
    preview::follow(app);
    let t = app.theme;
    let Some(role) = app.ui.fc.open.as_ref().map(role) else { return };
    let mut hits: Vec<(Hit, [f32; 4])> = Vec::new();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |x| x.as_secs() as i64);
    app.present(&role, |a, c, w, h| {
        let Some(d) = a.ui.fc.open.as_ref() else { return Default::default() };
        let body = f(&t, 13.0, false);
        let bold = f(&t, 13.0, true);
        let small = f(&t, 11.0, false);
        let tiny = f(&t, 10.0, false);
        let sel_bg = t.surface_hi;
        c.rect(0.0, 0.0, w, h, t.surface);
        c.border(0.5, 0.5, w - 1.0, h - 1.0, 0.0, 1.0, t.accent);
        // Head: title, who asks, the typed text.
        let title = if d.req.title.is_empty() { default_title(d).to_string() } else { d.req.title.clone() };
        let title = fit(c, &title, bold, 260.0);
        let mut x = PAD;
        x += c.text(x, HEAD / 2.0, &title, bold, t.text) + 10.0;
        if !d.req.app_id.is_empty() {
            let who = fit(c, &d.req.app_id, small, 160.0);
            x += c.text(x, HEAD / 2.0, &who, small, t.faint) + 12.0;
        }
        // An agent at the wheel (SPEC B-173): who is acting, right in the head.
        let mut qr = w - PAD;
        if let Some(a) = &d.agent {
            let label = fit(c, &format!("● {a} is using the dialog"), tiny, 240.0);
            let pw = c.measure(&label, tiny) + 20.0;
            qr -= pw + 10.0;
            c.rect(w - PAD - pw, 14.0, pw, HEAD - 28.0, t.active);
            c.text(w - PAD - pw + 10.0, HEAD / 2.0, &label, tiny, t.on_accent);
        }
        let qx = x.max(PAD);
        let qw = qr - qx;
        c.border(qx, 10.0, qw, HEAD - 20.0, 0.0, 1.0, if d.focus == Focus::List && !d.q.is_empty() { t.accent } else { t.line });
        c.text(qx + 10.0, HEAD / 2.0, "›", body, t.accent);
        let tx = qx + 30.0;
        if d.q.is_empty() {
            let hint = if d.focus == Focus::List { "Type to filter · ~/ or / jumps to a folder" } else { "Tab to the list to filter" };
            put(c, tx, HEAD / 2.0, hint, body, qw - 40.0, t.faint);
        } else {
            let shown = fit(c, &d.q, body, qw - 44.0);
            let tw = c.text(tx, HEAD / 2.0, &shown, body, t.text);
            if d.focus == Focus::List {
                c.rect(tx + tw + 1.0, HEAD / 2.0 - 8.0, 1.0, 16.0, t.accent);
            }
        }
        c.rect(0.0, HEAD, w, 1.0, t.line);
        // Path line.
        let cy = HEAD + CRUMBS / 2.0;
        let path = if d.recent { "Recent".to_string() } else { crate::folders::tilde(&d.dir) };
        let found = d.shown.len() - d.nlocal;
        let count = format!(
            "{} items{}{}{}",
            d.nlocal,
            if found > 0 { format!(" · {found} elsewhere") } else { String::new() },
            if d.marks.is_empty() { String::new() } else { format!(" · {} marked", d.marks.len()) },
            if d.hidden { " · hidden shown" } else { "" }
        );
        let cw = c.measure(&count, tiny);
        c.text(w - PAD - cw, cy, &count, tiny, t.faint);
        let path = fit(c, &path, small, w - 3.0 * PAD - cw);
        c.text(PAD, cy, &path, small, t.text);
        c.rect(0.0, HEAD + CRUMBS, w, 1.0, t.line);
        // Places.
        let top = HEAD + CRUMBS + 1.0;
        let [lx, ly, lw, lh] = list_rect(d);
        let body_h = lh + COLS;
        c.rect(PLACES, top, 1.0, body_h, t.line);
        let mut py = top + 4.0;
        for (i, p) in d.places.iter().enumerate() {
            if let Some(b) = p.block {
                py += 6.0;
                c.text(PAD, py + 7.0, &b.to_uppercase(), tiny, t.faint);
                py += 16.0;
            }
            if py + 24.0 > top + body_h {
                break;
            }
            let on = if p.recent { d.recent } else { !d.recent && d.dir == p.path };
            if on {
                c.rect(0.0, py, PLACES, 24.0, sel_bg);
                c.rect(0.0, py, 2.0, 24.0, t.accent);
            }
            c.text(PAD, py + 12.0, p.glyph, small, if p.workspace { t.accent } else { t.faint });
            let label = fit(c, &p.label, body, PLACES - PAD - 34.0);
            c.text(PAD + 20.0, py + 12.0, &label, body, if on { t.text } else { t.muted });
            if let Some(n) = ws_key(d, i) {
                let k = format!("Alt+{n}");
                let kw = c.measure(&k, tiny);
                c.text(PLACES - PAD - kw, py + 12.0, &k, tiny, t.faint);
            }
            hits.push((Hit::Place(i), [0.0, py, PLACES, 24.0]));
            py += 24.0;
        }
        // List: columns, rows, scroll bar.
        let (sx, dx) = (lx + lw - PAD - 96.0 - 80.0, lx + lw - PAD - 96.0);
        c.text(lx + PAD + 22.0, top + COLS / 2.0, "NAME", tiny, t.faint);
        c.text(sx, top + COLS / 2.0, "SIZE", tiny, t.faint);
        c.text(dx, top + COLS / 2.0, "MODIFIED", tiny, t.faint);
        c.rect(lx + 1.0, ly - 1.0, lw - 1.0, 1.0, t.line);
        let rows = rows_fit(d);
        c.clip(lx + 1.0, ly, lw - 1.0, lh);
        if let Some(e) = &d.err {
            put(c, lx + PAD, ly + 20.0, &format!("Can't read this folder: {e}"), body, lw - 2.0 * PAD, t.warn);
        } else if d.shown.is_empty() {
            let msg = if d.q.is_empty() { "Empty folder" } else { "Nothing matches" };
            c.text(lx + PAD, ly + 20.0, msg, body, t.faint);
        }
        let mut y = ly - ROW;
        for (k, &i) in d.shown.iter().enumerate().skip(d.top).take(rows) {
            let e = &d.all[i];
            y += ROW;
            // The search's hits under their own heading.
            if k == d.nlocal {
                if k > 0 {
                    c.rect(lx + PAD, y + 4.0, lw - 2.0 * PAD, 1.0, t.line);
                }
                let hx = lx + PAD + 22.0;
                let hw = c.text(hx, y + ROW / 2.0 + 2.0, "EVERYWHERE", tiny, t.faint);
                c.text(hx + hw + 8.0, y + ROW / 2.0 + 2.0, "file search", tiny, t.faint);
                y += ROW;
            }
            let cy = y + ROW / 2.0;
            let sel = k == d.sel;
            if sel {
                c.rect(lx + 1.0, y, lw - 1.0, ROW, sel_bg);
                c.rect(lx + 1.0, y, 2.0, ROW, if d.focus == Focus::List { t.accent } else { t.line_strong });
            }
            let ok = pickable(d, e);
            let marked = d.marks.contains(&full(d, e));
            let a = |col: Rgba| if ok { col } else { Rgba(col.0, col.1, col.2, (col.3 as f32 * 0.4) as u8) };
            if marked {
                c.text(lx + 6.0, cy, "●", tiny, t.accent);
            }
            let (glyph, gc) = if e.dir { ("▸", t.accent) } else { ("·", t.faint) };
            c.text(lx + PAD + 2.0, cy, glyph, body, a(gc));
            let name_font = if e.dir { bold } else { body };
            let nc = if marked {
                t.accent
            } else if e.hidden() {
                t.faint
            } else if e.dir || sel {
                t.text
            } else {
                t.muted
            };
            let nw = sx - (lx + PAD + 22.0) - 10.0;
            let name = fit(c, &e.name, name_font, nw);
            let used = c.text(lx + PAD + 22.0, cy, &name, name_font, a(nc));
            // Entries from elsewhere say where they are.
            if let Some(dir) = e.at.as_ref().and_then(|p| p.parent()) {
                let wx = lx + PAD + 22.0 + used + 10.0;
                put(c, wx, cy, &crate::folders::tilde(dir), small, nw - used - 10.0, t.faint);
            }
            if !e.dir {
                let s = model::size_text(e.size);
                let sw = c.measure(&s, small);
                c.text(sx + 72.0 - sw, cy, &s, small, a(t.faint));
            }
            let m = model::time_text(e.mtime, now);
            let mw = c.measure(&m, small);
            c.text(dx + 96.0 - mw, cy, &m, small, a(t.faint));
            hits.push((Hit::Row(k), [lx, y, lw, ROW]));
        }
        c.unclip();
        if d.shown.len() > rows {
            let bar = (lh * rows as f32 / d.shown.len() as f32).max(20.0);
            let by = ly + (lh - bar) * d.top as f32 / (d.shown.len() - rows) as f32;
            c.rrect(lx + lw - 5.0, by + 2.0, 3.0, bar - 4.0, 1.5, t.line_strong);
        }
        // Details of the selected entry.
        let px = lx + lw;
        c.rect(px, top, 1.0, body_h, t.line);
        if let Some(e) = current(d) {
            let iw = DETAILS - 2.0 * PAD;
            // Preview on top, then name and details; text and folders take what is left.
            let (bx, by) = (px + PAD, top + PAD);
            let look = d.pv.as_ref().map_or(&preview::Look::None, |p| &p.look);
            let boxed = !matches!(look, preview::Look::None | preview::Look::Text(_) | preview::Look::Folder(..));
            let bh = if boxed { 170.0 } else { 0.0 };
            match look {
                preview::Look::Image(p) => {
                    let k = a.images.file_fit(p, crate::images::Fit::Contain);
                    if !c.image(bx, by, iw, bh, 0.0, k) {
                        c.text(bx + iw / 2.0 - 4.0, by + bh / 2.0, "…", body, t.faint);
                    }
                }
                preview::Look::Pending => {
                    c.border(bx, by, iw, bh, 0.0, 1.0, t.line);
                    c.text(bx + iw / 2.0 - 4.0, by + bh / 2.0, "…", body, t.faint);
                }
                _ => {}
            }
            let mut y = by + bh + if boxed { 10.0 } else { 0.0 };
            put(c, bx, y + 8.0, &e.name, bold, iw, t.text);
            y += 24.0;
            let mut meta = |c: &mut Canvas, k: &str, v: String| {
                c.text(bx, y + 7.0, k, small, t.faint);
                put(c, bx + 70.0, y + 7.0, &v, small, iw - 70.0, t.muted);
                y += 18.0;
            };
            meta(c, "Kind", if e.dir { "Folder".into() } else { kind_of(&e.name) });
            match look {
                preview::Look::Folder(_, n) => meta(c, "Content", format!("{n} items")),
                _ if !e.dir => meta(c, "Size", model::size_text(e.size)),
                _ => {}
            }
            meta(c, "Modified", model::time_text(e.mtime, now));
            if let Some(dir) = e.at.as_ref().and_then(|p| p.parent()) {
                meta(c, "Folder", crate::folders::tilde(dir));
            }
            if !pickable(d, e) && !e.dir {
                put(c, bx, y + 7.0, "Not of the chosen type", small, iw, t.warn);
                y += 18.0;
            }
            // Text and folder content below the details.
            let ty = y + 10.0;
            let bottom = top + body_h - PAD;
            let lines: Vec<(String, Rgba)> = match look {
                preview::Look::Text(l) => l.iter().map(|s| (s.clone(), t.muted)).collect(),
                preview::Look::Folder(v, n) => {
                    let mut l: Vec<(String, Rgba)> = v.iter().map(|(name, dir)| if *dir { (format!("▸ {name}/"), t.text) } else { (format!("  {name}"), t.muted) }).collect();
                    if *n > v.len() {
                        l.push((format!("  … {} more", n - v.len()), t.faint));
                    }
                    if l.is_empty() {
                        l.push(("(empty)".into(), t.faint));
                    }
                    l
                }
                _ => Vec::new(),
            };
            if !lines.is_empty() && ty + 16.0 < bottom {
                c.rect(bx, ty - 4.0, iw, 1.0, t.line);
                c.clip(bx, ty, iw, bottom - ty);
                for (k, (s, col)) in lines.iter().enumerate() {
                    let ly3 = ty + 8.0 + k as f32 * 15.0;
                    if ly3 > bottom {
                        break;
                    }
                    put(c, bx, ly3, s, tiny, iw, *col);
                }
                c.unclip();
            }
        }
        // Footer.
        let fy = h - KEYS - foot_h(d);
        c.rect(0.0, fy, w, 1.0, t.line);
        let mut ly2 = fy + 4.0;
        if d.req.kind == Kind::Save {
            let cy = ly2 + LINE / 2.0;
            c.text(PAD, cy, "Name", small, t.faint);
            let (nx, nw) = (PAD + 64.0, w - 2.0 * PAD - 64.0);
            let focus = d.focus == Focus::Name;
            c.border(nx, cy - 14.0, nw, 28.0, 0.0, 1.0, if focus { t.accent } else { t.line_strong });
            hits.push((Hit::Name, [nx, cy - 14.0, nw, 28.0]));
            let text = &d.name.text;
            let tx = nx + 8.0;
            if let Some((a, b)) = d.name.sel().filter(|_| focus) {
                let x0 = c.measure(&text[..a], body);
                let x1 = c.measure(&text[..b], body);
                c.rect(tx + x0, cy - 9.0, x1 - x0, 18.0, Rgba(t.accent.0, t.accent.1, t.accent.2, 80));
            }
            put(c, tx, cy, text, body, nw - 16.0, t.text);
            if focus {
                let cx = c.measure(&text[..d.name.cur], body);
                c.rect(tx + cx, cy - 8.0, 1.0, 16.0, t.accent);
            }
            ly2 += LINE;
        }
        let cy = ly2 + LINE / 2.0;
        let mut x = PAD;
        if !d.req.filters.is_empty() {
            c.text(x, cy, "Type", small, t.faint);
            x += 64.0;
            for (i, fl) in d.req.filters.iter().enumerate() {
                let on = d.req.filter == Some(i);
                let label = fit(c, &fl.name, small, 180.0);
                let pw = c.measure(&label, small) + 18.0;
                if x + pw > w * 0.6 {
                    break;
                }
                c.border(x, cy - 11.0, pw, 22.0, 0.0, 1.0, if on { t.accent } else { t.line_strong });
                c.text(x + 9.0, cy, &label, small, if on { t.text } else { t.muted });
                hits.push((Hit::Filter(i), [x, cy - 11.0, pw, 22.0]));
                x += pw + 6.0;
            }
            x += 10.0;
        }
        for (i, ch) in d.req.choices.iter().enumerate() {
            let label = if ch.options.is_empty() {
                ch.label.clone()
            } else {
                let v = ch.options.iter().find(|(id, _)| *id == ch.value).map_or(ch.value.as_str(), |(_, l)| l.as_str());
                format!("{}: {v}", ch.label)
            };
            let label = fit(c, &label, small, 220.0);
            let lw2 = c.measure(&label, small);
            let bw = if ch.options.is_empty() { lw2 + 20.0 } else { lw2 + 18.0 };
            if x + bw > w - 260.0 {
                break;
            }
            if ch.options.is_empty() {
                let on = ch.value == "true";
                c.border(x, cy - 6.0, 12.0, 12.0, 0.0, 1.0, if on { t.accent } else { t.line_strong });
                if on {
                    c.rect(x + 3.0, cy - 3.0, 6.0, 6.0, t.accent);
                }
                c.text(x + 18.0, cy, &label, small, t.muted);
            } else {
                c.border(x, cy - 11.0, bw, 22.0, 0.0, 1.0, t.line_strong);
                c.text(x + 9.0, cy, &label, small, t.muted);
            }
            hits.push((Hit::Choice(i), [x, cy - 11.0, bw, 22.0]));
            x += bw + 12.0;
        }
        // Buttons, right-aligned.
        let pl = primary_label(d);
        let pw = c.measure(&pl, bold) + 28.0;
        let pxb = w - PAD - pw;
        let ok = can_primary(d);
        let acc = if ok { t.accent } else { Rgba(t.accent.0, t.accent.1, t.accent.2, 100) };
        c.rect(pxb, cy - 14.0, pw, 28.0, acc);
        c.text(pxb + 14.0, cy, &pl, bold, t.on_accent);
        hits.push((Hit::Primary, [pxb, cy - 14.0, pw, 28.0]));
        let cl = "Cancel";
        let cwb = c.measure(cl, body) + 28.0;
        let cxb = pxb - 8.0 - cwb;
        c.border(cxb, cy - 14.0, cwb, 28.0, 0.0, 1.0, t.line_strong);
        c.text(cxb + 14.0, cy, cl, body, t.text);
        hits.push((Hit::Cancel, [cxb, cy - 14.0, cwb, 28.0]));
        // Keys.
        c.rect(0.0, h - KEYS, w, 1.0, t.line);
        let keys = keys_text(d);
        put(c, PAD, h - KEYS / 2.0, &keys, tiny, w - 2.0 * PAD, t.faint);
        // Overwrite question over everything.
        if let Some((paths, sel)) = &d.ask {
            let (aw, ah) = (440.0_f32.min(w - 40.0), 150.0);
            let (ax, ay) = ((w - aw) / 2.0, (h - ah) / 2.0);
            c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 140));
            c.rect(ax, ay, aw, ah, t.surface);
            c.border(ax, ay, aw, ah, 0.0, 1.0, t.warn);
            let head = if paths.len() == 1 { "Replace the existing file?".to_string() } else { format!("Replace {} existing files?", paths.len()) };
            c.text(ax + 16.0, ay + 24.0, &head, bold, t.text);
            let names: Vec<String> = paths.iter().take(3).map(|p| crate::folders::tilde(p)).collect();
            for (k, n) in names.iter().enumerate() {
                put(c, ax + 16.0, ay + 52.0 + k as f32 * 16.0, n, small, aw - 32.0, t.muted);
            }
            let by = ay + ah - 44.0;
            let yl = "Replace";
            let yw = c.measure(yl, bold) + 28.0;
            let yx = ax + aw - 16.0 - yw;
            let nl = "Cancel";
            let nw = c.measure(nl, body) + 28.0;
            let nx = yx - 8.0 - nw;
            c.rect(nx, by, nw, 28.0, if *sel == 0 { sel_bg } else { t.surface });
            c.border(nx, by, nw, 28.0, 0.0, 1.0, if *sel == 0 { t.accent } else { t.line_strong });
            c.text(nx + 14.0, by + 14.0, nl, body, t.text);
            if *sel == 1 {
                c.rect(yx, by, yw, 28.0, t.warn);
            }
            c.border(yx, by, yw, 28.0, 0.0, 1.0, t.warn);
            c.text(yx + 14.0, by + 14.0, yl, bold, if *sel == 1 { Rgba(0, 0, 0, 255) } else { t.warn });
            hits.retain(|_| false);
            hits.push((Hit::AskNo, [nx, by, nw, 28.0]));
            hits.push((Hit::AskYes, [yx, by, yw, 28.0]));
        }
        Default::default()
    });
    if let Some(d) = app.ui.fc.open.as_mut() {
        d.hits = hits;
    }
}

fn kind_of(name: &str) -> String {
    let (_, ext) = model::split_ext(name);
    if ext.is_empty() { "File".into() } else { format!("{} file", ext.trim_start_matches('.').to_uppercase()) }
}

fn can_primary(d: &Dlg) -> bool {
    match d.req.kind {
        Kind::Open if d.req.directory => true,
        Kind::Open => !d.marks.is_empty() || current(d).is_some_and(|e| !e.dir && pickable(d, e)),
        Kind::Save => !d.name.text.trim().is_empty(),
        Kind::SaveFiles => true,
    }
}

fn keys_text(d: &Dlg) -> String {
    if d.ask.is_some() {
        return "←→ choose · enter confirm · esc back".into();
    }
    let mut k = vec!["↑↓ move", "enter open", "backspace up"];
    if d.req.multiple {
        k.push("space mark");
    }
    if d.req.kind == Kind::Save {
        k.push("tab name/list");
    }
    if d.req.directory || d.req.multiple || d.req.kind != Kind::Open {
        k.push("ctrl+enter take");
    }
    if d.req.filters.len() > 1 {
        k.push("ctrl+f type");
    }
    k.extend(["ctrl+h hidden", "ctrl+l path", "type to filter"]);
    if d.places.iter().any(|p| p.workspace) {
        k.push("alt+1–9 project folder");
    }
    k.push("esc cancel");
    k.join(" · ")
}

// ---------------------------------------------------------------------------------------------
// Input

thread_local! {
    static LAST_CLICK: std::cell::Cell<Option<(usize, Instant)>> = const { std::cell::Cell::new(None) };
}

pub fn input(app: &mut App, ev: &Input) -> bool {
    // Keys, clicks and scrolls an agent just sent show its pill; the user's own hide it.
    let mine = match ev {
        Input::Key(_) => matches!(app.kb_role, Some(Role::FileChooser(_))),
        Input::Click(r, ..) | Input::Scroll(r, ..) => matches!(r, Role::FileChooser(_)),
        _ => false,
    };
    if mine {
        let by = crate::capture::control::input_origin(app);
        if let Some(d) = app.ui.fc.open.as_mut().filter(|d| d.agent != by) {
            d.agent = by;
            draw(app);
        }
    }
    match ev {
        Input::Key(k) if matches!(app.kb_role, Some(Role::FileChooser(_))) => key(app, k),
        Input::Click(Role::FileChooser(_), x, y) => click(app, *x, *y),
        Input::Scroll(Role::FileChooser(_), dy) => {
            let Some(d) = app.ui.fc.open.as_mut() else { return true };
            let rows = rows_fit(d);
            let max = d.shown.len().saturating_sub(rows);
            let step = 3;
            d.top = if *dy > 0.0 { (d.top + step).min(max) } else { d.top.saturating_sub(step) };
            d.sel = d.sel.clamp(d.top, (d.top + rows).saturating_sub(1).max(d.top));
            draw(app);
        }
        Input::Motion(Role::FileChooser(_), ..)
        | Input::RightClick(Role::FileChooser(_), ..)
        | Input::Enter(Role::FileChooser(_))
        | Input::Leave(Role::FileChooser(_))
        | Input::Release(Role::FileChooser(_), ..) => {}
        _ => return false,
    }
    true
}

fn hit_at(d: &Dlg, x: f32, y: f32) -> Option<Hit> {
    d.hits.iter().rev().find(|(_, r)| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]).map(|(h, _)| *h)
}

fn click(app: &mut App, x: f32, y: f32) {
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    let Some(h) = hit_at(d, x, y) else { return };
    match h {
        Hit::Place(i) => return open_place(app, i),
        Hit::Row(k) => {
            let double = LAST_CLICK.with(|c| c.get()).is_some_and(|(r, at)| r == k && at.elapsed() < DOUBLE);
            LAST_CLICK.with(|c| c.set(Some((k, Instant::now()))));
            d.sel = k;
            if d.req.kind == Kind::Save {
                d.focus = Focus::List;
            }
            if double {
                LAST_CLICK.with(|c| c.set(None));
                return super::activate(app);
            }
        }
        Hit::Filter(i) => set_filter(d, i),
        Hit::Choice(i) => {
            if let Some(ch) = d.req.choices.get_mut(i) {
                ch.value = if ch.options.is_empty() {
                    if ch.value == "true" { "false".into() } else { "true".into() }
                } else {
                    let k = ch.options.iter().position(|(id, _)| *id == ch.value).map_or(0, |k| (k + 1) % ch.options.len());
                    ch.options[k].0.clone()
                };
            }
        }
        Hit::Name => d.focus = Focus::Name,
        Hit::Cancel => return super::cancel(app),
        Hit::Primary => return super::primary(app),
        Hit::AskNo => d.ask = None,
        Hit::AskYes => return overwrite(app),
    }
    draw(app);
}

/// The number of the Alt+digit key for place `i` (workspaces 1–9).
fn ws_key(d: &Dlg, i: usize) -> Option<usize> {
    d.places.get(i).filter(|p| p.workspace).map(|_| d.places[..i].iter().filter(|p| p.workspace).count() + 1).filter(|&n| n <= 9)
}

fn open_place(app: &mut App, i: usize) {
    let Some(p) = app.ui.fc.open.as_ref().and_then(|d| d.places.get(i)).cloned() else { return };
    if p.recent {
        super::open_recent(app);
    } else {
        super::go(app, p.path, None);
    }
    draw(app);
}

fn set_filter(d: &mut Dlg, i: usize) {
    if i >= d.req.filters.len() {
        return;
    }
    d.req.filter = Some(i);
    if d.req.kind == Kind::Save && !d.name.text.is_empty() {
        let n = model::swap_ext(&d.name.text, &d.req.filters[i]);
        d.name = crate::textedit::Field::new(&n);
        d.name.anchor = 0;
        d.name.cur = model::split_ext(&n).0.len();
    }
}

fn overwrite(app: &mut App) {
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    // Answer with what was asked about: the names (and this folder) as they are.
    let targets: Vec<std::path::PathBuf> = match d.req.kind {
        Kind::Save => {
            let n = d.name.text.trim();
            vec![if n.starts_with(['~', '/']) { crate::folders::expand(n) } else { d.dir.join(n) }]
        }
        _ => d.req.files.iter().filter_map(|f| f.file_name()).map(|n| d.dir.join(n)).collect(),
    };
    d.ask = None;
    super::accept(app, targets);
}

fn key(app: &mut App, k: &KeyIn) {
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    if let Some((_, sel)) = d.ask.as_mut() {
        match k.sym {
            Keysym::Left | Keysym::Right | Keysym::Tab => *sel = 1 - *sel,
            Keysym::Escape => d.ask = None,
            Keysym::Return | Keysym::KP_Enter => {
                if *sel == 1 {
                    return overwrite(app);
                }
                d.ask = None;
            }
            _ => return,
        }
        return draw(app);
    }
    // Keys that work everywhere.
    match k.sym {
        Keysym::Escape if d.focus == Focus::List && !d.q.is_empty() => {
            d.q.clear();
            super::typed(app);
            return draw(app);
        }
        Keysym::Escape => return super::cancel(app),
        Keysym::Return | Keysym::KP_Enter if k.ctrl => return super::primary(app),
        Keysym::Tab if d.req.kind == Kind::Save => {
            d.focus = if d.focus == Focus::Name { Focus::List } else { Focus::Name };
            return draw(app);
        }
        Keysym::h if k.ctrl => {
            d.hidden = !d.hidden;
            let name = current(d).map(|e| e.name.clone());
            super::refilter(d);
            if let Some(n) = name
                && let Some(i) = d.shown.iter().position(|&i| d.all[i].name == n)
            {
                d.sel = i;
            }
            super::keep_in_view(d);
            return draw(app);
        }
        Keysym::f if k.ctrl => {
            if !d.req.filters.is_empty() {
                let i = d.req.filter.map_or(0, |i| (i + 1) % d.req.filters.len());
                set_filter(d, i);
            }
            return draw(app);
        }
        _ if k.alt && !k.ctrl && (Keysym::_1.raw()..=Keysym::_9.raw()).contains(&k.sym.raw()) => {
            let n = (k.sym.raw() - Keysym::_1.raw()) as usize + 1;
            if let Some(i) = (0..d.places.len()).find(|&i| ws_key(d, i) == Some(n)) {
                return open_place(app, i);
            }
            return;
        }
        Keysym::l if k.ctrl => {
            d.focus = Focus::List;
            let p = crate::folders::tilde(&d.dir);
            d.q = if p == "/" { p } else { format!("{p}/") };
            return draw(app);
        }
        _ => {}
    }
    if d.focus == Focus::Name {
        return name_key(app, k);
    }
    let rows = rows_fit(d);
    let last = d.shown.len().saturating_sub(1);
    match k.sym {
        Keysym::Return | Keysym::KP_Enter => return super::activate(app),
        Keysym::Up => d.sel = d.sel.saturating_sub(1),
        Keysym::Down => d.sel = (d.sel + 1).min(last),
        Keysym::Page_Up => d.sel = d.sel.saturating_sub(rows),
        Keysym::Page_Down => d.sel = (d.sel + rows).min(last),
        Keysym::Home if d.q.is_empty() => d.sel = 0,
        Keysym::End if d.q.is_empty() => d.sel = last,
        Keysym::BackSpace if d.q.is_empty() => return super::up(app),
        Keysym::BackSpace => {
            if k.ctrl {
                let t = d.q.trim_end_matches('/');
                let cut = t.rfind(['/', ' ']).map_or(0, |i| i + 1);
                d.q.truncate(cut);
            } else {
                d.q.pop();
            }
            if d.q.starts_with(['~', '/']) {
                preview_path(app);
                return draw(app);
            }
            return retyped(app);
        }
        Keysym::Insert | Keysym::space if d.req.multiple && (k.sym == Keysym::Insert || d.q.is_empty()) => {
            if let Some(e) = current(d).filter(|e| pickable(d, e) && (!e.dir || d.req.directory)).map(|e| full(d, e))
                && !d.marks.remove(&e)
            {
                d.marks.insert(e);
            }
            d.sel = (d.sel + 1).min(last);
        }
        Keysym::Tab if d.q.starts_with(['~', '/']) => {
            // Completes the typed path with the selected folder.
            if let Some(e) = current(d).filter(|e| e.dir) {
                let base = d.q.rfind('/').map_or(String::new(), |i| d.q[..=i].to_string());
                d.q = format!("{base}{}/", e.name);
            }
            preview_path(app);
            return draw(app);
        }
        _ => match &k.text {
            Some(s) if !k.ctrl && !k.alt && !s.chars().any(char::is_control) && d.q.len() + s.len() <= MAX => {
                d.q.push_str(s);
                if d.q.starts_with(['~', '/']) {
                    preview_path(app);
                    return draw(app);
                }
                return retyped(app);
            }
            _ => return,
        },
    }
    super::keep_in_view(d);
    draw(app);
}

fn retyped(app: &mut App) {
    super::typed(app);
    if let Some(d) = app.ui.fc.open.as_mut() {
        super::keep_in_view(d);
    }
    draw(app);
}

/// While a path is typed: list the folder it is in, filtered by the last part (names starting
/// with it first, then names containing it).
fn preview_path(app: &mut App) {
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    let q = d.q.clone();
    let (dir, rest) = match q.rfind('/') {
        Some(i) => (&q[..=i], &q[i + 1..]),
        None => (q.as_str(), ""),
    };
    let p = crate::folders::expand(dir.trim_end_matches('/'));
    let p = if dir == "/" { std::path::PathBuf::from("/") } else { p };
    // A path leaves Recent and the search's hits.
    app.ui.fc.find.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    d.all.truncate(d.local);
    if p.is_dir() && (p != d.dir || d.recent) {
        if let Ok(all) = model::list(&p) {
            d.all = all;
            d.local = d.all.len();
            d.dir = p;
            d.recent = false;
            d.marks.clear();
            d.err = None;
        }
    }
    let rest = rest.to_lowercase();
    let mut shown: Vec<(bool, usize)> = d
        .all
        .iter()
        .enumerate()
        .filter(|(_, e)| d.hidden || !e.hidden() || rest.starts_with('.'))
        .filter_map(|(i, e)| {
            let n = e.name.to_lowercase();
            if n.starts_with(&rest) { Some((false, i)) } else { n.contains(&rest).then_some((true, i)) }
        })
        .collect();
    shown.sort_by_key(|&(later, _)| later);
    d.shown = shown.into_iter().map(|(_, i)| i).collect();
    d.nlocal = d.shown.len();
    d.sel = 0;
    d.top = 0;
}

fn name_key(app: &mut App, k: &KeyIn) {
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    let f = &mut d.name;
    match k.sym {
        Keysym::Return | Keysym::KP_Enter => return super::confirm(app),
        Keysym::Left if k.ctrl => f.word_left(k.shift),
        Keysym::Right if k.ctrl => f.word_right(k.shift),
        Keysym::Left => f.left(k.shift),
        Keysym::Right => f.right(k.shift),
        Keysym::Home => f.text_start(k.shift),
        Keysym::End => f.text_end(k.shift),
        Keysym::BackSpace => f.backspace(k.ctrl),
        Keysym::Delete => f.delete(k.ctrl),
        Keysym::a if k.ctrl => f.select_all(),
        Keysym::Down | Keysym::Up => d.focus = Focus::List,
        _ => match &k.text {
            Some(s) if !k.ctrl && !k.alt && !s.chars().any(char::is_control) => f.insert(s, 255),
            _ => return,
        },
    }
    draw(app);
}
