//! The calm surface of a monitor without apps (2026-12-22: there is no start page any more): the
//! theme's surface colour in the app area, one pixel stretched by the compositor; a theme with a picture
//! there (Wopr's chart of the world) draws it once, at full size. A click opens the panel there.

use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use super::keep_out_of_frame;
use crate::app::{App, Input, Role, Spec};
use crate::palette;
use crate::panel::Hits;

/// Whether the monitor `out` shows no app.
pub(super) fn is_empty(st: &crate::wmc::State, out: &str) -> bool {
    !st.workspaces
        .iter()
        .filter(|v| v.shown && v.output == out)
        .any(|v| st.windows.iter().any(|w| w.workspace == v.id && !w.hidden && crate::pages::is_app_window(w)))
}

/// The shown monitors inside luneo's frame that have no app.
pub(super) fn outputs(app: &App) -> Vec<String> {
    let st = &app.core.wm;
    st.workspaces
        .iter()
        .filter(|v| v.shown && !v.output.is_empty())
        .map(|v| v.output.clone())
        .filter(|o| is_empty(st, o) && app.frame_zone(Some(o)) != (0.0, 0.0))
        .collect()
}

/// Places or removes the surfaces after a change of the views or the frame.
pub fn sync(app: &mut App) {
    let want = if crate::lock::is_locked(app) { Vec::new() } else { outputs(app) };
    for r in app.roles() {
        if let Role::Empty(o) = &r
            && !want.contains(o)
        {
            app.destroy(&r);
        }
    }
    let tiny = crate::background::procedural(&app.theme).chart.is_none();
    for o in want {
        let role = Role::Empty(o.clone());
        if app.has_surface(&role) && app.is_tiny(&role) == tiny {
            continue;
        }
        app.place(
            role.clone(),
            Spec {
                // Under the windows: an app shown there covers it before it goes.
                layer: Layer::Bottom,
                anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                size: (0, 0),
                margin: [0; 4],
                keyboard: KeyboardInteractivity::None,
                input: true,
                namespace: "luneo-empty",
                output: Some(o.clone()),
                tiny,
            },
        );
        keep_out_of_frame(app, role, Some(&o));
    }
}

pub fn redraw(app: &mut App, role: &Role) {
    let col = app.theme.surface;
    let chart = crate::background::procedural(&app.theme).chart;
    app.present(role, |_, c, w, h| {
        c.rect(0.0, 0.0, w.max(1.0), h.max(1.0), col);
        if let Some((coast, grid)) = chart {
            let m = w * 0.05;
            luneo_render::wopr::chart(c, m, m, w - 2.0 * m, h - 2.0 * m, coast, grid);
        }
        Hits::default()
    });
}

/// The theme changed: the surfaces take its colour.
pub fn recolour(app: &mut App) {
    sync(app);
    for r in app.roles() {
        if matches!(r, Role::Empty(_)) {
            redraw(app, &r);
        }
    }
}

/// Pointer events on an empty monitor: a click opens the panel there.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        Input::Click(Role::Empty(o), ..) | Input::RightClick(Role::Empty(o), ..) => {
            let o = o.clone();
            palette::open(app, Some(o));
            true
        }
        Input::Enter(Role::Empty(_))
        | Input::Leave(Role::Empty(_))
        | Input::Motion(Role::Empty(_), ..)
        | Input::Release(Role::Empty(_), ..)
        | Input::Scroll(Role::Empty(_), _) => true,
        _ => false,
    }
}
