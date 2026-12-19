//! Bluetooth (M11c): BlueZ over the system bus.
//!
//! One libdbus connection in calloop (like crate::sysbus). Signals from BlueZ only mark the
//! state dirty; one `GetManagedObjects` re-read runs a moment later. Calls that take long
//! (pair, connect, power) are sent without blocking: their replies arrive in the inbox and are
//! matched by serial, so BlueZ can call our pairing agent while a `Pair` is pending.
//!
//! luneod registers as the default BlueZ agent (`KeyboardDisplay`). A request that needs the
//! user (confirm a code, type a PIN, authorise) opens a small dialog on the focused output; the
//! method call is answered when the user decides. Discovery runs only while the Bluetooth mode
//! of the panel is open, at most [`DISCOVER_FOR`].

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use dbus::arg::{PropMap, Variant, prop_cast};
use dbus::blocking::LocalConnection;
use dbus::channel::MatchingReceiver;
use dbus::message::MatchRule;
use dbus::{Message, MessageType, Path};
use luneo_render::Font;
use serde::Serialize;
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, KeyIn, Role, Spec};
use crate::panel::{Hit, Hits};

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";
const AGENT_MGR: &str = "org.bluez.AgentManager1";
const AGENT_IFACE: &str = "org.bluez.Agent1";
const AGENT_PATH: &str = "/org/luneo/bluetooth/agent";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const TIMEOUT: Duration = Duration::from_millis(1500);
const REREAD_DELAY: Duration = Duration::from_millis(200);
/// Longest discovery per opening of the Bluetooth mode.
pub const DISCOVER_FOR: Duration = Duration::from_secs(120);
/// Battery warning threshold (percent); warned again only after it rose above + 5.
const LOW: u8 = 20;
const DIALOG_W: f32 = 440.0;
const DIALOG_H: f32 = 176.0;

const INTROSPECT: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node><interface name="org.bluez.Agent1">
<method name="Release"/>
<method name="RequestPinCode"><arg type="o" direction="in"/><arg type="s" direction="out"/></method>
<method name="DisplayPinCode"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
<method name="RequestPasskey"><arg type="o" direction="in"/><arg type="u" direction="out"/></method>
<method name="DisplayPasskey"><arg type="o" direction="in"/><arg type="u" direction="in"/><arg type="q" direction="in"/></method>
<method name="RequestConfirmation"><arg type="o" direction="in"/><arg type="u" direction="in"/></method>
<method name="RequestAuthorization"><arg type="o" direction="in"/></method>
<method name="AuthorizeService"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
<method name="Cancel"/>
</interface></node>"#;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Device {
    #[serde(skip)]
    pub path: String,
    pub address: String,
    /// Alias (BlueZ falls back to the address).
    pub name: String,
    /// The device told its name (else `name` is the address).
    pub named: bool,
    pub icon: String,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub battery: Option<u8>,
    /// Set while it is in range during discovery.
    pub rssi: Option<i16>,
}

