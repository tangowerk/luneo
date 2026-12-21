//! Test monitors on luneo-wm (B-11): virtual outputs of luneo_wm_v1 v10.
//!
//! luneo-wm gives virtual outputs to luneod only. An agent's test monitor (`test_monitor`
//! create) is one; `exec` with its name as workspace starts the program with its pid claimed
//! (claim_process) before the program runs, so only that process tree's windows go there.
//! Windows of other processes (an app that hands its start to an instance already running in the
//! person's world) stay in the world: the reply says so. luneo-wm reports windows on a virtual
//! output to its creator only (v27 test_window, B-194); screen capture by output name works, and agents' input goes through the
//! output's own seat (control::vout, v11/v12). The program starts held in a session of its own
//! and runs once luneo-wm confirmed the claim (claim_done, v12).
//!
//! Scripts hold one through IPC (`luneo test-output create`, scripts/wm-guest.sh on a luneo-wm
//! host): it lasts as long as their connection; `luneo test-output shot` captures one.

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use luneo_proto::{Error, code};
use wayland_client::Proxy;
use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::agent::Reply;
use super::testmon::{self, Mon};
use crate::app::App;

/// How long luneo-wm gets to announce a new virtual output.
const OUTPUT_WAIT: Duration = Duration::from_secs(2);
/// How long `exec` on a virtual output watches before it replies (its windows can't be seen;
/// also after the program exited: a background child's window may still come).
const SETTLE: Duration = Duration::from_millis(2000);
/// A window on the test monitor answers exec no sooner than this (its first configure settles).
const SEEN: Duration = Duration::from_millis(600);
const POLL: Duration = Duration::from_millis(50);
/// Outputs scripts may hold at once (luneo-wm takes 8 in all; agents have 4).
const MAX_HELD: usize = 4;
/// Live claims luneo-wm takes per output (it answers more with claim_done ok 0).
pub const MAX_CLAIMS: usize = 16;
/// How long luneo-wm gets to answer a claim (claim_done).
const CLAIM_WAIT: Duration = Duration::from_secs(2);

type Done = Box<dyn FnOnce(&mut App, Result<(), String>)>;

/// luneo-wm's interface when it offers virtual outputs (v10).
fn wm(app: &App) -> Result<crate::wmc::Wm, String> {
    let wm = app.core.wm.wm.clone().ok_or("not on luneo-wm")?;
    if wm.version() < 10 {
        return Err(format!("luneo-wm offers luneo_wm_v1 v{} (virtual outputs need v10)", wm.version()));
    }
    Ok(wm)
}

/// An agent's test monitor described for the agent.
pub fn describe(m: &Mon) -> String {
    let (w, h, s) = m.size();
    format!(
        "test monitor {0} ({w}x{h} px, scale {s}) on luneo-wm — exec with workspace \"{0}\" starts programs there, \
         screen:capture with output \"{0}\" looks at it. desktop_state lists its windows (window:close, ui and screen:capture target window take their addresses). \
         Mouse tools on its screenshot (or global points on it) click there with its own pointer; key_press and type_text \
         with output \"{0}\" (or window=<a window there>) type into its window that has the keyboard focus (a click gives it). Its input never touches \
         the user's pointer or focus and isn't paused while they work; holding keys or buttons doesn't work there. \
         The user sees its live picture in luneo's Agents app and can open it in a window (watch it or take it \
         over: then your input there is refused until they hand it back; your own pointer never takes it over).",
        m.name
    )
}

/// Creates virtual output `name`; `done` once its wl_output is there.
fn open(app: &mut App, name: &str, (w, h, scale): (i64, i64, f64), app_id: &str, done: Done) {
    let wm = match wm(app) {
        Ok(w) => w,
        Err(e) => return done(app, Err(e)),
    };
    wm.create_virtual_output(name.to_string(), w as i32, h as i32, scale, app_id.to_string());
    app.flush_wayland();
    wait_output(app, name.to_string(), Instant::now(), done);
}

