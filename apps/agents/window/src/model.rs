//! What luneod says about the sessions, and the rows and words made of it.

use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Session {
    pub agent: String,
    pub label: String,
    pub pid: i64,
    pub project: String,
    /// What it is about, from its terminal's title.
    pub topic: Option<String>,
    pub dir: String,
    /// waiting, working, done, background or other.
    pub phase: String,
    /// Unix milliseconds of the last change of `phase`, and of the start (0: unknown).
    pub since: u64,
    pub started: u64,
    /// Its terminal's window was found.
    pub terminal: bool,
    /// The test monitor it made.
    pub monitor: Option<String>,
    /// The tool it uses or asks for, and on what.
    pub activity: Option<(String, String)>,
    pub last: String,
    pub context: u64,
    pub limit: u64,
    pub branch: String,
    pub model: String,
    /// What it shows the user.
    pub view: Option<Shown>,
}

/// An open view, in short.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Shown {
    pub view: u64,
    pub title: String,
    pub questions: String,
    pub asked: u64,
    pub image: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Ended {
    pub label: String,
    pub project: String,
    pub dir: String,
    pub started: u64,
    pub at: u64,
    pub last: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Agent {
    pub agent: String,
    pub label: String,
}

/// What an agent says about its subscription.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub agent: String,
    /// When it said so (Unix seconds).
    pub updated: i64,
    pub windows: Vec<Limit>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Limit {
    pub name: String,
    /// Percent; None: not told.
    pub used: Option<f32>,
    /// Unix seconds.
    pub resets_at: Option<i64>,
}

impl Limit {
    /// Percent used now: nothing is known once it was reset.
    pub fn now(&self, now: i64) -> Option<u8> {
        self.used.filter(|_| self.resets_at.is_none_or(|r| r > now)).map(|u| u.round().clamp(0.0, 100.0) as u8)
    }

    /// When it starts anew.
    pub fn resets(&self, now: i64) -> String {
        match self.resets_at {
            Some(r) if r <= now => "was reset".into(),
            Some(r) if r - now < 86400 => format!("resets {}", clock(r as u64 * 1000)),
            Some(r) => format!("resets {} {}", weekday(r), clock(r as u64 * 1000)),
            None => "not told yet".into(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct State {
    pub sessions: Vec<Session>,
    pub ended: Vec<Ended>,
    /// The installed ones.
    pub agents: Vec<Agent>,
    /// Where a new session can start, the likeliest first.
    pub folders: Vec<String>,
    pub limits: Vec<Limits>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Session(usize),
    Ended(usize),
    New { agent: usize, folder: usize },
}

/// Something to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Opens the window of a view, or turns the view down.
    View(u64),
    Dismiss(u64),
    Jump(i64),
    Mirror(i64),
    Folder(String),
    New(String, String),
}

impl Act {
    /// luneod's action and its parameters.
    pub fn call(self) -> (&'static str, Value) {
        match self {
            Act::View(id) => ("session.view", json!({ "view": id })),
            Act::Dismiss(id) => ("app.view", json!({ "app": "agents", "do": "dismiss", "view": id })),
            Act::Jump(pid) => ("session.jump", json!({ "pid": pid })),
            Act::Mirror(pid) => ("session.mirror", json!({ "pid": pid })),
            Act::Folder(d) => ("file.open", json!({ "path": home(&d), "folder": true })),
            Act::New(agent, dir) => ("session.new", json!({ "agent": agent, "dir": dir })),
        }
    }
}

/// `~/x` as a whole path.
fn home(d: &str) -> String {
    match (d.strip_prefix('~'), std::env::var("HOME")) {
        (Some(r), Ok(h)) if r.is_empty() || r.starts_with('/') => format!("{h}{r}"),
        _ => d.to_string(),
    }
}

/// New sessions offered while a filter is typed.
const NEW_MOST: usize = 8;

impl State {
    /// The models an agent's sessions use now.
    pub fn models(&self, agent: &str) -> String {
        let mut v: Vec<&str> = Vec::new();
        for s in self.sessions.iter().filter(|s| s.agent == agent && !s.model.is_empty()) {
            if !v.contains(&s.model.as_str()) {
                v.push(&s.model);
            }
        }
        v.join(", ")
    }

    pub fn label(&self, agent: &str) -> String {
        self.agents.iter().find(|a| a.agent == agent).map_or(agent, |a| &a.label).to_string()
    }

    /// The installed agents that say nothing about limits.
    pub fn unlimited(&self) -> Vec<&str> {
        self.agents.iter().filter(|a| !self.limits.iter().any(|l| l.agent == a.agent)).map(|a| a.label.as_str()).collect()
    }

    /// The rows for what is typed: every word begins a word of what names the row (not of what a session last wrote).
    pub fn rows(&self, typed: &str) -> Vec<Row> {
        let want: Vec<String> = typed.to_lowercase().split_whitespace().map(String::from).collect();
        let fits = |hay: String| {
            let hay = hay.to_lowercase();
            want.iter().all(|w| !w.chars().all(char::is_alphanumeric) && hay.contains(w.as_str()) || hay.split(|c: char| !c.is_alphanumeric()).any(|h| h.starts_with(w.as_str())))
        };
        let topic = |s: &Session| s.topic.clone().unwrap_or_default();
        let mut v: Vec<Row> = Vec::new();
        v.extend((0..self.sessions.len()).filter(|i| {
            let s = &self.sessions[*i];
            fits(format!("{} {} {} {} {} {}", s.project, s.dir, s.label, s.agent, s.model, topic(s)))
        }).map(Row::Session));
        v.extend((0..self.ended.len()).filter(|i| fits(format!("{} {} {}", self.ended[*i].project, self.ended[*i].dir, self.ended[*i].label))).map(Row::Ended));
        // Without a filter one per agent, in the likeliest folder.
        let folders = if want.is_empty() { self.folders.len().min(1) } else { self.folders.len() };
        let new = (0..folders).flat_map(|folder| (0..self.agents.len()).map(move |agent| (agent, folder)));
        let new = new.filter(|(a, f)| fits(format!("new session {} {} {}", self.agents[*a].label, self.agents[*a].agent, project(&self.folders[*f]))));
        v.extend(new.take(if want.is_empty() { usize::MAX } else { NEW_MOST }).map(|(agent, folder)| Row::New { agent, folder }));
        v
    }

    /// The heading a row stands under.
    pub fn group(&self, r: &Row) -> String {
        match r {
            Row::Session(_) => format!("Running · {}", self.sessions.len()),
            Row::Ended(_) => format!("Ended today · {}", self.ended.len()),
            Row::New { .. } => "New session".into(),
        }
    }

    /// The same for the same row, wherever it stands.
    pub fn key(&self, r: &Row) -> String {
        match r {
            Row::Session(i) => format!("s{}", self.sessions[*i].pid),
            Row::Ended(i) => format!("e{}{}", self.ended[*i].at, self.ended[*i].dir),
            Row::New { agent, folder } => format!("n{} {}", self.agents[*agent].agent, self.folders[*folder]),
        }
    }
}

impl Session {
    pub fn title(&self) -> String {
        let parts = [Some(&self.project), Some(&self.label), Some(&self.model), self.topic.as_ref()];
        parts.into_iter().flatten().filter(|p| !p.is_empty()).map(String::as_str).collect::<Vec<_>>().join("  ·  ")
    }

    pub fn state(&self, now: u64) -> String {
        if let Some(v) = &self.view {
            return format!("shows you something for {}", ago(now, v.asked));
        }
        let t = ago(now, self.since);
        match self.phase.as_str() {
            "waiting" => format!("waiting for you for {t}"),
            "working" => format!("working for {t}"),
            "done" => format!("done for {t}"),
            "background" => format!("done for {t}, a background job still runs"),
            _ => "ready for the first prompt".into(),
        }
    }

    /// Its state and what it does, on one line.
    pub fn line(&self, now: u64) -> String {
        if let Some(v) = &self.view {
            return format!("{}  ·  {}", self.state(now), v.title);
        }
        let step = match (&self.activity, self.phase.as_str()) {
            (Some((tool, target)), "waiting") => format!("asks: {tool} {target}"),
            (Some((tool, target)), "working") => format!("{tool} {target}"),
            _ => self.last.lines().next().unwrap_or("").to_string(),
        };
        let state = self.state(now);
        if step.is_empty() { state } else { format!("{state}  ·  {step}") }
    }

    /// What it asks for or does now.
    pub fn step(&self) -> Option<(&'static str, String)> {
        let (tool, target) = self.activity.as_ref().filter(|_| self.view.is_none())?;
        let what = match self.phase.as_str() {
            "waiting" => "Asks",
            "working" => "Now",
            _ => return None,
        };
        Some((what, format!("{tool} {target}")))
    }

    pub fn facts(&self, now: u64) -> Vec<(String, String)> {
        let mut v = vec![("State", self.state(now)), ("Agent", self.label.clone())];
        if !self.model.is_empty() {
            v.push(("Model", self.model.clone()));
        }
        v.push(("Folder", self.dir.clone()));
        if !self.branch.is_empty() {
            v.push(("Branch", self.branch.clone()));
        }
        if self.started > 0 {
            v.push(("Started", clock(self.started)));
        }
        if self.context > 0 {
            let of = if self.limit > 0 { format!(" of {}k", self.limit / 1000) } else { String::new() };
            v.push(("Context", format!("{}k{of} tokens", self.context / 1000)));
        }
        if !self.terminal {
            v.push(("Terminal", "not found".into()));
        }
        v.into_iter().map(|(k, x)| (k.to_string(), x)).collect()
    }

    pub fn acts(&self, agents: &[Agent]) -> Vec<(String, Act)> {
        let mut v = match &self.view {
            Some(s) => vec![("Open view".to_string(), Act::View(s.view)), ("Dismiss it".to_string(), Act::Dismiss(s.view))],
            None => Vec::new(),
        };
        v.push(("Jump in".to_string(), Act::Jump(self.pid)));
        if self.monitor.is_some() {
            v.push(("Watch its test monitor".into(), Act::Mirror(self.pid)));
        }
        v.push(("Open its folder".into(), Act::Folder(self.dir.clone())));
        v.extend(agents.iter().map(|a| (format!("New {} session here", a.label), Act::New(a.agent.clone(), self.dir.clone()))));
        v
    }
}

impl Ended {
    /// " · ran 12 min", when it is known.
    pub fn ran(&self) -> String {
        if self.started > 0 && self.at > self.started { format!("  ·  ran {}", ago(self.at, self.started)) } else { String::new() }
    }
}

/// The last folder of a path.
pub fn project(dir: &str) -> &str {
    dir.trim_end_matches('/').rsplit('/').next().filter(|p| !p.is_empty()).unwrap_or(dir)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// How long `then` is ago.
pub fn ago(now: u64, then: u64) -> String {
    let s = now.saturating_sub(then) / 1000;
    match s {
        0..60 => "under a minute".into(),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h {} min", s / 3600, s / 60 % 60),
    }
}

fn local(t: libc::time_t) -> libc::tm {
    // SAFETY: localtime_r with valid pointers; tm is plain data.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    }
}

fn weekday(t: i64) -> &'static str {
    ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][local(t as libc::time_t).tm_wday.clamp(0, 6) as usize]
}

/// Local time of day.
pub fn clock(ms: u64) -> String {
    let tm = local((ms / 1000) as libc::time_t);
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// `s` in lines at most `w` wide; its own line breaks stay.
pub fn wrap(s: &str, w: f32, measure: impl FnMut(&str) -> f32) -> Vec<String> {
    luneo_kit::textedit::wrap_by(s, w, measure).into_iter().map(|(a, b)| s[a..b].trim_end().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        serde_json::from_value(json!({
            "sessions": [
                { "agent": "claude", "label": "Claude Code", "pid": 7, "project": "luneo", "dir": "~/projects/luneo", "phase": "waiting", "since": 0, "activity": ["Bash", "cargo test"], "last": "Hm.", "monitor": "LUNEO-TEST-1" },
                { "agent": "agy", "label": "agy", "pid": 8, "project": "moon", "topic": "Mondphasen", "dir": "~/moon", "model": "gemini-4-neon-high", "phase": "done", "last": "Fertig.\nmore", "new": 1 },
            ],
            "ended": [{ "label": "Codex", "project": "old", "dir": "~/old", "started": 0, "at": 5 }],
            "agents": [{ "agent": "claude", "label": "Claude Code" }, { "agent": "agy", "label": "agy" }],
            "folders": ["~/projects/luneo", "~/projects/moon"],
        }))
        .unwrap()
    }

    #[test]
    fn rows_and_filter() {
        let s = state();
        assert_eq!(s.rows("").len(), 2 + 1 + 2);
        assert_eq!(s.rows("mond"), [Row::Session(1)]);
        assert_eq!(s.rows("claude mo"), [Row::New { agent: 0, folder: 1 }]);
        // What it last wrote names no session.
        assert!(s.rows("fertig").is_empty());
        assert_eq!(s.rows("projects/lun"), [Row::Session(0)]);
        let s = State { folders: vec!["~/a-b".into(), "~/c".into()], ..s };
        assert_eq!(s.rows("agy a-b"), [Row::New { agent: 1, folder: 0 }]);
    }

    #[test]
    fn limits() {
        let mut s = state();
        s.limits = serde_json::from_value(json!([{ "agent": "claude", "updated": 5, "windows": [{ "name": "Week", "used": 64.6, "resets_at": 100 }, { "name": "5 hours", "used": null }] }])).unwrap();
        let w = &s.limits[0].windows;
        // Past its reset nothing is known.
        assert_eq!((w[0].now(50), w[0].now(100), w[1].now(50)), (Some(65), None, None));
        assert_eq!((w[0].resets(100).as_str(), w[1].resets(0).as_str()), ("was reset", "not told yet"));
        assert_eq!((s.unlimited(), s.models("agy").as_str(), s.label("claude").as_str()), (vec!["agy"], "gemini-4-neon-high", "Claude Code"));
    }

    #[test]
    fn words() {
        let s = state();
        assert_eq!(s.sessions[0].line(60_000), "waiting for you for 1 min  ·  asks: Bash cargo test");
        assert_eq!(s.sessions[1].title(), "moon  ·  agy  ·  gemini-4-neon-high  ·  Mondphasen");
        assert_eq!(s.sessions[1].line(0), "done for under a minute  ·  Fertig.");
        assert_eq!(s.sessions[0].acts(&s.agents).len(), 5);
        assert_eq!(s.sessions[1].acts(&s.agents).len(), 4);
        assert_eq!(ago(3_600_000 * 2 + 60_000, 0), "2 h 1 min");
        let mut w = s.sessions[0].clone();
        w.view = Some(Shown { view: 4, title: "Layout".into(), ..Default::default() });
        assert_eq!((w.line(60_000).as_str(), w.step()), ("shows you something for 1 min  ·  Layout", None));
        assert_eq!(w.acts(&[])[0].1, Act::View(4));
    }

    #[test]
    fn wraps() {
        let w = |s: &str| s.chars().count() as f32;
        assert_eq!(wrap("one two three\n\nfour", 8.0, w), ["one two", "three", "", "four"]);
        assert_eq!(wrap("a abcdefghij", 4.0, w), ["a", "abcd", "efgh", "ij"]);
    }
}
