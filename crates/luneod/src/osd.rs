//! On-screen display for volume, brightness, microphone and keyboard backlight:
//! bottom centre, 300 px, icon + track + value (M1 mockup). Pure layout and painting;
//! the surface lifecycle lives in `app`.

use std::time::{Duration, Instant};

use luneo_render::{Canvas, Font};

use crate::theme::{ICON_FONT, Theme};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OsdKind {
    Volume,
    Brightness,
    Mic,
    KbdBacklight,
    /// Media player: artist, title and cover of the active player (`muted`: paused).
    Media,
    /// Audio output switched: its name (`App::osd_text`), no bar.
    Output,
    /// Dictation: state text (`App::osd_text`), a level bar while recording (`muted`: no bar).
    Dictate,
}

impl OsdKind {
    pub const ALL: [OsdKind; 4] = [OsdKind::Volume, OsdKind::Brightness, OsdKind::Mic, OsdKind::KbdBacklight];

    pub fn parse(s: &str) -> Option<OsdKind> {
        match s {
            "volume" | "vol" => Some(OsdKind::Volume),
            "brightness" | "bri" => Some(OsdKind::Brightness),
            "mic" => Some(OsdKind::Mic),
            "kbd" | "keyboard" => Some(OsdKind::KbdBacklight),
            _ => None,
        }
    }

