//! Built-in themes (docs/design-tokens.md), shared by luneod and luneo-lock.

use crate::Rgba;

/// Font files the themes use; only these are loaded (no system-wide scan).
pub const FONT_FILES: &[&str] = &[
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Italic.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-BoldItalic.ttf",
    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
    "/usr/share/fonts/Adwaita/AdwaitaSans-Italic.ttf",
    "/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf",
    "/usr/share/fonts/Adwaita/AdwaitaMono-Bold.ttf",
    // Colour emoji (memory-mapped: only glyphs drawn cost memory).
    "/usr/share/fonts/noto/NotoColorEmoji.ttf",
];

/// The font of the Wopr theme (VT323, SIL Open Font License: fonts/VT323-OFL.txt), part of the program.
pub const TERMINAL_FONT: &str = "VT323";
pub const TERMINAL_FONT_DATA: &[u8] = include_bytes!("../fonts/VT323-Regular.ttf");

/// How much larger a font is set than asked for: the terminal font's letters are small for their size.
pub fn font_scale(family: &str) -> f32 {
    if family == TERMINAL_FONT { 1.3 } else { 1.0 }
}

/// Icons come from the Nerd Font in every theme.
pub const ICON_FONT: &str = "JetBrainsMono Nerd Font";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeName {
    Ember,
    Lunar,
    Glass,
    Wopr,
}

impl ThemeName {
    pub const ALL: [ThemeName; 4] = [ThemeName::Ember, ThemeName::Lunar, ThemeName::Glass, ThemeName::Wopr];

