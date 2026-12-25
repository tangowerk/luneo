//! Notification server (`org.freedesktop.Notifications`, spec 1.2 plus KDE's inline reply).
//!
//! One private session bus connection in calloop. Notifications become `notice` items in the
//! info panel's column (id `n<nid>`) with the extra [`Notif`] data; toasts follow luneo's rule
//! (~4 s, critical stays, low none) and DND / fullscreen / per-app rules. Closing is detected by
//! diffing the items after every change ([`sync`]), so every way an item can leave (dismiss,
//! clear all, CLI, expiry) sends `NotificationClosed` with the reason that was noted for it.
//!
//! If another daemon owns the name, luneod waits in the bus queue and takes over as soon as the
//! name is released.

pub mod markup;
pub mod digest;
pub mod triage;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use dbus::arg::{PropMap, RefArg};
use dbus::blocking::LocalConnection;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::{MatchRule, MessageType};
use dbus::Message;
use serde::Serialize;
use serde_json::json;

use crate::app::App;
use crate::config::RuleCfg;
use crate::items::{Added, Item, Kind, Urgency};
use crate::ipc;
use markup::Span;

pub const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const IFACE: &str = "org.freedesktop.Notifications";
const TIMEOUT: Duration = Duration::from_millis(500);
/// Sounds closer together than this are skipped (bursts of notifications).
const SOUND_GAP: Duration = Duration::from_millis(400);

/// `NotificationClosed` reasons.
pub const EXPIRED: u32 = 1;
pub const DISMISSED: u32 = 2;
pub const CLOSED: u32 = 3;

const CAPABILITIES: &[&str] =
    &["actions", "body", "body-markup", "body-hyperlinks", "persistence", "sound", "inline-reply"];

const INTROSPECT: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
 <interface name="org.freedesktop.Notifications">
  <method name="GetCapabilities"><arg type="as" direction="out"/></method>
  <method name="Notify">
   <arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/>
   <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/>
   <arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/>
  </method>
  <method name="CloseNotification"><arg type="u" direction="in"/></method>
  <method name="GetServerInformation">
   <arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/>
  </method>
  <signal name="NotificationClosed"><arg type="u"/><arg type="u"/></signal>
  <signal name="ActionInvoked"><arg type="u"/><arg type="s"/></signal>
  <signal name="ActivationToken"><arg type="u"/><arg type="s"/></signal>
  <signal name="NotificationReplied"><arg type="u"/><arg type="s"/></signal>
 </interface>
 <interface name="org.freedesktop.DBus.Introspectable"><method name="Introspect"><arg type="s" direction="out"/></method></interface>
 <interface name="org.freedesktop.DBus.Peer"><method name="Ping"/></interface>
</node>"#;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Low,
    #[default]
    Normal,
    Critical,
}

