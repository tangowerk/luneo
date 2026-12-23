//! The music: two pulse voices, a triangle and a noise voice as in the old sound chips, plus an echo. An own composition.

/// Samples per second.
const RATE: u32 = 48_000;
/// Lead, chords, bass, drums.
pub const VOICES: usize = 4;

/// 125 beats per minute, four rows per beat.
const ROW: u32 = RATE * 60 / 125 / 4;
const ROWS_PER_BAR: usize = 16;
/// Chords change their note at 50 Hz, as if once per frame.
const TICK: u32 = RATE / 50;
/// Three rows, for the echo of the lead.
const ECHO: usize = ROW as usize * 3;

/// Goes on with the note before.
const O: u8 = 0;

type Bar = [u8; 8];

/// Root and the two other notes of the chord, as MIDI notes.
type Chord = [u8; 3];
const AM: Chord = [57, 60, 64];
const F: Chord = [53, 57, 60];
const C: Chord = [60, 64, 67];
const G: Chord = [55, 59, 62];
const E: Chord = [52, 56, 59];
const EM: Chord = [52, 55, 59];

const VERSE: [Chord; 8] = [AM, F, C, G, AM, F, G, E];
const BRIDGE: [Chord; 8] = [F, G, EM, AM, F, G, C, E];

/// Eighths, as MIDI notes.
const THEME: [Bar; 8] = [
    [76, O, 81, O, 79, 76, O, 74],
    [72, O, O, 74, 76, O, 72, O],
    [79, O, O, 76, 79, O, 84, O],
    [83, O, 81, 79, O, 74, O, O],
    [76, O, 81, O, 79, 76, O, 79],
    [81, O, O, 84, O, 81, O, 77],
    [79, O, 81, O, 83, O, 86, O],
    [83, O, O, O, 80, O, 76, O],
];
const SECOND: [Bar; 8] = [
    [84, O, O, O, 81, O, 84, O],
    [83, O, O, 79, O, O, 74, O],
    [79, O, O, O, 83, O, 79, O],
    [81, O, O, O, O, O, 76, O],
    [81, O, 84, O, 89, O, 88, O],
    [86, O, O, 83, O, 79, O, O],
    [84, O, 79, O, 76, O, 79, O],
    [80, O, 83, O, 88, O, O, O],
];

struct Part {
    chords: &'static [Chord; 8],
    lead: Option<&'static [Bar; 8]>,
    /// Drums from this bar on; the bass plays in octaves with them.
    drums: usize,
}

const SONG: [Part; 5] = [
    Part { chords: &VERSE, lead: None, drums: 4 },
    Part { chords: &VERSE, lead: Some(&THEME), drums: 0 },
    Part { chords: &BRIDGE, lead: Some(&SECOND), drums: 0 },
    Part { chords: &VERSE, lead: Some(&THEME), drums: 0 },
    Part { chords: &BRIDGE, lead: None, drums: 8 },
];
const ROWS: usize = SONG.len() * 8 * ROWS_PER_BAR;

/// The highest octave of MIDI notes in Hz (120 to 131).
const TOP_OCTAVE: [f32; 12] =
    [8372.018, 8869.844, 9397.273, 9956.063, 10548.08, 11175.3, 11839.82, 12543.85, 13289.75, 14080.0, 14917.24, 15804.27];

/// Turns per sample.
fn pitch(note: u8) -> f32 {
    let octaves = 10 - note.min(131) / 12;
    TOP_OCTAVE[note as usize % 12] / (1u32 << octaves) as f32 / RATE as f32
}

#[derive(Clone, Copy)]
struct Voice {
    phase: f32,
    step: f32,
    volume: f32,
    /// The volume shrinks to this part per sample.
    decay: f32,
}

impl Voice {
    const fn new() -> Self {
        Self { phase: 0.0, step: 0.0, volume: 0.0, decay: 1.0 }
    }

    fn start(&mut self, note: u8, volume: f32, decay: f32) {
        (self.step, self.volume, self.decay) = (pitch(note), volume, decay);
    }

    fn advance(&mut self, step: f32) {
        self.phase += step;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        self.volume *= self.decay;
    }

