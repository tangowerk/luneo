//! The pipe to luneo-mind (its lines: apps/ai/service/src/main.rs) and a request's desktop half. The service runs as
//! luneod's child while the AI is on and has a provider: its tool calls need no grant (submitting the request was the
//! permission), so nothing else may send them.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::process::{ChildStdin, Stdio};
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, Mode as CMode, PostAction, RegistrationToken};
use luneo_proto::{Call, Class};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::*;
use crate::ipc;
use crate::procid::Proc;

const ID: &str = "ai";
const SERVICE: &str = "luneo-mind";
pub const WINDOW: &str = "luneo-ai";

type Answer = Box<dyn FnOnce(&mut App, Result<Json, String>)>;

#[derive(Default)]
pub struct Ai {
    child: Option<Child>,
    /// The settings and tools it was told last.
    config: String,
    /// Questions to the service that wait for an answer.
    asked: HashMap<u64, Answer>,
    req: u64,
    /// A request the service hasn't taken up yet.
    asking: Option<u64>,
    /// The `claude -p` processes it runs, and the sessions they serve.
    runs: Vec<(Proc, u64)>,
    warm: Json,
    process: Json,
    pub session: Option<Session>,
    /// When the last turn ended (panel:ai_wait tells a request that finished before the wait from none at all).
    pub turn_done: Option<Instant>,
    /// Called once the AI has settled (idle, or waiting for the user's confirmation).
    waiters: Vec<Box<dyn FnOnce(&mut App)>>,
    pub win: super::window::State,
}

struct Child {
    pid: u32,
    since: Instant,
    stdin: Option<ChildStdin>,
    buf: Vec<u8>,
    token: Option<RegistrationToken>,
}

/// A picture for the next question: JPEG, the recognised text for providers without vision, its size.
pub type Picture = (Vec<u8>, Option<String>, (u32, u32));

/// What goes along with a question.
#[derive(Default)]
pub struct Along {
    pub picture: Option<Picture>,
    /// Shown before the question: what was attached.
    pub tags: Vec<String>,
    /// Added to the request.
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Step {
    pub effect: String,
    pub ok: bool,
    /// A change outside luneo's journal (Claude Code's shell and file tools): undo can't revert it.
    pub irreversible: bool,
    /// What the tool returned (Claude Code's own tools), shown folded under the step.
    pub output: Option<String>,
}

impl Step {
    fn json(&self) -> Json {
        json!({ "effect": self.effect, "ok": self.ok, "irreversible": self.irreversible })
    }
}

/// One question and what came of it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Turn {
    pub ask: String,
    pub answer: String,
    pub steps: Vec<Step>,
    pub error: Option<String>,
    pub done: bool,
    /// Who answered: "provider · model".
    pub by: String,
    /// Our number of the request.
    pub req: Option<u64>,
    /// Time to the first text or tool call, and to the end.
    pub first_ms: Option<u64>,
    pub ms: Option<u64>,
}

impl Turn {
    /// "first 0.7 s · 1.1 s" once known.
    fn timing(&self) -> String {
        let f = |ms: u64| format!("{:.1} s", ms as f64 / 1000.0);
        match (self.first_ms, self.ms) {
            (Some(a), Some(b)) => format!("first {} · {}", f(a), f(b)),
            (Some(a), None) => format!("first {}", f(a)),
            (None, Some(b)) => f(b),
            _ => String::new(),
        }
    }

    pub(super) fn json(&self) -> Json {
        let steps: Vec<Json> = self.steps.iter().map(|s| json!({ "effect": s.effect, "ok": s.ok, "irreversible": s.irreversible, "output": s.output })).collect();
        json!({ "ask": self.ask, "answer": self.answer, "steps": steps, "error": self.error, "done": self.done, "by": self.by, "timing": self.timing() })
    }
}

/// Something waiting for the user's yes or no.
struct Pending {
    effect: String,
    call: Call,
    /// Number of the turn it belongs to.
    turn: usize,
    from: From,
}

#[derive(Clone, Copy, PartialEq)]
enum From {
    /// A call of the service, with its number.
    Mind(u64),
    /// Claude Code's own `luneo mcp`: the IPC reply waits.
    Mcp { client: u64, req: u64 },
}

/// The conversation as the service tells it, and what of it is luneod's.
#[derive(Default)]
pub struct Session {
    pub id: u64,
    provider: String,
    model: String,
    pub turns: Vec<Turn>,
    pub busy: bool,
    pub dry_run: bool,
    /// From the CLI: nobody is there to confirm anything.
    pub headless: bool,
    /// The stored conversation.
    pub chat: Option<String>,
    /// Claude Code's session id.
    claude: Option<String>,
    pending: Option<Pending>,
    /// Further confirmations after `pending` (parallel tool calls).
    queue: VecDeque<Pending>,
    /// Journal groups of the turns' changes, by the turns' numbers.
    groups: HashMap<usize, u64>,
    /// Steps of turn number .0 that were told as events.
    told: (usize, usize),
    /// MCP connection of this request's Claude Code that got input control (B-040): its grant ends with the turn.
    pub input_client: Option<u64>,
}

