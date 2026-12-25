//! The games on this computer, what was played, and what runs now.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use luneo_wmconf::Flicker;
use serde::{Deserialize, Serialize};

use crate::catalogue::Norm;
use crate::game::Game;
use crate::{arcade, retroarch, state_dir, steam};

/// `games.toml` beside luneo.toml.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Conf {
    /// Where the games are; added ones are copied there.
    pub folder: String,
    /// Large collections (a NAS), only searched.
    pub collections: Vec<String>,
}

impl Default for Conf {
    fn default() -> Self {
        Conf { folder: "~/Games/Retro".into(), collections: Vec::new() }
    }
}

fn conf_path() -> PathBuf {
    luneo_wmconf::default_path().with_file_name("games.toml")
}

fn expand(p: &str) -> PathBuf {
    p.strip_prefix("~/").map_or_else(|| p.into(), |r| crate::home().join(r))
}

impl Conf {
    pub fn load() -> Result<Conf, String> {
        match std::fs::read_to_string(conf_path()) {
            Ok(t) => toml::from_str(&t).map_err(|e| format!("games.toml: {}", e.message())),
            Err(_) => Ok(Conf::default()),
        }
    }

    pub fn folder(&self) -> PathBuf {
        expand(&self.folder)
    }

    pub fn collections(&self) -> Vec<PathBuf> {
        self.collections.iter().map(|c| expand(c)).collect()
    }
}

/// Notes a folder as a collection; the rest of the file stays as it is.
pub fn add_collection(dir: &Path) -> Result<(), String> {
    let path = conf_path();
    let mut doc: toml_edit::DocumentMut = std::fs::read_to_string(&path).unwrap_or_default().parse().map_err(|e| format!("games.toml: {e}"))?;
    let list = doc.entry("collections").or_insert(toml_edit::value(toml_edit::Array::new())).as_array_mut().ok_or("games.toml: collections is no list")?;
    let dir = dir.display().to_string();
    if !list.iter().any(|v| v.as_str() == Some(&dir)) {
        list.push(dir);
        write(&path, &doc.to_string())?;
    }
    Ok(())
}

/// Readers never see half a file.
pub fn write(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let dir = path.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&tmp, text)).and_then(|()| std::fs::rename(&tmp, path)).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Played {
    /// Unix time, 0: never.
    pub last: u64,
    pub secs: u64,
    /// Chosen by hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub norm: Option<Norm>,
    /// On the monitor instead of the TV set.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub monitor: bool,
    /// Without the borders around the picture.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    /// Fills the monitor instead of being a window there.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub full: bool,
    /// The pixels a Steam game draws in its window; [0, 0]: as many as its place has.
    #[serde(skip_serializing_if = "is_own")]
    pub pixels: [u16; 2],
    /// A Steam game or an upright arcade game on the TV set: those are on the monitor otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub tv: bool,
    /// What an arcade game's board drew at the last start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board: Option<arcade::Board>,
    /// How a Steam game is shown there.
    #[serde(skip_serializing_if = "Look::is_default")]
    pub look: Look,
}

fn is_own(pixels: &[u16; 2]) -> bool {
    *pixels == [0, 0]
}

/// Usual resolutions for a game in a window, those larger than the monitor left out.
pub fn resolutions(monitor: Option<(u32, u32)>) -> Vec<[u16; 2]> {
    let all = [[1280, 720], [1280, 960], [1600, 1200], [1920, 1080], [2560, 1440]];
    let fits = |s: &[u16; 2]| monitor.is_none_or(|(w, h)| u32::from(s[0]) <= w && u32::from(s[1]) <= h);
    all.into_iter().filter(fits).collect()
}

impl Played {
    /// `prefers`: it is there unless the TV set was chosen.
    pub fn on_monitor(&self, prefers: bool) -> bool {
        if prefers { !self.tv } else { self.monitor }
    }

    pub fn put_on(&mut self, monitor: bool, prefers: bool) {
        if prefers { self.tv = !monitor } else { self.monitor = monitor }
    }
}

