//! The slim row over the app list (mockups/frame-calm, variant C): the browser controls of the app
//! in front, or its notes and what is known of a coding agent in it. One row of a fixed height, whatever is in front, so the app list never
//! moves. Its button folds the tabs, the bookmark star, notes and checklist out over the list.

use luneo_render::{Canvas, Rgba};

use super::{FHit, I_NOTE, ITEMS_MAX, NOTE_H, NOTES_MAX, PAD, TAB_H, WEB_ROW, WebView, fitted, paint_tab_menu, paint_tabs};
use crate::app::{App, Role};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

pub const H: f32 = 32.0;
const BTN: f32 = 22.0;
const I_DOWN: &str = "\u{f078}";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct View {
    win: u32,
    name: String,
    web: Option<WebView>,
    /// Its notes (id, first line) and checklist (title, items), by its identity (B-199 S4).
    notes: Vec<(u64, String)>,
    list: Option<(String, Vec<String>)>,
    /// What is known of the coding agent in it.
    agent: Vec<(&'static str, String)>,
    open: bool,
}

/// The row of output `out`; None: no app is in front there.
pub fn view(app: &mut App, out: &str) -> Option<View> {
    let win = super::front_app(app, out)?;
    let w = crate::wmc::window(&app.core.wm, win)?.clone();
    let name = super::name_of(app, &w);
    let key = crate::appinfo::notes::app_key(app, win);
    let n = crate::appinfo::notes::notes_of(app, &key);
    let notes = n.notes.iter().map(|n| (n.id, n.text.lines().next().unwrap_or_default().to_string())).collect();
    let web = super::web_view(app, out);
    // Folded out for one app: another one in front folds it up for good.
    if app.ui.frame.fold.as_ref().is_some_and(|(o, w)| o == out && *w != win) {
        app.ui.frame.fold = None;
    }
    let open = is_open(app, out);
    let agent = crate::agents::in_window(app, &crate::wmc::addr(win)).map(|s| agent_lines(app, s)).unwrap_or_default();
    Some(View { win, name, web, notes, list: n.list.map(|l| (l.title, l.items)), agent, open })
}

/// The coding agent in the app in front: the same lines for each, as far as it says them.
fn agent_lines(app: &App, s: &crate::agents::Session) -> Vec<(&'static str, String)> {
    let d = &s.detail;
    let phase = crate::agents::phase_of(app, s);
    let mut v = vec![("Agent", s.agent.label().to_string())];
    let mut add = |k, x: String| {
        if !x.is_empty() {
            v.push((k, x));
        }
    };
    add("Model", d.model.clone());
    add("State", phase.label().to_string());
    if let (Some((tool, target)), crate::agents::Phase::Working | crate::agents::Phase::NeedsYou) = (&d.activity, phase) {
        add(if phase == crate::agents::Phase::Working { "Now" } else { "Asks" }, format!("{tool} {target}"));
    }
    add("Topic", crate::agents::topic(app, s).unwrap_or_default());
    add("Context", crate::agents::context(d));
    add("Branch", d.branch.clone());
    v
}

pub fn toggle(app: &mut App, out: &str, win: u32) {
    let this = Some((out.to_string(), win));
    let open = app.ui.frame.fold == this;
    app.ui.frame.fold = if open { None } else { this };
    super::touch(app);
}

/// Folds it up. True: it was out.
pub fn close(app: &mut App) -> bool {
    let was = app.ui.frame.fold.take().is_some();
    if was {
        super::touch(app);
    }
    was
}

/// It is folded out on `out` and shows at list-local x, y (as last painted).
pub fn holds(app: &App, out: &str, x: f32, y: f32) -> bool {
    app.hits(&Role::FrameList(out.to_string())).is_some_and(|h| {
        h.regions().iter().any(|(r, h)| *h == Hit::Frame(FHit::Fold) && x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])
    })
}

pub fn is_open(app: &App, out: &str) -> bool {
    app.ui.frame.fold.as_ref().is_some_and(|(o, _)| o == out)
}

impl View {
    /// What the button says; None: nothing to fold out, a new note instead.
    fn button(&self, small: bool) -> Option<String> {
        let many = |n: usize, one: &str| if small { n.to_string() } else { format!("{n} {one}{}", if n == 1 { "" } else { "s" }) };
        match &self.web {
            Some(w) => Some(many((w.tabs.len() + w.more).max(1), "tab")),
            None if !self.notes.is_empty() => Some(many(self.notes.len(), "note")),
            None if !self.agent.is_empty() => Some(if small { String::new() } else { "info".to_string() }),
            None => self.list.as_ref().map(|_| if small { String::new() } else { "list".to_string() }),
        }
    }
}

