//! System updates (B-124): which pacman (and, careful, AUR) updates wait, a quiet hint in the
//! panel's feed, and starting the update in a terminal the user sees.
//!
//! Checking: `checkupdates` (pacman-contrib) syncs a copy of the sync databases in luneo's cache
//! (`CHECKUPDATES_DB`), never as root and never touching pacman's own databases; `pacman -Sl` on
//! that copy names each package's repository. AUR updates come from the user's helper
//! (`yay -Qua` / `paru -Qua`): a query of the AUR, no build. Automatic checks run every
//! `[updates] interval_hours` (wall clock, so a suspend counts), a minute after a resume, never on
//! the power-saver profile; opening the page checks when the last check is older than 15 min.
//!
//! Updating: a terminal (in its own systemd scope, so a luneod restart can't kill pacman mid
//! transaction) runs `pkexec pacman -Syu` without `--noconfirm`: pacman's questions (replacements,
//! conflicts, .pacnew) stay with the user, the password goes through polkit (luneo's dialog).
//! AUR updates open the helper's own interactive `-Sua` in a terminal, never as root and never
//! with `--noconfirm`, after a one-time confirmation of the AUR's risks.
//!
//! Test hooks: fakes for `checkupdates`, `pkexec`, `yay`/`paru` through PATH;
//! `LUNEO_UPDATES_TEST=1` lets a guest start the (fake) update; `LUNEO_UPDATES_FIRST=<s>` sets
//! the delay of the first automatic check (default 120 s).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::items::unix_now;

const ITEM: &str = "luneo:updates";
/// The restart hint: its own item, untouched by the count logic; stays until dismissed or reboot.
const ITEM_RESTART: &str = "luneo:updates-restart";
/// Hard limit for checkupdates and the AUR query (`timeout`), and when luneod stops waiting.
const CHECK_TIMEOUT_S: u64 = 120;
/// How often a running update's files are looked at.
const RUN_POLL: Duration = Duration::from_secs(2);
/// The terminal must start the script within this long, else the start failed.
const RUN_START_S: u64 = 60;
/// After this long without an end the update counts as "still running?": a new start is allowed.
const RUN_STALE_S: u64 = 6 * 3600;
/// How often the timer looks whether a check is due.
const TICK: Duration = Duration::from_secs(300);
/// Opening the page checks again after this long.
const PAGE_FRESH: u64 = 15 * 60;
/// AUR helpers luneo knows, in order of preference.
const HELPERS: [&str; 2] = ["yay", "paru"];
pub const NEWS_URL: &str = "https://archlinux.org/news/";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Pkg {
    pub name: String,
    pub old: String,
    pub new: String,
    /// Repository (core, extra, multilib …); empty when unknown; "aur" for AUR packages.
    pub repo: String,
}

/// Which update runs in a terminal.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Run {
    System,
    Aur,
}

#[derive(Default)]
pub struct State {
    pub pkgs: Vec<Pkg>,
    pub aur: Vec<Pkg>,
    /// `checkupdates` is installed (None: not looked yet).
    pub tool: Option<bool>,
    pub checking: bool,
    /// When the running check started (a hung one is given up after [`CHECK_TIMEOUT_S`]).
    checking_since: u64,
    /// Generation of the running check: a late answer of a given-up check is dropped.
    check_gen: u64,
    pub error: Option<String>,
    pub aur_error: Option<String>,
    /// Unix seconds of the last finished check.
    pub checked: u64,
    pub running: Option<Run>,
    /// The running update: its files and start time.
    job: Option<Job>,
    /// Packages updated since boot that want a restart (kernel, systemd, mesa, Hyprland …).
    pub restart: Vec<String>,
    resumed_at: Option<u64>,
    /// The job timer is armed.
    watching: bool,
    loaded: bool,
    file: Saved,
}

/// A started update, tracked by the files its script writes (the terminal's pid says nothing:
/// single-instance terminals hand the window to a server and exit at once). Saved in
/// updates.json, so a luneod restart mid-update still refuses a second start and sees the end.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Job {
    run: Run,
    before: Vec<Pkg>,
    status: PathBuf,
    pid: PathBuf,
    started: u64,
    /// The boot it ran in (a job from an earlier boot is over).
    boot: String,
}

/// `~/.local/state/luneo/updates.json`.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
struct Saved {
    checked: u64,
    /// "name new" of the set the feed item last announced.
    notified: Vec<String>,
    /// The AUR risk notice was confirmed once.
    aur_ok: bool,
    /// Restart hint and the boot it belongs to.
    restart: Vec<String>,
    boot: String,
    /// The running update.
    job: Option<Job>,
}

fn state_file() -> PathBuf {
    crate::apptheme::out_dir().with_file_name("updates.json")
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map(|s| s.trim().to_string()).unwrap_or_default()
}

