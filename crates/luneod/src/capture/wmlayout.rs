//! The screen as capture sees it on luneo-wm (W7): outputs side by side in luneo-wm's screen
//! order (as its virtual pointer lays them out), and windows at the place their output's camera
//! shows them. On Hyprland every function here returns what Hyprland says.
//!
//! Window coordinates are global logical layout coordinates, like Hyprland's `at`: the window's
//! world place minus the camera of the output that shows it, plus that output's left edge.
//! Windows no camera shows keep their world place and are `hidden`.

use crate::app::App;
use crate::hypr::Client;

use super::Out;

/// Whether luneod runs on luneo-wm.
pub fn on(app: &App) -> bool {
    crate::wmc::on(app)
}

/// Outputs on luneo-wm, left to right.
pub(crate) fn outputs(app: &App) -> Vec<Out> {
    let mut x = 0.0;
    let mut v = Vec::new();
    for name in app.user_output_names() {
        let Some((w, h)) = app.output_size(Some(&name)) else { continue };
        let scale = (app.output_scale(Some(&name)) as f64).max(0.1);
        v.push(Out { name, x, y: 0.0, w: w as f64, h: h as f64, scale });
        x += w as f64;
    }
    v
}

/// The camera rectangle (world x, y, w, h) of an output, from luneo-wm's `camera` events.
fn camera(app: &App, output: &str) -> Option<(i32, i32, i32, i32)> {
    app.core.wm.cameras.iter().find(|c| c.0 == output).map(|c| (c.1, c.2, c.3, c.4))
}

/// luneo-wm's windows as Hyprland clients in layout coordinates (`hidden`: no camera shows it;
/// `monitor`: the index of the output that does).
pub fn wm_clients(app: &App) -> Vec<Client> {
    let outs = outputs(app);
    let mut v = crate::isleworld::clients(app);
    // Floating windows (island 0) too: they lie in the world like the others.
    let st = &app.core.wm;
    for w in st.windows.iter().filter(|w| w.island == 0) {
        let mut c = empty(w.id);
        c.class = w.app_id.clone();
        c.title = w.title.clone();
        c.workspace = crate::hypr::WsRef { id: 0, name: String::new() };
        c.mapped = w.place.2 > 0 && w.place.3 > 0;
        c.focus_history = if st.focus.0 == w.id { 0 } else { 1 };
        c.pid = w.pid as i64;
        c.at = (w.place.0 as i64, w.place.1 as i64);
        c.size = (w.place.2 as i64, w.place.3 as i64);
        c.floating = true;
        c.fullscreen = w.fullscreen as i64;
        v.push(c);
    }
    for c in &mut v {
        let (wx, wy, ww, wh) = (c.at.0 as i32, c.at.1 as i32, c.size.0 as i32, c.size.1 as i32);
        // The output whose camera shows most of it.
        let best = outs
            .iter()
            .enumerate()
            .filter_map(|(i, o)| {
                let (cx, cy, cw, ch) = camera(app, &o.name)?;
                let ox = (wx + ww).min(cx + cw) - wx.max(cx);
                let oy = (wy + wh).min(cy + ch) - wy.max(cy);
                (ox > 0 && oy > 0).then_some((i, ox as i64 * oy as i64, cx, cy))
            })
            .max_by_key(|b| b.1);
        match best {
            Some((i, _, cx, cy)) => {
                c.at = ((outs[i].x as i32 + wx - cx) as i64, (outs[i].y as i32 + wy - cy) as i64);
                c.monitor = i as i64;
                c.hidden = false;
            }
            None => c.hidden = true,
        }
    }
    v
}

fn empty(id: u32) -> Client {
    Client {
        address: crate::isleworld::addr(id),
        class: String::new(),
        title: String::new(),
        workspace: crate::hypr::WsRef { id: 0, name: String::new() },
        mapped: false,
        focus_history: 1,
        pid: 0,
        at: (0, 0),
        size: (0, 0),
        floating: false,
        pinned: false,
        hidden: true,
        fullscreen: 0,
        monitor: 0,
        stable_id: crate::isleworld::addr(id),
    }
}

/// Every window: Hyprland's clients, or luneo-wm's in layout coordinates.
pub fn clients(app: &App) -> Vec<Client> {
    if on(app) {
        return wm_clients(app);
    }
    app.core.hypr.as_ref().and_then(|h| h.clients().ok()).unwrap_or_default()
}

/// One window by address, in layout coordinates (either session).
pub fn client(app: &App, addr: &str) -> Option<Client> {
    clients(app).into_iter().find(|c| c.address == addr)
}

/// Whether a window is on screen now (Hyprland: on a visible workspace).
pub fn shown(app: &App, c: &Client) -> bool {
    if on(app) {
        return !c.hidden;
    }
    app.core.hypr.as_ref().is_some_and(|h| h.model.monitors.iter().any(|m| m.active_workspace.id == c.workspace.id))
}

/// The address of the focused window.
pub fn active_window(app: &App) -> Option<String> {
    if on(app) {
        let id = app.core.wm.focus.0;
        return (id != 0).then(|| crate::isleworld::addr(id));
    }
    app.core.hypr.as_ref().and_then(|h| h.model.active_window.as_ref().map(|w| w.address.clone()))
}

/// Windows on screen, topmost first (luneo-wm: fullscreen, floating, the focused one, the rest).
pub(crate) fn windows(app: &App) -> Vec<super::Win> {
    let mut cl: Vec<Client> = wm_clients(app).into_iter().filter(|c| c.mapped && !c.hidden).collect();
    cl.sort_by_key(|c| (c.fullscreen == 0, !c.floating, c.focus_history != 0));
    cl.into_iter()
        .map(|c| super::Win {
            stable: c.stable_id,
            address: c.address,
            class: c.class,
            title: c.title,
            x: c.at.0 as f64,
            y: c.at.1 as f64,
            w: c.size.0 as f64,
            h: c.size.1 as f64,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn empty_client_is_hidden() {
        let c = super::empty(10);
        assert_eq!(c.address, "0xa");
        assert!(c.hidden);
    }
}
