//! Drawing the card's list, input line, previews and footer.

use super::*;

/// A confirmation's detail line taken apart: `tab: a › [b] › c` (scopes, the chosen one in
/// brackets), `enter <verb>` and `esc <verb>` (the keys), the rest (who, how long, what it can't undo).
#[derive(Debug, Default, PartialEq)]
pub(super) struct ConfirmParts {
    pub(super) scopes: Vec<(String, bool)>,
    pub(super) allow: String,
    pub(super) deny: String,
    pub(super) info: Vec<String>,
}

pub(super) fn confirm_parts(detail: &str) -> ConfirmParts {
    // "allows" → "Allow", "denies" → "Deny", "runs" → "Run", "skips" → "Skip".
    let verb = |v: &str| {
        let v = v.trim();
        let base = v.strip_suffix("ies").map(|b| format!("{b}y")).or_else(|| v.strip_suffix('s').map(str::to_string));
        let base = base.unwrap_or_else(|| v.to_string());
        let mut ch = base.chars();
        ch.next().map(|f| f.to_uppercase().collect::<String>() + ch.as_str()).unwrap_or_default()
    };
    let mut p = ConfirmParts { allow: "Confirm".into(), deny: "Cancel".into(), ..Default::default() };
    for part in detail.split(" · ").map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(list) = part.strip_prefix("tab: ") {
            p.scopes = list
                .split(" › ")
                .map(|n| match n.strip_prefix('[').and_then(|n| n.strip_suffix(']')) {
                    Some(on) => (on.to_string(), true),
                    None => (n.to_string(), false),
                })
                .collect();
        } else if let Some(v) = part.strip_prefix("enter ") {
            p.allow = verb(v);
        } else if let Some(v) = part.strip_prefix("esc ") {
            p.deny = verb(v);
        } else {
            p.info.push(part.to_string());
        }
    }
    p
}

/// The confirmation block: the question large, the scopes as chips (Tab), Enter and Esc as key caps.
/// Returns the Esc cap's rectangle (a click on it declines).
pub(super) fn paint_confirm(c: &mut Canvas, t: &Theme, effect: &str, detail: &str, x: f32, y: f32, w: f32) -> Option<[f32; 4]> {
    let pad = t.pad + 10.0;
    let parts = confirm_parts(detail);
    c.rect(x, y, w, 1.0, t.line);
    let qf = ui_font(t, t.fs_body + 3.0, true);
    let mut q = effect.trim().to_string();
    if let Some(f) = q.get(..1) {
        q = f.to_uppercase() + &q[1..];
    }
    if !q.ends_with('?') {
        q.push('?');
    }
    let mut cy = y + 28.0;
    let q = fit(c, &q, qf, w - 2.0 * pad);
    c.text(x + pad, cy, &q, qf, t.text);
    let kf = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    let r = (t.radius * 0.4).min(4.0);
    if !parts.scopes.is_empty() {
        cy += 32.0;
        let mut cx = x + pad;
        for (name, on) in &parts.scopes {
            let nw = c.measure(name, kf) + 16.0;
            c.border(cx, cy - 11.0, nw, 22.0, r, 1.0, if *on { t.accent } else { t.line_strong });
            c.text(cx + 8.0, cy, name, kf, if *on { t.accent } else { t.muted });
            cx += nw + 6.0;
        }
        if parts.scopes.len() > 1 {
            c.text(cx + 6.0, cy, "Tab changes", kf, t.faint);
        }
    }
    cy += 34.0;
    let cap = |c: &mut Canvas, cx: f32, key: &str, label: &str, filled: bool| -> f32 {
        let lf = ui_font(t, t.fs_body, filled);
        let kw = c.measure(key, kf);
        let bw = 12.0 + kw + 8.0 + c.measure(label, lf) + 12.0;
        if filled {
            c.rrect(cx, cy - 14.0, bw, 28.0, r, t.accent);
        } else {
            c.rrect(cx, cy - 14.0, bw, 28.0, r, t.surface_2);
            c.border(cx, cy - 14.0, bw, 28.0, r, 1.0, t.line_strong);
        }
        c.text(cx + 12.0, cy, key, kf, if filled { t.on_accent } else { t.accent });
        c.text(cx + 12.0 + kw + 8.0, cy, label, lf, if filled { t.on_accent } else { t.text });
        bw
    };
    let mut cx = x + pad;
    cx += cap(c, cx, "⏎", &parts.allow, true) + 10.0;
    let dx = cx;
    let dw = cap(c, cx, "Esc", &parts.deny, false);
    cx += dw + 16.0;
    if !parts.info.is_empty() {
        let info = fit(c, &parts.info.join(" · "), kf, x + w - pad - cx);
        let iw = c.measure(&info, kf);
        c.text((x + w - pad - iw).max(cx), cy, &info, kf, t.muted);
    }
    Some([dx, cy - 14.0, dw, 28.0])
}

