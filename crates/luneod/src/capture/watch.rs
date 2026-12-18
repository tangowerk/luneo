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
pub const ASK: &str = "capture_ask";

/// Longest wait / sheet span.
const MAX_SECS: f64 = 120.0;
/// Fewer differing pixels than this count as still (`screen_wait` until stable).
const STILL_PX: u64 = 400;
/// A pixel counts as changed above this difference in any channel.
const PIXEL_DIFF: u8 = 24;

pub fn is_tool(name: &str) -> bool {
    matches!(name, WAIT | SHEET | RECORD | ASK)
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
            "description": "Wait for the screen, then look at it: target \"monitor\" (default: the focused one, or `output`), \"window\" (`window` address) or \"region\" (x, y, w, h in global layout coordinates; relative to `output` when that is your luneo-wm test monitor). until: \"change\" (default: returns once at least `threshold` of the pixels, default 0.005, differs from the moment of the call), \"stable\" (returns once nothing changed for `quiet_ms`, default 700: loading or animations are done) or \"text\" (returns once local OCR finds the regular expression `text` on the target, case-insensitive; checks about twice a second, a window or region is faster than a whole monitor). Gives up after `timeout` seconds (default 30, at most 120). Returns a screenshot (image id like screen_capture). With moving content (clocks, top, animations) \"stable\" waits until the timeout: wait for \"text\", or use a region that excludes the motion.",
            "inputSchema": { "type": "object", "properties": with(json!({
                "until": { "type": "string", "enum": ["change", "stable", "text"] },
                "text": { "type": "string" },
                "quiet_ms": { "type": "number" },
                "timeout": { "type": "number" }, "threshold": { "type": "number" }
            })) }
        }),
        json!({
            "name": SHEET,
            "description": "Watch the screen for a while: `frames` screenshots (2–16, default 9) spread over `seconds` (default 10, at most 120) of a monitor, window or region (same targets as screen_wait), returned as one grid image with the time of each frame (long edge ≤ 1568 px). For seeing motion, animations, progress; not for clicking (use screen_capture for coordinates). `delay` (seconds, at most 30) waits before the first frame. To watch your own actions (a pointer glide, a click, typing), pass background: true: the call returns at once with a sheet number while the frames are taken; act, then call again with `sheet` (that number) to get the picture (it waits until the last frame).",
            "inputSchema": { "type": "object", "properties": with(json!({
                "frames": { "type": "integer" }, "seconds": { "type": "number" },
                "delay": { "type": "number" }, "background": { "type": "boolean" },
                "sheet": { "type": "integer", "description": "collect a sheet started with background: true" }
            })) }
        }),
        json!({
            "name": ASK,
            "description": "Ask luneo's palette AI about the screen, visibly, like the user's \"Ask AI\" capture: grabs a monitor (`output`, default: the focused one), a `window` or a region (x, y, w, h), opens the palette with the picture and sends `prompt`. With wait (default true) it returns the AI's answer when it is done (at most `timeout` seconds, default 60); otherwise call ai_wait later.",
            "inputSchema": { "type": "object", "properties": with(json!({
                "prompt": { "type": "string" },
                "wait": { "type": "boolean" },
                "timeout": { "type": "number" }
            })), "required": ["prompt"] }
        }),
        json!({
            "name": RECORD,
            "description": "Record the screen into an MP4 file (H.264, ~60 fps when the screen changes). action \"start\" (default): what to record like screen_wait (`output` is the monitor to record, `window`, or a region), `file` = absolute path of the .mp4 to write (default: ~/Videos/Screencasts/luneo-agent-….mp4), `max_seconds` of recorded time (at most 300, default 300; paused time doesn't count), `audio` (desktop sound, default false). `cursor` false leaves the mouse pointer out of this recording. action \"pause\" / \"resume\" leave out the time in between (e.g. while you think), \"mark\" sets a cut mark at the current recorded time (`label`; listed at stop and written next to the video as <name>.marks.json), \"stop\" ends this connection's recording and returns the file path. The user sees a recording pill and can stop it any time.",
            "inputSchema": { "type": "object", "properties": with(json!({
                "action": { "type": "string", "enum": ["start", "pause", "resume", "mark", "stop"] },
                "file": { "type": "string", "description": "absolute path of the .mp4 to write (start only)" },
                "max_seconds": { "type": "number" },
                "audio": { "type": "boolean" },
                "cursor": { "type": "boolean", "description": "draw the mouse pointer (start only; default: the user's setting)" },
                "label": { "type": "string", "description": "the cut mark's name (mark only)" }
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
    file: Option<String>,
    cursor: Option<bool>,
    label: Option<String>,
    prompt: Option<String>,
    wait: Option<bool>,
    until: Option<String>,
    text: Option<String>,
    quiet_ms: Option<f64>,
    delay: Option<f64>,
    background: Option<bool>,
    sheet: Option<u64>,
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
            // luneo-wm's virtual test outputs lie outside the screen layout.
            let o = name.and_then(|n| super::output_named(app, &n)).ok_or("no such output")?;
            Ok(Tgt {
                src: Source::Output(o.name.clone()),
                crop: None,
                what: format!("monitor {} at {},{} ({}x{} logical, scale {})", o.name, o.x, o.y, o.w, o.h, o.scale),
                map: Map { src: Src::Output(o.name.clone()), off: (0.0, 0.0), scale: o.scale, zoom: None, edge: None },
                area: Area::Output(o.name),
            })
        }
        "window" => {
            let addr = a.window.clone().ok_or("window: address missing")?;
            let cl = super::wmlayout::clients(app);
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
                map: Map { src: Src::Window(c.address), off: (0.0, 0.0), scale: -(c.size.0 as f64), zoom: None, edge: None },
                area: Area::Window(win),
            })
        }
        "region" => {
            let (x, y, w, h) = (a.x.ok_or("region: x missing")?, a.y.ok_or("region: y missing")?, a.w.ok_or("region: w missing")?, a.h.ok_or("region: h missing")?);
            // On a virtual test output (`output`) x, y are relative to it: it has no global place.
            let o = match &a.output {
                Some(n) if super::testwm::is_virtual(app, n) => {
                    let o = super::output_named(app, n).ok_or("no such output")?;
                    super::Out { x: 0.0, y: 0.0, ..o }
                }
                _ => outs.iter().find(|o| o.contains(x, y)).cloned().ok_or("region: the point x, y is on no monitor")?,
            };
            let r = super::phys_rect(&o, x - o.x, y - o.y, x - o.x + w, y - o.y + h);
            if r.2 < 2 || r.3 < 2 {
                return Err("region: empty".into());
            }
            Ok(Tgt {
                src: Source::Output(o.name.clone()),
                crop: Some(r),
                what: format!("region {x},{y} {w}x{h} of monitor {} (scale {})", o.name, o.scale),
                map: Map { src: Src::Output(o.name.clone()), off: (r.0 as f64, r.1 as f64), scale: o.scale, zoom: None, edge: None },
                area: Area::Region(o.name, r),
            })
        }
        t => Err(format!("unknown target {t:?}")),
    }
}

/// Runs a video tool for MCP connection `client`.
pub fn call(app: &mut App, client: u64, req: u64, tool: &str, args: Json, reply: Reply) {
    let a: Args = match serde_json::from_value(if args.is_null() { json!({}) } else { args }) {
        Ok(a) => a,
        Err(e) => return reply(app, Err(e.to_string())),
    };
    if tool == RECORD {
        match a.action.as_deref() {
            Some("stop") => return record_stop(app, client, reply),
            Some("mark") => return record_mark(app, client, a.label, reply),
            Some(act @ ("pause" | "resume")) => return record_pause(app, client, act == "pause", reply),
            None | Some("start") => {}
            Some(x) => return reply(app, Err(format!("action {x:?}: start, pause, resume or stop"))),
        }
    }
    if tool == SHEET
        && let Some(id) = a.sheet
    {
        return collect(app, client, id, reply);
    }
    if let Some(why) = super::control::blocked(app, false) {
        return reply(app, Err(format!("not shown: {why}")));
    }
    let t = match resolve(app, &a) {
        Ok(t) => t,
        Err(e) => return reply(app, Err(e)),
    };
    match tool {
        WAIT => wait(app, client, req, a, t, reply),
        SHEET => sheet(app, client, req, a, t, reply),
        RECORD => record_start(app, client, a, t, reply),
        ASK => ask(app, a, t, reply),
        _ => reply(app, Err(format!("unknown tool {tool}"))),
    }
}

/// One grab of a target (cropped), then `then`.
/// `cursor`: with the mouse pointer (agents watching; the panel AI's picture goes without).
fn grab(
    app: &mut App,
    src: &Source,
    crop: Option<(u32, u32, u32, u32)>,
    cursor: bool,
    then: impl FnOnce(&mut App, Result<Shot, String>) + 'static,
) {
    wl::grab(
        app,
        src.clone(),
        cursor,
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
    let (n, d) = diff_count(a, b);
    if n == 0 { 0.0 } else { d as f64 / n as f64 }
}

/// Differing pixels, estimated from every 4th (2×2 sampling); sizes differ: all.
fn changed_px(a: &Shot, b: &Shot) -> u64 {
    if a.w != b.w || a.h != b.h {
        return a.w as u64 * a.h as u64;
    }
    diff_count(a, b).1 * 4
}

/// (sampled pixels, differing ones).
fn diff_count(a: &Shot, b: &Shot) -> (u64, u64) {
    if a.w != b.w || a.h != b.h {
        return (1, 1);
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
    (n, d)
}

// ---------------------------------------------------------------------------------------------
// screen_wait

/// Why a running wait/sheet must end: the user stopped this connection's access.
fn revoked(app: &App, client: u64, req: u64) -> Option<String> {
    if app.cap.agent.is_cancelled(client, req) {
        return Some("cancelled".into());
    }
    app.cap.agent.revoked.contains(&client).then(|| "the user stopped desktop control for this connection".to_string())
}

fn wait(app: &mut App, client: u64, req: u64, a: Args, t: Tgt, reply: Reply) {
    match a.until.as_deref() {
        None | Some("change") => {}
        Some("stable") => return wait_stable(app, client, req, a, t, reply),
        Some("text") => return wait_text(app, client, req, a, t, reply),
        Some(u) => return reply(app, Err(format!("until {u:?}: change, stable or text"))),
    }
    let timeout = Duration::from_secs_f64(a.timeout.unwrap_or(30.0).clamp(0.5, MAX_SECS));
    let threshold = a.threshold.unwrap_or(0.005).clamp(0.0001, 1.0);
    let start = Instant::now();
    let src = t.src.clone();
    let crop = t.crop;
    grab(app, &src, crop, true, move |app, r| {
        let base = match r {
            Ok(s) => s,
            Err(e) => return reply(app, Err(e)),
        };
        let every = if base.w * base.h > 2_000_000 { Duration::from_millis(500) } else { Duration::from_millis(250) };
        poll(app, Poll { base, t, start, timeout, threshold, every, client, req }, reply);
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
    req: u64,
}

fn poll(app: &mut App, p: Poll, reply: Reply) {
    later(app, p.every, move |app| {
        if let Some(why) = revoked(app, p.client, p.req) {
            return reply(app, Err(why));
        }
        let src = p.t.src.clone();
        let crop = p.t.crop;
        grab(app, &src, crop, true, move |app, r| {
            let s = match r {
                Ok(s) => s,
                Err(e) => return reply(app, Err(e)),
            };
            let share = changed(&p.base, &s);
            let waited = p.start.elapsed();
            if share < p.threshold && waited < p.timeout {
                return poll(app, Poll { base: p.base, ..p }, reply);
            }
            if let Some(why) = revoked(app, p.client, p.req) {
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

/// Ends a wait: checks access again and hands out the last frame.
fn wait_done(app: &mut App, client: u64, req: u64, t: Tgt, s: Shot, head: String, reply: Reply) {
    if let Some(why) = revoked(app, client, req) {
        return reply(app, Err(why));
    }
    if let Some(why) = super::control::blocked(app, false) {
        return reply(app, Err(format!("not shown: {why}")));
    }
    let what = format!("{} — {head}", t.what);
    let mut map = t.map;
    if map.scale < 0.0 {
        map.scale = s.w as f64 / -map.scale;
    }
    agent::hand_out(app, s, what, map, reply);
}

struct Stable {
    last: Shot,
    /// When the frames stopped changing.
    quiet_since: Instant,
    t: Tgt,
    start: Instant,
    timeout: Duration,
    quiet: Duration,
    /// Differing pixels that count as a change.
    min_px: u64,
    every: Duration,
    client: u64,
    req: u64,
}

fn wait_stable(app: &mut App, client: u64, req: u64, a: Args, t: Tgt, reply: Reply) {
    let timeout = Duration::from_secs_f64(a.timeout.unwrap_or(30.0).clamp(0.5, MAX_SECS));
    let quiet = Duration::from_secs_f64((a.quiet_ms.unwrap_or(700.0) / 1000.0).clamp(0.1, 30.0));
    // A blinking cursor changes a couple of hundred pixels, a new line of text more: "still"
    // allows a little (`threshold` as a share of the pixels overrides it).
    let threshold = a.threshold;
    let start = Instant::now();
    let src = t.src.clone();
    let crop = t.crop;
    grab(app, &src, crop, true, move |app, r| {
        let last = match r {
            Ok(s) => s,
            Err(e) => return reply(app, Err(e)),
        };
        let every = if last.w * last.h > 2_000_000 { Duration::from_millis(200) } else { Duration::from_millis(100) };
        let min_px = threshold.map_or(STILL_PX, |t| (t.clamp(0.0, 1.0) * (last.w * last.h) as f64) as u64).max(1);
        let st = Stable { last, quiet_since: Instant::now(), t, start, timeout, quiet, min_px, every, client, req };
        stable_poll(app, st, reply);
    });
}

fn stable_poll(app: &mut App, st: Stable, reply: Reply) {
    later(app, st.every, move |app| {
        if let Some(why) = revoked(app, st.client, st.req) {
            return reply(app, Err(why));
        }
        let src = st.t.src.clone();
        let crop = st.t.crop;
        grab(app, &src, crop, true, move |app, r| {
            let s = match r {
                Ok(s) => s,
                Err(e) => return reply(app, Err(e)),
            };
            let mut st = st;
            if changed_px(&st.last, &s) >= st.min_px {
                st.quiet_since = Instant::now();
            }
            st.last = s;
            let still = st.quiet_since.elapsed();
            let waited = st.start.elapsed();
            if still >= st.quiet {
                let head = format!("still for {:.1} s after {:.1} s", still.as_secs_f64(), waited.as_secs_f64());
                let Stable { last, t, client, req, .. } = st;
                return wait_done(app, client, req, t, last, head, reply);
            }
            if waited >= st.timeout {
                let head = format!("still changing after {:.0} s", st.timeout.as_secs_f64());
                let Stable { last, t, client, req, .. } = st;
                return wait_done(app, client, req, t, last, head, reply);
            }
            stable_poll(app, st, reply);
        });
    });
}

struct TextWait {
    re: regex_lite::Regex,
    t: Tgt,
    start: Instant,
    timeout: Duration,
    client: u64,
    req: u64,
    langs: String,
}

fn wait_text(app: &mut App, client: u64, req: u64, a: Args, t: Tgt, reply: Reply) {
    let Some(pat) = a.text.clone().filter(|p| !p.is_empty()) else {
        return reply(app, Err("until text: `text` (regular expression) missing".into()));
    };
    let re = match regex_lite::Regex::new(&format!("(?i){pat}")) {
        Ok(r) => r,
        Err(e) => return reply(app, Err(format!("text: {e}"))),
    };
    let timeout = Duration::from_secs_f64(a.timeout.unwrap_or(30.0).clamp(0.5, MAX_SECS));
    let langs = crate::capture::out::ocr_languages(app);
    let tw = TextWait { re, t, start: Instant::now(), timeout, client, req, langs };
    text_poll(app, tw, reply);
}

fn text_poll(app: &mut App, tw: TextWait, reply: Reply) {
    if let Some(why) = revoked(app, tw.client, tw.req) {
        return reply(app, Err(why));
    }
    let src = tw.t.src.clone();
    let crop = tw.t.crop;
    let round = Instant::now();
    grab(app, &src, crop, true, move |app, r| {
        let s = match r {
            Ok(s) => s,
            Err(e) => return reply(app, Err(e)),
        };
        let langs = tw.langs.clone();
        super::out::background(
            app,
            "luneo-ocr",
            move || {
                let text = super::out::tesseract(&s, &langs);
                (s, text)
            },
            move |app: &mut App, (s, text): (Shot, Result<String, String>)| {
                let text = match text {
                    Ok(t) => t,
                    Err(e) => return reply(app, Err(e)),
                };
                let waited = tw.start.elapsed();
                let hit = text.lines().find(|l| tw.re.is_match(l)).map(str::to_string).or_else(|| {
                    // A match across a line break.
                    tw.re.find(&text.replace('\n', " ")).map(|m| m.as_str().to_string())
                });
                if let Some(line) = hit {
                    let head = format!("found {:?} after {:.1} s in the line {line:?}", tw.re.as_str().trim_start_matches("(?i)"), waited.as_secs_f64());
                    let TextWait { t, client, req, .. } = tw;
                    return wait_done(app, client, req, t, s, head, reply);
                }
                if waited >= tw.timeout {
                    let head = format!("{:?} not found within {:.0} s", tw.re.as_str().trim_start_matches("(?i)"), tw.timeout.as_secs_f64());
                    let TextWait { t, client, req, .. } = tw;
                    return wait_done(app, client, req, t, s, head, reply);
                }
                // About twice a second, OCR time included.
                let rest = Duration::from_millis(500).saturating_sub(round.elapsed());
                later(app, rest, move |app| text_poll(app, tw, reply));
            },
        );
    });
}

// ---------------------------------------------------------------------------------------------
// screen_contact_sheet

fn sheet(app: &mut App, client: u64, req: u64, a: Args, t: Tgt, reply: Reply) {
    let n = a.frames.unwrap_or(9).clamp(2, 16) as usize;
    let span = a.seconds.unwrap_or(10.0).clamp(0.5, MAX_SECS);
    let step = Duration::from_secs_f64(span / (n - 1) as f64);
    let delay = Duration::from_secs_f64(a.delay.unwrap_or(0.0).clamp(0.0, 30.0));
    let reply = if a.background == Some(true) {
        let jobs = &mut app.cap.agent.sheets;
        jobs.next += 1;
        let id = jobs.next;
        jobs.jobs.insert(id, Job { client, state: JobState::Running(None) });
        reply(
            app,
            Ok((
                format!(
                    "contact sheet {id} started: {n} frames over {span:.1} s{}; act now, then screen:contact_sheet sheet={id} returns the picture",
                    if delay.is_zero() { String::new() } else { format!(" after {:.1} s", delay.as_secs_f64()) }
                ),
                vec![],
            )),
        );
        Box::new(move |app: &mut App, r| finished(app, id, r)) as Reply
    } else {
        reply
    };
    // Seconds on the frames count from the call (the delay included).
    let start = Instant::now();
    let go = move |app: &mut App| take_frame(app, Sheet { frames: Vec::new(), n, step, start, delay, t, tile: 0, client, req }, reply);
    if delay.is_zero() { go(app) } else { later(app, delay, go) }
}

/// Contact sheets taken in the background (`background: true`), by number.
#[derive(Default)]
pub struct Jobs {
    next: u64,
    jobs: std::collections::HashMap<u64, Job>,
}

impl Jobs {
    pub fn client_gone(&mut self, client: u64) {
        self.jobs.retain(|_, j| j.client != client);
    }
}

struct Job {
    client: u64,
    state: JobState,
}

type Outcome = Result<(String, Vec<String>), String>;

enum JobState {
    /// Frames still coming; a collect call waiting for them.
    Running(Option<Reply>),
    Done(Outcome),
}

/// A background sheet is complete: hand it to a waiting collect call or keep it.
fn finished(app: &mut App, id: u64, r: Outcome) {
    let Some(job) = app.cap.agent.sheets.jobs.get_mut(&id) else { return };
    match std::mem::replace(&mut job.state, JobState::Done(Ok((String::new(), vec![])))) {
        JobState::Running(Some(waiter)) => {
            app.cap.agent.sheets.jobs.remove(&id);
            waiter(app, r);
        }
        _ => job.state = JobState::Done(r),
    }
}

/// `sheet: id`: the finished picture, or wait for it.
fn collect(app: &mut App, client: u64, id: u64, reply: Reply) {
    let jobs = &mut app.cap.agent.sheets.jobs;
    let Some(job) = jobs.get_mut(&id).filter(|j| j.client == client) else {
        return reply(app, Err(format!("no contact sheet {id} (start one with background: true; each is returned once)")));
    };
    match &mut job.state {
        JobState::Running(w @ None) => *w = Some(reply),
        JobState::Running(Some(_)) => reply(app, Err(format!("contact sheet {id} is already being waited for"))),
        JobState::Done(_) => {
            let Some(Job { state: JobState::Done(r), .. }) = jobs.remove(&id) else { unreachable!() };
            reply(app, r);
        }
    }
}

struct Sheet {
    frames: Vec<(f64, Shot)>,
    n: usize,
    step: Duration,
    start: Instant,
    /// Before the first frame.
    delay: Duration,
    t: Tgt,
    /// Long edge of one tile (from the first frame).
    tile: u32,
    client: u64,
    req: u64,
}

fn take_frame(app: &mut App, mut s: Sheet, reply: Reply) {
    if let Some(why) = revoked(app, s.client, s.req) {
        return reply(app, Err(why));
    }
    let src = s.t.src.clone();
    let crop = s.t.crop;
    grab(app, &src, crop, true, move |app, r| {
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
        let next = s.delay + s.step * s.frames.len() as u32;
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
    if let Some(why) = revoked(app, s.client, s.req).or_else(|| super::control::blocked(app, false).map(String::from)) {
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
// capture_ask

fn ask(app: &mut App, a: Args, t: Tgt, reply: Reply) {
    let Some(prompt) = a.prompt.clone().filter(|p| !p.trim().is_empty()) else {
        return reply(app, Err("prompt missing".into()));
    };
    if let Area::Output(n) | Area::Region(n, _) = &t.area
        && super::testwm::is_virtual(app, n)
    {
        return reply(app, Err(format!("{n} is a luneo-wm test monitor: the palette can't show there (use screen:capture)")));
    }
    if let Err(e) = crate::ai::provider_label(app) {
        return reply(app, Err(e));
    }
    if crate::ai::is_busy(app) {
        return reply(app, Err("the palette AI is busy with another request; panel:ai_wait waits for it".into()));
    }
    let wait = a.wait.unwrap_or(true);
    let timeout = Duration::from_secs_f64(a.timeout.unwrap_or(60.0).clamp(1.0, 300.0));
    let what = t.what.clone();
    let area = t.area.clone();
    grab(app, &t.src, t.crop, false, move |app, r| {
        let shot = match r {
            Ok(s) => s,
            Err(e) => return reply(app, Err(e)),
        };
        let (w, h) = (shot.w, shot.h);
        // The palette shows the question where the picture came from.
        if !crate::palette::is_open(app) {
            let out = match &area {
                Area::Output(n) | Area::Region(n, _) => Some(n.clone()),
                Area::Window(w) => super::outputs(app).into_iter().find(|o| o.contains(w.x + 1.0, w.y + 1.0)).map(|o| o.name),
            };
            crate::palette::open(app, out);
        }
        super::out::ask_then(
            app,
            shot,
            Some(Box::new(move |app: &mut App, r: Result<(), String>| {
                if let Err(e) = r {
                    return reply(app, Err(e));
                }
                crate::palette::set_query(app, &format!("< {}", prompt.trim()));
                if let Err(e) = crate::palette::submit_ai(app) {
                    return reply(app, Err(e));
                }
                let head = format!("asked the palette AI about {what} ({w}x{h} px)");
                if !wait {
                    return reply(app, Ok((format!("{head}; panel:ai_wait returns the answer"), Vec::new())));
                }
                let start = Instant::now();
                crate::ai::wait_settled(
                    app,
                    timeout,
                    Box::new(move |app: &mut App, timed_out| {
                        let state = if timed_out {
                            format!("still working after {:.0} s (panel:ai_wait waits longer)", timeout.as_secs_f64())
                        } else {
                            format!("done after {:.1} s", start.elapsed().as_secs_f64())
                        };
                        reply(app, Ok((format!("{head}; {state}\n{}", crate::ai::summary(app)), Vec::new())));
                    }),
                );
            })),
        );
    });
}

// ---------------------------------------------------------------------------------------------
// screen_record

fn record_start(app: &mut App, client: u64, a: Args, t: Tgt, reply: Reply) {
    let max = a.max_seconds.unwrap_or(super::video::AGENT_MAX_SECS as f64).clamp(1.0, super::video::AGENT_MAX_SECS as f64);
    let audio = super::video::AudioChoice { desktop: a.audio.unwrap_or(false), mic: false, ..Default::default() };
    let what = t.what.clone();
    let file = a.file.as_deref().map(|f| std::path::PathBuf::from(super::expand_home(f)));
    match super::video::start(app, t.area, audio, Some(client), Some(max.ceil() as u64), file, a.cursor) {
        Ok(path) => {
            let r = app.cap.video.rec.as_mut().expect("just started");
            r.started_waiters.push(Box::new(move |app: &mut App, res: Result<Json, String>| match res {
                Ok(v) => reply(
                    app,
                    Ok((
                        format!(
                            "recording {what} into {} ({}x{}); it stops after {max:.0} s of recorded time, or call screen_file:record with action \"pause\", \"resume\" or \"stop\"",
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

fn record_pause(app: &mut App, client: u64, pause: bool, reply: Reply) {
    let ours = app.cap.video.rec.as_ref().is_some_and(|r| r.agent == Some(client));
    if !super::video::running(app) || !ours {
        return reply(app, Err("no recording of this connection is running".into()));
    }
    match super::video::set_paused(app, pause) {
        Ok(t) => {
            let verb = if pause { "paused" } else { "resumed" };
            reply(app, Ok((format!("recording {verb} at {:.1} s of recorded time", t.as_secs_f64()), Vec::new())))
        }
        Err(e) => reply(app, Err(e)),
    }
}

fn record_mark(app: &mut App, client: u64, label: Option<String>, reply: Reply) {
    let ours = app.cap.video.rec.as_ref().is_some_and(|r| r.agent == Some(client));
    if !super::video::running(app) || !ours {
        return reply(app, Err("no recording of this connection is running".into()));
    }
    match super::video::mark(app, label) {
        Ok((t, l)) => reply(app, Ok((format!("mark \"{l}\" at {t:.1} s of recorded time"), Vec::new()))),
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
                    "saved {} ({:.1} s, {:.1} MB, {} fps average){}",
                    v["path"].as_str().unwrap_or("?"),
                    v["duration"].as_f64().unwrap_or(0.0),
                    v["bytes"].as_f64().unwrap_or(0.0) / 1e6,
                    v["fps"],
                    marks_text(&v["marks"])
                ),
                Vec::new(),
            )),
        ),
        Err(e) => reply(app, Err(e)),
    }));
    super::video::stop(app);
}

/// The cut marks of a stopped recording, for the reply.
fn marks_text(m: &Json) -> String {
    let Some(list) = m["list"].as_array().filter(|l| !l.is_empty()) else { return String::new() };
    let lines: Vec<String> = list.iter().map(|x| format!("  {:>7.1} s  {}", x["t"].as_f64().unwrap_or(0.0), x["label"].as_str().unwrap_or(""))).collect();
    format!("\ncut marks (also in {}):\n{}", m["file"].as_str().unwrap_or("?"), lines.join("\n"))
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
