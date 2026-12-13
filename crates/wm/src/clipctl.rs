//! ext-data-control-v1 (W7): luneod reads and sets the clipboard without a focused surface
//! (screenshots, picked colours and OCR text go to the clipboard; the clipboard history). Like
//! capture it is luneod's only (privileged.rs): any client with it could read every copy.

use smithay::delegate_ext_data_control;
use smithay::wayland::selection::ext_data_control::{DataControlHandler, DataControlState};

use crate::state::Wm;

/// Creates the global (after `Wm::new`: it needs the primary selection state).
pub fn init(wm: &mut Wm) {
    let dh = wm.dh.clone();
    // Its own test switch (wl-paste/wl-copy in the guest), nested luneo-wm only.
    let any = crate::privileged::test_switch("LUNEO_WM_DATA_CONTROL_ANY");
    let filter_dh = dh.clone();
    let state = DataControlState::new::<Wm, _>(&dh, Some(&wm.primary_selection_state), move |c| {
        any || crate::privileged::is_luneod(&filter_dh, c)
    });
    wm.capture.data_control = Some(state);
}

impl DataControlHandler for Wm {
    fn data_control_state(&self) -> &DataControlState {
        self.capture.data_control.as_ref().expect("data control state")
    }
}

delegate_ext_data_control!(Wm);
