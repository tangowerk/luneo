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

use crate::draw;
use crate::app::{App, Input, Role, Spec};
use crate::search::Mode;
use crate::theme::Theme;
use crate::hits::{Hit, Hits};
use crate::surface::{SILENT, Surface};

/// Width of the app list; on monitors narrower than [`SMALL_BELOW`] the small one.
mod gauges;
mod nots;
mod fold;

pub use fold::address_rect;

const LIST_W: u32 = 244;
const LIST_W_SMALL: u32 = 170;
const SMALL_BELOW: f32 = 1600.0;
/// Columns lower than this (a phone or a small window as a network display) leave notifications,
/// music and status chips out: the apps need the room.
const SHORT_BELOW: f32 = 600.0;
/// App list geometry.
const PAD: f32 = 10.0;
const ROW_H: f32 = 42.0;
const ROW_GAP: f32 = 2.0;
const TILE: f32 = 30.0;
/// The status chips' row of symbols under the clock.
const CHIPS_H: f32 = 28.0;
/// Clock row (the agent dots at its right); the address popup's place in a website app's entry.
const CLOCK_H: f32 = 34.0;
pub(crate) const WEB_ROW: f32 = 26.0;
/// Gap between the pills and what is above or below them.
const PILL_GAP: f32 = 8.0;

const I_PLAY: &str = "\u{f04b}";
const I_PAUSE: &str = "\u{f04c}";
const I_PREV: &str = "\u{f04ae}";
const I_NEXT: &str = "\u{f04ad}";
const I_NOTE: &str = "\u{f039e}";
/// A background app's menu reaches up to here.
const MENU_TOP: f32 = PAD + CLOCK_H + 4.0;
/// Checklist items shown among an app's notes.
const ITEMS_MAX: usize = 5;
/// A website app's symbols in its entry: a cell's width and height.
const WEB_BTN: (f32, f32) = (20.0, 18.0);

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
    /// The app list's own height per output (the notifications below it scroll by themselves).
    list_h: HashMap<String, f32>,
    /// What is folded out, on which output (frame/fold.rs), its scroll and how far that goes.
    fold: Option<(String, fold::Open)>,
    fold_scroll: (f32, f32),
    nots: HashMap<String, nots::State>,
    gauges: gauges::State,
    /// Where the pointer is over the column (output, y): what the wheel scrolls.
    at: Option<(String, f32)>,
    /// The coding agent running in each terminal window, looked up at most every few seconds.
    agent_in: HashMap<u32, (std::time::Instant, Option<&'static crate::optional::Agent>)>,
    /// The status chip under the pointer (output, key): its name and value stand in for the date.
    chip: Option<(String, &'static str)>,
    /// Per output: the range of app list and background apps (top, bottom) and the height from the bottom up to the
    /// music (the pills sit on it).
    lists: HashMap<String, (f32, f32)>,
    bottoms: HashMap<String, f32>,
    /// The app entry under the pointer per output (its close control shows).
    hover: HashMap<String, u32>,
    /// While an agent waits for the user its dots blink (the author): the timer and the phase.
    blink: Option<RegistrationToken>,
    blink_off: bool,
}

/// The symbols under the clock; a click opens what they show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Chip {
    /// Lock, power and the switches.
    System,
    Audio,
    Network,
    Bluetooth,
    Battery,
    Download,
    Notes,
}

impl Chip {
    /// Its name in refs (`panel:frame:chip:audio`).
    pub fn key(self) -> &'static str {
        match self {
            Chip::System => "menu",
            Chip::Audio => "audio",
            Chip::Network => "network",
            Chip::Bluetooth => "bluetooth",
            Chip::Battery => "battery",
            Chip::Download => "download",
            Chip::Notes => "notes",
        }
    }
}

/// What a click on the frame means.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FHit {
    Clock,
    Chip(Chip),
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
    /// A website app's tabs (window id): folds them out; the box of what is folded out.
    Unfold(u32),
    Fold,
    /// A notification (item id), its ×, its arrow (the whole text); "Clear all", the quiet ones.
    Item(String),
    ItemClose(String),
    ItemFold(String),
    /// A button of an unfolded capture (item id, action).
    ItemAct(String, String),
    ItemsClear,
    ItemsQuiet,
    /// The Notes window.
    AllNotes,
    /// A note (whose: an app's identity; note id, None: a new one).
    Note(String, Option<u64>),
    /// The browser controls in the entry of the website app in front (B-199 step 4b).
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
    /// Among the status chips: copy / paste in the window that has the keyboard.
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
    /// How many notes it has, and tabs (a website app with more than one).
    notes: usize,
    tabs: usize,
    /// The website app in front: its controls in the second line, and the one under the pointer.
    web: Option<WebView>,
    web_over: Option<&'static str>,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ChipView {
    hit: FHit,
    name: &'static str,
    glyph: String,
    text: String,
    off: bool,
    bad: bool,
    /// A running download's percent: a line under the symbol.
    pct: Option<u8>,
    hover: bool,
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
    /// Ready, nothing asked yet.
    Other,
}

impl Dot {
    fn of(p: crate::agents::Phase) -> Dot {
        use crate::agents::Phase;
        match p {
            Phase::NeedsYou => Dot::Waits,
            Phase::Working => Dot::Works,
            Phase::Done => Dot::Done,
            Phase::Background => Dot::Bg,
            Phase::Other => Dot::Other,
        }
    }
}

/// The browser app a monitor shows in front: its controls, address and tabs.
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
    /// The pointer is on the dots.
    agents_over: bool,
    small: bool,
    /// Postponed approval questions (B-215): how many and when the first comes back (HH:MM).
    question: Option<(usize, String)>,
    /// What the pointer is on, for symbols that aren't chips: name and explanation.
    tip: Option<(String, String)>,
    gauges: Option<gauges::View>,
    fold: Option<fold::View>,
    nots: Option<nots::View>,
}

