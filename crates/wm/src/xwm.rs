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
    /// The same, but only if the X focus is on no window.
    Check(u32, bool),
    None,
}

#[derive(Default)]
pub struct Xw {
    /// Mapped override-redirect windows (menus, tooltips), in the space above everything.
    pub ors: Vec<Window>,
    focus: Option<mpsc::Sender<Focus>>,
    keeper: Option<Keeper>,
    /// The X window the focus thread was told about last.
    focused_x: Option<u32>,
    /// The display, for the focus thread.
    display: Option<u32>,
    /// X windows told that they are minimized (`WM_STATE`): they hear when they are shown again (`shown`).
    iconic: Vec<u32>,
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
    (wm.xw.focus, wm.xw.keeper) = start_focus(n).unzip();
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
    (wm.xw.focus, wm.xw.keeper) = (None, None);
    wm.xw.focused_x = None;
    wm.xw.display = None;
    wm.schedule_redraw();
}

/// X pixels per unit of a window's size here.
pub fn client_scale(wm: &Wm) -> f64 {
    let data = wm.xwayland.client.as_ref().and_then(|c| c.get_data::<XWaylandClientData>());
    data.map_or(1.0, |d| d.compositor_state.client_scale())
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

// ---- minimized ----

/// `WM_STATE`'s values (ICCCM 4.1.3.1).
const WITHDRAWN: u32 = 0;
const NORMAL: u32 = 1;
const ICONIC: u32 = 3;

/// The window asks to open minimized (`WM_HINTS`): the EA app beside its game.
pub fn opens_iconic(window: &Window) -> bool {
    use x11rb::properties::WmHintsState;
    window.x11_surface().and_then(|x| x.hints()).is_some_and(|h| matches!(h.initial_state, Some(WmHintsState::Iconic)))
}

/// An X window was minimized (by its own wish): it hears so.
pub fn iconified(wm: &mut Wm, window: &Window) {
    let (Some(x), Some(k)) = (window.x11_surface(), &wm.xw.keeper) else { return };
    let id = x.window_id();
    k.wm_state(id, ICONIC);
    if !wm.xw.iconic.contains(&id) {
        wm.xw.iconic.push(id);
    }
}

/// A window is shown again: a minimized X window takes its size back.
pub fn shown(wm: &mut Wm, window: &Window) {
    let Some(id) = window.x11_surface().map(|x| x.window_id()) else { return };
    let Some(i) = wm.xw.iconic.iter().position(|w| *w == id) else { return };
    wm.xw.iconic.swap_remove(i);
    if let Some(k) = &wm.xw.keeper {
        k.wm_state(id, NORMAL);
    }
}

// ---- Wine's own system tray ----

/// Wine finds no X system tray and shows its programs' icons in a bar of its own: an untitled window of its
/// `explorer.exe` that never takes the keyboard (`WS_EX_NOACTIVATE`).
fn wine_tray(exstyle: Option<u32>, cmdline: &[u8]) -> bool {
    const NOACTIVATE: u32 = 0x0800_0000;
    let program = cmdline.split(|b| *b == 0).next().unwrap_or_default().to_ascii_lowercase();
    let name = program.rsplit(|b| matches!(b, b'\\' | b'/')).next().unwrap_or_default();
    exstyle.is_some_and(|s| s & NOACTIVATE != 0) && name.starts_with(b"explorer.exe")
}

fn cmdline(pid: i32) -> Vec<u8> {
    std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default()
}

// ---- focus ----

/// The thread that moves the X focus on display `n`. It lives as long as the server and starts before the first window:
/// that would find the focus on nothing (`focus_thread`). Not counted among the clients that keep Xwayland (xwayland.rs).
pub fn start_focus(n: u32) -> Option<(mpsc::Sender<Focus>, Keeper)> {
    let keeper = Keeper::new(n).inspect_err(|e| eprintln!("luneo-wm: X focus on :{n}: {e}")).ok()?;
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(Focus::None);
    let rest = keeper.rest;
    std::thread::Builder::new().name("x-focus".into()).spawn(move || focus_thread(&format!(":{n}"), rest, rx)).ok()?;
    Some((tx, keeper))
}

/// Keeps the X focus from falling on nothing when the window that has it goes. The server then puts it on Smithay's frame
/// around that window, and on nothing once Smithay destroys the frame. Before Smithay handles any event it asks for its
/// window manager (`xwm_state`): there the focus is moved to our unseen window in time.
pub struct Keeper {
    conn: x11rb::rust_connection::RustConnection,
    rest: u32,
}

impl Keeper {
    fn new(n: u32) -> Result<Keeper, Box<dyn std::error::Error>> {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, InputFocus, WindowClass};
        let (conn, screen) = x11rb::rust_connection::RustConnection::connect(Some(&format!(":{n}")))?;
        let (root, rest) = (conn.setup().roots[screen].root, conn.generate_id()?);
        conn.create_window(0, rest, root, -1, -1, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new().override_redirect(1))?;
        conn.map_window(rest)?;
        conn.set_input_focus(InputFocus::NONE, rest, x11rb::CURRENT_TIME)?;
        conn.flush()?;
        Ok(Keeper { conn, rest })
    }

    /// `window` is about to be shown: it is heard when it goes.
    pub fn watch(&self, window: u32) {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt, EventMask};
        let _ = self.conn.change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY));
        let _ = self.conn.flush();
    }

    /// Writes `window`'s `WM_STATE`: Wine keeps a minimized program a small bar until this says normal, and shows a
    /// window it took away only again after this said withdrawn (Smithay never does).
    fn wm_state(&self, window: u32, state: u32) {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConnectionExt, PropMode};
        use x11rb::wrapper::ConnectionExt as _;
        let atom = self.conn.intern_atom(false, b"WM_STATE").ok().and_then(|c| c.reply().ok());
        let Some(atom) = atom.map(|r| r.atom) else { return };
        let _ = self.conn.change_property32(PropMode::REPLACE, window, atom, atom, &[state, 0]);
        let _ = self.conn.flush();
    }

    /// The Windows style bits Wine notes on its windows.
    fn wine_exstyle(&self, window: u32) -> Option<u32> {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
        let atom = self.conn.intern_atom(true, b"_WINE_HWND_EXSTYLE").ok()?.reply().ok()?.atom;
        if atom == x11rb::NONE {
            return None;
        }
        self.conn.get_property(false, window, atom, AtomEnum::CARDINAL, 0, 1).ok()?.reply().ok()?.value32()?.next()
    }

    /// Asks the server only when a window has gone.
    fn keep(&self) {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConnectionExt, InputFocus};
        use x11rb::wrapper::ConnectionExt as _;
        let mut gone = false;
        while let Ok(Some(e)) = self.conn.poll_for_event() {
            gone |= matches!(e, x11rb::protocol::Event::UnmapNotify(_));
        }
        if !gone {
            return;
        }
        let Some(f) = self.conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map(|r| r.focus) else { return };
        let redirect = u32::from(x11rb::protocol::xproto::EventMask::SUBSTRUCTURE_REDIRECT);
        // Only a frame is listened to that way (the root too, which is too late already: `focus_thread`).
        let frame = f > 1
            && f != self.rest
            && self.conn.get_window_attributes(f).ok().and_then(|c| c.reply().ok()).is_some_and(|a| u32::from(a.all_event_masks) & redirect != 0);
        if frame {
            let _ = self.conn.set_input_focus(InputFocus::NONE, self.rest, x11rb::CURRENT_TIME);
            let _ = self.conn.sync();
        }
    }
}

