//! Workspaces and monitors, two modes (`[desktop] workspace_mode`):
//!
//! - `monitor` (default, docs/workspaces-per-monitor.md): every monitor has its own workspaces.
//!   Hyprland numbers workspaces globally, so each monitor owns a block of ten ids (block 0 =
//!   1–10, block 1 = 11–20 …), shown as 1…0 everywhere. The block belongs to the physical monitor
//!   (description, kept in `$XDG_STATE_HOME/luneo/workspace-blocks.json`), the internal panel
//!   first. Super+N runs `hl.dsp.luneo_workspace` (the former assets/hypr/workspaces.lua), which adds the
//!   focused monitor's base from the runtime table `LUNEO_WS` luneod keeps up to date. Workspaces
//!   of an unplugged monitor are appended to the block of the one they landed on (after its own
//!   `monitor_workspaces`) and go back under their old numbers on replug; a workspace moved to
//!   another monitor by hand joins that monitor's block.
//! - `shared` (M12f, SPEC 2026-12-05): the ten workspaces 1–10 (10 is the 0 key) are split
//!   across the monitors. Each has an owner monitor: from `[[desktop.workspaces]]` when every
//!   connected monitor has an entry, else an even split left to right.
//!
//! In both modes luneod gives Hyprland a runtime workspace rule per owned id (so new ones open on
//! their owner) and, when monitors come or go or the config reloads, moves workspaces back to
//! their owners and puts every monitor on a workspace of its own.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::app::App;
use crate::config::WsAssign;
use crate::hypr::{Hypr, Workspace, lua_str};
use crate::wintypes::Monitor;

pub const COUNT: usize = 10;

/// Monitors that show workspaces: not mirrors, not luneo's test monitors; left to right.
pub fn monitors(app: &App) -> Vec<Monitor> {
    let Some(h) = &app.core.hypr else { return Vec::new() };
    let mut m: Vec<Monitor> = h
        .model
        .monitors
        .iter()
        .filter(|m| (m.mirror_of.is_empty() || m.mirror_of == "none") && !crate::capture::testmon::is_test(&m.name))
        .cloned()
        .collect();
    m.sort_by_key(|m| (m.x, m.y));
    m
}

/// Owner (index into `mons`) of each workspace 1–10, and whether it comes from the configuration.
pub fn owners(cfg: &[WsAssign], mons: &[(String, String)]) -> ([Option<usize>; COUNT], bool) {
    let mut own = [None; COUNT];
    let entry = |name: &str, desc: &str| cfg.iter().find(|a| crate::monitors::rule_matches(&a.monitor, name, desc));
    if !cfg.is_empty() && !mons.is_empty() && mons.iter().all(|(n, d)| entry(n, d).is_some()) {
        for (i, (n, d)) in mons.iter().enumerate() {
            for &ws in entry(n, d).map(|a| a.workspaces.as_slice()).unwrap_or_default() {
                if (1..=COUNT as i64).contains(&ws) && own[ws as usize - 1].is_none() {
                    own[ws as usize - 1] = Some(i);
                }
            }
        }
        return (own, true);
    }
    split(mons.len(), &mut own);
    (own, false)
}

/// Even split: 2 monitors 5/5, 3 monitors 4/3/3.
fn split(n: usize, own: &mut [Option<usize>; COUNT]) {
    if n == 0 {
        return;
    }
    let (base, extra) = (COUNT / n, COUNT % n);
    let mut ws = 0;
    for i in 0..n {
        for _ in 0..base + usize::from(i < extra) {
            if ws < COUNT {
                own[ws] = Some(i);
                ws += 1;
            }
        }
    }
}

fn pairs(mons: &[Monitor]) -> Vec<(String, String)> {
    mons.iter().map(|m| (m.name.clone(), m.description.clone())).collect()
}

/// Current owners by connector name.
pub fn current(app: &App) -> (Vec<Monitor>, [Option<usize>; COUNT], bool) {
    let mons = monitors(app);
    let (own, explicit) = owners(&app.core.config.desktop.workspaces, &pairs(&mons));
    (mons, own, explicit)
}

