//! WhatsApp (B-116, SPEC 2026-12-22, docs/b116-whatsapp.md): `luneo-wa`, a linked device on the user's account,
//! runs as its own service while `[whatsapp] enabled` (set by Setup → WhatsApp after the risk note). luneod is a
//! client of its socket, like the Chats window: notifications with reply, chat names for the search, voice
//! messages as text, the phone's commands (chatctl). A guest luneod runs it with `--demo` (invented chats, no
//! network). Chat contents stay in memory here and are never logged.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode as CMode, PostAction, RegistrationToken};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::app::App;

/// A chat as luneo-wa lists it.
#[derive(Deserialize, Serialize, Debug, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Chat {
    pub id: String,
    pub name: String,
    pub group: bool,
    #[serde(rename = "self")]
    pub own: bool,
    pub last_ts: i64,
    pub preview: String,
    pub preview_mine: bool,
    pub unread: u32,
    pub muted: bool,
    pub pinned: bool,
    pub archived: bool,
}

/// A message.
#[derive(Deserialize, Serialize, Debug, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Msg {
    pub chat: String,
    pub id: String,
    pub ts: i64,
    pub mine: bool,
    pub sender: String,
    pub kind: String,
    pub text: String,
    pub secs: u32,
    pub size: Option<(u32, u32)>,
    pub media: bool,
    pub thumb: bool,
    /// Own messages: 0 pending, 1 sent, 2 delivered, 3 read, 4 played.
    pub status: u8,
    /// The reactions' summary (each emoji once, then the count when more than one person reacted).
    pub reaction: String,
    /// The user's own reaction (empty: none).
    pub my_reaction: String,
    pub edited: bool,
    pub deleted: bool,
    /// A voice message's text, once transcribed.
    pub transcript: String,
}

/// A pairing code on screen.
#[derive(Debug, Clone)]
pub struct Qr {
    pub code: String,
    pub until: Instant,
}

enum Pend {
    Chats,
    Send,
    SendFile,
    /// A voice message downloaded for its transcript: (chat, id).
    Voice(String, String),
    /// Recent messages of a chat for an AI reply draft.
    Draft(String),
    Unlink,
    Other,
}

/// The connection to luneo-wa.
struct Link {
    /// Which one: a late event of an earlier connection is told apart by it.
    n: u64,
    sock: UnixStream,
    buf: Vec<u8>,
    token: Option<RegistrationToken>,
    /// Commands not written yet (the socket was full) and the source waiting until it takes more.
    out: Vec<u8>,
    out_token: Option<RegistrationToken>,
}

#[derive(Default)]
pub struct State {
    link: Option<Link>,
    links: u64,
    /// WhatsApp is on: since when there is no connection (None: connected or off).
    wanted: Option<Instant>,
    retry: Option<RegistrationToken>,
    /// The guest's demo luneo-wa, a child of ours (the real one is a systemd service).
    demo: Option<u32>,
    /// Chats on screen in Chats windows: no toasts for them.
    pub viewing: Vec<String>,
    /// unlinked, linking, paired, connecting, connected, disconnected, logged_out, pair_failed, qr_expired,
    /// outdated; "off" while not enabled; "failed" when luneo-wa keeps crashing.
    pub status: String,
    pub own_chat: String,
    pub chats: Vec<Chat>,
    pub qr: Option<Qr>,
    /// History loaded since linking: chunks, chats, messages.
    pub history: (u32, u32, u32),
    /// Stored chats/messages and the oldest message's time.
    pub stored: (u32, u32, i64),
    pub error: Option<String>,
    /// The store's encryption as luneo-wa reports it (`store` in its status: encrypted, keyring, locked …).
    pub store: Json,
    /// Toasts by notification id → chat.
    toasts: HashMap<u32, String>,
    /// Per chat: the message its toast shows (to show it again with a draft).
    toast_msg: HashMap<String, Msg>,
    /// AI reply drafts per chat, waiting for the user's click (M17b).
    pub ai_drafts: HashMap<String, String>,
    drafting: std::collections::HashSet<String>,
    drafted_at: HashMap<String, Instant>,
    next: u64,
    pending: HashMap<u64, Pend>,
    /// Voice messages being transcribed, and those that failed (not tried again this session).
    pub transcribing: std::collections::HashSet<String>,
    transcribe_failed: std::collections::HashSet<String>,
}

