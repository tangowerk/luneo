//! Agent awareness (M11d, SPEC 2026-12-05): running Claude Code sessions, what they do, and a
//! jump to their terminal. Claude Code keeps `~/.claude/sessions/<pid>.json` per running process
//! with `status` busy / shell / waiting / idle (written only when it changes); luneod watches the
//! directory with inotify (no idle cost), checks the process is alive (pid + start time), finds
//! the terminal window by walking up the process tree, and shows a toast (+ sound) when a session
//! needs the user or has finished while its window isn't focused (`[agents]`).
//!
//! The file format is Claude Code's internal one: unknown fields are ignored and a missing
//! directory just means no sessions.

use std::collections::HashMap;
use std::path::PathBuf;

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use inotify::{Inotify, WatchMask};
use luneo_proto::Call;
use luneo_render::{Canvas, Rgba};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::app::App;

pub mod agy;
pub mod codex;
pub mod opencode;
pub mod thumb;
use crate::items::{Item, Kind, Target, Urgency};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    Working,
    NeedsYou,
    Done,
    /// Its turn is over but a background job it started still runs (Claude Code `shell`): ready
    /// for the next prompt like Done; the frame blinks its dot green (KC 2026-12-20).
    Background,
    Other,
}

impl Phase {
    /// Its turn is over: done, or done with a background job running.
    pub fn ready(self) -> bool {
        matches!(self, Phase::Done | Phase::Background)
    }

    fn of(s: &str) -> Phase {
        match s {
            "busy" => Phase::Working,
            "shell" => Phase::Background,
            "waiting" => Phase::NeedsYou,
            "idle" => Phase::Done,
            _ => Phase::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Phase::Working => "working",
            Phase::NeedsYou => "needs you",
            Phase::Done => "done",
            Phase::Background => "done, a job runs",
            Phase::Other => "running",
        }
    }
}

/// A coding agent luneo knows (B-189): it detects its sessions and can open new ones in a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Agent {
    Claude,
    Opencode,
    Agy,
    Codex,
}

impl Agent {
    pub const ALL: [Agent; 4] = [Agent::Claude, Agent::Opencode, Agent::Agy, Agent::Codex];

    /// The program (and the word in the search: `claude luneo`).
    pub fn command(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Opencode => "opencode",
            Agent::Agy => "agy",
            Agent::Codex => "codex",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Opencode => "opencode",
            Agent::Agy => "agy",
            Agent::Codex => "Codex",
        }
    }

    pub fn parse(s: &str) -> Option<Agent> {
        let s = s.trim().to_ascii_lowercase();
        Agent::ALL.into_iter().find(|a| a.command() == s || a.label().to_ascii_lowercase() == s)
    }

    /// Icon names the agent's own package may install (icon theme or /usr/share/pixmaps): luneo shows
    /// the agent's own icon when it brought one, else its own mark (frame::agent_mark).
    pub fn icon_names(self) -> &'static [&'static str] {
        match self {
            Agent::Claude => &["claude-code", "claude"],
            Agent::Opencode => &["opencode"],
            Agent::Agy => &["antigravity-cli", "antigravity"],
            Agent::Codex => &["codex", "openai-codex"],
        }
    }

    /// Its program, if installed (PATH or ~/.local/bin).
    pub fn program(self) -> Option<PathBuf> {
        let p = crate::ai::claude::find_command(self.command());
        p.is_file().then_some(p)
    }
}

#[derive(Clone, Debug)]
pub struct Session {
    pub agent: Agent,
    pub pid: i64,
    /// Claude Code's session name ("luneo-70").
    pub name: String,
    /// Working directory, home as ~.
    pub dir: String,
    pub phase: Phase,
    /// Unix milliseconds of the last status change.
    pub since: u64,
    /// Unix milliseconds the session started (0: unknown).
    pub started: u64,
    /// Terminal window (address 0x…), if found.
    pub window: Option<String>,
    /// Claude Code's transcript of this session.
    pub transcript: Option<PathBuf>,
    pub session_id: String,
    /// What the transcript tells (M14b), read while the panel is open.
    pub detail: Detail,
}

/// From the end of a session's transcript.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Detail {
    /// A tool call without its result yet: (tool, target), e.g. ("Bash", "cargo build").
    pub activity: Option<(String, String)>,
    /// The agent's last text, first lines.
    pub last: String,
    /// Tokens of the last model call (input + cache), i.e. the context in use.
    pub context: u64,
    /// The window Claude Code compacts at (from luneo's status line command; 0: unknown).
    pub window: u64,
    pub branch: String,
    /// Transcript size and mtime when read.
    stamp: (u64, i64),
    /// Incremental reading: bytes parsed so far, an unfinished last line, open tool calls.
    pos: u64,
    partial: Vec<u8>,
    open: Vec<(String, (String, String))>,
}

#[derive(Default)]
pub struct State {
    pub list: Vec<Session>,
    pub watching: bool,
    /// Live pictures of the sessions' test monitors.
    pub thumbs: thumb::State,
    /// Sessions that ended since luneod started, newest last (the Agents app shows today's).
    pub ended: Vec<Ended>,
    /// Re-reads the transcripts while the Agents app is open.
    page_timer: Option<calloop::RegistrationToken>,
    /// A scan is scheduled (agy's state or opencode's events changed).
    scan_due: bool,
    /// What opencode's background service told (B-189 step 2).
    pub opencode: opencode::State,
    /// What Codex's rollouts said when last read (B-189 step 4).
    pub codex: codex::Cache,
    /// Messages luneo typed into sessions (reply), newest last: desktop:agents tells whether
    /// they reached the transcript.
    pub sent: Vec<Sent>,
}

/// A session that ended: what the Agents app keeps of it.
#[derive(Clone, Debug)]
pub struct Ended {
    pub agent: Agent,
    pub name: String,
    pub dir: String,
    pub started: u64,
    /// Unix milliseconds.
    pub at: u64,
    pub last: String,
}

/// How many ended sessions are kept.
const ENDED_KEEP: usize = 30;

/// A message typed into a session's terminal.
#[derive(Clone, Debug)]
pub struct Sent {
    pub pid: i64,
    pub text: String,
    /// Unix milliseconds.
    pub at: u64,
    /// The session's state when it was sent (working: Claude Code queues it until its turn ends).
    pub phase: Phase,
}

/// How many sent messages are kept.
const SENT_KEEP: usize = 20;

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Whether `text` shows up in the tail of a transcript (as a user message, queued or taken).
fn in_transcript(p: &std::path::Path, text: &str) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(p) else { return false };
    let len = f.metadata().map_or(0, |m| m.len());
    let from = len.saturating_sub(TAIL * 4);
    if f.seek(SeekFrom::Start(from)).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return false;
    }
    // The transcript is JSON: compare with the text as a JSON string body (quotes escaped).
    let needle: String = text.chars().take(60).collect();
    let needle = serde_json::to_string(&needle).unwrap_or_default();
    let needle = needle.trim_matches('"');
    String::from_utf8_lossy(&buf).contains(needle)
}

/// Buttons on a detailed card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Btn {
    Jump,
    /// Opens the mirror of the session's test monitor (watch / take over).
    Mirror,
}

/// The session's project: its folder's last part (`~/projects/luneo` → `luneo`).
pub fn project_of(s: &Session) -> &str {
    s.dir.trim_end_matches('/').rsplit('/').next().unwrap_or(&s.dir)
}

