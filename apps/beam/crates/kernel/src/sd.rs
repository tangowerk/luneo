//! The SD card at EMMC2 (an SDHCI controller): single blocks, copied by the CPU, 25 MHz. Only used for updates.

use crate::{PERIPHERALS, mailbox, time};
use core::ptr::{read_volatile, write_volatile};
use embedded_sdmmc::{Block, BlockCount, BlockDevice, BlockIdx};

// QEMU has the card at the older controller, with the same registers. On a Pi 4 that one serves the wireless chip.
const BASE: usize = PERIPHERALS + if cfg!(feature = "qemu-card") { 0x30_0000 } else { 0x34_0000 };
// The controller only takes 32 bit accesses.
const BLOCK_SIZE_COUNT: usize = 0x04;
const ARGUMENT: usize = 0x08;
const COMMAND: usize = 0x0C;
const RESPONSE: usize = 0x10;
const DATA: usize = 0x20;
const PRESENT: usize = 0x24;
const HOST_CONTROL: usize = 0x28;
const CLOCK: usize = 0x2C;
const INTERRUPT: usize = 0x30;
const INTERRUPT_ENABLE: usize = 0x34;
const SIGNAL_ENABLE: usize = 0x38;

const COMMAND_BUSY: u32 = 1;
const DATA_BUSY: u32 = 1 << 1;
const COMMAND_DONE: u32 = 1;
const TRANSFER_DONE: u32 = 1 << 1;
const CAN_WRITE: u32 = 1 << 4;
const CAN_READ: u32 = 1 << 5;
const ERRORS: u32 = 0xFFFF << 16;

// Response types and checks, in the place of the command register.
const NONE: u32 = 0;
const R2: u32 = 0x09 << 16;
const R3: u32 = 0x02 << 16;
const R1: u32 = 0x1A << 16;
const R1_BUSY: u32 = 0x1B << 16;
const READ: u32 = R1 | 1 << 21 | 1 << 4;
const WRITE: u32 = R1 | 1 << 21;

const EMMC2_CLOCK: u32 = 12;
/// On the firmware's GPIO expander: 1.8 V instead of 3.3 V for the card's signals.
const LOW_VOLTAGE: u32 = 128 + 4;

#[derive(Debug)]
#[allow(dead_code)] // read by Debug
pub enum Error {
    /// The controller doesn't answer.
    Controller,
    /// The interrupt status after this command.
    Command(u32, u32),
    NoCard,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        core::fmt::Debug::fmt(self, f)
    }
}
impl core::error::Error for Error {}

fn read(register: usize) -> u32 {
    // SAFETY: a register of the controller.
    unsafe { read_volatile((BASE + register) as *const u32) }
}

fn write(register: usize, value: u32) {
    // SAFETY: a register of the controller; it only touches memory by DMA, which is never used.
    unsafe { write_volatile((BASE + register) as *mut u32, value) }
}

fn wait(us: u64, mut done: impl FnMut() -> bool) -> Result<(), Error> {
    let end = time::micros() + us;
    while !done() {
        if time::micros() > end {
            return Err(Error::Controller);
        }
    }
    Ok(())
}

pub struct Card {
    /// Addresses count blocks, not bytes (SDHC and later).
    blocks: bool,
}

impl Card {
    /// Starts the card from the beginning, whatever the firmware left.
    pub fn new() -> Result<Self, Error> {
        let _ = mailbox::property(mailbox::SET_GPIO, [LOW_VOLTAGE, 0]);
        time::sleep(5000);
        write(CLOCK, 1 << 24);
        wait(100_000, || read(CLOCK) & 1 << 24 == 0)?;
        write(HOST_CONTROL, 0x0F << 8); // 3.3 V, on
        write(SIGNAL_ENABLE, 0);
        write(INTERRUPT_ENABLE, !0);
        clock(400_000)?;
        time::sleep(2000);

        command(0, NONE, 0)?;
        let version2 = command(8, R1, 0x1AA).is_ok();
        if !version2 {
            reset_lines()?;
        }
        let end = time::micros() + 1_000_000;
        let ocr = loop {
            command(55, R1, 0).map_err(|_| Error::NoCard)?;
            let ocr = command(41, R3, 0x00FF_8000 | (version2 as u32) << 30)?;
            if ocr & 1 << 31 != 0 {
                break ocr;
            }
            if time::micros() > end {
                return Err(Error::NoCard);
            }
            time::sleep(1000);
        };
        command(2, R2, 0)?;
        let address = command(3, R1, 0)? & 0xFFFF_0000;
        command(7, R1_BUSY, address)?;
        command(16, R1, 512)?;
        command(55, R1, address)?;
        command(6, R1, 2)?;
        write(HOST_CONTROL, read(HOST_CONTROL) | 1 << 1); // 4 data lines
        clock(25_000_000)?;
        Ok(Self { blocks: ocr & 1 << 30 != 0 })
    }

