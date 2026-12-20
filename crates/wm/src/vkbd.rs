//! zwp_virtual_keyboard_v1 (Smithay's global, luneod only: `privileged::virtual_keyboard`) with
//! luneo-wm's own request handling:
//! - while the session is locked its keys and modifiers are dropped (W6). Virtual keys go straight
//!   to the keyboard focus, which is the lock surface then: no agent or MCP typing into the
//!   password field.
//! - every wl_keyboard gets the keymap of the virtual keyboard that types into it before its first
//!   key (A-04). Smithay keeps one "active keymap" for the whole seat, but a wl_keyboard created
//!   while a virtual keymap was active got the seat's keymap: the next key of a virtual keyboard
//!   with the same keymap (wtype run twice, luneod after a restart) was read with the seat's
//!   keymap (code 1 → Escape). luneo-wm tracks which keymap each wl_keyboard holds instead
//!   (`Ledger`), and gives the seat's keymap back before the next key of a real keyboard.
//! - a board routed to a virtual output (luneo_wm_v1 route_virtual_keyboard, A-14) types into
//!   that output's test seat (tseat.rs); while that output is gone its keys are dropped, never
//!   sent to the person's seat. While locked they are dropped like every virtual key. A refused
//!   route (v13, A-16: keyboard_routed ok 0) drops the board: its keys go nowhere until a later
//!   route is accepted, so a keyboard meant for a test monitor never types on the person's seat.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::os::fd::OwnedFd;

use smithay::input::keyboard::{KeymapFile, xkb};
use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1::{
    self, ZwpVirtualKeyboardV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_keyboard::{KeyState, KeymapFormat, WlKeyboard};
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::virtual_keyboard::{VirtualKeyboardManagerState, VirtualKeyboardUserData};

use crate::state::Wm;

/// Virtual keyboards and the keymaps they gave to clients.
#[derive(Default)]
pub struct Vkbds {
    boards: HashMap<ObjectId, Board>,
    ledger: Ledger<WlKeyboard, ObjectId>,
    /// Boards routed to a virtual output's test seat (A-14), or dropped after a refused route
    /// (A-16). A board not listed types into the person's seat.
    routes: HashMap<ObjectId, Route>,
}

/// Where a routed board's keys go.
#[derive(Debug, Clone, PartialEq)]
enum Route {
    /// The test seat of the virtual output of this name (nowhere while it is gone).
    Output(String),
    /// Nowhere: its last route was refused (A-16).
    Dropped,
    /// Into this window without its focus (route_virtual_keyboard_window, v23, B-155).
    Window(u32),
}

/// The route after route_virtual_keyboard(`name`) and whether it was accepted (keyboard_routed's
/// ok): None = the person's seat (empty name). A name without a test seat drops the board, it
/// never falls back to the person's seat (A-16).
fn route_for(name: &str, has_seat: bool) -> (Option<Route>, bool) {
    if name.is_empty() {
        (None, true)
    } else if has_seat {
        (Some(Route::Output(name.to_string())), true)
    } else {
        (Some(Route::Dropped), false)
    }
}

/// One virtual keyboard: its keymap and its last modifiers (serialized for that keymap).
struct Board {
    keymap: KeymapFile,
    id: u64,
    mods: [u32; 4],
}

/// Which wl_keyboards hold a virtual keyboard's keymap instead of the seat's: the keymap id
/// (None: some virtual keymap, state unknown, resend before the next virtual key) and the board
/// that sent it. A wl_keyboard not listed holds the seat's keymap: Smithay sends that one to
/// every new one.
pub struct Ledger<K, B> {
    given: Vec<(K, Option<u64>, B)>,
}

impl<K, B> Default for Ledger<K, B> {
    fn default() -> Self {
        Ledger { given: Vec::new() }
    }
}

impl<K: PartialEq, B: PartialEq> Ledger<K, B> {
    /// Whether `kbd` must get keymap `id` (and its modifiers) before a key of that keymap.
    pub fn needs(&self, kbd: &K, id: u64) -> bool {
        !self.given.iter().any(|(k, held, _)| k == kbd && *held == Some(id))
    }

    /// `kbd` got keymap `id` from `board` (after a successful send).
    pub fn held(&mut self, kbd: K, id: u64, board: B) {
        match self.given.iter_mut().find(|(k, _, _)| *k == kbd) {
            Some(e) => {
                e.1 = Some(id);
                e.2 = board;
            }
            None => self.given.push((kbd, Some(id), board)),
        }
    }

    /// The keyboards for which `pred` holds keep a virtual keymap but get it (and its modifiers)
    /// again before the next virtual key: a failed send, or a focus change (`enter` sent the
    /// seat's modifiers, which the client reads with the virtual keymap).
    pub fn unsure(&mut self, pred: impl Fn(&K) -> bool) {
        for e in self.given.iter_mut().filter(|e| pred(&e.0)) {
            e.1 = None;
        }
    }

    /// The wl_keyboards that need the seat's keymap again (before a real key); they hold it after.
    pub fn take_back(&mut self) -> Vec<K> {
        self.given.drain(..).map(|(k, _, _)| k).collect()
    }

    /// Those that hold `board`'s keymap, when it goes away: the seat's keymap again, so no
    /// modifier of the dead board stays held and a board with the same keymap sends it anew.
    pub fn take_back_board(&mut self, board: &B) -> Vec<K> {
        let (back, keep) = self.given.drain(..).partition(|(_, _, b)| b == board);
        self.given = keep;
        back.into_iter().map(|(k, _, _)| k).collect()
    }

    fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        self.given.retain(|(k, _, _)| keep(k));
    }
}

