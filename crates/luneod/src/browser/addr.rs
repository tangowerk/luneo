//! A browser app's address popup (2026-12-21, mockups/browser-popup variant B, compact): Ctrl+L,
//! Ctrl+T and a click on the frame's address field open a small input right over that field
//! instead of luneo's search, so the page and the rest of luneo stay in view.
//!
//! Ctrl+L starts with the address selected: Enter opens here, Ctrl+Enter as a new app. Ctrl+T
//! starts empty and shows nothing until something is typed: Enter opens a new tab of the app
//! (B-217), Ctrl+Enter a new app. "+ N more" under the frame's tab rows opens it with the app's
//! tabs listed (typing searches as Ctrl+T does). Below the input: a typed address or a web search on top, then matching open tabs (Enter
//! jumps to them), bookmarks and history. Esc or a click beside it closes the popup.

use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::hits::{Hit, Hits};
use crate::surface::{SILENT, Surface};
use crate::textedit::Field;
use crate::theme::Theme;
use luneo_render::{Canvas, Rgba};

/// Margin around the popup for its shadow.
const M: f32 = 12.0;
const PAD: f32 = 9.0;
const IN_H: f32 = 30.0;
const ROW_H: f32 = 24.0;
const GROUP_H: f32 = 18.0;
const FOOT_H: f32 = 22.0;
/// Popup width beside a narrow / a wide frame column.
const W_NARROW: f32 = 440.0;
const W_WIDE: f32 = 480.0;
/// Rows per group.
const TABS: usize = 3;
const MARKS: usize = 4;
const HISTORY: usize = 4;
const RECENT: usize = 3;
/// Longest text the input takes (chars).
const MAX_LEN: usize = 4096;

/// What opened the popup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Ctrl+L or a click on the address: edit this app's address.
    Address,
    /// Ctrl+T: a new tab.
    New,
    /// The app's tabs (the frame's "+ N more"): its rows list them; typing searches as `New`.
    Tabs,
}

#[derive(Clone, Debug, PartialEq)]
enum Go {
    Url(String),
    /// A web search for the text.
    Search(String),
    /// An open browser app (luneo-wm window).
    Tab(u32),
}

#[derive(Clone, Debug)]
struct Row {
    group: &'static str,
    title: String,
    detail: String,
    go: Go,
    /// The site icon's file.
    icon: Option<String>,
}

pub struct Pop {
    kind: Kind,
    /// The browser app that had the keyboard (Enter opens there for Ctrl+L).
    win: u32,
    output: String,
    f: Field,
    /// The address it opened with (Ctrl+L): unchanged, the popup shows this page and recent ones.
    orig: String,
    rows: Vec<Row>,
    sel: usize,
    /// The frame's address field (x, y, width) on the output, where the popup lies.
    at: (f32, f32, f32),
}

#[derive(Default)]
pub struct State {
    open: Option<Pop>,
}

/// Introspection: the popup's kind, text, rows and selected row (null: closed).
pub fn state(app: &App) -> serde_json::Value {
    let Some(p) = &app.ui.browser.addr.open else { return serde_json::Value::Null };
    let shown = app.roles().iter().any(|r| matches!(r, Role::BrowserAddr(o) if *o == p.output) && app.is_mapped(r));
    serde_json::json!({
        "kind": format!("{:?}", p.kind).to_lowercase(),
        "window": format!("0x{:x}", p.win),
        "output": p.output,
        "text": p.f.text,
        "shown": shown,
        "catcher": app.is_mapped(&Role::AddrCatcher(p.output.clone())),
        "sel": p.sel,
        "rows": p.rows.iter().map(|r| serde_json::json!({ "group": r.group, "title": r.title, "detail": r.detail })).collect::<Vec<_>>(),
    })
}

pub fn is_open(app: &App) -> bool {
    app.ui.browser.addr.open.is_some()
}

