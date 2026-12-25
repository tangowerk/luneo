//! Agent sessions: which coding agents run, what they do, and the way into their terminals. What they do is read by
//! luneo-lookout (apps/agents/service), which reports the finished list; here it meets the desktop: the terminal's window, the
//! test monitor, the dots in the frame, toasts. The agents luneo knows are named in apps/agents/app.toml.

use std::collections::HashMap;
use std::path::PathBuf;

use luneo_proto::Call;
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::items::{Item, Kind, Target, Urgency};
use crate::optional::Agent;
use crate::optional::link::{self, Service};

pub mod claude;
pub mod picture;
pub mod views;

pub use views::phase_of;

/// The app.
const ID: &str = "agents";

static LOOKOUT: Service = Service { id: ID, program: "luneo-lookout", up: connected, heard, lost };

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Working,
    #[serde(rename = "waiting")]
    NeedsYou,
    Done,
    /// Its turn is over but a background job it started still runs: ready for the next prompt like Done; the frame
    /// blinks its dot green (2026-12-20).
    Background,
    #[serde(other)]
    Other,
}

impl Phase {
    /// Its turn is over: done, or done with a background job running.
    pub fn ready(self) -> bool {
        matches!(self, Phase::Done | Phase::Background)
    }

    pub fn label(self) -> &'static str {
        match self {
            Phase::Working => "working",
            Phase::NeedsYou => "needs you",
            Phase::Done => "done",
            Phase::Background => "done, a job runs",
            Phase::Other => "ready",
        }
    }

    /// For the window.
    fn word(self) -> &'static str {
        match self {
            Phase::Working => "working",
            Phase::NeedsYou => "waiting",
            Phase::Done => "done",
            Phase::Background => "background",
            Phase::Other => "other",
        }
    }
}

/// An agent by its program, as luneo-lookout names it.
fn agent<'de, D: serde::Deserializer<'de>>(d: D) -> Result<&'static Agent, D::Error> {
    let s = String::deserialize(d)?;
    Agent::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("no agent {s:?}")))
}

#[derive(Clone, Debug, Deserialize)]
pub struct Session {
    #[serde(deserialize_with = "agent")]
    pub agent: &'static Agent,
    pub pid: i64,
    /// Its process in the user's terminal, when that is another one (0: `pid` itself).
    #[serde(default)]
    pub terminal: i64,
    /// Its own name ("luneo-70").
    pub name: String,
    /// Working directory, home as ~.
    pub dir: String,
    pub phase: Phase,
    /// Unix milliseconds of the last status change.
    pub since: u64,
    /// Unix milliseconds the session started (0: unknown).
    pub started: u64,
    /// Terminal window (address 0x…), if found.
    #[serde(skip)]
    pub window: Option<String>,
    /// The file that tells what was said.
    pub transcript: Option<PathBuf>,
    pub session_id: String,
    #[serde(flatten)]
    pub detail: Detail,
}

impl Session {
    /// The process below its terminal's window.
    pub fn in_terminal(&self) -> i64 {
        if self.terminal > 0 { self.terminal } else { self.pid }
    }
}

/// What a session does.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Detail {
    /// A tool call without its result yet: (tool, target), e.g. ("Bash", "cargo build").
    pub activity: Option<(String, String)>,
    /// The agent's last text, first lines.
    pub last: String,
    /// Tokens of the last model call (input + cache), i.e. the context in use, and where it is compacted (0: unknown).
    pub context: u64,
    pub limit: u64,
    pub branch: String,
    /// The model's name ("Opus 5.6"; empty: unknown).
    #[serde(default)]
    pub model: String,
}

/// Agent and model, as every place names a session's harness: "Claude Code · Opus 5.6".
pub fn harness(s: &Session) -> String {
    let (a, m) = (s.agent.label(), s.detail.model.as_str());
    if m.is_empty() { a.to_string() } else { format!("{a} · {m}") }
}

/// The session in window `addr` that needs the user most, as the list is sorted.
pub fn in_window<'a>(app: &'a App, addr: &str) -> Option<&'a Session> {
    app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr))
}

/// A session that ended.
#[derive(Clone, Debug, Deserialize)]
pub struct Ended {
    #[serde(deserialize_with = "agent")]
    pub agent: &'static Agent,
    pub name: String,
    pub dir: String,
    pub started: u64,
    /// Unix milliseconds.
    pub at: u64,
    pub last: String,
}

