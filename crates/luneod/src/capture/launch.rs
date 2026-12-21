//! Starting programs and finding their windows for agents (M9b): `exec` runs any command
//! (under the agent grant), `window_wait` waits for a window by class, title or process, and
//! `app_launch` over MCP returns the new window's address ([`after_launch`]).
//!
//! Windows are found by polling Hyprland's client list (cheap, only while someone waits). A
//! process owns a window when the window's pid is the process or one of its descendants; apps
//! that hand over to a running instance (browsers) are found by their class instead.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::agent::Reply;
use crate::app::App;
use crate::wintypes::Client;

pub const EXEC: &str = "exec";
pub const WINDOW_WAIT: &str = "window_wait";

/// Default and longest wait for a window.
const WAIT_DEFAULT: f64 = 10.0;
const WAIT_MAX: f64 = 60.0;
/// wait_exit waits longer (a build, a test run).
const WAIT_EXIT_MAX: f64 = 600.0;
const POLL: Duration = Duration::from_millis(100);
/// luneo-wm: how long `exec` with a workspace watches for the program's window to place it.
const PLACE_WAIT: Duration = Duration::from_secs(30);
/// Exit codes kept for `exec` replies.
const KEEP_EXITS: usize = 64;

pub fn is_tool(name: &str) -> bool {
    matches!(name, EXEC | WINDOW_WAIT)
}

/// Tools that need the agent grant (window_wait only reads, like desktop_state).
/// Where `exec`'s pids outlive a luneod restart (the next start closes their windows with a
/// leftover test monitor instead of handing them to the user).
fn placed_file() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/tmp".into());
    PathBuf::from(base).join("luneo-exec-pids")
}

pub(super) fn save_placed(pids: &[u32]) {
    let text: String = pids.iter().map(|p| format!("{p}\n")).collect();
    if let Err(e) = std::fs::write(placed_file(), text) {
        eprintln!("luneod: {}: {e}", placed_file().display());
    }
}

/// Pids `exec` started in an earlier run that still live (read once at start).
pub fn load_placed() -> Vec<u32> {
    let Ok(text) = std::fs::read_to_string(placed_file()) else { return Vec::new() };
    let _ = std::fs::remove_file(placed_file());
    text.lines().filter_map(|l| l.trim().parse().ok()).filter(|p| std::path::Path::new(&format!("/proc/{p}")).exists()).collect()
}

#[derive(Default)]
pub struct Launch {
    /// pid → exit code (None: killed by a signal) of commands started by `exec`.
    pub(super) exited: HashMap<u32, Option<i32>>,
    next: u64,
    /// Start scripts of `exec` with a workspace: their windows on the test monitor are closed
    /// (not parked) when it goes.
    pub placed: Vec<u32>,
    /// pid → output log of commands started by `exec` (debug:output).
    pub logs: HashMap<u32, PathBuf>,
}

