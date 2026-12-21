//! The X window manager (W10a, SPEC "W10 Gaming"): X windows of luneo-wm's own Xwayland
//! (xwayland.rs) are windows like Wayland ones (workspaces, rules, focus, fullscreen), and the
//! helpers here answer for both kinds where the code used to ask an xdg toplevel.
//!
//! Coordinates: X places windows on one root window. luneo-wm tells each X window where it
//! shows on the desk (the outputs' places as xdg-output gives them, which Xwayland's RandR
//! monitors follow): an output's desk place plus the window's offset from the camera. A game
//! that sizes itself to a monitor thus gets the monitor's rectangle, and a fullscreen window
//! lies exactly on it. The X places are updated at each layout and after a flight, not during
//! one (the world moves under the outputs then). Override-redirect windows (menus, tooltips,
//! drag icons) are placed by their X position relative to the window they belong to (the
//! transient-for window, else the focused X window), so they open where the app means them
//! even while X places lag behind a flight.
//!
//! Keyboard focus: the seat's focus is a wl_surface, so the X side (SetInputFocus, or
//! WM_TAKE_FOCUS for globally active windows) goes through a small X connection of our own on
//! a thread (`focus_thread`): its property read must not block luneo-wm's loop.
//!
//! Scale: Xwayland gets the smallest output scale as its client scale, so X apps see real
//! pixels on a monitor at that scale (a desk monitor at 1; a laptop at 1.5 alone). One client
//! scale serves all outputs (Wayland has no per-output one): on mixed scales X windows on the
//! higher-scale output are drawn scaled up.

use std::os::fd::OwnedFd;
use std::sync::mpsc;

use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::with_states;
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::selection::data_device::{
    clear_data_device_selection, current_data_device_selection_userdata, request_data_device_client_selection,
    set_data_device_selection,
};
use smithay::wayland::selection::primary_selection::{
    clear_primary_selection, current_primary_selection_userdata, request_primary_client_selection,
    set_primary_selection,
};
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::{Reorder, ResizeEdge, WmWindowProperty, WmWindowType, XwmId};
use smithay::xwayland::{X11Surface, X11Wm, XWaylandClientData, XwmHandler};

use crate::state::Wm;

/// What the focus thread should do: focus an X window (its id, its WM_HINTS input flag) or
/// nothing.
pub enum Focus {
    Window(u32, bool),
    None,
}

#[derive(Default)]
pub struct Xw {
    /// Mapped override-redirect windows (menus, tooltips), in the space above everything.
    pub ors: Vec<Window>,
    focus: Option<mpsc::Sender<Focus>>,
    /// The X window the focus thread was told about last.
    focused_x: Option<u32>,
    /// The display, for the focus thread.
    display: Option<u32>,
}

/// Xwayland is up: the window manager starts on its X connection.
pub fn ready(wm: &mut Wm, sock: std::os::unix::net::UnixStream, client: smithay::reexports::wayland_server::Client, n: u32) {
    match X11Wm::start_wm(wm.handle.clone(), sock, client) {
        Ok(x) => wm.xwayland.xwm = Some(x),
        Err(e) => {
            eprintln!("luneo-wm: X window manager: {e}");
            return;
        }
    }
    update_scale(wm);
    wm.xw.display = Some(n);
    wm.xw.focused_x = None;
    eprintln!("luneo-wm: Xwayland ready on :{n}");
    // A window focused before (it was the first X client's) gets the X focus now.
    let surface = wm.seat.get_keyboard().and_then(|k| k.current_focus());
    focus_changed(wm, surface.as_ref());
}

/// The X server went: its windows with it.
pub fn gone(wm: &mut Wm) {
    let ids: Vec<u32> = wm.wins.iter().filter(|w| w.window.x11_surface().is_some()).map(|w| w.id).collect();
    for id in ids {
        if let Some(pos) = wm.wins.iter().position(|w| w.id == id) {
            wm.remove_window(pos);
        }
    }
    for w in std::mem::take(&mut wm.xw.ors) {
        wm.space.unmap_elem(&w);
    }
    wm.xw.focus = None;
    wm.xw.focused_x = None;
    wm.xw.display = None;
    wm.schedule_redraw();
}