/// A Steam game's picture on the TV set.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    /// What the game draws; [0, 0]: the TV set's own pixels.
    pub size: [u16; 2],
    pub filter: Flicker,
    /// 576 lines at 50 Hz instead of 480 at 60.
    pub hz50: bool,
}

impl Default for Look {
    fn default() -> Self {
        Look { size: Look::SIZES[2], filter: Flicker::Light, hz50: false }
    }
}

impl Look {
    /// Those with square pixels are 4:3 as the TV set is.
    pub const SIZES: [[u16; 2]; 3] = [[0, 0], [800, 600], [1280, 960]];

    fn is_default(&self) -> bool {
        *self == Look::default()
    }

    pub fn mode(&self) -> &'static str {
        if self.hz50 { "576i50" } else { "480i60" }
    }
}

pub fn played() -> BTreeMap<PathBuf, Played> {
    std::fs::read(state_dir().join("played.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn change(path: &Path, f: impl FnOnce(&mut Played)) -> Result<(), String> {
    let mut all = played();
    f(all.entry(path.to_path_buf()).or_default());
    write(&state_dir().join("played.json"), &serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    /// Steam prepares it.
    Starts,
    #[default]
    Runs,
    /// Asleep while the Games window is used.
    Rests,
    /// Asked to quit.
    Ends,
    /// Asked long ago.
    Stuck,
}

/// What the launcher notes while a game runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Now {
    pub path: PathBuf,
    pub since: u64,
    pub pid: i32,
    #[serde(default)]
    pub monitor: bool,
    /// Its launcher opens the menu over the game on SIGUSR1; an older one would end by it.
    #[serde(default)]
    pub menu: bool,
    #[serde(default)]
    pub phase: Phase,
}

pub struct Running(Now);

impl Running {
    /// RetroArch without a game.
    pub fn menu() -> Result<Running, String> {
        let now = Now { path: "RetroArch".into(), since: now(), pid: std::process::id() as i32, monitor: true, menu: false, phase: Phase::Runs };
        write(&state_dir().join("running.json"), &serde_json::to_string(&now).map_err(|e| e.to_string())?)?;
        Ok(Running(now))
    }

    pub fn begin(game: &Game, monitor: bool) -> Result<Running, String> {
        let now = Now { path: game.path.clone(), since: now(), pid: std::process::id() as i32, monitor, menu: true, phase: Phase::Runs };
        write(&state_dir().join("running.json"), &serde_json::to_string(&now).map_err(|e| e.to_string())?)?;
        change(&now.path, |p| p.last = now.since)?;
        Ok(Running(now))
    }

    pub fn steam(path: PathBuf, monitor: bool) -> Result<Running, String> {
        let mut r = Running(Now { path, since: now(), pid: std::process::id() as i32, monitor, menu: false, phase: Phase::Runs });
        r.phase(Phase::Starts)?;
        change(&r.0.path, |p| p.last = r.0.since)?;
        Ok(r)
    }

    /// The menu needs a game that is there.
    pub fn phase(&mut self, p: Phase) -> Result<(), String> {
        if self.0.phase == p {
            return Ok(());
        }
        // Counted from its first picture on.
        if self.0.phase == Phase::Starts {
            self.0.since = now();
        }
        (self.0.phase, self.0.menu) = (p, p != Phase::Starts);
        write(&state_dir().join("running.json"), &serde_json::to_string(&self.0).map_err(|e| e.to_string())?)
    }

    pub fn now(&self) -> &Now {
        &self.0
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(state_dir().join("running.json"));
        // Steam counts its games' time itself.
        if self.0.path.is_relative() {
            return;
        }
        let secs = now().saturating_sub(self.0.since);
        if let Err(e) = change(&self.0.path, |p| p.secs += secs) {
            eprintln!("luneo-games: {e}");
        }
    }
}

/// The game that runs, if its launcher is alive.
pub fn running() -> Option<Now> {
    let now: Now = serde_json::from_slice(&std::fs::read(state_dir().join("running.json")).ok()?).ok()?;
    launcher(now.pid).then_some(now)
}

/// Whether this process is a launcher that is still there.
pub fn launcher(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|n| n.trim() == "luneo-games")
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub game: Game,
    /// Without what stands in brackets.
    pub title: String,
    pub played: Played,
    /// Quitting left a state to go on from.
    pub saved: bool,
    pub steam: Option<steam::Info>,
}

impl Entry {
    /// Whether it is played on the monitor.
    pub fn monitor(&self) -> bool {
        self.played.on_monitor(self.prefers_monitor())
    }

    pub fn prefers_monitor(&self) -> bool {
        self.steam.is_some() || arcade::upright(self.game.system, &self.game.name)
    }

    /// Whether it can be started now.
    pub fn here(&self) -> bool {
        self.steam.as_ref().is_none_or(|s| matches!(s.state, steam::State::Ready { .. }))
    }
}

/// "Legend of Zelda, The - A Link (USA) (Rev 1)" → "The Legend of Zelda - A Link".
pub fn title(name: &str) -> String {
    let t = name.split(['(', '[']).next().unwrap_or(name).trim();
    // File names can't have an "&" in the usual collections.
    let t = &if t.is_empty() { name } else { t }.replace(" _ ", " & ");
    let (main, rest) = t.split_once(" - ").map_or((t.as_str(), None), |(a, b)| (a, Some(b)));
    let main = match main.rsplit_once(", ") {
        Some((m, a @ ("The" | "A" | "An" | "Der" | "Die" | "Das"))) => format!("{a} {m}"),
        _ => main.to_string(),
    };
    rest.map_or(main.clone(), |r| format!("{main} - {r}"))
}

/// The title of a file's game, for what only knows the path.
pub fn title_of(path: &Path) -> String {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    title(&crate::catalogue::by_folder(path).map_or(name.to_string(), |s| arcade::full(s, &name)))
}

/// All files below `dir`, at most `depth` folders down.
fn files(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if kind.is_dir() && depth > 0 {
            files(&e.path(), depth - 1, out);
        } else if kind.is_file() || kind.is_symlink() {
            out.push(e.path());
        }
    }
}

