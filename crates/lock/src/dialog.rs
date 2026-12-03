//! The polkit dialog (luneo-lock --polkit): a centred card over a dimmed output.
//!
//! Title, the action's message, program and action id, the user to authenticate as, the
//! password field, one status line (PAM error, PAM info such as the fingerprint prompt) and a
//! key hint. The field is only live while PAM asks for an answer; before that (fingerprint)
//! typing is kept and sent with Enter once the prompt arrives.

use luneo_render::theme::{ICON_FONT, Theme};
use luneo_render::{Font, Rgba};

use crate::view::{I_FINGER, I_LOCK, Paint, font};

const I_SHIELD: &str = "\u{f0483}";

#[derive(Clone, Debug, Default)]
pub struct Model {
    pub message: String,
    pub action: String,
    pub program: Option<String>,
    pub user: String,
    /// More than one identity: Tab switches.
    pub users: usize,
    pub dots: usize,
    /// PAM waits for an answer (its prompt text, e.g. `Password: `).
    pub prompt: Option<String>,
    /// Enter pressed before the prompt arrived: sent when it does.
    pub queued: bool,
    pub checking: bool,
    pub info: Option<String>,
    pub error: Option<String>,
    pub shake: bool,
}

pub const CARD_W: f32 = 460.0;

/// Greedy word wrap into lines no wider than `max_w`, at most `max_lines` (last one ellipsised).
fn wrap(p: &mut dyn Paint, s: &str, f: Font, max_w: f32, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for para in s.lines() {
        let mut cur = String::new();
        for word in para.split_whitespace() {
            let cand = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if p.measure(&cand, f) <= max_w || cur.is_empty() {
                cur = cand;
            } else {
                lines.push(std::mem::replace(&mut cur, word.to_string()));
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(l) = lines.last_mut() {
            l.push('…');
        }
    }
    lines.into_iter().map(|l| fit(p, &l, f, max_w)).collect()
}

/// `s` cut with an ellipsis to fit `max_w`.
fn fit(p: &mut dyn Paint, s: &str, f: Font, max_w: f32) -> String {
    if p.measure(s, f) <= max_w {
        return s.to_string();
    }
    let mut chars: Vec<char> = s.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let t: String = chars.iter().collect::<String>() + "…";
        if p.measure(&t, f) <= max_w {
            return t;
        }
    }
    "…".into()
}

/// Paints the whole output (logical size `w`×`h`).
pub fn paint(p: &mut dyn Paint, t: &Theme, m: &Model, w: f32, h: f32) {
    p.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 115));

    let cw = CARD_W.min(w - 32.0);
    let pad = 24.0;
    let inner = cw - 2.0 * pad;
    let title_f = font(t, t.fs_large, false, t.weight_strong);
    let body_f = font(t, t.fs_body, false, 400);
    let small = font(t, t.fs_small, false, 400);
    let icon_f = Font { family: ICON_FONT, size: 18.0, weight: 400 };

    let msg = wrap(p, &m.message, body_f, inner, 4);
    let mut meta: Vec<(String, Rgba)> = Vec::new();
    if let Some(prog) = &m.program {
        meta.push((fit(p, &format!("Program: {prog}"), small, inner), t.muted));
    }
    meta.push((fit(p, &m.action, small, inner), t.faint));

    let line_b = t.fs_body * 1.45;
    let line_s = t.fs_small * 1.5;
    let field_h = 44.0;
    let ch = pad
        + 28.0 // title row
        + 10.0
        + msg.len() as f32 * line_b
        + 8.0
        + meta.len() as f32 * line_s
        + 16.0
        + line_b // user row
        + 8.0
        + field_h
        + 14.0
        + line_s // status
        + if m.error.is_some() && m.info.is_some() { line_s } else { 0.0 }
        + 6.0
        + line_s // hint
        + pad;
    let cx = (w - cw) / 2.0;
    let cy0 = ((h - ch) / 2.0).max(16.0);

    if let Some(s) = t.shadow {
        p.shadow(cx, cy0 + s.dy, cw, ch, t.radius, s.blur * 0.5, s.color);
    }
    p.rrect(cx, cy0, cw, ch, t.radius, t.surface);
    p.border(cx, cy0, cw, ch, t.radius, t.border.max(1.0), t.line_strong);

    let x = cx + pad;
    let mut y = cy0 + pad;
    p.text(x, y + 14.0, I_SHIELD, icon_f, t.accent);
    p.text(x + 28.0, y + 14.0, "Authentication required", title_f, t.text);
    y += 28.0 + 10.0;
    for l in &msg {
        p.text(x, y + line_b / 2.0, l, body_f, t.text);
        y += line_b;
    }
    y += 8.0;
    for (l, c) in &meta {
        p.text(x, y + line_s / 2.0, l, small, *c);
        y += line_s;
    }
    y += 16.0;

    // User row.
    let uw = p.text(x, y + line_b / 2.0, &m.user, font(t, t.fs_body, false, t.weight_strong), t.text);
    if m.users > 1 {
        p.text(x + uw + 10.0, y + line_b / 2.0, "Tab: other user", small, t.faint);
    }
    y += line_b + 8.0;

    // Password field.
    let r = t.radius.min(field_h / 2.0);
    let live = m.prompt.is_some();
    p.rrect(x, y, inner, field_h, r, t.surface_2);
    let edge = if m.shake || m.error.is_some() {
        t.warn
    } else if m.checking {
        t.accent
    } else if live {
        t.line_strong
    } else {
        t.line
    };
    p.border(x, y, inner, field_h, r, t.border.max(1.0), edge);
    let lock_f = Font { family: ICON_FONT, size: 16.0, weight: 400 };
    p.text(x + 14.0, y + field_h / 2.0, I_LOCK, lock_f, t.muted);
    let tx = x + 40.0;
    let tw = inner - 54.0;
    if m.dots == 0 {
        let hint = if m.checking {
            "Checking…".to_string()
        } else if let Some(pr) = &m.prompt {
            let pr = pr.trim().trim_end_matches(':').trim();
            if pr.is_empty() { "Password".into() } else { pr.to_string() }
        } else {
            "Password".into()
        };
        let hint = fit(p, &hint, body_f, tw);
        p.text(tx, y + field_h / 2.0, &hint, body_f, t.faint);
    } else {
        let (d, step) = (8.0, 14.0);
        let n = m.dots.min(((tw / step) as usize).max(1));
        let c = if m.checking || !live { t.muted } else { t.text };
        for i in 0..n {
            p.rrect(tx + i as f32 * step, y + (field_h - d) / 2.0, d, d, d / 2.0, c);
        }
    }
    y += field_h + 14.0;

    // Status: the error (warn), then PAM's info (fingerprint prompt) or a waiting note.
    let mut lines: Vec<(Option<&str>, String, Rgba)> = Vec::new();
    if let Some(e) = &m.error {
        lines.push((None, e.clone(), t.warn));
    }
    if let Some(i) = &m.info {
        let finger = i.to_lowercase().contains("finger");
        lines.push((finger.then_some(I_FINGER), i.clone(), t.muted));
    } else if m.queued && !live {
        lines.push((None, "Sent once the password is asked for".to_string(), t.muted));
    }
    if lines.is_empty() {
        y += line_s;
    }
    for (icon, line, color) in lines {
        let iw = if icon.is_some() { 22.0 } else { 0.0 };
        let line = fit(p, &line, small, inner - iw);
        if let Some(i) = icon {
            p.text(x, y + line_s / 2.0, i, Font { family: ICON_FONT, size: 15.0, weight: 400 }, t.muted);
        }
        p.text(x + iw, y + line_s / 2.0, &line, small, color);
        y += line_s;
    }
    y += 6.0;
    p.text(x, y + line_s / 2.0, "Enter authenticate · Esc cancel", small, t.faint);
}
