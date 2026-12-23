//! luneo's frame (B-199 step 1a; without a status line since 2026-12-20, mockups/frame-no-top): on
//! every monitor one column on the left, a layer surface with an exclusive zone, so apps keep out of
//! it and get the full height. Top: clock and date, the agent sessions' dots; then the app list (every open app with its identity, a coding agent's
//! state as a dot on its tile, a close control under the pointer, the browser controls under the
//! browser app in front); bottom: room for the agent and recording pills, music and the status chips.
//!
//! Drawn only when what they show changes: the modules that own the data call [`touch`], which
//! compares each surface's view with the one drawn last at the next idle moment. The clock ticks
//! once a minute.
//!
//! Step 1b (the stage): the list is luneo-wm's app list in place order (v28 apps); a click shows
//! the app on the monitor whose list was clicked (fetched from another one, or brought back when
//! hidden). luneod tells luneo-wm each app's identity (`key_of`), by which it keeps the places.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Rgba};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, Role, Spec};
use crate::palette::Mode;
use crate::theme::Theme;
use crate::panel::{self, Hit, Hits};

/// Width of the app list; on monitors narrower than [`SMALL_BELOW`] the small one.
const LIST_W: u32 = 244;
const LIST_W_SMALL: u32 = 170;
const SMALL_BELOW: f32 = 1600.0;
/// App list geometry.
const PAD: f32 = 10.0;
const ROW_H: f32 = 42.0;
const ROW_GAP: f32 = 2.0;
const TILE: f32 = 30.0;
/// Status chips (bottom of the column).
const CHIP_H: f32 = 26.0;
const CHIP_GAP: f32 = 5.0;
/// Clock row, agent dots row, the browser block's rows.
const CLOCK_H: f32 = 34.0;
const DOTS_H: f32 = 18.0;
pub(crate) const WEB_ROW: f32 = 26.0;
/// Gap between the pills and what is above or below them.
const PILL_GAP: f32 = 8.0;

const I_PLAY: &str = "\u{f04b}";
const I_PAUSE: &str = "\u{f04c}";
const I_PREV: &str = "\u{f04ae}";
const I_NEXT: &str = "\u{f04ad}";
const I_BELL: &str = "\u{f009a}";
const I_NOTE: &str = "\u{f039e}";
/// A note or checklist line under the focused app (B-199 S4).
const NOTE_H: f32 = 20.0;
/// A background app's menu reaches up to here.
const MENU_TOP: f32 = PAD + CLOCK_H + 4.0;
/// Notes and checklist items shown under the focused app (the rest: count, search).
const NOTES_MAX: usize = 3;
const ITEMS_MAX: usize = 5;

/// Monogram colours for apps without an icon (picked by the name's hash).
const MONO: [u32; 8] = [0xe68e0d, 0x7fb069, 0x6fa8dc, 0xc678dd, 0xe06c75, 0x56b6c2, 0xd19a66, 0x98c379];

#[derive(Default)]
pub struct State {
    /// The identity luneo-wm was told per app (set_app_key).
    keys: HashMap<u32, String>,
    /// When luneod first saw each app (a terminal's folder settles only after its shell started).
    born: HashMap<u32, std::time::Instant>,
    /// A later look at identities is due (send_keys).
    keys_due: bool,
    /// Fingerprint of the view each surface showed last.
    drawn: HashMap<Role, u64>,
    /// A comparison waits for the next idle moment.
    due: bool,
    clock: Option<RegistrationToken>,
    /// App list scroll per output (logical px).
    scroll: HashMap<String, f32>,
    /// Height the unfolded notes add to each output's list (scroll range).
    extra: HashMap<String, f32>,
    /// The coding agent running in each terminal window, looked up at most every few seconds.
    agent_in: HashMap<u32, (std::time::Instant, Option<&'static crate::optional::Agent>)>,
    /// Per output: the app list's visible range (top, bottom) and the bottom block's height.
    lists: HashMap<String, (f32, f32)>,
    bottoms: HashMap<String, f32>,
    /// The app entry under the pointer per output (its close control shows).
    hover: HashMap<String, u32>,
    /// While an agent waits for the user its dots blink (the author): the timer and the phase.
    blink: Option<RegistrationToken>,
    blink_off: bool,
}

/// What a click on the frame means.
#[derive(Clone, Debug, PartialEq)]
pub enum FHit {
    Clock,
    /// A status chip: audio, network, bluetooth, battery, notify.
    Chip(&'static str),
    Music,
    MusicPlay,
    MusicPrev,
    MusicNext,
    /// The agent sessions' dots: the Agents app.
    Agents,
    /// Postponed approval questions (B-215): bring them back now.
    Question,
    /// An app (window id).
    App(u32),
    /// The close control on an app's entry (window id).
    Close(u32),
    /// The picture-in-picture control or mark on an app's entry (window id): toggles its PiP.
    Pip(u32),
    /// A note under the focused app (window id, note id; None: a new one).
    Note(u32, Option<u64>),
    /// The browser controls under the browser app's entry (B-199 step 4b).
    WebBack(u32),
    WebForward(u32),
    WebReload(u32),
    WebAddress(u32),
    WebStar(u32),
    /// A website app's tab rows (B-217): a tab (its luneo-wm window), its ×, "+ New tab" and
    /// "+ N more" (the app's shown window).
    WebTab(u32),
    WebTabClose(u32),
    WebNewTab(u32),
    WebMore(u32),
    /// A tab row's menu (right-click, B-217 step 2): "Open as own app", "Close".
    TabOwn(u32),
    TabMenuClose(u32),
    /// The clipboard card (B-218): edit; its hover button.
    Clip,
    ClipAct,
    /// Its foot: copy / paste in the window that has the keyboard.
    ClipCopy,
    ClipPaste,
    /// A background app (crate::tray), "+ N more" of them; its open menu: the box, back, an entry.
    Tray(u32),
    TrayMore,
    TrayMenu,
    TrayBack,
    TrayEntry(i32),
}

/// Whether an app shows, and where.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Seen {
    Hidden,
    /// On a shown workspace of another monitor.
    Elsewhere,
    Here,
    /// Here, with the keyboard.
    Focused,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct AppView {
    id: u32,
    name: String,
    sub: String,
    icon: Option<String>,
    seen: Seen,
    /// Its agent asks something.
    needs: bool,
    /// The coding agent in it: busy, idle or waiting for the user (a dot on its tile).
    agent: Option<Dot>,
    /// A waiting agent's dot in its dark blink phase.
    dim: bool,
    /// The pointer is over its entry: the close control shows.
    hover: bool,
    /// It has a picture-in-picture (crate::pip): a mark on its entry.
    pip: bool,
    /// It can have one (crate::pip::can): the control shows on hover.
    pip_ok: bool,
    /// The browser app this monitor shows in front: its controls hang under its entry.
    web: Option<WebView>,
    /// Its notes (id, text) and checklist (title, items), by its identity (B-199 S4).
    notes: Vec<(u64, String)>,
    list: Option<(String, Vec<String>)>,
    /// A drag over the list marks where it goes (B-217 step 2).
    mark: Option<Mark>,
}

/// Where a dragged app or tab row goes, on an entry of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Mark {
    /// It joins this website app's tabs.
    Join,
    /// An app of its own before / after this entry.
    Before,
    After,
}

impl AppView {
    /// Lines unfolded under the entry: the focused app's notes and checklist, "+ note".
    fn unfolded(&self) -> usize {
        if self.seen != Seen::Focused || self.notes.is_empty() && self.list.is_none() {
            return 0;
        }
        let list = self.list.as_ref().map_or(0, |(_, i)| 1 + i.len().min(ITEMS_MAX));
        self.notes.len().min(NOTES_MAX) + list + 1
    }

