//! One companion connection: TLS, WebSocket, `companion.pair` / `companion.hello`, then
//! requests checked against the device's scopes and forwarded to luneod on a Unix socket
//! connection of its own (marked with `companion.attach`), replies and events filtered back.
//!
//! After hello the thread sleeps in `poll` on three fds (WebSocket, luneod, wake pipe): no timer
//! wakes it. Half-open TCP connections (a tablet that went away) end through TCP keepalive.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use luneo_proto::{COMPANION_PROTOCOL, MAX_LINE, code, method};
use openssl::ssl::{SslAcceptor, SslStream};
use serde_json::{Value as Json, json};
use tungstenite::protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode};
use tungstenite::{Message, WebSocket};

use crate::policy::{self, Verdict};
use crate::store::{self, Devices, PairErr};

/// Time for the TLS and WebSocket handshakes.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// A connection must say hello (or pair) within this time, and between its requests before.
const BEFORE_HELLO: Duration = Duration::from_secs(60);

pub struct Shared {
    pub socket: std::path::PathBuf,
    pub bodies: bool,
    /// Current devices (reloaded by the store watcher).
    pub devices: Mutex<Devices>,
    /// Wake pipes of the connections after hello, by connection id.
    pub wakers: Mutex<HashMap<u64, UnixStream>>,
    pub open: std::sync::atomic::AtomicUsize,
}

impl Shared {
    /// After the store changed: every connection re-checks its device.
    pub fn wake_all(&self) {
        for w in self.wakers.lock().expect("wakers").values_mut() {
            let _ = w.write(&[1]);
        }
    }
}

type Ws = WebSocket<SslStream<TcpStream>>;

fn log(peer: &SocketAddr, msg: &str) {
    eprintln!("luneo-bridge: {}: {msg}", peer.ip());
}

fn keepalive(s: &TcpStream) {
    let fd = s.as_raw_fd();
    let set = |level, opt, v: libc::c_int| {
        // SAFETY: setsockopt with a valid fd and an int option.
        unsafe { libc::setsockopt(fd, level, opt, &v as *const _ as *const libc::c_void, size_of::<libc::c_int>() as u32) };
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 60);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 20);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3);
}

fn reply(id: u64, r: Result<Json, (&str, String)>) -> String {
    match r {
        Ok(v) => json!({ "id": id, "ok": true, "result": v }).to_string(),
        Err((c, m)) => json!({ "id": id, "ok": false, "error": { "code": c, "message": m } }).to_string(),
    }
}

pub fn run(shared: Arc<Shared>, acceptor: Arc<SslAcceptor>, tcp: TcpStream, peer: SocketAddr, id: u64) {
    keepalive(&tcp);
    let _ = tcp.set_read_timeout(Some(HANDSHAKE));
    let _ = tcp.set_write_timeout(Some(HANDSHAKE));
    let tls = match acceptor.accept(tcp) {
        Ok(t) => t,
        Err(e) => return log(&peer, &format!("TLS handshake failed: {e}")),
    };
    let cfg = WebSocketConfig::default().max_message_size(Some(MAX_LINE)).max_frame_size(Some(MAX_LINE));
    let mut ws = match tungstenite::accept_with_config(tls, Some(cfg)) {
        Ok(w) => w,
        Err(e) => return log(&peer, &format!("WebSocket handshake failed: {e}")),
    };
    let _ = ws.get_mut().get_mut().set_read_timeout(Some(BEFORE_HELLO));
    let Some(dev) = before_hello(&mut ws, &peer) else {
        let _ = ws.close(None);
        let _ = ws.flush();
        return;
    };
    log(&peer, &format!("{} connected", dev.id));
    store::seen(&dev.id);
    if let Err(e) = after_hello(&shared, &mut ws, &peer, &dev, id) {
        log(&peer, &format!("{}: {e}", dev.id));
    }
    shared.wakers.lock().expect("wakers").remove(&id);
    log(&peer, &format!("{} disconnected", dev.id));
}

