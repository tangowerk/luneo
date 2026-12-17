//! Window headers (R3, B-176; look of mockups/r6-header I1, KC 2026-12-17): a 44 px bar on each
//! tiled or floating window with the folder it works in, git, its notes, its agent, its workspace
//! and monitor, how long it is open and the window buttons. luneod draws each bar as a world
//! surface that luneo-wm keeps with its window (luneo_wm_v1 v19 set_header). `[look] header`
//! (wmconf) says where: "hidden" (default) lies over the window's top and luneo-wm shows it on
//! demand: a click on the window's grip, Super+H for all, the bar's hide button (show_headers,
//! v22, wm headers.rs); "always" sits above the window and takes its room. Bars are drawn only when what they show changes (and once a minute for the
//! time), never per frame.
//!
//! - folder.rs: the folder of each window (found, or picked by hand);
//! - git.rs: git facts per folder;
//! - draw.rs: one bar;
//! - drop.rs: the drop-down under a bar the pointer rests on.

pub mod draw;
pub mod drop;
pub mod folder;
pub mod git;
pub mod note;

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, Role, Spec};
use crate::panel::Hit;
use draw::{Bar, Btn, H};

#[derive(Default)]
pub struct State {
    /// Drawn bars by window id.
    items: HashMap<u32, Item>,
    soon: Option<RegistrationToken>,
    late: Option<RegistrationToken>,
    pub folders: folder::Folders,
    pub git: git::Cache,
    /// Super is held (luneo-wm v19 super_held): bars show their buttons.
    pub super_held: bool,
    /// The bar the pointer is on, and the button under it.
    pub hover: Option<(u32, Option<Btn>)>,
    pub drop: drop::State,
    /// The note being written (note.rs).
    pub note: Option<note::Edit>,
    /// When luneod first saw each window (the bar shows how long it is open).
    seen: HashMap<u32, Instant>,
    /// Repaints the bars when the minute they show turns.
    minute: Option<RegistrationToken>,
    runs: u64,
    run_us: u64,
    paints: u64,
}

struct Item {
    width: u32,
    sig: u64,
    bar: Bar,
}

fn st(app: &mut App) -> &mut State {
    &mut app.ui.header
}

fn role(id: u32) -> Role {
    Role::World(format!("hdr:{id}"))
}

fn id_of(role: &Role) -> Option<u32> {
    match role {
        Role::World(k) => k.strip_prefix("hdr:")?.parse().ok(),
        _ => None,
    }
}

/// luneo-wm draws headers (v19).
pub fn on(app: &App) -> bool {
    app.core.config.desktop.window_header
        && app.core.wm.wm.as_ref().is_some_and(|w| wayland_client::Proxy::version(w) >= 19)
}

/// The bars lie over their window's top and show on demand (`[look] header`, luneo-wm headers.rs;
/// "hover" is the old name of "hidden").
pub fn over(app: &App) -> bool {
    app.core.config.look.header != "always"
}

/// Something a bar shows may have changed: repaint soon (coalesced).
pub fn changed(app: &mut App) {
    if st(app).soon.is_some() {
        return;
    }
    let tok = app.handle().insert_source(Timer::from_duration(Duration::from_millis(30)), |_, _, app: &mut App| {
        st(app).soon = None;
        paint_all(app);
        TimeoutAction::Drop
    });
    st(app).soon = tok.ok();
}

/// Super went down or up (luneo-wm v19).
pub fn super_held(app: &mut App, held: bool) {
    if st(app).super_held != held {
        st(app).super_held = held;
        paint_all(app);
    }
}

/// Whether window `w` gets a bar: luneo-wm's rules (it shows none on fullscreen windows, games,
/// dialogs) and a place.
fn wants(w: &crate::wmc::Window) -> bool {
    w.workspace != 0 && !w.fullscreen && !w.minimized && !w.game && w.place.2 > 0 && w.place.3 > 0
}