impl Session {
    pub fn waits(&self) -> Option<&str> {
        self.pending.as_ref().map(|p| &*p.effect)
    }
}

// ---- the service ----

/// The settings, or whether the AI is on, changed.
pub fn sync(app: &mut App) {
    let wanted = crate::optional::part(ID) && !app.core.config.ai.providers.is_empty();
    match (wanted, app.core.ai.child.is_some()) {
        (false, true) => stop(app),
        (true, true) => configure(app),
        (true, false) => {
            if let Err(e) = spawn(app) {
                eprintln!("luneod: {e}");
                again(app, Duration::from_secs(60));
            }
        }
        (false, false) => {}
    }
    super::window::tell(app, usize::MAX);
}

/// Starts it once more after `wait`, if it is still wanted.
fn again(app: &mut App, wait: Duration) {
    let _ = crate::capture::control::later(app, wait, |app| {
        if app.core.ai.child.is_none() {
            sync(app);
        }
    });
}

/// `luneo` next to the running luneod, else from PATH.
pub fn luneo_bin() -> std::path::PathBuf {
    let own = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo"))).filter(|p| p.is_file());
    own.unwrap_or_else(|| crate::spawn::find("luneo"))
}

fn configure(app: &mut App) {
    let v = json!({ "cmd": "config", "ai": app.core.config.ai, "settings": settings_doc(), "wm": WM_NAME, "tools": tools(),
        "image_tools": image_tools(), "luneo": luneo_bin() });
    let s = v.to_string();
    if s != app.core.ai.config {
        app.core.ai.config = s;
        send(app, v);
    }
}

fn spawn(app: &mut App) -> Result<(), String> {
    let mut cmd = crate::spawn::command(luneo_proto::apps::program(SERVICE));
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            // Not our blocked signal mask (calloop blocks SIGTERM …).
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("{SERVICE}: {e}"))?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or("luneo-mind: no stdout")?;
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
                    if let Some(c) = app.core.ai.child.as_mut().filter(|c| c.pid == pid) {
                        c.buf.extend_from_slice(&chunk[..n as usize]);
                    }
                    continue;
                }
                lines(app, pid);
                return Ok(if n == 0 { PostAction::Remove } else { PostAction::Continue });
            }
        })
        .map_err(|e| format!("{SERVICE} output: {e}"))?;
    let _ = crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, code| exited(app, pid, code))));
    app.core.ai.child = Some(Child { pid, since: Instant::now(), stdin, buf: Vec::new(), token: Some(token) });
    app.core.ai.config.clear();
    configure(app);
    // A window that is open already shows the conversation again.
    send(app, json!({ "cmd": "restore" }));
    Ok(())
}

fn stop(app: &mut App) {
    let Some(mut c) = app.core.ai.child.take() else { return };
    if let Some(t) = c.token.take() {
        app.handle().remove(t);
    }
    // The end of its input is its end; it takes its Claude Code along.
    drop(c.stdin.take());
    gone(app);
}

fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    let Some(c) = app.core.ai.child.as_ref().filter(|c| c.pid == pid) else { return };
    let ran = c.since.elapsed();
    lines(app, pid);
    app.core.ai.child = None;
    eprintln!("luneod: {SERVICE} ended ({})", code.map_or("signal".into(), |c| format!("exit {c}")));
    gone(app);
    again(app, Duration::from_secs(if ran > Duration::from_secs(30) { 1 } else { 30 }));
}

/// Nothing of it goes on: who waits for it hears so.
fn gone(app: &mut App) {
    decline_all(app, "the AI ended");
    input_done(app);
    let a = &mut app.core.ai;
    a.runs.clear();
    (a.warm, a.process) = (Json::Null, Json::Null);
    let running = a.session.take().filter(|s| s.busy).and_then(|s| s.turns.last().and_then(|t| t.req));
    let asking = a.asking.take();
    let asked = std::mem::take(&mut a.asked);
    if let Some(req) = running.or(asking) {
        ipc::broadcast(app, "ai.done", json!({ "session": req, "error": "the AI service ended" }));
    }
    for (_, f) in asked {
        f(app, Err("the AI service ended".into()));
    }
    changed(app, 0);
}

