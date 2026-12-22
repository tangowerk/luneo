//! luneo apps (B-199 step 2b): every panel page (Setup, Audio, Network, Bluetooth, Music, Chats,
//! Themes, Keys) is its own xdg toplevel. luneo-wm treats it like any app (a place in
//! the app list, shown in the app area, Super+W closes it); it is in the list only while open.
//!
//! Each page keeps its own [`Palette`]. The palette and card code works on `app.ui.pal.open`, so a
//! page's events and paints run inside [`with`]: it parks what `pal.open` holds (the panel's
//! palette, or an outer page's), puts the page's palette there and makes the page the card's host
//! ([`host`]: the surface the card code paints to and reads hits from), then swaps everything
//! back. Outside [`with`] `pal.open` is the panel's (or a picker's) as before.

use crate::app::{App, Role};
use crate::palette::{Mode, Palette};

/// App ids of luneo apps start with this (luneo-wm sees them as normal apps).
pub const APP_ID_PREFIX: &str = "luneo-page-";

pub struct Page {
    pub mode: Mode,
    /// None while the page is the host (its palette is in `pal.open`) or after it closed.
    pal: Option<Box<Palette>>,
}

#[derive(Default)]
pub struct State {
    list: Vec<Page>,
    /// The page that hosts the card code now (inside [`with`]).
    host: Option<Mode>,
    /// The page the last button press went to (a release elsewhere ends its drag).
    pub press: Option<Mode>,
    /// Pages whose content changed while luneo-wm hid them: painted when they show again.
    stale: Vec<Mode>,
}

/// Modes that are luneo apps; the rest (search, pickers, system menu) stay on the panel or
/// the picker card.
pub fn is_page(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::Setup | Mode::Bluetooth | Mode::Audio | Mode::Network | Mode::Music | Mode::Chats | Mode::Themes | Mode::Keys | Mode::Agents
    )
}

pub fn name(mode: Mode) -> &'static str {
    match mode {
        Mode::Setup => "setup",
        Mode::Bluetooth => "bluetooth",
        Mode::Audio => "audio",
        Mode::Network => "network",
        Mode::Music => "music",
        Mode::Chats => "chats",
        Mode::Themes => "themes",
        Mode::Keys => "keys",
        Mode::Agents => "agents",
        _ => "page",
    }
}

fn mode_of(name: &str) -> Option<Mode> {
    Mode::parse(name).filter(|m| is_page(*m))
}

pub fn title(mode: Mode) -> &'static str {
    match mode {
        Mode::Setup => "Setup",
        Mode::Bluetooth => "Bluetooth",
        Mode::Audio => "Audio",
        Mode::Network => "Network",
        Mode::Music => "Music",
        Mode::Chats => "Chats",
        Mode::Themes => "Themes",
        Mode::Keys => "Keys",
        Mode::Agents => "Agents",
        _ => "luneo",
    }
}

/// Icon theme name of a page's glyph in the app list.
fn icon(mode: Mode) -> &'static str {
    match mode {
        Mode::Setup => "preferences-system",
        Mode::Bluetooth => "bluetooth",
        Mode::Audio => "audio-volume-high",
        Mode::Network => "network-wireless",
        Mode::Music => "multimedia-player",
        Mode::Chats => "internet-chat",
        Mode::Themes => "preferences-desktop-theme",
        Mode::Agents => "utilities-terminal",
        _ => "preferences-desktop-keyboard-shortcuts",
    }
}

pub fn role(mode: Mode) -> Role {
    Role::Page(name(mode).to_string())
}

/// The surface the card code works on: the hosting page, else the panel / picker card.
pub fn host(app: &App) -> Role {
    app.ui.pages.host.map_or(Role::Card, role)
}

/// Whether a page hosts the card code now.
pub fn hosting(app: &App) -> Option<Mode> {
    app.ui.pages.host
}

/// Whether a window is a luneo app (luneod's other toplevels, the test monitor previews, aren't).
pub fn is_page_window(w: &crate::wmc::Window) -> bool {
    w.app_id.starts_with(APP_ID_PREFIX)
}

