//! A website app's tabs (B-217, SPEC "B-217 tabs for website apps"): luneo groups Chrome windows
//! into one app; luneo-wm shows one tab, the frame draws the others as rows. Links and Ctrl+T join
//! (step 1); rows dragged in the block, into the app list or onto another app, an app dragged onto
//! another, and a row's right-click menu move them (step 2, crate::tabdrag).

use serde_json::json;

use super::{Group, State, Tab, cmd, open, tab_cmd, tab_of};
use crate::app::App;

/// Tab `tab` joins the app of tab `op`: right after it and the tabs it opened before (a link), or
/// at the end (`append`, Ctrl+T). An app without tabs yet gets its group, keyed by its site.
pub(super) fn join(st: &mut State, tab: i64, op: i64, append: bool, key: String) {
    let gi = match st.groups.iter().position(|g| g.tabs.contains(&op)) {
        Some(i) => i,
        None => {
            st.groups.push(Group { tabs: vec![op], key });
            st.groups.len() - 1
        }
    };
    let tabs = &st.tabs;
    let g = &mut st.groups[gi];
    g.tabs.retain(|t| *t != tab);
    let at = if append {
        g.tabs.len()
    } else {
        let mut i = g.tabs.iter().position(|t| *t == op).map_or(g.tabs.len(), |i| i + 1);
        while i < g.tabs.len() && tabs.get(&g.tabs[i]).and_then(|t| t.opener) == Some(op) {
            i += 1;
        }
        i
    };
    g.tabs.insert(at, tab);
}

/// A tab closed: it leaves its app's tabs. When it was the one shown, its neighbour shows (the
/// next, at the end the one before), as in Chrome.
pub(super) fn tab_gone(app: &mut App, id: i64, gone: Option<Tab>) {
    let st = &mut app.ui.browser;
    let Some(gi) = st.groups.iter().position(|g| g.tabs.contains(&id)) else { return };
    let at = st.groups[gi].tabs.iter().position(|t| *t == id).unwrap_or(0);
    st.groups[gi].tabs.remove(at);
    if st.groups[gi].tabs.is_empty() {
        st.groups.remove(gi);
        return;
    }
    let shown = gone.and_then(|t| st.wins.get(&t.window).copied()).is_some_and(|w| app.core.wm.apps.contains(&w));
    if shown {
        let g = &app.ui.browser.groups[gi];
        let next = g.tabs[at.min(g.tabs.len() - 1)];
        if let Some(w) = window_of_tab(app, next) {
            crate::wmc::show_tab(app, w);
        }
    }
}

/// The luneo-wm window showing Chrome tab `tab`.
pub fn window_of_tab(app: &App, tab: i64) -> Option<u32> {
    let st = &app.ui.browser;
    st.wins.get(&st.tabs.get(&tab)?.window).copied()
}

/// The tabs of the app luneo-wm window `win` belongs to (shown or hidden tab), in order: Chrome tab
/// id and luneo-wm window (None while Chrome's window isn't matched yet). Empty: no tabs.
pub fn tabs_of(app: &App, win: u32) -> Vec<(i64, Option<u32>)> {
    let Some((tab, _)) = tab_of(app, win) else { return Vec::new() };
    let st = &app.ui.browser;
    let Some(g) = st.groups.iter().find(|g| g.tabs.contains(&tab)) else { return Vec::new() };
    g.tabs.iter().map(|t| (*t, window_of_tab(app, *t))).collect()
}

/// Shows the app's next (`dir` 1) or previous (-1) tab, round (Ctrl+Tab, Ctrl+Shift+Tab).
pub fn cycle(app: &mut App, win: u32, dir: i32) {
    let tabs = tabs_of(app, win);
    let Some(at) = tabs.iter().position(|(_, w)| *w == Some(win)) else { return };
    let n = tabs.len() as i32;
    if n < 2 {
        return;
    }
    let next = tabs[(at as i32 + dir).rem_euclid(n) as usize].1;
    if let Some(w) = next {
        crate::wmc::show_tab(app, w);
    }
}

/// Closes the tab luneo-wm window `win` shows (Ctrl+W, a row's ×): its neighbour shows first, so
/// the app doesn't jump to another tab on the way. The last tab closes the app.
pub fn close_tab(app: &mut App, win: u32) {
    show_neighbour(app, win);
    tab_cmd(app, win, "close");
}

/// When `win` is the tab its app shows, the next tab shows instead (at the end the one before).
fn show_neighbour(app: &mut App, win: u32) {
    let tabs = tabs_of(app, win);
    if let Some(at) = tabs.iter().position(|(_, w)| *w == Some(win))
        && app.core.wm.apps.contains(&win)
        && tabs.len() > 1
    {
        let next = if at + 1 < tabs.len() { at + 1 } else { at - 1 };
        if let Some(w) = tabs[next].1 {
            crate::wmc::show_tab(app, w);
        }
    }
}