/// The service that runs luneo-wa.
const UNIT: &str = "luneo-wa.service";
/// Without a connection for this long luneo-wa counts as failed (tried further, less often).
const FAILED: Duration = Duration::from_secs(20);

pub fn running(app: &App) -> bool {
    app.core.whatsapp.link.is_some()
}

/// Linked and connected.
pub fn connected(app: &App) -> bool {
    app.core.whatsapp.status == "connected"
}

/// Starts luneo-wa when WhatsApp is on (luneod start).
pub fn start(app: &mut App) {
    sync(app);
}

/// Follows `[whatsapp] enabled`: turns luneo-wa's service on or off and keeps the connection to it.
pub fn sync(app: &mut App) {
    let on = app.core.config.whatsapp.enabled;
    let w = &mut app.core.whatsapp;
    if on && w.link.is_none() && w.wanted.is_none() {
        w.wanted = Some(Instant::now());
        w.status = "starting".into();
        w.error = None;
        service(app, true);
        connect(app);
    } else if !on {
        let was = w.link.is_some() || w.wanted.take().is_some();
        w.wanted = None;
        w.status = "off".into();
        w.chats.clear();
        w.qr = None;
        if let Some(t) = w.retry.take() {
            app.handle().remove(t);
        }
        unlink_socket(app);
        if was {
            service(app, false);
        }
    } else if on && running(app) {
        options(app);
    }
    changed(app);
}

/// Starts or stops luneo-wa. It runs as its own service, so the account stays connected while luneod
/// restarts; a guest has demo chats as a child instead (it shares HOME with the user: never the real account).
fn service(app: &mut App, on: bool) {
    if crate::guest() {
        let r = if on { demo(app) } else { Ok(stop_demo(app)) };
        if let Err(e) = r {
            eprintln!("luneod: luneo-wa: {e}");
            app.core.whatsapp.error = Some(e);
        }
        return;
    }
    systemctl(app, if on { "start" } else { "stop" });
}

fn systemctl(app: &mut App, verb: &'static str) {
    crate::files::background(
        app,
        move || crate::spawn::command("systemctl").args(["--user", verb, UNIT]).stdin(Stdio::null()).output(),
        move |app, r| {
            let e = match r {
                Ok(o) if o.status.success() => return,
                Ok(o) => String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("failed").to_string(),
                Err(e) => e.to_string(),
            };
            eprintln!("luneod: systemctl {verb} {UNIT}: {e}");
            if verb != "stop" {
                app.core.whatsapp.error = Some(e);
                changed(app);
            }
        },
    );
}

fn demo(app: &mut App) -> Result<(), String> {
    if app.core.whatsapp.demo.is_some() {
        return Ok(());
    }
    let bin = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo-wa"))).filter(|p| p.exists());
    let mut cmd = crate::spawn::command(bin.unwrap_or_else(|| "luneo-wa".into()));
    // LUNEO_WA_DEMO_UNLINKED: the demo starts unlinked, to test the Setup page's linking.
    cmd.arg(if std::env::var_os("LUNEO_WA_DEMO_UNLINKED").is_some() { "--demo-unlinked" } else { "--demo" });
    cmd.arg("--socket").arg(luneo_proto::wa_socket()?);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit());
    // Children must not inherit our blocked signal mask (calloop Signals blocks SIGTERM …); it ends with us.
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    let pid = child.id();
    app.core.whatsapp.demo = Some(pid);
    let ended = move |app: &mut App, _| {
        if app.core.whatsapp.demo == Some(pid) {
            app.core.whatsapp.demo = None;
        }
    };
    crate::spawn::watch(app, child, Some(Box::new(ended)));
    Ok(())
}

