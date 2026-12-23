//! The AI view: its rows, keys, conversations and how it is drawn.

use super::*;

// ---------------------------------------------------------------------------------------------
// AI view

#[derive(Clone, Debug, PartialEq)]
pub(super) enum AiRow {
    /// Effect, detail line, who waits (the agent, or luneo's own AI).
    Confirm(String, String, String),
    Undo,
}

/// The AI conversation takes the keys (and, outside the panel's AI view, the list area): the
/// query starts with `<` and there is one, or the keyboard is in the panel's AI view.
pub(super) fn ai_view(app: &App) -> bool {
    let Some(p) = app.ui.pal.open.as_ref() else { return false };
    let session = app.core.ai.session.as_ref().is_some_and(|s| !s.headless && !s.turns.is_empty());
    p.secret.is_none() && session && (p.query.trim_start().starts_with('<') || chat_focus(p))
}

/// The keyboard is in the panel's AI view.
pub fn chat_focus(p: &Palette) -> bool {
    p.chat && p.mode == Mode::All && p.sub.is_none() && p.secret.is_none()
}

/// The AI view has a row to confirm or undo (↑↓ move between them).
pub fn ai_has_rows(app: &App) -> bool {
    !ai_rows(app).is_empty()
}

pub(super) fn ai_rows(app: &App) -> Vec<AiRow> {
    let Some(s) = app.core.ai.session.as_ref() else { return Vec::new() };
    if let Some(p) = &s.pending {
        let who = s.agent.clone().unwrap_or_else(|| "luneo's AI".into());
        return vec![AiRow::Confirm(p.effect.clone(), p.detail.clone(), who)];
    }
    if s.busy.is_none() && crate::ai::can_undo(app) { vec![AiRow::Undo] } else { Vec::new() }
}

/// Redraw after AI progress.
pub fn ai_changed(app: &mut App) {
    if is_open(app) {
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.ai_sel = 0;
        }
        draw(app);
    }
}

pub fn key_stored(app: &mut App, provider: &str, result: Result<(), String>) {
    match result {
        Ok(()) => set_note(app, format!("API key for {provider} stored in the keyring"), false),
        Err(e) => set_note(app, e, true),
    }
    if is_open(app) {
        draw(app);
    }
}

/// Ctrl+V text arrived: into the API key field (trimmed) or the query (first line).
pub(super) fn pasted(app: &mut App, t: String) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    if matches!(p.secret, Some(Secret::Wifi(_))) {
        // A password may have meaningful spaces inside; only the line break goes.
        p.query.push_str(t.trim_end_matches(['\r', '\n']));
    } else if p.secret.is_some() {
        p.query.push_str(t.trim());
    }
    if p.secret.is_some() {
        p.cursor = p.query.len();
    } else {
        let line = t.lines().next().unwrap_or("").to_string();
        insert(app, &line);
    }
    draw(app);
}

/// Enter / Esc / arrows while the AI view is shown with an empty prompt. True: handled.
pub(super) fn ai_key(app: &mut App, k: &KeyIn) -> bool {
    if !ai_view(app) {
        return false;
    }
    let empty = app.ui.pal.open.as_ref().is_some_and(|p| matches!(p.query.trim(), "<" | ""));
    if ai_view_key(app, k, empty) {
        return true;
    }
    let rows = ai_rows(app);
    match k.sym {
        // An agent's grant question: Tab picks a narrower access (B-187).
        Keysym::Escape => {
            if crate::ai::is_busy(app) {
                crate::ai::cancel(app);
                return true;
            }
            if app.core.ai.session.as_ref().is_some_and(|s| s.pending.is_some()) {
                crate::ai::decline_one(app, "the user declined");
                return true;
            }
            false
        }
        Keysym::Up | Keysym::Down if !rows.is_empty() => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.ai_sel = (p.ai_sel + if k.sym == Keysym::Down { 1 } else { rows.len() - 1 }) % rows.len();
            }
            true
        }
        // Enter confirms a question of the AI; an answer's changes are undone only by a click on
        // its card's button or Ctrl+Z (an Enter on the empty field must not revert them).
        Keysym::Return | Keysym::KP_Enter if empty => {
            if rows.iter().any(|r| matches!(r, AiRow::Confirm(..))) {
                crate::ai::confirm(app);
            }
            true
        }
        Keysym::z | Keysym::Z if k.ctrl && empty && rows.iter().any(|r| matches!(r, AiRow::Undo)) => {
            undo_answer(app);
            true
        }
        _ => false,
    }
}

