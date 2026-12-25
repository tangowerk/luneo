//! Claude Code sessions: it keeps `~/.claude/sessions/<pid>.json` per running process with `status` busy / shell / waiting /
//! idle, written only when that changes. What a session does comes from its transcript, read on where it stopped.
//!
//! The formats are Claude Code's internal ones: unknown fields are ignored, a missing folder means no sessions.

use std::collections::HashMap;
use std::path::PathBuf;

use luneo_proto::claude::Limits;
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::{Detail, Phase, Session, comm, first_lines, ppid, proc_start, short};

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

/// Claude Code's folder (`$CLAUDE_CONFIG_DIR`, else `~/.claude`). A guest only sees its own CLAUDE_CONFIG_DIR, never the
/// user's real sessions.
fn base() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return Some(PathBuf::from(d));
    }
    if crate::guest() {
        return None;
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude"))
}

pub fn dir() -> Option<PathBuf> {
    base().map(|d| d.join("sessions"))
}

fn phase(s: &str) -> Phase {
    match s {
        "busy" => Phase::Working,
        "shell" => Phase::Background,
        "waiting" => Phase::NeedsYou,
        "idle" => Phase::Done,
        _ => Phase::Other,
    }
}

/// The session a `claude` process with these arguments only shows: Claude Code runs it in a daemon of its own then
/// (`kind` "bg"), away from the terminal. The start of the session's id.
fn attached(args: &[String]) -> Option<&str> {
    match args {
        [cmd, id, ..] if cmd == "attach" && id.len() >= 8 => Some(id),
        _ => None,
    }
}

/// The running sessions; what was read of a transcript is kept from `old`. True: some run apart from a terminal.
pub fn sessions(old: &[Session]) -> (Vec<Session>, bool) {
    let mut v = Vec::new();
    // Looked up when the first session needs it.
    let mut shown: Option<Vec<(i64, Vec<String>)>> = None;
    for e in dir().and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(f) = std::fs::read_to_string(&p).ok().and_then(|s| serde_json::from_str::<File>(&s).ok()) else { continue };
        // Alive and the same process (pids are reused).
        if f.pid <= 0 || (!f.proc_start.is_empty() && proc_start(f.pid).as_deref() != Some(f.proc_start.as_str())) {
            continue;
        }
        let terminal = match f.kind.as_str() {
            "" | "interactive" => 0,
            // One no terminal shows is no session of the user's desk.
            "bg" => {
                let l = shown.get_or_insert_with(|| crate::processes("claude"));
                match l.iter().find(|(_, a)| attached(a).is_some_and(|id| f.session_id.starts_with(id))) {
                    Some((p, _)) => *p,
                    None => continue,
                }
            }
            _ => continue,
        };
        // luneo's own Claude Code (the panel's AI and its warm spare) is no agent of the user.
        if ppid(f.pid).is_some_and(|p| comm(p) == "luneod") {
            continue;
        }
        let was = old.iter().find(|o| o.agent == "claude" && o.pid == f.pid && o.session_id == f.session_id);
        let said = was.and_then(|o| o.transcript.clone()).or_else(|| transcript_of(&f.session_id));
        v.push(Session {
            agent: "claude",
            transcript: said.clone(),
            detail: was.map(|o| o.detail.clone()).unwrap_or_default(),
            pid: f.pid,
            terminal,
            name: if f.name.is_empty() { format!("claude {}", f.pid) } else { f.name },
            dir: short(&f.cwd),
            // Before the first prompt nothing is done yet.
            phase: match phase(&f.status) {
                Phase::Done if said.is_none() => Phase::Other,
                p => p,
            },
            since: if f.status_at > 0 { f.status_at } else { f.updated_at },
            started: f.started_at,
            session_id: f.session_id,
        });
    }
    (v, shown.is_some())
}

/// `~/.claude/projects/<dir>/<session id>.jsonl` (the folder's name is Claude Code's mangled cwd).
fn transcript_of(id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains('/') {
        return None;
    }
    std::fs::read_dir(base()?.join("projects")).ok()?.flatten().map(|e| e.path().join(format!("{id}.jsonl"))).find(|p| p.is_file())
}

/// The subscription's limits, as Claude Code's status line last told them (luneo's command keeps them; none: it is off).
pub fn limits() -> Vec<Json> {
    let l: Option<Limits> = std::fs::read_to_string(luneo_proto::claude::limits_path()).ok().and_then(|t| serde_json::from_str(&t).ok());
    l.map(|l| of_limits(&l)).into_iter().collect()
}

fn of_limits(l: &Limits) -> Json {
    let one = |name: &str, w: Option<luneo_proto::claude::Window>| json!({ "name": name, "used": w.map(|w| w.used), "resets_at": w.map(|w| w.resets_at) });
    json!({ "agent": "claude", "updated": l.updated, "windows": [one("5 hours", l.five_hour), one("Week", l.seven_day)] })
}

/// Just started: its status line hasn't told the model yet.
pub fn fresh(s: &Session) -> bool {
    s.detail.model.is_empty() && crate::now_ms().saturating_sub(s.started) < 60_000
}

/// Bytes read from the end of a transcript.
const TAIL: u64 = 256 * 1024;

