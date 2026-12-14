//! capture_next_key (luneo_wm_v1 v8, A-11): the next key combination goes to luneod (Setup →
//! Keys, record mode) instead of a window or a binding. One capture at a time; it costs a timer
//! only while it runs.

use std::time::Duration;

use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::input::keyboard::Keysym;

use crate::proto::server::luneo_wm_v1::LuneoWmV1;
use crate::state::Wm;

/// A capture that got no key ends after this.
pub const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Capture {
    pub res: LuneoWmV1,
    timer: Option<RegistrationToken>,
}

/// The client asked for the next key. Locked: answered at once without a key.
pub fn start(wm: &mut Wm, res: &LuneoWmV1) {
    if wm.lock.locked {
        send(res, 0, 0, 0);
        return;
    }
    // Another client's capture ends (reported); the same client's starts again silently.
    if let Some(old) = take(wm).filter(|old| old != res) {
        send(&old, 0, 0, 0);
    }
    let timer = wm
        .handle
        .insert_source(Timer::from_duration(TIMEOUT), |_, _, wm| {
            if let Some(c) = wm.keycap.as_mut() {
                c.timer = None; // dropped by returning Drop
            }
            if let Some(res) = take(wm) {
                send(&res, 0, 0, 0);
            }
            TimeoutAction::Drop
        })
        .ok();
    wm.keycap = Some(Capture { res: res.clone(), timer });
}

/// cancel_capture, or the client went away: its capture ends without an event.
pub fn cancel(wm: &mut Wm, res: &LuneoWmV1) {
    if wm.keycap.as_ref().is_some_and(|c| c.res == *res) {
        take(wm);
    }
}

/// The session locks: a running capture ends, reported.
pub fn end_for_lock(wm: &mut Wm) {
    if let Some(res) = take(wm) {
        send(&res, 0, 0, 0);
    }
}

/// Whether a test_key from this client may end the running capture: only the capturing client's
/// own (luneod testing its record mode, `luneo-wm msg capture --key`); another client's test key
/// runs as if no capture ran (A-11 review: it must not choose luneod's combination).
pub fn test_key_may(wm: &Wm, from: &LuneoWmV1) -> bool {
    wm.keycap.as_ref().is_some_and(|c| c.res == *from)
}

/// A key went down (`mods` as bind's, `sym` the key's first-level keysym, `code` its XKB
/// keycode): true when a capture took it. Modifier keys alone don't end a capture.
pub fn key(wm: &mut Wm, mods: u32, sym: u32, code: u32) -> bool {
    if wm.keycap.is_none() || !captures(sym) {
        return false;
    }
    if let Some(res) = take(wm) {
        send(&res, mods, luneo_wmconf::binds::sym_lower(sym), code);
    }
    true
}

/// Whether a key ends a capture: any key but a modifier (and not "no keysym" without a code).
fn captures(sym: u32) -> bool {
    sym != 0 && !Keysym::new(sym).is_modifier_key()
}

fn take(wm: &mut Wm) -> Option<LuneoWmV1> {
    let c = wm.keycap.take()?;
    if let Some(t) = c.timer {
        wm.handle.remove(t);
    }
    Some(c.res)
}

fn send(res: &LuneoWmV1, mods: u32, sym: u32, code: u32) {
    if res.is_alive() {
        res.key_captured(mods, sym, code);
        res.done();
    }
}

#[cfg(test)]
mod tests {
    use smithay::input::keyboard::keysyms;

    #[test]
    fn modifiers_alone_dont_end_a_capture() {
        for sym in [
            keysyms::KEY_Super_L,
            keysyms::KEY_Shift_R,
            keysyms::KEY_Control_L,
            keysyms::KEY_Alt_L,
            keysyms::KEY_ISO_Level3_Shift,
            keysyms::KEY_Caps_Lock,
            0,
        ] {
            assert!(!super::captures(sym), "{sym:#x}");
        }
        for sym in [keysyms::KEY_1, keysyms::KEY_w, keysyms::KEY_Return, keysyms::KEY_F5, keysyms::KEY_XF86AudioMute] {
            assert!(super::captures(sym), "{sym:#x}");
        }
    }
}
