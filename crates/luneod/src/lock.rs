//! Lock screen supervision and logind.
//!
//! luneod starts `luneo-lock` (separate binary: the password never enters this process) in its
//! own systemd scope, so a luneod restart does not take the lock screen with it. Its stdout says
//! `locked` / `unlocked`. If it dies while the session is locked, the compositor keeps the
//! session locked and we start a new instance at once, which takes the lock over
//! (`misc:allow_session_lock_restore`); after repeated crashes the new one draws on the CPU.
//!
//! logind (system bus): a delay inhibitor holds suspend until the lock is up
//! (`PrepareForSleep`), `loginctl lock-session` arrives as the session's `Lock` signal, and
//! `LockedHint` follows our state. `suspend` asks logind to sleep.

use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::process::Stdio;
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use dbus::blocking::LocalConnection;
use dbus::channel::MatchingReceiver;
use dbus::message::MatchRule;
use dbus::{Message, MessageType};
use serde_json::{Value as Json, json};

use crate::app::App;

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const CALL: Duration = Duration::from_secs(2);
/// Environment variables that make the dynamic loader, the Vulkan loader or iconv load other
/// code (luneo-wm's privileged::INJECTING_VARS is the same list).
pub const INJECTING_VARS: [&str; 8] = [
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "VK_LAYER_PATH",
    "VK_INSTANCE_LAYERS",
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
    "GCONV_PATH",
];

/// First check of the lock before sleep.
const SLEEP_WAIT: Duration = Duration::from_secs(3);
/// Longest wait while a locker is still being (re)started: just under logind's default
/// InhibitDelayMaxSec (5 s), after which logind sleeps anyway.
const SLEEP_MAX: Duration = Duration::from_millis(4500);
/// Crashes within this window make the next instance draw on the CPU.
const CRASH_WINDOW: Duration = Duration::from_secs(30);
/// Crashes within the window after which we stop restarting (and say so).
const CRASH_LIMIT: usize = 5;

/// luneo-lock's marker of a real lock (see luneo-lock's `marker_path`). A guest has none to
/// adopt: its luneo-lock names its marker after the guest's display (`luneo-lock-guest-…`),
/// which the user's luneod never reads, and the guest never reads the user's.
fn marker_path() -> Option<std::path::PathBuf> {
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let name = marker_name(crate::guest().then_some(display.as_str()))?;
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| std::path::PathBuf::from(d).join(name))
}

