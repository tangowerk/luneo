//! xdg-activation tokens for what luneod starts on luneo-wm (B-07): a launch from the palette, a
//! bind or the MCP's app:exec passes `XDG_ACTIVATION_TOKEN` to the child, a notification click
//! sends `ActivationToken` before `ActionInvoked`, so the new or raised window gets the focus.
//! luneo-wm accepts luneod's tokens without an input serial (crates/wm activation.rs: valid for
//! 20 s, used once). Hyprland is left as it was (no tokens).
//!
//! The token comes over a short connection of its own, made and closed per token: the main
//! connection's queue is driven by the event loop and can't be waited on here, and a connection
//! kept open would collect registry events nobody reads. luneo-wm's privileged check goes by the
//! process, so this connection counts as luneod's too. Waiting is bounded (`WAIT`); a launch
//! without a token still starts, its window just may not get the focus.

use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_callback, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};

use crate::app::App;

/// The longest a token may take (luneo-wm answers within a millisecond; this only guards a hung
/// compositor).
const WAIT: Duration = Duration::from_millis(300);

/// A token for a window luneod is about to start or raise; None off luneo-wm or on failure.
pub fn token(app: &App) -> Option<String> {
    if !crate::wmc::on(app) {
        return None;
    }
    match request() {
        Ok(t) => Some(t),
        Err(e) => {
            eprintln!("luneod: activation token: {e}");
            None
        }
    }
}

/// The child's environment for a launch: `XDG_ACTIVATION_TOKEN` when there is a token.
pub fn launch_env(app: &App) -> Vec<(&'static str, String)> {
    token(app).map(|t| vec![("XDG_ACTIVATION_TOKEN", t)]).unwrap_or_default()
}

#[derive(Default)]
struct St {
    activation: Option<(u32, u32)>,
    synced: bool,
    token: Option<String>,
}

fn request() -> Result<String, String> {
    let conn = connect()?;
    let mut q: EventQueue<St> = conn.new_event_queue();
    let qh = q.handle();
    let mut st = St::default();
    let until = Instant::now() + WAIT;
    let registry = conn.display().get_registry(&qh, ());
    conn.display().sync(&qh, ());
    wait(&conn, &mut q, &mut st, until, |s| s.synced)?;
    let (name, version) = st.activation.ok_or("no xdg_activation_v1")?;
    let act: xdg_activation_v1::XdgActivationV1 = registry.bind(name, version.min(1), &qh, ());
    let tok = act.get_activation_token(&qh, ());
    tok.commit();
    let r = wait(&conn, &mut q, &mut st, until, |s| s.token.is_some());
    tok.destroy();
    act.destroy();
    let _ = conn.flush();
    r?;
    st.token.take().ok_or_else(|| "no token".into())
}

/// The display luneod runs on (its own socket, never WAYLAND_SOCKET: that fd is the main
/// connection's).
pub(crate) fn connect() -> Result<Connection, String> {
    let display = std::env::var_os("WAYLAND_DISPLAY").ok_or("no WAYLAND_DISPLAY")?;
    let path = std::path::PathBuf::from(&display);
    let path = if path.is_absolute() {
        path
    } else {
        std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("no XDG_RUNTIME_DIR")?).join(path)
    };
    let stream = std::os::unix::net::UnixStream::connect(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Connection::from_socket(stream).map_err(|e| e.to_string())
}

/// Dispatches until `done` or `until` passes.
pub(crate) fn wait<S>(conn: &Connection, q: &mut EventQueue<S>, st: &mut S, until: Instant, done: impl Fn(&S) -> bool) -> Result<(), String> {
    loop {
        q.dispatch_pending(st).map_err(|e| e.to_string())?;
        if done(st) {
            return Ok(());
        }
        q.flush().map_err(|e| e.to_string())?;
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("timed out".into());
        }
        let Some(guard) = q.prepare_read() else { continue };
        let mut fds = [libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&conn.backend().poll_fd()), events: libc::POLLIN, revents: 0 }];
        // SAFETY: one valid pollfd for the duration of the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 1, left.as_millis().max(1) as i32) };
        if n > 0 {
            guard.read().map_err(|e| e.to_string())?;
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for St {
    fn event(st: &mut Self, _: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = ev
            && interface == "xdg_activation_v1"
        {
            st.activation = Some((name, version));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for St {
    fn event(st: &mut Self, _: &wl_callback::WlCallback, ev: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = ev {
            st.synced = true;
        }
    }
}

impl Dispatch<xdg_activation_v1::XdgActivationV1, ()> for St {
    fn event(_: &mut Self, _: &xdg_activation_v1::XdgActivationV1, _: xdg_activation_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for St {
    fn event(st: &mut Self, _: &xdg_activation_token_v1::XdgActivationTokenV1, ev: xdg_activation_token_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_activation_token_v1::Event::Done { token } = ev {
            st.token = Some(token);
        }
    }
}
