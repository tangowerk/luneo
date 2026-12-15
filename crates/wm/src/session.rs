//! luneo-wm as the session (W5, `--session`): it tells systemd and D-Bus its Wayland display,
//! then reports ready (Type=notify), so graphical-session.target and luneod start inside it.
//! `contrib/session/` holds the units and the start script.

use std::os::unix::net::UnixDatagram;
use std::process::Command;

/// Variables services started after us need to reach luneo-wm.
const VARS: &[&str] = &["WAYLAND_DISPLAY", "DISPLAY", "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "LUNEO_WM"];

/// Sets the session's variables in our own environment (inherited by `--exec` children and
/// imported by `export`). Must run before the backend starts: EGL/Mesa start threads that may
/// read the environment, and set_var next to a getenv in another thread is undefined behaviour.
pub fn set_env(socket: &str, x_display: Option<&str>) {
    // SAFETY: called once in `run` before any thread exists (no backend, no EGL yet).
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", socket);
        std::env::set_var("XDG_CURRENT_DESKTOP", "luneo");
        std::env::set_var("XDG_SESSION_TYPE", "wayland");
        std::env::set_var("LUNEO_WM", "1");
        // Nothing of a host session may leak into ours.
        std::env::remove_var("DISPLAY");
        // Ours (W6, xwayland.rs), when there is one.
        if let Some(d) = x_display {
            std::env::set_var("DISPLAY", d);
        }
        std::env::remove_var("HYPRLAND_INSTANCE_SIGNATURE");
    }
}

/// Puts the display into the systemd user manager's and D-Bus activation environment (child
/// processes only: our own environment was set by `set_env`).
pub fn export() {
    run("systemctl", &[&["--user", "import-environment"], VARS].concat());
    run("dbus-update-activation-environment", &[&["--systemd"], VARS].concat());
}

/// Removes our variables again when the session ends (a later session of another compositor must not see a
/// dead display).
pub fn unexport() {
    run("systemctl", &[&["--user", "unset-environment"], VARS].concat());
}

fn run(cmd: &str, args: &[&str]) {
    match Command::new(cmd).args(args).status() {
        Ok(s) if s.success() => {}
        Ok(s) => eprintln!("luneo-wm: {cmd} {}: {s}", args.join(" ")),
        Err(e) => eprintln!("luneo-wm: {cmd}: {e}"),
    }
}

/// sd_notify(READY=1) when systemd started us as Type=notify.
pub fn notify_ready() {
    notify("READY=1");
}

pub fn notify(msg: &str) {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let Ok(sock) = UnixDatagram::unbound() else { return };
    let bytes = path.as_encoded_bytes();
    let res = if let Some(name) = bytes.strip_prefix(b"@") {
        // Abstract socket.
        use std::os::linux::net::SocketAddrExt;
        std::os::unix::net::SocketAddr::from_abstract_name(name).and_then(|a| sock.send_to_addr(msg.as_bytes(), &a))
    } else {
        sock.send_to(msg.as_bytes(), &path)
    };
    if let Err(e) = res {
        eprintln!("luneo-wm: sd_notify: {e}");
    }
}