fn wait_output(app: &mut App, name: String, start: Instant, done: Done) {
    if app.output_by_name(&name).is_some() && app.output_size(Some(&name)).is_some() {
        return done(app, Ok(()));
    }
    if start.elapsed() > OUTPUT_WAIT {
        return done(app, Err(format!("luneo-wm made no output {name} (see its log)")));
    }
    super::control::later(app, POLL, move |app| wait_output(app, name, start, done));
}

/// Removes a virtual output (luneo-wm asks its windows to close).
pub fn remove_output(app: &mut App, name: &str) {
    super::preview::close(app, name);
    super::testsound::sync(app);
    // Agent input there stops at once (its pointer and keyboard go first), and luneod's seat of it.
    super::control::forget_test_output(app, name);
    super::testseat::forget(app, name);
    // Claims still waiting for luneo-wm's answer fail: their programs never start.
    let st = &mut app.cap.testmon.wm;
    st.displays.retain(|(n, _)| n != name);
    let (gone, rest): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut st.pending).into_iter().partition(|p| p.name == name);
    st.pending = rest.into();
    for p in gone {
        (p.done)(app, Err(format!("test monitor {name} was removed")));
    }
    if let Ok(wm) = wm(app) {
        wm.remove_virtual_output(name.to_string());
        app.flush_wayland();
    }
}

/// luneo-wm's side of test monitors that waits for answers.
#[derive(Default)]
pub struct State {
    /// claim_process requests waiting for their claim_done (v12), oldest first.
    pending: std::collections::VecDeque<Pending>,
    next: u64,
    /// The test monitors' own X displays (luneo-wm test_display, v34): output, display.
    displays: Vec<(String, String)>,
}

/// luneo-wm gave test monitor `name` the X display `display`.
pub fn x_display(app: &mut App, name: &str, display: &str) {
    let d = &mut app.cap.testmon.wm.displays;
    d.retain(|(n, _)| n != name);
    d.push((name.to_string(), display.to_string()));
}

/// The X display of test monitor `name`, if it has one.
pub fn display(app: &App, name: &str) -> Option<String> {
    app.cap.testmon.wm.displays.iter().find(|(n, _)| n == name).map(|(_, d)| d.clone())
}

struct Pending {
    id: u64,
    name: String,
    pid: i32,
    done: Done,
}

/// Claims `pid` for output `name`; `done` gets luneo-wm's answer (claim_done, v12; before v12 the
/// claim is taken as done once sent).
fn claim(app: &mut App, name: &str, pid: i32, done: Done) {
    let wm = match wm(app) {
        Ok(w) => w,
        Err(e) => return done(app, Err(e)),
    };
    wm.claim_process(name.to_string(), pid);
    app.flush_wayland();
    if wm.version() < 12 {
        return done(app, Ok(()));
    }
    let st = &mut app.cap.testmon.wm;
    st.next += 1;
    let id = st.next;
    st.pending.push_back(Pending { id, name: name.to_string(), pid, done });
    super::control::later(app, CLAIM_WAIT, move |app| {
        let st = &mut app.cap.testmon.wm;
        let Some(i) = st.pending.iter().position(|p| p.id == id) else { return };
        let p = st.pending.remove(i).expect("found");
        (p.done)(app, Err(format!("luneo-wm didn't answer the claim of pid {} for {} (see its log)", p.pid, p.name)));
    });
}

/// Claims each of `pids` in turn; stops at the first refusal.
fn claim_all(app: &mut App, name: String, mut pids: Vec<i32>, done: Done) {
    if pids.is_empty() {
        return done(app, Ok(()));
    }
    let pid = pids.remove(0);
    if !app.cap.testmon.mons.iter().any(|m| m.name == name) {
        return done(app, Err(format!("{name} was removed")));
    }
    let n = name.clone();
    claim(
        app,
        &n,
        pid,
        Box::new(move |app: &mut App, r| match r {
            Ok(()) => claim_all(app, name, pids, done),
            Err(e) => done(app, Err(e)),
        }),
    );
}

