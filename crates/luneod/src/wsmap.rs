//! Workspaces per monitor (M12f, SPEC 2026-12-05): the ten workspaces 1–10 (10 is the 0 key) are
//! split across the monitors. Each has an owner monitor: from `[[desktop.workspaces]]` when every
//! connected monitor has an entry, else an even split left to right. luneod gives Hyprland a
//! runtime workspace rule per workspace (so new ones open on their owner) and, when monitors come
//! or go or the config reloads, moves workspaces back to their owners and puts every monitor on a
//! workspace of its own. Workspaces whose owner is unplugged stay where Hyprland put them.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use toml::{Table, Value};

use crate::app::App;
use crate::config::WsAssign;
use crate::hypr::Monitor;

pub const COUNT: usize = 10;

/// Monitors that show workspaces: not mirrors, not luneo's test monitors; left to right.
pub fn monitors(app: &App) -> Vec<Monitor> {
    let Some(h) = &app.core.hypr else { return Vec::new() };
    let mut m: Vec<Monitor> = h
        .model
        .monitors
        .iter()
        .filter(|m| (m.mirror_of.is_empty() || m.mirror_of == "none") && !crate::capture::testmon::is_test(&m.name))
        .cloned()
        .collect();
    m.sort_by_key(|m| (m.x, m.y));
    m
}

/// Owner (index into `mons`) of each workspace 1–10, and whether it comes from the configuration.
pub fn owners(cfg: &[WsAssign], mons: &[(String, String)]) -> ([Option<usize>; COUNT], bool) {
    let mut own = [None; COUNT];
    let entry = |name: &str, desc: &str| cfg.iter().find(|a| crate::monitors::rule_matches(&a.monitor, name, desc));
    if !cfg.is_empty() && !mons.is_empty() && mons.iter().all(|(n, d)| entry(n, d).is_some()) {
        for (i, (n, d)) in mons.iter().enumerate() {
            for &ws in entry(n, d).map(|a| a.workspaces.as_slice()).unwrap_or_default() {
                if (1..=COUNT as i64).contains(&ws) && own[ws as usize - 1].is_none() {
                    own[ws as usize - 1] = Some(i);
                }
            }
        }
        return (own, true);
    }
    split(mons.len(), &mut own);
    (own, false)
}

/// Even split: 2 monitors 5/5, 3 monitors 4/3/3.
fn split(n: usize, own: &mut [Option<usize>; COUNT]) {
    if n == 0 {
        return;
    }
    let (base, extra) = (COUNT / n, COUNT % n);
    let mut ws = 0;
    for i in 0..n {
        for _ in 0..base + usize::from(i < extra) {
            if ws < COUNT {
                own[ws] = Some(i);
                ws += 1;
            }
        }
    }
}

fn pairs(mons: &[Monitor]) -> Vec<(String, String)> {
    mons.iter().map(|m| (m.name.clone(), m.description.clone())).collect()
}

/// Current owners by connector name.
pub fn current(app: &App) -> (Vec<Monitor>, [Option<usize>; COUNT], bool) {
    let mons = monitors(app);
    let (own, explicit) = owners(&app.core.config.desktop.workspaces, &pairs(&mons));
    (mons, own, explicit)
}

/// The workspace rule the user set for `ws` in `[hypr]` (merged with luneo's defaults), if any.
fn user_rule(app: &App, ws: usize) -> Table {
    let cfg = crate::hyprconf::merged(&app.core.config.hypr).unwrap_or_default();
    crate::hyprconf::list(cfg.get("workspace_rule").unwrap_or(&Value::Array(Vec::new())))
        .into_iter()
        .find(|r| match r.get("workspace") {
            Some(Value::String(s)) => s.trim() == ws.to_string(),
            Some(Value::Integer(i)) => *i == ws as i64,
            _ => false,
        })
        .unwrap_or_default()
}

