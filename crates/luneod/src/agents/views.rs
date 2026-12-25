//! Views from agents (B-222): a coding agent describes a small window made of fixed blocks (a choice, also between
//! pictures, a list to tick, a text field), luneo draws it in its theme (`luneo-agents --view N`) and keeps the user's
//! answer until the agent fetches it. MCP `view:ask|answer|withdraw`, `luneo view`.
//!
//! No grant is asked: nothing is read or changed, the agent only asks something. So it must be a coding agent luneo
//! knows by its process, it has one open view at a time, and luneo says whose view it is. The window opens at once
//! over the session's terminal, and the keyboard stays where the user works. While no monitor shows the terminal a toast and the
//! session's dot say so, and the window opens when the terminal comes back. A view ends with its session. luneo never types into a session:
//! when the agent's turn is over before it has the answer, a toast says so and leads there.

use std::path::Path;
use std::time::Duration;

use luneo_proto::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use super::{ID, Phase, Session};
use crate::app::App;
use crate::items::{Item, Kind, Target, Urgency};
use crate::procid::Proc;

pub const ASK: &str = "view_ask";
pub const ANSWER: &str = "view_answer";
pub const WITHDRAW: &str = "view_withdraw";
/// app_id of the window, and the event it follows.
pub const WINDOW: &str = "luneo-view";
const EVENT: &str = "view";

