//! Virtual test monitors for agents (M9c, per agent since M9d): Hyprland headless outputs.
//!
//! Each agent connection with a grant may have one (`LUNEO-TEST-1` … `-4`). Agents start programs
//! there (`exec` with its workspace), look at it (`screen_*` with `output`) and type into its
//! windows without taking the user's focus (`key_press` / `type_text` with `window`; those are not
//! paused while the user types). Hyprland has one seat, so the pointer is shared: after a pointer
//! action on a test monitor the pointer and the keyboard focus go back to where the user had them.
//!
//! The outputs sit far right of the layout with gaps, so the user's pointer can't wander onto
//! them; the user watches them in luneo's preview windows (`preview.rs`). A monitor is removed
//! when its agent asks, when the user ends the grant (kill switch, timeout) and at luneod's start
//! (leftover after a crash). When the connection closes it waits 60 s: a new granted connection
//! of the same agent takes it over. Windows that `exec` started there are closed on removal;
//! other windows come floating to the user's current workspace (nothing is hidden).
//!
//! On luneo-wm a test monitor is a virtual output of luneo_wm_v1 v10 (`testwm`): only windows of
//! processes `exec` started there go to it, and scripts can hold one too (`luneo test-output`).

use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use serde_json::{Value as Json, json};

use super::agent::Reply;
use crate::app::App;

pub const TOOL: &str = "test_monitor";
/// Name prefix of the headless outputs.
pub const PREFIX: &str = "LUNEO-TEST";
/// At most this many test monitors (one per agent connection).
pub(super) const MAX: usize = 4;
/// Gap between the user's layout and a test monitor, and between test monitors (logical px).
const GAP: i64 = 2000;
/// A closed connection's monitor waits this long for its agent to come back.
const GRACE: Duration = Duration::from_secs(60);

pub struct Mon {
    pub name: String,
    /// The agent connection it belongs to (None: connection closed, in its grace time).
    pub owner: Option<u64>,
    pub agent: String,
    /// Wanted mode in px, scale and x (re-applied after Hyprland config reloads).
    want: (i64, i64, f64, i64),
    /// Geometry once applied (logical): x, y, w, h, scale.
    pub geo: Option<(i64, i64, i64, i64, f64)>,
    grace: Option<RegistrationToken>,
    applied: Option<Instant>,
    /// luneo-wm: processes claimed for it (their windows go there), ended when it goes.
    pub pids: Vec<u32>,
    /// luneo-wm: held by a script's IPC connection (`luneo test-output`), not by an agent: no
    /// grace time, untouched by grants and the kill switch.
    pub held: bool,
}

impl Mon {
    pub(super) fn new(name: String, owner: u64, agent: String, want: (i64, i64, f64, i64), held: bool) -> Mon {
        Mon { name, owner: Some(owner), agent, want, geo: None, grace: None, applied: None, pids: Vec::new(), held }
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
        "description": "A virtual monitor of your own for testing apps without disturbing the user (they watch it in a small preview window). action \"create\" (width, height in pixels, default 1920x1080; scale default 1) returns its name (LUNEO-TEST-n), position and workspace: start programs there with exec workspace=<that id>, look with screen_capture/screen_wait output=<its name>, type with key_press/type_text and `window` (these aren't paused while the user works). Mouse tools work there too and aren't paused either: they share the one pointer, so each waits for a short gap in the user's input (milliseconds) and pointer and focus go back to the user after it. action \"remove\" closes it (windows started there with exec are closed, others move to the user's screen); it also goes when the user ends your permission, and 60 s after your connection closes (a new connection of the same agent takes it over). action \"status\" tells whether you have one.",
        "inputSchema": { "type": "object", "properties": {
            "action": { "type": "string", "enum": ["create", "remove", "status"] },
            "width": { "type": "integer" },
            "height": { "type": "integer" },
            "scale": { "type": "number" }
        } }
    })]
}

fn request(app: &App, cmd: &str) -> Result<String, String> {
    app.core.hypr.as_ref().ok_or("no Hyprland connection")?.request(cmd)
}

fn monitors(app: &App) -> Result<Json, String> {
    serde_json::from_str(&request(app, "j/monitors")?).map_err(|e| e.to_string())
}

fn cursor_pos(app: &App) -> Option<(i64, i64)> {
    let v: Json = serde_json::from_str(&request(app, "j/cursorpos").ok()?).ok()?;
    Some((v["x"].as_f64()?.round() as i64, v["y"].as_f64()?.round() as i64))
}

/// A test monitor's entry in `j/monitors`.
fn entry(app: &App, name: &str) -> Option<Json> {
    monitors(app).ok()?.as_array()?.iter().find(|m| m["name"] == name).cloned()
}

