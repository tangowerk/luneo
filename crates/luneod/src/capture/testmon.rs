//! Virtual test monitors for agents (M9c, per agent since M9d): virtual outputs of luneo_wm_v1
//! v10 (`testwm`).
//!
//! Each agent connection with a grant may have one (`LUNEO-TEST-1` … `-4`). Agents start programs
//! there (`exec` with its workspace), look at it (`screen_*` with `output`) and type into its
//! windows; each has its own seat, so its input never touches the user's pointer or focus and
//! isn't paused while the user works. Only windows of processes `exec` started there go to it,
//! and scripts can hold one too (`luneo test-output`).
//!
//! A monitor is removed when its agent asks, when the user ends the grant (kill switch, timeout)
//! and at luneod's start (leftover after a crash). When the connection closes it waits 60 s: a
//! new granted connection of the same agent takes it over. Programs `exec` started there are
//! ended on removal.

use std::time::Duration;

use calloop::RegistrationToken;
use serde_json::{Value as Json, json};

use super::agent::Reply;
use crate::app::App;

pub const TOOL: &str = "test_monitor";
/// Name prefix of the headless outputs.
pub const PREFIX: &str = "LUNEO-TEST";
/// At most this many test monitors (one per agent connection).
/// Test monitors agents may have at once (setting `max_test_monitors` of Desktop access, 1–16).
pub(super) fn max(app: &App) -> usize {
    crate::optional::number(app, "access", "max_test_monitors").unwrap_or(4).clamp(1, 16) as usize
}
/// A closed connection's monitor waits this long for its agent to come back.
const GRACE: Duration = Duration::from_secs(60);

pub struct Mon {
    pub name: String,
    /// The agent connection it belongs to (None: connection closed, in its grace time).
    pub owner: Option<u64>,
    pub agent: String,
    /// Wanted mode in px, scale and x.
    want: (i64, i64, f64, i64),
    /// Geometry once applied (logical): x, y, w, h, scale.
    pub geo: Option<(i64, i64, i64, i64, f64)>,
    grace: Option<RegistrationToken>,
    /// luneo-wm: processes claimed for it (their windows go there), ended when it goes.
    pub pids: Vec<u32>,
    /// luneo-wm: held by a script's IPC connection (`luneo test-output`), not by an agent: no
    /// grace time, untouched by grants and the kill switch.
    pub held: bool,
}

impl Mon {
    pub(super) fn new(name: String, owner: u64, agent: String, want: (i64, i64, f64, i64), held: bool) -> Mon {
        Mon { name, owner: Some(owner), agent, want, geo: None, grace: None, pids: Vec::new(), held }
    }

    /// Wanted size in px and scale.
    pub fn size(&self) -> (i64, i64, f64) {
        (self.want.0, self.want.1, self.want.2)
    }
}

#[derive(Default)]
pub struct TestMon {
    pub mons: Vec<Mon>,
    /// luneo-wm: claims waiting for claim_done, test seats and input devices (testwm).
    pub wm: super::testwm::State,
    pub seats: super::testseat::State,
}

pub fn is_test(name: &str) -> bool {
    name.starts_with(PREFIX)
}

pub fn tools() -> Vec<Json> {
    vec![json!({
        "name": TOOL,
        "description": "A virtual monitor of your own for testing apps without disturbing the user (they see its live picture small at the bottom right and in the Agents app, and can open it larger). action \"create\" (width, height in pixels, default 1920x1080; scale default 1) returns its name (LUNEO-TEST-n), position and workspace: start programs there with exec workspace=<its name>, look with screen_capture/screen_wait output=<its name>; key and mouse tools work there with its own pointer and keyboard (not paused while the user works, never touching the user's pointer or focus). action \"remove\" closes it (programs started there with exec are ended); it also goes when the user ends your permission, and 60 s after your connection closes (a new connection of the same agent takes it over). action \"status\" tells whether you have one.",
        "inputSchema": { "type": "object", "properties": {
            "action": { "type": "string", "enum": ["create", "remove", "status"] },
            "width": { "type": "integer" },
            "height": { "type": "integer" },
            "scale": { "type": "number" }
        } }
    })]
}

/// The test monitor of a connection.
pub fn of_client(app: &App, client: u64) -> Option<&Mon> {
    app.cap.testmon.mons.iter().find(|m| m.owner == Some(client) && !m.held)
}

