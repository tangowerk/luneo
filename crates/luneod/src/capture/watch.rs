//! Agent video tools (M8g; MCP has no streams): `screen_wait` blocks until a window, region or
//! monitor changes, `screen_contact_sheet` shows N frames over a time span as one timestamped
//! grid image, `screen_record` records into a file (luneo-rec) under the same grant.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::agent::{self, Map, Reply, Src};
use super::wl::{self, Shot, Source};
use super::{Area, Win};
use crate::app::App;

pub const WAIT: &str = "screen_wait";
pub const SHEET: &str = "screen_contact_sheet";
pub const RECORD: &str = "screen_record";

/// Longest wait / sheet span.
const MAX_SECS: f64 = 120.0;
/// A pixel counts as changed above this difference in any channel.
const PIXEL_DIFF: u8 = 24;

pub fn is_tool(name: &str) -> bool {
    matches!(name, WAIT | SHEET | RECORD)
}

fn target_schema() -> Json {
    json!({
        "target": { "type": "string", "enum": ["monitor", "window", "region"] },
        "output": { "type": "string" },
        "window": { "type": "string" },
        "x": { "type": "number" }, "y": { "type": "number" }, "w": { "type": "number" }, "h": { "type": "number" }
    })
}

pub fn tools() -> Vec<Json> {
    let with = |extra: Json| {
        let mut p = target_schema();
        if let (Some(p), Some(e)) = (p.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        p
    };
    vec![
        json!({
            "name": WAIT,
            "description": "Wait until something on screen changes, then look at it: target \"monitor\" (default: the focused one, or `output`), \"window\" (`window` address) or \"region\" (x, y, w, h in global layout coordinates). Returns as soon as at least `threshold` (share of pixels, default 0.005) differs from the moment of the call, or after `timeout` seconds (default 30, at most 120), with a screenshot (image id like screen_capture).",
            "inputSchema": { "type": "object", "properties": with(json!({
                "timeout": { "type": "number" }, "threshold": { "type": "number" }
            })) }
        }),
        json!({
            "name": SHEET,
            "description": "Watch the screen for a while: `frames` screenshots (2–16, default 9) spread over `seconds` (default 10, at most 120) of a monitor, window or region (same targets as screen_wait), returned as one grid image with the time of each frame (long edge ≤ 1568 px). For seeing motion, animations, progress; not for clicking (use screen_capture for coordinates).",
            "inputSchema": { "type": "object", "properties": with(json!({
                "frames": { "type": "integer" }, "seconds": { "type": "number" }
            })) }
        }),
        json!({
            "name": RECORD,
            "description": "Record the screen into an MP4 file (H.264, ~60 fps when the screen changes): action \"start\" (default) with a target like screen_wait and optional `max_seconds` (at most 300, default 300) and `audio` (desktop sound, default false); action \"stop\" ends this connection's recording and returns the file path. The user sees a recording pill and can stop it any time.",
            "inputSchema": { "type": "object", "properties": with(json!({
                "action": { "type": "string", "enum": ["start", "stop"] },
                "max_seconds": { "type": "number" },
                "audio": { "type": "boolean" }
            })) }
        }),
    ]
}

#[derive(Deserialize, Default)]
struct Args {
    target: Option<String>,
    output: Option<String>,
    window: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
    w: Option<f64>,
    h: Option<f64>,
    timeout: Option<f64>,
    threshold: Option<f64>,
    frames: Option<u32>,
    seconds: Option<f64>,
    action: Option<String>,
    max_seconds: Option<f64>,
    audio: Option<bool>,
}

/// A resolved target: how to grab it, how to describe it, where its pixels are.
struct Tgt {
    src: Source,
    crop: Option<(u32, u32, u32, u32)>,
    what: String,
    map: Map,
    area: Area,
}

fn resolve(app: &App, a: &Args) -> Result<Tgt, String> {
    let target = a.target.clone().unwrap_or_else(|| {
        if a.window.is_some() {
            "window".into()
        } else if a.x.is_some() {
            "region".into()
        } else {
            "monitor".into()
        }
    });
    let outs = super::outputs(app);
    match target.as_str() {
        "monitor" => {
            let name = a.output.clone().or_else(|| super::focused_output(app));
            let o = name.and_then(|n| outs.iter().find(|o| o.name == n).cloned()).ok_or("no such output")?;
            Ok(Tgt {
                src: Source::Output(o.name.clone()),
                crop: None,
                what: format!("monitor {} at {},{} ({}x{} logical, scale {})", o.name, o.x, o.y, o.w, o.h, o.scale),
                map: Map { src: Src::Output(o.name.clone()), off: (0.0, 0.0), scale: o.scale },
                area: Area::Output(o.name),
            })
        }
        "window" => {
            let addr = a.window.clone().ok_or("window: address missing")?;
            let cl = app.core.hypr.as_ref().map(|h| h.clients().unwrap_or_default()).unwrap_or_default();
            let c = cl.into_iter().find(|c| c.address == addr).ok_or_else(|| format!("no window {addr}"))?;
            let win = Win {
                stable: c.stable_id.clone(),
                address: c.address.clone(),
                class: c.class.clone(),
                title: c.title.clone(),
                x: c.at.0 as f64,
                y: c.at.1 as f64,
                w: c.size.0 as f64,
                h: c.size.1 as f64,
            };
            Ok(Tgt {
                src: Source::Window(c.stable_id),
                crop: None,
                what: format!("window {} ({}, {:?}) at {},{} size {}x{}", c.address, c.class, c.title, c.at.0, c.at.1, c.size.0, c.size.1),
                map: Map { src: Src::Window(c.address), off: (0.0, 0.0), scale: -(c.size.0 as f64) },
                area: Area::Window(win),
            })
        }
        "region" => {
            let (x, y, w, h) = (a.x.ok_or("region: x missing")?, a.y.ok_or("region: y missing")?, a.w.ok_or("region: w missing")?, a.h.ok_or("region: h missing")?);
            let o = outs.iter().find(|o| o.contains(x, y)).cloned().ok_or("region: the point x, y is on no monitor")?;
            let r = super::phys_rect(&o, x - o.x, y - o.y, x - o.x + w, y - o.y + h);
            if r.2 < 2 || r.3 < 2 {
                return Err("region: empty".into());
            }
            Ok(Tgt {
                src: Source::Output(o.name.clone()),
                crop: Some(r),
                what: format!("region {x},{y} {w}x{h} of monitor {} (scale {})", o.name, o.scale),
                map: Map { src: Src::Output(o.name.clone()), off: (r.0 as f64, r.1 as f64), scale: o.scale },
                area: Area::Region(o.name, r),
            })
        }
        t => Err(format!("unknown target {t:?}")),
    }
}

/// Runs a video tool for MCP connection `client`.
pub fn call(app: &mut App, client: u64, tool: &str, args: Json, reply: Reply) {
    let a: Args = match serde_json::from_value(if args.is_null() { json!({}) } else { args }) {
        Ok(a) => a,
        Err(e) => return reply(app, Err(e.to_string())),
    };
    if tool == RECORD && a.action.as_deref() == Some("stop") {
        return record_stop(app, client, reply);
    }
    if let Some(why) = super::control::blocked(app, false) {
        return reply(app, Err(format!("not shown: {why}")));
    }
    let t = match resolve(app, &a) {
        Ok(t) => t,
        Err(e) => return reply(app, Err(e)),
    };
    match tool {
        WAIT => wait(app, client, a, t, reply),
        SHEET => sheet(app, client, a, t, reply),
        RECORD => record_start(app, client, a, t, reply),
        _ => reply(app, Err(format!("unknown tool {tool}"))),
    }
}

/// One grab of a target (cropped), then `then`.
fn grab(app: &mut App, src: &Source, crop: Option<(u32, u32, u32, u32)>, then: impl FnOnce(&mut App, Result<Shot, String>) + 'static) {
    wl::grab(
        app,
        src.clone(),
        true,
        Box::new(move |app: &mut App, r| {
            then(app, r.map(|s| match crop {
                Some(c) => super::crop_shot(&s, c),
                None => s,
            }))
        }),
    );
}

fn later(app: &mut App, d: Duration, f: impl FnOnce(&mut App) + 'static) {
    let mut f = Some(f);
    let r = app.handle().insert_source(calloop::timer::Timer::from_duration(d), move |_, _, app: &mut App| {
        if let Some(f) = f.take() {
            f(app);
        }
        calloop::timer::TimeoutAction::Drop
    });
    if let Err(e) = r {
        eprintln!("luneod: agent timer: {e}");
    }
}

/// Share of sampled pixels that differ (sizes differ: everything changed).
pub fn changed(a: &Shot, b: &Shot) -> f64 {
    if a.w != b.w || a.h != b.h {
        return 1.0;
    }
    let (mut n, mut d) = (0u64, 0u64);
    for y in (0..a.h).step_by(2) {
        for x in (0..a.w).step_by(2) {
            let i = ((y * a.w + x) * 4) as usize;
            n += 1;
            if (0..3).any(|k| a.px[i + k].abs_diff(b.px[i + k]) > PIXEL_DIFF) {
                d += 1;
            }
        }
    }
    if n == 0 { 0.0 } else { d as f64 / n as f64 }
}

// ---------------------------------------------------------------------------------------------
// screen_wait

/// Why a running wait/sheet must end: the user stopped this connection's access.
fn revoked(app: &App, client: u64) -> Option<String> {
    app.cap.agent.revoked.contains(&client).then(|| "the user stopped desktop control for this connection".to_string())
}

fn wait(app: &mut App, client: u64, a: Args, t: Tgt, reply: Reply) {
    let timeout = Duration::from_secs_f64(a.timeout.unwrap_or(30.0).clamp(0.5, MAX_SECS));
    let threshold = a.threshold.unwrap_or(0.005).clamp(0.0001, 1.0);
    let start = Instant::now();
    let src = t.src.clone();
    let crop = t.crop;
    grab(app, &src, crop, move |app, r| {
        let base = match r {
            Ok(s) => s,
            Err(e) => return reply(app, Err(e)),
        };
        let every = if base.w * base.h > 2_000_000 { Duration::from_millis(500) } else { Duration::from_millis(250) };
        poll(app, Poll { base, t, start, timeout, threshold, every, client }, reply);
    });
}

struct Poll {
    base: Shot,
    t: Tgt,
    start: Instant,
    timeout: Duration,
    threshold: f64,
    every: Duration,
    client: u64,
}

fn poll(app: &mut App, p: Poll, reply: Reply) {
    later(app, p.every, move |app| {
        if let Some(why) = revoked(app, p.client) {
            return reply(app, Err(why));
        }
        let src = p.t.src.clone();
        let crop = p.t.crop;
        grab(app, &src, crop, move |app, r| {
            let s = match r {
                Ok(s) => s,
                Err(e) => return reply(app, Err(e)),
            };
            let share = changed(&p.base, &s);
            let waited = p.start.elapsed();
            if share < p.threshold && waited < p.timeout {
                return poll(app, Poll { base: p.base, ..p }, reply);
            }
            if let Some(why) = revoked(app, p.client) {
                return reply(app, Err(why));
            }
            if let Some(why) = super::control::blocked(app, false) {
                return reply(app, Err(format!("not shown: {why}")));
            }
            let head = if share >= p.threshold {
                format!("changed after {:.1} s ({:.1} % of the pixels)", waited.as_secs_f64(), share * 100.0)
            } else {
                format!("no change within {:.0} s ({:.2} % differs)", p.timeout.as_secs_f64(), share * 100.0)
            };
            let what = format!("{} — {head}", p.t.what);
            let mut map = p.t.map;
            if map.scale < 0.0 {
                map.scale = s.w as f64 / -map.scale;
            }
            agent::hand_out(app, s, what, map, reply);
        });
    });
}

// ---------------------------------------------------------------------------------------------
// screen_contact_sheet

fn sheet(app: &mut App, client: u64, a: Args, t: Tgt, reply: Reply) {
    let n = a.frames.unwrap_or(9).clamp(2, 16) as usize;
    let span = a.seconds.unwrap_or(10.0).clamp(0.5, MAX_SECS);
    let step = Duration::from_secs_f64(span / (n - 1) as f64);
    let acc = Sheet { frames: Vec::new(), n, step, start: Instant::now(), t, tile: 0, client };
    take_frame(app, acc, reply);
}

struct Sheet {
    frames: Vec<(f64, Shot)>,
    n: usize,
    step: Duration,
    start: Instant,
    t: Tgt,
    /// Long edge of one tile (from the first frame).
    tile: u32,
    client: u64,
}

fn take_frame(app: &mut App, mut s: Sheet, reply: Reply) {
    if let Some(why) = revoked(app, s.client) {
        return reply(app, Err(why));
    }
    let src = s.t.src.clone();
    let crop = s.t.crop;
    grab(app, &src, crop, move |app, r| {
        let shot = match r {
            Ok(x) => x,
            Err(e) => return reply(app, Err(e)),
        };
        let at = s.start.elapsed().as_secs_f64();
        if s.tile == 0 {
            let (cols, rows) = grid(s.n, shot.w, shot.h);
            let aspect = shot.w as f64 / shot.h.max(1) as f64;
            let tw = (agent::LONG_EDGE as f64 / cols as f64).min(agent::LONG_EDGE as f64 * aspect / rows as f64);
            s.tile = (tw.max(tw / aspect)).floor().max(16.0) as u32;
        }
        // Keep only the small version (16 full frames of a big monitor would be ~300 MB).
        s.frames.push((at, agent::fit(&shot, s.tile)));
        drop(shot);
        if s.frames.len() >= s.n {
            return finish_sheet(app, s, reply);
        }
        let next = s.step * s.frames.len() as u32;
        let wait = next.saturating_sub(s.start.elapsed());
        later(app, wait, move |app| take_frame(app, s, reply));
    });
}

/// Columns and rows for `n` frames of `w`×`h` (wide frames stack more rows).
fn grid(n: usize, w: u32, h: u32) -> (usize, usize) {
    let aspect = w as f64 / h.max(1) as f64;
    let mut best = (n, 1);
    let mut score = f64::MAX;
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        // Prefer a sheet close to 16:10 with few empty cells.
        let sheet = cols as f64 * aspect / rows as f64;
        let s = (sheet.ln() - 1.6f64.ln()).abs() + (cols * rows - n) as f64 * 0.15;
        if s < score {
            score = s;
            best = (cols, rows);
        }
    }
    best
}