impl Level {
    fn parse(s: &str) -> Option<Level> {
        match s {
            "low" => Some(Level::Low),
            "normal" => Some(Level::Normal),
            "critical" => Some(Level::Critical),
            _ => None,
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct NAction {
    pub key: String,
    pub label: String,
}

/// What a notification carries beyond the item.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Notif {
    pub nid: u32,
    pub app: String,
    pub level: Level,
    /// Actions besides "default".
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<NAction>,
    pub default_action: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Progress 0..100 (`value` hint).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<u8>,
    /// Inline reply supported; the placeholder text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    pub resident: bool,
    pub transient: bool,
    /// Toasts and sound suppressed by a rule.
    pub muted: bool,
    /// Needs you / later / quiet (B-060).
    pub triage: triage::Triage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_entry: Option<String>,
    /// Body with markup (empty: plain `item.body`).
    #[serde(skip)]
    pub spans: Vec<Span>,
    #[serde(skip)]
    pub pid: Option<u32>,
    /// The D-Bus unique name that sent it (None: luneo's own): action signals go only there.
    #[serde(skip)]
    pub sender: Option<String>,
    /// App icon (image key; None: monogram).
    #[serde(skip)]
    pub icon: Option<u64>,
    /// Content image (`image-data` / `image-path`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<NImage>,
}

#[cfg(test)]
impl Notif {
    pub fn test(app: &str, triage: triage::Triage) -> Notif {
        Notif {
            nid: 1,
            app: app.into(),
            level: Level::Normal,
            actions: Vec::new(),
            default_action: false,
            category: None,
            value: None,
            reply: None,
            resident: false,
            transient: false,
            muted: false,
            triage,
            desktop_entry: None,
            spans: Vec::new(),
            pid: None,
            sender: None,
            icon: None,
            image: None,
        }
    }
}

/// A notification's content image: drawn as avatar (small or square sources) or as preview
/// under the text.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct NImage {
    #[serde(skip)]
    pub key: u64,
    pub w: u32,
    pub h: u32,
    pub avatar: bool,
}

/// Image hints of a request.
#[derive(Debug)]
pub enum ImageHint {
    Raw(crate::images::Raw),
    /// image-path: file path, file:// URI or icon name.
    Path(String),
}

/// A parsed `Notify` call.
#[derive(Debug, Default)]
pub struct Request {
    pub app: String,
    pub replaces: u32,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub level: Level,
    pub timeout: i32,
    pub category: Option<String>,
    pub desktop_entry: Option<String>,
    pub value: Option<u8>,
    pub reply: Option<String>,
    pub resident: bool,
    pub transient: bool,
    pub sound_file: Option<String>,
    pub sound_name: Option<String>,
    pub suppress_sound: bool,
    /// x-canonical-private-synchronous / x-dunst-stack-tag: replaces the app's notification with the same tag.
    pub tag: Option<String>,
    pub pid: Option<u32>,
    /// The caller's D-Bus unique name (None: luneo's own notifications).
    pub sender: Option<String>,
    /// `app_icon`: icon name, path or file:// URI.
    pub icon: String,
    pub image: Option<ImageHint>,
    /// No toast and no sound: only in the list.
    pub silent: bool,
    /// From before luneod started: when it came (unix seconds) and whether it was opened; no news to anyone.
    pub since: Option<(u64, bool)>,
}

struct Live {
    timer: Option<RegistrationToken>,
    app: String,
    tag: Option<String>,
}

pub struct Notify {
    conn: LocalConnection,
    inbox: Rc<RefCell<Vec<Message>>>,
    /// We own the bus name (else: queued behind another daemon).
    pub owner: bool,
    next: u32,
    live: HashMap<u32, Live>,
    /// Close reason noted before an item is removed (default: dismissed).
    reasons: HashMap<u32, u32>,
    /// Notifications that "Clear all" is removing (the reason sent stays DISMISSED).
    cleared: HashSet<u32>,
    last_sound: Option<Instant>,
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection, which lives in `App` as long as the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

pub fn item_id(nid: u32) -> String {
    format!("n{nid}")
}

#[cfg(test)]
fn nid_of(id: &str) -> Option<u32> {
    id.strip_prefix('n')?.parse().ok()
}

/// Case-insensitive glob with `*` and `?`; empty matches everything.
pub fn glob(pat: &str, s: &str) -> bool {
    if pat.is_empty() {
        return true;
    }
    let p: Vec<char> = pat.to_lowercase().chars().collect();
    let s: Vec<char> = s.to_lowercase().chars().collect();
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// First rule matching app and summary.
pub fn rule_for<'a>(rules: &'a [RuleCfg], app: &str, summary: &str) -> Option<&'a RuleCfg> {
    rules.iter().find(|r| glob(&r.app, app) && glob(&r.summary, summary))
}

// ---------------------------------------------------------------------------------------------
// Bus

/// Connects to the session bus and asks for the name (queued if someone else has it).
pub fn start(app: &mut App) {
    if !app.core.config.notify.enabled || app.core.notify.is_some() {
        return;
    }
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::Session) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            eprintln!("luneod: session bus: {e}; notifications off");
            return;
        }
    };
    let inbox = Rc::new(RefCell::new(Vec::new()));
    let ib = inbox.clone();
    conn.start_receive(
        MatchRule::new(),
        Box::new(move |m, _| {
            ib.borrow_mut().push(m);
            true
        }),
    );
    let owner = match conn.request_name(NAME, false, false, false) {
        Ok(dbus::blocking::stdintf::org_freedesktop_dbus::RequestNameReply::PrimaryOwner) => true,
        Ok(r) => {
            eprintln!("luneod: {NAME} is taken ({r:?}); waiting in the queue");
            false
        }
        Err(e) => {
            eprintln!("luneod: {NAME}: {e}; notifications off");
            return;
        }
    };
    let fd = conn.channel().watch().fd;
    let n = Notify { conn, inbox, owner, next: 0, live: HashMap::new(), reasons: HashMap::new(), cleared: HashSet::new(), last_sound: None };
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(n) = &app.core.notify else { return Ok(PostAction::Remove) };
        if n.conn.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: session bus connection lost; notifications off");
            app.core.notify = None;
            return Ok(PostAction::Remove);
        }
        pump(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: session bus source: {e}");
        return;
    }
    app.core.notify = Some(n);
    pump(app);
}

/// Releases the name (config switched off).
pub fn stop(app: &mut App) {
    if let Some(n) = app.core.notify.take() {
        let _ = n.conn.release_name(NAME);
        n.conn.channel().flush();
    }
}

/// Dispatches buffered messages until none are left.
fn pump(app: &mut App) {
    loop {
        let Some(n) = &app.core.notify else { return };
        while let Ok(true) = n.conn.process(Duration::ZERO) {}
        let msgs = std::mem::take(&mut *n.inbox.borrow_mut());
        if msgs.is_empty() {
            n.conn.channel().flush();
            return;
        }
        for m in msgs {
            handle(app, m);
        }
    }
}

fn send(app: &App, m: Message) {
    if let Some(n) = &app.core.notify {
        let _ = n.conn.send(m);
        n.conn.channel().flush();
    }
}