    fn height(&self) -> f32 {
        let web = self.web.as_ref().map_or(0.0, |v| web_h(v) + 4.0);
        ROW_H + web + self.unfolded() as f32 * NOTE_H + if self.unfolded() > 0 { 6.0 } else { 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ChipView {
    key: &'static str,
    glyph: String,
    text: String,
    off: bool,
    bad: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MusicView {
    title: String,
    artist: String,
    playing: bool,
    cover: Option<u64>,
    /// Progress in steps of 1/240 (about a pixel of the line: the frame repaints only when it moves).
    prog: Option<u16>,
}

/// One agent session's dot in the frame (B-189).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Dot {
    Waits,
    Works,
    /// Done, a background job still runs: blinks green.
    Bg,
    Done,
    Other,
}

/// The browser app a monitor shows in front: its controls and address under its entry in the list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct WebView {
    win: u32,
    host: String,
    /// The rest of the address after the host (path, query).
    rest: String,
    /// https (Some(true)), http (Some(false)), else no lock.
    secure: Option<bool>,
    loading: bool,
    /// The page is bookmarked (the star is filled).
    marked: bool,
    /// The app's tabs (B-217; empty: one tab), at most TABS_SHOWN, and how many more it has.
    tabs: Vec<TabRow>,
    more: usize,
    /// A tab row dragged (crate::tabdrag): the tab and where it would go.
    drag: Option<(u32, Option<crate::tabdrag::Target>)>,
    /// The tab whose menu is open.
    menu: Option<u32>,
}

/// A tab row in the browser block (B-217, mockups/browser-tabs variant A).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TabRow {
    win: u32,
    title: String,
    icon: Option<String>,
    /// The tab's site (the tile's letter without an icon).
    site: String,
    on: bool,
    loading: bool,
    audible: bool,
}

/// Tab rows shown in the browser block; more: "+ N more" (the address popup lists them all).
const TABS_SHOWN: usize = 6;
const TAB_H: f32 = 22.0;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TopView {
    time: String,
    date: String,
    chips: Vec<ChipView>,
    music: Option<MusicView>,
    /// Agent sessions, waiting ones first.
    agents: Vec<Dot>,
    /// Waiting dots in their dark blink phase.
    dim: bool,
    small: bool,
    /// Postponed approval questions (B-215): how many and when the first comes back (HH:MM).
    question: Option<(usize, String)>,
    /// The clipboard's content (B-218).
    clip: Option<crate::clipcard::View>,
}

/// Outputs that get a frame: The author's monitors (no agent test monitors) without a fullscreen window
/// (a real fullscreen app gets the whole monitor, Q7).
fn outputs(app: &App) -> Vec<String> {
    app.user_output_names().into_iter().filter(|o| !crate::wmc::fullscreen_on(&app.core.wm, o)).collect()
}

fn small(app: &App, output: &str) -> bool {
    app.output_size(Some(output)).is_some_and(|(w, _)| w < SMALL_BELOW)
}

/// Creates / removes the frame's surfaces to match monitors, config and fullscreen windows.
pub fn sync(app: &mut App) {
    let outs = outputs(app);
    for r in app.roles() {
        if let Role::FrameList(o) = &r
            && !outs.contains(o)
        {
            app.destroy(&r);
            app.ui.frame.drawn.remove(&r);
            app.ui.frame.bottoms.remove(o);
        }
    }
    for o in &outs {
        let list = Role::FrameList(o.clone());
        let lw = list_w(app, o);
        let spec = Spec {
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT,
            size: (lw, 0),
            margin: [0; 4],
            keyboard: KeyboardInteractivity::None,
            input: true,
            namespace: "luneo-frame",
            output: Some(o.clone()),
            tiny: false,
        };
        app.place(list.clone(), spec);
        app.set_exclusive_zone(&list, lw as i32);
    }
    clock_timer(app, !outs.is_empty());
    touch(app);
}

fn list_w(app: &App, output: &str) -> u32 {
    if small(app, output) { LIST_W_SMALL } else { LIST_W }
}

/// The window model changed: fullscreen windows take the frame away, and the list follows.
pub fn wm_changed(app: &mut App) {
    send_keys(app);
    let want = outputs(app);
    let have: Vec<String> = app.roles().into_iter().filter_map(|r| if let Role::FrameList(o) = r { Some(o) } else { None }).collect();
    if want.len() != have.len() || want.iter().any(|o| !have.contains(o)) {
        sync(app);
    } else {
        touch(app);
    }
}

/// Something the frame shows may have changed: compared and drawn at the next idle moment.
pub fn touch(app: &mut App) {
    if app.ui.frame.due || !app.roles().iter().any(|r| matches!(r, Role::FrameList(_))) {
        return;
    }
    app.ui.frame.due = true;
    app.handle().insert_idle(|app| {
        app.ui.frame.due = false;
        refresh(app);
    });
}

/// Images arrived (app glyphs drawn as monograms meanwhile): everything again.
pub fn images_loaded(app: &mut App) {
    theme_changed(app);
}

/// Theme switched: everything again.
pub fn theme_changed(app: &mut App) {
    app.ui.frame.drawn.clear();
    touch(app);
}

/// Repaint after configure / scale change.
pub fn redraw(app: &mut App, role: &Role) {
    app.ui.frame.drawn.remove(role);
    draw(app, role);
}

fn refresh(app: &mut App) {
    use crate::agents::Phase;
    let waiting = app.core.agents.list.iter().any(|s| matches!(s.phase, Phase::NeedsYou | Phase::Background));
    sync_blink(app, waiting);
    for r in app.roles() {
        if matches!(r, Role::FrameList(_)) {
            draw(app, &r);
        }
    }
    crate::pip::agents_changed(app);
}

fn clock_timer(app: &mut App, on: bool) {
    if !on {
        if let Some(t) = app.ui.frame.clock.take() {
            app.handle().remove(t);
        }
        return;
    }
    if app.ui.frame.clock.is_some() {
        return;
    }
    let next = || Duration::from_secs((60 - crate::status::clock().1.min(59)) as u64) + Duration::from_millis(50);
    app.ui.frame.clock = app
        .handle()
        .insert_source(Timer::from_duration(next()), move |_, _, app: &mut App| {
            touch(app);
            TimeoutAction::ToDuration(next())
        })
        .ok();
}

fn fingerprint(v: &impl Hash, t: &Theme, size: Option<(u32, u32)>, extra: u32) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    format!("{:?}", t.name).hash(&mut h);
    size.hash(&mut h);
    extra.hash(&mut h);
    h.finish()
}

fn draw(app: &mut App, role: &Role) {
    if !app.is_mapped(role) && app.surface_size(role).is_none_or(|s| s.0 == 0) {
        return;
    }
    let Role::FrameList(o) = role else { return };
    let o = o.clone();
    let t = app.theme;
    let mut top = top_view(app, &o);
    top.clip = crate::clipcard::view(app, &o);
    let mut v = list_view(app, &o);
    let (w, h) = app.surface_size(role).map_or((list_w(app, &o) as f32, 0.0), |s| (s.0 as f32, s.1 as f32));
    let pills = pills_h(app, &o);
    let mut tray = crate::tray::view(app, &o);
    let mut lay = app.measure(1.0, |_, c| layout(c, &t, &top, w, h, pills));
    // The background apps between the list and the pills.
    lay.list_bottom -= tray.as_mut().map_or(0.0, |v| crate::tray::height(v, lay.list_bottom - lay.list_top));
    fit_tabs(&mut v, lay.list_bottom - lay.list_top);
    let extra: f32 = v.iter().map(|a| a.height() - ROW_H).sum();
    app.ui.frame.extra.insert(o.clone(), extra);
    app.ui.frame.lists.insert(o.clone(), (lay.list_top, lay.list_bottom));
    let bottom = h - lay.bottom_top;
    let moved = app.ui.frame.bottoms.insert(o.clone(), bottom).is_none_or(|b| (b - bottom).abs() > 0.5);
    let scroll = app.ui.frame.scroll.get(&o).copied().unwrap_or(0.0);
    let fp = fingerprint(&(&top, &v, &tray), &t, app.surface_size(role), scroll.to_bits() ^ pills.to_bits());
    if app.ui.frame.drawn.get(role) != Some(&fp) {
        let compact = small(app, &o);
        if app.present(role, move |app, c, w, h| {
            let mut hits = paint_col(app, c, &t, &top, &v, &lay, compact, scroll, w, h);
            if let Some(v) = &tray {
                crate::tray::paint(app, c, &t, v, PAD, lay.list_bottom, w - 2.0 * PAD, &mut hits);
                crate::tray::paint_menu(c, &t, v, w, MENU_TOP, lay.bottom_top, &mut hits);
            }
            hits
        }) {
            app.ui.frame.drawn.insert(role.clone(), fp);
        }
    }
    // The pills sit on the bottom block: they follow it.
    if moved {
        crate::capture::frame_moved(app);
    }
}

/// Where a pill of height `h` goes in output `o`'s column, `above` logical px over the lowest
/// pill slot: (x, y, w) in the output's logical coordinates. None: no column there.
pub fn pill_slot(app: &App, o: &str, h: f32, above: f32) -> Option<(f32, f32, f32)> {
    let r = Role::FrameList(o.to_string());
    if !app.surface_shown(&r) {
        return None;
    }
    let (w, oh) = app.surface_size(&r).map(|s| (s.0 as f32, s.1 as f32))?;
    let bottom = app.ui.frame.bottoms.get(o).copied()?;
    Some((PAD, oh - bottom - PILL_GAP - above - h, w - 2.0 * PAD))
}

/// Height the pills on output `o` take in its column (with their gaps).
fn pills_h(app: &App, o: &str) -> f32 {
    app.roles()
        .iter()
        .filter(|r| matches!(r, Role::AgentPill(x) | Role::RecPill(x) if x == o) && app.is_mapped(r))
        .filter_map(|r| app.surface_size(r))
        .map(|s| s.1 as f32 + PILL_GAP)
        .sum()
}

/// A pill came, went or changed size: the list makes room.
pub fn pills_changed(app: &mut App) {
    touch(app);
}

/// Where the column's parts lie (logical px).
#[derive(Clone, Debug)]
struct Layout {
    dots_y: Option<f32>,
    sec_y: f32,
    list_top: f32,
    list_bottom: f32,
    /// The separator above the bottom block.
    bottom_top: f32,
    music_y: Option<f32>,
    clip_y: Option<f32>,
    question_y: Option<f32>,
    /// Status chips: (index, x, y, w).
    chips: Vec<(usize, f32, f32, f32)>,
}

fn layout(c: &mut Canvas, t: &Theme, v: &TopView, w: f32, h: f32, pills: f32) -> Layout {
    let inner = w - 2.0 * PAD;
    let mut y = PAD + CLOCK_H + 4.0;
    let dots_y = (!v.agents.is_empty()).then(|| {
        let at = y;
        y += DOTS_H + 6.0;
        at
    });
    let sec_y = y + 8.0;
    let list_top = sec_y + 12.0;
    // Bottom up: chips in rows, music, the separator.
    let mut rows: Vec<Vec<(usize, f32)>> = vec![Vec::new()];
    let mut used = 0.0;
    if v.small {
        // Two fixed rows on a narrow column (the author): levels (audio, battery, a download) on top,
        // connections and notifications below; each row split evenly.
        let first = |k: &str| matches!(k, "audio" | "battery" | "download" | "menu");
        rows = [true, false]
            .iter()
            .map(|&top| {
                let ix: Vec<usize> = v.chips.iter().enumerate().filter(|(_, c)| first(c.key) == top).map(|(i, _)| i).collect();
                let n = ix.len().max(1) as f32;
                let cw = (inner - CHIP_GAP * (n - 1.0)) / n;
                ix.into_iter().map(|i| (i, cw)).collect()
            })
            .collect();
    }
    for (i, ch) in v.chips.iter().enumerate().filter(|_| !v.small) {
        let cw = chip_w(c, t, ch, inner);
        let row = rows.last_mut().expect("one");
        if !row.is_empty() && used + CHIP_GAP + cw > inner {
            rows.push(vec![(i, cw)]);
            used = cw;
        } else {
            used += if row.is_empty() { cw } else { CHIP_GAP + cw };
            row.push((i, cw));
        }
    }
    rows.retain(|r| !r.is_empty());
    let n = rows.len() as f32;
    let chips_h = if rows.is_empty() { 0.0 } else { n * CHIP_H + (n - 1.0) * CHIP_GAP };
    let mut b = h - PAD - chips_h;
    let mut chips = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        let ry = b + ri as f32 * (CHIP_H + CHIP_GAP);
        // A row's chips share its width (a full row looks even); a single short chip keeps its size.
        let sum: f32 = row.iter().map(|(_, w)| *w).sum::<f32>() + CHIP_GAP * (row.len() as f32 - 1.0);
        let stretch = if row.len() > 1 || rows.len() > 1 { (inner - sum) / row.len() as f32 } else { 0.0 };
        let mut x = PAD;
        for (i, cw) in row {
            let cw = cw + stretch.max(0.0);
            chips.push((*i, x, ry, cw));
            x += cw + CHIP_GAP;
        }
    }
    let music_y = v.music.as_ref().map(|_| {
        b -= music_h(v.small) + 8.0;
        b
    });
    let clip_y = v.clip.as_ref().map(|cv| {
        b -= crate::clipcard::height(c, t, cv, inner) + 8.0;
        b
    });
    let question_y = v.question.as_ref().map(|_| {
        b -= QUESTION_H + 8.0;
        b
    });
    let bottom_top = b - 8.0;
    let list_bottom = (bottom_top - pills - if pills > 0.0 { 0.0 } else { 4.0 }).max(list_top);
    Layout { dots_y, sec_y, list_top, list_bottom, bottom_top, music_y, clip_y, question_y, chips }
}

/// Fewer tab rows while the list is taller than its room: the rows farthest from the shown tab
/// go first into "+ N more", the shown one stays (os-tester B1, 1280×800 with nine apps).
fn fit_tabs(v: &mut [AppView], avail: f32) {
    let total = |v: &[AppView]| v.iter().map(|a| a.height() + ROW_GAP).sum::<f32>() - ROW_GAP;
    while total(v) > avail {
        let Some(wv) = v.iter_mut().filter_map(|a| a.web.as_mut()).find(|w| w.tabs.len() > 1) else { return };
        let on = wv.tabs.iter().position(|r| r.on).unwrap_or(0);
        let far = (0..wv.tabs.len()).max_by_key(|i| i.abs_diff(on)).unwrap_or(0);
        wv.tabs.remove(far);
        wv.more += 1;
    }
}

