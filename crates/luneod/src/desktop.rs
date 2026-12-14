//! Desktop behaviour from KC's old Hyprland Lua (M12f, SPEC 2026-12-05), configured in
//! `[desktop]` (Setup → Desktop): the lid, zoom and universal copy/paste. Workspaces per monitor
//! live in `wsmap`.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use serde::Deserialize;
use toml::{Table, Value};

use crate::app::App;
use crate::hypr::lua_str;

/// Laptop panels by connector name.
pub fn internal(name: &str) -> bool {
    name.starts_with("eDP") || name.starts_with("LVDS") || name.starts_with("DSI")
}

#[derive(Default)]
pub struct State {
    /// The internal display this luneod turned off for a closed lid.
    pub lid_off: Option<String>,
    /// Windows popped out of the tiling (desktop.pop), by address: refitted on another monitor.
    pub popped: std::collections::HashSet<String>,
}

// ---------------------------------------------------------------------------------------------
// Lid

/// `closed`: the lid switch turned on. Returns what was done.
pub fn lid(app: &mut App, closed: bool) -> Result<String, String> {
    if crate::wmc::on(app) {
        // luneo-wm: logind's LidClosed drives it (crate::lid), not a switch bind.
        let _ = closed;
        return Err("on luneo-wm the lid comes from logind (see `luneo introspect` .lid)".into());
    }
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    if !closed {
        let Some(name) = app.core.desktop.lid_off.take() else { return Ok("lid opened".into()) };
        // Back to the configured rule for that monitor (or Hyprland's preferred mode).
        let rule = monitor_rule(app, &name);
        let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
        let r = h.request(&format!("eval hl.monitor({})", crate::hyprconf::lua_inline(&rule)))?;
        if r.trim().starts_with("error") {
            app.core.desktop.lid_off = Some(name.clone());
            return Err(format!("lid opened: {name}: {}", r.trim()));
        }
        return Ok(format!("lid opened: {name} on"));
    }
    let mons = &h.model.monitors;
    let inside = mons.iter().find(|m| internal(&m.name)).map(|m| m.name.clone());
    let external = mons.iter().any(|m| !internal(&m.name) && !crate::capture::testmon::is_test(&m.name));
    let d = app.core.config.desktop.clone();
    let what = if external { d.lid_docked.as_str() } else { d.lid_alone.as_str() };
    match (what, inside) {
        ("display-off", Some(name)) if external => {
            h.request(&format!("eval hl.monitor({{ output = {}, disabled = true }})", lua_str(&name)))?;
            app.core.desktop.lid_off = Some(name.clone());
            Ok(format!("lid closed: {name} off"))
        }
        ("lock", _) => crate::lock::lock(app).map(|_| "lid closed: locked".into()),
        ("suspend", _) => crate::lock::sleep(app).map(|_| "lid closed: suspend".into()),
        _ => Ok("lid closed: nothing to do".into()),
    }
}

/// The monitor rule for `name` from the merged `[hypr]` (connector or `desc:` match).
fn monitor_rule(app: &App, name: &str) -> Table {
    let desc = app
        .core
        .hypr
        .as_ref()
        .and_then(|h| h.query::<Vec<crate::wintypes::Monitor>>("monitors all").ok())
        .and_then(|ms| ms.into_iter().find(|m| m.name == name).map(|m| m.description))
        .unwrap_or_default();
    let cfg = crate::hyprconf::merged(&app.core.config.hypr).unwrap_or_default();
    let mut rule = crate::hyprconf::list(cfg.get("monitor").unwrap_or(&Value::Array(Vec::new())))
        .into_iter()
        .find(|r| r.get("output").and_then(Value::as_str).is_some_and(|o| crate::monitors::rule_matches(o, name, &desc)))
        .unwrap_or_else(|| {
            let mut t = Table::new();
            t.insert("mode".into(), Value::String("preferred".into()));
            t.insert("position".into(), Value::String("auto".into()));
            t.insert("scale".into(), Value::String("auto".into()));
            t
        });
    rule.insert("output".into(), Value::String(name.to_string()));
    // Hyprland 0.57 keeps a disabled output off unless the rule says otherwise.
    rule.insert("disabled".into(), Value::Boolean(false));
    rule
}

