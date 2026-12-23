//! Gigabit Ethernet of the BCM2711 (GENET v5 with a BCM54213PE PHY), polled. One ring each way.
//!
//! Register layout and order of steps follow the drivers in Linux, U-Boot and Circle.

use crate::{global::Global, mmu, println, time};
use core::ptr::{read_volatile, write_volatile};
use smoltcp::phy::{self, DeviceCapabilities, Medium};
use smoltcp::time::Instant;

const BASE: usize = 0xFD58_0000;

const SYS_REVISION: usize = 0x000;
const SYS_PORT: usize = 0x004;
const EXTERNAL_GIGABIT_PHY: u32 = 3;
const SYS_FLUSH: usize = 0x008;

const RGMII: usize = 0x08C;
const RGMII_LINK: u32 = 1 << 4;
const RGMII_OUT_OF_BAND_OFF: u32 = 1 << 5;
const RGMII_ON: u32 = 1 << 6;
/// The PHY delays the clock, not the MAC.
const RGMII_NO_DELAY: u32 = 1 << 16;

const INTERRUPTS: [usize; 2] = [0x200, 0x240];
const INTERRUPT_CLEAR: usize = 0x08;
const INTERRUPT_MASK: usize = 0x10;

const RBUF_CONTROL: usize = 0x300;
/// A status block before each frame, both ways (QEMU has it always on, like Linux), and when receiving two more
/// bytes to align the IP header.
const RBUF_STATUS_BLOCK: u32 = 1 << 0;
const RBUF_ALIGN: u32 = 1 << 1;
const RBUF_OVERFLOWS: usize = 0x394;
const RBUF_SIZE_CONTROL: usize = 0x3B4;
const TBUF_CONTROL: usize = 0x600;
const TBUF_STATUS_BLOCK: u32 = 1 << 0;

const COMMAND: usize = 0x808;
const COMMAND_TX: u32 = 1 << 0;
const COMMAND_RX: u32 = 1 << 1;
const COMMAND_SPEED: u32 = 2;
const COMMAND_RX_PAUSE_IGNORE: u32 = 1 << 8;
const COMMAND_HALF_DUPLEX: u32 = 1 << 10;
const COMMAND_RESET: u32 = 1 << 13;
const COMMAND_LOOP: u32 = 1 << 15;
const COMMAND_TX_PAUSE_IGNORE: u32 = 1 << 28;
const MAC_HIGH: usize = 0x80C;
const MAC_LOW: usize = 0x810;
const MAX_FRAME: usize = 0x814;
const TX_FLUSH: usize = 0xB34;
const COUNTERS_RX: usize = 0xC00;
const COUNTERS_TX: usize = 0xC80;
const RUNTS: usize = 0xD00;
const COUNTERS: usize = 0xD80;
const MDIO: usize = 0xE14;
const MDIO_BUSY: u32 = 1 << 29;
const MDIO_FAILED: u32 = 1 << 28;
const MDIO_READ: u32 = 2 << 26;
const PHY: u32 = 1;

const RX: usize = 0x2000;
const TX: usize = 0x4000;
/// The rings' registers follow the 256 descriptors of 12 bytes. Ring 16 is the default one.
const RING: usize = 256 * 12 + 16 * 0x40;
const DMA: usize = 256 * 12 + 17 * 0x40;
const DMA_RING_CONFIG: usize = DMA;
const DMA_CONTROL: usize = DMA + 0x04;
const DMA_BURST: usize = DMA + 0x0C;
const DEFAULT_RING: u32 = 1 << 16;
const DMA_ON: u32 = 1 | DEFAULT_RING << 1;

// Of a ring. RX and TX swap the meaning of some: here as the hardware's side (H) or ours (S) uses them.
const RX_WRITE_POINTER: usize = RX + RING; // H
const RX_PRODUCED: usize = RX + RING + 0x08; // H; the high half counts discarded frames
const RX_CONSUMED: usize = RX + RING + 0x0C; // S
const RX_READ_POINTER: usize = RX + RING + 0x2C;
const TX_READ_POINTER: usize = TX + RING; // H
const TX_CONSUMED: usize = TX + RING + 0x08; // H
const TX_PRODUCED: usize = TX + RING + 0x0C; // S
const TX_WRITE_POINTER: usize = TX + RING + 0x2C;
const RING_SIZE: usize = RING + 0x10;
const RING_START: usize = RING + 0x14;
const RING_END: usize = RING + 0x1C;
const RING_DONE_THRESHOLD: usize = RING + 0x24;
const RING_FLOW: usize = RING + 0x28;

const DESCRIPTOR_OWN: u32 = 0x8000;
const DESCRIPTOR_LAST: u32 = 0x4000;
const DESCRIPTOR_FIRST: u32 = 0x2000;
const DESCRIPTOR_RX_ERRORS: u32 = 0x1F;
const DESCRIPTOR_TX: u32 = 0x3F << 7 | 0x40; // default queue tag, append the CRC

