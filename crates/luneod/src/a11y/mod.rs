//! Window contents for agents over AT-SPI (M8h): `window_tree` (the visible accessibility tree
//! as indented lines with refs), `window_find`, `window_act` (AT-SPI actions, value changes
//! with undo) and refs in the mouse tools. Windows without a tree (terminals, games) get OCR
//! lines with positions instead.
//!
//! The AT-SPI client runs in its own thread ([`worker`]), started on the first call: luneod
//! without agents never touches the accessibility bus.

pub mod bus;
pub mod tree;
pub mod worker;

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use luneo_proto::Call;
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::capture::agent::Reply;
use worker::{Act, Event, Job, Key, Out, Win, Worker};

pub const TREE: &str = "window_tree";
pub const FIND: &str = "window_find";
pub const ACT: &str = "window_act";
/// The journal action that puts an element's old value back.
pub const RESTORE: &str = "agent.element_restore";

/// Default size of a tree reply (~8k tokens).
const BUDGET: usize = 30_000;
const BUDGET_MAX: usize = 80_000;
const FIND_LIMIT: usize = 20;
/// Between select-all and typing (window_act text fallback).
const TYPE_GAP: Duration = Duration::from_millis(50);

pub fn is_tool(name: &str) -> bool {
    matches!(name, TREE | FIND | ACT)
}

/// Tools that only read an app's content.
pub fn reads(name: &str) -> bool {
    matches!(name, TREE | FIND)
}

type Done = Box<dyn FnOnce(&mut App, Result<Out, String>)>;

#[derive(Default)]
pub struct A11y {
    worker: Option<Worker>,
    next: u64,
    waiting: HashMap<u64, Done>,
    /// Counters for introspection.
    trees: u64,
    acts: u64,
}

