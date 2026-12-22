//! A browser app's keys (B-199 step 4b, SPEC C5; B-217): Ctrl+L edits its address, Ctrl+T opens
//! the address popup for a new tab, Ctrl+W closes the tab shown, Ctrl+Tab / Ctrl+Shift+Tab show the
//! app's next / previous tab, Ctrl+N opens a new browser app (Chrome's own Ctrl+N flashes its
//! tabbed window up first, launch.rs). Pages don't get them. luneod binds them in luneo-wm only while a
//! browser app has the keyboard (and luneo's search doesn't), so every other app keeps its own.

use crate::app::App;

/// Bind ids of their own, far above luneo's list binds (ids 1…n in list order).
const BASE: u32 = 0x4000_0000;
const CTRL: u32 = luneo_wmconf::binds::MOD_CTRL;
const SHIFT: u32 = luneo_wmconf::binds::MOD_SHIFT;
const TAB: u32 = 0xff09;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Address,
    New,
    Close,
    Next,
    Prev,
    Window,
}

/// The keys: what they do, modifiers, keysym.
const KEYS: [(Key, u32, u32); 6] = [
    (Key::Address, CTRL, 0x6c),
    (Key::New, CTRL, 0x74),
    (Key::Close, CTRL, 0x77),
    (Key::Next, CTRL, TAB),
    (Key::Prev, CTRL | SHIFT, TAB),
    (Key::Window, CTRL, 0x6e),
];

#[derive(Default)]
pub struct State {
    /// The keys are bound in luneo-wm now.
    pub(super) bound: bool,
}

/// The browser app with the keyboard (None: another app, or luneo's search has it).
fn focused(app: &App) -> Option<u32> {
    if (crate::palette::is_open(app) && !crate::card::quiet(app)) || crate::browser::addr::is_open(app) {
        return None;
    }
    let id = app.core.wm.focus.0;
    let w = crate::wmc::window(&app.core.wm, id)?;
    crate::browser::is_browser(app, w).then_some(id)
}

/// Binds or unbinds the keys after a change of focus, of the search or of the browser apps.
pub fn sync(app: &mut App) {
    let want = focused(app).is_some();
    if want == app.ui.browser.keys.bound {
        return;
    }
    let Some(wm) = app.core.wm.wm.clone() else { return };
    for (i, (_, mods, sym)) in KEYS.iter().enumerate() {
        let id = BASE + i as u32;
        if want {
            wm.bind(id, *mods, *sym, 0);
        } else {
            wm.unbind(id);
        }
    }
    app.ui.browser.keys.bound = want;
}

/// luneo-wm ran bind `id`. True when it is one of these keys.
pub fn pressed(app: &mut App, id: u32) -> bool {
    let Some(&(key, ..)) = id.checked_sub(BASE).and_then(|i| KEYS.get(i as usize)) else { return false };
    let Some(win) = focused(app) else { return true };
    let st = &app.core.wm;
    let out = crate::wmc::window(st, win).and_then(|w| st.workspaces.iter().find(|v| v.id == w.workspace)).map(|v| v.output.clone());
    match key {
        Key::Address => crate::browser::addr::open(app, crate::browser::addr::Kind::Address, win, out),
        Key::New => crate::browser::addr::open(app, crate::browser::addr::Kind::New, win, out),
        Key::Close => crate::browser::close_tab(app, win),
        Key::Next => crate::browser::cycle(app, win, 1),
        Key::Prev => crate::browser::cycle(app, win, -1),
        Key::Window => crate::browser::launch::window(app),
    }
    true
}
