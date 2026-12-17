use super::*;

const FILE: &str = r#"# my config
[panel]
shared = true

[look]
gap = 5

# games
[[window_rule]]
name = "wow"
enabled = true
match = { app_id = "^steam_app_battlenet$", title = "^World of Warcraft$" }
output = "DP-2"
fullscreen = true

[[window_rule]]
name = "term"
match = { app_id = "^kitty$" }
workspace = "work"

[osd]
timeout_ms = 1500
"#;

fn rule(name: &str, app_id: &str) -> Json {
    serde_json::to_value(rule_of(name, app_id)).unwrap()
}

fn rule_of(name: &str, app_id: &str) -> WindowRule {
    WindowRule {
        name: name.into(),
        enabled: true,
        matches: Match { app_id: Some(Pattern::new(app_id).unwrap()), title: None },
        workspace: Some("games".into()),
        output: None,
        fullscreen: None,
        floating: Some(true),
        size: Some(Size { w: 1280, h: 800 }),
        super_keys: None,
        tearing: None,
        blur: None,
    }
}

fn names(text: &str) -> Vec<String> {
    luneo_wmconf::parse(text).expect("valid for wmconf").window_rules.into_iter().map(|r| r.name).collect()
}

/// Applies the inverse that `wm.rules` builds (olds in reverse order).
fn undo(text: &str, changes: &[Change], olds: &[(Option<Json>, Option<usize>)]) -> String {
    let inv: Vec<Change> = changes
        .iter()
        .zip(olds)
        .rev()
        .map(|((n, _, _), (old, at))| (n.clone(), old.clone(), *at))
        .collect();
    set_rules(text, &inv).unwrap().0
}

#[test]
fn append_writes_wmconf_rule_and_keeps_the_rest() {
    let ch = vec![("float-mpv".to_string(), Some(rule("float-mpv", "^mpv$")), None)];
    let (t, olds) = set_rules(FILE, &ch).unwrap();
    assert_eq!(olds, vec![(None, None)]);
    assert!(t.starts_with("# my config\n[panel]"));
    assert!(t.contains("# games\n[[window_rule]]\nname = \"wow\""));
    assert_eq!(names(&t), ["wow", "term", "float-mpv"]);
    let c = luneo_wmconf::parse(&t).unwrap();
    assert_eq!(c.window_rules[2], rule_of("float-mpv", "^mpv$"));
    assert!(t.contains("name = \"float-mpv\"\nenabled = true\nmatch = { app_id = \"^mpv$\" }\nworkspace = \"games\"\nfloating = true\nsize = \"1280x800\""), "{t}");
    crate::config::Config::parse(&t).expect("luneod accepts it");
    assert_eq!(undo(&t, &ch, &olds), FILE);
}

#[test]
fn replace_in_place_keeps_comment_and_position() {
    let mut r = luneo_wmconf::parse(FILE).unwrap().window_rules[0].clone();
    r.enabled = false;
    let ch = vec![("wow".to_string(), Some(serde_json::to_value(&r).unwrap()), None)];
    let (t, olds) = set_rules(FILE, &ch).unwrap();
    assert!(t.contains("# games\n[[window_rule]]\nname = \"wow\"\nenabled = false\n"), "{t}");
    assert_eq!(names(&t), ["wow", "term"]);
    assert!(!luneo_wmconf::parse(&t).unwrap().window_rules[0].enabled);
    assert_eq!(olds[0].1, Some(0));
    assert_eq!(undo(&t, &ch, &olds), FILE);
}

#[test]
fn remove_and_undo_puts_it_back_where_it_was() {
    let ch = vec![("wow".to_string(), None, None)];
    let (t, olds) = set_rules(FILE, &ch).unwrap();
    assert_eq!(names(&t), ["term"]);
    assert!(!t.contains("wow"));
    assert_eq!(olds[0].1, Some(0));
    let back = undo(&t, &ch, &olds);
    assert_eq!(names(&back), ["wow", "term"]);
    // Order of sections and the rule's own lines are as before ([osd] stays last).
    assert!(back.find("name = \"wow\"").unwrap() < back.find("name = \"term\"").unwrap());
    assert!(back.find("name = \"term\"").unwrap() < back.find("[osd]").unwrap());
    assert!(back.find("[look]").unwrap() < back.find("name = \"wow\"").unwrap());
    // Only the rule's own comment line is gone.
    assert_eq!(back, FILE.replace("# games\n", ""));
    assert_eq!(luneo_wmconf::parse(&back).unwrap(), luneo_wmconf::parse(FILE).unwrap());
}

