//! The systems and what their games need: core, mode of the TV set, place of the picture, options of the core.

use crate::pad::{Does, NOTHING};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Norm {
    Pal,
    Ntsc,
}

/// How a system runs in one TV norm.
#[derive(Debug)]
pub struct Way {
    /// A mode of luneo-beam with exactly the pixels of the system.
    pub mode: &'static str,
    /// x, y, width, height of the core's picture on the screen.
    pub picture: [u16; 4],
    /// RetroArch's sound buffer. At 50 Hz 32 ms block it now and then (repeated frames).
    pub audio_ms: u32,
    /// Options of the core that belong to the norm or the picture: always set.
    pub fixed: &'static [(&'static str, &'static str)],
    /// The same without what lies around the game's own picture.
    pub cut: Option<Cut>,
    pub drawn: Drawn,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Drawn {
    /// Pixel for pixel on the TV set.
    Own,
    /// No mode has this size: softened.
    Scaled,
    /// Scaled, and turned by a quarter: higher than wide.
    Upright,
}

#[derive(Debug)]
pub struct Cut {
    /// As in `Way`, every pixel in its old place.
    pub picture: [u16; 4],
    pub fixed: &'static [(&'static str, &'static str)],
    /// Also on the TV set. Not where the border is black anyway or a game chooses its own number of lines.
    pub tv: bool,
}

impl Way {
    /// The cut that counts, if it is wanted.
    pub fn cut(&self, wanted: bool, monitor: bool) -> Option<&Cut> {
        self.cut.as_ref().filter(|c| wanted && (monitor || c.tv))
    }
}

#[derive(Debug)]
pub struct System {
    pub id: &'static str,
    pub name: &'static str,
    /// File name of the libretro core without "_libretro.so".
    pub core: &'static str,
    /// Its folder name in RetroArch's saves and states.
    pub folder: &'static str,
    /// Repository of libretro-thumbnails on GitHub.
    pub covers: &'static str,
    /// File types, lower case.
    pub types: &'static [&'static str],
    /// Used when the file's name doesn't tell the norm.
    pub prefers: Norm,
    pub pal: Option<Way>,
    pub ntsc: Option<Way>,
    /// Options for the first start of a game; changes made in RetroArch's menu stay.
    pub first: &'static [(&'static str, &'static str)],
    /// What a button can do, and what the buttons of `pad::BUTTONS` do by default.
    pub does: &'static [(&'static str, Does)],
    pub pad: [&'static str; 10],
    /// How the core's options for keys on buttons begin ("" if it has none).
    pub keys: &'static str,
    /// Files of the machine itself (ROMs) in RetroArch's system folder: name, what it is, whether games need it.
    pub files: &'static [(&'static str, &'static str, bool)],
}

impl System {
    pub fn way(&self, norm: Norm) -> Option<&Way> {
        match norm {
            Norm::Pal => self.pal.as_ref(),
            Norm::Ntsc => self.ntsc.as_ref(),
        }
    }
}

/// Not one of `SYSTEMS`: nothing of RetroArch is behind it.
pub static STEAM: System = System {
    id: "steam",
    name: "Steam",
    core: "",
    folder: "",
    covers: "",
    types: &[],
    prefers: Norm::Ntsc,
    pal: None,
    ntsc: None,
    first: &[],
    does: &[],
    pad: [""; 10],
    keys: "",
    files: &[],
};

