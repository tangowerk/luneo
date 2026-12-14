//! Minimize (M10): a window goes to the hidden special workspace [`WS`]; the panel's side column
//! lists it with a snapshot taken right after, and restoring moves it to the current workspace.
//! Hyprland is the source of truth: after a luneod restart the windows are found by workspace
//! name (no snapshot then, icon only).
//!
//! On luneo-wm (luneo_wm_v1 v7) luneo-wm hides the window itself (set_minimized; an app's own
//! minimize button too) and reports it in window_flags; the snapshot is taken just before, as a
//! minimized window isn't drawn. Restoring brings it back to its island (focus_window). When
//! luneod goes away luneo-wm restores every minimized window, so none is ever lost.

use std::collections::HashMap;

use serde_json::{Value as Json, json};

use crate::app::App;
use crate::capture::wl::{self, Source};
use crate::hypr;

/// Hidden special workspace of minimized windows.
pub const WS: &str = "special:luneo-min";
/// Snapshot width kept (physical px; tiles are 112 logical px wide, ≤ 2x scale).
const SNAP_W: u32 = 240;

/// A minimized window as the side column shows it.
#[derive(Clone, Debug)]
pub struct Min {
    pub address: String,
    pub class: String,
    pub title: String,
    /// Workspace it came from (empty: unknown, e.g. after a restart).
    pub from: String,
    /// Raw image key of the snapshot.
    pub snap: Option<u64>,
}

#[derive(Default)]
pub struct State {
    /// Newest first.
    pub list: Vec<Min>,
    /// Per address: (workspace it came from, snapshot key, minimize order).
    known: HashMap<String, (String, Option<u64>, u64)>,
    seq: u64,
    /// luneo-wm: windows luneod is minimizing that aren't reported minimized yet (their `known`
    /// entry stays meanwhile), with the flag that says the request went out (or was called off).
    pending: HashMap<String, std::rc::Rc<std::cell::Cell<bool>>>,
}

impl State {
    /// Raw image keys in use (kept by the image garbage collection).
    pub fn snap_keys(&self) -> impl Iterator<Item = u64> + '_ {
        self.known.values().filter_map(|k| k.1)
    }
}

fn hex_addr(address: &str) -> Result<String, String> {
    let hex = address.strip_prefix("0x").unwrap_or(address);
    if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("invalid window address {address:?}"));
    }
    Ok(format!("0x{hex}"))
}

fn ws_label(c: &crate::wintypes::Client) -> String {
    if c.workspace.id > 0 { c.workspace.id.to_string() } else { c.workspace.name.clone() }
}

/// Cuts a window image to the tile's 16:10 from the top left (where terminals and browsers
/// keep what identifies them); a centred crop of a wide window shows only empty middle.
fn crop_tile(s: wl::Shot) -> wl::Shot {
    let (w, h) = (s.w as u64, s.h as u64);
    let (cw, ch) = if w * 10 > h * 16 { ((h * 16 / 10).max(1), h) } else { (w, (w * 10 / 16).max(1)) };
    if (cw, ch) == (w, h) {
        return s;
    }
    let mut px = Vec::with_capacity((cw * ch * 4) as usize);
    for y in 0..ch as usize {
        let start = y * w as usize * 4;
        px.extend_from_slice(&s.px[start..start + cw as usize * 4]);
    }
    wl::Shot { w: cw as u32, h: ch as u32, px }
}

/// Re-reads the minimized windows from Hyprland or luneo-wm. Returns whether the list changed.
pub fn refresh(app: &mut App) -> bool {
    if crate::wmc::on(app) {
        return refresh_wm(app);
    }
    let Some(h) = app.core.hypr.as_ref().filter(|h| h.connected) else { return false };
    let Ok(clients) = h.clients() else { return false };
    let st = &mut app.ui.min;
    let mut list: Vec<(u64, Min)> = clients
        .into_iter()
        .filter(|c| c.workspace.name == WS)
        .map(|c| {
            let (from, snap, order) = st.known.get(&c.address).cloned().unwrap_or_default();
            (order, Min { address: c.address, class: c.class, title: c.title, from, snap })
        })
        .collect();
    list.sort_by(|a, b| b.0.cmp(&a.0));
    let list: Vec<Min> = list.into_iter().map(|(_, m)| m).collect();
    // Forget windows that are gone or back (their snapshot with them).
    let alive: Vec<&str> = list.iter().map(|m| m.address.as_str()).collect();
    st.known.retain(|a, _| alive.contains(&a.as_str()));
    set_list(st, list)
}

