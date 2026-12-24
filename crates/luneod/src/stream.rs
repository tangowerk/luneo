//! Network displays (`apps/stream`, B-183): what of them only luneod can do. The Moonlight host is the app's service,
//! luneo-stream; it runs as luneod's child while the app is on (luneo-wm lets only luneod's own children capture), and that
//! pipe is the only way to these things (its lines: apps/stream/host/src/host.rs):
//! - A display for a device: a network display (NET-n, [`crate::netdisp`]) or the monitor the user works on.
//! - Input from the device goes to the person's seat: a virtual pointer bound to the device's output (absolute positions land
//!   on that display) and a virtual keyboard with the `[input]` keymap (Moonlight sends key positions).
//! - Windows of a game go to its device's display (follow.rs).
//! - The stream's end removes its network display (like unplugging a cable).

mod follow;

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::process::{ChildStdin, Stdio};
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, Mode as CMode, PostAction, RegistrationToken};
use serde_json::{Value as Json, json};
use wayland_client::Proxy;
use wayland_client::protocol::wl_pointer;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;
use xkbcommon::xkb;

use crate::app::{App, GlobalData};

/// The app's id.
const ID: &str = "stream";
const SERVICE: &str = "luneo-stream";

#[derive(Default)]
pub struct State {
    helper: Option<Helper>,
    /// Streams by device id.
    sessions: HashMap<String, Sess>,
    kb: Option<Kb>,
    ptrs: HashMap<String, ZwlrVirtualPointerV1>,
}

struct Helper {
    pid: u32,
    since: Instant,
    stdin: Option<ChildStdin>,
    buf: Vec<u8>,
    token: Option<RegistrationToken>,
}

struct Sess {
    name: String,
    output: String,
    /// A network display made for this stream (removed at its end).
    net: bool,
    /// The game it shows.
    game: Option<follow::Follow>,
    keys: Vec<u32>,
    buttons: Vec<u32>,
    /// Input events from the device (introspect).
    inputs: u64,
}

struct Kb {
    kb: ZwpVirtualKeyboardV1,
    state: xkb::State,
    /// `[input]` the keymap was made from.
    id: String,
}

/// The app was switched on or off.
pub fn sync(app: &mut App) {
    let running = app.core.stream.helper.is_some();
    if !crate::optional::is_on(ID) {
        if running {
            stop(app);
        }
    } else if !running && let Err(e) = spawn(app) {
        eprintln!("luneod: {e}");
        again(app, Duration::from_secs(60));
    }
}

/// Starts it once more after `wait`, if it is still wanted.
fn again(app: &mut App, wait: Duration) {
    let _ = crate::capture::control::later(app, wait, sync);
}

fn spawn(app: &mut App) -> Result<(), String> {
    let mut cmd = crate::spawn::command(luneo_proto::apps::program(SERVICE));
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
    app.core.stream.helper = Some(Helper { pid, since: Instant::now(), stdin, buf: Vec::new(), token: Some(token) });
    Ok(())
}

fn stop(app: &mut App) {
    if let Some(h) = app.core.stream.helper.take() {
        if let Some(t) = h.token {
            app.handle().remove(t);
        }
        // SAFETY: plain kill of our own child; it puts the default sound output back.
        unsafe { libc::kill(h.pid as i32, libc::SIGTERM) };
    }
    crate::approve::pin_gone(app);
    end_all(app);
}

fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    let Some(h) = app.core.stream.helper.as_ref().filter(|h| h.pid == pid) else { return };
    let ran = h.since.elapsed();
    lines(app, pid);
    app.core.stream.helper = None;
    crate::approve::pin_gone(app);
    end_all(app);
    eprintln!("luneod: {SERVICE} ended ({})", code.map_or("signal".into(), |c| format!("exit {c}")));
    // One that can't start (a port is taken) says why in Setup and is tried again now and then.
    again(app, Duration::from_secs(if ran > Duration::from_secs(30) { 2 } else { 60 }));
}

/// A line for the service; it hears nothing while it isn't there.
pub fn send(app: &mut App, cmd: Json) {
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
        "input" => input(app, ev),
        "publish" | "toast" => crate::optional::said(app, ID, ev),
        "ask" => crate::approve::ask_pin(app, s("device"), Duration::from_secs(ev["wait"].as_u64().unwrap_or(300))),
        "ask_gone" => crate::approve::pin_gone(app),
        "display" => display(app, ev),
        "follow" => {
            let ids = ev["app_ids"].as_array().into_iter().flatten().filter_map(Json::as_str).map(String::from).collect();
            if let Some(d) = app.core.stream.sessions.get_mut(&s("device")) {
                d.game = Some(follow::Follow::new(s("env"), ids));
            }
        }
        "run" => {
            if app.core.stream.sessions.contains_key(&s("device"))
                && let Err(e) = crate::ui::exec_app(app, &s("line"), ev["id"].as_str())
            {
                send(app, json!({"cmd": "stop", "device": s("device"), "title": "The game didn't start", "body": e}));
            }
        }
        "end" => {
            if ev["quit"] == true {
                quit_game(app, &s("device"));
            }
            end(app, &s("device"), true);
        }
        e => eprintln!("luneod: {SERVICE}: event {e:?}"),
    }
}

