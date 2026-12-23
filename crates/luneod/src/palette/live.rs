//! The views that follow the system while they are open: Bluetooth, audio, network, music, and what changed in them.

use super::*;

/// Bluetooth devices as entries: in the Bluetooth mode (`mode`) paired and nearby ones grouped,
/// in the full palette only paired ones.
pub(super) fn bt_devices(app: &App, mode: bool) -> Vec<Entry> {
    let Some(b) = app.core.bluetooth.as_ref().filter(|b| b.adapter.as_ref().is_some_and(|a| a.powered)) else { return Vec::new() };
    let mut v = Vec::new();
    let searching = b.discovering();
    for d in &b.devices {
        // Nearby: only devices that tell a name (the rest are mostly anonymous LE beacons).
        if !d.paired && (!mode || d.rssi.is_none() || !d.named) {
            continue;
        }
        let p = json!({ "device": d.address });
        let (run, verb) = match (d.paired, d.connected) {
            (true, true) => (call("bluetooth.disconnect", p), "disconnect"),
            (true, false) => (call("bluetooth.connect", p), "connect"),
            (false, _) => (call("bluetooth.pair", p), "pair"),
        };
        let detail = match b.busy.get(&d.address) {
            Some(s) => format!("{s} …"),
            None if d.connected => match d.battery {
                Some(p) => format!("connected · {p} %"),
                None => "connected".into(),
            },
            None if d.paired => "not connected".into(),
            None => signal(d.rssi),
        };
        let title = if d.named { d.name.clone() } else { d.address.clone() };
        let mut e = Entry::new(Kind::Device, format!("bt:{}", d.address), title.clone(), detail, run)
            .hay(format!("{title} {} bluetooth {verb} {}", d.kind(), d.address));
        e.glyph = Some(d.glyph());
        if mode {
            e.tag = Some(d.kind());
            e.group = if d.paired {
                "Paired".into()
            } else if searching {
                "Nearby · searching …".into()
            } else {
                "Nearby".into()
            };
        }
        e.order = v.len() as i64;
        v.push(e);
    }
    v
}

pub(super) fn signal(rssi: Option<i16>) -> String {
    let n = match rssi.unwrap_or(-100) {
        r if r >= -60 => 4,
        r if r >= -70 => 3,
        r if r >= -80 => 2,
        _ => 1,
    };
    let bars = ["▂", "▄", "▆", "█"];
    (0..4).map(|i| if i < n { bars[i] } else { "·" }).collect()
}

/// The Bluetooth mode: the power row, devices, and "search again" when discovery ended.
/// Mounted removable drives: Enter ejects, the alt run opens the folder.
pub(super) fn drive_entries(app: &App) -> Vec<Entry> {
    app.core
        .drives
        .list
        .iter()
        .filter_map(|d| {
            let m = d.mount.as_ref()?;
            let detail = format!("{} · {} · {}", d.device, crate::drives::size_text(d.size), m);
            let e = Entry::new(Kind::Action, format!("drive:{}", d.device), format!("Eject {}", d.label), detail, call("drive.eject", json!({ "drive": d.device })))
                .hay(format!("eject unmount remove drive usb stick sd card {} {}", d.label, d.device));
            Some(e)
        })
        .collect()
}

