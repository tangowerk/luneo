//! Packet layouts. Every packet starts with magic "LB", version, type and the session id.

use crate::{Mode, Scart};

pub const MAGIC: [u8; 2] = *b"LB";
pub const VERSION: u8 = 0;
/// UDP port of the receiver; updates come to the same port over TCP.
pub const PORT: u16 = 24198;
/// Largest UDP payload on a 1500 byte MTU (IPv4).
pub const MAX_PACKET: usize = 1472;
pub const HEADER: usize = 8;
pub const LINES_HEADER: usize = HEADER + 20;
pub const VSYNC_LEN: usize = HEADER + 36 + MODE;
pub const SET_MODE_LEN: usize = HEADER + MODE;
/// A mode: number (4: SCART), then for SCART the divider, 1 if interlaced, a zero byte, and the timing.
const MODE: usize = 20;
/// Largest block a receiver takes, both encoded and decoded.
pub const MAX_BLOCK: usize = 64 * 1024;
/// Payload of every fragment of a block except the last, which holds the rest.
pub const FRAGMENT: usize = MAX_PACKET - LINES_HEADER;

const TYPE_LINES: u8 = 1;
const TYPE_VSYNC: u8 = 2;
const TYPE_SET_MODE: u8 = 3;
const TYPE_AUDIO: u8 = 4;

pub const AUDIO_HEADER: usize = HEADER + 8;
/// Samples in the largest audio packet.
pub const MAX_AUDIO: usize = (MAX_PACKET - AUDIO_HEADER) / 4;

const FLAG_AUDIO: u8 = 1;
const FLAG_LOWER_FIELD: u8 = 2;
const FLAG_ODD_FIELD: u8 = 1;
const FLAG_LAST_BLOCK: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Shorter than its layout, or the output buffer is too small.
    Size,
    Magic,
    Version(u8),
    Type(u8),
    /// A field holds a value the protocol doesn't allow.
    Field,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PixelFormat {
    /// Bytes R, G, B.
    Rgb888 = 0,
    /// Little endian u16, red in the high bits.
    Rgb565 = 1,
}

impl PixelFormat {
    pub const fn bytes(self) -> usize {
        match self {
            Self::Rgb888 => 3,
            Self::Rgb565 => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Encoding {
    Raw = 0,
    /// One LZ4 block without a frame header.
    Lz4 = 1,
}

/// What a block of lines is; the same in all its fragments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockInfo {
    pub session: u32,
    pub frame: u32,
    pub first_line: u16,
    pub lines: u16,
    pub format: PixelFormat,
    pub encoding: Encoding,
    /// Interlaced modes: the lines belong to the odd (second) field.
    pub odd_field: bool,
    /// The last block of its frame (or field).
    pub last_block: bool,
    /// Encoded size of the whole block.
    pub len: u32,
}

/// One fragment of a block, sender to receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lines<'a> {
    pub info: BlockInfo,
    /// Position of `data` in the encoded block, a multiple of [`FRAGMENT`].
    pub offset: u32,
    pub data: &'a [u8],
}

/// Receiver to sender at every vertical sync: the clock luneo renders on. The sync is the moment after the last visible
/// line, when the receiver picks the next frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vsync {
    pub session: u32,
    pub seq: u32,
    /// Receiver clock at the vsync.
    pub time_us: u64,
    /// Measured length of a frame.
    pub period_ns: u32,
    /// The frame now being scanned out.
    pub shown_frame: u32,
    /// Lines of that frame which had not arrived in time.
    pub missing_lines: u16,
    pub mode: Mode,
    /// Interlaced modes: the field that begins now has the odd lines, counted from 0.
    pub lower_field: bool,
    /// How long before this vsync that frame was ready, 0 if it was on the screen before already. The sender's reserve.
    pub ready_us: u32,
    /// While a stream plays.
    pub audio: Option<AudioReport>,
}

/// What comes out of the receiver at the vsync. The receiver plays in its own clock, the display's: the sender keeps
/// its lead over `position`, and never has to guess the rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioReport {
    pub position: u32,
    /// Samples that came too late or never, since the receiver's start; wraps.
    pub missing: u32,
}

/// Sender to receiver: 16 bit little endian stereo samples, left first, at SAMPLE_RATE. The sender may use another port
/// than for the picture; reports go to that of the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Audio<'a> {
    pub session: u32,
    /// Of the first sample in the stream; wraps.
    pub position: u32,
    /// How long the receiver waits before it plays the first packet of a stream, in samples: the reserve for a busy
    /// network, and the delay.
    pub lead: u16,
    pub data: &'a [u8],
}