#[derive(Default)]
pub struct State {
    pub list: Vec<Session>,
    pub ended: Vec<Ended>,
    /// A list came since the connection is there: what changes from now on is news.
    told: bool,
    /// The panel is open; whether the service was told that somebody watches.
    panel: bool,
    look: bool,
    /// The subscription limits the agents report, as the service last read them (the window shows them).
    limits: Json,
    /// What the window heard last.
    said: String,
    /// Messages luneo typed into sessions (reply), newest last: desktop:agents tells whether
    /// they reached the transcript.
    pub sent: Vec<Sent>,
    /// What agents show the user (views.rs).
    pub views: views::Views,
}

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
/// Bytes read from the end of a transcript to find a sent message.
const TAIL: u64 = 1024 * 1024;

/// The app was switched on or off, or a setting changed.
pub fn sync(app: &mut App) {
    link::sync(app, &LOOKOUT);
    views::sync(app, crate::optional::is_on(ID));
    if !crate::optional::is_on(ID) {
        app.core.agents.ended.clear();
        take(app, Vec::new(), false);
    }
}

fn connected(app: &mut App) {
    (app.core.agents.told, app.core.agents.look) = (false, false);
    look(app);
}

/// The service ended. It is back in a moment with its list; if not, the old one is no longer true.
fn lost(app: &mut App) {
    app.core.agents.look = false;
    crate::capture::control::later(app, std::time::Duration::from_secs(5), |app| {
        if !link::up(app, &LOOKOUT) {
            take(app, Vec::new(), false);
        }
    });
}

fn heard(app: &mut App, v: &Json) {
    if v["ev"] != "sessions" {
        return;
    }
    fn read<T: serde::de::DeserializeOwned>(v: &Json) -> Vec<T> {
        let one = |x: &Json| T::deserialize(x).map_err(|e| eprintln!("luneod: agents: {e}")).ok();
        v.as_array().into_iter().flatten().filter_map(one).collect()
    }
    app.core.agents.ended = read(&v["ended"]);
    // It reads them only while somebody watches.
    if v["limits"].is_array() {
        app.core.agents.limits = v["limits"].clone();
    }
    let news = std::mem::replace(&mut app.core.agents.told, true);
    take(app, read(&v["list"]), news);
}

/// The panel opened or closed: while it shows, what the sessions do is read every second.
pub fn panel(app: &mut App, open: bool) {
    app.core.agents.panel = open;
    look(app);
}

/// The window came or went, or the panel did.
fn look(app: &mut App) {
    let want = app.core.agents.panel || crate::ipc::wants_only(app, ID);
    if want != app.core.agents.look && link::up(app, &LOOKOUT) {
        app.core.agents.look = want;
        link::send(app, &LOOKOUT, json!({ "cmd": "look", "on": want }));
    }
}

/// Somebody follows luneod's events, or stopped.
pub fn subs_changed(app: &mut App) {
    look(app);
    app.core.agents.said.clear();
    tell(app);
}

/// Forgets the ended sessions and what was typed into sessions; how many had ended.
pub fn forget(app: &mut App) -> usize {
    app.core.agents.sent.clear();
    if link::up(app, &LOOKOUT) {
        link::send(app, &LOOKOUT, json!({ "cmd": "forget" }));
    }
    let n = std::mem::take(&mut app.core.agents.ended).len();
    tell(app);
    n
}

/// Windows came or went: sessions find theirs, and an agent may have started in a new one.
pub fn windows_changed(app: &mut App) {
    if find_windows(app) {
        crate::appinfo::changed(app);
    }
    if link::up(app, &LOOKOUT) {
        link::send(app, &LOOKOUT, json!({ "cmd": "scan" }));
    }
    tell(app);
}

/// The sessions' terminals. True: one has another window now.
fn find_windows(app: &mut App) -> bool {
    // luneo-wm's windows (address 0x<id>) by pid.
    let windows: HashMap<i64, String> = app.core.wm.windows.iter().filter(|w| w.pid > 0).map(|w| (w.pid as i64, format!("0x{:x}", w.id))).collect();
    let mut any = false;
    for s in &mut app.core.agents.list {
        let w = window_of(s.in_terminal(), &windows);
        any |= w != s.window;
        s.window = w;
    }
    any
}