const NES_PAL: &[(&str, &str)] = &[
    ("nestopia_favored_system", "pal"),
    ("nestopia_overscan_h_left", "0"),
    ("nestopia_overscan_h_right", "0"),
    ("nestopia_overscan_v_bottom", "0"),
    ("nestopia_overscan_v_top", "0"),
];
const NES_NTSC: &[(&str, &str)] = &[
    ("nestopia_favored_system", "ntsc"),
    ("nestopia_overscan_h_left", "0"),
    ("nestopia_overscan_h_right", "0"),
    ("nestopia_overscan_v_bottom", "0"),
    ("nestopia_overscan_v_top", "0"),
];
const NES_CUT: &[(&str, &str)] = &[
    ("nestopia_overscan_h_left", "8"),
    ("nestopia_overscan_h_right", "8"),
    ("nestopia_overscan_v_bottom", "8"),
    ("nestopia_overscan_v_top", "8"),
];
/// Always the whole picture of the Amiga's lines, 2 hires pixels per low one; a game's own rate changes don't reach the TV set.
const AMIGA_PAL: &[(&str, &str)] = &[("puae_video_standard", "PAL"), ("puae_video_resolution", "hires"), ("puae_video_vresolution", "single"), ("puae_video_allow_hz_change", "disabled"), ("puae_crop", "disabled")];
const AMIGA_NTSC: &[(&str, &str)] = &[("puae_video_standard", "NTSC"), ("puae_video_resolution", "hires"), ("puae_video_vresolution", "single"), ("puae_video_allow_hz_change", "disabled"), ("puae_crop", "disabled")];
/// The core fills up the lines above and below, so its picture is exactly the screen.
const SEGA_PAL: &[(&str, &str)] = &[("genesis_plus_gx_overscan", "top/bottom"), ("genesis_plus_gx_region_detect", "pal")];
const SEGA_NTSC: &[(&str, &str)] = &[("genesis_plus_gx_overscan", "top/bottom"), ("genesis_plus_gx_region_detect", "ntsc-u")];
const SEGA_CUT: &[(&str, &str)] = &[("genesis_plus_gx_overscan", "disabled")];
const SEGA_FIRST: &[(&str, &str)] = &[("genesis_plus_gx_blargg_ntsc_filter", "disabled"), ("genesis_plus_gx_lcd_filter", "disabled")];