/// The workspace rule the user set for `ws` in `[hypr]` (merged with luneo's defaults), if any.
fn user_rule(app: &App, ws: usize) -> Table {
    let cfg = crate::hyprconf::merged(&app.core.config.hypr).unwrap_or_default();
    crate::hyprconf::list(cfg.get("workspace_rule").unwrap_or(&Value::Array(Vec::new())))
        .into_iter()
        .find(|r| match r.get("workspace") {
            Some(Value::String(s)) => s.trim() == ws.to_string(),
            Some(Value::Integer(i)) => *i == ws as i64,
            _ => false,
        })
        .unwrap_or_default()
}

/// Whether every monitor has its own workspaces (`workspace_mode = "monitor"`).
pub fn per_monitor(app: &App) -> bool {
    app.core.config.desktop.workspace_mode != "shared"
}

/// Ids per monitor block in per-monitor mode.
pub const STRIDE: i64 = 10;

fn block_of(id: i64) -> i64 {
    (id - 1).div_euclid(STRIDE)
}

/// The key of a workspace id: "3", "0" for the tenth (per monitor: its slot in the block).
pub fn key(app: &App, id: i64) -> String {
    if id < 1 {
        return id.to_string();
    }
    let n = if per_monitor(app) { (id - 1) % STRIDE + 1 } else { id };
    if n == 10 { "0".into() } else { n.to_string() }
}

/// The first workspace of `monitor` (connector) that doesn't exist yet: the next slot of its
/// block (per monitor, up to `monitor_workspaces`), else the next of the ids 1–10 it owns.
pub fn free_id(app: &App, monitor: &str) -> Option<i64> {
    let h = app.core.hypr.as_ref()?;
    let exists = |id: i64| h.model.workspaces.iter().any(|w| w.id == id);
    if per_monitor(app) {
        let n = i64::from(app.core.config.desktop.monitor_workspaces.clamp(1, 10));
        return (1..=n).map(|s| slot_id(app, monitor, s)).find(|&id| !exists(id));
    }
    let (mons, own, _) = current(app);
    let mi = mons.iter().position(|m| m.name == monitor)?;
    (0..COUNT).filter(|&i| own[i] == Some(mi)).map(|i| i as i64 + 1).find(|&id| !exists(id))
}

/// The workspace id of slot `slot` (1–10) on `monitor` (connector).
pub fn slot_id(app: &App, monitor: &str, slot: i64) -> i64 {
    if !per_monitor(app) {
        return slot;
    }
    bases(app).into_iter().find(|(n, _)| n == monitor).map_or(slot, |(_, b)| b + slot)
}

// ---------------------------------------------------------------------------------------------
// Per-monitor blocks

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
struct State {
    /// Monitor identity (description, else connector; " #2" for a twin) → block.
    blocks: BTreeMap<String, i64>,
    /// Workspace id → (its id before, identity of the monitor it came from): workspaces of an
    /// unplugged monitor appended to another monitor's block.
    merged: BTreeMap<i64, (i64, String)>,
    /// The Hyprland instance `merged` belongs to (windows don't outlive a session).
    instance: String,
    /// Connectors at the last reconcile: a connector not in it is a monitor that just arrived.
    #[serde(skip)]
    seen: Option<Vec<String>>,
    #[serde(skip)]
    loaded: bool,
    #[serde(skip)]
    written: String,
}

static STATE: Mutex<State> = Mutex::new(State {
    blocks: BTreeMap::new(),
    merged: BTreeMap::new(),
    instance: String::new(),
    seen: None,
    loaded: false,
    written: String::new(),
});

fn state_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    base.join("luneo/workspace-blocks.json")
}

fn state() -> std::sync::MutexGuard<'static, State> {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !st.loaded {
        let text = std::fs::read_to_string(state_path()).unwrap_or_default();
        let mut loaded: State = serde_json::from_str(&text).unwrap_or_default();
        loaded.loaded = true;
        loaded.written = text;
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
        if loaded.instance != sig {
            loaded.merged.clear();
            loaded.instance = sig;
        }
        *st = loaded;
    }
    st
}