fn signal(app: &App, member: &str, nid: u32, arg: impl dbus::arg::Append) {
    if let Ok(m) = Message::new_signal(PATH, IFACE, member) {
        send(app, m.append2(nid, arg));
    }
}

/// A signal for the notification's sender only (destination = its unique name): the activation
/// token is the sender's, not every client's on the bus. None when the message can't be
/// addressed (a bad name).
fn unicast(member: &str, nid: u32, arg: impl dbus::arg::Append, dest: &str) -> Option<Message> {
    let mut m = Message::new_signal(PATH, IFACE, member).ok()?.append2(nid, arg);
    m.set_destination(Some(dbus::strings::BusName::new(dest.to_string()).ok()?));
    Some(m)
}

fn error(m: &Message, name: &str, text: &str) -> Message {
    let text = std::ffi::CString::new(text.replace('\0', "")).unwrap_or_default();
    m.error(&dbus::strings::ErrorName::new(name).expect("valid error name"), &text)
}

fn handle(app: &mut App, m: Message) {
    match m.msg_type() {
        MessageType::Signal => {
            let ours = m.interface().as_deref() == Some("org.freedesktop.DBus")
                && m.get1::<String>().as_deref() == Some(NAME);
            let Some(n) = &mut app.core.notify else { return };
            match m.member().as_deref() {
                Some("NameAcquired") if ours => {
                    n.owner = true;
                    eprintln!("luneod: now serving {NAME}");
                }
                Some("NameLost") if ours => {
                    n.owner = false;
                    eprintln!("luneod: lost {NAME}");
                }
                _ => {}
            }
        }
        MessageType::MethodCall => {
            let member = m.member().map(|s| s.to_string()).unwrap_or_default();
            let iface = m.interface().map(|s| s.to_string());
            let reply = match (iface.as_deref(), member.as_str()) {
                (Some("org.freedesktop.DBus.Introspectable"), "Introspect") => m.method_return().append1(INTROSPECT),
                (Some("org.freedesktop.DBus.Peer"), "Ping") => m.method_return(),
                _ if m.path().as_deref() != Some(PATH) => {
                    error(&m, "org.freedesktop.DBus.Error.UnknownObject", "no such object")
                }
                (None | Some(IFACE), "GetCapabilities") => m.method_return().append1(CAPABILITIES.to_vec()),
                (None | Some(IFACE), "GetServerInformation") => {
                    m.method_return().append2("luneo", "luneo").append2(env!("CARGO_PKG_VERSION"), "1.2")
                }
                (None | Some(IFACE), "Notify") => match parse(app, &m) {
                    Ok(req) => {
                        let nid = notify(app, req);
                        m.method_return().append1(nid)
                    }
                    Err(e) => error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e),
                },
                (None | Some(IFACE), "CloseNotification") => match m.read1::<u32>() {
                    Ok(nid) => {
                        close(app, nid, CLOSED);
                        m.method_return()
                    }
                    Err(e) => error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
                },
                _ => error(&m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("unknown method {member}")),
            };
            if !m.get_no_reply() {
                send(app, reply);
            }
        }
        _ => {}
    }
}

fn h_str(h: &PropMap, k: &str) -> Option<String> {
    h.get(k)?.0.as_str().map(String::from).filter(|s| !s.is_empty())
}

fn h_i64(h: &PropMap, k: &str) -> Option<i64> {
    h.get(k)?.0.as_i64()
}

fn h_bool(h: &PropMap, k: &str) -> bool {
    h.get(k).is_some_and(|v| v.0.as_i64().is_some_and(|x| x != 0) || v.0.as_str() == Some("true"))
}

fn parse(app: &App, m: &Message) -> Result<Request, String> {
    let mut it = m.iter_init();
    let e = |e: dbus::arg::TypeMismatchError| e.to_string();
    let app_name: String = it.read().map_err(e)?;
    let replaces: u32 = it.read().map_err(e)?;
    let icon: String = it.read().map_err(e)?;
    let summary: String = it.read().map_err(e)?;
    let body: String = it.read().map_err(e)?;
    let actions: Vec<String> = it.read().map_err(e)?;
    let hints: PropMap = it.read().map_err(e)?;
    let timeout: i32 = it.read().map_err(e)?;
    let pid = h_i64(&hints, "sender-pid").and_then(|p| u32::try_from(p).ok()).filter(|p| *p > 0).or_else(|| {
        let sender = m.sender()?.to_string();
        let n = app.core.notify.as_ref()?;
        let p = n.conn.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", TIMEOUT);
        p.method_call::<(u32,), _, _, _>("org.freedesktop.DBus", "GetConnectionUnixProcessID", (sender,)).ok().map(|r| r.0)
    });
    Ok(Request {
        silent: false,
        since: None,
        app: app_name,
        replaces,
        summary,
        body,
        actions: actions.chunks(2).map(|c| (c[0].clone(), c.get(1).cloned().unwrap_or_default())).collect(),
        level: match h_i64(&hints, "urgency") {
            Some(0) => Level::Low,
            Some(2) => Level::Critical,
            _ => Level::Normal,
        },
        timeout,
        category: h_str(&hints, "category"),
        desktop_entry: h_str(&hints, "desktop-entry"),
        value: h_i64(&hints, "value").map(|v| v.clamp(0, 100) as u8),
        reply: hints
            .contains_key("x-kde-reply-placeholder-text")
            .then(|| h_str(&hints, "x-kde-reply-placeholder-text").unwrap_or_else(|| "Reply".into())),
        resident: h_bool(&hints, "resident"),
        transient: h_bool(&hints, "transient"),
        sound_file: h_str(&hints, "sound-file"),
        sound_name: h_str(&hints, "sound-name"),
        suppress_sound: h_bool(&hints, "suppress-sound"),
        tag: h_str(&hints, "x-canonical-private-synchronous").or_else(|| h_str(&hints, "x-dunst-stack-tag")),
        pid,
        sender: m.sender().map(|s| s.to_string()),
        icon,
        image: ["image-data", "image_data"]
            .iter()
            .find_map(|k| h_raw(&hints, k))
            .map(ImageHint::Raw)
            .or_else(|| ["image-path", "image_path"].iter().find_map(|k| h_str(&hints, k)).map(ImageHint::Path))
            .or_else(|| h_raw(&hints, "icon_data").map(ImageHint::Raw)),
    })
}