pub const SYSTEMS: &[System] = &[
    System {
        id: "nes",
        name: "NES",
        core: "nestopia",
        folder: "Nestopia",
        covers: "Nintendo_-_Nintendo_Entertainment_System",
        types: &["nes", "unf", "unif", "fds"],
        prefers: Norm::Ntsc,
        pal: Some(Way { mode: "288p50-256", picture: [0, 24, 256, 240], audio_ms: 48, fixed: NES_PAL, cut: Some(Cut { picture: [8, 32, 240, 224], fixed: NES_CUT, tv: true }), drawn: Drawn::Own }),
        ntsc: Some(Way { mode: "240p60-256", picture: [0, 0, 256, 240], audio_ms: 32, fixed: NES_NTSC, cut: Some(Cut { picture: [8, 8, 240, 224], fixed: NES_CUT, tv: true }), drawn: Drawn::Own }),
        first: &[
            ("nestopia_blargg_ntsc_filter", "disabled"),
            ("nestopia_palette", "royaltea"),
        ],
        does: &[("A", Does::Pad(8)), ("B", Does::Pad(0)), ("Turbo A", Does::Pad(9)), ("Turbo B", Does::Pad(1)), ("Select", Does::Pad(2)), ("Start", Does::Pad(3))],
        pad: ["B", "A", "Turbo B", "Turbo A", NOTHING, NOTHING, NOTHING, NOTHING, "Select", "Start"],
        keys: "",
        files: &[],
    },
    System {
        id: "snes",
        name: "Super Nintendo",
        core: "snes9x",
        folder: "Snes9x",
        covers: "Nintendo_-_Super_Nintendo_Entertainment_System",
        types: &["sfc", "smc", "swc", "fig"],
        prefers: Norm::Ntsc,
        pal: Some(Way {
            mode: "288p50-256",
            picture: [0, 24, 256, 239],
            audio_ms: 48,
            fixed: &[("snes9x_overscan", "disabled"), ("snes9x_region", "pal")],
            cut: Some(Cut { picture: [0, 32, 256, 224], fixed: &[("snes9x_overscan", "enabled")], tv: false }),
            drawn: Drawn::Own,
        }),
        ntsc: Some(Way {
            mode: "240p60-256",
            picture: [0, 8, 256, 224],
            audio_ms: 32,
            fixed: &[("snes9x_overscan", "enabled"), ("snes9x_region", "ntsc")],
            cut: None,
            drawn: Drawn::Own,
        }),
        first: &[("snes9x_blargg", "disabled"), ("snes9x_hires_blend", "disabled")],
        does: &[
            ("A", Does::Pad(8)),
            ("B", Does::Pad(0)),
            ("X", Does::Pad(9)),
            ("Y", Does::Pad(1)),
            ("L", Does::Pad(10)),
            ("R", Does::Pad(11)),
            ("Select", Does::Pad(2)),
            ("Start", Does::Pad(3)),
        ],
        pad: ["B", "A", "Y", "X", "L", "R", NOTHING, NOTHING, "Select", "Start"],
        keys: "",
        files: &[],
    },
    System {
        id: "c64",
        name: "Commodore 64",
        core: "vice_x64sc",
        folder: "VICE x64sc",
        covers: "Commodore_-_64",
        types: &["crt", "d64", "d71", "d81", "g64", "nib", "t64", "tap", "prg", "p00"],
        prefers: Norm::Pal,
        pal: Some(Way {
            mode: "288p50-320",
            picture: [0, 8, 320, 272],
            audio_ms: 48,
            // C64 pixels 1:1: only the borders at the sides are cut.
            fixed: &[
                ("vice_c64_model", "C64 PAL"),
                ("vice_aspect_ratio", "raw"),
                ("vice_crop", "manual"),
                ("vice_crop_mode", "both"),
                ("vice_manual_crop_left", "32"),
                ("vice_manual_crop_right", "32"),
                ("vice_manual_crop_top", "0"),
                ("vice_manual_crop_bottom", "0"),
            ],
            cut: Some(Cut { picture: [0, 43, 320, 200], fixed: &[("vice_manual_crop_top", "35"), ("vice_manual_crop_bottom", "37")], tv: true }),
            drawn: Drawn::Own,
        }),
        ntsc: None,
        first: &[
            ("vice_joyport", "2"),
            ("vice_sound_sample_rate", "48000"),
            ("vice_statusbar_startup", "disabled"),
        ],
        does: &[
            ("Fire", Does::Pad(0)),
            ("Space", Does::Key("RETROK_SPACE")),
            ("Return", Does::Key("RETROK_RETURN")),
            ("Run/Stop", Does::Key("RETROK_ESCAPE")),
            ("Key 1", Does::Key("RETROK_1")),
            ("Key 2", Does::Key("RETROK_2")),
            ("F1", Does::Key("RETROK_F1")),
            ("F3", Does::Key("RETROK_F3")),
            ("F5", Does::Key("RETROK_F5")),
            ("F7", Does::Key("RETROK_F7")),
            ("Key Y", Does::Key("RETROK_y")),
            ("Key N", Does::Key("RETROK_n")),
            ("Keyboard", Does::Key("TOGGLE_VKBD")),
        ],
        pad: ["Fire", NOTHING, NOTHING, "Space", NOTHING, NOTHING, "Run/Stop", "Return", "Keyboard", "Key 1"],
        keys: "vice_mapper",
        files: &[],
    },
    System {
        id: "megadrive",
        name: "Mega Drive",
        core: "genesis_plus_gx",
        folder: "Genesis Plus GX",
        covers: "Sega_-_Mega_Drive_-_Genesis",
        types: &["md", "gen", "smd", "bin"],
        prefers: Norm::Ntsc,
        pal: Some(Way { mode: "288p50-320", picture: [0, 0, 320, 288], audio_ms: 48, fixed: SEGA_PAL, cut: Some(Cut { picture: [0, 32, 320, 224], fixed: SEGA_CUT, tv: false }), drawn: Drawn::Own }),
        ntsc: Some(Way { mode: "240p60-320", picture: [0, 0, 320, 240], audio_ms: 32, fixed: SEGA_NTSC, cut: Some(Cut { picture: [0, 8, 320, 224], fixed: SEGA_CUT, tv: false }), drawn: Drawn::Own }),
        first: SEGA_FIRST,
        does: &[
            ("A", Does::Pad(1)),
            ("B", Does::Pad(0)),
            ("C", Does::Pad(8)),
            ("X", Does::Pad(10)),
            ("Y", Does::Pad(9)),
            ("Z", Does::Pad(11)),
            ("Mode", Does::Pad(2)),
            ("Start", Does::Pad(3)),
        ],
        pad: ["B", "C", "A", "Y", "X", "Z", NOTHING, NOTHING, "Mode", "Start"],
        keys: "",
        files: &[],
    },
    System {
        id: "mastersystem",
        name: "Master System",
        core: "genesis_plus_gx",
        folder: "Genesis Plus GX",
        covers: "Sega_-_Master_System_-_Mark_III",
        types: &["sms"],
        prefers: Norm::Ntsc,
        pal: Some(Way { mode: "288p50-256", picture: [0, 0, 256, 288], audio_ms: 48, fixed: SEGA_PAL, cut: Some(Cut { picture: [0, 48, 256, 192], fixed: SEGA_CUT, tv: false }), drawn: Drawn::Own }),
        ntsc: Some(Way { mode: "240p60-256", picture: [0, 0, 256, 240], audio_ms: 32, fixed: SEGA_NTSC, cut: Some(Cut { picture: [0, 24, 256, 192], fixed: SEGA_CUT, tv: false }), drawn: Drawn::Own }),
        first: SEGA_FIRST,
        does: &[("Button 1", Does::Pad(0)), ("Button 2", Does::Pad(8)), ("Pause", Does::Pad(3))],
        pad: ["Button 1", "Button 2", NOTHING, NOTHING, NOTHING, NOTHING, NOTHING, NOTHING, NOTHING, "Pause"],
        keys: "",
        files: &[],
    },
    System {
        id: "amiga",
        name: "Amiga",
        core: "puae",
        folder: "PUAE",
        covers: "Commodore_-_Amiga",
        types: &["lha", "adf", "adz", "dms", "ipf", "hdf", "hdz"],
        prefers: Norm::Pal,
        // Hires pixels, so low and high resolution fill the same screen; at the rate of 13.5 MHz they have nearly the Amiga's shape.
        pal: Some(Way { mode: "288p50", picture: [0, 0, 720, 287], audio_ms: 48, fixed: AMIGA_PAL, cut: None, drawn: Drawn::Own }),
        // The core has 242 lines: the last two hang over rather than squeezing the picture.
        ntsc: Some(Way { mode: "240p60", picture: [0, 0, 720, 242], audio_ms: 32, fixed: AMIGA_NTSC, cut: None, drawn: Drawn::Own }),
        first: &[("puae_statusbar_startup", "disabled"), ("puae_floppy_speed", "100"), ("puae_analogmouse", "both")],
        does: &[
            ("Fire", Does::Pad(0)),
            ("Fire 2", Does::Pad(8)),
            ("Left mouse button", Does::Key("MOUSE_LEFT_BUTTON")),
            ("Right mouse button", Does::Key("MOUSE_RIGHT_BUTTON")),
            ("Up (jump)", Does::Key("JOYSTICK_UP")),
            ("Space", Does::Key("RETROK_SPACE")),
            ("Return", Does::Key("RETROK_RETURN")),
            ("Esc", Does::Key("RETROK_ESCAPE")),
            ("F1", Does::Key("RETROK_F1")),
            ("F2", Does::Key("RETROK_F2")),
            ("F10", Does::Key("RETROK_F10")),
            ("Key 1", Does::Key("RETROK_1")),
            ("Key 2", Does::Key("RETROK_2")),
            ("Key P", Does::Key("RETROK_p")),
            ("Keyboard", Does::Key("TOGGLE_VKBD")),
        ],
        pad: ["Fire", "Fire 2", "Space", "Up (jump)", "F1", "Esc", "Left mouse button", "Right mouse button", "Keyboard", "Return"],
        keys: "puae_mapper",
        files: &[
            ("kick34005.A500", "Kickstart 1.3 (A500)", true),
            ("kick40068.A1200", "Kickstart 3.1 (A1200)", true),
            ("kick33180.A500", "Kickstart 1.2 (A500)", false),
            ("kick37175.A500", "Kickstart 2.04 (A500+)", false),
            ("kick40063.A600", "Kickstart 3.1 (A600)", false),
            ("kick39106.A1200", "Kickstart 3.0 (A1200)", false),
        ],
    },
    System {
        id: crate::arcade::ID,
        name: "Arcade",
        core: "fbneo",
        folder: "FinalBurn Neo",
        covers: "FBNeo_-_Arcade_Games",
        // Zip files that only their folder or FBNeo's list tell apart.
        types: &[],
        prefers: Norm::Ntsc,
        pal: None,
        // Stands for all: the board itself says how it draws (`arcade::way`).
        ntsc: Some(Way { mode: "240p60-384", picture: [0, 8, 384, 224], audio_ms: 48, fixed: crate::arcade::FIXED, cut: None, drawn: Drawn::Own }),
        first: &[],
        does: &[
            ("Button 1", Does::Pad(0)),
            ("Button 2", Does::Pad(8)),
            ("Button 3", Does::Pad(1)),
            ("Button 4", Does::Pad(9)),
            ("Button 5", Does::Pad(10)),
            ("Button 6", Does::Pad(11)),
            ("Button 7", Does::Pad(12)),
            ("Button 8", Does::Pad(13)),
            ("Coin", Does::Pad(2)),
            ("Start", Does::Pad(3)),
        ],
        // FBNeo's own order: with six buttons punches are X, Y, LB and kicks A, B, RB.
        pad: ["Button 1", "Button 2", "Button 3", "Button 4", "Button 5", "Button 6", "Button 7", "Button 8", "Coin", "Start"],
        keys: "",
        files: &[
            ("fbneo/neogeo.zip", "Neo Geo", false),
            ("fbneo/pgm.zip", "PolyGame Master", false),
            ("fbneo/nmk004.zip", "NMK sound chip", false),
            ("fbneo/midssio.zip", "Midway sound board", false),
            ("fbneo/ym2608.zip", "Yamaha sound chip", false),
            ("fbneo/cchip.zip", "Taito C-Chip", false),
            ("fbneo/decocass.zip", "Data East cassettes", false),
            ("fbneo/bubsys.zip", "Konami Bubble System", false),
            ("fbneo/isgsm.zip", "ISG Selection Master", false),
            ("fbneo/namcoc69.zip", "Namco C69", false),
            ("fbneo/namcoc70.zip", "Namco C70", false),
            ("fbneo/namcoc75.zip", "Namco C75", false),
        ],
    },
];

