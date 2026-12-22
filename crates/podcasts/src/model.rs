//! What luneo-pod sends, and how times read.

use serde::Deserialize;

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Ep {
    pub id: i64,
    pub feed: i64,
    pub title: String,
    pub podcast: String,
    pub ts: i64,
    pub secs: i64,
    pub pos: f64,
    pub heard: bool,
    pub new: bool,
    /// Downloaded.
    pub file: bool,
    pub cover: String,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Feed {
    pub id: i64,
    pub title: String,
    pub author: String,
    pub about: String,
    pub link: String,
    pub cover: String,
    pub error: String,
    pub sub: bool,
    pub count: usize,
    /// New episodes.
    pub new: i64,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Lists {
    pub feeds: Vec<Feed>,
    pub started: Vec<Ep>,
    pub fresh: Vec<Ep>,
    pub queue: Vec<Ep>,
    pub downloads: Vec<Ep>,
    /// (episode, 0–1)
    pub loading: Vec<(i64, f64)>,
    pub fetching: usize,
    pub dir: std::path::PathBuf,
}

/// An episode's page.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Details {
    #[serde(flatten)]
    pub ep: Ep,
    pub notes: String,
    pub links: Vec<(usize, usize, String)>,
    pub chapters: Vec<(f64, String)>,
    pub transcript: bool,
    pub link: String,
}

/// A podcast in the directory.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Found {
    pub url: String,
    pub title: String,
    pub author: String,
    pub genre: String,
    pub count: Option<i64>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Playing {
    pub id: Option<i64>,
    pub feed: i64,
    pub title: String,
    pub podcast: String,
    pub cover: String,
    pub pos: f64,
    pub secs: f64,
    pub paused: bool,
    pub buffering: bool,
    pub next: bool,
    pub silence: bool,
}

impl Details {
    /// The chapter at `pos`.
    pub fn chapter(&self, pos: f64) -> Option<usize> {
        self.chapters.iter().rposition(|c| c.0 <= pos + 0.3)
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// "4:05" or "1:02:05".
pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as i64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// "58 min" or "1 h 12 min".
pub fn length(secs: i64) -> String {
    let m = (secs + 30) / 60;
    match (m / 60, m % 60) {
        (0, 0) => format!("{secs} s"),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

fn tm(ts: i64) -> libc::tm {
    // SAFETY: localtime_r fills the struct it is given.
    unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&ts, &mut t);
        t
    }
}

/// "today", "yesterday", "Tue", "9 Dec", "9 Dec 2024".
pub fn day(ts: i64, now: i64) -> String {
    const D: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    if ts <= 0 {
        return String::new();
    }
    let (t, n) = (tm(ts), tm(now));
    let midnight = now - (n.tm_hour * 3600 + n.tm_min * 60 + n.tm_sec) as i64;
    if ts >= midnight {
        return "today".into();
    }
    if ts >= midnight - 86400 {
        return "yesterday".into();
    }
    if ts >= midnight - 6 * 86400 {
        return D[t.tm_wday.clamp(0, 6) as usize].into();
    }
    let d = format!("{} {}", t.tm_mday, M[t.tm_mon.clamp(0, 11) as usize]);
    if t.tm_year == n.tm_year { d } else { format!("{d} {}", t.tm_year + 1900) }
}

/// An address the user typed or pasted instead of a name.
pub fn address(q: &str) -> Option<String> {
    let q = q.trim();
    if q.contains(char::is_whitespace) {
        return None;
    }
    if q.starts_with("https://") || q.starts_with("http://") {
        return Some(q.into());
    }
    let q = q.strip_prefix("feed://").or(q.strip_prefix("pcast://")).unwrap_or(q);
    let host = q.split('/').next().unwrap_or("");
    (q.contains('/') && host.contains('.') && !host.starts_with('.') && !host.ends_with('.')).then(|| format!("https://{q}"))
}

/// Letters as one types them: small, without apostrophes ("c't" is found by "ct").
fn plain(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '\'' | '’' | '‘' | '`')).flat_map(char::to_lowercase).collect()
}

/// Whether `title` contains what was typed.
pub fn has(title: &str, typed: &str) -> bool {
    plain(title).contains(plain(typed).trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_addresses() {
        assert_eq!((clock(65.9).as_str(), clock(3725.0).as_str()), ("1:05", "1:02:05"));
        assert_eq!((length(12).as_str(), length(3480).as_str(), length(4320).as_str(), length(7200).as_str()), ("12 s", "58 min", "1 h 12 min", "2 h"));
        assert_eq!(address("space news"), None);
        assert_eq!(address("U.S."), None);
        assert_eq!(address("example.com/feed").as_deref(), Some("https://example.com/feed"));
        assert_eq!(address(" https://example.com ").as_deref(), Some("https://example.com"));
        let n = now();
        assert_eq!(day(n, n), "today");
        assert!(day(n - 400 * 86400, n).split(' ').count() == 3);
    }

    #[test]
    fn typed_names_match_without_apostrophes() {
        assert!(has("c't 4004 – der c't-3003-Podcast", "ct 4004 "));
        assert!(has("C’est la vie", "c'est"));
        assert!(!has("C&Whit Podcast", "ct 4004"));
    }
}