/// Whether a virtual keyboard request is input that the lock drops.
fn dropped_while_locked(request: &zwp_virtual_keyboard_v1::Request) -> bool {
    matches!(request, zwp_virtual_keyboard_v1::Request::Key { .. } | zwp_virtual_keyboard_v1::Request::Modifiers { .. })
}

/// The id of a keymap (its text, like Smithay's KeymapFileId).
fn keymap_id(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Largest keymap luneo-wm reads (a full keymap is ~100 KiB).
const MAX_KEYMAP: u32 = 4 << 20;

/// The keymap text: `size` bytes from the start of the client's file, up to the first NUL. Read,
/// not mapped: a size past the end of the file (or a file shrunk later) would be SIGBUS in a
/// mapping; here it is an error.
fn read_keymap(file: &std::fs::File, size: u32) -> Result<String, String> {
    use std::os::unix::fs::FileExt;
    if size == 0 || size > MAX_KEYMAP {
        return Err(format!("keymap size {size} refused"));
    }
    let mut buf = vec![0u8; size as usize];
    file.read_exact_at(&mut buf, 0).map_err(|e| format!("keymap not readable ({size} bytes): {e}"))?;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    buf.truncate(end);
    String::from_utf8(buf).map_err(|_| "keymap is not UTF-8".to_string())
}

fn load_keymap(format: u32, fd: OwnedFd, size: u32) -> Option<(KeymapFile, u64)> {
    if format != KeymapFormat::XkbV1 as u32 {
        eprintln!("luneo-wm: virtual keyboard: unsupported keymap format {format}");
        return None;
    }
    let text = match read_keymap(&std::fs::File::from(fd), size) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("luneo-wm: virtual keyboard: {e}");
            return None;
        }
    };
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    match xkb::Keymap::new_from_string(&context, text, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS) {
        Some(k) => Some((KeymapFile::new(&k), keymap_id(&k.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)))),
        None => {
            eprintln!("luneo-wm: virtual keyboard: invalid keymap");
            None
        }
    }
}

/// The focused client's wl_keyboards that hold `board`'s keymap, sending it first where it lacks
/// it, with the board's modifiers after it (a new keymap resets the client's state). `true`: sent
/// now. A keyboard whose keymap could not be sent is left out (its keys would be misread).
fn focused_kbds(wm: &mut Wm, board: &ObjectId) -> Vec<(WlKeyboard, bool)> {
    let keyboard = match wm.vkbd.routes.get(board) {
        // A routed board's keys go to its output's test seat or nowhere (A-14).
        Some(Route::Output(name)) => {
            let name = name.clone();
            crate::vout::woken(wm, &name);
            match crate::tseat::keyboard(wm, &name) {
                Some(k) => k,
                None => return Vec::new(),
            }
        }
        // Its route was refused: nowhere (A-16). Into a window: window_key, not the focus.
        Some(Route::Dropped | Route::Window(_)) => return Vec::new(),
        None => wm.seat.get_keyboard().expect("seat keyboard"),
    };
    let Some(client) = keyboard.current_focus().and_then(|s| s.client()) else { return Vec::new() };
    let kbds: Vec<WlKeyboard> = keyboard.client_keyboards(&client).collect();
    with_board_keymap(wm, board, kbds)
}

