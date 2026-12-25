//! The TV set's mode while a game runs: the `mode` of its [[beam]] in luneo.toml, put back afterwards.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::library::Look;
use luneo_beam_proto::Mode;
use luneo_wmconf::{BeamGeometry, Flicker};
use luneo_kit::desk::luneod;
use serde_json::{Value, json};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use toml_edit::DocumentMut;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::{Connection, QueueHandle};

/// luneod answers at once; while it restarts the next question gets the answer.
const ANSWER: Duration = Duration::from_secs(2);

pub struct Screen {
    conf: PathBuf,
    /// Notes the mode to put back, also for the next start after a crash.
    note: PathBuf,
    pub name: String,
    before: Setting,
    ours: Setting,
}

/// Mode and place of the picture (as `shift` in luneo.toml, `None`: not there).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Setting {
    pub mode: String,
    pub shift: Option<[i16; 2]>,
    /// `render` and `game_filter`, for Steam's games.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render: Option<[u16; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Flicker>,
}

/// Where the picture sits in each mode, set in the window. A mode nobody set has the TV's own `shift`.
fn places_path() -> PathBuf {
    crate::state_dir().join("picture.json")
}

fn places() -> BTreeMap<String, [i16; 2]> {
    std::fs::read(places_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn place(mode: &str) -> [i16; 2] {
    places().get(mode).copied().or_else(|| unset_place(mode)).unwrap_or_default()
}

fn unset_place(mode: &str) -> Option<[i16; 2]> {
    let text = std::fs::read_to_string(luneo_wmconf::default_path()).ok()?;
    Mode::from_name(mode).and_then(|m| shift_of(&text, m)).or_else(|| find(&text, None).ok()?.1.shift)
}

/// Moves the picture of a mode, at once if the TV set shows it. False: no room.
pub fn set_place(mode: &str, to: [i16; 2]) -> Result<bool, String> {
    if !matches!(Mode::from_name(mode), Some(Mode::Scart(s)) if s.shifted(to[0], to[1]).is_some()) {
        return Ok(false);
    }
    let mut all = places();
    all.insert(mode.into(), to);
    crate::library::write(&places_path(), &serde_json::to_string(&all).map_err(|e| e.to_string())?)?;
    let conf = luneo_wmconf::default_path();
    let text = std::fs::read_to_string(&conf).map_err(|e| e.to_string())?;
    if crate::library::running().is_some_and(|n| !n.monitor)
        && let Ok((name, now)) = find(&text, None)
        && now.mode == mode
    {
        write(&conf, &name, &Setting { shift: Some(to), ..now })?;
    }
    Ok(true)
}

/// Names of the screens that are there, and their first mode's rate in mHz; the active one first.
pub fn outputs() -> Vec<(String, u32)> {
    let Some(state) = state() else { return Vec::new() };
    outputs_in(&state)
}

fn outputs_in(state: &Value) -> Vec<(String, u32)> {
    let active = state["views"].as_array().into_iter().flatten().find(|w| w["active"] == true).and_then(|w| w["monitor"].as_str());
    let rate = |o: &Value| o["modes"][0].as_str().and_then(|m| m.split_once('@')?.1.parse::<f64>().ok()).map_or(60_000, |hz| (hz * 1000.0).round() as u32);
    let mut l: Vec<(String, u32)> = state["monitors"].as_array().into_iter().flatten().filter_map(|o| Some((o["name"].as_str()?.to_string(), rate(o)))).collect();
    l.sort_by_key(|o| Some(o.0.as_str()) != active);
    l
}

/// Whether a TV set is on.
pub fn tv() -> bool {
    outputs().iter().any(|o| o.0.starts_with("NET-"))
}

/// The pixels of the largest monitor (no TV set).
pub fn monitor() -> Option<(u32, u32)> {
    let state = state()?;
    let size = |o: &Value| {
        let (w, h) = o["modes"][0].as_str()?.split_once('@')?.0.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    };
    let monitors = state["monitors"].as_array()?.iter().filter(|o| o["name"].as_str().is_some_and(|n| !n.starts_with("NET-")));
    monitors.filter_map(size).max_by_key(|s: &(u32, u32)| s.0 * s.1)
}

/// Puts an application's window on a screen and makes it fill that (`full`, else it is a window there), once it is there (a window rule may send it elsewhere).
pub fn to_output(app: &'static str, output: String, full: bool) {
    std::thread::spawn(move || {
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(100));
            let Some(state) = state() else { continue };
            // With its first picture: RetroArch forgets the sizes it was told before.
            let is = |w: &&Value| w["app_id"].as_str().is_some_and(|a| a.to_lowercase().contains(app)) && w["w"].as_u64() > Some(0);
            let Some(w) = state["windows"].as_array().and_then(|l| l.iter().find(is)) else { continue };
            return w["id"].as_u64().map_or((), |id| place_window(id, &output, full));
        }
    });
}

