//! luneo's Hyprland defaults (`assets/hypr/defaults.toml`, compiled in) merged with `[hypr]` of
//! luneo.toml. Until W9 luneod generated `~/.config/hypr/luneo.lua` from them; what is left serves
//! the readers that still need the merged table (migration, Setup) until they go too (W9-1).

use toml::{Table, Value};

use crate::app::App;

const DEFAULTS: &str = include_str!("../../../assets/hypr/defaults.toml");

pub use crate::binds::{list, luneo_bin, norm_keys};

// ---------------------------------------------------------------------------------------------
// Merge

/// luneo's defaults merged with the user's `[hypr]`.
pub fn merged(user: &Table) -> Result<Table, String> {
    let mut base = defaults()?.clone();
    let motion = Motion::from(user.get("motion"));
    motion.apply(&mut base);
    // luneo's binds live in assets/binds.toml (W9-0); a user `bind` list here is the merged
    // `[[bind]]` + `[[hypr.bind]]` (binds::user) or the legacy list alone.
    base.insert("bind".into(), Value::Array(crate::binds::defaults()?.iter().cloned().map(Value::Table).collect()));
    Ok(merge(base, user))
}

/// The simple animation settings (`[hypr.motion]`, setup → Animations, SPEC 2026-12-05): a style,
/// a tempo and four areas. They are expanded into luneo's default animation leaves before the
/// user's own `[hypr.animation]` entries, which still win.
#[derive(Clone, Debug, PartialEq)]
pub struct Motion {
    /// off | calm | normal | brisk | playful
    pub style: String,
    /// 0.5 … 2: higher is faster.
    pub tempo: f64,
    /// popin | slide | fade | off
    pub windows: String,
    /// off | slide | slidevert | fade
    pub workspaces: String,
    pub fade: bool,
    pub border: bool,
}

pub const MOTION_STYLES: [&str; 5] = ["off", "calm", "normal", "brisk", "playful"];
pub const MOTION_WINDOWS: [&str; 4] = ["popin", "slide", "fade", "off"];
pub const MOTION_WORKSPACES: [&str; 4] = ["off", "slide", "slidevert", "fade"];

impl Default for Motion {
    fn default() -> Self {
        Motion { style: "normal".into(), tempo: 1.0, windows: "popin".into(), workspaces: "off".into(), fade: true, border: true }
    }
}

impl Motion {
    pub fn from(v: Option<&Value>) -> Motion {
        let d = Motion::default();
        let Some(t) = v.and_then(Value::as_table) else { return d };
        let s = |k: &str, list: &[&str], def: &str| {
            t.get(k).and_then(Value::as_str).filter(|v| list.contains(v)).unwrap_or(def).to_string()
        };
        Motion {
            style: s("style", &MOTION_STYLES, &d.style),
            tempo: t.get("tempo").and_then(|v| v.as_float().or(v.as_integer().map(|i| i as f64))).unwrap_or(1.0).clamp(0.5, 2.0),
            windows: s("windows", &MOTION_WINDOWS, &d.windows),
            workspaces: s("workspaces", &MOTION_WORKSPACES, &d.workspaces),
            fade: t.get("fade").and_then(Value::as_bool).unwrap_or(true),
            border: t.get("border").and_then(Value::as_bool).unwrap_or(true),
        }
    }

    /// Duration factor of the style (Hyprland's speed is a duration in 100 ms).
    pub fn factor(&self) -> f64 {
        let style = match self.style.as_str() {
            "calm" => 1.5,
            "brisk" => 0.6,
            "playful" => 1.2,
            _ => 1.0,
        };
        style / self.tempo
    }

