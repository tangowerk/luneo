//! luneo.toml `[look]` (W8): gaps of grid islands, rounded window corners, dimming a window
//! behind its modal dialog, windows fading in and out.

use crate::state::Wm;

#[derive(Default)]
pub struct Look {}

/// `[look]` changed (reload).
pub fn config_changed(wm: &mut Wm, old: &luneo_wmconf::Look) {
    let new = wm.conf.cur.look.clone();
    if (old.gap, old.gap_out) != (new.gap, new.gap_out) {
        wm.relayout();
    }
    wm.schedule_redraw();
}
