//! luneo-lookout: what coding agents are doing, without a window. It reads what Claude Code, opencode, agy, Codex and Pi write
//! about themselves (one file per agent here) and tells luneod the finished list: who works, who waits for the user, on
//! what. luneod knows the windows and shows it. A new agent needs a reader here and an entry in app.toml, nothing in luneod.
//!
//! Nothing runs while no agent does: files are watched, and only sessions that say nothing when they end are looked after.
//!
//! Socket, JSON lines. In: `{"cmd": "scan"}` (windows changed: an agent may have started), `{"cmd": "look", "on": true}`
//! (somebody watches: what the sessions do is read every second), `{"cmd": "forget"}` (the ended ones). Out, at every change:
//! `{"ev": "sessions", "list": [Session…], "ended": [Ended…]}`.

mod agy;
mod assign;
mod claude;
mod codex;
mod opencode;
mod pi;
mod same;
mod watch;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

/// Of the unit and the socket.
const NAME: &str = "luneo-lookout";
/// Agents write their state in bursts while they work: one look this long after the first.
const SOON: Duration = Duration::from_millis(400);
/// agy, opencode, Codex and Pi can end without writing anything: while one is listed it is looked after this often.
const ALIVE: Duration = Duration::from_secs(5);
/// A working Codex: its file lies in a dated folder that nobody watches.
const CODEX: Duration = Duration::from_secs(1);
/// What the sessions do, while somebody watches and while nobody does but one works.
const LOOK: Duration = Duration::from_secs(1);
const GLANCE: Duration = Duration::from_secs(5);
/// How many ended sessions are kept.
const ENDED_KEEP: usize = 30;

pub enum Ev {
    Client(UnixStream),
    Line(u64, String),
    Gone(u64),
    /// Claude Code changed a session's state: at once.
    Claude,
    /// Another agent wrote something.
    Soon,
    /// opencode's service.json changed.
    Service,
    Opencode(opencode::Msg),
    Term,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Waits for an answer or a permission.
    #[serde(rename = "waiting")]
    NeedsYou,
    Working,
    Done,
    /// Its turn is over but a background job it started still runs.
    Background,
    Other,
}

#[derive(Clone, Debug, Serialize)]
pub struct Session {
    /// Its program, as in app.toml.
    pub agent: &'static str,
    pub pid: i64,
    pub name: String,
    /// Working directory, home as ~.
    pub dir: String,
    pub phase: Phase,
    /// Unix milliseconds of the last change of `phase`.
    pub since: u64,
    /// Unix milliseconds (0: unknown).
    pub started: u64,
    /// The file that tells what was said (Claude Code).
    pub transcript: Option<PathBuf>,
    pub session_id: String,
    #[serde(flatten)]
    pub detail: Detail,
}

/// What a session does.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Detail {
    /// A tool call without its result yet: (tool, target), e.g. ("Bash", "cargo build").
    pub activity: Option<(String, String)>,
    /// The agent's last text, first lines.
    pub last: String,
    /// Tokens of the last model call (input + cache): the context in use.
    pub context: u64,
    /// The size it is compacted at (0: unknown).
    #[serde(rename = "limit")]
    pub window: u64,
    pub branch: String,
    /// The model that answers, else the one the agent starts with (empty: unknown).
    pub model: String,
    /// Of the transcript when it was read: size and mtime, bytes parsed so far, an unfinished last line, open tool calls.
    #[serde(skip)]
    stamp: (u64, i64),
    #[serde(skip)]
    pos: u64,
    #[serde(skip)]
    partial: Vec<u8>,
    #[serde(skip)]
    open: Vec<(String, (String, String))>,
}

/// A session that ended.
#[derive(Clone, Debug, Serialize)]
struct Ended {
    agent: &'static str,
    name: String,
    dir: String,
    started: u64,
    at: u64,
    last: String,
}

fn guest() -> bool {
    std::env::var_os("LUNEO_GUEST").is_some_and(|g| !g.is_empty() && g != "0")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Field `n` after the name in /proc/PID/stat.
fn stat(pid: i64, n: usize) -> Option<String> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    s[s.rfind(')')? + 1..].split_whitespace().nth(n).map(String::from)
}

/// Start time (clock ticks after boot).
fn proc_start(pid: i64) -> Option<String> {
    stat(pid, 19)
}

fn ppid(pid: i64) -> Option<i64> {
    stat(pid, 1)?.parse().ok()
}

fn comm(pid: i64) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string()
}

