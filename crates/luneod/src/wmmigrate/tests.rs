use super::*;
use std::path::PathBuf;

/// The shape of the author's `[hypr]` (SPEC 2026-12-13 W8), with placeholder values.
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

/// What HYPR takes over.
const N: usize = 2 + 2 + 5 + 1;

fn run(text: &str) -> Outcome {
    migrate(text, "2026-12-14").unwrap()
}

#[test]
fn kc_shape() {
    let out = run(HYPR);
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
    // The author's 5 px look: 3 + 2 between windows, 5 to the edge.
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
    // 2 outputs, kb_layout + luneo's touchpad scroll_factor, 5 look keys, 1 rule.
    assert_eq!(c.input.scroll_factor, 0.4, "luneo's Hyprland default, not luneo-wm's 1.0");
    assert_eq!(out.now.len(), N, "{:?}", out.now);
}

#[test]
fn idempotent_and_user_edits_survive() {
    let first = run(HYPR).text.unwrap();
    let again = run(&first);
    assert!(again.text.is_none(), "nothing to do the second time");
    assert!(again.now.is_empty());
    // The user edits an output: running over it again (a redo) leaves the edit alone.
    let edited = first.replace("position = \"0x0\"\nscale = 1\n", "position = \"0x0\"\nscale = 1.25\n");
    assert_ne!(edited, first);
    assert!(run(&edited).text.is_none());
}

#[test]
fn split_arrays_keep_their_place() {
    // A [[hypr.monitor]] after other tables (the guest's default config does this) must stay there.
    let text = format!("{HYPR}\n[[hypr.monitor]]\noutput = \"WAYLAND-1\"\nscale = 1\n");
    let new = run(&text).text.unwrap();
    assert!(new.starts_with(&text), "{new}");
}

#[test]
fn no_hypr_nothing_to_do() {
    let out = run("[theme]\nname = \"ember\"\n");
    assert!(out.text.is_none() && out.now.is_empty() && out.skipped.is_empty());
}