/// `kbds` with `board`'s keymap (sent where they don't hold it yet, with its modifiers: true).
fn with_board_keymap(wm: &mut Wm, board: &ObjectId, kbds: Vec<WlKeyboard>) -> Vec<(WlKeyboard, bool)> {
    let Some(b) = wm.vkbd.boards.get(board) else { return Vec::new() };
    let ledger = &mut wm.vkbd.ledger;
    ledger.retain(|k| k.is_alive());
    let mut out = Vec::new();
    for kbd in kbds {
        if !ledger.needs(&kbd, b.id) {
            // Same keymap from another board: this one types now (and may hold modifiers), so
            // its going away must give the seat keymap back.
            ledger.held(kbd.clone(), b.id, board.clone());
            out.push((kbd, false));
            continue;
        }
        match b.keymap.send(&kbd) {
            Ok(()) => {
                ledger.held(kbd.clone(), b.id, board.clone());
                let [d, l, k, g] = b.mods;
                kbd.modifiers(SERIAL_COUNTER.next_serial().into(), d, l, k, g);
                out.push((kbd, true));
            }
            Err(e) => {
                eprintln!("luneo-wm: virtual keyboard: keymap not sent: {e}");
                // Whatever it held before (seat's or a virtual keymap) it still holds.
                ledger.unsure(|k| *k == kbd);
            }
        }
    }
    out
}

/// The seat's keymap to `kbds` (they held a virtual one), the focused client's ones with the
/// seat's modifiers (as Smithay does on a keymap change).
fn seat_keymap_to(wm: &mut Wm, kbds: Vec<WlKeyboard>) {
    let kbds: Vec<WlKeyboard> = kbds.into_iter().filter(|k| k.is_alive()).collect();
    if kbds.is_empty() {
        return;
    }
    let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
    let seat_map = keyboard.with_xkb_state(wm, |ctx| {
        let xkb = ctx.xkb().lock().unwrap();
        // SAFETY: only read, the keymap is not changed here.
        KeymapFile::new(unsafe { xkb.keymap() })
    });
    let mods = keyboard.modifier_state().serialized;
    let focus = keyboard.current_focus().and_then(|s| s.client()).map(|c| c.id());
    for kbd in kbds {
        // A failed send (no temporary file for an old wl_keyboard) is only logged: rare, and the
        // keyboard is then no longer tracked.
        if let Err(e) = seat_map.send(&kbd) {
            eprintln!("luneo-wm: seat keymap not sent: {e}");
            continue;
        }
        if focus.is_some() && kbd.client().map(|c| c.id()) == focus {
            kbd.modifiers(
                SERIAL_COUNTER.next_serial().into(),
                mods.depressed,
                mods.latched,
                mods.locked,
                mods.layout_effective,
            );
        }
    }
}

/// Before a real key: every wl_keyboard holding a virtual keymap gets the seat's keymap back.
pub fn seat_keymap_back(wm: &mut Wm) {
    let kbds = wm.vkbd.ledger.take_back();
    seat_keymap_to(wm, kbds);
}

/// The seat's keymap changed (`[input]` reloaded): Smithay sent it to every wl_keyboard, so none
/// holds a virtual keymap any more; the next virtual key sends its keymap again.
pub fn seat_keymap_changed(wm: &mut Wm) {
    let _ = wm.vkbd.ledger.take_back();
}

/// Keyboard focus moved to `client`: its `enter` carried the seat's modifiers, which a keyboard
/// holding a virtual keymap reads with that keymap; the next virtual key resends keymap and
/// modifiers there.
pub fn focus_changed(wm: &mut Wm, client: Option<&Client>) {
    let Some(id) = client.map(|c| c.id()) else { return };
    wm.vkbd.ledger.unsure(|k| k.client().is_some_and(|c| c.id() == id));
}