/// An `(iiibiiay)` image hint.
fn h_raw(h: &PropMap, k: &str) -> Option<crate::images::Raw> {
    let v = &h.get(k)?.0;
    let mut it = v.as_iter()?;
    // The variant holds the struct; some senders nest it one level deeper.
    let first = it.next()?;
    let fields: Vec<&dyn RefArg> = if first.as_i64().is_some() {
        std::iter::once(first).chain(it).collect()
    } else {
        first.as_iter()?.collect()
    };
    if fields.len() != 7 {
        return None;
    }
    let n = |i: usize| fields[i].as_i64().and_then(|x| i32::try_from(x).ok());
    let owned = fields[6].box_clone();
    let bytes: Vec<u8> = match dbus::arg::cast::<Vec<u8>>(&*owned) {
        Some(b) => b.clone(),
        None => fields[6].as_iter()?.filter_map(|b| b.as_u64().map(|x| x as u8)).collect(),
    };
    crate::images::raw_from_hint(n(0)?, n(1)?, n(2)?, n(3)? != 0, n(4)?, n(5)?, &bytes)
}

/// Resolves the app icon and content image of a request to image keys.
fn images_of(app: &mut App, req: &mut Request) -> (Option<u64>, Option<NImage>) {
    let icon = if !req.icon.is_empty() {
        Some(app.images.icon(&req.icon))
    } else {
        app.ui.pal_apps_refresh();
        let entry = req.desktop_entry.as_deref().and_then(|d| app.ui.pal_app_for(d)).or_else(|| app.ui.pal_app_for(&req.app));
        entry.filter(|e| !e.icon.is_empty()).map(|e| e.icon.clone()).map(|i| app.images.icon(&i))
    };
    let avatar = |w: u32, h: u32| w.max(h) <= 128 || (w as f32 / h as f32 - 1.0).abs() < 0.05;
    let image = match req.image.take() {
        Some(ImageHint::Raw(r)) => {
            let (w, h) = (r.w, r.h);
            Some(NImage { key: app.images.raw(r), w, h, avatar: avatar(w, h) })
        }
        Some(ImageHint::Path(p)) => {
            let path = p.strip_prefix("file://").unwrap_or(&p);
            if path.starts_with('/') {
                let path = Path::new(path);
                let svg = path.extension().is_some_and(|x| x == "svg" || x == "svgz");
                let size = if svg && path.is_file() { Some((64, 64)) } else { crate::images::probe(path) };
                size.filter(|(w, h)| *w > 0 && *h > 0 && *w <= crate::images::MAX_SIDE && *h <= crate::images::MAX_SIDE)
                    .map(|(w, h)| NImage { key: app.images.file(path), w, h, avatar: avatar(w, h) })
            } else if p.contains("://") {
                None // only local files
            } else {
                Some(NImage { key: app.images.icon(&p), w: 64, h: 64, avatar: true })
            }
        }
        None => None,
    };
    (icon, image)
}

// ---------------------------------------------------------------------------------------------
// Model

