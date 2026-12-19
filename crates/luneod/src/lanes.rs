//! Agent lanes (B-196, SPEC 2026-12-19): a lane is one agent session luneo started for the user
//! from the palette ("agent <task>"). Claude Code runs headless (`claude -p`, stream-json in and
//! out) in the lane's folder with the user's own Claude Code setup; luneo's MCP server joins with
//! scope testmonitor (starting the lane from the palette was the user's permission for that).
//! Its permission questions wait on the lane's card; luneo's own tools are decided in luneod.
//!
//! Where a lane works: a project (a direct subfolder of `[agents] project_root`, named in the
//! task or bound to the focused workspace), a new project (`new project <name>`: folder + git
//! init) or a task folder `<tasks_root>/<date>-<words>`. One writing lane per folder: a second
//! task for the same folder waits in the queue until the first has finished.
//!
//! The process gets the task on stdin, stdin closes after its result (the process ends); a later
//! message resumes the Claude Code session (`--resume`). Lanes are kept in
//! `$XDG_STATE_HOME/luneo/lanes.json`: a luneod restart ends their processes, they come back as
//! paused and can be resumed.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use luneo_render::{Canvas, Rgba};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::items::{Item, Kind, Urgency};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

pub mod question;
pub mod review;
pub mod thumb;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Waits for another lane in the same folder.
    Queued,
    Working,
    /// A permission question waits on the card.
    NeedsYou,
    /// Its turn ended with a result.
    Done,
    /// Ended without a result (error, crash).
    Failed,
    /// Stopped by the user or by a luneod restart; can be resumed.
    Interrupted,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Phase::Queued => "queued",
            Phase::Working => "working",
            Phase::NeedsYou => "needs you",
            Phase::Done => "done",
            Phase::Failed => "failed",
            Phase::Interrupted => "paused",
        }
    }

    /// Holds its folder: a new task for it waits.
    fn writing(self) -> bool {
        matches!(self, Phase::Working | Phase::NeedsYou)
    }
}

/// What a lane's folder is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaceKind {
    Project,
    /// Made when the lane starts: folder + `git init`.
    NewProject,
    /// `<tasks_root>/<date>-<words>`, made when the lane starts.
    Task,
}

/// A place a task can run in (the palette offers several, the first is the default).
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub dir: PathBuf,
    pub kind: PlaceKind,
    /// Why it is offered ("named in the task", "focused workspace" …).
    pub why: &'static str,
    /// The task says where (`aufgabe:`, `<project>:`, `new project <name>`): Enter starts at once;
    /// otherwise the palette asks first (KC 2026-12-19: "im Zweifelsfall nachfragen").
    pub sure: bool,
}

impl Place {
    /// The lane's short name: the project folder, or `tasks/<folder>`.
    pub fn name(&self) -> String {
        let last = self.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match self.kind {
            // `tasks/2026-12-19-weather-widget` → `tasks/weather-widget` (the date is in the folder).
            PlaceKind::Task => {
                let b = last.as_bytes();
                let dated = b.len() > 11 && b[..10].iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() }) && b[10] == b'-';
                format!("tasks/{}", if dated { &last[11..] } else { &last })
            }
            _ => last,
        }
    }
}

/// A permission question of the lane's Claude Code (a `can_use_tool` control request).
#[derive(Clone, Debug)]
pub struct Ask {
    request_id: String,
    input: Json,
    /// Claude Code's tool name (`Bash`, `mcp__x__y`) and its rule proposals for "don't ask again".
    raw_tool: String,
    suggestions: Json,
    pub tool: String,
    pub target: String,
    /// What exactly would run (Bash: the command).
    pub exact: String,
    /// AskUserQuestion (step 3): its questions, the answers so far, the options picked on the
    /// current multi-select one. Empty for a permission question.
    pub questions: Vec<question::Question>,
    pub answers: Vec<Json>,
    pub picked: Vec<usize>,
}

struct Run {
    child: Child,
    stdin: Option<ChildStdin>,
    token: Option<RegistrationToken>,
    proc: Option<crate::procid::Proc>,
    /// Bumped per process: messages of an ended one are ignored.
    seq: u64,
    /// The turn ended with a result.
    result: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Lane {
    pub id: u64,
    pub task: String,
    pub dir: PathBuf,
    pub kind: PlaceKind,
    pub phase: Phase,
    /// Unix ms: created, last phase change.
    pub created: u64,
    pub since: u64,
    /// Claude Code's session (for --resume).
    #[serde(default)]
    pub session_id: String,
    /// Tokens (input incl. cache, output) and cost (USD, as Claude Code reports it) of all turns.
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub cost: f64,
    /// What it does now: (tool, target).
    #[serde(skip)]
    pub activity: Option<(String, String)>,
    /// Its last text (the answer once done).
    #[serde(default)]
    pub last: String,
    #[serde(default)]
    pub error: String,
    #[serde(skip)]
    pub ask: Option<Ask>,
    /// Allowed with Always on this lane (B-196, KC: only this lane): Claude Code rules
    /// (`Bash(git commit:*)`), passed again with --allowedTools when the session continues.
    #[serde(default)]
    pub always: Vec<String>,
    /// Always on an edit: Claude Code's acceptEdits mode for this lane.
    #[serde(default)]
    pub accept_edits: bool,
    /// luneo MCP connections of its process (they hold its test monitor).
    #[serde(skip)]
    pub clients: Vec<u64>,
    /// HEAD of its folder's repository at the first start ("" none): the review's base.
    #[serde(default)]
    pub base: String,
    /// What it changed, worked out when it is done (step 3).
    #[serde(skip)]
    pub review: Option<review::Review>,
    #[serde(skip)]
    run: Option<Run>,
}

/// The lane's name for `@name` replies: its folder's name (`weather-widget` of `tasks/weather-widget`).
pub fn short_name(l: &Lane) -> String {
    let n = l.name();
    n.rsplit('/').next().unwrap_or(&n).to_string()
}

impl Lane {
    pub fn name(&self) -> String {
        Place { dir: self.dir.clone(), kind: self.kind, why: "", sure: true }.name()
    }