/// The games on this computer: last played first, then by title.
pub fn load(conf: &Conf) -> Vec<Entry> {
    let mut played = played();
    let mut list = retro(conf, &mut played);
    list.extend(steams(&mut played));
    list.sort_by(|a, b| b.played.last.cmp(&a.played.last).then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())));
    list
}

fn steams(played: &mut BTreeMap<PathBuf, Played>) -> Vec<Entry> {
    let all = steam::root().map(|r| steam::games(&r)).unwrap_or_default();
    let entry = |o: steam::Owned| {
        let mut played = played.remove(&steam::path(o.info.id)).unwrap_or_default();
        (played.last, played.secs) = (played.last.max(o.last), o.secs);
        let game = Game { path: steam::path(o.info.id), name: o.name.clone(), system: &crate::catalogue::STEAM, norm: Norm::Ntsc };
        Entry { title: o.name, played, saved: false, steam: Some(o.info), game }
    };
    all.into_iter().map(entry).collect()
}

fn retro(conf: &Conf, played: &mut BTreeMap<PathBuf, Played>) -> Vec<Entry> {
    let mut all = Vec::new();
    files(&conf.folder(), 3, &mut all);
    let states = retroarch::home().join("states");
    all.iter()
        .filter_map(|p| Game::open(p, None, None).ok())
        .map(|mut game| {
            let played = played.remove(&game.path).unwrap_or_default();
            game.norm = played.norm.filter(|n| game.system.way(*n).is_some()).unwrap_or(game.norm);
            let saved = states.join(game.system.folder).join(format!("{}.state.auto", game.name)).is_file();
            Entry { title: title(&arcade::full(game.system, &game.name)), played, saved, steam: None, game }
        })
        .collect()
}

/// Every word of `q` is in `name`.
pub fn matches(name: &str, q: &str) -> bool {
    let name = name.to_lowercase();
    q.to_lowercase().split_whitespace().all(|w| name.contains(w))
}