impl TopView {
    fn bottom_empty(&self) -> bool {
        self.music.is_none() && self.question.is_none()
    }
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

/// Theme switched, or images arrived (app glyphs drawn as monograms meanwhile): everything again.
pub fn theme_changed(app: &mut App) {
    app.ui.frame.drawn.clear();
    app.ui.frame.nots.values_mut().for_each(|s| s.laid.clear());
    touch(app);
}

/// Repaint after configure / scale change.
pub fn redraw(app: &mut App, role: &Role) {
    app.ui.frame.drawn.remove(role);
    draw(app, role);
}

fn refresh(app: &mut App) {
    use crate::agents::Phase;
    gauges::sync(app);
    let waiting = app.core.agents.list.iter().any(|s| matches!(crate::agents::phase_of(app, s), Phase::NeedsYou | Phase::Background));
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
    top.fold = fold::view(app, &o);
    let v = list_view(app, &o);
    let (w, h) = app.surface_size(role).map_or((list_w(app, &o) as f32, 0.0), |s| (s.0 as f32, s.1 as f32));
    if h > 0.0 && h < SHORT_BELOW {
        top.nots = None;
        top.music = None;
        top.chips.clear();
    }
    let pills = pills_h(app, &o);
    let mut tray = crate::tray::view(app, &o);
    let mut laid = app.ui.frame.nots.get_mut(&o).map(|s| std::mem::take(&mut s.laid)).unwrap_or_default();
    let nl = app.measure(1.0, |_, c| top.nots.as_ref().map(|n| nots::lay(c, &t, n, w, &mut laid)).unwrap_or_default());
    app.ui.frame.nots.entry(o.clone()).or_default().laid = laid;
    // From the bottom up: the notifications, the music, the pills. The background apps follow the last app; a long
    // list scrolls above them.
    let nots_h = nots::height(h, nl.full);
    let nots_y = h - PAD - nots_h;
    let lay = layout(&top, h, pills, nots_h);
    let apps_h = v.len() as f32 * (ROW_H + ROW_GAP);
    let room = (lay.list_bottom - lay.list_top).max(0.0);
    let tray_h = tray.as_mut().map_or(0.0, |v| crate::tray::height(v, room));
    let list_h = (room - tray_h).max(0.0).min(apps_h);
    let tray_y = lay.list_top + list_h;
    app.ui.frame.list_h.insert(o.clone(), list_h);
    let nscroll = nots::clamp(app, &o, nl.full, nots_h, nots_y);
    app.ui.frame.lists.insert(o.clone(), (lay.list_top, lay.list_bottom));
    let bottom = h - lay.bottom_top;
    let moved = app.ui.frame.bottoms.insert(o.clone(), bottom).is_none_or(|b| (b - bottom).abs() > 0.5);
    // Apps that went leave no gap above the rest.
    let scroll = app.ui.frame.scroll.get(&o).copied().unwrap_or(0.0).min((apps_h - ROW_GAP - list_h).max(0.0));
    app.ui.frame.scroll.insert(o.clone(), scroll);
    // The notes fold out under the chips, the tabs under their app; higher up where the column ends.
    let compact = small(app, &o);
    let fold_at = top.fold.as_ref().map(|f| {
        let under = match f {
            fold::View::Notes(_) => lay.chips_y.map_or(MENU_TOP, |y| y + CHIPS_H + 4.0),
            fold::View::Tabs(w) => {
                let i = v.iter().position(|a| a.id == w.win).unwrap_or(0);
                lay.list_top - scroll + i as f32 * (ROW_H + ROW_GAP) + ROW_H + 2.0
            }
        };
        let fh = f.height(compact).min((h - PAD - MENU_TOP).max(0.0));
        (under.min(h - PAD - fh).max(MENU_TOP), fh, f.height(compact))
    });
    let (fold_y, fold_h) = fold_at.map_or((0.0, 0.0), |(y, h, _)| (y, h));
    let max = fold_at.map_or(0.0, |(_, h, all)| all - h);
    let fscroll = app.ui.frame.fold_scroll.0.min(max);
    app.ui.frame.fold_scroll = (fscroll, max);
    let fp = fingerprint(&(&top, &v, &tray, nscroll.to_bits(), fold_y.to_bits(), fscroll.to_bits()), &t, app.surface_size(role), scroll.to_bits() ^ pills.to_bits());
    if app.ui.frame.drawn.get(role) != Some(&fp) {
        if app.present(role, move |app, c, w, h| {
            let mut hits = paint_col(app, c, &t, &top, &v, &lay, list_h, compact, scroll, w, h);
            if let Some(n) = &top.nots {
                nots::paint(c, &t, n, &nl, nots_y, nots_h, nscroll, w, compact, &mut hits);
            }
            if let Some(v) = &tray {
                crate::tray::paint(app, c, &t, v, PAD, tray_y, w - 2.0 * PAD, &mut hits);
                crate::tray::paint_menu(c, &t, v, w, MENU_TOP, h - PAD, &mut hits);
            }
            if let Some(f) = &top.fold {
                fold::paint(app, c, &t, f, fold_y, fold_h, fscroll, w, compact, &mut hits);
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
    /// The status chips' row.
    chips_y: Option<f32>,
    gauges_y: Option<f32>,
    sec_y: f32,
    list_top: f32,
    list_bottom: f32,
    /// The separator above the bottom block.
    bottom_top: f32,
    music_y: Option<f32>,
    question_y: Option<f32>,
}

/// `nots`: height of the notifications at the very bottom.
fn layout(v: &TopView, h: f32, pills: f32, nots: f32) -> Layout {
    let mut y = PAD + CLOCK_H + 4.0;
    let chips_y = (!v.chips.is_empty()).then(|| {
        let at = y;
        y += CHIPS_H + 6.0;
        at
    });
    let gauges_y = v.gauges.as_ref().map(|_| {
        let at = y;
        y += gauges::height(v.small) + 6.0;
        at
    });
    let sec_y = y + 8.0;
    let list_top = sec_y + 12.0;
    // Bottom up: the notifications, the music, a waiting question, the separator.
    let mut b = if nots > 0.0 { h - PAD - nots } else { h - PAD };
    let music_y = v.music.as_ref().map(|_| {
        b -= music_h(v.small) + 12.0;
        b
    });
    let question_y = v.question.as_ref().map(|_| {
        b -= QUESTION_H + 8.0;
        b
    });
    let bottom_top = if v.bottom_empty() { b } else { b - 8.0 };
    let list_bottom = (bottom_top - pills - if pills > 0.0 { 0.0 } else { 4.0 }).max(list_top);
    Layout { chips_y, gauges_y, sec_y, list_top, list_bottom, bottom_top, music_y, question_y }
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
    let over = app.ui.frame.chip.as_ref().filter(|(o, _)| o == output).map(|(_, k)| *k);
    let chip = |hit: FHit, name, glyph: &str, text: String, off, bad| ChipView { hover: over.is_some() && over == chip_key(&hit), hit, name, glyph: glyph.to_string(), text, off, bad, pct: None };
    // Lock, log out, restart, shut down and the switches (do not disturb, stay awake, nightlight):
    // the System menu (B-208: the panel has no System box any more).
    chips.push(chip(FHit::Chip(Chip::System), "System", "\u{f0425}", "lock, power".into(), false, false));
    if let Some(l) = app.core.audio.as_ref().and_then(|a| a.level(crate::audio::Target::Output)) {
        let g = match l.percent {
            _ if l.muted => "\u{f0581}",
            0..34 => "\u{f057f}",
            34..67 => "\u{f0580}",
            _ => "\u{f057e}",
        };
        chips.push(chip(FHit::Chip(Chip::Audio), "Audio", g, if l.muted { "muted".into() } else { format!("{} %", l.percent) }, l.muted, false));
    }
    {
        let wifi_off = app.core.network.as_ref().is_some_and(|n| n.radio.iface.is_some() && !n.radio.enabled);
        let (g, text, bad, _vpn) = draw::net_chip(app.core.sysbus.as_ref().map(|s| &s.state), wifi_off);
        chips.push(chip(FHit::Chip(Chip::Network), "Network", g, text, false, bad));
        if let Some(b) = app.core.bluetooth.as_ref() {
            let powered = b.adapter.as_ref().is_some_and(|a| a.powered);
            let (g, text) = match (powered, b.devices.iter().find(|d| d.connected)) {
                (true, Some(d)) => ("\u{f00b1}", d.name.clone()),
                (true, None) => ("\u{f00af}", "on".into()),
                (false, _) => ("\u{f00b2}", "off".into()),
            };
            chips.push(chip(FHit::Chip(Chip::Bluetooth), "Bluetooth", g, text, !powered, false));
        }
    }
    if let Some(b) = app.core.sysbus.as_ref().and_then(|s| s.state.battery.as_ref()) {
        let low = !b.plugged && b.percent <= 15;
        chips.push(chip(FHit::Chip(Chip::Battery), "Battery", &draw::battery_icon(b.percent, b.charging), format!("{} %", b.percent), false, low));
    }
    // Browser downloads: running ones with their progress, a finished one for a minute.
    let ds = crate::browser::pages::shown_downloads(app);
    if !ds.is_empty() {
        let running: Vec<_> = ds.iter().filter(|d| d.running()).collect();
        let bad = ds.iter().any(|d| d.state == "interrupted");
        chips.push(if running.is_empty() {
            let last = ds.iter().max_by_key(|d| d.id).expect("one");
            chip(FHit::Chip(Chip::Download), "Download", if bad { "\u{f071}" } else { "\u{f00c}" }, last.name().to_string(), false, bad)
        } else {
            let (got, all): (u64, u64) = running.iter().fold((0, 0), |a, d| (a.0 + d.received, a.1 + d.total));
            let pct = (all > 0).then(|| (got * 100 / all).min(100) as u8);
            let what = if running.len() == 1 { running[0].name().to_string() } else { format!("{} files", running.len()) };
            let text = pct.map_or(what.clone(), |p| format!("{p} % · {what}"));
            ChipView { pct, ..chip(FHit::Chip(Chip::Download), "Download", "\u{f019}", text, false, false) }
        });
    }
    if crate::optional::is_on(crate::appinfo::notes::ID) {
        chips.push(chip(FHit::Chip(Chip::Notes), "Notes", I_NOTE, "read or write one".into(), false, false));
    }
    chips.push(chip(FHit::ClipCopy, "Copy", "\u{f018f}", "the selection".into(), false, false));
    chips.push(chip(FHit::ClipPaste, "Paste", "\u{f0192}", "into the window".into(), false, false));
    let prog = crate::media::progress(app).filter(|p| p.length > 0.0).map(|p| ((p.position / p.length).clamp(0.0, 1.0) * 240.0) as u16);
    let music = crate::media::view(app).map(|m| MusicView { title: m.title, artist: m.artist, playing: m.playing, cover: m.cover, prog });
    let mut agents: Vec<Dot> = app
        .core
        .agents
        .list
        .iter()
        .map(|s| Dot::of(crate::agents::phase_of(app, s)))
        .collect();
    agents.sort_by_key(|d| *d as u8);
    let dim = app.ui.frame.blink_off && agents.iter().any(|d| d.blinks());
    let question = crate::approve::waiting(app)
        .map(|(n, at)| (n, crate::approve::hhmm_in(at.saturating_duration_since(std::time::Instant::now()))));
    let tip = over.and_then(|k| {
        let (name, what) = match k {
            "web-back" => ("Back", "one page".to_string()),
            "web-forward" => ("Forward", "one page".into()),
            "web-reload" => ("Reload", "this page".into()),
            "web-star" => ("Bookmark", if web_view(app, output)?.marked { "remove it" } else { "this page" }.into()),
            "web-address" => ("Address", web_view(app, output)?.host),
            "web-tabs" => ("Tabs", "show them".into()),
            "web-new" => ("New tab", "Ctrl+T".into()),
            _ => return None,
        };
        Some((name.to_string(), what))
    });
    TopView { time, date, chips, music, agents, dim, agents_over: over == Some("agents"), small, question, tip, gauges: gauges::view(app), fold: None, nots: nots::view(app, output) }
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
    // What an agent shows: its title is the view's.
    if w.app_id == crate::agents::views::WINDOW {
        return ("Agent view".to_string(), w.title.clone(), Some("\u{f06a9}".into()));
    }
    if let Some(id) = crate::browser::identity(app, w) {
        return id;
    }
    // Nothing else reads the desktop entries before the panel opens: the tiles were letters till then.
    if app.ui.search.apps.apps.is_empty() {
        app.ui.search.apps.refresh();
    }
    let entry = app.ui.search.apps.for_class(&w.app_id).map(|e| (e.name.clone(), e.icon.clone()));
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
    // A coding agent's: which one and its model, in the same place for all (their titles differ and move).
    let title = crate::agents::in_window(app, &addr).map(crate::agents::harness).or_else(|| agent.map(|a| a.label().to_string())).unwrap_or_else(|| w.title.clone());
    let terminal = TERMINALS.contains(&w.app_id.to_lowercase().as_str());
    if terminal && let (Some(dir), _) = crate::appinfo::folder::of(app, w) {
        let name = dir.trim_end_matches('/').rsplit('/').next().unwrap_or(&dir).to_string();
        return (name, title, icon);
    }
    let sub = if title == program { String::new() } else { title };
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
    let hover = app.ui.frame.hover.get(output).copied();
    // A drag's goal (B-217 step 2): a website app to join, or a place of its own.
    let drop = crate::tabdrag::view(app, output).and_then(|(_, t)| t);
    let join = match drop {
        Some(crate::tabdrag::Target::Join(a)) => Some(a),
        _ => crate::dualview::merging(app, output),
    };
    let web = web_view(app, output);
    let over = app.ui.frame.chip.as_ref().filter(|(o, _)| o == output).map(|(_, k)| *k);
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
        let needs = app.core.agents.list.iter().any(|s| s.window.as_deref() == Some(addr.as_str()) && crate::agents::phase_of(app, s) == crate::agents::Phase::NeedsYou);
        // Its agent's state: waiting beats busy beats idle (several sessions in one window).
        let agent = app
            .core
            .agents
            .list
            .iter()
            .filter(|s| s.window.as_deref() == Some(addr.as_str()))
            .map(|s| Dot::of(crate::agents::phase_of(app, s)))
            .min_by_key(|d| *d as u8);
        let (name, mut sub, icon) = identity(app, w);
        let key = crate::appinfo::notes::app_key(app, w.id);
        let n = crate::appinfo::notes::notes_of(app, &key);
        // The Notes window says nothing of the inbox.
        let notes = if key == crate::appinfo::notes::GENERAL { 0 } else { n.notes.len() + usize::from(n.list.is_some()) };
        let tabs = if crate::browser::is_browser(app, w) { crate::browser::tabs_of(app, w.id).len() } else { 0 };
        // The entry's right side says how many tabs it has.
        if let Some(t) = sub.strip_suffix(&format!(" · {tabs} tabs")) {
            sub = t.to_string();
        }
        let dim = agent.is_some_and(Dot::blinks) && app.ui.frame.blink_off;
        let pip = crate::pip::has(app, w.id);
        let pip_ok = crate::pip::can(w);
        let mark = match drop {
            _ if join == Some(w.id) => Some(Mark::Join),
            Some(crate::tabdrag::Target::Own(Some(b))) if b == w.id => Some(Mark::Before),
            Some(crate::tabdrag::Target::Own(None)) if wins.last().is_some_and(|l| l.id == w.id) => Some(Mark::After),
            _ => None,
        };
        let web = web.clone().filter(|v| v.win == w.id);
        let web_over = web.as_ref().and(over);
        out.push(AppView { web, web_over, id: w.id, name, sub, icon, seen, needs, agent, dim, hover: hover == Some(w.id), pip, pip_ok, notes, tabs, mark });
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Painting

/// Text cut to `max` with an ellipsis; returns its width.
fn fitted(c: &mut Canvas, x: f32, cy: f32, s: &str, f: luneo_render::Font, max: f32, col: Rgba) -> f32 {
    let s = draw::fit(c, s, f, max);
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
        let f = draw::icon((size * 0.6).round());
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
    let f = draw::ui(t, (size * 0.47).round(), true);
    let w = c.measure(&letter, f);
    c.text(x + (size - w) / 2.0, y + size / 2.0, &letter, f, col);
}


/// luneo's own mark for a coding agent.
pub(crate) fn agent_mark(c: &mut Canvas, t: &Theme, x: f32, y: f32, s: f32, r: f32, a: &crate::optional::Agent) {
    luneo_render::marks::agent(c, t, [x, y, s, r], a.command(), a.label(), mono_colour(a.command()));
}

#[allow(clippy::too_many_arguments)]
fn paint_col(app: &App, c: &mut Canvas, t: &Theme, top: &TopView, v: &[AppView], lay: &Layout, list_h: f32, compact: bool, scroll: f32, w: f32, h: f32) -> Hits {
    let mut hits = Hits::default();
    c.rect(0.0, 0.0, w, h, t.surface);
    paint_head(c, t, top, lay, w, &mut hits);
    if let (Some(g), Some(y)) = (&top.gauges, lay.gauges_y) {
        gauges::paint(c, t, g, y, w, top.small);
    }
    paint_list(app, c, t, v, lay, list_h, compact, scroll, w, &mut hits);
    paint_bottom(c, t, top, lay, w, &mut hits);
    hits
}

/// Clock and date, the agent dots.
fn paint_head(c: &mut Canvas, t: &Theme, v: &TopView, lay: &Layout, w: f32, hits: &mut Hits) {
    let cy = PAD + CLOCK_H / 2.0;
    let x0 = PAD + 4.0;
    let tw = c.text(x0, cy, &v.time, draw::num(t, 22.0, true), if t.accent_figures { t.accent } else { t.text });
    let (day, rest) = v.date.split_once(' ').unwrap_or((v.date.as_str(), ""));
    let df = draw::ui(t, t.fs_label, false);
    let dx = x0 + tw + 10.0;
    // The chip under the pointer says here what it is and its value.
    // The agent dots likewise. A chip's value takes the dots' room too.
    let chip = v.chips.iter().find(|c| c.hover);
    let room = w - PAD - dx;
    let date_w = c.measure(rest, df).max(c.measure(day, df));
    let dots = if chip.is_none() && v.tip.is_none() { paint_dots(c, t, v, w - PAD - 2.0, room - date_w - if v.small { 9.0 } else { 14.0 }) } else { None };
    let said = v.agents_over.then(|| agents_text(&v.agents));
    let (one, two, col) = match (chip, &said) {
        (Some(c), _) => (c.name, c.text.as_str(), t.text),
        (_, Some((n, what))) => (n.as_str(), what.as_str(), t.text),
        _ if let Some((n, what)) = &v.tip => (n.as_str(), what.as_str(), t.text),
        _ => (day, rest, t.muted),
    };
    let room = dots.map_or(room, |x| x - 6.0 - dx);
    fitted(c, dx, cy - 7.0, one, df, room, t.muted);
    fitted(c, dx, cy + 7.0, two, df, room, col);
    hits.push(0.0, PAD, w, CLOCK_H, FHit::Clock);
    if let Some(x) = dots {
        hits.push(x - 6.0, PAD, w - x + 6.0, CLOCK_H, FHit::Agents);
    }
    if let Some(y) = lay.chips_y {
        paint_chips(c, t, &v.chips, y, w, hits);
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
    let d = Dot::of(phase);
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
            // Nobody sees it with the displays off or behind the lock screen: no repaint then.
            if !app.core.idle.screens_off && app.core.lock.state == crate::lock::State::Unlocked {
                touch(app);
            }
            TimeoutAction::ToDuration(HALF)
        })
        .ok();
}

/// The agent sessions beside the date, one dot each in two rows (waiting ones first, down then right), ending at
/// `right`, at most `room` wide; "+" when there are more. Returns where they start.
fn paint_dots(c: &mut Canvas, t: &Theme, v: &TopView, right: f32, room: f32) -> Option<f32> {
    let (d, pitch) = if v.small { (6.0, 8.0) } else { (8.0, 14.0) };
    let n = v.agents.len();
    let (shown, cols) = dot_grid(n, room, d, pitch);
    if cols == 0 {
        return None;
    }
    let x0 = right - (cols - 1) as f32 * pitch - d;
    let cy = PAD + CLOCK_H / 2.0;
    let at = |i: usize| (x0 + (i / 2) as f32 * pitch, cy + if i % 2 == 0 { -7.0 } else { 7.0 });
    for (i, dot) in v.agents.iter().take(shown).enumerate() {
        let (x, y) = at(i);
        if *dot == Dot::Waits && !v.dim {
            let h = d + 4.0;
            c.rrect(x - 2.0, y - h / 2.0, h, h, h / 2.0, mix(t.warn, 0.25));
        }
        c.rrect(x, y - d / 2.0, d, d, d / 2.0, dot_colour(t, *dot, v.dim));
    }
    if shown < n {
        let (x, y) = at(shown);
        let f = draw::ui(t, t.fs_label, false);
        let pw = c.measure("+", f);
        c.text(x + (d - pw) / 2.0, y, "+", f, t.muted);
    }
    Some(x0)
}

/// How many of `n` dots show in two rows `room` wide, and in how many columns (at most 6). With more than fit the last
/// place is the "+".
fn dot_grid(n: usize, room: f32, d: f32, pitch: f32) -> (usize, usize) {
    let cols = if room < d { 0 } else { (((room - d) / pitch) as usize + 1).min(6) };
    if n <= cols * 2 { (n, n.div_ceil(2)) } else { ((cols * 2).saturating_sub(1), cols) }
}

/// What the dots say with the pointer on them.
fn agents_text(all: &[Dot]) -> (String, String) {
    let n = |d: Dot| all.iter().filter(|x| **x == d).count();
    let (waits, works) = (n(Dot::Waits), n(Dot::Works));
    let all = all.len();
    match (waits, works) {
        (0, 0) => ("idle".into(), format!("all {all}")),
        (0, w) => (format!("{w} busy"), format!("of {all}")),
        (w, _) => (format!("{w} waits"), format!("of {all}")),
    }
}

/// The app list (`list_h` high) below the section line, scrolled. Every entry has the same height.
#[allow(clippy::too_many_arguments)]
fn paint_list(app: &App, c: &mut Canvas, t: &Theme, v: &[AppView], lay: &Layout, list_h: f32, compact: bool, scroll: f32, w: f32, hits: &mut Hits) {
    let ly = lay.sec_y;
    let lf = draw::ui(t, t.fs_label, false);
    c.text(PAD + 8.0, ly, "Apps", lf, t.muted);
    let count = v.len().to_string();
    let cw = c.measure(&count, lf);
    c.text(w - PAD - 8.0 - cw, ly, &count, lf, t.faint);
    let top = lay.list_top;
    let h = top + list_h;
    c.clip(0.0, top, w, (h - top).max(0.0));
    let mut y = top - scroll;
    let nf = draw::ui(t, 13.0, false);
    let subf = draw::ui(t, t.fs_label, false);
    for a in v {
        if y + ROW_H >= top && y < h {
            let (x0, rw) = (PAD, w - 2.0 * PAD);
            if matches!(a.seen, Seen::Here | Seen::Focused) {
                c.rrect(x0, y, rw, ROW_H, 8.0, t.surface_hi);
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
                Some(Mark::After) => c.rrect(x0 + 4.0, y + ROW_H + ROW_GAP / 2.0 - 1.0, rw - 8.0, 2.0, 1.0, t.accent),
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
            // A website app in front: its symbols have the second line, the other controls the first.
            let mid = y + ROW_H / 2.0 - if a.web.is_some() { 9.0 } else { 0.0 };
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
            // How many tabs or notes it has, on the right.
            if a.web.is_none() && a.tabs.max(a.notes) > 0 && close.is_none() && pip.is_none() {
                let tabs = a.tabs > 1;
                let (s, g) = if !tabs { (a.notes.to_string(), I_NOTE) } else if compact { (a.tabs.to_string(), "") } else { (format!("{} tabs", a.tabs), "") };
                if tabs || a.notes > 0 {
                    let mf = draw::icon(11.0);
                    let sw = c.measure(&s, subf);
                    let gw = if g.is_empty() { 0.0 } else { c.measure(g, mf).max(11.0) + 5.0 };
                    let mx = x0 + rw - 8.0 - sw;
                    c.text(mx, y + ROW_H / 2.0, &s, subf, t.faint);
                    c.text(mx - gw, y + ROW_H / 2.0, g, mf, t.faint);
                    maxw -= sw + gw + 6.0;
                }
            }
            let cy = y + ROW_H / 2.0;
            let sub = if a.needs { "needs you".to_string() } else { a.sub.clone() };
            let name_col = if a.seen == Seen::Hidden { t.muted } else { t.text };
            // The small list shows names only, unless two apps share one.
            let twin = compact && v.iter().filter(|b| b.name == a.name).count() > 1;
            if a.web.is_some() {
                fitted(c, nx, cy - 9.0, &a.name, nf, maxw, name_col);
            } else if compact && !twin && !a.needs || sub.is_empty() {
                fitted(c, nx, cy, &a.name, nf, maxw, name_col);
            } else {
                fitted(c, nx, cy - 8.0, &a.name, nf, maxw, name_col);
                fitted(c, nx, cy + 9.0, &sub, subf, maxw, if a.needs { t.warn } else { t.muted });
            }
            hits.push(x0, y.max(top), rw, (y + ROW_H).min(h) - y.max(top), FHit::App(a.id));
            if let Some(v) = &a.web {
                paint_web(c, t, v, a.web_over, nx - 5.0, cy + 10.0, x0 + rw - 6.0, compact, (top, h), hits);
            }
            if let Some((cx, cw)) = close
                && mid - cw / 2.0 >= top
                && mid + cw / 2.0 <= h
            {
                c.rrect(cx, mid - cw / 2.0, cw, cw, 6.0, t.surface_2);
                let g = "\u{f00d}";
                let gf = draw::icon(11.0);
                let gw = c.measure(g, gf);
                c.text(cx + (cw - gw) / 2.0, mid, g, gf, t.muted);
                hits.push(cx, mid - cw / 2.0, cw, cw, FHit::Close(a.id));
            }
            if let Some((px, pw)) = pip
                && mid - pw / 2.0 >= top
                && mid + pw / 2.0 <= h
            {
                // On: accent, a click ends it; off (hovered): muted, a click starts it.
                if a.pip {
                    c.rrect(px, mid - pw / 2.0, pw, pw, 6.0, t.accent.with_alpha(0.2));
                } else {
                    c.rrect(px, mid - pw / 2.0, pw, pw, 6.0, t.surface_2);
                }
                let g = "\u{f2d2}";
                let gf = draw::icon(11.0);
                let gw = c.measure(g, gf);
                c.text(px + (pw - gw) / 2.0, mid, g, gf, if a.pip { t.accent } else { t.muted });
                hits.push(px, mid - pw / 2.0, pw, pw, FHit::Pip(a.id));
            }
        }
        y += ROW_H + ROW_GAP;
    }
    c.unclip();
}

/// The browser's controls in the entry of the website app in front, small symbols from `x` on: back, forward, reload,
/// bookmark, address; at `right` its tabs, or a new one. The narrow column keeps some for the fold.
#[allow(clippy::too_many_arguments)]
fn paint_web(c: &mut Canvas, t: &Theme, v: &WebView, over: Option<&str>, x: f32, cy: f32, right: f32, small: bool, (top, bottom): (f32, f32), hits: &mut Hits) {
    let (bw, bh) = WEB_BTN;
    let y = cy - bh / 2.0;
    if y < top || y + bh > bottom {
        return;
    }
    let f = draw::icon(11.0);
    let mut cell = |c: &mut Canvas, x: f32, w: f32, g: &str, label: &str, col: Rgba, hit: FHit| {
        if chip_key(&hit).is_some_and(|k| over == Some(k)) {
            c.rrect(x, y, w, bh, 5.0, t.surface_2);
        }
        let lf = draw::ui(t, t.fs_label, false);
        let lw = if label.is_empty() { 0.0 } else { c.measure(label, lf) + 4.0 };
        let gx = x + (w - lw - c.measure(g, f)) / 2.0;
        c.text(gx, cy, label, lf, col);
        c.text(gx + lw, cy, g, f, col);
        hits.push(x, y, w, bh, hit);
    };
    // The address: a mark only when it isn't encrypted.
    let address = if v.secure == Some(false) { ("\u{f09c}", t.warn) } else { ("\u{f0349}", t.muted) };
    let star = if v.marked { ("\u{f005}", t.accent) } else { ("\u{f006}", t.muted) };
    let all = [
        ("\u{f060}", t.muted, FHit::WebBack(v.win), true),
        ("\u{f061}", t.muted, FHit::WebForward(v.win), !small),
        ("\u{f021}", if v.loading { t.accent } else { t.muted }, FHit::WebReload(v.win), true),
        (star.0, star.1, FHit::WebStar(v.win), !small),
        (address.0, address.1, FHit::WebAddress(v.win), true),
    ];
    let mut bx = x;
    for (g, col, hit, _) in all.into_iter().filter(|a| a.3) {
        cell(c, bx, bw, g, "", col, hit);
        bx += bw;
    }
    let n = v.tabs.len() + v.more;
    if n > 1 || small {
        let w = if n > 1 { 32.0 } else { bw };
        cell(c, right - w, w, "\u{f078}", &if n > 1 { n.to_string() } else { String::new() }, t.muted, FHit::Unfold(v.win));
    } else {
        cell(c, right - bw, bw, "\u{f067}", "", t.muted, FHit::WebNewTab(v.win));
    }
}

/// The separator, a waiting question and the music.
fn paint_bottom(c: &mut Canvas, t: &Theme, v: &TopView, lay: &Layout, w: f32, hits: &mut Hits) {
    if !v.bottom_empty() {
        c.rect(PAD, lay.bottom_top, w - 2.0 * PAD, t.border.max(1.0), t.line);
    }
    if let (Some((n, at)), Some(y)) = (&v.question, lay.question_y) {
        let (x, rw) = (PAD, w - 2.0 * PAD);
        let cy = y + QUESTION_H / 2.0;
        c.border(x, y, rw, QUESTION_H, 8.0, 1.0, t.accent);
        let gf = draw::icon(13.0);
        c.text(x + 10.0, cy, "\u{f0f3}", gf, t.accent);
        let tf = draw::ui(t, 12.0, false);
        let aw = c.measure(at, tf);
        c.text(x + rw - 10.0 - aw, cy, at, tf, t.muted);
        let s = if *n == 1 { "1 question waiting".to_string() } else { format!("{n} questions waiting") };
        fitted(c, x + 30.0, cy, &s, tf, rw - 50.0 - aw, t.accent);
        hits.push(x, y, rw, QUESTION_H, FHit::Question);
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
            let gw = c.measure(g, draw::icon(14.0));
            c.text(x + (art - gw) / 2.0, cy, g, draw::icon(14.0), t.accent);
        }
        // Previous, play/pause, next from the right (the small frame: play/pause only).
        let pg = if m.playing { I_PAUSE } else { I_PLAY };
        let pf = draw::icon(14.0);
        let sf = draw::icon(12.0);
        let bw = 20.0;
        let mut bx = w - PAD - bw;
        let buttons: &[(&str, FHit)] =
            if v.small { &[(pg, FHit::MusicPlay)] } else { &[(I_NEXT, FHit::MusicNext), (pg, FHit::MusicPlay), (I_PREV, FHit::MusicPrev)] };
        for (g, h) in buttons {
            let (f, col) = if *h == FHit::MusicPlay { (pf, t.accent) } else { (sf, t.text) };
            let gw = c.measure(g, f);
            c.text(bx + (bw - gw) / 2.0, cy, g, f, col);
            hits.push(bx, y, bw, mh, h.clone());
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
        let tf = draw::ui(t, 12.0, false);
        if v.small {
            fitted(c, tx, cy, &m.title, tf, tw, t.text);
        } else {
            fitted(c, tx, cy - 7.0, &m.title, tf, tw, t.text);
            fitted(c, tx, cy + 8.0, &m.artist, draw::ui(t, t.fs_label, false), tw, t.muted);
        }
        hits.push(PAD, y, px - 8.0 - PAD, mh, FHit::Music);
    }
}

/// The status chips: symbols only, side by side over the whole width. Under the pointer one names itself beside the clock.
fn paint_chips(c: &mut Canvas, t: &Theme, chips: &[ChipView], y: f32, w: f32, hits: &mut Hits) {
    let cw = (w - 2.0 * PAD) / chips.len().max(1) as f32;
    let f = draw::icon(if cw < 19.0 { 14.0 } else { 16.0 });
    for (i, ch) in chips.iter().enumerate() {
        let x = PAD + i as f32 * cw;
        if ch.hover {
            c.rrect(x, y, cw, CHIPS_H, 7.0, t.surface_hi);
        }
        // The accent is for what wants a look: downloads.
        let col = if ch.bad {
            t.warn
        } else if ch.hit == FHit::Chip(Chip::Download) {
            t.accent
        } else if ch.off {
            t.faint
        } else {
            t.text
        };
        let gw = c.measure(&ch.glyph, f);
        c.text(x + (cw - gw) / 2.0, y + CHIPS_H / 2.0, &ch.glyph, f, col);
        if let Some(p) = ch.pct {
            let lw = cw - 8.0;
            c.rrect(x + 4.0, y + CHIPS_H - 3.0, lw, 2.0, 1.0, t.line);
            c.rrect(x + 4.0, y + CHIPS_H - 3.0, lw * p.min(100) as f32 / 100.0, 2.0, 1.0, t.accent);
        }
        hits.push(x, y, cw, CHIPS_H, ch.hit.clone());
    }
}

/// The app's tab rows, folded out (B-217): tile and title, the shown one marked with its ×;
/// a dot while loading, a speaker while playing sound; "+ N more", "+ New tab".
/// Returns where an open tab menu goes (x, y, width, tab): painted after everything else.
#[allow(clippy::too_many_arguments)]
fn paint_tabs(app: &App, c: &mut Canvas, t: &Theme, v: &WebView, x0: f32, y0: f32, w: f32, hits: &mut Hits) -> Option<(f32, f32, f32, u32)> {
    let tf = draw::ui(t, 12.0, false);
    let gf = draw::icon(10.0);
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
        hits.push(x0, y, w, TAB_H, FHit::WebTab(r.win));
        let isz = 14.0;
        tile(app, c, t, x0 + 6.0, cy - isz / 2.0, isz, r.icon.as_deref(), &r.site);
        let mut right = x0 + w - 6.0;
        if r.on {
            let g = "\u{f00d}";
            let gw = c.measure(g, gf);
            c.text(right - gw, cy, g, gf, t.faint);
            hits.push(right - 16.0, y, 16.0 + 6.0, TAB_H, FHit::WebTabClose(r.win));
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
        let kf = draw::num(t, 11.0, false);
        let kw = if key.is_empty() { 0.0 } else { c.measure(key, kf) };
        if kw > 0.0 {
            c.text(x0 + w - 6.0 - kw, cy, key, kf, t.faint);
        }
        let tx = x0 + 6.0 + 14.0 + 7.0;
        fitted(c, tx, cy, &label, tf, (x0 + w - 6.0 - kw - 6.0 - tx).max(0.0), t.faint);
        hits.push(x0, y, w, TAB_H, hit);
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
    let tf = draw::ui(t, 12.0, false);
    let need = items.iter().map(|i| c.measure(i.1, tf)).fold(0.0, f32::max) + 37.0 + 8.0;
    let x0 = if w < need { (x0 - (need - w)).max(4.0) } else { x0 };
    let w = w.max(need);
    c.rrect(x0 + 1.0, y0 + 2.0, w, h, 8.0, Rgba(0, 0, 0, 60));
    c.rrect(x0, y0, w, h, 8.0, t.surface);
    c.border(x0, y0, w, h, 8.0, 1.0, t.line_strong);
    let gf = draw::icon(10.0);
    let mut y = y0 + 4.0;
    for (g, label, hit) in items {
        let cy = y + TAB_H / 2.0;
        let gw = c.measure(g, gf);
        c.text(x0 + 8.0 + (14.0 - gw) / 2.0, cy, g, gf, t.muted);
        fitted(c, x0 + 8.0 + 14.0 + 7.0, cy, label, tf, w - 37.0, t.text);
        hits.push(x0, y, w, TAB_H, hit);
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

/// The column on the left of an output.
pub static SURFACE: Surface = Surface { draw: redraw, pointer, images: theme_changed, ..SILENT };

fn pointer(app: &mut App, ev: &Input) {
    match ev {
        Input::Click(r, x, y) => {
            let out = output_of(r).unwrap_or_default().to_string();
            let h = hit_at(app, r, *x, *y);
            if crate::tray::menu_open(app, &out) {
                match h {
                    Some(h @ (FHit::TrayEntry(_) | FHit::TrayBack)) => crate::tray::act(app, &out, &h),
                    Some(FHit::TrayMenu) => {}
                    _ => crate::tray::close_menu(app),
                }
                return;
            }
            // An open tab menu: its entries act, a click anywhere else only closes it.
            if crate::tabdrag::menu(app, &out).is_some() {
                match h {
                    Some(h @ (FHit::TabOwn(_) | FHit::TabMenuClose(_))) => crate::tabdrag::menu_act(app, &out, &h),
                    _ => {
                        crate::tabdrag::close_menu(app);
                    }
                }
                return;
            }
            // What is folded out goes with a click beside it.
            if fold::is_open(app, &out) && !fold::holds(app, &out, *x, *y) && !matches!(h, Some(FHit::Unfold(_) | FHit::Chip(Chip::Notes))) {
                fold::close(app);
            }
            match h {
                // An app shows on release: a press that moves on drags it into the app area
                // (B-199 3, crate::dualview); a tab row likewise (crate::tabdrag).
                Some(FHit::App(id)) => crate::dualview::press(app, &out, id, *x, *y),
                Some(FHit::WebTab(w)) => crate::tabdrag::press(app, &out, w, *x, *y),
                Some(h) => act(app, &out, h),
                None => {}
            }
        }
        Input::RightClick(r, x, y) => {
            let out = output_of(r).unwrap_or_default().to_string();
            match hit_at(app, r, *x, *y) {
                Some(FHit::TrayMenu | FHit::TrayBack | FHit::TrayEntry(_)) => {}
                _ if crate::tray::menu_open(app, &out) => crate::tray::close_menu(app),
                Some(FHit::WebTab(w) | FHit::WebTabClose(w)) => crate::tabdrag::open_menu(app, &out, w),
                Some(FHit::Tray(uid)) => crate::tray::open_menu(app, &out, uid),
                Some(FHit::Item(id) | FHit::ItemClose(id) | FHit::ItemFold(id) | FHit::ItemAct(id, _)) => nots::right_click(app, &out, &id),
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
        }
        Input::Motion(r @ Role::FrameList(o), x, y) => {
            let o = o.clone();
            let hit = hit_at(app, r, *x, *y);
            let over = match hit {
                Some(FHit::App(id) | FHit::Close(id) | FHit::Pip(id) | FHit::WebBack(id) | FHit::WebForward(id) | FHit::WebReload(id)) => Some(id),
                // The same in the fold: its app stays marked.
                Some(FHit::WebStar(id) | FHit::WebAddress(id) | FHit::Unfold(id) | FHit::WebNewTab(id)) => Some(id),
                _ => None,
            };
            set_chip(app, &o, hit.as_ref().and_then(chip_key));
            crate::tray::set_hover(app, &o, hit.as_ref());
            nots::set_hover(app, &o, match &hit {
                Some(FHit::Item(id) | FHit::ItemClose(id) | FHit::ItemFold(id) | FHit::ItemAct(id, _)) => Some(id.clone()),
                _ => None,
            });
            set_hover(app, &o, over);
            app.ui.frame.at = Some((o.clone(), *y));
            if crate::tabdrag::motion(app, &o, *x, *y) {
                // A tab dragged out of the fold: the apps below it take the drop.
                if fold::is_open(app, &o) && !fold::holds(app, &o, *x, *y) {
                    fold::close(app);
                }
            } else {
                crate::dualview::motion(app, &o, *x, *y);
            }
        }
        Input::Leave(Role::FrameList(o)) => {
            let o = o.clone();
            set_hover(app, &o, None);
            set_chip(app, &o, None);
            nots::set_hover(app, &o, None);
            fold::close(app);
            crate::tabdrag::close_menu(app);
            crate::tray::left(app);
        }
        Input::Release(r, ..) => {
            let out = output_of(r).unwrap_or_default().to_string();
            if crate::tabdrag::release(app, &out) {
                return;
            }
            if let Some((out, id)) = crate::dualview::release(app) {
                act(app, &out, FHit::App(id));
            }
        }
        Input::Scroll(r @ Role::FrameList(o), dy) => {
            let o = o.clone();
            if crate::tray::menu_open(app, &o) {
                let room = app.surface_size(r).map_or(0.0, |s| s.1 as f32) - PAD - MENU_TOP;
                crate::tray::scroll(app, &o, *dy as f32, room);
                return;
            }
            if fold::is_open(app, &o) {
                fold::scroll(app, *dy as f32);
                let r = r.clone();
                draw(app, &r);
                return;
            }
            let avail = app.ui.frame.list_h.get(&o).copied().unwrap_or(0.0);
            if app.ui.frame.at.as_ref().is_some_and(|(a, y)| *a == o && nots::holds(app, &o, *y)) {
                nots::scroll(app, &o, *dy as f32);
            } else {
                let max = (list_len(app) as f32 * (ROW_H + ROW_GAP) - ROW_GAP - avail).max(0.0);
                let s = app.ui.frame.scroll.entry(o).or_insert(0.0);
                *s = (*s + dy).clamp(0.0, max);
            }
            let r = r.clone();
            draw(app, &r);
        }
        _ => {}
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

/// The key of the status chip a hit belongs to (the agent dots speak up the same way).
fn chip_key(h: &FHit) -> Option<&'static str> {
    match h {
        FHit::Chip(c) => Some(c.key()),
        FHit::ClipCopy => Some("copy"),
        FHit::ClipPaste => Some("paste"),
        FHit::Agents => Some("agents"),
        FHit::WebBack(_) => Some("web-back"),
        FHit::WebForward(_) => Some("web-forward"),
        FHit::WebReload(_) => Some("web-reload"),
        FHit::WebStar(_) => Some("web-star"),
        FHit::WebAddress(_) => Some("web-address"),
        FHit::WebNewTab(_) => Some("web-new"),
        FHit::Unfold(_) => Some("web-tabs"),
        _ => None,
    }
}

fn set_chip(app: &mut App, o: &str, key: Option<&'static str>) {
    let old = app.ui.frame.chip.as_ref().filter(|(a, _)| a == o).map(|(_, k)| *k);
    if old != key {
        app.ui.frame.chip = key.map(|k| (o.to_string(), k));
        touch(app);
    }
}

/// Where the pointer is over output `o`'s column (y).
pub fn pointer_y(app: &App, o: &str) -> Option<f32> {
    app.ui.frame.at.as_ref().filter(|(a, _)| a == o).map(|(_, y)| *y)
}

/// Copy or Paste in the window that has the keyboard (the frame never takes it).
fn clip_key(app: &mut App, paste: bool) {
    let Err(e) = crate::clipboard::key_in_focused(app, paste) else { return };
    eprintln!("luneod: frame: {e}");
    let req = crate::notify::Request {
        app: "Clipboard".into(),
        summary: if paste { "Nothing to paste into".into() } else { "Nothing to copy from".into() },
        body: crate::notify::markup::escape(&format!("{e}: click the window first.")),
        icon: "edit-paste".into(),
        tag: Some("luneo-clip-key".into()),
        timeout: 3000,
        ..Default::default()
    };
    crate::notify::notify(app, req);
}

fn list_len(app: &App) -> usize {
    app.core.wm.apps.len()
}

fn act(app: &mut App, out: &str, h: FHit) {
    // What opens something of its own needs the fold no more (its spot stays known until the next
    // paint: the note editor opens there).
    if matches!(h, FHit::Note(..) | FHit::WebNewTab(_) | FHit::WebMore(_) | FHit::WebAddress(_)) {
        fold::close(app);
    }
    match h {
        FHit::App(id) => {
            if crate::search::is_open(app) {
                crate::panel::close(app);
            }
            // Shift+click: beside the focused app, like Super+Shift+N (Take 10 #86).
            // luneo-wm reports the person's keyboard; an agent's shift comes from its own click.
            let beside = app.core.wm.mods & luneo_wmconf::binds::MOD_SHIFT != 0 || crate::capture::control::shift_clicked(app);
            crate::wmc::show_app(app, id, out, beside);
        }
        FHit::Note(key, None) => open_note(app, out, &key),
        FHit::Note(_, Some(id)) => {
            fold::close(app);
            crate::appinfo::notes::open(app, id);
        }
        FHit::AllNotes => {
            fold::close(app);
            let call = luneo_proto::Call { name: "notes.open".into(), params: serde_json::json!({}) };
            if let Err(e) = crate::actions::run(app, call, false, false, true) {
                eprintln!("luneod: notes: {}", e.message);
            }
        }
        FHit::Chip(Chip::Notes) => fold::toggle(app, out, fold::Open::Notes),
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
            if crate::search::is_open(app) {
                crate::panel::close(app);
            }
            crate::wmc::show_tab(app, w);
        }
        FHit::WebTabClose(w) => crate::browser::close_tab(app, w),
        FHit::TabOwn(w) => crate::browser::tabs::own_app(app, w, out),
        FHit::ClipCopy => clip_key(app, false),
        FHit::ClipPaste => clip_key(app, true),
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
        FHit::Chip(Chip::Download) => {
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
        FHit::Fold => {}
        FHit::Unfold(win) => fold::toggle(app, out, fold::Open::Tabs(win)),
        FHit::Item(_) | FHit::ItemClose(_) | FHit::ItemFold(_) | FHit::ItemAct(..) | FHit::ItemsClear | FHit::ItemsQuiet => nots::act(app, out, &h),
        FHit::Agents => {
            if let Some(m) = crate::optional::by_mode("agents") {
                let _ = crate::optional::show(app, m, false, false);
            }
        }
        FHit::Question => crate::approve::recall(app),
        FHit::Clock | FHit::Chip(Chip::Battery) => crate::search::open_mode(app, Some(out.to_string()), Mode::All),
        FHit::Chip(c) => crate::search::open_mode(app, Some(out.to_string()), Mode::parse(c.key()).unwrap_or(Mode::All)),
        FHit::Music => crate::media::open_player(app),
    }
}

/// Opens the small editor over the column for a new note of `key`.
fn open_note(app: &mut App, out: &str, key: &str) {
    let role = Role::FrameList(out.to_string());
    let rect = app.hits(&role).and_then(|h| h.regions().iter().find(|(_, x)| *x == Hit::Frame(FHit::Note(key.to_string(), None))).map(|(r, _)| *r));
    let Some(r) = rect else { return };
    crate::appinfo::note::open(app, out, key, [r[0], r[1], r[2], r[3]]);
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
    let mut items = Vec::new();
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
                if let Hit::Frame(f @ (FHit::Unfold(_) | FHit::Fold | FHit::Note(..) | FHit::WebBack(_) | FHit::WebForward(_) | FHit::WebReload(_) | FHit::WebStar(_) | FHit::WebAddress(_) | FHit::WebTab(_) | FHit::WebNewTab(_) | FHit::ItemsClear | FHit::ItemsQuiet | FHit::Item(_) | FHit::ItemFold(_) | FHit::ItemClose(_) | FHit::ItemAct(..) | FHit::Chip(_) | FHit::ClipCopy | FHit::ClipPaste | FHit::Agents)) = h {
                    let g = [gx + rect[0] as f64, gy + rect[1] as f64, rect[2] as f64, rect[3] as f64];
                    items.push(serde_json::json!({ "output": o, "hit": format!("{f:?}"), "rect": g }));
                }
                if let Hit::Frame(FHit::App(id)) = h {
                    let g = [gx + rect[0] as f64, gy + rect[1] as f64, rect[2] as f64, rect[3] as f64];
                    apps.push(serde_json::json!({ "output": o, "id": id, "rect": g }));
                }
            }
        }
    }
    serde_json::json!({ "surfaces": surfaces, "apps": apps, "tray": tray, "calm": items, "gauges": gauges::state(app) })
}

/// luneo's own apps by name (they have no desktop entry).
fn own_name(app_id: &str) -> Option<&'static str> {
    match app_id {
        id => crate::optional::by_window(id).map(|m| &*m.name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dots_fit_beside_the_date() {
        assert_eq!(dot_grid(3, 90.0, 8.0, 14.0), (3, 2));
        assert_eq!(dot_grid(12, 90.0, 8.0, 14.0), (12, 6));
        // More than fit: the last place is the "+".
        assert_eq!(dot_grid(13, 90.0, 8.0, 14.0), (11, 6));
        assert_eq!(dot_grid(9, 23.0, 6.0, 8.0), (5, 3));
        assert_eq!(dot_grid(2, 3.0, 8.0, 14.0), (0, 0));
    }
}