    pub fn pid(&self) -> Option<u32> {
        self.run.as_ref().map(|r| r.child.id())
    }
}

#[derive(Default)]
pub struct State {
    pub list: Vec<Lane>,
    next: u64,
    seq: u64,
    loaded: bool,
    /// Close was clicked once on a lane with a result: a second click within [`ARM`] removes it.
    armed: Option<(u64, std::time::Instant)>,
    /// Live pictures of the lanes' test monitors (step 2).
    pub thumbs: thumb::State,
}

/// How long a first Close click waits for the second.
const ARM: std::time::Duration = std::time::Duration::from_secs(4);

/// What a lane's Claude Code is told besides the user's own setup.
const PROMPT: &str = "You run in an agent lane of luneo, the user's Linux desktop, started from its command palette. \
Nobody watches a terminal: the user sees your current step, your permission questions and your final answer on the \
lane's card in luneo's panel. For anything with a graphical interface use the luneo tools on a test monitor of your \
own (test_monitor create, then start programs there with app:exec workspace=<its name>); you have access to your test \
monitor only, access:request asks the user for more. Don't wait for answers in the middle of the work: decide \
sensibly and say what you decided. End with a short summary of what you changed and where.";

fn now_ms() -> u64 {
    crate::journal::now_ms()
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// `[agents] project_root` / `tasks_root` as paths.
pub fn roots(app: &App) -> (PathBuf, PathBuf) {
    let c = &app.core.config.agents;
    (crate::wsdir::expand(&c.project_root), crate::wsdir::expand(&c.tasks_root))
}

/// Today's date, local time: "2026-12-19".
fn today() -> String {
    // SAFETY: localtime_r writes into the tm we own.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
}

/// A folder name from words: lower case letters, digits and dashes (umlauts folded).
pub fn slug(s: &str, words: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    for w in s.split(|c: char| !c.is_alphanumeric() && c != '-') {
        let w: String = w
            .chars()
            .flat_map(|c| match c {
                'ä' | 'Ä' => vec!['a', 'e'],
                'ö' | 'Ö' => vec!['o', 'e'],
                'ü' | 'Ü' => vec!['u', 'e'],
                'ß' => vec!['s', 's'],
                c if c.is_ascii_alphanumeric() || c == '-' => vec![c.to_ascii_lowercase()],
                _ => vec![],
            })
            .collect();
        let w = w.trim_matches('-');
        if w.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(w);
        n += 1;
        if n == words {
            break;
        }
    }
    if out.is_empty() { "task".into() } else { out }
}

/// The name after "new project" / "neues Projekt" in a task, if any.
fn new_project_name(task: &str) -> Option<String> {
    let lower = task.to_lowercase();
    let at = ["new project", "neues projekt", "neuen projekt", "neues repo", "new repo"].iter().find_map(|k| lower.find(k).map(|i| i + k.len()))?;
    let rest = &task[at..];
    let word = rest.split_whitespace().next()?.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
    let s = slug(word, 1);
    (!word.is_empty() && s != "task").then_some(s)
}

/// `aufgabe: …` / `task: …`: the text after it (the task wants a task folder, no project).
fn task_prefix(task: &str) -> Option<&str> {
    let (head, rest) = task.split_once(':')?;
    matches!(head.trim().to_lowercase().as_str(), "aufgabe" | "task").then(|| rest.trim()).filter(|r| !r.is_empty())
}

/// The project a task starts with (`luneo-beam: …`), if `head` is one.
fn prefix_project<'a>(task: &str, projects: &'a [String]) -> Option<&'a String> {
    let (head, rest) = task.split_once(':')?;
    let head = head.trim();
    if head.is_empty() || head.contains(char::is_whitespace) || rest.trim().is_empty() {
        return None;
    }
    projects.iter().find(|p| p.eq_ignore_ascii_case(head))
}

/// A dictated agent request as the palette's `agent …` query, if `text` starts with "Agent",
/// "Agent-Auftrag", "Agentauftrag" … (speech has no `agent ` prefix and no colons). A first word
/// "Aufgabe"/"task" or a project name followed by `.`, `,` or `:` becomes `aufgabe:` / `<project>:`.
pub fn from_speech(text: &str, projects: &[String]) -> Option<String> {
    let t = text.trim();
    let lower = t.to_lowercase();
    let heads = ["agentenauftrag", "agent-auftrag", "agentauftrag", "agent auftrag", "agent task", "agent"];
    let head = heads.iter().find(|h| lower.starts_with(*h))?;
    let rest = &t[head.len()..];
    // "Agenten…" or "Agentur" is no request.
    if rest.chars().next().is_some_and(char::is_alphanumeric) {
        return None;
    }
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | ':' | ';' | '-'));
    if rest.is_empty() {
        return None;
    }
    let (first, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let word = first.trim_end_matches(['.', ',', ':', ';']);
    let marked = word.len() < first.len();
    let where_ = if !marked || after.trim().is_empty() {
        None
    } else if matches!(word.to_lowercase().as_str(), "aufgabe" | "task") {
        Some("aufgabe".to_string())
    } else {
        projects.iter().find(|p| p.eq_ignore_ascii_case(word)).cloned()
    };
    Some(match where_ {
        Some(w) => format!("agent {w}: {}", after.trim()),
        None => format!("agent {rest}"),
    })
}

/// The project folders under the configured root (palette, dictation).
pub fn project_names(app: &App) -> Vec<String> {
    projects(&roots(app).0)
}

/// The places a task can run in, the default first. Sure (Enter starts): `aufgabe:`/`task:` (a task
/// folder), `<project>:` and `new project <name>`. A guess (the palette asks): a project named
/// somewhere in the task (the longest name first), the project of the focused folder (`bound`,
/// only under `root`), else a task folder. A new project is always offered last.
pub fn places(task: &str, root: &Path, tasks: &Path, projects: &[String], bound: Option<&Path>, date: &str) -> Vec<Place> {
    let mut out: Vec<Place> = Vec::new();
    let push = |out: &mut Vec<Place>, p: Place| {
        if !out.iter().any(|o| o.dir == p.dir) {
            out.push(p);
        }
    };
    let task_dir = |t: &str| tasks.join(format!("{date}-{}", slug(t, 4)));
    if let Some(rest) = task_prefix(task) {
        push(&mut out, Place { dir: task_dir(rest), kind: PlaceKind::Task, why: "aufgabe: in the task", sure: true });
    }
    if let Some(p) = prefix_project(task, projects) {
        push(&mut out, Place { dir: root.join(p), kind: PlaceKind::Project, why: "project named first", sure: true });
    }
    if let Some(name) = new_project_name(task) {
        let dir = root.join(&name);
        let kind = if projects.contains(&name) { PlaceKind::Project } else { PlaceKind::NewProject };
        push(&mut out, Place { dir, kind, why: "new project in the task", sure: true });
    }
    // Projects named somewhere in the task: whole words, case ignored, the longest first.
    let words: Vec<String> = task
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '.')
        .map(|w| w.trim_matches('.').to_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    let mut named: Vec<&String> = projects.iter().filter(|p| words.iter().any(|w| *w == p.to_lowercase())).collect();
    named.sort_by_key(|p| std::cmp::Reverse(p.len()));
    for p in named {
        push(&mut out, Place { dir: root.join(p), kind: PlaceKind::Project, why: "named in the task", sure: false });
    }
    // The focused folder's project: only below the project root (its direct subfolder).
    if let Some(b) = bound.and_then(|b| b.strip_prefix(root).ok()).and_then(|r| r.components().next())
        && let Some(name) = b.as_os_str().to_str().filter(|n| projects.iter().any(|p| p == n))
    {
        push(&mut out, Place { dir: root.join(name), kind: PlaceKind::Project, why: "focused window's project", sure: false });
    }
    push(&mut out, Place { dir: task_dir(task), kind: PlaceKind::Task, why: "a task, no project", sure: false });
    if !out.iter().any(|p| p.kind == PlaceKind::NewProject) {
        push(&mut out, Place { dir: root.join(slug(task, 3)), kind: PlaceKind::NewProject, why: "a new project", sure: false });
    }
    // Only the first place can be sure.
    for p in out.iter_mut().skip(1) {
        p.sure = false;
    }
    out
}

/// The task without what only says where it runs: `aufgabe:` / `task:`, or `<project>:` of `dir`.
pub fn clean_task<'a>(task: &'a str, dir: &Path) -> &'a str {
    strip_project(task_prefix(task).unwrap_or(task), dir)
}

/// The project folders under the root (not hidden), sorted.
fn projects(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| !n.starts_with('.'))
        .collect();
    v.sort();
    v
}

/// The project folder of the focused app.
fn focused_folder(app: &App) -> Option<PathBuf> {
    let f = crate::appinfo::focused_dir(app)?;
    crate::wsdir::is_dir(&f).then(|| crate::wsdir::expand(&f)).filter(|p| Some(p.as_path()) != home().as_deref())
}

/// The places for a task on this desktop (palette).
pub fn places_for(app: &App, task: &str) -> Vec<Place> {
    let (root, tasks) = roots(app);
    places(task, &root, &tasks, &projects(&root), focused_folder(app).as_deref(), &today())
}

/// "lanetest: do x" names the project only to place the lane in `dir`: the task is "do x".
pub fn strip_project<'a>(task: &'a str, dir: &Path) -> &'a str {
    match task.split_once(':') {
        Some((head, rest))
            if !rest.trim().is_empty()
                && !head.contains(char::is_whitespace)
                && dir.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(head.trim())) =>
        {
            rest.trim()
        }
        _ => task,
    }
}

/// Lanes counted against `[agents] max_test_monitors`.
pub fn max(app: &App) -> usize {
    app.core.config.agents.max_test_monitors.clamp(1, 16) as usize
}