/// Runtime rules: workspace → owner monitor (only sent when they change; a reload drops them).
fn apply_rules(app: &mut App, mons: &[Monitor], own: &[Option<usize>; COUNT]) {
    let mut lua = String::new();
    for (i, o) in own.iter().enumerate() {
        let Some(o) = o else { continue };
        let mut r = user_rule(app, i + 1);
        r.insert("workspace".into(), Value::String((i + 1).to_string()));
        r.insert("monitor".into(), Value::String(mons[*o].name.clone()));
        lua.push_str(&format!("hl.workspace_rule({})\n", crate::hyprconf::lua_inline(&r)));
    }
    if lua.is_empty() || app.core.wsmap_rules.as_deref() == Some(lua.as_str()) {
        return;
    }
    let Some(h) = &app.core.hypr else { return };
    match h.request(&format!("eval {lua}")) {
        Ok(r) if r.trim() == "ok" => app.core.wsmap_rules = Some(lua),
        Ok(r) | Err(r) => eprintln!("luneod: workspace rules: {}", r.trim()),
    }
}

/// After monitors changed, the config reloaded or luneod started.
pub fn reconcile(app: &mut App, reloaded: bool) {
    if reloaded {
        app.core.wsmap_rules = None;
    }
    let (mons, own, _) = current(app);
    if mons.is_empty() {
        return;
    }
    apply_rules(app, &mons, &own);
    let Some(h) = &app.core.hypr else { return };
    let mut moved = false;
    for w in &h.model.workspaces {
        if !(1..=COUNT as i64).contains(&w.id) {
            continue;
        }
        let Some(o) = own[w.id as usize - 1] else { continue };
        if w.monitor != mons[o].name {
            let lua = format!(
                "hl.dsp.workspace.move({{ workspace = \"{}\", monitor = {} }})",
                w.id,
                crate::hypr::lua_str(&mons[o].name)
            );
            if let Err(e) = h.dispatch(&lua) {
                eprintln!("luneod: workspace {} home: {e}", w.id);
            }
            moved = true;
        }
    }
    // Hyprland fills a monitor that lost its visible workspace with any one: settle once the
    // moves have landed.
    let delay = if moved { Duration::from_millis(120) } else { Duration::ZERO };
    let _ = app.handle().insert_source(Timer::from_duration(delay), |_, _, app: &mut App| {
        settle(app);
        TimeoutAction::Drop
    });
}

#[derive(serde::Deserialize)]
struct Active {
    #[serde(default)]
    address: String,
}

/// Puts every monitor that shows a workspace of another connected monitor, or a number outside
/// 1–10, on one of its own; then gives focus back.
fn settle(app: &mut App) {
    let Some(h) = &app.core.hypr else { return };
    let (Ok(mons_now), Ok(wss)) = (h.query::<Vec<Monitor>>("monitors"), h.query::<Vec<crate::hypr::Workspace>>("workspaces")) else {
        return;
    };
    let focused_mon = mons_now.iter().find(|m| m.focused).map(|m| m.name.clone());
    let focused_win = h.query::<Active>("activewindow").ok().map(|a| a.address).filter(|a| !a.is_empty());
    let (mons, own, _) = current(app);
    let mut lua = Vec::new();
    for m in mons_now.iter() {
        let Some(i) = mons.iter().position(|x| x.name == m.name) else { continue };
        let a = m.active_workspace.id;
        if a < 1 {
            continue;
        }
        let mine = (1..=COUNT as i64).contains(&a) && own[a as usize - 1] == Some(i);
        // A guest (its owner unplugged) with windows stays in view.
        let foreign = if (1..=COUNT as i64).contains(&a) { own[a as usize - 1].is_some() } else { true };
        let windows = wss.iter().find(|w| w.id == a).map_or(0, |w| w.windows);
        if mine || (!foreign && windows > 0) || (a > COUNT as i64 && windows > 0) {
            continue;
        }
        // Lowest own workspace already on it, else its first.
        let own_ids: Vec<i64> = (0..COUNT).filter(|w| own[*w] == Some(i)).map(|w| w as i64 + 1).collect();
        let Some(&first) = own_ids.first() else { continue };
        let target = own_ids.iter().copied().find(|id| wss.iter().any(|w| w.id == *id && w.monitor == m.name)).unwrap_or(first);
        lua.push(format!("hl.dsp.focus({{ monitor = {} }})", crate::hypr::lua_str(&m.name)));
        lua.push(format!("hl.dsp.focus({{ workspace = \"{target}\" }})"));
    }
    if lua.is_empty() {
        return;
    }
    match (&focused_win, &focused_mon) {
        (Some(w), _) => lua.push(format!("hl.dsp.focus({{ window = \"address:{w}\" }})")),
        (None, Some(m)) => lua.push(format!("hl.dsp.focus({{ monitor = {} }})", crate::hypr::lua_str(m))),
        _ => {}
    }
    for l in lua {
        if let Err(e) = h.dispatch(&l) {
            eprintln!("luneod: settle workspaces: {e}");
        }
    }
}

