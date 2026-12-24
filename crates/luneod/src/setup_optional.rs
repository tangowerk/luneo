//! Setup → Features: luneo's features (optional.rs), each with its switch and, while it is on, its settings. The
//! rows come from the apps' app.toml. Every change is a journaled `config.set` on `[app.ID]`.

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::optional::{self, Line, Manifest, Setting};
use crate::panel::{Hit, Hits};
use crate::setup::{ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

/// `Hit::SetupField(row * FIELDS + k)`: k = 0 ‹, 1 ›.
const FIELDS: usize = 4;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// The text being typed on the selected row.
    typed: Option<String>,
    /// The published row whose action waits for a second Enter.
    confirm: Option<Line>,
}

#[derive(Clone)]
enum Row {
    App(&'static Manifest),
    Setting(&'static Manifest, &'static Setting),
    /// What the app published (a paired device).
    Line(&'static Manifest, Line),
}

fn rows() -> Vec<Row> {
    let settings = |m: &'static Manifest| m.settings.iter().filter(|_| optional::is_on(&m.id)).map(move |s| Row::Setting(m, s));
    let lines = |m: &'static Manifest| {
        let v = if optional::is_on(&m.id) { optional::published(m).rows } else { Vec::new() };
        v.into_iter().map(move |l| Row::Line(m, l))
    };
    optional::all().iter().flat_map(|m| std::iter::once(Row::App(m)).chain(settings(m)).chain(lines(m))).collect()
}

fn set(app: &mut App, key: String, value: Json) {
    let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": value }) };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        note(app, &e.message, true);
    }
}

/// The choice `d` steps away from `cur` (a number written by hand: from the nearest one below).
fn step(choices: &[(Json, String)], cur: &Json, d: i64) -> Option<Json> {
    let below = |c: &(Json, String)| c.0.as_i64().zip(cur.as_i64()).is_some_and(|(a, b)| a < b);
    let at = choices.iter().position(|c| c.0 == *cur).or_else(|| choices.iter().rposition(below)).unwrap_or(0) as i64;
    choices.get((at + d).rem_euclid(choices.len().max(1) as i64) as usize).map(|c| c.0.clone())
}