/// The lane that holds `dir` (works in it), if any.
pub fn holder<'a>(app: &'a App, dir: &Path) -> Option<&'a Lane> {
    app.core.lanes.list.iter().find(|l| l.dir == dir && l.phase.writing())
}

fn state_path() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("luneo/lanes.json")
}

/// Reads the kept lanes once (luneod start): running ones were ended by the restart.
pub fn load(app: &mut App) {
    if app.core.lanes.loaded {
        return;
    }
    app.core.lanes.loaded = true;
    let Ok(t) = std::fs::read_to_string(state_path()) else { return };
    let Ok(mut list) = serde_json::from_str::<Vec<Lane>>(&t) else { return };
    for l in &mut list {
        if l.phase.writing() {
            l.phase = Phase::Interrupted;
        }
    }
    app.core.lanes.next = list.iter().map(|l| l.id).max().unwrap_or(0);
    app.core.lanes.list = list;
    let done: Vec<u64> = app.core.lanes.list.iter().filter(|l| l.phase == Phase::Done).map(|l| l.id).collect();
    for id in done {
        review::request(app, id);
    }
    pump(app);
}

fn save(app: &App) {
    let p = state_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let Ok(t) = serde_json::to_string_pretty(&app.core.lanes.list) else { return };
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, t).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// Something shown changed: save, repaint the panel, tell state subscribers.
fn changed(app: &mut App) {
    save(app);
    thumb::sync(app);
    crate::frame::touch(app);
    if crate::card::is_open(app) {
        crate::card::refresh(app);
    }
    crate::state::touch(app);
}

fn lane_mut(app: &mut App, id: u64) -> Option<&mut Lane> {
    app.core.lanes.list.iter_mut().find(|l| l.id == id)
}

/// Starts a lane for `task` in `dir` (None: the default place). Returns what happened.
pub fn start(app: &mut App, task: &str, dir: Option<PathBuf>, kind: Option<PlaceKind>, dry: bool) -> Result<String, String> {
    load(app);
    let task = task.trim();
    if task.is_empty() {
        return Err("the task is empty".into());
    }
    let task = match &dir {
        Some(d) => clean_task(task, d),
        None => task_prefix(task).unwrap_or(task),
    };
    let place = match dir {
        Some(d) => {
            let d = if d.is_absolute() { d } else { crate::wsdir::expand(&d.to_string_lossy()) };
            let kind = kind.unwrap_or(if d.is_dir() { PlaceKind::Project } else { PlaceKind::NewProject });
            Place { dir: d, kind, why: "", sure: true }
        }
        None => places_for(app, task).into_iter().next().ok_or("no place for the task")?,
    };
    if place.dir.parent().is_none() || Some(&place.dir) == home().as_ref() {
        return Err(format!("not a folder for a lane: {}", place.dir.display()));
    }
    if app.core.lanes.list.len() >= max(app) {
        return Err(format!("{} lanes are open (at most {}): close a finished one first", app.core.lanes.list.len(), max(app)));
    }
    let name = place.name();
    let waits = holder(app, &place.dir).map(|l| l.name());
    let effect = match &waits {
        Some(w) => format!("agent lane {name} queued behind the running lane in {w}"),
        None => format!("agent lane started in {name}"),
    };
    if dry {
        return Ok(format!("would: {effect}"));
    }
    app.core.lanes.next += 1;
    let id = app.core.lanes.next;
    let now = now_ms();
    app.core.lanes.list.push(Lane {
        id,
        task: task.to_string(),
        dir: place.dir,
        kind: place.kind,
        phase: Phase::Queued,
        created: now,
        since: now,
        session_id: String::new(),
        tokens: 0,
        cost: 0.0,
        activity: None,
        last: String::new(),
        error: String::new(),
        ask: None,
        always: Vec::new(),
        accept_edits: false,
        clients: Vec::new(),
        base: String::new(),
        review: None,
        run: None,
    });
    eprintln!("luneod: lane {id}: {effect}");
    pump(app);
    changed(app);
    match app.core.lanes.list.iter().find(|l| l.id == id) {
        Some(l) if l.phase == Phase::Failed => Err(format!("agent lane {name}: {}", l.error)),
        _ => Ok(effect),
    }
}

/// Starts the queued lanes whose folder is free (oldest first).
fn pump(app: &mut App) {
    let ids: Vec<u64> = app.core.lanes.list.iter().filter(|l| l.phase == Phase::Queued).map(|l| l.id).collect();
    for id in ids {
        let Some(dir) = app.core.lanes.list.iter().find(|l| l.id == id).map(|l| l.dir.clone()) else { continue };
        if holder(app, &dir).is_some() {
            continue;
        }
        let first = app.core.lanes.list.iter().find(|l| l.id == id).map(|l| l.task.clone()).unwrap_or_default();
        if let Err(e) = launch(app, id, None, &first)
            && let Some(l) = lane_mut(app, id)
        {
            l.phase = Phase::Failed;
            l.error = e;
            l.since = now_ms();
        }
    }
}

/// Makes the folder of a new project or task.
fn prepare(dir: &Path, kind: PlaceKind) -> Result<(), String> {
    if dir.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    if kind == PlaceKind::NewProject {
        let ok = crate::spawn::command("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("luneod: lanes: git init failed in {}", dir.display());
        }
    }
    Ok(())
}

/// The Claude Code program (`LUNEO_LANE_CLAUDE` for tests with a fake).
fn claude_bin() -> PathBuf {
    match std::env::var_os("LUNEO_LANE_CLAUDE").filter(|v| !v.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => crate::ai::claude::find_command("claude"),
    }
}

/// Starts the lane's process and sends `msg`; `resume`: Claude Code's session to continue.
fn launch(app: &mut App, id: u64, resume: Option<String>, msg: &str) -> Result<(), String> {
    let (dir, kind, always, accept_edits) = {
        let l = app.core.lanes.list.iter().find(|l| l.id == id).ok_or("no such lane")?;
        (l.dir.clone(), l.kind, l.always.clone(), l.accept_edits)
    };
    prepare(&dir, kind)?;
    if resume.is_none()
        && let Some(l) = lane_mut(app, id)
        && l.base.is_empty()
    {
        l.base = review::base(&dir);
    }
    let mcp = json!({ "mcpServers": { "luneo": {
        "type": "stdio",
        "command": crate::ai::claude::luneo_bin(),
        "args": ["mcp", "--scope", "testmonitor"],
    }}});
    let mut cmd = crate::spawn::command(claude_bin());
    cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
        .args(["--mcp-config", &mcp.to_string()])
        .args(["--permission-mode", if accept_edits { "acceptEdits" } else { "default" }, "--permission-prompt-tool", "stdio"])
        .args(["--append-system-prompt", PROMPT]);
    if let Some(r) = &resume {
        cmd.args(["--resume", r]);
    }
    // What the user allowed with Always in this lane (last: --allowedTools takes every argument after it).
    if !always.is_empty() {
        cmd.arg("--allowedTools").args(&always);
    }
    cmd.current_dir(&dir);
    // A luneod started from inside a Claude Code session must not look like a nested one.
    cmd.env_remove("CLAUDECODE").env_remove("CLAUDE_CODE_ENTRYPOINT");
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("can't start Claude Code ({}): {e}", cmd.get_program().display()))?;
    let mut stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    // SAFETY: fcntl on a pipe fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK);
    }
    let line = json!({ "type": "user", "message": { "role": "user", "content": msg } });
    if let Err(e) = writeln!(stdin, "{line}").and_then(|_| stdin.flush()) {
        // SAFETY: kill(2) on the child's own process group.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGTERM) };
        let _ = crate::spawn::watch(app, child, None);
        return Err(format!("Claude Code: {e}"));
    }
    app.core.lanes.seq += 1;
    let seq = app.core.lanes.seq;
    let mut buf: Vec<u8> = Vec::new();
    let token = app
        .handle()
        .insert_source(Generic::new(stdout, Interest::READ, Mode::Level), move |_, out: &mut calloop::generic::NoIoDrop<ChildStdout>, app: &mut App| {
            // SAFETY: reading does not drop the fd.
            let out = unsafe { out.get_mut() };
            Ok(readable(app, id, seq, out, &mut buf))
        })
        .map_err(|e| e.to_string())?;
    let proc = crate::procid::Proc::of(child.id() as i32);
    let l = lane_mut(app, id).ok_or("no such lane")?;
    l.run = Some(Run { child, stdin: Some(stdin), token: Some(token), proc, seq, result: false });
    l.phase = Phase::Working;
    l.since = now_ms();
    l.activity = None;
    l.error.clear();
    l.review = None;
    Ok(())
}

