//! Pi sessions (B-223; pi-coding-agent of Earendil Works, 1.11): luneo follows them read-only, without an extension.
//!
//! Facts (Pi's docs/session-format.md and message-types.md, checked with real files of 1.11):
//! - A session is `~/.pi/agent/sessions/--<cwd with - for />--/<time>_<id>.jsonl` (`PI_CODING_AGENT_DIR`,
//!   `PI_CODING_AGENT_SESSION_DIR` move it). The first line is `{"type": "session", "id", "cwd"}`, each message a line
//!   `{"type": "message", "message": {"role", "content", …, "timestamp"}}`.
//! - An assistant message says why it stopped: `toolUse` (goes on), else `stop`, `length`, `aborted`, `error`. A tool's
//!   result is a message of role `toolResult` with `toolCallId`.
//! - Pi opens the file only to append, and sets its process title: neither /proc/PID/fd nor the arguments name the
//!   session. It is found by folder and time ([`assign`]).
//! - Pi asks for no permissions. It waits for the user only in a tool made for asking ([`ASKS`]).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value as Json;

use crate::assign::{Kept, Proc, assign};
use crate::{Detail, Phase, Session};

/// Bytes read from the end of a session, and when no message lies in them (a tool's long result, a picture).
const TAIL: u64 = 256 * 1024;
const LONG_TAIL: u64 = 8 * 1024 * 1024;

/// Tools of common extensions that ask the user.
const ASKS: &[&str] = &["menu", "ask", "ask_user", "ask_user_question", "question", "questionnaire"];

/// The folders the running sessions write to, for [`watched`].
static FOLDERS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Pi's folder: `LUNEO_PI_DIR` (tests), else `PI_CODING_AGENT_DIR`, else `~/.pi/agent`; a guest only sees a test folder.
fn dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("LUNEO_PI_DIR") {
        return Some(PathBuf::from(d));
    }
    if crate::guest() {
        return None;
    }
    if let Some(d) = std::env::var_os("PI_CODING_AGENT_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".pi/agent"))
}

/// Where sessions of `cwd` are kept.
fn folder(home: &Path, cwd: &str) -> PathBuf {
    if let Some(d) = std::env::var_os("PI_CODING_AGENT_SESSION_DIR").filter(|d| !d.is_empty() && !crate::guest()) {
        return PathBuf::from(d);
    }
    let name = cwd.strip_prefix('/').unwrap_or(cwd).replace(['/', '\\', ':'], "-");
    home.join("sessions").join(format!("--{name}--"))
}

/// Phase, detail and the model (`provider/id`) of a session.
type Said = (Phase, Detail, String);

/// What the files said when last read (size and mtime), and the models' context sizes.
#[derive(Default)]
pub struct Cache {
    files: HashMap<PathBuf, ((u64, u64), Said)>,
    models: Option<(u64, HashMap<String, u64>)>,
}

#[derive(Clone)]
struct File {
    path: PathBuf,
    id: String,
    created: u64,
    changed: u64,
}

impl Kept for File {
    fn id(&self) -> &str {
        &self.id
    }
    fn created(&self) -> u64 {
        self.created
    }
    fn changed(&self) -> u64 {
        self.changed
    }
}

