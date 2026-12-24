//! luneo's own xdg-desktop-portal backend (W7): `org.freedesktop.impl.portal.desktop.luneo` with
//! ScreenCast, Screenshot and RemoteDesktop, for the luneo session (XDG_CURRENT_DESKTOP=luneo,
//! contrib/portal). Runs inside luneod while it is on luneo-wm.
//!
//! - The user's choice (a screen, a window, a region, or no) is a list in luneo's panel; picking
//!   a row is the approval. Agents can't pick: their input is refused while a request waits
//!   (control::blocked), and the rows are no registry actions.
//! - ScreenCast streams are luneo-cast processes (portalcast.rs), one per shared source; the
//!   node ids go back to the frontend, which hands the client a PipeWire remote limited to them.
//! - Screenshot grabs through capture::wl and writes a PNG into the screenshot folder;
//!   PickColor uses the colour overlay.
//! - RemoteDesktop injects through luneo-wm's virtual pointer and keyboard (devices of its own,
//!   dropped with the session).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use dbus::Message;
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::blocking::LocalConnection;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::{MatchRule, MessageType};
use serde_json::{Value as Json, json};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;
use xkbcommon::xkb;

use super::portalcast;
use super::wl::Source;
use crate::app::{App, GlobalData};

struct Fd(std::os::fd::RawFd);
impl std::os::fd::AsFd for Fd {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection, which lives in `App` as long as the source.
        unsafe { std::os::fd::BorrowedFd::borrow_raw(self.0) }
    }
}

pub const NAME: &str = "org.freedesktop.impl.portal.desktop.luneo";
const CAST: &str = "org.freedesktop.impl.portal.ScreenCast";
const REMOTE: &str = "org.freedesktop.impl.portal.RemoteDesktop";
const SHOT: &str = "org.freedesktop.impl.portal.Screenshot";
const ACCESS: &str = "org.freedesktop.impl.portal.Access";
const FILE: &str = "org.freedesktop.impl.portal.FileChooser";
const SESSION: &str = "org.freedesktop.impl.portal.Session";
const REQUEST: &str = "org.freedesktop.impl.portal.Request";

/// Responses: success, cancelled by the user, ended another way.
const OK: u32 = 0;
const CANCELLED: u32 = 1;
const OTHER: u32 = 2;

/// Source types (ScreenCast): monitor, window. Device types (RemoteDesktop): keyboard, pointer.
const MONITOR: u32 = 1;
const WINDOW: u32 = 2;
const KEYBOARD: u32 = 1;
const POINTER: u32 = 2;
/// How long the user has to choose.
const ASK_TIMEOUT: Duration = Duration::from_secs(120);

/// One shared stream of a session.
#[derive(Clone, Debug)]
pub struct Stream {
    pub node: u32,
    /// Output name (empty for a window).
    pub output: String,
    /// Window address (empty for an output or region).
    pub window: String,
    /// The region's origin and size in the output's physical pixels (outputs: all of it).
    pub crop: Option<(u32, u32, u32, u32)>,
    /// Logical position in the layout and size, as reported to the client.
    pub pos: (i32, i32),
    pub size: (i32, i32),
    pub kind: u32,
}

#[derive(Default)]
struct Session {
    app_id: String,
    remote: bool,
    /// Asked for: source types, several sources, cursor mode; devices.
    types: u32,
    cursor: u32,
    devices: u32,
    /// Granted.
    started: bool,
    streams: Vec<Stream>,
    ptrs: HashMap<String, ZwlrVirtualPointerV1>,
    ptr_layout: Option<ZwlrVirtualPointerV1>,
    kb: Option<(ZwpVirtualKeyboardV1, xkb::State)>,
}

/// What can be shared.
#[derive(Clone, Debug)]
pub enum Choice {
    Output(String),
    Window { addr: String, stable: String },
    Region,
    /// RemoteDesktop alone: control without sharing.
    Control,
}

/// What kind of request it is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// ScreenCast.
    Cast,
    /// RemoteDesktop with a picture.
    Remote,
    /// RemoteDesktop without one.
    Control,
    Shot,
    Access,
}

/// The open request, as the approval popup shows it.
pub struct Asked {
    pub app: String,
    pub kind: Kind,
    /// The current choice (None: nothing to choose from), its name and its line with ←→.
    pub pick: Option<Choice>,
    pub label: String,
    pub choice: String,
    pub at: usize,
    pub of: usize,
    /// Access: the frontend's question and its explanation.
    pub title: String,
    pub detail: String,
    /// What a RemoteDesktop request may use.
    pub devices: &'static str,
    pub left: Duration,
}

enum AskFor {
    /// ScreenCast / RemoteDesktop Start of this session.
    Start(String),
    Screenshot,
    /// Access.AccessDialog (the frontend's permission question, e.g. a non-interactive screenshot).
    Access,
}

struct Ask {
    id: u64,
    msg: Message,
    handle: String,
    what: AskFor,
    app: String,
    kind: Kind,
    title: String,
    detail: String,
    devices: u32,
    /// Choice, name, line with ←→.
    choices: Vec<(Choice, String, String)>,
    sel: usize,
    until: std::time::Instant,
}

#[derive(Default)]
pub struct Portal {
    conn: Option<LocalConnection>,
    inbox: Rc<RefCell<Vec<Message>>>,
    owner: bool,
    sessions: HashMap<String, Session>,
    ask: Option<Ask>,
    /// PickColor / region requests waiting for the overlay, and Start replies waiting for nodes.
    waiting: HashMap<String, Message>,
    /// Requests granted but not answered yet (region being drawn, stream starting): handle →
    /// session ("" for a screenshot). Request.Close ends them.
    pending: HashMap<String, String>,
    /// The unique bus name of xdg-desktop-portal (the owner of org.freedesktop.portal.Desktop):
    /// the only caller accepted on the impl interfaces.
    frontend: Option<String>,
    next: u64,
    /// Requests answered (introspection).
    answered: u64,
    /// Calls refused (not from the frontend, or input while luneo asks something).
    refused: u64,
}

