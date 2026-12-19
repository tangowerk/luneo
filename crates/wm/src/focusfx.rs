//! How the focused window stands out (`[focus]`, GPU only): a thin frame and a 2 px line along
//! its top edge (both on its outermost pixels) in the theme's accent, a deeper shadow, and a soft change of all of it (and the
//! grey of the other windows) when the focus moves (`fade_ms`).
//!
//! The accent comes from luneod's rendered app theme (`luneo-wm-colors` in
//! `$XDG_STATE_HOME/luneo/theme`, written at each theme change): luneo-wm looks at its mtime when
//! the focus moves, so a theme switch shows at the next focus change.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{GlesPixelProgram, GlesRenderer, GlesTexture, Uniform, UniformName, UniformType};
use smithay::backend::renderer::{ContextId, Renderer};
use smithay::utils::{Logical, Rectangle};

use crate::state::Wm;

const SHADER: &str = r#"
precision mediump float;
uniform float alpha;
uniform vec2 size;
varying vec2 v_coords;
// The window's frame inside the area (logical px): x, y, w, h.
uniform vec4 win;
uniform float corner;
uniform float border;
uniform float top;
uniform vec4 color;
uniform float fade;

float rbox(vec2 p, vec2 c, vec2 h, float r) {
    vec2 q = abs(p - c) - (h - r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec2 p = v_coords * size;
    vec2 h = win.zw * 0.5;
    vec2 c = win.xy + h;
    float r = min(corner, min(h.x, h.y));
    float d = rbox(p, c, h, r);
    // On the window's outermost pixels (inside its edge: it shows without gaps between windows
    // and at the screen's edge too).
    float in_ = 1.0 - smoothstep(-0.5, 0.5, d);
    float ring = in_ * smoothstep(-border - 0.5, -border + 0.5, d);
    // The line: as thick as `top` along the upper edge, following the top corners.
    float upper = 1.0 - smoothstep(win.y + r - 0.5, win.y + r + 0.5, p.y);
    float line = in_ * upper * smoothstep(-top - 0.5, -top + 0.5, d);
    float a = max(ring * (border > 0.0 ? 1.0 : 0.0), line * (top > 0.0 ? 1.0 : 0.0));
    gl_FragColor = vec4(color.rgb, 1.0) * a * color.a * fade * alpha;
}
"#;

/// The frame's line, the top line (logical px).
const BORDER: f32 = 1.0;
const TOP: f32 = 2.0;
/// Shadow under the window without / with the focus, as a factor of `[look] shadow_strength`;
/// how much further the focused one reaches.
const SHADOW_LOW: f32 = 0.7;
const SHADOW_HIGH: f32 = 1.3;
const SPREAD_HIGH: f32 = 1.4;

#[derive(Default)]
pub struct FocusFx {
    /// The focus moving from one window to another, and since when.
    change: Option<(Option<u32>, u32, Instant)>,
    /// The theme's accent (premultiplied later) and the mtime of the file it came from.
    accent: Option<([f32; 4], Option<SystemTime>)>,
    program: Option<(ContextId<GlesTexture>, GlesPixelProgram)>,
    by_window: HashMap<u32, (PixelShaderElement, Key)>,
}

#[derive(Clone, Copy, PartialEq)]
struct Key {
    w: i32,
    h: i32,
    corner: u32,
    border: bool,
    top: bool,
    fade: u32,
    color: [u32; 4],
}

fn fade_time(wm: &Wm) -> Duration {
    Duration::from_millis(wm.conf.cur.focus.fade_ms.min(1000) as u64)
}

/// The focus went from `prev` (the window in colour before) to `id`.
pub fn focus_changed(wm: &mut Wm, id: u32, prev: Option<u32>) {
    refresh_accent(wm);
    if prev == Some(id) {
        return;
    }
    wm.look.focus.change = (!fade_time(wm).is_zero()).then(|| (prev, id, Instant::now()));
    wm.schedule_redraw();
}

/// How far window `id` stands out as the focused one: 1 it has the focus (or the colours, see
/// [`crate::look`]), 0 it hasn't; in between while the focus moves.
pub fn weight(wm: &Wm, id: u32, coloured: bool) -> f32 {
    let target = if coloured { 1.0 } else { 0.0 };
    let Some((from, to, start)) = wm.look.focus.change else { return target };
    let d = fade_time(wm);
    if d.is_zero() || (to != id && from != Some(id)) {
        return target;
    }
    let t = (start.elapsed().as_secs_f32() / d.as_secs_f32()).clamp(0.0, 1.0);
    // Ease out: quick at first, soft at the end.
    let e = 1.0 - (1.0 - t) * (1.0 - t);
    if to == id { e } else { 1.0 - e }
}

/// A focus change is still fading.
pub fn animating(wm: &Wm) -> bool {
    wm.look.focus.change.is_some_and(|(_, _, s)| s.elapsed() < fade_time(wm))
}

/// Drops a finished change (once per frame, with the fades): without one this frame draws the
/// end state and is the last.
pub fn tick(wm: &mut Wm) {
    let d = fade_time(wm);
    if wm.look.focus.change.is_some_and(|(_, _, s)| s.elapsed() >= d) {
        wm.look.focus.change = None;
    }
}

/// The shadow's strength and spread factors for window `id`.
pub fn shadow_lift(wm: &Wm, id: u32) -> (f32, f32) {
    if !wm.conf.cur.focus.lift {
        return (1.0, 1.0);
    }
    let w = weight(wm, id, crate::look::coloured(wm) == Some(id));
    (SHADOW_LOW + (SHADOW_HIGH - SHADOW_LOW) * w, 1.0 + (SPREAD_HIGH - 1.0) * w)
}

fn colors_file() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    state.join("luneo/theme/luneo-wm-colors")
}

