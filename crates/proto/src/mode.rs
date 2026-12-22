//! The fixed display modes. Their numbers are part of the protocol.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Hdmi480p60 = 0,
    Hdmi576p50 = 1,
    Hdmi720p50 = 2,
    Hdmi720p60 = 3,
}

/// Signal timing as in CEA-861.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// CEA video identification code, 16:9.
    pub code: u8,
    pub clock_khz: u32,
    /// Pixels: visible, start of the sync, end of the sync, whole line.
    pub h: [u16; 4],
    /// Lines, as `h`.
    pub v: [u16; 4],
    pub hz: u16,
    pub positive_sync: bool,
}

impl Mode {
    pub const ALL: [Self; 4] = [Self::Hdmi480p60, Self::Hdmi576p50, Self::Hdmi720p50, Self::Hdmi720p60];

    pub fn from_number(number: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|&m| m as u8 == number)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Hdmi480p60 => "480p60",
            Self::Hdmi576p50 => "576p50",
            Self::Hdmi720p50 => "720p50",
            Self::Hdmi720p60 => "720p60",
        }
    }

    pub const fn timing(self) -> Timing {
        const V720: [u16; 4] = [720, 725, 730, 750];
        let (code, clock_khz, h, v, hz, positive_sync) = match self {
            // 27.027 MHz makes exactly 60 Hz, 27 MHz would be 59.94.
            Self::Hdmi480p60 => (3, 27_027, [720, 736, 798, 858], [480, 489, 495, 525], 60, false),
            Self::Hdmi576p50 => (18, 27_000, [720, 732, 796, 864], [576, 581, 586, 625], 50, false),
            Self::Hdmi720p50 => (19, 74_250, [1280, 1720, 1760, 1980], V720, 50, true),
            Self::Hdmi720p60 => (4, 74_250, [1280, 1390, 1430, 1650], V720, 60, true),
        };
        Timing { code, clock_khz, h, v, hz, positive_sync }
    }

    pub const fn width(self) -> usize {
        self.timing().h[0] as usize
    }

    pub const fn height(self) -> usize {
        self.timing().v[0] as usize
    }
}

impl Timing {
    /// Length of a frame.
    pub const fn period_ns(&self) -> u64 {
        self.h[3] as u64 * self.v[3] as u64 * 1_000_000 / self.clock_khz as u64
    }
}