/// The marker luneo-lock writes while locked (crates/lock `runtime_name`): a guest's carries its
/// display, so a guest luneod and the user's never adopt each other's lock.
fn marker_name(guest_display: Option<&str>) -> Option<String> {
    match guest_display {
        None => Some("luneo-lock.locked".into()),
        Some("") => None,
        Some(d) => Some(format!("luneo-lock-guest-{d}.locked")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Unlocked,
    /// luneo-lock started, compositor not yet confirmed.
    Locking,
    Locked,
}

pub struct Lock {
    pub state: State,
    /// pid of the running luneo-lock.
    pid: Option<u32>,
    crashes: Vec<Instant>,
    pub last_error: Option<String>,
    pub since: Option<Instant>,
    logind: Option<Logind>,
    /// Sleep is waiting for the lock (inhibitor released once locked or after SLEEP_WAIT).
    sleep_pending: Option<RegistrationToken>,
    /// Hibernate after suspend, asked once (C-05).
    pub ask: crate::sleepask::State,
}

impl Default for Lock {
    fn default() -> Self {
        Lock { state: State::Unlocked, pid: None, crashes: Vec::new(), last_error: None, since: None, logind: None, sleep_pending: None, ask: Default::default() }
    }
}

struct Logind {
    conn: LocalConnection,
    inbox: Rc<RefCell<Vec<Message>>>,
    session: Option<dbus::Path<'static>>,
    inhibitor: Option<OwnedFd>,
    /// Keeps logind from acting on the closed lid (`hold_lid`).
    lid: Option<OwnedFd>,
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to a connection/pipe that outlives the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

/// Path of the luneo-lock binary: next to luneod, else from PATH.
pub(crate) fn lock_bin() -> String {
    if let Some(b) = guest_lock_bin(crate::guest(), std::env::var("LUNEO_LOCK_BIN").ok()) {
        return b;
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("luneo-lock")))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "luneo-lock".into())
}

/// `LUNEO_LOCK_BIN` (a debug luneo-lock for the guest's lock tests, W6): only in a guest.
fn guest_lock_bin(guest: bool, var: Option<String>) -> Option<String> {
    var.filter(|b| guest && !b.is_empty())
}

pub(crate) fn lock_argv(app: &App, cpu: bool) -> Vec<String> {
    let (base, tokens) = app.core.config.theme_tokens();
    let mut v = vec![lock_bin(), "--theme".into(), base.as_str().into()];
    for (k, t) in tokens {
        v.push("--override".into());
        v.push(format!("{k}={}", t.to_arg()));
    }
    if cpu {
        v.push("--cpu".into());
    }
    v
}

/// Screensaver on the lock screen (B-059): after the current saver time without input, at once
/// when the idle chain locks while the desktop's screensaver is on.
fn saver_args(app: &App) -> Vec<String> {
    let idle = &app.core.config.idle;
    let after = idle.times(crate::power::on_battery(app)).saver_after_s;
    if !idle.enabled || after == 0 {
        return Vec::new();
    }
    let c = &app.core.config.screensaver;
    let fps = if crate::power::on_battery(app) { c.fps_battery } else { c.fps };
    let mut v = vec![
        "--saver".into(),
        format!("{},{},{},{},{}", c.activity, c.chaos, c.density, fps, c.clock as u8),
        "--saver-after".into(),
        after.to_string(),
    ];
    if crate::saver::shown(app) {
        v.push("--saver-now".into());
    }
    v
}

/// Locks the session (no-op while locked or locking).
pub fn lock(app: &mut App) -> Result<(), String> {
    if app.core.lock.state != State::Unlocked {
        return Ok(());
    }
    spawn(app)
}

fn spawn(app: &mut App) -> Result<(), String> {
    let l = &mut app.core.lock;
    l.crashes.retain(|t| t.elapsed() < CRASH_WINDOW);
    let cpu = l.crashes.len() >= 2;
    let mut argv = lock_argv(app, cpu);
    argv.extend(saver_args(app));
    // Own scope: survives a luneod restart (the unit's cgroup would be killed with us).
    let mut cmd = if has_systemd_run() {
        let mut c = crate::spawn::command("systemd-run");
        c.args(&crate::spawn::systemd_run_scope()[1..]);
        c.args(["--slice=session-graphical.slice", "--"]);
        c.args(&argv);
        c
    } else {
        let mut c = crate::spawn::command(&argv[0]);
        c.args(&argv[1..]);
        c
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    // No variables that load other code into the locker (luneo-wm refuses a locker that has
    // them, privileged::injects_code), and no implicit Vulkan layers (loader ≥ 1.3.234).
    for k in crate::lock::INJECTING_VARS {
        cmd.env_remove(k);
    }
    cmd.env("VK_LOADER_LAYERS_DISABLE", "~implicit~");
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
    let mut child = cmd.spawn().map_err(|e| format!("luneo-lock: {e}"))?;
    let pid = child.id();
    // Before luneo-lock asks to lock: luneo-wm grants the lock to this pid only.
    crate::wmc::expect_locker(app, pid);
    let stdout = child.stdout.take().ok_or("luneo-lock: no stdout")?;
    let l = &mut app.core.lock;
    l.pid = Some(pid);
    if l.state == State::Unlocked {
        l.state = State::Locking;
        l.since = Some(Instant::now());
    }
    l.last_error = None;
    let raw = stdout.as_raw_fd();
    let mut reader = BufReader::new(stdout);
    let r = app.handle().insert_source(Generic::new(Fd(raw), Interest::READ, Mode::Level), move |_, _, app: &mut App| {
        // One read may bring several lines: handle all that are buffered.
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return Ok(PostAction::Remove),
                Ok(_) => match line.trim() {
                    "locked" if app.core.lock.pid == Some(pid) => set_state(app, State::Locked),
                    "unlocked" if app.core.lock.pid == Some(pid) => set_state(app, State::Unlocked),
                    _ => {}
                },
            }
            if reader.buffer().is_empty() {
                return Ok(PostAction::Continue);
            }
        }
    });
    if let Err(e) = r {
        eprintln!("luneod: luneo-lock stdout: {e}");
    }
    let _ = crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, code| exited(app, pid, code))));
    broadcast(app);
    Ok(())
}

