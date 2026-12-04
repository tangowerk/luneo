//! Minimize (M10): a window goes to the hidden special workspace [`WS`]; the panel's side column
//! lists it with a snapshot taken right after, and restoring moves it to the current workspace.
//! Hyprland is the source of truth: after a luneod restart the windows are found by workspace
//! name (no snapshot then, icon only).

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

fn ws_label(c: &hypr::Client) -> String {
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

/// Re-reads the minimized windows from Hyprland. Returns whether the list changed.
pub fn refresh(app: &mut App) -> bool {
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
    let changed = list.len() != st.list.len()
        || list.iter().zip(&st.list).any(|(a, b)| a.address != b.address || a.title != b.title || a.snap != b.snap);
    st.list = list;
    changed
}

/// Minimizes a window (default: the active one). Returns (class, title, from workspace).
pub fn minimize(app: &mut App, address: Option<&str>, dry: bool) -> Result<(String, String, String), String> {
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
                let shot = crop_tile(shot);
                let h = ((shot.h as u64 * SNAP_W as u64) / shot.w.max(1) as u64).max(1) as u32;
                let small = if shot.w > SNAP_W { crate::capture::agent::resample(&shot, SNAP_W, h) } else { shot };
                let key = app.images.raw(crate::images::Raw { w: small.w, h: small.h, px: small.px });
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
