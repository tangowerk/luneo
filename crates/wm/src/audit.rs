//! Frame audit (LUNEO_WM_AUDIT=1, B-195): finds frames that show something wrong or nothing new.
//!
//! - Stale windows: a window drawn while its client hasn't committed the size luneo-wm last
//!   configured (the old buffer at a new place, as Super+F did before 1ad23ad). Each run of such
//!   frames is logged when it ends: frames, milliseconds, whether it moved meanwhile.
//! - Redraw causes: every `Wm::schedule_redraw` caller (file:line) with how many of the frames it
//!   asked for changed nothing (no damage: wasted work). Logged every 10 s while frames happen.
//!
//! Off: one cached env check per call. Single-threaded (the event loop), so a thread-local.

use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::Location;
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

use crate::state::Wm;

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUNEO_WM_AUDIT").is_some_and(|v| v != "0"))
}

#[derive(Default)]
struct Cause {
    frames: u32,
    empty: u32,
}

struct Stale {
    app_id: String,
    since: Instant,
    frames: u32,
    last_frame: u64,
    at: (i32, i32),
    moved: bool,
    shown: (i32, i32),
    target: (i32, i32),
}

#[derive(Default)]
struct Audit {
    /// Render passes so far (a window drawn on two outputs counts once per pass).
    frame: u64,
    /// Callers since the last render pass, and the ones the current pass answers.
    pending: Vec<&'static Location<'static>>,
    current: Vec<&'static Location<'static>>,
    /// Whether any output of the current pass drew something.
    changed: bool,
    outputs: u32,
    causes: HashMap<String, Cause>,
    /// Where each window was drawn in its last fresh frame.
    fresh_at: HashMap<u32, (i32, i32)>,
    stale: HashMap<u32, Stale>,
    since: Option<Instant>,
    last_end: Option<Instant>,
    passes: u32,
    empty_passes: u32,
}

thread_local! {
    static A: RefCell<Audit> = RefCell::new(Audit::default());
}

/// `Wm::schedule_redraw` was called from `at`.
pub fn asked(at: &'static Location<'static>) {
    A.with_borrow_mut(|a| {
        if !a.pending.contains(&at) {
            a.pending.push(at);
        }
    });
}

/// A render pass starts: it answers the callers so far.
pub fn begin() {
    A.with_borrow_mut(|a| {
        a.frame += 1;
        a.current = std::mem::take(&mut a.pending);
        a.changed = false;
        a.outputs = 0;
    });
}

/// One output of the pass rendered: `changed` false = no damage, nothing shown.
pub fn output_frame(changed: bool) {
    A.with_borrow_mut(|a| {
        a.changed |= changed;
        a.outputs += 1;
    });
}

/// A render pass ended (`backend::render`), or an output rendered on its own (DRM vblank).
/// Redraw causes are logged per burst (passes less than 700 ms apart), at most every 10 s.
pub fn end(wm: &Wm) {
    let line = A.with_borrow_mut(|a| {
        if a.outputs == 0 {
            return None;
        }
        let now = Instant::now();
        // A pass after a quiet gap: the burst before it is complete.
        let gap = a.last_end.is_some_and(|t| now - t > Duration::from_millis(700));
        let long = a.since.is_some_and(|t| now - t > Duration::from_secs(10));
        let line = if gap || long { flush(a) } else { None };
        let keys: Vec<String> = if a.current.is_empty() {
            vec!["(vblank/again)".into()]
        } else {
            a.current.iter().map(|l| format!("{}:{}", l.file().trim_start_matches("crates/wm/src/"), l.line())).collect()
        };
        for k in keys {
            let c = a.causes.entry(k).or_default();
            c.frames += 1;
            c.empty += u32::from(!a.changed);
        }
        a.passes += 1;
        a.empty_passes += u32::from(!a.changed);
        a.current.clear();
        a.outputs = 0;
        a.since.get_or_insert(now);
        a.last_end = Some(now);
        line
    });
    if let Some(line) = line {
        eprintln!("luneo-wm: audit {line}");
    }
    let _ = wm;
}

/// The burst so far as one log line, and a fresh count.
fn flush(a: &mut Audit) -> Option<String> {
    let since = a.since.take()?;
    let ms = a.last_end.map_or(0, |t| (t - since).as_millis());
    let mut v: Vec<(String, Cause)> = a.causes.drain().collect();
    v.sort_by(|x, y| y.1.empty.cmp(&x.1.empty).then(y.1.frames.cmp(&x.1.frames)));
    let parts: Vec<String> = v.iter().map(|(k, c)| format!("{k} {}/{}", c.empty, c.frames)).collect();
    let line = format!("burst {} frames ({} empty) in {ms} ms; causes empty/frames: {}", a.passes, a.empty_passes, parts.join(", "));
    a.passes = 0;
    a.empty_passes = 0;
    Some(line)
}

/// The size luneo-wm last configured and the one the client has committed (xdg toplevels).
fn sizes(window: &Window) -> Option<((i32, i32), (i32, i32))> {
    let t = window.toplevel()?;
    with_states(t.wl_surface(), |states| {
        let d = states.data_map.get::<XdgToplevelSurfaceData>()?.lock().ok()?;
        let target = d.current_server_state().size?;
        let shown = d.current.size?;
        Some(((target.w, target.h), (shown.w, shown.h)))
    })
}

/// The windows `output` draws in this pass: which of them show a size their client hasn't caught
/// up with.
pub fn windows(wm: &Wm, output: &Output) {
    let Some(out_geo) = wm.space.output_geometry(output) else { return };
    let mut done = Vec::new();
    A.with_borrow_mut(|a| {
        let frame = a.frame;
        for w in &wm.wins {
            let Some(loc) = wm.space.element_location(&w.window) else { continue };
            let Some(loc) = w.held().map_or(Some(loc), |h| h.loc) else { continue };
            let geo = w.window.geometry();
            if !smithay::utils::Rectangle::new(loc, geo.size).overlaps(out_geo) {
                continue;
            }
            let at = (loc.x, loc.y);
            let held = w.held().is_some();
            match sizes(&w.window) {
                Some((target, shown)) if target != shown && !held => {
                    let moved_from = a.fresh_at.get(&w.id).copied();
                    let s = a.stale.entry(w.id).or_insert_with(|| Stale {
                        app_id: w.app_id.clone(),
                        since: Instant::now(),
                        frames: 0,
                        last_frame: 0,
                        at,
                        moved: false,
                        shown,
                        target,
                    });
                    if s.last_frame != frame {
                        s.last_frame = frame;
                        s.frames += 1;
                    }
                    s.moved |= moved_from.is_some_and(|f| f != at) || s.at != at;
                    s.target = target;
                }
                _ => {
                    a.fresh_at.insert(w.id, at);
                    if let Some(s) = a.stale.remove(&w.id) {
                        done.push((w.id, s));
                    }
                }
            }
        }
    });
    for (id, s) in done {
        eprintln!(
            "luneo-wm: audit stale window {id} ({}) {} frame(s) {} ms{} shown {}x{} target {}x{}",
            s.app_id,
            s.frames,
            s.since.elapsed().as_millis(),
            if s.moved { " MOVED" } else { "" },
            s.shown.0,
            s.shown.1,
            s.target.0,
            s.target.1
        );
    }
}
