//! luneo-beam receiver: bare metal on a Raspberry Pi 4.
#![no_std]
#![no_main]

mod fb;
mod led;
mod mailbox;
mod mmu;
mod pattern;
mod time;
mod uart;

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;

global_asm!(include_str!("boot.s"));

/// Peripherals as the ARM cores see them ("low peripheral" mode, the firmware's default).
const PERIPHERALS: usize = 0xFE00_0000;

/// 480p60, the first fixed HDMI mode.
const WIDTH: u32 = 720;
const HEIGHT: u32 = 480;

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    // SAFETY: called once, on the only running core, before anything depends on the caches.
    unsafe { mmu::init() };
    led::init();
    uart::init();
    println!();
    println!("luneo-beam {} (Raspberry Pi 4, EL{})", env!("CARGO_PKG_VERSION"), current_el());
    board();

    match fb::Framebuffer::new(WIDTH, HEIGHT) {
        Ok(mut fb) => {
            println!("framebuffer {}x{} pitch {} at {:#x}", fb.width, fb.height, fb.pitch, fb.address());
            let start = time::micros();
            pattern::draw(&mut fb);
            println!("pattern drawn in {} us", time::micros() - start);
        }
        Err(e) => println!("no framebuffer: {e:?}"),
    }
    println!("ready");

    #[cfg(feature = "fault-test")]
    // SAFETY: not safe at all, the fault is the point.
    unsafe {
        core::ptr::read_volatile(0x1_0000_0000 as *const u32);
    }

    let mut seconds = 0u64;
    loop {
        led::set(false);
        time::sleep(500_000);
        led::set(true);
        time::sleep(500_000);
        seconds += 1;
        if seconds <= 3 || seconds.is_multiple_of(60) {
            println!("up {seconds} s");
        }
    }
}

fn board() {
    if let Ok([revision]) = mailbox::property(mailbox::BOARD_REVISION, [0]) {
        println!("board revision {revision:x}");
    }
    if let Ok([low, high]) = mailbox::property(mailbox::MAC_ADDRESS, [0, 0]) {
        let (a, b) = (low.to_le_bytes(), high.to_le_bytes());
        println!("mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", a[0], a[1], a[2], a[3], b[0], b[1]);
    }
    if let Ok([base, size]) = mailbox::property(mailbox::ARM_MEMORY, [0, 0]) {
        println!("arm memory {} MiB at {base:#x}", size >> 20);
    }
    // The framebuffer goes to the first display. Firmware ids: 2 is HDMI 0, 7 is HDMI 1.
    if let Ok([count]) = mailbox::property(mailbox::DISPLAY_COUNT, [0]) {
        println!("displays {count}");
    }
    if let Ok([id]) = mailbox::property(mailbox::DISPLAY_ID, [0]) {
        println!("display id {id}");
    }
}

fn current_el() -> u64 {
    let el: u64;
    // SAFETY: reads a system register.
    unsafe { asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack)) };
    el >> 2 & 3
}

fn halt() -> ! {
    loop {
        // SAFETY: waits for an event, nothing else.
        unsafe { asm!("wfe", options(nomem, nostack)) };
    }
}

#[unsafe(no_mangle)]
extern "C" fn exception(kind: u64, esr: u64, elr: u64, far: u64) -> ! {
    let name = ["sync", "irq", "fiq", "serror"][kind as usize & 3];
    println!("EXCEPTION {name} (vector {kind}) esr {esr:#x} elr {elr:#x} far {far:#x}");
    halt()
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("PANIC {info}");
    halt()
}