/// Shows a notification (from the bus or `notify.send`); returns its id.
pub fn notify(app: &mut App, mut req: Request) -> u32 {
    let Some(n) = &mut app.core.notify else { return 0 };
    let cfg = app.core.config.notify.clone();
    let rule = rule_for(&cfg.rule, &req.app, &req.summary).cloned().unwrap_or_default();
    let level = rule.urgency.as_deref().and_then(Level::parse).unwrap_or(req.level);

    // Same id when replacing a live one (by id or by synchronous tag), else a new one.
    let by_tag = req.tag.as_ref().and_then(|t| {
        n.live.iter().find(|(_, l)| l.tag.as_ref() == Some(t) && l.app == req.app).map(|(k, _)| *k)
    });
    let nid = match (req.replaces, by_tag) {
        (r, _) if r != 0 && n.live.contains_key(&r) => r,
        (_, Some(t)) => t,
        _ => {
            n.next = n.next.wrapping_add(1).max(1);
            n.next
        }
    };
    if rule.hide {
        return nid;
    }
    if req.since.is_none() {
        crate::events::notification(app, nid, &req.app, &req.summary, &req.body);
    }
    let (icon, image) = images_of(app, &mut req);
    let Some(n) = &mut app.core.notify else { return 0 };
    let (spans, plain) = markup::parse(&req.body);
    let styled = spans.iter().any(|s| s.b || s.i || s.u || s.link.is_some());
    let mut actions = Vec::new();
    let mut default_action = false;
    for (key, label) in &req.actions {
        if key == "default" {
            default_action = true;
        } else if !key.is_empty() {
            actions.push(NAction { key: key.clone(), label: if label.is_empty() { key.clone() } else { label.clone() } });
        }
    }
    let replacing = n.live.contains_key(&nid);
    let notif = Notif {
        nid,
        app: req.app.clone(),
        level,
        actions,
        default_action,
        category: req.category.clone(),
        value: req.value,
        reply: req.reply.clone(),
        resident: req.resident,
        transient: req.transient,
        muted: rule.mute,
        triage: rule.triage.as_deref().and_then(triage::Triage::parse).unwrap_or_else(|| {
            if !cfg.triage {
                triage::Triage::Later
            } else if rule.mute {
                triage::Triage::Quiet
            } else {
                triage::classify(&req.app, &req.summary, req.category.as_deref(), level, req.transient)
            }
        }),
        desktop_entry: req.desktop_entry.clone(),
        spans: if styled { spans } else { Vec::new() },
        pid: req.pid,
        sender: req.sender.clone(),
        icon,
        image,
    };
    let item = Item {
        id: item_id(nid),
        kind: Kind::Notice,
        source: if req.app.is_empty() { "notification".into() } else { req.app.clone() },
        title: if req.summary.is_empty() { req.app.clone() } else { req.summary.clone() },
        body: plain.trim_end().to_string(),
        urgency: if level == Level::Critical { Urgency::Urgent } else { Urgency::Normal },
        target: None,
        action: None,
        dismissable: true,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: Some(Box::new(notif)),
    };
    let live = n.live.entry(nid).or_insert(Live { timer: None, app: String::new(), tag: None });
    live.app = req.app.clone();
    live.tag = req.tag.clone();
    if let Some(t) = live.timer.take() {
        app.handle().remove(t);
    }

    let id = item.id.clone();
    let (_, added) = app.core.items.add(item);
    // A replace with a progress value only updates; other replaces count as news again.
    let news = match added {
        Added::New => true,
        Added::Replaced { escalated } => escalated || req.value.is_none(),
    };
    if news && replacing {
        app.core.items.set_unread(&id);
    }
    if let Some((at, opened)) = req.since {
        app.core.items.set_since(&id, at, opened);
    }
    trim(app, cfg.max as usize);

    let critical = level == Level::Critical;
    let sorted_quiet = cfg.triage
        && !critical
        && app.core.items.get(&id).and_then(|i| i.notif.as_ref()).is_some_and(|n| n.triage == triage::Triage::Quiet);
    let quiet = req.silent || rule.mute || level == Level::Low || sorted_quiet || (!critical && (crate::games::quiet(app) || (cfg.fullscreen_quiet && fullscreen(app))));
    let toast = news && !quiet;

    // Expiry: the app's timeout (0 / -1: stays until dismissed); transient ones leave with the toast.
    // `[notify] keep_expired`: the app's timeout no longer removes it (its toast still goes).
    let ms = match req.timeout {
        t if t > 0 && app.core.config.notify.keep_expired && !req.transient => None,
        t if t > 0 => Some(t as u64),
        _ if req.transient && !critical => Some(if toast { app.core.config.panel.toast_ms as u64 } else { 0 }),
        _ => None,
    };
    // Under the open panel a toast isn't shown (only its sound plays): an expiring notification
    // then stays in the panel's list until it is read or dismissed, instead of vanishing unseen.
    let unseen = toast && crate::panel::is_open(app);
    let ms = if unseen { None } else { ms };
    if let Some(ms) = ms {
        let t = app
            .handle()
            .insert_source(Timer::from_duration(Duration::from_millis(ms)), move |_, _, app: &mut App| {
                if let Some(l) = app.core.notify.as_mut().and_then(|n| n.live.get_mut(&nid)) {
                    l.timer = None;
                }
                close(app, nid, EXPIRED);
                TimeoutAction::Drop
            })
            .ok();
        if let Some(l) = app.core.notify.as_mut().and_then(|n| n.live.get_mut(&nid)) {
            l.timer = t;
        }
    }

    if news && !quiet && rule.sound != Some(false) && !req.suppress_sound {
        play(app, &req, critical);
    }
    app.items_changed(toast.then_some(id.as_str()));
    if req.since.is_none() {
        ipc::broadcast(app, "notify", json!({ "id": nid, "app": req.app, "summary": req.summary }));
    }
    nid
}

