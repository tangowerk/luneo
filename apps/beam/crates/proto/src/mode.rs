//! Display modes: a few fixed ones over HDMI, and over SCART any timing that a 15 kHz TV set can take.

use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Hdmi480p60,
    Hdmi576p50,
    Hdmi720p50,
    Hdmi720p60,
    /// 15 kHz RGB.
    Scart(Scart),
}

/// A signal for TV sets. Games look right when it has exactly the pixels of the console: a TV has no pixels of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scart {
    /// Pixels per second: 54 MHz divided by this.
    pub divider: u8,
    /// Two fields make a picture of twice the lines.
    pub interlaced: bool,
    /// As in `Timing`.
    pub h: [u16; 4],
    pub v: [u16; 4],
}

/// Signal timing as in CEA-861, for SCART as in BT.601.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// CEA video identification code, 16:9; 0 for SCART.
    pub code: u8,
    pub clock_khz: u32,
    /// Pixels: visible, start of the sync, end of the sync, whole line.
    pub h: [u16; 4],
    /// Lines, as `h`; interlaced those of a field, to which half a line comes.
    pub v: [u16; 4],
    pub positive_sync: bool,
    pub interlaced: bool,
}

const V60: [u16; 4] = [240, 244, 247, 262];
const V50: [u16; 4] = [288, 290, 293, 312];

const fn scart(divider: u8, h: [u16; 4], v: [u16; 4], interlaced: bool) -> Mode {
    Mode::Scart(Scart { divider, interlaced, h, v })
}

impl Mode {
    /// Modes with a name. The order is part of the update format.
    pub const PRESETS: [(&str, Self); 13] = [
        ("480p60", Self::Hdmi480p60),
        ("576p50", Self::Hdmi576p50),
        ("720p50", Self::Hdmi720p50),
        ("720p60", Self::Hdmi720p60),
        ("240p60", scart(4, [720, 739, 801, 858], V60, false)),
        ("288p50", scart(4, [720, 732, 795, 864], V50, false)),
        ("480i60", scart(4, [720, 739, 801, 858], V60, true)),
        ("576i50", scart(4, [720, 732, 795, 864], V50, true)),
        // NES, SNES, Master System and PC Engine: 60.09 Hz (the SNES has 60.10), 50.02 Hz.
        ("240p60-256", scart(10, [256, 279, 304, 343], V60, false)),
        ("288p50-256", scart(10, [256, 277, 302, 346], V50, false)),
        // Mega Drive, PlayStation: 59.92 Hz (as the Mega Drive), 50.08 Hz.
        ("240p60-320", scart(8, [320, 350, 382, 430], V60, false)),
        ("288p50-320", scart(8, [320, 346, 378, 432], V50, false)),
        // Capcom's arcade boards: 60.09 Hz.
        ("240p60-384", scart(7, [384, 408, 444, 490], V60, false)),
    ];

    /// The one with the largest picture over SCART.
    pub const SCART_576I50: Self = Self::PRESETS[7].1;

    /// One of the presets, or `WIDTHxLINES@HZ`: a signal over SCART for a game's own size and rate ("384x256@55").
    pub fn from_name(name: &str) -> Option<Self> {
        Self::PRESETS.into_iter().find(|(n, _)| *n == name).map(|(_, mode)| mode).or_else(|| {
            let (size, hz) = name.split_once('@')?;
            let (w, h) = size.split_once('x')?;
            let hz: f64 = hz.parse().ok()?;
            Scart::fitting(w.parse().ok()?, h.parse().ok()?, (hz * 1000.0 + 0.5) as u32).map(Self::Scart)
        })
    }