fn save(st: &mut State) {
    let text = serde_json::to_string_pretty(&*st).unwrap_or_default();
    if text == st.written {
        return;
    }
    let path = state_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, &path)).is_ok() {
        st.written = text;
    }
}

/// Monitors with workspaces of their own in per-monitor mode: the internal panel first (it keeps
/// block 0, 1–10), then by Hyprland's id.
fn connected(app: &App) -> Vec<Monitor> {
    let mut m = monitors(app);
    m.sort_by_key(|m| (!crate::system::is_internal(&m.name), m.id));
    m
}

/// Identity per monitor (same order): its description, else the connector; twins that report
/// the same are told apart by connector order.
fn identities(mons: &[Monitor]) -> Vec<String> {
    let base = |m: &Monitor| if m.description.trim().is_empty() { m.name.clone() } else { m.description.trim().to_string() };
    let mut order: Vec<usize> = (0..mons.len()).collect();
    order.sort_by(|a, b| mons[*a].name.cmp(&mons[*b].name));
    let mut out = vec![String::new(); mons.len()];
    let mut taken: Vec<String> = Vec::new();
    for i in order {
        let mut id = base(&mons[i]);
        let mut n = 1;
        while taken.contains(&id) {
            n += 1;
            id = format!("{} #{n}", base(&mons[i]));
        }
        taken.push(id.clone());
        out[i] = id;
    }
    out
}

/// One connected monitor in per-monitor mode.
#[derive(Clone, Debug)]
struct Owned {
    name: String,
    identity: String,
    block: i64,
}

/// The block of every connected monitor; a monitor seen for the first time gets the lowest free.
fn assign(st: &mut State, mons: &[Monitor]) -> Vec<Owned> {
    let ids = identities(mons);
    let mut out = Vec::new();
    for (m, identity) in mons.iter().zip(ids) {
        let block = match st.blocks.get(&identity) {
            Some(b) => *b,
            None => {
                let mut b = 0;
                while st.blocks.values().any(|x| *x == b) {
                    b += 1;
                }
                st.blocks.insert(identity.clone(), b);
                b
            }
        };
        out.push(Owned { name: m.name.clone(), identity, block });
    }
    out
}

/// Connector → first workspace id − 1 of each connected monitor (per-monitor mode; empty in
/// shared mode).
pub fn bases(app: &App) -> Vec<(String, i64)> {
    if !per_monitor(app) {
        return Vec::new();
    }
    let mons = connected(app);
    let st = state();
    identities(&mons).into_iter().zip(&mons).filter_map(|(i, m)| st.blocks.get(&i).map(|b| (m.name.clone(), b * STRIDE))).collect()
}

// ---------------------------------------------------------------------------------------------
// Applying

/// Runtime rules (workspace → owner monitor) and the bind table `LUNEO_WS`: only sent when they
/// change; a reload drops them.
fn send_rules(app: &mut App, rules: &[(i64, String)], table: &str) {
    let mut lua = format!("LUNEO_WS = {table}\n");
    for (id, mon) in rules {
        let mut r = user_rule(app, *id as usize);
        r.insert("workspace".into(), Value::String(id.to_string()));
        r.insert("monitor".into(), Value::String(mon.clone()));
        lua.push_str(&format!("hl.workspace_rule({})\n", crate::hyprconf::lua_inline(&r)));
    }
    if app.core.wsmap_rules.as_deref() == Some(lua.as_str()) {
        return;
    }
    let Some(h) = &app.core.hypr else { return };
    match h.request(&format!("eval {lua}")) {
        Ok(r) if r.trim() == "ok" => app.core.wsmap_rules = Some(lua),
        Ok(r) | Err(r) => eprintln!("luneod: workspace rules: {}", r.trim()),
    }
}