pub fn paint(c: &mut Canvas, t: &Theme, v: Option<&View>, y: f32, w: f32, small: bool, hits: &mut Hits) {
    let (x, rw, cy) = (PAD, w - 2.0 * PAD, y + H / 2.0);
    c.rrect(x, y, rw, H, 8.0, t.surface_2);
    c.border(x, y, rw, H, 8.0, t.border.max(1.0), t.line);
    let (tf, lf) = (panel::ui(t, 12.0, false), panel::ui(t, t.fs_label, false));
    let Some(v) = v else {
        fitted(c, x + 9.0, cy, "No app in front", lf, rw - 18.0, t.faint);
        return;
    };
    // The button on the right.
    let mut right = x + rw - 9.0;
    let (label, hit) = match v.button(small) {
        Some(s) => {
            let f = panel::icon(9.0);
            right -= c.measure(I_DOWN, f).max(9.0);
            c.text(right, cy, if v.open { "\u{f077}" } else { I_DOWN }, f, t.muted);
            right -= 5.0;
            (s, FHit::Unfold(v.win))
        }
        None => ("+ note".to_string(), FHit::Note(v.win, None)),
    };
    let lw = c.measure(&label, lf);
    right -= lw;
    c.text(right, cy, &label, lf, if v.open { t.text } else { t.muted });
    right -= 7.0;
    hits.push(right, y, x + rw - right, H, Hit::Frame(hit));
    let Some(wv) = &v.web else {
        fitted(c, x + 9.0, cy, &v.name, tf, right - x - 9.0, t.muted);
        return;
    };
    let f = panel::icon(12.0);
    let mut bx = x + 3.0;
    let all = [("\u{f060}", FHit::WebBack(v.win)), ("\u{f061}", FHit::WebForward(v.win)), ("\u{f021}", FHit::WebReload(v.win))];
    // The narrow column has room for "back" alone; the others are in the fold.
    for (g, hit) in all.into_iter().take(if small { 1 } else { 3 }) {
        let col = if wv.loading && matches!(hit, FHit::WebReload(_)) { t.accent } else { t.text };
        let gw = c.measure(g, f);
        c.text(bx + (BTN - gw) / 2.0, cy, g, f, col);
        hits.push(bx, y, BTN, H, Hit::Frame(hit));
        bx += BTN;
    }
    // The address: the host, a mark only when it isn't encrypted.
    let ax = bx;
    let mut tx = ax + 4.0;
    if wv.secure == Some(false) {
        tx += c.text(tx, cy, "\u{f09c}", panel::icon(10.0), t.warn) + 5.0;
    }
    fitted(c, tx, cy, &wv.host, tf, (right - tx).max(0.0), t.text);
    hits.push(ax, y, (right - ax).max(0.0), H, Hit::Frame(FHit::WebAddress(v.win)));
}