const FRONTEND: &str = "org.freedesktop.portal.Desktop";
/// Takes the portal's bus name (on luneo-wm: the luneo session's portals.conf points here).
pub fn start(app: &mut App) {
    if app.cap.portal.conn.is_some() {
        return;
    }
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::Session) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            eprintln!("luneod: portal: session bus: {e}");
            return;
        }
    };
    let inbox = app.cap.portal.inbox.clone();
    conn.start_receive(
        MatchRule::new(),
        Box::new(move |m, _| {
            inbox.borrow_mut().push(m);
            true
        }),
    );
    match conn.request_name(NAME, false, true, false) {
        Ok(dbus::blocking::stdintf::org_freedesktop_dbus::RequestNameReply::PrimaryOwner) => {
            app.cap.portal.owner = true;
            eprintln!("luneod: serving {NAME}");
        }
        Ok(r) => eprintln!("luneod: portal: {NAME} is taken ({r:?})"),
        Err(e) => {
            eprintln!("luneod: portal: {NAME}: {e}");
            return;
        }
    }
    // The frontend's name: who may call, and when it goes, everything it asked for ends.
    let rule = MatchRule::new_signal("org.freedesktop.DBus", "NameOwnerChanged").with_sender("org.freedesktop.DBus");
    if let Err(e) = conn.add_match_no_cb(&rule.match_str()) {
        eprintln!("luneod: portal: NameOwnerChanged: {e}");
    }
    app.cap.portal.frontend = name_owner(&conn, FRONTEND);
    let fd = conn.channel().watch().fd;
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(c) = &app.cap.portal.conn else { return Ok(PostAction::Remove) };
        if c.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: portal: session bus lost");
            app.cap.portal.conn = None;
            return Ok(PostAction::Remove);
        }
        pump(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: portal: bus source: {e}");
        return;
    }
    app.cap.portal.conn = Some(conn);
    pump(app);
}

fn pump(app: &mut App) {
    loop {
        let Some(c) = &app.cap.portal.conn else { return };
        while let Ok(true) = c.process(Duration::ZERO) {}
        let msgs = std::mem::take(&mut *app.cap.portal.inbox.borrow_mut());
        if msgs.is_empty() {
            c.channel().flush();
            return;
        }
        for m in msgs {
            handle(app, m);
        }
    }
}

fn name_owner(conn: &LocalConnection, name: &str) -> Option<String> {
    let p = conn.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", Duration::from_secs(1));
    p.method_call::<(String,), _, _, _>("org.freedesktop.DBus", "GetNameOwner", (name,)).ok().map(|(o,)| o)
}

/// Whether `m` comes from the portal frontend (asked again when the cached owner doesn't match:
/// the frontend may have started after luneod).
fn from_frontend(app: &mut App, m: &Message) -> bool {
    let Some(sender) = m.sender().map(|s| s.to_string()) else { return false };
    if app.cap.portal.frontend.as_deref() == Some(sender.as_str()) {
        return true;
    }
    let owner = app.cap.portal.conn.as_ref().and_then(|c| name_owner(c, FRONTEND));
    app.cap.portal.frontend = owner;
    app.cap.portal.frontend.as_deref() == Some(sender.as_str())
}

/// The frontend went away (or was replaced): nothing it asked for may go on.
fn frontend_gone(app: &mut App) {
    let sessions: Vec<String> = app.cap.portal.sessions.keys().cloned().collect();
    for s in sessions {
        close_session(app, &s, false);
    }
    app.cap.portal.pending.clear();
    app.cap.portal.waiting.clear();
    crate::filechooser::frontend_gone(app);
    if app.cap.portal.ask.take().is_some() {
        crate::approve::share_gone(app);
    }
}

fn signal(app: &mut App, m: &Message) {
    if !bus_signal(m.sender().as_deref(), m.path().as_deref(), m.interface().as_deref(), m.member().as_deref()) {
        return;
    }
    let Ok((name, old, new)) = m.read3::<String, String, String>() else { return };
    if name != FRONTEND {
        return;
    }
    if !old.is_empty() && app.cap.portal.frontend.as_deref() == Some(old.as_str()) {
        frontend_gone(app);
    }
    app.cap.portal.frontend = (!new.is_empty()).then_some(new);
}

/// A NameOwnerChanged from the bus itself. The match rule also lets through signals any client
/// sends to us directly: a forged one must not make its sender the trusted frontend.
fn bus_signal(sender: Option<&str>, path: Option<&str>, iface: Option<&str>, member: Option<&str>) -> bool {
    sender == Some("org.freedesktop.DBus")
        && path == Some("/org/freedesktop/DBus")
        && iface == Some("org.freedesktop.DBus")
        && member == Some("NameOwnerChanged")
}

fn send(app: &App, m: Message) {
    if let Some(c) = &app.cap.portal.conn {
        let _ = c.send(m);
        c.channel().flush();
    }
}

fn error(m: &Message, name: &str, text: &str) -> Message {
    let text = std::ffi::CString::new(text.replace('\0', "")).unwrap_or_default();
    m.error(&dbus::strings::ErrorName::new(name).expect("valid error name"), &text)
}

/// Answers a deferred call of another module (the file chooser).
pub(crate) fn answer(app: &mut App, ret: Message, code: u32, results: PropMap) {
    reply(app, ret, code, results);
}

/// Answers a deferred call: `ret` is the call's prepared method_return.
fn reply(app: &mut App, ret: Message, code: u32, results: PropMap) {
    app.cap.portal.answered += 1;
    send(app, ret.append2(code, results));
}

pub(crate) fn v<T: RefArg + 'static>(x: T) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(x))
}

fn props(iface: &str) -> PropMap {
    let mut p = PropMap::new();
    match iface {
        CAST => {
            p.insert("AvailableSourceTypes".into(), v(MONITOR | WINDOW));
            p.insert("AvailableCursorModes".into(), v(1u32 | 2u32));
            p.insert("version".into(), v(5u32));
        }
        REMOTE => {
            p.insert("AvailableDeviceTypes".into(), v(KEYBOARD | POINTER));
            p.insert("version".into(), v(2u32));
        }
        SHOT => {
            p.insert("version".into(), v(2u32));
        }
        FILE => {
            p.insert("version".into(), v(4u32));
        }
        _ => {}
    }
    p
}

