//! The screen as capture sees it on luneo-wm (W7): outputs where luneo-wm's screen layout puts
//! them (xdg-output position), and windows at the place their output's camera shows them.
//!
//! Window coordinates are global logical layout coordinates: the window's
//! world place minus the camera of the output that shows it, plus that output's left edge.
//! Windows no camera shows keep their world place and are `hidden`.

use crate::app::App;
use crate::wintypes::Client;

use super::Out;

/// Outputs on luneo-wm where its screen layout puts them (`[[output]]` position, W8), read from
/// xdg-output; one whose position isn't known yet goes right of the others, top at 0.
pub(crate) fn outputs(app: &App) -> Vec<Out> {
    let layout = app.output_layout();
    let mut v = Vec::new();
    let mut unplaced = Vec::new();
    for name in app.user_output_names() {
        let Some((w, h)) = app.output_size(Some(&name)) else { continue };
        let scale = (app.output_scale(Some(&name)) as f64).max(0.1);
        let pos = layout.iter().find(|l| l.0 == name).map(|l| (l.1.0 as f64, l.1.1 as f64));
        if pos.is_none() {
            unplaced.push(v.len());
        }
        let (x, y) = pos.unwrap_or_default();
        v.push(Out { name, x, y, w: w as f64, h: h as f64, scale });
    }
    let mut right = v.iter().enumerate().filter(|(i, _)| !unplaced.contains(i)).map(|(_, o)| o.x + o.w).fold(0.0, f64::max);
    for i in unplaced {
        v[i].x = right;
        right += v[i].w;
    }
    v
}

/// The camera rectangle (world x, y, w, h) of an output, from luneo-wm's `camera` events.
fn camera(app: &App, output: &str) -> Option<(i32, i32, i32, i32)> {
    app.core.wm.cameras.iter().find(|c| c.0 == output).map(|c| (c.1, c.2, c.3, c.4))
}

/// luneo-wm's windows as Hyprland clients in layout coordinates (`hidden`: no camera shows it,
/// the stage hides it or it is minimized; `monitor`: the index of the output that does).
pub fn wm_clients(app: &App) -> Vec<Client> {
    let outs = outputs(app);
    let mut v = crate::wmc::placed_clients(app);
    // Floating windows (no workspace) too: they lie in the world like the others.
    let st = &app.core.wm;
    for w in st.windows.iter().filter(|w| w.workspace == 0) {
        let mut c = empty(w.id);
        c.class = w.app_id.clone();
        c.title = w.title.clone();
        c.workspace = crate::wintypes::WsRef::none();
        c.mapped = w.place.2 > 0 && w.place.3 > 0;
        c.focus_history = if st.focus.0 == w.id { 0 } else { 1 };
        c.pid = w.pid as i64;
        c.at = (w.place.0 as i64, w.place.1 as i64);
        c.size = (w.place.2 as i64, w.place.3 as i64);
        c.floating = w.floating || w.workspace == 0;
        c.fullscreen = w.fullscreen as i64;
        c.full = crate::wmc::fullscreen_of(w);
        v.push(c);
    }
    for c in &mut v {
        // A minimized window and an app the stage doesn't show keep their last place, under the one shown there.
        if crate::wmc::off_stage(st, &c.address) {
            c.hidden = true;
            c.output = outs.first().map(|o| o.name.clone()).unwrap_or_default();
            continue;
        }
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
        // `monitor` indexes `outs`; a hidden window keeps index 0, and so the first output's name
        // (as readers of `monitor` always resolved it).
        c.output = outs.get(c.monitor as usize).map(|o| o.name.clone()).unwrap_or_default();
    }
    v
}

fn empty(id: u32) -> Client {
    Client {
        address: crate::wmc::addr(id),
        class: String::new(),
        title: String::new(),
        workspace: crate::wintypes::WsRef { id: 0, name: String::new() },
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
        stable_id: crate::wmc::addr(id),
        output: String::new(),
        place: crate::wintypes::Place::Floating,
        full: crate::wintypes::Fullscreen::Off,
    }
}

/// Every window, in layout coordinates.
pub fn clients(app: &App) -> Vec<Client> {
    wm_clients(app)
}

/// Whether an output's camera shows more or less than the output (map/overview zoom): its
/// size differs from the output's logical size.
fn camera_zoomed(app: &App, o: &Out) -> bool {
    camera(app, &o.name).is_some_and(|(_, _, cw, ch)| (cw as f64 - o.w).abs() > 1.0 || (ch as f64 - o.h).abs() > 1.0)
}