    pub fn name(self) -> Option<&'static str> {
        Self::PRESETS.into_iter().find(|(_, mode)| *mode == self).map(|(name, _)| name)
    }

    pub const fn is_scart(self) -> bool {
        matches!(self, Self::Scart(_))
    }

    pub const fn timing(self) -> Timing {
        const V720: [u16; 4] = [720, 725, 730, 750];
        let (code, clock_khz, h, v, positive_sync) = match self {
            // 27.027 MHz makes exactly 60 Hz, 27 MHz would be 59.94.
            Self::Hdmi480p60 => (3, 27_027, [720, 736, 798, 858], [480, 489, 495, 525], false),
            Self::Hdmi576p50 => (18, 27_000, [720, 732, 796, 864], [576, 581, 586, 625], false),
            Self::Hdmi720p50 => (19, 74_250, [1280, 1720, 1760, 1980], V720, true),
            Self::Hdmi720p60 => (4, 74_250, [1280, 1390, 1430, 1650], V720, true),
            Self::Scart(s) => (0, Scart::CRYSTAL_HZ / 1000 / s.divider as u32, s.h, s.v, false),
        };
        Timing { code, clock_khz, h, v, positive_sync, interlaced: matches!(self, Self::Scart(Scart { interlaced: true, .. })) }
    }

    /// Length of a frame, interlaced of a field.
    pub const fn period_ns(self) -> u64 {
        match self {
            Self::Scart(s) => {
                let half_lines = s.v[3] as u64 * 2 + s.interlaced as u64;
                s.h[3] as u64 * half_lines * s.divider as u64 * 500_000 / (Scart::CRYSTAL_HZ as u64 / 1000)
            }
            _ => {
                let t = self.timing();
                t.h[3] as u64 * t.v[3] as u64 * 1_000_000 / t.clock_khz as u64
            }
        }
    }

    pub const fn width(self) -> usize {
        self.timing().h[0] as usize
    }

    pub const fn height(self) -> usize {
        let t = self.timing();
        t.v[0] as usize * (1 + t.interlaced as usize)
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.name() {
            Some(name) => f.write_str(name),
            None => {
                let (mhz, letter) = (1_000_000_000_000 / self.period_ns(), if self.timing().interlaced { 'i' } else { 'p' });
                write!(f, "{}x{}{letter} at {}.{:03} Hz", self.width(), self.height(), mhz / 1000, mhz % 1000)
            }
        }
    }
}

impl Scart {
    pub const CRYSTAL_HZ: u32 = 54_000_000;
    pub const MAX_WIDTH: u16 = 720;

    /// Whether a TV set for 50 and 60 Hz can take it. Others could harm it: the receiver refuses them.
    pub fn is_safe(&self) -> bool {
        let ([h0, h1, h2, h3], [v0, v1, v2, v3]) = (self.h, self.v);
        if self.divider < 4 || !(160..=Self::MAX_WIDTH).contains(&h0) || h0 % 2 != 0 || !(128..=288).contains(&v0) {
            return false;
        }
        if !(h0 < h1 && h1 < h2 && h2 < h3 && v0 < v1 && v1 < v2 && v2 < v3) {
            return false;
        }
        let ns = |pixels: u16| pixels as u64 * self.divider as u64 * 1_000_000 / (Self::CRYSTAL_HZ as u64 / 1000);
        let field_ns = Mode::Scart(*self).period_ns();
        // Line 15.0 to 16.5 kHz, field 47 to 63 Hz.
        (60_600..=66_700).contains(&ns(h3))
            && (15_870_000..=21_280_000).contains(&field_ns)
            // Sync 4.7 us, blanking 10.7 to 12 us in the standards.
            && (4_000..=5_500).contains(&ns(h2 - h1))
            && ns(h3 - h0) >= 9_000
            && ns(h3 - h2) >= 2_000
            && (2..=6).contains(&(v2 - v1))
            && v3 - v0 >= 14
            && v3 - v2 >= 6
    }

