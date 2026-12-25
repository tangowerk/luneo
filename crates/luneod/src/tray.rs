//! Background apps: programs without a window that put an icon into the tray (StatusNotifierItem),
//! shown under the app list of the frame. luneod is the watcher (`org.kde.StatusNotifierWatcher`)
//! and the host. A click opens the app (Activate), a right-click (or a click when the app can't be
//! opened that way) shows the app's own menu (com.canonical.dbusmenu) in the column.
//!
//! An app with a window is in the app list already: its row is left out, its menu opens by a
//! right-click on its entry there.
//!
//! All calls are asynchronous: an app that hangs never holds luneod up.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction};
use dbus::arg::{ArgType, PropMap, RefArg, Variant};
use dbus::blocking::LocalConnection;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::MatchRule;
use dbus::{Message, MessageType};
use luneo_render::{Canvas, Rgba};

use crate::draw;
use crate::app::App;
use crate::frame::FHit;
use crate::hits::{Hit, Hits};
use crate::theme::Theme;

const NAME: &str = "org.kde.StatusNotifierWatcher";
const PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const PROPS: &str = "org.freedesktop.DBus.Properties";
/// Any program may register: no more than this many.
const MAX_ITEMS: usize = 40;
const MAX_ENTRIES: usize = 300;

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection, which lives in `App` as long as the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

struct Conn {
    conn: LocalConnection,
    inbox: Rc<RefCell<Vec<Message>>>,
}

/// What an answer is for (item uid).
enum Op {
    Props(u32),
    Pid(u32),
    Layout(u32),
    /// Activate, from this output: the menu opens there when the app has no such method.
    Activate(u32, String),
}

#[derive(Default)]
pub struct State {
    conn: Option<Conn>,
    owner: bool,
    items: Vec<Item>,
    next: u32,
    pending: HashMap<u32, Op>,
    /// Items that said something changed, asked again in a moment (some animate their icon).
    stale: Vec<u32>,
}

/// What the frame shows: the row under the pointer and the open menu.
#[derive(Default)]
pub struct Ui {
    hover: Option<(String, FHit)>,
    menu: Option<Menu>,
    /// All rows, not only the first few.
    all: bool,
}

impl Ui {
    pub fn has_menu(&self) -> bool {
        self.menu.is_some()
    }
}

struct Menu {
    out: String,
    uid: u32,
    /// Submenus on the way to what shows (ids).
    path: Vec<i32>,
    root: Option<Entry>,
    scroll: f32,
    /// Where it opened (column y).
    at: f32,
}

#[derive(Default)]
struct Item {
    uid: u32,
    /// Taken over from the last luneod, not registered with this one.
    old: bool,
    /// The connection's unique name, the name it registered with, the object.
    owner: String,
    service: String,
    path: String,
    id: String,
    title: String,
    tip: String,
    icon: String,
    icon_dir: String,
    menu: String,
    only_menu: bool,
    attention: bool,
    pid: i32,
    /// The program's name (/proc).
    program: String,
    /// Its own pixels: their hash and key.
    pix: Option<(u64, u64)>,
    known: bool,
}

/// An entry of an app's menu.
#[derive(Clone, Debug, Default, PartialEq)]
struct Entry {
    id: i32,
    label: String,
    enabled: bool,
    line: bool,
    /// A check mark or radio dot that is on.
    on: bool,
    sub: bool,
    children: Vec<Entry>,
}

// ---------------------------------------------------------------------------------------------
// The bus

pub fn start(app: &mut App) {
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::Session) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => return eprintln!("luneod: session bus: {e}; no background apps"),
    };
    let inbox: Rc<RefCell<Vec<Message>>> = Default::default();
    let ib = inbox.clone();
    conn.start_receive(
        MatchRule::new(),
        Box::new(move |m, _| {
            ib.borrow_mut().push(m);
            true
        }),
    );
    for r in [
        "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged'".to_string(),
        format!("type='signal',interface='{ITEM}'"),
        format!("type='signal',interface='{MENU}',member='LayoutUpdated'"),
    ] {
        if let Err(e) = conn.add_match_no_cb(&r) {
            eprintln!("luneod: background apps: {e}");
        }
    }
    let owner = match conn.request_name(NAME, false, false, false) {
        Ok(r) => r == dbus::blocking::stdintf::org_freedesktop_dbus::RequestNameReply::PrimaryOwner,
        Err(e) => return eprintln!("luneod: {NAME}: {e}"),
    };
    if !owner {
        eprintln!("luneod: {NAME} is taken; waiting in the queue");
    }
    let fd = conn.channel().watch().fd;
    app.core.tray.conn = Some(Conn { conn, inbox });
    app.core.tray.owner = owner;
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(c) = &app.core.tray.conn else { return Ok(PostAction::Remove) };
        if c.conn.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: session bus connection lost; no background apps");
            app.core.tray = State::default();
            crate::frame::touch(app);
            return Ok(PostAction::Remove);
        }
        pump(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: background apps: {e}");
        app.core.tray.conn = None;
        return;
    }
    if owner {
        serving(app);
    }
    pump(app);
}