fn has_systemd_run() -> bool {
    use std::sync::OnceLock;
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("systemd-run").is_file()))
    })
}

fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    let l = &mut app.core.lock;
    if l.pid != Some(pid) {
        return;
    }
    l.pid = None;
    let held = l.state == State::Locked;
    if !held {
        // Never held the lock: luneo-wm must not keep expecting this pid.
        crate::wmc::expect_locker(app, 0);
    }
    // On luneo-wm a refusal can also mean the pid wasn't announced in time: start a new locker
    // (counted like a crash) rather than give up at once.
    let refused_on_wm = code == Some(3);
    let l = &mut app.core.lock;
    match (code, l.state) {
        (Some(0), _) => set_state(app, State::Unlocked),
        (Some(3), State::Locking) if refused_on_wm => {
            l.crashes.retain(|t| t.elapsed() < CRASH_WINDOW);
            l.crashes.push(Instant::now());
            if l.crashes.len() >= CRASH_LIMIT {
                gave_up(app, "luneo-wm refused the lock screen repeatedly; see `journalctl --user -u luneod`".into());
                return;
            }
            eprintln!("luneod: luneo-wm refused the lock; starting luneo-lock again");
            respawn(app);
        }
        // Never locked: refused (another lock screen) or setup error (missing PAM file).
        (Some(2 | 3), State::Locking) => {
            let msg = if code == Some(2) {
                "luneo-lock could not start (PAM file missing?); see `journalctl --user -u luneod`".to_string()
            } else {
                "the compositor refused the lock (another lock screen active?)".to_string()
            };
            gave_up(app, msg);
        }
        // Died while locking or locked: the compositor may hold the lock already (it is
        // requested before the first frame), so the safe answer is a new lock screen.
        (c, State::Locking | State::Locked) => {
            l.crashes.retain(|t| t.elapsed() < CRASH_WINDOW);
            l.crashes.push(Instant::now());
            if l.crashes.len() >= CRASH_LIMIT {
                gave_up(app, format!("luneo-lock keeps crashing (exit {c:?}); switch to a TTY and run `luneo lock` there"));
                return;
            }
            eprintln!("luneod: luneo-lock died (exit {c:?}); restarting it");
            respawn(app);
        }
        (_, State::Unlocked) => {}
    }
}

fn respawn(app: &mut App) {
    if let Err(e) = spawn(app) {
        eprintln!("luneod: {e}");
        gave_up(app, e);
    }
}

fn gave_up(app: &mut App, msg: String) {
    eprintln!("luneod: {msg}");
    app.core.lock.last_error = Some(msg.clone());
    set_state(app, State::Unlocked);
    lock_failed(app, &msg);
}

/// Shows an urgent item: the user believes the screen is locked when it is not.
fn lock_failed(app: &mut App, msg: &str) {
    let mut item = crate::items::needs("lock-failed", "lock", "Screen not locked", msg, crate::items::Urgency::Urgent);
    item.dismissable = true;
    crate::status::add_item(app, item);
}

fn set_state(app: &mut App, s: State) {
    let l = &mut app.core.lock;
    if l.state == s {
        return;
    }
    l.state = s;
    eprintln!("luneod: screen {}", match s { State::Locked => "locked", State::Unlocked => "unlocked", State::Locking => "locking" });
    match s {
        State::Locked => {
            crate::notify::digest::away(app);
            if app.core.items.remove("lock-failed").is_some() {
                app.items_changed(None);
            }
            release_sleep(app);
        }
        State::Unlocked => {
            app.core.lock.since = None;
            crate::notify::digest::back(app);
            release_sleep(app);
            // Hold the next sleep again until the lock is up.
            take_inhibitor(app);
            crate::sleepask::unlocked(app);
            crate::lid::unlocked(app);
        }
        State::Locking => {}
    }
    set_locked_hint(app, s == State::Locked);
    crate::idle::lock_changed(app);
    broadcast(app);
}

