//! What plays: the bar at the bottom, and the controls the episode's own page has.

use luneo_kit::Cx;
use luneo_render::Canvas;
use luneo_render::theme::Theme;

use crate::{BACK, Hit, ON, Page, Podcasts, centred, fit, icon, mix, model, ui};

/// A round play button.
pub fn button(a: &mut Podcasts, c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, filled: bool, playing: bool, hit: Hit) {
    let over = a.hover.as_ref() == Some(&hit);
    if filled {
        c.rrect(x, y, size, size, size / 2.0, if over { mix(t.accent, t.text, 0.18) } else { t.accent });
    } else {
        if over {
            c.rrect(x, y, size, size, size / 2.0, t.surface_hi);
        }
        c.border(x, y, size, size, size / 2.0, 1.0, t.line_strong);
    }
    let s = (size * 0.36).round();
    let (g, off) = if playing { ("\u{f04c}", 0.0) } else { ("\u{f04b}", size * 0.03) };
    centred(c, x + size / 2.0 + off, y + size / 2.0, g, icon(s), if filled { t.on_accent } else { t.text });
    a.hits.push([x, y, size, size], hit);
}

/// A plain icon to click, `size` around its centre.
#[allow(clippy::too_many_arguments)]
pub fn glyph(a: &mut Podcasts, c: &mut Canvas, t: &Theme, x: f32, y: f32, g: &str, size: f32, on: bool, hit: Hit) {
    let over = a.hover.as_ref() == Some(&hit);
    centred(c, x, y, g, icon(size), if on { t.accent } else if over { t.text } else { t.muted });
    a.hits.push([x - 16.0, y - 18.0, 32.0, 36.0], hit);
}

/// The progress line with the chapters as gaps. It is dragged and clicked in a taller area.
pub fn progress(a: &mut Podcasts, c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32) {
    let secs = a.playing.secs;
    let pos = a.dragging.unwrap_or(a.playing.pos);
    let k = if secs > 0.0 { (pos / secs).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let hit = Hit::Seek(x, w);
    let over = a.hover.as_ref() == Some(&hit) || a.dragging.is_some();
    let bh = if over { 6.0 } else { 4.0 };
    c.rrect(x, y - bh / 2.0, w, bh, bh / 2.0, t.line_strong);
    if k > 0.0 {
        c.rrect(x, y - bh / 2.0, (w * k).max(bh), bh, bh / 2.0, t.accent);
    }
    if let Some(d) = a.now.as_ref().filter(|_| secs > 0.0) {
        for ch in d.chapters.iter().filter(|c| c.0 > 1.0 && c.0 < secs) {
            c.rect(x + w * (ch.0 / secs) as f32 - 1.0, y - bh / 2.0, 2.0, bh, t.surface);
        }
    }
    if over {
        c.rrect(x + w * k - 7.0, y - 7.0, 14.0, 14.0, 7.0, t.accent);
    }
    a.hits.push([x, y - 12.0, w, 24.0], hit);
}

/// Played and left, in words.
pub fn times(a: &Podcasts) -> (String, String) {
    let pos = a.dragging.unwrap_or(a.playing.pos);
    let left = (a.playing.secs - pos).max(0.0);
    (model::clock(pos), if a.playing.secs > 0.0 { format!("−{}", model::clock(left)) } else { String::new() })
}

/// The chapter that plays, else the podcast.
fn under(a: &Podcasts) -> String {
    let p = &a.playing;
    if p.buffering && !p.paused {
        return "loading …".into();
    }
    let pos = a.dragging.unwrap_or(p.pos);
    a.now.as_ref().and_then(|d| Some(d.chapters[d.chapter(pos)?].1.clone())).filter(|s| !s.is_empty()).unwrap_or_else(|| p.podcast.clone())
}

pub fn paint(a: &mut Podcasts, cx: &mut Cx<Podcasts>, c: &mut Canvas, t: &Theme, r: [f32; 4], narrow: bool) {
    let [x, y, w, h] = r;
    c.rect(x, y, w, h, mix(t.surface, t.surface_2, 0.6));
    c.rect(x, y, w, 1.0, t.line);
    let p = a.playing.clone();
    let id = p.id.unwrap_or(0);
    let mid = y + h / 2.0;
    a.hits.push([x, y, w, h], Hit::Go(Page::Episode(id)));
    a.cover(cx, c, t, [x + 20.0, mid - 24.0, 48.0], &p.cover, &p.podcast);
    let mut l = x + 84.0;
    let mut right = x + w - 20.0;
    if narrow {
        button(a, c, t, right - 40.0, mid - 20.0, 40.0, true, !p.paused, Hit::Toggle);
        right -= 56.0;
    } else {
        glyph(a, c, t, l + 14.0, mid, "\u{f1946}", 21.0, false, Hit::Skip(BACK));
        button(a, c, t, l + 40.0, mid - 20.0, 40.0, true, !p.paused, Hit::Toggle);
        glyph(a, c, t, l + 106.0, mid, "\u{f0d06}", 21.0, false, Hit::Skip(ON));
        l += 132.0;
        if p.next {
            glyph(a, c, t, l + 10.0, mid, "\u{f04ad}", 21.0, false, Hit::Next);
            l += 34.0;
        }
        l += 8.0;
    }
    let (tf, sf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
    let title = fit(c, &p.title, tf, right - l);
    let tw = c.text(l, mid - 12.0, &title, tf, t.text);
    let rest = right - l - tw;
    if rest > 80.0 {
        let s = fit(c, &format!("  ·  {}", under(a)), sf, rest);
        c.text(l + tw, mid - 12.0, &s, sf, t.muted);
    }
    let (at, left) = times(a);
    // Fixed columns: the line doesn't move as the digits change.
    let col = c.measure(if p.secs >= 3600.0 { "−0:00:00" } else { "−00:00" }, sf) + 10.0;
    c.text(l, mid + 13.0, &at, sf, t.faint);
    let lw = c.measure(&left, sf);
    c.text(right - lw, mid + 13.0, &left, sf, t.faint);
    progress(a, c, t, l + col, mid + 13.0, (right - l - 2.0 * col).max(20.0));
}