pub fn by_id(id: &str) -> Option<&'static System> {
    SYSTEMS.iter().find(|s| s.id == id)
}

/// The system of a file name's type.
pub fn by_type(name: &str) -> Option<&'static System> {
    let kind = name.rsplit_once('.')?.1.to_ascii_lowercase();
    SYSTEMS.iter().find(|s| s.types.contains(&kind.as_str()))
}

/// The system a folder's name tells ("Super Nintendo", "SNES", "Nintendo - Super Nintendo Entertainment System").
pub fn by_folder(p: &std::path::Path) -> Option<&'static System> {
    const NAMES: &[(&str, &[&str])] = &[
        ("arcade", &["arcade", "fbneo", "finalburn neo"]),
        ("snes", &["snes", "super nintendo", "super nes", "superfamicom", "super famicom"]),
        ("nes", &["nes", "nintendo entertainment system", "famicom"]),
        ("c64", &["c64", "commodore 64", "commodore - 64"]),
        ("megadrive", &["mega drive", "megadrive", "genesis"]),
        ("amiga", &["amiga"]),
        ("mastersystem", &["master system", "mastersystem", "sms"]),
    ];
    p.ancestors().skip(1).filter_map(|d| d.file_name()).find_map(|d| {
        let d = d.to_string_lossy().to_lowercase();
        let has = |n: &str| if n.len() < 4 || n == "snes" { d.split(|c: char| !c.is_alphanumeric()).any(|w| w == n) } else { d.contains(n) };
        NAMES.iter().find(|(_, l)| l.iter().any(|n| has(n))).and_then(|(id, _)| by_id(id))
    })
}

