//! Live pictures of the agent sessions' test monitors (B-196 step 2, kept by B-189).
//!
//! While the start page or the Agents app is open, each session with a test monitor streams it (`wl::stream`: a frame
//! only when the monitor changed). The card takes at most one picture every [`GAP`] (the
//! newest one, a late one after a burst included) and shows it scaled down. Nothing runs while the
//! start page is closed or the monitors are still. The renderer keys images by their drawn size:
//! the start page draws [`PX`], the Agents app larger; every size asked for is served from the
//! newest frame ([`serve`], Take 10 #78: the Agents app's picture stayed grey).
//!
//! On luneo-wm (PiP step 3) nothing streams: the Agents app's preview asks for a live view of the
//! selected session's test monitor in front of its window ([`live_sync`] after each paint), drawn
//! by luneo-wm at the monitor's own rate without a copy. The streams remain the fallback.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use crate::app::App;
use crate::capture::wl::Shot;

/// At most one new picture per card this often (~2 per second).
const GAP: Duration = Duration::from_millis(500);
/// The uploaded picture's size in px (twice the card's thumbnail: sharp at scale 2 too).
pub const PX: (u32, u32) = (224, 136);

struct Thumb {
    mon: String,
    stream: Option<u64>,
    key: u64,
    /// The uploaded picture's size.
    img: Option<(u32, u32)>,
    /// The newest frame, for other sizes than [`PX`].
    shot: Option<Shot>,
    /// Sizes uploaded besides `img`, newest last.
    more: Vec<(u32, u32)>,
    last: Option<Instant>,
    /// A frame that came within GAP of the last one: shown when the gap is over.
    pending: Option<Shot>,
    timer: bool,
    tries: u32,
}

#[derive(Default)]
pub struct State {
    list: Vec<Thumb>,
    /// The Agents app's live picture: its test monitor, the view and the rectangle it has.
    live: Option<Live>,
}

struct Live {
    mon: String,
    surface: wayland_client::protocol::wl_surface::WlSurface,
    obj: crate::wmc::proto::luneo_live_view_v1::LuneoLiveViewV1,
    rect: (i32, i32, u32, u32),
}

impl Drop for Live {
    fn drop(&mut self) {
        self.obj.destroy();
    }
}

/// Whether luneo-wm draws the pictures (live views): no streams then.
fn live_ok(app: &App) -> bool {
    app.core.wm.wm.is_some()
}

/// The size of `mon` in px when the Agents app shows it live (luneo-wm draws it).
pub fn live_size(app: &App, mon: &str) -> Option<(u32, u32)> {
    if !live_ok(app) {
        return None;
    }
    let o = crate::capture::testwm::out(app, mon)?;
    Some(((o.w * o.scale).round().max(1.0) as u32, (o.h * o.scale).round().max(1.0) as u32))
}

/// After the Agents app painted (it hosts the card code): its live picture follows what the
/// preview asked for (another session, another place, none).
pub fn live_sync(app: &mut App) {
    if crate::pages::hosting(app) != Some(crate::palette::Mode::Agents) {
        return;
    }
    let want = app.ui.pal.open.as_deref().and_then(|p| p.live_pic.borrow().clone());
    let surface = app.wl_surface(&crate::pages::host(app));
    let (Some((mon, r)), Some(surface)) = (want, surface) else {
        app.core.agents.thumbs.live = None;
        return;
    };
    let rect = (r[0].round() as i32, r[1].round() as i32, r[2].round().max(1.0) as u32, r[3].round().max(1.0) as u32);
    let same = app.core.agents.thumbs.live.as_ref().is_some_and(|l| l.mon == mon && l.surface == surface);
    if !same {
        app.core.agents.thumbs.live = None;
        let Some(wm) = app.core.wm.wm.as_ref() else { return };
        let obj = wm.get_live_view(&surface, mon.clone(), &app.qh(), crate::app::GlobalData);
        app.core.agents.thumbs.live = Some(Live { mon, surface, obj, rect: (0, 0, 0, 0) });
    }
    if let Some(l) = app.core.agents.thumbs.live.as_mut()
        && l.rect != rect
    {
        l.obj.set_rect(rect.0, rect.1, rect.2, rect.3);
        l.rect = rect;
    }
}

