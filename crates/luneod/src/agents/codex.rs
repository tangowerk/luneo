//! Codex CLI sessions (B-189 step 4): luneo follows them read-only, without hooks.
//!
//! Facts from Codex's source (github.com/openai/codex, main of 2026-12-21; Codex itself was not
//! installed, tests use notes' fake):
//! - The interactive TUI is the native `codex` binary (also under npm's node wrapper) and runs its
//!   app server in-process: the process itself appends to its rollout file and keeps it open, so
//!   `/proc/<pid>/fd` names the session. The file appears with the first prompt.
//! - Rollout: `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<uuid>.jsonl` (CODEX_HOME defaults to
//!   `~/.codex`), JSON lines `{"timestamp", "type", "payload"}`. `type` event_msg with payload
//!   `type` task_started (alias turn_started), task_complete (turn_complete), turn_aborted,
//!   token_count (`info.last_token_usage.input_tokens`, `info.model_context_window`); response_item
//!   with payload `type` message (role, content [{type: output_text, text}]), function_call (name,
//!   arguments as a JSON string, call_id), custom_tool_call (name, input, call_id),
//!   local_shell_call (action.command), and *_output with the call_id.
//! - Approval requests are not written to the rollout, and Codex asks the user to trust new hooks
//!   at startup: a waiting approval shows as working with the pending command.
//! - Each prompt appends to `$CODEX_HOME/history.jsonl` (unless history is off): luneod watches
//!   CODEX_HOME, and scans every second while a Codex session works.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value as Json;

use super::{Agent, Detail, Phase, Session};
use crate::app::App;

/// Bytes read from the end of a rollout.
const TAIL: u64 = 256 * 1024;

/// Subcommands that are not an interactive session.
const NOT_INTERACTIVE: &[&str] = &[
    "exec", "e", "review", "login", "logout", "mcp", "mcp-server", "app-server", "app", "completion", "sandbox",
    "debug", "apply", "a", "cloud", "features", "doctor", "update", "help",
];

/// Codex's home: `LUNEO_CODEX_HOME` (tests), else `CODEX_HOME`, else `~/.codex`; a guest only sees
/// a test directory, never the user's Codex.
pub fn dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("LUNEO_CODEX_HOME") {
        return Some(PathBuf::from(d));
    }
    if crate::guest() {
        return None;
    }
    if let Some(d) = std::env::var_os("CODEX_HOME").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex"))
}

/// What one rollout said when last read: its size and mtime, the phase and the detail.
#[derive(Default)]
pub struct Cache {
    files: HashMap<PathBuf, ((u64, i64), Phase, Detail)>,
}

/// The running Codex sessions, for agents::scan (which sorts, keeps details and toasts).
pub fn sessions(app: &mut App, windows: &HashMap<i64, String>) -> Vec<Session> {
    let Some(home) = dir().filter(|d| d.is_dir()) else { return Vec::new() };
    let sessions_dir = home.join("sessions");
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for pid in processes() {
        let file = rollout_of(pid, &sessions_dir);
        let (phase, detail) = match &file {
            Some(f) => read_cached(&mut app.core.agents.codex, f),
            None => (Phase::Other, Detail::default()),
        };
        if let Some(f) = &file {
            seen.push(f.clone());
        }
        let id = file.as_deref().map(session_id).unwrap_or_default();
        let old = app.core.agents.list.iter().find(|s| s.pid == pid && s.agent == Agent::Codex);
        let since = match old {
            Some(o) if o.phase == phase && o.session_id == id => o.since,
            _ => super::now_ms(),
        };
        let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let started = std::fs::metadata(format!("/proc/{pid}"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let dir = super::short(&cwd);
        out.push(Session {
            agent: Agent::Codex,
            pid,
            name: super::project(&dir).to_string(),
            dir,
            phase,
            since,
            started,
            window: super::window_of(pid, windows),
            transcript: None,
            session_id: id,
            detail,
        });
    }
    app.core.agents.codex.files.retain(|f, _| seen.contains(f));
    out
}

/// Interactive codex processes of this user.
fn processes() -> Vec<i64> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return v };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i64>().ok()) else { continue };
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if comm.trim() != "codex" {
            continue;
        }
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(format!("/proc/{pid}")).ok().map(|m| m.uid()) != Some(uid) {
            continue;
        }
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let args: Vec<String> = cmd.split(|b| *b == 0).skip(1).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        if interactive(&args) {
            v.push(pid);
        }
    }
    v
}

