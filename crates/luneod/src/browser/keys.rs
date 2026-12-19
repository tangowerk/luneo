//! A browser app's keys (B-199 step 4b, SPEC C5): Ctrl+L edits its address in luneo's search,
//! Ctrl+T opens the search for a new app, Ctrl+W closes it, Ctrl+Tab / Ctrl+Shift+Tab go to the
//! next / previous browser app. Pages don't get them. luneod binds them in luneo-wm only while a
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
}

/// The keys: what they do, modifiers, keysym.
const KEYS: [(Key, u32, u32); 5] = [
    (Key::Address, CTRL, 0x6c),
    (Key::New, CTRL, 0x74),
    (Key::Close, CTRL, 0x77),
    (Key::Next, CTRL, TAB),
    (Key::Prev, CTRL | SHIFT, TAB),
];

#[derive(Default)]
pub struct State {
    /// The keys are bound in luneo-wm now.
    pub(super) bound: bool,
}

/// The browser app with the keyboard (None: another app, or luneo's search has it).
fn focused(app: &App) -> Option<u32> {
    if crate::palette::is_open(app) && !crate::card::quiet(app) {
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
        Key::Address => {
            let url = crate::browser::tab_of(app, win).map(|(_, t)| t.url.clone()).unwrap_or_default();
            crate::palette::edit_address(app, out, win, &url);
        }
        Key::New => crate::palette::open(app, out),
        Key::Close => crate::browser::tab_cmd(app, win, "close"),
        Key::Next | Key::Prev => {
            // The browser apps in the list's order, round from the focused one.
            let apps: Vec<u32> = app
                .core
                .wm
                .apps
                .iter()
                .copied()
                .filter(|id| crate::wmc::window(&app.core.wm, *id).is_some_and(|w| crate::browser::is_browser(app, w)))
                .collect();
            let Some(at) = apps.iter().position(|a| *a == win) else { return true };
            let n = apps.len();
            let next = if key == Key::Next { apps[(at + 1) % n] } else { apps[(at + n - 1) % n] };
            if next != win {
                crate::wmc::show_app(app, next, out.as_deref().unwrap_or(""), false);
            }
        }
    }
    true
}