fn set_list(st: &mut State, list: Vec<Min>) -> bool {
    let changed = list.len() != st.list.len()
        || list.iter().zip(&st.list).any(|(a, b)| a.address != b.address || a.title != b.title || a.snap != b.snap);
    st.list = list;
    changed
}

/// Where a luneo-wm window lives, as the side column says it: its island's name, or its number
/// when the island has none yet; "floating" for a window above the islands.
fn wm_from(st: &crate::wmc::State, island: u32) -> String {
    match st.islands.iter().find(|i| i.id == island) {
        Some(i) if !i.name.starts_with('#') => i.name.clone(),
        Some(i) => i.index.to_string(),
        None => "floating".into(),
    }
}

/// [`refresh`] on luneo-wm: the windows its window_flags call minimized, newest first (one
/// minimized by its app or before luneod started is new at its first sighting).
fn refresh_wm(app: &mut App) -> bool {
    wm_list(&mut app.ui.min, &app.core.wm)
}

fn wm_list(st: &mut State, wm: &crate::wmc::State) -> bool {
    let found: Vec<(String, String, String, String)> = wm
        .windows
        .iter()
        .filter(|w| w.minimized)
        .map(|w| (crate::isleworld::addr(w.id), w.app_id.clone(), w.title.clone(), wm_from(wm, w.island)))
        .collect();
    let exists: Vec<String> = wm.windows.iter().map(|w| crate::isleworld::addr(w.id)).collect();
    let mut list: Vec<(u64, Min)> = Vec::new();
    for (address, class, title, from) in found {
        st.pending.remove(&address);
        if !st.known.contains_key(&address) {
            st.seq += 1;
            st.known.insert(address.clone(), (from, None, st.seq));
        }
        let (from, snap, order) = st.known[&address].clone();
        list.push((order, Min { address, class, title, from, snap }));
    }
    list.sort_by(|a, b| b.0.cmp(&a.0));
    let list: Vec<Min> = list.into_iter().map(|(_, m)| m).collect();
    st.pending.retain(|a, _| exists.contains(a));
    let keep: Vec<&str> = list.iter().map(|m| m.address.as_str()).chain(st.pending.keys().map(String::as_str)).collect();
    st.known.retain(|a, _| keep.contains(&a.as_str()));
    set_list(st, list)
}

/// How long a minimize on luneo-wm waits for its snapshot at most.
const SNAP_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// A luneo-wm window id from an address (`0x<id>`), or the focused window.
fn wm_window(app: &App, address: Option<&str>) -> Result<u32, String> {
    let st = &app.core.wm;
    let id = match address {
        Some(a) => u32::from_str_radix(hex_addr(a)?.trim_start_matches("0x"), 16).map_err(|_| format!("invalid window address {a:?}"))?,
        None => Some(st.focus.0).filter(|f| *f != 0).ok_or("no active window")?,
    };
    if !st.windows.iter().any(|w| w.id == id) {
        return Err(format!("no window 0x{id:x}"));
    }
    Ok(id)
}

/// [`minimize`] on luneo-wm.
fn minimize_wm(app: &mut App, address: Option<&str>, dry: bool) -> Result<(String, String, String), String> {
    let Some(wm) = app.core.wm.wm.clone().filter(|w| wayland_client::Proxy::version(w) >= 7) else {
        return Err("this luneo-wm can't minimize windows (needs luneo_wm_v1 v7)".into());
    };
    let id = wm_window(app, address)?;
    let st = &app.core.wm;
    let w = st.windows.iter().find(|w| w.id == id).ok_or("window gone")?;
    let (class, title, from) = (w.app_id.clone(), w.title.clone(), wm_from(st, w.island));
    if w.minimized {
        return Err(format!("{class} \"{title}\" is already minimized"));
    }
    if dry {
        return Ok((class, title, from));
    }
    let addr = crate::isleworld::addr(id);
    let st = &mut app.ui.min;
    st.seq += 1;
    st.known.insert(addr.clone(), (from.clone(), None, st.seq));
    // The snapshot first (a minimized window isn't drawn); the window goes when it is there,
    // or after SNAP_WAIT without it (a restore meanwhile calls it off).
    let gone = std::rc::Rc::new(std::cell::Cell::new(false));
    st.pending.insert(addr.clone(), gone.clone());
    let hide = {
        let (gone, wm) = (gone.clone(), wm.clone());
        move |app: &mut App| {
            if !gone.replace(true) {
                wm.set_minimized(id, 1);
                app.flush_wayland();
            }
        }
    };
    let hide2 = hide.clone();
    let _ = app.handle().insert_source(calloop::timer::Timer::from_duration(SNAP_WAIT), move |_, _, app: &mut App| {
        hide2(app);
        calloop::timer::TimeoutAction::Drop
    });
    let a2 = addr.clone();
    wl::grab(
        app,
        Source::Window(addr),
        false,
        Box::new(move |app: &mut App, r| {
            if let Ok(shot) = r {
                let key = snapshot(app, shot);
                if let Some(k) = app.ui.min.known.get_mut(&a2) {
                    k.1 = Some(key);
                }
            }
            hide(app);
            if refresh(app) {
                crate::ui::minimized_changed(app);
            }
        }),
    );
    Ok((class, title, from))
}

