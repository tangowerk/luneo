//! luneo_wm_v1, the private interface to luneod and its tools (protocols/luneo-wm-v1.xml).
//!
//! Changes collect in dirty sets on `Wm`; one idle callback sends them as a batch to every bound
//! client, ending with `done`.

use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::state::Wm;

#[allow(non_upper_case_globals, non_camel_case_types, unused_imports, missing_docs, dead_code, clippy::all)]
pub mod server {
    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::protocol::*;
    pub mod __interfaces {
        use smithay::reexports::wayland_server::backend as wayland_backend;
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../protocols/luneo-wm-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("../../protocols/luneo-wm-v1.xml");
}

use server::luneo_wm_v1::{self, LuneoWmV1};

/// A key binding a client asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bind {
    pub id: u32,
    pub mods: u32,
    pub keysym: u32,
    pub keycode: u32,
    /// Runs while the session is locked (set_bind_flags, luneod's binds only).
    pub locked: bool,
    /// Runs while the focused window inhibits shortcuts (set_bind_flags, luneod's binds only).
    pub always: bool,
    /// Locks the session (set_bind_flags, luneod's binds only): with `always`, shortcut
    /// inhibitors are honoured (constraints.rs).
    pub lock: bool,
    /// The client hears bind_released when the key goes up (set_bind_flags, any client).
    pub release: bool,
}

/// set_bind_flags: the binding works while locked.
pub const BIND_LOCKED: u32 = 1;
/// set_bind_flags: the binding works while shortcuts are inhibited (lock, rescue keys).
pub const BIND_ALWAYS: u32 = 2;
/// set_bind_flags: the binding locks the session.
pub const BIND_LOCK: u32 = 4;
/// set_bind_flags: bind_released follows when the key goes up (v5, hold-to-talk).
pub const BIND_RELEASE: u32 = 8;

pub use luneo_wmconf::binds::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

/// A pointer binding: luneo-wm moves or resizes the window under the pointer while it is held.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonBind {
    pub id: u32,
    pub mods: u32,
    pub button: u32,
    pub kind: crate::grab::Kind,
}

pub struct Bound {
    pub res: LuneoWmV1,
    /// The client is luneod (privileged::virtual_keyboard's check): only its bind flags and
    /// expected locker count.
    pub luneod: bool,
    pub binds: Vec<Bind>,
    pub buttons: Vec<ButtonBind>,
    /// show_test_seats (v12): virtual outputs it creates show it their seat.
    pub show_seats: bool,
}

/// The version luneo-wm offers; clients bind exactly this one (v18 started over, SPEC 2026-12-16;
/// v19 window headers, R3; v21 pseudo fullscreen, P1; v22 headers on demand, H1; v25 network touch;
/// v26 latency counters, B-197; v27 grow_window and test windows, B-194).
pub const VERSION: u32 = 27;

pub struct Proto {
    #[allow(dead_code)] // owns the global
    global: GlobalId,
    pub clients: Vec<Bound>,
    scheduled: bool,
}

impl Proto {
    pub fn new<D>(dh: &DisplayHandle) -> Proto
    where
        D: GlobalDispatch<LuneoWmV1, ()> + Dispatch<LuneoWmV1, ()> + 'static,
    {
        // Open to every client for now (tests use luneo-wm msg); limited to luneod with W5.
        Proto { global: dh.create_global::<D, LuneoWmV1, ()>(VERSION, ()), clients: Vec::new(), scheduled: false }
    }
}

/// Something changed: the batch goes out at the next quiet moment.
pub fn changed(wm: &mut Wm) {
    if wm.proto.scheduled {
        return;
    }
    wm.proto.scheduled = true;
    wm.handle.insert_idle(|wm| {
        wm.proto.scheduled = false;
        flush(wm);
    });
}

/// Someone can bring a minimized window back: luneod (or any client in a debug test guest with
/// LUNEO_WM_WINDOWS_ANY=1). Without one, xdg minimize requests are ignored (A-10).
pub fn restorer_bound(wm: &Wm) -> bool {
    wm.proto.clients.iter().any(|c| c.luneod || crate::privileged::windows_any())
}

/// luneod is bound: it may set and end a desktop zoom (v9, A-12; a test client's zoom stays
/// while it does).
fn zoomer_bound(wm: &Wm) -> bool {
    luneod_bound(wm)
}

/// luneod is bound.
pub fn luneod_bound(wm: &Wm) -> bool {
    wm.proto.clients.iter().any(|c| c.luneod)
}