fn handle(app: &mut App, m: Message) {
    if m.msg_type() == MessageType::Signal {
        return signal(app, &m);
    }
    if m.msg_type() != MessageType::MethodCall {
        return;
    }
    let member = m.member().map(|s| s.to_string()).unwrap_or_default();
    let iface = m.interface().map(|s| s.to_string()).unwrap_or_default();
    let path = m.path().map(|s| s.to_string()).unwrap_or_default();
    // Only xdg-desktop-portal may use the backend: anyone else could skip its permission checks
    // (permission_store_checked) or drive another app's session.
    if iface.starts_with("org.freedesktop.impl.portal.") && !from_frontend(app, &m) {
        app.cap.portal.refused += 1;
        if !m.get_no_reply() {
            send(app, error(&m, "org.freedesktop.DBus.Error.AccessDenied", "only xdg-desktop-portal may call this"));
        }
        return;
    }
    let r: Result<Option<Message>, String> = match (iface.as_str(), member.as_str()) {
        ("org.freedesktop.DBus.Peer", "Ping") => Ok(Some(m.method_return())),
        ("org.freedesktop.DBus.Properties", "Get") => {
            let (i, name): (String, String) = m.read2().unwrap_or_default();
            match props(&i).remove(&name) {
                Some(val) => Ok(Some(m.method_return().append1(val))),
                None => Ok(Some(error(&m, "org.freedesktop.DBus.Error.UnknownProperty", "no such property"))),
            }
        }
        ("org.freedesktop.DBus.Properties", "GetAll") => {
            let i: String = m.read1().unwrap_or_default();
            Ok(Some(m.method_return().append1(props(&i))))
        }
        (SESSION, "Close") => {
            close_session(app, &path, false);
            Ok(Some(m.method_return()))
        }
        (REQUEST, "Close") => {
            if !crate::filechooser::closed(app, &path) {
                close_request(app, &path);
            }
            Ok(Some(m.method_return()))
        }
        (CAST | REMOTE, "CreateSession") => create_session(app, &m, iface == REMOTE),
        (CAST, "SelectSources") => select_sources(app, &m),
        (REMOTE, "SelectDevices") => select_devices(app, &m),
        (CAST | REMOTE, "Start") => start_session(app, &m, m.method_return(), iface == REMOTE),
        (REMOTE, n) if n.starts_with("Notify") => {
            notify(app, &m, n);
            Ok(Some(m.method_return()))
        }
        (SHOT, "Screenshot") => screenshot(app, &m, m.method_return()),
        (SHOT, "PickColor") => pick_color(app, &m, m.method_return()),
        (ACCESS, "AccessDialog") => access(app, &m, m.method_return()),
        (FILE, "OpenFile") => crate::filechooser::request(app, &m, crate::filechooser::Kind::Open),
        (FILE, "SaveFile") => crate::filechooser::request(app, &m, crate::filechooser::Kind::Save),
        (FILE, "SaveFiles") => crate::filechooser::request(app, &m, crate::filechooser::Kind::SaveFiles),
        _ => Ok(Some(error(&m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("unknown method {iface}.{member}")))),
    };
    match r {
        Ok(Some(reply)) => {
            if !m.get_no_reply() {
                send(app, reply);
            }
        }
        Ok(None) => {}
        Err(e) => send(app, error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e)),
    }
}

fn create_session(app: &mut App, m: &Message, remote: bool) -> Result<Option<Message>, String> {
    let (_handle, session, app_id): (dbus::Path, dbus::Path, String) = m.read3().map_err(|e| e.to_string())?;
    let s = Session { app_id, remote, cursor: 1, ..Default::default() };
    app.cap.portal.sessions.insert(session.to_string(), s);
    let mut res = PropMap::new();
    res.insert("session_id".into(), v(session.to_string()));
    app.cap.portal.answered += 1;
    Ok(Some(m.method_return().append2(OK, res)))
}

fn select_sources(app: &mut App, m: &Message) -> Result<Option<Message>, String> {
    let (_handle, session, _app_id, opts): (dbus::Path, dbus::Path, String, PropMap) = m.read4().map_err(|e| e.to_string())?;
    let s = app.cap.portal.sessions.get_mut(&session.to_string()).ok_or("no such session")?;
    s.types = dbus::arg::prop_cast::<u32>(&opts, "types").copied().unwrap_or(MONITOR);
    s.cursor = dbus::arg::prop_cast::<u32>(&opts, "cursor_mode").copied().unwrap_or(1);
    if s.types == 0 {
        s.types = MONITOR;
    }
    Ok(Some(m.method_return().append2(OK, PropMap::new())))
}

fn select_devices(app: &mut App, m: &Message) -> Result<Option<Message>, String> {
    let (_handle, session, _app_id, opts): (dbus::Path, dbus::Path, String, PropMap) = m.read4().map_err(|e| e.to_string())?;
    let s = app.cap.portal.sessions.get_mut(&session.to_string()).ok_or("no such session")?;
    s.devices = dbus::arg::prop_cast::<u32>(&opts, "types").copied().unwrap_or(KEYBOARD | POINTER);
    Ok(Some(m.method_return().append2(OK, PropMap::new())))
}

// ---------------------------------------------------------------------------------------------
// The question (crate::approve shows it)

/// What can be chosen: screens, a region, windows (choice, name, line).
fn choices(app: &App, types: u32) -> Vec<(Choice, String, String)> {
    let mut v = Vec::new();
    if types & MONITOR != 0 {
        for o in super::user_outputs(app) {
            v.push((Choice::Output(o.name.clone()), o.name.clone(), format!("{} · {}×{}", o.name, o.w as i32, o.h as i32)));
        }
        v.push((Choice::Region, "a region".into(), "a region you draw".into()));
    }
    if types & WINDOW != 0 {
        for c in super::wmlayout::clients(app).into_iter().filter(|c| c.mapped && !c.stable_id.is_empty()) {
            let title = if c.title.is_empty() { c.class.clone() } else { c.title.clone() };
            let line = format!("window: {title}");
            v.push((Choice::Window { addr: c.address.clone(), stable: c.stable_id.clone() }, title, line));
        }
    }
    v
}

fn who(app_id: &str) -> String {
    if app_id.is_empty() { "An app".into() } else { app_id.to_string() }
}

/// What a request asks for.
struct New {
    handle: String,
    what: AskFor,
    app: String,
    kind: Kind,
    title: String,
    detail: String,
    devices: u32,
    choices: Vec<(Choice, String, String)>,
}

/// Puts the question to the user. The monitor in use is proposed first; nothing is shared by a quick
/// Enter (the popup's yes is held).
fn ask(app: &mut App, msg: Message, new: New) {
    if let Some(old) = app.cap.portal.ask.take() {
        reply(app, old.msg, OTHER, PropMap::new());
    }
    app.cap.portal.next += 1;
    let id = app.cap.portal.next;
    let New { handle, what, app: from, kind, title, detail, devices, choices } = new;
    let here = super::focused_output(app).unwrap_or_default();
    let sel = choices.iter().position(|c| matches!(&c.0, Choice::Output(n) if *n == here)).unwrap_or(0);
    let until = std::time::Instant::now() + ASK_TIMEOUT;
    app.cap.portal.ask = Some(Ask { id, msg, handle, what, app: from, kind, title, detail, devices, choices, sel, until });
    crate::approve::ask_share(app);
    super::control::later(app, ASK_TIMEOUT, move |app| {
        if let Some(a) = app.cap.portal.ask.take_if(|a| a.id == id) {
            reply(app, a.msg, CANCELLED, PropMap::new());
            crate::approve::share_gone(app);
        }
    });
}

