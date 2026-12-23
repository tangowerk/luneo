//! What the camera saw, without the camera: finds both screens in its picture and the moment each of them lights up.
//!
//! Finer than the camera's frames: a flat screen stays lit, so the brightness of the first frame says how long of it there
//! was light. A tube flashes once per field; its light is where its centre is in the frames, and the mean of many changes
//! does the rest, as its fields don't keep step with the camera.

/// Cells per line and column the picture is reduced to.
pub const GRID: (usize, usize) = (80, 60);

/// A camera frame, reduced.
#[derive(Clone)]
pub struct Frame {
    /// CLOCK_MONOTONIC, us.
    pub at: i64,
    /// The driver's number: one is missing when a frame was lost.
    pub number: u32,
    /// Mean brightness per cell.
    pub cells: Vec<f32>,
}

/// Which patches are lit.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Lit {
    None,
    Monitor,
    Tv,
}

/// While aiming the screens light up in turns, dark in between; this long each, us.
pub const SLOT: i64 = 300_000;
pub const SLOTS: [Lit; 4] = [Lit::Monitor, Lit::None, Lit::Tv, Lit::None];
/// The change is on both screens after this long at the latest.
const SETTLED: i64 = 130_000;

/// Which slot `t` after the start of aiming is in, if the screens show it by then.
fn slot(t: i64) -> Option<Lit> {
    (t >= 0 && t % SLOT >= SETTLED).then(|| SLOTS[(t / SLOT) as usize % SLOTS.len()])
}

/// The cells of the camera picture a screen's patch is in.
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub cells: Vec<usize>,
    /// Of its own change, how much the other screen's light makes here (a reflection).
    pub stray: f32,
}

impl Region {
    /// Left, top, right, bottom in cells.
    pub fn bounds(&self) -> [usize; 4] {
        let (x, y) = (self.cells.iter().map(|c| c % GRID.0), self.cells.iter().map(|c| c / GRID.0));
        [x.clone().min().unwrap_or(0), y.clone().min().unwrap_or(0), x.max().unwrap_or(0) + 1, y.max().unwrap_or(0) + 1]
    }

    fn light(&self, f: &Frame) -> f32 {
        self.cells.iter().map(|&c| f.cells[c]).sum::<f32>() / self.cells.len() as f32
    }
}

/// Smallest change of a cell that counts, of 255.
const LEAST: f32 = 6.0;

/// Finds the monitor's and the TV set's patch in the frames since aiming started at `start`.
pub fn find(frames: &[Frame], start: i64) -> [Option<Region>; 2] {
    let n = GRID.0 * GRID.1;
    let mut sums = [vec![0f32; n], vec![0f32; n], vec![0f32; n]];
    let mut count = [0f32; 3];
    for f in frames {
        let i = match slot(f.at - start) {
            Some(Lit::None) => 0,
            Some(Lit::Monitor) => 1,
            Some(Lit::Tv) => 2,
            None => continue,
        };
        count[i] += 1.0;
        sums[i].iter_mut().zip(&f.cells).for_each(|(s, c)| *s += c);
    }
    if count.contains(&0.0) {
        return [None, None];
    }
    let change = |i: usize| -> Vec<f32> { (0..n).map(|c| sums[i][c] / count[i] - sums[0][c] / count[0]).collect() };
    let (monitor, tv) = (change(1), change(2));
    let region = |own: &[f32], other: &[f32]| {
        // Not the very brightest cell: that may be noise.
        let mut sorted = own.to_vec();
        sorted.sort_unstable_by(|a, b| b.total_cmp(a));
        let top = sorted[4];
        let cells: Vec<usize> = (0..n).filter(|&c| own[c] > LEAST && own[c] > top * 0.5 && own[c] > other[c] * 2.0).collect();
        let sum = |v: &[f32]| cells.iter().map(|&c| v[c]).sum::<f32>();
        (cells.len() >= 4).then(|| Region { stray: (sum(other) / sum(own)).max(0.0), cells: cells.clone() })
    };
    [region(&monitor, &tv), region(&tv, &monitor)]
}

/// Before a change this much is looked at for the dark, and after it for the light, us.
pub const BEFORE: i64 = 60_000;
pub const AFTER: i64 = 220_000;
/// The light of a tube's field has begun and not ended while there is this part of it.
const RISEN: f32 = 0.15;
/// No field's light on a patch lasts longer, us.
const FIELD: i64 = 10_000;
/// Values from here on say nothing about how much brighter it is.
const FULL: f32 = 240.0;