/// The files of the collections that can be games, by name alone: opening each on a NAS takes too long.
pub fn collected(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for d in dirs {
        files(d, 6, &mut all);
    }
    all.retain(|p| {
        let n = p.to_string_lossy().to_lowercase();
        n.ends_with(".zip") || (!n.ends_with(".bin") && crate::catalogue::by_type(&n).is_some())
    });
    all.sort_by_cached_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    all
}

/// Copies a game into the folder of its system; returns its new place.
pub fn add(conf: &Conf, from: &Path) -> Result<PathBuf, String> {
    let game = Game::open(from, None, None)?;
    let dir = conf.folder().join(game.system.name);
    let to = dir.join(game.path.file_name().unwrap_or_default());
    if to.exists() {
        return Err(format!("{} is already there", game.name));
    }
    let tmp = dir.join(format!(".{}.part", game.name));
    let done = std::fs::create_dir_all(&dir).and_then(|()| std::fs::copy(&game.path, &tmp)).and_then(|_| std::fs::rename(&tmp, &to));
    done.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", game.name)
    })?;
    // A variant has only the parts that differ.
    let main = arcade::versions(&game.name).into_iter().next().filter(|m| game.system.id == arcade::ID && *m != game.name);
    if let Some(from) = main.map(|m| from.with_file_name(format!("{m}.zip"))).filter(|f| f.is_file() && !dir.join(f.file_name().unwrap_or_default()).exists()) {
        add(conf, &from)?;
    }
    Ok(to)
}

/// How many games each system has that can be started.
pub fn counts(list: &[Entry]) -> HashMap<&'static str, usize> {
    list.iter().filter(|e| e.here()).fold(HashMap::new(), |mut m, e| {
        *m.entry(e.game.system.id).or_default() += 1;
        m
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        for (name, want) in [
            ("Legend of Zelda, The - A Link to the Past (USA)", "The Legend of Zelda - A Link to the Past"),
            ("Pop'n TwinBee - Rainbow Bell Adventures (Europe)", "Pop'n TwinBee - Rainbow Bell Adventures"),
            ("Kirby's Adventure (USA) (Rev 1)", "Kirby's Adventure"),
            ("Me, Myself (Europe)", "Me, Myself"),
            ("Owl _ Bear (World)", "Owl & Bear"),
            ("(odd)", "(odd)"),
        ] {
            assert_eq!(title(name), want);
        }
    }

    #[test]
    fn adding_and_finding() {
        let dir = std::env::temp_dir().join(format!("luneo-games-lib-{}", std::process::id()));
        let conf = Conf { folder: dir.join("mine").display().to_string(), collections: vec![dir.join("nas").display().to_string()] };
        std::fs::create_dir_all(dir.join("nas/deep")).unwrap();
        std::fs::write(dir.join("nas/deep/Moss Castle (Europe).d64"), "x").unwrap();
        std::fs::write(dir.join("nas/notes.txt"), "x").unwrap();
        std::fs::write(dir.join("nas/disc.bin"), "x").unwrap();
        let found = collected(&conf.collections());
        assert_eq!(found.len(), 1);
        assert!(matches("Moss Castle (Europe).d64", "cas mo") && !matches("Moss Castle", "castles"));
        let to = add(&conf, &found[0]).unwrap();
        assert_eq!(to, dir.join("mine/Commodore 64/Moss Castle (Europe).d64"));
        assert!(add(&conf, &found[0]).is_err(), "twice");
        assert!(add(&conf, &dir.join("nas/notes.txt")).is_err());
        let list = retro(&conf, &mut BTreeMap::new());
        assert_eq!((list.len(), list[0].title.as_str(), list[0].game.norm), (1, "Moss Castle", Norm::Pal));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn resolutions_up_to_the_monitors() {
        assert_eq!(resolutions(Some((1920, 1200))), [[1280, 720], [1280, 960], [1600, 1200], [1920, 1080]]);
        assert_eq!(resolutions(None).len(), 5);
        // Files from before have none, and it is written only when chosen.
        let p: Played = serde_json::from_str(r#"{"full":false}"#).unwrap();
        assert_eq!(p.pixels, [0, 0]);
        assert!(!serde_json::to_string(&p).unwrap().contains("pixels"));
    }
}