impl Device {
    /// Short type for the list (AUDIO, MOUSE …).
    pub fn kind(&self) -> &'static str {
        let i = self.icon.as_str();
        if i.starts_with("audio") {
            "audio"
        } else if i == "input-mouse" || i == "input-tablet" {
            "mouse"
        } else if i == "input-keyboard" {
            "keyboard"
        } else if i == "input-gaming" {
            "gamepad"
        } else if i == "phone" {
            "phone"
        } else if i == "computer" {
            "computer"
        } else {
            "device"
        }
    }

    /// Nerd Font glyph.
    pub fn glyph(&self) -> &'static str {
        match self.kind() {
            "audio" if self.icon == "audio-card" => "\u{f04c3}",
            "audio" => "\u{f02cb}",
            "mouse" => "\u{f037d}",
            "keyboard" => "\u{f030c}",
            "gamepad" => "\u{f0296}",
            "phone" => "\u{f011c}",
            "computer" => "\u{f0322}",
            _ => "\u{f00af}",
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
pub struct Adapter {
    #[serde(skip)]
    pub path: String,
    pub name: String,
    pub powered: bool,
    pub discovering: bool,
}

/// A call whose reply we wait for.
#[derive(Clone, Debug)]
enum Op {
    Pair(String),
    Connect(String),
    Disconnect(String),
    Power(bool),
    Register,
    Default,
    Other(&'static str),
}

pub struct Bluetooth {
    conn: LocalConnection,
    inbox: Rc<RefCell<Vec<Message>>>,
    /// Unique bus name of bluetoothd (agent calls must come from it).
    owner: Option<String>,
    pub adapter: Option<Adapter>,
    pub devices: Vec<Device>,
    scheduled: bool,
    pending: HashMap<u32, Op>,
    /// Addresses with a call in flight: "pairing", "connecting", "disconnecting".
    pub busy: BTreeMap<String, &'static str>,
    agent: bool,
    /// Discovery we started and when it ends.
    discover_until: Option<Instant>,
    discover_timer: Option<RegistrationToken>,
    /// Discovery ends when the Bluetooth mode closes (else only by time: an agent asked).
    discover_tied: bool,
    /// Battery level we warned at, per address.
    warned: HashMap<String, u8>,
    pub error: Option<String>,
    /// First read done (no toasts for what was already connected).
    seen: bool,
}

/// What the pairing dialog asks.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// Both sides show this code: does it match?
    Confirm(u32),
    /// Just-works pairing started by the device.
    Authorize,
    /// Type the device's PIN.
    Pin,
    /// Type the device's 6-digit passkey.
    Passkey,
    /// Type this PIN on the device.
    ShowPin(String),
    /// Type this passkey on the device (`entered` digits so far).
    ShowPasskey(u32, u16),
}

pub struct Prompt {
    /// The agent call to answer (None: nothing to answer, Show*).
    call: Option<Message>,
    pub ask: Ask,
    pub device: String,
    device_path: String,
    pub input: String,
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection, which lives in `App` as long as the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

type Objects = HashMap<Path<'static>, HashMap<String, PropMap>>;

/// Guest hook for screenshots (README): `LUNEO_GUEST_ANON=1` on a guest luneod shows the real
/// devices under generic names, without addresses. Never honoured outside a guest.
fn anonymous() -> bool {
    crate::guest() && std::env::var_os("LUNEO_GUEST_ANON").is_some_and(|v| v == "1")
}

fn anon_name(icon: Option<&str>) -> String {
    match icon.unwrap_or("") {
        i if i.contains("headset") || i.contains("headphone") => "Headphones",
        i if i.contains("keyboard") => "Keyboard",
        i if i.contains("mouse") => "Mouse",
        i if i.contains("phone") => "Phone",
        i if i.contains("audio") => "Speaker",
        _ => "Device",
    }
    .into()
}

impl Bluetooth {
    fn read(&self) -> Result<(Option<Adapter>, Vec<Device>), String> {
        let p = self.conn.with_proxy(BLUEZ, "/", TIMEOUT);
        let (objs,): (Objects,) = p.method_call("org.freedesktop.DBus.ObjectManager", "GetManagedObjects", ()).map_err(|e| e.to_string())?;
        let mut adapters: Vec<Adapter> = objs
            .iter()
            .filter_map(|(path, ifs)| {
                let a = ifs.get(ADAPTER)?;
                Some(Adapter {
                    path: path.to_string(),
                    name: prop_cast::<String>(a, "Alias").cloned().unwrap_or_default(),
                    powered: prop_cast::<bool>(a, "Powered").copied().unwrap_or(false),
                    discovering: prop_cast::<bool>(a, "Discovering").copied().unwrap_or(false),
                })
            })
            .collect();
        adapters.sort_by(|a, b| a.path.cmp(&b.path));
        let adapter = adapters.into_iter().next();
        let Some(a) = &adapter else { return Ok((None, Vec::new())) };
        let mut devices: Vec<Device> = objs
            .iter()
            .filter_map(|(path, ifs)| {
                let d = ifs.get(DEVICE)?;
                if prop_cast::<Path>(d, "Adapter").map(|p| p.to_string()).as_deref() != Some(a.path.as_str()) {
                    return None;
                }
                let mut address = prop_cast::<String>(d, "Address").cloned().unwrap_or_default();
                let mut name = prop_cast::<String>(d, "Alias").cloned().unwrap_or_else(|| address.clone());
                if anonymous() {
                    (name, address) = (anon_name(prop_cast::<String>(d, "Icon").map(String::as_str)), "00:00:00:00:00:00".into());
                }
                Some(Device {
                    path: path.to_string(),
                    name,
                    named: prop_cast::<String>(d, "Name").is_some(),
                    icon: prop_cast::<String>(d, "Icon").cloned().unwrap_or_default(),
                    paired: prop_cast::<bool>(d, "Paired").copied().unwrap_or(false) || prop_cast::<bool>(d, "Bonded").copied().unwrap_or(false),
                    trusted: prop_cast::<bool>(d, "Trusted").copied().unwrap_or(false),
                    connected: prop_cast::<bool>(d, "Connected").copied().unwrap_or(false),
                    battery: ifs.get(BATTERY).and_then(|b| prop_cast::<u8>(b, "Percentage").copied()),
                    rssi: prop_cast::<i16>(d, "RSSI").copied(),
                    address,
                })
            })
            .collect();
        // Paired first (connected on top), then nearby by signal; names before bare addresses.
        devices.sort_by(|x, y| {
            (!x.paired, !x.connected, !x.named, -(x.rssi.unwrap_or(-200) as i32), x.name.to_lowercase())
                .cmp(&(!y.paired, !y.connected, !y.named, -(y.rssi.unwrap_or(-200) as i32), y.name.to_lowercase()))
        });
        Ok((adapter, devices))
    }

    fn drain(&self) {
        while let Ok(true) = self.conn.process(Duration::ZERO) {}
    }

    fn send(&mut self, m: Message, op: Op) -> Result<(), String> {
        crate::guest_gate("bluetooth.bluez")?;
        let serial = self.conn.channel().send(m).map_err(|_| "system bus: send failed".to_string())?;
        self.conn.channel().flush();
        self.pending.insert(serial, op);
        Ok(())
    }

    fn reply(&self, m: Message) {
        let _ = self.conn.channel().send(m);
        self.conn.channel().flush();
    }

    pub fn device(&self, q: &str) -> Result<Device, String> {
        let ql = q.trim().to_lowercase();
        if ql.is_empty() {
            return Err("no device given".into());
        }
        if let Some(d) = self.devices.iter().find(|d| d.address.to_lowercase() == ql || d.name.to_lowercase() == ql) {
            return Ok(d.clone());
        }
        let hits: Vec<&Device> = self.devices.iter().filter(|d| d.name.to_lowercase().contains(&ql)).collect();
        match hits.as_slice() {
            [d] => Ok((*d).clone()),
            [] => Err(format!("no Bluetooth device {q:?} (paired or found nearby)")),
            _ => Err(format!("{q:?} matches {}: give the address", hits.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", "))),
        }
    }

    /// Short state for tiles: "off", "on", "WH-1000XM5 · 80 %" (+n).
    pub fn summary(&self) -> String {
        let Some(a) = &self.adapter else { return "no adapter".into() };
        if !a.powered {
            return "off".into();
        }
        let conn: Vec<&Device> = self.devices.iter().filter(|d| d.connected).collect();
        match conn.as_slice() {
            [] => "on".into(),
            [d, rest @ ..] => {
                let mut s = d.name.clone();
                if let Some(b) = d.battery {
                    s.push_str(&format!(" · {b} %"));
                }
                if !rest.is_empty() {
                    s.push_str(&format!(" +{}", rest.len()));
                }
                s
            }
        }
    }

    pub fn discovering(&self) -> bool {
        self.discover_until.is_some()
    }

    pub fn discover_left(&self) -> Option<Duration> {
        self.discover_until.map(|u| u.saturating_duration_since(Instant::now()))
    }
}

fn method(path: &str, iface: &str, member: &str) -> Result<Message, String> {
    Message::new_method_call(BLUEZ, path, iface, member)
}

fn set_prop(path: &str, iface: &str, prop: &str, v: bool) -> Result<Message, String> {
    Ok(method(path, PROPS, "Set")?.append3(iface, prop, Variant(v)))
}

fn error(m: &Message, name: &str, text: &str) -> Message {
    let text = std::ffi::CString::new(text.replace('\0', "")).unwrap_or_default();
    m.error(&dbus::strings::ErrorName::new(name).expect("valid error name"), &text)
}

/// Connects to BlueZ (no system bus or no bluetoothd: Bluetooth stays off in luneo).
pub fn start(app: &mut App) {
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::System) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            eprintln!("luneod: system bus: {e}; no Bluetooth");
            return;
        }
    };
    let rules = [
        format!("type='signal',sender='{BLUEZ}'"),
        format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{BLUEZ}'"),
    ];
    for r in &rules {
        if let Err(e) = conn.add_match_no_cb(r) {
            eprintln!("luneod: dbus match {r}: {e}");
        }
    }
    let inbox: Rc<RefCell<Vec<Message>>> = Default::default();
    let ib = inbox.clone();
    conn.start_receive(
        MatchRule::new(),
        Box::new(move |m, _| {
            ib.borrow_mut().push(m);
            true
        }),
    );
    let fd = conn.channel().watch().fd;
    let bt = Bluetooth {
        conn,
        inbox,
        owner: None,
        adapter: None,
        devices: Vec::new(),
        scheduled: false,
        pending: HashMap::new(),
        busy: BTreeMap::new(),
        agent: false,
        discover_until: None,
        discover_timer: None,
        discover_tied: true,
        warned: HashMap::new(),
        error: None,
        seen: false,
    };
    app.core.bluetooth = Some(bt);
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(b) = &app.core.bluetooth else { return Ok(PostAction::Remove) };
        if b.conn.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: system bus connection lost; Bluetooth off");
            prompt_close(app);
            app.core.bluetooth = None;
            return Ok(PostAction::Remove);
        }
        pump(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: bluetooth source: {e}");
        app.core.bluetooth = None;
        return;
    }
    bluez_appeared(app);
    pump(app);
}

