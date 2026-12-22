//! The left column: search, new episodes, the podcasts. The search field is also the top of a narrow window.

use luneo_kit::Cx;
use luneo_render::Canvas;
use luneo_render::theme::Theme;

use crate::{Hit, Page, Podcasts, centred, fit, icon, mix, ui};

pub const FIND_H: f32 = 60.0;
const ROW: f32 = 56.0;

/// The search field in a strip of `w` at (x, y).
pub fn find(a: &mut Podcasts, cx: &Cx<Podcasts>, c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32) {
    let on = a.finding && cx.focused;
    c.rrect(x + 12.0, y + 12.0, w - 24.0, 36.0, 10.0, mix(t.surface_2, t.surface_hi, 0.35));
    if on {
        c.border(x + 12.0, y + 12.0, w - 24.0, 36.0, 10.0, 1.0, t.accent);
    }
    c.text(x + 24.0, y + 30.0, "\u{f002}", icon(14.0), t.muted);
    let f = ui(t, t.fs_body, false);
    a.hits.push([x + 12.0, y + 12.0, w - 24.0, 36.0], Hit::Find);
    let clear = !a.find.text().is_empty();
    let fw = w - 70.0 - if clear { 22.0 } else { 0.0 };
    a.find.paint(c, t, f, x + 48.0, y + 30.0 - f.size * 0.7, fw, on, "Search or paste an address", t.text);
    if clear {
        c.text(x + w - 38.0, y + 30.0, "\u{f0156}", icon(15.0), t.muted);
        a.hits.push([x + w - 46.0, y + 14.0, 32.0, 32.0], Hit::ClearFind);
    }
}

/// The number of new episodes at the right edge; returns its width.
fn badge(c: &mut Canvas, t: &Theme, right: f32, y: f32, n: i64) -> f32 {
    if n == 0 {
        return 0.0;
    }
    let f = ui(t, t.fs_small, false);
    let s = if n > 99 { "99+".to_string() } else { n.to_string() };
    let w = (c.measure(&s, f) + 12.0).max(18.0);
    c.rrect(right - w, y - 9.0, w, 18.0, 9.0, t.accent);
    centred(c, right - w / 2.0, y, &s, f, t.on_accent);
    w + 10.0
}

/// One podcast; also used in the page of a narrow window.
pub fn podcast(a: &mut Podcasts, cx: &Cx<Podcasts>, c: &mut Canvas, t: &Theme, i: usize, r: [f32; 3], on: bool) {
    let [x, y, w] = r;
    let f = a.lists.feeds[i].clone();
    let hit = Hit::Go(Page::Feed(f.id));
    if on || a.hover.as_ref() == Some(&hit) {
        c.rrect(x, y, w, ROW, 10.0, if on { t.surface_hi } else { t.surface_2 });
    }
    a.cover(cx, c, t, [x + 10.0, y + 9.0, 38.0], &f.cover, &f.title);
    let bw = badge(c, t, x + w - 10.0, y + ROW / 2.0, f.new);
    let nf = ui(t, t.fs_body, f.new > 0);
    let tw = w - 70.0 - bw;
    let name = fit(c, &f.title, nf, tw);
    if f.error.is_empty() {
        c.text(x + 60.0, y + ROW / 2.0, &name, nf, t.text);
    } else {
        let sf = ui(t, t.fs_small, false);
        c.text(x + 60.0, y + 19.0, &name, nf, t.text);
        let e = fit(c, &format!("Not updated: {}", f.error), sf, tw);
        c.text(x + 60.0, y + 38.0, &e, sf, t.warn);
    }
    a.hits.push([x, y, w, ROW], hit);
}

pub fn paint(a: &mut Podcasts, cx: &mut Cx<Podcasts>, c: &mut Canvas, t: &Theme, w: f32, h: f32) {
    let bg = mix(t.surface, t.surface_2, 0.6);
    c.rect(0.0, 0.0, w, h, bg);
    let n0 = a.hits.len();
    let mut y = FIND_H - a.side_scroll;
    c.clip(0.0, FIND_H, w, h - FIND_H);
    let hit = Hit::Go(Page::New);
    let on = a.page == Page::New;
    if on || a.hover.as_ref() == Some(&hit) {
        c.rrect(8.0, y, w - 16.0, ROW, 10.0, if on { t.surface_hi } else { t.surface_2 });
    }
    c.text(28.0, y + ROW / 2.0, "\u{f0411}", icon(20.0), if on { t.accent } else { t.muted });
    let n: i64 = a.lists.feeds.iter().map(|f| f.new).sum();
    badge(c, t, w - 18.0, y + ROW / 2.0, n);
    c.text(68.0, y + ROW / 2.0, "New episodes", ui(t, t.fs_body, false), t.text);
    a.hits.push([8.0, y, w - 16.0, ROW], hit);
    y += ROW;
    if !a.lists.feeds.is_empty() {
        c.text(20.0, y + 20.0, "Podcasts", ui(t, t.fs_small, false), t.faint);
        y += 34.0;
    }
    for i in 0..a.lists.feeds.len() {
        if y + ROW > FIND_H && y < h {
            let on = a.page == Page::Feed(a.lists.feeds[i].id);
            podcast(a, cx, c, t, i, [8.0, y, w - 16.0], on);
        }
        y += ROW;
    }
    c.unclip();
    a.hits.clip_since(n0, [0.0, FIND_H, w, h - FIND_H]);
    a.side_max = (y + a.side_scroll + 8.0 - h).max(0.0);
    if a.side_scroll > a.side_max {
        a.side_scroll = a.side_max;
        cx.redraw();
    }
    find(a, cx, c, t, 0.0, 0.0, w);
    if a.side_scroll > 0.0 {
        c.rect(0.0, FIND_H - 1.0, w, 1.0, t.line);
    }
    c.rect(w - 1.0, 0.0, 1.0, h, t.line);
}
