//! Moonlight host (B-183): luneo-stream runs as luneod's child while `[stream] enabled` is on.
//!
//! - Pairing: luneo-stream asks for the PIN the device shows; the panel opens an input for it.
//! - Launch: "Extend" makes a network display (NET-n, [`crate::netdisp`]) for the device, "Mirror"
//!   shows the monitor the user works on; luneo-stream is told which output to stream.
//! - Input from the device goes to the person's seat: a virtual pointer bound to the device's
//!   output (absolute positions land on that display) and a virtual keyboard with the `[input]`
//!   keymap (Moonlight sends key positions).
//! - The stream's end removes its network display (like unplugging a cable).

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;
use std::process::{ChildStdin, Stdio};

use calloop::generic::Generic;
use calloop::{Interest, Mode as CMode, PostAction, RegistrationToken};
use serde_json::{Value as Json, json};
use wayland_client::Proxy;
use wayland_client::protocol::wl_pointer;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;
use xkbcommon::xkb;

use crate::app::{App, GlobalData};

const APP_EXTEND: u64 = 1;

#[derive(Default)]
pub struct State {
    helper: Option<Helper>,
    /// Streams by device id.
    sessions: HashMap<String, Sess>,
    /// The device whose PIN the panel asks for.
    pub pin_for: Option<String>,
    kb: Option<Kb>,
    ptrs: HashMap<String, ZwlrVirtualPointerV1>,
    /// "off", "starting", "on" or why it failed.
    pub status: String,
    /// Paired devices (id, name), as luneo-stream lists them.
    pub devices: Vec<(String, String)>,
    /// The default output before a device's took over (back when the last device ends).
    prev_sink: Option<String>,
    /// avahi-publish-service announcing the host (Moonlight lists it without typing an address).
    mdns: Option<u32>,
}

struct Helper {
    pid: u32,
    stdin: Option<ChildStdin>,
    buf: Vec<u8>,
    token: Option<RegistrationToken>,
}

struct Sess {
    name: String,
    output: String,
    /// A network display made for this stream (removed at its end).
    net: bool,
    /// The game it shows (stream_games.rs).
    game: Option<crate::stream_games::Run>,
    keys: Vec<u32>,
    buttons: Vec<u32>,
    /// Input events from the device (introspect).
    inputs: u64,
    /// The device's sound output (a null sink luneo-rec takes the monitor of); gone with the proxy.
    sink: Option<(String, pipewire::node::Node)>,
}

struct Kb {
    kb: ZwpVirtualKeyboardV1,
    state: xkb::State,
    /// `[input]` the keymap was made from.
    id: String,
}

fn binary() -> PathBuf {
    if let Some(p) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo-stream")))
        && p.exists()
    {
        return p;
    }
    PathBuf::from("luneo-stream")
}

/// luneod start.
pub fn start(app: &mut App) {
    sync(app);
}

/// Follows `[stream] enabled`.
pub fn sync(app: &mut App) {
    let on = app.core.config.stream.enabled;
    let running = app.core.stream.helper.is_some();
    if on && !running {
        if let Err(e) = spawn(app) {
            eprintln!("luneod: {e}");
            app.core.stream.status = e;
        }
    } else if !on && running {
        stop(app);
    } else if !on {
        app.core.stream.status = "off".into();
    }
}