pub(super) fn bt_entries(app: &App) -> Vec<Entry> {
    let mut v = Vec::new();
    let Some(b) = app.core.bluetooth.as_ref() else { return v };
    let Some(a) = &b.adapter else {
        let detail = if b.error.is_some() || app.core.bluetooth.as_ref().is_some_and(|b| b.devices.is_empty()) { "no adapter (is bluetoothd running?)" } else { "" };
        v.push(Entry::new(Kind::Menu, "menu:bluetooth", "Bluetooth", detail, Run::None));
        return v;
    };
    let detail = if a.powered { format!("on · {}", a.name) } else { "off".into() };
    let mut e = Entry::new(Kind::Menu, "menu:bluetooth", "Bluetooth", detail, call("bluetooth.power", json!({ "on": !a.powered })))
        .hay("bluetooth power on off");
    e.order = 0;
    v.push(e);
    let devs = bt_devices(app, true);
    let nearby = devs.iter().any(|e| e.group.starts_with("Nearby"));
    v.extend(devs);
    if a.powered && !b.discovering() {
        let mut s = Entry::new(Kind::Menu, "menu:btsearch", "Search for devices", if nearby { "" } else { "none found nearby" }, call("bluetooth.discover", json!({ "on": true })))
            .hay("search scan discover nearby new device");
        s.group = "Nearby".into();
        v.push(s);
    }
    for (i, e) in v.iter_mut().enumerate() {
        e.order = i as i64;
    }
    v
}

/// Short sink/source name with its kind for the audio mode.
pub(super) fn device_title(desc: &str) -> String {
    short_desc(desc)
}

/// The audio mode: outputs, inputs, apps playing sound, each with its volume.
pub(super) fn audio_entries(app: &App) -> Vec<Entry> {
    let mut v = Vec::new();
    let Some(a) = &app.core.audio else {
        v.push(Entry::new(Kind::Menu, "menu:audio", "Audio", "no PipeWire connection", Run::None));
        return v;
    };
    for (input, list) in [(false, a.outputs()), (true, a.inputs())] {
        let target = if input { "input" } else { "output" };
        for o in list {
            let p = json!({ "target": target, "device": o.name });
            let run = if o.default {
                let mut m = p.clone();
                m["mute"] = json!(!o.muted);
                call("audio.mute", m)
            } else {
                call(if input { "audio.input" } else { "audio.output" }, json!({ "name": o.name }))
            };
            let title = device_title(&o.desc);
            let mut e = Entry::new(Kind::Sound, format!("snd:{target}:{}", o.name), title.clone(), "", run)
                .hay(format!("{title} {} {target} {}", o.desc, if input { "microphone mic source record" } else { "speaker headphones sink" }));
            e.glyph = Some(if input { "\u{f036c}" } else if o.desc.to_lowercase().contains("headphone") || o.name.starts_with("bluez") { "\u{f02cb}" } else { "\u{f04c3}" });
            e.tag = Some(if o.default { "default" } else { "" });
            e.group = if input { "Inputs".into() } else { "Outputs".into() };
            e.level = o.percent.map(|p| (p, o.muted));
            v.push(e);
        }
    }
    let outs = a.outputs();
    for st in a.streams() {
        let mut detail = st.media.clone();
        if st.pinned
            && let Some(o) = outs.iter().find(|o| Some(&o.name) == st.output.as_ref())
        {
            let d = format!("→ {}", device_title(&o.desc));
            detail = if detail.is_empty() { d } else { format!("{detail} {d}") };
        }
        let mut e = Entry::new(Kind::Sound, format!("snd:app:{}", st.id), st.app.clone(), detail, call("audio.mute", json!({ "app": st.id.to_string(), "mute": !st.muted })))
            .hay(format!("{} {} app stream playing", st.app, st.media));
        let icon = if st.icon.is_empty() { st.app.to_lowercase().replace(' ', "-") } else { st.icon.clone() };
        e.icon = Some(app.images.icon(&icon));
        e.tag = Some("");
        e.group = "Apps".into();
        e.level = st.percent.map(|p| (p, st.muted));
        v.push(e);
    }
    for (i, e) in v.iter_mut().enumerate() {
        e.order = i as i64;
    }
    v
}

/// audio.volume / audio.mute parameters naming an audio mode row.
pub(super) fn sound_params(e: &Entry) -> Option<serde_json::Value> {
    let rest = e.key.strip_prefix("snd:")?;
    let (kind, name) = rest.split_once(':')?;
    match kind {
        "app" => Some(json!({ "app": name })),
        "output" | "input" => Some(json!({ "target": kind, "device": name })),
        _ => None,
    }
}

