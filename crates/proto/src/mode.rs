//! The fixed display modes. Their numbers are part of the protocol.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Hdmi480p60 = 0,
    Hdmi576p50 = 1,
    Hdmi720p50 = 2,
    Hdmi720p60 = 3,
    /// From here on 15 kHz RGB over SCART.
    Scart240p60 = 4,
    Scart288p50 = 5,
    Scart480i60 = 6,
    Scart576i50 = 7,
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
    /// Fields if interlaced.
    pub hz: u16,
    pub positive_sync: bool,
    pub interlaced: bool,
}

impl Mode {
    pub const ALL: [Self; 8] = [
        Self::Hdmi480p60, Self::Hdmi576p50, Self::Hdmi720p50, Self::Hdmi720p60,
        Self::Scart240p60, Self::Scart288p50, Self::Scart480i60, Self::Scart576i50,
    ];

    pub fn from_number(number: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|&m| m as u8 == number)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.name() == name)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Hdmi480p60 => "480p60",
            Self::Hdmi576p50 => "576p50",
            Self::Hdmi720p50 => "720p50",
            Self::Hdmi720p60 => "720p60",
            Self::Scart240p60 => "240p60",
            Self::Scart288p50 => "288p50",
            Self::Scart480i60 => "480i60",
            Self::Scart576i50 => "576i50",
        }
    }

    pub const fn is_scart(self) -> bool {
        self as u8 >= Self::Scart240p60 as u8
    }

    pub const fn timing(self) -> Timing {
        const H60: [u16; 4] = [720, 739, 801, 858];
        const H50: [u16; 4] = [720, 732, 795, 864];
        const V60: [u16; 4] = [240, 244, 247, 262];
        const V50: [u16; 4] = [288, 290, 293, 312];
        const V720: [u16; 4] = [720, 725, 730, 750];
        let (code, clock_khz, h, v, hz, positive_sync) = match self {
            // 27.027 MHz makes exactly 60 Hz, 27 MHz would be 59.94.
            Self::Hdmi480p60 => (3, 27_027, [720, 736, 798, 858], [480, 489, 495, 525], 60, false),
            Self::Hdmi576p50 => (18, 27_000, [720, 732, 796, 864], [576, 581, 586, 625], 50, false),
            Self::Hdmi720p50 => (19, 74_250, [1280, 1720, 1760, 1980], V720, 50, true),
            Self::Hdmi720p60 => (4, 74_250, [1280, 1390, 1430, 1650], V720, 60, true),
            Self::Scart240p60 | Self::Scart480i60 => (0, 13_500, H60, V60, 60, false),
            Self::Scart288p50 | Self::Scart576i50 => (0, 13_500, H50, V50, 50, false),
        };
        let interlaced = matches!(self, Self::Scart480i60 | Self::Scart576i50);
        Timing { code, clock_khz, h, v, hz, positive_sync, interlaced }
    }

    pub const fn width(self) -> usize {
        self.timing().h[0] as usize
    }

    pub const fn height(self) -> usize {
        let t = self.timing();
        t.v[0] as usize * (1 + t.interlaced as usize)
    }
}

impl Timing {
    /// Length of a frame, interlaced of a field.
    pub const fn period_ns(&self) -> u64 {
        let half_lines = self.v[3] as u64 * 2 + self.interlaced as u64;
        self.h[3] as u64 * half_lines * 500_000 / self.clock_khz as u64
    }
}
