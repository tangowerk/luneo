//! Windows: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "window.close",
        class: Class::Irreversible,
        summary: "Close a window (default: the active one); unsaved data may be lost",
        schema: schema::<WindowParams>,
        run: window_close,
        guest: true,
    },
    Def {
        name: "window.kill",
        class: Class::Irreversible,
        summary: "Force quit the app of a window: ends its process and all its windows, unsaved data is lost",
        schema: schema::<WindowAddrParams>,
        run: window_kill,
        guest: true,
    },
    Def {
        name: "window.close_all",
        class: Class::Irreversible,
        summary: "Close all windows, minimized ones included; unsaved data may be lost",
        schema: schema::<Empty>,
        run: window_close_all,
        guest: true,
    },
    Def {
        name: "window.focus",
        class: Class::Reversible,
        summary: "Focus a window (switches to its workspace)",
        schema: schema::<WindowAddrParams>,
        run: window_focus,
        guest: true,
    },
    Def {
        name: "window.pip",
        class: Class::Reversible,
        summary: "Picture-in-picture of an app: state on, off, toggle",
        schema: schema::<pip::PipParams>,
        run: pip::window_pip,
        guest: true,
    },
    Def {
        name: "window.folder",
        class: Class::Reversible,
        summary: "Set the project folder of an app (its identity, notes and git in the app list): dir a path (~/…; in a git checkout its root), empty: found automatically again",
        schema: schema::<WindowFolderParams>,
        run: window_folder,
        guest: true,
    },
    Def {
        name: "window.set",
        class: Class::Reversible,
        summary: "Set a window's position and size (global logical pixels; a tiled window becomes floating), floating or tiled, fullscreen or maximized",
        schema: schema::<WindowSetParams>,
        run: window_set,
        guest: true,
    },
    Def {
        name: crate::a11y::RESTORE,
        class: Class::Reversible,
        summary: "Set an element's text, value, checked state or selection back (undo of an agent's element change)",
        schema: schema::<ElementRestoreParams>,
        run: element_restore,
        guest: true, // The guest's private session bus (its notification server) and its AI.
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowAddrParams {
    /// Window address (0x…).
    address: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowSetParams {
    /// Window address (0x…); default: the active window.
    address: Option<String>,
    /// Left edge in global logical pixels (desktop_state lists monitor positions).
    x: Option<i64>,
    /// Top edge in global logical pixels.
    y: Option<i64>,
    /// Width in logical pixels.
    width: Option<i64>,
    /// Height in logical pixels.
    height: Option<i64>,
    /// true: floating, false: back into the tiling layout.
    floating: Option<bool>,
    /// off, maximized, fullscreen, or pseudo (app fullscreen in its tile).
    fullscreen: Option<String>,
    /// Show or hide its header.
    header: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowParams {
    /// Window address (0x…); default: the active window.
    address: Option<String>,
}

pub(super) fn window_close(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowParams = params(p)?;
    // A window on a test monitor (B-194) closes like the others.
    let test = p.address.as_deref().and_then(|a| app.core.wm.test_windows.iter().find(|t| crate::wmc::addr(t.id) == a));
    let (id, label) = match (test, &p.address) {
        (Some(t), _) => (t.id, format!("{} \"{}\" on {}", t.app_id, t.title, t.output)),
        (None, Some(a)) => {
            let id = wm_id(app, a)?;
            (id, wm_label(app, id))
        }
        (None, None) => {
            let id = Some(app.core.wm.focus.0).filter(|f| *f != 0).ok_or_else(|| failed("no active window"))?;
            (id, wm_label(app, id))
        }
    };
    if !dry && let Some(wm) = &app.core.wm.wm {
        wm.close_window(id);
        crate::quit::asked(app, id);
    }
    Ok(Outcome { effect: format!("close window {label}"), inverse: None, key: None, state: json!({ "address": format!("0x{id:x}") }) })
}

pub(super) fn window_kill(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowAddrParams = params(p)?;
    let id = wm_id(app, &p.address)?;
    let label = wm_label(app, id);
    if dry { crate::quit::can_kill(app, id) } else { crate::quit::kill(app, id) }.map_err(failed)?;
    Ok(Outcome { effect: format!("force quit {label}"), inverse: None, key: None, state: json!({ "address": p.address }) })
}

pub(super) fn window_close_all(app: &mut App, _p: Json, dry: bool) -> Result<Outcome, Error> {
    let ids: Vec<u32> = app.core.wm.windows.iter().map(|w| w.id).collect();
    if !dry && let Some(wm) = &app.core.wm.wm {
        for id in &ids {
            wm.close_window(*id);
        }
    }
    let n = ids.len();
    // Browser tabs are windows of their own here: say so, the app list shows fewer apps.
    let tabs = ids.iter().filter(|id| crate::browser::tab_of(app, **id).is_some()).count();
    let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let what = match tabs {
        0 | 1 => format!("close all {}", count(n, "window")),
        _ if tabs == n => format!("close all {n} browser tabs"),
        _ => format!("close everything: {} and {tabs} browser tabs", count(n - tabs, "window")),
    };
    Ok(Outcome { effect: what, inverse: None, key: None, state: json!({ "windows": n }) })
}

/// On luneo-wm (B-133) a window's address is `0x<its luneo-wm id>`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowFolderParams {
    /// Window address (0x…).
    address: String,
    /// A folder (~/… or /…); empty: luneo finds it again.
    #[serde(default)]
    dir: String,
}

pub(super) fn window_folder(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowFolderParams = params(p)?;
    let id = wm_id(app, &p.address)?;
    let dir = p.dir.trim();
    let to = if dir.is_empty() {
        None
    } else {
        let full = crate::wsdir::expand(dir);
        if !full.is_dir() {
            return Err(Error::new(code::INVALID_PARAMS, format!("no folder {dir}")));
        }
        Some(crate::wsdir::tilde(&crate::wsdir::root(&full)))
    };
    let old = app.ui.appinfo.folders.manual.get(&id).cloned().unwrap_or_default();
    let label = wm_label(app, id);
    let effect = match &to {
        Some(d) => format!("{label} works in {d}"),
        None => format!("{label}: folder found by luneo again"),
    };
    if dry {
        return Ok(Outcome { effect: format!("would set: {effect}"), inverse: None, key: None, state: Json::Null });
    }
    match &to {
        Some(d) => {
            app.ui.appinfo.folders.manual.insert(id, d.clone());
        }
        None => {
            app.ui.appinfo.folders.manual.remove(&id);
        }
    }
    crate::appinfo::changed(app);
    Ok(Outcome {
        effect,
        inverse: Some(call("window.folder", json!({ "address": p.address, "dir": old }))),
        key: None,
        state: json!({ "address": p.address, "dir": to }),
    })
}

pub(super) fn wm_label(app: &App, id: u32) -> String {
    app.core.wm.windows.iter().find(|w| w.id == id).map_or(format!("0x{id:x}"), |w| format!("{} \"{}\"", w.app_id, w.title))
}

pub(super) fn window_focus(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowAddrParams = params(p)?;
    let id = wm_id(app, &p.address)?;
    let prev = Some(app.core.wm.focus.0).filter(|f| *f != 0 && *f != id);
    if !dry {
        crate::wmc::focus_window_for(app, id);
    }
    Ok(Outcome {
        effect: format!("focus {}", wm_label(app, id)),
        inverse: prev.map(|a| call("window.focus", json!({ "address": format!("0x{a:x}") }))),
        key: Some("window.focus".into()),
        state: Json::Null,
    })
}

pub(super) fn window_set(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowSetParams = params(p)?;
    wm_window_set(app, p, dry)
}

/// Whether window.set leaves a window's fullscreen or maximized state (`old_fs` not "off"): for
/// a geometry, a floating change or another mode, never for a request that changes nothing.
pub(super) fn leaves_fullscreen(old_fs: &str, want: Option<&str>, geometry: bool, float_change: bool) -> bool {
    old_fs != "off" && (geometry || float_change || want.is_some_and(|f| f != old_fs))
}

/// window.set on luneo-wm: floating, fullscreen and maximized by its requests; position and size
/// (v7 set_window_geometry) for floating windows only. x, y are layout coordinates as
/// desktop_state and the pointer tools use them (the output's camera turns them into world ones).
pub(super) fn wm_window_set(app: &mut App, p: WindowSetParams, dry: bool) -> Result<Outcome, Error> {
    let st = &app.core.wm;
    let wm = st.wm.clone().ok_or_else(|| Error::new(code::UNAVAILABLE, "luneo-wm is not connected"))?;
    let id = match &p.address {
        Some(a) => wm_id(app, a)?,
        None => Some(st.focus.0).filter(|f| *f != 0).ok_or_else(|| failed("no active window"))?,
    };
    let w = st.windows.iter().find(|w| w.id == id).cloned().ok_or_else(|| failed("window gone"))?;
    let addr = format!("0x{id:x}");
    let old_fs = if w.fullscreen {
        "fullscreen"
    } else if w.maximized {
        "maximized"
    } else if w.pseudo {
        "pseudo"
    } else {
        "off"
    };
    let want_fs = match p.fullscreen.as_deref() {
        None => None,
        Some(m @ ("off" | "maximized" | "fullscreen" | "pseudo")) => Some(m),
        Some(m) => return Err(Error::new(code::INVALID_PARAMS, format!("fullscreen {m:?}: off, maximized, fullscreen or pseudo"))),
    };
    if [p.width, p.height].iter().flatten().any(|v| *v < 20) {
        return Err(Error::new(code::INVALID_PARAMS, "width and height must be at least 20"));
    }
    let geometry = p.x.is_some() || p.y.is_some() || p.width.is_some() || p.height.is_some();
    let floating = p.floating.unwrap_or(w.floating);
    if geometry && !floating {
        return Err(Error::new(
            code::INVALID_PARAMS,
            "the window is tiled on its workspace: only a floating window takes a position and size (add floating: true to float it)",
        ));
    }
    if geometry && matches!(want_fs, Some("maximized" | "fullscreen" | "pseudo")) {
        return Err(Error::new(code::INVALID_PARAMS, "position and size don't apply to a fullscreen or maximized window"));
    }
    let float_change = p.floating.is_some_and(|f| f != w.floating);
    if (float_change || geometry) && w.hidden {
        return Err(failed("the app is hidden: show it first (app.show)"));
    }
    // Fullscreen or maximized is left only for a real change: floating toggled, a geometry, or
    // another fullscreen mode (floating: true on a floating fullscreen window changes nothing).
    let leave_fs = leaves_fullscreen(old_fs, want_fs, geometry, float_change);
    let v = wayland_client::Proxy::version(&wm);
    let need = |n: u32, what: &str| if v < n { Err(failed(format!("this luneo-wm can't {what} (needs luneo_wm_v1 v{n})"))) } else { Ok(()) };
    if float_change || want_fs == Some("fullscreen") || (leave_fs && old_fs == "fullscreen") {
        need(2, "float or fullscreen windows")?;
    }
    if want_fs == Some("maximized") || (leave_fs && old_fs == "maximized") {
        need(5, "maximize windows")?;
    }
    if geometry {
        need(7, "move or size windows")?;
    }
    if want_fs == Some("pseudo") || (leave_fs && old_fs == "pseudo") {
        need(21, "set pseudo fullscreen")?;
    }
    if p.header.is_some() {
        need(22, "show headers on demand")?;
    }
    // Where the window is on screen now (layout coordinates) and the world point of a layout one.
    let now = crate::capture::wmlayout::client(app, &addr).filter(|c| !c.hidden);
    let world = |app: &App, x: i64, y: i64| -> Result<(i32, i32), Error> {
        let o = crate::capture::wmlayout::outputs(app)
            .into_iter()
            .find(|o| o.contains(x as f64, y as f64))
            .ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("{x},{y} is on no screen")))?;
        let c = app.core.wm.cameras.iter().find(|c| c.0 == o.name).ok_or_else(|| failed(format!("no camera for {}", o.name)))?;
        if app.core.wm.map {
            return Err(failed("the map is open: close it first (workspace.map)".to_string()));
        }
        if (c.3 as f64 - o.w).abs() > 1.0 {
            return Err(failed(format!("{} shows a zoomed view (map or overview): close it first", o.name)));
        }
        Ok((c.1 + (x as f64 - o.x) as i32, c.2 + (y as f64 - o.y) as i32))
    };
    let pos = match (p.x, p.y) {
        (None, None) => (w.place.0, w.place.1),
        (x, y) => {
            let at = now.as_ref().map(|c| c.at);
            let (lx, ly) = match (x, y, at) {
                (Some(x), Some(y), _) => (x, y),
                (Some(x), None, Some(a)) => (x, a.1),
                (None, Some(y), Some(a)) => (a.0, y),
                _ => return Err(Error::new(code::INVALID_PARAMS, "the window is off screen: give both x and y")),
            };
            world(app, lx, ly)?
        }
    };
    let size = (p.width.unwrap_or(w.place.2 as i64) as i32, p.height.unwrap_or(w.place.3 as i64) as i32);
    let mut parts = Vec::new();
    let mut changed = false;
    if !dry {
        // Leaving fullscreen or maximized first: floating and geometry apply to the normal window.
        if leave_fs {
            match old_fs {
                "fullscreen" => wm.set_fullscreen(id, 0),
                "pseudo" => wm.set_pseudo_fullscreen(id, 0),
                _ => wm.set_maximized(id, 0),
            }
        }
        if let Some(f) = p.floating.filter(|f| *f != w.floating) {
            wm.set_floating(id, f as u32);
        }
        if geometry {
            let keep = p.width.is_none() && p.height.is_none();
            wm.set_window_geometry(id, pos.0, pos.1, if keep { 0 } else { size.0 }, if keep { 0 } else { size.1 });
        }
        match want_fs {
            Some("fullscreen") if old_fs != "fullscreen" => wm.set_fullscreen(id, 1),
            Some("maximized") if old_fs != "maximized" => wm.set_maximized(id, 1),
            Some("pseudo") if old_fs != "pseudo" => wm.set_pseudo_fullscreen(id, 1),
            _ => {}
        }
        if let Some(h) = p.header {
            wm.show_headers(id, h as u32);
        }
        app.flush_wayland();
    }
    if let Some(f) = p.floating.filter(|f| *f != w.floating) {
        parts.push(if f { "floating".to_string() } else { "tiled".to_string() });
        changed = true;
    }
    if p.width.is_some() || p.height.is_some() {
        parts.push(format!("size {}x{}", size.0, size.1));
        changed = true;
    }
    if let (Some(x), Some(y)) = (p.x, p.y) {
        parts.push(format!("at {x},{y}"));
        changed = true;
    }
    if let Some(f) = want_fs.filter(|f| *f != old_fs) {
        parts.push(format!("fullscreen {f}"));
        changed = true;
    } else if leave_fs {
        // Left for the floating change or geometry: said, and undone with the rest.
        parts.push("fullscreen off".into());
        changed = true;
    }
    if let Some(h) = p.header {
        // On demand only: hidden again by Esc or a click elsewhere, so nothing to undo.
        parts.push(if h { "header shown".to_string() } else { "header hidden".to_string() });
    }
    // The way back: the old floating state, its place on screen (floating only) and fullscreen mode.
    let mut back = json!({ "address": addr, "floating": w.floating, "fullscreen": old_fs });
    if w.floating
        && old_fs == "off"
        && let Some(c) = &now
    {
        back["x"] = json!(c.at.0);
        back["y"] = json!(c.at.1);
        back["width"] = json!(w.place.2);
        back["height"] = json!(w.place.3);
    }
    let what = if parts.is_empty() { "unchanged".to_string() } else { parts.join(", ") };
    Ok(Outcome {
        effect: format!("window {} \"{}\": {what}", w.app_id, w.title.chars().take(60).collect::<String>()),
        inverse: changed.then(|| call("window.set", back)),
        key: Some(format!("window.set:{addr}")),
        // What luneo-wm has to show before the answer goes out ([`crate::settle`]).
        state: if changed { json!({ "address": addr, "floating": p.floating, "fullscreen": want_fs }) } else { Json::Null },
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ElementRestoreParams {
    bus: String,
    path: String,
    /// text, value, checked or selection
    kind: String,
    value: Json,
    #[serde(default)]
    label: Option<String>,
}

pub(super) fn element_restore(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let q: ElementRestoreParams = params(p.clone())?;
    if q.bus.is_empty() || q.path.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "bus and path of the element missing"));
    }
    let what = q.label.clone().unwrap_or_else(|| "element".into());
    let effect = if dry {
        format!("{what}: {} back to {}", q.kind, q.value)
    } else {
        crate::a11y::restore(app, p).map_err(failed)?
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}
