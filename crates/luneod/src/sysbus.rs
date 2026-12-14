//! System bus sources: battery (UPower DisplayDevice) and network + VPN (NetworkManager).
//!
//! One libdbus connection whose fd sits in calloop. The bus-side match rules filter by
//! interface (`arg0`), so access-point strength updates (frequent on Wi-Fi) never wake us.
//! A signal only marks the state dirty; one re-read runs [`REREAD_DELAY`] later.

use std::cell::Cell;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::rc::Rc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction};
use dbus::blocking::LocalConnection;
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
use dbus::channel::MatchingReceiver;
use dbus::message::MatchRule;
use serde::Serialize;

use crate::app::App;

const TIMEOUT: Duration = Duration::from_millis(500);
const REREAD_DELAY: Duration = Duration::from_millis(150);

const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_DISPLAY: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const UPOWER_DEV: &str = "org.freedesktop.UPower.Device";
const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_DEV: &str = "org.freedesktop.NetworkManager.Device";
const NM_ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";

/// NetworkManager device types counted as VPN.
const NM_TUN: u32 = 16;
const NM_WIREGUARD: u32 = 29;
const NM_DEVICE_ACTIVATED: u32 = 100;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    /// On AC and full / not charging.
    pub plugged: bool,
    /// Seconds, 0 = unknown.
    pub time_to_empty: i64,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum NetKind {
    #[default]
    None,
    Wired,
    Wifi,
    Other,
}

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
pub struct Net {
    /// NM global state (70 = full connectivity, ≤ 20 disconnected).
    pub state: u32,
    pub kind: NetKind,
    /// Name of the primary connection (SSID for Wi-Fi).
    pub name: String,
    /// Wi-Fi strength 0..100 (read on demand, see [`Sysbus::refresh_wifi`]).
    pub strength: Option<u8>,
}