fn finish_sheet(app: &mut App, s: Sheet, reply: Reply) {
    if let Some(why) = revoked(app, s.client).or_else(|| super::control::blocked(app, false).map(String::from)) {
        return reply(app, Err(format!("not shown: {why}")));
    }
    let what = s.t.what.clone();
    super::out::background(
        app,
        "luneo-agent",
        move || -> Result<(Vec<u8>, (u32, u32), usize), String> {
            let (tw, th) = (s.frames.iter().map(|f| f.1.w).max().unwrap_or(1), s.frames.iter().map(|f| f.1.h).max().unwrap_or(1));
            let (cols, rows) = grid(s.n, tw, th);
            let gap = 4u32;
            let (w, h) = (cols as u32 * (tw + gap) - gap, rows as u32 * (th + gap) - gap);
            let mut px = vec![0u8; (w * h * 4) as usize];
            for p in px.chunks_exact_mut(4) {
                p.copy_from_slice(&[40, 40, 40, 255]);
            }
            for (k, (at, f)) in s.frames.iter().enumerate() {
                let (cx, cy) = ((k % cols) as u32 * (tw + gap), (k / cols) as u32 * (th + gap));
                for y in 0..f.h {
                    let src = ((y * f.w) * 4) as usize;
                    let dst = (((cy + y) * w + cx) * 4) as usize;
                    px[dst..dst + (f.w * 4) as usize].copy_from_slice(&f.px[src..src + (f.w * 4) as usize]);
                }
                label(&mut px, w, cx + 4, cy + 4, &format!("{}  {:.1}s", k + 1, at));
            }
            let sheet = Shot { w, h, px };
            Ok((agent::jpeg(&sheet)?, (w, h), s.frames.len()))
        },
        move |app: &mut App, r| match r {
            Ok((jpg, (w, h), n)) => {
                let text = format!(
                    "contact sheet of {what}: {n} frames, numbered left to right, top to bottom, with seconds since the call ({w}x{h} px; not for coordinates)"
                );
                reply(app, Ok((text, vec![agent::base64(&jpg)])));
            }
            Err(e) => reply(app, Err(e)),
        },
    );
}

