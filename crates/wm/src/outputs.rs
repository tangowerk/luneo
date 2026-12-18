//! Connected outputs as luneod sees them (luneo_wm_v1 v6, A-08): name, EDID description, every
//! mode and whether it is on, also for outputs without a wl_output (turned off). Backends hand
//! over the whole list whenever it may have changed (`set_all`); only changes go out.
//!
//! disable_output (luneod only) turns an output off for now: the backends treat it like
//! `[[output]] enabled = false` (`runtime_off`). Forgotten when the connector goes away and when
//! the client that set it disconnects; a config reload keeps it off.

use smithay::reexports::wayland_server::backend::ObjectId;

use crate::state::Wm;

#[derive(Clone, Debug, PartialEq)]
pub struct Known {
    pub name: String,
    pub description: String,
    pub modes: String,
    pub enabled: bool,
}

#[derive(Default)]
pub struct Outputs {
    pub known: Vec<Known>,
    /// Outputs to send again (changed or new).
    pub dirty: Vec<String>,
    /// Connectors gone since the last batch.
    pub removed: Vec<String>,
    /// Turned off by disable_output: connector and the luneo_wm_v1 object that asked (a client
    /// id isn't known any more when a system-library client goes away).
    off: Vec<(String, ObjectId)>,
}

impl Outputs {
    /// Turned off by disable_output.
    pub fn runtime_off(&self, name: &str) -> bool {
        self.off.iter().any(|(n, _)| n == name)
    }
}

/// Turned off by disable_output (a backend's view).
pub fn runtime_off_name(wm: &Wm, name: &str) -> bool {
    wm.outputs.runtime_off(name)
}

/// "WxH@mHz" for every mode, the preferred one first, each once.
pub fn modes_string(modes: impl IntoIterator<Item = (i32, i32, i32)>, preferred: Option<(i32, i32, i32)>) -> String {
    let mut out: Vec<(i32, i32, i32)> = preferred.into_iter().collect();
    for m in modes {
        if !out.contains(&m) {
            out.push(m);
        }
    }
    out.iter().map(|(w, h, r)| format!("{w}x{h}@{r}")).collect::<Vec<_>>().join(" ")
}

/// Every connected output now: changes are sent with the next batch, connectors that went away
/// as output_removed (and their runtime off is forgotten).
pub fn set_all(wm: &mut Wm, mut now: Vec<Known>) {
    // Network displays (B-183) aren't a backend's: they are added here, as they are now.
    now.retain(|k| !k.name.starts_with(crate::netout::PREFIX));
    now.extend(crate::netout::known(wm));
    let o = &mut wm.outputs;
    let gone: Vec<String> =
        o.known.iter().filter(|k| !now.iter().any(|n| n.name == k.name)).map(|k| k.name.clone()).collect();
    let changed: Vec<String> = now.iter().filter(|n| !o.known.contains(n)).map(|n| n.name.clone()).collect();
    if gone.is_empty() && changed.is_empty() {
        return;
    }
    for g in &gone {
        o.off.retain(|(n, _)| n != g);
        o.dirty.retain(|d| d != g);
        if !o.removed.contains(g) {
            o.removed.push(g.clone());
        }
    }
    for c in changed {
        o.removed.retain(|r| *r != c);
        if !o.dirty.contains(&c) {
            o.dirty.push(c);
        }
    }
    o.known = now;
    crate::proto::changed(wm);
}

/// disable_output from luneod: off (1) or back on (0) for now; unknown names are ignored.
pub fn disable(wm: &mut Wm, client: ObjectId, name: &str, state: u32) {
    if !wm.outputs.known.iter().any(|k| k.name == name) {
        eprintln!("luneo-wm: disable_output: no output {name:?}");
        return;
    }
    // Never all dark: an off that would leave no output on is refused, not kept for later.
    if state != 0 && !wm.outputs.known.iter().any(|k| k.name != name && k.enabled) {
        eprintln!("luneo-wm: disable_output {name}: no other output is on; refused");
        return;
    }
    let was = wm.outputs.runtime_off(name);
    wm.outputs.off.retain(|(n, _)| n != name);
    if state != 0 {
        wm.outputs.off.push((name.to_string(), client));
    }
    if was != (state != 0) {
        eprintln!("luneo-wm: output {name} {} by luneod", if state != 0 { "off" } else { "back on" });
        apply(wm);
    }
}

/// The client (its luneo_wm_v1) went away: outputs it turned off come back on.
pub fn client_gone(wm: &mut Wm, client: &ObjectId) {
    let before = wm.outputs.off.len();
    wm.outputs.off.retain(|(_, c)| c != client);
    if wm.outputs.off.len() != before {
        eprintln!("luneo-wm: the client that turned outputs off is gone: back on");
        apply(wm);
    }
}

/// Outputs on or off as config and runtime say (the backends read `runtime_off`).
fn apply(wm: &mut Wm) {
    crate::screens::config_changed(wm);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_preferred_first_without_duplicates() {
        let modes = [(1920, 1080, 60000), (2560, 1440, 59951), (1920, 1080, 60000), (1920, 1080, 50000)];
        assert_eq!(
            modes_string(modes, Some((2560, 1440, 59951))),
            "2560x1440@59951 1920x1080@60000 1920x1080@50000"
        );
        assert_eq!(modes_string([], None), "");
    }
}