/// A binding fired.
pub fn bind_pressed(wm: &mut Wm, client: usize, id: u32) {
    if let Some(c) = wm.proto.clients.get(client) {
        c.res.bind_pressed(id);
        c.res.done();
        wm.bind_sent = Some(std::time::Instant::now());
    }
}

/// A window binding runs in luneod: the key goes there (bind_pressed) and its window request comes
/// back. That round trip is the binding's delay: logged when it reaches a frame at 120 Hz, every
/// time with LUNEO_WM_STATS (measurements, 2026-12-18).
fn bind_round_trip(wm: &mut Wm, what: &str) {
    let Some(t) = wm.bind_sent.take() else { return };
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    if ms > 1000.0 {
        return;
    }
    wm.lat.bind(t.elapsed());
    if ms >= 8.0 || std::env::var_os("LUNEO_WM_STATS").is_some() {
        eprintln!("luneo-wm: bind round trip {what} {ms:.2} ms");
    }
}

/// Whether the client's binding with this id wants bind_released (flag 8).
pub fn wants_release(wm: &Wm, client: usize, id: u32) -> bool {
    wm.proto.clients.get(client).is_some_and(|c| c.binds.iter().any(|b| b.id == id && b.release))
}

/// The key of a pressed binding flagged release went up (the client may have unbound it since).
pub fn bind_released(res: &LuneoWmV1, id: u32) {
    if res.is_alive() {
        res.bind_released(id);
        res.done();
    }
}

pub fn map_state(wm: &mut Wm, open: bool) {
    // With its own done: no camera moves with the map any more to carry one (R4).
    for c in &wm.proto.clients {
        c.res.map_state(open as u32);
        c.res.done();
    }
    changed(wm);
}

/// The map's cards (map_card, v20), then done.
pub fn map_cards(wm: &mut Wm, cards: &[(String, u32, [i32; 4], u32)]) {
    for c in &wm.proto.clients {
        for (out, ws, r, f) in cards {
            c.res.map_card(out.clone(), *ws, r[0], r[1], r[2], r[3], *f);
        }
        c.res.done();
    }
}

