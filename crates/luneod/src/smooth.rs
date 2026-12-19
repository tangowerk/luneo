//! Smoothness (B-197 step 4, mockups/b197-latency): the last hour of luneo-wm's latency counters
//! as a panel mode (key numbers, a curve per minute, the apps that made you wait) and one line
//! on the dashboard that opens it. While the panel is open luneod asks luneo-wm once a second;
//! closed, nothing runs.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use luneo_render::Canvas;
use serde_json::Value as Json;

use crate::app::App;
use crate::hud::Bucket;
use crate::palette::{self, Mode};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

/// A frame at 60 Hz (ms): the dashed line.
const FRAME_60: f32 = 16.7;
/// Height of the dashboard line.
pub const DASH_H: f32 = 40.0;

#[derive(Default)]
pub struct Smooth {
    ticking: bool,
}

/// The panel opened: fresh counters now and every second while it stays open.
pub fn enter(app: &mut App) {
    if !crate::wmc::ask_latency(app) || app.ui.smooth.ticking {
        return;
    }
    app.ui.smooth.ticking = true;
    let r = app.handle().insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, app: &mut App| {
        if !palette::is_open(app) {
            app.ui.smooth.ticking = false;
            return TimeoutAction::Drop;
        }
        crate::wmc::ask_latency(app);
        TimeoutAction::ToDuration(Duration::from_secs(1))
    });
    if r.is_err() {
        app.ui.smooth.ticking = false;
    }
}

/// Fresh counters arrived: repaint where they show.
pub fn update(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    if p.mode == Mode::Smoothness || palette::dashboard(app, p) {
        crate::card::refresh(app);
    }
}

fn json(app: &App, i: usize) -> Json {
    app.core.wm.latency[i].as_ref().and_then(|(_, d)| serde_json::from_str(d).ok()).unwrap_or(Json::Null)
}

/// The hour in numbers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hour {
    pub inputs: u32,
    /// Median of the answers (ms), from the minutes' medians weighted by their inputs.
    pub median: Option<f32>,
    pub worst: Option<f32>,
    pub late: u32,
    pub holds: u32,
    pub bind_max: Option<f32>,
    /// Per minute, oldest first: (median, max) or None without inputs, and whether it had trouble.
    pub minutes: Vec<(Option<(f32, f32)>, bool)>,
    /// App, inputs, avg, worst (ms), hold timeouts.
    pub apps: Vec<(String, u32, f32, f32, u32)>,
    pub frames_now: u32,
}

pub fn hour(mins: &Json, secs: &Json, apps: &Json) -> Hour {
    let b: Vec<Bucket> = crate::hud::buckets(mins);
    let mut h = Hour {
        inputs: b.iter().map(|b| b.n).sum(),
        worst: b.iter().filter(|b| b.n > 0).map(|b| b.max).reduce(f32::max),
        late: b.iter().map(|b| b.late).sum(),
        holds: b.iter().map(|b| b.holds).sum(),
        bind_max: b.iter().filter(|b| b.binds > 0).map(|b| b.bind_max).reduce(f32::max),
        minutes: b.iter().map(|b| ((b.n > 0).then_some((b.p50, b.max)), b.late + b.holds > 0)).collect(),
        ..Default::default()
    };
    let mut meds: Vec<(f32, u32)> = b.iter().filter(|b| b.n > 0).map(|b| (b.p50, b.n)).collect();
    meds.sort_by(|a, b| a.0.total_cmp(&b.0));
    let half = h.inputs.div_ceil(2);
    let mut seen = 0;
    for (m, n) in meds {
        seen += n;
        if seen >= half {
            h.median = Some(m);
            break;
        }
    }
    let s = crate::hud::buckets(secs);
    h.frames_now = s.len().checked_sub(2).and_then(|i| s.get(i)).map_or(0, |b| b.frames);
    let ms = |x: &Json| x.as_f64().unwrap_or(0.0) as f32 / 10.0;
    h.apps = apps["apps"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|a| a.as_array().filter(|a| a.len() >= 5))
                .map(|a| (a[0].as_str().unwrap_or("").to_string(), a[1].as_u64().unwrap_or(0) as u32, ms(&a[2]), ms(&a[3]), a[4].as_u64().unwrap_or(0) as u32))
                .collect()
        })
        .unwrap_or_default();
    h
}

fn ms(x: f32) -> String {
    if x < 10.0 { format!("{x:.1}") } else { format!("{x:.0}") }
}

