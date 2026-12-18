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
    audio_peer: Option<SocketAddr>,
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

fn audio_socket() -> &'static OnceLock<UdpSocket> {
    static A: OnceLock<UdpSocket> = OnceLock::new();
    &A
}

/// Remembers where a device's pings come from (its ping payload names the session).
fn pinged(buf: &[u8], from: SocketAddr, audio: bool) {
    if buf.len() < 16 || !crate::net::allowed(from.ip()) {
        return;
    }
    let payload = String::from_utf8_lossy(&buf[..16]).to_string();
    let mut g = sessions().lock().unwrap();
    let Some(s) = g.values_mut().find(|s| s.launch.ping == payload) else { return };
    let peer = if audio { &mut s.audio_peer } else { &mut s.video_peer };
    if *peer != Some(from) {
        eprintln!("luneo-stream: {} for {} goes to {from}", if audio { "audio" } else { "video" }, s.launch.device_name);
        *peer = Some(from);
    }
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
    sessions().lock().unwrap().insert(device, Session { launch, cfg, video_peer: None, audio_peer: None, rec: None, running: true });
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

/// The ENet connect data of a waiting or running session: (device, device name, key).
pub fn by_connect_data(data: u32) -> Option<(String, String, [u8; 16])> {
    sessions().lock().unwrap().values().find(|s| s.launch.connect_data == data).map(|s| (s.launch.device.clone(), s.launch.device_name.clone(), s.launch.key))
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
                pinged(&buf[..n], from, false);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Listens for the devices' audio pings (their address is where sound goes).
pub fn serve_audio(bind: IpAddr) -> Result<(), String> {
    let sock = UdpSocket::bind(SocketAddr::new(bind, crate::rtsp::AUDIO_PORT)).map_err(|e| format!("port {}: {e}", crate::rtsp::AUDIO_PORT))?;
    let rx = sock.try_clone().map_err(|e| e.to_string())?;
    let _ = audio_socket().set(sock);
    std::thread::Builder::new()
        .name("audio-ping".into())
        .spawn(move || {
            let mut buf = [0u8; 64];
            loop {
                let Ok((n, from)) = rx.recv_from(&mut buf) else { continue };
                pinged(&buf[..n], from, true);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// luneod's answer to `launch`: the output to stream and the sink whose sound goes along.
pub fn display(host: Arc<Host>, device: &str, output: &str, sink: Option<&str>) {
    let (cfg, name, crypt) = {
        let g = sessions().lock().unwrap();
        let Some(s) = g.get(device) else {
            eprintln!("luneo-stream: display for {device} without a session");
            return;
        };
        let crypt = s.cfg.audio_encrypted.then_some((s.launch.key, s.launch.key_id));
        (s.cfg.clone(), s.launch.device_name.clone(), crypt)
    };
    let (child, stdin, frames, sound) = match spawn_rec(output, &cfg, sink) {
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
    if let Some(sound) = sound {
        let (d, ms) = (device.clone(), cfg.audio_ms);
        let _ = std::thread::Builder::new().name("audio".into()).spawn(move || send_audio(d, ms, crypt, sound));
    }
    let _ = std::thread::Builder::new().name("video".into()).spawn(move || send_video(host, device, cfg, frames));
}

fn send_audio(device: String, ms: u32, crypt: Option<([u8; 16], u32)>, mut sound: std::fs::File) {
    let Some(sock) = audio_socket().get() else { return };
    let mut pk = crate::audio::Packer::new(ms, crypt);
    let mut len = [0u8; 2];
    let mut buf = Vec::new();
    let mut sent = 0u64;
    loop {
        if sound.read_exact(&mut len).is_err() {
            break;
        }
        buf.resize(u16::from_le_bytes(len) as usize, 0);
        if sound.read_exact(&mut buf).is_err() {
            break;
        }
        let peer = {
            let g = sessions().lock().unwrap();
            match g.get(&device) {
                Some(s) if s.running => s.audio_peer,
                _ => break,
            }
        };
        let Some(peer) = peer else { continue };
        match pk.packet(&buf) {
            Ok(dgrams) => {
                for d in dgrams {
                    let _ = sock.send_to(&d, peer);
                }
                sent += 1;
            }
            Err(e) => eprintln!("luneo-stream: audio: {e}"),
        }
    }
    eprintln!("luneo-stream: audio for {device} ended after {sent} packets");
}

fn pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0i32; 2];
    // SAFETY: a fresh pipe; both ends owned below.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: just made, owned once each.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

type Rec = (Child, ChildStdin, std::fs::File, Option<std::fs::File>);

/// luneo-rec for `output`: frames on fd 3, with `sink` its sound on fd 4.
fn spawn_rec(output: &str, cfg: &Config, sink: Option<&str>) -> Result<Rec, String> {
    use std::os::fd::AsRawFd;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let rec = exe.with_file_name("luneo-rec");
    let (vr, vw) = pipe()?;
    let audio = sink.map(|_| pipe()).transpose()?;
    let wfds = [Some(vw.as_raw_fd()), audio.as_ref().map(|(_, w)| w.as_raw_fd())];
    let mut cmd = Command::new(&rec);
    cmd.args(["--output", output, "--stream-fd", "3", "--size", &format!("{}x{}", cfg.width, cfg.height)])
        .args(["--fps", &cfg.fps.to_string(), "--codec", if cfg.codec == 1 { "h265" } else { "h264" }])
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    if let Some(sink) = sink {
        cmd.args(["--audio-fd", "4", "--audio-target", sink, "--audio-ms", &cfg.audio_ms.to_string()]);
    }
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            // Out of the way first (a write end may be 3 or 4 already), then into place.
            let mut high = [-1i32; 2];
            for (i, fd) in wfds.iter().enumerate() {
                if let Some(fd) = fd {
                    high[i] = libc::fcntl(*fd, libc::F_DUPFD_CLOEXEC, 100);
                    if high[i] < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
            }
            for (i, fd) in high.iter().enumerate() {
                if *fd >= 0 && libc::dup2(*fd, 3 + i as i32) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", rec.display()))?;
    drop(vw);
    let stdin = child.stdin.take().ok_or("no stdin")?;
    let sound = audio.map(|(r, w)| {
        drop(w);
        std::fs::File::from(r)
    });
    Ok((child, stdin, std::fs::File::from(vr), sound))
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
