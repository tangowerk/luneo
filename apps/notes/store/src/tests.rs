use super::*;

/// A folder of its own for each test, gone afterwards.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> (Dir, Store) {
        let p = std::env::temp_dir().join(format!("luneo-notes-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        let s = Store::new(p.join("Notes"));
        (Dir(p), s)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_note_is_a_file_named_after_its_title() {
    let (_d, s) = Dir::new("create");
    assert!(s.notes().is_empty(), "no folder yet");
    let a = s.create("Haus", "# Balkon: Frühjahr/Sommer\n\nKästen messen #Garten\n").unwrap();
    assert_eq!(a.path, "Haus/Balkon Frühjahr Sommer.md");
    assert_eq!(s.create("Haus", "# Balkon: Frühjahr/Sommer\n").unwrap().path, "Haus/Balkon Frühjahr Sommer 2.md");
    let n = s.note(&a.path).unwrap();
    assert_eq!((n.title.as_str(), n.preview.as_str(), n.tags.clone(), n.folder()), ("Balkon: Frühjahr/Sommer", "Kästen messen #Garten", vec!["garten".to_string()], "Haus"));
    assert!(s.create("", "  \n").is_err());
    assert_eq!(s.folders(), ["Haus"]);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(s.root().join(&a.path).metadata().unwrap().permissions().mode() & 0o077, 0, "nobody else reads it");
    assert!(!std::fs::read_dir(s.root().join("Haus")).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with('.')), "nothing left behind");
}

#[test]
fn a_new_title_renames_only_files_luneo_named() {
    let (_d, s) = Dir::new("rename");
    let a = s.create(INBOX, "One\ntext").unwrap();
    let b = s.save(&a.path, "Two\ntext", a.stamp).unwrap();
    assert_eq!((b.path.as_str(), b.conflict), ("Inbox/Two.md", false));
    assert!(s.read(&a.path).is_err());
    std::fs::write(s.root().join("Inbox/mine.md"), "One\n").unwrap();
    let (_, st) = s.read("Inbox/mine.md").unwrap();
    assert_eq!(s.save("Inbox/mine.md", "Three\n", st).unwrap().path, "Inbox/mine.md");
}

#[test]
fn both_versions_stay() {
    let (_d, s) = Dir::new("conflict");
    let a = s.create(INBOX, "One\nmine").unwrap();
    std::fs::write(s.root().join(&a.path), "One\nfrom outside").unwrap();
    let b = s.save(&a.path, "One\nmine, changed", a.stamp).unwrap();
    assert!(b.conflict && b.path != a.path);
    assert_eq!(s.read(&a.path).unwrap().0, "One\nfrom outside");
    assert_eq!(s.read(&b.path).unwrap().0, "One\nmine, changed");
    // The same text from both sides is none, and a file deleted meanwhile comes back.
    let (t, _) = s.read(&a.path).unwrap();
    assert!(!s.save(&a.path, &t, a.stamp).unwrap().conflict);
    std::fs::remove_file(s.root().join(&a.path)).unwrap();
    assert_eq!(s.save(&a.path, "One\nlast", a.stamp).unwrap().path, a.path);
}

#[test]
fn nothing_outside_the_folder() {
    let (d, s) = Dir::new("outside");
    std::fs::write(d.0.join("secret.md"), "x").unwrap();
    s.create("", "In").unwrap();
    std::os::unix::fs::symlink(&d.0, s.root().join("link")).unwrap();
    for p in ["../secret.md", "/etc/passwd", "link/secret.md", ".trash/a.md", "a/../../secret.md", "", "In.txt"] {
        assert!(s.read(p).is_err(), "{p}");
        assert!(s.trash(p).is_err(), "{p}");
    }
    assert!(s.create("../x", "a").is_err());
    assert_eq!(s.notes().len(), 1);
    std::fs::write(s.root().join("bin.md"), [0xff, 0xfe]).unwrap();
    assert!(s.read("bin.md").is_err(), "what isn't text is left alone");
}

#[test]
fn trash_and_back() {
    let (_d, s) = Dir::new("trash");
    let a = s.create("Haus", "One").unwrap();
    let k = s.trash(&a.path).unwrap();
    assert!(s.notes().is_empty());
    assert_eq!(s.trashed(), [(k.clone(), "One".to_string())]);
    s.create("Haus", "One").unwrap();
    assert_eq!(s.restore(&k).unwrap(), "Haus/One 2.md");
    assert!(s.trashed().is_empty() && s.restore(&k).is_err() && s.restore("../x.md").is_err());
    s.trash("Haus/One 2.md").unwrap();
    s.sweep(SystemTime::now() + KEEP - Duration::from_secs(60));
    assert_eq!(s.trashed().len(), 1);
    s.sweep(SystemTime::now() + KEEP + Duration::from_secs(60));
    assert!(s.trashed().is_empty());
}

#[test]
fn places_follow_the_directory() {
    for (key, to) in [
        ("", "Inbox"), ("~", "Terminal"), ("~/projects", "Terminal/projects"), ("~/projects/site/src", "Terminal/projects/site/src"), ("~/.config/x y", "Terminal/_config/x y"),
        ("/etc/", "Terminal/_system/etc"), ("/", "Terminal/_system"), ("app:firefox", "Apps/firefox"), ("web:a/b", "Apps/a b"),
    ] {
        assert_eq!(place(key), to, "{key}");
    }
    let (_d, s) = Dir::new("places");
    assert!(s.create(&place("~/../x"), "a").is_err());
}

#[test]
fn notes_of_named_projects_move_to_their_directory() {
    let (d, s) = Dir::new("settle");
    let backup = d.0.join("backup");
    assert_eq!(s.settle_places(&backup).unwrap(), None);
    let one = s.create("Projects/site 2", "Eins").unwrap().path;
    s.create("Projects/site 2/Mein Ordner", "Zwei").unwrap();
    s.create("Projects/Home", "Drei").unwrap();
    s.create("Projects/Eigenes", "Vier").unwrap();
    s.create("Apps/vidlib", "Fünf").unwrap();
    s.set_list("~/b/site", Some(&one)).unwrap();
    let old = [("~/b/site", "Projects/site 2"), ("~", "Projects/Home"), ("app:vidlib", "Apps/vidlib"), ("~/leer", "Projects/leer")];
    s.write_own("places.json", &old.map(|(a, b)| (a.to_string(), b.to_string())).into()).unwrap();
    assert_eq!(s.settle_places(&backup).unwrap(), Some(3));
    let mut now: Vec<String> = s.notes().into_iter().map(|n| n.path).collect();
    now.sort();
    assert_eq!(now, ["Apps/vidlib/Fünf.md", "Projects/Eigenes/Vier.md", "Terminal/Drei.md", "Terminal/b/site/Eins.md", "Terminal/b/site/Mein Ordner/Zwei.md"]);
    assert_eq!(s.list("~/b/site").as_deref(), Some("Terminal/b/site/Eins.md"));
    assert!(!s.root().join("Projects/site 2").exists());
    assert_eq!(Store::new(&backup).notes().len(), 5);
    assert_eq!(s.settle_places(&backup).unwrap(), None, "once");
}

#[test]
fn moves_and_searches() {
    let (_d, s) = Dir::new("move");
    let a = s.create(INBOX, "Linsensuppe\nKreuzkümmel #kochen").unwrap();
    assert_eq!(s.move_to(&a.path, "Kochen").unwrap(), "Kochen/Linsensuppe.md");
    let n = s.note("Kochen/Linsensuppe.md").unwrap();
    assert!(text::score("linsen", &n) > text::score("kreuz", &n));
    assert!(text::score("#koch suppe", &n).is_some());
    assert_eq!(text::score("#suppe", &n), None);
    assert_eq!(text::score("linsen fehlt", &n), None);
}

#[test]
fn tags_of_a_text() {
    assert_eq!(text::tags("# Kopf\n#Eins, (#zwei) a#b #3 # x\n```\n#code\n```\n#eins #drei-vier"), ["eins", "zwei", "drei-vier"]);
    assert_eq!(text::title("\n- [x] Einkaufen\nmehr"), "Einkaufen");
    assert_eq!(text::title("#tag vorn"), "#tag vorn");
    for (l, p) in [("***~~Steine~~*** und *Kies*", "Steine und Kies"), ("2*3 * 4 `x`", "2*3 * 4 x"), ("[Anleitung](https://a.de/b) [x](y) [", "Anleitung [x](y) ["), ("**Ü**", "Ü")] {
        assert_eq!(text::plain(l), p);
    }
    assert_eq!(clean("..."), "Note");
    assert!(clean(&"ü".repeat(400)).len() < 200);
}

#[test]
fn old_notes_move_once() {
    let (d, s) = Dir::new("old");
    let f = d.0.join("workspace-notes.json");
    std::fs::write(&f, r#"{"~/p/site":{"notes":[{"id":1,"text":"first","by":"","t":1000},{"id":2,"text":"second","t":2000}],
        "list":{"title":"Todo","items":["one","two"],"t":3000}},"general":{"notes":[{"id":1,"text":"g","t":1}]},
        "archive":{"notes":[{"id":1,"text":"z","t":1}]},"app:x":{"notes":[]}}"#).unwrap();
    // One that was moved before it was broken off.
    s.create(&place("~/p/site"), "first").unwrap();
    assert_eq!(move_in(&s, &f, "general").unwrap(), Some(Moved { notes: 5 }));
    let mut p: Vec<_> = s.notes().into_iter().map(|n| n.path).collect();
    p.sort();
    assert_eq!(p, ["Inbox/g.md", "Older notes/z.md", "Terminal/p/site/Todo.md", "Terminal/p/site/first.md", "Terminal/p/site/second.md"]);
    assert_eq!(s.read("Terminal/p/site/Todo.md").unwrap().0, "# Todo\n\n- [ ] one\n- [ ] two\n");
    assert_eq!(s.list("~/p/site").as_deref(), Some("Terminal/p/site/Todo.md"));
    assert_eq!(s.note("Terminal/p/site/second.md").unwrap().changed, UNIX_EPOCH + Duration::from_secs(2));
    assert!(!f.exists() && d.0.join("workspace-notes.json.before-notes-app").exists());
    assert_eq!(move_in(&s, &f, "general").unwrap(), None);
}