/// The person's keyboard moved: the X focus follows (an X window, or none).
pub fn focus_changed(wm: &mut Wm, focused: Option<&WlSurface>) {
    if wm.xw.display.is_none() {
        return;
    }
    let x = focused.and_then(|s| {
        wm.wins.iter().find_map(|w| w.window.x11_surface().filter(|x| x.wl_surface().as_ref() == Some(s)).cloned())
    });
    let id = x.as_ref().map(|x| x.window_id());
    if id == wm.xw.focused_x {
        return;
    }
    wm.xw.focused_x = id;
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

/// The focus threads' own windows (`focus_thread`): they hear when luneo-wm was told of a new place.
struct Rest {
    display: String,
    window: u32,
    moved: mpsc::Sender<()>,
}

static RESTS: std::sync::Mutex<Vec<Rest>> = std::sync::Mutex::new(Vec::new());

/// Takes a thread's window off that list when the thread ends.
struct Unlist(String, u32);

impl Drop for Unlist {
    fn drop(&mut self) {
        RESTS.lock().unwrap().retain(|r| r.display != self.0 || r.window != self.1);
    }
}

/// An override-redirect window on display `n` got a place.
fn rest_moved(n: Option<u32>, x: &X11Surface) {
    let Some(display) = n.map(|n| format!(":{n}")) else { return };
    if let Some(r) = RESTS.lock().unwrap().iter().find(|r| r.window == x.window_id() && r.display == display) {
        let _ = r.moved.send(());
    }
}

/// Two things keep Wine (Proton 11) from giving its window's focus away again:
/// - `_NET_ACTIVE_WINDOW` names the focused window before that hears of its focus.
/// - The X focus never rests on nothing or on the root window, but on a window of ours nobody sees. Smithay writes
///   the root window into `_NET_ACTIVE_WINDOW` at every focus event of the root, and those come only from there.
fn focus_thread(display: &str, rest: u32, rx: mpsc::Receiver<Focus>) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt, EventMask, InputFocus, PropMode};
    use x11rb::wrapper::ConnectionExt as _;
    let Ok((conn, screen)) = x11rb::rust_connection::RustConnection::connect(Some(display)) else {
        eprintln!("luneo-wm: X focus connection to {display} failed");
        return;
    };
    let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).ok().and_then(|c| c.reply().ok()).map(|r| r.atom);
    let (Some(protocols), Some(take), Some(active)) = (atom("WM_PROTOCOLS"), atom("WM_TAKE_FOCUS"), atom("_NET_ACTIVE_WINDOW")) else { return };
    let root = conn.setup().roots[screen].root;
    let (tx, heard) = mpsc::channel();
    RESTS.lock().unwrap().push(Rest { display: display.into(), window: rest, moved: tx });
    let _gone = Unlist(display.into(), rest);
    let focus = || conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map_or(x11rb::NONE, |r| r.focus);
    // The focus is on nothing or on the root (at the start, or its window went).
    let astray = || {
        let f = focus();
        // 1: PointerRoot.
        f == x11rb::NONE || f == 1 || f == root
    };
    // Smithay's wrong notes until now are written after this: our window changes its place, and events come in order, so
    // once luneo-wm has heard of the new place it has dealt with the focus events before it.
    let mut place = -1;
    let mut settle = || {
        while heard.try_recv().is_ok() {}
        place = if place == -1 { -2 } else { -1 };
        let _ = conn.configure_window(rest, &ConfigureWindowAux::new().x(place));
        let _ = conn.flush();
        let _ = heard.recv_timeout(std::time::Duration::from_secs(1));
        // The server reads that note before what comes now.
        let _ = conn.sync();
        let _ = conn.sync();
    };
    let name = |w: u32| _ = conn.change_property32(PropMode::REPLACE, root, active, AtomEnum::WINDOW, &[w]);
    let noted = || conn.get_property(false, root, active, AtomEnum::WINDOW, 0, 1).ok()?.reply().ok()?.value32()?.next();
    let ask = |w: u32| {
        let ev = ClientMessageEvent::new(32, w, protocols, [take, x11rb::CURRENT_TIME, 0, 0, 0]);
        let _ = conn.send_event(false, w, EventMask::NO_EVENT, ev);
        let _ = conn.flush();
    };
    // Wine doesn't listen while its window is being shown ("Ignoring … during WM_STATE change"): a window asked to take
    // the focus is looked after for 0.6 s: asked again while it doesn't have it (another window of the program may take it
    // back, too), and once in any case (Wine may have dropped it inside meanwhile). Not when the focus is on a menu: the
    // program put it there. (window, how often)
    let mut asked: Option<(u32, u32)> = None;
    let menu = |f: u32| f > 1 && f != rest && conn.get_window_attributes(f).ok().and_then(|c| c.reply().ok()).is_some_and(|a| a.override_redirect);
    loop {
        let mut msg = match asked {
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => return,
            },
            Some((w, n)) => match rx.recv_timeout(std::time::Duration::from_millis(40 << n)) {
                Ok(m) => m,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let f = focus();
                    if (f != w || n == 1) && !menu(f) {
                        ask(w);
                    }
                    asked = (n < 3).then_some((w, n + 1));
                    continue;
                }
                Err(_) => return,
            },
        };
        // Only the newest matters (a check says nothing new).
        while let Ok(m) = rx.try_recv() {
            if !matches!(m, Focus::Check(..)) {
                msg = m;
            }
        }
        let lost = astray();
        if xdebug() {
            let what = match &msg {
                Focus::Window(w, _) => format!("to {w:#x}"),
                Focus::Check(w, _) => format!("still at {w:#x}?"),
                Focus::None => "to none".into(),
            };
            let t = smithay::utils::Clock::<smithay::utils::Monotonic>::new().now();
            eprintln!("luneo-wm: X focus {what}, was astray: {lost}, at {}", std::time::Duration::from(t).as_millis() % 1_000_000);
        }
        if lost {
            let _ = conn.set_input_focus(InputFocus::NONE, rest, x11rb::CURRENT_TIME);
        }
        // Always: the program may have taken the focus from the root itself just now.
        settle();
        match msg {
            Focus::Window(w, input) | Focus::Check(w, input) => {
                let takes = conn
                    .get_property(false, w, protocols, AtomEnum::ATOM, 0, 32)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|r| r.value32().is_some_and(|mut v| v.any(|a| a == take)));
                let wrong = noted() != Some(w);
                name(w);
                if matches!(msg, Focus::Check(..)) && !lost && !wrong {
                    continue;
                }
                if input {
                    let _ = conn.set_input_focus(InputFocus::NONE, w, x11rb::CURRENT_TIME);
                }
                asked = None;
                if takes {
                    ask(w);
                    asked = Some((w, 0));
                }
            }
            Focus::None => {
                asked = None;
                name(x11rb::NONE);
                let _ = conn.set_input_focus(InputFocus::NONE, rest, x11rb::CURRENT_TIME);
            }
        }
        if conn.flush().is_err() {
            return;
        }
    }
}