/// Reads the transcripts that grew on.
pub fn details(list: &mut [Session]) {
    fn kept<T: serde::de::DeserializeOwned>(p: PathBuf) -> HashMap<String, T> {
        std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }
    let windows: HashMap<String, u64> = kept(luneo_proto::claude::context_path());
    let models: HashMap<String, String> = kept(luneo_proto::claude::models_path());
    for s in list.iter_mut().filter(|s| s.agent == "claude") {
        s.detail.window = windows.get(&s.session_id).copied().unwrap_or(0);
        // The status line knows it before the first answer and right after a change.
        if let Some(m) = models.get(&s.session_id) {
            s.detail.model = m.clone();
        }
        // The first prompt makes it.
        if s.transcript.is_none() {
            s.transcript = transcript_of(&s.session_id);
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
        (d.stamp, d.window) = (stamp, s.detail.window);
        if let Some(m) = models.get(&s.session_id) {
            d.model = m.clone();
        }
        s.detail = d;
    }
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
        let blocks = v["message"]["content"].as_array().cloned().unwrap_or_default();
        match v["type"].as_str() {
            Some("assistant") => {
                // "<synthetic>": Claude Code's own words, no model's.
                if let Some(m) = v["message"]["model"].as_str().filter(|m| !m.starts_with('<')) {
                    d.model = m.to_string();
                }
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
fn short_tool(name: &str) -> String {
    match name.strip_prefix("mcp__") {
        Some(rest) => rest.replacen("__", ":", 1),
        None => name.to_string(),
    }
}

/// What a tool call works on, one line.
fn tool_target(name: &str, input: &Json) -> String {
    let s = match name {
        "Bash" => input["description"].as_str().filter(|d| !d.is_empty()).or(input["command"].as_str()).unwrap_or("").to_string(),
        "Read" | "Edit" | "Write" | "NotebookEdit" => short(input["file_path"].as_str().or(input["notebook_path"].as_str()).unwrap_or("")),
        "Grep" | "Glob" => input["pattern"].as_str().unwrap_or("").to_string(),
        "WebFetch" => input["url"].as_str().unwrap_or("").to_string(),
        "WebSearch" => input["query"].as_str().unwrap_or("").to_string(),
        "Agent" | "Task" => input["description"].as_str().unwrap_or("").to_string(),
        _ => input.get("op").and_then(Json::as_str).unwrap_or("").to_string(),
    };
    first_lines(&s, 160).replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_for_the_window() {
        let l = Limits { five_hour: None, seven_day: Some(luneo_proto::claude::Window { used: 65.0, resets_at: 9 }), updated: 5 };
        let v = of_limits(&l);
        assert_eq!((&v["agent"], &v["windows"][0]["used"], &v["windows"][1]["used"]), (&json!("claude"), &Json::Null, &json!(65.0)));
    }

    #[test]
    fn phases() {
        assert_eq!(phase("busy"), Phase::Working);
        assert_eq!(phase("shell"), Phase::Background);
        assert_eq!(phase("waiting"), Phase::NeedsYou);
        assert_eq!(phase("idle"), Phase::Done);
        assert_eq!(phase("new"), Phase::Other);
    }

    #[test]
    fn transcript_reads_on_where_it_stopped() {
        use std::io::Write;
        let p = std::env::temp_dir().join(format!("luneo-transcript-{}.jsonl", std::process::id()));
        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo build"}}]}}"#;
        let done = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#;
        std::fs::write(&p, format!("{call}\n")).unwrap();
        let mut d = Detail::default();
        read_detail(&p, &mut d).unwrap();
        assert_eq!(d.activity.as_ref().map(|a| a.0.as_str()), Some("Bash"));
        // Half a line: not parsed yet.
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(&done.as_bytes()[..20]).unwrap();
        read_detail(&p, &mut d).unwrap();
        assert!(d.activity.is_some());
        f.write_all(&done.as_bytes()[20..]).unwrap();
        f.write_all(b"\n").unwrap();
        read_detail(&p, &mut d).unwrap();
        assert_eq!(d.activity, None);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn transcript_detail() {
        let lines = [
            r#"{"type":"assistant","gitBranch":"main","message":{"model":"claude-opus-5-6","content":[{"type":"text","text":"Build is green."}],"usage":{"input_tokens":2,"cache_read_input_tokens":1000,"cache_creation_input_tokens":8}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Bash","input":{"command":"cargo test","description":"Run tests"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"mcp__luneo__screen","input":{"op":"capture"}}]}}"#,
        ];
        let d = parse_detail(lines.into_iter());
        assert_eq!(d.activity, Some(("luneo:screen".into(), "capture".into())));
        assert_eq!((d.last.as_str(), d.context, d.model.as_str()), ("Build is green.", 1010, "claude-opus-5-6"));
    }

    #[test]
    fn terminal_that_shows_a_session() {
        let a = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(attached(&a(&["attach", "3e2208d0"])), Some("3e2208d0"));
        assert_eq!(attached(&a(&["attach", ""])), None, "would fit every session");
        assert_eq!((attached(&a(&["--continue"])), attached(&[])), (None, None));
    }

    #[test]
    fn reads_session_file() {
        let s = r#"{"pid":11132,"sessionId":"x","cwd":"/home/user/p","name":"p-7a","status":"waiting","statusUpdatedAt":5,"procStart":"159054","kind":"interactive","extra":[1]}"#;
        let f: File = serde_json::from_str(s).unwrap();
        assert_eq!((f.pid, f.status.as_str(), f.status_at, f.proc_start.as_str()), (11132, "waiting", 5, "159054"));
    }
}