pub fn call(app: &mut App, client: u64, args: Json, reply: Reply) {
    match args["action"].as_str().unwrap_or("status") {
        "create" => create(app, client, &args, reply),
        "remove" => {
            let name = of_client(app, client).map(|m| m.name.clone());
            let r = match name {
                Some(n) => remove(app, &n).map(|_| (format!("{n} removed"), Vec::new())),
                None => Ok(("you have no test monitor".into(), Vec::new())),
            };
            reply(app, r)
        }
        "status" => {
            let t = of_client(app, client).map_or_else(|| "you have no test monitor".to_string(), super::testwm::describe);
            reply(app, Ok((t, Vec::new())))
        }
        a => reply(app, Err(format!("action {a:?}: create, remove or status"))),
    }
}

/// A granted connection of an agent whose earlier connection left a monitor in its grace time
/// takes it over.
pub fn adopt(app: &mut App, client: u64) {
    if of_client(app, client).is_some() {
        return;
    }
    let Some(agent) = app.cap.agent.grants.get(&client).map(|g| g.agent.clone()) else { return };
    let Some(i) = app.cap.testmon.mons.iter().position(|m| m.owner.is_none() && !m.held && m.agent == agent) else { return };
    if let Some(t) = app.cap.testmon.mons[i].grace.take() {
        app.handle().remove(t);
    }
    app.cap.testmon.mons[i].owner = Some(client);
    eprintln!("luneod: {} taken over by a new connection of {agent}", app.cap.testmon.mons[i].name);
}

fn create(app: &mut App, client: u64, args: &Json, reply: Reply) {
    adopt(app, client);
    let w = args["width"].as_i64().unwrap_or(1920).clamp(320, 7680);
    let h = args["height"].as_i64().unwrap_or(1080).clamp(240, 4320);
    let scale = args["scale"].as_f64().unwrap_or(1.0).clamp(0.5, 3.0);
    super::testwm::create(app, client, (w, h, scale), reply)
}

/// Removes a test monitor: luneo-wm asks its windows to close and never shows them elsewhere;
/// programs `exec` started there that stay are ended.
pub fn remove(app: &mut App, name: &str) -> Result<(), String> {
    let mut pids = Vec::new();
    if let Some(i) = app.cap.testmon.mons.iter().position(|m| m.name == name) {
        let m = app.cap.testmon.mons.remove(i);
        if let Some(t) = m.grace {
            app.handle().remove(t);
        }
        pids = m.pids;
    }
    super::testwm::remove_output(app, name);
    crate::agents::tell(app);
    // Start scripts lead their process groups: a group whose script ended may still run the program.
    // SAFETY: kill(2) with signal 0 only checks that the group exists.
    pids.retain(|p| std::path::Path::new(&format!("/proc/{p}")).exists() || unsafe { libc::kill(-(*p as i32), 0) } == 0);
    if !pids.is_empty() {
        end_later(app, pids, true);
    }
    Ok(())
}

fn remove_logged(app: &mut App, name: &str) {
    if let Err(e) = remove(app, name) {
        eprintln!("luneod: removing {name}: {e}");
    }
}

/// A connection closed: its monitor waits [`GRACE`] for the agent to come back.
pub fn client_gone(app: &mut App, client: u64) {
    // Scripts' outputs (luneo test-output) last exactly as long as their connection: all of them.
    let held: Vec<String> = app.cap.testmon.mons.iter().filter(|m| m.held && m.owner == Some(client)).map(|m| m.name.clone()).collect();
    for n in held {
        remove_logged(app, &n);
    }
    let Some(i) = app.cap.testmon.mons.iter().position(|m| m.owner == Some(client)) else { return };
    app.cap.testmon.mons[i].owner = None;
    let name = app.cap.testmon.mons[i].name.clone();
    let n = name.clone();
    let t = app.handle().insert_source(calloop::timer::Timer::from_duration(GRACE), move |_, _, app: &mut App| {
        if let Some(m) = app.cap.testmon.mons.iter_mut().find(|m| m.name == n && m.owner.is_none()) {
            m.grace = None;
            remove_logged(app, &n);
        }
        calloop::timer::TimeoutAction::Drop
    });
    match t {
        Ok(t) => app.cap.testmon.mons[i].grace = Some(t),
        Err(e) => {
            eprintln!("luneod: test monitor timer: {e}");
            remove_logged(app, &name);
        }
    }
}