pub fn tools() -> Vec<Json> {
    vec![
        json!({
            "name": EXEC,
            "description": "Start a program (e.g. one you just built): cmd = program (path or name in PATH), args, env (extra variables), cwd (absolute). It runs detached in its own scope; stdout and stderr go to a log file (path in the reply). By default waits up to `timeout` s (default 10, at most 60) for the first window of the process (or its children) and returns its address; reports the exit code if it ends before. Needs the user's permission like the screen tools.",
            "inputSchema": { "type": "object", "properties": {
                "cmd": { "type": "string" },
                "args": { "type": "array", "items": { "type": "string" } },
                "env": { "type": "object", "additionalProperties": { "type": "string" } },
                "cwd": { "type": "string" },
                "workspace": { "type": "string", "description": "open its windows on this workspace without switching to it (e.g. the test monitor's workspace from test_monitor)" },
                "wait_window": { "type": "boolean", "description": "default true" },
                "wait_exit": { "type": "boolean", "description": "wait until the program ends (instead of its window) and return its exit code and the end of its output; timeout default 60, at most 600" },
                "timeout": { "type": "number" }
            }, "required": ["cmd"] }
        }),
        json!({
            "name": WINDOW_WAIT,
            "description": "Wait until a window matching all criteria is open; returns its address and geometry: class (exact, any case), title (regex), pid (the process or a child), new_only (ignore windows open now). gone: true waits until none is open (e.g. after window:close or \"Don't Save\"); address names one window. timeout s (default 10, max 60).",
            "inputSchema": { "type": "object", "properties": {
                "address": { "type": "string", "description": "with gone: the window that should close" },
                "gone": { "type": "boolean" },
                "class": { "type": "string" },
                "title": { "type": "string" },
                "pid": { "type": "integer" },
                "new_only": { "type": "boolean" },
                "timeout": { "type": "number" }
            } }
        }),
    ]
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Args {
    cmd: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    cwd: Option<String>,
    workspace: Option<Json>,
    wait_window: Option<bool>,
    wait_exit: Option<bool>,
    timeout: Option<f64>,
    class: Option<String>,
    title: Option<String>,
    pid: Option<u32>,
    new_only: Option<bool>,
    address: Option<String>,
    gone: Option<bool>,
}

/// Ends a window wait early (the process exited).
type Stop = Box<dyn Fn(&App) -> bool>;
/// Gets the window found (None: none in time) and the time waited.
type Found = Box<dyn FnOnce(&mut App, Option<Client>, Duration)>;

/// What a wanted window looks like.
pub struct Want {
    class: Option<String>,
    title: Option<regex_lite::Regex>,
    pid: Option<u32>,
    /// Windows open before: never match.
    before: Option<HashSet<String>>,
    /// pid OR class instead of AND (app launches: the app may hand over to a running instance).
    either: bool,
}

impl Want {
    fn matches(&self, c: &Client) -> bool {
        if !c.mapped || self.before.as_ref().is_some_and(|b| b.contains(&c.address)) {
            return false;
        }
        if let Some(t) = &self.title
            && !t.is_match(&c.title)
        {
            return false;
        }
        let class = self.class.as_ref().map(|w| same_app(w, &c.class));
        let pid = self.pid.map(|p| c.pid > 0 && descends(c.pid as u32, p));
        match (self.either, class, pid) {
            (true, Some(a), Some(b)) => a || b,
            (_, a, b) => a.unwrap_or(true) && b.unwrap_or(true),
        }
    }
}

/// Whether window class `got` belongs to the app whose class is `want`: the same class, or a
/// Chromium browser's app and extension windows (`chrome-<id>-Default`, `crx_<id>`: luneo's browser
/// apps; Take 9 #62: app:launch google-chrome missed its window, the launcher had handed the request
/// to the running browser).
fn same_app(want: &str, got: &str) -> bool {
    if got.eq_ignore_ascii_case(want) {
        return true;
    }
    let w = want.to_ascii_lowercase();
    let chromium = ["google-chrome", "chromium", "chromium-browser", "brave-browser", "microsoft-edge"];
    chromium.iter().any(|b| w.starts_with(b)) && {
        let g = got.to_ascii_lowercase();
        g.starts_with("chrome-") || g.starts_with("crx_") || g.starts_with("brave-") || g.starts_with("msedge-")
    }
}

/// Whether process `p` is `root` or one of its descendants.
pub(crate) fn descends(mut p: u32, root: u32) -> bool {
    for _ in 0..64 {
        if p == root {
            return true;
        }
        if p <= 1 {
            return false;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{p}/stat")) else { return false };
        // pid (comm) state ppid …; comm may contain spaces and parentheses.
        let Some(rest) = stat.rfind(')').map(|i| &stat[i + 1..]) else { return false };
        match rest.split_whitespace().nth(1).and_then(|x| x.parse().ok()) {
            Some(pp) => p = pp,
            None => return false,
        }
    }
    false
}

pub(super) fn clients(app: &App) -> Vec<Client> {
    crate::wmc::any_clients(app)
}

/// Addresses of the windows open now.
pub fn open_windows(app: &App) -> HashSet<String> {
    clients(app).into_iter().map(|c| c.address).collect()
}

/// luneo-wm: the output whose camera shows the window's middle; None while the cameras may be
/// flying (they are stale then) or when no camera shows it.
fn wm_monitor(st: &crate::wmc::State, c: &Client) -> Option<String> {
    if crate::wmc::flying(st) {
        return None;
    }
    crate::wmc::output_at(st, c.at.0 + c.size.0 / 2, c.at.1 + c.size.1 / 2)
}

/// One line about a window (address, class, title, workspace, monitor, pid, geometry).
pub fn describe(app: &App, c: &Client) -> String {
    let mon = wm_monitor(&app.core.wm, c).unwrap_or_else(|| "?".into());
    // `c` is in world coordinates; the reply speaks the layout the pointer tools use.
    let at = super::wmlayout::client(app, &c.address).filter(|l| !l.hidden).map(|l| l.at);
    let at = at.map_or_else(|| "off screen".to_string(), |(x, y)| format!("at {x},{y}"));
    let id = u32::from_str_radix(c.address.trim_start_matches("0x"), 16).unwrap_or(0);
    let place = crate::wmc::stage_where(&app.core.wm, id);
    format!(
        "window {} {} {:?}, {place} (monitor {mon}, pid {}, {at} size {}x{}{}{})",
        c.address,
        c.class,
        c.title,
        c.pid,
        c.size.0,
        c.size.1,
        if c.floating { ", floating" } else { "" },
        if c.full.on() { ", fullscreen" } else { "" }
    )
}

/// Polls until a window matches `want` or `timeout` passes; `done` gets the window (or None).
/// `stop` ends the wait early (e.g. the process exited).
pub fn wait_for(
    app: &mut App,
    want: Want,
    timeout: Duration,
    stop: Option<Stop>,
    done: Found,
) {
    let start = Instant::now();
    poll(app, want, start, timeout, stop, done);
}

fn poll(
    app: &mut App,
    want: Want,
    start: Instant,
    timeout: Duration,
    stop: Option<Stop>,
    done: Found,
) {
    let found = clients(app).into_iter().find(|c| want.matches(c));
    // luneo-wm announces a window before its first configure (0x0, on no screen yet) and the
    // camera then flies to it (positions are stale meanwhile): the reply waits for its place and
    // the landing, and gives it as it is only when the wait ends.
    let placed = |c: &Client| c.size != (0, 0) && !crate::wmc::flying(&app.core.wm);
    if let Some(c) = found.as_ref().filter(|c| placed(c)) {
        return done(app, Some(c.clone()), start.elapsed());
    }
    if start.elapsed() >= timeout || stop.as_ref().is_some_and(|f| f(app)) {
        return done(app, found, start.elapsed());
    }
    let mut next = Some((want, stop, done));
    let r = app.handle().insert_source(calloop::timer::Timer::from_duration(POLL), move |_, _, app: &mut App| {
        if let Some((want, stop, done)) = next.take() {
            poll(app, want, start, timeout, stop, done);
        }
        calloop::timer::TimeoutAction::Drop
    });
    if let Err(e) = r {
        eprintln!("luneod: window wait timer: {e}");
    }
}

pub fn call(app: &mut App, client: u64, tool: &str, args: Json, reply: Reply) {
    let a: Args = match serde_json::from_value(if args.is_null() { json!({}) } else { args }) {
        Ok(a) => a,
        Err(e) => return reply(app, Err(e.to_string())),
    };
    match tool {
        EXEC => exec(app, client, a, reply),
        WINDOW_WAIT => window_wait(app, a, reply),
        _ => reply(app, Err(format!("unknown tool {tool}"))),
    }
}

fn timeout(a: &Args) -> Duration {
    Duration::from_secs_f64(a.timeout.unwrap_or(WAIT_DEFAULT).clamp(0.0, WAIT_MAX))
}

fn window_wait(app: &mut App, a: Args, reply: Reply) {
    if a.class.is_none() && a.title.is_none() && a.pid.is_none() && a.address.is_none() {
        return reply(app, Err("give class, title, pid or address".into()));
    }
    let title = match a.title.as_deref().map(regex_lite::Regex::new).transpose() {
        Ok(t) => t,
        Err(e) => return reply(app, Err(format!("title: {e}"))),
    };
    if a.gone == Some(true) {
        let want = Want { class: a.class.clone(), title, pid: a.pid, before: None, either: false };
        return wait_gone(app, want, a.address.clone(), Instant::now(), timeout(&a), reply);
    }
    if a.address.is_some() {
        return reply(app, Err("address only works with gone: true (an open window's address is already known)".into()));
    }
    let before = a.new_only.unwrap_or(false).then(|| open_windows(app));
    let want = Want { class: a.class.clone(), title, pid: a.pid, before, either: false };
    let t = timeout(&a);
    wait_for(
        app,
        want,
        t,
        None,
        Box::new(move |app: &mut App, c, waited| match c {
            Some(c) => reply(app, Ok((format!("{} (after {:.1} s)", describe(app, &c), waited.as_secs_f64()), Vec::new()))),
            None => reply(app, Err(format!("no matching window within {:.1} s", t.as_secs_f64()))),
        }),
    );
}

/// window:wait gone: polls until no window matches `want` (and `addr`, if given).
fn wait_gone(app: &mut App, want: Want, addr: Option<String>, start: Instant, t: Duration, reply: Reply) {
    let open: Vec<Client> = clients(app)
        .into_iter()
        .filter(|c| addr.as_deref().is_none_or(|a| c.address == a))
        .filter(|c| (want.class.is_none() && want.title.is_none() && want.pid.is_none()) || want.matches(c))
        .collect();
    if open.is_empty() {
        return reply(app, Ok((format!("no such window open (after {:.1} s)", start.elapsed().as_secs_f64()), Vec::new())));
    }
    if start.elapsed() >= t {
        let names: Vec<String> = open.iter().map(|c| format!("{} {:?}", c.address, c.title)).collect();
        return reply(app, Err(format!("still open after {:.1} s: {} (an app may be asking for confirmation: look at the screen)", t.as_secs_f64(), names.join(", "))));
    }
    let mut next = Some((want, addr, reply));
    let r = app.handle().insert_source(calloop::timer::Timer::from_duration(POLL), move |_, _, app: &mut App| {
        if let Some((want, addr, reply)) = next.take() {
            wait_gone(app, want, addr, start, t, reply);
        }
        calloop::timer::TimeoutAction::Drop
    });
    if let Err(e) = r {
        eprintln!("luneod: window wait timer: {e}");
    }
}

fn log_dir() -> PathBuf {
    let base = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(base).join("luneo-agent")
}

/// The last `n` lines of a file.
pub(super) fn remember_log(app: &mut App, pid: u32, log: &std::path::Path) {
    let logs = &mut app.cap.launch.logs;
    if logs.len() >= KEEP_EXITS {
        logs.clear();
    }
    logs.insert(pid, log.to_path_buf());
}

/// The exit code of a command `exec` started: Some(None) killed by a signal, None still running.
pub fn exit_of(app: &App, pid: u32) -> Option<Option<i32>> {
    app.cap.launch.exited.get(&pid).copied()
}

/// Whether `exec` started `pid` (its end comes with an exit code, B-191 events).
pub fn is_own(app: &App, pid: u32) -> bool {
    app.cap.launch.logs.contains_key(&pid) || app.cap.launch.placed.contains(&pid)
}

pub fn log_folder() -> PathBuf {
    log_dir()
}

pub(super) fn tail(path: &PathBuf, n: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn exec(app: &mut App, client: u64, a: Args, reply: Reply) {
    let Some(cmd) = a.cmd.clone().filter(|c| !c.trim().is_empty()) else {
        return reply(app, Err("cmd missing".into()));
    };
    let cmd = super::expand_home(&cmd);
    if let Err(e) = crate::spawn::guest_line_gate(std::iter::once(cmd.as_str())) {
        return reply(app, Err(e));
    }
    let cwd = match &a.cwd {
        Some(d) => {
            let d = PathBuf::from(super::expand_home(d));
            if !d.is_absolute() || !d.is_dir() {
                return reply(app, Err(format!("cwd {}: needs an existing absolute directory", d.display())));
            }
            Some(d)
        }
        None => std::env::var_os("HOME").map(PathBuf::from),
    };
    app.cap.launch.next += 1;
    let base = std::path::Path::new(&cmd).file_name().and_then(|f| f.to_str()).unwrap_or("cmd").to_string();
    let log = log_dir().join(format!("exec-{}-{base}.log", app.cap.launch.next));
    let file = match std::fs::create_dir_all(log_dir()).and_then(|_| File::create(&log)) {
        Ok(f) => f,
        Err(e) => return reply(app, Err(format!("{}: {e}", log.display()))),
    };
    let err = match file.try_clone() {
        Ok(f) => f,
        Err(e) => return reply(app, Err(e.to_string())),
    };
    if a.wait_exit == Some(true) && a.workspace.is_some() {
        return reply(app, Err("wait_exit works without workspace (a program placed on a workspace is started by the compositor, luneo can't see its end)".into()));
    }
    if let Some(ws) = &a.workspace {
        let ws = match ws {
            Json::String(s) => s.trim().to_string(),
            Json::Number(n) => n.to_string(),
            _ => String::new(),
        };
        if ws.is_empty() {
            return reply(app, Err("workspace: a name or id".into()));
        }
        drop((file, err));
        return exec_on(app, client, a, cmd, cwd, ws, log, reply);
    }
    let mut argv = vec![cmd.clone()];
    argv.extend(a.args.iter().cloned());
    let argv = crate::spawn::session_argv(&argv);
    let mut c = crate::spawn::command(&argv[0]);
    // luneo-wm: the program's window takes the focus (an xdg-activation token; the caller's env wins).
    c.args(&argv[1..]).envs(crate::activation::launch_env()).envs(&a.env).stdin(Stdio::null()).stdout(Stdio::from(file)).stderr(Stdio::from(err));
    if let Some(d) = &cwd {
        c.current_dir(d);
    }
    // Children must not inherit our blocked signal mask (calloop Signals blocks SIGTERM …).
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        c.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            libc::setsid();
            Ok(())
        });
    }
    let before = open_windows(app);
    let child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return reply(app, Err(format!("{cmd}: {e}"))),
    };
    let pid = child.id();
    let _ = crate::spawn::watch(
        app,
        child,
        Some(Box::new(move |app: &mut App, code| {
            let ex = &mut app.cap.launch.exited;
            if ex.len() >= KEEP_EXITS {
                ex.clear();
            }
            ex.insert(pid, code);
            crate::events::exec_ended(app, pid, code);
        })),
    );
    remember_log(app, pid, &log);
    let head = format!("started {cmd} (pid {pid}); output in {}", log.display());
    if a.wait_exit == Some(true) {
        let t = Duration::from_secs_f64(a.timeout.unwrap_or(60.0).clamp(0.0, WAIT_EXIT_MAX));
        return wait_exit(app, pid, head, log, Instant::now(), t, reply);
    }
    if !a.wait_window.unwrap_or(true) {
        return reply(app, Ok((head, Vec::new())));
    }
    let want = Want { class: None, title: None, pid: Some(pid), before: Some(before), either: false };
    let t = timeout(&a);
    wait_for(
        app,
        want,
        t,
        Some(Box::new(move |app: &App| app.cap.launch.exited.contains_key(&pid))),
        Box::new(move |app: &mut App, c, waited| {
            let text = match (c, app.cap.launch.exited.get(&pid)) {
                (Some(c), _) => format!("{head}\n{} (after {:.1} s)", describe(app, &c), waited.as_secs_f64()),
                (None, Some(code)) => {
                    let code = code.map_or("a signal".to_string(), |c| format!("code {c}"));
                    format!("{head}\nit exited with {code} after {:.1} s, without a window. Last output:\n{}", waited.as_secs_f64(), tail(&log, 20))
                }
                (None, None) => format!("{head}\nno window within {:.0} s (still running; window:wait with pid {pid} waits longer)", t.as_secs_f64()),
            };
            reply(app, Ok((text, Vec::new())))
        }),
    );
}

