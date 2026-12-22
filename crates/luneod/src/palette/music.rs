//! The music page (B-100; reworked 2026-12-21, mockup mockups/music-player A): "Now playing" on
//! top (cover, title, artist, buttons, the player's volume, a time bar to seek), below it luneo's
//! queue (its own YouTube playback), the YouTube search below that; typing replaces the queue
//! with the results. With an empty query Space pauses and ←→ seek 10 s.

use luneo_render::Canvas;
use serde_json::json;

use super::{Entry, Kind, Run, call, fit, ui_font};
use crate::app::App;
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

/// Height of the "Now playing" block.
pub const NOW_H: f32 = 250.0;
const COVER: f32 = 200.0;
/// Seconds ←→ move.
pub const SEEK_STEP: f64 = 10.0;

/// The page's rows: the queue (empty query, luneo plays), then the search hint or results.
pub fn entries(app: &App) -> Vec<Entry> {
    let m = &app.ui.music;
    let mut v = Vec::new();
    let q = app.ui.pal.open.as_ref().map_or(String::new(), |p| p.query.trim().to_string());
    if let Some(now) = crate::music::starting(app) {
        let mut e = Entry::new(Kind::System, "music:stop", "Stop", format!("starting: {now} …"), call("music.stop", json!({})));
        e.glyph = Some("\u{f04db}");
        e.tag = Some("starting");
        e.group = "Playing".into();
        v.push(e);
    }
    if q.is_empty()
        && let Some((_, tracks)) = &m.player
    {
        let cur = crate::music::current(app);
        for (i, t) in tracks.iter().enumerate() {
            let mut e = Entry::new(Kind::System, format!("music:q:{i}"), t.title.clone(), t.detail(), call("music.jump", json!({ "index": i })));
            e.glyph = Some(if cur == Some(i) { "\u{f040a}" } else { "\u{f075a}" });
            e.on = cur == Some(i);
            e.tag = Some(if cur == Some(i) { "playing" } else { "" });
            e.group = format!("Up next · {}", tracks.len());
            v.push(e);
        }
    }
    if let Some(s) = m.searching.as_ref().filter(|_| m.results.is_empty()) {
        let mut e = Entry::new(Kind::System, "music:searching", format!("Searching YouTube for \"{s}\" …"), "", Run::None);
        e.glyph = Some("\u{f0349}");
        e.tag = Some("");
        e.group = "YouTube".into();
        v.push(e);
        return v;
    }
    if let Some(err) = &m.error {
        let mut e = Entry::new(Kind::System, "music:error", "Search failed", err.clone(), Run::None);
        e.warn = true;
        e.tag = Some("");
        e.group = "YouTube".into();
        v.push(e);
        return v;
    }
    // The queue stands for the empty query; the last results come back with typing.
    if m.results.is_empty() || q.is_empty() && (m.query.is_empty() || m.player.is_some()) {
        let mut e = Entry::new(Kind::System, "music:hint", "Type to search YouTube", "Enter plays a result and the ones after it", Run::None);
        e.glyph = Some("\u{f075a}");
        e.tag = Some("");
        e.group = "YouTube".into();
        v.push(e);
        return v;
    }
    for (i, t) in m.results.iter().enumerate() {
        let rest: Vec<&crate::music::Track> = m.results[i..].iter().collect();
        let mut e = Entry::new(Kind::System, format!("music:{}", t.id), t.title.clone(), t.detail(), call("music.play", json!({ "tracks": rest })));
        e.glyph = Some("\u{f075a}");
        e.tag = Some("youtube");
        e.group = match &m.searching {
            Some(s) => format!("Searching YouTube for \"{s}\" …"),
            None if m.query.is_empty() => "Results".into(),
            None => format!("Results for \"{}\"", m.query),
        };
        v.push(e);
    }
    v
}

/// The queue index of a row key (`music:q:<i>`).
pub fn queue_index(key: &str) -> Option<usize> {
    key.strip_prefix("music:q:")?.parse().ok()
}

/// Whether "Now playing" shows: a player has a title, or luneo's play is starting.
pub fn shows(app: &App) -> bool {
    crate::media::view(app).is_some()
}