/// Asks luneod to do something with a window: luneo-wm hears only luneod.
fn window(id: u64, what: &str, more: Value) {
    let mut p = json!({ "id": id, "do": what });
    if let (Some(p), Value::Object(more)) = (p.as_object_mut(), more) {
        p.extend(more);
    }
    if let Err(e) = luneod("app.window", p, Some(ANSWER)) {
        eprintln!("luneo-games: window {what}: {e}");
    }
}

/// A window of a game: where it is.
pub struct Placed {
    pub id: u64,
    pub output: String,
    pub fullscreen: bool,
    /// As luneo-wm lays it out; the game's own pixels are `pixel_ratio` times as many.
    pub size: (u64, u64),
    pub floating: bool,
}

struct Outputs(RegistryState, OutputState);

impl OutputHandler for Outputs {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.1
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
}

impl ProvidesRegistryState for Outputs {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.0
    }
    registry_handlers![OutputState];
}

delegate_registry!(Outputs);
delegate_dispatch2!(Outputs);

/// Pixels of an X window per unit of its size in luneo-wm: the smallest scale of all screens, as luneo-wm tells Xwayland.
/// Test monitors nobody sees have an Xwayland of their own and don't count.
pub fn pixel_ratio() -> f64 {
    let ask = || {
        let conn = Connection::connect_to_env().ok()?;
        let (globals, mut queue) = registry_queue_init::<Outputs>(&conn).ok()?;
        let qh = queue.handle();
        let mut o = Outputs(RegistryState::new(&globals), OutputState::new(&globals, &qh));
        queue.roundtrip(&mut o).ok()?;
        queue.roundtrip(&mut o).ok()?;
        let infos = o.1.outputs().filter_map(|w| o.1.info(&w)).filter(|i| !i.name.as_ref().is_some_and(|n| n.starts_with("LUNEO-TEST")));
        infos.filter_map(|i| ratio(i.modes.iter().find(|m| m.current)?.dimensions, i.logical_size?)).min_by(f64::total_cmp)
    };
    ask().unwrap_or(1.0).max(1.0)
}

/// The longer sides, as the screen may be turned.
fn ratio(pixels: (i32, i32), logical: (i32, i32)) -> Option<f64> {
    let l = logical.0.max(logical.1);
    (l > 0).then(|| pixels.0.max(pixels.1) as f64 / l as f64)
}

/// The windows of the processes `is` knows, or named after this Steam game.
pub fn windows_of(steam: u32, is: impl Fn(i32) -> bool) -> Vec<Placed> {
    let Some(state) = state() else { return Vec::new() };
    let output = |w: &Value| state["views"].as_array().into_iter().flatten().find(|v| v["id"] == w["view"]).and_then(|v| v["monitor"].as_str()).unwrap_or_default().to_string();
    let name = format!("steam_app_{steam}");
    let ours = |w: &&Value| w["app_id"] == name.as_str() || w["pid"].as_i64().is_some_and(|p| is(p as i32));
    state["windows"].as_array().into_iter().flatten().filter(ours).filter_map(|w| Some(Placed { id: w["id"].as_u64()?, output: output(w), fullscreen: w["fullscreen"] == true, size: (w["w"].as_u64().unwrap_or(0), w["h"].as_u64().unwrap_or(0)), floating: w["floating"] == true })).collect()
}

