//! luneod: the luneo daemon (all surfaces, IPC, actions, Hyprland/PipeWire/udev sources).

fn main() {
    if std::env::args().nth(1).is_some_and(|a| a == "--version" || a == "-V") {
        println!("luneod {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // Outside Hyprland (e.g. the unit enabled in a Plasma session, B-132) there is nothing to do:
    // end cleanly instead of failing five times in a row.
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    if sig.is_empty() || !std::path::Path::new(&runtime).join("hypr").join(&sig).is_dir() {
        eprintln!("luneod: not inside a Hyprland session (luneo runs on Hyprland only); nothing to do");
        return;
    }
    if let Err(e) = luneod::daemon::run() {
        eprintln!("luneod: {e}");
        std::process::exit(1);
    }
}