/// luneo-wm's answer to a claim_process (in order, one per request).
pub fn claim_done(app: &mut App, name: &str, pid: i32, ok: bool) {
    let st = &mut app.cap.testmon.wm;
    let Some(i) = st.pending.iter().position(|p| p.name == name && p.pid == pid) else {
        eprintln!("luneod: claim_done for {name} pid {pid} that nobody waits for (late?)");
        return;
    };
    let p = st.pending.remove(i).expect("found");
    let r = if ok { Ok(()) } else { Err(refused(name, pid)) };
    (p.done)(app, r)
}

fn refused(name: &str, pid: i32) -> String {
    format!(
        "luneo-wm refused to take the windows of pid {pid} for {name}: it took {MAX_CLAIMS} running programs already (luneo-wm's limit: remove it and create a new one), or the process ended or may not be claimed"
    )
}

/// `test_monitor` create on luneo-wm: a virtual output for the connection (one per connection;
/// asking again answers with the one it has).
pub fn create(app: &mut App, client: u64, size: (i64, i64, f64), reply: Reply) {
    if let Err(e) = wm(app) {
        return reply(app, Err(e));
    }
    if let Some(m) = testmon::of_client(app, client) {
        let mut t = describe(m);
        if m.size() != size {
            t += " (it existed already: remove it first for another size)";
        }
        return reply(app, Ok((t, Vec::new())));
    }
    let max = testmon::max(app);
    if testmon::agent_mons(app) >= max {
        return reply(app, Err(format!("all {max} test monitors are in use by other agents")));
    }
    let Some(name) = (1..=max + MAX_HELD)
        .map(|i| format!("{}-{i}", testmon::PREFIX))
        .find(|n| !app.cap.testmon.mons.iter().any(|m| &m.name == n) && app.output_by_name(n).is_none())
    else {
        return reply(app, Err("no free test monitor name".into()));
    };
    let agent = app.cap.agent.grants.get(&client).map(|g| g.agent.clone()).unwrap_or_else(|| "agent".into());
    app.cap.testmon.mons.push(Mon::new(name.clone(), client, agent, (size.0, size.1, size.2, 0), false));
    crate::agents::thumb::sync(app);
    let n = name.clone();
    open(
        app,
        &name,
        size,
        "",
        Box::new(move |app: &mut App, r| {
            let r = r.and_then(|()| {
                app.cap.testmon.mons.iter().find(|m| m.name == n).map(describe).ok_or_else(|| "the test monitor was removed".to_string())
            });
            if r.is_err() {
                forget(app, &n);
            } else {
                super::preview::created(app, &n);
                super::testsound::sync(app);
            }
            reply(app, r.map(|t| (t, Vec::new())))
        }),
    );
}

/// Drops an output that failed to come (luneo-wm may still make it: it is removed too).
fn forget(app: &mut App, name: &str) {
    app.cap.testmon.mons.retain(|m| m.name != name);
    crate::agents::thumb::sync(app);
    remove_output(app, name);
}

/// Where capture finds an agent's or a script's virtual output (not part of the screen layout:
/// at its wl_output position, right of the real outputs).
pub(crate) fn out(app: &App, name: &str) -> Option<super::Out> {
    let m = app.cap.testmon.mons.iter().find(|m| m.name == name)?;
    let (w, h) = app.output_size(Some(name))?;
    let (x, y) = app.output_layout().into_iter().find(|o| o.0 == name).map_or((0, 0), |o| o.1);
    Some(super::Out { name: name.to_string(), x: x as f64, y: y as f64, w: w as f64, h: h as f64, scale: m.size().2 })
}

/// Every test monitor's and script's virtual output that luneo-wm made (pointer targets).
pub(crate) fn outs(app: &App) -> Vec<super::Out> {
    app.cap.testmon.mons.iter().filter_map(|m| out(app, &m.name)).collect()
}

/// Whether `name` is a virtual test output on luneo-wm.
pub fn is_virtual(_app: &App, name: &str) -> bool {
    testmon::is_test(name)
}