/// bluetoothd is (back) on the bus: read its state, register the agent.
fn bluez_appeared(app: &mut App) {
    let Some(b) = app.core.bluetooth.as_mut() else { return };
    let owner: Option<String> = b
        .conn
        .with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", TIMEOUT)
        .method_call("org.freedesktop.DBus", "GetNameOwner", (BLUEZ,))
        .map(|(o,): (String,)| o)
        .ok();
    b.owner = owner;
    b.agent = false;
    if b.owner.is_none() {
        b.adapter = None;
        b.devices.clear();
        return;
    }
    if crate::guest() {
        reread(app);
        return;
    }
    let reg = method("/org/bluez", AGENT_MGR, "RegisterAgent").map(|m| m.append2(Path::from(AGENT_PATH), "KeyboardDisplay"));
    match reg {
        Ok(m) => {
            if let Err(e) = b.send(m, Op::Register) {
                b.error = Some(e);
            }
        }
        Err(e) => b.error = Some(e),
    }
    reread(app);
}

fn pump(app: &mut App) {
    loop {
        let Some(b) = &app.core.bluetooth else { return };
        b.drain();
        let msgs: Vec<Message> = std::mem::take(&mut *b.inbox.borrow_mut());
        if msgs.is_empty() {
            return;
        }
        for m in msgs {
            handle(app, m);
        }
    }
}

fn handle(app: &mut App, m: Message) {
    match m.msg_type() {
        MessageType::Signal => {
            if m.member().as_deref() == Some("NameOwnerChanged") && m.sender().as_deref() == Some("org.freedesktop.DBus") {
                let Ok((name, _old, new)) = m.read3::<String, String, String>() else { return };
                if name == BLUEZ {
                    if new.is_empty() {
                        prompt_close(app);
                        if let Some(b) = app.core.bluetooth.as_mut() {
                            b.owner = None;
                            b.agent = false;
                            b.adapter = None;
                            b.devices.clear();
                            b.pending.clear();
                            b.busy.clear();
                        }
                        changed(app, Vec::new());
                    } else {
                        bluez_appeared(app);
                    }
                }
                return;
            }
            schedule(app);
        }
        MessageType::MethodReturn | MessageType::Error => {
            let Some(serial) = m.get_reply_serial() else { return };
            let Some(op) = app.core.bluetooth.as_mut().and_then(|b| b.pending.remove(&serial)) else { return };
            let mut m = m;
            let res = m.as_result().map(|_| ()).map_err(|e| (e.name().unwrap_or("").to_string(), e.message().unwrap_or("failed").to_string()));
            replied(app, op, res);
        }
        MessageType::MethodCall => agent_call(app, m),
    }
}

fn name_of(app: &App, addr: &str) -> String {
    app.core.bluetooth.as_ref().and_then(|b| b.devices.iter().find(|d| d.address == addr)).map_or_else(|| addr.to_string(), |d| d.name.clone())
}

