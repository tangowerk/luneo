use super::*;

const FULL: &str = r#"
[theme]
name = "ember"
whatever = 1

[[output]]
name = "eDP-1"
mode = "1920x1200@60.00"
position = "1080x1440"
scale = 1.5

[[output]]
name = "desc:Example Corp PL0000 000000000000"
mode = "3440x1440@120"
position = "0x0"
scale = 1
vrr = "fullscreen"

[[output]]
name = "HDMI-A-1"
enabled = false

[input]
kb_layout = "de"
repeat_rate = 30
natural_scroll = true
accel_profile = "flat"
pointer_speed = -0.5
scroll_factor = 2
tap = false

[look]
gap = 5
gap_out = 5
rounding = 15
dim_strength = 1

[[window_rule]]
name = "wow"
match = { app_id = "^steam_app_battlenet$", title = "World of Warcraft" }
output = "desc:Example Corp PL0000 000000000000"
fullscreen = true

[[window_rule]]
name = "calc"
enabled = false
match = { app_id = "gnome-calculator" }
floating = true
size = "400x600"
workspace = "tools"
"#;

#[test]
fn parses_all_sections_and_ignores_others() {
    let c = parse(FULL).unwrap();
    assert_eq!(c.outputs.len(), 3);
    let e = &c.outputs[0];
    assert_eq!(e.mode, Some(Mode { width: 1920, height: 1200, refresh: Some(60.0) }));
    assert_eq!(e.position, Some(Position { x: 1080, y: 1440 }));
    assert_eq!(e.scale, Some(1.5));
    assert_eq!(e.vrr, Vrr::Fullscreen, "default");
    assert!(e.enabled);
    assert_eq!(c.outputs[1].scale, Some(1.0), "integer scale");
    assert!(!c.outputs[2].enabled);
    assert_eq!(c.outputs[2].mode, None);
    assert_eq!(c.input.kb_layout, "de");
    assert_eq!(c.input.repeat_rate, 30);
    assert_eq!(c.input.repeat_delay, 250, "default");
    let i = &c.input;
    assert!(i.natural_scroll && !i.tap && i.clickfinger && i.disable_while_typing && !i.left_handed);
    assert_eq!(i.accel_profile, AccelProfile::Flat);
    assert_eq!((i.pointer_speed, i.scroll_factor), (-0.5, 2.0), "integer scroll_factor");
    assert_eq!((c.look.gap, c.look.gap_out, c.look.rounding), (5, 5, 15));
    assert_eq!(c.look.dim_strength, 1.0);
    assert!(c.look.dim_modal && c.look.fade);
    assert_eq!(c.window_rules.len(), 2);
    let r = &c.window_rules[1];
    assert!(!r.enabled);
    assert_eq!(r.size, Some(Size { w: 400, h: 600 }));
    assert!(r.workspace.is_some(), "an older rule's workspace is read and ignored");
}

#[test]
fn empty_and_defaults() {
    let c = parse("").unwrap();
    assert_eq!(c, WmConfig::default());
    assert_eq!(c.look.rounding, 6);
    assert_eq!(c.input.kb_layout, "", "empty: libxkbcommon decides");
    let i = &c.input;
    assert!(i.tap && i.clickfinger && i.disable_while_typing && !i.natural_scroll && !i.left_handed);
    assert!(i.focus_follows_mouse, "luneo's default: focus follows the mouse");
    assert_eq!((i.accel_profile, i.pointer_speed, i.scroll_factor), (AccelProfile::Adaptive, 0.0, 1.0));
    assert_eq!(load(Path::new("/nonexistent/luneo.toml")).unwrap(), WmConfig::default());
}

#[test]
fn unknown_keys_are_errors_with_their_name() {
    for (text, key) in [
        ("[look]\ngaps = 3\n", "gaps"),
        ("[input]\nkb_layuot = \"de\"\n", "kb_layuot"),
        ("[[output]]\nname = \"DP-1\"\nrefresh = 60\n", "refresh"),
        ("[[window_rule]]\nname = \"x\"\nmatch = { class = \"y\" }\n", "class"),
        ("[[window_rule]]\nname = \"x\"\nmatch = { app_id = \"y\" }\nopacity = 0.5\n", "opacity"),
    ] {
        let e = parse(text).unwrap_err().0;
        assert!(e.contains(key), "{text}: {e}");
        assert!(e.contains("line"), "line number in {e}");
    }
}