/// "1:32" / "1:02:05".
fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// "Now playing" in (x, y, w): returns the height used.
pub fn paint_now(c: &mut Canvas, t: &Theme, app: &App, x: f32, y: f32, w: f32, tall: bool, hits: &mut Hits) -> f32 {
    let Some(v) = crate::media::view(app) else { return 0.0 };
    let pr = crate::media::progress(app).unwrap_or_default();
    let pad = t.pad + 10.0;
    let (cx, cy) = (x + pad, y + (NOW_H - COVER) / 2.0);
    let has_cover = v.cover.is_some_and(|k| c.image(cx, cy, COVER, COVER, 14.0, k));
    if !has_cover {
        c.rrect(cx, cy, COVER, COVER, 14.0, t.surface_hi);
        let g = "\u{f075a}";
        let f = panel::icon(56.0);
        let gw = c.measure(g, f);
        c.text(cx + (COVER - gw) / 2.0, cy + COVER / 2.0, g, f, t.accent);
    }
    hits.push(cx, cy, COVER, COVER, Hit::Media(crate::media::Cmd::PlayPause));
    let ix = cx + COVER + 28.0;
    let iw = x + w - pad - ix;
    // Source line, title, artist.
    let src = if crate::media::active_is_luneo(app) { "luneo (YouTube)".to_string() } else { v.player.clone() };
    let state = if v.playing { "Playing" } else { "Paused" };
    let lf = ui_font(t, t.fs_label, false);
    c.text(ix, cy + 10.0, &panel::label(t, &format!("{state} · {src}")), lf, t.muted);
    let tf = ui_font(t, 30.0, false);
    let title = if v.title.is_empty() { v.player.clone() } else { v.title.clone() };
    let tl = fit(c, &title, tf, iw);
    c.text(ix, cy + 50.0, &tl, tf, t.text);
    let af = ui_font(t, 16.0, false);
    let al = fit(c, &v.artist, af, iw);
    c.text(ix, cy + 82.0, &al, af, t.muted);
    // Buttons: previous, play/pause (round), next, repeat.
    use crate::media::Cmd;
    let by = cy + 130.0;
    let mut bx = ix;
    let small = panel::icon(20.0);
    let button = |c: &mut Canvas, hits: &mut Hits, g: &str, cmd: Cmd, col, bx: &mut f32| {
        let gw = c.measure(g, small);
        c.text(*bx + (32.0 - gw) / 2.0, by, g, small, col);
        hits.push(*bx, by - 18.0, 32.0, 36.0, Hit::Media(cmd));
        *bx += 32.0 + 12.0;
    };
    button(c, hits, "\u{f04ae}", Cmd::Previous, t.text, &mut bx);
    let r = 24.0;
    c.rrect(bx, by - r, 2.0 * r, 2.0 * r, r, t.accent);
    let pg = if v.playing { "\u{f03e4}" } else { "\u{f040a}" };
    let pf = panel::icon(22.0);
    let pw = c.measure(pg, pf);
    c.text(bx + r - pw / 2.0, by, pg, pf, t.on_accent);
    hits.push(bx, by - r, 2.0 * r, 2.0 * r, Hit::Media(Cmd::PlayPause));
    bx += 2.0 * r + 12.0;
    button(c, hits, "\u{f04ad}", Cmd::Next, t.text, &mut bx);
    if let Some(rep) = &v.repeat {
        let (g, col) = match rep.as_str() {
            "Track" => ("\u{f0458}", t.accent),
            "Playlist" => ("\u{f0456}", t.accent),
            _ => ("\u{f0456}", t.faint),
        };
        button(c, hits, g, Cmd::Repeat, col, &mut bx);
    }
    // The player's own volume, at the right.
    let sf = ui_font(t, t.fs_small, false);
    if let Some(vol) = pr.volume {
        let pct = format!("{} %", (vol * 100.0).round());
        let tw = c.measure("100 %", sf);
        let vw = 140.0;
        let vx = x + w - pad - tw - 10.0 - vw;
        let g = "\u{f057e}";
        let gf = panel::icon(16.0);
        let gw = c.measure(g, gf);
        c.text(vx - gw - 10.0, by, g, gf, t.muted);
        c.rrect(vx, by - 2.0, vw, 4.0, 2.0, t.line);
        c.rrect(vx, by - 2.0, vw * vol.clamp(0.0, 1.0) as f32, 4.0, 2.0, t.muted);
        c.text(vx + vw + 10.0, by, &pct, sf, t.faint);
        hits.push(vx - 8.0, by - 12.0, vw + 16.0, 24.0, Hit::MediaBar(BarKind::Volume, vx, vw));
    }
    // Time bar: position, track, length; a click seeks.
    let ty = cy + COVER - 16.0;
    let nf = luneo_render::Font { family: t.font_num, size: t.fs_small, weight: 400 };
    if pr.length > 0.0 {
        let a = clock(pr.position);
        let b = clock(pr.length);
        let aw = c.text(ix, ty, &a, nf, t.muted);
        let bw = c.measure(&b, nf);
        let tx = ix + aw.max(36.0) + 12.0;
        let tw = x + w - pad - bw - 12.0 - tx;
        c.text(x + w - pad - bw, ty, &b, nf, t.muted);
        let frac = (pr.position / pr.length).clamp(0.0, 1.0) as f32;
        c.rrect(tx, ty - 2.0, tw, 4.0, 2.0, t.line);
        c.rrect(tx, ty - 2.0, tw * frac, 4.0, 2.0, t.accent);
        if pr.can_seek {
            c.rrect(tx + tw * frac - 6.0, ty - 6.0, 12.0, 12.0, 6.0, t.text);
            hits.push(tx - 8.0, ty - 12.0, tw + 16.0, 24.0, Hit::MediaBar(BarKind::Seek, tx, tw));
        }
    } else if pr.position > 0.0 {
        c.text(ix, ty, &format!("{} · live", clock(pr.position)), nf, t.muted);
    }
    let mut h = NOW_H;
    // The visualizer: a band under it (drawn last, crate::card), where the list keeps enough room.
    if tall && crate::viz::enabled(app) {
        let g = panel::viz_geo(t, &v, x + pad, y + h - 12.0, w - 2.0 * pad, panel::VIZ_H);
        app.ui.card.viz_geo.set(Some(g));
        h += panel::VIZ_H + 8.0;
    }
    c.rect(x, y + h - 1.0, w, t.border.max(1.0), t.line);
    h
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BarKind {
    Seek,
    Volume,
}

/// A click on the time or volume bar at `x` (bar from `bx`, `bw` wide).
pub fn bar_click(app: &mut App, kind: BarKind, x: f32, bx: f32, bw: f32) {
    let frac = ((x - bx) / bw.max(1.0)).clamp(0.0, 1.0) as f64;
    let r = match kind {
        BarKind::Seek => crate::media::seek_to(app, frac),
        BarKind::Volume => crate::media::set_volume(app, frac),
    };
    if let Err(e) = r {
        eprintln!("luneod: music page: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_and_keys() {
        assert_eq!(clock(92.4), "1:32");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(queue_index("music:q:3"), Some(3));
        assert_eq!(queue_index("music:abc"), None);
    }
}