fn readable(app: &mut App, id: u64, seq: u64, out: &mut ChildStdout, buf: &mut Vec<u8>) -> PostAction {
    let mut chunk = [0u8; 16384];
    let mut eof = false;
    loop {
        match out.read(&mut chunk) {
            Ok(0) => {
                eof = true;
                break;
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                eof = true;
                break;
            }
        }
    }
    while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=nl).collect();
        if let Ok(v) = serde_json::from_slice::<Json>(&line[..nl]) {
            message(app, id, seq, v);
        }
    }
    if eof {
        ended(app, id, seq);
        return PostAction::Remove;
    }
    PostAction::Continue
}

/// The lane `id` while its process is run `seq`.
fn live(app: &mut App, id: u64, seq: u64) -> Option<&mut Lane> {
    lane_mut(app, id).filter(|l| l.run.as_ref().is_some_and(|r| r.seq == seq))
}

fn control_reply(l: &mut Lane, request_id: &str, response: Json) {
    let line = json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request_id, "response": response } });
    if let Some(stdin) = l.run.as_mut().and_then(|r| r.stdin.as_mut())
        && let Err(e) = writeln!(stdin, "{line}").and_then(|_| stdin.flush())
    {
        eprintln!("luneod: lanes: {e}");
    }
}

fn message(app: &mut App, id: u64, seq: u64, v: Json) {
    if std::env::var_os("LUNEO_AI_DEBUG").is_some() {
        eprintln!("luneod: lane {id}: {v}");
    }
    let Some(l) = live(app, id, seq) else { return };
    match v["type"].as_str().unwrap_or("") {
        "system" if v["subtype"] == "init" => {
            if let Some(s) = v["session_id"].as_str() {
                l.session_id = s.to_string();
            }
            save(app);
        }
        "assistant" => {
            for b in v["message"]["content"].as_array().into_iter().flatten() {
                match b["type"].as_str() {
                    Some("tool_use") => {
                        let name = b["name"].as_str().unwrap_or("");
                        l.activity = Some((crate::agents::short_tool(name), crate::agents::tool_target(name, &b["input"])));
                    }
                    Some("text") => {
                        let t = b["text"].as_str().unwrap_or("").trim();
                        if !t.is_empty() {
                            l.last = crate::agents::first_lines(t, 600);
                            l.activity = None;
                        }
                    }
                    _ => {}
                }
            }
            changed(app);
        }
        "user" => {
            // Tool results: the step is over.
            if v["message"]["content"].as_array().is_some_and(|a| a.iter().any(|b| b["type"] == "tool_result")) {
                l.activity = None;
                changed(app);
            }
        }
        "control_request" => {
            let rid = v["request_id"].as_str().unwrap_or("").to_string();
            let r = &v["request"];
            if r["subtype"] != "can_use_tool" {
                control_reply(l, &rid, json!({}));
                return;
            }
            let tool = r["tool_name"].as_str().unwrap_or("").to_string();
            let input = r["input"].clone();
            // luneo's own tools are decided in luneod (scope testmonitor, questions for more).
            if tool.starts_with("mcp__luneo__") {
                control_reply(l, &rid, json!({ "behavior": "allow", "updatedInput": input }));
                return;
            }
            let questions = if tool == "AskUserQuestion" { question::parse(&input) } else { Vec::new() };
            let target = crate::agents::tool_target(&tool, &input);
            let exact = match tool.as_str() {
                "Bash" => input["command"].as_str().unwrap_or("").to_string(),
                "Edit" | "Write" => input["file_path"].as_str().map(|p| crate::wsdir::tilde(Path::new(p))).unwrap_or_default(),
                "WebFetch" => input["url"].as_str().unwrap_or("").to_string(),
                _ => String::new(),
            };
            let exact = if exact == target { String::new() } else { crate::agents::first_lines(&exact, 600) };
            // A newer question replaces an older one (Claude Code asks one at a time).
            if let Some(old) = l.ask.take() {
                control_reply(l, &old.request_id, json!({ "behavior": "deny", "message": "superseded" }));
            }
            let suggestions = r["permission_suggestions"].clone();
            let body = match questions.first() {
                Some(q) => format!("asks: {}", q.question),
                None => format!("{}: {}", crate::agents::short_tool(&tool), target),
            };
            l.ask = Some(Ask {
                request_id: rid,
                input,
                raw_tool: tool.clone(),
                suggestions,
                tool: crate::agents::short_tool(&tool),
                target,
                exact,
                questions,
                answers: Vec::new(),
                picked: Vec::new(),
            });
            l.phase = Phase::NeedsYou;
            l.since = now_ms();
            let title = format!("{} needs you", l.name());
            if app.core.config.agents.toast_waiting {
                toast(app, id, title, body);
            }
            changed(app);
        }
        "result" => {
            if let Some(s) = v["session_id"].as_str() {
                l.session_id = s.to_string();
            }
            let u = &v["usage"];
            let n = |k: &str| u[k].as_u64().unwrap_or(0);
            l.tokens += n("input_tokens") + n("output_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens");
            l.cost += v["total_cost_usd"].as_f64().unwrap_or(0.0);
            let text = v["result"].as_str().unwrap_or("").trim().to_string();
            if !text.is_empty() {
                l.last = crate::agents::first_lines(&text, 600);
            }
            let failed = v["is_error"] == true;
            if failed {
                let errs: Vec<&str> = v["errors"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
                l.error = if errs.is_empty() { if text.is_empty() { "Claude Code failed".into() } else { text.clone() } } else { errs.join("; ") };
            }
            l.phase = if failed { Phase::Failed } else { Phase::Done };
            eprintln!("luneod: lane {id}: {}", if failed { "failed" } else { "done" });
            l.since = now_ms();
            l.activity = None;
            l.ask = None;
            if let Some(r) = l.run.as_mut() {
                r.result = true;
                // The process ends once its input closes; a follow-up resumes the session.
                r.stdin = None;
            }
            let (title, body) = (format!("{} {}", l.name(), if failed { "failed" } else { "is done" }), crate::agents::first_lines(&l.last, 160));
            if app.core.config.agents.toast_done {
                toast(app, id, title, body);
            }
            changed(app);
            if !failed {
                review::request(app, id);
            }
            pump(app);
        }
        _ => {}
    }
}

/// The process' output closed: reap it; without a result the lane failed (or was stopped).
fn ended(app: &mut App, id: u64, seq: u64) {
    let Some(l) = live(app, id, seq) else { return };
    let Some(mut r) = l.run.take() else { return };
    r.token = None; // the source removes itself
    r.stdin = None;
    if !r.result && l.phase != Phase::Interrupted {
        l.phase = Phase::Failed;
        l.since = now_ms();
        if l.error.is_empty() {
            l.error = "Claude Code ended without a result".into();
        }
    }
    l.ask = None;
    l.activity = None;
    l.clients.clear();
    let _ = crate::spawn::watch(app, r.child, None);
    changed(app);
    pump(app);
}

fn end_run(app: &mut App, mut r: Run) {
    r.stdin = None;
    if let Some(t) = r.token.take() {
        app.handle().remove(t);
    }
    // SAFETY: kill(2) on the child's process group (it is its own group leader).
    unsafe {
        libc::kill(-(r.child.id() as i32), libc::SIGTERM);
    }
    let _ = crate::spawn::watch(app, r.child, None);
}

/// Pauses a lane: its process ends, Resume continues the session; a queued lane leaves the queue.
pub fn stop(app: &mut App, id: u64, dry: bool) -> Result<String, String> {
    let l = app.core.lanes.list.iter().find(|l| l.id == id).ok_or_else(|| format!("no lane {id}"))?;
    let name = l.name();
    if l.phase == Phase::Queued {
        return close(app, id, dry);
    }
    if l.run.is_none() {
        return Err(format!("lane {name} isn't running"));
    }
    if dry {
        return Ok(format!("would pause lane {name}"));
    }
    let l = lane_mut(app, id).expect("found");
    let run = l.run.take();
    l.phase = Phase::Interrupted;
    l.since = now_ms();
    l.ask = None;
    l.activity = None;
    l.clients.clear();
    if let Some(r) = run {
        end_run(app, r);
    }
    changed(app);
    pump(app);
    Ok(format!("paused lane {name} (Resume continues it)"))
}

/// Removes a lane (its process ends; Claude Code's session stays resumable there).
pub fn close(app: &mut App, id: u64, dry: bool) -> Result<String, String> {
    let i = app.core.lanes.list.iter().position(|l| l.id == id).ok_or_else(|| format!("no lane {id}"))?;
    let name = app.core.lanes.list[i].name();
    if dry {
        return Ok(format!("would close lane {name}"));
    }
    let mut l = app.core.lanes.list.remove(i);
    if let Some(r) = l.run.take() {
        end_run(app, r);
    }
    app.core.items.remove(&item_id(id));
    changed(app);
    pump(app);
    Ok(format!("closed lane {name}"))
}

/// Continues an interrupted, failed or finished lane with `text` (default: carry on).
pub fn resume(app: &mut App, id: u64, text: Option<&str>, dry: bool) -> Result<String, String> {
    let l = app.core.lanes.list.iter().find(|l| l.id == id).ok_or_else(|| format!("no lane {id}"))?;
    let name = l.name();
    if l.run.is_some() || l.phase == Phase::Queued {
        return Err(format!("lane {name} is {}", l.phase.label()));
    }
    if let Some(h) = holder(app, &l.dir) {
        return Err(format!("{} works in this folder now", h.name()));
    }
    if dry {
        return Ok(format!("would resume lane {name}"));
    }
    let sid = Some(l.session_id.clone()).filter(|s| !s.is_empty());
    let msg = text.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).unwrap_or_else(|| match sid {
        Some(_) => "You were interrupted. Continue the task where you stopped.".into(),
        None => l.task.clone(),
    });
    launch(app, id, sid, &msg)?;
    changed(app);
    Ok(format!("resumed lane {name}"))
}