fn stop_demo(app: &mut App) {
    if let Some(pid) = app.core.whatsapp.demo.take() {
        // SAFETY: plain kill of our own child.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
}

fn connect(app: &mut App) {
    app.core.whatsapp.retry = None;
    if !app.core.config.whatsapp.enabled || running(app) {
        return;
    }
    if crate::guest() {
        // No systemd to start it again there.
        service(app, true);
    }
    if let Err(e) = try_connect(app) {
        let w = &mut app.core.whatsapp;
        let late = w.wanted.get_or_insert_with(Instant::now).elapsed() > FAILED;
        if late && w.status != "failed" {
            eprintln!("luneod: no connection to luneo-wa: {e}");
            w.status = "failed".into();
            w.error = Some(format!("luneo-wa doesn't run; see `journalctl --user -u {UNIT}`"));
            changed(app);
        }
        retry(app, if late { Duration::from_secs(10) } else { Duration::from_millis(300) });
    }
}

fn retry(app: &mut App, after: Duration) {
    if app.core.whatsapp.retry.is_some() {
        return;
    }
    let t = app
        .handle()
        .insert_source(Timer::from_duration(after), |_, _, app: &mut App| {
            connect(app);
            TimeoutAction::Drop
        })
        .ok();
    app.core.whatsapp.retry = t;
}

fn try_connect(app: &mut App) -> Result<(), String> {
    let sock = UnixStream::connect(luneo_proto::wa_socket()?).map_err(|e| e.to_string())?;
    // An update replaced luneo-wa while it ran: the new one takes over.
    if !crate::guest()
        && let Some(pid) = crate::ipc::cred_pid(sock.as_raw_fd())
        && std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|p| p.to_string_lossy().ends_with(" (deleted)"))
    {
        eprintln!("luneod: luneo-wa was updated: it restarts");
        systemctl(app, "restart");
        app.core.whatsapp.wanted = Some(Instant::now());
        retry(app, Duration::from_secs(2));
        return Ok(());
    }
    // Writes never block the event loop: a stalled luneo-wa only makes the queue grow (`flush_out`).
    sock.set_nonblocking(true).map_err(|e| e.to_string())?;
    let read = sock.try_clone().map_err(|e| e.to_string())?;
    app.core.whatsapp.links += 1;
    let n = app.core.whatsapp.links;
    let token = app
        .handle()
        .insert_source(Generic::new(read, Interest::READ, CMode::Level), move |_, s, app: &mut App| {
            let mut chunk = [0u8; 16384];
            let end = loop {
                let r: &UnixStream = s;
                match (&*r).read(&mut chunk) {
                    Ok(0) => break true,
                    Ok(k) => {
                        if let Some(l) = app.core.whatsapp.link.as_mut().filter(|l| l.n == n) {
                            l.buf.extend_from_slice(&chunk[..k]);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => break e.kind() != ErrorKind::WouldBlock,
                }
            };
            lines(app);
            if end {
                lost(app, n);
            }
            Ok(if end { PostAction::Remove } else { PostAction::Continue })
        })
        .map_err(|e| e.to_string())?;
    app.core.whatsapp.link = Some(Link { n, sock, buf: Vec::new(), token: Some(token), out: Vec::new(), out_token: None });
    Ok(())
}

/// The connection ended (luneo-wa restarts, was updated or refused us): again in a moment.
fn lost(app: &mut App, n: u64) {
    let Some(mut l) = app.core.whatsapp.link.take_if(|l| l.n == n) else { return };
    // Removed by its own callback.
    l.token = None;
    if let Some(t) = l.out_token {
        app.handle().remove(t);
    }
    drop_in_flight(app);
    if app.core.config.whatsapp.enabled {
        let w = &mut app.core.whatsapp;
        // `wanted` was cleared by the first line: a connection refused before that keeps counting.
        w.wanted.get_or_insert_with(Instant::now);
        if w.status != "failed" {
            w.status = "starting".into();
        }
        retry(app, Duration::from_secs(1));
    }
    changed(app);
}

fn unlink_socket(app: &mut App) {
    let Some(l) = app.core.whatsapp.link.take() else { return };
    for t in [l.token, l.out_token].into_iter().flatten() {
        app.handle().remove(t);
    }
    drop_in_flight(app);
}

/// Nothing luneo-wa was asked for will answer any more (else the capped in-flight sets stay full).
fn drop_in_flight(app: &mut App) {
    let w = &mut app.core.whatsapp;
    w.pending.clear();
    w.transcribing.clear();
    w.drafting.clear();
    w.viewing.clear();
}

/// What luneo-wa does on its own by the user's settings (it keeps them for starts without luneod).
fn options(app: &mut App) {
    let receipts = app.core.config.whatsapp.read_receipts;
    send(app, json!({ "cmd": "options", "receipts": receipts }), Pend::Other);
}

/// Sends a command; returns its request id.
fn send(app: &mut App, mut cmd: Json, pend: Pend) -> Option<u64> {
    let w = &mut app.core.whatsapp;
    let l = w.link.as_mut()?;
    w.next += 1;
    let req = w.next;
    cmd["req"] = json!(req);
    l.out.extend_from_slice(format!("{cmd}\n").as_bytes());
    w.pending.insert(req, pend);
    flush_out(app);
    Some(req)
}

/// Writes queued commands as far as the socket takes them; the rest waits until it is writable
/// (a blocking write would stop the whole desktop while luneo-wa is stuck).
fn flush_out(app: &mut App) {
    let Some(l) = app.core.whatsapp.link.as_mut() else { return };
    while !l.out.is_empty() {
        match (&l.sock).write(&l.out) {
            Ok(0) => break,
            Ok(n) => {
                l.out.drain(..n);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            // It is gone: the read side notices and clears what waited for answers.
            Err(_) => return l.out.clear(),
        }
    }
    if l.out.is_empty() || l.out_token.is_some() {
        return;
    }
    let Ok(fd) = l.sock.try_clone() else { return };
    let n = l.n;
    let t = app
        .handle()
        .insert_source(Generic::new(fd, Interest::WRITE, CMode::Level), move |_, _, app: &mut App| {
            if let Some(l) = app.core.whatsapp.link.as_mut().filter(|l| l.n == n) {
                l.out_token = None;
                flush_out(app);
            }
            Ok(PostAction::Remove)
        })
        .ok();
    if let Some(l) = app.core.whatsapp.link.as_mut() {
        l.out_token = t;
    }
}

fn lines(app: &mut App) {
    loop {
        let Some(l) = app.core.whatsapp.link.as_mut() else { return };
        let Some(i) = l.buf.iter().position(|&b| b == b'\n') else { return };
        let line: Vec<u8> = l.buf.drain(..=i).collect();
        let Ok(v) = serde_json::from_slice::<Json>(&line) else { continue };
        event(app, v);
    }
}

/// Asks the Chats window (an open one, or the next to connect) for a chat.
pub fn show(app: &mut App, chat: &str) {
    send(app, json!({ "cmd": "show", "chat": chat }), Pend::Other);
}

/// Something visible changed: the panel and Setup follow.
fn changed(app: &mut App) {
    if crate::card::is_open(app) {
        crate::card::refresh_soon(app);
    }
}

fn upsert(app: &mut App, c: Chat) {
    let chats = &mut app.core.whatsapp.chats;
    if let Some(old) = chats.iter_mut().find(|o| o.id == c.id) {
        *old = c;
    } else {
        chats.push(c);
    }
    sort(chats);
}

fn sort(chats: &mut [Chat]) {
    chats.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_ts.cmp(&a.last_ts)));
}

fn event(app: &mut App, v: Json) {
    match v["ev"].as_str().unwrap_or("") {
        "hello" => {
            let w = &mut app.core.whatsapp;
            w.wanted = None;
            w.error = None;
            w.viewing = serde_json::from_value(v["viewing"].clone()).unwrap_or_default();
            options(app);
            load_chats(app);
        }
        "viewing" => app.core.whatsapp.viewing = serde_json::from_value(v["chats"].clone()).unwrap_or_default(),
        "status" => {
            let state = v["state"].as_str().unwrap_or("").to_string();
            let w = &mut app.core.whatsapp;
            if let Some(o) = v["own_chat"].as_str().filter(|s| !s.is_empty()) {
                w.own_chat = o.to_string();
            }
            w.stored = (v["chats"].as_u64().unwrap_or(0) as u32, v["messages"].as_u64().unwrap_or(0) as u32, v["since"].as_i64().unwrap_or(0));
            if v["store"].is_object() {
                w.store = v["store"].clone();
            }
            let h = &v["history"];
            w.history = (h["chunks"].as_u64().unwrap_or(0) as u32, h["chats"].as_u64().unwrap_or(0) as u32, h["messages"].as_u64().unwrap_or(0) as u32);
            let was = std::mem::replace(&mut w.status, state.clone());
            if matches!(state.as_str(), "connected" | "paired") {
                w.qr = None;
            }
            if state == "unlinked" {
                w.chats.clear();
            }
            if state == "connected" && was != "connected" {
                load_chats(app);
            }
            if state == "logged_out" {
                crate::notify::notify(
                    app,
                    crate::notify::Request {
                        app: "WhatsApp".into(),
                        summary: "WhatsApp was unlinked".into(),
                        body: "The phone removed luneo from its linked devices. Link it again in Setup → WhatsApp.".into(),
                        icon: "dialog-information".into(),
                        ..Default::default()
                    },
                );
            }
            changed(app);
        }
        "qr" => {
            let code = v["code"].as_str().unwrap_or("").to_string();
            let secs = v["valid_s"].as_u64().unwrap_or(20);
            app.core.whatsapp.qr = Some(Qr { code, until: Instant::now() + Duration::from_secs(secs) });
            app.core.whatsapp.status = "linking".into();
            changed(app);
        }
        "history" => {
            let w = &mut app.core.whatsapp;
            w.history = (v["chunks"].as_u64().unwrap_or(0) as u32, v["chats"].as_u64().unwrap_or(0) as u32, v["messages"].as_u64().unwrap_or(0) as u32);
            changed(app);
        }
        "chats_changed" => load_chats(app),
        "chat" => {
            if let Ok(c) = serde_json::from_value::<Chat>(v["chat"].clone()) {
                // Read or answered (in Chats or on the phone): its toast has done its job.
                if c.unread == 0 {
                    close_toasts(app, &c.id);
                }
                upsert(app, c);
                changed(app);
            }
        }
        "msg" => {
            let Ok(m) = serde_json::from_value::<Msg>(v["msg"].clone()) else { return };
            if m.mine {
                // Answered (here or on the phone): a waiting draft is stale.
                app.core.whatsapp.ai_drafts.remove(&m.chat);
                app.core.whatsapp.toast_msg.remove(&m.chat);
            } else if !app.core.whatsapp.viewing.contains(&m.chat) {
                toast(app, &m);
            }
            if m.kind == "voice" && !m.deleted {
                transcribe(app, &m.chat, &m.id);
            }
            crate::chatctl::message(app, &m);
            changed(app);
        }
        // A stored message changed (its transcript): replace it, no toast.
        "msg_changed" => {
            let Ok(m) = serde_json::from_value::<Msg>(v["msg"].clone()) else { return };
            // A voice message's transcript arrived: its toast can get a draft now.
            if !m.mine && m.kind == "voice" && !m.transcript.is_empty() && app.core.whatsapp.toast_msg.get(&m.chat).is_some_and(|t| t.id == m.id) {
                app.core.whatsapp.toast_msg.insert(m.chat.clone(), m.clone());
                want_draft(app, &m.chat);
            }
        }
        "reply" => reply(app, v),
        _ => {}
    }
}

fn reply(app: &mut App, v: Json) {
    let Some(req) = v["req"].as_u64() else { return };
    let Some(p) = app.core.whatsapp.pending.remove(&req) else { return };
    let ok = v["ok"].as_bool().unwrap_or(false);
    match p {
        Pend::Chats if ok => {
            let mut chats: Vec<Chat> = serde_json::from_value(v["chats"].clone()).unwrap_or_default();
            sort(&mut chats);
            app.core.whatsapp.chats = chats;
            changed(app);
        }
        Pend::Draft(chat) if ok => {
            let msgs: Vec<Msg> = serde_json::from_value(v["messages"].clone()).unwrap_or_default();
            if !crate::chats::draft_for(app, &chat, &msgs) {
                app.core.whatsapp.drafting.remove(&chat);
            }
        }
        Pend::Draft(chat) => {
            app.core.whatsapp.drafting.remove(&chat);
        }
        // Logged out and wiped: luneo-wa has nothing left to do.
        Pend::Unlink if ok => {
            let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": "whatsapp.enabled", "value": false }) };
            if let Err(e) = crate::actions::run(app, call, false, false, true) {
                eprintln!("luneod: whatsapp: {}", e.message);
            }
        }
        Pend::Send | Pend::SendFile => {
            if !ok {
                let e = v["error"].as_str().unwrap_or("failed").to_string();
                app.core.whatsapp.error = Some(format!("send: {e}"));
                eprintln!("luneod: whatsapp send failed: {e}");
                let what = if matches!(p, Pend::Send) { "Message not sent" } else { "File not sent" };
                crate::notify::notify(
                    app,
                    crate::notify::Request {
                        app: "WhatsApp".into(),
                        summary: what.into(),
                        body: crate::notify::markup::escape(&e),
                        icon: "dialog-warning".into(),
                        ..Default::default()
                    },
                );
            }
            changed(app);
        }
        Pend::Voice(chat, id) => match v["path"].as_str().filter(|_| ok) {
            Some(p) => {
                let path = PathBuf::from(p);
                let file = path.clone();
                let r = crate::dictate::transcribe_file(app, path, move |app, r| {
                    // Only needed for the transcript: the download goes again.
                    let _ = std::fs::remove_file(&file);
                    app.core.whatsapp.transcribing.remove(&id);
                    match r {
                        // Silence comes back as a lone "-".
                        Ok(t) if t.chars().any(char::is_alphanumeric) => {
                            send(app, json!({ "cmd": "transcript", "chat": chat, "id": id, "text": t.trim() }), Pend::Other);
                        }
                        Ok(_) => {
                            app.core.whatsapp.transcribe_failed.insert(id);
                        }
                        Err(e) => {
                            eprintln!("luneod: whatsapp voice transcript: {e}");
                            app.core.whatsapp.transcribe_failed.insert(id);
                        }
                    }
                    changed(app);
                });
                if let Err(e) = r {
                    eprintln!("luneod: whatsapp voice transcript: {e}");
                }
            }
            None => {
                app.core.whatsapp.transcribing.remove(&id);
                app.core.whatsapp.transcribe_failed.insert(id);
                changed(app);
            }
        },
        _ => {
            if !ok && let Some(e) = v["error"].as_str() {
                app.core.whatsapp.error = Some(e.to_string());
                changed(app);
            }
        }
    }
}

fn load_chats(app: &mut App) {
    send(app, json!({ "cmd": "chats", "limit": 400 }), Pend::Chats);
}

/// Marks a chat read (receipts follow the setting).
pub fn mark_read(app: &mut App, chat: &str) {
    let Some(c) = app.core.whatsapp.chats.iter_mut().find(|c| c.id == chat && c.unread > 0) else { return };
    c.unread = 0;
    let receipts = app.core.config.whatsapp.read_receipts;
    send(app, json!({ "cmd": "read", "chat": chat, "receipts": receipts }), Pend::Other);
    close_toasts(app, chat);
}

fn close_toasts(app: &mut App, chat: &str) {
    let nids: Vec<u32> = app.core.whatsapp.toasts.iter().filter(|(_, c)| c.as_str() == chat).map(|(n, _)| *n).collect();
    for n in nids {
        app.core.whatsapp.toasts.remove(&n);
        crate::notify::close(app, n, crate::notify::DISMISSED);
    }
}

/// Sends a file with an optional caption.
pub fn send_file(app: &mut App, chat: &str, path: &std::path::Path, caption: &str) -> Result<(), String> {
    send(app, json!({ "cmd": "send_file", "chat": chat, "path": path, "caption": caption }), Pend::SendFile).ok_or("WhatsApp is off")?;
    Ok(())
}

/// Sends a text to a chat.
pub fn send_text(app: &mut App, chat: &str, text: &str) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("empty message".into());
    }
    send(app, json!({ "cmd": "send", "chat": chat, "text": text }), Pend::Send).ok_or("WhatsApp is off")?;
    Ok(())
}

