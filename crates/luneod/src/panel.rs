//! Painting of the status pieces the card shows (meters, network, battery), its feed (needs,
//! media, notifications) and the incoming toasts (M1 mockup, docs/design-tokens.md). Pure
//! layout; surfaces and state live in `app`/`ui`/`card`.

use luneo_render::{Canvas, Font, SpanStyle};

use crate::items::{self, Item, Kind, Urgency};
use crate::status::Load;
use crate::sysbus::{NetKind, SysState};
use crate::theme::{ICON_FONT, Theme};

/// Toast width.
pub const COL_W: f32 = 380.0;
/// Toasts' distance from the top edge.
const TOAST_TOP: f32 = 30.0;
const TOAST_GAP: f32 = 8.0;
/// Tallest notification preview image.
const PREVIEW_MAX_H: f32 = 160.0;

const I_BAT_ALERT: &str = "\u{f0083}";
const I_BAT_CHARGING: &str = "\u{f0084}";
const I_WIFI: [&str; 5] = ["\u{f092f}", "\u{f091f}", "\u{f0922}", "\u{f0925}", "\u{f0928}"];
const I_WIFI_OFF: &str = "\u{f05aa}";
const I_ETHERNET: &str = "\u{f0200}";
const I_LAN_OFF: &str = "\u{f0319}";
const I_VPN: &str = "\u{f0483}";
const I_VPN_OFF: &str = "\u{f099e}";
const I_CPU: &str = "\u{f061a}";
const I_MEM: &str = "\u{f035b}";
const I_BELL: &str = "\u{f009a}";
const I_AGENT: &str = "\u{f06a9}";
const I_CLOSE: &str = "\u{f0156}";
/// Body text shown per notification (characters).
const BODY_MAX: usize = 320;

/// Battery icon for a percentage (md-battery_10 … md-battery).
pub(crate) fn battery_icon(p: u8, charging: bool) -> String {
    if charging {
        return I_BAT_CHARGING.into();
    }
    if p <= 5 {
        return I_BAT_ALERT.into();
    }
    let step = ((p as u32 + 5) / 10).clamp(1, 10);
    char::from_u32(if step == 10 { 0xf0079 } else { 0xf007a + step - 1 }).map_or_else(String::new, String::from)
}

fn item_icon(it: &Item) -> &'static str {
    match it.source.as_str() {
        "battery" => I_BAT_ALERT,
        "network" => I_LAN_OFF,
        "vpn" => I_VPN_OFF,
        "load" if it.id.ends_with("memory") => I_MEM,
        "load" => I_CPU,
        s if s.contains("agent") || s.contains("claude") => I_AGENT,
        _ => I_BELL,
    }
}

/// What a click at a spot means.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    /// The frame's status line or app list (B-199).
    Frame(crate::frame::FHit),
    Workspace(i64),
    /// Overview: a window rectangle / a minimized window (address).
    OvWin(String),
    OvMin(String),
    /// Agents block: a Claude Code session (pid).
    Agent(i64),
    /// A button on an agent's card.
    AgentBtn(i64, crate::agents::Btn),
    /// An agent lane's card (id) and a button on it (B-196).
    Lane(u64),
    LaneBtn(u64, crate::lanes::Btn),
    Item(String),
    Dismiss(String),
    ClearAll,
    /// "N quiet" line: folds / unfolds the quiet notifications (B-060).
    QuietFold,
    /// Notifications header: AI summary of the feed (B-060).
    Summarize,
    /// Inside the card where nothing reacts (a click there doesn't close it).
    Open,
    /// The card's search field (a click puts the keyboard back into it).
    Search,
    /// The microphone at the end of the search field: dictation into the field on/off.
    Mic,
    /// Row of the card's main list (index into the shown list).
    Row(usize),
    /// Chats mode (B-116): a chat in the list, the message input, a media message (id).
    /// A row of the chat list: its index at paint time and the chat's id (the list re-sorts with every
    /// message, so clicks and drops go by the id).
    ChatRow(usize, String),
    ChatInput,
    /// The 🎤 chip: record a voice message, or send the one being recorded.
    ChatVoice,
    ChatSuggest,
    ChatMedia(String),
    /// A message bubble (picked for copying).
    ChatMsg(String),
    /// An attachment chip above the input: remove it.
    ChatAttach(usize),
    /// "shrink" on a too big video's chip.
    ChatShrink(usize),
    /// The send button next to the attachments.
    ChatSendFiles,
    /// The ☺ and 📎 buttons left of the input: the emoji picker, attaching files.
    ChatEmoji,
    ChatFile,
    /// A cell of the emoji picker (index into its shown emoji), and the picker's own area.
    ChatEmojiCell(usize),
    ChatEmojiPanel,
    /// C1: the message menu and the forward list.
    ChatPop(crate::chatmenu::PopHit),
    /// The chats' media viewer: backdrop (closes), arrows, play/pause, the progress track.
    ViewerClose,
    ViewerPrev,
    ViewerNext,
    ViewerPlay,
    ViewerSeek,
    /// A line of the AI conversation (index into all its lines).
    AiLine(usize),
    /// A spot of the capture overlay's mode bar.
    CapBar(crate::capture::BarHit),
    /// Notification action button (item id, action key).
    Action(String, String),
    /// Reply button of a notification.
    Reply(String),
    /// Hyperlink in a notification body.
    Link(String),
    /// Entry of the open notification menu.
    Menu(usize),
    /// Media row button.
    Media(crate::media::Cmd),
    /// Agent pill: show the hidden test monitor previews.
    Preview,
    /// Quick setting tile of the card (index into its tiles); QuickMenu: the ▾ part of a split
    /// button (opens the setting's view).
    Quick(usize),
    QuickMenu(usize),
    /// Volume bar of an audio row (row index, bar x, bar width): click or drag sets the level.
    Level(usize, f32, f32),
    /// Setup: navigation entry, option row, a toggle, an entry of the open choice list.
    SetupNav(usize),
    SetupRow(usize),
    SetupToggle(usize),
    SetupMenu(usize),
    /// Setup: a monitor rectangle in the arrangement (index into the monitor list).
    SetupMon(usize),
    /// Setup → Keys: a line of the bind form (or its buttons).
    SetupField(usize),
    /// Keep dialog buttons (M12c).
    KeepYes,
    /// Bluetooth pairing dialog buttons.
    PairYes,
    PairNo,
    KeepRevert,
    /// A window header (R3): a button (window id), the bar itself, a note in its drop-down
    /// (window id, note id), the agent's session (pid).
    Header(u32, crate::header::draw::Btn),
    HeaderBar(u32),
    HeaderNote(u32, u64),
    HeaderSession(i64),
}

