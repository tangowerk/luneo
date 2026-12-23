//! Takes a new kernel over the UART and starts it, for development without swapping the SD card (scripts/load.py).
//!
//! Host: MAGIC. Kernel: "LOAD?". Host: length and CRC-32 (u32, little endian), then the kernel. Anyone with a cable on
//! the UART has the device in hand anyway, so there is no further check.

use crate::restart::FROM_RAM;
use crate::{audio, eth, mmu, println, restart, time, uart};
use core::arch::{asm, global_asm};
use core::ptr::addr_of;

const MAGIC: &[u8; 8] = b"LB-LOAD\n";
/// RAM that nothing else uses: far from this program, below the firmware's device tree and the GPU's memory.
pub const STAGING: usize = 0x1000_0000;
const MAX: usize = 16 << 20;
const SILENCE_US: u64 = 500_000;

unsafe extern "C" {
    static __image_start: u8;
    static __image_end: u8;
    static relocate_start: u8;
    static relocate_end: u8;
}

// Runs from a copy outside the old program, without a stack: x0 new kernel, x1 its end, x2 and x3 the old program, x7 for the
// new one in x0.
// Dirty cache lines of the old program must reach RAM first, or they would overwrite the new one later.
global_asm!(
    ".global relocate_start, relocate_end",
    "relocate_start:",
    "    mov x4, x2",
    "1:  dc civac, x4",
    "    add x4, x4, #64",
    "    cmp x4, x3",
    "    b.lo 1b",
    "    dsb sy",
    "    mrs x4, sctlr_el1",
    "    mov x5, #0x1005", // MMU, data cache, instruction cache
    "    bic x4, x4, x5",
    "    msr sctlr_el1, x4",
    "    isb",
    "    mov x4, x2",
    "2:  ldp x5, x6, [x0], #16",
    "    stp x5, x6, [x4], #16",
    "    cmp x0, x1",
    "    b.lo 2b",
    "    dsb sy",
    "    ic iallu",
    "    tlbi vmalle1",
    "    dsb sy",
    "    isb",
    "    mov x0, x7",
    "    br x2",
    "relocate_end:",
);

/// The first `len` bytes of the free RAM for new kernels. What it holds is only valid until the next load.
pub fn staging(len: usize) -> &'static mut [u8] {
    assert!(len <= MAX);
    // SAFETY: free RAM, see STAGING. The callers never hold two of these slices at a time.
    unsafe { core::slice::from_raw_parts_mut(STAGING as *mut u8, len) }
}

pub struct Loader {
    matched: usize,
    tree: usize,
}

impl Loader {
    pub fn new(tree: usize) -> Self {
        Self { matched: 0, tree }
    }

    /// Looks at what has come in; doesn't return if it was a new kernel.
    pub fn poll(&mut self) {
        while let Some(b) = uart::read() {
            self.matched = if b == MAGIC[self.matched] { self.matched + 1 } else { (b == MAGIC[0]) as usize };
            if self.matched == MAGIC.len() {
                self.matched = 0;
                uart::flush();
                println!("LOAD?");
                let received = receive();
                if received.is_some() {
                    println!("LOAD OK");
                }
                match received {
                    Some(len) => start(STAGING, len, self.tree),
                    None => println!("LOAD FAILED"),
                }
            }
        }
    }
}

fn byte() -> Option<u8> {
    let deadline = time::micros() + SILENCE_US;
    loop {
        if let Some(b) = uart::read() {
            return Some(b);
        }
        if time::micros() > deadline {
            return None;
        }
    }
}

fn word() -> Option<u32> {
    Some(u32::from_le_bytes([byte()?, byte()?, byte()?, byte()?]))
}

fn receive() -> Option<usize> {
    let (len, want) = (word()? as usize, word()?);
    if len == 0 || len > MAX {
        return None;
    }
    let mut crc = !0u32;
    for (i, to) in staging(len).iter_mut().enumerate() {
        let b = byte()?;
        if i % 4096 == 0 {
            restart::watchdog();
        }
        *to = b;
        crc ^= b as u32;
        for _ in 0..8 {
            crc = crc >> 1 ^ 0xEDB8_8320 & (crc & 1).wrapping_neg();
        }
    }
    (!crc == want).then_some(len)
}

/// Starts the kernel at `address`, a multiple of 16 in the staging memory. `tree`: the device tree's address or 0.
pub fn start(address: usize, len: usize, tree: usize) -> ! {
    assert!(address.is_multiple_of(16));
    uart::flush();
    uart::drain();
    eth::stop();
    audio::stop();
    let end = (address + len).next_multiple_of(16);
    let code = end.next_multiple_of(64);
    // SAFETY: the copy of the code lies behind the new kernel in free RAM; from the jump on nothing here is used.
    unsafe {
        let (from, to) = (addr_of!(relocate_start), addr_of!(relocate_end));
        let size = to as usize - from as usize;
        core::ptr::copy_nonoverlapping(from, code as *mut u8, size);
        mmu::clean_invalidate(STAGING, code + size - STAGING);
        asm!(
            "ic iallu",
            "dsb sy",
            "isb",
            "br {code}",
            code = in(reg) code,
            in("x0") address,
            in("x7") tree | FROM_RAM,
            in("x1") end,
            in("x2") addr_of!(__image_start),
            in("x3") addr_of!(__image_end),
            options(noreturn),
        )
    }
}