/// The list as it is now; `news`: changes of state are told.
fn take(app: &mut App, list: Vec<Session>, news: bool) {
    let held = app.ui.agent_sel.and_then(|i| app.core.agents.list.get(i)).map(|s| s.pid);
    let old = std::mem::replace(&mut app.core.agents.list, list);
    find_windows(app);
    // The keyboard stays on the session it was on: the list re-sorts.
    app.ui.agent_sel = held.and_then(|p| app.core.agents.list.iter().position(|s| s.pid == p));
    let mut items = false;
    for o in &old {
        if !app.core.agents.list.iter().any(|s| s.pid == o.pid) {
            items |= app.core.items.remove(&item_id(o.pid)).is_some();
        }
    }
    let list = app.core.agents.list.clone();
    for s in &list {
        let before = old.iter().find(|o| o.pid == s.pid).map(|o| o.phase);
        if before == Some(s.phase) {
            continue;
        }
        match s.phase {
            Phase::NeedsYou if news && crate::optional::flag(app, ID, "toast_waiting") => toast(app, s, "needs you"),
            Phase::Done | Phase::Background if news && before == Some(Phase::Working) && !views::tells(app, s.pid) && crate::optional::flag(app, ID, "toast_done") => toast(app, s, "is done"),
            // Working again: the old "needs you" / "done" is stale.
            Phase::Working => items |= app.core.items.remove(&item_id(s.pid)).is_some(),
            _ => {}
        }
    }
    if items {
        crate::status::items_changed(app);
    }
    shown_changed(app);
    views::turned(app);
}

/// What shows the sessions' states has news.
fn shown_changed(app: &mut App) {
    if crate::panel::is_open(app) {
        crate::panel::repaint(app);
    }
    tell(app);
    crate::appinfo::changed(app);
    crate::state::touch(app);
}

/// The `agents` event for the window, when it is news: only clients that asked for just this get it.
pub fn tell(app: &mut App) {
    if !crate::ipc::wants_only(app, ID) {
        return;
    }
    let v = view(app);
    let s = v.to_string();
    if s != app.core.agents.said {
        app.core.agents.said = s;
        crate::ipc::tell_only(app, ID, v);
    }
}

/// Everything the window shows.
fn view(app: &App) -> Json {
    let sessions: Vec<Json> = app
        .core
        .agents
        .list
        .iter()
        .map(|s| {
            let d = &s.detail;
            json!({
                "agent": s.agent.command(), "label": s.agent.label(), "pid": s.pid, "project": project_of(s), "topic": topic(app, s), "dir": s.dir,
                "phase": phase_of(app, s).word(), "view": views::brief(app, s.pid), "since": s.since, "started": s.started, "terminal": s.window.is_some(), "monitor": monitor(app, s),
                "activity": d.activity, "last": d.last, "context": d.context, "limit": d.limit, "branch": d.branch, "model": d.model,
            })
        })
        .collect();
    let day = crate::toasts::day_start_ms();
    // An agent that restarted itself in the same folder (agy after "trust this folder?") is one
    // session, not an ended one and a new one (Take 10 #94).
    let replaced = |e: &Ended| app.core.agents.list.iter().any(|s| s.agent == e.agent && s.dir == e.dir && s.started + 60_000 >= e.at && s.started <= e.at + 60_000);
    let ended: Vec<Json> = app
        .core
        .agents
        .ended
        .iter()
        .rev()
        .filter(|e| e.at >= day && !replaced(e))
        .map(|e| json!({ "label": e.agent.label(), "project": project(&e.dir), "dir": e.dir, "started": e.started, "at": e.at, "last": e.last }))
        .collect();
    let agents: Vec<Json> = Agent::all().filter(|a| a.program().is_some()).map(|a| json!({ "agent": a.command(), "label": a.label() })).collect();
    let folders: Vec<String> = project_dirs(app).iter().map(|d| crate::folders::tilde(d)).collect();
    json!({ "sessions": sessions, "ended": ended, "agents": agents, "folders": folders, "limits": app.core.agents.limits.as_array().cloned().unwrap_or_default() })
}

