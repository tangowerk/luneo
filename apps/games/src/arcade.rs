//! Arcade games: FBNeo's list of them (a file is only called "sf2"), and what a game's board draws.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::catalogue::{Drawn, System, Way};
use crate::{covers, library, state_dir};

pub const ID: &str = "arcade";
/// 15 MB (1.6 packed, but the server can be slow); only what is needed is kept.
const LIST: &str = "https://raw.githubusercontent.com/libretro/FBNeo/master/dats/FinalBurn%20Neo%20(ClrMame%20Pro%20XML%2C%20Arcade%20only).dat";
const STALE: Duration = Duration::from_secs(60 * 86_400);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    /// "Street Fighter II: The World Warrior (World 910522)".
    pub title: String,
    pub year: String,
    pub maker: String,
    /// The main version this one is a variant of.
    pub parent: Option<String>,
    pub size: [u16; 2],
    /// The monitor stood on its side.
    pub upright: bool,
}

pub type Table = HashMap<String, Info>;

static TABLE: RwLock<Option<Arc<Table>>> = RwLock::new(None);

fn kept() -> PathBuf {
    state_dir().join("arcade.tsv")
}

/// All games FBNeo knows, by file name; empty until the list was fetched.
pub fn table() -> Arc<Table> {
    if let Some(t) = TABLE.read().unwrap().as_ref() {
        return t.clone();
    }
    let t = Arc::new(read(&std::fs::read_to_string(kept()).unwrap_or_default()));
    *TABLE.write().unwrap() = Some(t.clone());
    t
}

pub fn wanted() -> bool {
    !kept().metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() < STALE)
}

/// Fetches the list. Blocking.
pub fn fetch() -> Result<(), String> {
    let list = parse(&String::from_utf8_lossy(&covers::get_within(LIST, Duration::from_secs(300))?));
    if list.len() < 1000 {
        return Err("The list of arcade games can't be read.".into());
    }
    library::write(&kept(), &text(&list))?;
    *TABLE.write().unwrap() = None;
    Ok(())
}

fn text(list: &BTreeMap<String, Info>) -> String {
    let mut s = String::new();
    for (name, i) in list {
        let up = if i.upright { "v" } else { "h" };
        s += &[name, i.parent.as_deref().unwrap_or(""), &i.year, &i.size[0].to_string(), &i.size[1].to_string(), up, &i.maker, &i.title].join("\t");
        s.push('\n');
    }
    s
}

fn read(text: &str) -> Table {
    let line = |l: &str| {
        let mut f = l.split('\t');
        let mut next = || f.next().map(String::from);
        let (name, parent, year) = (next()?, next()?, next()?);
        let size = [next()?.parse().ok()?, next()?.parse().ok()?];
        let (up, maker, title) = (next()?, next()?, next()?);
        Some((name, Info { title, year, maker, parent: Some(parent).filter(|p| !p.is_empty()), size, upright: up == "v" }))
    };
    text.lines().filter_map(line).collect()
}

/// The list has one element per line.
fn parse(xml: &str) -> BTreeMap<String, Info> {
    let clean = |s: &str| {
        let s = s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&");
        s.replace(['\t', '\n'], " ").trim().to_string()
    };
    let attr = |l: &str, k: &str| Some(clean(l.split_once(&format!(" {k}=\""))?.1.split('"').next()?));
    let inner = |l: &str, k: &str| Some(clean(l.strip_prefix(&format!("<{k}>"))?.strip_suffix(&format!("</{k}>"))?));
    let (mut all, mut now) = (BTreeMap::new(), None::<(String, Info, bool)>);
    for l in xml.lines().map(str::trim) {
        if l.starts_with("<game ") {
            let bios = attr(l, "isbios").as_deref() == Some("yes");
            now = attr(l, "name").map(|n| (n, Info { parent: attr(l, "cloneof"), ..Info::default() }, bios));
        } else if l == "</game>" {
            if let Some((n, i, false)) = now.take().filter(|g| !g.1.title.is_empty()) {
                all.insert(n, i);
            }
        } else if let Some((_, i, _)) = &mut now {
            if let Some(s) = inner(l, "description") {
                i.title = s;
            } else if let Some(s) = inner(l, "year") {
                i.year = s;
            } else if let Some(s) = inner(l, "manufacturer") {
                i.maker = s;
            } else if l.starts_with("<video ") {
                i.upright = attr(l, "orientation").as_deref() == Some("vertical");
                i.size = ["width", "height"].map(|k| attr(l, k).and_then(|v| v.parse().ok()).unwrap_or(0));
            }
        }
    }
    all
}

