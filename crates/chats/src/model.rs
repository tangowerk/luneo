//! Chats and messages as luneo-wa sends them, and how they read as text.

use serde::Deserialize;

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Chat {
    pub id: String,
    pub name: String,
    pub group: bool,
    #[serde(rename = "self")]
    pub own: bool,
    pub last_ts: i64,
    pub preview: String,
    pub preview_mine: bool,
    pub unread: u32,
    pub muted: bool,
    pub pinned: bool,
    pub archived: bool,
}

impl Chat {
    pub fn title(&self) -> &str {
        if self.own { "You" } else { &self.name }
    }
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Msg {
    pub chat: String,
    pub id: String,
    pub ts: i64,
    pub mine: bool,
    pub sender: String,
    pub kind: String,
    pub text: String,
    pub secs: u32,
    pub size: Option<(u32, u32)>,
    pub media: bool,
    pub thumb: bool,
    pub status: u8,
    pub reaction: String,
    pub my_reaction: String,
    pub edited: bool,
    pub deleted: bool,
    pub transcript: String,
    pub wave: Vec<u8>,
    pub bytes: u64,
    pub pages: u64,
    /// The message it answers.
    pub quote: Option<Quote>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Quote {
    pub id: String,
    pub mine: bool,
    /// Its author in groups (empty for one's own and in 1:1 chats).
    pub sender: String,
    pub text: String,
}

impl Quote {
    /// Whose it is, in a chat called `chat`.
    pub fn who<'a>(&'a self, chat: &'a str) -> &'a str {
        if self.mine { "You" } else if self.sender.is_empty() { chat } else { &self.sender }
    }
}

impl Msg {
    pub fn picture(&self) -> bool {
        matches!(self.kind.as_str(), "image" | "sticker" | "video") && !self.deleted
    }

    pub fn sound(&self) -> bool {
        matches!(self.kind.as_str(), "voice" | "audio") && !self.deleted
    }

    /// The text of the bubble that can be selected and copied.
    pub fn words(&self) -> String {
        if self.deleted {
            return "🚫 deleted".into();
        }
        match self.kind.as_str() {
            "text" | "image" | "video" | "sticker" => self.text.clone(),
            "voice" | "audio" => self.transcript.clone(),
            "document" => self.text.clone(),
            "location" => format!("📍 {}", if self.text.is_empty() { "Location" } else { &self.text }),
            "contact" => format!("👤 {}", self.text),
            "poll" => format!("📊 {}", self.text),
            _ => self.text.clone(),
        }
    }

    /// What an answer to it quotes (luneo-wa makes the one that is sent).
    pub fn as_quote(&self) -> Quote {
        let w = self.words();
        let text = match self.kind.as_str() {
            "image" => format!("📷 {}", if w.is_empty() { "Photo" } else { &w }),
            "video" => format!("🎥 {}", if w.is_empty() { "Video" } else { &w }),
            "sticker" => "Sticker".into(),
            "voice" => format!("🎤 {}", dur(self.secs as f64)),
            "audio" => format!("🎵 Audio {}", dur(self.secs as f64)),
            "document" => format!("📄 {w}"),
            _ => w,
        };
        Quote { id: self.id.clone(), mine: self.mine, sender: self.sender.clone(), text }
    }

    /// One line about it, for copying several messages and for the AI.
    pub fn line(&self) -> String {
        let w = self.words();
        match self.kind.as_str() {
            _ if self.deleted => w,
            "image" => format!("[photo] {w}"),
            "video" => format!("[video] {w}"),
            "sticker" => "[sticker]".into(),
            "voice" | "audio" => format!("[voice message] {w}"),
            "document" => format!("[file] {w}"),
            _ => w,
        }
        .trim_end()
        .to_string()
    }
}

/// A hit of the text search.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Found {
    pub chat: String,
    pub id: String,
    pub ts: i64,
    pub mine: bool,
    pub sender: String,
    pub text: String,
    pub at: (usize, usize),
}

fn local(ts: i64) -> libc::tm {
    // SAFETY: localtime_r fills the struct it is given.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&ts, &mut tm);
        tm
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn hm(ts: i64) -> String {
    let t = local(ts);
    format!("{:02}:{:02}", t.tm_hour, t.tm_min)
}

pub fn date(ts: i64) -> String {
    let t = local(ts);
    format!("{:04}-{:02}-{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday)
}

/// Days since the epoch in local time.
pub fn day(ts: i64) -> i64 {
    (ts + local(ts).tm_gmtoff).div_euclid(86_400)
}

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The label over a day's messages.
pub fn day_label(ts: i64, now: i64) -> String {
    let t = local(ts);
    match day(now) - day(ts) {
        0 => "today".into(),
        1 => "yesterday".into(),
        2..=6 => DAYS[t.tm_wday as usize].into(),
        _ if local(now).tm_year == t.tm_year => format!("{} {} {}", &DAYS[t.tm_wday as usize][..3], t.tm_mday, MONTHS[t.tm_mon as usize]),
        _ => format!("{} {} {}", t.tm_mday, MONTHS[t.tm_mon as usize], t.tm_year + 1900),
    }
}

/// When, short, for the lists.
pub fn when(ts: i64, now: i64) -> String {
    let t = local(ts);
    match day(now) - day(ts) {
        _ if ts <= 0 => String::new(),
        ..=0 => hm(ts),
        1..=6 => DAYS[t.tm_wday as usize][..3].into(),
        _ => format!("{} {}", t.tm_mday, MONTHS[t.tm_mon as usize]),
    }
}

pub fn dur(secs: f64) -> String {
    let s = secs.round().max(0.0) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

pub fn bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{} KB", n / 1024),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// Byte ranges of the web links in a text.
pub fn links(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let w = word.trim_end();
        let lower = w.to_ascii_lowercase();
        let start = ["https://", "http://", "www."].iter().filter_map(|p| lower.find(p)).min();
        if let Some(s) = start
            // Inside a word only after an opening bracket or quote ("(https://…").
            && (s == 0 || w[..s].chars().all(|c| "([<\"'".contains(c)))
        {
            let mut e = w.len();
            while e > s {
                let ch = w[..e].chars().next_back().unwrap_or(' ');
                let unbalanced = ch == ')' && w[s..e].matches('(').count() < w[s..e].matches(')').count();
                if ".,;:!?\"'>]".contains(ch) || unbalanced {
                    e -= ch.len_utf8();
                } else {
                    break;
                }
            }
            let url = &lower[s..e];
            let body = url.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.");
            if body.contains('.') || url.starts_with("http") && !body.is_empty() {
                out.push((i + s, i + e));
            }
        }
        i += word.len();
    }
    out
}

/// A link as the browser takes it; None: not a web link.
pub fn web_url(link: &str) -> Option<String> {
    let l = link.to_ascii_lowercase();
    if l.starts_with("www.") {
        return Some(format!("https://{link}"));
    }
    (l.starts_with("http://") || l.starts_with("https://")).then(|| link.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(t: &str) -> Vec<&str> {
        links(t).into_iter().map(|(s, e)| &t[s..e]).collect()
    }

    #[test]
    fn finds_web_links_without_trailing_punctuation() {
        assert_eq!(found("Schau: https://example.org/a?b=1. Danke"), ["https://example.org/a?b=1"]);
        assert_eq!(found("(www.example.com/weg) und http://x.de, ok"), ["www.example.com/weg", "http://x.de"]);
        assert_eq!(found("https://de.wikipedia.org/wiki/Foo_(Bar)!"), ["https://de.wikipedia.org/wiki/Foo_(Bar)"]);
        assert_eq!(found("Grüße 👋 www.ä.de"), ["www.ä.de"]);
        assert!(found("file:///etc/passwd mailto:a@b.c www. http:// wwwfoo.de").is_empty());
        assert!(found("xhttps://example.org").is_empty());
        assert_eq!(web_url("WWW.x.de").as_deref(), Some("https://WWW.x.de"));
        assert_eq!(web_url("file:///etc/passwd"), None);
    }

    #[test]
    fn sizes_and_lengths() {
        assert_eq!((bytes(900), bytes(348_160), bytes(5_452_595)), ("900 B".into(), "340 KB".into(), "5.2 MB".into()));
        assert_eq!((dur(8.4), dur(75.0)), ("0:08".into(), "1:15".into()));
    }
}