/// The open request, for the popup.
pub fn asked(app: &App) -> Option<Asked> {
    let a = app.cap.portal.ask.as_ref()?;
    let (pick, label, choice) = a.choices.get(a.sel).cloned().map_or_else(Default::default, |(c, l, s)| (Some(c), l, s));
    Some(Asked {
        app: a.app.clone(),
        kind: a.kind,
        pick,
        label,
        choice,
        at: a.sel,
        of: a.choices.len(),
        title: a.title.clone(),
        detail: a.detail.clone(),
        devices: devices_text(a.devices),
        left: a.until.saturating_duration_since(std::time::Instant::now()),
    })
}

/// ←→: another choice.
pub fn step(app: &mut App, d: i64) {
    if let Some(a) = app.cap.portal.ask.as_mut().filter(|a| !a.choices.is_empty()) {
        a.sel = (a.sel as i64 + d).rem_euclid(a.choices.len() as i64) as usize;
    }
}

/// The user's answer to the open request (`yes`: with the current choice).
pub fn answered(app: &mut App, yes: bool) {
    let Some(mut a) = app.cap.portal.ask.take() else { return };
    if !yes || a.sel >= a.choices.len() {
        return reply(app, a.msg, CANCELLED, PropMap::new());
    }
    match a.choices.swap_remove(a.sel).0 {
        Choice::Region => {
            let Ask { msg, what, handle, .. } = a;
            app.cap.portal.pending.insert(handle.clone(), String::new());
            // Later, once the popup has gone: the overlay takes the keyboard.
            super::control::later(app, Duration::from_millis(150), move |app| region(app, msg, what, handle));
        }
        c => granted(app, a.msg, a.what, &a.handle, Some(c_to_pick(c))),
    }
}

/// "A region…": the capture overlay draws it; its area comes back here.
fn region(app: &mut App, msg: Message, what: AskFor, handle: String) {
    if !app.cap.portal.pending.contains_key(&handle) {
        // Request.Close meanwhile.
        return reply(app, msg, OTHER, PropMap::new());
    }
    // start() may cancel an open overlay first (firing its hooks): ours go in after it.
    if let Err(e) = super::start(app, super::Mode::Shot, super::Target::Select, 0) {
        eprintln!("luneod: portal: region: {e}");
        app.cap.portal.pending.remove(&handle);
        return reply(app, msg, OTHER, PropMap::new());
    }
    let msg = Rc::new(RefCell::new(Some(msg)));
    let m2 = msg.clone();
    let (h1, h2) = (handle.clone(), handle);
    app.cap.on_area = Some(Box::new(move |app, area| {
        app.cap.portal.pending.remove(&h1);
        if let Some(m) = msg.borrow_mut().take() {
            granted(app, m, what, &h1, area_choice(area));
        }
    }));
    app.cap.on_cancel = Some(Box::new(move |app| {
        app.cap.portal.pending.remove(&h2);
        if let Some(m) = m2.borrow_mut().take() {
            reply(app, m, CANCELLED, PropMap::new());
        }
    }));
}

/// What the user picked, ready to share.
#[derive(Clone, Debug)]
enum Pick {
    Output(String),
    Region(String, (u32, u32, u32, u32)),
    Window { addr: String, stable: String },
    Control,
}

fn c_to_pick(c: Choice) -> Pick {
    match c {
        Choice::Output(n) => Pick::Output(n),
        Choice::Window { addr, stable } => Pick::Window { addr, stable },
        _ => Pick::Control,
    }
}

fn area_choice(area: super::Area) -> Option<Pick> {
    Some(match area {
        super::Area::Output(n) => Pick::Output(n),
        super::Area::Region(n, r) => Pick::Region(n, r),
        super::Area::Window(w) => Pick::Window { addr: w.address, stable: w.stable },
    })
}

