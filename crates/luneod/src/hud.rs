//! Latency HUD (B-197 step 3): a corner overlay on the focused monitor with what the person
//! waits for (luneo-wm's latency counters, luneo_wm_v1 v26). Three styles (`[hud] style`,
//! mockups/b197-latency): A one line, B block with the last 60 s as a curve (default), C a dot
//! and the milliseconds that flash a note on problems. Off by default; Super+Shift+L, the
//! palette (desktop.hud) or an agent turn it on. While it shows it asks luneo-wm once a second;
//! off, nothing runs.

use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Font, Rgba};
use serde_json::Value as Json;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Role, Spec};
use crate::panel::Hits;
use crate::theme::Theme;

/// A frame at 60 Hz (ms): the dashed line of the curve; slower answers count as a problem.
const FRAME_60: f32 = 16.7;
/// Seconds whose problems light the dot (and C's note).
const RECENT: usize = 5;
const MARGIN: i32 = 18;

#[derive(Default)]
pub struct Hud {
    pub on: bool,
    timer: Option<RegistrationToken>,
}

/// One second or minute of the counters (luneo-wm's bucket, times in ms).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bucket {
    pub n: u32,
    pub avg: f32,
    pub p50: f32,
    pub max: f32,
    pub frames: u32,
    pub late: u32,
    pub holds: u32,
    pub binds: u32,
    pub bind_max: f32,
}

/// What the HUD shows, from the counters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    /// Input → frame over the last seconds (ms); None: no input answered lately.
    pub now: Option<f32>,
    /// The last answer (ms, app) when nothing is recent.
    pub last: Option<(f32, String)>,
    /// Per second, the last 60 (avg ms; None without inputs).
    pub curve: Vec<Option<f32>>,
    pub frames: u32,
    pub late: u32,
    pub holds: u32,
    pub hold_app: Option<String>,
    pub bind_max: Option<f32>,
    /// Something went wrong in the last seconds.
    pub bad: bool,
    /// What went wrong (C's note).
    pub note: Option<String>,
}