fn spawn(app: &mut App) -> Result<(), String> {
    let mut cmd = crate::spawn::command(binary());
    let host = std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_default();
    cmd.args(["--name", if host.is_empty() { "luneo" } else { &host }]);
    if crate::guest() {
        // A guest never listens on the network.
        cmd.args(["--bind", "127.0.0.1"]);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            // Not our blocked signal mask (calloop blocks SIGTERM …).
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("luneo-stream: {e}"))?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or("luneo-stream: no stdout")?;
    // SAFETY: fcntl on an fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    let token = app
        .handle()
        .insert_source(Generic::new(stdout, Interest::READ, CMode::Level), move |_, out, app: &mut App| {
            let mut chunk = [0u8; 8192];
            loop {
                // SAFETY: read into a local buffer from the fd we own.
                let n = unsafe { libc::read(out.as_fd().as_raw_fd(), chunk.as_mut_ptr() as *mut _, chunk.len()) };
                if n > 0 {
                    if let Some(h) = app.core.stream.helper.as_mut().filter(|h| h.pid == pid) {
                        h.buf.extend_from_slice(&chunk[..n as usize]);
                    }
                    continue;
                }
                lines(app, pid);
                return Ok(if n == 0 { PostAction::Remove } else { PostAction::Continue });
            }
        })
        .map_err(|e| format!("luneo-stream output: {e}"))?;
    let _ = crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, code| exited(app, pid, code))));
    app.core.stream.helper = Some(Helper { pid, stdin, buf: Vec::new(), token: Some(token) });
    app.core.stream.status = "starting".into();
    Ok(())
}

fn stop(app: &mut App) {
    if let Some(h) = app.core.stream.helper.take() {
        if let Some(t) = h.token {
            app.handle().remove(t);
        }
        // SAFETY: plain kill of our own child.
        unsafe { libc::kill(h.pid as i32, libc::SIGTERM) };
    }
    end_all(app);
    unannounce(app);
    app.core.stream.status = "off".into();
}

/// mDNS: `_nvstream._tcp` through Avahi when it is installed (a guest stays quiet).
fn announce(app: &mut App) {
    if crate::guest() || app.core.stream.mdns.is_some() {
        return;
    }
    let host = std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_default();
    let mut cmd = crate::spawn::command("avahi-publish-service");
    cmd.args([if host.is_empty() { "luneo" } else { &host }, "_nvstream._tcp", "47989"]);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    match cmd.spawn() {
        Ok(child) => {
            let pid = child.id();
            app.core.stream.mdns = Some(pid);
            let _ = crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, _| {
                if app.core.stream.mdns == Some(pid) {
                    app.core.stream.mdns = None;
                }
            })));
        }
        // No Avahi: devices add the host by its address.
        Err(e) => eprintln!("luneod: avahi-publish-service: {e}"),
    }
}

fn unannounce(app: &mut App) {
    if let Some(pid) = app.core.stream.mdns.take() {
        // SAFETY: plain kill of our own child.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    }
}

fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    if app.core.stream.helper.as_ref().is_none_or(|h| h.pid != pid) {
        return;
    }
    lines(app, pid);
    app.core.stream.helper = None;
    end_all(app);
    unannounce(app);
    let why = format!("luneo-stream ended ({})", code.map_or("signal".into(), |c| format!("exit {c}")));
    eprintln!("luneod: {why}");
    app.core.stream.status = why;
}

fn send(app: &mut App, cmd: Json) {
    let Some(s) = app.core.stream.helper.as_mut().and_then(|h| h.stdin.as_mut()) else { return };
    let mut line = cmd.to_string();
    line.push('\n');
    // Short lines into a pipe luneo-stream reads all the time: a blocking write is fine.
    if let Err(e) = s.write_all(line.as_bytes()) {
        eprintln!("luneod: luneo-stream command: {e}");
    }
}

fn lines(app: &mut App, pid: u32) {
    loop {
        let Some(h) = app.core.stream.helper.as_mut().filter(|h| h.pid == pid) else { return };
        let Some(nl) = h.buf.iter().position(|&b| b == b'\n') else { return };
        let line: Vec<u8> = h.buf.drain(..=nl).collect();
        let Ok(ev) = serde_json::from_slice::<Json>(&line) else { continue };
        event(app, &ev);
    }
}