fn load_file(app: &mut App) {
    let u = &mut app.core.updates;
    if u.loaded {
        return;
    }
    u.loaded = true;
    u.file = std::fs::read(state_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    u.checked = u.file.checked;
    let boot = boot_id();
    if u.file.boot == boot {
        u.restart = u.file.restart.clone();
    }
    // A job from before a luneod restart: watch it on (its terminal lives in its own scope).
    match u.file.job.take() {
        Some(j) if j.boot == boot => {
            if unix_now().saturating_sub(j.started) < RUN_STALE_S {
                u.running = Some(j.run);
            }
            u.job = Some(j);
            watch_job(app);
        }
        Some(j) => {
            let _ = std::fs::remove_file(&j.status);
            let _ = std::fs::remove_file(&j.pid);
        }
        None => {}
    }
}

fn save(app: &mut App) {
    let u = &mut app.core.updates;
    u.file.checked = u.checked;
    u.file.restart = u.restart.clone();
    u.file.boot = boot_id();
    u.file.job = u.job.clone();
    let path = state_file();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(text) = serde_json::to_vec_pretty(&u.file) {
        let _ = std::fs::write(path, text);
    }
}

// ---------------------------------------------------------------------------------------------
// Parsing

/// Lines `name old -> new` (checkupdates, `yay -Qua`, `paru -Qua`); colour codes and anything
/// after the new version (yay's age, paru's `[ignored]`) are dropped, ignored packages skipped.
pub fn parse(text: &str, repo: &str) -> Vec<Pkg> {
    text.lines()
        .filter_map(|l| {
            let l = strip_ansi(l);
            let w: Vec<&str> = l.split_whitespace().collect();
            if w.len() < 4 || w[2] != "->" || w[3..].iter().any(|x| *x == "[ignored]") {
                return None;
            }
            Some(Pkg { name: w[0].into(), old: w[1].into(), new: w[3].into(), repo: repo.into() })
        })
        .collect()
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// `pacman -Sl` lines `repo name version [installed…]` → name → repo.
pub fn parse_repos(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let (repo, name) = (w.next()?, w.next()?);
            Some((name.to_string(), repo.to_string()))
        })
        .collect()
}

/// Packages whose update takes effect only after a restart of the machine (or the session).
pub fn wants_restart(name: &str) -> bool {
    let kernel = (name == "linux" || name.starts_with("linux-")) && !name.ends_with("-headers") && !name.ends_with("-docs");
    kernel
        || name.ends_with("-ucode")
        || name.starts_with("nvidia")
        || matches!(name, "systemd" | "systemd-libs" | "glibc" | "mesa" | "hyprland" | "aquamarine" | "dbus" | "dbus-broker")
}

/// The running kernel's modules are gone: the kernel package was replaced since boot.
fn kernel_replaced() -> bool {
    let Ok(rel) = std::fs::read_to_string("/proc/sys/kernel/osrelease") else { return false };
    std::path::Path::new("/usr/lib/modules").is_dir() && !std::path::Path::new("/usr/lib/modules").join(rel.trim()).is_dir()
}

// ---------------------------------------------------------------------------------------------
// Checking

/// The AUR helper to use (first of [`HELPERS`] on PATH).
pub fn helper() -> Option<&'static str> {
    helper_from(crate::spawn::has)
}

fn helper_from(has: impl Fn(&str) -> bool) -> Option<&'static str> {
    HELPERS.iter().copied().find(|h| has(h))
}

/// Packages checkupdates needs that are missing (pacman-contrib; fakeroot, its optdepend "for
/// checkupdates", which it runs to sync its database copy).
pub fn tool_missing() -> Vec<&'static str> {
    let mut v = Vec::new();
    if !crate::spawn::has("checkupdates") {
        v.push("pacman-contrib");
    }
    if !crate::spawn::has("fakeroot") {
        v.push("fakeroot");
    }
    v
}

pub fn tool() -> bool {
    tool_missing().is_empty()
}

/// Variables of luneod's environment a check's program gets (systemd-run starts it in the user
/// manager's environment): fakes in PATH, the AUR helper's cache and config, the language.
const CHECK_ENV: &[&str] = &["PATH", "HOME", "LANG", "LC_ALL", "LC_MESSAGES", "TMPDIR", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"];

/// Runs `cmd args` for a check, with `env` set and no stdin: under `timeout` (killed 10 s after
/// the TERM) when coreutils' timeout is there, and in a transient user service of its own when
/// systemd-run is there. When the program ends, systemd stops whatever it left behind
/// (checkupdates' fakeroot leaves its `faked` when it is killed), instead of it staying in
/// luneod.service's cgroup and holding the next luneod stop. `--wait --pipe` gives luneod the
/// program's output and exit code. When systemd-run can't start the service (no user manager on
/// the bus), the program runs directly.
fn run_limited(cmd: &str, args: &[&str], env: &[(&str, &std::ffi::OsStr)]) -> std::io::Result<std::process::Output> {
    if EXITING.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(std::io::Error::other("luneod is exiting"));
    }
    let mut argv: Vec<std::ffi::OsString> = Vec::new();
    if crate::spawn::has("timeout") {
        argv.extend(["timeout", "-k", "10", &CHECK_TIMEOUT_S.to_string()].map(Into::into));
    }
    argv.push(cmd.into());
    argv.extend(args.iter().map(Into::into));
    if crate::spawn::has("systemd-run") {
        let mut c = crate::spawn::command("systemd-run");
        c.args(check_unit_args(cmd, crate::spawn::systemd_run_expand_flag()));
        let pass = CHECK_ENV.iter().filter_map(|k| std::env::var_os(k).map(|v| (*k, v)));
        for (k, v) in pass.chain(env.iter().map(|(k, v)| (*k, v.to_os_string()))) {
            let mut kv = std::ffi::OsString::from(format!("{k}="));
            kv.push(v);
            c.arg("-E").arg(kv);
        }
        // The user manager listens on the user bus; a guest luneod's session bus is a private one.
        if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.join("bus").exists()) {
            let mut a = std::ffi::OsString::from("unix:path=");
            a.push(rt.join("bus"));
            c.env("DBUS_SESSION_BUS_ADDRESS", a);
        }
        let out = c.arg("--").args(&argv).stdin(Stdio::null()).output()?;
        // systemd-run got luneod's TERM (maybe before the loop saw it): no direct run, no
        // further program.
        let killed = std::os::unix::process::ExitStatusExt::signal(&out.status).is_some();
        if killed || EXITING.load(std::sync::atomic::Ordering::SeqCst) {
            EXITING.store(true, std::sync::atomic::Ordering::SeqCst);
            return Err(std::io::Error::other("luneod is exiting"));
        }
        if !unit_not_started(&out) {
            return Ok(out);
        }
        eprintln!("luneod: update check without its own service: {}", last_line(&out.stderr));
    }
    crate::spawn::command(&argv[0]).args(&argv[1..]).envs(env.iter().copied()).stdin(Stdio::null()).output()
}

