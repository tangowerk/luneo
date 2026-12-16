//! `luneo-wm msg`: a small client of luneo_wm_v1 for scripts and tests. Reads the
//! state as JSON, sends requests, and moves a virtual pointer.

use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_output, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

#[allow(non_upper_case_globals, non_camel_case_types, unused_imports, missing_docs, dead_code, clippy::all)]
pub mod client {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../protocols/luneo-wm-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../../protocols/luneo-wm-v1.xml");
}

use client::luneo_wm_v1::{self, LuneoWmV1};

const HELP: &str = "usage: luneo-wm msg [--wait] COMMAND

  state                 islands, windows, focus, camera as JSON (default)
  watch                 print every event as a JSON line
  focus ID | close ID   focus / close a window
  move ID ISLAND        put a window on the island of that name
  island-output ID OUTPUT  move an island to a monitor (ID 0: the focused one; connector or desc:…)
  go l|r|u|d|next|prev|N
  swap l|r|u|d          move the focused window one place
  map 0|1|2             close / open / toggle the map
  size W H              island window size (0 0: default)
  float ID 0|1|2        window back on its island / floating / toggle (ID 0: focused)
  fullscreen ID 0|1|2   fullscreen off / on / toggle (ID 0: focused)
  layout ISLAND islands|grid|toggle   an island's layout (ISLAND 0: the camera's)
  bind-button ID MODS BUTTON move|resize   a pointer binding (MODS as XKB bits, 64 Super)
  mods MODS             hold modifiers for pointer bindings (tests; 0 lets go)
  pointer X Y           move the pointer (px of the screen layout: outputs side by side)
  rel DX DY [N]         relative motion like a mouse, N steps of DX DY (pointer constraints, games)
  click X Y [right|middle]  a click (default: left)
  drag X1 Y1 X2 Y2 [MS] [right] [super] [mid:float|mid:fullscreen|mid:map]
                        press, move in steps, release (super: Super held; mid: toggle the
                        focused window's floating/fullscreen or open the map halfway)
  scroll X Y DY         scroll at a point (DY > 0: down)
  key 'SUPER + W'       act as if the keys were pressed (luneo-wm's keys, bindings);
                        the key: an XKB keysym name or code:N (XKB keycode)
  try-bind 'SUPER + W' [FLAGS]  bind the keys for this client (set_bind_flags FLAGS, 8:
                        release), press them as `key` does, print the binding events it heard
  maximize ID 0|1|2     maximized off / on / toggle on a grid island (ID 0: focused)
  disable-output NAME 1|0 [S]  turn an output off / back on for S seconds (the override ends
                        when this client goes; luneod's only, or any client in a debug test guest),
                        printing the events meanwhile
  minimize ID 0|1|2     restore / minimize / toggle (ID 0: focused)
  geometry ID X Y W H   move and size a floating window (world px; W H 0 0: keep the size)
  where                 where the pointer is (query_pointer): output, screen layout, world
  zoom NAME|'' FACTOR    desktop zoom around the pointer (1: off; '': the pointer's output;
                        luneod's only, or any client in a debug test guest)
  focus-quiet ID        focus as an agent (no flight when on screen, tokens stay good)
                        (minimize, geometry, where, focus-quiet: luneod's only, or any client in a
                        debug test guest with its windows switch, scripts/wm-guest.sh)
  virtual-output NAME WxH [--scale S] [--app-id A] [--ready FILE] [--pid P]… [--exec CMD…]
                        an output nobody sees (NAME: LUNEO-TEST-…); windows of process P (and its
                        children) or of CMD (run as a child, the output ends with it) go there,
                        with app_id A only if given; held until this client ends (kill it to
                        remove the output); --ready writes NAME to FILE once it exists (luneod's only, or any client in a debug
                        test guest with its virtual-output switch, scripts/wm-guest.sh)
  vout-click NAME X Y [right]  a click on virtual output NAME (physical px) through its test seat
  vout-type NAME TEXT [--anyway]  type TEXT into virtual output NAME's focused window (a newline
                        is Return) once keyboard_routed (v13) says ok; --anyway types after a
                        refused route too (luneo-wm must drop those keys, A-16)
                        (vout-*: a virtual pointer bound to the output and a virtual keyboard
                        routed there, luneo_wm_v1 v11; luneod's only, or any client in a debug
                        test guest with its virtual-output and keyboard switches)
  seats [S]             bind every wl_seat announced (as GTK does) for S seconds, print their
                        names; fails if the connection dies (test seats must stay unannounced)
  vout-layer NAME WxH [--no-seats] [--hold S]  a virtual output with a layer surface of this
                        client on it (show_test_seats unless --no-seats); prints the input it gets
                        per seat; a second client's layer surface there must be closed (A-15)
  vout-claims NAME N    a virtual output, N short-lived claimed children one after another, then
                        two refused claims; prints every claim_done (luneo_wm_v1 v12)
  capture [--key 'SUPER + 1'] [--cancel MS]  wait for the next key combination (capture_next_key):
                        print it as JSON (keysym 0: none came in 10 s, or a lock); --key sends it
                        as `key` does, --cancel MS ends the capture after MS ms (luneod's only, or
                        any client in a debug test guest with its keys switch, scripts/wm-guest.sh)

--wait: after the command, wait until the camera rests (max 3 s), then print the state.";

#[derive(Default, Clone)]
struct Island {
    id: u32,
    name: String,
    index: u32,
    layout: String,
    /// v15: the output it lies on, its home, guest, slot and whether that is the active monitor.
    output: String,
    home: String,
    guest: bool,
    slot: u32,
    active: bool,
}

#[derive(Default, Clone)]
struct Window {
    id: u32,
    app_id: String,
    title: String,
    pid: i32,
    island: u32,
    place: (i32, i32, i32, i32),
    floating: bool,
    fullscreen: bool,
    urgent: bool,
    /// window_flags (v7): 1 floating, 2 fullscreen, 4 maximized, 8 minimized, 16 game.
    flags: u32,
    /// window_handle (v16): what apps pass to the portals as its parent_window.
    handles: Vec<String>,
}

#[derive(Default)]
struct State {
    wm: Option<LuneoWmV1>,
    vptr_mgr: Option<ZwlrVirtualPointerManagerV1>,
    vkbd_mgr: Option<ZwpVirtualKeyboardManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    islands: Vec<Island>,
    windows: Vec<Window>,
    focus: (u32, u32),
    camera: Option<(String, i32, i32, i32, i32)>,
    /// Every output's camera (W5), in the order they came (the active one is `camera`).
    all_cameras: Vec<(String, i32, i32, i32, i32)>,
    map: bool,
    /// Events since the last `done` (watch prints them).
    batch: Vec<String>,
    watch: bool,
    cameras: u32,
    flights: Vec<(u32, u32, u32)>,
    /// bind_pressed / bind_released events (try-bind).
    bind_events: Vec<String>,
    /// Connected outputs (v6): name, description, modes, enabled.
    outputs: Vec<(String, String, String, bool)>,
    /// The answer to query_pointer (v7) as JSON.
    pointer: Option<String>,
    /// key_captured (v8): mods, keysym, code.
    captured: Option<(u32, u32, u32)>,
    /// claim_done answers (v12): pid, ok.
    claims_done: Vec<(i32, bool)>,
    /// keyboard_routed answers (v13): keyboard, ok.
    routed: Vec<(u32, bool)>,
    /// wl_outputs (v4: with their name): registry name, proxy, output name, current mode (px).
    wl_outputs: Vec<(u32, wl_output::WlOutput, String, (i32, i32))>,
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

impl State {
    fn json(&self) -> String {
        let islands: Vec<String> = self
            .islands
            .iter()
            .map(|i| {
                format!(
                    "{{\"id\":{},\"name\":{},\"index\":{},\"layout\":{},\"output\":{},\"home\":{},\"guest\":{},\"slot\":{},\"active\":{}}}",
                    i.id,
                    esc(&i.name),
                    i.index,
                    esc(&i.layout),
                    esc(&i.output),
                    esc(&i.home),
                    i.guest,
                    i.slot,
                    i.active
                )
            })
            .collect();
        let windows: Vec<String> = self
            .windows
            .iter()
            .map(|w| {
                format!(
                    "{{\"id\":{},\"app_id\":{},\"title\":{},\"pid\":{},\"island\":{},\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"floating\":{},\"fullscreen\":{},\"urgent\":{},\"flags\":{},\"minimized\":{},\"handles\":[{}]}}",
                    w.id,
                    esc(&w.app_id),
                    esc(&w.title),
                    w.pid,
                    w.island,
                    w.place.0,
                    w.place.1,
                    w.place.2,
                    w.place.3,
                    w.floating,
                    w.fullscreen,
                    w.urgent,
                    w.flags,
                    w.flags & 8 != 0,
                    w.handles.iter().map(|h| esc(h)).collect::<Vec<_>>().join(",")
                )
            })
            .collect();
        let camera = self.camera.as_ref().map_or("null".into(), |(o, x, y, w, h)| {
            format!("{{\"output\":{},\"x\":{x},\"y\":{y},\"w\":{w},\"h\":{h}}}", esc(o))
        });
        let cameras: Vec<String> = self
            .all_cameras
            .iter()
            .map(|(o, x, y, w, h)| format!("{{\"output\":{},\"x\":{x},\"y\":{y},\"w\":{w},\"h\":{h}}}", esc(o)))
            .collect();
        let flight = self.flights.last().map_or("null".into(), |(f, g, d)| {
            format!("{{\"frames\":{f},\"max_gap_ms\":{g},\"duration_ms\":{d}}}")
        });
        let outputs: Vec<String> = self
            .outputs
            .iter()
            .map(|(n, d, m, e)| {
                format!("{{\"name\":{},\"description\":{},\"modes\":{},\"enabled\":{e}}}", esc(n), esc(d), esc(m))
            })
            .collect();
        format!(
            "{{\"islands\":[{}],\"windows\":[{}],\"focus\":{{\"window\":{},\"island\":{}}},\"camera\":{camera},\"cameras\":[{}],\"map\":{},\"flight\":{flight},\"outputs\":[{}]}}",
            islands.join(","),
            windows.join(","),
            self.focus.0,
            self.focus.1,
            cameras.join(","),
            self.map,
            outputs.join(",")
        )
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        st: &mut State,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<State>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = event {
            st.wl_outputs.retain(|o| o.0 != name);
            return;
        }
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "luneo_wm_v1" => st.wm = Some(registry.bind(name, version.min(16), qh, ())),
                "zwp_virtual_keyboard_manager_v1" => st.vkbd_mgr = Some(registry.bind(name, 1, qh, ())),
                "wl_output" if version >= 4 => {
                    let o: wl_output::WlOutput = registry.bind(name, 4, qh, ());
                    st.wl_outputs.push((name, o, String::new(), (0, 0)));
                }
                "zwlr_virtual_pointer_manager_v1" => st.vptr_mgr = Some(registry.bind(name, version.min(2), qh, ())),
                "wl_seat" if st.seat.is_none() => st.seat = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);
impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(st: &mut State, o: &wl_output::WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        let Some(e) = st.wl_outputs.iter_mut().find(|e| e.1 == *o) else { return };
        match event {
            wl_output::Event::Name { name } => e.2 = name,
            wl_output::Event::Mode { flags: wayland_client::WEnum::Value(f), width, height, .. }
                if f.contains(wl_output::Mode::Current) =>
            {
                e.3 = (width, height)
            }
            _ => {}
        }
    }
}
delegate_noop!(State: ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ZwlrVirtualPointerV1);
delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);

impl Dispatch<LuneoWmV1, ()> for State {
    fn event(st: &mut State, _: &LuneoWmV1, event: luneo_wm_v1::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        use luneo_wm_v1::Event as E;
        let line = match &event {
            E::Island { id, name, index } => format!("{{\"event\":\"island\",\"id\":{id},\"name\":{},\"index\":{index}}}", esc(name)),
            E::IslandRemoved { id } => format!("{{\"event\":\"island_removed\",\"id\":{id}}}"),
            E::Window { id, app_id, title, pid, island } => format!(
                "{{\"event\":\"window\",\"id\":{id},\"app_id\":{},\"title\":{},\"pid\":{pid},\"island\":{island}}}",
                esc(app_id),
                esc(title)
            ),
            E::WindowPlace { id, x, y, width, height } => {
                format!("{{\"event\":\"window_place\",\"id\":{id},\"x\":{x},\"y\":{y},\"w\":{width},\"h\":{height}}}")
            }
            E::WindowState { id, floating, fullscreen } => format!(
                "{{\"event\":\"window_state\",\"id\":{id},\"floating\":{},\"fullscreen\":{}}}",
                *floating != 0,
                *fullscreen != 0
            ),
            E::IslandLayout { id, layout } => {
                format!("{{\"event\":\"island_layout\",\"id\":{id},\"layout\":{}}}", esc(layout))
            }
            E::WindowClosed { id } => format!("{{\"event\":\"window_closed\",\"id\":{id}}}"),
            E::Focus { window, island } => format!("{{\"event\":\"focus\",\"window\":{window},\"island\":{island}}}"),
            E::Camera { output, x, y, width, height } => format!(
                "{{\"event\":\"camera\",\"output\":{},\"x\":{x},\"y\":{y},\"w\":{width},\"h\":{height}}}",
                esc(output)
            ),
            E::Flight { frames, max_gap_ms, duration_ms } => {
                format!("{{\"event\":\"flight\",\"frames\":{frames},\"max_gap_ms\":{max_gap_ms},\"duration_ms\":{duration_ms}}}")
            }
            E::MapState { open } => format!("{{\"event\":\"map_state\",\"open\":{}}}", *open != 0),
            E::BindPressed { id } => format!("{{\"event\":\"bind_pressed\",\"id\":{id}}}"),
            E::BindReleased { id } => format!("{{\"event\":\"bind_released\",\"id\":{id}}}"),
            E::WindowUrgent { id, urgent } => {
                format!("{{\"event\":\"window_urgent\",\"id\":{id},\"urgent\":{}}}", *urgent != 0)
            }
            E::Output { name, description, modes, enabled } => format!(
                "{{\"event\":\"output\",\"name\":{},\"description\":{},\"modes\":{},\"enabled\":{}}}",
                esc(name),
                esc(description),
                esc(modes),
                *enabled != 0
            ),
            E::OutputRemoved { name } => format!("{{\"event\":\"output_removed\",\"name\":{}}}", esc(name)),
            E::WindowFlags { id, flags } => format!("{{\"event\":\"window_flags\",\"id\":{id},\"flags\":{flags}}}"),
            E::Pointer { output, x, y, world_x, world_y } => format!(
                "{{\"event\":\"pointer\",\"output\":{},\"x\":{x},\"y\":{y},\"world_x\":{world_x},\"world_y\":{world_y}}}",
                esc(output)
            ),
            E::KeyCaptured { mods, keysym, code } => {
                format!("{{\"event\":\"key_captured\",\"mods\":{mods},\"keysym\":{keysym},\"code\":{code}}}")
            }
            E::ClaimDone { name, pid, ok } => {
                format!("{{\"event\":\"claim_done\",\"name\":{},\"pid\":{pid},\"ok\":{}}}", esc(name), *ok != 0)
            }
            E::TestSeat { name, seat } => {
                format!("{{\"event\":\"test_seat\",\"name\":{},\"seat\":{}}}", esc(name), esc(seat))
            }
            E::KeyboardRouted { keyboard, name, ok } => {
                format!("{{\"event\":\"keyboard_routed\",\"keyboard\":{keyboard},\"name\":{},\"ok\":{}}}", esc(name), *ok != 0)
            }
            E::IslandOutput { id, output, home, guest, slot, active } => format!(
                "{{\"event\":\"island_output\",\"id\":{id},\"output\":{},\"home\":{},\"guest\":{},\"slot\":{slot},\"active\":{}}}",
                esc(output),
                esc(home),
                *guest != 0,
                *active != 0
            ),
            E::WindowHandle { id, handle } => format!("{{\"event\":\"window_handle\",\"id\":{id},\"handle\":{}}}", esc(handle)),
            E::Done => String::new(),
        };
        match event {
            E::Island { id, name, index } => match st.islands.iter_mut().find(|i| i.id == id) {
                Some(i) => {
                    i.name = name;
                    i.index = index;
                }
                None => st.islands.push(Island { id, name, index, ..Default::default() }),
            },
            E::IslandRemoved { id } => st.islands.retain(|i| i.id != id),
            E::IslandOutput { id, output, home, guest, slot, active } => {
                if let Some(i) = st.islands.iter_mut().find(|i| i.id == id) {
                    (i.output, i.home, i.guest, i.slot, i.active) = (output, home, guest != 0, slot, active != 0);
                }
            }
            E::Window { id, app_id, title, pid, island } => {
                let w = match st.windows.iter_mut().find(|w| w.id == id) {
                    Some(w) => w,
                    None => {
                        st.windows.push(Window { id, ..Default::default() });
                        st.windows.last_mut().unwrap()
                    }
                };
                w.app_id = app_id;
                w.title = title;
                w.pid = pid;
                w.island = island;
            }
            E::WindowPlace { id, x, y, width, height } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id) {
                    w.place = (x, y, width, height);
                }
            }
            E::WindowState { id, floating, fullscreen } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id) {
                    w.floating = floating != 0;
                    w.fullscreen = fullscreen != 0;
                }
            }
            E::WindowUrgent { id, urgent } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id) {
                    w.urgent = urgent != 0;
                }
            }
            E::IslandLayout { id, layout } => {
                if let Some(i) = st.islands.iter_mut().find(|i| i.id == id) {
                    i.layout = layout;
                }
            }
            E::WindowHandle { id, handle } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id).filter(|w| !w.handles.contains(&handle)) {
                    w.handles.push(handle);
                }
            }
            E::WindowClosed { id } => st.windows.retain(|w| w.id != id),
            E::Focus { window, island } => st.focus = (window, island),
            E::Camera { output, x, y, width, height } => {
                match st.all_cameras.iter_mut().find(|c| c.0 == output) {
                    Some(c) => *c = (output.clone(), x, y, width, height),
                    None => st.all_cameras.push((output.clone(), x, y, width, height)),
                }
                st.camera = Some((output, x, y, width, height));
                st.cameras += 1;
            }
            E::Flight { frames, max_gap_ms, duration_ms } => st.flights.push((frames, max_gap_ms, duration_ms)),
            E::MapState { open } => st.map = open != 0,
            E::BindPressed { .. } | E::BindReleased { .. } => st.bind_events.push(line.clone()),
            E::Done => {
                if st.watch {
                    for l in st.batch.drain(..) {
                        println!("{l}");
                    }
                    println!("{{\"event\":\"done\"}}");
                }
                st.islands.sort_by_key(|i| i.index);
            }
            E::Output { name, description, modes, enabled } => {
                st.outputs.retain(|o| o.0 != name);
                st.outputs.push((name, description, modes, enabled != 0));
            }
            E::OutputRemoved { name } => st.outputs.retain(|o| o.0 != name),
            E::WindowFlags { id, flags } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id) {
                    w.flags = flags;
                }
            }
            E::Pointer { .. } => st.pointer = Some(line.replace("{\"event\":\"pointer\",", "{")),
            E::KeyCaptured { mods, keysym, code } => st.captured = Some((mods, keysym, code)),
            E::ClaimDone { pid, ok, .. } => st.claims_done.push((pid, ok != 0)),
            E::KeyboardRouted { keyboard, ok, .. } => st.routed.push((keyboard, ok != 0)),
            E::TestSeat { .. } => {}
        }
        if st.watch && !line.is_empty() {
            st.batch.push(line);
        }
    }
}