/// The name to show for a file's name: the list's for an arcade game.
pub fn full(s: &System, name: &str) -> String {
    if s.id == ID { table().get(name).map(|i| i.title.clone()) } else { None }.unwrap_or_else(|| name.to_string())
}

/// Whether the board's monitor stood on its side: such a game has more lines than the TV set.
pub fn upright(s: &System, name: &str) -> bool {
    s.id == ID && table().get(name).is_some_and(|i| i.upright)
}

/// What the search looks at: title, maker, year and the file's name.
pub fn words(name: &str) -> String {
    table().get(name).map_or(name.to_string(), |i| format!("{} {} {} {name}", i.title, i.maker, i.year))
}

/// Whether the search shows it: main versions, and variants whose main version isn't in `have`. All while the list isn't there.
pub fn shown(name: &str, have: &HashSet<String>) -> bool {
    let t = table();
    t.is_empty() || t.get(name).is_some_and(|i| i.parent.as_ref().is_none_or(|p| !have.contains(p)))
}

/// All versions of a game, the main one first.
pub fn versions(name: &str) -> Vec<String> {
    let t = table();
    let Some(i) = t.get(name) else { return Vec::new() };
    let main = i.parent.clone().unwrap_or_else(|| name.to_string());
    let mut l: Vec<String> = t.iter().filter(|(_, i)| i.parent.as_ref() == Some(&main)).map(|(n, _)| n.clone()).collect();
    l.sort();
    l.insert(0, main);
    l
}

/// What the core says about a game.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Board {
    pub size: [u16; 2],
    pub hz: f64,
    pub upright: bool,
}

/// Asks the core in a process of its own: it may crash with a damaged file.
pub fn board(core: &Path, title: &str, name: &str, file: &Path) -> Result<Board, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(me).arg("probe").arg(core).arg(file).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    let mut out = child.stdout.take().ok_or("no output")?;
    let read = std::thread::spawn(move || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut out, &mut s).map(|_| s)
    });
    let end = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(s) => break s,
            None if Instant::now() > end => {
                let _ = child.kill().and_then(|()| child.wait());
                return Err(format!("{title}: the emulator doesn't answer."));
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    let text = read.join().ok().and_then(Result::ok).unwrap_or_default();
    let line = text.lines().rev().find_map(|l| l.strip_prefix("probe: "));
    let board = match line.and_then(|l| serde_json::from_str::<Result<Board, String>>(l).ok()) {
        Some(r) => r.map_err(|e| format!("{title} can't start: {e}"))?,
        None => return Err(format!("{title}: the emulator can't read this file ({status}).")),
    };
    // Instead of refusing a game FBNeo shows a page about it, of this size.
    let known = table().get(name).map(|i| i.size);
    if board.size == [640, 480] && known.is_none_or(|s| s != board.size) {
        return Err(match known {
            None => format!("{title} can't start: FBNeo doesn't know a game of this name."),
            Some(_) => format!("{title} can't start: parts of it are missing, or the file belongs to another version of FBNeo."),
        });
    }
    Ok(board)
}