/// Puts a window on a screen; `full`: it fills that afterwards, else it is a window.
pub fn place_window(id: u64, output: &str, full: bool) {
    // Off and on: a full screen window keeps its size when it changes the screen.
    let mut steps = vec![("show", json!({ "monitor": output })), ("fullscreen", json!({ "on": false }))];
    if full {
        steps.push(("fullscreen", json!({ "on": true })));
    }
    steps.push(("focus", json!({})));
    for (what, more) in steps {
        window(id, what, more);
        // Each size has to arrive before the next.
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// A window that floats becomes an app with a place of its own, like others.
pub fn give_place(id: u64) {
    window(id, "float", json!({ "on": false }));
}

/// A game's window draws so many pixels, whatever its place's size.
pub fn set_resolution(id: u64, size: [u16; 2]) {
    window(id, "resolution", json!({ "size": size }));
}

/// Steam's main window, if it is open.
pub fn steam_window() -> Option<u64> {
    state()?["windows"].as_array()?.iter().find(|w| w["app_id"] == "steam" && w["title"] == "Steam")?["id"].as_u64()
}

pub fn close_window(id: u64) {
    window(id, "close", json!({}));
}

pub fn focus_window(id: u64) {
    window(id, "focus", json!({}));
}

/// The Games window, opened if it isn't there.
pub fn show_games() {
    let open = state().and_then(|s| s["windows"].as_array()?.iter().find(|w| w["app_id"] == "luneo-games")?["id"].as_u64());
    match open {
        Some(id) => focus_window(id),
        None => _ = crate::unit("luneo-games-window", crate::program("luneo-games")).output(),
    }
}

/// The window a screen shows.
pub fn window_on(output: &str) -> Option<u64> {
    let state = state()?;
    let view = state["views"].as_array()?.iter().find(|w| w["monitor"] == output && w["shown"] == true)?["id"].as_u64()?;
    state["windows"].as_array()?.iter().find(|w| w["view"] == view && w["hidden"] != true)?["id"].as_u64()
}

/// Shows it there again once the screen is back.
pub fn bring_back(window: u64, output: &str) {
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        if outputs().iter().any(|o| o.0 == output) {
            return self::window(window, "show", json!({ "monitor": output }));
        }
    }
}

/// `[beam.geometry.<mode>]` of a TV set.
pub fn geometry(text: &str, name: &str, mode: &str) -> Option<BeamGeometry> {
    luneo_wmconf::parse(text).ok()?.beams.iter().find(|b| b.name == name)?.geometry.get(mode).copied()
}

/// Writes it, or takes it out.
pub fn set_geometry(conf: &Path, name: &str, mode: &str, g: Option<&BeamGeometry>) -> Result<(), String> {
    edit(conf, |text| with_geometry(text, name, mode, g))
}

fn with_geometry(text: &str, name: &str, mode: &str, g: Option<&BeamGeometry>) -> Result<String, String> {
    let mut doc = parse(text)?;
    let beam = beam_mut(&mut doc, name)?;
    if let Some(g) = g {
        let mut t = toml_edit::Table::new();
        t["area"] = toml_edit::value(toml_edit::Array::from_iter(g.area.map(i64::from)));
        for (key, v) in [("pincushion", g.pincushion), ("trapezoid", g.trapezoid), ("slant", g.slant), ("bow", g.bow)] {
            if v != 0.0 {
                t[key] = toml_edit::value(f64::from(v));
            }
        }
        let all = beam.entry("geometry").or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            toml_edit::Item::Table(t)
        });
        let all = all.as_table_like_mut().ok_or("geometry isn't a table")?;
        all.insert(mode, toml_edit::Item::Table(t));
    } else if let Some(all) = beam.get_mut("geometry").and_then(|g| g.as_table_like_mut()) {
        all.remove(mode);
        if all.is_empty() {
            beam.remove("geometry");
        }
    }
    let new = doc.to_string();
    luneo_wmconf::parse(&new).map_err(|e| e.to_string())?;
    Ok(new)
}

/// The middle of the desktop's picture tells where the TV set has its own: as a `shift`, for games of the same rate. An
/// arcade board's odd rate (55 Hz) takes the nearest one.
fn shift_of(text: &str, mode: Mode) -> Option<[i16; 2]> {
    let conf = luneo_wmconf::parse(text).ok()?;
    let b = conf.beams.iter().find(|b| b.enabled)?;
    let rate = |m: Mode| (1e9 / m.period_ns() as f64).round() as i32;
    let known = |(n, g): (&String, &BeamGeometry)| Some((Mode::from_name(n)?, *g)).filter(|(m, g)| m.is_scart() && g.area != [0; 4]);
    let far = |m: Mode| (rate(m) - rate(mode)).abs();
    let (m, g) = b.geometry.iter().filter_map(known).min_by_key(|(m, _)| far(*m)).filter(|(m, _)| mode.name().is_none() || far(*m) == 0)?;
    let [x, y, w, h] = g.area.map(i32::from);
    let lines = m.height() as i32 / if m.height() > 300 { 2 } else { 1 };
    let mut at = [(x + w / 2 - m.width() as i32 / 2) * 720 / m.width() as i32, (y + h / 2) * lines / m.height() as i32 - lines / 2];
    let Mode::Scart(s) = mode else { return None };
    // As far as the signal has room.
    while s.shifted(at[0] as i16, at[1] as i16).is_none() {
        if at == [0, 0] {
            return None;
        }
        at = if s.shifted(at[0] as i16, 0).is_none() { [at[0] - at[0].signum(), at[1]] } else { [at[0], at[1] - at[1].signum()] };
    }
    Some(at.map(|v| v as i16))
}

