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
//!   turn_context (`model`) at each turn; token_count (`info.last_token_usage.input_tokens`, `info.model_context_window`); response_item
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

use crate::{Detail, Phase, Session};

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

/// The running Codex sessions, for the scan.
pub fn sessions(old_list: &[Session], cache: &mut Cache) -> Vec<Session> {
    let Some(home) = dir().filter(|d| d.is_dir()) else { return Vec::new() };
    let sessions_dir = home.join("sessions");
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for pid in processes() {
        let file = rollout_of(pid, &sessions_dir);
        let started = crate::started(pid);
        let (phase, mut detail) = match &file {
            Some(f) => read_cached(cache, f),
            None => (Phase::Other, Detail::default()),
        };
        if let Some(f) = &file {
            seen.push(f.clone());
        }
        if detail.model.is_empty() {
            detail.model = std::fs::read_to_string(home.join("config.toml")).map(|t| starts_with(&t)).unwrap_or_default();
        }
        let id = file.as_deref().map(session_id).unwrap_or_default();
        let old = old_list.iter().find(|s| s.pid == pid && s.agent == "codex");
        let since = match old {
            Some(o) if o.phase == phase && o.session_id == id => o.since,
            Some(_) => crate::now_ms(),
            None => file.as_deref().map_or(started, crate::changed),
        };
        let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let dir = crate::short(&cwd);
        out.push(Session {
            agent: "codex",
            pid,
            terminal: 0,
            name: crate::project(&dir).to_string(),
            dir,
            phase,
            since,
            started,
            transcript: None,
            session_id: id,
            detail,
        });
    }
    cache.files.retain(|f, _| seen.contains(f));
    out
}

/// Interactive codex processes of this user.
fn processes() -> Vec<i64> {
    let mut v = Vec::new();
    for (pid, args) in crate::processes("codex") {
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

/// The model a new session gets: `model = "…"` at the top of config.toml, before the first table.
fn starts_with(config: &str) -> String {
    let top = config.lines().map(str::trim).take_while(|l| !l.starts_with('['));
    let value = top.filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "model").map(|(_, v)| v.trim());
    value.and_then(|v| v.strip_prefix('"')?.split('"').next()).unwrap_or("").to_string()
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
            ("turn_context", _) => {
                if let Some(m) = p["model"].as_str() {
                    d.model = m.to_string();
                }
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
                    d.last = crate::first_lines(text.trim(), 400);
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
        return ("shell".into(), crate::first_lines(&cmd.unwrap_or_default(), 160));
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
    (name, crate::first_lines(&target, 160))
}

/// Paths whose changes mean a Codex session may have moved on (watch.rs).
pub fn watched() -> Vec<PathBuf> {
    dir().filter(|d| d.is_dir()).into_iter().collect()
}

/// A Codex session is working: scan again soon (its rollout lies in a dated folder).
pub fn working(list: &[Session]) -> bool {
    list.iter().any(|s| s.agent == "codex" && s.phase == Phase::Working)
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
    fn finds_the_model() {
        let turn = r#"{"timestamp":"t","type":"turn_context","payload":{"cwd":"/p","model":"gpt-5"}}"#;
        assert_eq!(parse([turn].into_iter()).1.model, "gpt-5");
        assert_eq!(starts_with("# x\nmodel_provider = \"a\"\nmodel = \"gpt-5\" # best\n[profiles.x]\nmodel = \"o\""), "gpt-5");
        assert_eq!(starts_with("[profiles.x]\nmodel = \"o\""), "");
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