/// How the game goes on the TV set: mode, place of its picture, and how it is drawn. Its own lines and rate where they
/// fit, else as large as 480 lines allow.
pub fn on_tv(b: &Board) -> (String, [u16; 4], Drawn) {
    let [w, h] = b.size;
    // Some count both fields of an interlaced picture as one.
    let hz = if b.hz < 40.0 { b.hz * 2.0 } else { b.hz };
    let known = |mode: String| luneo_beam_proto::Mode::from_name(&mode).map(|_| mode);
    // Up to 288 lines as they are; about 480 interlaced. Nothing between has a signal of its own.
    let fits = !b.upright && (200..=720).contains(&w) && (h <= 288 || (440..=480).contains(&h));
    let (wide, lines) = (w.next_multiple_of(2), if h <= 288 { h.max(240) } else { 480 });
    if let Some(mode) = known(format!("{wide}x{lines}@{hz}")).filter(|_| fits) {
        return (mode, [(wide - w) / 2, (lines - h) / 2, w, h], Drawn::Own);
    }
    // Scaled: 3:4 in the middle of the 4:3 screen, or all of it.
    let (lines, usual, picture, drawn) = if b.upright { (240, "240p60", [157, 0, 406, 240], Drawn::Upright) } else { (480, "480i60", [0, 0, 720, 480], Drawn::Scaled) };
    (known(format!("720x{lines}@{hz}")).unwrap_or(usual.into()), picture, drawn)
}

pub fn way(b: &Board) -> Way {
    let (mode, picture, drawn) = on_tv(b);
    // Leaked once per run of the launcher: the catalogue's are constants.
    Way { mode: mode.leak(), picture, audio_ms: 48, fixed: FIXED, cut: None, drawn }
}

/// Never turned by the core itself: RetroArch does it.
pub const FIXED: &[(&str, &str)] = &[("fbneo-vertical-mode", "disabled"), ("fbneo-frameskip-type", "disabled")];

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"
	<game isbios="yes" name="neogeo" sourcefile="neogeo/d_neogeo.cpp">
		<description>Neo Geo [BIOS only]</description>
	</game>
	<game name="moss" sourcefile="x.cpp">
		<description>Moss &amp; Stone (World 910522)</description>
		<year>1991</year>
		<manufacturer>Acme</manufacturer>
		<rom name="a.bin" size="1" crc="0"/>
		<video type="raster" orientation="horizontal" width="384" height="224" aspectx="4" aspecty="3"/>
	</game>
	<game name="mossj" cloneof="moss" romof="moss" sourcefile="x.cpp">
		<description>Moss &amp; Stone (Japan 910522)</description>
		<year>1991</year>
		<manufacturer>Acme</manufacturer>
		<video type="raster" orientation="vertical" width="224" height="256" aspectx="3" aspecty="4"/>
	</game>"#;

    #[test]
    fn the_list() {
        let l = parse(XML);
        assert_eq!(l.keys().collect::<Vec<_>>(), ["moss", "mossj"], "no BIOS");
        assert_eq!((l["moss"].title.as_str(), l["moss"].size, l["moss"].upright), ("Moss & Stone (World 910522)", [384, 224], false));
        assert_eq!((l["mossj"].parent.as_deref(), l["mossj"].upright), (Some("moss"), true));
        assert_eq!(read(&text(&l)), l.into_iter().collect::<Table>());
    }

    #[test]
    fn games_on_the_tv_set() {
        let way = |w, h, hz, upright| way(&Board { size: [w, h], hz, upright });
        for (w, h, hz, mode, picture) in [
            (384, 224, 59.63, "384x240@59.63", [0, 8, 384, 224]),
            (384, 256, 55.0, "384x256@55", [0, 0, 384, 256]),
            (400, 254, 54.71, "400x254@54.71", [0, 0, 400, 254]),
            (512, 480, 30.0, "512x480@60", [0, 0, 512, 480]),
            (640, 448, 60.0, "640x480@60", [0, 16, 640, 448]),
        ] {
            let x = way(w, h, hz, false);
            assert_eq!((x.mode, x.picture, x.drawn), (mode, picture, Drawn::Own));
        }
        assert_eq!(way(496, 384, 60.0, false).picture, [0, 0, 720, 480]);
        assert_eq!(way(800, 600, 80.0, false).mode, "480i60");
        let up = way(256, 224, 59.63, true);
        assert_eq!((up.mode, up.picture, up.drawn), ("720x240@59.63", [157, 0, 406, 240], Drawn::Upright));
    }
}
