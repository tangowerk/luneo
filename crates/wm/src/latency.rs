//! Latency as a feature (B-197 step 2): how long the person waits, always counted.
//! - Input → screen: a key press, button press or scroll stamps the time (the oldest one not yet
//!   answered). The first commit of the client that got it answers it; the next frame queued after
//!   that carries it, and its page flip (the hardware's time) ends it. Nested and headless have no
//!   page flip: the frame's submit ends it.
//! - Late frames (a frame rendered right at the last vblank that missed the next one), frames,
//!   hold timeouts (B-195: a window shown in an old size for the full hold), bind round trips.
//! - Kept in memory only: 60 one-second and 60 one-minute buckets, per app per minute. Work is
//!   done at the input, commit and page flip that happen anyway: no timer, nothing when idle.
//! - luneod asks for it (get_latency, v26) while its HUD or tile shows it.

use std::time::Duration;

use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Clock, Monotonic};

/// Upper bounds (µs) of the histogram bins (the last one takes the rest).
const BINS: [u32; 11] = [4_000, 8_000, 12_000, 16_000, 20_000, 25_000, 33_000, 50_000, 100_000, 250_000, 1_000_000];
/// A sample longer than this isn't a wait for the screen (the client was busy, a dialog, a sleep).
const MAX_SAMPLE: Duration = Duration::from_secs(2);
/// Answers per app kept in the per-minute list (the worst apps of the hour).
const APPS_PER_MIN: usize = 16;