/// Pairing and hello. Some(device) after a good hello; None: close.
fn before_hello(ws: &mut Ws, peer: &SocketAddr) -> Option<store::Device> {
    loop {
        let text = match ws.read() {
            Ok(Message::Text(t)) => t.to_string(),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => continue,
        };
        let Ok(req) = serde_json::from_str::<Json>(&text) else {
            let _ = ws.send(Message::Text(reply(0, Err((code::PARSE, "not a JSON request".into()))).into()));
            return None;
        };
        let id = req["id"].as_u64().unwrap_or(0);
        let p = &req["params"];
        match req["method"].as_str().unwrap_or("") {
            method::PING => {
                ws.send(Message::Text(reply(id, Ok(json!({ "version": env!("CARGO_PKG_VERSION") }))).into())).ok()?;
            }
            "companion.pair" => {
                let r = match store::pair(p["code"].as_str().unwrap_or(""), p["name"].as_str().unwrap_or("")) {
                    Ok((d, token)) => {
                        log(peer, &format!("paired {} ({})", d.id, d.name));
                        Ok(json!({ "device": d.id, "token": token, "scopes": d.scopes }))
                    }
                    Err(PairErr::Wrong) => {
                        log(peer, "wrong pairing code");
                        Err((code::UNAUTHORIZED, "wrong pairing code".into()))
                    }
                    Err(PairErr::Expired) => Err((code::EXPIRED, "no valid pairing code: expired, used or too many wrong tries".into())),
                    Err(PairErr::Io(e)) => Err((code::FAILED, e)),
                };
                ws.send(Message::Text(reply(id, r).into())).ok()?;
            }
            "companion.hello" => {
                if p["protocol"].as_str() != Some(COMPANION_PROTOCOL) {
                    let m = format!("protocol {} expected", COMPANION_PROTOCOL);
                    let _ = ws.send(Message::Text(reply(id, Err((code::INVALID_PARAMS, m))).into()));
                    return None;
                }
                let all = store::load_devices();
                let dev = all.check(p["device"].as_str().unwrap_or(""), p["token"].as_str().unwrap_or("")).cloned();
                let Some(dev) = dev else {
                    log(peer, "hello with an unknown device or token");
                    let _ = ws.send(Message::Text(reply(id, Err((code::UNAUTHORIZED, "unknown device or token".into()))).into()));
                    return None;
                };
                let r = json!({ "protocol": COMPANION_PROTOCOL, "version": env!("CARGO_PKG_VERSION"), "device": dev.id, "scopes": dev.scopes });
                ws.send(Message::Text(reply(id, Ok(r)).into())).ok()?;
                return Some(dev);
            }
            _ => {
                let _ = ws.send(Message::Text(reply(id, Err((code::UNAUTHORIZED, "send companion.hello first".into()))).into()));
                return None;
            }
        }
    }
}

/// What a forwarded request was (to shape its reply).
struct Pending {
    method: String,
    action: Option<String>,
}

struct Session<'a> {
    shared: &'a Shared,
    dev: &'a store::Device,
    up: UnixStream,
    up_out: Vec<u8>,
    up_in: Vec<u8>,
    pending: HashMap<u64, Pending>,
}

fn would_block(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if io.kind() == ErrorKind::WouldBlock)
}

