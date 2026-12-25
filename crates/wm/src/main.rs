//! luneo-wm: luneo's own Wayland compositor (Smithay). Nested in a window of the host
//! compositor (winit, development and the wm guest) or as the session on a TTY (DRM/KMS, W5);
//! luneod runs inside it as a client.

mod gfx;
mod touch;
mod focusfx;
mod shadow;
mod squeeze;
mod blur;
mod activation;
mod audit;
mod backend;
mod cursor;
mod grab;
mod headers;
mod divider;
mod headless;
mod rescue;
mod latency;
mod camera;
mod ctm;
mod edid;
mod foreign;
mod games;
mod idle;
mod lock;
mod look;
mod power;
mod present;
mod priority;
mod xwayland;
mod xtest;
mod xwm;
mod capture;
mod claims;
mod clipctl;
mod config;
mod input;
mod inputdev;
mod constraints;
mod keycap;
mod layers;
mod mirror;
mod live;
mod msg;
mod msglayer;
mod msgseats;
mod outputs;
mod privileged;
mod proto;
mod pseudofs;
mod rules;
mod scanfb;
mod screens;
mod session;
mod split;
mod stage;
mod state;
mod syncobj;
mod tear;
mod toplevels;
mod tseat;
mod udev;
mod vkbd;
mod vptr;
mod vout;
mod netout;
mod beam;
mod beam_sound;
mod world;
mod worldsurf;
mod zoom;

use std::io::Write;
use std::time::Duration;

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;

use state::Wm;

const USAGE: &str = "usage: luneo-wm [--socket NAME] [--exec CMD]… [--backend drm|winit|headless] [--session]
       luneo-wm msg …   talk to a running luneo-wm (luneo-wm msg help)

  --socket NAME   Wayland socket name (default: the first free wayland-N)
  --exec CMD      start CMD (sh -c) inside luneo-wm once it listens; repeatable
  --backend B     drm: the session on a TTY (libseat, KMS, libinput); winit: nested in a
                  window of the running compositor. Default: winit inside a graphical
                  session (WAYLAND_DISPLAY or DISPLAY set), else drm. headless: an offscreen
                  output nobody sees, no input devices (CI, scripted tests; LUNEO_WM_HEADLESS_SIZE)
  --session       run as the luneo session: export the display to systemd/D-Bus and report
                  ready to systemd (luneo-wm.service, contrib/session); implies --backend drm

Inside: Ctrl+Alt+Enter opens a terminal ($LUNEO_WM_TERMINAL, else the first installed one:
xdg-terminal-exec, foot, kitty, alacritty, …). As the session (drm), that terminal also opens by
itself with a note when no luneod is there 20 s after the start or after it left.";

/// Open files luneo-wm may hold. Every client buffer, pool, keymap and sync file is one; normal use
/// is ~150. At the limit fds that clients send are dropped and they die with a protocol error (a
/// leak hit the usual 1024 on 2026-12-21), so there is room, but not so much that a leak goes
/// unseen: luneod warns from 1024 on (wmfds.rs).
const NOFILE: libc::rlim_t = 4096;

fn raise_nofile() {
    // SAFETY: getrlimit/setrlimit with a valid struct.
    unsafe {
        let mut r: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) == 0 && r.rlim_cur < NOFILE {
            r.rlim_cur = NOFILE.min(r.rlim_max);
            libc::setrlimit(libc::RLIMIT_NOFILE, &r);
        }
    }
}

fn main() {
    // Started as `Xwayland` (xwayland.rs): runs the real one.
    xwayland::wrapper();
    raise_nofile();
    let mut socket_name = None;
    let mut execs = Vec::new();
    let mut drm = std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none();
    let mut headless = false;
    let mut session = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--socket" => socket_name = args.next(),
            "--exec" => execs.extend(args.next()),
            "--backend" => match args.next().as_deref() {
                Some("drm") => (drm, headless) = (true, false),
                Some("winit") => (drm, headless) = (false, false),
                Some("headless") => (drm, headless) = (false, true),
                _ => {
                    eprintln!("{USAGE}");
                    std::process::exit(2);
                }
            },
            "--session" => {
                session = true;
                (drm, headless) = (true, false);
            }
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
    privileged::set_nested(!drm);
    let res = run(socket_name, execs, drm, headless, session);
    xwayland::cleanup();
    if session {
        session::unexport();
    }
    if let Err(e) = res {
        eprintln!("luneo-wm: {e}");
        std::process::exit(1);
    }
}

fn run(socket_name: Option<String>, execs: Vec<String>, drm: bool, headless: bool, session: bool) -> Result<(), String> {
    let mut event_loop: EventLoop<'static, Wm> = EventLoop::try_new().map_err(|e| e.to_string())?;
    // SIGTERM/SIGINT/SIGHUP end the loop like Super+Shift+Escape: the X display's lock file and
    // socket go, the session's variables are unset (W6). Blocked here before any thread starts;
    // children get an empty mask again (state::unblock_signals).
    {
        use calloop::signals::{Signal, Signals};
        let signals = Signals::new(&[Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP]).map_err(|e| format!("signals: {e}"))?;
        event_loop
            .handle()
            .insert_source(signals, |ev, _, wm: &mut Wm| {
                eprintln!("luneo-wm: {:?}: quitting", ev.signal());
                wm.signal.stop();
            })
            .map_err(|e| format!("signals: {e}"))?;
    }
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
        .insert_source(source, |stream, _, wm| state::insert_client(wm, stream))
        .map_err(|e| e.to_string())?;
    handle
        .insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, wm| {
            // SAFETY: the display is not dropped while the source lives.
            if let Err(e) = unsafe { display.get_mut().dispatch_clients(wm) } {
                eprintln!("luneo-wm: dispatching clients: {e}");
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.to_string())?;

    vptr::init(&dh);
    // The X display is taken before the backend (set_env exports it).
    let mut xw = xwayland::Xwayland::default();
    let x_display = xwayland::reserve(&mut xw);
    capture::init(&dh);
    if session {
        // Before the backend: EGL/Mesa threads must not see set_var.
        session::set_env(&socket, x_display.as_deref());
    }
    let mut wm = Wm::new(dh, handle, event_loop.get_signal(), socket.clone());
    wm.load_places();
    wm.xwayland = xw;
    xwayland::watch(&mut wm);
    config::watch(&mut wm);
    clipctl::init(&mut wm);
    if drm {
        wm.rescue.session = true;
        rescue::arm(&mut wm);
        udev::init(&mut wm, &mut event_loop)?;
    } else {
        backend::init(&mut wm, &mut event_loop, headless)?;
    }

    // The socket name on stdout, for scripts that start luneo-wm and talk to it.
    // DISPLAY first: scripts wait for the WAYLAND_DISPLAY line.
    if let Some(d) = &x_display {
        println!("DISPLAY={d}");
    }
    println!("WAYLAND_DISPLAY={socket}");
    let _ = std::io::stdout().flush();
    if session {
        session::export();
    }
    session::notify_ready();
    for line in &execs {
        state::spawn(&socket, line);
    }
    beam::config_changed(&mut wm);
    wm.schedule_redraw();

    event_loop
        .run(None::<Duration>, &mut wm, |wm| {
            // Output enter/leave for windows that moved onto or off an output (W5: several).
            wm.space.refresh();
            idle::refresh(wm);
            toplevels::sync(wm);
            let _ = wm.dh.flush_clients();
        })
        .map_err(|e| e.to_string())
}
