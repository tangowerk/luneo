//! The notifications in the frame (mockups/frame-calm): everything the panel's feed has, and the
//! waiting agents, at the bottom of the column, over the bottom block. Their area has a fixed
//! height and scrolls; a click does what it does in the panel, × removes one, the arrow unfolds a long
//! text. While a recording or a screen share runs only their number shows.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use luneo_render::Canvas;

use super::{FHit, PAD, fitted, mix};
use crate::app::App;
use crate::items::{Kind, Target, Urgency};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

/// The header line, and the line of the folded quiet ones.
const HEAD: f32 = 24.0;
const QUIET: f32 = 24.0;
const ICON: f32 = 22.0;
const LINE: f32 = 15.0;
/// Lines of text while folded, and unfolded.
const LINES: usize = 2;
const LINES_FULL: usize = 14;
/// Rows laid out at most (the header counts all).
const MAX: usize = 60;
/// Room over the header.
pub const GAP: f32 = 8.0;
/// Height of their area, header included: about three.
const H: f32 = 206.0;

#[derive(Default)]
pub struct State {
    scroll: f32,
    max: f32,
    /// Where their area starts and ends (column y).
    area: (f32, f32),
    hover: Option<String>,
    /// Unfolded texts (item ids).
    full: Vec<String>,
    quiet_open: bool,
    pub laid: Cache,
}

/// The rows laid out last, by what their layout depends on. The frame looks at its content with every window title that
/// changes; wrapping all texts anew each time cost about 1 ms per notification.
#[derive(Default)]
pub struct Cache(HashMap<u64, Laid>);

