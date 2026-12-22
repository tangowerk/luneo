//! Plays a FastTracker 2 module (XM), as far as chiptunes need it: linear frequencies, one 8 bit sample per instrument,
//! no envelopes; arpeggio, slides, vibrato, offset, retrigger, volume, speed and pattern break. Other effects are ignored.
//!
//! The file is untrusted only in so far as no content can cause a panic. Behaviour from the documentation of FT2's quirks.

use crate::VOICES;

const RATE: u32 = 48_000;
const CHANNELS: usize = 32;
const INSTRUMENTS: usize = 128;
/// Units of the period per semitone.
const SEMITONE: i32 = 64;
const HIGHEST_PERIOD: i32 = 120 * SEMITONE;
const KEY_OFF: u8 = 97;
/// Per sample, for a new volume and for what a note cuts off: hard steps click, but more than 1 ms takes the bite away.
const RAMP: f32 = 1.0 / 48.0;
/// Of all channels together.
const LOUDNESS: f32 = 0.21;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Loop {
    // First, as the kernel wants all zeros at the start.
    None = 0,
    Forward,
    PingPong,
}

#[derive(Clone, Copy)]
struct Instrument {
    start: u32,
    /// End of the loop, if there is one.
    end: u32,
    loop_start: u32,
    kind: Loop,
    volume: u8,
    pan: u8,
    fine: i8,
    relative: i8,
}

const NO_INSTRUMENT: Instrument =
    Instrument { start: 0, end: 0, loop_start: 0, kind: Loop::None, volume: 0, pan: 0, fine: 0, relative: 0 };

#[derive(Clone, Copy)]
struct Cell {
    note: u8,
    instrument: u8,
    volume: u8,
    effect: u8,
    value: u8,
}

#[derive(Clone, Copy)]
struct Channel {
    cell: Cell,
    instrument: u8,
    playing: bool,
    backwards: bool,
    /// Whether it went around at least once.
    looped: bool,
    /// A note began in this tick: at full volume at once.
    fresh: bool,
    /// In samples from the instrument's start, 32 bits behind the point.
    at: u64,
    step: u64,
    volume: i32,
    pan: u8,
    period: i32,
    target: i32,
    /// Added to the period by vibrato.
    bend: i32,
    /// Semitones of the arpeggio.
    arpeggio: i32,
    // The last values other than 0 of the effects that remember them.
    up: u8,
    down: u8,
    glide: u8,
    slide: u8,
    offset: u8,
    retrigger: u8,
    vibrato_speed: u8,
    vibrato_depth: u8,
    vibrato_at: u8,
    retrigger_count: u8,
    gain: [f32; 2],
    want: [f32; 2],
    last: [f32; 2],
    /// Of the note before, on its way to zero.
    tail: [f32; 2],
    fade: f32,
}

const NO_CELL: Cell = Cell { note: 0, instrument: 0, volume: 0, effect: 0, value: 0 };
const NO_CHANNEL: Channel = Channel {
    cell: NO_CELL,
    instrument: 0,
    playing: false,
    backwards: false,
    looped: false,
    fresh: false,
    at: 0,
    step: 0,
    volume: 0,
    pan: 0,
    period: 0,
    target: 0,
    bend: 0,
    arpeggio: 0,
    up: 0,
    down: 0,
    glide: 0,
    slide: 0,
    offset: 0,
    retrigger: 0,
    vibrato_speed: 0,
    vibrato_depth: 0,
    vibrato_at: 0,
    retrigger_count: 0,
    gain: [0.0; 2],
    want: [0.0; 2],
    last: [0.0; 2],
    tail: [0.0; 2],
    fade: 0.0,
};

/// `N`: room for the samples; the size of the file is always enough.
pub struct Module<const N: usize> {
    file: Option<&'static [u8]>,
    samples: [i8; N],
    instruments: [Instrument; INSTRUMENTS],
    /// Where the rows begin in the file, and how many there are.
    patterns: [(u32, u16); 256],
    channels: [Channel; CHANNELS],
    used_channels: usize,
    length: usize,
    restart_at: usize,

    order: usize,
    row: u16,
    /// Of the next row in the file.
    cursor: usize,
    tick: u32,
    speed: u32,
    tempo: u32,
    /// Row of the next pattern, if this one ends early.
    leave: Option<u16>,
    /// Until the next tick, in samples times the tempo.
    wait: u32,
    low: f32,
    beat: f32,
}

