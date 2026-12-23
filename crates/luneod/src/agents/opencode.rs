//! opencode sessions (B-189 step 2): luneo listens to opencode's background service.
//!
//! An interactive `opencode` (the TUI) talks to a shared background service whose address and
//! password are in `$XDG_STATE_HOME/opencode/service.json` ({id, password, pid, url, version}).
//! luneo reads its event stream (`GET /api/event?types=…`, server-sent events, basic auth
//! `opencode:<password>`; checked with opencode 2.5.1, 2026-12-20). Each event is
//! `{id, created, type, location: {directory}, data}`:
//! - session.created (data.location.directory), session.execution.started → working;
//!   session.execution.succeeded / failed / interrupted → done
//! - permission.asked {id, sessionID, action, resources} and form.created → waits for the user;
//!   permission.replied / form.replied / form.cancelled → working again
//! - session.tool.input.started {id, name}, session.tool.called {id, input} → the current step;
//!   session.text.ended {text}; session.usage.updated {tokens: {input, cache: {read}}}
//! On connecting, `/api/session/active` and `/api/session/{id}/permission` give the state so far.
//! Sessions stay in the service after their terminal closed: only sessions with an opencode TUI
//! running in their folder are shown (the newest session of that folder).

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use serde_json::Value as Json;

use super::{Agent, Detail, Phase, Session};
use crate::app::App;

/// Event types luneo needs (the text deltas and the rest stay on the service).
const TYPES: &[&str] = &[
    "session.created",
    "session.renamed",
    "session.execution.started",
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
    "session.tool.input.started",
    "session.tool.called",
    "session.text.ended",
    "session.usage.updated",
    "permission.asked",
    "permission.replied",
    "form.created",
    "form.replied",
    "form.cancelled",
    "session.deleted",
];

#[derive(Default)]
pub struct State {
    /// Sessions the service told about, by id.
    sessions: HashMap<String, Oc>,
    /// The connection to the service (its id; a new service means a new connection).
    service: Option<String>,
    /// Bumped per connection: messages of an old one are dropped.
    seq: u64,
}

#[derive(Clone, Debug, Default)]
struct Oc {
    dir: String,
    title: String,
    phase: Option<Phase>,
    /// Unix milliseconds of the last phase change.
    since: u64,
    started: u64,
    detail: Detail,
    /// Tool call id → tool name (the name comes before the input).
    tools: HashMap<String, String>,
}

/// A running session when the connection began.
struct Active {
    id: String,
    dir: String,
    title: String,
    /// Unix milliseconds: created, last updated.
    created: u64,
    updated: u64,
    /// What it waits for: (action, resource).
    wait: Option<(String, String)>,
    /// Tokens of the last model call (input + cache read).
    context: u64,
}

enum Msg {
    /// The state when the connection began.
    Snapshot(u64, Vec<Active>),
    Event(u64, Json),
    Gone(u64),
}

/// opencode's state directory: `LUNEO_OPENCODE_STATE` (tests), else `$XDG_STATE_HOME/opencode`;
/// a guest only sees a test directory.
fn dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("LUNEO_OPENCODE_STATE") {
        return Some(PathBuf::from(d));
    }
    if crate::guest() {
        return None;
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("opencode"))
}

/// The service's (id, url, password), if one runs.
fn service() -> Option<(String, String, String)> {
    let v: Json = serde_json::from_str(&std::fs::read_to_string(dir()?.join("service.json")).ok()?).ok()?;
    let pid = v["pid"].as_i64()?;
    if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
        return None;
    }
    let id = v["id"].as_str().map_or_else(|| pid.to_string(), str::to_string);
    Some((id, v["url"].as_str()?.trim_end_matches('/').to_string(), v["password"].as_str().unwrap_or("").to_string()))
}

/// Watches opencode's state folder: a service appearing (or a new one) gets a connection.
pub fn start(app: &mut App) {
    let Some(d) = dir() else { return };
    let _ = std::fs::create_dir_all(&d);
    if let Ok(ino) = inotify::Inotify::init() {
        use inotify::WatchMask;
        if ino.watches().add(&d, WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::CREATE | WatchMask::DELETE).is_ok() {
            let mut buf = vec![0u8; 4096];
            let _ = app.handle().insert_source(
                calloop::generic::Generic::new(ino, calloop::Interest::READ, calloop::Mode::Level),
                move |_, ino, app: &mut App| {
                    // SAFETY: reading events does not move or close the fd calloop watches.
                    let ino = unsafe { ino.get_mut() };
                    let mut hit = false;
                    while let Ok(events) = ino.read_events(&mut buf) {
                        let mut any = false;
                        for e in events {
                            any = true;
                            hit |= e.name.and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("service.json"));
                        }
                        if !any {
                            break;
                        }
                    }
                    if hit {
                        connect(app);
                    }
                    Ok(calloop::PostAction::Continue)
                },
            );
        }
    }
    connect(app);
}

