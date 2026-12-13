//! zwp_virtual_keyboard_v1 (Smithay's, luneod only: `privileged::virtual_keyboard`) with one
//! change: while the session is locked its keys and modifiers are dropped (W6). Smithay delivers
//! virtual keys straight to the keyboard focus, which is the lock surface then: no agent or MCP
//! typing into the password field.

use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1::{
    self, ZwpVirtualKeyboardV1,
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle};
use smithay::wayland::virtual_keyboard::{VirtualKeyboardManagerState, VirtualKeyboardUserData};

use crate::state::Wm;

/// Whether a virtual keyboard request is input that the lock drops.
fn dropped_while_locked(request: &zwp_virtual_keyboard_v1::Request) -> bool {
    matches!(request, zwp_virtual_keyboard_v1::Request::Key { .. } | zwp_virtual_keyboard_v1::Request::Modifiers { .. })
}

impl Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData<Wm>> for Wm {
    fn request(
        wm: &mut Wm,
        client: &Client,
        resource: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &VirtualKeyboardUserData<Wm>,
        dh: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        if crate::lock::drops_virtual_input(wm) && dropped_while_locked(&request) {
            return;
        }
        if let zwp_virtual_keyboard_v1::Request::Keymap { size: 0, .. } = request {
            // Smithay hands `size - 1` to xkbcommon: an empty keymap panics (debug) or reads
            // past the mapping (release). Ignored, like an invalid keymap.
            let pid = client.get_credentials(dh).map(|c| c.pid).unwrap_or(0);
            eprintln!("luneo-wm: empty virtual keyboard keymap from pid {pid} ignored");
            return;
        }
        <VirtualKeyboardManagerState as Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData<Wm>, Wm>>::request(
            wm, client, resource, request, data, dh, init,
        );
    }

    fn destroyed(wm: &mut Wm, client: ClientId, resource: &ZwpVirtualKeyboardV1, data: &VirtualKeyboardUserData<Wm>) {
        <VirtualKeyboardManagerState as Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData<Wm>, Wm>>::destroyed(
            wm, client, resource, data,
        );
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
}