/// The panel's two fields (B-208): Tab switches between the launcher and the chat (the text
/// moves along), Enter in the chat asks. True: handled.
pub(super) fn focus_key(app: &mut App, k: &KeyIn) -> bool {
    let pending = app.core.ai.session.as_ref().is_some_and(|s| s.pending.is_some());
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    if p.mode != Mode::All || p.sub.is_some() || p.secret.is_some() || p.area != Area::Main {
        return false;
    }
    match k.sym {
        Keysym::Tab | Keysym::ISO_Left_Tab if !k.ctrl && !k.alt && crate::optional::part("ai") => {
            // An agent's grant question in the chat: Tab picks a narrower access (B-187).
            if p.chat && p.query.is_empty() && pending {
                return false;
            }
            p.chat = !p.chat;
            if !p.chat && p.query.starts_with('<') {
                p.query.clear();
                p.cursor = 0;
            }
            p.note = None;
            search(app);
            true
        }
        Keysym::Return | Keysym::KP_Enter if p.chat && !p.query.trim().is_empty() && !p.query.starts_with('<') => {
            let text = p.query.trim().to_string();
            chatctx::ask(app, text);
            true
        }
        // A hit's actions: → at the end of the launcher's field (Tab switches fields now).
        Keysym::Right if !p.chat && !k.ctrl && p.cursor >= p.query.len() && !p.results.is_empty() => {
            let Some(e) = p.results.get(p.sel).cloned() else { return false };
            let items = sub_actions(&e, app);
            if items.is_empty() {
                return false;
            }
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.sub = Some(Sub { title: e.title.clone(), items, sel: 0, scroll: 0 });
                p.confirm = None;
                p.note = None;
            }
            true
        }
        _ => false,
    }
}

/// From History or Models back to the panel, the keyboard in the chat.
pub(super) fn back_to_chat(app: &mut App) {
    switch_mode(app, Mode::All, false);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.chat = true;
        p.query.clear();
        p.cursor = 0;
        p.area = Area::Main;
        p.ai_scroll.set(0);
    }
    search(app);
}

/// Opens History or Models from the panel (Esc comes back to it).
pub fn open_chat_picker(app: &mut App, mode: Mode) {
    if !is_open(app) {
        open_mode(app, None, mode);
        return;
    }
    switch_mode(app, mode, true);
}

/// A provider's model list arrived: the model switcher shows it (and fetches the next).
pub fn models_arrived(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Models) {
        let base = build_base(app);
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.base = base;
        }
        search(app);
        draw(app);
    }
}

/// A click on one of the panel's fields: the keyboard goes there (the text moves along).
pub fn focus_field(app: &mut App, chat: bool) {
    let chat = chat && crate::optional::part("ai");
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let changed = p.area != Area::Main || (p.mode == Mode::All && p.chat != chat);
    p.area = Area::Main;
    if p.mode == Mode::All && p.sub.is_none() {
        p.chat = chat;
    }
    if changed {
        search(app);
        crate::card::refresh(app);
    }
}

/// Ctrl+N on the panel: a new conversation (the current one stays stored). True: handled.
pub(super) fn new_chat_key(app: &mut App, k: &KeyIn) -> bool {
    let on = app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::All && p.sub.is_none() && p.secret.is_none());
    let pick = app.ui.pal.open.as_ref().is_some_and(|p| matches!(p.mode, Mode::All | Mode::History | Mode::Models) && p.secret.is_none());
    if pick && k.ctrl && matches!(k.sym, Keysym::h | Keysym::H | Keysym::m | Keysym::M) {
        let mode = if matches!(k.sym, Keysym::h | Keysym::H) { Mode::History } else { Mode::Models };
        open_chat_picker(app, mode);
        return true;
    }
    if !(on && k.ctrl && matches!(k.sym, Keysym::n | Keysym::N) && crate::ai::has_chat(app)) {
        return false;
    }
    new_chat(app);
    true
}

/// A new conversation on the panel ("New chat", Ctrl+N).
pub fn new_chat(app: &mut App) {
    crate::ai::new_chat(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query.clear();
        p.cursor = 0;
        p.ai_scroll.set(0);
        p.note = Some(("new chat · the last one is stored".into(), false));
        p.area = Area::Main;
        p.chat = true;
    }
    search(app);
}