/// Sender to receiver: switch the display to this mode. Repeat it until the vsync reports name the mode; there are none
/// while the receiver switches. If only the place of the picture differs, it moves without a break.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetMode {
    pub session: u32,
    pub mode: Mode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet<'a> {
    Lines(Lines<'a>),
    Vsync(Vsync),
    SetMode(SetMode),
    Audio(Audio<'a>),
}

impl<'a> Packet<'a> {
    pub fn parse(p: &'a [u8]) -> Result<Self, Error> {
        if p.len() < HEADER {
            return Err(Error::Size);
        }
        if p[..2] != MAGIC {
            return Err(Error::Magic);
        }
        if p[2] != VERSION {
            return Err(Error::Version(p[2]));
        }
        let session = u32_at(p, 4);
        match p[3] {
            TYPE_LINES => parse_lines(session, p).map(Packet::Lines),
            TYPE_VSYNC => {
                if p.len() < VSYNC_LEN {
                    return Err(Error::Size);
                }
                // The pacer divides by the period.
                if u32_at(p, 20) == 0 {
                    return Err(Error::Field);
                }
                Ok(Packet::Vsync(Vsync {
                    session,
                    seq: u32_at(p, 8),
                    time_us: u32_at(p, 12) as u64 | (u32_at(p, 16) as u64) << 32,
                    period_ns: u32_at(p, 20),
                    shown_frame: u32_at(p, 24),
                    missing_lines: u16_at(p, 28),
                    mode: mode_at(p, 44)?,
                    lower_field: p[30] & FLAG_LOWER_FIELD != 0,
                    ready_us: u32_at(p, 32),
                    audio: (p[30] & FLAG_AUDIO != 0)
                        .then(|| AudioReport { position: u32_at(p, 36), missing: u32_at(p, 40) }),
                }))
            }
            TYPE_SET_MODE => {
                if p.len() < SET_MODE_LEN {
                    return Err(Error::Size);
                }
                Ok(Packet::SetMode(SetMode { session, mode: mode_at(p, HEADER)? }))
            }
            TYPE_AUDIO => {
                let data = p.get(AUDIO_HEADER..).ok_or(Error::Size)?;
                if data.is_empty() || !data.len().is_multiple_of(4) || p.len() > MAX_PACKET {
                    return Err(Error::Size);
                }
                Ok(Packet::Audio(Audio { session, position: u32_at(p, 8), lead: u16_at(p, 12), data }))
            }
            t => Err(Error::Type(t)),
        }
    }
}

fn parse_lines(session: u32, p: &[u8]) -> Result<Lines<'_>, Error> {
    if p.len() < LINES_HEADER {
        return Err(Error::Size);
    }
    let format = match p[16] {
        0 => PixelFormat::Rgb888,
        1 => PixelFormat::Rgb565,
        _ => return Err(Error::Field),
    };
    let encoding = match p[17] {
        0 => Encoding::Raw,
        1 => Encoding::Lz4,
        _ => return Err(Error::Field),
    };
    let info = BlockInfo {
        session,
        frame: u32_at(p, 8),
        first_line: u16_at(p, 12),
        lines: u16_at(p, 14),
        format,
        encoding,
        odd_field: p[18] & FLAG_ODD_FIELD != 0,
        last_block: p[18] & FLAG_LAST_BLOCK != 0,
        len: u32_at(p, 20),
    };
    let offset = u32_at(p, 24);
    let data = &p[LINES_HEADER..];
    // Every fragment has exactly one valid size, so the receiver can track them by index.
    if info.lines == 0 || offset >= info.len || !(offset as usize).is_multiple_of(FRAGMENT) {
        return Err(Error::Field);
    }
    if data.len() != ((info.len - offset) as usize).min(FRAGMENT) {
        return Err(Error::Size);
    }
    Ok(Lines { info, offset, data })
}

impl Lines<'_> {
    /// Writes the packet to `out` and returns its length.
    pub fn write(&self, out: &mut [u8]) -> Result<usize, Error> {
        let len = LINES_HEADER + self.data.len();
        let out = out.get_mut(..len).ok_or(Error::Size)?;
        let i = &self.info;
        header(out, TYPE_LINES, i.session);
        put(out, 8, &i.frame.to_le_bytes());
        put(out, 12, &i.first_line.to_le_bytes());
        put(out, 14, &i.lines.to_le_bytes());
        out[16] = i.format as u8;
        out[17] = i.encoding as u8;
        out[18] = if i.odd_field { FLAG_ODD_FIELD } else { 0 } | if i.last_block { FLAG_LAST_BLOCK } else { 0 };
        out[19] = 0;
        put(out, 20, &i.len.to_le_bytes());
        put(out, 24, &self.offset.to_le_bytes());
        put(out, LINES_HEADER, self.data);
        Ok(len)
    }
}