/// The running Pi sessions, for the scan.
pub fn sessions(old_list: &[Session], cache: &mut Cache) -> Vec<Session> {
    let Some(home) = dir().filter(|d| d.is_dir()) else { return Vec::new() };
    let procs: Vec<Proc> = crate::processes("pi")
        .into_iter()
        .filter(|(pid, _)| !crate::guest() || on_this_desktop(*pid))
        .map(|(pid, _)| Proc {
            pid,
            started: crate::started(pid),
            cwd: std::fs::read_link(format!("/proc/{pid}/cwd")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            had: old_list.iter().find(|s| s.pid == pid && s.agent == "pi").map(|s| s.session_id.clone()).filter(|i| !i.is_empty()),
        })
        .collect();
    let mut cwds: Vec<&str> = procs.iter().map(|p| p.cwd.as_str()).collect();
    cwds.sort_unstable();
    cwds.dedup();
    let mut found: HashMap<i64, File> = HashMap::new();
    let mut folders = Vec::new();
    for cwd in cwds {
        let here: Vec<&Proc> = procs.iter().filter(|p| p.cwd == cwd).collect();
        let since = here.iter().map(|p| p.started).min().unwrap_or(0);
        let folder = folder(&home, cwd);
        found.extend(assign(&here, files(&folder, cwd, since)));
        folders.push(folder);
    }
    if let Ok(mut f) = FOLDERS.lock() {
        *f = folders;
    }
    let mut out = Vec::new();
    let mut first = None;
    // `pi --print` and what other programs start is no session of the user's.
    for p in procs.iter().filter(|p| in_terminal(p.pid)) {
        let file = found.get(&p.pid);
        let (mut phase, mut detail, mut model) = file.map_or((Phase::Other, Detail::default(), String::new()), |f| read_cached(cache, f, p.started));
        if phase == Phase::Working && detail.activity.as_ref().is_some_and(|(t, _)| ASKS.contains(&t.as_str())) {
            phase = Phase::NeedsYou;
        }
        if model.is_empty() {
            model = first.get_or_insert_with(|| starts_with(&home)).clone();
        }
        detail.window = window_of(cache, &home, &model);
        detail.model = model;
        let id = file.map(|f| f.id.clone()).unwrap_or_default();
        let since = match old_list.iter().find(|s| s.pid == p.pid && s.agent == "pi") {
            Some(o) if o.phase == phase && o.session_id == id => o.since,
            Some(_) => crate::now_ms(),
            None => file.map_or(p.started, |f| f.changed),
        };
        let dir = crate::short(&p.cwd);
        out.push(Session {
            agent: "pi",
            pid: p.pid,
            terminal: 0,
            name: crate::project(&dir).to_string(),
            dir,
            phase,
            since,
            started: p.started,
            transcript: None,
            session_id: id,
            detail,
        });
    }
    cache.files.retain(|f, _| found.values().any(|x| x.path == *f));
    out
}

/// Whether the process was started on this desktop: a guest leaves the user's own sessions alone.
fn on_this_desktop(pid: i64) -> bool {
    let Some(d) = std::env::var_os("WAYLAND_DISPLAY") else { return false };
    let want = [b"WAYLAND_DISPLAY=", d.as_encoded_bytes()].concat();
    std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|e| e.split(|b| *b == 0).any(|v| v == want))
}

/// Whether the process talks to a terminal.
fn in_terminal(pid: i64) -> bool {
    [0, 1].iter().all(|fd| std::fs::read_link(format!("/proc/{pid}/fd/{fd}")).is_ok_and(|t| t.starts_with("/dev/pts") || t.starts_with("/dev/tty")))
}

fn ms(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

/// The sessions of `cwd` in `folder` written to since `since`, newest first.
fn files(folder: &Path, cwd: &str, since: u64) -> Vec<File> {
    let mut v: Vec<File> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let id = path.file_stem()?.to_str()?.rsplit_once('_')?.1.to_string();
            let m = e.metadata().ok().filter(|m| m.is_file())?;
            let changed = ms(m.modified());
            let created = ms(m.created());
            (path.extension()? == "jsonl" && changed >= since).then(|| File { path, id, created: if created == 0 { changed } else { created }, changed })
        })
        // Two folders can share a name ("a-b", "a/b"), and a session folder of one's own holds every project's.
        .filter(|f| cwd_of(&f.path).is_some_and(|c| c == cwd))
        .collect();
    v.sort_by_key(|f| std::cmp::Reverse(f.changed));
    v
}

/// The working directory in a session's first line.
fn cwd_of(f: &Path) -> Option<String> {
    let mut line = String::new();
    BufReader::new(std::fs::File::open(f).ok()?.take(64 * 1024)).read_line(&mut line).ok()?;
    let v: Json = serde_json::from_str(&line).ok()?;
    (v["type"] == "session").then(|| v["cwd"].as_str().map(str::to_string))?
}

/// What a session says, read again only when its size or mtime changed.
fn read_cached(cache: &mut Cache, f: &File, started: u64) -> Said {
    let stamp = (std::fs::metadata(&f.path).map_or(0, |m| m.len()), f.changed);
    if let Some((s, said)) = cache.files.get(&f.path)
        && *s == stamp
    {
        return said.clone();
    }
    let mut said = read(&f.path, TAIL, started);
    if said.0 == Phase::Other && stamp.0 > TAIL {
        said = read(&f.path, LONG_TAIL, started);
    }
    cache.files.insert(f.path.clone(), (stamp, said.clone()));
    said
}

fn read(f: &Path, tail: u64, started: u64) -> Said {
    let mut buf = Vec::new();
    let mut cut = false;
    let ok = std::fs::File::open(f).and_then(|mut file| {
        let len = file.metadata()?.len();
        cut = len > tail;
        if cut {
            file.seek(SeekFrom::Start(len - tail))?;
        }
        file.read_to_end(&mut buf)
    });
    if ok.is_err() {
        return (Phase::Other, Detail::default(), String::new());
    }
    let text = String::from_utf8_lossy(&buf);
    parse(text.lines().skip(usize::from(cut)), started)
}