impl Screen {
    /// Switches the TV set `name` (none: the first one) and waits until its screen has the size.
    pub fn switch(conf: PathBuf, state: &Path, name: Option<&str>, mode: &str) -> Result<Screen, String> {
        Screen::with(conf, state, name, |text, before| {
            let shift = places().get(mode).copied().or_else(|| Mode::from_name(mode).and_then(|m| shift_of(text, m))).or(before.shift);
            Setting { mode: mode.into(), shift, render: None, filter: None }
        })
    }

    /// For a Steam game: a mode with the desktop's geometry, and how the game's picture gets into it.
    pub fn look(conf: PathBuf, state: &Path, look: &Look) -> Result<Screen, String> {
        // One from before these settings would refuse luneo.toml.
        let new = crate::geometry::fresh_wm();
        if !new {
            eprintln!("luneo-games: luneo was updated, picture size and flicker filter need `luneo restart-wm`");
        }
        Screen::with(conf, state, None, |_, before| Setting {
            mode: look.mode().into(),
            shift: before.shift,
            render: Some(look.size).filter(|s| new && *s != [0, 0]),
            filter: Some(look.filter).filter(|f| new && *f != Flicker::Off),
        })
    }

    fn with(conf: PathBuf, state: &Path, name: Option<&str>, ours: impl FnOnce(&str, &Setting) -> Setting) -> Result<Screen, String> {
        let text = std::fs::read_to_string(&conf).map_err(|e| format!("{}: {e}", conf.display()))?;
        let (name, now) = find(&text, name)?;
        let note = state.join(format!("mode-{name}"));
        let known = std::fs::read(&note).ok().and_then(|b| serde_json::from_slice::<Setting>(&b).ok());
        let before = known.filter(|s| Mode::from_name(&s.mode).is_some()).unwrap_or(now);
        crate::library::write(&note, &serde_json::to_string(&before).map_err(|e| e.to_string())?)?;
        let ours = ours(&text, &before);
        let mode = ours.mode.clone();
        let screen = Screen { conf, note, name, before, ours };
        // From here on dropping it puts the mode back.
        write(&screen.conf, &screen.name, &screen.ours)?;
        let m = Mode::from_name(&mode).ok_or_else(|| format!("unknown mode {mode}"))?;
        let [_, _, w, h] = geometry(&text, &screen.name, &mode).unwrap_or_default().area_in(m.width(), m.height());
        let size = screen.ours.render.map_or(format!("{w}x{h}@"), |[w, h]| format!("{w}x{h}@"));
        let end = Instant::now() + Duration::from_secs(10);
        while !shows(&screen.output(), &size) {
            if Instant::now() > end {
                return Err(format!("The TV set {} isn't there or didn't switch to {mode}.", screen.name));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(500));
        Ok(screen)
    }

    pub fn output(&self) -> String {
        format!("NET-{}", self.name)
    }
}

fn write(conf: &Path, name: &str, s: &Setting) -> Result<(), String> {
    edit(conf, |text| with(text, name, s))
}

fn edit(conf: &Path, change: impl Fn(&str) -> Result<String, String>) -> Result<(), String> {
    let text = std::fs::read_to_string(conf).map_err(|e| format!("{}: {e}", conf.display()))?;
    let new = change(&text)?;
    if new == text {
        return Ok(());
    }
    // The file may be a link, and is read while we write.
    let real = conf.canonicalize().map_err(|e| e.to_string())?;
    let tmp = real.with_extension("toml.games");
    let rights = std::fs::metadata(&real).map_err(|e| e.to_string())?.permissions().mode() & 0o777;
    std::fs::write(&tmp, new)
        .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(rights)))
        .and_then(|()| std::fs::rename(&tmp, &real))
        .map_err(|e| format!("{}: {e}", real.display()))
}

