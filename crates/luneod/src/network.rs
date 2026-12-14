//! Network (M11c): Wi-Fi, wired and VPN connections through NetworkManager.
//!
//! One libdbus connection in calloop (like crate::bluetooth), but quiet by default: it listens
//! to NetworkManager's signals only while the panel's network mode is open or a connection is
//! being activated. The tile and the status line keep using crate::sysbus. A read is one
//! `GetManagedObjects` plus `GetSettings` per saved connection.
//!
//! Calls that take long (activate, add-and-activate, deactivate, delete, scan) are sent
//! without blocking; replies are matched by serial. Activations are followed through the
//! active connection's `StateChanged`: a failure shows a toast, and a connection luneo created
//! for a new network is deleted again (so a wrong password is asked again, not stored).
//!
//! Passwords are only typed in the panel (never through actions, so they reach neither the
//! journal nor an AI); NetworkManager stores them in its system connection file like nmcli.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::rc::Rc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use dbus::arg::{PropMap, RefArg, Variant, prop_cast};
use dbus::blocking::LocalConnection;
use dbus::channel::MatchingReceiver;
use dbus::message::MatchRule;
use dbus::{Message, MessageType, Path};
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::app::App;

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const DEV: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const AP: &str = "org.freedesktop.NetworkManager.AccessPoint";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const CONN: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const TIMEOUT: Duration = Duration::from_millis(1500);
const REREAD_DELAY: Duration = Duration::from_millis(250);
/// Rescan interval while the network mode is open.
const SCAN_EVERY: Duration = Duration::from_secs(20);

const DEV_TYPE_ETHERNET: u32 = 1;
const DEV_TYPE_WIFI: u32 = 2;
/// NM_ACTIVE_CONNECTION_STATE_*
const AC_ACTIVATED: u32 = 2;
const AC_DEACTIVATED: u32 = 4;
/// NM_802_11_AP_SEC_* bits of WpaFlags / RsnFlags.
const SEC_PSK: u32 = 0x100;
const SEC_8021X: u32 = 0x200;
const SEC_SAE: u32 = 0x400;
const SEC_OWE: u32 = 0x800;
/// NM_802_11_AP_FLAGS_PRIVACY (WEP or better).
const AP_PRIVACY: u32 = 0x1;

/// A Wi-Fi network in range (access points of one SSID merged; the strongest counts).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Wifi {
    pub ssid: String,
    pub strength: u8,
    /// "open", "wpa", "sae", "owe", "enterprise", "wep".
    pub security: &'static str,
    /// MHz of the strongest access point.
    pub freq: u32,
    #[serde(skip)]
    pub ap: String,
}

impl Wifi {
    pub fn secured(&self) -> bool {
        !matches!(self.security, "open" | "owe")
    }
}

/// A saved connection.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Saved {
    pub id: String,
    pub uuid: String,
    /// "wifi", "ethernet", "vpn", "wireguard" or NetworkManager's type name.
    pub kind: String,
    pub ssid: Option<String>,
    pub autoconnect: bool,
    #[serde(skip)]
    pub path: String,
}

/// An active (or activating) connection.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Active {
    pub id: String,
    pub uuid: String,
    pub kind: String,
    /// 1 activating, 2 activated, 3 deactivating.
    pub state: u32,
    #[serde(skip)]
    pub path: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
pub struct Radio {
    /// Wi-Fi interface name (None: no Wi-Fi device).
    pub iface: Option<String>,
    pub enabled: bool,
    /// The hardware switch allows Wi-Fi.
    pub hw_enabled: bool,
    #[serde(skip)]
    pub device: String,
    #[serde(skip)]
    pub wired_device: Option<String>,
    /// Wired interface name (eth0) and NetworkManager's device state (NM_DEVICE_STATE_*: 20
    /// no cable, 30 disconnected, 40–90 activating, 70 waiting for an address, 100 up, 120 failed).
    pub wired_iface: Option<String>,
    pub wired_state: u32,
}

