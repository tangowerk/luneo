//! luneo-stream: luneo's Moonlight host (B-183), the service of the app "Network displays". Moonlight devices pair with a
//! PIN, list "Extend", "Mirror" and the installed games, and stream a network display (luneo-wm's NET-n, made by luneod)
//! or a mirrored monitor, with sound, keyboard and mouse going back.
//!
//! luneod starts it while the app is on, as its own child (luneo-wm lets only those capture the screen), and talks to it in
//! JSON lines (host.rs). Protocol: Sunshine-compatible GameStream.
//!
//! Options: `--state DIR` (identity and paired devices), `--name NAME` (shown on devices),
//! `--bind ADDR` (default every address; in a test guest 127.0.0.1), `--no-hevc`.

mod audio;
mod control;
mod games;
mod host;
mod http;
mod ident;
mod input;
mod net;
mod pad;
mod pair;
mod rs;
mod rtsp;
mod session;
mod sound;
mod video;

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;


fn main() {
    // Dies with luneod.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
    let mut state: Option<PathBuf> = None;
    let mut name = std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "luneo".into());
    // A guest never listens on the network.
    let guest = std::env::var_os("LUNEO_GUEST").is_some();
    let mut bind: IpAddr = if guest { "127.0.0.1" } else { "::" }.parse().unwrap();
    let mut hevc = true;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--state" => state = args.next().map(PathBuf::from),
            "--name" => name = args.next().unwrap_or(name),
            "--bind" => bind = args.next().and_then(|v| v.parse().ok()).unwrap_or(bind),
            "--no-hevc" => hevc = false,
            _ => {
                eprintln!("luneo-stream: unknown argument {a}");
                std::process::exit(2);
            }
        }
    }
    let state = state.unwrap_or_else(|| {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
        base.join("luneo/stream")
    });
    let ident = match ident::load(&state) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("luneo-stream: {e}");
            std::process::exit(1);
        }
    };
    let devices = ident::Devices::load(&state);
    let host = Arc::new(host::Host::new(name.clone(), ident, devices, hevc, sound::Sound::start(state.join("output-before"))));
    for r in [
        http::serve(host.clone(), bind),
        rtsp::serve(host.clone(), bind),
        control::serve(host.clone(), bind),
        session::serve_video(bind),
        session::serve_audio(bind),
    ] {
        if let Err(e) = r {
            host.failed(&e);
            eprintln!("luneo-stream: {e}");
            std::process::exit(1);
        }
    }
    net::on_change({
        let host = host.clone();
        move || host.publish()
    });
    host.publish();
    let mdns = (!guest).then(|| net::announce(&name)).flatten();
    end_on_sigterm(host.clone());
    // The first time every game's picture is converted.
    let h = host.clone();
    let _ = std::thread::Builder::new().name("games".into()).spawn(move || h.load_games());
    host.read_commands();
    end(&host, mdns);
}

/// The devices' sound outputs go and the user's own is the default again.
fn end(host: &host::Host, mdns: Option<std::process::Child>) -> ! {
    host.sound.end();
    if let Some(mut c) = mdns {
        let _ = c.kill();
    }
    std::process::exit(0);
}

/// luneod ends the host with SIGTERM. Not blocked but handled: what it starts must not inherit a blocked signal.
fn end_on_sigterm(host: Arc<host::Host>) {
    static PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
    extern "C" fn asked(_: libc::c_int) {
        // SAFETY: write is async-signal-safe; the pipe stays open.
        unsafe { libc::write(PIPE.load(std::sync::atomic::Ordering::Relaxed), b"x".as_ptr().cast(), 1) };
    }
    let mut fds = [0i32; 2];
    // SAFETY: a fresh pipe that lives as long as the process; the handler only writes to it.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return;
        }
        PIPE.store(fds[1], std::sync::atomic::Ordering::Relaxed);
        let handler: extern "C" fn(libc::c_int) = asked;
        libc::signal(libc::SIGTERM, handler as libc::sighandler_t);
    }
    let _ = std::thread::Builder::new().name("sigterm".into()).spawn(move || {
        let mut b = [0u8; 1];
        // SAFETY: reads one byte into a local buffer.
        while unsafe { libc::read(fds[0], b.as_mut_ptr().cast(), 1) } < 0 {}
        // avahi-publish-service ends with this process (PDEATHSIG).
        end(&host, None);
    });
}
