//! Setup → Dictation (B-061): dictation on/off, the spoken language, how parts and pauses work,
//! speech sensitivity, the longest recording, warming the speech service up, and the word
//! replacements. Everything lives in `[dictation]` and is written through `config.set` /
//! `config.unset` (journalled). The endpoint and model stay in luneo.toml.

use std::collections::BTreeMap;

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::config::DictationCfg;
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

#[derive(Clone, PartialEq, Debug)]
enum Row {
    Enabled,
    Service,
    Language,
    Preview,
    Segment,
    Send,
    Tap,
    Silence,
    Margin,
    MaxLen,
    Warm,
    /// A replacement (the word it replaces).
    Replace(String),
    /// Typing a new replacement.
    AddReplace,
}

/// Choices for ←→ (the first language means "automatic": luneo's language).
const LANGS: [&str; 12] = ["", "de", "en", "fr", "es", "it", "nl", "pl", "pt", "tr", "sv", "da"];
const SEGMENT_MS: [u32; 8] = [0, 300, 400, 500, 600, 800, 1000, 1500];
const SILENCE_MS: [u32; 7] = [800, 1000, 1500, 2000, 3000, 5000, 8000];
const MARGIN_DB: [u32; 8] = [4, 6, 8, 10, 12, 15, 18, 22];
const MAX_S: [u32; 6] = [30, 60, 120, 300, 600, 1200];

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// The replacement being typed on the "Add" row.
    typed: Option<String>,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.typed = None;
    }
}

fn cfg(app: &App) -> &DictationCfg {
    &app.core.config.dictation
}

fn rows(app: &App) -> Vec<Row> {
    let mut r = vec![Row::Enabled, Row::Service, Row::Language, Row::Preview, Row::Segment, Row::Margin, Row::MaxLen, Row::Send, Row::Tap, Row::Silence, Row::Warm];
    r.extend(cfg(app).replace.keys().map(|k| Row::Replace(k.clone())));
    r.push(Row::AddReplace);
    r
}

/// A row's label and short description, as `paint` draws them.
fn texts(r: &Row) -> (String, &'static str) {
    let (l, w) = match r {
        Row::Enabled => ("Dictation", "speech to text where you are typing"),
        Row::Service => ("Speech service", "luneo-stt, on the NPU"),
        Row::Language => ("Language", "what you speak"),
        Row::Preview => ("Live words", "the words so far, in the display"),
        Row::Segment => ("Text after a pause of", "typed while you go on speaking"),
        Row::Send => ("Send in the panel", "like Enter, after the dictation"),
        Row::Tap => ("Tap the key", "a short press instead of holding"),
        Row::Silence => ("Microphone dictation ends after", "a pause once you have spoken"),
        Row::Margin => ("Speech above room noise", "lower: quiet speech counts too"),
        Row::MaxLen => ("Longest recording", "a dictation stops by itself after this"),
        Row::Warm => ("Warm up at login", "first dictation ~1 s quicker"),
        Row::Replace(from) => return (from.clone(), "as recognised"),
        Row::AddReplace => ("Add a replacement", "a word recognised wrong"),
    };
    (l.into(), w)
}

/// Setup search (KC 2026-12-11): each row's label and short description as painted, with its
/// index in `rows`.
pub fn search(app: &App) -> Vec<crate::setup::SearchRow> {
    rows(app).iter().enumerate().map(|(row, r)| {
        let (label, what) = texts(r);
        crate::setup::SearchRow { row, label, what: what.into() }
    }).collect()
}

/// Selects row `i` (a search hit on this page was opened).
pub fn select(app: &mut App, i: usize) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.dictate;
    p.reset_view();
    p.sel = i.min(n.saturating_sub(1));
}

fn changed(app: &App, r: &Row) -> bool {
    let (c, d) = (cfg(app), DictationCfg::default());
    match r {
        Row::Enabled => c.enabled != d.enabled,
        Row::Language => c.language != d.language,
        Row::Preview => c.preview != d.preview,
        Row::Send => c.send != d.send,
        Row::Tap => c.tap != d.tap,
        Row::Segment => c.segment_ms != d.segment_ms,
        Row::Silence => c.silence_ms != d.silence_ms,
        Row::Margin => c.speech_margin_db != d.speech_margin_db,
        Row::MaxLen => c.max_s != d.max_s,
        Row::Warm => c.warm != d.warm,
        Row::Replace(_) => true,
        Row::Service | Row::AddReplace => false,
    }
}

