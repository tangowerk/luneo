//! Small things every surface of luneod draws alike: fonts, buttons, shadows, icons, shortened texts.

use luneo_render::{Canvas, Font};

use crate::sysbus::{NetKind, SysState};
use crate::theme::{ICON_FONT, Theme};


pub(crate) const I_BAT_ALERT: &str = "\u{f0083}";
const I_BAT_CHARGING: &str = "\u{f0084}";
const I_WIFI: [&str; 5] = ["\u{f092f}", "\u{f091f}", "\u{f0922}", "\u{f0925}", "\u{f0928}"];
const I_WIFI_OFF: &str = "\u{f05aa}";
const I_ETHERNET: &str = "\u{f0200}";

/// Offline (md-web_off): neither the cable's nor the Wi-Fi's symbol, either could be the way back.
pub(crate) const I_OFFLINE: &str = "\u{f0a8e}";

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

pub(crate) fn enter(c: &mut Canvas, t: &Theme, vis: f32) {
    c.set_alpha(vis);
    c.set_offset(0.0, -(1.0 - vis) * t.motion.enter_y);
}

pub(crate) fn leave(c: &mut Canvas) {
    c.set_alpha(1.0);
    c.set_offset(0.0, 0.0);
}

/// The network chip of the panel's status line: the real connection (Ethernet, the Wi-Fi network
/// with its strength, offline), whether that is bad, and whether a VPN is up.
pub fn net_chip(sys: Option<&SysState>, wifi_off: bool) -> (&'static str, String, bool, bool) {
    let vpn = sys.is_some_and(|s| s.vpns.iter().any(|v| v.up));
    let Some(n) = sys.and_then(|s| s.net.as_ref()) else { return (I_OFFLINE, "unknown".into(), false, vpn) };
    match (n.connected(), n.kind) {
        (true, NetKind::Wifi) => {
            let i = n.strength.map_or(4, |s| ((s as usize + 12) / 25).clamp(1, 4));
            (I_WIFI[i], if n.name.is_empty() { "Wi-Fi".into() } else { n.name.clone() }, false, vpn)
        }
        (true, NetKind::Wired) => (I_ETHERNET, "LAN".into(), false, vpn),
        (true, _) => (I_ETHERNET, if n.name.is_empty() { "Connected".into() } else { n.name.clone() }, false, vpn),
        (false, _) if n.unknown() => (I_OFFLINE, "…".into(), false, false),
        (false, _) if wifi_off => (I_WIFI_OFF, "Offline · Wi-Fi off".into(), true, false),
        (false, _) => (I_OFFLINE, "Offline".into(), true, false),
    }
}

/// Small text button right-aligned at `right`; returns its left edge.
pub(crate) fn button(c: &mut Canvas, t: &Theme, right: f32, cy: f32, s: &str, primary: bool) -> f32 {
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
pub(crate) fn button_at(c: &mut Canvas, t: &Theme, x: f32, cy: f32, s: &str, primary: bool) -> f32 {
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

pub(crate) fn selection(c: &mut Canvas, t: &Theme, mark: usize, x: f32, y: f32, w: f32, h: f32) {
    if t.selection_edge {
        c.rect(x, y, 2.0, h, t.accent);
    } else {
        c.under(mark, |c| c.rect(x + t.border, y, w - 2.0 * t.border, h, t.surface_hi));
    }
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
    fn offline_shows_neither_cable_nor_wifi() {
        let net = |state, kind| SysState { net: Some(crate::sysbus::Net { state, kind, name: String::new(), strength: None }), ..Default::default() };
        let chip = |s: &SysState, wifi_off| {
            let (g, text, bad, _) = net_chip(Some(s), wifi_off);
            (g, text, bad)
        };
        assert_eq!(chip(&net(20, NetKind::None), false), (I_OFFLINE, "Offline".into(), true));
        assert_eq!(chip(&net(70, NetKind::Wired), false), (I_ETHERNET, "LAN".into(), false));
        assert!(I_WIFI.contains(&chip(&net(70, NetKind::Wifi), false).0));
    }
}
