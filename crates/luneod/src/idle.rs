//! Idle chain (replaces hypridle, B-059): screensaver, lock, displays off and suspend after
//! `idle.ac` / `idle.battery` times without input, through ext-idle-notify-v1 (the compositor
//! honours Wayland idle inhibitors, e.g. fullscreen video). A suspend becomes
//! suspend-then-hibernate when `hibernate_after_s` is set (`lock::sleep`).
//!
//! Further inhibitors: `org.freedesktop.ScreenSaver.Inhibit` (served here on the session bus)
//! and the "Stay awake" switch hold the whole chain; logind `idle` block inhibitors (downloads,
//! builds) hold only the suspend (checked when it fires, re-checked every [`RECHECK`] while
//! still idle). While one of our own inhibitors is active the idle notifications are removed;
//! they are created anew (timers from zero) when the last one goes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::rc::Rc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use dbus::blocking::LocalConnection;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::MatchRule;
use dbus::{Message, MessageType};
use serde_json::{Value as Json, json};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::ExtIdleNotificationV1;

use crate::app::App;

/// Re-check of logind idle inhibitors while idle and blocked.
const RECHECK: Duration = Duration::from_secs(60);
const SS_NAME: &str = "org.freedesktop.ScreenSaver";
const SS_IFACE: &str = "org.freedesktop.ScreenSaver";
const SS_PATHS: [&str; 2] = ["/org/freedesktop/ScreenSaver", "/ScreenSaver"];
const STAY_AWAKE_ITEM: &str = "stay-awake";

/// The chain's steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Saver,
    Lock,
    ScreenOff,
    Suspend,
}

const ALL: [Which; 4] = [Which::Saver, Which::Lock, Which::ScreenOff, Which::Suspend];

impl Which {
    fn idx(self) -> usize {
        self as usize
    }
    fn name(self) -> &'static str {
        ["saver", "lock", "screen_off", "suspend"][self.idx()]
    }
}

#[derive(Default)]
pub struct Idle {
    notes: [Option<ExtIdleNotificationV1>; 4],
    /// Timeouts the notifications were made with (seconds; to notice config changes).
    made_with: [u32; 4],
    /// Currently idle past each timeout.
    idle: [bool; 4],
    /// The chain switched the displays off (on again at input).
    pub screens_off: bool,
    pub stay_awake: bool,
    /// ScreenSaver cookies: cookie → (sender, app, reason).
    cookies: HashMap<u32, (String, String, String)>,
    next_cookie: u32,
    ss: Option<ScreenSaver>,
    recheck: Option<RegistrationToken>,
}