// ---------------------------------------------------------------------------------------------
// Zoom

#[derive(Deserialize)]
struct FloatOpt {
    #[serde(default)]
    float: f64,
}

#[derive(Deserialize)]
struct BoolOpt {
    #[serde(default)]
    int: i64,
}

/// How `output` is zoomed right now on Hyprland: (factor, logical top left of the view on it).
/// Hyprland zooms the monitor under the pointer; with the camera attached (luneo's zoom sets that)
/// the view's corner is pointer × (1 − 1/factor). A free camera gives NaN corners (unmappable).
/// luneo-wm: [`zoom_view_wm`].
pub fn zoom_view(app: &App, output: &str) -> Option<(f64, f64, f64)> {
    let h = app.core.hypr.as_ref()?;
    let z = h.query::<FloatOpt>("getoption cursor:zoom_factor").ok()?.float;
    if z <= 1.001 {
        return None;
    }
    let (cx, cy) = crate::capture::control::cursor_pos(app)?;
    let o = crate::capture::outputs(app).into_iter().find(|o| o.name == output)?;
    if !o.contains(cx as f64, cy as f64) {
        return None;
    }
    if h.query::<BoolOpt>("getoption cursor:zoom_detached_camera").map_or(true, |b| b.int != 0) {
        return Some((z, f64::NAN, f64::NAN));
    }
    let (x, y) = view_corner(z, (cx as f64 - o.x, cy as f64 - o.y), (o.w, o.h));
    Some((z, x, y))
}

/// The same on luneo-wm (v9): the factor luneod sent, zooming the pointer's output, always
/// attached. `pointer` must be an answer newer than the image (wmc::pointer::fresh); without one a
/// zoomed output is unmappable (NaN corners: clicks are refused, never mis-mapped). A per-output
/// zoom (`luneo-wm msg zoom NAME`, debug guests only) is invisible to luneod.
pub fn zoom_view_wm(app: &App, output: &str, pointer: Option<&crate::wmc::pointer::Pointer>) -> Option<(f64, f64, f64)> {
    let o = crate::capture::outputs(app).into_iter().find(|o| o.name == output).map(|o| (o.x, o.y, o.w, o.h));
    wm_view(crate::wmc::zoom(&app.core.wm), output, pointer, o)
}

/// [`zoom_view_wm`] for factor `z` and output `output` at `rect` (x, y, w, h; None: unknown).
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
fn zoom_factor(app: &App) -> Result<f64, String> {
    if crate::wmc::on(app) {
        return Ok(crate::wmc::zoom(&app.core.wm));
    }
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    Ok(h.query::<FloatOpt>("getoption cursor:zoom_factor").map(|o| o.float).unwrap_or(1.0).max(1.0))
}

/// Sets the desktop zoom, the camera on the pointer: the view is then predictable (agents click
/// into it).
fn set_zoom_factor(app: &mut App, v: f64) -> Result<(), String> {
    if crate::wmc::on(app) {
        return if crate::wmc::set_zoom(app, v) { Ok(()) } else { Err("this luneo-wm has no zoom (needs luneo_wm_v1 v9)".into()) };
    }
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let r = h.request(&format!("eval hl.config({{ cursor = {{ zoom_factor = {v}, zoom_detached_camera = false }} }})"))?;
    if r.trim() != "ok" {
        return Err(r.trim().to_string());
    }
    Ok(())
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
    if crate::wmc::on(app) {
        return crate::capture::control::warp(app, (x, y));
    }
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    h.request(&format!("eval hl.dispatch(hl.dsp.cursor.move({{ x = {x}, y = {y} }}))")).map(|_| ())
}