/// Starts linking: luneo-wa shows pairing codes.
pub fn link(app: &mut App) -> Result<(), String> {
    if !running(app) {
        return Err("WhatsApp is off".into());
    }
    send(app, json!({ "cmd": "link" }), Pend::Other).ok_or("luneo-wa does not answer")?;
    app.core.whatsapp.status = "linking".into();
    changed(app);
    Ok(())
}

/// Logs the device out and deletes everything luneo-wa stored.
pub fn unlink(app: &mut App) -> Result<(), String> {
    if !running(app) {
        return Err("WhatsApp is off".into());
    }
    send(app, json!({ "cmd": "unlink" }), Pend::Unlink).ok_or("luneo-wa does not answer")?;
    let w = &mut app.core.whatsapp;
    w.chats.clear();
    changed(app);
    Ok(())
}

/// Transcribes a voice message (downloads it, then the dictation service) unless it is done or failed.
pub fn transcribe(app: &mut App, chat: &str, id: &str) {
    let w = &app.core.whatsapp;
    if !app.core.config.whatsapp.transcribe || w.transcribing.contains(id) || w.transcribe_failed.contains(id) || w.transcribing.len() >= 8 {
        return;
    }
    app.core.whatsapp.transcribing.insert(id.to_string());
    if send(app, json!({ "cmd": "media", "chat": chat, "id": id }), Pend::Voice(chat.to_string(), id.to_string())).is_none() {
        app.core.whatsapp.transcribing.remove(id);
    }
}