/// Opens the popup for browser app `win` on `output` (None: the active monitor).
pub fn open(app: &mut App, kind: Kind, win: u32, output: Option<String>) {
    let Some(output) = output.or_else(|| crate::wmc::active_output(app)) else { return };
    if crate::search::is_open(app) {
        crate::search::close(app);
    }
    let orig = match kind {
        Kind::Address => crate::browser::tab_of(app, win).map(|(_, t)| t.url.clone()).unwrap_or_default(),
        Kind::New | Kind::Tabs => String::new(),
    };
    let mut f = Field::new(&orig);
    f.select_all();
    let at = crate::frame::address_rect(app, &output, win).unwrap_or((16.0, 96.0, 200.0));
    // Another monitor's popup goes.
    close_surfaces(app, Some(&output));
    app.ui.browser.addr.open = Some(Pop { kind, win, output, f, orig, rows: Vec::new(), sel: 0, at });
    refill(app);
    place(app);
    crate::browser::keys::sync(app);
}

/// Closes the popup (Esc, a click beside it, after opening a page).
pub fn close(app: &mut App) {
    if app.ui.browser.addr.open.take().is_none() {
        return;
    }
    close_surfaces(app, None);
    crate::browser::keys::sync(app);
}

/// Destroyed, not unmapped: the key that closed it (Enter, Esc) is still down, and sctk repeats it
/// into whatever gets the focus next until the surface dies (see approve.rs).
fn close_surfaces(app: &mut App, keep: Option<&str>) {
    for r in app.roles() {
        if let Role::BrowserAddr(o) | Role::AddrCatcher(o) = &r
            && Some(o.as_str()) != keep
        {
            app.destroy(&r);
        }
    }
}

/// The window model changed: the popup goes with its app, or when another app took the focus.
pub fn wm_changed(app: &mut App) {
    let Some(p) = &app.ui.browser.addr.open else { return };
    let win = p.win;
    let gone = crate::wmc::window(&app.core.wm, win).is_none();
    let focus = app.core.wm.focus.0;
    if gone || (focus != 0 && focus != win) {
        close(app);
    }
}

// ---- rows ----