impl Vsync {
    pub fn write(&self, out: &mut [u8]) -> Result<usize, Error> {
        let out = out.get_mut(..VSYNC_LEN).ok_or(Error::Size)?;
        header(out, TYPE_VSYNC, self.session);
        put(out, 8, &self.seq.to_le_bytes());
        put(out, 12, &self.time_us.to_le_bytes());
        put(out, 20, &self.period_ns.to_le_bytes());
        put(out, 24, &self.shown_frame.to_le_bytes());
        put(out, 28, &self.missing_lines.to_le_bytes());
        let audio = if self.audio.is_some() { FLAG_AUDIO } else { 0 };
        put(out, 30, &[audio | if self.lower_field { FLAG_LOWER_FIELD } else { 0 }, 0]);
        put(out, 32, &self.ready_us.to_le_bytes());
        let audio = self.audio.unwrap_or(AudioReport { position: 0, missing: 0 });
        put(out, 36, &audio.position.to_le_bytes());
        put(out, 40, &audio.missing.to_le_bytes());
        put_mode(out, 44, self.mode);
        Ok(VSYNC_LEN)
    }
}

impl Audio<'_> {
    pub fn write(&self, out: &mut [u8]) -> Result<usize, Error> {
        let len = AUDIO_HEADER + self.data.len();
        let out = out.get_mut(..len).ok_or(Error::Size)?;
        header(out, TYPE_AUDIO, self.session);
        put(out, 8, &self.position.to_le_bytes());
        put(out, 12, &self.lead.to_le_bytes());
        put(out, 14, &[0, 0]);
        put(out, AUDIO_HEADER, self.data);
        Ok(len)
    }
}

impl SetMode {
    pub fn write(&self, out: &mut [u8]) -> Result<usize, Error> {
        let out = out.get_mut(..SET_MODE_LEN).ok_or(Error::Size)?;
        header(out, TYPE_SET_MODE, self.session);
        put_mode(out, HEADER, self.mode);
        Ok(SET_MODE_LEN)
    }
}

/// Cuts an encoded block into its fragments. `info.len` is taken from `encoded`.
pub fn fragments(info: BlockInfo, encoded: &[u8]) -> impl Iterator<Item = Lines<'_>> {
    let info = BlockInfo { len: encoded.len() as u32, ..info };
    encoded.chunks(FRAGMENT).enumerate().map(move |(i, data)| Lines { info, offset: (i * FRAGMENT) as u32, data })
}

fn header(out: &mut [u8], kind: u8, session: u32) {
    put(out, 0, &MAGIC);
    out[2] = VERSION;
    out[3] = kind;
    put(out, 4, &session.to_le_bytes());
}

fn put(out: &mut [u8], at: usize, bytes: &[u8]) {
    out[at..at + bytes.len()].copy_from_slice(bytes);
}

fn put_mode(out: &mut [u8], at: usize, mode: Mode) {
    let out = &mut out[at..at + MODE];
    out.fill(0);
    out[0] = match mode {
        Mode::Hdmi480p60 => 0,
        Mode::Hdmi576p50 => 1,
        Mode::Hdmi720p50 => 2,
        Mode::Hdmi720p60 => 3,
        Mode::Scart(s) => {
            (out[1], out[2]) = (s.divider, s.interlaced as u8);
            for (to, n) in out[4..].as_chunks_mut::<2>().0.iter_mut().zip(s.h.into_iter().chain(s.v)) {
                *to = n.to_le_bytes();
            }
            4
        }
    };
}

/// Refuses timings that could harm a TV set.
fn mode_at(p: &[u8], at: usize) -> Result<Mode, Error> {
    match p[at] {
        0 => Ok(Mode::Hdmi480p60),
        1 => Ok(Mode::Hdmi576p50),
        2 => Ok(Mode::Hdmi720p50),
        3 => Ok(Mode::Hdmi720p60),
        4 if p[at + 2] < 2 => {
            let four = |first: usize| core::array::from_fn(|i| u16_at(p, at + first + i * 2));
            let s = Scart { divider: p[at + 1], interlaced: p[at + 2] == 1, h: four(4), v: four(12) };
            if s.is_safe() { Ok(Mode::Scart(s)) } else { Err(Error::Field) }
        }
        _ => Err(Error::Field),
    }
}

fn u16_at(p: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([p[at], p[at + 1]])
}

fn u32_at(p: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([p[at], p[at + 1], p[at + 2], p[at + 3]])
}