/// When process `pid` started, Unix milliseconds.
fn started(pid: i64) -> u64 {
    let t = std::fs::metadata(format!("/proc/{pid}")).and_then(|m| m.modified()).ok();
    t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

/// When file `p` last changed, Unix milliseconds (0: it isn't there).
fn changed(p: &std::path::Path) -> u64 {
    let t = std::fs::metadata(p).and_then(|m| m.modified()).ok();
    t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

/// This user's processes named `name`, with their arguments.
fn processes(name: &str) -> Vec<(i64, Vec<String>)> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let pids = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse::<i64>().ok());
    pids.filter(|p| comm(*p) == name && std::fs::metadata(format!("/proc/{p}")).is_ok_and(|m| m.uid() == uid))
        .map(|p| {
            let cmd = std::fs::read(format!("/proc/{p}/cmdline")).unwrap_or_default();
            (p, cmd.split(|b| *b == 0).skip(1).map(|a| String::from_utf8_lossy(a).into_owned()).collect())
        })
        .collect()
}

/// The project of a working directory: its last folder.
fn project(dir: &str) -> &str {
    dir.trim_end_matches('/').rsplit('/').next().filter(|p| !p.is_empty()).unwrap_or(dir)
}

fn short(d: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && d.strip_prefix(&h).is_some_and(|r| r.is_empty() || r.starts_with('/')) => format!("~{}", &d[h.len()..]),
        _ => d.to_string(),
    }
}

/// The first characters of `s` (on a char boundary), with an ellipsis when cut.
fn first_lines(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", s[..cut].trim_end())
}

struct Lookout {
    tx: Sender<Ev>,
    clients: HashMap<u64, UnixStream>,
    next: u64,
    list: Vec<Session>,
    ended: Vec<Ended>,
    opencode: opencode::State,
    codex: codex::Cache,
    pi: pi::Cache,
    /// Somebody watches.
    look: bool,
    /// When the next scan and the next look at the details are due.
    scan_at: Option<Instant>,
    look_at: Option<Instant>,
    said: String,
}

impl Lookout {
    fn scan(&mut self) {
        let mut list = claude::sessions(&self.list);
        list.extend(agy::sessions(&self.list));
        list.extend(opencode::sessions(&self.list, &self.opencode));
        list.extend(codex::sessions(&self.list, &mut self.codex));
        list.extend(pi::sessions(&self.list, &mut self.pi));
        if list.iter().any(|s| s.agent == "pi") {
            // The folder of a project Pi is used in for the first time.
            watch::add(&self.tx);
        }
        // Needs you first, then working, then done; newest change first within each.
        let rank = |p: Phase| match p {
            Phase::NeedsYou => 0,
            Phase::Working | Phase::Other => 1,
            Phase::Done | Phase::Background => 2,
        };
        list.sort_by(|a, b| rank(a.phase).cmp(&rank(b.phase)).then(b.since.cmp(&a.since)));
        // What a session waits for comes with the news that it waits.
        if list.iter().any(|s| self.list.iter().find(|o| o.pid == s.pid).is_none_or(|o| o.phase != s.phase)) {
            claude::details(&mut list);
        }
        let old = std::mem::replace(&mut self.list, list);
        for o in old.into_iter().filter(|o| !self.list.iter().any(|s| s.pid == o.pid)) {
            self.ended.push(Ended { agent: o.agent, name: o.name, dir: o.dir, started: o.started, at: now_ms(), last: o.detail.last });
        }
        let n = self.ended.len();
        self.ended.drain(..n.saturating_sub(ENDED_KEEP));
        let next = if codex::working(&self.list) { CODEX } else { ALIVE };
        self.scan_at = self.list.iter().any(|s| s.agent != "claude").then(|| Instant::now() + next);
        self.look_next();
        self.tell();
    }

    /// The next look at the details: soon while somebody watches, now and then while a session works.
    fn look_next(&mut self) {
        let every = if self.look { LOOK } else { GLANCE };
        let busy = self.list.iter().any(|s| s.agent == "claude" && (self.look || s.phase == Phase::Working || claude::fresh(s)));
        self.look_at = busy.then(|| self.look_at.map_or(Instant::now() + every, |t| t.min(Instant::now() + every)));
    }

    fn details(&mut self) {
        self.look_at = None;
        claude::details(&mut self.list);
        self.look_next();
        self.tell();
    }

    fn soon(&mut self) {
        let at = Instant::now() + SOON;
        self.scan_at = Some(self.scan_at.map_or(at, |t| t.min(at)));
    }

    /// To everybody, when it is news.
    fn tell(&mut self) {
        let list: Vec<Session> = self.list.iter().map(same::form).collect();
        let v = json!({ "ev": "sessions", "list": list, "ended": self.ended, "limits": self.look.then(claude::limits) }).to_string();
        if v != self.said {
            self.clients.retain(|_, s| writeln!(s, "{v}").is_ok());
            self.said = v;
        }
    }

