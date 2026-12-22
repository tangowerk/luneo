//! From received samples to the pulses of a PWM output.

/// Samples per second and channel, in the receiver's clock.
pub const SAMPLE_RATE: u32 = 48_000;
/// Left, right.
pub type Sample = [i16; 2];

/// A packet may come this much earlier than its lead says.
const EARLIEST: i32 = 2048;

/// Received samples until their turn, by position in the stream. `N`: how many, a power of two.
pub struct AudioBuffer<const N: usize> {
    samples: [Sample; N],
    /// Position + 1 of what is in `samples`, 0: nothing yet.
    tags: [u32; N],
    playing: bool,
    /// Whether the first sample has come out.
    heard: bool,
    /// Position of the next sample.
    next: u32,
    last: Sample,
    /// Samples in a row that had not arrived.
    gap: u32,
    missing: u32,
}

impl<const N: usize> AudioBuffer<N> {
    /// A stream that is silent for this many samples is over.
    const END: u32 = SAMPLE_RATE / 4;

    pub const fn new() -> Self {
        assert!(N.is_power_of_two());
        Self { samples: [[0; 2]; N], tags: [0; N], playing: false, heard: false, next: 0, last: [0; 2], gap: 0, missing: 0 }
    }

    /// Takes 16 bit little endian stereo samples. The first ones of a stream are played after `lead` samples.
    pub fn push(&mut self, position: u32, lead: u16, data: &[u8]) {
        let ahead = position.wrapping_sub(self.next) as i32;
        // Too early means that the first packet was held up, and all would stay late: start again.
        if !self.playing || ahead > lead as i32 + EARLIEST || ahead < -(N as i32 / 2) {
            (self.playing, self.heard, self.gap) = (true, false, 0);
            self.next = position.wrapping_sub(lead as u32);
            // What is left of the stream before must not match.
            self.tags = [0; N];
        }
        for (i, s) in data.as_chunks::<4>().0.iter().enumerate() {
            let position = position.wrapping_add(i as u32);
            let ahead = position.wrapping_sub(self.next);
            if (ahead as usize) < N {
                let at = position as usize % N;
                self.samples[at] = [i16::from_le_bytes([s[0], s[1]]), i16::from_le_bytes([s[2], s[3]])];
                self.tags[at] = position.wrapping_add(1).max(1);
            }
        }
    }

    /// The next sample, or silence.
    pub fn pop(&mut self) -> Sample {
        if self.playing {
            let at = self.next as usize % N;
            let here = self.tags[at] == self.next.wrapping_add(1).max(1);
            self.next = self.next.wrapping_add(1);
            if here {
                self.missing = self.missing.wrapping_add(self.gap);
                (self.heard, self.gap) = (true, 0);
                self.last = self.samples[at];
                return self.last;
            }
            // The end of a stream looks the same at first: gaps count once they are over.
            self.gap += self.heard as u32;
            self.playing = self.gap < Self::END;
        }
        // Fades out, as a jump to zero would crack.
        self.last = self.last.map(|s| (s as i32 * 31 / 32) as i16);
        self.last
    }

    /// Position of the next sample while a stream is playing.
    pub fn position(&self) -> Option<u32> {
        self.playing.then_some(self.next)
    }

    /// Samples that came too late or never, since the start.
    pub fn missing(&self) -> u32 {
        self.missing
    }

    pub fn stop(&mut self) {
        self.playing = false;
    }
}

impl<const N: usize> Default for AudioBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// PWM periods per sample.
pub const OVERSAMPLING: usize = 5;
/// Clocks per PWM period.
pub const PWM_RANGE: u32 = 625;
/// What the PWM runs at.
pub const PWM_CLOCK: u32 = PWM_RANGE * OVERSAMPLING as u32 * SAMPLE_RATE;

const TAPS: usize = 16;
/// Low pass at 24 kHz, a windowed sinc (Kaiser, 4.5), one row per output; every row sums up to 1 << 14.
const FILTER: [[i16; TAPS]; OVERSAMPLING] = [
    [-12, 35, -76, 142, -248, 422, -756, 1746, 16121, -1410, 666, -379, 223, -127, 66, -29],
    [-40, 109, -227, 419, -723, 1234, -2265, 5943, 14043, -3079, 1548, -894, 524, -294, 149, -63],
    [-62, 158, -320, 580, -994, 1706, -3241, 10364, 10366, -3241, 1706, -994, 580, -320, 158, -62],
    [-63, 149, -294, 524, -894, 1548, -3079, 14043, 5943, -2265, 1234, -723, 419, -227, 109, -40],
    [-29, 66, -127, 223, -379, 666, -1410, 16121, 1746, -756, 422, -248, 142, -76, 35, -12],
];

/// Raises the rate and turns samples into pulse widths. 625 widths alone would be 9 bits; the error of every pulse is
/// made up for by the next ones, which moves the noise above what can be heard.
#[derive(Default)]
pub struct Modulator {
    channels: [Channel; 2],
}

#[derive(Default)]
struct Channel {
    /// Newest first.
    history: [i16; TAPS],
    errors: [i32; 2],
}

impl Modulator {
    /// Pulse widths for left and right.
    pub fn push(&mut self, sample: Sample) -> [[u32; 2]; OVERSAMPLING] {
        let mut out = [[0; 2]; OVERSAMPLING];
        for (c, channel) in self.channels.iter_mut().enumerate() {
            channel.history.copy_within(..TAPS - 1, 1);
            channel.history[0] = sample[c];
            for (out, row) in out.iter_mut().zip(&FILTER) {
                let sum: i32 = channel.history.iter().zip(row).map(|(&s, &f)| s as i32 * f as i32).sum();
                out[c] = channel.shape(sum >> 14);
            }
        }
        out
    }
}

impl Channel {
    fn shape(&mut self, value: i32) -> u32 {
        const ONE: i32 = 1 << 16;
        const MIDDLE: i32 = PWM_RANGE as i32 * ONE / 2;
        // Full scale is 280 of 312.5 widths; the rest is for the filter's overshoot and the shaping.
        const GAIN: i32 = 280 * ONE / 32768;
        let [e1, e2] = self.errors;
        let wanted = MIDDLE + value * GAIN + 2 * e1 - e2;
        let width = ((wanted + ONE / 2) >> 16).clamp(0, PWM_RANGE as i32);
        // Limited, or it would never recover from clipping.
        self.errors = [(wanted - width * ONE).clamp(-ONE, ONE), e1];
        width as u32
    }
}