fn key_of(mon: &str) -> u64 {
    let mut h = DefaultHasher::new();
    ("luneo-lane-thumb", mon).hash(&mut h);
    // Top bits clear: not a raw notification image nor a colour glyph.
    h.finish() >> 2
}

/// The monitors that should stream now: every session's, while the start page or the Agents app is open.
fn wanted(app: &App) -> Vec<String> {
    if live_ok(app) || (!crate::card::is_open(app) && !crate::pages::is_open(app, crate::palette::Mode::Agents)) {
        return Vec::new();
    }
    let mut v: Vec<String> = app.core.agents.list.iter().filter_map(|s| super::monitor(app, s)).collect();
    v.sort();
    v.dedup();
    v
}

/// Starts and stops streams after the start page or the Agents app opened or closed, or sessions and their monitors
/// changed.
pub fn sync(app: &mut App) {
    if !crate::pages::is_open(app, crate::palette::Mode::Agents) {
        app.core.agents.thumbs.live = None;
    }
    let want = wanted(app);
    let gone: Vec<String> = app.core.agents.thumbs.list.iter().filter(|t| !want.contains(&t.mon)).map(|t| t.mon.clone()).collect();
    for m in gone {
        drop_thumb(app, &m);
    }
    for m in want {
        if !app.core.agents.thumbs.list.iter().any(|t| t.mon == m) {
            app.core.agents.thumbs.list.push(Thumb {
                key: key_of(&m),
                mon: m.clone(),
                stream: None,
                img: None,
                shot: None,
                more: Vec::new(),
                last: None,
                pending: None,
                timer: false,
                tries: 0,
            });
        }
        start(app, &m);
    }
}

fn drop_thumb(app: &mut App, mon: &str) {
    let Some(i) = app.core.agents.thumbs.list.iter().position(|t| t.mon == mon) else { return };
    let t = app.core.agents.thumbs.list.remove(i);
    if let Some(id) = t.stream {
        crate::capture::wl::stop_stream(app, id);
    }
    for (w, h) in t.img.into_iter().chain(t.more) {
        app.drop_image((t.key, w, h));
    }
}

/// Starts the stream of `mon` (a new test monitor reaches luneod's registry a moment after
/// luneo-wm made it: tried again for up to 3 s).
fn start(app: &mut App, mon: &str) {
    let Some(t) = app.core.agents.thumbs.list.iter_mut().find(|t| t.mon == mon) else { return };
    if t.stream.is_some() {
        return;
    }
    if app.output_by_name(mon).is_none() {
        let Some(t) = app.core.agents.thumbs.list.iter_mut().find(|t| t.mon == mon) else { return };
        if t.tries >= 30 {
            return;
        }
        t.tries += 1;
        let m = mon.to_string();
        let _ = app.handle().insert_source(calloop::timer::Timer::from_duration(Duration::from_millis(100)), move |_, _, app: &mut App| {
            start(app, &m);
            calloop::timer::TimeoutAction::Drop
        });
        return;
    }
    let m = mon.to_string();
    let r = crate::capture::wl::stream(
        app,
        mon,
        false,
        Box::new(move |app: &mut App, r: Result<Shot, String>| match r {
            Ok(shot) => frame(app, &m, shot),
            Err(e) => {
                if let Some(t) = app.core.agents.thumbs.list.iter_mut().find(|t| t.mon == m) {
                    t.stream = None;
                }
                eprintln!("luneod: agent picture {m}: {e}");
            }
        }),
    );
    match r {
        Ok(id) => {
            if let Some(t) = app.core.agents.thumbs.list.iter_mut().find(|t| t.mon == mon) {
                t.stream = Some(id);
            }
        }
        Err(e) => eprintln!("luneod: agent picture {mon}: {e}"),
    }
}

fn frame(app: &mut App, mon: &str, shot: Shot) {
    let Some(t) = app.core.agents.thumbs.list.iter_mut().find(|t| t.mon == mon) else { return };
    let due = t.last.is_none_or(|l| l.elapsed() >= GAP);
    if !due {
        // The newest frame waits for the gap's end.
        let left = GAP.saturating_sub(t.last.map_or(Duration::ZERO, |l| l.elapsed()));
        t.pending = Some(shot);
        if !t.timer {
            t.timer = true;
            let m = mon.to_string();
            let _ = app.handle().insert_source(calloop::timer::Timer::from_duration(left), move |_, _, app: &mut App| {
                if let Some(t) = app.core.agents.thumbs.list.iter_mut().find(|t| t.mon == m) {
                    t.timer = false;
                    if let Some(s) = t.pending.take() {
                        show(app, &m, s);
                    }
                }
                calloop::timer::TimeoutAction::Drop
            });
        }
        return;
    }
    show(app, mon, shot);
}