/// `codex`, `codex "fix it"`, `codex resume`, `codex -m o4`: yes; `codex exec …`, `codex mcp-server`: no.
fn interactive(args: &[String]) -> bool {
    !args.iter().find(|a| !a.starts_with('-')).is_some_and(|a| NOT_INTERACTIVE.contains(&a.as_str()))
}

/// The rollout `pid` has open under `sessions` (the newest, if several).
fn rollout_of(pid: i64, sessions: &Path) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?.flatten() {
        let Ok(target) = std::fs::read_link(e.path()) else { continue };
        let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !target.starts_with(sessions) || !name.starts_with("rollout-") || !name.ends_with(".jsonl") {
            continue;
        }
        let t = std::fs::metadata(&target).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
            best = Some((t, target));
        }
    }
    best.map(|(_, p)| p)
}

/// "rollout-2026-12-21T10-00-00-<uuid>.jsonl" → the uuid (the file stem if it doesn't parse).
fn session_id(p: &Path) -> String {
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    // The uuid is the last five dash-separated groups.
    let parts: Vec<&str> = stem.split('-').collect();
    if parts.len() >= 5 { parts[parts.len() - 5..].join("-") } else { stem.to_string() }
}

/// Phase and detail of a rollout, read again only when its size or mtime changed.
fn read_cached(cache: &mut Cache, f: &Path) -> (Phase, Detail) {
    let stamp = std::fs::metadata(f).map_or((0, 0), |m| {
        use std::os::unix::fs::MetadataExt;
        (m.len(), m.mtime_nsec() + m.mtime() * 1_000_000_000)
    });
    if let Some((s, p, d)) = cache.files.get(f)
        && *s == stamp
    {
        return (*p, d.clone());
    }
    let (p, d) = read(f);
    cache.files.insert(f.to_path_buf(), (stamp, p, d.clone()));
    (p, d)
}

fn read(f: &Path) -> (Phase, Detail) {
    let Ok(mut file) = std::fs::File::open(f) else { return (Phase::Other, Detail::default()) };
    let len = file.metadata().map_or(0, |m| m.len());
    if len > TAIL && file.seek(SeekFrom::Start(len - TAIL)).is_err() {
        return (Phase::Other, Detail::default());
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return (Phase::Other, Detail::default());
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if len > TAIL {
        lines.next();
    }
    parse(lines)
}

/// Rollout lines (oldest first): the newest turn event decides the phase, open tool calls the
/// activity.
fn parse<'a>(lines: impl Iterator<Item = &'a str>) -> (Phase, Detail) {
    let mut phase = Phase::Other;
    let mut d = Detail::default();
    // Tool calls without their output yet, oldest first: (call_id, (tool, target)).
    let mut open: Vec<(String, (String, String))> = Vec::new();
    for line in lines {
        let Ok(v) = serde_json::from_str::<Json>(line) else { continue };
        let p = &v["payload"];
        let kind = p["type"].as_str().unwrap_or("");
        match (v["type"].as_str().unwrap_or(""), kind) {
            ("event_msg", "task_started" | "turn_started") => {
                phase = Phase::Working;
                open.clear();
            }
            ("event_msg", "task_complete" | "turn_complete" | "turn_aborted") => {
                phase = Phase::Done;
                open.clear();
            }
            ("event_msg", "token_count") => {
                let info = &p["info"];
                if let Some(n) = info["last_token_usage"]["input_tokens"].as_u64().filter(|n| *n > 0) {
                    d.context = n;
                }
                if let Some(w) = info["model_context_window"].as_u64() {
                    d.window = w;
                }
            }
            ("response_item", "message") if p["role"] == "assistant" => {
                let text: String = p["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.trim().is_empty() {
                    d.last = super::first_lines(text.trim(), 400);
                }
            }
            ("response_item", "function_call" | "custom_tool_call" | "local_shell_call") => {
                let id = p["call_id"].as_str().unwrap_or("").to_string();
                open.push((id, call(p)));
            }
            ("response_item", k) if k.ends_with("_output") => {
                let id = p["call_id"].as_str().unwrap_or("");
                open.retain(|(o, _)| o != id);
            }
            _ => {}
        }
    }
    d.activity = if phase == Phase::Working { open.pop().map(|(_, a)| a) } else { None };
    (phase, d)
}

