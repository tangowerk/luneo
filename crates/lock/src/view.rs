//! What the lock screen shows, painted through [`Paint`] (Vulkan canvas or the CPU fallback).
//!
//! Plain theme surface, clock and date in the middle, the password field (dots) below, a line
//! for the fingerprint state or PAM's message under it, and the battery when it runs low.
//! Nothing about the session (no notifications, no screenshot).

use luneo_render::theme::{ICON_FONT, Theme};
use luneo_render::{Font, Rgba};

/// Drawing operations the view needs.
pub trait Paint {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba);
    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba);
    fn border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba);
    fn measure(&mut self, text: &str, f: Font) -> f32;
    /// Single line centred vertically on `cy`; returns the logical width.
    fn text(&mut self, x: f32, cy: f32, text: &str, f: Font, c: Rgba) -> f32;
    /// Soft shadow (the CPU fallback skips it).
    fn shadow(&mut self, _x: f32, _y: f32, _w: f32, _h: f32, _r: f32, _blur: f32, _c: Rgba) {}
}

impl Paint for luneo_render::Canvas<'_> {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba) {
        luneo_render::Canvas::rect(self, x, y, w, h, c)
    }
    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        luneo_render::Canvas::rrect(self, x, y, w, h, r, c)
    }
    fn border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba) {
        luneo_render::Canvas::border(self, x, y, w, h, r, bw, c)
    }
    fn measure(&mut self, text: &str, f: Font) -> f32 {
        luneo_render::Canvas::measure(self, text, f)
    }
    fn text(&mut self, x: f32, cy: f32, text: &str, f: Font, c: Rgba) -> f32 {
        luneo_render::Canvas::text(self, x, cy, text, f, c)
    }
    fn shadow(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, blur: f32, c: Rgba) {
        luneo_render::Canvas::shadow(self, x, y, w, h, r, blur, c)
    }
}

pub(crate) const I_LOCK: &str = "\u{f033e}";
pub(crate) const I_FINGER: &str = "\u{f0237}";
const I_BAT_LOW: &str = "\u{f0083}";

/// Fingerprint line state.
#[derive(Clone, Debug, PartialEq)]
pub enum Finger {
    /// Not (yet) known: nothing shown.
    Unknown,
    Ready,
    Note(String),
    Off,
}

#[derive(Clone, Debug)]
pub struct Model {
    /// e.g. `14:05`
    pub time: String,
    /// e.g. `Wednesday, 2 December`
    pub date: String,
    pub dots: usize,
    /// Password check running.
    pub checking: bool,
    /// Last error or PAM message (faillock wait), shown in the warn colour.
    pub error: Option<String>,
    pub finger: Finger,
    /// Battery percentage when low and discharging.
    pub battery_low: Option<u8>,
    /// Briefly true after a wrong password (field border in warn colour).
    pub shake: bool,
}

pub(crate) fn font(t: &Theme, size: f32, num: bool, weight: u16) -> Font {
    Font { family: if num { t.font_num } else { t.font_ui }, size, weight }
}