#[derive(Clone, Debug)]
enum Op {
    /// Activation of a saved connection: (uuid, name).
    Activate(String, String),
    /// A new connection for a network in range: (ssid).
    AddActivate(String),
    Deactivate(String),
    Delete(String),
    Other(&'static str),
}

/// An activation being followed: active connection path → what it is.
#[derive(Clone, Debug)]
struct Following {
    name: String,
    /// Settings path of a connection luneo just created (deleted again when it fails).
    created: Option<String>,
}

pub struct Network {
    conn: LocalConnection,
    inbox: Rc<RefCell<Vec<Message>>>,
    pub radio: Radio,
    pub wifis: Vec<Wifi>,
    pub saved: Vec<Saved>,
    pub active: Vec<Active>,
    /// Connection uuid or SSID → "connecting", "disconnecting".
    pub busy: BTreeMap<String, &'static str>,
    pending: HashMap<u32, Op>,
    following: HashMap<String, Following>,
    /// Listening to NetworkManager (mode open or an activation followed).
    matching: bool,
    mode_open: bool,
    scheduled: bool,
    scan_timer: Option<RegistrationToken>,
    pub error: Option<String>,
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection, which lives in `App` as long as the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

type Objects = HashMap<Path<'static>, HashMap<String, PropMap>>;
type Settings = HashMap<String, PropMap>;
/// Settings to send: setting name → property → value.
type NewSettings = HashMap<&'static str, HashMap<&'static str, Variant<Box<dyn RefArg>>>>;

const MATCH: &str = "type='signal',sender='org.freedesktop.NetworkManager'";

fn kind_of(nm_type: &str) -> String {
    match nm_type {
        "802-11-wireless" => "wifi".into(),
        "802-3-ethernet" => "ethernet".into(),
        other => other.into(),
    }
}

fn security(flags: u32, wpa: u32, rsn: u32) -> &'static str {
    let both = wpa | rsn;
    if both & SEC_8021X != 0 {
        "enterprise"
    } else if both & SEC_PSK != 0 {
        "wpa"
    } else if both & SEC_SAE != 0 {
        "sae"
    } else if both & SEC_OWE != 0 {
        "owe"
    } else if flags & AP_PRIVACY != 0 {
        "wep"
    } else {
        "open"
    }
}

impl Network {
    fn read(&mut self) -> Result<(), String> {
        let p = self.conn.with_proxy(NM, "/org/freedesktop", TIMEOUT);
        let (objs,): (Objects,) = p.method_call("org.freedesktop.DBus.ObjectManager", "GetManagedObjects", ()).map_err(|e| e.to_string())?;
        let mut radio = Radio::default();
        if let Some(nm) = objs.get(&Path::from(NM_PATH)).and_then(|i| i.get(NM)) {
            radio.enabled = prop_cast::<bool>(nm, "WirelessEnabled").copied().unwrap_or(false);
            radio.hw_enabled = prop_cast::<bool>(nm, "WirelessHardwareEnabled").copied().unwrap_or(true);
        }
        let mut aps_of_wifi: Vec<String> = Vec::new();
        let mut devs: Vec<(&Path, &PropMap, Option<&PropMap>)> =
            objs.iter().filter_map(|(path, ifs)| Some((path, ifs.get(DEV)?, ifs.get(WIRELESS)))).collect();
        devs.sort_by(|a, b| a.0.cmp(b.0));
        for (path, d, w) in devs {
            let ty = prop_cast::<u32>(d, "DeviceType").copied().unwrap_or(0);
            let managed = prop_cast::<bool>(d, "Managed").copied().unwrap_or(true);
            if !managed {
                continue;
            }
            if ty == DEV_TYPE_WIFI && radio.iface.is_none() {
                radio.iface = prop_cast::<String>(d, "Interface").cloned();
                radio.device = path.to_string();
                if let Some(w) = w
                    && let Some(list) = w.get("AccessPoints").and_then(|v| v.0.as_iter())
                {
                    aps_of_wifi = list.filter_map(|p| p.as_str().map(str::to_string)).collect();
                }
            } else if ty == DEV_TYPE_ETHERNET && radio.wired_device.is_none() && !hide_wired() {
                radio.wired_device = Some(path.to_string());
                radio.wired_iface = prop_cast::<String>(d, "Interface").cloned();
                radio.wired_state = prop_cast::<u32>(d, "State").copied().unwrap_or(0);
            }
        }
        let mut by_ssid: HashMap<String, Wifi> = HashMap::new();
        for ap in &aps_of_wifi {
            let Some(a) = objs.get(&Path::from(ap.as_str())).and_then(|i| i.get(AP)) else { continue };
            let Some(raw) = a.get("Ssid").and_then(|v| dbus::arg::cast::<Vec<u8>>(&v.0.box_clone()).cloned()) else { continue };
            let ssid = String::from_utf8_lossy(&raw).trim_matches('\0').to_string();
            if ssid.is_empty() {
                continue; // hidden network
            }
            let u = |k: &str| prop_cast::<u32>(a, k).copied().unwrap_or(0);
            let w = Wifi {
                strength: prop_cast::<u8>(a, "Strength").copied().unwrap_or(0),
                security: security(u("Flags"), u("WpaFlags"), u("RsnFlags")),
                freq: u("Frequency"),
                ap: ap.clone(),
                ssid: ssid.clone(),
            };
            match by_ssid.get(&ssid) {
                Some(old) if old.strength >= w.strength => {}
                _ => {
                    by_ssid.insert(ssid, w);
                }
            }
        }
        let mut wifis: Vec<Wifi> = by_ssid.into_values().collect();
        wifis.sort_by(|a, b| (b.strength, &a.ssid).cmp(&(a.strength, &b.ssid)));

        let mut active: Vec<Active> = objs
            .iter()
            .filter_map(|(path, ifs)| {
                let a = ifs.get(ACTIVE)?;
                Some(Active {
                    id: prop_cast::<String>(a, "Id").cloned().unwrap_or_default(),
                    uuid: prop_cast::<String>(a, "Uuid").cloned().unwrap_or_default(),
                    kind: kind_of(prop_cast::<String>(a, "Type").map(String::as_str).unwrap_or("")),
                    state: prop_cast::<u32>(a, "State").copied().unwrap_or(0),
                    path: path.to_string(),
                })
            })
            .filter(|a| a.kind != "loopback")
            .collect();
        active.sort_by(|a, b| a.id.cmp(&b.id));

        let mut saved = Vec::new();
        let mut paths: Vec<&Path> = objs.iter().filter(|(_, ifs)| ifs.contains_key(CONN)).map(|(p, _)| p).collect();
        paths.sort();
        for path in paths {
            let p = self.conn.with_proxy(NM, path.clone(), TIMEOUT);
            let Ok((s,)): Result<(Settings,), _> = p.method_call(CONN, "GetSettings", ()) else { continue };
            let Some(c) = s.get("connection") else { continue };
            let ty = prop_cast::<String>(c, "type").cloned().unwrap_or_default();
            if ty == "loopback" || ty == "bridge" || ty == "tun" {
                continue;
            }
            let ssid = s
                .get("802-11-wireless")
                .and_then(|w| w.get("ssid"))
                .and_then(|v| dbus::arg::cast::<Vec<u8>>(&v.0.box_clone()).cloned())
                .map(|b| String::from_utf8_lossy(&b).to_string());
            saved.push(Saved {
                id: prop_cast::<String>(c, "id").cloned().unwrap_or_default(),
                uuid: prop_cast::<String>(c, "uuid").cloned().unwrap_or_default(),
                kind: kind_of(&ty),
                ssid,
                autoconnect: prop_cast::<bool>(c, "autoconnect").copied().unwrap_or(true),
                path: path.to_string(),
            });
        }
        self.radio = radio;
        self.wifis = wifis;
        if hide_wired() {
            active.retain(|a| a.kind != "ethernet");
        }
        self.active = active;
        self.saved = saved;
        self.error = None;
        Ok(())
    }