/// The session is locked (or the lock is coming up).
/// The running luneo-lock luneod started.
pub fn locker_pid(app: &App) -> Option<u32> {
    app.core.lock.pid
}

pub fn is_locked(app: &App) -> bool {
    app.core.lock.state != State::Unlocked
}

fn broadcast(app: &mut App) {
    let st = state(app);
    crate::ipc::broadcast(app, "lock", st);
}

pub fn state(app: &App) -> Json {
    let l = &app.core.lock;
    json!({
        "state": l.state,
        "pid": l.pid,
        "error": l.last_error,
        "logind": l.logind.as_ref().map(|g| json!({ "session": g.session.as_ref().map(|p| p.to_string()), "inhibitor": g.inhibitor.is_some() })),
    })
}

/// After a luneod restart: a lock marker means the session is (or was) locked by luneo-lock.
/// A live instance is adopted; a dead one crashed while we were away, so a new lock screen
/// takes the lock over.
fn adopt(app: &mut App) {
    let Some(marker) = marker_path() else { return };
    let Ok(text) = std::fs::read_to_string(&marker) else { return };
    let pid = text.trim().parse::<u32>().ok();
    let comm = pid.map(|p| std::fs::read_to_string(format!("/proc/{p}/comm")).unwrap_or_default());
    let alive = comm.as_deref().is_some_and(|c| c.trim() == "luneo-lock");
    // SAFETY: plain syscall; a non-negative result is a new fd we own.
    let fd = pid.filter(|_| alive).map(|p| unsafe { libc::syscall(libc::SYS_pidfd_open, p as libc::pid_t, 0) });
    let Some(fd) = fd.filter(|fd| *fd >= 0) else {
        eprintln!("luneod: lock marker without a running luneo-lock; locking again");
        let _ = std::fs::remove_file(&marker);
        app.core.lock.state = State::Locked; // so the crash path counts it
        respawn(app);
        return;
    };
    let pid = pid.expect("pid");
    let fd = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd as i32) };
    eprintln!("luneod: adopting running luneo-lock (pid {pid})");
    let l = &mut app.core.lock;
    l.pid = Some(pid);
    l.state = State::Locked;
    l.since = Some(Instant::now());
    let _ = app.handle().insert_source(Generic::new(fd, Interest::READ, Mode::Level), move |_, _, app: &mut App| {
        if app.core.lock.pid == Some(pid) {
            app.core.lock.pid = None;
            // No exit code for a non-child: a clean unlock removes the marker, a crash leaves it.
            let crashed = marker_path().is_some_and(|m| m.exists());
            if crashed {
                let _ = marker_path().map(std::fs::remove_file);
                eprintln!("luneod: adopted luneo-lock died while locked; restarting it");
                respawn(app);
            } else {
                set_state(app, State::Unlocked);
            }
        }
        Ok(PostAction::Remove)
    });
}

// ---------------------------------------------------------------------------------------------
// logind