/// Agents were switched off: what the service still says counts for nothing.
pub(super) fn forget(app: &mut App) {
    let st = &mut app.core.agents.opencode;
    st.service = None;
    st.seq += 1;
    st.sessions.clear();
}

/// Connects to the running service, unless already connected to it.
pub(super) fn connect(app: &mut App) {
    if !crate::optional::part("agents") {
        return;
    }
    let Some((id, url, password)) = service() else { return };
    let st = &mut app.core.agents.opencode;
    if st.service.as_deref() == Some(id.as_str()) {
        return;
    }
    st.service = Some(id);
    st.seq += 1;
    st.sessions.clear();
    let seq = st.seq;
    let (tx, rx) = calloop::channel::channel::<Msg>();
    let _ = app.handle().insert_source(rx, |ev, _, app: &mut App| {
        if let calloop::channel::Event::Msg(m) = ev {
            handle(app, m);
        }
    });
    let _ = std::thread::Builder::new().name("luneo-opencode".into()).spawn(move || listen(seq, &url, &password, &tx));
}

fn auth(password: &str) -> String {
    use std::io::Write;
    let mut b = Vec::new();
    let _ = write!(b, "opencode:{password}");
    format!("Basic {}", base64(&b))
}

fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// The connection thread: the state so far, then the event stream until it ends.
fn listen(seq: u64, url: &str, password: &str, tx: &calloop::channel::Sender<Msg>) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(std::time::Duration::from_secs(3)))
        .http_status_as_error(false)
        .build()
        .into();
    let auth = auth(password);
    let get = |path: &str| -> Option<Json> {
        let mut r = agent.get(format!("{url}{path}")).header("Authorization", &auth).call().ok()?;
        if r.status() != 200 {
            return None;
        }
        serde_json::from_str(&r.body_mut().read_to_string().ok()?).ok()
    };
    let mut snap = Vec::new();
    if let Some(active) = get("/api/session/active") {
        for id in active["data"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
            let info = get(&format!("/api/session/{id}")).unwrap_or(Json::Null);
            let info = if info["data"].is_object() { info["data"].clone() } else { info };
            let dir = info["location"]["directory"].as_str().unwrap_or("").to_string();
            let title = info["title"].as_str().unwrap_or("").to_string();
            let wait = get(&format!("/api/session/{id}/permission")).and_then(|p| {
                let r = p["data"].as_array()?.first()?.clone();
                Some((r["action"].as_str().unwrap_or("permission").to_string(), first_resource(&r)))
            });
            let (created, updated) = (info["time"]["created"].as_u64().unwrap_or(0), info["time"]["updated"].as_u64().unwrap_or(0));
            let t = &info["tokens"];
            let context = t["input"].as_u64().unwrap_or(0) + t["cache"]["read"].as_u64().unwrap_or(0);
            snap.push(Active { id, dir, title, created, updated, wait, context });
        }
    }
    if tx.send(Msg::Snapshot(seq, snap)).is_err() {
        return;
    }
    let types: String = TYPES.iter().map(|t| format!("types={t}")).collect::<Vec<_>>().join("&");
    let resp = agent
        .get(format!("{url}/api/event?{types}"))
        .header("Authorization", &auth)
        .header("Accept", "text/event-stream")
        .config()
        .timeout_global(None)
        .build()
        .call();
    if let Ok(r) = resp
        && r.status() == 200
    {
        let reader = BufReader::new(r.into_body().into_reader());
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let Some(data) = line.strip_prefix("data:") else { continue };
            let Ok(v) = serde_json::from_str::<Json>(data.trim()) else { continue };
            if tx.send(Msg::Event(seq, v)).is_err() {
                return;
            }
        }
    }
    let _ = tx.send(Msg::Gone(seq));
}

fn first_resource(r: &Json) -> String {
    r["resources"].as_array().and_then(|a| a.first()).and_then(Json::as_str).unwrap_or("").to_string()
}

