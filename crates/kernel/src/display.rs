//! Page flips and the vertical sync.
//!
//! The firmware sets the mode up, at the start from config.txt and later on request; then the pixel valve of the HDMI port tells the time, and the address of the picture
//! is changed directly in the display list of the compositor (HVS). It reads the address when the front porch begins,
//! right after the last visible line, so a page presented before that is on the screen in the next frame. QEMU has
//! neither: there a timer stands in, and the firmware flips.

use crate::fb::{COLUMNS, Framebuffer, PAGES};
use crate::{PERIPHERALS, mailbox, println, scart, time};
use core::ptr::{read_volatile, write_volatile};
use luneo_beam_proto::Mode;

const HVS: usize = PERIPHERALS + 0x40_0000;
const LISTS: usize = HVS + 0x20;
const CHANNELS: usize = HVS + 0x40;
const LIST_MEMORY: usize = HVS + 0x4000;
/// Of a plane without scaling in a display list.
const POINTER_WORD: usize = 5;
/// RAM as the GPU sees it, past its caches.
const BUS: u32 = 0xC000_0000;

/// Registers of a pixel valve: back porch and sync, front porch and visible part; pixels in pairs.
const HORIZONTAL: usize = 0x0C;
const VERTICAL: usize = 0x14;
const INTERRUPT_ENABLE: usize = 0x24;
const INTERRUPT_STATUS: usize = 0x28;
const FRONT_PORCH: u32 = 1 << 7;

/// How far the prediction may be off.
const SLACK_NS: u64 = 200_000;
/// After power on the firmware takes a while to put the picture into the display list.
const FIND_US: u64 = 3_000_000;
/// How long the new timing may take to appear in the pixel valve.
const SWITCH_US: u64 = 500_000;

fn read(address: usize) -> u32 {
    // SAFETY: only called with registers of the pixel valves and the HVS.
    unsafe { read_volatile(address as *const u32) }
}

fn write(address: usize, value: u32) {
    // SAFETY: as in read.
    unsafe { write_volatile(address as *mut u32, value) }
}

/// The picture stopped and the next one begins.
#[derive(Clone, Copy)]
pub struct Vsync {
    pub seq: u32,
    pub time_us: u64,
    pub period_ns: u32,
    /// The page the screen shows from now on.
    pub page: usize,
    /// Interlaced modes: the odd lines are next.
    pub lower_field: bool,
}

struct Hardware {
    pixel_valve: usize,
    /// Address of the word with the picture's address.
    pointer: usize,
}

pub struct Display {
    pub fb: Framebuffer,
    mode: Mode,
    hardware: Option<Hardware>,
    seq: u32,
    reported: u32,
    time_ns: u64,
    period_ns: u64,
    shown: usize,
    presented: usize,
    /// Per page: free again from this vsync on.
    free_from: [u32; PAGES],
}

impl Display {
    pub fn new(fb: Framebuffer, mode: Mode) -> Self {
        let mut display = Self {
            fb,
            mode,
            hardware: None,
            seq: 0,
            reported: 0,
            time_ns: 0,
            period_ns: 0,
            shown: 0,
            presented: 0,
            free_from: [0; PAGES],
        };
        display.attach(mode);
        display
    }

