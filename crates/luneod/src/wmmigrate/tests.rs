use super::*;
use std::path::PathBuf;

/// The shape of KC's `[hypr]` (SPEC 2026-12-13 W8), with placeholder values.
const HYPR: &str = r#"# my config
[theme]
name = "ember" # keep this comment

[[hypr.monitor]]
output = "eDP-1"
mode = "1920x1200@60.00"
position = "1080x1440"
scale = 1.5

[[hypr.monitor]]
output = "desc:Example Corp Wide34 0000000000001"
mode = "3440x1440@120.00"
position = "0x0"
scale = 1

[[hypr.window_rule]]
name = "terminal-transparent"
enabled = false

[[hypr.window_rule]]
name = "apps-transparent"
enabled = false

[[hypr.window_rule]]
name = "localsend-transparent"
enabled = false

[[hypr.window_rule]]
name = "wow-fullscreen-ultrawide"
monitor = "desc:Example Corp Wide34 0000000000001"
fullscreen = true

[hypr.window_rule.match]
class = "^steam_app_battlenet$"
title = "^World of Warcraft$"

[hypr.general.gaps_in]
top = 3
right = 2
bottom = 2
left = 3

[hypr.general]
gaps_out = 5

[hypr.decoration]
rounding = 15
dim_modal = true

[hypr.animations]
workspace_wraparound = true

[hypr.motion]
workspaces = "fade"
style = "off"
windows = "fade"

[hypr.input]
kb_layout = "de"
"#;

fn run(text: &str, rec: &mut Record) -> Outcome {
    migrate(text, rec, "2026-12-14").unwrap()
}

#[test]
fn kc_shape() {
    let mut rec = Record::default();
    let out = run(HYPR, &mut rec);
    let new = out.text.clone().expect("written");
    if std::env::var_os("SHOW").is_some() {
        eprintln!("{new}\n{:#?}\n{:#?}", out.skipped, out.notes);
    }
    let c = luneo_wmconf::parse(&new).unwrap();
    assert_eq!(c.outputs.len(), 2);
    let e = &c.outputs[0];
    assert_eq!((e.name.as_str(), e.scale, e.position.map(|p| (p.x, p.y))), ("eDP-1", Some(1.5), Some((1080, 1440))));
    assert_eq!(e.mode.map(|m| (m.width, m.height, m.refresh)), Some((1920, 1200, Some(60.0))));
    assert_eq!(e.vrr, luneo_wmconf::Vrr::Fullscreen, "no vrr in [hypr]: default");
    let w = &c.outputs[1];
    assert_eq!(w.name, "desc:Example Corp Wide34 0000000000001");
    assert_eq!(w.scale, Some(1.0));
    assert!(new.contains("scale = 1\n"), "integer stays integer:\n{new}");
    assert_eq!(c.input.kb_layout, "de");
    // KC's 5 px look: 3 + 2 between windows, 5 to the edge.
    assert_eq!((c.look.gap, c.look.gap_out, c.look.rounding), (5, 5, 15));
    assert!(c.look.dim_modal);
    assert!(!c.look.fade, "motion style off: no fading");
    assert_eq!(c.window_rules.len(), 1);
    let r = &c.window_rules[0];
    assert_eq!(r.name, "wow-fullscreen-ultrawide");
    assert!(r.enabled);
    assert_eq!(r.output.as_deref(), Some("desc:Example Corp Wide34 0000000000001"));
    assert_eq!(r.fullscreen, Some(true));
    assert!(r.applies("steam_app_battlenet", "World of Warcraft"));
    // The three transparency switches are reported, not migrated.
    for n in ["terminal-transparent", "apps-transparent", "localsend-transparent"] {
        assert!(out.skipped.iter().any(|(i, why)| i == &format!("window_rule {n}") && why.contains("no match of its own")), "{:?}", out.skipped);
    }
    // The rest of the file is untouched; [hypr] stays.
    assert!(new.starts_with(HYPR), "{new}");
    assert!(new.contains("# luneo-wm: taken over from [hypr] on 2026-12-14"));
    let cfg = crate::config::Config::parse(&new).unwrap();
    assert_eq!(cfg.hypr["input"]["kb_layout"].as_str(), Some("de"));
    assert_eq!(cfg.look.gap, 5);
    assert_eq!(out.now.len(), 2 + 1 + 5 + 1, "{:?}", out.now);
    assert_eq!(rec.migrated.len(), out.now.len());
}

