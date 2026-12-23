//! Desktop behaviour from the author's old Hyprland Lua (M12f, SPEC 2026-12-05), configured in
//! `[desktop]` (Setup → Desktop): zoom and universal copy/paste. The lid lives in crate::lid.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};

use crate::app::App;

/// Laptop panels by connector name.
pub fn internal(name: &str) -> bool {
    name.starts_with("eDP") || name.starts_with("LVDS") || name.starts_with("DSI")
}

/// How `output` is zoomed right now: (factor, logical top left of the view on it). luneo-wm (v9)
/// zooms the pointer's output by the factor luneod sent, the view always attached. `pointer` must
/// be an answer newer than the image (wmc::pointer::fresh); without one a zoomed output is
/// unmappable (NaN corners: clicks are refused, never mis-mapped). A per-output zoom (`luneo-wm msg zoom NAME`, debug guests only) is invisible to luneod.
pub fn zoom_view(app: &App, output: &str, pointer: Option<&crate::wmc::pointer::Pointer>) -> Option<(f64, f64, f64)> {
    let o = crate::capture::outputs(app).into_iter().find(|o| o.name == output).map(|o| (o.x, o.y, o.w, o.h));
    wm_view(crate::wmc::zoom(&app.core.wm), output, pointer, o)
}

/// [`zoom_view`] for factor `z` and output `output` at `rect` (x, y, w, h; None: unknown).
fn wm_view(z: f64, output: &str, pointer: Option<&crate::wmc::pointer::Pointer>, rect: Option<(f64, f64, f64, f64)>) -> Option<(f64, f64, f64)> {
    if z <= 1.001 {
        return None;
    }
    let Some(p) = pointer else { return Some((z, f64::NAN, f64::NAN)) };
    // The zoom follows the pointer: another output isn't zoomed.
    if p.output != output {
        return None;
    }
    let (ox, oy, w, h) = rect?;
    let (x, y) = view_corner(z, (p.x as f64 - ox, p.y as f64 - oy), (w, h));
    Some((z, x, y))
}

/// The zoomed view's top left on an output of size `size` when the pointer is at `p` (local):
/// p × (1 − 1/z), the pointer clamped onto the output (luneo-wm clamps it the same way).
fn view_corner(z: f64, p: (f64, f64), size: (f64, f64)) -> (f64, f64) {
    let k = 1.0 - 1.0 / z;
    (p.0.clamp(0.0, (size.0 - 1.0).max(0.0)) * k, p.1.clamp(0.0, (size.1 - 1.0).max(0.0)) * k)
}

/// The desktop zoom factor now (1.0: off).
fn zoom_factor(app: &App) -> f64 {
    crate::wmc::zoom(&app.core.wm)
}

/// Sets the desktop zoom, the camera on the pointer: the view is then predictable (agents click
/// into it).
fn set_zoom_factor(app: &mut App, v: f64) -> Result<(), String> {
    if crate::wmc::set_zoom(app, v) { Ok(()) } else { Err("this luneo-wm has no zoom (needs luneo_wm_v1 v9)".into()) }
}

/// The next zoom factor for `step` from `cur` (in, out, reset, pan keeps it): steps of
/// `[desktop] zoom_step`, from 1 to 20, two decimals.
fn zoom_next(cur: f64, step: &str, step_size: f64, pan_ok: bool) -> Result<f64, String> {
    let s = step_size.clamp(0.1, 10.0);
    let v = match step {
        "in" => cur + s,
        "out" => (cur - s).max(1.0),
        "reset" => 1.0,
        "pan" if cur > 1.0 && pan_ok => cur,
        "pan" => return Err("pan needs x, y and a zoomed view (zoom in first)".into()),
        _ => return Err(format!("step must be in, out, reset or pan, not {step:?}")),
    };
    Ok((v.min(20.0) * 100.0).round() / 100.0)
}

/// Moves the pointer (the attached view follows it).
fn move_pointer(app: &mut App, x: f64, y: f64) -> Result<(), String> {
    crate::capture::control::warp(app, (x, y))
}