/// Paints the whole output (logical size `w`×`h`).
pub fn paint(p: &mut dyn Paint, t: &Theme, m: &Model, w: f32, h: f32) {
    // Opaque base: Glass's translucent surface must not show the session through.
    p.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 255));
    p.rect(0.0, 0.0, w, h, t.surface);

    let cx = w / 2.0;
    let mid = h * 0.42;
    let clock_f = font(t, (h * 0.075).clamp(48.0, 112.0), true, 300.max(t.weight_strong.min(400)));
    let tw = p.measure(&m.time, clock_f);
    let clock_c = if t.accent_figures { t.accent } else { t.text };
    p.text(cx - tw / 2.0, mid - clock_f.size * 0.55, &m.time, clock_f, clock_c);
    let date_f = font(t, t.fs_large, false, 400);
    let dw = p.measure(&m.date, date_f);
    p.text(cx - dw / 2.0, mid + date_f.size * 0.6, &m.date, date_f, t.muted);

    // Password field.
    let fw = 320.0_f32.min(w - 40.0);
    let fh = 44.0;
    let fx = cx - fw / 2.0;
    let fy = mid + date_f.size * 0.6 + 48.0;
    let r = t.radius.min(fh / 2.0);
    p.rrect(fx, fy, fw, fh, r, t.surface_2);
    let edge = if m.shake || m.error.is_some() {
        t.warn
    } else if m.checking {
        t.accent
    } else {
        t.line_strong
    };
    p.border(fx, fy, fw, fh, r, t.border.max(1.0), edge);
    let icon_f = Font { family: ICON_FONT, size: 16.0, weight: 400 };
    p.text(fx + 14.0, fy + fh / 2.0, I_LOCK, icon_f, t.muted);
    let text_x = fx + 40.0;
    let text_w = fw - 54.0;
    if m.dots == 0 {
        let f = font(t, t.fs_body, false, 400);
        let hint = if m.checking { "Checking…" } else { "Password" };
        p.text(text_x, fy + fh / 2.0, hint, f, t.faint);
    } else {
        let d = 8.0;
        let step = 14.0;
        let max = ((text_w / step) as usize).max(1);
        let n = m.dots.min(max);
        let c = if m.checking { t.muted } else { t.text };
        for i in 0..n {
            let x = text_x + i as f32 * step;
            p.rrect(x, fy + (fh - d) / 2.0, d, d, d / 2.0, c);
        }
    }

    // Status line: error first, else the fingerprint.
    let small = font(t, t.fs_small, false, 400);
    let sy = fy + fh + 22.0;
    let (icon, line, color) = match (&m.error, &m.finger) {
        (Some(e), _) => (None, e.clone(), t.warn),
        (None, Finger::Ready) => (Some(I_FINGER), "Touch the reader or type your password".to_string(), t.muted),
        (None, Finger::Note(n)) => (Some(I_FINGER), n.clone(), t.muted),
        _ => (None, String::new(), t.muted),
    };
    if !line.is_empty() {
        let iw = if icon.is_some() { 22.0 } else { 0.0 };
        let lw = p.measure(&line, small) + iw;
        let x = cx - lw / 2.0;
        if let Some(i) = icon {
            p.text(x, sy, i, Font { family: ICON_FONT, size: 15.0, weight: 400 }, t.muted);
        }
        p.text(x + iw, sy, &line, small, color);
    }

    if let Some(b) = m.battery_low {
        let s = format!("{b} %");
        let bw = p.measure(&s, small) + 22.0;
        let y = h - 36.0;
        p.text(cx - bw / 2.0, y, I_BAT_LOW, Font { family: ICON_FONT, size: 15.0, weight: 400 }, t.warn);
        p.text(cx - bw / 2.0 + 22.0, y, &s, small, t.warn);
    }
}

/// Local time and date for the clock.
pub fn now() -> (String, String, u32) {
    // SAFETY: time/localtime_r with valid pointers; tm is plain data.
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
        "December",
    ];
    let time = format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
    let date = format!(
        "{}, {} {}",
        DAYS[tm.tm_wday.clamp(0, 6) as usize],
        tm.tm_mday,
        MONTHS[tm.tm_mon.clamp(0, 11) as usize]
    );
    (time, date, tm.tm_sec.clamp(0, 60) as u32)
}

/// Battery percentage when below 20 % and not charging (first battery in sysfs).
pub fn battery_low() -> Option<u8> {
    let dir = std::fs::read_dir("/sys/class/power_supply").ok()?;
    for e in dir.flatten() {
        let p = e.path();
        if std::fs::read_to_string(p.join("type")).unwrap_or_default().trim() != "Battery" {
            continue;
        }
        let cap: u8 = std::fs::read_to_string(p.join("capacity")).ok()?.trim().parse().ok()?;
        let status = std::fs::read_to_string(p.join("status")).unwrap_or_default();
        let charging = matches!(status.trim(), "Charging" | "Full" | "Not charging");
        return (cap < 20 && !charging).then_some(cap);
    }
    None
}