    fn drain(&self) {
        while let Ok(true) = self.conn.process(Duration::ZERO) {}
    }

    fn send(&mut self, m: Message, op: Op) -> Result<(), String> {
        crate::guest_gate("network.nm")?;
        let serial = self.conn.channel().send(m).map_err(|_| "system bus: send failed".to_string())?;
        self.conn.channel().flush();
        self.pending.insert(serial, op);
        Ok(())
    }

    pub fn active_of(&self, uuid: &str) -> Option<&Active> {
        self.active.iter().find(|a| a.uuid == uuid)
    }

    /// The saved Wi-Fi connection for `ssid`, if any.
    pub fn saved_wifi(&self, ssid: &str) -> Option<&Saved> {
        self.saved.iter().find(|s| s.ssid.as_deref() == Some(ssid))
    }
}

/// What a name given to an action means.
#[derive(Clone, Debug)]
pub enum Target {
    Saved(Saved),
    /// A network in range without a saved connection.
    New(Wifi),
}

impl Target {
    pub fn name(&self) -> &str {
        match self {
            Target::Saved(s) => &s.id,
            Target::New(w) => &w.ssid,
        }
    }
}

fn method(path: &str, iface: &str, member: &str) -> Result<Message, String> {
    Message::new_method_call(NM, path, iface, member)
}

/// Connects to the system bus (none: no network control in luneo).
pub fn start(app: &mut App) {
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::System) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            eprintln!("luneod: system bus: {e}; no network control");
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
    let fd = conn.channel().watch().fd;
    app.core.network = Some(Network {
        conn,
        inbox,
        radio: Radio::default(),
        wifis: Vec::new(),
        saved: Vec::new(),
        active: Vec::new(),
        busy: BTreeMap::new(),
        pending: HashMap::new(),
        following: HashMap::new(),
        matching: false,
        mode_open: false,
        scheduled: false,
        scan_timer: None,
        error: None,
    });
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(n) = &app.core.network else { return Ok(PostAction::Remove) };
        if n.conn.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: system bus connection lost; no network control");
            app.core.network = None;
            return Ok(PostAction::Remove);
        }
        pump(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: network source: {e}");
        app.core.network = None;
        return;
    }
    // Devices and the Wi-Fi switch for the tile; later only on demand (see `radio_changed`).
    if let Err(e) = refresh(app) {
        eprintln!("luneod: NetworkManager: {e}");
    }
}