#[test]
fn bad_values() {
    for (text, want) in [
        ("[[output]]\nname = \"DP-1\"\nmode = \"3440x\"\n", "mode"),
        ("[[output]]\nname = \"DP-1\"\nmode = \"3440x1440@fast\"\n", "refresh"),
        ("[[output]]\nname = \"DP-1\"\nposition = \"0,0\"\n", "position"),
        ("[[output]]\nname = \"DP-1\"\nscale = 0\n", "scale"),
        ("[[output]]\nname = \"DP-1\"\nvrr = \"sometimes\"\n", "sometimes"),
        ("[[output]]\nname = \"\"\n", "name is empty"),
        ("[[output]]\nname = \"DP-1\"\n[[output]]\nname = \"DP-1\"\n", "second entry"),
        ("[look]\ndim_strength = 2\n", "dim_strength"),
        ("[input]\npointer_speed = 1.5\n", "pointer_speed 1.5"),
        ("[input]\nscroll_factor = 0\n", "scroll_factor 0"),
        ("[input]\naccel_profile = \"custom\"\n", "custom"),
        ("[input]\ntap = \"yes\"\n", "tap"),
        ("[look]\ngap = 201\n", "gap 201"),
        ("[look]\ngap_out = 5000\n", "gap_out 5000"),
        ("[[window_rule]]\nname = \"x\"\nmatch = { app_id = \"(\" }\n", "regex"),
        ("[[window_rule]]\nname = \"x\"\nmatch = {}\n", "app_id or title"),
        ("[[window_rule]]\nname = \"x\"\n", "match"),
        ("[[window_rule]]\nname = \"x\"\nmatch = { title = \"a\" }\nsize = \"10\"\n", "size"),
        ("[[window_rule]]\nname = \"x\"\nmatch = { title = \"a\" }\n[[window_rule]]\nname = \"x\"\nmatch = { title = \"b\" }\n", "same name"),
        ("[look\n", "luneo.toml"),
    ] {
        let e = parse(text).unwrap_err().0;
        assert!(e.contains(want), "{text}: {e}");
    }
}

#[test]
fn negative_position_and_mode_without_refresh() {
    let c = parse("[[output]]\nname = \"DP-1\"\nmode = \"2560x1440\"\nposition = \"-2560x-100\"\n").unwrap();
    assert_eq!(c.outputs[0].position, Some(Position { x: -2560, y: -100 }));
    assert_eq!(c.outputs[0].mode, Some(Mode { width: 2560, height: 1440, refresh: None }));
}

#[test]
fn patterns_match_the_whole_string() {
    let c = parse(FULL).unwrap();
    let wow = &c.window_rules[0];
    assert!(wow.applies("steam_app_battlenet", "World of Warcraft"));
    assert!(!wow.applies("steam_app_battlenet", "World of Warcraft Launcher"), "whole title");
    assert!(!wow.applies("steam_app_battlenet", "Battle.net"));
    let calc = &c.window_rules[1];
    assert!(!calc.applies("gnome-calculator", "x"), "disabled");
    assert!(calc.matches.is_match("gnome-calculator", "anything"), "title not given: any");
    assert!(!calc.matches.is_match("org.gnome-calculator", ""), "anchored");
    assert_eq!(c.rules_for("steam_app_battlenet", "World of Warcraft").count(), 1);
}

#[test]
fn monitors_by_connector_or_description() {
    let c = parse(FULL).unwrap();
    let wide = ("Example Corp", "PL0000", "000000000000");
    assert!(output_matches("desc:Example Corp PL0000 000000000000", "DP-2", wide.0, wide.1, wide.2));
    assert!(output_matches("desc:Example Corp PL0000", "DP-2", wide.0, wide.1, wide.2), "prefix");
    assert!(!output_matches("desc:Dell", "DP-2", wide.0, wide.1, wide.2));
    assert!(!output_matches("desc:", "DP-2", wide.0, wide.1, wide.2));
    assert!(output_matches("DP-2", "DP-2", "", "", ""));
    assert_eq!(c.output_for("DP-2", wide.0, wide.1, wide.2).map(|o| o.scale), Some(Some(1.0)));
    assert_eq!(c.output_for("eDP-1", "BOE", "0x0BCA", "").map(|o| o.name.as_str()), Some("eDP-1"));
    assert!(c.output_for("DP-3", "Dell", "U2720Q", "").is_none());
    assert_eq!(description("BOE", " 0x0BCA ", ""), "BOE 0x0BCA");
}