fn pump(app: &mut App) {
    loop {
        let Some(c) = &app.core.tray.conn else { return };
        while let Ok(true) = c.conn.process(Duration::ZERO) {}
        let msgs = std::mem::take(&mut *c.inbox.borrow_mut());
        if msgs.is_empty() {
            c.conn.channel().flush();
            return;
        }
        for m in msgs {
            handle(app, m);
        }
    }
}

fn send(app: &App, m: Message) -> Option<u32> {
    let c = app.core.tray.conn.as_ref()?;
    let serial = c.conn.send(m).ok();
    c.conn.channel().flush();
    serial
}

fn ask(app: &mut App, m: Message, op: Op) {
    if let Some(serial) = send(app, m) {
        app.core.tray.pending.insert(serial, op);
    }
}

fn signal(app: &App, member: &str, arg: Option<&str>) {
    if let Ok(m) = Message::new_signal(PATH, NAME, member) {
        send(app, if let Some(a) = arg { m.append1(a) } else { m });
    }
}

/// The name is ours: hosts exist (this one), and apps the last luneod knew are asked for again
/// (Chromium's don't register twice).
fn serving(app: &mut App) {
    app.core.tray.owner = true;
    signal(app, "StatusNotifierHostRegistered", None);
    let old: Vec<(String, String, String)> =
        std::fs::read(remembered()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    for (owner, service, path) in old {
        add(app, owner, service, path);
    }
    app.core.tray.items.iter_mut().for_each(|i| i.old = true);
}

/// The registered apps, for the next luneod on this bus.
fn remembered() -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS").hash(&mut h);
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    dir.join(format!("luneo-tray-{:016x}.json", h.finish()))
}

fn remember(app: &App) {
    let l: Vec<_> = app.core.tray.items.iter().map(|i| (&i.owner, &i.service, &i.path)).collect();
    if let Ok(s) = serde_json::to_string(&l) {
        let _ = std::fs::write(remembered(), s);
    }
}

fn valid(owner: &str, path: &str) -> bool {
    dbus::strings::BusName::new(owner.to_string()).is_ok() && dbus::Path::new(path.to_string()).is_ok()
}

fn call(owner: &str, path: &str, iface: &str, member: &str) -> Option<Message> {
    valid(owner, path).then(|| Message::new_method_call(owner, path, iface, member).ok())?
}

fn add(app: &mut App, owner: String, service: String, path: String) {
    let s = &mut app.core.tray;
    if !valid(&owner, &path) || s.items.iter().any(|i| i.owner == owner && i.path == path) || s.items.len() >= MAX_ITEMS {
        return;
    }
    s.next += 1;
    let uid = s.next;
    let public = format!("{service}{path}");
    let pid = call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetConnectionUnixProcessID").map(|m| m.append1(&owner));
    s.items.push(Item { uid, owner, service, path, ..Default::default() });
    if let Some(m) = pid {
        ask(app, m, Op::Pid(uid));
    }
    fetch(app, uid);
    remember(app);
    signal(app, "StatusNotifierItemRegistered", Some(&public));
}

fn gone(app: &mut App, keep: impl Fn(&Item) -> bool) {
    let (stay, left): (Vec<_>, Vec<_>) = std::mem::take(&mut app.core.tray.items).into_iter().partition(keep);
    app.core.tray.items = stay;
    if left.is_empty() {
        return;
    }
    for i in &left {
        signal(app, "StatusNotifierItemUnregistered", Some(&format!("{}{}", i.service, i.path)));
        if app.ui.tray.menu.as_ref().is_some_and(|m| m.uid == i.uid) {
            app.ui.tray.menu = None;
            crate::wmc::tray_menu(app);
        }
    }
    remember(app);
    if left.iter().any(|i| i.pix.is_some()) {
        app.gc_raw_images();
    }
    crate::frame::touch(app);
}

/// Asks an item for all it says about itself.
fn fetch(app: &mut App, uid: u32) {
    let Some(i) = item(app, uid) else { return };
    if let Some(m) = call(&i.owner, &i.path, PROPS, "GetAll") {
        ask(app, m.append1(ITEM), Op::Props(uid));
    }
}

fn item(app: &App, uid: u32) -> Option<&Item> {
    app.core.tray.items.iter().find(|i| i.uid == uid)
}

/// Keys of the items' own pixels (App::gc_raw_images keeps them).
pub fn images(app: &App) -> impl Iterator<Item = u64> + '_ {
    app.core.tray.items.iter().filter_map(|i| Some(i.pix?.1))
}

const INTROSPECT: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.kde.StatusNotifierWatcher">
    <method name="RegisterStatusNotifierItem"><arg name="service" type="s" direction="in"/></method>
    <method name="RegisterStatusNotifierHost"><arg name="service" type="s" direction="in"/></method>
    <property name="RegisteredStatusNotifierItems" type="as" access="read"/>
    <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
    <property name="ProtocolVersion" type="i" access="read"/>
    <signal name="StatusNotifierItemRegistered"><arg type="s"/></signal>
    <signal name="StatusNotifierItemUnregistered"><arg type="s"/></signal>
    <signal name="StatusNotifierHostRegistered"/>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
    <method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>
  </interface>
</node>"#;

fn error(m: &Message, name: &str, text: &str) -> Message {
    let text = std::ffi::CString::new(text.replace('\0', "")).unwrap_or_default();
    m.error(&dbus::strings::ErrorName::new(name).expect("valid error name"), &text)
}

