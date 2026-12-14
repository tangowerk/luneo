//! Hyprland config generated from luneo.toml (M12a, docs/m12a-hypr.md).
//!
//! luneo's shipped defaults (`assets/hypr/defaults.toml`, compiled in) merged with `[hypr]` of
//! luneo.toml become `~/.config/hypr/luneo.lua`; `hyprland.lua` is a loader written by luneo. The
//! first run backs the old `hyprland.lua` up (`*.luneo-bak-<stamp>`, `luneo uninstall`
//! puts it back) and imports what belongs to this machine: the monitor layout and the keyboard
//! layout as Hyprland runs them now.
//!
//! Every change is checked with `Hyprland --verify-config` before it replaces the live file; a
//! config that fails keeps the previous one (introspect `.hyprconf.error`).

use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use toml::{Table, Value};

use crate::app::App;

const DEFAULTS: &str = include_str!("../../../assets/hypr/defaults.toml");
/// The loader's marker: a hyprland.lua containing it is luneo's (restore.rs knows it too).
pub const LOADER_MARKER: &str = "-- luneo: generated Hyprland config";
/// `[hypr]` keys that are not hl.config option sections.
const RESERVED: [&str; 10] =
    ["monitor", "bind", "window_rule", "layer_rule", "workspace_rule", "curve", "animation", "env", "exec", "motion"];
/// Keyboard options imported on the first run (machine-specific, not in the defaults).
const KB_OPTIONS: [&str; 4] = ["kb_layout", "kb_variant", "kb_model", "kb_options"];

#[derive(Default)]
pub struct State {
    /// Last generated Lua (written or not).
    lua: String,
    pub error: Option<String>,
    pub written: Option<String>,
    pub migrated: Option<String>,
}

/// Where the Hyprland files go: `$LUNEO_HYPR_DIR`, else `~/.config/hypr`. Isolated test runs
/// (`LUNEO_CONFIG` set) never touch the real Hyprland config unless `LUNEO_HYPR_DIR` says where.
fn hypr_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("LUNEO_HYPR_DIR") {
        return Some(PathBuf::from(d));
    }
    if std::env::var_os("LUNEO_CONFIG").is_some() {
        return None;
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("hypr"))
}

