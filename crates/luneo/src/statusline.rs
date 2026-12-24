//! `luneo claude-statusline`: Claude Code's status line command (B-096). Reads the session JSON
//! from stdin, keeps the subscription limits (`rate_limits`) for luneod's gauges in a state file
//! (written only when they change), then prints a status line: the output of the user's own
//! status line command if luneo replaced one (it gets the same stdin), else model and folder.

use std::io::{Read, Write};
use std::process::{Command, ExitCode, Stdio};

use luneo_proto::claude::{self, Limits};
use serde_json::Value;

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Replaces `path` atomically. Every Claude Code session runs this command: each writes its own
/// temporary file (pid in the name), so two sessions never write into one.
fn replace(path: &std::path::Path, text: &str) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn save(new: &Limits) {
    let path = claude::limits_path();
    let old: Option<Limits> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok());
    // Same values: only refresh the time stamp once a minute (luneod shows how old they are).
    if let Some(o) = &old
        && o.five_hour == new.five_hour
        && o.seven_day == new.seven_day
        && new.updated - o.updated < 60
    {
        return;
    }
    replace(&path, &serde_json::to_string(new).unwrap_or_default());
}

/// Remembers the session's context window (written only when it is new or changed; the file keeps
/// the 64 sessions updated most recently).
fn save_context(v: &Value) {
    let (Some(sid), Some(model_size)) = (v["session_id"].as_str(), v.pointer("/context_window/context_window_size").and_then(Value::as_u64))
    else {
        return;
    };
    // Claude Code compacts at its own window (400k for 1M models, set by the server), and
    // used_percentage counts against that one: derive it (rounded to 50k) once there is enough
    // to go by, else keep the model's size.
    let used = v.pointer("/context_window/used_percentage").and_then(Value::as_f64).unwrap_or(0.0);
    let cw = &v["context_window"]["current_usage"];
    let tokens: u64 = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].iter().filter_map(|k| cw[*k].as_u64()).sum();
    let size = if used >= 10.0 && tokens > 0 {
        let eff = tokens as f64 * 100.0 / used;
        (((eff / 50_000.0).round() as u64) * 50_000).clamp(50_000, model_size)
    } else {
        model_size
    };
    keep(claude::context_path(), sid, Value::from(size));
}

/// Remembers the session's model, the same way.
fn save_model(v: &Value) {
    if let (Some(sid), Some(id)) = (v["session_id"].as_str(), v.pointer("/model/id").and_then(Value::as_str)) {
        keep(claude::models_path(), sid, Value::from(id));
    }
}

fn keep(path: std::path::PathBuf, sid: &str, v: Value) {
    let mut m: serde_json::Map<String, Value> =
        std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    if remember(&mut m, sid, v) {
        replace(&path, &Value::Object(m).to_string());
    }
}

/// Sets a session's value in the map (oldest update first); false when it was already so. An update moves the
/// session to the end, so the 64 kept are the ones updated most recently.
fn remember(m: &mut serde_json::Map<String, Value>, sid: &str, v: Value) -> bool {
    if m.get(sid) == Some(&v) {
        return false;
    }
    m.shift_remove(sid);
    while m.len() >= 64 {
        let Some(k) = m.keys().next().cloned() else { break };
        m.shift_remove(&k);
    }
    m.insert(sid.to_string(), v);
    true
}

/// The user's previous status line command, if luneo replaced one.
fn chained() -> Option<String> {
    let t = std::fs::read_to_string(claude::chain_path()).ok()?;
    let v: Value = serde_json::from_str(&t).ok()?;
    v.get("statusLine")?.get("command")?.as_str().map(str::to_string)
}

fn own_line(v: &Value) -> String {
    let model = v.pointer("/model/display_name").and_then(Value::as_str).unwrap_or("");
    let dir = v.pointer("/workspace/current_dir").or_else(|| v.get("cwd")).and_then(Value::as_str).unwrap_or("");
    let home = std::env::var("HOME").unwrap_or_default();
    let dir = match dir.strip_prefix(&home) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => dir.to_string(),
    };
    [model, dir.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ")
}

pub fn run() -> ExitCode {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
    if let Some(mut l) = Limits::from_status(&v) {
        l.updated = now();
        save(&l);
    }
    save_context(&v);
    save_model(&v);
    let line = match chained() {
        Some(cmd) => {
            let child = Command::new("sh").arg("-c").arg(&cmd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
            match child {
                Ok(mut c) => {
                    if let Some(mut si) = c.stdin.take() {
                        let _ = si.write_all(input.as_bytes());
                    }
                    c.wait_with_output().map(|o| String::from_utf8_lossy(&o.stdout).trim_end().to_string()).unwrap_or_default()
                }
                Err(_) => own_line(&v),
            }
        }
        None => own_line(&v),
    };
    println!("{line}");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_map_keeps_the_recently_updated() {
        let mut m = serde_json::Map::new();
        for i in 0..64 {
            assert!(remember(&mut m, &format!("s{i}"), Value::from(1)));
        }
        assert!(!remember(&mut m, "s0", Value::from(1)), "unchanged: no write");
        assert!(remember(&mut m, "s0", Value::from(2)), "s0 updated: now the newest");
        assert!(remember(&mut m, "new", Value::from(1)));
        assert_eq!(m.len(), 64);
        assert!(m.contains_key("s0") && !m.contains_key("s1"), "the least recently updated went");
        assert_eq!(m.keys().last().map(String::as_str), Some("new"));
    }
}
