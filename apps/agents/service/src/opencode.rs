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
//!   session.text.ended {text}; session.step.started and session.model.selected {model: {id, providerID}};
//!   session.step.ended {tokens: {input, cache: {read}}} (session.usage.updated has the sum of all calls, no context)
//! On connecting, `/api/session/active` and `/api/session/{id}/permission` give the state so far, `/api/session` and
//! `/api/session/{id}/message` what the sessions in the open folders said last, `/api/model` the models' context sizes.
//! Sessions stay in the service after their terminal closed: only sessions with an opencode TUI running in their folder
//! are shown, written to since it started ([`assign`]). A subagent is a session with a `parentID`: its questions are its parent's.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use serde_json::Value as Json;

use std::sync::mpsc::Sender;

use crate::assign::{Kept, Proc, assign};
use crate::{Detail, Ev, Phase, Session};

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
    "session.step.started",
    "session.step.ended",
    "session.model.selected",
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
    /// Context sizes by `provider/id`.
    limits: HashMap<String, u64>,
}

#[derive(Clone, Debug, Default)]
struct Oc {
    dir: String,
    title: String,
    /// The session a subagent works for.
    parent: Option<String>,
    phase: Option<Phase>,
    /// Unix milliseconds of the last phase change.
    since: u64,
    started: u64,
    detail: Detail,
    /// Tool call id → tool name (the name comes before the input).
    tools: HashMap<String, String>,
}

/// A session when the connection began.
pub struct Known {
    id: String,
    dir: String,
    title: String,
    /// Unix milliseconds: created, last updated.
    created: u64,
    updated: u64,
    parent: Option<String>,
    /// It works or waits.
    active: bool,
    /// What it waits for: (action, resource).
    wait: Option<(String, String)>,
    /// Tokens of the last model call (input + cache read), its text and its model (`provider/id`).
    context: u64,
    last: String,
    model: String,
}

pub enum Msg {
    /// The state when the connection began.
    Snapshot(u64, Vec<Known>),
    /// Context sizes by `provider/id`.
    Limits(u64, HashMap<String, u64>),
    Event(u64, Json),
    Gone(u64),
}

/// opencode's state directory: `LUNEO_OPENCODE_STATE` (tests), else `$XDG_STATE_HOME/opencode`;
/// a guest only sees a test directory.
pub fn dir() -> Option<PathBuf> {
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

/// Forgets what the service said and connects to the running one, unless already connected to it.
pub fn connect(st: &mut State, tx: &Sender<Ev>) {
    let Some((id, url, password)) = service() else { return };
    if st.service.as_deref() == Some(id.as_str()) {
        return;
    }
    st.service = Some(id);
    st.seq += 1;
    st.sessions.clear();
    let (seq, tx) = (st.seq, tx.clone());
    let _ = std::thread::Builder::new().name("opencode".into()).spawn(move || listen(seq, &url, &password, &tx));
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
fn listen(seq: u64, url: &str, password: &str, tx: &Sender<Ev>) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(std::time::Duration::from_secs(3)))
        .http_status_as_error(false)
        // ureq never picks the provider by itself: without this an https URL panics.
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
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
    let mut folders: Vec<String> = tuis().into_iter().map(cwd).collect();
    folders.sort_unstable();
    folders.dedup();
    let active: Vec<String> =
        get("/api/session/active").and_then(|a| a["data"].as_object().map(|o| o.keys().cloned().collect())).unwrap_or_default();
    let mut infos: Vec<Json> = Vec::new();
    for f in &folders {
        let list = get(&format!("/api/session?limit=10&parentID=null&directory={}", encoded(f)));
        infos.extend(list.and_then(|l| l["data"].as_array().cloned()).unwrap_or_default());
    }
    for id in &active {
        if !infos.iter().any(|i| i["id"] == id.as_str()) {
            infos.extend(get(&format!("/api/session/{id}")).map(|i| if i["data"].is_object() { i["data"].clone() } else { i }));
        }
    }
    let snap = infos.iter().filter_map(|i| known(i, &active, &get)).collect();
    if tx.send(Ev::Opencode(Msg::Snapshot(seq, snap))).is_err() {
        return;
    }
    let limits = |folder: &str| get(&format!("/api/model?location%5Bdirectory%5D={}", encoded(folder))).map(|m| limits(&m)).unwrap_or_default();
    for f in &folders {
        let _ = tx.send(Ev::Opencode(Msg::Limits(seq, limits(f))));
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
            // A folder's first session: its models.
            let folder = v["data"]["location"]["directory"].as_str().filter(|_| v["type"] == "session.created").map(str::to_string);
            if tx.send(Ev::Opencode(Msg::Event(seq, v))).is_err() {
                return;
            }
            if let Some(f) = folder.filter(|f| !folders.contains(f)) {
                let _ = tx.send(Ev::Opencode(Msg::Limits(seq, limits(&f))));
                folders.push(f);
            }
        }
    }
    let _ = tx.send(Ev::Opencode(Msg::Gone(seq)));
}