fn u16_at(file: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(file.get(at..)?.first_chunk().copied()?) as usize)
}

fn u32_at(file: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(file.get(at..)?.first_chunk().copied()?) as usize)
}

impl<const N: usize> Module<N> {
    /// Silent until `load`. All zeros, so that it takes no space in the kernel's file.
    pub const fn new() -> Self {
        Self {
            file: None,
            samples: [0; N],
            instruments: [NO_INSTRUMENT; INSTRUMENTS],
            patterns: [(0, 0); 256],
            channels: [NO_CHANNEL; CHANNELS],
            used_channels: 0,
            length: 0,
            restart_at: 0,
            order: 0,
            row: 0,
            cursor: 0,
            tick: 0,
            speed: 0,
            tempo: 0,
            leave: None,
            wait: 0,
            low: 0.0,
            beat: 0.0,
        }
    }

    /// Reads the file and begins at its start. `None`: not a module this player can play, it stays silent.
    pub fn load(&mut self, file: &'static [u8]) -> Option<()> {
        self.file = None;
        self.channels = [NO_CHANNEL; CHANNELS];
        self.instruments = [NO_INSTRUMENT; INSTRUMENTS];
        self.patterns = [(0, 0); 256];
        if !file.starts_with(b"Extended Module: ") || u16_at(file, 58)? != 0x104 {
            return None;
        }
        let word = |i: usize| u16_at(file, 64 + 2 * i);
        (self.length, self.restart_at, self.used_channels) = (word(0)?, word(1)?, word(2)?);
        let (patterns, instruments, flags) = (word(3)?, word(4)?, word(5)?);
        (self.speed, self.tempo) = (word(6)? as u32, word(7)? as u32);
        let sizes = (1..=256).contains(&self.length) && self.used_channels <= CHANNELS && patterns <= 256 && instruments <= INSTRUMENTS;
        if !sizes || flags & 1 == 0 || self.speed == 0 || self.tempo < 32 {
            return None;
        }

        let mut at = 60 + u32_at(file, 60)?;
        for pattern in &mut self.patterns[..patterns] {
            let data = at.checked_add(u32_at(file, at)?)?;
            *pattern = (data as u32, u16_at(file, at + 5)? as u16);
            at = data.checked_add(u16_at(file, at + 7)?)?;
        }
        let mut used = 0;
        for instrument in &mut self.instruments[..instruments] {
            let (header, count) = (u32_at(file, at)?, u16_at(file, at + 27)?);
            let first = at.checked_add(header)?;
            if count == 0 {
                at = first;
                continue;
            }
            let header = u32_at(file, at + 29)?;
            let mut data = first.checked_add(header.checked_mul(count)?)?;
            for i in 0..count {
                let h = file.get(first + i * header..)?.first_chunk::<18>()?;
                let [length, loop_start, loop_length] = [0, 4, 8].map(|i| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]) as usize);
                let end = data.checked_add(length)?;
                if i == 0 {
                    if h[14] & 16 != 0 {
                        return None;
                    }
                    // Every sample is the difference to the one before.
                    let mut value = 0u8;
                    for (to, &delta) in self.samples.get_mut(used..used + length)?.iter_mut().zip(file.get(data..end)?) {
                        value = value.wrapping_add(delta);
                        *to = value as i8;
                    }
                    let loop_end = loop_start.saturating_add(loop_length).min(length);
                    let kind = match h[14] & 3 {
                        _ if loop_start >= loop_end => Loop::None,
                        0 => Loop::None,
                        1 => Loop::Forward,
                        _ => Loop::PingPong,
                    };
                    *instrument = Instrument {
                        start: used as u32,
                        end: if kind == Loop::None { length } else { loop_end } as u32,
                        loop_start: loop_start as u32,
                        kind,
                        volume: h[12].min(64),
                        pan: h[15],
                        fine: h[13] as i8,
                        relative: h[16] as i8,
                    };
                    used += length;
                }
                data = end;
            }
            at = data;
        }
        (self.row, self.tick, self.leave, self.wait, self.low, self.beat) = (0, 0, None, 0, 0.0, 0.0);
        self.file = Some(file);
        self.enter(0, 0);
        Some(())
    }

    /// For the picture: the bass and the beat, in place of single voices.
    pub fn levels(&self) -> [u8; VOICES] {
        let beat = (self.beat * 900.0) as u8;
        [beat; VOICES]
    }

    fn file(&self) -> &'static [u8] {
        self.file.unwrap_or(&[])
    }

    fn enter(&mut self, order: usize, row: u16) {
        self.order = if order < self.length { order } else if self.restart_at < self.length { self.restart_at } else { 0 };
        let pattern = self.file().get(80 + self.order).copied().unwrap_or(0) as usize;
        let (data, rows) = self.patterns[pattern];
        self.cursor = data as usize;
        self.row = if row < rows { row } else { 0 };
        for _ in 0..self.row as usize * self.used_channels {
            self.cell();
        }
    }

    fn cell(&mut self) -> Cell {
        let file = self.file();
        let mut next = || {
            let byte = file.get(self.cursor).copied().unwrap_or(0);
            self.cursor += 1;
            byte
        };
        let first = next();
        let (here, note) = if first & 128 != 0 { (first, None) } else { (0b1_1111, Some(first)) };
        let mut field = |i: u8| if here >> i & 1 == 1 { next() } else { 0 };
        Cell { note: note.unwrap_or_else(|| field(0)), instrument: field(1), volume: field(2), effect: field(3), value: field(4) }
    }

    fn next_tick(&mut self) {
        if self.tick == 0 {
            for i in 0..self.used_channels {
                self.channels[i].cell = self.cell();
                self.begin(i);
            }
        }
        for channel in &mut self.channels[..self.used_channels] {
            if self.tick > 0 {
                channel.go_on(self.tick, self.speed);
            }
            channel.update();
        }
        self.tick += 1;
        if self.tick >= self.speed {
            self.tick = 0;
            let (_, rows) = self.patterns[self.file().get(80 + self.order).copied().unwrap_or(0) as usize];
            if let Some(row) = self.leave.take() {
                self.enter(self.order + 1, row);
            } else if self.row + 1 >= rows {
                self.enter(self.order + 1, 0);
            } else {
                self.row += 1;
            }
        }
    }

    /// The first tick of a row.
    fn begin(&mut self, index: usize) {
        let channel = &mut self.channels[index];
        let cell = channel.cell;
        (channel.arpeggio, channel.bend) = (0, 0);
        if (1..=INSTRUMENTS as u8).contains(&cell.instrument) {
            channel.instrument = cell.instrument - 1;
        }
        let instrument = self.instruments[channel.instrument as usize % INSTRUMENTS];
        if cell.note == KEY_OFF {
            channel.volume = 0;
        } else if cell.note > 0 && cell.note < KEY_OFF {
            let note = cell.note as i32 - 1 + instrument.relative as i32;
            let period = HIGHEST_PERIOD - note * SEMITONE - instrument.fine as i32 / 2;
            channel.target = period;
            if !(cell.effect == 3 && channel.playing) {
                channel.period = period;
                if cell.effect == 9 && cell.value > 0 {
                    channel.offset = cell.value;
                }
                channel.trigger(if cell.effect == 9 { channel.offset as u32 * 256 } else { 0 });
                channel.playing &= (channel.at >> 32) < instrument.end as u64;
                (channel.vibrato_at, channel.retrigger_count) = (0, 0);
            }
        }
        if cell.instrument > 0 {
            (channel.volume, channel.pan) = (instrument.volume as i32, instrument.pan);
        }
        if let volume @ 0x10..=0x50 = cell.volume {
            channel.volume = volume as i32 - 0x10;
        }
        let keep = |memory: &mut u8, value: u8| {
            if value > 0 {
                *memory = value;
            }
        };
        match cell.effect {
            1 => keep(&mut channel.up, cell.value),
            2 => keep(&mut channel.down, cell.value),
            3 => keep(&mut channel.glide, cell.value),
            4 => {
                keep(&mut channel.vibrato_speed, cell.value >> 4);
                keep(&mut channel.vibrato_depth, cell.value & 15);
                channel.bend();
            }
            5 | 10 => keep(&mut channel.slide, cell.value),
            6 => {
                keep(&mut channel.slide, cell.value);
                channel.bend();
            }
            12 => channel.volume = cell.value.min(64) as i32,
            13 => self.leave = Some((cell.value >> 4) as u16 * 10 + (cell.value & 15) as u16),
            15 if cell.value >= 32 => self.tempo = cell.value as u32,
            15 if cell.value > 0 => self.speed = cell.value as u32,
            27 => {
                let old = channel.retrigger;
                let half = |mask: u8| if cell.value & mask > 0 { cell.value & mask } else { old & mask };
                channel.retrigger = half(0xF0) | half(0x0F);
                if cell.volume == 0 {
                    channel.count_retrigger();
                }
            }
            _ => {}
        }
    }

    /// Left and right.
    pub fn sample(&mut self) -> [i16; 2] {
        if self.file.is_none() {
            return [0; 2];
        }
        // A tick takes 2.5 s / tempo.
        if self.wait < self.tempo {
            self.wait += RATE * 5 / 2;
            self.next_tick();
        }
        self.wait = self.wait.saturating_sub(self.tempo);

        let mut sum = [0.0f32; 2];
        for channel in &mut self.channels[..self.used_channels] {
            let instrument = &self.instruments[channel.instrument as usize % INSTRUMENTS];
            let value = channel.next(instrument, &self.samples);
            for side in 0..2 {
                let difference = channel.want[side] - channel.gain[side];
                channel.gain[side] += difference.clamp(-RAMP, RAMP);
                let out = value * channel.gain[side] + channel.tail[side] * channel.fade;
                channel.last[side] = out;
                sum[side] += out;
            }
            channel.fade = (channel.fade - RAMP).max(0.0);
        }
        // Up to about 150 Hz.
        self.low += ((sum[0] + sum[1]) * 0.5 * LOUDNESS - self.low) * 0.02;
        self.beat = (self.beat * 0.9998).max(self.low);
        sum.map(|s| (s * LOUDNESS * 32767.0) as i16)
    }
}

