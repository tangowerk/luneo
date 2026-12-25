//! The camera: which part of the world an output shows.
//!
//! The output's position in the space *is* the camera: windows stay where they lie in the world, the output is
//! put over the view it shows. It jumps (no flights, no zoomed-out map since the stage, B-199).

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// World point in the middle of the work area.
    pub x: f64,
    pub y: f64,
}

pub struct Camera {
    pub view: View,
}

/// Cubic ease out: fast start, soft landing (windows opening, sliding).
pub fn ease_out(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

impl Camera {
    pub fn new() -> Camera {
        Camera { view: View { x: 0.0, y: 0.0 } }
    }

    pub fn set(&mut self, to: View) {
        self.view = to;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_out_ends_at_one() {
        let mut last = 0.0;
        for i in 0..=100 {
            let e = ease_out(i as f64 / 100.0);
            assert!(e >= last);
            last = e;
        }
        assert!((ease_out(1.0) - 1.0).abs() < 1e-9);
    }
}