pub fn zoom(app: &mut App, step: &str, at: Option<(f64, f64)>, duration_ms: Option<f64>, centre: bool) -> Result<String, String> {
    let cur = zoom_factor(app);
    let v = zoom_next(cur, step, app.core.config.desktop.zoom_step, at.is_some())?;
    set_zoom_factor(app, v)?;
    if let Some((x, y)) = at
        && v > 1.0
    {
        // Centre (x, y): the view's corner is c × (1 − 1/v), so the pointer goes to
        // c = (p − size/2v) · v/(v − 1), clamped to the monitor.
        let o = crate::capture::outputs(app).into_iter().find(|o| o.contains(x, y)).ok_or("x, y is on no monitor")?;
        // Not centred: the pointer stays on (x, y), which the view always contains.
        let f = v / (v - 1.0);
        let (cx, cy) = if centre {
            (((x - o.x - o.w / (2.0 * v)) * f).clamp(0.0, o.w - 1.0) + o.x, ((y - o.y - o.h / (2.0 * v)) * f).clamp(0.0, o.h - 1.0) + o.y)
        } else {
            (x.clamp(o.x, o.x + o.w - 1.0), y.clamp(o.y, o.y + o.h - 1.0))
        };
        // The view follows the pointer: gliding it pans the view smoothly (reads better in a video).
        let ms = duration_ms.unwrap_or(PAN_MS).clamp(0.0, 5000.0);
        let to = (cx.round(), cy.round());
        let n = (ms / 16.0).round() as u32;
        // The glide starts where the pointer is now (an old answer would jump the person's
        // pointer back first); none in time: straight to the target.
        if ms >= 16.0 {
            crate::wmc::pointer::fresh(app, crate::wmc::pointer::FRESH_BUDGET, move |app, p| match p {
                Some(p) => pan_step(app, 1, n, (p.x as f64, p.y as f64), to),
                None => pan_step(app, 1, 1, to, to),
            });
        } else {
            move_pointer(app, to.0, to.1)?;
            crate::wmc::pointer::refresh(app);
        }
        let verb = if step == "pan" { format!("zoom {v}: view moves") } else { format!("zoom {cur} → {v},") };
        if !centre {
            return Ok(format!("{verb} pointer on {x:.0},{y:.0}, the view around it ({ms:.0} ms)"));
        }
        // Far from the target the pointer distracts (a video): say why and what helps.
        let far = (cx - x).abs() > o.w / (4.0 * v) || (cy - y).abs() > o.h / (4.0 * v);
        let why = if far { "; the camera follows the pointer, so it sits far from the centre – centre: false keeps it on x, y" } else { "" };
        return Ok(format!("{verb} centred on {x:.0},{y:.0} (pointer to {:.0},{:.0}, {ms:.0} ms{why})", cx, cy));
    }
    Ok(format!("zoom {cur} → {v}"))
}

/// Default time the zoomed view glides to a new centre.
const PAN_MS: f64 = 450.0;

/// One step of the pointer's glide that pans the zoomed view (16 ms apart, eased).
fn pan_step(app: &mut App, i: u32, n: u32, from: (f64, f64), to: (f64, f64)) {
    let f = i as f64 / n as f64;
    let e = f * f * (3.0 - 2.0 * f);
    let (x, y) = (from.0 + (to.0 - from.0) * e, from.1 + (to.1 - from.1) * e);
    if let Err(e) = move_pointer(app, x.round(), y.round()) {
        eprintln!("luneod: zoom pan: {e}");
        return;
    }
    if i >= n {
        // Where the pan left the pointer is known by the next tool.
        crate::wmc::pointer::refresh(app);
        return;
    }
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(16)), move |_, _, app: &mut App| {
        pan_step(app, i + 1, n, from, to);
        TimeoutAction::Drop
    });
}

// ---------------------------------------------------------------------------------------------
// Universal copy / paste

/// Super+C/V/X/A: Ctrl+C/V/X/A to the focused surface, Ctrl+Shift+C/V in terminals (the class
/// rules that tag a terminal decide).
pub fn universal(app: &mut App, what: &str) -> Result<String, String> {
    let st = &app.core.wm;
    let rules = app.core.config.hypr.get("window_rule");
    let terminal = st.windows.iter().find(|w| w.id == st.focus.0).is_some_and(|w| crate::launch::has_terminal_tag(&w.app_id, rules));
    // A picture goes to a coding agent with Ctrl+V: the terminal pastes text only.
    let terminal = terminal && !(what == "paste" && crate::clipboard::picture_for_agent(app));
    let (key, mods) = universal_keys(what, terminal)?;
    let combo = format!("{}+{}", mods.to_lowercase().replace(' ', "+"), key.to_lowercase());
    crate::capture::control::press_combo(app, &combo)?;
    Ok(format!("{what}: {} {key}", mods.replace(' ', "+")))
}