#[test]
fn idempotent_and_user_edits_survive() {
    let mut rec = Record::default();
    let first = run(HYPR, &mut rec).text.unwrap();
    let again = run(&first, &mut rec);
    assert!(again.text.is_none(), "nothing to do the second time");
    assert!(again.now.is_empty());
    // A fresh record (state lost) still doesn't duplicate anything.
    let fresh = run(&first, &mut Record::default());
    assert!(fresh.text.is_none());
    // The user edits an output and removes a key: the edit stays, the key isn't brought back.
    let edited = first.replace("position = \"0x0\"\nscale = 1\n", "position = \"0x0\"\nscale = 1.25\n");
    assert_ne!(edited, first);
    let at = edited.rfind("rounding = 15\n").unwrap();
    let edited = format!("{}{}", &edited[..at], &edited[at + "rounding = 15\n".len()..]);
    assert!(edited.contains("[hypr.decoration]\nrounding = 15\n"));
    let out = run(&edited, &mut rec);
    assert!(out.text.is_none(), "{:?}", out.now);
    assert!(out.skipped.iter().any(|(i, why)| i.starts_with("look.rounding") && why.contains("removed after")));
    // A changed [hypr] source is taken over again while the target lacks it.
    let changed = edited.replace("rounding = 15\ndim_modal", "rounding = 12\ndim_modal");
    let out = run(&changed, &mut rec);
    let t = out.text.expect("rounding migrated again");
    assert_eq!(luneo_wmconf::parse(&t).unwrap().look.rounding, 12);
    assert_eq!(luneo_wmconf::parse(&t).unwrap().outputs[1].scale, Some(1.25), "user edit survives");
}

#[test]
fn split_arrays_keep_their_place() {
    // A [[hypr.monitor]] after other tables (the guest's default config does this) must stay there.
    let text = format!("{HYPR}\n[[hypr.monitor]]\noutput = \"WAYLAND-1\"\nscale = 1\n");
    let new = run(&text, &mut Record::default()).text.unwrap();
    assert!(new.starts_with(&text), "{new}");
}

#[test]
fn no_hypr_nothing_to_do() {
    let out = run("[theme]\nname = \"ember\"\n", &mut Record::default());
    assert!(out.text.is_none() && out.now.is_empty() && out.skipped.is_empty());
}

#[test]
fn invalid_target_is_an_error_and_nothing_written() {
    let text = format!("{HYPR}\n[look]\ngaps = 3\n");
    assert!(migrate(&text, &mut Record::default(), "x").unwrap_err().contains("gaps"));
}