/// Per-row interaction state of the feed (keyboard).
#[derive(Default, Clone, Debug)]
pub struct RowUi {
    /// Notification whose menu is open: (item id, entry labels, selected entry).
    pub menu: Option<(String, Vec<String>, usize)>,
    /// Inline reply being typed: (item id, text).
    pub reply: Option<(String, String)>,
    /// Seconds until a dictated reply is sent (any key stops it).
    pub reply_send: Option<u8>,
    /// Active media player (media row on top).
    pub media: Option<crate::media::View>,
    /// Leave preview images out (a row that doesn't fit with its image).
    pub no_preview: bool,
    /// Quiet notifications left out of the feed: (count, first apps) for the fold line.
    pub quiet: Option<(usize, String)>,
    /// Quiet ones unfolded: the line before them folds them again.
    pub quiet_open: bool,
    /// The AI can summarize (a provider is configured).
    pub can_summarize: bool,
}

#[derive(Default, Clone, Debug)]
pub struct Hits(Vec<([f32; 4], Hit)>);

impl Hits {
    pub fn push(&mut self, x: f32, y: f32, w: f32, h: f32, hit: Hit) {
        self.0.push(([x, y, w, h], hit));
    }
    /// Region below all others (picked only where nothing else is).
    pub fn push_under(&mut self, x: f32, y: f32, w: f32, h: f32, hit: Hit) {
        self.0.insert(0, ([x, y, w, h], hit));
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn truncate(&mut self, n: usize) {
        self.0.truncate(n);
    }
    /// Cuts the regions from index `start` on to `r` (x, y, w, h); those outside it go.
    pub fn clip_from(&mut self, start: usize, r: [f32; 4]) {
        let tail: Vec<_> = self.0.drain(start.min(self.0.len())..).collect();
        for (q, h) in tail {
            let (x0, y0) = (q[0].max(r[0]), q[1].max(r[1]));
            let (x1, y1) = ((q[0] + q[2]).min(r[0] + r[2]), (q[1] + q[3]).min(r[1] + r[3]));
            if x1 > x0 && y1 > y0 {
                self.0.push(([x0, y0, x1 - x0, y1 - y0], h));
            }
        }
    }
    pub fn regions(&self) -> &[([f32; 4], Hit)] {
        &self.0
    }
    pub fn into_vec(self) -> Vec<([f32; 4], Hit)> {
        self.0
    }
    /// Last (topmost) region containing the point, with its rectangle.
    pub fn at_rect(&self, x: f32, y: f32) -> Option<([f32; 4], &Hit)> {
        self.0.iter().rev().find(|(r, _)| x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]).map(|(r, h)| (*r, h))
    }
    /// Last (topmost) region containing the point.
    pub fn at(&self, x: f32, y: f32) -> Option<&Hit> {
        self.0.iter().rev().find(|(r, _)| x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]).map(|(_, h)| h)
    }
}

/// Shadow room around a box: (side, top, below).
pub fn shadow_room(t: &Theme) -> (f32, f32, f32) {
    match t.shadow {
        Some(s) => (s.blur * 0.6, (s.blur * 0.6 - s.dy).max(0.0), s.blur * 0.6 + s.dy),
        None => (0.0, 0.0, 0.0),
    }
}

pub(crate) fn shadow(c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, h: f32, r: f32) {
    if let Some(s) = t.shadow {
        c.shadow(x, y + s.dy, w, h, r, s.blur * 0.5, s.color);
    }
}

/// Toast surface width; the box sits at `shadow side` and ends `strip_inset` before the edge.
pub fn column_surface_w(t: &Theme) -> u32 {
    let (side, _, _) = shadow_room(t);
    (side + COL_W + t.strip_inset).ceil() as u32
}

/// Toast stack position inside the toast surface.
pub fn toast_box(t: &Theme) -> (f32, f32) {
    let (side, _, _) = shadow_room(t);
    (side, t.strip_inset + TOAST_TOP - toast_top(t))
}

pub fn toast_top(t: &Theme) -> f32 {
    let (_, top, _) = shadow_room(t);
    (t.strip_inset + TOAST_TOP - top).max(0.0)
}

pub(crate) fn label(t: &Theme, s: &str) -> String {
    if t.label_upper { s.to_uppercase() } else { s.to_string() }
}

pub(crate) fn ui(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } }
}

pub(crate) fn num(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_num, size, weight: if strong { t.weight_strong } else { 400 } }
}

pub fn icon(size: f32) -> Font {
    Font { family: ICON_FONT, size, weight: 400 }
}

/// Letter tile for apps without an icon.
pub fn monogram(c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, name: &str) {
    c.rrect(x, y, size, size, (size * 0.28).min(t.radius.max(4.0)), t.surface_hi);
    let letter: String = name.chars().find(|ch| ch.is_alphanumeric()).map(|ch| ch.to_uppercase().collect()).unwrap_or_else(|| "?".into());
    let f = ui(t, (size * 0.46).round(), true);
    let w = c.measure(&letter, f);
    c.text(x + (size - w) / 2.0, y + size / 2.0, &letter, f, t.accent);
}

/// An app icon (image key), or the monogram of `name` while it is missing.
pub fn app_icon(c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, key: Option<u64>, name: &str) {
    if !key.is_some_and(|k| c.image(x, y, size, size, 0.0, k)) {
        monogram(c, t, x, y, size, name);
    }
}

/// Height of a preview image in a text column of width `w`.
fn preview_h(img: &crate::notify::NImage, w: f32) -> f32 {
    (w * img.h as f32 / img.w as f32).clamp(24.0, PREVIEW_MAX_H).round()
}

pub(crate) fn enter(c: &mut Canvas, t: &Theme, vis: f32) {
    c.set_alpha(vis);
    c.set_offset(0.0, -(1.0 - vis) * t.motion.enter_y);
}

pub(crate) fn leave(c: &mut Canvas) {
    c.set_alpha(1.0);
    c.set_offset(0.0, 0.0);
}

// ---------------------------------------------------------------------------------------------
// Status

#[derive(Clone, Debug)]
pub struct WsView {
    pub id: i64,
    pub label: String,
    pub windows: i64,
    /// Active on its monitor.
    pub active: bool,
    /// Active on the focused monitor.
    pub focused: bool,
}

pub struct StatusView<'a> {
    pub load: &'a Load,
    pub sys: Option<&'a SysState>,
}

pub struct Gauge {
    pub name: &'static str,
    /// 0..1
    pub value: f32,
    pub sub: Option<String>,
    /// Greyed out: the value is old.
    pub dim: bool,
}

