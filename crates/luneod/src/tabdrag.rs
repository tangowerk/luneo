//! A website app's tab rows under the mouse (B-217 step 2, SPEC "B-217 tabs for website apps"): a
//! row pressed and let go shows its tab; dragged, it moves between the rows, onto another website
//! app in the list (it joins that app's tabs), into the list beside the apps (an app of its own at
//! that place) or out into the app area (an app of its own shown there: crate::dualview takes the
//! drag over). Its right-click opens a small menu over the rows: "Open as own app", "Close".

use crate::app::{App, Role};
use crate::frame::FHit;
use crate::panel::Hit;

/// A press on a row becomes a drag once the pointer moved this far (px).
const DRAG_START: f32 = 6.0;

#[derive(Default)]
pub struct State {
    /// A press on a tab row: its output, the tab's luneo-wm window, where (list-local).
    press: Option<(String, u32, f32, f32)>,
    drag: Option<Drag>,
    /// The row whose menu is open: output and tab.
    menu: Option<(String, u32)>,
}

struct Drag {
    out: String,
    win: u32,
    target: Option<Target>,
    /// Over the app area: crate::dualview drags it now.
    area: bool,
}

/// Where letting go puts the dragged tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// Before this tab row of its app.
    Before(u32),
    /// After its app's last tab.
    End,
    /// Into this other website app's tabs.
    Join(u32),
    /// An app of its own, at this app's place (None: at the end of the list).
    Own(Option<u32>),
}

/// The frame shows a drag on `out`: the dragged tab and where it would go.
pub fn view(app: &App, out: &str) -> Option<(u32, Option<Target>)> {
    let d = app.ui.tabdrag.drag.as_ref().filter(|d| d.out == out)?;
    Some((d.win, if d.area { None } else { d.target }))
}

/// The tab whose menu is open on `out`.
pub fn menu(app: &App, out: &str) -> Option<u32> {
    app.ui.tabdrag.menu.as_ref().filter(|(o, _)| o == out).map(|(_, w)| *w)
}

/// A press on tab row `win` in `out`'s list at list-local x, y: a click unless it becomes a drag.
pub fn press(app: &mut App, out: &str, win: u32, x: f32, y: f32) {
    app.ui.tabdrag.press = Some((out.to_string(), win, x, y));
    app.ui.tabdrag.drag = None;
}

/// The right-click on tab row `win`: its menu (again: closed).
pub fn open_menu(app: &mut App, out: &str, win: u32) {
    let same = app.ui.tabdrag.menu.as_ref().is_some_and(|(o, w)| o == out && *w == win);
    app.ui.tabdrag.menu = (!same).then(|| (out.to_string(), win));
    crate::frame::touch(app);
}

/// Closes the menu. True: one was open.
pub fn close_menu(app: &mut App) -> bool {
    let open = app.ui.tabdrag.menu.take().is_some();
    if open {
        crate::frame::touch(app);
    }
    open
}

/// The pointer moved over (or, held, beyond) `out`'s list at list-local x, y. True: a drag goes on.
pub fn motion(app: &mut App, out: &str, x: f32, y: f32) -> bool {
    if app.ui.tabdrag.drag.is_none() {
        let Some((o, win, px, py)) = app.ui.tabdrag.press.clone() else { return false };
        if o != out || (x - px).hypot(y - py) < DRAG_START {
            return false;
        }
        app.ui.tabdrag.drag = Some(Drag { out: o, win, target: None, area: false });
        close_menu(app);
    }
    let Some(d) = app.ui.tabdrag.drag.as_ref() else { return false };
    let (win, was) = (d.win, d.target);
    let lw = app.surface_size(&Role::FrameList(out.to_string())).map_or(0.0, |s| s.0 as f32);
    let area = x >= lw;
    if area && !app.ui.tabdrag.drag.as_ref().is_some_and(|d| d.area) {
        crate::dualview::start_tab(app, out, win);
    }
    let target = if area { None } else { target(app, out, win, x, y) };
    if let Some(d) = app.ui.tabdrag.drag.as_mut() {
        d.area = d.area || area;
        d.target = target;
    }
    // Once out in the app area, crate::dualview shows where it goes (its zone hides over the list).
    if crate::dualview::dragging(app) {
        crate::dualview::motion(app, out, x, y);
    }
    if target != was {
        crate::frame::touch(app);
    }
    true
}

