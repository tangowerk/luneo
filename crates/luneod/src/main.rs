//! luneod: the luneo daemon (all surfaces, IPC, actions, Hyprland/PipeWire/udev sources).

fn main() {
    if let Err(e) = luneod::daemon::run() {
        eprintln!("luneod: {e}");
        std::process::exit(1);
    }
}