/// What is folded out, over the app list; painted after everything else.
#[allow(clippy::too_many_arguments)]
pub fn paint_fold(app: &App, c: &mut Canvas, t: &Theme, v: &View, y: f32, w: f32, small: bool, hits: &mut Hits) {
    if !v.open {
        return;
    }
    let (x, bw) = (6.0, w - 12.0);
    // The browser's lines besides its tabs: what the narrow row leaves out, and the star.
    let mut web: Vec<(&str, &str, FHit, Rgba)> = Vec::new();
    if let Some(wv) = &v.web {
        if small {
            web.push(("\u{f061}", "Forward", FHit::WebForward(v.win), t.muted));
            web.push(("\u{f021}", "Reload", FHit::WebReload(v.win), if wv.loading { t.accent } else { t.muted }));
        }
        web.push(if wv.marked { ("\u{f005}", "Bookmarked", FHit::WebStar(v.win), t.accent) } else { ("\u{f006}", "Bookmark", FHit::WebStar(v.win), t.muted) });
    }
    let tabs_h = v.web.as_ref().map_or(0.0, |wv| (wv.tabs.len() + usize::from(wv.more > 0) + 1) as f32 * TAB_H);
    let web_h = if v.web.is_some() { tabs_h + web.len() as f32 * TAB_H + 9.0 } else { 0.0 };
    let items = v.list.as_ref().map_or(0, |(_, i)| 1 + i.len().min(ITEMS_MAX));
    let notes_h = (v.notes.len().min(NOTES_MAX) + items + 1) as f32 * NOTE_H;
    let agent_h = if v.agent.is_empty() { 0.0 } else { v.agent.len() as f32 * NOTE_H + 9.0 };
    let bh = 5.0 + web_h + agent_h + notes_h + 5.0;
    c.rrect(x + 1.0, y + 2.0, bw, bh, 9.0, Rgba(0, 0, 0, 60));
    c.rrect(x, y, bw, bh, 9.0, t.surface_2);
    c.border(x, y, bw, bh, 9.0, 1.0, t.line_strong);
    // Nothing below it takes a click.
    hits.push(x, y, bw, bh, Hit::Frame(FHit::Fold));
    let (ix, iw) = (x + 5.0, bw - 10.0);
    let mut cy = y + 5.0;
    let mut menu = None;
    if let Some(wv) = &v.web {
        menu = paint_tabs(app, c, t, wv, ix, cy, iw, hits);
        cy += tabs_h;
        let (tf, gf) = (panel::ui(t, 12.0, false), panel::icon(10.0));
        for (g, label, hit, col) in web {
            let my = cy + TAB_H / 2.0;
            let gw = c.measure(g, gf);
            c.text(ix + 6.0 + (14.0 - gw) / 2.0, my, g, gf, col);
            fitted(c, ix + 27.0, my, label, tf, iw - 33.0, t.muted);
            hits.push(ix, cy, iw, TAB_H, Hit::Frame(hit));
            cy += TAB_H;
        }
        c.rect(ix + 4.0, cy + 4.0, iw - 8.0, 1.0, t.line);
        cy += 9.0;
    }
    if !v.agent.is_empty() {
        let f = panel::ui(t, t.fs_label, false);
        let kw = v.agent.iter().map(|(k, _)| c.measure(k, f)).fold(0.0, f32::max) + 10.0;
        for (k, x) in &v.agent {
            let my = cy + NOTE_H / 2.0;
            c.text(ix + 6.0, my, k, f, t.faint);
            fitted(c, ix + 6.0 + kw, my, x, f, iw - 12.0 - kw, if *k == "Asks" { t.warn } else { t.text });
            cy += NOTE_H;
        }
        c.rect(ix + 4.0, cy + 4.0, iw - 8.0, 1.0, t.line);
        cy += 9.0;
    }
    paint_notes(c, t, v, ix, cy, iw, hits);
    // A tab row's menu over everything after it (its regions win).
    if let Some((mx, my, mw, win)) = menu {
        paint_tab_menu(c, t, mx, my, mw, win, hits);
    }
}

/// The app's notes and checklist; a click on a note opens it.
fn paint_notes(c: &mut Canvas, t: &Theme, v: &View, x: f32, mut y: f32, w: f32, hits: &mut Hits) {
    let (nx, maxw) = (x + 6.0, w - 12.0);
    let (f, gf) = (panel::ui(t, t.fs_label, false), panel::icon(11.0));
    let mut line = |c: &mut Canvas, glyph: &str, text: &str, col: Rgba, hit: Option<FHit>| {
        let cy = y + NOTE_H / 2.0;
        let gw = if glyph.is_empty() { 0.0 } else { c.text(nx, cy, glyph, gf, t.faint) + 5.0 };
        fitted(c, nx + gw, cy, text, f, maxw - gw, col);
        if let Some(h) = hit {
            hits.push(x, y, w, NOTE_H, Hit::Frame(h));
        }
        y += NOTE_H;
    };
    for (id, text) in v.notes.iter().rev().take(NOTES_MAX).rev() {
        line(c, I_NOTE, text, t.text, Some(FHit::Note(v.win, Some(*id))));
    }
    if let Some((title, items)) = &v.list {
        line(c, "", title, t.muted, None);
        for i in items.iter().take(ITEMS_MAX) {
            line(c, "", &format!("· {i}"), t.text, None);
        }
    }
    let more = v.notes.len().saturating_sub(NOTES_MAX);
    let add = if more > 0 { format!("+ note  ·  {more} more in search (+)") } else { "+ note".into() };
    line(c, "", &add, t.faint, Some(FHit::Note(v.win, None)));
}

/// Where the address popup goes for browser app `win` on `out` (x, y, width; the row's whole width),
/// if the row shows it.
pub fn address_rect(app: &App, out: &str, win: u32) -> Option<(f32, f32, f32)> {
    let role = Role::FrameList(out.to_string());
    let w = app.surface_size(&role)?.0 as f32;
    let (r, _) = app.hits(&role)?.regions().iter().find(|(_, h)| *h == Hit::Frame(FHit::WebAddress(win)))?;
    Some((PAD, r[1] + (r[3] - WEB_ROW) / 2.0, w - 2.0 * PAD))
}