/// The norm as the usual names tell it: "Game (Europe) (Rev 1)". `None`: nothing there, or both.
pub fn norm_of(name: &str) -> Option<Norm> {
    const PAL: &[&str] = &[
        "europe", "germany", "france", "spain", "italy", "uk", "united kingdom", "australia", "sweden", "netherlands", "pal", "e", "g",
    ];
    const NTSC: &[&str] = &["usa", "japan", "canada", "korea", "brazil", "ntsc", "u", "j", "ju"];
    let (mut pal, mut ntsc) = (false, false);
    for group in name.split(['(', '[']).skip(1) {
        let group = group.split([')', ']']).next().unwrap_or("").to_ascii_lowercase();
        for word in group.split(',').map(str::trim) {
            pal |= PAL.contains(&word);
            ntsc |= NTSC.contains(&word);
        }
    }
    match (pal, ntsc) {
        (true, false) => Some(Norm::Pal),
        (false, true) => Some(Norm::Ntsc),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luneo_beam_proto::Mode;

    #[test]
    fn pictures_fit_their_modes() {
        for s in SYSTEMS {
            assert!(s.way(s.prefers).is_some(), "{}", s.id);
            for (way, hz) in [(&s.pal, 50), (&s.ntsc, 60)] {
                let Some(way) = way else { continue };
                let mode = Mode::from_name(way.mode).unwrap_or_else(|| panic!("{}: {}", s.id, way.mode));
                let [x, y, w, h] = way.picture.map(usize::from);
                assert!(x + w <= mode.width() && y + h <= mode.height() + 2, "{} {}", s.id, way.mode);
                if let Some(c) = &way.cut {
                    let [cx, cy, cw, ch] = c.picture.map(usize::from);
                    assert!(cx >= x && cy >= y && cx + cw <= x + w && cy + ch <= y + h, "{} {}", s.id, way.mode);
                }
                assert_eq!((1_000_000_000 + mode.period_ns() / 2) / mode.period_ns(), hz, "{}", s.id);
            }
        }
    }

    #[test]
    fn every_type_belongs_to_one_system() {
        let mut all: Vec<_> = SYSTEMS.iter().flat_map(|s| s.types).collect();
        let n = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), n);
    }

    #[test]
    fn systems_from_folders() {
        for (p, id) in [
            ("/nas/Roms/SNES/x.zip", Some("snes")),
            ("/nas/Nintendo - Super Nintendo Entertainment System/U/x.zip", Some("snes")),
            ("/nas/Nintendo - Nintendo Entertainment System/x.zip", Some("nes")),
            ("/nas/Sega - Mega Drive - Genesis/x.zip", Some("megadrive")),
            ("/nas/Commodore - 64/x.zip", Some("c64")),
            ("/nas/FBNeo - Arcade Games/x.zip", Some("arcade")),
            ("/nas/Business/x.zip", None),
        ] {
            assert_eq!(by_folder(std::path::Path::new(p)).map(|s| s.id), id, "{p}");
        }
    }

    #[test]
    fn norms_from_names() {
        for (name, norm) in [
            ("Super Mario World (Europe).zip", Some(Norm::Pal)),
            ("Mr. Nutz (Europe) (En,Fr).zip", Some(Norm::Pal)),
            ("Donkey Kong Country (USA) (Rev 2).zip", Some(Norm::Ntsc)),
            ("Excitebike (Japan, USA) (En).nes", Some(Norm::Ntsc)),
            ("Sonic (USA, Europe).md", None),
            ("Super Mario Bros. (World).nes", None),
            ("Game (E) [!].smc", Some(Norm::Pal)),
            ("Great Giana Sisters.crt", None),
        ] {
            assert_eq!(norm_of(name), norm, "{name}");
        }
    }
}