    /// Nerd Font (Material Design) icon for the value.
    fn icon(self, value: u8, muted: bool) -> &'static str {
        match self {
            OsdKind::Volume if muted || value == 0 => "\u{f0581}",
            OsdKind::Volume if value < 34 => "\u{f057f}",
            OsdKind::Volume if value < 67 => "\u{f0580}",
            OsdKind::Volume => "\u{f057e}",
            OsdKind::Brightness if value < 34 => "\u{f00de}",
            OsdKind::Brightness if value < 67 => "\u{f00df}",
            OsdKind::Brightness => "\u{f00e0}",
            OsdKind::Mic if muted || value == 0 => "\u{f036d}",
            OsdKind::Mic => "\u{f036c}",
            OsdKind::KbdBacklight if value == 0 => "\u{f097b}",
            OsdKind::KbdBacklight => "\u{f030c}",
            OsdKind::Media if muted => "\u{f03e4}",
            OsdKind::Media => "\u{f040a}",
            OsdKind::Output => "\u{f04c3}",
            OsdKind::Dictate => "\u{f036c}",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct OsdState {
    pub kind: OsdKind,
    /// 0..=100
    pub value: u8,
    pub muted: bool,
}

const BOX_W: f32 = 300.0;
/// Media OSD: wider, with a cover.
const MEDIA_W: f32 = 380.0;
/// Dictation: wide enough for the live text (its newest words).
const DICTATE_W: f32 = 520.0;
const COVER: f32 = 44.0;
const PAD_X: f32 = 16.0;
const PAD_Y: f32 = 12.0;
const ICON: f32 = 16.0;
const GAP: f32 = 14.0;
/// Distance of the box from the bottom screen edge.
const BOTTOM: f32 = 28.0;
/// How long the OSD stays after the last change.
pub const LINGER: Duration = Duration::from_millis(1500);

/// Surface geometry in logical px: the box plus room for shadow and slide.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Geometry {
    pub w: u32,
    pub h: u32,
    /// Margin from the bottom screen edge.
    pub margin_bottom: i32,
    /// Box position inside the surface.
    pub box_x: f32,
    pub box_y: f32,
    pub box_h: f32,
}

fn box_w(kind: OsdKind) -> f32 {
    match kind {
        OsdKind::Media => MEDIA_W,
        OsdKind::Dictate => DICTATE_W,
        _ => BOX_W,
    }
}

pub fn geometry(t: &Theme, kind: OsdKind) -> Geometry {
    let media = kind == OsdKind::Media;
    let box_h = if media { (PAD_Y * 2.0 + COVER).round() } else { (PAD_Y * 2.0 + t.fs_body * 1.3).round() };
    let box_w = box_w(kind);
    let (side, top, below) = match t.shadow {
        Some(s) => (s.blur, (s.blur - s.dy).max(0.0), s.blur + s.dy),
        None => (0.0, 0.0, 0.0),
    };
    // Below the box the surface reaches at most to the screen edge (the rest of the shadow
    // would be off-screen anyway); the slide needs room too.
    let below = below.max(t.motion.enter_y).min(BOTTOM);
    Geometry {
        w: (box_w + 2.0 * side).ceil() as u32,
        h: (top + box_h + below).ceil() as u32,
        margin_bottom: (BOTTOM - below) as i32,
        box_x: side,
        box_y: top,
        box_h,
    }
}

/// Enter/leave animation, driven by timers while running.
#[derive(Clone, Copy, Debug, Default)]
pub enum Phase {
    #[default]
    Hidden,
    /// Waiting for configure/first frame.
    Pending,
    Entering(Instant),
    Shown,
    Leaving(Instant),
}

/// Visibility 0..1 of the box for `phase` (stepped or ease-out per theme). None when done.
pub fn progress(t: &Theme, phase: Phase, now: Instant) -> f32 {
    let lin = |start: Instant| (now.duration_since(start).as_secs_f32() * 1000.0 / t.motion.ms as f32).clamp(0.0, 1.0);
    let shape = |x: f32| match t.motion.steps {
        Some(n) => (x * n as f32).ceil() / n as f32,
        None => 1.0 - (1.0 - x).powi(3),
    };
    match phase {
        Phase::Hidden | Phase::Pending => 0.0,
        Phase::Entering(s) => shape(lin(s)),
        Phase::Shown => 1.0,
        Phase::Leaving(s) => 1.0 - shape(lin(s)),
    }
}

/// Whether the animation of `phase` is finished at `now`.
pub fn settled(t: &Theme, phase: Phase, now: Instant) -> bool {
    match phase {
        Phase::Entering(s) | Phase::Leaving(s) => now.duration_since(s).as_millis() >= t.motion.ms as u128,
        _ => true,
    }
}

/// Interval between animation repaints.
pub fn frame_interval(t: &Theme) -> Duration {
    match t.motion.steps {
        Some(n) => Duration::from_millis((t.motion.ms / n) as u64),
        None => Duration::from_millis(16),
    }
}

/// Paints the OSD into a surface of `surface_h` logical px (physical height / scale, so the
/// box ends on a whole pixel even at fractional scales).
/// Dictation: icon (accent while recording), state text, level bar on the right while recording.
fn paint_dictate(c: &mut Canvas, t: &Theme, st: &OsdState, text: &str, x: f32, cy: f32, w: f32) {
    let recording = !st.muted;
    let fg = if recording { t.accent } else { t.text };
    c.text(x + PAD_X, cy, st.kind.icon(st.value, st.muted), Font { family: ICON_FONT, size: ICON, weight: 400 }, fg);
    let f = Font { family: t.font_ui, size: t.fs_body, weight: 400 };
    let tx = x + PAD_X + ICON + GAP;
    let bar_w = if recording { 64.0 } else { 0.0 };
    let end = x + w - PAD_X - if recording { bar_w + GAP } else { 0.0 };
    // Live text grows at the end: keep its newest words.
    let s = fit_tail(c, text, f, end - tx);
    c.text(tx, cy, &s, f, t.text);
    if recording {
        let th = 6.0;
        let bx = x + w - PAD_X - bar_w;
        let ty = (cy - th / 2.0).round();
        c.rrect(bx, ty, bar_w, th, th / 2.0, t.line_strong);
        let fw = bar_w * st.value.min(100) as f32 / 100.0;
        if fw > 0.5 {
            c.rrect(bx, ty, fw.max(th), th, th / 2.0, t.accent);
        }
    }
}

pub fn paint(c: &mut Canvas, t: &Theme, st: &OsdState, vis: f32, surface_h: f32, media: Option<&crate::media::View>, text: &str) {
    let g = geometry(t, st.kind);
    c.set_alpha(vis);
    c.set_offset(0.0, (1.0 - vis) * t.motion.enter_y);
    let below = g.h as f32 - g.box_y - g.box_h;
    let bw = box_w(st.kind);
    let (x, y, w, h) = (g.box_x, g.box_y, bw, surface_h - g.box_y - below);
    let r = t.radius_pill.min(h / 2.0);
    if let Some(s) = t.shadow {
        c.shadow(x, y + s.dy, w, h, r, s.blur * 0.5, s.color);
    }
    c.rrect(x, y, w, h, r, t.surface);
    c.border(x, y, w, h, r, t.border, t.line);

    let cy = y + h / 2.0;
    if st.kind == OsdKind::Media {
        paint_media(c, t, st, media, x, y, w, h);
        c.set_alpha(1.0);
        c.set_offset(0.0, 0.0);
        return;
    }
    if st.kind == OsdKind::Dictate {
        paint_dictate(c, t, st, text, x, cy, w);
        c.set_alpha(1.0);
        c.set_offset(0.0, 0.0);
        return;
    }
    let off = st.muted;
    let fg = if off { t.muted } else { t.text };
    c.text(x + PAD_X, cy, st.kind.icon(st.value, st.muted), Font { family: ICON_FONT, size: ICON, weight: 400 }, fg);
    if st.kind == OsdKind::Output {
        let f = Font { family: t.font_ui, size: t.fs_body, weight: 400 };
        let tx = x + PAD_X + ICON + GAP;
        let s = fit(c, text, f, x + w - PAD_X - tx);
        c.text(tx, cy, &s, f, t.text);
        c.set_alpha(1.0);
        c.set_offset(0.0, 0.0);
        return;
    }

    let num_font = Font { family: t.font_num, size: t.fs_body, weight: 400 };
    let num_w = c.measure("100", num_font);
    let label = st.value.to_string();
    let lw = c.measure(&label, num_font);
    c.text(x + w - PAD_X - lw, cy, &label, num_font, fg);

    let tx = x + PAD_X + ICON + GAP;
    let tw = w - PAD_X - num_w - GAP - (tx - x);
    let frac = st.value.min(100) as f32 / 100.0;
    let fill = if off { t.faint } else { t.accent };
    if t.osd_segmented {
        // 10 px blocks with 2 px gaps; the fill is clipped like the CSS gradient.
        let th = 8.0;
        let ty = (cy - th / 2.0).round();
        let fill_end = tx + tw * frac;
        let mut sx = tx;
        while sx < tx + tw {
            let sw = 10.0f32.min(tx + tw - sx);
            c.rect(sx, ty, sw, th, t.line_strong);
            let fw = (fill_end - sx).clamp(0.0, sw);
            c.rect(sx, ty, fw, th, fill);
            sx += 12.0;
        }
    } else {
        let th = 6.0;
        let ty = cy - th / 2.0;
        let tr = t.radius_pill.min(th / 2.0);
        c.rrect(tx, ty, tw, th, tr, t.line_strong);
        if frac > 0.0 {
            c.rrect(tx, ty, (tw * frac).max(th), th, tr, fill);
        }
    }
    c.set_alpha(1.0);
    c.set_offset(0.0, 0.0);
}

/// Media OSD content: cover (or a note glyph), title over artist, play state on the right.
#[allow(clippy::too_many_arguments)]
fn paint_media(c: &mut Canvas, t: &Theme, st: &OsdState, v: Option<&crate::media::View>, x: f32, y: f32, w: f32, h: f32) {
    let r = (t.radius * 0.5).min(8.0);
    // Same margin around the cover on all sides.
    let (cx, cy0) = ((x + (h - COVER) / 2.0).max(x + 8.0), y + (h - COVER) / 2.0);
    c.rrect(cx, cy0, COVER, COVER, r, t.surface_2);
    let drawn = v.and_then(|v| v.cover).is_some_and(|k| c.image(cx, cy0, COVER, COVER, r, k));
    if !drawn {
        let f = Font { family: ICON_FONT, size: 20.0, weight: 400 };
        let g = "\u{f075a}";
        let gw = c.measure(g, f);
        c.text(cx + (COVER - gw) / 2.0, cy0 + COVER / 2.0, g, f, t.muted);
    }
    let tx = cx + COVER + GAP;
    let state_f = Font { family: ICON_FONT, size: ICON + 2.0, weight: 400 };
    let icon = st.kind.icon(0, st.muted);
    let iw = c.measure(icon, state_f);
    let right = x + w - PAD_X - iw - GAP;
    let tf = Font { family: t.font_ui, size: t.fs_body, weight: t.weight_strong };
    let af = Font { family: t.font_ui, size: t.fs_small, weight: 400 };
    let (title, artist) = match v {
        Some(v) => (if v.title.is_empty() { v.player.clone() } else { v.title.clone() }, v.artist.clone()),
        None => ("No player".to_string(), String::new()),
    };
    let mid = y + h / 2.0;
    if artist.is_empty() {
        let tl = fit(c, &title, tf, right - tx);
        c.text(tx, mid, &tl, tf, t.text);
    } else {
        let tl = fit(c, &title, tf, right - tx);
        c.text(tx, mid - t.fs_body * 0.62, &tl, tf, t.text);
        let al = fit(c, &artist, af, right - tx);
        c.text(tx, mid + t.fs_small * 0.78, &al, af, t.muted);
    }
    c.text(x + w - PAD_X - iw, mid, icon, state_f, if st.muted { t.muted } else { t.accent });
}

/// `s` cut with an ellipsis to fit `max_w`.
/// Like `fit`, but cuts at the start: "…newest words".
fn fit_tail(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    if c.measure(s, f) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = "…".to_string() + &chars[chars.len() - mid..].iter().collect::<String>();
        if c.measure(&cand, f) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    "…".to_string() + chars[chars.len() - lo..].iter().collect::<String>().trim_start()
}

pub fn fit(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    if c.measure(s, f) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        if c.measure(&cand, f) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}
