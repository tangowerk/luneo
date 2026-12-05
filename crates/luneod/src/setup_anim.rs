//! Setup → Animations (M12e, SPEC 2026-12-05): Hyprland's two animation options, the animation
//! tree (on/off, speed, curve, style per leaf; leaves without settings inherit from their
//! parent) and the Bézier curves with a curve editor and a play demo. Leaves are written as
//! `[hypr.animation.<leaf>]` (only what differs from luneo's default), curves as
//! `[hypr.curve] name = [x1, y1, x2, y2]`, both through `config.set` / `config.unset` (journalled).

use std::cell::Cell;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use luneo_render::Canvas;
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use toml::{Table, Value};

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, num_font, selection, ui, upper};
use crate::theme::Theme;

/// The animation tree: (leaf, parent).
const TREE: &[(&str, &str)] = &[
    ("global", ""),
    ("windows", "global"),
    ("windowsIn", "windows"),
    ("windowsOut", "windows"),
    ("windowsMove", "windows"),
    ("layers", "global"),
    ("layersIn", "layers"),
    ("layersOut", "layers"),
    ("fade", "global"),
    ("fadeIn", "fade"),
    ("fadeOut", "fade"),
    ("fadeSwitch", "fade"),
    ("fadeShadow", "fade"),
    ("fadeGlow", "fade"),
    ("fadeDim", "fade"),
    ("fadeLayers", "fade"),
    ("fadeLayersIn", "fadeLayers"),
    ("fadeLayersOut", "fadeLayers"),
    ("fadePopups", "fade"),
    ("fadePopupsIn", "fadePopups"),
    ("fadePopupsOut", "fadePopups"),
    ("fadeDpms", "fade"),
    ("border", "global"),
    ("borderangle", "global"),
    ("shadowangle", "global"),
    ("glowangle", "global"),
    ("workspaces", "global"),
    ("workspacesIn", "workspaces"),
    ("workspacesOut", "workspaces"),
    ("specialWorkspace", "workspaces"),
    ("specialWorkspaceIn", "specialWorkspace"),
    ("specialWorkspaceOut", "specialWorkspace"),
    ("zoomFactor", "global"),
    ("monitorAdded", "global"),
];
/// Hyprland's options on this page: (option, label, Hyprland default).
const OPTIONS: [(&str, &str, bool); 2] = [("enabled", "Animations", true), ("workspace_wraparound", "Workspace wraparound", false)];

fn parent(leaf: &str) -> Option<&'static str> {
    TREE.iter().find(|(l, _)| *l == leaf).map(|(_, p)| *p).filter(|p| !p.is_empty())
}

fn depth(leaf: &str) -> usize {
    let mut d = 0;
    let mut cur = leaf;
    while let Some(p) = parent(cur) {
        d += 1;
        cur = p;
    }
    d
}

fn styles(leaf: &str) -> &'static [&'static str] {
    let l = leaf.to_lowercase();
    if l.starts_with("windows") {
        &["", "slide", "slide top", "slide bottom", "slide left", "slide right", "popin", "popin 80%", "popin 87%", "gnomed"]
    } else if l.starts_with("layers") {
        &["", "slide", "slide top", "slide bottom", "slide left", "slide right", "popin", "popin 80%", "fade"]
    } else if l.contains("workspace") {
        &["", "slide", "slidevert", "fade", "slidefade", "slidefade 20%", "slidefadevert", "slidefadevert 20%"]
    } else if l.ends_with("angle") {
        &["", "once", "loop"]
    } else {
        &[]
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Opt(usize),
    Leaf(&'static str),
    AddCurve,
    Curve(String),
}

/// A leaf's settings as shown (own or inherited).
#[derive(Clone, Debug, PartialEq)]
struct Eff {
    enabled: bool,
    speed: f64,
    curve: String,
    style: String,
    /// The leaf (itself or an ancestor) the values come from.
    from: &'static str,
}

#[derive(Clone, Debug)]
enum Form {
    Leaf { leaf: &'static str, enabled: bool, speed: String, curve: String, style: String, field: usize, button: usize },
    Curve { orig: Option<String>, name: String, pts: [String; 4], field: usize, button: usize },
}

#[derive(Default)]
pub struct Page {
    sel: usize,
    scroll: Cell<usize>,
    form: Option<Form>,
    play: Option<Instant>,
}

impl Page {
    pub fn form_closed(&self) -> bool {
        self.form.is_none()
    }
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.scroll.set(0);
        self.form = None;
    }
}

const PLAY: Duration = Duration::from_millis(900);

// ---------------------------------------------------------------------------------------------
// Values

fn merged(app: &App) -> Table {
    crate::hyprconf::merged(&app.core.config.hypr).unwrap_or_default()
}

fn anim_table<'a>(cfg: &'a Table, leaf: &str) -> Option<&'a Table> {
    cfg.get("animation")?.as_table()?.get(leaf)?.as_table()
}

fn num(v: &Value) -> Option<f64> {
    v.as_float().or(v.as_integer().map(|i| i as f64))
}

