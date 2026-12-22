//! Chrome kept warm (B-212, Setup → Default apps): Chrome on Linux has no background mode and
//! ends with its last window, so luneo's and other extensions (Claude in Chrome, luneo's browser
//! extension) go away with it and the next window is a cold start. While `desktop.warm_browser`
//! is on, luneod keeps one Chrome running without a window (`--no-startup-window
//! --keep-alive-for-test`: the browser stays alive with no window); a Chrome the user starts joins
//! it, and closing its last window leaves it running.
//!
//! A Chrome already running (started by the user, or a warm one from before a luneod restart) is
//! only watched (pidfd on the pid in the profile's SingletonLock); when it ends, a warm one starts
//! after [`AGAIN`]. A warm Chrome that ends [`SHORT`] after its start three times in a row is not
//! started again until the setting changes or luneod restarts. Turned off, a warm Chrome without
//! windows ends; one with windows keeps running until the user quits it.
//!
//! A guest desktop (LUNEO_GUEST) never starts the user's Chrome: only with
//! `LUNEO_WARM_BROWSER_DIR` (a test profile, passed as `--user-data-dir` with `--no-first-run`).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction};

use crate::app::App;

/// The flag that keeps Chrome alive without a window; it marks a warm Chrome as luneo's.
const KEEP: &str = "--keep-alive-for-test";
/// Wait after Chrome ended before a warm one starts (a quick relaunch by the user wins).
const AGAIN: Duration = Duration::from_secs(3);
/// Wait after luneod's start (the session comes up first).
const FIRST: Duration = Duration::from_secs(8);
/// A warm Chrome that ends sooner counts as a failed start.
const SHORT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct State {
    /// The Chrome being watched (pid), and whether it is a warm one (ours).
    watched: Option<(u32, bool)>,
    /// A check is due (timer set).
    pending: bool,
    /// Our warm Chrome was started and holds no profile lock yet.
    starting: bool,
    /// When our last warm Chrome started.
    started: Option<Instant>,
    /// Warm starts in a row that ended within [`SHORT`].
    failed: u32,
    /// Given up after three failed starts (reason, for the state).
    gave_up: bool,
}

/// The browser and its profile folder (the guest's test profile when set).
fn target() -> Option<(&'static str, PathBuf, Option<PathBuf>)> {
    let prog = super::program()?;
    if std::env::var_os("LUNEO_GUEST").is_some() {
        let dir = PathBuf::from(std::env::var_os("LUNEO_WARM_BROWSER_DIR").filter(|d| !d.is_empty())?);
        return Some((prog, dir.clone(), Some(dir)));
    }
    let folder = if prog == "chromium" { "chromium" } else { "google-chrome" };
    Some((prog, super::config_home().join(folder), None))
}

/// The pid of the Chrome that owns `profile` (its SingletonLock points at `host-pid`), if alive.
fn running(profile: &std::path::Path) -> Option<u32> {
    let link = std::fs::read_link(profile.join("SingletonLock")).ok()?;
    let pid: u32 = link.to_string_lossy().rsplit('-').next()?.parse().ok()?;
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    matches!(comm.trim(), "chrome" | "chromium").then_some(pid)
}

/// Chrome rewrites its process title into one blank-separated string: split at both.
fn is_warm(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.split(|b| *b == 0 || *b == b' ').any(|a| a == KEEP.as_bytes()))
}

/// Chrome windows on the desktop (its own, luneo's extension windows and installed web apps).
fn has_windows(app: &App) -> bool {
    app.core.wm.windows.iter().any(|w| {
        let a = w.app_id.as_str();
        a == "google-chrome" || a == "chromium" || a == "Chromium" || a.starts_with("chrome-")
    })
}

/// A Chrome-family browser is installed (the Setup row shows only then).
pub fn available() -> bool {
    super::program().is_some()
}

/// At luneod's start: the first check after [`FIRST`].
pub fn start(app: &mut App) {
    later(app, FIRST);
}

/// The setting changed: start, or end a warm Chrome without windows.
pub fn config_changed(app: &mut App) {
    let s = &mut app.ui.browser.warm;
    s.failed = 0;
    s.gave_up = false;
    sync(app);
}

fn later(app: &mut App, after: Duration) {
    if app.ui.browser.warm.pending {
        return;
    }
    app.ui.browser.warm.pending = true;
    let _ = app.handle().insert_source(Timer::from_duration(after), |_, _, app: &mut App| {
        app.ui.browser.warm.pending = false;
        sync(app);
        TimeoutAction::Drop
    });
}

/// The installed apps changed: a browser installed since luneod started can be kept warm now
/// (os-tester 0.7.0 B5: Chromium installed later never ran warm).
pub fn apps_changed(app: &mut App) {
    if app.ui.browser.warm.watched.is_none() {
        app.ui.browser.warm.gave_up = false;
        sync(app);
    }
}

