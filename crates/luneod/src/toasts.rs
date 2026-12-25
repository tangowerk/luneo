//! Painting of the notifications (docs/design-tokens.md): the list in the panel, with what waits for the user on top,
//! and the toasts. Pure layout; surfaces and state live in `app`/`ui`/`panel`.

use luneo_render::{Canvas, SpanStyle};

use crate::draw::*;
use crate::hits::{FeedHit, Hits};
use crate::items::{self, Item, Kind, Urgency};
use crate::theme::Theme;


/// Toast width.
pub const COL_W: f32 = 380.0;

/// Toasts' distance from the top edge.
const TOAST_TOP: f32 = 30.0;

const TOAST_GAP: f32 = 8.0;

/// Tallest notification preview image.
const PREVIEW_MAX_H: f32 = 160.0;

const I_VPN_OFF: &str = "\u{f099e}";
const I_CPU: &str = "\u{f061a}";
const I_MEM: &str = "\u{f035b}";
const I_BELL: &str = "\u{f009a}";
const I_AGENT: &str = "\u{f06a9}";
const I_CLOSE: &str = "\u{f0156}";

/// Body text shown per notification (characters).
const BODY_MAX: usize = 320;

pub fn item_icon(it: &Item) -> &'static str {
    match it.source.as_str() {
        "battery" => I_BAT_ALERT,
        "network" => I_OFFLINE,
        "vpn" => I_VPN_OFF,
        "load" if it.id.ends_with("memory") => I_MEM,
        "load" => I_CPU,
        s if s.contains("agent") || s.contains("claude") => I_AGENT,
        _ => I_BELL,
    }
}

/// Per-row interaction state of the feed (keyboard).
#[derive(Default, Clone, Debug)]
pub struct RowUi {
    /// Notification whose menu is open: (item id, entry labels, selected entry).
    pub menu: Option<(String, Vec<String>, usize)>,
    /// Inline reply being typed: (item id, text).
    pub reply: Option<(String, String)>,
    /// Seconds until a dictated reply is sent (any key stops it).
    pub reply_send: Option<u8>,
    /// Leave preview images out (a row that doesn't fit with its image).
    pub no_preview: bool,
    /// Quiet notifications left out of the feed: (count, first apps) for the fold line.
    pub quiet: Option<(usize, String)>,
    /// Quiet ones unfolded: the line before them folds them again.
    pub quiet_open: bool,
    /// The AI can summarize (a provider is configured).
    pub can_summarize: bool,
}

/// Toast surface width; the box sits at `shadow side` and ends `strip_inset` before the edge.
pub fn column_surface_w(t: &Theme) -> u32 {
    let (side, _, _) = shadow_room(t);
    (side + COL_W + t.strip_inset).ceil() as u32
}

/// Toast stack position inside the toast surface.
pub fn toast_box(t: &Theme) -> (f32, f32) {
    let (side, _, _) = shadow_room(t);
    (side, t.strip_inset + TOAST_TOP - toast_top(t))
}

pub fn toast_top(t: &Theme) -> f32 {
    let (_, top, _) = shadow_room(t);
    (t.strip_inset + TOAST_TOP - top).max(0.0)
}

/// Height of a preview image in a text column of width `w`.
fn preview_h(img: &crate::notify::NImage, w: f32) -> f32 {
    (w * img.h as f32 / img.w as f32).clamp(24.0, PREVIEW_MAX_H).round()
}