/// Text for lane `id`: the answer to its open question, else its next message (a lane that is
/// done, paused or failed continues with it; one at work can't take it now).
pub fn reply(app: &mut App, id: u64, text: &str, dry: bool) -> Result<String, String> {
    let l = app.core.lanes.list.iter().find(|l| l.id == id).ok_or_else(|| format!("no lane {id}"))?;
    let name = l.name();
    if text.trim().is_empty() {
        return Err("the text is empty".into());
    }
    if l.ask.as_ref().is_some_and(|a| !a.questions.is_empty()) {
        if dry {
            return Ok(format!("would answer {name}'s question"));
        }
        return question::text(app, id, text);
    }
    if l.ask.is_some() {
        return Err(format!("{name} waits for a permission answer: Allow or Deny first"));
    }
    if l.run.is_some() {
        return Err(format!("{name} is at work: wait until it is done, or pause it"));
    }
    resume(app, id, Some(text), dry).map(|e| if dry { e } else { format!("{e} with your message") })
}

/// The permission updates for "Always" on this lane: Claude Code's own proposals, kept to the
/// session (never written to a settings file); without one, the tool (Bash: this exact command).
fn always_updates(a: &Ask) -> Vec<Json> {
    let mut v: Vec<Json> = a
        .suggestions
        .as_array()
        .into_iter()
        .flatten()
        .filter(|u| matches!(u["type"].as_str(), Some("addRules" | "setMode")))
        .map(|u| {
            let mut u = u.clone();
            u["destination"] = json!("session");
            u
        })
        .collect();
    if v.is_empty() {
        let rule = match a.raw_tool.as_str() {
            "Bash" => json!({ "toolName": "Bash", "ruleContent": a.input["command"].as_str().unwrap_or("") }),
            t => json!({ "toolName": t }),
        };
        v.push(json!({ "type": "addRules", "rules": [rule], "behavior": "allow", "destination": "session" }));
    }
    v
}

/// Rule strings for --allowedTools from permission updates, and whether one sets acceptEdits.
fn rules_of(updates: &[Json]) -> (Vec<String>, bool) {
    let mut rules = Vec::new();
    let mut edits = false;
    for u in updates {
        match u["type"].as_str() {
            Some("setMode") if u["mode"] == "acceptEdits" => edits = true,
            Some("addRules") if u["behavior"].as_str().is_none_or(|b| b == "allow") => {
                for r in u["rules"].as_array().into_iter().flatten() {
                    let Some(t) = r["toolName"].as_str() else { continue };
                    rules.push(match r["ruleContent"].as_str().filter(|c| !c.is_empty()) {
                        Some(c) => format!("{t}({c})"),
                        None => t.to_string(),
                    });
                }
            }
            _ => {}
        }
    }
    (rules, edits)
}

/// How the user answered a lane's question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    /// Allow, and don't ask again for this in this lane.
    Always,
    Deny,
}

/// Answers the lane's open permission question.
pub fn answer(app: &mut App, id: u64, how: Answer, dry: bool) -> Result<String, String> {
    let l = lane_mut(app, id).ok_or_else(|| format!("no lane {id}"))?;
    let name = l.name();
    let a = l.ask.clone().ok_or_else(|| format!("lane {name} has no open question"))?;
    let updates = if how == Answer::Always { always_updates(&a) } else { Vec::new() };
    let (rules, edits) = rules_of(&updates);
    let mut effect = format!(
        "{} {name}: {} {}",
        match how {
            Answer::Allow => "allowed",
            Answer::Always => "always allowed",
            Answer::Deny => "denied",
        },
        a.tool,
        a.target
    );
    if how == Answer::Always {
        let mut what = rules.clone();
        if edits {
            what.insert(0, "all edits".into());
        }
        effect = format!("{effect} (in this lane: {})", what.join(", "));
    }
    if dry {
        return Ok(effect);
    }
    l.ask = None;
    for r in rules {
        if !l.always.contains(&r) {
            l.always.push(r);
        }
    }
    l.accept_edits |= edits;
    let r = match how {
        Answer::Deny => json!({ "behavior": "deny", "message": "The user denied this in luneo's panel." }),
        Answer::Allow => json!({ "behavior": "allow", "updatedInput": a.input }),
        Answer::Always => json!({ "behavior": "allow", "updatedInput": a.input, "updatedPermissions": updates }),
    };
    control_reply(l, &a.request_id, r);
    l.phase = Phase::Working;
    l.since = now_ms();
    app.core.items.remove(&item_id(id));
    changed(app);
    Ok(effect)
}

fn item_id(id: u64) -> String {
    format!("lane:{id}")
}

