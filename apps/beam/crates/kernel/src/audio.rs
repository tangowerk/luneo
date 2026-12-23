//! Sound out of the 3.5 mm jack, from where a cable goes to the Pi2SCART HAT.
//!
//! A DMA channel feeds the PWM from a ring without end; the main loop keeps it filled a little ahead. PWM, display and the
//! CPU's timer run from the same crystal, so sound and picture can't drift apart.

use crate::{PERIPHERALS, clock, display, global::Global, mmu, println, time};
use core::ptr::{read_volatile, write_volatile};
use luneo_beam_intro::{Music, VOICES};
use luneo_beam_proto::{self as proto, AudioBuffer, AudioReport, Modulator, Sample, OVERSAMPLING, PWM_RANGE};

const GPIO_FUNCTION_4: usize = PERIPHERALS + 0x20_0010;
/// Pins 40 and 41, alternate function 0.
const PINS_MASK: u32 = 0o77;
const PINS_PWM: u32 = 0o44;

const PWM: usize = PERIPHERALS + 0x20_C800;
const PWM_DMA: usize = PWM + 0x08;
const PWM_RANGE_1: usize = PWM + 0x10;
const PWM_RANGE_2: usize = PWM + 0x20;
/// The FIFO as the DMA controller sees it.
const PWM_FIFO: u32 = 0x7E20_C818;
/// Both channels: on, from the FIFO, one pulse per period.
const PWM_ON: u32 = (1 | 1 << 5 | 1 << 7) * 0x101;
const PWM_CLEAR: u32 = 1 << 6;

/// One of the channels that the firmware leaves to the system.
const CHANNEL: u32 = 5;
const DMA: usize = PERIPHERALS + 0x7000 + CHANNEL as usize * 0x100;
const DMA_BLOCK: usize = DMA + 0x04;
const DMA_SOURCE: usize = DMA + 0x0C;
const DMA_ENABLE: usize = PERIPHERALS + 0x7FF0;
const DMA_RESET: u32 = 1 << 31;
/// Go, with high priority: a late read would crack.
const DMA_GO: u32 = 1 | 8 << 16 | 15 << 20;
/// Reads on, paced by PWM 1, waits for every write.
const DMA_KIND: u32 = 1 << 8 | 1 << 6 | 1 << 16 | 1 << 3;
/// RAM as the DMA controller sees it, past the GPU's caches.
const BUS: u32 = 0xC000_0000;

/// In samples, 21 ms.
const RING: usize = 1024;
/// How far the ring is filled ahead, 4 ms: longer than the main loop ever takes for pictures.
const AHEAD: u64 = 192;
/// The least after the main loop was away for longer.
const RESTART: u64 = 48;
/// Half of the modulator's filter.
const FILTER_DELAY: u32 = 8;

/// Pulse widths of one sample: the right channel first, as the jack is wired.
type Pulses = [[u32; 2]; OVERSAMPLING];

#[repr(C, align(64))]
struct Shared {
    ring: [Pulses; RING],
    block: Block,
}

#[repr(C, align(64))]
struct Block([u32; 8]);

// Large, and all zero so that they take no space in the kernel file.
static SHARED: Global<Shared> = Global::new(Shared { ring: [[[0; 2]; OVERSAMPLING]; RING], block: Block([0; 8]) });
static BUFFER: Global<AudioBuffer<16384>> = Global::new(AudioBuffer::new());
static TUNE: Global<Music> = Global::new(Music::new());

/// The music comes slowly (2 s) and goes fast (20 ms), of 1 << 16 per sample.
const FADE_IN: i32 = 1;
const FADE_OUT: i32 = 68;
const FULL: i32 = 1 << 16;

pub struct Audio {
    buffer: &'static mut AudioBuffer<16384>,
    ring: &'static mut [Pulses; RING],
    modulator: Modulator,
    tune: &'static mut Music,
    music: bool,
    /// Of the music, up to FULL.
    volume: i32,
    /// False in QEMU, which has no PWM: time passes, nothing is heard.
    hardware: bool,
    /// Samples since the start: played, and written to the ring.
    played: u64,
    written: u64,
    last_poll: u64,
}

impl Audio {
    /// # Safety
    /// Once.
    pub unsafe fn new() -> Self {
        // SAFETY: the caller calls once.
        let (shared, buffer, tune) = unsafe { (SHARED.get(), BUFFER.get(), TUNE.get()) };
        let hardware = display::port().is_some();
        // Slowly from zero to the middle, as a step would crack.
        for (i, pulses) in shared.ring.iter_mut().enumerate() {
            *pulses = [[PWM_RANGE / 2 * i as u32 / RING as u32; 2]; OVERSAMPLING];
        }
        if hardware {
            start(shared);
        }
        let last_poll = time::micros();
        Self {
            buffer,
            ring: &mut shared.ring,
            modulator: Modulator::default(),
            tune,
            music: false,
            volume: 0,
            hardware,
            played: 0,
            written: RING as u64,
            last_poll,
        }
    }

