//! WhatsApp (B-116, SPEC 2026-12-11, docs/b116-whatsapp.md): luneod drives `luneo-wa`, a linked device on the
//! user's account, over JSON lines. It runs only while `[whatsapp] enabled` (set by Setup → WhatsApp after the
//! risk note); a guest luneod runs it with `--demo` (invented chats, no network). Chat contents stay in memory
//! here and are never logged.

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;
use std::process::{ChildStdin, Stdio};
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

/// A message of the open chat.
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

/// The chat shown in the Chats mode.
#[derive(Debug, Clone, Default)]
pub struct Open {
    pub chat: String,
    pub msgs: Vec<Msg>,
    pub loading: bool,
    /// All older messages are loaded.
    pub complete: bool,
    /// Asking the phone for messages older than the stored ones.
    pub phone: Phone,
    /// The request for an older page in flight: a reload answering meanwhile must not end `loading`.
    older_req: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Phone {
    #[default]
    Idle,
    /// Asked; the answer (a history chunk) may take a while or never come (phone offline).
    Asking,
    /// Answered with messages: they are being read from the store (don't ask again for this load).
    Got,
    /// Didn't answer, or had nothing older.
    Silent,
}

/// How long to wait for the phone's answer.
const PHONE_WAIT: Duration = Duration::from_secs(30);

/// A pairing code on screen.
#[derive(Debug, Clone)]
pub struct Qr {
    pub code: String,
    pub until: Instant,
}

enum Pend {
    Chats,
    Open(String, bool),
    Send(String),
    /// A file sent: (chat, file) to put back when it fails; None for a voice message.
    SendFile(Option<(String, PathBuf)>),
    Thumb(String),
    Media(String),
    /// A voice message downloaded for its transcript: (chat, id).
    Voice(String, String),
    /// Older messages asked from the phone.
    History(String),
    /// An image downloaded to show in place of the missing thumbnail.
    Preview(String),
    /// Media for the panel's viewer.
    View(String),
    /// Recent messages of a chat for an AI reply draft.
    Draft(String),
    Unlink,
    /// A C1 message action (react, revoke, delete, forward): what failed, for the notification.
    Act(&'static str),
    Other,
}

struct Helper {
    pid: u32,
    stdin: Option<ChildStdin>,
    buf: Vec<u8>,
    token: Option<RegistrationToken>,
    /// Commands not written yet (the pipe was full) and the source waiting until it takes more.
    out: Vec<u8>,
    out_token: Option<RegistrationToken>,
}

#[derive(Default)]
pub struct State {
    helper: Option<Helper>,
    /// unlinked, linking, paired, connecting, connected, disconnected, logged_out, pair_failed, qr_expired,
    /// outdated; "off" while not enabled; "failed" when luneo-wa keeps crashing.
    pub status: String,
    pub own_chat: String,
    pub chats: Vec<Chat>,
    pub open: Option<Open>,
    pub qr: Option<Qr>,
    /// History loaded since linking: chunks, chats, messages.
    pub history: (u32, u32, u32),
    /// Stored chats/messages and the oldest message's time.
    pub stored: (u32, u32, i64),
    pub error: Option<String>,
    /// The store's encryption as luneo-wa reports it (`store` in its status: encrypted, keyring, locked …).
    pub store: Json,
    /// Thumbnail files by message id.
    pub thumbs: HashMap<String, PathBuf>,
    /// Downloaded images by message id: shown instead of the (tiny, blurry) thumbnail.
    pub full: HashMap<String, PathBuf>,
    /// Every media file luneo has locally (viewed, dragged, sent), by message id: drags and copies use it.
    pub files: HashMap<String, PathBuf>,
    /// Downloads running for those (viewer or a drag).
    pub fetching: std::collections::HashSet<String>,
    /// Toasts by notification id → chat.
    toasts: HashMap<u32, String>,
    /// Per chat: the message its toast shows (to show it again with a draft).
    toast_msg: HashMap<String, Msg>,
    /// AI reply drafts per chat, waiting for the user's click (M17b).
    pub ai_drafts: HashMap<String, String>,
    drafting: std::collections::HashSet<String>,
    drafted_at: HashMap<String, Instant>,
    crashes: Vec<Instant>,
    next: u64,
    pending: HashMap<u64, Pend>,
    /// Text of sends that are still on their way, per chat (shown greyed).
    pub sending: Vec<(u64, String, String)>,
    /// Voice messages being transcribed, and those that failed (not tried again this session).
    pub transcribing: std::collections::HashSet<String>,
    transcribe_failed: std::collections::HashSet<String>,
    /// Images without WhatsApp's inline thumbnail (history sync leaves it out): downloads in flight, and
    /// those that failed (not tried again this session).
    previews: std::collections::HashSet<String>,
    preview_failed: std::collections::HashSet<String>,
}

const CRASH_WINDOW: Duration = Duration::from_secs(60);
const CRASH_LIMIT: usize = 4;
/// luneo-wa's exit code for "start me again" (crates/wa: the locked store's key became available).
const EXIT_RESTART: i32 = 75;

fn binary() -> PathBuf {
    if let Some(p) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo-wa")))
        && p.exists()
    {
        return p;
    }
    PathBuf::from("luneo-wa")
}

pub fn running(app: &App) -> bool {
    app.core.whatsapp.helper.is_some()
}

/// Linked and connected.
pub fn connected(app: &App) -> bool {
    app.core.whatsapp.status == "connected"
}

/// Starts luneo-wa when WhatsApp is on (luneod start).
pub fn start(app: &mut App) {
    sync(app);
}

/// Follows `[whatsapp] enabled`: starts or stops luneo-wa.
pub fn sync(app: &mut App) {
    let on = app.core.config.whatsapp.enabled;
    if on && !running(app) {
        if let Err(e) = spawn(app) {
            eprintln!("luneod: {e}");
            app.core.whatsapp.error = Some(e);
        }
    } else if !on && running(app) {
        stop(app);
        let w = &mut app.core.whatsapp;
        w.status = "off".into();
        w.chats.clear();
        w.open = None;
        w.qr = None;
    } else if !on {
        app.core.whatsapp.status = "off".into();
    }
    changed(app);
}

fn spawn(app: &mut App) -> Result<(), String> {
    let mut cmd = crate::spawn::command(binary());
    if crate::guest() {
        // A guest shares HOME with the user: never open the real account there.
        // LUNEO_WA_DEMO_UNLINKED: the demo starts unlinked, to test the Setup page's linking.
        cmd.arg(if std::env::var_os("LUNEO_WA_DEMO_UNLINKED").is_some() { "--demo-unlinked" } else { "--demo" });
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    // Children must not inherit our blocked signal mask (calloop Signals blocks SIGTERM …).
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("luneo-wa: {e}"))?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or("luneo-wa: no stdout")?;
    // Writes never block the event loop: a stalled luneo-wa only makes the queue grow (`flush_out`).
    if let Some(s) = &stdin {
        // SAFETY: fcntl on an fd we own.
        unsafe {
            let fd = s.as_raw_fd();
            let fl = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
    }
    // SAFETY: fcntl on an fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    let token = app
        .handle()
        .insert_source(Generic::new(stdout, Interest::READ, CMode::Level), move |_, out, app: &mut App| {
            let mut chunk = [0u8; 16384];
            loop {
                // SAFETY: read into a local buffer from the fd we own.
                let n = unsafe { libc::read(out.as_fd().as_raw_fd(), chunk.as_mut_ptr() as *mut _, chunk.len()) };
                if n > 0 {
                    if let Some(h) = app.core.whatsapp.helper.as_mut().filter(|h| h.pid == pid) {
                        h.buf.extend_from_slice(&chunk[..n as usize]);
                    }
                    continue;
                }
                lines(app);
                return Ok(if n == 0 { PostAction::Remove } else { PostAction::Continue });
            }
        })
        .map_err(|e| format!("luneo-wa output: {e}"))?;
    let _ = crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, code| exited(app, pid, code))));
    let w = &mut app.core.whatsapp;
    w.helper = Some(Helper { pid, stdin, buf: Vec::new(), token: Some(token), out: Vec::new(), out_token: None });
    w.status = "starting".into();
    w.error = None;
    Ok(())
}