/// The PIN typed in the popup (None: refused).
pub fn answer(app: &mut App, text: Option<&str>) {
    send(app, json!({"cmd": "answer", "text": text}));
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

fn display(app: &mut App, ev: &Json) {
    let device = ev["device"].as_str().unwrap_or("").to_string();
    let name = ev["name"].as_str().unwrap_or("").to_string();
    end(app, &device, false);
    let no = |app: &mut App, title: &str, body: &str| send(app, json!({"cmd": "stop", "device": device, "title": title, "body": body}));
    let num = |k: &str, d: i64| ev[k].as_i64().unwrap_or(d) as i32;
    let (w, h, fps) = (num("width", 1920), num("height", 1080), num("fps", 60));
    let net = ev["mirror"] != true;
    let output = if net {
        let taken: Vec<String> = app.core.stream.sessions.values().filter(|s| s.net).map(|s| s.output.clone()).collect();
        let Some(out) = (1..=4).map(crate::netdisp::name_of).find(|n| !taken.contains(n)) else {
            return no(app, "No network display left", "luneo shows at most four network displays.");
        };
        if let Err(e) = crate::netdisp::add(app, &out, (w, h, fps * 1000), scale_for(h), &device) {
            return no(app, &format!("{name} cannot extend the desktop"), &e);
        }
        out
    } else {
        let Some(out) = crate::wmc::active_output(app) else { return no(app, &format!("{name} cannot mirror the desktop"), "There is no monitor.") };
        out
    };
    eprintln!("luneod: {name} shows {output}");
    app.core.stream.sessions.insert(device.clone(), Sess { name, output: output.clone(), net, keys: Vec::new(), buttons: Vec::new(), inputs: 0, game: None });
    // luneo-rec looks the output up by name: told once luneod sees it announced.
    when_output(app, device, output, 40);
}

fn when_output(app: &mut App, device: String, output: String, tries: u32) {
    if app.core.stream.sessions.get(&device).is_none_or(|s| s.output != output) {
        return;
    }
    if app.output_by_name(&output).is_some() {
        return send(app, json!({"cmd": "display", "device": device, "output": output}));
    }
    if tries == 0 {
        eprintln!("luneod: {output} did not appear");
        return send(app, json!({"cmd": "stop", "device": device}));
    }
    let _ = crate::capture::control::later(app, Duration::from_millis(50), move |app| when_output(app, device, output, tries - 1));
}

fn end(app: &mut App, device: &str, say: bool) {
    let Some(s) = app.core.stream.sessions.remove(device) else { return };
    release(app, &s);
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
    let Some(f) = app.core.stream.sessions.get(device).and_then(|s| s.game.as_ref()) else { return };
    let ids = f.windows(app);
    let Some(wm) = app.core.wm.wm.clone() else { return };
    for id in ids {
        wm.close_window(id);
    }
    app.flush_wayland();
}

/// luneo-wm's windows changed: a game's go to its device's display; the stream of one that is gone ends.
pub fn windows_changed(app: &mut App) {
    let devices: Vec<String> = app.core.stream.sessions.iter().filter(|(_, s)| s.game.is_some()).map(|(d, _)| d.clone()).collect();
    let mut waiting = false;
    for d in devices {
        let Some((mut f, output)) = app.core.stream.sessions.get_mut(&d).and_then(|s| Some((s.game.take()?, s.output.clone()))) else { continue };
        if f.place(app, &output) {
            eprintln!("luneod: the game on {output} ended");
            send(app, json!({"cmd": "stop", "device": d}));
            continue;
        }
        waiting |= f.waits();
        if let Some(s) = app.core.stream.sessions.get_mut(&d) {
            s.game = Some(f);
        }
    }
    if waiting {
        let _ = crate::capture::control::later(app, follow::GRACE + Duration::from_millis(200), windows_changed);
    }
}

/// For `luneo introspect`.
pub fn state(app: &App) -> Json {
    let st = &app.core.stream;
    json!({
        "enabled": crate::optional::is_on(ID),
        "service": st.helper.is_some(),
        "sessions": st.sessions.iter().map(|(d, s)| json!({"device": d, "name": s.name, "output": s.output, "network_display": s.net, "inputs": s.inputs})).collect::<Vec<_>>(),
    })
}