/// Xwayland's client scale: the smallest output scale (see the module text). X windows get
/// their places again in it.
pub fn update_scale(wm: &Wm) {
    let Some(client) = &wm.xwayland.client else { return };
    let Some(data) = client.get_data::<XWaylandClientData>() else { return };
    let scale = wm
        .screens
        .iter()
        .map(|s| s.output.current_scale().fractional_scale())
        .min_by(f64::total_cmp)
        .unwrap_or(1.0)
        .max(1.0);
    if (data.compositor_state.client_scale() - scale).abs() > 1e-6 {
        data.compositor_state.set_client_scale(scale);
        eprintln!("luneo-wm: Xwayland client scale {scale}");
        for s in &wm.screens {
            // Outputs are sent again in the new scale.
            s.output.change_current_state(None, None, None, None);
        }
        // X windows hear their places in it.
        for w in &wm.wins {
            if let Some(x) = w.window.x11_surface() {
                let _ = x.configure(x.geometry());
            }
        }
    }
}

// ---- helpers for both window kinds ----

/// App id and title (X: WM_CLASS class, _NET_WM_NAME).
pub fn names(window: &Window) -> (String, String) {
    if let Some(x) = window.x11_surface() {
        return (x.class(), x.title());
    }
    let Some(t) = window.toplevel() else { return Default::default() };
    with_states(t.wl_surface(), |s| {
        s.data_map
            .get::<XdgToplevelSurfaceData>()
            .map(|d| {
                let d = d.lock().unwrap();
                (d.app_id.clone().unwrap_or_default(), d.title.clone().unwrap_or_default())
            })
            .unwrap_or_default()
    })
}

/// Size limits (0: none).
pub fn min_max(window: &Window) -> (Size<i32, Logical>, Size<i32, Logical>) {
    if let Some(x) = window.x11_surface() {
        return (x.min_size().unwrap_or_default(), x.max_size().unwrap_or_default());
    }
    let Some(t) = window.toplevel() else { return Default::default() };
    with_states(t.wl_surface(), |s| {
        let c = s.cached_state.get::<smithay::wayland::shell::xdg::SurfaceCachedState>().current().clone();
        (c.min_size, c.max_size)
    })
}

/// The window this one belongs to (xdg parent, X transient-for).
pub fn parent_id(wm: &Wm, window: &Window) -> Option<u32> {
    if let Some(x) = window.x11_surface() {
        let p = x.is_transient_for()?;
        return wm.wins.iter().find(|w| w.window.x11_surface().is_some_and(|s| s.window_id() == p)).map(|w| w.id);
    }
    let p = window.toplevel()?.parent()?;
    wm.wins.iter().find(|w| w.surface().as_ref() == Some(&p)).map(|w| w.id)
}

/// A window X apps mean as a dialog or a small helper: transient, or of such a type.
pub fn x_dialog(window: &Window) -> bool {
    window.x11_surface().is_some_and(|x| {
        x.is_transient_for().is_some()
            || x.is_popup()
            || matches!(
                x.window_type(),
                Some(
                    WmWindowType::Dialog
                        | WmWindowType::Utility
                        | WmWindowType::Splash
                        | WmWindowType::Toolbar
                        | WmWindowType::Menu
                        | WmWindowType::DropdownMenu
                        | WmWindowType::PopupMenu
                        | WmWindowType::Tooltip
                        | WmWindowType::Notification
                )
            )
    })
}

/// A modal X dialog (_NET_WM_STATE_MODAL).
pub fn x_modal(window: &Window) -> bool {
    window.x11_surface().is_some_and(|x| x.is_popup())
}

/// Sends what changed in a window's pending state (xdg; X windows get theirs at once).
pub fn send_pending(window: &Window) {
    if let Some(t) = window.toplevel() {
        t.send_pending_configure();
    }
}

pub fn close(window: &Window) {
    if let Some(t) = window.toplevel() {
        t.send_close();
    } else if let Some(x) = window.x11_surface() {
        let _ = x.close();
    }
}

/// The resizing state during a drag (xdg only: X has none).
pub fn set_resizing(window: &Window, on: bool) {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    if let Some(t) = window.toplevel() {
        t.with_pending_state(|s| if on { s.states.set(State::Resizing) } else { s.states.unset(State::Resizing) });
        t.send_pending_configure();
    }
}

/// A new size for a window being resized by hand.
pub fn request_size(wm: &Wm, window: &Window, size: Size<i32, Logical>) {
    if let Some(t) = window.toplevel() {
        t.with_pending_state(|s| s.size = Some(size));
        t.send_pending_configure();
    } else if let Some(x) = window.x11_surface() {
        let loc = wm.space.element_location(window).unwrap_or_default();
        configure(wm, x, Rectangle::new(loc, size), x.is_fullscreen(), x.is_maximized());
    }
}