/// Polls until `exec`'s process `pid` ended (wait_exit), then replies with code and output.
fn wait_exit(app: &mut App, pid: u32, head: String, log: PathBuf, start: Instant, t: Duration, reply: Reply) {
    if let Some(code) = app.cap.launch.exited.get(&pid).copied() {
        let code = code.map_or("a signal".to_string(), |c| format!("code {c}"));
        let text = format!("{head}\nexited with {code} after {:.1} s. Last output:\n{}", start.elapsed().as_secs_f64(), tail(&log, 40));
        return reply(app, Ok((text, Vec::new())));
    }
    if start.elapsed() >= t {
        let text = format!("{head}\nstill running after {:.0} s (pid {pid}; debug:output shows its log)", t.as_secs_f64());
        return reply(app, Ok((text, Vec::new())));
    }
    super::control::later(app, POLL, move |app| wait_exit(app, pid, head, log, start, t, reply));
}

/// Shell single quotes.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `exec` with a workspace (luneo-wm's, or a test monitor's): a small script records the
/// program's pid and exit code in files next to the log; its window goes to the workspace once it
/// comes (place_on).
#[allow(clippy::too_many_arguments)]
fn exec_on(app: &mut App, client: u64, a: Args, cmd: String, cwd: Option<PathBuf>, ws: String, log: PathBuf, reply: Reply) {
    let stem = log.with_extension("");
    let (script, pidf, exitf) = (stem.with_extension("sh"), stem.with_extension("pid"), stem.with_extension("exit"));
    // Numbering restarts with luneod: files of an earlier run must not answer for this one.
    let _ = (std::fs::remove_file(&pidf), std::fs::remove_file(&exitf));
    // A luneo-wm test monitor takes windows of claimed processes only: the script waits for a
    // line on stdin, sent once luneod claimed its pid (testwm::exec).
    let on_wm_test = super::testmon::is_test(&ws);
    // X programs there get the test monitor's own X display (luneo-wm v34, B-211 step 4); without
    // one no DISPLAY: an X-only program fails instead of opening on the person's screen (Take 9 #56).
    let x = on_wm_test.then(|| match super::testwm::display(app, &ws) {
        Some(d) => format!("export DISPLAY={}\n", sh_quote(&d)),
        None => "unset DISPLAY\n".to_string(),
    });
    let mut sh = x.map(|x| String::from("read -r _go || exit 1\n") + &x).unwrap_or_default();
    sh += &(String::from("echo $$ > ") + &sh_quote(&pidf.to_string_lossy()) + "\n");
    if let Some(d) = &cwd {
        sh += &format!("cd {} || exit 127\n", sh_quote(&d.to_string_lossy()));
    }
    for (k, v) in &a.env {
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return reply(app, Err(format!("env: bad name {k:?}")));
        }
        // The person's displays stay out of reach of a test monitor's programs.
        if on_wm_test && matches!(k.as_str(), "DISPLAY" | "WAYLAND_DISPLAY" | "WAYLAND_SOCKET") {
            return reply(app, Err(format!("env: {k} is set by luneo on a test monitor")));
        }
        sh += &format!("export {k}={}\n", sh_quote(v));
    }
    sh += &sh_quote(&cmd);
    for x in &a.args {
        sh += " ";
        sh += &sh_quote(x);
    }
    sh += &format!(
        " < /dev/null > {log} 2>&1\necho $? > {exit}.tmp && mv {exit}.tmp {exit}\n",
        log = sh_quote(&log.to_string_lossy()),
        exit = sh_quote(&exitf.to_string_lossy())
    );
    if let Err(e) = std::fs::write(&script, sh) {
        return reply(app, Err(format!("{}: {e}", script.display())));
    }
    if on_wm_test {
        let wait = a.wait_window.unwrap_or(true).then(|| timeout(&a));
        return super::testwm::exec(app, client, super::testwm::Started { cmd, ws, script, exitf, log, wait }, reply);
    }
    let line = format!("sh {}", sh_quote(&script.to_string_lossy()));
    // luneo-wm has no exec rules: luneod starts it, and once its window is there place_on moves
    // it to the workspace (wmc::route leaves the process tree alone).
    if let Err(e) = crate::ui::exec(app, &line) {
        return reply(app, Err(e));
    }
    let before = open_windows(app);
    let started = Instant::now();
    pid_then(app, pidf, started, Box::new(move |app: &mut App, pid| {
        let Some(pid) = pid else {
            return reply(app, Err(format!("{cmd} did not start (see {})", log.display())));
        };
        let placed = &mut app.cap.launch.placed;
        placed.retain(|p| std::path::Path::new(&format!("/proc/{p}")).exists());
        placed.push(pid);
        save_placed(&app.cap.launch.placed);
        remember_log(app, pid, &log);
        let head = format!("started {cmd} (pid {pid}) on workspace {ws}; output in {}", log.display());
        {
            // No exec rule: the window goes to the workspace whenever it comes (up to PLACE_WAIT),
            // also without wait_window or after the reply's own wait ran out.
            let (ws, exitf) = (ws.clone(), exitf.clone());
            let want = Want { class: None, title: None, pid: Some(pid), before: Some(before.clone()), either: false };
            wait_for(
                app,
                want,
                PLACE_WAIT,
                Some(Box::new(move |_: &App| exitf.exists())),
                Box::new(move |app: &mut App, c, _| {
                    if let Some(c) = c {
                        place_on(app, c, &ws);
                    }
                }),
            );
        }
        if !a.wait_window.unwrap_or(true) {
            return reply(app, Ok((head, Vec::new())));
        }
        let exit_code = {
            let exitf = exitf.clone();
            move || std::fs::read_to_string(&exitf).ok().map(|s| s.trim().to_string())
        };
        let ended = exit_code.clone();
        let want = Want { class: None, title: None, pid: Some(pid), before: Some(before), either: false };
        let t = timeout(&a);
        wait_for(
            app,
            want,
            t,
            Some(Box::new(move |_: &App| ended().is_some())),
            Box::new(move |app: &mut App, c, waited| {
                // Move the window where it was asked for (place_on above may not have run yet).
                let c = c.map(|c| place_on(app, c, &ws));
                let text = match (c, exit_code()) {
                    (Some(c), _) => format!("{head}\n{} (after {:.1} s)", describe(app, &c), waited.as_secs_f64()),
                    (None, Some(code)) => format!(
                        "{head}\nit exited with code {code} after {:.1} s, without a window. Last output:\n{}",
                        waited.as_secs_f64(),
                        tail(&log, 20)
                    ),
                    (None, None) => format!(
                        "{head}\nno window within {:.0} s (still running; window:wait with pid {pid} waits longer)",
                        t.as_secs_f64()
                    ),
                };
                reply(app, Ok((text, Vec::new())))
            }),
        );
    }));
}