pub(super) fn wifi_bars(strength: u8) -> String {
    let n = match strength {
        s if s >= 75 => 4,
        s if s >= 50 => 3,
        s if s >= 25 => 2,
        _ => 1,
    };
    let bars = ["▂", "▄", "▆", "█"];
    (0..4).map(|i| if i < n { bars[i] } else { "·" }).collect()
}

/// The network mode (`mode`): the Wi-Fi row, active connections, saved ones, networks in
/// range. In the full palette (`!mode`) saved connections only (Enter connects/disconnects).
pub(super) fn net_entries(app: &App, mode: bool) -> Vec<Entry> {
    let mut v = Vec::new();
    let Some(n) = &app.core.network else {
        if mode {
            v.push(Entry::new(Kind::Menu, "menu:network", "Network", "NetworkManager not reachable", Run::None));
        }
        return v;
    };
    if mode && n.radio.iface.is_some() {
        let detail = match (n.radio.enabled, n.radio.hw_enabled) {
            (_, false) => "off (hardware switch)".to_string(),
            (true, _) => format!("on · {}", n.radio.iface.as_deref().unwrap_or("")),
            (false, _) => "off".to_string(),
        };
        let mut e = Entry::new(Kind::Menu, "menu:wifi", "Wi-Fi", detail, call("network.wifi", json!({ "on": !n.radio.enabled })))
            .hay("wifi wlan wireless power on off");
        e.key = if n.radio.enabled { "menu:wifi".into() } else { "menu:wifioff".into() };
        v.push(e);
    }
    let glyph = |kind: &str, strength: Option<u8>| -> &'static str {
        match kind {
            "wifi" => match strength {
                Some(s) if s >= 67 => "\u{f0928}",
                Some(s) if s >= 34 => "\u{f0925}",
                Some(_) => "\u{f0922}",
                None => "\u{f05a9}",
            },
            "ethernet" => "\u{f0200}",
            "vpn" | "wireguard" => "\u{f0582}",
            _ => "\u{f06f3}",
        }
    };
    let strength_of = |ssid: Option<&str>| ssid.and_then(|s| n.wifis.iter().find(|w| w.ssid == s)).map(|w| w.strength);
    // Saved connections: active ones first.
    let mut saved: Vec<&crate::network::Saved> = n.saved.iter().collect();
    saved.sort_by_key(|s| (n.active_of(&s.uuid).is_none(), s.kind != "ethernet", s.id.to_lowercase()));
    for s in saved {
        let active = n.active_of(&s.uuid);
        let in_range = strength_of(s.ssid.as_deref());
        // Wi-Fi that is neither up nor in range: only in the mode, and only when searched.
        let p = json!({ "network": s.uuid });
        // A connection still coming up: Enter tries again instead of cutting it off.
        let radio_off = s.kind == "wifi" && !n.radio.enabled && n.radio.iface.is_some();
        let run = match active {
            Some(a) if a.state == 2 => call("network.disconnect", p),
            // Wi-Fi switched off: Enter switches it on (NetworkManager then joins by itself).
            _ if radio_off => call("network.wifi", json!({ "on": true })),
            _ => call("network.connect", p),
        };
        let wired_wait = s.kind == "ethernet" && n.radio.wired_state == 70;
        let detail = match (n.busy.get(&s.uuid), active) {
            (Some(b), _) => format!("{b} …"),
            (None, Some(a)) if a.state == 1 && wired_wait => "waiting for an address … · Enter tries again".into(),
            (None, Some(a)) if a.state == 1 => "connecting … · Enter tries again".into(),
            (None, Some(_)) => match in_range {
                Some(st) => format!("connected · {}", wifi_bars(st)),
                None => "connected".into(),
            },
            (None, None) if s.kind == "ethernet" && n.radio.wired_iface.is_none() => {
                "no adapter yet · a dock can take a minute".into()
            }
            (None, None) => match (s.kind.as_str(), in_range) {
                ("wifi", _) if radio_off => "Wi-Fi is off · Enter turns it on".into(),
                ("wifi", Some(st)) => wifi_bars(st),
                ("wifi", None) => "not in range".into(),
                _ if !s.autoconnect => "manual".into(),
                _ => String::new(),
            },
        };
        if !mode && active.is_none() && s.kind == "wifi" && in_range.is_none() {
            continue;
        }
        let mut e = Entry::new(Kind::Net, format!("net:{}", s.uuid), s.id.clone(), detail, run)
            .hay(format!("{} {} {} network connect disconnect", s.id, s.kind, s.ssid.as_deref().unwrap_or("")));
        e.glyph = Some(glyph(&s.kind, in_range));
        e.tag = Some(match s.kind.as_str() {
            "wifi" => "wi-fi",
            "ethernet" => "wired",
            "vpn" | "wireguard" => "vpn",
            _ => "network",
        });
        if mode {
            e.group = if active.is_some() { "Connected".into() } else { "Saved".into() };
        }
        v.push(e);
    }
    // Tailscale (installed): Enter starts or stops it, or opens the sign-in page.
    if crate::tailscale::present() {
        let (detail, running) = crate::tailscale::detail(app);
        let mut e = Entry::new(Kind::Net, "net:tailscale", "Tailscale", detail, call("network.tailscale", json!({ "on": !running })))
            .hay("tailscale vpn tailnet start stop on off connect disconnect");
        e.glyph = Some(glyph("vpn", None));
        e.tag = Some("vpn");
        if mode {
            e.group = if running { "Connected".into() } else { "Saved".into() };
        }
        v.push(e);
    }
    // Reset for a USB Ethernet adapter (dock, dongle): in the mode, and searchable.
    if let Some(iface) = n.radio.wired_iface.as_deref().filter(|i| crate::wired::is_usb(i)) {
        let mut e = Entry::new(
            Kind::Action,
            "net:reset",
            "Reset wired adapter",
            format!("{iface} · like replugging it, asks for your password"),
            call("network.reset_adapter", json!({ "interface": iface })),
        )
        .hay("reset restart wired ethernet lan adapter dock usb network");
        e.glyph = Some("\u{f0200}");
        if mode {
            e.group = "Saved".into();
        }
        v.push(e);
    }
    if mode && n.radio.enabled {
        for w in n.wifis.iter().filter(|w| n.saved_wifi(&w.ssid).is_none()) {
            let busy = n.busy.get(&w.ssid);
            let lock = if w.secured() { "\u{f033e}  " } else { "" };
            let detail = match busy {
                Some(b) => format!("{b} …"),
                None => format!("{lock}{}", wifi_bars(w.strength)),
            };
            let run = if w.secured() { Run::WifiPassword(w.ssid.clone()) } else { call("network.connect", json!({ "network": w.ssid })) };
            let mut e = Entry::new(Kind::Net, format!("wifi:{}", w.ssid), w.ssid.clone(), detail, run)
                .hay(format!("{} wifi wlan join {}", w.ssid, w.security));
            e.glyph = Some(glyph("wifi", Some(w.strength)));
            e.tag = Some(if w.freq >= 5900 { "6 ghz" } else if w.freq >= 4900 { "5 ghz" } else { "2.4 ghz" });
            e.group = "In range".into();
            v.push(e);
        }
    }
    for (i, e) in v.iter_mut().enumerate() {
        e.order = i as i64;
    }
    v
}