    pub fn parse(s: &str) -> Option<ThemeName> {
        match s {
            "ember" => Some(ThemeName::Ember),
            "lunar" => Some(ThemeName::Lunar),
            "glass" => Some(ThemeName::Glass),
            "wopr" => Some(ThemeName::Wopr),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Shadow {
    pub dy: f32,
    /// CSS blur radius.
    pub blur: f32,
    pub color: Rgba,
}

#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub ms: u32,
    /// Stepped motion (Ember): this many repaints, no interpolation. None = ease-out.
    pub steps: Option<u32>,
    /// Slide distance on enter, logical px.
    pub enter_y: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub name: ThemeName,
    pub font_ui: &'static str,
    pub font_num: &'static str,
    pub fs_body: f32,
    pub fs_small: f32,
    pub fs_large: f32,
    pub fs_label: f32,
    pub label_upper: bool,
    pub weight_strong: u16,
    pub surface: Rgba,
    pub surface_2: Rgba,
    pub surface_hi: Rgba,
    pub line: Rgba,
    pub line_strong: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub faint: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
    pub active: Rgba,
    pub warn: Rgba,
    pub ok: Rgba,
    pub radius: f32,
    pub radius_pill: f32,
    pub border: f32,
    pub shadow: Option<Shadow>,
    pub pad: f32,
    pub gap: f32,
    pub motion: Motion,
    /// Form tokens.
    pub osd_segmented: bool,
    /// Gap of strip and column to the screen edge (0: flush strip with a bottom hairline).
    pub strip_inset: f32,
    /// Current workspace as a 2 px underline (else a filled pill).
    pub ws_underline: bool,
    /// Meters and clock in the accent colour (else text colour).
    pub accent_figures: bool,
    /// Selected row as a 2 px accent edge (else a `surface_hi` fill).
    pub selection_edge: bool,
}

const fn hex(v: u32) -> Rgba {
    Rgba::hex(v)
}

const fn white(a: f32) -> Rgba {
    Rgba(255, 255, 255, (a * 255.0) as u8)
}

/// Ember: its own colours on Glass's shapes (font, radii, spacing, shadow, motion; 2026-12-16). Black
/// with warm greys, the selection glows a little (2026-12-22).
pub const EMBER: Theme = Theme {
    name: ThemeName::Ember,
    font_ui: "Adwaita Sans",
    font_num: "Adwaita Sans",
    fs_body: 14.0,
    fs_small: 12.0,
    fs_large: 22.0,
    fs_label: 12.0,
    label_upper: false,
    weight_strong: 600,
    surface: hex(0x000000),
    surface_2: hex(0x120f0b),
    surface_hi: hex(0x24190a),
    line: hex(0x2c261e),
    line_strong: hex(0x443a2d),
    text: hex(0xece5d8),
    muted: hex(0xa39a8b),
    faint: hex(0x8e8678),
    accent: hex(0xf29a1f),
    on_accent: hex(0x000000),
    active: hex(0x00f0ff),
    warn: hex(0xd35f5f),
    ok: hex(0x8ec07c),
    radius: 16.0,
    radius_pill: 999.0,
    border: 1.0,
    shadow: Some(Shadow { dy: 12.0, blur: 40.0, color: Rgba(0, 0, 0, 89) }),
    pad: 14.0,
    gap: 10.0,
    motion: Motion { ms: 200, steps: None, enter_y: 10.0 },
    osd_segmented: false,
    strip_inset: 8.0,
    ws_underline: false,
    accent_figures: true,
    selection_edge: false,
};

pub const LUNAR: Theme = Theme {
    name: ThemeName::Lunar,
    font_ui: "Adwaita Sans",
    font_num: "Adwaita Mono",
    fs_body: 14.0,
    fs_small: 12.0,
    fs_large: 20.0,
    fs_label: 12.0,
    label_upper: false,
    weight_strong: 600,
    surface: hex(0x17181b),
    surface_2: hex(0x1e1f23),
    surface_hi: hex(0x2a2c31),
    line: hex(0x2c2e33),
    line_strong: hex(0x3b3e44),
    text: hex(0xe6e6e3),
    muted: hex(0xa6a8ad),
    faint: hex(0x90939a),
    accent: hex(0xc9d3e6),
    on_accent: hex(0x101114),
    active: hex(0xffffff),
    warn: hex(0xe5826b),
    ok: hex(0xa7c4a0),
    radius: 10.0,
    radius_pill: 999.0,
    border: 1.0,
    shadow: Some(Shadow { dy: 8.0, blur: 28.0, color: Rgba(0, 0, 0, 115) }),
    pad: 12.0,
    gap: 10.0,
    motion: Motion { ms: 160, steps: None, enter_y: 6.0 },
    osd_segmented: false,
    strip_inset: 8.0,
    ws_underline: false,
    accent_figures: false,
    selection_edge: false,
};

pub const GLASS: Theme = Theme {
    name: ThemeName::Glass,
    font_ui: "Adwaita Sans",
    font_num: "Adwaita Sans",
    fs_body: 14.0,
    fs_small: 12.0,
    fs_large: 22.0,
    fs_label: 12.0,
    label_upper: false,
    weight_strong: 600,
    surface: Rgba(24, 26, 34, 148),
    surface_2: white(0.06),
    surface_hi: white(0.12),
    line: white(0.09),
    line_strong: white(0.16),
    text: hex(0xf2f3f7),
    muted: hex(0xb4b9c5),
    faint: hex(0x9aa0ae),
    accent: hex(0x8fb0ff),
    on_accent: hex(0x0c1020),
    active: hex(0xffffff),
    warn: hex(0xff8a78),
    ok: hex(0x8fe0b0),
    radius: 16.0,
    radius_pill: 999.0,
    border: 1.0,
    shadow: Some(Shadow { dy: 12.0, blur: 40.0, color: Rgba(0, 0, 0, 89) }),
    pad: 14.0,
    gap: 10.0,
    motion: Motion { ms: 200, steps: None, enter_y: 10.0 },
    osd_segmented: false,
    strip_inset: 8.0,
    ws_underline: false,
    accent_figures: false,
    selection_edge: false,
};

/// Wopr: a war room's terminal of 1983. Pale phosphor on black, the VT323 terminal font, square boxes, metres in
/// segments, movement in steps; its background is a chart of the world, its screensaver plays (2026-12-23).
pub const WOPR: Theme = Theme {
    name: ThemeName::Wopr,
    font_ui: TERMINAL_FONT,
    font_num: TERMINAL_FONT,
    fs_body: 14.0,
    fs_small: 12.0,
    fs_large: 22.0,
    fs_label: 12.0,
    label_upper: true,
    weight_strong: 400,
    surface: hex(0x03080a),
    surface_2: hex(0x07141a),
    surface_hi: hex(0x0c2a34),
    line: hex(0x12343f),
    line_strong: hex(0x2a7488),
    text: hex(0xc4f3ff),
    muted: hex(0x86c9d9),
    faint: hex(0x69a9b8),
    accent: hex(0x63e6ff),
    on_accent: hex(0x02080a),
    active: hex(0xffb54a),
    warn: hex(0xff6a4d),
    ok: hex(0x86f7b4),
    radius: 0.0,
    radius_pill: 0.0,
    border: 1.0,
    shadow: None,
    pad: 14.0,
    gap: 10.0,
    motion: Motion { ms: 120, steps: Some(4), enter_y: 0.0 },
    osd_segmented: true,
    strip_inset: 8.0,
    ws_underline: false,
    accent_figures: true,
    selection_edge: false,
};

pub fn theme(name: ThemeName) -> &'static Theme {
    match name {
        ThemeName::Ember => &EMBER,
        ThemeName::Lunar => &LUNAR,
        ThemeName::Glass => &GLASS,
        ThemeName::Wopr => &WOPR,
    }
}

impl ThemeName {
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeName::Ember => "ember",
            ThemeName::Lunar => "lunar",
            ThemeName::Glass => "glass",
            ThemeName::Wopr => "wopr",
        }
    }
}


