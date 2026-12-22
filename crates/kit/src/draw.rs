//! Small drawing helpers the apps share.

use luneo_render::theme::{ICON_FONT, Theme};
use luneo_render::{Canvas, Font, Rgba};

/// The theme's text font.
pub fn ui(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } }
}

/// The icon font.
pub fn icon(size: f32) -> Font {
    Font { family: ICON_FONT, size, weight: 400 }
}

/// `s` cut to `w` with an ellipsis.
pub fn fit(c: &mut Canvas, s: &str, f: Font, w: f32) -> String {
    if c.measure(s, f) <= w {
        return s.to_string();
    }
    // Never more than what could fit at a third of the size per character.
    let chars: Vec<char> = s.chars().take((w / f.size * 6.0) as usize + 8).collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let t: String = chars[..mid].iter().collect::<String>() + "…";
        if c.measure(&t, f) <= w { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

pub fn centred(c: &mut Canvas, cx: f32, cy: f32, s: &str, f: Font, col: Rgba) {
    let w = c.measure(s, f);
    c.text(cx - w / 2.0, cy, s, f, col);
}

/// The colour of a person or chat, always the same one.
pub fn tint(name: &str) -> Rgba {
    const C: [u32; 9] = [0xffd75f, 0xb5d8a4, 0x8fc7c0, 0xe8c26a, 0xea9999, 0xe69f5c, 0x7fae6b, 0x6fa8dc, 0xc9a4d8];
    let h = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    Rgba::hex(C[(h >> 7) as usize % C.len()])
}

/// `a` with `b` over it at strength `k`.
pub fn mix(a: Rgba, b: Rgba, k: f32) -> Rgba {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), a.3)
}

/// RGBA pixels as a PAM file (snapshots).
pub fn write_pam(path: &str, w: u32, h: u32, px: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    write!(f, "P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n")?;
    f.write_all(px)
}
