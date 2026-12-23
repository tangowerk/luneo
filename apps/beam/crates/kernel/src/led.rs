//! The green LED (GPIO 42 on the Pi 4): a sign of life without UART and picture.

use crate::PERIPHERALS;
use core::ptr::{read_volatile, write_volatile};

const GPIO: usize = PERIPHERALS + 0x20_0000;
const FUNCTION_4: *mut u32 = (GPIO + 0x10) as _;
const SET_1: *mut u32 = (GPIO + 0x20) as _;
const CLEAR_1: *mut u32 = (GPIO + 0x2C) as _;
const PIN: u32 = 1 << (42 - 32);

pub fn init() {
    // SAFETY: GPIO registers; only the function of pin 42 changes, to output.
    unsafe { write_volatile(FUNCTION_4, read_volatile(FUNCTION_4) & !(0b111 << 6) | 0b001 << 6) };
    set(true);
}

pub fn set(on: bool) {
    // SAFETY: GPIO registers.
    unsafe { write_volatile(if on { SET_1 } else { CLEAR_1 }, PIN) };
}