// ---- desk coordinates ----

/// Where world rectangle `r` shows on the desk: through the output showing most of it (else the
/// active one).
pub fn desk_of(wm: &Wm, r: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let area = |o: &smithay::output::Output| {
        wm.space.output_geometry(o).and_then(|g| g.intersection(r)).map_or(0, |i| i.size.w as i64 * i.size.h as i64)
    };
    let out = wm
        .screens
        .iter()
        .map(|s| &s.output)
        .filter(|o| area(o) > 0)
        .max_by_key(|o| area(o))
        .or(wm.output.as_ref());
    let Some(out) = out else { return r };
    let g = wm.space.output_geometry(out).unwrap_or_default();
    let loc = out.current_location() + (r.loc - g.loc);
    // X coordinates are 16 bit.
    let loc = Point::from((loc.x.clamp(-30000, 30000), loc.y.clamp(-30000, 30000)));
    Rectangle::new(loc, r.size)
}

/// The world point a desk point shows (through the output it lies on, else the active one).
pub fn world_of(wm: &Wm, p: Point<i32, Logical>) -> Point<i32, Logical> {
    let on = |o: &smithay::output::Output| {
        Rectangle::new(o.current_location(), crate::screens::size_of(o).into()).contains(p)
    };
    let out = wm.screens.iter().map(|s| &s.output).find(|o| on(o)).or(wm.output.as_ref());
    let Some(out) = out else { return p };
    let g = wm.space.output_geometry(out).unwrap_or_default();
    g.loc + (p - out.current_location())
}

/// A fullscreen X window keeps covering the monitor its view lies on, also while the camera
/// looks elsewhere: Wine drops fullscreen when the window stops covering a monitor, and asks for
/// it again at once (it still sizes itself to the monitor), so off screen the two fought (W10).
fn fullscreen_desk(wm: &Wm, x: &X11Surface, r: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let ws = win_of(wm, x).and_then(|id| wm.view_of_win(id));
    let out = ws.and_then(|i| crate::screens::screen_of_ws(wm, i)).and_then(|i| wm.screens.get(i));
    match out.map(|s| &s.output) {
        Some(o) if crate::screens::size_of(o) == (r.size.w, r.size.h) => Rectangle::new(o.current_location(), r.size),
        _ => desk_of(wm, r),
    }
}

/// The output whose desk rectangle `r` is exactly (a game sizing itself to a monitor).
fn output_rect(wm: &Wm, r: Rectangle<i32, Logical>) -> bool {
    wm.screens.iter().any(|s| Rectangle::new(s.output.current_location(), crate::screens::size_of(&s.output).into()) == r)
}

/// An X window that asked for fullscreen before it was shown, or a borderless one of exactly a
/// monitor's size (how Wine and older games go fullscreen).
pub fn wants_fullscreen(wm: &Wm, window: &Window) -> bool {
    // Smithay's `is_decorated`: the client draws its own frame (Motif hints ask for none).
    window.x11_surface().is_some_and(|x| x.is_fullscreen() || (x.is_decorated() && output_rect(wm, x.geometry())))
}

/// Tells an X window its place (world rectangle `r`) and state.
pub fn configure(wm: &Wm, x: &X11Surface, r: Rectangle<i32, Logical>, fullscreen: bool, maximized: bool) {
    let desk = if fullscreen { fullscreen_desk(wm, x, r) } else { desk_of(wm, r) };
    if x.is_fullscreen() != fullscreen {
        let _ = x.set_fullscreen(fullscreen);
    }
    if x.is_maximized() != maximized {
        let _ = x.set_maximized(maximized);
    }
    if x.geometry() != desk {
        let _ = x.configure(desk);
    }
}

/// X places after the camera moved (a flight landed, a jump): every shown X window's.
pub fn sync(wm: &Wm) {
    if wm.xwayland.xwm.is_none() {
        return;
    }
    for w in &wm.wins {
        let Some(x) = w.window.x11_surface() else { continue };
        if !w.placed || w.hidden {
            continue;
        }
        let Some(r) = wm.space.element_geometry(&w.window) else { continue };
        configure(wm, x, Rectangle::new(r.loc, x.geometry().size), w.fullscreen, w.maximized && !w.fullscreen);
    }
}

