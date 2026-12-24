//! luneo's own marks for coding agents: in the frame's list and in the windows of apps/agents.

use crate::theme::Theme;
use crate::{Canvas, Font, Rgba};

/// `a` towards `b` by `k` (0: a, 1: b).
fn blend(a: Rgba, b: Rgba, k: f32) -> Rgba {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), 255)
}

/// luneo's own mark for a coding agent (B-189, the author: stylised, fitting the theme, no copy of a logo):
/// a tile tinted with the agent's hue on the theme's surface, a simple line symbol on it.
/// `at`: x, y, size, corner radius; `other`: the hue of one luneo has no mark for.
pub fn agent(c: &mut Canvas, t: &Theme, at: [f32; 4], command: &str, label: &str, other: Rgba) {
    let [x, y, s, r] = at;
    let hue = match command {
        "claude" => Rgba(222, 128, 92, 255),
        "opencode" => Rgba(150, 172, 196, 255),
        "agy" => Rgba(104, 150, 240, 255),
        "codex" => Rgba(92, 190, 150, 255),
        "pi" => Rgba(176, 140, 220, 255),
        _ => other,
    };
    // The hue softened towards the theme's text, the tile towards its surface: right on dark and light themes.
    let fg = blend(hue, t.text, 0.25);
    c.rrect(x, y, s, s, r, blend(t.surface_2, hue, 0.2));
    let (cx, cy) = (x + s / 2.0, y + s / 2.0);
    let w = (s * 0.085).max(1.5);
    match command {
        // A spark: eight rays, long and short in turn.
        "claude" => {
            for i in 0..8 {
                let ang = i as f32 * std::f32::consts::FRAC_PI_4 + std::f32::consts::FRAC_PI_8;
                let (r0, r1) = if i % 2 == 0 { (s * 0.07, s * 0.31) } else { (s * 0.07, s * 0.2) };
                let (dx, dy) = (ang.cos(), ang.sin());
                c.line(cx + dx * r0, cy + dy * r0, cx + dx * r1, cy + dy * r1, w, fg);
            }
        }
        // Brackets around a block cursor.
        "opencode" => {
            let (h, bw) = (s * 0.27, s * 0.09);
            for side in [-1.0f32, 1.0] {
                let ex = cx + side * s * 0.25;
                c.line(ex, cy - h, ex, cy + h, w, fg);
                c.line(ex, cy - h, ex - side * bw, cy - h, w, fg);
                c.line(ex, cy + h, ex - side * bw, cy + h, w, fg);
            }
            c.rect(cx - s * 0.06, cy - s * 0.1, s * 0.12, s * 0.2, fg);
        }
        // Rising: an arrow up, lifted off the ground line.
        "agy" => {
            let top = cy - s * 0.27;
            c.line(cx, top, cx, cy + s * 0.12, w, fg);
            c.line(cx, top, cx - s * 0.16, top + s * 0.16, w, fg);
            c.line(cx, top, cx + s * 0.16, top + s * 0.16, w, fg);
            c.line(cx - s * 0.24, cy + s * 0.28, cx + s * 0.24, cy + s * 0.28, w, fg);
        }
        // A prompt: > and _.
        "codex" => {
            let lx = cx - s * 0.22;
            c.line(lx, cy - s * 0.17, lx + s * 0.17, cy, w, fg);
            c.line(lx + s * 0.17, cy, lx, cy + s * 0.17, w, fg);
            c.line(cx + s * 0.02, cy + s * 0.2, cx + s * 0.24, cy + s * 0.2, w, fg);
        }
        // The letter: a roof over two legs, the right one turned out.
        "pi" => {
            let (top, foot) = (cy - s * 0.18, cy + s * 0.22);
            c.line(cx - s * 0.27, top, cx + s * 0.27, top, w, fg);
            c.line(cx - s * 0.12, top, cx - s * 0.12, foot, w, fg);
            c.line(cx + s * 0.12, top, cx + s * 0.12, foot - s * 0.06, w, fg);
            c.line(cx + s * 0.12, foot - s * 0.06, cx + s * 0.18, foot, w, fg);
        }
        // One luneo has no mark for: its initial.
        _ => {
            let f = Font { family: t.font_ui, size: (s * 0.47).round(), weight: t.weight_strong };
            let l: String = label.chars().take(1).flat_map(char::to_uppercase).collect();
            let lw = c.measure(&l, f);
            c.text(cx - lw / 2.0, cy, &l, f, fg);
        }
    }
}