/// Navigation counts: (settings changed, settings).
pub fn counts(app: &App) -> (usize, usize) {
    let r: Vec<Row> = rows(app).into_iter().filter(|r| !matches!(r, Row::Service | Row::AddReplace)).collect();
    (r.iter().filter(|x| changed(app, x)).count(), r.len())
}

fn key_of(r: &Row) -> Option<&'static str> {
    Some(match r {
        Row::Enabled => "dictation.enabled",
        Row::Language => "dictation.language",
        Row::Preview => "dictation.preview",
        Row::Send => "dictation.send",
        Row::Tap => "dictation.tap",
        Row::Segment => "dictation.segment_ms",
        Row::Silence => "dictation.silence_ms",
        Row::Margin => "dictation.speech_margin_db",
        Row::MaxLen => "dictation.max_s",
        Row::Warm => "dictation.warm",
        Row::Replace(_) => "dictation.replace",
        Row::Service | Row::AddReplace => return None,
    })
}

fn set(app: &mut App, key: &str, value: Option<Json>) {
    let call = match value {
        Some(v) => luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": v }) },
        None => luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": key }) },
    };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        note(app, &e.message, true);
    }
}

/// One step through `list` from `cur` (no wrap-around); a value between choices goes to the
/// neighbour in that direction.
fn step<T: PartialEq + Copy + PartialOrd>(list: &[T], cur: T, d: i64) -> T {
    let i = list.iter().position(|x| *x >= cur).unwrap_or(list.len() - 1) as i64;
    let i = if list.get(i as usize) == Some(&cur) || d < 0 { i + d } else { i };
    list[i.clamp(0, list.len() as i64 - 1) as usize]
}

/// The new value for `r` one step in direction `d` (toggles flip), None: luneo's default.
fn next(app: &App, r: &Row, d: i64) -> Option<Json> {
    let (c, df) = (cfg(app), DictationCfg::default());
    let pick = |v: Json, dv: Json| (v != dv).then_some(v);
    match r {
        Row::Enabled => pick(json!(!c.enabled), json!(df.enabled)),
        Row::Preview => pick(json!(!c.preview), json!(df.preview)),
        Row::Send => pick(json!(!c.send), json!(df.send)),
        Row::Tap => pick(json!(!c.tap), json!(df.tap)),
        Row::Warm => pick(json!(!c.warm), json!(df.warm)),
        Row::Language => {
            let i = LANGS.iter().position(|l| *l == c.language.trim().to_lowercase()).unwrap_or(0) as i64;
            let v = LANGS[(i + d).rem_euclid(LANGS.len() as i64) as usize];
            pick(json!(v), json!(df.language))
        }
        Row::Segment => pick(json!(step(&SEGMENT_MS, c.segment_ms, d)), json!(df.segment_ms)),
        Row::Silence => pick(json!(step(&SILENCE_MS, c.silence_ms, d)), json!(df.silence_ms)),
        Row::Margin => {
            let cur = c.speech_margin_db.round().max(0.0) as u32;
            pick(json!(step(&MARGIN_DB, cur, d) as f64), json!(df.speech_margin_db as f64))
        }
        Row::MaxLen => pick(json!(step(&MAX_S, c.max_s, d)), json!(df.max_s)),
        _ => None,
    }
}

fn change(app: &mut App, r: &Row, d: i64) {
    match r {
        Row::AddReplace => {
            app.ui.setup.dictate.typed.get_or_insert_with(String::new);
        }
        Row::Service | Row::Replace(_) => {}
        _ => {
            if let Some(k) = key_of(r) {
                let v = next(app, r, d);
                set(app, k, v);
            }
        }
    }
}

fn reset(app: &mut App, r: &Row) {
    if let Row::Replace(from) = r {
        let mut map = cfg(app).replace.clone();
        map.remove(from);
        write_replace(app, map);
        note(app, &format!("\"{from}\" is no longer replaced"), false);
        return;
    }
    if !changed(app, r) {
        note(app, "already luneo's default", false);
        return;
    }
    if let Some(k) = key_of(r) {
        set(app, k, None);
        note(app, "back to luneo's default", false);
    }
}