/// NetworkManager's own properties changed (crate::sysbus listens to them anyway): re-read
/// the Wi-Fi switch for the tile. The full state is read when the mode opens.
pub fn radio_changed(app: &mut App) {
    let Some(n) = app.core.network.as_mut() else { return };
    if n.matching {
        return; // the mode's own listening covers it
    }
    let p = n.conn.with_proxy(NM, NM_PATH, TIMEOUT);
    let get = |prop: &str| p.method_call::<(Variant<bool>,), _, _, _>(PROPS, "Get", (NM, prop)).ok().map(|(v,)| v.0);
    let (en, hw) = (get("WirelessEnabled"), get("WirelessHardwareEnabled"));
    if let Some(en) = en {
        n.radio.enabled = en;
    }
    if let Some(hw) = hw {
        n.radio.hw_enabled = hw;
    }
    n.drain();
}

/// Reads NetworkManager's state now (actions, opening the mode).
pub fn refresh(app: &mut App) -> Result<(), String> {
    let n = app.core.network.as_mut().ok_or("no system bus")?;
    let r = n.read();
    if let Err(e) = &r {
        n.error = Some(e.clone());
    }
    n.drain();
    pump(app);
    r
}

/// Listen to NetworkManager while the mode is open or activations are followed.
fn update_matching(app: &mut App) {
    let Some(n) = app.core.network.as_mut() else { return };
    let want = n.mode_open || !n.following.is_empty() || !n.pending.is_empty();
    if want == n.matching {
        return;
    }
    let r = if want { n.conn.add_match_no_cb(MATCH) } else { n.conn.remove_match_no_cb(MATCH) };
    match r {
        Ok(()) => n.matching = want,
        Err(e) => eprintln!("luneod: network dbus match: {e}"),
    }
}