/// Total unread messages (muted chats not counted).
pub fn unread(app: &App) -> u32 {
    app.core.whatsapp.chats.iter().filter(|c| !c.muted && !c.archived).map(|c| c.unread).sum()
}

/// One-line preview of a message.
pub fn preview(m: &Msg) -> String {
    let dur = format!("{}:{:02}", m.secs / 60, m.secs % 60);
    let t = m.text.lines().next().unwrap_or("");
    match m.kind.as_str() {
        _ if m.deleted => "🚫 deleted".into(),
        "image" if t.is_empty() => "📷 Photo".into(),
        "image" => format!("📷 {t}"),
        "video" => format!("🎥 {}", if t.is_empty() { dur } else { t.into() }),
        "voice" if !m.transcript.is_empty() => format!("🎤 {}", m.transcript.lines().next().unwrap_or("")),
        "voice" => format!("🎤 {dur}"),
        "audio" => format!("🎵 {dur}"),
        "document" => format!("📄 {t}"),
        "sticker" => "Sticker".into(),
        "location" => format!("📍 {t}"),
        "contact" => format!("👤 {t}"),
        "poll" => format!("📊 {t}"),
        _ => t.into(),
    }
}

fn toast(app: &mut App, m: &Msg) {
    if !app.core.config.whatsapp.notify {
        return;
    }
    let Some(c) = app.core.whatsapp.chats.iter().find(|c| c.id == m.chat).cloned() else { return };
    if c.muted || c.archived {
        return;
    }
    // A new message makes an older draft stale.
    app.core.whatsapp.ai_drafts.remove(&c.id);
    app.core.whatsapp.toast_msg.insert(c.id.clone(), m.clone());
    show_toast(app, &c, m, None);
    // A voice message waits for its transcript (msg_changed).
    let waits = m.kind == "voice" && m.transcript.is_empty() && app.core.config.whatsapp.transcribe;
    if !c.group && !c.own && !waits {
        want_draft(app, &c.id);
    }
}

