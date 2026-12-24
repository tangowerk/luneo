//! The notifications in the frame (mockups/frame-calm): everything the panel's feed has, and the
//! waiting agents, between the app list and the bottom block. They take the room the apps leave
//! and scroll; a click does what it does in the panel, × removes one, the arrow unfolds a long
//! text. While a recording or a screen share runs only their number shows.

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
/// Room between the app list and the header.
const GAP: f32 = 8.0;
/// The room kept for them while many apps are open.
const MIN: f32 = 124.0;

#[derive(Default)]
pub struct State {
    scroll: f32,
    max: f32,
    hover: Option<String>,
    /// Unfolded texts (item ids).
    full: Vec<String>,
    quiet_open: bool,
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

pub fn lay(c: &mut Canvas, t: &Theme, v: &View, w: f32) -> Lay {
    let f = panel::ui(t, t.fs_label, false);
    let tw = text_w(w);
    let rows: Vec<Laid> = v
        .rows
        .iter()
        .map(|r| {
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
        })
        .collect();
    let body = if v.hidden { 22.0 } else { rows.iter().map(|r| r.h).sum::<f32>() + if v.quiet > 0 { QUIET } else { 0.0 } };
    Lay { rows, full: HEAD + body }
}

/// Shares `avail` between the app list (`apps` high) and the notifications (`full` high, 0: none):
/// the list's height and theirs. The apps keep their rows, a few notifications always show.
pub fn split(avail: f32, apps: f32, full: f32) -> (f32, f32) {
    if full <= 0.0 {
        return (avail, 0.0);
    }
    let min = full.min(MIN).min(avail * 0.4);
    let list = apps.min(avail - GAP - min).max(0.0);
    (list, (avail - GAP - list).max(0.0))
}

/// Keeps the scroll offset inside what there is; returns it.
pub fn clamp(app: &mut App, out: &str, full: f32, h: f32) -> f32 {
    let s = app.ui.frame.nots.entry(out.to_string()).or_default();
    s.max = if h > 0.0 { (full - h).max(0.0) } else { 0.0 };
    s.scroll = s.scroll.clamp(0.0, s.max);
    s.scroll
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
    fn apps_keep_their_rows_and_notifications_get_the_rest() {
        // No notifications: the list has everything.
        assert_eq!(split(800.0, 300.0, 0.0), (800.0, 0.0));
        // Room for both: the list is as high as its rows.
        assert_eq!(split(800.0, 300.0, 900.0), (300.0, 800.0 - GAP - 300.0));
        // Many apps: the list scrolls, some notifications stay.
        assert_eq!(split(500.0, 900.0, 900.0), (500.0 - GAP - MIN, MIN));
        // One short notification takes no more than it needs.
        assert_eq!(split(500.0, 900.0, 60.0), (500.0 - GAP - 60.0, 60.0));
        // A short column: the apps keep the larger part.
        let (l, n) = split(200.0, 900.0, 900.0);
        assert!(l > n && n >= 79.0);
    }
}