fn handle(app: &mut App, m: Message) {
    match m.msg_type() {
        MessageType::MethodCall => {
            let reply = serve(app, &m);
            if !m.get_no_reply() {
                send(app, reply);
            }
        }
        MessageType::Signal => heard(app, &m),
        MessageType::MethodReturn | MessageType::Error => {
            if let Some(op) = m.get_reply_serial().and_then(|s| app.core.tray.pending.remove(&s)) {
                answer(app, op, &m);
            }
        }
    }
}

fn serve(app: &mut App, m: &Message) -> Message {
    let (iface, member) = (m.interface().map(|s| s.to_string()), m.member().map(|s| s.to_string()).unwrap_or_default());
    let prop = |name: &str| -> Option<Variant<Box<dyn RefArg>>> {
        Some(match name {
            "RegisteredStatusNotifierItems" => {
                let l: Vec<String> = app.core.tray.items.iter().map(|i| format!("{}{}", i.service, i.path)).collect();
                Variant(Box::new(l))
            }
            "IsStatusNotifierHostRegistered" => Variant(Box::new(true)),
            "ProtocolVersion" => Variant(Box::new(0i32)),
            _ => return None,
        })
    };
    match (iface.as_deref(), member.as_str()) {
        (Some("org.freedesktop.DBus.Introspectable"), "Introspect") => m.method_return().append1(INTROSPECT),
        (Some("org.freedesktop.DBus.Peer"), "Ping") => m.method_return(),
        _ if m.path().as_deref() != Some(PATH) => error(m, "org.freedesktop.DBus.Error.UnknownObject", "no such object"),
        (Some(PROPS), "Get") => match m.read2::<String, String>().ok().and_then(|(_, p)| prop(&p)) {
            Some(v) => m.method_return().append1(v),
            None => error(m, "org.freedesktop.DBus.Error.UnknownProperty", "no such property"),
        },
        (Some(PROPS), "GetAll") => {
            let all = ["RegisteredStatusNotifierItems", "IsStatusNotifierHostRegistered", "ProtocolVersion"];
            let map: PropMap = all.iter().filter_map(|n| Some((n.to_string(), prop(n)?))).collect();
            m.method_return().append1(map)
        }
        (None | Some(NAME), "RegisterStatusNotifierItem") => {
            let sender = m.sender().map(|s| s.to_string()).unwrap_or_default();
            match m.read1::<String>() {
                Ok(s) => {
                    // libappindicator names its object, the others their connection.
                    let (service, path) = if s.starts_with('/') { (sender.clone(), s) } else { (s, "/StatusNotifierItem".to_string()) };
                    add(app, sender, service, path);
                    m.method_return()
                }
                Err(e) => error(m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
            }
        }
        (None | Some(NAME), "RegisterStatusNotifierHost") => m.method_return(),
        _ => error(m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("unknown method {member}")),
    }
}

fn heard(app: &mut App, m: &Message) {
    let member = m.member().map(|s| s.to_string()).unwrap_or_default();
    let sender = m.sender().map(|s| s.to_string()).unwrap_or_default();
    match m.interface().as_deref() {
        Some("org.freedesktop.DBus") => match member.as_str() {
            "NameOwnerChanged" => {
                let (name, _old, new): (Option<String>, Option<String>, Option<String>) = m.get3();
                if let (Some(name), Some(new)) = (name, new)
                    && new.is_empty()
                    && app.core.tray.items.iter().any(|i| i.owner == name || i.service == name)
                {
                    gone(app, |i| i.owner != name && i.service != name);
                }
            }
            "NameAcquired" if m.get1::<String>().as_deref() == Some(NAME) && !app.core.tray.owner => serving(app),
            "NameLost" if m.get1::<String>().as_deref() == Some(NAME) => app.core.tray.owner = false,
            _ => {}
        },
        Some(ITEM) => {
            let path = m.path().map(|p| p.to_string()).unwrap_or_default();
            let Some(uid) = app.core.tray.items.iter().find(|i| i.owner == sender && i.path == path).map(|i| i.uid) else { return };
            if app.core.tray.stale.contains(&uid) {
                return;
            }
            app.core.tray.stale.push(uid);
            let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(300)), move |_, _, app: &mut App| {
                app.core.tray.stale.retain(|u| *u != uid);
                fetch(app, uid);
                TimeoutAction::Drop
            });
        }
        Some(MENU) => {
            let Some(uid) = app.ui.tray.menu.as_ref().map(|m| m.uid) else { return };
            if item(app, uid).is_some_and(|i| i.owner == sender) {
                layout(app, uid);
            }
        }
        _ => {}
    }
}