pub fn now() -> Duration {
    Clock::<Monotonic>::new().now().into()
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Bucket {
    /// Second or minute since the clock's start (which bucket of the ring this is).
    pub idx: u64,
    pub n: u32,
    pub sum_us: u64,
    pub max_us: u32,
    pub hist: [u32; BINS.len() + 1],
    pub frames: u32,
    pub late: u32,
    pub holds: u32,
    pub binds: u32,
    pub bind_max_us: u32,
}

impl Bucket {
    /// The median from the histogram: the upper bound of the bin it falls in (µs).
    pub fn p50_us(&self) -> u32 {
        if self.n == 0 {
            return 0;
        }
        let half = self.n.div_ceil(2);
        let mut seen = 0;
        for (i, c) in self.hist.iter().enumerate() {
            seen += c;
            if seen >= half {
                return BINS.get(i).copied().unwrap_or(self.max_us).min(self.max_us);
            }
        }
        self.max_us
    }
}

struct Ring {
    unit: u64,
    b: [Bucket; 60],
}

impl Ring {
    fn new(unit: u64) -> Ring {
        Ring { unit, b: [Bucket { idx: u64::MAX, ..Default::default() }; 60] }
    }

    fn at(&mut self, t: Duration) -> &mut Bucket {
        let idx = t.as_secs() / self.unit;
        let b = &mut self.b[(idx % 60) as usize];
        if b.idx != idx {
            *b = Bucket { idx, ..Default::default() };
        }
        b
    }

    /// The last 60 buckets up to `t`, oldest first (empty ones for units without anything).
    fn last(&self, t: Duration) -> Vec<Bucket> {
        let end = t.as_secs() / self.unit;
        (end.saturating_sub(59)..=end)
            .map(|i| {
                let b = self.b[(i % 60) as usize];
                if b.idx == i { b } else { Bucket { idx: i, ..Default::default() } }
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppMin {
    pub min: u64,
    pub app: String,
    pub n: u32,
    pub sum_us: u64,
    pub max_us: u32,
    pub holds: u32,
}

/// A waiting input: when, and which client it went to.
struct Pending {
    at: Duration,
    client: ClientId,
}

/// An input its client answered: it rides on the next frame.
#[derive(Clone, Debug)]
pub struct Answered {
    pub at: Duration,
    pub app: String,
}

pub struct Latency {
    pending: Option<Pending>,
    answered: Option<Answered>,
    secs: Ring,
    mins: Ring,
    apps: Vec<AppMin>,
    last: Option<(u32, String)>,
}

impl Default for Latency {
    fn default() -> Latency {
        Latency { pending: None, answered: None, secs: Ring::new(1), mins: Ring::new(60), apps: Vec::new(), last: None }
    }
}

impl Latency {
    /// A press (key, button, scroll) went to `client`: the oldest unanswered one stays.
    pub fn input(&mut self, client: Option<ClientId>) {
        if let (None, Some(client)) = (&self.pending, client) {
            self.pending = Some(Pending { at: now(), client });
        }
    }

    /// A surface committed: if its client has a waiting input, that input is answered.
    pub fn committed(&mut self, surface: &WlSurface, app: impl FnOnce() -> String) {
        let Some(p) = &self.pending else { return };
        if surface.client().is_none_or(|c| c.id() != p.client) {
            return;
        }
        let at = p.at;
        self.pending = None;
        // A newer answer waits behind an older one not yet on screen: the older counts.
        if self.answered.is_none() {
            self.answered = Some(Answered { at, app: app() });
        }
    }

    /// A frame was queued: it carries the answered input (if any).
    pub fn take_answered(&mut self) -> Option<Answered> {
        self.answered.take()
    }

    /// The frame with an answer reached the screen at `shown` (monotonic).
    pub fn shown(&mut self, a: Answered, shown: Duration) {
        let Some(d) = shown.checked_sub(a.at).filter(|d| *d <= MAX_SAMPLE) else { return };
        let us = d.as_micros() as u32;
        let bin = BINS.iter().position(|b| us <= *b).unwrap_or(BINS.len());
        for b in [self.secs.at(shown), self.mins.at(shown)] {
            b.n += 1;
            b.sum_us += us as u64;
            b.max_us = b.max_us.max(us);
            b.hist[bin] += 1;
        }
        let e = self.app_min(shown, &a.app);
        e.n += 1;
        e.sum_us += us as u64;
        e.max_us = e.max_us.max(us);
        self.last = Some((us, a.app));
    }

    /// A frame reached the screen; `late`: it missed its vblank.
    pub fn frame(&mut self, late: bool) {
        let t = now();
        for b in [self.secs.at(t), self.mins.at(t)] {
            b.frames += 1;
            b.late += late as u32;
        }
    }

    /// A window of `app` was shown in an old size for the whole hold (B-195).
    pub fn hold_timeout(&mut self, app: &str) {
        let t = now();
        for b in [self.secs.at(t), self.mins.at(t)] {
            b.holds += 1;
        }
        self.app_min(t, app).holds += 1;
    }

    /// A bind's request came back from luneod after `d`.
    pub fn bind(&mut self, d: Duration) {
        let t = now();
        let us = d.as_micros().min(u32::MAX as u128) as u32;
        for b in [self.secs.at(t), self.mins.at(t)] {
            b.binds += 1;
            b.bind_max_us = b.bind_max_us.max(us);
        }
    }

    fn app_min(&mut self, t: Duration, app: &str) -> &mut AppMin {
        let min = t.as_secs() / 60;
        self.apps.retain(|a| a.min + 60 > min);
        let i = match self.apps.iter().position(|a| a.min == min && a.app == app) {
            Some(i) => i,
            None => {
                // A minute keeps its worst apps (a flood of app ids can't grow it).
                if self.apps.iter().filter(|a| a.min == min).count() >= APPS_PER_MIN {
                    if let Some(i) = self.apps.iter().enumerate().filter(|(_, a)| a.min == min).min_by_key(|(_, a)| (a.max_us, a.holds)).map(|(i, _)| i) {
                        self.apps.remove(i);
                    }
                }
                self.apps.push(AppMin { min, app: app.to_string(), n: 0, sum_us: 0, max_us: 0, holds: 0 });
                self.apps.len() - 1
            }
        };
        &mut self.apps[i]
    }

    /// The worst apps of the last hour, by their worst wait, then hold timeouts.
    pub fn worst_apps(&self, t: Duration, count: usize) -> Vec<AppMin> {
        let min = t.as_secs() / 60;
        let mut sum: Vec<AppMin> = Vec::new();
        for a in self.apps.iter().filter(|a| a.min + 60 > min) {
            match sum.iter_mut().find(|s| s.app == a.app) {
                Some(s) => {
                    s.n += a.n;
                    s.sum_us += a.sum_us;
                    s.max_us = s.max_us.max(a.max_us);
                    s.holds += a.holds;
                }
                None => sum.push(a.clone()),
            }
        }
        sum.sort_by_key(|s| std::cmp::Reverse((s.max_us, s.holds)));
        sum.truncate(count);
        sum
    }

    /// The report for luneod: section 0 the last 60 seconds, 1 the last 60 minutes, 2 the worst
    /// apps of the hour and the last answer. Compact JSON well under a Wayland message (4 KiB):
    /// a bucket is [n, avg, p50, max, frames, late, holds, binds, bind max], times in 0.1 ms.
    pub fn report(&self, section: u32) -> String {
        self.report_at(section, now())
    }

    fn report_at(&self, section: u32, t: Duration) -> String {
        let d = |us: u64| us.div_ceil(100);
        let bucket = |b: &Bucket| {
            let avg = if b.n > 0 { b.sum_us / b.n as u64 } else { 0 };
            format!(
                "[{},{},{},{},{},{},{},{},{}]",
                b.n,
                d(avg),
                d(b.p50_us() as u64),
                d(b.max_us as u64),
                b.frames,
                b.late,
                b.holds,
                b.binds,
                d(b.bind_max_us as u64)
            )
        };
        match section {
            0 | 1 => {
                let ring = if section == 0 { &self.secs } else { &self.mins };
                let v: Vec<String> = ring.last(t).iter().map(bucket).collect();
                format!("{{\"unit\":{},\"b\":[{}]}}", ring.unit, v.join(","))
            }
            _ => {
                let apps: Vec<String> = self
                    .worst_apps(t, 8)
                    .iter()
                    .map(|a| {
                        let avg = if a.n > 0 { a.sum_us / a.n as u64 } else { 0 };
                        format!("[{},{},{},{},{}]", json_str(&a.app), a.n, d(avg), d(a.max_us as u64), a.holds)
                    })
                    .collect();
                let last = match &self.last {
                    Some((us, app)) => format!("[{},{}]", d(*us as u64), json_str(app)),
                    None => "null".into(),
                };
                format!("{{\"apps\":[{}],\"last\":{last}}}", apps.join(","))
            }
        }
    }
}

/// A JSON string (app ids are short; cut at 64 chars so a report stays small).
fn json_str(s: &str) -> String {
    let s: String = s.chars().take(64).collect();
    serde_json_escape(&s)
}

fn serde_json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(l: &mut Latency, at_ms: u64, took_ms: u64, app: &str) {
        let at = Duration::from_millis(at_ms);
        l.shown(Answered { at, app: app.into() }, at + Duration::from_millis(took_ms));
    }

    #[test]
    fn samples_fill_buckets_and_apps() {
        let mut l = Latency::default();
        sample(&mut l, 10_000, 9, "foot");
        sample(&mut l, 10_100, 30, "guppy");
        sample(&mut l, 10_200, 11, "foot");
        let b = l.secs.b[10];
        assert_eq!((b.idx, b.n, b.max_us), (10, 3, 30_000));
        assert_eq!(b.p50_us(), 12_000);
        let w = l.worst_apps(Duration::from_secs(10), 8);
        assert_eq!(w[0].app, "guppy");
        assert_eq!((w[1].app.as_str(), w[1].n), ("foot", 2));
        // Too long to be a wait for the screen.
        sample(&mut l, 11_000, 5_000, "foot");
        assert_eq!(l.secs.b[11].n, 0);
    }

    #[test]
    fn rings_forget_old_units() {
        let mut r = Ring::new(1);
        r.at(Duration::from_secs(5)).n = 3;
        assert_eq!(r.at(Duration::from_secs(65)).n, 0);
        let last = r.last(Duration::from_secs(65));
        assert_eq!(last.len(), 60);
        assert!(last.iter().all(|b| b.n == 0));
    }

    #[test]
    fn report_stays_small() {
        let mut l = Latency::default();
        for s in 0..120 {
            sample(&mut l, s * 1000, 999, &format!("app-with-a-rather-long-name-{s}"));
        }
        for s in 0..3 {
            let r = l.report_at(s, Duration::from_secs(119));
            assert!(r.len() < 3500, "section {s}: {} bytes", r.len());
            assert!(serde_json::from_str::<serde_json::Value>(&r).is_ok(), "{r}");
        }
    }
}