/// "SUPER + SHIFT + code:10" / "SUPER + W" → (mods, keysym, keycode), as luneod sends binds.
fn parse_keys(keys: &str) -> Option<(u32, u32, u32)> {
    use smithay::input::keyboard::xkb;
    let mut parts: Vec<&str> = keys.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    let key = parts.pop()?;
    let mut mods = 0;
    for m in parts {
        mods |= match m.to_uppercase().as_str() {
            "SUPER" => 64,
            "SHIFT" => 1,
            "CTRL" | "CONTROL" => 4,
            "ALT" => 8,
            _ => return None,
        };
    }
    if let Some(code) = key.strip_prefix("code:") {
        return Some((mods, 0, code.parse().ok()?));
    }
    let sym = xkb::keysym_from_name(key, xkb::KEYSYM_CASE_INSENSITIVE);
    (sym.raw() != 0).then_some((mods, sym.raw(), 0))
}

/// A keymap with one key per distinct character of `text` (evdev codes from 1, like wtype), and
/// the code of each character. A newline is Return.
fn text_keymap(text: &str) -> Result<(String, std::collections::HashMap<char, u32>), String> {
    use smithay::input::keyboard::xkb;
    let (mut keycodes, mut symbols, mut codes) = (String::new(), String::new(), std::collections::HashMap::new());
    for c in text.chars() {
        if codes.contains_key(&c) {
            continue;
        }
        let code = codes.len() as u32 + 1;
        let sym = if c == '\n' { xkb::Keysym::Return } else { xkb::utf32_to_keysym(c as u32) };
        let name = xkb::keysym_get_name(sym);
        if sym.raw() == 0 || name.is_empty() {
            return Err(format!("no keysym for {c:?}"));
        }
        keycodes.push_str(&format!("<K{}> = {};\n", code + 8, code + 8));
        symbols.push_str(&format!("key <K{}> {{ [ {name} ] }};\n", code + 8));
        codes.insert(c, code);
    }
    let map = format!(
        "xkb_keymap {{\nxkb_keycodes \"t\" {{ minimum = 8; maximum = 255;\n{keycodes}}};\nxkb_types \"t\" {{ include \"complete\" }};\nxkb_compat \"t\" {{ include \"complete\" }};\nxkb_symbols \"t\" {{\n{symbols}}};\n}};\n"
    );
    Ok((map, codes))
}