fn after_hello(shared: &Shared, ws: &mut Ws, peer: &SocketAddr, dev: &store::Device, conn: u64) -> Result<(), String> {
    let mut up = UnixStream::connect(&shared.socket).map_err(|e| format!("luneod: {e}"))?;
    let attach = json!({ "id": 0, "method": method::COMPANION_ATTACH, "params": { "device": dev.id, "name": dev.name, "addr": peer.ip().to_string() } });
    up.write_all(format!("{attach}\n").as_bytes()).map_err(|e| format!("luneod: {e}"))?;
    let mut first = Vec::new();
    let mut b = [0u8; 1];
    while up.read(&mut b).map_err(|e| format!("luneod: {e}"))? == 1 && b[0] != b'\n' {
        first.push(b[0]);
    }
    let r: Json = serde_json::from_slice(&first).map_err(|e| format!("luneod attach: {e}"))?;
    if r["ok"] != true {
        return Err(format!("luneod refused attach: {}", r["error"]));
    }
    let (wake_r, wake_w) = UnixStream::pair().map_err(|e| e.to_string())?;
    shared.wakers.lock().expect("wakers").insert(conn, wake_w);
    for s in [&wake_r, &up] {
        s.set_nonblocking(true).map_err(|e| e.to_string())?;
    }
    ws.get_mut().get_mut().set_nonblocking(true).map_err(|e| e.to_string())?;
    let mut s = Session { shared, dev, up, up_out: Vec::new(), up_in: Vec::new(), pending: HashMap::new() };
    let mut ws_pending = false;
    loop {
        let mut fds = [
            libc::pollfd { fd: ws.get_ref().get_ref().as_raw_fd(), events: libc::POLLIN | if ws_pending { libc::POLLOUT } else { 0 }, revents: 0 },
            libc::pollfd { fd: s.up.as_raw_fd(), events: libc::POLLIN | if s.up_out.is_empty() { 0 } else { libc::POLLOUT }, revents: 0 },
            libc::pollfd { fd: wake_r.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: three valid pollfds.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(e.to_string());
        }
        if fds[2].revents != 0 {
            let mut buf = [0u8; 64];
            while (&wake_r).read(&mut buf).is_ok_and(|n| n > 0) {}
            if s.scopes().is_none() {
                let _ = ws.close(Some(CloseFrame { code: CloseCode::Policy, reason: "revoked".into() }));
                let _ = ws.flush();
                return Err("revoked: connection closed".into());
            }
        }
        if fds[0].revents != 0 {
            loop {
                match ws.read() {
                    Ok(Message::Text(t)) => {
                        let out = s.from_device(&t);
                        if let Some(o) = out {
                            ws.write(Message::Text(o.into())).map_err(|e| e.to_string())?;
                        }
                    }
                    Ok(Message::Close(_)) => return Ok(()),
                    Ok(_) => {}
                    Err(e) if would_block(&e) => break,
                    Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => return Ok(()),
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        if fds[1].revents != 0 && !s.from_luneod(ws)? {
            let _ = ws.close(Some(CloseFrame { code: CloseCode::Away, reason: "luneod went away".into() }));
            let _ = ws.flush();
            return Err("luneod closed the connection".into());
        }
        s.flush_up()?;
        ws_pending = match ws.flush() {
            Ok(()) => false,
            Err(e) if would_block(&e) => true,
            Err(tungstenite::Error::ConnectionClosed) => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
    }
}

impl Session<'_> {
    /// The device's scopes now (None: revoked).
    fn scopes(&self) -> Option<Vec<String>> {
        self.shared.devices.lock().expect("devices").get(&self.dev.id).map(|d| d.scopes.clone())
    }

    /// A request from the device: forwarded, or answered here (Some: the answer).
    fn from_device(&mut self, text: &str) -> Option<String> {
        let Ok(req) = serde_json::from_str::<Json>(text) else {
            return Some(reply(0, Err((code::PARSE, "not a JSON request".into()))));
        };
        let id = req["id"].as_u64().unwrap_or(0);
        let m = req["method"].as_str().unwrap_or("").to_string();
        let mut params = req.get("params").cloned().unwrap_or(Json::Null);
        if m == "companion.hello" {
            return Some(reply(id, Err((code::INVALID_PARAMS, "already said hello".into()))));
        }
        let scopes = self.scopes()?;
        if let Verdict::Forbidden(why) = policy::check(&scopes, &m, &params) {
            eprintln!("luneo-bridge: {}: forbidden {m}: {why}", self.dev.id);
            return Some(reply(id, Err((code::FORBIDDEN, why))));
        }
        let action = params["name"].as_str().map(str::to_string);
        let upstream = match m.as_str() {
            "companion.state" => method::STATE.to_string(),
            "subscribe" => {
                let asked: Vec<String> = params["events"].as_array().map(|v| v.iter().filter_map(|e| e.as_str().map(String::from)).collect()).unwrap_or_default();
                params = json!({ "events": policy::subscriptions(&asked) });
                m.clone()
            }
            "action.run" | "undo" => {
                // luneod journals a device connection's steps as its own anyway.
                if let Some(o) = params.as_object_mut() {
                    o.insert("origin".into(), json!(luneo_proto::companion_origin(&self.dev.id)));
                    o.remove("confirm");
                }
                m.clone()
            }
            _ => m.clone(),
        };
        self.pending.insert(id, Pending { method: m, action });
        let line = json!({ "id": id, "method": upstream, "params": params });
        self.up_out.extend_from_slice(format!("{line}\n").as_bytes());
        None
    }

    /// Reads luneod's lines; false: luneod closed the connection.
    fn from_luneod(&mut self, ws: &mut Ws) -> Result<bool, String> {
        let mut chunk = [0u8; 16384];
        let mut open = true;
        loop {
            match self.up.read(&mut chunk) {
                Ok(0) => {
                    open = false;
                    break;
                }
                Ok(n) => self.up_in.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    open = false;
                    break;
                }
            }
        }
        while let Some(nl) = self.up_in.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.up_in.drain(..=nl).collect();
            let Ok(mut v) = serde_json::from_slice::<Json>(&line[..nl]) else { continue };
            let out = if let Some(name) = v["event"].as_str().map(str::to_string) {
                policy::event(&name, v["data"].take(), self.shared.bodies).map(|d| json!({ "event": name, "data": d }))
            } else {
                let id = v["id"].as_u64().unwrap_or(0);
                let Some(p) = self.pending.remove(&id) else { continue };
                if let Some(r) = v.get_mut("result") {
                    *r = policy::result(&p.method, p.action.as_deref(), r.take(), self.shared.bodies);
                }
                Some(v)
            };
            if let Some(o) = out {
                ws.write(Message::Text(o.to_string().into())).map_err(|e| e.to_string())?;
            }
        }
        Ok(open)
    }

    fn flush_up(&mut self) -> Result<(), String> {
        while !self.up_out.is_empty() {
            match self.up.write(&self.up_out) {
                Ok(0) => return Err("luneod: write failed".into()),
                Ok(n) => {
                    self.up_out.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("luneod: {e}")),
            }
        }
        Ok(())
    }
}

/// Counts open connections; the guard gives the slot back.
pub struct Slot<'a>(pub &'a std::sync::atomic::AtomicUsize);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