fn event(app: &mut App, ev: &Json) {
    let s = |k: &str| ev[k].as_str().unwrap_or("").to_string();
    match ev["event"].as_str().unwrap_or("") {
        "ready" => {
            app.core.stream.status = "on".into();
            announce(app);
            send_games(app);
        }
        // A device read the app list: the next one has the games installed since.
        "applist" => send_games(app),
        "failed" => app.core.stream.status = s("reason"),
        "pin" => {
            let name = s("device");
            app.core.stream.pin_for = Some(name.clone());
            crate::palette::open(app, None);
            crate::palette::ask_stream_pin(app, &name);
        }
        "paired" => toast(app, &format!("{} is paired", s("name")), "It can show this desktop through Moonlight now."),
        "pair_failed" => {
            app.core.stream.pin_for = None;
            crate::palette::stream_pin_gone(app);
            toast(app, &format!("Pairing with {} failed", s("name")), &s("reason"));
        }
        "devices" => {
            let list = ev["list"].as_array().cloned().unwrap_or_default();
            app.core.stream.devices = list
                .iter()
                .map(|d| (d["id"].as_str().unwrap_or("").to_string(), d["name"].as_str().unwrap_or("").to_string()))
                .collect();
        }
        "launch" => launch(app, ev),
        "input" => input(app, ev),
        "ended" => {
            if ev["quit"].as_bool() == Some(true) {
                quit_game(app, &s("device"));
            }
            ended(app, &s("device"));
        }
        "error" => eprintln!("luneod: stream for {}: {}", s("device"), s("reason")),
        // Once per host run: /dev/uinput isn't open to the user (docs/system-requirements.md).
        "pads_unavailable" => toast(
            app,
            "Gamepads from Moonlight don't work",
            &format!("luneo needs /dev/uinput (package steam-devices or game-devices-udev). {}", s("reason")),
        ),
        e => eprintln!("luneod: luneo-stream event {e:?}"),
    }
    if ev["event"] != "input" {
        // Setup → Network displays shows status, devices and streams.
        crate::card::refresh(app);
    }
}

/// Forgets a paired device (its stream ends; it must pair again).
pub fn unpair(app: &mut App, id: &str) {
    send(app, json!({"cmd": "unpair", "id": id}));
}

/// Whether a device is streaming now.
pub fn streaming(app: &App, id: &str) -> Option<String> {
    app.core.stream.sessions.get(id).map(|s| s.output.clone())
}

/// The host's IPv4 addresses a device can reach (no loopback): LAN and Tailscale.
pub fn addresses() -> Vec<String> {
    let mut v = Vec::new();
    let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a list we walk read-only and free once.
    unsafe {
        if libc::getifaddrs(&mut ifa) != 0 {
            return v;
        }
        let mut p = ifa;
        while !p.is_null() {
            let a = (*p).ifa_addr;
            if !a.is_null() && (*a).sa_family as i32 == libc::AF_INET {
                let sin = &*(a as *const libc::sockaddr_in);
                let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if !ip.is_loopback() && !v.contains(&ip.to_string()) {
                    v.push(ip.to_string());
                }
            }
            p = (*p).ifa_next;
        }
        libc::freeifaddrs(ifa);
    }
    v
}

/// The PIN typed in the panel (empty: refused).
pub fn pin(app: &mut App, pin: &str) {
    app.core.stream.pin_for = None;
    let digits: String = pin.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        send(app, json!({"cmd": "pin_refuse"}));
    } else {
        send(app, json!({"cmd": "pin", "pin": digits}));
    }
}

fn toast(app: &mut App, summary: &str, body: &str) {
    let req = crate::notify::Request {
        app: "Moonlight".into(),
        summary: summary.into(),
        body: crate::notify::markup::escape(body),
        icon: "video-display".into(),
        tag: Some(format!("luneo-stream-{summary}")),
        timeout: 4000,
        ..Default::default()
    };
    crate::notify::notify(app, req);
}

/// Scale for a network display by its height (the device's own size is unknown; the user's
/// choice in the arrangement is kept per device by luneo-wm).
fn scale_for(height: i32) -> f64 {
    match height {
        h if h >= 2000 => 2.0,
        h if h >= 1400 => 1.5,
        _ => 1.0,
    }
}