fn hash<T: Hash>(v: &T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// What window `id`'s bar shows now (None: no such window).
pub fn bar_of(app: &mut App, id: u32) -> Option<(Bar, bool)> {
    let w = app.core.wm.windows.iter().find(|w| w.id == id)?.clone();
    let (folder, late) = folder::of(app, &w);
    let git = folder.as_ref().and_then(|f| git::of(app, f));
    let notes = folder.as_ref().map_or(0, |f| crate::wsnotes::notes_of(app, f).notes.len());
    let addr = format!("0x{id:x}");
    let agent = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str())).map(|s| s.phase);
    let app_name = app.ui.pal.apps.for_class(&w.app_id).map(|a| a.name.clone()).unwrap_or_else(|| w.app_id.clone());
    let bar = Bar {
        id,
        folder,
        git,
        notes,
        agent,
        app: app_name,
        title: w.title.clone(),
        focused: app.core.wm.focus.0 == id,
        buttons: app.ui.header.super_held,
        hide: over(app),
        ws: ws_label(app, w.workspace),
        since: draw::since_text(st(app).seen.entry(id).or_insert_with(Instant::now).elapsed().as_secs()),
    };
    Some((bar, late))
}

/// "DP-2 · 3": the monitor a workspace belongs to and its number there.
fn ws_label(app: &App, ws: u32) -> String {
    match app.core.wm.workspaces.iter().find(|w| w.id == ws) {
        Some(w) if w.home.starts_with("desc:") => format!("{}", w.slot),
        Some(w) => format!("{} · {}", w.home, w.slot),
        None => String::new(),
    }
}

/// Repaints the bars once a minute while there are any (their time open turns).
fn tick(app: &mut App) {
    if st(app).minute.is_some() || st(app).items.is_empty() {
        return;
    }
    let tok = app.handle().insert_source(Timer::from_duration(Duration::from_secs(60)), |_, _, app: &mut App| {
        st(app).minute = None;
        paint_all(app);
        TimeoutAction::Drop
    });
    st(app).minute = tok.ok();
}

/// Brings the bars up to date: creates, resizes, repaints and removes only what changed.
pub fn paint_all(app: &mut App) {
    let t0 = Instant::now();
    if !on(app) {
        let ids: Vec<u32> = st(app).items.keys().copied().collect();
        for id in ids {
            st(app).items.remove(&id);
            app.destroy(&role(id));
        }
        return;
    }
    let open: HashSet<u32> = app.core.wm.windows.iter().map(|w| w.id).collect();
    folder::retain(app, &open);
    st(app).seen.retain(|id, _| open.contains(id));
    let want: Vec<(u32, u32)> = app.core.wm.windows.iter().filter(|w| wants(w)).map(|w| (w.id, w.place.2 as u32)).collect();
    let gone: Vec<u32> = st(app).items.keys().filter(|id| !want.iter().any(|(w, _)| w == *id)).copied().collect();
    for id in gone {
        st(app).items.remove(&id);
        app.destroy(&role(id));
    }
    let mut late = false;
    for (id, width) in want {
        let Some((bar, l)) = bar_of(app, id) else { continue };
        late |= l;
        let r = role(id);
        let hot = st(app).hover.filter(|(h, _)| *h == id).and_then(|(_, b)| b);
        let sig = hash(&(&bar, hot, app.theme.name as u8));
        let fresh = app.world_shell(&r).is_none();
        let item = st(app).items.get(&id).map(|i| (i.width, i.sig));
        if fresh || item.is_none_or(|i| i.0 != width) {
            app.place(r.clone(), spec(width));
        }
        if fresh {
            st(app).items.remove(&id);
            let (Some(sh), Some(wm)) = (app.world_shell(&r), app.core.wm.wm.as_ref()) else { continue };
            wm.set_header(&sh.obj, id, H);
        }
        if item.is_some_and(|i| i.0 == width && i.1 == sig) && !fresh {
            continue;
        }
        let t = app.theme;
        let b2 = bar.clone();
        let drew = app.present(&r, |_, c, w, h| draw::paint(c, &t, &b2, w, h, hot));
        if drew {
            st(app).paints += 1;
            let rects: Vec<[f32; 4]> = vec![[0.0, 0.0, width as f32, H as f32]];
            app.set_input_rects(&r, &rects);
        }
        st(app).items.insert(id, Item { width, sig: if drew { sig } else { 0 }, bar });
    }
    if late && st(app).late.is_none() {
        let tok = app.handle().insert_source(Timer::from_duration(Duration::from_millis(2100)), |_, _, app: &mut App| {
            st(app).late = None;
            paint_all(app);
            TimeoutAction::Drop
        });
        st(app).late = tok.ok();
    }
    drop::refresh(app);
    tick(app);
    let s = st(app);
    s.runs += 1;
    s.run_us += t0.elapsed().as_micros() as u64;
}

