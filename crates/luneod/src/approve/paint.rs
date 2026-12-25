//! Paints the approval popup: one template for every question (measured by the same code).

use luneo_render::{Canvas, Font, Rgba};

use super::{Code, LINE, M, PAD, View, W};
use crate::hits::{ApproveHit, Hits};
use crate::theme::Theme;

/// Heights of the code's row and of the choice's.
const CODE_H: f32 = 40.0;
const PICK_H: f32 = 28.0;

fn tint(t: &Theme, a: f32) -> Rgba {
    t.accent.with_alpha(a)
}

/// Paints the popup at (M, M) and returns its height (also used to measure it).
pub(super) fn paint(c: &mut Canvas, t: &Theme, v: &View, held: f32, hits: &mut Hits) -> f32 {
    use crate::draw::{fit, icon, ui};
    let (x0, y0) = (M, M);
    let inner = W - 2.0 * PAD;
    let r = t.radius.clamp(6.0, 14.0);
    // Layout first (heights), painted in the same pass below the frame.
    let mut y = y0;
    let band_h = if v.major.is_some() { 32.0 } else { 0.0 };
    let frame_at = |c: &mut Canvas, h: f32| {
        if v.major.is_some() {
            c.shadow(x0 - 6.0, y0 - 6.0, W + 12.0, h + 12.0, r + 6.0, 8.0, tint(t, 0.22));
            c.rrect(x0, y0, W, h, r, t.surface);
            c.border(x0, y0, W, h, r, 2.0, t.accent);
        } else {
            c.shadow(x0, y0 + 4.0, W, h, r, 10.0, Rgba(0, 0, 0, 160));
            c.rrect(x0, y0, W, h, r, t.surface);
            c.border(x0, y0, W, h, r, 1.0, t.line_strong);
        }
    };
    // Measure pass: the height decides the frame, so paint twice is avoided by computing it
    // from the same layout code with a closure that only advances y.
    let qf = Font { family: t.font_ui, size: 21.0, weight: 500 };
    let body = ui(t, t.fs_body.max(13.0), false);
    let small = ui(t, t.fs_small, false);
    let label_w = 74.0;
    let line_h = |f: Font| f.size * 1.4;
    let head_h = 40.0;
    let q_h = |c: &mut Canvas| c.text_at(0.0, -10_000.0, &v.question, qf, t.text, Some(inner), LINE).1;
    let row_h = |c: &mut Canvas, s: &str| c.text_at(0.0, -10_000.0, s, body, t.text, Some(inner - 24.0 - label_w - 12.0), LINE).1.max(line_h(body));
    let qh = q_h(c);
    let rows_h: Vec<f32> = v.rows.iter().map(|(_, s)| row_h(c, s)).collect();
    // A code (or its field) stands above the rows, the choice of what to share below them.
    let code_h = if v.code.is_some() { CODE_H } else { 0.0 };
    let pick_h = if v.pick.is_some() { PICK_H } else { 0.0 };
    let gaps = (rows_h.len() + usize::from(v.code.is_some()) + usize::from(v.pick.is_some())).saturating_sub(1);
    let box_h = code_h + rows_h.iter().sum::<f32>() + pick_h + 6.0 * gaps as f32 + 20.0;
    let empty = v.rows.is_empty() && v.code.is_none() && v.pick.is_none();
    let box_h = if empty { 0.0 } else { box_h };
    let known_h = if v.known.is_some() { 6.0 + line_h(small) } else { 0.0 };
    // luneo's own questions may have no footer (no scopes, no remember, nothing to add).
    let has_foot = !v.foot.is_empty() || !v.scopes.is_empty() || v.remember.is_some() || v.expires.is_some();
    let foot_h = if has_foot { 1.0 + 44.0 } else { 0.0 };
    let total = band_h + 18.0 + head_h + 14.0 + qh + 12.0 + box_h + known_h + 16.0 + 38.0 + 16.0 + foot_h;
    frame_at(c, total);
    // Band.
    if let Some(why) = &v.major {
        c.clip(x0, y0, W, total);
        c.rrect(x0, y0, W, band_h + r, r, t.accent);
        c.rect(x0, y0 + band_h, W, r, t.surface);
        c.border(x0, y0, W, total, r, 2.0, t.accent);
        c.unclip();
        let bf = ui(t, t.fs_small, true);
        let gx = x0 + PAD;
        c.text(gx, y0 + band_h / 2.0, "\u{f071}", icon(13.0), t.on_accent);
        c.text(gx + 22.0, y0 + band_h / 2.0, &why.to_uppercase(), bf, t.on_accent);
    }
    y += band_h + 18.0;
    // Head: tile, who, count.
    let x = x0 + PAD;
    c.rrect(x, y, head_h, head_h, 10.0, tint(t, 0.16));
    let gw = c.measure(v.glyph, icon(20.0));
    c.text(x + (head_h - gw) / 2.0, y + head_h / 2.0, v.glyph, icon(20.0), t.accent);
    let wx = x + head_h + 12.0;
    let bw = c.text(wx, y + head_h / 2.0, &v.who, ui(t, t.fs_body, true), t.text);
    c.text(wx + bw + 6.0, y + head_h / 2.0, &v.what, body, t.muted);
    if let Some(n) = &v.count {
        let nw = c.measure(n, small) + 16.0;
        let nx = x0 + W - PAD - nw;
        c.border(nx, y, nw, 20.0, 10.0, 1.0, t.line);
        c.text(nx + 8.0, y + 10.0, n, small, t.faint);
    }
    y += head_h + 14.0;
    // Question.
    c.text_at(x, y, &v.question, qf, t.text, Some(inner), LINE);
    y += qh + 12.0;
    // Box.
    if !empty {
        c.rrect(x, y, inner, box_h, 9.0, t.surface_hi);
    }
    let mut ry = y + 10.0;
    let vx = x + 12.0 + label_w + 12.0;
    if let Some((label, code)) = &v.code {
        c.text(x + 12.0, ry + CODE_H / 2.0, label, small, t.muted);
        paint_code(c, t, code, vx, ry + CODE_H / 2.0, x + inner - 12.0 - vx);
        ry += CODE_H + 6.0;
    }
    for ((k, s), h) in v.rows.iter().zip(&rows_h) {
        c.text(x + 12.0, ry + line_h(body) / 2.0, k, small, t.muted);
        c.text_at(x + 12.0 + label_w + 12.0, ry, s, body, t.text, Some(inner - 24.0 - label_w - 12.0), LINE);
        ry += h + 6.0;
    }
    if let Some((label, choice)) = &v.pick {
        let cy = ry + PICK_H / 2.0;
        c.text(x + 12.0, cy, label, small, t.muted);
        // ‹ choice ›: both arrows can be clicked, the choice itself steps on.
        let arrow = ui(t, t.fs_large.min(18.0), false);
        let aw = 24.0;
        c.text(vx + 6.0, cy, "‹", arrow, t.accent);
        hits.push(vx, ry, aw, PICK_H, ApproveHit::Pick(-1));
        let text = fit(c, choice, body, x + inner - 12.0 - vx - 2.0 * aw);
        let tw = c.text(vx + aw, cy, &text, body, t.text);
        c.text(vx + aw + tw + 8.0, cy, "›", arrow, t.accent);
        hits.push(vx + aw, ry, tw + aw, PICK_H, ApproveHit::Pick(1));
    }
    y += box_h;
    if let Some(k) = &v.known {
        let s = fit(c, k, small, inner);
        c.text(x, y + 6.0 + line_h(small) / 2.0, &s, small, t.faint);
        y += known_h;
    }
    y += 16.0;
    // Buttons: yes (accent), no, Not now on the right.
    let bf = ui(t, t.fs_body.max(13.0), false);
    let kf = Font { family: t.font_num, size: 11.0, weight: 400 };
    let bh = 38.0;
    let button = |c: &mut Canvas, bx: f32, label: &str, key: &str, kind: u8| -> f32 {
        // kind: 0 yes, 1 yes held (significant), 2 plain.
        let lw = c.measure(label, if kind == 0 { ui(t, bf.size, true) } else { bf });
        let kw = c.measure(key, kf) + 8.0;
        let w = 16.0 + lw + 8.0 + kw + 16.0;
        let (fg, kc) = match kind {
            0 => {
                c.rrect(bx, y, w, bh, 9.0, t.accent);
                (t.on_accent, t.on_accent.with_alpha(0.6))
            }
            1 => {
                c.rrect(bx, y, w, bh, 9.0, t.surface_hi);
                if held > 0.0 {
                    c.clip(bx, y, w * held, bh);
                    c.rrect(bx, y, w, bh, 9.0, tint(t, 0.35));
                    c.unclip();
                }
                c.border(bx, y, w, bh, 9.0, 1.0, t.accent);
                (t.accent, t.accent.with_alpha(0.6))
            }
            _ => {
                c.rrect(bx, y, w, bh, 9.0, t.surface_hi);
                c.border(bx, y, w, bh, 9.0, 1.0, t.line_strong);
                (t.text, t.muted)
            }
        };
        c.text(bx + 16.0, y + bh / 2.0, label, if kind == 0 { ui(t, bf.size, true) } else { bf }, fg);
        let kx = bx + 16.0 + lw + 8.0;
        c.border(kx, y + bh / 2.0 - 9.0, kw, 18.0, 4.0, 1.0, kc);
        c.text(kx + 4.0, y + bh / 2.0, key, kf, kc);
        w
    };
    let major = v.major.is_some();
    // Nothing to say yes to (a code to type on the device): only no. A field not filled yet: no accent.
    let nx = if v.yes.is_empty() {
        x
    } else {
        let kind = if v.wait { 2 } else { u8::from(major) };
        let yw = button(c, x, &v.yes, if major { "hold Enter" } else { "Enter" }, kind);
        hits.push(x, y, yw, bh, ApproveHit::Yes);
        x + yw + 10.0
    };
    let nw = button(c, nx, &v.no, "Esc", 2);
    hits.push(nx, y, nw, bh, ApproveHit::No);
    if v.later {
        let label = "Not now · 5 min";
        let lw = c.measure(label, bf) + 16.0 + 8.0 + c.measure("N", kf) + 8.0 + 16.0;
        let lx = x0 + W - PAD - lw;
        button(c, lx, label, "N", 2);
        hits.push(lx, y, lw, bh, ApproveHit::Later);
    }
    y += bh + 16.0;
    if !has_foot {
        return total;
    }
    // Footer.
    c.rect(x0 + 1.0, y, W - 2.0, 1.0, t.line);
    y += 1.0;
    let fy = y + 22.0;
    let mut fx = x;
    if !v.scopes.is_empty() {
        let sx = fx;
        for (name, on) in &v.scopes {
            let w = c.measure(name, small) + 16.0;
            c.border(fx, fy - 11.0, w, 22.0, 6.0, 1.0, if *on { t.accent } else { t.line });
            c.text(fx + 8.0, fy, name, small, if *on { t.accent } else { t.muted });
            fx += w + 4.0;
        }
        hits.push(sx, fy - 12.0, fx - sx, 24.0, ApproveHit::Scope);
        fx += 10.0;
    }
    if let Some(on) = v.remember {
        let s = if on { "☑ remember · Ctrl+R" } else { "☐ remember · Ctrl+R" };
        let w = c.text(fx, fy, s, small, if on { t.accent } else { t.muted });
        hits.push(fx, fy - 12.0, w, 24.0, ApproveHit::Remember);
        fx += w + 14.0;
    }
    if let Some(left) = v.expires {
        let s = format!("expires in {}:{:02}", left.as_secs() / 60, left.as_secs() % 60);
        let w = c.measure(&s, small);
        c.text(x0 + W - PAD - w, fy, &s, small, t.faint);
        let foot = fit(c, &v.foot, small, (inner - w - 14.0).max(40.0));
        c.text(x, fy, &foot, small, t.faint);
        return total;
    }
    let right = if v.scopes.is_empty() { v.foot.clone() } else { format!("tab: narrower · {}", v.foot) };
    let avail = x0 + W - PAD - fx;
    let s = fit(c, &right, small, avail.max(40.0));
    let sw = c.measure(&s, small);
    c.text(if v.scopes.is_empty() && v.remember.is_none() { fx } else { x0 + W - PAD - sw }, fy, &s, small, t.faint);
    total
}