/// The `luneo` CLI next to this luneod (installed: ~/.local/bin or /usr/bin; dev: target/…).
pub fn luneo_bin() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("luneo")))
        .filter(|p| p.is_file())
        .map_or_else(|| "luneo".into(), |p| p.to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------------------------
// Merge

/// luneo's defaults merged with the user's `[hypr]`.
pub fn merged(user: &Table) -> Result<Table, String> {
    let mut base = defaults()?.clone();
    let motion = Motion::from(user.get("motion"));
    motion.apply(&mut base);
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

pub fn list(v: &Value) -> Vec<Table> {
    v.as_array().map(|a| a.iter().filter_map(|e| e.as_table().cloned()).collect()).unwrap_or_default()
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
    let user = list(user);
    let norm = |t: &Table| t.get("keys").and_then(Value::as_str).map(norm_keys);
    let taken: Vec<String> = user.iter().filter_map(norm).collect();
    let mut out: Vec<Table> =
        base.get("bind").map(list).unwrap_or_default().into_iter().filter(|d| norm(d).is_none_or(|k| !taken.contains(&k))).collect();
    out.extend(user.into_iter().filter(|u| u.get("unbind").and_then(Value::as_bool) != Some(true)));
    base.insert("bind".into(), Value::Array(out.into_iter().map(Value::Table).collect()));
}

/// "super+ shift + w" → "SHIFT + SUPER + W" (modifier order and case don't matter to Hyprland).
pub fn norm_keys(k: &str) -> String {
    let mut parts: Vec<String> = k.split('+').map(|p| p.trim().to_uppercase()).filter(|p| !p.is_empty()).collect();
    let key = parts.pop().unwrap_or_default();
    parts.sort();
    parts.push(key);
    parts.join(" + ")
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

/// Option tables with Hyprland's flat names ("col.active_border", "shadow:enabled") nested.
fn nest(t: &Table) -> Table {
    let mut out = Table::new();
    for (k, v) in t {
        let v = match v {
            Value::Table(s) => Value::Table(nest(s)),
            v => v.clone(),
        };
        let parts: Vec<&str> = k.split([':', '.']).filter(|p| !p.is_empty()).collect();
        let mut cur = &mut out;
        for p in &parts[..parts.len().saturating_sub(1)] {
            let e = cur.entry(p.to_string()).or_insert_with(|| Value::Table(Table::new()));
            if !e.is_table() {
                *e = Value::Table(Table::new());
            }
            cur = e.as_table_mut().expect("table");
        }
        let last = parts.last().map_or(k.as_str(), |p| p).to_string();
        match (cur.get_mut(&last), v) {
            (Some(Value::Table(a)), Value::Table(b)) => *a = merge(a.clone(), &b),
            (_, v) => {
                cur.insert(last, v);
            }
        }
    }
    out
}

fn without(t: &Table, keys: &[&str]) -> Table {
    t.iter().filter(|(k, _)| !keys.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()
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

/// The merged binds (luneo's defaults + the user's), and the defaults alone.
pub fn bind_lists(app: &App) -> Result<(Vec<Table>, Vec<Table>), String> {
    let mut all = merged(&app.core.config.hypr)?.get("bind").map(list).unwrap_or_default();
    let mut defaults = merged(&Table::new())?.get("bind").map(list).unwrap_or_default();
    if crate::wmc::on(app) {
        all.iter_mut().chain(defaults.iter_mut()).for_each(|b| session_desc(b));
    }
    Ok((all, defaults))
}

/// Default bind texts that name Hyprland say it neutrally on luneo-wm (shown in Setup → Keys and
/// the key lookup; the bind itself is unchanged).
fn session_desc(b: &mut Table) {
    if b.get("desc").and_then(Value::as_str) == Some("Leave Hyprland") {
        b.insert("desc".into(), "Leave session".into());
    }
}

/// The dispatcher expression (`hl.dsp.…(…)`) of the generated bind on `combo` ("super+RETURN"):
/// the panel runs it directly, since replayed keys don't trigger Hyprland binds (B-082).
pub fn bind_dispatch(app: &App, combo: &str) -> Option<String> {
    let cfg = merged(&app.core.config.hypr).ok()?;
    let want = norm_keys(combo);
    let b = cfg.get("bind").map(list)?.into_iter().find(|b| b.get("keys").and_then(Value::as_str).is_some_and(|k| norm_keys(k) == want))?;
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

fn bind_lua(b: &Table, luneo: &str) -> Result<String, String> {
    let keys = b.get("keys").and_then(Value::as_str).ok_or("bind without keys")?;
    let dsp = dsp_lua(b, luneo)?;
    let mut opts = without(b, &["keys", "luneo", "exec", "dsp", "args", "desc", "unbind"]);
    if let Some(d) = b.get("desc") {
        opts.insert("description".into(), d.clone());
    }
    Ok(if opts.is_empty() {
        format!("hl.bind({}, {dsp})\n", lua_str(keys))
    } else {
        format!("hl.bind({}, {dsp}, {})\n", lua_str(keys), lua_inline(&opts))
    })
}

/// The equal grid layout `lua:luneo-grid` (assets/hypr/grid.lua).
const GRID_LUA: &str = include_str!("../../../assets/hypr/grid.lua");

/// The island layout `lua:luneo-isle` (assets/hypr/isle.lua, B-131).
const ISLE_LUA: &str = include_str!("../../../assets/hypr/isle.lua");

/// Super+1…0 per monitor: the dispatcher `hl.dsp.luneo_workspace` (assets/hypr/workspaces.lua).
const WS_LUA: &str = include_str!("../../../assets/hypr/workspaces.lua");

/// Rescue when luneod doesn't come up (B-132, fresh-install report): it paints the background and
/// runs luneo's binds, so without it the screen stays black and nothing answers. From 10 s after
/// Hyprland started, a `luneo ping` runs every 5 s; after two failures in a row (20 s) Hyprland's
/// own background and logo come back with large notifications naming the way out (Super+Return
/// still opens a terminal: `luneo launch` starts it directly then; Super+Shift+Escape leaves
/// Hyprland). They stay until a ping answers, then go; the checks stop once luneod answered (N3:
/// small text top right was easy to miss on a large screen).
///
/// Nothing here may block Hyprland (review C-04): the ping runs through `hl.exec_cmd` in the
/// background and touches a marker file that the next tick reads. Its output, not an exit code:
/// Hyprland ignores SIGCHLD, so `os.execute` and `popen():close()` never return one.
fn rescue_lua(luneo: &str) -> String {
    // The timers start with Hyprland (hyprland.start), not at load: `Hyprland --verify` (our check
    // of every generated config) crashed tearing down a timer made at load time (0.57.2).
    format!(
        r#"
-- Rescue: luneod not answering 20 s after Hyprland started (see luneo doctor).
local rescue_texts = {{
  "luneo isn't running",
  "Super+Return opens a terminal: run  luneo doctor",
  "Super+Shift+Escape leaves Hyprland",
}}
-- A reload (luneod writes this file as it comes up) starts a new Lua state, but Hyprland keeps
-- the notifications: clear an earlier notice by its text.
for _, n in ipairs(hl.notification.get() or {{}}) do
  local ok, t = pcall(function() return n:get_text() end)
  for _, mine in ipairs(rescue_texts) do
    if ok and t == mine then
      pcall(function() n:dismiss() end)
    end
  end
end
LUNEO_RESCUE = {{ fails = 0, probing = false }}
LUNEO_RESCUE.marker = (os.getenv("XDG_RUNTIME_DIR") or "/tmp") .. "/luneo-rescue-" .. (os.getenv("HYPRLAND_INSTANCE_SIGNATURE") or "hypr")
function LUNEO_RESCUE_PROBE()
  os.remove(LUNEO_RESCUE.marker)
  hl.exec_cmd({ping} .. " >/dev/null 2>&1 && touch '" .. LUNEO_RESCUE.marker .. "'")
  LUNEO_RESCUE.probing = true
end
function LUNEO_RESCUE_SHOW()
  hl.config({{ misc = {{ background_color = "rgb(1d1f26)", disable_hyprland_logo = false }} }})
  local day, c = 86400000, "rgb(ff8800)"
  LUNEO_RESCUE.notes = {{
    hl.notification.create({{ text = rescue_texts[1], duration = day, font_size = 40, icon = "warning", color = c }}),
    hl.notification.create({{ text = rescue_texts[2], duration = day, font_size = 24, icon = "info", color = c }}),
    hl.notification.create({{ text = rescue_texts[3], duration = day, font_size = 24, icon = "info", color = c }}),
  }}
end
function LUNEO_RESCUE_TICK()
  local r = LUNEO_RESCUE
  if r.probing then
    local f = io.open(r.marker, "r")
    if f then
      f:close()
      os.remove(r.marker)
      for _, n in ipairs(r.notes or {{}}) do
        n:dismiss()
      end
      r.notes = nil
      r.timer:set_enabled(false)
      r.probing = false
      return
    end
    r.fails = r.fails + 1
    if r.fails >= 2 and not r.notes then
      LUNEO_RESCUE_SHOW()
    end
  end
  LUNEO_RESCUE_PROBE()
end
hl.on("hyprland.start", function()
  hl.timer(function()
    LUNEO_RESCUE_PROBE()
    LUNEO_RESCUE.timer = hl.timer(LUNEO_RESCUE_TICK, {{ timeout = 5000, type = "repeat" }})
  end, {{ timeout = 10000, type = "oneshot" }})
end)
"#,
        ping = lua_str(&format!("timeout 3 {luneo} ping"))
    )
}

/// The generated luneo.lua for `cfg` (merged defaults + user).
pub fn render(cfg: &Table, luneo: &str, theme: &Path) -> Result<String, String> {
    let mut o = String::new();
    o.push_str("-- Generated by luneo from luneo.toml ([hypr]) and luneo's defaults. Do not edit: luneo overwrites it.\n\n");
    o.push_str("-- App theme (border colours); [hypr] options below win until the next theme switch.\n");
    o.push_str(&format!("pcall(dofile, {})\n\n", lua_str(&theme.to_string_lossy())));
    // luneo's layouts, registered before general.layout names them (an unknown name falls back
    // to dwindle).
    o.push_str(GRID_LUA);
    o.push('\n');
    o.push_str(ISLE_LUA);
    o.push('\n');
    o.push_str(WS_LUA);
    o.push('\n');
    let opts = nest(&without(cfg, &RESERVED));
    if !opts.is_empty() {
        o.push_str(&format!("hl.config({})\n\n", lua_table(&opts, 0)));
    }
    if let Some(Value::Table(env)) = cfg.get("env") {
        for (k, v) in env {
            // `NAME = false` in the user file turns a default variable off.
            if v.as_bool() == Some(false) {
                continue;
            }
            let v = v.as_str().map(str::to_string).unwrap_or_else(|| lua_val(v, 0).trim_matches('"').to_string());
            o.push_str(&format!("hl.env({}, {})\n", lua_str(k), lua_str(&v)));
        }
        o.push('\n');
    }
    for m in cfg.get("monitor").map(list).unwrap_or_default() {
        o.push_str(&format!("hl.monitor({})\n", lua_inline(&m)));
    }
    if let Some(Value::Table(c)) = cfg.get("curve") {
        o.push('\n');
        for (name, pts) in c {
            let p: Vec<f64> =
                pts.as_array().map(|a| a.iter().filter_map(|x| x.as_float().or(x.as_integer().map(|i| i as f64))).collect()).unwrap_or_default();
            let [x1, y1, x2, y2] = p[..] else { return Err(format!("curve {name}: needs [x1, y1, x2, y2]")) };
            o.push_str(&format!(
                "hl.curve({}, {{ type = \"bezier\", points = {{ {{ {x1}, {y1} }}, {{ {x2}, {y2} }} }} }})\n",
                lua_str(name)
            ));
        }
    }
    if let Some(Value::Table(a)) = cfg.get("animation") {
        for (leaf, v) in a {
            let Value::Table(t) = v else { continue };
            let mut s = Table::new();
            s.insert("leaf".into(), Value::String(leaf.clone()));
            s.insert("enabled".into(), t.get("enabled").cloned().unwrap_or(Value::Boolean(true)));
            for (k, v) in t {
                match k.as_str() {
                    "enabled" => {}
                    "curve" => {
                        s.insert("bezier".into(), v.clone());
                    }
                    _ => {
                        s.insert(k.clone(), v.clone());
                    }
                }
            }
            o.push_str(&format!("hl.animation({})\n", lua_inline(&s)));
        }
    }
    for (name, f) in [("window_rule", "hl.window_rule"), ("layer_rule", "hl.layer_rule"), ("workspace_rule", "hl.workspace_rule")] {
        let rules = cfg.get(name).map(list).unwrap_or_default();
        if !rules.is_empty() {
            o.push('\n');
        }
        for r in rules {
            o.push_str(&format!("{f}({})\n", lua_inline(&r)));
        }
    }
    let binds = cfg.get("bind").map(list).unwrap_or_default();
    if !binds.is_empty() {
        o.push('\n');
    }
    for b in binds {
        o.push_str(&bind_lua(&b, luneo)?);
    }
    // Setup records a key combination in this submap: no binds fire, so every key reaches the
    // panel. Escape leaves it in any case (also if luneod died while recording).
    o.push_str(&format!(
        "\nhl.define_submap({}, function()\n  hl.bind(\"Escape\", hl.dsp.submap(\"reset\"), {{ non_consuming = true }})\nend)\n",
        lua_str(RECORD_SUBMAP)
    ));
    let execs: Vec<String> = cfg
        .get("exec")
        .map(list)
        .unwrap_or_default()
        .iter()
        .filter_map(|e| e.get("cmd").and_then(Value::as_str).map(|c| format!("  hl.exec_cmd({})\n", lua_str(c))))
        .collect();
    // A guest's nested Hyprland must not autostart: the user's programs would start twice, and
    // dbus-update-activation-environment would point the user's systemd and D-Bus environment at
    // the nested compositor (the user's luneod then failed to start, 2026-12-06).
    if !execs.is_empty() && !crate::guest() {
        o.push_str(&format!("\nhl.on(\"hyprland.start\", function()\n{}end)\n", execs.concat()));
    }
    o.push_str(&rescue_lua(luneo));
    Ok(o)
}

/// The two-line hyprland.lua.
fn loader(generated: &Path) -> String {
    format!("{LOADER_MARKER}: settings live in luneo.toml ([hypr]), see `luneo panel setup`.\ndofile({})\n", lua_str(&generated.to_string_lossy()))
}

// ---------------------------------------------------------------------------------------------
// Files

/// `Hyprland --verify-config` on a candidate file (must end in .lua).
fn verify(path: &Path) -> Result<(), String> {
    let out = crate::spawn::command("Hyprland")
        .arg("--verify-config")
        .arg("-c")
        .arg(path)
        .output()
        .map_err(|e| format!("Hyprland --verify-config: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    if out.status.success() && text.contains("config ok") {
        return Ok(());
    }
    let result = text.split("Config parsing result:").nth(1).unwrap_or(&text);
    let msg: Vec<&str> = result.lines().map(str::trim).filter(|l| !l.is_empty()).take(6).collect();
    Err(format!("Hyprland rejects the generated config: {}", msg.join(" | ")))
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("lua.luneo-tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// "20261205-013012" (local time), the stamp of `*.luneo-bak-*` files.
pub(crate) fn stamp() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

// ---------------------------------------------------------------------------------------------
// Migration (first run)

/// What the running Hyprland has that belongs to this machine: monitor rules and keyboard options.
fn machine_import(app: &App, defaults: &Table) -> (Vec<Table>, Table) {
    let Some(h) = app.core.hypr.as_ref() else { return (Vec::new(), Table::new()) };
    let mut mons = Vec::new();
    if let Ok(Json::Array(ms)) = h.request("j/monitors all").map(|r| serde_json::from_str::<Json>(&r).unwrap_or(Json::Null)) {
        for m in ms {
            let name = m["name"].as_str().unwrap_or_default();
            if name.is_empty() || name.starts_with("HEADLESS") || name.starts_with("LUNEO-TEST") {
                continue;
            }
            let desc = m["description"].as_str().unwrap_or_default();
            let output = if name.starts_with("eDP") || desc.is_empty() { name.to_string() } else { format!("desc:{desc}") };
            let mut t = Table::new();
            t.insert("output".into(), Value::String(output));
            if m["disabled"].as_bool() == Some(true) {
                t.insert("disabled".into(), Value::Boolean(true));
            } else {
                let (w, hh, r) = (m["width"].as_i64().unwrap_or(0), m["height"].as_i64().unwrap_or(0), m["refreshRate"].as_f64().unwrap_or(60.0));
                t.insert("mode".into(), Value::String(format!("{w}x{hh}@{:.2}", r)));
                t.insert("position".into(), Value::String(format!("{}x{}", m["x"].as_i64().unwrap_or(0), m["y"].as_i64().unwrap_or(0))));
                let s = m["scale"].as_f64().unwrap_or(1.0);
                t.insert("scale".into(), Value::Float((s * 1000.0).round() / 1000.0));
                if let Some(tr) = m["transform"].as_i64().filter(|t| *t != 0) {
                    t.insert("transform".into(), Value::Integer(tr));
                }
            }
            mons.push(t);
        }
    }
    let mut input = Table::new();
    let def_input = defaults.get("input").and_then(Value::as_table);
    for k in KB_OPTIONS {
        let Ok(r) = h.request(&format!("j/getoption input:{k}")) else { continue };
        let Ok(j) = serde_json::from_str::<Json>(&r) else { continue };
        let Some(v) = j["str"].as_str().filter(|v| !v.is_empty() && *v != "[[EMPTY]]") else { continue };
        let def = def_input.and_then(|t| t.get(k)).and_then(Value::as_str).unwrap_or(if k == "kb_layout" { "us" } else { "" });
        if v != def {
            input.insert(k.into(), Value::String(v.to_string()));
        }
    }
    (mons, input)
}

/// luneo.toml with the imported monitors (if it has none) and keyboard options added.
fn import_into(text: &str, mons: &[Table], input: &Table, has_monitors: bool) -> Result<String, String> {
    use toml_edit::{ArrayOfTables, DocumentMut, Item, Table as ETable};
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let hypr = doc.entry("hypr").or_insert(Item::Table(ETable::new())).as_table_mut().ok_or("[hypr] is not a table")?;
    hypr.set_implicit(true);
    if !input.is_empty() {
        let it = hypr.entry("input").or_insert(Item::Table(ETable::new())).as_table_mut().ok_or("[hypr.input] is not a table")?;
        for (k, v) in input {
            if !it.contains_key(k) {
                it.insert(k, toml_edit::value(v.as_str().unwrap_or_default()));
            }
        }
    }
    if !has_monitors && !mons.is_empty() {
        let mut aot = ArrayOfTables::new();
        for m in mons {
            let mut t = ETable::new();
            for (k, v) in m {
                let ev = match v {
                    Value::String(s) => toml_edit::value(s.as_str()),
                    Value::Float(f) => toml_edit::value(*f),
                    Value::Integer(i) => toml_edit::value(*i),
                    Value::Boolean(b) => toml_edit::value(*b),
                    _ => continue,
                };
                t.insert(k, ev);
            }
            aot.push(t);
        }
        hypr.insert("monitor", Item::ArrayOfTables(aot));
    }
    Ok(doc.to_string())
}

// ---------------------------------------------------------------------------------------------
// Sync

/// Brings the Hyprland files in line with the config: migrates on the first run, regenerates
/// luneo.lua when it changed (verified first) and reloads Hyprland.
pub fn sync(app: &mut App) {
    if let Err(e) = sync_inner(app) {
        eprintln!("luneod: hyprland config: {e}");
        app.core.hyprconf.error = Some(e);
    }
}

fn sync_inner(app: &mut App) -> Result<(), String> {
    let Some(dir) = hypr_dir() else { return Ok(()) };
    if app.core.hypr.is_none() {
        return Ok(());
    }
    let main = dir.join("hyprland.lua");
    let generated = dir.join("luneo.lua");
    let current_main = std::fs::read_to_string(&main).unwrap_or_default();
    let migrate = !current_main.contains(LOADER_MARKER);

    let mut user = app.core.config.hypr.clone();
    let mut new_config_text = None;
    if migrate {
        let defaults = merged(&Table::new())?;
        let (mons, input) = machine_import(app, &defaults);
        let has_monitors = user.get("monitor").is_some_and(|m| !list(m).is_empty());
        let text = import_into(&app.core.config_text, &mons, &input, has_monitors)?;
        let cfg = crate::config::Config::parse(&text)?;
        user = cfg.hypr.clone();
        new_config_text = Some(text);
    }

    crate::focusfx::hypr_overrides(app, &mut user);
    crate::winpill::hypr_overrides(app, &mut user);
    crate::islands::hypr_overrides(app, &mut user);
    blur_overrides(app, &mut user);
    let shader_changed = crate::focusfx::sync_shader(app);
    let cfg = merged(&user)?;
    let lua = render(&cfg, &luneo_bin(), &crate::apptheme::out_dir().join("hyprland.lua"))?;
    let on_disk = std::fs::read_to_string(&generated).unwrap_or_default();
    if lua == app.core.hyprconf.lua && on_disk == lua && !migrate {
        if shader_changed {
            reload_shaders(app);
        }
        return Ok(());
    }
    app.core.hyprconf.lua = lua.clone();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if on_disk != lua {
        let cand = dir.join("luneo.verify.lua");
        std::fs::write(&cand, &lua).map_err(|e| format!("{}: {e}", cand.display()))?;
        let ok = verify(&cand);
        let _ = std::fs::remove_file(&cand);
        ok?;
        write_atomic(&generated, &lua)?;
        app.core.hyprconf.written = Some(stamp());
    }
    if migrate {
        let ts = stamp();
        if !current_main.is_empty() {
            let bak = dir.join(format!("hyprland.lua.luneo-bak-{ts}"));
            std::fs::write(&bak, &current_main).map_err(|e| format!("{}: {e}", bak.display()))?;
        }
        if let Some(text) = new_config_text.filter(|t| *t != app.core.config_text) {
            let path = app.core.config_path.clone().unwrap_or_else(crate::config::path);
            // config::write creates ~/.config/luneo: a fresh install has none, and a plain write
            // failed there, so the loader was never written (B-132 retest).
            crate::config::write(&path, &text)?;
        }
        write_atomic(&main, &loader(&generated))?;
        app.core.hyprconf.migrated = Some(ts);
        eprintln!("luneod: hyprland config migrated (hyprland.lua backed up, luneo.lua generated)");
    }
    app.core.hyprconf.error = None;
    if let Some(h) = app.core.hypr.as_ref() {
        match h.request("reload") {
            Ok(r) if r.trim() == "ok" => {}
            Ok(r) => eprintln!("luneod: hyprctl reload: {}", r.trim()),
            Err(e) => eprintln!("luneod: hyprctl reload: {e}"),
        }
    }
    if shader_changed {
        reload_shaders(app);
    }
    Ok(())
}

/// Whether luneo's surfaces get Hyprland's blur: `[theme] blur`, auto = translucent themes (Glass).
pub fn blur_on(app: &App) -> bool {
    match app.core.config.theme.blur.as_str() {
        "on" => true,
        "off" => false,
        _ => crate::themes::load(&app.core.config.theme.name).is_ok_and(|d| d.base == luneo_render::theme::ThemeName::Glass),
    }
}

/// Blur behind luneo's surfaces (B-023): Hyprland blurs layers only with its global blur on, so
/// that goes on, plus a layer rule for luneo's translucent surfaces; when the user's own blur is
/// off, a window rule keeps windows unblurred as before.
fn blur_overrides(app: &App, user: &mut Table) {
    if !blur_on(app) {
        return;
    }
    let own = merged(user)
        .ok()
        .and_then(|c| c.get("decoration")?.get("blur")?.get("enabled")?.as_bool())
        .unwrap_or(false);
    let deco = user.entry("decoration").or_insert_with(|| Value::Table(Table::new()));
    if let Some(d) = deco.as_table_mut() {
        let blur = d.entry("blur").or_insert_with(|| Value::Table(Table::new()));
        if let Some(b) = blur.as_table_mut() {
            b.insert("enabled".into(), Value::Boolean(true));
        }
    }
    let rule = |text: &str| text.parse::<Table>().map(Value::Table).ok();
    let push = |user: &mut Table, key: &str, v: Option<Value>| {
        let Some(v) = v else { return };
        if let Some(a) = user.entry(key).or_insert_with(|| Value::Array(Vec::new())).as_array_mut() {
            a.push(v);
        }
    };
    push(
        user,
        "layer_rule",
        rule(r#"name = "luneo-blur"
match = { namespace = "^luneo-(panel|toast|osd|bluetooth|keep)$" }
blur = true
ignore_alpha = 0.4"#),
    );
    if !own {
        push(
            user,
            "window_rule",
            rule(r#"name = "luneo-no-window-blur"
match = { class = ".*" }
no_blur = true"#),
        );
    }
}

/// Hyprland reads `~/.config/hypr/shaders/*` only on `reloadshaders` (a config reload doesn't).
fn reload_shaders(app: &App) {
    if let Some(h) = app.core.hypr.as_ref() {
        match h.request("reloadshaders") {
            Ok(r) if r.trim() == "ok" => {}
            Ok(r) => eprintln!("luneod: hyprctl reloadshaders: {}", r.trim()),
            Err(e) => eprintln!("luneod: hyprctl reloadshaders: {e}"),
        }
    }
}

/// Introspection.
pub fn state(app: &App) -> Json {
    let s = &app.core.hyprconf;
    json!({
        "dir": hypr_dir().map(|d| d.to_string_lossy().into_owned()),
        "error": s.error,
        "written": s.written,
        "migrated": s.migrated,
        "bytes": s.lua.len(),
    })
}

/// The Lua luneo would generate now (`luneo run hypr.preview`).
pub fn preview(app: &App) -> Result<String, String> {
    let cfg = merged(&app.core.config.hypr)?;
    render(&cfg, &luneo_bin(), &crate::apptheme::out_dir().join("hyprland.lua"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn leave_text_is_neutral_on_wm() {
        let mut b: Table = toml::from_str("keys = \"SUPER + SHIFT + ESCAPE\"\ndesc = \"Leave Hyprland\"").unwrap();
        session_desc(&mut b);
        assert_eq!(b["desc"].as_str(), Some("Leave session"));
        let mut o: Table = toml::from_str("desc = \"Terminal\"").unwrap();
        session_desc(&mut o);
        assert_eq!(o["desc"].as_str(), Some("Terminal"));
    }

    use super::*;

    fn t(s: &str) -> Table {
        toml::from_str(s).unwrap()
    }

    #[test]
    fn defaults_parse_and_render() {
        let cfg = merged(&Table::new()).unwrap();
        let lua = render(&cfg, "/x/luneo", Path::new("/t/hyprland.lua")).unwrap();
        assert!(lua.contains("hl.config({"));
        assert!(lua.contains("hl.bind("));
        // LUNEO_HYPR_DUMP=/path.lua: write it out for `Hyprland --verify-config`.
        if let Some(p) = std::env::var_os("LUNEO_HYPR_DUMP") {
            std::fs::write(p, lua).unwrap();
        }
    }

    #[test]
    fn rescue_never_blocks_hyprland() {
        let lua = rescue_lua("/x/luneo");
        // Hyprland ignores SIGCHLD (no exit codes), and a blocking call freezes the compositor:
        // the ping runs in the background and leaves a marker file.
        for blocking in ["os.execute(", "io.popen(", ":read("] {
            assert!(!lua.contains(blocking), "{blocking} in {lua}");
        }
        assert!(lua.contains(r#"hl.exec_cmd("timeout 3 /x/luneo ping" .. " >/dev/null 2>&1 && touch '""#), "{lua}");
        assert!(lua.contains("io.open(r.marker"));
        // Two failed checks before the notice; dismissed and stopped once a ping answered.
        assert!(lua.contains("r.fails >= 2"));
        // A reload (luneod rewrites luneo.lua as it comes up) clears an earlier notice.
        assert!(lua.find("n:get_text()").unwrap() < lua.find("LUNEO_RESCUE = {").unwrap());
        assert!(lua.contains(":dismiss()") && lua.contains("set_enabled(false)"));
        // Timers only inside hyprland.start (Hyprland --verify crashed on load-time timers).
        let start = lua.find("hl.on(\"hyprland.start\"").unwrap();
        assert!(!lua[..start].contains("hl.timer("));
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
    fn nests_flat_option_names() {
        let n = nest(&t("[general]\n\"col.active_border\" = \"x\"\n[decoration]\n\"shadow:enabled\" = false"));
        assert_eq!(n["general"]["col"]["active_border"].as_str(), Some("x"));
        assert_eq!(n["decoration"]["shadow"]["enabled"].as_bool(), Some(false));
    }

    #[test]
    fn monitor_values_are_escaped() {
        let user: Table = toml::from_str("[[hypr.monitor]]\noutput = 'x\" }) os.execute(\"rm'\nscale = 1\n").unwrap();
        let cfg = merged(user.get("hypr").and_then(Value::as_table).unwrap()).unwrap();
        let lua = render(&cfg, "/b/luneo", Path::new("/t.lua")).unwrap();
        assert!(lua.contains("output = \"x\\\" }) os.execute(\\\"rm\""), "{lua}");
    }

    #[test]
    fn panel_combo_finds_default_bind() {
        let cfg = merged(&Table::new()).unwrap();
        let b = cfg["bind"].as_array().unwrap().iter().filter_map(Value::as_table)
            .find(|b| norm_keys(b["keys"].as_str().unwrap()) == norm_keys("super+RETURN")).unwrap().clone();
        assert_eq!(dsp_lua(&b, "/b/luneo").unwrap(), "hl.dsp.exec_cmd(\"/b/luneo launch --here -- xdg-terminal-exec\")");
    }

    #[test]
    fn bind_lua_forms() {
        let b = bind_lua(&t("keys = \"SUPER + F\"\ndsp = \"window.fullscreen\"\nargs = { mode = \"fullscreen\" }\ndesc = \"Full\""), "l").unwrap();
        assert!(b.starts_with("hl.bind(\"SUPER + F\", hl.dsp.window.fullscreen({"));
        assert!(b.contains("description = \"Full\""));
        let b = bind_lua(&t("keys = \"SUPER + S\"\ndsp = \"workspace.toggle_special\"\nargs = \"scratchpad\""), "l").unwrap();
        assert_eq!(b, "hl.bind(\"SUPER + S\", hl.dsp.workspace.toggle_special(\"scratchpad\"))\n");
        let b = bind_lua(&t("keys = \"SUPER + SPACE\"\nluneo = \"panel\""), "/b/luneo").unwrap();
        assert!(b.contains("hl.dsp.exec_cmd(\"/b/luneo panel\")"));
        assert!(bind_lua(&t("keys = \"A\"\ndsp = \"x(); os.exit\""), "l").is_err());
    }

    #[test]
    fn imports_into_toml() {
        let mut m = Table::new();
        m.insert("output".into(), Value::String("eDP-1".into()));
        m.insert("scale".into(), Value::Float(1.5));
        let mut i = Table::new();
        i.insert("kb_layout".into(), Value::String("de".into()));
        let out = import_into("[theme]\nname = \"ember\"\n", &[m], &i, false).unwrap();
        let c = crate::config::Config::parse(&out).unwrap();
        assert_eq!(c.hypr["input"]["kb_layout"].as_str(), Some("de"));
        assert_eq!(list(&c.hypr["monitor"])[0]["scale"].as_float(), Some(1.5));
    }
}