impl<const N: usize> Default for Module<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl Channel {
    fn trigger(&mut self, offset: u32) {
        (self.tail, self.fade) = (self.last, 1.0);
        (self.at, self.playing, self.backwards, self.looped, self.fresh) =
            ((offset as u64) << 32, true, false, false, true);
    }

    /// Every tick but the first of a row.
    fn go_on(&mut self, tick: u32, speed: u32) {
        let Cell { effect, value, .. } = self.cell;
        match effect {
            0 if value > 0 => {
                // FT2 counts down.
                self.arpeggio = match (speed - tick) % 3 {
                    0 => 0,
                    1 => value >> 4,
                    _ => value & 15,
                } as i32;
            }
            1 => self.period = (self.period - self.up as i32 * 4).max(1),
            2 => self.period = (self.period + self.down as i32 * 4).min(HIGHEST_PERIOD),
            3 => self.glide(),
            4 => self.vibrate(),
            5 => {
                self.glide();
                self.slide();
            }
            6 => {
                self.vibrate();
                self.slide();
            }
            10 => self.slide(),
            27 => self.count_retrigger(),
            _ => {}
        }
    }

    fn glide(&mut self) {
        let way = self.glide as i32 * 4;
        self.period += (self.target - self.period).clamp(-way, way);
    }

