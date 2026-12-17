//! Pseudo fullscreen (P1): the app hears it is fullscreen (xdg_toplevel's fullscreen state, so it
//! lays itself out that way) while the window keeps the place its layout gives it. Alone on a
//! workspace that is the single window's size (`[look] single`), among others its tile; a floating
//! window keeps its size. Apps' requests get it by `[look] fullscreen = "pseudo"`; games, X windows
//! (Wine drops fullscreen when its window doesn't cover a monitor) and window rules with
//! fullscreen = true get real fullscreen. luneod asks for it with set_pseudo_fullscreen (v21).

use crate::state::Wm;
use crate::world::Win;

/// Whether an app's fullscreen request covers the monitor (else pseudo).
fn real_for(mode: &str, game: bool, x11: bool, ruled: Option<bool>) -> bool {
    mode != "pseudo" || game || x11 || ruled == Some(true)
}

impl Wm {
    /// Whether this window's own fullscreen request gets real fullscreen.
    pub fn real_fullscreen_for(&self, w: &Win) -> bool {
        let x11 = w.window.x11_surface().is_some();
        real_for(&self.conf.cur.look.fullscreen, crate::constraints::is_game(w), x11, w.ruled.fullscreen)
    }

    /// The app asked for fullscreen (on) or to leave it: real or pseudo as `[look] fullscreen`
    /// says (before its first commit: decided when it is placed).
    pub fn app_fullscreen(&mut self, id: u32, on: bool) {
        let Some(w) = self.win(id) else { return };
        if !on {
            self.set_pseudo_fullscreen(id, 0);
            self.set_fullscreen(id, 0);
        } else if !w.placed || self.real_fullscreen_for(w) {
            self.set_fullscreen(id, 1);
        } else {
            self.set_pseudo_fullscreen(id, 1);
        }
    }

    /// Pseudo fullscreen on (1), off (0) or toggled (2). A real fullscreen window steps back into
    /// its place. X windows refuse (logged): Wine would drop fullscreen and ask again.
    pub fn set_pseudo_fullscreen(&mut self, id: u32, state: u32) {
        let Some(w) = self.win(id).filter(|w| w.placed) else { return };
        let on = match state {
            0 => false,
            1 => true,
            _ => !w.pseudo_fs,
        };
        if on && w.window.x11_surface().is_some() {
            eprintln!("luneo-wm: pseudo fullscreen for X window {id}: ignored (X windows go fullscreen for real)");
            return;
        }
        if w.pseudo_fs == on && !(on && w.fullscreen) {
            return;
        }
        let real = w.fullscreen;
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.pseudo_fs = on;
        }
        self.windows_dirty.insert(id);
        if on && real {
            // One configure: back at its place, still fullscreen to the app.
            self.set_fullscreen(id, 0);
        } else {
            self.relayout();
        }
    }

    /// Its content type turned to game while pseudo fullscreen: real fullscreen now.
    pub fn pseudo_became_game(&mut self, id: u32) {
        if self.win(id).is_some_and(|w| w.pseudo_fs && w.game) {
            self.set_fullscreen(id, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::real_for;

    #[test]
    fn who_gets_real_fullscreen() {
        assert!(!real_for("pseudo", false, false, None), "an app's request is pseudo by default");
        assert!(real_for("real", false, false, None));
        assert!(real_for("pseudo", true, false, None), "games cover the monitor");
        assert!(real_for("pseudo", false, true, None), "X windows (Wine) cover the monitor");
        assert!(real_for("pseudo", false, false, Some(true)), "a rule's fullscreen is real");
        assert!(!real_for("pseudo", false, false, Some(false)));
    }
}
