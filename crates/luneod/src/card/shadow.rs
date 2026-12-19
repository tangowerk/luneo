//! Start pages of their own on the other monitors (KC 2026-12-19): every monitor without apps
//! shows a start page. The card (the real one: search, keyboard) is on one monitor at a time;
//! every other empty monitor gets a still copy of it here, painted without keyboard. A click on a
//! copy brings the card there (that monitor becomes the active one). Super+Space on one monitor
//! never touches another one's start page.

use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use super::{Geo, View, keep_out_of_frame, out_size, paint};
use crate::app::{App, Input, Role, Spec};
use crate::palette::{self, Palette};

/// The outputs that want a still start page: shown, inside the frame, without an app, and not
/// the card's own monitor while it is the start page.
fn wanted(app: &App) -> Vec<String> {
    if crate::lock::is_locked(app) {
        return Vec::new();
    }
    let st = &app.core.wm;
    let card = (super::is_open(app) && app.ui.card.start).then(|| app.ui.card.output.clone()).flatten();
    st.workspaces
        .iter()
        .filter(|v| v.shown && !v.output.is_empty())
        .filter(|v| card.as_deref() != Some(v.output.as_str()))
        .filter(|v| !st.windows.iter().any(|w| w.workspace == v.id && !w.hidden && crate::pages::is_app_window(w)))
        .map(|v| v.output.clone())
        .filter(|o| app.frame_zone(Some(o)) != (0.0, 0.0))
        .collect()
}

/// Places or removes the still start pages after a change of the views, the card or the frame.
pub fn sync(app: &mut App) {
    let want = wanted(app);
    for r in app.roles() {
        if let Role::StartShadow(o) = &r
            && !want.contains(o)
        {
            app.destroy(&r);
        }
    }
    for o in want {
        let role = Role::StartShadow(o.clone());
        if !app.has_surface(&role) {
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
                    namespace: "luneo-start-still",
                    output: Some(o.clone()),
                    tiny: false,
                },
            );
            keep_out_of_frame(app, role.clone(), Some(&o));
        }
        redraw(app, &role);
    }
}

/// What a start page shows changed (notifications, the system box): the still copies repaint
/// once at the next idle moment.
pub fn touch(app: &mut App) {
    if app.ui.card.shadow_due || !app.roles().iter().any(|r| matches!(r, Role::StartShadow(_))) {
        return;
    }
    app.ui.card.shadow_due = true;
    let _ = app.handle().insert_idle(|app| {
        app.ui.card.shadow_due = false;
        for r in app.roles() {
            if matches!(r, Role::StartShadow(_)) {
                redraw(app, &r);
            }
        }
    });
}

/// Paints a still start page: the card's start page with an empty search.
pub fn redraw(app: &mut App, role: &Role) {
    let Role::StartShadow(out) = role else { return };
    let (w, h) = out_size(app, Some(out));
    let g = Geo { x: 0.0, y: 0.0, w, h, below: 0.0, start: true, page: false };
    let mut p = Palette::new(Some(out.clone()));
    // No caret, no selection: nothing here has the keyboard.
    p.still = true;
    p.area = palette::Area::Left;
    p.left_sel = usize::MAX;
    let mut v = View::of(app);
    v.sel = None;
    // The running apps come from the overview, which only lives while the card is open: a
    // copy without the card builds it for this paint (icons, no window pictures).
    let own_ov = crate::overview::still_paint(app);
    // The card's wheel areas are its own: painting a copy must not move them.
    let (agents, feed) = (app.ui.agent_rect.get(), app.ui.feed_rect.get());
    app.present(role, |app, c, _, _| {
        let t = app.theme.clone();
        paint(c, &t, &g, &p, &v, app, 1.0);
        crate::panel::Hits::default()
    });
    app.ui.agent_rect.set(agents);
    app.ui.feed_rect.set(feed);
    if own_ov {
        crate::overview::still_done(app);
    }
}

/// Pointer events on a still start page: a click brings the card there.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        Input::Click(Role::StartShadow(o), ..) | Input::RightClick(Role::StartShadow(o), ..) => {
            let o = o.clone();
            palette::open(app, Some(o));
            true
        }
        Input::Enter(Role::StartShadow(_))
        | Input::Leave(Role::StartShadow(_))
        | Input::Motion(Role::StartShadow(_), ..)
        | Input::Release(Role::StartShadow(_), ..)
        | Input::Scroll(Role::StartShadow(_), _) => true,
        _ => false,
    }
}