fn close_request(app: &mut App, handle: &str) {
    if app.cap.portal.ask.as_ref().is_some_and(|a| a.handle == handle) {
        let a = app.cap.portal.ask.take().expect("asked");
        reply(app, a.msg, OTHER, PropMap::new());
        crate::approve::share_gone(app);
    }
    if let Some(m) = app.cap.portal.waiting.remove(handle) {
        // PickColor: the overlay goes too (its cancel hook finds nothing left to answer).
        app.cap.on_color = None;
        super::cancel(app);
        reply(app, m, OTHER, PropMap::new());
    }
    if let Some(session) = app.cap.portal.pending.remove(handle) {
        if session.is_empty() {
            // A region being drawn: close the overlay (its cancel hook answers).
            super::cancel(app);
        } else {
            // A stream starting: its process goes with the session.
            close_session(app, &session, false);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// ScreenCast / RemoteDesktop

fn start_session(app: &mut App, m: &Message, ret: Message, remote: bool) -> Result<Option<Message>, String> {
    let (handle, session, _app_id, _parent): (dbus::Path, dbus::Path, String, String) = m.read4().map_err(|e| e.to_string())?;
    let (handle, session) = (handle.to_string(), session.to_string());
    if let Some(why) = super::control::sealed(app) {
        eprintln!("luneod: portal: refused while {why}");
        let mut ret = ret;
        ret = ret.append2(OTHER, PropMap::new());
        app.cap.portal.answered += 1;
        return Ok(Some(ret));
    }
    let s = app.cap.portal.sessions.get(&session).ok_or("no such session")?;
    let (types, app_id, devices) = (s.types, s.app_id.clone(), s.devices);
    let (kind, choices) = match (remote, types) {
        (true, 0) => (Kind::Control, vec![(Choice::Control, String::new(), String::new())]),
        (true, _) => (Kind::Remote, choices(app, types)),
        _ => (Kind::Cast, choices(app, types)),
    };
    let what = AskFor::Start(session);
    ask(app, ret, New { handle, what, app: who(&app_id), kind, title: String::new(), detail: String::new(), devices, choices });
    Ok(None)
}

fn devices_text(d: u32) -> &'static str {
    match (d & KEYBOARD != 0, d & POINTER != 0) {
        (true, true) => "keyboard and pointer",
        (true, false) => "the keyboard",
        (false, true) => "the pointer",
        _ => "nothing",
    }
}

/// The user said yes (or chose a region): start what was asked for.
fn granted(app: &mut App, m: Message, what: AskFor, handle: &str, pick: Option<Pick>) {
    let Some(pick) = pick else { return reply(app, m, CANCELLED, PropMap::new()) };
    match what {
        AskFor::Screenshot => shoot(app, m, pick),
        AskFor::Access => reply(app, m, OK, PropMap::new()),
        AskFor::Start(session) => {
            let Some(s) = app.cap.portal.sessions.get_mut(&session) else { return reply(app, m, OTHER, PropMap::new()) };
            let cursor = s.cursor == 2;
            let remote = s.remote;
            let devices = s.devices;
            if matches!(pick, Pick::Control) {
                s.started = true;
                let mut res = PropMap::new();
                res.insert("devices".into(), v(devices));
                return reply(app, m, OK, res);
            }
            let Some(stream) = stream_for(app, &pick) else { return reply(app, m, OTHER, PropMap::new()) };
            let args = cast_args(&pick, cursor);
            let sess = session.clone();
            let handle = handle.to_string();
            app.cap.portal.pending.insert(handle.clone(), session.clone());
            let m = Rc::new(RefCell::new(Some(m)));
            portalcast::spawn(
                app,
                &session,
                args,
                Box::new(move |app, r| {
                    let Some(m) = m.borrow_mut().take() else { return };
                    let live = app.cap.portal.pending.remove(&handle).is_some() && app.cap.portal.sessions.contains_key(&sess);
                    match r {
                        Ok(_) if !live => {
                            // Request.Close or the session went meanwhile.
                            portalcast::stop_session(app, &sess);
                            reply(app, m, OTHER, PropMap::new());
                        }
                        Ok(node) => {
                            let mut st = stream.clone();
                            st.node = node;
                            let mut sp = PropMap::new();
                            sp.insert("position".into(), v((st.pos.0, st.pos.1)));
                            sp.insert("size".into(), v((st.size.0, st.size.1)));
                            sp.insert("source_type".into(), v(st.kind));
                            if let Some(s) = app.cap.portal.sessions.get_mut(&sess) {
                                s.streams.push(st.clone());
                                s.started = true;
                            }
                            let mut res = PropMap::new();
                            res.insert("streams".into(), v(vec![(node, sp)]));
                            res.insert("persist_mode".into(), v(0u32));
                            if remote {
                                res.insert("devices".into(), v(devices));
                            }
                            reply(app, m, OK, res);
                        }
                        Err(e) => {
                            eprintln!("luneod: portal: stream: {e}");
                            reply(app, m, OTHER, PropMap::new());
                        }
                    }
                }),
            );
        }
    }
}

fn stream_for(app: &App, pick: &Pick) -> Option<Stream> {
    stream_of(app, pick).filter(|s| s.size.0 > 0 && s.size.1 > 0 && s.crop.is_none_or(|c| c.2 > 0 && c.3 > 0))
}

fn stream_of(app: &App, pick: &Pick) -> Option<Stream> {
    let outs = super::outputs(app);
    match pick {
        Pick::Output(n) => {
            let o = outs.iter().find(|o| &o.name == n)?;
            Some(Stream { node: 0, output: n.clone(), window: String::new(), crop: None, pos: (o.x as i32, o.y as i32), size: (o.w as i32, o.h as i32), kind: MONITOR })
        }
        Pick::Region(n, (x, y, w, h)) => {
            let o = outs.iter().find(|o| &o.name == n)?;
            let s = o.scale.max(0.1);
            let l = |v: u32| (v as f64 / s).round() as i32;
            Some(Stream {
                node: 0,
                output: n.clone(),
                window: String::new(),
                crop: Some((*x, *y, *w, *h)),
                pos: (o.x as i32 + l(*x), o.y as i32 + l(*y)),
                size: (l(*w), l(*h)),
                kind: MONITOR,
            })
        }
        Pick::Window { addr, .. } => {
            let c = super::wmlayout::clients(app).into_iter().find(|c| &c.address == addr)?;
            Some(Stream { node: 0, output: String::new(), window: addr.clone(), crop: None, pos: (0, 0), size: (c.size.0 as i32, c.size.1 as i32), kind: WINDOW })
        }
        Pick::Control => None,
    }
}

fn cast_args(pick: &Pick, cursor: bool) -> Vec<String> {
    let mut a = match pick {
        Pick::Output(n) => vec!["--output".into(), n.clone()],
        Pick::Region(n, (x, y, w, h)) => vec!["--output".into(), n.clone(), "--crop".into(), format!("{x},{y},{w},{h}")],
        Pick::Window { stable, .. } => vec!["--window".into(), stable.clone()],
        Pick::Control => Vec::new(),
    };
    a.extend(["--cursor".into(), if cursor { "on".into() } else { "off".into() }]);
    a
}

/// A session ends (the frontend's Close, or its stream's source went away).
fn close_session(app: &mut App, path: &str, emit: bool) {
    let Some(s) = app.cap.portal.sessions.remove(path) else { return };
    portalcast::stop_session(app, path);
    for p in s.ptrs.values().chain(s.ptr_layout.iter()) {
        p.destroy();
    }
    if let Some((kb, _)) = s.kb {
        kb.destroy();
    }
    if emit && let Ok(sig) = Message::new_signal(path, SESSION, "Closed") {
        send(app, sig);
    }
}

/// A stream process ended on its own (its window closed, its output went away).
pub fn stream_gone(app: &mut App, session: &str) {
    if app.cap.portal.sessions.get(session).is_some_and(|s| s.started) {
        close_session(app, session, true);
    }
}

// ---------------------------------------------------------------------------------------------
// RemoteDesktop input

fn now_ms() -> u32 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain syscall into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000) as u32
}

