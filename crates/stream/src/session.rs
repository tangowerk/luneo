//! Stream sessions: one per device from its ANNOUNCE to the end of its stream.
//!
//! - ANNOUNCE: luneod hears `launch` and answers which output the device shows
//!   (`{"cmd":"display","device":ID,"output":NAME}`: a new NET-n for Extend, the focused
//!   monitor for Mirror).
//! - The device pings the video port; its address is where the frames go.
//! - Video: luneo-rec captures the output and encodes it (stream mode, frames on a pipe); each
//!   frame goes out as RTP packets with FEC. An IDR request from the control stream reaches
//!   luneo-rec's stdin.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use serde_json::json;

use crate::host::{Host, Launch};
use crate::rtsp::Config;

pub struct Session {
    pub launch: Launch,
    pub cfg: Config,
    video_peer: Option<SocketAddr>,
    rec: Option<(Child, ChildStdin)>,
    running: bool,
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static S: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn video_socket() -> &'static OnceLock<UdpSocket> {
    static V: OnceLock<UdpSocket> = OnceLock::new();
    &V
}

/// A device's ANNOUNCE: its stream starts once luneod names the output it shows.
pub fn start(host: &Host, launch: Launch, cfg: Config) {
    let device = launch.device.clone();
    stop(&device);
    host.set_running(&device, Some(launch.app));
    host.emit(json!({
        "event": "launch", "device": device, "name": launch.device_name, "app": launch.app,
        "width": cfg.width, "height": cfg.height, "fps": cfg.fps,
    }));
    sessions().lock().unwrap().insert(device, Session { launch, cfg, video_peer: None, rec: None, running: true });
}

/// The device's stream ends: luneo-rec stops.
pub fn stop(device: &str) {
    let s = sessions().lock().unwrap().remove(device);
    if let Some(mut s) = s {
        s.running = false;
        if let Some((mut child, stdin)) = s.rec.take() {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
        }
        crate::control::send(crate::control::Ctl::Terminate(device.to_string(), crate::control::TERM_CLOSED));
    }
}

/// The ENet connect data of a waiting or running session: (device, key).
pub fn by_connect_data(data: u32) -> Option<(String, [u8; 16])> {
    sessions().lock().unwrap().values().find(|s| s.launch.connect_data == data).map(|s| (s.launch.device.clone(), s.launch.key))
}

pub fn request_idr(device: &str) {
    if let Some(s) = sessions().lock().unwrap().get_mut(device)
        && let Some((_, stdin)) = s.rec.as_mut()
    {
        let _ = stdin.write_all(b"idr\n");
        let _ = stdin.flush();
    }
}

/// Listens for the devices' video pings (their address is where frames go).
pub fn serve_video(bind: IpAddr) -> Result<(), String> {
    let sock = UdpSocket::bind(SocketAddr::new(bind, crate::rtsp::VIDEO_PORT)).map_err(|e| format!("port {}: {e}", crate::rtsp::VIDEO_PORT))?;
    let rx = sock.try_clone().map_err(|e| e.to_string())?;
    let _ = video_socket().set(sock);
    std::thread::Builder::new()
        .name("video-ping".into())
        .spawn(move || {
            let mut buf = [0u8; 64];
            loop {
                let Ok((n, from)) = rx.recv_from(&mut buf) else { continue };
                if n < 16 || !crate::net::allowed(from.ip()) {
                    continue;
                }
                let payload = String::from_utf8_lossy(&buf[..16]).to_string();
                let mut g = sessions().lock().unwrap();
                if let Some(s) = g.values_mut().find(|s| s.launch.ping == payload)
                    && s.video_peer != Some(from)
                {
                    eprintln!("luneo-stream: video for {} goes to {from}", s.launch.device_name);
                    s.video_peer = Some(from);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The audio port: devices ping it (sound comes later); answered by nothing yet.
pub fn serve_audio(bind: IpAddr) -> Result<(), String> {
    let sock = UdpSocket::bind(SocketAddr::new(bind, crate::rtsp::AUDIO_PORT)).map_err(|e| format!("port {}: {e}", crate::rtsp::AUDIO_PORT))?;
    std::thread::Builder::new()
        .name("audio-ping".into())
        .spawn(move || {
            let mut buf = [0u8; 64];
            while sock.recv_from(&mut buf).is_ok() {}
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// luneod's answer to `launch`: the output to stream.
pub fn display(host: Arc<Host>, device: &str, output: &str) {
    let (cfg, name) = {
        let g = sessions().lock().unwrap();
        let Some(s) = g.get(device) else {
            eprintln!("luneo-stream: display for {device} without a session");
            return;
        };
        (s.cfg.clone(), s.launch.device_name.clone())
    };
    let (child, stdin, frames) = match spawn_rec(output, &cfg) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("luneo-stream: luneo-rec for {name}: {e}");
            host.emit(json!({"event": "error", "device": device, "reason": e}));
            host.cancel(device);
            return;
        }
    };
    if let Some(s) = sessions().lock().unwrap().get_mut(device) {
        s.rec = Some((child, stdin));
    }
    let device = device.to_string();
    let _ = std::thread::Builder::new().name("video".into()).spawn(move || send_video(host, device, cfg, frames));
}

fn spawn_rec(output: &str, cfg: &Config) -> Result<(Child, ChildStdin, std::fs::File), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let rec = exe.with_file_name("luneo-rec");
    let mut fds = [0i32; 2];
    // SAFETY: a fresh pipe; both ends owned below.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: just made, owned once each.
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let wfd = fds[1];
    let mut cmd = Command::new(&rec);
    cmd.args(["--output", output, "--stream-fd", "3", "--size", &format!("{}x{}", cfg.width, cfg.height)])
        .args(["--fps", &cfg.fps.to_string(), "--codec", if cfg.codec == 1 { "h265" } else { "h264" }])
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(wfd, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", rec.display()))?;
    drop(w);
    let stdin = child.stdin.take().ok_or("no stdin")?;
    Ok((child, stdin, std::fs::File::from(r)))
}

fn send_video(host: Arc<Host>, device: String, cfg: Config, mut frames: std::fs::File) {
    let Some(sock) = video_socket().get() else { return };
    let mut pk = crate::video::Packetizer::new(cfg.packet_size, 20, cfg.min_fec as usize);
    let start = Instant::now();
    let mut head = [0u8; 13];
    let mut au = Vec::new();
    let mut sent = 0u64;
    loop {
        if frames.read_exact(&mut head).is_err() {
            break;
        }
        let len = u32::from_le_bytes(head[0..4].try_into().unwrap()) as usize;
        let idr = head[4] & 1 != 0;
        let us = u64::from_le_bytes(head[5..13].try_into().unwrap());
        au.resize(len, 0);
        if frames.read_exact(&mut au).is_err() {
            break;
        }
        let peer = {
            let g = sessions().lock().unwrap();
            match g.get(&device) {
                Some(s) if s.running => s.video_peer,
                _ => break,
            }
        };
        // Frames before the device's first ping are dropped (it asks for an IDR once connected).
        let Some(peer) = peer else { continue };
        let ts = ((us as u128 * 90 / 1000) & 0xffff_ffff) as u32;
        for p in pk.frame(&au, idr, ts, 0) {
            let _ = sock.send_to(&p, peer);
        }
        sent += 1;
        if sent == 1 {
            eprintln!("luneo-stream: first frame to {peer} after {} ms", start.elapsed().as_millis());
        }
    }
    eprintln!("luneo-stream: video for {device} ended after {sent} frames");
    if sessions().lock().unwrap().contains_key(&device) {
        host.cancel(&device);
    }
}