struct ScreenSaver {
    conn: LocalConnection,
    inbox: Rc<RefCell<Vec<Message>>>,
    owner: bool,
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection, which lives in `App` as long as the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

fn inhibited(app: &App) -> bool {
    let i = &app.core.idle;
    i.stay_awake || !i.cookies.is_empty()
}

/// The times in force now (AC or battery), as [saver, lock, screen off, suspend].
fn times(app: &App) -> [u32; 4] {
    let t = app.core.config.idle.times(crate::power::on_battery(app));
    [t.saver_after_s, t.lock_after_s, t.screen_off_after_s, t.suspend_after_s]
}

/// Starts the idle chain and the ScreenSaver service (if `idle.enabled`).
pub fn start(app: &mut App) {
    if app.core.config.idle.enabled {
        start_screensaver(app);
    }
    sync(app);
}

/// Config or power source changed: re-create notifications with the new timeouts, start/stop
/// the service.
pub fn config_changed(app: &mut App) {
    let on = app.core.config.idle.enabled;
    if on && app.core.idle.ss.is_none() {
        start_screensaver(app);
    } else if !on && let Some(ss) = app.core.idle.ss.take() {
        let _ = ss.conn.release_name(SS_NAME);
        ss.conn.channel().flush();
        app.core.idle.cookies.clear();
    }
    sync(app);
}

/// Makes the idle notifications match config and inhibitors.
fn sync(app: &mut App) {
    let want = app.core.config.idle.enabled && !inhibited(app);
    let times = times(app);
    if !want || app.core.idle.made_with != times {
        let i = &mut app.core.idle;
        for n in i.notes.iter_mut().filter_map(Option::take) {
            n.destroy();
        }
        i.idle = [false; 4];
        cancel_recheck(app);
        // The new notifications start from zero and send no `resumed` for the old state: without this
        // the screens would count as off until the next full cycle (gauges off, lid inhibitor held).
        screens_on(app);
    }
    if !want {
        return;
    }
    app.core.idle.made_with = times;
    for w in ALL {
        let s = times[w.idx()];
        if app.core.idle.notes[w.idx()].is_none() && s > 0 {
            app.core.idle.notes[w.idx()] = app.idle_notification(s as u64 * 1000, w);
        }
    }
}

/// The seat arrived (initial roundtrip): notifications can be made now.
pub fn seat_ready(app: &mut App) {
    if app.core.ipc.is_some() {
        sync(app);
    }
}

/// From the Wayland dispatch: idle past a timeout (`idle`) or input again.
pub fn event(app: &mut App, which: Which, idle: bool) {
    if std::env::var_os("LUNEO_IDLE_DEBUG").is_some() {
        eprintln!("luneod: idle {which:?} {}", if idle { "idled" } else { "resumed" });
    }
    app.core.idle.idle[which.idx()] = idle;
    if !idle {
        match which {
            Which::Saver => crate::saver::hide(app),
            Which::ScreenOff => screens_on(app),
            _ => {}
        }
        if matches!(which, Which::Saver | Which::ScreenOff) {
            crate::notify::digest::back(app);
        }
        if !app.core.idle.idle[Which::Suspend.idx()] {
            cancel_recheck(app);
        }
        return;
    }
    fire(app, which);
}

fn fire(app: &mut App, which: Which) {
    if inhibited(app) {
        return;
    }
    // logind idle inhibitors (downloads, builds) only hold the suspend: the rest still comes.
    if which == Which::Suspend && crate::lock::logind_idle_blocked(app) {
        schedule_recheck(app);
        return;
    }
    if matches!(which, Which::Saver | Which::ScreenOff) {
        crate::notify::digest::away(app);
    }
    match which {
        // While locked luneo-lock shows it itself (layer surfaces are hidden under the lock).
        Which::Saver => crate::saver::show(app),
        Which::Lock => {
            if let Err(e) = crate::lock::lock(app) {
                eprintln!("luneod: idle lock: {e}");
            }
        }
        Which::ScreenOff => screens_off(app),
        Which::Suspend => {
            if let Err(e) = crate::lock::sleep(app) {
                eprintln!("luneod: idle suspend: {e}");
            }
        }
    }
}

fn dpms(app: &mut App, on: bool) -> Result<(), String> {
    crate::outpower::set(app, on)
}

fn screens_off(app: &mut App) {
    crate::saver::hide(app);
    crate::lid::screens(app, true);
    match dpms(app, false) {
        Ok(()) => app.core.idle.screens_off = true,
        Err(e) => {
            eprintln!("luneod: displays off: {e}");
            crate::lid::screens(app, false);
        }
    }
}

fn screens_on(app: &mut App) {
    // luneo-wm wakes the displays on key/pointer input itself (power.rs); this covers
    // other activity (an inhibitor, a wakeup).
    if std::mem::take(&mut app.core.idle.screens_off) {
        if let Err(e) = dpms(app, true) {
            eprintln!("luneod: displays on: {e}");
        }
        crate::lid::screens(app, false);
        // The frame's gauges go on.
        crate::frame::touch(app);
    }
}

fn schedule_recheck(app: &mut App) {
    if app.core.idle.recheck.is_some() {
        return;
    }
    app.core.idle.recheck = app
        .handle()
        .insert_source(Timer::from_duration(RECHECK), |_, _, app: &mut App| {
            app.core.idle.recheck = None;
            if app.core.idle.idle[Which::Suspend.idx()] {
                fire(app, Which::Suspend);
            }
            TimeoutAction::Drop
        })
        .ok();
}

fn cancel_recheck(app: &mut App) {
    if let Some(t) = app.core.idle.recheck.take() {
        app.handle().remove(t);
    }
}

/// The lock state changed: the desktop screensaver goes (luneo-lock draws its own); timers keep
/// running while locked, so later steps count from the last input, as with hypridle.
pub fn lock_changed(app: &mut App) {
    if app.core.lock.state != crate::lock::State::Unlocked {
        crate::saver::hide(app);
    } else {
        crate::frame::touch(app);
    }
}

/// After resume: fresh timers (the compositor's idle state may be stale).
pub fn resumed_from_sleep(app: &mut App) {
    app.core.idle.made_with = [u32::MAX; 4];
    app.core.idle.screens_off = false;
    crate::lid::screens(app, false);
    sync(app);
    crate::updates::resumed(app);
}

/// The "Stay awake" switch. Returns the previous value.
pub fn set_stay_awake(app: &mut App, on: bool) -> bool {
    let old = app.core.idle.stay_awake;
    if old == on {
        return old;
    }
    app.core.idle.stay_awake = on;
    if on {
        let mut item = crate::items::needs(
            STAY_AWAKE_ITEM,
            "idle",
            "Staying awake",
            "Idle lock and suspend are paused",
            crate::items::Urgency::Normal,
        );
        item.action = Some("Turn off".into());
        item.target = Some(crate::items::Target::Command(format!("{} run system.stay_awake on=false", luneo_bin())));
        crate::status::add_item(app, item);
    } else if app.core.items.remove(STAY_AWAKE_ITEM).is_some() {
        app.items_changed(None);
    }
    sync(app);
    old
}

fn luneo_bin() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("luneo")))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "luneo".into())
}