fn notify(app: &mut App, m: &Message, member: &str) {
    let mut it = m.iter_init();
    let Ok(session) = it.read::<dbus::Path>() else { return };
    let session = session.to_string();
    let opts: PropMap = it.read().unwrap_or_default();
    let Some(s) = app.cap.portal.sessions.get(&session) else { return };
    if !s.started || !s.remote {
        return;
    }
    // Remote input must not answer luneo's own questions (portal choice, confirmations, polkit,
    // the lock screen) or draw in the capture overlay. Releases and the end of a scroll still go
    // through: dropping them would leave a key or button held.
    let finish = dbus::arg::prop_cast::<bool>(&opts, "finish").copied().unwrap_or(false);
    let release = is_release(member, it.clone(), finish);
    if !release && (super::control::blocked(app, true).is_some() || app.cap.sel.is_some()) {
        app.cap.portal.refused += 1;
        return;
    }
    let devices = s.devices;
    let t = now_ms();
    let pointer = devices & POINTER != 0;
    let keyboard = devices & KEYBOARD != 0;
    match member {
        "NotifyPointerMotion" if pointer => {
            let (dx, dy): (f64, f64) = (it.read().unwrap_or(0.0), it.read().unwrap_or(0.0));
            if let Some(p) = layout_ptr(app, &session) {
                p.motion(t, dx, dy);
                p.frame();
            }
        }
        "NotifyPointerMotionAbsolute" if pointer => {
            let stream: u32 = it.read().unwrap_or(0);
            let (x, y): (f64, f64) = (it.read().unwrap_or(0.0), it.read().unwrap_or(0.0));
            absolute(app, &session, stream, x, y, t);
        }
        "NotifyPointerButton" if pointer => {
            let button: i32 = it.read().unwrap_or(0);
            let state: u32 = it.read().unwrap_or(0);
            if let Some(p) = layout_ptr(app, &session) {
                use wayland_client::protocol::wl_pointer::ButtonState;
                p.button(t, button as u32, if state == 1 { ButtonState::Pressed } else { ButtonState::Released });
                p.frame();
            }
        }
        "NotifyPointerAxis" if pointer => {
            let (dx, dy): (f64, f64) = (it.read().unwrap_or(0.0), it.read().unwrap_or(0.0));
            if let Some(p) = layout_ptr(app, &session) {
                use wayland_client::protocol::wl_pointer::Axis;
                if dy != 0.0 {
                    p.axis(t, Axis::VerticalScroll, dy);
                }
                if dx != 0.0 {
                    p.axis(t, Axis::HorizontalScroll, dx);
                }
                p.frame();
            }
        }
        "NotifyPointerAxisDiscrete" if pointer => {
            let axis: u32 = it.read().unwrap_or(0);
            let steps: i32 = it.read().unwrap_or(0);
            if let Some(p) = layout_ptr(app, &session) {
                use wayland_client::protocol::wl_pointer::Axis;
                let a = if axis == 1 { Axis::HorizontalScroll } else { Axis::VerticalScroll };
                p.axis_discrete(t, a, steps as f64 * 15.0, steps);
                p.frame();
            }
        }
        "NotifyKeyboardKeycode" if keyboard => {
            let code: i32 = it.read().unwrap_or(0);
            let state: u32 = it.read().unwrap_or(0);
            key(app, &session, code as u32, state == 1, t);
        }
        "NotifyKeyboardKeysym" if keyboard => {
            let sym: i32 = it.read().unwrap_or(0);
            let state: u32 = it.read().unwrap_or(0);
            let Some((code, mods)) = keysym_code(app, &session, sym as u32) else { return };
            // The level's modifiers (Shift for 'A' and '!', AltGr for '@' on a de layout)
            // around the key: pressed before it, released after it.
            if state == 1 {
                for &m in &mods {
                    key(app, &session, m, true, t);
                }
                key(app, &session, code, true, t);
            } else {
                key(app, &session, code, false, t);
                for &m in mods.iter().rev() {
                    key(app, &session, m, false, t);
                }
            }
        }
        _ => {}
    }
}

/// Whether a Notify call only lets go (button or key up, scroll end): never refused.
fn is_release(member: &str, mut args: dbus::arg::Iter<'_>, finish: bool) -> bool {
    match member {
        "NotifyPointerButton" | "NotifyKeyboardKeycode" | "NotifyKeyboardKeysym" => {
            let _code: i32 = args.read().unwrap_or(0);
            args.read::<u32>().is_ok_and(|state| state == 0)
        }
        "NotifyPointerAxis" => finish,
        _ => false,
    }
}

/// A pointer over the whole screen layout (relative motion, buttons, scrolling).
fn layout_ptr(app: &mut App, session: &str) -> Option<ZwlrVirtualPointerV1> {
    if let Some(p) = app.cap.portal.sessions.get(session)?.ptr_layout.clone() {
        return Some(p);
    }
    let (mgr, _) = super::control::managers(app);
    let mgr = mgr?;
    let seat = app.seat().cloned()?;
    let p = mgr.create_virtual_pointer(Some(&seat), &app.qh(), GlobalData);
    app.cap.portal.sessions.get_mut(session)?.ptr_layout = Some(p.clone());
    Some(p)
}

/// Absolute motion in a stream's logical pixels.
fn absolute(app: &mut App, session: &str, node: u32, x: f64, y: f64, t: u32) {
    let Some(st) = app.cap.portal.sessions.get(session).and_then(|s| s.streams.iter().find(|st| st.node == node).cloned()) else {
        return;
    };
    // The stream's place in the layout: a window's current place and size (it may have moved or
    // shrunk since the grant: motion stays inside it), else the stream's own.
    let ((ox, oy), (w, h)) = if st.window.is_empty() {
        ((st.pos.0 as f64, st.pos.1 as f64), st.size)
    } else {
        match super::wmlayout::clients(app).into_iter().find(|c| c.address == st.window && !c.hidden) {
            Some(c) => ((c.at.0 as f64, c.at.1 as f64), (c.size.0 as i32, c.size.1 as i32)),
            None => return,
        }
    };
    let (gx, gy) = (ox + clamp_in(x, w), oy + clamp_in(y, h));
    let outs = super::outputs(app);
    let Some(o) = outs.iter().find(|o| o.contains(gx, gy)).cloned() else { return };
    let p = match app.cap.portal.sessions.get(session).and_then(|s| s.ptrs.get(&o.name)).cloned() {
        Some(p) => p,
        None => {
            let (Some(mgr), _) = super::control::managers(app) else { return };
            let (Some(seat), Some(out)) = (app.seat().cloned(), app.output_by_name(&o.name)) else { return };
            let p = mgr.create_virtual_pointer_with_output(Some(&seat), Some(&out), &app.qh(), GlobalData);
            if let Some(s) = app.cap.portal.sessions.get_mut(session) {
                s.ptrs.insert(o.name.clone(), p.clone());
            }
            p
        }
    };
    let (ew, eh) = ((o.w * o.scale).round().max(1.0) as u32, (o.h * o.scale).round().max(1.0) as u32);
    let px = (((gx - o.x) * o.scale).round().max(0.0) as u32).min(ew - 1);
    let py = (((gy - o.y) * o.scale).round().max(0.0) as u32).min(eh - 1);
    p.motion_absolute(t, px, py, ew, eh);
    p.frame();
}

