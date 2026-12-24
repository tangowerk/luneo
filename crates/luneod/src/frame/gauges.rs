//! The frame's gauges: CPU, RAM, GPU and Claude Code's subscription limits (5 hours, week), a row
//! of half circles under the clock (mockups/frame-calm). Sampled every few seconds while a frame
//! shows, not while the displays are off or the session is locked. A value moves only when it
//! changed by [`STEP`] points, so an idle desktop draws nothing for them.

use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::Canvas;

use super::{FHit, PAD, fitted};
use crate::app::{App, Role};
use crate::panel::{self, Hit, Hits};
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
/// Limits reported longer ago are greyed, and left out altogether after days without Claude Code.
const STALE: i64 = 30 * 60;
const GONE: i64 = 8 * 86400;

#[derive(Default)]
pub struct State {
    timer: Option<RegistrationToken>,
    load: crate::status::Load,
    /// Values as shown: CPU, RAM, GPU.
    shown: [Option<u8>; 3],
    /// luneo's status line command is in Claude Code's settings (looked up once a minute).
    claude_on: bool,
    ticks: u32,
    /// The output whose gauges the pointer is over (the limits show their reset time).
    hover: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct One {
    name: String,
    /// None: not known now.
    pct: Option<u8>,
    dim: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct View {
    load: Vec<One>,
    claude: Vec<One>,
}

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
    if g.ticks.is_multiple_of(12) {
        g.claude_on = crate::agents::claude::statusline_on();
    }
    g.ticks = g.ticks.wrapping_add(1);
    let (shown, claude) = (g.shown, g.load.claude.clone());
    let had_cpu = g.load.has_baseline();
    g.load.sample();
    if had_cpu {
        g.shown[0] = Some(hold(shown[0], pct(g.load.cpu.value)));
    }
    g.shown[1] = Some(hold(shown[1], pct(g.load.ram.value)));
    g.shown[2] = g.load.gpu.map(|m| hold(shown[2], pct(m.value)));
    g.shown != shown || g.load.claude != claude
}

/// The gauges on output `out`; None: switched off.
pub fn view(app: &App, out: &str) -> Option<View> {
    if !app.core.config.panel.gauges {
        return None;
    }
    let g = &app.ui.frame.gauges;
    let mut load: Vec<One> = ["CPU", "RAM"].iter().zip(g.shown).map(|(n, pct)| One { name: n.to_string(), pct, dim: false }).collect();
    if g.load.gpu.is_some() {
        load.push(One { name: "GPU".into(), pct: g.shown[2], dim: false });
    }
    let now = crate::items::unix_now() as i64;
    let hover = g.hover.as_deref() == Some(out);
    let claude = g.load.claude.as_ref().filter(|l| g.claude_on && now - l.updated < GONE).map_or(Vec::new(), |l| limits(l, now, hover));
    Some(View { load, claude })
}

/// Both limit windows, always: one that isn't reported or is past its reset stays empty, so the
/// row doesn't rearrange. `hover`: their reset times instead of the names.
fn limits(l: &luneo_proto::claude::Limits, now: i64, hover: bool) -> Vec<One> {
    let dim = now - l.updated > STALE;
    [("5 h", l.five_hour, false), ("Week", l.seven_day, true)]
        .into_iter()
        .map(|(name, w, day)| {
            let w = w.filter(|w| w.resets_at > now);
            let name = w.filter(|_| hover).map_or(name.to_string(), |w| panel::local_hm(w.resets_at, day));
            One { name, pct: w.map(|w| pct(w.used / 100.0)), dim }
        })
        .collect()
}

pub fn set_hover(app: &mut App, out: &str, on: bool) {
    let h = &mut app.ui.frame.gauges.hover;
    if on == (h.as_deref() == Some(out)) {
        return;
    }
    *h = on.then(|| out.to_string());
    super::touch(app);
}

pub fn height(small: bool) -> f32 {
    if small { 36.0 } else { 42.0 }
}

pub fn paint(c: &mut Canvas, t: &Theme, v: &View, y: f32, w: f32, small: bool, hits: &mut Hits) {
    let n = v.load.len() + v.claude.len();
    let sep = if v.claude.is_empty() { 0.0 } else { 7.0 };
    let cell = (w - 2.0 * PAD - sep) / n.max(1) as f32;
    let (r, ring, fs) = if small { (10.5, 3.0, 10.0) } else { (15.0, 4.0, 11.5) };
    let (vf, nf) = (panel::num(t, fs, false), panel::ui(t, if small { 9.0 } else { 10.0 }, false));
    let base = y + r + ring / 2.0 + 1.0;
    let pi = std::f32::consts::PI;
    for (i, g) in v.load.iter().chain(&v.claude).enumerate() {
        let limit = i >= v.load.len();
        let cx = PAD + cell * (i as f32 + 0.5) + if limit { sep } else { 0.0 };
        if i == v.load.len() {
            c.rect(cx - cell / 2.0 - sep / 2.0, y + 2.0, 1.0, height(small) - 6.0, t.line);
        }
        c.arc(cx, base, r, ring, 0.0, pi, t.line);
        let p = g.pct.unwrap_or(0);
        let col = if g.dim { t.faint } else if p >= HIGH { t.warn } else { t.accent };
        if p > 0 {
            c.arc(cx, base, r, ring, pi * (1.0 - p as f32 / 100.0), pi, col);
        }
        let s = g.pct.map_or("–".to_string(), |p| p.to_string());
        let sw = c.measure(&s, vf);
        c.text(cx - sw / 2.0, base - 2.0, &s, vf, if g.dim || g.pct.is_none() { t.muted } else { t.text });
        // A reset time may be wider than its cell; its neighbour's is short.
        let nw = c.measure(&g.name, nf).min(cell + 12.0);
        let nx = (cx - nw / 2.0).min(w - 4.0 - nw);
        fitted(c, nx, base + if small { 11.0 } else { 13.0 }, &g.name, nf, cell + 12.0, t.muted);
    }
    hits.push(PAD, y, w - 2.0 * PAD, height(small), Hit::Frame(FHit::Gauges));
}

/// Introspection.
pub fn state(app: &App) -> serde_json::Value {
    let g = &app.ui.frame.gauges;
    serde_json::json!({ "sampling": g.timer.is_some(), "samples": g.ticks, "shown": g.shown, "claude": g.claude_on })
}

#[cfg(test)]
mod tests {
    use super::*;
    use luneo_proto::claude::{Limits, Window};

    #[test]
    fn small_moves_dont_show() {
        assert_eq!(hold(None, 4), 4);
        assert_eq!(hold(Some(4), 6), 4);
        assert_eq!(hold(Some(4), 1), 1);
        // Turning red is never held back.
        assert_eq!(hold(Some(84), 85), 85);
        assert_eq!(hold(Some(86), 84), 84);
    }

    #[test]
    fn both_limits_keep_their_place() {
        let w = |used, resets_at| Some(Window { used, resets_at });
        let v = limits(&Limits { five_hour: None, seven_day: w(56.0, 2000), updated: 900 }, 1000, false);
        assert_eq!(v.iter().map(|o| (o.name.as_str(), o.pct, o.dim)).collect::<Vec<_>>(), [("5 h", None, false), ("Week", Some(56), false)]);
        // Past its reset: empty. An old report: grey.
        let v = limits(&Limits { five_hour: w(90.0, 5000), seven_day: w(56.0, 2000), updated: 900 }, 4000, false);
        assert_eq!(v.iter().map(|o| (o.pct, o.dim)).collect::<Vec<_>>(), [(Some(90), true), (None, true)]);
    }
}