fn describe(m: &Json) -> String {
    format!(
        "test monitor {} at {},{} ({}x{} px, scale {}), workspace {} — exec with workspace \"{}\" starts programs there",
        m["name"].as_str().unwrap_or(PREFIX),
        m["x"],
        m["y"],
        m["width"],
        m["height"],
        m["scale"],
        m["activeWorkspace"]["id"],
        m["activeWorkspace"]["id"]
    )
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
        "status" if crate::wmc::on(app) => {
            let t = of_client(app, client).map_or_else(|| "you have no test monitor".to_string(), super::testwm::describe);
            reply(app, Ok((t, Vec::new())))
        }
        "status" => {
            let t = of_client(app, client)
                .map(|m| m.name.clone())
                .and_then(|n| entry(app, &n))
                .map_or_else(|| "you have no test monitor".to_string(), |m| describe(&m));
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

/// Right edge of every output (logical), test monitors included.
fn right_edge(mons: &Json, skip: &str) -> i64 {
    mons.as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["name"] != skip)
        .map(|m| {
            let s = m["scale"].as_f64().unwrap_or(1.0).max(0.1);
            m["x"].as_i64().unwrap_or(0) + (m["width"].as_f64().unwrap_or(0.0) / s).round() as i64
        })
        .max()
        .unwrap_or(0)
}

fn create(app: &mut App, client: u64, args: &Json, reply: Reply) {
    adopt(app, client);
    let w = args["width"].as_i64().unwrap_or(1920).clamp(320, 7680);
    let h = args["height"].as_i64().unwrap_or(1080).clamp(240, 4320);
    let scale = args["scale"].as_f64().unwrap_or(1.0).clamp(0.5, 3.0);
    if crate::wmc::on(app) {
        return super::testwm::create(app, client, (w, h, scale), reply);
    }
    let mons = match monitors(app) {
        Ok(m) => m,
        Err(e) => return reply(app, Err(e)),
    };
    let present = |n: &str| mons.as_array().is_some_and(|a| a.iter().any(|m| m["name"] == n));
    let name = match of_client(app, client) {
        Some(m) => m.name.clone(),
        None => {
            if agent_mons(app) >= MAX {
                return reply(app, Err(format!("all {MAX} test monitors are in use by other agents")));
            }
            let Some(n) = (1..=MAX)
                .map(|i| format!("{PREFIX}-{i}"))
                .find(|n| !app.cap.testmon.mons.iter().any(|m| &m.name == n) && !present(n))
            else {
                return reply(app, Err("no free test monitor name".into()));
            };
            n
        }
    };
    // Right of everything else, with a gap: the user's pointer can't cross into it.
    let x = right_edge(&mons, &name) + GAP;
    // Hyprland centres the pointer on the focused monitor when one is added: put it back after.
    let cursor = cursor_pos(app);
    if !present(&name) {
        match request(app, &format!("output create headless {name}")) {
            Ok(r) if r.trim() == "ok" => {}
            Ok(r) => return reply(app, Err(format!("hyprland: {}", r.trim()))),
            Err(e) => return reply(app, Err(e)),
        }
    }
    let agent = app.cap.agent.grants.get(&client).map(|g| g.agent.clone()).unwrap_or_else(|| "agent".into());
    let want = (w, h, scale, x);
    match app.cap.testmon.mons.iter_mut().find(|m| m.name == name) {
        Some(m) => m.want = want,
        None => app.cap.testmon.mons.push(Mon::new(name.clone(), client, agent, want, false)),
    }
    if let Err(e) = apply(app, &name) {
        return reply(app, Err(e));
    }
    // The new mode applies asynchronously.
    wait_mode(app, name, cursor, 0, reply);
}

/// Sends the monitor rule of a test monitor.
fn apply(app: &mut App, name: &str) -> Result<(), String> {
    let Some(m) = app.cap.testmon.mons.iter_mut().find(|m| m.name == name) else { return Ok(()) };
    let (w, h, scale, x) = m.want;
    m.applied = Some(Instant::now());
    // Windows there never have the user's focus: without no_dim the focus effect (B-099) greys
    // them in every screenshot and recording.
    let lua = format!(
        "hl.monitor({{ output = {0}, mode = \"{w}x{h}@60\", position = \"{x}x0\", scale = {scale} }})\n\
         hl.window_rule({{ name = {1}, match = {{ workspace = {2} }}, no_dim = true }})",
        crate::hypr::lua_str(name),
        crate::hypr::lua_str(&format!("luneo-nodim-{name}")),
        crate::hypr::lua_str(&format!("m[{name}]")),
    );
    request(app, &format!("eval {lua}"))
        .and_then(|r| if r.trim() == "ok" { Ok(()) } else { Err(r) })
        .map_err(|e| format!("hyprland: {}", e.trim()))
}

/// Waits until Hyprland applied the mode and position.
fn wait_mode(app: &mut App, name: String, cursor: Option<(i64, i64)>, tries: u32, reply: Reply) {
    let Some(want) = app.cap.testmon.mons.iter().find(|m| m.name == name).map(|m| m.want) else {
        return reply(app, Err("the test monitor was removed".into()));
    };
    if let Some(m) = entry(app, &name) {
        let ok = m["width"].as_i64() == Some(want.0) && m["height"].as_i64() == Some(want.1) && m["x"].as_i64() == Some(want.3);
        if ok || tries >= 20 {
            note_geo(app, &name, &m);
            if let Some((cx, cy)) = cursor
                && cursor_pos(app) != cursor
            {
                let _ = request(app, &format!("eval hl.dispatch(hl.dsp.cursor.move({{ x = {cx}, y = {cy} }}))"));
            }
            super::preview::open(app, &name);
            let note = if ok { String::new() } else { " (the requested mode did not apply)".into() };
            return reply(app, Ok((format!("{}{note}", describe(&m)), Vec::new())));
        }
    } else if tries >= 20 {
        return reply(app, Err("the headless output did not appear".into()));
    }
    let mut f = Some(reply);
    let r = app.handle().insert_source(calloop::timer::Timer::from_duration(Duration::from_millis(50)), move |_, _, app: &mut App| {
        if let Some(reply) = f.take() {
            wait_mode(app, name.clone(), cursor, tries + 1, reply);
        }
        calloop::timer::TimeoutAction::Drop
    });
    if let Err(e) = r {
        eprintln!("luneod: test monitor timer: {e}");
    }
}

fn note_geo(app: &mut App, name: &str, m: &Json) {
    let s = m["scale"].as_f64().unwrap_or(1.0).max(0.1);
    let geo = (
        m["x"].as_i64().unwrap_or(0),
        m["y"].as_i64().unwrap_or(0),
        (m["width"].as_f64().unwrap_or(0.0) / s).round() as i64,
        (m["height"].as_f64().unwrap_or(0.0) / s).round() as i64,
        s,
    );
    if let Some(t) = app.cap.testmon.mons.iter_mut().find(|t| t.name == name) {
        t.geo = Some(geo);
    }
}

/// Hyprland replaced the runtime monitor rules (config reload): our test monitors get theirs
/// back, so they don't land next to the user's screens.
pub fn monitors_changed(app: &mut App) {
    let Some(h) = app.core.hypr.as_ref() else { return };
    let mut redo = Vec::new();
    for t in &app.cap.testmon.mons {
        let Some(m) = h.model.monitors.iter().find(|m| m.name == t.name) else { continue };
        let (w, hh, _, x) = t.want;
        if m.width == w && m.height == hh && m.x == x {
            continue;
        }
        // Applied moments ago: Hyprland is still busy with it.
        if t.applied.is_some_and(|a| a.elapsed() < Duration::from_secs(2)) {
            continue;
        }
        redo.push(t.name.clone());
    }
    for n in redo {
        let cursor = cursor_pos(app);
        match apply(app, &n) {
            Ok(()) => eprintln!("luneod: re-applied the rule of {n}"),
            Err(e) => eprintln!("luneod: {n}: {e}"),
        }
        if let Some(c) = cursor {
            put_back(app, c, None);
        }
    }
}

/// Removes a test monitor: windows `exec` started there are closed, others come floating to
/// the user's current workspace.
pub fn remove(app: &mut App, name: &str) -> Result<(), String> {
    let mut pids = Vec::new();
    if let Some(i) = app.cap.testmon.mons.iter().position(|m| m.name == name) {
        let m = app.cap.testmon.mons.remove(i);
        if let Some(t) = m.grace {
            app.handle().remove(t);
        }
        pids = m.pids;
    }
    if crate::wmc::on(app) {
        // luneo-wm asks its windows to close and never shows them elsewhere; programs started
        // there that stay are ended like on Hyprland.
        super::testwm::remove_output(app, name);
        // Start scripts lead their process groups: a group whose script ended may still run the program.
        // SAFETY: kill(2) with signal 0 only checks that the group exists.
        pids.retain(|p| std::path::Path::new(&format!("/proc/{p}")).exists() || unsafe { libc::kill(-(*p as i32), 0) } == 0);
        if !pids.is_empty() {
            end_later(app, pids, true);
        }
        return Ok(());
    }
    super::preview::close(app, name);
    let Some(m) = entry(app, name) else { return Ok(()) };
    let id = m["id"].as_i64().unwrap_or(-1);
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let user_ws = h
        .model
        .focused_monitor
        .as_ref()
        .and_then(|f| h.model.monitors.iter().find(|m| &m.name == f))
        .map(|m| m.active_workspace.id);
    let mut lua = String::new();
    let placed = &app.cap.launch.placed;
    let mut own: Vec<u32> = Vec::new();
    for c in h.clients()?.iter().filter(|c| c.monitor == id) {
        let w = crate::hypr::lua_str(&format!("address:{}", c.address));
        // Started there by `exec`: closed. Anything else (moved there): back to the user.
        if placed.iter().any(|&p| super::launch::descends(c.pid as u32, p)) {
            // A close is only a request (a nested compositor ignores it, an editor may ask about
            // unsaved changes): park the window on a hidden special workspace first, so it never
            // lands on the user's screen when the output goes, and end the process if it stays.
            lua.push_str(&format!("hl.dispatch(hl.dsp.window.move({{ workspace = \"{PARK}\", follow = false, window = {w} }}))\n"));
            lua.push_str(&format!("hl.dispatch(hl.dsp.window.close({{ window = {w} }}))\n"));
            if c.pid > 1 {
                own.push(c.pid as u32);
            }
        } else if let Some(ws) = user_ws {
            if !c.floating {
                lua.push_str(&format!("hl.dispatch(hl.dsp.window.float({{ action = \"enable\", window = {w} }}))\n"));
            }
            lua.push_str(&format!("hl.dispatch(hl.dsp.window.move({{ workspace = \"{ws}\", follow = false, window = {w} }}))\n"));
        }
    }
    if !lua.is_empty() {
        let _ = h.request(&format!("eval {lua}"));
    }
    if !own.is_empty() {
        end_later(app, own, false);
    }
    let cursor = cursor_pos(app);
    let r = request(app, &format!("output remove {name}"))?;
    if r.trim() != "ok" {
        return Err(format!("hyprland: {}", r.trim()));
    }
    // Hyprland centres the pointer when the workspace of a removed output moves (sometimes a
    // moment later): put it back unless it moved since.
    if let Some(c) = cursor {
        put_back(app, c, None);
        let mut warped = cursor_pos(app);
        let r = app.handle().insert_source(
            calloop::timer::Timer::from_duration(Duration::from_millis(250)),
            move |_, _, app: &mut App| {
                put_back(app, c, warped.take());
                calloop::timer::TimeoutAction::Drop
            },
        );
        if let Err(e) = r {
            eprintln!("luneod: test monitor timer: {e}");
        }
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

/// Moves the pointer back to `to` if it is elsewhere (and, with `only_from`, still there).
fn put_back(app: &App, to: (i64, i64), only_from: Option<(i64, i64)>) {
    let now = cursor_pos(app);
    if now == Some(to) || only_from.is_some_and(|f| now != Some(f)) {
        return;
    }
    let _ = request(app, &format!("eval hl.dispatch(hl.dsp.cursor.move({{ x = {}, y = {} }}))", to.0, to.1));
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

/// Whether a window is on a test monitor.
pub fn has_window(app: &App, addr: &str) -> bool {
    if !any(app) {
        return false;
    }
    let Some(h) = app.core.hypr.as_ref() else { return false };
    let ids: Vec<i64> = h.model.monitors.iter().filter(|m| is_test(&m.name)).map(|m| m.id).collect();
    h.clients().ok().is_some_and(|cs| cs.iter().any(|c| c.address == addr && ids.contains(&c.monitor)))
}

/// Hidden special workspace for programs an agent started on a test monitor that is going away.
const PARK: &str = "special:luneo-test-park";

/// Programs an agent started on a removed test monitor that ignored the close: SIGTERM after
/// 1 s, SIGKILL after 3 s (only processes still alive with the same start time). `group`: the
/// pids lead their process groups (luneo-wm's start scripts): the whole group gets the signal,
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

/// Leftover test monitors from an earlier run (crash): removed at start.
pub fn clean(app: &mut App) {
    // Programs the last run started there are closed, not handed to the user.
    let old = super::launch::load_placed();
    app.cap.launch.placed.extend(old);
    let Ok(mons) = monitors(app) else { return };
    let names: Vec<String> =
        mons.as_array().into_iter().flatten().filter_map(|m| m["name"].as_str()).filter(|n| is_test(n)).map(str::to_string).collect();
    for n in names {
        match remove(app, &n) {
            Ok(()) => eprintln!("luneod: removed a leftover {n}"),
            Err(e) => eprintln!("luneod: removing a leftover {n}: {e}"),
        }
    }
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
            "seat": super::testseat::state(app).as_array().into_iter().flatten().find(|s| s["output"] == m.name.as_str()),
        }))
        .collect::<Vec<_>>())
}