fn handle(app: &mut App, m: Msg) {
    let st = &mut app.core.agents.opencode;
    let now = super::now_ms();
    match m {
        Msg::Snapshot(seq, list) if seq == st.seq => {
            for a in list {
                let o = st.sessions.entry(a.id).or_default();
                o.dir = a.dir;
                o.title = a.title;
                o.started = a.created;
                o.since = if a.updated > 0 { a.updated } else { now };
                o.phase = Some(if a.wait.is_some() { Phase::NeedsYou } else { Phase::Working });
                o.detail.activity = a.wait;
                o.detail.context = a.context;
            }
        }
        Msg::Event(seq, v) if seq == st.seq => {
            if !apply(st, &v, now) {
                return;
            }
        }
        Msg::Gone(seq) if seq == st.seq => {
            // The service ended (or the stream broke): a new service.json brings the next one.
            st.service = None;
            st.sessions.clear();
            let t = calloop::timer::Timer::from_duration(std::time::Duration::from_secs(5));
            let _ = app.handle().insert_source(t, |_, _, app: &mut App| {
                connect(app);
                calloop::timer::TimeoutAction::Drop
            });
        }
        _ => return,
    }
    super::scan_soon(app);
}

/// One event into the state; false: nothing luneo shows changed.
fn apply(st: &mut State, v: &Json, now: u64) -> bool {
    let d = &v["data"];
    let Some(id) = d["sessionID"].as_str() else { return false };
    let kind = v["type"].as_str().unwrap_or("");
    if kind == "session.deleted" {
        return st.sessions.remove(id).is_some();
    }
    let o = st.sessions.entry(id.to_string()).or_default();
    if o.dir.is_empty()
        && let Some(dir) = d["location"]["directory"].as_str().or_else(|| v["location"]["directory"].as_str())
    {
        o.dir = dir.to_string();
    }
    if o.started == 0 {
        o.started = v["created"].as_u64().unwrap_or(now);
    }
    let phase = |o: &mut Oc, p: Phase| {
        if o.phase != Some(p) {
            o.phase = Some(p);
            o.since = now;
        }
    };
    match kind {
        "session.renamed" => o.title = d["title"].as_str().unwrap_or("").to_string(),
        "session.execution.started" | "permission.replied" | "form.replied" | "form.cancelled" => {
            phase(o, Phase::Working);
            if kind != "session.execution.started" {
                o.detail.activity = None;
            }
        }
        "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" => {
            phase(o, Phase::Done);
            o.detail.activity = None;
        }
        "permission.asked" => {
            phase(o, Phase::NeedsYou);
            o.detail.activity = Some((d["action"].as_str().unwrap_or("permission").to_string(), first_resource(d)));
        }
        "form.created" => {
            phase(o, Phase::NeedsYou);
            let title = d["form"]["title"].as_str().unwrap_or("a question").to_string();
            o.detail.activity = Some(("question".into(), title));
        }
        "session.tool.input.started" => {
            if let (Some(call), Some(name)) = (d["id"].as_str(), d["name"].as_str()) {
                o.tools.insert(call.to_string(), name.to_string());
            }
            return false;
        }
        "session.tool.called" => {
            let name = d["id"].as_str().and_then(|c| o.tools.remove(c)).unwrap_or_else(|| "tool".into());
            let input = &d["input"];
            let target = ["command", "filePath", "path", "url", "query", "pattern"]
                .iter()
                .find_map(|k| input[*k].as_str())
                .or_else(|| input.as_object().and_then(|m| m.values().find_map(Json::as_str)))
                .unwrap_or("");
            o.detail.activity = Some((name, super::first_lines(target, 160)));
        }
        "session.text.ended" => {
            if let Some(t) = d["text"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                o.detail.last = super::first_lines(t, 400);
            }
        }
        "session.usage.updated" => {
            let t = &d["tokens"];
            let ctx = t["input"].as_u64().unwrap_or(0) + t["cache"]["read"].as_u64().unwrap_or(0);
            if ctx == 0 || ctx == o.detail.context {
                return false;
            }
            o.detail.context = ctx;
        }
        "session.created" => {}
        _ => return false,
    }
    true
}