fn web_h(v: &WebView) -> f32 {
    let base = 8.0 + WEB_ROW + 6.0 + WEB_ROW + 8.0;
    if v.tabs.is_empty() {
        return base;
    }
    // The tabs, "+ N more", "+ New tab".
    base + 2.0 + (v.tabs.len() + usize::from(v.more > 0) + 1) as f32 * TAB_H
}

/// The "question waiting" row (B-215).
const QUESTION_H: f32 = 30.0;

fn music_h(small: bool) -> f32 {
    if small { 26.0 } else { 34.0 }
}

// ---------------------------------------------------------------------------------------------
// Views

fn top_view(app: &App, output: &str) -> TopView {
    let (s, _) = crate::status::clock();
    let (date, time) = s.rsplit_once("  ").map_or((String::new(), s.clone()), |(d, t)| (d.to_string(), t.to_string()));
    let small = small(app, output);
    let mut chips = Vec::new();
    let chip = |key, glyph: &str, text: String, off, bad| ChipView { key, glyph: glyph.to_string(), text, off, bad };
    if let Some(l) = app.core.audio.as_ref().and_then(|a| a.level(crate::audio::Target::Output)) {
        chips.push(if l.muted { chip("audio", "\u{f0581}", "muted".into(), true, false) } else { chip("audio", "\u{f057e}", format!("{} %", l.percent), false, false) });
    }
    {
        let wifi_off = app.core.network.as_ref().is_some_and(|n| n.radio.iface.is_some() && !n.radio.enabled);
        let (g, text, bad, _vpn) = panel::net_chip(app.core.sysbus.as_ref().map(|s| &s.state), wifi_off);
        chips.push(chip("network", g, text, false, bad));
        if let Some(b) = app.core.bluetooth.as_ref() {
            let powered = b.adapter.as_ref().is_some_and(|a| a.powered);
            match (powered, b.devices.iter().find(|d| d.connected)) {
                (true, Some(d)) => chips.push(chip("bluetooth", "\u{f00b1}", d.name.clone(), false, false)),
                (true, None) => chips.push(chip("bluetooth", "\u{f00af}", "on".into(), false, false)),
                (false, _) => chips.push(chip("bluetooth", "\u{f00b2}", "off".into(), true, false)),
            }
        }
    }
    if let Some(b) = app.core.sysbus.as_ref().and_then(|s| s.state.battery.as_ref()) {
        let low = !b.plugged && b.percent <= 15;
        chips.push(chip("battery", &panel::battery_icon(b.percent, b.charging), format!("{} %", b.percent), false, low));
    }
    // Browser downloads: running ones with their progress, a finished one for a minute.
    let ds = crate::browser::pages::shown_downloads(app);
    if !ds.is_empty() {
        let running: Vec<_> = ds.iter().filter(|d| d.running()).collect();
        let bad = ds.iter().any(|d| d.state == "interrupted");
        let ch = if running.is_empty() {
            let last = ds.iter().max_by_key(|d| d.id).expect("one");
            let g = if bad { "\u{f071}" } else { "\u{f00c}" };
            chip("download", g, panel_short(last.name(), 22), false, bad)
        } else {
            let (got, all): (u64, u64) = running.iter().fold((0, 0), |a, d| (a.0 + d.received, a.1 + d.total));
            let pct = if all > 0 { format!(" {} %", got * 100 / all) } else { String::new() };
            let what = if running.len() == 1 { panel_short(running[0].name(), 22) } else { format!("{} downloads", running.len()) };
            chip("download", "\u{f019}", format!("{what}{pct}"), false, false)
        };
        chips.push(ch);
    }
    let n = crate::ui::feed(app).len();
    if n > 0 {
        chips.push(chip("notify", I_BELL, n.to_string(), false, false));
    }
    // Lock, log out, restart, shut down and the switches (do not disturb, stay awake, nightlight):
    // the System menu (B-208: the panel has no System box any more).
    chips.push(chip("menu", "\u{f011}", "Power".into(), false, false));
    let prog = crate::media::progress(app).filter(|p| p.length > 0.0).map(|p| ((p.position / p.length).clamp(0.0, 1.0) * 240.0) as u16);
    let music = crate::media::view(app).map(|m| MusicView { title: m.title, artist: m.artist, playing: m.playing, cover: m.cover, prog });
    use crate::agents::Phase;
    let mut agents: Vec<Dot> = app
        .core
        .agents
        .list
        .iter()
        .map(|s| match s.phase {
            Phase::NeedsYou => Dot::Waits,
            Phase::Working => Dot::Works,
            Phase::Done => Dot::Done,
            Phase::Background => Dot::Bg,
            Phase::Other => Dot::Other,
        })
        .collect();
    agents.sort_by_key(|d| *d as u8);
    let dim = app.ui.frame.blink_off && agents.iter().any(|d| d.blinks());
    let question = crate::approve::waiting(app)
        .map(|(n, at)| (n, crate::approve::hhmm_in(at.saturating_duration_since(std::time::Instant::now()))));
    TopView { time, date, chips, music, agents, dim, small, question, clip: None }
}

/// `s` cut to `n` characters with an ellipsis.
fn panel_short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n - 1).collect();
    out.push('…');
    out
}

/// The app a monitor shows in front: the focused one when it is there, else its first tile.
fn front_app(app: &App, output: &str) -> Option<u32> {
    let st = &app.core.wm;
    let tiles = crate::wmc::tiles(st, output);
    let f = st.focus.0;
    if tiles.contains(&f) {
        return Some(f);
    }
    tiles.first().copied()
}

fn web_view(app: &App, output: &str) -> Option<WebView> {
    let id = front_app(app, output)?;
    let w = crate::wmc::window(&app.core.wm, id)?;
    if !crate::browser::is_browser(app, w) {
        return None;
    }
    let (_, t) = crate::browser::tab_of(app, id)?;
    let (scheme, rest) = t.url.split_once("://").unwrap_or(("", t.url.as_str()));
    let (host, path) = rest.find(['/', '?', '#']).map_or((rest, ""), |i| rest.split_at(i));
    let secure = match scheme {
        "https" => Some(true),
        "http" => Some(false),
        _ => None,
    };
    let host = if scheme == "file" { "file".to_string() } else { host.strip_prefix("www.").unwrap_or(host).to_string() };
    let rest = if path == "/" { String::new() } else { path.to_string() };
    let marked = crate::browser::pages::marked(app, &t.url);
    let all = crate::browser::tabs_of(app, id);
    let mut tabs: Vec<TabRow> = Vec::new();
    if all.len() > 1 {
        // The rows around the shown tab when there are more than fit.
        let at = all.iter().position(|(_, w)| *w == Some(id)).unwrap_or(0);
        let start = at.saturating_sub(TABS_SHOWN - 1).min(all.len().saturating_sub(TABS_SHOWN));
        for (_, w) in all.iter().skip(start).take(TABS_SHOWN) {
            let Some(w) = *w else { continue };
            let Some((_, tt)) = crate::browser::tab_of(app, w) else { continue };
            let icon = crate::browser::pages::icon_path(app, &tt.url).map(|p| p.to_string_lossy().into_owned());
            let site = crate::browser::host(&tt.url).to_string();
            let title = if tt.title.trim().is_empty() { site.clone() } else { tt.title.clone() };
            tabs.push(TabRow { win: w, title, icon, site, on: w == id, loading: tt.loading, audible: tt.audible });
        }
    }
    let more = if tabs.is_empty() { 0 } else { all.len() - tabs.len() };
    let drag = crate::tabdrag::view(app, output);
    let menu = crate::tabdrag::menu(app, output).filter(|m| tabs.iter().any(|r| r.win == *m));
    Some(WebView { win: id, host, rest, secure, loading: t.loading, marked, tabs, more, drag, menu })
}

/// A window's name in the list (its identity, Q22): a terminal by the project it works in, else
/// the app's own name; the title goes small below.
pub(crate) fn identity(app: &mut App, w: &crate::wmc::Window) -> (String, String, Option<String>) {
    if let Some(id) = crate::pages::identity(w) {
        return id;
    }
    // A test monitor's mirror: named by its monitor.
    if w.app_id == crate::capture::preview::MIRROR_ID {
        return ("Test monitor".to_string(), format!("mirror of {}", w.title), Some("\u{f06a9}".into()));
    }
    if let Some(id) = crate::browser::identity(app, w) {
        return id;
    }
    // Nothing else reads the desktop entries before the panel opens: the tiles were letters till then.
    if app.ui.pal.apps.apps.is_empty() {
        app.ui.pal.apps.refresh();
    }
    let entry = app.ui.pal.apps.for_class(&w.app_id).map(|e| (e.name.clone(), e.icon.clone()));
    // luneo's own tools have no desktop entry: an icon every theme has (os-tester 0.7.0 F7).
    let own = match w.app_id.as_str() {
        id => crate::optional::by_window(id).map(|m| m.glyph.clone()),
    };
    let icon = entry.as_ref().map(|e| e.1.clone()).filter(|i| !i.is_empty()).or(own).or_else(|| (!w.app_id.is_empty()).then(|| w.app_id.to_lowercase()));
    let program = entry.map(|e| e.0).filter(|n| !n.is_empty()).or_else(|| own_name(&w.app_id).map(String::from)).unwrap_or_else(|| if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() });
    // A coding agent's terminal wears the agent's mark (B-189; drawn by luneo, see agent_mark).
    let addr = crate::wmc::addr(w.id);
    let agent = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str())).map(|s| s.agent).or_else(|| {
        // Agents luneo doesn't follow yet: the program running in the terminal.
        if !TERMINALS.contains(&w.app_id.to_lowercase().as_str()) || w.pid <= 0 {
            return None;
        }
        let now = std::time::Instant::now();
        match app.ui.frame.agent_in.get(&w.id) {
            Some((at, a)) if now.duration_since(*at) < std::time::Duration::from_secs(3) => *a,
            _ => {
                let a = crate::agents::in_terminal(w.pid as i64);
                let alive: Vec<u32> = app.core.wm.windows.iter().map(|x| x.id).collect();
                app.ui.frame.agent_in.retain(|id, _| alive.contains(id));
                app.ui.frame.agent_in.insert(w.id, (now, a));
                a
            }
        }
    });
    let icon = agent.map(|a| format!("agent:{}", a.command())).or(icon);
    let terminal = TERMINALS.contains(&w.app_id.to_lowercase().as_str());
    if terminal && let (Some(dir), _) = crate::appinfo::folder::of(app, w) {
        let name = dir.trim_end_matches('/').rsplit('/').next().unwrap_or(&dir).to_string();
        return (name, w.title.clone(), icon);
    }
    let sub = if w.title == program { String::new() } else { w.title.clone() };
    (program, sub, icon)
}

/// The identity luneo-wm was told for app `id` (None: not yet, e.g. a terminal still settling).
pub fn key(app: &mut App, id: u32) -> Option<String> {
    if let Some(k) = app.ui.frame.keys.get(&id) {
        return Some(k.clone());
    }
    let w = app.core.wm.windows.iter().find(|w| w.id == id)?.clone();
    Some(key_of(app, &w)).filter(|k| !k.is_empty())
}