pub fn start(app: &mut App) {
    // A guest shares the user's runtime dir and logind session: it must neither adopt the user's
    // lock screen (which sealed all agent input in the guest) nor follow or set their lock state.
    // Its own guest-named marker only (marker_path); the logind part below stays the user's.
    adopt(app);
    if crate::guest() {
        return;
    }
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::System) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            eprintln!("luneod: system bus: {e}; no lock before sleep");
            return;
        }
    };
    let session = session_path(&conn);
    let rules = [
        format!("type='signal',sender='{LOGIND}',interface='{MANAGER}',member='PrepareForSleep'"),
        session
            .as_ref()
            .map(|p| format!("type='signal',sender='{LOGIND}',interface='{SESSION}',path='{p}'"))
            .unwrap_or_default(),
    ];
    for r in rules.iter().filter(|r| !r.is_empty()) {
        if let Err(e) = conn.add_match_no_cb(r) {
            eprintln!("luneod: logind match: {e}");
        }
    }
    let inbox: Rc<RefCell<Vec<Message>>> = Default::default();
    let ib = inbox.clone();
    conn.start_receive(
        MatchRule::new().with_type(MessageType::Signal),
        Box::new(move |m, _| {
            ib.borrow_mut().push(m);
            true
        }),
    );
    let fd = conn.channel().watch().fd;
    app.core.lock.logind = Some(Logind { conn, inbox, session, inhibitor: None, lid: None });
    take_inhibitor(app);
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(g) = &app.core.lock.logind else { return Ok(PostAction::Remove) };
        if g.conn.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: logind connection lost; no lock before sleep");
            app.core.lock.logind = None;
            return Ok(PostAction::Remove);
        }
        pump(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: logind source: {e}");
    }
    let locked = app.core.lock.state == State::Locked;
    set_locked_hint(app, locked);
}

/// Our graphical session: the user's display session (luneod runs as a user service, outside it).
pub(crate) fn session_path(conn: &LocalConnection) -> Option<dbus::Path<'static>> {
    let uid = unsafe { libc::getuid() };
    let mgr = conn.with_proxy(LOGIND, LOGIND_PATH, CALL);
    let (user,): (dbus::Path<'static>,) = mgr.method_call(MANAGER, "GetUser", (uid,)).ok()?;
    use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
    let p = conn.with_proxy(LOGIND, user, CALL);
    let (_, path): (String, dbus::Path<'static>) = p.get("org.freedesktop.login1.User", "Display").ok()?;
    (path.to_string() != "/").then_some(path)
}

fn pump(app: &mut App) {
    loop {
        let Some(g) = &app.core.lock.logind else { return };
        while let Ok(true) = g.conn.process(Duration::ZERO) {}
        let msgs = std::mem::take(&mut *g.inbox.borrow_mut());
        if msgs.is_empty() {
            return;
        }
        for m in msgs {
            signal(app, m);
        }
    }
}

fn signal(app: &mut App, m: Message) {
    match (m.interface().as_deref(), m.member().as_deref()) {
        (Some(MANAGER), Some("PrepareForSleep")) => {
            let going = m.get1::<bool>().unwrap_or(false);
            if going {
                before_sleep(app);
            } else {
                // Woke up: hold the next sleep again.
                take_inhibitor(app);
                crate::idle::resumed_from_sleep(app);
                crate::sleepask::resumed(app);
            }
        }
        (Some(SESSION), Some("Lock")) => {
            if let Err(e) = lock(app) {
                eprintln!("luneod: lock-session: {e}");
            }
        }
        // Unlocking from outside (loginctl unlock-session) is ignored: only the lock screen
        // itself unlocks.
        _ => {}
    }
}

fn before_sleep(app: &mut App) {
    let enabled = app.core.config.idle.enabled && app.core.config.idle.lock_before_sleep;
    if !enabled || app.core.lock.state == State::Locked {
        release_sleep(app);
        return;
    }
    if let Err(e) = lock(app) {
        eprintln!("luneod: lock before sleep: {e}");
        release_sleep(app);
        return;
    }
    // Locked (stdout) releases the inhibitor; this is the safety net.
    let start = Instant::now();
    let t = app
        .handle()
        .insert_source(Timer::from_duration(SLEEP_WAIT), move |_, _, app: &mut App| {
            match sleep_step(app.core.lock.state, start.elapsed()) {
                SleepStep::Wait(d) => TimeoutAction::ToDuration(d),
                SleepStep::Release => {
                    app.core.lock.sleep_pending = None;
                    let msg = format!(
                        "the lock screen was not confirmed within {:.1} s before sleep; the system sleeps unlocked",
                        start.elapsed().as_secs_f32()
                    );
                    eprintln!("luneod: {msg}");
                    lock_failed(app, &msg);
                    release_sleep(app);
                    TimeoutAction::Drop
                }
            }
        })
        .ok();
    app.core.lock.sleep_pending = t;
}

enum SleepStep {
    Wait(Duration),
    Release,
}

/// The before-sleep safety timer: a locker still starting (also a restarted one after a
/// refusal) gets until SLEEP_MAX; otherwise sleep goes on (and the user is told).
fn sleep_step(state: State, waited: Duration) -> SleepStep {
    if state == State::Locking && waited < SLEEP_MAX {
        SleepStep::Wait((SLEEP_MAX - waited).min(Duration::from_millis(250)))
    } else {
        SleepStep::Release
    }
}

/// Lets a pending sleep go on (drops the delay inhibitor).
fn release_sleep(app: &mut App) {
    if let Some(t) = app.core.lock.sleep_pending.take() {
        app.handle().remove(t);
    }
    if let Some(g) = &mut app.core.lock.logind {
        g.inhibitor = None;
    }
}

fn take_inhibitor(app: &mut App) {
    let enabled = app.core.config.idle.enabled && app.core.config.idle.lock_before_sleep && !crate::guest();
    let Some(g) = &mut app.core.lock.logind else { return };
    if !enabled || g.inhibitor.is_some() {
        return;
    }
    let mgr = g.conn.with_proxy(LOGIND, LOGIND_PATH, CALL);
    let r: Result<(dbus::arg::OwnedFd,), _> =
        mgr.method_call(MANAGER, "Inhibit", ("sleep", "luneo", "Lock the screen before sleep", "delay"));
    match r {
        // SAFETY: into_fd hands over ownership of the received descriptor.
        Ok((fd,)) => g.inhibitor = Some(unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd.into_fd()) }),
        Err(e) => eprintln!("luneod: logind inhibitor: {e}"),
    }
    let _ = g.conn.process(Duration::ZERO);
}