/// The settings in effect for `leaf`: its own, else the nearest ancestor's (Hyprland's fallback
/// for a leaf without settings: speed 1, curve "default", no style).
fn effective(cfg: &Table, leaf: &'static str) -> Eff {
    let mut cur = leaf;
    loop {
        if let Some(t) = anim_table(cfg, cur) {
            return Eff {
                enabled: t.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                speed: t.get("speed").and_then(num).unwrap_or(1.0),
                curve: t.get("curve").and_then(Value::as_str).unwrap_or("default").to_string(),
                style: t.get("style").and_then(Value::as_str).unwrap_or_default().to_string(),
                from: TREE.iter().find(|(l, _)| *l == cur).map_or("global", |(l, _)| *l),
            };
        }
        match parent(cur) {
            Some(p) => cur = p,
            None => return Eff { enabled: true, speed: 1.0, curve: "default".into(), style: String::new(), from: "global" },
        }
    }
}

/// Curves: Hyprland's `default` plus the merged `[hypr.curve]`.
fn curves(cfg: &Table) -> Vec<(String, [f64; 4])> {
    let mut out = vec![("default".to_string(), [0.0, 0.75, 0.15, 1.0])];
    if let Some(Value::Table(c)) = cfg.get("curve") {
        for (k, v) in c {
            let p: Vec<f64> = v.as_array().map(|a| a.iter().filter_map(num).collect()).unwrap_or_default();
            if let [a, b, c2, d] = p[..] {
                out.push((k.clone(), [a, b, c2, d]));
            }
        }
    }
    out
}

fn user_leaf<'a>(app: &'a App, leaf: &str) -> Option<&'a Table> {
    anim_table(&app.core.config.hypr, leaf)
}

fn user_curve(app: &App, name: &str) -> bool {
    app.core.config.hypr.get("curve").and_then(Value::as_table).is_some_and(|c| c.contains_key(name))
}

fn default_curve(name: &str) -> bool {
    name == "default" || crate::hyprconf::defaults().ok().and_then(|d| d.get("curve")?.as_table()).is_some_and(|c| c.contains_key(name))
}

fn option_value(app: &App, i: usize) -> bool {
    let (k, _, def) = OPTIONS[i];
    merged(app).get("animations").and_then(|a| a.get(k)).and_then(Value::as_bool).unwrap_or(def)
}

fn rows(app: &App) -> Vec<Row> {
    let mut out: Vec<Row> = (0..OPTIONS.len()).map(Row::Opt).collect();
    out.extend(TREE.iter().map(|(l, _)| Row::Leaf(l)));
    out.push(Row::AddCurve);
    out.extend(curves(&merged(app)).into_iter().map(|(n, _)| Row::Curve(n)));
    out
}

/// Navigation counts: (user settings, all rows that can be set).
pub fn counts(app: &App) -> (usize, usize) {
    let u = &app.core.config.hypr;
    let leaves = u.get("animation").and_then(Value::as_table).map_or(0, |t| t.len());
    let cs = u.get("curve").and_then(Value::as_table).map_or(0, |t| t.len());
    let opts = u.get("animations").and_then(Value::as_table).map_or(0, |t| t.len());
    (leaves + cs + opts, OPTIONS.len() + TREE.len() + curves(&merged(app)).len())
}

/// Cubic Bézier from (0,0) to (1,1): y at x.
pub fn bezier(p: [f64; 4], x: f64) -> f64 {
    let at = |a: f64, b: f64, s: f64| 3.0 * (1.0 - s).powi(2) * s * a + 3.0 * (1.0 - s) * s * s * b + s.powi(3);
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if at(p[0], p[2], mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    at(p[1], p[3], (lo + hi) / 2.0)
}

fn fmt(v: f64) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    if s.is_empty() || s == "-0" { "0".into() } else { s }
}

// ---------------------------------------------------------------------------------------------
// Changes

fn set(app: &mut App, key: &str, value: Option<Json>) -> Result<(), String> {
    let call = match value {
        Some(v) => luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": v }) },
        None => luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": key }) },
    };
    let r = crate::actions::run(app, call, false, false, true).map(|_| ()).map_err(|e| e.message);
    if r.is_ok() && app.core.hyprconf.error.is_some() {
        return Err(format!("Hyprland rejected it: {}", app.core.hyprconf.error.clone().unwrap_or_default()));
    }
    r
}

fn toggle_option(app: &mut App, i: usize) {
    let (k, label, def) = OPTIONS[i];
    let now = option_value(app, i);
    let luneo_def = crate::hyprconf::defaults().ok().and_then(|d| d.get("animations")?.get(k)?.as_bool()).unwrap_or(def);
    let v = (!now != luneo_def).then(|| json!(!now));
    match set(app, &format!("hypr.animations.{k}"), v) {
        Ok(()) => note(app, &format!("{label} {}", if now { "off" } else { "on" }), false),
        Err(e) => note(app, &e, true),
    }
}

