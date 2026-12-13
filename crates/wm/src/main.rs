//! luneo-wm: luneo's own Wayland compositor (Smithay). W1: nested in a window of the host
//! compositor, one output, windows side by side; luneod runs inside it as a client.

mod backend;
mod grab;
mod camera;
mod input;
mod isles;
mod map;
mod msg;
mod places;
mod proto;
mod state;
mod vptr;
mod world;

use std::io::Write;
use std::time::Duration;

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;

use state::Wm;

const USAGE: &str = "usage: luneo-wm [--socket NAME] [--exec CMD]…
       luneo-wm msg …   talk to a running luneo-wm (luneo-wm msg help)

  --socket NAME   Wayland socket name (default: the first free wayland-N)
  --exec CMD      start CMD (sh -c) inside luneo-wm once it listens; repeatable

Inside: Ctrl+Alt+Enter opens a terminal ($LUNEO_WM_TERMINAL, default kitty).";

fn main() {
    let mut socket_name = None;
    let mut execs = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--socket" => socket_name = args.next(),
            "--exec" => execs.extend(args.next()),
            "msg" => std::process::exit(msg::main(args.collect())),
            "--version" | "-V" => {
                println!("luneo-wm {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(if a == "--help" || a == "-h" { 0 } else { 2 });
            }
        }
    }
    if let Err(e) = run(socket_name, execs) {
        eprintln!("luneo-wm: {e}");
        std::process::exit(1);
    }
}

fn run(socket_name: Option<String>, execs: Vec<String>) -> Result<(), String> {
    let mut event_loop: EventLoop<'static, Wm> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let display: Display<Wm> = Display::new().map_err(|e| e.to_string())?;
    let dh = display.handle();

    let source = match &socket_name {
        Some(name) => ListeningSocketSource::with_name(name),
        None => ListeningSocketSource::new_auto(),
    }
    .map_err(|e| format!("socket: {e}"))?;
    let socket = source.socket_name().to_string_lossy().into_owned();
    let handle = event_loop.handle();
    handle
        .insert_source(source, |stream, _, wm| state::insert_client(&mut wm.dh, stream))
        .map_err(|e| e.to_string())?;
    handle
        .insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, wm| {
            // SAFETY: the display is not dropped while the source lives.
            unsafe { display.get_mut().dispatch_clients(wm).expect("dispatch clients") };
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.to_string())?;

    vptr::init(&dh);
    let mut wm = Wm::new(dh, handle, event_loop.get_signal(), socket.clone());
    backend::init(&mut wm, &mut event_loop)?;

    // The socket name on stdout, for scripts that start luneo-wm and talk to it.
    println!("WAYLAND_DISPLAY={socket}");
    let _ = std::io::stdout().flush();
    for line in &execs {
        state::spawn(&socket, line);
    }
    wm.schedule_redraw();

    event_loop
        .run(None::<Duration>, &mut wm, |wm| {
            let _ = wm.dh.flush_clients();
        })
        .map_err(|e| e.to_string())
}
