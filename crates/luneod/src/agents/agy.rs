//! agy (Antigravity CLI) sessions (B-189 step 3): luneo follows them without hooks.
//!
//! An interactive `agy` process keeps its conversation open: `<state>/conversations/<id>.db` and
//! `<state>/presence/<id>.lock` are among its file descriptors, so the process (and with it the
//! terminal) names the conversation. Its state, read-only (checked with agy 1.6.1, 2026-12-20):
//! - `conversation_summaries.db`, row of the conversation: `status` CASCADE_RUN_STATUS_RUNNING /
//!   _BUSY while it works, _IDLE when the turn is over; `step_count`.
//! - `conversations/<id>.db`, table `steps`: the newest step's `status` 9 (CORTEX_STEP_STATUS_WAITING)
//!   while a tool call waits for the user's approval (the summary still says RUNNING then).
//! - `brain/<id>/.system_generated/logs/transcript_full.jsonl`: steps as JSON lines, written live;
//!   a PLANNER_RESPONSE carries `tool_calls` [{name, args}], model text is in `content`, tokens in
//!   `input_tokens` / `cache_read_tokens`.
//!
//! Presence files of ended sessions stay behind: only open descriptors count.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value as Json;

use super::{Agent, Detail, Phase, Session};
use crate::app::App;

/// A step waiting for the user's approval (CORTEX_STEP_STATUS_WAITING).
const STEP_WAITING: i64 = 9;
/// Bytes read from the end of a transcript.
const TAIL: u64 = 128 * 1024;

/// agy's state directory: `LUNEO_AGY_DIR` (tests), else `~/.gemini/antigravity-cli`; a guest only
/// sees a test directory, never the user's agy.
pub fn dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("LUNEO_AGY_DIR") {
        return Some(PathBuf::from(d));
    }
    if crate::guest() {
        return None;
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".gemini/antigravity-cli"))
}

/// The running agy sessions, for agents::scan (which sorts, keeps details and toasts).
pub fn sessions(app: &App, windows: &HashMap<i64, String>) -> Vec<Session> {
    let Some(state) = dir().filter(|d| d.is_dir()) else { return Vec::new() };
    let mut out = Vec::new();
    for pid in processes() {
        let conv = conversation_of(pid, &state);
        let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let (phase, steps) = match &conv {
            Some(c) => phase_of(&state, c),
            None => (Phase::Other, 0),
        };
        let old = app.core.agents.list.iter().find(|s| s.pid == pid && s.agent == Agent::Agy);
        // A changed phase (or a new conversation) starts the clock again.
        let since = match old {
            Some(o) if o.phase == phase && o.session_id == conv.clone().unwrap_or_default() => o.since,
            _ => super::now_ms(),
        };
        let detail = match &conv {
            Some(c) if steps > 0 => detail_of(&state, c),
            _ => Detail::default(),
        };
        let started = std::fs::metadata(format!("/proc/{pid}"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let dir = super::short(&cwd);
        out.push(Session {
            agent: Agent::Agy,
            pid,
            name: super::project(&dir).to_string(),
            dir,
            phase,
            since,
            started,
            window: super::window_of(pid, windows),
            transcript: None,
            session_id: conv.unwrap_or_default(),
            detail,
        });
    }
    out
}

/// Interactive agy processes of this user (not `agy server`, `acp`, `mic-serve`, print mode).
fn processes() -> Vec<i64> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return v };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i64>().ok()) else { continue };
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if comm.trim() != "agy" {
            continue;
        }
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(format!("/proc/{pid}")).ok().map(|m| m.uid()) != Some(uid) {
            continue;
        }
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let args: Vec<String> = cmd.split(|b| *b == 0).skip(1).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let sub = args.iter().find(|a| !a.starts_with('-'));
        if matches!(sub.map(String::as_str), Some("server" | "acp" | "mic-serve" | "remote-control"))
            || args.iter().any(|a| matches!(a.as_str(), "-p" | "--print" | "--prompt"))
        {
            continue;
        }
        v.push(pid);
    }
    v
}

/// The conversation `pid` has open: its presence lock (the newest, if several).
fn conversation_of(pid: i64, state: &Path) -> Option<String> {
    let presence = state.join("presence");
    let mut best: Option<(std::time::SystemTime, String)> = None;
    for e in std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?.flatten() {
        let Ok(target) = std::fs::read_link(e.path()) else { continue };
        if target.parent() != Some(presence.as_path()) {
            continue;
        }
        let Some(id) = target.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".lock")) else { continue };
        let t = std::fs::metadata(&target).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
            best = Some((t, id.to_string()));
        }
    }
    best.map(|(_, id)| id)
}