impl Net {
    pub fn connected(&self) -> bool {
        self.state >= 50
    }
    /// NM is still starting or asleep: no verdict about "no network".
    pub fn unknown(&self) -> bool {
        self.state < 20
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Vpn {
    pub name: String,
    pub up: bool,
}

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
pub struct SysState {
    pub battery: Option<Battery>,
    pub net: Option<Net>,
    pub vpns: Vec<Vpn>,
}

pub struct Sysbus {
    conn: LocalConnection,
    dirty: Rc<Cell<bool>>,
    /// logind's LidClosed as its last PropertiesChanged said (taken by the fd source).
    lid: Rc<Cell<Option<bool>>>,
    /// Woken after every blocking call on `conn`: libdbus may have read signals into its buffer
    /// then, which the fd source never sees (a LidClosed = false left there kept the panel dark).
    wake: Option<calloop::ping::Ping>,
    scheduled: bool,
    pub state: SysState,
    /// Device path of the primary Wi-Fi device (for the strength).
    wifi_ap: Option<dbus::Path<'static>>,
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection, which lives in `App` as long as the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER: &str = "org.freedesktop.login1.Manager";

/// LidClosed from a PropertiesChanged of login1.Manager (None: not among the changed values).
pub fn lid_from_changed(changed: &dbus::arg::PropMap) -> Option<bool> {
    changed.get("LidClosed").and_then(|v| dbus::arg::RefArg::as_i64(&v.0)).map(|v| v != 0)
}

const PPD: &str = "org.freedesktop.UPower.PowerProfiles";
const PPD_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";

impl Sysbus {
    /// power-profiles-daemon's active profile (None: not running).
    pub fn power_profile(&self) -> Option<String> {
        self.get::<String>(PPD, PPD_PATH, PPD, "ActiveProfile")
    }

    /// Sets the active profile (power-saver, balanced, performance).
    pub fn set_power_profile(&self, profile: &str) -> Result<(), String> {
        crate::guest_gate("system.power_profile")?;
        use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
        let r = self.conn.with_proxy(PPD, PPD_PATH, TIMEOUT).set(PPD, "ActiveProfile", profile.to_string()).map_err(|e| e.to_string());
        self.called();
        r
    }

    fn get<T: for<'b> dbus::arg::Get<'b> + 'static>(&self, dest: &str, path: &str, iface: &str, prop: &str) -> Option<T> {
        let r = self.conn.with_proxy(dest, path, TIMEOUT).get::<T>(iface, prop).ok();
        self.called();
        r
    }

    /// A blocking call ran: drain soon (from the loop, see [`after_calls`]).
    fn called(&self) {
        if let Some(w) = &self.wake {
            w.ping();
        }
    }

    fn read_battery(&self) -> Option<Battery> {
        let p = |prop| self.get::<u32>(UPOWER, UPOWER_DISPLAY, UPOWER_DEV, prop);
        if !self.get::<bool>(UPOWER, UPOWER_DISPLAY, UPOWER_DEV, "IsPresent").unwrap_or(false) {
            return None;
        }
        let percent = self.get::<f64>(UPOWER, UPOWER_DISPLAY, UPOWER_DEV, "Percentage")?;
        // 1 charging, 2 discharging, 3 empty, 4 fully charged, 5 pending charge, 6 pending discharge
        let state = p("State").unwrap_or(0);
        Some(Battery {
            percent: percent.round().clamp(0.0, 100.0) as u8,
            charging: state == 1,
            plugged: matches!(state, 1 | 4 | 5),
            time_to_empty: self.get::<i64>(UPOWER, UPOWER_DISPLAY, UPOWER_DEV, "TimeToEmpty").unwrap_or(0),
        })
    }

    fn read_net(&mut self) -> Option<Net> {
        let state = self.get::<u32>(NM, NM_PATH, NM, "State")?;
        let ty = self.get::<String>(NM, NM_PATH, NM, "PrimaryConnectionType").unwrap_or_default();
        let kind = match ty.as_str() {
            "" => NetKind::None,
            "802-3-ethernet" => NetKind::Wired,
            "802-11-wireless" => NetKind::Wifi,
            _ => NetKind::Other,
        };
        let primary = self.get::<dbus::Path<'static>>(NM, NM_PATH, NM, "PrimaryConnection");
        let primary = primary.filter(|p| &**p != "/");
        let name = primary
            .as_ref()
            .and_then(|p| self.get::<String>(NM, p, NM_ACTIVE, "Id"))
            .unwrap_or_default();
        self.wifi_ap = None;
        if kind == NetKind::Wifi
            && let Some(p) = &primary
        {
            let devs = self.get::<Vec<dbus::Path<'static>>>(NM, p, NM_ACTIVE, "Devices").unwrap_or_default();
            self.wifi_ap = devs.first().and_then(|d| {
                self.get::<dbus::Path<'static>>(NM, d, "org.freedesktop.NetworkManager.Device.Wireless", "ActiveAccessPoint")
            });
        }
        let mut net = Net { state, kind, name, strength: None };
        net.strength = self.wifi_strength();
        Some(net)
    }

    fn wifi_strength(&self) -> Option<u8> {
        let ap = self.wifi_ap.as_ref().filter(|p| &***p != "/")?;
        self.get::<u8>(NM, ap, "org.freedesktop.NetworkManager.AccessPoint", "Strength")
    }

    /// Re-reads the Wi-Fi strength (strength changes are not subscribed: too frequent).
    pub fn refresh_wifi(&mut self) -> bool {
        let s = self.wifi_strength();
        match &mut self.state.net {
            Some(n) if n.kind == NetKind::Wifi && n.strength != s => {
                n.strength = s;
                true
            }
            _ => false,
        }
    }

    fn read_vpns(&self) -> Vec<Vpn> {
        let mut out = Vec::new();
        for d in self.get::<Vec<dbus::Path<'static>>>(NM, NM_PATH, NM, "AllDevices").unwrap_or_default() {
            let ty = self.get::<u32>(NM, &d, NM_DEV, "DeviceType").unwrap_or(0);
            if ty != NM_TUN && ty != NM_WIREGUARD {
                continue;
            }
            let name = self.get::<String>(NM, &d, NM_DEV, "Interface").unwrap_or_default();
            let state = self.get::<u32>(NM, &d, NM_DEV, "State").unwrap_or(0);
            out.push(Vpn { name, up: state == NM_DEVICE_ACTIVATED });
        }
        // Classic NM VPN connections (OpenVPN, IPsec plugins) are active connections with Vpn=true.
        for a in self.get::<Vec<dbus::Path<'static>>>(NM, NM_PATH, NM, "ActiveConnections").unwrap_or_default() {
            if self.get::<bool>(NM, &a, NM_ACTIVE, "Vpn").unwrap_or(false) {
                let name = self.get::<String>(NM, &a, NM_ACTIVE, "Id").unwrap_or_default();
                let up = self.get::<u32>(NM, &a, NM_ACTIVE, "State").unwrap_or(0) == 2;
                if !out.iter().any(|v| v.name == name) {
                    out.push(Vpn { name, up });
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    fn read_all(&mut self) -> SysState {
        SysState { battery: self.read_battery(), net: self.read_net(), vpns: self.read_vpns() }
    }

    /// Handles queued messages (signals only mark dirty). Also needed after blocking calls:
    /// libdbus may have read signals into its buffer, which epoll no longer reports.
    fn drain(&self) {
        while let Ok(true) = self.conn.process(Duration::ZERO) {}
    }
}

/// Connects to the system bus (none: battery/network stay unknown).
pub fn start(app: &mut App) {
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::System) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            eprintln!("luneod: system bus: {e}; battery and network off");
            return;
        }
    };
    let rules = [
        format!("type='signal',sender='{UPOWER}',path='{UPOWER_DISPLAY}',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'"),
        format!("type='signal',sender='{NM}',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='{NM}'"),
        format!("type='signal',sender='{NM}',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='{NM_DEV}'"),
        format!("type='signal',sender='{NM}',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='{NM_ACTIVE}'"),
        format!("type='signal',sender='{NM}',interface='{NM_DEV}',member='StateChanged'"),
        format!("type='signal',sender='{LOGIND}',path='{LOGIND_PATH}',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='{LOGIND_MANAGER}'"),
    ];
    for r in &rules {
        if let Err(e) = conn.add_match_no_cb(r) {
            eprintln!("luneod: dbus match {r}: {e}");
        }
    }
    // The lid (W8, crate::lid): taken from the signal itself, before the generic handler below.
    let lid = Rc::new(Cell::new(None));
    let l = lid.clone();
    let path = LOGIND_PATH.to_string();
    conn.start_receive(
        MatchRule::new_signal("org.freedesktop.DBus.Properties", "PropertiesChanged").with_path(path),
        Box::new(move |msg, c| {
            let (iface, changed, invalidated): (String, dbus::arg::PropMap, Vec<String>) = match msg.read3() {
                Ok(v) => v,
                Err(_) => return true,
            };
            if iface != LOGIND_MANAGER {
                return true;
            }
            match lid_from_changed(&changed) {
                Some(v) => l.set(Some(v)),
                None if invalidated.iter().any(|p| p == "LidClosed") => {
                    l.set(c.with_proxy(LOGIND, LOGIND_PATH, TIMEOUT).get::<bool>(LOGIND_MANAGER, "LidClosed").ok())
                }
                None => {}
            }
            true
        }),
    );
    let initial_lid = conn.with_proxy(LOGIND, LOGIND_PATH, TIMEOUT).get::<bool>(LOGIND_MANAGER, "LidClosed").ok();
    let dirty = Rc::new(Cell::new(false));
    let d = dirty.clone();
    conn.start_receive(
        MatchRule::new().with_type(dbus::MessageType::Signal),
        Box::new(move |_, _| {
            d.set(true);
            true
        }),
    );
    let fd = conn.channel().watch().fd;
    let (ping, ping_source) = match calloop::ping::make_ping() {
        Ok((p, src)) => (Some(p), Some(src)),
        Err(e) => {
            eprintln!("luneod: dbus wake: {e}");
            (None, None)
        }
    };
    let mut s = Sysbus { conn, dirty, lid, wake: None, scheduled: false, state: SysState::default(), wifi_ap: None };
    s.state = s.read_all();
    s.drain();
    s.dirty.set(false);
    // A change signalled while starting is newer than the value read at start.
    let initial_lid = s.lid.take().or(initial_lid);
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(s) = &mut app.core.sysbus else { return Ok(PostAction::Remove) };
        if s.conn.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: system bus connection lost; battery and network frozen");
            return Ok(PostAction::Remove);
        }
        s.drain();
        if let Some(closed) = s.lid.take() {
            crate::lid::logind(app, closed);
        }
        schedule(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: dbus source: {e}");
        return;
    }
    s.wake = ping;
    app.core.sysbus = Some(s);
    if let Some(src) = ping_source
        && let Err(e) = app.handle().insert_source(src, |_, _, app: &mut App| after_calls(app))
    {
        eprintln!("luneod: dbus wake source: {e}");
    }
    if let Some(closed) = initial_lid {
        crate::lid::logind(app, closed);
    }
}

