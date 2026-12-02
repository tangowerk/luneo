//! Glyph outlines for GPU vector text: quadratic curves in font units, split into horizontal
//! and vertical bands so the fragment shader only visits curves near the pixel.
//!
//! Layout in the glyph buffer (vec4 units), per glyph at `header`:
//!   [0] bbox x0, y0, x1, y1 (font units)      [1] bands nh, nv
//!   [2 .. 2+nh+nv) per band: (first curve vec4 index, curve count)
//!   curve entries, 2 vec4 each: (p1, p2), (p3, max along the ray), sorted by that max, descending.
//! Data is only ever appended, so frames in flight never see a change.

use std::collections::HashMap;

use cosmic_text::{FontSystem, fontdb};
use swash::scale::ScaleContext;
use swash::zeno::{Command, PathData};

#[derive(Clone, Copy)]
pub(crate) struct GlyphInfo {
    pub header: u32,
    /// Bounding box in font units (x0, y0, x1, y1).
    pub bbox: [f32; 4],
    pub upem: f32,
}

#[derive(Default)]
pub(crate) struct GlyphCache {
    map: HashMap<(fontdb::ID, u16, u16), Option<GlyphInfo>>,
    pub data: Vec<[f32; 4]>,
    ctx: ScaleContext,
}

type Quad = [[f32; 2]; 3];

impl GlyphCache {
    /// Returns the glyph's data, building it on first use (None for empty glyphs like space).
    pub fn get(&mut self, fonts: &mut FontSystem, font: fontdb::ID, glyph: u16, weight: fontdb::Weight) -> Option<GlyphInfo> {
        if let Some(v) = self.map.get(&(font, glyph, weight.0)) {
            return *v;
        }
        let v = self.build(fonts, font, glyph, weight);
        self.map.insert((font, glyph, weight.0), v);
        v
    }

    fn build(&mut self, fonts: &mut FontSystem, font: fontdb::ID, glyph: u16, weight: fontdb::Weight) -> Option<GlyphInfo> {
        let f = fonts.get_font(font, weight)?;
        let fr = f.as_swash();
        let upem = fr.metrics(&[]).units_per_em as f32;
        let mut b = self.ctx.builder(fr).size(0.0).hint(false);
        if let Some(var) = fr.variations().find_by_tag(swash::Tag::from_be_bytes(*b"wght")) {
            let w = (weight.0 as f32).clamp(var.min_value(), var.max_value());
            b = b.normalized_coords(fr.variations().normalized_coords([(swash::Tag::from_be_bytes(*b"wght"), w)]));
        }
        let outline = b.build().scale_outline(glyph)?;

        let quads = to_quads(&outline.path());
        if quads.is_empty() {
            return None;
        }
        let mut bbox = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for q in &quads {
            for p in q {
                bbox = [bbox[0].min(p[0]), bbox[1].min(p[1]), bbox[2].max(p[0]), bbox[3].max(p[1])];
            }
        }
        let n = (quads.len() / 6).clamp(1, 8);
        let (nh, nv) = (n, n);
        let header = self.data.len();
        self.data.push(bbox);
        self.data.push([nh as f32, nv as f32, 0.0, 0.0]);
        let bands_at = self.data.len();
        self.data.resize(bands_at + nh + nv, [0.0; 4]);

        // axis 1: horizontal bands (split along y, ray along x); axis 0: vertical bands.
        for (slot, axis, count) in [(0usize, 1usize, nh), (nh, 0usize, nv)] {
            let ray = 1 - axis;
            let (lo, hi) = (bbox[axis], bbox[axis + 2]);
            let step = (hi - lo) / count as f32;
            for i in 0..count {
                let (b0, b1) = (lo + step * i as f32, lo + step * (i + 1) as f32);
                let eps = step * 0.01;
                let mut sel: Vec<&Quad> = quads
                    .iter()
                    .filter(|q| {
                        let mn = q.iter().map(|p| p[axis]).fold(f32::MAX, f32::min);
                        let mx = q.iter().map(|p| p[axis]).fold(f32::MIN, f32::max);
                        mx >= b0 - eps && mn <= b1 + eps && mx > mn // flat along the band axis never crosses the ray
                    })
                    .collect();
                let max_of = |q: &Quad| q.iter().map(|p| p[ray]).fold(f32::MIN, f32::max);
                sel.sort_by(|a, b| max_of(b).total_cmp(&max_of(a)));
                self.data[bands_at + slot + i] = [self.data.len() as f32, sel.len() as f32, 0.0, 0.0];
                for q in sel {
                    self.data.push([q[0][0], q[0][1], q[1][0], q[1][1]]);
                    self.data.push([q[2][0], q[2][1], max_of(q), 0.0]);
                }
            }
        }
        Some(GlyphInfo { header: header as u32, bbox, upem })
    }
}

/// Flattens an outline into quadratic Béziers (lines become degenerate quadratics,
/// cubics are split into two quadratics, enough at UI sizes).
fn to_quads(path: &impl PathData) -> Vec<Quad> {
    let mut out = Vec::new();
    let (mut start, mut cur) = ([0.0f32; 2], [0.0f32; 2]);
    let v = |p: swash::zeno::Vector| [p.x, p.y];
    let line = |out: &mut Vec<Quad>, a: [f32; 2], b: [f32; 2]| {
        if a != b {
            out.push([a, [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5], b]);
        }
    };
    for cmd in path.commands() {
        match cmd {
            Command::MoveTo(p) => {
                start = v(p);
                cur = start;
            }
            Command::LineTo(p) => {
                line(&mut out, cur, v(p));
                cur = v(p);
            }
            Command::QuadTo(c, p) => {
                out.push([cur, v(c), v(p)]);
                cur = v(p);
            }
            Command::CurveTo(c1, c2, p) => {
                let (p0, c1, c2, p3) = (cur, v(c1), v(c2), v(p));
                let lerp = |a: [f32; 2], b: [f32; 2], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
                // Split at t = 0.5, approximate each half by one quadratic.
                let m01 = lerp(p0, c1, 0.5);
                let m12 = lerp(c1, c2, 0.5);
                let m23 = lerp(c2, p3, 0.5);
                let m012 = lerp(m01, m12, 0.5);
                let m123 = lerp(m12, m23, 0.5);
                let mid = lerp(m012, m123, 0.5);
                let q = |a: [f32; 2], c1: [f32; 2], c2: [f32; 2], b: [f32; 2]| {
                    [a, [(3.0 * (c1[0] + c2[0]) - a[0] - b[0]) / 4.0, (3.0 * (c1[1] + c2[1]) - a[1] - b[1]) / 4.0], b]
                };
                out.push(q(p0, m01, m012, mid));
                out.push(q(mid, m123, m23, p3));
                cur = p3;
            }
            Command::Close => {
                line(&mut out, cur, start);
                cur = start;
            }
        }
    }
    out
}