/// Lines of a session (oldest first): the last message decides the phase, tool calls without a result are the activity.
/// `started`: a turn from before the process began was broken off.
fn parse<'a>(lines: impl Iterator<Item = &'a str>, started: u64) -> Said {
    let mut phase = Phase::Other;
    let mut d = Detail::default();
    let mut model = String::new();
    let mut at = 0;
    let mut open: Vec<(String, (String, String))> = Vec::new();
    for line in lines {
        let Ok(v) = serde_json::from_str::<Json>(line) else { continue };
        if v["type"] == "model_change" {
            if let (Some(p), Some(i)) = (v["provider"].as_str(), v["modelId"].as_str()) {
                model = format!("{p}/{i}");
            }
            continue;
        }
        if v["type"] != "message" {
            continue;
        }
        let m = &v["message"];
        match m["role"].as_str().unwrap_or("") {
            "user" => {
                phase = Phase::Working;
                open.clear();
            }
            "assistant" => {
                open.clear();
                let mut said = Vec::new();
                for c in m["content"].as_array().into_iter().flatten() {
                    match c["type"].as_str().unwrap_or("") {
                        "text" => said.extend(c["text"].as_str().map(str::trim).filter(|t| !t.is_empty())),
                        "toolCall" => open.push((c["id"].as_str().unwrap_or("").to_string(), call(c))),
                        _ => {}
                    }
                }
                if !said.is_empty() {
                    d.last = crate::first_lines(&said.join("\n"), 400);
                }
                let n = |k: &str| m["usage"][k].as_u64().unwrap_or(0);
                let used = n("input") + n("cacheRead") + n("cacheWrite");
                if used > 0 {
                    d.context = used;
                }
                if let (Some(p), Some(i)) = (m["provider"].as_str(), m["model"].as_str()) {
                    model = format!("{p}/{i}");
                }
                phase = if m["stopReason"] == "toolUse" { Phase::Working } else { Phase::Done };
            }
            "toolResult" => {
                let id = m["toolCallId"].as_str().unwrap_or("");
                open.retain(|(o, _)| o != id);
                phase = Phase::Working;
            }
            // A shell command of the user's (`!ls`), notes of extensions, the system prompt: no turn.
            _ => continue,
        }
        at = m["timestamp"].as_u64().unwrap_or(at);
    }
    if phase == Phase::Working && at < started {
        phase = Phase::Done;
    }
    // One waiting for the user goes before others called with it.
    let asks = open.iter().position(|(_, (t, _))| ASKS.contains(&t.as_str())).unwrap_or(0);
    d.activity = if phase == Phase::Working && !open.is_empty() { Some(open.swap_remove(asks).1) } else { None };
    (phase, d, model)
}

/// (tool, target) of a tool call: its command, path …, else its first text.
fn call(c: &Json) -> (String, String) {
    let args = &c["arguments"];
    let target = ["command", "path", "url", "query", "pattern", "title"]
        .iter()
        .find_map(|k| args[*k].as_str())
        .or_else(|| args.as_object().and_then(|o| o.values().find_map(Json::as_str)))
        .unwrap_or("");
    (c["name"].as_str().unwrap_or("tool").to_string(), crate::first_lines(target, 160))
}