/// The time between two frames and the frames with times on a straight line. A USB camera's stamps may come in steps (4 ms
/// at 200 pictures per second: 4, 4, 4, 8 …) although the pictures are evenly spaced.
fn straightened(frames: &[Frame]) -> Result<(f64, Vec<(i64, &Frame)>), &'static str> {
    if frames.len() < 13 {
        return Err("too few camera frames");
    }
    if frames.windows(2).any(|w| w[1].number.wrapping_sub(w[0].number) != 1) {
        return Err("the camera lost a frame");
    }
    let middle = (frames.len() - 1) as f64 / 2.0;
    let first = frames[0].at;
    let mean = frames.iter().map(|f| (f.at - first) as f64).sum::<f64>() / frames.len() as f64;
    let (mut up, mut down) = (0.0, 0.0);
    for (i, f) in frames.iter().enumerate() {
        let x = i as f64 - middle;
        up += x * ((f.at - first) as f64 - mean);
        down += x * x;
    }
    let period = up / down;
    let at = |i: usize| first + (mean + (i as f64 - middle) * period).round() as i64;
    Ok((period, frames.iter().enumerate().map(|(i, f)| (at(i), f)).collect()))
}

/// When both screens lit up after the change at `event`, us after it: monitor, TV set.
pub fn rise(frames: &[Frame], regions: [&Region; 2], event: i64) -> Result<[f64; 2], &'static str> {
    let (period, frames) = straightened(frames)?;
    let of = |from: i64, to: i64| frames.iter().filter(move |f| f.0 >= event + from && f.0 < event + to);
    let mut out = [0.0; 2];
    for (region, out) in regions.iter().zip(&mut out) {
        let mut dark: Vec<f32> = of(-BEFORE, 0).map(|f| region.light(f.1)).collect();
        if dark.is_empty() {
            return Err("too few camera frames");
        }
        dark.sort_unstable_by(f32::total_cmp);
        let dark = dark[dark.len() / 2];
        let curve: Vec<(i64, f32)> = of(0, AFTER).map(|f| (f.0 - event, region.light(f.1) - dark)).collect();
        let mut lit: Vec<f32> = curve.iter().filter(|c| c.0 >= AFTER / 2).map(|c| c.1).collect();
        if lit.len() < 6 {
            return Err("too few camera frames");
        }
        lit.sort_unstable_by(f32::total_cmp);
        let top = lit[lit.len() * 9 / 10];
        if top < LEAST {
            return Err("a screen is out of the picture");
        }
        let half = period / 2.0;
        *out = if lit[lit.len() / 10] > top * 0.6 {
            // Lit all the time: what is missing of the light is the time before it came.
            let all = lit[lit.len() / 2];
            let missing: f64 = curve.iter().filter(|c| c.0 < AFTER / 2).map(|c| 1.0 - (c.1 / all).clamp(0.0, 1.0) as f64).sum();
            curve[0].0 as f64 - period + missing * period
        } else {
            let first = curve.iter().position(|c| c.1 > top * RISEN).ok_or("a screen is out of the picture")?;
            let flash = || curve[first..].iter().take_while(|c| c.0 < curve[first].0 + FIELD && c.1 > top * RISEN);
            flash().map(|c| c.0 as f64 * c.1 as f64).sum::<f64>() / flash().map(|c| c.1 as f64).sum::<f64>() - half
        };
    }
    Ok(out)
}

/// Whether a region is so bright that the camera can't tell how bright; `frames` with both screens lit.
pub fn too_bright(frames: &[Frame], region: &Region) -> bool {
    frames.iter().any(|f| region.cells.iter().filter(|c| f.cells[**c] > FULL).count() * 4 > region.cells.len())
}

/// All changes so far, in ms.
#[derive(Default, Clone)]
pub struct Results {
    pub list: Vec<[f64; 2]>,
}

#[derive(Clone, Copy, Debug)]
pub struct Summary {
    /// How much later the TV set is.
    pub lag: f64,
    /// 95 % of repeated measurements are this near.
    pub within: f64,
    pub least: f64,
    pub most: f64,
    /// From the application's change to the light: monitor, TV set. The camera's own delay is in both.
    pub total: [f64; 2],
    pub count: usize,
}