pub(super) fn ui_font(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } }
}

/// `s` with the characters at `hl` (char indices) in `hf`/`hcol`. Returns the width.
#[allow(clippy::too_many_arguments)]
pub(super) fn text_hl(c: &mut Canvas, x: f32, cy: f32, s: &str, f: Font, col: luneo_render::Rgba, hl: &[u32], hf: Font, hcol: luneo_render::Rgba) -> f32 {
    if hl.is_empty() {
        return c.text(x, cy, s, f, col);
    }
    let mut cx = x;
    let mut run = String::new();
    let mut run_hl = false;
    for (i, ch) in s.chars().enumerate() {
        let h = hl.binary_search(&(i as u32)).is_ok() && ch != '…';
        if h != run_hl && !run.is_empty() {
            cx += if run_hl { c.text(cx, cy, &run, hf, hcol) } else { c.text(cx, cy, &run, f, col) };
            run.clear();
        }
        run_hl = h;
        run.push(ch);
    }
    if !run.is_empty() {
        cx += if run_hl { c.text(cx, cy, &run, hf, hcol) } else { c.text(cx, cy, &run, f, col) };
    }
    cx - x
}

/// `s` cut with an ellipsis to fit `max_w`.
pub fn fit(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    if c.measure(s, f) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        if c.measure(&cand, f) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

pub(super) fn label(t: &Theme, s: &str) -> String {
    if t.label_upper { s.to_uppercase() } else { s.to_string() }
}

#[allow(clippy::too_many_arguments)]
/// Paints a list row; returns its volume bar (x, width) if it has one.
pub(super) fn row(c: &mut Canvas, t: &Theme, e: &Entry, x: f32, y: f32, w: f32, selected: bool) -> Option<(f32, f32)> {
    let mut bar = None;
    let pad = t.pad + 6.0;
    let cy = y + ROW_H / 2.0;
    if selected {
        if t.selection_edge {
            c.rect(x, y, 2.0, ROW_H, t.accent);
            c.rect(x + 2.0, y, w - 2.0 - t.border, ROW_H, t.surface_2);
        } else {
            c.rrect(x + 6.0, y + 2.0, w - 12.0, ROW_H - 4.0, (t.radius * 0.7).min(10.0), t.surface_hi);
        }
    }
    let mut right = x + w - pad;
    let tag = e.tag.unwrap_or_else(|| e.kind.tag());
    if !tag.is_empty() {
        let lf = ui_font(t, t.fs_label, false);
        let s = label(t, tag);
        let tw = c.measure(&s, lf);
        c.text(right - tw, cy, &s, lf, t.faint);
        right -= 64.0f32.max(tw + 12.0);
    } else if e.level.is_some() {
        // The volume bars stand in one column, with or without a label.
        right -= 64.0;
    }
    if let Some((pct, muted)) = e.level {
        let nf = Font { family: t.font_num, size: t.fs_small, weight: 400 };
        let txt = if muted { "muted".to_string() } else { format!("{pct} %") };
        let slot = c.measure("100 %", nf).max(c.measure("muted", nf));
        let tw = c.measure(&txt, nf);
        c.text(right - tw, cy, &txt, nf, if muted { t.warn } else { t.muted });
        right -= slot + 12.0;
        let bw = 120.0;
        let r = t.radius_pill.min(2.0);
        c.rrect(right - bw, cy - 2.0, bw, 4.0, r, t.line_strong);
        if pct > 0 {
            let fill = if muted { t.faint } else if selected { t.accent } else { t.muted };
            c.rrect(right - bw, cy - 2.0, (bw * pct.min(100) as f32 / 100.0).max(2.0), 4.0, r, fill);
        }
        bar = Some((right - bw, bw));
        right -= bw + 18.0;
    }
    let tf = ui_font(t, t.fs_body, selected);
    let df = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    let mut lx = x + pad;
    if e.kind != Kind::Sub {
        let glyph = match e.kind {
            Kind::App | Kind::Window => None,
            Kind::Theme => Some("\u{f1fc}"),
            Kind::Clip if e.icon.is_none() => Some("\u{f0ea}"),
            Kind::Clip | Kind::Emoji => None,
            Kind::Action => Some(e.glyph.unwrap_or("\u{f0e7}")),
            Kind::Setting => Some("\u{f013}"),
            Kind::Undo => Some("\u{f0e2}"),
            Kind::Calc => Some("\u{f1ec}"),
            Kind::Shell => Some("\u{f120}"),
            Kind::Web => Some("\u{f0ac}"),
            Kind::Ai | Kind::Sub => Some("\u{f06a9}"),
            Kind::Menu | Kind::System => Some(e.glyph.unwrap_or_else(|| menu_glyph(&e.key))),
            Kind::Device => Some(e.glyph.unwrap_or("\u{f00af}")),
            Kind::Net => Some(e.glyph.unwrap_or("\u{f05a9}")),
            Kind::Sound if e.icon.is_some() => None,
            Kind::Sound => Some(e.glyph.unwrap_or("\u{f04c3}")),
            Kind::Key => Some("\u{f030c}"),
            Kind::Optional => e.glyph,
            Kind::File => Some(e.glyph.unwrap_or("\u{f0214}")),
            Kind::Bookmark => Some("\u{f00c0}"),
            Kind::History => Some("\u{f02da}"),
        };
        match glyph {
            Some(g) => {
                let f = Font { family: crate::theme::ICON_FONT, size: 15.0, weight: 400 };
                let gw = c.measure(g, f);
                c.text(lx + (ICON - gw) / 2.0, cy, g, f, if selected { t.accent } else { t.muted });
            }
            None if e.kind == Kind::Emoji => {
                if let Run::Emoji(em) = &e.run {
                    let f = Font { family: t.font_ui, size: 18.0, weight: 400 };
                    let gw = c.measure(em, f);
                    c.text(lx + (ICON - gw) / 2.0, cy, em, f, t.text);
                }
            }
            None if e.kind == Kind::Clip => {
                if let Some(k) = e.icon {
                    let r = (t.radius * 0.3).min(4.0);
                    c.rrect(lx, cy - ICON / 2.0, ICON, ICON, r, t.surface_2);
                    c.image(lx, cy - ICON / 2.0, ICON, ICON, r, k);
                }
            }
            None => panel::app_icon(c, t, lx, cy - ICON / 2.0, ICON, e.icon, &e.title),
        }
        lx += ICON + 12.0;
    }
    let avail = right - lx;
    let title = fit(c, &e.title, tf, avail * if e.detail.is_empty() { 1.0 } else { 0.62 });
    let tw = text_hl(c, lx, cy, &title, tf, t.text, &e.hl, ui_font(t, t.fs_body, true), t.accent);
    if !e.detail.is_empty() {
        let dx = lx + tw + 14.0;
        let d = fit(c, &e.detail, df, right - dx);
        if !d.is_empty() {
            let dw = c.measure(&d, df);
            c.text((right - dw).max(dx), cy, &d, df, if e.warn { t.warn } else { t.muted });
        }
    }
    bar
}

/// Label of a mode in the search field.
pub(super) fn mode_label(m: Mode) -> &'static str {
    match m {
        Mode::All => "",
        Mode::Themes => "Themes",
        Mode::Clipboard => "Clipboard",
        Mode::Emoji => "Emoji",
        Mode::Menu => "System",
        Mode::History => "History",
        Mode::Models => "Model",
        Mode::Keys => "Keys",
        Mode::Setup => "Setup",
        Mode::Bluetooth => "Bluetooth",
        Mode::Audio => "Audio",
        Mode::Network => "Network",
        Mode::Music => "Music",
        Mode::Folder => "Folder",
        Mode::Agents => "Agents",
    }
}