/// Enter, a click or an arrow on row `i`.
fn change(app: &mut App, i: usize, d: i64) {
    let confirmed = app.ui.setup.optional.confirm.take();
    match rows().get(i) {
        Some(Row::Line(m, l)) => {
            let a = m.actions.iter().find(|a| a.name == l.action);
            if d <= 0 || a.is_none() && !optional::owns(m, &l.action) {
                return;
            }
            if !l.confirm.is_empty() && confirmed.as_ref() != Some(l) {
                app.ui.setup.optional.confirm = Some(l.clone());
                return;
            }
            let params: Json = l.params.clone().into();
            let r = match a {
                Some(a) => optional::run(app, m, a, params, false).map(drop),
                None => crate::actions::run(app, luneo_proto::Call { name: l.action.clone(), params }, false, true, true).map(drop),
            };
            if let Err(e) = r {
                note(app, &e.message, true);
            }
        }
        Some(Row::App(m)) => set(app, format!("app.{}.on", m.id), json!(!optional::is_on(&m.id))),
        Some(Row::Setting(m, s)) if s.action.is_some() => {
            let Some(a) = m.actions.iter().find(|a| Some(&a.name) == s.action.as_ref()) else { return };
            if let Err(e) = optional::run(app, m, a, Json::Null, false) {
                note(app, &e.message, true);
            }
        }
        Some(Row::Setting(m, s)) => {
            let new = match optional::value(&app.core.config, m, s) {
                Json::Bool(b) => Some(json!(!b)),
                Json::String(t) if s.choices.is_empty() => {
                    if d > 0 {
                        app.ui.setup.optional.typed = Some(t);
                    }
                    None
                }
                v => step(&s.choices, &v, d),
            };
            if let Some(v) = new {
                set(app, format!("app.{}.{}", m.id, s.key), v);
            }
        }
        None => {}
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let n = rows().len();
    let sel = app.ui.setup.optional.sel.min(n.saturating_sub(1));
    if let Some(t) = app.ui.setup.optional.typed.as_mut() {
        match k.sym {
            Keysym::Escape => app.ui.setup.optional.typed = None,
            Keysym::BackSpace => drop(t.pop()),
            Keysym::Return | Keysym::KP_Enter => {
                let t = app.ui.setup.optional.typed.take().unwrap_or_default();
                if let Some(Row::Setting(m, s)) = rows().get(sel) {
                    set(app, format!("app.{}.{}", m.id, s.key), json!(t.trim()));
                }
            }
            _ => match k.text.as_deref().filter(|x| !x.is_empty() && !x.chars().any(char::is_control)) {
                Some(x) if t.chars().count() < 400 => t.push_str(x),
                Some(_) => {}
                None => return false,
            },
        }
        return true;
    }
    match k.sym {
        Keysym::Down => select(app, (sel + 1).min(n.saturating_sub(1))),
        Keysym::Up => select(app, sel.saturating_sub(1)),
        Keysym::Escape if app.ui.setup.optional.confirm.is_some() => app.ui.setup.optional.confirm = None,
        Keysym::Left => change(app, sel, -1),
        Keysym::Right | Keysym::Return | Keysym::KP_Enter | Keysym::space => change(app, sel, 1),
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    let (row, d) = match *hit {
        Hit::SetupRow(r) => (r, 1),
        Hit::SetupField(f) => (f / FIELDS, if f % FIELDS == 0 { -1 } else { 1 }),
        _ => return,
    };
    app.ui.setup.optional.typed = None;
    app.ui.setup.optional.sel = row;
    change(app, row, d);
}

pub fn scroll(app: &mut App, delta: i64) {
    let p = &mut app.ui.setup.optional;
    (p.typed, p.confirm) = (None, None);
    p.sel = (p.sel as i64 + delta).clamp(0, rows().len().saturating_sub(1) as i64) as usize;
}

pub fn counts(_app: &App) -> (usize, usize) {
    (0, rows().len())
}

fn texts(r: &Row) -> (&str, &str) {
    match r {
        Row::App(m) => (&m.name, &m.about),
        Row::Setting(_, s) => (&s.label, &s.about),
        Row::Line(_, l) => (&l.label, &l.about),
    }
}

/// More words the search finds row `i` by: its app's.
pub fn words(i: usize) -> String {
    rows().get(i).map_or(String::new(), |r| {
        let (Row::App(m) | Row::Setting(m, _) | Row::Line(m, _)) = r;
        format!("{} {}", m.name, m.words)
    })
}

pub fn search(_app: &App) -> Vec<crate::setup::SearchRow> {
    let row = |(row, r): (usize, &Row)| {
        let (label, what) = texts(r);
        let label = if let Row::Setting(m, _) | Row::Line(m, _) = r { format!("{}: {label}", m.name) } else { label.to_string() };
        crate::setup::SearchRow { row, label, what: what.to_string() }
    };
    rows().iter().enumerate().map(row).collect()
}

pub fn select(app: &mut App, i: usize) {
    app.ui.setup.optional = Page { sel: i, ..Default::default() };
}

pub fn hint(app: &App) -> &'static str {
    match rows().get(app.ui.setup.optional.sel) {
        Some(_) if app.ui.setup.optional.typed.is_some() => "enter save · esc cancel",
        Some(Row::Line(..)) if app.ui.setup.optional.confirm.is_some() => "enter do it · esc keep",
        Some(Row::Line(..)) => "↑↓ move · tab sections",
        Some(Row::Setting(_, s)) if s.action.is_some() => "enter open · tab sections",
        Some(Row::Setting(_, s)) if s.default.is_string() && s.choices.is_empty() => "enter type · tab sections",
        Some(Row::Setting(_, s)) if !s.default.is_boolean() => "‹ › change · tab sections",
        _ => "enter switch · tab sections",
    }
}

pub fn state(app: &App) -> Json {
    let on: serde_json::Map<String, Json> = optional::all().iter().map(|m| (m.id.clone(), json!(optional::is_on(&m.id)))).collect();
    json!({ "on": on, "selected": rows().get(app.ui.setup.optional.sel).map(|r| texts(r).0.to_string()), "confirm": app.ui.setup.optional.confirm.is_some() })
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let list = rows();
    let sel = app.ui.setup.optional.sel.min(list.len().saturating_sub(1));
    let sf = ui(t, t.fs_small, false);
    let row_h = ROW_H + 18.0;
    let vx = crate::setup::value_x(lx, lw);
    let bottom = y + h - 26.0;
    // The selected row stays in view.
    let shown = ((bottom - y - 6.0 - SUB_H) / row_h).floor().max(1.0) as usize;
    let first = (sel + 1).saturating_sub(shown);
    let mut ry = y + 6.0;
    c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, "Features · off: nothing of it runs or shows, its data stays"), ui(t, t.fs_label, false), t.faint);
    ry += SUB_H;
    for (i, r) in list.iter().enumerate().skip(first).take(shown) {
        let is_sel = i == sel;
        let (ly, dy) = (ry + row_h / 2.0 - 9.0, ry + row_h / 2.0 + 11.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(i));
        let f = ui(t, t.fs_body, is_sel);
        let (label, about) = texts(r);
        let tx = lx + 66.0;
        if let Row::App(m) = r {
            c.text(lx + 34.0, ly, &m.glyph, f, if optional::is_on(&m.id) { t.accent } else { t.faint });
        }
        c.text(tx, ly, label, f, t.text);
        // While it is on, how it is doing says more than what it is for.
        let p = if let Row::App(m) = r { optional::is_on(&m.id).then(|| optional::published(m)).filter(|p| !p.status.is_empty()) } else { None };
        let (about, col) = p.as_ref().map_or((about, t.faint), |p| (&*p.status, if p.warn { t.warn } else { t.faint }));
        let ask = if let Row::Line(_, l) = r { app.ui.setup.optional.confirm.as_ref().filter(|x| is_sel && *x == l) } else { None };
        let (about, col) = ask.map_or((about, col), |l| (&*l.confirm, t.warn));
        let about = fit(c, about, sf, lx + lw - tx - 20.0);
        c.text(tx, dy, &about, sf, col);
        let value = match r {
            Row::App(m) => json!(optional::is_on(&m.id)),
            Row::Setting(m, s) => optional::value(&app.core.config, m, s),
            Row::Line(_, l) => json!(l.value),
        };
        match (value, r) {
            (Json::String(v), Row::Line(..)) => {
                let v = fit(c, &v, f, lx + lw - vx - 20.0);
                c.text(vx, ly, &v, f, if is_sel { t.text } else { t.muted });
            }
            (Json::Bool(on), _) => crate::setup_desktop::toggle(c, t, vx, ly, on),
            (_, Row::Setting(_, s)) if s.action.is_some() => {
                c.text(vx, ly, "Open …", f, if is_sel { t.text } else { t.muted });
            }
            (Json::String(v), Row::Setting(_, s)) if s.choices.is_empty() => {
                let w = lx + lw - vx - 20.0;
                match app.ui.setup.optional.typed.as_ref().filter(|_| is_sel) {
                    // Its end stays in view.
                    Some(x) => {
                        let mut from = 0;
                        while let Some((i, _)) = x[from..].char_indices().nth(1).filter(|_| c.measure(&format!("{}▏", &x[from..]), f) > w) {
                            from += i;
                        }
                        c.text(vx, ly, &format!("{}▏", &x[from..]), f, t.accent);
                    }
                    None => {
                        let (v, col) = if v.is_empty() { ("type …", t.faint) } else { (&*v, if is_sel { t.text } else { t.muted }) };
                        let v = fit(c, v, f, w);
                        c.text(vx, ly, &v, f, col);
                    }
                }
            }
            (v, Row::Setting(_, s)) => {
                let plain = || v.as_str().map_or_else(|| v.to_string(), str::to_string);
                let name = s.choices.iter().find(|x| x.0 == v).map_or_else(plain, |x| x.1.clone());
                let col = if is_sel { t.text } else { t.muted };
                let w = c.text(vx, ly, "‹", f, col);
                hits.push(vx - 8.0, ry, w + 16.0, row_h, Hit::SetupField(i * FIELDS));
                let w = c.text(vx + 20.0, ly, &name, f, col);
                c.text(vx + 32.0 + w, ly, "›", f, col);
                hits.push(vx + 24.0 + w, ry, 24.0, row_h, Hit::SetupField(i * FIELDS + 1));
            }
            _ => {}
        }
        ry += row_h;
    }
    let below = list.len().saturating_sub(first + shown);
    if below > 0 {
        c.text(lx + 66.0, y + h - 9.0, &format!("{below} more below"), sf, t.faint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_step_around() {
        let c: Vec<(Json, String)> = [0, 30, 60].iter().map(|n| (json!(n), String::new())).collect();
        assert_eq!(step(&c, &json!(30), 1), Some(json!(60)));
        assert_eq!(step(&c, &json!(60), 1), Some(json!(0)));
        assert_eq!(step(&c, &json!(0), -1), Some(json!(60)));
        assert_eq!(step(&c, &json!(45), 1), Some(json!(60)), "written by hand");
        assert_eq!(step(&[], &json!(5), 1), None);
        let c = [(json!(""), String::new()), (json!("de"), String::new())];
        assert_eq!((step(&c, &json!("de"), 1), step(&c, &json!("xx"), 1)), (Some(json!("")), Some(json!("de"))));
    }
}