/// What `exec` prepared for a program on a virtual output.
pub struct Started {
    pub cmd: String,
    /// The test monitor's name.
    pub ws: String,
    /// Start script: waits for a line on stdin, writes its pid, runs the program, writes its
    /// exit code to `exitf`.
    pub script: PathBuf,
    pub exitf: PathBuf,
    pub log: PathBuf,
    /// How long the caller waits for a window (None: reply at once).
    pub wait: Option<Duration>,
}

/// `exec` on a virtual output: luneod starts the script itself, claims its pid for the output,
/// then lets it run the program (its windows can't open before the claim).
pub fn exec(app: &mut App, client: u64, s: Started, reply: Reply) {
    // Only the caller's own test monitor: never another agent's or a script's.
    if testmon::of_client(app, client).is_none_or(|m| m.name != s.ws) {
        return reply(app, Err(format!("{} is not your test monitor (test_monitor create makes yours)", s.ws)));
    }
    if let Err(e) = wm(app) {
        return reply(app, Err(e));
    }
    let before = super::launch::open_windows(app);
    let mut c = crate::spawn::command("sh");
    c.arg(&s.script).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    {
        use std::os::unix::process::CommandExt;
        // A session of its own: luneo-wm then counts every process of it as claimed, also children
        // that fork into the background and get reparented (claim_process, v12). It leads its
        // process group too, which removal signals.
        // SAFETY: setsid is async-signal-safe.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return reply(app, Err(format!("sh: {e}"))),
    };
    let pid = child.id();
    let go = child.stdin.take();
    // The script waits on its stdin: the program runs only once luneo-wm took the claim.
    let ws = s.ws.clone();
    claim(
        app,
        &ws,
        pid as i32,
        Box::new(move |app: &mut App, r| {
            // The agent may have lost its grant or its test monitor while luneo-wm answered: then
            // the held program never runs (its windows would have nowhere to go but the world).
            let r = r.and_then(|()| {
                if !app.cap.agent.grants.contains_key(&client) {
                    return Err("the user stopped the agents".to_string());
                }
                testmon::of_client(app, client).filter(|m| m.name == s.ws).map(|_| ()).ok_or_else(|| format!("test monitor {} was removed", s.ws))
            });
            if let Err(e) = r {
                drop(go);
                // SAFETY: plain kill(2) of the script's own process group (it leads it).
                unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
                let _ = crate::spawn::watch(app, child, None);
                return reply(app, Err(format!("{} was not started: {e}", s.cmd)));
            }
            if let Some(mut go) = go {
                let _ = go.write_all(b"go\n");
            }
            started(app, pid, child, before, s, reply);
        }),
    );
}

/// The claimed start script runs: watch it and reply.
fn started(app: &mut App, pid: u32, child: std::process::Child, before: std::collections::HashSet<String>, s: Started, reply: Reply) {
    let _ = crate::spawn::watch(
        app,
        child,
        Some(Box::new(move |app: &mut App, code| {
            app.cap.launch.exited.insert(pid, code);
            crate::events::exec_ended(app, pid, code);
        })),
    );
    if let Some(m) = app.cap.testmon.mons.iter_mut().find(|m| m.name == s.ws) {
        m.pids.push(pid);
    }
    let placed = &mut app.cap.launch.placed;
    placed.retain(|p| std::path::Path::new(&format!("/proc/{p}")).exists());
    placed.push(pid);
    super::launch::save_placed(&app.cap.launch.placed);
    super::launch::remember_log(app, pid, &s.log);
    let head = format!("started {} (pid {pid}) on test monitor {}; output in {}", s.cmd, s.ws, s.log.display());
    let Some(t) = s.wait else { return reply(app, Ok((head, Vec::new()))) };
    let w = Watch { pid, before, head, s, start: Instant::now(), until: t.max(SETTLE) };
    settle(app, w, reply);
}

struct Watch {
    pid: u32,
    before: std::collections::HashSet<String>,
    head: String,
    s: Started,
    start: Instant,
    until: Duration,
}

