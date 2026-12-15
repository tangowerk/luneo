//! Island places the user chose on the map, kept by island name in
//! `$XDG_STATE_HOME/luneo/wm-islands.tsv` (name, x, y of its middle in the world; one per line).

use std::collections::HashMap;
use std::path::PathBuf;

fn path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("luneo/wm-islands.tsv"))
}

pub fn parse(text: &str) -> HashMap<String, (f64, f64)> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (name, x, y) = (f.next()?, f.next()?.parse().ok()?, f.next()?.parse().ok()?);
            (!name.is_empty()).then(|| (name.to_string(), (x, y)))
        })
        .collect()
}

pub fn load() -> HashMap<String, (f64, f64)> {
    path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| parse(&t)).unwrap_or_default()
}

pub fn save(places: &HashMap<String, (f64, f64)>) {
    let Some(p) = path() else { return };
    let mut names: Vec<&String> = places.keys().collect();
    names.sort();
    let text: String = names
        .into_iter()
        .filter(|n| !n.contains(['\t', '\n']))
        .map(|n| format!("{n}\t{:.0}\t{:.0}\n", places[n].0, places[n].1))
        .collect();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("tsv.tmp");
    if std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &p)).is_err() {
        eprintln!("luneo-wm: cannot write {}", p.display());
    }
}

/// Island homes (SPEC 2026-12-15): the monitor each named island belongs to, by island name, in
/// `$XDG_STATE_HOME/luneo/wm-homes.tsv` (name, monitor key; one per line). None: no file yet
/// (the first session with monitor strips).
fn homes_path() -> Option<PathBuf> {
    path().map(|p| p.with_file_name("wm-homes.tsv"))
}

pub fn parse_homes(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let (name, key) = l.split_once('\t')?;
            (!name.is_empty() && !key.is_empty()).then(|| (name.to_string(), key.to_string()))
        })
        .collect()
}

pub fn load_homes() -> Option<HashMap<String, String>> {
    homes_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| parse_homes(&t))
}

pub fn save_homes(homes: &HashMap<String, String>) {
    let Some(p) = homes_path() else { return };
    let mut names: Vec<&String> = homes.keys().collect();
    names.sort();
    let text: String = names
        .into_iter()
        .filter(|n| !n.contains(['\t', '\n']) && !homes[*n].contains(['\t', '\n']))
        .map(|n| format!("{n}\t{}\n", homes[n]))
        .collect();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("tsv.tmp");
    if std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &p)).is_err() {
        eprintln!("luneo-wm: cannot write {}", p.display());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trip_lines() {
        let m = super::parse("luneo\t100\t-20\nbad line\n\t1\t2\nx\t3\t4\n");
        assert_eq!(m.len(), 2);
        assert_eq!(m["luneo"], (100.0, -20.0));
    }

    #[test]
    fn homes_round_trip() {
        let m = super::parse_homes("~/projects/luneo\tdesc:Maker Model 123\nbad\n\tx\n");
        assert_eq!(m.len(), 1);
        assert_eq!(m["~/projects/luneo"], "desc:Maker Model 123");
    }
}