/// route_virtual_keyboard_window (v23, B-155): `client`'s virtual keyboard `id` types into window
/// `window` without its focus (0: the person's seat again). False when refused: the board, if it
/// exists, is dropped (as a refused route_virtual_keyboard).
pub fn route_window(wm: &mut Wm, client: &Client, id: u32, window: u32) -> bool {
    let Ok(kb) = client.object_from_protocol_id::<ZwpVirtualKeyboardV1>(&wm.dh, id) else {
        eprintln!("luneo-wm: route_virtual_keyboard_window: no virtual keyboard {id} of this client; refused");
        return false;
    };
    let route = match window {
        0 => None,
        w if wm.win(w).and_then(|w| w.surface()).is_some() => Some(Route::Window(w)),
        w => {
            eprintln!("luneo-wm: route_virtual_keyboard_window: no window {w} with a surface; keyboard dropped");
            Some(Route::Dropped)
        }
    };
    let ok = route != Some(Route::Dropped);
    match route {
        Some(r) => wm.vkbd.routes.insert(kb.id(), r),
        None => wm.vkbd.routes.remove(&kb.id()),
    };
    ok
}

/// A key of `board` into window `id` without its focus: enter, the board's modifiers, the key,
/// leave; a client that had the focus on another of its surfaces gets that enter back.
fn window_key(wm: &mut Wm, board: &ObjectId, id: u32, time: u32, key: u32, state: KeyState) {
    let Some(surface) = wm.win(id).and_then(|w| w.surface()) else { return };
    let Some(client) = surface.client() else { return };
    let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
    let focus = keyboard.current_focus();
    let mods = wm.vkbd.boards.get(board).map_or([0; 4], |b| b.mods);
    let kbds: Vec<WlKeyboard> = keyboard.client_keyboards(&client).collect();
    if focus.as_ref() == Some(&surface) {
        for (kbd, _) in with_board_keymap(wm, board, kbds) {
            kbd.key(SERIAL_COUNTER.next_serial().into(), time, key, state);
        }
        return;
    }
    // The client's other surface with the focus (same client): it leaves for the key.
    let had = focus.filter(|f| f.client().is_some_and(|c| c.id() == client.id()));
    let seat_mods = keyboard.modifier_state().serialized;
    for (kbd, _) in with_board_keymap(wm, board, kbds) {
        let serial = || SERIAL_COUNTER.next_serial().into();
        if let Some(f) = &had {
            kbd.leave(serial(), f);
        }
        kbd.enter(serial(), &surface, Vec::new());
        let [d, l, k, g] = mods;
        kbd.modifiers(serial(), d, l, k, g);
        kbd.key(serial(), time, key, state);
        kbd.leave(serial(), &surface);
        if let Some(f) = &had {
            kbd.enter(serial(), f, Vec::new());
            kbd.modifiers(serial(), seat_mods.depressed, seat_mods.latched, seat_mods.locked, seat_mods.layout_effective);
        }
    }
    // Those keyboards hold the board's keymap now (the ledger knows): the seat's goes back
    // before the next real key.
}

/// route_virtual_keyboard (luneo_wm_v1 v11, A-14): `client`'s virtual keyboard with protocol id
/// `id` types into virtual output `name`'s test seat (empty: the person's seat again). False when
/// refused (keyboard_routed ok 0, v13): the board, if it exists, is dropped from now on (A-16).
pub fn route(wm: &mut Wm, client: &Client, id: u32, name: &str) -> bool {
    let Ok(kb) = client.object_from_protocol_id::<ZwpVirtualKeyboardV1>(&wm.dh, id) else {
        eprintln!("luneo-wm: route_virtual_keyboard: no virtual keyboard {id} of this client; refused");
        return false;
    };
    let has_seat = !name.is_empty() && crate::tseat::keyboard(wm, name).is_some();
    let (route, ok) = route_for(name, has_seat);
    if !ok {
        eprintln!("luneo-wm: route_virtual_keyboard: no virtual output {name:?} with a test seat; keyboard dropped");
    }
    match route {
        Some(r) => wm.vkbd.routes.insert(kb.id(), r),
        None => wm.vkbd.routes.remove(&kb.id()),
    };
    ok
}

