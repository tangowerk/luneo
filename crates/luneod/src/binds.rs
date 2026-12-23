//! luneo's key binds (W9-0, docs/w9-inventory.md seam 2/3): the defaults (`assets/binds.toml`,
//! compiled in) merged with the user's `[[bind]]` in luneo.toml. Read by luneo-wm's bind
//! registration (wmc/binds.rs), the key lookup, Setup → Keys and, until the cut, the generated
//! Hyprland config. `[[hypr.bind]]` (before W9) is still read until the pre-w9 migration moved it:
//! an entry there counts only on keys `[[bind]]` doesn't have.

use toml::{Table, Value};

use crate::app::App;

const DEFAULTS: &str = include_str!("../../../assets/binds.toml");

/// luneo's default binds, parsed once.
pub fn defaults() -> Result<&'static [Table], String> {
    static D: std::sync::OnceLock<Result<Vec<Table>, String>> = std::sync::OnceLock::new();
    D.get_or_init(|| {
        toml::from_str::<Table>(DEFAULTS).map_err(|e| format!("binds.toml: {e}")).map(|t| t.get("bind").map(list).unwrap_or_default())
    })
    .as_ref()
    .map(Vec::as_slice)
    .map_err(Clone::clone)
}

/// The tables of an array of tables (anything else: none).
pub fn list(v: &Value) -> Vec<Table> {
    v.as_array().map(|a| a.iter().filter_map(|e| e.as_table().cloned()).collect()).unwrap_or_default()
}

/// "super+ shift + w" → "SHIFT + SUPER + W" (modifier order and case don't matter).
pub fn norm_keys(k: &str) -> String {
    let mut parts: Vec<String> = k.split('+').map(|p| p.trim().to_uppercase()).filter(|p| !p.is_empty()).collect();
    let key = parts.pop().unwrap_or_default();
    parts.sort();
    parts.push(key);
    parts.join(" + ")
}

fn norm(t: &Table) -> Option<String> {
    t.get("keys").and_then(Value::as_str).map(norm_keys)
}

/// The `luneo` CLI next to this luneod (installed: ~/.local/bin or /usr/bin; dev: target/…).
pub fn luneo_bin() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("luneo")))
        .filter(|p| p.is_file())
        .map_or_else(|| "luneo".into(), |p| p.to_string_lossy().into_owned())
}

/// The user's entries: `[[bind]]`, then `[[hypr.bind]]` on keys `[[bind]]` doesn't name.
pub fn user(cfg: &crate::config::Config) -> Vec<Table> {
    let mut out = cfg.bind.clone();
    let taken: Vec<String> = out.iter().filter_map(norm).collect();
    let legacy = cfg.hypr.get("bind").map(list).unwrap_or_default();
    out.extend(legacy.into_iter().filter(|b| norm(b).is_none_or(|k| !taken.contains(&k))));
    out
}

/// `defaults` with `user` applied: user entries on keys K replace every default on K (in the
/// defaults' place order, user entries after them); `unbind = true` only removes.
pub fn merge(defaults: &[Table], user: &[Table]) -> Vec<Table> {
    let taken: Vec<String> = user.iter().filter_map(norm).collect();
    let mut out: Vec<Table> = defaults.iter().filter(|d| norm(d).is_none_or(|k| !taken.contains(&k))).cloned().collect();
    out.extend(user.iter().filter(|u| u.get("unbind").and_then(Value::as_bool) != Some(true)).cloned());
    out
}

/// The merged binds (luneo's defaults + the user's), and the defaults alone.
pub fn bind_lists(app: &App) -> Result<(Vec<Table>, Vec<Table>), String> {
    let mut defaults = defaults()?.to_vec();
    defaults.retain(|b| !b.get("luneo").and_then(Value::as_str).is_some_and(crate::optional::gone_command));
    defaults.extend(crate::optional::binds().cloned());
    let mut all = merge(&defaults, &user(&app.core.config));
    all.iter_mut().chain(defaults.iter_mut()).for_each(session_desc);
    Ok((all, defaults))
}

/// Default bind texts that name Hyprland say it neutrally on luneo-wm (shown in Setup → Keys and
/// the key lookup; the bind itself is unchanged).
fn session_desc(b: &mut Table) {
    if b.get("desc").and_then(Value::as_str) == Some("Leave Hyprland") {
        b.insert("desc".into(), "Leave session".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Table {
        s.parse().unwrap()
    }

    #[test]
    fn leave_text_is_neutral_on_wm() {
        let mut b: Table = toml::from_str("keys = \"SUPER + SHIFT + ESCAPE\"\ndesc = \"Leave Hyprland\"").unwrap();
        session_desc(&mut b);
        assert_eq!(b["desc"].as_str(), Some("Leave session"));
        let mut o: Table = toml::from_str("desc = \"Terminal\"").unwrap();
        session_desc(&mut o);
        assert_eq!(o["desc"].as_str(), Some("Terminal"));
    }

    #[test]
    fn defaults_parse() {
        let d = defaults().unwrap();
        assert!(d.len() > 50, "{}", d.len());
        assert!(d.iter().all(|b| b.get("keys").and_then(Value::as_str).is_some()));
        assert!(d.iter().any(|b| norm(b).as_deref() == Some("SUPER + RETURN")));
    }

    #[test]
    fn user_wins_and_unbind_removes() {
        let d = vec![t("keys = 'SUPER + W'\ndsp = 'window.close'"), t("keys = 'SUPER + Q'\nexec = 'x'"), t("keys = 'SUPER + E'\nexec = 'e'")];
        let u = vec![t("keys = 'super+w'\nexec = 'y'"), t("keys = 'SUPER + Q'\nunbind = true")];
        let m = merge(&d, &u);
        let keys: Vec<String> = m.iter().map(|b| format!("{}={}", b["keys"].as_str().unwrap(), b.get("exec").and_then(Value::as_str).unwrap_or("-"))).collect();
        assert_eq!(keys, ["SUPER + E=e", "super+w=y"]);
    }

    #[test]
    fn new_section_before_legacy() {
        let cfg = crate::config::Config::parse(
            "[[bind]]\nkeys = 'SUPER + W'\nexec = 'new'\n\n[[hypr.bind]]\nkeys = 'super + w'\nexec = 'old'\n\n[[hypr.bind]]\nkeys = 'SUPER + K'\nexec = 'k'\n",
        )
        .unwrap();
        let u = user(&cfg);
        let ex: Vec<&str> = u.iter().map(|b| b["exec"].as_str().unwrap()).collect();
        assert_eq!(ex, ["new", "k"]);
    }
}