#[test]
fn other_shapes() {
    let text = r#"
[[hypr.monitor]]
output = ""
mode = "preferred"

[[hypr.monitor]]
output = "DP-1"
mode = "highrr"
position = "auto"
scale = "auto"
transform = 1
vrr = 0

[[hypr.monitor]]
output = "HDMI-A-1"
disabled = true

[hypr.misc]
vrr = 1

[hypr.general]
gaps_in = 4
gaps_out = "10 20"

[hypr.input]
kb_layout = "de,us"
kb_options = "grp:alt_shift_toggle"
repeat_rate = 30
follow_mouse = 2

[hypr.motion]
style = "calm"

[[hypr.window_rule]]
name = "calc"
enabled = false
match = { class = "calc" }
float = true
center = true
size = [400, 600]

[[hypr.window_rule]]
name = "pip"
match = { title = "Picture-in-Picture" }
size = ["(monitor_w*0.3)", "(monitor_h*0.3)"]
pin = true

[[hypr.window_rule]]
name = "xw"
match = { class = "x", xwayland = true }
float = true

[[hypr.window_rule]]
name = "op"
match = { class = "y" }
opacity = 0.9

[[hypr.workspace_rule]]
workspace = "1"
"#;
    let out = run(text, &mut Record::default());
    let c = luneo_wmconf::parse(out.text.as_deref().unwrap()).unwrap();
    assert_eq!(c.outputs.len(), 2);
    let dp = &c.outputs[0];
    assert_eq!((dp.mode, dp.position, dp.scale, dp.vrr), (None, None, None, luneo_wmconf::Vrr::Off));
    assert!(!c.outputs[1].enabled);
    assert_eq!(c.outputs[1].vrr, luneo_wmconf::Vrr::On, "misc.vrr for outputs without their own");
    assert!(out.notes.iter().any(|n| n.contains("output DP-1") && n.contains("mode \"highrr\"") && n.contains("transform")), "{:?}", out.notes);
    assert!(out.skipped.iter().any(|(i, _)| i == "output (no name)"));
    assert_eq!((c.look.gap, c.look.gap_out), (8, 20));
    assert!(out.notes.iter().any(|n| n.starts_with("look.gap_out")));
    assert_eq!((c.input.kb_layout.as_str(), c.input.kb_options.as_str(), c.input.repeat_rate), ("de,us", "grp:alt_shift_toggle", 30));
    assert!(out.skipped.iter().any(|(i, _)| i == "hypr.input.follow_mouse"));
    assert!(c.look.fade);
    assert_eq!(c.look.fade_ms, 260, "calm: 1.5 x 173 ms");
    let calc = &c.window_rules[0];
    assert!(!calc.enabled);
    assert_eq!((calc.floating, calc.size.map(|s| (s.w, s.h))), (Some(true), Some((400, 600))));
    assert!(out.notes.iter().any(|n| n == "window_rule calc: left out center"));
    assert!(out.skipped.iter().any(|(i, why)| i == "window_rule pip" && why.contains("no effect")), "{:?}", out.skipped);
    assert!(out.skipped.iter().any(|(i, why)| i == "window_rule xw" && why.contains("xwayland")));
    assert!(out.skipped.iter().any(|(i, why)| i == "window_rule op" && why.contains("opacity")));
    assert!(out.skipped.iter().any(|(i, _)| i == "hypr.workspace_rule"));
    assert_eq!(c.window_rules.len(), 1);
}