fn hay_match(words: &[String], title: &str, url: &str) -> bool {
    let hay = format!("{} {}", title, crate::browser::pages::short_url(url)).to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

fn refill(app: &mut App) {
    use crate::browser::pages::{icon_path, short_url};
    let Some(p) = app.ui.browser.addr.open.as_ref() else { return };
    let (kind, win, text, orig) = (p.kind, p.win, p.f.text.clone(), p.orig.clone());
    let icon = |app: &App, url: &str| icon_path(app, url).map(|p| p.to_string_lossy().into_owned());
    let mut rows: Vec<Row> = Vec::new();
    let mut sel = 0;
    let q = text.trim();
    if kind == Kind::Address && text == orig {
        // This page (Enter loads it again) and the latest other pages.
        if !orig.is_empty() {
            let title = crate::browser::tab_of(app, win).map(|(_, t)| t.title.clone()).filter(|t| !t.trim().is_empty());
            let short = short_url(&orig);
            rows.push(Row { group: "This page", title: title.unwrap_or_else(|| short.clone()), detail: short, go: Go::Url(orig.clone()), icon: icon(app, &orig) });
        }
        let (_, hist) = crate::browser::pages::rows(app);
        for h in hist.into_iter().filter(|h| h.url != orig).take(RECENT) {
            let short = short_url(&h.url);
            let title = if h.title.trim().is_empty() { short.clone() } else { h.title.clone() };
            rows.push(Row { group: "Recently visited", title, detail: short, go: Go::Url(h.url.clone()), icon: icon(app, &h.url) });
        }
    } else if kind == Kind::Tabs && q.is_empty() {
        for (_, w) in crate::browser::tabs_of(app, win) {
            let Some((_, t)) = w.and_then(|w| crate::browser::tab_of(app, w)) else { continue };
            let short = short_url(&t.url);
            let title = if t.title.trim().is_empty() { short.clone() } else { t.title.clone() };
            let (url, w) = (t.url.clone(), w.unwrap_or(0));
            if w == win {
                sel = rows.len();
            }
            rows.push(Row { group: "Tabs", title, detail: short, go: Go::Tab(w), icon: icon(app, &url) });
        }
    } else if !q.is_empty() {
        match crate::browser::address(q) {
            Some(u) => rows.push(Row { group: "", title: u.clone(), detail: "address".into(), go: Go::Url(u), icon: None }),
            None => rows.push(Row { group: "", title: q.to_string(), detail: "web search".into(), go: Go::Search(q.to_string()), icon: None }),
        }
        let words: Vec<String> = q.to_lowercase().split_whitespace().map(str::to_string).collect();
        // Open tabs, the apps' shown ones and their hidden ones (B-217), not the one being edited.
        let tabs: Vec<(u32, String, String)> = app
            .core
            .wm
            .windows
            .iter()
            .filter(|w| w.id != win && crate::browser::is_browser(app, w))
            .filter_map(|w| crate::browser::tab_of(app, w.id).map(|(_, t)| (w.id, t.title.clone(), t.url.clone())))
            .filter(|(_, title, url)| hay_match(&words, title, url))
            .take(TABS)
            .collect();
        for (id, title, url) in tabs {
            let short = short_url(&url);
            rows.push(Row { group: "Open tabs", title: if title.trim().is_empty() { short.clone() } else { title }, detail: short, go: Go::Tab(id), icon: icon(app, &url) });
        }
        let (bm, hist) = crate::browser::pages::rows(app);
        let page_rows = |pages: Vec<&crate::browser::pages::Page>, n: usize, group: &'static str| -> Vec<Row> {
            pages
                .into_iter()
                .filter(|p| hay_match(&words, &p.title, &p.url))
                .take(n)
                .map(|p| {
                    let short = short_url(&p.url);
                    let title = if p.title.trim().is_empty() { short.clone() } else { p.title.clone() };
                    Row { group, title, detail: short, go: Go::Url(p.url.clone()), icon: icon(app, &p.url) }
                })
                .collect()
        };
        rows.extend(page_rows(bm, MARKS, "Bookmarks"));
        rows.extend(page_rows(hist, HISTORY, "History"));
    }
    if let Some(p) = app.ui.browser.addr.open.as_mut() {
        p.rows = rows;
        p.sel = sel;
    }
}

// ---- input ----

pub fn key(app: &mut App, k: &KeyIn) {
    let Some(p) = app.ui.browser.addr.open.as_mut() else { return };
    let (word, sh) = (k.ctrl, k.shift);
    let before = p.f.text.clone();
    match k.sym {
        Keysym::Escape => return close(app),
        Keysym::Return | Keysym::KP_Enter => {
            let i = p.sel;
            return run(app, i, k.ctrl);
        }
        Keysym::Up => p.sel = p.sel.saturating_sub(1),
        Keysym::Down => p.sel = (p.sel + 1).min(p.rows.len().saturating_sub(1)),
        Keysym::Left if word => p.f.word_left(sh),
        Keysym::Left => p.f.left(sh),
        Keysym::Right if word => p.f.word_right(sh),
        Keysym::Right => p.f.right(sh),
        Keysym::Home => p.f.text_start(sh),
        Keysym::End => p.f.text_end(sh),
        Keysym::BackSpace => p.f.backspace(word),
        Keysym::Delete => p.f.delete(word),
        Keysym::a | Keysym::A | Keysym::l | Keysym::L if word => p.f.select_all(),
        Keysym::c | Keysym::C | Keysym::x | Keysym::X if word => {
            let s = p.f.selected().to_string();
            let cut = matches!(k.sym, Keysym::x | Keysym::X);
            if !s.is_empty() {
                if cut {
                    p.f.insert("", MAX_LEN);
                }
                if let Err(e) = crate::clipboard::copy_text(app, &s) {
                    eprintln!("luneod: address: copy: {e}");
                }
            }
        }
        Keysym::v | Keysym::V if word => {
            crate::clipboard::read_text(app, |app, t| {
                let Some(p) = app.ui.browser.addr.open.as_mut() else { return };
                // One line: an address or a search.
                let line = t.split_whitespace().collect::<Vec<_>>().join(" ");
                p.f.insert(&line, MAX_LEN);
                refill(app);
                place(app);
            });
            return;
        }
        _ => match k.text.as_deref() {
            Some(s) if !k.ctrl && !k.alt && !s.is_empty() && !s.chars().any(char::is_control) => p.f.insert(s, MAX_LEN),
            _ => {}
        },
    }
    let changed = app.ui.browser.addr.open.as_ref().is_some_and(|p| p.f.text != before);
    if changed {
        refill(app);
    }
    place(app);
}