fn move_ws(h: &Hypr, id: i64, monitor: &str) {
    let lua = format!("hl.dsp.workspace.move({{ workspace = \"{id}\", monitor = {} }})", lua_str(monitor));
    if let Err(e) = h.dispatch(&lua) {
        eprintln!("luneod: move workspace {id} to {monitor}: {e}");
    }
}

fn change_id(h: &Hypr, from: i64, to: i64) {
    if let Err(e) = h.dispatch(&format!("hl.dsp.workspace.change_id({{ workspace = \"{from}\", id = {to} }})")) {
        eprintln!("luneod: workspace {from} → {to}: {e}");
    }
}

/// Regular workspaces (no special ones), fresh from Hyprland.
fn workspaces(h: &Hypr) -> Vec<Workspace> {
    h.query::<Vec<Workspace>>("workspaces").map(|w| w.into_iter().filter(|w| w.id > 0).collect()).unwrap_or_default()
}

/// After monitors changed, the config reloaded or luneod started.
pub fn reconcile(app: &mut App, reloaded: bool) {
    if reloaded {
        app.core.wsmap_rules = None;
    }
    if per_monitor(app) { reconcile_monitor(app) } else { reconcile_shared(app) }
}

/// A workspace moved to another monitor (Hyprland event).
pub fn moved(app: &mut App) {
    if per_monitor(app) {
        reconcile_monitor(app);
    }
}

fn reconcile_shared(app: &mut App) {
    let (mons, own, _) = current(app);
    if mons.is_empty() {
        return;
    }
    let rules: Vec<(i64, String)> = own.iter().enumerate().filter_map(|(i, o)| o.map(|o| (i as i64 + 1, mons[o].name.clone()))).collect();
    send_rules(app, &rules, "{ mode = \"shared\", base = {} }");
    let Some(h) = &app.core.hypr else { return };
    let mut moved = false;
    // Workspaces from per-monitor mode (ids past 10) with windows take a free number of the
    // monitor they are on, the same key where it is free.
    let mut wss = workspaces(h);
    for w in wss.clone() {
        if w.id <= COUNT as i64 || w.windows == 0 {
            continue;
        }
        let Some(mi) = mons.iter().position(|m| m.name == w.monitor) else { continue };
        let mine: Vec<i64> = (0..COUNT).filter(|i| own[*i] == Some(mi)).map(|i| i as i64 + 1).collect();
        let want = (w.id - 1) % STRIDE + 1;
        let free = |id: &i64| !wss.iter().any(|x| x.id == *id);
        let to = mine.iter().copied().filter(free).find(|id| *id == want).or_else(|| mine.iter().copied().find(free));
        if let Some(to) = to {
            change_id(h, w.id, to);
            moved = true;
            wss = workspaces(h);
        }
    }
    for w in &wss {
        if !(1..=COUNT as i64).contains(&w.id) {
            continue;
        }
        let Some(o) = own[w.id as usize - 1] else { continue };
        if w.monitor != mons[o].name {
            move_ws(h, w.id, &mons[o].name);
            moved = true;
        }
    }
    // Hyprland fills a monitor that lost its visible workspace with any one: settle once the
    // moves have landed.
    let delay = if moved { Duration::from_millis(120) } else { Duration::ZERO };
    let _ = app.handle().insert_source(Timer::from_duration(delay), move |_, _, app: &mut App| {
        settle_shared(app);
        if moved {
            crate::hypr::requery_later(app);
        }
        TimeoutAction::Drop
    });
}

