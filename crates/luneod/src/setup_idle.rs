//! Setup → Idle (B-059): what happens without input, separately on AC and on battery
//! (screensaver, lock, displays off, suspend, hibernate after suspend), lock before sleep, and
//! the screensaver itself (activity, chaos, density, clock, frame rate, "Show now"). Everything
//! lives in `[idle]` / `[screensaver]` and is written through `config.set` / `config.unset`
//! (journalled).

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::config::{IdleTimes, ScreensaverCfg};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    Enabled,
    /// (battery, step): step 0 saver, 1 lock, 2 screen off, 3 suspend, 4 hibernate.
    Time(bool, usize),
    LockBeforeSleep,
    /// 0 activity, 1 chaos, 2 density.
    Slider(usize),
    Clock,
    /// Frame rate on AC (false) / battery (true).
    Fps(bool),
    ShowNow,
}

const TIME_KEYS: [&str; 5] = ["saver_after_s", "lock_after_s", "screen_off_after_s", "suspend_after_s", "hibernate_after_s"];
const SLIDER_KEYS: [&str; 3] = ["activity", "chaos", "density"];

/// The time choices for ←→, in minutes; after the last comes "never", then the first again.
/// Any other time can be typed (`90`, `2h`, `1.5h`).
const MINUTES: [u32; 43] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 15, 20, 25, 30, 40, 45, 50, 60, 90, 120, 150, 180, 240, 300, 360, 420, 480,
    540, 600, 660, 720, 840, 960, 1080, 1200, 1320, 1440, 1800, 2160, 2880, 4320, 10080,
];

/// One step on from `cur` seconds (0 = never): through [`MINUTES`] and never, wrapping around.
/// A typed time between two choices goes to the neighbour in that direction.
fn time_step(cur: u32, d: i64) -> u32 {
    let mut list: Vec<u32> = MINUTES.iter().map(|m| m * 60).collect();
    list.push(0);
    let n = list.len() as i64;
    let i = match list.iter().position(|x| *x == cur) {
        Some(i) => i as i64 + d,
        None => {
            let above = list.iter().position(|x| *x > cur && *x != 0).unwrap_or(n as usize - 1) as i64;
            if d > 0 { above } else { above - 1 }
        }
    };
    list[i.rem_euclid(n) as usize]
}

/// A typed time: minutes (`90`), hours (`2h`, `1.5h`, `1,5h`), `0`/`never`. Seconds.
fn parse_time(s: &str) -> Option<u32> {
    let s = s.trim().to_lowercase().replace(',', ".");
    if s == "never" || s == "0" {
        return Some(0);
    }
    let (num, mult) = match s.strip_suffix('h') {
        Some(n) => (n.trim().to_string(), 3600.0),
        None => (s.trim_end_matches("min").trim_end_matches('m').trim().to_string(), 60.0),
    };
    let v: f64 = num.parse().ok()?;
    let secs = (v * mult).round();
    (secs >= 60.0 && secs <= 7.0 * 86400.0).then_some(secs as u32)
}
const FPS: [u8; 6] = [10, 15, 20, 30, 45, 60];

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// A time being typed on the selected row.
    typed: Option<String>,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.typed = None;
    }
}

fn rows(_: &App) -> Vec<Row> {
    let mut r = vec![Row::Enabled];
    for b in [false, true] {
        r.extend((0..5).map(|i| Row::Time(b, i)));
    }
    r.push(Row::LockBeforeSleep);
    r.extend([Row::ShowNow, Row::Slider(0), Row::Slider(1), Row::Slider(2), Row::Clock, Row::Fps(false), Row::Fps(true)]);
    r
}

