//! Setup → Animations (M12e, simplified on KC's request, SPEC 2026-12-05): a style, a tempo and
//! four areas in plain words, each with a small preview. Stored as `[hypr.motion]`; hyprconf
//! expands it into Hyprland's animation leaves (`hyprconf::Motion`). Own `[hypr.animation]` /
//! `[hypr.curve]` entries in luneo.toml still win; they have no editor.

use std::cell::Cell;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Rgba};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use toml::Value;

use crate::app::{App, KeyIn};
use crate::hyprconf::{MOTION_STYLES, MOTION_WINDOWS, MOTION_WORKSPACES, Motion};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, num_font, selection, ui, upper};
use crate::theme::Theme;

const R_STYLE: usize = 0;
const R_TEMPO: usize = 1;
const R_WINDOWS: usize = 2;
const R_WORKSPACES: usize = 3;
const R_FADE: usize = 4;
const R_BORDER: usize = 5;
const R_WRAP: usize = 6;
const ROWS: usize = 7;

const LABELS: [&str; ROWS] =
    ["Style", "Tempo", "Windows open and close", "Switching workspaces", "Fading in and out", "Border colour", "Slide between last and first"];
/// What a row does (its second line while it isn't greyed out).
fn what_of(row: usize) -> &'static str {
    match row {
        R_STYLE => "the character of every animation",
        R_TEMPO => "speeds every animation up or down",
        R_WINDOWS => "when a window appears or closes",
        R_WORKSPACES => "when you switch to another workspace",
        R_FADE => "windows, menus and the panel fade in and out",
        R_BORDER => "the active window's border colour changes smoothly",
        _ => "workspace switches from the last to the first keep sliding the same way",
    }
}

/// Setup search (KC 2026-12-11): each row's label and short description as painted, with its
/// index in `LABELS`.
pub fn search(_: &App) -> Vec<crate::setup::SearchRow> {
    LABELS.iter().enumerate().map(|(row, l)| crate::setup::SearchRow { row, label: l.to_string(), what: what_of(row).into() }).collect()
}

/// Selects row `i` (a search hit on this page was opened).
pub fn select(app: &mut App, i: usize) {
    let p = &mut app.ui.setup.anim;
    p.reset_view();
    p.sel = i.min(ROWS - 1);
}

/// Preview box clicks: Hit::SetupField(PREVIEW + row).
const PREVIEW: usize = 200;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// Kept for the setup API (the page has no scrolling list).
    scroll: Cell<usize>,
    /// Preview running: start and the row it shows.
    play: Option<(Instant, usize)>,
}

impl Page {
    pub fn form_closed(&self) -> bool {
        true
    }
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.scroll.set(0);
        self.play = None;
    }
}

fn style_label(s: &str) -> &'static str {
    match s {
        "off" => "Off",
        "calm" => "Calm",
        "brisk" => "Brisk",
        "playful" => "Playful",
        _ => "Normal",
    }
}

fn windows_label(s: &str) -> &'static str {
    match s {
        "slide" => "Slide in",
        "fade" => "Fade only",
        "off" => "Off",
        _ => "Pop in",
    }
}

fn workspaces_label(s: &str) -> &'static str {
    match s {
        "slide" => "Slide sideways",
        "slidevert" => "Slide up and down",
        "fade" => "Fade",
        _ => "Off",
    }
}

fn motion(app: &App) -> Motion {
    Motion::from(app.core.config.hypr.get("motion"))
}

fn wrap_default() -> bool {
    crate::hyprconf::defaults().ok().and_then(|d| d.get("animations")?.get("workspace_wraparound")?.as_bool()).unwrap_or(false)
}

fn wrap(app: &App) -> bool {
    app.core.config.hypr.get("animations").and_then(|a| a.get("workspace_wraparound")).and_then(Value::as_bool).unwrap_or_else(wrap_default)
}