fn reconcile_monitor(app: &mut App) {
    let mons = connected(app);
    if mons.is_empty() {
        return;
    }
    let slots = (app.core.config.desktop.monitor_workspaces as i64).clamp(1, COUNT as i64);
    let mut st = state().clone();
    let owned = assign(&mut st, &mons);
    let names: Vec<String> = owned.iter().map(|o| o.name.clone()).collect();
    let added: Vec<String> = st.seen.as_ref().map(|prev| names.iter().filter(|n| !prev.contains(n)).cloned().collect()).unwrap_or_default();
    st.seen = Some(names);
    let base: Vec<String> = owned.iter().map(|o| format!("[{}] = {}", lua_str(&o.name), o.block * STRIDE)).collect();
    let rules: Vec<(i64, String)> =
        owned.iter().flat_map(|o| (1..=STRIDE).map(move |s| (o.block * STRIDE + s, o.name.clone()))).collect();
    send_rules(app, &rules, &format!("{{ mode = \"monitor\", base = {{ {} }} }}", base.join(", ")));
    let Some(h) = &app.core.hypr else { return };
    let home = |id: i64| owned.iter().find(|o| o.block == block_of(id));
    let mut wss = workspaces(h);
    let exists = |wss: &[Workspace], id: i64| wss.iter().any(|w| w.id == id);
    let mut changed = false;
    // Entries of workspaces that are gone.
    st.merged.retain(|id, _| exists(&wss, *id));

    // Workspaces appended elsewhere while their monitor was unplugged go back to it, under their
    // old numbers when those are free.
    for (id, (orig, identity)) in st.merged.clone() {
        let Some(o) = owned.iter().find(|o| o.identity == identity) else { continue };
        st.merged.remove(&id);
        let Some(w) = wss.iter().find(|w| w.id == id).cloned() else { continue };
        if w.monitor != o.name {
            move_ws(h, id, &o.name);
        }
        // Its old number may be the empty one Hyprland parked the returning monitor on: that one
        // makes room (it goes away once the monitor shows another).
        let parked = wss.iter().find(|w| w.id == orig).is_some_and(|w| w.windows == 0);
        let spare = (1..=STRIDE).rev().map(|s| o.block * STRIDE + s).find(|c| !exists(&wss, *c));
        if parked && block_of(orig) == o.block && let Some(spare) = spare {
            change_id(h, orig, spare);
            change_id(h, id, orig);
        } else if block_of(orig) == o.block && !exists(&wss, orig) {
            change_id(h, id, orig);
        } else if block_of(id) != o.block {
            adopt(h, &wss, id, o.block);
        }
        changed = true;
        wss = workspaces(h);
    }

    // A workspace on another monitor than its owner: when a monitor just arrived it goes home
    // (the monitor returns to what an unplug left elsewhere); otherwise it got there another way
    // (moved by hand, a session from shared mode, a rule naming a number) and joins the block of
    // the monitor it is on, so its windows don't jump screens. Empty ones are only numbers
    // Hyprland parked a monitor on.
    for w in wss.clone() {
        if w.windows == 0 {
            continue;
        }
        let Some(o) = home(w.id) else { continue };
        if o.name == w.monitor {
            continue;
        }
        let here = owned.iter().find(|x| x.name == w.monitor).map(|x| x.block);
        let adopted = added.is_empty() && here.is_some_and(|b| adopt(h, &wss, w.id, b));
        if !adopted {
            move_ws(h, w.id, &o.name);
        }
        changed = true;
        wss = workspaces(h);
    }

    // Workspaces of an unplugged monitor join the block of the monitor they wait on, after its
    // own, and remember where they came from. Without room they stay guests.
    let mut guests: Vec<Workspace> =
        wss.iter().filter(|w| w.windows > 0 && home(w.id).is_none() && owned.iter().any(|o| o.name == w.monitor)).cloned().collect();
    guests.sort_by_key(|w| w.id);
    for w in guests {
        let Some(o) = owned.iter().find(|o| o.name == w.monitor) else { continue };
        let Some(to) = append_slot(&wss, o.block, slots) else { continue };
        let origin = st.merged.remove(&w.id).or_else(|| {
            st.blocks.iter().find(|(_, b)| **b == block_of(w.id)).map(|(i, _)| (w.id, i.clone()))
        });
        if let Some(origin) = origin {
            st.merged.insert(to, origin);
        }
        change_id(h, w.id, to);
        changed = true;
        wss = workspaces(h);
    }

    {
        let mut g = state();
        *g = st;
        save(&mut g);
    }
    let delay = if changed { Duration::from_millis(120) } else { Duration::ZERO };
    let _ = app.handle().insert_source(Timer::from_duration(delay), move |_, _, app: &mut App| {
        settle_monitor(app, &owned, &added);
        if changed {
            crate::hypr::requery_later(app);
        }
        TimeoutAction::Drop
    });
}

