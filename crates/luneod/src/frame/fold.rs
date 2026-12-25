//! What folds out over the frame's column: the notes under their status chip, or the tabs of the website app in front
//! under its entry. A click beside it, or the pointer leaving the frame, folds it up.

use luneo_render::{Canvas, Rgba};

use super::{FHit, I_NOTE, ITEMS_MAX, PAD, TAB_H, WEB_ROW, WebView, fitted, paint_tab_menu, paint_tabs};
use crate::draw;
use crate::app::{App, Role};
use crate::appinfo::notes::{ARCHIVE, GENERAL, Notes};
use crate::hits::{Hit, Hits};
use crate::theme::Theme;

const EDGE: f32 = 5.0;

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

/// A line of the notes: whose they are, a new one, a note, a line of a checklist.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Row {
    Head(String),
    New(String),
    Note(String, u64, String),
    Item(String),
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

/// The app in front first, then the general ones, then every other app with notes.
fn note_rows(app: &mut App, out: &str) -> Vec<Row> {
    let front = super::front_app(app, out).and_then(|id| crate::wmc::window(&app.core.wm, id).cloned()).map(|w| {
        let name = super::name_of(app, &w);
        (crate::appinfo::notes::app_key(app, w.id), name)
    });
    // A window that doesn't say what it is keeps no notes.
    let front = front.filter(|(k, _)| k != "app:");
    rows(front, crate::appinfo::notes::all(app))
}

fn rows(front: Option<(String, String)>, mut all: Vec<(String, Notes)>) -> Vec<Row> {
    let mut out = Vec::new();
    let mut first = front.into_iter().collect::<Vec<_>>();
    first.push((GENERAL.to_string(), "General".to_string()));
    for (key, name) in first {
        let i = all.iter().position(|(k, _)| *k == key);
        let n = i.map(|i| all.swap_remove(i).1).unwrap_or_default();
        out.push(Row::Head(name));
        out.push(Row::New(key.clone()));
        some(&mut out, &key, n);
    }
    all.retain(|(_, n)| !n.notes.is_empty() || n.list.is_some());
    all.sort_by(|a, b| (a.0 == ARCHIVE).cmp(&(b.0 == ARCHIVE)).then_with(|| label(&a.0).cmp(label(&b.0))));
    for (key, n) in all {
        out.push(Row::Head(label(&key).to_string()));
        some(&mut out, &key, n);
    }
    out
}

/// An app's notes, the newest first, and its checklist.
fn some(out: &mut Vec<Row>, key: &str, n: Notes) {
    out.extend(n.notes.iter().rev().map(|n| Row::Note(key.to_string(), n.id, n.text.lines().next().unwrap_or_default().to_string())));
    if let Some(l) = n.list {
        out.push(Row::Item(l.title));
        out.extend(l.items.iter().take(ITEMS_MAX).map(|i| format!("· {i}")).map(Row::Item));
        if l.items.len() > ITEMS_MAX {
            out.push(Row::Item(format!("· {} more", l.items.len() - ITEMS_MAX)));
        }
    }
}

/// An identity in short: a folder's name, an app id, a site.
fn label(key: &str) -> &str {
    if key == ARCHIVE {
        return "Older notes";
    }
    let k = key.strip_prefix("app:").or_else(|| key.strip_prefix("web:")).unwrap_or(key);
    k.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(k)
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
    hits.push(x, y, bw, h, Hit::Frame(FHit::Fold));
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
                hits.push(ix, cy, iw, TAB_H, Hit::Frame(hit));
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
            };
            let gw = c.measure(glyph, gf);
            c.text(x + 6.0 + (14.0 - gw) / 2.0, cy, glyph, gf, if hit.as_ref().is_some_and(|h| matches!(h, FHit::Note(_, None))) { t.accent } else { t.faint });
            fitted(c, x + 27.0, cy, text, f, w - 33.0, col);
            if let Some(hit) = hit {
                hits.push(x, a, w, b - a, Hit::Frame(hit));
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
        let n = |v: &[&str]| -> Notes {
            let notes: Vec<_> = v.iter().enumerate().map(|(i, t)| serde_json::json!({ "id": i + 1, "text": t, "t": 0, "created": 0, "at": 0 })).collect();
            serde_json::from_value(serde_json::json!({ "notes": notes })).unwrap()
        };
        let all = vec![("archive".into(), n(&["z"])), ("app:firefox".into(), n(&["a"])), ("~/p/luneo".into(), n(&["old", "new\nmore"])), ("~/p/none".into(), n(&[]))];
        let v = rows(Some(("~/p/luneo".into(), "luneo".into())), all);
        let head = |s: &str| Row::Head(s.into());
        let note = |k: &str, i, s: &str| Row::Note(k.into(), i, s.into());
        assert_eq!(v, [
            head("luneo"), Row::New("~/p/luneo".into()), note("~/p/luneo", 2, "new"), note("~/p/luneo", 1, "old"),
            head("General"), Row::New(GENERAL.into()),
            head("firefox"), note("app:firefox", 1, "a"),
            head("Older notes"), note("archive", 1, "z"),
        ]);
        // No app in front: general notes can still be written.
        assert_eq!(rows(None, Vec::new()), [head("General"), Row::New(GENERAL.into())]);
    }
}