/// `v` inside 0..len (never panics: a NaN or an empty length gives 0).
fn clamp_in(v: f64, len: i32) -> f64 {
    let max = (len as f64 - 1.0).max(0.0);
    if v.is_nan() { 0.0 } else { v.clamp(0.0, max) }
}

/// The session's keyboard: the default keymap (XKB_DEFAULT_* as luneo-wm uses it).
fn keyboard(app: &mut App, session: &str) -> Option<()> {
    if app.cap.portal.sessions.get(session)?.kb.is_some() {
        return Some(());
    }
    let (_, mgr) = super::control::managers(app);
    let mgr = mgr?;
    let seat = app.seat().cloned()?;
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let map = xkb::Keymap::new_from_names(&ctx, "", "", "", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS)?;
    let text = map.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let fd = super::control::keymap_fd(&text).ok()?;
    let kb = mgr.create_virtual_keyboard(&seat, &app.qh(), GlobalData);
    use std::os::fd::AsFd;
    kb.keymap(1, fd.as_fd(), text.len() as u32 + 1);
    let state = xkb::State::new(&map);
    app.cap.portal.sessions.get_mut(session)?.kb = Some((kb, state));
    Some(())
}

/// An evdev key code down or up, with the modifier state that follows from it.
fn key(app: &mut App, session: &str, code: u32, down: bool, t: u32) {
    if keyboard(app, session).is_none() {
        return;
    }
    let Some((kb, state)) = app.cap.portal.sessions.get_mut(session).and_then(|s| s.kb.as_mut()) else { return };
    kb.key(t, code, down as u32);
    state.update_key(xkb::Keycode::new(code + 8), if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up });
    kb.modifiers(
        state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
        state.serialize_mods(xkb::STATE_MODS_LATCHED),
        state.serialize_mods(xkb::STATE_MODS_LOCKED),
        state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
    );
}

/// The evdev code of a key that gives `sym` on the first layout, and the modifier keys (evdev
/// codes) to hold for its level.
fn keysym_code(app: &mut App, session: &str, sym: u32) -> Option<(u32, Vec<u32>)> {
    keyboard(app, session)?;
    let (_, state) = app.cap.portal.sessions.get(session)?.kb.as_ref()?;
    keysym_plan(&state.get_keymap(), sym)
}

/// Shift_L, ISO_Level3_Shift (AltGr).
const LEVEL_MODS: [u32; 2] = [0xffe1, 0xfe03];