fn send(app: &mut App, v: Json) {
    let Some(s) = app.core.ai.child.as_mut().and_then(|c| c.stdin.as_mut()) else { return };
    // It reads all the time (a thread of its own): a blocking write is fine, also of a picture.
    if let Err(e) = s.write_all(format!("{v}\n").as_bytes()) {
        eprintln!("luneod: {SERVICE}: {e}");
    }
}

/// Sends `v` and calls `done` with the answer.
pub(super) fn request(app: &mut App, mut v: Json, done: impl FnOnce(&mut App, Result<Json, String>) + 'static) -> Result<u64, String> {
    // Crashed a moment ago: who asks doesn't wait for the next try.
    if app.core.ai.child.is_none() && crate::optional::part(ID) && !app.core.config.ai.providers.is_empty() {
        spawn(app)?;
    }
    if app.core.ai.child.is_none() {
        return Err(if app.core.config.ai.providers.is_empty() { "no AI provider configured" } else { "the AI service isn't running" }.into());
    }
    app.core.ai.req += 1;
    let req = app.core.ai.req;
    v["req"] = json!(req);
    app.core.ai.asked.insert(req, Box::new(done));
    send(app, v);
    Ok(req)
}

fn lines(app: &mut App, pid: u32) {
    loop {
        let Some(c) = app.core.ai.child.as_mut().filter(|c| c.pid == pid) else { return };
        let Some(nl) = c.buf.iter().position(|&b| b == b'\n') else { return };
        let line: Vec<u8> = c.buf.drain(..=nl).collect();
        let Ok(ev) = serde_json::from_slice::<Json>(&line) else { continue };
        event(app, ev, pid);
    }
}

fn event(app: &mut App, mut ev: Json, child: u32) {
    match ev["event"].as_str().unwrap_or("") {
        "state" => state_said(app, &mut ev),
        "run" => run(app, &ev),
        "done" => done(app, &ev),
        "reply" => {
            let Some(f) = ev["req"].as_u64().and_then(|r| app.core.ai.asked.remove(&r)) else { return };
            let r = if ev["ok"] == true { Ok(ev["data"].take()) } else { Err(ev["error"].as_str().unwrap_or("it failed").to_string()) };
            f(app, r);
        }
        // Only what really is its child counts: such a process' `luneo mcp` needs no grant.
        "process" => {
            let (pid, session) = (ev["pid"].as_i64().unwrap_or(0) as i32, ev["session"].as_u64().unwrap_or(0));
            let ours = Proc::of(pid).filter(|p| ev["start"] == p.start && parent(pid) == Some(child));
            match ours {
                Some(p) => app.core.ai.runs.push((p, session)),
                None => eprintln!("luneod: {SERVICE}: process {pid} isn't its child"),
            }
        }
        "gone" => app.core.ai.runs.retain(|(p, _)| ev["pid"] != p.pid),
        e => eprintln!("luneod: {SERVICE}: event {e:?}"),
    }
}

fn parent(pid: i32) -> Option<u32> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    s.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// The running `claude -p` processes and the sessions they serve.
pub(super) fn runs(app: &App) -> &[(Proc, u64)] {
    &app.core.ai.runs
}

/// The conversation as it is now; `from`: the first turn told again.
fn state_said(app: &mut App, ev: &mut Json) {
    let a = &mut app.core.ai;
    (a.warm, a.process) = (ev["warm"].take(), ev["process"].take());
    let Some(id) = ev["session"].as_u64() else {
        decline_all(app, "the conversation ended");
        app.core.ai.session = None;
        return changed(app, 0);
    };
    let from = ev["from"].as_u64().unwrap_or(0) as usize;
    let turns: Vec<Turn> = serde_json::from_value(ev["turns"].take()).unwrap_or_default();
    let fresh = a.session.as_ref().is_none_or(|s| s.id != id);
    if fresh {
        // An earlier conversation's questions are void.
        decline_all(app, "the conversation ended");
        app.core.ai.session = Some(Session { id, ..Session::default() });
    }
    let a = &mut app.core.ai;
    let s = a.session.as_mut().expect("just set");
    let text = |k: &str| ev[k].as_str().map(String::from);
    (s.provider, s.model) = (text("provider").unwrap_or_default(), text("model").unwrap_or_default());
    (s.chat, s.claude) = (text("chat"), text("claude"));
    (s.busy, s.dry_run, s.headless) = (ev["busy"] == true, ev["dry_run"] == true, ev["headless"] == true);
    s.turns.truncate(from);
    s.turns.extend(turns);
    if let Some(t) = s.turns.last() {
        if t.req.is_some() && t.req == a.asking {
            a.asking = None;
        }
        // Its new steps, for `luneo ask`.
        let n = s.turns.len();
        if s.told.0 != n {
            // From the disk: nothing new.
            s.told = (n, if t.req.is_none() { t.steps.len() } else { 0 });
        }
        let news: Vec<Json> = t.steps.iter().skip(s.told.1).map(Step::json).collect();
        s.told.1 = t.steps.len();
        news.into_iter().for_each(|d| ipc::broadcast(app, "ai.step", d));
    }
    changed(app, if fresh { 0 } else { from });
}