/// Holds logind's lid handling off, or gives it back (lid.rs says when). A sleep asked for by luneo or the
/// user still works.
pub fn hold_lid(app: &mut App, hold: bool) {
    let Some(g) = &mut app.core.lock.logind else { return };
    if !hold {
        g.lid = None;
        return;
    }
    if g.lid.is_some() {
        return;
    }
    let mgr = g.conn.with_proxy(LOGIND, LOGIND_PATH, CALL);
    let r: Result<(dbus::arg::OwnedFd,), _> =
        mgr.method_call(MANAGER, "Inhibit", ("handle-lid-switch", "luneo", "The monitor is only switched off, not unplugged", "block"));
    match r {
        // SAFETY: into_fd hands over ownership of the received descriptor.
        Ok((fd,)) => g.lid = Some(unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd.into_fd()) }),
        Err(e) => eprintln!("luneod: logind lid inhibitor: {e}"),
    }
    let _ = g.conn.process(Duration::ZERO);
    pump_soon(app);
}

pub fn lid_held(app: &App) -> bool {
    app.core.lock.logind.as_ref().is_some_and(|g| g.lid.is_some())
}

/// Config changed: take or drop the sleep inhibitor.
pub fn config_changed(app: &mut App) {
    let enabled = app.core.config.idle.enabled && app.core.config.idle.lock_before_sleep;
    if enabled {
        take_inhibitor(app);
    } else if let Some(g) = &mut app.core.lock.logind {
        g.inhibitor = None;
    }
}

fn set_locked_hint(app: &mut App, locked: bool) {
    let Some(g) = &app.core.lock.logind else { return };
    let Some(s) = &g.session else { return };
    let p = g.conn.with_proxy(LOGIND, s.clone(), CALL);
    if let Err(e) = p.method_call::<(), _, _, _>(SESSION, "SetLockedHint", (locked,)) {
        eprintln!("luneod: SetLockedHint: {e}");
    }
    let _ = g.conn.process(Duration::ZERO);
}