/// Watches a program started on a virtual output for a moment: its exit, and windows it (or an
/// instance it handed over to) opened in the person's world.
fn settle(app: &mut App, w: Watch, reply: Reply) {
    let code = std::fs::read_to_string(&w.s.exitf).ok().map(|c| c.trim().to_string());
    let new: Vec<crate::wintypes::Client> =
        super::launch::clients(app).into_iter().filter(|c| c.mapped && !w.before.contains(&c.address)).collect();
    // The program's own: in the script's process tree, or in its process group (left the tree).
    let ours = |c: &crate::wintypes::Client| {
        c.pid > 0
            && (super::launch::descends(c.pid as u32, w.pid)
                || crate::procid::Proc::of(c.pid as i32).and_then(|p| p.pgrp()) == Some(w.pid as i32))
    };
    // Windows on the test monitor come as luneo-wm test windows (v27), in no other list.
    let on_mon: Vec<&crate::wmc::TestWindow> =
        app.core.wm.test_windows.iter().filter(|t| t.output == w.s.ws && t.pid > 0 && {
            let p = t.pid as u32;
            super::launch::descends(p, w.pid) || crate::procid::Proc::of(t.pid as i32).and_then(|x| x.pgrp()) == Some(w.pid as i32)
        }).collect();
    // Its first window on the test monitor answers (with its address, for a sequence's `as`), at the
    // earliest after SEEN; an exit after SETTLE: a program that forks into the background (its window comes from an
    // orphan, outside the claimed parent chain) opens it a moment later (Take 9 #57).
    let arrived = !on_mon.is_empty() && w.start.elapsed() >= SEEN;
    let ended = code.is_some() && w.start.elapsed() >= SETTLE;
    if !arrived && !ended && w.start.elapsed() < w.until {
        super::control::later(app, POLL, move |app| settle(app, w, reply));
        return;
    }
    let (own, other): (Vec<_>, Vec<_>) = new.iter().partition(|c| ours(c));
    let lines = |v: &[&crate::wintypes::Client]| v.iter().map(|c| super::launch::describe(app, c)).collect::<Vec<_>>().join("\n");
    let mut t = w.head.clone();
    let waited = w.start.elapsed().as_secs_f64();
    match &code {
        Some(code) => {
            t += &format!("\nit exited with code {code} (seen after {waited:.1} s). Last output:\n{}", super::launch::tail(&w.s.log, 20));
        }
        None => {
            t += &format!(
                "\nrunning after {waited:.1} s; its windows open on {0} (desktop_state lists them; screen:capture with output \"{0}\" shows them)",
                w.s.ws
            );
        }
    }
    if !on_mon.is_empty() {
        let wins: Vec<String> = on_mon.iter().map(|t| format!("{} {} \"{}\" (pid {})", crate::wmc::addr(t.id), t.app_id, t.title, t.pid)).collect();
        t += &format!("\nits windows on {}:\n{}", w.s.ws, wins.join("\n"));
    }
    if code.is_some() && on_mon.is_empty() && super::launch::tail(&w.s.log, 20).to_lowercase().contains("display") {
        t += "\nX11-only programs can't run on a test monitor (it has no X display): start a Wayland build, or run it on the person's screen with their OK.";
    }
    if !own.is_empty() {
        t += &format!(
            "\nNOT on the test monitor: the program opened windows in the person's world (X windows, which luneo-wm never moves there, or windows of a process that left the program's process tree before they opened, e.g. one that forked into the background); they go when the test monitor is removed:\n{}",
            lines(&own)
        );
    }
    if !other.is_empty() {
        t += &format!(
            "\nmeanwhile new windows opened in the person's world:\n{}\nIf one is this app's, the app handed the start over to an instance already running there (single-instance apps such as Chrome or kitty): that window is in the person's world, not on the test monitor, and it is the person's.",
            lines(&other)
        );
    }
    reply(app, Ok((t, Vec::new())))
}

