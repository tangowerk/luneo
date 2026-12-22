//! When the sender should begin a frame: as late as possible, so that input gets on the screen soon, and early enough that
//! the frame is there at the vsync. Also bridges lost reports, as the receiver's clock can be predicted.

use crate::{Mode, Vsync};

/// How long the frames should lie ready before their vsync, for the bad moments of a network and a desktop.
pub const RESERVE_US: u32 = 1500;
/// Without a report for this long nothing can be said.
const SILENCE_US: u64 = 250_000;
/// Frames whose application time is remembered, and how many of them have to be in time.
const APPS: usize = 64;
const APPS_IN_TIME: usize = 52;
/// It counts what the application needed in all of the last so many rounds: a stutter passes.
const ROUNDS: usize = 4;
/// The start moves earlier by at most this much per frame: an application that runs in step with it stumbles over a jump.
const STEP_US: u32 = 500;
/// Changes of the application's time that don't move the start.
const APP_STEP: u32 = 500;
/// Frames looked at before the start moves later.
const WINDOW: u32 = 32;
/// The same after a frame was too close: enough to see what only happens now and then.
const LONG_WINDOW: u32 = 300;

pub struct Pacer {
    reserve: u32,
    last: Option<Last>,
    /// Sender's clock minus receiver's, by the report that took the shortest way.
    offset: i64,
    /// Latest start after the vsync if the application needed no time.
    delay: u32,
    /// How long applications took lately, and what is allowed for it.
    apps: [u32; APPS],
    app_count: usize,
    rounds: [u32; ROUNDS],
    app: u32,
    /// The start, on its way to `delay - app`.
    start: u32,
    begun: Option<u32>,
    sent: Option<(u32, u32)>,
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
        Self { reserve: reserve_us, last: None, offset: 0, delay: 0, apps: [0; APPS], app_count: 0, rounds: [0; ROUNDS], app: 0, start: 0, begun: None, sent: None, least: u32::MAX, seen: 0, window: WINDOW, settle: 0 }
    }

    /// Start of a frame after the vsync.
    pub fn delay_us(&self) -> u32 {
        self.start
    }

    /// The frame begun after vsync `seq` is on its way; the application had it ready `app_us` after its start. Reports count
    /// only for such frames. An application that is late now and then doesn't move the start, one that always needs
    /// its time does.
    pub fn sent(&mut self, seq: u32, app_us: u32) {
        self.sent = Some((seq, app_us));
        self.apps[self.app_count % APPS] = app_us;
        self.app_count += 1;
        if self.app_count.is_multiple_of(APPS) {
            let mut sorted = self.apps;
            sorted.sort_unstable();
            self.rounds[self.app_count / APPS % ROUNDS] = sorted[APPS_IN_TIME];
            let app = self.rounds.into_iter().min().unwrap_or(0);
            if app.abs_diff(self.app) > APP_STEP {
                self.app = app;
            }
        }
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

    fn target(&self) -> u32 {
        self.delay.saturating_sub(self.app)
    }

    fn adjust(&mut self, v: &Vsync) {
        // Only a frame sent for this vsync says something.
        let Some((_, app)) = self.sent.take_if(|(seq, _)| *seq == v.seq.wrapping_sub(1)) else { return };
        if self.settle > 0 {
            self.settle -= 1;
            return;
        }
        if self.start > self.target() {
            return; // still moving
        }
        let late = v.ready_us == 0;
        if late && app > self.app + APP_STEP {
            return; // the application's fault
        }
        // The reserve if the application had taken as long as allowed.
        let ready = (v.ready_us + app).saturating_sub(self.app.min(self.delay));
        if late || ready < self.reserve {
            let back = if late { self.reserve + v.period_ns / 8000 } else { self.reserve - ready };
            self.delay = self.delay.saturating_sub(back);
            (self.least, self.seen, self.settle) = (u32::MAX, 0, 3);
            self.window = LONG_WINDOW;
            return;
        }
        self.least = self.least.min(ready);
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
        self.start = self.target().max(self.start.saturating_sub(STEP_US));
        let period = last.period_ns as u64;
        let vsync = |n: u64| (last.time_us as i64 + self.offset) as u64 + n * period / 1000;
        // Vsyncs since the last report, then the first one whose start isn't over.
        let mut n = now.saturating_sub(vsync(0)) * 1000 / period;
        if now > vsync(n) + self.delay_us() as u64 + period / 8000 {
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
        Some(Start { at_us: (vsync(n) + self.delay_us() as u64).max(now), seq })
    }
}