/// Idle and lid suspend (B-059): suspend-then-hibernate when the current power source has a
/// `hibernate_after_s` the user decided on (`sleepask`: undecided = plain suspend, asked after
/// resume), else a plain suspend. The delay goes to sleep.conf through the root helper first when
/// it differs (polkit allows the active session without a password).
pub fn sleep(app: &mut App) -> Result<(), String> {
    let after = crate::sleepask::before_sleep(app);
    if crate::sleepask::is_fake() {
        return crate::sleepask::fake_sleep(app, after);
    }
    if after == 0 || can(app, "CanSuspendThenHibernate").as_deref() != Some("yes") {
        return suspend(app);
    }
    if crate::sleepask::sleep_conf_delay() == Some(after) {
        return logind_sleep(app, "SuspendThenHibernate");
    }
    let helper = crate::sleepask::helper();
    if !helper.is_file() {
        eprintln!("luneod: no sleep-delay helper; suspend-then-hibernate with systemd's own delay");
        return logind_sleep(app, "SuspendThenHibernate");
    }
    let argv = vec!["pkexec".to_string(), helper.to_string_lossy().into_owned(), after.to_string()];
    crate::spawn::spawn(
        app,
        &argv,
        Some(Box::new(move |app: &mut App, code| {
            if code != Some(0) {
                eprintln!("luneod: sleep-delay {after}: exit {code:?}");
            }
            if let Err(e) = logind_sleep(app, "SuspendThenHibernate") {
                eprintln!("luneod: suspend-then-hibernate: {e}");
            }
        })),
    )
    .map(|_| ())
}

/// The sleep-delay helper is installed (hibernate after suspend can use luneo's times).
pub fn hibernate_ready() -> bool {
    crate::sleepask::helper().is_file()
}

/// For introspect: the delay in force and whether hibernate after suspend can work.
pub fn sleep_state(app: &App, after: u32) -> serde_json::Value {
    serde_json::json!({
        "after_s": after,
        "written_s": crate::sleepask::sleep_conf_delay(),
        "helper": crate::sleepask::helper().is_file(),
        "can": crate::sleepask::can(app),
        "ask": crate::sleepask::state(app),
    })
}

fn logind_sleep(app: &mut App, method: &str) -> Result<(), String> {
    let g = app.core.lock.logind.as_ref().ok_or("no logind connection")?;
    let mgr = g.conn.with_proxy(LOGIND, LOGIND_PATH, CALL);
    let r = mgr.method_call::<(), _, _, _>(MANAGER, method, (false,)).map_err(|e| format!("{method}: {e}"));
    let _ = g.conn.process(Duration::ZERO);
    pump_soon(app);
    r
}

/// Asks logind to suspend.
pub fn suspend(app: &mut App) -> Result<(), String> {
    let g = app.core.lock.logind.as_ref().ok_or("no logind connection")?;
    let mgr = g.conn.with_proxy(LOGIND, LOGIND_PATH, CALL);
    let r = mgr.method_call::<(), _, _, _>(MANAGER, "Suspend", (false,)).map_err(|e| format!("suspend: {e}"));
    let _ = g.conn.process(Duration::ZERO);
    pump_soon(app);
    r
}

/// Handles signals that arrived during a blocking call (PrepareForSleep comes right after a
/// Suspend reply): libdbus has read them already, so epoll won't report them again, and the
/// lock would only start after resume (seen 2026-12-06: logind's delay ran out unlocked).
fn pump_soon(app: &mut App) {
    let _ = app.handle().insert_idle(pump);
}

/// Calls a logind manager power method (`Suspend`, `Hibernate`, `Reboot`, `PowerOff`) with
/// interactive authorisation (polkit may ask through luneo's agent).
pub fn power(app: &mut App, method: &str) -> Result<(), String> {
    let g = app.core.lock.logind.as_ref().ok_or("no logind connection")?;
    let mgr = g.conn.with_proxy(LOGIND, LOGIND_PATH, CALL);
    let r = mgr.method_call::<(), _, _, _>(MANAGER, method, (true,)).map_err(|e| format!("{}: {e}", method.to_lowercase()));
    let _ = g.conn.process(Duration::ZERO);
    pump_soon(app);
    r
}