impl Cache {
    /// The fonts changed.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// `build` for what isn't there yet; rows that went are forgotten.
    fn rows(&mut self, v: &[Row], w: f32, mut build: impl FnMut(&Row) -> Laid) -> Vec<Laid> {
        let mut old = std::mem::take(&mut self.0);
        let mut out = Vec::with_capacity(v.len());
        for r in v {
            let mut h = DefaultHasher::new();
            (&r.body, r.full, w.to_bits()).hash(&mut h);
            let l = self.0.entry(h.finish()).or_insert_with_key(|k| old.remove(k).unwrap_or_else(|| build(r)));
            out.push(l.clone());
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Row {
    id: String,
    title: String,
    body: String,
    age: String,
    image: Option<u64>,
    icon: Option<u64>,
    app: String,
    glyph: &'static str,
    urgent: bool,
    opened: bool,
    dismissable: bool,
    full: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct View {
    total: usize,
    /// A recording or a screen share runs.
    hidden: bool,
    rows: Vec<Row>,
    /// Quiet notifications: how many, and whether they show.
    quiet: usize,
    quiet_open: bool,
    hover: Option<String>,
}

/// A row as laid out: its wrapped text, whether some of it is left out, its height.
#[derive(Clone, Debug)]
struct Laid {
    lines: Vec<String>,
    cut: bool,
    h: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Lay {
    rows: Vec<Laid>,
    /// Height of everything, header included.
    pub full: f32,
}

/// The notifications on output `out`; None: there are none.
pub fn view(app: &App, out: &str) -> Option<View> {
    let (items, quiet) = crate::ui::frame_feed(app);
    let total = items.len() + quiet.len();
    if total == 0 {
        return None;
    }
    let s = app.ui.frame.nots.get(out);
    let hidden = crate::clipcard::private(app);
    let quiet_open = s.is_some_and(|s| s.quiet_open);
    let shown = items.iter().chain(quiet.iter().filter(|_| quiet_open)).take(if hidden { 0 } else { MAX });
    let rows = shown
        .map(|i| {
            let n = i.notif.as_deref();
            Row {
                id: i.id.clone(),
                title: i.title.clone(),
                body: i.body.trim().to_string(),
                age: crate::items::age(i.created),
                image: n.and_then(|n| n.image).filter(|i| i.avatar).map(|i| i.key),
                icon: n.and_then(|n| n.icon),
                app: n.map(|n| n.app.clone()).unwrap_or_default(),
                glyph: panel::item_icon(i),
                urgent: i.urgency == Urgency::Urgent,
                opened: i.opened,
                dismissable: i.dismissable || i.kind == Kind::Notice,
                full: s.is_some_and(|s| s.full.contains(&i.id)),
            }
        })
        .collect();
    Some(View { total, hidden, rows, quiet: quiet.len(), quiet_open, hover: s.and_then(|s| s.hover.clone()) })
}

fn text_w(w: f32) -> f32 {
    w - 2.0 * PAD - ICON - 8.0 - 12.0
}

pub fn lay(c: &mut Canvas, t: &Theme, v: &View, w: f32, cache: &mut Cache) -> Lay {
    let f = panel::ui(t, t.fs_label, false);
    let tw = text_w(w);
    let rows = cache.rows(&v.rows, tw, |r| {
        // Folded, line breaks don't cost lines.
        let text = if r.full { r.body.clone() } else { r.body.split_whitespace().collect::<Vec<_>>().join(" ") };
        let most = if r.full { LINES_FULL } else { LINES };
        let l = crate::textedit::Layout::build(&text, tw, |s| c.measure(s, f));
        let mut lines: Vec<String> = if text.is_empty() { Vec::new() } else { l.lines.iter().take(most).map(|&(s, e)| text[s..e].trim_end().to_string()).collect() };
        let cut = !text.is_empty() && l.lines.len() > most;
        if cut && let Some(last) = lines.last_mut() {
            // `fit` ends in "…" itself when the line is full.
            *last = panel::fit(c, &format!("{last}…"), f, tw);
        }
        Laid { h: 7.0 + 17.0 + lines.len() as f32 * LINE + 7.0, lines, cut }
    });
    let body = if v.hidden { 22.0 } else { rows.iter().map(|r| r.h).sum::<f32>() + if v.quiet > 0 { QUIET } else { 0.0 } };
    Lay { rows, full: HEAD + body }
}

/// Height of their area where the apps and they share `avail`; `full`: what all of them take (0:
/// none). Fixed however many there are, so the header stays in place; smaller in a short column.
pub fn height(avail: f32, full: f32) -> f32 {
    if full <= 0.0 { 0.0 } else { H.min(avail * 0.4) }
}

/// Their area starts at `y`; keeps the scroll offset inside what there is and returns it.
pub fn clamp(app: &mut App, out: &str, full: f32, h: f32, y: f32) -> f32 {
    let s = app.ui.frame.nots.entry(out.to_string()).or_default();
    s.area = (y, y + h);
    s.max = if h > 0.0 { (full - h).max(0.0) } else { 0.0 };
    s.scroll = s.scroll.clamp(0.0, s.max);
    s.scroll
}

/// Column height y lies in their area.
pub fn holds(app: &App, out: &str, y: f32) -> bool {
    app.ui.frame.nots.get(out).is_some_and(|s| y >= s.area.0 && y < s.area.1)
}

pub fn scroll(app: &mut App, out: &str, dy: f32) {
    if let Some(s) = app.ui.frame.nots.get_mut(out) {
        s.scroll = (s.scroll + dy).clamp(0.0, s.max);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, v: &View, l: &Lay, y: f32, h: f32, scroll: f32, w: f32, small: bool, hits: &mut Hits) {
    let (x, rw) = (PAD, w - 2.0 * PAD);
    let lf = panel::ui(t, t.fs_label, false);
    c.rect(x, y, rw, t.border.max(1.0), t.line);
    let hy = y + 4.0 + (HEAD - 4.0) / 2.0;
    let clear = if small { "Clear" } else { "Clear all" };
    let cw = c.measure(clear, lf);
    c.text(x + rw - 8.0 - cw, hy, clear, lf, t.muted);
    hits.push(x + rw - 16.0 - cw, y + 2.0, cw + 16.0, HEAD - 2.0, Hit::Frame(FHit::ItemsClear));
    let head = format!("Notifications · {}", v.total);
    fitted(c, x + 8.0, hy, &head, lf, rw - 28.0 - cw, t.muted);
    let (top, bottom) = (y + HEAD, y + h);
    if v.hidden {
        fitted(c, x + 8.0, top + 9.0, "Hidden while recording", lf, rw - 16.0, t.faint);
        return;
    }
    c.clip(0.0, top, w, (bottom - top).max(0.0));
    let start = hits.len();
    let tf = panel::ui(t, 12.0, true);
    let gf = panel::icon(11.0);
    let mut ry = top - scroll;
    for (r, l) in v.rows.iter().zip(&l.rows) {
        if ry + l.h >= top && ry < bottom {
            let over = v.hover.as_deref() == Some(r.id.as_str());
            if over {
                c.rrect(x, ry, rw, l.h, 8.0, t.surface_2);
            }
            let a0 = c.alpha();
            c.set_alpha(a0 * if r.opened { 0.5 } else { 1.0 });
            let (ix, iy) = (x + 6.0, ry + 8.0);
            if !r.image.is_some_and(|k| c.image(ix, iy, ICON, ICON, ICON / 2.0, k)) {
                if r.icon.is_some() || !r.app.is_empty() {
                    panel::app_icon(c, t, ix, iy, ICON, r.icon, &r.app);
                } else {
                    let col = if r.urgent { t.warn } else { t.accent };
                    c.rrect(ix, iy, ICON, ICON, 6.0, mix(col, 0.16));
                    let f = panel::icon(13.0);
                    let gw = c.measure(r.glyph, f);
                    c.text(ix + (ICON - gw) / 2.0, iy + ICON / 2.0, r.glyph, f, col);
                }
            }
            let tx = ix + ICON + 8.0;
            let cy = ry + 7.0 + 8.0;
            let mut right = x + rw - 6.0;
            hits.push(x, ry, rw, l.h, Hit::Frame(FHit::Item(r.id.clone())));
            if over {
                // Under the pointer: remove, unfold.
                if r.dismissable {
                    c.text(right - 11.0, cy, "\u{f00d}", gf, t.muted);
                    hits.push(right - 17.0, ry, 23.0, 26.0, Hit::Frame(FHit::ItemClose(r.id.clone())));
                    right -= 20.0;
                }
                if l.cut || r.full {
                    c.text(right - 11.0, cy, if r.full { "\u{f077}" } else { "\u{f078}" }, gf, t.muted);
                    hits.push(right - 17.0, ry, 20.0, 26.0, Hit::Frame(FHit::ItemFold(r.id.clone())));
                    right -= 20.0;
                }
            } else {
                let aw = c.measure(&r.age, lf);
                c.text(right - aw, cy, &r.age, lf, t.faint);
                right -= aw + 6.0;
            }
            fitted(c, tx, cy, &r.title, tf, (right - tx).max(0.0), if r.urgent { t.warn } else { t.text });
            for (i, s) in l.lines.iter().enumerate() {
                c.text(tx, ry + 7.0 + 17.0 + (i as f32 + 0.5) * LINE, s, lf, t.muted);
            }
            c.set_alpha(a0);
        }
        ry += l.h;
    }
    if v.quiet > 0 {
        let s = if v.quiet_open { "Fold the quiet ones".to_string() } else { format!("{} quiet", v.quiet) };
        let cy = ry + QUIET / 2.0;
        c.text(x + 8.0, cy, if v.quiet_open { "\u{f077}" } else { "\u{f078}" }, panel::icon(9.0), t.faint);
        fitted(c, x + 6.0 + ICON + 8.0, cy, &s, lf, rw - ICON - 20.0, t.faint);
        hits.push(x, ry, rw, QUIET, Hit::Frame(FHit::ItemsQuiet));
        ry += QUIET;
    }
    c.unclip();
    hits.clip_since(start, top, bottom);
    // Where the view is, when there is more.
    let (all, seen) = (ry + scroll - top, bottom - top);
    if all > seen + 0.5 && seen > 30.0 {
        let th = (seen * seen / all).max(20.0);
        c.rrect(w - 5.0, top + (seen - th) * (scroll / (all - seen)).min(1.0), 2.5, th, 1.25, t.line_strong);
    }
}

pub fn set_hover(app: &mut App, out: &str, id: Option<String>) {
    let s = app.ui.frame.nots.entry(out.to_string()).or_default();
    if s.hover != id {
        s.hover = id;
        super::touch(app);
    }
}

pub fn act(app: &mut App, out: &str, h: &FHit) {
    match h {
        FHit::Item(id) => {
            let Some(it) = app.core.items.get(id) else { return };
            // Details fold out below the text; one that opens nothing shows its whole text.
            let details = matches!(it.target, Some(Target::Expand { .. }));
            if it.notif.is_none() && it.target.is_none() {
                fold(app, out, id);
                return;
            }
            crate::ui::feed_hit(app, Hit::Item(id.clone()));
            if details {
                fold(app, out, id);
            }
        }
        FHit::ItemFold(id) => fold(app, out, id),
        FHit::ItemClose(id) => crate::ui::dismiss(app, id),
        FHit::ItemsClear => crate::ui::feed_hit(app, Hit::ClearAll),
        FHit::ItemsQuiet => {
            let s = app.ui.frame.nots.entry(out.to_string()).or_default();
            s.quiet_open = !s.quiet_open;
            super::touch(app);
        }
        _ => {}
    }
}

/// Unfolds item `id`'s text, or folds it again.
fn fold(app: &mut App, out: &str, id: &str) {
    let have: Vec<String> = app.core.items.all().iter().map(|i| i.id.clone()).collect();
    let s = app.ui.frame.nots.entry(out.to_string()).or_default();
    s.full.retain(|x| have.contains(x));
    match s.full.iter().position(|x| x == id) {
        Some(i) => {
            s.full.remove(i);
        }
        None => s.full.push(id.to_string()),
    }
    super::touch(app);
}

/// A right click on item `id` (`[notify] right_click`): remove it, or its menu in the panel.
pub fn right_click(app: &mut App, out: &str, id: &str) {
    match app.core.config.notify.right_click.as_str() {
        "dismiss" => crate::ui::dismiss(app, id),
        "menu" => {
            if !crate::card::is_open(app) {
                crate::palette::open_mode(app, Some(out.to_string()), crate::palette::Mode::All);
            }
            crate::ui::open_menu(app, id);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_is_laid_out_once() {
        let row = |id: &str, body: &str, full| Row {
            id: id.into(),
            title: String::new(),
            body: body.into(),
            age: String::new(),
            image: None,
            icon: None,
            app: String::new(),
            glyph: "",
            urgent: false,
            opened: false,
            dismissable: true,
            full,
        };
        let mut c = Cache::default();
        let mut built = |rows: &[Row], w: f32| {
            let mut n = 0;
            let l = c.rows(rows, w, |r| {
                n += 1;
                Laid { lines: vec![r.body.clone()], cut: false, h: 1.0 }
            });
            assert_eq!(l.iter().map(|l| &l.lines[0]).collect::<Vec<_>>(), rows.iter().map(|r| &r.body).collect::<Vec<_>>());
            n
        };
        let (a, b) = (row("a", "one", false), row("b", "two", false));
        assert_eq!(built(&[a.clone(), b.clone()], 200.0), 2);
        assert_eq!(built(&[b.clone(), a.clone()], 200.0), 0);
        // One more, one unfolded, another width.
        assert_eq!(built(&[b.clone(), a.clone(), row("c", "three", false)], 200.0), 1);
        assert_eq!(built(&[b.clone(), row("a", "one", true)], 200.0), 1);
        assert_eq!(built(&[b.clone()], 100.0), 1);
        // Gone rows aren't kept.
        assert_eq!(built(&[a], 100.0), 1);
        assert_eq!(built(&[b], 100.0), 1);
    }

    #[test]
    fn their_area_is_fixed() {
        assert_eq!(height(800.0, 0.0), 0.0);
        // One or many: the same height.
        assert_eq!((height(800.0, 60.0), height(800.0, 2000.0)), (H, H));
        // A short column: the apps keep the larger part.
        assert_eq!(height(300.0, 2000.0), 120.0);
    }
}
