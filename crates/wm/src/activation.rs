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

/// What luneo-wm decided about a token when it was made.
struct Valid(bool);

impl Wm {
    /// Whether a token made now with this data may move the focus.
    fn token_valid(&self, data: &XdgActivationTokenData) -> bool {
        let Some(client) = data.client_id.as_ref() else { return false };
        if crate::privileged::is_luneod_id(&self.dh, client) {
            return true;
        }
        let Some((serial, seat)) = data.serial.as_ref() else { return false };
        let Some(seat) = Seat::<Wm>::from_resource(seat) else { return false };
        let Some(keyboard) = seat.get_keyboard() else { return false };
        // The client has the keyboard and the serial came after it got it.
        let focused = keyboard.current_focus().is_some_and(|f| f.client().is_some_and(|c| c.id() == *client));
        focused && keyboard.last_enter().is_some_and(|enter| serial.is_no_older_than(&enter))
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
        data.user_data.insert_if_missing(|| Valid(valid));
        // Kept either way: an activation with an invalid token still marks its window urgent.
        true
    }

    fn request_activation(&mut self, token: XdgActivationToken, data: XdgActivationTokenData, surface: WlSurface) {
        self.activation.remove_token(&token);
        let Some(w) = self.wins.iter().find(|w| w.surface().as_ref() == Some(&surface)) else { return };
        let (id, placed) = (w.id, w.placed);
        let valid = data.user_data.get::<Valid>().is_some_and(|v| v.0) && data.timestamp.elapsed() < TTL;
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