/// The turn is over.
fn done(app: &mut App, ev: &Json) {
    if app.core.ai.session.as_ref().is_none_or(|s| ev["session"] != s.id) {
        return;
    }
    input_done(app);
    app.core.ai.turn_done = Some(Instant::now());
    let mut d = ev["result"].clone();
    d["session"] = d["req"].take();
    let first = |k: &str| d[k].as_str().and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty())).map(|l| l.chars().take(160).collect::<String>());
    let says = first("error").or_else(|| first("answer")).unwrap_or_default();
    ipc::broadcast(app, "ai.done", d);
    if ev["headless"] != true {
        toast(app, says);
    }
    changed(app, usize::MAX);
}

/// The answer came while the window doesn't have the keyboard.
fn toast(app: &mut App, body: String) {
    if super::window::focused(app) {
        return;
    }
    let mut it = crate::items::needs("luneo-chat", "luneo", "luneo answered".to_string(), body, crate::items::Urgency::Normal);
    it.kind = crate::items::Kind::Notice;
    it.dismissable = true;
    it.target = Some(crate::items::Target::Run("panel.show".into(), json!({ "mode": "ai" })));
    it.action = Some("Open".into());
    // A fresh toast each time (a replaced item doesn't show again).
    app.core.items.remove("luneo-chat");
    crate::status::add_item(app, it);
}

pub(super) fn changed(app: &mut App, from: usize) {
    super::window::tell(app, from);
    // A waiting confirmation is asked in the approval popup.
    crate::approve::sync_ai(app);
    if !app.core.ai.waiters.is_empty() && settled(app) {
        for w in std::mem::take(&mut app.core.ai.waiters) {
            w(app);
        }
    }
}

// ---- requests ----

/// Starts a request; `new`: in a new conversation. Returns its number: the `req` of its turn, `session` of its events.
pub fn ask(app: &mut App, text: &str, dry_run: bool, headless: bool, new: bool) -> Result<u64, String> {
    ask_with(app, text, dry_run, headless, new, Along::default())
}

pub fn ask_with(app: &mut App, text: &str, dry_run: bool, headless: bool, new: bool, along: Along) -> Result<u64, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("nothing to ask".into());
    }
    let (name, p) = app.core.config.ai.active().ok_or("no AI provider configured")?;
    if p.model.is_empty() {
        return Err(format!("no model chosen for {name}: Setup → AI"));
    }
    if headless && is_busy(app) && app.core.ai.session.as_ref().is_some_and(|s| !s.headless) {
        return Err("busy: the AI conversation is running".into());
    }
    let mut snap = snapshot(app);
    if !headless && let Some(w) = super::window::before(app) {
        snap.push_str(&format!("The user asks in luneo's own AI window ({WINDOW}); \"this app\", \"this window\" mean the one used before it: {w}\n"));
    }
    let image = along.picture.map(|(jpeg, ocr, (w, h))| {
        // A provider without vision gets the text only.
        let png = ocr.is_none().then(|| crate::capture::agent::base64(&jpeg));
        json!({ "png": png, "ocr": ocr, "w": w, "h": h })
    });
    let v = json!({ "cmd": "ask", "text": text, "dry_run": dry_run, "headless": headless, "new": new, "snapshot": snap, "image": image,
        "context": { "tags": along.tags, "text": along.text } });
    let failed = move |app: &mut App, r: Result<Json, String>| {
        let a = &mut app.core.ai;
        let Err(e) = r else { return };
        let Some(req) = a.asking.take() else { return };
        ipc::broadcast(app, "ai.done", json!({ "session": req, "error": e }));
        app.core.ai.win.note = Some(e);
        changed(app, usize::MAX);
    };
    let req = request(app, v, failed)?;
    app.core.ai.asking = Some(req);
    app.core.ai.win.note = None;
    // What an earlier request still asks for is void: the service has dropped it.
    decline_all(app, "the user asked something else instead");
    changed(app, usize::MAX);
    Ok(req)
}

/// Turn of request `req`, if it is the newest one.
pub fn turn(app: &App, req: u64) -> Option<&Turn> {
    app.core.ai.session.as_ref()?.turns.last().filter(|t| t.req == Some(req))
}

/// The service hasn't taken up request `req` yet.
pub fn asking(app: &App, req: u64) -> bool {
    app.core.ai.asking == Some(req)
}

pub fn is_busy(app: &App) -> bool {
    app.core.ai.asking.is_some() || app.core.ai.session.as_ref().is_some_and(|s| s.busy)
}