// ---- focus ----

/// The person's keyboard moved: the X focus follows (an X window, or none).
pub fn focus_changed(wm: &mut Wm, focused: Option<&WlSurface>) {
    let Some(n) = wm.xw.display else { return };
    let x = focused.and_then(|s| {
        wm.wins.iter().find_map(|w| w.window.x11_surface().filter(|x| x.wl_surface().as_ref() == Some(s)).cloned())
    });
    let id = x.as_ref().map(|x| x.window_id());
    if id == wm.xw.focused_x {
        return;
    }
    wm.xw.focused_x = id;
    // The connection lives while X windows do: with it Xwayland's `-terminate` would never
    // see its last client go (`forget`).
    if wm.xw.focus.is_none() {
        if x.is_none() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let display = format!(":{n}");
        let _ = std::thread::Builder::new().name("x-focus".into()).spawn(move || focus_thread(&display, rx));
        wm.xw.focus = Some(tx);
    }
    let Some(tx) = &wm.xw.focus else { return };
    let msg = match &x {
        Some(x) => Focus::Window(x.window_id(), x.hints().and_then(|h| h.input).unwrap_or(true)),
        None => Focus::None,
    };
    let _ = tx.send(msg);
    if let (Some(x), Some(xwm)) = (&x, wm.xwayland.xwm.as_mut()) {
        let _ = xwm.raise_window(x);
    }
}

pub fn focus_thread(display: &str, rx: mpsc::Receiver<Focus>) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt, EventMask, InputFocus};
    let Ok((conn, _)) = x11rb::rust_connection::RustConnection::connect(Some(display)) else {
        eprintln!("luneo-wm: X focus connection to {display} failed");
        return;
    };
    let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).ok().and_then(|c| c.reply().ok()).map(|r| r.atom);
    let (Some(protocols), Some(take)) = (atom("WM_PROTOCOLS"), atom("WM_TAKE_FOCUS")) else { return };
    while let Ok(mut msg) = rx.recv() {
        // Only the newest matters.
        while let Ok(m) = rx.try_recv() {
            msg = m;
        }
        match msg {
            Focus::Window(w, input) => {
                let takes = conn
                    .get_property(false, w, protocols, AtomEnum::ATOM, 0, 32)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|r| r.value32().is_some_and(|mut v| v.any(|a| a == take)));
                if input {
                    let _ = conn.set_input_focus(InputFocus::NONE, w, x11rb::CURRENT_TIME);
                }
                if takes {
                    let ev = ClientMessageEvent::new(32, w, protocols, [take, x11rb::CURRENT_TIME, 0, 0, 0]);
                    let _ = conn.send_event(false, w, EventMask::NO_EVENT, ev);
                }
            }
            Focus::None => {
                let _ = conn.set_input_focus(InputFocus::NONE, x11rb::NONE, x11rb::CURRENT_TIME);
            }
        }
        if conn.flush().is_err() {
            return;
        }
    }
}

// ---- override-redirect windows ----

/// Where an override-redirect window lies in the world: by its X offset from the window it
/// belongs to, else through the desk.
fn or_loc(wm: &Wm, x: &X11Surface) -> Point<i32, Logical> {
    let g = x.geometry();
    let owner = x
        .is_transient_for()
        .and_then(|p| wm.wins.iter().find(|w| w.window.x11_surface().is_some_and(|s| s.window_id() == p)))
        .or_else(|| {
            wm.focused.and_then(|f| wm.win(f)).filter(|w| w.window.x11_surface().is_some())
        });
    if let Some(o) = owner
        && let (Some(ox), Some(loc)) = (o.window.x11_surface(), wm.space.element_location(&o.window))
    {
        return loc + (g.loc - ox.geometry().loc);
    }
    world_of(wm, g.loc)
}

fn place_or(wm: &mut Wm, x: &X11Surface) {
    let loc = or_loc(wm, x);
    if xdebug() {
        eprintln!("luneo-wm: X override-redirect {:#x} {:?} at world {loc:?} (surface {})", x.window_id(), x.geometry(), x.wl_surface().is_some());
    }
    let Some(w) = wm.xw.ors.iter().find(|w| w.x11_surface() == Some(x)).cloned() else { return };
    wm.space.map_element(w, loc, true);
    wm.schedule_redraw();
}

