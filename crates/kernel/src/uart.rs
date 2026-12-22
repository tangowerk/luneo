//! Log output: PL011 on GPIO 14/15, 115200 8N1. In SCART mode the DPI output needs these pins.

use crate::{PERIPHERALS, global::Global, log, mailbox};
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
const RX_EMPTY: u32 = 1 << 4;
const BUSY: u32 = 1 << 3;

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

/// Whether an adapter is on the pins: its output holds ours high also against a pull-down.
pub fn connected() -> bool {
    const LEVEL: *const u32 = (GPIO + 0x34) as _;
    let pull = |up: u32| {
        // SAFETY: a GPIO register, only used here.
        unsafe { write_volatile(PULL_0, read_volatile(PULL_0) & !(0b11 << 30) | up << 30) }
    };
    pull(0b10);
    crate::time::sleep(1000);
    // SAFETY: a GPIO register.
    let high = unsafe { read_volatile(LEVEL) } >> 15 & 1 == 1;
    pull(if high { 0b01 } else { 0 });
    high
}

/// Lets go of the pins; what is printed from now on only goes to the log in RAM. `init` turns it on again.
pub fn stop() {
    flush_queue();
    drain();
    // SAFETY: a UART register.
    unsafe { write_volatile(CONTROL, 0) };
}

/// Text waiting for the UART once `buffer` was called: 115200 baud would hold up the network.
struct Queue {
    on: bool,
    text: [u8; 4096],
    start: usize,
    len: usize,
}

static QUEUE: Global<Queue> = Global::new(Queue { on: false, text: [0; 4096], start: 0, len: 0 });

/// Runs `f` on the queue.
fn queue<R>(f: impl FnOnce(&mut Queue) -> R) -> R {
    // SAFETY: the one place that uses QUEUE, `f` never comes back here, and there are no interrupts. A fault inside
    // `f` ends in the exception report, which never returns to it.
    f(unsafe { QUEUE.get() })
}

impl Queue {
    fn pop(&mut self) -> Option<u8> {
        let b = (self.len > 0).then(|| self.text[self.start])?;
        self.start = (self.start + 1) % self.text.len();
        self.len -= 1;
        Some(b)
    }

    /// False: not buffered. Text that doesn't fit is lost.
    fn push(&mut self, b: u8) -> bool {
        if self.on && self.len < self.text.len() {
            self.text[(self.start + self.len) % self.text.len()] = b;
            self.len += 1;
        }
        self.on
    }
}

/// From now on printing only queues the text, and `poll` sends it.
pub fn buffer() {
    queue(|q| q.on = true);
}

/// Sends what fits into the UART now.
pub fn poll() {
    // SAFETY: UART registers. Turned off, `put` drops the text.
    while unsafe { read_volatile(CONTROL) & 1 == 0 || read_volatile(FLAGS) & TX_FULL == 0 } {
        let Some(b) = queue(Queue::pop) else { return };
        put(b);
    }
}

pub fn read() -> Option<u8> {
    // SAFETY: UART registers.
    unsafe { (read_volatile(FLAGS) & RX_EMPTY == 0).then(|| read_volatile(DATA) as u8) }
}

/// Waits until the last byte is on the wire.
pub fn drain() {
    // SAFETY: a UART register.
    while unsafe { read_volatile(FLAGS) } & BUSY != 0 {}
}

fn flush_queue() {
    while let Some(b) = queue(Queue::pop) {
        put(b);
    }
}

/// Sends everything queued and prints directly again, for the last words.
pub fn flush() {
    flush_queue();
    queue(|q| q.on = false);
}

struct Uart;

impl fmt::Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        log::add(s.as_bytes());
        for b in s.bytes() {
            if b == b'\n' {
                out(b'\r');
            }
            out(b);
        }
        Ok(())
    }
}

fn out(b: u8) {
    if !queue(|q| q.push(b)) {
        put(b);
    }
}

fn put(b: u8) {
    // SAFETY: UART registers.
    unsafe {
        // Turned off it would never have room again.
        if read_volatile(CONTROL) & 1 == 0 {
            return;
        }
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