/// "name · model" of the active provider, or why there is none.
pub fn provider_label(app: &App) -> Result<String, String> {
    let (name, p) = app.core.config.ai.active().ok_or("no AI provider: Setup → AI adds one")?;
    Ok(if p.model.is_empty() { name.to_string() } else { format!("{name} · {}", p.model) })
}

/// Whether the active provider takes images.
pub fn vision(app: &App) -> bool {
    app.core.config.ai.active().is_some_and(|(_, p)| p.vision.unwrap_or(p.kind != "openai"))
}

pub fn cancel(app: &mut App) {
    cancel_as(app, "cancelled");
}

/// [`cancel`] with the reason the window shows.
pub fn cancel_as(app: &mut App, why: &str) {
    if is_busy(app) {
        send(app, json!({ "cmd": "cancel", "why": why }));
        decline_all(app, "the request was cancelled");
        changed(app, usize::MAX);
    }
}

/// The conversation in memory comes from the disk when there is none (after a restart, after `luneo ask`).
pub(super) fn restore(app: &mut App) {
    if !is_busy(app) && app.core.ai.session.as_ref().is_none_or(|s| s.chat.is_none()) {
        send(app, json!({ "cmd": "restore" }));
    }
}

pub fn new_chat(app: &mut App) {
    send(app, json!({ "cmd": "new_chat" }));
    decline_all(app, "the user started a new conversation");
}

pub(super) fn delete_chat(app: &mut App, id: &str) {
    send(app, json!({ "cmd": "delete_chat", "id": id }));
}

/// Deletes every stored conversation; `done` hears how many.
pub fn delete_all(app: &mut App, done: impl FnOnce(&mut App, Result<Json, String>) + 'static) -> Result<(), String> {
    request(app, json!({ "cmd": "delete_all" }), done).map(drop)
}

/// How many conversations are stored.
pub fn count_chats(app: &mut App, done: impl FnOnce(&mut App, Result<Json, String>) + 'static) -> Result<(), String> {
    request(app, json!({ "cmd": "count" }), done).map(drop)
}

/// One question without tools or a conversation, to the provider chosen for `func` (digest, chats, phone).
pub fn once(app: &mut App, func: &str, system: String, prompt: String, done: impl FnOnce(&mut App, Result<String, String>) + 'static) -> Result<(), String> {
    let name = app.core.config.ai.for_fn(func).map(|(n, _)| n.to_string()).ok_or("no AI provider configured")?;
    once_with(app, &name, system, prompt, done)
}

pub fn once_with(app: &mut App, provider: &str, system: String, prompt: String, done: impl FnOnce(&mut App, Result<String, String>) + 'static) -> Result<(), String> {
    let v = json!({ "cmd": "once", "provider": provider, "system": system, "prompt": prompt });
    // `**` is what models leave in although asked for plain text.
    request(app, v, move |app, r| done(app, r.map(|t| t.as_str().unwrap_or("").replace("**", "").trim().to_string()))).map(drop)
}

/// Which providers have a key: {name: {has} or {error}}.
pub fn keys(app: &mut App, names: Vec<String>, done: impl FnOnce(&mut App, Result<Json, String>) + 'static) -> Result<(), String> {
    request(app, json!({ "cmd": "keys", "providers": names }), done).map(drop)
}

/// The provider's model ids.
pub fn models(app: &mut App, name: &str, done: impl FnOnce(&mut App, Result<Vec<String>, String>) + 'static) -> Result<(), String> {
    let list = |v: Json| serde_json::from_value(v).map_err(|e| e.to_string());
    request(app, json!({ "cmd": "models", "provider": name }), move |app, r| done(app, r.and_then(list))).map(drop)
}

/// Stores an API key in the Secret Service (told by [`search::key_stored`]).
pub fn store_key(app: &mut App, provider: &str, key: String) -> Result<(), String> {
    let name = provider.to_string();
    let told = move |app: &mut App, r: Result<Json, String>| search::key_stored(app, &name, r.map(drop));
    request(app, json!({ "cmd": "store_key", "provider": provider, "key": key }), told).map(drop)
}

// ---- what the model wants done ----

/// The journal group of the current turn (created on first use).
pub(super) fn turn_group(app: &mut App, turn: usize) -> u64 {
    if let Some(g) = app.core.ai.session.as_ref().and_then(|s| s.groups.get(&turn)) {
        return *g;
    }
    let g = app.core.journal.begin_group();
    app.core.journal.end_group();
    if let Some(s) = app.core.ai.session.as_mut() {
        s.groups.insert(turn, g);
    }
    g
}