/// After blocking calls (woken by [`Sysbus::called`], any caller: power profile, introspect,
/// Wi-Fi strength): handle what libdbus buffered meanwhile, the lid included.
fn after_calls(app: &mut App) {
    let Some(s) = &mut app.core.sysbus else { return };
    s.drain();
    if let Some(closed) = s.lid.take() {
        crate::lid::logind(app, closed);
    }
    schedule(app);
}

fn schedule(app: &mut App) {
    let Some(s) = &mut app.core.sysbus else { return };
    if !s.dirty.get() || s.scheduled {
        return;
    }
    s.scheduled = true;
    let _ = app.handle().insert_source(Timer::from_duration(REREAD_DELAY), |_, _, app: &mut App| {
        let Some(s) = &mut app.core.sysbus else { return TimeoutAction::Drop };
        s.scheduled = false;
        s.dirty.set(false);
        let new = s.read_all();
        s.drain();
        // A lid change libdbus read during the calls above (the fd source won't see it again).
        let lid = s.lid.take();
        let dirty_again = s.dirty.get();
        if let Some(closed) = lid {
            crate::lid::logind(app, closed);
        }
        crate::network::radio_changed(app);
        crate::wired::check(app);
        if let Some(s) = &mut app.core.sysbus
            && new != s.state
        {
            s.state = new;
            crate::status::sys_changed(app);
        }
        if dirty_again {
            schedule(app);
        }
        TimeoutAction::Drop
    });
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    /// The wake after blocking calls: pings from any number of calls give one pass of the loop
    /// (after_calls), with no bus fd activity needed.
    #[test]
    fn calls_wake_the_loop_once() {
        let mut ev: calloop::EventLoop<u32> = calloop::EventLoop::try_new().unwrap();
        let (ping, src) = calloop::ping::make_ping().unwrap();
        ev.handle().insert_source(src, |_, _, n: &mut u32| *n += 1).unwrap();
        let mut n = 0;
        ping.ping();
        ping.ping();
        ev.dispatch(Some(Duration::from_millis(50)), &mut n).unwrap();
        assert_eq!(n, 1);
        ev.dispatch(Some(Duration::from_millis(20)), &mut n).unwrap();
        assert_eq!(n, 1, "no wake without a call");
    }
}