/// Renumbers workspace `id` into `block`: the same slot when it is free, else the first free one.
/// False when all ten are taken.
fn adopt(h: &Hypr, wss: &[Workspace], id: i64, block: i64) -> bool {
    let want = block * STRIDE + (id - 1) % STRIDE + 1;
    let to = std::iter::once(want).chain((1..=STRIDE).map(|s| block * STRIDE + s)).find(|c| !wss.iter().any(|w| w.id == *c));
    let Some(to) = to else { return false };
    change_id(h, id, to);
    true
}

/// Where an unplugged monitor's workspace goes in `block`: after the monitor's own slots and
/// whatever is already appended, else any free id in the block.
fn append_slot(wss: &[Workspace], block: i64, slots: i64) -> Option<i64> {
    let first = block * STRIDE + 1;
    let last = block * STRIDE + STRIDE;
    let highest = wss.iter().map(|w| w.id).filter(|id| (first..=last).contains(id)).max().unwrap_or(0).max(block * STRIDE + slots);
    if highest < last {
        return Some(highest + 1);
    }
    (first..=last).find(|id| !wss.iter().any(|w| w.id == *id))
}

#[derive(serde::Deserialize)]
struct Active {
    #[serde(default)]
    address: String,
}

/// Focus commands that put `monitor` on workspace `id` (moved over when it sits elsewhere).
fn show(lua: &mut Vec<String>, wss: &[Workspace], monitor: &str, id: i64) {
    if wss.iter().any(|w| w.id == id && w.monitor != monitor) {
        lua.push(format!("hl.dsp.workspace.move({{ workspace = \"{id}\", monitor = {} }})", lua_str(monitor)));
    }
    lua.push(format!("hl.dsp.focus({{ monitor = {} }})", lua_str(monitor)));
    lua.push(format!("hl.dsp.focus({{ workspace = \"{id}\" }})"));
}

/// Runs the focus commands, then gives focus back to the window (or monitor) that had it.
fn run_focus(h: &Hypr, mut lua: Vec<String>, win: Option<String>, mon: Option<String>) {
    if lua.is_empty() {
        return;
    }
    match (&win, &mon) {
        (Some(w), _) => lua.push(format!("hl.dsp.focus({{ window = \"address:{w}\" }})")),
        (None, Some(m)) => lua.push(format!("hl.dsp.focus({{ monitor = {} }})", lua_str(m))),
        _ => {}
    }
    for l in lua {
        if let Err(e) = h.dispatch(&l) {
            eprintln!("luneod: settle workspaces: {e}");
        }
    }
}

/// Per-monitor mode: every monitor that shows a workspace of another connected monitor's block
/// (or an empty one of an unplugged monitor, or the parked number of a monitor that just
/// arrived) switches to the lowest of its own on it, else its first.
fn settle_monitor(app: &mut App, owned: &[Owned], added: &[String]) {
    let Some(h) = &app.core.hypr else { return };
    let (Ok(mons_now), Ok(wss)) = (h.query::<Vec<Monitor>>("monitors"), h.query::<Vec<Workspace>>("workspaces")) else { return };
    let focused_mon = mons_now.iter().find(|m| m.focused).map(|m| m.name.clone());
    let focused_win = h.query::<Active>("activewindow").ok().map(|a| a.address).filter(|a| !a.is_empty());
    let mut lua = Vec::new();
    for m in &mons_now {
        let Some(o) = owned.iter().find(|o| o.name == m.name) else { continue };
        let a = m.active_workspace.id;
        if a < 1 {
            continue;
        }
        let own = block_of(a) == o.block;
        let windows = wss.iter().find(|w| w.id == a).map_or(0, |w| w.windows);
        let orphan = !owned.iter().any(|x| x.block == block_of(a));
        let mine = |w: &&Workspace| w.id > 0 && block_of(w.id) == o.block && w.monitor == m.name;
        // A monitor that just arrived on an empty number shows its own workspace with windows
        // (those of an earlier plug came back).
        let back = added.contains(&m.name) && windows == 0;
        if back && let Some(id) = wss.iter().filter(mine).filter(|w| w.windows > 0).map(|w| w.id).min() {
            show(&mut lua, &wss, &m.name, id);
            continue;
        }
        if own || (orphan && windows > 0 && !added.contains(&m.name)) {
            continue;
        }
        let lowest = wss.iter().filter(mine).map(|w| w.id).min();
        show(&mut lua, &wss, &m.name, lowest.unwrap_or(o.block * STRIDE + 1));
    }
    run_focus(h, lua, focused_win, focused_mon);
}

