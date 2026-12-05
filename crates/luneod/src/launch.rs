//! Bind helpers (M10): launch-or-focus and "open here" (the focused terminal's directory).

use std::collections::HashMap;
use std::path::PathBuf;

use crate::app::App;

/// Window classes of terminals whose shell directory "open here" uses.
const TERMINALS: &[&str] =
    &["foot", "footclient", "alacritty", "kitty", "com.mitchellh.ghostty", "org.wezfurlong.wezterm", "xterm", "konsole"];

/// Process ids by parent (from /proc).
fn children() -> HashMap<i64, Vec<i64>> {
    let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return map };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i64>().ok()) else { continue };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        // Field 4 after the parenthesised command name (which may contain spaces).
        let Some(rest) = stat.rfind(')').map(|i| &stat[i + 1..]) else { continue };
        if let Some(ppid) = rest.split_whitespace().nth(1).and_then(|s| s.parse::<i64>().ok()) {
            map.entry(ppid).or_default().push(pid);
        }
    }
    map
}

/// Working directory of the newest leaf process below `pid` (the shell, or what runs in it).
fn leaf_cwd(pid: i64) -> Option<PathBuf> {
    let kids = children();
    let mut cur = pid;
    let mut best = std::fs::read_link(format!("/proc/{pid}/cwd")).ok();
    for _ in 0..16 {
        let Some(next) = kids.get(&cur).and_then(|k| k.iter().max().copied()) else { break };
        cur = next;
        if let Ok(d) = std::fs::read_link(format!("/proc/{cur}/cwd")) {
            best = Some(d);
        }
    }
    best.filter(|d| d.is_dir())
}

/// The focused terminal's directory, if a terminal has the focus.
pub fn focused_dir(app: &App) -> Option<PathBuf> {
    let h = app.core.hypr.as_ref()?;
    let addr = h.model.active_window.as_ref()?.address.clone();
    let c = h.clients().ok()?.into_iter().find(|c| c.address == addr)?;
    if !TERMINALS.contains(&c.class.to_lowercase().as_str()) || c.pid <= 0 {
        return None;
    }
    leaf_cwd(c.pid)
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// What `run` did.
pub enum Done {
    Focused(String),
    Restored(String),
    Started(Option<PathBuf>),
}

/// Focuses (or restores, if minimized) the most recently focused mapped window whose class
/// `matches`; `None` when there is none.
pub fn focus_existing(app: &mut App, matches: impl Fn(&App, &str) -> bool, dry: bool) -> Result<Option<Done>, String> {
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let found = h
        .clients()?
        .into_iter()
        .filter(|c| c.mapped && matches(app, &c.class))
        .min_by_key(|c| if c.focus_history < 0 { i64::MAX } else { c.focus_history });
    let Some(c) = found else { return Ok(None) };
    let label = format!("{} \"{}\"", c.class, c.title);
    if c.workspace.name == crate::minimize::WS {
        if !dry {
            crate::minimize::restore(app, Some(&c.address), false)?;
        }
        return Ok(Some(Done::Restored(label)));
    }
    if !dry {
        h.dispatch(&format!("hl.dsp.focus({{ window = \"address:{}\" }})", c.address))?;
    }
    Ok(Some(Done::Focused(label)))
}

/// Focuses (or restores) the most recent window whose class matches `focus`, else starts
/// `command`, in the focused terminal's directory when `here` is set.
pub fn run(app: &mut App, command: &str, focus: Option<&str>, here: bool, dry: bool) -> Result<Done, String> {
    if let Some(pat) = focus {
        let re = regex_lite::Regex::new(pat).map_err(|e| format!("focus pattern: {e}"))?;
        if let Some(done) = focus_existing(app, |_, class| re.is_match(class), dry)? {
            return Ok(done);
        }
    }
    let dir = if here { focused_dir(app) } else { None };
    let command = &crate::spawn::terminal_cmd(command);
    if !dry {
        let line = match (&dir, here) {
            (Some(d), _) => format!("cd {} && exec {command}", sh_quote(&d.to_string_lossy())),
            (None, true) => format!("cd && exec {command}"),
            (None, false) => command.to_string(),
        };
        crate::ui::exec(app, &line)?;
    }
    Ok(Done::Started(dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_cwd_follows_newest_child() {
        let mut child = std::process::Command::new("sh").arg("-c").arg("cd /tmp && sleep 5").spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let d = leaf_cwd(std::process::id() as i64);
        child.kill().ok();
        child.wait().ok();
        assert_eq!(d.as_deref(), Some(std::path::Path::new("/tmp")));
    }
}
