//! What the screen shows while nobody sends a picture: who this is, how to reach it, how it is.
//!
//! It may stay for days, so it is mostly black and wanders: tubes burn in. Not darker than this: a tube swallows dark greys.

use crate::{card, display::Display, mailbox, picture::Picture, time};
use core::fmt::{self, Write};
use luneo_beam_proto::PORT;
use smoltcp::wire::Ipv4Address;

/// In the network too.
pub const NAME: &str = "luneo-beam";

/// 8x8 pixels per character from the space to the tilde, the left pixel in the lowest bit. Public domain:
/// github.com/dhepper/font8x8.
static FONT: &[u8; 95 * 8] = include_bytes!("font8x8.bin");

const COLUMNS: usize = 26;
const ROWS: usize = 13;
/// Lines from row to row.
const PITCH: usize = 11;
/// TV sets hide the edge of the picture: 1/16 of it stays empty.
const EDGE: usize = 16;

/// After a sender its last picture stays for this long: it may come back.
const PATIENCE_US: u64 = 5_000_000;
const REFRESH_US: u64 = 1_000_000;
/// One step of the way per this many seconds.
const STEP_S: u64 = 20;

const TITLE: u32 = 0x70_E0A0;
const LABEL: u32 = 0x98_9898;
const VALUE: u32 = 0xD8_D8D8;
/// Where the values begin.
const TAB: usize = 9;

pub struct Status {
    due: u64,
    last_sender: Option<Ipv4Address>,
    /// Build on the card, 0: none. Read once nobody sends, as that takes milliseconds.
    build: Option<u64>,
}

struct Text {
    cells: [[u8; COLUMNS]; ROWS],
    row: usize,
    column: usize,
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.bytes() {
            if c == b'\n' {
                (self.row, self.column) = (self.row + 1, 0);
            } else if let Some(cell) = self.cells.get_mut(self.row).and_then(|r| r.get_mut(self.column)) {
                *cell = c;
                self.column += 1;
            }
        }
        Ok(())
    }
}

impl Status {
    pub fn new() -> Self {
        Self { due: 0, last_sender: None, build: None }
    }

    /// Somebody sends.
    pub fn sender(&mut self, address: Ipv4Address) {
        self.last_sender = Some(address);
        self.due = time::micros() + PATIENCE_US;
        self.build = None;
    }

    /// Call after a vsync while nobody sends.
    pub fn poll(&mut self, display: &mut Display, picture: &mut Picture, mbit: Option<u32>, address: Option<Ipv4Address>) {
        let now = time::micros();
        if now < self.due {
            return;
        }
        let Some(page) = display.free_page() else { return };
        self.due = now + REFRESH_US;
        let build = *self.build.get_or_insert_with(|| card::build().unwrap_or(0));
        let mut text = Text { cells: [[b' '; COLUMNS]; ROWS], row: 0, column: 0 };
        // Never fails: what doesn't fit is cut off.
        let _ = self.write(&mut text, display, now / 1_000_000, build, mbit, address);
        draw(&text, display, page, now / 1_000_000 / STEP_S);
        picture.forget(page);
        display.present(page);
    }

    fn write(&self, t: &mut Text, display: &Display, up: u64, build: u64, mbit: Option<u32>, address: Option<Ipv4Address>) -> fmt::Result {
        writeln!(t, "luneo-beam {}", env!("CARGO_PKG_VERSION"))?;
        writeln!(t, "{}\n", match (mbit, address) {
            (None, _) => "No network cable",
            (_, None) => "Waiting for an address",
            _ => "Ready, waiting for luneo",
        })?;
        writeln!(t, "Name     {NAME}")?;
        match address {
            Some(a) => writeln!(t, "Address  {a}")?,
            None => writeln!(t, "Address  -")?,
        }
        writeln!(t, "Port     {PORT}")?;
        match mbit {
            Some(m) => writeln!(t, "Link     {m} Mbit/s")?,
            None => writeln!(t, "Link     down")?,
        }
        match display.mode().name() {
            Some(name) => writeln!(t, "Mode     {name}")?,
            None => writeln!(t, "Mode     {}x{}", display.mode().width(), display.mode().height())?,
        }
        match self.last_sender {
            Some(a) => writeln!(t, "Last     {a}")?,
            None => writeln!(t, "Last     nobody yet")?,
        }
        match build {
            0 => writeln!(t, "Build    not from card")?,
            b => {
                let (y, m, d) = date(b / 86_400);
                writeln!(t, "Build    {y}-{m:02}-{d:02} {:02}:{:02}", b / 3600 % 24, b / 60 % 60)?;
            }
        }
        writeln!(t, "Running  {}d {:02}:{:02}:{:02}", up / 86_400, up / 3600 % 24, up / 60 % 60, up % 60)?;
        match mailbox::property(mailbox::TEMPERATURE, [0, 0]) {
            Ok([_, t1000]) => writeln!(t, "Chip     {} C", t1000 / 1000),
            Err(_) => Ok(()),
        }
    }
}

fn draw(text: &Text, display: &mut Display, page: usize, step: u64) {
    let fb = &mut display.fb;
    // Console modes have wide pixels, 720x240 narrow ones: about the same size on every screen.
    let (sx, sy) = ((fb.width / 320).max(1), (fb.height / 240).max(1));
    let (width, height) = (COLUMNS * 8 * sx, ROWS * PITCH * sy);
    let (left, top) = (fb.width / EDGE, fb.height / EDGE);
    let x0 = left + bounce(step, (fb.width - width).saturating_sub(2 * left) / sx) * sx;
    let y0 = top + bounce(step, (fb.height - height).saturating_sub(2 * top) / sy) * sy;
    for y in 0..fb.height {
        let line = fb.line(page, y);
        line.fill(0);
        let Some(y) = y.checked_sub(y0).map(|y| y / sy).filter(|y| y / PITCH < ROWS && y % PITCH < 8) else { continue };
        for (column, c) in text.cells[y / PITCH].iter().enumerate() {
            let bits = c.checked_sub(b' ').and_then(|c| FONT.get(c as usize * 8 + y % PITCH)).copied().unwrap_or(0);
            let color = match y / PITCH {
                0 | 1 => TITLE,
                _ if column < TAB => LABEL,
                _ => VALUE,
            };
            for i in (0..8).filter(|i| bits >> i & 1 == 1) {
                let x = x0 + (column * 8 + i) * sx;
                line[x..x + sx].fill(color);
            }
        }
    }
    fb.show_lines(page, 0, fb.height);
}

/// To `room` and back, one per step.
fn bounce(step: u64, room: usize) -> usize {
    if room == 0 {
        return 0;
    }
    let at = (step % (2 * room as u64)) as usize;
    at.min(2 * room - at)
}

/// Year, month, day of a day since 1970 (Howard Hinnant's algorithm).
fn date(days: u64) -> (u64, u64, u64) {
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (d, m) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    (year + era * 400 + (m <= 2) as u64, m, d)
}