    fn address(&self, block: u32) -> u32 {
        if self.blocks { block } else { block * 512 }
    }
}

fn clock(hz: u32) -> Result<(), Error> {
    let base = match mailbox::property(mailbox::CLOCK_RATE, [EMMC2_CLOCK, 0]) {
        Ok([_, base]) if base > 0 => base,
        _ => 100_000_000,
    };
    let divider = base.div_ceil(2 * hz).min(1023);
    let value = 0xE << 16 | (divider & 0xFF) << 8 | (divider >> 8) << 6;
    write(CLOCK, value);
    write(CLOCK, value | 1);
    wait(100_000, || read(CLOCK) & 2 != 0)?;
    write(CLOCK, value | 1 | 4);
    time::sleep(100);
    Ok(())
}

/// After an error: lets the command and data lines start over.
fn reset_lines() -> Result<(), Error> {
    write(CLOCK, read(CLOCK) | 3 << 25);
    wait(100_000, || read(CLOCK) & 3 << 25 == 0)
}

/// Waits for one of the bits in the interrupt status and clears it.
fn event(index: u32, bits: u32, us: u64) -> Result<(), Error> {
    let mut status = 0;
    let waited = wait(us, || {
        status = read(INTERRUPT);
        status & (bits | ERRORS) != 0
    });
    if waited.is_err() || status & ERRORS != 0 {
        write(INTERRUPT, !0);
        let _ = reset_lines();
        return Err(Error::Command(index, status));
    }
    write(INTERRUPT, bits);
    Ok(())
}

fn command(index: u32, kind: u32, argument: u32) -> Result<u32, Error> {
    let data = kind & 1 << 21 != 0 || kind == R1_BUSY;
    wait(1_000_000, || read(PRESENT) & (COMMAND_BUSY | if data { DATA_BUSY } else { 0 }) == 0)?;
    write(INTERRUPT, !0);
    write(ARGUMENT, argument);
    write(COMMAND, index << 24 | kind);
    event(index, COMMAND_DONE, 100_000)?;
    if kind == R1_BUSY {
        event(index, TRANSFER_DONE, 1_000_000)?;
    }
    Ok(read(RESPONSE))
}

impl BlockDevice for Card {
    type Error = Error;

    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), Error> {
        for (block, index) in blocks.iter_mut().zip(start.0..) {
            write(BLOCK_SIZE_COUNT, 1 << 16 | 512);
            command(17, READ, self.address(index))?;
            event(17, CAN_READ, 500_000)?;
            for word in block.contents.as_chunks_mut().0 {
                *word = read(DATA).to_le_bytes();
            }
            event(17, TRANSFER_DONE, 500_000)?;
        }
        Ok(())
    }

    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), Error> {
        for (block, index) in blocks.iter().zip(start.0..) {
            write(BLOCK_SIZE_COUNT, 1 << 16 | 512);
            command(24, WRITE, self.address(index))?;
            event(24, CAN_WRITE, 500_000)?;
            for word in block.contents.as_chunks().0 {
                write(DATA, u32::from_le_bytes(*word));
            }
            // Until the card has stored it.
            event(24, TRANSFER_DONE, 1_000_000)?;
        }
        Ok(())
    }

    fn num_blocks(&self) -> Result<BlockCount, Error> {
        Ok(BlockCount(u32::MAX))
    }
}