/// Drops the oldest notifications beyond `max` (captures have a limit of their own, crate::capture::kept).
fn trim(app: &mut App, max: usize) {
    let mut ns: Vec<(u64, String, u32)> = app
        .core
        .items
        .all()
        .iter()
        .filter_map(|i| i.notif.as_ref().map(|n| (i.created, i.id.clone(), n.nid)))
        .filter(|(_, _, nid)| app.cap.kept.get(*nid).is_none())
        .collect();
    if ns.len() <= max {
        return;
    }
    ns.sort();
    let drop = ns.len() - max;
    for (_, id, nid) in ns.into_iter().take(drop) {
        if let Some(n) = &mut app.core.notify {
            n.reasons.insert(nid, EXPIRED);
        }
        app.core.items.remove(&id);
    }
}

/// Removes a notification with a reason (the signal goes out from [`sync`]).
pub fn close(app: &mut App, nid: u32, reason: u32) {
    let Some(n) = &mut app.core.notify else { return };
    if !n.live.contains_key(&nid) {
        return;
    }
    n.reasons.insert(nid, reason);
    if app.core.items.remove(&item_id(nid)).is_some() {
        app.items_changed(None);
    } else {
        sync(app);
    }
}

/// "Clear all" is about to remove every dismissable notification. They close with reason
/// DISMISSED as before; this only tells [`sync`] which closes came from it (a running
/// conversion's progress notification is not cancelled by "Clear all").
pub fn note_clear_all(app: &mut App) {
    let nids: Vec<u32> = app.core.items.all().iter().filter(|i| i.dismissable).filter_map(|i| i.notif.as_ref().map(|n| n.nid)).collect();
    if let Some(n) = &mut app.core.notify {
        n.cleared.extend(nids);
    }
}

/// Reason sent for a closed notification and whether "Clear all" removed it.
fn take_reason(reasons: &mut HashMap<u32, u32>, cleared: &mut HashSet<u32>, nid: u32) -> (u32, bool) {
    (reasons.remove(&nid).unwrap_or(DISMISSED), cleared.remove(&nid))
}

/// After any item change: notifications that are gone send `NotificationClosed`.
pub fn sync(app: &mut App) {
    let Some(n) = &mut app.core.notify else { return };
    let gone: Vec<u32> = n.live.keys().copied().filter(|nid| app.core.items.get(&item_id(*nid)).is_none()).collect();
    for nid in gone {
        let Some(n) = &mut app.core.notify else { return };
        let (reason, by_clear_all) = take_reason(&mut n.reasons, &mut n.cleared, nid);
        if let Some(l) = n.live.remove(&nid)
            && let Some(t) = l.timer
        {
            app.handle().remove(t);
        }
        signal(app, "NotificationClosed", nid, reason);
        crate::capture::convert::closed(app, nid, reason, by_clear_all);
        crate::capture::kept::closed(app, nid);
    }
}

/// Runs an action of notification item `id` ("default" = the click). Focuses the sender's
/// window for the default action; removes the notification unless it is resident or
/// `[notify] click = "open"` keeps it (then it is marked opened).
pub fn invoke(app: &mut App, id: &str, key: &str) -> Result<(), String> {
    let n = app.core.items.get(id).and_then(|i| i.notif.clone()).ok_or_else(|| format!("no notification {id}"))?;
    let keep = app.core.config.notify.click != "open_remove";
    let known = key == "default" || n.actions.iter().any(|a| a.key == key);
    if !known {
        return Err(format!("notification {id} has no action {key:?}"));
    }
    // luneo's own toasts (screenshots, the features).
    if crate::capture::out::action(app, n.nid, key) || crate::optional::clicked(app, n.nid, key) || crate::sleepask::action(app, n.nid, key) || crate::quit::action(app, n.nid, key) {
        done(app, id, &n, keep);
        return Ok(());
    }
    if (key != "default" || n.default_action)
        && let Some(dest) = n.sender.as_deref()
    {
        // Spec 1.2: the token first, so the app can raise its window when it handles the action
        // (luneo-wm only; luneod focuses the sender's window itself as well). Only to the sender:
        // a broadcast token would let any client on the bus take the focus with it.
        if let Some(m) = crate::activation::token().and_then(|t| unicast("ActivationToken", n.nid, t, dest)) {
            send(app, m);
        }
    }
    if key != "default" || n.default_action {
        // As the spec and other servers do: every client hears the action.
        signal(app, "ActionInvoked", n.nid, key);
    }
    if key == "default"
        && let Err(e) = focus_sender(app, &n)
    {
        eprintln!("luneod: notification {id}: {e}");
    }
    done(app, id, &n, keep);
    Ok(())
}

/// After an action: the notification stays marked opened (`keep`), or goes unless resident.
fn done(app: &mut App, id: &str, n: &Notif, keep: bool) {
    if keep {
        app.core.items.set_opened(id);
        crate::capture::kept::opened(app, n.nid);
        app.items_changed(None);
    } else if !n.resident {
        close(app, n.nid, DISMISSED);
    }
}

