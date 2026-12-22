//! What the screen shows and the jack plays while nobody sends: who this is, how to reach it, how it is, as a small demo
//! (crates/intro).

use crate::{audio::Audio, card, display::Display, mailbox, picture::Picture, time};
use core::fmt::{self, Write};
use luneo_beam_intro::{Info, Panel, Scene};
use luneo_beam_proto::{PORT, dither};
use smoltcp::wire::Ipv4Address;

/// In the network too.
pub const NAME: &str = "luneo-beam";

/// After a sender its last picture stays for this long: it may come back.
const PATIENCE_US: u64 = 5_000_000;
const REFRESH_US: u64 = 1_000_000;
/// Drawn per turn of the main loop, so that sound and network never wait for a whole picture.
const LINES: usize = 32;

pub struct Status {
    /// Not before this time.
    from: u64,
    refresh: u64,
    info: Info,
    /// The page being drawn: page, next line, frame.
    drawing: Option<(usize, usize, u32)>,
    /// Drawn since `take_frames`.
    frames: u32,
    last_sender: Option<Ipv4Address>,
    /// Build on the card, 0: none. Read once, as that takes milliseconds.
    build: Option<u64>,
}

impl Status {
    pub fn new() -> Self {
        Self { from: 0, refresh: 0, info: Info { state: "", panel: Panel::new() }, drawing: None, frames: 0, last_sender: None, build: None }
    }

    /// Drawn since the last call.
    pub fn take_frames(&mut self) -> u32 {
        core::mem::take(&mut self.frames)
    }

    /// Somebody sends.
    pub fn sender(&mut self, address: Ipv4Address, audio: &mut Audio) {
        self.last_sender = Some(address);
        self.from = time::micros() + PATIENCE_US;
        (self.refresh, self.drawing) = (0, None);
        audio.music(false);
    }

    /// Call after a vsync while nobody sends: begins the next frame.
    pub fn vsync(&mut self, seq: u32, display: &Display, audio: &mut Audio, mbit: Option<u32>, address: Option<Ipv4Address>) {
        let now = time::micros();
        if now < self.from || self.drawing.is_some() {
            return;
        }
        if now >= self.refresh {
            self.refresh = now + REFRESH_US;
            let build = *self.build.get_or_insert_with(|| card::build().unwrap_or(0));
            self.info.state = match (mbit, address) {
                (None, _) => "NO NETWORK CABLE",
                (_, None) => "WAITING FOR AN ADDRESS",
                _ => "READY - WAITING FOR LUNEO",
            };
            self.info.panel = Panel::new();
            // Never fails: what doesn't fit is cut off.
            let _ = write(&mut self.info.panel, self.last_sender, display, now / 1_000_000, build, mbit, address);
            audio.music(true);
        }
        self.drawing = display.free_page().map(|page| (page, 0, seq));
    }

    /// Call in every turn of the main loop: draws the next lines.
    pub fn poll(&mut self, display: &mut Display, picture: &mut Picture, audio: &Audio) {
        let Some((page, first, frame)) = self.drawing else { return };
        let (width, height, mode) = (display.fb.width, display.fb.height, display.mode());
        let lines = LINES.min(height - first);
        let scene = Scene::new(&self.info, (width, height), frame, audio.levels());
        for y in first..first + lines {
            let line = display.fb.line(page, y);
            scene.draw(y, core::iter::once(&mut *line));
            // The SCART output only has the upper 6 bits per colour.
            if mode.is_scart() {
                dither(line, y, mode.timing().interlaced);
            }
        }
        display.fb.show_lines(page, first, lines);
        self.drawing = Some((page, first + lines, frame));
        if first + lines == height {
            self.drawing = None;
            self.frames += 1;
            picture.forget(page);
            display.present(page);
        }
    }
}

fn write(
    t: &mut Panel, last_sender: Option<Ipv4Address>, display: &Display, up: u64, build: u64, mbit: Option<u32>, address: Option<Ipv4Address>,
) -> fmt::Result {
    writeln!(t, "Name     {NAME}")?;
    writeln!(t, "Version  {}", env!("CARGO_PKG_VERSION"))?;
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
    match last_sender {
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
    write!(t, "Running  {}d {:02}:{:02}:{:02}", up / 86_400, up / 3600 % 24, up / 60 % 60, up % 60)?;
    match mailbox::property(mailbox::TEMPERATURE, [0, 0]) {
        Ok([_, t1000]) => write!(t, " {} C", t1000 / 1000),
        Err(_) => Ok(()),
    }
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