/// Shared mode: puts every monitor that shows a workspace of another connected monitor, or a
/// number outside 1–10, on one of its own; then gives focus back.
fn settle_shared(app: &mut App) {
    let Some(h) = &app.core.hypr else { return };
    let (Ok(mons_now), Ok(wss)) = (h.query::<Vec<Monitor>>("monitors"), h.query::<Vec<Workspace>>("workspaces")) else {
        return;
    };
    let focused_mon = mons_now.iter().find(|m| m.focused).map(|m| m.name.clone());
    let focused_win = h.query::<Active>("activewindow").ok().map(|a| a.address).filter(|a| !a.is_empty());
    let (mons, own, _) = current(app);
    let mut lua = Vec::new();
    for m in mons_now.iter() {
        let Some(i) = mons.iter().position(|x| x.name == m.name) else { continue };
        let a = m.active_workspace.id;
        if a < 1 {
            continue;
        }
        let mine = (1..=COUNT as i64).contains(&a) && own[a as usize - 1] == Some(i);
        // A guest (its owner unplugged) with windows stays in view.
        let foreign = if (1..=COUNT as i64).contains(&a) { own[a as usize - 1].is_some() } else { true };
        let windows = wss.iter().find(|w| w.id == a).map_or(0, |w| w.windows);
        if mine || (!foreign && windows > 0) || (a > COUNT as i64 && windows > 0) {
            continue;
        }
        // Lowest own workspace already on it, else its first.
        let own_ids: Vec<i64> = (0..COUNT).filter(|w| own[*w] == Some(i)).map(|w| w as i64 + 1).collect();
        let Some(&first) = own_ids.first() else { continue };
        let target = own_ids.iter().copied().find(|id| wss.iter().any(|w| w.id == *id && w.monitor == m.name)).unwrap_or(first);
        lua.push(format!("hl.dsp.focus({{ monitor = {} }})", lua_str(&m.name)));
        lua.push(format!("hl.dsp.focus({{ workspace = \"{target}\" }})"));
    }
    run_focus(h, lua, focused_win, focused_mon);
}