/// Text for a monitor's workspaces: "1–5", "6–9 · 0", "1 3 5".
pub fn label(ids: &[i64]) -> String {
    let key = |i: i64| if i == 10 { "0".to_string() } else { i.to_string() };
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < ids.len() {
        let mut j = i;
        while j + 1 < ids.len() && ids[j + 1] == ids[j] + 1 && ids[j + 1] != 10 {
            j += 1;
        }
        out.push(if j > i + 1 { format!("{}–{}", key(ids[i]), key(ids[j])) } else if j == i + 1 { format!("{} {}", key(ids[i]), key(ids[j])) } else { key(ids[i]) });
        i = j + 1;
    }
    out.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(n: &str, d: &str) -> (String, String) {
        (n.into(), d.into())
    }

    #[test]
    fn even_split() {
        let (o, ex) = owners(&[], &[m("eDP-1", "a"), m("DP-2", "b")]);
        assert!(!ex);
        assert_eq!(o, [Some(0), Some(0), Some(0), Some(0), Some(0), Some(1), Some(1), Some(1), Some(1), Some(1)]);
        let (o, _) = owners(&[], &[m("A", ""), m("B", ""), m("C", "")]);
        assert_eq!(o.iter().filter(|x| **x == Some(0)).count(), 4);
        assert_eq!(o.iter().filter(|x| **x == Some(2)).count(), 3);
        let (o, _) = owners(&[], &[m("A", "")]);
        assert!(o.iter().all(|x| *x == Some(0)));
    }

    #[test]
    fn configured() {
        let cfg = vec![
            WsAssign { monitor: "eDP-1".into(), workspaces: vec![1, 2, 3, 4, 5] },
            WsAssign { monitor: "desc:Iiyama North America PL3481WQ".into(), workspaces: vec![6, 7, 8, 9, 10] },
        ];
        let both = [m("eDP-1", "BOE 0x0BCA"), m("DP-2", "Iiyama North America PL3481WQ 1234")];
        let (o, ex) = owners(&cfg, &both);
        assert!(ex);
        assert_eq!(o[0], Some(0));
        assert_eq!(o[9], Some(1));
        // External unplugged: its workspaces have no owner and stay where they are.
        let (o, ex) = owners(&cfg, &both[..1]);
        assert!(ex);
        assert_eq!(o[4], Some(0));
        assert_eq!(o[5], None);
        // An unknown third monitor: even split over all three.
        let (o, ex) = owners(&cfg, &[both[0].clone(), both[1].clone(), m("HDMI-A-1", "x")]);
        assert!(!ex);
        assert_eq!(o[9], Some(2));
    }

    #[test]
    fn labels() {
        assert_eq!(label(&[1, 2, 3, 4, 5]), "1–5");
        assert_eq!(label(&[6, 7, 8, 9, 10]), "6–9 · 0");
        assert_eq!(label(&[1, 3, 4]), "1 · 3 4");
    }
}
