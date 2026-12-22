//! 15 kHz RGB over DPI for a Pi2SCART HAT, set up without the firmware: it can't change the timing at runtime and knows
//! no real interlacing.
//!
//! Compositor (HVS) channel 0, which the HDMI port used before, feeds pixel valve 0, and that the DPI block. The pixel
//! clock is the crystal divided by 4: exactly 13.5 MHz, without the jitter of a fractional divider.

use crate::fb::Framebuffer;
use crate::{PERIPHERALS, display, println, time, uart};
use core::ptr::{read_volatile, write_volatile};
use luneo_beam_proto::Mode;

const HVS: usize = PERIPHERALS + 0x40_0000;
/// The top bits choose the channel of HDMI 1.
const HDMI_1: usize = HVS + 0x14;
const NO_CHANNEL: u32 = 3 << 30;
/// HDMI 0 has channel 0 or 2. Only tested with HDMI 1.
const HDMI_0: usize = HVS + 0x0C;
const HDMI_0_CHANNEL_0: u32 = 1 << 31;
const LIST: usize = HVS + 0x20;
const CHANNEL: usize = HVS + 0x40;
const BACKGROUND: usize = HVS + 0x44;
const INTERLACED: u32 = 1 << 30;
/// Where our display list lies, in words; the firmware uses the start of the memory.
const LIST_AT: u32 = 0x600;
const LIST_MEMORY: usize = HVS + 0x4000;

pub const PIXEL_VALVE: usize = PERIPHERALS + 0x20_6000;
const VERTICAL_CONTROL: usize = PIXEL_VALVE + 0x04;
const RUNNING: u32 = 1;

const DPI: usize = PERIPHERALS + 0x20_8000;
const DPI_ID: u32 = 0x0064_7069;

const CLOCK: usize = PERIPHERALS + 0x10_1068;
const DIVIDER: usize = CLOCK + 4;
const PASSWORD: u32 = 0x5A00_0000;
const CRYSTAL: u32 = 1;
const CLOCK_ON: u32 = 1 << 4;
const CLOCK_BUSY: u32 = 1 << 7;

const GPIO: usize = PERIPHERALS + 0x20_0000;
const INPUT: u32 = 0;
const DPI_FUNCTION: u32 = 0b110;
/// Sync on 2 and 3, blue on 4 to 9, green on 10 to 15, red on 16 to 21, each from the lowest of 6 bits.
const PINS: core::ops::RangeInclusive<u32> = 2..=21;
const UART_PINS: core::ops::RangeInclusive<u32> = 14..=15;

fn read(address: usize) -> u32 {
    // SAFETY: only called with registers of the display hardware, the clocks and the pins.
    unsafe { read_volatile(address as *const u32) }
}

fn write(address: usize, value: u32) {
    // SAFETY: as in read.
    unsafe { write_volatile(address as *mut u32, value) }
}

/// False in QEMU, where reading the block would be a fault.
pub fn present() -> bool {
    display::port().is_some() && read(DPI + 4) == DPI_ID
}

/// Shows page 0 of `fb`, which must have the mode's size. HDMI goes dark.
pub fn start(fb: &Framebuffer, hdmi_valve: usize, mode: Mode) {
    let t = mode.timing();
    let [h, v] = [t.h, t.v].map(|t| t.map(u32::from));
    let interlaced = t.interlaced as u32;

    halt();
    write(hdmi_valve + 4, read(hdmi_valve + 4) & !RUNNING);
    time::sleep(20_000); // the frame under way
    write(hdmi_valve, read(hdmi_valve) & !1);
    write(HDMI_1, read(HDMI_1) | NO_CHANNEL);
    write(HDMI_0, read(HDMI_0) & !HDMI_0_CHANNEL_0);
    clock();

    // One plane without scaling: format and size, position, alpha, source size, status, address, status, pitch, end.
    let lines = fb.height as u32;
    let list = [
        0x4800_D807, 0, 0x4000_FFF0, lines << 16 | h[0], 0, fb.page_address(0) as u32 | 0xC000_0000, 0, fb.pitch as u32,
        0x8000_0000,
    ];
    for (i, word) in list.into_iter().enumerate() {
        write(LIST_MEMORY + (LIST_AT as usize + i) * 4, word);
    }
    for value in [0, 1 << 30, 0] {
        write(CHANNEL, value); // reset
    }
    write(LIST, LIST_AT);
    // In interlaced modes the compositor takes every other line on its own, and the even ones for the upper field.
    write(BACKGROUND, read(BACKGROUND) & !INTERLACED | (interlaced * INTERLACED));

    let (front, sync, back) = (v[1] - v[0], v[2] - v[1], v[3] - v[2]);
    let control = 1 << 1 | 46 << 15 | 0b111 << 12 | 1 << 2; // empty FIFO, its fill level, start conditions, DPI clock
    let vertical = 1 << 1 | (interlaced * (1 << 4 | (h[3] / 2) << 6)); // continuous; every other field half a line later
    for (register, value) in [
        (0x00, 1 << 1),
        (0x0C, (h[3] - h[2]) << 16 | (h[2] - h[1])),
        (0x10, (h[1] - h[0]) << 16 | h[0]),
        (0x14, (back + interlaced) << 16 | sync),
        (0x18, front << 16 | v[0]),
        (0x1C, back << 16 | sync),
        (0x20, front << 16 | v[0]),
        (0x08, 0),
        (0x04, vertical),
        (0x34, 8 << 2),
        (0x00, control),
    ] {
        write(PIXEL_VALVE + register, value);
    }
    // On, 18 bits without gaps, both syncs active low.
    write(DPI, 1 | 4 << 11 | 1 << 16 | 0b11 << 8);
    write(PIXEL_VALVE, control | 1);
    write(CHANNEL, 1 << 31 | h[0] << 16 | lines);
    write(VERTICAL_CONTROL, vertical | RUNNING);

    // An adapter on the UART would drive a pin against us; without it and with the HAT nothing holds the pin high.
    let uart = uart::connected();
    if uart {
        println!("something is on the UART: green only has its lower 4 bits");
    } else {
        uart::stop();
    }
    for pin in PINS.filter(|p| !uart || !UART_PINS.contains(p)) {
        function(pin, DPI_FUNCTION);
    }
}

/// Gives the compositor back to HDMI, which needs a new mode from the firmware then. False: nothing to do.
pub fn stop() -> bool {
    if !present() || read(VERTICAL_CONTROL) & RUNNING == 0 {
        return false;
    }
    for pin in PINS {
        function(pin, INPUT);
    }
    uart::init();
    halt();
    write(CHANNEL, 0);
    write(BACKGROUND, read(BACKGROUND) & !INTERLACED);
    write(HDMI_1, read(HDMI_1) & !NO_CHANNEL);
    true
}

fn halt() {
    write(VERTICAL_CONTROL, read(VERTICAL_CONTROL) & !RUNNING);
    write(PIXEL_VALVE, 0);
    write(DPI, 0);
}

fn clock() {
    write(CLOCK, PASSWORD | CRYSTAL);
    let deadline = time::micros() + 10_000;
    while read(CLOCK) & CLOCK_BUSY != 0 && time::micros() < deadline {}
    write(DIVIDER, PASSWORD | 4 << 12);
    write(CLOCK, PASSWORD | CRYSTAL | CLOCK_ON);
    time::sleep(100);
}

fn function(pin: u32, function: u32) {
    let (register, shift) = (GPIO + (pin / 10 * 4) as usize, pin % 10 * 3);
    write(register, read(register) & !(0b111 << shift) | function << shift);
}
