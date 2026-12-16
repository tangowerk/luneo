//! Game mode (W10b, SPEC "W10 Gaming"): while a game fills a monitor and has the focus, luneod
//! keeps notifications quiet (as do not disturb, without changing it), sets the power profile
//! `[games] power_profile` and optionally asks Feral's gamemoded to tune the system for the
//! game. Each part has its switch in `[games]`; the mode ends when the game loses the focus, leaves fullscreen or closes, and the
//! power profile goes back to what it was (unless someone changed it in between).
//!
//! Apart from the focus: on every monitor that shows a fullscreen game, luneo-wm's camera jumps
//! instead of flying (set_calm), out of the game and back into it.
//!
//! A game: luneo-wm says its content type is game (window_flags 16), or Steam started it
//! (`steam_app_*`, also Proton's X windows).

use std::time::Duration;

use serde_json::{Value as Json, json};
use wayland_client::Proxy;

use crate::app::App;

#[derive(Default)]
pub struct State {
    active: Option<Active>,
    /// Outputs luneo-wm jumps on (set_calm).
    calm: Vec<String>,
    /// The last error of a part (power profile, gamemode), for `luneo state`.
    error: Option<String>,
}

struct Active {
    window: u32,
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
    pid: i32,
    app_id: String,
    output: String,
}

fn fullscreen_game(w: &crate::wmc::Window) -> bool {
    w.fullscreen && !w.minimized && (w.game || w.app_id.starts_with("steam_app_"))
}

fn output_of(st: &crate::wmc::State, w: &crate::wmc::Window) -> String {
    st.islands.iter().find(|i| i.id == w.island).map(|i| i.output.clone()).unwrap_or_default()
}

/// The focused window, when it is a fullscreen game.
fn focused_game(st: &crate::wmc::State) -> Option<Game> {
    let w = st.windows.iter().find(|w| w.id == st.focus.0).filter(|w| fullscreen_game(w))?;
    Some(Game { window: w.id, pid: w.pid, app_id: w.app_id.clone(), output: output_of(st, w) })
}

/// The monitors that show a fullscreen game, sorted.
fn game_outputs(st: &crate::wmc::State) -> Vec<String> {
    let mut v: Vec<String> =
        st.windows.iter().filter(|w| fullscreen_game(w)).map(|w| output_of(st, w)).filter(|o| !o.is_empty()).collect();
    v.sort();
    v.dedup();
    v
}

/// Game mode is on.
pub fn active(app: &App) -> bool {
    app.core.games.active.is_some()
}

/// Notifications and luneo's sounds stay quiet: do not disturb, or game mode with `quiet`.
pub fn quiet(app: &App) -> bool {
    app.core.config.notify.dnd || (active(app) && app.core.config.games.quiet)
}

/// luneo-wm's windows or focus changed (a batch is done), or the config changed.
pub fn sync(app: &mut App) {
    sync_calm(app);
    let want = if app.core.config.games.mode { focused_game(&app.core.wm) } else { None };
    let same = match (&app.core.games.active, &want) {
        (Some(a), Some(g)) => a.window == g.window,
        (None, None) => true,
        _ => false,
    };
    if same {
        return;
    }
    leave(app);
    if let Some(g) = want {
        enter(app, g);
    }
}

/// luneo-wm jumps on the monitors with a fullscreen game (`[games] calm`).
fn sync_calm(app: &mut App) {
    let cfg = &app.core.config.games;
    let Some(wm) = app.core.wm.wm.as_ref().filter(|w| w.version() >= 17) else { return };
    let want = if cfg.mode && cfg.calm { game_outputs(&app.core.wm) } else { Vec::new() };
    let have = &app.core.games.calm;
    for o in have.iter().filter(|o| !want.contains(o)) {
        wm.set_calm(o.clone(), 0);
    }
    for o in want.iter().filter(|o| !have.contains(o)) {
        wm.set_calm(o.clone(), 1);
    }
    app.core.games.calm = want;
}

/// `[games]` changed: game mode starts over with the new parts.
pub fn config_changed(app: &mut App) {
    leave(app);
    sync(app);
}

fn enter(app: &mut App, g: Game) {
    let cfg = app.core.config.games.clone();
    let mut a = Active { window: g.window, pid: g.pid, app_id: g.app_id.clone(), profile: None, gamemode: false };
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
            "app_id": a.app_id,
            "profile": a.profile.as_ref().map(|p| &p.1),
            "gamemode": a.gamemode,
        })),
        "calm": g.calm,
        "error": g.error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wmc::{Island, State as WmState, Window};

    fn win(id: u32, app_id: &str, fullscreen: bool, game: bool) -> Window {
        Window { id, app_id: app_id.into(), island: 1, fullscreen, game, pid: 42, ..Window::default() }
    }

    fn st(windows: Vec<Window>, focus: u32) -> WmState {
        let isl = Island { id: 1, output: "DP-2".into(), ..Island::default() };
        let mut s = WmState::default();
        s.windows = windows;
        s.islands = vec![isl];
        s.focus = (focus, 1);
        s
    }

    #[test]
    fn only_a_focused_fullscreen_game_counts() {
        let g = focused_game(&st(vec![win(1, "steam_app_1604030", true, false)], 1)).expect("a game");
        assert_eq!((g.window, g.output.as_str()), (1, "DP-2"));
        // Content type game, any app id.
        assert!(focused_game(&st(vec![win(2, "vkcube", true, true)], 2)).is_some());
        // Not fullscreen, not focused, not a game.
        assert!(focused_game(&st(vec![win(1, "steam_app_1", false, false)], 1)).is_none());
        assert!(focused_game(&st(vec![win(1, "steam_app_1", true, false), win(2, "kitty", false, false)], 2)).is_none());
        assert!(focused_game(&st(vec![win(3, "mpv", true, false)], 3)).is_none());
        // The monitor keeps jumping while the game stays fullscreen there, focused or not.
        assert_eq!(game_outputs(&st(vec![win(1, "steam_app_1", true, false), win(2, "kitty", false, false)], 2)), ["DP-2"]);
    }
}