#[test]
fn removing_the_last_rule_drops_the_list() {
    let ch = vec![("wow".to_string(), None, None), ("term".to_string(), None, None)];
    let (t, olds) = set_rules(FILE, &ch).unwrap();
    assert!(!t.contains("window_rule"), "{t}");
    assert!(names(&t).is_empty());
    let back = undo(&t, &ch, &olds);
    assert_eq!(names(&back), ["wow", "term"]);
    assert_eq!(luneo_wmconf::parse(&back).unwrap(), luneo_wmconf::parse(FILE).unwrap());
}

#[test]
fn rename_keeps_the_place_in_the_list() {
    let mut r = luneo_wmconf::parse(FILE).unwrap().window_rules[0].clone();
    r.name = "warcraft".into();
    let ch = vec![("wow".to_string(), None, None), ("warcraft".to_string(), Some(serde_json::to_value(&r).unwrap()), Some(0))];
    let (t, olds) = set_rules(FILE, &ch).unwrap();
    assert_eq!(names(&t), ["warcraft", "term"]);
    assert!(t.find("name = \"warcraft\"").unwrap() < t.find("name = \"term\"").unwrap());
    let back = undo(&t, &ch, &olds);
    assert_eq!(names(&back), ["wow", "term"]);
}

#[test]
fn first_rule_in_an_empty_file() {
    let ch = vec![("a".to_string(), Some(rule("a", "^a$")), None)];
    let (t, _) = set_rules("", &ch).unwrap();
    assert_eq!(names(&t), ["a"]);
    let ch = vec![("a".to_string(), Some(rule("a", "^a$")), Some(3))];
    let (t, _) = set_rules("[look]\ngap = 2\n", &ch).unwrap();
    assert_eq!(names(&t), ["a"]);
    assert!(t.starts_with("[look]\ngap = 2\n"));
}

const COMMENTED: &str = r#"[[window_rule]]
# the terminal
name = "term"   # short
match = { app_id = "^kitty$" }
workspace = "work" # my workspace
floating = true
"#;

/// The rule a Setup toggle or form save sends: the whole WindowRule serialized.
fn as_setup_sends(text: &str, f: impl Fn(&mut WindowRule)) -> Json {
    let mut r = luneo_wmconf::parse(text).unwrap().window_rules[0].clone();
    f(&mut r);
    serde_json::to_value(r).unwrap()
}

#[test]
fn edits_keep_comments_key_order_and_spacing() {
    // Unchanged save: nothing changes (no `enabled = true` added).
    let ch = vec![("term".to_string(), Some(as_setup_sends(COMMENTED, |_| {})), None)];
    assert_eq!(set_rules(COMMENTED, &ch).unwrap().0, COMMENTED);
    // Toggle off: one key appended, all else as it was; undo is byte-identical.
    let ch = vec![("term".to_string(), Some(as_setup_sends(COMMENTED, |r| r.enabled = false)), None)];
    let (t, olds) = set_rules(COMMENTED, &ch).unwrap();
    assert_eq!(t, format!("{COMMENTED}enabled = false\n"));
    assert_eq!(undo(&t, &ch, &olds), COMMENTED);
    // Change a value, drop a key, add one: comments and the order of the rest stay.
    let ch = vec![(
        "term".to_string(),
        Some(as_setup_sends(COMMENTED, |r| {
            r.workspace = Some("games".into());
            r.floating = None;
            r.fullscreen = Some(true);
        })),
        None,
    )];
    let (t, olds) = set_rules(COMMENTED, &ch).unwrap();
    assert_eq!(t, "[[window_rule]]\n# the terminal\nname = \"term\"   # short\nmatch = { app_id = \"^kitty$\" }\nworkspace = \"games\" # my workspace\nfullscreen = true\n");
    assert_eq!(luneo_wmconf::parse(&undo(&t, &ch, &olds)).unwrap(), luneo_wmconf::parse(COMMENTED).unwrap());
}