    /// A pulse whose edges are rounded, as hard ones would alias.
    fn pulse(&mut self, width: f32, bend: f32) -> f32 {
        let step = self.step * bend;
        self.advance(step);
        let falling = if self.phase >= width { self.phase - width } else { self.phase - width + 1.0 };
        let level = if self.phase < width { 1.0 } else { -1.0 };
        // Without the constant part, which depends on the width.
        (level + edge(self.phase, step) - edge(falling, step) - (2.0 * width - 1.0)) * self.volume
    }

    fn triangle(&mut self) -> f32 {
        self.advance(self.step);
        let up = 4.0 * self.phase;
        (if up < 2.0 { up - 1.0 } else { 3.0 - up }) * self.volume
    }
}

/// PolyBLEP: what a band limited step differs from a hard one around phase 0.
fn edge(phase: f32, step: f32) -> f32 {
    if phase < step {
        let t = phase / step;
        2.0 * t - t * t - 1.0
    } else if phase > 1.0 - step {
        let t = (phase - 1.0) / step;
        t * t + 2.0 * t + 1.0
    } else {
        0.0
    }
}

/// Plays the song in an endless loop.
pub struct Tune {
    echo: [i16; ECHO],
    echo_at: usize,
    row: usize,
    /// Samples since the row began.
    in_row: u32,
    /// Samples since the lead's note began.
    held: u32,
    tick: u32,
    voices: [Voice; VOICES],
    kick: Voice,
    noise: u32,
    /// The noise voice is a snare or a hi-hat.
    noise_high: bool,
    noise_before: f32,
    smooth: [f32; 2],
}

impl Tune {
    pub const fn new() -> Self {
        // Mostly zeros: large, and it must take no space in the kernel's file. `restart` sets what isn't.
        Self {
            echo: [0; ECHO],
            echo_at: 0,
            row: 0,
            in_row: 0,
            held: 0,
            tick: 0,
            voices: [Voice { phase: 0.0, step: 0.0, volume: 0.0, decay: 0.0 }; VOICES],
            kick: Voice { phase: 0.0, step: 0.0, volume: 0.0, decay: 0.0 },
            noise: 0,
            noise_high: false,
            noise_before: 0.0,
            smooth: [0.0; 2],
        }
    }

    /// From the beginning.
    pub fn restart(&mut self) {
        self.echo.fill(0);
        (self.row, self.in_row, self.held, self.tick, self.noise) = (0, 0, 0, 0, 1);
        self.voices = [Voice::new(); VOICES];
        self.kick = Voice::new();
        self.smooth = [0.0; 2];
    }

    /// How loud the voices are now.
    pub fn levels(&self) -> [u8; VOICES] {
        let mut volumes = self.voices.map(|v| v.volume);
        volumes[3] = self.kick.volume;
        volumes.map(|v| (v * 255.0) as u8)
    }

    fn begin_row(&mut self) {
        let (bar, step) = (self.row / ROWS_PER_BAR, self.row % ROWS_PER_BAR);
        let (part, bar) = (&SONG[bar / 8], bar % 8);
        let chord = part.chords[bar];
        let drums = bar >= part.drums;

        if step.is_multiple_of(2) {
            let note = part.lead.map_or(O, |lead| lead[bar][step / 2]);
            if note != O {
                self.voices[0].start(note, 0.75, 0.99997);
                self.held = 0;
            }
            // Eighths: root, then an octave higher.
            let octave = if drums && step % 4 == 2 { 12 } else { 0 };
            self.voices[2].start(chord[0] - 24 + octave, 1.0, 0.99991);
        }
        if part.lead.is_none() && step == 0 {
            // The last note fades out into the part without a lead.
            self.voices[0].decay = 0.9998;
        }
        // The chords breathe in a rhythm against the beat.
        if matches!(step, 0 | 3 | 6 | 8 | 11 | 14) {
            self.voices[1].volume = 0.7;
            self.voices[1].decay = 0.99988;
        }
        if drums {
            if matches!(step, 0 | 8 | 10) {
                self.kick.start(57, 1.0, 0.9996);
            }
            match step {
                4 | 12 => self.hit(0.8, 0.9994, false),
                _ if step.is_multiple_of(2) => self.hit(0.28, 0.998, true),
                // A roll into the next part.
                _ if bar == 7 && step > 12 => self.hit(0.5, 0.9988, false),
                _ => {}
            }
        }
    }

    fn hit(&mut self, volume: f32, decay: f32, high: bool) {
        (self.voices[3].volume, self.voices[3].decay, self.noise_high) = (volume, decay, high);
    }