fn save_leaf(app: &mut App, leaf: &'static str, enabled: bool, speed: &str, curve: &str, style: &str) -> Result<(), String> {
    let speed: f64 = speed.trim().parse().map_err(|_| format!("speed {speed:?} is not a number"))?;
    if !(0.1..=50.0).contains(&speed) {
        return Err("speed must be between 0.1 and 50".into());
    }
    // luneo's default for the leaf (if any): write only what differs from it.
    let def = crate::hyprconf::defaults().ok().and_then(|d| anim_table(d, leaf).cloned());
    let mut t = serde_json::Map::new();
    let d_enabled = def.as_ref().and_then(|d| d.get("enabled")?.as_bool()).unwrap_or(true);
    let d_speed = def.as_ref().and_then(|d| d.get("speed").and_then(num));
    let d_curve = def.as_ref().and_then(|d| d.get("curve")?.as_str().map(str::to_string));
    let d_style = def.as_ref().and_then(|d| d.get("style")?.as_str().map(str::to_string)).unwrap_or_default();
    if enabled != d_enabled || def.is_none() {
        t.insert("enabled".into(), json!(enabled));
    }
    if d_speed.is_none_or(|d| (d - speed).abs() > 1e-6) {
        t.insert("speed".into(), json!(speed));
    }
    if d_curve.as_deref() != Some(curve) {
        t.insert("curve".into(), json!(curve));
    }
    if style != d_style {
        t.insert("style".into(), json!(style));
    }
    let only_enabled_default = def.is_some() && t.is_empty();
    set(app, &format!("hypr.animation.{leaf}"), (!only_enabled_default).then_some(Json::Object(t)))
}

fn save_curve(app: &mut App, orig: Option<&str>, name: &str, pts: &[String; 4]) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("a curve name has letters, digits and _ only".into());
    }
    if name == "default" {
        return Err("\"default\" is Hyprland's own curve; give it another name".into());
    }
    let mut p = [0.0; 4];
    for (i, s) in pts.iter().enumerate() {
        p[i] = s.trim().parse().map_err(|_| format!("{s:?} is not a number"))?;
    }
    if !(0.0..=1.0).contains(&p[0]) || !(0.0..=1.0).contains(&p[2]) {
        return Err("x1 and x2 must be between 0 and 1".into());
    }
    let def = crate::hyprconf::defaults().ok().and_then(|d| d.get("curve")?.get(name)?.as_array().cloned());
    let same = def.is_some_and(|a| a.iter().filter_map(num).zip(p).all(|(a, b)| (a - b).abs() < 1e-6));
    set(app, &format!("hypr.curve.{name}"), (!same).then(|| json!(p)))?;
    if let Some(o) = orig.filter(|o| *o != name && user_curve(app, o)) {
        set(app, &format!("hypr.curve.{o}"), None)?;
    }
    Ok(())
}