/// A small filled label (mode, AI) at `x`; returns its width with spacing.
pub(super) fn chip(c: &mut Canvas, t: &Theme, x: f32, cy: f32, s: &str) -> f32 {
    let lf = ui_font(t, t.fs_small, true);
    let lw = c.measure(s, lf);
    let h = t.fs_small * 2.0;
    c.rrect(x, cy - h / 2.0, lw + 20.0, h, t.radius_pill.min(h / 2.0), t.accent);
    c.text(x + 10.0, cy, s, lf, t.on_accent);
    lw + 32.0
}

/// Width of the microphone at the right end of the search field.
pub const MIC_W: f32 = 40.0;

/// The search field in the box (x, y, w, h): glyph, mode chip, query with its cursor, hints, and
/// with `mic` (dictation on) the microphone at the right end (`Some(true)`: recording into it).
#[allow(clippy::too_many_arguments)]
pub fn paint_input(c: &mut Canvas, t: &Theme, p: &Palette, x: f32, y: f32, w: f32, h: f32, mic: Option<bool>) {
    paint_input_caret(c, t, p, x, y, w, h, mic, true)
}

/// `caret`: the field takes typed text (false while another input of the card has it, e.g. a chat's).
#[allow(clippy::too_many_arguments)]
pub fn paint_input_caret(c: &mut Canvas, t: &Theme, p: &Palette, x: f32, y: f32, w: f32, h: f32, mic: Option<bool>, caret: bool) {
    if let Some(rec) = mic {
        let (mx, cy) = (x + w - MIC_W, y + h / 2.0);
        let gf = Font { family: crate::theme::ICON_FONT, size: 18.0, weight: 400 };
        let gw = c.measure("\u{f036c}", gf);
        if rec {
            let d = 30.0;
            c.rrect(mx + (MIC_W - d) / 2.0, cy - d / 2.0, d, d, d / 2.0, t.accent);
        }
        c.text(mx + (MIC_W - gw) / 2.0, cy, "\u{f036c}", gf, if rec { t.on_accent } else { t.muted });
    }
    let w = if mic.is_some() { w - MIC_W } else { w };
    let qf = ui_font(t, t.fs_large, false);
    let cy = y + h / 2.0;
    let mut tx = x + 8.0;
    let caret_h = t.fs_large * 1.3;
    let glyph = match p.mode {
        Mode::Clipboard => "\u{f0ea}",
        Mode::Emoji => "\u{f118}",
        Mode::Themes => "\u{f1fc}",
        Mode::Menu => "\u{f011}",
        Mode::History => "\u{f1da}",
        Mode::Models => "\u{f2db}",
        Mode::Keys => "\u{f030c}",
        Mode::Setup => "\u{f013}",
        Mode::Bluetooth => "\u{f00af}",
        Mode::Audio => "\u{f04c3}",
        Mode::Network => "\u{f05a9}",
        Mode::Music => "\u{f075a}",
        Mode::Folder => "\u{f024b}",
        Mode::Agents => "\u{f06a9}",
        Mode::All => "\u{f002}",
    };
    let gf = Font { family: crate::theme::ICON_FONT, size: 18.0, weight: 400 };
    tx += c.text(tx, cy, glyph, gf, t.accent) + 14.0;
    let label = mode_label(p.mode);
    if !label.is_empty() {
        tx += chip(c, t, tx, cy, label);
    }
    let hf = ui_font(t, t.fs_small, false);
    match &p.sub {
        _ if p.secret.is_some() => {
            let label = p.secret.as_ref().map(Secret::label).unwrap_or_default();
            let lw = c.text(tx, cy, &label, qf, t.muted);
            let dots: String = if matches!(p.secret, Some(Secret::Model(_) | Secret::StreamPin(_))) {
                p.query.clone()
            } else {
                "•".repeat(p.query.chars().count().min(40))
            };
            let dw = c.text(tx + lw, cy, &dots, qf, t.text);
            if caret {
                c.rect(tx + lw + dw + 2.0, cy - caret_h / 2.0, 2.0, caret_h, t.accent);
            }
        }
        Some(s) => {
            let crumb = fit(c, &s.title, qf, w - (tx - x) - 40.0);
            let cw = c.text(tx, cy, &crumb, qf, t.muted);
            c.text(tx + cw + 8.0, cy, "›", qf, t.accent);
        }
        None if p.query.is_empty() => {
            if caret {
                c.rect(tx, cy - caret_h / 2.0, 2.0, caret_h, t.accent);
            }
            let hint = match p.mode {
                Mode::All if p.chat => "Ask luneo …",
                Mode::All => "Search apps, windows, actions, settings …",
                Mode::Themes => "Pick a theme",
                Mode::Clipboard => "Search the clipboard history",
                Mode::Emoji => "Search emoji (english or german)",
                Mode::Menu => "Power, toggles, audio, displays",
                Mode::History => "Search your conversations",
                Mode::Models => "Pick the model luneo answers with",
                Mode::Keys => "Search key binds",
                Mode::Setup => "Filter all settings",
                Mode::Bluetooth => "Devices: connect, pair, forget",
                Mode::Audio => "Outputs, inputs, apps",
                Mode::Network => "Wi-Fi, wired, VPN",
                Mode::Music => "Search YouTube",
                Mode::Folder => p.dir_hint.as_str(),
                Mode::Agents => "Filter sessions · claude <project> opens a new one",
            };
            // A narrow panel (a TV set's 720 pixels): the short form.
            let room = x + w - 8.0 - (tx + 8.0);
            let hint = if p.mode == Mode::All && c.measure(hint, qf) > room { hint.split([' ', ',']).next().unwrap_or(hint).to_string() + " …" } else { fit(c, hint, qf, room) };
            let hw = c.text(tx + 8.0, cy, &hint, qf, t.faint);
            // The prefixes (= > ? < @) are listed under F1; each one names itself once typed.
            if p.mode == Mode::All {
                let pre = "F1 keys";
                let pw = c.measure(pre, hf);
                if tx + 8.0 + hw + 24.0 + pw < x + w - 8.0 {
                    c.text(x + w - 8.0 - pw, cy, pre, hf, t.faint);
                }
            }
        }
        None => {
            let mut tx = tx;
            let mut q = p.query.as_str();
            let mut cur = p.cursor.min(q.len());
            if let Some(rest) = q.trim_start().strip_prefix('<') {
                // AI mode: a label instead of the raw prefix.
                tx += chip(c, t, tx, cy, "AI");
                let skip = q.len() - rest.trim_start().len();
                q = rest.trim_start();
                cur = cur.saturating_sub(skip).min(q.len());
            }
            let avail = x + w - 8.0 - tx;
            let shown = fit_tail(c, q, qf, avail);
            // Characters cut at the front (the shown text starts with an ellipsis then).
            let cut = q.chars().count() + usize::from(shown.starts_with('…') && !q.starts_with('…')) - shown.chars().count();
            let cur_chars = q[..cur].chars().count();
            let before: String = if cur_chars <= cut {
                if cut > 0 { "…".into() } else { String::new() }
            } else {
                let vis: String = q.chars().skip(cut).take(cur_chars - cut).collect();
                if cut > 0 { format!("…{vis}") } else { vis }
            };
            if p.all && !shown.is_empty() {
                let sw = c.measure(&shown, qf);
                c.rrect(tx - 3.0, cy - t.fs_large * 0.75, sw + 6.0, t.fs_large * 1.5, 3.0, t.accent.with_alpha(0.28));
            }
            let sw = c.text(tx, cy, &shown, qf, t.text);
            if p.mode == Mode::All
                && let Some(what) = prefix_hint(q)
            {
                c.text(tx + sw + 14.0, cy, what, hf, t.faint);
            }
            let bw = c.measure(&before, qf);
            if caret {
                c.rect(tx + bw + 1.0, cy - caret_h / 2.0, 2.0, caret_h, t.accent);
            }
        }
    }
}