pub fn state(app: &App) -> Json {
    let i = &app.core.idle;
    let t = times(app);
    let hib = app.core.config.idle.times(crate::sleepask::on_battery(app)).hibernate_after_s;
    json!({
        "enabled": app.core.config.idle.enabled,
        "on_battery": crate::power::on_battery(app),
        "times": ALL.iter().map(|w| (w.name(), t[w.idx()])).collect::<std::collections::BTreeMap<_, _>>(),
        "watching": ALL.iter().filter(|w| i.notes[w.idx()].is_some()).map(|w| w.name()).collect::<Vec<_>>(),
        "idle": ALL.iter().filter(|w| i.idle[w.idx()]).map(|w| w.name()).collect::<Vec<_>>(),
        "screens_off": i.screens_off,
        "hibernate": crate::lock::sleep_state(app, hib),
        "stay_awake": i.stay_awake,
        "screensaver_service": i.ss.as_ref().map(|s| s.owner),
        "screensaver": crate::saver::state(app),
        "inhibitors": i.cookies.values().map(|(_, a, r)| format!("{a}: {r}")).collect::<Vec<_>>(),
        "logind_blockers": crate::lock::logind_idle_blockers(app),
    })
}

// ---------------------------------------------------------------------------------------------
// org.freedesktop.ScreenSaver

fn start_screensaver(app: &mut App) {
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::Session) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            eprintln!("luneod: session bus: {e}; no ScreenSaver inhibitors");
            return;
        }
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
    // Inhibiting clients that vanish without UnInhibit.
    let _ = conn.add_match_no_cb("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged'");
    let owner = match conn.request_name(SS_NAME, false, false, false) {
        Ok(dbus::blocking::stdintf::org_freedesktop_dbus::RequestNameReply::PrimaryOwner) => true,
        Ok(r) => {
            eprintln!("luneod: {SS_NAME} is taken ({r:?}); waiting in the queue");
            false
        }
        Err(e) => {
            eprintln!("luneod: {SS_NAME}: {e}");
            return;
        }
    };
    let fd = conn.channel().watch().fd;
    app.core.idle.ss = Some(ScreenSaver { conn, inbox, owner });
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(s) = &app.core.idle.ss else { return Ok(PostAction::Remove) };
        if s.conn.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: session bus connection lost; no ScreenSaver inhibitors");
            app.core.idle.ss = None;
            return Ok(PostAction::Remove);
        }
        pump(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: ScreenSaver source: {e}");
        app.core.idle.ss = None;
        return;
    }
    pump(app);
}

fn pump(app: &mut App) {
    loop {
        let Some(s) = &app.core.idle.ss else { return };
        while let Ok(true) = s.conn.process(Duration::ZERO) {}
        let msgs = std::mem::take(&mut *s.inbox.borrow_mut());
        if msgs.is_empty() {
            s.conn.channel().flush();
            return;
        }
        for m in msgs {
            handle(app, m);
        }
    }
}

fn error(m: &Message, name: &str, text: &str) -> Message {
    let text = std::ffi::CString::new(text.replace('\0', "")).unwrap_or_default();
    m.error(&dbus::strings::ErrorName::new(name).expect("valid error name"), &text)
}

