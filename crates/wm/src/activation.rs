//! xdg-activation-v1 (A-07): a window comes to the front only with a valid token. Valid is a
//! token from luneod (launches, notification clicks: it asks without a serial) or from the client
//! that has the keyboard, made with a serial of an input or focus event since it got it (a link
//! clicked in a terminal raises the browser). A stale or invalid token only marks the window
//! urgent (luneo_wm_v1 window_urgent): no window steals the focus.

use std::time::Duration;

use smithay::delegate_xdg_activation;
use smithay::input::Seat;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::utils::{SERIAL_COUNTER, Serial};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};

use crate::state::Wm;

/// How long a token stays good (a browser started cold may take a while for its first window).
const TTL: Duration = Duration::from_secs(20);

/// What luneo-wm decided about a token when it was made: valid at all, and made by luneod (its
/// tokens need no keyboard focus when used).
struct Valid {
    valid: bool,
    luneod: bool,
    /// When it was made (a user's move of the keyboard to another client after this voids it).
    made: Serial,
}

impl Wm {
    /// What a token made now with this data may do.
    fn token_valid(&self, data: &XdgActivationTokenData) -> Valid {
        let made = SERIAL_COUNTER.next_serial();
        let Some(client) = data.client_id.as_ref() else { return Valid { valid: false, luneod: false, made } };
        if crate::privileged::is_luneod_id(&self.dh, client) {
            return Valid { valid: true, luneod: true, made };
        }
        let valid = data.serial.as_ref().is_some_and(|(serial, seat)| {
            let Some(keyboard) = Seat::<Wm>::from_resource(seat).and_then(|s| s.get_keyboard()) else { return false };
            // The client has the keyboard and the serial came after it got it.
            self.has_keyboard(client) && keyboard.last_enter().is_some_and(|enter| serial.is_no_older_than(&enter))
        });
        Valid { valid, luneod: false, made }
    }

    /// The client holds the seat's keyboard focus.
    fn has_keyboard(&self, client: &ClientId) -> bool {
        self.keyboard_client().as_ref() == Some(client)
    }

    /// The client whose surface has the keyboard (None: nothing or a surface without a client).
    pub fn keyboard_client(&self) -> Option<ClientId> {
        let keyboard = self.seat.get_keyboard().expect("seat keyboard");
        keyboard.current_focus().and_then(|f| f.client()).map(|c| c.id())
    }

    /// A window's urgent mark (luneod hears it with the window).
    pub fn set_urgent(&mut self, id: u32, urgent: bool) {
        let Some(w) = self.wins.iter_mut().find(|w| w.id == id) else { return };
        if w.urgent == urgent {
            return;
        }
        w.urgent = urgent;
        self.windows_dirty.insert(id);
        crate::proto::changed(self);
    }
}

/// Runs what a person did (a key, a click, luneod's focus_window): when it moved the keyboard to
/// another client, tokens made before it no longer move the focus to a window of a third.
pub fn by_user<R>(wm: &mut Wm, f: impl FnOnce(&mut Wm) -> R) -> R {
    let before = wm.keyboard_client();
    let r = f(wm);
    let after = wm.keyboard_client();
    if after != before {
        wm.user_focus = Some((SERIAL_COUNTER.next_serial(), after));
    }
    r
}

/// Whether a user's valid token made at `made` by `maker` still holds: not when the person moved
/// the keyboard to a different client since (a move back to the maker, or the focus falling
/// elsewhere because the maker closed, doesn't void it).
fn still_valid<C: PartialEq>(maker: &C, made: Serial, user_focus: Option<&(Serial, Option<C>)>) -> bool {
    match user_focus {
        Some((at, to)) if !made.is_no_older_than(at) => to.as_ref() == Some(maker),
        _ => true,
    }
}

impl XdgActivationHandler for Wm {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        self.activation.retain_tokens(|_, d| d.timestamp.elapsed() < TTL);
        let valid = self.token_valid(&data);
        data.user_data.insert_if_missing(|| valid);
        // Kept either way: an activation with an invalid token still marks its window urgent.
        true
    }

    fn request_activation(&mut self, token: XdgActivationToken, data: XdgActivationTokenData, surface: WlSurface) {
        self.activation.remove_token(&token);
        let Some(w) = self.wins.iter().find(|w| w.surface().as_ref() == Some(&surface)) else { return };
        let (id, placed) = (w.id, w.placed);
        // A user's token is void once the person moved the keyboard to another client (a click
        // elsewhere); luneod's always count.
        let valid = data.timestamp.elapsed() < TTL
            && data.user_data.get::<Valid>().is_some_and(|v| {
                v.valid
                    && (v.luneod
                        || data.client_id.as_ref().is_some_and(|c| still_valid(c, v.made, self.user_focus.as_ref())))
            });
        if !valid {
            if self.focused != Some(id) && placed {
                eprintln!("luneo-wm: window {id} asked for the focus without a valid token: marked urgent");
                self.set_urgent(id, true);
            }
            return;
        }
        if !placed {
            // Its first commit places it, and a new window gets the focus then.
            return;
        }
        // As luneod's focus_window: its monitor shows the window's workspace (the map lands on it).
        if self.map.is_some() {
            crate::map::land(self, Some(id));
        } else {
            self.focus_id(id);
        }
    }
}

delegate_xdg_activation!(Wm);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_users_move_to_another_client_voids_older_tokens() {
        let s = |n: u32| Serial::from(n);
        // No move since: valid (also when the maker closed and the focus fell elsewhere).
        assert!(still_valid(&1, s(10), None));
        assert!(still_valid(&1, s(10), Some(&(s(5), Some(2)))));
        // The person moved to client 2 after the token was made: void.
        assert!(!still_valid(&1, s(10), Some(&(s(11), Some(2)))));
        assert!(!still_valid(&1, s(10), Some(&(s(11), None))));
        // Back to the maker by the person: valid again.
        assert!(still_valid(&1, s(10), Some(&(s(12), Some(1)))));
    }
}
