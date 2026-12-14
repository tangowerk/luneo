//! Test monitors on luneo-wm (B-11): virtual outputs of luneo_wm_v1 v10.
//!
//! luneo-wm gives virtual outputs to luneod only. An agent's test monitor (`test_monitor`
//! create) is one; `exec` with its name as workspace starts the program with its pid claimed
//! (claim_process) before the program runs, so only that process tree's windows go there.
//! Windows of other processes (an app that hands its start to an instance already running in the
//! person's world) stay in the world: the reply says so. luneo-wm doesn't list windows on a
//! virtual output and gives them no pointer or keyboard; screen capture by output name works.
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
/// How long `exec` on a virtual output watches before it replies (its windows can't be seen).
const SETTLE: Duration = Duration::from_millis(2000);
const POLL: Duration = Duration::from_millis(50);
/// Outputs scripts may hold at once (luneo-wm takes 8 in all; agents have 4).
const MAX_HELD: usize = 4;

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
         screen:capture with output \"{0}\" looks at it. luneo-wm doesn't list its windows (window tools don't see them) \
         and gives them no mouse or keyboard input yet. It has no preview window for the user.",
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
    if let Ok(wm) = wm(app) {
        wm.remove_virtual_output(name.to_string());
        app.flush_wayland();
    }
}

fn claim(app: &App, name: &str, pid: i32) -> Result<(), String> {
    wm(app)?.claim_process(name.to_string(), pid);
    app.flush_wayland();
    Ok(())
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
    if testmon::agent_mons(app) >= testmon::MAX {
        return reply(app, Err(format!("all {} test monitors are in use by other agents", testmon::MAX)));
    }
    let Some(name) = (1..=testmon::MAX)
        .map(|i| format!("{}-{i}", testmon::PREFIX))
        .find(|n| !app.cap.testmon.mons.iter().any(|m| &m.name == n) && app.output_by_name(n).is_none())
    else {
        return reply(app, Err("no free test monitor name".into()));
    };
    let agent = app.cap.agent.grants.get(&client).map(|g| g.agent.clone()).unwrap_or_else(|| "agent".into());
    app.cap.testmon.mons.push(Mon::new(name.clone(), client, agent, (size.0, size.1, size.2, 0), false));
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
            }
            reply(app, r.map(|t| (t, Vec::new())))
        }),
    );
}

/// Drops an output that failed to come (luneo-wm may still make it: it is removed too).
fn forget(app: &mut App, name: &str) {
    app.cap.testmon.mons.retain(|m| m.name != name);
    remove_output(app, name);
}

/// Where capture finds an agent's or a script's virtual output (not part of the screen layout:
/// at its wl_output position, right of the real outputs).
pub(crate) fn out(app: &App, name: &str) -> Option<super::Out> {
    if !crate::wmc::on(app) {
        return None;
    }
    let m = app.cap.testmon.mons.iter().find(|m| m.name == name)?;
    let (w, h) = app.output_size(Some(name))?;
    let (x, y) = app.output_layout().into_iter().find(|o| o.0 == name).map_or((0, 0), |o| o.1);
    Some(super::Out { name: name.to_string(), x: x as f64, y: y as f64, w: w as f64, h: h as f64, scale: m.size().2 })
}