impl Results {
    pub fn summary(&self) -> Option<Summary> {
        let mut lags: Vec<f64> = self.list.iter().map(|r| r[1] - r[0]).collect();
        lags.sort_unstable_by(f64::total_cmp);
        let middle = *lags.get(lags.len() / 2)?;
        // A change something came in between of.
        let good: Vec<&[f64; 2]> = self.list.iter().filter(|r| (r[1] - r[0] - middle).abs() < 40.0).collect();
        let n = good.len() as f64;
        let mean = |f: &dyn Fn(&[f64; 2]) -> f64| good.iter().map(|r| f(r)).sum::<f64>() / n;
        let lag = mean(&|r| r[1] - r[0]);
        let spread = (mean(&|r| (r[1] - r[0] - lag).powi(2)) * n / (n - 1.0).max(1.0)).sqrt();
        let each = || good.iter().map(|r| r[1] - r[0]);
        Some(Summary {
            lag,
            within: 1.96 * spread / n.sqrt(),
            least: each().fold(f64::MAX, f64::min),
            most: each().fold(f64::MIN, f64::max),
            total: [mean(&|r| r[0]), mean(&|r| r[1])],
            count: good.len(),
        })
    }
}

/// Screens and a camera made of numbers: for tests and `--simulate`.
pub struct Simulation {
    /// Latency of the monitor and the TV set, us.
    pub latency: [i64; 2],
    /// Between camera frames, us.
    pub period: i64,
    pub noise: u32,
}