#[test]
fn invalid_target_is_an_error_and_nothing_written() {
    let text = format!("{HYPR}\n[look]\ngaps = 3\n");
    assert!(migrate(&text, "x").unwrap_err().contains("gaps"));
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
    let out = run(text);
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
    let out = run(text);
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
fn once_per_file_backup_first_redo_after_deleting_it() {
    let dir = tmpdir("once");
    let cfg = dir.join("luneo.toml");
    std::fs::write(&cfg, HYPR).unwrap();
    let st = super::run(&cfg);
    assert!(st.error.is_none(), "{:?}", st.error);
    assert_eq!(st.now.len(), N);
    assert!(st.done_at.is_some());
    assert_eq!(std::fs::read_to_string(backup_path(&cfg)).unwrap(), HYPR);
    let after = std::fs::read_to_string(&cfg).unwrap();
    // Backup present: nothing happens, the report comes from the backup.
    let st = super::run(&cfg);
    assert!(st.now.is_empty());
    assert_eq!(st.migrated.len(), N, "recomputed from the backup");
    assert!(st.done_at.is_some() && st.backup.is_some());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), after);
    // Removed and changed entries stay as the user left them, [hypr] changes aren't carried over.
    let at = after.rfind("rounding = 15\n").unwrap();
    let edited = format!("{}{}\n[[hypr.monitor]]\noutput = \"DP-3\"\nscale = 2\n", &after[..at], &after[at + "rounding = 15\n".len()..]);
    std::fs::write(&cfg, &edited).unwrap();
    assert!(super::run(&cfg).now.is_empty());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), edited);
    // Redo: delete the backup. Only what the target lacks is added (rounding, DP-3).
    std::fs::remove_file(backup_path(&cfg)).unwrap();
    let st = super::run(&cfg);
    assert_eq!(st.now, vec!["output DP-3".to_string(), "look.rounding (from decoration.rounding)".to_string()]);
    let backup = std::fs::read_to_string(backup_path(&cfg)).unwrap();
    assert_eq!(backup, pre_w8(&edited).unwrap(), "new backup of the file before the redo, without the luneo-wm sections");
    assert!(backup.contains("output = \"DP-3\"") && !super::has_targets(&backup));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_closes_the_gate_even_when_nothing_was_added() {
    let dir = tmpdir("gate");
    let cfg = dir.join("luneo.toml");
    let done = migrate(HYPR, "x").unwrap().text.unwrap();
    std::fs::write(&cfg, &done).unwrap();
    let st = super::run(&cfg);
    assert!(st.now.is_empty() && st.error.is_none());
    let backup = std::fs::read_to_string(backup_path(&cfg)).unwrap();
    assert_eq!(backup, HYPR, "backup written although nothing was added, without the luneo-wm sections");
    assert!(crate::config::Config::parse(&backup).is_ok());
    assert!(!super::has_targets(&backup));
    assert!(!st.missing);
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), done);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rollback_keeping_the_backup_is_reported_removing_it_runs_again() {
    let dir = tmpdir("rollback");
    let cfg = dir.join("luneo.toml");
    std::fs::write(&cfg, HYPR).unwrap();
    assert_eq!(super::run(&cfg).now.len(), N);
    // cp: the backup stays, the file has none of the sections → missing, nothing written.
    std::fs::copy(backup_path(&cfg), &cfg).unwrap();
    let st = super::run(&cfg);
    assert!(st.missing && st.now.is_empty());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), HYPR);
    // cp + rm (as the docs say): the next start takes everything over again.
    std::fs::copy(backup_path(&cfg), &cfg).unwrap();
    std::fs::remove_file(backup_path(&cfg)).unwrap();
    let st = super::run(&cfg);
    assert_eq!(st.now.len(), N);
    assert!(!st.missing);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_empty_or_nothing_to_do_writes_nothing() {
    let dir = tmpdir("empty");
    let cfg = dir.join("luneo.toml");
    let st = super::run(&cfg);
    assert!(st.error.is_none() && st.now.is_empty());
    assert!(!cfg.exists() && !backup_path(&cfg).exists());
    std::fs::write(&cfg, "").unwrap();
    super::run(&cfg);
    std::fs::write(&cfg, "[theme]\nname = \"ember\"\n").unwrap();
    super::run(&cfg);
    assert!(!backup_path(&cfg).exists(), "no backup without anything to migrate");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_write_leaves_no_backup() {
    use std::os::unix::fs::PermissionsExt;
    // root (the CI container) writes into a read-only directory anyway.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let dir = tmpdir("fail");
    let cdir = dir.join("cfg");
    std::fs::create_dir_all(&cdir).unwrap();
    let cfg = cdir.join("luneo.toml");
    std::fs::write(&cfg, HYPR).unwrap();
    std::fs::set_permissions(&cdir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let st = super::run(&cfg);
    std::fs::set_permissions(&cdir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(st.error.is_some());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), HYPR);
    assert!(!backup_path(&cfg).exists());
    assert!(std::fs::read_dir(&cdir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")), "no temp file left");
    assert_eq!(super::run(&cfg).now.len(), N, "the next start tries again");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn symlinked_config_stays_a_link() {
    let dir = tmpdir("link");
    std::fs::create_dir_all(dir.join("dotfiles")).unwrap();
    std::fs::create_dir_all(dir.join("cfg")).unwrap();
    let real = dir.join("dotfiles/luneo.toml");
    let cfg = dir.join("cfg/luneo.toml");
    std::fs::write(&real, HYPR).unwrap();
    std::os::unix::fs::symlink(&real, &cfg).unwrap();
    assert_eq!(super::run(&cfg).now.len(), N);
    assert!(std::fs::symlink_metadata(&cfg).unwrap().file_type().is_symlink());
    assert!(std::fs::read_to_string(&real).unwrap().contains("[look]"));
    assert_eq!(std::fs::read_to_string(backup_path(&cfg)).unwrap(), HYPR);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gaps_are_clamped_to_luneo_wm_range() {
    let out = run("[hypr.general]\ngaps_in = 150\ngaps_out = 500\n");
    let c = luneo_wmconf::parse(out.text.as_deref().expect("migrated, not failed")).unwrap();
    assert_eq!((c.look.gap, c.look.gap_out), (luneo_wmconf::MAX_GAP, luneo_wmconf::MAX_GAP));
    assert!(out.notes.iter().any(|n| n == "look.gap: Hyprland had 300 px; luneo-wm allows 0 … 200, taken over as 200"), "{:?}", out.notes);
    assert!(out.notes.iter().any(|n| n.starts_with("look.gap_out: Hyprland had 500 px")));
    let out = run("[hypr.general]\ngaps_out = -4\n");
    assert_eq!(luneo_wmconf::parse(out.text.as_deref().unwrap()).unwrap().look.gap_out, 0);
    assert_eq!(run("[hypr.general]\ngaps_out = 5\n").notes, Vec::<String>::new(), "no note in range");
}

// ---------------------------------------------------------------------------------------------
// Touchpad and pointer (C-11, ~/projects/luneo-a/HANDOFF.md "Migration")

fn input_of(text: &str) -> (luneo_wmconf::Input, Outcome) {
    let out = run(text);
    let c = luneo_wmconf::parse(out.text.as_deref().unwrap_or(text)).unwrap();
    (c.input, out)
}

#[test]
fn every_pointer_row() {
    let (i, out) = input_of(
        r#"
[hypr.input]
natural_scroll = false
accel_profile = "flat"
sensitivity = -0.5
left_handed = true

[hypr.input.touchpad]
natural_scroll = true
tap-to-click = false
clickfinger_behavior = false
disable_while_typing = false
scroll_factor = 2.5
"#,
    );
    assert!(!i.tap && !i.clickfinger && !i.disable_while_typing && i.left_handed);
    assert!(i.natural_scroll, "the touchpad's natural_scroll wins");
    assert_eq!(i.accel_profile, luneo_wmconf::AccelProfile::Flat);
    assert_eq!((i.pointer_speed, i.scroll_factor), (-0.5, 2.5));
    assert!(out.now.contains(&"input.tap (from input.touchpad.tap-to-click)".to_string()), "{:?}", out.now);
    assert!(out.now.contains(&"input.pointer_speed (from input.sensitivity)".to_string()));
    assert!(out.now.contains(&"input.natural_scroll (from input.touchpad.natural_scroll)".to_string()));
    assert_eq!(out.now.len(), 8);
    assert!(out.notes.iter().any(|n| n.starts_with("input.natural_scroll: Hyprland had false for mice and true for touchpads")), "{:?}", out.notes);
    assert!(out.skipped.is_empty(), "{:?}", out.skipped);
}

#[test]
fn mouse_natural_scroll_is_not_taken_over_and_numeric_bools() {
    // Hyprland's input.natural_scroll is for mice only: the touchpad stayed off, and so does
    // luneo-wm's one value; a note says so.
    let (i, out) = input_of("[hypr.input]\nnatural_scroll = true\n[hypr.input.touchpad]\ntap-to-click = 0\ndisable_while_typing = 1\n");
    assert!(!i.natural_scroll && !i.tap && i.disable_while_typing);
    assert!(out.now.iter().all(|n| !n.starts_with("input.natural_scroll")), "{:?}", out.now);
    assert!(out.notes.iter().any(|n| n == "input.natural_scroll: Hyprland had true for mice and false for touchpads; luneo-wm uses one value for both, the touchpad's"), "{:?}", out.notes);
    assert!(out.skipped.iter().all(|(i, _)| !i.contains("natural_scroll")), "{:?}", out.skipped);
    // Same value for mice as the touchpad's: nothing to say.
    let out = run("[hypr.input]\nnatural_scroll = true\n[hypr.input.touchpad]\nnatural_scroll = true\n");
    assert!(out.notes.iter().all(|n| !n.starts_with("input.natural_scroll")), "{:?}", out.notes);
    assert!(out.now.contains(&"input.natural_scroll (from input.touchpad.natural_scroll)".to_string()));
}

#[test]
fn pointer_values_are_clamped() {
    let (i, out) = input_of("[hypr.input]\nsensitivity = 3\n[hypr.input.touchpad]\nscroll_factor = 0.01\n");
    assert_eq!((i.pointer_speed, i.scroll_factor), (1.0, 0.1));
    assert!(out.notes.iter().any(|n| n == "input.pointer_speed: Hyprland had 3 (sensitivity); luneo-wm allows -1 … 1, taken over as 1"), "{:?}", out.notes);
    assert!(out.notes.iter().any(|n| n.starts_with("input.scroll_factor: Hyprland had 0.01")));
    // In range: an integer stays an integer.
    let new = run("[hypr.input.touchpad]\nscroll_factor = 2\n").text.unwrap();
    assert!(new.contains("scroll_factor = 2\n"), "{new}");
}

#[test]
fn unmapped_and_unreadable_are_reported() {
    let (i, out) = input_of(
        r#"
[hypr.input]
accel_profile = "custom 0.5 0 1"
scroll_factor = 2
numlock_by_default = true
left_handed = "yes"

[hypr.input.touchpad]
drag_lock = true
middle_button_emulation = true
"#,
    );
    assert_eq!(i.accel_profile, luneo_wmconf::AccelProfile::Adaptive);
    let why = |item: &str| out.skipped.iter().find(|(i, _)| i == item).map(|(_, w)| w.clone()).unwrap_or_else(|| panic!("{item}: {:?}", out.skipped));
    assert!(why("hypr.input.accel_profile").contains("custom curve"));
    assert!(why("hypr.input.scroll_factor").contains("touchpads only"));
    assert!(why("hypr.input.numlock_by_default").contains("no luneo-wm setting"));
    assert!(why("hypr.input.touchpad.drag_lock").contains("no luneo-wm setting"));
    assert!(why("hypr.input.touchpad.middle_button_emulation").contains("no luneo-wm setting"));
    assert!(why("hypr.input.left_handed").contains("unreadable"));
    assert!(why("hypr.input.accel_profile").contains("custom"));
    let out = run("[hypr.input]\naccel_profile = \"\"\ntouchpad = 3\n");
    assert!(out.skipped.iter().any(|(i, w)| i == "hypr.input.accel_profile" && w.contains("libinput's default")), "{:?}", out.skipped);
    assert!(out.skipped.iter().any(|(i, w)| i == "hypr.input.touchpad" && w == "not a table"));
}

#[test]
fn effective_hyprland_default() {
    // No touchpad keys of the user's: luneo's Hyprland default 0.4 (defaults.toml) is what
    // Hyprland ran with, so luneo-wm gets it too; clickfinger_behavior = true there equals
    // luneo-wm's default and isn't written.
    let out = run("[hypr.decoration]\nrounding = 4\n");
    assert_eq!(out.now, vec!["input.scroll_factor (from input.touchpad.scroll_factor, luneo's Hyprland default)".to_string(), "look.rounding (from decoration.rounding)".to_string()]);
    let new = out.text.unwrap();
    assert!(new.contains("[input]\nscroll_factor = 0.4\n"), "{new}");
    assert!(!new.contains("clickfinger"));
    // The user's own value wins.
    let (i, out) = input_of("[hypr.input.touchpad]\nscroll_factor = 0.8\n");
    assert_eq!(i.scroll_factor, 0.8);
    assert_eq!(out.now, vec!["input.scroll_factor (from input.touchpad.scroll_factor)".to_string()]);
    // A value already in [input] is never touched.
    let text = "[hypr.input.touchpad]\nscroll_factor = 0.8\n\n[input]\nscroll_factor = 1.5\n";
    assert!(run(text).text.is_none());
}

#[test]
fn configs_migrated_before_c11_keep_luneo_wm_defaults() {
    let dir = tmpdir("prec11");
    let cfg = dir.join("luneo.toml");
    let text = format!("{HYPR}[hypr.input.touchpad]\ntap-to-click = false\n");
    // A migration without the pointer keys (as before C-11): the new keys taken out again.
    let done = run(&text).text.unwrap().replace("tap = false\n", "").replace("scroll_factor = 0.4\n", "");
    std::fs::write(&cfg, &done).unwrap();
    std::fs::write(backup_path(&cfg), &text).unwrap();
    let st = super::run(&cfg);
    assert!(st.now.is_empty() && !st.missing && st.error.is_none());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), done, "nothing added: luneo-wm's defaults apply");
    // The report counts what the file has, not what today's mapping would take over.
    assert_eq!(st.migrated.len(), N - 1, "HYPR's set without scroll_factor: {:?}", st.migrated);
    assert!(st.migrated.iter().all(|m| !m.starts_with("input.tap") && !m.starts_with("input.scroll_factor")));
    // A removed entry isn't counted either.
    std::fs::write(&cfg, done.replace("rounding = 15\n", "")).unwrap();
    assert_eq!(super::run(&cfg).migrated.len(), N - 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn luneo_defaults_alone_dont_make_a_config_missing() {
    let dir = tmpdir("defmissing");
    let cfg = dir.join("luneo.toml");
    // [hypr] with nothing of the user's to take over: only luneo's scroll_factor 0.4.
    let text = "[hypr.input]\nnumlock_by_default = true\n";
    std::fs::write(&cfg, text).unwrap();
    let st = super::run(&cfg);
    assert_eq!(st.now, vec!["input.scroll_factor (from input.touchpad.scroll_factor, luneo's Hyprland default)".to_string()]);
    // The user removes [input] again (or resets it on the Input page): not "missing".
    std::fs::write(&cfg, text).unwrap();
    let st = super::run(&cfg);
    assert!(!st.missing && st.now.is_empty() && st.migrated.is_empty(), "{st:?}");
    // With a setting of the user's it is.
    let text = "[hypr.input]\nkb_layout = \"de\"\n";
    std::fs::write(&cfg, text).unwrap();
    std::fs::write(backup_path(&cfg), text).unwrap();
    assert!(super::run(&cfg).missing);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pointer_keys_reset_on_the_input_page_dont_make_a_config_missing() {
    let dir = tmpdir("ptrmissing");
    let cfg = dir.join("luneo.toml");
    let text = "[hypr.input]\nsensitivity = 0.5\n\n[hypr.input.touchpad]\ntap-to-click = false\nscroll_factor = 0.8\n";
    std::fs::write(&cfg, text).unwrap();
    assert_eq!(super::run(&cfg).now.len(), 3);
    // All three reset on the Input page: config.unset removes the keys and the emptied [input].
    std::fs::write(&cfg, text).unwrap();
    let st = super::run(&cfg);
    assert!(!st.missing && st.now.is_empty() && st.migrated.is_empty(), "{st:?}");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), text, "nothing written back");
    // Outputs, look or rules gone with them: missing.
    let text = format!("{text}\n[hypr.decoration]\nrounding = 4\n");
    std::fs::write(&cfg, &text).unwrap();
    std::fs::write(backup_path(&cfg), &text).unwrap();
    assert!(super::run(&cfg).missing);
    let _ = std::fs::remove_dir_all(&dir);
}
