//! luneo-stream: luneo's Moonlight host (B-183). Moonlight devices pair with a PIN, list
//! "Extend" and "Mirror", and stream a network display (luneo-wm's NET-n, made by luneod) or a
//! mirrored monitor, with sound, keyboard and mouse going back.
//!
//! luneod starts it while the host is switched on and talks to it in JSON lines (host.rs).
//! Protocol: notes/stream/protocol.md (Sunshine-compatible GameStream).
//!
//! Options: `--state DIR` (identity and paired devices), `--name NAME` (shown on devices),
//! `--bind ADDR` (default every address; tests: 127.0.0.1), `--no-hevc`.

mod audio;
mod control;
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
mod video;

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

fn main() {
    // Dies with luneod.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
    let mut state: Option<PathBuf> = None;
    let mut name = std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_else(|_| "luneo".into());
    let mut bind: IpAddr = "::".parse().unwrap();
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
    let host = Arc::new(host::Host::new(name, ident, devices, hevc));
    for r in [
        http::serve(host.clone(), bind),
        rtsp::serve(host.clone(), bind),
        control::serve(host.clone(), bind),
        session::serve_video(bind),
        session::serve_audio(bind),
    ] {
        if let Err(e) = r {
            host.emit(json!({"event": "failed", "reason": e}));
            eprintln!("luneo-stream: {e}");
            std::process::exit(1);
        }
    }
    host.emit(json!({"event": "ready"}));
    host.emit_devices();
    host.read_commands();
}