/// A key giving `sym` with no modifier, Shift, AltGr or both (checked on a fresh state, so the
/// keymap's own types decide which level a combination reaches): its evdev code and the
/// modifiers' evdev codes. The plainest combination wins.
fn keysym_plan(map: &xkb::Keymap, sym: u32) -> Option<(u32, Vec<u32>)> {
    let (min, max) = (map.min_keycode().raw(), map.max_keycode().raw());
    let code_of = |want: u32| {
        (min..=max).find(|&kc| map.key_get_syms_by_level(xkb::Keycode::new(kc), 0, 0).iter().any(|s| s.raw() == want))
    };
    let mods: Vec<u32> = LEVEL_MODS.iter().filter_map(|&m| code_of(m)).collect();
    let combos: Vec<Vec<u32>> = match mods.as_slice() {
        [] => vec![vec![]],
        [a] => vec![vec![], vec![*a]],
        [a, b, ..] => vec![vec![], vec![*a], vec![*b], vec![*a, *b]],
    };
    for combo in &combos {
        let mut st = xkb::State::new(map);
        for &m in combo {
            st.update_key(xkb::Keycode::new(m), xkb::KeyDirection::Down);
        }
        for kc in min..=max {
            if combo.contains(&kc) {
                continue;
            }
            let k = xkb::Keycode::new(kc);
            if st.key_get_syms(k).iter().any(|s| s.raw() == sym) {
                return Some((kc.saturating_sub(8), combo.iter().map(|m| m - 8).collect()));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Screenshot

fn screenshot(app: &mut App, m: &Message, ret: Message) -> Result<Option<Message>, String> {
    let (handle, app_id, _parent, opts): (dbus::Path, String, String, PropMap) = m.read4().map_err(|e| e.to_string())?;
    let handle = handle.to_string();
    if super::control::sealed(app).is_some() {
        app.cap.portal.answered += 1;
        return Ok(Some(ret.append2(OTHER, PropMap::new())));
    }
    let flag = |k: &str| dbus::arg::prop_cast::<bool>(&opts, k).copied().unwrap_or(false);
    // Non-interactive and already allowed (the frontend asked through Access or its permission
    // store): the focused screen, without a second question.
    if flag("permission_store_checked") && !flag("interactive") {
        let out = super::focused_output(app).unwrap_or_default();
        shoot(app, ret, Pick::Output(out));
        return Ok(None);
    }
    // Otherwise the user picks: the screen, a window or a region.
    let choices = choices(app, MONITOR | WINDOW);
    let new = New { handle, what: AskFor::Screenshot, app: who(&app_id), kind: Kind::Shot, title: String::new(), detail: String::new(), devices: 0, choices };
    ask(app, ret, new);
    Ok(None)
}

fn shoot(app: &mut App, m: Message, pick: Pick) {
    let (src, crop) = match &pick {
        Pick::Output(n) => (Source::Output(n.clone()), None),
        Pick::Region(n, r) => (Source::Output(n.clone()), Some(*r)),
        Pick::Window { stable, .. } => (Source::Window(stable.clone()), None),
        Pick::Control => return reply(app, m, OTHER, PropMap::new()),
    };
    let dir = super::out::shot_dir(app);
    // Later, once the popup has gone: it must not be in the picture.
    super::control::later(app, Duration::from_millis(250), move |app| {
        super::wl::grab(
            app,
            src,
            false,
            Box::new(move |app: &mut App, r| {
                let shot = match r {
                    Ok(s) => match crop {
                        Some(c) => super::crop_shot(&s, c),
                        None => s,
                    },
                    Err(e) => {
                        eprintln!("luneod: portal: screenshot: {e}");
                        return reply(app, m, OTHER, PropMap::new());
                    }
                };
                let name = format!("screenshot-{}-portal.png", super::out::stamp());
                let path = dir.join(name);
                let written = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|_| super::out::png(&shot)).and_then(|png| {
                    std::fs::write(&path, png).map_err(|e| e.to_string())
                });
                match written {
                    Ok(()) => {
                        let mut res = PropMap::new();
                        res.insert("uri".into(), v(format!("file://{}", path.display())));
                        reply(app, m, OK, res);
                    }
                    Err(e) => {
                        eprintln!("luneod: portal: screenshot: {e}");
                        reply(app, m, OTHER, PropMap::new());
                    }
                }
            }),
        );
    });
}

/// The frontend's yes/no question (title, subtitle, body).
fn access(app: &mut App, m: &Message, ret: Message) -> Result<Option<Message>, String> {
    let mut it = m.iter_init();
    let handle: dbus::Path = it.read().map_err(|e| e.to_string())?;
    let app_id: String = it.read().unwrap_or_default();
    let _parent: String = it.read().unwrap_or_default();
    let title: String = it.read().unwrap_or_default();
    let subtitle: String = it.read().unwrap_or_default();
    let body: String = it.read().unwrap_or_default();
    if super::control::sealed(app).is_some() {
        app.cap.portal.answered += 1;
        return Ok(Some(ret.append2(OTHER, PropMap::new())));
    }
    let title = if title.is_empty() { "Allow what it asks for?".to_string() } else { title };
    let detail = [subtitle, body].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    let choices = vec![(Choice::Control, String::new(), String::new())];
    ask(app, ret, New { handle: handle.to_string(), what: AskFor::Access, app: who(&app_id), kind: Kind::Access, title, detail, devices: 0, choices });
    Ok(None)
}

fn pick_color(app: &mut App, m: &Message, ret: Message) -> Result<Option<Message>, String> {
    let (handle, _app_id, _parent, _opts): (dbus::Path, String, String, PropMap) = m.read4().map_err(|e| e.to_string())?;
    let handle = handle.to_string();
    if super::control::sealed(app).is_some() {
        app.cap.portal.answered += 1;
        return Ok(Some(ret.append2(OTHER, PropMap::new())));
    }
    app.cap.portal.waiting.insert(handle.clone(), ret);
    let (h1, h2) = (handle.clone(), handle.clone());
    app.cap.on_color = Some(Box::new(move |app, c| {
        if let Some(m) = app.cap.portal.waiting.remove(&h1) {
            let mut res = PropMap::new();
            res.insert("color".into(), v((c[0] as f64 / 255.0, c[1] as f64 / 255.0, c[2] as f64 / 255.0)));
            reply(app, m, OK, res);
        }
    }));
    app.cap.on_cancel = Some(Box::new(move |app| {
        if let Some(m) = app.cap.portal.waiting.remove(&handle) {
            reply(app, m, CANCELLED, PropMap::new());
        }
    }));
    let on_color = app.cap.on_color.take();
    let on_cancel = app.cap.on_cancel.take();
    if let Err(e) = super::start(app, super::Mode::Color, super::Target::Select, 0) {
        eprintln!("luneod: portal: colour: {e}");
        let m = app.cap.portal.waiting.remove(&h2).expect("inserted above");
        reply(app, m, OTHER, PropMap::new());
        return Ok(None);
    }
    // start() may cancel an open overlay first (which would fire the hooks): set them after.
    app.cap.on_color = on_color;
    app.cap.on_cancel = on_cancel;
    Ok(None)
}

pub fn state(app: &App) -> Json {
    let p = &app.cap.portal;
    json!({
        "serving": p.owner,
        "asking": p.ask.as_ref().map(|a| a.choices.len()),
        "sessions": p.sessions.iter().map(|(k, s)| json!({
            "path": k, "app": s.app_id, "remote": s.remote, "started": s.started,
            "streams": s.streams.iter().map(|st| json!({"node": st.node, "output": st.output, "window": st.window, "size": [st.size.0, st.size.1]})).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "answered": p.answered,
        "refused": p.refused,
        "frontend": p.frontend,
        "pending": p.pending.len(),
        "casts": portalcast::count(app),
    })
}

#[cfg(test)]
mod tests {
    use super::{bus_signal, clamp_in, keysym_plan, xkb};

    #[test]
    fn keysyms_press_their_level_modifiers() {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = xkb::Keymap::new_from_names(&ctx, "", "", "de", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        // evdev: 30 = A key, 2 = 1 key, 16 = Q key, 42 = left Shift.
        assert_eq!(keysym_plan(&map, 'a' as u32), Some((30, vec![])));
        assert_eq!(keysym_plan(&map, 'A' as u32), Some((30, vec![42])));
        assert_eq!(keysym_plan(&map, '!' as u32), Some((2, vec![42])));
        // '@' = AltGr+Q: the modifier is a key whose first level is ISO_Level3_Shift.
        let (code, mods) = keysym_plan(&map, '@' as u32).unwrap();
        assert_eq!(code, 16);
        assert_eq!(mods.len(), 1);
        let lvl3 = map.key_get_syms_by_level(xkb::Keycode::new(mods[0] + 8), 0, 0);
        assert!(lvl3.iter().any(|s| s.raw() == 0xfe03));
        assert_eq!(keysym_plan(&map, 0x1234567), None);
    }

    #[test]
    fn only_the_bus_owns_name_changes() {
        let n = Some("NameOwnerChanged");
        let (p, i) = (Some("/org/freedesktop/DBus"), Some("org.freedesktop.DBus"));
        assert!(bus_signal(Some("org.freedesktop.DBus"), p, i, n));
        // Sent by a client straight to us, or from another path.
        assert!(!bus_signal(Some(":1.42"), p, i, n));
        assert!(!bus_signal(None, p, i, n));
        assert!(!bus_signal(Some("org.freedesktop.DBus"), Some("/evil"), i, n));
        assert!(!bus_signal(Some("org.freedesktop.DBus"), p, i, Some("NameAcquired")));
    }

    #[test]
    fn clamp_never_panics() {
        assert_eq!(clamp_in(5.0, 0), 0.0);
        assert_eq!(clamp_in(-3.0, 0), 0.0);
        assert_eq!(clamp_in(f64::NAN, 100), 0.0);
        assert_eq!(clamp_in(150.0, 100), 99.0);
        assert_eq!(clamp_in(-1.0, 100), 0.0);
        assert_eq!(clamp_in(42.5, 100), 42.5);
    }
}