fn spec(width: u32) -> Spec {
    Spec {
        layer: Layer::Bottom,
        anchor: Anchor::empty(),
        size: (width.max(1), H),
        margin: [0; 4],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: "luneo-header",
        output: None,
        tiny: false,
    }
}

/// A bar got its scale: draw it again.
pub fn redraw(app: &mut App, role: &Role) {
    if let Some(id) = id_of(role)
        && let Some(i) = st(app).items.get_mut(&id)
    {
        i.sig = 0;
        changed(app);
    }
}

/// The bar of window `id` as last drawn.
pub fn drawn(app: &App, id: u32) -> Option<&Bar> {
    app.ui.header.items.get(&id).map(|i| &i.bar)
}

fn set_hover(app: &mut App, h: Option<(u32, Option<Btn>)>) {
    if st(app).hover != h {
        st(app).hover = h;
        paint_all(app);
    }
}

/// Pointer on the bars: hover opens the drop-down, buttons run.
pub fn input(app: &mut App, ev: &Input) -> bool {
    if drop::input(app, ev) {
        return true;
    }
    let Some(role) = (match ev {
        Input::Enter(r) | Input::Leave(r) | Input::Motion(r, ..) | Input::Click(r, ..) | Input::RightClick(r, ..) => Some(r),
        Input::Release(r, ..) | Input::Scroll(r, _) => Some(r),
        _ => None,
    }) else {
        return false;
    };
    let Some(id) = id_of(role) else { return false };
    let at = |app: &App, x: f32, y: f32| app.hits(role).and_then(|h| h.at(x, y)).cloned();
    match ev {
        Input::Enter(_) => {
            set_hover(app, Some((id, None)));
            drop::hover(app, id, true);
        }
        Input::Motion(_, x, y) => {
            let b = match at(app, *x, *y) {
                Some(Hit::Header(_, b)) => Some(b),
                _ => None,
            };
            set_hover(app, Some((id, b)));
            drop::hover(app, id, true);
        }
        Input::Leave(_) => {
            if st(app).hover.is_some_and(|(h, _)| h == id) {
                set_hover(app, None);
            }
            drop::hover(app, id, false);
        }
        Input::Click(_, x, y) => {
            if let Some(Hit::Header(_, b)) = at(app, *x, *y) {
                drop::run(app, id, b);
            } else {
                drop::toggle(app, id);
            }
        }
        _ => {}
    }
    true
}

pub fn state(app: &App) -> Json {
    let s = &app.ui.header;
    let mut bars: Vec<Json> = s
        .items
        .iter()
        .map(|(id, i)| {
            json!({
                "window": format!("0x{id:x}"),
                "width": i.width,
                "folder": i.bar.folder,
                "git": i.bar.git.as_ref().map(|g| json!({ "branch": g.branch, "changed": g.changed, "ahead": g.ahead })),
                "notes": i.bar.notes,
                "agent": i.bar.agent.and_then(draw::agent_word),
                "focused": i.bar.focused,
                "buttons": i.bar.buttons,
                "ws": i.bar.ws,
                "since": i.bar.since,
            })
        })
        .collect();
    bars.sort_by(|a, b| a["window"].as_str().cmp(&b["window"].as_str()));
    json!({
        "on": on(app),
        "bars": bars,
        "super_held": s.super_held,
        "hover": s.hover.map(|(id, b)| json!({ "window": format!("0x{id:x}"), "button": b.map(|b| format!("{b:?}")) })),
        "drop": drop::state(app),
        "manual": s.folders.manual.iter().map(|(id, d)| (format!("0x{id:x}"), d.clone())).collect::<HashMap<_, _>>(),
        "runs": s.runs,
        "run_ms": s.run_us / 1000,
        "paints": s.paints,
        "folder_looks": s.folders.looks,
        "git_reads": s.git.reads,
        "luneod_commits": app.metrics.commits,
    })
}