#[test]
fn names_are_exact_and_a_missing_delete_fails() {
    let text = "[[window_rule]]\nname = \" x \"\nmatch = { title = \"a\" }\n";
    assert!(set_rules(text, &[("x".into(), None, None)]).is_err(), "\"x\" is not \" x \"");
    let (t, _) = set_rules(text, &[(" x ".into(), None, None)]).unwrap();
    assert!(names(&t).is_empty());
    assert!(set_rules(FILE, &[("nope".into(), None, None)]).unwrap_err().contains("nope"));
    // A rule that doesn't pass wmconf (bad regex) is refused.
    assert!(set_rules(FILE, &[("x".into(), Some(json!({ "match": { "app_id": "(" } })), None)]).is_err());
}

#[test]
fn regexes_are_not_trimmed() {
    let mut f = form();
    f.title = " Mail ".into();
    let r = form_rule(&f, &[]).unwrap();
    assert_eq!(r.matches.title.unwrap().as_str(), " Mail ");
}

#[test]
fn not_an_array_of_tables_is_an_error() {
    assert!(set_rules("window_rule = 3\n", &[("a".into(), None, None)]).is_err());
}

fn form() -> Form {
    Form { name: "x".into(), app_id: "^kitty$".into(), enabled: true, ..Form::default() }
}

#[test]
fn form_errors_name_the_field() {
    let mut f = form();
    f.app_id = "^(kitty$".into();
    assert_eq!(form_rule(&f, &[]).unwrap_err().0, F::AppId);
    let mut f = form();
    f.title = "[".into();
    assert_eq!(form_rule(&f, &[]).unwrap_err().0, F::Title);
    let mut f = form();
    f.app_id.clear();
    assert_eq!(form_rule(&f, &[]).unwrap_err().0, F::AppId);
    let mut f = form();
    f.size = "12x".into();
    assert_eq!(form_rule(&f, &[]).unwrap_err().0, F::Size);
    assert_eq!(form_rule(&form(), &["x"]).unwrap_err().0, F::Name);
    let mut f = form();
    f.name = "  ".into();
    assert_eq!(form_rule(&f, &[]).unwrap_err().0, F::Name);
}

#[test]
fn form_builds_the_rule() {
    let mut f = form();
    f.title = "^World of Warcraft$".into();
    f.workspace = " games ".into();
    f.output = "desc:Example Corp".into();
    f.fullscreen = Some(true);
    f.size = "800x600".into();
    let r = form_rule(&f, &["other"]).unwrap();
    assert_eq!(r.workspace.as_deref(), Some("games"));
    assert_eq!(r.output.as_deref(), Some("desc:Example Corp"));
    assert_eq!(r.size, Some(Size { w: 800, h: 600 }));
    assert!(r.applies("kitty", "World of Warcraft"));
    assert!(!r.applies("kitty", "World of Warcraft 2"));
}

#[test]
fn escaped_window_names_match_exactly() {
    for s in ["org.gnome.Nautilus", "Foo (1) [x] $5 a+b?", "steam_app_123"] {
        let p = Pattern::new(&format!("^{}$", regex_escape(s))).unwrap();
        assert!(p.is_match(s), "{s}");
        assert!(!p.is_match(&format!("{s}x")), "{s}");
    }
    assert_eq!(name_of("org.gnome.Nautilus"), "org-gnome-nautilus");
    assert_eq!(name_of("..."), "rule");
}

#[test]
fn cycling_choices() {
    let mut f = form();
    f.workspaces = vec!["a".into(), "b".into()];
    cycle(&mut f, F::Workspace, 1);
    assert_eq!(f.workspace, "a");
    cycle(&mut f, F::Workspace, -1);
    assert_eq!(f.workspace, "");
    cycle(&mut f, F::Workspace, -1);
    assert_eq!(f.workspace, "b");
    cycle(&mut f, F::Fullscreen, 1);
    assert_eq!(f.fullscreen, Some(true));
    cycle(&mut f, F::Fullscreen, 1);
    assert_eq!(f.fullscreen, Some(false));
    cycle(&mut f, F::Fullscreen, 1);
    assert_eq!(f.fullscreen, None);
}