fn beam_mut<'a>(doc: &'a mut DocumentMut, name: &str) -> Result<&'a mut toml_edit::Table, String> {
    let beams = doc.get_mut("beam").and_then(|b| b.as_array_of_tables_mut()).ok_or("no [[beam]]")?;
    beams.iter_mut().find(|b| b.get("name").and_then(|n| n.as_str()) == Some(name)).ok_or_else(|| "no such [[beam]]".into())
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Changed by somebody else meanwhile: that stays.
        let now = std::fs::read_to_string(&self.conf).ok().and_then(|t| find(&t, Some(&self.name)).ok());
        if now.is_some_and(|(_, s)| s.mode == self.ours.mode)
            && let Err(e) = write(&self.conf, &self.name, &self.before)
        {
            eprintln!("luneo-games: {e}");
            return;
        }
        let _ = std::fs::remove_file(&self.note);
    }
}

fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse().map_err(|e| format!("luneo.toml: {e}"))
}

/// Name and setting of a [[beam]] that is on.
pub fn find(text: &str, name: Option<&str>) -> Result<(String, Setting), String> {
    let shift = |b: &toml_edit::Table| {
        let a = b.get("shift")?.as_array()?;
        let n = |i| a.get(i).and_then(|v: &toml_edit::Value| v.as_integer()).and_then(|v| i16::try_from(v).ok());
        Some([n(0)?, n(1)?])
    };
    let render = |b: &toml_edit::Table| {
        let a = b.get("render")?.as_array()?;
        let n = |i| a.get(i).and_then(|v: &toml_edit::Value| v.as_integer()).and_then(|v| u16::try_from(v).ok());
        Some([n(0)?, n(1)?])
    };
    let filter = |b: &toml_edit::Table| [Flicker::Off, Flicker::Light, Flicker::Strong].into_iter().find(|f| b.get("game_filter").and_then(|v| v.as_str()) == Some(word(*f)));
    let setting = |b: &toml_edit::Table| Some(Setting { mode: b.get("mode")?.as_str()?.to_string(), shift: shift(b), render: render(b), filter: filter(b) });
    let doc = parse(text)?;
    if luneo_wmconf::beam_off(text) {
        return Err("Beam is switched off (Setup → Features): no TV set.".into());
    }
    let beams = doc.get("beam").and_then(|b| b.as_array_of_tables());
    beams
        .into_iter()
        .flatten()
        .filter(|b| b.get("enabled").and_then(|e| e.as_bool()).unwrap_or(true))
        .filter_map(|b| Some((b.get("name")?.as_str()?.to_string(), setting(b)?)))
        .find(|(n, _)| name.is_none_or(|want| want == n))
        .ok_or_else(|| "No TV set in luneo.toml ([[beam]]).".to_string())
}

fn word(f: Flicker) -> &'static str {
    match f {
        Flicker::Off => "off",
        Flicker::Light => "light",
        Flicker::Strong => "strong",
    }
}

/// Only these settings change; comments and the rest stay as they are.
fn with(text: &str, name: &str, s: &Setting) -> Result<String, String> {
    let mut doc = parse(text)?;
    let beam = beam_mut(&mut doc, name)?;
    let value = beam.get_mut("mode").and_then(|m| m.as_value_mut()).ok_or("[[beam]] without mode")?;
    let decor = value.decor().clone();
    *value = s.mode.as_str().into();
    *value.decor_mut() = decor;
    for (key, v) in [("render", s.render.map(|r| toml_edit::Value::from_iter(r.map(i64::from)))), ("game_filter", s.filter.map(|f| word(f).into()))] {
        match v {
            Some(v) => _ = beam.insert(key, toml_edit::Item::Value(v)),
            None => _ = beam.remove(key),
        }
    }
    match s.shift {
        Some([x, y]) => {
            let new = toml_edit::Value::from_iter([i64::from(x), i64::from(y)]);
            match beam.get_mut("shift").and_then(|v| v.as_value_mut()) {
                Some(v) => {
                    let decor = v.decor().clone();
                    *v = new;
                    *v.decor_mut() = decor;
                }
                None => {
                    beam.insert("shift", toml_edit::Item::Value(new));
                }
            }
        }
        None => {
            beam.remove("shift");
        }
    }
    Ok(doc.to_string())
}

fn state() -> Option<Value> {
    luneod("app.windows", Value::Null, Some(ANSWER)).inspect_err(|e| eprintln!("luneo-games: {e}")).ok()
}