/// Whether `text` shows up in the tail of a transcript (as a user message, queued or taken).
fn in_transcript(p: &std::path::Path, text: &str) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(p) else { return false };
    let len = f.metadata().map_or(0, |m| m.len());
    let from = len.saturating_sub(TAIL);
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

/// The session's project: its folder's last part (`~/projects/luneo` → `luneo`).
pub fn project_of(s: &Session) -> &str {
    project(&s.dir)
}

/// Opens the user's terminal in `dir` running `agent` (B-189: luneo starts it, then only watches).
pub fn new_session(app: &mut App, agent: &Agent, dir: &std::path::Path, dry: bool) -> Result<String, String> {
    let prog = agent.program().ok_or_else(|| format!("{} isn't installed", agent.label()))?;
    if !dir.is_dir() {
        return Err(format!("no folder {}", crate::folders::tilde(dir)));
    }
    let effect = format!("new {} session in {}", agent.label(), crate::folders::tilde(dir));
    if dry {
        return Ok(format!("would open a {effect}"));
    }
    let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let term = crate::spawn::terminal_cmd(&format!("xdg-terminal-exec {}", q(&prog.to_string_lossy())));
    crate::ui::exec(app, &format!("cd {} && exec {term}", q(&dir.to_string_lossy())))?;
    Ok(format!("opened a {effect}"))
}

/// Folders a new session can start in: the projects under the setting `project_root`, most recently
/// changed first, the focused app's folder (if any) first of all.
pub fn project_dirs(app: &App) -> Vec<PathBuf> {
    let root = crate::folders::expand(&crate::optional::text(app, ID, "project_root").unwrap_or_default());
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

/// The coding agent running below `pid` (a terminal), by program name; a breadth-first walk of
/// its child processes, a few levels and processes deep.
pub fn in_terminal(pid: i64) -> Option<&'static Agent> {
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
            if let Some(a) = Agent::all().find(|a| comm.trim() == a.command() || exe_name == a.command()) {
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
    app.core.agents.list.iter().find(|s| s.pid == pid).cloned().ok_or_else(|| format!("no agent session {pid}"))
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
    sent.push(Sent { pid, text: text.trim().to_string(), at: crate::journal::now_ms(), phase: s.phase });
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
    let proj = project_of(s);
    let t = subject(&w.title, proj);
    let plain = t.is_empty()
        || t.eq_ignore_ascii_case(s.agent.command())
        || t.eq_ignore_ascii_case(s.agent.label())
        || t == proj
        || t.starts_with('~')
        || t.starts_with('/');
    (!plain).then(|| t.to_string())
}

/// A terminal title without what agents put around the topic: Claude Code's star, "OC | …" (opencode), "π - … - folder".
fn subject<'a>(title: &'a str, project: &str) -> &'a str {
    let t = title.trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
    let t = t.strip_prefix("OC | ").or_else(|| t.strip_prefix("π - ")).unwrap_or(t);
    t.strip_suffix(project).and_then(|r| r.strip_suffix(" - ")).unwrap_or(t).trim()
}