#[test]
fn round_trips_through_toml() {
    let mut c = parse(FULL).unwrap();
    let text = toml::to_string(&c).unwrap();
    // What is read and ignored (an older rule's workspace) isn't written again.
    assert!(!text.contains("workspace"), "{text}");
    c.window_rules.iter_mut().for_each(|r| r.workspace = None);
    assert_eq!(parse(&text).unwrap(), c, "{text}");
    assert!(text.contains("mode = \"1920x1200@60\""), "{text}");
}

#[test]
fn games_tearing_reads_only_its_key() {
    // luneod's game-mode keys in the same section are left alone.
    assert!(parse("").unwrap().games.tearing, "tearing on by default");
    let c = parse("[games]\nmode = true\npower_profile = \"performance\"\ntearing = false\n").unwrap();
    assert!(!c.games.tearing);
    let c = parse("[[window_rule]]\nname = \"wow\"\nmatch = { app_id = \"wow\" }\ntearing = false\n").unwrap();
    assert_eq!(c.window_rules[0].tearing, Some(false));
}

#[test]
fn focus_reads_its_keys_and_leaves_luneods() {
    let d = parse("").unwrap().focus;
    assert_eq!((d.gray, d.dark, d.flash, d.flash_pct, d.flash_ms), (100, 0, false, 20, 100));
    assert_eq!((d.border, d.top_line, d.lift, d.fade_ms), (false, false, true, 0));
    let c = parse("[focus]\ngray = 40\ndark = 10\nflash = false\nborder = true\n").unwrap().focus;
    assert_eq!((c.gray, c.dark, c.flash), (40, 10, false));
}

#[test]
fn settings_of_things_that_are_gone_still_load() {
    let c = parse("[look]\nheader = \"hover\"\nheader_hold_ms = 3000\nheader_zone = 6\nlayout = \"grid\"\n").unwrap();
    assert_eq!(c.look.gap, parse("").unwrap().look.gap);
    // Nothing of them is written back.
    let out = toml::to_string(&c.look).unwrap();
    assert!(!out.contains("header") && !out.contains("layout"), "{out}");
}

#[test]
fn output_transform() {
    let c = parse("[[output]]\nname = \"DP-2\"\ntransform = \"flipped-90\"\n[[output]]\nname = \"eDP-1\"\n").unwrap();
    assert_eq!(c.outputs[0].transform, Transform::Flipped90);
    assert!(c.outputs[0].transform.swaps());
    assert_eq!(c.outputs[1].transform, Transform::Normal);
    assert!(parse("[[output]]\nname = \"DP-2\"\ntransform = \"45\"\n").is_err());
    let back = toml::to_string(&c.outputs[1]).unwrap();
    assert!(!back.contains("transform"), "normal is not written: {back}");
    for t in Transform::ALL {
        assert_eq!(Transform::parse(t.name()), Some(t));
    }
}

#[test]
fn output_mirror() {
    let c = parse("[[output]]\nname = \"desc:Example Beamer\"\nmirror = \"eDP-1\"\n[[output]]\nname = \"eDP-1\"\n").unwrap();
    assert_eq!(c.outputs[0].mirror.as_deref(), Some("eDP-1"));
    assert_eq!(c.outputs[1].mirror, None);
    let back = toml::to_string(&c.outputs[1]).unwrap();
    assert!(!back.contains("mirror"), "none is not written: {back}");
}

#[test]
fn beams() {
    let c = parse("[[beam]]\nname = \"tv\"\naddress = \"luneo-beam\"\nmode = \"240p60-256\"\nshift = [22, -1]\n").unwrap();
    assert_eq!((c.beams[0].shift, c.beams[0].enabled), ([22, -1], true));
    for bad in ["name = \"a b\"\naddress = \"x\"", "name = \"\"\naddress = \"x\"", "name = \"tv\"\naddress = \" \""] {
        assert!(parse(&format!("[[beam]]\nmode = \"576i50\"\n{bad}\n")).is_err(), "{bad}");
    }
    let off = |on: bool| parse(&format!("[app.beam]\non = {on}\n[[beam]]\nname = \"tv\"\naddress = \"x\"\nmode = \"576i50\"\n")).unwrap().beams.len();
    assert_eq!((off(true), off(false)), (1, 0));
    let twice = "[[beam]]\nname = \"tv\"\naddress = \"x\"\nmode = \"576i50\"\n".repeat(2);
    assert!(parse(&twice).is_err());
}