/// The network mode opened (`true`) or closed: read, scan now and every [`SCAN_EVERY`].
pub fn mode(app: &mut App, open: bool) {
    let Some(n) = app.core.network.as_mut() else { return };
    if n.mode_open == open {
        return;
    }
    n.mode_open = open;
    if let Some(t) = n.scan_timer.take() {
        app.handle().remove(t);
    }
    update_matching(app);
    if !open {
        return;
    }
    crate::tailscale::refresh(app);
    let _ = refresh(app);
    scan(app);
    let t = app
        .handle()
        .insert_source(Timer::from_duration(SCAN_EVERY), |_, _, app: &mut App| {
            if app.core.network.as_ref().is_some_and(|n| n.mode_open) {
                scan(app);
                TimeoutAction::ToDuration(SCAN_EVERY)
            } else {
                TimeoutAction::Drop
            }
        })
        .ok();
    if let Some(n) = app.core.network.as_mut() {
        n.scan_timer = t;
    }
}

/// Asks the Wi-Fi device for a scan (NetworkManager refuses ones too close together).
pub fn scan(app: &mut App) {
    let Some(n) = app.core.network.as_mut() else { return };
    if n.radio.device.is_empty() || !n.radio.enabled {
        return;
    }
    let opts: PropMap = HashMap::new();
    if let Ok(m) = method(&n.radio.device, WIRELESS, "RequestScan").map(|m| m.append1(opts)) {
        let _ = n.send(m, Op::Other("scan"));
    }
}

fn pump(app: &mut App) {
    loop {
        let Some(n) = &app.core.network else { return };
        n.drain();
        let msgs: Vec<Message> = std::mem::take(&mut *n.inbox.borrow_mut());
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
            if m.member().as_deref() == Some("StateChanged")
                && m.interface().as_deref() == Some(ACTIVE)
                && let Some(path) = m.path().map(|p| p.to_string())
                && let Ok((state, reason)) = m.read2::<u32, u32>()
            {
                active_state(app, &path, state, reason);
            }
            schedule(app);
        }
        MessageType::MethodReturn | MessageType::Error => {
            let Some(serial) = m.get_reply_serial() else { return };
            let Some(op) = app.core.network.as_mut().and_then(|n| n.pending.remove(&serial)) else { return };
            let res = if m.msg_type() == MessageType::Error {
                let mut m = m;
                Err(m.as_result().err().and_then(|e| e.message().map(str::to_string)).unwrap_or_else(|| "failed".into()))
            } else {
                Ok(m)
            };
            replied(app, op, res);
            update_matching(app);
        }
        MessageType::MethodCall => {}
    }
}

fn replied(app: &mut App, op: Op, res: Result<Message, String>) {
    if !matches!(op, Op::Other("scan")) {
        match &res {
            Ok(_) => eprintln!("luneod: network {op:?}: ok"),
            Err(e) => eprintln!("luneod: network {op:?}: {e}"),
        }
    }
    match op {
        Op::Activate(uuid, name) => match res {
            Ok(m) => {
                if let Ok(active) = m.read1::<Path>() {
                    follow(app, active.to_string(), name, None);
                }
            }
            Err(e) => {
                if let Some(n) = app.core.network.as_mut() {
                    n.busy.remove(&uuid);
                }
                toast(app, &format!("Couldn't connect to {name}"), &e);
            }
        },
        Op::AddActivate(ssid) => match res {
            Ok(m) => {
                if let Ok((conn, active)) = m.read2::<Path, Path>() {
                    follow(app, active.to_string(), ssid, Some(conn.to_string()));
                }
            }
            Err(e) => {
                if let Some(n) = app.core.network.as_mut() {
                    n.busy.remove(&ssid);
                }
                toast(app, &format!("Couldn't connect to {ssid}"), &e);
            }
        },
        Op::Deactivate(uuid) => {
            if let Some(n) = app.core.network.as_mut() {
                n.busy.remove(&uuid);
            }
            if let Err(e) = res {
                toast(app, "Couldn't disconnect", &e);
            }
        }
        Op::Delete(name) => {
            if let Err(e) = res {
                toast(app, &format!("Couldn't forget {name}"), &e);
            }
        }
        Op::Other(what) => {
            if let Err(e) = res
                && what != "scan"
            {
                toast(app, "Network", &e);
            }
        }
    }
    schedule_now(app);
}