/// Reverts every change of the newest answer (its card's Undo, Ctrl+Z).
pub fn undo_answer(app: &mut App) {
    match actions::undo(app, false) {
        Ok(r) => set_note(app, format!("undone: {}", r.effect), false),
        Err(e) => set_note(app, e.message, true),
    }
}

/// Scrolling, search (Ctrl+F) and copy (Ctrl+C) in the AI view. True: handled.
pub(super) fn ai_view_key(app: &mut App, k: &KeyIn, empty: bool) -> bool {
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    let (total, fit, hits) = p.ai_lines.get();
    let page = fit.saturating_sub(1).max(1);
    let max = total.saturating_sub(fit);
    let sc = p.ai_scroll.get();
    match k.sym {
        Keysym::f | Keysym::F if k.ctrl => {
            p.ai_find = Some((String::new(), 0));
            return true;
        }
        Keysym::c | Keysym::C if k.ctrl && p.ai_pick.is_some() => {
            if let Some((text, n)) = ai_picked(p) {
                match crate::clipboard::copy_text(app, &text) {
                    Ok(_) => set_note(app, format!("{n} line{} copied", if n == 1 { "" } else { "s" }), false),
                    Err(e) => set_note(app, e, true),
                }
            }
            return true;
        }
        Keysym::Up | Keysym::Down if k.shift && empty && p.ai_find.is_none() => {
            // Pick lines by keyboard: from the newest line visible, then extend.
            let (total, fit, _) = p.ai_lines.get();
            if total == 0 {
                return true;
            }
            let up = k.sym == Keysym::Up;
            p.ai_pick = Some(match p.ai_pick {
                None => {
                    let last = total - 1 - p.ai_scroll.get().min(total - 1);
                    (last, last)
                }
                Some((a, b)) => (a, if up { b.saturating_sub(1) } else { (b + 1).min(total - 1) }),
            });
            // Keep the head in view.
            let head = p.ai_pick.map_or(0, |x| x.1);
            let end = total - p.ai_scroll.get();
            if head < end.saturating_sub(fit) {
                p.ai_scroll.set(total - (head + fit).min(total));
            } else if head >= end {
                p.ai_scroll.set(total - 1 - head);
            }
            return true;
        }
        Keysym::Escape if p.ai_pick.is_some() && p.ai_find.is_none() => {
            p.ai_pick = None;
            return true;
        }
        Keysym::Return | Keysym::KP_Enter if empty && p.ai_find.is_none() && p.ai_pick.is_some() => {
            // Enter with the pick's head on a fold line opens / closes its output.
            let i = p.ai_pick.map_or(0, |x| x.1);
            let fold = p.ai_text.borrow().get(i).and_then(|l| l.1);
            if let Some(key) = fold {
                if !p.ai_unfold.remove(&key) {
                    p.ai_unfold.insert(key);
                }
                // Lines below move: keep only the fold line picked.
                p.ai_pick = Some((i, i));
                return true;
            }
        }
        Keysym::c | Keysym::C if k.ctrl => {
            let answer = app.core.ai.session.as_ref().and_then(|s| s.turns.last()).map(|t| t.answer.trim().to_string());
            match answer.filter(|a| !a.is_empty()) {
                Some(a) => match crate::clipboard::copy_text(app, &a) {
                    Ok(_) => set_note(app, "answer copied".to_string(), false),
                    Err(e) => set_note(app, e, true),
                },
                None => set_note(app, "no answer to copy".to_string(), true),
            }
            return true;
        }
        Keysym::Page_Up => {
            p.ai_scroll.set((sc + page).min(max));
            return true;
        }
        Keysym::Page_Down => {
            p.ai_scroll.set(sc.saturating_sub(page));
            return true;
        }
        Keysym::Home if empty && p.ai_find.is_none() => {
            p.ai_scroll.set(max);
            return true;
        }
        Keysym::End if empty && p.ai_find.is_none() => {
            p.ai_scroll.set(0);
            return true;
        }
        _ => {}
    }
    let Some((q, hit)) = p.ai_find.as_mut() else { return false };
    match k.sym {
        Keysym::Escape => p.ai_find = None,
        Keysym::BackSpace => {
            q.pop();
            *hit = 0;
        }
        Keysym::Return | Keysym::KP_Enter | Keysym::Up | Keysym::Down if hits > 0 => {
            let back = k.sym == Keysym::Up || k.shift;
            *hit = if back { (*hit + hits - 1) % hits } else { (*hit + 1) % hits };
        }
        Keysym::Return | Keysym::KP_Enter | Keysym::Up | Keysym::Down => {}
        _ => match k.text.as_deref().filter(|t| !k.ctrl && !k.alt && !t.chars().any(char::is_control)) {
            Some(t) => {
                q.push_str(t);
                *hit = 0;
            }
            None => return false,
        },
    }
    true
}