    fn apply(&self, base: &mut Table) {
        if self.style == "off" {
            let a = base.entry("animations").or_insert_with(|| Value::Table(Table::new()));
            if let Value::Table(a) = a {
                a.insert("enabled".into(), Value::Boolean(false));
            }
        }
        if self.style == "playful" {
            let c = base.entry("curve").or_insert_with(|| Value::Table(Table::new()));
            if let Value::Table(c) = c {
                c.insert("overshot".into(), Value::Array([0.05, 0.9, 0.1, 1.1].into_iter().map(Value::Float).collect()));
            }
        }
        let Some(Value::Table(anim)) = base.get_mut("animation") else { return };
        let leaf = |anim: &mut Table, name: &str| -> Table {
            anim.get(name).and_then(Value::as_table).cloned().unwrap_or_default()
        };
        let set = |anim: &mut Table, name: &str, t: Table| {
            anim.insert(name.into(), Value::Table(t));
        };
        // Off for a leaf and every leaf below it that has own settings (those would still run).
        let off = |anim: &mut Table, name: &str| {
            let mut t = Table::new();
            t.insert("enabled".into(), Value::Boolean(false));
            let below: Vec<String> = anim.keys().filter(|k| k.starts_with(name)).cloned().collect();
            for k in below {
                anim.insert(k, Value::Table(t.clone()));
            }
            anim.insert(name.into(), Value::Table(t));
        };
        // Windows.
        match self.windows.as_str() {
            "off" => off(anim, "windows"),
            "fade" => {
                off(anim, "windowsIn");
                off(anim, "windowsOut");
            }
            "slide" => {
                for n in ["windowsIn", "windowsOut"] {
                    let mut t = leaf(anim, n);
                    t.insert("style".into(), Value::String("slide".into()));
                    set(anim, n, t);
                }
            }
            _ => {}
        }
        // Workspaces (luneo's default: off).
        if self.workspaces != "off" {
            let mut t = Table::new();
            t.insert("speed".into(), Value::Float(3.0));
            t.insert("curve".into(), Value::String("easeOutQuint".into()));
            t.insert("style".into(), Value::String(self.workspaces.clone()));
            set(anim, "workspaces", t);
        }
        if !self.fade {
            off(anim, "fade");
        }
        if !self.border {
            off(anim, "border");
        }
        if self.style == "playful" {
            for n in ["windowsIn", "workspaces"] {
                let mut t = leaf(anim, n);
                if t.get("enabled").and_then(Value::as_bool) != Some(false) && t.contains_key("curve") {
                    t.insert("curve".into(), Value::String("overshot".into()));
                    set(anim, n, t);
                }
            }
        }
        // Tempo and style scale every duration.
        let f = self.factor();
        if (f - 1.0).abs() > 1e-6 {
            for (_, v) in anim.iter_mut() {
                if let Some(sp) = v.get_mut("speed")
                    && let Some(x) = sp.as_float().or(sp.as_integer().map(|i| i as f64))
                {
                    *sp = Value::Float(((x * f).clamp(0.1, 50.0) * 100.0).round() / 100.0);
                }
            }
        }
    }
}

