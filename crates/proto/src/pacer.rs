//! When the sender should begin a frame: as late as possible, so that input gets on the screen soon, and early enough that
//! the frame is there at the vsync. Also bridges lost reports, as the receiver's clock can be predicted.

use crate::{Mode, Vsync};

/// How long the frames should lie ready before their vsync, for the bad moments of a network and a desktop.
pub const RESERVE_US: u32 = 1500;
/// Without a report for this long nothing can be said.
const SILENCE_US: u64 = 250_000;
/// Frames looked at before the start moves later.
const WINDOW: u32 = 32;
/// The same after a frame was too close: enough to see what only happens now and then.
const LONG_WINDOW: u32 = 300;

pub struct Pacer {
    reserve: u32,
    last: Option<Last>,
    /// Sender's clock minus receiver's, by the report that took the shortest way.
    offset: i64,
    /// Start of a frame after the vsync.
    delay: u32,
    begun: Option<u32>,
    sent: Option<u32>,
    least: u32,
    seen: u32,
    window: u32,
    /// Reports to come that still show frames from before the last change.
    settle: u32,
}

#[derive(Clone, Copy)]
struct Last {
    seq: u32,
    time_us: u64,
    period_ns: u32,
    mode: Mode,
    heard: u64,
}

/// A frame to begin at `at_us`, in the sender's clock, after vsync `seq`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub at_us: u64,
    pub seq: u32,
}

impl Pacer {
    pub fn new(reserve_us: u32) -> Self {
        Self { reserve: reserve_us, last: None, offset: 0, delay: 0, begun: None, sent: None, least: u32::MAX, seen: 0, window: WINDOW, settle: 0 }
    }

    pub fn delay_us(&self) -> u32 {
        self.delay
    }

    /// The frame begun after vsync `seq` is on its way. Without this call (nothing changed, nothing sent) it can't be late.
    pub fn sent(&mut self, seq: u32) {
        self.sent = Some(seq);
    }

    /// Takes a report that arrived at `now`, in microseconds of any steady clock.
    pub fn report(&mut self, v: &Vsync, now: u64) {
        let offset = now as i64 - v.time_us as i64;
        match self.last {
            Some(last) if last.mode == v.mode && (offset - self.offset).abs() < 1_000_000 => {
                if v.seq.wrapping_sub(last.seq) as i32 <= 0 {
                    return; // overtaken
                }
                // The clocks may drift apart by 50 ppm.
                self.offset = offset.min(self.offset + 1);
            }
            _ => *self = Self { offset, ..Self::new(self.reserve) },
        }
        self.last = Some(Last { seq: v.seq, time_us: v.time_us, period_ns: v.period_ns, mode: v.mode, heard: now });
        self.adjust(v);
    }

    fn adjust(&mut self, v: &Vsync) {
        if self.settle > 0 {
            self.settle -= 1;
            return;
        }
        // Zero: no new frame. That is only bad if one was sent for this vsync.
        let late = v.ready_us == 0 && self.sent == Some(v.seq.wrapping_sub(1));
        if v.ready_us == 0 && !late {
            return;
        }
        if v.ready_us < self.reserve {
            let back = if late { self.reserve + v.period_ns / 8000 } else { self.reserve - v.ready_us };
            self.delay = self.delay.saturating_sub(back);
            (self.least, self.seen, self.settle) = (u32::MAX, 0, 3);
            self.window = LONG_WINDOW;
            return;
        }
        self.least = self.least.min(v.ready_us);
        self.seen += 1;
        if self.seen == self.window {
            // Slowly, as going too far costs a frame.
            let more = (self.least - self.reserve) / 2;
            self.delay = (self.delay + more).min(v.period_ns / 1000);
            (self.least, self.seen, self.settle) = (u32::MAX, 0, 3);
        }
    }

    /// The next frame to begin; `None` if the receiver is silent. Every call is a new frame.
    pub fn next(&mut self, now: u64) -> Option<Start> {
        let last = self.last.filter(|l| now.saturating_sub(l.heard) < SILENCE_US)?;
        let period = last.period_ns as u64;
        let vsync = |n: u64| (last.time_us as i64 + self.offset) as u64 + n * period / 1000;
        // Vsyncs since the last report, then the first one whose start isn't over.
        let mut n = now.saturating_sub(vsync(0)) * 1000 / period;
        if now > vsync(n) + self.delay as u64 + period / 8000 {
            n += 1;
        }
        let mut seq = last.seq.wrapping_add(n as u32);
        if let Some(begun) = self.begun
            && seq.wrapping_sub(begun) as i32 <= 0
        {
            n += begun.wrapping_sub(seq) as u64 + 1;
            seq = begun.wrapping_add(1);
        }
        self.begun = Some(seq);
        Some(Start { at_us: (vsync(n) + self.delay as u64).max(now), seq })
    }
}
