//! Setup's pages: the list of all pages with their topics, and what every page has in common.
//!
//! A page is a [`SetupPage`]: the functions of its module in one table. `setup.rs` does the rest the same way
//! for all of them: ↑↓, page up and down, home and end and the wheel move the selection; Tab and ← go to the
//! list of pages (← only where the row has nothing to step back through); typing searches all settings.
//! A new page is one module with a `PAGE` and one line in [`NAV`].

use luneo_render::Canvas;
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use super::{DETAIL_H, SUB_H, Focus, fit, note, ui, upper};
use crate::app::{App, KeyIn};
use crate::hits::{Hits, SetupHit};
use crate::theme::Theme;

/// A row of one of luneo's own pages for the search over all settings: its index in the page's
/// rows, label and short description as painted.
pub struct SearchRow {
    pub row: usize,
    pub label: String,
    pub what: String,
}

/// What a page brings. Functions with `nav` may be asked about a page that isn't open (one module can have
/// several pages); the others only run for the open one (`nav_id`).
pub struct SetupPage {
    /// Its key in the panel's state (`setup.<name>`).
    pub name: &'static str,
    /// A long table over the whole width that filters its own rows while something is typed. The other pages
    /// give way to the search over all settings then.
    pub table: bool,
    /// Reads what the page shows (it opens).
    pub load: fn(&mut App, nav: &str),
    /// Back to its first row (another page opens, or this one anew).
    pub reset: fn(&mut App),
    /// Setup or the page is left: ends what was being typed or recorded.
    pub closed: fn(&mut App),
    pub search: fn(&App, nav: &str) -> Vec<SearchRow>,
    /// (settings changed or in need of attention, all of them), beside its name in the list of pages.
    pub counts: fn(&App, nav: &str) -> (usize, usize),
    /// Number of rows, and the selected one.
    pub len: fn(&App) -> usize,
    pub sel: fn(&mut App) -> &mut usize,
    /// The selection moved.
    pub moved: fn(&mut App),
    /// A form, a picker or a text field is open: it gets every key.
    pub busy: fn(&App) -> bool,
    /// The wheel while `busy`.
    pub busy_scroll: fn(&mut App, delta: i64),
    /// ← on the selected row: a step back; false where there is none (then it goes to the list of pages).
    pub left: fn(&mut App, &KeyIn) -> bool,
    /// The other keys; false: not used (typing goes to the search).
    pub key: fn(&mut App, &KeyIn) -> bool,
    /// `SetupHit::Row` or `SetupHit::Field`.
    pub click: fn(&mut App, &SetupHit),
    pub hint: fn(&App) -> &'static str,
    pub state: fn(&App) -> Json,
    /// Snapshot variant: "" or what follows the page's id ("-edit").
    pub snapshot: fn(&mut App, variant: &str),
    pub paint: fn(&mut Canvas, &Theme, &App, lx: f32, y: f32, lw: f32, h: f32, &mut Hits),
}

fn no_row(app: &mut App) -> &mut usize {
    &mut app.ui.setup.no_row
}

impl SetupPage {
    /// What a page without a special need for it uses.
    pub const PLAIN: SetupPage = SetupPage {
        name: "",
        table: false,
        load: |_, _| {},
        reset: |_| {},
        closed: |_| {},
        search: |_, _| Vec::new(),
        counts: |_, _| (0, 0),
        len: |_| 0,
        sel: no_row,
        moved: |_| {},
        busy: |_| false,
        busy_scroll: |_, _| {},
        left: |_, _| false,
        key: |_, _| false,
        click: |_, _| {},
        hint: |_| "tab sections · esc back",
        state: |_| Json::Null,
        snapshot: |_, _| {},
        paint: |_, _, _, _, _, _, _, _| {},
    };

    /// Selects row `i`, or the last one.
    pub fn select(&self, app: &mut App, i: usize) {
        let last = (self.len)(app).saturating_sub(1);
        *(self.sel)(app) = i.min(last);
        (self.moved)(app);
    }

    fn step(&self, app: &mut App, d: i64) {
        let at = *(self.sel)(app) as i64;
        self.select(app, (at + d).max(0) as usize);
    }