pub fn zoom(app: &mut App, step: &str, at: Option<(f64, f64)>, duration_ms: Option<f64>, centre: bool) -> Result<String, String> {
    let cur = zoom_factor(app)?;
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
        if crate::wmc::on(app) {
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
        } else {
            match crate::capture::control::cursor_pos(app) {
                Some((a, b)) if ms >= 16.0 => pan_step(app, 1, n, (a as f64, b as f64), to),
                _ => move_pointer(app, to.0, to.1)?,
            }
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
        // luneo-wm: where the pan left the pointer is known by the next tool.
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

#[derive(Deserialize, Default)]
struct ActiveTags {
    #[serde(default)]
    tags: Vec<String>,
}

/// Super+C/V/X/A: Ctrl+C/V/X/A to the focused surface, Ctrl+Shift+C/V in terminals (tag
/// `terminal`). Sent as key states without a window target, so layer surfaces get them too; the
/// release comes 50 ms later (send_shortcut sometimes leaves a key stuck).
pub fn universal(app: &mut App, what: &str) -> Result<String, String> {
    if crate::wmc::on(app) {
        // luneo-wm has no tags: the same class rules that tag a terminal on Hyprland decide.
        let st = &app.core.wm;
        let rules = app.core.config.hypr.get("window_rule");
        let terminal = st.windows.iter().find(|w| w.id == st.focus.0).is_some_and(|w| crate::launch::has_terminal_tag(&w.app_id, rules));
        let (key, mods) = universal_keys(what, terminal)?;
        let combo = format!("{}+{}", mods.to_lowercase().replace(' ', "+"), key.to_lowercase());
        crate::capture::control::press_combo(app, &combo)?;
        return Ok(format!("{what}: {} {key}", mods.replace(' ', "+")));
    }
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let terminal = h
        .query::<ActiveTags>("activewindow")
        .unwrap_or_default()
        .tags
        .iter()
        .any(|t| t.trim_end_matches('*') == "terminal");
    let (key, mods) = universal_keys(what, terminal)?;
    let state = |s: &str| format!("hl.dsp.send_key_state({{ mods = {}, key = {}, state = {} }})", lua_str(mods), lua_str(key), lua_str(s));
    h.dispatch(&state("down"))?;
    let up = state("up");
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(50)), move |_, _, app: &mut App| {
        if let Some(h) = &app.core.hypr
            && let Err(e) = h.dispatch(&up)
        {
            eprintln!("luneod: universal {e}");
        }
        TimeoutAction::Drop
    });
    Ok(format!("{what}: {} {key}", mods.replace(' ', "+")))
}

/// The key and modifiers (Hyprland spelling) a universal copy/paste/cut/all sends.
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

// ---------------------------------------------------------------------------------------------
// Pop (KC, 2026-12-06): the active window leaves the tiling and floats, centred, as the largest
// 16:9 box that fits its monitor; again: back into the tiling. On another monitor it refits.

#[derive(Deserialize)]
struct PopWin {
    address: String,
    #[serde(default)]
    floating: bool,
    #[serde(default)]
    monitor: i64,
}

#[derive(Deserialize)]
struct MonGeo {
    id: i64,
    #[serde(default)]
    x: i64,
    #[serde(default)]
    y: i64,
    width: i64,
    height: i64,
    scale: f64,
    #[serde(default)]
    transform: i64,
    /// Reserved edges (bars): left, top, right, bottom.
    #[serde(default)]
    reserved: Vec<i64>,
}

/// The largest 16:9 box centred in the area (x, y, w, h), rounded to whole pixels.
fn fit_16_9(x: f64, y: f64, w: f64, h: f64) -> (i64, i64, i64, i64) {
    let bw = w.min(h * 16.0 / 9.0);
    let bh = bw * 9.0 / 16.0;
    ((x + (w - bw) / 2.0).round() as i64, (y + (h - bh) / 2.0).round() as i64, bw.round() as i64, bh.round() as i64)
}

/// The pop box on monitor `m` (logical layout pixels, inside its reserved edges).
fn pop_box(m: &MonGeo) -> (i64, i64, i64, i64) {
    let s = if m.scale > 0.0 { m.scale } else { 1.0 };
    let (mut w, mut h) = (m.width as f64 / s, m.height as f64 / s);
    if m.transform % 2 == 1 {
        std::mem::swap(&mut w, &mut h);
    }
    let r = |i: usize| m.reserved.get(i).copied().unwrap_or(0) as f64;
    fit_16_9(m.x as f64 + r(0), m.y as f64 + r(1), w - r(0) - r(2), h - r(1) - r(3))
}