fn toast(app: &mut App, id: u64, title: String, body: String) {
    let item = Item {
        id: item_id(id),
        kind: Kind::Notice,
        source: "agents".into(),
        title,
        body,
        urgency: Urgency::Normal,
        target: None,
        action: None,
        dismissable: true,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: None,
    };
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

/// The processes of running lanes with their lane id (MCP: their luneo connections).
pub fn runs(app: &App) -> Vec<(crate::procid::Proc, u64)> {
    app.core.lanes.list.iter().filter_map(|l| Some((l.run.as_ref()?.proc?, l.id))).collect()
}

/// A luneo MCP connection of lane `id`'s process: noted, granted scope testmonitor (the user
/// started the lane from the palette for exactly that).
pub fn connected(app: &mut App, client: u64, id: u64) {
    let Some(l) = lane_mut(app, id) else { return };
    if !l.clients.contains(&client) {
        l.clients.push(client);
    }
    let agent = format!("lane {}", l.name());
    if !app.cap.agent.granted(client) && !app.cap.agent.revoked.contains(&client) {
        let pid = crate::ipc::peer_agent_pid(app, client);
        app.cap.agent.grant(client, agent, crate::ai::scope::Scope::TestMonitor, pid);
        crate::capture::control::sync(app);
    }
}

/// The test monitor a lane's connection holds.
pub fn monitor(app: &App, l: &Lane) -> Option<String> {
    l.clients.iter().find_map(|c| crate::capture::testmon::of_client(app, *c)).map(|m| m.name.clone())
}

/// Opens the mirror of lane `id`'s test monitor: a luneo app of its own (luneo-wm shows a new app
/// in place of the start page, like a luneo page).
pub fn mirror(app: &mut App, id: u64) {
    let Some(mon) = app.core.lanes.list.iter().find(|l| l.id == id).and_then(|l| monitor(app, l)) else { return };
    // Like a page opened from the search: the start page closes first.
    crate::card::close(app);
    crate::capture::preview::open_mirror(app, &mon);
}

/// For introspection and desktop:agents.
pub fn state(app: &App) -> Json {
    let lanes: Vec<Json> = app
        .core
        .lanes
        .list
        .iter()
        .map(|l| {
            json!({
                "id": l.id,
                "name": l.name(),
                "task": l.task,
                "dir": crate::wsdir::tilde(&l.dir),
                "kind": l.kind,
                "phase": l.phase,
                "since": l.since,
                "session_id": l.session_id,
                "pid": l.pid(),
                "tokens": l.tokens,
                "cost_usd": (l.cost * 100.0).round() / 100.0,
                "activity": l.activity.as_ref().map(|(t, w)| format!("{t} {w}")),
                "ask": l.ask.as_ref().map(|a| json!({ "tool": a.tool, "target": a.target, "exact": a.exact })),
                "last": l.last,
                "error": l.error,
                "test_monitor": monitor(app, l),
                "always": l.always,
                "accept_edits": l.accept_edits,
                "clients": l.clients,
            })
        })
        .collect();
    json!({ "max": max(app), "list": lanes })
}

// ---- panel ---------------------------------------------------------------------------------------

/// Buttons on a lane's card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Btn {
    Allow,
    Always,
    Deny,
    Pause,
    Resume,
    Close,
    /// An option of the current question (its index).
    Choice(u8),
    /// Sends the options picked on a multi-select question.
    Send,
    /// Review: accept the result and close the lane.
    Done,
    /// Review: type a comment that goes to the lane as its next message.
    HandBack,
    /// Review: the diff in a terminal.
    Diff,
}

impl Btn {
    pub fn label(self) -> &'static str {
        match self {
            Btn::Allow => "Allow",
            Btn::Always => "Always",
            Btn::Deny => "Deny",
            Btn::Pause => "Pause",
            Btn::Resume => "Resume",
            Btn::Close => "Close",
            Btn::Choice(_) => "Option",
            Btn::Send => "Send",
            Btn::Done => "Done",
            Btn::HandBack => "Hand back",
            Btn::Diff => "Diff",
        }
    }
}

/// A button's text on lane `l`: an option's label (✓ when picked on a multi-select question).
pub fn btn_label(l: &Lane, b: Btn) -> String {
    match b {
        Btn::Choice(i) => {
            let Some((_, q)) = l.ask.as_ref().and_then(question::current) else { return "Option".into() };
            let label = q.options.get(i as usize).map(|o| o.0.clone()).unwrap_or_default();
            if l.ask.as_ref().is_some_and(|a| a.picked.contains(&(i as usize))) { format!("✓ {label}") } else { label }
        }
        b => b.label().to_string(),
    }
}

pub fn buttons(l: &Lane) -> Vec<Btn> {
    // A question: its options (Send on a multi-select one), Deny.
    if let Some((_, q)) = l.ask.as_ref().and_then(question::current) {
        let mut b: Vec<Btn> = (0..q.options.len().min(6)).map(|i| Btn::Choice(i as u8)).collect();
        if q.multi {
            b.push(Btn::Send);
        }
        b.push(Btn::Deny);
        return b;
    }
    match l.phase {
        Phase::NeedsYou if l.ask.is_some() => vec![Btn::Allow, Btn::Always, Btn::Deny, Btn::Pause],
        Phase::Working | Phase::NeedsYou => vec![Btn::Pause],
        Phase::Queued => vec![Btn::Close],
        // The review: accept (closes it), hand back with a comment, the diff (git).
        Phase::Done if l.review.as_ref().is_some_and(|r| r.git && r.files_n + r.commits_n > 0) => vec![Btn::Done, Btn::HandBack, Btn::Diff],
        Phase::Done => vec![Btn::Done, Btn::HandBack],
        Phase::Failed | Phase::Interrupted => vec![Btn::Resume, Btn::Close],
    }
}

/// Close from the card: a lane with a result (or one that can be resumed) asks for a second click,
/// so a click meant for Allow or Stop never throws its result away; a queued lane goes at once.
fn close_click(app: &mut App, id: u64) -> Result<String, String> {
    let l = app.core.lanes.list.iter().find(|l| l.id == id).ok_or_else(|| format!("no lane {id}"))?;
    let keeps = l.phase != Phase::Queued && (!l.last.is_empty() || !l.session_id.is_empty());
    let armed = app.core.lanes.armed.is_some_and(|(a, t)| a == id && t.elapsed() < ARM);
    if keeps && !armed {
        let name = l.name();
        app.core.lanes.armed = Some((id, std::time::Instant::now()));
        if crate::card::is_open(app) {
            crate::card::refresh(app);
        }
        // Back to "Close" when the time is up.
        let t = calloop::timer::Timer::from_duration(ARM);
        let _ = app.handle().insert_source(t, move |_, _, app: &mut App| {
            if app.core.lanes.armed.is_some_and(|(a, t)| a == id && t.elapsed() >= ARM) {
                app.core.lanes.armed = None;
                if crate::card::is_open(app) {
                    crate::card::refresh(app);
                }
            }
            calloop::timer::TimeoutAction::Drop
        });
        return Ok(format!("click Close? again to remove lane {name} and its result"));
    }
    app.core.lanes.armed = None;
    close(app, id, false)
}

/// Whether lane `id`'s Close waits for its second click.
fn close_armed(app: &App, id: u64) -> bool {
    app.core.lanes.armed.is_some_and(|(a, t)| a == id && t.elapsed() < ARM)
}

/// A card button (click).
pub fn press(app: &mut App, id: u64, b: Btn) {
    let r = match b {
        // A click right after an agent's input is the agent's: it never approves a question.
        Btn::Allow | Btn::Always if crate::capture::control::guard_confirm(app) => Err("not allowed right after an agent's input".into()),
        Btn::Allow => answer(app, id, Answer::Allow, false),
        Btn::Always => answer(app, id, Answer::Always, false),
        Btn::Deny => answer(app, id, Answer::Deny, false),
        Btn::Pause => stop(app, id, false),
        Btn::Resume => resume(app, id, None, false),
        Btn::Close => close_click(app, id),
        Btn::Choice(i) => question::choose(app, id, i as usize),
        Btn::Send => question::send(app, id),
        // An explicit Done needs no second click (Close's guard is for a stray click).
        Btn::Done => close(app, id, false).map(|_| "done: lane closed".into()),
        Btn::HandBack => {
            let short = app.core.lanes.list.iter().find(|l| l.id == id).map(short_name).unwrap_or_default();
            crate::palette::set_query(app, &format!("@{short} "));
            return;
        }
        Btn::Diff => review::show_diff(app, id),
    };
    eprintln!("luneod: lane {id}: {} clicked: {}", b.label(), match &r { Ok(e) => e.as_str(), Err(e) => e.as_str() });
    match r {
        Ok(e) => crate::palette::set_note(app, &e, false),
        Err(e) => crate::palette::set_note(app, &e, true),
    }
}