/// Holds a started command before it runs until `open` (a pipe its `sh` waits on): claimed first.
struct Gate {
    r: std::os::fd::OwnedFd,
    w: std::os::fd::OwnedFd,
}

impl Gate {
    fn new() -> Result<Gate, String> {
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        // SAFETY: two fds written into fds on success.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err("pipe2 failed".into());
        }
        // SAFETY: fresh fds, owned from here.
        Ok(unsafe { Gate { r: std::os::fd::OwnedFd::from_raw_fd(fds[0]), w: std::os::fd::OwnedFd::from_raw_fd(fds[1]) } })
    }

    /// Starts `cmd` through `sh`, which waits on the pipe (fd 3) before it execs `cmd` (same pid);
    /// if the pipe closes first (this process died), it exits instead. (A pre_exec that waits
    /// would block here: spawn waits for the exec.)
    fn spawn(&self, cmd: &[String]) -> Result<std::process::Child, String> {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let r = self.r.as_raw_fd();
        let mut c = std::process::Command::new("sh");
        c.arg("-c").arg("IFS= read -r go <&3 || exit 1; exec 3<&-; exec \"$@\"").arg("sh").args(cmd);
        // SAFETY: only dup2/fcntl (async-signal-safe) between fork and exec.
        unsafe {
            c.pre_exec(move || {
                let ok = if r == 3 { libc::fcntl(3, libc::F_SETFD, 0) } else { libc::dup2(r, 3) };
                if ok < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        c.spawn().map_err(|e| format!("{}: {e}", cmd[0]))
    }

    /// Lets the child go on to its exec.
    fn open(self) -> Result<(), String> {
        use std::os::fd::AsRawFd;
        // SAFETY: one byte from a valid buffer to our pipe.
        let n = unsafe { libc::write(self.w.as_raw_fd(), b"\n".as_ptr().cast(), 1) };
        if n == 1 { Ok(()) } else { Err("gate: write failed".into()) }
    }
}

/// The keymap in a memfd (NUL-terminated).
fn keymap_fd(map: &str) -> Result<std::os::fd::OwnedFd, String> {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    // SAFETY: a fresh fd owned by the File below.
    let fd = unsafe { libc::memfd_create(c"luneo-wm-keymap".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err("memfd_create failed".into());
    }
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.write_all(map.as_bytes()).and_then(|_| f.write_all(&[0])).map_err(|e| e.to_string())?;
    Ok(f.into())
}

fn num<T: std::str::FromStr>(a: Option<&String>) -> Result<T, String> {
    a.ok_or("missing argument")?.parse().map_err(|_| "bad number".to_string())
}

const BTN_LEFT: u32 = 0x110;

pub fn main(args: Vec<String>) -> i32 {
    match run(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("luneo-wm msg: {e}");
            1
        }
    }
}

fn now_ms(t0: Instant) -> u32 {
    t0.elapsed().as_millis() as u32
}

fn run(mut args: Vec<String>) -> Result<(), String> {
    let wait = args.first().is_some_and(|a| a == "--wait");
    if wait {
        args.remove(0);
    }
    let cmd = args.first().cloned().unwrap_or_else(|| "state".into());
    if cmd == "help" || cmd == "--help" || cmd == "-h" {
        println!("{HELP}");
        return Ok(());
    }
    // Test clients with a state of their own (msgseats.rs, msglayer.rs).
    match cmd.as_str() {
        "seats" => return crate::msgseats::run(&args),
        "vout-layer" => return crate::msglayer::layer(&args),
        "vout-claims" => return crate::msglayer::claims(&args),
        _ => {}
    }
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let mut queue: EventQueue<State> = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut st = State { watch: cmd == "watch", ..Default::default() };
    queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
    let wm = st.wm.clone().ok_or("this compositor has no luneo_wm_v1 (not luneo-wm?)")?;
    queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
    let a = |i: usize| args.get(i);
    let t0 = Instant::now();
    let cameras = st.cameras;
    match cmd.as_str() {
        "state" => {}
        "watch" => loop {
            queue.blocking_dispatch(&mut st).map_err(|e| e.to_string())?;
        },
        "focus" => wm.focus_window(num(a(1))?),
        "close" => wm.close_window(num(a(1))?),
        "move" => wm.move_window(num(a(1))?, a(2).ok_or("missing island")?.clone()),
        "island-output" => wm.set_island_output(num(a(1))?, a(2).ok_or("missing output")?.clone()),
        "go" => wm.go(a(1).ok_or("missing target")?.clone()),
        "swap" => wm.swap(a(1).ok_or("missing direction")?.clone()),
        "map" => wm.map(num(a(1))?),
        "size" => wm.set_window_size(num(a(1))?, num(a(2))?),
        "float" => wm.set_floating(num(a(1))?, num(a(2))?),
        "fullscreen" => wm.set_fullscreen(num(a(1))?, num(a(2))?),
        "layout" => wm.set_layout(num(a(1))?, a(2).ok_or("missing layout")?.clone()),
        "bind-button" => wm.bind_button(num(a(1))?, num(a(2))?, num(a(3))?, a(4).ok_or("missing action")?.clone()),
        "mods" => wm.test_mods(num(a(1))?),
        "try-bind" => {
            let (mods, sym, code) = parse_keys(a(1).ok_or("missing keys")?).ok_or("bad keys")?;
            let flags: u32 = a(2).map_or(Ok(0), |_| num(a(2)))?;
            wm.bind(1, mods, sym, code);
            wm.set_bind_flags(1, flags);
            wm.test_key(mods, sym, code);
            queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
            for l in &st.bind_events {
                println!("{l}");
            }
        }
        "maximize" => wm.set_maximized(num(a(1))?, num(a(2))?),
        "minimize" => wm.set_minimized(num(a(1))?, num(a(2))?),
        "geometry" => wm.set_window_geometry(num(a(1))?, num(a(2))?, num(a(3))?, num(a(4))?, num(a(5))?),
        "focus-quiet" => wm.focus_window_quiet(num(a(1))?),
        "zoom" => wm.set_zoom(a(1).ok_or("missing output name ('' for the pointer's)")?.clone(), num(a(2))?),
        "where" => {
            wm.query_pointer();
            queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
            println!("{}", st.pointer.as_deref().ok_or("no pointer event (luneo-wm older than v7?)")?);
        }
        "disable-output" => {
            // The override lasts while this client is connected: hold it, printing what changes.
            wm.disable_output(a(1).ok_or("missing output")?.clone(), num(a(2))?);
            let secs: u64 = a(3).map_or(Ok(0), |_| num(a(3)))?;
            st.watch = true;
            let end = Instant::now() + Duration::from_secs(secs);
            loop {
                queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
                if Instant::now() >= end {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        "key" => {
            let (mods, sym, code) = parse_keys(a(1).ok_or("missing keys")?).ok_or("bad keys")?;
            wm.test_key(mods, sym, code);
        }
        "capture" => {
            if wm.version() < 8 {
                return Err("luneo-wm offers luneo_wm_v1 < 8 (no capture_next_key)".into());
            }
            let (mut key, mut cancel) = (None, None);
            let mut i = 1;
            while let Some(arg) = a(i) {
                match arg.as_str() {
                    "--key" => key = Some(parse_keys(a(i + 1).ok_or("missing keys")?).ok_or("bad keys")?),
                    "--cancel" => cancel = Some(Duration::from_millis(num(a(i + 1))?)),
                    other => return Err(format!("unknown argument {other}")),
                }
                i += 2;
            }
            wm.capture_next_key();
            if let Some((mods, sym, code)) = key {
                wm.test_key(mods, sym, code);
            }
            // The capture ends after 10 s at the latest (with an event): wait a little longer.
            let end = Instant::now() + Duration::from_secs(12);
            loop {
                queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
                if let Some((mods, keysym, code)) = st.captured {
                    use smithay::input::keyboard::xkb;
                    let name = xkb::keysym_get_name(xkb::Keysym::new(keysym));
                    println!(
                        "{{\"mods\":{mods},\"keysym\":{keysym},\"name\":{},\"code\":{code},\"ms\":{}}}",
                        esc(&name),
                        now_ms(t0)
                    );
                    break;
                }
                if cancel.is_some_and(|c| t0.elapsed() >= c) {
                    wm.cancel_capture();
                    queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
                    println!("{{\"cancelled\":true,\"event\":{}}}", st.captured.is_some());
                    break;
                }
                if Instant::now() >= end {
                    return Err("no key_captured within 12 s".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        "virtual-output" => {
            if wm.version() < 10 {
                return Err("luneo-wm offers luneo_wm_v1 < 10 (no create_virtual_output)".into());
            }
            let name = a(1).ok_or("missing name (LUNEO-TEST-…)")?.clone();
            let size = a(2).ok_or("missing size WxH")?;
            let (w, h) = size.split_once('x').ok_or("size: WxH")?;
            let (w, h): (i32, i32) = (w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?);
            let (mut scale, mut app_id, mut ready, mut pids, mut exec) = (1.0f64, String::new(), None, Vec::new(), None);
            let mut i = 3;
            while let Some(arg) = a(i) {
                match arg.as_str() {
                    "--scale" => scale = num(a(i + 1))?,
                    "--app-id" => app_id = a(i + 1).ok_or("missing app_id")?.clone(),
                    "--ready" => ready = Some(a(i + 1).ok_or("missing file")?.clone()),
                    "--pid" => pids.push(num::<i32>(a(i + 1))?),
                    "--exec" => {
                        exec = Some(args[i + 1..].to_vec()).filter(|c| !c.is_empty());
                        exec.as_ref().ok_or("--exec: missing command")?;
                        break;
                    }
                    other => return Err(format!("unknown argument {other}")),
                }
                i += 2;
            }
            wm.create_virtual_output(name.clone(), w, h, scale, app_id);
            // The new wl_output global, then its name.
            queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
            queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
            if !st.wl_outputs.iter().any(|o| o.2 == name) {
                return Err(format!("no output {name} came (luneod's only, or a debug test guest with its virtual-output switch; see luneo-wm's log)"));
            }
            // Windows only of the processes named, or of the command run below: started held (it
            // waits on a pipe before exec), claimed, then let go (luneo-wm refuses a claim on
            // this client itself, A-15 review).
            let gate = if exec.is_some() { Some(Gate::new()?) } else { None };
            let mut child = match (&exec, &gate) {
                (Some(cmd), Some(g)) => {
                    let c = g.spawn(cmd)?;
                    pids.push(c.id() as i32);
                    Some(c)
                }
                _ => None,
            };
            for p in &pids {
                wm.claim_process(name.clone(), *p);
            }
            queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
            if wm.version() >= 12 {
                let refused: Vec<i32> = st.claims_done.iter().filter(|c| !c.1).map(|c| c.0).collect();
                if !refused.is_empty() {
                    if let Some(c) = child.as_mut() {
                        let _ = c.kill();
                    }
                    return Err(format!("claims refused for {refused:?} (see luneo-wm's log)"));
                }
            }
            println!("{{\"output\":{}}}", esc(&name));
            if let Some(f) = ready {
                std::fs::write(&f, format!("{name}\n")).map_err(|e| format!("{f}: {e}"))?;
            }
            if let (Some(mut child), Some(g)) = (child.take(), gate) {
                g.open()?;
                // Its end ends the output (this process exits with its status).
                std::thread::spawn(move || {
                    let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
                    std::process::exit(code);
                });
            }
            // The output lasts while this client is connected: hold it until killed or luneo-wm ends.
            loop {
                queue.blocking_dispatch(&mut st).map_err(|e| e.to_string())?;
            }
        }
        "vout-click" | "vout-type" => {
            if wm.version() < 11 {
                return Err("luneo-wm offers luneo_wm_v1 < 11 (no test seats)".into());
            }
            let name = a(1).ok_or("missing output name")?.clone();
            let flush = |q: &mut EventQueue<State>, st: &mut State| q.roundtrip(st).map_err(|e| e.to_string());
            if cmd == "vout-click" {
                let (_, out, _, (w, h)) =
                    st.wl_outputs.iter().find(|o| o.2 == name).cloned().ok_or(format!("no output {name}"))?;
                let mgr = st.vptr_mgr.clone().ok_or("no virtual pointer")?;
                let (x, y): (f64, f64) = (num(a(2))?, num(a(3))?);
                let btn = if a(4).is_some_and(|b| b == "right") { BTN_LEFT + 1 } else { BTN_LEFT };
                let p = mgr.create_virtual_pointer_with_output(st.seat.as_ref(), Some(&out), &qh, ());
                p.motion_absolute(now_ms(t0), x.max(0.0) as u32, y.max(0.0) as u32, w.max(1) as u32, h.max(1) as u32);
                p.frame();
                flush(&mut queue, &mut st)?;
                std::thread::sleep(Duration::from_millis(20));
                p.button(now_ms(t0), btn, wl_pointer::ButtonState::Pressed);
                p.frame();
                flush(&mut queue, &mut st)?;
                std::thread::sleep(Duration::from_millis(30));
                p.button(now_ms(t0), btn, wl_pointer::ButtonState::Released);
                p.frame();
                flush(&mut queue, &mut st)?;
                p.destroy();
            } else {
                let mgr = st.vkbd_mgr.clone().ok_or("no virtual keyboard")?;
                let seat = st.seat.clone().ok_or("no seat")?;
                let text = a(2).ok_or("missing text")?.clone();
                // --anyway: type after a refused route too (its keys must go nowhere, A-16).
                let anyway = args.iter().any(|x| x == "--anyway");
                let (map, codes) = text_keymap(&text)?;
                let kb = mgr.create_virtual_keyboard(&seat, &qh, ());
                let id = kb.id().protocol_id();
                wm.route_virtual_keyboard(id, name.clone());
                let fd = keymap_fd(&map)?;
                use std::os::fd::AsFd;
                kb.keymap(1, fd.as_fd(), map.len() as u32 + 1);
                flush(&mut queue, &mut st)?;
                // v13 (A-16): type only after the route holds.
                let ok = if wm.version() >= 13 {
                    let ok = st.routed.iter().rev().find(|r| r.0 == id).map(|r| r.1).ok_or("no keyboard_routed")?;
                    println!("{{\"event\":\"keyboard_routed\",\"keyboard\":{id},\"name\":{},\"ok\":{ok}}}", esc(&name));
                    ok
                } else {
                    st.wl_outputs.iter().any(|o| o.2 == name)
                };
                if !ok && !anyway {
                    kb.destroy();
                    return Err(format!("route to {name} refused (see luneo-wm's log)"));
                }
                for c in text.chars() {
                    let code = codes[&c];
                    kb.key(now_ms(t0), code, 1);
                    kb.key(now_ms(t0), code, 0);
                    flush(&mut queue, &mut st)?;
                    std::thread::sleep(Duration::from_millis(10));
                }
                kb.destroy();
            }
        }
        "pointer" | "click" | "drag" | "scroll" | "rel" => {
            let mgr = st.vptr_mgr.clone().ok_or("no virtual pointer")?;
            st.camera.clone().ok_or("no camera yet")?;
            // Positions are in the screen layout: every output side by side (W5).
            let w: i32 = st.all_cameras.iter().map(|c| c.3).sum();
            let h: i32 = st.all_cameras.iter().map(|c| c.4).max().unwrap_or(0);
            let p: ZwlrVirtualPointerV1 = mgr.create_virtual_pointer(st.seat.as_ref(), &qh, ());
            let to = |x: f64, y: f64| {
                p.motion_absolute(now_ms(t0), x.max(0.0) as u32, y.max(0.0) as u32, w as u32, h as u32);
                p.frame();
            };
            let flush = |q: &mut EventQueue<State>, st: &mut State| q.roundtrip(st).map_err(|e| e.to_string());
            match cmd.as_str() {
                "pointer" => to(num(a(1))?, num(a(2))?),
                "rel" => {
                    let (dx, dy): (f64, f64) = (num(a(1))?, num(a(2))?);
                    let n: u32 = a(3).map_or(Ok(1), |_| num(a(3)))?;
                    for _ in 0..n {
                        p.motion(now_ms(t0), dx, dy);
                        p.frame();
                        flush(&mut queue, &mut st)?;
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
                "click" => {
                    let btn = match a(3).map(String::as_str) {
                        Some("right") => BTN_LEFT + 1,
                        Some("middle") => BTN_LEFT + 2,
                        _ => BTN_LEFT,
                    };
                    to(num(a(1))?, num(a(2))?);
                    flush(&mut queue, &mut st)?;
                    std::thread::sleep(Duration::from_millis(20));
                    p.button(now_ms(t0), btn, wl_pointer::ButtonState::Pressed);
                    p.frame();
                    flush(&mut queue, &mut st)?;
                    std::thread::sleep(Duration::from_millis(30));
                    p.button(now_ms(t0), btn, wl_pointer::ButtonState::Released);
                    p.frame();
                }
                "drag" => {
                    let (x1, y1, x2, y2): (f64, f64, f64, f64) = (num(a(1))?, num(a(2))?, num(a(3))?, num(a(4))?);
                    let rest: Vec<&str> = args[5..].iter().map(String::as_str).collect();
                    let ms: u64 = rest.iter().find_map(|r| r.parse().ok()).unwrap_or(300);
                    let btn = if rest.contains(&"right") { BTN_LEFT + 1 } else { BTN_LEFT };
                    if rest.contains(&"super") {
                        wm.test_mods(64);
                    }
                    to(x1, y1);
                    flush(&mut queue, &mut st)?;
                    p.button(now_ms(t0), btn, wl_pointer::ButtonState::Pressed);
                    p.frame();
                    flush(&mut queue, &mut st)?;
                    let steps = (ms / 16).max(2);
                    let mid = rest.iter().find_map(|r| r.strip_prefix("mid:"));
                    for i in 1..=steps {
                        if i == steps / 2 + 1 {
                            match mid {
                                Some("float") => wm.set_floating(0, 2),
                                Some("fullscreen") => wm.set_fullscreen(0, 2),
                                Some("map") => wm.map(1),
                                _ => {}
                            }
                        }
                        let t = i as f64 / steps as f64;
                        to(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t);
                        flush(&mut queue, &mut st)?;
                        std::thread::sleep(Duration::from_millis(16));
                    }
                    p.button(now_ms(t0), btn, wl_pointer::ButtonState::Released);
                    p.frame();
                    if rest.contains(&"super") {
                        flush(&mut queue, &mut st)?;
                        wm.test_mods(0);
                    }
                }
                _ => {
                    to(num(a(1))?, num(a(2))?);
                    let dy: f64 = num(a(3))?;
                    p.axis_source(wl_pointer::AxisSource::Wheel);
                    p.axis(now_ms(t0), wl_pointer::Axis::VerticalScroll, dy);
                    p.frame();
                }
            }
            flush(&mut queue, &mut st)?;
            p.destroy();
        }
        c => return Err(format!("unknown command {c:?} (luneo-wm msg help)")),
    }
    queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
    if wait {
        // A camera event comes when a flight landed (or right away when nothing flew).
        let end = Instant::now() + Duration::from_secs(3);
        std::thread::sleep(Duration::from_millis(30));
        queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
        while st.cameras == cameras && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
        }
    }
    if cmd == "state" || wait {
        println!("{}", st.json());
    }
    Ok(())
}