fn have(app: &App) -> bool {
    app.core.wm.latency[1].is_some()
}

/// The dashboard line: a click opens the mode.
#[allow(clippy::too_many_arguments)]
pub fn paint_line(c: &mut Canvas, t: &Theme, app: &App, x: f32, y: f32, w: f32, hits: &mut Hits) {
    let h = hour(&json(app, 1), &json(app, 0), &json(app, 2));
    let cy = y + DASH_H / 2.0;
    let lf = panel::ui(t, t.fs_label, false);
    let tw = c.text(x + t.pad, cy, &panel::label(t, "Smoothness"), lf, t.muted);
    let bad = h.late + h.holds > 0;
    let d = 8.0;
    let dx = x + t.pad + tw + 10.0;
    c.rrect(dx, cy - d / 2.0, d, d, d / 2.0, if bad { t.warn } else { t.ok });
    let sf = panel::ui(t, t.fs_small, false);
    let text = if !have(app) {
        "needs luneo-wm with latency counters (luneo restart-wm)".to_string()
    } else {
        let med = h.median.map_or("–".into(), |m| format!("{} ms", ms(m)));
        format!("{med} input→frame · {} stale · {} late (1 h)", h.holds, h.late)
    };
    let text = panel::fit(c, &text, sf, w - (dx - x) - 2.0 * t.pad - 20.0);
    c.text(dx + d + 10.0, cy, &text, sf, if bad { t.warn } else { t.text });
    c.text(x + w - t.pad - 10.0, cy, "›", sf, t.faint);
    hits.push(x, y, w, DASH_H, Hit::Smoothness);
}