/// Whether a row differs from luneo's default.
fn changed(app: &App, row: usize) -> bool {
    if row == R_WRAP {
        return wrap(app) != wrap_default();
    }
    let (m, d) = (motion(app), Motion::default());
    match row {
        R_STYLE => m.style != d.style,
        R_TEMPO => (m.tempo - d.tempo).abs() > 1e-6,
        R_WINDOWS => m.windows != d.windows,
        R_WORKSPACES => m.workspaces != d.workspaces,
        R_FADE => m.fade != d.fade,
        _ => m.border != d.border,
    }
}

/// Navigation counts: (rows changed, rows).
pub fn counts(app: &App) -> (usize, usize) {
    ((0..ROWS).filter(|r| changed(app, *r)).count(), ROWS)
}

// ---------------------------------------------------------------------------------------------
// Changes

fn set(app: &mut App, key: &str, value: Option<Json>) -> Result<(), String> {
    let call = match value {
        Some(v) => luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": v }) },
        None => luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": key }) },
    };
    let r = crate::actions::run(app, call, false, false, true).map(|_| ()).map_err(|e| e.message);
    if r.is_ok() && app.core.hyprconf.error.is_some() {
        return Err(format!("Hyprland rejected it: {}", app.core.hyprconf.error.clone().unwrap_or_default()));
    }
    r
}

/// Writes one `[hypr.motion]` field; the default value is unset instead.
fn set_motion(app: &mut App, field: &str, value: Json, default: Json) {
    let r = set(app, &format!("hypr.motion.{field}"), (value != default).then_some(value));
    if let Err(e) = r {
        note(app, &e, true);
    }
}

fn cycle<'a>(list: &[&'a str], cur: &str, d: i64) -> &'a str {
    let i = list.iter().position(|s| *s == cur).unwrap_or(0) as i64;
    list[(i + d).rem_euclid(list.len() as i64) as usize]
}

/// Changes a row by `d` steps (←→, Space = +1). Big: Shift on the tempo.
fn change(app: &mut App, row: usize, d: i64, big: bool) {
    let (m, def) = (motion(app), Motion::default());
    match row {
        R_STYLE => set_motion(app, "style", json!(cycle(&MOTION_STYLES, &m.style, d)), json!(def.style)),
        R_TEMPO => {
            let step = if big { 0.5 } else { 0.1 };
            let v = ((m.tempo + step * d as f64).clamp(0.5, 2.0) * 10.0).round() / 10.0;
            set_motion(app, "tempo", json!(v), json!(def.tempo));
        }
        R_WINDOWS => set_motion(app, "windows", json!(cycle(&MOTION_WINDOWS, &m.windows, d)), json!(def.windows)),
        R_WORKSPACES => set_motion(app, "workspaces", json!(cycle(&MOTION_WORKSPACES, &m.workspaces, d)), json!(def.workspaces)),
        R_FADE => set_motion(app, "fade", json!(!m.fade), json!(def.fade)),
        R_BORDER => set_motion(app, "border", json!(!m.border), json!(def.border)),
        _ => {
            let v = !wrap(app);
            if let Err(e) = set(app, "hypr.animations.workspace_wraparound", (v != wrap_default()).then_some(json!(v))) {
                note(app, &e, true);
            }
        }
    }
}

fn reset(app: &mut App, row: usize) {
    let key = match row {
        R_STYLE => "hypr.motion.style",
        R_TEMPO => "hypr.motion.tempo",
        R_WINDOWS => "hypr.motion.windows",
        R_WORKSPACES => "hypr.motion.workspaces",
        R_FADE => "hypr.motion.fade",
        R_BORDER => "hypr.motion.border",
        _ => "hypr.animations.workspace_wraparound",
    };
    if !changed(app, row) {
        note(app, "already luneo's default", false);
        return;
    }
    match set(app, key, None) {
        Ok(()) => note(app, &format!("{}: back to luneo's default", LABELS[row]), false),
        Err(e) => note(app, &e, true),
    }
}

// ---------------------------------------------------------------------------------------------
// Preview