fn follow(app: &mut App, active: String, name: String, created: Option<String>) {
    let Some(n) = app.core.network.as_mut() else { return };
    n.following.insert(active.clone(), Following { name, created });
    update_matching(app);
    // It may have finished before we listened: look once.
    let state = app.core.network.as_ref().and_then(|n| {
        n.conn.with_proxy(NM, active.as_str(), TIMEOUT).method_call::<(Variant<u32>,), _, _, _>(PROPS, "Get", (ACTIVE, "State")).ok()
    });
    match state {
        Some((Variant(s),)) => active_state(app, &active, s, 0),
        // Gone already: it failed at once.
        None => active_state(app, &active, AC_DEACTIVATED, 0),
    }
}

fn reason_text(reason: u32) -> &'static str {
    match reason {
        5 => "no IP address",
        6 => "timed out",
        9 => "wrong password?",
        10 => "login failed",
        12 => "a connection it needs is down",
        14 => "the device went away",
        _ => "",
    }
}

/// An active connection changed state: finish what we follow.
fn active_state(app: &mut App, path: &str, state: u32, reason: u32) {
    let Some(n) = app.core.network.as_mut() else { return };
    let Some(f) = n.following.get(path).cloned() else { return };
    if state != AC_ACTIVATED && state != AC_DEACTIVATED {
        return;
    }
    n.following.remove(path);
    // `busy` is keyed by uuid (saved) or ssid (new): clear whatever names this one.
    let uuid = n.active.iter().find(|a| a.path == path).map(|a| a.uuid.clone());
    n.busy.retain(|k, _| *k != f.name && Some(k) != uuid.as_ref());
    if state == AC_DEACTIVATED {
        if let Some(c) = &f.created
            && let Ok(m) = method(c, CONN, "Delete")
        {
            let _ = n.send(m, Op::Other("delete-failed"));
        }
        let why = reason_text(reason);
        let why = if why.is_empty() { "the connection failed" } else { why };
        toast(app, &format!("Couldn't connect to {}", f.name), why);
        // Toasts stay hidden under the open panel (only the sound plays): say it there too.
        crate::palette::set_note(app, format!("Couldn't connect to {}: {why}", f.name), true);
    } else {
        crate::palette::set_note(app, format!("connected to {}", f.name), false);
    }
    update_matching(app);
    schedule_now(app);
}

fn toast(app: &mut App, summary: &str, body: &str) {
    let req = crate::notify::Request {
        app: "Network".into(),
        summary: summary.into(),
        body: crate::notify::markup::escape(body),
        icon: "network-wireless".into(),
        tag: Some(format!("luneo-net-{summary}")),
        timeout: 5000,
        ..Default::default()
    };
    crate::notify::notify(app, req);
}

fn schedule(app: &mut App) {
    let Some(n) = app.core.network.as_mut() else { return };
    if n.scheduled {
        return;
    }
    n.scheduled = true;
    let _ = app.handle().insert_source(Timer::from_duration(REREAD_DELAY), |_, _, app: &mut App| {
        if let Some(n) = app.core.network.as_mut() {
            n.scheduled = false;
        }
        reread(app);
        TimeoutAction::Drop
    });
}

fn schedule_now(app: &mut App) {
    reread(app);
}

fn reread(app: &mut App) {
    if refresh(app).is_err() {
        return;
    }
    crate::palette::network_changed(app);
}

/// The connection or network called `q`: a saved connection's name or uuid, or an SSID in
/// range (exact first, then a unique part).
pub fn find(app: &App, q: &str) -> Result<Target, String> {
    let n = app.core.network.as_ref().ok_or("no NetworkManager")?;
    let ql = q.trim().to_lowercase();
    if ql.is_empty() {
        return Err("no network given".into());
    }
    if let Some(s) = n.saved.iter().find(|s| s.uuid == q.trim() || s.id.to_lowercase() == ql || s.ssid.as_deref().map(str::to_lowercase) == Some(ql.clone())) {
        return Ok(Target::Saved(s.clone()));
    }
    if let Some(w) = n.wifis.iter().find(|w| w.ssid.to_lowercase() == ql) {
        return Ok(Target::New(w.clone()));
    }
    let mut hits: Vec<Target> = n.saved.iter().filter(|s| s.id.to_lowercase().contains(&ql)).cloned().map(Target::Saved).collect();
    hits.extend(
        n.wifis
            .iter()
            .filter(|w| w.ssid.to_lowercase().contains(&ql) && n.saved_wifi(&w.ssid).is_none())
            .cloned()
            .map(Target::New),
    );
    match hits.len() {
        1 => Ok(hits.remove(0)),
        0 => Err(format!("no network {q:?} (saved or in range)")),
        _ => Err(format!("{q:?} matches {}: give the whole name", hits.iter().map(Target::name).collect::<Vec<_>>().join(", "))),
    }
}