/// A row's label and short description, as `paint` draws them.
fn texts(r: Row) -> (&'static str, &'static str) {
    match r {
        Row::Enabled => ("Act when I'm away", "the steps below, after their times"),
        Row::Time(_, k) => (
            ["Screensaver after", "Lock after", "Displays off after", "Suspend after", "Hibernate after"][k],
            if k == 4 { "time in suspend before it goes to disk" } else { "without keyboard or mouse input" },
        ),
        Row::LockBeforeSleep => ("Lock before sleep", "menu, lid and system suspend too"),
        Row::ShowNow => ("Show now", "with these settings"),
        Row::Slider(k) => [
            ("Activity", "how often neurons fire"),
            ("Chaos", "drift, weather and new connections"),
            ("Density", "how many neurons"),
        ][k],
        Row::Clock => ("Clock", "time and date in a corner"),
        Row::Fps(b) => (if b { "Frame rate on battery" } else { "Frame rate on AC" }, "smoother costs more power"),
    }
}

/// Setup search (KC 2026-12-11): each row's label and short description as painted, with its
/// index in `rows`.
pub fn search(app: &App) -> Vec<crate::setup::SearchRow> {
    rows(app)
        .into_iter()
        .enumerate()
        .map(|(row, r)| {
            let (label, what) = texts(r);
            // The AC/battery split is only in the page's headings: name it in the hit.
            let label = match r {
                Row::Time(b, _) => format!("{label} ({})", if b { "on battery" } else { "on AC" }),
                Row::Slider(_) | Row::Clock => format!("Screensaver: {}", label.to_lowercase()),
                _ => label.to_string(),
            };
            crate::setup::SearchRow { row, label, what: what.into() }
        })
        .collect()
}

/// Selects row `i` (a search hit on this page was opened).
pub fn select(app: &mut App, i: usize) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.idle;
    p.reset_view();
    p.sel = i.min(n.saturating_sub(1));
}

fn times(app: &App, battery: bool) -> &IdleTimes {
    if battery { &app.core.config.idle.battery } else { &app.core.config.idle.ac }
}

fn time_val(t: &IdleTimes, i: usize) -> u32 {
    [t.saver_after_s, t.lock_after_s, t.screen_off_after_s, t.suspend_after_s, t.hibernate_after_s][i]
}

fn default_time(battery: bool, i: usize) -> u32 {
    time_val(if battery { &IdleTimes::BATTERY } else { &IdleTimes::AC }, i)
}

/// Write `v` into the file (else remove the key: luneo's default). Only called for the row the
/// user changed. The battery hibernate delay is always written: a value the user picked is their
/// answer, and luneo stops asking (C-05, `sleepask`); AC has no question, its default stays unset.
fn keep(battery: bool, k: usize, v: u32) -> bool {
    (k == 4 && battery) || v != default_time(battery, k)
}

fn slider_val(c: &ScreensaverCfg, i: usize) -> u8 {
    [c.activity, c.chaos, c.density][i]
}

fn fps_val(c: &ScreensaverCfg, battery: bool) -> u8 {
    if battery { c.fps_battery } else { c.fps }
}

fn changed(app: &App, r: Row) -> bool {
    let (i, s) = (&app.core.config.idle, &app.core.config.screensaver);
    let (di, ds) = (crate::config::IdleCfg::default(), ScreensaverCfg::default());
    match r {
        Row::Enabled => i.enabled != di.enabled,
        Row::Time(b, k) => time_val(times(app, b), k) != default_time(b, k),
        Row::LockBeforeSleep => i.lock_before_sleep != di.lock_before_sleep,
        Row::Slider(k) => slider_val(s, k) != slider_val(&ds, k),
        Row::Clock => s.clock != ds.clock,
        Row::Fps(b) => fps_val(s, b) != fps_val(&ds, b),
        Row::ShowNow => false,
    }
}

/// Navigation counts: (settings changed, settings).
pub fn counts(app: &App) -> (usize, usize) {
    let r: Vec<Row> = rows(app).into_iter().filter(|r| *r != Row::ShowNow).collect();
    (r.iter().filter(|x| changed(app, **x)).count(), r.len())
}