    /// The signal for a picture of this size and rate (in mHz), as near to the rate as whole lines and pixels allow. More
    /// than 288 lines are interlaced. `None`: no TV set can show it.
    pub fn fitting(width: u16, lines: u16, mhz: u32) -> Option<Self> {
        const LINE_NS: u64 = 63_600;
        // Most of a line of 52 us, so that little hides behind the edges.
        const SEEN_NS: u64 = 49_000;
        let interlaced = lines > 288;
        if width % 2 != 0 || !(160..=Self::MAX_WIDTH).contains(&width) || lines > 576 || (interlaced && lines % 2 != 0) || !(47_000..=63_000).contains(&mhz) {
            return None;
        }
        let v0 = if interlaced { lines / 2 } else { lines };
        let field = 1_000_000_000_000 / mhz as u64;
        let ns = |pixels: u16, divider: u8| pixels as u64 * divider as u64 * 1_000_000 / (Self::CRYSTAL_HZ as u64 / 1000);
        let (mut best, mut least) = (None, u64::MAX);
        for divider in 4..=20u8 {
            for v3 in 240..=360u16 {
                let half_lines = v3 as u64 * 2 + interlaced as u64;
                let h3 = (field * 2 * (Self::CRYSTAL_HZ as u64 / 1000) / half_lines / divider as u64 + 500_000) / 1_000_000;
                if h3 <= width as u64 || h3 > 4_000 || v3 <= v0 {
                    continue;
                }
                let h3 = h3 as u16;
                let (free, sync) = (h3 - width, (4_700 * Self::CRYSTAL_HZ as u64 / 1_000_000_000 / divider as u64) as u16);
                let (h1, below) = (width + free.saturating_sub(sync) * 3 / 8, v3 - v0);
                let v1 = v0 + (below * 2 / 11).max(2);
                let s = Self { divider, interlaced, h: [width, h1, h1 + sync, h3], v: [v0, v1, v1 + 3, v3] };
                if !s.is_safe() {
                    continue;
                }
                // The width of the picture counts most, then the line's length, then the rate (all below 0.1 %).
                let off = ns(width, divider).abs_diff(SEEN_NS) * 4 + ns(h3, divider).abs_diff(LINE_NS) + Mode::Scart(s).period_ns().abs_diff(field) / 8;
                if off < least {
                    (best, least) = (Some(s), off);
                }
            }
        }
        best
    }

    /// Moves the picture to the right and down; every TV set needs that a bit differently. `x` counts in 1/720 of the
    /// standard's width whatever the mode, `y` in lines of a field. `None`: no room.
    pub fn shifted(&self, x: i16, y: i16) -> Option<Self> {
        let x = (x as i32 * 4 / self.divider as i32) as i16;
        let mut s = *self;
        for i in 1..=2 {
            s.h[i] = s.h[i].checked_add_signed(x.checked_neg()?)?;
            s.v[i] = s.v[i].checked_add_signed(y.checked_neg()?)?;
        }
        s.is_safe().then_some(s)
    }

    /// Whether only the place of the picture differs: that can change while it is shown.
    pub fn same_raster(&self, other: &Self) -> bool {
        let raster = |s: &Self| (s.divider, s.interlaced, s.h[0], s.h[3], s.v[0], s.v[3]);
        raster(self) == raster(other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_for_a_games_own_size_and_rate() {
        // Boards by Capcom, Namco, Sega, Irem, Midway, Neo Geo, Cave, Williams; the last ones interlaced.
        for (w, h, hz) in [
            (384, 240, 59.63), (288, 240, 60.0), (320, 240, 60.0), (384, 256, 55.0), (400, 254, 54.71), (304, 240, 59.18), (320, 240, 57.55), (292, 240, 60.0), (256, 256, 60.0),
            (448, 240, 59.18), (240, 240, 60.0), (336, 240, 59.19), (720, 240, 60.0), (496, 240, 60.0), (512, 480, 60.0), (640, 480, 60.0), (720, 480, 57.55),
        ] {
            let name = std::format!("{w}x{h}@{hz}");
            let m = Mode::from_name(&name).unwrap_or_else(|| panic!("{name}"));
            let Mode::Scart(s) = m else { panic!() };
            assert_eq!((m.width(), m.height(), s.interlaced), (w, h, h > 288), "{name}");
            assert!(s.is_safe(), "{name}");
            let real = 1e9 / m.period_ns() as f64;
            assert!((real / hz - 1.0).abs() < 0.002, "{name}: {real}");
            let seen = w as f64 * s.divider as f64 / 54.0;
            assert!((44.0..54.0).contains(&seen), "{name}: {seen} us");
            assert!(s.shifted(6, 1).is_some() && s.shifted(-6, -1).is_some(), "{name}: no room to move {s:?}");
        }
        for bad in ["384x240", "384x240@70", "383x240@60", "800x600@60", "0x0@0", "384x240@nan", "384x240@-60", "x@", "99999999x1@60", "320x288@60"] {
            assert!(Mode::from_name(bad).is_none(), "{bad}");
        }
        assert_eq!(Mode::from_name("240p60-384").and_then(Mode::name), Some("240p60-384"));
    }
}
