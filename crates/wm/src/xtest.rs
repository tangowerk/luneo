//! X windows of a virtual output's own X server (B-211 step 4; the display and its Xwayland:
//! xwayland.rs). Simpler than the person's (xwm.rs): every window there fills the output (vout.rs
//! `claim_x`) and stays put whatever it asks; menus and tooltips (override-redirect windows) are
//! drawn and hit at their place in X's root window, relative to the output's place there; the X
//! focus follows the output's test keyboard; nothing is shared with the person's clipboard.

use std::sync::mpsc;

use smithay::desktop::{Window, WindowSurfaceType};
use smithay::input::Seat;
use smithay::reexports::wayland_server::Client;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::xwayland::{X11Surface, X11Wm, XWaylandClientData};

use crate::state::Wm;

fn key(name: &str) -> crate::xwayland::Key {
    Some(name.to_string())
}

/// Its Xwayland was started: X apps there see real pixels at the output's scale.
pub fn started(wm: &mut Wm, name: &str, client: &Client) {
    let Some(output) = crate::vout::by_name(wm, name) else { return };
    let scale = output.current_scale().fractional_scale().max(1.0);
    if let Some(data) = client.get_data::<XWaylandClientData>() {
        data.compositor_state.set_client_scale(scale);
    }
}

/// Its Xwayland is up: our window manager starts on its X connection.
pub fn ready(wm: &mut Wm, name: &str, sock: std::os::unix::net::UnixStream, client: Client, n: u32) {
    let xwm = match X11Wm::start_wm(wm.handle.clone(), sock, client) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("luneo-wm: X window manager of {name}: {e}");
            return;
        }
    };
    let Some(x) = crate::xwayland::inst(wm, &key(name)) else { return };
    x.xwm = Some(xwm);
    x.focused_x = None;
    eprintln!("luneo-wm: Xwayland of virtual output {name} ready on :{n}");
}

/// Its X server went: its windows with it.
pub fn gone(wm: &mut Wm, name: &str) {
    let xs: Vec<X11Surface> = crate::vout::by_name(wm, name)
        .and_then(|o| wm.vouts.outs.iter().find(|v| v.output == o))
        .map(|v| v.windows.iter().filter_map(|w| w.x11_surface().cloned()).collect())
        .unwrap_or_default();
    for x in xs {
        crate::vout::x_closed(wm, &x);
    }
    // Windows that never got to the output yet.
    let ours = |wm: &Wm, x: &X11Surface| {
        x.xwm_id().and_then(|id| crate::xwayland::vout_of(wm, id)).as_deref() == Some(name)
    };
    while let Some(pos) = wm.wins.iter().position(|w| w.window.x11_surface().is_some_and(|x| ours(wm, x))) {
        wm.remove_window(pos);
    }
    if let Some(x) = crate::xwayland::inst(wm, &key(name)) {
        x.ors.clear();
        x.focus = None;
        x.focused_x = None;
    }
}

/// Whether its X server shows windows.
pub fn has_windows(wm: &Wm, name: &str) -> bool {
    wm.vouts.outs.iter().any(|v| v.output.name() == name && v.windows.iter().any(|w| w.x11_surface().is_some()))
}

/// A window there wants to be shown: it becomes a window (at its first buffer it goes to the
/// output, vout::claim).
pub fn map(wm: &mut Wm, name: &str, window: X11Surface) {
    if let Err(e) = window.set_mapped(true) {
        eprintln!("luneo-wm: X window {} of {name}: map: {e}", window.window_id());
        return;
    }
    if wm.wins.iter().any(|w| w.window.x11_surface() == Some(&window))
        || wm.vouts.outs.iter().any(|v| v.windows.iter().any(|w| w.x11_surface() == Some(&window)))
    {
        return;
    }
    let pid = window.get_client_pid().ok().or_else(|| window.pid()).map_or(0, |p| p as i32);
    let client_pid = crate::xwayland::inst_ref(wm, &key(name))
        .and_then(|x| x.client.as_ref())
        .and_then(|c| c.get_credentials(&wm.dh).ok())
        .map_or(0, |c| c.pid);
    if crate::xwm::xdebug() {
        eprintln!("luneo-wm: X window {} of {name} (pid {pid}) maps", window.window_id());
    }
    wm.add_window(Window::new_x11_window(window), pid, client_pid);
    crate::xwayland::idle(wm, &key(name), false);
}