/// Whether the map is open or any output's camera is zoomed (overview).
pub fn zoomed(app: &App) -> bool {
    app.core.wm.map || outputs(app).iter().any(|o| camera_zoomed(app, o))
}

/// The part of a window input can reach, in layout coordinates (x, y, w, h): its rect clipped
/// to the output that shows it (beyond the camera edge a point would land on the neighbour
/// output). Errors instead of guessing: window-relative positions mean nothing while the
/// camera is zoomed.
pub fn visible_rect(app: &App, c: &Client) -> Result<(i64, i64, i64, i64), String> {
    if c.hidden {
        return Err(format!("window {} is outside every screen's view: focus it first (window_focus)", c.address));
    }
    if crate::wmc::flying(&app.core.wm) {
        return Err("not done: the view is moving (camera flight after a focus change or the map); try again in a second".into());
    }
    let outs = outputs(app);
    let o = outs.get(c.monitor as usize).ok_or_else(|| format!("window {} has no output", c.address))?;
    if app.core.wm.map || camera_zoomed(app, o) {
        return Err(format!(
            "not done: {} shows a zoomed view (map or overview): close it first, window-relative positions don't apply there",
            o.name
        ));
    }
    clip(c.at, c.size, o).ok_or_else(|| format!("window {} is outside every screen's view: focus it first (window_focus)", c.address))
}

/// A rect (at, size) ∩ an output's rect, None when empty.
fn clip(at: (i64, i64), size: (i64, i64), o: &Out) -> Option<(i64, i64, i64, i64)> {
    let (x0, y0) = (at.0.max(o.x as i64), at.1.max(o.y as i64));
    let (x1, y1) = ((at.0 + size.0).min((o.x + o.w) as i64), (at.1 + size.1).min((o.y + o.h) as i64));
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

/// One window by address, in layout coordinates.
pub fn client(app: &App, addr: &str) -> Option<Client> {
    clients(app).into_iter().find(|c| c.address == addr).or_else(|| test_client(app, addr))
}

/// A window on one of luneod's test monitors (luneo_wm_v1 v27, B-194) as a client: it fills its
/// monitor, which lies outside the person's layout. Only lookups by address find it; window
/// lists (overview, windows on screen) stay the person's.
pub fn test_client(app: &App, addr: &str) -> Option<Client> {
    let t = app.core.wm.test_windows.iter().find(|t| crate::wmc::addr(t.id) == addr)?;
    let o = super::output_named(app, &t.output)?;
    let (x, y, w, h) = (o.x as i64, o.y as i64, o.w as i64, o.h as i64);
    let mut c = empty(t.id);
    c.class = t.app_id.clone();
    c.title = t.title.clone();
    c.workspace = crate::wintypes::WsRef::none();
    c.mapped = true;
    c.pid = t.pid as i64;
    c.at = (x, y);
    c.size = (w, h);
    c.hidden = false;
    c.output = t.output.clone();
    Some(c)
}

/// Whether a window is on screen now (a camera shows it).
pub fn shown(_app: &App, c: &Client) -> bool {
    !c.hidden
}

/// The address of the focused window.
pub fn active_window(app: &App) -> Option<String> {
    let id = app.core.wm.focus.0;
    (id != 0).then(|| crate::wmc::addr(id))
}

/// Windows on screen, topmost first (luneo-wm: fullscreen, floating, the focused one, the rest).
pub(crate) fn windows(app: &App) -> Vec<super::Win> {
    let mut cl: Vec<Client> = wm_clients(app).into_iter().filter(|c| c.mapped && !c.hidden).collect();
    cl.sort_by_key(|c| (!c.full.on(), !c.floating, c.focus_history != 0));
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
    use super::*;

    #[test]
    fn clip_stops_at_the_output_edge() {
        let o = Out { name: "A".into(), x: 1000.0, y: 0.0, w: 800.0, h: 600.0, scale: 1.0 };
        assert_eq!(clip((1700, 100), (300, 200), &o), Some((1700, 100, 100, 200)), "the part beyond the edge is the neighbour's");
        assert_eq!(clip((900, 0), (100, 100), &o), None);
        assert_eq!(clip((1100, 50), (100, 100), &o), Some((1100, 50, 100, 100)));
    }

    #[test]
    fn empty_client_is_hidden() {
        let c = super::empty(10);
        assert_eq!(c.address, "0xa");
        assert!(c.hidden);
    }
}