fn launch(app: &mut App, ev: &Json) {
    let device = ev["device"].as_str().unwrap_or("").to_string();
    let name = ev["name"].as_str().unwrap_or("").to_string();
    end(app, &device, false);
    let (w, h, fps) = (ev["width"].as_i64().unwrap_or(1920) as i32, ev["height"].as_i64().unwrap_or(1080) as i32, ev["fps"].as_i64().unwrap_or(60) as i32);
    let app_id = ev["app"].as_u64().unwrap_or(0) as u32;
    let game = app_id >= crate::stream_games::DESKTOP_BASE;
    let (output, net) = if app_id as u64 == APP_EXTEND || game {
        let taken: Vec<String> = app.core.stream.sessions.values().filter(|s| s.net).map(|s| s.output.clone()).collect();
        let Some(out) = (1..=4).map(crate::netdisp::name_of).find(|n| !taken.contains(n)) else {
            send(app, json!({"cmd": "stop", "device": device}));
            return toast(app, "No network display left", "luneo shows at most four network displays.");
        };
        if let Err(e) = crate::netdisp::add(app, &out, (w, h, fps * 1000), scale_for(h), &device) {
            send(app, json!({"cmd": "stop", "device": device}));
            return toast(app, &format!("{name} cannot extend the desktop"), &e);
        }
        (out, true)
    } else {
        let Some(out) = crate::wmc::active_output(app) else {
            send(app, json!({"cmd": "stop", "device": device}));
            return;
        };
        (out, false)
    };
    eprintln!("luneod: {name} shows {output}");
    app.core.stream.sessions.insert(device.clone(), Sess { name, output: output.clone(), net, keys: Vec::new(), buttons: Vec::new(), inputs: 0, sink: None, game: None });
    let sink = make_sink(app, &device);
    if let Some(s) = app.core.stream.sessions.get_mut(&device) {
        s.sink = sink;
    }
    if game {
        match crate::stream_games::start(app, app_id, &device) {
            Ok(run) => {
                if let Some(s) = app.core.stream.sessions.get_mut(&device) {
                    s.game = Some(run);
                }
            }
            Err(e) => {
                toast(app, "The game didn't start", &e);
                send(app, json!({"cmd": "stop", "device": device}));
                return;
            }
        }
    }
    // luneo-rec looks output and sink up by name: told once luneod sees both announced.
    when_output(app, device, output, 40);
}

/// The device's sound output: a PipeWire null sink named after it.
fn make_sink(app: &mut App, device: &str) -> Option<(String, pipewire::node::Node)> {
    let name = app.core.stream.sessions.get(device)?.name.clone();
    let audio = app.core.audio.as_ref()?;
    let node_name = format!("luneo-stream-{device}");
    let props = pipewire::properties::properties! {
        "factory.name" => "support.null-audio-sink",
        "node.name" => node_name.as_str(),
        "node.description" => format!("{name} (Moonlight)").as_str(),
        "media.class" => "Audio/Sink",
        "audio.position" => "FL,FR",
        "object.linger" => "false",
        "monitor.channel-volumes" => "true",
        // Never chosen by WirePlumber on its own: luneod makes it the default explicitly.
        "priority.session" => "0",
        "priority.driver" => "0",
    };
    match audio.core().create_object::<pipewire::node::Node>("adapter", &props) {
        Ok(n) => Some((node_name, n)),
        Err(e) => {
            eprintln!("luneod: sound output for {name}: {e}");
            None
        }
    }
}

/// Makes the device's sink the default output (not on a guest: the real default stays).
fn take_default(app: &mut App, sink: &str) {
    if crate::guest() {
        return;
    }
    let Some(audio) = app.core.audio.as_mut() else { return };
    let cur = audio.default_output();
    if cur.as_deref().is_some_and(|c| !c.starts_with("luneo-stream-")) {
        app.core.stream.prev_sink = cur;
    }
    if let Err(e) = audio.set_default_output(sink) {
        eprintln!("luneod: default output {sink}: {e}");
    }
}

/// A device's sink goes: the default goes back to another device's, else to the one before.
fn give_back_default(app: &mut App, sink: &str) {
    if crate::guest() {
        return;
    }
    let other = app.core.stream.sessions.values().find_map(|s| s.sink.as_ref().map(|(n, _)| n.clone()));
    let back = other.or_else(|| app.core.stream.prev_sink.clone());
    let Some(audio) = app.core.audio.as_mut() else { return };
    if audio.default_output().as_deref() != Some(sink) {
        return;
    }
    if let Some(b) = back
        && let Err(e) = audio.set_default_output(&b)
    {
        eprintln!("luneod: default output back to {b}: {e}");
    }
    if app.core.stream.sessions.is_empty() {
        app.core.stream.prev_sink = None;
    }
}