/// luneo's `[hypr]` defaults, parsed once.
pub fn defaults() -> Result<&'static Table, String> {
    static D: std::sync::OnceLock<Result<Table, String>> = std::sync::OnceLock::new();
    D.get_or_init(|| {
        toml::from_str::<Table>(DEFAULTS)
            .map_err(|e| format!("defaults.toml: {e}"))
            .map(|t| t.get("hypr").and_then(|v| v.as_table().cloned()).unwrap_or_default())
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn merge(mut base: Table, user: &Table) -> Table {
    for (k, v) in user {
        match k.as_str() {
            "monitor" => keyed(&mut base, k, v, "output"),
            "window_rule" | "layer_rule" => keyed(&mut base, k, v, "name"),
            "workspace_rule" => keyed(&mut base, k, v, "workspace"),
            "exec" => keyed(&mut base, k, v, "cmd"),
            "bind" => binds(&mut base, v),
            _ => {
                let new = match (base.remove(k), v) {
                    (Some(Value::Table(b)), Value::Table(u)) => Value::Table(merge(b, u)),
                    (_, v) => v.clone(),
                };
                base.insert(k.clone(), new);
            }
        }
    }
    base
}

/// Arrays of tables merged by `key`: a user entry replaces the default with the same key (in its
/// place), others are appended. `enabled = false` on a keyed entry removes it.
fn keyed(base: &mut Table, name: &str, user: &Value, key: &str) {
    let mut out = base.get(name).map(list).unwrap_or_default();
    for u in list(user) {
        let off = u.get("enabled").and_then(Value::as_bool) == Some(false);
        match u.get(key).and_then(|k| out.iter().position(|d| d.get(key) == Some(k))) {
            Some(i) if off => {
                out.remove(i);
            }
            Some(i) => out[i] = u,
            None if off => {}
            None => out.push(u),
        }
    }
    base.insert(name.into(), Value::Array(out.into_iter().map(Value::Table).collect()));
}

/// User binds on keys K replace every default bind on K; `unbind = true` only removes.
fn binds(base: &mut Table, user: &Value) {
    let out = crate::binds::merge(&base.get("bind").map(list).unwrap_or_default(), &list(user));
    base.insert("bind".into(), Value::Array(out.into_iter().map(Value::Table).collect()));
}

// ---------------------------------------------------------------------------------------------
// Lua

fn lua_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            // Three digits: Lua reads up to three, so "\1" followed by "2" would become "\12".
            c if (c as u32) < 0x20 => o.push_str(&format!("\\{:03}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn lua_key(k: &str) -> String {
    let ident = k.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ident { k.to_string() } else { format!("[{}]", lua_str(k)) }
}

fn lua_val(v: &Value, ind: usize) -> String {
    match v {
        Value::String(s) => lua_str(s),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) if f.is_finite() => f.to_string(),
        Value::Float(_) => "0".into(),
        Value::Boolean(b) => b.to_string(),
        Value::Datetime(d) => lua_str(&d.to_string()),
        Value::Array(a) => {
            let items: Vec<String> = a.iter().map(|e| lua_val(e, ind + 1)).collect();
            format!("{{ {} }}", items.join(", "))
        }
        Value::Table(t) => lua_table(t, ind),
    }
}

fn lua_table(t: &Table, ind: usize) -> String {
    if t.is_empty() {
        return "{}".into();
    }
    let pad = "  ".repeat(ind + 1);
    let mut o = String::from("{\n");
    for (k, v) in t {
        o.push_str(&format!("{pad}{} = {},\n", lua_key(k), lua_val(v, ind + 1)));
    }
    o.push_str(&"  ".repeat(ind));
    o.push('}');
    o
}

/// One-line form for calls: `{ a = 1, b = { c = "x" } }`.
pub(crate) fn lua_inline(t: &Table) -> String {
    if t.is_empty() {
        return "{}".into();
    }
    let items: Vec<String> = t.iter().map(|(k, v)| format!("{} = {}", lua_key(k), inline_val(v))).collect();
    format!("{{ {} }}", items.join(", "))
}

fn inline_val(v: &Value) -> String {
    match v {
        Value::Table(t) => lua_inline(t),
        Value::Array(a) => format!("{{ {} }}", a.iter().map(inline_val).collect::<Vec<_>>().join(", ")),
        v => lua_val(v, 0),
    }
}

/// Submap without binds for recording a key combination (setup → Keys).
pub const RECORD_SUBMAP: &str = "luneo_record";

/// Enters (`on`) or leaves the recording submap.
pub fn record(app: &App, on: bool) {
    let Some(h) = app.core.hypr.as_ref() else { return };
    let target = if on { RECORD_SUBMAP } else { "reset" };
    if let Err(e) = h.dispatch(&format!("hl.dsp.submap({})", lua_str(target))) {
        eprintln!("luneod: submap {target}: {e}");
    }
}

/// The dispatcher expression (`hl.dsp.…(…)`) of the generated bind on `combo` ("super+RETURN"):
/// the panel runs it directly, since replayed keys don't trigger Hyprland binds (B-082).
pub fn bind_dispatch(app: &App, combo: &str) -> Option<String> {
    let (all, _) = crate::binds::bind_lists(app).ok()?;
    let want = norm_keys(combo);
    let b = all.into_iter().find(|b| b.get("keys").and_then(Value::as_str).is_some_and(|k| norm_keys(k) == want))?;
    dsp_lua(&b, &luneo_bin()).ok()
}

pub fn dsp_lua(b: &Table, luneo: &str) -> Result<String, String> {
    let keys = b.get("keys").and_then(Value::as_str).ok_or("bind without keys")?;
    Ok(if let Some(cmd) = b.get("luneo").and_then(Value::as_str) {
        format!("hl.dsp.exec_cmd({})", lua_str(&format!("{luneo} {cmd}")))
    } else if let Some(cmd) = b.get("exec").and_then(Value::as_str) {
        format!("hl.dsp.exec_cmd({})", lua_str(cmd))
    } else if let Some(d) = b.get("dsp").and_then(Value::as_str) {
        let ok = !d.is_empty() && d.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        if !ok {
            return Err(format!("bind {keys}: bad dsp {d:?}"));
        }
        let args = b.get("args").map(inline_val).unwrap_or_default();
        format!("hl.dsp.{d}({args})")
    } else {
        return Err(format!("bind {keys}: needs luneo, exec or dsp"));
    })
}

/// "20261205-013012" (local time), the stamp of `*.luneo-bak-*` files.
pub(crate) fn stamp() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Whether luneo's surfaces get Hyprland's blur: `[theme] blur`, auto = translucent themes (Glass).
pub fn blur_on(app: &App) -> bool {
    match app.core.config.theme.blur.as_str() {
        "on" => true,
        "off" => false,
        _ => crate::themes::load(&app.core.config.theme.name).is_ok_and(|d| d.base == luneo_render::theme::ThemeName::Glass),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Table {
        toml::from_str(s).unwrap()
    }

    #[test]
    fn motion_expands() {
        let anim = |user: &str| merged(&t(user)).unwrap().get("animation").unwrap().as_table().unwrap().clone();
        let en = |a: &Table, l: &str| a.get(l).and_then(|v| v.get("enabled")).and_then(Value::as_bool).unwrap_or(true);
        let sp = |a: &Table, l: &str| a.get(l).and_then(|v| v.get("speed")).and_then(Value::as_float);
        let d = anim("");
        let a = anim("[motion]\nwindows = \"off\"\nfade = false\nworkspaces = \"slidevert\"\ntempo = 2.0");
        assert!(!en(&a, "windows") && !en(&a, "windowsIn") && !en(&a, "fadeIn") && !en(&a, "fadeLayersOut"));
        assert!(en(&a, "workspaces") && en(&a, "border"));
        assert_eq!(a["workspaces"].get("style").and_then(Value::as_str), Some("slidevert"));
        assert_eq!(sp(&a, "layersIn"), Some(2.0));
        assert_eq!(sp(&d, "layersIn"), None); // integer 4 in the defaults, untouched without motion
        // The user's own leaves still win.
        let u = anim("[motion]\nwindows = \"off\"\n[animation.windowsIn]\nenabled = true\nspeed = 3");
        assert!(en(&u, "windowsIn"));
        let off = merged(&t("[motion]\nstyle = \"off\"")).unwrap();
        assert_eq!(off["animations"].get("enabled").and_then(Value::as_bool), Some(false));
    }

    #[test]
    fn binds_replace_by_keys() {
        let mut base = t("[[bind]]\nkeys = \"SUPER + W\"\ndsp = \"window.close\"\n[[bind]]\nkeys = \"SUPER + Q\"\nexec = \"x\"");
        binds(&mut base, &Value::Array(vec![Value::Table(t("keys = \"super+w\"\nunbind = true"))]));
        let l = list(&base["bind"]);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0]["keys"].as_str(), Some("SUPER + Q"));
    }

    #[test]
    fn keyed_replace_and_disable() {
        let mut base = t("[[exec]]\ncmd = \"a\"\n[[exec]]\ncmd = \"b\"");
        keyed(&mut base, "exec", &Value::Array(vec![Value::Table(t("cmd = \"a\"\nenabled = false"))]), "cmd");
        assert_eq!(list(&base["exec"]).len(), 1);
    }

    #[test]
    fn panel_combo_finds_default_bind() {
        let cfg = merged(&Table::new()).unwrap();
        let b = cfg["bind"].as_array().unwrap().iter().filter_map(Value::as_table)
            .find(|b| norm_keys(b["keys"].as_str().unwrap()) == norm_keys("super+RETURN")).unwrap().clone();
        assert_eq!(dsp_lua(&b, "/b/luneo").unwrap(), "hl.dsp.exec_cmd(\"/b/luneo launch --here -- xdg-terminal-exec\")");
    }
}
