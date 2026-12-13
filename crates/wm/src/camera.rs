//! The camera: which part of the world the output shows, and flights between two places.
//!
//! The output's position in the space *is* the camera: windows stay where they lie in the world,
//! a flight moves the output over them frame by frame. Windows draw live the whole way (no
//! pictures as on Hyprland). `zoom` below 1 shows the map (more of the world, windows smaller).

use std::time::{Duration, Instant};

/// A short hop to a window of the same island, a flight to another island, the map opening or
/// closing (s).
pub const HOP: f64 = 0.30;
pub const FLY: f64 = 0.55;
pub const ZOOM: f64 = 0.36;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// World point in the middle of the work area.
    pub x: f64,
    pub y: f64,
    /// 1: windows at their size; the map shows the world smaller.
    pub zoom: f64,
}

pub struct Flight {
    pub from: View,
    pub to: View,
    t0: Instant,
    dur: f64,
    pub frames: u32,
    last_frame: Option<Instant>,
    pub max_gap: Duration,
}

pub struct Camera {
    pub view: View,
    pub flight: Option<Flight>,
}

/// Cubic ease in and out.
pub fn ease(t: f64) -> f64 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

impl Camera {
    pub fn new() -> Camera {
        Camera { view: View { x: 0.0, y: 0.0, zoom: 1.0 }, flight: None }
    }

    /// Flies to `to` in `dur` seconds (from wherever the camera is now, also mid-flight).
    /// Returns false when the camera is there already.
    pub fn fly(&mut self, to: View, dur: f64) -> bool {
        let target = self.flight.as_ref().map_or(self.view, |f| f.to);
        if self.flight.is_none() && close(self.view, to) {
            self.view = to;
            return false;
        }
        if self.flight.is_some() && close(target, to) {
            return true;
        }
        let (frames, max_gap) = self.flight.as_ref().map_or((0, Duration::ZERO), |f| (f.frames, f.max_gap));
        self.flight =
            Some(Flight { from: self.view, to, t0: Instant::now(), dur, frames, last_frame: None, max_gap });
        true
    }

    /// Jumps without a flight.
    pub fn set(&mut self, to: View) {
        self.flight = None;
        self.view = to;
    }

    /// Where the camera is at `now` (call once per drawn frame). Returns the finished flight
    /// when it landed with this frame.
    pub fn tick(&mut self, now: Instant) -> Option<Flight> {
        let f = self.flight.as_mut()?;
        if let Some(l) = f.last_frame {
            f.max_gap = f.max_gap.max(now.duration_since(l));
        }
        f.last_frame = Some(now);
        f.frames += 1;
        let t = (now.duration_since(f.t0).as_secs_f64() / f.dur).min(1.0);
        let e = ease(t);
        // Zoom moves in log space, so zooming in and out feel alike.
        let zoom = (lerp(f.from.zoom.ln(), f.to.zoom.ln(), e)).exp();
        self.view = View { x: lerp(f.from.x, f.to.x, e), y: lerp(f.from.y, f.to.y, e), zoom };
        if t >= 1.0 {
            self.view = f.to;
            return self.flight.take();
        }
        None
    }

    pub fn flying(&self) -> bool {
        self.flight.is_some()
    }

    /// Where the camera ends up.
    pub fn target(&self) -> View {
        self.flight.as_ref().map_or(self.view, |f| f.to)
    }
}

impl Flight {
    pub fn elapsed(&self) -> Duration {
        self.t0.elapsed()
    }
}

fn close(a: View, b: View) -> bool {
    (a.x - b.x).abs() < 0.5 && (a.y - b.y).abs() < 0.5 && (a.zoom - b.zoom).abs() < 1e-4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flight_lands_exactly() {
        let mut c = Camera::new();
        assert!(c.fly(View { x: 1000.0, y: -50.0, zoom: 1.0 }, 0.01));
        let t = Instant::now() + Duration::from_millis(20);
        let f = c.tick(t).expect("landed");
        assert_eq!(c.view, View { x: 1000.0, y: -50.0, zoom: 1.0 });
        assert_eq!(f.frames, 1);
        assert!(!c.flying());
    }

    #[test]
    fn no_flight_to_where_it_is() {
        let mut c = Camera::new();
        assert!(!c.fly(View { x: 0.2, y: 0.0, zoom: 1.0 }, 0.3));
        assert!(!c.flying());
    }

    #[test]
    fn ease_is_monotonic() {
        let mut last = 0.0;
        for i in 0..=100 {
            let e = ease(i as f64 / 100.0);
            assert!(e >= last);
            last = e;
        }
        assert!((ease(1.0) - 1.0).abs() < 1e-9);
    }
}