/// Music rows: what plays (Enter stops it), the search state, then the results (Enter plays from
/// there on). The rows above the results never come and go (a result under the pointer stays
/// under it, B-demo #8): the player row is always there, and a search running over shown
/// results is told in their group title.
pub(super) fn music_entries(app: &App) -> Vec<Entry> {
    music::entries(app)
}

pub fn music_changed(app: &mut App) {
    crate::pages::also(app, Mode::Music, music_changed_here);
    music_changed_here(app);
}

/// The player's position moved (a tick a second while playing): an open music page follows.
pub fn music_progress(app: &mut App) {
    crate::pages::also(app, Mode::Music, music_changed_here);
    music_changed_here(app);
}

pub(super) fn music_changed_here(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Music) {
        mode_changed(app);
        crate::card::refresh_soon(app);
    }
}

/// Audio changed (PipeWire): refresh an open audio mode or the card's tile.
pub fn audio_changed(app: &mut App) {
    crate::pages::also(app, Mode::Audio, audio_changed_here);
    audio_changed_here(app);
}

pub(super) fn audio_changed_here(app: &mut App) {
    if !is_open(app) {
        return;
    }
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Audio) {
        mode_changed(app);
    }
    crate::card::refresh_soon(app);
}

/// Network changed: refresh an open network mode.
pub fn network_changed(app: &mut App) {
    crate::pages::also(app, Mode::Network, network_changed_here);
    network_changed_here(app);
}

