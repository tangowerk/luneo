//! Identity map of the first 4 GiB in 2 MiB blocks, caches on. Without it all memory counts as device memory:
//! slow, and unaligned access faults.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::addr_of;

const BLOCK: usize = 2 << 20;
/// Everything from here to 4 GiB is peripherals (GENET, PCIe, GIC, the BCM2835 block).
const DEVICES: usize = 0xFC00_0000;
const LINE: usize = 64;

// MAIR indices
const DEVICE: u64 = 0;
const CACHED: u64 = 1;
const UNCACHED: u64 = 2;
const MAIR: u64 = 0x04 | 0xFF << 8 | 0x44 << 16;

const VALID: u64 = 1;
const TABLE: u64 = 3;
const ACCESSED: u64 = 1 << 10;
const INNER_SHAREABLE: u64 = 3 << 8;
const NEVER_EXECUTE: u64 = 3 << 53;

#[repr(C, align(4096))]
struct Tables {
    level2: UnsafeCell<[[u64; 512]; 4]>,
    level1: UnsafeCell<[u64; 512]>,
}
// SAFETY: only core 0 runs, without interrupts.
unsafe impl Sync for Tables {}

static TABLES: Tables = Tables { level2: UnsafeCell::new([[0; 512]; 4]), level1: UnsafeCell::new([0; 512]) };

unsafe extern "C" {
    static __image_start: u8;
    static __image_end: u8;
}

fn block(address: usize, kind: u64) -> u64 {
    let attributes = if kind == CACHED { INNER_SHAREABLE } else { NEVER_EXECUTE };
    address as u64 | attributes | ACCESSED | kind << 2 | VALID
}

/// # Safety
/// Once, on the only running core, with the MMU off.
pub unsafe fn init() {
    // SAFETY: as above; the tables are ours alone, and the map keeps every address where it is.
    unsafe {
        let level1 = TABLES.level1.get() as *mut u64;
        let level2 = TABLES.level2.get() as *mut u64;
        for i in 0..2048 {
            let address = i * BLOCK;
            level2.add(i).write_volatile(block(address, if address >= DEVICES { DEVICE } else { CACHED }));
        }
        for i in 0..4 {
            level1.add(i).write_volatile(level2.add(i * 512) as u64 | TABLE);
        }
        // All writes so far went to RAM; drop whatever stale lines the caches hold over our memory.
        let (start, end) = (addr_of!(__image_start) as usize, addr_of!(__image_end) as usize);
        for line in (start..end).step_by(LINE) {
            asm!("dc ivac, {}", in(reg) line, options(nostack));
        }
        // 4 KiB granule, 32 bit addresses, inner shareable write-back table walks, no TTBR1.
        let tcr: u64 = 32 | 1 << 8 | 1 << 10 | 3 << 12 | 1 << 23;
        asm!(
            "msr mair_el1, {mair}",
            "msr tcr_el1, {tcr}",
            "msr ttbr0_el1, {table}",
            "dsb sy",
            "isb",
            "tlbi vmalle1",
            "ic iallu",
            "dsb sy",
            "isb",
            "mrs {t}, sctlr_el1",
            "orr {t}, {t}, {on}",
            "msr sctlr_el1, {t}",
            "isb",
            mair = in(reg) MAIR,
            tcr = in(reg) tcr,
            table = in(reg) level1,
            on = in(reg) 1u64 | 1 << 2 | 1 << 12, // MMU, data cache, instruction cache
            t = out(reg) _,
            options(nostack),
        );
    }
}

/// Maps the 2 MiB blocks around a region uncached, for memory the GPU reads.
///
/// # Safety
/// The blocks must not hold this program.
pub unsafe fn uncached(address: usize, len: usize) {
    clean_invalidate(address, len);
    let level2 = TABLES.level2.get() as *mut u64;
    for i in address / BLOCK..(address + len).div_ceil(BLOCK) {
        assert!(i * BLOCK < DEVICES);
        // SAFETY: a valid index; the entry is taken out before it changes, as the architecture asks.
        unsafe {
            level2.add(i).write_volatile(0);
            asm!("dsb ish", "tlbi vmalle1", "dsb ish", "isb", options(nostack));
            level2.add(i).write_volatile(block(i * BLOCK, UNCACHED));
            asm!("dsb ish", "isb", options(nostack));
        }
    }
}

/// Writes cached data back to RAM and drops it from the caches, before and after another bus master uses it.
pub fn clean_invalidate(address: usize, len: usize) {
    // SAFETY: cache maintenance doesn't change what the program sees.
    unsafe {
        for line in (address & !(LINE - 1)..address + len).step_by(LINE) {
            asm!("dc civac, {}", in(reg) line, options(nostack));
        }
        asm!("dsb sy", options(nostack));
    }
}