/// The identity luneo-wm was told for app `id`, without looking again.
pub fn told_key(app: &App, id: u32) -> Option<&str> {
    app.ui.frame.keys.get(&id).map(String::as_str)
}

/// An app's name as the list shows it (a terminal by its project).
pub fn name_of(app: &mut App, w: &crate::wmc::Window) -> String {
    identity(app, w).0
}

/// An app's identity for its place (B-199 S3): a terminal by its project folder, else the
/// program (its app id).
/// Tells luneo-wm app `id`'s identity now (a tab leaving its app takes one of its own at once, so
/// the place it is dropped at sticks).
pub fn set_key(app: &mut App, id: u32, key: &str) {
    crate::wmc::set_app_key(app, id, key);
    app.ui.frame.keys.insert(id, key.to_string());
}

fn key_of(app: &mut App, w: &crate::wmc::Window) -> String {
    if let Some(k) = crate::browser::place_key(app, w) {
        return k;
    }
    let id = w.app_id.to_lowercase();
    if TERMINALS.contains(&id.as_str())
        && let (Some(dir), _) = crate::appinfo::folder::of(app, w)
    {
        return format!("dir:{}", dir.trim_end_matches('/'));
    }
    if id.is_empty() { String::new() } else { format!("app:{id}") }
}

/// Terminals: named by the folder they work in.
const TERMINALS: [&str; 7] = ["kitty", "foot", "alacritty", "ghostty", "wezterm", "org.wezfurlong.wezterm", "com.mitchellh.ghostty"];

/// How long a new terminal's folder may still be its launcher's (no shell yet), and how often
/// identities are looked at again while one changes (folder::of looks at most every 2 s).
const SETTLE: Duration = Duration::from_millis(2500);

/// luneo-wm hears every app's identity once (again when it changes: a terminal's cd). A new
/// terminal's identity waits until its shell had time to start, so no passing folder takes a
/// place.
fn send_keys(app: &mut App) {
    let wins: Vec<crate::wmc::Window> =
        app.core.wm.apps.iter().filter_map(|id| app.core.wm.windows.iter().find(|w| w.id == *id)).cloned().collect();
    let live: Vec<u32> = wins.iter().map(|w| w.id).collect();
    app.ui.frame.keys.retain(|id, _| live.contains(id));
    app.ui.frame.born.retain(|id, _| live.contains(id));
    let now = std::time::Instant::now();
    let mut again = false;
    for w in &wins {
        let born = *app.ui.frame.born.entry(w.id).or_insert(now);
        if TERMINALS.contains(&w.app_id.to_lowercase().as_str()) {
            let (_, late) = crate::appinfo::folder::of(app, w);
            if late || now.duration_since(born) < SETTLE {
                again = true;
                if now.duration_since(born) < SETTLE {
                    continue;
                }
            }
        }
        let key = key_of(app, w);
        if key.is_empty() || app.ui.frame.keys.get(&w.id) == Some(&key) {
            continue;
        }
        crate::wmc::set_app_key(app, w.id, &key);
        app.ui.frame.keys.insert(w.id, key);
    }
    if again && !app.ui.frame.keys_due {
        app.ui.frame.keys_due = true;
        let _ = app.handle().insert_source(Timer::from_duration(SETTLE), |_, _, app: &mut App| {
            app.ui.frame.keys_due = false;
            send_keys(app);
            touch(app);
            TimeoutAction::Drop
        });
    }
}

fn list_view(app: &mut App, output: &str) -> Vec<AppView> {
    // luneo-wm's order (places); windows it lists that luneod hasn't heard of yet wait.
    let order = app.core.wm.apps.clone();
    let wins: Vec<crate::wmc::Window> =
        order.iter().filter_map(|id| app.core.wm.windows.iter().find(|w| w.id == *id && crate::pages::is_app_window(w))).cloned().collect();
    let focused = app.core.wm.focus.0;
    let web = web_view(app, output);
    let hover = app.ui.frame.hover.get(output).copied();
    // A drag's goal (B-217 step 2): a website app to join, or a place of its own.
    let drop = crate::tabdrag::view(app, output).and_then(|(_, t)| t);
    let join = match drop {
        Some(crate::tabdrag::Target::Join(a)) => Some(a),
        _ => crate::dualview::merging(app, output),
    };
    let mut out = Vec::new();
    for w in &wins {
        let ws = app.core.wm.workspaces.iter().find(|s| s.id == w.workspace);
        let shown = ws.is_some_and(|s| s.shown) && !w.hidden && w.workspace != 0;
        let seen = match ws {
            Some(s) if shown && s.output == output => {
                if w.id == focused { Seen::Focused } else { Seen::Here }
            }
            Some(_) if shown => Seen::Elsewhere,
            _ => Seen::Hidden,
        };
        let addr = crate::wmc::addr(w.id);
        let needs = app.core.agents.list.iter().any(|s| s.window.as_deref() == Some(addr.as_str()) && s.phase == crate::agents::Phase::NeedsYou);
        // Its agent's state: waiting beats busy beats idle (several sessions in one window).
        let agent = app
            .core
            .agents
            .list
            .iter()
            .filter(|s| s.window.as_deref() == Some(addr.as_str()))
            .map(|s| match s.phase {
                crate::agents::Phase::NeedsYou => Dot::Waits,
                crate::agents::Phase::Working => Dot::Works,
                crate::agents::Phase::Background => Dot::Bg,
                _ => Dot::Done,
            })
            .min_by_key(|d| *d as u8);
        let (name, sub, icon) = identity(app, w);
        let key = crate::appinfo::notes::app_key(app, w.id);
        let n = crate::appinfo::notes::notes_of(app, &key);
        let notes = n.notes.iter().map(|n| (n.id, n.text.lines().next().unwrap_or_default().to_string())).collect();
        let list = n.list.map(|l| (l.title, l.items));
        let web = web.clone().filter(|v| v.win == w.id);
        let dim = agent.is_some_and(Dot::blinks) && app.ui.frame.blink_off;
        let pip = crate::pip::has(app, w.id);
        let pip_ok = crate::pip::can(w);
        let mark = match drop {
            _ if join == Some(w.id) => Some(Mark::Join),
            Some(crate::tabdrag::Target::Own(Some(b))) if b == w.id => Some(Mark::Before),
            Some(crate::tabdrag::Target::Own(None)) if wins.last().is_some_and(|l| l.id == w.id) => Some(Mark::After),
            _ => None,
        };
        out.push(AppView { id: w.id, name, sub, icon, seen, needs, agent, dim, hover: hover == Some(w.id), pip, pip_ok, web, notes, list, mark });
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Painting

/// Text cut to `max` with an ellipsis; returns its width.
fn fitted(c: &mut Canvas, x: f32, cy: f32, s: &str, f: luneo_render::Font, max: f32, col: Rgba) -> f32 {
    let s = panel::fit(c, s, f, max);
    c.text(x, cy, &s, f, col)
}

fn mix(c: Rgba, k: f32) -> Rgba {
    Rgba((c.0 as f32 * k) as u8, (c.1 as f32 * k) as u8, (c.2 as f32 * k) as u8, 255)
}

fn mono_colour(name: &str) -> Rgba {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut h);
    Rgba::hex(MONO[(h.finish() % MONO.len() as u64) as usize])
}

/// An app's tile: its glyph image, or a monogram in the same style while it is missing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tile(app: &App, c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, icon: Option<&str>, name: &str) {
    let r = (size * 0.27).round();
    if let Some(a) = icon.and_then(|i| i.strip_prefix("agent:")).and_then(crate::optional::Agent::parse) {
        // The icon the agent installed on the system, else luneo's own mark.
        if !a.icon_names().iter().any(|n| c.image(x, y, size, size, r, app.images.glyph(n))) {
            agent_mark(c, t, x, y, size, r, a);
        }
        return;
    }
    // luneo's own things name a character of the icon font.
    if let Some(g) = icon.filter(|i| i.chars().next().is_some_and(|c| c as u32 >= 0xf0000)) {
        c.rrect(x, y, size, size, r, mix(t.accent, 0.16));
        let f = panel::icon((size * 0.6).round());
        let w = c.measure(g, f);
        c.text(x + (size - w) / 2.0, y + size / 2.0, g, f, t.accent);
        return;
    }
    if let Some(i) = icon
        && c.image(x, y, size, size, r, app.images.glyph(i))
    {
        return;
    }
    let col = mono_colour(name);
    c.rrect(x, y, size, size, r, mix(col, 0.16));
    let letter: String = name.chars().find(|ch| ch.is_alphanumeric()).map(|ch| ch.to_uppercase().collect()).unwrap_or_else(|| "?".into());
    let f = panel::ui(t, (size * 0.47).round(), true);
    let w = c.measure(&letter, f);
    c.text(x + (size - w) / 2.0, y + size / 2.0, &letter, f, col);
}

/// `a` towards `b` by `k` (0: a, 1: b).
fn blend(a: Rgba, b: Rgba, k: f32) -> Rgba {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), 255)
}