fn when_output(app: &mut App, device: String, output: String, tries: u32) {
    let Some(s) = app.core.stream.sessions.get(&device).filter(|s| s.output == output) else { return };
    let sink = s.sink.as_ref().map(|(n, _)| n.clone());
    let sink_ready = sink.as_ref().is_none_or(|n| app.core.audio.as_ref().is_some_and(|a| a.outputs().iter().any(|o| o.name == *n)));
    if app.output_by_name(&output).is_some() && sink_ready {
        if let Some(n) = &sink {
            take_default(app, n);
        }
        return send(app, json!({"cmd": "display", "device": device, "output": output, "sink": sink}));
    }
    if tries == 0 {
        if app.output_by_name(&output).is_some() {
            // No sound output came: the picture goes alone.
            eprintln!("luneod: no sound output for {device}");
            return send(app, json!({"cmd": "display", "device": device, "output": output}));
        }
        eprintln!("luneod: {output} did not appear");
        send(app, json!({"cmd": "stop", "device": device}));
        return;
    }
    let _ = crate::capture::control::later(app, std::time::Duration::from_millis(50), move |app| when_output(app, device, output, tries - 1));
}

fn ended(app: &mut App, device: &str) {
    end(app, device, true);
}

fn end(app: &mut App, device: &str, say: bool) {
    let Some(mut s) = app.core.stream.sessions.remove(device) else { return };
    release(app, &s);
    if let Some((name, node)) = s.sink.take() {
        give_back_default(app, &name);
        // The proxy's end removes the sink (object.linger off).
        drop(node);
    }
    if s.net {
        if let Err(e) = crate::netdisp::remove(app, &s.output) {
            eprintln!("luneod: {e}");
        }
        app.core.stream.ptrs.remove(&s.output);
    }
    if say {
        eprintln!("luneod: {} stopped showing {}", s.name, s.output);
    }
}

fn end_all(app: &mut App) {
    let devices: Vec<String> = app.core.stream.sessions.keys().cloned().collect();
    for d in devices {
        end(app, &d, true);
    }
}

/// Keys and buttons the device still held when its stream ended.
fn release(app: &mut App, s: &Sess) {
    let t = crate::capture::control::now_ms();
    for &k in &s.keys {
        key(app, k, false, t);
    }
    if let Some(p) = app.core.stream.ptrs.get(&s.output).cloned() {
        for &b in &s.buttons {
            p.button(t, b, wl_pointer::ButtonState::Released);
        }
        p.frame();
    }
    app.flush_wayland();
}

fn keyboard(app: &mut App) -> Option<(ZwpVirtualKeyboardV1, &mut xkb::State)> {
    let i = &app.core.config.input;
    let id = format!("{}|{}|{}", i.kb_layout, i.kb_variant, i.kb_options);
    if app.core.stream.kb.as_ref().is_none_or(|k| k.id != id) {
        let (layout, variant, options) = (i.kb_layout.clone(), i.kb_variant.clone(), i.kb_options.clone());
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let opts = (!options.is_empty()).then_some(options);
        let Some(km) = xkb::Keymap::new_from_names(&ctx, "", "", &layout, &variant, opts, xkb::KEYMAP_COMPILE_NO_FLAGS) else {
            eprintln!("luneod: cannot compile keymap {layout} {variant}");
            return None;
        };
        let text = km.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        let kb = match app.core.stream.kb.take() {
            Some(k) => k.kb,
            None => {
                let (_, mgr) = crate::capture::control::managers(app);
                let seat = app.seat().cloned()?;
                mgr?.create_virtual_keyboard(&seat, &app.qh(), GlobalData)
            }
        };
        let fd = crate::capture::control::keymap_fd(&text).ok()?;
        kb.keymap(1 /* xkb_v1 */, fd.as_fd(), text.len() as u32 + 1);
        app.core.stream.kb = Some(Kb { kb, state: xkb::State::new(&km), id });
    }
    let k = app.core.stream.kb.as_mut()?;
    Some((k.kb.clone(), &mut k.state))
}