fn open_ro(p: &Path) -> Option<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    let c = rusqlite::Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    c.busy_timeout(std::time::Duration::from_millis(150)).ok()?;
    Some(c)
}

/// The conversation's phase and its step count.
fn phase_of(state: &Path, conv: &str) -> (Phase, i64) {
    let row = open_ro(&state.join("conversation_summaries.db")).and_then(|c| {
        c.query_row("SELECT status, step_count FROM conversation_summaries WHERE conversation_id = ?1", [conv], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .ok()
    });
    let Some((status, steps)) = row else { return (Phase::Other, 0) };
    let waiting = || {
        open_ro(&state.join("conversations").join(format!("{conv}.db")))
            .and_then(|c| c.query_row("SELECT status FROM steps ORDER BY idx DESC LIMIT 1", [], |r| r.get::<_, i64>(0)).ok())
            == Some(STEP_WAITING)
    };
    let phase = match status.as_str() {
        "CASCADE_RUN_STATUS_RUNNING" | "CASCADE_RUN_STATUS_BUSY" if waiting() => Phase::NeedsYou,
        "CASCADE_RUN_STATUS_RUNNING" | "CASCADE_RUN_STATUS_BUSY" | "CASCADE_RUN_STATUS_CANCELING" => Phase::Working,
        "CASCADE_RUN_STATUS_IDLE" if steps > 0 => Phase::Done,
        _ => Phase::Other,
    };
    (phase, steps)
}

/// The last tool call, the model's last text and the context from the transcript's end.
fn detail_of(state: &Path, conv: &str) -> Detail {
    let p = state.join("brain").join(conv).join(".system_generated/logs/transcript_full.jsonl");
    let mut d = Detail::default();
    let Ok(mut f) = std::fs::File::open(&p) else { return d };
    let len = f.metadata().map_or(0, |m| m.len());
    if len > TAIL && f.seek(SeekFrom::Start(len - TAIL)).is_err() {
        return d;
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return d;
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if len > TAIL {
        lines.next();
    }
    parse(&mut d, lines);
    d
}

/// Transcript lines (oldest first) into `d`: the newest model step decides the activity.
fn parse<'a>(d: &mut Detail, lines: impl Iterator<Item = &'a str>) {
    for line in lines {
        let Ok(v) = serde_json::from_str::<Json>(line) else { continue };
        if v["source"] != "MODEL" {
            continue;
        }
        let calls = v["tool_calls"].as_array();
        d.activity = calls.and_then(|c| c.last()).map(|c| {
            let name = c["name"].as_str().unwrap_or("tool").to_string();
            let a = &c["args"];
            let target = ["CommandLine", "AbsolutePath", "TargetFile", "Url", "Query", "toolSummary"]
                .iter()
                .find_map(|k| a[*k].as_str())
                .or_else(|| a.as_object().and_then(|o| o.values().find_map(Json::as_str)))
                .unwrap_or("");
            (name, super::first_lines(target, 160))
        });
        if let Some(t) = v["content"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
            d.last = super::first_lines(t, 400);
        }
        let ctx = ["input_tokens", "cache_read_tokens"].iter().filter_map(|k| v[*k].as_u64()).sum::<u64>();
        if ctx > 0 {
            d.context = ctx;
        }
    }
}

/// Paths whose changes mean an agy session may have moved on (agents::start watches them).
pub fn watched() -> Vec<PathBuf> {
    let Some(d) = dir().filter(|d| d.is_dir()) else { return Vec::new() };
    vec![d.clone(), d.join("presence"), d.join("conversations")]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_last_tool_call_and_text() {
        let lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"do it"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Running the tests.","input_tokens":1200,"cache_read_tokens":800,"tool_calls":[{"name":"run_command","args":{"CommandLine":"cargo test","WaitMsBeforeAsync":0,"toolSummary":"tests"}}]}"#,
        ];
        let mut d = Detail::default();
        parse(&mut d, lines.into_iter());
        assert_eq!(d.activity, Some(("run_command".into(), "cargo test".into())));
        assert_eq!(d.last, "Running the tests.");
        assert_eq!(d.context, 2000);
        // A later answer without a tool call: nothing is pending.
        parse(&mut d, [r#"{"source":"MODEL","type":"PLANNER_RESPONSE","content":"Done."}"#].into_iter());
        assert_eq!(d.activity, None);
        assert_eq!(d.last, "Done.");
    }
}
