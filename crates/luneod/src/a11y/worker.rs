//! The AT-SPI worker thread: owns the accessibility bus connection (made on the first job),
//! maps windows to accessible frames, keeps element refs and runs element actions.
//! Apps can be slow to answer: nothing here runs on luneod's event loop.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dbus::arg::Variant;
use serde_json::{Value as Json, json};

use super::bus::{self, ACCESSIBLE, ACTION, Bus, COMPONENT, Call, EDITABLE, Obj, REGISTRY, ROOT, SELECTION, TEXT, VALUE};
use super::tree::{self, Node};

/// How long a tree read may take.
const TREE_TIME: Duration = Duration::from_secs(6);
const CALL_TIME: Duration = Duration::from_secs(3);
/// Refs kept before they're all dropped (agents then read the tree again).
const MAX_REFS: usize = 60_000;
/// Chromium wakes its page tree on the first GetAttributes: wait at most this long for it.
const WAKE_MAX: Duration = Duration::from_secs(3);
const WAKE_POLL: Duration = Duration::from_millis(100);

/// The window a job is about (from luneo-wm's window list).
#[derive(Clone, Debug)]
pub struct Win {
    pub addr: String,
    pub pid: u32,
    pub title: String,
    pub class: String,
    pub active: bool,
}

#[derive(Clone, Debug)]
pub enum Act {
    /// An AT-SPI action by name (None: the default one: click / press / activate …).
    Do(Option<String>),
    Focus,
    Scroll,
    SetText(String),
    InsertText(String, Option<i32>),
    SetValue(f64),
    Select(bool),
}

pub enum Job {
    Tree { id: u64, win: Win, root: Option<u32>, interactive_only: bool, budget: usize },
    Find { id: u64, win: Win, role: Option<String>, name: Option<String>, text: Option<String>, limit: usize },
    /// Where an element is: (window address, x, y, w, h relative to the window).
    Where { id: u64, r: u32 },
    Act { id: u64, r: u32, act: Act },
    /// The window address an element belongs to (in `Out::text`).
    Window { id: u64, r: u32 },
    /// Undo: put an element's old value back (blocking caller waits on `done`).
    Restore { params: Json, done: mpsc::Sender<Result<String, String>> },
}

#[derive(Debug, Default)]
pub struct Out {
    pub text: String,
    /// The element's window and box (window-relative), for refs in mouse tools and the frame.
    pub place: Option<(String, (i32, i32, i32, i32))>,
    /// Journal entry: (forward params, inverse params, key).
    pub undo: Option<(Json, Json, String)>,
    /// No accessibility tree for this window (fallback: OCR).
    pub no_tree: bool,
    /// The element lacks the interface (Chromium: no EditableText; GTK4 rows: no Action): it
    /// has focus now, the rest goes through the keyboard: window address and steps.
    pub typing: Option<(String, Vec<Key>)>,
    /// Neither action nor focus (GTK4 rows): click the element's centre with the pointer.
    pub click: bool,
}

/// A keyboard step of [`Out::typing`].
#[derive(Debug, Clone)]
pub enum Key {
    Press(String),
    Text(String),
}

pub enum Event {
    Done { id: u64, result: Result<Out, String> },
}

pub struct Worker {
    tx: mpsc::Sender<Job>,
}

impl Worker {
    pub fn start(events: calloop::channel::Sender<Event>) -> Result<Worker, String> {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("luneo-a11y".into())
            .spawn(move || run(rx, events))
            .map_err(|e| format!("a11y worker: {e}"))?;
        Ok(Worker { tx })
    }

    pub fn send(&self, job: Job) -> Result<(), String> {
        self.tx.send(job).map_err(|_| "a11y worker stopped".to_string())
    }
}

#[derive(Default)]
struct Refs {
    by_id: HashMap<u32, (Obj, String)>,
    ids: HashMap<Obj, u32>,
    next: u32,
}