/// Grants changed: monitors of connections without a grant go at once (the user ended it).
pub fn prune(app: &mut App) {
    let gone: Vec<String> = app
        .cap
        .testmon
        .mons
        .iter()
        .filter(|m| !m.held && m.owner.is_some_and(|c| !app.cap.agent.grants.contains_key(&c)))
        .map(|m| m.name.clone())
        .collect();
    for n in gone {
        remove_logged(app, &n);
    }
}

/// Kill switch: every agent's test monitor goes, also those waiting for their agent (scripts'
/// outputs on luneo-wm stay: they are no agent's).
pub fn remove_all(app: &mut App) {
    let all: Vec<String> = app.cap.testmon.mons.iter().filter(|m| !m.held).map(|m| m.name.clone()).collect();
    for n in all {
        remove_logged(app, &n);
    }
}

/// How many test monitors agents have (scripts' outputs don't count).
pub(super) fn agent_mons(app: &App) -> usize {
    app.cap.testmon.mons.iter().filter(|m| !m.held).count()
}

/// Whether any test monitor exists.
pub fn any(app: &App) -> bool {
    agent_mons(app) > 0
}

/// Whether a global logical point lies on a test monitor.
pub fn contains(app: &App, x: f64, y: f64) -> bool {
    app.cap.testmon.mons.iter().filter_map(|m| m.geo).any(|(mx, my, w, h, _)| {
        x >= mx as f64 && y >= my as f64 && x < (mx + w) as f64 && y < (my + h) as f64
    })
}

/// Whether a window is on a test monitor (its windows come as v27 test_window, B-194).
pub fn has_window(app: &App, addr: &str) -> bool {
    any(app) && super::wmlayout::client(app, addr).is_some_and(|c| is_test(&c.output))
}

/// Programs an agent started on a removed test monitor that ignored the close: SIGTERM after
/// 1 s, SIGKILL after 3 s (only processes still alive with the same start time). `group`: the
/// pids lead their process groups (the start scripts): the whole group gets the signal,
/// not only the script waiting for the program.
pub(super) fn end_later(app: &mut App, pids: Vec<u32>, group: bool) {
    let starts: Vec<(u32, Option<String>)> = pids.into_iter().map(|p| (p, proc_start(p))).collect();
    for (delay, sig) in [(1000u64, libc::SIGTERM), (3000, libc::SIGKILL)] {
        let starts = starts.clone();
        let _ = app.handle().insert_source(calloop::timer::Timer::from_duration(Duration::from_millis(delay)), move |_, _, _: &mut App| {
            for (p, st) in &starts {
                let leader = st.is_some() && proc_start(*p) == *st;
                // The group outlives its leader (the start script ended, the program stays): its id
                // can't be reused while it has members, so members left are still ours.
                // SAFETY: kill(2) with signal 0 only checks that the group exists.
                let members = group && proc_start(*p).is_none() && unsafe { libc::kill(-(*p as i32), 0) } == 0;
                if leader || members {
                    eprintln!("luneod: test monitor program {p} ignored the close: signal {sig}");
                    // SAFETY: plain kill(2) on a pid we checked is still the same process.
                    unsafe { libc::kill(if group { -(*p as i32) } else { *p as i32 }, sig) };
                }
            }
            calloop::timer::TimeoutAction::Drop
        });
    }
}

/// A process's start time (/proc stat field 22): tells a pid apart from a reused one.
fn proc_start(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(19).map(str::to_string)
}

/// At start: programs the last run started on test monitors are known again (luneo-wm removes a
/// gone luneod's virtual outputs itself).
pub fn clean(app: &mut App) {
    let old = super::launch::load_placed();
    app.cap.launch.placed.extend(old);
}

pub fn state(app: &App) -> Json {
    json!(app
        .cap
        .testmon
        .mons
        .iter()
        .map(|m| json!({
            "name": m.name,
            "agent": m.agent,
            "connected": m.owner.is_some(),
            "held": m.held,
            "pids": m.pids,
            "geometry": m.geo.map(|g| [g.0, g.1, g.2, g.3]),
            "preview": super::preview::state(app, &m.name),
            "sound": super::testsound::state(app, &m.name),
            "seat": super::testseat::state(app).as_array().into_iter().flatten().find(|s| s["output"] == m.name.as_str()),
        }))
        .collect::<Vec<_>>())
}