/// systemd-run failed before the program ran (its own messages; the program's exit 1 has other
/// words or none).
fn unit_not_started(o: &std::process::Output) -> bool {
    let e = String::from_utf8_lossy(&o.stderr);
    o.status.code() == Some(1)
        && o.stdout.is_empty()
        && e.lines().any(|l| ["Failed to start transient", "Failed to connect to", "Failed to create bus"].iter().any(|p| l.starts_with(p)))
}

/// The start of this luneod's check units: one per Wayland display, so a guest's luneod never
/// stops the checks of the session's luneod (both use the same user manager).
fn unit_prefix() -> String {
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    format!("luneo-check-{}-", crate::spawn::unit_part(&display))
}

/// Stops this luneod's check units (a check left running by a luneod that went away mid-check
/// holds pacman's lock of the private database copy). `wait`: until they are gone (at most
/// TimeoutStopSec), else only queued (luneod is exiting).
fn stop_check_units(wait: bool) {
    if !crate::spawn::has("systemctl") {
        return;
    }
    let mut c = crate::spawn::command("systemctl");
    c.args(["--user", "stop", "--quiet"]);
    if !wait {
        c.arg("--no-block");
    }
    let _ = c.arg(format!("{}*", unit_prefix())).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// Set when luneod exits: a check's thread starts no further program (its next one, the AUR
/// query, would start after the stop).
static EXITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// luneod exits (called on SIGTERM/SIGINT already, before the loop ends: a stop of luneod.service
/// sends TERM to systemd-run at the same moment): a running check's service would outlive it
/// (systemd-run doesn't stop its unit when it is killed). Stops our units whether or not a check
/// is known to run (a hung one given up still has its unit). Only the first call acts.
pub fn exiting() {
    static STOPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    EXITING.store(true, std::sync::atomic::Ordering::SeqCst);
    if !STOPPED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        stop_check_units(false);
    }
}

/// systemd-run's options for a check's service (before the `-E` variables).
fn check_unit_args(cmd: &str, expand_flag: bool) -> Vec<String> {
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let unit = format!("{}{}-{:08x}{:04x}", unit_prefix(), crate::spawn::unit_part(cmd), nonce, std::process::id() & 0xffff);
    let mut v: Vec<String> = ["--user", "--wait", "--pipe", "--quiet", "--collect"].iter().map(|s| s.to_string()).collect();
    v.push(format!("--unit={unit}"));
    v.push("--description=luneo update check".into());
    // Leftovers that ignore TERM get KILL soon; the service ends even if luneod (and with it
    // systemd-run) goes away mid-check.
    v.extend(["-p".into(), "TimeoutStopSec=5".into(), "-p".into(), format!("RuntimeMaxSec={}", CHECK_TIMEOUT_S + 30)]);
    if expand_flag {
        v.push("--expand-environment=no".into());
    }
    v
}

/// A `db.lck` left in our private database copy (a checkupdates killed by `timeout -k` leaves
/// pacman's lock behind, and every later check would fail on it): removed when no process uses
/// that copy.
fn clear_stale_lock(db: &std::path::Path) {
    let lck = db.join("db.lck");
    if !lck.exists() {
        return;
    }
    let needle = db.to_string_lossy().into_owned();
    if !in_use(&needle) {
        eprintln!("luneod: removing a stale {}", lck.display());
        let _ = std::fs::remove_file(&lck);
    }
}

/// Some process's command line or environment names `path` (checkupdates passes it as
/// CHECKUPDATES_DB and pacman as --dbpath/--root below it).
fn in_use(path: &str) -> bool {
    let Ok(rd) = std::fs::read_dir("/proc") else { return true };
    rd.flatten().filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit())).any(|e| {
        ["cmdline", "environ"].iter().any(|f| std::fs::read(e.path().join(f)).is_ok_and(|b| String::from_utf8_lossy(&b).contains(path)))
    })
}

/// Exit code 124: `timeout` ended it.
fn timed_out(o: &std::process::Output) -> bool {
    matches!(o.status.code(), Some(124 | 137))
}

fn cache_db() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    cache.join("luneo/checkup-db")
}

struct Found {
    tool: bool,
    pkgs: Result<Vec<Pkg>, String>,
    aur: Option<Result<Vec<Pkg>, String>>,
}

fn last_line(b: &[u8]) -> String {
    String::from_utf8_lossy(b).lines().rev().map(|l| strip_ansi(l).trim().to_string()).find(|l| !l.is_empty()).unwrap_or_default()
}

