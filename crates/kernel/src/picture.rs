//! Received line blocks to pages of the framebuffer, complete frames to the screen.

use crate::audio::Audio;
use crate::display::Display;
use crate::fb::PAGES;
use crate::{global::Global, println, time};
use luneo_beam_proto::{Assembler, BlockInfo, Encoding, Error, MAX_BLOCK, Mode, Packet, PixelFormat, dither, lz4};

/// Blocks in flight at the same time.
const SLOTS: usize = 8;

// Large, and all zero so that they take no space in the kernel file.
static ASSEMBLER: Global<Assembler<SLOTS, MAX_BLOCK>> = Global::new(Assembler::new());
static DECODED: Global<[u8; MAX_BLOCK]> = Global::new([0; MAX_BLOCK]);

pub struct Picture {
    assembler: &'static mut Assembler<SLOTS, MAX_BLOCK>,
    decoded: &'static mut [u8; MAX_BLOCK],
    current: Option<Frame>,
    /// What the pages hold.
    pages: [Page; PAGES],
    stats: Stats,
}

/// The newest frame, being received or done.
struct Frame {
    session: u32,
    number: u32,
    /// None: presented already, or no page was free.
    page: Option<usize>,
    missing: usize,
    seen: [u64; MAX_LINES / 64],
}

#[derive(Clone, Copy)]
pub struct Page {
    pub frame: u32,
    pub missing: u16,
    /// 0: never.
    pub ready_us: u64,
}

const EMPTY: Page = Page { frame: 0, missing: 0, ready_us: 0 };

const MAX_LINES: usize = 1088;

#[derive(Clone, Copy, Default)]
pub struct Stats {
    pub packets: u32,
    pub bytes: u64,
    pub blocks: u32,
    /// Frames of which every line arrived.
    pub frames: u32,
    /// Frames presented with lines missing.
    pub torn: u32,
    /// Frames for which no page was free: the sender is faster than the display.
    pub skipped: u32,
    /// Packets of a second sender.
    pub foreign: u32,
    /// Packets or blocks that made no sense.
    pub bad: u32,
}

impl Picture {
    /// # Safety
    /// Once.
    pub unsafe fn new() -> Self {
        // SAFETY: the caller calls once.
        let (assembler, decoded) = unsafe { (ASSEMBLER.get(), DECODED.get()) };
        Self { assembler, decoded, current: None, pages: [EMPTY; PAGES], stats: Stats::default() }
    }

    /// Counts since the last call.
    pub fn take_stats(&mut self) -> Stats {
        core::mem::take(&mut self.stats)
    }

    pub fn count(&mut self, bytes: usize) {
        self.stats.packets += 1;
        self.stats.bytes += bytes as u64;
    }

    /// Blocks given up since the start.
    pub fn dropped(&self) -> u64 {
        self.assembler.dropped
    }

    /// Something else was drawn on the page.
    pub fn forget(&mut self, page: usize) {
        self.pages[page] = EMPTY;
    }

    pub fn page(&self, page: usize) -> Page {
        self.pages[page]
    }

    fn set_mode(&mut self, mode: Mode, display: &mut Display, audio: &mut Audio) {
        if mode == display.mode() {
            return;
        }
        if display.move_picture(mode) {
            return;
        }
        audio.silence();
        let start = time::micros();
        let done = display.set_mode(mode);
        println!("mode {mode}{} after {} ms", if done { "" } else { " failed" }, (time::micros() - start) / 1000);
        if done {
            self.current = None;
            self.pages = [EMPTY; PAGES];
        }
    }

    /// Returns the sender's session if the packet was used. With `only`, other sessions are ignored.
    pub fn packet(&mut self, packet: Result<Packet, Error>, only: Option<u32>, display: &mut Display, audio: &mut Audio) -> Option<u32> {
        let fragment = match packet {
            Ok(Packet::Lines(fragment)) => fragment,
            Ok(Packet::SetMode(m)) if only.is_none_or(|s| s == m.session) => {
                self.set_mode(m.mode, display, audio);
                return Some(m.session);
            }
            Ok(Packet::Audio(a)) if only.is_none_or(|s| s == a.session) => {
                audio.push(&a);
                return Some(a.session);
            }
            Ok(Packet::SetMode(_) | Packet::Audio(_)) => {
                self.stats.foreign += 1;
                return None;
            }
            _ => {
                self.stats.bad += 1;
                return None;
            }
        };
        if only.is_some_and(|s| s != fragment.info.session) {
            self.stats.foreign += 1;
            return None;
        }
        let session = Some(fragment.info.session);
        let Some(block) = self.assembler.push(&fragment) else { return session };
        let info = block.info;
        let (width, height) = (display.fb.width, display.fb.height);
        let (first, lines) = (info.first_line as usize, info.lines as usize);
        let line_bytes = width * info.format.bytes();
        let size = lines * line_bytes;
        let pixels = match info.encoding {
            Encoding::Raw => Some(block.data),
            Encoding::Lz4 => match self.decoded.get_mut(..size).map(|out| (lz4::decode(block.data, out), &*out)) {
                Some((Ok(len), out)) if len == size => Some(out),
                _ => None,
            },
        };
        let Some(pixels) = pixels.filter(|p| p.len() == size && first + lines <= height) else {
            self.stats.bad += 1;
            return None;
        };
        self.stats.blocks += 1;
        if starts_frame(&self.current, &info) {
            finish(&mut self.current, &mut self.pages, &mut self.stats, display);
            let page = display.free_page();
            self.stats.skipped += page.is_none() as u32;
            self.current =
                Some(Frame { session: info.session, number: info.frame, page, missing: height, seen: [0; MAX_LINES / 64] });
        }
        let Some(frame) = self.current.as_mut().filter(|f| f.number == info.frame) else { return session };
        let Some(page) = frame.page else { return session };
        // The SCART output only has the upper 6 bits per colour.
        let mode = display.mode();
        let six_bits = mode.is_scart().then(|| mode.timing().interlaced);
        for (i, source) in pixels.chunks_exact(line_bytes).enumerate() {
            let y = first + i;
            let line = display.fb.line(page, y);
            draw(info.format, source, line);
            if let Some(interlaced) = six_bits {
                dither(line, y, interlaced);
            }
            let (word, bit) = (y / 64, 1 << (y % 64));
            if frame.seen[word] & bit == 0 {
                frame.seen[word] |= bit;
                frame.missing -= 1;
            }
        }
        display.fb.show_lines(page, first, lines);
        if frame.missing == 0 {
            finish(&mut self.current, &mut self.pages, &mut self.stats, display);
        }
        session
    }
}

fn starts_frame(current: &Option<Frame>, info: &BlockInfo) -> bool {
    match current {
        Some(f) => f.session != info.session || (info.frame.wrapping_sub(f.number) as i32) > 0,
        None => true,
    }
}

/// Presents the current frame if that hasn't happened; missing lines come from the frame before.
fn finish(current: &mut Option<Frame>, pages: &mut [Page; PAGES], stats: &mut Stats, display: &mut Display) {
    let Some(frame) = current else { return };
    let Some(page) = frame.page.take() else { return };
    if frame.missing == 0 {
        stats.frames += 1;
    } else {
        stats.torn += 1;
        for y in (0..display.fb.height).filter(|y| frame.seen[y / 64] >> (y % 64) & 1 == 0) {
            display.fb.copy_line(display.presented(), page, y);
            display.fb.show_lines(page, y, 1);
        }
    }
    pages[page] = Page { frame: frame.number, missing: frame.missing as u16, ready_us: time::micros() };
    display.present(page);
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