/// luneo-wa ended or was stopped: nothing it was asked for will answer any more. Without this, the
/// capped in-flight sets stay full and no preview, transcript or media download starts again.
fn drop_in_flight(app: &mut App) {
    let w = &mut app.core.whatsapp;
    w.pending.clear();
    w.sending.clear();
    w.previews.clear();
    w.transcribing.clear();
    if let Some(o) = w.open.as_mut() {
        o.older_req = None;
        o.loading = false;
    }
    for id in std::mem::take(&mut w.fetching) {
        crate::chatview::loaded(app, &id, Err("WhatsApp stopped".into()));
    }
}

fn stop(app: &mut App) {
    let Some(h) = app.core.whatsapp.helper.take() else { return };
    drop_in_flight(app);
    if let Some(t) = h.out_token {
        app.handle().remove(t);
    }
    // Closing stdin ends luneo-wa cleanly; SIGTERM in case it hangs.
    drop(h.stdin);
    // SAFETY: plain kill of our own child.
    unsafe { libc::kill(h.pid as libc::pid_t, libc::SIGTERM) };
    if let Some(t) = h.token {
        app.handle().remove(t);
    }
}

fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    if app.core.whatsapp.helper.as_ref().is_none_or(|h| h.pid != pid) {
        return;
    }
    lines(app);
    if let Some(h) = app.core.whatsapp.helper.take() {
        for t in [h.token, h.out_token].into_iter().flatten() {
            app.handle().remove(t);
        }
    }
    drop_in_flight(app);
    let w = &mut app.core.whatsapp;
    if !app.core.config.whatsapp.enabled {
        return;
    }
    // The keyring was unlocked while the store waited for its key: start again at once, no crash.
    if code == Some(EXIT_RESTART) {
        eprintln!("luneod: luneo-wa restarts (store key available)");
        sync(app);
        return;
    }
    eprintln!("luneod: luneo-wa ended ({})", code.map_or("signal".into(), |c| format!("exit {c}")));
    w.crashes.retain(|t| t.elapsed() < CRASH_WINDOW);
    w.crashes.push(Instant::now());
    if w.crashes.len() >= CRASH_LIMIT {
        w.status = "failed".into();
        w.error = Some("luneo-wa keeps ending; see `journalctl --user -u luneod`".into());
        changed(app);
        return;
    }
    let delay = Duration::from_secs(2 * w.crashes.len() as u64);
    let _ = app.handle().insert_source(Timer::from_duration(delay), |_, _, app: &mut App| {
        sync(app);
        TimeoutAction::Drop
    });
}