fn show_toast(app: &mut App, c: &Chat, m: &Msg, draft: Option<&str>) {
    let summary = if c.group && !m.sender.is_empty() { format!("{} · {}", m.sender, c.name) } else { c.name.clone() };
    let mut body = crate::notify::markup::escape(&preview(m));
    let mut actions = vec![("default".into(), "Open".into())];
    if let Some(d) = draft {
        body.push_str(&format!("\n🤖 {}", crate::notify::markup::escape(d)));
        actions.push(("send_ai".into(), "🤖 Send".into()));
    }
    actions.push(("read".into(), "Mark read".into()));
    let old = app.core.whatsapp.toasts.iter().find(|(_, ch)| **ch == c.id).map(|(n, _)| *n).unwrap_or(0);
    let nid = crate::notify::notify(
        app,
        crate::notify::Request {
            app: "WhatsApp".into(),
            summary,
            body,
            actions,
            reply: Some("Reply".into()),
            tag: Some(format!("whatsapp:{}", c.id)),
            replaces: old,
            icon: "chat".into(),
            category: Some("im.received".into()),
            ..Default::default()
        },
    );
    app.core.whatsapp.toasts.retain(|_, ch| *ch != c.id);
    app.core.whatsapp.toasts.insert(nid, c.id.clone());
}

