//! Islands (B-128, B-131, KC 2026-12-12, mockups/islands2): with `[desktop] islands` every
//! workspace is an island. Its tiled windows lie loosely on it (`lua:luneo-isle`,
//! assets/hypr/isle.lua), all of one size: a terminal of `island_size` characters. The focused
//! window stands in the middle; Super+arrows fly to the nearest window in that direction,
//! Super+Shift+arrows move the focused window there, Super+Tab / Super+Shift+Tab go to the next /
//! previous island of the monitor (Super+1…9 stay the island numbers).
//!
//! An island is named after its project: the folder under ~/projects its terminals (and Claude
//! Code sessions) work in. A new window whose project has an island elsewhere on its monitor goes
//! there; a project with no island yet gets a new one when the current island belongs to another
//! project. Any other window opened from a window (its process, or an agent's start through luneo)
//! joins that window's island (crate::islelinks).

use std::collections::HashMap;
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use toml::{Table, Value};

use crate::app::App;

/// How long after a window opened its shell has settled in its directory.
const SETTLE: Duration = Duration::from_millis(400);

pub fn on(app: &App) -> bool {
    app.core.config.desktop.islands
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

enum Bind {
    Dsp(&'static str, Table),
    Luneo(String),
}

/// Layout and keys for islands in the generated Hyprland config (user binds on the same keys win).
pub fn hypr_overrides(app: &App, user: &mut Table) {
    if !on(app) {
        return;
    }
    let general = user.entry("general").or_insert_with(|| Value::Table(Table::new()));
    if let Some(g) = general.as_table_mut() {
        g.insert("layout".into(), Value::String("lua:luneo-isle".into()));
    }
    let binds = user.entry("bind").or_insert_with(|| Value::Array(Vec::new()));
    let Some(list) = binds.as_array_mut() else { return };
    let taken: Vec<String> =
        list.iter().filter_map(|b| b.get("keys").and_then(Value::as_str)).map(crate::hyprconf::norm_keys).collect();
    let isle = |k: &str, v: &str| {
        let mut a = Table::new();
        a.insert(k.into(), Value::String(v.into()));
        a
    };
    let ws = |w: &str| {
        let mut a = Table::new();
        a.insert("workspace".into(), Value::String(w.into()));
        a
    };
    // Flights go through luneod (its overlay); without them Hyprland moves directly.
    let fly = app.core.config.desktop.island_flights;
    let mut ours: Vec<(String, String, Bind)> = Vec::new();
    for (key, d, name) in [("LEFT", "l", "left"), ("RIGHT", "r", "right"), ("UP", "u", "up"), ("DOWN", "d", "down")] {
        let walk = if fly { Bind::Luneo(format!("run island.go to={d}")) } else { Bind::Dsp("luneo_isle", isle("dir", d)) };
        ours.push((format!("SUPER + {key}"), format!("Island: window {name}"), walk));
        ours.push((format!("SUPER + SHIFT + {key}"), format!("Island: move window {name}"), Bind::Dsp("luneo_isle", isle("swap", d))));
    }
    ours.push(("SUPER + code:49".into(), "Island map".into(), Bind::Luneo("run island.map".into())));
    if fly {
        ours.push(("SUPER + TAB".into(), "Next island".into(), Bind::Luneo("run island.go to=next".into())));
        ours.push(("SUPER + SHIFT + TAB".into(), "Previous island".into(), Bind::Luneo("run island.go to=prev".into())));
        for n in 1..=10 {
            let key = if n == 10 { "0".to_string() } else { n.to_string() };
            ours.push((format!("SUPER + code:{}", n + 9), format!("Island {key}"), Bind::Luneo(format!("run island.go to={key}"))));
        }
    } else {
        ours.push(("SUPER + TAB".into(), "Next island".into(), Bind::Dsp("focus", ws("m+1"))));
        ours.push(("SUPER + SHIFT + TAB".into(), "Previous island".into(), Bind::Dsp("focus", ws("m-1"))));
    }
    for (keys, desc, what) in ours {
        if taken.contains(&crate::hyprconf::norm_keys(&keys)) {
            continue;
        }
        let mut b = Table::new();
        b.insert("keys".into(), Value::String(keys));
        b.insert("desc".into(), Value::String(desc));
        match what {
            Bind::Dsp(d, args) => {
                b.insert("dsp".into(), Value::String(d.into()));
                b.insert("args".into(), Value::Table(args));
            }
            Bind::Luneo(cmd) => {
                b.insert("luneo".into(), Value::String(cmd));
            }
        }
        list.push(Value::Table(b));
    }
}

/// Size of a terminal character cell (logical px), measured on a coding agent's terminal (its
/// pty size against its window size); 9 × 18 (an 11 pt monospace font) until one is found.
pub fn cell(app: &App) -> (f32, f32) {
    let on_wm = crate::wmc::on(app);
    if app.core.hypr.is_none() && !on_wm {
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
        let scale = if on_wm {
            // The output whose camera shows the window's middle (world coordinates); a window no
            // camera shows has no known scale: skip it rather than guess 1.0.
            let out = crate::wmc::output_at(&app.core.wm, c.at.0 + c.size.0 / 2, c.at.1 + c.size.1 / 2);
            let Some(scale) = out.and_then(|o| app.known_output_scale(&o)) else { continue };
            scale.max(0.5)
        } else {
            let mons = app.core.hypr.as_ref().map(|h| h.model.monitors.as_slice()).unwrap_or_default();
            mons.iter().find(|m| m.name == c.output).map_or(1.0, |m| m.scale.max(0.5) as f32)
        };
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

/// The size last sent (w, h).
static SENT: std::sync::Mutex<(i64, i64)> = std::sync::Mutex::new((0, 0));

/// Tells the island layout its window size (logical px, borders and gaps included); `force`
/// after a config reload.
pub fn send_size(app: &App, force: bool) {
    if !on(app) {
        return;
    }
    let (cw, ch) = cell(app);
    let [cols, rows] = app.core.config.desktop.island_size;
    let (w, h) = ((cols.clamp(40, 400) as f32 * cw).round() as i64 + 24, (rows.clamp(10, 200) as f32 * ch).round() as i64 + 24);
    let lua = format!("LUNEO_ISLE = LUNEO_ISLE or {{}}; LUNEO_ISLE.size = {{ w = {w}, h = {h} }}");
    let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
    // A few pixels are measuring noise (another agent's terminal, rounding): keep the windows.
    if !force && (sent.0 - w).abs() <= 4 && (sent.1 - h).abs() <= 4 {
        return;
    }
    let Some(hy) = app.core.hypr.as_ref() else { return };
    match hy.request(&format!("eval {lua}")) {
        Ok(r) if r.trim() == "ok" => {
            *sent = (w, h);
            eprintln!("luneod: island size {w}x{h}");
            let _ = hy.request("eval if LUNEO_ISLE and LUNEO_ISLE.center then LUNEO_ISLE.center() end");
        }
        Ok(r) | Err(r) => eprintln!("luneod: island size: {}", r.trim()),
    }
}

/// A window opened (`openwindow` event): once its shell settled, send it to its project's island.
pub fn window_opened(app: &mut App, data: &str) {
    if !on(app) {
        return;
    }
    let addr = format!("0x{}", data.split(',').next().unwrap_or("").trim_start_matches("0x"));
    let _ = app.handle().insert_source(Timer::from_duration(SETTLE), move |_, _, app: &mut App| {
        route(app, &addr);
        TimeoutAction::Drop
    });
}

fn route(app: &mut App, addr: &str) {
    let Some(clients) = app.core.hypr.as_ref().filter(|h| h.connected).and_then(|h| h.clients().ok()) else { return };
    let Some(c) = clients.iter().find(|c| c.address == addr) else { return };
    // Test windows on a test monitor (LUNEO-TEST-*: guests, the MCP test monitor) stay there,
    // even when their program lies in a project (luneo-wm from target/ went to the luneo island).
    let test_mon = app.core.hypr.as_ref().is_some_and(|h| {
        h.model.monitors.iter().any(|m| m.name == c.output && m.name.starts_with("LUNEO-TEST"))
    });
    if test_mon {
        return;
    }
    // Where it came from (a line to that window, crate::islelinks).
    let from = crate::islelinks::opened(app, &clients, addr);
    if c.pid <= 0 || c.place.id().is_none_or(|i| i <= 0) {
        return;
    }
    if c.floating || !crate::launch::is_terminal(&c.class) {
        // A window opened from another one joins that window's island.
        let ws = from.and_then(|f| clients.iter().find(|o| o.address == f)).and_then(|o| o.place.id()).filter(|&w| w > 0 && Some(w) != c.place.id());
        if let Some(id) = ws {
            move_to(app, addr, id);
        }
        crate::islecanvas::changed(app);
        return;
    }
    crate::islecanvas::changed(app);
    let kids = crate::launch::children();
    let Some(proj) = crate::launch::identity(&kids, c.pid).as_deref().and_then(project) else { return };
    let mon = c.monitor;
    // Island names of the workspaces on this monitor, from their other terminals.
    let mut idents: HashMap<i64, Vec<String>> = HashMap::new();
    for o in clients.iter().filter(|o| o.address != addr && o.monitor == mon && o.place.id().is_some_and(|i| i > 0) && o.pid > 0) {
        if crate::launch::is_terminal(&o.class)
            && let Some(i) = crate::launch::identity(&kids, o.pid)
        {
            idents.entry(o.place.id().unwrap_or_default()).or_default().push(i);
        }
    }
    let here = idents.get(&c.place.id().unwrap_or_default()).and_then(|v| name(v.iter().map(String::as_str)));
    if here.as_deref() == Some(proj.as_str()) {
        return;
    }
    let mut target = idents.iter().filter(|(_, v)| name(v.iter().map(String::as_str)).as_deref() == Some(proj.as_str())).map(|(id, _)| *id).min();
    if target.is_none() && here.is_some() {
        // The current island is another project's: this one gets a new island.
        let monitor = app.core.hypr.as_ref().and_then(|h| h.model.monitors.iter().find(|m| m.id == mon).map(|m| m.name.clone()));
        target = monitor.and_then(|m| crate::wsmap::free_id(app, &m));
    }
    let Some(id) = target else { return };
    if Some(id) == c.place.id() {
        return;
    }
    move_to(app, addr, id);
}

fn move_to(app: &App, addr: &str, id: i64) {
    let lua = format!("hl.dsp.window.move({{ workspace = \"{id}\", follow = true, window = \"address:{addr}\" }})");
    if let Some(h) = app.core.hypr.as_ref()
        && let Err(e) = h.dispatch(&lua)
    {
        eprintln!("luneod: islands: {e}");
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