fn write_replace(app: &mut App, map: BTreeMap<String, String>) {
    if map.is_empty() {
        set(app, "dictation.replace", None);
    } else {
        set(app, "dictation.replace", Some(json!(map)));
    }
}

/// `wrong = right` (also `→`, `->`): the word Whisper writes and what it becomes.
fn parse_replace(s: &str) -> Option<(String, String)> {
    let (a, b) = ["→", "->", "="].iter().find_map(|sep| s.split_once(sep))?;
    let (a, b) = (a.trim(), b.trim());
    (!a.is_empty() && !b.is_empty() && a != b).then(|| (a.to_string(), b.to_string()))
}

fn is_toggle(r: &Row) -> bool {
    matches!(r, Row::Enabled | Row::Preview | Row::Send | Row::Tap | Row::Warm)
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.dictate.sel.min(n - 1);
    let r = list[sel].clone();
    if r == Row::AddReplace && app.ui.setup.dictate.typed.is_some() {
        match k.sym {
            Keysym::Escape => app.ui.setup.dictate.typed = None,
            Keysym::BackSpace => {
                if let Some(b) = app.ui.setup.dictate.typed.as_mut() {
                    b.pop();
                }
            }
            Keysym::Return | Keysym::KP_Enter => {
                let buf = app.ui.setup.dictate.typed.take().unwrap_or_default();
                match parse_replace(&buf) {
                    Some((from, to)) => {
                        let mut map = cfg(app).replace.clone();
                        map.insert(from.clone(), to.clone());
                        write_replace(app, map);
                        note(app, &format!("\"{from}\" becomes \"{to}\""), false);
                    }
                    None => {
                        note(app, "type the word as recognised, = and the right one (Bild = Build)", true);
                        app.ui.setup.dictate.typed = Some(buf);
                    }
                }
            }
            _ => match k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) {
                Some(t) => {
                    let b = app.ui.setup.dictate.typed.get_or_insert_with(String::new);
                    if b.chars().count() < 80 {
                        b.push_str(t);
                    }
                }
                None => return matches!(k.sym, Keysym::Up | Keysym::Down) && {
                    app.ui.setup.dictate.typed = None;
                    move_sel(app, k.sym, sel, n);
                    true
                },
            },
        }
        return true;
    }
    // Typing on the "Add" row starts the entry at once.
    if r == Row::AddReplace
        && let Some(t) = k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && *t != " ")
    {
        app.ui.setup.dictate.typed = Some(t.to_string());
        return true;
    }
    match k.sym {
        Keysym::Down | Keysym::Up => move_sel(app, k.sym, sel, n),
        Keysym::Right if !is_toggle(&r) => change(app, &r, 1),
        Keysym::space | Keysym::Return | Keysym::KP_Enter => change(app, &r, 1),
        Keysym::Delete => reset(app, &r),
        _ => return false,
    }
    true
}

fn move_sel(app: &mut App, sym: Keysym, sel: usize, n: usize) {
    app.ui.setup.dictate.sel = if sym == Keysym::Down { (sel + 1).min(n - 1) } else { sel.saturating_sub(1) };
}

/// ← on the page: a step back on choosers; false (to the navigation) elsewhere.
pub fn left(app: &mut App) -> bool {
    app.ui.setup.dictate.typed = None;
    let Some(r) = rows(app).get(app.ui.setup.dictate.sel).cloned() else { return false };
    if is_toggle(&r) || matches!(r, Row::Service | Row::Replace(_) | Row::AddReplace) {
        return false;
    }
    change(app, &r, -1);
    true
}

/// Click targets per row: 0 ‹, 1 ›.
const FIELD: usize = 4;

