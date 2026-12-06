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
use crate::items::{Item, Kind, Target, Urgency};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Working,
    NeedsYou,
    Done,
    Other,
}

impl Phase {
    fn of(s: &str) -> Phase {
        match s {
            "busy" | "shell" => Phase::Working,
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
            Phase::Other => "running",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Session {
    pub pid: i64,
    /// Claude Code's session name ("luneo-70").
    pub name: String,
    /// Working directory, home as ~.
    pub dir: String,
    pub phase: Phase,
    /// Unix milliseconds of the last status change.
    pub since: u64,
    /// Terminal window (Hyprland address), if found.
    pub window: Option<String>,
    /// Claude Code's transcript of this session.
    pub transcript: Option<PathBuf>,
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
    pub branch: String,
    /// Transcript size and mtime when read.
    stamp: (u64, i64),
}

#[derive(Default)]
pub struct State {
    pub list: Vec<Session>,
    pub watching: bool,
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
    #[serde(default)]
    kind: String,
    #[serde(default, rename = "sessionId")]
    session_id: String,
}

fn dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude/sessions"))
}

/// Starts watching the sessions directory and reads it once.
pub fn start(app: &mut App) {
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

/// Start time (clock ticks after boot) of `pid`, field 22 of /proc/<pid>/stat.
fn proc_start(pid: i64) -> Option<String> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 1..];
    rest.split_whitespace().nth(19).map(str::to_string)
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

fn short(d: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && d.starts_with(&h) => format!("~{}", &d[h.len()..]),
        _ => d.to_string(),
    }
}

/// Re-reads the sessions; `notify`: toast transitions (not on the first read).
pub fn scan(app: &mut App, notify: bool) {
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
            files.push(f);
        }
    }
    let windows: HashMap<i64, String> = app
        .core
        .hypr
        .as_ref()
        .filter(|h| h.connected)
        .and_then(|h| h.clients().ok())
        .map(|cs| cs.into_iter().filter(|c| c.pid > 0).map(|c| (c.pid, c.address)).collect())
        .unwrap_or_default();
    let mut list: Vec<Session> = files
        .into_iter()
        .map(|f| Session {
            transcript: transcript_of(&f.session_id),
            detail: Detail::default(),
            pid: f.pid,
            name: if f.name.is_empty() { format!("claude {}", f.pid) } else { f.name },
            dir: short(&f.cwd),
            phase: Phase::of(&f.status),
            since: if f.status_at > 0 { f.status_at } else { f.updated_at },
            window: window_of(f.pid, &windows),
        })
        .collect();
    // Needs you first, then working, then done; newest change first within each.
    let rank = |p: Phase| match p {
        Phase::NeedsYou => 0,
        Phase::Working | Phase::Other => 1,
        Phase::Done => 2,
    };
    list.sort_by(|a, b| rank(a.phase).cmp(&rank(b.phase)).then(b.since.cmp(&a.since)));
    let old: HashMap<i64, Phase> = app.core.agents.list.iter().map(|s| (s.pid, s.phase)).collect();
    for s in &mut list {
        if let Some(o) = app.core.agents.list.iter().find(|o| o.pid == s.pid) {
            s.detail = o.detail.clone();
        }
    }
    let gone: Vec<i64> = old.keys().filter(|p| !list.iter().any(|s| s.pid == **p)).copied().collect();
    app.core.agents.list = list.clone();
    let mut changed = !gone.is_empty();
    for pid in gone {
        changed |= app.core.items.remove(&item_id(pid)).is_some();
    }
    if notify {
        for s in &list {
            let before = old.get(&s.pid).copied();
            if before == Some(s.phase) {
                continue;
            }
            changed = true;
            match s.phase {
                Phase::NeedsYou if app.core.config.agents.toast_waiting => toast(app, s, "needs you"),
                Phase::Done if before == Some(Phase::Working) && app.core.config.agents.toast_done => toast(app, s, "is done"),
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
}

/// `~/.claude/projects/<dir>/<session id>.jsonl` (the directory name is Claude Code's mangled cwd).
fn transcript_of(id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains('/') {
        return None;
    }
    let root = PathBuf::from(std::env::var_os("HOME")?).join(".claude/projects");
    std::fs::read_dir(root).ok()?.flatten().map(|e| e.path().join(format!("{id}.jsonl"))).find(|p| p.is_file())
}

/// Bytes read from the end of a transcript.
const TAIL: u64 = 256 * 1024;

/// Re-reads the transcripts that changed (the panel calls it every second while open).
/// True: something shown changed.
pub fn refresh_details(app: &mut App) -> bool {
    let mut changed = false;
    for s in &mut app.core.agents.list {
        let Some(p) = &s.transcript else { continue };
        let Ok(m) = std::fs::metadata(p) else { continue };
        use std::os::unix::fs::MetadataExt;
        let stamp = (m.len(), m.mtime_nsec() + m.mtime() * 1_000_000_000);
        if stamp == s.detail.stamp {
            continue;
        }
        let mut d = read_detail(p).unwrap_or_default();
        d.stamp = stamp;
        changed |= d.activity != s.detail.activity || d.last != s.detail.last || d.context != s.detail.context || d.branch != s.detail.branch;
        s.detail = d;
    }
    changed
}

fn read_detail(p: &std::path::Path) -> Option<Detail> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let from = len.saturating_sub(TAIL);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::with_capacity((len - from) as usize);
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if from > 0 {
        lines.next(); // cut in the middle
    }
    Some(parse_detail(lines))
}

/// The detail from transcript lines (oldest first).
fn parse_detail<'a>(lines: impl Iterator<Item = &'a str>) -> Detail {
    let mut d = Detail::default();
    // Open tool calls: id → (tool, target).
    let mut open: Vec<(String, (String, String))> = Vec::new();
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
    d.activity = open.pop().map(|(_, a)| a);
    d
}