/// What a workspace event says (proto.rs sends one when it changed).
pub type WsSig = (u32, String, String, u32, String, &'static str, u32);

/// workspace event flags.
pub const WS_GUEST: u32 = 1;
pub const WS_SHOWN: u32 = 2;
pub const WS_ACTIVE: u32 = 4;

/// Every workspace as its event says it.
fn ws_sig(wm: &Wm) -> Vec<WsSig> {
    wm.ws
        .list
        .iter()
        .map(|w| {
            let screen = crate::screens::screen_of_ws(wm, w.id);
            let output = screen.map(|s| wm.screens[s].output.name()).unwrap_or_default();
            let active = screen.is_some_and(|s| crate::screens::key_of(&wm.screens[s].output) == wm.active_key);
            let mut flags = 0;
            for (on, bit) in [(wm.ws.is_guest(w), WS_GUEST), (crate::screens::shown(wm, w.id), WS_SHOWN), (active, WS_ACTIVE)] {
                if on {
                    flags |= bit;
                }
            }
            (w.id, output, w.home.clone(), w.slot, w.name.clone(), w.layout.name(), flags)
        })
        .collect()
}

fn send_ws(res: &LuneoWmV1, s: &WsSig) {
    res.workspace(s.0, s.1.clone(), s.2.clone(), s.3, s.4.clone(), s.5.into(), s.6);
}

fn send_window(wm: &Wm, res: &LuneoWmV1, id: u32) {
    let Some(w) = wm.win(id).filter(|w| w.placed) else { return };
    let ws = wm.ws.id_of(id).unwrap_or(0);
    res.window(id, w.app_id.clone(), w.title.clone(), w.pid, ws);
    res.window_state(id, w.floating as u32, w.fullscreen as u32);
    res.window_urgent(id, w.urgent as u32);
    res.window_flags(id, window_flags(wm, w));
    for h in handles(wm, w) {
        res.window_handle(id, h);
    }
}

/// What apps pass to the portals as this window's parent_window (window_handle).
fn handles(wm: &Wm, w: &crate::world::Win) -> Vec<String> {
    match w.window.x11_surface() {
        Some(x) => vec![format!("x11:{:x}", x.window_id())],
        None => w.surface().map(|s| wm.foreign.handles_of(&s)).unwrap_or_default(),
    }
}

/// The modifiers held changed, as bind's mods (v23, B-155; Super alone since v19, R3): luneod
/// hears it (headers show their buttons while Super is held, dictation waits for a release).
pub fn mods_held(wm: &mut Wm, mods: u32) {
    let mods = if wm.lock.locked { 0 } else { mods & (MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER) };
    if wm.mods_held == mods {
        return;
    }
    let sup = mods & MOD_SUPER != 0;
    let sup_changed = wm.super_held != sup;
    (wm.mods_held, wm.super_held) = (mods, sup);
    for c in wm.proto.clients.iter().filter(|c| c.luneod) {
        if sup_changed {
            c.res.super_held(sup as u32);
        }
        c.res.mods_held(mods);
    }
}

/// window_flags bits.
pub const FLAG_FLOATING: u32 = 1;
pub const FLAG_FULLSCREEN: u32 = 2;
pub const FLAG_MAXIMIZED: u32 = 4;
pub const FLAG_MINIMIZED: u32 = 8;
/// The window's content type says "game" (wp-content-type, W10b).
pub const FLAG_GAME: u32 = 16;
/// A header is shown above it (set_header, v19, R3).
pub const FLAG_HEADER: u32 = 32;
/// Pseudo fullscreen (set_pseudo_fullscreen, v21, P1).
pub const FLAG_PSEUDO_FULLSCREEN: u32 = 64;

fn window_flags(wm: &Wm, w: &crate::world::Win) -> u32 {
    let mut f = 0;
    for (on, bit) in [
        (w.floating, FLAG_FLOATING),
        (w.fullscreen, FLAG_FULLSCREEN),
        (w.maximized, FLAG_MAXIMIZED),
        (w.minimized, FLAG_MINIMIZED),
        (w.game, FLAG_GAME),
        (wm.header_space(w) > 0, FLAG_HEADER),
        (w.pseudo_fs, FLAG_PSEUDO_FULLSCREEN),
    ] {
        if on {
            f |= bit;
        }
    }
    f
}

/// query_pointer's answer, to the asking client only: output, screen layout point, world point.
fn send_pointer(wm: &Wm, res: &LuneoWmV1) {
    let output = wm.output.as_ref().map(|o| o.name()).unwrap_or_default();
    let p = crate::screens::pointer_global(wm);
    // As input does: the output's place in the space; on the map the point of the card under it.
    let at = wm.output.as_ref().and_then(|o| wm.space.output_geometry(o)).map(|g| g.loc.to_f64());
    let world = match (wm.map.is_some(), at) {
        (true, _) => crate::map::pointer_world(wm).unwrap_or_default(),
        (false, Some(loc)) => wm.pointer_screen + loc,
        (false, None) => wm.pointer_screen,
    };
    res.pointer(output, p.x.round() as i32, p.y.round() as i32, world.x.round() as i32, world.y.round() as i32);
    res.done();
}

fn send_place(wm: &Wm, res: &LuneoWmV1, id: u32) {
    let Some(w) = wm.win(id).filter(|w| w.placed) else { return };
    let Some(g) = wm.space.element_geometry(&w.window) else { return };
    res.window_place(id, g.loc.x, g.loc.y, g.size.w, g.size.h);
}

fn send_focus(wm: &Wm, res: &LuneoWmV1) {
    res.focus(wm.focused.unwrap_or(0), wm.ws_now.unwrap_or(0));
}

/// One event per output (W5: each output is a camera; the active one last).
fn send_camera(wm: &Wm, res: &LuneoWmV1) {
    let active = wm.output.iter();
    for output in wm.screens.iter().map(|s| &s.output).filter(|o| Some(*o) != wm.output.as_ref()).chain(active) {
        let Some(g) = wm.space.output_geometry(output) else { continue };
        res.camera(output.name(), g.loc.x, g.loc.y, g.size.w, g.size.h);
    }
}

fn send_output(res: &LuneoWmV1, k: &crate::outputs::Known) {
    res.output(k.name.clone(), k.description.clone(), k.modes.clone(), k.enabled as u32);
}

fn flush(wm: &mut Wm) {
    let windows: Vec<u32> = std::mem::take(&mut wm.windows_dirty).into_iter().collect();
    let places: Vec<u32> = std::mem::take(&mut wm.places_dirty).into_iter().collect();
    let closed = std::mem::take(&mut wm.closed);
    // Workspaces: only those whose event would say something new; gone ones (guests that
    // emptied) as removed.
    wm.ws_dirty = false;
    let sig = ws_sig(wm);
    let removed: Vec<u32> = wm.ws_sig.iter().map(|s| s.0).filter(|id| !sig.iter().any(|n| n.0 == *id)).collect();
    let spaces: Vec<WsSig> = sig.iter().filter(|n| !wm.ws_sig.contains(n)).cloned().collect();
    wm.ws_sig = sig;
    let focus = std::mem::take(&mut wm.focus_dirty);
    let camera = std::mem::take(&mut wm.camera_dirty) && !wm.camera.flying();
    let outs = std::mem::take(&mut wm.outputs.dirty);
    let outs_gone = std::mem::take(&mut wm.outputs.removed);
    if windows.is_empty()
        && places.is_empty()
        && closed.is_empty()
        && removed.is_empty()
        && spaces.is_empty()
        && !focus
        && !camera
        && outs.is_empty()
        && outs_gone.is_empty()
    {
        return;
    }
    for c in &wm.proto.clients {
        for id in &removed {
            c.res.workspace_removed(*id);
        }
        for s in &spaces {
            send_ws(&c.res, s);
        }
        for id in &windows {
            send_window(wm, &c.res, *id);
        }
        for id in &places {
            send_place(wm, &c.res, *id);
        }
        for id in &closed {
            c.res.window_closed(*id);
        }
        if focus {
            send_focus(wm, &c.res);
        }
        if camera {
            send_camera(wm, &c.res);
        }
        for name in &outs_gone {
            c.res.output_removed(name.clone());
        }
        for k in wm.outputs.known.iter().filter(|k| outs.contains(&k.name)) {
            send_output(&c.res, k);
        }
        c.res.done();
    }
}

impl GlobalDispatch<LuneoWmV1, ()> for Wm {
    fn bind(wm: &mut Wm, dh: &DisplayHandle, client: &Client, resource: New<LuneoWmV1>, _: &(), init: &mut DataInit<'_, Wm>) {
        // Strictly luneod (no test override): its bind flags and expected locker count.
        let luneod = crate::privileged::is_luneod(dh, client);
        let res = init.init(resource, ());
        if res.version() < VERSION {
            // Built against the island messages (before v18): it would read every event wrong.
            eprintln!("luneo-wm: a client bound luneo_wm_v1 version {} (< {VERSION}): it gets nothing", res.version());
            return;
        }
        for s in &ws_sig(wm) {
            send_ws(&res, s);
        }
        for w in wm.wins.iter().filter(|w| w.placed) {
            send_window(wm, &res, w.id);
            send_place(wm, &res, w.id);
        }
        send_focus(wm, &res);
        send_camera(wm, &res);
        res.map_state(wm.map.is_some() as u32);
        for k in &wm.outputs.known {
            send_output(&res, k);
        }
        res.done();
        wm.proto.clients.push(Bound { res, luneod, binds: Vec::new(), buttons: Vec::new(), show_seats: false });
    }
}

impl Dispatch<LuneoWmV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _client: &Client,
        resource: &LuneoWmV1,
        request: luneo_wm_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Wm>,
    ) {
        use luneo_wm_v1::Request as R;
        // A client built against the island messages (before v18) means other requests by the
        // same opcodes: nothing it sends is done.
        if resource.version() < VERSION {
            return;
        }
        if wm.bind_sent.is_some() {
            let what = match &request {
                R::FocusWindow { .. } => Some("focus_window"),
                R::CloseWindow { .. } => Some("close_window"),
                R::MoveWindow { .. } => Some("move_window"),
                R::MoveWindowTo { .. } => Some("move_window_to"),
                R::Go { .. } => Some("go"),
                R::SetFloating { .. } => Some("set_floating"),
                R::SetFullscreen { .. } => Some("set_fullscreen"),
                R::SetMaximized { .. } => Some("set_maximized"),
                R::SetPseudoFullscreen { .. } => Some("set_pseudo_fullscreen"),
                R::SetLayout { .. } => Some("set_layout"),
                R::ShowHeaders { .. } => Some("show_headers"),
                _ => None,
            };
            if let Some(w) = what {
                bind_round_trip(wm, w);
            }
        }
        match request {
            R::Destroy => {}
            R::GetWorldSurface { id, surface } => crate::worldsurf::create(wm, id, surface, _init),
            R::FocusWindow { window } => {
                // luneod's focus_window is the person's choice (palette, window list).
                crate::activation::by_user(wm, |wm| {
                    if wm.map.is_some() {
                        crate::map::land(wm, Some(window));
                    } else {
                        wm.focus_id(window);
                    }
                });
            }
            R::CloseWindow { window } => {
                if let Some(w) = wm.win(window) {
                    crate::xwm::close(&w.window);
                } else if let Some(t) = crate::vout::window_by_id(wm, window).and_then(|w| w.toplevel().cloned()) {
                    t.send_close();
                }
            }
            R::GrowWindow { window, dx, dy } => {
                let id = if window == 0 { wm.focused.unwrap_or(0) } else { window };
                wm.grow_window(id, dx, dy);
            }
            R::MoveWindow { window, workspace } => {
                if wm.rule_keeps_ws(window) {
                    eprintln!("luneo-wm: window {window} stays on its workspace (window rule), not moved to {workspace:?}");
                } else {
                    wm.move_to_named(window, &workspace);
                }
            }
            R::MoveWindowTo { window, workspace, follow } => {
                let id = if window == 0 { wm.focused.unwrap_or(0) } else { window };
                wm.move_to_ws(id, workspace, follow != 0);
            }
            R::SetHeader { surface, window, height } => crate::worldsurf::set_header(wm, &surface, window, height),
            R::ShowWorkspace { workspace } => crate::activation::by_user(wm, |wm| wm.show_ws(workspace)),
            R::ResetLayout { workspace } => {
                let id = if workspace == 0 { wm.ws_now.unwrap_or(0) } else { workspace };
                wm.reset_split(id);
            }
            R::Go { target } => wm.go(&target),
            R::Swap { dir } => wm.swap(&dir),
            R::Map { state } => crate::map::request(wm, state),
            R::Bind { id, mods, keysym, keycode } => {
                if let Some(c) = wm.proto.clients.iter_mut().find(|c| c.res == *resource) {
                    // One id space for key and pointer bindings: an id changing kind leaves the other.
                    c.buttons.retain(|b| b.id != id);
                    let old = c.binds.iter().find(|b| b.id == id);
                    let (locked, always, lock, release) =
                        old.map_or((false, false, false, false), |b| (b.locked, b.always, b.lock, b.release));
                    c.binds.retain(|b| b.id != id);
                    c.binds.push(Bind { id, mods, keysym, keycode, locked, always, lock, release });
                }
            }
            R::NameWorkspace { workspace, name } => {
                if wm.ws.rename(workspace, &name) {
                    changed(wm);
                }
            }
            R::SetFloating { window, state } => {
                let id = if window == 0 { wm.focused.unwrap_or(0) } else { window };
                wm.set_floating(id, state);
            }
            R::SetFullscreen { window, state } => {
                let id = if window == 0 { wm.focused.unwrap_or(0) } else { window };
                wm.set_fullscreen(id, state);
            }
            R::SetLayout { workspace, layout } => {
                let id = if workspace == 0 { wm.ws_now.unwrap_or(0) } else { workspace };
                wm.set_layout(id, &layout);
            }
            R::TestMods { mods } => {
                wm.test_mods = mods;
                // Tests hold modifiers this way too (headers show their buttons while Super is held).
                let held = wm.seat.get_keyboard().map_or(0, |k| {
                    let m = k.modifier_state();
                    (m.shift as u32 * MOD_SHIFT) | (m.ctrl as u32 * MOD_CTRL) | (m.alt as u32 * MOD_ALT) | (m.logo as u32 * MOD_SUPER)
                });
                mods_held(wm, held | mods);
            }
            R::SetMaximized { window, state } => {
                let id = if window == 0 { wm.focused.unwrap_or(0) } else { window };
                wm.set_maximized(id, state);
            }
            R::SetPseudoFullscreen { window, state } => {
                let id = if window == 0 { wm.focused.unwrap_or(0) } else { window };
                wm.set_pseudo_fullscreen(id, state);
            }
            R::ShowHeaders { window, state } => crate::headers::set(wm, window, state),
            R::DisableOutput { name, state } => {
                if wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod) || crate::privileged::outputs_any() {
                    crate::outputs::disable(wm, resource.id(), &name, state);
                } else {
                    eprintln!("luneo-wm: disable_output from a client that isn't luneod: ignored");
                }
            }
            R::BindButton { id, mods, button, action } => {
                let kind = match action.as_str() {
                    "move" => crate::grab::Kind::Move,
                    "resize" => crate::grab::Kind::Resize,
                    _ => return,
                };
                if let Some(c) = wm.proto.clients.iter_mut().find(|c| c.res == *resource) {
                    c.binds.retain(|b| b.id != id);
                    c.buttons.retain(|b| b.id != id);
                    c.buttons.push(ButtonBind { id, mods, button, kind });
                }
            }
            R::SetBindFlags { id, flags } => {
                if let Some(c) = wm.proto.clients.iter_mut().find(|c| c.res == *resource) {
                    let luneod = c.luneod;
                    if let Some(b) = c.binds.iter_mut().find(|b| b.id == id) {
                        b.locked = luneod && flags & BIND_LOCKED != 0;
                        b.always = luneod && flags & BIND_ALWAYS != 0;
                        b.lock = luneod && flags & BIND_LOCK != 0;
                        b.release = flags & BIND_RELEASE != 0;
                    }
                }
                // A lock+always binding lets inhibitors become active (constraints.rs).
                crate::constraints::update(wm);
            }
            R::ExpectLocker { pid } => {
                if wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod) {
                    wm.lock.expected = (pid > 0).then_some(pid);
                }
            }
            R::TestKey { mods, keysym, keycode } => {
                // Only the capturing client's own test keys end its capture: any other client
                // could hand luneod a combination of its choosing (A-11 review).
                let capture = crate::keycap::test_key_may(wm, resource);
                crate::activation::by_user(wm, |wm| crate::input::test_key(wm, mods, keysym, keycode, capture))
            }
            // v7 window requests: luneod's only (as disable_output), any client in a debug test guest.
            R::SetMinimized { .. } | R::SetWindowGeometry { .. } | R::QueryPointer | R::FocusWindowQuiet { .. }
                if !(wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod) || crate::privileged::windows_any()) =>
            {
                eprintln!("luneo-wm: a luneod-only request from another client: ignored");
            }
            R::SetMinimized { window, state } => {
                // window 0: minimize the focused one; restore the one minimized last; toggle the
                // focused one, or with no focus restore the one minimized last.
                let id = match (window, state) {
                    (0, 1) => wm.focused,
                    (0, 0) => wm.last_minimized(),
                    (0, _) => wm.focused.or_else(|| wm.last_minimized()),
                    (w, _) => Some(w),
                };
                wm.set_minimized(id.unwrap_or(0), state);
            }
            R::SetWindowGeometry { window, x, y, width, height } => {
                let id = if window == 0 { wm.focused.unwrap_or(0) } else { window };
                let size = (width > 0 && height > 0).then_some((width, height));
                wm.set_window_geometry(id, (x, y), size);
            }
            R::QueryPointer => send_pointer(wm, resource),
            R::FocusWindowQuiet { window } => {
                // An agent's focus: not the person's move (activation tokens stay good). With the
                // map open it stays open (the person is looking at it).
                wm.focus_id(window);
            }
            // v8 (A-11): luneod's only (Setup → Keys), any client in a debug test guest.
            R::CaptureNextKey
                if !(wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod) || crate::privileged::keys_any()) =>
            {
                eprintln!("luneo-wm: capture_next_key from a client that isn't luneod: ignored");
            }
            R::CaptureNextKey => crate::keycap::start(wm, resource),
            R::CancelCapture => crate::keycap::cancel(wm, resource),
            // v9 (A-12): luneod's only (desktop.zoom), any client in a debug test guest.
            R::SetZoom { name, factor } => {
                if wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod) || crate::privileged::zoom_any() {
                    crate::zoom::set(wm, &name, factor);
                } else {
                    eprintln!("luneo-wm: set_zoom from a client that isn't luneod: ignored");
                }
            }
            // v10 (A-13): luneod's only (test monitors), any client in a debug test guest.
            R::CreateVirtualOutput { .. } | R::RemoveVirtualOutput { .. } | R::ShowTestSeats { .. }
                if !(wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod) || crate::privileged::vout_any()) =>
            {
                eprintln!("luneo-wm: a virtual output request from a client that isn't luneod: ignored");
            }
            R::CreateVirtualOutput { name, width, height, scale, app_id } => {
                crate::vout::create(wm, resource, &name, width, height, scale, &app_id);
            }
            R::RemoveVirtualOutput { name } => crate::vout::remove(wm, &resource.id(), &name),
            // v24 (B-183): luneod's only.
            R::CreateNetworkOutput { .. } | R::RemoveNetworkOutput { .. } | R::NetworkTouch { .. }
                if !(wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod) || crate::privileged::vout_any()) =>
            {
                eprintln!("luneo-wm: a network display request from a client that isn't luneod: ignored");
            }
            R::CreateNetworkOutput { name, width, height, refresh, scale, serial } => {
                crate::netout::create(wm, resource.id(), &name, width, height, refresh, scale, &serial);
            }
            R::RemoveNetworkOutput { name } => crate::netout::remove(wm, &resource.id(), &name),
            R::NetworkTouch { name, kind, id, x, y } => crate::touch::network(wm, &resource.id(), &name, kind, id, x, y),
            R::GetLatency { section } => resource.latency(section, wm.lat.report(section)),
            R::ShowTestSeats { on } => {
                if let Some(c) = wm.proto.clients.iter_mut().find(|c| c.res == *resource) {
                    c.show_seats = on != 0;
                }
            }
            R::ClaimProcess { name, pid } => {
                let allowed =
                    wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod) || crate::privileged::vout_any();
                if !allowed {
                    eprintln!("luneo-wm: a virtual output request from a client that isn't luneod: ignored");
                }
                let client_pid = _client.get_credentials(_dh).map(|c| c.pid).unwrap_or(0);
                let ok = allowed && crate::vout::claim_process(wm, &resource.id(), client_pid, &name, pid);
                // The answer (A-15), so the program starts only once it is claimed.
                resource.claim_done(name, pid, ok as u32);
            }
            // v11 (A-14): luneod's only (MCP input on test monitors), any client in a debug test guest.
            R::RouteVirtualKeyboard { keyboard, name } => {
                let allowed =
                    wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod) || crate::privileged::vout_any();
                let ok = if allowed {
                    crate::vkbd::route(wm, _client, keyboard, &name)
                } else {
                    eprintln!("luneo-wm: route_virtual_keyboard from a client that isn't luneod: ignored");
                    false
                };
                // The answer (A-16), so the client types only after ok 1.
                resource.keyboard_routed(keyboard, name, ok as u32);
            }
            R::RouteVirtualKeyboardWindow { keyboard, window } => {
                let luneod = wm.proto.clients.iter().any(|c| c.res == *resource && c.luneod);
                let ok = if luneod {
                    crate::vkbd::route_window(wm, _client, keyboard, window)
                } else {
                    eprintln!("luneo-wm: route_virtual_keyboard_window from a client that isn't luneod: ignored");
                    false
                };
                resource.keyboard_routed(keyboard, format!("window:{window}"), ok as u32);
            }
            R::Unbind { id } => {
                if let Some(c) = wm.proto.clients.iter_mut().find(|c| c.res == *resource) {
                    c.binds.retain(|b| b.id != id);
                    c.buttons.retain(|b| b.id != id);
                }
                // Unbinding the lock key ends inhibition (constraints.rs).
                crate::constraints::update(wm);
            }
        }
    }

    fn destroyed(wm: &mut Wm, _client: smithay::reexports::wayland_server::backend::ClientId, resource: &LuneoWmV1, _: &()) {
        let had_restorer = restorer_bound(wm);
        let had_zoomer = zoomer_bound(wm);
        wm.proto.clients.retain(|c| c.res.id() != resource.id());
        // Nobody left who could take a zoom back (luneod restarts, crashed): it ends (A-12).
        if had_zoomer && !zoomer_bound(wm) {
            crate::zoom::reset(wm);
            // No luneod: the rescue terminal opens unless it comes back.
            crate::rescue::arm(wm);
        }
        // The last client that could restore minimized windows is gone (luneod restarts, crashed):
        // they all come back, none stays out of reach (A-10).
        if had_restorer && !restorer_bound(wm) {
            let hidden: Vec<u32> = wm.wins.iter().filter(|w| w.minimized).map(|w| w.id).collect();
            if !hidden.is_empty() {
                eprintln!("luneo-wm: no luneod left: {} minimized window(s) restored", hidden.len());
            }
            for id in hidden {
                wm.set_minimized(id, 0);
            }
        }
        wm.held_binds.retain(|h| h.res.id() != resource.id());
        crate::keycap::cancel(wm, resource);
        crate::outputs::client_gone(wm, &resource.id());
        crate::vout::client_gone(wm, &resource.id());
        crate::netout::client_gone(wm, &resource.id());
        // luneod gone: no rescue keys known, inhibitors end (constraints.rs).
        crate::constraints::update(wm);
    }
}