/// What a lone prefix in the search does (shown after it until more is typed).
pub(super) fn prefix_hint(q: &str) -> Option<&'static str> {
    Some(match q.trim() {
        "=" => "calculate, e.g. = 2^10 / 3",
        ">" => "run a command in a terminal",
        "?" => "search the web",
        "@" => "ask an agent session",
        "+" => "pin a note on this workspace",
        _ => return None,
    })
}

/// The workspace chips of the dashboard from (x, y) in width `w`. Returns the height used.
#[allow(clippy::too_many_arguments)]
/// Section label inside the main area; returns the y below it.
pub(crate) fn main_section(c: &mut Canvas, t: &Theme, x: f32, y: f32, title: &str) -> f32 {
    let lf = ui_font(t, t.fs_label, false);
    let cy = y + t.pad + 6.0;
    c.text(x + t.pad + 6.0, cy, &label(t, title), lf, t.muted);
    cy + 14.0
}

/// The main area (x, y, w, h): the AI view, or the list of results / a mode with its preview.
#[allow(clippy::too_many_arguments)]
pub fn paint_main(
    c: &mut Canvas,
    t: &Theme,
    p: &Palette,
    ai: Option<&AiView>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    hits: &mut Hits,
) {
    let pad = t.pad + 6.0;
    if let Some(v) = ai {
        paint_ai(c, t, p, v, x, y + 8.0, w, h - 16.0, hits);
        return;
    }
    let mut cy = y + 6.0;
    let (items, sel, scroll) = match &p.sub {
        Some(s) => (&s.items, s.sel, s.scroll),
        None => (&p.results, p.sel, p.scroll),
    };
    // Bluetooth groups its rows (paired / nearby): headings take about a row each.
    let grouped = p.sub.is_none()
        && (matches!(p.mode, Mode::Bluetooth | Mode::Audio | Mode::Network | Mode::Music | Mode::Agents | Mode::Models)
            || (p.mode == Mode::Keys && p.help_from.is_some())
            || (p.mode == Mode::All && items.iter().any(|e| !e.group.is_empty())));
    // Headings take about a row each: count those in the visible window.
    let fit_rows = ((y + h - 6.0 - cy) / ROW_H).floor() as usize;
    let groups = if grouped {
        let end = (scroll + fit_rows).min(items.len());
        (scroll..end).filter(|&i| !items[i].group.is_empty() && (i == scroll || items[i - 1].group != items[i].group)).count()
    } else {
        0
    };
    let rows = fit_rows.saturating_sub(groups).max(1);
    p.rows.set(rows);
    let mut scroll = scroll;
    follow(&sel, &mut scroll, rows);
    if items.is_empty() {
        c.text(x + pad, cy + ROW_H / 2.0, "No matches", ui_font(t, t.fs_body, false), t.muted);
    }
    let lw = match p.mode {
        Mode::All
        | Mode::Menu
        | Mode::Keys
        | Mode::Setup
        | Mode::Bluetooth
        | Mode::Audio
        | Mode::Network
        | Mode::Music
        | Mode::Folder
        | Mode::History
        | Mode::Models => w.min(LIST_MAX),
        Mode::Clipboard => (w * 0.46).max(CLIP_LIST_W),
        Mode::Agents => (w * 0.6).max(CLIP_LIST_W),
        _ => (w * 0.36).max(PICK_LIST_W),
    };
    let list_top = cy;
    let show_sel = p.area == Area::Main;
    let mut last_group: Option<&str> = None;
    for (i, e) in items.iter().enumerate().skip(scroll).take(rows) {
        if grouped && !e.group.is_empty() && last_group != Some(e.group.as_str()) {
            cy = main_section(c, t, x, cy - 4.0, &e.group) + 2.0;
        }
        last_group = Some(e.group.as_str());
        let bar = row(c, t, e, x, cy, lw, show_sel && i == sel);
        hits.push(x, cy, lw, ROW_H, Hit::Row(i));
        // The bar's hit is a little wider than the bar: 0 % and 100 % are easy to reach.
        if let Some((bx, bw)) = bar {
            hits.push(bx - 8.0, cy, bw + 16.0, ROW_H, Hit::Level(i, bx, bw));
        }
        cy += ROW_H;
    }
    let mut live = None;
    if !matches!(p.mode, Mode::All | Mode::Menu | Mode::Keys | Mode::Bluetooth | Mode::Audio | Mode::Network | Mode::Music | Mode::Folder) {
        if let Some((pv, sw)) = items.get(sel).and_then(|e| e.preview.as_ref()) {
            c.rect(x + lw, list_top, t.border, y + h - list_top - 8.0, t.line);
            let rect = Cell::new(None);
            paint_preview(c, t, pv, sw, x + lw + 8.0, list_top, w - lw - 16.0, y + h - list_top - 8.0, &rect);
            if let (Preview::Session(_, _, _, Some(mon)), Some(r)) = (pv, rect.get()) {
                live = Some((mon.clone(), r));
            }
        }
    }
    *p.live_pic.borrow_mut() = live;
}