const INTROSPECT: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.ScreenSaver">
    <method name="Inhibit"><arg name="application_name" type="s" direction="in"/><arg name="reason_for_inhibit" type="s" direction="in"/><arg name="cookie" type="u" direction="out"/></method>
    <method name="UnInhibit"><arg name="cookie" type="u" direction="in"/></method>
    <method name="GetActive"><arg type="b" direction="out"/></method>
    <method name="GetActiveTime"><arg type="u" direction="out"/></method>
    <method name="SimulateUserActivity"/>
    <method name="Lock"/>
  </interface>
</node>"#;

fn handle(app: &mut App, m: Message) {
    match m.msg_type() {
        MessageType::Signal => match (m.interface().as_deref(), m.member().as_deref()) {
            (Some("org.freedesktop.DBus"), Some("NameAcquired")) if m.get1::<String>().as_deref() == Some(SS_NAME) => {
                if let Some(s) = &mut app.core.idle.ss {
                    s.owner = true;
                    eprintln!("luneod: now serving {SS_NAME}");
                }
            }
            (Some("org.freedesktop.DBus"), Some("NameLost")) if m.get1::<String>().as_deref() == Some(SS_NAME) => {
                if let Some(s) = &mut app.core.idle.ss {
                    s.owner = false;
                }
            }
            (Some("org.freedesktop.DBus"), Some("NameOwnerChanged")) => {
                let (name, _old, new): (Option<String>, Option<String>, Option<String>) = m.get3();
                if let (Some(name), Some(new)) = (name, new)
                    && name.starts_with(':')
                    && new.is_empty()
                {
                    let before = app.core.idle.cookies.len();
                    app.core.idle.cookies.retain(|_, (sender, ..)| *sender != name);
                    if app.core.idle.cookies.len() != before {
                        sync(app);
                    }
                }
            }
            _ => {}
        },
        MessageType::MethodCall => {
            let member = m.member().map(|s| s.to_string()).unwrap_or_default();
            let iface = m.interface().map(|s| s.to_string());
            let path = m.path().map(|p| p.to_string()).unwrap_or_default();
            let reply = match (iface.as_deref(), member.as_str()) {
                (Some("org.freedesktop.DBus.Introspectable"), "Introspect") => m.method_return().append1(INTROSPECT),
                (Some("org.freedesktop.DBus.Peer"), "Ping") => m.method_return(),
                _ if !SS_PATHS.contains(&path.as_str()) => error(&m, "org.freedesktop.DBus.Error.UnknownObject", "no such object"),
                (None | Some(SS_IFACE), "Inhibit") => match m.read2::<String, String>() {
                    Ok((app_name, reason)) => {
                        let sender = m.sender().map(|s| s.to_string()).unwrap_or_default();
                        let i = &mut app.core.idle;
                        i.next_cookie = i.next_cookie.wrapping_add(1).max(1);
                        let cookie = i.next_cookie;
                        i.cookies.insert(cookie, (sender, app_name, reason));
                        sync(app);
                        m.method_return().append1(cookie)
                    }
                    Err(e) => error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
                },
                (None | Some(SS_IFACE), "UnInhibit") => match m.read1::<u32>() {
                    Ok(cookie) => {
                        let sender = m.sender().map(|s| s.to_string()).unwrap_or_default();
                        // Only the client that took a cookie may drop it.
                        let mine = app.core.idle.cookies.get(&cookie).is_some_and(|(s, ..)| *s == sender);
                        if mine {
                            app.core.idle.cookies.remove(&cookie);
                            sync(app);
                        }
                        m.method_return()
                    }
                    Err(e) => error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
                },
                (None | Some(SS_IFACE), "GetActive") => {
                    m.method_return().append1(app.core.lock.state == crate::lock::State::Locked)
                }
                (None | Some(SS_IFACE), "GetActiveTime") => {
                    let secs = app.core.lock.since.map_or(0, |t| t.elapsed().as_secs() as u32);
                    m.method_return().append1(secs)
                }
                (None | Some(SS_IFACE), "SimulateUserActivity") => m.method_return(),
                (None | Some(SS_IFACE), "Lock") => {
                    if let Err(e) = crate::lock::lock(app) {
                        eprintln!("luneod: ScreenSaver.Lock: {e}");
                    }
                    m.method_return()
                }
                _ => error(&m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("unknown method {member}")),
            };
            if !m.get_no_reply()
                && let Some(s) = &app.core.idle.ss
            {
                let _ = s.conn.send(reply);
                s.conn.channel().flush();
            }
        }
        _ => {}
    }
}
