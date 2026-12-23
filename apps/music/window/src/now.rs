//! What plays, on top of the window: cover, title, artist, buttons, the player's volume and a time bar to seek; under
//! it the visualizer. It shows any player, as luneod sees it.

use luneo_kit::Cx;
use luneo_kit::draw::{centred, fit, icon, ui};
use luneo_kit::images::Fit;
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Font};
use serde::Deserialize;

use crate::viz::{self, Geo};
use crate::{Hit, Music, PAD};

/// luneod's `media` event.
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Now {
    pub title: String,
    pub artist: String,
    pub player: String,
    pub playing: bool,
    /// A file.
    cover: String,
    repeat: Option<String>,
    /// Seconds.
    pub position: f64,
    pub length: f64,
    volume: Option<f64>,
    pub can_seek: bool,
    pub stream: Option<viz::Target>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Bar {
    Seek,
    Volume,
}

/// "1:32" / "1:02:05".
pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Draws it at `y`; returns the height used.
pub fn paint(a: &mut Music, cx: &mut Cx<Music>, c: &mut Canvas, t: &Theme, y: f32, w: f32, h: f32) -> f32 {
    a.geo = None;
    let Some(n) = a.now.clone() else { return 0.0 };
    let big = w >= 660.0 && h >= 560.0;
    let size = if big { 200.0 } else { 116.0 };
    let block = size + 36.0;
    let (x, cy) = (PAD, y + 14.0);
    let cover = (!n.cover.is_empty()).then(|| cx.images.file_fit(std::path::Path::new(&n.cover), Fit::Cover));
    if !cover.is_some_and(|k| c.image(x, cy, size, size, 14.0, k)) {
        c.rrect(x, cy, size, size, 14.0, t.surface_hi);
        centred(c, x + size / 2.0, cy + size / 2.0, "\u{f075a}", icon(size * 0.28), t.accent);
    }
    a.hits.push([x, cy, size, size], Hit::Control("play-pause"));
    let ix = x + size + if big { 28.0 } else { 18.0 };
    let right = w - PAD;
    let iw = right - ix;
    // The lines keep their places in the taller block.
    let at = |k: f32| cy + size * k;
    let state = if n.playing { "Playing" } else { "Paused" };
    let line = fit(c, &format!("{state} · {}", n.player), ui(t, t.fs_small, false), iw);
    c.text(ix, at(0.06), &line, ui(t, t.fs_small, false), t.muted);
    let tf = ui(t, if big { 30.0 } else { 20.0 }, false);
    let title = fit(c, if n.title.is_empty() { &n.player } else { &n.title }, tf, iw);
    c.text(ix, at(0.25), &title, tf, t.text);
    let af = ui(t, if big { 16.0 } else { t.fs_body }, false);
    let artist = fit(c, &n.artist, af, iw);
    c.text(ix, at(0.42), &artist, af, t.muted);

    // Previous, play/pause (round), next, repeat.
    let by = at(0.66);
    let r = if big { 24.0 } else { 18.0 };
    let mut bx = ix;
    let small = |a: &mut Music, c: &mut Canvas, bx: f32, g: &str, cmd: &'static str, on: bool, faint: bool| {
        let col = if on { t.accent } else if a.hover == Some(Hit::Control(cmd)) { t.text } else if faint { t.faint } else { t.muted };
        centred(c, bx + 16.0, by, g, icon(20.0), col);
        a.hits.push([bx, by - 18.0, 32.0, 36.0], Hit::Control(cmd));
    };
    small(a, c, bx, "\u{f04ae}", "previous", false, false);
    bx += 44.0;
    c.rrect(bx, by - r, 2.0 * r, 2.0 * r, r, t.accent);
    centred(c, bx + r, by, if n.playing { "\u{f03e4}" } else { "\u{f040a}" }, icon(r * 0.92), t.on_accent);
    a.hits.push([bx, by - r, 2.0 * r, 2.0 * r], Hit::Control("play-pause"));
    bx += 2.0 * r + 12.0;
    small(a, c, bx, "\u{f04ad}", "next", false, false);
    bx += 44.0;
    if let Some(rep) = &n.repeat {
        let (g, on) = match rep.as_str() {
            "Track" => ("\u{f0458}", true),
            "Playlist" => ("\u{f0456}", true),
            _ => ("\u{f0456}", false),
        };
        small(a, c, bx, g, "repeat", on, true);
        bx += 44.0;
    }
    // The player's own volume, at the right.
    let sf = ui(t, t.fs_small, false);
    let dragged = |b: Bar| a.drag.filter(|d| d.0 == b).map(|d| d.3);
    if let Some(vol) = n.volume {
        let vol = dragged(Bar::Volume).unwrap_or(vol).clamp(0.0, 1.0);
        let tw = c.measure("100 %", sf);
        let vw = (right - tw - 10.0 - bx - 40.0).min(140.0);
        if vw >= 60.0 {
            let vx = right - tw - 10.0 - vw;
            centred(c, vx - 18.0, by, "\u{f057e}", icon(16.0), t.muted);
            c.rrect(vx, by - 2.0, vw, 4.0, 2.0, t.line);
            c.rrect(vx, by - 2.0, vw * vol as f32, 4.0, 2.0, t.muted);
            c.text(vx + vw + 10.0, by, &format!("{} %", (vol * 100.0).round()), sf, t.faint);
            a.hits.push([vx - 8.0, by - 12.0, vw + 16.0, 24.0], Hit::Bar(Bar::Volume, vx, vw));
        }
    }
    // Position, track, length.
    let ty = at(0.92);
    let nf = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    let pos = a.position();
    if n.length > 0.0 {
        let frac = dragged(Bar::Seek).unwrap_or(pos / n.length).clamp(0.0, 1.0);
        let aw = c.text(ix, ty, &clock(frac * n.length), nf, t.muted);
        let b = clock(n.length);
        let bw = c.measure(&b, nf);
        let tx = ix + aw.max(36.0) + 12.0;
        let tw = right - bw - 12.0 - tx;
        c.text(right - bw, ty, &b, nf, t.muted);
        c.rrect(tx, ty - 2.0, tw, 4.0, 2.0, t.line);
        c.rrect(tx, ty - 2.0, tw * frac as f32, 4.0, 2.0, t.accent);
        if n.can_seek {
            c.rrect(tx + tw * frac as f32 - 6.0, ty - 6.0, 12.0, 12.0, 6.0, t.text);
            a.hits.push([tx - 8.0, ty - 12.0, tw + 16.0, 24.0], Hit::Bar(Bar::Seek, tx, tw));
        }
    } else if pos > 0.0 {
        c.text(ix, ty, &format!("{} · live", clock(pos)), nf, t.muted);
    }
    // The visualizer, where the list keeps enough room.
    if !a.visualizer || h < 700.0 {
        return block;
    }
    a.geo = Some(Geo::new(t, PAD, y + block, w - 2.0 * PAD, cover));
    block + viz::H + 12.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn clocks() {
        assert_eq!((super::clock(92.4).as_str(), super::clock(3725.0).as_str()), ("1:32", "1:02:05"));
    }
}
