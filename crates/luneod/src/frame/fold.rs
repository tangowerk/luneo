//! What folds out over the frame's column: the notes under their status chip, or the tabs of the website app in front
//! under its entry. A click beside it, or the pointer leaving the frame, folds it up.

use luneo_render::{Canvas, Rgba};

use super::{FHit, I_NOTE, ITEMS_MAX, PAD, TAB_H, WEB_ROW, WebView, fitted, paint_tab_menu, paint_tabs};
use crate::draw;
use crate::app::{App, Role};
use crate::appinfo::notes::{GENERAL, Notes};
use crate::hits::{Hit, Hits};
use crate::theme::Theme;

const EDGE: f32 = 5.0;
/// Notes of one app shown; the window has the rest.
const NOTES_MAX: usize = 12;

/// Which one is out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Open {
    Notes,
    /// The tabs of this app (its shown window).
    Tabs(u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum View {
    Notes(Vec<Row>),
    Tabs(WebView),
}

/// A line of the notes: whose they are, a new one, a note, a line of a checklist, the way to all of them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Row {
    Head(String),
    New(String),
    Note(String, u64, String),
    Item(String),
    All,
}

/// What is out on output `out`.
pub fn view(app: &mut App, out: &str) -> Option<View> {
    let (_, what) = app.ui.frame.fold.clone().filter(|(o, _)| o == out)?;
    match what {
        Open::Notes => Some(View::Notes(note_rows(app, out))),
        Open::Tabs(win) => {
            let web = super::web_view(app, out).filter(|w| w.win == win);
            // Another app in front folds it up for good.
            if web.is_none() {
                app.ui.frame.fold = None;
            }
            web.map(View::Tabs)
        }
    }
}

/// Those of the app in front, then the general ones; all others are in the Notes window.
fn note_rows(app: &mut App, out: &str) -> Vec<Row> {
    let front = super::front_app(app, out).and_then(|id| crate::wmc::window(&app.core.wm, id).cloned()).map(|w| {
        let key = crate::appinfo::notes::app_key(app, w.id);
        let name = if crate::appinfo::notes::is_dir(&key) { crate::folders::label(&key) } else { super::name_of(app, &w) };
        (key, name)
    });
    // A window that doesn't say what it is keeps no notes, and the Notes window has them all.
    let front = front.filter(|(k, _)| k != "app:" && k != GENERAL);
    let mut of = front.into_iter().collect::<Vec<_>>();
    of.push((GENERAL.to_string(), "Inbox".to_string()));
    rows(of.into_iter().map(|(k, name)| (crate::appinfo::notes::notes_of(app, &k), k, name)).collect())
}

fn rows(of: Vec<(Notes, String, String)>) -> Vec<Row> {
    let mut out = Vec::new();
    for (n, key, name) in of {
        out.push(Row::Head(name));
        out.push(Row::New(key.clone()));
        some(&mut out, &key, n);
    }
    out.push(Row::All);
    out
}

/// An app's notes, the newest first, and its checklist.
fn some(out: &mut Vec<Row>, key: &str, n: Notes) {
    out.extend(n.notes.into_iter().take(NOTES_MAX).map(|n| Row::Note(key.to_string(), n.id, n.title)));
    if let Some(l) = n.list {
        out.push(Row::Note(key.to_string(), l.id, l.title));
        out.extend(l.items.iter().take(ITEMS_MAX).map(|i| format!("· {i}")).map(Row::Item));
        if l.items.len() > ITEMS_MAX {
            out.push(Row::Item(format!("· {} more", l.items.len() - ITEMS_MAX)));
        }
    }
}