/// Rereads the accent when its file changed (a stat per focus change).
fn refresh_accent(wm: &mut Wm) {
    let path = colors_file();
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    if wm.look.focus.accent.is_some_and(|(_, m)| m == mtime) {
        return;
    }
    let color = std::fs::read_to_string(&path).ok().and_then(|s| parse_accent(&s)).unwrap_or(DEFAULT_ACCENT);
    wm.look.focus.accent = Some((color, mtime));
}

/// The theme's accent as luneo-wm knows it (the divider's grip; read at the last focus change).
pub fn accent(wm: &Wm) -> [f32; 4] {
    wm.look.focus.accent.map_or(DEFAULT_ACCENT, |(c, _)| c)
}

/// Without luneod's file: a calm blue.
const DEFAULT_ACCENT: [f32; 4] = [0.36, 0.55, 0.93, 1.0];

/// `accent = #rrggbb[aa]` (lines of `key = value`, `#` lines are comments).
fn parse_accent(s: &str) -> Option<[f32; 4]> {
    let v = s.lines().find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == "accent").map(|(_, v)| v.trim()))?;
    let hex = v.trim_matches('"').strip_prefix('#')?;
    if !(hex.len() == 6 || hex.len() == 8) || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok().map(|b| b as f32 / 255.0);
    Some([byte(0)?, byte(2)?, byte(4)?, if hex.len() == 8 { byte(6)? } else { 1.0 }])
}

fn program(wm: &mut Wm, r: &mut GlesRenderer) -> Option<GlesPixelProgram> {
    let ctx = r.context_id();
    if let Some((c, p)) = &wm.look.focus.program
        && *c == ctx
    {
        return Some(p.clone());
    }
    let uniforms = [
        UniformName::new("win", UniformType::_4f),
        UniformName::new("corner", UniformType::_1f),
        UniformName::new("border", UniformType::_1f),
        UniformName::new("top", UniformType::_1f),
        UniformName::new("color", UniformType::_4f),
        UniformName::new("fade", UniformType::_1f),
    ];
    match r.compile_custom_pixel_shader(SHADER, &uniforms) {
        Ok(p) => {
            wm.look.focus.program = Some((ctx, p.clone()));
            Some(p)
        }
        Err(e) => {
            eprintln!("luneo-wm: focus frame shader: {e}");
            None
        }
    }
}

/// The frame and top line of window `id` (`frame`: logical, output-relative, as for its shadow;
/// `fade`: its fade-in alpha). None while it doesn't stand out or both are off.
pub fn element(wm: &mut Wm, r: &mut GlesRenderer, id: u32, frame: Rectangle<i32, Logical>, fade: f32) -> Option<PixelShaderElement> {
    let f = &wm.conf.cur.focus;
    let (border, top) = (f.border, f.top_line);
    let w = weight(wm, id, crate::look::coloured(wm) == Some(id));
    if (!border && !top) || id == 0 || w <= 0.0 || fade <= 0.0 {
        wm.look.focus.by_window.remove(&id);
        return None;
    }
    if wm.look.focus.accent.is_none() {
        refresh_accent(wm);
    }
    let color = wm.look.focus.accent.map_or(DEFAULT_ACCENT, |(c, _)| c);
    let corner = wm.conf.cur.look.rounding;
    let program = program(wm, r)?;
    let s = TOP.max(BORDER).ceil() as i32 + 1;
    let area = Rectangle::<i32, Logical>::new((frame.loc.x - s, frame.loc.y - s).into(), (frame.size.w + 2 * s, frame.size.h + 2 * s).into());
    let alpha = w * fade;
    let key = Key {
        w: frame.size.w,
        h: frame.size.h,
        corner,
        border,
        top,
        fade: (alpha * 1000.0) as u32,
        color: color.map(|c| (c * 1000.0) as u32),
    };
    let uniforms = || {
        vec![
            Uniform::new("win", [s as f32, s as f32, frame.size.w as f32, frame.size.h as f32]),
            Uniform::new("corner", corner as f32),
            Uniform::new("border", if border { BORDER } else { 0.0 }),
            Uniform::new("top", if top { TOP } else { 0.0 }),
            Uniform::new("color", color),
            Uniform::new("fade", alpha),
        ]
    };
    let entry = wm
        .look
        .focus
        .by_window
        .entry(id)
        .or_insert_with(|| (PixelShaderElement::new(program.clone(), area, None, 1.0, uniforms(), Kind::Unspecified), key));
    entry.0.resize(area, None);
    if entry.1 != key {
        entry.0.update_uniforms(uniforms());
        entry.1 = key;
    }
    Some(entry.0.clone())
}

/// A window is gone.
pub fn forget(wm: &mut Wm, id: u32) {
    wm.look.focus.by_window.remove(&id);
    if wm.look.focus.change.is_some_and(|(from, to, _)| to == id || from == Some(id)) {
        wm.look.focus.change = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_accent() {
        assert_eq!(parse_accent("# from lunar\naccent = #ff8000\n"), Some([1.0, 128.0 / 255.0, 0.0, 1.0]));
        assert_eq!(parse_accent("accent=\"#00000080\""), Some([0.0, 0.0, 0.0, 128.0 / 255.0]));
        assert_eq!(parse_accent("accent = red"), None);
        assert_eq!(parse_accent(""), None);
    }
}
