//! Geometry of the picture on a tube, per mode of a `[[beam]]`: where it is, how large, and its sides.

use serde::{Deserialize, Serialize};

/// `[beam.geometry.<mode>]`. The rest of the TV's picture stays black; inside, a pixel is a pixel unless the sides are bent.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BeamGeometry {
    /// The part of the mode's picture that is used: [left, top, width, height] in pixels. All zero: everything.
    pub area: [u16; 4],
    /// The next four move the ends of the lines, in pixels at the picture's corners. Pincushion: narrower above and
    /// below (negative: in the middle).
    pub pincushion: f32,
    /// Narrower above (negative: below).
    pub trapezoid: f32,
    /// Above to the left, below to the right.
    pub slant: f32,
    /// Above and below to the right, the middle to the left.
    pub bow: f32,
}

/// `flicker_filter`: mixes every line with its neighbours in interlaced modes, where a line lights up only every other
/// field and thin ones flicker. Fullscreen games have their own setting, `game_filter`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flicker {
    #[default]
    Off,
    /// Half the flicker, sharper.
    Light,
    /// Both fields are equally bright: a thin line doesn't flicker at all.
    Strong,
}

impl Flicker {
    /// What a line keeps and what it takes of each neighbour, in eighths.
    pub fn weights(self) -> Option<(u32, u32)> {
        match self {
            Flicker::Off => None,
            Flicker::Light => Some((6, 1)),
            Flicker::Strong => Some((4, 2)),
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Flicker::default()
    }
}

/// Smallest area: a TV picture nobody can use any more is a mistake.
pub const MIN_AREA: [u16; 2] = [320, 200];
/// Largest bend of a side.
pub const MAX_BEND: f32 = 40.0;

impl BeamGeometry {
    /// The area within a picture of `w`×`h`; all of it when it doesn't fit.
    pub fn area_in(&self, w: usize, h: usize) -> [usize; 4] {
        let [x, y, aw, ah] = self.area.map(usize::from);
        if aw == 0 || ah == 0 || x + aw > w || y + ah > h { [0, 0, w, h] } else { [x, y, aw, ah] }
    }

    pub fn bends(&self) -> bool {
        [self.pincushion, self.trapezoid, self.slant, self.bow].iter().any(|v| *v != 0.0)
    }

    /// Both ends of every line of a picture of `w`×`h`, all within 0 … `w`; the widest places touch the edges.
    pub fn sides(&self, w: usize, h: usize) -> Vec<(f32, f32)> {
        let raw = |y: usize| {
            let t = (2 * y + 1) as f32 / h as f32 - 1.0;
            let narrow = self.pincushion * t * t - self.trapezoid * t;
            let along = self.slant * t + self.bow * t * t;
            (narrow + along, along - narrow)
        };
        let left = (0..h).map(|y| raw(y).0).fold(f32::INFINITY, f32::min);
        let right = (0..h).map(|y| raw(y).1).fold(f32::NEG_INFINITY, f32::max);
        (0..h).map(raw).map(|(l, r)| (l - left, w as f32 + r - right)).collect()
    }

    pub fn check(&self) -> Result<(), String> {
        let [_, _, w, h] = self.area;
        if self.area != [0; 4] && (w < MIN_AREA[0] || h < MIN_AREA[1]) {
            return Err(format!("area {w}x{h} is smaller than {}x{}", MIN_AREA[0], MIN_AREA[1]));
        }
        for v in [self.pincushion, self.trapezoid, self.slant, self.bow] {
            if !(v.is_finite() && v.abs() <= MAX_BEND) {
                return Err(format!("{v} is outside -{MAX_BEND} … {MAX_BEND}"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sides_stay_inside() {
        let g = |pincushion, trapezoid, slant, bow| BeamGeometry { pincushion, trapezoid, slant, bow, ..Default::default() };
        for g in [g(10.0, 0.0, 0.0, 0.0), g(-10.0, 4.0, 3.0, -8.0), g(0.0, -40.0, 40.0, 40.0)] {
            let s = g.sides(640, 480);
            let min = s.iter().map(|s| s.0).fold(f32::MAX, f32::min);
            let max = s.iter().map(|s| s.1).fold(0.0, f32::max);
            assert!(min.abs() < 0.01 && (max - 640.0).abs() < 0.01 && s.iter().all(|s| s.0 < s.1), "{g:?} {min} {max}");
        }
        let pin = g(10.0, 0.0, 0.0, 0.0).sides(640, 480);
        assert!(pin[0].0 > 9.8 && pin[479].0 > 9.8 && pin[240].0 < 0.1 && pin[0].1 < 630.2);
        let above = g(0.0, 10.0, 0.0, 0.0).sides(640, 480);
        assert!(above[0].0 > 19.0 && above[479].0 < 0.1);
        let slant = g(0.0, 0.0, 5.0, 0.0).sides(640, 480);
        assert!(slant[0].0 < 0.1 && slant[479].0 > 9.8 && slant[479].1 > 639.9 && slant[0].1 < 630.1);
    }

    #[test]
    fn area() {
        let g = |area| BeamGeometry { area, ..Default::default() };
        assert_eq!(g([0; 4]).area_in(720, 480), [0, 0, 720, 480]);
        assert_eq!(g([50, 10, 660, 460]).area_in(720, 480), [50, 10, 660, 460]);
        assert_eq!(g([50, 10, 700, 460]).area_in(720, 480), [0, 0, 720, 480]);
        assert!(g([0, 0, 100, 460]).check().is_err() && g([0; 4]).check().is_ok());
        assert!(BeamGeometry { bow: f32::NAN, ..Default::default() }.check().is_err());
    }
}