/// Sends an inline reply (KDE `NotificationReplied`).
pub fn reply(app: &mut App, id: &str, text: &str) -> Result<(), String> {
    let n = app.core.items.get(id).and_then(|i| i.notif.clone()).ok_or_else(|| format!("no notification {id}"))?;
    if n.reply.is_none() {
        return Err(format!("notification {id} takes no reply"));
    }
    if !crate::optional::replied(app, n.nid, text) {
        signal(app, "NotificationReplied", n.nid, text);
    }
    if !n.resident {
        close(app, n.nid, DISMISSED);
    }
    Ok(())
}

fn parent_pid(pid: u32) -> Option<u32> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // pid (comm) state ppid …; comm may contain spaces and parentheses.
    s.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// A window `focus_sender` may pick: address, pid, class (app_id), rank (lower: focused more
/// recently).
struct Cand {
    addr: String,
    pid: i64,
    class: String,
    rank: i64,
}

/// The window of process `pid` (or an ancestor), else one whose class contains one of `names`.
fn pick_sender(cands: &[Cand], mut pid: Option<u32>, names: &[String]) -> Option<String> {
    for _ in 0..8 {
        let Some(p) = pid.filter(|p| *p > 1) else { break };
        if let Some(c) = cands.iter().filter(|c| c.pid == p as i64).min_by_key(|c| c.rank) {
            return Some(c.addr.clone());
        }
        pid = parent_pid(p);
    }
    cands
        .iter()
        .filter(|c| names.iter().any(|n| !n.is_empty() && c.class.to_lowercase().contains(n.as_str())))
        .min_by_key(|c| c.rank)
        .map(|c| c.addr.clone())
}

/// Focuses the window of the sending process (or an ancestor), else one whose class matches
/// the desktop entry or app name.
fn focus_sender(app: &mut App, n: &Notif) -> Result<(), String> {
    let names: Vec<String> = [n.desktop_entry.clone(), Some(n.app.clone())].into_iter().flatten().map(|s| s.to_lowercase()).collect();
    let st = &app.core.wm;
    let rank = |id: u32| st.recent.iter().position(|r| *r == id).map_or(i64::MAX, |p| p as i64);
    let cands: Vec<Cand> =
        st.windows.iter().map(|w| Cand { addr: w.id.to_string(), pid: w.pid as i64, class: w.app_id.clone(), rank: rank(w.id) }).collect();
    let id: u32 = pick_sender(&cands, n.pid, &names).ok_or("sender window not found")?.parse().map_err(|_| "bad window id")?;
    crate::wmc::focus_window(app, id);
    Ok(())
}

/// Why a notification of `app_name` got no toast (for notify:send's reply).
pub fn quiet_reason(app: &App, app_name: &str, summary: &str, level: Level) -> &'static str {
    let cfg = &app.core.config.notify;
    let rule = rule_for(&cfg.rule, app_name, summary).cloned().unwrap_or_default();
    let level = rule.urgency.as_deref().and_then(Level::parse).unwrap_or(level);
    if rule.mute {
        "a notification rule mutes this app"
    } else if level == Level::Low {
        "low urgency never toasts"
    } else if cfg.triage
        && level != Level::Critical
        && rule.triage.as_deref().and_then(triage::Triage::parse).unwrap_or_else(|| triage::classify(app_name, summary, None, level, false))
            == triage::Triage::Quiet
    {
        "it is sorted as quiet (media, transfers …): panel only; a [[notify.rule]] with triage = \"later\" changes that"
    } else if level != Level::Critical && cfg.dnd {
        "do not disturb is on"
    } else if level != Level::Critical && crate::games::quiet(app) {
        "game mode keeps it quiet ([games] quiet)"
    } else if level != Level::Critical && cfg.fullscreen_quiet && fullscreen(app) {
        "the focused window is fullscreen (quiet while fullscreen)"
    } else if crate::panel::is_open(app) {
        "the panel is open (it shows there under notifications; close the panel first to get a toast)"
    } else {
        "unknown"
    }
}

/// Is the focused window fullscreen?
fn fullscreen(app: &App) -> bool {
    let st = &app.core.wm;
    st.windows.iter().any(|w| w.id == st.focus.0 && w.fullscreen)
}

// ---------------------------------------------------------------------------------------------
// Sound

pub use luneo_proto::data_dirs;