/// Footer of the card for the palette state: (hint, note, count).
pub fn footer(p: &Palette, ai: Option<&AiView>, area: Area) -> (String, Option<(String, bool)>, String) {
    let note = p.note.clone();
    let rows = p.rows.get().max(1);
    let (items, scroll) = match &p.sub {
        Some(s) => (&s.items, s.scroll),
        None => (&p.results, p.scroll),
    };
    let n = items.len();
    let count = if n > rows && area == Area::Main && ai.is_none() {
        format!("{}–{} of {n}", scroll + 1, (scroll + rows).min(n))
    } else {
        String::new()
    };
    let hint = match area {
        Area::Left => "enter switch / open · space quick action (mute, Wi-Fi, Bluetooth) · arrows move · esc close".to_string(),
        Area::Right => "enter open · tab actions · del dismiss · ← back · type to search".to_string(),
        Area::Main if p.mode == Mode::All && p.chat && ai.is_none() => "enter asks · tab search · alt+1 2 3 context · ctrl+h history · esc close".to_string(),
        Area::Main if p.mode == Mode::All && p.query.is_empty() && p.sub.is_none() && p.secret.is_none() && ai.is_none() => {
            format!("enter open · ↑↓←→ choose{} · F1 keys · esc close", if crate::optional::part("ai") { " · tab AI" } else { "" })
        }
        Area::Main => match ai {
            Some(v) => {
                let h = if v.busy {
                    "thinking … · esc cancel"
                } else if p.ai_find.is_some() {
                    "type to find · enter/↓ next · ↑ previous · esc ends"
                } else if v.rows.is_empty() && p.query.is_empty() {
                    "follow-up + enter · tab search · shift+↑↓ pick lines · ctrl+c copy · ctrl+n new chat · esc close"
                } else if v.rows.is_empty() {
                    "follow-up + enter · shift+↑↓ or click pick lines · ctrl+c copy · ctrl+f find · esc back"
                } else {
                    "enter on a row runs it · pgup/pgdn scroll · ctrl+f find · esc back"
                };
                let timing = v.turns.last().filter(|_| !v.busy).map(crate::ai::Turn::timing).unwrap_or_default();
                if timing.is_empty() { format!("{h}   {}", v.provider) } else { format!("{h}   {} · {timing}", v.provider) }
            }
            None if matches!(p.secret, Some(Secret::Wifi(_))) => "enter connect · ctrl+v paste · esc cancel".to_string(),
            None if p.secret.is_some() => "enter store · ctrl+v paste · esc cancel".to_string(),
            None => {
                let back = if p.back { "esc back" } else { "esc close" };
                match p.mode {
                    // While filtering, Delete edits the filter text: only an empty filter deletes entries.
                    Mode::Clipboard if !p.query.is_empty() => format!("enter paste · ctrl+c copy · {back}"),
                    Mode::Clipboard => format!("enter paste · ctrl+c copy · del delete · type to filter · {back}"),
                    Mode::Emoji => format!("enter insert · ctrl+c copy · type to filter · {back}"),
                    Mode::Menu if p.sub.is_some() => "enter choose · esc back".to_string(),
                    Mode::Menu => format!("enter run · type to filter · {back}"),
                    Mode::History if !p.query.is_empty() => format!("enter continue · type to filter · {back}"),
                    Mode::History => format!("enter continue · del delete · type to filter · {back}"),
                    Mode::Models => format!("enter use it (also from now on) · type to filter · {back}"),
                    Mode::Folder => format!("enter pick · tab complete · type a name or a path (~/…) · {back}"),
                    Mode::Agents if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::Agents => format!("enter jumps in · tab: test monitor, folder, new session · type to filter · {back}"),
                    Mode::Keys if items.get(p.sel).is_some_and(|e| matches!(e.run, Run::None)) => format!("shown for reference · type to filter · {back}"),
                    Mode::Keys => format!("enter runs the bind · type to filter · {back}"),
                    Mode::Setup => String::new(),
                    Mode::Bluetooth if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::Bluetooth => format!("enter connect / disconnect / pair · tab actions · type to filter · {back}"),
                    Mode::Audio if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::Audio => format!("←→ volume (shift: 1 %) · enter default / mute · tab actions · {back}"),
                    Mode::Music => format!("type to search YouTube · enter plays · space pause · ←→ seek 10 s · del removes from the queue · {back}"),
                    Mode::Network if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::Network => format!("enter connect / disconnect · tab actions · type to filter · {back}"),
                    Mode::Themes => format!("↑↓/click preview · enter/click again apply · type to filter · {back}"),
                    Mode::All if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::All if p.query.is_empty() => "type to search · tab ask luneo · ↑↓→ the apps and notifications · F1 keys · esc close".to_string(),
                    Mode::All if p.chat => "enter asks luneo · tab back to the launcher · esc clear".to_string(),
                    Mode::All => "enter run · → actions · tab ask luneo · esc clear".to_string(),
                }
            }
        },
    };
    (hint, note, count)
}