const RX_COUNT: usize = 256;
const TX_COUNT: usize = 64;
const BUFFER: usize = 2048;
/// Status block and alignment before a received frame.
const RX_OFFSET: usize = STATUS_BLOCK + 2;
const STATUS_BLOCK: usize = 64;
const MIN_FRAME: usize = 60;
const MTU: usize = 1514;

#[repr(C, align(64))]
struct Buffers<const N: usize>([[u8; BUFFER]; N]);

static RX_BUFFERS: Global<Buffers<RX_COUNT>> = Global::new(Buffers([[0; BUFFER]; RX_COUNT]));
static TX_BUFFERS: Global<Buffers<TX_COUNT>> = Global::new(Buffers([[0; BUFFER]; TX_COUNT]));

fn read(register: usize) -> u32 {
    // SAFETY: only called with registers of this device.
    unsafe { read_volatile((BASE + register) as *const u32) }
}

fn write(register: usize, value: u32) {
    // SAFETY: as in read.
    unsafe { write_volatile((BASE + register) as *mut u32, value) }
}

fn change(register: usize, clear: u32, set: u32) {
    write(register, read(register) & !clear | set);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub mbit: u32,
    pub full_duplex: bool,
}

#[derive(Debug)]
pub enum Error {
    /// Not a GENET v5.
    Version,
    Phy,
}

struct Receiver {
    buffers: &'static mut Buffers<RX_COUNT>,
    consumed: u16,
    produced: u16,
    /// Who sent the last frame.
    source: [u8; 6],
    /// Handed to the stack before the next frame.
    introduction: Option<[u8; ARP_FRAME]>,
}

struct Transmitter {
    buffers: &'static mut Buffers<TX_COUNT>,
    produced: u16,
}

pub struct Ethernet {
    rx: Receiver,
    tx: Transmitter,
    link: Option<Link>,
}

impl Ethernet {
    /// # Safety
    /// Once.
    pub unsafe fn new(mac: [u8; 6]) -> Result<Self, Error> {
        let revision = read(SYS_REVISION);
        if revision >> 24 & 0xF != 6 {
            return Err(Error::Version);
        }
        reset(mac);

        // SAFETY: the caller calls once.
        let (rx_buffers, tx_buffers) = unsafe { (RX_BUFFERS.get(), TX_BUFFERS.get()) };
        mmu::clean_invalidate(rx_buffers.0.as_ptr() as usize, size_of_val(rx_buffers));
        for (i, buffer) in rx_buffers.0.iter().enumerate() {
            describe(RX, i, buffer.as_ptr() as usize, (BUFFER as u32) << 16 | DESCRIPTOR_OWN);
        }
        // The hardware's own indexes can't be set: start where they are.
        let received = read(RX_PRODUCED) as u16;
        let sent = read(TX_CONSUMED) as u16;
        for (side, count) in [(RX, RX_COUNT), (TX, TX_COUNT)] {
            write(side + DMA_BURST, 8);
            write(side + RING_START, 0);
            write(side + RING_END, count as u32 * 3 - 1);
            write(side + RING_SIZE, (count as u32) << 16 | BUFFER as u32);
        }
        let (rx_words, tx_words) = (received as usize % RX_COUNT * 3, sent as usize % TX_COUNT * 3);
        write(RX_WRITE_POINTER, rx_words as u32);
        write(RX_READ_POINTER, rx_words as u32);
        write(RX_CONSUMED, received as u32);
        write(RX + RING_FLOW, 5 << 16 | (RX_COUNT as u32) >> 4);
        write(TX_READ_POINTER, tx_words as u32);
        write(TX_WRITE_POINTER, tx_words as u32);
        write(TX_PRODUCED, sent as u32);
        write(TX + RING_DONE_THRESHOLD, 1);
        write(TX + RING_FLOW, 0);
        for side in [TX, RX] {
            write(side + DMA_RING_CONFIG, DEFAULT_RING);
            write(side + DMA_CONTROL, DMA_ON);
        }

        write(SYS_PORT, EXTERNAL_GIGABIT_PHY);
        change(RGMII, 0, RGMII_ON | RGMII_NO_DELAY);
        let _ = phy_read(1); // the first transaction may fail
        phy_read(1).ok_or(Error::Phy)?;
        Ok(Self {
            rx: Receiver { buffers: rx_buffers, consumed: received, produced: received, source: [0; 6], introduction: None },
            tx: Transmitter { buffers: tx_buffers, produced: sent },
            link: None,
        })
    }

    pub fn link(&self) -> Option<Link> {
        self.link
    }