fn key(app: &mut App, code: u32, down: bool, t: u32) {
    let Some((kb, st)) = keyboard(app) else { return };
    st.update_key(xkb::Keycode::new(code + 8), if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up });
    let mods = |c| st.serialize_mods(c);
    let (dep, lat, lock) = (mods(xkb::STATE_MODS_DEPRESSED), mods(xkb::STATE_MODS_LATCHED), mods(xkb::STATE_MODS_LOCKED));
    let group = st.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
    kb.key(t, code, if down { 1 } else { 0 });
    kb.modifiers(dep, lat, lock, group);
}

fn pointer(app: &mut App, output: &str) -> Option<ZwlrVirtualPointerV1> {
    if let Some(p) = app.core.stream.ptrs.get(output) {
        return Some(p.clone());
    }
    let (mgr, _) = crate::capture::control::managers(app);
    let mgr = mgr.filter(|m| m.version() >= 2)?;
    let seat = app.seat().cloned()?;
    let o = app.output_by_name(output)?;
    let p = mgr.create_virtual_pointer_with_output(Some(&seat), Some(&o), &app.qh(), GlobalData);
    app.core.stream.ptrs.insert(output.to_string(), p.clone());
    Some(p)
}

/// Moonlight's buttons (1 left, 2 middle, 3 right, 4 back, 5 forward) as evdev codes.
fn evdev_button(b: u64) -> Option<u32> {
    Some(match b {
        1 => 0x110,
        2 => 0x112,
        3 => 0x111,
        4 => 0x113,
        5 => 0x114,
        _ => return None,
    })
}

fn input(app: &mut App, ev: &Json) {
    let device = ev["device"].as_str().unwrap_or("");
    let Some(s) = app.core.stream.sessions.get_mut(device) else { return };
    s.inputs += 1;
    let output = s.output.clone();
    let t = crate::capture::control::now_ms();
    match ev["kind"].as_str().unwrap_or("") {
        "key" => {
            let (code, down) = (ev["code"].as_u64().unwrap_or(0) as u32, ev["down"].as_bool().unwrap_or(false));
            if let Some(s) = app.core.stream.sessions.get_mut(device) {
                s.keys.retain(|&k| k != code);
                if down {
                    s.keys.push(code);
                }
            }
            key(app, code, down, t);
        }
        "rel" => {
            let Some(p) = pointer(app, &output) else { return };
            p.motion(t, ev["dx"].as_f64().unwrap_or(0.0), ev["dy"].as_f64().unwrap_or(0.0));
            p.frame();
        }
        "abs" => {
            let Some(p) = pointer(app, &output) else { return };
            let Some(o) = crate::capture::outputs(app).into_iter().find(|o| o.name == output) else { return };
            let (ew, eh) = ((o.w * o.scale).round().max(1.0) as u32, (o.h * o.scale).round().max(1.0) as u32);
            let x = (ev["x"].as_f64().unwrap_or(0.0) * ew as f64).round() as u32;
            let y = (ev["y"].as_f64().unwrap_or(0.0) * eh as f64).round() as u32;
            p.motion_absolute(t, x.min(ew - 1), y.min(eh - 1), ew, eh);
            p.frame();
        }
        "button" => {
            let Some(b) = evdev_button(ev["button"].as_u64().unwrap_or(0)) else { return };
            let down = ev["down"].as_bool().unwrap_or(false);
            if let Some(s) = app.core.stream.sessions.get_mut(device) {
                s.buttons.retain(|&x| x != b);
                if down {
                    s.buttons.push(b);
                }
            }
            let Some(p) = pointer(app, &output) else { return };
            p.button(t, b, if down { wl_pointer::ButtonState::Pressed } else { wl_pointer::ButtonState::Released });
            p.frame();
        }
        "scroll" => {
            let Some(p) = pointer(app, &output) else { return };
            p.axis_source(wl_pointer::AxisSource::Wheel);
            for (axis, v) in [(wl_pointer::Axis::VerticalScroll, ev["dy"].as_i64()), (wl_pointer::Axis::HorizontalScroll, ev["dx"].as_i64())] {
                let v = v.unwrap_or(0);
                if v != 0 {
                    // 120 per notch; one notch scrolls 15 like a wheel.
                    p.axis_discrete(t, axis, v as f64 * 15.0 / 120.0, (v / 120) as i32);
                }
            }
            p.frame();
        }
        "touch" => {
            // Fractions of the picture → logical px of the device's display (Mirror shows
            // another monitor scaled: no touch there).
            if !app.core.stream.sessions.get(device).is_some_and(|s| s.net) {
                return;
            }
            let Some(o) = crate::capture::outputs(app).into_iter().find(|o| o.name == output) else { return };
            let (x, y) = (ev["x"].as_f64().unwrap_or(0.0) * o.w, ev["y"].as_f64().unwrap_or(0.0) * o.h);
            let (kind, id) = (ev["touch"].as_u64().unwrap_or(9) as u32, ev["id"].as_u64().unwrap_or(0) as u32);
            if let Err(e) = crate::netdisp::touch(app, &output, kind, id, x, y) {
                eprintln!("luneod: stream touch: {e}");
            }
        }
        "text" => {
            // On-screen keyboards of phones and TVs send text (≤ 32 bytes a packet), typed into
            // the focused window like dictation.
            let text = ev["text"].as_str().unwrap_or("");
            if !text.is_empty() && let Err(e) = crate::capture::control::type_focused(app, text) {
                eprintln!("luneod: stream text: {e}");
            }
        }
        _ => return,
    }
    app.flush_wayland();
}