fn key_of(r: Row) -> Option<String> {
    Some(match r {
        Row::Enabled => "idle.enabled".into(),
        Row::Time(b, k) => format!("idle.{}.{}", if b { "battery" } else { "ac" }, TIME_KEYS[k]),
        Row::LockBeforeSleep => "idle.lock_before_sleep".into(),
        Row::Slider(k) => format!("screensaver.{}", SLIDER_KEYS[k]),
        Row::Clock => "screensaver.clock".into(),
        Row::Fps(b) => format!("screensaver.{}", if b { "fps_battery" } else { "fps" }),
        Row::ShowNow => return None,
    })
}

fn set(app: &mut App, key: &str, value: Option<Json>) {
    let call = match value {
        Some(v) => luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": v }) },
        None => luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": key }) },
    };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        note(app, &e.message, true);
    }
}

fn step<T: PartialEq + Copy + Ord>(list: &[T], cur: T, d: i64) -> T {
    // The nearest choice at or above the current value, then one step on (no wrap-around).
    let i = list.iter().position(|x| *x >= cur).unwrap_or(list.len() - 1) as i64;
    let i = if list.get(i as usize) == Some(&cur) || d < 0 { i + d } else { i };
    list[i.clamp(0, list.len() as i64 - 1) as usize]
}

fn change(app: &mut App, r: Row, d: i64) {
    let Some(key) = key_of(r) else {
        // Show now: the card goes first (the screensaver ends at the first input).
        crate::card::close_then(app, luneo_proto::Call { name: "screensaver.show".into(), params: json!({}) });
        return;
    };
    let v = match r {
        Row::Enabled => {
            let v = !app.core.config.idle.enabled;
            (v != crate::config::IdleCfg::default().enabled).then_some(json!(v))
        }
        Row::LockBeforeSleep => {
            let v = !app.core.config.idle.lock_before_sleep;
            (v != crate::config::IdleCfg::default().lock_before_sleep).then_some(json!(v))
        }
        Row::Clock => {
            let v = !app.core.config.screensaver.clock;
            (v != ScreensaverCfg::default().clock).then_some(json!(v))
        }
        Row::Time(b, k) => {
            let v = time_step(time_val(times(app, b), k), d);
            keep(b, k, v).then_some(json!(v))
        }
        Row::Slider(k) => {
            let cur = slider_val(&app.core.config.screensaver, k) as i64;
            let v = (cur + 5 * d).clamp(0, 100) as u8;
            (v != slider_val(&ScreensaverCfg::default(), k)).then_some(json!(v))
        }
        Row::Fps(b) => {
            let v = step(&FPS, fps_val(&app.core.config.screensaver, b), d);
            (v != fps_val(&ScreensaverCfg::default(), b)).then_some(json!(v))
        }
        Row::ShowNow => None,
    };
    set(app, &key, v);
}

fn reset(app: &mut App, r: Row) {
    if !changed(app, r) {
        note(app, "already luneo's default", false);
        return;
    }
    if let Some(k) = key_of(r) {
        set(app, &k, None);
        note(app, "back to luneo's default", false);
    }
}