pub fn tools() -> Vec<Json> {
    vec![
        json!({
            "name": TREE,
            "description": "Read a window's contents as its accessibility tree: one line per visible element, indented, like `- button \"Send\" [focused] ref=e12`, `- entry \"To\" value=\"…\" ref=e14`, `- paragraph: text… ref=e20`. Only what is showing (scrolled-out content and other tabs are left out; scroll and read again). Refs work in window_act and in the mouse tools (`ref` instead of x, y). window: address (default: the focused window); ref: read only that element's subtree; interactive_only: only controls (buttons, fields, links …). Windows without a tree (terminals, games) return OCR text lines with positions instead. Cheaper and more exact than a screenshot for text and controls.",
            "inputSchema": { "type": "object", "properties": {
                "window": { "type": "string" },
                "ref": { "type": "string" },
                "interactive_only": { "type": "boolean" },
                "max_chars": { "type": "integer", "description": "reply size limit (default 30000)" }
            } }
        }),
        json!({
            "name": FIND,
            "description": "Find elements in a window's accessibility tree: role (e.g. \"button\", \"entry\", \"link\", \"check box\"), name and/or text (case-insensitive substrings). Returns matching lines with refs and their box (window-relative). window: address (default: the focused window).",
            "inputSchema": { "type": "object", "properties": {
                "window": { "type": "string" },
                "role": { "type": "string" },
                "name": { "type": "string" },
                "text": { "type": "string" },
                "limit": { "type": "integer" }
            } }
        }),
        json!({
            "name": ACT,
            "description": "Act on an element by ref (from window_tree / window_find) without moving the mouse: action \"press\" (default: the element's main action: click, press, activate, toggle …; or any AT-SPI action name it has), \"focus\", \"scroll\" (into view), \"set_text\" (replace a field's text with `text`), \"insert_text\" (`text` at `position`, default the caret), \"set_value\" (slider / spin button: `value`), \"select\" / \"deselect\" (an item in a list). Text, value, selection and checked state changes can be undone by the user. Some apps ignore programmatic input (then click or type instead).",
            "inputSchema": { "type": "object", "properties": {
                "ref": { "type": "string" },
                "action": { "type": "string" },
                "text": { "type": "string" },
                "value": { "type": "number" },
                "position": { "type": "integer" }
            }, "required": ["ref"] }
        }),
    ]
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Args {
    window: Option<String>,
    #[serde(rename = "ref")]
    r: Option<String>,
    interactive_only: Option<bool>,
    max_chars: Option<usize>,
    role: Option<String>,
    name: Option<String>,
    text: Option<String>,
    limit: Option<usize>,
    action: Option<String>,
    value: Option<f64>,
    position: Option<i32>,
}

/// "e12" (or "12") → 12.
pub fn parse_ref(s: &str) -> Result<u32, String> {
    let t = s.trim();
    let t = t.strip_prefix("ref=").unwrap_or(t);
    let t = t.strip_prefix('e').unwrap_or(t);
    t.parse().map_err(|_| format!("ref {s:?}: expected e<number> from ui:tree"))
}

/// The window of element `ref` (limited grants check it before reading or acting, ai::scope).
pub fn ref_window(app: &mut App, rs: &str, then: impl FnOnce(&mut App, Result<String, String>) + 'static) {
    let r = match parse_ref(rs) {
        Ok(r) => r,
        Err(e) => return then(app, Err(e)),
    };
    send(
        app,
        move |id| Job::Where { id, r },
        Box::new(move |app: &mut App, res| match res {
            Ok(Out { place: Some((addr, _)), .. }) if !addr.is_empty() => then(app, Ok(addr)),
            Ok(_) => then(app, Err("the element's window is unknown: read the window again".into())),
            Err(e) => then(app, Err(e)),
        }),
    );
}

/// Starts the worker thread on first use.
fn ensure_worker(app: &mut App) -> Result<(), String> {
    if app.cap.a11y.worker.is_some() {
        return Ok(());
    }
    let (tx, rx) = calloop::channel::channel::<Event>();
    app.handle()
        .insert_source(rx, |ev, _, app: &mut App| {
            if let calloop::channel::Event::Msg(Event::Done { id, result }) = ev
                && let Some(done) = app.cap.a11y.waiting.remove(&id)
            {
                done(app, result);
            }
        })
        .map_err(|e| format!("a11y events: {e}"))?;
    app.cap.a11y.worker = Some(Worker::start(tx)?);
    Ok(())
}

fn send(app: &mut App, job: impl FnOnce(u64) -> Job, done: Done) {
    if let Err(e) = ensure_worker(app) {
        return done(app, Err(e));
    }
    app.cap.a11y.next += 1;
    let id = app.cap.a11y.next;
    let r = app.cap.a11y.worker.as_ref().expect("started").send(job(id));
    match r {
        Ok(()) => {
            app.cap.a11y.waiting.insert(id, done);
        }
        Err(e) => {
            app.cap.a11y.worker = None;
            done(app, Err(e));
        }
    }
}

/// The window an agent means: by address or the focused one.
fn window(app: &App, addr: Option<&str>) -> Result<(Win, crate::wintypes::Client), String> {
    let clients = crate::capture::wmlayout::clients(app);
    let active = crate::capture::wmlayout::active_window(app);
    let c = match addr {
        Some(a) => clients
            .into_iter()
            .find(|c| c.address == a)
            .or_else(|| crate::capture::wmlayout::test_client(app, a))
            .ok_or_else(|| format!("no window {a}"))?,
        None => {
            let a = active.clone().ok_or("no focused window: give `window` (address from desktop_state)")?;
            clients.into_iter().find(|c| c.address == a).ok_or("the focused window is gone")?
        }
    };
    if c.pid <= 0 {
        return Err(format!("window {} has no process id", c.address));
    }
    let win = Win {
        addr: c.address.clone(),
        pid: c.pid as u32,
        title: c.title.clone(),
        class: c.class.clone(),
        active: active.as_deref() == Some(c.address.as_str()),
    };
    Ok((win, c))
}

/// Runs a window_tree / window_find / window_act call.
pub fn call(app: &mut App, client: u64, tool: &str, args: Json, reply: Reply) {
    let a: Args = match serde_json::from_value(if args.is_null() { json!({}) } else { args }) {
        Ok(a) => a,
        Err(e) => return reply(app, Err(e.to_string())),
    };
    let root = match a.r.as_deref().map(parse_ref).transpose() {
        Ok(r) => r,
        Err(e) => return reply(app, Err(e)),
    };
    match tool {
        TREE => {
            // With a ref the element's own window is known to the worker.
            let w = if root.is_some() && a.window.is_none() { None } else { Some(window(app, a.window.as_deref())) };
            let w = match w.transpose() {
                Ok(w) => w,
                Err(e) => return reply(app, Err(e)),
            };
            let win = w.as_ref().map(|w| w.0.clone()).unwrap_or_else(|| Win {
                addr: String::new(),
                pid: 0,
                title: String::new(),
                class: String::new(),
                active: false,
            });
            let budget = a.max_chars.unwrap_or(BUDGET).clamp(1000, BUDGET_MAX);
            let interactive_only = a.interactive_only.unwrap_or(false);
            app.cap.a11y.trees += 1;
            let head = w.as_ref().map(|(_, c)| format!("{} {:?} ({})\n", c.class, c.title, c.address)).unwrap_or_default();
            let addr = win.addr.clone();
            send(
                app,
                move |id| Job::Tree { id, win, root, interactive_only, budget },
                Box::new(move |app: &mut App, r| match r {
                    Ok(o) if o.no_tree => ocr_fallback(app, &addr, reply),
                    Ok(o) => reply(app, Ok((head + &o.text, Vec::new()))),
                    Err(e) => reply(app, Err(e)),
                }),
            );
        }
        FIND => {
            if a.role.is_none() && a.name.is_none() && a.text.is_none() {
                return reply(app, Err("give role, name or text".into()));
            }
            let (win, _) = match window(app, a.window.as_deref()) {
                Ok(w) => w,
                Err(e) => return reply(app, Err(e)),
            };
            let limit = a.limit.unwrap_or(FIND_LIMIT).clamp(1, 200);
            let (role, name, text) = (a.role, a.name, a.text);
            let addr = win.addr.clone();
            send(
                app,
                move |id| Job::Find { id, win, role, name, text, limit },
                Box::new(move |app: &mut App, r| match r {
                    Ok(o) if o.no_tree => ocr_fallback(app, &addr, reply),
                    Ok(o) => reply(app, Ok((o.text, Vec::new()))),
                    Err(e) => reply(app, Err(e)),
                }),
            );
        }
        ACT => {
            let Some(r) = root else { return reply(app, Err("ref missing".into())) };
            let act = match a.action.as_deref().unwrap_or("press") {
                "press" | "click" | "default" => Act::Do(None),
                "focus" => Act::Focus,
                "scroll" | "scroll_into_view" => Act::Scroll,
                "set_text" => match a.text {
                    Some(t) => Act::SetText(t),
                    None => return reply(app, Err("set_text needs text".into())),
                },
                "insert_text" => match a.text {
                    Some(t) => Act::InsertText(t, a.position),
                    None => return reply(app, Err("insert_text needs text".into())),
                },
                "set_value" => match a.value {
                    Some(v) => Act::SetValue(v),
                    None => return reply(app, Err("set_value needs value".into())),
                },
                "select" => Act::Select(true),
                "deselect" => Act::Select(false),
                other => Act::Do(Some(other.to_string())),
            };
            // Where the element is decides whether the user's input pauses it.
            send(
                app,
                move |id| Job::Window { id, r },
                Box::new(move |app: &mut App, w| match w {
                    Ok(o) => act_on(app, client, r, act, o.text, reply),
                    Err(e) => reply(app, Err(e)),
                }),
            );
        }
        _ => reply(app, Err(format!("unknown tool {tool}"))),
    }
}

/// `window_act` once the element's window is known.
fn act_on(app: &mut App, client: u64, r: u32, act: Act, addr: String, reply: Reply) {
    if let Err(e) = crate::capture::control::ready_for_element(app, &addr) {
        return reply(app, Err(e));
    }
    app.cap.a11y.acts += 1;
    let agent = app.cap.agent.grants.get(&client).map(|g| g.agent.clone()).unwrap_or_else(|| "agent".into());
    send(
        app,
        move |id| Job::Act { id, r, act },
        Box::new(move |app: &mut App, res| match res {
            Ok(o) => {
                if let Some((fwd, inv, key)) = o.undo {
                    app.core.journal.set_origin(Some(agent));
                    app.core.journal.record(Call { name: RESTORE.into(), params: fwd }, Call { name: RESTORE.into(), params: inv }, key);
                    app.core.journal.set_origin(None);
                }
                if o.click
                    && let Some((addr, (x, y, w, h))) = o.place.clone()
                {
                    if global_box(app, &addr, (x, y, w, h)).is_none() {
                        return reply(app, Err(format!("{}: the window is hidden; focus it first (window_focus)", o.text)));
                    }
                    let args = json!({ "window": addr, "x": x as f64 + w as f64 / 2.0, "y": y as f64 + h as f64 / 2.0 });
                    let head = o.text;
                    return crate::capture::control::call(
                        app,
                        Some(client),
                        crate::capture::control::CLICK,
                        args,
                        Box::new(move |app: &mut App, r| reply(app, r.map(|_| (head, Vec::new())))),
                    );
                }
                if let Some((addr, ext)) = &o.place {
                    mark(app, addr, *ext);
                }
                match o.typing {
                    Some((addr, keys)) => type_into(app, client, addr, keys.into(), o.text, reply),
                    None => reply(app, Ok((o.text, Vec::new()))),
                }
            }
            Err(e) => reply(app, Err(e)),
        }),
    );
}

/// Keyboard steps into a window after the element got focus (see [`Out::typing`]), with a
/// short gap between steps (a select-all's Ctrl must be up before the text; once a page
/// reloaded, Ctrl+Shift+R (verify)).
fn type_into(app: &mut App, client: u64, addr: String, mut keys: std::collections::VecDeque<Key>, head: String, reply: Reply) {
    use crate::capture::control;
    let Some(k) = keys.pop_front() else { return reply(app, Ok((head, Vec::new()))) };
    let (tool, args) = match k {
        Key::Press(k) => (control::KEY, json!({ "keys": k, "window": addr })),
        Key::Text(t) => (control::TYPE, json!({ "text": t, "window": addr })),
    };
    control::call(
        app,
        Some(client),
        tool,
        args,
        Box::new(move |app: &mut App, r| {
            if let Err(e) = r {
                return reply(app, Err(e));
            }
            if keys.is_empty() {
                return reply(app, Ok((head, Vec::new())));
            }
            let mut next = Some((addr, keys, head, reply));
            let t = app.handle().insert_source(calloop::timer::Timer::from_duration(TYPE_GAP), move |_, _, app: &mut App| {
                if let Some((addr, keys, head, reply)) = next.take() {
                    type_into(app, client, addr, keys, head, reply);
                }
                calloop::timer::TimeoutAction::Drop
            });
            if let Err(e) = t {
                eprintln!("luneod: a11y typing timer: {e}");
            }
        }),
    );
}

/// Global logical box of an element in a window on a visible workspace.
fn global_box(app: &App, addr: &str, (x, y, w, h): (i32, i32, i32, i32)) -> Option<(f64, f64, f64, f64)> {
    let c = crate::capture::wmlayout::client(app, addr)?;
    if !crate::capture::wmlayout::shown(app, &c) {
        return None;
    }
    // Clipped to what the output shows (none while its view is zoomed).
    let (vx, vy, vw, vh) = crate::capture::wmlayout::visible_rect(app, &c).ok()?;
    let (bx, by) = (c.at.0 as f64 + x as f64, c.at.1 as f64 + y as f64);
    let (x0, y0, x1, y1) = (bx.max(vx as f64), by.max(vy as f64), (bx + w as f64).min((vx + vw) as f64), (by + h as f64).min((vy + vh) as f64));
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

/// The frame around an element an agent acted on (not for hidden windows: the pill says it).
fn mark(app: &mut App, addr: &str, ext: (i32, i32, i32, i32)) {
    if let Some(b) = global_box(app, addr, ext) {
        crate::capture::control::show_frame(app, b);
    }
}

/// Mouse tools with `ref`: resolves it to the element's centre (window-relative), then runs
/// `then` with x, y and window filled in.
pub fn with_ref(app: &mut App, mut args: Json, reply: Reply, then: impl FnOnce(&mut App, Json, Reply) + 'static) {
    let Some(rs) = args.get("ref").and_then(|v| v.as_str()).map(str::to_string) else { return then(app, args, reply) };
    // luneo's own panel rows (panel:rows): their place right now.
    if rs.starts_with("panel:") {
        if args.get("x").is_some() || args.get("y").is_some() || args.get("image").is_some() {
            return reply(app, Err("give either ref or x, y".into()));
        }
        let r2 = rs.clone();
        return crate::panel::settled(
            app,
            move |app| crate::panel::ref_point(app, &r2),
            move |app, r| match r {
                Ok((x, y)) => {
                    if let Some(o) = args.as_object_mut() {
                        o.remove("ref");
                        o.remove("window");
                        o.insert("x".into(), json!(x));
                        o.insert("y".into(), json!(y));
                        o.insert("global".into(), json!(true));
                    }
                    then(app, args, reply)
                }
                Err(e) => reply(app, Err(e)),
            },
        );
    }
    let r = match parse_ref(&rs) {
        Ok(r) => r,
        Err(e) => return reply(app, Err(e)),
    };
    if let Some(o) = args.as_object_mut() {
        o.remove("ref");
    }
    if args.get("x").is_some() || args.get("y").is_some() || args.get("image").is_some() || args.get("global").is_some() {
        return reply(app, Err("give either ref or x, y".into()));
    }
    send(
        app,
        move |id| Job::Where { id, r },
        Box::new(move |app: &mut App, res| match res {
            Ok(Out { place: Some((addr, (x, y, w, h))), text, .. }) => {
                if addr.is_empty() {
                    return reply(app, Err("the element's window is unknown: read the window again".into()));
                }
                args["window"] = json!(addr);
                args["x"] = json!(x as f64 + w as f64 / 2.0);
                args["y"] = json!(y as f64 + h as f64 / 2.0);
                then(
                    app,
                    args,
                    Box::new(move |app: &mut App, r| reply(app, r.map(|(t, imgs)| (format!("{text}: {t}"), imgs)))),
                )
            }
            Ok(_) => reply(app, Err("the element has no position".into())),
            Err(e) => reply(app, Err(e)),
        }),
    );
}

/// No accessibility tree: OCR lines of the window grab with their boxes (window-relative).
fn ocr_fallback(app: &mut App, addr: &str, reply: Reply) {
    let c = crate::capture::wmlayout::client(app, addr);
    let Some(c) = c else { return reply(app, Err(format!("no window {addr}"))) };
    let langs = crate::capture::out::ocr_languages(app);
    let size = c.size;
    let head = format!(
        "{} {:?} ({}) has no accessibility tree (the app isn't on the accessibility bus); OCR text lines with boxes relative to the window (use them with `window` in the mouse tools):\n",
        c.class, c.title, c.address
    );
    // A test monitor's window fills it (B-194): grab the monitor.
    let src = if crate::capture::testmon::is_test(&c.output) {
        crate::capture::wl::Source::Output(c.output.clone())
    } else {
        crate::capture::wl::Source::Window(c.stable_id.clone())
    };
    crate::capture::wl::grab(
        app,
        src,
        false,
        Box::new(move |app: &mut App, r| match r {
            Ok(shot) => {
                let f = if shot.w > 0 && size.0 > 0 { size.0 as f64 / shot.w as f64 } else { 1.0 };
                crate::capture::out::background(
                    app,
                    "luneo-ocr",
                    move || crate::capture::out::tesseract_lines(&shot, &langs),
                    move |app: &mut App, r| match r {
                        Ok(lines) if lines.is_empty() => reply(app, Ok((head + "(no text found)", Vec::new()))),
                        Ok(lines) => {
                            let mut s = head;
                            for l in lines {
                                let (x, y, w, h) = l.rect;
                                let p = |v: u32| (v as f64 * f).round() as i64;
                                s += &format!("- text {:?} at {},{} {}x{}\n", tree::short(&l.text, 200), p(x), p(y), p(w), p(h));
                            }
                            reply(app, Ok((s, Vec::new())))
                        }
                        Err(e) => reply(app, Err(e)),
                    },
                );
            }
            Err(e) => reply(app, Err(format!("no accessibility tree and the window grab failed: {e}"))),
        }),
    );
}

/// Undo of an element change (journal action `agent.element_restore`): waits for the worker.
pub fn restore(app: &mut App, params: Json) -> Result<String, String> {
    ensure_worker(app)?;
    let (tx, rx) = mpsc::channel();
    app.cap.a11y.worker.as_ref().expect("started").send(Job::Restore { params, done: tx })?;
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "the app didn't answer".to_string())?
}

/// Where luneod notes that it switched toolkit accessibility on (`luneo uninstall --restore`
/// switches it off again only then).
pub const ENABLED_MARKER: &str = "luneo/a11y-enabled";

/// Switches toolkit accessibility on once (gsettings, persistent), so apps that read it only at
/// start (Chromium, Electron) bring up their dormant bridge; GTK registers anyway, Qt6 follows.
/// The bus launcher reads gsettings only when it starts: its `IsEnabled` is set as well.
/// Runs in a child shell: no wait at start.
pub fn enable_bridge(app: &mut App) {
    if !crate::spawn::has("gsettings") {
        return;
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| "/tmp".into());
    let marker = state.join(ENABLED_MARKER);
    let key = "org.gnome.desktop.interface toolkit-accessibility";
    let sh = format!(
        "[ \"$(gsettings get {key})\" = true ] || {{ gsettings set {key} true && mkdir -p '{dir}' && : > '{m}'; }}; \
         busctl --user set-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled b true",
        dir = marker.parent().map(|d| d.display().to_string()).unwrap_or_default(),
        m = marker.display()
    );
    let argv: Vec<String> = ["sh", "-c", &sh].iter().map(|s| s.to_string()).collect();
    if let Err(e) = crate::spawn::spawn(app, &argv, None) {
        eprintln!("luneod: toolkit accessibility: {e}");
    }
}

pub fn state(app: &App) -> Json {
    let a = &app.cap.a11y;
    json!({ "running": a.worker.is_some(), "waiting": a.waiting.len(), "trees": a.trees, "acts": a.acts })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_parse() {
        assert_eq!(parse_ref("e12"), Ok(12));
        assert_eq!(parse_ref("ref=e7"), Ok(7));
        assert_eq!(parse_ref("3"), Ok(3));
        assert!(parse_ref("x").is_err());
    }
}