/// Asks for an AI reply draft of a one-to-one chat with a fresh toast (M17b, `[whatsapp] drafts`):
/// one request per chat at a time, at most one per 20 s.
fn want_draft(app: &mut App, chat: &str) {
    let w = &app.core.whatsapp;
    if !app.core.config.whatsapp.drafts || !app.core.config.whatsapp.suggest || app.core.config.ai.for_fn("chats").is_none() {
        return;
    }
    if w.drafting.contains(chat) || w.drafted_at.get(chat).is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
        return;
    }
    if send(app, json!({ "cmd": "open", "chat": chat, "limit": 30 }), Pend::Draft(chat.to_string())).is_some() {
        app.core.whatsapp.drafting.insert(chat.to_string());
        app.core.whatsapp.drafted_at.insert(chat.to_string(), Instant::now());
    }
}

/// The AI's draft for `chat` (or why there is none): its toast shows it with "🤖 Send"; the chat's
/// input gets it too when the user hasn't started a message there.
pub fn drafted(app: &mut App, chat: &str, r: Result<String, String>) {
    app.core.whatsapp.drafting.remove(chat);
    let text = match r {
        Ok(t) if !t.trim().is_empty() => t,
        Ok(_) => return,
        Err(e) => {
            eprintln!("luneod: whatsapp draft: {e}");
            return;
        }
    };
    // Answered or read meanwhile: the toast is gone, so is the reason for a draft.
    let Some(m) = app.core.whatsapp.toast_msg.get(chat).cloned() else { return };
    let Some(c) = app.core.whatsapp.chats.iter().find(|c| c.id == chat).cloned() else { return };
    if c.preview_mine {
        return;
    }
    app.core.whatsapp.ai_drafts.insert(chat.to_string(), text.clone());
    // Into the chat's input too, unless the user started a message there.
    send(app, json!({ "cmd": "draft", "chat": chat, "text": text, "ai": true, "if_empty": true }), Pend::Other);
    eprintln!("luneod: whatsapp: reply draft ready ({} chars)", text.chars().count());
    show_toast(app, &c, &m, Some(&text));
    changed(app);
}