/// Moves a window to workspace `ws` (an id or a name) unless it is there; returns it as it is now.
fn place_on(app: &mut App, c: Client, ws: &str) -> Client {
    if crate::wintypes::place_name(app, &c) == ws || c.place.id().is_some_and(|i| i.to_string() == ws) {
        return c;
    }
    let st = &app.core.wm;
    let (Some(wm), Ok(id)) = (st.wm.clone(), u32::from_str_radix(c.address.trim_start_matches("0x"), 16)) else { return c };
    let place = match crate::wmc::ws_by(st, ws) {
        Some(to) => {
            wm.move_window_to(id, to, 0);
            crate::wintypes::Place::of_ws(to)
        }
        None => {
            wm.move_window(id, ws.to_string());
            crate::wintypes::Place::Pending(ws.to_string())
        }
    };
    eprintln!("luneod: exec: window {} moved to workspace {ws}", c.address);
    // The move is asynchronous (the workspace changes with luneo-wm's events): take the window as
    // luneod knows it now (position) and name the workspace it is going to.
    let fresh = crate::wmc::clients(app).into_iter().find(|x| x.address == c.address).unwrap_or(c);
    Client { place, ..fresh }
}

type PidDone = Box<dyn FnOnce(&mut App, Option<u32>)>;

/// Waits (up to 3 s) for the start script's pid file.
fn pid_then(app: &mut App, pidf: PathBuf, started: Instant, done: PidDone) {
    if let Some(pid) = std::fs::read_to_string(&pidf).ok().and_then(|s| s.trim().parse().ok()) {
        return done(app, Some(pid));
    }
    if started.elapsed() > Duration::from_secs(3) {
        return done(app, None);
    }
    let mut next = Some((pidf, done));
    let r = app.handle().insert_source(calloop::timer::Timer::from_duration(Duration::from_millis(20)), move |_, _, app: &mut App| {
        if let Some((pidf, done)) = next.take() {
            pid_then(app, pidf, started, done);
        }
        calloop::timer::TimeoutAction::Drop
    });
    if let Err(e) = r {
        eprintln!("luneod: exec pid timer: {e}");
    }
}