impl Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData<Wm>> for Wm {
    fn request(
        wm: &mut Wm,
        client: &Client,
        resource: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        _data: &VirtualKeyboardUserData<Wm>,
        dh: &DisplayHandle,
        _init: &mut DataInit<'_, Wm>,
    ) {
        use zwp_virtual_keyboard_v1::Request as R;
        if crate::lock::drops_virtual_input(wm) && dropped_while_locked(&request) {
            return;
        }
        let id = resource.id();
        match request {
            R::Keymap { size: 0, .. } => {
                // Ignored like an invalid keymap (read_keymap refuses it too), with the sender's pid:
                // seen in the wm guest's lock tests, client unknown (b-03).
                let pid = client.get_credentials(dh).map(|c| c.pid).unwrap_or(0);
                eprintln!("luneo-wm: empty virtual keyboard keymap from pid {pid} ignored");
            }
            R::Keymap { format, fd, size } => {
                if let Some((keymap, kid)) = load_keymap(format, fd, size) {
                    // The modifiers stay (as in Smithay); luneod sends its held ones after a keymap.
                    let mods = wm.vkbd.boards.get(&id).map_or([0; 4], |b| b.mods);
                    wm.vkbd.boards.insert(id, Board { keymap, id: kid, mods });
                }
            }
            R::Key { time, key, state } => {
                if !wm.vkbd.boards.contains_key(&id) {
                    resource.post_error(zwp_virtual_keyboard_v1::Error::NoKeymap, "`key` sent before keymap.");
                    return;
                }
                let state = if state == 1 { KeyState::Pressed } else { KeyState::Released };
                if let Some(Route::Window(w)) = wm.vkbd.routes.get(&id) {
                    let w = *w;
                    return window_key(wm, &id, w, time, key, state);
                }
                // A test guest's typing counts as the person's (latency.rs tests; never luneod's
                // typing in a real session).
                if state == KeyState::Pressed && crate::privileged::latency_from_vkbd() {
                    let to = wm.seat.get_keyboard().and_then(|k| k.current_focus()).and_then(|f| f.client()).map(|c| c.id());
                    wm.lat.input(to);
                }
                for (kbd, _) in focused_kbds(wm, &id) {
                    kbd.key(SERIAL_COUNTER.next_serial().into(), time, key, state);
                }
            }
            R::Modifiers { mods_depressed, mods_latched, mods_locked, group } => {
                let Some(b) = wm.vkbd.boards.get_mut(&id) else {
                    resource.post_error(zwp_virtual_keyboard_v1::Error::NoKeymap, "`modifiers` sent before keymap.");
                    return;
                };
                b.mods = [mods_depressed, mods_latched, mods_locked, group];
                // Routed into a window: the next key carries them.
                if matches!(wm.vkbd.routes.get(&id), Some(Route::Window(_))) {
                    return;
                }
                for (kbd, fresh) in focused_kbds(wm, &id) {
                    // A keyboard that got the keymap just now got these modifiers with it.
                    if !fresh {
                        kbd.modifiers(SERIAL_COUNTER.next_serial().into(), mods_depressed, mods_latched, mods_locked, group);
                    }
                }
            }
            _ => {}
        }
    }

    fn destroyed(wm: &mut Wm, _client: ClientId, resource: &ZwpVirtualKeyboardV1, _data: &VirtualKeyboardUserData<Wm>) {
        let id = resource.id();
        wm.vkbd.boards.remove(&id);
        wm.vkbd.routes.remove(&id);
        let kbds = wm.vkbd.ledger.take_back_board(&id);
        seat_keymap_to(wm, kbds);
    }
}