/// The mode's body.
#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, x: f32, y: f32, w: f32, bh: f32, _hits: &mut Hits) {
    let h = hour(&json(app, 1), &json(app, 0), &json(app, 2));
    let pad = t.pad * 1.5;
    let lf = panel::ui(t, t.fs_label, false);
    let sf = panel::ui(t, t.fs_small, false);
    let right_w = 360.0_f32.min(w * 0.35);
    let lx = x + pad;
    let lw = w - right_w - 3.0 * pad;
    let rx = lx + lw + pad;
    let mut ty = y + pad + 6.0;
    c.text(lx, ty, &panel::label(t, "Smoothness · last hour, all monitors"), lf, t.muted);
    c.text(rx, ty, &panel::label(t, "Who made you wait (1 h)"), lf, t.muted);
    ty += 22.0;
    if !have(app) {
        c.text(lx, ty + 10.0, "This luneo-wm has no latency counters yet: luneo restart-wm (or log in again).", sf, t.faint);
        return;
    }
    // Key numbers.
    let big = luneo_render::Font { family: t.font_ui, size: t.fs_large * 1.4, weight: 400 };
    let kpis: [(String, &str, bool); 5] = [
        (h.median.map_or("–".into(), ms), "input→frame median (ms)", false),
        (h.worst.map_or("–".into(), ms), "worst (ms)", h.worst.is_some_and(|w| w > FRAME_60 * 3.0)),
        (h.holds.to_string(), "stale frames", h.holds > 0),
        (h.late.to_string(), "late frames", h.late > 0),
        (h.bind_max.map_or("–".into(), ms), "slowest bind (ms)", false),
    ];
    let kw = lw / kpis.len() as f32;
    for (i, (v, n, bad)) in kpis.iter().enumerate() {
        let kx = lx + i as f32 * kw;
        // Stale and late: green at 0, the warning colour otherwise.
        let col = if *bad { t.warn } else if i == 2 || i == 3 { t.ok } else { t.accent };
        c.text(kx, ty + big.size * 0.6, v, big, col);
        c.text(kx, ty + big.size * 1.2 + 10.0, n, sf, t.muted);
    }
    ty += big.size * 1.2 + 34.0;
    // The curve: per minute the median (accent) and the worst (faint); ticks mark trouble.
    let ch = (bh - (ty - y) - 90.0).clamp(80.0, 300.0);
    let (cx, cw) = (lx, lw);
    c.rect(cx, ty + ch, cw, 1.0, t.line);
    let peak = h.minutes.iter().filter_map(|m| m.0).fold(FRAME_60 * 1.5, |a, (_, mx)| a.max(mx));
    let ys = |v: f32| ty + ch - (v / peak).min(1.0) * ch;
    let mut dx = cx;
    while dx < cx + cw {
        c.line(dx, ys(FRAME_60), (dx + 3.0).min(cx + cw), ys(FRAME_60), 1.0, t.line_strong);
        dx += 6.0;
    }
    let lw60 = c.measure("16.7 ms", sf);
    c.text(cx + cw - lw60, ys(FRAME_60) - 9.0, "16.7 ms", sf, t.faint);
    let n = h.minutes.len().max(2);
    let step = cw / (n - 1) as f32;
    for (k, pick) in [(1, t.faint), (0, t.accent)] {
        let mut prev: Option<(f32, f32)> = None;
        for (i, (m, _)) in h.minutes.iter().enumerate() {
            let Some(m) = m else {
                prev = None;
                continue;
            };
            let v = if k == 0 { m.0 } else { m.1 };
            let pt = (cx + i as f32 * step, ys(v));
            match prev {
                Some(a) => c.line(a.0, a.1, pt.0, pt.1, if k == 0 { 2.0 } else { 1.0 }, pick),
                None => c.rrect(pt.0 - 1.5, pt.1 - 1.5, 3.0, 3.0, 1.5, pick),
            }
            prev = Some(pt);
        }
    }
    for (i, (_, bad)) in h.minutes.iter().enumerate() {
        if *bad {
            c.rect(cx + i as f32 * step - 1.0, ty + ch + 2.0, 2.0, 8.0, t.warn);
        }
    }
    c.text(cx, ty + ch + 20.0, "60 min ago", sf, t.faint);
    let now_w = c.measure("now", sf);
    c.text(cx + cw - now_w, ty + ch + 20.0, "now", sf, t.faint);
    c.text(cx + cw / 2.0 - 120.0, ty + ch + 20.0, "line: median · faint: worst · red: late or stale", sf, t.faint);
    // Who made you wait.
    let mut ry = y + pad + 6.0 + 22.0 + 8.0;
    if h.apps.is_empty() {
        c.text(rx, ry, "nobody yet", sf, t.faint);
    }
    let bf = panel::ui(t, t.fs_body, false);
    for (app_id, inputs, _avg, worst, holds) in h.apps.iter().take(8) {
        let name = if app_id.is_empty() { "(no app id)" } else { app_id.as_str() };
        let (what, bad) = if *holds > 0 {
            (format!("hold timeout ×{holds}"), true)
        } else {
            (format!("{} ms worst · ×{inputs}", ms(*worst)), *worst > FRAME_60 * 3.0)
        };
        let ww = c.measure(&what, sf);
        let name = panel::fit(c, name, bf, right_w - ww - 16.0);
        c.text(rx, ry, &name, bf, t.text);
        c.text(rx + right_w - ww, ry, &what, sf, if bad { t.warn } else { t.muted });
        c.rect(rx, ry + 14.0, right_w, 1.0, t.line);
        ry += 30.0;
    }
    // Footer facts.
    let fy = y + bh - pad;
    c.rect(x + pad, fy - 22.0, w - 2.0 * pad, 1.0, t.line);
    let s = format!(
        "counted since luneo-wm started, in memory only · now {} frames/s · {} inputs answered in the hour · HUD: Super+Shift+L",
        h.frames_now, h.inputs
    );
    let s = panel::fit(c, &s, sf, w - 2.0 * pad);
    c.text(x + pad, fy - 8.0, &s, sf, t.faint);
}

pub fn hint() -> &'static str {
    "the last hour of what you waited for · Super+Shift+L HUD · esc back"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hour_sums_and_median() {
        let mut b = vec![[0u32; 9]; 57];
        b.push([10, 40, 40, 90, 3600, 0, 0, 2, 5]);
        b.push([30, 60, 60, 300, 3600, 2, 1, 0, 0]);
        b.push([0, 0, 0, 0, 100, 0, 0, 0, 0]);
        let mins = serde_json::json!({ "unit": 60, "b": b });
        let apps = serde_json::json!({ "apps": [["steam", 3, 90, 400, 1]], "last": null });
        let h = hour(&mins, &Json::Null, &apps);
        assert_eq!((h.inputs, h.late, h.holds), (40, 2, 1));
        assert_eq!(h.median, Some(6.0));
        assert_eq!(h.worst, Some(30.0));
        assert_eq!(h.bind_max, Some(0.5));
        assert_eq!(h.minutes.len(), 60);
        assert!(h.minutes[58].1 && !h.minutes[57].1);
        assert_eq!(h.apps[0].0, "steam");
    }
}