/// Whether a window counts as an app for the app list, the running tiles and the empty-monitor
/// check: everything but luneod's own non-app toplevels.
pub fn is_app_window(w: &crate::wmc::Window) -> bool {
    w.pid != std::process::id() as i32 || is_page_window(w) || w.app_id == crate::capture::preview::MIRROR_ID
}

/// A luneo app's name and glyph in the app list.
pub fn identity(w: &crate::wmc::Window) -> Option<(String, String, Option<String>)> {
    let mode = mode_of(w.app_id.strip_prefix(APP_ID_PREFIX)?)?;
    Some((title(mode).to_string(), String::new(), Some(icon(mode).to_string())))
}

pub fn is_open(app: &App, mode: Mode) -> bool {
    app.ui.pages.list.iter().any(|p| p.mode == mode)
}

/// A luneo app was opened and luneo-wm doesn't list its window yet: a monitor that looks empty
/// is about to show it (Take 10 #79: the panel opened there and hid it).
pub fn pending(app: &App) -> bool {
    let own = std::process::id() as i32;
    app.ui.pages.list.iter().any(|p| !app.core.wm.windows.iter().any(|w| w.pid == own && w.app_id == app_id(p.mode)))
}

/// Runs `f` with page `mode` as the card's host (its palette in `pal.open`). None: no such page.
pub fn with<R>(app: &mut App, mode: Mode, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    if app.ui.pages.host == Some(mode) {
        return Some(f(app));
    }
    let i = app.ui.pages.list.iter().position(|p| p.mode == mode)?;
    let pal = app.ui.pages.list[i].pal.take()?;
    let parked = app.ui.pal.open.replace(pal);
    let outer = app.ui.pages.host.replace(mode);
    let sel = app.ui.sel.take();
    let r = f(app);
    app.ui.sel = sel;
    app.ui.pages.host = outer;
    let mine = std::mem::replace(&mut app.ui.pal.open, parked);
    // The page may have closed inside `f` (its palette was taken then).
    match (app.ui.pages.list.iter_mut().find(|p| p.mode == mode), mine) {
        (Some(p), Some(pal)) => p.pal = Some(pal),
        (Some(_), None) => app.ui.pages.list.retain(|p| p.mode != mode),
        (None, _) => {}
    }
    Some(r)
}

/// Runs a change hook for page `mode` too (when it is open and not already the host).
pub fn also(app: &mut App, mode: Mode, f: fn(&mut App)) {
    if app.ui.pages.host != Some(mode) {
        with(app, mode, f);
    }
}

/// Opens luneo app `mode` (or shows the open one) on `output`: luneo-wm brings a new app to the
/// front of the focused monitor; an open one is fetched to `output`.
pub fn open(app: &mut App, mode: Mode, output: Option<String>) {
    let output = output.or_else(|| app.output.clone());
    if is_open(app, mode) {
        let id = app.core.wm.windows.iter().find(|w| w.app_id == app_id(mode) && w.pid == std::process::id() as i32).map(|w| w.id);
        if let (Some(id), Some(out)) = (id, output.as_deref()) {
            crate::wmc::show_app(app, id, out, false);
        }
        return;
    }
    app.ui.pages.list.push(Page { mode, pal: Some(Box::new(Palette::new(output.clone()))) });
    with(app, mode, |app| crate::palette::init_page(app, mode));
    let spec = crate::app::Spec {
        layer: smithay_client_toolkit::shell::wlr_layer::Layer::Top,
        anchor: smithay_client_toolkit::shell::wlr_layer::Anchor::empty(),
        size: (1200, 800),
        margin: [0; 4],
        keyboard: smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None,
        input: true,
        namespace: app_id(mode),
        output: None,
        tiny: false,
    };
    app.place(role(mode), spec);
    app.set_title(&role(mode), title(mode));
    // The Agents app shows the sessions' test monitors live: their streams start with it, not only
    // with the panel (Take 9 #58: opened from the frame's dots, its picture stayed grey).
    if mode == Mode::Agents {
        crate::agents::thumb::sync(app);
    }
    crate::ipc::broadcast(app, "page", serde_json::json!({ "open": name(mode) }));
}