/// Mouse wheel: scrolls the AI view by lines, the list by rows.
pub fn scroll(app: &mut App, dy: f32) {
    let lh = (app.theme.fs_body * 1.5).round();
    let ai = ai_view(app);
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    p.wheel += dy;
    let unit = if ai { lh } else { ROW_H };
    let steps = (p.wheel / unit).trunc() as i32;
    if steps == 0 {
        return;
    }
    p.wheel -= steps as f32 * unit;
    if ai {
        let (total, fit, _) = p.ai_lines.get();
        let sc = p.ai_scroll.get() as i32 - steps;
        p.ai_scroll.set((sc.max(0) as usize).min(total.saturating_sub(fit)));
    } else {
        move_sel(app, (steps.signum() * steps.abs().min(3)) as i64);
    }
    draw(app);
}

/// A click on row `i` of the main list (or the AI view's confirm/undo rows): runs it like
/// Enter.
/// A click on a line of the AI view: a fold line opens / closes its output; otherwise the line
/// is picked (Shift: the range from the picked one), a second click on it drops the pick.
pub fn click_ai_line(app: &mut App, i: usize) {
    let shift = app.mods.shift;
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    p.area = Area::Main;
    let fold = p.ai_text.borrow().get(i).and_then(|l| l.1);
    if let Some(key) = fold.filter(|_| !shift) {
        if !p.ai_unfold.remove(&key) {
            p.ai_unfold.insert(key);
        }
        p.ai_pick = None;
        return;
    }
    p.ai_pick = match p.ai_pick {
        Some((a, _)) if shift => Some((a, i)),
        Some((a, b)) if a == i && b == i => None,
        _ => Some((i, i)),
    };
}

