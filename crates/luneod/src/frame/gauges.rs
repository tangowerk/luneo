//! The frame's gauges: CPU, RAM and GPU, a row
//! of half circles under the clock (mockups/frame-calm). Sampled every few seconds while a frame
//! shows, not while the displays are off or the session is locked. A value moves only when it
//! changed by [`STEP`] points, so an idle desktop draws nothing for them.

use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::Canvas;

use super::{PAD, fitted};
use crate::app::{App, Role};
use crate::panel;
use crate::theme::Theme;

const TICK: Duration = Duration::from_secs(5);
/// While a game runs: rarely, its frames matter more.
const TICK_GAME: Duration = Duration::from_secs(30);
/// The CPU's first value needs two readings.
const FIRST: Duration = Duration::from_secs(1);
/// Points a value moves before the frame shows it.
const STEP: u8 = 3;
/// From here a gauge is red.
const HIGH: u8 = 85;

#[derive(Default)]
pub struct State {
    timer: Option<RegistrationToken>,
    load: crate::status::Load,
    /// Values as shown: CPU, RAM, GPU.
    shown: [Option<u8>; 3],
    ticks: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct One {
    name: &'static str,
    /// None: not known now.
    pct: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct View(Vec<One>);

fn pct(v: f32) -> u8 {
    (v * 100.0).round().clamp(0.0, 100.0) as u8
}

/// What to show for `new` while `old` shows: small moves are left out.
fn hold(old: Option<u8>, new: u8) -> u8 {
    match old {
        Some(o) if o.abs_diff(new) < STEP && (o >= HIGH) == (new >= HIGH) => o,
        _ => new,
    }
}

fn wanted(app: &App) -> bool {
    app.core.config.panel.gauges
        && !app.core.idle.screens_off
        && app.core.lock.state == crate::lock::State::Unlocked
        && app.roles().iter().any(|r| matches!(r, Role::FrameList(_)))
}

/// Starts or stops the sampling; called whenever the frame looks for changes.
pub fn sync(app: &mut App) {
    let on = wanted(app);
    if !on {
        if let Some(t) = app.ui.frame.gauges.timer.take() {
            app.handle().remove(t);
        }
        return;
    }
    if app.ui.frame.gauges.timer.is_some() {
        return;
    }
    let g = &mut app.ui.frame.gauges;
    g.ticks = 0;
    g.load.reset();
    sample(app);
    app.ui.frame.gauges.timer = app
        .handle()
        .insert_source(Timer::from_duration(FIRST), |_, _, app: &mut App| {
            if !wanted(app) {
                app.ui.frame.gauges.timer = None;
                return TimeoutAction::Drop;
            }
            if sample(app) {
                super::touch(app);
            }
            TimeoutAction::ToDuration(if crate::games::in_game(app) { TICK_GAME } else { TICK })
        })
        .ok();
}

/// Reads the values. True: something the frame shows may have moved.
fn sample(app: &mut App) -> bool {
    let g = &mut app.ui.frame.gauges;
    g.ticks = g.ticks.wrapping_add(1);
    let shown = g.shown;
    let had_cpu = g.load.has_baseline();
    g.load.sample();
    if had_cpu {
        g.shown[0] = Some(hold(shown[0], pct(g.load.cpu.value)));
    }
    g.shown[1] = Some(hold(shown[1], pct(g.load.ram.value)));
    g.shown[2] = g.load.gpu.map(|m| hold(shown[2], pct(m.value)));
    g.shown != shown
}

/// The gauges; None: switched off.
pub fn view(app: &App) -> Option<View> {
    if !app.core.config.panel.gauges {
        return None;
    }
    let g = &app.ui.frame.gauges;
    let mut v: Vec<One> = ["CPU", "RAM"].into_iter().zip(g.shown).map(|(name, pct)| One { name, pct }).collect();
    if g.load.gpu.is_some() {
        v.push(One { name: "GPU", pct: g.shown[2] });
    }
    Some(View(v))
}

pub fn height(small: bool) -> f32 {
    if small { 36.0 } else { 42.0 }
}

pub fn paint(c: &mut Canvas, t: &Theme, v: &View, y: f32, w: f32, small: bool) {
    let cell = (w - 2.0 * PAD) / v.0.len().max(1) as f32;
    let (r, ring, fs) = if small { (10.5, 3.0, 10.0) } else { (15.0, 4.0, 11.5) };
    let (vf, nf) = (panel::num(t, fs, false), panel::ui(t, if small { 9.0 } else { 10.0 }, false));
    let base = y + r + ring / 2.0 + 1.0;
    let pi = std::f32::consts::PI;
    for (i, g) in v.0.iter().enumerate() {
        let cx = PAD + cell * (i as f32 + 0.5);
        c.arc(cx, base, r, ring, 0.0, pi, t.line);
        let p = g.pct.unwrap_or(0);
        if p > 0 {
            c.arc(cx, base, r, ring, pi * (1.0 - p as f32 / 100.0), pi, if p >= HIGH { t.warn } else { t.accent });
        }
        let s = g.pct.map_or("–".to_string(), |p| p.to_string());
        let sw = c.measure(&s, vf);
        c.text(cx - sw / 2.0, base - 2.0, &s, vf, if g.pct.is_none() { t.muted } else { t.text });
        let nw = c.measure(g.name, nf).min(cell);
        fitted(c, cx - nw / 2.0, base + if small { 11.0 } else { 13.0 }, g.name, nf, cell, t.muted);
    }
}

/// Introspection.
pub fn state(app: &App) -> serde_json::Value {
    let g = &app.ui.frame.gauges;
    serde_json::json!({ "sampling": g.timer.is_some(), "samples": g.ticks, "shown": g.shown })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_moves_dont_show() {
        assert_eq!(hold(None, 4), 4);
        assert_eq!(hold(Some(4), 6), 4);
        assert_eq!(hold(Some(4), 1), 1);
        // Turning red is never held back.
        assert_eq!(hold(Some(84), 85), 85);
        assert_eq!(hold(Some(86), 84), 84);
    }
}