fn answer(app: &mut App, op: Op, m: &Message) {
    let ok = m.msg_type() == MessageType::MethodReturn;
    match op {
        // An app from the last luneod's list that ended meanwhile, or whose name another program has now.
        Op::Props(uid) | Op::Pid(uid) if !ok && item(app, uid).is_some_and(|i| i.old) => gone(app, |i| i.uid != uid),
        Op::Props(uid) => {
            let p = if ok { m.read1::<PropMap>().unwrap_or_default() } else { PropMap::new() };
            describe(app, uid, &p);
        }
        Op::Pid(uid) => {
            let pid = m.read1::<u32>().unwrap_or(0) as i32;
            if let Some(i) = app.core.tray.items.iter_mut().find(|i| i.uid == uid) {
                i.pid = pid;
                i.program = program(pid);
            }
        }
        Op::Layout(uid) => {
            let Some(menu) = app.ui.tray.menu.as_mut().filter(|m| m.uid == uid) else { return };
            let mut left = MAX_ENTRIES;
            menu.root = match m.read2::<u32, (i32, PropMap, Vec<Variant<Box<dyn RefArg>>>)>() {
                Ok((_, (id, _, kids))) => {
                    Some(Entry { id, enabled: true, children: kids.iter().filter_map(|k| entry(k, 0, &mut left)).collect(), ..Default::default() })
                }
                Err(_) => Some(Entry::default()),
            };
        }
        Op::Activate(uid, out) => {
            if !ok {
                open_menu(app, &out, uid);
            }
            return;
        }
    }
    crate::frame::touch(app);
}

/// The program a pid runs.
fn program(pid: i32) -> String {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    let exe = exe.and_then(|p| Some(p.file_name()?.to_string_lossy().trim_end_matches(" (deleted)").to_string()));
    exe.or_else(|| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_string())).unwrap_or_default()
}

fn text(p: &PropMap, k: &str) -> String {
    let s: String = p.get(k).and_then(|v| v.0.as_str()).unwrap_or_default().chars().filter(|c| !c.is_control()).take(200).collect();
    s.trim().to_string()
}

fn describe(app: &mut App, uid: u32, p: &PropMap) {
    // Names and icons come from the desktop entries, which nothing may have read yet.
    if app.ui.search.apps.apps.is_empty() {
        app.ui.search.apps.refresh();
    }
    let pix = p.get("IconPixmap").and_then(|v| pixels(&*v.0));
    let hash = pix.as_ref().map(|r| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (r.w, r.h, &r.px).hash(&mut h);
        h.finish()
    });
    let Some(i) = app.core.tray.items.iter_mut().find(|i| i.uid == uid) else { return };
    i.known = true;
    i.id = text(p, "Id");
    i.title = text(p, "Title");
    i.icon = text(p, "IconName");
    i.icon_dir = text(p, "IconThemePath");
    i.attention = text(p, "Status") == "NeedsAttention";
    i.only_menu = p.get("ItemIsMenu").and_then(|v| v.0.as_i64()) == Some(1);
    i.menu = p.get("Menu").and_then(|v| v.0.as_str()).filter(|m| m.len() > 1 && !m.ends_with("NO_DBUSMENU")).unwrap_or_default().to_string();
    // (icon, pixels, title, text)
    i.tip = p.get("ToolTip").and_then(|v| v.0.as_iter()?.nth(2)?.as_str().map(String::from)).unwrap_or_default();
    if i.pix.map(|x| x.0) != hash {
        let had = i.pix.take().is_some();
        if let (Some(raw), Some(h)) = (pix, hash) {
            let key = app.images.raw_glyph(raw);
            if let Some(i) = app.core.tray.items.iter_mut().find(|i| i.uid == uid) {
                i.pix = Some((h, key));
            }
        }
        if had {
            app.gc_raw_images();
        }
    }
}

/// a(iiay), ARGB in network byte order: the smallest picture that is large enough, else the largest.
fn pixels(v: &dyn RefArg) -> Option<crate::images::Raw> {
    let mut best: Option<(i32, i32, &dyn RefArg)> = None;
    for s in v.as_iter()? {
        let mut f = s.as_iter()?;
        let (w, h) = (f.next()?.as_i64()? as i32, f.next()?.as_i64()? as i32);
        let data = f.next()?;
        if best.is_none_or(|(b, ..)| if b < 64 { w > b } else { w >= 64 && w < b }) {
            best = Some((w, h, data));
        }
    }
    let (w, h, data) = best?;
    if !(1..=1024).contains(&w) || !(1..=1024).contains(&h) {
        return None;
    }
    let argb: Vec<u8> = data.as_iter()?.filter_map(|b| b.as_u64().map(|b| b as u8)).collect();
    let rgba: Vec<u8> = argb.as_chunks::<4>().0.iter().flat_map(|p| [p[1], p[2], p[3], p[0]]).collect();
    crate::images::raw_from_hint(w, h, w * 4, true, 8, 4, &rgba)
}

/// One entry out of a menu's (id, properties, children) in its variants.
fn entry(v: &dyn RefArg, depth: usize, left: &mut usize) -> Option<Entry> {
    if v.arg_type() == ArgType::Variant {
        return entry(v.as_iter()?.next()?, depth, left);
    }
    if depth > 6 || *left == 0 {
        return None;
    }
    *left -= 1;
    let mut f = v.as_iter()?;
    let mut e = Entry { id: f.next()?.as_i64()? as i32, enabled: true, ..Default::default() };
    let mut props = f.next()?.as_iter()?;
    while let (Some(k), Some(v)) = (props.next(), props.next()) {
        match k.as_str().unwrap_or_default() {
            "type" => e.line = v.as_str() == Some("separator"),
            "label" => e.label = label(v.as_str().unwrap_or_default()),
            "enabled" => e.enabled = v.as_i64() != Some(0),
            "visible" if v.as_i64() == Some(0) => return None,
            "toggle-state" => e.on = v.as_i64() == Some(1),
            "children-display" => e.sub = v.as_str() == Some("submenu"),
            _ => {}
        }
    }
    e.children = f.next()?.as_iter()?.filter_map(|k| entry(k, depth + 1, left)).collect();
    e.sub |= !e.children.is_empty();
    Some(e)
}

