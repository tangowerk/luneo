//! luneod: the luneo daemon (all surfaces, IPC, actions, Hyprland/PipeWire/udev sources).

fn main() {
    if std::env::args().nth(1).is_some_and(|a| a == "--version" || a == "-V") {
        println!("luneod {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if let Err(e) = luneod::daemon::run() {
        eprintln!("luneod: {e}");
        std::process::exit(1);
    }
}
