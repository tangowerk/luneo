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

pub fn geometry(t: &Theme) -> Geometry {
    let box_h = (PAD_Y * 2.0 + t.fs_body * 1.3).round();
    let (side, top, below) = match t.shadow {
        Some(s) => (s.blur, (s.blur - s.dy).max(0.0), s.blur + s.dy),
        None => (0.0, 0.0, 0.0),
    };
    // Below the box the surface reaches at most to the screen edge (the rest of the shadow
    // would be off-screen anyway); the slide needs room too.
    let below = below.max(t.motion.enter_y).min(BOTTOM);
    Geometry {
        w: (BOX_W + 2.0 * side).ceil() as u32,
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
pub fn paint(c: &mut Canvas, t: &Theme, st: &OsdState, vis: f32, surface_h: f32) {
    let g = geometry(t);
    c.set_alpha(vis);
    c.set_offset(0.0, (1.0 - vis) * t.motion.enter_y);
    let below = g.h as f32 - g.box_y - g.box_h;
    let (x, y, w, h) = (g.box_x, g.box_y, BOX_W, surface_h - g.box_y - below);
    let r = t.radius_pill.min(h / 2.0);
    if let Some(s) = t.shadow {
        c.shadow(x, y + s.dy, w, h, r, s.blur * 0.5, s.color);
    }
    c.rrect(x, y, w, h, r, t.surface);
    c.border(x, y, w, h, r, t.border, t.line);

    let cy = y + h / 2.0;
    let off = st.muted;
    let fg = if off { t.muted } else { t.text };
    c.text(x + PAD_X, cy, st.kind.icon(st.value, st.muted), Font { family: ICON_FONT, size: ICON, weight: 400 }, fg);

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