/// Unix milliseconds of today's local midnight.
pub fn day_start_ms() -> u64 {
    let now = items::unix_now();
    // SAFETY: localtime_r with valid pointers; tm is plain data.
    let tm = unsafe {
        let t = now as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    let since = tm.tm_hour as i64 * 3600 + tm.tm_min as i64 * 60 + tm.tm_sec as i64;
    now.saturating_sub(since as u64) * 1000
}

/// Close glyph right-aligned at `right`; returns (left edge, hit rect).
fn close_glyph(c: &mut Canvas, t: &Theme, right: f32, cy: f32) -> (f32, [f32; 4]) {
    let x = right - 14.0;
    c.text(x, cy, I_CLOSE, icon(14.0), t.muted);
    (x, [x - 6.0, cy - 12.0, 26.0, 24.0])
}

/// One `needs` row (46 px). Returns its height.
fn needs_row(c: &mut Canvas, t: &Theme, it: &Item, x: f32, y: f32, w: f32, hits: &mut Hits) -> f32 {
    let pad = t.pad;
    let rh = 46.0;
    let cy = y + rh / 2.0;
    let urgent = it.urgency == Urgency::Urgent;
    c.text(x + pad, cy, item_icon(it), icon(18.0), if urgent { t.warn } else { t.accent });
    let mut right = x + w - pad;
    hits.push(x, y, w, rh, FeedHit::Item(it.id.clone()));
    if it.dismissable {
        let (l, r) = close_glyph(c, t, right, cy);
        hits.push(r[0], r[1], r[2], r[3], FeedHit::Dismiss(it.id.clone()));
        right = l - 10.0;
    }
    if it.target.is_some() {
        right = button(c, t, right, cy, it.action.as_deref().unwrap_or("Jump"), false) - 10.0;
    }
    let tx = x + pad + 28.0;
    let title_col = if urgent { t.warn } else { t.text };
    let (tf, bf) = (ui(t, t.fs_body, false), num(t, t.fs_small, false));
    let title = fit(c, &it.title, tf, right - tx);
    if it.body.is_empty() {
        c.text(tx, cy, &title, tf, title_col);
    } else {
        c.text(tx, cy - 9.0, &title, tf, title_col);
        let body = fit(c, &it.body, bf, right - tx);
        c.text(tx, cy + 9.0, &body, bf, t.muted);
    }
    rh
}

/// Notification body: styled spans or plain text, capped at [`BODY_MAX`] characters.
/// Returns its height; link pieces go to `links`.
#[allow(clippy::too_many_arguments)]
fn body(c: &mut Canvas, t: &Theme, it: &Item, x: f32, top: f32, w: f32, links: &mut Vec<([f32; 4], String)>) -> f32 {
    let f = ui(t, t.fs_body, false);
    let spans = it.notif.as_ref().map(|n| n.spans.as_slice()).unwrap_or(&[]);
    if spans.is_empty() {
        let text: String = if it.body.chars().count() > BODY_MAX {
            it.body.chars().take(BODY_MAX).collect::<String>() + "…"
        } else {
            it.body.clone()
        };
        return c.text_at(x, top, &text, f, t.text, Some(w), 1.4).1;
    }
    let mut left = BODY_MAX;
    let mut cut: Vec<(String, SpanStyle)> = Vec::new();
    for sp in spans {
        if left == 0 {
            break;
        }
        let n = sp.text.chars().count();
        let mut text: String = sp.text.chars().take(left).collect();
        left = left.saturating_sub(n);
        if left == 0 && n > text.chars().count() {
            text.push('…');
        }
        let color = if sp.link.is_some() { t.accent } else { t.text };
        cut.push((text, SpanStyle { bold: sp.b, italic: sp.i, underline: sp.u || sp.link.is_some(), color }));
    }
    let refs: Vec<(&str, SpanStyle)> = cut.iter().map(|(s, st)| (s.as_str(), *st)).collect();
    let (_, h, boxes) = c.rich_at(x, top, &refs, f, Some(w), 1.4);
    for (i, r) in boxes {
        if let Some(url) = spans.get(i).and_then(|s| s.link.clone()) {
            links.push((r, url));
        }
    }
    h
}

/// One notice (notification style). Returns its height.
#[allow(clippy::too_many_arguments)]
fn notice_row(c: &mut Canvas, t: &Theme, it: &Item, x: f32, y: f32, w: f32, hits: &mut Hits, ru: &RowUi) -> f32 {
    let pad = t.pad;
    let n = it.notif.as_deref();
    let old = it.read && it.urgency != Urgency::Urgent;
    let a0 = c.alpha();
    // Opened (clicked, `[notify] click = "open"`) ones stay, dimmer than read ones.
    c.set_alpha(a0 * if it.opened { 0.4 } else if old { 0.6 } else { 1.0 });
    let mut top_hits: Vec<([f32; 4], FeedHit)> = Vec::new();
    let top = y + 10.0;
    let avatar = n.and_then(|n| n.image).filter(|i| i.avatar);
    match n {
        Some(n) if avatar.is_some() => {
            let a = avatar.unwrap();
            // Loading or unreadable (e.g. an icon name as image-path that no theme has): the
            // app icon or monogram stands in, never an empty circle.
            let shown = c.image(x + pad, top, 34.0, 34.0, 17.0, a.key);
            if !shown {
                app_icon(c, t, x + pad, top, 34.0, n.icon, &n.app);
            }
            // App icon as a small badge on the avatar.
            if shown && let Some(k) = n.icon {
                let (bx, by) = (x + pad + 20.0, top + 20.0);
                let m = c.mark();
                if c.image(bx, by, 16.0, 16.0, 0.0, k) {
                    c.under(m, |c| c.rrect(bx - 1.0, by - 1.0, 18.0, 18.0, 9.0, t.surface));
                }
            }
        }
        Some(n) if n.icon.is_some() || !n.app.is_empty() => app_icon(c, t, x + pad, top, 34.0, n.icon, &n.app),
        _ => {
            c.rrect(x + pad, top, 34.0, 34.0, t.radius, t.surface_hi);
            let ic_col = if it.urgency == Urgency::Urgent { t.warn } else if old { t.muted } else { t.accent };
            c.text(x + pad + 9.0, top + 17.0, item_icon(it), icon(16.0), ic_col);
        }
    }
    let tx = x + pad + 34.0 + 12.0;
    let tw = x + w - tx - pad;
    let (cl, cr) = close_glyph(c, t, x + w - pad, top + 9.0);
    let mf = ui(t, t.fs_label, false);
    let mut meta = label(t, &format!("{} · {}", fit(c, &it.source, mf, 120.0), items::age(it.created)));
    // In a narrow column the title matters more than where it came from.
    if tw < 220.0 && c.measure(&it.title, ui(t, t.fs_body, true)) > cl - 16.0 - c.measure(&meta, mf) - tx {
        meta = label(t, &items::age(it.created));
    }
    let mw = c.measure(&meta, mf);
    c.text(cl - 8.0 - mw, top + 9.0, &meta, mf, t.muted);
    let tf = ui(t, t.fs_body, true);
    let title = fit(c, &it.title, tf, (cl - 16.0 - mw - tx).max(40.0));
    c.text(tx, top + 9.0, &title, tf, t.text);
    let mut bottom = top + 20.0;
    if !it.body.is_empty() {
        let mut links = Vec::new();
        bottom += body(c, t, it, tx, top + 20.0, tw, &mut links);
        top_hits.extend(links.into_iter().map(|(r, u)| (r, FeedHit::Link(u))));
    }
    if let Some(img) = n.and_then(|n| n.image).filter(|i| !i.avatar && !ru.no_preview) {
        let ph = preview_h(&img, tw);
        let r = (t.radius * 0.7).min(8.0);
        if !c.image(tx, bottom + 8.0, tw, ph, r, img.key) {
            c.rrect(tx, bottom + 8.0, tw, ph, r, t.surface_hi);
        }
        bottom += 8.0 + ph;
    }
    if let Some(v) = n.and_then(|n| n.value) {
        let pf = num(t, t.fs_small, false);
        let pct = format!("{v}%");
        let pw = c.measure("100%", pf);
        let bw = tw - pw - 10.0;
        let cy = bottom + 12.0;
        let r = t.radius_pill.min(2.0);
        c.rrect(tx, cy - 2.0, bw, 4.0, r, t.line_strong);
        if v > 0 {
            c.rrect(tx, cy - 2.0, (bw * v as f32 / 100.0).max(2.0), 4.0, r, t.accent);
        }
        c.text(tx + bw + 10.0, cy, &pct, pf, t.muted);
        bottom = cy + 6.0;
    }
    let replying = ru.reply.as_ref().filter(|(id, _)| *id == it.id);
    if let (Some((_, text)), Some(n)) = (replying, n) {
        let cy = bottom + 22.0;
        let fh = 28.0;
        let r = (t.radius * 0.7).min(8.0);
        c.rrect(tx, cy - fh / 2.0, tw, fh, r, t.surface_2);
        c.border(tx, cy - fh / 2.0, tw, fh, r, t.border, t.accent);
        let f = ui(t, t.fs_body, false);
        // One line: line breaks (Shift+Enter) show as ↵.
        let shown = if text.is_empty() { n.reply.clone().unwrap_or_default() } else { text.replace('\n', " ↵ ") };
        // A dictated reply counts down before it is sent.
        let mut room = tw - 24.0;
        if let Some(sec) = ru.reply_send {
            let sf = ui(t, t.fs_small, false);
            let note = format!("sends in {sec} s · any key stops");
            let nw = c.measure(&note, sf);
            c.text(tx + tw - 10.0 - nw, cy, &note, sf, t.accent);
            room -= nw + 16.0;
        }
        // Keep the end of long input visible.
        let mut vis: String = shown.clone();
        while vis.chars().count() > 1 && c.measure(&vis, f) > room {
            vis = vis.chars().skip(1).collect();
        }
        let vw = c.text(tx + 10.0, cy, &vis, f, if text.is_empty() { t.faint } else { t.text });
        let cx = if text.is_empty() { tx + 10.0 } else { tx + 10.0 + vw + 1.0 };
        c.rect(cx, cy - 8.0, 1.5, 16.0, t.accent);
        bottom = cy + fh / 2.0;
    } else if let Some(n) = n {
        // Action buttons (and Reply), as many as fit in one line.
        let mut bx = tx;
        let cy = bottom + 20.0;
        let mut any = false;
        let mut btns: Vec<(&str, FeedHit)> =
            n.actions.iter().map(|a| (a.label.as_str(), FeedHit::Action(it.id.clone(), a.key.clone()))).collect();
        if n.reply.is_some() {
            btns.insert(0, ("Reply", FeedHit::Reply(it.id.clone())));
        }
        for (i, (lbl, hit)) in btns.into_iter().enumerate() {
            let f = ui(t, t.fs_small, i == 0);
            let need = c.measure(lbl, f) + 20.0;
            if bx + need > tx + tw {
                break;
            }
            let bw = button_at(c, t, bx, cy, lbl, i == 0 && !old);
            top_hits.push(([bx, cy - 12.0, bw, 24.0], hit));
            bx += bw + 8.0;
            any = true;
        }
        if any {
            bottom = cy + 12.0;
        }
    } else if it.target.is_some() && !old {
        let cy = bottom + 20.0;
        button(c, t, x + w - pad, cy, it.action.as_deref().unwrap_or("Open"), true);
        bottom = cy + 12.0;
    }
    if let Some((_, entries, sel)) = ru.menu.as_ref().filter(|(id, _, _)| *id == it.id) {
        bottom += 8.0;
        let f = ui(t, t.fs_body, false);
        for (i, e) in entries.iter().enumerate() {
            let ey = bottom;
            if i == *sel {
                c.rrect(tx - 6.0, ey, tw + 12.0, 26.0, (t.radius * 0.7).min(8.0), t.surface_hi);
                c.rect(tx - 6.0, ey + 5.0, 2.0, 16.0, t.accent);
            }
            c.text(tx + 4.0, ey + 13.0, e, f, if i == *sel { t.text } else { t.muted });
            top_hits.push(([tx - 6.0, ey, tw + 12.0, 26.0], FeedHit::Menu(i)));
            bottom += 26.0;
        }
    }
    c.set_alpha(a0);
    let h = bottom + 10.0 - y;
    hits.push(x, y, w, h, FeedHit::Item(it.id.clone()));
    for (r, hit) in top_hits {
        hits.push(r[0], r[1], r[2], r[3], hit);
    }
    hits.push(cr[0], cr[1], cr[2], cr[3], FeedHit::Dismiss(it.id.clone()));
    h
}

/// Scroll state of the panel's notifications (logical px), written back by each paint.
#[derive(Default)]
pub struct FeedScroll {
    /// Shown offset, and where a smooth scroll heads.
    pub scroll: std::cell::Cell<f32>,
    pub target: std::cell::Cell<f32>,
    pub animating: std::cell::Cell<bool>,
    /// Largest offset and view height of the last paint.
    pub max: std::cell::Cell<f32>,
    pub view: std::cell::Cell<f32>,
    /// (item index, top in the content, height) of each notification row of the last paint.
    pub rows: std::cell::RefCell<Vec<(usize, f32, f32)>>,
}

/// The panel's feed at (x, y) in width `w`: needs, then notifications with "Clear all", without
/// a box. `items` sorted (needs first); `sel` indexes into them. The notifications scroll inside
/// the rest of `max_h` (`scroll`). Returns the height used.
#[allow(clippy::too_many_arguments)]
pub fn paint_feed(
    c: &mut Canvas,
    t: &Theme,
    items: &[&Item],
    sel: Option<usize>,
    x: f32,
    y: f32,
    w: f32,
    max_h: f32,
    ru: &RowUi,
    scroll: &FeedScroll,
    hits: &mut Hits,
) -> f32 {
    let pad = t.pad;
    let lf = ui(t, t.fs_label, false);
    let cf = num(t, t.fs_label, false);
    let mut cy = y;
    let needs: Vec<(usize, &&Item)> = items.iter().enumerate().filter(|(_, i)| i.kind == Kind::Needs).collect();
    let notices: Vec<(usize, &&Item)> = items.iter().enumerate().filter(|(_, i)| i.kind == Kind::Notice).collect();
    // Room kept for "+N more" and the fold line of the quiet ones.
    let limit = y + max_h - 24.0 - if ru.quiet.is_some() { 30.0 } else { 0.0 };
    let mut hidden = 0;
    let head = |c: &mut Canvas, cy: f32, title: &str, n: usize| {
        let tw = c.text(x + pad, cy, &label(t, title), lf, t.muted);
        c.text(x + pad + tw + 8.0, cy, &n.to_string(), cf, t.faint);
    };
    if !needs.is_empty() {
        cy += pad + 6.0;
        head(c, cy, "Needs you", needs.len());
        cy += 8.0;
        for (i, it) in &needs {
            if cy + 46.0 > limit {
                hidden += 1;
                continue;
            }
            let m = c.mark();
            let h = needs_row(c, t, it, x, cy, w, hits);
            if sel == Some(*i) {
                selection(c, t, m, x, cy, w, h);
            }
            cy += h;
        }
        cy += 6.0;
    }
    if !needs.is_empty() {
        c.rect(x, cy, w, t.border, t.line);
    }
    cy += pad + 6.0;
    let folded = ru.quiet.as_ref().map_or(0, |q| q.0);
    head(c, cy, "Notifications", notices.len() + folded);
    if !notices.is_empty() || folded > 0 {
        let sf = ui(t, t.fs_small, false);
        // A narrow column: "Clear", and "Summarize" only where the heading leaves room.
        let summarize = ru.can_summarize && notices.len() + folded >= 2;
        let title_w = c.measure(&label(t, "Notifications"), lf) + 8.0 + c.measure(&(notices.len() + folded).to_string(), cf) + 12.0;
        let sw = c.measure("Summarize", sf);
        let room = w - 2.0 * pad - title_w;
        let clear = if c.measure("Clear all", sf) + if summarize { 16.0 + sw } else { 0.0 } <= room { "Clear all" } else { "Clear" };
        let caw = c.measure(clear, sf);
        c.text(x + w - pad - caw, cy, clear, sf, t.muted);
        hits.push(x + w - pad - caw - 6.0, cy - 10.0, caw + 12.0, 20.0, FeedHit::ClearAll);
        if summarize && caw + 16.0 + sw <= room {
            let sx = x + w - pad - caw - 16.0 - sw;
            c.text(sx, cy, "Summarize", sf, t.accent);
            hits.push(sx - 6.0, cy - 10.0, sw + 12.0, 20.0, FeedHit::Summarize);
        }
    }
    cy += 8.0;
    if notices.is_empty() && folded == 0 {
        cy += 16.0;
        c.text(x + pad, cy, "All clear", ui(t, t.fs_body, false), t.faint);
        cy += 16.0;
    }
    let first_quiet = notices.iter().position(|(_, it)| crate::notify::triage::of(it) == crate::notify::triage::Triage::Quiet);
    // The notifications scroll by pixels inside a clipped view (the needs above and the fold
    // line of the quiet ones below stay put); a thin bar on the right shows where the view is.
    let fold_h = if ru.quiet.is_some() { 30.0 } else { 0.0 };
    let list_y = cy;
    let view_h = (y + max_h - 4.0 - fold_h - list_y).max(0.0);
    let off = scroll.scroll.get().clamp(0.0, scroll.max.get().max(0.0));
    let hits_start = hits.len();
    let mut rows = Vec::new();
    c.clip(x, list_y, w, view_h);
    cy = list_y - off;
    for (n, (i, it)) in notices.iter().enumerate() {
        if ru.quiet_open && first_quiet == Some(n) {
            // The unfolded quiet ones: a line that folds them again.
            cy += 4.0;
            c.rect(x + pad, cy, w - 2.0 * pad, t.border, t.line);
            let q = notices.len() - n;
            cy += 14.0;
            let lw = c.text(x + pad, cy, &label(t, "Quiet"), lf, t.faint);
            c.text(x + pad + lw + 8.0, cy, &q.to_string(), cf, t.faint);
            let sf = ui(t, t.fs_small, false);
            let fw2 = c.measure("Fold", sf);
            c.text(x + w - pad - fw2, cy, "Fold", sf, t.muted);
            hits.push(x, cy - 10.0, w, 20.0, FeedHit::QuietFold);
            cy += 8.0;
        }
        let m = c.mark();
        if n > 0 {
            c.rect(x + pad, cy, w - 2.0 * pad, t.border, t.line);
        }
        let h = notice_row(c, t, it, x, cy, w - 8.0, hits, ru);
        if sel == Some(*i) {
            selection(c, t, m, x, cy, w - 8.0, h);
        }
        rows.push((*i, cy - list_y + off, h));
        cy += h;
    }
    c.unclip();
    let content_h = cy - (list_y - off);
    let max = (content_h - view_h).max(0.0);
    scroll.max.set(max);
    scroll.view.set(view_h);
    if off > max {
        scroll.scroll.set(max);
        scroll.target.set(scroll.target.get().min(max));
    }
    *scroll.rows.borrow_mut() = rows;
    hits.clip_from(hits_start, [x, list_y, w, view_h]);
    if max > 0.5 && view_h > 20.0 {
        let th = (view_h * view_h / content_h).max(24.0);
        let ty = list_y + (view_h - th) * (off.min(max) / max);
        c.rrect(x + w - 6.0, list_y, 3.0, view_h, 1.5, t.line);
        c.rrect(x + w - 6.0, ty, 3.0, th, 1.5, t.muted);
    }
    cy = list_y + view_h;
    // Folded quiet notifications: one line (selectable as the row after the last item).
    if let Some((q, apps)) = &ru.quiet {
        let h = 30.0;
        let m = c.mark();
        if notices.len() + hidden > 0 {
            c.rect(x + pad, cy, w - 2.0 * pad, t.border, t.line);
        }
        let mid = cy + h / 2.0;
        let f = ui(t, t.fs_small, false);
        let text = if apps.is_empty() { format!("{q} quiet") } else { format!("{q} quiet · {apps}") };
        let tl = fit(c, &text, f, w - 2.0 * pad - 20.0);
        c.text(x + pad, mid, &tl, f, t.muted);
        let g = "\u{f0140}";
        let gw = c.measure(g, icon(14.0));
        c.text(x + w - pad - gw, mid, g, icon(14.0), t.faint);
        if sel == Some(items.len()) {
            selection(c, t, m, x, cy, w, h);
        }
        hits.push(x, cy, w, h, FeedHit::QuietFold);
        cy += h;
    }
    cy + 6.0 - y
}

// Toasts

/// Paints toasts stacked from (x, y); returns the total height.
pub fn paint_toasts(c: &mut Canvas, t: &Theme, items: &[&Item], x: f32, y: f32, vis: f32) -> (f32, Hits) {
    let mut hits = Hits::default();
    enter(c, t, vis);
    let mut cy = y;
    for it in items {
        let start = c.mark();
        let mut toast_hits = Hits::default();
        let h = match it.kind {
            Kind::Needs => {
                let mut it2 = (*it).clone();
                it2.dismissable = true; // a toast can always be closed
                needs_row(c, t, &it2, x, cy, COL_W, &mut toast_hits)
            }
            Kind::Notice => notice_row(c, t, it, x, cy, COL_W, &mut toast_hits, &RowUi::default()),
        };
        let border = if it.urgency == Urgency::Urgent { t.warn } else { t.line };
        c.under(start, |c| {
            shadow(c, t, x, cy, COL_W, h, t.radius);
            c.rrect(x, cy, COL_W, h, t.radius, t.surface);
            c.border(x, cy, COL_W, h, t.radius, t.border, border);
        });
        hits.extend(toast_hits);
        cy += h + TOAST_GAP;
    }
    leave(c);
    ((cy - y - TOAST_GAP).max(0.0), hits)
}