/// Whether `name` is a virtual test output on luneo-wm (it takes no input).
pub fn is_virtual(app: &App, name: &str) -> bool {
    crate::wmc::on(app) && testmon::is_test(name)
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
pub fn exec(app: &mut App, s: Started, reply: Reply) {
    let Some(i) = app.cap.testmon.mons.iter().position(|m| m.name == s.ws) else {
        return reply(app, Err(format!("no test monitor {} (test_monitor create makes one)", s.ws)));
    };
    if let Err(e) = wm(app) {
        return reply(app, Err(e));
    }
    let before = super::launch::open_windows(app);
    let mut c = crate::spawn::command("sh");
    c.arg(&s.script).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return reply(app, Err(format!("sh: {e}"))),
    };
    let pid = child.id();
    let go = child.stdin.take();
    if let Err(e) = claim(app, &s.ws, pid as i32) {
        let _ = child.kill();
        let _ = crate::spawn::watch(app, child, None);
        return reply(app, Err(e));
    }
    // The claim is on its way to luneo-wm ahead of anything the program sends: now it may start.
    if let Some(mut go) = go {
        let _ = go.write_all(b"go\n");
    }
    let _ = crate::spawn::watch(
        app,
        child,
        Some(Box::new(move |app: &mut App, code| {
            app.cap.launch.exited.insert(pid, code);
        })),
    );
    app.cap.testmon.mons[i].pids.push(pid);
    let placed = &mut app.cap.launch.placed;
    placed.retain(|p| std::path::Path::new(&format!("/proc/{p}")).exists());
    placed.push(pid);
    super::launch::save_placed(&app.cap.launch.placed);
    super::launch::remember_log(app, pid, &s.log);
    let head = format!("started {} (pid {pid}) on test monitor {}; output in {}", s.cmd, s.ws, s.log.display());
    let Some(t) = s.wait else { return reply(app, Ok((head, Vec::new()))) };
    let w = Watch { pid, before, head, s, start: Instant::now(), until: t.min(SETTLE) };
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
    if code.is_none() && w.start.elapsed() < w.until {
        super::control::later(app, POLL, move |app| settle(app, w, reply));
        return;
    }
    let new: Vec<crate::wintypes::Client> =
        super::launch::clients(app).into_iter().filter(|c| c.mapped && !w.before.contains(&c.address)).collect();
    let (own, other): (Vec<_>, Vec<_>) = new.iter().partition(|c| c.pid > 0 && super::launch::descends(c.pid as u32, w.pid));
    let lines = |v: &[&crate::wintypes::Client]| v.iter().map(|c| super::launch::describe(app, c)).collect::<Vec<_>>().join("\n");
    let mut t = w.head.clone();
    let waited = w.start.elapsed().as_secs_f64();
    match &code {
        Some(code) => {
            t += &format!("\nit exited with code {code} after {waited:.1} s. Last output:\n{}", super::launch::tail(&w.s.log, 20));
        }
        None => {
            t += &format!(
                "\nrunning after {waited:.1} s; its windows open on {0} (luneo-wm doesn't list them: screen:capture with output \"{0}\" shows them)",
                w.s.ws
            );
        }
    }
    if !own.is_empty() {
        t += &format!(
            "\nNOT on the test monitor: the program opened X windows, which luneo-wm never moves to a test monitor; they are in the person's world:\n{}",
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
    /// `shot`: the PNG to write (absolute).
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
        "shot" => shot(app, a, Box::new(done)),
        other => done(app, Err(format!("action {other:?}: create or shot"))),
    }
}

type JsonDone = Box<dyn FnOnce(&mut App, Result<Json, String>)>;

fn ipc_create(app: &mut App, client: u64, a: IpcArgs, done: JsonDone) {
    if let Err(e) = wm(app) {
        return done(app, Err(format!("{e} (on Hyprland: hyprctl output create headless)")));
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
    let mut pids = a.pids;
    if a.claim_self {
        match crate::ipc::peer_pid(app, client) {
            Some(p) => pids.push(p),
            None => return done(app, Err("the connecting process is unknown (SO_PEERCRED)".into())),
        }
    }
    let who = crate::ipc::peer_pid(app, client).map_or_else(|| "luneo test-output".into(), |p| format!("luneo test-output (pid {p})"));
    app.cap.testmon.mons.push(Mon::new(name.clone(), client, who, (w, h, scale, 0), true));
    let n = name.clone();
    open(
        app,
        &name,
        (w, h, scale),
        a.app_id.as_deref().unwrap_or(""),
        Box::new(move |app: &mut App, r| {
            let r = r.and_then(|()| {
                if !app.cap.testmon.mons.iter().any(|m| m.name == n) {
                    return Err("the connection ended".to_string());
                }
                for p in &pids {
                    claim(app, &n, *p)?;
                }
                Ok(json!({ "output": n, "width": w, "height": h, "scale": scale, "claimed": pids }))
            });
            if r.is_err() {
                forget(app, &n);
            }
            done(app, r)
        }),
    );
}

/// A PNG of a test output (agents' and scripts' alike; never one of the person's screens).
fn shot(app: &mut App, a: IpcArgs, done: JsonDone) {
    if !testmon::is_test(&a.name) {
        return done(app, Err(format!("{}: only test outputs ({}-…)", a.name, testmon::PREFIX)));
    }
    let Some(file) = a.file.map(PathBuf::from).filter(|f| f.is_absolute()) else {
        return done(app, Err("file: an absolute path".into()));
    };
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
                    std::fs::write(&file, png).map_err(|e| format!("{}: {e}", file.display()))?;
                    Ok(json!({ "file": file, "width": s.w, "height": s.h }))
                },
                move |app: &mut App, r| done(app, r),
            );
        }),
    );
}
