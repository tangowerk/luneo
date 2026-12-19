//! The way out when luneod is missing (os-tester 0.5.0, S1/S2).
//! - Ctrl+Alt+Return's terminal: $LUNEO_WM_TERMINAL, else the first installed of a list (a fresh
//!   CachyOS has no kitty, the old fixed default: the key did nothing).
//! - In the session, when no luneod is bound `GRACE` after the start or after it left, that
//!   terminal opens by itself with a note on the keys and `luneo doctor` (luneo-wm draws no text:
//!   a black screen told a new user nothing). Once per absence; one-shot timers, nothing ticks.

use std::time::Duration;

use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

use crate::state::Wm;

/// How long luneod may be missing before the terminal opens (a restart takes a few seconds).
const GRACE: Duration = Duration::from_secs(20);

/// Terminals tried in order, with how each runs a command.
const TERMINALS: &[(&str, &str)] = &[
    ("xdg-terminal-exec", ""),
    ("foot", ""),
    ("kitty", ""),
    ("alacritty", "-e"),
    ("ghostty", "-e"),
    ("wezterm", "start --"),
    ("konsole", "-e"),
    ("gnome-terminal", "--"),
    ("xterm", "-e"),
];

/// No quotes, `$` or backticks: it goes into a single-quoted shell line.
const NOTE: &str = "luneod (the luneo panel and keys) is not running: luneo doctor above says what it found. \
Ctrl+Alt+Return opens this terminal again, Super+Shift+Escape ends the session, \
systemctl --user restart luneod starts it again.";

fn in_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// The terminal and how it runs a command: $LUNEO_WM_TERMINAL (a whole command line, run as is),
/// else the first installed one.
fn pick(have: impl Fn(&str) -> bool) -> Option<(String, &'static str)> {
    if let Ok(t) = std::env::var("LUNEO_WM_TERMINAL") {
        if !t.trim().is_empty() {
            return Some((t, "-e"));
        }
    }
    TERMINALS.iter().find(|(n, _)| have(n)).map(|(n, e)| (n.to_string(), *e))
}

/// The command line Ctrl+Alt+Return runs (None: no terminal found).
pub fn terminal() -> Option<String> {
    pick(in_path).map(|t| t.0)
}

/// Opens the terminal with the note and `luneo doctor`.
fn open(wm: &Wm) {
    let Some((term, exec)) = pick(in_path) else {
        eprintln!("luneo-wm: luneod isn't running and no terminal is installed (set LUNEO_WM_TERMINAL)");
        return;
    };
    // Double quotes only: the script goes in single quotes.
    // The note last and held until Enter: a shell greeting (fastfetch on CachyOS) scrolled it away.
    let script = format!("luneo doctor; printf \"\\n%s\\n\\nEnter opens a shell. \" \"{NOTE}\"; read -r _; exec \"${{SHELL:-sh}}\"");
    let line = format!("{term} {exec} sh -c '{script}'").replace("  ", " ");
    eprintln!("luneo-wm: no luneod for {} s: opening {term}", GRACE.as_secs());
    crate::state::spawn(&wm.socket, &line);
}

/// The session started, or luneod left: check again after `GRACE`.
pub fn arm(wm: &mut Wm) {
    if !wm.rescue.session || wm.rescue.armed {
        return;
    }
    wm.rescue.armed = true;
    let r = wm.handle.insert_source(Timer::from_duration(GRACE), |_, _, wm| {
        wm.rescue.armed = false;
        if !crate::proto::luneod_bound(wm) {
            open(wm);
        }
        TimeoutAction::Drop
    });
    if r.is_err() {
        wm.rescue.armed = false;
    }
}

#[derive(Default)]
pub struct Rescue {
    /// luneo-wm runs as the session (not nested, not headless).
    pub session: bool,
    armed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_fits_in_single_quotes() {
        assert!(!NOTE.contains(['\'', '"', '$', '`', '\\']));
    }

    #[test]
    fn first_installed_terminal() {
        // SAFETY: test-only variable, no other test reads it.
        unsafe { std::env::remove_var("LUNEO_WM_TERMINAL") };
        assert_eq!(pick(|n| n == "konsole" || n == "alacritty"), Some(("alacritty".into(), "-e")));
        assert_eq!(pick(|n| n == "kitty"), Some(("kitty".into(), "")));
        assert_eq!(pick(|_| false), None);
    }
}
