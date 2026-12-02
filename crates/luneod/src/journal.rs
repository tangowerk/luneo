//! Undo journal: reversible actions with their inverse, as append-only JSON lines in
//! `$XDG_STATE_HOME/luneo/journal.jsonl`.
//!
//! Records: `{"seq","t","action","inverse","key"}` (a later record with the same seq replaces
//! the earlier one: coalescing) and `{"undo":seq}`. The file is compacted when it grows past
//! [`MAX_BYTES`].

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use luneo_proto::Call;
use serde::{Deserialize, Serialize};

/// Same action on the same target within this window is one undo step.
pub const COALESCE: Duration = Duration::from_secs(2);
const MAX_BYTES: u64 = 1 << 20;
/// Entries kept when compacting.
const KEEP: usize = 500;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Entry {
    pub seq: u64,
    /// Unix time in ms of the last coalesced call.
    pub t: u64,
    pub action: Call,
    pub inverse: Call,
    /// Coalescing key, e.g. `audio.volume:output`.
    pub key: String,
}

#[derive(Deserialize)]
struct UndoRecord {
    undo: u64,
}

pub struct Journal {
    path: Option<PathBuf>,
    file: Option<File>,
    bytes: u64,
    /// Live entries (not undone), oldest first.
    entries: Vec<Entry>,
    next_seq: u64,
    /// Seq of the entry the last `record` wrote; only that one may coalesce.
    last_recorded: Option<u64>,
}

impl Default for Journal {
    /// In-memory journal (demo, tests).
    fn default() -> Self {
        Journal { path: None, file: None, bytes: 0, entries: Vec::new(), next_seq: 1, last_recorded: None }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("luneo").join("journal.jsonl")
}

impl Journal {
    /// Loads the journal (missing file: empty). Unreadable lines are skipped.
    pub fn open(path: PathBuf) -> Result<Journal, String> {
        let mut j = Journal { path: Some(path.clone()), ..Journal::default() };
        if let Ok(f) = File::open(&path) {
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                if let Ok(e) = serde_json::from_str::<Entry>(&line) {
                    j.next_seq = j.next_seq.max(e.seq + 1);
                    match j.entries.iter_mut().find(|x| x.seq == e.seq) {
                        Some(x) => *x = e,
                        None => j.entries.push(e),
                    }
                } else if let Ok(u) = serde_json::from_str::<UndoRecord>(&line) {
                    j.entries.retain(|x| x.seq != u.undo);
                }
            }
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        j.compact()?;
        Ok(j)
    }

    /// Rewrites the file with the live entries only.
    fn compact(&mut self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        if self.entries.len() > KEEP {
            self.entries.drain(..self.entries.len() - KEEP);
        }
        let mut text = String::new();
        for e in &self.entries {
            text.push_str(&serde_json::to_string(e).expect("entry serializes"));
            text.push('\n');
        }
        let tmp = path.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.bytes = text.len() as u64;
        self.file = Some(OpenOptions::new().append(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?);
        Ok(())
    }

    fn append(&mut self, line: String) {
        let Some(f) = &mut self.file else { return };
        if let Err(e) = writeln!(f, "{line}") {
            eprintln!("luneod: journal write failed: {e}");
            return;
        }
        self.bytes += line.len() as u64 + 1;
        if self.bytes > MAX_BYTES
            && let Err(e) = self.compact()
        {
            eprintln!("luneod: journal compaction failed: {e}");
        }
    }

    /// Records a reversible call. Within [`COALESCE`] of the previous record with the same
    /// key it is merged into it: the entry keeps the first inverse (the state before the series).
    pub fn record(&mut self, action: Call, inverse: Call, key: String) {
        let t = now_ms();
        if let Some(last) = self.entries.last_mut()
            && self.last_recorded == Some(last.seq)
            && last.key == key
            && t.saturating_sub(last.t) <= COALESCE.as_millis() as u64
        {
            last.t = t;
            last.action = action;
            let line = serde_json::to_string(last).expect("entry serializes");
            self.append(line);
            return;
        }
        let e = Entry { seq: self.next_seq, t, action, inverse, key };
        self.next_seq += 1;
        self.last_recorded = Some(e.seq);
        let line = serde_json::to_string(&e).expect("entry serializes");
        self.entries.push(e);
        self.append(line);
    }

    pub fn last(&self) -> Option<&Entry> {
        self.entries.last()
    }

    /// Removes the newest entry (after its inverse ran).
    pub fn pop(&mut self) -> Option<Entry> {
        let e = self.entries.pop()?;
        self.last_recorded = None;
        self.append(format!("{{\"undo\":{}}}", e.seq));
        Some(e)
    }

    /// Newest `limit` entries, oldest first.
    pub fn recent(&self, limit: usize) -> &[Entry] {
        &self.entries[self.entries.len().saturating_sub(limit)..]
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(v: i64) -> Call {
        Call { name: "audio.volume".into(), params: json!({ "value": v }) }
    }

    #[test]
    fn coalesces_and_survives_reload() {
        let dir = std::env::temp_dir().join(format!("luneo-journal-{}", std::process::id()));
        let path = dir.join("journal.jsonl");
        let _ = std::fs::remove_dir_all(&dir);
        {
            let mut j = Journal::open(path.clone()).unwrap();
            j.record(call(45), call(40), "audio.volume:output".into());
            j.record(call(50), call(45), "audio.volume:output".into());
            j.record(call(1), call(0), "config:osd.timeout_ms".into());
            assert_eq!(j.len(), 2);
            assert_eq!(j.entries[0].inverse, call(40));
            assert_eq!(j.entries[0].action, call(50));
            assert_eq!(j.pop().unwrap().key, "config:osd.timeout_ms");
            // After an undo nothing coalesces into the older entry.
            j.record(call(55), call(50), "audio.volume:output".into());
            assert_eq!(j.len(), 2);
        }
        let j = Journal::open(path).unwrap();
        assert_eq!(j.len(), 2);
        assert_eq!(j.entries[0].inverse, call(40));
        assert_eq!(j.entries[1].action, call(55));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