/// `LUNEO_WM_XDEBUG=1`: X window management logged.
pub fn xdebug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUNEO_WM_XDEBUG").is_some())
}

/// Override-redirect windows stay above all others.
pub fn raise_ors(wm: &mut Wm) {
    for w in wm.xw.ors.clone() {
        wm.space.raise_element(&w, false);
    }
}

fn win_of(wm: &Wm, x: &X11Surface) -> Option<u32> {
    wm.wins.iter().find(|w| w.window.x11_surface() == Some(x)).map(|w| w.id)
}

fn forget(wm: &mut Wm, x: &X11Surface) {
    if let Some(pos) = wm.wins.iter().position(|w| w.window.x11_surface() == Some(x)) {
        wm.remove_window(pos);
    }
    if let Some(i) = wm.xw.ors.iter().position(|w| w.x11_surface() == Some(x)) {
        let w = wm.xw.ors.remove(i);
        wm.space.unmap_elem(&w);
        wm.schedule_redraw();
    }
    // The last X window went: the focus connection closes, Xwayland may end (xwayland.rs).
    if wm.wins.iter().all(|w| w.window.x11_surface().is_none()) {
        wm.xw.focus = None;
        wm.xw.focused_x = None;
        crate::xwayland::idle(wm, &None, true);
    }
}

/// The pointer button that started a client's move or resize is still held on this window.
fn button_held_on(wm: &Wm, x: &X11Surface) -> bool {
    let Some(pointer) = wm.seat.get_pointer() else { return false };
    if !pointer.is_grabbed() {
        return false;
    }
    let Some(s) = x.wl_surface() else { return false };
    pointer.grab_start_data().and_then(|d| d.focus).is_some_and(|(f, _)| f == s)
}

fn edges(e: ResizeEdge) -> (i32, i32) {
    match e {
        ResizeEdge::Top => (0, -1),
        ResizeEdge::Bottom => (0, 1),
        ResizeEdge::Left => (-1, 0),
        ResizeEdge::Right => (1, 0),
        ResizeEdge::TopLeft => (-1, -1),
        ResizeEdge::TopRight => (1, -1),
        ResizeEdge::BottomLeft => (-1, 1),
        ResizeEdge::BottomRight => (1, 1),
    }
}

/// Events of the running server's manager (not of a retired one).
fn live(wm: &Wm, xwm: XwmId) -> bool {
    wm.xwayland.xwm.as_ref().is_some_and(|w| w.id() == xwm)
}

/// The focused window is an X window (X apps may read the clipboard then).
fn x_focused(wm: &Wm) -> bool {
    wm.focused.and_then(|f| wm.win(f)).is_some_and(|w| w.window.x11_surface().is_some())
}

impl XwmHandler for Wm {
    fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
        self.xshell_cur = Some(xwm);
        std::iter::once(&mut self.xwayland)
            .chain(self.xtests.iter_mut())
            .flat_map(|x| x.xwm.iter_mut().chain(x.retired.iter_mut()))
            .find(|w| w.id() == xwm)
            .expect("X window manager")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    /// A window wants to be shown: it becomes a window of ours, placed at its first buffer.
    fn map_window_request(&mut self, xwm: XwmId, window: X11Surface) {
        if let Some(name) = crate::xwayland::vout_of(self, xwm) {
            return crate::xtest::map(self, &name, window);
        }
        if !live(self, xwm) {
            return;
        }
        if let Err(e) = window.set_mapped(true) {
            eprintln!("luneo-wm: X window {}: map: {e}", window.window_id());
            return;
        }
        if win_of(self, &window).is_some() {
            return;
        }
        let pid = window.get_client_pid().ok().or_else(|| window.pid()).map_or(0, |p| p as i32);
        let client_pid = self
            .xwayland
            .client
            .as_ref()
            .and_then(|c| c.get_credentials(&self.dh).ok())
            .map_or(0, |c| c.pid);
        self.add_window(Window::new_x11_window(window), pid, client_pid);
        crate::xwayland::idle(self, &None, false);
    }