/// The key and modifiers a universal copy/paste/cut/all sends.
fn universal_keys(what: &str, terminal: bool) -> Result<(&'static str, &'static str), String> {
    let (key, term_shift) = match what {
        "copy" => ("C", true),
        "paste" => ("V", true),
        "cut" => ("X", false),
        "all" => ("A", false),
        _ => return Err(format!("what must be copy, paste, cut or all, not {what:?}")),
    };
    Ok((key, if terminal && term_shift { "CTRL SHIFT" } else { "CTRL" }))
}

#[cfg(test)]
mod universal_tests {
    use super::universal_keys;

    #[test]
    fn terminals_take_ctrl_shift_for_copy_and_paste_only() {
        assert_eq!(universal_keys("copy", true), Ok(("C", "CTRL SHIFT")));
        assert_eq!(universal_keys("paste", false), Ok(("V", "CTRL")));
        assert_eq!(universal_keys("cut", true), Ok(("X", "CTRL")));
        assert_eq!(universal_keys("all", true), Ok(("A", "CTRL")));
        assert!(universal_keys("zoom", false).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_steps() {
        assert_eq!(zoom_next(1.0, "in", 0.5, false), Ok(1.5));
        assert_eq!(zoom_next(1.5, "out", 0.5, false), Ok(1.0));
        assert_eq!(zoom_next(1.2, "out", 0.5, false), Ok(1.0), "never below 1");
        assert_eq!(zoom_next(19.8, "in", 0.5, false), Ok(20.0), "at most 20");
        assert_eq!(zoom_next(3.0, "reset", 0.5, false), Ok(1.0));
        assert_eq!(zoom_next(1.0, "in", 0.0, false), Ok(1.1), "step at least 0.1");
        assert_eq!(zoom_next(1.0, "in", 1.0 / 3.0, false), Ok(1.33), "two decimals");
        assert_eq!(zoom_next(2.0, "pan", 0.5, true), Ok(2.0));
        assert!(zoom_next(1.0, "pan", 0.5, true).is_err(), "pan needs a zoomed view");
        assert!(zoom_next(2.0, "pan", 0.5, false).is_err(), "pan needs x, y");
        assert!(zoom_next(2.0, "sideways", 0.5, false).is_err());
    }

    /// The view's corner is pointer × (1 − 1/z), the pointer clamped onto the output (luneo-wm's
    /// zoom.rs: a stale pointer past the edge never shows what lies beyond).
    #[test]
    fn zoom_view_on_luneo_wm() {
        use crate::wmc::pointer::Pointer;
        let p = Pointer { output: "B".into(), x: 1800, y: 100, ..Default::default() };
        let r = Some((1600.0, 0.0, 1600.0, 900.0));
        assert_eq!(wm_view(1.0, "B", Some(&p), r), None, "not zoomed");
        assert_eq!(wm_view(2.0, "B", Some(&p), r), Some((2.0, 100.0, 50.0)), "local pointer × (1 − 1/z)");
        assert_eq!(wm_view(2.0, "A", Some(&p), r), None, "the zoom is on the pointer's output only");
        let (z, x, y) = wm_view(2.0, "B", None, r).expect("zoomed");
        assert!(z == 2.0 && x.is_nan() && y.is_nan(), "no fresh pointer: unmappable, never guessed");
        assert_eq!(wm_view(2.0, "B", Some(&p), None), None);
    }

    #[test]
    fn zoom_corner() {
        assert_eq!(view_corner(2.0, (200.0, 100.0), (1600.0, 900.0)), (100.0, 50.0));
        assert_eq!(view_corner(4.0, (1599.0, 899.0), (1600.0, 900.0)), (1199.25, 674.25));
        assert_eq!(view_corner(2.0, (2400.0, -30.0), (1600.0, 900.0)), (799.5, 0.0));
        assert_eq!(view_corner(2.0, (5.0, 5.0), (0.0, 0.0)), (0.0, 0.0));
    }
}