/// A session as the service lists it, with its last answer.
fn known(i: &Json, active: &[String], get: &impl Fn(&str) -> Option<Json>) -> Option<Known> {
    let id = i["id"].as_str()?.to_string();
    let active = active.contains(&id);
    let wait = active.then(|| get(&format!("/api/session/{id}/permission"))).flatten().and_then(|p| {
        let r = p["data"].as_array()?.first()?.clone();
        Some((r["action"].as_str().unwrap_or("permission").to_string(), first_resource(&r)))
    });
    let said = get(&format!("/api/session/{id}/message?limit=1&order=desc&type=assistant")).map(|m| m["data"][0].clone()).unwrap_or_default();
    let text: Vec<&str> = said["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "text").filter_map(|c| c["text"].as_str()).collect();
    let time = |k: &str| i["time"][k].as_u64().unwrap_or(0);
    Some(Known {
        dir: i["location"]["directory"].as_str().unwrap_or("").to_string(),
        title: i["title"].as_str().unwrap_or("").to_string(),
        created: time("created"),
        updated: time("updated"),
        parent: i["parentID"].as_str().map(str::to_string),
        active,
        wait,
        context: tokens(&said["tokens"]),
        last: crate::first_lines(text.join("\n").trim(), 400),
        model: model(&i["model"]).or_else(|| model(&said["model"])).unwrap_or_default(),
        id,
    })
}

fn tokens(t: &Json) -> u64 {
    ["read", "write"].iter().filter_map(|k| t["cache"][*k].as_u64()).sum::<u64>() + t["input"].as_u64().unwrap_or(0)
}

/// `{id, providerID}` as `provider/id`.
fn model(m: &Json) -> Option<String> {
    Some(format!("{}/{}", m["providerID"].as_str()?, m["id"].as_str().or_else(|| m["modelID"].as_str())?))
}

fn limits(models: &Json) -> HashMap<String, u64> {
    models["data"].as_array().into_iter().flatten().filter_map(|m| Some((model(m)?, m["limit"]["context"].as_u64()?))).collect()
}

/// A path as a query's value.
fn encoded(p: &str) -> String {
    p.bytes().map(|b| if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// The model a new session gets: the one picked last, else the configured one.
fn starts_with() -> String {
    let read = |p: PathBuf| -> Json { std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() };
    if let Some(m) = dir().and_then(|d| model(&read(d.join("model.json"))["recent"][0])) {
        return m;
    }
    if crate::guest() {
        return String::new();
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.map(|b| read(b.join("opencode/opencode.json"))["model"].as_str().unwrap_or("").to_string()).unwrap_or_default()
}

fn first_resource(r: &Json) -> String {
    r["resources"].as_array().and_then(|a| a.first()).and_then(Json::as_str).unwrap_or("").to_string()
}

/// What the connection said into the state; false: nothing luneo shows changed.
pub fn handle(st: &mut State, m: Msg) -> bool {
    let now = crate::now_ms();
    match m {
        Msg::Snapshot(seq, list) if seq == st.seq => {
            for a in list {
                let o = st.sessions.entry(a.id).or_default();
                o.dir = a.dir;
                o.title = a.title;
                o.started = a.created;
                o.parent = a.parent;
                o.since = if a.updated > 0 { a.updated } else { now };
                o.phase = match (a.active, a.wait.is_some()) {
                    (_, true) => Some(Phase::NeedsYou),
                    (true, _) => Some(Phase::Working),
                    // Made but never asked anything.
                    _ if a.last.is_empty() && a.context == 0 => None,
                    _ => Some(Phase::Done),
                };
                o.detail.activity = a.wait;
                o.detail.context = a.context;
                o.detail.last = a.last;
                o.detail.model = a.model;
            }
            true
        }
        Msg::Limits(seq, l) if seq == st.seq => {
            st.limits.extend(l);
            true
        }
        Msg::Event(seq, v) if seq == st.seq => apply(st, &v, now),
        Msg::Gone(seq) if seq == st.seq => {
            // The service ended (or the stream broke): a new service.json brings the next one.
            st.service = None;
            st.sessions.clear();
            true
        }
        _ => false,
    }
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
            o.detail.activity = Some((name, crate::first_lines(target, 160)));
        }
        "session.text.ended" => {
            if let Some(t) = d["text"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                o.detail.last = crate::first_lines(t, 400);
            }
        }
        "session.step.ended" => {
            let ctx = tokens(&d["tokens"]);
            if ctx == 0 || ctx == o.detail.context {
                return false;
            }
            o.detail.context = ctx;
        }
        "session.model.selected" | "session.step.started" | "session.created" => {
            if kind == "session.created" {
                o.parent = d["parentID"].as_str().map(str::to_string);
            }
            if let Some(m) = model(&d["model"]) {
                o.detail.model = m;
            }
        }
        _ => return false,
    }
    true
}

/// A session of the service's, for [`assign`].
struct Of<'a>(&'a str, &'a Oc, u64);

impl Kept for Of<'_> {
    fn id(&self) -> &str {
        self.0
    }
    fn created(&self) -> u64 {
        self.1.started
    }
    fn changed(&self) -> u64 {
        self.2
    }
}

/// The opencode TUIs and their sessions, for the scan.
pub fn sessions(old_list: &[Session], st: &State) -> Vec<Session> {
    let had = |pid| old_list.iter().find(|s| s.pid == pid && s.agent == "opencode").map(|s| s.session_id.clone()).filter(|i| !i.is_empty());
    let procs: Vec<Proc> = tuis().into_iter().map(|pid| Proc { pid, started: crate::started(pid), cwd: cwd(pid), had: had(pid) }).collect();
    let mut first = None;
    let mut out = Vec::new();
    let mut cwds: Vec<&str> = procs.iter().map(|p| p.cwd.as_str()).collect();
    cwds.sort_unstable();
    cwds.dedup();
    for dir in cwds {
        let here: Vec<&Proc> = procs.iter().filter(|p| p.cwd == dir).collect();
        let found = assign(&here, of_folder(st, dir));
        for p in here {
            let s = found.get(&p.pid);
            let mut detail = s.map(|Of(_, o, _)| o.detail.clone()).unwrap_or_default();
            let mut phase = s.and_then(|Of(_, o, _)| o.phase).unwrap_or(Phase::Other);
            // A subagent asks: in the same terminal.
            let asks = s.and_then(|Of(id, ..)| st.sessions.values().find(|c| c.parent.as_deref() == Some(*id) && c.phase == Some(Phase::NeedsYou)));
            if let Some(c) = asks {
                (phase, detail.activity) = (Phase::NeedsYou, c.detail.activity.clone());
            }
            if detail.model.is_empty() {
                detail.model = first.get_or_insert_with(starts_with).clone();
            }
            detail.window = st.limits.get(&detail.model).copied().unwrap_or(0);
            let dir = crate::short(dir);
            out.push(Session {
                agent: "opencode",
                pid: p.pid,
                terminal: 0,
                name: crate::project(&dir).to_string(),
                dir,
                phase,
                since: asks.map(|c| c.since).or(s.map(|Of(_, o, _)| o.since)).unwrap_or(p.started),
                started: p.started,
                transcript: None,
                session_id: s.map(|Of(id, ..)| id.to_string()).unwrap_or_default(),
                detail,
            });
        }
    }
    out
}

/// The sessions of `dir` that were asked something, newest change first; a working one changes now.
fn of_folder<'a>(st: &'a State, dir: &str) -> Vec<Of<'a>> {
    let now = crate::now_ms();
    let busy = |o: &Oc| matches!(o.phase, Some(Phase::Working | Phase::NeedsYou));
    let mut v: Vec<Of> = st.sessions.iter().filter(|(_, o)| o.dir == dir && o.parent.is_none() && o.phase.is_some())
        .map(|(id, o)| Of(id, o, if busy(o) { now } else { o.since })).collect();
    v.sort_by_key(|o| std::cmp::Reverse((o.2, o.1.since)));
    v
}