    fn mapped_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        if let Some(name) = crate::xwayland::vout_of(self, xwm) {
            return crate::xtest::map_or(self, &name, window);
        }
        if !live(self, xwm) {
            return;
        }
        if self.xw.ors.iter().any(|w| w.x11_surface() == Some(&window)) {
            return;
        }
        self.xw.ors.push(Window::new_x11_window(window.clone()));
        place_or(self, &window);
    }

    fn unmapped_window(&mut self, xwm: XwmId, window: X11Surface) {
        if let Some(name) = crate::xwayland::vout_of(self, xwm) {
            return crate::xtest::forget(self, &name, &window, false);
        }
        forget(self, &window);
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
    }

    fn destroyed_window(&mut self, xwm: XwmId, window: X11Surface) {
        if let Some(name) = crate::xwayland::vout_of(self, xwm) {
            return crate::xtest::forget(self, &name, &window, true);
        }
        forget(self, &window);
    }

    /// Floating windows may move and size themselves; others keep their place (they hear it
    /// again). A borderless window that asks for exactly a monitor goes fullscreen there (how
    /// Wine and older games go fullscreen).
    fn configure_request(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        if crate::xwayland::vout_of(self, xwm).is_some() {
            return crate::xtest::configure_request(self, &window, x, y, w, h);
        }
        if !live(self, xwm) {
            return;
        }
        let g = window.geometry();
        let want = Rectangle::new(
            (x.unwrap_or(g.loc.x), y.unwrap_or(g.loc.y)).into(),
            (w.map_or(g.size.w, |v| v as i32), h.map_or(g.size.h, |v| v as i32)).into(),
        );
        let Some(id) = win_of(self, &window) else {
            // Not ours (yet): as asked.
            let _ = window.configure(want);
            return;
        };
        let Some(win) = self.win(id) else { return };
        if !win.placed {
            let _ = window.configure(want);
            return;
        }
        if !win.fullscreen && window.is_decorated() && output_rect(self, want) {
            self.set_fullscreen(id, 1);
            return;
        }
        if win.floating && !win.fullscreen {
            let loc = world_of(self, want.loc);
            let size = (want.size.w.max(1), want.size.h.max(1));
            self.set_window_geometry(id, (loc.x, loc.y), Some(size));
            if let Some(win) = self.win(id) {
                let r = self.space.element_geometry(&win.window).unwrap_or(want);
                configure(self, &window, Rectangle::new(r.loc, want.size), false, false);
            }
            return;
        }
        // Its place stays: a synthetic configure says so.
        let _ = window.configure(None);
    }

    fn configure_notify(&mut self, _xwm: XwmId, window: X11Surface, _geometry: Rectangle<i32, Logical>, _above: Option<u32>) {
        if window.is_override_redirect() {
            place_or(self, &window);
        }
    }

    fn property_notify(&mut self, xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if !matches!(property, WmWindowProperty::Title | WmWindowProperty::Class) {
            return;
        }
        if crate::xwayland::vout_of(self, xwm).is_some() {
            return crate::vout::renamed(self, &window);
        }
        if !live(self, xwm) {
            return;
        }
        let Some(id) = win_of(self, &window) else { return };
        self.set_names(id, window.class(), window.title());
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = win_of(self, &window) {
            self.set_maximized(id, 1);
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = win_of(self, &window) {
            self.set_maximized(id, 0);
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if crate::vout::x_fullscreen(self, &window, true) {
            return;
        }
        if let Some(id) = win_of(self, &window) {
            self.set_fullscreen(id, 1);
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if crate::vout::x_fullscreen(self, &window, false) {
            return;
        }
        if let Some(id) = win_of(self, &window) {
            self.set_fullscreen(id, 0);
        }
    }

    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let Some(id) = win_of(self, &window) else { return };
        self.set_minimized(id, 1);
    }

    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = win_of(self, &window) {
            self.set_minimized(id, 0);
        }
    }

    fn resize_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32, edge: ResizeEdge) {
        if !button_held_on(self, &window) {
            return;
        }
        if let Some(id) = win_of(self, &window) {
            crate::grab::start(self, id, crate::grab::Kind::Resize, Some(edges(edge)));
        }
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        if !button_held_on(self, &window) {
            return;
        }
        if let Some(id) = win_of(self, &window) {
            crate::grab::start(self, id, crate::grab::Kind::Move, None);
        }
    }

    fn allow_selection_access(&mut self, xwm: XwmId, selection: SelectionTarget) -> bool {
        if !live(self, xwm) {
            return false;
        }
        if xdebug() {
            eprintln!("luneo-wm: X reads the {selection:?} selection: {}", x_focused(self));
        }
        x_focused(self)
    }

    fn send_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        if !live(self, xwm) {
            return;
        }
        let seat = self.seat.clone();
        let res = match selection {
            SelectionTarget::Clipboard => request_data_device_client_selection(&seat, mime_type, fd).map_err(|e| e.to_string()),
            SelectionTarget::Primary => request_primary_client_selection(&seat, mime_type, fd).map_err(|e| e.to_string()),
        };
        if let Err(e) = res {
            eprintln!("luneo-wm: X client reads the {selection:?} selection: {e}");
        }
    }

    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if !live(self, xwm) {
            return;
        }
        if xdebug() {
            eprintln!("luneo-wm: X sets the {selection:?} selection: {mime_types:?}");
        }
        let seat = self.seat.clone();
        match selection {
            SelectionTarget::Clipboard => set_data_device_selection(&self.dh, &seat, mime_types, ()),
            SelectionTarget::Primary => set_primary_selection(&self.dh, &seat, mime_types, ()),
        }
    }

    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        if !live(self, xwm) {
            return;
        }
        let seat = self.seat.clone();
        // Only a selection X set (ours, the server's) is cleared, not a Wayland client's.
        match selection {
            SelectionTarget::Clipboard => {
                if current_data_device_selection_userdata(&seat).is_some() {
                    clear_data_device_selection(&self.dh, &seat);
                }
            }
            SelectionTarget::Primary => {
                if current_primary_selection_userdata(&seat).is_some() {
                    clear_primary_selection(&self.dh, &seat);
                }
            }
        }
    }

    fn disconnected(&mut self, xwm: XwmId) {
        // A retired manager's end (luneo-wm ended its server, xwayland.rs): it goes now.
        if !live(self, xwm) && crate::xwayland::vout_of(self, xwm).is_none() {
            for x in std::iter::once(&mut self.xwayland).chain(self.xtests.iter_mut()) {
                x.retired.retain(|w| w.id() != xwm);
            }
            return;
        }
        eprintln!("luneo-wm: X window manager lost its connection");
        let key = crate::xwayland::vout_of(self, xwm);
        crate::xwayland::exited(self, &key);
    }
}