/// Whether "undo" right now would revert the newest turn's changes.
pub fn can_undo(app: &App) -> bool {
    let Some(s) = app.core.ai.session.as_ref() else { return false };
    let Some(g) = s.groups.get(&s.turns.len()) else { return false };
    app.core.journal.last().is_some_and(|e| e.group == Some(*g))
}

/// What an action said: its text, whether it failed, and the step to show.
pub(crate) struct Did {
    pub text: String,
    pub error: bool,
    pub step: Json,
}

impl Did {
    pub(super) fn not(effect: &str, text: String) -> Did {
        Did { text, error: true, step: json!({ "effect": effect, "ok": false }) }
    }
}

/// Runs one action inside the request's journal group.
pub(crate) fn exec(app: &mut App, call: Call, dry: bool, confirm: bool, group: Option<u64>) -> Did {
    if let Some(g) = group {
        app.core.journal.resume_group(g);
    }
    let answers = actions::find(&call.name).is_some_and(|d| matches!(d.class, Class::ReadOnly | Class::Acts));
    let r = actions::run(app, call, dry, confirm, true);
    app.core.journal.end_group();
    match r {
        Ok(r) => {
            let effect = if dry { format!("would: {}", r.effect) } else { r.effect };
            let step = json!({ "effect": effect, "ok": true });
            // Actions without undo answer with data (notify.list …), not only a summary line.
            let text = if answers && !r.state.is_null() && !dry { format!("{effect}\n{}", r.state) } else { effect };
            Did { text, error: false, step }
        }
        Err(e) => Did { text: format!("error: {}", e.message), error: true, step: json!({ "effect": e.message, "ok": false }) },
    }
}

/// A step of the running request that didn't come from the service (a luneo tool Claude Code called).
pub(super) fn step(app: &mut App, step: Json) {
    let Some(id) = app.core.ai.session.as_ref().map(|s| s.id) else { return };
    let mut v = step;
    v["cmd"] = json!("step");
    v["session"] = json!(id);
    send(app, v);
}

fn result(app: &mut App, call: u64, d: Did) {
    send(app, json!({ "cmd": "result", "call": call, "content": d.text, "error": d.error, "step": d.step }));
}

/// The own tool loop's next call.
fn run(app: &mut App, ev: &Json) {
    let (call, tool, mut args) = (ev["call"].as_u64().unwrap_or(0), ev["tool"].as_str().unwrap_or(""), ev["args"].clone());
    let (turn, dry, headless) = (ev["turn"].as_u64().unwrap_or(0) as usize, ev["dry_run"] == true, ev["headless"] == true);
    let read = match tool {
        READ_STATE => Some(snapshot_detail(app)),
        READ_NOTES => Some(notifications(app)),
        READ_APPS => Some(find_apps(app, args["query"].as_str().unwrap_or(""))),
        _ => None,
    };
    if let Some(content) = read {
        return send(app, json!({ "cmd": "result", "call": call, "content": content, "more": true }));
    }
    if IMAGE_TOOLS.contains(&tool) {
        return image_call(app, call, tool.to_string(), args);
    }
    let Some(name) = AI_ACTIONS.iter().find(|a| tool_name(a) == tool) else {
        return send(app, json!({ "cmd": "result", "call": call, "content": format!("unknown tool {tool}"), "error": true }));
    };
    if *name == "app.launch" {
        resolve_app(app, &mut args);
    }
    run_or_ask(app, Call { name: name.to_string(), params: args }, turn, dry, headless, From::Mind(call));
}

/// Submitting the request was the permission for reversible changes; commands, messages and other irreversible or persistent
/// changes ask (the request may carry injected text from a window or a message).
fn run_or_ask(app: &mut App, call: Call, turn: usize, dry: bool, headless: bool, from: From) {
    if !mcp::ai_must_ask(&call) || dry {
        let group = turn_group(app, turn);
        let d = exec(app, call, dry, true, Some(group));
        return say(app, from, d);
    }
    if headless {
        let d = Did::not(&format!("skipped {}: needs confirmation", call.name), "not done: irreversible actions need the user's confirmation".into());
        return say(app, from, d);
    }
    let effect = actions::run(app, call.clone(), true, false, false).map(|r| r.effect).unwrap_or_else(|e| e.message);
    let Some(s) = app.core.ai.session.as_mut() else { return };
    let p = Pending { effect, call, turn, from };
    if s.pending.is_none() { s.pending = Some(p) } else { s.queue.push_back(p) }
    changed(app, usize::MAX);
}

/// An action Claude Code called through its own `luneo mcp`; the reply goes to that connection.
pub(super) fn session_call(app: &mut App, client: u64, req: u64, call: Call) {
    let Some(s) = app.core.ai.session.as_ref() else { return };
    let (dry, headless, turn) = (s.dry_run, s.headless, s.turns.len());
    run_or_ask(app, call, turn, dry, headless, From::Mcp { client, req });
}