impl Simulation {
    /// The picture of the frame whose exposure ends at `at`. `lit(screen, t)`: whether the application had the patch lit.
    pub fn frame(&mut self, at: i64, lit: impl Fn(usize, i64) -> bool) -> Frame {
        // Exposed four fifths of the time. The monitor is lit all the time, the tube 4 ms per field of 16.7 ms.
        let steps = 16;
        let mut light = [0f32; 2];
        for i in 0..steps {
            let t = at - self.period * 4 / 5 * i / steps;
            // The monitor renews its picture every 8.3 ms.
            let shown = t - self.latency[0] - (t.rem_euclid(8333) - 4167);
            light[0] += lit(0, shown) as u8 as f32;
            let field = t.rem_euclid(16683);
            // The change is in the middle of the flash.
            let shown = t - self.latency[1] - (field - 8342) + 2000;
            light[1] += (field < 4000 && lit(1, shown)) as u8 as f32 * 3.0;
        }
        let mut cells = vec![0f32; GRID.0 * GRID.1];
        for (i, c) in cells.iter_mut().enumerate() {
            let (x, y) = (i % GRID.0, i / GRID.0);
            self.noise = self.noise.wrapping_mul(1664525).wrapping_add(1013904223);
            *c = 20.0 + (self.noise >> 24) as f32 / 100.0;
            // The monitor on the left, the smaller TV set on the right, and a reflection of the monitor in it.
            if (8..34).contains(&x) && (18..34).contains(&y) {
                *c += 150.0 * light[0] / steps as f32;
            } else if (54..68).contains(&x) && (30..40).contains(&y) {
                *c += 60.0 * light[1] / steps as f32 + 4.0 * light[0] / steps as f32;
            }
        }
        Frame { at, number: (at / self.period) as u32, cells }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(sim: &mut Simulation, from: i64, to: i64, lit: impl Fn(usize, i64) -> bool) -> Vec<Frame> {
        (from / sim.period..to / sim.period).map(|i| sim.frame(i * sim.period, &lit)).collect()
    }

    fn aim(t: i64) -> Lit {
        if t < 0 { Lit::None } else { SLOTS[(t / SLOT) as usize % 4] }
    }

    #[test]
    fn finds_both_screens() {
        let mut sim = Simulation { latency: [15_000, 40_000], period: 8333, noise: 1 };
        let seen = frames(&mut sim, 0, 2 * 4 * SLOT, |s, t| aim(t) == [Lit::Monitor, Lit::Tv][s]);
        let [monitor, tv] = find(&seen, 0);
        let (monitor, tv) = (monitor.unwrap(), tv.unwrap());
        assert_eq!((monitor.bounds(), tv.bounds()), ([8, 18, 34, 34], [54, 30, 68, 40]));
        assert!(monitor.stray < 0.02 && tv.stray > 0.05, "{} {}", monitor.stray, tv.stray);
        // Only one of them in the picture, or none.
        let seen = frames(&mut sim, 0, 2 * 4 * SLOT, |s, t| s == 0 && aim(t) == Lit::Monitor);
        let [monitor, tv] = find(&seen, 0);
        assert!(monitor.is_some() && tv.is_none());
        let seen = frames(&mut sim, 0, 2 * 4 * SLOT, |_, _| false);
        assert_eq!(find(&seen, 0), [None, None]);
    }

    #[test]
    fn lag_finer_than_a_camera_frame() {
        // 8333: the camera keeps step with the monitor, nothing is averaged.
        for (latency, period) in [([15_000, 32_000], 8333), ([15_000, 32_000], 8391), ([12_000, 15_000], 5000), ([30_000, 20_000], 8333)] {
            let mut sim = Simulation { latency, period, noise: 7 };
            let seen = frames(&mut sim, 0, 2 * 4 * SLOT, |s, t| aim(t) == [Lit::Monitor, Lit::Tv][s]);
            let [Some(monitor), Some(tv)] = find(&seen, 0) else { panic!("not found") };
            let (mut results, mut at, mut random) = (Results::default(), 5_000_000i64, 99u32);
            for _ in 0..150 {
                random = random.wrapping_mul(1664525).wrapping_add(1013904223);
                at += 600_000 + (random >> 8) as i64 % 200_000;
                let seen = frames(&mut sim, at - 100_000, at + 300_000, |_, t| t >= at && t < at + 250_000);
                results.list.push(rise(&seen, [&monitor, &tv], at).unwrap().map(|v| v / 1000.0));
            }
            let s = results.summary().unwrap();
            let want = (latency[1] - latency[0]) as f64 / 1000.0;
            eprintln!("{want}: {:.1} ± {:.1}", s.lag, s.within);
            assert!((s.lag - want).abs() < 2.0 && s.within < 1.5 && s.count == 150, "{want}: {s:?}");
        }
    }

    #[test]
    fn stamps_in_steps() {
        // 200 pictures per second, stamped by a clock of 4 ms.
        let mut sim = Simulation { latency: [15_000, 32_000], period: 5000, noise: 7 };
        let mut stamped = |from: i64, to: i64, lit: &dyn Fn(usize, i64) -> bool| {
            let mut seen = frames(&mut sim, from, to, lit);
            seen.iter_mut().for_each(|f| f.at = f.at / 4000 * 4000);
            seen
        };
        let seen = stamped(0, 2 * 4 * SLOT, &|s, t| aim(t) == [Lit::Monitor, Lit::Tv][s]);
        let [Some(monitor), Some(tv)] = find(&seen, 0) else { panic!("not found") };
        let mut results = Results::default();
        for i in 1..100 {
            let at = i * 703_700;
            let seen = stamped(at - BEFORE, at + AFTER, &|_, t| t >= at);
            results.list.push(rise(&seen, [&monitor, &tv], at).unwrap().map(|v| v / 1000.0));
        }
        let s = results.summary().unwrap();
        assert!((s.lag - 17.0).abs() < 2.0 && s.within < 1.5, "{s:?}");
    }

    #[test]
    fn bad_changes_are_told() {
        let mut sim = Simulation { latency: [15_000, 32_000], period: 8333, noise: 7 };
        let seen = frames(&mut sim, 0, 2 * 4 * SLOT, |s, t| aim(t) == [Lit::Monitor, Lit::Tv][s]);
        let [Some(monitor), Some(tv)] = find(&seen, 0) else { panic!("not found") };
        let regions = [&monitor, &tv];
        let mut seen = frames(&mut sim, 900_000, 1_300_000, |s, t| s == 0 && t >= 1_000_000);
        assert_eq!(rise(&seen, regions, 1_000_000), Err("a screen is out of the picture"));
        seen.remove(20);
        assert_eq!(rise(&seen, regions, 1_000_000), Err("the camera lost a frame"));
        assert_eq!(rise(&seen[..5], regions, 1_000_000), Err("too few camera frames"));
        assert!(!too_bright(&seen, &monitor));
        seen.iter_mut().for_each(|f| f.cells.iter_mut().for_each(|c| *c *= 1.6));
        assert!(too_bright(&seen, &monitor) && !too_bright(&seen, &tv));
        assert!(Results::default().summary().is_none());
    }
}