/// 3×5 pixel digits and a few signs, drawn 2× on a dark box.
fn label(px: &mut [u8], w: u32, x: u32, y: u32, text: &str) {
    const S: u32 = 2;
    let glyph = |c: char| -> [u8; 5] {
        match c {
            '0' => [7, 5, 5, 5, 7],
            '1' => [2, 6, 2, 2, 7],
            '2' => [7, 1, 7, 4, 7],
            '3' => [7, 1, 7, 1, 7],
            '4' => [5, 5, 7, 1, 1],
            '5' => [7, 4, 7, 1, 7],
            '6' => [7, 4, 7, 5, 7],
            '7' => [7, 1, 1, 1, 1],
            '8' => [7, 5, 7, 5, 7],
            '9' => [7, 5, 7, 1, 7],
            '.' => [0, 0, 0, 0, 2],
            's' => [0, 3, 6, 3, 6],
            _ => [0; 5],
        }
    };
    let n = text.chars().count() as u32;
    let (bw, bh) = (n * 4 * S + 2 * S + 2, 5 * S + 4 * S);
    let h = px.len() as u32 / 4 / w;
    for yy in y..(y + bh).min(h) {
        for xx in x..(x + bw).min(w) {
            let i = ((yy * w + xx) * 4) as usize;
            px[i..i + 3].copy_from_slice(&[0, 0, 0]);
        }
    }
    for (k, c) in text.chars().enumerate() {
        let g = glyph(c);
        for (row, bits) in g.iter().enumerate() {
            for col in 0..3u32 {
                if bits >> (2 - col) & 1 == 0 {
                    continue;
                }
                for dy in 0..S {
                    for dx in 0..S {
                        let (xx, yy) = (x + S + 1 + k as u32 * 4 * S + col * S + dx, y + 2 * S + row as u32 * S + dy);
                        if xx < w && yy < h {
                            let i = ((yy * w + xx) * 4) as usize;
                            px[i..i + 3].copy_from_slice(&[255, 255, 255]);
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// screen_record

fn record_start(app: &mut App, client: u64, a: Args, t: Tgt, reply: Reply) {
    let max = a.max_seconds.unwrap_or(super::video::AGENT_MAX_SECS as f64).clamp(1.0, super::video::AGENT_MAX_SECS as f64);
    let audio = super::video::AudioChoice { desktop: a.audio.unwrap_or(false), mic: false };
    let what = t.what.clone();
    match super::video::start(app, t.area, audio, Some(client), Some(max.ceil() as u64)) {
        Ok(path) => {
            let r = app.cap.video.rec.as_mut().expect("just started");
            r.started_waiters.push(Box::new(move |app: &mut App, res: Result<Json, String>| match res {
                Ok(v) => reply(
                    app,
                    Ok((
                        format!(
                            "recording {what} into {} ({}x{}); it stops after {max:.0} s, or call screen_record with action \"stop\"",
                            path.display(),
                            v["w"],
                            v["h"]
                        ),
                        Vec::new(),
                    )),
                ),
                Err(e) => reply(app, Err(e)),
            }));
        }
        Err(e) => reply(app, Err(e)),
    }
}

fn record_stop(app: &mut App, client: u64, reply: Reply) {
    let ours = app.cap.video.rec.as_ref().is_some_and(|r| r.agent == Some(client));
    if !super::video::running(app) || !ours {
        return reply(app, Err("no recording of this connection is running".into()));
    }
    let r = app.cap.video.rec.as_mut().expect("running");
    r.stopped_waiters.push(Box::new(move |app: &mut App, res: Result<Json, String>| match res {
        Ok(v) => reply(
            app,
            Ok((
                format!(
                    "saved {} ({:.1} s, {:.1} MB, {} fps average)",
                    v["path"].as_str().unwrap_or("?"),
                    v["duration"].as_f64().unwrap_or(0.0),
                    v["bytes"].as_f64().unwrap_or(0.0) / 1e6,
                    v["fps"]
                ),
                Vec::new(),
            )),
        ),
        Err(e) => reply(app, Err(e)),
    }));
    super::video::stop(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_prefers_wide_sheets() {
        assert_eq!(grid(9, 1600, 900), (3, 3));
        assert_eq!(grid(4, 3440, 1440).0 * grid(4, 3440, 1440).1 >= 4, true);
        assert_eq!(grid(2, 1000, 1000), (2, 1));
    }

    #[test]
    fn change_share() {
        let a = Shot { w: 4, h: 4, px: vec![0; 64] };
        let mut b = Shot { w: 4, h: 4, px: vec![0; 64] };
        assert_eq!(changed(&a, &b), 0.0);
        b.px[0] = 200;
        assert_eq!(changed(&a, &b), 0.25);
    }
}