fn replied(app: &mut App, op: Op, res: Result<(), (String, String)>) {
    if !matches!(op, Op::Other("stop-discovery") | Op::Other("discovery")) {
        match &res {
            Ok(()) => eprintln!("luneod: bluetooth {op:?}: ok"),
            Err((name, e)) => eprintln!("luneod: bluetooth {op:?}: {name}: {e}"),
        }
    }
    match op {
        Op::Register => match res {
            Ok(()) => {
                if let Some(b) = app.core.bluetooth.as_mut() {
                    b.agent = true;
                    if let Ok(m) = method("/org/bluez", AGENT_MGR, "RequestDefaultAgent").map(|m| m.append1(Path::from(AGENT_PATH))) {
                        let _ = b.send(m, Op::Default);
                    }
                }
            }
            Err((_, e)) => {
                eprintln!("luneod: bluetooth agent not registered: {e}");
                if let Some(b) = app.core.bluetooth.as_mut() {
                    b.error = Some(format!("agent: {e}"));
                }
            }
        },
        Op::Default => {
            if let Err((_, e)) = res {
                eprintln!("luneod: bluetooth default agent: {e}");
            }
        }
        Op::Pair(addr) => {
            if let Some(b) = app.core.bluetooth.as_mut() {
                b.busy.remove(&addr);
            }
            let showing = app.ui.bt_prompt.as_ref().is_some_and(|p| matches!(p.ask, Ask::ShowPin(_) | Ask::ShowPasskey(..)));
            if showing {
                prompt_close(app);
            }
            match res {
                Ok(()) => {
                    // Trusted: reconnects without asking; then connect right away.
                    if let Some(b) = app.core.bluetooth.as_mut()
                        && let Some(d) = b.devices.iter().find(|d| d.address == addr).cloned()
                    {
                        if let Ok(m) = set_prop(&d.path, DEVICE, "Trusted", true) {
                            let _ = b.send(m, Op::Other("trust"));
                        }
                        if !d.connected
                            && let Ok(m) = method(&d.path, DEVICE, "Connect")
                            && b.send(m, Op::Connect(addr.clone())).is_ok()
                        {
                            b.busy.insert(addr.clone(), "connecting");
                        }
                    }
                }
                Err((name, e)) => {
                    let n = name_of(app, &addr);
                    let why = if name.ends_with("AuthenticationCanceled") || name.ends_with("AuthenticationRejected") { "cancelled".to_string() } else { e };
                    toast(app, &format!("Pairing with {n} failed"), &why, false);
                }
            }
            schedule_now(app);
        }
        Op::Connect(addr) | Op::Disconnect(addr) => {
            let connecting = app.core.bluetooth.as_mut().and_then(|b| b.busy.remove(&addr)) == Some("connecting");
            if let Err((_, e)) = res {
                let n = name_of(app, &addr);
                let what = if connecting { "connect" } else { "disconnect" };
                toast(app, &format!("Couldn't {what} {n}"), &e, false);
            }
            schedule_now(app);
        }
        Op::Power(on) => {
            if let Err((name, e)) = res {
                if on && (name.ends_with(".Blocked") || e.to_lowercase().contains("rfkill") || e.to_lowercase().contains("blocked")) {
                    // Soft-blocked: lift the block, BlueZ powers on by itself (AutoEnable) or on the retry.
                    match rfkill_unblock() {
                        Ok(()) => {
                            let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(600)), |_, _, app: &mut App| {
                                let _ = power(app, true);
                                TimeoutAction::Drop
                            });
                        }
                        Err(e2) => toast(app, "Bluetooth stays off", &format!("{e} ({e2})"), false),
                    }
                } else {
                    toast(app, &format!("Couldn't turn Bluetooth {}", if on { "on" } else { "off" }), &e, false);
                }
            }
            schedule_now(app);
        }
        Op::Other(what) => {
            if let Err((name, e)) = res
                && what != "stop-discovery"
                && !name.ends_with(".NotReady")
                // Another client (or our earlier search) is already discovering: fine.
                && !name.ends_with(".InProgress")
            {
                eprintln!("luneod: bluetooth {what}: {e}");
            }
            schedule_now(app);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// State re-reads

fn schedule(app: &mut App) {
    let Some(b) = &mut app.core.bluetooth else { return };
    if b.scheduled {
        return;
    }
    b.scheduled = true;
    let _ = app.handle().insert_source(Timer::from_duration(REREAD_DELAY), |_, _, app: &mut App| {
        if let Some(b) = app.core.bluetooth.as_mut() {
            b.scheduled = false;
        }
        reread(app);
        TimeoutAction::Drop
    });
}

fn schedule_now(app: &mut App) {
    schedule(app);
}

fn reread(app: &mut App) {
    let Some(b) = app.core.bluetooth.as_mut() else { return };
    if b.owner.is_none() {
        return;
    }
    let read = b.read();
    b.drain();
    match read {
        Ok((adapter, devices)) => {
            let old = std::mem::replace(&mut b.devices, devices);
            let old_powered = b.adapter.as_ref().is_some_and(|a| a.powered);
            b.adapter = adapter;
            // Discovery ends with power off.
            if old_powered && !b.adapter.as_ref().is_some_and(|a| a.powered) {
                b.discover_until = None;
            }
            if old != b.devices || !b.seen {
                let first = !b.seen;
                b.seen = true;
                changed(app, if first { Vec::new() } else { old });
            } else {
                changed_quiet(app);
            }
        }
        Err(e) => {
            b.error = Some(e);
        }
    }
    pump(app);
}

/// Something changed: toasts for (dis)connects and low batteries, then the UI.
fn changed(app: &mut App, old: Vec<Device>) {
    let mut toasts = Vec::new();
    if let Some(b) = app.core.bluetooth.as_mut() {
        for d in b.devices.iter().filter(|d| d.paired) {
            if let Some(o) = old.iter().find(|o| o.address == d.address)
                && o.connected != d.connected
            {
                let body = match (d.connected, d.battery) {
                    (true, Some(p)) => format!("Battery {p} %"),
                    _ => "Bluetooth".to_string(),
                };
                toasts.push((format!("{} {}", d.name, if d.connected { "connected" } else { "disconnected" }), body, false));
            }
            match d.battery {
                Some(p) if d.connected && p <= LOW && b.warned.get(&d.address).is_none_or(|w| p + 10 <= *w && p <= 10) => {
                    b.warned.insert(d.address.clone(), p);
                    toasts.push((format!("{}: {p} %", d.name), "Battery low".to_string(), true));
                }
                Some(p) if p > LOW + 5 => {
                    b.warned.remove(&d.address);
                }
                _ => {}
            }
        }
    }
    for (s, body, low) in toasts {
        toast(app, &s, &body, low);
    }
    changed_quiet(app);
}

/// UI refresh without toasts.
fn changed_quiet(app: &mut App) {
    crate::palette::bluetooth_changed(app);
    crate::frame::touch(app);
}

fn toast(app: &mut App, summary: &str, body: &str, critical: bool) {
    let req = crate::notify::Request {
        app: "Bluetooth".into(),
        summary: summary.into(),
        body: crate::notify::markup::escape(body),
        icon: "bluetooth".into(),
        level: if critical { crate::notify::Level::Critical } else { crate::notify::Level::Normal },
        tag: Some(format!("luneo-bt-{summary}")),
        timeout: if critical { -1 } else { 4000 },
        ..Default::default()
    };
    crate::notify::notify(app, req);
}

// ---------------------------------------------------------------------------------------------
// Commands (actions)

fn bt(app: &mut App) -> Result<&mut Bluetooth, String> {
    let b = app.core.bluetooth.as_mut().ok_or("Bluetooth is not available (no system bus)")?;
    if b.owner.is_none() {
        return Err("bluetoothd is not running".into());
    }
    if b.adapter.is_none() {
        return Err("no Bluetooth adapter".into());
    }
    Ok(b)
}

pub fn powered(app: &App) -> Option<bool> {
    app.core.bluetooth.as_ref().and_then(|b| b.adapter.as_ref()).map(|a| a.powered)
}

pub fn power(app: &mut App, on: bool) -> Result<(), String> {
    if on && rfkill_soft_blocked() {
        rfkill_unblock()?;
    }
    let b = bt(app)?;
    let path = b.adapter.as_ref().map(|a| a.path.clone()).unwrap_or_default();
    b.send(set_prop(&path, ADAPTER, "Powered", on)?, Op::Power(on))?;
    if !on {
        b.discover_until = None;
    }
    Ok(())
}

pub fn find(app: &App, q: &str) -> Result<Device, String> {
    let b = app.core.bluetooth.as_ref().ok_or("Bluetooth is not available")?;
    b.device(q)
}

pub fn connect(app: &mut App, d: &Device) -> Result<(), String> {
    let b = bt(app)?;
    if !b.adapter.as_ref().is_some_and(|a| a.powered) {
        return Err("Bluetooth is off".into());
    }
    eprintln!("luneod: bluetooth connecting {} ({})", d.name, d.address);
    b.send(method(&d.path, DEVICE, "Connect")?, Op::Connect(d.address.clone()))?;
    b.busy.insert(d.address.clone(), "connecting");
    changed_quiet(app);
    Ok(())
}

pub fn disconnect(app: &mut App, d: &Device) -> Result<(), String> {
    let b = bt(app)?;
    b.send(method(&d.path, DEVICE, "Disconnect")?, Op::Disconnect(d.address.clone()))?;
    b.busy.insert(d.address.clone(), "disconnecting");
    changed_quiet(app);
    Ok(())
}

pub fn pair(app: &mut App, d: &Device) -> Result<(), String> {
    let b = bt(app)?;
    if !b.adapter.as_ref().is_some_and(|a| a.powered) {
        return Err("Bluetooth is off".into());
    }
    if !b.agent {
        return Err(b.error.clone().unwrap_or_else(|| "luneo's pairing agent is not registered".into()));
    }
    eprintln!("luneod: bluetooth pairing {} ({}, {})", d.name, d.address, d.icon);
    b.send(method(&d.path, DEVICE, "Pair")?, Op::Pair(d.address.clone()))?;
    b.busy.insert(d.address.clone(), "pairing");
    changed_quiet(app);
    Ok(())
}

pub fn trust(app: &mut App, d: &Device, on: bool) -> Result<(), String> {
    let b = bt(app)?;
    b.send(set_prop(&d.path, DEVICE, "Trusted", on)?, Op::Other("trust"))
}

pub fn forget(app: &mut App, d: &Device) -> Result<(), String> {
    let b = bt(app)?;
    let ad = b.adapter.as_ref().map(|a| a.path.clone()).unwrap_or_default();
    b.send(method(&ad, ADAPTER, "RemoveDevice")?.append1(Path::from(d.path.clone())), Op::Other("forget"))
}

/// Starts discovery (for [`DISCOVER_FOR`]; `tied`: only while the Bluetooth mode stays open)
/// or stops it.
pub fn discover(app: &mut App, on: bool, tied: bool) {
    let Ok(b) = bt(app) else { return };
    let path = b.adapter.as_ref().map(|a| a.path.clone()).unwrap_or_default();
    let powered = b.adapter.as_ref().is_some_and(|a| a.powered);
    if on {
        if !powered {
            return;
        }
        let was = b.discover_until.is_some();
        b.discover_until = Some(Instant::now() + DISCOVER_FOR);
        b.discover_tied = tied && (!was || b.discover_tied);
        if !was && let Ok(m) = method(&path, ADAPTER, "StartDiscovery") {
            let _ = b.send(m, Op::Other("discovery"));
        }
        if b.discover_timer.is_none() {
            let tok = app
                .handle()
                .insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, app: &mut App| {
                    let tied = app.core.bluetooth.as_ref().is_some_and(|b| b.discover_tied);
                    let open = !tied || app.ui.pal.open.as_ref().is_some_and(|p| p.mode == crate::palette::Mode::Bluetooth);
                    let over = app.core.bluetooth.as_ref().and_then(|b| b.discover_until).is_none_or(|u| Instant::now() >= u);
                    if !open || over {
                        if let Some(b) = app.core.bluetooth.as_mut() {
                            b.discover_timer = None;
                        }
                        discover(app, false, true);
                        return TimeoutAction::Drop;
                    }
                    TimeoutAction::ToDuration(Duration::from_secs(1))
                })
                .ok();
            if let Some(b) = app.core.bluetooth.as_mut() {
                b.discover_timer = tok;
            }
        }
    } else {
        let was = b.discover_until.take().is_some();
        if let Some(t) = b.discover_timer.take() {
            app.handle().remove(t);
        }
        if was && let Some(b) = app.core.bluetooth.as_mut() && let Ok(m) = method(&path, ADAPTER, "StopDiscovery") {
            let _ = b.send(m, Op::Other("stop-discovery"));
        }
    }
    changed_quiet(app);
}