/// A sound by XDG sound theme name (freedesktop theme, stereo).
fn sound_by_name(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return None;
    }
    for d in data_dirs() {
        for ext in ["oga", "ogg", "wav"] {
            let p = d.join("sounds/freedesktop/stereo").join(format!("{name}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// luneo's bundled sound (`<data dir>/luneo/sounds/<name>.oga`).
pub(crate) fn bundled(name: &str) -> Option<PathBuf> {
    data_dirs().into_iter().map(|d| d.join("luneo/sounds").join(format!("{name}.oga"))).find(|p| p.is_file())
}

fn play(app: &mut App, req: &Request, critical: bool) {
    let cfg = &app.core.config.notify;
    let own = req
        .sound_file
        .as_deref()
        .map(|f| PathBuf::from(f.strip_prefix("file://").unwrap_or(f)))
        .filter(|p| p.is_absolute() && p.is_file())
        .or_else(|| req.sound_name.as_deref().and_then(sound_by_name));
    let path = own.or_else(|| {
        if !cfg.sound {
            return None;
        }
        let custom = if critical { &cfg.sound_critical_file } else { &cfg.sound_file };
        if !custom.is_empty() {
            return Some(PathBuf::from(custom)).filter(|p| p.is_file());
        }
        bundled(if critical { "critical" } else { "notify" })
    });
    let Some(path) = path else { return };
    let Some(n) = &mut app.core.notify else { return };
    if n.last_sound.is_some_and(|t| t.elapsed() < SOUND_GAP) {
        return;
    }
    n.last_sound = Some(Instant::now());
    play_file(app, &path);
}

pub fn play_file(app: &mut App, path: &Path) {
    // A guest never plays on the user's speakers (LUNEO_GUEST_ALLOW=audio. for null sinks).
    if let Err(e) = crate::guest_gate("audio.pipewire") {
        eprintln!("luneod: sound: {e}");
        return;
    }
    let argv = vec!["pw-play".to_string(), path.to_string_lossy().into_owned()];
    if let Err(e) = crate::spawn::spawn(app, &argv, None) {
        eprintln!("luneod: sound: {e}");
    }
}

/// Notifications currently shown (None: luneod isn't the notification daemon).
pub fn live_count(app: &App) -> Option<usize> {
    app.core.notify.as_ref().map(|n| n.live.len())
}

/// State for introspection.
pub fn state(app: &App) -> serde_json::Value {
    match &app.core.notify {
        Some(n) => json!({ "owner": n.owner, "live": n.live.len(), "dnd": app.core.config.notify.dnd }),
        None => json!(null),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn activation_token_goes_to_the_sender_only() {
        let m = super::unicast("ActivationToken", 7, "tok", ":1.42").unwrap();
        assert_eq!(m.destination().as_deref(), Some(":1.42"));
        assert_eq!(m.member().as_deref(), Some("ActivationToken"));
        assert_eq!(m.get2::<u32, String>(), (Some(7), Some("tok".into())));
        assert!(super::unicast("ActivationToken", 7, "tok", "not a bus name!").is_none());
    }

    #[test]
    fn clear_all_keeps_reason_dismissed() {
        let mut reasons = HashMap::new();
        let mut cleared: HashSet<u32> = [1, 2].into_iter().collect();
        reasons.insert(2, EXPIRED);
        assert_eq!(take_reason(&mut reasons, &mut cleared, 1), (DISMISSED, true));
        // A reason noted for another cause is kept (and still flagged as cleared).
        assert_eq!(take_reason(&mut reasons, &mut cleared, 2), (EXPIRED, true));
        // A plain dismissal.
        assert_eq!(take_reason(&mut reasons, &mut cleared, 3), (DISMISSED, false));
        assert!(cleared.is_empty());
    }

    use super::*;

    #[test]
    fn sender_by_process_tree_then_class() {
        let me = std::process::id();
        let parent = parent_pid(me).unwrap() as i64;
        let c = |addr: &str, pid, class: &str, rank| Cand { addr: addr.into(), pid, class: class.into(), rank };
        let cands = vec![c("a", parent, "kitty", 3), c("b", parent, "kitty", 1), c("f", 99_999_999, "org.mozilla.firefox", 0)];
        assert_eq!(pick_sender(&cands, Some(me), &[]).as_deref(), Some("b"), "an ancestor's most recent window");
        assert_eq!(pick_sender(&cands, None, &["firefox".into()]).as_deref(), Some("f"));
        assert_eq!(pick_sender(&cands, None, &["gimp".into(), String::new()]), None);
    }

    #[test]
    fn globs() {
        assert!(glob("", "x"));
        assert!(glob("spot*", "Spotify"));
        assert!(glob("*fy", "Spotify"));
        assert!(glob("s?otify", "Spotify"));
        assert!(glob("*", ""));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b*c", "aXXbYY"));
        assert!(!glob("spot", "Spotify"));
    }

    #[test]
    fn rules_first_match_wins() {
        let rules = vec![
            RuleCfg { app: "chat*".into(), summary: "*urgent*".into(), urgency: Some("critical".into()), ..Default::default() },
            RuleCfg { app: "chat*".into(), mute: true, ..Default::default() },
        ];
        assert!(rule_for(&rules, "Chatty", "very urgent").unwrap().urgency.is_some());
        assert!(rule_for(&rules, "Chatty", "hi").unwrap().mute);
        assert!(rule_for(&rules, "mail", "hi").is_none());
    }

    #[test]
    fn item_ids_round_trip() {
        assert_eq!(nid_of(&item_id(42)), Some(42));
        assert_eq!(nid_of("battery"), None);
    }
}