smithay::reexports::wayland_server::delegate_global_dispatch!(Wm: [
    smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1: smithay::wayland::virtual_keyboard::VirtualKeyboardManagerGlobalData
] => VirtualKeyboardManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(Wm: [
    smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1: ()
] => VirtualKeyboardManagerState);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_modifiers_are_dropped_while_locked() {
        use zwp_virtual_keyboard_v1::Request as R;
        assert!(dropped_while_locked(&R::Key { time: 0, key: 30, state: 1 }));
        assert!(dropped_while_locked(&R::Modifiers { mods_depressed: 4, mods_latched: 0, mods_locked: 0, group: 0 }));
        assert!(!dropped_while_locked(&R::Destroy));
    }

    /// Gives keymap `id` from `board` where needed, like focused_kbds: whether it was sent.
    fn give(l: &mut Ledger<&'static str, u8>, kbd: &'static str, id: u64, board: u8) -> bool {
        let send = l.needs(&kbd, id);
        l.held(kbd, id, board);
        send
    }

    /// A-04: a wl_keyboard created after another one got a virtual keymap holds the seat's keymap;
    /// a virtual keyboard with that same keymap must still send it there before its first key.
    #[test]
    fn every_keyboard_gets_the_virtual_keymap_before_its_first_key() {
        let mut l = Ledger::default();
        assert!(give(&mut l, "kitty1", 7, 1), "first key: keymap first");
        assert!(!give(&mut l, "kitty1", 7, 1), "same keymap again: no resend");
        // A new client's wl_keyboard (Smithay sent it the seat's keymap), same virtual keymap.
        assert!(give(&mut l, "kitty2", 7, 1));
        // A second virtual keyboard with another keymap, then the first one again.
        assert!(give(&mut l, "kitty2", 9, 2));
        assert!(give(&mut l, "kitty2", 7, 1));
        // A real key: both get the seat's keymap back, the next virtual key resends.
        let mut back = l.take_back();
        back.sort();
        assert_eq!(back, ["kitty1", "kitty2"]);
        assert!(l.take_back().is_empty());
        assert!(give(&mut l, "kitty1", 7, 1));
    }

    /// Review 1: a board that goes away takes its keymap (and held modifiers) along; a new board
    /// with the identical keymap (luneod after a restart) sends keymap and modifiers again.
    #[test]
    fn a_destroyed_board_gives_the_seat_keymap_back() {
        let mut l = Ledger::default();
        give(&mut l, "kitty1", 7, 1);
        give(&mut l, "kitty2", 9, 2);
        assert_eq!(l.take_back_board(&1), ["kitty1"]);
        assert!(l.needs(&"kitty1", 7));
        assert!(!l.needs(&"kitty2", 9), "the other board's keyboard is untouched");
        assert!(give(&mut l, "kitty1", 7, 3));
    }

    /// Re-review: two boards with one keymap; the second types (holds Super) and disconnects:
    /// its keyboards get the seat keymap back although the first board sent the keymap.
    #[test]
    fn the_board_that_typed_last_owns_the_keyboard() {
        let mut l = Ledger::default();
        assert!(give(&mut l, "kitty", 7, 1));
        assert!(!give(&mut l, "kitty", 7, 2), "same keymap: nothing resent");
        assert_eq!(l.take_back_board(&2), ["kitty"], "board 2 goes away: seat keymap and modifiers");
        assert!(l.needs(&"kitty", 7));
        assert!(l.take_back_board(&1).is_empty());
    }

    /// Review 2 and 3: after a focus change (or a failed send) the keyboard still holds a virtual
    /// keymap, gets it again before the next virtual key and the seat's one before a real key.
    #[test]
    fn unsure_keyboards_get_the_keymap_again() {
        let mut l = Ledger::default();
        give(&mut l, "kitty1", 7, 1);
        give(&mut l, "kitty2", 7, 1);
        l.unsure(|k| *k == "kitty1");
        assert!(l.needs(&"kitty1", 7));
        assert!(!l.needs(&"kitty2", 7));
        let mut back = l.take_back();
        back.sort();
        assert_eq!(back, ["kitty1", "kitty2"], "still taken back before a real key");
        // A keyboard never given anything stays untracked when a send to it fails.
        l.unsure(|k| *k == "kitty3");
        assert!(l.take_back().is_empty());
    }

    /// Review 4: a size past the end of the file is an error, not SIGBUS; text ends at the NUL.
    #[test]
    fn keymap_sizes_past_the_file_are_refused() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("luneo-wm-vkbd-test-{}", std::process::id()));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"xkb_keymap {}\0").unwrap();
        let f = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read_keymap(&f, 14).unwrap(), "xkb_keymap {}");
        assert_eq!(read_keymap(&f, 5).unwrap(), "xkb_k");
        assert!(read_keymap(&f, 4096).is_err(), "size past the end of the file");
        assert!(read_keymap(&f, 0).is_err());
        assert!(read_keymap(&f, MAX_KEYMAP + 1).is_err());
    }

    /// A-16: a refused route drops the board (never the person's seat); an accepted one names
    /// the output; an empty name gives the person's seat back.
    #[test]
    fn a_refused_route_drops_the_keyboard() {
        assert_eq!(route_for("LUNEO-TEST-gone", false), (Some(Route::Dropped), false));
        assert_eq!(route_for("LUNEO-TEST-x", true), (Some(Route::Output("LUNEO-TEST-x".into())), true));
        assert_eq!(route_for("", false), (None, true));
        assert_eq!(route_for("", true), (None, true));
    }

    #[test]
    fn keymap_ids_follow_the_text() {
        assert_eq!(keymap_id("xkb_keymap {a}"), keymap_id("xkb_keymap {a}"));
        assert_ne!(keymap_id("xkb_keymap {a}"), keymap_id("xkb_keymap {b}"));
    }
}
