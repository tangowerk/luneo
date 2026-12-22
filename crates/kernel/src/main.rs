//! luneo-beam receiver: bare metal on a Raspberry Pi 4.
#![no_std]
#![no_main]

mod audio;
mod card;
mod clock;
mod display;
mod eth;
mod fb;
mod global;
mod led;
mod load;
mod log;
mod mailbox;
mod mmu;
mod net;
mod ota;
mod pattern;
mod picture;
mod restart;
mod scart;
mod sd;
mod status;
mod time;
mod uart;

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use luneo_beam_proto::Mode;

global_asm!(include_str!("boot.s"));

/// Peripherals as the ARM cores see them ("low peripheral" mode, the firmware's default).
const PERIPHERALS: usize = 0xFE00_0000;

/// What config.txt sets.
const MODE: Mode = Mode::Hdmi480p60;

#[unsafe(no_mangle)]
extern "C" fn main(tree: usize) -> ! {
    // SAFETY: called once, on the only running core, before anything depends on the caches.
    unsafe { mmu::init() };
    log::init();
    led::init();
    uart::init();
    println!();
    println!("luneo-beam {} (Raspberry Pi 4, EL{})", env!("CARGO_PKG_VERSION"), current_el());
    let start = restart::Start::new(tree);
    println!("started from {:?}, bootloader {}", start.origin, start.bootloader.unwrap_or(0));
    // From here on every way to hang or crash ends with a restart, on trial with the old kernel.
    restart::watchdog();
    board();
    full_speed();

    if start.origin == restart::Origin::Ram && !display::set_timing(MODE) {
        // The kernel before may have left another mode. Not after power on: the firmware is still busy with the display.
        println!("no {MODE}");
    }
    let mut fb = match fb::Framebuffer::new(MODE.width() as u32, MODE.height() as u32) {
        Ok(fb) => fb,
        Err(e) => panic!("no framebuffer: {e:?}"),
    };
    println!("framebuffer {}x{} pitch {} at {:#x}", fb.width, fb.height, fb.pitch, fb.address());
    let before = time::micros();
    pattern::draw(&mut fb, 0);
    println!("pattern drawn in {} us", time::micros() - before);
    let mut display = display::Display::new(fb, MODE);
    let before = time::micros();
    match card::start_mode(start.origin == restart::Origin::Trial) {
        Ok(Some(mode)) if mode != MODE => {
            let done = display.set_mode(mode);
            pattern::draw(&mut display.fb, 0);
            println!("start mode {mode}{} after {} ms", if done { "" } else { " failed" }, (time::micros() - before) / 1000);
        }
        Ok(_) => {}
        // Better the wrong output than none.
        Err(e) => println!("no start mode from the card: {e:?}"),
    }
    println!("ready");

    #[cfg(feature = "fault-test")]
    // SAFETY: not safe at all, the fault is the point.
    unsafe {
        core::ptr::read_volatile(0x1_0000_0000 as *const u32);
    }

    let Some(mac) = mac() else { panic!("no MAC address") };
    // SAFETY: called once.
    match unsafe { eth::Ethernet::new(mac) } {
        Ok(eth) => {
            uart::buffer();
            // SAFETY: called once.
            unsafe { net::run(eth, mac, display, start) }
        }
        Err(e) => panic!("no Ethernet: {e:?}"),
    }
}

/// The firmware leaves the CPU at its lowest clock (600 MHz) and expects the system to raise it. It still slows the CPU
/// down on its own when it gets too hot.
fn full_speed() {
    const ARM: u32 = 3;
    let rate = || mailbox::property(mailbox::CLOCK_RATE, [ARM, 0]).map_or(0, |[_, hz]| hz / 1_000_000);
    let before = rate();
    if let Ok([_, max]) = mailbox::property(mailbox::MAX_CLOCK_RATE, [ARM, 0]) {
        let _ = mailbox::property(mailbox::SET_CLOCK_RATE, [ARM, max, 0]);
    }
    println!("cpu {} MHz, was {before}", rate());
}

fn mac() -> Option<[u8; 6]> {
    let [low, high] = mailbox::property(mailbox::MAC_ADDRESS, [0, 0]).ok()?;
    let (a, b) = (low.to_le_bytes(), high.to_le_bytes());
    Some([a[0], a[1], a[2], a[3], b[0], b[1]])
}

fn board() {
    if let Ok([revision]) = mailbox::property(mailbox::BOARD_REVISION, [0]) {
        println!("board revision {revision:x}");
    }
    if let Some([a, b, c, d, e, f]) = mac() {
        println!("mac {a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}");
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

/// The end, except that a new kernel can still come over the UART for a while. Then the device restarts, and the log of
/// this start can be read over the network.
fn halt() -> ! {
    const WAIT_US: u64 = 10_000_000;
    // The ring would repeat its last sound.
    audio::stop();
    restart::watchdog();
    let mut loader = load::Loader::new(0);
    let end = time::micros() + WAIT_US;
    while time::micros() < end {
        loader.poll();
    }
    restart::restart();
}

#[unsafe(no_mangle)]
extern "C" fn exception(kind: u64, esr: u64, elr: u64, far: u64) -> ! {
    uart::flush();
    let name = ["sync", "irq", "fiq", "serror"][kind as usize & 3];
    println!("EXCEPTION {name} (vector {kind}) esr {esr:#x} elr {elr:#x} far {far:#x}");
    halt()
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    uart::flush();
    println!("PANIC {info}");
    halt()
}