/// luneo's own mark for a coding agent (B-189, the author: stylised, fitting the theme, no copy of a logo):
/// a tile tinted with the agent's hue on the theme's surface, a simple line symbol on it.
pub(crate) fn agent_mark(c: &mut Canvas, t: &Theme, x: f32, y: f32, s: f32, r: f32, a: &crate::optional::Agent) {
    let hue = match a.command() {
        "claude" => Rgba(222, 128, 92, 255),
        "opencode" => Rgba(150, 172, 196, 255),
        "agy" => Rgba(104, 150, 240, 255),
        "codex" => Rgba(92, 190, 150, 255),
        _ => mono_colour(a.command()),
    };
    // The hue softened towards the theme's text, the tile towards its surface: right on dark and light themes.
    let fg = blend(hue, t.text, 0.25);
    c.rrect(x, y, s, s, r, blend(t.surface_2, hue, 0.2));
    let (cx, cy) = (x + s / 2.0, y + s / 2.0);
    let w = (s * 0.085).max(1.5);
    match a.command() {
        // A spark: eight rays, long and short in turn.
        "claude" => {
            for i in 0..8 {
                let ang = i as f32 * std::f32::consts::FRAC_PI_4 + std::f32::consts::FRAC_PI_8;
                let (r0, r1) = if i % 2 == 0 { (s * 0.07, s * 0.31) } else { (s * 0.07, s * 0.2) };
                let (dx, dy) = (ang.cos(), ang.sin());
                c.line(cx + dx * r0, cy + dy * r0, cx + dx * r1, cy + dy * r1, w, fg);
            }
        }
        // Brackets around a block cursor.
        "opencode" => {
            let (h, bw) = (s * 0.27, s * 0.09);
            for side in [-1.0f32, 1.0] {
                let ex = cx + side * s * 0.25;
                c.line(ex, cy - h, ex, cy + h, w, fg);
                c.line(ex, cy - h, ex - side * bw, cy - h, w, fg);
                c.line(ex, cy + h, ex - side * bw, cy + h, w, fg);
            }
            c.rect(cx - s * 0.06, cy - s * 0.1, s * 0.12, s * 0.2, fg);
        }
        // Rising: an arrow up, lifted off the ground line.
        "agy" => {
            let top = cy - s * 0.27;
            c.line(cx, top, cx, cy + s * 0.12, w, fg);
            c.line(cx, top, cx - s * 0.16, top + s * 0.16, w, fg);
            c.line(cx, top, cx + s * 0.16, top + s * 0.16, w, fg);
            c.line(cx - s * 0.24, cy + s * 0.28, cx + s * 0.24, cy + s * 0.28, w, fg);
        }
        // A prompt: > and _.
        "codex" => {
            let lx = cx - s * 0.22;
            c.line(lx, cy - s * 0.17, lx + s * 0.17, cy, w, fg);
            c.line(lx + s * 0.17, cy, lx, cy + s * 0.17, w, fg);
            c.line(cx + s * 0.02, cy + s * 0.2, cx + s * 0.24, cy + s * 0.2, w, fg);
        }
        // One luneo has no mark for: its initial.
        _ => {
            let f = panel::ui(t, (s * 0.47).round(), true);
            let l: String = a.label().chars().take(1).flat_map(char::to_uppercase).collect();
            let lw = c.measure(&l, f);
            c.text(cx - lw / 2.0, cy, &l, f, fg);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_col(app: &App, c: &mut Canvas, t: &Theme, top: &TopView, v: &[AppView], lay: &Layout, compact: bool, scroll: f32, w: f32, h: f32) -> Hits {
    let mut hits = Hits::default();
    c.rect(0.0, 0.0, w, h, t.surface);
    paint_head(c, t, top, lay, w, &mut hits);
    paint_list(app, c, t, v, lay, compact, scroll, w, &mut hits);
    paint_bottom(c, t, top, lay, w, &mut hits);
    hits
}

/// Clock and date, the agent dots.
fn paint_head(c: &mut Canvas, t: &Theme, v: &TopView, lay: &Layout, w: f32, hits: &mut Hits) {
    let cy = PAD + CLOCK_H / 2.0;
    let x0 = PAD + 4.0;
    let tw = c.text(x0, cy, &v.time, panel::num(t, 22.0, true), if t.accent_figures { t.accent } else { t.text });
    let (day, rest) = v.date.split_once(' ').unwrap_or((v.date.as_str(), ""));
    let df = panel::ui(t, t.fs_label, false);
    c.text(x0 + tw + 10.0, cy - 7.0, day, df, t.muted);
    c.text(x0 + tw + 10.0, cy + 7.0, rest, df, t.muted);
    hits.push(0.0, PAD, w, CLOCK_H, Hit::Frame(FHit::Clock));
    if let Some(y) = lay.dots_y {
        paint_dots(c, t, v, x0, y, w, hits);
    }
}

impl Dot {
    /// Waiting (red) and background-job (green) dots blink.
    fn blinks(self) -> bool {
        matches!(self, Dot::Waits | Dot::Bg)
    }
}

/// An agent's dot colour (2026-12-20): green idle / ready / finished, red working, red blinking
/// when it asks the user, green blinking when done with a background job still running (`dim`:
/// the blink's dark phase).
fn dot_colour(t: &Theme, d: Dot, dim: bool) -> Rgba {
    match d {
        Dot::Waits if dim => mix(t.warn, 0.25),
        Dot::Bg if dim => mix(t.ok, 0.25),
        Dot::Bg => t.ok,
        Dot::Waits | Dot::Works => t.warn,
        Dot::Done => t.ok,
        Dot::Other => t.faint,
    }
}

/// An agent session's dot colour now (the PiP of its test monitor shows it too), blink included.
pub fn phase_colour(app: &App, phase: crate::agents::Phase) -> Rgba {
    use crate::agents::Phase;
    let d = match phase {
        Phase::NeedsYou => Dot::Waits,
        Phase::Working => Dot::Works,
        Phase::Done => Dot::Done,
        Phase::Background => Dot::Bg,
        Phase::Other => Dot::Other,
    };
    dot_colour(&app.theme, d, d.blinks() && app.ui.frame.blink_off)
}

/// Blinks the dots of waiting agents and of those with a background job; stops when none is left.
fn sync_blink(app: &mut App, waiting: bool) {
    if !waiting {
        if let Some(tk) = app.ui.frame.blink.take() {
            app.handle().remove(tk);
        }
        app.ui.frame.blink_off = false;
        return;
    }
    if app.ui.frame.blink.is_some() {
        return;
    }
    const HALF: Duration = Duration::from_millis(600);
    app.ui.frame.blink = app
        .handle()
        .insert_source(Timer::from_duration(HALF), |_, _, app: &mut App| {
            app.ui.frame.blink_off = !app.ui.frame.blink_off;
            touch(app);
            TimeoutAction::ToDuration(HALF)
        })
        .ok();
}

/// The agent sessions: one dot each (waiting ones first) and how many; a click opens the Agents app.
fn paint_dots(c: &mut Canvas, t: &Theme, v: &TopView, x0: f32, y: f32, w: f32, hits: &mut Hits) {
    let cy = y + DOTS_H / 2.0;
    let shown = if v.small { v.agents.len().min(5) } else { v.agents.len().min(9) };
    let (d, gap) = (8.0, 6.0);
    for (i, dot) in v.agents.iter().take(shown).enumerate() {
        let col = dot_colour(t, *dot, v.dim);
        let dx = x0 + i as f32 * (d + gap);
        if *dot == Dot::Waits && !v.dim {
            c.rrect(dx - 3.0, cy - d / 2.0 - 3.0, d + 6.0, d + 6.0, (d + 6.0) / 2.0, mix(t.warn, 0.25));
        }
        c.rrect(dx, cy - d / 2.0, d, d, d / 2.0, col);
    }
    let waits = v.agents.iter().filter(|d| **d == Dot::Waits).count();
    let works = v.agents.iter().filter(|d| **d == Dot::Works).count();
    let n = v.agents.len();
    let text = if v.small {
        if waits > 0 { format!("{waits} waits") } else { format!("{n} agent{}", if n == 1 { "" } else { "s" }) }
    } else {
        let mut parts = Vec::new();
        if waits > 0 {
            parts.push(format!("{waits} waits"));
        }
        if works > 0 {
            parts.push(format!("{works} working"));
        }
        if parts.is_empty() { format!("{n} agent session{}", if n == 1 { "" } else { "s" }) } else { parts.join(", ") }
    };
    let tx = x0 + shown as f32 * (d + gap) + 4.0;
    fitted(c, tx, cy, &text, panel::ui(t, t.fs_label, false), w - PAD - tx, if waits > 0 { t.warn } else { t.muted });
    hits.push(0.0, y, w, DOTS_H, Hit::Frame(FHit::Agents));
}

/// The app list between the section line and the bottom block, scrolled.
#[allow(clippy::too_many_arguments)]
fn paint_list(app: &App, c: &mut Canvas, t: &Theme, v: &[AppView], lay: &Layout, compact: bool, scroll: f32, w: f32, hits: &mut Hits) {
    let ly = lay.sec_y;
    let lf = panel::ui(t, t.fs_label, false);
    c.text(PAD + 8.0, ly, "Apps", lf, t.muted);
    let count = v.len().to_string();
    let cw = c.measure(&count, lf);
    c.text(w - PAD - 8.0 - cw, ly, &count, lf, t.faint);
    // Entries, scrolled, clipped between the section line and the bottom block.
    let top = lay.list_top;
    let h = lay.list_bottom;
    c.clip(0.0, top, w, (h - top).max(0.0));
    let mut y = top - scroll;
    let mut menu = None;
    let nf = panel::ui(t, 13.0, false);
    let subf = panel::ui(t, t.fs_label, false);
    for a in v {
        let full = a.height();
        if y + full >= top && y < h {
            let (x0, rw) = (PAD, w - 2.0 * PAD);
            if matches!(a.seen, Seen::Here | Seen::Focused) {
                c.rrect(x0, y, rw, full, 8.0, t.surface_hi);
                let bar = if a.seen == Seen::Focused { t.accent } else { t.line_strong };
                c.rrect(x0 - 6.0, y + 9.0, 3.0, ROW_H - 18.0, 1.5, bar);
            }
            match a.mark {
                Some(Mark::Join) => {
                    let ac = t.accent;
                    c.rrect(x0, y, rw, ROW_H, 8.0, Rgba(ac.0, ac.1, ac.2, 30));
                    c.border(x0, y, rw, ROW_H, 8.0, 2.0, ac);
                }
                Some(Mark::Before) => c.rrect(x0 + 4.0, y - ROW_GAP / 2.0 - 1.0, rw - 8.0, 2.0, 1.0, t.accent),
                Some(Mark::After) => c.rrect(x0 + 4.0, y + full + ROW_GAP / 2.0 - 1.0, rw - 8.0, 2.0, 1.0, t.accent),
                None => {}
            }
            let tx = x0 + 8.0;
            let ty = y + (ROW_H - TILE) / 2.0;
            tile(app, c, t, tx, ty, TILE, a.icon.as_deref(), &a.name);
            // A coding agent's state: a small dot on the tile's corner, ringed in the column's
            // colour (the author: green idle, red busy, red blinking = it asks the user).
            if let Some(d) = a.agent {
                let col = dot_colour(t, d, a.dim);
                let (dx, dy, r) = (tx + TILE - 4.0, ty + TILE - 4.0, 4.5);
                let ring = if matches!(a.seen, Seen::Here | Seen::Focused) { t.surface_hi } else { t.surface };
                c.rrect(dx - r - 2.0, dy - r - 2.0, 2.0 * r + 4.0, 2.0 * r + 4.0, r + 2.0, ring);
                c.rrect(dx - r, dy - r, 2.0 * r, 2.0 * r, r, col);
            }
            let nx = tx + TILE + 10.0;
            let mut maxw = x0 + rw - 8.0 - nx;
            // Under the pointer: the close control on the right.
            let close = a.hover.then(|| {
                let (cw, cx) = (22.0, x0 + rw - 6.0 - 22.0);
                (cx, cw)
            });
            if close.is_some() {
                maxw -= 26.0;
            }
            // The PiP control left of the close control (hovered), else the mark of a PiP.
            let pip = (a.hover && a.pip_ok || a.pip).then(|| {
                let cw = 22.0;
                let cx = if a.hover { x0 + rw - 6.0 - 22.0 - 4.0 - cw } else { x0 + rw - 6.0 - cw };
                (cx, cw)
            });
            if pip.is_some() {
                maxw -= 26.0;
            }
            // A folded entry with notes: their mark and count on the right.
            if !a.notes.is_empty() && a.unfolded() == 0 && close.is_none() && pip.is_none() {
                let mf = panel::icon(11.0);
                let s = format!("{}", a.notes.len());
                let sw = c.measure(&s, subf);
                let gw = c.measure(I_NOTE, mf);
                let mx = x0 + rw - 8.0 - sw;
                c.text(mx, y + ROW_H / 2.0, &s, subf, t.faint);
                c.text(mx - 3.0 - gw, y + ROW_H / 2.0, I_NOTE, mf, t.faint);
                maxw -= sw + gw + 9.0;
            }
            let cy = y + ROW_H / 2.0;
            let sub = if a.needs { "needs you".to_string() } else { a.sub.clone() };
            let name_col = if a.seen == Seen::Hidden { t.muted } else { t.text };
            // The small list shows names only, unless two apps share one.
            let twin = compact && v.iter().filter(|b| b.name == a.name).count() > 1;
            if compact && !twin && !a.needs || sub.is_empty() {
                fitted(c, nx, cy, &a.name, nf, maxw, name_col);
            } else {
                fitted(c, nx, cy - 8.0, &a.name, nf, maxw, name_col);
                fitted(c, nx, cy + 9.0, &sub, subf, maxw, if a.needs { t.warn } else { t.muted });
            }
            hits.push(x0, y.max(top), rw, (y + ROW_H).min(h) - y.max(top), Hit::Frame(FHit::App(a.id)));
            if let Some((cx, cw)) = close
                && cy - cw / 2.0 >= top
                && cy + cw / 2.0 <= h
            {
                c.rrect(cx, cy - cw / 2.0, cw, cw, 6.0, t.surface_2);
                let g = "\u{f00d}";
                let gf = panel::icon(11.0);
                let gw = c.measure(g, gf);
                c.text(cx + (cw - gw) / 2.0, cy, g, gf, t.muted);
                hits.push(cx, cy - cw / 2.0, cw, cw, Hit::Frame(FHit::Close(a.id)));
            }
            if let Some((px, pw)) = pip
                && cy - pw / 2.0 >= top
                && cy + pw / 2.0 <= h
            {
                // On: accent, a click ends it; off (hovered): muted, a click starts it.
                if a.pip {
                    c.rrect(px, cy - pw / 2.0, pw, pw, 6.0, t.accent.with_alpha(0.2));
                } else {
                    c.rrect(px, cy - pw / 2.0, pw, pw, 6.0, t.surface_2);
                }
                let g = "\u{f2d2}";
                let gf = panel::icon(11.0);
                let gw = c.measure(g, gf);
                c.text(px + (pw - gw) / 2.0, cy, g, gf, if a.pip { t.accent } else { t.muted });
                hits.push(px, cy - pw / 2.0, pw, pw, Hit::Frame(FHit::Pip(a.id)));
            }
            let mut below = y + ROW_H;
            // The front browser app's controls (back, forward, reload, star, address) hang under it.
            // Partly out of view it is painted clipped, its regions cut to what shows (os-tester B1:
            // skipping it left an empty box).
            if let Some(wv) = &a.web {
                if below < h && below + web_h(wv) > top {
                    let start = hits.len();
                    menu = paint_web(app, c, t, wv, x0 + 4.0, below, rw - 8.0, hits).or(menu);
                    hits.clip_since(start, top, h);
                }
                below += web_h(wv) + 4.0;
            }
            if a.unfolded() > 0 {
                paint_notes(c, t, a, x0, below, rw, top, h, hits);
            }
        }
        y += full + ROW_GAP;
    }
    // A tab row's menu over everything after it (its regions win).
    if let Some((mx, my, mw, win)) = menu {
        paint_tab_menu(c, t, mx, my, mw, win, hits);
    }
    c.unclip();
}

/// The separator, music and the status chips.
fn paint_bottom(c: &mut Canvas, t: &Theme, v: &TopView, lay: &Layout, w: f32, hits: &mut Hits) {
    c.rect(PAD, lay.bottom_top, w - 2.0 * PAD, t.border.max(1.0), t.line);
    if let (Some((n, at)), Some(y)) = (&v.question, lay.question_y) {
        let (x, rw) = (PAD, w - 2.0 * PAD);
        let cy = y + QUESTION_H / 2.0;
        c.border(x, y, rw, QUESTION_H, 8.0, 1.0, t.accent);
        let gf = panel::icon(13.0);
        c.text(x + 10.0, cy, "\u{f0f3}", gf, t.accent);
        let tf = panel::ui(t, 12.0, false);
        let aw = c.measure(at, tf);
        c.text(x + rw - 10.0 - aw, cy, at, tf, t.muted);
        let s = if *n == 1 { "1 question waiting".to_string() } else { format!("{n} questions waiting") };
        fitted(c, x + 30.0, cy, &s, tf, rw - 50.0 - aw, t.accent);
        hits.push(x, y, rw, QUESTION_H, Hit::Frame(FHit::Question));
    }
    if let (Some(cv), Some(y)) = (&v.clip, lay.clip_y) {
        crate::clipcard::paint(c, t, cv, PAD, y, w - 2.0 * PAD, hits);
    }
    if let (Some(m), Some(y)) = (&v.music, lay.music_y) {
        let mh = music_h(v.small);
        let cy = y + mh / 2.0;
        let art = if v.small { 22.0 } else { 30.0 };
        let x = PAD + 2.0;
        let has_cover = m.cover.is_some_and(|k| c.image(x, cy - art / 2.0, art, art, 6.0, k));
        if !has_cover {
            c.rrect(x, cy - art / 2.0, art, art, 6.0, t.surface_hi);
            let g = "\u{f075a}";
            let gw = c.measure(g, panel::icon(14.0));
            c.text(x + (art - gw) / 2.0, cy, g, panel::icon(14.0), t.accent);
        }
        // Previous, play/pause, next from the right (the small frame: play/pause only).
        let pg = if m.playing { I_PAUSE } else { I_PLAY };
        let pf = panel::icon(14.0);
        let sf = panel::icon(12.0);
        let bw = 20.0;
        let mut bx = w - PAD - bw;
        let buttons: &[(&str, FHit)] =
            if v.small { &[(pg, FHit::MusicPlay)] } else { &[(I_NEXT, FHit::MusicNext), (pg, FHit::MusicPlay), (I_PREV, FHit::MusicPrev)] };
        for (g, h) in buttons {
            let (f, col) = if *h == FHit::MusicPlay { (pf, t.accent) } else { (sf, t.text) };
            let gw = c.measure(g, f);
            c.text(bx + (bw - gw) / 2.0, cy, g, f, col);
            hits.push(bx, y, bw, mh, Hit::Frame(h.clone()));
            bx -= bw;
        }
        let px = bx + bw;
        if let Some(pr) = m.prog {
            let (lx, lw) = (PAD + 2.0, w - 2.0 * PAD - 4.0);
            let ly = y + mh + 2.0;
            c.rrect(lx, ly, lw, 2.0, 1.0, t.line);
            c.rrect(lx, ly, lw * pr as f32 / 240.0, 2.0, 1.0, t.accent);
        }
        let tx = x + art + 9.0;
        let tw = px - 10.0 - tx;
        let tf = panel::ui(t, 12.0, false);
        if v.small {
            fitted(c, tx, cy, &m.title, tf, tw, t.text);
        } else {
            fitted(c, tx, cy - 7.0, &m.title, tf, tw, t.text);
            fitted(c, tx, cy + 8.0, &m.artist, panel::ui(t, t.fs_label, false), tw, t.muted);
        }
        hits.push(PAD, y, px - 8.0 - PAD, mh, Hit::Frame(FHit::Music));
    }
    for &(i, x, y, cw) in &lay.chips {
        let ch = &v.chips[i];
        paint_chip(c, t, ch, x, y + CHIP_H / 2.0, cw);
        hits.push(x, y, cw, CHIP_H, Hit::Frame(FHit::Chip(ch.key)));
    }
}

/// The focused app's notes and checklist under its entry; a click on a note opens it.
#[allow(clippy::too_many_arguments)]
fn paint_notes(c: &mut Canvas, t: &Theme, a: &AppView, x0: f32, y0: f32, rw: f32, top: f32, h: f32, hits: &mut Hits) {
    let (nx, maxw) = (x0 + 12.0, rw - 20.0);
    let f = panel::ui(t, t.fs_label, false);
    let gf = panel::icon(11.0);
    let mut y = y0;
    let mut line = |c: &mut Canvas, glyph: &str, text: &str, col: Rgba, hit: Option<FHit>, y: &mut f32| {
        let cy = *y + NOTE_H / 2.0;
        let gw = if glyph.is_empty() { 0.0 } else { c.text(nx, cy, glyph, gf, t.faint) + 5.0 };
        fitted(c, nx + gw, cy, text, f, maxw - gw, col);
        if let Some(h_) = hit
            && *y + NOTE_H > top
            && *y < h
        {
            hits.push(x0, y.max(top), rw, (*y + NOTE_H).min(h) - y.max(top), Hit::Frame(h_));
        }
        *y += NOTE_H;
    };
    for (id, text) in a.notes.iter().rev().take(NOTES_MAX).rev() {
        line(c, I_NOTE, text, t.text, Some(FHit::Note(a.id, Some(*id))), &mut y);
    }
    if let Some((title, items)) = &a.list {
        line(c, "", title, t.muted, None, &mut y);
        for i in items.iter().take(ITEMS_MAX) {
            line(c, "", &format!("· {i}"), t.text, None, &mut y);
        }
    }
    let more = a.notes.len().saturating_sub(NOTES_MAX);
    let add = if more > 0 { format!("+ note  ·  {more} more in search (+)") } else { "+ note".into() };
    line(c, "", &add, t.faint, Some(FHit::Note(a.id, None)), &mut y);
}

/// Room for a chip's glyph: the icon font draws wider than it says.
const GLYPH_W: f32 = 14.0;

/// Width of a status chip, at most `max`.
fn chip_w(c: &mut Canvas, t: &Theme, ch: &ChipView, max: f32) -> f32 {
    let tf = panel::ui(t, t.fs_small, false);
    let gw = c.measure(&ch.glyph, panel::icon(14.0)).max(GLYPH_W);
    let text = panel::fit(c, &ch.text, tf, (max - 25.0 - gw).max(10.0));
    (9.0 + gw + 6.0 + c.measure(&text, tf) + 10.0).min(max)
}

fn paint_chip(c: &mut Canvas, t: &Theme, ch: &ChipView, x: f32, cy: f32, w: f32) {
    let y = cy - CHIP_H / 2.0;
    let r = 7.0;
    c.border(x, y, w, CHIP_H, r, t.border.max(1.0), if ch.bad { t.warn } else { t.line_strong });
    let (gcol, tcol) = if ch.bad { (t.warn, t.warn) } else if ch.off { (t.faint, t.muted) } else {
        // The accent is for what wants a look: notifications and downloads.
        (if matches!(ch.key, "notify" | "download") { t.accent } else { t.muted }, t.text)
    };
    let tf = panel::ui(t, t.fs_small, false);
    let gw = c.measure(&ch.glyph, panel::icon(14.0)).max(GLYPH_W);
    // No room for the text (the small frame's three in a row): the glyph alone, not "…".
    let room = w - 8.0 - (9.0 + gw + 6.0);
    if c.measure(&ch.text, tf) > room && room < 24.0 {
        c.text(x + (w - gw) / 2.0, cy, &ch.glyph, panel::icon(14.0), gcol);
        return;
    }
    let gx = x + 9.0;
    c.text(gx, cy, &ch.glyph, panel::icon(14.0), gcol);
    fitted(c, gx + gw + 6.0, cy, &ch.text, tf, (x + w - 8.0 - (gx + gw + 6.0)).max(0.0), tcol);
}

/// Where the frame on `output` shows browser app `win`'s address field (x, y, width; output
/// coordinates: the list lies at the output's top left), if it is in view.
pub fn address_rect(app: &App, output: &str, win: u32) -> Option<(f32, f32, f32)> {
    let hits = app.hits(&Role::FrameList(output.to_string()))?;
    hits.regions().iter().find(|(_, h)| *h == Hit::Frame(FHit::WebAddress(win))).map(|(r, _)| (r[0], r[1], r[2]))
}

/// The browser block under the browser app's entry: back, forward, reload (accent while loading) and the star
/// in a row, the address below (lock, host bright, the rest muted).
#[allow(clippy::too_many_arguments)]
/// Returns where an open tab menu goes (x, y, width, tab): painted after the list.
fn paint_web(app: &App, c: &mut Canvas, t: &Theme, v: &WebView, x0: f32, y0: f32, bw: f32, hits: &mut Hits) -> Option<(f32, f32, f32, u32)> {
    let bh = web_h(v);
    c.rrect(x0, y0, bw, bh, 9.0, t.surface_2);
    c.border(x0, y0, bw, bh, 9.0, t.border.max(1.0), t.line);
    let f = panel::icon(13.0);
    let (bx0, by) = (x0 + 8.0, y0 + 8.0);
    let btn = 28.0;
    let cy = by + WEB_ROW / 2.0;
    let mut x = bx0;
    for (g, hit) in [("\u{f060}", FHit::WebBack(v.win)), ("\u{f061}", FHit::WebForward(v.win)), ("\u{f021}", FHit::WebReload(v.win))] {
        let col = if v.loading && matches!(hit, FHit::WebReload(_)) { t.accent } else { t.muted };
        c.rrect(x, by, btn, WEB_ROW, 6.0, t.surface_hi);
        let gw = c.measure(g, f);
        c.text(x + (btn - gw) / 2.0, cy, g, f, col);
        hits.push(x, by, btn, WEB_ROW, Hit::Frame(hit));
        x += btn + 4.0;
    }
    // The star at the row's end: bookmark the page or take its bookmark away.
    let (sg, scol) = if v.marked { ("\u{f005}", t.accent) } else { ("\u{f006}", t.muted) };
    let sx = x0 + bw - 8.0 - btn;
    c.rrect(sx, by, btn, WEB_ROW, 6.0, t.surface_hi);
    let sw = c.measure(sg, f);
    c.text(sx + (btn - sw) / 2.0, cy, sg, f, scol);
    hits.push(sx, by, btn, WEB_ROW, Hit::Frame(FHit::WebStar(v.win)));
    // The address field.
    let (ax, ay, aw) = (x0 + 8.0, by + WEB_ROW + 6.0, bw - 16.0);
    c.rrect(ax, ay, aw, WEB_ROW, 7.0, t.surface_hi);
    let acy = ay + WEB_ROW / 2.0;
    let mut tx = ax + 8.0;
    if let Some(sec) = v.secure {
        let (g, col) = if sec { ("\u{f023}", t.ok) } else { ("\u{f09c}", t.warn) };
        tx += c.text(tx, acy, g, panel::icon(11.0), col) + 6.0;
    }
    let hf = panel::ui(t, 12.0, false);
    let room = ax + aw - 6.0 - tx;
    let hw = fitted(c, tx, acy, &v.host, hf, room, t.text);
    if !v.rest.is_empty() && room - hw > 24.0 {
        fitted(c, tx + hw, acy, &v.rest, hf, room - hw, t.muted);
    }
    hits.push(ax, ay, aw, WEB_ROW, Hit::Frame(FHit::WebAddress(v.win)));
    if !v.tabs.is_empty() {
        return paint_tabs(app, c, t, v, ax, ay + WEB_ROW + 6.0, aw, hits);
    }
    None
}

/// The app's tab rows under the address (B-217): tile and title, the shown one marked with its ×;
/// a dot while loading, a speaker while playing sound; "+ N more", "+ New tab".
#[allow(clippy::too_many_arguments)]
fn paint_tabs(app: &App, c: &mut Canvas, t: &Theme, v: &WebView, x0: f32, y0: f32, w: f32, hits: &mut Hits) -> Option<(f32, f32, f32, u32)> {
    let tf = panel::ui(t, 12.0, false);
    let gf = panel::icon(10.0);
    let mut y = y0;
    let (dragged, goal) = v.drag.unwrap_or((0, None));
    let line = |c: &mut Canvas, y: f32| c.rrect(x0 + 4.0, y - 1.0, w - 8.0, 2.0, 1.0, t.accent);
    let mut menu_y = None;
    for r in &v.tabs {
        let cy = y + TAB_H / 2.0;
        if v.menu == Some(r.win) {
            menu_y = Some(y + TAB_H);
        }
        if r.on && r.win != dragged {
            c.rrect(x0, y, w, TAB_H, 6.0, t.surface_hi);
            c.rect(x0, y + 4.0, 2.0, TAB_H - 8.0, t.accent);
        }
        if r.win == dragged || v.menu == Some(r.win) {
            // The dragged row stays as an outline where it was; the row whose menu is open too.
            c.border(x0, y, w, TAB_H, 6.0, 1.0, t.line_strong);
        }
        // The row (a tab); its × goes on top (the last region pushed wins).
        hits.push(x0, y, w, TAB_H, Hit::Frame(FHit::WebTab(r.win)));
        let isz = 14.0;
        tile(app, c, t, x0 + 6.0, cy - isz / 2.0, isz, r.icon.as_deref(), &r.site);
        let mut right = x0 + w - 6.0;
        if r.on {
            let g = "\u{f00d}";
            let gw = c.measure(g, gf);
            c.text(right - gw, cy, g, gf, t.faint);
            hits.push(right - 16.0, y, 16.0 + 6.0, TAB_H, Hit::Frame(FHit::WebTabClose(r.win)));
            right -= 16.0 + 4.0;
        }
        if r.audible {
            let g = "\u{f028}";
            let gw = c.measure(g, gf);
            c.text(right - gw, cy, g, gf, t.muted);
            right -= gw + 6.0;
        }
        if r.loading {
            c.rrect(right - 6.0, cy - 3.0, 6.0, 6.0, 3.0, t.accent);
            right -= 6.0 + 6.0;
        }
        let tx = x0 + 6.0 + isz + 7.0;
        let col = if r.win == dragged { t.faint } else if r.on { t.text } else { t.muted };
        fitted(c, tx, cy, &r.title, tf, (right - tx).max(0.0), col);
        if goal == Some(crate::tabdrag::Target::Before(r.win)) {
            line(c, y);
        }
        y += TAB_H;
    }
    if goal == Some(crate::tabdrag::Target::End) {
        line(c, y);
    }
    let mut extra = |c: &mut Canvas, y: f32, g: &str, label: String, key: &str, hit: FHit| {
        let cy = y + TAB_H / 2.0;
        let gw = c.measure(g, gf);
        c.text(x0 + 6.0 + (14.0 - gw) / 2.0, cy, g, gf, t.faint);
        let kf = panel::num(t, 11.0, false);
        let kw = if key.is_empty() { 0.0 } else { c.measure(key, kf) };
        if kw > 0.0 {
            c.text(x0 + w - 6.0 - kw, cy, key, kf, t.faint);
        }
        let tx = x0 + 6.0 + 14.0 + 7.0;
        fitted(c, tx, cy, &label, tf, (x0 + w - 6.0 - kw - 6.0 - tx).max(0.0), t.faint);
        hits.push(x0, y, w, TAB_H, Hit::Frame(hit));
    };
    if v.more > 0 {
        extra(c, y, "\u{f141}", format!("{} more", v.more), "", FHit::WebMore(v.win));
        y += TAB_H;
    }
    extra(c, y, "\u{f067}", "New tab".into(), "Ctrl+T", FHit::WebNewTab(v.win));
    Some((x0 + 12.0, menu_y? - 2.0, w - 12.0, v.menu?))
}

/// A tab row's menu (right-click, B-217 step 2), under the row over the ones below.
#[allow(clippy::too_many_arguments)]
fn paint_tab_menu(c: &mut Canvas, t: &Theme, x0: f32, y0: f32, w: f32, win: u32, hits: &mut Hits) {
    let items = [("\u{f2d2}", "Open as own app", FHit::TabOwn(win)), ("\u{f00d}", "Close", FHit::TabMenuClose(win))];
    let h = items.len() as f32 * TAB_H + 8.0;
    // As wide as its longest entry, reaching further left when the row is narrower (os-tester
    // 0.7.0 F8: "Open as ow…").
    let tf = panel::ui(t, 12.0, false);
    let need = items.iter().map(|i| c.measure(i.1, tf)).fold(0.0, f32::max) + 37.0 + 8.0;
    let x0 = if w < need { (x0 - (need - w)).max(4.0) } else { x0 };
    let w = w.max(need);
    c.rrect(x0 + 1.0, y0 + 2.0, w, h, 8.0, Rgba(0, 0, 0, 60));
    c.rrect(x0, y0, w, h, 8.0, t.surface);
    c.border(x0, y0, w, h, 8.0, 1.0, t.line_strong);
    let gf = panel::icon(10.0);
    let mut y = y0 + 4.0;
    for (g, label, hit) in items {
        let cy = y + TAB_H / 2.0;
        let gw = c.measure(g, gf);
        c.text(x0 + 8.0 + (14.0 - gw) / 2.0, cy, g, gf, t.muted);
        fitted(c, x0 + 8.0 + 14.0 + 7.0, cy, label, tf, w - 37.0, t.text);
        hits.push(x0, y, w, TAB_H, Hit::Frame(hit));
        y += TAB_H;
    }
}

// ---------------------------------------------------------------------------------------------
// Input

fn output_of(r: &Role) -> Option<&str> {
    match r {
        Role::FrameList(o) => Some(o),
        _ => None,
    }
}

fn hit_at(app: &App, r: &Role, x: f32, y: f32) -> Option<FHit> {
    match app.hits(r)?.at(x, y)? {
        Hit::Frame(h) => Some(h.clone()),
        _ => None,
    }
}

/// Pointer events on the frame. True: they were the frame's.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        Input::Click(r, x, y) if output_of(r).is_some() => {
            let out = output_of(r).unwrap_or_default().to_string();
            let h = hit_at(app, r, *x, *y);
            if crate::tray::menu_open(app, &out) {
                match h {
                    Some(h @ (FHit::TrayEntry(_) | FHit::TrayBack)) => crate::tray::act(app, &out, &h),
                    Some(FHit::TrayMenu) => {}
                    _ => crate::tray::close_menu(app),
                }
                return true;
            }
            // An open tab menu: its entries act, a click anywhere else only closes it.
            if crate::tabdrag::menu(app, &out).is_some() {
                match h {
                    Some(h @ (FHit::TabOwn(_) | FHit::TabMenuClose(_))) => crate::tabdrag::menu_act(app, &out, &h),
                    _ => {
                        crate::tabdrag::close_menu(app);
                    }
                }
                return true;
            }
            match h {
                // An app shows on release: a press that moves on drags it into the app area
                // (B-199 3, crate::dualview); a tab row likewise (crate::tabdrag).
                Some(FHit::App(id)) => crate::dualview::press(app, &out, id, *x, *y),
                Some(FHit::WebTab(w)) => crate::tabdrag::press(app, &out, w, *x, *y),
                Some(h) => act(app, &out, h),
                None => {}
            }
            true
        }
        Input::RightClick(r, x, y) if output_of(r).is_some() => {
            let out = output_of(r).unwrap_or_default().to_string();
            match hit_at(app, r, *x, *y) {
                Some(FHit::TrayMenu | FHit::TrayBack | FHit::TrayEntry(_)) => {}
                _ if crate::tray::menu_open(app, &out) => crate::tray::close_menu(app),
                Some(FHit::WebTab(w) | FHit::WebTabClose(w)) => crate::tabdrag::open_menu(app, &out, w),
                Some(FHit::Tray(uid)) => crate::tray::open_menu(app, &out, uid),
                // An app with a window: the menu of its tray icon.
                Some(FHit::App(id)) if crate::tray::of_window(app, id).is_some() => {
                    crate::tabdrag::close_menu(app);
                    if let Some(uid) = crate::tray::of_window(app, id) {
                        crate::tray::open_menu(app, &out, uid);
                    }
                }
                _ => {
                    crate::tabdrag::close_menu(app);
                }
            }
            true
        }
        Input::Motion(r @ Role::FrameList(o), x, y) => {
            let o = o.clone();
            let hit = hit_at(app, r, *x, *y);
            let over = match hit {
                Some(FHit::App(id) | FHit::Close(id) | FHit::Pip(id)) => Some(id),
                _ => None,
            };
            crate::clipcard::set_hover(app, &o, matches!(hit, Some(FHit::Clip | FHit::ClipAct | FHit::ClipCopy | FHit::ClipPaste)));
            crate::tray::set_hover(app, &o, hit.as_ref());
            set_hover(app, &o, over);
            if !crate::tabdrag::motion(app, &o, *x, *y) {
                crate::dualview::motion(app, &o, *x, *y);
            }
            true
        }
        Input::Leave(Role::FrameList(o)) => {
            let o = o.clone();
            set_hover(app, &o, None);
            crate::clipcard::set_hover(app, &o, false);
            crate::tabdrag::close_menu(app);
            crate::tray::left(app);
            true
        }
        Input::Release(r, ..) if output_of(r).is_some() => {
            let out = output_of(r).unwrap_or_default().to_string();
            if crate::tabdrag::release(app, &out) {
                return true;
            }
            if let Some((out, id)) = crate::dualview::release(app) {
                act(app, &out, FHit::App(id));
            }
            true
        }
        Input::Scroll(r @ Role::FrameList(o), dy) => {
            let o = o.clone();
            if crate::tray::menu_open(app, &o) {
                let room = app.surface_size(r).map_or(0.0, |s| s.1 as f32) - app.ui.frame.bottoms.get(&o).copied().unwrap_or(0.0) - MENU_TOP;
                crate::tray::scroll(app, &o, *dy as f32, room);
                return true;
            }
            let n = list_len(app);
            let avail = app.ui.frame.lists.get(&o).map_or(0.0, |(t, b)| b - t);
            let extra = app.ui.frame.extra.get(&o).copied().unwrap_or(0.0);
            let max = (n as f32 * (ROW_H + ROW_GAP) + extra - avail).max(0.0);
            let s = app.ui.frame.scroll.entry(o).or_insert(0.0);
            *s = (*s + dy).clamp(0.0, max);
            let r = r.clone();
            draw(app, &r);
            true
        }
        Input::Enter(r) | Input::Leave(r) | Input::Motion(r, ..) | Input::Release(r, ..) | Input::RightClick(r, ..) | Input::Scroll(r, _)
            if output_of(r).is_some() =>
        {
            true
        }
        _ => false,
    }
}