/// Floats window `addr` into the pop box of monitor `mon`.
fn pop_place(app: &App, addr: &str, mon: i64, float: bool) -> Result<(i64, i64, i64, i64), String> {
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let mons = h.query::<Vec<MonGeo>>("monitors")?;
    let m = mons.iter().find(|m| m.id == mon).ok_or("the window's monitor is gone")?;
    let (x, y, w, hh) = pop_box(m);
    let win = format!("window = \"address:{addr}\"");
    let mut lua = String::new();
    if float {
        lua.push_str(&format!("hl.dispatch(hl.dsp.window.float({{ action = \"enable\", {win} }}))\n"));
    }
    lua.push_str(&format!("hl.dispatch(hl.dsp.window.resize({{ x = {w}, y = {hh}, {win} }}))\n"));
    lua.push_str(&format!("hl.dispatch(hl.dsp.window.move({{ x = {x}, y = {y}, {win} }}))\n"));
    let r = h.request(&format!("eval {lua}"))?;
    if r.trim() != "ok" {
        return Err(format!("hyprland: {}", r.trim()));
    }
    Ok((x, y, w, hh))
}

/// Pops the window (`address`, else the active one) out of the tiling, or puts a floating one
/// back. Returns what was done and the window's address.
pub fn pop(app: &mut App, address: Option<&str>) -> Result<(String, String), String> {
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let clients = h.query::<Vec<PopWin>>("clients")?;
    let addr = match address.filter(|a| !a.is_empty()) {
        Some(a) => a.to_string(),
        None => h.query::<PopWin>("activewindow").map(|w| w.address).unwrap_or_default(),
    };
    let w = clients.iter().find(|w| w.address == addr).ok_or("no active window")?;
    // Forget windows that are gone.
    app.core.desktop.popped.retain(|a| clients.iter().any(|w| &w.address == a));
    if w.floating {
        let lua = format!("hl.dsp.window.float({{ action = \"disable\", window = \"address:{addr}\" }})");
        h.dispatch(&lua)?;
        app.core.desktop.popped.remove(&addr);
        return Ok(("back in the tiling".into(), addr));
    }
    let (x, y, bw, bh) = pop_place(app, &addr, w.monitor, true)?;
    app.core.desktop.popped.insert(addr.clone());
    Ok((format!("popped out: {bw}x{bh} at {x},{y}"), addr))
}

/// `movewindowv2>>addr,wsid,wsname`: a popped window on another monitor gets that monitor's box.
pub fn window_moved(app: &mut App, data: &str) {
    let Some(a) = data.split(',').next() else { return };
    let addr = if a.starts_with("0x") { a.to_string() } else { format!("0x{a}") };
    if !app.core.desktop.popped.contains(&addr) {
        return;
    }
    // Hyprland reports the move before the window's monitor field follows: look a moment later.
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(30)), move |_, _, app: &mut App| {
        let w = app.core.hypr.as_ref().and_then(|h| h.query::<Vec<PopWin>>("clients").ok()).and_then(|c| c.into_iter().find(|w| w.address == addr));
        match w {
            Some(w) if w.floating => {
                if let Err(e) = pop_place(app, &addr, w.monitor, false) {
                    eprintln!("luneod: pop refit: {e}");
                }
            }
            // Tiled again by other means, or closed.
            _ => {
                app.core.desktop.popped.remove(&addr);
            }
        }
        TimeoutAction::Drop
    });
}

// ---------------------------------------------------------------------------------------------
// Monitor recovery (B-046)

#[derive(Debug, PartialEq)]
enum Recover {
    Nothing,
    /// luneo turned the internal panel off for a closed lid and the last external screen left:
    /// turn it back on, then do what a closed lid without a monitor does.
    LidAlone(String),
    /// No screen is on at all: turn this (disabled) internal panel on.
    Enable(String),
}

/// `on`: connected, enabled monitors (not test monitors); `disabled`: connected but disabled ones.
fn recover(lid_off: Option<&str>, on: &[&str], disabled: &[&str]) -> Recover {
    let external = on.iter().any(|m| !internal(m));
    if let Some(name) = lid_off
        && !external
    {
        return Recover::LidAlone(name.to_string());
    }
    if on.is_empty()
        && let Some(i) = disabled.iter().find(|m| internal(m))
    {
        return Recover::Enable(i.to_string());
    }
    Recover::Nothing
}