/// An X window went: when it had the X focus, the focused window gets it back.
fn focus_check(wm: &Wm) {
    let (Some(tx), Some(id)) = (&wm.xw.focus, wm.xw.focused_x) else { return };
    let x = wm.wins.iter().find_map(|w| w.window.x11_surface().filter(|x| x.window_id() == id));
    if let Some(x) = x {
        let _ = tx.send(Focus::Check(id, x.hints().and_then(|h| h.input).unwrap_or(true)));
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

/// Both are of one program: by process, or by name (Wine: a game's helpers have its class).
fn same_program(a: &X11Surface, b: &X11Surface) -> bool {
    (a.pid().is_some() && a.pid() == b.pid()) || (!a.class().is_empty() && a.class() == b.class())
}

/// The override-redirect windows of the fullscreen window `fs` on its output, front to back, with where their surface
/// trees lie: a game's own menus and messages show over it (Steam's and others' don't).
pub fn ors_over(wm: &Wm, fs: &Window) -> Vec<(Window, Point<i32, Logical>)> {
    let Some(f) = fs.x11_surface() else { return Vec::new() };
    if wm.xw.ors.is_empty() {
        return Vec::new();
    }
    let view = wm.output.as_ref().and_then(|o| wm.space.output_geometry(o)).unwrap_or_default();
    let over = |w: &&Window| {
        let Some(x) = w.x11_surface() else { return false };
        let size = x.geometry().size;
        size.w > 1
            && size.h > 1
            && (x.is_transient_for() == Some(f.window_id()) || same_program(x, f))
            && x.wl_surface().is_some_and(|s| {
                smithay::backend::renderer::utils::with_renderer_surface_state(&s, |s| s.buffer().is_some()).unwrap_or(false)
            })
            && wm.space.element_bbox(w).is_some_and(|b| b.overlaps(view))
    };
    let shown = wm.space.elements().rev().filter(|e| wm.xw.ors.contains(e)).filter(over);
    shown.filter_map(|w| Some((w.clone(), wm.space.element_location(w)? - w.geometry().loc))).collect()
}

/// `d` belongs above the fullscreen window `fs`: its dialog, or one its program opened later without saying whose it is
/// (Windows messages). A launcher that was there before stays below.
pub fn dialog_of(d: &crate::world::Win, fs: &crate::world::Win) -> bool {
    if !d.floating || d.fullscreen || !d.placed || d.hidden || d.id == fs.id {
        return false;
    }
    if d.parent == Some(fs.id) {
        return true;
    }
    let (Some(x), Some(f)) = (d.window.x11_surface(), fs.window.x11_surface()) else { return false };
    d.id > fs.id && x.geometry().size.w > 1 && same_program(x, f)
}

/// A click on an override-redirect window. The keyboard stays with its program's window (the program itself moves the X
/// focus among its own); it goes there when another program had it.
pub fn clicked_or(wm: &mut Wm, window: &Window, serial: smithay::utils::Serial) -> bool {
    let Some(x) = window.x11_surface().filter(|_| wm.xw.ors.contains(window)) else { return false };
    let focused = wm.focused.and_then(|f| wm.win(f)).and_then(|w| w.window.x11_surface());
    if !wm.keyboard_on_layer() && focused.is_some_and(|f| same_program(x, f)) {
        return true;
    }
    let of = |w: &&crate::world::Win| w.placed && !w.hidden && w.window.x11_surface().is_some_and(|o| x.is_transient_for() == Some(o.window_id()));
    let kin = |w: &&crate::world::Win| w.placed && !w.hidden && w.window.x11_surface().is_some_and(|o| same_program(x, o));
    let owner = wm.wins.iter().find(of).or_else(|| wm.wins.iter().rev().find(kin)).map(|w| w.window.clone());
    if let Some(o) = owner {
        wm.focus_window(Some(o), serial);
    }
    true
}

fn win_of(wm: &Wm, x: &X11Surface) -> Option<u32> {
    wm.wins.iter().find(|w| w.window.x11_surface() == Some(x)).map(|w| w.id)
}

fn forget(wm: &mut Wm, x: &X11Surface) {
    wm.xw.iconic.retain(|w| *w != x.window_id());
    if let Some(pos) = wm.wins.iter().position(|w| w.window.x11_surface() == Some(x)) {
        wm.remove_window(pos);
    }
    if let Some(i) = wm.xw.ors.iter().position(|w| w.x11_surface() == Some(x)) {
        let w = wm.xw.ors.remove(i);
        wm.space.unmap_elem(&w);
        wm.schedule_redraw();
        focus_check(wm);
    }
    // The last X window went: the X focus rests, Xwayland may end (xwayland.rs).
    if wm.wins.iter().all(|w| w.window.x11_surface().is_none()) {
        wm.xw.focused_x = None;
        if let Some(tx) = &wm.xw.focus {
            let _ = tx.send(Focus::None);
        }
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
        let vout = crate::xwayland::vout_of(self, xwm);
        let keeper = if vout.is_some() { crate::xwayland::inst_ref(self, &vout).and_then(|x| x.keeper.as_ref()) } else { self.xw.keeper.as_ref() };
        keeper.inspect(|k| k.keep());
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
        let pid = window.get_client_pid().ok().or_else(|| window.pid()).map_or(0, |p| p as i32);
        // Never shown: a bar with nothing but the icons of programs that run beside a game (the EA app).
        if window.title().is_empty() && self.xw.keeper.as_ref().is_some_and(|k| wine_tray(k.wine_exstyle(window.window_id()), &cmdline(pid))) {
            return;
        }
        self.xw.keeper.iter().for_each(|k| k.watch(window.window_id()));
        if let Err(e) = window.set_mapped(true) {
            eprintln!("luneo-wm: X window {}: map: {e}", window.window_id());
            return;
        }
        if win_of(self, &window).is_some() {
            return;
        }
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
            self.xw.keeper.iter().for_each(|k| k.wm_state(window.window_id(), WITHDRAWN));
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
            self.fills_monitor(id);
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
        // One that keeps its own size in its place chose another one (a game's resolution).
        if win.own.is_some() && !win.fullscreen && (w.is_some() || h.is_some()) && want.size != g.size && want.size.w > 1 && want.size.h > 1 {
            if let Some(win) = self.wins.iter_mut().find(|w| w.id == id) {
                win.own = Some((want.size.w, want.size.h));
            }
            self.relayout();
            self.schedule_redraw();
        }
        // Its place stays: a synthetic configure says so.
        let _ = window.configure(None);
    }

    fn configure_notify(&mut self, xwm: XwmId, window: X11Surface, _geometry: Rectangle<i32, Logical>, _above: Option<u32>) {
        if window.is_override_redirect() {
            let vout = crate::xwayland::vout_of(self, xwm);
            rest_moved(if vout.is_some() { crate::xwayland::inst_ref(self, &vout).and_then(|x| x.n) } else { self.xw.display }, &window);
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
            self.wish_maximized(id);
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
            // Wine says it again after luneo-wm made it so: that changes nothing.
            if self.win(id).is_some_and(|w| !w.fullscreen) {
                self.set_fullscreen(id, 1);
                self.fills_monitor(id);
            }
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
        if let Some(w) = self.win(id).filter(|w| w.hidden).map(|w| w.window.clone()) {
            iconified(self, &w);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_wines_tray_bar_is_left_out() {
        let explorer = b"C:\\windows\\system32\\explorer.exe\0/desktop\0";
        let bar = Some(0x0800_0100);
        assert!(wine_tray(bar, explorer));
        assert!(!wine_tray(Some(0x100), explorer), "a file window or a desktop of Wine");
        assert!(!wine_tray(bar, b"S:\\game\\TS4_x64.exe\0"));
        assert!(!wine_tray(None, explorer));
        assert!(!wine_tray(bar, b""));
    }
}