    /// Left and right.
    pub fn sample(&mut self) -> [i16; 2] {
        if self.in_row == 0 {
            self.begin_row();
        }
        if self.in_row.is_multiple_of(TICK) || self.tick == 0 {
            let chord = SONG[self.row / ROWS_PER_BAR / 8].chords[self.row / ROWS_PER_BAR % 8];
            self.voices[1].step = pitch(chord[self.row_tick() % 3] + 12);
        }

        // Vibrato once a note is held for a while, as a triangle at 6 Hz.
        let turn = self.held % (RATE / 6);
        let wave = turn.min(RATE / 6 - turn) as f32 / (RATE / 12) as f32 - 0.5;
        let bend = if self.held > RATE / 5 { 1.0 + 0.012 * wave } else { 1.0 };
        // The width of the pulse wanders, which makes a thin voice rich.
        let sweep = self.tick % (RATE * 4);
        let width = 0.2 + 0.25 * (sweep.min(RATE * 4 - sweep) as f32 / (RATE * 2) as f32);
        let lead = self.voices[0].pulse(width, bend);
        let chords = self.voices[1].pulse(0.5, 1.0);
        let bass = self.voices[2].triangle();
        // The kick falls from its note to almost nothing.
        self.kick.step *= 0.99965;
        let kick = self.kick.triangle();
        let drums = self.noise() + kick;

        let echo = self.echo[self.echo_at] as f32 / 32768.0;
        self.echo[self.echo_at] = ((lead * 0.45 + echo * 0.4) * 32768.0) as i16;
        self.echo_at = (self.echo_at + 1) % ECHO;

        self.held = self.held.saturating_add(1);
        self.tick = self.tick.wrapping_add(1);
        self.in_row += 1;
        if self.in_row == ROW {
            self.in_row = 0;
            self.row = (self.row + 1) % ROWS;
        }

        let middle = lead * 0.20 + bass * 0.30 + drums * 0.24;
        let sides = [middle + chords * 0.10 + echo * 0.10, middle + chords * 0.05 + echo * 0.22];
        core::array::from_fn(|i| {
            // A gentle low pass takes the edge off.
            self.smooth[i] += (sides[i] - self.smooth[i]) * 0.55;
            (self.smooth[i] * 0.8 * 32767.0) as i16
        })
    }

    fn row_tick(&self) -> usize {
        (self.row * ROW as usize + self.in_row as usize) / TICK as usize
    }

    fn noise(&mut self) -> f32 {
        // A shift register as in the old chips.
        if self.tick.is_multiple_of(2) {
            let bit = (self.noise ^ self.noise >> 1) & 1;
            self.noise = self.noise >> 1 | bit << 14;
        }
        let raw = if self.noise & 1 == 1 { 0.5 } else { -0.5 };
        let high = raw - self.noise_before;
        self.noise_before = raw;
        let voice = &mut self.voices[3];
        voice.volume *= voice.decay;
        voice.volume * if self.noise_high { high } else { raw }
    }
}

impl Default for Tune {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitches() {
        assert!((pitch(69) * RATE as f32 - 440.0).abs() < 0.01);
        assert!((pitch(60) * RATE as f32 - 261.63).abs() < 0.01);
    }

    /// Two rounds: never too loud, never silent for long, no constant part, and the loop joins without a crack.
    #[test]
    fn plays_on() {
        let mut tune = Tune::new();
        tune.restart();
        let length = ROWS * ROW as usize;
        let song: Vec<[i16; 2]> = (0..2 * length + RATE as usize).map(|_| tune.sample()).collect();
        let peak = song.iter().flatten().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((10_000..29_000).contains(&peak), "peak {peak}");
        for second in song.chunks(RATE as usize) {
            let energy: f64 = second.iter().flatten().map(|&s| (s as f64).powi(2)).sum::<f64>() / second.len() as f64 / 2.0;
            assert!(energy.sqrt() > 600.0, "silent");
            let mean: f64 = second.iter().flatten().map(|&s| s as f64).sum::<f64>() / second.len() as f64 / 2.0;
            assert!(mean.abs() < 400.0, "mean {mean}");
        }
        let step = |at: usize| (song[at][0] as i32 - song[at - 1][0] as i32).abs();
        let largest = (RATE as usize..length - 1).map(step).max().unwrap();
        assert!((length - 100..length + 100).map(step).max().unwrap() <= largest);
    }
}