pub fn toggle(app: &mut App, out: &str, what: Open) {
    let this = Some((out.to_string(), what));
    let open = app.ui.frame.fold == this;
    app.ui.frame.fold = if open { None } else { this };
    app.ui.frame.fold_scroll = (0.0, 0.0);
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

pub fn scroll(app: &mut App, dy: f32) {
    let (at, max) = app.ui.frame.fold_scroll;
    app.ui.frame.fold_scroll.0 = (at + dy).clamp(0.0, max);
}

/// The browser's lines besides its tabs: what the narrow column's entry leaves out.
fn web_lines(wv: &WebView, t: &Theme, small: bool) -> Vec<(&'static str, &'static str, FHit, Rgba)> {
    if !small {
        return Vec::new();
    }
    let star = if wv.marked { ("\u{f005}", "Bookmarked", FHit::WebStar(wv.win), t.accent) } else { ("\u{f006}", "Bookmark", FHit::WebStar(wv.win), t.muted) };
    vec![("\u{f061}", "Forward", FHit::WebForward(wv.win), t.muted), star]
}

impl View {
    /// Its whole height.
    pub fn height(&self, small: bool) -> f32 {
        let n = match self {
            View::Notes(r) => r.len(),
            View::Tabs(v) => v.tabs.len() + usize::from(v.more > 0) + 1 + if small { 2 } else { 0 },
        };
        n as f32 * TAB_H + 2.0 * EDGE
    }
}

/// Paints it at `y`, `h` high; after everything else.
#[allow(clippy::too_many_arguments)]
pub fn paint(app: &App, c: &mut Canvas, t: &Theme, v: &View, y: f32, h: f32, scroll: f32, w: f32, small: bool, hits: &mut Hits) {
    let (x, bw) = (6.0, w - 12.0);
    c.rrect(x + 1.0, y + 2.0, bw, h, 9.0, Rgba(0, 0, 0, 60));
    c.rrect(x, y, bw, h, 9.0, t.surface_2);
    c.border(x, y, bw, h, 9.0, 1.0, t.line_strong);
    // Nothing below it takes a click.
    hits.push(x, y, bw, h, FHit::Fold);
    let (ix, iw) = (x + EDGE, bw - 2.0 * EDGE);
    match v {
        View::Notes(rows) => paint_notes(c, t, rows, [ix, y + EDGE, iw, h - 2.0 * EDGE], scroll, hits),
        View::Tabs(wv) => {
            let mut cy = y + EDGE;
            let (tf, gf) = (draw::ui(t, 12.0, false), draw::icon(10.0));
            for (g, label, hit, col) in web_lines(wv, t, small) {
                let my = cy + TAB_H / 2.0;
                let gw = c.measure(g, gf);
                c.text(ix + 6.0 + (14.0 - gw) / 2.0, my, g, gf, col);
                fitted(c, ix + 27.0, my, label, tf, iw - 33.0, t.muted);
                hits.push(ix, cy, iw, TAB_H, hit);
                cy += TAB_H;
            }
            // A tab row's menu over everything after it (its regions win).
            if let Some((mx, my, mw, win)) = paint_tabs(app, c, t, wv, ix, cy, iw, hits) {
                paint_tab_menu(c, t, mx, my, mw, win, hits);
            }
        }
    }
}

/// A click on a note opens it, one on "New note" writes one there.
fn paint_notes(c: &mut Canvas, t: &Theme, rows: &[Row], [x, top, w, h]: [f32; 4], scroll: f32, hits: &mut Hits) {
    let bottom = top + h;
    let (f, gf) = (draw::ui(t, 12.0, false), draw::icon(11.0));
    let lf = draw::ui(t, t.fs_label, false);
    c.clip(x, top, w, h);
    let mut y = top - scroll;
    for r in rows {
        let (a, b) = (y.max(top), (y + TAB_H).min(bottom));
        if b > a {
            let cy = y + TAB_H / 2.0;
            let (glyph, text, col, hit) = match r {
                Row::Head(s) => {
                    fitted(c, x + 6.0, cy + 2.0, s, lf, w - 12.0, t.muted);
                    y += TAB_H;
                    continue;
                }
                Row::New(key) => ("\u{f067}", "New note", t.accent, Some(FHit::Note(key.clone(), None))),
                Row::Note(key, id, s) => (I_NOTE, s.as_str(), t.text, Some(FHit::Note(key.clone(), Some(*id)))),
                Row::Item(s) => ("", s.as_str(), t.muted, None),
                Row::All => ("\u{f002}", "All notes", t.muted, Some(FHit::AllNotes)),
            };
            let gw = c.measure(glyph, gf);
            c.text(x + 6.0 + (14.0 - gw) / 2.0, cy, glyph, gf, if hit.as_ref().is_some_and(|h| matches!(h, FHit::Note(_, None))) { t.accent } else { t.faint });
            fitted(c, x + 27.0, cy, text, f, w - 33.0, col);
            if let Some(hit) = hit {
                hits.push(x, a, w, b - a, hit);
            }
        }
        y += TAB_H;
    }
    c.unclip();
}

/// Where the address popup goes for browser app `win` on `out` (x, y, width; the column's whole width), if its entry shows.
pub fn address_rect(app: &App, out: &str, win: u32) -> Option<(f32, f32, f32)> {
    let role = Role::FrameList(out.to_string());
    let w = app.surface_size(&role)?.0 as f32;
    let (r, _) = app.hits(&role)?.regions().iter().find(|(_, h)| *h == Hit::Frame(FHit::WebAddress(win)))?;
    Some((PAD, r[1] + (r[3] - WEB_ROW) / 2.0, w - 2.0 * PAD))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_of_the_app_in_front_come_first() {
        use crate::appinfo::notes::{List, Note};
        let note = |id, t: &str| Note { id, path: String::new(), title: t.into(), text: t.into() };
        let front = Notes { notes: vec![note(2, "new"), note(1, "old")], list: Some(List { id: 3, title: "Todo".into(), items: vec!["one".into()] }) };
        let head = |s: &str| Row::Head(s.into());
        let row = |i, s: &str| Row::Note("~/p/site".into(), i, s.into());
        assert_eq!(rows(vec![(front, "~/p/site".into(), "site".into()), (Notes::default(), GENERAL.into(), "Inbox".into())]), [
            head("site"), Row::New("~/p/site".into()), row(2, "new"), row(1, "old"), row(3, "Todo"), Row::Item("· one".into()),
            head("Inbox"), Row::New(GENERAL.into()), Row::All,
        ]);
    }
}