/// The row whose preview a change on `row` plays.
fn preview_row(row: usize) -> Option<usize> {
    match row {
        R_STYLE | R_TEMPO | R_WINDOWS | R_FADE => Some(R_WINDOWS),
        R_WORKSPACES => Some(R_WORKSPACES),
        _ => None,
    }
}

/// Duration of a preview: the animation's speed (×100 ms) times the style and tempo factor.
fn duration(m: &Motion, row: usize) -> Duration {
    let base = if row == R_WORKSPACES { 3.0 } else { 4.1 };
    Duration::from_secs_f64((base * m.factor() * 0.1).clamp(0.05, 3.0))
}

/// A short pause before the motion, so the start state is visible.
const LEAD: Duration = Duration::from_millis(150);

fn play(app: &mut App, row: usize) {
    let Some(row) = preview_row(row) else { return };
    let start = app.ui.setup.anim.play.is_none();
    app.ui.setup.anim.play = Some((Instant::now(), row));
    if !start {
        return;
    }
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(16)), |_, _, app: &mut App| {
        crate::card::refresh(app);
        let m = motion(app);
        let done = app.ui.setup.anim.play.is_none_or(|(t, r)| t.elapsed() > LEAD + duration(&m, r) + Duration::from_millis(400));
        if done {
            app.ui.setup.anim.play = None;
            crate::card::refresh(app);
            TimeoutAction::Drop
        } else {
            TimeoutAction::ToDuration(Duration::from_millis(16))
        }
    });
}

/// Progress 0…1 (eased; may overshoot) of the preview of `row`, None when it doesn't run.
fn progress(app: &App, m: &Motion, row: usize) -> Option<f64> {
    let (t, r) = app.ui.setup.anim.play?;
    if r != row {
        return None;
    }
    let e = t.elapsed().saturating_sub(LEAD).as_secs_f64() / duration(m, row).as_secs_f64();
    let curve = if m.style == "playful" { [0.05, 0.9, 0.1, 1.1] } else { [0.23, 1.0, 0.32, 1.0] };
    Some(bezier(curve, e.min(1.0)))
}