/// Introspection.
pub fn state(app: &App) -> Json {
    let Some(b) = &app.core.bluetooth else { return json!({ "available": false }) };
    json!({
        "available": b.owner.is_some(),
        "adapter": b.adapter,
        "agent": b.agent,
        "discovering": b.discover_left().map(|d| d.as_secs()),
        "busy": b.busy,
        "rfkill_soft_blocked": rfkill_soft_blocked(),
        "error": b.error,
        "devices": b.devices,
        "prompt": app.ui.bt_prompt.as_ref().map(|p| json!({ "device": p.device, "ask": format!("{:?}", p.ask) })),
    })
}

// ---------------------------------------------------------------------------------------------
// rfkill

fn rfkill_soft_blocked() -> bool {
    let Ok(rd) = std::fs::read_dir("/sys/class/rfkill") else { return false };
    rd.flatten().any(|e| {
        let p = e.path();
        std::fs::read_to_string(p.join("type")).is_ok_and(|t| t.trim() == "bluetooth")
            && std::fs::read_to_string(p.join("soft")).is_ok_and(|s| s.trim() == "1")
    })
}

/// Lifts the soft block of every Bluetooth radio (/dev/rfkill is the user's via uaccess).
fn rfkill_unblock() -> Result<(), String> {
    crate::guest_gate("bluetooth.rfkill")?;
    use std::io::Write;
    // struct rfkill_event { u32 idx; u8 type; u8 op; u8 soft; u8 hard; }: CHANGE_ALL (3) for
    // BLUETOOTH (2), soft = 0.
    let ev: [u8; 8] = [0, 0, 0, 0, 2, 3, 0, 0];
    let mut f = std::fs::OpenOptions::new().write(true).open("/dev/rfkill").map_err(|e| format!("/dev/rfkill: {e}"))?;
    f.write_all(&ev).map_err(|e| format!("/dev/rfkill: {e}"))
}

