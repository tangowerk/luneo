//! Frecency for palette entries: how often and how recently an entry was chosen, persisted as
//! JSON in `$XDG_STATE_HOME/luneo/frecency.json`. Keys are `kind:id` (`app:firefox.desktop`).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::items::unix_now;

/// Entries kept; the lowest scores are dropped beyond this.
const MAX: usize = 800;

/// Keys of what was chosen for a query: `pick:QUERY` + tab + the entry's key.
const PICK: &str = "pick:";

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
struct Use {
    n: u32,
    last: u64,
}

#[derive(Default)]
pub struct Frecency {
    path: Option<PathBuf>,
    map: HashMap<String, Use>,
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("luneo/frecency.json")
}

/// Weight of a use by its age.
pub(crate) fn recency(age_s: u64) -> f32 {
    match age_s {
        0..3_600 => 4.0,
        3_600..86_400 => 2.0,
        86_400..604_800 => 1.0,
        604_800..2_592_000 => 0.5,
        _ => 0.25,
    }
}

impl Frecency {
    pub fn open(path: PathBuf) -> Frecency {
        let map = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Frecency { path: Some(path), map }
    }

    fn at(&self, key: &str, now: u64) -> f32 {
        self.map.get(key).map_or(0.0, |u| u.n.min(50) as f32 * recency(now.saturating_sub(u.last)))
    }

    /// Score of `key` now (0 = never used).
    pub fn score(&self, key: &str) -> f32 {
        self.at(key, unix_now())
    }

    /// Keys starting with `prefix` (prefix removed), with their use count and last use.
    pub fn uses(&self, prefix: &str) -> Vec<(String, u32, u64)> {
        self.map.iter().filter_map(|(k, u)| Some((k.strip_prefix(prefix)?.to_string(), u.n, u.last))).collect()
    }

    /// Remembers that `key` was chosen for `query`.
    pub fn picked(&mut self, query: &str, key: &str) {
        self.bump(&format!("{PICK}{query}\t{key}"));
    }

    /// What was chosen for `query` or a longer one that starts with it: (query, key, weight). The weight is 0 until
    /// the second choice: one may have been a slip.
    pub fn picks(&self, query: &str) -> Vec<(String, String, f32)> {
        let now = unix_now();
        self.map
            .iter()
            .filter_map(|(k, u)| {
                let (q, key) = k.strip_prefix(PICK)?.split_once('\t')?;
                let w = if u.n > 1 { u.n.min(50) as f32 * recency(now.saturating_sub(u.last)) } else { 0.0 };
                q.starts_with(query).then(|| (q.to_string(), key.to_string(), w))
            })
            .collect()
    }

    /// Forgets every use (Setup → Privacy). Returns how many keys were known.
    pub fn clear(&mut self) -> usize {
        let n = self.map.len();
        self.map.clear();
        self.save();
        n
    }

    pub fn bump(&mut self, key: &str) {
        let now = unix_now();
        let u = self.map.entry(key.to_string()).or_insert(Use { n: 0, last: now });
        u.n = u.n.saturating_add(1);
        u.last = now;
        if self.map.len() > MAX {
            let mut v: Vec<(String, f32)> = self.map.keys().map(|k| (k.clone(), self.at(k, now))).collect();
            v.sort_by(|a, b| a.1.total_cmp(&b.1));
            for (k, _) in v.into_iter().take(self.map.len() - MAX) {
                self.map.remove(&k);
            }
        }
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        if let Ok(data) = serde_json::to_vec(&self.map)
            && std::fs::write(&tmp, data).is_ok()
        {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_and_frequent_ranks_higher() {
        let mut f = Frecency::default();
        f.bump("a");
        f.bump("a");
        f.bump("b");
        assert!(f.score("a") > f.score("b"));
        assert_eq!(f.score("c"), 0.0);
        assert!(recency(10) > recency(100_000));
    }

    #[test]
    fn choices_count_from_the_second_on() {
        let mut f = Frecency::default();
        f.picked("pod", "app:podcasts");
        assert_eq!(f.picks("pod"), [("pod".to_string(), "app:podcasts".to_string(), 0.0)]);
        f.picked("pod", "app:podcasts");
        assert!(f.picks("po")[0].2 >= 1.0, "typed less than back then");
        assert!(f.picks("podc").is_empty());
    }
}