/// A menu label without its access key marks (`_Quit`; `__` is an underscore).
fn label(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().filter(|c| !c.is_control()).take(200).peekable();
    while let Some(c) = it.next() {
        if c != '_' || it.next_if_eq(&'_').is_some() {
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// What shows

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RowView {
    uid: u32,
    name: String,
    icon: Option<String>,
    pix: Option<u64>,
    attention: bool,
    hover: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct View {
    rows: Vec<RowView>,
    /// Rows that show; the others are behind "+ N more".
    shown: usize,
    more_hover: bool,
    menu: Option<MenuView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MenuView {
    title: String,
    back: bool,
    /// Label, id, enabled, separator, on, submenu.
    lines: Vec<(String, i32, bool, bool, bool, bool)>,
    note: &'static str,
    hover: Option<i32>,
    scroll: u32,
    at: u32,
}

const ROW: f32 = 30.0;
const HEAD: f32 = 22.0;
const TILE: f32 = 20.0;
const LINE: f32 = 26.0;
const GAP: f32 = 9.0;
/// Rows before "+ N more".
const FEW: usize = 4;

/// Name and icon as the app list would show them.
fn identity(app: &App, i: &Item) -> (String, Option<String>) {
    // Chromium's programs all say chrome_status_icon_1.
    let id = if i.id.starts_with("chrome_status_icon") { "" } else { i.id.as_str() };
    let apps = &app.ui.search.apps;
    let e = apps.for_class(id).or_else(|| apps.for_class(&i.program)).or_else(|| apps.for_class(&i.title));
    let name = e.map(|e| e.name.clone()).filter(|n| !n.is_empty());
    let name = name.or_else(|| [&i.title, &i.tip, &i.program, &i.id].into_iter().find(|s| !s.is_empty()).cloned()).unwrap_or_else(|| "Unknown app".into());
    let own = (!i.icon.is_empty() && i.pix.is_none()).then(|| {
        let file = |ext: &str| PathBuf::from(&i.icon_dir).join(format!("{}.{ext}", i.icon));
        let found = (!i.icon_dir.is_empty()).then(|| ["svg", "png"].into_iter().map(file).find(|p| p.is_file())).flatten();
        found.map_or(i.icon.clone(), |p| p.to_string_lossy().into_owned())
    });
    (name, e.map(|e| e.icon.clone()).filter(|s| !s.is_empty()).or(own))
}

pub fn name(app: &App, uid: u32) -> String {
    item(app, uid).map(|i| identity(app, i).0).unwrap_or_default()
}

/// The label of entry `id` in the open menu.
pub fn entry_name(app: &App, id: i32) -> String {
    let e = app.ui.tray.menu.as_ref().and_then(|m| open_at(m.root.as_ref()?, &m.path)?.children.iter().find(|c| c.id == id));
    e.map(|e| e.label.clone()).unwrap_or_default()
}

/// Window `w` belongs to the program of item `i`.
fn same(app: &App, i: &Item, w: &crate::wmc::Window) -> bool {
    if i.pid > 0 && w.pid == i.pid {
        return true;
    }
    if w.app_id.is_empty() {
        return false;
    }
    let eq = |s: &str| !s.is_empty() && s.eq_ignore_ascii_case(&w.app_id);
    let apps = &app.ui.search.apps;
    eq(&i.program) || eq(&i.id) || apps.for_class(&w.app_id).is_some_and(|a| [&i.id, &i.program].into_iter().any(|s| apps.for_class(s).is_some_and(|b| a.id == b.id)))
}

/// The background app behind window `id`.
pub fn of_window(app: &App, id: u32) -> Option<u32> {
    let w = app.core.wm.windows.iter().find(|w| w.id == id)?;
    app.core.tray.items.iter().find(|i| i.known && !i.menu.is_empty() && same(app, i, w)).map(|i| i.uid)
}

/// The section on output `out`; `room` is what the app list and it have together.
pub fn view(app: &App, out: &str) -> Option<View> {
    if !app.core.config.panel.background_apps {
        return None;
    }
    let hover = app.ui.tray.hover.as_ref().filter(|h| h.0 == out).map(|h| &h.1);
    let windows: Vec<_> = app.core.wm.windows.iter().filter(|w| crate::pages::is_app_window(w)).collect();
    let mut rows: Vec<RowView> = app
        .core
        .tray
        .items
        .iter()
        .filter(|i| i.known && !windows.iter().any(|w| same(app, i, w)))
        .map(|i| {
            let (name, icon) = identity(app, i);
            RowView { uid: i.uid, name, pix: icon.is_none().then_some(i.pix).flatten().map(|p| p.1), icon, attention: i.attention, hover: hover == Some(&FHit::Tray(i.uid)) }
        })
        .collect();
    rows.sort_by_key(|r| r.name.to_lowercase());
    let menu = app.ui.tray.menu.as_ref().filter(|m| m.out == out).and_then(|m| {
        let title = identity(app, item(app, m.uid)?).0;
        let hover = if let Some(FHit::TrayEntry(id)) = hover { Some(*id) } else { None };
        let Some(root) = &m.root else {
            return Some(MenuView { title, back: false, lines: Vec::new(), note: "Asking the app …", hover, scroll: 0, at: m.at.to_bits() });
        };
        let (at, title) = open_at(root, &m.path).map_or((root, title.clone()), |e| if m.path.is_empty() { (e, title.clone()) } else { (e, e.label.clone()) });
        let lines: Vec<_> = tidy(&at.children).map(|e| (e.label.clone(), e.id, e.enabled, e.line, e.on, e.sub)).collect();
        let note = if lines.is_empty() { "This app has no menu." } else { "" };
        Some(MenuView { title, back: !m.path.is_empty(), lines, note, hover, scroll: m.scroll.to_bits(), at: m.at.to_bits() })
    });
    if rows.is_empty() && menu.is_none() {
        return None;
    }
    let shown = if app.ui.tray.all || rows.len() <= FEW + 1 { rows.len() } else { FEW };
    Some(View { rows, shown, more_hover: hover == Some(&FHit::TrayMore), menu })
}

/// Without separators at the ends or in a row.
fn tidy(l: &[Entry]) -> impl Iterator<Item = &Entry> {
    let last = l.iter().rposition(|e| !e.line).map_or(0, |i| i + 1);
    let mut line = true;
    l[..last].iter().filter(move |e| {
        let skip = e.line && line;
        line = e.line;
        !skip
    })
}

fn open_at<'a>(root: &'a Entry, path: &[i32]) -> Option<&'a Entry> {
    path.iter().try_fold(root, |e, id| e.children.iter().find(|c| c.id == *id))
}

/// Height of the section, at most `room`.
pub fn height(v: &mut View, room: f32) -> f32 {
    if v.rows.is_empty() {
        return 0.0;
    }
    // Three apps stay visible above it.
    let fit = (((room - 3.0 * 44.0 - HEAD) / ROW).floor().max(1.0)) as usize;
    let lines = |shown: usize, n: usize| shown + usize::from(shown < n);
    while v.shown > 0 && lines(v.shown, v.rows.len()) > fit {
        v.shown -= 1;
    }
    HEAD + lines(v.shown, v.rows.len()) as f32 * ROW
}

/// The section with its top at `y`.
pub fn paint(app: &App, c: &mut Canvas, t: &Theme, v: &View, x: f32, y: f32, w: f32, hits: &mut Hits) {
    if v.rows.is_empty() {
        return;
    }
    let lf = draw::ui(t, t.fs_label, false);
    c.text(x + 8.0, y + HEAD / 2.0, "Background apps", lf, t.muted);
    let n = v.rows.len().to_string();
    let nw = c.measure(&n, lf);
    c.text(x + w - 8.0 - nw, y + HEAD / 2.0, &n, lf, t.faint);
    let mut y = y + HEAD;
    let nf = draw::ui(t, 12.0, false);
    for r in &v.rows[..v.shown] {
        if r.hover {
            c.rrect(x, y, w, ROW, 8.0, t.surface_2);
        }
        let (tx, ty) = (x + 13.0, y + (ROW - TILE) / 2.0);
        if !r.pix.is_some_and(|k| c.image(tx, ty, TILE, TILE, (TILE * 0.27).round(), k)) {
            crate::frame::tile(app, c, t, tx, ty, TILE, r.icon.as_deref(), &r.name);
        }
        if r.attention {
            c.rrect(tx + TILE - 5.0, ty - 2.0, 7.0, 7.0, 3.5, t.accent);
        }
        let nx = x + 48.0;
        let s = draw::fit(c, &r.name, nf, x + w - 8.0 - nx);
        c.text(nx, y + ROW / 2.0, &s, nf, if r.hover { t.text } else { t.muted });
        hits.push(x, y, w, ROW, Hit::Frame(FHit::Tray(r.uid)));
        y += ROW;
    }
    if v.shown < v.rows.len() {
        if v.more_hover {
            c.rrect(x, y, w, ROW, 8.0, t.surface_2);
        }
        c.text(x + 48.0, y + ROW / 2.0, &format!("+ {} more", v.rows.len() - v.shown), nf, t.faint);
        hits.push(x, y, w, ROW, Hit::Frame(FHit::TrayMore));
    }
}

fn menu_height(m: &MenuView) -> f32 {
    let lines: f32 = m.lines.iter().map(|l| if l.3 { GAP } else { LINE }).sum();
    lines + if m.note.is_empty() { 0.0 } else { LINE }
}

/// The open menu over the column, down from where it was opened, between `top` and `bottom`.
pub fn paint_menu(c: &mut Canvas, t: &Theme, v: &View, w: f32, top: f32, bottom: f32, hits: &mut Hits) {
    let Some(m) = &v.menu else { return };
    let (x, w) = (6.0, w - 12.0);
    let head = LINE + 5.0;
    let full = menu_height(m);
    let h = (full + head + 10.0).min(bottom - top);
    let y = f32::from_bits(m.at).min(bottom - h).max(top);
    c.rrect(x + 1.0, y + 2.0, w, h, 10.0, Rgba(0, 0, 0, 60));
    c.rrect(x, y, w, h, 10.0, t.surface);
    c.border(x, y, w, h, 10.0, 1.0, t.line_strong);
    // Nothing below it takes a click.
    hits.push(x, y, w, h, Hit::Frame(FHit::TrayMenu));
    let f = draw::ui(t, 12.0, false);
    let cy = y + 5.0 + LINE / 2.0;
    let mut tx = x + 12.0;
    if m.back {
        tx += c.text(tx, cy, "\u{f053}", draw::icon(9.0), t.muted) + 8.0;
        hits.push(x, y, w, head, Hit::Frame(FHit::TrayBack));
    }
    let title = draw::fit(c, &m.title, f, x + w - 12.0 - tx);
    c.text(tx, cy, &title, f, t.muted);
    c.rect(x + 8.0, y + head + 1.0, w - 16.0, 1.0, t.line);
    let (from, to) = (y + head + 4.0, y + h - 6.0);
    let start = hits.len();
    c.clip(x, from, w, to - from);
    let mut y = from - f32::from_bits(m.scroll).clamp(0.0, (full - (to - from)).max(0.0));
    if !m.note.is_empty() {
        c.text(x + 12.0, y + LINE / 2.0, m.note, f, t.faint);
    }
    for (label, id, enabled, line, on, sub) in &m.lines {
        if *line {
            c.rect(x + 12.0, y + GAP / 2.0, w - 24.0, 1.0, t.line);
            y += GAP;
            continue;
        }
        let cy = y + LINE / 2.0;
        if m.hover == Some(*id) && *enabled {
            c.rrect(x + 4.0, y, w - 8.0, LINE, 6.0, t.surface_hi);
        }
        let mut right = x + w - 12.0;
        if let Some(g) = if *sub { Some("\u{f054}") } else { on.then_some("\u{f00c}") } {
            let gf = draw::icon(9.0);
            right -= c.measure(g, gf);
            c.text(right, cy, g, gf, if *on { t.accent } else { t.muted });
            right -= 6.0;
        }
        let s = draw::fit(c, label, f, right - x - 12.0);
        c.text(x + 12.0, cy, &s, f, if *enabled { t.text } else { t.faint });
        if *enabled {
            hits.push(x + 4.0, y, w - 8.0, LINE, Hit::Frame(FHit::TrayEntry(*id)));
        }
        y += LINE;
    }
    c.unclip();
    hits.clip_since(start, from, to);
}

// ---------------------------------------------------------------------------------------------
// The mouse

pub fn menu_open(app: &App, out: &str) -> bool {
    app.ui.tray.menu.as_ref().is_some_and(|m| m.out == out)
}

pub fn close_menu(app: &mut App) {
    if let Some(m) = app.ui.tray.menu.take() {
        event(app, m.uid, 0, "closed");
        crate::frame::touch(app);
        crate::wmc::tray_menu(app);
    }
}

fn layout(app: &mut App, uid: u32) {
    let Some(m) = item(app, uid).and_then(|i| call(&i.owner, &i.menu, MENU, "GetLayout")) else { return };
    ask(app, m.append3(0i32, -1i32, Vec::<String>::new()), Op::Layout(uid));
}

fn event(app: &App, uid: u32, id: i32, what: &str) {
    let Some(mut m) = item(app, uid).and_then(|i| call(&i.owner, &i.menu, MENU, "Event")) else { return };
    m.set_no_reply(true);
    // SAFETY: time writes nowhere with a null pointer.
    let now = unsafe { libc::time(std::ptr::null_mut()) } as u32;
    send(app, m.append3(id, what, Variant(0i32)).append1(now));
}

/// The app fills menu `id` in before it shows.
fn about_to_show(app: &mut App, uid: u32, id: i32) {
    if let Some(mut m) = item(app, uid).and_then(|i| call(&i.owner, &i.menu, MENU, "AboutToShow")) {
        m.set_no_reply(true);
        send(app, m.append1(id));
    }
    event(app, uid, id, "opened");
    layout(app, uid);
}

pub fn open_menu(app: &mut App, out: &str, uid: u32) {
    let Some(i) = item(app, uid) else { return };
    let root = i.menu.is_empty().then(Entry::default);
    let at = crate::frame::pointer_y(app, out).unwrap_or(f32::MAX);
    app.ui.tray.menu = Some(Menu { out: out.to_string(), uid, path: Vec::new(), root, scroll: 0.0, at });
    about_to_show(app, uid, 0);
    crate::frame::touch(app);
    crate::wmc::tray_menu(app);
}

/// A click on something of ours.
pub fn act(app: &mut App, out: &str, h: &FHit) {
    match h {
        FHit::Tray(uid) => {
            let Some(i) = item(app, *uid) else { return };
            match call(&i.owner, &i.path, ITEM, "Activate").filter(|_| !i.only_menu) {
                Some(m) => ask(app, m.append2(0i32, 0i32), Op::Activate(*uid, out.to_string())),
                None => open_menu(app, out, *uid),
            }
        }
        FHit::TrayMore => app.ui.tray.all = true,
        FHit::TrayBack => {
            if let Some(m) = app.ui.tray.menu.as_mut() {
                m.path.pop();
                m.scroll = 0.0;
            }
        }
        FHit::TrayEntry(id) => {
            let Some(m) = app.ui.tray.menu.as_mut() else { return };
            let e = m.root.as_ref().and_then(|r| open_at(r, &m.path)).and_then(|e| e.children.iter().find(|c| c.id == *id));
            let (uid, sub) = (m.uid, e.is_some_and(|e| e.sub));
            if sub {
                m.path.push(*id);
                m.scroll = 0.0;
                about_to_show(app, uid, *id);
            } else {
                event(app, uid, *id, "clicked");
                close_menu(app);
            }
        }
        _ => {}
    }
    crate::frame::touch(app);
}

pub fn set_hover(app: &mut App, out: &str, h: Option<&FHit>) {
    let new = h.filter(|h| matches!(h, FHit::Tray(_) | FHit::TrayMore | FHit::TrayEntry(_))).map(|h| (out.to_string(), h.clone()));
    if app.ui.tray.hover != new {
        app.ui.tray.hover = new;
        crate::frame::touch(app);
    }
}

/// The pointer left the column: menu and unfolded rows fold up.
pub fn left(app: &mut App) {
    if std::mem::take(&mut app.ui.tray.all) | app.ui.tray.hover.take().is_some() {
        crate::frame::touch(app);
    }
    close_menu(app);
}

pub fn scroll(app: &mut App, out: &str, dy: f32, room: f32) {
    let Some(full) = view(app, out).and_then(|v| Some(menu_height(&v.menu?))) else { return };
    if let Some(m) = app.ui.tray.menu.as_mut() {
        m.scroll = (m.scroll + dy).clamp(0.0, (full + LINE + 15.0 - room).max(0.0));
        crate::frame::touch(app);
    }
}

/// Introspection.
pub fn state(app: &App) -> serde_json::Value {
    let items: Vec<_> = app
        .core
        .tray
        .items
        .iter()
        .map(|i| {
            let window = app.core.wm.windows.iter().any(|w| same(app, i, w));
            serde_json::json!({ "uid": i.uid, "name": identity(app, i).0, "id": i.id, "program": i.program, "pid": i.pid, "menu": !i.menu.is_empty(), "window": window })
        })
        .collect();
    serde_json::json!({ "serving": app.core.tray.owner, "items": items, "menu": app.ui.tray.menu.as_ref().map(|m| m.uid) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_lose_their_access_keys() {
        assert_eq!(label("_Quit"), "Quit");
        assert_eq!(label("snake__case _x"), "snake_case x");
    }

    fn prop(k: &str, v: Box<dyn RefArg>) -> (String, Variant<Box<dyn RefArg>>) {
        (k.to_string(), Variant(v))
    }

    #[test]
    fn menus_are_read_from_the_wire() {
        type Kids = Vec<Variant<Box<dyn RefArg>>>;
        let leaf = |id: i32, props: PropMap| Variant(Box::new((id, props, Kids::new())) as Box<dyn RefArg>);
        let sub = (3i32, [prop("label", Box::new("More".to_string()))].into_iter().collect::<PropMap>(), vec![leaf(4, [prop("label", Box::new("Inner".to_string()))].into_iter().collect())] as Kids);
        let kids: Kids = vec![
            leaf(1, [prop("type", Box::new("separator".to_string()))].into_iter().collect()),
            leaf(2, [prop("label", Box::new("_Exit".to_string())), prop("enabled", Box::new(false))].into_iter().collect()),
            leaf(9, [prop("visible", Box::new(false))].into_iter().collect()),
            Variant(Box::new(sub)),
            leaf(5, [prop("type", Box::new("separator".to_string()))].into_iter().collect()),
        ];
        let m = Message::new_signal("/x", "a.b", "C").unwrap().append2(1u32, (0i32, PropMap::new(), kids));
        let (_, (_, _, kids)) = m.read2::<u32, (i32, PropMap, Kids)>().unwrap();
        let l: Vec<Entry> = kids.iter().filter_map(|k| entry(k, 0, &mut 100)).collect();
        assert_eq!(l.iter().map(|e| e.id).collect::<Vec<_>>(), [1, 2, 3, 5]);
        assert!(l[1].label == "Exit" && !l[1].enabled && l[2].sub && l[2].children[0].label == "Inner");
        assert_eq!(tidy(&l).map(|e| e.id).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(open_at(&Entry { children: l, ..Default::default() }, &[3]).unwrap().children[0].id, 4);
    }

    #[test]
    fn pixels_are_argb() {
        let v: Vec<(i32, i32, Vec<u8>)> = vec![(1, 1, vec![255, 1, 2, 3]), (2, 1, vec![255, 10, 20, 30, 255, 40, 50, 60])];
        let m = Message::new_signal("/x", "a.b", "C").unwrap().append1(Variant(v));
        let v = m.read1::<Variant<Box<dyn RefArg>>>().unwrap();
        let r = pixels(&*v.0).unwrap();
        assert_eq!((r.w, r.h, r.px), (2, 1, vec![10, 20, 30, 255, 40, 50, 60, 255]));
    }
}