fn app_id(mode: Mode) -> &'static str {
    match mode {
        Mode::Setup => "luneo-page-setup",
        Mode::Bluetooth => "luneo-page-bluetooth",
        Mode::Audio => "luneo-page-audio",
        Mode::Network => "luneo-page-network",
        Mode::Music => "luneo-page-music",
        Mode::Chats => "luneo-page-chats",
        Mode::Themes => "luneo-page-themes",
        Mode::Agents => "luneo-page-agents",
        _ => "luneo-page-keys",
    }
}

/// The palette of the hosting page was taken (Esc, Enter on a picker entry, `palette::close`):
/// the page's own cleanup, then its window goes.
pub fn closed(app: &mut App, mode: Mode) {
    match mode {
        Mode::Setup => {
            crate::setup_keys::closed(app);
            crate::setup_wm::closed(app);
        }
        Mode::Chats => crate::chatview::close(app),
        _ => {}
    }
    app.ui.pages.list.retain(|p| p.mode != mode);
    app.destroy(&role(mode));
    match mode {
        Mode::Agents => crate::agents::thumb::sync(app),
        Mode::Music => crate::viz::sync(app),
        _ => {}
    }
    crate::ipc::broadcast(app, "page", serde_json::json!({ "closed": name(mode) }));
}

/// The compositor asked page `name` to close (Super+W, app action close): the palette closes as
/// it would on Esc, which ends in [`closed`].
pub fn close_request(app: &mut App, name: &str) {
    let Some(mode) = mode_of(name) else { return };
    if with(app, mode, crate::palette::close).is_none() {
        app.ui.pages.list.retain(|p| p.mode != mode);
    }
}

/// Closes page `mode` (CLI/MCP, panel toggles).
pub fn close(app: &mut App, mode: Mode) {
    close_request(app, name(mode));
}

/// The page whose surface `role` is.
fn page_of(role: &Role) -> Option<Mode> {
    match role {
        Role::Page(n) => mode_of(n),
        _ => None,
    }
}

/// Configure or a wanted repaint of a page's surface.
pub fn redraw(app: &mut App, r: &Role) {
    if let Some(mode) = page_of(r) {
        with(app, mode, |app| {
            crate::card::paint_page(app);
        });
    }
}

/// Repaints every page on screen except the host (content they show changed elsewhere: levels,
/// devices, new messages). Unchanged frames are dropped by the image pool's fingerprint. A page
/// luneo-wm hides (another app in front) only notes it and paints once it shows again
/// ([`wm_changed`]): the stress test found every refresh painting all open pages (~25 ms with 8).
pub fn refresh_all(app: &mut App) {
    let modes: Vec<Mode> = app.ui.pages.list.iter().map(|p| p.mode).filter(|m| Some(*m) != app.ui.pages.host).collect();
    for m in modes {
        if !app.surface_shown(&role(m)) {
            continue;
        }
        if on_screen(app, m) {
            with(app, m, |app| {
                crate::card::paint_page(app);
            });
        } else if !app.ui.pages.stale.contains(&m) {
            app.ui.pages.stale.push(m);
        }
    }
}

/// Whether page `mode` is open and shows.
pub fn visible(app: &App, mode: Mode) -> bool {
    is_open(app, mode) && on_screen(app, mode)
}

/// Whether page `mode`'s window shows: on a shown view and not hidden, or as a picture-in-picture.
fn on_screen(app: &App, mode: Mode) -> bool {
    let own = std::process::id() as i32;
    let st = &app.core.wm;
    let Some(w) = st.windows.iter().find(|w| w.app_id == app_id(mode) && w.pid == own) else { return true };
    let shown = !w.hidden && st.workspaces.iter().any(|v| v.id == w.workspace && v.shown);
    shown || crate::pip::has(app, w.id)
}

/// The monitor that shows page `mode`.
pub fn output(app: &App, mode: Mode) -> Option<String> {
    let own = std::process::id() as i32;
    let st = &app.core.wm;
    let w = st.windows.iter().find(|w| w.app_id == app_id(mode) && w.pid == own)?;
    st.workspaces.iter().find(|v| v.id == w.workspace && v.shown).map(|v| v.output.clone())
}