/// The picked lines of the AI view as text.
pub(super) fn ai_picked(p: &Palette) -> Option<(String, usize)> {
    let (a, b) = p.ai_pick?;
    let (a, b) = (a.min(b), a.max(b));
    let lines = p.ai_text.borrow();
    let picked: Vec<&str> = lines.get(a..=b.min(lines.len().saturating_sub(1)))?.iter().map(|l| l.0.as_str()).collect();
    Some((picked.join("\n"), picked.len()))
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// What the AI view shows (copied out of the session for painting).
pub struct AiView {
    pub turns: Vec<crate::ai::Turn>,
    /// Index of `turns[0]` in the session (older turns aren't shown).
    pub(super) turn_base: usize,
    pub busy: bool,
    pub(super) rows: Vec<AiRow>,
    pub provider: String,
}

pub(super) fn ai_view_model(app: &App) -> Option<AiView> {
    if !ai_view(app) {
        return None;
    }
    chat_model(app)
}

/// The conversation's view model whether or not the list area shows it (the panel keeps
/// it visible above a slim row of hits while a follow-up is typed).
pub fn chat_model(app: &App) -> Option<AiView> {
    let s = app.core.ai.session.as_ref()?;
    let n = s.turns.len();
    Some(AiView {
        turns: s.turns[n.saturating_sub(MAX_TURNS)..].to_vec(),
        turn_base: n.saturating_sub(MAX_TURNS),
        busy: s.busy.is_some(),
        rows: ai_rows(app),
        provider: format!("{} · {}", s.provider, s.model),
    })
}

/// Repaints the card after a change of the palette state. Returns whether it drew.
pub fn draw(app: &mut App) -> bool {
    is_open(app) && crate::card::refresh(app)
}

/// The AI view model if the main area shows the conversation.
pub fn ai_model(app: &App) -> Option<AiView> {
    ai_view_model(app)
}

/// A sub list (a row's choices) is open.
pub fn in_sub(p: &Palette) -> bool {
    p.sub.is_some()
}

/// The main area shows the dashboard (empty query in the full search).
pub fn dashboard(app: &App, p: &Palette) -> bool {
    let _ = app;
    p.mode == Mode::All && p.query.is_empty() && p.sub.is_none() && p.secret.is_none() && !p.chat
}

/// Splits `text` into lines that fit `w` (words; long words are cut).
pub(crate) fn wrap(c: &mut Canvas, text: &str, f: Font, w: f32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if c.measure(&cand, f) <= w || line.is_empty() && c.measure(word, f) <= w {
                line = cand;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            if c.measure(word, f) <= w {
                line = word.to_string();
            } else {
                out.push(fit(c, word, f, w));
            }
        }
        out.push(line);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

/// The conversation, bottom-anchored in the list area, with the confirm/undo rows below.
/// Turns kept in the AI view (scrollable).
pub(super) const MAX_TURNS: usize = 30;

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_ai(c: &mut Canvas, t: &Theme, p: &Palette, v: &AiView, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let pad = t.pad + 6.0;
    let bf = ui_font(t, t.fs_body, false);
    let af = ui_font(t, t.fs_body, false);
    let sf = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    let lh = (t.fs_body * 1.5).round();
    let rows_h: f32 = v.rows.iter().map(ai_row_h).sum();
    // A confirmation waits: an accent banner across the top says who (KC 2026-12-19, mockup
    // grant-confirm B: the red key hint in a plain row went unnoticed).
    let (y, h) = match v.rows.iter().find_map(|r| if let AiRow::Confirm(_, _, who) = r { Some(who) } else { None }) {
        Some(who) => {
            c.rect(x, y, w, CONFIRM_BANNER_H, t.accent);
            let bf = ui_font(t, t.fs_body, true);
            let cy = y + CONFIRM_BANNER_H / 2.0;
            c.rrect(x + pad, cy - 4.0, 8.0, 8.0, 4.0, t.on_accent);
            let line = fit(c, &format!("{who} is waiting for you"), bf, w - 2.0 * pad - 18.0);
            c.text(x + pad + 18.0, cy, &line, bf, t.on_accent);
            (y + CONFIRM_BANNER_H, h - CONFIRM_BANNER_H)
        }
        None => (y, h),
    };
    let tw = w - 2.0 * pad;
    // (text, font, colour, indent, fold: the tool output this line opens or closes)
    let mut lines: Vec<(String, Font, luneo_render::Rgba, f32, Option<(usize, usize)>)> = Vec::new();
    // Per line: the answer whose action card it belongs to (B-208 step 4), and the card's Undo line.
    let mut card_of: Vec<Option<usize>> = Vec::new();
    let mut undo_line: Option<usize> = None;
    let undo_row = v.rows.iter().position(|r| matches!(r, AiRow::Undo));
    let n_turns = v.turns.len();
    let kf = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    for (i, turn) in v.turns.iter().enumerate() {
        let mut push = |lines: &mut Vec<_>, l: (String, Font, luneo_render::Rgba, f32, Option<(usize, usize)>), card: Option<usize>| {
            lines.push(l);
            card_of.push(card);
        };
        if i > 0 {
            push(&mut lines, (String::new(), bf, t.muted, 0.0, None), None);
        }
        for l in wrap(c, &turn.ask, bf, tw - 16.0) {
            push(&mut lines, (l, bf, t.muted, 0.0, None), None);
        }
        // What the answer did: one card (its head, the steps, Undo for the newest).
        if !turn.steps.is_empty() {
            let ok = turn.steps.iter().filter(|s| s.ok).count();
            let head = if ok == turn.steps.len() {
                format!("DONE · {} CHANGE{}", ok, if ok == 1 { "" } else { "S" })
            } else if ok == 0 {
                "NOT DONE".to_string()
            } else {
                format!("PARTLY DONE · {ok} OF {}", turn.steps.len())
            };
            push(&mut lines, (head, kf, t.faint, 28.0, None), Some(i));
        }
        for (si, step) in turn.steps.iter().enumerate() {
            let (mark, col) = match (step.ok, step.irreversible) {
                (false, _) => ("×", t.warn),
                (true, false) => ("•", t.accent),
                (true, true) => ("•", t.muted),
            };
            let effect =
                if step.irreversible { format!("{} · not undoable", step.effect) } else { step.effect.clone() };
            for (j, l) in wrap(c, &effect, sf, tw - 56.0).into_iter().enumerate() {
                push(&mut lines, (if j == 0 { format!("{mark} {l}") } else { format!("  {l}") }, sf, col, 28.0, None), Some(i));
            }
            // Claude Code's tool output: one fold line, the output below it when unfolded.
            if let Some(out) = step.output.as_deref() {
                let key = (v.turn_base + i, si);
                let n = out.lines().count();
                let open = p.ai_unfold.contains(&key);
                let head = if open {
                    "− output (enter or click folds)".to_string()
                } else {
                    format!("+ {n} line{} of output", if n == 1 { "" } else { "s" })
                };
                push(&mut lines, (head, sf, t.faint, 44.0, Some(key)), Some(i));
                if open {
                    for l in wrap(c, out, sf, tw - 64.0) {
                        push(&mut lines, (l, sf, t.muted, 52.0, None), Some(i));
                    }
                }
            }
        }
        if !turn.steps.is_empty() && i + 1 == n_turns && undo_row.is_some() {
            undo_line = Some(lines.len());
            push(&mut lines, (String::new(), sf, t.text, 28.0, None), Some(i));
        }
        let answer = turn.answer.trim();
        if !answer.is_empty() {
            for l in wrap(c, answer, af, tw - 16.0) {
                push(&mut lines, (l, af, t.text, 16.0, None), None);
            }
        }
        if let Some(e) = &turn.error {
            for l in wrap(c, e, sf, tw - 16.0) {
                push(&mut lines, (l, sf, t.warn, 16.0, None), None);
            }
        }
        if !turn.done && answer.is_empty() && turn.steps.is_empty() {
            push(&mut lines, ("…".into(), af, t.faint, 16.0, None), None);
        }
        // Who answered, on the first answer shown and when it changes (B-208).
        if !turn.by.is_empty() && (i == 0 || v.turns[i - 1].by != turn.by) {
            push(&mut lines, (fit(c, &turn.by, kf, tw - 16.0), kf, t.faint, 16.0, None), None);
        }
    }
    *p.ai_text.borrow_mut() = lines.iter().map(|l| (l.0.clone(), l.4)).collect();
    let pick = p.ai_pick.map(|(a, b)| (a.min(b), a.max(b)));
    let find = p.ai_find.as_ref();
    let mut fit_n = (((h - rows_h - 8.0) / lh).floor().max(1.0)) as usize;
    let mut cy = y + 6.0 + lh / 2.0;
    if find.is_some() {
        fit_n = fit_n.saturating_sub(1).max(1);
        cy += lh;
    }
    let total = lines.len();
    let (prev_total, _, _) = p.ai_lines.get();
    let mut sc = p.ai_scroll.get();
    if sc > 0 && total > prev_total {
        sc += total - prev_total; // keep the view still while output grows below it
    }
    sc = sc.min(total.saturating_sub(fit_n));
    // Search: lines containing the text (case-insensitive); the current one is scrolled into view.
    let needle = find.map(|(q, _)| q.to_lowercase()).filter(|q| !q.is_empty());
    let matches: Vec<usize> = match &needle {
        Some(q) => lines.iter().enumerate().filter(|(_, l)| l.0.to_lowercase().contains(q)).map(|(i, _)| i).collect(),
        None => Vec::new(),
    };
    let cur = find.and_then(|(_, hit)| matches.get(hit % matches.len().max(1)).copied());
    if let Some(target) = cur {
        let end = total - sc;
        if target < end.saturating_sub(fit_n) || target >= end {
            let end = (target.saturating_sub(fit_n / 2) + fit_n).min(total);
            sc = total - end;
        }
    }
    p.ai_scroll.set(sc);
    p.ai_lines.set((total, fit_n, matches.len()));
    let end = total - sc;
    let start = end.saturating_sub(fit_n);
    if let Some((q, hit)) = find {
        let count = if matches.is_empty() {
            if q.is_empty() { String::new() } else { "no match".into() }
        } else {
            format!("{}/{}", hit % matches.len() + 1, matches.len())
        };
        let bar = format!("Find: {q}▏ {count}");
        c.rrect(x + pad - 6.0, y + 6.0, tw + 12.0, lh, 6.0, t.accent.with_alpha(0.12));
        c.text(x + pad, y + 6.0 + lh / 2.0, &bar, sf, t.text);
        let hint_w = c.measure("enter next · esc ends", sf);
        c.text(x + pad + tw - hint_w, y + 6.0 + lh / 2.0, "enter next · esc ends", sf, t.faint);
    }
    // The action cards behind their lines (the visible part of each).
    let top_y = cy;
    let mut k = start;
    while k < end {
        let Some(card) = card_of[k] else {
            k += 1;
            continue;
        };
        let a = k;
        while k < end && card_of[k] == Some(card) {
            k += 1;
        }
        let (y0, y1) = (top_y + (a - start) as f32 * lh - lh / 2.0, top_y + (k - start) as f32 * lh - lh / 2.0);
        c.rrect(x + pad + 12.0, y0 + 2.0, tw - 12.0, y1 - y0 - 4.0, (t.radius * 0.6).min(8.0), t.surface_2);
        c.rect(x + pad + 12.0, y0 + 8.0, 2.0, y1 - y0 - 16.0, t.accent.with_alpha(0.7));
    }
    let undo_at = undo_line.filter(|&u| u >= start && u < end).map(|u| top_y + (u - start) as f32 * lh);
    for (i, (text, f, col, indent, _)) in lines.into_iter().enumerate().skip(start).take(end - start) {
        if pick.is_some_and(|(a, b)| (a..=b).contains(&i)) {
            c.rrect(x + pad - 4.0, cy - lh / 2.0, tw + 8.0, lh, 4.0, t.accent.with_alpha(0.18));
        }
        hits.push(x, cy - lh / 2.0, w, lh, Hit::AiLine(i));
        if matches.binary_search(&i).is_ok() {
            let a = if Some(i) == cur { 0.30 } else { 0.12 };
            c.rrect(x + pad + indent - 4.0, cy - lh / 2.0, tw - indent + 8.0, lh, 4.0, t.accent.with_alpha(a));
        }
        if !text.is_empty() {
            c.text(x + pad + indent, cy, &text, f, col);
        }
        cy += lh;
    }
    // Scroll hints at the right edge.
    if start > 0 {
        let s = format!("↑ {start}");
        let sw = c.measure(&s, sf);
        c.text(x + w - pad - sw, y + 6.0 + lh / 2.0 + if find.is_some() { lh } else { 0.0 }, &s, sf, t.faint);
    }
    if sc > 0 {
        let s = format!("↓ {sc}");
        let sw = c.measure(&s, sf);
        c.text(
            x + w - pad - sw,
            y + 6.0 + lh / 2.0 + (fit_n as f32 - 1.0) * lh + if find.is_some() { lh } else { 0.0 },
            &s,
            sf,
            t.faint,
        );
    }
    // The newest card's Undo (one for the whole answer): a button in the card; Enter on the
    // empty field runs it while it is selected.
    if let (Some(by), Some(_)) = (undo_at, undo_row) {
        let lf = ui_font(t, t.fs_small, true);
        let label = "↶  Undo all";
        let bw = c.measure(label, lf) + 24.0;
        let bx = x + pad + 28.0;
        let r = (t.radius * 0.4).min(4.0);
        c.border(bx, by - 12.0, bw, 24.0, r, 1.0, t.line_strong);
        c.text(bx + 12.0, by, label, lf, t.text);
        c.text(bx + bw + 12.0, by, "ctrl+z · reverts every change of this answer", sf, t.faint);
        hits.push(bx, by - 12.0, bw, 24.0, Hit::AiUndo);
    }
    let mut ry = y + h - rows_h;
    for (i, r) in v.rows.iter().enumerate() {
        let rh = ai_row_h(r);
        if let AiRow::Confirm(effect, detail, _) = r {
            let deny = paint_confirm(c, t, effect, detail, x, ry, w);
            hits.push(x, ry, w, rh, Hit::Row(i));
            if let Some([dx, dy, dw, dh]) = deny {
                hits.push(dx, dy, dw, dh, Hit::AiDeny);
            }
        }
        ry += rh;
    }
}

pub(super) const CONFIRM_BANNER_H: f32 = 34.0;

pub(super) fn ai_row_h(r: &AiRow) -> f32 {
    match r {
        AiRow::Confirm(_, detail, _) if confirm_parts(detail).scopes.is_empty() => 92.0,
        AiRow::Confirm(..) => 124.0,
        // Drawn in its card.
        AiRow::Undo => 0.0,
    }
}