/// Opens the user's terminal in `dir` running `agent` (B-189: luneo starts it, then only watches).
pub fn new_session(app: &mut App, agent: Agent, dir: &std::path::Path, dry: bool) -> Result<String, String> {
    let prog = agent.program().ok_or_else(|| format!("{} isn't installed", agent.label()))?;
    if !dir.is_dir() {
        return Err(format!("no folder {}", crate::wsdir::tilde(dir)));
    }
    let effect = format!("new {} session in {}", agent.label(), crate::wsdir::tilde(dir));
    if dry {
        return Ok(format!("would open a {effect}"));
    }
    let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let term = crate::spawn::terminal_cmd(&format!("xdg-terminal-exec {}", q(&prog.to_string_lossy())));
    crate::ui::exec(app, &format!("cd {} && exec {term}", q(&dir.to_string_lossy())))?;
    Ok(format!("opened a {effect}"))
}

/// Folders a new session can start in: the projects under `[agents] project_root`, most recently
/// changed first, the focused app's folder (if any) first of all.
pub fn project_dirs(app: &App) -> Vec<PathBuf> {
    let root = crate::wsdir::expand(&app.core.config.agents.project_root);
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path()))
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out: Vec<PathBuf> = v.into_iter().map(|(_, p)| p).collect();
    if let Some(d) = crate::launch::focused_dir(app).filter(|d| d.is_dir() && Some(d) != std::env::var_os("HOME").map(PathBuf::from).as_ref()) {
        out.retain(|p| *p != d);
        out.insert(0, d);
    }
    out
}

impl Btn {
    pub fn label(self) -> &'static str {
        match self {
            Btn::Jump => "Jump",
            Btn::Mirror => "Test monitor",
        }
    }
}

#[derive(Deserialize)]
struct File {
    pid: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    status: String,
    #[serde(default, rename = "statusUpdatedAt")]
    status_at: u64,
    #[serde(default, rename = "updatedAt")]
    updated_at: u64,
    #[serde(default, rename = "procStart")]
    proc_start: String,
    #[serde(default, rename = "startedAt")]
    started_at: u64,
    #[serde(default)]
    kind: String,
    #[serde(default, rename = "sessionId")]
    session_id: String,
}

/// Claude Code's sessions directory (`$CLAUDE_CONFIG_DIR/sessions`, else `~/.claude/sessions`).
/// A guest instance only watches its own CLAUDE_CONFIG_DIR: it must never jump to, answer or
/// stop the user's real sessions.
fn dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return Some(PathBuf::from(d).join("sessions"));
    }
    if crate::guest() {
        return None;
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude/sessions"))
}

/// Starts watching the sessions directory and reads it once.
pub fn start(app: &mut App) {
    // A guest never touches the user's real Claude Code settings.
    if !crate::guest() {
        drop_permission_hook();
    }
    if !crate::optional::part("agents") || std::mem::replace(&mut app.core.agents.watching, true) {
        return;
    }
    watch_agy(app);
    opencode::start(app);
    liveness_scan(app);
    let Some(d) = dir() else { return };
    scan(app, false);
    if !d.is_dir() {
        return;
    }
    let watch = || -> Result<Inotify, String> {
        let ino = Inotify::init().map_err(|e| e.to_string())?;
        ino.watches()
            .add(&d, WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::DELETE | WatchMask::CREATE)
            .map_err(|e| e.to_string())?;
        Ok(ino)
    };
    let ino = match watch() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("luneod: agents: {e}");
            return;
        }
    };
    let mut buf = vec![0u8; 4096];
    let r = app.handle().insert_source(Generic::new(ino, Interest::READ, Mode::Level), move |_, ino, app: &mut App| {
        // SAFETY: reading events does not move or close the fd calloop watches.
        let ino = unsafe { ino.get_mut() };
        let mut hit = false;
        while let Ok(events) = ino.read_events(&mut buf) {
            let mut any = false;
            for e in events {
                any = true;
                hit |= e.name.and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".json"));
            }
            if !any {
                break;
            }
        }
        if hit {
            scan(app, true);
        }
        Ok(PostAction::Continue)
    });
    app.core.agents.watching = r.is_ok();
}

/// agy writes its state often while it works, Codex its prompt history: a change schedules one
/// scan 400 ms later.
fn watch_agy(app: &mut App) {
    let mut dirs = agy::watched();
    dirs.extend(codex::watched());
    if dirs.is_empty() {
        return;
    }
    let Ok(ino) = Inotify::init() else { return };
    for d in &dirs {
        if let Err(e) = ino.watches().add(d, WatchMask::MODIFY | WatchMask::CLOSE_WRITE | WatchMask::CREATE | WatchMask::DELETE) {
            eprintln!("luneod: agents: watch {}: {e}", d.display());
        }
    }
    let mut buf = vec![0u8; 4096];
    let _ = app.handle().insert_source(Generic::new(ino, Interest::READ, Mode::Level), move |_, ino, app: &mut App| {
        // SAFETY: reading events does not move or close the fd calloop watches.
        let ino = unsafe { ino.get_mut() };
        while let Ok(events) = ino.read_events(&mut buf) {
            if events.count() == 0 {
                break;
            }
        }
        scan_soon(app);
        Ok(PostAction::Continue)
    });
}

/// agy, opencode and Codex processes can end without writing anything: while one is listed, a scan
/// every few seconds notices it (and an agy that just opened its conversation). A working Codex is
/// read every second: its rollout lies in a dated folder luneod doesn't watch.
fn liveness_scan(app: &mut App) {
    let t = calloop::timer::Timer::from_duration(std::time::Duration::from_secs(5));
    let _ = app.handle().insert_source(t, |_, _, app: &mut App| {
        if app.core.agents.list.iter().any(|s| matches!(s.agent, Agent::Agy | Agent::Opencode | Agent::Codex)) {
            scan(app, true);
        }
        let next = if codex::working(app) { 1 } else { 5 };
        calloop::timer::TimeoutAction::ToDuration(std::time::Duration::from_secs(next))
    });
}

/// One scan 400 ms from now (agents write their state in bursts while they work).
fn scan_soon(app: &mut App) {
    if app.core.agents.scan_due {
        return;
    }
    app.core.agents.scan_due = true;
    let t = calloop::timer::Timer::from_duration(std::time::Duration::from_millis(400));
    let _ = app.handle().insert_source(t, |_, _, app: &mut App| {
        app.core.agents.scan_due = false;
        scan(app, true);
        calloop::timer::TimeoutAction::Drop
    });
}

/// Start time (clock ticks after boot) of `pid`, field 22 of /proc/<pid>/stat.
fn proc_start(pid: i64) -> Option<String> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 1..];
    rest.split_whitespace().nth(19).map(str::to_string)
}