/// Opens the mirror of the session's test monitor: a luneo app of its own (watch, take over).
pub fn mirror(app: &mut App, pid: i64) {
    let Some(mon) = app.core.agents.list.iter().find(|s| s.pid == pid).and_then(|s| monitor(app, s)) else {
        crate::search::set_note(app, "this session has no test monitor", true);
        return;
    };
    crate::panel::close(app);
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
        title: format!("{} {what}", project_of(s)),
        body: match (&s.detail.activity, s.phase) {
            (Some((tool, target)), Phase::NeedsYou) => format!("{} · asks: {tool} {}", harness(s), first_lines(target, 80)),
            _ => format!("{} · {}", harness(s), s.dir),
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
    sound(app);
}

/// The sound of these toasts, as the user wants it.
fn sound(app: &mut App) {
    if crate::optional::flag(app, ID, "sound")
        && app.core.config.notify.sound
        && !crate::games::quiet(app)
        && let Some(p) = crate::notify::bundled("notify")
    {
        crate::notify::play_file(app, &p);
    }
}

/// What a click on a waiting session leads to: what it shows, else its terminal.
pub fn attend(app: &mut App, pid: i64) {
    let Some(id) = views::open_of(app, pid).map(|v| v.id) else { return jump(app, pid) };
    if let Err(e) = views::open(app, id, false) {
        crate::search::set_note(app, &e, true);
    }
}

/// Jumps to the session's terminal and closes the panel.
pub fn jump(app: &mut App, pid: i64) {
    find_windows(app);
    let Some(w) = app.core.agents.list.iter().find(|s| s.pid == pid).and_then(|s| s.window.clone()) else {
        crate::search::set_note(app, "no window found for this session", true);
        return;
    };
    // Focusing needs the keyboard back from the panel first; window.focus flies there.
    let call = Call { name: "window.focus".into(), params: json!({ "address": w }) };
    crate::panel::close_then(app, call);
}

/// Messages luneo typed into session `s` while it was working, in the same turn (its state
/// hasn't changed since) and at most 10 minutes ago: Claude Code still holds them.
fn queued(app: &App, s: &Session) -> usize {
    if s.phase != Phase::Working {
        return 0;
    }
    let now = crate::journal::now_ms();
    app.core.agents.sent.iter().filter(|m| m.pid == s.pid && m.phase == Phase::Working && m.at >= s.since && now.saturating_sub(m.at) < 600_000).count()
}

/// For desktop:agents (the search AI and MCP): the coding-agent sessions with their window,
/// and what agents did on this desktop lately (their tool calls, their undoable changes).
pub fn report(app: &App, limit: usize) -> Json {
    let now = crate::journal::now_ms();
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
                "agent": s.agent.command(), "pid": s.pid, "name": s.name, "dir": s.dir, "state": phase_of(app, s).label(), "state_since_s": secs(s.since),
                "window": s.window, "workspace": win.map(|c| crate::wintypes::place_name(app, c)),
                "doing": s.detail.activity.as_ref().map(|(t, x)| format!("{t} {x}")),
                "asks": (s.phase == Phase::NeedsYou).then(|| s.detail.activity.as_ref().map(|(t, x)| format!("{t} {x}"))).flatten(),
                "test_monitor": monitor(app, s),
                "model": s.detail.model, "last_text": s.detail.last, "branch": s.detail.branch,
                "sent_by_luneo": sent,
                "queued_shown_on_panel": queued(app, s),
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
        "service": link::up(app, &LOOKOUT),
        "watched": app.core.agents.look,
        "views": views::state(app),
        "sessions": app.core.agents.list.iter().map(|s| json!({
            "agent": s.agent.command(), "pid": s.pid, "name": s.name, "dir": s.dir, "phase": phase_of(app, s).label(), "since": s.since, "window": s.window,
            "test_monitor": monitor(app, s),
            "activity": s.detail.activity, "last": s.detail.last, "context": s.detail.context, "limit": s.detail.limit, "branch": s.detail.branch, "model": s.detail.model,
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
    fn topics() {
        for (title, topic) in [("✳ Moon phases", "Moon phases"), ("OC | Moon phases", "Moon phases"), ("π - Moon phases - moon", "Moon phases"), ("π - moon", "moon"), ("moon", "moon")] {
            assert_eq!(subject(title, "moon"), topic, "{title}");
        }
    }

    #[test]
    fn reads_what_the_service_says() {
        let v = json!({
            "agent": "claude", "pid": 7, "name": "p-1", "dir": "~/p", "phase": "waiting", "since": 5, "started": 1, "transcript": null, "session_id": "x",
            "activity": ["Bash", "ls"], "last": "", "context": 1000, "limit": 200000, "branch": "main", "model": "Opus 5.6",
        });
        let s = Session::deserialize(&v).unwrap();
        assert_eq!((s.agent.label(), s.phase, s.detail.context, s.window.as_deref()), ("Claude Code", Phase::NeedsYou, 1000, None));
        assert_eq!(s.detail.activity, Some(("Bash".into(), "ls".into())));
        assert_eq!(harness(&s), "Claude Code · Opus 5.6");
        let odd = |k: &str, x: &str| {
            let mut v = v.clone();
            v[k] = json!(x);
            Session::deserialize(&v)
        };
        assert_eq!(odd("phase", "dreaming").unwrap().phase, Phase::Other);
        assert!(odd("agent", "sh").is_err());
    }
}