fn play(app: &mut App) {
    app.ui.setup.anim.play = Some(Instant::now());
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(16)), |_, _, app: &mut App| {
        crate::card::refresh(app);
        let done = app.ui.setup.anim.play.is_none_or(|t| t.elapsed() > PLAY + Duration::from_millis(250));
        if done {
            app.ui.setup.anim.play = None;
            crate::card::refresh(app);
            TimeoutAction::Drop
        } else {
            TimeoutAction::ToDuration(Duration::from_millis(16))
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Input

fn form_for(app: &App, row: &Row) -> Option<Form> {
    let cfg = merged(app);
    match row {
        Row::Leaf(l) => {
            let e = effective(&cfg, l);
            Some(Form::Leaf { leaf: l, enabled: e.enabled, speed: fmt(e.speed), curve: e.curve, style: e.style, field: 0, button: 0 })
        }
        Row::AddCurve => Some(Form::Curve {
            orig: None,
            name: String::new(),
            pts: ["0.25", "0.1", "0.25", "1"].map(String::from),
            field: 0,
            button: 0,
        }),
        Row::Curve(n) => {
            let p = curves(&cfg).into_iter().find(|(c, _)| c == n).map(|(_, p)| p).unwrap_or([0.0, 0.0, 1.0, 1.0]);
            let orig = (n != "default").then(|| n.clone());
            Some(Form::Curve { orig, name: if n == "default" { "custom".into() } else { n.clone() }, pts: p.map(fmt), field: 1, button: 0 })
        }
        Row::Opt(_) => None,
    }
}

fn form_key(app: &mut App, k: &KeyIn) {
    let Some(mut f) = app.ui.setup.anim.form.take() else { return };
    let typed = k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && !k.ctrl && !k.alt);
    let curve_names: Vec<String> = curves(&merged(app)).into_iter().map(|(n, _)| n).collect();
    let mut replay = false;
    let enter = matches!(k.sym, Keysym::Return | Keysym::KP_Enter);
    if k.sym == Keysym::Escape {
        note(app, "", false);
        return;
    }
    let mut save = false;
    let mut cancel = false;
    match &mut f {
        Form::Leaf { leaf, enabled, speed, curve, style, field, button } => {
            let last = 4;
            let st = styles(leaf);
            match k.sym {
                Keysym::Down | Keysym::Tab => *field = (*field + 1).min(last),
                Keysym::Up | Keysym::ISO_Left_Tab => *field = field.saturating_sub(1),
                Keysym::space if *field == 0 => *enabled = !*enabled,
                Keysym::Left | Keysym::Right => {
                    let d: i64 = if k.sym == Keysym::Right { 1 } else { -1 };
                    match *field {
                        0 => *enabled = !*enabled,
                        1 => {
                            let v: f64 = speed.parse().unwrap_or(1.0);
                            let step = if k.shift { 1.0 } else { 0.1 };
                            *speed = fmt((v + step * d as f64).clamp(0.1, 50.0));
                        }
                        2 if !curve_names.is_empty() => {
                            let i = curve_names.iter().position(|c| c == curve).unwrap_or(0) as i64;
                            let n = curve_names.len() as i64;
                            *curve = curve_names[((i + d).rem_euclid(n)) as usize].clone();
                            replay = true;
                        }
                        3 if !st.is_empty() => {
                            let mut list: Vec<&str> = st.to_vec();
                            if !list.contains(&style.as_str()) {
                                list.push(style.as_str());
                            }
                            let i = list.iter().position(|s| *s == style).unwrap_or(0) as i64;
                            let n = list.len() as i64;
                            *style = list[((i + d).rem_euclid(n)) as usize].to_string();
                        }
                        4 => *button = 1 - (*button).min(1),
                        _ => {}
                    }
                }
                Keysym::BackSpace if *field == 1 => {
                    speed.pop();
                }
                _ if enter => {
                    if *field == 4 && *button == 1 {
                        cancel = true;
                    } else {
                        save = true;
                    }
                }
                _ => {
                    if let Some(t) = typed.filter(|t| *field == 1 && t.chars().all(|c| c.is_ascii_digit() || c == '.')) {
                        speed.push_str(t);
                    }
                }
            }
        }
        Form::Curve { name, pts, field, button, .. } => {
            let last = 6;
            match k.sym {
                Keysym::Down | Keysym::Tab => *field = (*field + 1).min(last),
                Keysym::Up | Keysym::ISO_Left_Tab => *field = field.saturating_sub(1),
                Keysym::Left | Keysym::Right if (1..=4).contains(field) => {
                    let d = if k.sym == Keysym::Right { 1.0 } else { -1.0 };
                    let i = *field - 1;
                    let v: f64 = pts[i].parse().unwrap_or(0.0);
                    let step = if k.shift { 0.1 } else { 0.01 };
                    let mut nv = v + step * d;
                    nv = if i % 2 == 0 { nv.clamp(0.0, 1.0) } else { nv.clamp(-1.0, 2.0) };
                    pts[i] = fmt(nv);
                    replay = true;
                }
                Keysym::Left | Keysym::Right if *field == 6 => *button = 1 - (*button).min(1),
                Keysym::space if *field == 5 => replay = true,
                Keysym::BackSpace if *field == 0 => {
                    name.pop();
                }
                Keysym::BackSpace if (1..=4).contains(field) => {
                    pts[*field - 1].pop();
                }
                _ if enter => {
                    if *field == 5 {
                        replay = true;
                    } else if *field == 6 && *button == 1 {
                        cancel = true;
                    } else {
                        save = true;
                    }
                }
                _ => {
                    if let Some(t) = typed {
                        if *field == 0 {
                            name.push_str(t);
                        } else if (1..=4).contains(field) && t.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-') {
                            pts[*field - 1].push_str(t);
                            replay = true;
                        }
                    }
                }
            }
        }
    }
    if cancel {
        note(app, "", false);
        return;
    }
    if save {
        let res = match &f {
            Form::Leaf { leaf, enabled, speed, curve, style, .. } => save_leaf(app, leaf, *enabled, speed, curve, style).map(|_| leaf.to_string()),
            Form::Curve { orig, name, pts, .. } => save_curve(app, orig.as_deref(), name, pts).map(|_| name.trim().to_string()),
        };
        match res {
            Ok(what) => {
                note(app, &format!("{what} saved"), false);
                return;
            }
            Err(e) => note(app, &e, true),
        }
    }
    app.ui.setup.anim.form = Some(f);
    if replay {
        play(app);
    }
}