/// Parses `#rrggbb` or `#rrggbbaa`.
pub fn parse_color(s: &str) -> Option<Rgba> {
    let h = s.strip_prefix('#')?;
    let v = u32::from_str_radix(h, 16).ok()?;
    match h.len() {
        6 => Some(Rgba((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)),
        8 => Some(Rgba((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8)),
        _ => None,
    }
}

/// Token names accepted in `[theme.overrides]`.
pub const OVERRIDE_KEYS: &[&str] = &[
    "surface", "surface_2", "surface_hi", "line", "line_strong", "text", "muted", "faint", "accent", "on_accent",
    "active", "warn", "ok", "fs_body", "fs_small", "fs_large", "fs_label", "radius", "radius_pill", "border", "pad",
    "gap", "motion_ms", "osd_segmented", "strip_inset", "ws_underline", "accent_figures", "selection_edge",
];

/// An override value: colour (string), number or flag.
#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Str(String),
    Num(f64),
    Flag(bool),
}

impl Token {
    /// Command-line form (`#rrggbb`, a number, true/false), as luneod hands overrides to luneo-lock.
    pub fn parse(s: &str) -> Token {
        match s {
            "true" => Token::Flag(true),
            "false" => Token::Flag(false),
            _ => s.parse::<f64>().map(Token::Num).unwrap_or_else(|_| Token::Str(s.to_string())),
        }
    }

    pub fn to_arg(&self) -> String {
        match self {
            Token::Str(s) => s.clone(),
            Token::Num(n) => n.to_string(),
            Token::Flag(b) => b.to_string(),
        }
    }
}

/// Applies one override to `t`.
pub fn apply_override(t: &mut Theme, key: &str, value: &Token) -> Result<(), String> {
    let color = |v: &Token| match v {
        Token::Str(s) => parse_color(s),
        _ => None,
    }
    .ok_or_else(|| format!("theme.overrides.{key}: expected \"#rrggbb\" or \"#rrggbbaa\""));
    let num = |v: &Token| match v {
        Token::Num(n) if (0.0..=1000.0).contains(n) => Some(*n as f32),
        _ => None,
    }
    .ok_or_else(|| format!("theme.overrides.{key}: expected a number 0..1000"));
    let flag = |v: &Token| match v {
        Token::Flag(b) => Ok(*b),
        _ => Err(format!("theme.overrides.{key}: expected true or false")),
    };
    match key {
        "surface" => t.surface = color(value)?,
        "surface_2" => t.surface_2 = color(value)?,
        "surface_hi" => t.surface_hi = color(value)?,
        "line" => t.line = color(value)?,
        "line_strong" => t.line_strong = color(value)?,
        "text" => t.text = color(value)?,
        "muted" => t.muted = color(value)?,
        "faint" => t.faint = color(value)?,
        "accent" => t.accent = color(value)?,
        "on_accent" => t.on_accent = color(value)?,
        "active" => t.active = color(value)?,
        "warn" => t.warn = color(value)?,
        "ok" => t.ok = color(value)?,
        "fs_body" => t.fs_body = num(value)?.max(6.0),
        "fs_small" => t.fs_small = num(value)?.max(6.0),
        "fs_large" => t.fs_large = num(value)?.max(6.0),
        "fs_label" => t.fs_label = num(value)?.max(6.0),
        "radius" => t.radius = num(value)?,
        "radius_pill" => t.radius_pill = num(value)?,
        "border" => t.border = num(value)?,
        "pad" => t.pad = num(value)?,
        "gap" => t.gap = num(value)?,
        "motion_ms" => t.motion.ms = (num(value)? as u32).max(1),
        "osd_segmented" => t.osd_segmented = flag(value)?,
        "strip_inset" => t.strip_inset = num(value)?.min(64.0),
        "ws_underline" => t.ws_underline = flag(value)?,
        "accent_figures" => t.accent_figures = flag(value)?,
        "selection_edge" => t.selection_edge = flag(value)?,
        _ => return Err(format!("theme.overrides.{key}: unknown token (known: {})", OVERRIDE_KEYS.join(", "))),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Even the faintest text stays readable (WCAG AA, 4.5:1), on the selection too.
    #[test]
    fn text_is_readable() {
        // Translucent surfaces: over Glass's own colour, opaque.
        let over = |c: Rgba, b: Rgba| {
            let m = |x: u8, y: u8| ((x as f32 * c.3 as f32 + y as f32 * (255 - c.3) as f32) / 255.0) as u8;
            Rgba(m(c.0, b.0), m(c.1, b.1), m(c.2, b.2), 255)
        };
        let lum = |c: Rgba| {
            let f = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * f(c.0) + 0.7152 * f(c.1) + 0.0722 * f(c.2)
        };
        for t in [&EMBER, &LUNAR, &GLASS, &WOPR] {
            let base = Rgba(t.surface.0, t.surface.1, t.surface.2, 255);
            for bg in [base, over(t.surface_2, base), over(t.surface_hi, base)] {
                for fg in [t.text, t.muted, t.faint] {
                    let (a, b) = (lum(fg), lum(bg));
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(ratio >= 4.5, "{:?}: {fg:?} on {bg:?} is {ratio:.1}:1", t.name);
                }
            }
        }
    }

    #[test]
    fn overrides_from_args() {
        let mut t = EMBER;
        apply_override(&mut t, "accent", &Token::parse("#112233")).unwrap();
        apply_override(&mut t, "radius", &Token::parse("6")).unwrap();
        apply_override(&mut t, "ws_underline", &Token::parse("false")).unwrap();
        assert_eq!(t.accent, Rgba(0x11, 0x22, 0x33, 255));
        assert_eq!(t.radius, 6.0);
        assert!(!t.ws_underline);
        assert!(apply_override(&mut t, "accent", &Token::parse("12")).is_err());
        assert_eq!(Token::parse(&Token::Num(2.5).to_arg()), Token::Num(2.5));
    }
}
