//! The AI conversations on disk (B-208 step 3): one JSON file per conversation in
//! `$XDG_STATE_HOME/luneo/chats/` (0600), the current one named in `current`. The newest
//! [`KEEP`] stay; older ones go. Claude Code conversations resume by their session id; API
//! providers get the earlier questions and answers back as plain messages (no tool steps).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::mind::{Session, Step, Turn, unix_now};

/// Conversations kept (the newest by last change).
pub const KEEP: usize = 200;

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct StoredStep {
    pub effect: String,
    pub ok: bool,
    #[serde(default)]
    pub irreversible: bool,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct StoredTurn {
    pub ask: String,
    #[serde(default)]
    pub answer: String,
    #[serde(default)]
    pub steps: Vec<StoredStep>,
    #[serde(default)]
    pub error: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub at: u64,
    /// Written while the answer was still coming.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    /// Who answered ("provider · model"; empty in chats from before 2026-12-21).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Chat {
    pub id: String,
    pub created: u64,
    pub updated: u64,
    pub provider: String,
    pub model: String,
    /// Claude Code's session id (follow-ups resume it).
    #[serde(default)]
    pub claude: Option<String>,
    pub turns: Vec<StoredTurn>,
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
    });
    base.join("luneo/chats")
}

fn path(id: &str) -> PathBuf {
    dir().join(format!("{id}.json"))
}

/// A new conversation id: the time and a random tail ("20261220-171234-3f2a").
pub fn new_id() -> String {
    let now = chrono_like(unix_now());
    let mut b = [0u8; 2];
    // SAFETY: getrandom into a local buffer.
    unsafe { libc::getrandom(b.as_mut_ptr() as *mut libc::c_void, b.len(), 0) };
    format!("{now}-{:02x}{:02x}", b[0], b[1])
}

/// "YYYYMMDD-HHMMSS" in UTC for unix seconds `s` (no date crate here).
fn chrono_like(s: u64) -> String {
    let days = (s / 86_400) as i64;
    let rem = s % 86_400;
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

/// The id of the current conversation (None: a new one starts with the next question).
pub fn current() -> Option<String> {
    let s = std::fs::read_to_string(dir().join("current")).ok()?;
    let s = s.trim();
    (!s.is_empty() && path(s).exists()).then(|| s.to_string())
}

pub fn set_current(id: Option<&str>) {
    let _ = std::fs::create_dir_all(dir());
    write_private(&dir().join("current"), id.unwrap_or("").as_bytes());
}

pub fn load(id: &str) -> Option<Chat> {
    let s = std::fs::read_to_string(path(id)).ok()?;
    serde_json::from_str(&s).ok()
}

fn write_private(p: &std::path::Path, bytes: &[u8]) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = p.with_extension("tmp");
    let ok = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes))
        .is_ok();
    if ok {
        let _ = std::fs::rename(&tmp, p);
    }
}

/// Writes `chat` and drops the oldest beyond [`KEEP`].
pub fn save(chat: &Chat) {
    let _ = std::fs::create_dir_all(dir());
    let Ok(s) = serde_json::to_vec_pretty(chat) else { return };
    write_private(&path(&chat.id), &s);
    prune();
}

fn prune() {
    let Ok(rd) = std::fs::read_dir(dir()) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= KEEP {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in files.into_iter().skip(KEEP) {
        let _ = std::fs::remove_file(p);
    }
}

/// Every stored conversation, the newest change first.
pub fn list() -> Vec<Chat> {
    let Ok(rd) = std::fs::read_dir(dir()) else { return Vec::new() };
    let mut out: Vec<Chat> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
        .collect();
    out.sort_by(|a: &Chat, b: &Chat| b.updated.cmp(&a.updated).then_with(|| b.id.cmp(&a.id)));
    out
}

/// Deletes a stored conversation (the current one too: `current` then names none).
pub fn delete(id: &str) {
    if id.contains(['/', '.']) {
        return;
    }
    let _ = std::fs::remove_file(path(id));
    if current().is_none() {
        set_current(None);
    }
}

/// The stored form of a session's turns.
pub fn turns_of(s: &Session, old: &[StoredTurn]) -> Vec<StoredTurn> {
    s.turns
        .iter()
        .enumerate()
        .map(|(i, t)| StoredTurn {
            ask: t.ask.clone(),
            answer: t.answer.clone(),
            steps: t.steps.iter().map(|x| StoredStep { effect: x.effect.clone(), ok: x.ok, irreversible: x.irreversible }).collect(),
            error: t.error.clone(),
            open: !t.done,
            at: old.get(i).map_or_else(unix_now, |o| o.at),
            by: t.by.clone(),
        })
        .collect()
}

/// Display turns from stored ones (done, no timing).
pub fn display_turns(chat: &Chat) -> Vec<Turn> {
    chat.turns
        .iter()
        .map(|t| Turn {
            ask: t.ask.clone(),
            answer: t.answer.clone(),
            steps: t.steps.iter().map(|x| Step { effect: x.effect.clone(), ok: x.ok, irreversible: x.irreversible, output: None }).collect(),
            error: t.error.clone().or_else(|| t.open.then(|| "the AI service ended before the answer was complete".to_string())),
            done: true,
            by: t.by.clone(),
            ..Turn::default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::chrono_like;

    #[test]
    fn dates() {
        assert_eq!(chrono_like(0), "19700101-000000");
        // 2026-12-20 17:12:34 UTC
        assert_eq!(chrono_like(1_797_786_754), "20261220-171234");
    }
}