    /// A key while the page has the focus. False: typing goes to the search.
    pub(super) fn on_key(&self, app: &mut App, k: &KeyIn) -> bool {
        if (self.busy)(app) {
            return (self.key)(app, k);
        }
        match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => app.ui.setup.focus = Focus::Nav,
            Keysym::Left => {
                if !(self.left)(app, k) {
                    app.ui.setup.focus = Focus::Nav;
                }
            }
            Keysym::Down => self.step(app, 1),
            Keysym::Up => self.step(app, -1),
            Keysym::Page_Down => self.step(app, PAGE_STEP),
            Keysym::Page_Up => self.step(app, -PAGE_STEP),
            Keysym::Home if !k.ctrl => self.select(app, 0),
            Keysym::End if !k.ctrl => self.select(app, usize::MAX),
            _ => return (self.key)(app, k),
        }
        true
    }

    pub(super) fn on_scroll(&self, app: &mut App, delta: i64) {
        if (self.busy)(app) { (self.busy_scroll)(app, delta) } else { self.step(app, delta) }
    }
}

const PAGE_STEP: i64 = 10;

pub struct Nav {
    pub id: &'static str,
    pub label: &'static str,
    /// Set on the first page of a topic; the heading above it. A topic with one page of the same name has none.
    pub topic: &'static str,
    /// Search words beyond its rows: the list of pages marks a matching page, Enter opens it.
    pub words: &'static str,
    /// None: the Monitors page, `setup.rs` draws it.
    pub page: Option<&'static SetupPage>,
}

const fn nav(id: &'static str, label: &'static str, topic: &'static str, page: &'static SetupPage, words: &'static str) -> Nav {
    Nav { id, label, topic, words, page: Some(page) }
}

/// Every page, by what one wants to change (KC, 2026-12-25), not by the program that does it.
pub static NAV: [Nav; 25] = [
    nav("effects", "Effects", "Look", &crate::setup_desktop::PAGE, "look shadow blur grey dim focus fade animation"),
    nav("wmlook", "Windows", "", &crate::setup_wm::PAGE, "look gaps gap rounding corners dim modal dialog fade"),
    nav("views", "Views", "Apps & views", &crate::setup_wm::PAGE, "view dual gap gaps single one app ultrawide wide fullscreen full screen pseudo"),
    nav("desktop", "Panel", "", &crate::setup_desktop::PAGE, "desktop frame hot corners notifications tray gauges agents limits"),
    nav("pip", "Picture-in-picture & zoom", "", &crate::setup_desktop::PAGE, "pip picture zoom magnify"),
    nav("wmrules", "Window rules", "", &crate::setup_wmrules::PAGE, "rules app_id title output fullscreen floating size"),
    nav("apps", "Default apps", "", &crate::setup_apps::PAGE, "browser mail files terminal open with chrome"),
    nav("keyboard", "Keyboard layout", "Input", &crate::setup_keyboard::PAGE, "language variant"),
    nav("keys", "Keys", "", &crate::setup_keys::PAGE, "keys binds bindings shortcuts hotkeys keyboard"),
    nav("wminput", "Touchpad & mouse", "", &crate::setup_wminput::PAGE, "input touchpad tap click clickfinger natural scrolling scroll speed pointer mouse acceleration left-handed key repeat"),
    Nav {
        id: "monitors",
        label: "Monitors",
        topic: "Monitors",
        words: "monitor display screen resolution mode scale refresh vrr rotation rotate transform portrait tv crt flicker geometry lag latency fernseher",
        page: None,
    },
    nav("games", "Game mode", "Game mode", &crate::setup_desktop::PAGE, "games gaming spiele"),
    nav("idle", "Idle", "Power", &crate::setup_idle::PAGE, "idle screensaver saver screen lock sleep suspend hibernate displays off dpms timeout bildschirmschoner"),
    nav("power", "Power & lid", "", &crate::setup_desktop::PAGE, "lid profile ac battery"),
    nav("battery", "Battery", "", &crate::setup_device::PAGE, "battery charge limit threshold power"),
    nav("ai", "AI", "AI", &crate::setup_ai::PAGE, "ai model models provider providers llm ollama llama anthropic openai gemini mistral openrouter claude key api ki modell"),
    nav("optional", "Features", "Features", &crate::setup_optional::PAGE, "features feature apps optional switch on off install podcasts funktionen anwendungen"),
    nav("time", "Date & time", "System", &crate::setup_time::PAGE, "clock zone timezone uhr zeit"),
    nav("session", "Programs & drives", "", &crate::setup_desktop::PAGE, "crash usb sd mount scope memory"),
    nav("privacy", "Privacy", "", &crate::setup_privacy::PAGE, "privacy history delete clear browser verlauf löschen datenschutz"),
    nav("autostart", "Autostart", "", &crate::setup_lists::PAGE, ""),
    nav("env", "Environment", "", &crate::setup_lists::PAGE, "variables"),
    nav("fingerprint", "Fingerprint", "", &crate::setup_device::PAGE, "fingerprint fprint finger enroll"),
    nav("updates", "System updates", "", &crate::setup_updates::PAGE, "updates update upgrade pacman packages restart reboot aktualisierung"),
    nav("system", "System check", "", &crate::setup_system::PAGE, "doctor missing packages"),
];

