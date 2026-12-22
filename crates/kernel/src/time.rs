//! The ARM generic timer.

use core::arch::asm;

pub fn micros() -> u64 {
    let (count, frequency): (u64, u64);
    // SAFETY: reads system registers.
    unsafe {
        asm!("isb", "mrs {}, cntpct_el0", "mrs {}, cntfrq_el0", out(reg) count, out(reg) frequency, options(nostack));
    }
    (count as u128 * 1_000_000 / frequency as u128) as u64
}

pub fn sleep(us: u64) {
    let end = micros() + us;
    while micros() < end {
        core::hint::spin_loop();
    }
}