/// The opencode TUIs and their sessions, for agents::scan.
pub fn sessions(app: &App, windows: &HashMap<i64, String>) -> Vec<Session> {
    let st = &app.core.agents.opencode;
    let mut out = Vec::new();
    for pid in tuis() {
        let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        // The newest session of the TUI's folder.
        let s = st.sessions.iter().filter(|(_, o)| o.dir == cwd && o.phase.is_some()).max_by_key(|(_, o)| o.since);
        let started = std::fs::metadata(format!("/proc/{pid}"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let dir = super::short(&cwd);
        let old = app.core.agents.list.iter().find(|o| o.pid == pid && o.agent == Agent::Opencode);
        out.push(Session {
            agent: Agent::Opencode,
            pid,
            name: super::project(&dir).to_string(),
            dir,
            phase: s.and_then(|(_, o)| o.phase).unwrap_or(Phase::Other),
            since: s.map(|(_, o)| o.since).or(old.map(|o| o.since)).unwrap_or(started),
            started,
            window: super::window_of(pid, windows),
            transcript: None,
            session_id: s.map(|(id, _)| id.clone()).unwrap_or_default(),
            detail: s.map(|(_, o)| o.detail.clone()).unwrap_or_default(),
        });
    }
    out
}

/// Interactive opencode processes of this user (not `opencode service`, `run`, `acp`, `serve` …).
fn tuis() -> Vec<i64> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return v };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i64>().ok()) else { continue };
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if comm.trim() != "opencode" {
            continue;
        }
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(format!("/proc/{pid}")).ok().map(|m| m.uid()) != Some(uid) {
            continue;
        }
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let args: Vec<String> = cmd.split(|b| *b == 0).skip(1).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        // A TUI's own helper processes run with the same name: count the topmost only.
        if is_tui(&args) && super::ppid(pid).and_then(|p| std::fs::read_to_string(format!("/proc/{p}/comm")).ok()).is_none_or(|c| c.trim() != "opencode") {
            v.push(pid);
        }
    }
    v
}

/// Whether opencode's arguments start the interactive interface: no subcommand, `mini`, or a folder.
fn is_tui(args: &[String]) -> bool {
    // Flags that take a value (opencode 2.5.1 `--help`).
    const VALUE: &[&str] = &["--server", "--session", "-s", "--prompt", "-p", "--log-level"];
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a.starts_with('-') {
            if VALUE.contains(&a.as_str()) {
                it.next();
            }
            continue;
        }
        // The first word that is no flag: a subcommand, or the folder to start in.
        return a == "mini" || !matches!(a.as_str(),
            "upgrade" | "update" | "uninstall" | "acp" | "api" | "debug" | "auth" | "mcp" | "plugin" | "models" | "stats"
                | "run" | "session" | "service" | "serve" | "web" | "export" | "import" | "github" | "agent");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn follows_a_session_through_a_permission() {
        let mut st = State::default();
        let ev = |t: &str, data: Json| json!({ "type": t, "created": 1, "location": { "directory": "/p" }, "data": data });
        assert!(apply(&mut st, &ev("session.created", json!({ "sessionID": "s", "location": { "directory": "/p" } })), 10));
        assert!(apply(&mut st, &ev("session.execution.started", json!({ "sessionID": "s" })), 11));
        assert_eq!(st.sessions["s"].phase, Some(Phase::Working));
        assert!(!apply(&mut st, &ev("session.tool.input.started", json!({ "sessionID": "s", "id": "c1", "name": "shell" })), 12));
        assert!(apply(&mut st, &ev("session.tool.called", json!({ "sessionID": "s", "id": "c1", "input": { "command": "date" } })), 12));
        assert_eq!(st.sessions["s"].detail.activity, Some(("shell".into(), "date".into())));
        assert!(apply(&mut st, &ev("permission.asked", json!({ "sessionID": "s", "id": "p1", "action": "shell", "resources": ["date > x"] })), 13));
        assert_eq!(st.sessions["s"].phase, Some(Phase::NeedsYou));
        assert_eq!(st.sessions["s"].detail.activity, Some(("shell".into(), "date > x".into())));
        assert!(apply(&mut st, &ev("permission.replied", json!({ "sessionID": "s", "reply": "once" })), 14));
        assert_eq!(st.sessions["s"].phase, Some(Phase::Working));
        assert!(apply(&mut st, &ev("session.execution.succeeded", json!({ "sessionID": "s" })), 15));
        assert_eq!((st.sessions["s"].phase, st.sessions["s"].since), (Some(Phase::Done), 15));
        assert_eq!(st.sessions["s"].dir, "/p");
    }

    #[test]
    fn tells_the_tui_from_subcommands() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_tui(&v(&[])));
        assert!(is_tui(&v(&["--prompt", "run the tests", "--auto"])));
        assert!(is_tui(&v(&["-c", "/home/user/p"])));
        assert!(is_tui(&v(&["mini"])));
        assert!(!is_tui(&v(&["run", "hello"])));
        assert!(!is_tui(&v(&["--log-level", "debug", "serve", "--service"])));
    }

    #[test]
    fn encodes_basic_auth() {
        assert_eq!(base64(b"opencode:pw"), "b3BlbmNvZGU6cHc=");
        assert_eq!(base64(b"ab"), "YWI=");
    }
}