    /// Follows the signal that was just set up and shows page 0.
    fn attach(&mut self, mode: Mode) {
        let start = time::micros();
        self.mode = mode;
        self.hardware = valve(mode).and_then(|v| Hardware::find(&self.fb, v));
        println!(
            "vsync from {}, after {} ms",
            if self.hardware.is_some() { "the pixel valve" } else { "a timer" },
            (time::micros() - start) / 1000
        );
        // `find` waited for a vsync just now.
        self.time_ns = time::micros() * 1000;
        // Exact: the display's clock and the CPU's timer come from the same crystal.
        self.period_ns = mode.period_ns();
        (self.shown, self.presented) = (0, 0);
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// If the mode only differs in the place of the picture: moves it and goes on.
    pub fn move_picture(&mut self, mode: Mode) -> bool {
        let (Mode::Scart(old), Mode::Scart(new)) = (self.mode, mode) else { return false };
        if !old.same_raster(&new) {
            return false;
        }
        if self.hardware.is_some() {
            scart::place(&new);
        }
        self.mode = mode;
        true
    }

    /// Switches the mode, which takes about 0.2 s. All pages are new then, and the screen is black. False: the mode is
    /// still the old one.
    pub fn set_mode(&mut self, mode: Mode) -> bool {
        let scart = mode.is_scart() && scart::present();
        // With HDMI off the firmware doesn't answer calls for a framebuffer, so all SCART modes share one.
        if !(scart && self.mode.is_scart()) {
            self.fb.flush();
            if !mode.is_scart() && !set_timing(mode) {
                return false;
            }
            let size = if scart { Mode::SCART_576I50 } else { mode };
            self.fb = match Framebuffer::new(size.width() as u32, size.height() as u32) {
                Ok(fb) => fb,
                Err(e) => panic!("no framebuffer for {mode}: {e:?}"),
            };
        }
        assert!(self.fb.set_size(mode.width(), mode.height()));
        for y in 0..self.fb.height {
            self.fb.line(0, y).fill(0);
        }
        self.fb.show_lines(0, 0, self.fb.height);
        if let (Some((_, hdmi)), Mode::Scart(signal), true) = (port(), mode, scart) {
            if !self.mode.is_scart() {
                wait_for_firmware(&self.fb);
            }
            scart::start(&self.fb, hdmi, &signal);
        }
        self.attach(mode);
        // The count goes on, so that the sender sees no jump back.
        self.seq = self.seq.wrapping_add(1);
        self.reported = self.seq;
        self.free_from = [self.seq; PAGES];
        true
    }

    /// Call often: returns the latest vsync if it is a new one.
    pub fn vsync(&mut self) -> Option<Vsync> {
        self.tick();
        if self.seq == self.reported {
            return None;
        }
        self.reported = self.seq;
        Some(Vsync {
            seq: self.seq,
            time_us: self.time_ns / 1000,
            period_ns: self.period_ns as u32,
            page: self.shown,
            lower_field: self.hardware.is_some() && self.mode.timing().interlaced && scart::lower_field(),
        })
    }

    fn tick(&mut self) {
        let now = time::micros() * 1000;
        match &self.hardware {
            Some(h) => {
                if read(h.pixel_valve + INTERRUPT_STATUS) & FRONT_PORCH == 0 {
                    return;
                }
                write(h.pixel_valve + INTERRUPT_STATUS, FRONT_PORCH);
            }
            None if now < self.time_ns + self.period_ns => return,
            None => {}
        }
        // Several may have passed unseen. A call can only be late, never early, and the period is well known, so the
        // earlier of time and prediction is right. The extra microsecond makes up for the period's small error.
        let passed = ((now - self.time_ns + SLACK_NS) / self.period_ns).max(1);
        self.seq = self.seq.wrapping_add(passed as u32);
        self.time_ns = now.min(self.time_ns + passed * self.period_ns + 1000);
        self.shown = self.presented;
    }

    /// A page that is neither on the screen nor about to be.
    pub fn free_page(&self) -> Option<usize> {
        // QEMU takes an offset to the right for bytes: only the left pages there.
        let step = if self.hardware.is_some() { 1 } else { COLUMNS };
        (0..PAGES).step_by(step).find(|&p| p != self.presented && self.seq.wrapping_sub(self.free_from[p]) as i32 >= 0)
    }

    pub fn presented(&self) -> usize {
        self.presented
    }

    /// Shows the page from the next vsync on.
    pub fn present(&mut self, page: usize) {
        if page == self.presented {
            return;
        }
        self.tick();
        match &self.hardware {
            Some(h) => write(h.pointer, self.fb.page_address(page) as u32 | BUS),
            None => self.fb.pan(page),
        }
        // If a vsync came just now, the change may have missed it: count it for the old page, which then stays for one
        // more.
        self.tick();
        self.free_from[self.presented] = self.seq.wrapping_add(1);
        self.presented = page;
    }
}

/// Firmware id and pixel valve of the active HDMI port; `None` in QEMU.
pub fn port() -> Option<(u32, usize)> {
    match mailbox::property(mailbox::DISPLAY_ID, [0]) {
        Ok([2]) => Some((2, PERIPHERALS + 0x20_A000)),
        Ok([7]) => Some((7, PERIPHERALS + 0x21_6000)),
        _ => None,
    }
}

fn valve(mode: Mode) -> Option<usize> {
    if !mode.is_scart() {
        return port().map(|(_, valve)| valve);
    }
    scart::present().then_some(scart::PIXEL_VALVE)
}

/// The firmware may show a new framebuffer only after its answer. Taking over before that would put its display list
/// over ours.
fn wait_for_firmware(fb: &Framebuffer) {
    let want = fb.page_address(0) as u32 | BUS;
    let deadline = time::micros() + 200_000;
    while time::micros() < deadline {
        // Scaled to the HDMI mode, so the address is not where it is otherwise.
        let list = LIST_MEMORY + (read(LISTS) as usize & 0xFFF) * 4;
        if (POINTER_WORD..POINTER_WORD + 4).any(|i| read(list + i * 4) == want) {
            time::sleep(1000);
            return;
        }
    }
    println!("the firmware doesn't show the new framebuffer");
}

/// Changes the signal to an HDMI mode; the framebuffer has to follow. False: it didn't change.
pub fn set_timing(mode: Mode) -> bool {
    let Some((id, valve)) = port() else { return true };
    let dark = scart::stop();
    let t = mode.timing();
    let [h, v] = [t.h, t.v].map(|t| t.map(u32::from));
    let pair = |high: u32, low: u32, unit: u32| ((high / unit) << 16) | (low / unit);
    let porches = |t: [u32; 4], unit| [pair(t[3] - t[2], t[2] - t[1], unit), pair(t[1] - t[0], t[0], unit)];
    let ([h0, h1], [v0, v1]) = (porches(h, 2), porches(v, 1));
    let want = [(HORIZONTAL, h0), (HORIZONTAL + 4, h1), (VERTICAL, v0), (VERTICAL + 4, v1)];
    let done = || want.iter().all(|&(register, value)| read(valve + register) == value);
    if !dark && done() {
        return true;
    }
    const WIDE: u32 = 2 << 4;
    // What displays expect in these modes, and what the firmware does on its own.
    const LIMITED_RANGE: u32 = 1 << 8;
    let sync = if t.positive_sync { 0b11 } else { 0 };
    let request = [
        id | (t.code as u32) << 16,
        t.clock_khz,
        h[0] | h[1] << 16,
        h[2] | h[3] << 16,
        v[0] << 16,
        v[1] | v[2] << 16,
        v[3],
        (1_000_000_000 / mode.period_ns()) as u32,
        sync | WIDE | LIMITED_RANGE,
    ];
    // The firmware does it but never says so: only the pixel valve tells.
    let _ = mailbox::property(mailbox::SET_TIMING, request);
    let deadline = time::micros() + SWITCH_US;
    while !done() {
        if time::micros() > deadline {
            return false;
        }
    }
    true
}

impl Hardware {
    fn find(fb: &Framebuffer, pixel_valve: usize) -> Option<Self> {
        let want = fb.page_address(0) as u32 | BUS;
        let deadline = time::micros() + FIND_US;
        while time::micros() < deadline {
            if let Some(found) = Self::look(pixel_valve, want) {
                return Some(found);
            }
            time::sleep(1000);
        }
        // What the compositor shows instead.
        println!(
            "no vsync or not our picture: valve {pixel_valve:#x} control {:#x} {:#x}, status {:#x}, state {:#x}",
            read(pixel_valve), read(pixel_valve + 4), read(pixel_valve + INTERRUPT_STATUS), read(pixel_valve + 0x2C)
        );
        for c in 0..3 {
            let list = read(LISTS + c * 4) as usize & 0xFFF;
            let words: [u32; 9] = core::array::from_fn(|i| read(LIST_MEMORY + (list + i) * 4));
            println!("channel {c}: control {:#x}, list {list:#x} {words:x?}, not {want:#x}", read(CHANNELS + c * 16));
        }
        None
    }

    fn look(pixel_valve: usize, want: u32) -> Option<Self> {
        let find = || (0..3).filter(|c| read(CHANNELS + c * 16) >> 31 == 1).find_map(|c| {
            let list = read(LISTS + c * 4) as usize & 0xFFF;
            let pointer = LIST_MEMORY + (list + POINTER_WORD) * 4;
            (read(pointer) == want).then_some(pointer)
        });
        let pointer = find()?;
        // The status only shows enabled interrupts. None reach the CPU: they are masked there.
        write(pixel_valve + INTERRUPT_ENABLE, FRONT_PORCH);
        let found = Self { pixel_valve, pointer };
        // Still there after a vsync: not the list of the mode before.
        (found.wait() && find() == Some(pointer)).then_some(found)
    }

    /// Waits for the next vsync; false: none came.
    fn wait(&self) -> bool {
        write(self.pixel_valve + INTERRUPT_STATUS, FRONT_PORCH);
        let deadline = time::micros() + 100_000;
        while read(self.pixel_valve + INTERRUPT_STATUS) & FRONT_PORCH == 0 {
            if time::micros() > deadline {
                return false;
            }
        }
        true
    }
}