/// A window image as the side column's tile: cut to 16:10, at most SNAP_W wide.
fn snapshot(app: &mut App, shot: wl::Shot) -> u64 {
    let shot = crop_tile(shot);
    let h = ((shot.h as u64 * SNAP_W as u64) / shot.w.max(1) as u64).max(1) as u32;
    let small = if shot.w > SNAP_W { crate::capture::agent::resample(&shot, SNAP_W, h) } else { shot };
    app.images.raw(crate::images::Raw { w: small.w, h: small.h, px: small.px })
}

/// [`restore`] on luneo-wm: the window takes its place on its island again and the focus (an
/// agent's restore keeps the camera where it is when an output shows the window).
fn restore_wm(app: &mut App, address: Option<&str>, dry: bool) -> Result<(String, String, String, String), String> {
    refresh(app);
    // Minimized a moment ago, not reported yet: still waiting for its snapshot, it simply stays;
    // asked already, it comes back like a minimized one.
    if let Some(a) = address
        && let Ok(addr) = hex_addr(a)
        && let Some(gone) = app.ui.min.pending.get(&addr).cloned()
    {
        let id = wm_window(app, Some(&addr))?;
        let w = app.core.wm.windows.iter().find(|w| w.id == id).ok_or("window gone")?;
        let r = (addr.clone(), w.app_id.clone(), w.title.clone(), wm_from(&app.core.wm, w.island));
        if !dry {
            if gone.replace(true) {
                crate::wmc::focus_window_for(app, id);
                app.flush_wayland();
            }
            app.ui.min.pending.remove(&addr);
            app.ui.min.known.remove(&addr);
        }
        return Ok(r);
    }
    let m = match address {
        Some(a) => {
            let addr = hex_addr(a)?;
            app.ui.min.list.iter().find(|m| m.address == addr).cloned().ok_or_else(|| format!("window {addr} is not minimized"))?
        }
        None => app.ui.min.list.first().cloned().ok_or("no minimized window")?,
    };
    if !dry {
        let id = wm_window(app, Some(&m.address))?;
        crate::wmc::focus_window_for(app, id);
        app.flush_wayland();
    }
    Ok((m.address, m.class, m.title, m.from))
}

/// Minimizes a window (default: the active one). Returns (class, title, from workspace).
pub fn minimize(app: &mut App, address: Option<&str>, dry: bool) -> Result<(String, String, String), String> {
    if crate::wmc::on(app) {
        return minimize_wm(app, address, dry);
    }
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let addr = match address {
        Some(a) => hex_addr(a)?,
        None => h.model.active_window.as_ref().map(|w| w.address.clone()).ok_or("no active window")?,
    };
    let c = h.clients()?.into_iter().find(|c| c.address == addr).ok_or_else(|| format!("no window {addr}"))?;
    if c.workspace.name == WS {
        return Err(format!("{} \"{}\" is already minimized", c.class, c.title));
    }
    let from = ws_label(&c);
    if dry {
        return Ok((c.class, c.title, from));
    }
    h.dispatch(&format!("hl.dsp.window.move({{ workspace = {}, follow = false, window = \"address:{addr}\" }})", hypr::lua_str(WS)))?;
    let st = &mut app.ui.min;
    st.seq += 1;
    st.known.insert(addr.clone(), (from.clone(), None, st.seq));
    // Hidden windows still deliver frames: grab after the move, the user sees no delay.
    if !c.stable_id.is_empty() {
        let a2 = addr.clone();
        wl::grab(
            app,
            Source::Window(c.stable_id.clone()),
            false,
            Box::new(move |app: &mut App, r| {
                let Ok(shot) = r else { return };
                let key = snapshot(app, shot);
                match app.ui.min.known.get_mut(&a2) {
                    Some(k) => k.1 = Some(key),
                    None => return,
                }
                if refresh(app) {
                    crate::ui::minimized_changed(app);
                }
            }),
        );
    }
    refresh(app);
    crate::ui::minimized_changed(app);
    Ok((c.class, c.title, from))
}