    /// Asks the PHY for the link and follows it. Takes about 0.1 ms: call it a few times a second. True on a change.
    pub fn update_link(&mut self) -> bool {
        let link = phy_link(self.link);
        if link == self.link {
            return false;
        }
        self.link = link;
        let Some(link) = link else {
            change(COMMAND, COMMAND_RX | COMMAND_TX, 0);
            return true;
        };
        change(RGMII, RGMII_OUT_OF_BAND_OFF, RGMII_LINK);
        let speed = match link.mbit {
            1000 => 2,
            100 => 1,
            _ => 0,
        };
        let duplex = if link.full_duplex { 0 } else { COMMAND_HALF_DUPLEX };
        let pause = COMMAND_RX_PAUSE_IGNORE | COMMAND_TX_PAUSE_IGNORE;
        write(COMMAND, speed << COMMAND_SPEED | duplex | pause | COMMAND_RX | COMMAND_TX);
        true
    }

    /// What the hardware counted, to find out why nothing arrives.
    pub fn log_counters(&self) {
        println!(
            "eth: MAC sent {} received {} (crc errors {}, runts {}), rings tx {}/{} rx {}/{:#x}, command {:#x}, rgmii {:#x}",
            read(COUNTERS_TX + 0x28), read(COUNTERS_RX + 0x28), read(COUNTERS_RX + 0x38), read(RUNTS),
            read(TX_CONSUMED), read(TX_PRODUCED), self.rx.consumed, read(RX_PRODUCED), read(COMMAND), read(RGMII),
        );
    }

    /// Tells the stack that the last frame came from `ip`, as an ARP answer to `to`. Otherwise it would ask first, and
    /// if that gets lost it sends nothing for a second.
    pub fn introduce(&mut self, ip: [u8; 4], to: ([u8; 6], [u8; 4])) {
        let mut frame = [0; ARP_FRAME];
        let mut at = 0;
        // Ethernet: to, from, type. ARP: Ethernet, IPv4, their lengths, answer, sender, target.
        const KIND: [u8; 10] = [8, 6, 0, 1, 8, 0, 6, 4, 0, 2];
        for part in [&to.0[..], &self.rx.source, &KIND, &self.rx.source, &ip, &to.0, &to.1] {
            frame[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        }
        self.rx.introduction = Some(frame);
    }

    /// Frames the hardware threw away because the ring was full; wraps.
    pub fn discarded(&self) -> u32 {
        (read(RX_PRODUCED) >> 16).wrapping_add(read(RBUF_OVERFLOWS))
    }
}

/// Stops all access to memory, before another program takes it over.
pub fn stop() {
    change(COMMAND, COMMAND_RX | COMMAND_TX, 0);
    time::sleep(2000); // a frame may be under way
    for side in [TX, RX] {
        change(side + DMA_CONTROL, DMA_ON, 0);
    }
    time::sleep(1000);
}

fn reset(mac: [u8; 6]) {
    write(SYS_FLUSH, 0);
    time::sleep(10);
    write(COMMAND, 0);
    // Loopback gives the reset a stable receive clock.
    write(COMMAND, COMMAND_RESET | COMMAND_LOOP);
    time::sleep(2);
    write(COMMAND, 0);
    for value in [2, 0] {
        write(SYS_FLUSH, value);
        time::sleep(10);
    }
    for interrupts in INTERRUPTS {
        write(interrupts + INTERRUPT_MASK, u32::MAX);
        write(interrupts + INTERRUPT_CLEAR, u32::MAX);
    }
    write(COUNTERS, 7);
    write(COUNTERS, 0);
    write(MAX_FRAME, 1536);
    change(RBUF_CONTROL, 0, RBUF_STATUS_BLOCK | RBUF_ALIGN);
    write(RBUF_SIZE_CONTROL, 1);
    change(TBUF_CONTROL, 0, TBUF_STATUS_BLOCK);
    write(MAC_HIGH, u32::from_be_bytes([mac[0], mac[1], mac[2], mac[3]]));
    write(MAC_LOW, u32::from_be_bytes([0, 0, mac[4], mac[5]]));

    for side in [TX, RX] {
        change(side + DMA_CONTROL, DMA_ON, 0);
    }
    write(TX_FLUSH, 1);
    time::sleep(10);
    write(TX_FLUSH, 0);
}

fn describe(side: usize, index: usize, address: usize, status: u32) {
    let descriptor = side + index * 12;
    write(descriptor + 4, address as u32);
    write(descriptor + 8, (address >> 32) as u32);
    write(descriptor, status);
}

fn phy_read(register: u32) -> Option<u16> {
    let command = MDIO_READ | PHY << 21 | register << 16;
    write(MDIO, command);
    write(MDIO, command | MDIO_BUSY);
    let deadline = time::micros() + 10_000;
    loop {
        let answer = read(MDIO);
        if answer & MDIO_BUSY == 0 {
            return if answer & MDIO_FAILED == 0 { Some(answer as u16) } else { None };
        }
        if time::micros() > deadline {
            return None;
        }
    }
}

/// The firmware has started autonegotiation; the result is what both sides advertise.
fn phy_link(known: Option<Link>) -> Option<Link> {
    const UP: u16 = 1 << 2;
    const NEGOTIATED: u16 = 1 << 5;
    // Remembers a lost link until it is read, so a short loss shows up once.
    let status = phy_read(1)?;
    if status & UP == 0 {
        return None;
    }
    if known.is_some() {
        return known;
    }
    if status & NEGOTIATED == 0 {
        return None;
    }
    let gigabit = phy_read(9)? << 2 & phy_read(10)?;
    let slower = phy_read(4)? & phy_read(5)?;
    let (mbit, full_duplex) = if gigabit & 0x0800 != 0 {
        (1000, true)
    } else if gigabit & 0x0400 != 0 {
        (1000, false)
    } else if slower & 0x0100 != 0 {
        (100, true)
    } else if slower & 0x0080 != 0 {
        (100, false)
    } else {
        (10, slower & 0x0040 != 0)
    };
    Some(Link { mbit, full_duplex })
}

impl phy::Device for Ethernet {
    type RxToken<'a> = RxToken<'a>;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, _: Instant) -> Option<(RxToken<'_>, TxToken<'_>)> {
        if self.rx.introduction.is_none() && self.rx.consumed == self.rx.produced {
            self.rx.produced = read(RX_PRODUCED) as u16;
            if self.rx.consumed == self.rx.produced {
                return None;
            }
        }
        Some((RxToken(&mut self.rx), TxToken(&mut self.tx)))
    }