/// Radius of a status line gauge ring.
const GAUGE_R: f32 = 14.0;
const GAUGE_GAP: f32 = 16.0;
/// Older than this, the subscription gauges are shown greyed with their time.
const CLAUDE_STALE: i64 = 30 * 60;

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Local "Mon 09:00" (with_day) or "09:00" for a Unix time.
fn local_hm(ts: i64, with_day: bool) -> String {
    // SAFETY: localtime_r with valid pointers; tm is plain data.
    let tm = unsafe {
        let t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let hm = format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
    if with_day { format!("{} {hm}", DAYS[tm.tm_wday.clamp(0, 6) as usize]) } else { hm }
}

/// The 5-hour and weekly gauges; a window past its reset is left out, old values are greyed.
pub fn claude_gauges(l: &luneo_proto::claude::Limits) -> Vec<Gauge> {
    let now = unix_now();
    let stale = now - l.updated > CLAUDE_STALE;
    let mut v = Vec::new();
    for (name, w, day) in [("5H", l.five_hour, false), ("WEEK", l.seven_day, true)] {
        let Some(w) = w.filter(|w| w.resets_at > now) else { continue };
        let sub = if stale { format!("as of {}", local_hm(l.updated, false)) } else { format!("until {}", local_hm(w.resets_at, day)) };
        v.push(Gauge { name, value: (w.used / 100.0).clamp(0.0, 1.0), sub: Some(sub), dim: stale });
    }
    v
}

/// A ring of radius `r` (stroke `w`) from angle `a0` to `a1` (radians, 0 = right, counter-
/// clockwise); the renderer's arcs span at most half a turn, so longer ones go in pieces.
fn ring(c: &mut Canvas, cx: f32, cy: f32, r: f32, w: f32, a0: f32, a1: f32, col: luneo_render::Rgba) {
    let mut a = a0;
    while a < a1 - 0.001 {
        let b = (a + std::f32::consts::PI).min(a1);
        c.arc(cx, cy, r, w, a, b, col);
        a = b;
    }
}

/// A small ring gauge at `x` centred on `cy`, the value and the name beside it (KC 2026-12-11:
/// the half circles were taller than the rest of the line). Returns its width.
fn gauge(c: &mut Canvas, t: &Theme, g: &Gauge, x: f32, cy: f32, paint: bool) -> f32 {
    use std::f32::consts::{FRAC_PI_2, TAU};
    let (r, w) = (GAUGE_R, 4.0);
    let hot = g.value >= 0.85 && !g.dim;
    let fill = if g.dim { t.faint } else if hot { t.warn } else { t.accent };
    let pct = format!("{:.0} %", g.value * 100.0);
    let vf = num(t, t.fs_body, false);
    let nf = num(t, t.fs_small - 1.0, false);
    let name = match &g.sub {
        Some(s) => format!("{} · {}", g.name, s.trim_start_matches("until ")),
        None => g.name.to_string(),
    };
    let tw = c.measure(&pct, vf).max(c.measure(&name, nf));
    if paint {
        let (ax, ay) = (x + r + w / 2.0, cy);
        ring(c, ax, ay, r, w, 0.0, TAU, t.surface_hi);
        let f = g.value.clamp(0.01, 1.0);
        // From the top, clockwise.
        ring(c, ax, ay, r, w, FRAC_PI_2 - TAU * f, FRAC_PI_2, fill);
        let tx = x + 2.0 * r + w + 7.0;
        c.text(tx, cy - 7.0, &pct, vf, if hot { t.warn } else if g.dim { t.muted } else { t.text });
        c.text(tx, cy + 9.0, &name, nf, if hot { t.warn } else { t.muted });
    }
    2.0 * r + w + 7.0 + tw
}

/// The network chip of the card's status line: the real connection (Ethernet, the Wi-Fi network
/// with its strength, offline), whether that is bad, and whether a VPN is up.
pub fn net_chip(sys: Option<&SysState>, wifi_off: bool) -> (&'static str, String, bool, bool) {
    let vpn = sys.is_some_and(|s| s.vpns.iter().any(|v| v.up));
    let Some(n) = sys.and_then(|s| s.net.as_ref()) else { return (I_LAN_OFF, "unknown".into(), false, vpn) };
    match (n.connected(), n.kind) {
        (true, NetKind::Wifi) => {
            let i = n.strength.map_or(4, |s| ((s as usize + 12) / 25).clamp(1, 4));
            (I_WIFI[i], if n.name.is_empty() { "Wi-Fi".into() } else { n.name.clone() }, false, vpn)
        }
        (true, NetKind::Wired) => (I_ETHERNET, "Ethernet".into(), false, vpn),
        (true, _) => (I_ETHERNET, if n.name.is_empty() { "Connected".into() } else { n.name.clone() }, false, vpn),
        (false, _) if n.unknown() => (I_LAN_OFF, "…".into(), false, false),
        (false, _) if wifi_off => (I_WIFI_OFF, "Offline · Wi-Fi off".into(), true, false),
        (false, _) => (I_LAN_OFF, "Offline".into(), true, false),
    }
}

pub const VPN_GLYPH: &str = I_VPN;

/// Gauges right-aligned at `right`, vertically centred on `cy` (network, VPN and the battery are
/// chips among the quick settings). Returns the left edge of what was drawn.
pub fn paint_status(c: &mut Canvas, t: &Theme, v: &StatusView, right: f32, cy: f32) -> f32 {
    let mut x = right;
    // Gauges (B-096): system load, then Claude Code's subscription limits when known.
    let l = v.load;
    let mut sys: Vec<Gauge> = vec![
        Gauge { name: "CPU", value: l.cpu.value, sub: None, dim: false },
        Gauge { name: "RAM", value: l.ram.value, sub: (l.ram_gb.1 > 0.0).then(|| format!("{:.0}/{:.0} GB", l.ram_gb.0, l.ram_gb.1)), dim: false },
    ];
    if let Some(g) = l.gpu {
        sys.push(Gauge { name: "GPU", value: g.value, sub: None, dim: false });
    }
    let ai = l.claude.as_ref().map(claude_gauges).unwrap_or_default();
    for (i, g) in ai.iter().rev().enumerate() {
        if i > 0 {
            x -= GAUGE_GAP;
        }
        x -= gauge(c, t, g, 0.0, cy, false);
        gauge(c, t, g, x, cy, true);
    }
    if !ai.is_empty() {
        x -= GAUGE_GAP;
        c.rect(x, cy - 16.0, t.border, 32.0, t.line);
        x -= GAUGE_GAP;
    }
    for (i, g) in sys.iter().rev().enumerate() {
        if i > 0 {
            x -= GAUGE_GAP;
        }
        x -= gauge(c, t, g, 0.0, cy, false);
        gauge(c, t, g, x, cy, true);
    }
    x - 16.0
}

// ---------------------------------------------------------------------------------------------
// Column

/// Small text button right-aligned at `right`; returns its left edge.
fn button(c: &mut Canvas, t: &Theme, right: f32, cy: f32, s: &str, primary: bool) -> f32 {
    let f = ui(t, t.fs_small, primary);
    let bw = c.measure(s, f) + 20.0;
    let bh = 24.0;
    let x = right - bw;
    let r = (t.radius * 0.7).min(8.0);
    if primary {
        c.rrect(x, cy - bh / 2.0, bw, bh, r, t.accent);
    } else {
        c.rrect(x, cy - bh / 2.0, bw, bh, r, t.surface_2);
        c.border(x, cy - bh / 2.0, bw, bh, r, t.border, t.line_strong);
    }
    c.text(x + 10.0, cy, s, f, if primary { t.on_accent } else { t.text });
    x
}

/// Close glyph right-aligned at `right`; returns (left edge, hit rect).
fn close_glyph(c: &mut Canvas, t: &Theme, right: f32, cy: f32) -> (f32, [f32; 4]) {
    let x = right - 14.0;
    c.text(x, cy, I_CLOSE, icon(14.0), t.muted);
    (x, [x - 6.0, cy - 12.0, 26.0, 24.0])
}

/// One `needs` row (46 px). Returns its height.
fn needs_row(c: &mut Canvas, t: &Theme, it: &Item, x: f32, y: f32, w: f32, hits: &mut Hits) -> f32 {
    let pad = t.pad;
    let rh = 46.0;
    let cy = y + rh / 2.0;
    let urgent = it.urgency == Urgency::Urgent;
    c.text(x + pad, cy, item_icon(it), icon(18.0), if urgent { t.warn } else { t.accent });
    let mut right = x + w - pad;
    hits.push(x, y, w, rh, Hit::Item(it.id.clone()));
    if it.dismissable {
        let (l, r) = close_glyph(c, t, right, cy);
        hits.push(r[0], r[1], r[2], r[3], Hit::Dismiss(it.id.clone()));
        right = l - 10.0;
    }
    if it.target.is_some() {
        right = button(c, t, right, cy, it.action.as_deref().unwrap_or("Jump"), false) - 10.0;
    }
    let tx = x + pad + 28.0;
    let _ = right;
    let title_col = if urgent { t.warn } else { t.text };
    if it.body.is_empty() {
        c.text(tx, cy, &it.title, ui(t, t.fs_body, false), title_col);
    } else {
        c.text(tx, cy - 9.0, &it.title, ui(t, t.fs_body, false), title_col);
        c.text(tx, cy + 9.0, &it.body, num(t, t.fs_small, false), t.muted);
    }
    rh
}

/// `s` shortened with "…" to fit `max_w`.
pub(crate) fn fit(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
    if c.measure(s, f) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let t: String = chars[..mid].iter().collect::<String>() + "…";
        if c.measure(&t, f) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

/// Small secondary button with its left edge at `x`; returns its width.
fn button_at(c: &mut Canvas, t: &Theme, x: f32, cy: f32, s: &str, primary: bool) -> f32 {
    let f = ui(t, t.fs_small, primary);
    let bw = c.measure(s, f) + 20.0;
    let r = (t.radius * 0.7).min(8.0);
    if primary {
        c.rrect(x, cy - 12.0, bw, 24.0, r, t.accent);
    } else {
        c.rrect(x, cy - 12.0, bw, 24.0, r, t.surface_2);
        c.border(x, cy - 12.0, bw, 24.0, r, t.border, t.line_strong);
    }
    c.text(x + 10.0, cy, s, f, if primary { t.on_accent } else { t.text });
    bw
}

/// Notification body: styled spans or plain text, capped at [`BODY_MAX`] characters.
/// Returns its height; link pieces go to `links`.
#[allow(clippy::too_many_arguments)]
fn body(c: &mut Canvas, t: &Theme, it: &Item, x: f32, top: f32, w: f32, links: &mut Vec<([f32; 4], String)>) -> f32 {
    let f = ui(t, t.fs_body, false);
    let spans = it.notif.as_ref().map(|n| n.spans.as_slice()).unwrap_or(&[]);
    if spans.is_empty() {
        let text: String = if it.body.chars().count() > BODY_MAX {
            it.body.chars().take(BODY_MAX).collect::<String>() + "…"
        } else {
            it.body.clone()
        };
        return c.text_at(x, top, &text, f, t.text, Some(w), 1.4).1;
    }
    let mut left = BODY_MAX;
    let mut cut: Vec<(String, SpanStyle)> = Vec::new();
    for sp in spans {
        if left == 0 {
            break;
        }
        let n = sp.text.chars().count();
        let mut text: String = sp.text.chars().take(left).collect();
        left = left.saturating_sub(n);
        if left == 0 && n > text.chars().count() {
            text.push('…');
        }
        let color = if sp.link.is_some() { t.accent } else { t.text };
        cut.push((text, SpanStyle { bold: sp.b, italic: sp.i, underline: sp.u || sp.link.is_some(), color }));
    }
    let refs: Vec<(&str, SpanStyle)> = cut.iter().map(|(s, st)| (s.as_str(), *st)).collect();
    let (_, h, boxes) = c.rich_at(x, top, &refs, f, Some(w), 1.4);
    for (i, r) in boxes {
        if let Some(url) = spans.get(i).and_then(|s| s.link.clone()) {
            links.push((r, url));
        }
    }
    h
}

/// One notice (notification style). Returns its height.
#[allow(clippy::too_many_arguments)]
fn notice_row(c: &mut Canvas, t: &Theme, it: &Item, x: f32, y: f32, w: f32, hits: &mut Hits, ru: &RowUi) -> f32 {
    let pad = t.pad;
    let n = it.notif.as_deref();
    let old = it.read && it.urgency != Urgency::Urgent;
    let a0 = c.alpha();
    // Opened (clicked, `[notify] click = "open"`) ones stay, dimmer than read ones.
    c.set_alpha(a0 * if it.opened { 0.4 } else if old { 0.6 } else { 1.0 });
    let mut top_hits: Vec<([f32; 4], Hit)> = Vec::new();
    let top = y + 10.0;
    let avatar = n.and_then(|n| n.image).filter(|i| i.avatar);
    match n {
        Some(n) if avatar.is_some() => {
            let a = avatar.unwrap();
            // Loading or unreadable (e.g. an icon name as image-path that no theme has): the
            // app icon or monogram stands in, never an empty circle.
            let shown = c.image(x + pad, top, 34.0, 34.0, 17.0, a.key);
            if !shown {
                app_icon(c, t, x + pad, top, 34.0, n.icon, &n.app);
            }
            // App icon as a small badge on the avatar.
            if shown && let Some(k) = n.icon {
                let (bx, by) = (x + pad + 20.0, top + 20.0);
                let m = c.mark();
                if c.image(bx, by, 16.0, 16.0, 0.0, k) {
                    c.under(m, |c| c.rrect(bx - 1.0, by - 1.0, 18.0, 18.0, 9.0, t.surface));
                }
            }
        }
        Some(n) if n.icon.is_some() || !n.app.is_empty() => app_icon(c, t, x + pad, top, 34.0, n.icon, &n.app),
        _ => {
            c.rrect(x + pad, top, 34.0, 34.0, t.radius, t.surface_hi);
            let ic_col = if it.urgency == Urgency::Urgent { t.warn } else if old { t.muted } else { t.accent };
            c.text(x + pad + 9.0, top + 17.0, item_icon(it), icon(16.0), ic_col);
        }
    }
    let tx = x + pad + 34.0 + 12.0;
    let tw = x + w - tx - pad;
    let (cl, cr) = close_glyph(c, t, x + w - pad, top + 9.0);
    let mf = ui(t, t.fs_label, false);
    let meta = label(t, &format!("{} · {}", fit(c, &it.source, mf, 120.0), items::age(it.created)));
    let mw = c.measure(&meta, mf);
    c.text(cl - 8.0 - mw, top + 9.0, &meta, mf, t.muted);
    let tf = ui(t, t.fs_body, true);
    let title = fit(c, &it.title, tf, (cl - 16.0 - mw - tx).max(40.0));
    c.text(tx, top + 9.0, &title, tf, t.text);
    let mut bottom = top + 20.0;
    if !it.body.is_empty() {
        let mut links = Vec::new();
        bottom += body(c, t, it, tx, top + 20.0, tw, &mut links);
        top_hits.extend(links.into_iter().map(|(r, u)| (r, Hit::Link(u))));
    }
    if let Some(img) = n.and_then(|n| n.image).filter(|i| !i.avatar && !ru.no_preview) {
        let ph = preview_h(&img, tw);
        let r = (t.radius * 0.7).min(8.0);
        if !c.image(tx, bottom + 8.0, tw, ph, r, img.key) {
            c.rrect(tx, bottom + 8.0, tw, ph, r, t.surface_hi);
        }
        bottom += 8.0 + ph;
    }
    if let Some(v) = n.and_then(|n| n.value) {
        let pf = num(t, t.fs_small, false);
        let pct = format!("{v}%");
        let pw = c.measure("100%", pf);
        let bw = tw - pw - 10.0;
        let cy = bottom + 12.0;
        let r = t.radius_pill.min(2.0);
        c.rrect(tx, cy - 2.0, bw, 4.0, r, t.line_strong);
        if v > 0 {
            c.rrect(tx, cy - 2.0, (bw * v as f32 / 100.0).max(2.0), 4.0, r, t.accent);
        }
        c.text(tx + bw + 10.0, cy, &pct, pf, t.muted);
        bottom = cy + 6.0;
    }
    let replying = ru.reply.as_ref().filter(|(id, _)| *id == it.id);
    if let (Some((_, text)), Some(n)) = (replying, n) {
        let cy = bottom + 22.0;
        let fh = 28.0;
        let r = (t.radius * 0.7).min(8.0);
        c.rrect(tx, cy - fh / 2.0, tw, fh, r, t.surface_2);
        c.border(tx, cy - fh / 2.0, tw, fh, r, t.border, t.accent);
        let f = ui(t, t.fs_body, false);
        // One line: line breaks (Shift+Enter) show as ↵.
        let shown = if text.is_empty() { n.reply.clone().unwrap_or_default() } else { text.replace('\n', " ↵ ") };
        // A dictated reply counts down before it is sent.
        let mut room = tw - 24.0;
        if let Some(sec) = ru.reply_send {
            let sf = ui(t, t.fs_small, false);
            let note = format!("sends in {sec} s · any key stops");
            let nw = c.measure(&note, sf);
            c.text(tx + tw - 10.0 - nw, cy, &note, sf, t.accent);
            room -= nw + 16.0;
        }
        // Keep the end of long input visible.
        let mut vis: String = shown.clone();
        while vis.chars().count() > 1 && c.measure(&vis, f) > room {
            vis = vis.chars().skip(1).collect();
        }
        let vw = c.text(tx + 10.0, cy, &vis, f, if text.is_empty() { t.faint } else { t.text });
        let cx = if text.is_empty() { tx + 10.0 } else { tx + 10.0 + vw + 1.0 };
        c.rect(cx, cy - 8.0, 1.5, 16.0, t.accent);
        bottom = cy + fh / 2.0;
    } else if let Some(n) = n {
        // Action buttons (and Reply), as many as fit in one line.
        let mut bx = tx;
        let cy = bottom + 20.0;
        let mut any = false;
        let mut btns: Vec<(&str, Hit)> =
            n.actions.iter().map(|a| (a.label.as_str(), Hit::Action(it.id.clone(), a.key.clone()))).collect();
        if n.reply.is_some() {
            btns.insert(0, ("Reply", Hit::Reply(it.id.clone())));
        }
        for (i, (lbl, hit)) in btns.into_iter().enumerate() {
            let f = ui(t, t.fs_small, i == 0);
            let need = c.measure(lbl, f) + 20.0;
            if bx + need > tx + tw {
                break;
            }
            let bw = button_at(c, t, bx, cy, lbl, i == 0 && !old);
            top_hits.push(([bx, cy - 12.0, bw, 24.0], hit));
            bx += bw + 8.0;
            any = true;
        }
        if any {
            bottom = cy + 12.0;
        }
    } else if it.target.is_some() && !old {
        let cy = bottom + 20.0;
        button(c, t, x + w - pad, cy, it.action.as_deref().unwrap_or("Open"), true);
        bottom = cy + 12.0;
    }
    if let Some((_, entries, sel)) = ru.menu.as_ref().filter(|(id, _, _)| *id == it.id) {
        bottom += 8.0;
        let f = ui(t, t.fs_body, false);
        for (i, e) in entries.iter().enumerate() {
            let ey = bottom;
            if i == *sel {
                c.rrect(tx - 6.0, ey, tw + 12.0, 26.0, (t.radius * 0.7).min(8.0), t.surface_hi);
                c.rect(tx - 6.0, ey + 5.0, 2.0, 16.0, t.accent);
            }
            c.text(tx + 4.0, ey + 13.0, e, f, if i == *sel { t.text } else { t.muted });
            top_hits.push(([tx - 6.0, ey, tw + 12.0, 26.0], Hit::Menu(i)));
            bottom += 26.0;
        }
    }
    c.set_alpha(a0);
    let h = bottom + 10.0 - y;
    hits.push(x, y, w, h, Hit::Item(it.id.clone()));
    for (r, hit) in top_hits {
        hits.push(r[0], r[1], r[2], r[3], hit);
    }
    hits.push(cr[0], cr[1], cr[2], cr[3], Hit::Dismiss(it.id.clone()));
    h
}

pub(crate) fn selection(c: &mut Canvas, t: &Theme, mark: usize, x: f32, y: f32, w: f32, h: f32) {
    if t.selection_edge {
        c.rect(x, y, 2.0, h, t.accent);
    } else {
        c.under(mark, |c| c.rect(x + t.border, y, w - 2.0 * t.border, h, t.surface_hi));
    }
}

/// Ring of the visualizer around the cover: spokes from `RING_GAP` outside the cover, up to
/// `RING_LEN` long.
/// Height of the player line with the visualizer (the outrun scene needs room for sky and floor).
pub const VIZ_H: f32 = 112.0;
/// Sun and cover radius of the scene (logical px).
const SUN_R: f32 = 27.0;
const COVER_R: f32 = 17.0;
/// The scene's magenta (the shader mixes the theme accent toward it).
const NEON: luneo_render::Rgba = luneo_render::Rgba(214, 36, 110, 255);

/// Where the visualizer of a player line draws (KC 2026-12-12, mockups/visualizer3 "1 + 4").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VizGeo {
    /// The scene box (inside the block's border) and its corner radius.
    pub box_: [f32; 4],
    pub radius: f32,
    /// Sun centre (the cover sits in it) and horizon.
    pub sun: (f32, f32),
    pub horizon: f32,
    /// Cover image (None: a music glyph).
    pub cover: Option<u64>,
}

/// The visualizer's place in a player line block at (x, y, w, h).
pub fn viz_geo(t: &Theme, v: &crate::media::View, x: f32, y: f32, w: f32, h: f32) -> VizGeo {
    let b = t.border.max(1.0);
    let horizon = y + h * 0.6;
    VizGeo { box_: [x + b, y + b, w - 2.0 * b, h - 2.0 * b], radius: (t.radius - b).max(0.0), sun: (x + 46.0, horizon - 20.0), horizon, cover: v.cover }
}

/// The moving part, under the line's text: outrun scene, spectrum mountains on the horizon and
/// the cover with its tape flicker on the beat.
pub fn viz_scene(c: &mut Canvas, t: &Theme, g: &VizGeo, v: &crate::viz::View) {
    let [x, y, w, h] = g.box_;
    let sr = SUN_R + v.level * 2.0;
    c.outrun(x, y, w, h, g.radius, t.accent, v.phase, v.kick, v.level, (g.sun.0, g.sun.1, sr), g.horizon);
    // Mountains: the spectrum mirrored around the vanishing point, low in the middle.
    const M: usize = 48;
    let vx = x + w * 0.56;
    let hy = g.horizon;
    let n = v.spec.len().max(1);
    let pts: Vec<(f32, f32)> = (0..=M)
        .map(|i| {
            let px = x + i as f32 / M as f32 * w;
            let d = ((px - vx).abs() / (w * 0.5)).min(1.0);
            let band = ((d * n as f32 * 0.9) as usize).min(n - 1);
            let shape = 0.55 + 0.45 * (i as f32 * 1.7).sin().powi(2);
            // Low in front of the sun, so it stays a sun.
            let near = ((px - g.sun.0).abs() / (SUN_R + 14.0)).clamp(0.0, 1.0);
            let sun = 0.3 + 0.7 * near * near;
            (px, hy - (3.0 + v.spec.get(band).copied().unwrap_or(0.0) * 30.0 * shape * sun))
        })
        .collect();
    // Opaque and a little overlapping: anti-aliased edges of neighbours would leave seams.
    let rock = luneo_render::Rgba(24, 8, 32, 255);
    for p in pts.windows(2) {
        let ((x0, y0), (x1, y1)) = (p[0], p[1]);
        let (a, b) = (x0 - 0.5, x1 + 0.5);
        c.triangle([(a, hy + 1.0), (a, y0), (b, y1)], rock);
        c.triangle([(a, hy + 1.0), (b, y1), (b, hy + 1.0)], rock);
    }
    let glow = luneo_render::Rgba(NEON.0, NEON.1, NEON.2, 60);
    for p in pts.windows(2) {
        c.line(p[0].0, p[0].1, p[1].0, p[1].1, 4.0, glow);
    }
    for p in pts.windows(2) {
        c.line(p[0].0, p[0].1, p[1].0, p[1].1, 1.4, NEON);
    }
    // The cover in the sun.
    let (cx, cy, r) = (g.sun.0, g.sun.1, COVER_R);
    c.rrect(cx - r - 1.5, cy - r - 1.5, 2.0 * r + 3.0, 2.0 * r + 3.0, r + 1.5, luneo_render::Rgba(0, 0, 0, 110));
    let vhs = if v.vhs > 0.01 { v.vhs } else { 0.0 };
    if !g.cover.is_some_and(|k| c.image_fx(cx - r, cy - r, 2.0 * r, 2.0 * r, r, k, vhs)) {
        c.rrect(cx - r, cy - r, 2.0 * r, 2.0 * r, r, t.surface_2);
        let gl = "\u{f075a}";
        let gw = c.measure(gl, icon(16.0));
        c.text(cx - gw / 2.0, cy, gl, icon(16.0), t.muted);
    }
}

/// Title, artist and buttons over the scene (kept between visualizer frames).
pub fn viz_line(c: &mut Canvas, t: &Theme, v: &crate::media::View, g: &VizGeo, hits: &mut Hits) {
    // One line high in the sky (KC 2026-12-12: the info must leave the mountains free): title,
    // then the artist, buttons at the right; a dark offset copy keeps it readable over the glow.
    let [x, y, w, _] = g.box_;
    let mid = y + 16.0;
    let bx = media_buttons(c, t, v, x, w, mid, hits);
    let tx = g.sun.0 + SUN_R + 14.0;
    let tw = bx - 8.0 - tx;
    let tf = ui(t, t.fs_body, true);
    let af = ui(t, t.fs_small, false);
    let title = if v.title.is_empty() { v.player.clone() } else { v.title.clone() };
    let sub = if v.artist.is_empty() || v.title.is_empty() { String::new() } else { format!("  {}", v.artist) };
    let shade = luneo_render::Rgba(0, 0, 0, 170);
    let tl = fit(c, &title, tf, tw);
    c.text(tx + 1.0, mid + 1.0, &tl, tf, shade);
    let used = c.text(tx, mid, &tl, tf, t.text);
    if !sub.is_empty() && tw - used > 40.0 {
        let sl = fit(c, &sub, af, tw - used);
        c.text(tx + used + 1.0, mid + 1.0, &sl, af, shade);
        c.text(tx + used, mid, &sl, af, t.muted);
    }
}

/// Previous / play-pause / next (and repeat) from the right edge of (x, w), centred on `mid`.
/// Returns the left edge of the leftmost button.
fn media_buttons(c: &mut Canvas, t: &Theme, v: &crate::media::View, x: f32, w: f32, mid: f32, hits: &mut Hits) -> f32 {
    use crate::media::Cmd;
    let bs = 30.0;
    let mut bx = x + w - t.pad - bs;
    for (glyph, cmd) in [("\u{f04ad}", Cmd::Next), (if v.playing { "\u{f03e4}" } else { "\u{f040a}" }, Cmd::PlayPause), ("\u{f04ae}", Cmd::Previous)] {
        let f = icon(if cmd == Cmd::PlayPause { 20.0 } else { 16.0 });
        let gw = c.measure(glyph, f);
        let col = if cmd == Cmd::PlayPause { t.accent } else { t.text };
        c.text(bx + (bs - gw) / 2.0, mid, glyph, f, col);
        hits.push(bx, mid - bs / 2.0, bs, bs, Hit::Media(cmd));
        bx -= bs + 2.0;
    }
    // Repeat (when the player offers it): off, the whole list, this track.
    if let Some(r) = &v.repeat {
        let (glyph, col) = match r.as_str() {
            "Track" => ("\u{f0458}", t.accent),
            "Playlist" => ("\u{f0456}", t.accent),
            _ => ("\u{f0456}", t.faint),
        };
        let f = icon(16.0);
        let gw = c.measure(glyph, f);
        c.text(bx + (bs - gw) / 2.0, mid, glyph, f, col);
        hits.push(bx, mid - bs / 2.0, bs, bs, Hit::Media(Cmd::Repeat));
        bx -= bs + 2.0;
    }
    bx + bs
}

/// Title and artist (else the player's name) at `tx` in width `tw`, centred on `mid`.
fn media_titles(c: &mut Canvas, t: &Theme, v: &crate::media::View, tx: f32, tw: f32, mid: f32) {
    let tf = ui(t, t.fs_body, true);
    let af = ui(t, t.fs_small, false);
    let title = if v.title.is_empty() { v.player.clone() } else { v.title.clone() };
    let sub = if v.artist.is_empty() { v.player.clone() } else { v.artist.clone() };
    let tl = fit(c, &title, tf, tw);
    c.text(tx, mid - t.fs_body * 0.62, &tl, tf, t.text);
    let sl = fit(c, &sub, af, tw);
    c.text(tx, mid + t.fs_small * 0.78, &sl, af, t.muted);
}

/// Media row: cover, title and artist, previous / play-pause / next. Returns its height.
pub fn media_row(c: &mut Canvas, t: &Theme, v: &crate::media::View, x: f32, y: f32, w: f32, hits: &mut Hits) -> f32 {
    let pad = t.pad;
    let (s, cx, cy, r) = (40.0, x + pad, y + pad, (t.radius * 0.5).min(8.0));
    let h = s + 2.0 * pad;
    c.rrect(cx, cy, s, s, r, t.surface_2);
    if !v.cover.is_some_and(|k| c.image(cx, cy, s, s, r, k)) {
        let g = "\u{f075a}";
        let gw = c.measure(g, icon(18.0));
        c.text(cx + (s - gw) / 2.0, cy + s / 2.0, g, icon(18.0), t.muted);
    }
    let mid = y + h / 2.0;
    let bx = media_buttons(c, t, v, x, w, mid, hits);
    let tx = cx + s + 12.0;
    media_titles(c, t, v, tx, bx - 6.0 - tx, mid);
    h
}

/// Scroll state of the card's notifications (logical px), written back by each paint.
#[derive(Default)]
pub struct FeedScroll {
    /// Shown offset, and where a smooth scroll heads.
    pub scroll: std::cell::Cell<f32>,
    pub target: std::cell::Cell<f32>,
    pub animating: std::cell::Cell<bool>,
    /// Largest offset and view height of the last paint.
    pub max: std::cell::Cell<f32>,
    pub view: std::cell::Cell<f32>,
    /// (item index, top in the content, height) of each notification row of the last paint.
    pub rows: std::cell::RefCell<Vec<(usize, f32, f32)>>,
}

/// The card's feed at (x, y) in width `w`: needs, then notifications with "Clear all", without
/// a box. `items` sorted (needs first); `sel` indexes into them. The notifications scroll inside
/// the rest of `max_h` (`scroll`). Returns the height used.
#[allow(clippy::too_many_arguments)]
pub fn paint_feed(
    c: &mut Canvas,
    t: &Theme,
    items: &[&Item],
    sel: Option<usize>,
    x: f32,
    y: f32,
    w: f32,
    max_h: f32,
    ru: &RowUi,
    scroll: &FeedScroll,
    hits: &mut Hits,
) -> f32 {
    let pad = t.pad;
    let lf = ui(t, t.fs_label, false);
    let cf = num(t, t.fs_label, false);
    let mut cy = y;
    let needs: Vec<(usize, &&Item)> = items.iter().enumerate().filter(|(_, i)| i.kind == Kind::Needs).collect();
    let notices: Vec<(usize, &&Item)> = items.iter().enumerate().filter(|(_, i)| i.kind == Kind::Notice).collect();
    // Room kept for "+N more" and the fold line of the quiet ones.
    let limit = y + max_h - 24.0 - if ru.quiet.is_some() { 30.0 } else { 0.0 };
    let mut hidden = 0;
    let head = |c: &mut Canvas, cy: f32, title: &str, n: usize| {
        let tw = c.text(x + pad, cy, &label(t, title), lf, t.muted);
        c.text(x + pad + tw + 8.0, cy, &n.to_string(), cf, t.faint);
    };
    if !needs.is_empty() {
        cy += pad + 6.0;
        head(c, cy, "Needs you", needs.len());
        cy += 8.0;
        for (i, it) in &needs {
            if cy + 46.0 > limit {
                hidden += 1;
                continue;
            }
            let m = c.mark();
            let h = needs_row(c, t, it, x, cy, w, hits);
            if sel == Some(*i) {
                selection(c, t, m, x, cy, w, h);
            }
            cy += h;
        }
        cy += 6.0;
    }
    if !needs.is_empty() {
        c.rect(x, cy, w, t.border, t.line);
    }
    cy += pad + 6.0;
    let folded = ru.quiet.as_ref().map_or(0, |q| q.0);
    head(c, cy, "Notifications", notices.len() + folded);
    if !notices.is_empty() || folded > 0 {
        let sf = ui(t, t.fs_small, false);
        let caw = c.measure("Clear all", sf);
        c.text(x + w - pad - caw, cy, "Clear all", sf, t.muted);
        hits.push(x + w - pad - caw - 6.0, cy - 10.0, caw + 12.0, 20.0, Hit::ClearAll);
        if ru.can_summarize && notices.len() + folded >= 2 {
            let sw = c.measure("Summarize", sf);
            let sx = x + w - pad - caw - 16.0 - sw;
            c.text(sx, cy, "Summarize", sf, t.accent);
            hits.push(sx - 6.0, cy - 10.0, sw + 12.0, 20.0, Hit::Summarize);
        }
    }
    cy += 8.0;
    if notices.is_empty() && folded == 0 {
        cy += 16.0;
        c.text(x + pad, cy, "All clear", ui(t, t.fs_body, false), t.faint);
        cy += 16.0;
    }
    let first_quiet = notices.iter().position(|(_, it)| crate::notify::triage::of(it) == crate::notify::triage::Triage::Quiet);
    // The notifications scroll by pixels inside a clipped view (the needs above and the fold
    // line of the quiet ones below stay put); a thin bar on the right shows where the view is.
    let fold_h = if ru.quiet.is_some() { 30.0 } else { 0.0 };
    let list_y = cy;
    let view_h = (y + max_h - 4.0 - fold_h - list_y).max(0.0);
    let off = scroll.scroll.get().clamp(0.0, scroll.max.get().max(0.0));
    let hits_start = hits.len();
    let mut rows = Vec::new();
    c.clip(x, list_y, w, view_h);
    cy = list_y - off;
    for (n, (i, it)) in notices.iter().enumerate() {
        if ru.quiet_open && first_quiet == Some(n) {
            // The unfolded quiet ones: a line that folds them again.
            cy += 4.0;
            c.rect(x + pad, cy, w - 2.0 * pad, t.border, t.line);
            let q = notices.len() - n;
            cy += 14.0;
            let lw = c.text(x + pad, cy, &label(t, "Quiet"), lf, t.faint);
            c.text(x + pad + lw + 8.0, cy, &q.to_string(), cf, t.faint);
            let sf = ui(t, t.fs_small, false);
            let fw2 = c.measure("Fold", sf);
            c.text(x + w - pad - fw2, cy, "Fold", sf, t.muted);
            hits.push(x, cy - 10.0, w, 20.0, Hit::QuietFold);
            cy += 8.0;
        }
        let m = c.mark();
        if n > 0 {
            c.rect(x + pad, cy, w - 2.0 * pad, t.border, t.line);
        }
        let h = notice_row(c, t, it, x, cy, w - 8.0, hits, ru);
        if sel == Some(*i) {
            selection(c, t, m, x, cy, w - 8.0, h);
        }
        rows.push((*i, cy - list_y + off, h));
        cy += h;
    }
    c.unclip();
    let content_h = cy - (list_y - off);
    let max = (content_h - view_h).max(0.0);
    scroll.max.set(max);
    scroll.view.set(view_h);
    if off > max {
        scroll.scroll.set(max);
        scroll.target.set(scroll.target.get().min(max));
    }
    *scroll.rows.borrow_mut() = rows;
    hits.clip_from(hits_start, [x, list_y, w, view_h]);
    if max > 0.5 && view_h > 20.0 {
        let th = (view_h * view_h / content_h).max(24.0);
        let ty = list_y + (view_h - th) * (off.min(max) / max);
        c.rrect(x + w - 6.0, list_y, 3.0, view_h, 1.5, t.line);
        c.rrect(x + w - 6.0, ty, 3.0, th, 1.5, t.muted);
    }
    cy = list_y + view_h;
    // Folded quiet notifications: one line (selectable as the row after the last item).
    if let Some((q, apps)) = &ru.quiet {
        let h = 30.0;
        let m = c.mark();
        if notices.len() + hidden > 0 {
            c.rect(x + pad, cy, w - 2.0 * pad, t.border, t.line);
        }
        let mid = cy + h / 2.0;
        let f = ui(t, t.fs_small, false);
        let text = if apps.is_empty() { format!("{q} quiet") } else { format!("{q} quiet · {apps}") };
        let tl = fit(c, &text, f, w - 2.0 * pad - 20.0);
        c.text(x + pad, mid, &tl, f, t.muted);
        let g = "\u{f0140}";
        let gw = c.measure(g, icon(14.0));
        c.text(x + w - pad - gw, mid, g, icon(14.0), t.faint);
        if sel == Some(items.len()) {
            selection(c, t, m, x, cy, w, h);
        }
        hits.push(x, cy, w, h, Hit::QuietFold);
        cy += h;
    }
    cy + 6.0 - y
}

// ---------------------------------------------------------------------------------------------
// Toasts

/// Paints toast cards stacked from (x, y); returns the total height.
pub fn paint_toasts(c: &mut Canvas, t: &Theme, items: &[&Item], x: f32, y: f32, vis: f32) -> (f32, Hits) {
    let mut hits = Hits::default();
    enter(c, t, vis);
    let mut cy = y;
    for it in items {
        let start = c.mark();
        let mut card_hits = Hits::default();
        let h = match it.kind {
            Kind::Needs => {
                let mut it2 = (*it).clone();
                it2.dismissable = true; // a toast can always be closed
                needs_row(c, t, &it2, x, cy, COL_W, &mut card_hits)
            }
            Kind::Notice => notice_row(c, t, it, x, cy, COL_W, &mut card_hits, &RowUi::default()),
        };
        let border = if it.urgency == Urgency::Urgent { t.warn } else { t.line };
        c.under(start, |c| {
            shadow(c, t, x, cy, COL_W, h, t.radius);
            c.rrect(x, cy, COL_W, h, t.radius, t.surface);
            c.border(x, cy, COL_W, h, t.radius, t.border, border);
        });
        hits.0.extend(card_hits.0);
        cy += h + TOAST_GAP;
    }
    leave(c);
    ((cy - y - TOAST_GAP).max(0.0), hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_icons_cover_range() {
        for p in 0..=100 {
            assert!(!battery_icon(p, false).is_empty(), "{p}");
        }
        assert_eq!(battery_icon(100, false), "\u{f0079}");
        assert_eq!(battery_icon(50, false), "\u{f007e}");
    }

    #[test]
    fn hits_pick_topmost() {
        let mut h = Hits::default();
        h.push(0.0, 0.0, 100.0, 50.0, Hit::Item("a".into()));
        h.push(80.0, 0.0, 20.0, 20.0, Hit::Dismiss("a".into()));
        assert_eq!(h.at(90.0, 10.0), Some(&Hit::Dismiss("a".into())));
        assert_eq!(h.at(10.0, 10.0), Some(&Hit::Item("a".into())));
        assert_eq!(h.at(200.0, 10.0), None);
    }
}
