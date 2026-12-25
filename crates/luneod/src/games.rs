//! Game mode (W10b, SPEC "W10 Gaming"): while a game has the focus, luneod sets the power profile
//! `[games] power_profile` and optionally asks Feral's gamemoded to tune the system for the game; while it fills a
//! monitor too, notifications are quiet (as do not disturb, without changing it). Each part has its switch in `[games]`;
//! the mode ends when the game loses the focus or closes, and the power profile goes back to what it was (unless someone
//! changed it in between).
//!
//! A game: luneo-wm says its content type is game (window_flags 16), or Steam started it
//! (`steam_app_*`, also Proton's X windows).

use std::time::Duration;

use serde_json::{Value as Json, json};

use crate::app::App;

#[derive(Default)]
pub struct State {
    active: Option<Active>,
    /// The last error of a part (power profile, gamemode), for `luneo state`.
    error: Option<String>,
}

struct Active {
    window: u32,
    /// It fills its monitor: quiet.
    full: bool,
    pid: i32,
    app_id: String,
    /// The profile before game mode and the one it set.
    profile: Option<(String, String)>,
    /// gamemoded registered the game's pid.
    gamemode: bool,
}

/// What the focused window is, as game mode sees it.
#[derive(Debug, Clone, PartialEq)]
struct Game {
    window: u32,
    full: bool,
    pid: i32,
    app_id: String,
    output: String,
}

fn is_game(w: &crate::wmc::Window) -> bool {
    !w.minimized && !w.hidden && (w.game || w.app_id.starts_with("steam_app_"))
}

fn output_of(st: &crate::wmc::State, w: &crate::wmc::Window) -> String {
    st.workspaces.iter().find(|i| i.id == w.workspace).map(|i| i.output.clone()).unwrap_or_default()
}

/// The focused window, when it is a game.
fn focused_game(st: &crate::wmc::State) -> Option<Game> {
    let w = st.windows.iter().find(|w| w.id == st.focus.0).filter(|w| is_game(w))?;
    Some(Game { window: w.id, full: w.fullscreen, pid: w.pid, app_id: w.app_id.clone(), output: output_of(st, w) })
}

/// The focused window is a full screen game.
pub fn in_game(app: &App) -> bool {
    focused_game(&app.core.wm).is_some_and(|g| g.full)
}

/// Game mode is on, with a game that fills its monitor.
pub fn active(app: &App) -> bool {
    app.core.games.active.as_ref().is_some_and(|a| a.full)
}

/// Notifications and luneo's sounds stay quiet: do not disturb, or game mode with `quiet`.
pub fn quiet(app: &App) -> bool {
    app.core.config.notify.dnd || (active(app) && app.core.config.games.quiet)
}

/// luneo-wm's windows or focus changed (a batch is done), or the config changed.
pub fn sync(app: &mut App) {
    let want = if app.core.config.games.mode { focused_game(&app.core.wm) } else { None };
    let same = match (&app.core.games.active, &want) {
        (Some(a), Some(g)) => a.window == g.window,
        (None, None) => true,
        _ => false,
    };
    if same {
        if let (Some(a), Some(g)) = (&mut app.core.games.active, &want) {
            a.full = g.full;
        }
        return;
    }
    leave(app);
    if let Some(g) = want {
        enter(app, g);
    }
}

/// `[games]` changed: game mode starts over with the new parts.
pub fn config_changed(app: &mut App) {
    leave(app);
    sync(app);
}

