//! Notification triage (B-060): every item is "needs you", "later" or "quiet", by rules only
//! (no AI call per notification). Quiet ones show no toast and fold into one line in the panel;
//! the feed lists needs-you first. A `[[notify.rule]]` with `triage = "…"` overrides.

use serde::Serialize;

use crate::items::{Item, Kind, Urgency};
use crate::notify::Level;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Triage {
    /// A person writes to you, something failed, an event is due, critical.
    Need,
    #[default]
    Later,
    /// Now playing, transfers done, low urgency, muted: no toast.
    Quiet,
}

impl Triage {
    pub fn parse(s: &str) -> Option<Triage> {
        match s.to_ascii_lowercase().as_str() {
            "need" | "needs" | "need you" | "important" => Some(Triage::Need),
            "later" | "normal" => Some(Triage::Later),
            "quiet" | "low" => Some(Triage::Quiet),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Triage::Need => "needs you",
            Triage::Later => "later",
            Triage::Quiet => "quiet",
        }
    }
}

/// Apps whose notifications are about what plays (quiet).
const MEDIA: [&str; 12] =
    ["spotify", "mpv", "vlc", "rhythmbox", "lollypop", "amberol", "elisa", "clementine", "strawberry", "audacious", "cmus", "music"];
/// Messengers and mail clients that bring messages from people (needs you).
const PEOPLE: [&str; 11] =
    ["signal", "telegram", "whatsapp", "element", "slack", "teams", "discord", "fractal", "dino", "gajim", "thunderbird"];
/// Words in a summary that mean something went wrong (needs you): stems (failed, errors …).
const FAILED: [&str; 8] = ["fail", "error", "crash", "fehlgeschlagen", "fehler", "abgestürzt", "denied", "broken"];
/// … and whole words only ("download" is no "down").
const FAILED_WORDS: [&str; 2] = ["down", "offline"];

/// The class of a notification as it arrives (no rule override).
pub fn classify(app_name: &str, summary: &str, category: Option<&str>, level: Level, transient: bool) -> Triage {
    if level == Level::Critical {
        return Triage::Need;
    }
    let app = app_name.to_lowercase();
    let cat = category.unwrap_or("").to_lowercase();
    if cat.starts_with("im") || cat.starts_with("call") || cat.contains("calendar") || cat.contains("alarm") || cat.contains("reminder") {
        return Triage::Need;
    }
    if cat.starts_with("transfer") || cat.starts_with("presence") || cat.starts_with("device") || cat.starts_with("network") {
        return Triage::Quiet;
    }
    if level == Level::Low || transient || MEDIA.iter().any(|m| app.contains(m)) {
        return Triage::Quiet;
    }
    let sum = summary.to_lowercase();
    let mut words = sum.split(|c: char| !c.is_alphanumeric());
    if words.any(|x| FAILED.iter().any(|w| x.starts_with(w)) || FAILED_WORDS.contains(&x)) {
        return Triage::Need;
    }
    if PEOPLE.iter().any(|p| app.contains(p)) && !cat.starts_with("email") {
        return Triage::Need;
    }
    if app.contains("calendar") || app.contains("kalender") || app.contains("evolution-alarm") {
        return Triage::Need;
    }
    Triage::Later
}

/// The class of any item in the feed: notifications carry theirs, luneo's own notices derive one.
pub fn of(it: &Item) -> Triage {
    if let Some(n) = &it.notif {
        return n.triage;
    }
    if it.id == super::digest::ID {
        return Triage::Need;
    }
    if it.kind == Kind::Needs || it.urgency == Urgency::Urgent {
        return Triage::Need;
    }
    // Agent sessions: waiting for an answer needs you; "is done" can wait.
    if it.source == "agents" {
        return if it.title.ends_with("needs you") { Triage::Need } else { Triage::Later };
    }
    Triage::Later
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(classify("Signal", "Anna", Some("im.received"), Level::Normal, false), Triage::Need);
        assert_eq!(classify("Signal", "Anna", None, Level::Normal, false), Triage::Need);
        assert_eq!(classify("Spotify", "Night Drive", None, Level::Normal, false), Triage::Quiet);
        assert_eq!(classify("Chrome", "CI failed on main", None, Level::Normal, false), Triage::Need);
        assert_eq!(classify("Build", "Release build finished", None, Level::Normal, false), Triage::Later);
        assert_eq!(classify("Firefox", "Download", Some("transfer.complete"), Level::Normal, false), Triage::Quiet);
        assert_eq!(classify("x", "y", None, Level::Low, false), Triage::Quiet);
        assert_eq!(classify("x", "y", None, Level::Critical, false), Triage::Need);
        assert_eq!(classify("Thunderbird", "Newsletter", Some("email.arrived"), Level::Normal, false), Triage::Later);
        // "download" must not read as "down".
        assert_eq!(classify("Firefox", "Download finished", None, Level::Normal, false), Triage::Later);
    }
}