impl XWaylandShellHandler for Wm {
    /// The shell state of the X server whose window manager Smithay asked for last (it does so
    /// before each serial lookup or insert). Smithay's state matches X windows to wl_surfaces by
    /// serial alone and never forgets an entry, while each Xwayland counts serials from 1: with one
    /// map for all, a virtual output's X window could take a surface of the person's X server (or
    /// a dead one of an earlier run). Each run has a map of its own.
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        let owns = |x: &crate::xwayland::Xwayland, id: XwmId| {
            x.xwm.iter().chain(x.retired.iter()).any(|w| w.id() == id)
        };
        let which = self.xshell_cur.and_then(|id| {
            if owns(&self.xwayland, id) && self.xwayland.shell.is_some() {
                return Some(None);
            }
            self.xtests.iter().position(|x| owns(x, id) && x.shell.is_some()).map(Some)
        });
        match which {
            Some(None) => self.xwayland.shell.as_mut().expect("checked"),
            Some(Some(i)) => self.xtests[i].shell.as_mut().expect("checked"),
            None => &mut self.xwayland_shell_state,
        }
    }

    /// The X window has its wl_surface: placed when it has a picture already (else at its next
    /// commit, as Wayland windows).
    fn surface_associated(&mut self, xwm: XwmId, surface: WlSurface, window: X11Surface) {
        if xdebug() {
            eprintln!("luneo-wm: X window {} has its surface (ours: {:?})", window.window_id(), win_of(self, &window));
        }
        // A virtual output's X window goes there now, buffer or not: it gets frame callbacks only
        // there (waiting for a commit could wait for ever).
        if crate::xwayland::vout_of(self, xwm).is_some() {
            if let Some(w) = win_of(self, &window).and_then(|id| self.win(id)).map(|w| w.window.clone()) {
                crate::vout::claim(self, &w);
            } else if window.is_override_redirect() {
                crate::vout::kick(self);
            }
            return;
        }
        let Some(id) = win_of(self, &window) else {
            if window.is_override_redirect() {
                self.schedule_redraw();
            }
            return;
        };
        let has_buffer =
            smithay::backend::renderer::utils::with_renderer_surface_state(&surface, |s| s.buffer().is_some())
                .unwrap_or(false);
        if has_buffer && self.win(id).is_some_and(|w| !w.placed) {
            self.first_place(id);
        }
    }
}

smithay::delegate_xwayland_shell!(Wm);