/// The coding agent running below `pid` (a terminal), by program name; a breadth-first walk of
/// its child processes, a few levels and processes deep.
pub fn in_terminal(pid: i64) -> Option<Agent> {
    let mut queue = vec![(pid, 0u8)];
    let mut seen = 0;
    while let Some((p, depth)) = queue.pop() {
        seen += 1;
        if seen > 64 {
            break;
        }
        if p != pid {
            let comm = std::fs::read_to_string(format!("/proc/{p}/comm")).unwrap_or_default();
            let exe = std::fs::read_link(format!("/proc/{p}/exe")).ok();
            let exe_name = exe.as_ref().and_then(|e| e.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(a) = Agent::ALL.into_iter().find(|a| comm.trim() == a.command() || exe_name == a.command()) {
                return Some(a);
            }
        }
        if depth >= 4 {
            continue;
        }
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{p}/task")) else { continue };
        for t in tasks.flatten() {
            let kids = std::fs::read_to_string(t.path().join("children")).unwrap_or_default();
            queue.extend(kids.split_whitespace().filter_map(|k| k.parse().ok()).map(|k| (k, depth + 1)));
        }
    }
    None
}

fn ppid(pid: i64) -> Option<i64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// The window whose process is an ancestor of `pid`.
fn window_of(pid: i64, windows: &HashMap<i64, String>) -> Option<String> {
    let mut cur = pid;
    for _ in 0..32 {
        if let Some(a) = windows.get(&cur) {
            return Some(a.clone());
        }
        cur = ppid(cur).filter(|p| *p > 1)?;
    }
    None
}

/// The project of a working directory: its last folder (`~/projects/gw-case` → `gw-case`).
fn project(dir: &str) -> &str {
    dir.trim_end_matches('/').rsplit('/').next().filter(|p| !p.is_empty()).unwrap_or(dir)
}

fn short(d: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && d.starts_with(&h) => format!("~{}", &d[h.len()..]),
        _ => d.to_string(),
    }
}

/// The app was switched on or off (Setup → Apps). Off: no sessions, and no agent keeps its access. The watches stay for
/// the next time, but nothing is read.
pub fn switched(app: &mut App, on: bool) {
    if on && !app.core.agents.watching {
        return start(app);
    }
    if on {
        opencode::connect(app);
    } else {
        opencode::forget(app);
        crate::capture::control::stop(app);
    }
    scan(app, false);
}

/// Re-reads the sessions; `notify`: toast transitions (not on the first read).
pub fn scan(app: &mut App, notify: bool) {
    if !crate::optional::part("agents") {
        let gone = std::mem::take(&mut app.core.agents.list);
        if !gone.is_empty() {
            for s in &gone {
                app.core.items.remove(&item_id(s.pid));
            }
            crate::status::items_changed(app);
            crate::palette::agents_changed(app);
            crate::appinfo::changed(app);
            crate::state::touch(app);
        }
        return;
    }
    let mut files: Vec<File> = Vec::new();
    if let Some(d) = dir()
        && let Ok(rd) = std::fs::read_dir(&d)
    {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let Ok(s) = std::fs::read_to_string(&p) else { continue };
            let Ok(f) = serde_json::from_str::<File>(&s) else { continue };
            // Alive and the same process (pids are reused).
            if f.pid <= 0 || (!f.proc_start.is_empty() && proc_start(f.pid).as_deref() != Some(f.proc_start.as_str())) {
                continue;
            }
            if !f.kind.is_empty() && f.kind != "interactive" {
                continue;
            }
            // luneo's own Claude Code (the panel's AI and its warm spare) is no agent of the user.
            if ppid(f.pid) == Some(std::process::id() as i64) {
                continue;
            }
            files.push(f);
        }
    }
    // luneo-wm's windows (address 0x<id>) by pid.
    let windows: HashMap<i64, String> = app.core.wm.windows.iter().filter(|w| w.pid > 0).map(|w| (w.pid as i64, format!("0x{:x}", w.id))).collect();
    let mut list: Vec<Session> = files
        .into_iter()
        .map(|f| Session {
            agent: Agent::Claude,
            transcript: transcript_of(&f.session_id),
            session_id: f.session_id.clone(),
            detail: Detail::default(),
            pid: f.pid,
            name: if f.name.is_empty() { format!("claude {}", f.pid) } else { f.name },
            dir: short(&f.cwd),
            phase: Phase::of(&f.status),
            since: if f.status_at > 0 { f.status_at } else { f.updated_at },
            started: f.started_at,
            window: window_of(f.pid, &windows),
        })
        .collect();
    list.extend(agy::sessions(app, &windows));
    list.extend(opencode::sessions(app, &windows));
    list.extend(codex::sessions(app, &windows));
    // Needs you first, then working, then done; newest change first within each.
    let rank = |p: Phase| match p {
        Phase::NeedsYou => 0,
        Phase::Working | Phase::Other => 1,
        Phase::Done | Phase::Background => 2,
    };
    list.sort_by(|a, b| rank(a.phase).cmp(&rank(b.phase)).then(b.since.cmp(&a.since)));
    let old: HashMap<i64, Phase> = app.core.agents.list.iter().map(|s| (s.pid, s.phase)).collect();
    // Claude Code's details come from its transcript, read incrementally: keep what was read.
    for s in list.iter_mut().filter(|s| s.agent == Agent::Claude) {
        if let Some(o) = app.core.agents.list.iter().find(|o| o.pid == s.pid) {
            s.detail = o.detail.clone();
        }
    }
    let gone: Vec<i64> = old.keys().filter(|p| !list.iter().any(|s| s.pid == **p)).copied().collect();
    let h = held(app);
    let old_list = std::mem::replace(&mut app.core.agents.list, list.clone());
    restore(app, h);
    // agy's and opencode's details come with each scan: a new step shows without a phase change.
    let mut changed = !gone.is_empty()
        || list.iter().filter(|s| s.agent != Agent::Claude).any(|s| old_list.iter().find(|o| o.pid == s.pid).is_none_or(|o| o.detail != s.detail));
    for pid in gone {
        changed |= app.core.items.remove(&item_id(pid)).is_some();
    }
    // Sessions that ended (their file went): kept for the Agents app.
    let now = now_ms();
    for o in old_list.iter().filter(|o| !list.iter().any(|s| s.pid == o.pid)) {
        let e = &mut app.core.agents.ended;
        e.push(Ended { agent: o.agent, name: o.name.clone(), dir: o.dir.clone(), started: o.started, at: now, last: o.detail.last.clone() });
        if e.len() > ENDED_KEEP {
            e.remove(0);
        }
        changed = true;
    }
    if notify {
        // What a session waits for comes from its transcript: read before the toast tells it.
        if list.iter().any(|s| old.get(&s.pid).copied() != Some(s.phase)) {
            refresh_details(app);
        }
        let list = app.core.agents.list.clone();
        for s in &list {
            let before = old.get(&s.pid).copied();
            if before == Some(s.phase) {
                continue;
            }
            changed = true;
            match s.phase {
                Phase::NeedsYou if app.core.config.agents.toast_waiting => toast(app, s, "needs you"),
                Phase::Done | Phase::Background if before == Some(Phase::Working) && app.core.config.agents.toast_done => {
                    toast(app, s, "is done")
                }
                // Working again: the old "needs you" / "done" is stale.
                Phase::Working if app.core.items.get(&item_id(s.pid)).is_some() => {
                    app.core.items.remove(&item_id(s.pid));
                    crate::status::items_changed(app);
                }
                _ => {}
            }
        }
    }
    if changed && crate::card::is_open(app) {
        crate::card::refresh(app);
    }
    if changed {
        crate::palette::agents_changed(app);
    }
    crate::appinfo::changed(app);
    crate::state::touch(app);
}

/// `~/.claude/projects/<dir>/<session id>.jsonl` (the directory name is Claude Code's mangled cwd).
fn transcript_of(id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains('/') {
        return None;
    }
    // The same Claude dir as the sessions (a guest's own CLAUDE_CONFIG_DIR).
    let base = match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".claude"),
    };
    let root = base.join("projects");
    std::fs::read_dir(root).ok()?.flatten().map(|e| e.path().join(format!("{id}.jsonl"))).find(|p| p.is_file())
}