/// Whether `text` is an AI draft for `chat` the user sends unchanged.
pub fn is_ai_text(app: &App, chat: &str, text: &str) -> bool {
    let t = text.trim();
    app.core.whatsapp.ai_drafts.get(chat).is_some_and(|d| d.trim() == t)
}

/// Sends a message; one the AI wrote (unchanged) starts with 🤖 when `[whatsapp] mark_ai` is on.
pub fn send_reply(app: &mut App, chat: &str, text: &str) -> Result<(), String> {
    let ai = is_ai_text(app, chat, text);
    app.core.whatsapp.ai_drafts.remove(chat);
    app.core.whatsapp.toast_msg.remove(chat);
    if ai && app.core.config.whatsapp.mark_ai && !text.trim_start().starts_with('🤖') {
        send_text(app, chat, &format!("🤖 {}", text.trim()))
    } else {
        send_text(app, chat, text)
    }
}

/// A toast action of ours (`notify::invoke`): true when it was a WhatsApp toast.
pub fn action(app: &mut App, nid: u32, key: &str) -> bool {
    let Some(chat) = app.core.whatsapp.toasts.remove(&nid) else { return false };
    match key {
        "send_ai" => {
            // The user's click is the confirmation; without a draft (stale) it only opens the chat.
            match app.core.whatsapp.ai_drafts.get(&chat).cloned() {
                Some(d) => {
                    if let Err(e) = send_reply(app, &chat, &d) {
                        eprintln!("luneod: whatsapp: {e}");
                    } else {
                        // Out of the chat's input again, if it is still there unchanged.
                        send(app, json!({ "cmd": "draft", "chat": chat, "text": "", "if_text": d }), Pend::Other);
                    }
                    mark_read(app, &chat);
                }
                None => crate::chats::open(app, Some(&chat)),
            }
        }
        "read" => {
            app.core.whatsapp.toast_msg.remove(&chat);
            mark_read(app, &chat)
        }
        _ => {
            crate::chats::open(app, Some(&chat));
        }
    }
    true
}

/// An inline reply to one of our toasts (`notify::reply`): true when it was ours.
pub fn toast_reply(app: &mut App, nid: u32, text: &str) -> bool {
    let Some(chat) = app.core.whatsapp.toasts.remove(&nid) else { return false };
    if let Err(e) = send_reply(app, &chat, text) {
        eprintln!("luneod: whatsapp reply: {e}");
    }
    mark_read(app, &chat);
    true
}

/// For introspect: no names or texts, counts only.
pub fn state(app: &App) -> Json {
    let w = &app.core.whatsapp;
    json!({
        "enabled": app.core.config.whatsapp.enabled,
        "status": w.status,
        "running": w.link.is_some(),
        "viewing": w.viewing.len(),
        "chats": w.chats.len(),
        "unread": unread(app),
        "qr": w.qr.as_ref().map(|q| q.until.saturating_duration_since(Instant::now()).as_secs()),
        "history": { "chunks": w.history.0, "chats": w.history.1, "messages": w.history.2 },
        "store": w.store,
        "stored": { "chats": w.stored.0, "messages": w.stored.1 },
        "transcribing": w.transcribing.len(),
        "control": crate::chatctl::state(app),
        "drafts": { "on": app.core.config.whatsapp.drafts, "waiting": app.core.whatsapp.ai_drafts.len(), "asking": app.core.whatsapp.drafting.len() },
        "error": w.error,
    })
}
