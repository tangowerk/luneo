//! Bind helpers (M10): launch-or-focus and "open here" (the focused terminal's directory).

use std::collections::HashMap;
use std::path::PathBuf;

use crate::app::App;

/// Window classes of terminals whose shell directory "open here" uses.
const TERMINALS: &[&str] =
    &["foot", "footclient", "alacritty", "kitty", "com.mitchellh.ghostty", "org.wezfurlong.wezterm", "xterm", "konsole"];

/// Process ids by parent (from /proc).
pub fn children() -> HashMap<i64, Vec<i64>> {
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

pub(crate) fn comm(pid: i64) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Terminal helpers that are not what runs in it (kitty's `kitten __watch_conf__` is newer
/// than the shell).
fn helper(pid: i64) -> bool {
    comm(pid).starts_with("kitten")
}

/// The newest process along the chain below `pid` (skipping terminal helpers): the shell, or
/// what runs in it.
pub(crate) fn leaf(kids: &HashMap<i64, Vec<i64>>, pid: i64) -> Vec<i64> {
    let mut chain = vec![pid];
    let mut cur = pid;
    for _ in 0..16 {
        let Some(next) = kids.get(&cur).and_then(|k| k.iter().copied().filter(|p| !helper(*p)).max()) else { break };
        cur = next;
        chain.push(cur);
    }
    chain
}

pub(crate) fn cwd(pid: i64) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// Working directory of the newest leaf process below `pid` (the shell, or what runs in it).
fn leaf_cwd(pid: i64) -> Option<PathBuf> {
    leaf(&children(), pid).into_iter().rev().find_map(cwd).filter(|d| d.is_dir())
}

/// App ids that are terminals besides [`TERMINALS`] (other spellings, TUI apps started as `TUI.<name>`).
const TERMINAL_CLASS: &str = r"(Alacritty|kitty|com.mitchellh.ghostty|foot|org\.codeberg\.dnkl\.foot|wezterm|TUI\..*)";

/// Whether a window is a terminal for universal copy and paste (clipboard.key): the first enabled `[[window_rule]]`
/// that matches it and sets `terminal` decides, else the terminals luneo knows by app_id.
pub fn has_terminal_tag(app_id: &str, title: &str, rules: &[luneo_wmconf::WindowRule]) -> bool {
    if let Some(t) = rules.iter().filter(|r| r.applies(app_id, title)).find_map(|r| r.terminal) {
        return t;
    }
    regex_lite::Regex::new(&format!("^(?:{TERMINAL_CLASS})$")).is_ok_and(|r| r.is_match(app_id)) || is_terminal(app_id)
}

pub fn is_terminal(class: &str) -> bool {
    TERMINALS.contains(&class.to_lowercase().as_str())
}

/// What a terminal window is working on (M11b, B-012): "Claude Code · <dir>" when a Claude Code
/// session runs anywhere below it, else the directory of the newest process in it. `kids` from
/// `children()` (read once per refresh).
pub fn identity(kids: &HashMap<i64, Vec<i64>>, pid: i64) -> Option<String> {
    let short = |d: &std::path::Path| {
        let s = d.to_string_lossy().to_string();
        match std::env::var("HOME") {
            Ok(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
            _ => s,
        }
    };
    let mut stack = vec![(pid, 0)];
    while let Some((p, depth)) = stack.pop() {
        if p != pid && comm(p) == "claude" {
            return cwd(p).map(|d| format!("Claude Code · {}", short(&d)));
        }
        if depth < 12 {
            stack.extend(kids.get(&p).into_iter().flatten().map(|k| (*k, depth + 1)));
        }
    }
    leaf(kids, pid).into_iter().rev().find_map(cwd).filter(|d| d.is_dir()).map(|d| short(&d))
}

/// The focused terminal's directory, if a terminal has the focus.
pub fn focused_dir(app: &App) -> Option<PathBuf> {
    let st = &app.core.wm;
    let w = st.windows.iter().find(|w| w.id == st.focus.0 && w.pid > 0 && is_terminal(&w.app_id))?;
    leaf_cwd(w.pid as i64)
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
/// `new_if_focused`: None when that window has the focus already (the caller starts another).
pub fn focus_existing(app: &mut App, matches: impl Fn(&App, &str) -> bool, new_if_focused: bool, dry: bool) -> Result<Option<Done>, String> {
    // By app_id (X11: class); focusing a minimized window brings it back.
    let st = &app.core.wm;
    let Some(w) = crate::wmc::recent_window(st, |id| matches(app, id)) else { return Ok(None) };
    if new_if_focused && st.focus.0 == w.id {
        return Ok(None);
    }
    let label = format!("{} \"{}\"", w.app_id, w.title);
    let (id, minimized) = (w.id, w.minimized);
    if !dry {
        crate::wmc::focus_window_for(app, id);
    }
    Ok(Some(if minimized { Done::Restored(label) } else { Done::Focused(label) }))
}

/// Focuses (or restores) the most recent window whose class matches `focus`, else starts
/// `command`, in the focused terminal's directory when `here` is set.
pub fn run(app: &mut App, command: &str, focus: Option<&str>, here: bool, dry: bool) -> Result<Done, String> {
    if let Some(pat) = focus {
        let re = regex_lite::Regex::new(pat).map_err(|e| format!("focus pattern: {e}"))?;
        if let Some(done) = focus_existing(app, |_, class| re.is_match(class), false, dry)? {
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
    #[test]
    fn terminal_tag_classes() {
        for c in ["kitty", "foot", "org.codeberg.dnkl.foot", "wezterm", "TUI.btop", "Alacritty"] {
            assert!(has_terminal_tag(c, "", &[]), "{c}");
        }
        for c in ["firefox", "TUI", "my-kitty", "footprint"] {
            assert!(!has_terminal_tag(c, "", &[]), "{c}");
        }
    }

    #[test]
    fn window_rules_add_or_take_the_tag() {
        let rules = |s: &str| luneo_wmconf::parse(s).unwrap().window_rules;
        let add = rules("[[window_rule]]\nname = 'mine'\nterminal = true\nmatch = { app_id = 'my-term.*' }");
        assert!(has_terminal_tag("my-term-2", "", &add));
        assert!(has_terminal_tag("kitty", "", &add), "the known ones stay");
        assert!(!has_terminal_tag("firefox", "", &add));
        let off = rules("[[window_rule]]\nname = 'no'\nterminal = false\nmatch = { app_id = 'TUI\\..*' }");
        assert!(!has_terminal_tag("TUI.btop", "", &off));
        assert!(has_terminal_tag("kitty", "", &off));
        let disabled = rules("[[window_rule]]\nname = 'mine'\nenabled = false\nterminal = true\nmatch = { app_id = 'my-term' }");
        assert!(!has_terminal_tag("my-term", "", &disabled));
    }

    use super::*;

    #[test]
    fn leaf_cwd_follows_newest_child() {
        let mut child = crate::spawn::command("sh").arg("-c").arg("cd /tmp && sleep 5").spawn().unwrap();
        // The shell needs a moment to cd and start sleep: poll (bounded) instead of one fixed wait.
        let want = Some(std::path::PathBuf::from("/tmp"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut d = leaf_cwd(std::process::id() as i64);
        while d != want && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            d = leaf_cwd(std::process::id() as i64);
        }
        child.kill().ok();
        child.wait().ok();
        assert_eq!(d, want);
    }
}