/// After `app_launch` over MCP: waits for the app's new window (its process tree or its class).
pub fn after_launch(app: &mut App, before: HashSet<String>, state: &Json, effect: String, reply: Reply) {
    let pid = state["pid"].as_u64().map(|p| p as u32);
    let id = state["id"].as_str().unwrap_or("");
    let class = state["wm_class"].as_str().filter(|c| !c.is_empty()).map(str::to_string).unwrap_or_else(|| {
        // Without StartupWMClass the class is usually the desktop id without `.desktop`.
        id.trim_end_matches(".desktop").to_string()
    });
    let unit_id = crate::spawn::unit_part(id.trim_end_matches(".desktop"));
    // Only luneo's own scopes tell whether the app still runs (not with uwsm or scopes off).
    let scoped = app.core.config.desktop.app_scopes && !crate::spawn::uwsm() && crate::spawn::has("systemd-run");
    let want = Want { class: Some(class), title: None, pid, before: Some(before), either: true };
    wait_for(
        app,
        want,
        Duration::from_secs_f64(WAIT_DEFAULT),
        None,
        Box::new(move |app: &mut App, c, waited| {
            let text = match c {
                Some(c) => format!("{effect}\n{} (after {:.1} s)", describe(app, &c), waited.as_secs_f64()),
                None => {
                    let gone = match pid {
                        Some(p) => !std::path::Path::new(&format!("/proc/{p}")).exists(),
                        None => scoped && !app_scope_running(&unit_id),
                    };
                    if gone {
                        format!(
                            "{effect}\nno new window within {WAIT_DEFAULT:.0} s, and the app's process has already exited: it crashed or failed to start, or it handed the request to an instance that was already running (look for an existing window). debug:journal with the app's name may show its error."
                        )
                    } else {
                        format!(
                            "{effect}\nno new window within {WAIT_DEFAULT:.0} s, the app is still running{} (it may start slowly, open on another workspace or have no window)",
                            pid.map_or(String::new(), |p| format!("; window:wait with pid {p} or the app's class waits longer"))
                        )
                    }
                }
            };
            reply(app, Ok((text, Vec::new())))
        }),
    );
}