/// Restores a minimized window (default: the newest) to the current workspace and focuses it.
/// Returns (address, class, title, workspace it went to).
pub fn restore(app: &mut App, address: Option<&str>, dry: bool) -> Result<(String, String, String, String), String> {
    if crate::wmc::on(app) {
        return restore_wm(app, address, dry);
    }
    refresh(app);
    let m = match address {
        Some(a) => {
            let addr = hex_addr(a)?;
            app.ui.min.list.iter().find(|m| m.address == addr).cloned().ok_or_else(|| format!("window {addr} is not minimized"))?
        }
        None => app.ui.min.list.first().cloned().ok_or("no minimized window")?,
    };
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let to = h.active_workspace().ok_or("no active workspace")?.to_string();
    if !dry {
        let a = &m.address;
        h.dispatch(&format!("hl.dsp.window.move({{ workspace = {}, follow = false, window = \"address:{a}\" }})", hypr::lua_str(&to)))?;
        h.dispatch(&format!("hl.dsp.focus({{ window = \"address:{a}\" }})"))?;
        refresh(app);
        crate::ui::minimized_changed(app);
    }
    Ok((m.address, m.class, m.title, to))
}

/// State for `introspect`.
pub fn state(app: &App) -> Json {
    json!(app
        .ui
        .min
        .list
        .iter()
        .map(|m| json!({ "address": m.address, "class": m.class, "title": m.title, "from": m.from, "snapshot": m.snap.is_some() }))
        .collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wmc::{Island, Window};

    fn wm(min: &[u32]) -> crate::wmc::State {
        let w = |id| Window { id, app_id: format!("app{id}"), island: 7, minimized: min.contains(&id), ..Default::default() };
        let islands = vec![Island { id: 7, name: "luneo".into(), index: 1, layout: String::new() }];
        let mut st = crate::wmc::State::default();
        st.windows = vec![w(1), w(2), w(3)];
        st.islands = islands;
        st
    }

    #[test]
    fn wm_minimized_newest_first_and_forgotten_when_back() {
        let mut st = State::default();
        assert!(!wm_list(&mut st, &wm(&[])));
        assert!(wm_list(&mut st, &wm(&[2])));
        assert_eq!(st.list[0].from, "luneo");
        assert!(wm_list(&mut st, &wm(&[2, 3])));
        let order: Vec<&str> = st.list.iter().map(|m| m.address.as_str()).collect();
        assert_eq!(order, ["0x3", "0x2"], "the one seen last is the newest");
        assert!(!wm_list(&mut st, &wm(&[2, 3])), "unchanged");
        assert!(wm_list(&mut st, &wm(&[3])));
        assert!(!st.known.contains_key("0x2"), "restored: its entry (and snapshot) goes");
    }

    #[test]
    fn wm_pending_minimize_keeps_its_snapshot() {
        let mut st = State::default();
        // luneod asked to minimize 0x1 and has its snapshot; luneo-wm hasn't reported it yet.
        st.seq = 1;
        st.known.insert("0x1".into(), ("luneo".into(), Some(42), 1));
        st.pending.insert("0x1".into(), Default::default());
        wm_list(&mut st, &wm(&[]));
        assert!(st.known.contains_key("0x1"), "kept while pending");
        wm_list(&mut st, &wm(&[1]));
        assert_eq!(st.list[0].snap, Some(42));
        assert!(st.pending.is_empty());
        // A pending window that closed is forgotten.
        st.pending.insert("0x9".into(), Default::default());
        st.known.insert("0x9".into(), (String::new(), None, 5));
        wm_list(&mut st, &wm(&[1]));
        assert!(!st.known.contains_key("0x9") && st.pending.is_empty());
    }
}