/// How long `answer` waits: below the 60 s after which Codex gives up on a tool; longer only when asked to.
const WAIT_DEFAULT: f64 = 45.0;
const WAIT_MAX: f64 = 7.0 * 86400.0;
/// An answer nobody has fetched for this long, from an agent whose state luneo doesn't know: the user hears about it.
const UNFETCHED: Duration = Duration::from_secs(20);
/// Answered views kept per session (the agent may ask twice).
const KEEP: usize = 5;
const BLOCKS: usize = 4;
const OPTIONS: std::ops::RangeInclusive<usize> = 2..=6;
const ITEMS: std::ops::RangeInclusive<usize> = 1..=50;
const MAX_PICTURE: u64 = 32 << 20;
/// Videos (they play without sound, over and over) and their files, as `luneo_kit::clip` plays them.
const MAX_VIDEO: u64 = 200 << 20;
const VIDEOS: [&str; 5] = ["mp4", "webm", "mov", "mkv", "gif"];
/// What the window leaves free of `--room` (apps/agents/window/src/view.rs `fixed`).
const RIM: f32 = 120.0;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Block {
    /// One of a few, with or without pictures.
    Choice { question: String, options: Vec<Choice> },
    /// Any of many.
    List { question: String, items: Vec<Tick> },
    Text {
        question: String,
        #[serde(default)]
        hint: String,
    },
    /// One or two side by side, only to look at.
    Picture { question: String, pictures: Vec<Shot> },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    label: String,
    #[serde(default)]
    detail: String,
    /// A file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    image: String,
    /// A page for the browser: an address or an HTML file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    open: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Shot {
    image: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    detail: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    open: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Tick {
    label: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    ticked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Open,
    Answered,
    Dismissed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub id: u64,
    /// The agent's process: pid and start time.
    pub pid: i32,
    start: u64,
    /// The agent (as in app.toml) and the folder it works in, home as ~.
    agent: String,
    dir: String,
    pub title: String,
    blocks: Vec<Block>,
    /// Unix milliseconds.
    asked: u64,
    state: State,
    /// What the user has filled in so far.
    #[serde(default)]
    draft: Json,
    answer: Json,
    fetched: bool,
}

impl View {
    fn who(&self) -> Proc {
        Proc { pid: self.pid, start: self.start }
    }

    fn project(&self) -> &str {
        super::project(&self.dir)
    }

    fn label(&self) -> &str {
        crate::optional::Agent::parse(&self.agent).map_or(&self.agent, |a| a.label())
    }

    fn waits(&self) -> bool {
        self.state != State::Open && !self.fetched
    }

    /// What the agent gets.
    fn report(&self) -> Json {
        match self.state {
            State::Open => json!({ "view": self.id, "state": "open" }),
            State::Dismissed => json!({ "view": self.id, "state": "dismissed", "hint": "the user doesn't want to answer this" }),
            State::Answered => {
                let mut v = json!({ "view": self.id, "state": "answered" });
                for (k, x) in self.answer.as_object().into_iter().flatten() {
                    v[k] = x.clone();
                }
                v
            }
        }
    }

    pub fn questions(&self) -> String {
        match self.blocks.iter().filter(|b| !matches!(b, Block::Picture { .. })).count() {
            0 => "to look at".into(),
            1 => "1 question".into(),
            n => format!("{n} questions"),
        }
    }
}

struct Wait {
    client: u64,
    req: u64,
    view: u64,
}

#[derive(Default)]
pub struct Views {
    list: Vec<View>,
    last: u64,
    waits: Vec<Wait>,
    loaded: bool,
    /// The views' windows that lie over their session's terminal.
    over: Vec<u32>,
    /// Open views whose window opens by itself as soon as a monitor shows their terminal.
    due: Vec<u64>,
    /// Views opened by themselves, with the window that keeps the keyboard.
    back: Vec<(u64, u32)>,
}

pub fn tools() -> Vec<Json> {
    let texts = |d: &str| json!({ "type": "string", "description": d });
    vec![
        json!({
            "name": ASK,
            "description": "Show a view. Blocks (1-4), answered together, a free note is always possible: {type: \"choice\", question, options: [{label, detail?, image?, open?}]} (one of 2-6; image: absolute path of a png, jpg or svg, or of a short video (mp4, webm, mov, mkv, gif: plays without sound, over and over); open: a page the user can open in the browser to try it, an http(s) address or the absolute path of an HTML file), {type: \"list\", question, items: [{label, detail?, tag?, ticked?}]} (any of up to 50), {type: \"text\", question, hint?}, {type: \"picture\", question, pictures: [{image, label?, detail?, open?}]} (one large, or two side by side as before and after; only to look at, question is its heading: put a choice or text below to ask about it). Render a mockup to a picture yourself. Returns the view's number at once: go on working, or fetch the answer with view_answer. One open view per session. Never ask for passwords or secrets",
            "inputSchema": { "type": "object", "properties": {
                "title": texts("what it is about, a few words"),
                "blocks": { "type": "array", "items": { "type": "object" } },
            }, "required": ["title", "blocks"] },
        }),
        json!({
            "name": ANSWER,
            "description": "The user's answer; waits up to timeout s (default 45, max 604800) and returns the moment they send. Leave it waiting in the background with timeout 86400 (or run `luneo view answer N --wait` as a background command) before you end your turn: only a waiting call wakes you. state open: not answered yet, call again. If you can't wait in the background, tell the user to write to you once they have answered",
            "inputSchema": { "type": "object", "properties": { "view": { "type": "integer" }, "timeout": { "type": "number" } }, "required": ["view"] },
        }),
        json!({
            "name": WITHDRAW,
            "description": "Take a view back that isn't needed any more",
            "inputSchema": { "type": "object", "properties": { "view": { "type": "integer" } }, "required": ["view"] },
        }),
    ]
}

pub fn is_tool(tool: &str) -> bool {
    matches!(tool, ASK | ANSWER | WITHDRAW)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskArgs {
    title: String,
    blocks: Vec<Block>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewArgs {
    view: u64,
    timeout: Option<f64>,
}

type Reply = Option<Result<Json, Error>>;

/// A call of an agent. None: answered later.
pub fn call(app: &mut App, client: u64, req: u64, tool: &str, args: Json) -> Reply {
    let say = |r: Result<Json, String>| {
        Some(Ok(match r {
            Ok(v) => json!({ "text": v.to_string(), "is_error": false }),
            Err(e) => json!({ "text": format!("error: {e}"), "is_error": true }),
        }))
    };
    let who = match caller(app, client) {
        Ok(w) => w,
        Err(e) => return say(Err(e)),
    };
    if tool == ASK {
        return say(serde_json::from_value(args).map_err(|e| e.to_string()).and_then(|a| ask(app, who, a)));
    }
    let a: ViewArgs = match serde_json::from_value(args) {
        Ok(a) => a,
        Err(e) => return say(Err(e.to_string())),
    };
    // Only its own ones.
    let Some(v) = app.core.agents.views.list.iter_mut().find(|v| v.id == a.view && v.who() == who.proc) else {
        return say(Err(format!("no view {} of this session", a.view)));
    };
    if tool == WITHDRAW {
        let id = v.id;
        end(app, id);
        return say(Ok(json!({ "view": id, "state": "withdrawn" })));
    }
    if v.state != State::Open {
        let r = v.report();
        fetched(app, a.view);
        return say(Ok(r));
    }
    let secs = a.timeout.unwrap_or(WAIT_DEFAULT).clamp(0.0, WAIT_MAX);
    app.core.agents.views.waits.push(Wait { client, req, view: a.view });
    crate::capture::control::later(app, Duration::from_secs_f64(secs), move |app| {
        let waits = &mut app.core.agents.views.waits;
        let Some(i) = waits.iter().position(|w| w.client == client && w.req == req) else { return };
        waits.remove(i);
        let v = json!({ "view": a.view, "state": "open", "hint": "not answered yet" });
        crate::ipc::reply(app, client, req, Ok(json!({ "text": v.to_string(), "is_error": false })));
    });
    None
}

struct Who {
    proc: Proc,
    agent: String,
    dir: String,
}

/// The coding agent behind a connection: the followed session above the connected process, else an agent there.
fn caller(app: &App, client: u64) -> Result<Who, String> {
    if !crate::optional::flag(app, ID, "views") {
        return Err("the user has switched views off (luneo: Setup → Features → Agent sessions)".into());
    }
    let mut pid = crate::ipc::peer_pid(app, client).ok_or("who are you?")? as i64;
    let mut found: Option<Who> = None;
    for _ in 0..64 {
        if let Some(s) = app.core.agents.list.iter().find(|s| s.pid == pid)
            && let Some(proc) = Proc::of(pid as i32)
        {
            return Ok(Who { proc, agent: s.agent.command().into(), dir: s.dir.clone() });
        }
        // One luneo doesn't follow: the topmost process of the same agent, not a helper that ends in a moment.
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if let Some(a) = crate::optional::Agent::all().find(|a| a.command() == name.trim())
            && found.as_ref().is_none_or(|f| f.agent == a.command())
            && let Some(proc) = Proc::of(pid as i32)
        {
            let dir = std::fs::read_link(format!("/proc/{pid}/cwd")).map(|d| crate::folders::tilde(&d)).unwrap_or_default();
            found = Some(Who { proc, agent: a.command().into(), dir });
        }
        match super::ppid(pid).filter(|p| *p > 1) {
            Some(p) => pid = p,
            None => break,
        }
    }
    found.ok_or_else(|| "only for the coding agents luneo knows (Claude Code, opencode, agy, Codex, Pi), called from their session".into())
}

/// Checks what an agent describes and makes paths whole.
fn check(a: &mut AskArgs) -> Result<(), String> {
    let text = |what: &str, s: &str, max: usize, needed: bool| match s.chars().count() {
        0 if needed => Err(format!("{what} is empty")),
        n if n > max => Err(format!("{what}: {n} characters, at most {max}")),
        _ if s.chars().any(|c| c.is_control()) => Err(format!("{what}: one line, no control characters")),
        _ => Ok(()),
    };
    text("title", &a.title, 80, true)?;
    if !(1..=BLOCKS).contains(&a.blocks.len()) {
        return Err(format!("1 to {BLOCKS} blocks"));
    }
    for b in &mut a.blocks {
        match b {
            Block::Choice { question, options } => {
                text("question", question, 200, true)?;
                if !OPTIONS.contains(&options.len()) {
                    return Err("choice: 2 to 6 options (a list takes more)".into());
                }
                for o in options {
                    text("label", &o.label, 80, true)?;
                    text("detail", &o.detail, 160, false)?;
                    if !o.image.is_empty() {
                        o.image = picture(&o.image)?;
                    }
                    if !o.open.is_empty() {
                        o.open = page(&o.open)?;
                    }
                }
            }
            Block::List { question, items } => {
                text("question", question, 200, true)?;
                if !ITEMS.contains(&items.len()) {
                    return Err("list: 1 to 50 items".into());
                }
                for i in items {
                    text("label", &i.label, 120, true)?;
                    text("detail", &i.detail, 200, false)?;
                    text("tag", &i.tag, 20, false)?;
                }
            }
            Block::Text { question, hint } => {
                text("question", question, 200, true)?;
                text("hint", hint, 120, false)?;
            }
            Block::Picture { question, pictures } => {
                text("question", question, 200, true)?;
                if !(1..=2).contains(&pictures.len()) {
                    return Err("picture: 1 or 2 pictures (a choice shows up to 6)".into());
                }
                for p in pictures {
                    text("label", &p.label, 80, false)?;
                    text("detail", &p.detail, 160, false)?;
                    p.image = picture(&p.image)?;
                    if !p.open.is_empty() {
                        p.open = page(&p.open)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn ends(path: &Path, of: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| of.contains(&e.to_lowercase().as_str()))
}

/// The whole path of a picture or video that can be shown.
fn picture(p: &str) -> Result<String, String> {
    let path = crate::folders::expand(p);
    if !path.is_absolute() {
        return Err(format!("image {p:?}: an absolute path, please"));
    }
    // A file, not a pipe that would hold luneod up.
    let m = std::fs::metadata(&path).map_err(|e| format!("image {p:?}: {e}"))?;
    let video = ends(&path, &VIDEOS);
    let max = if video { MAX_VIDEO } else { MAX_PICTURE };
    if !m.is_file() || m.len() > max {
        return Err(format!("image {p:?}: a file of at most {} MB, please", max >> 20));
    }
    if !video && !ends(&path, &["png", "jpg", "jpeg", "svg"]) {
        return Err(format!("image {p:?}: png, jpg, svg, or a video ({})", VIDEOS.join(", ")));
    }
    let has = |bin: &str| std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()));
    if video && !(has("ffmpeg") && has("ffprobe")) {
        return Err("a video needs ffmpeg, which isn't installed: show a picture of it".into());
    }
    Ok(path.to_string_lossy().into_owned())
}

/// The address of a page to open in the browser: http(s), or an HTML file.
fn page(p: &str) -> Result<String, String> {
    if p.len() > 2000 || p.chars().any(|c| c.is_control() || c.is_whitespace() && p.contains("://")) {
        return Err("open: not an address".into());
    }
    if ["http://", "https://"].iter().any(|s| p.starts_with(s) && p.len() > s.len()) {
        return Ok(p.into());
    }
    let path = crate::folders::expand(p);
    if !path.is_absolute() || !ends(&path, &["html", "htm"]) || !path.is_file() {
        return Err(format!("open {p:?}: an http(s) address or the absolute path of an HTML file"));
    }
    let mut url = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'/' | b'-' | b'_' | b'.' | b'~' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => url.push(b as char),
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    Ok(url)
}

fn ask(app: &mut App, who: Who, mut a: AskArgs) -> Result<Json, String> {
    check(&mut a)?;
    if let Some(v) = app.core.agents.views.list.iter().find(|v| v.who() == who.proc && v.state == State::Open) {
        return Err(format!("view {} is still open: wait for its answer or withdraw it first", v.id));
    }
    let vs = &mut app.core.agents.views;
    vs.last += 1;
    let v = View {
        id: vs.last, pid: who.proc.pid, start: who.proc.start, agent: who.agent, dir: who.dir, title: a.title, blocks: a.blocks,
        asked: crate::journal::now_ms(), state: State::Open, draft: Json::Null, answer: Json::Null, fetched: false,
    };
    let id = v.id;
    eprintln!("luneod: view {id} from {} (pid {}): {}", v.agent, v.pid, v.questions());
    vs.list.push(v);
    // Old answers of this session.
    let mine: Vec<u64> = vs.list.iter().filter(|v| v.who() == who.proc && v.state != State::Open).map(|v| v.id).collect();
    mine.iter().take(mine.len().saturating_sub(KEEP)).for_each(|old| vs.list.retain(|v| v.id != *old));
    watch(app, who.proc);
    app.core.agents.views.due.push(id);
    let shown = open_due(app);
    tell_user(app, id, !shown && crate::optional::flag(app, ID, "toast_waiting"));
    changed(app);
    Ok(json!({ "view": id, "state": "open", "hint": format!("it opens over your terminal once the user has that on screen, they answer when it suits, maybe hours later. Now leave a wait running in the background, their Send ends it and wakes you: view:answer with timeout 86400 (when your client moves long calls to the background) or `luneo view answer {id} --wait` as a background command. If you can do neither, end your turn by telling the user to write to you once they have answered") }))
}

/// The view goes when its agent does.
fn watch(app: &mut App, who: Proc) {
    let gone = move |app: &mut App| {
        let ids: Vec<u64> = app.core.agents.views.list.iter().filter(|v| v.who() == who).map(|v| v.id).collect();
        ids.into_iter().for_each(|id| end(app, id));
    };
    let Some(fd) = crate::spawn::pidfd(who.pid as u32).filter(|_| who.alive()) else { return gone(app) };
    // A second view of the same agent is watched twice: harmless, both end with it.
    let src = calloop::generic::Generic::new(fd, calloop::Interest::READ, calloop::Mode::Level);
    let r = app.handle().insert_source(src, move |_, _, app: &mut App| {
        gone(app);
        Ok(calloop::PostAction::Remove)
    });
    if let Err(e) = r {
        eprintln!("luneod: view: {e}");
    }
}

fn item_id(id: u64) -> String {
    format!("view:{id}")
}

/// The open view in the panel's list; `loud`: also as a toast.
fn tell_user(app: &mut App, id: u64, loud: bool) {
    let Some(v) = app.core.agents.views.list.iter().find(|v| v.id == id) else { return };
    let item = item(
        id,
        Kind::Needs,
        format!("{} shows you something", v.project()),
        format!("{} · {}", v.title, v.questions()),
        Some((Target::Run("session.view".into(), json!({ "view": id })), "Open")),
    );
    show(app, item, loud);
}

fn item(id: u64, kind: Kind, title: String, body: String, to: Option<(Target, &str)>) -> Item {
    let (target, action) = to.map_or((None, None), |(t, a)| (Some(t), Some(a.to_string())));
    Item {
        id: item_id(id), kind, source: "agents".into(), title, body, urgency: Urgency::Normal, target, action, dismissable: kind == Kind::Notice, created: 0,
        read: false, opened: false, added: None, notif: None,
    }
}

fn show(app: &mut App, item: Item, loud: bool) {
    app.core.items.remove(&item.id);
    if loud {
        crate::status::add_item(app, item);
        super::sound(app);
    } else {
        app.core.items.add(item);
        crate::status::items_changed(app);
    }
}

/// Everything that shows a session's state, and the file.
fn changed(app: &mut App) {
    save(app);
    super::shown_changed(app);
}

/// The view is over: withdrawn, or its agent is gone.
fn end(app: &mut App, id: u64) {
    app.core.agents.views.list.retain(|v| v.id != id);
    settle(app, id, json!({ "view": id, "state": "withdrawn" }));
    if app.core.items.remove(&item_id(id)).is_some() {
        crate::status::items_changed(app);
    }
    changed(app);
}

/// Tells the window and whoever waits for `id`. True: somebody did.
fn settle(app: &mut App, id: u64, v: Json) -> bool {
    crate::ipc::tell_only(app, EVENT, json!({ "view": id }));
    let (now, rest) = std::mem::take(&mut app.core.agents.views.waits).into_iter().partition(|w: &Wait| w.view == id);
    app.core.agents.views.waits = rest;
    let mut heard = false;
    for w in now {
        if crate::ipc::connected(app, w.client) && !app.cap.agent.is_cancelled(w.client, w.req) {
            crate::ipc::reply(app, w.client, w.req, Ok(json!({ "text": v.to_string(), "is_error": false })));
            heard = true;
        }
    }
    heard
}

/// The agent has the answer.
fn fetched(app: &mut App, id: u64) {
    let Some(v) = app.core.agents.views.list.iter_mut().find(|v| v.id == id && !v.fetched) else { return };
    v.fetched = true;
    if app.core.items.remove(&item_id(id)).is_some() {
        crate::status::items_changed(app);
    }
    changed(app);
}

/// The user answered (`answer`) or doesn't want to.
fn close(app: &mut App, id: u64, state: State, answer: Json) -> Result<(), String> {
    let v = app.core.agents.views.list.iter_mut().find(|v| v.id == id && v.state == State::Open).ok_or("this view is over")?;
    (v.state, v.answer, v.draft) = (state, answer, Json::Null);
    let r = v.report();
    if app.core.items.remove(&item_id(id)).is_some() {
        crate::status::items_changed(app);
    }
    if settle(app, id, r) {
        fetched(app, id);
        return Ok(());
    }
    changed(app);
    unfetched(app, id, false);
    Ok(())
}

/// The state luneo knows of the agent behind a view (None: it isn't followed).
fn phase(app: &App, v: &View) -> Option<Phase> {
    app.core.agents.list.iter().find(|s| s.pid == v.pid as i64).map(|s| s.phase).filter(|p| *p != Phase::Other)
}

/// An answer lies there: if the agent's turn is over it won't fetch it by itself, and the user has to know.
fn unfetched(app: &mut App, id: u64, waited: bool) {
    let Some(v) = app.core.agents.views.list.iter().find(|v| v.id == id && v.state == State::Answered && !v.fetched) else { return };
    match phase(app, v) {
        // It gets there; else `turned` comes by when its turn ends.
        Some(p) if !p.ready() => return,
        None if !waited => {
            crate::capture::control::later(app, UNFETCHED, move |app| unfetched(app, id, true));
            return;
        }
        _ => {}
    }
    let window = app.core.agents.list.iter().find(|s| s.pid == v.pid as i64).and_then(|s| s.window.clone());
    let item = item(
        id,
        Kind::Notice,
        format!("Your answer is ready for {}", v.project()),
        format!("{} hasn't fetched it: write “go on” in the session", v.label()),
        window.map(|w| (Target::Window(w), "Go to session")),
    );
    show(app, item, true);
}

/// The sessions' states changed: some turns may have ended with an answer not fetched.
pub fn turned(app: &mut App) {
    let ids: Vec<u64> = app.core.agents.views.list.iter().filter(|v| v.waits() && phase(app, v).is_some_and(Phase::ready)).map(|v| v.id).collect();
    for id in ids {
        // Told already.
        if app.core.items.get(&item_id(id)).is_none() {
            unfetched(app, id, true);
        }
    }
}

/// The open view of the session `pid`.
pub fn open_of(app: &App, pid: i64) -> Option<&View> {
    app.core.agents.views.list.iter().find(|v| v.pid as i64 == pid && v.state == State::Open)
}

/// Whether a view of the session `pid` already tells the user what "is done" would: it is open, or its answer lies there.
pub fn tells(app: &App, pid: i64) -> bool {
    app.core.agents.views.list.iter().any(|v| v.pid as i64 == pid && (v.state == State::Open || v.state == State::Answered && !v.fetched))
}

/// A session waits also while its view does.
pub fn phase_of(app: &App, s: &Session) -> Phase {
    if open_of(app, s.pid).is_some() { Phase::NeedsYou } else { s.phase }
}

/// Whether `item` is an open view whose session has its own row under "Needs you".
pub fn has_row(app: &App, item: &str) -> bool {
    let v = app.core.agents.views.list.iter().find(|v| v.state == State::Open && item == item_id(v.id));
    v.is_some_and(|v| app.core.agents.list.iter().any(|s| s.pid == v.pid as i64))
}

/// For the Agents window: what a session shows.
pub fn brief(app: &App, pid: i64) -> Json {
    let still = |p: &str| !p.is_empty() && !ends(Path::new(p), &VIDEOS);
    open_of(app, pid).map_or(Json::Null, |v| {
        let image = v.blocks.iter().find_map(|b| match b {
            Block::Choice { options, .. } => options.iter().find(|o| still(&o.image)).map(|o| o.image.clone()),
            // The later one: how it is now.
            Block::Picture { pictures, .. } => pictures.iter().rev().find(|p| still(&p.image)).map(|p| p.image.clone()),
            _ => None,
        });
        json!({ "view": v.id, "title": v.title, "questions": v.questions(), "asked": v.asked, "image": image })
    })
}

/// Opens the windows of the views that wait for their terminal, where a monitor shows it now. True: one opened.
fn open_due(app: &mut App) -> bool {
    // The panel has the keyboard: once it is closed.
    if app.core.agents.views.due.is_empty() || crate::panel::is_open(app) {
        return false;
    }
    let mut opened = false;
    for id in app.core.agents.views.due.clone() {
        let pid = app.core.agents.views.list.iter().find(|v| v.id == id && v.state == State::Open).map(|v| v.pid);
        let on = pid.and_then(|p| terminal(app, p)).filter(|t| shown_on(&app.core.wm, *t).is_some());
        if pid.is_some() && on.is_none() {
            continue;
        }
        app.core.agents.views.due.retain(|d| *d != id);
        let Some(term) = on else { continue };
        let keeps = crate::wmc::focused_id(&app.core.wm).filter(|w| *w != term);
        match start(app, id, false) {
            Ok(_) => {
                opened = true;
                app.core.agents.views.back.extend(keeps.map(|w| (id, w)));
                // The toast has done its work.
                if app.core.items.get(&item_id(id)).is_some() {
                    tell_user(app, id, false);
                }
            }
            Err(e) => eprintln!("luneod: view {id}: {e}"),
        }
    }
    opened
}

/// The panel closed: a view that came meanwhile may open now (once the panel has given the keyboard back).
pub fn panel_closed(app: &mut App) {
    if !app.core.agents.views.due.is_empty() {
        crate::capture::control::later(app, Duration::from_millis(50), |app| {
            open_due(app);
        });
    }
}

/// The monitor that shows the window.
fn shown_on(st: &crate::wmc::State, id: u32) -> Option<String> {
    let w = crate::wmc::window(st, id).filter(|w| !w.hidden && !w.minimized)?;
    st.workspaces.iter().find(|s| s.id == w.workspace && s.shown).map(|s| s.output.clone())
}

/// Opens the view's window, or brings it to the front: the user wants it.
pub fn open(app: &mut App, id: u64, dry: bool) -> Result<String, String> {
    if !dry {
        app.core.agents.views.due.retain(|d| *d != id);
        app.core.agents.views.back.retain(|b| b.0 != id);
    }
    if !dry && crate::panel::is_open(app) {
        crate::panel::close(app);
    }
    if dry { effect(app, id).map(|e| format!("would open {e}")) } else { start(app, id, true) }
}

fn effect(app: &App, id: u64) -> Result<String, String> {
    let v = app.core.agents.views.list.iter().find(|v| v.id == id && v.state == State::Open).ok_or("this view is over")?;
    Ok(format!("view {id} of {}", v.project()))
}

/// `asked`: by the user, so the terminal comes to the front; else the window appears where the terminal is.
fn start(app: &mut App, id: u64, asked: bool) -> Result<String, String> {
    let effect = effect(app, id)?;
    let v = app.core.agents.views.list.iter().find(|v| v.id == id && v.state == State::Open).ok_or("this view is over")?;
    let (title, pid) = (title(v), v.pid);
    if let Some(w) = app.core.wm.windows.iter().find(|w| w.app_id == WINDOW && w.title == title).map(|w| w.id) {
        crate::wmc::focus_window(app, w);
        return Ok(format!("showed {effect}"));
    }
    let bin = luneo_proto::apps::program("luneo-agents").to_string_lossy().replace('\'', "'\\''");
    // The session's terminal comes to the front, the window lies over it (`wm_changed`).
    let term = terminal(app, pid);
    let st = &app.core.wm;
    let out = term.and_then(|t| shown_on(st, t)).or_else(|| crate::wmc::active_output(app));
    // Narrower than the app (in a dual view: a half) it lies over: centred there it would leave the screen.
    let tiles = out.as_deref().map(|o| crate::wmc::tiles(st, o)).unwrap_or_default();
    let tile = tiles.iter().filter_map(|t| crate::wmc::window(st, *t)).map(|w| w.place.2).filter(|w| *w > 0).min();
    if let Some(t) = term.filter(|_| asked) {
        crate::wmc::focus_window(app, t);
    }
    let (w, h) = app.output_size(out.as_deref()).unwrap_or((1280.0, 800.0));
    // The window keeps RIM of its room free; a bit of the terminal stays visible on both sides.
    let w = tile.filter(|_| term.is_some()).map_or(w, |tile| w.min(tile as f32 + RIM - 48.0));
    crate::ui::exec_app(app, &format!("exec '{bin}' --view {id} --room {}x{}{}", w as u32, h as u32, if asked { "" } else { " --unasked" }), Some(WINDOW))?;
    Ok(format!("opened {effect}"))
}

/// The window of the terminal the agent `pid` runs in.
fn terminal(app: &App, pid: i32) -> Option<u32> {
    let windows = app.core.wm.windows.iter().filter(|w| w.pid > 0).map(|w| (w.pid as i64, crate::wmc::addr(w.id))).collect();
    let pid = app.core.agents.list.iter().find(|s| s.pid == pid as i64).map_or(pid as i64, |s| s.in_terminal());
    let addr = super::window_of(pid, &windows)?;
    app.core.wm.windows.iter().find(|w| crate::wmc::addr(w.id) == addr).map(|w| w.id)
}

/// The window model changed: a view's new window becomes a dialog of its session's terminal. Without one (the agent runs
/// elsewhere) it stays a window of its own.
pub fn wm_changed(app: &mut App) {
    open_due(app);
    let (st, vs) = (&app.core.wm, &app.core.agents.views);
    let new: Vec<(u32, Option<(u64, i32)>)> = st.windows.iter().filter(|w| w.app_id == WINDOW && !vs.over.contains(&w.id))
        .map(|w| (w.id, vs.list.iter().find(|v| title(v) == w.title).map(|v| (v.id, v.pid)))).collect();
    let alive: Vec<u32> = st.windows.iter().map(|w| w.id).collect();
    app.core.agents.views.over.retain(|id| alive.contains(id));
    for (w, pid) in new {
        // Its title may still be to come.
        let Some((id, pid)) = pid else { continue };
        app.core.agents.views.over.push(w);
        if let Some(t) = terminal(app, pid) {
            // It was born on the active monitor: set_parent would fetch the terminal there from its own.
            if let Some(o) = shown_on(&app.core.wm, t).filter(|o| shown_on(&app.core.wm, w).as_ref() != Some(o)) {
                crate::wmc::show_app(app, w, &o, false);
            }
            crate::wmc::set_parent(app, w, t, (0, 0));
        }
        // It came by itself: the user goes on where they were.
        let vs = &mut app.core.agents.views;
        if let Some(i) = vs.back.iter().position(|b| b.0 == id) {
            let keeps = vs.back.remove(i).1;
            crate::wmc::focus_window_quiet(app, keeps);
        }
    }
}

/// The window's title names the view.
fn title(v: &View) -> String {
    format!("{} · {} #{}", v.title, v.project(), v.id)
}

/// `app.view` from the window: `{do: get | draft | answer | dismiss, view, …}`.
pub fn ipc(app: &mut App, client: u64, p: &Json) -> Result<Json, String> {
    let id = p["view"].as_u64().ok_or("which view?")?;
    let v = app.core.agents.views.list.iter().find(|v| v.id == id && v.state == State::Open).ok_or("this view is over")?;
    if p["do"] == "get" {
        let corner = crate::setup_wm::look(app).rounding;
        return Ok(json!({
            "title": v.title, "window": title(v), "blocks": v.blocks, "asked": v.asked, "draft": v.draft, "project": v.project(), "agent": v.agent, "label": v.label(),
            "pid": v.pid, "corner": corner,
        }));
    }
    // The answer is the user's: an agent doesn't give it itself.
    if crate::ipc::peer_pid(app, client).is_none_or(crate::events::under_agent) {
        return Err("only the user answers a view".into());
    }
    let Some(v) = app.core.agents.views.list.iter_mut().find(|v| v.id == id) else { return Err("this view is over".into()) };
    match p["do"].as_str() {
        Some("draft") => {
            v.draft = p["draft"].clone();
            save(app);
            Ok(json!({}))
        }
        Some("answer") => {
            let a = answer(&v.blocks, &p["draft"])?;
            close(app, id, State::Answered, a).map(|()| json!({}))
        }
        Some("open") => {
            let item = p["item"].as_u64().unwrap_or(u64::MAX) as usize;
            let url = match p["block"].as_u64().and_then(|b| v.blocks.get(b as usize)) {
                Some(Block::Choice { options, .. }) => options.get(item).map(|o| o.open.clone()),
                Some(Block::Picture { pictures, .. }) => pictures.get(item).map(|p| p.open.clone()),
                _ => None,
            };
            let url = url.filter(|u| !u.is_empty()).ok_or("nothing to open there")?;
            crate::browser::open(app, &url).map(|()| json!({}))
        }
        Some("dismiss") => close(app, id, State::Dismissed, Json::Null).map(|()| json!({})),
        d => Err(format!("unknown: {d:?}")),
    }
}

/// What the user filled in (`{values: [index | [ticked…] | text], note}`) in the agent's words.
fn answer(blocks: &[Block], draft: &Json) -> Result<Json, String> {
    let mut out = Vec::new();
    for (b, v) in blocks.iter().zip(draft["values"].as_array().ok_or("no values")?) {
        out.push(match b {
            Block::Choice { question, options } => match v.as_u64() {
                Some(i) => {
                    let o = options.get(i as usize).ok_or("no such option")?;
                    json!({ "question": question, "picked": o.label, "number": i + 1 })
                }
                None => json!({ "question": question, "picked": null }),
            },
            Block::List { question, items } => {
                let on = |i: usize| v[i] == true;
                let list = |yes: bool| items.iter().enumerate().filter(|(i, _)| on(*i) == yes).map(|(_, x)| &x.label).collect::<Vec<_>>();
                json!({ "question": question, "ticked": list(true), "not_ticked": list(false) })
            }
            Block::Text { question, .. } => json!({ "question": question, "text": v.as_str().unwrap_or("").trim() }),
            Block::Picture { question, .. } => json!({ "question": question, "shown": true }),
        });
    }
    let mut a = json!({ "answers": out });
    if let Some(n) = draft["note"].as_str().map(str::trim).filter(|n| !n.is_empty()) {
        a["note"] = json!(n);
    }
    Ok(a)
}

// ---------------------------------------------------------------------------------------------
// Over a restart of luneod: an open question is not lost.

fn file() -> std::path::PathBuf {
    luneo_proto::apps::dir(ID).join("views.json")
}

fn save(app: &App) {
    let l = &app.core.agents.views.list;
    if let Err(e) = write(&file(), l) {
        eprintln!("luneod: views: {e}");
    }
}

fn write(p: &Path, l: &[View]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if l.is_empty() {
        return match std::fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let e = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(p.parent().ok_or("no folder")?).map_err(e)?;
    let new = p.with_extension("new");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new).map_err(e)?;
    f.write_all(&serde_json::to_vec(l).map_err(|e| e.to_string())?).map_err(e)?;
    std::fs::rename(&new, p).map_err(e)
}

/// The app is on (once per run), or it was switched off: then nothing stays.
pub fn sync(app: &mut App, on: bool) {
    if !on {
        let ids: Vec<u64> = app.core.agents.views.list.iter().map(|v| v.id).collect();
        ids.into_iter().for_each(|id| end(app, id));
        return;
    }
    if std::mem::replace(&mut app.core.agents.views.loaded, true) {
        return;
    }
    let Ok(b) = std::fs::read(file()) else { return };
    let mut l: Vec<View> = serde_json::from_slice(&b).map_err(|e| eprintln!("luneod: views: {e}")).unwrap_or_default();
    l.retain(|v| v.who().alive());
    app.core.agents.views.last = l.iter().map(|v| v.id).max().unwrap_or(0);
    app.core.agents.views.list = l.clone();
    for v in l {
        watch(app, v.who());
        match v.state {
            // Its window, or the user's "later", outlived luneod: it doesn't open again by itself.
            State::Open => tell_user(app, v.id, false),
            _ => unfetched(app, v.id, false),
        }
    }
    save(app);
}

/// For `introspect`.
pub fn state(app: &App) -> Json {
    let one = |v: &View| json!({ "view": v.id, "pid": v.pid, "agent": v.agent, "title": v.title, "state": v.state, "fetched": v.fetched, "due": app.core.agents.views.due.contains(&v.id) });
    app.core.agents.views.list.iter().map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: Json) -> Result<AskArgs, String> {
        let mut a: AskArgs = serde_json::from_value(v).map_err(|e| e.to_string())?;
        check(&mut a).map(|()| a)
    }

    #[test]
    fn takes_only_what_it_can_show() {
        let ok = |b: Json| args(json!({ "title": "T", "blocks": b })).is_ok();
        let two = json!([{ "label": "a" }, { "label": "b", "detail": "d" }]);
        assert!(ok(json!([{ "type": "choice", "question": "Q", "options": two }, { "type": "text", "question": "Q" }])));
        assert!(ok(json!([{ "type": "list", "question": "Q", "items": [{ "label": "a", "tag": "bug", "ticked": true }] }])));
        assert!(!ok(json!([])) && !ok(json!([{ "type": "html", "question": "Q" }])));
        assert!(!ok(json!([{ "type": "choice", "question": "Q", "options": [{ "label": "one" }] }])));
        assert!(!ok(json!([{ "type": "text", "question": "Q", "more": 1 }])) && !ok(json!([{ "type": "text", "question": "two\nlines" }])));
        assert!(!ok(json!(vec![json!({ "type": "text", "question": "Q" }); 5])));
        let with = |p: &str| ok(json!([{ "type": "choice", "question": "Q", "options": [{ "label": "a", "image": p }, { "label": "b" }] }]));
        assert!(!with("a.png") && !with("/nowhere/a.png") && !with("/etc/passwd") && !with("/dev/zero"));
        let p = std::env::temp_dir().join(format!("luneo-view-{}.png", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        assert!(with(&p.to_string_lossy()));
        let shots = |n: usize| ok(json!([{ "type": "picture", "question": "Q", "pictures": vec![json!({ "image": p, "label": "Before" }); n] }]));
        assert!(!shots(0) && shots(1) && shots(2) && !shots(3) && !ok(json!([{ "type": "picture", "question": "Q", "pictures": [{ "label": "a" }] }])));
        let h = p.with_file_name(format!("luneo view-{}#.html", std::process::id()));
        std::fs::write(&h, b"x").unwrap();
        let url = page(&h.to_string_lossy()).unwrap();
        assert!(url.starts_with("file:///") && url.ends_with("%23.html") && url.contains("luneo%20view"));
        std::fs::remove_file(&h).unwrap();
        assert!(page(&h.to_string_lossy()).is_err(), "gone");
        assert_eq!(page("http://localhost:8080/a?b=c#d").unwrap(), "http://localhost:8080/a?b=c#d");
        assert!(["javascript:alert(1)", "file:///etc/passwd", "/etc/passwd", "chrome://settings", "https://", "https://a b", "a.html"].iter().all(|u| page(u).is_err()));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn answers_in_the_agents_words() {
        let a = args(json!({ "title": "T", "blocks": [
            { "type": "choice", "question": "Which?", "options": [{ "label": "Grid" }, { "label": "List" }] },
            { "type": "list", "question": "What?", "items": [{ "label": "x" }, { "label": "y" }] },
            { "type": "text", "question": "Name?" },
        ] })).unwrap();
        let r = answer(&a.blocks, &json!({ "values": [1, [false, true], " Games "], "note": " " })).unwrap();
        assert_eq!(r, json!({ "answers": [
            { "question": "Which?", "picked": "List", "number": 2 },
            { "question": "What?", "ticked": ["y"], "not_ticked": ["x"] },
            { "question": "Name?", "text": "Games" },
        ] }));
        let r = answer(&a.blocks, &json!({ "values": [null, [], ""], "note": "none" })).unwrap();
        assert_eq!((&r["answers"][0]["picked"], &r["note"]), (&Json::Null, &json!("none")));
        assert!(answer(&a.blocks, &json!({ "values": [2, [], ""] })).is_err());
    }

    #[test]
    fn survives_a_restart() {
        let me = Proc::of(std::process::id() as i32).unwrap();
        let v = View {
            id: 3, pid: me.pid, start: me.start, agent: "claude".into(), dir: "~/projects/games".into(), title: "T".into(),
            blocks: vec![Block::Text { question: "Q".into(), hint: String::new() }], asked: 1, state: State::Open, draft: json!({ "note": "n" }), answer: Json::Null, fetched: false,
        };
        let p = std::env::temp_dir().join(format!("luneo-views-{}/views.json", me.pid));
        write(&p, std::slice::from_ref(&v)).unwrap();
        let l: Vec<View> = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        assert!(l[0].who().alive() && l[0].blocks == v.blocks && l[0].draft == v.draft);
        assert_eq!((l[0].project(), l[0].label(), title(&l[0])), ("games", "Claude Code", "T · games #3".into()));
        write(&p, &[]).unwrap();
        assert!(!p.exists() && write(&p, &[]).is_ok());
        std::fs::remove_dir(p.parent().unwrap()).unwrap();
    }
}