pub fn buckets(v: &Json) -> Vec<Bucket> {
    let ms = |x: &Json| x.as_f64().unwrap_or(0.0) as f32 / 10.0;
    let u = |x: &Json| x.as_u64().unwrap_or(0) as u32;
    v["b"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|b| b.as_array().filter(|b| b.len() >= 9))
                .map(|b| Bucket {
                    n: u(&b[0]),
                    avg: ms(&b[1]),
                    p50: ms(&b[2]),
                    max: ms(&b[3]),
                    frames: u(&b[4]),
                    late: u(&b[5]),
                    holds: u(&b[6]),
                    binds: u(&b[7]),
                    bind_max: ms(&b[8]),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The view from section 0 (seconds) and 2 (apps, last answer).
pub fn view(secs: &Json, apps: &Json) -> View {
    let b = buckets(secs);
    let mut v = View { curve: b.iter().map(|b| (b.n > 0).then_some(b.avg)).collect(), ..Default::default() };
    let recent = &b[b.len().saturating_sub(RECENT)..];
    let n: u32 = recent.iter().map(|b| b.n).sum();
    if n > 0 {
        v.now = Some(recent.iter().map(|b| b.avg * b.n as f32).sum::<f32>() / n as f32);
    }
    if let Some(l) = apps["last"].as_array().filter(|l| l.len() == 2) {
        v.last = Some((l[0].as_f64().unwrap_or(0.0) as f32 / 10.0, l[1].as_str().unwrap_or("").to_string()));
    }
    // The last whole second (the newest one is still running).
    v.frames = b.len().checked_sub(2).and_then(|i| b.get(i)).map_or(0, |b| b.frames);
    v.late = b.iter().map(|b| b.late).sum();
    v.holds = b.iter().map(|b| b.holds).sum();
    v.bind_max = b.iter().filter(|b| b.binds > 0).map(|b| b.bind_max).reduce(f32::max);
    v.hold_app = apps["apps"]
        .as_array()
        .and_then(|a| a.iter().filter(|a| a[4].as_u64().unwrap_or(0) > 0).max_by_key(|a| a[4].as_u64()))
        .and_then(|a| a[0].as_str())
        .map(str::to_string);
    let late: u32 = recent.iter().map(|b| b.late).sum();
    let holds: u32 = recent.iter().map(|b| b.holds).sum();
    let slow = recent.iter().map(|b| b.max).fold(0.0, f32::max);
    v.bad = late > 0 || holds > 0 || v.now.is_some_and(|n| n > FRAME_60);
    v.note = if holds > 0 {
        Some(format!("stale · {}", v.hold_app.clone().unwrap_or_else(|| "a window".into())))
    } else if late > 0 {
        Some(format!("{late} late frame{}", if late == 1 { "" } else { "s" }))
    } else if slow > FRAME_60 {
        Some(format!("slow answer · {slow:.0} ms"))
    } else {
        None
    };
    v
}

fn style(app: &App) -> char {
    match app.core.config.hud.style.trim().to_ascii_lowercase().as_str() {
        "a" => 'a',
        "c" => 'c',
        _ => 'b',
    }
}

fn font(t: &Theme, size: f32, weight: u16) -> Font {
    Font { family: t.font_ui, size, weight }
}

/// Logical size of the HUD for its style.
fn size(app: &mut App, s: char, v: &View) -> (u32, u32) {
    let t = app.theme;
    match s {
        'a' => {
            let text = line_a(v);
            let w = app.measure(1.0, |_, c| c.measure(&text, font(&t, t.fs_small, 400)));
            ((w + 40.0).ceil() as u32, (t.fs_small * 2.2).ceil() as u32)
        }
        'c' => {
            let text = line_c(v);
            let w = app.measure(1.0, |_, c| c.measure(&text, font(&t, t.fs_small, 400)));
            ((w + 32.0).ceil() as u32, (t.fs_small * 2.0).ceil() as u32)
        }
        // Number row, curve (34 + gaps), four rows, padding.
        _ => (270, (10.0 + t.fs_large * 1.4 + 6.0 + 34.0 + 8.0 + t.fs_small * 1.35 * 4.0 + 12.0).ceil() as u32),
    }
}

fn ms(x: f32) -> String {
    if x < 10.0 { format!("{x:.1}") } else { format!("{x:.0}") }
}

fn now_text(v: &View) -> String {
    match (&v.now, &v.last) {
        (Some(n), _) => ms(*n),
        (None, Some((l, _))) => ms(*l),
        _ => "–".into(),
    }
}

fn line_a(v: &View) -> String {
    let bind = v.bind_max.map_or("–".into(), |b| format!("{} ms", ms(b)));
    format!("input→frame {} ms   late {}   stale {}   bind {bind}", now_text(v), v.late, v.holds)
}

fn line_c(v: &View) -> String {
    match &v.note {
        Some(n) if v.bad => format!("{} ms · {n}", now_text(v)),
        _ => format!("{} ms", now_text(v)),
    }
}

fn spec(app: &App, (w, h): (u32, u32)) -> Spec {
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::BOTTOM | Anchor::RIGHT,
        size: (w, h),
        margin: [0, MARGIN, MARGIN, 0],
        keyboard: KeyboardInteractivity::None,
        input: false,
        namespace: "luneo-hud",
        output: app.output.clone(),
        tiny: false,
    }
}

/// Turns the HUD on or off (None: toggles). Returns whether it shows.
pub fn set(app: &mut App, on: Option<bool>) -> Result<bool, String> {
    let on = on.unwrap_or(!app.hud.on);
    if on == app.hud.on {
        return Ok(on);
    }
    if on {
        if !crate::wmc::ask_latency(app) {
            return Err("this luneo-wm has no latency counters (needs luneo_wm_v1 v26: luneo restart-wm)".into());
        }
        app.hud.on = true;
        let t = app.handle().insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, app: &mut App| {
            if !app.hud.on {
                return TimeoutAction::Drop;
            }
            crate::wmc::ask_latency(app);
            TimeoutAction::ToDuration(Duration::from_secs(1))
        });
        app.hud.timer = t.ok();
    } else {
        app.hud.on = false;
        if let Some(t) = app.hud.timer.take() {
            app.handle().remove(t);
        }
        app.destroy(&Role::Hud);
    }
    Ok(on)
}

/// Fresh counters arrived (the last section of an answer): place and paint.
pub fn update(app: &mut App) {
    if !app.hud.on {
        return;
    }
    let v = current(app);
    let s = style(app);
    let sz = size(app, s, &v);
    let spec = spec(app, sz);
    if app.surface_spec(&Role::Hud) != Some(&spec) {
        app.place(Role::Hud, spec);
    }
    if app.is_mapped(&Role::Hud) {
        draw(app);
    }
}

fn current(app: &App) -> View {
    let get = |i: usize| -> Json {
        app.core.wm.latency[i].as_ref().and_then(|(_, d)| serde_json::from_str(d).ok()).unwrap_or(Json::Null)
    };
    view(&get(0), &get(2))
}

/// Paints the HUD (configure, theme, fresh counters).
pub fn draw(app: &mut App) {
    if !app.hud.on {
        return;
    }
    let v = current(app);
    let s = style(app);
    let t = app.theme;
    app.present(&Role::Hud, move |_, c, w, h| {
        paint(c, &t, s, &v, w, h);
        Hits::default()
    });
}

fn dot(c: &mut Canvas, t: &Theme, x: f32, cy: f32, bad: bool) {
    let d = 8.0;
    c.rrect(x, cy - d / 2.0, d, d, d / 2.0, if bad { t.warn } else { t.ok });
}

fn paint(c: &mut Canvas, t: &Theme, s: char, v: &View, w: f32, h: f32) {
    let bg = Rgba(0, 0, 0, if s == 'c' { 140 } else { 210 });
    let r = t.radius.min(8.0);
    c.rrect(0.0, 0.0, w, h, r, bg);
    if s != 'c' {
        c.border(0.0, 0.0, w, h, r, 1.0, t.line_strong);
    }
    let small = font(t, t.fs_small, 400);
    match s {
        'a' => {
            dot(c, t, 10.0, h / 2.0, v.bad);
            c.text(26.0, h / 2.0, &line_a(v), small, t.text);
        }
        'c' => {
            dot(c, t, 10.0, h / 2.0, v.bad);
            c.text(24.0, h / 2.0, &line_c(v), small, if v.bad { t.warn } else { t.text });
        }
        _ => {
            let pad = 10.0;
            let big = font(t, t.fs_large * 1.4, 400);
            let top = pad + t.fs_large * 0.7;
            let x = pad + c.text(pad, top, &now_text(v), big, t.accent);
            c.text(x + 5.0, top + 3.0, "ms input→frame", small, t.muted);
            dot(c, t, w - pad - 8.0, top, v.bad);
            // The last 60 s: avg per second, the dashed line a 60 Hz frame.
            let (cx, cy, cw, ch) = (pad, top + t.fs_large * 0.7 + 6.0, w - 2.0 * pad, 34.0);
            let peak = v.curve.iter().flatten().fold(FRAME_60 * 1.5, |a, b| a.max(*b));
            let ys = |ms: f32| cy + ch - (ms / peak).min(1.0) * ch;
            let mut x = cx;
            while x < cx + cw {
                c.line(x, ys(FRAME_60), (x + 3.0).min(cx + cw), ys(FRAME_60), 1.0, t.line_strong);
                x += 6.0;
            }
            let step = cw / 59.0;
            let mut prev: Option<(f32, f32)> = None;
            for (i, p) in v.curve.iter().enumerate() {
                let Some(ms) = p else {
                    prev = None;
                    continue;
                };
                let pt = (cx + i as f32 * step, ys(*ms));
                match prev {
                    Some(a) => c.line(a.0, a.1, pt.0, pt.1, 1.5, t.accent),
                    None => c.rrect(pt.0 - 1.0, pt.1 - 1.0, 2.0, 2.0, 1.0, t.accent),
                }
                prev = Some(pt);
            }
            let row_h = t.fs_small * 1.35;
            let mut y = cy + ch + 8.0 + row_h / 2.0;
            let bind = v.bind_max.map_or("–".to_string(), |b| format!("{} ms", ms(b)));
            let stale = match (&v.hold_app, v.holds) {
                (_, 0) => "0".to_string(),
                (Some(a), n) => format!("{n} ({a})"),
                (None, n) => n.to_string(),
            };
            let rows = [
                ("frames", format!("{} /s", v.frames), false),
                ("late frames (60 s)", v.late.to_string(), v.late > 0),
                ("stale frames (60 s)", stale, v.holds > 0),
                ("bind round trip", bind, false),
            ];
            for (k, val, bad) in rows {
                c.text(pad, y, k, small, t.muted);
                let vw = c.measure(&val, small);
                c.text(w - pad - vw, y, &val, small, if bad { t.warn } else { t.text });
                y += row_h;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(last: &[[u32; 9]]) -> Json {
        let mut b = vec![[0u32; 9]; 60 - last.len()];
        b.extend_from_slice(last);
        serde_json::json!({ "unit": 1, "b": b })
    }

    #[test]
    fn view_of_quiet_and_bad_seconds() {
        let apps = serde_json::json!({ "apps": [["steam", 3, 90, 400, 1], ["kitty", 30, 40, 70, 0]], "last": [42, "kitty"] });
        let v = view(&secs(&[[2, 40, 40, 50, 60, 0, 0, 1, 3], [0, 0, 0, 0, 30, 0, 0, 0, 0]]), &apps);
        assert_eq!(v.now, Some(4.0));
        assert_eq!(v.frames, 60);
        assert!(!v.bad);
        assert_eq!(v.bind_max, Some(0.3));
        let v = view(&secs(&[[1, 234, 234, 234, 60, 2, 1, 0, 0], [0, 0, 0, 0, 0, 0, 0, 0, 0]]), &apps);
        assert!(v.bad);
        assert_eq!(v.note.as_deref(), Some("stale · steam"));
        assert_eq!(v.hold_app.as_deref(), Some("steam"));
        let v = view(&secs(&[]), &serde_json::json!({ "apps": [], "last": null }));
        assert_eq!((v.now, v.bad, now_text(&v).as_str()), (None, false, "–"));
    }
}