fn cwd(pid: i64) -> String {
    std::fs::read_link(format!("/proc/{pid}/cwd")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Interactive opencode processes of this user (not `opencode service`, `run`, `acp`, `serve` …).
fn tuis() -> Vec<i64> {
    let mut v = Vec::new();
    for (pid, args) in crate::processes("opencode") {
        // A TUI's own helper processes run with the same name: count the topmost only.
        if is_tui(&args) && crate::ppid(pid).and_then(|p| std::fs::read_to_string(format!("/proc/{p}/comm")).ok()).is_none_or(|c| c.trim() != "opencode") {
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
    fn knows_model_context_and_subagents() {
        let mut st = State::default();
        let ev = |t: &str, data: Json| json!({ "type": t, "created": 1, "data": data });
        let m = |id: &str| json!({ "id": id, "providerID": "local" });
        apply(&mut st, &ev("session.created", json!({ "sessionID": "s", "model": m("one"), "location": { "directory": "/p" } })), 10);
        assert_eq!(st.sessions["s"].detail.model, "local/one");
        apply(&mut st, &ev("session.step.started", json!({ "sessionID": "s", "model": m("two") })), 11);
        apply(&mut st, &ev("session.execution.started", json!({ "sessionID": "s" })), 11);
        apply(&mut st, &ev("session.step.ended", json!({ "sessionID": "s", "tokens": { "input": 100, "cache": { "read": 900, "write": 0 } } })), 12);
        assert_eq!((st.sessions["s"].detail.model.as_str(), st.sessions["s"].detail.context), ("local/two", 1000));
        // A subagent's session is newer, but the folder's is its parent.
        apply(&mut st, &ev("session.created", json!({ "sessionID": "c", "parentID": "s", "location": { "directory": "/p" } })), 13);
        apply(&mut st, &ev("session.execution.started", json!({ "sessionID": "c" })), 13);
        assert_eq!(of_folder(&st, "/p").iter().map(|o| o.0).collect::<Vec<_>>(), ["s"]);
        assert_eq!(limits(&json!({ "data": [{ "id": "two", "providerID": "local", "limit": { "context": 5 } }, { "id": "x" }] })), HashMap::from([("local/two".to_string(), 5)]));
        assert_eq!(encoded("/home/user/a b&c"), "/home/user/a%20b%26c");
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