// ---------------------------------------------------------------------------------------------
// Pairing agent

fn agent_call(app: &mut App, m: Message) {
    let Some(b) = app.core.bluetooth.as_ref() else { return };
    let member = m.member().map(|s| s.to_string()).unwrap_or_default();
    let iface = m.interface().map(|s| s.to_string());
    if iface.as_deref() == Some("org.freedesktop.DBus.Introspectable") && member == "Introspect" {
        b.reply(m.method_return().append1(INTROSPECT));
        return;
    }
    if iface.as_deref() == Some("org.freedesktop.DBus.Peer") && member == "Ping" {
        b.reply(m.method_return());
        return;
    }
    if m.path().as_deref() != Some(AGENT_PATH) {
        b.reply(error(&m, "org.freedesktop.DBus.Error.UnknownObject", "no such object"));
        return;
    }
    if b.owner.is_none() || m.sender().map(|s| s.to_string()) != b.owner {
        b.reply(error(&m, "org.freedesktop.DBus.Error.AccessDenied", "only bluetoothd may call this agent"));
        return;
    }
    if iface.as_deref().is_some_and(|i| i != AGENT_IFACE) {
        b.reply(error(&m, "org.freedesktop.DBus.Error.UnknownMethod", "unknown interface"));
        return;
    }
    let dev_of = |app: &App, p: &Path| -> (String, String) {
        let path = p.to_string();
        let name = app.core.bluetooth.as_ref().and_then(|b| b.devices.iter().find(|d| d.path == path)).map(|d| d.name.clone());
        let name = name.unwrap_or_else(|| path.rsplit('/').next().unwrap_or("").trim_start_matches("dev_").replace('_', ":"));
        (name, path)
    };
    let ask = |app: &mut App, m: Message, p: Path, ask: Ask, answer_now: bool| {
        let (device, device_path) = dev_of(app, &p);
        let call = if answer_now {
            if let Some(b) = app.core.bluetooth.as_ref() {
                b.reply(m.method_return());
            }
            None
        } else {
            Some(m)
        };
        prompt_open(app, Prompt { call, ask, device, device_path, input: String::new() });
    };
    eprintln!("luneod: bluetooth agent: {member}");
    match member.as_str() {
        "Release" => {
            b.reply(m.method_return());
            if let Some(b) = app.core.bluetooth.as_mut() {
                b.agent = false;
            }
        }
        "Cancel" => {
            b.reply(m.method_return());
            // BlueZ gave up on the request: the pending call is void.
            if let Some(p) = app.ui.bt_prompt.as_mut() {
                p.call = None;
            }
            prompt_close(app);
        }
        "RequestPinCode" => match m.read1::<Path>().map(|p| p.into_static()) {
            Ok(p) => ask(app, m, p, Ask::Pin, false),
            Err(e) => b.reply(error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string())),
        },
        "RequestPasskey" => match m.read1::<Path>().map(|p| p.into_static()) {
            Ok(p) => ask(app, m, p, Ask::Passkey, false),
            Err(e) => b.reply(error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string())),
        },
        "DisplayPinCode" => match m.read2::<Path, String>().map(|(p, x)| (p.into_static(), x)) {
            Ok((p, pin)) => ask(app, m, p, Ask::ShowPin(pin), true),
            Err(e) => b.reply(error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string())),
        },
        "DisplayPasskey" => match m.read3::<Path, u32, u16>().map(|(p, k, n)| (p.into_static(), k, n)) {
            Ok((p, key, entered)) => {
                // Repeated while the user types on the device: update the shown dialog.
                if let Some(pr) = app.ui.bt_prompt.as_mut()
                    && pr.device_path == p.to_string()
                    && matches!(pr.ask, Ask::ShowPasskey(..))
                {
                    pr.ask = Ask::ShowPasskey(key, entered);
                    if let Some(b) = app.core.bluetooth.as_ref() {
                        b.reply(m.method_return());
                    }
                    prompt_place(app);
                } else {
                    ask(app, m, p, Ask::ShowPasskey(key, entered), true);
                }
            }
            Err(e) => b.reply(error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string())),
        },
        "RequestConfirmation" => match m.read2::<Path, u32>().map(|(p, k)| (p.into_static(), k)) {
            Ok((p, key)) => ask(app, m, p, Ask::Confirm(key), false),
            Err(e) => b.reply(error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string())),
        },
        "RequestAuthorization" => match m.read1::<Path>().map(|p| p.into_static()) {
            Ok(p) => ask(app, m, p, Ask::Authorize, false),
            Err(e) => b.reply(error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string())),
        },
        "AuthorizeService" => {
            // Only paired devices get services without asking (BlueZ asks only for untrusted ones).
            let ok = m.read2::<Path, String>().ok().is_some_and(|(p, _)| {
                let path = p.to_string();
                app.core.bluetooth.as_ref().is_some_and(|b| b.devices.iter().any(|d| d.path == path && d.paired))
            });
            let Some(b) = app.core.bluetooth.as_ref() else { return };
            if ok {
                b.reply(m.method_return());
            } else {
                b.reply(error(&m, "org.bluez.Error.Rejected", "service not authorised"));
            }
        }
        _ => b.reply(error(&m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("unknown method {member}"))),
    }
}