/// luneo-wm's views changed: pages that missed a repaint while hidden and show now paint.
pub fn wm_changed(app: &mut App) {
    // The visualizer runs only while the Music page shows.
    crate::viz::sync(app);
    if app.ui.pages.stale.is_empty() {
        return;
    }
    let due: Vec<Mode> = app.ui.pages.stale.iter().copied().filter(|m| on_screen(app, *m)).collect();
    app.ui.pages.stale.retain(|m| !due.contains(m));
    for m in due {
        if app.surface_shown(&role(m)) && Some(m) != app.ui.pages.host {
            with(app, m, |app| {
                crate::card::paint_page(app);
            });
        }
    }
}

/// Global logical position of a page's toplevel (luneo-wm's place of its window).
pub fn origin(app: &App, r: &Role) -> Option<(f64, f64)> {
    let mode = page_of(r)?;
    let own = std::process::id() as i32;
    let w = app.core.wm.windows.iter().find(|w| w.app_id == app_id(mode) && w.pid == own)?;
    // Places are world coordinates: the output whose camera shows the window maps them to the
    // screen (Take 10 #80: a view-centre guess was ~2780 px off on a scaled laptop screen).
    let view = app.core.wm.workspaces.iter().find(|v| v.id == w.workspace && v.shown)?;
    let o = crate::capture::outputs(app).into_iter().find(|o| o.name == view.output)?;
    let &(_, cx, cy, _, _) = app.core.wm.cameras.iter().find(|c| c.0 == view.output)?;
    Some((o.x + (w.place.0 - cx) as f64, o.y + (w.place.1 - cy) as f64))
}

/// The page an input event belongs to: pointer events by their surface, keys by the keyboard
/// focus.
pub fn event_page(app: &App, ev: &crate::app::Input) -> Option<Mode> {
    use crate::app::Input;
    match ev {
        Input::Click(r, ..) | Input::RightClick(r, ..) | Input::Motion(r, ..) | Input::Leave(r) | Input::Scroll(r, _) | Input::Enter(r) => page_of(r),
        Input::Release(r, ..) => page_of(r).or(app.ui.pages.press),
        Input::Key(_) => app.kb_role.as_ref().and_then(page_of),
        _ => None,
    }
}

/// The event with the card as its surface (the card's handlers match on it; they paint and hit
/// test on [`host`]).
pub fn as_card(ev: crate::app::Input) -> crate::app::Input {
    use crate::app::Input;
    match ev {
        Input::Enter(_) => Input::Enter(Role::Card),
        Input::Leave(_) => Input::Leave(Role::Card),
        Input::Motion(_, x, y) => Input::Motion(Role::Card, x, y),
        Input::Click(_, x, y) => Input::Click(Role::Card, x, y),
        Input::RightClick(_, x, y) => Input::RightClick(Role::Card, x, y),
        Input::Release(_, x, y) => Input::Release(Role::Card, x, y),
        Input::Scroll(_, dy) => Input::Scroll(Role::Card, dy),
        other => other,
    }
}

/// The palette whose hits `role` shows (the panel's, a hosting or a parked page's).
pub fn palette_on<'a>(app: &'a App, role: &Role) -> Option<&'a Palette> {
    match page_of(role) {
        Some(m) if app.ui.pages.host != Some(m) => app.ui.pages.list.iter().find(|p| p.mode == m)?.pal.as_deref(),
        _ => app.ui.pal.open.as_deref(),
    }
}

/// The page with the keyboard focus (for CLI/MCP calls that act on "the panel").
pub fn focused(app: &App) -> Option<Mode> {
    app.kb_role.as_ref().and_then(page_of).filter(|m| is_open(app, *m))
}

/// Open pages (introspection).
pub fn state(app: &App) -> serde_json::Value {
    serde_json::json!(app.ui.pages.list.iter().map(|p| serde_json::json!({
        "name": name(p.mode),
        "shown": app.surface_shown(&role(p.mode)),
        "keyboard": app.kb_role == Some(role(p.mode)),
        "size": app.surface_logical(&role(p.mode)),
    })).collect::<Vec<_>>())
}