    fn slide(&mut self) {
        let (up, down) = (self.slide >> 4, self.slide & 15);
        self.volume = (self.volume + if up > 0 { up as i32 } else { -(down as i32) }).clamp(0, 64);
    }

    /// As in MilkyTracker the first tick of a row has the vibrato already, but doesn't move it on.
    fn bend(&mut self) {
        // The table goes to 127, FT2's to 255.
        self.bend = crate::SINE[self.vibrato_at as usize] as i32 * 2 * self.vibrato_depth as i32 / 32;
    }

    fn vibrate(&mut self) {
        self.bend();
        self.vibrato_at = self.vibrato_at.wrapping_add(self.vibrato_speed * 4);
    }

    fn count_retrigger(&mut self) {
        self.retrigger_count += 1;
        if self.retrigger_count < self.retrigger & 15 {
            return;
        }
        self.retrigger_count = 0;
        let v = self.volume;
        self.volume = match self.retrigger >> 4 {
            i @ 1..=5 => v - (1 << (i - 1)),
            6 => v * 2 / 3,
            7 => v / 2,
            i @ 9..=13 => v + (1 << (i - 9)),
            14 => v * 3 / 2,
            15 => v * 2,
            _ => v,
        }
        .clamp(0, 64);
        self.trigger(0);
    }