/// Starts the warm Chrome now instead of at its next check (a page waits for it). True: a warm one
/// is on its way up or came up a moment ago (`fresh`).
pub fn now(app: &mut App, fresh: Duration) -> bool {
    if !app.core.config.desktop.warm_browser {
        return false;
    }
    app.ui.browser.warm.pending = false;
    sync(app);
    let s = &app.ui.browser.warm;
    s.starting || (s.watched.is_some_and(|w| w.1) && s.started.is_some_and(|t| t.elapsed() < fresh))
}

/// Watches the running Chrome, or starts a warm one.
pub fn sync(app: &mut App) {
    let on = app.core.config.desktop.warm_browser;
    if let Some((pid, warm)) = app.ui.browser.warm.watched {
        if !on && warm && !has_windows(app) {
            // SAFETY: plain kill(2) on the warm Chrome luneod watches (its pidfd is open).
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
        return;
    }
    if app.ui.browser.warm.pending || app.ui.browser.warm.starting {
        return;
    }
    let Some((prog, profile, test_dir)) = target() else { return };
    if let Some(pid) = running(&profile) {
        watch(app, pid, is_warm(pid));
        return;
    }
    if !on || app.ui.browser.warm.gave_up {
        return;
    }
    // Links go through luneo (`luneo url`, luneo-links.desktop): Chrome would call itself not the
    // default browser in an infobar on every window.
    let mut argv = vec![prog.to_string(), "--no-startup-window".into(), "--no-default-browser-check".into(), KEEP.into()];
    if let Some(d) = test_dir {
        argv.push(format!("--user-data-dir={}", d.display()));
        argv.push("--no-first-run".into());
    }
    let line = argv.iter().map(|a| format!("'{}'", a.replace('\'', "'\\''"))).collect::<Vec<_>>().join(" ");
    let line = crate::spawn::scoped(&format!("exec {line}"), Some("chrome-warm"), true);
    let argv = vec!["sh".to_string(), "-c".into(), line];
    app.ui.browser.warm.starting = true;
    app.ui.browser.warm.started = Some(Instant::now());
    let done: crate::spawn::OnExit = Box::new(|app: &mut App, _| {
        // Ended before it took the profile (another Chrome won, or it failed at once).
        if app.ui.browser.warm.starting {
            app.ui.browser.warm.starting = false;
            ended(app, true);
        }
    });
    match crate::spawn::spawn(app, &argv, Some(done)) {
        Ok(_) => {
            eprintln!("luneod: browser: {prog} kept warm (no window)");
            settle(app, profile, 0);
        }
        Err(e) => {
            app.ui.browser.warm.starting = false;
            eprintln!("luneod: browser: warm start failed: {e}");
        }
    }
}

/// Waits (up to 10 s) until the new Chrome holds its profile lock, then watches it.
fn settle(app: &mut App, profile: PathBuf, tries: u32) {
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(250)), move |_, _, app: &mut App| {
        if !app.ui.browser.warm.starting || app.ui.browser.warm.watched.is_some() {
            return TimeoutAction::Drop;
        }
        if let Some(pid) = running(&profile) {
            app.ui.browser.warm.starting = false;
            watch(app, pid, is_warm(pid));
        } else if tries < 40 {
            settle(app, profile.clone(), tries + 1);
        } else {
            app.ui.browser.warm.starting = false;
            eprintln!("luneod: browser: warm Chrome holds no profile lock after 10 s");
        }
        TimeoutAction::Drop
    });
}

fn watch(app: &mut App, pid: u32, warm: bool) {
    let Some(fd) = crate::spawn::pidfd(pid) else { return };
    app.ui.browser.warm.watched = Some((pid, warm));
    let src = Generic::new(fd, Interest::READ, Mode::Level);
    let r = app.handle().insert_source(src, move |_, _, app: &mut App| {
        if app.ui.browser.warm.watched.is_some_and(|(p, _)| p == pid) {
            app.ui.browser.warm.watched = None;
            ended(app, warm);
        }
        Ok(PostAction::Remove)
    });
    if r.is_err() {
        app.ui.browser.warm.watched = None;
    }
}

/// The watched Chrome ended: count a short-lived warm one, then check again after [`AGAIN`].
fn ended(app: &mut App, warm: bool) {
    let s = &mut app.ui.browser.warm;
    if warm && s.started.is_some_and(|t| t.elapsed() < SHORT) {
        s.failed += 1;
        if s.failed >= 3 {
            s.gave_up = true;
            eprintln!("luneod: browser: warm Chrome ended {} times right after its start; not started again", s.failed);
            return;
        }
    } else {
        s.failed = 0;
    }
    if app.core.config.desktop.warm_browser {
        later(app, AGAIN);
    }
}

/// For `luneo introspect` (`.browser.warm`).
pub fn state(app: &App) -> serde_json::Value {
    let s = &app.ui.browser.warm;
    serde_json::json!({
        "enabled": app.core.config.desktop.warm_browser,
        "pid": s.watched.map(|w| w.0),
        "warm": s.watched.is_some_and(|w| w.1),
        "gave_up": s.gave_up,
    })
}