fn is_toggle(r: Row) -> bool {
    matches!(r, Row::Enabled | Row::LockBeforeSleep | Row::Clock | Row::ShowNow)
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.idle.sel.min(n - 1);
    let r = list[sel];
    if let Row::Time(b, i) = r {
        let text = k.text.as_deref().filter(|t| t.chars().all(|c| c.is_ascii_digit() || matches!(c, 'h' | 'H' | '.' | ',')));
        let typing = app.ui.setup.idle.typed.is_some();
        match k.sym {
            _ if text.is_some_and(|t| !t.is_empty()) && (typing || text.is_some_and(|t| t.starts_with(|c: char| c.is_ascii_digit()))) => {
                let t = text.unwrap_or_default();
                let buf = app.ui.setup.idle.typed.get_or_insert_with(String::new);
                if buf.len() < 8 {
                    buf.push_str(t);
                }
                return true;
            }
            Keysym::BackSpace if typing => {
                let buf = app.ui.setup.idle.typed.as_mut().expect("typed");
                buf.pop();
                if buf.is_empty() {
                    app.ui.setup.idle.typed = None;
                }
                return true;
            }
            Keysym::Escape if typing => {
                app.ui.setup.idle.typed = None;
                return true;
            }
            Keysym::Return | Keysym::KP_Enter if typing => {
                let buf = app.ui.setup.idle.typed.take().unwrap_or_default();
                match parse_time(&buf) {
                    Some(v) => {
                        let key = key_of(r).expect("time key");
                        set(app, &key, keep(b, i, v).then_some(json!(v)));
                    }
                    None => note(app, "type minutes (90) or hours (2h, 1.5h), at least 1 min", true),
                }
                return true;
            }
            _ => app.ui.setup.idle.typed = None,
        }
    }
    match k.sym {
        Keysym::Down => app.ui.setup.idle.sel = (sel + 1).min(n - 1),
        Keysym::Up => app.ui.setup.idle.sel = sel.saturating_sub(1),
        Keysym::Right if !is_toggle(r) => change(app, r, 1),
        Keysym::space | Keysym::Return | Keysym::KP_Enter => change(app, r, 1),
        Keysym::Delete => reset(app, r),
        _ => return false,
    }
    true
}

/// ← on the page: a step back on choosers; false (to the navigation) on toggles.
pub fn left(app: &mut App) -> bool {
    app.ui.setup.idle.typed = None;
    let Some(&r) = rows(app).get(app.ui.setup.idle.sel) else { return false };
    if is_toggle(r) {
        return false;
    }
    change(app, r, -1);
    true
}

/// Click targets per row: 0 ‹, 1 ›, 2… slider values 0, 5 … 100.
const FIELD: usize = 32;