/// The app entry under the pointer changed: its close control shows (drawn only on a change).
fn set_hover(app: &mut App, o: &str, id: Option<u32>) {
    let old = app.ui.frame.hover.get(o).copied();
    if old == id {
        return;
    }
    match id {
        Some(id) => app.ui.frame.hover.insert(o.to_string(), id),
        None => app.ui.frame.hover.remove(o),
    };
    touch(app);
}

fn list_len(app: &App) -> usize {
    app.core.wm.apps.len()
}

fn act(app: &mut App, out: &str, h: FHit) {
    let mode = |m: &str| Mode::parse(m).unwrap_or(Mode::All);
    match h {
        FHit::App(id) => {
            if crate::palette::is_open(app) {
                crate::card::close(app);
            }
            // Shift+click: beside the focused app, like Super+Shift+N (Take 10 #86).
            // luneo-wm reports the person's keyboard; an agent's shift comes from its own click.
            let beside = app.core.wm.mods & luneo_wmconf::binds::MOD_SHIFT != 0 || crate::capture::control::shift_clicked(app);
            crate::wmc::show_app(app, id, out, beside);
        }
        FHit::Note(id, note) => open_note(app, out, id, note),
        FHit::Pip(id) => {
            if let Err(e) = crate::pip::set(app, Some(id), None) {
                eprintln!("luneod: pip: {e}");
            }
        }
        FHit::Close(id) => {
            // The person's click is the confirmation (like a header's ×); an agent's click isn't.
            let person = crate::capture::control::input_origin(app).is_none();
            let params = serde_json::json!({ "address": crate::wmc::addr(id) });
            let call = luneo_proto::Call { name: "window.close".into(), params };
            if let Err(e) = crate::actions::run(app, call, false, person, false) {
                eprintln!("luneod: frame: close: {}", e.message);
            }
        }
        FHit::WebTab(w) => {
            if crate::palette::is_open(app) {
                crate::card::close(app);
            }
            crate::wmc::show_tab(app, w);
        }
        FHit::WebTabClose(w) => crate::browser::close_tab(app, w),
        FHit::TabOwn(w) => crate::browser::tabs::own_app(app, w, out),
        FHit::Clip => {
            if let Some(rect) = crate::clipcard::card_rect(app, out) {
                crate::clipcard::click(app, out, rect);
            }
        }
        FHit::ClipAct => crate::clipcard::act(app),
        FHit::ClipCopy => crate::clipcard::key(app, false),
        FHit::ClipPaste => crate::clipcard::key(app, true),
        FHit::TabMenuClose(w) => crate::browser::close_tab(app, w),
        FHit::WebNewTab(w) => crate::browser::addr::open(app, crate::browser::addr::Kind::New, w, Some(out.to_string())),
        FHit::WebMore(w) => crate::browser::addr::open(app, crate::browser::addr::Kind::Tabs, w, Some(out.to_string())),
        FHit::WebBack(id) => crate::browser::tab_cmd(app, id, "back"),
        FHit::WebForward(id) => crate::browser::tab_cmd(app, id, "forward"),
        FHit::WebReload(id) => crate::browser::tab_cmd(app, id, "reload"),
        FHit::WebStar(id) => {
            if let Some((_, t)) = crate::browser::tab_of(app, id) {
                let (url, title) = (t.url.clone(), t.title.clone());
                crate::browser::pages::toggle_mark(app, &url, &title);
            }
        }
        FHit::Chip("download") => {
            // The newest download's folder in the file manager.
            let file = crate::browser::pages::shown_downloads(app).into_iter().max_by_key(|d| d.id).map(|d| d.file);
            if let Some(f) = file.filter(|f| !f.is_empty()) {
                let _ = crate::actions::run(app, luneo_proto::Call { name: "file.open".into(), params: serde_json::json!({ "path": f, "folder": true }) }, false, false, false);
            }
        }
        FHit::WebAddress(id) => crate::browser::addr::open(app, crate::browser::addr::Kind::Address, id, Some(out.to_string())),
        FHit::MusicPlay | FHit::MusicPrev | FHit::MusicNext => {
            let cmd = match h {
                FHit::MusicPrev => crate::media::Cmd::Previous,
                FHit::MusicNext => crate::media::Cmd::Next,
                _ => crate::media::Cmd::PlayPause,
            };
            if let Err(e) = crate::media::command(app, cmd, false) {
                eprintln!("luneod: frame: {e}");
            }
        }
        FHit::Tray(_) | FHit::TrayMore | FHit::TrayMenu | FHit::TrayBack | FHit::TrayEntry(_) => crate::tray::act(app, out, &h),
        FHit::Agents => {
            if let Some(m) = crate::optional::by_mode("agents") {
                let _ = crate::optional::show(app, m, false, false);
            }
        }
        FHit::Question => crate::approve::recall(app),
        FHit::Clock | FHit::Chip("battery" | "notify") => crate::palette::open_mode(app, Some(out.to_string()), Mode::All),
        FHit::Chip(k) => crate::palette::open_mode(app, Some(out.to_string()), mode(k)),
        FHit::Music => crate::media::open_player(app),
    }
}