/// List width in the pickers; the preview takes the rest.
pub(super) const PICK_LIST_W: f32 = 250.0;

/// Clipboard entries are text: a wider list.
pub(super) const CLIP_LIST_W: f32 = 330.0;

/// Picker preview: the background (cover, 16:10) with the theme's colours below. `live`: where a
/// live picture goes (set for a session's live picture).
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_preview(c: &mut Canvas, t: &Theme, pv: &Preview, sw: &[luneo_render::Rgba], x: f32, y: f32, w: f32, h: f32, live: &Cell<Option<[f32; 4]>>) {
    let m = 14.0;
    let (bx, bw) = (x + m * 0.5, w - m * 1.5);
    let by = y + m * 0.5;
    let r = (t.radius * 0.6).min(10.0);
    match pv {
        Preview::Text(s) => {
            let bh = h - m;
            c.rrect(bx, by, bw, bh, r, t.surface_2);
            let f = Font { family: t.font_num, size: t.fs_small, weight: 400 };
            let lh = (t.fs_small * 1.45).round();
            let max = ((bh - 20.0) / lh).floor().max(1.0) as usize;
            let mut lines = Vec::new();
            for para in s.lines() {
                lines.extend(if para.trim().is_empty() { vec![String::new()] } else { wrap(c, para, f, bw - 24.0) });
                if lines.len() > max {
                    break;
                }
            }
            let cut = lines.len() > max;
            lines.truncate(max);
            if cut && let Some(l) = lines.last_mut() {
                *l = fit(c, &format!("{l} …"), f, bw - 24.0);
            }
            for (i, l) in lines.iter().enumerate() {
                c.text(bx + 12.0, by + 10.0 + lh * (i as f32 + 0.5), l, f, t.text);
            }
            return;
        }
        Preview::Session(text, pic, caption, mon) => {
            let bh = h - m;
            c.rrect(bx, by, bw, bh, r, t.surface_2);
            let mut ty = by;
            if let Some((k, pw, ph)) = *pic {
                let iw = bw - 24.0;
                let ih = (iw * ph.max(1) as f32 / pw.max(1) as f32).min(bh * 0.55);
                let iw = ih * pw.max(1) as f32 / ph.max(1) as f32;
                c.rrect(bx + 11.0, by + 11.0, iw + 2.0, ih + 2.0, 4.0, t.line);
                if mon.is_some() {
                    // luneo-wm draws the picture over this (whole px: its rectangle is integral).
                    let (ix, iy) = ((bx + 12.0).round(), (by + 12.0).round());
                    c.rect(ix, iy, iw.round(), ih.round(), luneo_render::Rgba(0, 0, 0, 255));
                    live.set(Some([ix, iy, iw.round(), ih.round()]));
                } else {
                    c.image(bx + 12.0, by + 12.0, iw, ih, 3.0, k);
                }
                let lf = ui_font(t, t.fs_small, false);
                c.text(bx + 12.0, by + 12.0 + ih + 14.0, caption, lf, t.muted);
                ty = by + ih + 34.0;
            }
            paint_preview(c, t, &Preview::Text(text.clone()), sw, x, ty - y + y, w, h - (ty - by), live);
            return;
        }
        Preview::Contain(k) => {
            let bh = h - m;
            c.rrect(bx, by, bw, bh, r, t.surface_2);
            c.image(bx + 8.0, by + 8.0, bw - 16.0, bh - 16.0, 0.0, *k);
            return;
        }
        Preview::Emoji(em, name, group) => {
            let bh = h - m;
            c.rrect(bx, by, bw, bh, r, t.surface_2);
            let f = Font { family: t.font_ui, size: 96.0, weight: 400 };
            let ew = c.measure(em, f);
            let cy = by + bh * 0.42;
            c.text(bx + (bw - ew) / 2.0, cy, em, f, t.text);
            let nf = ui_font(t, t.fs_body, true);
            let n = fit(c, name, nf, bw - 24.0);
            let nw = c.measure(&n, nf);
            c.text(bx + (bw - nw) / 2.0, cy + 80.0, &n, nf, t.text);
            let gf = ui_font(t, t.fs_small, false);
            let g = label(t, group);
            let gw = c.measure(&g, gf);
            c.text(bx + (bw - gw) / 2.0, cy + 104.0, &g, gf, t.faint);
            return;
        }
        _ => {}
    }
    let bh = (bw * 10.0 / 16.0).min(h - m - if sw.is_empty() { 0.0 } else { 34.0 }).round();
    c.rrect(bx, by, bw, bh, r, luneo_render::Rgba(0, 0, 0, 255));
    match pv {
        Preview::Image(k) => {
            c.image(bx, by, bw, bh, r, *k);
        }
        Preview::Procedural(pr) => {
            // The backdrop has no rounding: draw it a corner radius inside.
            c.backdrop(bx + r * 0.3, by + r * 0.3, bw - r * 0.6, bh - r * 0.6, pr.top, pr.bottom, pr.glow);
        }
        _ => {}
    }
    c.border(bx, by, bw, bh, r, t.border.max(1.0), t.line);
    if sw.is_empty() {
        return;
    }
    let n = sw.len() as f32;
    let gap = 6.0;
    let s = ((bw - gap * (n - 1.0)) / n).min(28.0);
    let sy = by + bh + 12.0;
    for (i, col) in sw.iter().enumerate() {
        let sx = bx + i as f32 * (s + gap);
        c.rrect(sx, sy, s, 18.0, (t.radius * 0.4).min(5.0), *col);
        c.border(sx, sy, s, 18.0, (t.radius * 0.4).min(5.0), 1.0, t.line);
    }
}

/// End of `s` (with a leading ellipsis) that fits `max_w`: the input shows what is typed last.
pub(super) fn fit_tail(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
    if c.measure(s, f) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = "…".to_string() + &chars[chars.len() - mid..].iter().collect::<String>();
        if c.measure(&cand, f) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    "…".to_string() + &chars[chars.len() - lo..].iter().collect::<String>()
}