pub fn click(app: &mut App, hit: &Hit) {
    if let Hit::SetupField(f) = *hit {
        let (r, code) = (f / FIELD, f % FIELD);
        app.ui.setup.dictate.sel = r;
        app.ui.setup.dictate.typed = None;
        if let Some(row) = rows(app).get(r).cloned() {
            change(app, &row, if code == 0 { -1 } else { 1 });
        }
        return;
    }
    if let Hit::SetupRow(r) = *hit {
        let again = app.ui.setup.dictate.sel == r;
        app.ui.setup.dictate.sel = r;
        if again && let Some(row) = rows(app).get(r).cloned() {
            change(app, &row, 1);
        } else if !again {
            app.ui.setup.dictate.typed = None;
        }
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.dictate;
    p.typed = None;
    p.sel = (p.sel as i64 + delta).clamp(0, n as i64 - 1) as usize;
}

pub fn hint(app: &App) -> &'static str {
    match rows(app).get(app.ui.setup.dictate.sel) {
        Some(Row::AddReplace) if app.ui.setup.dictate.typed.is_some() => "enter add · backspace · esc cancel",
        Some(Row::AddReplace) => "type: word = replacement, enter · tab sections",
        Some(Row::Replace(_)) => "del remove · tab sections",
        Some(Row::Service) => "tab sections · esc back",
        Some(r) if is_toggle(r) => "space on/off · del default · tab sections",
        _ => "←→ change · del default · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    json!({
        "selected": rows(app).get(app.ui.setup.dictate.sel).map(|r| format!("{r:?}")),
        "typed": app.ui.setup.dictate.typed,
    })
}

/// Snapshot variant `-replace`: the "Add" row with a replacement being typed.
pub fn snapshot_state(app: &mut App, which: &str) {
    let list = rows(app);
    let p = &mut app.ui.setup.dictate;
    p.typed = None;
    p.sel = match which {
        "-replace" => {
            p.typed = Some("Bild = Build".into());
            list.len() - 1
        }
        _ => list.iter().position(|r| *r == Row::Segment).unwrap_or(0),
    };
}

// ---------------------------------------------------------------------------------------------
// Paint

fn ms(v: u32) -> String {
    if v >= 1000 && v % 100 == 0 { format!("{:.1} s", v as f32 / 1000.0).replace(".0 s", " s") } else { format!("{v} ms") }
}

fn lang_name(code: &str) -> &'static str {
    match code {
        "de" => "German",
        "en" => "English",
        "fr" => "French",
        "es" => "Spanish",
        "it" => "Italian",
        "nl" => "Dutch",
        "pl" => "Polish",
        "pt" => "Portuguese",
        "tr" => "Turkish",
        "sv" => "Swedish",
        "da" => "Danish",
        _ => "detected by the server",
    }
}

