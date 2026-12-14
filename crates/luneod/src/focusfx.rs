//! Focus effects (B-099): the window that gets the focus flashes briefly (a light layer surface
//! over it for `flash_ms`, namespace `luneo_flash`).
//!
//! Grey and darker inactive windows went through a patched copy of Hyprland's window shader
//! until W9; luneo-wm has no counterpart yet (docs/w9-inventory.md §4).

use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::Rgba;
use serde_json::json;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Role, Spec};

#[derive(Default)]
pub struct State {
    flash_timer: Option<RegistrationToken>,
}

/// The focus moved to window `addr`.
pub fn focused(app: &mut App, addr: &str) {
    let f = app.core.config.focus.clone();
    // An island flight hands over to the focused window by itself (B-131).
    if !f.flash || f.flash_pct == 0 || crate::islemap::running(app) {
        return;
    }
    let Some(h) = &app.core.hypr else { return };
    let Ok(cs) = h.clients() else { return };
    let Some(c) = cs.into_iter().find(|c| c.address == addr) else { return };
    let Some(m) = h.model.monitors.iter().find(|m| m.name == c.output) else { return };
    if !app.user_output_names().contains(&m.name) || c.size.0 <= 0 || c.size.1 <= 0 {
        return;
    }
    let (out, mx, my) = (m.name.clone(), m.x, m.y);
    if let Some(t) = app.ui.focusfx.flash_timer.take() {
        app.handle().remove(t);
        app.unmap(&Role::Flash);
    }
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::LEFT,
        size: (c.size.0 as u32, c.size.1 as u32),
        margin: [(c.at.1 - my) as i32, 0, 0, (c.at.0 - mx) as i32],
        keyboard: KeyboardInteractivity::None,
        input: false,
        // Not "luneo-…" (no animation there): Hyprland fades this one (layer rule luneo-flash).
        namespace: "luneo_flash",
        output: Some(out),
        tiny: true,
    };
    app.place(Role::Flash, spec);
    redraw(app);
    let tk = app.handle().insert_source(Timer::from_duration(Duration::from_millis(f.flash_ms.max(30) as u64)), |_, _, app: &mut App| {
        app.ui.focusfx.flash_timer = None;
        app.unmap(&Role::Flash);
        TimeoutAction::Drop
    });
    app.ui.focusfx.flash_timer = tk.ok();
}

/// Paints the flash (one light pixel stretched over the window).
pub fn redraw(app: &mut App) {
    let a = (255.0 * app.core.config.focus.flash_pct.min(100) as f32 / 100.0).round() as u8;
    app.present(&Role::Flash, |_, c, w, h| {
        c.rect(0.0, 0.0, w.max(1.0), h.max(1.0), Rgba(255, 255, 255, a));
        Default::default()
    });
}

/// State for `introspect`.
pub fn state(app: &App) -> serde_json::Value {
    let f = &app.core.config.focus;
    json!({
        "gray": f.gray, "dark": f.dark, "flash": f.flash, "flash_pct": f.flash_pct, "flash_ms": f.flash_ms,
    })
}