fn say(app: &mut App, to: From, d: Did) {
    match to {
        From::Mind(call) => result(app, call, d),
        From::Mcp { client, req } => {
            step(app, d.step);
            ipc::reply(app, client, req, Ok(json!({ "text": d.text, "is_error": d.error })));
        }
    }
}

/// Runs a screen tool of the own tool loop (B-041): an open panel steps aside first so the picture shows the desktop.
fn image_call(app: &mut App, call: u64, tool: String, mut args: Json) {
    // Asked in the window, "the screen" is what the user looked at before it.
    if tool == crate::capture::agent::CAPTURE
        && args.get("target").is_none_or(|t| t.is_null() || t == "monitor")
        && args.get("output").is_none_or(Json::is_null)
        && super::window::focused(app)
        && let Some((addr, _)) = super::window::last_app(app)
    {
        args["target"] = json!("window");
        args["window"] = json!(addr);
    }
    let was_aside = app.ui.panel.aside;
    crate::panel::step_aside(app);
    // Unmapping takes effect with the compositor's next frame: give it two before grabbing.
    let delay = if app.ui.panel.aside && !was_aside { 50 } else { 0 };
    let run = move |app: &mut App| {
        let label = tool.clone();
        let reply = Box::new(move |app: &mut App, r: Result<(String, Vec<String>), String>| {
            let v = match r {
                Ok((t, images)) => json!({ "content": t, "images": images, "more": true, "step": { "effect": format!("looked at the screen ({label})"), "ok": true } }),
                Err(e) => json!({ "content": format!("error: {e}"), "error": true, "step": { "effect": format!("error: {e}"), "ok": false } }),
            };
            let mut v = v;
            v["cmd"] = json!("result");
            v["call"] = json!(call);
            send(app, v);
        });
        crate::capture::agent::call(app, &tool, args, reply);
    };
    if delay == 0 {
        return run(app);
    }
    let _ = crate::capture::control::later(app, Duration::from_millis(delay), run);
}

/// The name the AI acts under (pointer chip, activity, journal origin).
pub const INPUT_NAME: &str = "luneo AI";

/// The AI used mouse, keyboard or accessibility (B-040), or looked at the screen: its grant ends with the turn and a panel
/// that stepped aside for it comes back.
fn input_done(app: &mut App) {
    crate::panel::come_back(app);
    let Some(client) = app.core.ai.session.as_mut().and_then(|s| s.input_client.take()) else { return };
    if app.cap.agent.grants.get(&client).is_some_and(|g| g.agent == INPUT_NAME) {
        app.cap.agent.grants.remove(&client);
        crate::capture::control::sync(app);
    }
}

// ---- confirmations ----

/// The waiting confirmation as the approval popup shows it (B-215 step 2).
pub struct PendingView {
    pub effect: String,
    /// The luneo action it runs.
    pub action: String,
    /// The request of the turn it belongs to.
    pub ask: String,
    /// `luneo undo` can take it back.
    pub undoable: bool,
    /// Confirmations queued after it.
    pub more: usize,
}

pub fn pending_view(app: &App) -> Option<PendingView> {
    let s = app.core.ai.session.as_ref()?;
    let p = s.pending.as_ref()?;
    let ask = s.turns.last().map(|t| t.ask.clone()).unwrap_or_default();
    let undoable = crate::actions::find(&p.call.name).is_some_and(|d| d.class == luneo_proto::Class::Reversible);
    Some(PendingView { effect: p.effect.clone(), action: p.call.name.clone(), ask, undoable, more: s.queue.len() })
}

fn take_pending(app: &mut App) -> Option<Pending> {
    let s = app.core.ai.session.as_mut()?;
    let p = s.pending.take()?;
    s.pending = s.queue.pop_front();
    Some(p)
}

/// Yes on the waiting confirmation.
pub fn confirm(app: &mut App) {
    // An agent's key or click may have landed here (it can't see the confirmation coming).
    if crate::capture::control::guard_confirm(app) {
        return;
    }
    let Some(p) = take_pending(app) else { return };
    let group = turn_group(app, p.turn);
    let d = exec(app, p.call, false, true, Some(group));
    say(app, p.from, d);
    changed(app, usize::MAX);
}

/// No on the waiting confirmation; a reply of the own tool loop ends with it.
pub fn decline_one(app: &mut App, why: &str) {
    let Some(p) = take_pending(app) else { return };
    let effect = format!("not done: {}", p.effect);
    match p.from {
        From::Mind(call) => {
            let v = json!({ "cmd": "result", "call": call, "content": format!("not done: {why}"), "error": true, "stop": true, "step": { "effect": effect, "ok": false } });
            send(app, v);
        }
        mcp => say(app, mcp, Did::not(&effect, format!("not done: {why}"))),
    }
    changed(app, usize::MAX);
}