/// (tool, target) of a tool call: the command of a shell call, else its first string argument.
fn call(p: &Json) -> (String, String) {
    if p["type"] == "local_shell_call" {
        let cmd = p["action"]["command"].as_array().map(|a| a.iter().filter_map(Json::as_str).collect::<Vec<_>>().join(" "));
        return ("shell".into(), super::first_lines(&cmd.unwrap_or_default(), 160));
    }
    let name = p["name"].as_str().unwrap_or("tool").to_string();
    let args = match &p["arguments"] {
        Json::String(s) => serde_json::from_str::<Json>(s).unwrap_or(Json::String(s.clone())),
        a => a.clone(),
    };
    let target = match &args {
        Json::Object(o) => ["cmd", "command", "path", "url", "query"]
            .iter()
            .find_map(|k| match &o.get(*k) {
                Some(Json::String(s)) => Some(s.clone()),
                Some(Json::Array(a)) => Some(a.iter().filter_map(Json::as_str).collect::<Vec<_>>().join(" ")),
                _ => None,
            })
            .or_else(|| o.values().find_map(|v| v.as_str().map(str::to_string)))
            .unwrap_or_default(),
        Json::String(s) => s.clone(),
        _ => p["input"].as_str().unwrap_or("").to_string(),
    };
    let target = if target.is_empty() { p["input"].as_str().unwrap_or("").to_string() } else { target };
    (name, super::first_lines(&target, 160))
}

/// Paths whose changes mean a Codex session may have moved on (agents::start watches them).
pub fn watched() -> Vec<PathBuf> {
    dir().filter(|d| d.is_dir()).into_iter().collect()
}

/// A Codex session is working: scan again soon (its rollout lies in a dated folder).
pub fn working(app: &App) -> bool {
    app.core.agents.list.iter().any(|s| s.agent == Agent::Codex && s.phase == Phase::Working)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_a_turn() {
        let lines = [
            r#"{"timestamp":"t","type":"session_meta","payload":{"id":"u","cwd":"/home/user/p"}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"task_started","turn_id":"1"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Running the tests."}]}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cargo test\"}","call_id":"c1"}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":5000,"cached_input_tokens":4000},"model_context_window":272000}}}"#,
        ];
        let (p, d) = parse(lines.into_iter());
        assert_eq!(p, Phase::Working);
        assert_eq!(d.activity, Some(("exec_command".into(), "cargo test".into())));
        assert_eq!(d.last, "Running the tests.");
        assert_eq!((d.context, d.window), (5000, 272000));
        let more = [
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"ok"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"local_shell_call","call_id":"c2","action":{"type":"exec","command":["git","push"]}}}"#,
        ];
        let (_, d) = parse(lines.into_iter().chain(more));
        assert_eq!(d.activity, Some(("shell".into(), "git push".into())));
        let end = [r#"{"timestamp":"t","type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Done."}}"#];
        let (p, d) = parse(lines.into_iter().chain(more).chain(end));
        assert_eq!((p, d.activity), (Phase::Done, None));
        // Before the first turn: running, nothing known.
        assert_eq!(parse(lines[..1].iter().copied()).0, Phase::Other);
    }

    #[test]
    fn tells_interactive_runs() {
        let a = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert!(interactive(&a("")));
        assert!(interactive(&a("--full-auto fix")));
        assert!(interactive(&a("resume --last")));
        assert!(!interactive(&a("exec hello")));
        assert!(!interactive(&a("mcp-server")));
        assert_eq!(
            session_id(Path::new("/x/rollout-2026-12-21T10-00-00-5973b6c0-94b8-487b-a530-2aeb6098ae0e.jsonl")),
            "5973b6c0-94b8-487b-a530-2aeb6098ae0e"
        );
    }
}