impl Refs {
    fn get(&mut self, o: &Obj, win: &str) -> u32 {
        if let Some(&r) = self.ids.get(o) {
            if let Some(e) = self.by_id.get_mut(&r) {
                e.1 = win.to_string();
            }
            return r;
        }
        if self.ids.len() >= MAX_REFS {
            self.ids.clear();
            self.by_id.clear();
        }
        self.next += 1;
        self.ids.insert(o.clone(), self.next);
        self.by_id.insert(self.next, (o.clone(), win.to_string()));
        self.next
    }

    fn of(&self, r: u32) -> Result<(Obj, String), String> {
        self.by_id.get(&r).cloned().ok_or_else(|| format!("unknown ref e{r}: read the window again (ui:tree)"))
    }
}

struct State {
    bus: Option<Bus>,
    refs: Refs,
}

impl State {
    fn bus(&mut self) -> Result<&Bus, String> {
        if self.bus.as_ref().is_none_or(|b| !b.connected()) {
            self.bus = Some(Bus::connect()?);
        }
        Ok(self.bus.as_ref().expect("just set"))
    }
}

fn run(rx: mpsc::Receiver<Job>, events: calloop::channel::Sender<Event>) {
    let mut st = State { bus: None, refs: Refs::default() };
    while let Ok(job) = rx.recv() {
        let (id, result) = match job {
            Job::Tree { id, win, root, interactive_only, budget } => (id, tree_job(&mut st, &win, root, interactive_only, budget)),
            Job::Find { id, win, role, name, text, limit } => (id, find_job(&mut st, &win, role, name, text, limit)),
            Job::Where { id, r } => (id, where_job(&mut st, r)),
            Job::Act { id, r, act } => (id, act_job(&mut st, r, act)),
            Job::Window { id, r } => (id, st.refs.of(r).map(|(_, w)| Out { text: w, ..Out::default() })),
            Job::Restore { params, done } => {
                let _ = done.send(restore(&mut st, &params));
                continue;
            }
        };
        if events.send(Event::Done { id, result }).is_err() {
            break;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Windows

/// The accessible frame of a window; Ok(None): the app isn't on the accessibility bus.
fn frame_of(b: &Bus, win: &Win) -> Result<Option<Obj>, String> {
    let registry = Obj::new(REGISTRY, ROOT);
    let apps = b.call(Call::new(&registry, ACCESSIBLE, "GetChildren"), CALL_TIME).map(|m| bus::obj_list(&m)).unwrap_or_default();
    let names: Vec<String> = apps.iter().map(|a| a.bus.clone()).collect();
    let pids = b.pid_of(&names);
    let mine: Vec<&Obj> = apps
        .iter()
        .zip(&pids)
        .filter(|(_, p)| p.is_some_and(|p| p == win.pid || crate::capture::launch::descends(p, win.pid)))
        .map(|(a, _)| a)
        .collect();
    if mine.is_empty() {
        return Ok(None);
    }
    // Every toplevel of those apps with its name and state.
    let mut frames: Vec<Obj> = Vec::new();
    for a in &mine {
        if let Some(m) = b.call(Call::new(a, ACCESSIBLE, "GetChildren"), CALL_TIME) {
            frames.extend(bus::obj_list(&m).into_iter().filter(|o| !o.is_null()));
        }
    }
    if frames.is_empty() {
        return Ok(None);
    }
    let mut calls = Vec::new();
    for f in &frames {
        calls.push(Call::prop(f, ACCESSIBLE, "Name"));
        calls.push(Call::new(f, ACCESSIBLE, "GetState"));
    }
    let r = b.batch(&calls, CALL_TIME);
    let info: Vec<(String, u64)> = (0..frames.len())
        .map(|i| (r[i * 2].as_ref().and_then(bus::prop_str).unwrap_or_default(), r[i * 2 + 1].as_ref().map(bus::states).unwrap_or(0)))
        .collect();
    let title = win.title.trim();
    let pick = |ok: &dyn Fn(&str, u64) -> bool| -> Option<Obj> {
        let hits: Vec<usize> = (0..frames.len()).filter(|&i| ok(info[i].0.trim(), info[i].1)).collect();
        (hits.len() == 1).then(|| frames[hits[0]].clone())
    };
    let found = pick(&|n, _| !n.is_empty() && n == title)
        .or_else(|| pick(&|n, _| !n.is_empty() && (title.starts_with(n) || n.starts_with(title))))
        .or_else(|| pick(&|n, _| !n.is_empty() && (title.contains(n) || n.contains(title))))
        .or_else(|| win.active.then(|| pick(&|_, s| s & tree::S_ACTIVE != 0)).flatten())
        .or_else(|| (frames.len() == 1).then(|| frames[0].clone()));
    match found {
        Some(f) => Ok(Some(f)),
        None => {
            let names: Vec<String> = info.iter().map(|(n, _)| format!("{n:?}")).collect();
            Err(format!(
                "{} has {} accessible windows and none matches the title {:?} ({}); focus the window and try again",
                win.class,
                frames.len(),
                win.title,
                names.join(", ")
            ))
        }
    }
}

/// Reads a window's tree (waking a dormant Chromium page tree first).
fn read_window(st: &mut State, win: &Win, root: Option<u32>) -> Result<Option<(Obj, Vec<Node>)>, String> {
    let deadline = Instant::now() + TREE_TIME;
    let start = match root {
        Some(r) => Some(st.refs.of(r)?.0),
        None => frame_of(st.bus()?, win)?,
    };
    let Some(start) = start else { return Ok(None) };
    let b = st.bus()?;
    // Chromium keeps its page tree dormant until a client asks for attributes.
    let _ = b.call(Call::new(&start, ACCESSIBLE, "GetAttributes"), CALL_TIME);
    let mut nodes = tree::read(b, &start, tree::MAX_NODES, deadline);
    let empty_docs: Vec<Obj> = nodes
        .iter()
        .filter(|n| n.role().starts_with("document") && n.children.is_empty() && n.has(tree::S_SHOWING))
        .filter_map(|n| n.obj.clone())
        .collect();
    if !empty_docs.is_empty() {
        for d in &empty_docs {
            let _ = b.call(Call::new(d, ACCESSIBLE, "GetAttributes"), CALL_TIME);
        }
        // The page tree comes up asynchronously (~1 s): poll the documents' child counts.
        let until = (Instant::now() + WAKE_MAX).min(deadline - Duration::from_secs(2));
        while Instant::now() < until {
            std::thread::sleep(WAKE_POLL);
            let calls: Vec<Call> = empty_docs.iter().map(|d| Call::prop(d, ACCESSIBLE, "ChildCount")).collect();
            if b.batch(&calls, CALL_TIME).iter().any(|m| m.as_ref().and_then(bus::prop_i64).is_some_and(|n| n > 0)) {
                break;
            }
        }
        nodes = tree::read(b, &start, tree::MAX_NODES, deadline);
    }
    if nodes.first().is_some_and(|n| n.has(tree::S_DEFUNCT) || (n.role == 0 && n.name.is_empty() && n.children.is_empty())) {
        return Err("the element is gone (read the window again)".into());
    }
    Ok(Some((start, nodes)))
}

fn tree_job(st: &mut State, win: &Win, root: Option<u32>, interactive_only: bool, budget: usize) -> Result<Out, String> {
    let Some((_, nodes)) = read_window(st, win, root)? else { return Ok(Out { no_tree: true, ..Out::default() }) };
    let addr = match root {
        Some(r) => st.refs.of(r)?.1,
        None => win.addr.clone(),
    };
    let refs = &mut st.refs;
    let mut text = tree::write(&nodes, interactive_only, budget, &mut |o| refs.get(o, &addr));
    if nodes.len() >= tree::MAX_NODES {
        text += &format!("(read the first {} elements; load a ref for more)\n", tree::MAX_NODES);
    }
    Ok(Out { text, ..Out::default() })
}

fn find_job(
    st: &mut State,
    win: &Win,
    role: Option<String>,
    name: Option<String>,
    text: Option<String>,
    limit: usize,
) -> Result<Out, String> {
    let Some((_, nodes)) = read_window(st, win, None)? else { return Ok(Out { no_tree: true, ..Out::default() }) };
    let hits = tree::find(&nodes, role.as_deref(), name.as_deref(), text.as_deref());
    if hits.is_empty() {
        return Ok(Out { text: "no matching element (visible ones only; scrolled-out content isn't read)".into(), ..Out::default() });
    }
    let mut out = String::new();
    for &i in hits.iter().take(limit) {
        let n = &nodes[i];
        let r = n.obj.as_ref().map_or(0, |o| st.refs.get(o, &win.addr));
        let line = tree::describe(n).unwrap_or_else(|| n.role().to_string());
        let at = n.ext.filter(|e| e.2 > 0 && e.3 > 0).map_or(String::new(), |(x, y, w, h)| format!(" at {x},{y} {w}x{h}"));
        out += &format!("- {line} ref=e{r}{at}\n");
    }
    if hits.len() > limit {
        out += &format!("… {} more (narrow the search)\n", hits.len() - limit);
    }
    Ok(Out { text: out, ..Out::default() })
}

// ---------------------------------------------------------------------------------------------
// One element

/// A node's details read fresh.
fn node(b: &Bus, o: &Obj) -> Result<Node, String> {
    let calls = [
        Call::new(o, ACCESSIBLE, "GetRole"),
        Call::new(o, ACCESSIBLE, "GetState"),
        Call::prop(o, ACCESSIBLE, "Name"),
        Call::new(o, COMPONENT, "GetExtents").arg(tree::COORD_WINDOW),
    ];
    let r = b.batch(&calls, CALL_TIME);
    if r[0].is_none() && r[1].is_none() {
        return Err("the element is gone or doesn't answer (read the window again)".into());
    }
    let n = Node {
        obj: Some(o.clone()),
        role: r[0].as_ref().and_then(|m| m.read1::<u32>().ok()).unwrap_or(0),
        states: r[1].as_ref().map(bus::states).unwrap_or(0),
        name: r[2].as_ref().and_then(bus::prop_str).map(|s| tree::clean(&s)).unwrap_or_default(),
        ext: r[3].as_ref().and_then(bus::extents),
        ..Node::default()
    };
    if n.has(tree::S_DEFUNCT) {
        return Err("the element is gone (read the window again)".into());
    }
    Ok(n)
}

fn label(n: &Node) -> String {
    if n.name.is_empty() { n.role().to_string() } else { format!("{} {:?}", n.role(), tree::short(&n.name, 60)) }
}

fn where_job(st: &mut State, r: u32) -> Result<Out, String> {
    let (o, win) = st.refs.of(r)?;
    let n = node(st.bus()?, &o)?;
    let ext = n.ext.filter(|e| e.2 > 0 && e.3 > 0).ok_or_else(|| format!("{} has no position on screen", label(&n)))?;
    if !n.has(tree::S_SHOWING) {
        return Err(format!("{} isn't showing (scrolled out or hidden): ui_edit:act scroll first", label(&n)));
    }
    Ok(Out { text: label(&n), place: Some((win, ext)), ..Out::default() })
}

fn text_of(b: &Bus, o: &Obj) -> Option<String> {
    b.call(Call::new(o, TEXT, "GetText").arg(0i32).arg(-1i32), CALL_TIME).and_then(|m| m.read1::<String>().ok())
}

fn ok_bool(m: Option<dbus::Message>, what: &str) -> Result<(), String> {
    match m.map(|m| m.read1::<bool>()) {
        Some(Ok(true)) => Ok(()),
        Some(Ok(false)) => Err(format!("the app refused {what}")),
        Some(Err(_)) | None => Err(format!("{what} isn't supported by this element")),
    }
}

/// The default action's index: click / press / activate / toggle / jump, else the first one.
fn action_index(b: &Bus, o: &Obj, want: Option<&str>) -> Result<(i32, String), String> {
    let m = b.call(Call::new(o, ACTION, "GetActions"), CALL_TIME).ok_or("this element has no actions")?;
    let acts: Vec<(String, String, String)> = m.read1().map_err(|_| "this element has no actions".to_string())?;
    if acts.is_empty() {
        return Err("this element has no actions".into());
    }
    let names: Vec<String> = acts.iter().map(|a| a.0.clone()).collect();
    let i = match want {
        Some(w) => names.iter().position(|n| n.eq_ignore_ascii_case(w)).ok_or_else(|| format!("no action {w:?}; it has {}", names.join(", ")))?,
        None => ["click", "press", "activate", "toggle", "jump", "open", "select"]
            .iter()
            .find_map(|d| names.iter().position(|n| n.eq_ignore_ascii_case(d)))
            // Scrolling or a context menu is never the main action (GTK4 grid cells offer only
            // `listitem.scroll-to`).
            .or_else(|| names.iter().position(|n| !["scroll", "menu"].iter().any(|x| n.to_lowercase().contains(x))))
            .ok_or_else(|| format!("this element has no main action (only {})", names.join(", ")))?,
    };
    Ok((i as i32, names[i].clone()))
}

fn checkable(n: &Node) -> bool {
    n.has(tree::S_CHECKABLE) || matches!(n.role(), "check box" | "switch" | "toggle button" | "check menu item" | "radio button" | "radio menu item")
}

fn checked(n: &Node) -> bool {
    n.has(tree::S_CHECKED) || n.has(tree::S_PRESSED)
}

fn key(o: &Obj, kind: &str) -> String {
    format!("a11y:{}{}:{kind}", o.bus, o.path)
}

fn target_json(o: &Obj) -> Json {
    json!({ "bus": o.bus, "path": o.path })
}

fn act_job(st: &mut State, r: u32, act: Act) -> Result<Out, String> {
    let (o, win) = st.refs.of(r)?;
    let b = st.bus()?;
    let n = node(b, &o)?;
    let place = n.ext.filter(|e| e.2 > 0 && e.3 > 0).map(|e| (win.clone(), e));
    let what = label(&n);
    let mut out = Out { place, ..Out::default() };
    match act {
        Act::Do(name) => {
            let (i, aname) = match action_index(b, &o, name.as_deref()) {
                Ok(x) => x,
                // No main action (GTK4 list rows and grid cells): what a person would do.
                Err(e) if name.is_none() => {
                    if win.is_empty() {
                        return Err(format!("{e}: click it with mouse:click and ref=e{r}"));
                    }
                    // A list row (GTK4 sidebar): selecting it moves no keyboard focus, a click
                    // activates it. The main thread clicks only in a visible window and falls
                    // back to the error otherwise.
                    if n.role() == "list item" && out.place.is_some() {
                        out.text = format!("clicked {what} (it has no action)");
                        out.click = true;
                        return Ok(out);
                    }
                    // An item of a grid or table: select it, then Enter opens it (no undo: it's
                    // an activation, not a selection change).
                    let mut sel = Out::default();
                    if select(b, &o, true, &what, &mut sel).is_ok() {
                        out.text = format!("activated {what} (select + Enter: it has no action)");
                        out.typing = Some((win.clone(), vec![Key::Press("Return".into())]));
                        return Ok(out);
                    }
                    if ok_bool(b.call(Call::new(&o, COMPONENT, "GrabFocus"), CALL_TIME), "focusing").is_ok() {
                        out.text = format!("activated {what} (focus + Enter: it has no action)");
                        out.typing = Some((win.clone(), vec![Key::Press("Return".into())]));
                        return Ok(out);
                    }
                    if out.place.is_none() {
                        return Err(format!("{e} and no position"));
                    }
                    out.text = format!("clicked {what} (it has no action)");
                    out.click = true;
                    return Ok(out);
                }
                Err(e) => return Err(e),
            };
            let before = checkable(&n).then(|| checked(&n));
            ok_bool(b.call(Call::new(&o, ACTION, "DoAction").arg(i), CALL_TIME), &format!("action {aname}"))?;
            out.text = format!("{} {what}", if aname.is_empty() { "pressed".to_string() } else { format!("{aname} on") });
            if let Some(was) = before {
                // A check box or switch: the way back is its old checked state.
                std::thread::sleep(Duration::from_millis(80));
                let now = node(b, &o).map(|n| checked(&n)).unwrap_or(was);
                if now != was {
                    out.text += &format!(" (now {})", if now { "checked" } else { "unchecked" });
                    let mut fwd = target_json(&o);
                    fwd["kind"] = json!("checked");
                    fwd["value"] = json!(now);
                    let mut inv = target_json(&o);
                    inv["kind"] = json!("checked");
                    inv["value"] = json!(was);
                    inv["label"] = json!(what);
                    fwd["label"] = json!(what);
                    out.undo = Some((fwd, inv, key(&o, "checked")));
                }
            }
        }
        Act::Focus => {
            ok_bool(b.call(Call::new(&o, COMPONENT, "GrabFocus"), CALL_TIME), "focus")?;
            out.text = format!("focused {what}");
        }
        Act::Scroll => {
            // ATSPI_SCROLL_ANYWHERE
            ok_bool(b.call(Call::new(&o, COMPONENT, "ScrollTo").arg(6u32), CALL_TIME), "scrolling into view")?;
            out.text = format!("scrolled {what} into view");
            // The box moved: read it again.
            std::thread::sleep(Duration::from_millis(120));
            out.place = node(b, &o).ok().and_then(|n| n.ext).filter(|e| e.2 > 0 && e.3 > 0).map(|e| (win.clone(), e));
        }
        Act::SetText(t) | Act::InsertText(t, _) if n.has(tree::S_READ_ONLY) => {
            let _ = t;
            return Err(format!("{what} is read-only"));
        }
        Act::SetText(t) => {
            let old = text_of(b, &o);
            if let Err(e) = ok_bool(b.call(Call::new(&o, EDITABLE, "SetTextContents").arg(t.clone()), CALL_TIME), "setting the text") {
                return type_instead(b, &o, &win, out, &what, true, t, e);
            }
            out.text = format!("set the text of {what}");
            text_undo(&mut out, &o, &n, &what, old, t);
        }
        Act::InsertText(t, pos) => {
            let old = text_of(b, &o);
            let pos = match pos {
                Some(p) => p,
                None => b
                    .call(Call::prop(&o, TEXT, "CaretOffset"), CALL_TIME)
                    .and_then(|m| bus::prop_i64(&m))
                    .filter(|p| *p >= 0)
                    .map(|p| p as i32)
                    .unwrap_or_else(|| old.as_ref().map_or(0, |s| s.chars().count() as i32)),
            };
            let len = t.chars().count() as i32;
            if let Err(e) = ok_bool(b.call(Call::new(&o, EDITABLE, "InsertText").arg(pos).arg(t.clone()).arg(len), CALL_TIME), "inserting text") {
                return type_instead(b, &o, &win, out, &what, false, t, e);
            }
            out.text = format!("inserted text into {what} at {pos}");
            let new = text_of(b, &o).unwrap_or_default();
            text_undo(&mut out, &o, &n, &what, old, new);
        }
        Act::SetValue(v) => {
            let (old, now) = apply_value(b, &o, v, &what)?;
            out.text = format!("{what}: {} → {}", tree::fmt_num(old), tree::fmt_num(now));
            if now != old {
                let mut fwd = target_json(&o);
                fwd["kind"] = json!("value");
                fwd["value"] = json!(now);
                fwd["label"] = json!(what);
                let mut inv = fwd.clone();
                inv["value"] = json!(old);
                out.undo = Some((fwd, inv, key(&o, "value")));
            }
        }
        Act::Select(on) => select(b, &o, on, &what, &mut out)?,
    }
    Ok(out)
}

/// No EditableText: focus the element so the caller can type into its window.
#[allow(clippy::too_many_arguments)]
fn type_instead(b: &Bus, o: &Obj, win: &str, mut out: Out, what: &str, replace: bool, t: String, why: String) -> Result<Out, String> {
    if win.is_empty() {
        return Err(why);
    }
    ok_bool(b.call(Call::new(o, COMPONENT, "GrabFocus"), CALL_TIME), "focusing").map_err(|_| why)?;
    out.text = format!("{} {what} (typed: the app has no text interface, so no undo)", if replace { "filled in" } else { "typed into" });
    let mut keys = vec![Key::Press(if replace { "ctrl+a" } else { "End" }.into())];
    keys.push(if t.is_empty() { Key::Press("BackSpace".into()) } else { Key::Text(t) });
    out.typing = Some((win.to_string(), keys));
    Ok(out)
}

/// Selects or deselects an item in its parent's Selection (with undo).
fn select(b: &Bus, o: &Obj, on: bool, what: &str, out: &mut Out) -> Result<(), String> {
    let parent = b.call(Call::prop(o, ACCESSIBLE, "Parent"), CALL_TIME).and_then(|m| {
        let v = m.read1::<Variant<(String, dbus::Path)>>().ok()?;
        Some(Obj::new(v.0.0, v.0.1.to_string()))
    });
    let parent = parent.filter(|p| !p.is_null()).ok_or("the element has no parent to select in")?;
    let idx = b
        .call(Call::new(o, ACCESSIBLE, "GetIndexInParent"), CALL_TIME)
        .and_then(|m| m.read1::<i32>().ok())
        .filter(|i| *i >= 0)
        .ok_or("the element's position in its list is unknown")?;
    let old = selected(b, &parent)?;
    let m = if on { "SelectChild" } else { "DeselectChild" };
    ok_bool(b.call(Call::new(&parent, SELECTION, m).arg(idx), CALL_TIME), if on { "selecting" } else { "deselecting" })?;
    out.text = format!("{} {what}", if on { "selected" } else { "deselected" });
    let now = selected(b, &parent).unwrap_or_default();
    if now != old {
        let mut fwd = target_json(&parent);
        fwd["kind"] = json!("selection");
        fwd["value"] = json!(now);
        fwd["label"] = json!(format!("selection around {what}"));
        let mut inv = fwd.clone();
        inv["value"] = json!(old);
        out.undo = Some((fwd, inv, key(&parent, "selection")));
    }
    Ok(())
}

fn text_undo(out: &mut Out, o: &Obj, n: &Node, what: &str, old: Option<String>, new: String) {
    // Password fields: their text must not end up in the journal file.
    if n.role() == "password text" {
        out.text += " (no undo for password fields)";
        return;
    }
    let Some(old) = old.filter(|o| *o != new) else { return };
    let mut fwd = target_json(o);
    fwd["kind"] = json!("text");
    fwd["value"] = json!(new);
    fwd["label"] = json!(what);
    let mut inv = fwd.clone();
    inv["value"] = json!(old);
    out.undo = Some((fwd, inv, key(o, "text")));
}

/// Sets a Value element and waits (≤ 0.5 s) until it reads back changed: apps apply it
/// asynchronously (Chromium). Returns (old, now).
fn apply_value(b: &Bus, o: &Obj, v: f64, what: &str) -> Result<(f64, f64), String> {
    let read = || b.call(Call::prop(o, VALUE, "CurrentValue"), CALL_TIME).and_then(|m| bus::prop_f64(&m));
    let old = read().ok_or_else(|| format!("{what} has no value"))?;
    if old == v {
        return Ok((old, old));
    }
    set_value(b, o, v)?;
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(50));
        if let Some(now) = read().filter(|n| *n != old) {
            return Ok((old, now));
        }
    }
    Err(format!("{what} stayed at {} (the app ignores programmatic values): use the mouse or arrow keys", tree::fmt_num(old)))
}

fn set_value(b: &Bus, o: &Obj, v: f64) -> Result<(), String> {
    let c = Call::new(o, "org.freedesktop.DBus.Properties", "Set")
        .arg(VALUE.to_string())
        .arg("CurrentValue".to_string())
        .arg(Variant(v));
    b.call(c, CALL_TIME).map(|_| ()).ok_or_else(|| "setting the value failed".to_string())
}

/// Indices of the selected children of a Selection container.
fn selected(b: &Bus, parent: &Obj) -> Result<Vec<i32>, String> {
    let n = b
        .call(Call::prop(parent, SELECTION, "NSelectedChildren"), CALL_TIME)
        .and_then(|m| bus::prop_i64(&m))
        .ok_or("this list doesn't support selection")?;
    let calls: Vec<Call> = (0..n.clamp(0, 500) as i32).map(|i| Call::new(parent, SELECTION, "GetSelectedChild").arg(i)).collect();
    let kids: Vec<Obj> = b.batch(&calls, CALL_TIME).into_iter().filter_map(|m| m.as_ref().and_then(bus::obj)).collect();
    let calls: Vec<Call> = kids.iter().map(|k| Call::new(k, ACCESSIBLE, "GetIndexInParent")).collect();
    let mut idx: Vec<i32> = b.batch(&calls, CALL_TIME).into_iter().filter_map(|m| m.and_then(|m| m.read1::<i32>().ok())).collect();
    idx.sort_unstable();
    Ok(idx)
}

/// Undo of an element change: puts `value` back.
fn restore(st: &mut State, p: &Json) -> Result<String, String> {
    let o = Obj::new(p["bus"].as_str().unwrap_or(""), p["path"].as_str().unwrap_or(""));
    if o.is_null() {
        return Err("no element".into());
    }
    let what = p["label"].as_str().unwrap_or("element").to_string();
    let b = st.bus()?;
    let gone = || format!("{what} is gone (the app was closed or changed)");
    match p["kind"].as_str() {
        Some("text") => {
            let t = p["value"].as_str().unwrap_or("").to_string();
            ok_bool(b.call(Call::new(&o, EDITABLE, "SetTextContents").arg(t), CALL_TIME), "setting the text").map_err(|_| gone())?;
            Ok(format!("text of {what} restored"))
        }
        Some("value") => {
            let v = p["value"].as_f64().ok_or("value missing")?;
            let (_, now) = apply_value(b, &o, v, &what)?;
            Ok(format!("{what} back to {}", tree::fmt_num(now)))
        }
        Some("checked") => {
            let want = p["value"].as_bool().unwrap_or(false);
            let n = node(b, &o).map_err(|_| gone())?;
            if checked(&n) != want {
                let (i, _) = action_index(b, &o, None)?;
                ok_bool(b.call(Call::new(&o, ACTION, "DoAction").arg(i), CALL_TIME), "toggling")?;
            }
            Ok(format!("{what} {}", if want { "checked" } else { "unchecked" }))
        }
        Some("selection") => {
            let want: Vec<i32> = p["value"].as_array().map(|a| a.iter().filter_map(|v| v.as_i64().map(|x| x as i32)).collect()).unwrap_or_default();
            let _ = b.call(Call::new(&o, SELECTION, "ClearSelection"), CALL_TIME).ok_or_else(gone)?;
            for i in &want {
                let _ = b.call(Call::new(&o, SELECTION, "SelectChild").arg(*i), CALL_TIME);
            }
            Ok(format!("{what} restored"))
        }
        k => Err(format!("unknown element change {k:?}")),
    }
}