/// A code to compare or type elsewhere (large), or the field a code is typed into; centred on `cy`.
fn paint_code(c: &mut Canvas, t: &Theme, code: &Code, x: f32, cy: f32, w: f32) {
    let nf = |size: f32| Font { family: t.font_num, size, weight: 400 };
    let h = 34.0;
    match code {
        Code::Show(s) => drop(c.text(x, cy, s, nf(26.0), t.text)),
        Code::Digits(typed, n) => {
            let (bw, f) = (28.0, nf(18.0));
            let typed: Vec<char> = typed.chars().collect();
            for i in 0..*n {
                let bx = x + i as f32 * (bw + 6.0);
                let here = i == typed.len();
                c.rrect(bx, cy - h / 2.0, bw, h, 6.0, t.surface);
                c.border(bx, cy - h / 2.0, bw, h, 6.0, 1.0, if here { t.accent } else { t.line_strong });
                if let Some(d) = typed.get(i) {
                    let d = d.to_string();
                    let dw = c.measure(&d, f);
                    c.text(bx + (bw - dw) / 2.0, cy, &d, f, t.text);
                } else if here {
                    c.rect(bx + bw / 2.0 - 1.0, cy - 9.0, 2.0, 18.0, t.accent);
                }
            }
        }
        Code::Text(typed) => {
            c.rrect(x, cy - h / 2.0, w, h, 6.0, t.surface);
            c.border(x, cy - h / 2.0, w, h, 6.0, 1.0, t.accent);
            let tw = c.text(x + 10.0, cy, typed, nf(18.0), t.text);
            c.rect(x + 12.0 + tw, cy - 9.0, 2.0, 18.0, t.accent);
        }
    }
}