/// What letting go at list point x, y does with tab `win`.
fn target(app: &App, out: &str, win: u32, x: f32, y: f32) -> Option<Target> {
    let role = Role::FrameList(out.to_string());
    let hits = app.hits(&role)?;
    let tabs = crate::browser::tabs_of(app, win);
    let mine = |w: u32| tabs.iter().any(|(_, t)| *t == Some(w));
    match hits.at_rect(x, y) {
        Some((r, Hit::Frame(FHit::WebTab(w) | FHit::WebTabClose(w)))) => {
            let w = *w;
            if !mine(w) {
                return None;
            }
            // The row's upper half: before it; its lower half: before the next.
            let row = hits.regions().iter().find(|(_, h)| *h == Hit::Frame(FHit::WebTab(w))).map_or(r, |(q, _)| *q);
            let at = tabs.iter().position(|(_, t)| *t == Some(w))?;
            let i = if y < row[1] + row[3] / 2.0 { at } else { at + 1 };
            to_index(&tabs, win, i)
        }
        Some((_, Hit::Frame(FHit::WebNewTab(_) | FHit::WebMore(_)))) => to_index(&tabs, win, tabs.len()),
        Some((_, Hit::Frame(FHit::App(a) | FHit::Close(a) | FHit::Pip(a)))) => {
            let a = *a;
            if mine(a) {
                return None;
            }
            // The entry's edges place the tab as an app of its own before or after it (the author
            // 2026-12-21: drop it anywhere); its middle joins a website app.
            let apps = entries(hits);
            let r = apps.iter().find(|(w, _)| *w == a).map(|(_, r)| *r)?;
            let edge = (r[3] * 0.25).clamp(6.0, 12.0);
            let merge = crate::browser::tabs::can_merge(app, a, win);
            let upper = y < r[1] + r[3] / 2.0;
            let after = || {
                let i = apps.iter().position(|(w, _)| *w == a)?;
                apps.get(i + 1).map(|(w, _)| *w)
            };
            // A website app's rows hang below its entry: its lower edge is not the entry's end.
            let i = apps.iter().position(|(w, _)| *w == a)?;
            let ends = apps.get(i + 1).is_none_or(|(_, n)| n[1] - (r[1] + r[3]) < 10.0);
            let low = if ends { r[1] + r[3] - edge } else { f32::INFINITY };
            match (merge, upper) {
                (true, _) if y >= r[1] + edge && y < low => Some(Target::Join(a)),
                (_, true) => Some(Target::Own(Some(a))),
                (_, false) => Some(Target::Own(after())),
            }
        }
        // The rest of the browser block: nothing.
        Some((_, Hit::Frame(FHit::WebBack(_) | FHit::WebForward(_) | FHit::WebReload(_) | FHit::WebAddress(_) | FHit::WebStar(_)))) => None,
        // The list below the apps: an app of its own at the end.
        _ => {
            let (top, bottom) = crate::frame::list_range(app, out)?;
            (y >= top && y < bottom).then_some(Target::Own(None))
        }
    }
}

/// The list's entries top to bottom with their rows' rectangles (an entry's FHit::App regions joined).
fn entries(hits: &crate::panel::Hits) -> Vec<(u32, [f32; 4])> {
    let mut out: Vec<(u32, [f32; 4])> = Vec::new();
    for (r, h) in hits.regions() {
        let Hit::Frame(FHit::App(w)) = h else { continue };
        match out.iter_mut().find(|(x, _)| x == w) {
            Some((_, q)) => {
                let (top, bottom) = (q[1].min(r[1]), (q[1] + q[3]).max(r[1] + r[3]));
                (q[1], q[3]) = (top, bottom - top);
            }
            None => out.push((*w, *r)),
        }
    }
    out.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]));
    out
}

/// Dropping tab `win` at index `i` of its app's tabs (before the tab there): None where it is
/// already.
fn to_index(tabs: &[(i64, Option<u32>)], win: u32, i: usize) -> Option<Target> {
    let from = tabs.iter().position(|(_, t)| *t == Some(win))?;
    if i == from || i == from + 1 {
        return None;
    }
    match tabs.get(i) {
        Some((_, w)) => w.map(Target::Before),
        None => Some(Target::End),
    }
}

/// The left button came up on `out`'s list. True: it was a tab row's press (a click shows the tab,
/// a drag drops it).
pub fn release(app: &mut App, out: &str) -> bool {
    let press = app.ui.tabdrag.press.take();
    let Some(d) = app.ui.tabdrag.drag.take() else {
        let Some((_, win, ..)) = press else { return false };
        if crate::palette::is_open(app) {
            crate::card::close(app);
        }
        crate::wmc::show_tab(app, win);
        return true;
    };
    crate::frame::touch(app);
    if d.area {
        // Dropped in the app area (or brought back over the list: crate::dualview's call).
        crate::dualview::release(app);
        if d.target.is_none() {
            return true;
        }
    }
    let win = d.win;
    match d.target {
        Some(Target::Before(b)) => {
            let tabs = crate::browser::tabs_of(app, win);
            if let Some(i) = tabs.iter().position(|(_, t)| *t == Some(b)) {
                crate::browser::tabs::move_tab(app, win, i);
            }
        }
        Some(Target::End) => {
            let n = crate::browser::tabs_of(app, win).len();
            crate::browser::tabs::move_tab(app, win, n);
        }
        Some(Target::Join(a)) => crate::browser::tabs::move_to_app(app, win, a, out),
        Some(Target::Own(before)) => {
            crate::browser::tabs::detach(app, win, Some(before.unwrap_or(0)));
        }
        None => {}
    }
    true
}

/// A click on the row menu's entry.
pub fn menu_act(app: &mut App, out: &str, h: &FHit) {
    app.ui.tabdrag.menu = None;
    match *h {
        FHit::TabOwn(w) => crate::browser::tabs::own_app(app, w, out),
        FHit::TabMenuClose(w) => crate::browser::close_tab(app, w),
        _ => {}
    }
    crate::frame::touch(app);
}

/// Introspection.
pub fn state(app: &App) -> serde_json::Value {
    let s = &app.ui.tabdrag;
    serde_json::json!({
        "dragging": s.drag.as_ref().map(|d| format!("0x{:x}", d.win)),
        "target": s.drag.as_ref().and_then(|d| d.target).map(|t| format!("{t:?}")),
        "area": s.drag.as_ref().is_some_and(|d| d.area),
        "menu": s.menu.as_ref().map(|(o, w)| format!("{o}: 0x{w:x}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_where_the_tab_is_moves_nothing() {
        let tabs = [(1, Some(10)), (2, Some(20)), (3, Some(30))];
        // Tab 20 before itself or before its next: no move.
        assert_eq!(to_index(&tabs, 20, 1), None);
        assert_eq!(to_index(&tabs, 20, 2), None);
        assert_eq!(to_index(&tabs, 20, 0), Some(Target::Before(10)));
        assert_eq!(to_index(&tabs, 20, 3), Some(Target::End));
        assert_eq!(to_index(&tabs, 30, 3), None);
        assert_eq!(to_index(&tabs, 10, 2), Some(Target::Before(30)));
    }
}