    fn transmit(&mut self, _: Instant) -> Option<TxToken<'_>> {
        (self.link.is_some() && self.tx.has_room()).then_some(TxToken(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ethernet;
        c.max_transmission_unit = MTU;
        c
    }
}

/// Ethernet header and ARP.
const ARP_FRAME: usize = 14 + 28;

pub struct RxToken<'a>(&'a mut Receiver);

impl phy::RxToken for RxToken<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        let rx = self.0;
        if let Some(frame) = rx.introduction.take() {
            return f(&frame);
        }
        let buffer = &rx.buffers.0[rx.consumed as usize % RX_COUNT];
        // Drops lines the CPU fetched ahead while the hardware still owned the buffer; also the needed barrier.
        mmu::clean_invalidate(buffer.as_ptr() as usize, RX_OFFSET);
        // SAFETY: inside the buffer, which the hardware has finished with.
        let status = unsafe { read_volatile(buffer.as_ptr() as *const u32) };
        let len = (status >> 16 & 0xFFF) as usize;
        let whole = status & (DESCRIPTOR_FIRST | DESCRIPTOR_LAST) == DESCRIPTOR_FIRST | DESCRIPTOR_LAST;
        let frame = if whole && status & DESCRIPTOR_RX_ERRORS == 0 && (RX_OFFSET..=BUFFER).contains(&len) {
            mmu::clean_invalidate(buffer.as_ptr() as usize, len);
            &buffer[RX_OFFSET..len]
        } else {
            &[] // too short for a header: the stack ignores it
        };
        if let Some(source) = frame.get(6..12) {
            rx.source.copy_from_slice(source);
        }
        let result = f(frame);
        rx.consumed = rx.consumed.wrapping_add(1);
        write(RX_CONSUMED, rx.consumed as u32);
        result
    }
}

pub struct TxToken<'a>(&'a mut Transmitter);

impl Transmitter {
    fn has_room(&self) -> bool {
        (self.produced.wrapping_sub(read(TX_CONSUMED) as u16) as usize) < TX_COUNT
    }
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let tx = self.0;
        let room = tx.has_room();
        let index = tx.produced as usize % TX_COUNT;
        // Without room (an answer to a received frame) the frame is built on the stack and dropped.
        let mut dropped = [0; BUFFER];
        let buffer = if room { &mut tx.buffers.0[index] } else { &mut dropped };
        // The status block stays zero: no checksum offload.
        let end = STATUS_BLOCK + len;
        let result = f(&mut buffer[STATUS_BLOCK..end]);
        if room {
            let padded = end.max(STATUS_BLOCK + MIN_FRAME);
            buffer[end..padded].fill(0);
            let address = buffer.as_ptr() as usize;
            mmu::clean_invalidate(address, padded);
            let status = (padded as u32) << 16 | DESCRIPTOR_FIRST | DESCRIPTOR_LAST | DESCRIPTOR_TX;
            describe(TX, index, address, status);
            tx.produced = tx.produced.wrapping_add(1);
            write(TX_PRODUCED, tx.produced as u32);
        }
        result
    }
}
