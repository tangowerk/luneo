//! Islands (B-128, B-131, KC 2026-12-12, mockups/islands2): luneo-wm lays windows out on
//! islands (crates/wm isles.rs); luneod names them and helps route windows.
//!
//! An island is named after its project: the folder under ~/projects its terminals (and Claude
//! Code sessions) work in (crate::wmc routes a new terminal to its project's island). Any other
//! window opened from a window (its process, or an agent's start through luneo) joins that
//! window's island (crate::islelinks).

use crate::app::App;

/// Islands are what luneo-wm does (`[desktop] islands` is a dead key since W9).
pub fn on(app: &App) -> bool {
    crate::wmc::on(app)
}

/// The project of a terminal identity ("~/projects/gw-case/src", "Claude Code · ~/projects/x"):
/// the folder right under ~/projects.
pub fn project(ident: &str) -> Option<String> {
    let dir = ident.rsplit(" · ").next().unwrap_or(ident);
    let rest = dir.strip_prefix("~/projects/")?;
    let p = rest.split('/').next().filter(|p| !p.is_empty())?;
    Some(p.to_string())
}

/// The name of an island from its windows' identities: the most common project (ties: the first).
pub fn name<'a>(idents: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut count: Vec<(String, usize)> = Vec::new();
    for p in idents.filter_map(project) {
        match count.iter_mut().find(|(q, _)| *q == p) {
            Some(e) => e.1 += 1,
            None => count.push((p, 1)),
        }
    }
    let best = count.iter().map(|(_, n)| *n).max()?;
    count.into_iter().find(|(_, n)| *n == best).map(|(p, _)| p)
}

/// Size of a terminal character cell (logical px), measured on a coding agent's terminal (its
/// pty size against its window size); 9 × 18 (an 11 pt monospace font) until one is found.
pub fn cell(app: &App) -> (f32, f32) {
    if !crate::wmc::on(app) {
        return (9.0, 18.0);
    }
    let clients = crate::wmc::any_clients(app);
    // The terminal's own cell size in pixels (kitty, foot … fill ws_xpixel): never derived from
    // the window, whose size the island layout itself sets (that fed back: every Super+arrow grew
    // the windows by their borders and the terminals reflowed).
    for s in &app.core.agents.list {
        let Some(c) = s.window.as_deref().and_then(|a| clients.iter().find(|c| c.address == a)) else { continue };
        let Some((cols, rows, xp, yp)) = pty_size(s.pid) else { continue };
        if cols < 20 || rows < 5 || xp == 0 || yp == 0 {
            continue;
        }
        // The output whose camera shows the window's middle (world coordinates); a window no
        // camera shows has no known scale: skip it rather than guess 1.0.
        let out = crate::wmc::output_at(&app.core.wm, c.at.0 + c.size.0 / 2, c.at.1 + c.size.1 / 2);
        let Some(scale) = out.and_then(|o| app.known_output_scale(&o)) else { continue };
        let scale = scale.max(0.5);
        let (cw, ch) = (xp as f32 / cols as f32 / scale, yp as f32 / rows as f32 / scale);
        if (4.0..30.0).contains(&cw) && (8.0..60.0).contains(&ch) {
            return (cw, ch);
        }
    }
    (9.0, 18.0)
}

/// Columns and rows of the terminal a process reads from.
fn pty_size(pid: i64) -> Option<(u16, u16, u16, u16)> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::fd::AsRawFd;
    let tty = std::fs::read_link(format!("/proc/{pid}/fd/0")).ok()?;
    if !tty.to_string_lossy().starts_with("/dev/pts/") {
        return None;
    }
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(&tty).ok()?;
    // SAFETY: TIOCGWINSZ fills a winsize we own.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::ioctl(f.as_raw_fd(), libc::TIOCGWINSZ, &mut ws) };
    (r == 0 && ws.ws_col > 0).then_some((ws.ws_col, ws.ws_row, ws.ws_xpixel, ws.ws_ypixel))
}

/// The key of island `id`: its number in world order ("0" for the tenth), else the id.
pub fn key(app: &App, id: i64) -> String {
    match app.core.wm.islands.iter().find(|i| i.id as i64 == id).map(|i| i.index) {
        Some(10) => "0".into(),
        Some(n) => n.to_string(),
        None => id.to_string(),
    }
}

/// The `window.move` target for island key `slot` (1–10): that island's id, else a new
/// unnamed island.
pub fn slot_target(app: &App, slot: i64) -> String {
    match app.core.wm.islands.iter().find(|i| i.index as i64 == slot) {
        Some(i) => i.id.to_string(),
        None => format!("#{slot}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_names() {
        assert_eq!(project("~/projects/gw-case/src").as_deref(), Some("gw-case"));
        assert_eq!(project("Claude Code · ~/projects/luneo").as_deref(), Some("luneo"));
        assert_eq!(project("~/projects"), None);
        assert_eq!(project("~"), None);
        assert_eq!(project("/tmp/x"), None);
        assert_eq!(name(["~/projects/a", "~/projects/b/x", "~/projects/b"].into_iter()).as_deref(), Some("b"));
        assert_eq!(name(["~", "/tmp"].into_iter()), None);
    }
}