// ---------------------------------------------------------------------------------------------
// Pairing dialog

pub fn prompt_active(app: &App) -> bool {
    app.ui.bt_prompt.is_some()
}

fn prompt_open(app: &mut App, p: Prompt) {
    // A new request replaces an old one (BlueZ handles one pairing at a time).
    if let Some(old) = app.ui.bt_prompt.take()
        && let (Some(call), Some(b)) = (old.call, app.core.bluetooth.as_ref())
    {
        b.reply(error(&call, "org.bluez.Error.Canceled", "replaced by a newer request"));
    }
    app.ui.bt_prompt = Some(p);
    prompt_place(app);
}

/// Answers the agent call (`yes`: accept / send the typed code) and closes the dialog.
fn prompt_answer(app: &mut App, yes: bool) {
    let Some(p) = app.ui.bt_prompt.take() else { return };
    if let Some(call) = &p.call
        && let Some(b) = app.core.bluetooth.as_ref()
    {
        let reply = match (&p.ask, yes) {
            (_, false) => error(call, "org.bluez.Error.Rejected", "rejected by the user"),
            (Ask::Pin, true) => call.method_return().append1(p.input.clone()),
            (Ask::Passkey, true) => call.method_return().append1(p.input.parse::<u32>().unwrap_or(0)),
            _ => call.method_return(),
        };
        b.reply(reply);
    }
    // Esc on a shown code: stop the pairing.
    if !yes
        && p.call.is_none()
        && let Some(b) = app.core.bluetooth.as_mut()
        && let Ok(m) = method(&p.device_path, DEVICE, "CancelPairing")
    {
        let _ = b.send(m, Op::Other("cancel-pairing"));
    }
    unmap_prompt(app);
}

fn prompt_close(app: &mut App) {
    if let Some(p) = app.ui.bt_prompt.take()
        && let (Some(call), Some(b)) = (p.call, app.core.bluetooth.as_ref())
    {
        b.reply(error(&call, "org.bluez.Error.Canceled", "dialog closed"));
    }
    unmap_prompt(app);
}

fn unmap_prompt(app: &mut App) {
    for r in app.roles() {
        if matches!(r, Role::BtPrompt(_)) {
            app.unmap(&r);
        }
    }
}

/// Places (and draws) the dialog on the focused output, which gives it the keyboard.
fn prompt_place(app: &mut App) {
    if app.ui.bt_prompt.is_none() || !app.ready() {
        return;
    }
    let out = crate::wmc::active_output(app).or_else(|| app.user_output_names().into_iter().next());
    let Some(out) = out else { return };
    for r in app.roles() {
        if let Role::BtPrompt(o) = &r
            && *o != out
        {
            app.unmap(&r);
        }
    }
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::empty(),
        size: (DIALOG_W as u32, DIALOG_H as u32),
        margin: [0; 4],
        keyboard: KeyboardInteractivity::Exclusive,
        input: true,
        namespace: "luneo-bluetooth",
        output: Some(out.clone()),
        tiny: false,
    };
    let role = Role::BtPrompt(out);
    app.place(role.clone(), spec);
    if app.is_mapped(&role) {
        draw_prompt(app, &role);
    }
}