fn enter(app: &mut App, g: Game) {
    let cfg = app.core.config.games.clone();
    let mut a = Active { window: g.window, full: g.full, pid: g.pid, app_id: g.app_id.clone(), profile: None, gamemode: false };
    app.core.games.error = None;
    let want = cfg.power_profile.trim().to_string();
    if !want.is_empty() && !crate::guest() {
        if let Some(sb) = &app.core.sysbus {
            match sb.power_profile() {
                Some(cur) if cur == want => {}
                Some(cur) => match sb.set_power_profile(&want) {
                    Ok(()) => a.profile = Some((cur, want)),
                    Err(e) => app.core.games.error = Some(format!("power profile {want}: {e}")),
                },
                None => app.core.games.error = Some("power-profiles-daemon is not running".into()),
            }
        }
    }
    if cfg.gamemode && g.pid > 0 {
        match gamemode("RegisterGame", g.pid) {
            Ok(()) => a.gamemode = true,
            Err(e) => app.core.games.error = Some(format!("gamemode: {e}")),
        }
    }
    eprintln!(
        "luneod: game mode on for {} (window {}){}",
        g.app_id,
        g.window,
        app.core.games.error.as_ref().map(|e| format!(": {e}")).unwrap_or_default()
    );
    app.core.games.active = Some(a);
}

fn leave(app: &mut App) {
    let Some(a) = app.core.games.active.take() else { return };
    if let Some((before, set)) = &a.profile {
        // Someone picked another profile during the game: theirs stays.
        if let Some(sb) = &app.core.sysbus {
            if sb.power_profile().as_deref() == Some(set.as_str()) {
                if let Err(e) = sb.set_power_profile(before) {
                    eprintln!("luneod: game mode: power profile back to {before}: {e}");
                }
            }
        }
    }
    if a.gamemode {
        if let Err(e) = gamemode("UnregisterGame", a.pid) {
            eprintln!("luneod: game mode: gamemode unregister: {e}");
        }
    }
    eprintln!("luneod: game mode off ({})", a.app_id);
}

/// Feral's gamemoded on the session bus: RegisterGame / UnregisterGame for a pid.
fn gamemode(method: &str, pid: i32) -> Result<(), String> {
    let c = dbus::blocking::Connection::new_session().map_err(|e| format!("session bus: {e}"))?;
    let p = c.with_proxy("com.feralinteractive.GameMode", "/com/feralinteractive/GameMode", Duration::from_secs(2));
    let (r,): (i32,) = p.method_call("com.feralinteractive.GameMode", method, (pid,)).map_err(|e| e.to_string())?;
    if r < 0 { Err(format!("{method} refused ({r})")) } else { Ok(()) }
}

pub fn state(app: &App) -> Json {
    let g = &app.core.games;
    json!({
        "active": g.active.as_ref().map(|a| json!({
            "window": a.window,
            "fullscreen": a.full,
            "app_id": a.app_id,
            "profile": a.profile.as_ref().map(|p| &p.1),
            "gamemode": a.gamemode,
        })),
        "error": g.error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wmc::{State as WmState, Window, Workspace};

    fn win(id: u32, app_id: &str, fullscreen: bool, game: bool) -> Window {
        Window { id, app_id: app_id.into(), workspace: 1, fullscreen, game, pid: 42, ..Window::default() }
    }

    fn st(windows: Vec<Window>, focus: u32) -> WmState {
        let isl = Workspace { id: 1, output: "DP-2".into(), ..Workspace::default() };
        let mut s = WmState::default();
        s.windows = windows;
        s.workspaces = vec![isl];
        s.focus = (focus, 1);
        s
    }

    #[test]
    fn only_a_focused_game_counts() {
        let g = focused_game(&st(vec![win(1, "steam_app_1604030", true, false)], 1)).expect("a game");
        assert_eq!((g.window, g.output.as_str()), (1, "DP-2"));
        // Content type game, any app id.
        assert!(focused_game(&st(vec![win(2, "vkcube", true, true)], 2)).is_some());
        // One in a window needs the power too, but isn't quiet.
        assert!(g.full && !focused_game(&st(vec![win(1, "steam_app_1", false, false)], 1)).expect("a game").full);
        // Not focused, not a game.
        assert!(focused_game(&st(vec![win(1, "steam_app_1", true, false), win(2, "kitty", false, false)], 2)).is_none());
        assert!(focused_game(&st(vec![win(3, "mpv", true, false)], 3)).is_none());
    }
}