/// Opens the note editor over the list for app `id`'s note (None: a new one).
fn open_note(app: &mut App, out: &str, id: u32, note: Option<u64>) {
    let role = Role::FrameList(out.to_string());
    let rect = app.hits(&role).and_then(|h| h.regions().iter().find(|(_, x)| *x == Hit::Frame(FHit::Note(id, note))).map(|(r, _)| *r));
    let Some(r) = rect else { return };
    let key = crate::appinfo::notes::app_key(app, id);
    crate::appinfo::note::open(app, out, &key, note, [r[0], r[1], r[2], r[3]]);
}

/// The app list's visible range (top, bottom) on output `o` (list-local px).
pub fn list_range(app: &App, o: &str) -> Option<(f32, f32)> {
    app.ui.frame.lists.get(o).copied()
}

/// State for `introspect`.
pub fn state(app: &App) -> serde_json::Value {
    // Each surface with its global logical rectangle (where luneod thinks the compositor put it).
    let surfaces: Vec<serde_json::Value> = app
        .roles()
        .iter()
        .filter_map(|r| {
            let name = match r {
                Role::FrameList(o) => format!("{o}:list"),
                _ => return None,
            };
            let (x, y) = app.surface_global(r).unwrap_or_default();
            let (w, h) = app.surface_size(r).unwrap_or_default();
            Some(serde_json::json!({ "name": name, "rect": [x, y, w, h] }))
        })
        .collect();
    let mut apps = Vec::new();
    let mut tray = Vec::new();
    for r in app.roles() {
        if let Role::FrameList(o) = &r
            && let Some(hits) = app.hits(&r)
            && let Some((gx, gy)) = app.surface_global(&r)
        {
            for (rect, h) in hits.regions() {
                if let Hit::Frame(f @ (FHit::Tray(_) | FHit::TrayMore | FHit::TrayBack | FHit::TrayEntry(_))) = h {
                    let g = [gx + rect[0] as f64, gy + rect[1] as f64, rect[2] as f64, rect[3] as f64];
                    tray.push(serde_json::json!({ "output": o, "hit": format!("{f:?}"), "rect": g }));
                }
                if let Hit::Frame(FHit::App(id)) = h {
                    let g = [gx + rect[0] as f64, gy + rect[1] as f64, rect[2] as f64, rect[3] as f64];
                    apps.push(serde_json::json!({ "output": o, "id": id, "rect": g }));
                }
            }
        }
    }
    serde_json::json!({ "surfaces": surfaces, "apps": apps, "tray": tray })
}

/// luneo's own apps by name (they have no desktop entry).
fn own_name(app_id: &str) -> Option<&'static str> {
    match app_id {
        id => crate::optional::by_window(id).map(|m| &*m.name),
    }
}