/// Keys on the page (focus in the list). False: not handled.
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if app.ui.setup.anim.form.is_some() {
        form_key(app, k);
        return true;
    }
    let list = rows(app);
    let p = &mut app.ui.setup.anim;
    let n = list.len();
    match k.sym {
        Keysym::Down => p.sel = (p.sel + 1).min(n.saturating_sub(1)),
        Keysym::Up => p.sel = p.sel.saturating_sub(1),
        Keysym::Page_Down => p.sel = (p.sel + 12).min(n.saturating_sub(1)),
        Keysym::Page_Up => p.sel = p.sel.saturating_sub(12),
        Keysym::space | Keysym::Return | Keysym::KP_Enter => match list.get(p.sel) {
            Some(Row::Opt(i)) => toggle_option(app, *i),
            Some(r) if k.sym != Keysym::space => {
                let f = form_for(app, r);
                let curve = matches!(f, Some(Form::Curve { .. }));
                app.ui.setup.anim.form = f;
                if curve {
                    play(app);
                }
            }
            Some(Row::Leaf(l)) => {
                // Space toggles a leaf on/off.
                let e = effective(&merged(app), l);
                let r = save_leaf(app, l, !e.enabled, &fmt(e.speed), &e.curve, &e.style);
                if let Err(e) = r {
                    note(app, &e, true);
                }
            }
            _ => {}
        },
        Keysym::Delete => match list.get(p.sel).cloned() {
            Some(Row::Leaf(l)) if user_leaf(app, l).is_some() => {
                let r = set(app, &format!("hypr.animation.{l}"), None);
                match r {
                    Ok(()) => note(app, &format!("{l}: back to luneo's default"), false),
                    Err(e) => note(app, &e, true),
                }
            }
            Some(Row::Curve(c)) if user_curve(app, &c) => {
                let back = if default_curve(&c) { "back to luneo's default" } else { "removed" };
                match set(app, &format!("hypr.curve.{c}"), None) {
                    Ok(()) => note(app, &format!("{c}: {back}"), false),
                    Err(e) => note(app, &e, true),
                }
            }
            Some(Row::Opt(i)) => {
                let _ = set(app, &format!("hypr.animations.{}", OPTIONS[i].0), None);
            }
            Some(_) => note(app, "nothing changed here to reset", false),
            None => {}
        },
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    match *hit {
        Hit::SetupRow(r) => {
            let again = app.ui.setup.anim.sel == r && app.ui.setup.anim.form.is_none();
            app.ui.setup.anim.sel = r;
            if again {
                let enter = KeyIn { sym: Keysym::Return, text: None, ctrl: false, shift: false, alt: false, logo: false, code: 0 };
                key(app, &enter);
            }
        }
        Hit::SetupField(i) => {
            let Some(f) = app.ui.setup.anim.form.as_mut() else { return };
            let enter = KeyIn { sym: Keysym::Return, text: None, ctrl: false, shift: false, alt: false, logo: false, code: 0 };
            let right = KeyIn { sym: Keysym::Right, ..enter.clone() };
            match f {
                Form::Leaf { field, button, .. } => {
                    if i >= 1000 {
                        *field = 4;
                        *button = i - 1000;
                        form_key(app, &enter);
                    } else {
                        let again = *field == i;
                        *field = i;
                        if again && (i == 0 || i == 2 || i == 3) {
                            form_key(app, &right);
                        }
                    }
                }
                Form::Curve { field, button, .. } => {
                    if i >= 1000 {
                        *field = 6;
                        *button = i - 1000;
                        form_key(app, &enter);
                    } else {
                        *field = i;
                        if i == 5 {
                            form_key(app, &enter);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    if app.ui.setup.anim.form.is_some() {
        return;
    }
    let n = rows(app).len();
    let p = &mut app.ui.setup.anim;
    p.sel = (p.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

pub fn closed(app: &mut App) {
    app.ui.setup.anim.form = None;
    app.ui.setup.anim.play = None;
}

pub fn hint(app: &App) -> &'static str {
    match &app.ui.setup.anim.form {
        Some(Form::Leaf { field: 1, .. }) => "←→ speed (shift ×10) · type · ↑↓ field · enter save · esc cancel",
        Some(Form::Leaf { .. }) => "←→ change · ↑↓ field · enter save · esc cancel",
        Some(Form::Curve { field: 1..=4, .. }) => "←→ move the point (shift ×10) · type · ↑↓ field · enter save · esc cancel",
        Some(Form::Curve { .. }) => "type · ↑↓ field · space play · enter save · esc cancel",
        None => "↑↓ move · enter edit · space on/off · del reset · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.anim;
    let list = rows(app);
    json!({
        "rows": list.len(),
        "selected": list.get(p.sel).map(|r| format!("{r:?}")),
        "form": p.form.as_ref().map(|f| format!("{f:?}")),
        "playing": p.play.is_some(),
    })
}

/// Snapshot: the tree, or (`edit`) the curve editor on easeOutQuint mid-play.
pub fn snapshot_state(app: &mut App, edit: bool) {
    let list = rows(app);
    let p = &mut app.ui.setup.anim;
    p.form = None;
    p.sel = 5;
    p.scroll.set(0);
    if edit {
        let row = list.iter().find(|r| **r == Row::Curve("easeOutQuint".into())).cloned().unwrap_or(Row::AddCurve);
        let mut f = form_for(app, &row);
        if let Some(Form::Curve { field, .. }) = f.as_mut() {
            *field = 2;
        }
        app.ui.setup.anim.form = f;
        app.ui.setup.anim.play = Instant::now().checked_sub(PLAY / 2);
    }
}

// ---------------------------------------------------------------------------------------------
// Paint

fn toggle(c: &mut Canvas, t: &Theme, x: f32, cy: f32, on: bool, dim: bool) {
    let (tw, th) = (34.0, 16.0);
    let col = if dim { t.line_strong } else if on { t.accent } else { t.line_strong };
    c.border(x, cy - th / 2.0, tw, th, t.radius.min(8.0), 1.0, col);
    let kx = if on { x + tw - 13.0 } else { x + 3.0 };
    c.rrect(kx, cy - 5.0, 10.0, 10.0, t.radius.min(5.0), if on && !dim { t.accent } else { t.muted });
}

/// The curve in the box (x, y, w, h): y up; control points when `handles`.
#[allow(clippy::too_many_arguments)]
fn plot(c: &mut Canvas, t: &Theme, p: [f64; 4], x: f32, y: f32, w: f32, h: f32, handles: bool, at: Option<f64>) {
    // y range -0.25 … 1.25 when the curve overshoots, else 0 … 1.
    let lo = p[1].min(p[3]).min(0.0) as f32;
    let hi = p[1].max(p[3]).max(1.0) as f32;
    let map = |px: f64, py: f64| (x + px as f32 * w, y + h - ((py as f32 - lo) / (hi - lo)) * h);
    c.border(x, y, w, h, 0.0, 1.0, t.line);
    let (x0, y0) = map(0.0, 0.0);
    let (x1, y1) = map(1.0, 1.0);
    c.line(x0, y0, x1, y1, 1.0, t.line);
    let n = 48;
    let mut prev = map(0.0, 0.0);
    for i in 1..=n {
        let s = i as f64 / n as f64;
        let pt = map(s, bezier(p, s));
        c.line(prev.0, prev.1, pt.0, pt.1, if handles { 2.0 } else { 1.5 }, t.accent);
        prev = pt;
    }
    if handles {
        for (hx, hy, ax, ay) in [(p[0], p[1], 0.0, 0.0), (p[2], p[3], 1.0, 1.0)] {
            let (a, b) = map(ax, ay);
            let (cx, cy) = map(hx, hy);
            c.line(a, b, cx, cy, 1.0, t.muted);
            c.rrect(cx - 5.0, cy - 5.0, 10.0, 10.0, 5.0, t.text);
        }
    }
    if let Some(s) = at {
        let (px, py) = map(s, bezier(p, s));
        c.rrect(px - 5.0, py - 5.0, 10.0, 10.0, 5.0, t.warn);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.anim;
    if let Some(f) = &p.form {
        paint_form(c, t, app, f, lx, y, lw, h, hits);
        return;
    }
    let cfg = merged(app);
    let cs = curves(&cfg);
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    let lf = ui(t, t.fs_label, false);
    let nf = num_font(t, t.fs_small);
    let list = rows(app);
    let list_h = h - DETAIL_H;
    let sel = p.sel.min(list.len().saturating_sub(1));
    // Lines with headings before the tree and the curves.
    let mut lines: Vec<(Option<&str>, usize)> = Vec::new();
    for (i, r) in list.iter().enumerate() {
        match r {
            Row::Leaf("global") => lines.push((Some("Animation tree · a leaf without settings inherits its parent's"), i)),
            Row::AddCurve => lines.push((Some("Curves"), i)),
            _ => {}
        }
        lines.push((None, i));
    }
    let height = |l: &(Option<&str>, usize)| if l.0.is_some() { SUB_H } else { ROW_H };
    let sel_line = lines.iter().position(|l| l.0.is_none() && l.1 == sel).unwrap_or(0);
    let mut first = p.scroll.get().min(lines.len().saturating_sub(1));
    if sel_line < first {
        first = sel_line.saturating_sub(1);
    }
    loop {
        let used: f32 = lines[first..=sel_line.max(first)].iter().map(height).sum();
        if used + 12.0 <= list_h || first >= sel_line {
            break;
        }
        first += 1;
    }
    p.scroll.set(first);
    let mut ry = y + 6.0;
    for l in &lines[first..] {
        if ry + height(l) > y + list_h - 4.0 {
            break;
        }
        if let Some(head) = l.0 {
            c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, head), lf, t.faint);
            ry += SUB_H;
            continue;
        }
        let i = l.1;
        let is_sel = i == sel;
        let cy = ry + ROW_H / 2.0;
        if is_sel {
            selection(c, t, lx, ry, lw, ROW_H);
        }
        hits.push(lx, ry, lw, ROW_H, Hit::SetupRow(i));
        let right = lx + lw - 20.0;
        let name_f = ui(t, t.fs_body, is_sel);
        match &list[i] {
            Row::Opt(o) => {
                let on = option_value(app, *o);
                if app.core.config.hypr.get("animations").and_then(|a| a.get(OPTIONS[*o].0)).is_some() {
                    c.rrect(lx + 20.0, cy - 3.0, 6.0, 6.0, 3.0, t.accent);
                }
                c.text(lx + 36.0, cy, OPTIONS[*o].1, name_f, t.text);
                toggle(c, t, right - 34.0, cy, on, false);
            }
            Row::Leaf(leaf) => {
                let e = effective(&cfg, leaf);
                let own = e.from == *leaf;
                if user_leaf(app, leaf).is_some() {
                    c.rrect(lx + 20.0, cy - 3.0, 6.0, 6.0, 3.0, t.accent);
                }
                let ind = depth(leaf) as f32 * 18.0;
                c.text(lx + 36.0 + ind, cy, leaf, name_f, if own { t.text } else { t.muted });
                // Columns from the right: toggle, style, curve, speed.
                let col = |c: &mut Canvas, x: f32, s: &str, own: bool| {
                    c.text(x, cy, s, nf, if own { t.text } else { t.faint });
                };
                toggle(c, t, right - 34.0, cy, e.enabled, !own);
                let style = if e.style.is_empty() { "—".to_string() } else { e.style.clone() };
                let style = fit(c, &style, nf, 170.0);
                col(c, right - 220.0, &style, own);
                let curve = fit(c, &e.curve, nf, 170.0);
                col(c, right - 400.0, &curve, own);
                col(c, right - 470.0, &fmt(e.speed), own);
                if !own {
                    let s = format!("from {}", e.from);
                    let w = c.measure(&s, sf);
                    c.text(right - 490.0 - w, cy, &s, sf, t.faint);
                }
            }
            Row::AddCurve => {
                c.text(lx + 36.0, cy, "+  Add a curve", name_f, t.accent);
            }
            Row::Curve(n) => {
                if user_curve(app, n) {
                    c.rrect(lx + 20.0, cy - 3.0, 6.0, 6.0, 3.0, t.accent);
                }
                c.text(lx + 36.0, cy, n, name_f, t.text);
                if let Some((_, pt)) = cs.iter().find(|(c2, _)| c2 == n) {
                    let s = pt.iter().map(|v| fmt(*v)).collect::<Vec<_>>().join("  ");
                    let w = c.measure(&s, nf);
                    c.text(right - 60.0 - w, cy, &s, nf, t.muted);
                    plot(c, t, *pt, right - 44.0, ry + 4.0, 44.0, ROW_H - 8.0, false, None);
                }
            }
        }
        ry += ROW_H;
    }
    // Column titles over the tree are implied by the detail strip.
    let dy = y + list_h;
    c.rect(lx, dy, lw, t.border.max(1.0), t.line);
    let mf = num_font(t, t.fs_small);
    let (l1, l2) = match list.get(sel) {
        Some(Row::Opt(0)) => ("Turns all of Hyprland's animations on or off.".to_string(), "animations:enabled".to_string()),
        Some(Row::Opt(_)) => ("Switching past the last workspace wraps around to the first.".into(), "animations:workspace_wraparound".into()),
        Some(Row::Leaf(l)) => {
            let e = effective(&cfg, l);
            let src = if e.from == *l { "own settings".to_string() } else { format!("inherited from {}", e.from) };
            (
                format!("{l}: speed {} (×100 ms), curve {}, style {}", fmt(e.speed), e.curve, if e.style.is_empty() { "default" } else { &e.style }),
                format!("{src} · enter edit · space on/off · del back to luneo's default"),
            )
        }
        Some(Row::Curve(n)) => (format!("Curve {n}: cubic Bézier, control points (x1, y1) and (x2, y2)"), if default_curve(n) { "luneo's curve · edit to change it".into() } else { "your curve · del removes it".into() }),
        _ => ("A new Bézier curve for the animations.".into(), "Animations pick curves by name.".into()),
    };
    let l1 = fit(c, &l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, &l2, mf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, mf, t.faint);
}

#[allow(clippy::too_many_arguments)]
fn paint_form(c: &mut Canvas, t: &Theme, app: &App, f: &Form, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let bf = ui(t, t.fs_body, false);
    let nf = num_font(t, t.fs_body);
    let lf = ui(t, t.fs_label, false);
    let row_h = 34.0;
    let label_w = 200.0;
    let vx = lx + 36.0 + label_w;
    let cfg = merged(app);
    let at = app.ui.setup.anim.play.map(|s| (s.elapsed().as_secs_f64() / PLAY.as_secs_f64()).min(1.0));
    let buttons = |c: &mut Canvas, hits: &mut Hits, ry: f32, on: bool, button: usize| {
        let cy = ry + row_h / 2.0;
        let mut x = lx + 36.0;
        for (b, label) in ["Save", "Cancel"].iter().enumerate() {
            let w = c.measure(label, bf) + 32.0;
            let focus = on && button == b;
            if b == 0 {
                c.rrect(x, cy - 14.0, w, 28.0, t.radius.min(8.0), if focus { t.accent } else { t.surface_hi });
                c.text(x + 16.0, cy, label, bf, if focus { t.on_accent } else { t.text });
            } else {
                c.border(x, cy - 14.0, w, 28.0, t.radius.min(8.0), 1.0, if focus { t.accent } else { t.line_strong });
                c.text(x + 16.0, cy, label, bf, t.text);
            }
            hits.push(x, cy - 14.0, w, 28.0, Hit::SetupField(1000 + b));
            x += w + 10.0;
        }
    };
    let value = |c: &mut Canvas, cy: f32, s: &str, on: bool, arrows: bool| {
        let s = if arrows { format!("‹ {s} ›") } else { s.to_string() };
        c.text(vx, cy, &s, nf, if on { t.text } else { t.muted });
    };
    match f {
        Form::Leaf { leaf, enabled, speed, curve, style, field, button } => {
            c.text(lx + 20.0, y + 22.0, &upper(t, &format!("Animation {leaf}")), lf, t.faint);
            let mut ry = y + 40.0;
            for (i, label) in ["Enabled", "Speed (×100 ms)", "Curve", "Style"].iter().enumerate() {
                let on = *field == i;
                let cy = ry + row_h / 2.0;
                if on {
                    selection(c, t, lx, ry, lw, row_h);
                }
                hits.push(lx, ry, lw, row_h, Hit::SetupField(i));
                c.text(lx + 36.0, cy, label, ui(t, t.fs_body, on), t.text);
                match i {
                    0 => toggle(c, t, vx, cy, *enabled, false),
                    1 => value(c, cy, speed, on, true),
                    2 => value(c, cy, curve, on, true),
                    _ => {
                        if styles(leaf).is_empty() {
                            c.text(vx, cy, "no styles for this animation", ui(t, t.fs_small, false), t.faint);
                        } else {
                            value(c, cy, if style.is_empty() { "default" } else { style }, on, true);
                        }
                    }
                }
                ry += row_h;
            }
            buttons(c, hits, ry + 8.0, *field == 4, *button);
            // The curve and a moving dot for the speed.
            if let Some((_, p)) = curves(&cfg).into_iter().find(|(n, _)| n == curve) {
                let px = lx + lw - 300.0;
                plot(c, t, p, px, y + 50.0, 240.0, 160.0, false, at);
            }
        }
        Form::Curve { orig, name, pts, field, button } => {
            let head = if orig.is_some() { format!("Curve {}", orig.as_deref().unwrap_or_default()) } else { "New curve".into() };
            c.text(lx + 20.0, y + 22.0, &upper(t, &head), lf, t.faint);
            let mut ry = y + 40.0;
            for (i, label) in ["Name", "x1", "y1", "x2", "y2", "Play"].iter().enumerate() {
                let on = *field == i;
                let cy = ry + row_h / 2.0;
                if on {
                    selection(c, t, lx, ry, lw * 0.45, row_h);
                }
                hits.push(lx, ry, lw * 0.45, row_h, Hit::SetupField(i));
                c.text(lx + 36.0, cy, label, ui(t, t.fs_body, on), if i == 5 { t.accent } else { t.text });
                match i {
                    0 => {
                        c.border(vx, cy - 12.0, 220.0, 24.0, t.radius.min(6.0), 1.0, if on { t.accent } else { t.line });
                        let w = c.text(vx + 10.0, cy, name, nf, t.text);
                        if on {
                            c.rect(vx + 11.0 + w, cy - t.fs_body * 0.65, 1.5, t.fs_body * 1.3, t.accent);
                        }
                    }
                    5 => {
                        c.text(vx, cy, "space or enter", ui(t, t.fs_small, false), t.faint);
                    }
                    _ => value(c, cy, &pts[i - 1], on, true),
                }
                ry += row_h;
            }
            buttons(c, hits, ry + 8.0, *field == 6, *button);
            // Editor: plot with handles, demo track below.
            let p: Vec<f64> = pts.iter().map(|s| s.parse().unwrap_or(0.0)).collect();
            if let [a, b, cc, d] = p[..] {
                let pw = (lw * 0.5).min(420.0);
                let px = lx + lw - pw - 30.0;
                let ph = (h - 170.0).min(pw * 0.8);
                plot(c, t, [a, b, cc, d], px, y + 30.0, pw, ph, true, at);
                // Demo: a block moving left to right with the curve's progress.
                let ty = y + 30.0 + ph + 40.0;
                c.rect(px, ty, pw, 2.0, t.line);
                let v = at.map_or(0.0, |s| bezier([a, b, cc, d], s)) as f32;
                c.rrect(px + v * (pw - 24.0), ty - 11.0, 24.0, 24.0, t.radius.min(6.0), t.accent);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezier_ends_and_linear() {
        let lin = [0.0, 0.0, 1.0, 1.0];
        assert!((bezier(lin, 0.5) - 0.5).abs() < 1e-3);
        assert!(bezier([0.23, 1.0, 0.32, 1.0], 0.0).abs() < 1e-3);
        assert!((bezier([0.23, 1.0, 0.32, 1.0], 1.0) - 1.0).abs() < 1e-3);
        assert!(bezier([0.23, 1.0, 0.32, 1.0], 0.3) > 0.8);
    }

    #[test]
    fn tree() {
        assert_eq!(depth("global"), 0);
        assert_eq!(depth("fadeLayersIn"), 3);
        assert!(TREE.iter().all(|(_, p)| p.is_empty() || TREE.iter().any(|(l, _)| l == p)));
    }
}