#[derive(Deserialize)]
struct MonAll {
    name: String,
    #[serde(default)]
    disabled: bool,
}

/// Monitors came or went: never leave the user without a screen (Omarchy's
/// recover-internal-monitor did this).
pub fn layout_changed(app: &mut App) {
    let Some(h) = &app.core.hypr else { return };
    let all = h.query::<Vec<MonAll>>("monitors all").unwrap_or_default();
    let on: Vec<&str> = all.iter().filter(|m| !m.disabled && !crate::capture::testmon::is_test(&m.name)).map(|m| m.name.as_str()).collect();
    let off: Vec<&str> = all.iter().filter(|m| m.disabled).map(|m| m.name.as_str()).collect();
    match recover(app.core.desktop.lid_off.as_deref(), &on, &off) {
        Recover::Nothing => {}
        Recover::LidAlone(name) => {
            app.core.desktop.lid_off = None;
            eprintln!("luneod: last external monitor gone with the lid closed: {name} on");
            enable(app, &name);
            let what = app.core.config.desktop.lid_alone.clone();
            let r = match what.as_str() {
                "lock" => crate::lock::lock(app).map(|_| ()),
                "suspend" => crate::lock::sleep(app),
                _ => Ok(()),
            };
            if let Err(e) = r {
                eprintln!("luneod: lid: {e}");
            }
        }
        Recover::Enable(name) => {
            eprintln!("luneod: no screen on: enabling {name}");
            enable(app, &name);
        }
    }
}

fn enable(app: &mut App, name: &str) {
    let rule = monitor_rule(app, name);
    let Some(h) = &app.core.hypr else { return };
    match h.request(&format!("eval hl.monitor({})", crate::hyprconf::lua_inline(&rule))) {
        Ok(r) if r.trim().starts_with("error") => eprintln!("luneod: enable {name}: {}", r.trim()),
        Ok(_) => {}
        Err(e) => eprintln!("luneod: enable {name}: {e}"),
    }
}

/// After a Hyprland reload (runtime monitor state is gone).
pub fn reloaded(app: &mut App) {
    if let Some(name) = app.core.desktop.lid_off.clone()
        && let Some(h) = &app.core.hypr
        && let Err(e) = h.request(&format!("eval hl.monitor({{ output = {}, disabled = true }})", lua_str(&name)))
    {
        eprintln!("luneod: lid: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same steps and limits on Hyprland and luneo-wm.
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

    #[test]
    fn pop_boxes() {
        // DP-2: full height, centred.
        assert_eq!(fit_16_9(0.0, 0.0, 3440.0, 1440.0), (440, 0, 2560, 1440));
        // eDP-1 (1280x800 logical, below DP-2 at y 1440): full width.
        assert_eq!(fit_16_9(0.0, 1440.0, 1280.0, 800.0), (0, 1480, 1280, 720));
        // Scale and rotation: a 1920x1200 panel at scale 1.5 turned 90°.
        let m = MonGeo { id: 0, x: 0, y: 0, width: 1920, height: 1200, scale: 1.5, transform: 1, reserved: vec![] };
        assert_eq!(pop_box(&m), (0, 415, 800, 450));
    }

    #[test]
    fn recovery() {
        // Docked with the lid closed: nothing to do.
        assert_eq!(recover(Some("eDP-1"), &["DP-2"], &["eDP-1"]), Recover::Nothing);
        // The external left: the panel comes back.
        assert_eq!(recover(Some("eDP-1"), &[], &["eDP-1"]), Recover::LidAlone("eDP-1".into()));
        // Disabled by a rule and nothing else on: enable it anyway.
        assert_eq!(recover(None, &[], &["eDP-1"]), Recover::Enable("eDP-1".into()));
        // An external disabled on purpose while the panel is on: leave it.
        assert_eq!(recover(None, &["eDP-1"], &["DP-2"]), Recover::Nothing);
        // Only an external is disabled and nothing is on: no internal to rescue.
        assert_eq!(recover(None, &[], &["DP-2"]), Recover::Nothing);
    }
}
