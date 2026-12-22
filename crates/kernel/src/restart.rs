//! Restarts, the watchdog, and how this start came about.

use crate::{PERIPHERALS, mailbox, time};
use core::ptr::{read_volatile, write_volatile};

const PM: usize = PERIPHERALS + 0x10_0000;
const RSTC: usize = PM + 0x1C;
const RSTS: usize = PM + 0x20;
const WDOG: usize = PM + 0x24;
const PASSWORD: u32 = 0x5A00_0000;
/// Which partition to boot from; 0 is the default.
const PARTITION: u32 = 0x555;
const FULL_RESET: u32 = 0x20;
const RESET_MASK: u32 = 0x30;
/// 16 us each, about 16 s in all: the most there is.
const LONGEST: u32 = 0xF_FFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Loaded into RAM by the kernel before.
    Ram,
    Card,
    /// From the card, once.
    Trial,
}

/// Set in the address of the device tree that a kernel hands to one it starts from RAM.
pub const FROM_RAM: usize = 1;
/// 2020-12-11, the first stable bootloader (in the Pi's EEPROM) that knows tryboot.txt.
const TRYBOOT_SINCE: u32 = 1_607_644_800;

/// How this kernel was started, by what `main` got in x0.
#[derive(Clone, Copy)]
pub struct Start {
    pub origin: Origin,
    /// The bootloader's build, seconds since 1970; `None` if unknown.
    pub bootloader: Option<u32>,
    /// To hand on.
    pub tree: usize,
}

impl Start {
    pub fn new(x0: usize) -> Self {
        let tree = device_tree(x0 & !FROM_RAM);
        let value = |name| tree.and_then(|t| find(t, name));
        let origin = match value(b"tryboot") {
            _ if tree.is_none() || x0 & FROM_RAM != 0 => Origin::Ram,
            None | Some(0) => Origin::Card,
            Some(_) => Origin::Trial,
        };
        let tree = tree.map_or(0, |t| t.as_ptr() as usize);
        Self { origin, bootloader: value(b"build-timestamp"), tree }
    }

    /// Whether the bootloader would ignore a request for a trial and start the old kernel.
    pub fn no_trials(&self) -> bool {
        self.bootloader.is_some_and(|built| built < TRYBOOT_SINCE)
    }
}

fn device_tree(tree: usize) -> Option<&'static [u8]> {
    if tree == 0 || !tree.is_multiple_of(4) || tree >= PERIPHERALS {
        return None;
    }
    // SAFETY: RAM, mapped; nothing has been written there since the firmware did.
    let word = |at: usize| unsafe { u32::from_be(read_volatile((tree + at) as *const u32)) };
    if word(0) != 0xD00D_FEED {
        return None;
    }
    let size = word(4) as usize;
    if size > 1 << 20 {
        return None;
    }
    // SAFETY: as above, and nobody writes to it.
    Some(unsafe { core::slice::from_raw_parts(tree as *const u8, size) })
}

/// A number in /chosen/bootloader.
fn find(data: &[u8], wanted: &[u8]) -> Option<u32> {
    let word = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let name = |at: usize| data.get(at..)?.split(|&b| b == 0).next();
    let (mut at, strings) = (word(8)? as usize, word(12)? as usize);
    let mut inside = false;
    loop {
        let token = word(at)?;
        at += 4;
        match token {
            1 => {
                let node = name(at)?;
                inside = node == b"bootloader";
                at = (at + node.len() + 1).next_multiple_of(4);
            }
            2 => inside = false,
            3 => {
                let (len, property) = (word(at)? as usize, word(at + 4)? as usize);
                if inside && name(strings + property)? == wanted {
                    return word(at + 8);
                }
                at = (at + 8 + len).next_multiple_of(4);
            }
            4 => {}
            _ => return None,
        }
    }
}

/// Restarts the device unless this is called again within about 16 s.
pub fn watchdog() {
    arm(LONGEST);
}

fn arm(ticks: u32) {
    // SAFETY: registers of the power manager.
    unsafe {
        write_volatile(WDOG as *mut u32, PASSWORD | ticks);
        let control = read_volatile(RSTC as *const u32) & 0xFF_FFFF & !RESET_MASK;
        write_volatile(RSTC as *mut u32, PASSWORD | control | FULL_RESET);
    }
}

pub fn watchdog_off() {
    // SAFETY: a register of the power manager.
    unsafe {
        let control = read_volatile(RSTC as *const u32) & 0xFF_FFFF & !RESET_MASK;
        write_volatile(RSTC as *mut u32, PASSWORD | control);
    }
}

/// Makes the next start use tryboot.txt.
pub fn request_trial() -> Result<(), mailbox::Error> {
    mailbox::property(mailbox::SET_REBOOT_FLAGS, [1]).map(|_| ())
}

pub fn restart() -> ! {
    let _ = mailbox::property(mailbox::NOTIFY_REBOOT, []);
    // SAFETY: a register of the power manager.
    unsafe {
        let status = read_volatile(RSTS as *const u32) & 0xFF_FFFF & !PARTITION;
        write_volatile(RSTS as *mut u32, PASSWORD | status);
    }
    arm(10);
    loop {
        time::sleep(1000);
    }
}
