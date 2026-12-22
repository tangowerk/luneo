//! Clocks of peripherals. Only whole dividers: exact, and without jitter.

use crate::{PERIPHERALS, time};
use core::ptr::{read_volatile, write_volatile};

/// Control registers; the divider comes after each.
pub const DPI: usize = PERIPHERALS + 0x10_1068;
pub const PWM: usize = PERIPHERALS + 0x10_10A0;

/// Sources. All of them follow the crystal, so nothing drifts apart.
#[derive(Clone, Copy)]
pub enum Source {
    /// 54 MHz.
    Crystal = 1,
    /// PLL D, 750 MHz.
    Fast = 6,
}

const PASSWORD: u32 = 0x5A00_0000;
const ON: u32 = 1 << 4;
const BUSY: u32 = 1 << 7;

/// Runs a clock at the source's rate / `divider`, at least 2: with 1 nothing comes out.
pub fn start(control: usize, source: Source, divider: u32) {
    let source = source as u32;
    let write = |address: usize, value: u32| {
        // SAFETY: a register of the clock manager.
        unsafe { write_volatile(address as *mut u32, PASSWORD | value) }
    };
    write(control, source);
    let deadline = time::micros() + 10_000;
    // SAFETY: as above.
    while unsafe { read_volatile(control as *const u32) } & BUSY != 0 && time::micros() < deadline {}
    write(control + 4, divider << 12);
    write(control, source | ON);
    time::sleep(100);
}