pub(super) fn network_changed_here(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Network) {
        mode_changed(app);
        crate::card::refresh_soon(app);
    }
}

/// Agent sessions changed (B-189): refresh an open Agents app.
pub fn agents_changed(app: &mut App) {
    crate::pages::also(app, Mode::Agents, agents_changed_here);
    agents_changed_here(app);
}

pub(super) fn agents_changed_here(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Agents) {
        mode_changed(app);
        crate::card::refresh_soon(app);
    }
}

/// Rebuilds the rows of an open live mode, keeping the selection on the same entry.
pub(super) fn mode_changed(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    if !p.mode.live() || p.sub.is_some() || p.secret.is_some() {
        return;
    }
    let sel_key = selected(p).map(|e| e.key.clone());
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    if let (Some(k), Some(p)) = (sel_key, app.ui.pal.open.as_mut())
        && let Some(i) = p.results.iter().position(|e| e.key == k)
    {
        p.sel = i;
        skip_idle(p);
    }
}

/// The browser's bookmarks or history arrived (B-199 step 4b): an open search has them too,
/// keeping the selected row.
pub fn pages_changed(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    if p.mode != Mode::All || p.sub.is_some() || p.secret.is_some() {
        return;
    }
    let sel_key = selected(p).map(|e| e.key.clone());
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    if let (Some(k), Some(p)) = (sel_key, app.ui.pal.open.as_mut())
        && let Some(i) = p.results.iter().position(|e| e.key == k)
    {
        p.sel = i;
    }
    draw(app);
}

/// Bluetooth state changed: refresh an open Bluetooth mode (keeping the selection) or the
/// dashboard's tile.
pub fn bluetooth_changed(app: &mut App) {
    crate::pages::also(app, Mode::Bluetooth, bluetooth_changed_here);
    bluetooth_changed_here(app);
}

pub(super) fn bluetooth_changed_here(app: &mut App) {
    let Some(mode) = app.ui.pal.open.as_ref().map(|p| p.mode) else { return };
    if mode == Mode::Bluetooth && app.ui.pal.open.as_ref().is_some_and(|p| p.sub.is_none()) {
        let sel_key = app.ui.pal.open.as_ref().and_then(|p| selected(p).map(|e| e.key.clone()));
        let base = build_base(app);
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.base = base;
        }
        search(app);
        if let (Some(k), Some(p)) = (sel_key, app.ui.pal.open.as_mut())
            && let Some(i) = p.results.iter().position(|e| e.key == k)
        {
            p.sel = i;
        }
    }
    crate::card::refresh_soon(app);
}