/// A menu or tooltip there.
pub fn map_or(wm: &mut Wm, name: &str, window: X11Surface) {
    let Some(x) = crate::xwayland::inst(wm, &key(name)) else { return };
    if !x.ors.iter().any(|w| w.x11_surface() == Some(&window)) {
        x.ors.push(Window::new_x11_window(window));
    }
}

/// Its menus and tooltips, back to front.
pub fn ors(wm: &Wm, name: &str) -> Vec<Window> {
    crate::xwayland::inst_ref(wm, &key(name)).map(|x| x.ors.clone()).unwrap_or_default()
}

/// The menu or tooltip surface under `p` (output-local logical px) and its origin there.
pub fn or_under(
    wm: &Wm,
    name: &str,
    origin: Point<i32, Logical>,
    p: Point<f64, Logical>,
) -> Option<(WlSurface, Point<f64, Logical>)> {
    let x = crate::xwayland::inst_ref(wm, &key(name))?;
    x.ors.iter().rev().find_map(|w| {
        let loc = w.x11_surface()?.geometry().loc - origin;
        let (s, at) = w.surface_under(p - loc.to_f64(), WindowSurfaceType::ALL)?;
        Some((s, (at + loc).to_f64()))
    })
}

/// A window there went (unmapped, or destroyed).
pub fn forget(wm: &mut Wm, name: &str, window: &X11Surface, destroyed: bool) {
    if !window.is_override_redirect() && !destroyed {
        let _ = window.set_mapped(false);
    }
    crate::vout::x_closed(wm, window);
    if let Some(pos) = wm.wins.iter().position(|w| w.window.x11_surface() == Some(window)) {
        wm.remove_window(pos);
    }
    if let Some(x) = crate::xwayland::inst(wm, &key(name)) {
        x.ors.retain(|w| w.x11_surface() != Some(window));
    }
    if !has_windows(wm, name) {
        if let Some(x) = crate::xwayland::inst(wm, &key(name)) {
            x.focus = None;
            x.focused_x = None;
        }
        crate::xwayland::idle(wm, &key(name), true);
    }
}

/// A window there asks for a place: before it is on the output as asked, then it keeps filling
/// the output (a synthetic configure says so).
pub fn configure_request(
    wm: &mut Wm,
    window: &X11Surface,
    x: Option<i32>,
    y: Option<i32>,
    w: Option<u32>,
    h: Option<u32>,
) {
    if window.is_override_redirect() || crate::vout::x_keep(wm, window) {
        return;
    }
    let g = window.geometry();
    let want = smithay::utils::Rectangle::new(
        (x.unwrap_or(g.loc.x), y.unwrap_or(g.loc.y)).into(),
        (w.map_or(g.size.w, |v| v as i32), h.map_or(g.size.h, |v| v as i32)).into(),
    );
    let _ = window.configure(want);
}

/// A test seat's keyboard moved: when it is a virtual output's with an X server, the X focus
/// follows (an X window of it, or none).
pub fn focus_changed(wm: &mut Wm, seat: &Seat<Wm>, focused: Option<&WlSurface>) {
    let Some(v) = wm.vouts.outs.iter().find(|v| v.seat.as_ref() == Some(seat)) else { return };
    let name = v.output.name();
    let xwin = focused.and_then(|s| {
        v.windows.iter().find_map(|w| w.x11_surface().filter(|x| x.wl_surface().as_ref() == Some(s)).cloned())
    });
    let Some(x) = crate::xwayland::inst(wm, &key(&name)) else { return };
    let Some(n) = x.n.filter(|_| x.xwm.is_some()) else { return };
    let id = xwin.as_ref().map(|w| w.window_id());
    if id == x.focused_x {
        return;
    }
    x.focused_x = id;
    if x.focus.is_none() {
        if xwin.is_none() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let display = format!(":{n}");
        let thread = std::thread::Builder::new().name("x-focus-test".into());
        let _ = thread.spawn(move || crate::xwm::focus_thread(&display, rx));
        x.focus = Some(tx);
    }
    let Some(tx) = &x.focus else { return };
    let msg = match &xwin {
        Some(w) => crate::xwm::Focus::Window(w.window_id(), w.hints().and_then(|h| h.input).unwrap_or(true)),
        None => crate::xwm::Focus::None,
    };
    let _ = tx.send(msg);
    if let (Some(w), Some(xwm)) = (&xwin, x.xwm.as_mut()) {
        let _ = xwm.raise_window(w);
    }
}
