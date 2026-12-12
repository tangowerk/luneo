//! Islands (B-128, KC 2026-12-12, mockups/canvas, docs/b127-islands-spike.md): with
//! `[desktop] islands` every workspace is an island, its tiled windows a strip
//! (`lua:luneo-strip`, assets/hypr/strip.lua): the focused window 16:9 in the middle, the
//! neighbours peeking in. Super+←/→ walk the strip, Super+Shift+←/→ move a window in it,
//! Super+↑/↓ go to the previous / next island of the monitor (Super+1…9 stay the island numbers).
//!
//! An island is named after its project: the folder under ~/projects its terminals (and Claude
//! Code sessions) work in. A new window whose project has an island elsewhere on its monitor goes
//! there; a project with no island yet gets a new one when the current island belongs to another
//! project.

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
        g.insert("layout".into(), Value::String("lua:luneo-strip".into()));
    }
    let binds = user.entry("bind").or_insert_with(|| Value::Array(Vec::new()));
    let Some(list) = binds.as_array_mut() else { return };
    let taken: Vec<String> =
        list.iter().filter_map(|b| b.get("keys").and_then(Value::as_str)).map(crate::hyprconf::norm_keys).collect();
    let strip = |k: &str, v: i64| {
        let mut a = Table::new();
        a.insert(k.into(), Value::Integer(v));
        a
    };
    let ws = |w: &str| {
        let mut a = Table::new();
        a.insert("workspace".into(), Value::String(w.into()));
        a
    };
    // Flights go through luneod (its overlay); without them Hyprland switches directly.
    let fly = app.core.config.desktop.island_flights;
    let mut ours: Vec<(String, String, Bind)> = vec![
        ("SUPER + LEFT".into(), "Island: window to the left".into(), Bind::Dsp("luneo_strip", strip("step", -1))),
        ("SUPER + RIGHT".into(), "Island: window to the right".into(), Bind::Dsp("luneo_strip", strip("step", 1))),
        ("SUPER + SHIFT + LEFT".into(), "Island: move window left".into(), Bind::Dsp("luneo_strip", strip("move", -1))),
        ("SUPER + SHIFT + RIGHT".into(), "Island: move window right".into(), Bind::Dsp("luneo_strip", strip("move", 1))),
        ("SUPER + code:49".into(), "Island map".into(), Bind::Luneo("run island.map".into())),
    ];
    if fly {
        ours.push(("SUPER + UP".into(), "Previous island".into(), Bind::Luneo("run island.go to=prev".into())));
        ours.push(("SUPER + DOWN".into(), "Next island".into(), Bind::Luneo("run island.go to=next".into())));
        for n in 1..=10 {
            let key = if n == 10 { "0".to_string() } else { n.to_string() };
            ours.push((format!("SUPER + code:{}", n + 9), format!("Island {key}"), Bind::Luneo(format!("run island.go to={key}"))));
        }
    } else {
        ours.push(("SUPER + UP".into(), "Previous island".into(), Bind::Dsp("focus", ws("m-1"))));
        ours.push(("SUPER + DOWN".into(), "Next island".into(), Bind::Dsp("focus", ws("m+1"))));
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
    let Some(h) = app.core.hypr.as_ref().filter(|h| h.connected) else { return };
    let Ok(clients) = h.clients() else { return };
    let Some(c) = clients.iter().find(|c| c.address == addr) else { return };
    if c.floating || c.pid <= 0 || c.workspace.id <= 0 || !crate::launch::is_terminal(&c.class) {
        return;
    }
    let kids = crate::launch::children();
    let Some(proj) = crate::launch::identity(&kids, c.pid).as_deref().and_then(project) else { return };
    let mon = c.monitor;
    // Island names of the workspaces on this monitor, from their other terminals.
    let mut idents: HashMap<i64, Vec<String>> = HashMap::new();
    for o in clients.iter().filter(|o| o.address != addr && o.monitor == mon && o.workspace.id > 0 && o.pid > 0) {
        if crate::launch::is_terminal(&o.class)
            && let Some(i) = crate::launch::identity(&kids, o.pid)
        {
            idents.entry(o.workspace.id).or_default().push(i);
        }
    }
    let here = idents.get(&c.workspace.id).and_then(|v| name(v.iter().map(String::as_str)));
    if here.as_deref() == Some(proj.as_str()) {
        return;
    }
    let mut target = idents.iter().filter(|(_, v)| name(v.iter().map(String::as_str)).as_deref() == Some(proj.as_str())).map(|(id, _)| *id).min();
    if target.is_none() && here.is_some() {
        // The current island is another project's: this one gets a new island.
        let monitor = h.model.monitors.iter().find(|m| m.id == mon).map(|m| m.name.clone());
        target = monitor.and_then(|m| crate::wsmap::free_id(app, &m));
    }
    let Some(id) = target else { return };
    if id == c.workspace.id {
        return;
    }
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