/// Text for a monitor's workspaces: "1–5", "6–9 · 0", "1 3 5".
pub fn label(ids: &[i64]) -> String {
    let key = |i: i64| if i == 10 { "0".to_string() } else { i.to_string() };
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < ids.len() {
        let mut j = i;
        while j + 1 < ids.len() && ids[j + 1] == ids[j] + 1 && ids[j + 1] != 10 {
            j += 1;
        }
        out.push(if j > i + 1 { format!("{}–{}", key(ids[i]), key(ids[j])) } else if j == i + 1 { format!("{} {}", key(ids[i]), key(ids[j])) } else { key(ids[i]) });
        i = j + 1;
    }
    out.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(n: &str, d: &str) -> (String, String) {
        (n.into(), d.into())
    }

    #[test]
    fn even_split() {
        let (o, ex) = owners(&[], &[m("eDP-1", "a"), m("DP-2", "b")]);
        assert!(!ex);
        assert_eq!(o, [Some(0), Some(0), Some(0), Some(0), Some(0), Some(1), Some(1), Some(1), Some(1), Some(1)]);
        let (o, _) = owners(&[], &[m("A", ""), m("B", ""), m("C", "")]);
        assert_eq!(o.iter().filter(|x| **x == Some(0)).count(), 4);
        assert_eq!(o.iter().filter(|x| **x == Some(2)).count(), 3);
        let (o, _) = owners(&[], &[m("A", "")]);
        assert!(o.iter().all(|x| *x == Some(0)));
    }

    #[test]
    fn configured() {
        let cfg = vec![
            WsAssign { monitor: "eDP-1".into(), workspaces: vec![1, 2, 3, 4, 5] },
            WsAssign { monitor: "desc:Iiyama North America PL3481WQ".into(), workspaces: vec![6, 7, 8, 9, 10] },
        ];
        let both = [m("eDP-1", "BOE 0x0BCA"), m("DP-2", "Iiyama North America PL3481WQ 1234")];
        let (o, ex) = owners(&cfg, &both);
        assert!(ex);
        assert_eq!(o[0], Some(0));
        assert_eq!(o[9], Some(1));
        // External unplugged: its workspaces have no owner and stay where they are.
        let (o, ex) = owners(&cfg, &both[..1]);
        assert!(ex);
        assert_eq!(o[4], Some(0));
        assert_eq!(o[5], None);
        // An unknown third monitor: even split over all three.
        let (o, ex) = owners(&cfg, &[both[0].clone(), both[1].clone(), m("HDMI-A-1", "x")]);
        assert!(!ex);
        assert_eq!(o[9], Some(2));
    }

    fn ws(id: i64, mon: &str, windows: i64) -> Workspace {
        Workspace { id, name: id.to_string(), monitor: mon.into(), windows }
    }

    fn mon(id: i64, name: &str, desc: &str) -> Monitor {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": name, "description": desc, "width": 100, "height": 100, "scale": 1.0,
            "activeWorkspace": { "id": 1, "name": "1" }, "focused": false
        }))
        .unwrap()
    }

    #[test]
    fn blocks() {
        assert_eq!(block_of(1), 0);
        assert_eq!(block_of(10), 0);
        assert_eq!(block_of(11), 1);
        // Internal first, the rest by first sight; twins apart, blocks kept across plugs.
        let mut st = State::default();
        let a = assign(&mut st, &[mon(0, "eDP-1", "Lenovo"), mon(1, "DP-2", "iiyama 1"), mon(2, "DP-3", "iiyama 1")]);
        assert_eq!(a.iter().map(|o| o.block).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(a[2].identity, "iiyama 1 #2");
        let a = assign(&mut st, &[mon(0, "eDP-1", "Lenovo"), mon(5, "DP-4", "Dell")]);
        assert_eq!(a[1].block, 3);
        let a = assign(&mut st, &[mon(7, "DP-1", "iiyama 1")]);
        assert_eq!(a[0].block, 1);
    }

    #[test]
    fn appending() {
        // Own 1–5 in use partly: appended after the own slots.
        let w = [ws(1, "eDP-1", 2), ws(2, "eDP-1", 1)];
        assert_eq!(append_slot(&w, 0, 5), Some(6));
        let w = [ws(1, "eDP-1", 2), ws(6, "eDP-1", 1)];
        assert_eq!(append_slot(&w, 0, 5), Some(7));
        // All ten own: the first free id in the block, else none.
        let w = [ws(11, "DP-2", 1), ws(20, "DP-2", 1)];
        assert_eq!(append_slot(&w, 1, 10), Some(12));
        let full: Vec<Workspace> = (1..=10).map(|i| ws(i, "eDP-1", 1)).collect();
        assert_eq!(append_slot(&full, 0, 5), None);
    }

    #[test]
    fn labels() {
        assert_eq!(label(&[1, 2, 3, 4, 5]), "1–5");
        assert_eq!(label(&[6, 7, 8, 9, 10]), "6–9 · 0");
        assert_eq!(label(&[1, 3, 4]), "1 · 3 4");
    }
}