pub fn click(app: &mut App, hit: &Hit) {
    if let Hit::SetupField(f) = *hit {
        let (r, code) = (f / FIELD, f % FIELD);
        app.ui.setup.idle.sel = r;
        app.ui.setup.idle.typed = None;
        let Some(&row) = rows(app).get(r) else { return };
        match (row, code) {
            (_, 0) => change(app, row, -1),
            (_, 1) => change(app, row, 1),
            (Row::Slider(k), n) => {
                let v = ((n - 2) * 5).min(100) as u8;
                set(app, &format!("screensaver.{}", SLIDER_KEYS[k]), (v != slider_val(&ScreensaverCfg::default(), k)).then_some(json!(v)));
            }
            _ => {}
        }
        return;
    }
    if let Hit::SetupRow(r) = *hit {
        app.ui.setup.idle.typed = None;
        let again = app.ui.setup.idle.sel == r;
        app.ui.setup.idle.sel = r;
        if again && let Some(&row) = rows(app).get(r) {
            change(app, row, 1);
        }
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.idle;
    p.sel = (p.sel as i64 + delta).clamp(0, n as i64 - 1) as usize;
}

pub fn hint(app: &App) -> &'static str {
    match rows(app).get(app.ui.setup.idle.sel) {
        Some(Row::ShowNow) => "enter show it (any input ends it) · tab sections",
        Some(r) if is_toggle(*r) => "space on/off · del default · tab sections",
        Some(Row::Time(..)) if app.ui.setup.idle.typed.is_some() => "enter apply · backspace · esc cancel",
        Some(Row::Time(..)) => "←→ change · type 90 or 2h + enter · del default · tab sections",
        _ => "←→ change · del default · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    json!({ "selected": rows(app).get(app.ui.setup.idle.sel).map(|r| format!("{r:?}")) })
}

/// `which`: "" the first row, "-saver" the screensaver rows.
pub fn snapshot_state(app: &mut App, which: &str) {
    let list = rows(app);
    app.ui.setup.idle.sel = match which {
        "-saver" => list.iter().position(|r| *r == Row::Fps(true)).unwrap_or(0),
        _ => list.iter().position(|r| *r == Row::Time(false, 1)).unwrap_or(0),
    };
}

// ---------------------------------------------------------------------------------------------
// Paint

pub(crate) fn toggle(c: &mut Canvas, t: &Theme, x: f32, cy: f32, on: bool) {
    let (tw, th) = (34.0, 16.0);
    c.border(x, cy - th / 2.0, tw, th, t.radius.min(8.0), 1.0, if on { t.accent } else { t.line_strong });
    let kx = if on { x + tw - 13.0 } else { x + 3.0 };
    c.rrect(kx, cy - 5.0, 10.0, 10.0, t.radius.min(5.0), if on { t.accent } else { t.muted });
}

/// `90 s`, `5 min`, `1 h 30 min`, `never`.
pub fn dur(s: u32) -> String {
    match s {
        0 => "never".into(),
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s if s % 3600 == 0 => format!("{} h", s / 3600),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// What a step means in the chain as set (e.g. a lock before the screensaver).
fn time_meaning(t: &IdleTimes, k: usize) -> String {
    let v = time_val(t, k);
    let at = |i: usize| time_val(t, i);
    let before = |i: usize| at(i) > 0 && at(i) <= v;
    match k {
        0 if v == 0 => "no screensaver".into(),
        0 if before(2) => "the displays go off first: it never shows".into(),
        0 if before(1) => "shows, then the screen locks under it".into(),
        0 => "over the desktop; any input ends it".into(),
        1 if v == 0 => "the screen never locks by itself".into(),
        1 if at(0) > 0 && at(0) <= v => "the screensaver goes on on the lock screen".into(),
        1 => "the lock screen; the screensaver follows on it".into(),
        2 if v == 0 => "the displays stay on".into(),
        2 => "a key or the mouse turns them on again".into(),
        3 if v == 0 => "never sleeps by itself".into(),
        3 => "downloads and builds that ask the system to stay awake hold it".into(),
        _ if at(3) == 0 => "needs suspend above".into(),
        _ if v == 0 => "stays in suspend".into(),
        _ => format!("{} in suspend, then to disk (no power used)", dur(v)),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.idle;
    let list = rows(app);
    let sel = p.sel.min(list.len() - 1);
    let (ic, sc) = (&app.core.config.idle, &app.core.config.screensaver);
    let on_battery = crate::power::on_battery(app);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let vx = crate::setup::value_x(lx, lw);
    let row_h = ROW_H + 24.0;
    let head_of = |r: &Row| match r {
        Row::Time(false, 0) => Some(if on_battery { "On AC" } else { "On AC · now" }),
        Row::Time(true, 0) => Some(if on_battery { "On battery · now" } else { "On battery" }),
        Row::LockBeforeSleep => Some("Sleep"),
        Row::ShowNow => Some("Screensaver · Synapse in the theme's colours"),
        _ => None,
    };
    let bottom = y + h - DETAIL_H;
    let mut sel_end = y + 6.0;
    for r in list.iter().take(sel + 1) {
        sel_end += if head_of(r).is_some() { SUB_H } else { 0.0 } + row_h;
    }
    let mut ry = y + 6.0 - (sel_end - bottom).max(0.0);
    for (i, r) in list.iter().enumerate() {
        if let Some(head) = head_of(r) {
            if ry + SUB_H + row_h > bottom {
                break;
            }
            if ry >= y {
                c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, head), lf, t.faint);
            }
            ry += SUB_H;
        }
        if ry + row_h > bottom {
            break;
        }
        if ry < y {
            ry += row_h;
            continue;
        }
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 10.0, cy + 12.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(i));
        if changed(app, *r) {
            c.rrect(lx + 20.0, ly - 3.0, 6.0, 6.0, 3.0, t.accent);
        }
        let label_f = ui(t, t.fs_body, is_sel);
        let off = !ic.enabled && !matches!(r, Row::Enabled | Row::ShowNow | Row::Slider(_) | Row::Clock | Row::Fps(_));
        let label = |c: &mut Canvas, s: &str| c.text(lx + 36.0, ly, s, label_f, if off { t.muted } else { t.text });
        // ‹ value ›: the arrows are click targets (Hit::SetupField(row * FIELD + 0 / 1)).
        let mut chooser = |c: &mut Canvas, s: &str| {
            let f = ui(t, t.fs_body, is_sel);
            let w = c.text(vx, ly, &format!("‹  {s}  ›"), f, if is_sel { t.text } else { t.muted });
            let aw = 28.0;
            hits.push(vx - 10.0, ry, aw, row_h, Hit::SetupField(i * FIELD));
            hits.push(vx + w - aw + 10.0, ry, aw, row_h, Hit::SetupField(i * FIELD + 1));
        };
        let what = |c: &mut Canvas, s: &str| {
            let s = fit(c, s, sf, vx - lx - 50.0);
            c.text(lx + 36.0, dy, &s, sf, t.faint);
        };
        let meaning = |c: &mut Canvas, s: &str| {
            let s = fit(c, s, sf, lx + lw - vx - 20.0);
            c.text(vx, dy, &s, sf, t.faint);
        };
        match *r {
            Row::Enabled => {
                label(c, "Act when I'm away");
                what(c, "the steps below, after their times");
                toggle(c, t, vx, ly, ic.enabled);
            }
            Row::Time(b, k) => {
                let tm = times(app, b);
                label(c, ["Screensaver after", "Lock after", "Displays off after", "Suspend after", "Hibernate after"][k]);
                what(c, if k == 4 { "time in suspend before it goes to disk" } else { "without keyboard or mouse input" });
                match (&p.typed, is_sel) {
                    (Some(tx), true) => {
                        let hint = match parse_time(tx) {
                            Some(v) => format!("{tx}▏  = {}", dur(v)),
                            None => format!("{tx}▏"),
                        };
                        c.text(vx, ly, &hint, ui(t, t.fs_body, true), t.accent);
                    }
                    _ => chooser(c, &dur(time_val(tm, k))),
                }
                if k == 4 && b && time_val(tm, k) > 0 && !crate::sleepask::decided(app) {
                    meaning(c, if crate::sleepask::helper().is_file() {
                        "plain suspend until you answer luneo's question (or pick a time here)"
                    } else {
                        "plain suspend until you pick a time here"
                    });
                } else {
                    meaning(c, &time_meaning(tm, k));
                }
            }
            Row::LockBeforeSleep => {
                label(c, "Lock before sleep");
                what(c, "menu, lid and system suspend too");
                toggle(c, t, vx, ly, ic.lock_before_sleep);
            }
            Row::ShowNow => {
                c.text(lx + 36.0, ly, "Show now", label_f, t.text);
                what(c, "with these settings");
                c.text(vx, ly, "enter", ui(t, t.fs_body, is_sel), if is_sel { t.text } else { t.muted });
                meaning(c, "any key or mouse movement ends it");
            }
            Row::Slider(k) => {
                let v = slider_val(sc, k);
                let (l, w) = [
                    ("Activity", "how often neurons fire"),
                    ("Chaos", "drift, weather and new connections"),
                    ("Density", "how many neurons"),
                ][k];
                c.text(lx + 36.0, ly, l, label_f, t.text);
                what(c, w);
                chooser(c, &format!("{v} %"));
                // A small bar for the value.
                let bw = 160.0;
                c.rrect(vx, dy - 2.0, bw, 4.0, 2.0, t.line);
                c.rrect(vx, dy - 2.0, bw * v as f32 / 100.0, 4.0, 2.0, t.accent);
                c.rrect(vx + bw * v as f32 / 100.0 - 4.0, dy - 4.0, 8.0, 8.0, 4.0, t.accent);
                // Click on the bar: the value under the pointer (steps of 5).
                let seg = bw / 20.0;
                for n in 0..=20 {
                    hits.push(vx + n as f32 * seg - seg / 2.0, dy - 8.0, seg, 16.0, Hit::SetupField(i * FIELD + 2 + n));
                }
            }
            Row::Clock => {
                c.text(lx + 36.0, ly, "Clock", label_f, t.text);
                what(c, "time and date in a corner");
                toggle(c, t, vx, ly, sc.clock);
            }
            Row::Fps(b) => {
                c.text(lx + 36.0, ly, if b { "Frame rate on battery" } else { "Frame rate on AC" }, label_f, t.text);
                what(c, "smoother costs more power");
                chooser(c, &format!("{} fps", fps_val(sc, b)));
                meaning(c, "with the displays off nothing is drawn");
            }
        }
        ry += row_h;
    }
    // Detail strip.
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let (l1, l2) = match list.get(sel) {
        Some(Row::Time(_, 4)) => (
            if crate::lock::hibernate_ready() {
                "Suspend, then hibernate after this time. Needs swap at least as large as the memory and resume= set."
            } else {
                "Needs the sleep-delay helper: run scripts/install-sleep-helper.sh as root (see luneo doctor)."
            },
            "←→ choose · type 90 or 2h + enter · del: luneo's default",
        ),
        Some(Row::Time(..)) => (
            "Video players and calls that keep the screen awake hold all of this; the \"Stay awake\" switch in the menu too.",
            "←→ choose · type 90 or 2h + enter · del: luneo's default",
        ),
        Some(Row::Enabled) => ("Off: luneo does nothing when you're away (another tool such as hypridle may take over).", "space on/off · del: luneo's default"),
        Some(Row::LockBeforeSleep) => ("The lock screen is up before the system sleeps, so it shows first when you come back.", "space on/off · del: luneo's default"),
        _ => (
            "The screensaver runs over the desktop and on the lock screen; with the displays off it draws nothing.",
            "←→ change · space on/off · del: luneo's default",
        ),
    };
    let l1 = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_wrap_and_never_sticks() {
        assert_eq!(time_step(60, -1), 0);
        assert_eq!(time_step(0, 1), 60);
        assert_eq!(time_step(0, -1), 10080 * 60);
        assert_eq!(time_step(10080 * 60, 1), 0);
        assert_eq!(time_step(300, 1), 360);
        // A typed time between choices: to the neighbour in that direction.
        assert_eq!(time_step(70 * 60, 1), 90 * 60);
        assert_eq!(time_step(70 * 60, -1), 60 * 60);
        // Every choice moves on.
        let mut v = 60;
        for _ in 0..MINUTES.len() + 1 {
            let n = time_step(v, 1);
            assert_ne!(n, v);
            v = n;
        }
        assert_eq!(v, 60);
    }

    #[test]
    fn hibernate_kept_only_on_battery() {
        assert!(keep(true, 4, 7200)); // battery default, still written: the user's answer
        assert!(!keep(false, 4, 0)); // AC default: removed, decides nothing
        assert!(keep(false, 4, 3600));
        assert!(!keep(true, 3, default_time(true, 3)));
    }

    #[test]
    fn typed_times() {
        assert_eq!(parse_time("90"), Some(5400));
        assert_eq!(parse_time("2h"), Some(7200));
        assert_eq!(parse_time("1,5h"), Some(5400));
        assert_eq!(parse_time("0"), Some(0));
        assert_eq!(parse_time("0.5"), None);
        assert_eq!(parse_time("h"), None);
        assert_eq!(dur(5400), "1 h 30 min");
    }
}