/// The speech service as shown: (text, problem).
fn service(app: &App) -> (String, bool) {
    let c = cfg(app);
    let local = c.endpoint.starts_with("http://127.0.0.1") || c.endpoint.starts_with("http://localhost");
    if !local {
        return (format!("remote: {}", c.endpoint), false);
    }
    match crate::dictate::reachable(&c.endpoint) {
        Ok(()) => (format!("running · {}", c.model), false),
        Err(_) => ("not running (luneo doctor shows why)".into(), true),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.dictate;
    let list = rows(app);
    let sel = p.sel.min(list.len() - 1);
    let dc = cfg(app);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let vx = crate::setup::value_x(lx, lw);
    let row_h = ROW_H + 24.0;
    let head_of = |r: &Row| match r {
        Row::Enabled => Some("Dictation · hold Menu while you speak (Super+< on laptops)"),
        Row::Preview => Some("While you speak"),
        Row::Send => Some("When you stop"),
        Row::Warm => Some("Speech service"),
        Row::AddReplace if dc.replace.is_empty() => Some("Replacements"),
        Row::Replace(k) if dc.replace.keys().next() == Some(k) => Some("Replacements"),
        _ => None,
    };
    let bottom = y + h - DETAIL_H;
    let mut sel_end = y + 6.0;
    for r in list.iter().take(sel + 1) {
        sel_end += if head_of(r).is_some() { SUB_H } else { 0.0 } + row_h;
    }
    let mut ry = y + 6.0 - (sel_end - bottom).max(0.0);
    for (i, r) in list.iter().enumerate() {
        if let Some(head) = head_of(r) {
            if ry + SUB_H + row_h > bottom {
                break;
            }
            if ry >= y {
                c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, head), lf, t.faint);
            }
            ry += SUB_H;
        }
        if ry + row_h > bottom {
            break;
        }
        if ry < y {
            ry += row_h;
            continue;
        }
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 10.0, cy + 12.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(i));
        if changed(app, r) && !matches!(r, Row::Replace(_)) {
            c.rrect(lx + 20.0, ly - 3.0, 6.0, 6.0, 3.0, t.accent);
        }
        let label_f = ui(t, t.fs_body, is_sel);
        let off = !dc.enabled && !matches!(r, Row::Enabled | Row::Service);
        let label = |c: &mut Canvas, s: &str| c.text(lx + 36.0, ly, s, label_f, if off { t.muted } else { t.text });
        let mut chooser = |c: &mut Canvas, s: &str| {
            let f = ui(t, t.fs_body, is_sel);
            let w = c.text(vx, ly, &format!("‹  {s}  ›"), f, if is_sel { t.text } else { t.muted });
            let aw = 28.0;
            hits.push(vx - 10.0, ry, aw, row_h, Hit::SetupField(i * FIELD));
            hits.push(vx + w - aw + 10.0, ry, aw, row_h, Hit::SetupField(i * FIELD + 1));
        };
        let what = |c: &mut Canvas, s: &str| {
            let s = fit(c, s, sf, vx - lx - 50.0);
            c.text(lx + 36.0, dy, &s, sf, t.faint);
        };
        let meaning = |c: &mut Canvas, s: &str| {
            let s = fit(c, s, sf, lx + lw - vx - 20.0);
            c.text(vx, dy, &s, sf, t.faint);
        };
        let toggle = |c: &mut Canvas, on: bool| crate::setup_idle::toggle(c, t, vx, ly, on);
        match r {
            Row::Enabled => {
                label(c, "Dictation");
                what(c, "speech to text where you are typing");
                toggle(c, dc.enabled);
                meaning(c, "the panel's microphone starts it too");
            }
            Row::Service => {
                label(c, "Speech service");
                what(c, "luneo-stt, on the NPU");
                let (s, bad) = service(app);
                let s = fit(c, &s, bf, lx + lw - vx - 20.0);
                c.text(vx, ly, &s, ui(t, t.fs_body, is_sel), if bad { t.warn } else if is_sel { t.text } else { t.muted });
                if let Some((a, sv)) = app.core.dictate.timing() {
                    meaning(c, &format!("last: {} of speech in {}", ms(a as u32), ms(sv as u32)));
                }
            }
            Row::Language => {
                label(c, "Language");
                what(c, "what you speak");
                let code = dc.language.trim().to_lowercase();
                if code.is_empty() {
                    let used = crate::dictate::language(app);
                    chooser(c, "automatic");
                    meaning(c, &format!("luneo's language: {}", lang_name(&used)));
                } else {
                    chooser(c, lang_name(&code));
                    meaning(c, "always this language");
                }
            }
            Row::Preview => {
                label(c, "Live words");
                what(c, "the words so far, in the display");
                toggle(c, dc.preview);
                meaning(c, "the part being spoken may still change");
            }
            Row::Segment => {
                label(c, "Text after a pause of");
                what(c, "typed while you go on speaking");
                chooser(c, &if dc.segment_ms == 0 { "never".into() } else { ms(dc.segment_ms) });
                meaning(c, if dc.segment_ms == 0 { "all text at the end" } else { "shorter: sooner, more cuts mid-sentence" });
            }
            Row::Send => {
                label(c, "Send in the panel");
                what(c, "like Enter, after the dictation");
                toggle(c, dc.send);
                meaning(c, if dc.send { "AI and @session at once, replies after 2 s" } else { "you press Enter yourself" });
            }
            Row::Tap => {
                label(c, "Tap the key");
                what(c, "a short press instead of holding");
                toggle(c, dc.tap);
                meaning(c, if dc.tap { "dictates until a pause" } else { "does nothing: hold to talk" });
            }
            Row::Silence => {
                label(c, "Microphone dictation ends after");
                what(c, "a pause once you have spoken");
                chooser(c, &ms(dc.silence_ms));
                meaning(c, "the panel's microphone (and a tap); a click ends it at once");
            }
            Row::Margin => {
                label(c, "Speech above room noise");
                what(c, "lower: quiet speech counts too");
                chooser(c, &format!("{:.0} dB", dc.speech_margin_db));
                meaning(c, "measured continuously while recording");
            }
            Row::MaxLen => {
                label(c, "Longest recording");
                what(c, "a dictation stops by itself after this");
                chooser(c, &if dc.max_s >= 60 { format!("{} min", dc.max_s / 60) } else { format!("{} s", dc.max_s) });
            }
            Row::Warm => {
                label(c, "Warm up at login");
                what(c, "first dictation ~1 s quicker");
                toggle(c, dc.warm);
                meaning(c, "the service then holds ~2.4 GB instead of ~1 GB");
            }
            Row::Replace(from) => {
                let to = dc.replace.get(from).map(String::as_str).unwrap_or("");
                c.text(lx + 36.0, ly, from, label_f, if off { t.muted } else { t.text });
                what(c, "as recognised");
                c.text(vx, ly, &format!("→  {to}"), ui(t, t.fs_body, is_sel), if is_sel { t.text } else { t.muted });
                meaning(c, "whole words, any case");
            }
            Row::AddReplace => {
                c.text(lx + 36.0, ly, "Add a replacement", label_f, if is_sel { t.text } else { t.muted });
                what(c, "a word recognised wrong");
                match (&p.typed, is_sel) {
                    (Some(tx), true) => {
                        let f = ui(t, t.fs_body, true);
                        let s = fit(c, &format!("{tx}▏"), f, lx + lw - vx - 20.0);
                        c.text(vx, ly, &s, f, t.accent);
                        let m = match parse_replace(tx) {
                            Some((a, b)) => format!("\"{a}\" becomes \"{b}\""),
                            None => "word = replacement".into(),
                        };
                        meaning(c, &m);
                    }
                    _ => {
                        c.text(vx, ly, "type: Bild = Build", ui(t, t.fs_body, is_sel), t.faint);
                    }
                }
            }
        }
        ry += row_h;
    }
    // Detail strip.
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let (l1, l2): (&str, &str) = match list.get(sel) {
        Some(Row::Enabled) => (
            "Hold Menu while you speak: the text appears as you go, releasing ends it. The keys are in Setup → Keys.",
            "space on/off · del: luneo's default",
        ),
        Some(Row::Service) => (
            "luneo-stt runs FastFlowLM's Whisper on the NPU. Another server (endpoint, model) is set in luneo.toml [dictation].",
            "luneo doctor checks the driver, the model and the service",
        ),
        Some(Row::Language) => ("Automatic follows luneo's language: the AI setting, else the keyboard layout, else the system locale.", "←→ choose · del: luneo's default"),
        Some(Row::Segment) => (
            "A pause inside your speech sends what you said so far; its text is typed while you go on speaking.",
            "←→ choose · del: luneo's default",
        ),
        Some(Row::Send) => (
            "In the panel: an AI request or @session reply is sent at once, a notification reply after 2 s (any key stops it). Searches never.",
            "space on/off · del: luneo's default",
        ),
        Some(Row::Tap) => (
            "Off: the key is push-to-talk only, a short press records nothing. On: a short press dictates until a pause.",
            "space on/off · del: luneo's default",
        ),
        Some(Row::Margin) => (
            "Speech counts when it is this much louder than the quietest moment of the last 2.5 s (the room's noise).",
            "←→ choose · del: luneo's default",
        ),
        Some(Row::Replace(_)) | Some(Row::AddReplace) => (
            "Replacements fix words after recognition, e.g. names or terms Whisper spells wrong.",
            "type word = replacement + enter · del removes one",
        ),
        _ => ("Dictation types into the panel when it is open, into a Claude Code session, or into the focused window.", "←→ change · space on/off · del: luneo's default"),
    };
    let l1 = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_entry() {
        assert_eq!(parse_replace("Bild = Build"), Some(("Bild".into(), "Build".into())));
        assert_eq!(parse_replace("Luno→luneo"), Some(("Luno".into(), "luneo".into())));
        assert_eq!(parse_replace("a -> b"), Some(("a".into(), "b".into())));
        assert_eq!(parse_replace("= b"), None);
        assert_eq!(parse_replace("same = same"), None);
        assert_eq!(parse_replace("nothing"), None);
    }

    #[test]
    fn steps() {
        assert_eq!(step(&SEGMENT_MS, 600, 1), 800);
        assert_eq!(step(&SEGMENT_MS, 600, -1), 500);
        assert_eq!(step(&SEGMENT_MS, 0, -1), 0);
        assert_eq!(step(&SEGMENT_MS, 700, 1), 800);
        assert_eq!(step(&SEGMENT_MS, 700, -1), 600);
        assert_eq!(ms(1500), "1.5 s");
        assert_eq!(ms(2000), "2 s");
        assert_eq!(ms(600), "600 ms");
    }
}