/// Tile text of the network: "Wired", "Home · ▂▄▆·", "Wi-Fi off", "disconnected" (+ VPN).
pub(super) fn network_summary(app: &App) -> (String, bool) {
    let Some(s) = app.core.sysbus.as_ref().map(|s| &s.state) else { return ("unknown".into(), false) };
    let wifi_off = app.core.network.as_ref().is_some_and(|n| n.radio.iface.is_some() && !n.radio.enabled);
    let vpn = s.vpns.iter().any(|v| v.up);
    let (mut text, on) = match &s.net {
        Some(n) if n.connected() => match n.kind {
            crate::sysbus::NetKind::Wifi => (match n.strength {
                Some(st) => format!("{} · {}", n.name, wifi_bars(st)),
                None => n.name.clone(),
            }, true),
            crate::sysbus::NetKind::Wired => ("Wired".to_string(), true),
            _ => (n.name.clone(), true),
        },
        _ if wifi_off => ("Wi-Fi off".to_string(), false),
        _ => ("disconnected".to_string(), false),
    };
    if vpn {
        text.push_str(" · VPN");
    }
    (text, on)
}

/// Entry `i` of the shown list (sub-menu or results).
pub(super) fn entry_at(app: &App, i: usize) -> Option<Entry> {
    let p = app.ui.pal.open.as_ref()?;
    match &p.sub {
        Some(s) => s.items.get(i).cloned(),
        None => p.results.get(i).cloned(),
    }
}

/// Whether row `i` of the audio view has a volume.
pub fn has_level(app: &App, i: usize) -> bool {
    entry_at(app, i).is_some_and(|e| e.level.is_some())
}

/// Runs audio.volume for row `i` (`value` or `delta` in params). True: it changed.
pub(super) fn set_level(app: &mut App, i: usize, set: impl FnOnce(&Entry, &mut serde_json::Value) -> bool) -> bool {
    let Some(e) = entry_at(app, i) else { return false };
    let Some(mut params) = sound_params(&e) else { return false };
    if !set(&e, &mut params) {
        return false;
    }
    let c = Call { name: "audio.volume".into(), params };
    if let Err(err) = actions::run(app, c, false, false, true) {
        set_note(app, err.message, true);
    }
    mode_changed(app);
    true
}

/// Sets row `i`'s volume to the bar position `x` (bar at `bx`, `bw` wide).
pub(super) fn level_at(app: &mut App, i: usize, x: f32, bx: f32, bw: f32) -> bool {
    let pct = (((x - bx) / bw.max(1.0)).clamp(0.0, 1.0) * 100.0).round() as u8;
    set_level(app, i, |e, p| {
        if e.level.is_some_and(|l| l.0 == pct) {
            return false;
        }
        p["value"] = json!(pct);
        true
    })
}

/// A press on a volume bar: selects the row, sets the level there and starts a drag.
pub fn level_press(app: &mut App, i: usize, x: f32, bx: f32, bw: f32) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.area = Area::Main;
        match &mut p.sub {
            Some(s) => s.sel = i,
            None => p.sel = i,
        }
        p.level_drag = Some((i, bx, bw));
    }
    level_at(app, i, x, bx, bw);
    draw(app);
}

pub fn level_dragging(app: &App) -> bool {
    app.ui.pal.open.as_ref().is_some_and(|p| p.level_drag.is_some())
}

/// Pointer moved while a bar is held (the caller repaints, coalesced).
pub fn level_drag_motion(app: &mut App, x: f32) {
    let Some((i, bx, bw)) = app.ui.pal.open.as_ref().and_then(|p| p.level_drag) else { return };
    level_at(app, i, x, bx, bw);
}

pub fn level_drag_end(app: &mut App) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.level_drag = None;
    }
    draw(app);
}

/// Mouse wheel over an audio row: `steps` volume steps up (negative: down).
pub fn level_step(app: &mut App, i: usize, steps: i32) {
    let step = app.core.config.osd.volume_step.max(1) as i32;
    if set_level(app, i, |_, p| {
        p["delta"] = json!(steps * step);
        true
    }) {
        draw(app);
    }
}