/// Activates a saved connection.
/// Guest test hook (B-106): `LUNEO_NET_HIDE_WIRED=1` on a guest luneod ignores the wired
/// adapter, as if a dock hadn't reported it yet. Never honoured outside a guest.
fn hide_wired() -> bool {
    crate::guest() && std::env::var_os("LUNEO_NET_HIDE_WIRED").is_some_and(|v| v == "1")
}

/// A saved wired connection exists but no wired adapter does: a dock or USB adapter that is
/// unplugged, or still being reported (a dock's hub can take a minute after plugging in, B-106).
pub fn wired_missing(radio: &Radio, saved: &[Saved]) -> bool {
    radio.wired_iface.is_none() && saved.iter().any(|s| s.kind == "ethernet")
}

/// Why a wired connection can't come up without an adapter.
pub const NO_ADAPTER: &str =
    "no wired network adapter is connected: plug in the cable adapter or dock (a dock can take up to a minute to report its devices)";

pub fn activate(app: &mut App, s: &Saved) -> Result<(), String> {
    let n = app.core.network.as_mut().ok_or("no NetworkManager")?;
    if s.kind == "ethernet" {
        // A replugged adapter is a new NetworkManager device: don't use a stale path.
        let _ = n.read();
        if n.radio.wired_device.is_none() {
            return Err(NO_ADAPTER.into());
        }
    }
    let device = match s.kind.as_str() {
        "wifi" if !n.radio.device.is_empty() => n.radio.device.clone(),
        "ethernet" => n.radio.wired_device.clone().unwrap_or_else(|| "/".into()),
        _ => "/".into(),
    };
    let m = method(NM_PATH, NM, "ActivateConnection")?.append3(Path::from(s.path.clone()), Path::from(device), Path::from("/"));
    n.send(m, Op::Activate(s.uuid.clone(), s.id.clone()))?;
    n.busy.insert(s.uuid.clone(), "connecting");
    update_matching(app);
    Ok(())
}

/// Connects to a network in range without a saved connection (`password` for secured ones).
pub fn connect_new(app: &mut App, w: &Wifi, password: Option<String>) -> Result<(), String> {
    let n = app.core.network.as_mut().ok_or("no NetworkManager")?;
    if n.radio.device.is_empty() {
        return Err("no Wi-Fi device".into());
    }
    let mut settings: NewSettings = HashMap::new();
    let mut wl: HashMap<&str, Variant<Box<dyn RefArg>>> = HashMap::new();
    wl.insert("ssid", Variant(Box::new(w.ssid.as_bytes().to_vec())));
    settings.insert("802-11-wireless", wl);
    let mut con: HashMap<&str, Variant<Box<dyn RefArg>>> = HashMap::new();
    con.insert("id", Variant(Box::new(w.ssid.clone())));
    settings.insert("connection", con);
    match w.security {
        "open" => {}
        "owe" => {
            let mut sec: HashMap<&str, Variant<Box<dyn RefArg>>> = HashMap::new();
            sec.insert("key-mgmt", Variant(Box::new("owe".to_string())));
            settings.insert("802-11-wireless-security", sec);
        }
        "wpa" | "sae" => {
            let pw = password.filter(|p| !p.is_empty()).ok_or_else(|| format!("{} needs a password", w.ssid))?;
            if w.security == "wpa" && !(8..=63).contains(&pw.len()) && !(pw.len() == 64 && pw.chars().all(|c| c.is_ascii_hexdigit())) {
                return Err("a WPA password has 8 to 63 characters".into());
            }
            let mut sec: HashMap<&str, Variant<Box<dyn RefArg>>> = HashMap::new();
            sec.insert("key-mgmt", Variant(Box::new(if w.security == "sae" { "sae" } else { "wpa-psk" }.to_string())));
            sec.insert("psk", Variant(Box::new(pw)));
            settings.insert("802-11-wireless-security", sec);
        }
        other => return Err(format!("{} uses {other} security: set it up with nmtui", w.ssid)),
    }
    let m = method(NM_PATH, NM, "AddAndActivateConnection")?.append3(settings, Path::from(n.radio.device.clone()), Path::from(w.ap.clone()));
    n.send(m, Op::AddActivate(w.ssid.clone()))?;
    n.busy.insert(w.ssid.clone(), "connecting");
    update_matching(app);
    Ok(())
}

