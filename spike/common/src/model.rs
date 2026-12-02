//! Sample content of the info panel (same as the M1 mockup) and theme colours.

pub struct Workspace {
    pub num: u8,
    pub name: &'static str,
    pub current: bool,
    pub has_windows: bool,
}

pub struct Meter {
    pub label: &'static str,
    pub value: f32,
    pub hot: bool,
}

pub struct Need {
    pub icon: &'static str,
    pub title: &'static str,
    pub detail: &'static str,
    pub action: &'static str,
}

pub struct Notif {
    pub icon: &'static str,
    pub title: &'static str,
    pub meta: &'static str,
    pub body: &'static str,
    pub old: bool,
}

pub struct Model {
    pub workspaces: Vec<Workspace>,
    pub clock: String,
    pub meters: Vec<Meter>,
    pub battery: u8,
    pub needs: Vec<Need>,
    pub notifs: Vec<Notif>,
}

// Nerd Font codepoints (JetBrainsMono Nerd Font) instead of the mockup's SVG icons.
pub const ICON_SHIELD: &str = "\u{f0483}";
pub const ICON_WIFI: &str = "\u{f05a9}";
pub const ICON_BATTERY: &str = "\u{f007f}";
pub const ICON_AGENT: &str = "\u{f06a9}";
pub const ICON_REC: &str = "\u{f044a}";
pub const ICON_MSG: &str = "\u{f0361}";
pub const ICON_CHECK: &str = "\u{f012c}";
pub const ICON_WINDOW: &str = "\u{f05b7}";

impl Model {
    pub fn sample() -> Self {
        let ws = |num, name, current, has_windows| Workspace { num, name, current, has_windows };
        let mut m = Model {
            workspaces: vec![
                ws(1, "luneo", true, true),
                ws(2, "web", false, true),
                ws(3, "chat", false, true),
                ws(4, "spark", false, false),
                ws(5, "", false, false),
            ],
            clock: String::new(),
            meters: vec![
                Meter { label: "C", value: 0.23, hot: false },
                Meter { label: "R", value: 0.88, hot: true },
                Meter { label: "G", value: 0.08, hot: false },
            ],
            battery: 64,
            needs: vec![
                Need { icon: ICON_AGENT, title: "claude is waiting", detail: "~/projects/luneo · ws 1", action: "Jump" },
                Need { icon: ICON_REC, title: "Recording screen", detail: "0:42 · DP-2", action: "Stop" },
            ],
            notifs: vec![
                Notif {
                    icon: ICON_MSG,
                    title: "Mara",
                    meta: "Signal · now",
                    body: "Can we move the call to 3 pm? The room is booked until then.",
                    old: false,
                },
                Notif {
                    icon: ICON_CHECK,
                    title: "Build finished",
                    meta: "cargo · 12 min",
                    body: "luneod release build, 0 warnings.",
                    old: true,
                },
                Notif {
                    icon: ICON_WINDOW,
                    title: "Download complete",
                    meta: "Chromium · 1 h",
                    body: "hyprland-0.56.2.tar.gz",
                    old: true,
                },
            ],
        };
        m.refresh_clock();
        m
    }

    pub fn refresh_clock(&mut self) {
        self.clock = chrono::Local::now().format("%a %-d %b  %H:%M").to_string();
    }
}

/// RGBA colour, straight (not premultiplied) alpha.
#[derive(Clone, Copy, Debug)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

const fn hex(v: u32) -> Rgba {
    Rgba((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)
}

const fn white(a: f32) -> Rgba {
    Rgba(255, 255, 255, (a * 255.0) as u8)
}

/// The tokens a surface needs (subset of docs/design-tokens.md).
pub struct Palette {
    pub font_ui: &'static str,
    pub font_num: &'static str,
    pub fs_body: f32,
    pub fs_small: f32,
    pub fs_label: f32,
    pub label_upper: bool,
    pub surface: Rgba,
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
    pub radius: f32,
    pub pad: f32,
    /// Ember: current workspace underlined, meters in accent; Glass: filled, meters in text.
    pub ember_forms: bool,
}

pub fn palette(theme: crate::Theme) -> Palette {
    match theme {
        crate::Theme::Ember => Palette {
            font_ui: "JetBrainsMono Nerd Font",
            font_num: "JetBrainsMono Nerd Font",
            fs_body: 14.0,
            fs_small: 12.0,
            fs_label: 11.0,
            label_upper: true,
            surface: hex(0x000000),
            surface_hi: hex(0x1a1a1a),
            line: hex(0x2a2a2a),
            line_strong: hex(0x3a3a3a),
            text: hex(0xd8d2c6),
            muted: hex(0x7d776c),
            faint: hex(0x4a463f),
            accent: hex(0xe68e0d),
            on_accent: hex(0x000000),
            active: hex(0x00f0ff),
            warn: hex(0xd35f5f),
            radius: 2.0,
            pad: 10.0,
            ember_forms: true,
        },
        crate::Theme::Glass => Palette {
            font_ui: "Adwaita Sans",
            font_num: "Adwaita Sans",
            fs_body: 14.0,
            fs_small: 12.0,
            fs_label: 11.0,
            label_upper: false,
            surface: Rgba(24, 26, 34, 148),
            surface_hi: white(0.12),
            line: white(0.09),
            line_strong: white(0.16),
            text: hex(0xf2f3f7),
            muted: hex(0xa4a9b6),
            faint: hex(0x6b7080),
            accent: hex(0x8fb0ff),
            on_accent: hex(0x0c1020),
            active: hex(0xffffff),
            warn: hex(0xff8a78),
            radius: 16.0,
            pad: 14.0,
            ember_forms: false,
        },
    }
}