/// Runs off the loop: checkupdates (and the AUR helper's query).
fn run_check(aur: Option<&'static str>) -> Found {
    let tool = tool();
    let pkgs = if !tool {
        Ok(Vec::new())
    } else {
        let db = cache_db();
        let _ = std::fs::create_dir_all(&db);
        // The safety net: a unit left by a luneod that died without `exiting` (SIGKILL, crash)
        // or by a check given up as hung would hold the database's lock.
        stop_check_units(true);
        clear_stale_lock(&db);
        let out = run_limited("checkupdates", &["--nocolor"], &[("CHECKUPDATES_DB", db.as_os_str())]);
        match out {
            Err(e) => Err(format!("checkupdates: {e}")),
            Ok(o) if timed_out(&o) => Err(format!("check timed out after {CHECK_TIMEOUT_S} s (network?)")),
            // 2: nothing to update.
            Ok(o) if o.status.code() == Some(2) => Ok(Vec::new()),
            Ok(o) if !o.status.success() => {
                let e = last_line(&o.stderr);
                Err(if e.is_empty() { "checkupdates failed (offline?)".into() } else { e })
            }
            Ok(o) => {
                let mut v = parse(&String::from_utf8_lossy(&o.stdout), "");
                if !v.is_empty() {
                    let sl = crate::spawn::command("pacman").args(["-Sl", "--dbpath"]).arg(&db).stdin(Stdio::null()).stderr(Stdio::null()).output();
                    let repos = sl.map(|o| parse_repos(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default();
                    for p in &mut v {
                        p.repo = repos.get(&p.name).cloned().unwrap_or_default();
                    }
                }
                Ok(v)
            }
        }
    };
    let aur = run_check_aur_part(aur);
    Found { tool, pkgs, aur }
}

fn run_check_aur_part(aur: Option<&'static str>) -> Option<Result<Vec<Pkg>, String>> {
    aur.map(|h| {
        let out = run_limited(h, &["-Qua"], &[]);
        match out {
            Err(e) => Err(format!("{h}: {e}")),
            Ok(o) if timed_out(&o) => Err(format!("{h} -Qua timed out after {CHECK_TIMEOUT_S} s")),
            Ok(o) => {
                let v = parse(&String::from_utf8_lossy(&o.stdout), "aur");
                // pacman's -Qu style: exit 1 with no output means "nothing to update".
                let err = last_line(&o.stderr);
                if v.is_empty() && !o.status.success() && err.to_lowercase().contains("error") { Err(err) } else { Ok(v) }
            }
        }
    })
}

/// Why a check comes: the page (the user sees the result: no feed item) or the timer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    Page,
    Timer,
}

pub fn check(app: &mut App, why: Why) {
    load_file(app);
    give_up_hung_check(app);
    if app.core.updates.checking {
        return;
    }
    let u = &mut app.core.updates;
    u.checking = true;
    u.checking_since = unix_now();
    u.check_gen += 1;
    let gen_ = u.check_gen;
    let aur = if app.core.config.updates.aur { helper() } else { None };
    crate::setup_ai::background(app, move || run_check(aur), move |app, found| finished(app, found, why, gen_));
}

/// Whether a check that started at `since` is hung at `now` (both programs run under `timeout`,
/// so this only catches a stuck thread or a missing `timeout`).
pub fn hung(since: u64, now: u64) -> bool {
    now.saturating_sub(since) > CHECK_TIMEOUT_S * 2 + 30
}

fn give_up_hung_check(app: &mut App) {
    let u = &mut app.core.updates;
    if u.checking && hung(u.checking_since, unix_now()) {
        u.checking = false;
        u.error = Some("check timed out".into());
        // A late answer of that check is dropped.
        u.check_gen += 1;
    }
}

fn finished(app: &mut App, f: Found, why: Why, gen_: u64) {
    let u = &mut app.core.updates;
    if gen_ != u.check_gen {
        return;
    }
    u.checking = false;
    u.tool = Some(f.tool);
    match f.pkgs {
        Ok(v) => {
            u.pkgs = v;
            u.error = None;
        }
        Err(e) => u.error = Some(e),
    }
    match f.aur {
        None => {
            u.aur.clear();
            u.aur_error = None;
        }
        Some(Ok(v)) => {
            u.aur = v;
            u.aur_error = None;
        }
        Some(Err(e)) => u.aur_error = Some(e),
    }
    u.checked = unix_now();
    feed(app, why);
    save(app);
}

/// Page opened: check unless the last one is fresh.
pub fn page_opened(app: &mut App) {
    load_file(app);
    let first = app.core.updates.tool.is_none();
    if first {
        app.core.updates.tool = Some(tool());
    }
    if first || unix_now().saturating_sub(app.core.updates.checked) >= PAGE_FRESH {
        check(app, Why::Page);
    }
}

// ---------------------------------------------------------------------------------------------
// Feed item

fn keys(app: &App) -> BTreeSet<String> {
    let u = &app.core.updates;
    u.pkgs.iter().chain(&u.aur).map(|p| format!("{} {}", p.name, p.new)).collect()
}

fn item_text(app: &App) -> (String, String) {
    let u = &app.core.updates;
    let n = u.pkgs.len() + u.aur.len();
    let title = format!("{n} update{} available", if n == 1 { "" } else { "s" });
    let mut parts = Vec::new();
    if !u.pkgs.is_empty() {
        parts.push(format!("{} from the Arch repositories", u.pkgs.len()));
    }
    if !u.aur.is_empty() {
        parts.push(format!("{} from the AUR (unreviewed)", u.aur.len()));
    }
    (title, format!("{}. Setup → System updates.", parts.join(", ")))
}

fn put_item(app: &mut App, id: &str, title: String, body: String) {
    let item = crate::items::Item {
        id: id.into(),
        kind: crate::items::Kind::Notice,
        source: "updates".into(),
        title,
        body,
        urgency: crate::items::Urgency::Normal,
        target: Some(crate::items::Target::Run("panel.show".into(), json!({ "mode": "setup", "page": "updates" }))),
        action: Some("Show".into()),
        dismissable: true,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: None,
    };
    // Quiet: into the feed without a toast.
    app.core.items.add(item);
    app.items_changed(None);
}

/// After a check: one item per new set of updates; a shown item follows the count, goes at 0.
fn feed(app: &mut App, why: Why) {
    let now = keys(app);
    let known: BTreeSet<String> = app.core.updates.file.notified.iter().cloned().collect();
    let fresh = now.iter().any(|k| !known.contains(k));
    let shown = app.core.items.get(ITEM).is_some();
    if now.is_empty() {
        if shown {
            app.core.items.remove(ITEM);
            app.items_changed(None);
        }
    } else if fresh && why == Why::Timer && app.core.config.updates.notify {
        let (t, b) = item_text(app);
        put_item(app, ITEM, t, b);
    } else if shown {
        let (t, b) = item_text(app);
        if app.core.items.get(ITEM).is_some_and(|i| i.title != t || i.body != b) {
            put_item(app, ITEM, t, b);
        }
    }
    app.core.updates.file.notified = now.into_iter().collect();
}

// ---------------------------------------------------------------------------------------------
// Timer

pub fn start(app: &mut App) {
    load_file(app);
    let first = std::env::var("LUNEO_UPDATES_FIRST").ok().and_then(|s| s.parse().ok()).map(Duration::from_secs).unwrap_or(Duration::from_secs(120));
    let r = app.handle().insert_source(Timer::from_duration(first), |_, _, app: &mut App| {
        tick(app);
        TimeoutAction::ToDuration(TICK)
    });
    if let Err(e) = r {
        eprintln!("luneod: update checks not scheduled: {e}");
    }
}

/// After a resume: check a minute later (the network needs a moment).
pub fn resumed(app: &mut App) {
    app.core.updates.resumed_at = Some(unix_now());
}

/// Whether an automatic check is due: `now`, last check, interval (h), resume time.
pub fn due(now: u64, checked: u64, hours: u32, resumed: Option<u64>) -> bool {
    if hours == 0 {
        return false;
    }
    let since = now.saturating_sub(checked);
    since >= hours as u64 * 3600 || resumed.is_some_and(|r| now.saturating_sub(r) >= 60 && since >= 30 * 60)
}

fn tick(app: &mut App) {
    give_up_hung_check(app);
    let u = &app.core.updates;
    if u.checking || u.running.is_some() || !due(unix_now(), u.checked, app.core.config.updates.interval_hours, u.resumed_at) {
        return;
    }
    // A guest stays quiet unless a test asks (fakes on PATH).
    if crate::guest() && std::env::var_os("LUNEO_UPDATES_TEST").is_none() {
        return;
    }
    if app.core.sysbus.as_ref().and_then(|s| s.power_profile()).as_deref() == Some("power-saver") {
        return;
    }
    if !tool() && helper().is_none() {
        return;
    }
    app.core.updates.resumed_at = None;
    check(app, Why::Timer);
}

// ---------------------------------------------------------------------------------------------
// Running the update

/// The files a running update's script writes: its exit code, and its shell's pid at the start.
/// Per job (a stale job's late write never lands in a newer job's files).
fn job_files(id: &str) -> (PathBuf, PathBuf) {
    let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let base = format!("luneo-update-{id}");
    (rt.join(format!("{base}.status")), rt.join(format!("{base}.pid")))
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The command that updates: never `--noconfirm` (pacman's and the helper's questions stay with
/// the user); the AUR helper runs as the user.
pub fn command(run: Run, helper: &str) -> Vec<String> {
    match run {
        Run::System => vec!["pkexec".into(), "pacman".into(), "-Syu".into()],
        Run::Aur => vec![helper.into(), "-Sua".into()],
    }
}

/// The shell line the terminal runs: a heading, the command, its exit code into `status`, and a
/// pause so the user reads the end.
fn script(run: Run, helper: &str, status: &std::path::Path, pid: &std::path::Path) -> String {
    let cmd = command(run, helper).iter().map(|w| quote(w)).collect::<Vec<_>>().join(" ");
    let head = match run {
        Run::System => format!(
            "echo 'luneo: system update (pkexec pacman -Syu)'; echo 'If pacman asks something unexpected, read {NEWS_URL} first.'"
        ),
        Run::Aur => format!(
            "echo 'luneo: AUR updates with {helper} ({helper} -Sua)'; echo 'AUR packages are submitted by users and not reviewed: read each PKGBUILD before you build it.'"
        ),
    };
    format!(
        "echo $$ > {pf}; printf '\\033]2;luneo: updates\\007'; {head}; echo; {cmd}; s=$?; echo $s > {st}; echo; \
         if [ $s = 0 ]; then echo 'Done.'; else echo \"Ended with exit code $s.\"; fi; \
         printf 'Press Enter to close this window. '; read _",
        st = quote(&status.to_string_lossy()),
        pf = quote(&pid.to_string_lossy())
    )
}

/// Whether `run` can start now; Ok: the AUR helper (empty for the system update).
pub fn ready(app: &mut App, run: Run) -> Result<&'static str, String> {
    load_file(app);
    if let Some(j) = &app.core.updates.job
        && unix_now().saturating_sub(j.started) < RUN_STALE_S
    {
        return Err("an update runs already: finish it in its terminal".into());
    }
    if crate::guest() && std::env::var_os("LUNEO_UPDATES_TEST").is_none() {
        return Err("not on a guest desktop: updates change the real system".into());
    }
    // SAFETY: plain syscall.
    if unsafe { libc::geteuid() } == 0 {
        return Err("luneod runs as root: updates start only as your user".into());
    }
    let h = match run {
        Run::System => {
            if !crate::spawn::has("pacman") || !crate::spawn::has("pkexec") {
                return Err("pacman or pkexec missing".into());
            }
            if std::path::Path::new("/var/lib/pacman/db.lck").exists() {
                return Err("pacman is busy (another update or install runs)".into());
            }
            ""
        }
        Run::Aur => {
            if !app.core.updates.file.aur_ok {
                return Err("confirm the AUR notice first".into());
            }
            helper().ok_or("no AUR helper (yay or paru) installed")?
        }
    };
    if crate::spawn::terminal_name().is_none() {
        return Err("no terminal installed".into());
    }
    Ok(h)
}

/// Opens the terminal with the update. Err: why not (shown as a note).
pub fn run(app: &mut App, run: Run) -> Result<(), String> {
    let h = ready(app, run)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let id = format!("{}-{:x}{:08x}", std::process::id(), now.as_secs(), now.subsec_nanos());
    let (status, pid) = job_files(&id);
    let _ = std::fs::remove_file(&status);
    let _ = std::fs::remove_file(&pid);
    let term = crate::spawn::terminal_argv(&["sh".into(), "-c".into(), script(run, h, &status, &pid)]);
    // Its own scope: a luneod restart must not take a running pacman with it.
    let argv = if crate::spawn::uwsm() {
        crate::spawn::session_argv(&term)
    } else if crate::spawn::has("systemd-run") {
        // No `$` expansion by systemd-run (it turned the script's `$$` into `$`).
        let mut v = crate::spawn::systemd_run_scope();
        v.push(format!("--unit=app-luneo-update-{id}"));
        v.push("--".into());
        v.extend(term);
        v
    } else {
        term
    };
    let before: Vec<Pkg> = match run {
        Run::System => app.core.updates.pkgs.clone(),
        Run::Aur => app.core.updates.aur.clone(),
    };
    // The terminal's own exit says nothing (single-instance terminals exit at once): the
    // script's files tell when the update ends.
    crate::spawn::spawn(app, &argv, None)?;
    app.core.updates.job = Some(Job { run, before, status, pid, started: unix_now(), boot: boot_id() });
    app.core.updates.running = Some(run);
    save(app);
    watch_job(app);
    Ok(())
}

/// Arms the job timer (once).
fn watch_job(app: &mut App) {
    if app.core.updates.watching {
        return;
    }
    let r = app.handle().insert_source(Timer::from_duration(RUN_POLL), |_, _, app: &mut App| {
        if poll_job(app) {
            TimeoutAction::ToDuration(RUN_POLL)
        } else {
            app.core.updates.watching = false;
            TimeoutAction::Drop
        }
    });
    match r {
        Ok(_) => app.core.updates.watching = true,
        Err(e) => eprintln!("luneod: update not watched: {e}"),
    }
}

/// What the script's files say about a job.
#[derive(Debug, PartialEq, Eq)]
pub enum JobState {
    Running,
    /// Ended with this exit code.
    Done(i32),
    /// The script's shell is gone without an exit code (window closed).
    Closed,
    /// The script never started (terminal failed).
    NotStarted,
    /// Running for longer than [`RUN_STALE_S`]: maybe forgotten; a new start is allowed.
    Stale,
}

/// `code`: the status file's content; `pid_alive`: None while the pid file is missing.
pub fn job_state(code: Option<&str>, pid_alive: Option<bool>, age_s: u64) -> JobState {
    if let Some(c) = code.and_then(|c| c.trim().parse::<i32>().ok()) {
        return JobState::Done(c);
    }
    match pid_alive {
        Some(false) => JobState::Closed,
        None if age_s > RUN_START_S => JobState::NotStarted,
        _ if age_s > RUN_STALE_S => JobState::Stale,
        _ => JobState::Running,
    }
}

fn alive(pid_file: &std::path::Path) -> Option<bool> {
    let pid: i32 = std::fs::read_to_string(pid_file).ok()?.trim().parse().ok()?;
    // SAFETY: signal 0 only checks the process exists.
    let r = unsafe { libc::kill(pid, 0) };
    Some(r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// Timer while an update runs. False: stop polling.
fn poll_job(app: &mut App) -> bool {
    let Some(j) = &app.core.updates.job else { return false };
    let code = std::fs::read_to_string(&j.status).ok();
    let st = job_state(code.as_deref(), alive(&j.pid), unix_now().saturating_sub(j.started));
    match st {
        JobState::Running => true,
        // Keep watching: it may still end; a new start is allowed meanwhile.
        JobState::Stale => {
            app.core.updates.running = None;
            true
        }
        _ => {
            let Some(j) = app.core.updates.job.take() else { return false };
            let _ = std::fs::remove_file(&j.status);
            let _ = std::fs::remove_file(&j.pid);
            ended(app, j.run, j.before, st);
            false
        }
    }
}

pub fn confirm_aur(app: &mut App) {
    load_file(app);
    app.core.updates.file.aur_ok = true;
    save(app);
}

pub fn aur_confirmed(app: &App) -> bool {
    app.core.updates.file.aur_ok
}

/// The update ended: note what wants a restart, check again.
fn ended(app: &mut App, run: Run, before: Vec<Pkg>, st: JobState) {
    app.core.updates.running = None;
    let code = match st {
        JobState::Done(c) => Some(c),
        _ => None,
    };
    if code == Some(0) {
        let mut r = app.core.updates.restart.clone();
        for p in before.iter().filter(|p| wants_restart(&p.name)) {
            if !r.contains(&p.name) {
                r.push(p.name.clone());
            }
        }
        app.core.updates.restart = r;
    }
    if run == Run::System && kernel_replaced() && !app.core.updates.restart.iter().any(|n| n == "linux" || n.starts_with("linux-")) {
        app.core.updates.restart.push("linux".into());
    }
    let msg = match st {
        JobState::Done(0) => "update done".to_string(),
        JobState::Done(c) => format!("the update ended with exit code {c}"),
        JobState::NotStarted => "the terminal didn't start the update".to_string(),
        _ => "the update window closed before the update finished".to_string(),
    };
    eprintln!("luneod: {msg}");
    crate::setup::note(app, &msg, code != Some(0));
    let had = app.core.items.get(ITEM_RESTART).map(|i| i.body.clone());
    if !app.core.updates.restart.is_empty() {
        let names = app.core.updates.restart.join(", ");
        let body = format!("Updated {names}: the new versions run after a restart.");
        if had.as_deref() != Some(body.as_str()) {
            put_item(app, ITEM_RESTART, "Restart recommended".into(), body);
        }
    }
    save(app);
    check(app, Why::Page);
    crate::card::refresh(app);
}

pub fn state(app: &App) -> Json {
    let u = &app.core.updates;
    let c = &app.core.config.updates;
    json!({
        "tool": u.tool,
        "helper": helper(),
        "checking": u.checking,
        "checked": u.checked,
        "error": u.error,
        "aur_error": u.aur_error,
        "pkgs": u.pkgs,
        "aur": u.aur,
        "running": u.running,
        "job": u.job.as_ref().map(|j| json!({ "run": j.run, "started": j.started, "status": j.status, "pid": j.pid })),
        "missing": tool_missing(),
        "restart": u.restart,
        "aur_confirmed": u.file.aur_ok,
        "notified": u.file.notified.len(),
        "interval_hours": c.interval_hours,
        "notify": c.notify,
        "check_aur": c.aur,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_checkupdates_and_helpers() {
        let v = parse("linux 6.18.1.arch1-1 -> 6.18.2.arch1-1\nmesa 1:25.3.1-1 -> 1:25.3.2-1\n\nnot a line\n", "");
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], Pkg { name: "linux".into(), old: "6.18.1.arch1-1".into(), new: "6.18.2.arch1-1".into(), repo: String::new() });
        // yay 13 appends the age, paru marks ignored packages, colours are dropped.
        let y = parse("solidcraft-bin 0.55.0-1 -> 0.63.0-1 [19h9m]\n\u{1b}[1mfoo\u{1b}[0m 1-1 -> 2-1\nbar 1-1 -> 2-1 [ignored]\n", "aur");
        assert_eq!(y.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["solidcraft-bin", "foo"]);
        assert_eq!(y[0].new, "0.63.0-1");
        assert!(y.iter().all(|p| p.repo == "aur"));
        let r = parse_repos("core linux 6.18.2.arch1-1 [installed: 6.18.1.arch1-1]\nextra mesa 1:25.3.2-1\n");
        assert_eq!(r.get("linux").map(String::as_str), Some("core"));
        assert_eq!(r.get("mesa").map(String::as_str), Some("extra"));
    }

    #[test]
    fn restart_hint() {
        for n in ["linux", "linux-lts", "linux-zen", "linux-firmware", "amd-ucode", "systemd", "systemd-libs", "mesa", "hyprland", "nvidia-open"] {
            assert!(wants_restart(n), "{n}");
        }
        for n in ["linux-headers", "linux-lts-headers", "linux-api-headers", "firefox", "lib32-glibc-x", "kitty", "mesa-utils"] {
            assert!(!wants_restart(n), "{n}");
        }
    }

    #[test]
    fn checks_fall_due() {
        let h = 3600;
        assert!(!due(10 * h, 9 * h, 6, None));
        assert!(due(16 * h, 9 * h, 6, None));
        assert!(!due(100 * h, 0, 0, None), "0 hours: never automatic");
        // Resumed a minute ago, last check an hour ago: due; right after resume: not yet.
        assert!(due(10 * h, 9 * h, 6, Some(10 * h - 61)));
        assert!(!due(10 * h, 9 * h, 6, Some(10 * h - 10)));
        assert!(!due(10 * h, 10 * h - 600, 6, Some(10 * h - 120)), "checked 10 min ago");
    }

    #[test]
    fn never_noconfirm_never_root_for_the_aur() {
        for h in HELPERS {
            let c = command(Run::Aur, h);
            assert_eq!(c[0], h);
            assert!(!c.iter().any(|w| w.contains("noconfirm")), "{c:?}");
            assert!(!c.iter().any(|w| w == "pkexec" || w == "sudo"), "{c:?}");
            let s = script(Run::Aur, h, std::path::Path::new("/tmp/x.status"), std::path::Path::new("/tmp/x.pid"));
            assert!(!s.contains("noconfirm") && !s.contains("pkexec") && !s.contains("sudo"), "{s}");
        }
        let sys = command(Run::System, "");
        assert_eq!(sys, ["pkexec", "pacman", "-Syu"]);
        assert!(!script(Run::System, "", std::path::Path::new("/tmp/x"), std::path::Path::new("/tmp/p")).contains("noconfirm"));
    }

    #[test]
    fn aur_only_with_a_helper() {
        assert_eq!(helper_from(|_| false), None);
        assert_eq!(helper_from(|b| b == "paru"), Some("paru"));
        assert_eq!(helper_from(|b| b == "paru" || b == "yay"), Some("yay"));
        // Without a helper the check asks no AUR query at all.
        assert!(run_check_aur_part(None).is_none());
    }

    #[test]
    fn script_quotes_the_status_path() {
        let s = script(Run::System, "", std::path::Path::new("/run/user/1000/it's.status"), std::path::Path::new("/run/p"));
        assert!(s.contains("echo $s > '/run/user/1000/it'\\''s.status'"), "{s}");
        assert!(s.starts_with("echo $$ > '/run/p';"), "{s}");
    }

    #[test]
    fn update_ends_by_its_files_not_the_terminal() {
        assert_eq!(job_state(None, None, 5), JobState::Running, "terminal still starting");
        assert_eq!(job_state(None, Some(true), 3600), JobState::Running);
        assert_eq!(job_state(Some("0\n"), Some(false), 10), JobState::Done(0));
        assert_eq!(job_state(Some("1"), Some(true), 10), JobState::Done(1));
        assert_eq!(job_state(None, Some(false), 10), JobState::Closed, "window closed mid-update");
        assert_eq!(job_state(None, None, RUN_START_S + 1), JobState::NotStarted);
        assert_eq!(job_state(None, Some(true), RUN_STALE_S + 1), JobState::Stale);
    }

    #[test]
    fn checks_run_in_a_service_of_their_own() {
        let a = check_unit_args("yay", true);
        for o in ["--user", "--wait", "--pipe", "--collect", "--expand-environment=no", "TimeoutStopSec=5"] {
            assert!(a.iter().any(|x| x == o), "{o} in {a:?}");
        }
        assert!(a.iter().any(|x| x.starts_with(&format!("--unit={}yay-", unit_prefix()))));
        assert!(a.iter().any(|x| x.starts_with("RuntimeMaxSec=") && x[14..].parse::<u64>().unwrap() > CHECK_TIMEOUT_S));
        assert!(!check_unit_args("yay", false).iter().any(|x| x.starts_with("--expand")));
        let out = |code: i32, stdout: &str, stderr: &str| std::process::Output {
            status: std::os::unix::process::ExitStatusExt::from_raw(code << 8),
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        assert!(unit_not_started(&out(1, "", "Failed to start transient service unit: Process org.freedesktop.systemd1 exited with status 1\n")));
        assert!(unit_not_started(&out(1, "", "Failed to connect to user scope bus via local transport: No such file or directory\n")));
        assert!(!unit_not_started(&out(1, "", " -> error: failed to synchronize\n")), "the program's own failure");
        assert!(!unit_not_started(&out(1, "a 1 -> 2\n", "Failed to connect to x\n")));
    }

    #[test]
    fn a_check_leaves_nothing_behind() {
        // Needs a systemd user manager (none in a CI container) and systemd-run ≥ 254 (`$!`).
        let bus = std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| std::path::Path::new(&d).join("systemd/private").exists());
        if !bus || !crate::spawn::has("systemd-run") || !crate::spawn::systemd_run_expand_flag() {
            return;
        }
        // A daemon of its own session, like fakeroot's faked.
        let o = run_limited("sh", &["-c", "setsid sleep 300 </dev/null >/dev/null 2>&1 & echo $!; exit 3"], &[("LUNEO_T", "x".as_ref())]).unwrap();
        assert_eq!(o.status.code(), Some(3), "{}", String::from_utf8_lossy(&o.stderr));
        let pid: u32 = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap();
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists(), "the leftover was stopped with the service");
    }

    #[test]
    fn hung_checks_are_given_up() {
        assert!(!hung(1000, 1000 + CHECK_TIMEOUT_S));
        assert!(hung(1000, 1000 + CHECK_TIMEOUT_S * 3));
    }
}

#[cfg(test)]
mod job_tests {
    use super::*;

    #[test]
    fn per_job_files_and_a_saved_job() {
        let (a, ap) = job_files("1-a");
        let (b, _) = job_files("1-b");
        assert_ne!(a, b, "a stale job never writes into a newer job's status");
        assert!(a.to_string_lossy().ends_with("luneo-update-1-a.status") && ap.to_string_lossy().ends_with("luneo-update-1-a.pid"));
        let j = Job { run: Run::System, before: Vec::new(), status: a, pid: ap, started: 7, boot: "b".into() };
        let saved = Saved { job: Some(j), ..Default::default() };
        let back: Saved = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        let j = back.job.expect("job survives a luneod restart");
        assert_eq!((j.run, j.started, j.boot.as_str()), (Run::System, 7, "b"));
    }

    #[test]
    fn stale_lock_only_when_unused() {
        let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let dir = rt.join(format!("luneo-lck-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("db.lck"), "").unwrap();
        clear_stale_lock(&dir);
        assert!(!dir.join("db.lck").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