/// Sends a command; returns its request id.
fn send(app: &mut App, mut cmd: Json, pend: Pend) -> Option<u64> {
    let w = &mut app.core.whatsapp;
    let h = w.helper.as_mut()?;
    w.next += 1;
    let req = w.next;
    cmd["req"] = json!(req);
    h.stdin.as_ref()?;
    h.out.extend_from_slice(format!("{cmd}\n").as_bytes());
    w.pending.insert(req, pend);
    flush_out(app);
    Some(req)
}

/// Writes queued commands to luneo-wa as far as its pipe takes them; the rest waits for the pipe to
/// become writable (a blocking write would stop the whole desktop while luneo-wa is stuck).
fn flush_out(app: &mut App) {
    let Some(h) = app.core.whatsapp.helper.as_mut() else { return };
    let Some(s) = h.stdin.as_mut() else {
        h.out.clear();
        return;
    };
    while !h.out.is_empty() {
        match s.write(&h.out) {
            Ok(0) => break,
            Ok(n) => {
                h.out.drain(..n);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => {
                // luneo-wa is gone: its exit handler clears what waited for answers.
                eprintln!("luneod: writing to luneo-wa: {e}");
                h.out.clear();
                return;
            }
        }
    }
    if h.out.is_empty() || h.out_token.is_some() {
        return;
    }
    let Ok(fd) = s.as_fd().try_clone_to_owned() else { return };
    let pid = h.pid;
    let t = app
        .handle()
        .insert_source(Generic::new(fd, Interest::WRITE, CMode::Level), move |_, _, app: &mut App| {
            if let Some(h) = app.core.whatsapp.helper.as_mut().filter(|h| h.pid == pid) {
                h.out_token = None;
                flush_out(app);
            }
            Ok(PostAction::Remove)
        })
        .ok();
    if let Some(h) = app.core.whatsapp.helper.as_mut() {
        h.out_token = t;
    }
}

fn lines(app: &mut App) {
    loop {
        let Some(h) = app.core.whatsapp.helper.as_mut() else { return };
        let Some(i) = h.buf.iter().position(|&b| b == b'\n') else { return };
        let line: Vec<u8> = h.buf.drain(..=i).collect();
        let Ok(v) = serde_json::from_slice::<Json>(&line) else { continue };
        event(app, v);
    }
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
                w.open = None;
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
        // The phone answered `history`: read the new older messages from the store.
        "older" => {
            let chat = v["chat"].as_str().unwrap_or("");
            let n = v["count"].as_u64().unwrap_or(0);
            let Some(o) = app.core.whatsapp.open.as_mut().filter(|o| o.chat == chat && o.phone == Phone::Asking) else { return };
            if n == 0 {
                o.phone = Phone::Silent;
                o.complete = true;
                changed(app);
            } else {
                o.phone = Phone::Got;
                o.complete = false;
                older(app);
            }
        }
        "chats_changed" => load_chats(app),
        "chat" => {
            if let Ok(c) = serde_json::from_value::<Chat>(v["chat"].clone()) {
                upsert(app, c);
                changed(app);
            }
        }
        "msg" => {
            let Ok(m) = serde_json::from_value::<Msg>(v["msg"].clone()) else { return };
            let viewing = app.core.whatsapp.open.as_ref().is_some_and(|o| o.chat == m.chat)
                && viewing_chats(app)
                && app.ui.chats.focus == crate::chats::Focus::Chat;
            if let Some(o) = app.core.whatsapp.open.as_mut().filter(|o| o.chat == m.chat) {
                if let Some(old) = o.msgs.iter_mut().find(|x| x.id == m.id) {
                    *old = m.clone();
                } else {
                    o.msgs.push(m.clone());
                }
            }
            if m.mine {
                // Answered (here or on the phone): a waiting draft is stale.
                app.core.whatsapp.ai_drafts.remove(&m.chat);
                app.core.whatsapp.toast_msg.remove(&m.chat);
            } else {
                if viewing {
                    // Read where the user is looking: receipts follow the setting.
                    read(app, &m.chat, true);
                } else {
                    toast(app, &m);
                }
            }
            if m.thumb {
                want_thumb(app, &m.chat, &m.id);
            }
            if m.kind == "voice" && !m.deleted {
                transcribe(app, &m.chat, &m.id);
            }
            if m.kind == "image" && m.media && !m.deleted && viewing {
                want_preview(app, &m.chat, &m.id);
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
            if let Some(o) = app.core.whatsapp.open.as_mut().filter(|o| o.chat == m.chat)
                && let Some(old) = o.msgs.iter_mut().find(|x| x.id == m.id)
            {
                *old = m;
            }
            changed(app);
        }
        // C1: deleted for me (here, on the phone or another device).
        "deleted" => {
            let (chat, id) = (v["chat"].as_str().unwrap_or(""), v["id"].as_str().unwrap_or(""));
            if let Some(o) = app.core.whatsapp.open.as_mut().filter(|o| o.chat == chat) {
                o.msgs.retain(|m| m.id != id);
            }
            changed(app);
        }
        "changed" | "receipt" => {
            // An edit/revoke/reaction or receipts in a chat: reload it if it is open.
            let chat = v["chat"].as_str().unwrap_or("").to_string();
            if app.core.whatsapp.open.as_ref().is_some_and(|o| o.chat == chat) {
                if let (Some(ids), Some(s)) = (v["ids"].as_array(), v["status"].as_u64()) {
                    if let Some(o) = app.core.whatsapp.open.as_mut() {
                        for m in o.msgs.iter_mut().filter(|m| ids.iter().any(|i| i.as_str() == Some(&m.id))) {
                            m.status = m.status.max(s as u8);
                        }
                    }
                } else {
                    reload_open(app);
                }
                changed(app);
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
            crate::palette::whatsapp_changed(app);
        }
        Pend::Open(chat, older) if ok => {
            let msgs: Vec<Msg> = serde_json::from_value(v["messages"].clone()).unwrap_or_default();
            let thumbs: Vec<(String, String)> = msgs.iter().filter(|m| m.thumb).map(|m| (m.chat.clone(), m.id.clone())).collect();
            let mut ask_phone = false;
            if let Some(o) = app.core.whatsapp.open.as_mut().filter(|o| o.chat == chat) {
                if older {
                    o.older_req = None;
                }
                if o.older_req.is_none() {
                    o.loading = false;
                }
                o.complete = msgs.is_empty() || (older && msgs.len() < OLDER as usize);
                // The store has no older ones: the phone may (once per scroll to the top).
                if o.complete && older && !o.msgs.is_empty() {
                    match o.phone {
                        Phone::Idle => ask_phone = true,
                        Phone::Got => o.phone = Phone::Idle,
                        Phone::Asking | Phone::Silent => {}
                    }
                    o.complete = o.phone == Phone::Silent;
                }
                if older {
                    // Older ones in front; a message both have (same second at the edge) only once.
                    let have: std::collections::HashSet<&str> = o.msgs.iter().map(|m| m.id.as_str()).collect();
                    let mut v: Vec<Msg> = msgs.into_iter().filter(|m| !have.contains(m.id.as_str())).collect();
                    v.append(&mut o.msgs);
                    o.msgs = v;
                } else {
                    // A reload answers with the newest ones: older ones loaded meanwhile stay in front.
                    let new: std::collections::HashSet<&str> = msgs.iter().map(|m| m.id.as_str()).collect();
                    let edge = msgs.first().map(|m| m.ts);
                    let mut v: Vec<Msg> = match edge {
                        Some(ts) => o.msgs.iter().filter(|m| m.ts <= ts && !new.contains(m.id.as_str())).cloned().collect(),
                        None => Vec::new(),
                    };
                    drop(new);
                    v.extend(msgs);
                    o.msgs = v;
                }
            }
            for (c, id) in thumbs {
                want_thumb(app, &c, &id);
            }
            want_transcripts(app);
            want_previews(app);
            if ask_phone {
                ask_older(app, &chat);
            }
            changed(app);
        }
        Pend::History(chat) => {
            if !ok {
                eprintln!("luneod: whatsapp older messages: {}", v["error"].as_str().unwrap_or("failed"));
                if let Some(o) = app.core.whatsapp.open.as_mut().filter(|o| o.chat == chat) {
                    o.phone = Phone::Silent;
                    o.complete = true;
                }
                changed(app);
            }
        }
        // Logged out and wiped: luneo-wa has nothing left to do.
        Pend::Draft(chat) if ok => {
            let msgs: Vec<Msg> = serde_json::from_value(v["messages"].clone()).unwrap_or_default();
            if !crate::chats::draft_for(app, &chat, &msgs) {
                app.core.whatsapp.drafting.remove(&chat);
            }
        }
        Pend::Draft(chat) => {
            app.core.whatsapp.drafting.remove(&chat);
        }
        Pend::Unlink if ok => {
            let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": "whatsapp.enabled", "value": false }) };
            if let Err(e) = crate::actions::run(app, call, false, false, true) {
                eprintln!("luneod: whatsapp: {}", e.message);
            }
        }
        Pend::SendFile(back) => {
            app.core.whatsapp.sending.retain(|(r, _, _)| *r != req);
            if ok {
                if let (Some(id), Some(p)) = (v["id"].as_str(), v["path"].as_str()) {
                    app.core.whatsapp.files.insert(id.to_string(), PathBuf::from(p));
                    if v["kind"].as_str() == Some("image") {
                        app.core.whatsapp.full.insert(id.to_string(), PathBuf::from(p));
                    }
                }
            } else {
                let e = v["error"].as_str().unwrap_or("failed").to_string();
                app.core.whatsapp.error = Some(format!("send: {e}"));
                eprintln!("luneod: whatsapp sending a file failed: {e}");
                let what = match back {
                    Some((chat, f)) => {
                        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        crate::chats::send_failed(app, &chat, f, &e);
                        format!("{name}: {e}")
                    }
                    None => format!("voice message: {e}"),
                };
                crate::notify::notify(
                    app,
                    crate::notify::Request {
                        app: "WhatsApp".into(),
                        summary: "File not sent".into(),
                        body: crate::notify::markup::escape(&what),
                        icon: "dialog-warning".into(),
                        ..Default::default()
                    },
                );
            }
            changed(app);
        }
        Pend::Send(chat) => {
            app.core.whatsapp.sending.retain(|(r, _, _)| *r != req);
            if !ok {
                let e = v["error"].as_str().unwrap_or("failed").to_string();
                app.core.whatsapp.error = Some(format!("send: {e}"));
                eprintln!("luneod: whatsapp send failed: {e}");
                crate::notify::notify(
                    app,
                    crate::notify::Request {
                        app: "WhatsApp".into(),
                        summary: "Message not sent".into(),
                        body: crate::notify::markup::escape(&e),
                        icon: "dialog-warning".into(),
                        ..Default::default()
                    },
                );
            }
            let _ = chat;
            changed(app);
        }
        Pend::Act(what) => {
            if !ok {
                let e = v["error"].as_str().unwrap_or("failed").to_string();
                eprintln!("luneod: whatsapp {what} failed: {e}");
                crate::notify::notify(
                    app,
                    crate::notify::Request {
                        app: "WhatsApp".into(),
                        summary: format!("Couldn't {what}"),
                        body: crate::notify::markup::escape(&e),
                        icon: "dialog-warning".into(),
                        ..Default::default()
                    },
                );
            }
        }
        Pend::Preview(id) => {
            app.core.whatsapp.previews.remove(&id);
            match v["path"].as_str().filter(|_| ok) {
                Some(p) => {
                    app.core.whatsapp.full.insert(id, PathBuf::from(p));
                }
                None => {
                    eprintln!("luneod: whatsapp image preview: {}", v["error"].as_str().unwrap_or("failed"));
                    app.core.whatsapp.preview_failed.insert(id);
                }
            }
            // The next ones of the open chat (at most 6 at a time).
            want_previews(app);
            changed(app);
        }
        Pend::Thumb(id) if ok => {
            if let Some(p) = v["path"].as_str() {
                app.core.whatsapp.thumbs.insert(id, PathBuf::from(p));
                changed(app);
            }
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
                        Ok(t) if !t.trim().is_empty() => {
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
        Pend::View(id) => {
            app.core.whatsapp.fetching.remove(&id);
            let r = v["path"].as_str().filter(|_| ok).map(PathBuf::from).ok_or_else(|| v["error"].as_str().unwrap_or("download failed").to_string());
            if let Ok(p) = &r {
                app.core.whatsapp.files.insert(id.clone(), p.clone());
                crate::chats::fetched(app, &id);
            }
            crate::chatview::loaded(app, &id, r);
        }
        Pend::Media(id) => {
            if let Some(p) = v["path"].as_str().filter(|_| ok) {
                let _ = crate::spawn::spawn(app, &["xdg-open".to_string(), p.to_string()], None);
            } else {
                eprintln!("luneod: whatsapp media {id}: {}", v["error"].as_str().unwrap_or("failed"));
            }
        }
        _ => {
            if !ok && let Some(e) = v["error"].as_str() {
                app.core.whatsapp.error = Some(e.to_string());
                changed(app);
            }
        }
    }
}

fn want_thumb(app: &mut App, chat: &str, id: &str) {
    if app.core.whatsapp.thumbs.contains_key(id) {
        return;
    }
    send(app, json!({ "cmd": "thumb", "chat": chat, "id": id }), Pend::Thumb(id.to_string()));
}

/// Downloads an image to show it sharp (scaled) in the chat; until then the thumbnail shows.
fn want_preview(app: &mut App, chat: &str, id: &str) {
    let w = &app.core.whatsapp;
    if w.full.contains_key(id) || w.previews.contains(id) || w.preview_failed.contains(id) || w.previews.len() >= 6 {
        return;
    }
    app.core.whatsapp.previews.insert(id.to_string());
    if send(app, json!({ "cmd": "media", "chat": chat, "id": id }), Pend::Preview(id.to_string())).is_none() {
        app.core.whatsapp.previews.remove(id);
    }
}

/// The open chat's newest images without a thumbnail.
fn want_previews(app: &mut App) {
    let Some(o) = app.core.whatsapp.open.as_ref() else { return };
    let chat = o.chat.clone();
    let ids: Vec<String> = o
        .msgs
        .iter()
        .rev()
        .filter(|m| m.kind == "image" && m.media && !m.deleted)
        .take(12)
        .map(|m| m.id.clone())
        .collect();
    for id in ids {
        want_preview(app, &chat, &id);
    }
}

fn load_chats(app: &mut App) {
    send(app, json!({ "cmd": "chats", "limit": 400 }), Pend::Chats);
}

const FIRST: u32 = 80;
const OLDER: u32 = 80;

fn reload_open(app: &mut App) {
    let Some(chat) = app.core.whatsapp.open.as_ref().map(|o| o.chat.clone()) else { return };
    let n = app.core.whatsapp.open.as_ref().map_or(FIRST, |o| (o.msgs.len() as u32).max(FIRST));
    send(app, json!({ "cmd": "open", "chat": chat, "limit": n }), Pend::Open(chat, false));
}

/// The Chats mode is on screen.
pub fn viewing_chats(app: &App) -> bool {
    crate::pages::is_open(app, crate::palette::Mode::Chats)
        || (crate::card::is_open(app) && app.ui.pal.open.as_ref().is_some_and(|p| p.mode == crate::palette::Mode::Chats))
}

/// Shows a chat (Chats mode): loads its newest messages. Read receipts go with `read`.
pub fn open(app: &mut App, chat: &str, read: bool) {
    let same = app.core.whatsapp.open.as_ref().is_some_and(|o| o.chat == chat);
    if !same {
        app.core.whatsapp.open = Some(Open { chat: chat.to_string(), loading: true, ..Default::default() });
        send(app, json!({ "cmd": "open", "chat": chat, "limit": FIRST }), Pend::Open(chat.to_string(), false));
    }
    if read {
        mark_read(app, chat);
    }
    changed(app);
}

/// Loads older messages of the open chat.
pub fn older(app: &mut App) {
    let Some(o) = app.core.whatsapp.open.as_mut() else { return };
    if o.loading || o.complete {
        return;
    }
    let Some((first, first_id)) = o.msgs.first().map(|m| (m.ts, m.id.clone())) else { return };
    o.loading = true;
    let chat = o.chat.clone();
    // before_id: messages of the same second as the oldest one shown aren't skipped.
    let cmd = json!({ "cmd": "open", "chat": chat, "limit": OLDER, "before": first, "before_id": first_id });
    let req = send(app, cmd, Pend::Open(chat, true));
    if let Some(o) = app.core.whatsapp.open.as_mut() {
        o.older_req = req;
        // Nothing sent (luneo-wa gone): don't stay "loading" for ever.
        o.loading = req.is_some();
    }
}

fn ask_older(app: &mut App, chat: &str) {
    if !connected(app) {
        if let Some(o) = app.core.whatsapp.open.as_mut() {
            o.phone = Phone::Silent;
        }
        return;
    }
    if send(app, json!({ "cmd": "history", "chat": chat }), Pend::History(chat.to_string())).is_none() {
        return;
    }
    if let Some(o) = app.core.whatsapp.open.as_mut() {
        o.phone = Phone::Asking;
        o.complete = false;
    }
    let chat = chat.to_string();
    let _ = app.handle().insert_source(Timer::from_duration(PHONE_WAIT), move |_, _, app: &mut App| {
        if let Some(o) = app.core.whatsapp.open.as_mut().filter(|o| o.chat == chat && o.phone == Phone::Asking) {
            o.phone = Phone::Silent;
            o.complete = true;
            changed(app);
        }
        TimeoutAction::Drop
    });
}

/// Marks a chat read (sends receipts unless the user turned them off).
pub fn mark_read(app: &mut App, chat: &str) {
    read(app, chat, false);
}

/// `fresh`: a message just arrived in the chat the user looks at (the list doesn't count it yet).
fn read(app: &mut App, chat: &str, fresh: bool) {
    let unread = app.core.whatsapp.chats.iter().find(|c| c.id == chat).is_some_and(|c| c.unread > 0);
    if !unread && !fresh {
        return;
    }
    if let Some(c) = app.core.whatsapp.chats.iter_mut().find(|c| c.id == chat) {
        c.unread = 0;
    }
    let receipts = app.core.config.whatsapp.read_receipts;
    send(app, json!({ "cmd": "read", "chat": chat, "receipts": receipts }), Pend::Other);
    // Its toasts are answered.
    let nids: Vec<u32> = app.core.whatsapp.toasts.iter().filter(|(_, c)| c.as_str() == chat).map(|(n, _)| *n).collect();
    for n in nids {
        app.core.whatsapp.toasts.remove(&n);
        crate::notify::close(app, n, crate::notify::DISMISSED);
    }
}

/// Sends a text to a chat.
/// Sends a file (image, video, audio or document) with an optional caption.
pub fn send_file(app: &mut App, chat: &str, path: &std::path::Path, caption: &str) -> Result<(), String> {
    if !running(app) {
        return Err("WhatsApp is off".into());
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let req = send(app, json!({ "cmd": "send_file", "chat": chat, "path": path, "caption": caption }), Pend::SendFile(Some((chat.to_string(), path.to_path_buf()))))
        .ok_or("luneo-wa does not answer")?;
    let shown = if caption.is_empty() { format!("📎 {name}") } else { format!("📎 {name}\n{caption}") };
    app.core.whatsapp.sending.push((req, chat.to_string(), shown));
    changed(app);
    Ok(())
}

/// Sends a recorded clip as a voice note (luneo-wa encodes it).
pub fn send_voice(app: &mut App, chat: &str, path: &std::path::Path, len: std::time::Duration) -> Result<(), String> {
    if !running(app) {
        return Err("WhatsApp is off".into());
    }
    let req = send(app, json!({ "cmd": "send_file", "chat": chat, "path": path, "voice": true }), Pend::SendFile(None))
        .ok_or("luneo-wa does not answer")?;
    let s = len.as_secs();
    app.core.whatsapp.sending.push((req, chat.to_string(), format!("🎤 {}:{:02}", s / 60, s % 60)));
    changed(app);
    Ok(())
}

pub fn send_text(app: &mut App, chat: &str, text: &str) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("empty message".into());
    }
    if !running(app) {
        return Err("WhatsApp is off".into());
    }
    let req = send(app, json!({ "cmd": "send", "chat": chat, "text": text }), Pend::Send(chat.to_string())).ok_or("luneo-wa does not answer")?;
    app.core.whatsapp.sending.push((req, chat.to_string(), text.to_string()));
    changed(app);
    Ok(())
}

/// C1: a reaction to a message (empty emoji: remove the own one).
pub fn react(app: &mut App, chat: &str, id: &str, emoji: &str) -> Result<(), String> {
    act(app, json!({ "cmd": "react", "chat": chat, "id": id, "emoji": emoji }), "react")
}

/// C1: delete a message for everyone (own messages) or only here and on the phone (`for_me`).
pub fn delete(app: &mut App, chat: &str, id: &str, for_me: bool) -> Result<(), String> {
    let (cmd, what) = if for_me { ("delete", "delete the message") } else { ("revoke", "delete the message for everyone") };
    act(app, json!({ "cmd": cmd, "chat": chat, "id": id }), what)
}

/// C1: forward a message to other chats.
pub fn forward(app: &mut App, chat: &str, id: &str, to: &[String]) -> Result<(), String> {
    if to.is_empty() {
        return Err("no chat chosen".into());
    }
    act(app, json!({ "cmd": "forward", "chat": chat, "id": id, "to": to }), "forward the message")
}

fn act(app: &mut App, cmd: Json, what: &'static str) -> Result<(), String> {
    if !running(app) {
        return Err("WhatsApp is off".into());
    }
    send(app, cmd, Pend::Act(what)).ok_or("luneo-wa does not answer")?;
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
    w.open = None;
    w.thumbs.clear();
    changed(app);
    Ok(())
}

/// Transcribes a voice message (downloads it, then the dictation service) unless it is done or failed.
fn transcribe(app: &mut App, chat: &str, id: &str) {
    let w = &app.core.whatsapp;
    if !app.core.config.whatsapp.transcribe || w.transcribing.contains(id) || w.transcribe_failed.contains(id) || w.transcribing.len() >= 8 {
        return;
    }
    app.core.whatsapp.transcribing.insert(id.to_string());
    if send(app, json!({ "cmd": "media", "chat": chat, "id": id }), Pend::Voice(chat.to_string(), id.to_string())).is_none() {
        app.core.whatsapp.transcribing.remove(id);
    }
}

/// The open chat's newest voice messages without a transcript.
fn want_transcripts(app: &mut App) {
    let Some(o) = app.core.whatsapp.open.as_ref() else { return };
    let chat = o.chat.clone();
    let ids: Vec<String> =
        o.msgs.iter().rev().filter(|m| m.kind == "voice" && !m.deleted && m.transcript.is_empty()).take(8).map(|m| m.id.clone()).collect();
    for id in ids {
        transcribe(app, &chat, &id);
    }
}

/// Downloads a media message for the panel's viewer or a drag (`chatview::loaded` gets the
/// file); a file luneo has already is used at once, a running download is waited for.
pub fn fetch_media(app: &mut App, chat: &str, id: &str) {
    if let Some(p) = local_file(app, id) {
        return crate::chatview::loaded(app, id, Ok(p));
    }
    if app.core.whatsapp.fetching.contains(id) {
        return;
    }
    if send(app, json!({ "cmd": "media", "chat": chat, "id": id }), Pend::View(id.to_string())).is_none() {
        crate::chatview::loaded(app, id, Err("WhatsApp isn't running".into()));
    } else {
        app.core.whatsapp.fetching.insert(id.to_string());
    }
}

/// The media file of a message, if luneo has it on disk.
pub fn local_file(app: &App, id: &str) -> Option<PathBuf> {
    let w = &app.core.whatsapp;
    w.files.get(id).or(w.full.get(id)).filter(|p| p.is_file()).cloned()
}

pub fn open_media(app: &mut App, chat: &str, id: &str) {
    send(app, json!({ "cmd": "media", "chat": chat, "id": id }), Pend::Media(id.to_string()));
}

pub fn chat_name(app: &App, chat: &str) -> String {
    app.core.whatsapp.chats.iter().find(|c| c.id == chat).map(|c| c.name.clone()).unwrap_or_default()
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
    if app.ui.chats.drafts.get(chat).is_none_or(|d| d.trim().is_empty()) {
        app.ui.chats.drafts.insert(chat.to_string(), text.clone());
    }
    eprintln!("luneod: whatsapp: reply draft ready ({} chars)", text.chars().count());
    show_toast(app, &c, &m, Some(&text));
    changed(app);
}

/// Whether `text` is an AI draft for `chat` the user sends unchanged.
pub fn is_ai_text(app: &App, chat: &str, text: &str) -> bool {
    let t = text.trim();
    app.core.whatsapp.ai_drafts.get(chat).is_some_and(|d| d.trim() == t) || app.ui.chats.suggested.as_deref().is_some_and(|s| s.trim() == t)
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
                    } else if app.ui.chats.drafts.get(&chat).is_some_and(|x| x.trim() == d.trim()) {
                        app.ui.chats.drafts.remove(&chat);
                    }
                    mark_read(app, &chat);
                }
                None => crate::palette::open_chat(app, &chat),
            }
        }
        "read" => {
            app.core.whatsapp.toast_msg.remove(&chat);
            mark_read(app, &chat)
        }
        _ => {
            crate::palette::open_chat(app, &chat);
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
        "running": w.helper.as_ref().map(|h| h.pid),
        "chats": w.chats.len(),
        "unread": unread(app),
        "qr": w.qr.as_ref().map(|q| q.until.saturating_duration_since(Instant::now()).as_secs()),
        "open": w.open.as_ref().map(|o| json!({ "messages": o.msgs.len(), "distinct": o.msgs.iter().map(|m| m.id.as_str()).collect::<std::collections::HashSet<_>>().len(), "loading": o.loading, "complete": o.complete, "phone": format!("{:?}", o.phone) })),
        "history": { "chunks": w.history.0, "chats": w.history.1, "messages": w.history.2 },
        "store": w.store,
        "stored": { "chats": w.stored.0, "messages": w.stored.1 },
        "sending": w.sending.len(),
        "transcribing": w.transcribing.len(),
        "previews": { "loading": w.previews.len(), "failed": w.preview_failed.len() },
        "viewer": crate::chatview::state(app),
        "dnd": crate::dnd::state(app),
        "control": crate::chatctl::state(app),
        "drafts": { "on": app.core.config.whatsapp.drafts, "waiting": app.core.whatsapp.ai_drafts.len(), "asking": app.core.whatsapp.drafting.len() },
        "attachments": app.ui.chats.attach.values().map(Vec::len).sum::<usize>(),
        "picked": crate::chats::picked_count(app),
        "text_selection": crate::chatsel::state(app),
        "input": crate::chats::input_state(app),
        "voice": crate::voicenote::state_json(app),
        "error": w.error,
    })
}