/// Opens row `i` (`ctrl`: the other way, here ↔ new app).
fn run(app: &mut App, i: usize, ctrl: bool) {
    let Some(p) = app.ui.browser.addr.open.as_ref() else { return };
    let Some(row) = p.rows.get(i).cloned() else { return };
    let (kind, win, output) = (p.kind, p.win, p.output.clone());
    close(app);
    let url = match row.go {
        Go::Tab(id) => return crate::wmc::show_app(app, id, &output, false),
        Go::Url(u) => u,
        Go::Search(q) => app.core.config.palette.web_search.replace("{q}", &crate::search::url_encode(&q)),
    };
    // Ctrl+L: here, Ctrl+Enter a new app; Ctrl+T: a new tab, Ctrl+Enter a new app.
    let r = match (kind, ctrl) {
        (Kind::Address, false) if crate::browser::navigate(app, win, &url) => {
            crate::wmc::focus_window(app, win);
            return;
        }
        (Kind::New | Kind::Tabs, false) => crate::browser::open_tab(app, win, &url),
        _ => crate::browser::open(app, &url),
    };
    if let Err(e) = r {
        eprintln!("luneod: address: {e}");
    }
}

/// The address popup of a browser app.
pub static POPUP: Surface = Surface {
    draw,
    pointer: |app, ev| {
        if let Input::Click(r, x, y) = ev
            && let Some(Hit::AddrRow(i)) = app.hits(r).and_then(|h| h.at(*x, *y)).cloned()
        {
            run(app, i, false);
        }
    },
    images: images_loaded,
    ..SILENT
};

/// The transparent surface under it: a click beside the popup closes it.
pub static CATCHER: Surface = Surface {
    draw: |app, role| {
        app.present(role, |_, c, w, h| {
            c.rect(0.0, 0.0, w.max(1.0), h.max(1.0), Rgba(0, 0, 0, 0));
            Hits::default()
        });
    },
    pointer: |app, ev| {
        if let Input::Click(..) = ev {
            close(app);
        }
    },
    ..SILENT
};

// ---- surface ----

fn width(p: &Pop) -> f32 {
    if p.at.2 < 150.0 { W_NARROW } else { W_WIDE }
}

/// Places the catcher and the popup over the address field (sized to its rows) and draws it.
fn place(app: &mut App) {
    let Some(p) = app.ui.browser.addr.open.as_ref() else { return };
    let out = p.output.clone();
    let w = width(p);
    let (x, y) = (p.at.0 - 6.0, p.at.1 - (IN_H - crate::frame::WEB_ROW) / 2.0);
    let t = app.theme;
    let h = app.measure(1.0, |app, c| {
        let p = app.ui.browser.addr.open.as_ref().expect("open");
        paint(app, c, &t, p, w, &mut Hits::default())
    });
    let catcher = Role::AddrCatcher(out.clone());
    if !app.is_mapped(&catcher) {
        app.place(
            catcher.clone(),
            Spec {
                layer: Layer::Overlay,
                anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                size: (0, 0),
                margin: [0; 4],
                keyboard: KeyboardInteractivity::None,
                input: true,
                namespace: "luneo-addr-catcher",
                output: Some(out.clone()),
                tiny: true,
            },
        );
    }
    let role = Role::BrowserAddr(out.clone());
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::LEFT,
        size: ((w + 2.0 * M) as u32, (h + 2.0 * M).ceil() as u32),
        margin: [(y - M).round() as i32, 0, 0, (x - M).round() as i32],
        keyboard: KeyboardInteractivity::Exclusive,
        input: true,
        namespace: "luneo-addr",
        output: Some(out),
        tiny: false,
    };
    app.place(role.clone(), spec);
    draw(app, &role);
    draw(app, &catcher);
}

