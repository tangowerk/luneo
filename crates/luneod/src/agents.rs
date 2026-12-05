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
    let c = Call { name: "window.focus".into(), params: json!({ "address": w }) };
    match crate::actions::run(app, c, false, false, true) {
        Ok(_) => crate::card::close(app),
        Err(e) => crate::palette::set_note(app, e.message, true),
    }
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

const ROW: f32 = 44.0;

/// Height of the agents block for `n` sessions (0: none).
pub fn block_h(t: &Theme, n: usize) -> f32 {
    if n == 0 { 0.0 } else { 30.0 + n as f32 * ROW + t.pad * 0.5 }
}

/// Paints the sessions into the block at (x, y, w); the title is drawn by the caller.
#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, list: &[Session], sel: Option<usize>, x: f32, y: f32, w: f32, hits: &mut Hits) {
    let nf = panel::ui(t, t.fs_body, true);
    let sf = panel::ui(t, t.fs_small, false);
    let mf = panel::num(t, t.fs_small, false);
    for (i, s) in list.iter().enumerate() {
        let ry = y + i as f32 * ROW;
        if sel == Some(i) {
            c.rrect(x + 4.0, ry, w - 8.0, ROW - 2.0, (t.radius * 0.6).min(8.0), t.surface_hi);
            c.rect(x + 4.0, ry + 6.0, 3.0, ROW - 14.0, t.accent);
        }
        let col = match s.phase {
            Phase::NeedsYou => t.warn,
            Phase::Working => t.accent,
            Phase::Done => Rgba(120, 190, 120, 255),
            Phase::Other => t.muted,
        };
        let (dx, cy) = (x + t.pad + 6.0, ry + ROW / 2.0 - 1.0);
        c.rrect(dx, cy - 9.0, 5.0, 5.0, 2.5, col);
        let tx = dx + 14.0;
        let right = format!("{} · {}", s.phase.label(), ago(s.since));
        let rw = c.measure(&right, mf);
        c.text(x + w - t.pad - 6.0 - rw, cy - 7.0, &right, mf, if s.phase == Phase::NeedsYou { t.warn } else { t.muted });
        let name = panel::fit(c, &s.name, nf, x + w - t.pad - 14.0 - rw - tx);
        c.text(tx, cy - 7.0, &name, nf, t.text);
        let d = panel::fit(c, &format!("Claude Code · {}", s.dir), sf, x + w - t.pad - 6.0 - tx);
        c.text(tx, cy + 10.0, &d, sf, t.faint);
        hits.push(x, ry, w, ROW, Hit::Agent(s.pid));
    }
}

/// State for `introspect`.
pub fn state(app: &App) -> Json {
    json!({
        "watching": app.core.agents.watching,
        "sessions": app.core.agents.list.iter().map(|s| json!({
            "pid": s.pid, "name": s.name, "dir": s.dir, "phase": s.phase.label(), "since": s.since, "window": s.window,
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
