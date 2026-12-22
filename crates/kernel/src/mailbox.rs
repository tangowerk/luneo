//! Property calls to the VideoCore firmware.

use crate::{PERIPHERALS, mmu, time};
use core::ptr::{read_volatile, write_volatile};

pub const BOARD_REVISION: u32 = 0x0001_0002;
pub const MAC_ADDRESS: u32 = 0x0001_0003;
pub const ARM_MEMORY: u32 = 0x0001_0005;
pub const DISPLAY_COUNT: u32 = 0x0004_0013;
pub const DISPLAY_ID: u32 = 0x0004_0016;
pub const SET_TIMING: u32 = 0x0004_8017;
pub const CLOCK_RATE: u32 = 0x0003_0002;
/// Of the chip, in 1/1000 degrees Celsius.
pub const TEMPERATURE: u32 = 0x0003_0006;
pub const MAX_CLOCK_RATE: u32 = 0x0003_0004;
pub const SET_CLOCK_RATE: u32 = 0x0003_8002;
pub const SET_GPIO: u32 = 0x0003_8041;
pub const SET_REBOOT_FLAGS: u32 = 0x0003_8064;
pub const NOTIFY_REBOOT: u32 = 0x0003_0048;

const BASE: usize = PERIPHERALS + 0xB880;
const READ: *const u32 = BASE as _;
const STATUS: *const u32 = (BASE + 0x18) as _;
const WRITE: *mut u32 = (BASE + 0x20) as _;
const FULL: u32 = 1 << 31;
const EMPTY: u32 = 1 << 30;
const PROPERTY_CHANNEL: u32 = 8;
/// RAM as the GPU sees it, past its caches.
const BUS: u32 = 0xC000_0000;
const DONE: u32 = 1 << 31;

#[derive(Debug)]
pub enum Error {
    Timeout,
    /// The firmware refused the request.
    Refused,
    /// The firmware doesn't know this tag, or gave an unusable answer.
    NoAnswer,
}

/// A message in whole cache lines of its own.
#[repr(C, align(64))]
pub struct Message(pub [u32; 48]);

/// Calls one tag; the answer replaces the arguments.
pub fn property<const N: usize>(tag: u32, args: [u32; N]) -> Result<[u32; N], Error> {
    let mut m = Message([0; 48]);
    m.0[0] = (6 + N as u32) * 4;
    m.0[2] = tag;
    m.0[3] = N as u32 * 4;
    m.0[5..5 + N].copy_from_slice(&args);
    call(&mut m)?;
    if m.0[4] & DONE == 0 {
        return Err(Error::NoAnswer);
    }
    let mut out = [0; N];
    out.copy_from_slice(&m.0[5..5 + N]);
    Ok(out)
}

/// Sends a whole message, which may hold several tags, and waits for the answer.
pub fn call(m: &mut Message) -> Result<(), Error> {
    let address = &raw mut *m as usize;
    let len = size_of::<Message>();
    let request = address as u32 | BUS | PROPERTY_CHANNEL;
    let deadline = time::micros() + 1_000_000;
    mmu::clean_invalidate(address, len);
    // SAFETY: mailbox registers; the message is aligned, below 1 GiB and stays borrowed until the answer.
    unsafe {
        while read_volatile(STATUS) & FULL != 0 {
            timeout(deadline)?;
        }
        write_volatile(WRITE, request);
        loop {
            while read_volatile(STATUS) & EMPTY != 0 {
                timeout(deadline)?;
            }
            if read_volatile(READ) == request {
                break;
            }
        }
        mmu::clean_invalidate(address, len);
        if read_volatile(&m.0[1]) == DONE { Ok(()) } else { Err(Error::Refused) }
    }
}

fn timeout(deadline: u64) -> Result<(), Error> {
    if time::micros() > deadline { Err(Error::Timeout) } else { Ok(()) }
}