/// Bytes read from the end of a transcript.
const TAIL: u64 = 256 * 1024;

/// Re-reads the transcripts that changed (the panel calls it every second while open).
/// True: something shown changed.
pub fn refresh_details(app: &mut App) -> bool {
    let mut changed = false;
    let windows: HashMap<String, u64> = std::fs::read_to_string(luneo_proto::claude::context_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    for s in &mut app.core.agents.list {
        let w = windows.get(&s.session_id).copied().unwrap_or(0);
        if w != s.detail.window {
            s.detail.window = w;
            changed = true;
        }
        let Some(p) = &s.transcript else { continue };
        let Ok(m) = std::fs::metadata(p) else { continue };
        use std::os::unix::fs::MetadataExt;
        let stamp = (m.len(), m.mtime_nsec() + m.mtime() * 1_000_000_000);
        if stamp == s.detail.stamp {
            continue;
        }
        // Grown: only the new bytes are parsed, on top of what was read (transcripts reach 100+ MB).
        let mut d = if stamp.0 >= s.detail.pos && s.detail.pos > 0 { s.detail.clone() } else { Detail::default() };
        if read_detail(p, &mut d).is_none() {
            continue;
        }
        d.stamp = stamp;
        d.window = s.detail.window;
        changed |= d.activity != s.detail.activity || d.last != s.detail.last || d.context != s.detail.context || d.branch != s.detail.branch;
        s.detail = d;
    }
    changed
}

/// Reads the transcript from `d.pos` on (the last TAIL bytes on a fresh start) into `d`.
fn read_detail(p: &std::path::Path, d: &mut Detail) -> Option<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let fresh = d.pos == 0 || len < d.pos;
    let from = if fresh { len.saturating_sub(TAIL) } else { d.pos };
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = std::mem::take(&mut d.partial);
    if fresh {
        buf.clear();
    }
    f.take(len - from).read_to_end(&mut buf).ok()?;
    // Only whole lines; the rest waits for the next read.
    let end = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    d.partial = buf.split_off(end);
    d.pos = len;
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if fresh && from > 0 {
        lines.next(); // cut in the middle
    }
    parse_into(d, lines);
    Some(())
}

/// The detail from transcript lines (oldest first).
#[cfg(test)]
fn parse_detail<'a>(lines: impl Iterator<Item = &'a str>) -> Detail {
    let mut d = Detail::default();
    parse_into(&mut d, lines);
    d
}