/// Paints a (configured) surface of the popup.
fn draw(app: &mut App, role: &Role) {
    let Some(w) = app.ui.browser.addr.open.as_ref().map(width) else { return };
    let t = app.theme;
    app.present(role, move |app, c, _, _| {
        let mut hits = Hits::default();
        if let Some(p) = app.ui.browser.addr.open.as_ref() {
            paint(app, c, &t, p, w, &mut hits);
        }
        hits
    });
}

/// Site icons arrived.
fn images_loaded(app: &mut App) {
    for r in app.roles() {
        if matches!(r, Role::BrowserAddr(_)) {
            draw(app, &r);
        }
    }
}

/// Paints the popup at (M, M) and returns its height.
fn paint(app: &App, c: &mut Canvas, t: &Theme, p: &Pop, w: f32, hits: &mut Hits) -> f32 {
    use crate::draw::{fit, icon, ui};
    let mut groups = 0;
    let mut last = "";
    for r in &p.rows {
        if !r.group.is_empty() && r.group != last {
            groups += 1;
        }
        last = r.group;
    }
    let rows_h = p.rows.len() as f32 * ROW_H + groups as f32 * GROUP_H + if p.rows.is_empty() { 0.0 } else { 4.0 };
    let h = IN_H + 1.0 + rows_h + 1.0 + FOOT_H;
    let (x0, y0) = (M, M);
    c.shadow(x0, y0 + 4.0, w, h, 9.0, 10.0, Rgba(0, 0, 0, 160));
    c.rrect(x0, y0, w, h, 9.0, t.surface);
    c.border(x0, y0, w, h, 9.0, 1.0, t.line_strong);

    // The input: a lock for this page's https address, else a search glyph.
    let tf = ui(t, 12.5, false);
    let cy = y0 + IN_H / 2.0;
    let mut tx = x0 + PAD;
    let (g, gcol) = match (p.kind, p.f.text == p.orig && !p.orig.is_empty()) {
        (Kind::Address, true) if p.orig.starts_with("https://") => ("\u{f023}", t.ok),
        (Kind::Address, true) if p.orig.starts_with("http://") => ("\u{f09c}", t.warn),
        _ => ("\u{f002}", t.muted),
    };
    tx += c.text(tx, cy, g, icon(11.0), gcol) + 7.0;
    let mut right = x0 + w - PAD;
    if p.kind == Kind::New {
        let tag = "new tab";
        let kf = crate::draw::num(t, 11.0, false);
        let tw = c.measure(tag, kf) + 10.0;
        right -= tw;
        c.border(right, cy - 8.0, tw, 16.0, 4.0, 1.0, t.line_strong);
        c.text(right + 5.0, cy, tag, kf, t.faint);
        right -= 8.0;
    }
    let room = (right - tx).max(10.0);
    c.clip(tx, y0, room, IN_H);
    let text = &p.f.text;
    let cur_x = c.measure(&text[..p.f.cur.min(text.len())], tf);
    // Long addresses scroll so the cursor stays in view.
    let shift = (cur_x - room + 8.0).max(0.0);
    let bx = tx - shift;
    if let Some((a, b)) = p.f.sel() {
        let xa = c.measure(&text[..a], tf);
        let xb = c.measure(&text[..b], tf);
        c.rect(bx + xa, cy - 9.0, xb - xa, 18.0, t.accent.with_alpha(0.35));
    }
    if text.is_empty() {
        c.text(tx, cy, "Address or search", tf, t.faint);
    } else {
        c.text(bx, cy, text, tf, t.text);
    }
    c.rect(bx + cur_x, cy - 7.0, 1.5, 14.0, t.accent);
    c.unclip();
    let mut y = y0 + IN_H;
    c.rect(x0 + 1.0, y, w - 2.0, 1.0, t.line);
    y += 1.0;

    // Rows.
    let gf = ui(t, 10.5, false);
    let rf = ui(t, 12.0, false);
    let df = ui(t, t.fs_label, false);
    let kf = crate::draw::num(t, 11.0, false);
    if !p.rows.is_empty() {
        y += 2.0;
    }
    let mut last = "";
    for (i, r) in p.rows.iter().enumerate() {
        if !r.group.is_empty() && r.group != last {
            c.text(x0 + PAD, y + GROUP_H / 2.0 + 2.0, r.group, gf, t.muted);
            y += GROUP_H;
        }
        last = r.group;
        let on = i == p.sel;
        if on {
            c.rect(x0 + 1.0, y, w - 2.0, ROW_H, t.surface_hi);
            c.rect(x0 + 1.0, y, 3.0, ROW_H, t.accent);
        }
        let rcy = y + ROW_H / 2.0;
        let ix = x0 + PAD;
        let isz = 18.0;
        match (&r.go, &r.icon) {
            (Go::Search(_), _) => {
                let gw = c.measure("\u{f002}", icon(10.0));
                c.text(ix + (isz - gw) / 2.0, rcy, "\u{f002}", icon(10.0), t.muted);
            }
            (_, ic) => crate::frame::tile(app, c, t, ix, rcy - isz / 2.0, isz, ic.as_deref(), &r.detail),
        }
        let hint = match (&r.go, on) {
            (_, false) if matches!(r.go, Go::Tab(_)) => "open · jump".to_string(),
            (_, false) => String::new(),
            (Go::Tab(_), true) => "jump ↵".into(),
            (_, true) if p.kind == Kind::Address && r.group == "This page" => "reload ↵".into(),
            (_, true) if p.kind == Kind::Address => "open here ↵".into(),
            (_, true) => "new tab ↵".into(),
        };
        let hw = if hint.is_empty() { 0.0 } else { c.measure(&hint, kf) };
        if hw > 0.0 {
            c.text(x0 + w - PAD - hw, rcy, &hint, kf, if on { t.accent } else { t.faint });
        }
        let tx = ix + isz + 7.0;
        let avail = x0 + w - PAD - hw - 10.0 - tx;
        let title = fit(c, &r.title, rf, avail * 0.62);
        let tw = c.text(tx, rcy, &title, rf, t.text);
        let rest = avail - tw - 8.0;
        if rest > 30.0 {
            let d = fit(c, &r.detail, df, rest);
            c.text(tx + tw + 8.0, rcy, &d, df, t.muted);
        }
        hits.push(x0, y, w, ROW_H, Hit::AddrRow(i));
        y += ROW_H;
    }
    if !p.rows.is_empty() {
        y += 2.0;
    }

    // Footer: the keys.
    c.rect(x0 + 1.0, y, w - 2.0, 1.0, t.line);
    y += 1.0;
    let fcy = y + FOOT_H / 2.0;
    let ff = ui(t, 11.0, false);
    let keys: [(&str, &str); 3] = match p.kind {
        Kind::Address => [("↵", "open here"), ("Ctrl ↵", "as new app"), ("Esc", "close")],
        Kind::New | Kind::Tabs => [("↵", "new tab"), ("Ctrl ↵", "as new app"), ("Esc", "close")],
    };
    let mut fx = x0 + PAD;
    for (k, label) in keys {
        let kw = c.measure(k, kf) + 8.0;
        c.border(fx, fcy - 7.0, kw, 14.0, 3.0, 1.0, t.line_strong);
        c.text(fx + 4.0, fcy, k, kf, t.muted);
        fx += kw + 4.0;
        fx += c.text(fx, fcy, label, ff, t.faint) + 12.0;
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_all_words_in_title_or_address() {
        let w = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        assert!(hay_match(&w("mond ph"), "Mondphasen Dezember", "https://www.timeanddate.de/mond/phasen"));
        assert!(hay_match(&w("timeanddate"), "", "https://www.timeanddate.de/"));
        assert!(!hay_match(&w("mond nasa"), "Mondphasen", "https://timeanddate.de/"));
    }
}