pub fn shows(output: &str, size: &str) -> bool {
    let Some(state) = state() else { return false };
    state["monitors"].as_array().into_iter().flatten().any(|o| o["name"] == output && o["modes"][0].as_str().is_some_and(|m| m.starts_with(size)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "# mine\n[[beam]] # off\nname = \"old\"\naddress = \"y\"\nmode = \"576i50\"\nenabled = false\n\n[[beam]]\nname = \"tv\"\naddress = \"x\"\nmode   = \"240p60-256\"  # NES\n\n[look]\ngap = 3\n";

    fn set(mode: &str, shift: Option<[i16; 2]>) -> Setting {
        Setting { mode: mode.into(), shift, render: None, filter: None }
    }

    #[test]
    fn the_active_monitor_first() {
        let v = json!({ "monitors": [{ "name": "NET-tv", "modes": ["720x480@59.94"] }, { "name": "DP-2", "modes": ["3840x2560@60.00", "1920x1080@50.00"] }],
            "views": [{ "id": 1, "monitor": "NET-tv", "active": false }, { "id": 2, "monitor": "DP-2", "active": true }] });
        assert_eq!(outputs_in(&v), [("DP-2".into(), 60_000), ("NET-tv".into(), 59_940)]);
    }

    #[test]
    fn only_the_mode_changes() {
        assert_eq!(find(CONF, None).unwrap(), ("tv".into(), set("240p60-256", None)));
        assert!(find(CONF, Some("old")).is_err() && find("", None).is_err());
        let new = with(CONF, "tv", &set("288p50-320", None)).unwrap();
        assert_eq!(new, CONF.replace("240p60-256", "288p50-320"));
        assert_eq!(with(&new, "tv", &set("240p60-256", None)).unwrap(), CONF);
        let moved = with(CONF, "tv", &set("288p50-320", Some([8, -1]))).unwrap();
        assert_eq!(find(&moved, None).unwrap().1, set("288p50-320", Some([8, -1])));
        assert_eq!(luneo_wmconf::parse(&moved).unwrap().beams[1].shift, [8, -1]);
        assert_eq!(with(&moved, "tv", &set("240p60-256", None)).unwrap(), CONF);
        let look = Setting { render: Some([1280, 960]), filter: Some(Flicker::Light), ..set("480i60", None) };
        let steam = with(CONF, "tv", &look).unwrap();
        assert_eq!(find(&steam, None).unwrap().1, look);
        let b = &luneo_wmconf::parse(&steam).unwrap().beams[1];
        assert_eq!((b.render, b.game_filter), ([1280, 960], Flicker::Light));
        assert_eq!(with(&steam, "tv", &set("240p60-256", None)).unwrap(), CONF);
    }

    #[test]
    fn geometry_of_a_mode() {
        let g = BeamGeometry { area: [50, 12, 664, 448], bow: -1.5, ..Default::default() };
        let new = with_geometry(CONF, "tv", "480i60", Some(&g)).unwrap();
        assert_eq!((geometry(&new, "tv", "480i60"), geometry(&new, "tv", "576i50")), (Some(g), None), "{new}");
        assert_eq!(luneo_wmconf::parse(&new).unwrap().look, luneo_wmconf::parse(CONF).unwrap().look);
        assert!(with_geometry(&new, "tv", "480i60", Some(&BeamGeometry { bow: 99.0, ..g })).is_err());
        assert_eq!(with_geometry(&new, "tv", "480i60", None).unwrap(), CONF);
        // Its middle is 22 to the right: also for games of 60 Hz, not for those of 50.
        let m = |n| Mode::from_name(n).unwrap();
        assert_eq!((shift_of(&new, m("240p60-256")), shift_of(&new, m("288p50-256"))), (Some([22, -2]), None));
        // A board's own rate takes the nearest geometry.
        assert_eq!(shift_of(&new, m("384x256@55")).map(|s| s[0]), Some(22));
        // Less room in the signal there.
        assert_eq!(shift_of(&new, m("240p60")).map(|s| s[0]), Some(18));
    }

    #[test]
    fn put_back_unless_changed_meanwhile() {
        let dir = std::env::temp_dir().join(format!("luneo-games-screen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (conf, note) = (dir.join("luneo.toml"), dir.join("mode-tv"));
        let screen = || Screen { conf: conf.clone(), note: note.clone(), name: "tv".into(), before: set("240p60-256", None), ours: set("288p50-320", Some([3, 0])) };
        std::fs::write(&conf, CONF).unwrap();
        std::fs::write(&note, "240p60-256").unwrap();
        let s = screen();
        write(&conf, "tv", &s.ours).unwrap();
        drop(s);
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), CONF);
        assert!(!note.exists());
        let other = CONF.replace("240p60-256", "576i50");
        std::fs::write(&conf, &other).unwrap();
        drop(screen());
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), other);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
