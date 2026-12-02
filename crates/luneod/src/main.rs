//! luneod entry point. The daemon (IPC, actions, Hyprland events, config) arrives in M3b;
//! until then `osd-demo` drives the OSD surface.

fn main() {
    eprintln!("luneod: the daemon arrives in M3b; try `osd-demo`");
    std::process::exit(1);
}