/// logind's answer to `CanHibernate` etc. (`yes`, `no`, `na`, `challenge`, `inhibited`).
pub fn can(app: &App, method: &str) -> Option<String> {
    let g = app.core.lock.logind.as_ref()?;
    let mgr = g.conn.with_proxy(LOGIND, LOGIND_PATH, CALL);
    let r: Result<(String,), _> = mgr.method_call(MANAGER, method, ());
    let _ = g.conn.process(Duration::ZERO);
    r.ok().map(|(s,)| s)
}

/// Ends this session through logind (logout without uwsm).
pub fn terminate_session(app: &mut App) -> Result<(), String> {
    let g = app.core.lock.logind.as_ref().ok_or("no logind connection")?;
    let s = g.session.clone().ok_or("no logind session")?;
    let p = g.conn.with_proxy(LOGIND, s, CALL);
    let r = p.method_call::<(), _, _, _>(SESSION, "Terminate", ()).map_err(|e| format!("logout: {e}"));
    let _ = g.conn.process(Duration::ZERO);
    r
}

/// Whether a logind inhibitor blocks idle handling (`systemd-inhibit --what=idle`).
pub fn logind_idle_blocked(app: &App) -> bool {
    let Some(g) = &app.core.lock.logind else { return false };
    let mgr = g.conn.with_proxy(LOGIND, LOGIND_PATH, CALL);
    let r: Result<(Vec<(String, String, String, String, u32, u32)>,), _> = mgr.method_call(MANAGER, "ListInhibitors", ());
    let _ = g.conn.process(Duration::ZERO);
    match r {
        Ok((list,)) => list.iter().any(|(what, _, _, mode, _, _)| mode == "block" && what.split(':').any(|w| w == "idle")),
        Err(e) => {
            eprintln!("luneod: ListInhibitors: {e}");
            false
        }
    }
}

/// Who blocks idle via logind (for introspection).
pub fn logind_idle_blockers(app: &App) -> Vec<String> {
    let Some(g) = &app.core.lock.logind else { return Vec::new() };
    let mgr = g.conn.with_proxy(LOGIND, LOGIND_PATH, CALL);
    let r: Result<(Vec<(String, String, String, String, u32, u32)>,), _> = mgr.method_call(MANAGER, "ListInhibitors", ());
    let _ = g.conn.process(Duration::ZERO);
    r.map(|(l,)| {
        l.into_iter()
            .filter(|(what, _, _, mode, _, _)| mode == "block" && what.split(':').any(|w| w == "idle"))
            .map(|(_, who, why, ..)| format!("{who}: {why}"))
            .collect()
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_never_adopts_and_user_never_reads_guest_markers() {
        assert_eq!(marker_name(None).as_deref(), Some("luneo-lock.locked"));
        let guest = marker_name(Some("wayland-luneo-wm-a")).unwrap();
        assert_eq!(guest, "luneo-lock-guest-wayland-luneo-wm-a.locked");
        assert_ne!(guest, "luneo-lock.locked");
        assert_eq!(marker_name(Some("")), None);
    }

    #[test]
    fn sleep_waits_for_a_starting_locker_then_gives_up() {
        let s = |st, ms| sleep_step(st, Duration::from_millis(ms));
        assert!(matches!(s(State::Locking, 3000), SleepStep::Wait(_)));
        assert!(matches!(s(State::Locking, 4400), SleepStep::Wait(d) if d <= Duration::from_millis(100)));
        assert!(matches!(s(State::Locking, 4500), SleepStep::Release));
        assert!(matches!(s(State::Unlocked, 3000), SleepStep::Release));
    }

    #[test]
    fn lock_bin_override_only_in_a_guest() {
        assert_eq!(guest_lock_bin(false, Some("/tmp/x/luneo-lock".into())), None);
        assert_eq!(guest_lock_bin(true, Some("/tmp/x/luneo-lock".into())).as_deref(), Some("/tmp/x/luneo-lock"));
        assert_eq!(guest_lock_bin(true, Some(String::new())), None);
        assert_eq!(guest_lock_bin(true, None), None);
    }
}