/// The request they belong to is over: who waits for the answer hears no.
fn decline_all(app: &mut App, why: &str) {
    while let Some(p) = take_pending(app) {
        if let From::Mcp { client, req } = p.from {
            ipc::reply(app, client, req, Ok(json!({ "text": format!("not done: {why}"), "is_error": true })));
        }
    }
}

/// Claude Code took back its call (`req`), or its connection ended. Whether there was one.
pub(super) fn drop_pending(app: &mut App, client: u64, req: Option<u64>) -> bool {
    let Some(s) = app.core.ai.session.as_mut() else { return false };
    let mine = |p: &Pending| matches!(p.from, From::Mcp { client: c, req: r } if c == client && req.is_none_or(|q| q == r));
    let n = s.queue.len();
    s.queue.retain(|p| !mine(p));
    let current = s.pending.as_ref().is_some_and(mine);
    let any = current || s.queue.len() != n;
    if current {
        take_pending(app);
        changed(app, usize::MAX);
    }
    any
}

// ---- how it is ----

/// Gets whether the wait timed out.
pub type Settled = Box<dyn FnOnce(&mut App, bool)>;

/// Calls `done` once the AI has settled or after `timeout` (then with `true`), whichever
/// comes first; exactly once.
pub fn wait_settled(app: &mut App, timeout: std::time::Duration, done: Settled) {
    use std::cell::RefCell;
    use std::rc::Rc;
    let slot: Rc<RefCell<Option<Settled>>> = Rc::new(RefCell::new(Some(done)));
    let s2 = slot.clone();
    let timer = app.handle().insert_source(calloop::timer::Timer::from_duration(timeout), move |_, _, app: &mut App| {
        let f = s2.borrow_mut().take();
        if let Some(f) = f {
            f(app, true);
        }
        calloop::timer::TimeoutAction::Drop
    });
    let token = timer.ok();
    on_settled(app, move |app| {
        if let Some(t) = token {
            app.handle().remove(t);
        }
        let f = slot.borrow_mut().take();
        if let Some(f) = f {
            f(app, false);
        }
    });
}

/// Idle, or waiting for the user's confirmation.
pub fn settled(app: &App) -> bool {
    !is_busy(app) || app.core.ai.session.as_ref().is_some_and(|s| s.pending.is_some())
}

/// Calls `f` once the AI has settled (now, if it is).
pub fn on_settled(app: &mut App, f: impl FnOnce(&mut App) + 'static) {
    if settled(app) {
        f(app);
    } else {
        app.core.ai.waiters.push(Box::new(f));
    }
}

/// The AI's provider, state and last request (desktop_state, ai_wait).
pub fn summary(app: &App) -> String {
    let prov = provider_label(app).unwrap_or_else(|e| e);
    let Some(s) = app.core.ai.session.as_ref() else {
        return format!("luneo's AI: provider {prov}; {}, no conversation open\n", if is_busy(app) { "working" } else { "idle" });
    };
    let state = match &s.pending {
        Some(p) => format!("waiting for the user's confirmation of {:?}", p.effect),
        None if is_busy(app) => "working".to_string(),
        None => "idle".to_string(),
    };
    let mut out = format!("luneo's AI: provider {} · {}; {state}\n", s.provider, s.model);
    if let Some(t) = s.turns.last() {
        out.push_str(&format!("Last request: {:?}\n", t.ask));
        for st in &t.steps {
            out.push_str(&format!("  step: {}{}\n", st.effect, if st.ok { "" } else { " (failed)" }));
        }
        if !t.answer.trim().is_empty() {
            out.push_str(&format!("Answer: {}\n", super::look::clip(t.answer.trim(), 4000)));
        }
        if let Some(e) = &t.error {
            out.push_str(&format!("Error: {e}\n"));
        }
    }
    out
}

pub fn state(app: &App) -> Json {
    let a = &app.core.ai;
    let mut v = match &a.session {
        None => json!({ "session": null, "provider": provider_label(app).ok(), "busy": is_busy(app) }),
        Some(s) => json!({
            // Only whether there is one: nothing reading the desktop needs the id.
            "session": true,
            "provider": s.provider,
            "model": s.model,
            "busy": is_busy(app),
            "pending": s.waits(),
            "queued": s.queue.len(),
            "claude_session": s.claude,
            "turns": s.turns.iter().map(Turn::json).collect::<Vec<_>>(),
            "dry_run": s.dry_run,
        }),
    };
    v["service"] = json!(a.child.as_ref().map(|c| c.pid));
    v["warm"] = a.warm.clone();
    v["process"] = a.process.clone();
    v
}
