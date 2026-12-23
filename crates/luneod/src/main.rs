//! luneod: the luneo daemon (all surfaces, IPC, actions, luneo-wm/PipeWire/udev sources).

fn main() {
    if std::env::args().nth(1).is_some_and(|a| a == "--version" || a == "-V") {
        println!("luneod {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // luneod runs only in the luneo session (luneo-wm sets LUNEO_WM in its clients). Elsewhere
    // (Hyprland, which luneo ran on until 0.2, or Plasma with the unit enabled, B-132) there is
    // nothing to do: end cleanly instead of failing five times in a row.
    if std::env::var_os("LUNEO_WM").is_none() {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            eprintln!("luneod: this is Hyprland; luneo runs in its own session now: log out and pick 'luneo' in the login manager");
        } else {
            eprintln!("luneod: not inside the luneo session (log in with 'luneo' picked in the login manager); nothing to do");
        }
        return;
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    // The compositor ended (logout) but the user manager restarts the unit with its old
    // environment: nothing to serve, end cleanly instead of failing until the start limit.
    if !wayland_answers(&runtime) {
        eprintln!("luneod: the Wayland compositor is gone (session ended); nothing to do");
        return;
    }
    if let Err(e) = luneod::daemon::run() {
        // The compositor went first (logout, `luneo restart-wm`): that is no failure.
        if !wayland_answers(&runtime) {
            eprintln!("luneod: the session ended ({e})");
            return;
        }
        eprintln!("luneod: {e}");
        std::process::exit(1);
    }
}

/// Whether `$WAYLAND_DISPLAY` (a name in the runtime dir, or a path) accepts a connection.
fn wayland_answers(runtime: &str) -> bool {
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    let path = std::path::Path::new(runtime).join(display);
    std::os::unix::net::UnixStream::connect(path).is_ok()
}
