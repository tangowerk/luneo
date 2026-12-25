//! Events for agents (B-191): a notification came, a window opened / closed / got a new title, a
//! process ended, a state condition holds. `event:wait` (MCP) answers with the first matching
//! event; `luneo events` follows them as JSON lines (Claude Code's Monitor tool).
//!
//! Content (notification texts, window titles, state values) only with access that covers it
//! (`read` / `desktop`); without, the structure (app, kind, address, pid). `luneo events` started
//! by the user (not under a coding agent) gets everything; under an agent it asks for `read` once.
//! Nothing is watched while nobody waits or follows.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::app::App;

/// MCP tool of `event:wait`.
pub const WAIT: &str = "event_wait";
/// Internal tool `luneo events` calls to start following (not offered to MCP clients).
pub const FOLLOW: &str = "event_follow";
/// IPC event name prefix of followed events (`event.notification` …).
const PREFIX: &str = "event.";

const WAIT_DEFAULT: f64 = 60.0;
/// Builds take long; Claude Code's Monitor watches 30 min at most too.
const WAIT_MAX: f64 = 1800.0;
/// How often state conditions are checked and dead waits dropped.
const TICK: Duration = Duration::from_millis(250);

pub fn tool() -> Json {
    json!({
        "name": WAIT,
        "description": "Wait for an event instead of polling; returns the first match. kind: notification (app, text: regex on the app name / summary + body), window (change: opened (default), closed, title; app: class regex, text: title regex, pid), process (pid ended; exit code if app:exec started it), state (cond \"PATH OP VALUE\" as in `luneo wait`). timeout s (default 60, max 1800). Texts, titles, state need read access. Follow events in the background: `luneo events`.",
        "inputSchema": { "type": "object", "properties": {
            "kind": { "type": "string", "enum": ["notification", "window", "process", "state"] },
            "app": { "type": "string" },
            "text": { "type": "string" },
            "change": { "type": "string", "enum": ["opened", "closed", "title"] },
            "pid": { "type": "integer" },
            "cond": { "type": "string" },
            "timeout": { "type": "number" }
        }, "required": ["kind"] }
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    kind: String,
    app: Option<String>,
    text: Option<String>,
    change: Option<String>,
    pid: Option<i64>,
    cond: Option<String>,
    timeout: Option<f64>,
}

enum Filter {
    Notification { app: Option<regex_lite::Regex>, text: Option<regex_lite::Regex> },
    Window { change: String, app: Option<regex_lite::Regex>, text: Option<regex_lite::Regex>, pid: Option<i64> },
    Process { pid: i64 },
    State(luneo_proto::cond::Cond),
}

impl Filter {
    /// Whether the full event `e` (before redaction) matches.
    fn matches(&self, e: &Json) -> bool {
        let s = |k: &str| e[k].as_str().unwrap_or("");
        let re = |r: &Option<regex_lite::Regex>, t: &str| r.as_ref().is_none_or(|r| r.is_match(t));
        match self {
            Filter::Notification { app, text } => {
                s("kind") == "notification" && re(app, s("app")) && re(text, &format!("{}\n{}", s("summary"), s("body")))
            }
            Filter::Window { change, app, text, pid } => {
                s("kind") == "window"
                    && s("change") == change
                    && re(app, s("class"))
                    && re(text, s("title"))
                    && pid.is_none_or(|p| e["pid"].as_i64() == Some(p))
            }
            Filter::Process { pid } => s("kind") == "process" && e["pid"].as_i64() == Some(*pid),
            Filter::State(_) => false,
        }
    }
}

struct Wait {
    client: u64,
    req: u64,
    filter: Filter,
    /// Content (texts, titles, values) in the answer.
    full: bool,
    start: Instant,
    until: Instant,
    /// pidfd watch of a foreign process.
    pidfd: Option<calloop::RegistrationToken>,
}

#[derive(Default)]
struct Events {
    waits: Vec<Wait>,
    /// Followers started outside a coding agent (the user's own terminal): content without a grant.
    trusted: HashSet<u64>,
    /// address → (class, title, pid) while anyone listens for windows.
    windows: Option<HashMap<String, (String, String, i64)>>,
    tick: Option<calloop::RegistrationToken>,
}

thread_local! {
    static EV: RefCell<Events> = RefCell::new(Events::default());
}

/// What a listener may see.
#[derive(Clone, Copy, PartialEq)]
enum View {
    Full,
    Structure,
}

fn view_of(app: &mut App, client: u64) -> View {
    if EV.with_borrow(|e| e.trusted.contains(&client)) {
        return View::Full;
    }
    match app.cap.agent.scope(client) {
        Some(s) if s.private_reads() => View::Full,
        _ => View::Structure,
    }
}

/// The event as `view` may see it.
fn redact(e: &Json, view: View) -> Json {
    if view == View::Full {
        return e.clone();
    }
    let mut e = e.clone();
    if let Some(m) = e.as_object_mut() {
        for k in ["summary", "body", "title", "value"] {
            m.remove(k);
        }
    }
    e
}

/// Whether anyone listens (a wait or a follower), so sources need to look.
fn listening(app: &App) -> bool {
    EV.with_borrow(|e| !e.waits.is_empty()) || crate::ipc::wants(app, "event.")
}

/// A new event from a source: answers matching waits, sends it to followers.
fn emit(app: &mut App, e: Json) {
    let ready: Vec<Wait> = EV.with_borrow_mut(|ev| {
        let (hit, keep): (Vec<Wait>, Vec<Wait>) = std::mem::take(&mut ev.waits).into_iter().partition(|w| w.filter.matches(&e));
        ev.waits = keep;
        hit
    });
    for w in ready {
        finish(app, w, Ok(e.clone()));
    }
    let name = format!("{PREFIX}{}", e["kind"].as_str().unwrap_or("other"));
    for id in crate::ipc::subscribers(app, &name) {
        let view = view_of(app, id);
        crate::ipc::send_event(app, id, &name, redact(&e, view));
    }
    sync(app);
}

/// Replies to a wait: the event, or why it ended.
fn finish(app: &mut App, w: Wait, r: Result<Json, String>) {
    if let Some(t) = w.pidfd {
        app.handle().remove(t);
    }
    let secs = w.start.elapsed().as_secs_f64();
    let v = match r {
        Ok(e) => {
            let e = redact(&e, if w.full { View::Full } else { View::Structure });
            json!({ "text": format!("{e} (after {secs:.1} s)"), "is_error": false })
        }
        Err(m) => json!({ "text": m, "is_error": true }),
    };
    crate::ipc::reply(app, w.client, w.req, Ok(v));
}

/// Starts or stops the tick and the window snapshot as listeners come and go.
fn sync(app: &mut App) {
    let on = listening(app);
    let need_tick = EV.with_borrow(|e| !e.waits.is_empty());
    if on && EV.with_borrow(|e| e.windows.is_none()) {
        let snap = snapshot(app);
        EV.with_borrow_mut(|e| e.windows = Some(snap));
    } else if !on {
        EV.with_borrow_mut(|e| e.windows = None);
    }
    let has = EV.with_borrow(|e| e.tick.is_some());
    if need_tick && !has {
        let t = app.handle().insert_source(calloop::timer::Timer::from_duration(TICK), |_, _, app: &mut App| {
            tick(app);
            if EV.with_borrow(|e| e.waits.is_empty()) {
                EV.with_borrow_mut(|e| e.tick = None);
                calloop::timer::TimeoutAction::Drop
            } else {
                calloop::timer::TimeoutAction::ToDuration(TICK)
            }
        });
        if let Ok(t) = t {
            EV.with_borrow_mut(|e| e.tick = Some(t));
        }
    }
}

fn snapshot(app: &App) -> HashMap<String, (String, String, i64)> {
    crate::wmc::any_clients(app).into_iter().map(|c| (c.address, (c.class, c.title, c.pid))).collect()
}

/// Timeouts, cancelled or gone callers, state conditions.
fn tick(app: &mut App) {
    let now = Instant::now();
    let state = EV.with_borrow(|e| e.waits.iter().any(|w| matches!(w.filter, Filter::State(_)))).then(|| crate::daemon::introspect(app));
    let mut done: Vec<(Wait, Result<Json, String>)> = Vec::new();
    let alive = crate::ipc::connected;
    let waits = EV.with_borrow_mut(|e| std::mem::take(&mut e.waits));
    let mut keep = Vec::new();
    for w in waits {
        if !alive(app, w.client) || app.cap.agent.is_cancelled(w.client, w.req) {
            if let Some(t) = w.pidfd {
                app.handle().remove(t);
            }
            continue;
        }
        if let (Filter::State(c), Some(st)) = (&w.filter, &state) {
            let (ok, value) = c.eval(st);
            if ok {
                let e = json!({ "kind": "state", "cond": c.paths().join(", "), "value": value });
                done.push((w, Ok(e)));
                continue;
            }
        }
        if now >= w.until {
            let secs = w.until.duration_since(w.start).as_secs_f64();
            done.push((w, Err(format!("no matching event within {secs:.0} s"))));
            continue;
        }
        keep.push(w);
    }
    EV.with_borrow_mut(|e| e.waits.extend(keep));
    for (w, r) in done {
        finish(app, w, r);
    }
    sync(app);
}

/// `event:wait` of MCP client `client`; `trusted`: the palette's own AI.
pub fn wait(app: &mut App, client: u64, req: u64, args: Json, trusted: bool) {
    let fail = |app: &mut App, m: String| crate::ipc::reply(app, client, req, Ok(json!({ "text": format!("error: {m}"), "is_error": true })));
    let a: Args = match serde_json::from_value(args) {
        Ok(a) => a,
        Err(e) => return fail(app, e.to_string()),
    };
    let full = trusted || view_of(app, client) == View::Full;
    let re = |r: &Option<String>, what: &str| -> Result<Option<regex_lite::Regex>, String> {
        r.as_deref().map(|s| regex_lite::Regex::new(&format!("(?i){s}")).map_err(|e| format!("{what}: {e}"))).transpose()
    };
    let need = "needs read access (access:request with scope read)";
    if a.text.is_some() && !full {
        return fail(app, format!("a text filter {need}"));
    }
    let filter = match a.kind.as_str() {
        "notification" => match (re(&a.app, "app"), re(&a.text, "text")) {
            (Ok(app_), Ok(text)) => Filter::Notification { app: app_, text },
            (Err(e), _) | (_, Err(e)) => return fail(app, e),
        },
        "window" => {
            let change = a.change.clone().unwrap_or_else(|| "opened".into());
            if !matches!(change.as_str(), "opened" | "closed" | "title") {
                return fail(app, "change: opened, closed or title".into());
            }
            match (re(&a.app, "app"), re(&a.text, "text")) {
                (Ok(app_), Ok(text)) => Filter::Window { change, app: app_, text, pid: a.pid },
                (Err(e), _) | (_, Err(e)) => return fail(app, e),
            }
        }
        "process" => match a.pid {
            Some(p) if p > 0 => Filter::Process { pid: p },
            _ => return fail(app, "process: give pid".into()),
        },
        "state" => {
            if !full {
                return fail(app, format!("a state condition {need}"));
            }
            match a.cond.as_deref().map(luneo_proto::cond::Cond::parse) {
                Some(Ok(c)) => Filter::State(c),
                Some(Err(e)) => return fail(app, e),
                None => return fail(app, "state: give cond (\"PATH OP VALUE\")".into()),
            }
        }
        k => return fail(app, format!("unknown kind {k:?} (notification, window, process, state)")),
    };
    let secs = a.timeout.unwrap_or(WAIT_DEFAULT).clamp(0.0, WAIT_MAX);
    let start = Instant::now();
    let mut w = Wait { client, req, filter, full, start, until: start + Duration::from_secs_f64(secs), pidfd: None };
    // A process that already ended answers at once; a foreign one is watched by pidfd.
    if let Filter::Process { pid } = w.filter {
        let pid32 = pid as u32;
        if let Some(code) = crate::capture::launch::exit_of(app, pid32) {
            return finish(app, w, Ok(process_event(pid32, Some(code), true)));
        }
        if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return finish(app, w, Ok(json!({ "kind": "process", "pid": pid, "ended": true, "note": "not running" })));
        }
        if !crate::capture::launch::is_own(app, pid32) {
            let Some(fd) = crate::spawn::pidfd(pid32) else {
                return fail(app, format!("can't watch pid {pid}"));
            };
            let src = calloop::generic::Generic::new(fd, calloop::Interest::READ, calloop::Mode::Level);
            let t = app.handle().insert_source(src, move |_, _, app: &mut App| {
                emit(app, process_event(pid32, None, false));
                Ok(calloop::PostAction::Remove)
            });
            w.pidfd = t.ok();
        }
    }
    EV.with_borrow_mut(|e| e.waits.push(w));
    sync(app);
    // A state condition that holds already answers on the first tick (at once would skip the
    // tick's cancellation check; 250 ms is fine).
}

fn process_event(pid: u32, code: Option<Option<i32>>, own: bool) -> Json {
    match code {
        Some(Some(c)) => json!({ "kind": "process", "pid": pid, "ended": true, "own": own, "code": c }),
        Some(None) => json!({ "kind": "process", "pid": pid, "ended": true, "own": own, "signal": true }),
        None => json!({ "kind": "process", "pid": pid, "ended": true, "own": own }),
    }
}

/// `luneo events`: client `client` follows events. Outside a coding agent it sees everything;
/// under one, the structure until the user grants read access (asked now, unless it has it).
pub fn follow(app: &mut App, client: u64, req: u64, agent: Option<String>, under_agent: bool) -> Option<Result<Json, luneo_proto::Error>> {
    crate::ipc::subscribe_to(app, client, PREFIX);
    sync(app);
    let msg = |t: &str| Some(Ok(json!({ "text": t, "is_error": false })));
    if !under_agent {
        EV.with_borrow_mut(|e| e.trusted.insert(client));
        return msg("following all events (started outside a coding agent)");
    }
    if view_of(app, client) == View::Full {
        return msg("following all events (read access granted)");
    }
    // The grant question; its answer is this call's reply. Events flow meanwhile without content.
    let p = json!({ "tool": "access", "args": { "op": "request", "scope": "read" }, "agent": agent.unwrap_or_else(|| "luneo-events".into()) });
    crate::ai::mcp::call(app, client, req, p)
}

/// Whether process `pid` runs under a coding agent luneo knows (any ancestor, through wrappers like
/// `timeout` or `env`): its `luneo events` must ask for read access. Unknown: treated as under one.
pub fn under_agent(pid: i32) -> bool {
    !matches!(above(pid), Above::None)
}

/// The coding agent process `pid` runs under (the nearest ancestor that is one), when that is certain.
pub fn agent_above(pid: i32) -> Option<i32> {
    match above(pid) {
        Above::Agent(p) => Some(p),
        _ => None,
    }
}

enum Above {
    Agent(i32),
    None,
    /// No list of agents, or the chain of parents can't be read.
    Unknown,
}

fn above(pid: i32) -> Above {
    let names: Vec<&str> = crate::optional::Agent::all().map(|a| a.command()).collect();
    // No list, no way to tell.
    if names.is_empty() {
        return Above::Unknown;
    }
    let mut p = pid;
    for _ in 0..64 {
        if p <= 1 {
            return Above::None;
        }
        let comm = std::fs::read_to_string(format!("/proc/{p}/comm")).unwrap_or_default();
        let exe = std::fs::read_link(format!("/proc/{p}/exe")).ok();
        let exe = exe.as_ref().and_then(|e| e.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if names.iter().any(|n| comm.trim() == *n || exe == *n) {
            return Above::Agent(p);
        }
        let Some(pp) = std::fs::read_to_string(format!("/proc/{p}/stat"))
            .ok()
            .and_then(|st| st.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse::<i32>().ok())
        else {
            return Above::Unknown;
        };
        p = pp;
    }
    Above::Unknown
}

/// A client went away.
pub fn client_gone(app: &mut App, client: u64) {
    EV.with_borrow_mut(|e| e.trusted.remove(&client));
    let gone: Vec<Wait> = EV.with_borrow_mut(|e| {
        let (g, k): (Vec<Wait>, Vec<Wait>) = std::mem::take(&mut e.waits).into_iter().partition(|w| w.client == client);
        e.waits = k;
        g
    });
    for w in gone {
        if let Some(t) = w.pidfd {
            app.handle().remove(t);
        }
    }
    sync(app);
}

// ---- sources ----

/// notify::notify took a notification (not one a rule hides).
pub fn notification(app: &mut App, id: u32, from: &str, summary: &str, body: &str) {
    if !listening(app) {
        return;
    }
    emit(app, json!({ "kind": "notification", "id": id, "app": from, "summary": summary, "body": body }));
}

/// A program app:exec started ended (`code` None: a signal).
pub fn exec_ended(app: &mut App, pid: u32, code: Option<i32>) {
    if !listening(app) {
        return;
    }
    emit(app, process_event(pid, Some(code), true));
}

/// luneo-wm's windows may have changed: opened, closed and retitled ones.
pub fn wm_changed(app: &mut App) {
    if !listening(app) {
        return;
    }
    let now = snapshot(app);
    let Some(before) = EV.with_borrow_mut(|e| e.windows.replace(now.clone())) else { return };
    let ev = |change: &str, addr: &str, (class, title, pid): &(String, String, i64)| {
        json!({ "kind": "window", "change": change, "address": addr, "class": class, "title": title, "pid": pid })
    };
    let mut out = Vec::new();
    for (a, w) in &now {
        match before.get(a) {
            None => out.push(ev("opened", a, w)),
            Some(old) if old.1 != w.1 => out.push(ev("title", a, w)),
            _ => {}
        }
    }
    for (a, w) in &before {
        if !now.contains_key(a) {
            out.push(ev("closed", a, w));
        }
    }
    for e in out {
        emit(app, e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_and_redaction() {
        let n = json!({ "kind": "notification", "id": 3, "app": "Mail", "summary": "Build done", "body": "ok" });
        let f = Filter::Notification { app: Some(regex_lite::Regex::new("(?i)mail").unwrap()), text: None };
        assert!(f.matches(&n));
        let f = Filter::Notification { app: None, text: Some(regex_lite::Regex::new("(?i)failed").unwrap()) };
        assert!(!f.matches(&n));
        let r = redact(&n, View::Structure);
        assert!(r.get("summary").is_none() && r.get("body").is_none() && r["app"] == "Mail");
        let w = json!({ "kind": "window", "change": "opened", "address": "0x1", "class": "foot", "title": "t", "pid": 7 });
        let f = Filter::Window { change: "opened".into(), app: None, text: None, pid: Some(7) };
        assert!(f.matches(&w));
        let f = Filter::Window { change: "closed".into(), app: None, text: None, pid: None };
        assert!(!f.matches(&w));
        assert!(Filter::Process { pid: 9 }.matches(&process_event(9, Some(Some(0)), true)));
    }
}