/// The model a new session gets, as `provider/id`.
fn starts_with(home: &Path) -> String {
    let v: Json = std::fs::read(home.join("settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    match (v["defaultProvider"].as_str(), v["defaultModel"].as_str()) {
        (Some(p), Some(m)) => format!("{p}/{m}"),
        (None, Some(m)) => m.to_string(),
        _ => String::new(),
    }
}

/// The context size of `provider/id` as the user's models.json has it (0: unknown, Pi's own models).
fn window_of(cache: &mut Cache, home: &Path, model: &str) -> u64 {
    let f = home.join("models.json");
    let at = ms(std::fs::metadata(&f).and_then(|m| m.modified()));
    if cache.models.as_ref().is_none_or(|(t, _)| *t != at) {
        let v: Json = std::fs::read(&f).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        cache.models = Some((at, windows(&v)));
    }
    cache.models.as_ref().and_then(|(_, m)| m.get(model)).copied().unwrap_or(0)
}

fn windows(v: &Json) -> HashMap<String, u64> {
    let providers = v["providers"].as_object().into_iter().flatten();
    providers
        .flat_map(|(p, d)| d["models"].as_array().into_iter().flatten().filter_map(move |m| Some((format!("{p}/{}", m["id"].as_str()?), m["contextWindow"].as_u64()?))))
        .collect()
}

/// Folders whose changes mean a session started or moved on (watch.rs): Pi's own (it makes lock files there at every
/// start, also in a terminal that was open before) and those the running sessions write to.
pub fn watched() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = dir().into_iter().collect();
    v.extend(FOLDERS.lock().map(|f| f.clone()).unwrap_or_default());
    v.retain(|d| d.is_dir());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = r#"{"type":"message","id":"a","message":{"role":"user","content":[{"type":"text","text":"run the tests"}],"timestamp":1000}}"#;
    const CALL: &str = r#"{"type":"message","id":"b","message":{"role":"assistant","content":[{"type":"text","text":"Running them."},{"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"cargo test"}}],"provider":"spark","model":"m1","usage":{"input":5000,"cacheRead":4000,"cacheWrite":0},"stopReason":"toolUse","timestamp":1100}}"#;
    const RESULT: &str = r#"{"type":"message","id":"c","message":{"role":"toolResult","toolCallId":"c1","toolName":"bash","content":[],"timestamp":1200}}"#;
    const END: &str = r#"{"type":"message","id":"d","message":{"role":"assistant","content":[{"type":"text","text":"All pass."}],"stopReason":"stop","timestamp":1300}}"#;

    #[test]
    fn follows_a_turn() {
        let head = r#"{"type":"session","version":3,"id":"u","cwd":"/home/user/p"}"#;
        let p = |l: &[&str], started| parse(l.iter().copied(), started);
        assert_eq!(p(&[head], 0).0, Phase::Other);
        assert_eq!(p(&[head, USER], 0).0, Phase::Working);
        let (phase, d, model) = p(&[head, USER, CALL], 0);
        assert_eq!((phase, d.activity, d.last.as_str(), d.context, model.as_str()), (Phase::Working, Some(("bash".into(), "cargo test".into())), "Running them.", 9000, "spark/m1"));
        let (phase, d, _) = p(&[USER, CALL, RESULT], 0);
        assert_eq!((phase, d.activity), (Phase::Working, None));
        let (phase, d, _) = p(&[USER, CALL, RESULT, END], 0);
        assert_eq!((phase, d.last.as_str()), (Phase::Done, "All pass."));
        // Stopped with Esc, and a turn a former process left unfinished.
        assert_eq!(p(&[USER, &END.replace("\"stop\"", "\"aborted\"")], 0).0, Phase::Done);
        assert_eq!(p(&[USER, CALL], 5000).0, Phase::Done);
        // Another model picked: at once.
        let change = r#"{"type":"model_change","provider":"anthropic","modelId":"claude-opus-5-6"}"#;
        assert_eq!(p(&[USER, CALL, RESULT, END, change], 0).2, "anthropic/claude-opus-5-6");
        // The user's own shell command starts no turn.
        assert_eq!(p(&[USER, END, r#"{"type":"message","message":{"role":"bashExecution","command":"ls","timestamp":1400}}"#], 0).0, Phase::Done);
    }

    #[test]
    fn a_question_comes_first() {
        let two = CALL.replace(r#"{"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"cargo test"}}"#,
            r#"{"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"ls"}},{"type":"toolCall","id":"c2","name":"menu","arguments":{"title":"Which one?"}}"#);
        assert_eq!(parse([USER, &two].into_iter(), 0).1.activity, Some(("menu".into(), "Which one?".into())));
    }

    #[test]
    fn files_find_their_process() {
        let p = |pid, started, had: Option<&str>| Proc { pid, started, cwd: String::new(), had: had.map(String::from) };
        let f = |id: &str, created, changed| File { path: PathBuf::from(id), id: id.into(), created, changed };
        let go = |procs: &[Proc], files: Vec<File>| {
            let mut v: Vec<(i64, String)> = assign(&procs.iter().collect::<Vec<_>>(), files).into_iter().map(|(p, f)| (p, f.id)).collect();
            v.sort();
            v
        };
        let is = |v: &[(i64, &str)]| v.iter().map(|(p, i)| (*p, i.to_string())).collect::<Vec<_>>();
        assert_eq!(go(&[p(1, 10, None)], vec![f("a", 11, 20)]), is(&[(1, "a")]));
        assert_eq!(go(&[p(1, 10, None)], vec![f("old", 2, 12)]), is(&[(1, "old")]), "resumed");
        assert_eq!(go(&[p(1, 10, Some("a"))], vec![f("b", 30, 31), f("a", 11, 20)]), is(&[(1, "b")]), "/new");
        assert_eq!(go(&[p(1, 10, None), p(2, 15, None)], vec![f("a", 11, 40), f("b", 16, 30)]), is(&[(1, "a"), (2, "b")]));
        assert_eq!(go(&[p(1, 10, Some("a")), p(2, 15, None)], vec![f("b", 16, 30), f("a", 11, 20)]), is(&[(1, "a"), (2, "b")]));
    }

    #[test]
    fn reads_the_context_sizes() {
        let v = serde_json::json!({ "providers": { "spark": { "models": [{ "id": "m1", "contextWindow": 262144 }, { "id": "m2" }] } } });
        assert_eq!(windows(&v), HashMap::from([("spark/m1".to_string(), 262144)]));
        assert_eq!(folder(Path::new("/x"), "/home/user/a b"), Path::new("/x/sessions/--home-user-a b--"));
    }
}