    pub fn push(&mut self, packet: &proto::Audio) {
        self.buffer.push(packet.position, packet.lead, packet.data);
    }

    /// The own music, from the beginning each time.
    pub fn music(&mut self, on: bool) {
        if on && !self.music && self.volume == 0 {
            self.tune.restart();
        }
        self.music = on;
    }

    /// Of the music's voices.
    pub fn levels(&self) -> [u8; VOICES] {
        if self.volume > 0 { self.tune.levels() } else { [0; VOICES] }
    }

    fn sample(&mut self) -> Sample {
        let received = self.buffer.pop();
        self.volume = if self.music { (self.volume + FADE_IN).min(FULL) } else { (self.volume - FADE_OUT).max(0) };
        if self.volume == 0 {
            return received;
        }
        let music = self.tune.sample();
        core::array::from_fn(|i| received[i].saturating_add(((music[i] as i32 * (self.volume >> 1)) >> 15) as i16))
    }

    /// Follows the output and fills the ring. Call often.
    pub fn poll(&mut self) {
        self.follow();
        if self.written < self.played + RESTART {
            // Away for too long. The stream goes on where it would be by now.
            for _ in self.written..self.played + RESTART {
                self.buffer.pop();
            }
            self.written = self.played + RESTART;
        }
        while self.written < self.played + AHEAD {
            let at = self.written as usize % RING;
            self.ring[at] = {
                let sample = self.sample();
                self.modulator.push(sample)
            }.map(|[left, right]| [right, left]);
            mmu::clean(self.ring[at].as_ptr() as usize, size_of::<Pulses>());
            self.written += 1;
        }
    }

    fn follow(&mut self) {
        let now = time::micros();
        let expected = (now - self.last_poll) * proto::SAMPLE_RATE as u64 / 1_000_000;
        if !self.hardware {
            if expected > 0 {
                self.played += expected;
                self.last_poll += expected * 1_000_000 / proto::SAMPLE_RATE as u64;
            }
            return;
        }
        self.last_poll = now;
        let at = (read(DMA_SOURCE) & !BUS) as usize;
        let at = (at.saturating_sub(self.ring.as_ptr() as usize) / size_of::<Pulses>()).min(RING - 1) as u64;
        let ring = RING as u64;
        let passed = (at + ring - self.played % ring) % ring;
        // Whole turns that went unseen.
        let turns = (expected + ring / 2).saturating_sub(passed) / ring;
        self.played += passed + turns * ring;
    }

    /// What comes out of the jack now.
    pub fn report(&mut self) -> Option<AudioReport> {
        self.follow();
        let position = self.buffer.position()?.wrapping_sub(self.written.saturating_sub(self.played) as u32 + FILTER_DELAY);
        Some(AudioReport { position, missing: self.buffer.missing() })
    }

    pub fn missing(&self) -> u32 {
        self.buffer.missing()
    }

    /// Before the main loop is away for long: otherwise the ring would repeat what it holds.
    pub fn silence(&mut self) {
        self.buffer.stop();
        self.volume = 0;
        self.modulator = Modulator::default();
        self.ring.fill(core::array::from_fn(|i| [PWM_RANGE / 2 + i as u32 % 2; 2]));
        mmu::clean(self.ring.as_ptr() as usize, size_of_val(self.ring));
    }
}

fn read(address: usize) -> u32 {
    // SAFETY: only called with registers of the PWM, the DMA controller and the pins.
    unsafe { read_volatile(address as *const u32) }
}

fn write(address: usize, value: u32) {
    // SAFETY: as in read.
    unsafe { write_volatile(address as *mut u32, value) }
}

fn start(shared: &mut Shared) {
    let bus = |address: usize| address as u32 | BUS;
    let block = bus(shared.block.0.as_ptr() as usize);
    // The block follows itself.
    shared.block.0 = [DMA_KIND, bus(shared.ring.as_ptr() as usize), PWM_FIFO, size_of_val(&shared.ring) as u32, 0, block, 0, 0];
    mmu::clean(&raw const *shared as usize, size_of::<Shared>());

    write(PWM, 0);
    clock::start(clock::PWM, clock::Source::Fast, 750_000_000 / proto::PWM_CLOCK);
    write(PWM_RANGE_1, PWM_RANGE);
    write(PWM_RANGE_2, PWM_RANGE);
    write(PWM, PWM_CLEAR);
    write(PWM_DMA, 1 << 31 | 7 << 8 | 7);
    write(GPIO_FUNCTION_4, read(GPIO_FUNCTION_4) & !PINS_MASK | PINS_PWM);
    write(DMA_ENABLE, read(DMA_ENABLE) | 1 << CHANNEL);
    write(DMA, DMA_RESET);
    time::sleep(10);
    write(DMA_BLOCK, block);
    write(DMA, DMA_GO);
    write(PWM, PWM_ON);
    println!("audio on the jack, {} Hz", proto::SAMPLE_RATE);
}

/// Before a restart, or before another kernel takes over the memory.
pub fn stop() {
    if display::port().is_some() {
        write(DMA, DMA_RESET);
        write(PWM, 0);
    }
}
