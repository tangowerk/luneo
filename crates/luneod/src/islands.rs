//! Islands (B-128, B-131, KC 2026-12-12, mockups/islands2): luneo-wm lays windows out on
//! islands (crates/wm isles.rs); luneod names them and routes windows (crate::wmc).
//!
//! An island is a folder (B-159, crate::islandir): a new window goes to the island of the folder
//! it works in, else stays on the focused island.

use crate::app::App;

/// Size of a terminal character cell (logical px), measured on a coding agent's terminal (its
/// pty size against its window size); 9 × 18 (an 11 pt monospace font) until one is found.
pub fn cell(app: &App) -> (f32, f32) {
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

/// The key of island `id`: its place on its monitor's strip (Super+N on that monitor; luneo-wm
/// before v15: its number), "0" for the tenth, else the id.
pub fn key(app: &App, id: i64) -> String {
    let n = app.core.wm.islands.iter().find(|i| i.id as i64 == id).map(|i| if i.slot > 0 { i.slot } else { i.index });
    match n {
        Some(10) => "0".into(),
        Some(n) => n.to_string(),
        None => id.to_string(),
    }
}

/// The `window.move` target for island key `slot` (1–10): that island of the active monitor
/// (SPEC 2026-12-15), else a new unnamed island (on the active monitor).
pub fn slot_target(app: &App, slot: i64) -> String {
    let st = &app.core.wm;
    let strips = st.islands.iter().any(|i| i.slot > 0);
    let found = if strips {
        st.islands.iter().find(|i| i.active && i.slot as i64 == slot)
    } else {
        st.islands.iter().find(|i| i.index as i64 == slot)
    };
    match found {
        Some(i) => i.id.to_string(),
        None => format!("#{slot}"),
    }
}
