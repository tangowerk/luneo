//! Received line blocks to the framebuffer. No buffering yet: lines show as soon as their block is complete.

use crate::fb::Framebuffer;
use luneo_beam_proto::{Assembler, Encoding, MAX_BLOCK, Packet, PixelFormat, lz4};

/// Blocks in flight at the same time.
const SLOTS: usize = 8;

pub struct Picture {
    assembler: Assembler<SLOTS, MAX_BLOCK>,
    decoded: [u8; MAX_BLOCK],
    frame: u32,
    lines: usize,
    stats: Stats,
}

#[derive(Clone, Copy, Default)]
pub struct Stats {
    pub packets: u32,
    pub bytes: u64,
    pub blocks: u32,
    /// Frames of which every line arrived.
    pub frames: u32,
    /// Packets or blocks that made no sense.
    pub bad: u32,
}

impl Picture {
    pub const fn new() -> Self {
        let stats = Stats { packets: 0, bytes: 0, blocks: 0, frames: 0, bad: 0 };
        Self { assembler: Assembler::new(), decoded: [0; MAX_BLOCK], frame: 0, lines: 0, stats }
    }

    /// Counts since the last call.
    pub fn take_stats(&mut self) -> Stats {
        core::mem::take(&mut self.stats)
    }

    /// Blocks given up since the start.
    pub fn dropped(&self) -> u64 {
        self.assembler.dropped
    }

    pub fn packet(&mut self, data: &[u8], fb: &mut Framebuffer) {
        self.stats.packets += 1;
        self.stats.bytes += data.len() as u64;
        let Ok(Packet::Lines(fragment)) = Packet::parse(data) else {
            self.stats.bad += 1;
            return;
        };
        let Some(block) = self.assembler.push(&fragment) else { return };
        let info = block.info;
        let (first, lines) = (info.first_line as usize, info.lines as usize);
        let line_bytes = fb.width * info.format.bytes();
        let size = lines * line_bytes;
        let pixels = match info.encoding {
            Encoding::Raw => Some(block.data),
            Encoding::Lz4 => match self.decoded.get_mut(..size).map(|out| (lz4::decode(block.data, out), &*out)) {
                Some((Ok(len), out)) if len == size => Some(out),
                _ => None,
            },
        };
        let Some(pixels) = pixels.filter(|p| p.len() == size && first + lines <= fb.height) else {
            self.stats.bad += 1;
            return;
        };
        for (i, source) in pixels.chunks_exact(line_bytes).enumerate() {
            draw(info.format, source, fb.line(first + i));
        }
        self.stats.blocks += 1;
        if self.frame != info.frame {
            self.frame = info.frame;
            self.lines = 0;
        }
        self.lines += lines;
        if self.lines == fb.height {
            self.stats.frames += 1;
        }
    }
}

fn draw(format: PixelFormat, source: &[u8], line: &mut [u32]) {
    match format {
        PixelFormat::Rgb888 => {
            for (to, p) in line.iter_mut().zip(source.as_chunks::<3>().0) {
                *to = u32::from_be_bytes([0, p[0], p[1], p[2]]);
            }
        }
        PixelFormat::Rgb565 => {
            for (to, p) in line.iter_mut().zip(source.as_chunks::<2>().0) {
                let p = u16::from_le_bytes(*p) as u32;
                let (r, g, b) = (p >> 11, p >> 5 & 63, p & 31);
                *to = (r << 3 | r >> 2) << 16 | (g << 2 | g >> 4) << 8 | b << 3 | b >> 2;
            }
        }
    }
}