// ---------------------------------------------------------------------------------------------
// IPC: `luneo test-output`

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct IpcArgs {
    action: String,
    name: String,
    width: Option<i64>,
    height: Option<i64>,
    scale: Option<f64>,
    app_id: Option<String>,
    /// Processes whose windows go there.
    #[serde(default)]
    pids: Vec<i32>,
    /// Also the connecting process (and so every child it starts).
    #[serde(default)]
    claim_self: bool,
    /// Refused (`shot` returns the PNG; earlier clients sent a path).
    file: Option<String>,
}

/// `test_output` requests: `create` holds a virtual output for the connection, `shot` writes a
/// PNG of a test output. The reply comes once it is done.
pub fn ipc(app: &mut App, client: u64, id: u64, params: Json) {
    let done = move |app: &mut App, r: Result<Json, String>| {
        crate::ipc::reply(app, client, id, r.map_err(|e| Error::new(code::INVALID_PARAMS, e)))
    };
    let a: IpcArgs = match serde_json::from_value(params) {
        Ok(a) => a,
        Err(e) => return done(app, Err(e.to_string())),
    };
    match a.action.as_str() {
        "create" => ipc_create(app, client, a, Box::new(done)),
        // scripts/wm-guest.sh asks first: its holder runs as a systemd unit, where the agent that
        // started the script is no longer above it (B-211).
        "check" => {
            let r = dev_only(app, client).map(|()| Json::Null);
            done(app, r)
        }
        "shot" => shot(app, a, Box::new(done)),
        other => done(app, Err(format!("action {other:?}: create, check or shot"))),
    }
}

type JsonDone = Box<dyn FnOnce(&mut App, Result<Json, String>)>;

/// Script-held test outputs (the guest desktop) are for luneo's development: refused to a
/// coding agent of another project (luneo_proto::devonly).
fn dev_only(app: &App, client: u64) -> Result<(), String> {
    let Some(pid) = crate::ipc::peer_pid(app, client) else { return Ok(()) };
    match luneo_proto::devonly::outside_agent(pid) {
        Some((agent, dir)) => {
            eprintln!("luneod: test output refused: {agent} works in {dir} (not a luneo checkout)");
            Err(luneo_proto::devonly::refusal("a script-held test output (the luneo guest desktop)", &agent, &dir))
        }
        None => Ok(()),
    }
}

fn ipc_create(app: &mut App, client: u64, a: IpcArgs, done: JsonDone) {
    if let Err(e) = wm(app) {
        return done(app, Err(e));
    }
    if let Err(e) = dev_only(app, client) {
        return done(app, Err(e));
    }
    let name = a.name;
    if !name.starts_with(&format!("{}-", testmon::PREFIX)) {
        return done(app, Err(format!("name {name:?} must start with {}-", testmon::PREFIX)));
    }
    if app.cap.testmon.mons.iter().any(|m| m.name == name) || app.output_by_name(&name).is_some() {
        return done(app, Err(format!("output {name} exists already")));
    }
    if app.cap.testmon.mons.iter().filter(|m| m.held).count() >= MAX_HELD {
        return done(app, Err(format!("scripts hold {MAX_HELD} test outputs already")));
    }
    let (w, h) = (a.width.unwrap_or(1600), a.height.unwrap_or(900));
    if !(64..=8192).contains(&w) || !(64..=8192).contains(&h) {
        return done(app, Err("width and height: 64..8192".into()));
    }
    let scale = a.scale.filter(|s| *s > 0.0).unwrap_or(1.0).clamp(0.5, 4.0);
    let pids = match claimable(app, client, a.pids, a.claim_self) {
        Ok(p) => p,
        Err(e) => return done(app, Err(e)),
    };
    let who = crate::ipc::peer_pid(app, client).map_or_else(|| "luneo test-output".into(), |p| format!("luneo test-output (pid {p})"));
    app.cap.testmon.mons.push(Mon::new(name.clone(), client, who, (w, h, scale, 0), true));
    let n = name.clone();
    open(
        app,
        &name,
        (w, h, scale),
        a.app_id.as_deref().unwrap_or(""),
        Box::new(move |app: &mut App, r| {
            if let Err(e) = r.and_then(|()| {
                app.cap.testmon.mons.iter().any(|m| m.name == n).then_some(()).ok_or_else(|| "the connection ended".to_string())
            }) {
                forget(app, &n);
                return done(app, Err(e));
            }
            let c = n.clone();
            claim_all(
                app,
                n.clone(),
                pids.clone(),
                Box::new(move |app: &mut App, r| match r {
                    Ok(()) => done(app, Ok(json!({ "output": c, "width": w, "height": h, "scale": scale, "claimed": pids }))),
                    Err(e) => {
                        forget(app, &c);
                        done(app, Err(e))
                    }
                }),
            );
        }),
    );
}