/// Adds transcript lines (oldest first) to `d`.
fn parse_into<'a>(d: &mut Detail, lines: impl Iterator<Item = &'a str>) {
    // Open tool calls: id → (tool, target).
    let mut open = std::mem::take(&mut d.open);
    for line in lines {
        if !line.contains("\"message\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Json>(line) else { continue };
        if let Some(b) = v["gitBranch"].as_str().filter(|b| !b.is_empty()) {
            d.branch = b.to_string();
        }
        let blocks = v["message"]["content"].as_array().cloned().unwrap_or_default();
        match v["type"].as_str() {
            Some("assistant") => {
                let u = &v["message"]["usage"];
                let ctx = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                    .iter()
                    .filter_map(|k| u[*k].as_u64())
                    .sum::<u64>();
                if ctx > 0 {
                    d.context = ctx;
                }
                for b in &blocks {
                    match b["type"].as_str() {
                        Some("text") => {
                            let t = b["text"].as_str().unwrap_or("").trim();
                            if !t.is_empty() {
                                d.last = first_lines(t, 400);
                            }
                        }
                        Some("tool_use") => {
                            let id = b["id"].as_str().unwrap_or("").to_string();
                            let name = b["name"].as_str().unwrap_or("tool").to_string();
                            let target = tool_target(&name, &b["input"]);
                            open.push((id, (short_tool(&name), target)));
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for b in &blocks {
                    if b["type"] == "tool_result"
                        && let Some(id) = b["tool_use_id"].as_str()
                    {
                        open.retain(|(o, _)| o != id);
                    }
                }
                // A new prompt from the user: older calls are over.
                if blocks.iter().any(|b| b["type"] == "text") || v["message"]["content"].is_string() {
                    open.clear();
                }
            }
            _ => {}
        }
    }
    // Calls whose result never came (a crash) mustn't pile up over a long session.
    if open.len() > 64 {
        open.drain(..open.len() - 64);
    }
    d.activity = open.last().map(|(_, a)| a.clone());
    d.open = open;
}

/// `mcp__luneo__screen` → `luneo:screen`.
pub(crate) fn short_tool(name: &str) -> String {
    match name.strip_prefix("mcp__") {
        Some(rest) => rest.replacen("__", ":", 1),
        None => name.to_string(),
    }
}

/// What a tool call works on, one line.
pub(crate) fn tool_target(name: &str, input: &Json) -> String {
    let home = |s: &str| short(s);
    let s = match name {
        "Bash" => input["description"].as_str().filter(|d| !d.is_empty()).or(input["command"].as_str()).unwrap_or("").to_string(),
        "Read" | "Edit" | "Write" | "NotebookEdit" => home(input["file_path"].as_str().or(input["notebook_path"].as_str()).unwrap_or("")),
        "Grep" | "Glob" => input["pattern"].as_str().unwrap_or("").to_string(),
        "WebFetch" => input["url"].as_str().unwrap_or("").to_string(),
        "WebSearch" => input["query"].as_str().unwrap_or("").to_string(),
        "Agent" | "Task" => input["description"].as_str().unwrap_or("").to_string(),
        _ => input.get("op").and_then(Json::as_str).unwrap_or("").to_string(),
    };
    first_lines(&s, 160).replace('\n', " ")
}

/// The first characters of `s` (on a char boundary), with an ellipsis when cut.
pub(crate) fn first_lines(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", s[..cut].trim_end())
}

fn session(app: &App, pid: i64) -> Result<Session, String> {
    app.core.agents.list.iter().find(|s| s.pid == pid).cloned().ok_or_else(|| format!("no Claude Code session {pid}"))
}

/// Types `text` + Enter into the session's terminal (without focusing it); an empty text only
/// presses `keys`.
pub fn send_input(app: &mut App, pid: i64, text: &str, keys: &[&str], dry: bool) -> Result<String, String> {
    let s = session(app, pid)?;
    let w = s.window.clone().ok_or_else(|| format!("no terminal window found for {}", s.name))?;
    if dry {
        return Ok(format!("send to {}", s.name));
    }
    let text = text.replace(['\r', '\n'], " ");
    crate::capture::control::window_input(app, &w, text.trim(), keys)?;
    if text.trim().is_empty() {
        return Ok(format!("sent to {}", s.name));
    }
    let sent = &mut app.core.agents.sent;
    sent.push(Sent { pid, text: text.trim().to_string(), at: now_ms(), phase: s.phase });
    if sent.len() > SENT_KEEP {
        sent.remove(0);
    }
    Ok(match s.phase {
        Phase::Working => format!(
            "typed into {}'s terminal; it is working, so Claude Code queues the message until its turn ends (desktop:agents shows when it arrives)",
            s.name
        ),
        _ => format!("sent to {} (desktop:agents shows when it reached the session)", s.name),
    })
}

/// The buttons of a detailed card: jump in, and the test monitor's mirror when it has one.
pub fn buttons(app: &App, s: &Session) -> Vec<Btn> {
    let mut b = vec![Btn::Jump];
    if monitor(app, s).is_some() {
        b.push(Btn::Mirror);
    }
    b
}

/// The keyboard selection in the agents column as (session pid, focused button): the list re-sorts,
/// so Enter must keep meaning the same button of the same session.
fn held(app: &App) -> Option<(i64, usize)> {
    let s = app.core.agents.list.get(app.ui.agent_sel?)?;
    Some((s.pid, app.ui.agent_btn))
}

/// Puts the selection back on the session `held` saw (the button kept while it still exists).
fn restore(app: &mut App, h: Option<(i64, usize)>) {
    let Some((pid, btn)) = h else { return };
    match app.core.agents.list.iter().position(|s| s.pid == pid) {
        Some(i) => {
            let n = buttons(app, &app.core.agents.list[i]).len();
            app.ui.agent_sel = Some(i);
            app.ui.agent_btn = if btn < n { btn } else { 0 };
        }
        None => {
            app.ui.agent_sel = None;
            app.ui.agent_btn = 0;
        }
    }
}

/// Runs a card button (from a click or Enter).
pub fn press(app: &mut App, pid: i64, b: Btn) {
    match b {
        Btn::Jump => jump(app, pid),
        Btn::Mirror => mirror(app, pid),
    }
}

/// The test monitor a session's agent made through luneo's MCP: the monitor whose connection runs
/// in the session's process tree.
pub fn monitor(app: &App, s: &Session) -> Option<String> {
    app.cap.testmon.mons.iter().filter(|m| !m.held).find_map(|m| {
        let peer = crate::ipc::peer(app, m.owner?)?;
        let mut pid = peer.pid as i64;
        for _ in 0..32 {
            if pid == s.pid {
                return Some(m.name.clone());
            }
            pid = ppid(pid).filter(|p| *p > 1)?;
        }
        None
    })
}

/// What the session is about, from its terminal's title (Claude Code and agy set it to the
/// conversation's topic, "✳ Mondphasen-Seite …"); None when it only names the program or folder.
pub fn topic(app: &App, s: &Session) -> Option<String> {
    let addr = s.window.as_deref()?;
    let w = crate::wmc::any_clients(app).into_iter().find(|c| c.address == addr)?;
    let t = w.title.trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
    let proj = project_of(s);
    let plain = t.is_empty()
        || t.eq_ignore_ascii_case(s.agent.command())
        || t.eq_ignore_ascii_case(&s.agent.label())
        || t == proj
        || t.starts_with('~')
        || t.starts_with('/');
    (!plain).then(|| t.to_string())
}

/// Opens the mirror of the session's test monitor: a luneo app of its own (watch, take over).
pub fn mirror(app: &mut App, pid: i64) {
    let Some(mon) = app.core.agents.list.iter().find(|s| s.pid == pid).and_then(|s| monitor(app, s)) else {
        crate::palette::set_note(app, "this session has no test monitor", true);
        return;
    };
    crate::card::close(app);
    crate::capture::preview::open_mirror(app, &mon);
}

pub(crate) fn item_id(pid: i64) -> String {
    format!("agent:{pid}")
}

/// A toast for `s`, unless its window has the focus.
fn toast(app: &mut App, s: &Session, what: &str) {
    let focused = crate::wmc::focused_address(app);
    if s.window.is_some() && s.window == focused {
        return;
    }
    let item = Item {
        id: item_id(s.pid),
        kind: Kind::Notice,
        source: "agents".into(),
        title: format!("{} {what}", s.name),
        body: match (&s.detail.activity, s.phase) {
            (Some((tool, target)), Phase::NeedsYou) => format!("{} · asks: {tool} {}", s.agent.label(), first_lines(target, 80)),
            _ => format!("{} · {}", s.agent.label(), s.dir),
        },
        urgency: Urgency::Normal,
        target: s.window.clone().map(Target::Window),
        action: s.window.as_ref().map(|_| "Jump".to_string()),
        dismissable: true,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: None,
    };
    // A changed title replaces the old toast of this session.
    app.core.items.remove(&item.id);
    crate::status::add_item(app, item);
    if app.core.config.agents.sound
        && app.core.config.notify.sound
        && !crate::games::quiet(app)
        && let Some(p) = crate::notify::bundled("notify")
    {
        crate::notify::play_file(app, &p);
    }
}

/// While the Agents app is open, its rows follow the transcripts (what a session does now).
pub fn page_tick(app: &mut App) {
    if app.core.agents.page_timer.is_some() {
        return;
    }
    let t = calloop::timer::Timer::from_duration(std::time::Duration::from_secs(2));
    app.core.agents.page_timer = app
        .handle()
        .insert_source(t, |_, _, app: &mut App| {
            if !crate::pages::is_open(app, crate::palette::Mode::Agents) {
                app.core.agents.page_timer = None;
                return calloop::timer::TimeoutAction::Drop;
            }
            if refresh_details(app) {
                crate::palette::agents_changed(app);
            }
            calloop::timer::TimeoutAction::ToDuration(std::time::Duration::from_secs(2))
        })
        .ok();
}

/// Jumps to the session's terminal and closes the panel.
pub fn jump(app: &mut App, pid: i64) {
    scan(app, false);
    let Some(w) = app.core.agents.list.iter().find(|s| s.pid == pid).and_then(|s| s.window.clone()) else {
        crate::palette::set_note(app, "no window found for this session", true);
        return;
    };
    // Focusing needs the keyboard back from the card first; window.focus flies there.
    let call = Call { name: "window.focus".into(), params: json!({ "address": w }) };
    crate::card::close_then(app, call);
}

fn ago(ms: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let s = now.saturating_sub(ms) / 1000;
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h", s / 3600),
    }
}

/// A one-line session row (done sessions when space is short): name, project, state.
const ROW: f32 = 34.0;
/// A two-line session card (M14b, compact since 2026-12-06): name, project + branch and state;
/// what it is doing (or its question) with the context fill or, on hover / keyboard focus and for
/// questions, its buttons.
const CARD: f32 = 56.0;
const BTN_H: f32 = 20.0;
const CARD_GAP: f32 = 6.0;
/// Context window the bar is drawn against (Claude Code's default; 1M sessions just show more).
const CONTEXT_MAX: u64 = 200_000;

/// Which sessions get a detailed card: every one that is not done (the list is sorted: needs
/// you, working, done), done ones too while all of them fit into `h` together.
fn detailed(phases: &[Phase], h: f32) -> Vec<bool> {
    let active = phases.iter().filter(|p| !p.ready()).count();
    let done = phases.len() - active;
    let mut big_done = done;
    while big_done > 0 && (active + big_done) as f32 * (CARD + CARD_GAP) + (done - big_done) as f32 * ROW > h {
        big_done -= 1;
    }
    let mut seen = 0;
    phases
        .iter()
        .map(|p| {
            if !p.ready() {
                return true;
            }
            seen += 1;
            seen <= big_done
        })
        .collect()
}

/// The sessions shown from `first` within `h`: (index, detailed).
fn rows_from(big: &[bool], first: usize, h: f32) -> Vec<(usize, bool)> {
    let mut out = Vec::new();
    let mut y = 0.0;
    for (i, &d) in big.iter().enumerate().skip(first) {
        let rh = if d { CARD } else { ROW };
        if y + rh > h {
            break;
        }
        out.push((i, d));
        y += rh + if d { CARD_GAP } else { 0.0 };
    }
    out
}

/// The first session shown and the rows of the column (height `h`): keeps the keyboard
/// selection visible and leaves no empty space at the bottom while sessions are scrolled away.
pub fn visible(app: &App, list: &[Session], sel: Option<usize>, h: f32) -> (usize, Vec<(usize, bool)>) {
    let phases: Vec<Phase> = list.iter().map(|s| s.phase).collect();
    let big = detailed(&phases, h);
    let n = list.len();
    let mut first = app.ui.agent_first.get().min(n.saturating_sub(1));
    if let Some(s) = sel.filter(|s| *s < n) {
        first = first.min(s);
        while first < s && !rows_from(&big, first, h).iter().any(|(i, _)| *i == s) {
            first += 1;
        }
    }
    while first > 0 && rows_from(&big, first - 1, h).last().is_some_and(|(i, _)| *i + 1 == n) {
        first -= 1;
    }
    app.ui.agent_first.set(first);
    (first, rows_from(&big, first, h))
}

/// Mouse wheel over the column: `steps` sessions down (negative: up), never past the end.
pub fn scroll(app: &mut App, steps: i64) {
    let n = app.core.agents.list.len();
    let h = app.ui.agent_rect.get()[3];
    let phases: Vec<Phase> = app.core.agents.list.iter().map(|s| s.phase).collect();
    let big = detailed(&phases, h);
    let mut first = app.ui.agent_first.get() as i64;
    for _ in 0..steps.abs() {
        let next = first + steps.signum();
        if next < 0 {
            break;
        }
        // Down only while sessions remain below the shown ones.
        if steps > 0 && rows_from(&big, first as usize, h).last().is_none_or(|(i, _)| *i + 1 >= n) {
            break;
        }
        first = next;
    }
    app.ui.agent_first.set(first.max(0) as usize);
}

/// Paints the sessions `rows` (from `visible`) into the column at (x, y, w); the title is drawn
/// by the caller.
#[allow(clippy::too_many_arguments)]
pub fn paint(app: &App, c: &mut Canvas, t: &Theme, list: &[Session], sel: Option<usize>, rows: &[(usize, bool)], x: f32, y: f32, w: f32, hits: &mut Hits) {
    let sf = panel::ui(t, t.fs_small, false);
    let mf = panel::num(t, t.fs_small, false);
    // The pointer over the card (the hand / highlight follow it): its buttons show.
    let ptr = app.pointer_at.as_ref().filter(|p| p.role == crate::app::Role::Card).map(|p| (p.x as f32, p.y as f32));
    let mut ry = y;
    for &(i, detailed) in rows {
        let s = &list[i];
        let rh = if detailed { CARD } else { ROW };
        let (bx, bw) = (x + t.pad * 0.5, w - t.pad);
        let rad = (t.radius * 0.6).min(8.0);
        // The card first: its buttons, pushed later, win.
        hits.push(bx, ry, bw, rh, Hit::Agent(s.pid));
        if detailed {
            c.rrect(bx, ry, bw, rh, rad, t.surface_2);
            c.border(bx, ry, bw, rh, rad, 1.0, if sel == Some(i) { t.accent } else { t.line });
        } else if sel == Some(i) {
            c.rrect(bx, ry, bw, rh - 2.0, rad, t.surface_hi);
            c.rect(bx, ry + 6.0, 3.0, rh - 14.0, t.accent);
        }
        let col = match s.phase {
            Phase::NeedsYou => t.warn,
            Phase::Working => t.accent,
            Phase::Done | Phase::Background => Rgba(120, 190, 120, 255),
            Phase::Other => t.muted,
        };
        let pad = if detailed { 12.0 } else { t.pad * 0.5 + 6.0 };
        let cy = ry + if detailed { 18.0 } else { ROW / 2.0 };
        let dx = bx + pad;
        c.rrect(dx, cy - 2.0, 5.0, 5.0, 2.5, col);
        let tx = dx + 14.0;
        let right_x = bx + bw - pad;
        // Line 1: name · project · branch, the state on the right.
        let right = format!("{} · {}", s.phase.label(), ago(s.since));
        let mut rw = c.measure(&right, mf);
        c.text(right_x - rw, cy, &right, mf, if s.phase == Phase::NeedsYou { t.warn } else { t.muted });
        // Messages typed while it works wait in Claude Code's queue, invisible in its terminal
        // until the turn ends (Take 7): the card says so.
        let q = queued(app, s);
        if q > 0 {
            let lbl = if q == 1 { "1 message queued · ".to_string() } else { format!("{q} messages queued · ") };
            let qw = c.measure(&lbl, mf);
            c.text(right_x - rw - qw, cy, &lbl, mf, t.accent);
            rw += qw;
        }
        // Its luneo grant (B-187): a test monitor agent shows only here, not as a pill.
        if let Some(g) = app.cap.agent.of_pid(s.pid) {
            let lbl = format!("{} · ", g.scope.short());
            let gw = c.measure(&lbl, mf);
            c.text(right_x - rw - gw, cy, &lbl, mf, if g.on_user_screens() { t.warn } else { t.accent });
            rw += gw;
        }
        // The project folder first and loudest (KC 2026-12-12: the most important thing here),
        // then the session's title and the branch.
        let room = right_x - rw - 12.0 - tx;
        let pf = panel::ui(t, t.fs_body + 2.0, true);
        let proj = panel::fit(c, project(&s.dir), pf, room * 0.5);
        let pw = c.text(tx, cy, &proj, pf, t.accent);
        let d = &s.detail;
        let mut sub = s.name.clone();
        if !d.branch.is_empty() {
            sub.push_str(&format!(" · {}", d.branch));
        }
        let sub = panel::fit(c, &sub, sf, room - pw - 10.0);
        c.text(tx + pw + 10.0, cy, &sub, sf, t.muted);
        if !detailed {
            ry += rh;
            continue;
        }
        // Line 2: what it does (or asks), then the context fill or the buttons.
        let ly = cy + 21.0;
        let over = ptr.is_some_and(|(px, py)| px >= bx && px < bx + bw && py >= ry && py < ry + rh);
        let show_btns = over || sel == Some(i);
        let bf = panel::ui(t, t.fs_small, false);
        let btns = if show_btns { buttons(app, s) } else { Vec::new() };
        let widths: Vec<f32> = btns.iter().map(|b| c.measure(b.label(), bf) + 16.0).collect();
        let mut end = right_x;
        if !btns.is_empty() {
            end -= widths.iter().sum::<f32>() + 5.0 * (btns.len() as f32 - 1.0);
            let mut bx3 = end;
            let byy = ly - BTN_H / 2.0;
            for (k, b) in btns.iter().enumerate() {
                let lw = widths[k];
                let primary = *b == Btn::Jump;
                let focus = sel == Some(i) && app.ui.agent_btn == k;
                c.rrect(bx3, byy, lw, BTN_H, t.radius.min(4.0), if focus { t.accent } else { t.surface });
                c.border(bx3, byy, lw, BTN_H, t.radius.min(4.0), 1.0, if primary || focus { t.accent } else { t.line_strong });
                let bc = if focus { t.on_accent } else if primary { t.accent } else { t.text };
                c.text(bx3 + 8.0, ly, b.label(), bf, bc);
                hits.push(bx3, byy, lw, BTN_H, Hit::AgentBtn(s.pid, *b));
                bx3 += lw + 5.0;
            }
            end -= 12.0;
        } else if d.context > 0 {
            // The real window from the status line; unknown: 200k, or 1M once past it.
            let max = match d.window {
                0 if d.context > CONTEXT_MAX => 1_000_000,
                0 => CONTEXT_MAX,
                w => w,
            };
            let f = (d.context as f32 / max as f32).min(1.0);
            let lbl = format!("{}k", d.context / 1000);
            let (bw2, lw) = (44.0, c.measure(&lbl, mf));
            let bx2 = right_x - bw2;
            c.text(bx2 - 6.0 - lw, ly, &lbl, mf, t.faint);
            c.rect(bx2, ly - 2.0, bw2, 4.0, t.surface_hi);
            c.rect(bx2, ly - 2.0, bw2 * f, 4.0, if f > 0.8 { t.warn } else { t.muted });
            end = bx2 - 6.0 - lw - 12.0;
        }
        let avail = end - tx;
        match (&d.activity, s.phase) {
            (Some((tool, target)), Phase::Working | Phase::NeedsYou) => {
                let tf = panel::ui(t, t.fs_small, true);
                let tw = c.text(tx, ly, tool, tf, if s.phase == Phase::NeedsYou { t.warn } else { t.accent });
                let f = panel::fit(c, target, sf, avail - tw - 8.0);
                c.text(tx + tw + 8.0, ly, &f, sf, t.text);
            }
            _ => {
                let (txt, col) = match s.phase {
                    Phase::NeedsYou => ("waiting for your answer", t.warn),
                    Phase::Working => ("thinking …", t.muted),
                    Phase::Done => ("finished its turn", t.faint),
                    Phase::Background => ("finished its turn · a background job still runs", t.faint),
                    Phase::Other => ("", t.faint),
                };
                let f = panel::fit(c, txt, sf, avail);
                c.text(tx, ly, &f, sf, col);
            }
        }
        ry += rh + CARD_GAP;
    }
}

/// Messages luneo typed into session `s` while it was working, in the same turn (its state
/// hasn't changed since) and at most 10 minutes ago: Claude Code still holds them.
pub fn queued(app: &App, s: &Session) -> usize {
    if s.phase != Phase::Working {
        return 0;
    }
    let now = now_ms();
    app.core.agents.sent.iter().filter(|m| m.pid == s.pid && m.phase == Phase::Working && m.at >= s.since && now.saturating_sub(m.at) < 600_000).count()
}

/// For desktop:agents (the palette AI and MCP): the coding-agent sessions with their window,
/// and what agents did on this desktop lately (their tool calls, their undoable changes).
pub fn report(app: &mut App, limit: usize) -> Json {
    refresh_details(app);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let secs = |t: u64| now.saturating_sub(t) / 1000;
    let clients = crate::wmc::any_clients(app);
    let sessions: Vec<Json> = app
        .core
        .agents
        .list
        .iter()
        .map(|s| {
            let win = s.window.as_ref().and_then(|w| clients.iter().find(|c| &c.address == w));
            let sent: Vec<Json> = app
                .core
                .agents
                .sent
                .iter()
                .filter(|m| m.pid == s.pid)
                .map(|m| {
                    let arrived = s.transcript.as_deref().is_some_and(|p| in_transcript(p, &m.text));
                    let status = match (arrived, m.phase) {
                        (true, _) => "in the session's transcript",
                        (false, Phase::Working) => "typed while it was working: queued in Claude Code, not in the transcript yet",
                        (false, _) => "typed, not in the transcript yet",
                    };
                    json!({ "text": m.text, "ago_s": secs(m.at), "status": status })
                })
                .collect();
            json!({
                "agent": s.agent.command(), "pid": s.pid, "name": s.name, "dir": s.dir, "state": s.phase.label(), "state_since_s": secs(s.since),
                "window": s.window, "workspace": win.map(|c| crate::wintypes::place_name(app, c)),
                "doing": s.detail.activity.as_ref().map(|(t, x)| format!("{t} {x}")),
                "asks": (s.phase == Phase::NeedsYou).then(|| s.detail.activity.as_ref().map(|(t, x)| format!("{t} {x}"))).flatten(),
                "test_monitor": monitor(app, s),
                "last_text": s.detail.last, "branch": s.detail.branch,
                "sent_by_luneo": sent,
                "queued_shown_on_card": queued(app, s),
            })
        })
        .collect();
    let acts: Vec<Json> = app
        .cap
        .ctl
        .activity
        .iter()
        .rev()
        .take(limit)
        .map(|(t, who, what)| json!({ "ago_s": secs(*t), "agent": who, "did": what }))
        .collect();
    let steps: Vec<Json> = app
        .core
        .journal
        .recent(limit)
        .iter()
        .rev()
        .map(|e| json!({ "ago_s": secs(e.t), "by": e.origin.as_deref().unwrap_or("the user"), "action": e.action.name, "params": brief(&e.action.params) }))
        .collect();
    json!({ "sessions": sessions, "agent_activity": acts, "changes": steps })
}

/// Journal params as a reader needs them: a long list (music.play's 15 tracks) becomes its count
/// and first entry, long strings are cut.
fn brief(v: &Json) -> Json {
    match v {
        Json::Array(a) if a.len() > 3 => {
            let first = a.first().map(|f| brief(f).get("title").cloned().unwrap_or_else(|| brief(f))).unwrap_or(Json::Null);
            json!({ "count": a.len(), "first": first })
        }
        Json::Array(a) => Json::Array(a.iter().map(brief).collect()),
        Json::Object(o) => Json::Object(o.iter().map(|(k, x)| (k.clone(), brief(x))).collect()),
        Json::String(t) if t.chars().count() > 120 => Json::String(format!("{}…", t.chars().take(117).collect::<String>())),
        _ => v.clone(),
    }
}

/// State for `introspect`.
pub fn state(app: &App) -> Json {
    json!({
        "watching": app.core.agents.watching,
        "thumbs": thumb::state(app),
        "sessions": app.core.agents.list.iter().map(|s| json!({
            "agent": s.agent.command(), "pid": s.pid, "name": s.name, "dir": s.dir, "phase": s.phase.label(), "since": s.since, "window": s.window,
            "test_monitor": monitor(app, s),
            "activity": s.detail.activity, "last": s.detail.last, "context": s.detail.context, "branch": s.detail.branch,
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_params() {
        let tracks: Vec<Json> = (0..15).map(|i| json!({ "id": format!("v{i}"), "title": format!("T{i}") })).collect();
        assert_eq!(brief(&json!({ "tracks": tracks, "volume": 40 })), json!({ "tracks": { "count": 15, "first": "T0" }, "volume": 40 }));
        assert_eq!(brief(&json!([1, 2])), json!([1, 2]));
        assert_eq!(brief(&json!("x".repeat(200))).as_str().unwrap().chars().count(), 118);
    }

    #[test]
    fn column_layout() {
        use Phase::*;
        // Two working, one done; room for two cards: the done one goes compact, nothing scrolls.
        let ph = [Working, Working, Done];
        let big = detailed(&ph, 2.0 * (CARD + CARD_GAP) + ROW);
        assert_eq!(big, [true, true, false]);
        assert_eq!(rows_from(&big, 0, 2.0 * (CARD + CARD_GAP) + ROW).len(), 3);
        // Plenty of room: the done one gets its card too.
        assert_eq!(detailed(&ph, 1000.0), [true, true, true]);
        // Five active sessions in room for two: all stay detailed, the column scrolls.
        let ph = [NeedsYou, Working, Working, Working, Done];
        let h = 2.0 * (CARD + CARD_GAP);
        let big = detailed(&ph, h);
        assert_eq!(big, [true, true, true, true, false]);
        assert_eq!(rows_from(&big, 0, h).iter().map(|r| r.0).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(rows_from(&big, 3, h).iter().map(|r| r.0).collect::<Vec<_>>(), [3, 4]);
    }

    #[test]
    fn phases() {
        assert_eq!(Phase::of("busy"), Phase::Working);
        assert_eq!(Phase::of("shell"), Phase::Background);
        assert_eq!(Phase::of("waiting"), Phase::NeedsYou);
        assert_eq!(Phase::of("idle"), Phase::Done);
        assert_eq!(Phase::of("new"), Phase::Other);
    }

    #[test]
    fn transcript_reads_on_where_it_stopped() {
        use std::io::Write;
        let p = std::env::temp_dir().join(format!("luneo-transcript-{}.jsonl", std::process::id()));
        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo build"}}]}}"#;
        let done = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#;
        std::fs::write(&p, format!("{call}\n")).unwrap();
        let mut d = super::Detail::default();
        super::read_detail(&p, &mut d).unwrap();
        assert_eq!(d.activity.as_ref().map(|a| a.0.as_str()), Some("Bash"));
        // Half a line: not parsed yet.
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(&done.as_bytes()[..20]).unwrap();
        super::read_detail(&p, &mut d).unwrap();
        assert!(d.activity.is_some());
        f.write_all(&done.as_bytes()[20..]).unwrap();
        f.write_all(b"\n").unwrap();
        super::read_detail(&p, &mut d).unwrap();
        assert_eq!(d.activity, None);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn transcript_detail() {
        let lines = [
            r#"{"type":"assistant","gitBranch":"main","message":{"content":[{"type":"text","text":"Build is green."}],"usage":{"input_tokens":2,"cache_read_input_tokens":1000,"cache_creation_input_tokens":8}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Bash","input":{"command":"cargo test","description":"Run tests"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"mcp__luneo__screen","input":{"op":"capture"}}]}}"#,
        ];
        let d = parse_detail(lines.into_iter());
        assert_eq!(d.activity, Some(("luneo:screen".into(), "capture".into())));
        assert_eq!((d.last.as_str(), d.context, d.branch.as_str()), ("Build is green.", 1010, "main"));
    }

    #[test]
    fn reads_session_file() {
        let s = r#"{"pid":11132,"sessionId":"x","cwd":"/home/user/p","name":"p-7a","status":"waiting","statusUpdatedAt":5,"procStart":"159054","kind":"interactive","extra":[1]}"#;
        let f: File = serde_json::from_str(s).unwrap();
        assert_eq!((f.pid, f.status.as_str(), f.status_at, f.proc_start.as_str()), (11132, "waiting", 5, "159054"));
    }

    #[test]
    fn own_process_start() {
        let me = std::process::id() as i64;
        assert!(proc_start(me).is_some_and(|s| s.parse::<u64>().is_ok()));
        assert!(ppid(me).is_some_and(|p| p > 0));
    }
}

// ---------------------------------------------------------------------------------------------
// Claude Code's status line (B-096): luneo's command gets the subscription limits for the gauges.

fn claude_settings_path() -> std::path::PathBuf {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| home.join(".claude")).join("settings.json")
}

fn read_json(p: &std::path::Path) -> Result<Json, String> {
    match std::fs::read_to_string(p) {
        Ok(t) if t.trim().is_empty() => Ok(json!({})),
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

fn write_json(p: &std::path::Path, v: &Json) -> Result<(), String> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = p.with_extension("json.luneo-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v).unwrap_or_default() + "\n").map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, p).map_err(|e| e.to_string())
}

/// luneo's command is Claude Code's status line.
pub fn statusline_on() -> bool {
    read_json(&claude_settings_path()).ok().and_then(|v| v.pointer("/statusLine/command").and_then(Json::as_str).map(str::to_string)).is_some_and(|c| {
        c.ends_with(luneo_proto::claude::COMMAND_SUFFIX)
    })
}

/// Puts luneo's status line command into Claude Code's settings (the user's own one is kept and
/// still shown through luneo's), or takes it out again and gives the user's own one back.
pub fn set_statusline(on: bool, dry: bool) -> Result<String, String> {
    let path = claude_settings_path();
    let chain = luneo_proto::claude::chain_path();
    if on == statusline_on() {
        return Ok(format!("Claude Code status line already {}", if on { "luneo's" } else { "the user's" }));
    }
    let effect = if on { "Claude Code's status line now feeds luneo's gauges" } else { "Claude Code's status line given back" }.to_string();
    if dry {
        return Ok(effect);
    }
    let mut v = read_json(&path)?;
    let obj = v.as_object_mut().ok_or_else(|| format!("{}: not a JSON object", path.display()))?;
    if on {
        if let Some(prev) = obj.get("statusLine").cloned() {
            write_json(&chain, &json!({ "statusLine": prev }))?;
        } else {
            let _ = std::fs::remove_file(&chain);
        }
        let cmd = format!("{}{}", crate::binds::luneo_bin(), luneo_proto::claude::COMMAND_SUFFIX);
        obj.insert("statusLine".into(), json!({ "type": "command", "command": cmd }));
    } else {
        match read_json(&chain).ok().and_then(|c| c.get("statusLine").cloned()) {
            Some(prev) => {
                obj.insert("statusLine".into(), prev);
            }
            None => {
                obj.remove("statusLine");
            }
        }
        let _ = std::fs::remove_file(&chain);
        let _ = std::fs::remove_file(luneo_proto::claude::limits_path());
    }
    write_json(&path, &v)?;
    Ok(effect)
}

// ---------------------------------------------------------------------------------------------
// Claude Code's PermissionRequest hook (M14c) is gone since B-189 (luneo accompanies, it doesn't
// answer): luneod takes luneo's entry out of Claude Code's user settings once at start.

fn is_ours(h: &Json) -> bool {
    h["hooks"].as_array().is_some_and(|hs| {
        hs.iter().any(|x| x["command"].as_str().is_some_and(|c| c.ends_with(luneo_proto::claude::PERMISSION_SUFFIX)))
    })
}

/// Removes luneo's old PermissionRequest hook from Claude Code's user settings (other hooks stay).
pub fn drop_permission_hook() {
    let path = claude_settings_path();
    let Ok(mut v) = read_json(&path) else { return };
    let Some(arr) = v.pointer_mut("/hooks/PermissionRequest").and_then(Json::as_array_mut) else { return };
    let n = arr.len();
    arr.retain(|h| !is_ours(h));
    if arr.len() == n {
        return;
    }
    let empty = arr.is_empty();
    if let Some(hooks) = v.get_mut("hooks").and_then(Json::as_object_mut) {
        if empty {
            hooks.remove("PermissionRequest");
        }
        if hooks.is_empty()
            && let Some(o) = v.as_object_mut()
        {
            o.remove("hooks");
        }
    }
    match write_json(&path, &v) {
        Ok(()) => eprintln!("luneod: agents: removed luneo's old permission hook from Claude Code's settings"),
        Err(e) => eprintln!("luneod: agents: can't remove the old permission hook: {e}"),
    }
}