#[cfg(test)]
mod tests {
    use super::server::luneo_wm_v1 as w;

    /// Clients built against an older v18 XML decode messages by opcode: a new request or event
    /// goes at the end of the interface, never between (A-10 review). v18 started over.
    #[test]
    fn opcodes_of_released_messages_stay() {
        let req = [
            (w::REQ_DESTROY_OPCODE, 0),
            (w::REQ_FOCUS_WINDOW_OPCODE, 1),
            (w::REQ_CLOSE_WINDOW_OPCODE, 2),
            (w::REQ_MOVE_WINDOW_OPCODE, 3),
            (w::REQ_NAME_WORKSPACE_OPCODE, 4),
            (w::REQ_GO_OPCODE, 5),
            (w::REQ_SWAP_OPCODE, 6),
            (w::REQ_MAP_OPCODE, 7),
            (w::REQ_BIND_OPCODE, 8),
            (w::REQ_TEST_KEY_OPCODE, 9),
            (w::REQ_UNBIND_OPCODE, 10),
            (w::REQ_SET_FLOATING_OPCODE, 11),
            (w::REQ_SET_FULLSCREEN_OPCODE, 12),
            (w::REQ_SET_LAYOUT_OPCODE, 13),
            (w::REQ_BIND_BUTTON_OPCODE, 14),
            (w::REQ_TEST_MODS_OPCODE, 15),
            (w::REQ_GET_WORLD_SURFACE_OPCODE, 16),
            (w::REQ_SET_BIND_FLAGS_OPCODE, 17),
            (w::REQ_EXPECT_LOCKER_OPCODE, 18),
            (w::REQ_SET_MAXIMIZED_OPCODE, 19),
            (w::REQ_DISABLE_OUTPUT_OPCODE, 20),
            (w::REQ_SET_MINIMIZED_OPCODE, 21),
            (w::REQ_SET_WINDOW_GEOMETRY_OPCODE, 22),
            (w::REQ_QUERY_POINTER_OPCODE, 23),
            (w::REQ_FOCUS_WINDOW_QUIET_OPCODE, 24),
            (w::REQ_CAPTURE_NEXT_KEY_OPCODE, 25),
            (w::REQ_CANCEL_CAPTURE_OPCODE, 26),
            (w::REQ_SET_ZOOM_OPCODE, 27),
            (w::REQ_CREATE_VIRTUAL_OUTPUT_OPCODE, 28),
            (w::REQ_REMOVE_VIRTUAL_OUTPUT_OPCODE, 29),
            (w::REQ_CLAIM_PROCESS_OPCODE, 30),
            (w::REQ_ROUTE_VIRTUAL_KEYBOARD_OPCODE, 31),
            (w::REQ_SHOW_TEST_SEATS_OPCODE, 32),
            (w::REQ_MOVE_WINDOW_TO_OPCODE, 33),
            (w::REQ_SHOW_WORKSPACE_OPCODE, 34),
            (w::REQ_RESET_LAYOUT_OPCODE, 35),
            (w::REQ_SET_HEADER_OPCODE, 36),
        ];
        let evt = [
            (w::EVT_WORKSPACE_OPCODE, 0),
            (w::EVT_WORKSPACE_REMOVED_OPCODE, 1),
            (w::EVT_WINDOW_OPCODE, 2),
            (w::EVT_WINDOW_PLACE_OPCODE, 3),
            (w::EVT_WINDOW_CLOSED_OPCODE, 4),
            (w::EVT_FOCUS_OPCODE, 5),
            (w::EVT_CAMERA_OPCODE, 6),
            (w::EVT_MAP_STATE_OPCODE, 7),
            (w::EVT_BIND_PRESSED_OPCODE, 8),
            (w::EVT_WINDOW_STATE_OPCODE, 9),
            (w::EVT_BIND_RELEASED_OPCODE, 10),
            (w::EVT_WINDOW_URGENT_OPCODE, 11),
            (w::EVT_OUTPUT_OPCODE, 12),
            (w::EVT_OUTPUT_REMOVED_OPCODE, 13),
            (w::EVT_DONE_OPCODE, 14),
            (w::EVT_WINDOW_FLAGS_OPCODE, 15),
            (w::EVT_POINTER_OPCODE, 16),
            (w::EVT_KEY_CAPTURED_OPCODE, 17),
            (w::EVT_CLAIM_DONE_OPCODE, 18),
            (w::EVT_TEST_SEAT_OPCODE, 19),
            (w::EVT_KEYBOARD_ROUTED_OPCODE, 20),
            (w::EVT_WINDOW_HANDLE_OPCODE, 21),
            (w::EVT_SUPER_HELD_OPCODE, 22),
        ];
        for (i, (got, want)) in req.iter().chain(evt.iter()).enumerate() {
            assert_eq!(*got, *want, "message {i}: opcode moved");
        }
    }
}