/// Scales the frame into the thumbnail (fitted, the monitor's aspect kept) and repaints the card.
fn show(app: &mut App, mon: &str, shot: Shot) {
    let s = (PX.0 as f64 / shot.w.max(1) as f64).min(PX.1 as f64 / shot.h.max(1) as f64);
    let (w, h) = (((shot.w as f64 * s).round() as u32).max(1), ((shot.h as f64 * s).round() as u32).max(1));
    let small = crate::capture::agent::resample(&shot, w, h);
    let Some(t) = app.core.agents.thumbs.list.iter_mut().find(|t| t.mon == mon) else { return };
    t.last = Some(Instant::now());
    let key = t.key;
    let old = t.img.replace((small.w, small.h));
    let more = t.more.clone();
    if let Some((ow, oh)) = old
        && (ow, oh) != (small.w, small.h)
    {
        app.drop_image((key, ow, oh));
    }
    app.put_image((key, small.w, small.h), small.px);
    app.pin_image((key, small.w, small.h));
    for (w, h) in more {
        let px = crate::capture::agent::resample(&shot, w, h).px;
        app.put_image((key, w, h), px);
        app.pin_image((key, w, h));
    }
    if let Some(t) = app.core.agents.thumbs.list.iter_mut().find(|t| t.mon == mon) {
        t.shot = Some(shot);
    }
    if crate::card::is_open(app) {
        crate::card::refresh_soon(app);
    }
    // The Agents app's rows carry the picture: the first one rebuilds them, later ones repaint.
    if old.is_none() {
        crate::palette::agents_changed(app);
    } else {
        crate::pages::also(app, crate::palette::Mode::Agents, |app| crate::card::refresh_soon(app));
    }
}

/// The renderer asked for a picture of a session's monitor at another size: made from the newest
/// frame. Returns whether `key` is one of the pictures (none to serve yet included).
pub fn serve(app: &mut App, key: luneo_render::ImageKey) -> bool {
    let Some(t) = app.core.agents.thumbs.list.iter_mut().find(|t| t.key == key.0) else { return false };
    let Some(shot) = &t.shot else { return true };
    let px = crate::capture::agent::resample(shot, key.1, key.2).px;
    let size = (key.1, key.2);
    t.more.retain(|s| *s != size);
    t.more.push(size);
    // A resized app leaves sizes behind: keep the newest few.
    let old: Vec<(u32, u32)> = if t.more.len() > 3 { t.more.drain(..t.more.len() - 3).collect() } else { Vec::new() };
    for (w, h) in old {
        app.drop_image((key.0, w, h));
    }
    app.put_image(key, px);
    app.pin_image(key);
    if crate::card::is_open(app) {
        crate::card::refresh_soon(app);
    }
    crate::pages::also(app, crate::palette::Mode::Agents, |app| crate::card::refresh_soon(app));
    true
}

/// The picture of `mon` for painting: its image key and size in px.
pub fn image(app: &App, mon: &str) -> Option<(u64, u32, u32)> {
    let t = app.core.agents.thumbs.list.iter().find(|t| t.mon == mon)?;
    t.img.map(|(w, h)| (t.key, w, h))
}

/// For introspection: the streaming monitors and whether each has a picture.
pub fn state(app: &App) -> serde_json::Value {
    let live = app.core.agents.thumbs.live.as_ref().map(|l| serde_json::json!({ "monitor": l.mon, "rect": [l.rect.0, l.rect.1, l.rect.2, l.rect.3] }));
    serde_json::json!({
        "streams": app.core.agents.thumbs.list.iter().map(|t| serde_json::json!({
            "monitor": t.mon, "streaming": t.stream.is_some(), "picture": t.img.is_some(),
        })).collect::<Vec<_>>(),
        "live": live,
    })
}