/// Opens `url` as a new tab at the end of the app of window `win` (Ctrl+T, Enter), shown.
pub fn open_tab(app: &mut App, win: u32, url: &str) -> Result<(), String> {
    match tab_of(app, win) {
        Some((tab, _)) if app.ui.browser.connected => {
            cmd(app, json!({ "cmd": "open", "url": url, "opener": tab }));
            Ok(())
        }
        _ => open(app, url),
    }
}

/// The group of the tab a window shows.
pub(super) fn group_of(app: &App, w: u32) -> Option<&Group> {
    let (tab, _) = tab_of(app, w)?;
    app.ui.browser.groups.iter().find(|g| g.tabs.contains(&tab))
}


/// Moves tab `win` to position `to` of its app's tabs (`to` counted with it still in its place:
/// the row it was dropped before; the number of tabs: last).
pub fn move_tab(app: &mut App, win: u32, to: usize) {
    let Some((tab, _)) = tab_of(app, win) else { return };
    let st = &mut app.ui.browser;
    let Some(g) = st.groups.iter_mut().find(|g| g.tabs.contains(&tab)) else { return };
    let Some(from) = g.tabs.iter().position(|t| *t == tab) else { return };
    let to = if to > from { to - 1 } else { to }.min(g.tabs.len() - 1);
    if to == from {
        return;
    }
    g.tabs.remove(from);
    g.tabs.insert(to, tab);
    crate::frame::touch(app);
}

/// Tab `win` leaves its app: an app of its own, hidden, at the end of the list (`before`: at
/// that app's place instead). When its app showed it, the next tab shows there. False: it is no
/// tab of an app with others.
pub fn detach(app: &mut App, win: u32, before: Option<u32>) -> bool {
    let Some((tab, _)) = tab_of(app, win) else { return false };
    if tabs_of(app, win).len() < 2 {
        return false;
    }
    show_neighbour(app, win);
    crate::wmc::set_tab(app, win, 0, false);
    // The group keeps its key with one tab left: the app keeps its place.
    app.ui.browser.groups.iter_mut().for_each(|g| g.tabs.retain(|t| *t != tab));
    if let Some(n) = before.and_then(|b| app.core.wm.apps.iter().position(|a| *a == b)) {
        crate::wmc::move_place(app, win, n as u32 + 1);
    }
    crate::frame::touch(app);
    true
}

/// "Open as own app" (a row's menu): tab `win` leaves its app and shows on `out` in its place.
pub fn own_app(app: &mut App, win: u32, out: &str) {
    if detach(app, win, None) {
        crate::wmc::show_app(app, win, out, false);
    }
}

/// Whether app `a` can take app `b`'s tabs: both website apps, not the same app.
pub fn can_merge(app: &App, a: u32, b: u32) -> bool {
    let st = &app.core.wm;
    let web = |id: u32| crate::wmc::window(st, id).is_some_and(|w| super::is_browser(app, w)) && tab_of(app, id).is_some();
    a != b && web(a) && web(b) && !tabs_of(app, a).iter().any(|(_, w)| *w == Some(b))
}

/// App `win` (with its tabs) joins the app `to` shows, after its tabs, and shows there on `out`
/// (an app dragged onto another, B-217 step 2).
pub fn merge(app: &mut App, win: u32, to: u32, out: &str) {
    if !can_merge(app, win, to) {
        return;
    }
    let (Some((mine, _)), Some((theirs, _))) = (tab_of(app, win), tab_of(app, to)) else { return };
    let key = crate::wmc::window(&app.core.wm, to).and_then(|w| super::place_key(app, w)).unwrap_or_default();
    let st = &mut app.ui.browser;
    let moving = match st.groups.iter().position(|g| g.tabs.contains(&mine)) {
        Some(i) => st.groups.remove(i).tabs,
        None => vec![mine],
    };
    let gi = match st.groups.iter().position(|g| g.tabs.contains(&theirs)) {
        Some(i) => i,
        None => {
            st.groups.push(Group { tabs: vec![theirs], key });
            st.groups.len() - 1
        }
    };
    let g = &mut st.groups[gi];
    g.tabs.retain(|t| !moving.contains(t));
    g.tabs.extend(moving);
    crate::wmc::set_tab(app, win, to, true);
    crate::wmc::show_app(app, win, out, false);
    crate::frame::touch(app);
}

/// Tab `win` moves to the app `to` shows (a row dragged onto another app), shown there on `out`.
pub fn move_to_app(app: &mut App, win: u32, to: u32, out: &str) {
    if tabs_of(app, win).iter().any(|(_, w)| *w == Some(to)) {
        return;
    }
    detach(app, win, None);
    merge(app, win, to, out);
}
