//! The windows of a game that runs on a device's display: put there in fullscreen as they come, and when the last is gone.

use std::time::{Duration, Instant};

use crate::app::App;

/// After the last window closed: this long for a new one (launchers hand over to the game).
pub const GRACE: Duration = Duration::from_secs(5);

pub struct Follow {
    /// `KEY=value` in the environment of its processes.
    env: String,
    /// Or one of these app ids (any case).
    app_ids: Vec<String>,
    /// Its windows were seen; when the last went (None: some are there).
    seen: bool,
    gone_since: Option<Instant>,
    /// Windows already put on the display.
    placed: Vec<u32>,
}

impl Follow {
    pub fn new(env: String, app_ids: Vec<String>) -> Follow {
        Follow { env, app_ids, seen: false, gone_since: None, placed: Vec::new() }
    }

    fn is(&self, w: &crate::wmc::Window) -> bool {
        let environ = || std::fs::read(format!("/proc/{}/environ", w.pid)).unwrap_or_default();
        self.app_ids.iter().any(|a| w.app_id.eq_ignore_ascii_case(a))
            || (w.pid > 0 && !self.env.is_empty() && environ().split(|&b| b == 0).any(|x| x == self.env.as_bytes()))
    }

    /// Its windows now.
    pub fn windows(&self, app: &App) -> Vec<u32> {
        app.core.wm.windows.iter().filter(|w| self.is(w)).map(|w| w.id).collect()
    }

    /// Whether it waits for its grace to end.
    pub fn waits(&self) -> bool {
        self.gone_since.is_some()
    }

    /// Puts new windows on `output` in fullscreen. True: the game is gone.
    pub fn place(&mut self, app: &App, output: &str) -> bool {
        let Some(wm) = app.core.wm.wm.clone() else { return false };
        let ws = app.core.wm.workspaces.iter().filter(|w| w.output == *output).min_by_key(|w| (!w.shown, w.slot)).map(|w| w.id);
        let mine: Vec<(u32, u32, bool)> = app.core.wm.windows.iter().filter(|w| self.is(w)).map(|w| (w.id, w.workspace, w.fullscreen)).collect();
        for &(id, on, fullscreen) in &mine {
            // Until the display has its workspaces, windows wait.
            let Some(ws) = ws.filter(|_| !self.placed.contains(&id)) else { continue };
            self.placed.push(id);
            if on != ws {
                wm.move_window_to(id, ws, 1);
            }
            if !fullscreen {
                wm.set_fullscreen(id, 1);
            }
            wm.focus_window(id);
        }
        self.placed.retain(|id| mine.iter().any(|m| m.0 == *id));
        app.flush_wayland();
        if !mine.is_empty() {
            (self.seen, self.gone_since) = (true, None);
            return false;
        }
        self.seen && self.gone_since.get_or_insert_with(Instant::now).elapsed() >= GRACE
    }
}
