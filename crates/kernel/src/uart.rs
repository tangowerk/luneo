//! Log output: PL011 on GPIO 14/15, 115200 8N1. In SCART mode the DPI output needs these pins.

use crate::{PERIPHERALS, mailbox};
use core::fmt;
use core::ptr::{read_volatile, write_volatile};

const GPIO: usize = PERIPHERALS + 0x20_0000;
const FUNCTION_1: *mut u32 = (GPIO + 0x04) as _;
const PULL_0: *mut u32 = (GPIO + 0xE4) as _;

const UART: usize = PERIPHERALS + 0x20_1000;
const DATA: *mut u32 = UART as _;
const FLAGS: *const u32 = (UART + 0x18) as _;
const BAUD_INTEGER: *mut u32 = (UART + 0x24) as _;
const BAUD_FRACTION: *mut u32 = (UART + 0x28) as _;
const LINE_CONTROL: *mut u32 = (UART + 0x2C) as _;
const CONTROL: *mut u32 = (UART + 0x30) as _;
const TX_FULL: u32 = 1 << 5;

const UART_CLOCK: u32 = 2;
const CLOCK_HZ: u32 = 48_000_000;
const BAUD: u32 = 115_200;

pub fn init() {
    // The firmware's default is the same rate; this only guards against a config.txt that changes it.
    let _ = mailbox::property(mailbox::SET_CLOCK_RATE, [UART_CLOCK, CLOCK_HZ, 0]);
    // SAFETY: GPIO and UART registers, only used here.
    unsafe {
        write_volatile(CONTROL, 0);
        // GPIO 14 and 15: alternate function 0; no pull on TX, pull-up on RX.
        write_volatile(FUNCTION_1, read_volatile(FUNCTION_1) & !(0o77 << 12) | 0o44 << 12);
        write_volatile(PULL_0, read_volatile(PULL_0) & !(0xF << 28) | 0b01 << 30);
        let divisor = (CLOCK_HZ * 4 + BAUD / 2) / BAUD; // 1/64 steps of clock / 16 / baud
        write_volatile(BAUD_INTEGER, divisor >> 6);
        write_volatile(BAUD_FRACTION, divisor & 63);
        write_volatile(LINE_CONTROL, 0b111 << 4); // 8 bits, FIFOs
        write_volatile(CONTROL, 1 | 1 << 8 | 1 << 9); // on, TX, RX
    }
}

struct Uart;

impl fmt::Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                put(b'\r');
            }
            put(b);
        }
        Ok(())
    }
}

fn put(b: u8) {
    // SAFETY: UART registers.
    unsafe {
        while read_volatile(FLAGS) & TX_FULL != 0 {}
        write_volatile(DATA, b as u32);
    }
}

pub fn print(args: fmt::Arguments) {
    let _ = fmt::Write::write_fmt(&mut Uart, args);
}

#[macro_export]
macro_rules! println {
    () => { $crate::uart::print(format_args!("\n")) };
    ($($arg:tt)*) => { $crate::uart::print(format_args!("{}\n", format_args!($($arg)*))) };
}