/// After `app:open` (Take 10 #88): the new window the file or page opened in, by address. A browser
/// may show a window for a moment before it becomes the page's own app: a window gone 0.7 s later
/// doesn't count, the next new one does.
pub fn after_open(app: &mut App, before: HashSet<String>, effect: String, reply: Reply) {
    let started = Instant::now();
    let want = Want { class: None, title: None, pid: None, before: Some(before.clone()), either: false };
    wait_for(
        app,
        want,
        Duration::from_secs_f64(WAIT_DEFAULT),
        None,
        Box::new(move |app: &mut App, c, _| {
            let Some(c) = c else {
                return reply(app, Ok((format!("{effect}\nno new window within {WAIT_DEFAULT:.0} s (it may have opened in a window that was already there)"), Vec::new())));
            };
            let addr = c.address.clone();
            let t = calloop::timer::Timer::from_duration(Duration::from_millis(700));
            let mut pending = Some((before, effect, reply));
            let _ = app.handle().insert_source(t, move |_, _, app: &mut App| {
                let Some((mut before, effect, reply)) = pending.take() else { return calloop::timer::TimeoutAction::Drop };
                match crate::wmc::any_clients(app).into_iter().find(|w| w.address == addr) {
                    Some(c) => {
                        let text = format!("{effect}\n{} (after {:.1} s)", describe(app, &c), started.elapsed().as_secs_f64());
                        reply(app, Ok((text, Vec::new())));
                    }
                    None if started.elapsed() < Duration::from_secs_f64(WAIT_DEFAULT) => {
                        before.insert(addr.clone());
                        after_open(app, before, effect, reply);
                    }
                    None => reply(app, Ok((format!("{effect}\nits window closed again"), Vec::new()))),
                }
                calloop::timer::TimeoutAction::Drop
            });
        }),
    );
}