    fn command(&mut self, client: u64, v: &Value) {
        match v["cmd"].as_str().unwrap_or("") {
            "scan" => self.soon(),
            "look" => {
                self.look = v["on"] == true;
                if self.look {
                    // An agent used for the first time has its folders now.
                    watch::add(&self.tx);
                    self.details();
                }
            }
            "forget" => {
                self.ended.clear();
                self.tell();
            }
            // This app's settings are luneod's business.
            "settings" => {}
            c => {
                if let Some(s) = self.clients.get_mut(&client) {
                    let _ = writeln!(s, "{}", json!({ "ev": "reply", "req": v["req"], "ok": false, "error": format!("unknown command {c:?}") }));
                }
            }
        }
    }

    fn client(&mut self, mut s: UnixStream) {
        self.next += 1;
        let id = self.next;
        let Ok(r) = s.try_clone() else { return };
        let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
        if writeln!(s, "{}", self.said).is_err() {
            return;
        }
        self.clients.insert(id, s);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(r).lines().map_while(Result::ok) {
                if tx.send(Ev::Line(id, l)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Ev::Gone(id));
        });
    }

    fn opencode(&mut self, m: opencode::Msg) {
        let gone = matches!(m, opencode::Msg::Gone(_));
        if !opencode::handle(&mut self.opencode, m) {
            return;
        }
        self.soon();
        if gone {
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(ALIVE);
                let _ = tx.send(Ev::Service);
            });
        }
    }
}

fn serve() -> Result<(), String> {
    let sock = luneo_proto::apps::socket(NAME)?;
    if UnixStream::connect(&sock).is_ok() {
        return Err("runs already".into());
    }
    let (tx, rx) = channel::<Ev>();
    signals(tx.clone());
    let _ = std::fs::remove_file(&sock);
    let l = UnixListener::bind(&sock).map_err(|e| format!("{}: {e}", sock.display()))?;
    let t = tx.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            if t.send(Ev::Client(s)).is_err() {
                return;
            }
        }
    });
    watch::add(&tx);
    let mut o = Lookout {
        tx, clients: HashMap::new(), next: 0, list: Vec::new(), ended: Vec::new(), opencode: Default::default(), codex: Default::default(), pi: Default::default(),
        look: false, scan_at: None, look_at: None, said: String::new(),
    };
    opencode::connect(&mut o.opencode, &o.tx);
    o.scan();
    loop {
        let due = [o.scan_at, o.look_at].into_iter().flatten().min();
        let ev = match due {
            Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match ev {
            Ok(Ev::Client(s)) => o.client(s),
            Ok(Ev::Line(c, l)) => {
                if let Ok(v) = serde_json::from_str::<Value>(&l) {
                    o.command(c, &v);
                }
            }
            Ok(Ev::Gone(c)) => {
                o.clients.remove(&c);
                // Whoever watched is gone.
                if o.clients.is_empty() {
                    o.look = false;
                }
            }
            Ok(Ev::Claude) => o.scan(),
            Ok(Ev::Soon) => o.soon(),
            Ok(Ev::Service) => opencode::connect(&mut o.opencode, &o.tx),
            Ok(Ev::Opencode(m)) => o.opencode(m),
            Ok(Ev::Term) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        // Also after events: many of them must not keep it from looking.
        let now = Instant::now();
        if o.scan_at.is_some_and(|t| t <= now) {
            o.scan();
        }
        if o.look_at.is_some_and(|t| t <= now) {
            o.details();
        }
    }
    let _ = std::fs::remove_file(&sock);
    Ok(())
}

/// SIGTERM and SIGINT end the service in order.
fn signals(tx: Sender<Ev>) {
    // SAFETY: plain signal-set calls; the mask is inherited by the threads started later.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    std::thread::spawn(move || {
        let mut n = 0;
        // SAFETY: waits for the blocked signals above.
        unsafe { libc::sigwait(&set, &mut n) };
        let _ = tx.send(Ev::Term);
    });
}

fn main() {
    let r = match std::env::args().nth(1).as_deref() {
        None => serve(),
        Some("--version") => {
            println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err(format!("usage: {NAME} [--version]")),
    };
    if let Err(e) = r {
        eprintln!("{NAME}: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_process() {
        let me = std::process::id() as i64;
        assert!(proc_start(me).is_some_and(|s| s.parse::<u64>().is_ok()));
        assert!(ppid(me).is_some_and(|p| p > 0) && started(me) > 0 && !comm(me).is_empty());
    }

    #[test]
    fn what_luneod_reads() {
        let s = Session {
            agent: "claude", pid: 7, name: "p-1".into(), dir: "~/p".into(), phase: Phase::NeedsYou, since: 5, started: 1, transcript: None, session_id: "x".into(),
            detail: Detail { activity: Some(("Bash".into(), "ls".into())), pos: 9, ..Default::default() },
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!((&v["phase"], &v["activity"], v.get("pos")), (&json!("waiting"), &json!(["Bash", "ls"]), None));
    }
}
