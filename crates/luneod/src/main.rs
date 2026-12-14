//! luneod: the luneo daemon (all surfaces, IPC, actions, Hyprland/PipeWire/udev sources).

fn main() {
    if std::env::args().nth(1).is_some_and(|a| a == "--version" || a == "-V") {
        println!("luneod {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // Outside Hyprland (e.g. the unit enabled in a Plasma session, B-132) there is nothing to do:
    // end cleanly instead of failing five times in a row. luneo-wm (LUNEO_WM=1 in its clients)
    // is luneo's own compositor: Hyprland features stay off there.
    let in_wm = std::env::var_os("LUNEO_WM").is_some();
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    if !in_wm && (sig.is_empty() || !std::path::Path::new(&runtime).join("hypr").join(&sig).is_dir()) {
        eprintln!("luneod: not inside a Hyprland session (luneo runs on Hyprland only); nothing to do");
        return;
    }
    // The compositor ended (logout) but the user manager restarts the unit with its old
    // environment: nothing to serve, end cleanly instead of failing until the start limit.
    if !wayland_answers(&runtime) {
        eprintln!("luneod: the Wayland compositor is gone (session ended); nothing to do");
        return;
    }
    if let Err(e) = luneod::daemon::run() {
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