/// Whether an app scope luneo started for desktop id `unit_id` still runs
/// (`app-luneo-<id>-….scope`, see `spawn::scoped`). Unknown (no systemctl) counts as running.
fn app_scope_running(unit_id: &str) -> bool {
    let out = crate::spawn::command("systemctl")
        .args(["--user", "list-units", "--plain", "--no-legend", "--state=active,activating"])
        .arg(format!("app-luneo-{unit_id}-*"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => !String::from_utf8_lossy(&o.stdout).trim().is_empty(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_app_windows_count_for_the_browser() {
        assert!(same_app("google-chrome", "Google-chrome"));
        assert!(same_app("google-chrome", "chrome-abcdefghijklmnop-Default"));
        assert!(same_app("chromium", "crx_abcdefghijklmnop"));
        assert!(!same_app("kitty", "chrome-abcdefghijklmnop-Default"));
        assert!(!same_app("google-chrome", "kitty"));
    }

    #[test]
    fn own_process_descends_from_itself_and_its_parent() {
        // The parent, not init: processes started by `docker exec` (GitHub Actions) have no
        // ancestor pid 1 inside the container.
        let me = std::process::id();
        let parent = std::os::unix::process::parent_id();
        assert!(descends(me, me));
        assert!(descends(me, parent));
        assert!(!descends(parent, me));
    }

    fn client_at(at: (i64, i64), size: (i64, i64)) -> Client {
        Client {
            address: "0x1".into(),
            class: String::new(),
            title: String::new(),
            workspace: crate::wintypes::WsRef { id: 1, name: "1".into() },
            mapped: true,
            focus_history: 0,
            pid: 1,
            at,
            size,
            floating: false,
            pinned: false,
            hidden: false,
            fullscreen: 0,
            monitor: 0,
            stable_id: String::new(),
            output: String::new(),
            place: Default::default(),
            full: Default::default(),
        }
    }

    #[test]
    fn monitor_is_unknown_while_the_camera_flies() {
        let mut st = crate::wmc::State::default();
        st.cameras.push(("DP-1".into(), 0, 0, 1600, 900));
        let c = client_at((100, 100), (400, 300));
        assert_eq!(wm_monitor(&st, &c).as_deref(), Some("DP-1"));
        st.fly_until = Some(Instant::now() + Duration::from_secs(1));
        assert_eq!(wm_monitor(&st, &c), None);
        st.fly_until = Some(Instant::now() - Duration::from_millis(1));
        assert_eq!(wm_monitor(&st, &c).as_deref(), Some("DP-1"));
        let off = client_at((5000, 100), (400, 300));
        assert_eq!(wm_monitor(&st, &off), None);
    }
}