fn spaced(code: &str) -> String {
    if code.len() == 6 { format!("{} {}", &code[..3], &code[3..]) } else { code.to_string() }
}

pub fn draw_prompt(app: &mut App, role: &Role) {
    let Some(p) = app.ui.bt_prompt.as_ref() else { return };
    let (ask, device, input) = (p.ask.clone(), p.device.clone(), p.input.clone());
    let t = app.theme;
    app.present(role, move |_, c, w, h| {
        let f = |size: f32, strong: bool| Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } };
        let nf = Font { family: t.font_num, size: 30.0, weight: 400 };
        let r = t.radius.min(10.0);
        c.rrect(0.0, 0.0, w, h, r, t.surface);
        c.border(0.0, 0.0, w, h, r, t.border.max(1.0), t.accent);
        let p = 20.0;
        let (title, text, yes, no) = match &ask {
            Ask::Confirm(_) => (format!("Pair with {device}?"), "Check that the device shows the same code.", "Pair · enter", "Cancel · esc"),
            Ask::Authorize => (format!("Pair with {device}?"), "The device wants to pair with this computer.", "Pair · enter", "Cancel · esc"),
            Ask::Pin => (format!("Pair with {device}"), "The device asks for a PIN (often 0000, see its manual).", "Pair · enter", "Cancel · esc"),
            Ask::Passkey => (format!("Pair with {device}"), "Type the 6-digit code the device shows.", "Pair · enter", "Cancel · esc"),
            Ask::ShowPin(_) | Ask::ShowPasskey(..) => (format!("Pair with {device}"), "Type this code on the device, then press its Enter.", "", "Cancel · esc"),
        };
        c.text(p, 28.0, &title, f(t.fs_large.min(16.0), true), t.text);
        c.text(p, 54.0, text, f(t.fs_body, false), t.muted);
        let cy = 98.0;
        match &ask {
            Ask::Confirm(k) | Ask::ShowPasskey(k, _) => {
                let s = spaced(&format!("{k:06}"));
                let sw = c.measure(&s, nf);
                c.text((w - sw) / 2.0, cy, &s, nf, t.text);
                if let Ask::ShowPasskey(_, n) = ask {
                    let typed = format!("{n} of 6 typed");
                    let tf = f(t.fs_small, false);
                    let tw = c.measure(&typed, tf);
                    c.text((w - tw) / 2.0, cy + 26.0, &typed, tf, t.faint);
                }
            }
            Ask::ShowPin(pin) => {
                let sw = c.measure(pin, nf);
                c.text((w - sw) / 2.0, cy, pin, nf, t.text);
            }
            Ask::Pin | Ask::Passkey => {
                let bf = Font { family: t.font_num, size: 18.0, weight: 400 };
                c.border(p, cy - 17.0, w - 2.0 * p, 34.0, 0.0, 1.0, t.line_strong);
                let tw = c.text(p + 10.0, cy, &input, bf, t.text);
                c.rect(p + 12.0 + tw, cy - 10.0, 2.0, 20.0, t.accent);
            }
            Ask::Authorize => {}
        }
        let mut hits = Hits::default();
        let bf = f(t.fs_small, false);
        let by = h - 26.0;
        let mut x = w - p;
        if !yes.is_empty() {
            let yw = c.measure(yes, bf) + 24.0;
            x -= yw;
            c.border(x, by - 12.0, yw, 24.0, 0.0, 1.0, t.accent);
            c.text(x + 12.0, by, yes, bf, t.text);
            hits.push(x, by - 14.0, yw, 28.0, Hit::PairYes);
            x -= 10.0;
        }
        let nw = c.measure(no, bf) + 24.0;
        x -= nw;
        c.border(x, by - 12.0, nw, 24.0, 0.0, 1.0, t.line_strong);
        c.text(x + 12.0, by, no, bf, t.muted);
        hits.push(x, by - 14.0, nw, 28.0, Hit::PairNo);
        hits
    });
}

fn input_ok(p: &Prompt) -> bool {
    match p.ask {
        Ask::Pin => !p.input.is_empty(),
        Ask::Passkey => p.input.len() == 6,
        _ => true,
    }
}

/// Keys while the dialog is up: Enter answers yes, Esc no; digits/text into the code field.
pub fn prompt_key(app: &mut App, k: &KeyIn) -> bool {
    let Some(p) = app.ui.bt_prompt.as_mut() else { return false };
    match k.sym {
        Keysym::Return | Keysym::KP_Enter => {
            if matches!(p.ask, Ask::ShowPin(_) | Ask::ShowPasskey(..)) {
                return true;
            }
            if input_ok(p) {
                prompt_answer(app, true);
            }
            return true;
        }
        Keysym::Escape => {
            prompt_answer(app, false);
            return true;
        }
        Keysym::BackSpace => {
            p.input.pop();
        }
        _ => {
            let Some(text) = k.text.as_deref() else { return true };
            match p.ask {
                Ask::Pin if p.input.len() < 16 => p.input.extend(text.chars().filter(|c| !c.is_control())),
                Ask::Passkey => p.input.extend(text.chars().filter(char::is_ascii_digit).take(6 - p.input.len().min(6))),
                _ => return true,
            }
        }
    }
    prompt_place(app);
    true
}

pub fn prompt_click(app: &mut App, role: &Role, x: f32, y: f32) {
    match app.hits(role).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::PairYes) => {
            if app.ui.bt_prompt.as_ref().is_some_and(input_ok) {
                prompt_answer(app, true);
            }
        }
        Some(Hit::PairNo) => prompt_answer(app, false),
        _ => {}
    }
}

/// Outputs changed: move an open dialog.
pub fn outputs_changed(app: &mut App) {
    if prompt_active(app) {
        prompt_place(app);
    }
}