/// Cubic Bézier from (0,0) to (1,1): y at x.
pub fn bezier(p: [f64; 4], x: f64) -> f64 {
    let at = |a: f64, b: f64, s: f64| 3.0 * (1.0 - s).powi(2) * s * a + 3.0 * (1.0 - s) * s * s * b + s.powi(3);
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if at(p[0], p[2], mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    at(p[1], p[3], (lo + hi) / 2.0)
}

fn with_alpha(c: Rgba, a: f32) -> Rgba {
    Rgba(c.0, c.1, c.2, (c.3 as f32 * a.clamp(0.0, 1.0)).round() as u8)
}

/// A preview box: a "window" opening, or two "workspaces" switching. `p`: progress, None = at rest.
#[allow(clippy::too_many_arguments)]
fn preview(c: &mut Canvas, t: &Theme, m: &Motion, row: usize, p: Option<f64>, x: f32, y: f32, w: f32, h: f32) {
    c.border(x, y, w, h, t.radius.min(6.0), 1.0, t.line);
    // With all animations off, or for "off", the change happens at once.
    let instant = m.style == "off";
    let v = match p {
        Some(_) if instant => 1.0,
        Some(v) => v as f32,
        None => 1.0,
    };
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    if row == R_WINDOWS {
        let (bw, bh) = (w * 0.42, h * 0.6);
        let fade = |v: f32| if m.fade { v } else { 1.0 };
        let (sc, dx, a) = match m.windows.as_str() {
            "popin" => (0.87 + 0.13 * v, 0.0, fade(v)),
            "slide" => (1.0, (1.0 - v) * (w / 2.0 - bw / 2.0 - 4.0), fade(v)),
            "fade" => (1.0, 0.0, fade(v)),
            _ => (1.0, 0.0, 1.0),
        };
        let (ww, wh) = (bw * sc, bh * sc);
        let a = a.clamp(0.0, 1.0);
        c.rrect(cx - ww / 2.0 - dx, cy - wh / 2.0, ww, wh, t.radius.min(4.0), with_alpha(t.accent, a));
        if m.border {
            c.border(cx - ww / 2.0 - dx, cy - wh / 2.0, ww, wh, t.radius.min(4.0), 1.5, with_alpha(t.text, a));
        }
    } else {
        let (bw, bh) = (w * 0.3, h * 0.6);
        // At rest the new workspace (accent) shows; a run starts from the old one (grey).
        let v = if p.is_none() || instant || m.workspaces == "off" { 1.0 } else { v.clamp(0.0, 1.0) };
        let v = if p.is_some() && m.workspaces == "off" && !instant {
            // Off: switch at the end of the lead.
            if p.unwrap_or(0.0) > 0.0 { 1.0 } else { 0.0 }
        } else {
            v
        };
        let tx = w / 2.0 - bw / 2.0 - 4.0;
        let ty = h / 2.0 - bh / 2.0 - 2.0;
        let (ax, ay, bx, by) = match m.workspaces.as_str() {
            "slide" => (-v * tx, 0.0, (1.0 - v) * tx, 0.0),
            "slidevert" => (0.0, -v * ty, 0.0, (1.0 - v) * ty),
            _ => (0.0, 0.0, 0.0, 0.0),
        };
        c.rrect(cx - bw / 2.0 + ax, cy - bh / 2.0 + ay, bw, bh, t.radius.min(4.0), with_alpha(t.muted, 1.0 - v));
        c.rrect(cx - bw / 2.0 + bx, cy - bh / 2.0 + by, bw, bh, t.radius.min(4.0), with_alpha(t.accent, v));
    }
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let sel = app.ui.setup.anim.sel;
    match k.sym {
        Keysym::Down => app.ui.setup.anim.sel = (sel + 1).min(ROWS - 1),
        Keysym::Up => app.ui.setup.anim.sel = sel.saturating_sub(1),
        Keysym::Right | Keysym::space => {
            change(app, sel, 1, k.shift);
            play(app, sel);
        }
        Keysym::Return | Keysym::KP_Enter => match preview_row(sel) {
            Some(_) => play(app, sel),
            None => change(app, sel, 1, false),
        },
        Keysym::Delete => {
            reset(app, sel);
            play(app, sel);
        }
        _ => return false,
    }
    true
}

/// ← on the page: one step back on a chooser; false (back to the navigation) on toggles.
pub fn left(app: &mut App, k: &KeyIn) -> bool {
    let sel = app.ui.setup.anim.sel;
    if matches!(sel, R_FADE | R_BORDER | R_WRAP) {
        return false;
    }
    change(app, sel, -1, k.shift);
    play(app, sel);
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    match *hit {
        Hit::SetupRow(r) if r < ROWS => {
            let again = app.ui.setup.anim.sel == r;
            app.ui.setup.anim.sel = r;
            if again {
                change(app, r, 1, false);
                play(app, r);
            }
        }
        Hit::SetupField(i) if i >= PREVIEW => play(app, i - PREVIEW),
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let p = &mut app.ui.setup.anim;
    p.sel = (p.sel as i64 + delta).clamp(0, ROWS as i64 - 1) as usize;
}

pub fn closed(app: &mut App) {
    app.ui.setup.anim.play = None;
}

pub fn hint(app: &App) -> &'static str {
    match app.ui.setup.anim.sel {
        R_TEMPO => "←→ slower / faster (shift: big steps) · enter preview · del default · tab sections",
        R_FADE | R_BORDER | R_WRAP => "space or → on/off · del default · tab sections",
        _ => "←→ change · enter preview · del default · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let m = motion(app);
    json!({
        "selected": LABELS[app.ui.setup.anim.sel.min(ROWS - 1)],
        "style": m.style, "tempo": m.tempo, "windows": m.windows, "workspaces": m.workspaces,
        "fade": m.fade, "border": m.border, "wraparound": wrap(app),
        "playing": app.ui.setup.anim.play.map(|(_, r)| LABELS[r]),
    })
}

/// Snapshot: the page, or (`edit`) with the window preview mid-play.
pub fn snapshot_state(app: &mut App, edit: bool) {
    let p = &mut app.ui.setup.anim;
    p.sel = if edit { R_WINDOWS } else { R_STYLE };
    p.play = edit.then(|| (Instant::now().checked_sub(LEAD + Duration::from_millis(60)).unwrap_or_else(Instant::now), R_WINDOWS));
}

// ---------------------------------------------------------------------------------------------
// Paint

fn toggle(c: &mut Canvas, t: &Theme, x: f32, cy: f32, on: bool) {
    let (tw, th) = (34.0, 16.0);
    c.border(x, cy - th / 2.0, tw, th, t.radius.min(8.0), 1.0, if on { t.accent } else { t.line_strong });
    let kx = if on { x + tw - 13.0 } else { x + 3.0 };
    c.rrect(kx, cy - 5.0, 10.0, 10.0, t.radius.min(5.0), if on { t.accent } else { t.muted });
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let m = motion(app);
    let sel = app.ui.setup.anim.sel.min(ROWS - 1);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let vx = lx + 36.0 + 300.0;
    let right = lx + lw - 20.0;
    let row_h = ROW_H + 24.0;
    let nf = num_font(t, t.fs_small);
    let mut ry = y + 6.0;
    for (row, label) in LABELS.iter().enumerate() {
        let head = match row {
            R_STYLE => Some("All animations · how everything on the desktop moves"),
            R_WINDOWS => Some("What moves · turn single kinds of animation on or off"),
            _ => None,
        };
        if let Some(head) = head {
            c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, head), lf, t.faint);
            ry += SUB_H;
        }
        let is_sel = row == sel;
        let cy = ry + row_h / 2.0;
        // Label on the first line, what it does on the second.
        let (ly, dy) = (cy - 10.0, cy + 12.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(row));
        if changed(app, row) {
            c.rrect(lx + 20.0, ly - 3.0, 6.0, 6.0, 3.0, t.accent);
        }
        // Everything but the style and wraparound is greyed out while animations are off.
        let slides = matches!(m.workspaces.as_str(), "slide" | "slidevert");
        let dim = (m.style == "off" && row != R_STYLE) || (row == R_WRAP && !slides);
        c.text(lx + 36.0, ly, label, ui(t, t.fs_body, is_sel), if dim { t.muted } else { t.text });
        let what = match () {
            _ if !dim => what_of(row),
            _ if m.style == "off" => "no effect while Style is Off",
            _ => "only matters when workspaces slide",
        };
        c.text(lx + 36.0, dy, what, sf, t.faint);
        let val_col = if dim { t.muted } else if is_sel { t.text } else { t.muted };
        let chooser = |c: &mut Canvas, s: &str| {
            c.text(vx, ly, &format!("‹  {s}  ›"), ui(t, t.fs_body, is_sel), val_col);
        };
        // A second line under the value: what the choice means, concretely.
        let meaning = |c: &mut Canvas, s: &str| {
            c.text(vx, dy, s, sf, t.faint);
        };
        let ms = |row: usize| format!("{:.2} s", duration(&m, row).as_secs_f64()).replace('.', ",");
        match row {
            R_STYLE => {
                chooser(c, style_label(&m.style));
                meaning(c, match m.style.as_str() {
                    "off" => "no animations at all: everything happens at once",
                    "calm" => "slower and softer than normal",
                    "brisk" => "quicker and snappier than normal",
                    "playful" => "a little slower, windows overshoot and settle",
                    _ => "luneo's standard",
                });
            }
            R_TEMPO => {
                let (bx, bw) = (vx + 70.0, 260.0);
                c.text(vx, ly, "slower", sf, t.faint);
                c.rect(bx, ly - 1.0, bw, 2.0, t.line_strong);
                let f = ((m.tempo - 0.5) / 1.5) as f32;
                let col = if dim { t.muted } else { t.accent };
                c.rect(bx, ly - 1.0, bw * f, 2.0, col);
                c.rrect(bx + bw * f - 6.0, ly - 6.0, 12.0, 12.0, 6.0, col);
                c.text(bx + bw + 14.0, ly, "faster", sf, t.faint);
                let s = format!("×{:.1}", m.tempo).replace('.', ",");
                c.text(bx + bw + 80.0, ly, &s, nf, t.muted);
                if !dim {
                    meaning(c, &format!("a window opens in {}, a workspace switch takes {}", ms(R_WINDOWS), ms(R_WORKSPACES)));
                }
            }
            R_WINDOWS | R_WORKSPACES => {
                let win = row == R_WINDOWS;
                chooser(c, if win { windows_label(&m.windows) } else { workspaces_label(&m.workspaces) });
                let s = if win {
                    match m.windows.as_str() {
                        "slide" => "windows slide in from the side",
                        "fade" => "windows only fade, they don't move",
                        "off" => "windows appear and close at once",
                        _ => "windows grow from slightly smaller",
                    }
                } else {
                    match m.workspaces.as_str() {
                        "slide" => "the new workspace pushes the old one sideways",
                        "slidevert" => "the new workspace pushes the old one up or down",
                        "fade" => "the old workspace fades into the new one",
                        _ => "the new workspace appears at once",
                    }
                };
                if !dim {
                    meaning(c, s);
                }
                let (pw, ph) = (150.0, row_h - 10.0);
                let px = right - pw;
                preview(c, t, &m, row, progress(app, &m, row), px, ry + 5.0, pw, ph);
                hits.push(px, ry + 5.0, pw, ph, Hit::SetupField(PREVIEW + row));
                c.text(px - 70.0, cy, "▶ play", sf, if is_sel { t.accent } else { t.faint });
            }
            R_FADE => toggle(c, t, vx, ly, m.fade),
            R_BORDER => toggle(c, t, vx, ly, m.border),
            _ => toggle(c, t, vx, ly, wrap(app)),
        }
        ry += row_h;
    }
    // Detail strip.
    let dy = y + h - DETAIL_H;
    c.rect(lx, dy, lw, t.border.max(1.0), t.line);
    let (l1, l2) = match sel {
        R_STYLE => ("Style and Tempo apply to every animation; the rows below choose which kinds run.", "←→ choose a style · the window preview plays it"),
        R_TEMPO => ("Tempo multiplies the style's speed: ×2 is twice as fast, ×0,5 half as fast.", "←→ in steps of 0,1 · Shift+←→ in steps of 0,5"),
        R_WINDOWS => ("Opening and closing windows, e.g. a new terminal or a closed browser.", "←→ choose · Enter or a click on the box plays the preview"),
        R_WORKSPACES => ("Switching workspaces with Super+1…9 or the panel. luneo's default is Off.", "Super+S (scratchpad) uses the same setting."),
        R_FADE => ("Fading of windows, menus, notifications and the panel.", "Space turns it on or off"),
        R_BORDER => ("When focus moves, the border colour blends from the old window to the new one.", "Space turns it on or off"),
        _ => ("On: going from the last workspace to the first slides onwards, as if they were neighbours. Off: it slides back.", "Hyprland option animations:workspace_wraparound · Space turns it on or off"),
    };
    let l1 = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = format!("{l2}  ·  del: back to luneo's default");
    let l2 = fit(c, &l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezier_ends_and_overshoot() {
        assert!((bezier([0.0, 0.0, 1.0, 1.0], 0.5) - 0.5).abs() < 1e-3);
        assert!((bezier([0.23, 1.0, 0.32, 1.0], 1.0) - 1.0).abs() < 1e-3);
        assert!(bezier([0.05, 0.9, 0.1, 1.1], 0.6) > 1.0);
    }

    #[test]
    fn cycles() {
        assert_eq!(cycle(&MOTION_STYLES, "normal", 1), "brisk");
        assert_eq!(cycle(&MOTION_STYLES, "off", -1), "playful");
    }
}