/// `mcp__luneo__screen` → `luneo:screen`.
fn short_tool(name: &str) -> String {
    match name.strip_prefix("mcp__") {
        Some(rest) => rest.replacen("__", ":", 1),
        None => name.to_string(),
    }
}

/// What a tool call works on, one line.
fn tool_target(name: &str, input: &Json) -> String {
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
fn first_lines(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", s[..cut].trim_end())
}

fn item_id(pid: i64) -> String {
    format!("agent:{pid}")
}

/// A toast for `s`, unless its window has the focus.
fn toast(app: &mut App, s: &Session, what: &str) {
    let focused = app.core.hypr.as_ref().and_then(|h| h.model.active_window.as_ref()).map(|w| w.address.clone());
    if s.window.is_some() && s.window == focused {
        return;
    }
    let item = Item {
        id: item_id(s.pid),
        kind: Kind::Notice,
        source: "agents".into(),
        title: format!("{} {what}", s.name),
        body: format!("Claude Code · {}", s.dir),
        urgency: Urgency::Normal,
        target: s.window.clone().map(Target::Window),
        action: s.window.as_ref().map(|_| "Jump".to_string()),
        dismissable: true,
        created: 0,
        read: false,
        added: None,
        notif: None,
    };
    // A changed title replaces the old toast of this session.
    app.core.items.remove(&item.id);
    crate::status::add_item(app, item);
    if app.core.config.agents.sound
        && app.core.config.notify.sound
        && !app.core.config.notify.dnd
        && let Some(p) = crate::notify::bundled("notify")
    {
        crate::notify::play_file(app, &p);
    }
}

/// Jumps to the session's terminal and closes the panel.
pub fn jump(app: &mut App, pid: i64) {
    scan(app, false);
    let Some(w) = app.core.agents.list.iter().find(|s| s.pid == pid).and_then(|s| s.window.clone()) else {
        crate::palette::set_note(app, "no window found for this session", true);
        return;
    };
    // Focusing needs the keyboard back from the card first (Hyprland refuses it before).
    crate::card::close_then(app, Call { name: "window.focus".into(), params: json!({ "address": w }) });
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

/// A compact session row (name + dir).
const ROW: f32 = 44.0;
/// A detailed session card (M14b): name, dir + branch, activity, two lines of the last message, context.
const CARD: f32 = 134.0;
const CARD_GAP: f32 = 8.0;
/// Context window the bar is drawn against (Claude Code's default; 1M sessions just show more).
const CONTEXT_MAX: u64 = 200_000;

/// How many of `n` sessions fit into `h` and how many of those get a detailed card (the first ones).
pub fn fit(n: usize, h: f32) -> (usize, usize) {
    let mut shown = n;
    while shown > 0 && shown as f32 * ROW > h {
        shown -= 1;
    }
    let mut big = shown;
    while big > 0 && big as f32 * (CARD + CARD_GAP) + (shown - big) as f32 * ROW > h {
        big -= 1;
    }
    (shown, big)
}

/// Paints the sessions into the column at (x, y, w) with height `h`; the title is drawn by the caller.
#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, list: &[Session], sel: Option<usize>, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let (shown, big) = fit(list.len(), h);
    let nf = panel::ui(t, t.fs_body, true);
    let sf = panel::ui(t, t.fs_small, false);
    let mf = panel::num(t, t.fs_small, false);
    let mut ry = y;
    for (i, s) in list.iter().take(shown).enumerate() {
        let detailed = i < big;
        let rh = if detailed { CARD } else { ROW };
        let (bx, bw) = (x + t.pad * 0.5, w - t.pad);
        if detailed {
            c.rrect(bx, ry, bw, rh, (t.radius * 0.6).min(8.0), t.surface_2);
            c.border(bx, ry, bw, rh, (t.radius * 0.6).min(8.0), 1.0, if sel == Some(i) { t.accent } else { t.line });
        } else if sel == Some(i) {
            c.rrect(bx, ry, bw, rh - 2.0, (t.radius * 0.6).min(8.0), t.surface_hi);
            c.rect(bx, ry + 6.0, 3.0, rh - 14.0, t.accent);
        }
        let col = match s.phase {
            Phase::NeedsYou => t.warn,
            Phase::Working => t.accent,
            Phase::Done => Rgba(120, 190, 120, 255),
            Phase::Other => t.muted,
        };
        let pad = if detailed { 12.0 } else { t.pad * 0.5 + 6.0 };
        let (dx, cy) = (bx + pad, ry + if detailed { 20.0 } else { ROW / 2.0 - 8.0 });
        c.rrect(dx, cy - 2.0, 5.0, 5.0, 2.5, col);
        let tx = dx + 14.0;
        let right_x = bx + bw - pad;
        let right = format!("{} · {}", s.phase.label(), ago(s.since));
        let rw = c.measure(&right, mf);
        c.text(right_x - rw, cy, &right, mf, if s.phase == Phase::NeedsYou { t.warn } else { t.muted });
        let name = panel::fit(c, &s.name, nf, right_x - rw - 10.0 - tx);
        c.text(tx, cy, &name, nf, t.text);
        let d = &s.detail;
        let mut sub = format!("Claude Code · {}", s.dir);
        if detailed && !d.branch.is_empty() {
            sub.push_str(&format!(" · {}", d.branch));
        }
        let line = |c: &mut Canvas, y: f32, s: &str, col| {
            let f = panel::fit(c, s, sf, right_x - tx);
            c.text(tx, y, &f, sf, col);
        };
        line(c, cy + 18.0, &sub, t.faint);
        if detailed {
            let mut ly = cy + 38.0;
            match (&d.activity, s.phase) {
                (Some((tool, target)), Phase::Working | Phase::NeedsYou) => {
                    let tf = panel::ui(t, t.fs_small, true);
                    let tw = c.text(tx, ly, tool, tf, if s.phase == Phase::NeedsYou { t.warn } else { t.accent });
                    let f = panel::fit(c, target, sf, right_x - tx - tw - 8.0);
                    c.text(tx + tw + 8.0, ly, &f, sf, t.text);
                }
                _ if s.phase == Phase::NeedsYou => line(c, ly, "waiting for your answer", t.warn),
                _ if s.phase == Phase::Working => line(c, ly, "thinking …", t.muted),
                _ => line(c, ly, if s.phase == Phase::Done { "finished its turn" } else { "" }, t.faint),
            }
            ly += 20.0;
            let last = d.last.split_whitespace().collect::<Vec<_>>().join(" ");
            let lines = crate::palette::wrap(c, &last, sf, right_x - tx);
            for (k, l) in lines.iter().take(2).enumerate() {
                let l = if k == 1 && lines.len() > 2 { format!("{l} …") } else { l.clone() };
                line(c, ly, &l, t.muted);
                ly += 17.0;
            }
            if d.context > 0 {
                let by = ry + CARD - 16.0;
                // Past 200k it is a 1M session.
                let max = if d.context > CONTEXT_MAX { 1_000_000 } else { CONTEXT_MAX };
                let f = (d.context as f32 / max as f32).min(1.0);
                let lbl = format!("context {}k", d.context / 1000);
                let lw = c.text(tx, by, &lbl, mf, t.faint);
                let (bx2, bw2) = (tx + lw + 10.0, 90.0);
                c.rect(bx2, by - 2.0, bw2, 4.0, t.surface_hi);
                c.rect(bx2, by - 2.0, bw2 * f, 4.0, if f > 0.8 { t.warn } else { t.muted });
            }
        }
        hits.push(bx, ry, bw, rh, Hit::Agent(s.pid));
        ry += rh + if detailed { CARD_GAP } else { 0.0 };
    }
}

/// State for `introspect`.
pub fn state(app: &App) -> Json {
    json!({
        "watching": app.core.agents.watching,
        "sessions": app.core.agents.list.iter().map(|s| json!({
            "pid": s.pid, "name": s.name, "dir": s.dir, "phase": s.phase.label(), "since": s.since, "window": s.window,
            "activity": s.detail.activity, "last": s.detail.last, "context": s.detail.context, "branch": s.detail.branch,
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases() {
        assert_eq!(Phase::of("busy"), Phase::Working);
        assert_eq!(Phase::of("shell"), Phase::Working);
        assert_eq!(Phase::of("waiting"), Phase::NeedsYou);
        assert_eq!(Phase::of("idle"), Phase::Done);
        assert_eq!(Phase::of("new"), Phase::Other);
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
        let cmd = format!("{}{}", crate::hyprconf::luneo_bin(), luneo_proto::claude::COMMAND_SUFFIX);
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