/// The device quit its game: the game's windows close (else they would land on another monitor).
fn quit_game(app: &mut App, device: &str) {
    let Some(run) = app.core.stream.sessions.get(device).and_then(|s| s.game.as_ref()) else { return };
    let ids = crate::stream_games::windows(app, run, device);
    let Some(wm) = app.core.wm.wm.clone() else { return };
    for id in ids {
        wm.close_window(id);
    }
    app.flush_wayland();
}

fn send_games(app: &mut App) {
    let games = crate::stream_games::list(app);
    send(app, crate::stream_games::command(&games));
}

/// luneo-wm's windows changed: games go to their device's display; a stream whose game is gone
/// ends.
pub fn games_sync(app: &mut App) {
    if !app.core.stream.sessions.values().any(|s| s.game.is_some()) {
        return;
    }
    let mut sessions = std::mem::take(&mut app.core.stream.sessions);
    let mut runs: Vec<(String, String, &mut crate::stream_games::Run)> =
        sessions.iter_mut().filter_map(|(d, s)| Some((d.clone(), s.output.clone(), s.game.as_mut()?))).collect();
    let ended = crate::stream_games::sync(app, &mut runs);
    let waiting = runs.iter().any(|r| crate::stream_games::waiting(r.2));
    drop(runs);
    // Sessions that started meanwhile (none: sync doesn't launch) would be lost: merge back.
    let newer = std::mem::replace(&mut app.core.stream.sessions, sessions);
    app.core.stream.sessions.extend(newer);
    for d in ended {
        eprintln!("luneod: the game on {d}'s display ended");
        if let Some(s) = app.core.stream.sessions.get_mut(&d) {
            s.game = None;
        }
        send(app, json!({"cmd": "stop", "device": d}));
    }
    if waiting {
        let _ = crate::capture::control::later(app, std::time::Duration::from_millis(5200), games_sync);
    }
}

/// For `luneo introspect`.
pub fn state(app: &App) -> Json {
    let st = &app.core.stream;
    json!({
        "enabled": app.core.config.stream.enabled,
        "status": st.status,
        "pin_for": st.pin_for,
        "devices": st.devices.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "sessions": st.sessions.iter().map(|(d, s)| json!({"device": d, "name": s.name, "output": s.output, "network_display": s.net, "inputs": s.inputs})).collect::<Vec<_>>(),
    })
}