pub fn deactivate(app: &mut App, uuid: &str) -> Result<(), String> {
    let n = app.core.network.as_mut().ok_or("no NetworkManager")?;
    let a = n.active_of(uuid).cloned().ok_or("not connected")?;
    let m = method(NM_PATH, NM, "DeactivateConnection")?.append1(Path::from(a.path));
    n.send(m, Op::Deactivate(uuid.to_string()))?;
    n.busy.insert(uuid.to_string(), "disconnecting");
    update_matching(app);
    Ok(())
}

pub fn forget(app: &mut App, s: &Saved) -> Result<(), String> {
    let n = app.core.network.as_mut().ok_or("no NetworkManager")?;
    let m = method(&s.path, CONN, "Delete")?;
    n.send(m, Op::Delete(s.id.clone()))?;
    update_matching(app);
    Ok(())
}

/// Sets whether a saved connection comes up by itself (blocking: a quick settings write).
pub fn set_autoconnect(app: &mut App, s: &Saved, on: bool) -> Result<(), String> {
    crate::guest_gate("network.nm")?;
    let n = app.core.network.as_mut().ok_or("no NetworkManager")?;
    let p = n.conn.with_proxy(NM, s.path.as_str(), TIMEOUT);
    let (mut settings,): (Settings,) = p.method_call(CONN, "GetSettings", ()).map_err(|e| e.to_string())?;
    let c = settings.get_mut("connection").ok_or("connection without settings")?;
    c.insert("autoconnect".into(), Variant(Box::new(on)));
    // GetSettings leaves secrets out; Update2 with flag 0x1 (to disk) keeps the stored ones.
    let args: PropMap = HashMap::new();
    let _: (PropMap,) = p.method_call(CONN, "Update2", (settings, 1u32, args)).map_err(|e| e.to_string())?;
    n.drain();
    schedule_now(app);
    Ok(())
}

/// Wi-Fi radio on/off.
pub fn set_wifi(app: &mut App, on: bool) -> Result<(), String> {
    let n = app.core.network.as_mut().ok_or("no NetworkManager")?;
    let m = method(NM_PATH, PROPS, "Set")?.append3(NM, "WirelessEnabled", Variant(on));
    n.send(m, Op::Other("wifi"))?;
    n.radio.enabled = on;
    update_matching(app);
    Ok(())
}

pub fn state(app: &App) -> Json {
    let Some(n) = &app.core.network else { return Json::Null };
    json!({
        "wifi": n.radio,
        "active": n.active,
        "saved": n.saved,
        "in_range": n.wifis,
        "busy": n.busy,
        "listening": n.matching,
        "error": n.error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wired_adapter_missing() {
        let saved = |kind: &str| Saved { id: "x".into(), uuid: "u".into(), kind: kind.into(), ssid: None, autoconnect: true, path: String::new() };
        let mut radio = Radio::default();
        // A saved cable connection without an adapter (dock still starting).
        assert!(wired_missing(&radio, &[saved("ethernet")]));
        // Only Wi-Fi saved: nothing is missing.
        assert!(!wired_missing(&radio, &[saved("wifi")]));
        // The adapter is there.
        radio.wired_iface = Some("enp5s0".into());
        assert!(!wired_missing(&radio, &[saved("ethernet")]));
    }
}
