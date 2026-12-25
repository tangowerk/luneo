//! The windows and monitors for a program of luneo's own that places other programs' windows (luneo-games): luneo-wm tells
//! them only to luneod. Asked by its launchers and test pictures, which run with the app switched off too.

use serde_json::{Value as Json, json};

use crate::app::App;
use crate::wmc::State;
use luneo_proto::{Error, code};

/// `app.windows` → {monitors, views, windows}; `app.window` {id, do, monitor, on, size}. None: another method.
pub fn ipc(app: &mut App, client: u64, method: &str, p: &Json) -> Option<Result<Json, Error>> {
    if !matches!(method, "app.windows" | "app.window") {
        return None;
    }
    // Titles, and other programs' windows: a coding agent's shell needs its grant.
    if let Err(e) = crate::agentshell::needs_all(app, client, method) {
        return Some(Err(e));
    }
    let r = if method == "app.windows" { Ok(list(&app.core.wm)) } else { change(app, p).map(|()| json!({})) };
    Some(r.map_err(|e| Error::new(code::FAILED, e)))
}

fn list(st: &State) -> Json {
    json!({
        "monitors": st.outputs.iter().filter(|o| o.enabled).map(|o| json!({ "name": o.name, "modes": o.modes })).collect::<Vec<_>>(),
        "views": st.workspaces.iter().map(|w| json!({ "id": w.id, "monitor": w.output, "shown": w.shown, "active": w.active })).collect::<Vec<_>>(),
        "windows": st.windows.iter().map(|w| json!({
            "id": w.id, "app_id": w.app_id, "title": w.title, "pid": w.pid, "view": w.workspace, "w": w.place.2, "h": w.place.3,
            "floating": w.floating, "fullscreen": w.fullscreen, "hidden": w.hidden,
        })).collect::<Vec<_>>(),
    })
}

fn change(app: &mut App, p: &Json) -> Result<(), String> {
    let id = p["id"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|id| crate::wmc::window(&app.core.wm, *id).is_some());
    // 0 would be the focused one.
    let id = id.ok_or("no such window")?;
    let wm = app.core.wm.wm.as_ref().ok_or("luneo-wm isn't connected")?;
    let on = (p["on"] == true) as u32;
    match p["do"].as_str().unwrap_or_default() {
        "show" => wm.show_app(id, p["monitor"].as_str().unwrap_or_default().into(), 0),
        "focus" => wm.focus_window(id),
        "close" => wm.close_window(id),
        "fullscreen" => wm.set_fullscreen(id, on),
        "float" => wm.set_floating(id, on),
        "resolution" => {
            let n = |i: usize| p["size"][i].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("size: [width, height]");
            wm.set_resolution(id, n(0)?, n(1)?)
        }
        other => return Err(format!("do {other:?}: show, focus, close, fullscreen, float or resolution")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_launcher_reads() {
        let info = |name: &str, enabled| crate::wmout::Info { name: name.into(), modes: vec!["720x480@59.94".into()], enabled, ..Default::default() };
        let w = crate::wmc::Window { id: 7, app_id: "steam_app_1".into(), pid: 5, workspace: 2, place: (3, 4, 640, 360), hidden: true, ..Default::default() };
        let mut st = State::default();
        st.outputs = vec![info("DP-2", true), info("eDP-1", false)];
        st.windows = vec![w];
        let v = list(&st);
        assert_eq!(v["monitors"], json!([{ "name": "DP-2", "modes": ["720x480@59.94"] }]));
        let w = &v["windows"][0];
        assert_eq!((w["view"].as_u64(), w["w"].as_u64(), w["h"].as_u64(), w["hidden"].as_bool()), (Some(2), Some(640), Some(360), Some(true)));
    }
}