/// Height of a lane card.
pub const CARD: f32 = 84.0;
const GAP: f32 = 6.0;
const THUMB_W: f32 = 112.0;
const BTN_H: f32 = 20.0;

/// Height the lanes take in the agents column.
pub fn height(app: &App) -> f32 {
    let n = app.core.lanes.list.len();
    n as f32 * (CARD + GAP)
}

fn ago(ms: u64) -> String {
    let s = now_ms().saturating_sub(ms) / 1000;
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h", s / 3600),
    }
}

fn tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{} k", n / 1000),
        _ => format!("{:.1} M", n as f64 / 1e6),
    }
}

/// Paints the lane cards at (x, y, w); returns the height used.
#[allow(clippy::too_many_arguments)]
pub fn paint(app: &App, c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, hits: &mut Hits) -> f32 {
    let list = &app.core.lanes.list;
    if list.is_empty() {
        return 0.0;
    }
    let sf = panel::ui(t, t.fs_small, false);
    let mf = panel::num(t, t.fs_small, false);
    let mut ry = y;
    for l in list {
        let (bx, bw) = (x + t.pad * 0.5, w - t.pad);
        let rad = (t.radius * 0.6).min(8.0);
        hits.push(bx, ry, bw, CARD, Hit::Lane(l.id));
        let needs = l.phase == Phase::NeedsYou;
        c.rrect(bx, ry, bw, CARD, rad, t.surface_2);
        c.border(bx, ry, bw, CARD, rad, 1.0, if needs { t.warn } else { t.line });
        // The test monitor's live picture (step 2), else its name.
        let (tx0, ty0, th) = (bx + 8.0, ry + 8.0, CARD - 16.0);
        c.rrect(tx0, ty0, THUMB_W, th, 5.0, Rgba(11, 11, 11, 255));
        let mon = monitor(app, l);
        let pic = mon.as_deref().and_then(|m| thumb::image(app, m));
        if let Some((key, pw, ph)) = pic {
            // Fitted, the monitor's aspect kept.
            let s = (THUMB_W / pw as f32).min(th / ph as f32);
            let (iw, ih) = (pw as f32 * s, ph as f32 * s);
            c.image(tx0 + (THUMB_W - iw) / 2.0, ty0 + (th - ih) / 2.0, iw, ih, 4.0, key);
            hits.push(tx0, ty0, THUMB_W, th, Hit::LaneMirror(l.id));
        } else {
            let lbl = mon.as_deref().map(|m| m.trim_start_matches("LUNEO-")).unwrap_or("no monitor");
            let lw = c.measure(lbl, mf);
            c.text(tx0 + (THUMB_W - lw) / 2.0, ty0 + th / 2.0, lbl, mf, if mon.is_some() { t.muted } else { t.faint });
        }
        c.border(tx0, ty0, THUMB_W, th, 5.0, 1.0, t.line_strong);
        let tx = tx0 + THUMB_W + 12.0;
        let right_x = bx + bw - 10.0;
        let col = match l.phase {
            Phase::NeedsYou | Phase::Failed => t.warn,
            Phase::Working => t.accent,
            Phase::Done => Rgba(127, 176, 105, 255),
            Phase::Queued | Phase::Interrupted => t.muted,
        };
        // Line 1: project, task, state.
        let cy = ry + 18.0;
        let st = format!("{} · {}", l.phase.label(), ago(l.since));
        let sw = c.measure(&st, mf);
        c.text(right_x - sw, cy, &st, mf, col);
        let pf = panel::ui(t, t.fs_body + 2.0, true);
        let room = right_x - sw - 12.0 - tx;
        let proj = panel::fit(c, &l.name(), pf, room * 0.5);
        let pw = c.text(tx, cy, &proj, pf, t.accent);
        let task = panel::fit(c, &l.task, sf, room - pw - 10.0);
        c.text(tx + pw + 10.0, cy, &task, sf, t.text);
        // Line 2: the question, the step, the answer or the error.
        let ly = cy + 22.0;
        let avail = right_x - tx;
        let tf = panel::ui(t, t.fs_small, true);
        let q = l.ask.as_ref().and_then(question::current);
        match (&l.ask, &l.activity) {
            (Some(_), _) if q.is_some() => {
                let (i, q) = q.expect("some");
                let n = l.ask.as_ref().map_or(1, |a| a.questions.len());
                let head = if n > 1 { format!("Asks {}/{n}", i + 1) } else { "Asks".into() };
                let aw = c.text(tx, ly, &head, tf, t.warn);
                let f = panel::fit(c, &q.question, sf, avail - aw - 8.0);
                c.text(tx + aw + 8.0, ly, &f, sf, t.text);
            }
            (None, None) if l.phase == Phase::Done && l.review.is_some() => {
                let r = l.review.as_ref().expect("some");
                let aw = c.text(tx, ly, &r.summary(), tf, Rgba(127, 176, 105, 255));
                let rest = l.last.split_whitespace().collect::<Vec<_>>().join(" ");
                let f = panel::fit(c, &rest, sf, avail - aw - 10.0);
                c.text(tx + aw + 10.0, ly, &f, sf, t.muted);
            }
            (Some(a), _) => {
                let aw = c.text(tx, ly, &format!("Allow {}", a.tool), tf, t.warn);
                let what = if a.exact.is_empty() { a.target.clone() } else { a.exact.split_whitespace().collect::<Vec<_>>().join(" ") };
                let f = panel::fit(c, &what, mf, avail - aw - 8.0);
                c.text(tx + aw + 8.0, ly, &f, mf, t.text);
            }
            (None, Some((tool, target))) => {
                let aw = c.text(tx, ly, tool, tf, t.accent);
                let f = panel::fit(c, target, sf, avail - aw - 8.0);
                c.text(tx + aw + 8.0, ly, &f, sf, t.text);
            }
            (None, None) => {
                let (txt, tc) = match l.phase {
                    Phase::Failed => (l.error.clone(), t.warn),
                    Phase::Queued => (
                        holder(app, &l.dir).map(|h| format!("waits until lane {} is done", h.name())).unwrap_or_else(|| "waits".into()),
                        t.muted,
                    ),
                    Phase::Working if l.last.is_empty() => ("thinking …".into(), t.muted),
                    _ => (l.last.split_whitespace().collect::<Vec<_>>().join(" "), t.muted),
                };
                let f = panel::fit(c, &txt, sf, avail);
                c.text(tx, ly, &f, sf, tc);
            }
        }
        // Line 3: scope, tokens and cost, age; the buttons on the right.
        let l3 = ly + 22.0;
        let chip = "test monitor";
        let cw = c.measure(chip, mf) + 12.0;
        c.border(tx, l3 - 9.0, cw, 18.0, 4.0, 1.0, t.line_strong);
        c.text(tx + 6.0, l3, chip, mf, t.muted);
        let mut info = format!("{} · ${:.2} · {} min", tokens(l.tokens), l.cost, now_ms().saturating_sub(l.created) / 60_000);
        let n_always = l.always.len() + usize::from(l.accept_edits);
        if n_always > 0 {
            info.push_str(&format!(" · {n_always} always"));
        }
        let bf = panel::ui(t, t.fs_small, false);
        let btns = buttons(l);
        let label = |b: &Btn| if *b == Btn::Close && close_armed(app, l.id) { "Close?".to_string() } else { btn_label(l, *b) };
        // Long option labels stay short on the card (the start page's lead has room).
        let label = |b: &Btn| {
            let s = label(b);
            if s.chars().count() > 16 { format!("{}…", s.chars().take(15).collect::<String>()) } else { s }
        };
        let widths: Vec<f32> = btns.iter().map(|b| c.measure(&label(b), bf) + 16.0).collect();
        let mut bx3 = right_x - widths.iter().sum::<f32>() - 5.0 * (btns.len() as f32 - 1.0);
        // The info gives way to the buttons.
        let info = panel::fit(c, &info, mf, bx3 - 10.0 - (tx + cw + 10.0));
        c.text(tx + cw + 10.0, l3, &info, mf, t.faint);
        let byy = l3 - BTN_H / 2.0;
        for (k, b) in btns.iter().enumerate() {
            let lw = widths[k];
            let primary = *b == Btn::Allow;
            c.rrect(bx3, byy, lw, BTN_H, t.radius.min(4.0), t.surface);
            c.border(bx3, byy, lw, BTN_H, t.radius.min(4.0), 1.0, if primary { t.accent } else { t.line_strong });
            let warn = *b == Btn::Close && close_armed(app, l.id);
            if warn {
                c.border(bx3, byy, lw, BTN_H, t.radius.min(4.0), 1.0, t.warn);
            }
            c.text(bx3 + 8.0, l3, &label(b), bf, if primary { t.accent } else if warn { t.warn } else { t.text });
            hits.push(bx3, byy, lw, BTN_H, Hit::LaneBtn(l.id, *b));
            bx3 += lw + 5.0;
        }
        ry += CARD + GAP;
    }
    ry - y
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ps(task: &str, bound: Option<&str>) -> Vec<(String, PlaceKind)> {
        let projects: Vec<String> = ["luneo", "luneo-beam", "spark-gateway"].iter().map(|s| s.to_string()).collect();
        places(task, Path::new("/home/user/projects"), Path::new("/home/user/tasks"), &projects, bound.map(Path::new), "2026-12-19")
            .into_iter()
            .map(|p| (p.dir.display().to_string(), p.kind))
            .collect()
    }

    fn first(task: &str, bound: Option<&str>) -> (String, PlaceKind, bool) {
        let projects: Vec<String> = ["luneo", "luneo-beam", "spark-gateway"].iter().map(|s| s.to_string()).collect();
        let p = places(task, Path::new("/home/user/projects"), Path::new("/home/user/tasks"), &projects, bound.map(Path::new), "2026-12-19");
        (p[0].dir.display().to_string(), p[0].kind, p[0].sure)
    }

    #[test]
    fn sure_places() {
        assert_eq!(first("luneo-beam: Empfangsring fixen", None), ("/home/user/projects/luneo-beam".into(), PlaceKind::Project, true));
        assert_eq!(first("Aufgabe: Wetter-Widget bauen", Some("/home/user/projects/luneo")), ("/home/user/tasks/2026-12-19-wetter-widget-bauen".into(), PlaceKind::Task, true));
        assert_eq!(first("new project wetterstation: ein Widget", None), ("/home/user/projects/wetterstation".into(), PlaceKind::NewProject, true));
        assert_eq!(first("neues Projekt luneo", None), ("/home/user/projects/luneo".into(), PlaceKind::Project, true));
        assert_eq!(clean_task("aufgabe: x y", Path::new("/t/a")), "x y");
        assert_eq!(clean_task("luneo: x y", Path::new("/p/luneo")), "x y");
    }

    #[test]
    fn guesses_ask() {
        // Named somewhere: the longest name first, but not sure.
        assert_eq!(first("Empfangsring in luneo-beam fixen", None), ("/home/user/projects/luneo-beam".into(), PlaceKind::Project, false));
        assert_eq!(first("vergleiche mit luneo", None).2, false);
        // "luneod" is no project.
        assert_eq!(first("luneod logs ansehen", None), ("/home/user/tasks/2026-12-19-luneod-logs-ansehen".into(), PlaceKind::Task, false));
        // The focused folder's project (a subfolder counts as its project), never one outside the root.
        assert_eq!(first("README kürzen", Some("/home/user/projects/spark-gateway/docs")), ("/home/user/projects/spark-gateway".into(), PlaceKind::Project, false));
        assert_eq!(first("README kürzen", Some("/home/user/Downloads")).1, PlaceKind::Task);
        assert_eq!(first("Wetter-Widget für den Desktop bauen", None), ("/home/user/tasks/2026-12-19-wetter-widget-fuer-den-desktop".into(), PlaceKind::Task, false));
        // A new project is always offered, once.
        let projects = vec!["luneo".to_string()];
        let v = places("x", Path::new("/r"), Path::new("/t"), &projects, None, "d");
        assert_eq!(v.iter().filter(|p| p.kind == PlaceKind::NewProject).count(), 1);
    }

    #[test]
    fn speech() {
        let p: Vec<String> = vec!["lanetest".into(), "luneo".into()];
        assert_eq!(from_speech("Agent Auftrag. Berechne die ersten 10 Primzahlen.", &p).as_deref(), Some("agent Berechne die ersten 10 Primzahlen."));
        assert_eq!(from_speech("Agentauftrag berechne mir Primzahlen in einem Projekt", &p).as_deref(), Some("agent berechne mir Primzahlen in einem Projekt"));
        assert_eq!(from_speech("Agent, Aufgabe. Wetter-Widget bauen", &p).as_deref(), Some("agent aufgabe: Wetter-Widget bauen"));
        assert_eq!(from_speech("Agent Lanetest, ergänze eine Strophe", &p).as_deref(), Some("agent lanetest: ergänze eine Strophe"));
        assert_eq!(from_speech("Agent luneo prüfen", &p).as_deref(), Some("agent luneo prüfen"));
        assert_eq!(from_speech("Agentur anrufen", &p), None);
        assert_eq!(from_speech("Wie spät ist es?", &p), None);
    }

    #[test]
    fn always_rules() {
        let ask = |tool: &str, input: Json, sug: Json| Ask {
            request_id: "r".into(),
            input,
            raw_tool: tool.into(),
            suggestions: sug,
            tool: tool.into(),
            target: String::new(),
            exact: String::new(),
            questions: Vec::new(),
            answers: Vec::new(),
            picked: Vec::new(),
        };
        // Claude Code's proposal, kept to the session.
        let a = ask("Write", json!({}), json!([{ "type": "setMode", "mode": "acceptEdits", "destination": "session" }]));
        assert_eq!(rules_of(&always_updates(&a)), (vec![], true));
        // The shape Claude Code 2026-12 sends (seen in a real run): "git commit *", for localSettings.
        let a = ask("Bash", json!({ "command": "git commit -m x" }), json!([{ "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "git commit *" }], "behavior": "allow", "destination": "localSettings" }]));
        let u = always_updates(&a);
        assert_eq!(u[0]["destination"], "session");
        assert_eq!(rules_of(&u), (vec!["Bash(git commit *)".to_string()], false));
        // No proposal: the exact command, or the tool.
        let a = ask("Bash", json!({ "command": "wc -w hallo.txt" }), Json::Null);
        assert_eq!(rules_of(&always_updates(&a)).0, vec!["Bash(wc -w hallo.txt)".to_string()]);
        assert_eq!(rules_of(&always_updates(&ask("WebFetch", json!({}), json!([])))).0, vec!["WebFetch".to_string()]);
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Größe ändern!", 4), "groesse-aendern");
        assert_eq!(slug("  ", 3), "task");
        assert_eq!(slug("a b c d e", 3), "a-b-c");
        let p = Place { dir: PathBuf::from("/home/user/tasks/2026-12-19-weather-widget"), kind: PlaceKind::Task, why: "", sure: true };
        assert_eq!(p.name(), "tasks/weather-widget");
        assert_eq!(strip_project("lanetest: do x", Path::new("/p/lanetest")), "do x");
        assert_eq!(strip_project("note: do x", Path::new("/p/lanetest")), "note: do x");
    }
}
