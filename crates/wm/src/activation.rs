//! xdg-activation-v1 (A-07): a window comes to the front only with a valid token. Valid is a
//! token from luneod (launches, notification clicks: it asks without a serial) or from the client
//! that has the keyboard, made with a serial of an input or focus event since it got it (a link
//! clicked in a terminal raises the browser). A stale or invalid token only marks the window
//! urgent (luneo_wm_v1 window_urgent): no window steals the focus.

use std::time::Duration;

use smithay::delegate_xdg_activation;
use smithay::input::Seat;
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
}

impl Wm {
    /// What a token made now with this data may do.
    fn token_valid(&self, data: &XdgActivationTokenData) -> Valid {
        let Some(client) = data.client_id.as_ref() else { return Valid { valid: false, luneod: false } };
        if crate::privileged::is_luneod_id(&self.dh, client) {
            return Valid { valid: true, luneod: true };
        }
        let valid = data.serial.as_ref().is_some_and(|(serial, seat)| {
            let Some(keyboard) = Seat::<Wm>::from_resource(seat).and_then(|s| s.get_keyboard()) else { return false };
            // The client has the keyboard and the serial came after it got it.
            self.has_keyboard(client) && keyboard.last_enter().is_some_and(|enter| serial.is_no_older_than(&enter))
        });
        Valid { valid, luneod: false }
    }

    /// The client holds the seat's keyboard focus.
    fn has_keyboard(&self, client: &smithay::reexports::wayland_server::backend::ClientId) -> bool {
        let keyboard = self.seat.get_keyboard().expect("seat keyboard");
        keyboard.current_focus().is_some_and(|f| f.client().is_some_and(|c| c.id() == *client))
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
        // A user's token counts only while its maker still has the keyboard (a click elsewhere
        // since takes it back); luneod's always.
        let valid = data.timestamp.elapsed() < TTL
            && data.user_data.get::<Valid>().is_some_and(|v| {
                v.valid && (v.luneod || data.client_id.as_ref().is_some_and(|c| self.has_keyboard(c)))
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
        // As luneod's focus_window: the camera flies to the window's island (the map lands on it).
        if self.map.is_some() {
            crate::map::land(self, Some(id));
        } else {
            self.focus_id(id);
        }
    }
}

delegate_xdg_activation!(Wm);