/// Each page module once.
pub static MODULES: [&SetupPage; 16] = [
    &crate::setup_keys::PAGE,
    &crate::setup_lists::PAGE,
    &crate::setup_wm::PAGE,
    &crate::setup_wmrules::PAGE,
    &crate::setup_wminput::PAGE,
    &crate::setup_desktop::PAGE,
    &crate::setup_idle::PAGE,
    &crate::setup_privacy::PAGE,
    &crate::setup_ai::PAGE,
    &crate::setup_system::PAGE,
    &crate::setup_device::PAGE,
    &crate::setup_apps::PAGE,
    &crate::setup_optional::PAGE,
    &crate::setup_keyboard::PAGE,
    &crate::setup_time::PAGE,
    &crate::setup_updates::PAGE,
];

// ---------------------------------------------------------------------------------------------
// Settings

/// Writes a luneo.toml key (journalled: `luneo undo`); None: back to luneo's default. True: written.
pub fn set(app: &mut App, key: &str, value: Option<Json>) -> bool {
    let call = match value {
        Some(v) => luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": v }) },
        None => luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": key }) },
    };
    let r = crate::actions::run(app, call, false, false, true);
    if let Err(e) = &r {
        note(app, &e.message, true);
    }
    r.is_ok()
}

/// The entry `d` steps from `cur`, round and round.
pub fn cycle<T: PartialEq + Copy>(list: &[T], cur: T, d: i64) -> T {
    let i = list.iter().position(|x| *x == cur).unwrap_or(0) as i64;
    list[(i + d).rem_euclid(list.len() as i64) as usize]
}

/// The entry of a rising `list` `d` steps from `cur`, without going round; a value between two entries goes
/// to its neighbour in that direction.
pub fn along<T: PartialEq + Copy + Ord>(list: &[T], cur: T, d: i64) -> T {
    let i = list.iter().position(|x| *x >= cur).unwrap_or(list.len() - 1) as i64;
    let i = if list.get(i as usize) == Some(&cur) || d < 0 { i + d } else { i };
    list[i.clamp(0, list.len() as i64 - 1) as usize]
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// A switch, its left edge at `x`.
pub fn toggle(c: &mut Canvas, t: &Theme, x: f32, cy: f32, on: bool) {
    let (tw, th) = (34.0, 16.0);
    c.border(x, cy - th / 2.0, tw, th, t.radius.min(8.0), 1.0, if on { t.accent } else { t.line_strong });
    let kx = if on { x + tw - 13.0 } else { x + 3.0 };
    c.rrect(kx, cy - 5.0, 10.0, 10.0, t.radius.min(5.0), if on { t.accent } else { t.muted });
}

/// The heading of a group of rows; it takes `SUB_H` from `y` on.
pub fn heading(c: &mut Canvas, t: &Theme, lx: f32, y: f32, text: &str) {
    c.text(lx + 20.0, y + SUB_H - 9.0, &upper(t, text), ui(t, t.fs_label, false), t.faint);
}

/// The strip at the foot of a page that ends at `end`: what the selected row does, and a second line.
pub fn detail(c: &mut Canvas, t: &Theme, lx: f32, end: f32, lw: f32, first: &str, second: &str) {
    let dy = end - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let (bf, sf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
    let first = fit(c, first, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &first, bf, t.text);
    let second = fit(c, second, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &second, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps() {
        assert_eq!((cycle(&[1, 2, 3], 3, 1), cycle(&[1, 2, 3], 1, -1), cycle(&[1, 2, 3], 9, 1)), (1, 3, 2));
        assert_eq!((along(&[1, 5, 9], 9, 1), along(&[1, 5, 9], 1, -1)), (9, 1));
        assert_eq!((along(&[1, 5, 9], 6, 1), along(&[1, 5, 9], 6, -1)), (9, 5));
    }

    #[test]
    fn every_page_has_a_module_and_a_name() {
        let names: Vec<&str> = MODULES.iter().map(|p| p.name).collect();
        for (i, n) in names.iter().enumerate() {
            assert!(!n.is_empty() && !names[..i].contains(n), "{n:?}");
        }
        for n in NAV.iter() {
            assert!(n.page.is_none_or(|p| names.contains(&p.name)), "{}", n.id);
        }
        assert!(!NAV[0].topic.is_empty());
    }
}