#[test]
fn the_documents_folder() {
    let h = Path::new("/home/user");
    assert_eq!(documents("# x\nXDG_DOCUMENTS_DIR=\"$HOME/Dokumente\"\n", h), Path::new("/home/user/Dokumente"));
    assert_eq!(documents("XDG_DOCUMENTS_DIR=\"$HOME/\"", h), Path::new("/home/user/Documents"));
    assert_eq!(documents("XDG_DOCUMENTS_DIR=\"/data/d\"", h), Path::new("/data/d"));
    assert_eq!(documents("", h), Path::new("/home/user/Documents"));
}

#[test]
fn tasks_are_changed_in_their_line() {
    let (_d, s) = Dir::new("tasks");
    let p = s.add_task("Projects/x", "Eins\n @2026-12-28").unwrap().path;
    assert_eq!(p, "Projects/x/Tasks.md");
    s.add_task("Projects/x", "Zwei").unwrap();
    s.add_task("Projects/x", "Eins").unwrap();
    let t = s.read(&p).unwrap().0;
    assert_eq!(t, "# Tasks\n\n- [ ] Eins @2026-12-28\n- [ ] Zwei\n- [ ] Eins\n");
    // The place is old: the line is found by what it says, and only a whole one.
    s.change_line(&p, 2, "- [ ] Eins", "- [x] Eins").unwrap();
    assert_eq!(s.read(&p).unwrap().0, "# Tasks\n\n- [ ] Eins @2026-12-28\n- [ ] Zwei\n- [x] Eins\n");
    assert!(s.change_line(&p, 0, "- [ ] Drei", "").is_err());
    assert!(s.add_task("", " ").is_err());
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really";

#[test]
fn pictures_stay_with_their_notes() {
    let (_d, s) = Dir::new("pictures");
    let f = s.keep_picture("Mein Bild (1)", PNG).unwrap();
    assert_eq!(f, "Pictures/Mein-Bild-1.png");
    assert_eq!(s.keep_picture("Mein Bild (1)", PNG).unwrap(), "Pictures/Mein-Bild-1 2.png".replace(' ', "-"), "no blank in a link");
    assert!(s.keep_picture("x", b"GIF89a").is_err());
    let line = Store::picture_line("Terminal/p", &f);
    assert_eq!(line, "![](../../Pictures/Mein-Bild-1.png)");
    let p = s.create("Terminal/p", &format!("# T\n{line}\n```\n{line}\n```\n![x](https://a.de/b.png) ![](../../../x.png)")).unwrap().path;
    assert!(s.picture("Terminal/p", text::picture(&line).unwrap()).is_some());
    assert_eq!(s.folders(), ["Terminal", "Terminal/p"], "the pictures' folder isn't one for notes");
    // Moved: found from there too; what is code or elsewhere stays as it is.
    let p = s.move_to(&p, "Inbox").unwrap();
    let t = s.read(&p).unwrap().0;
    assert_eq!(t, format!("# T\n![](../Pictures/Mein-Bild-1.png)\n```\n{line}\n```\n![x](https://a.de/b.png) ![](../../../x.png)"));
    let p = s.move_to(&p, "").unwrap();
    assert!(s.read(&p).unwrap().0.contains("\n![](Pictures/Mein-Bild-1.png)\n"));
}

#[test]
fn pictures_only_beneath_the_folder() {
    let (d, s) = Dir::new("beneath");
    std::fs::write(d.0.join("secret.png"), PNG).unwrap();
    s.make_folder("a/b c").unwrap();
    std::fs::write(s.root().join("a/b c/x (1).png"), PNG).unwrap();
    std::os::unix::fs::symlink(d.0.join("secret.png"), s.root().join("a/link.png")).unwrap();
    for l in ["../../secret.png", "../secret.png", "/etc/passwd", "file:///etc/passwd", "link.png", "%2e%2e/%2e%2e/secret.png", "../.trash/x.png", "", ".."] {
        assert_eq!(s.picture("a", l), None, "{l}");
    }
    for l in ["![](b%20c/x%20%281%29.png)", "![ü](<b c/x (1).png>) ", "![](./b c/x (1).png)"] {
        assert!(s.picture("a", text::picture(l).expect(l)).is_some(), "{l}");
    }
    for l in ["![](a", "[](a.png)", "![](a.png) x", "![]()", "![a]"] {
        assert_eq!(text::picture(l), None, "{l}");
    }
    assert_eq!(text::title("![](a.png)\n# Kopf"), "Kopf");
}

#[test]
fn the_trash_is_emptied_with_its_pictures() {
    let (_d, s) = Dir::new("empty");
    s.empty_trash().unwrap();
    let pic = |n: &str| s.keep_picture(n, PNG).unwrap();
    let (only, both, lost) = (pic("only"), pic("both"), pic("lost"));
    let note = |t: &str, f: &[&String]| s.create("Inbox", &format!("{t}\n{}", f.iter().map(|f| Store::picture_line("Inbox", f)).collect::<Vec<_>>().join("\n"))).unwrap().path;
    let (a, b) = (note("a", &[&only, &both]), note("b", &[&both]));
    s.trash(&a).unwrap();
    let there = |f: &String| s.root().join(f).exists();
    // Still in the trash: nothing goes.
    s.sweep(SystemTime::now());
    assert!(there(&only) && s.trashed().len() == 1);
    s.empty_trash().unwrap();
    assert_eq!(s.trashed(), []);
    assert!(!there(&only) && there(&both) && there(&lost), "only what no other note shows");
    assert_eq!(s.notes().len(), 1);
    s.trash(&b).unwrap();
    s.sweep(SystemTime::now() + KEEP + Duration::from_secs(9));
    assert!(!there(&both));
}
