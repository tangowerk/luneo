//! Keeps the log in RAM, for `beam-update log`: in SCART mode there is no UART. The log of the start before stays too, so
//! that a crash can be read after the restart.

use crate::mmu;
use core::ptr::{read_volatile, write_volatile};

/// RAM that nothing else uses, below the staging memory for new kernels.
const MEMORY: usize = 0x0F00_0000;
const SIZE: usize = 32 << 10;
const MAGIC: u64 = u64::from_le_bytes(*b"LB-LOG 1");
/// Magic, then the count of all bytes ever written.
const HEADER: usize = 64;
const BEFORE: usize = MEMORY;
const NOW: usize = MEMORY + HEADER + SIZE;

/// 0 as well if there is no log.
fn count(log: usize) -> usize {
    // SAFETY: aligned free RAM, see MEMORY; any value is a valid number.
    unsafe { if read_volatile(log as *const u64) == MAGIC { read_volatile((log + 8) as *const u64) as usize } else { 0 } }
}

fn set_count(log: usize, count: usize) {
    // SAFETY: as in `count`.
    unsafe {
        write_volatile(log as *mut u64, MAGIC);
        write_volatile((log + 8) as *mut u64, count as u64);
    }
    mmu::clean(log, HEADER);
}

/// Keeps the last log as the one before and starts a new one. Call once, before the first print and with the MMU on.
pub fn init() {
    // SAFETY: free RAM; the two don't overlap.
    unsafe { core::ptr::copy_nonoverlapping(NOW as *const u8, BEFORE as *mut u8, HEADER + SIZE) };
    mmu::clean(BEFORE, HEADER + SIZE);
    set_count(NOW, 0);
}

pub fn add(mut text: &[u8]) {
    while !text.is_empty() {
        let written = count(NOW);
        let at = written % SIZE;
        let (part, rest) = text.split_at(text.len().min(SIZE - at));
        let to = NOW + HEADER + at;
        // SAFETY: inside the ring.
        unsafe { core::ptr::copy_nonoverlapping(part.as_ptr(), to as *mut u8, part.len()) };
        // A restart loses what is only in the cache.
        mmu::clean(to, part.len());
        set_count(NOW, written + part.len());
        text = rest;
    }
}

/// Largest text that `read` gives.
pub const MAX_TEXT: usize = 2 * SIZE + 64;

/// Copies both logs into `out`, at least MAX_TEXT long, and returns the length.
pub fn read(out: &mut [u8]) -> usize {
    let mut len = 0;
    for (title, log) in [(&b"--- the start before\n"[..], BEFORE), (b"\n--- this start\n", NOW)] {
        out[len..len + title.len()].copy_from_slice(title);
        len += title.len();
        let count = count(log);
        for at in count.saturating_sub(SIZE)..count {
            // SAFETY: inside the ring.
            out[len] = unsafe { read_volatile((log + HEADER + at % SIZE) as *const u8) };
            len += 1;
        }
    }
    len
}