#[test]
fn file_backup_once_and_record() {
    let dir = std::env::temp_dir().join(format!("luneo-wmmig-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("luneo.toml");
    let rec = dir.join("state/wm-migration.json");
    std::fs::write(&cfg, HYPR).unwrap();
    let st = run_with(&cfg, &rec);
    assert!(st.error.is_none(), "{:?}", st.error);
    assert_eq!(st.now.len(), 9);
    assert_eq!(std::fs::read_to_string(backup_path(&cfg)).unwrap(), HYPR);
    let after = std::fs::read_to_string(&cfg).unwrap();
    let st2 = run_with(&cfg, &rec);
    assert!(st2.now.is_empty());
    assert_eq!(st2.migrated.len(), 9, "cumulative report");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), after);
    // A later write never replaces the first backup.
    std::fs::write(&cfg, format!("{after}\n[[hypr.monitor]]\noutput = \"DP-3\"\nscale = 2\n")).unwrap();
    let st3 = run_with(&cfg, &rec);
    assert_eq!(st3.now, vec!["output DP-3".to_string()]);
    assert_eq!(std::fs::read_to_string(backup_path(&cfg)).unwrap(), HYPR);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn duplicates_resolve_like_hyprland() {
    let text = r#"
[[hypr.monitor]]
output = "DP-1"
scale = 2

[[hypr.monitor]]
output = "eDP-1"
scale = 1.5

[[hypr.monitor]]
output = "DP-1"
scale = 1.25

[[hypr.monitor]]
output = "eDP-1"
enabled = false

[[hypr.window_rule]]
name = "a"
match = { class = "one" }
float = true

[[hypr.window_rule]]
name = "a"
match = { class = "two" }
fullscreen = true

[[hypr.window_rule]]
name = "b"
enabled = false
match = { class = "x" }
float = true

[[hypr.window_rule]]
name = "neg"
match = { class = "negative:kitty" }
float = true
"#;
    let out = run(text, &mut Record::default());
    let c = luneo_wmconf::parse(out.text.as_deref().unwrap()).unwrap();
    assert_eq!(c.outputs.len(), 1, "{:?}", c.outputs);
    assert_eq!((c.outputs[0].name.as_str(), c.outputs[0].scale), ("DP-1", Some(1.25)), "last wins");
    assert!(out.skipped.iter().any(|(i, why)| i == "output eDP-1" && why.contains("enabled = false")), "{:?}", out.skipped);
    assert!(!out.notes.iter().any(|n| n.contains("enabled")), "{:?}", out.notes);
    let a = &c.window_rules[0];
    assert_eq!((a.name.as_str(), a.matches.app_id.as_ref().map(|p| p.as_str()), a.fullscreen, a.floating), ("a", Some("two"), Some(true), None));
    assert!(!c.window_rules[1].enabled, "own match, switched off: kept switched off");
    assert_eq!(c.window_rules.len(), 2);
    assert!(out.skipped.iter().any(|(i, why)| i == "window_rule neg" && why.contains("negative")), "{:?}", out.skipped);
}

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("luneo-wmmig-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn failed_write_records_nothing() {
    let dir = tmpdir("fail");
    let cfg = dir.join("luneo.toml");
    let rec = dir.join("state/wm-migration.json");
    std::fs::write(&cfg, HYPR).unwrap();
    // The config's directory is read-only: neither backup nor config can be written.
    use std::os::unix::fs::PermissionsExt;
    let cdir = dir.join("cfg");
    std::fs::create_dir_all(&cdir).unwrap();
    let cfg = cdir.join("luneo.toml");
    std::fs::write(&cfg, HYPR).unwrap();
    std::fs::set_permissions(&cdir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let st = run_with(&cfg, &rec);
    std::fs::set_permissions(&cdir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(st.error.is_some());
    assert!(st.migrated.is_empty());
    assert!(!rec.exists(), "no record after a failed run");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), HYPR);
    assert!(!backup_path(&cfg).exists());
    assert!(std::fs::read_dir(&cdir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")), "no temp file left");
    let st = run_with(&cfg, &rec);
    assert!(st.error.is_none(), "{:?}", st.error);
    assert_eq!(st.now.len(), 9, "everything taken over once it can be written");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_record_per_config_and_a_restore_starts_over() {
    let dir = tmpdir("restore");
    let (da, db) = (dir.join("a"), dir.join("b"));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    let (a, b) = (da.join("luneo.toml"), db.join("luneo.toml"));
    let rec = dir.join("state/wm-migration.json");
    std::fs::write(&a, HYPR).unwrap();
    std::fs::write(&b, HYPR).unwrap();
    assert_eq!(run_with(&a, &rec).now.len(), 9);
    // The user removes a migrated key in A.
    let ta = std::fs::read_to_string(&a).unwrap();
    let at = ta.rfind("rounding = 15\n").unwrap();
    std::fs::write(&a, format!("{}{}", &ta[..at], &ta[at + "rounding = 15\n".len()..])).unwrap();
    // B (another LUNEO_CONFIG) migrates with its own record and leaves A's alone.
    assert_eq!(run_with(&b, &rec).now.len(), 9);
    let all: Records = serde_json::from_str(&std::fs::read_to_string(&rec).unwrap()).unwrap();
    assert_eq!(all.files.len(), 2, "{:?}", all.files.keys());
    assert!(all.files.keys().all(|k| k.starts_with('/')));
    let st = run_with(&a, &rec);
    assert!(st.now.is_empty(), "removed key stays removed: {:?}", st.now);
    assert_eq!(st.migrated.len(), 9);
    // Restored from the backup, even with an edit since: no target section left → starts over.
    std::fs::write(&a, format!("# edited after the restore\n{HYPR}")).unwrap();
    let st = run_with(&a, &rec);
    assert_eq!(st.now.len(), 9, "{:?}", st.skipped);
    assert!(!st.skipped.iter().any(|(_, why)| why.contains("removed after")));
    assert_eq!(std::fs::read_to_string(backup_path(&a)).unwrap(), HYPR, "backup kept");
    // B's record is untouched by A's runs.
    let all2: Records = serde_json::from_str(&std::fs::read_to_string(&rec).unwrap()).unwrap();
    assert_eq!(all.files.get(&record_key(&b)), all2.files.get(&record_key(&b)));
    let _ = std::fs::remove_dir_all(&dir);
}