    /// Volume and pitch for the mixer.
    fn update(&mut self) {
        let volume = self.volume as f32 / 64.0;
        // Straight, as MilkyTracker and OpenMPT do; FT2 itself takes the square root.
        self.want = [256 - self.pan as u32, self.pan as u32].map(|part| volume * part as f32 / 128.0);
        if core::mem::take(&mut self.fresh) {
            self.gain = self.want;
        }
        let period = (self.period + self.bend - self.arpeggio * SEMITONE).clamp(0, HIGHEST_PERIOD);
        self.step = step(period);
    }

    /// The sample at a place around the current one, as the loop joins them.
    fn near(&self, at: i64, instrument: &Instrument, samples: &[i8]) -> f32 {
        let (start, end) = (instrument.loop_start as i64, instrument.end as i64);
        let at = match instrument.kind {
            Loop::Forward if at >= end => start + (at - end) % (end - start),
            Loop::PingPong if at >= end => (2 * end - 1 - at).max(start),
            Loop::Forward if at < start && self.looped => (end + at - start).max(start),
            Loop::PingPong if at < start && self.looped => (2 * start - 1 - at).min(end - 1),
            _ => at,
        };
        // Silence before the start and behind the end.
        if !(0..end).contains(&at) {
            return 0.0;
        }
        samples.get(instrument.start as usize + at as usize).copied().unwrap_or(0) as f32
    }

    fn next(&mut self, instrument: &Instrument, samples: &[i8]) -> f32 {
        let index = (self.at >> 32) as u32;
        if !self.playing || index >= instrument.end {
            return 0.0;
        }
        let [a, b, c, d] = [-1, 0, 1, 2].map(|i| self.near(index as i64 + i, instrument, samples));
        let part = self.at as u32 as f32 / 4_294_967_296.0;
        // A cubic through the samples (Catmull-Rom): straight lines would dull the highs.
        let value = b + 0.5 * part * (c - a + part * (2.0 * a - 5.0 * b + 4.0 * c - d + part * (3.0 * (b - c) + d - a)));
        let value = value / 128.0;

        let (start, end) = ((instrument.loop_start as u64) << 32, (instrument.end as u64) << 32);
        if self.backwards {
            if self.at >= start + self.step {
                self.at -= self.step;
            } else {
                self.at = (2 * start + self.step - self.at).min(end - 1);
                self.backwards = false;
            }
        } else {
            self.at += self.step;
            if self.at >= end {
                self.looped = true;
                match instrument.kind {
                    Loop::None => {
                        // Fades out, as it may not end at zero.
                        self.playing = false;
                        (self.tail, self.fade) = (self.last, 1.0);
                    }
                    Loop::Forward => self.at = start + (self.at - end) % (end - start),
                    Loop::PingPong => {
                        self.at = end - 1 - (self.at - end) % (end - start);
                        self.backwards = true;
                    }
                }
            }
        }
        value
    }
}