/// The processes a script may claim: itself (`claim_self`) and processes descending from it.
/// Anything else (pid 1, luneod, the person's programs) would send the person's windows to an
/// output they don't see, without a grant: refused.
fn claimable(app: &App, client: u64, pids: Vec<i32>, claim_self: bool) -> Result<Vec<i32>, String> {
    let peer = crate::ipc::peer(app, client).ok_or("the connecting process is unknown (SO_PEERCRED)")?;
    check_claims(peer.pid, std::process::id() as i32, &pids, |p, root| super::launch::descends(p, root))?;
    let mut v = pids;
    if claim_self {
        v.push(peer.pid);
    }
    if v.len() > MAX_CLAIMS {
        return Err(format!("at most {MAX_CLAIMS} processes (luneo-wm's limit)"));
    }
    Ok(v)
}

/// [`claimable`]'s rule: each pid is the caller (`peer`) or descends from it, never pid ≤ 1 or
/// luneod (`own`).
fn check_claims(peer: i32, own: i32, pids: &[i32], descends: impl Fn(u32, u32) -> bool) -> Result<(), String> {
    if peer <= 1 || peer == own {
        return Err(format!("process {peer} can't claim windows"));
    }
    for &p in pids {
        if p <= 1 || p == own || !descends(p as u32, peer as u32) {
            return Err(format!("pid {p}: only the calling process and its children can be claimed"));
        }
    }
    Ok(())
}

/// A PNG of a script's test output (held through `luneo test-output create`; never an agent's
/// test monitor or one of the person's screens), returned in the reply (base64): luneod writes
/// no file for its callers.
fn shot(app: &mut App, a: IpcArgs, done: JsonDone) {
    if !app.cap.testmon.mons.iter().any(|m| m.held && m.name == a.name) {
        return done(app, Err(format!("{}: only test outputs held with luneo test-output create", a.name)));
    }
    if a.file.is_some() {
        return done(app, Err("file: not taken (the PNG comes in the reply)".into()));
    }
    if app.output_by_name(&a.name).is_none() {
        return done(app, Err(format!("no output {}", a.name)));
    }
    super::wl::grab(
        app,
        super::wl::Source::Output(a.name),
        false,
        Box::new(move |app: &mut App, r| {
            let s = match r {
                Ok(s) => s,
                Err(e) => return done(app, Err(e)),
            };
            super::out::background(
                app,
                "luneo-test-shot",
                move || {
                    let png = super::out::png(&s)?;
                    Ok(json!({ "png": super::agent::base64(&png), "width": s.w, "height": s.h }))
                },
                move |app: &mut App, r| done(app, r),
            );
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::check_claims;

    #[test]
    fn scripts_claim_only_themselves_and_their_children() {
        // 100 is the caller; 101 its child; 200 someone else's; 50 is luneod.
        let desc = |p: u32, root: u32| p == root || (p == 101 && root == 100);
        assert!(check_claims(100, 50, &[], desc).is_ok());
        assert!(check_claims(100, 50, &[100, 101], desc).is_ok());
        assert!(check_claims(100, 50, &[200], desc).is_err());
        assert!(check_claims(100, 50, &[1], desc).is_err());
        assert!(check_claims(100, 50, &[0], desc).is_err());
        assert!(check_claims(100, 50, &[50], desc).is_err());
        assert!(check_claims(1, 50, &[], desc).is_err());
        assert!(check_claims(50, 50, &[], desc).is_err());
    }
}
