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
    ledger: Ledger<WlKeyboard>,
}

/// One virtual keyboard: its keymap and its last modifiers (serialized for that keymap).
struct Board {
    keymap: KeymapFile,
    id: u64,
    mods: [u32; 4],
}

/// Which wl_keyboards hold a virtual keyboard's keymap instead of the seat's (by keymap id).
/// A wl_keyboard not listed holds the seat's keymap: Smithay sends that one to every new one.
pub struct Ledger<K> {
    given: Vec<(K, u64)>,
}

impl<K> Default for Ledger<K> {
    fn default() -> Self {
        Ledger { given: Vec::new() }
    }
}

impl<K: PartialEq> Ledger<K> {
    /// `kbd` is about to get keys with keymap `id`: whether the keymap must be sent first.
    pub fn give(&mut self, kbd: K, id: u64) -> bool {
        match self.given.iter_mut().find(|(k, _)| *k == kbd) {
            Some((_, held)) if *held == id => false,
            Some((_, held)) => {
                *held = id;
                true
            }
            None => {
                self.given.push((kbd, id));
                true
            }
        }
    }

    /// The wl_keyboards that need the seat's keymap again (before a real key); they hold it after.
    pub fn take_back(&mut self) -> Vec<K> {
        self.given.drain(..).map(|(k, _)| k).collect()
    }

    fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        self.given.retain(|(k, _)| keep(k));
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

fn load_keymap(format: u32, fd: OwnedFd, size: u32) -> Option<(KeymapFile, u64)> {
    if format != KeymapFormat::XkbV1 as u32 {
        eprintln!("luneo-wm: virtual keyboard: unsupported keymap format {format}");
        return None;
    }
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    // SAFETY: the fd is mapped read-only for the length the client gave.
    let keymap = unsafe {
        xkb::Keymap::new_from_fd(&context, fd, size as usize, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)
    };
    match keymap {
        Ok(Some(k)) => Some((KeymapFile::new(&k), keymap_id(&k.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)))),
        Ok(None) => {
            eprintln!("luneo-wm: virtual keyboard: invalid keymap");
            None
        }
        Err(e) => {
            eprintln!("luneo-wm: virtual keyboard: keymap not readable: {e}");
            None
        }
    }
}

/// The focused client's wl_keyboards, each with `board`'s keymap (sent first where it lacks it,
/// with the board's modifiers after it: a new keymap resets the client's state). `true`: sent now.
fn focused_kbds(wm: &mut Wm, board: &ObjectId) -> Vec<(WlKeyboard, bool)> {
    let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
    let Some(client) = keyboard.current_focus().and_then(|s| s.client()) else { return Vec::new() };
    let kbds: Vec<WlKeyboard> = keyboard.client_keyboards(&client).collect();
    let Some(b) = wm.vkbd.boards.get(board) else { return Vec::new() };
    wm.vkbd.ledger.retain(|k| k.is_alive());
    kbds.into_iter()
        .map(|kbd| {
            let fresh = wm.vkbd.ledger.give(kbd.clone(), b.id);
            if fresh {
                if let Err(e) = b.keymap.send(&kbd) {
                    eprintln!("luneo-wm: virtual keyboard: keymap not sent: {e}");
                }
                let [d, l, k, g] = b.mods;
                kbd.modifiers(SERIAL_COUNTER.next_serial().into(), d, l, k, g);
            }
            (kbd, fresh)
        })
        .collect()
}

/// Before a real key: every wl_keyboard holding a virtual keymap gets the seat's keymap back,
/// the focused client's ones with the seat's modifiers (as Smithay does on a keymap change).
pub fn seat_keymap_back(wm: &mut Wm) {
    wm.vkbd.ledger.retain(|k| k.is_alive());
    let kbds = wm.vkbd.ledger.take_back();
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
        if let Err(e) = seat_map.send(&kbd) {
            eprintln!("luneo-wm: seat keymap not sent: {e}");
        }
        if kbd.client().map(|c| c.id()) == focus && focus.is_some() {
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
                // xkbcommon's new_from_fd hands `size - 1` to libxkbcommon: an empty keymap panics
                // (debug) or reads past the mapping (release). Ignored, like an invalid keymap.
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
        wm.vkbd.boards.remove(&resource.id());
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

    /// A-04: a wl_keyboard created after another one got a virtual keymap holds the seat's keymap;
    /// a virtual keyboard with that same keymap must still send it there before its first key.
    #[test]
    fn every_keyboard_gets_the_virtual_keymap_before_its_first_key() {
        let mut l = Ledger::default();
        assert!(l.give("kitty1", 7), "first key: keymap first");
        assert!(!l.give("kitty1", 7), "same keymap again: no resend");
        // A new client's wl_keyboard (Smithay sent it the seat's keymap), same virtual keymap.
        assert!(l.give("kitty2", 7));
        // A second virtual keyboard with another keymap, then the first one again.
        assert!(l.give("kitty2", 9));
        assert!(l.give("kitty2", 7));
        // A real key: both get the seat's keymap back, the next virtual key resends.
        let mut back = l.take_back();
        back.sort();
        assert_eq!(back, ["kitty1", "kitty2"]);
        assert!(l.take_back().is_empty());
        assert!(l.give("kitty1", 7));
    }

    #[test]
    fn keymap_ids_follow_the_text() {
        assert_eq!(keymap_id("xkb_keymap {a}"), keymap_id("xkb_keymap {a}"));
        assert_ne!(keymap_id("xkb_keymap {a}"), keymap_id("xkb_keymap {b}"));
    }
}