/// Samples per output sample, 32 bits behind the point: 8363 Hz for the C-4, 768 units per octave.
fn step(period: i32) -> u64 {
    /// 2^(i/12).
    const SEMITONES: [f32; 12] = [
        1.0, 1.059_463_1, 1.122_462, 1.189_207_1, 1.259_921, 1.334_839_9, core::f32::consts::SQRT_2, 1.498_307_1, 1.587_401_1, 1.681_792_8, 1.781_797_4,
        1.887_748_6,
    ];
    const LN2: f32 = core::f32::consts::LN_2;
    let height = HIGHEST_PERIOD - period;
    let semitone = (height / SEMITONE) as usize;
    let x = (height % SEMITONE) as f32 * (LN2 / 768.0);
    // e^x, exact enough that voices in unison stay in phase.
    let ratio = SEMITONES[semitone % 12] * (1.0 + x + x * x / 2.0 + x * x * x / 6.0);
    // The C-4 is note 48.
    let octaves = semitone as i32 / 12 - 4;
    let unit = (8363.0 / RATE as f32 * ratio * 16_777_216.0) as u64;
    if octaves >= 0 { unit << 8 << octaves } else { unit << 8 >> -octaves }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One channel, one pattern of 8 rows, one instrument: a square of 32 samples in a loop.
    fn file(cells: [[u8; 5]; 8]) -> Vec<u8> {
        let mut f = b"Extended Module: test                \x1atest                \x04\x01".to_vec();
        f.extend(276u32.to_le_bytes());
        for word in [1u16, 0, 1, 1, 1, 1, 6, 125] {
            f.extend(word.to_le_bytes());
        }
        f.resize(336, 0);
        f.extend([9, 0, 0, 0, 0, 8, 0, 40, 0]);
        f.extend(cells.iter().flatten());
        let start = f.len();
        f.extend(263u32.to_le_bytes());
        f.resize(start + 27, 0);
        f.extend(1u16.to_le_bytes());
        f.extend(40u32.to_le_bytes());
        f.resize(start + 263, 0);
        for n in [32u32, 0, 32] {
            f.extend(n.to_le_bytes());
        }
        f.extend([64, 0, 1, 128, 0, 0]);
        f.resize(start + 263 + 40, 0);
        // As differences: up to 64, down to -64 at the half.
        f.extend((0..32).map(|i| match i {
            0 => 64,
            16 => 128,
            _ => 0u8,
        }));
        f
    }

    fn play(cells: [[u8; 5]; 8], samples: usize) -> Vec<f32> {
        let mut module = Box::new(Module::<4096>::new());
        module.load(file(cells).leak()).expect("a module");
        (0..samples).map(|_| module.sample()[0] as f32).collect()
    }

    fn frequency(sound: &[f32]) -> f32 {
        let rising = |w: &[f32]| w[0] <= 0.0 && w[1] > 0.0;
        sound.windows(2).filter(|w| rising(w)).count() as f32 * RATE as f32 / sound.len() as f32
    }

    const EMPTY: [u8; 5] = [0; 5];

    #[test]
    fn plays_the_right_pitch() {
        // C-4 is 8363 Hz / 32, C-5 twice that. A row takes 5760 samples.
        for (note, hz) in [(49, 261.3), (61, 522.7), (58, 439.5)] {
            let mut cells = [EMPTY; 8];
            cells[0] = [note, 1, 0, 0, 0];
            let got = frequency(&play(cells, 40_000));
            assert!((got - hz).abs() < 3.0, "{got} not {hz}");
        }
    }

    #[test]
    fn effects() {
        let mut cells = [EMPTY; 8];
        cells[0] = [49, 1, 0, 0, 0];
        cells[1] = [61, 0, 0, 3, 255]; // glides to the octave
        cells[4] = [0, 0, 0, 12, 0]; // volume 0
        cells[5] = [49, 1, 0x20, 0, 0]; // a quarter
        cells[6] = [97, 0, 0, 0, 0];
        let sound = play(cells, 8 * 5760);
        let row = |i: usize| &sound[i * 5760 + 1000..(i + 1) * 5760];
        assert!((frequency(row(3)) - 522.7).abs() < 15.0);
        let peak = |i: usize| row(i).iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak(4) < 1.0 && peak(6) < 1.0);
        assert!((peak(5) / peak(0) - 0.25).abs() < 0.02);
    }

    /// Cut or damaged files: an error or odd sounds, never a panic.
    #[test]
    fn survives_damage() {
        let mut cells = [EMPTY; 8];
        cells[0] = [49, 1, 0, 9, 1];
        let good = file(cells);
        let mut module = Box::new(Module::<4096>::new());
        for len in (0..good.len()).step_by(3) {
            assert!(module.load(good[..len].to_vec().leak()).is_none());
            assert_eq!(module.sample(), [0; 2]);
        }
        let mut random = 1u32;
        for _ in 0..3000 {
            let mut bad = good.clone();
            for _ in 0..4 {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = (random >> 8) as usize % (bad.len() - 58) + 58;
                bad[at] = random as u8;
            }
            if module.load(bad.leak()).is_some() {
                (0..3000).for_each(|_| _ = module.sample());
            }
        }
    }

    /// The song that is built in, if there is one.
    #[cfg(song)]
    #[test]
    fn built_in_song_plays() {
        let mut music = Box::new(crate::Music::new());
        music.restart();
        let loud = (0..RATE * 30).map(|_| music.sample()[0].unsigned_abs()).max().unwrap();
        assert!((5000..32_767).contains(&loud), "{loud}");
    }
}
