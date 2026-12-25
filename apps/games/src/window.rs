//! The window: systems left, the games as a list right, a page per game. Games run in their own unit and stay when it closes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use luneo_wmconf::Flicker;
use luneo_kit::draw::{centred, fit, icon, mix, tint, ui};
use luneo_kit::images::Fit;
use luneo_kit::input::{Edit, Input};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Hits, Options, Paste, Pointer, ThemeArgs};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};

use crate::catalogue::{self, Norm, SYSTEMS, System};
use crate::library::{self, Conf, Entry, Look, Now};
use crate::joypad::{Press, Reader};
use crate::pad::{self, BUTTONS, NOTHING};
use crate::engine::{self, Index, Settings, State};
use crate::library::Phase;
use crate::steam::{self, State as Steam};
use crate::{arcade, covers, debug, launch, procs, program, retroarch, screen};

const NARROW: f32 = 700.0;
const SIDE_W: f32 = 320.0;
const FIND_H: f32 = 60.0;
const BAR_H: f32 = 76.0;
/// What the controller's buttons do, below everything.
const HINT_H: f32 = 34.0;
const LABEL: f32 = 44.0;
const ROW: f32 = 64.0;
/// Rows of the search in the collections.
const MOST: usize = 60;

#[derive(Clone, PartialEq, Debug)]
enum Page {
    List(Option<&'static str>),
    Game(PathBuf),
    /// What the controller's buttons do in a game.
    Pad(PathBuf),
    Find,
    /// RetroArch: its cores, files and settings.
    Engine,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Sort {
    Title,
    Last,
    Time,
}

#[derive(Clone, PartialEq, Debug)]
enum Hit {
    Find,
    ClearFind,
    Go(Page),
    Back,
    Start(PathBuf, bool),
    /// Asks first when that loses something.
    Quit,
    /// Goes on with a game that rests.
    Wake,
    /// The menu over the game.
    Menu,
    /// Load a Steam game, and stop loading it.
    SteamInstall(u32),
    SteamCancel(u32),
    /// Steam's own page of it.
    SteamPage(u32),
    /// Fill the monitor or not.
    Full(PathBuf, bool),
    /// The picture on the TV set.
    Look(PathBuf, Look),
    Pixels(PathBuf, [u16; 2]),
    /// Steam's own controller for the game.
    Input(u32, bool),
    Norm(PathBuf, Norm),
    /// On the monitor?
    Screen(PathBuf, bool),
    /// Without the borders?
    Cut(PathBuf, bool),
    /// Moves the picture of a mode; by nothing: back to the middle.
    Move(String, [i16; 2]),
    /// Change the buttons for all games of the system?
    PadAll(bool),
    PadOpen(usize),
    PadSet(PathBuf, usize, &'static str),
    PadReset(PathBuf),
    Add(PathBuf),
    ClearNote,
    Sort(Sort),
    /// A core: fetch it (again), all that are old, swap it with the one before, throw it away.
    Fetch(&'static str),
    FetchAll,
    Before(&'static str),
    Remove(&'static str),
    Install,
    Settings(Settings),
    OpenRetroArch,
    ResetRetroArch,
    /// Answers to "a game is running": quit it and start the other one, or only quit it, or neither.
    Switch,
    QuitOnly,
    Stay,
    /// The question itself: clicks on it do nothing.
    Question,
}

/// Another game is wanted while one runs, or that one is to quit.
struct Ask {
    /// `None`: nothing starts afterwards.
    path: Option<PathBuf>,
    resume: bool,
    /// The launcher that was told to quit, and when: the other game starts once it is gone.
    waits: Option<(i32, Instant)>,
}

struct Games {
    conf: Conf,
    list: Vec<Entry>,
    ready: bool,
    now: Option<Now>,
    /// Whether a TV set is there, once known.
    tv: Option<bool>,
    /// The largest monitor's pixels.
    pixels: Option<(u32, u32)>,
    pad_all: bool,
    pad_open: Option<usize>,
    /// Asked to start, the launcher hasn't said it runs yet.
    starting: Option<(PathBuf, Instant)>,
    ask: Option<Ask>,
    engine: Engine,
    /// Cores on their way.
    fetching: HashSet<&'static str>,
    installing: bool,
    /// Steam games that were asked for, and those on their way: percent, seconds left.
    wanted: HashSet<u32>,
    loads: HashMap<u32, (u8, u64)>,
    /// Steam said yes to these; its files say so a moment later.
    agreed: HashMap<u32, Instant>,
    /// Being thrown away.
    stopping: HashSet<u32>,
    watching: bool,
    settings: Settings,
    /// Order of the list, and whether turned round.
    sort: (Sort, bool),
    page: Page,
    /// Where one came from: scrolled how far, what was selected.
    trail: Vec<(Page, f32, Option<Hit>)>,
    find: Input,
    finding: bool,
    /// The files of the collections, once somebody searched.
    collected: Option<Arc<Vec<PathBuf>>>,
    /// File names of the arcade games among them.
    boards: Arc<HashSet<String>>,
    /// The list of arcade games is on its way, or didn't come.
    naming: bool,
    collecting: bool,
    adding: HashSet<PathBuf>,
    /// Added since the last typing: stay where they were clicked, so the rows don't move under the pointer.
    added: HashSet<PathBuf>,
    scroll: f32,
    max: f32,
    /// What the arrow keys and the controller reach, and where in the page it is (x, y, w, h).
    cells: Vec<(Hit, [f32; 4])>,
    sel: Option<usize>,
    /// What `sel` stands on: it may be somewhere else in the next frame.
    want: Option<Hit>,
    /// Listens while the window has the focus.
    pads: Option<Reader>,
    /// The controller was used last: something is always selected, and its buttons are explained.
    padded: bool,
    /// Where the pointer was last: a window that comes back under it hears of it without any movement.
    pointed: Option<(f32, f32)>,
    follow: bool,
    hits: Hits<Hit>,
    hover: Option<Hit>,
    press: Option<(f32, f32, Hit)>,
    note: Option<String>,
    note_at: Instant,
    ticking: bool,
}

/// What the RetroArch page shows, read off the drawing thread.
#[derive(Default)]
struct Engine {
    version: Option<String>,
    cores: Vec<(&'static str, Vec<&'static str>, State)>,
    /// `None`: not asked yet or no answer.
    server: Option<Index>,
    ready: bool,
}

impl Engine {
    fn old(&self, core: &str, state: &State) -> bool {
        matches!((state, self.server.as_ref().and_then(|s| s.get(core))), (State::Own { crc, .. }, Some((_, new))) if crc != new)
    }
}

/// Where a page is written.
struct Col {
    x: f32,
    w: f32,
    y: f32,
    top: f32,
    bottom: f32,
}

impl Col {
    fn sees(&self, h: f32) -> bool {
        self.y + h > self.top && self.y < self.bottom
    }
}

fn span(secs: u64) -> String {
    match secs / 60 {
        0 => "less than a minute".into(),
        m if m < 60 => format!("{m} min"),
        m => format!("{} h {} min", m / 60, m % 60),
    }
}

fn ago(last: u64) -> String {
    match library::now().saturating_sub(last) / 86_400 {
        0 => "in the last 24 hours".into(),
        1 => "yesterday".into(),
        d if d < 60 => format!("{d} days ago"),
        d => format!("{} months ago", d / 30),
    }
}

/// `ago` for a column.
fn when(last: u64) -> String {
    match library::now().saturating_sub(last) {
        _ if last == 0 => "never".into(),
        s if s < 3600 => "just now".into(),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        _ => ago(last),
    }
}

/// What stands in brackets in a file's name: "(Europe) (En,Fr) [!]" → "Europe · En, Fr".
fn tags(name: &str) -> String {
    let all = name.split(['(', '[']).skip(1).map(|g| g.split([')', ']']).next().unwrap_or("").split(',').map(str::trim).collect::<Vec<_>>().join(", "));
    all.filter(|g| g.chars().any(char::is_alphanumeric)).collect::<Vec<_>>().join(" · ")
}

/// "Capcom · 1991", of an arcade game.
fn made(name: &str) -> String {
    arcade::table().get(name).map_or(String::new(), |i| [i.maker.as_str(), &i.year].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "))
}

/// What stands under a game's title: "Europe · En, Fr", of an arcade game "Capcom · 1991 · World 910522".
fn about(s: &System, name: &str) -> String {
    let table = arcade::table();
    let Some(i) = table.get(name).filter(|_| s.id == arcade::ID) else { return tags(name) };
    [made(name), tags(&i.title)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
}

fn doing(n: &Now) -> &'static str {
    match n.phase {
        Phase::Starts => "Starting",
        Phase::Runs => "Running",
        Phase::Rests => "Paused",
        Phase::Ends => "Quitting",
        Phase::Stuck => "Doesn't quit",
    }
}

fn quit_word(n: &Now) -> &'static str {
    match n.phase {
        Phase::Starts => "Cancel",
        Phase::Stuck => "Force quit",
        _ if steam::id(&n.path).is_some() => "Quit",
        _ => "Save and quit",
    }
}

fn norm_name(n: Norm) -> &'static str {
    match n {
        Norm::Pal => "PAL",
        Norm::Ntsc => "NTSC",
    }
}

impl Games {
    fn new(page: Page) -> Games {
        Games {
            conf: Conf::default(), list: Vec::new(), ready: false, now: None, tv: None, pixels: None, pad_all: false, pad_open: None, starting: None, ask: None, engine: Engine::default(), fetching: HashSet::new(), installing: false, wanted: HashSet::new(), loads: HashMap::new(), agreed: HashMap::new(), stopping: HashSet::new(), watching: false, settings: engine::settings(), sort: (Sort::Last, false), page, trail: Vec::new(), find: Input::new(1), finding: false,
            collected: None, boards: Arc::default(), naming: false, collecting: false, adding: HashSet::new(), added: HashSet::new(), scroll: 0.0, max: 0.0, cells: Vec::new(), sel: None, want: None, pads: None, padded: false, pointed: None, follow: false, hits: Hits::default(),
            hover: None, press: None, note: None, note_at: Instant::now(), ticking: false,
        }
    }

    fn say(&mut self, cx: &mut Cx<Self>, s: String) {
        self.note = Some(s);
        self.note_at = Instant::now();
        cx.after(Duration::from_millis(6100), |a: &mut Games, cx| {
            if a.note_at.elapsed() >= Duration::from_secs(6) {
                a.note = None;
                cx.redraw();
            }
        });
        cx.redraw();
    }

    /// Reads the games again; missing covers follow.
    fn reload(&mut self, cx: &mut Cx<Self>) {
        let read = || {
            let conf = Conf::load();
            let list = library::load(conf.as_ref().unwrap_or(&Conf::default()));
            (conf, list, library::running(), screen::tv(), screen::monitor())
        };
        cx.spawn(read, |a: &mut Games, cx, (conf, list, now, tv, pixels)| {
            match conf {
                Ok(c) => a.conf = c,
                Err(e) => a.say(cx, e),
            }
            (a.list, a.tv, a.pixels) = (list, Some(tv), pixels);
            a.agree();
            a.names(cx);
            a.set_now(now);
            if !std::mem::replace(&mut a.ready, true) {
                a.covers(cx);
            }
            a.tick(cx);
            a.watch(cx);
            cx.show();
        });
    }

    fn set_now(&mut self, now: Option<Now>) {
        if now.is_some() || self.starting.as_ref().is_some_and(|s| s.1.elapsed() > Duration::from_secs(20)) {
            self.starting = None;
        }
        // Its page has other buttons now.
        if now.as_ref().map(|n| n.phase) != self.now.as_ref().map(|n| n.phase) && matches!(self.page, Page::Game(_)) {
            (self.sel, self.want) = (None, None);
        }
        self.now = now;
    }

    /// While a game runs or starts, looks every second whether that is still so.
    fn tick(&mut self, cx: &mut Cx<Self>) {
        if self.ticking || (self.now.is_none() && self.starting.is_none() && self.ask.is_none()) {
            return;
        }
        self.ticking = true;
        let switching = self.ask.as_ref().is_some_and(|a| a.waits.is_some());
        cx.after(Duration::from_millis(if switching { 200 } else { 1000 }), |a: &mut Games, cx| {
            a.ticking = false;
            let (now, starting) = (library::running(), a.starting.is_some());
            let ended = a.now.is_some() && now.is_none();
            // The minutes in the bar.
            let minute = now.as_ref().is_some_and(|n| library::now().saturating_sub(n.since) % 60 == 0);
            if now != a.now || minute || starting {
                a.set_now(now);
                cx.redraw();
            }
            if ended {
                // Its page has other buttons now: "Continue" is the one to begin with.
                (a.sel, a.want) = (None, None);
                a.reload(cx);
            }
            a.asked(cx);
            a.tick(cx);
        });
    }

    /// Goes on with the question once the running game is gone.
    fn asked(&mut self, cx: &mut Cx<Self>) {
        match self.ask.as_ref().map(|a| a.waits) {
            // Its launcher puts the TV set back after the game: the next one has to wait for that.
            Some(Some((pid, _))) if !library::launcher(pid) => {
                let Some(a) = self.ask.take() else { return };
                self.now = None;
                if let Some(p) = a.path {
                    self.start(cx, p, a.resume);
                }
            }
            Some(Some((_, at))) if at.elapsed() > Duration::from_secs(20) => {
                self.ask = None;
                self.say(cx, "The running game doesn't quit.".into());
            }
            Some(None) if self.now.is_none() => self.ask = None,
            _ => return,
        }
        cx.redraw();
    }

    fn covers(&self, cx: &Cx<Self>) {
        let want: Vec<(&'static System, String)> =
            self.list.iter().filter(|e| e.steam.is_none()).map(|e| (e.game.system, e.game.name.clone())).filter(|(s, n)| covers::wanted(s, n) && (s.id != arcade::ID || arcade::table().contains_key(n))).collect();
        if want.is_empty() || std::env::var_os("LUNEO_GAMES_OFFLINE").is_some() {
            return;
        }
        let tx = cx.sender();
        std::thread::spawn(move || {
            // A system whose list didn't come isn't asked for each of its games.
            let mut failed = HashSet::new();
            for (s, name) in want {
                if failed.contains(s.id) {
                    continue;
                }
                match covers::fetch(s, &name) {
                    Ok(true) => {
                        if tx.send(Box::new(|_: &mut Games, cx: &mut Cx<Games>| cx.redraw())).is_err() {
                            return;
                        }
                    }
                    Ok(false) => {}
                    Err(e) => {
                        eprintln!("luneo-games: covers for {}: {e}", s.name);
                        failed.insert(s.id);
                    }
                }
            }
        });
    }

    /// Fetches the titles of arcade games when there are any.
    fn names(&mut self, cx: &mut Cx<Self>) {
        let any = || self.list.iter().any(|e| e.game.system.id == arcade::ID) || self.conf.collections().iter().any(|c| catalogue::by_folder(&c.join("x")).is_some_and(|s| s.id == arcade::ID));
        if self.naming || std::env::var_os("LUNEO_GAMES_OFFLINE").is_some() || !arcade::wanted() || !any() {
            return;
        }
        self.naming = true;
        cx.spawn(arcade::fetch, |a: &mut Games, cx, r| match r {
            Ok(()) => {
                (a.naming, a.ready) = (false, false);
                a.reload(cx);
            }
            Err(e) => eprintln!("luneo-games: titles of arcade games: {e}"),
        });
    }

    fn entry(&self, p: &Path) -> Option<&Entry> {
        self.list.iter().find(|e| e.game.path == p)
    }

    fn go(&mut self, p: Page) {
        if p == self.page {
            return;
        }
        (self.pad_all, self.pad_open) = (false, None);
        let old = std::mem::replace(&mut self.page, p);
        if matches!(self.page, Page::List(_)) {
            self.trail.clear();
        } else {
            self.trail.push((old, self.scroll, self.want.take()));
        }
        (self.scroll, self.sel, self.want, self.finding) = (0.0, None, None, self.page == Page::Find);
    }

    fn back(&mut self) {
        let (p, y, was) = self.trail.pop().unwrap_or((Page::List(None), 0.0, None));
        // Without a controller nothing is selected again: the pointer shows where one is.
        (self.page, self.scroll, self.sel, self.want) = (p, y, None, was.filter(|_| self.padded));
        self.finding = self.page == Page::Find;
    }

    fn clear_find(&mut self) {
        self.find.set("");
        self.finding = false;
        if self.page == Page::Find {
            self.back();
        }
        self.trail.retain(|p| p.0 != Page::Find);
    }

    fn typed(&mut self, cx: &mut Cx<Self>) {
        (self.sel, self.want, self.scroll) = (None, None, 0.0);
        self.added.clear();
        if self.find.text().trim().is_empty() {
            if self.page == Page::Find {
                self.back();
            }
            self.finding = true;
            return;
        }
        self.go(Page::Find);
        self.finding = true;
        self.collect(cx);
    }

    fn collect(&mut self, cx: &mut Cx<Self>) {
        if self.collected.is_some() || self.collecting || self.conf.collections.is_empty() {
            return;
        }
        self.collecting = true;
        let dirs = self.conf.collections();
        let read = move || {
            let all = library::collected(&dirs);
            let boards = all.iter().filter(|p| catalogue::by_folder(p).is_some_and(|s| s.id == arcade::ID));
            let boards: HashSet<String> = boards.filter_map(|p| Some(p.file_stem()?.to_string_lossy().into_owned())).collect();
            (all, boards)
        };
        cx.spawn(read, |a: &mut Games, cx, (l, boards)| {
            a.collecting = false;
            (a.collected, a.boards) = (Some(Arc::new(l)), Arc::new(boards));
            cx.redraw();
        });
    }

    fn start(&mut self, cx: &mut Cx<Self>, p: PathBuf, resume: bool) {
        if self.starting.is_some() {
            return self.say(cx, "A game is just starting.".into());
        }
        // Asked again: it may have been started elsewhere.
        self.now = library::running();
        if self.now.is_some() {
            self.ask = Some(Ask { path: Some(p), resume, waits: None });
            self.tick(cx);
            return;
        }
        // Its own unit: it goes on when this window closes.
        let mut c = crate::unit("luneo-game", program("luneo-games"));
        if let Some(id) = steam::id(&p) {
            c.arg("steam").arg(id.to_string());
        } else if p.is_relative() {
            c.arg("retroarch");
        } else {
            c.arg("run").arg(&p);
        }
        if resume {
            c.arg("--resume");
        }
        self.starting = Some((p, Instant::now()));
        cx.spawn(move || c.output(), |a: &mut Games, cx, r| {
            if !r.as_ref().is_ok_and(|o| o.status.success()) {
                a.starting = None;
                a.say(cx, "The game couldn't be started (systemd-run).".into());
            }
        });
        self.tick(cx);
    }

    /// Reads what is installed, then asks the server what it has.
    fn look(&mut self, cx: &mut Cx<Self>, ask: bool) {
        let dirs = self.conf.collections();
        let read = move || {
            // Files of the machines that are there are fetched at once.
            SYSTEMS.iter().for_each(|s| _ = engine::files(s, &dirs));
            (engine::version(), engine::cores().into_iter().map(|(c, s)| (c, s, engine::state(c))).collect())
        };
        cx.spawn(read, |a: &mut Games, cx, (version, cores)| {
            (a.engine.version, a.engine.cores, a.engine.ready) = (version, cores, true);
            cx.redraw();
        });
        if ask && self.engine.server.is_none() && std::env::var_os("LUNEO_GAMES_OFFLINE").is_none() {
            cx.spawn(engine::index, |a: &mut Games, cx, r| {
                match r {
                    Ok(l) => a.engine.server = Some(l),
                    Err(e) => a.say(cx, format!("libretro's server doesn't answer: {e}")),
                }
                cx.redraw();
            });
        }
    }

    fn fetch(&mut self, cx: &mut Cx<Self>, core: &'static str) {
        if !self.fetching.insert(core) {
            return;
        }
        cx.spawn(move || engine::download(core), move |a: &mut Games, cx, r| {
            a.fetching.remove(core);
            let names = engine::cores().into_iter().find(|c| c.0 == core).map_or(String::new(), |c| c.1.join(" and "));
            a.say(cx, match r {
                Ok(()) => format!("The core for {names} is ready"),
                Err(e) => format!("Core for {names}: {e}"),
            });
            a.look(cx, false);
        });
    }

    fn add(&mut self, cx: &mut Cx<Self>, p: PathBuf) {
        if !self.adding.insert(p.clone()) {
            return;
        }
        let conf = self.conf.clone();
        cx.spawn(
            move || {
                let r = library::add(&conf, &p);
                (p, r)
            },
            |a: &mut Games, cx, (p, r)| {
                a.adding.remove(&p);
                match r {
                    Ok(to) => {
                        a.say(cx, format!("{} added", library::title_of(&to)));
                        a.added.insert(to.canonicalize().unwrap_or(to));
                        // Its cover is fetched with the next list.
                        a.ready = false;
                        a.reload(cx);
                    }
                    Err(e) => a.say(cx, format!("Not added: {e}")),
                }
            },
        );
    }

    fn click(&mut self, cx: &mut Cx<Self>, h: Hit) {
        match h {
            Hit::Find => {}
            Hit::ClearFind => self.clear_find(),
            Hit::Go(p) => {
                self.go(p);
                self.look_for_versions(cx);
                if self.page == Page::Engine {
                    self.look(cx, true);
                }
            }
            Hit::Back => self.back(),
            Hit::Start(p, resume) => self.start(cx, p, resume),
            Hit::Question => {}
            Hit::Fetch(core) => self.fetch(cx, core),
            Hit::FetchAll => {
                let old: Vec<_> = self.engine.cores.iter().filter(|c| self.engine.old(c.0, &c.2)).map(|c| c.0).collect();
                old.into_iter().for_each(|c| self.fetch(cx, c));
            }
            Hit::Before(core) | Hit::Remove(core) => {
                let done = if matches!(h, Hit::Before(_)) { engine::back(core) } else { engine::remove(core) };
                if let Err(e) = done {
                    self.say(cx, e);
                }
                self.look(cx, false);
            }
            Hit::Install => {
                if !std::mem::replace(&mut self.installing, true) {
                    cx.spawn(engine::install, |a: &mut Games, cx, r| {
                        a.installing = false;
                        a.say(cx, r.map_or_else(|e| e, |()| "RetroArch is installed".into()));
                        a.look(cx, false);
                    });
                }
            }
            Hit::Settings(s) => match engine::set(s) {
                Ok(()) => self.settings = s,
                Err(e) => self.say(cx, e),
            },
            Hit::OpenRetroArch => self.start(cx, "RetroArch".into(), false),
            Hit::ResetRetroArch => match retroarch::reset() {
                Ok(()) => self.say(cx, "RetroArch has its default settings again".into()),
                Err(e) => self.say(cx, e),
            },
            Hit::Stay => self.ask = None,
            Hit::Switch => {
                let pid = library::running().map_or(0, |n| n.pid);
                if let Some(a) = self.ask.as_mut().filter(|a| a.waits.is_none()) {
                    a.waits = Some((pid, Instant::now()));
                    self.quit();
                    self.tick(cx);
                }
            }
            Hit::QuitOnly => {
                self.ask = None;
                self.quit();
            }
            Hit::Sort(by) => self.sort = (by, self.sort.0 == by && !self.sort.1),
            Hit::Quit => match library::running() {
                Some(n) if steam::id(&n.path).is_some() && matches!(n.phase, Phase::Runs | Phase::Rests) => self.ask = Some(Ask { path: None, resume: false, waits: None }),
                _ => self.quit(),
            },
            Hit::Wake => {
                if let Some(n) = library::running().filter(|n| n.phase == Phase::Rests) {
                    // SAFETY: plain syscall; our launcher wakes its game.
                    unsafe { libc::kill(n.pid, libc::SIGUSR2) };
                }
            }
            Hit::SteamInstall(id) => self.steam_install(cx, id),
            Hit::SteamCancel(id) => {
                self.agreed.remove(&id);
                if !self.stopping.insert(id) {
                    return;
                }
                (self.sel, self.want) = (None, None);
                cx.spawn(move || debug::cancel(id), move |a: &mut Games, cx, r| {
                    a.stopping.remove(&id);
                    if r.is_err() {
                        // Without the port Steam's own dialog does it.
                        let r = launch::tell(&format!("steam://uninstall/{id}"));
                        a.say(cx, r.map_or_else(|e| e, |()| "Steam asks you first: see its window".into()));
                    }
                    a.reload(cx);
                });
            }
            Hit::SteamPage(id) => {
                if let Err(e) = launch::tell(&format!("steam://nav/games/details/{id}")) {
                    self.say(cx, e);
                }
            }
            Hit::Menu => {
                if let Some(n) = library::running().filter(|n| n.menu) {
                    // SAFETY: plain syscall; our launcher opens it.
                    unsafe { libc::kill(n.pid, libc::SIGUSR1) };
                }
            }
            Hit::Full(p, full) => {
                if let Err(e) = library::change(&p, |x| x.full = full) {
                    return self.say(cx, e);
                }
                if let Some(e) = self.list.iter_mut().find(|e| e.game.path == p) {
                    e.played.full = full;
                }
            }
            Hit::Pixels(p, pixels) => {
                if let Err(e) = library::change(&p, |x| x.pixels = pixels) {
                    return self.say(cx, e);
                }
                if let Some(e) = self.list.iter_mut().find(|e| e.game.path == p) {
                    e.played.pixels = pixels;
                }
            }
            Hit::Look(p, look) => {
                if let Err(e) = library::change(&p, |x| x.look = look) {
                    return self.say(cx, e);
                }
                if let Some(e) = self.list.iter_mut().find(|e| e.game.path == p) {
                    e.played.look = look;
                }
            }
            Hit::Input(id, on) => {
                let set = move || {
                    if procs::steam().is_none() && debug::on() {
                        launch::start(None)?;
                        debug::ready(Duration::from_secs(40));
                    }
                    debug::input(id, on)
                };
                cx.spawn(set, move |a: &mut Games, cx, r| {
                    match r {
                        Ok(()) => a.list.iter_mut().filter_map(|e| e.steam.as_mut()).filter(|s| s.id == id).for_each(|s| s.input = on),
                        Err(_) => a.say(cx, "That didn't work. In Steam: the game's Properties > Controller".into()),
                    }
                    cx.redraw();
                });
            }
            Hit::Cut(p, cut) => {
                if let Err(e) = library::change(&p, |x| x.cut = cut) {
                    return self.say(cx, e);
                }
                if let Some(e) = self.list.iter_mut().find(|e| e.game.path == p) {
                    e.played.cut = cut;
                }
            }
            Hit::Norm(p, norm) => {
                if let Err(e) = library::change(&p, |x| x.norm = Some(norm)) {
                    return self.say(cx, e);
                }
                if let Some(e) = self.list.iter_mut().find(|e| e.game.path == p) {
                    e.game.norm = norm;
                }
            }
            Hit::Screen(p, monitor) => {
                let prefers = self.entry(&p).map_or(steam::id(&p).is_some(), Entry::prefers_monitor);
                if let Err(e) = library::change(&p, |x| x.put_on(monitor, prefers)) {
                    return self.say(cx, e);
                }
                if let Some(e) = self.list.iter_mut().find(|e| e.game.path == p) {
                    e.played.put_on(monitor, prefers);
                }
            }
            Hit::Move(mode, by) => {
                let [x, y] = screen::place(&mode);
                match screen::set_place(&mode, if by == [0, 0] { by } else { [x + by[0], y + by[1]] }) {
                    Ok(true) => {}
                    Ok(false) => self.say(cx, "The TV signal has no more room on that side.".into()),
                    Err(e) => self.say(cx, e),
                }
            }
            Hit::PadAll(all) => self.pad_all = all,
            Hit::PadOpen(i) => self.pad_open = (self.pad_open != Some(i)).then_some(i),
            Hit::PadSet(p, i, does) => {
                let Some(s) = self.entry(&p).map(|e| e.game.system) else { return };
                if let Err(e) = pad::set(s, (!self.pad_all).then_some(p.as_path()), i, does) {
                    self.say(cx, e);
                }
                self.pad_open = None;
                self.want = Some(Hit::PadOpen(i));
            }
            Hit::PadReset(p) => {
                let Some(s) = self.entry(&p).map(|e| e.game.system) else { return };
                if let Err(e) = pad::reset(s, (!self.pad_all).then_some(p.as_path())) {
                    self.say(cx, e);
                }
            }
            Hit::Add(p) => self.add(cx, p),
            Hit::ClearNote => self.note = None,
        }
    }

    /// The next cell in a direction, by place.
    fn step(&mut self, k: Keysym) {
        self.sel = match self.sel.filter(|i| *i < self.cells.len()) {
            Some(i) => next(&self.cells.iter().map(|c| c.1).collect::<Vec<_>>(), i, k).or(Some(i)),
            None => self.first(),
        };
        self.want = self.sel.map(|i| self.cells[i].0.clone());
        self.follow = true;
    }

    /// Where a page begins: at its first game, at the button that starts one.
    fn first(&self) -> Option<usize> {
        let main = |h: &Hit| match self.page {
            Page::List(_) => matches!(h, Hit::Go(Page::Game(_))),
            Page::Game(_) => matches!(h, Hit::Start(..) | Hit::Quit | Hit::Wake | Hit::Fetch(_) | Hit::SteamInstall(_) | Hit::SteamCancel(_)),
            Page::Pad(_) => matches!(h, Hit::PadOpen(_)),
            _ => true,
        };
        self.cells.iter().position(|c| main(&c.0)).or((!self.cells.is_empty()).then_some(0))
    }

    /// Finds the selection again after a frame, which may have moved or lost it. Whether it is another cell now.
    fn found(&mut self) -> bool {
        let was = self.sel;
        let same = self.sel.filter(|i| self.cells.get(*i).is_some_and(|c| Some(&c.0) == self.want.as_ref()));
        self.sel = same
            .or_else(|| self.want.as_ref().and_then(|h| self.cells.iter().position(|c| c.0 == *h)))
            .or(self.sel.filter(|i| *i < self.cells.len()))
            // Not beside "Remove", nor on "Cancel" when "Install" was just pressed: there a direction comes first.
            .or_else(|| self.first().filter(|i| self.padded && self.page != Page::Engine && !self.busy() && !matches!(self.cells[*i].0, Hit::SteamCancel(_))));
        self.want = self.sel.map(|i| self.cells[i].0.clone());
        self.sel != was
    }

    /// Its page has no button now: Steam is asked.
    fn busy(&self) -> bool {
        matches!(&self.page, Page::Game(p) if steam::id(p).is_some_and(|id| self.wanted.contains(&id) || self.stopping.contains(&id)))
    }

    /// A cell of the page, before it is drawn: whether it is the selected one.
    fn cell(&mut self, hit: &Hit, r: [f32; 4]) -> bool {
        self.cells.push((hit.clone(), r));
        self.sel == Some(self.cells.len() - 1)
    }

    /// A button of the controller.
    fn pressed(&mut self, cx: &mut Cx<Self>, p: Press) {
        // Sent before the focus went; and a game that runs hears the controller too, whatever has the focus.
        let plays = self.now.as_ref().is_some_and(|n| !matches!(n.phase, Phase::Starts | Phase::Rests));
        if !cx.focused || (plays && self.ask.is_none()) {
            return;
        }
        cx.redraw();
        if self.ask.is_some() {
            return match p {
                Press::A => self.click(cx, self.yes()),
                Press::B if self.ask.as_ref().is_some_and(|a| a.waits.is_none()) => self.ask = None,
                _ => {}
            };
        }
        // The first press only shows where one is.
        let shown = std::mem::replace(&mut self.padded, true);
        self.finding = false;
        match p {
            Press::Up | Press::Down | Press::Left | Press::Right if shown => self.step(match p {
                Press::Up => Keysym::Up,
                Press::Down => Keysym::Down,
                Press::Left => Keysym::Left,
                _ => Keysym::Right,
            }),
            Press::A if shown => {
                if let Some(h) = self.sel.and_then(|i| self.cells.get(i)).map(|c| c.0.clone()) {
                    self.click(cx, h);
                }
            }
            Press::B if self.page == Page::Find => self.clear_find(),
            Press::B => self.back(),
            Press::PrevTab | Press::NextTab => {
                let all: Vec<_> = self.tabs().into_iter().map(|s| Page::List(s.0)).chain([Page::Engine]).collect();
                // From a game's page: beside the list it was opened from.
                let at = all.iter().position(|p| *p == self.page || self.trail.first().is_some_and(|t| t.0 == *p)).unwrap_or(0);
                let to = if p == Press::NextTab { at + 1 } else { at + all.len() - 1 } % all.len();
                self.click(cx, Hit::Go(all[to].clone()));
                // Side by side, not one behind the other: B leads to all games.
                self.trail.clear();
            }
            Press::PageUp | Press::PageDown => {
                let by = cx.size().1 * if p == Press::PageUp { -0.6 } else { 0.6 };
                let Some(from) = self.sel.and_then(|i| self.cells.get(i)).map(|c| c.1[1]) else { return self.step(Keysym::Down) };
                let near = (0..self.cells.len()).min_by_key(|i| (self.cells[*i].1[1] - from - by).abs() as i64);
                self.want = near.map(|i| self.cells[i].0.clone());
                (self.sel, self.follow) = (near, true);
            }
            _ => {}
        }
    }

    /// What "yes" means in the question.
    fn yes(&self) -> Hit {
        if self.ask.as_ref().is_some_and(|a| a.path.is_none()) { Hit::QuitOnly } else { Hit::Switch }
    }

    fn quit(&self) {
        // Asked again: the number may belong to something else by now.
        if let Some(n) = library::running() {
            // SAFETY: plain syscall; it is our launcher, which quits the game and puts the TV back.
            unsafe { libc::kill(n.pid, libc::SIGTERM) };
        }
    }

    /// The lists at the left: all games, then what has any. Steam's counts what is installed.
    fn tabs(&self) -> Vec<(Option<&'static str>, &'static str, usize)> {
        let counts = library::counts(&self.list);
        let of = |s: &'static System| (Some(s.id), s.name, counts.get(s.id).copied().unwrap_or(0));
        let steam = self.list.iter().any(|e| e.steam.is_some()).then(|| of(&catalogue::STEAM));
        std::iter::once((None, "All games", counts.values().sum())).chain(SYSTEMS.iter().map(of).filter(|s| s.2 > 0)).chain(steam).collect()
    }

    fn steam_install(&mut self, cx: &mut Cx<Self>, id: u32) {
        if !self.wanted.insert(id) {
            return;
        }
        // The button is gone; the next one means something else.
        (self.sel, self.want) = (None, None);
        let ask = move || {
            if debug::on() {
                let new = procs::steam().is_none();
                if new {
                    launch::start(None)?;
                }
                // A Steam that wasn't started here has no port.
                if debug::ready(Duration::from_secs(if new { 90 } else { 2 })) {
                    match debug::install(id) {
                        Ok(debug::Asked::Dialog) | Err(_) => {}
                        done => return done,
                    }
                }
            }
            launch::tell(&format!("steam://install/{id}")).map(|()| debug::Asked::Dialog)
        };
        cx.spawn(ask, move |a: &mut Games, cx, r| {
            a.wanted.remove(&id);
            match r {
                Ok(debug::Asked::Loads) => _ = a.agreed.insert(id, Instant::now()),
                Ok(debug::Asked::Dialog) => a.say(cx, "Steam asks you something first: see its window".into()),
                Ok(debug::Asked::NoRoom(needs, free)) => a.say(cx, format!("Not enough room: it needs {}, {} are free", bytes(needs), bytes(free))),
                Err(e) => a.say(cx, e),
            }
            a.reload(cx);
        });
    }

    fn agree(&mut self) {
        self.agreed.retain(|_, t| t.elapsed() < Duration::from_secs(20));
        for s in self.list.iter_mut().filter_map(|e| e.steam.as_mut()) {
            if s.state != Steam::Missing {
                self.agreed.remove(&s.id);
            } else if self.agreed.contains_key(&s.id) {
                s.state = Steam::Loading(0, 0);
            }
        }
    }

    /// Follows what Steam loads, as long as it does.
    fn watch(&mut self, cx: &mut Cx<Self>) {
        let ids: Vec<u32> = self.list.iter().filter_map(|e| e.steam.as_ref()).filter(|s| matches!(s.state, Steam::Loading(..))).map(|s| s.id).collect();
        if self.watching || ids.is_empty() {
            return;
        }
        self.watching = true;
        cx.after(Duration::from_millis(if cx.focused { 1000 } else { 5000 }), move |_: &mut Games, cx| {
            let look = move || (ids.into_iter().map(|id| (id, steam::state_of(id))).collect::<Vec<_>>(), debug::on().then(debug::loading).flatten());
            cx.spawn(look, |a: &mut Games, cx, (states, now)| {
                a.watching = false;
                a.loads = now.into_iter().map(|(id, percent, left)| (id, (percent, left))).collect();
                let mut done = None;
                for (id, state) in states {
                    let Some(e) = a.list.iter_mut().find(|e| e.game.path == steam::path(id)) else { continue };
                    if matches!(state, Steam::Ready { .. }) {
                        done = Some(e.title.clone());
                    }
                    e.steam.as_mut().into_iter().for_each(|s| s.state = state);
                }
                a.agree();
                if let Some(title) = done {
                    // "Start" is there now.
                    (a.sel, a.want) = (None, None);
                    a.say(cx, format!("{title} is installed"));
                    a.reload(cx);
                }
                a.watch(cx);
                cx.redraw();
            });
        });
    }

    /// What a Steam game that can't be started waits for.
    fn waits(&self, s: &steam::Info) -> String {
        match (s.state, self.loads.get(&s.id)) {
            _ if self.wanted.contains(&s.id) => "asking Steam …".into(),
            _ if self.stopping.contains(&s.id) => "removing …".into(),
            (Steam::Loading(..), Some((p, 0))) => format!("{p} % loaded"),
            (Steam::Loading(..), Some((p, left))) => format!("{p} % loaded, {} left", span(*left)),
            (Steam::Loading(there, all), _) if all > 0 => format!("{} of {} loaded", bytes(there), bytes(all)),
            (Steam::Loading(..), _) => "waits for Steam".into(),
            (Steam::Ready { update: true }, _) => "an update is waiting".into(),
            (Steam::Ready { .. }, _) => "installed".into(),
            (Steam::Missing, _) => "not installed".into(),
        }
    }

    fn listen(&mut self, cx: &Cx<Self>, on: bool) {
        if !on {
            self.pads = None;
        } else if self.pads.is_none() {
            let tx = cx.sender();
            let every = |_| Duration::from_millis(110);
            self.pads = Reader::new(every, move |p| tx.send(Box::new(move |a: &mut Games, cx: &mut Cx<Games>| a.pressed(cx, p))).is_ok());
        }
    }

    fn hint(&self, c: &mut Canvas, t: &Theme, y: f32, w: f32) {
        c.rect(0.0, y, w, HINT_H, mix(t.surface, t.surface_2, 0.6));
        c.rect(0.0, y, w, 1.0, t.line);
        let (bf, f) = (ui(t, t.fs_small, true), ui(t, t.fs_small, false));
        let list = matches!(self.page, Page::List(_));
        let mut x = 20.0;
        for (button, does) in [("A", if list { "Open" } else { "Select" }), ("B", "Back"), ("LB RB", "System"), ("LT RT", "Page")] {
            if button == "B" && self.page == Page::List(None) {
                continue;
            }
            c.text(x, y + HINT_H / 2.0, button, bf, t.accent);
            x += c.measure(button, bf) + 7.0;
            c.text(x, y + HINT_H / 2.0, does, f, t.muted);
            x += c.measure(does, f) + 24.0;
        }
    }

    /// The cover of a game in the list.
    fn cover_of(&self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, r: [f32; 4], e: &Entry) {
        match e.steam.as_ref().map(|s| &s.cover) {
            Some(p) => draw_cover(cx, c, t, r, p.as_deref(), &e.title),
            None => self.cover(cx, c, t, r, e.game.system, &e.game.name),
        }
    }

    fn cover(&self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, r: [f32; 4], s: &System, name: &str) {
        let p = covers::path(s, name);
        draw_cover(cx, c, t, r, p.exists().then_some(&p), &library::title(&arcade::full(s, name)));
    }

    /// The columns right of the title that have room: heading, width, order.
    fn columns(w: f32) -> &'static [(&'static str, f32, Option<Sort>)] {
        const ALL: &[(&str, f32, Option<Sort>)] = &[("Last played", 124.0, Some(Sort::Last)), ("Time", 104.0, Some(Sort::Time)), ("Norm", 64.0, None), ("Screen", 72.0, None)];
        &ALL[..match w {
            w if w < 460.0 => 0,
            w if w < 580.0 => 1,
            w if w < 700.0 => 2,
            _ => 4,
        }]
    }

    fn head(&mut self, c: &mut Canvas, t: &Theme, k: &mut Col) {
        // Without columns the order can still be chosen.
        let cols = if Self::columns(k.w).is_empty() { &Self::columns(500.0)[..1] } else { Self::columns(k.w) };
        let f = ui(t, t.fs_small, false);
        let mut x = k.x + k.w - 10.0 - cols.iter().map(|x| x.1).sum::<f32>();
        for (name, w, by) in std::iter::once(&("Game", x - k.x - 96.0, Some(Sort::Title))).chain(cols) {
            let at = if *name == "Game" { k.x + 86.0 } else { x };
            let on = *by == Some(self.sort.0);
            let hit = by.map(Hit::Sort);
            let s = if on { format!("{name} {}", if self.sort.1 { "↑" } else { "↓" }) } else { name.to_string() };
            if let Some(h) = &hit
                && self.cell(h, [at - 6.0, k.y, w.min(120.0), 34.0])
            {
                let sw = c.measure(&s, f);
                c.rrect(at - 10.0, k.y + 4.0, sw + 20.0, 28.0, 8.0, t.surface_hi);
            }
            c.text(at, k.y + 18.0, &s, f, if on || (hit.is_some() && hit == self.hover) { t.text } else { t.faint });
            if let Some(h) = hit {
                self.hits.push([at - 6.0, k.y, w.min(120.0), 34.0], h);
            }
            if *name != "Game" {
                x += w;
            }
        }
        k.y += 36.0;
        c.rect(k.x + 10.0, k.y - 1.0, k.w - 20.0, 1.0, t.line);
        k.y += 4.0;
    }

    fn game_row(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, k: &mut Col, e: &Entry) {
        let (y, g) = (k.y, &e.game);
        let hit = Hit::Go(Page::Game(g.path.clone()));
        let on = self.cell(&hit, [k.x, y, k.w, ROW]);
        let sees = k.sees(ROW);
        k.y += ROW;
        if !sees {
            return;
        }
        let runs = self.now.as_ref().is_some_and(|n| n.path == g.path);
        if on || self.hover.as_ref() == Some(&hit) {
            c.rrect(k.x, y, k.w, ROW, 12.0, t.surface_hi);
        }
        self.cover_of(cx, c, t, [k.x + 10.0, y + 9.0, 61.0, 46.0], e);
        let here = e.here();
        if !here {
            // Pale: it isn't there yet.
            c.rrect(k.x + 10.0, y + 9.0, 61.0, 46.0, 5.0, Rgba(t.surface.0, t.surface.1, t.surface.2, 150));
        }
        let cols = Self::columns(k.w);
        let mut x = k.x + k.w - 10.0 - cols.iter().map(|x| x.1).sum::<f32>();
        let (bf, sf, left) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false), k.x + 86.0);
        let w = x - left - 14.0;
        let title = fit(c, &e.title, bf, w);
        c.text(left, y + 22.0, &title, bf, if here { t.text } else { t.muted });
        let mut at = left;
        if runs || e.saved {
            let s = if runs { self.now.as_ref().map_or("", |n| doing(n)) } else { "Saved" };
            c.text(at, y + 42.0, s, sf, if runs { t.accent } else { t.ok });
            at += c.measure(s, sf) + 8.0;
        }
        let mut under = vec![g.system.name.to_string(), e.steam.as_ref().map_or_else(|| about(g.system, &g.name), |s| if here && s.state == (Steam::Ready { update: false }) { String::new() } else { self.waits(s) })];
        if cols.is_empty() && e.played.last > 0 {
            under.insert(1, when(e.played.last));
        }
        under.retain(|s| !s.is_empty());
        let under = fit(c, &under.join(" · "), sf, w - (at - left));
        c.text(at, y + 42.0, &under, sf, t.muted);
        for (name, cw, _) in cols {
            let s = match *name {
                "Last played" => when(e.played.last),
                "Time" if e.played.secs < 60 => "–".into(),
                "Time" => span(e.played.secs),
                "Norm" if e.steam.is_some() || g.system.id == arcade::ID => "–".into(),
                "Norm" => norm_name(g.norm).into(),
                _ => if e.monitor() { "Monitor" } else { "TV set" }.into(),
            };
            c.text(x, y + ROW / 2.0, &s, sf, if s == "never" || s == "–" { t.faint } else { t.muted });
            x += cw;
        }
        self.hits.push([k.x, y, k.w, ROW], hit);
    }

    fn list_page(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, k: &mut Col, system: Option<&'static str>, narrow: bool) {
        let mut list: Vec<Entry> = self.list.iter().filter(|e| system.map_or(e.here(), |s| e.game.system.id == s)).cloned().collect();
        if narrow {
            self.chips(c, t, k, system);
        }
        if list.is_empty() {
            if self.ready {
                k.y += 40.0;
                let folder = format!("They belong into {}. Drop files here, or a folder with your collection to search in.", self.conf.folder);
                lines(c, t, k, "No games yet", &folder);
                if self.engine.ready && self.engine.version.is_none() {
                    k.y += 10.0;
                    lines(c, t, k, "RetroArch isn't installed", "It runs the games: Settings installs it.");
                }
            }
            return;
        }
        k.y += 8.0;
        self.head(c, t, k);
        sort(&mut list, self.sort);
        // What isn't installed stands below, what is on its way first there.
        list.sort_by_key(|e| e.steam.as_ref().map_or(0, |s| match s.state { Steam::Ready { .. } => 0, Steam::Loading(..) => 1, Steam::Missing => 2 }));
        for e in &list {
            self.game_row(cx, c, t, k, e);
        }
    }

    fn chips(&mut self, c: &mut Canvas, t: &Theme, k: &mut Col, system: Option<&'static str>) {
        let (mut x, x0, right) = (k.x + 10.0, k.x + 10.0, k.x + k.w - 10.0);
        k.y += 14.0;
        let all = self.tabs().into_iter().map(|(id, name, _)| (name, id == system, Page::List(id))).chain([("RetroArch", false, Page::Engine)]);
        for (name, on, page) in all {
            let w = c.measure(name, ui(t, 13.0, false)) + 28.0;
            if x > x0 && x + w > right {
                (x, k.y) = (x0, k.y + 38.0);
            }
            x += self.pill(c, t, x, k.y, name, on, Hit::Go(page)) + 8.0;
        }
        k.y += 38.0;
    }

    fn pill(&mut self, c: &mut Canvas, t: &Theme, x: f32, y: f32, s: &str, on: bool, hit: Hit) -> f32 {
        let f = ui(t, 13.0, false);
        let w = c.measure(s, f) + 28.0;
        if on {
            c.rrect(x, y, w, 30.0, 15.0, t.accent);
        } else {
            if self.hover.as_ref() == Some(&hit) {
                c.rrect(x, y, w, 30.0, 15.0, t.surface_hi);
            }
            c.border(x, y, w, 30.0, 15.0, 1.0, t.line_strong);
        }
        if self.cell(&hit, [x, y, w, 30.0]) {
            c.border(x - 4.0, y - 4.0, w + 8.0, 38.0, 19.0, 2.0, t.text);
        }
        c.text(x + 14.0, y + 15.0, s, f, if on { t.on_accent } else { t.text });
        self.hits.push([x, y, w, 30.0], hit);
        w
    }

    fn game_page(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, k: &mut Col, path: &Path, narrow: bool) {
        let Some(e) = self.entry(path).cloned() else {
            if self.ready {
                lines(c, t, k, "This game isn't here any more", &path.display().to_string());
            }
            return;
        };
        if let Some(s) = e.steam.clone() {
            return self.steam_page(cx, c, t, k, &e, &s, narrow);
        }
        let g = &e.game;
        let board = g.system.id == arcade::ID;
        // A window as low as a TV set's picture: a small cover, or the buttons would be below the edge.
        let low = k.bottom - k.top < 560.0;
        let narrow = narrow && !low;
        let cw = if narrow { k.w - 20.0 } else if low { (k.w * 0.36).min(340.0) } else { 340.0 };
        let ch = cw * 0.75;
        self.cover(cx, c, t, [k.x + 10.0, k.y, cw, ch], g.system, &g.name);
        let (x, w, mut y) = if narrow { (k.x + 10.0, k.w - 20.0, k.y + ch + 26.0) } else { (k.x + cw + 38.0, k.w - cw - 48.0, k.y + ch / 2.0 - 62.0) };
        let f = ui(t, 24.0, true);
        let name = fit(c, &e.title, f, w);
        c.text(x, y, &name, f, t.text);
        let runs = self.now.clone().filter(|n| n.path == g.path);
        let starts = self.starting.as_ref().is_some_and(|s| s.0 == g.path);
        let state = match &runs {
            Some(n) => format!("{} on the {} for {}", doing(n).to_lowercase(), if n.monitor { "monitor" } else { "TV set" }, span(library::now().saturating_sub(n.since))),
            None if starts => "starting …".into(),
            None if e.played.last == 0 => "not played yet".into(),
            None => format!("played {}, {} in all", ago(e.played.last), span(e.played.secs)),
        };
        let bf = ui(t, t.fs_body, false);
        let line = fit(c, &format!("{} · {} · {state}", g.system.name, if board { made(&g.name) } else { norm_name(g.norm).into() }), bf, w);
        c.text(x, y + 30.0, &line, bf, t.muted);
        y += 56.0;
        // The program for this system.
        let gone = retroarch::core(g.system.core).is_none();
        let first = if runs.is_some() {
            self.running_pills(c, t, x, y, runs.as_ref())
        } else if starts {
            0.0
        } else if gone {
            if self.fetching.contains(g.system.core) { 0.0 } else { self.pill(c, t, x, y, "Download the core", true, Hit::Fetch(g.system.core)) }
        } else if e.saved {
            let w = self.pill(c, t, x, y, "Continue", true, Hit::Start(g.path.clone(), true));
            w + 10.0 + self.pill(c, t, x + w + 10.0, y, "Start again", false, Hit::Start(g.path.clone(), false))
        } else {
            self.pill(c, t, x, y, "Start", true, Hit::Start(g.path.clone(), false))
        };
        if gone && first == 0.0 {
            c.text(x, y + 14.0, "Downloading the core …", bf, t.muted);
        }
        let hint = if gone {
            "The emulator for this system, from libretro's server."
        } else if runs.is_some() {
            "The Xbox button opens the menu over the game."
        } else if e.saved {
            "Continue goes on where you quit."
        } else {
            ""
        };
        if first > 0.0 {
            let hint = fit(c, hint, ui(t, t.fs_small, false), w);
            c.text(x, y + 48.0, &hint, ui(t, t.fs_small, false), t.faint);
        }
        k.y = (k.y + ch).max(y + 60.0) + 12.0;
        label(c, t, k, "Settings for this game");
        let later = |s: &str| if runs.is_some() { "Takes effect at the next start".to_string() } else { s.to_string() };
        let monitor = e.monitor();
        let why = match (monitor, self.tv) {
            (false, Some(false)) => "The TV set isn't on",
            (false, _) if board && e.prefers_monitor() => "Upright: smaller, in the middle",
            (false, _) if board => "With the board's own lines and rate",
            (false, _) => "With the console's own pixels",
            (true, _) => "As large as fits",
        };
        let screens = [(false, "TV set"), (true, "Monitor")].map(|(m, s)| (s.to_string(), monitor == m, Hit::Screen(g.path.clone(), m)));
        self.setting(c, t, k, "Screen", &later(why), &screens);
        if monitor {
            self.size_setting(c, t, k, &later("Beside your other windows, or alone"), &g.path, e.played.full);
        }
        if g.system.pal.is_some() && g.system.ntsc.is_some() {
            let why = match (e.played.norm, catalogue::norm_of(&g.name)) {
                (Some(_), _) => "Chosen by you",
                (None, Some(_)) => "From the file's name",
                (None, None) => "Usual for this system",
            };
            let norms = [(Norm::Pal, "PAL 50 Hz"), (Norm::Ntsc, "NTSC 60 Hz")].map(|(n, s)| (s.to_string(), g.norm == n, Hit::Norm(g.path.clone(), n)));
            self.setting(c, t, k, "TV norm", &later(why), &norms);
        }
        let way = match g.norm {
            Norm::Pal => g.system.pal.as_ref(),
            Norm::Ntsc => g.system.ntsc.as_ref(),
        };
        // A board says its mode at its first start.
        let mode = if board { e.played.board.map(|b| arcade::on_tv(&b).0) } else { way.map(|w| w.mode.to_string()) };
        if let Some(mode) = mode.filter(|_| !monitor) {
            let [x, y] = screen::place(&mode);
            // Sideways in 1/720 of the width: 3 is a pixel of the widest ones.
            let mut moves: Vec<_> =
                [("←", [-3, 0]), ("→", [3, 0]), ("↑", [0, -1]), ("↓", [0, 1])].map(|(s, by)| (s.to_string(), false, Hit::Move(mode.clone(), by))).into();
            if [x, y] != [0, 0] {
                moves.insert(0, ("Reset".into(), false, Hit::Move(mode.clone(), [0, 0])));
            }
            self.setting(c, t, k, "Picture position", &format!("{x}, {y} · for all games of this size"), &moves);
        }
        if way.is_some_and(|w| w.cut(true, monitor).is_some()) {
            let cuts = [(false, "Shown"), (true, "Cut off")].map(|(v, s)| (s.to_string(), e.played.cut == v, Hit::Cut(g.path.clone(), v)));
            self.setting(c, t, k, "Borders", &later("What lies around the game's picture"), &cuts);
        }
        if board {
            self.versions(c, t, k, g);
        }
        self.setting(c, t, k, "Controller", &later("What the buttons do"), &[("Change".into(), false, Hit::Go(Page::Pad(g.path.clone())))]);
        label(c, t, k, "File");
        let shown = path.strip_prefix(crate::home()).map_or(path.display().to_string(), |r| format!("~/{}", r.display()));
        let shown = fit(c, &shown, ui(t, t.fs_small, false), k.w - 20.0);
        c.text(k.x + 10.0, k.y + 6.0, &shown, ui(t, t.fs_small, false), t.muted);
        k.y += 24.0;
    }

    /// The page of an arcade game shows its variants in the collection.
    fn look_for_versions(&mut self, cx: &mut Cx<Self>) {
        if let Page::Game(p) = &self.page
            && self.entry(p).is_some_and(|e| e.game.system.id == arcade::ID && arcade::versions(&e.game.name).len() > 1)
        {
            self.collect(cx);
        }
    }

    /// Variants of an arcade game (region, revision) that are here or in the collection.
    fn versions(&mut self, c: &mut Canvas, t: &Theme, k: &mut Col, g: &crate::game::Game) {
        let file = |n: &str| self.collected.as_ref()?.iter().find(|p| p.file_stem().is_some_and(|s| s == n) && catalogue::by_folder(p).is_some_and(|s| s.id == arcade::ID)).cloned();
        let here = library::title(&arcade::full(g.system, &g.name));
        let one = |n: String| {
            let hit = match self.list.iter().find(|e| e.game.system.id == arcade::ID && e.game.name == n) {
                Some(e) => Hit::Go(Page::Game(e.game.path.clone())),
                None => Hit::Add(file(&n)?),
            };
            let full = arcade::full(g.system, &n);
            // "World 910522"; a variant can have a title of its own.
            let (title, tags) = (library::title(&full), tags(&full));
            let name = if tags.is_empty() { title } else if title == here { tags } else { format!("{title} · {tags}") };
            Some((if matches!(hit, Hit::Add(_)) { format!("Add {name}") } else { name }, n == g.name, hit))
        };
        let all: Vec<_> = arcade::versions(&g.name).into_iter().filter_map(one).collect();
        if all.len() < 2 {
            return;
        }
        label(c, t, k, "Versions");
        let mut x = k.x + 10.0;
        for (name, on, hit) in all {
            let w = c.measure(&name, ui(t, 13.0, false)) + 28.0;
            if x > k.x + 10.0 && x + w > k.x + k.w - 10.0 {
                (x, k.y) = (k.x + 10.0, k.y + 38.0);
            }
            x += self.pill(c, t, x, k.y, &name, on, hit) + 8.0;
        }
        k.y += 48.0;
    }

    /// The buttons for the game that runs; how wide they are.
    fn running_pills(&mut self, c: &mut Canvas, t: &Theme, x: f32, y: f32, now: Option<&Now>) -> f32 {
        let Some(n) = now else { return 0.0 };
        let mut w = 0.0;
        if n.phase == Phase::Rests {
            w = self.pill(c, t, x, y, "Continue", true, Hit::Wake) + 10.0;
        }
        if n.phase != Phase::Ends {
            w += self.pill(c, t, x + w, y, quit_word(n), n.phase != Phase::Rests, Hit::Quit);
        }
        if n.menu && n.phase == Phase::Runs {
            w += 10.0 + self.pill(c, t, x + w + 10.0, y, "Menu", false, Hit::Menu);
        }
        w.max(1.0)
    }

    fn steam_page(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, k: &mut Col, e: &Entry, s: &steam::Info, narrow: bool) {
        // Steam's covers stand upright.
        let low = k.bottom - k.top < 560.0;
        let ch = if low { (k.bottom - k.top - 90.0).clamp(150.0, 300.0) } else { 340.0 };
        let cw = ch / 1.5;
        self.cover_of(cx, c, t, [k.x + 10.0, k.y, cw, ch], e);
        let below = narrow && !low;
        let (x, w, mut y) = if below { (k.x + 10.0, k.w - 20.0, k.y + ch + 26.0) } else { (k.x + cw + 38.0, k.w - cw - 48.0, k.y + ch / 2.0 - 62.0) };
        let (f, bf, sf) = (ui(t, 24.0, true), ui(t, t.fs_body, false), ui(t, t.fs_small, false));
        let name = fit(c, &e.title, f, w);
        c.text(x, y, &name, f, t.text);
        let path = &e.game.path;
        let runs = self.now.clone().filter(|n| n.path == *path);
        let starts = self.starting.as_ref().is_some_and(|s| s.0 == *path);
        let line = match &runs {
            Some(n) if n.phase == Phase::Starts => "Steam is getting it ready …".to_string(),
            Some(n) => format!("{} on the {} for {}", doing(n).to_lowercase(), if n.monitor { "monitor" } else { "TV set" }, span(library::now().saturating_sub(n.since))),
            None if starts => "starting …".into(),
            None if !e.here() => self.waits(s),
            None if e.played.last == 0 => "not played yet".into(),
            None => format!("played {}, {} in all", ago(e.played.last), span(e.played.secs)),
        };
        let line = fit(c, &format!("Steam · {line}"), bf, w);
        c.text(x, y + 30.0, &line, bf, t.muted);
        y += 56.0;
        let hint = match (&runs, s.state) {
            (Some(n), _) => {
                self.running_pills(c, t, x, y, Some(n));
                match n.phase {
                    Phase::Starts => "It may load an update first.",
                    Phase::Ends => "Quitting …",
                    Phase::Stuck => "The game doesn't quit by itself.",
                    _ => "The Xbox button opens the menu over the game.",
                }
            }
            (None, _) if starts => "",
            (None, Steam::Ready { update }) => {
                self.pill(c, t, x, y, "Start", true, Hit::Start(path.clone(), false));
                if update { "An update is waiting: Steam loads it first." } else { "" }
            }
            (None, _) if self.stopping.contains(&s.id) => "",
            (None, Steam::Loading(..)) => {
                let share = self.loads.get(&s.id).map(|l| f32::from(l.0) / 100.0).or(match s.state {
                    Steam::Loading(there, all) if all > 0 => Some(there as f32 / all as f32),
                    _ => None,
                });
                let bw = w.min(320.0);
                c.rrect(x, y + 12.0, bw, 6.0, 3.0, t.surface_hi);
                c.rrect(x, y + 12.0, (bw * share.unwrap_or(0.0)).max(6.0), 6.0, 3.0, t.accent);
                self.pill(c, t, x, y + 32.0, "Cancel", false, Hit::SteamCancel(s.id));
                y += 32.0;
                "Steam goes on with it when this window is closed."
            }
            (None, Steam::Missing) if self.wanted.contains(&s.id) => "Steam starts first if it isn't running.",
            (None, Steam::Missing) => {
                self.pill(c, t, x, y, "Install", true, Hit::SteamInstall(s.id));
                ""
            }
        };
        let hint = fit(c, hint, sf, w);
        c.text(x, y + 48.0, &hint, sf, t.faint);
        k.y = (k.y + ch).max(y + 60.0) + 12.0;
        label(c, t, k, "Settings for this game");
        let tv = e.played.tv;
        let why = match (tv, self.tv) {
            _ if runs.is_some() => "Takes effect at the next start",
            (true, Some(false)) => "The TV set isn't on",
            (true, _) => "As large as the desktop there",
            (false, _) => "On the monitor you use",
        };
        self.setting(c, t, k, "Screen", why, &[("Monitor".into(), !tv, Hit::Screen(path.clone(), true)), ("TV set".into(), tv, Hit::Screen(path.clone(), false))]);
        if !tv {
            let why = if runs.is_some() { "Takes effect at the next start" } else { "Beside your other windows, or alone" };
            self.size_setting(c, t, k, why, &path, e.played.full);
        }
        if !tv && !e.played.full {
            let why = if runs.is_some() { "Takes effect at the next start" } else { "Less is faster and makes menus larger" };
            let own = e.played.pixels;
            // One chosen for a larger monitor stays in sight.
            let mut sizes = library::resolutions(self.pixels);
            if own != [0, 0] && !sizes.contains(&own) {
                sizes.push(own);
            }
            let name = |s: [u16; 2]| if s == [0, 0] { "As the window".to_string() } else { format!("{} × {}", s[0], s[1]) };
            let choices: Vec<_> = [[0, 0]].into_iter().chain(sizes).map(|s| (name(s), own == s, Hit::Pixels(path.clone(), s))).collect();
            self.setting(c, t, k, "Resolution", why, &choices);
        }
        if tv {
            let l = e.played.look;
            let later = |s: &str| if runs.is_some() { "Takes effect at the next start".to_string() } else { s.to_string() };
            let hit = |look| Hit::Look(path.clone(), look);
            let sizes = Look::SIZES.map(|size| {
                let name = if size == [0, 0] { "The TV's pixels".into() } else { format!("{} × {}", size[0], size[1]) };
                (name, l.size == size, hit(Look { size, ..l }))
            });
            self.setting(c, t, k, "Drawn in", &later("More is finer, less makes the writing larger"), &sizes);
            let filters = [(Flicker::Off, "Off"), (Flicker::Light, "Light"), (Flicker::Strong, "Strong")].map(|(filter, s)| (s.to_string(), l.filter == filter, hit(Look { filter, ..l })));
            self.setting(c, t, k, "Flicker filter", &later("Calms thin lines, a little softer"), &filters);
            let rates = [(false, "60 Hz"), (true, "50 Hz")].map(|(hz50, s)| (s.to_string(), l.hz50 == hz50, hit(Look { hz50, ..l })));
            self.setting(c, t, k, "Rate", &later("50 Hz has more lines and a picture geometry of its own"), &rates);
        }
        let pads = [("As it is".into(), !s.input, Hit::Input(s.id, false)), ("Translated by Steam".into(), s.input, Hit::Input(s.id, true))];
        self.setting(c, t, k, "Controller", "Buttons do nothing or the wrong thing? Let Steam translate them", &pads);
        self.setting(c, t, k, "Everything else", "Versions, language and add-ons are Steam's", &[("Open in Steam".into(), false, Hit::SteamPage(s.id))]);
        label(c, t, k, "What Steam says about it");
        let pad = match s.pad.as_str() {
            "full" => "Can be played with a controller",
            "partial" => "A controller works, some menus need the mouse",
            _ => "Made for keyboard and mouse",
        };
        let runs_how = if s.native { "Made for Linux" } else { "Made for Windows, runs through Proton" };
        let deck = ["Not tested on a Steam Deck", "Doesn't run on a Steam Deck", "Playable on a Steam Deck", "Runs well on a Steam Deck"][usize::from(s.deck.min(3))];
        let size = if s.size > 0 { format!("{} on the disk", bytes(s.size)) } else { String::new() };
        for l in [pad, runs_how, deck, &size].into_iter().filter(|l| !l.is_empty()) {
            c.text(k.x + 10.0, k.y + 8.0, l, sf, t.muted);
            k.y += 24.0;
        }
    }

    /// `find:WORDS`, `game:TITLE` or `pad:TITLE`, for checks.
    fn open_at(&mut self, cx: &mut Cx<Self>, page: &str) {
        if let Some(q) = page.strip_prefix("find:") {
            self.find.set(q);
            self.typed(cx);
        } else if let Some(e) = page.strip_prefix("game:").and_then(|q| self.list.iter().find(|e| library::matches(&e.title, q))) {
            self.page = Page::Game(e.game.path.clone());
            self.look_for_versions(cx);
        } else if page == "retroarch" {
            self.click(cx, Hit::Go(Page::Engine));
        } else if let Some(e) = page.strip_prefix("pad:").and_then(|q| self.list.iter().find(|e| library::matches(&e.title, q))) {
            (self.page, self.pad_open) = (Page::Pad(e.game.path.clone()), Some(0));
        }
    }

    fn size_setting(&mut self, c: &mut Canvas, t: &Theme, k: &mut Col, why: &str, path: &Path, full: bool) {
        let choices = [(false, "Window"), (true, "Full screen")].map(|(v, s)| (s.to_string(), full == v, Hit::Full(path.into(), v)));
        self.setting(c, t, k, "Size", why, &choices);
    }

    /// A line with what can be chosen at its right end.
    fn setting(&mut self, c: &mut Canvas, t: &Theme, k: &mut Col, name: &str, why: &str, choices: &[(String, bool, Hit)]) {
        let (mut mid, f) = (k.y + 28.0, ui(t, 13.0, false));
        let mut right = k.x + k.w - 10.0;
        // Many choices, or a slim window: they get lines of their own under the name.
        let wide: f32 = choices.iter().map(|(s, ..)| c.measure(s, f) + 36.0).sum();
        if choices.len() > 3 && wide > k.w - 280.0 {
            let (bf, sf, w) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false), k.w - 20.0);
            let (name, why) = (fit(c, name, bf, w), fit(c, why, sf, w));
            c.text(k.x + 10.0, mid - 10.0, &name, bf, t.text);
            c.text(k.x + 10.0, mid + 10.0, &why, sf, t.muted);
            mid += 42.0;
            let mut x = k.x + 10.0;
            for (s, on, hit) in choices {
                let pw = c.measure(s, f) + 28.0;
                if x > k.x + 10.0 && x + pw > k.x + k.w - 10.0 {
                    (x, mid) = (k.x + 10.0, mid + 38.0);
                }
                self.pill(c, t, x, mid - 15.0, s, *on, hit.clone());
                x += pw + 8.0;
            }
            k.y = mid + 28.0;
            return;
        }
        for (s, on, hit) in choices.iter().rev() {
            right -= c.measure(s, f) + 28.0;
            self.pill(c, t, right, mid - 15.0, s, *on, hit.clone());
            right -= 8.0;
        }
        let (bf, sf, w) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false), right - k.x - 14.0);
        let (name, why) = (fit(c, name, bf, w), fit(c, why, sf, w));
        c.text(k.x + 10.0, mid - 10.0, &name, bf, t.text);
        c.text(k.x + 10.0, mid + 10.0, &why, sf, t.muted);
        k.y += 60.0;
    }

    fn engine_page(&mut self, c: &mut Canvas, t: &Theme, k: &mut Col) {
        c.text(k.x + 10.0, k.y + 14.0, "RetroArch", ui(t, 24.0, true), t.text);
        k.y += 40.0;
        if !self.engine.ready {
            return lines(c, t, k, "Looking …", "");
        }
        let small = |c: &mut Canvas, k: &mut Col, s: &str| lines(c, t, k, "", s);
        match self.engine.version.clone() {
            None if self.installing => self.setting(c, t, k, "Not installed", "Installing …", &[]),
            None => self.setting(c, t, k, "Not installed", "The program that runs the games, from Arch's packages", &[("Install".into(), true, Hit::Install)]),
            Some(v) => self.setting(c, t, k, &format!("Version {v}"), "Updated with the system", &[]),
        }
        label(c, t, k, "Cores: one per system, from libretro's server");
        let cores = self.engine.cores.clone();
        if cores.iter().filter(|x| self.engine.old(x.0, &x.2)).count() > 1 {
            self.setting(c, t, k, "Newer ones are there", "The versions you have now are kept", &[("Update all".into(), true, Hit::FetchAll)]);
        }
        for (core, systems, state) in cores {
            let day = self.engine.server.as_ref().and_then(|s| s.get(core)).map(|s| s.0.clone());
            let old = self.engine.old(core, &state);
            let mut can = Vec::new();
            let why = match (&state, day) {
                _ if self.fetching.contains(core) => "downloading …".to_string(),
                (State::Missing, _) => {
                    can.push(("Download".to_string(), true, Hit::Fetch(core)));
                    "not there yet".into()
                }
                (State::Package, _) => "from Arch's packages, updated with the system".into(),
                (State::Own { previous, .. }, day) => {
                    if *previous {
                        can.push(("Swap with the one before".into(), false, Hit::Before(core)));
                    }
                    can.push(("Remove".into(), false, Hit::Remove(core)));
                    if old {
                        can.push(("Update".into(), true, Hit::Fetch(core)));
                    }
                    match day {
                        Some(d) if old => format!("downloaded, a newer one is from {d}"),
                        Some(_) => "downloaded, up to date".into(),
                        None => "downloaded".into(),
                    }
                }
            };
            self.setting(c, t, k, &systems.join(", "), &format!("{core} · {why}"), &can);
        }
        for s in SYSTEMS.iter().filter(|s| !s.files.is_empty()) {
            label(c, t, k, &format!("{}: files of the machine", s.name));
            for (name, what, needed, there) in engine::present(s) {
                let why = match (there, needed) {
                    (true, _) => "there",
                    (false, true) => "missing, games need it",
                    (false, false) => "missing, few games need it",
                };
                self.setting(c, t, k, what, &format!("{name} · {why}"), &[]);
            }
            small(c, k, "They come from a folder \"_bios\" or \"bios\" beside your collection at a game's start, or put them into RetroArch's system folder yourself.");
        }
        label(c, t, k, "For all games");
        let s = self.settings;
        let two = |now: bool, a: &str, b: &str, f: &dyn Fn(bool) -> Settings| [(a.to_string(), !now, Hit::Settings(f(false))), (b.to_string(), now, Hit::Settings(f(true)))];
        self.setting(c, t, k, "Pixels on the monitor", "The TV set always shows them as they are", &two(s.smooth, "Sharp", "Soft", &|v| Settings { smooth: v, ..s }));
        self.setting(c, t, k, "Size on the monitor", "Whole steps make every pixel the same size", &two(s.whole, "As large as fits", "Whole steps", &|v| Settings { whole: v, ..s }));
        self.setting(c, t, k, "Frames per second", "In the corner of the picture", &two(s.fps, "Hidden", "Shown", &|v| Settings { fps: v, ..s }));
        label(c, t, k, "Everything else");
        self.setting(c, t, k, "RetroArch's own menu", "What you change there stays, for all games", &[("Reset".into(), false, Hit::ResetRetroArch), ("Open".into(), false, Hit::OpenRetroArch)]);
        small(c, k, "Picture, sound delay and folders are luneo's: it sets them at every start, so that they fit the screen.");
    }

    fn pad_page(&mut self, c: &mut Canvas, t: &Theme, k: &mut Col, path: &Path) {
        let Some(e) = self.entry(path).cloned() else { return };
        let s = e.game.system;
        let f = ui(t, 24.0, true);
        let head = fit(c, &format!("Controller · {}", e.title), f, k.w - 20.0);
        c.text(k.x + 10.0, k.y + 14.0, &head, f, t.text);
        k.y += 44.0;
        let game = (!self.pad_all).then_some(path);
        let why = if self.now.as_ref().is_some_and(|n| n.path == path) { "Takes effect at the next start" } else { "A game's own buttons go first" };
        let scopes = [(false, "This game".to_string()), (true, format!("All {} games", s.name))].map(|(a, n)| (n, self.pad_all == a, Hit::PadAll(a)));
        self.setting(c, t, k, "Change for", why, &scopes);
        for (i, (now, (button, ..))) in pad::layout(s, game).into_iter().zip(BUTTONS).enumerate() {
            let (y, hit) = (k.y, Hit::PadOpen(i));
            let on = self.cell(&hit, [k.x, y, k.w, 44.0]);
            if on || self.hover.as_ref() == Some(&hit) {
                c.rrect(k.x, y, k.w, 44.0, 12.0, t.surface_hi);
            }
            let bf = ui(t, t.fs_body, false);
            c.text(k.x + 10.0, y + 22.0, button, bf, t.text);
            let w = c.measure(now, bf);
            c.text(k.x + k.w - w - 16.0, y + 22.0, now, bf, if now == NOTHING { t.faint } else { t.accent });
            self.hits.push([k.x, y, k.w, 44.0], hit);
            k.y += 44.0;
            if self.pad_open != Some(i) {
                continue;
            }
            k.y += 6.0;
            let mut x = k.x + 10.0;
            for does in s.does.iter().map(|d| d.0).chain([NOTHING]) {
                let w = c.measure(does, ui(t, 13.0, false)) + 28.0;
                if x > k.x + 10.0 && x + w > k.x + k.w - 10.0 {
                    (x, k.y) = (k.x + 10.0, k.y + 38.0);
                }
                x += self.pill(c, t, x, k.y, does, does == now, Hit::PadSet(path.to_path_buf(), i, does)) + 8.0;
            }
            k.y += 44.0;
        }
        k.y += 16.0;
        self.pill(c, t, k.x + 10.0, k.y, "Reset", false, Hit::PadReset(path.to_path_buf()));
        k.y += 40.0;
    }

    fn row(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, k: &mut Col, name: &str, s: &'static System, own: Option<&Entry>, hit: Hit, right: &str) {
        let y = k.y;
        let on = self.cell(&hit, [k.x, y, k.w, ROW]);
        k.y += ROW;
        if y + ROW < k.top || y > k.bottom {
            return;
        }
        if on || self.hover.as_ref() == Some(&hit) {
            c.rrect(k.x, y, k.w, ROW, 12.0, t.surface_hi);
        }
        match own {
            Some(e) => self.cover_of(cx, c, t, [k.x + 10.0, y + 9.0, 61.0, 46.0], e),
            None => self.cover(cx, c, t, [k.x + 10.0, y + 9.0, 61.0, 46.0], s, name),
        }
        let f = ui(t, 13.0, false);
        let rw = c.measure(right, f);
        c.text(k.x + k.w - rw - 16.0, y + ROW / 2.0, right, f, if right == "Add" { t.accent } else { t.muted });
        let bf = ui(t, t.fs_body, false);
        let full = arcade::full(s, name);
        let shown = fit(c, &library::title(&full), bf, k.w - rw - 130.0);
        c.text(k.x + 86.0, y + 22.0, &shown, bf, t.text);
        let sf = ui(t, t.fs_small, false);
        let under = fit(c, &if s.id == arcade::ID { format!("{} · {}", s.name, about(s, name)) } else { format!("{} {}", s.name, name.find(['(', '[']).map_or("", |i| &name[i..])) }, sf, k.w - rw - 130.0);
        c.text(k.x + 86.0, y + 42.0, &under, sf, t.muted);
        self.hits.push([k.x, y, k.w, ROW], hit);
    }

    fn find_page(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, k: &mut Col) {
        let q = self.find.text().to_string();
        let mine: Vec<Entry> = self.list.iter().filter(|e| !self.added.contains(&e.game.path)).filter(|e| library::matches(&e.game.name, &q) || library::matches(&e.title, &q) || (e.game.system.id == arcade::ID && library::matches(&arcade::words(&e.game.name), &q))).cloned().collect();
        if !mine.is_empty() {
            label(c, t, k, "Your games");
            for e in &mine {
                let s = if e.saved { "saved" } else if e.here() { "" } else { "not installed" };
                self.row(cx, c, t, k, &e.game.name, e.game.system, Some(e), Hit::Go(Page::Game(e.game.path.clone())), s);
            }
        }
        if self.conf.collections.is_empty() {
            k.y += 20.0;
            return lines(c, t, k, "Search a collection too?", "Drop its folder on this window. Files dropped here are added at once.");
        }
        label(c, t, k, "In your collection");
        if self.naming {
            lines(c, t, k, "", "The titles of the arcade games are on their way: until then only their file names are found.");
        }
        let Some(all) = self.collected.clone() else {
            return lines(c, t, k, "Reading the collection …", "Only the first time after opening this window.");
        };
        let mut n = 0;
        let boards = self.boards.clone();
        for p in all.iter() {
            let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let board = boards.contains(&name) && catalogue::by_folder(p).is_some_and(|s| s.id == arcade::ID);
            if !(if board { arcade::shown(&name, &boards) && library::matches(&arcade::words(&name), &q) } else { library::matches(&p.file_name().unwrap_or_default().to_string_lossy(), &q) }) {
                continue;
            }
            // A zip's system: from its folder's name; the file itself decides when it is added.
            let Some(s) = catalogue::by_type(&p.to_string_lossy()).or_else(|| catalogue::by_folder(p)) else { continue };
            n += 1;
            if n > MOST {
                return lines(c, t, k, "", "More found. Type another word.");
            }
            let have = self.list.iter().find(|e| e.game.system.id == s.id && e.game.path.file_name() == p.file_name()).map(|e| e.game.path.clone());
            let (hit, right) = match have {
                Some(own) => {
                    let new = self.added.contains(&own);
                    (Hit::Go(Page::Game(own)), if new { "added" } else { "in your games" })
                }
                None => (Hit::Add(p.clone()), if self.adding.contains(p) { "copying …" } else { "Add" }),
            };
            self.row(cx, c, t, k, &name, s, None, hit, right);
        }
        if n == 0 {
            lines(c, t, k, "Nothing found there", &self.conf.collections.join(", "));
        }
    }

    fn find_field(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, x: f32, w: f32) {
        let on = self.finding && cx.focused;
        c.rrect(x + 12.0, 12.0, w - 24.0, 36.0, 10.0, mix(t.surface_2, t.surface_hi, 0.35));
        if on {
            c.border(x + 12.0, 12.0, w - 24.0, 36.0, 10.0, 1.0, t.accent);
        }
        c.text(x + 24.0, 30.0, "\u{f002}", icon(14.0), t.muted);
        self.hits.push([x + 12.0, 12.0, w - 24.0, 36.0], Hit::Find);
        let clear = !self.find.text().is_empty();
        let f = ui(t, t.fs_body, false);
        self.find.paint(c, t, f, x + 48.0, 30.0 - f.size * 0.7, w - 92.0, on, "Search or add a game", t.text);
        if clear {
            c.text(x + w - 38.0, 30.0, "\u{f0156}", icon(15.0), t.muted);
            self.hits.push([x + w - 46.0, 14.0, 32.0, 32.0], Hit::ClearFind);
        }
    }

    fn side(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, h: f32) {
        c.rect(0.0, 0.0, SIDE_W, h, mix(t.surface, t.surface_2, 0.6));
        self.find_field(cx, c, t, 0.0, SIDE_W);
        let mut y = FIND_H;
        let f = ui(t, t.fs_body, false);
        for (id, name, n) in self.tabs() {
            let hit = Hit::Go(Page::List(id));
            let on = self.page == Page::List(id);
            if on || self.hover.as_ref() == Some(&hit) {
                c.rrect(8.0, y, SIDE_W - 16.0, 44.0, 10.0, if on { t.surface_hi } else { t.surface_2 });
            }
            c.text(20.0, y + 22.0, name, f, t.text);
            let s = n.to_string();
            let w = c.measure(&s, ui(t, t.fs_small, false));
            c.text(SIDE_W - 20.0 - w, y + 22.0, &s, ui(t, t.fs_small, false), t.faint);
            self.hits.push([8.0, y, SIDE_W - 16.0, 44.0], hit);
            y += 44.0;
        }
        let (hit, y) = (Hit::Go(Page::Engine), h - 52.0);
        let on = self.page == Page::Engine;
        if on || self.hover.as_ref() == Some(&hit) {
            c.rrect(8.0, y, SIDE_W - 16.0, 44.0, 10.0, if on { t.surface_hi } else { t.surface_2 });
        }
        c.text(20.0, y + 22.0, "RetroArch", f, t.text);
        let w = c.measure("cores, settings", ui(t, t.fs_small, false));
        c.text(SIDE_W - 20.0 - w, y + 22.0, "cores, settings", ui(t, t.fs_small, false), t.faint);
        self.hits.push([8.0, y, SIDE_W - 16.0, 44.0], hit);
        c.rect(SIDE_W - 1.0, 0.0, 1.0, h, t.line);
    }

    /// In the middle, over everything: another game is running.
    fn question(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, w: f32, h: f32) {
        let (Some(a), Some(now)) = (&self.ask, self.now.clone().or_else(library::running)) else { return };
        let (waits, wanted) = (a.waits.is_some(), a.path.as_ref().and_then(|p| self.entry(p)).map(|e| e.title.clone()));
        let steam = steam::id(&now.path).is_some();
        self.hits.push([0.0, 0.0, w, h], if waits { Hit::Question } else { Hit::Stay });
        c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 170));
        let bw = (w - 32.0).min(520.0);
        let slim = bw < 460.0;
        let bh = if waits { 118.0 } else if slim { 262.0 } else { 178.0 };
        let (x, y) = ((w - bw) / 2.0, (h - bh) / 2.0);
        c.rrect(x, y, bw, bh, 18.0, t.surface_2);
        c.border(x, y, bw, bh, 18.0, 1.0, t.line_strong);
        self.hits.push([x, y, bw, bh], Hit::Question);
        let runs = self.entry(&now.path).cloned();
        let title = runs.as_ref().map_or_else(|| library::title_of(&now.path), |e| e.title.clone());
        let mut left = x + 24.0;
        if let Some(e) = &runs {
            self.cover_of(cx, c, t, [left, y + 24.0, 93.0, 70.0], e);
            left += 111.0;
        }
        let (hf, bf, tw) = (ui(t, 18.0, true), ui(t, t.fs_body, false), x + bw - 24.0 - left);
        let head = fit(c, &title, hf, tw);
        c.text(left, y + 38.0, &head, hf, t.text);
        let place = if now.monitor { "monitor" } else { "TV set" };
        let (one, two) = if waits {
            (if steam { "Quitting …" } else { "Saving and quitting …" }.to_string(), format!("Then {} starts.", wanted.unwrap_or_default()))
        } else {
            (format!("is running on the {place} for {}.", span(library::now().saturating_sub(now.since))), match (wanted.is_some(), steam) {
                (true, false) => "Only one game can run. Quitting saves it.",
                (true, true) => "Only one can run. Unsaved progress is lost.",
                _ => "Unsaved progress is lost.",
            }.into())
        };
        for (i, s) in [one, two].iter().enumerate() {
            let s = fit(c, s, bf, tw);
            c.text(left, y + 64.0 + 22.0 * i as f32, &s, bf, t.muted);
        }
        if waits {
            return;
        }
        let (mut px, mut py) = (x + 24.0, y + 124.0);
        let all = [("Quit and start the other", true, Hit::Switch), ("Only quit", false, Hit::QuitOnly), ("Cancel", false, Hit::Stay)];
        let quit = [("Quit", true, Hit::QuitOnly), ("Cancel", false, Hit::Stay)];
        for (s, on, hit) in if self.ask.as_ref().is_some_and(|a| a.path.is_none()) { &quit[..] } else { &all[..] }.iter().cloned() {
            let pw = self.pill(c, t, px, py, s, on, hit);
            if slim {
                py += 42.0;
            } else {
                px += pw + 10.0;
            }
        }
    }

    fn bar(&mut self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, y: f32, w: f32, now: &Now) {
        c.rect(0.0, y, w, BAR_H, mix(t.surface, t.surface_2, 0.6));
        c.rect(0.0, y, w, 1.0, t.line);
        self.hits.push([0.0, y, w, BAR_H], Hit::Go(Page::Game(now.path.clone())));
        let mut x = 20.0;
        let mut name = library::title_of(&now.path);
        if let Some(e) = self.entry(&now.path).cloned() {
            self.cover_of(cx, c, t, [x, y + 15.0, 61.0, 46.0], &e);
            name = e.title;
            x += 77.0;
        }
        let (word, hit) = if now.phase == Phase::Rests { ("Continue", Hit::Wake) } else { (quit_word(now), Hit::Quit) };
        let pw = c.measure(word, ui(t, 13.0, false)) + 28.0;
        self.pill(c, t, w - pw - 20.0, y + 23.0, word, true, hit);
        let f = ui(t, t.fs_body, false);
        let shown = fit(c, &name, f, w - x - pw - 40.0);
        c.text(x, y + 28.0, &shown, f, t.text);
        c.text(x, y + 48.0, doing(now), ui(t, t.fs_small, false), t.accent);
        x += c.measure(doing(now), ui(t, t.fs_small, false)) + 6.0;
        let s = format!("on the {} · {}", if now.monitor { "monitor" } else { "TV set" }, span(library::now().saturating_sub(now.since)));
        c.text(x, y + 48.0, &s, ui(t, t.fs_small, false), t.muted);
    }
}

/// The cell next to `i` in the direction of an arrow key: beside it in its line, or in the nearest line above or below.
fn next(cells: &[[f32; 4]], i: usize, k: Keysym) -> Option<usize> {
    let [x, y, w, h] = cells[i];
    let line = |r: &[f32; 4]| r[1] < y + h - 1.0 && r[1] + r[3] > y + 1.0;
    let all = cells.iter().enumerate().filter(|(j, _)| *j != i);
    let far = |v: f32| (v * 10.0) as i64;
    match k {
        Keysym::Right => all.filter(|(_, r)| line(r) && r[0] > x).min_by_key(|(_, r)| far(r[0] - x)),
        Keysym::Left => all.filter(|(_, r)| line(r) && r[0] < x).min_by_key(|(_, r)| far(x - r[0])),
        _ => {
            let down = k == Keysym::Down;
            let way = |r: &[f32; 4]| if down { r[1] - y } else { y + h - r[1] - r[3] };
            // In that line: what lies over or under it, then what is nearest.
            let gap = |r: &[f32; 4]| (r[0] - x - w).max(x - r[0] - r[2]).max(0.0);
            all.filter(|(_, r)| !line(r) && way(r) > 0.0).min_by_key(|(_, r)| (far(way(r)), far(gap(r)), far((r[0] - x).abs())))
        }
    }
    .map(|(j, _)| j)
}

/// Last played and most played first; what is equal by title.
fn sort(list: &mut [Entry], (by, turned): (Sort, bool)) {
    list.sort_by_cached_key(|e| {
        let n = match by {
            Sort::Title => 0,
            Sort::Last => e.played.last,
            Sort::Time => e.played.secs,
        };
        (std::cmp::Reverse(n), e.title.to_lowercase())
    });
    if turned {
        list.reverse();
    }
}

/// The picture, else a tile with the first letters.
fn draw_cover(cx: &Cx<Games>, c: &mut Canvas, t: &Theme, [x, y, w, h]: [f32; 4], picture: Option<&Path>, title: &str) {
    let round = (h * 0.09).clamp(5.0, 14.0);
    if let Some(p) = picture {
        c.rrect(x, y, w, h, round, t.surface_2);
        let key = cx.images.file_fit(p, Fit::Contain);
        c.image(x, y, w, h, round, key);
        return;
    }
    c.rrect(x, y, w, h, round, mix(tint(title), Rgba(0, 0, 0, 255), 0.25));
    let first: String = title.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric())).take(2).collect();
    centred(c, x + w / 2.0, y + h / 2.0, &first.to_uppercase(), ui(t, (h * 0.34).round(), true), Rgba(0, 0, 0, 150));
}

fn bytes(n: u64) -> String {
    match n as f64 / f64::from(1 << 30) {
        g if g < 1.0 => format!("{:.0} MB", g * 1024.0),
        g => format!("{g:.1} GB"),
    }
}

fn label(c: &mut Canvas, t: &Theme, k: &mut Col, s: &str) {
    if k.sees(LABEL) {
        c.text(k.x + 10.0, k.y + 26.0, s, ui(t, t.fs_small, false), t.faint);
    }
    k.y += LABEL;
}

/// A sentence with a second, smaller one below, broken into lines.
fn lines(c: &mut Canvas, t: &Theme, k: &mut Col, head: &str, text: &str) {
    if !head.is_empty() {
        c.text(k.x + 10.0, k.y + 14.0, head, ui(t, t.fs_body, false), t.text);
        k.y += 26.0;
    }
    let f = ui(t, t.fs_small, false);
    let mut line = String::new();
    for word in text.split_whitespace() {
        let more = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if c.measure(&more, f) > k.w - 20.0 && !line.is_empty() {
            c.text(k.x + 10.0, k.y + 10.0, &line, f, t.muted);
            k.y += 20.0;
            line = word.to_string();
        } else {
            line = more;
        }
    }
    c.text(k.x + 10.0, k.y + 10.0, &line, f, t.muted);
    k.y += 28.0;
}

impl luneo_kit::App for Games {
    fn paint(&mut self, cx: &mut Cx<Self>, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        self.hits = Hits::default();
        c.rect(0.0, 0.0, w, h, t.surface);
        let narrow = w < NARROW;
        let bar = self.now.clone().filter(|n| self.page != Page::Game(n.path.clone()));
        let full = h;
        let hint = self.padded && self.now.as_ref().is_none_or(|n| n.phase == Phase::Rests);
        let h = h - if bar.is_some() { BAR_H } else { 0.0 } - if hint { HINT_H } else { 0.0 };
        let left = if narrow { 0.0 } else { SIDE_W };
        let game = matches!(self.page, Page::Game(_) | Page::Pad(_) | Page::Engine);
        let head = if narrow && !game { FIND_H } else { 0.0 };
        let pad = if narrow { 12.0 } else { 28.0 };
        let most = if matches!(self.page, Page::List(_)) { 1200.0 } else { 900.0 };
        let cw = (w - left - 2.0 * pad).min(most);
        let view = h - head;
        self.cells.clear();
        c.clip(left, head, w - left, view);
        let mut k = Col { x: left + (w - left - cw) / 2.0, w: cw, y: head - self.scroll, top: head, bottom: h };
        let top = k.y;
        if game {
            let r = [k.x, k.y + 14.0, 40.0, 36.0];
            if self.hover == Some(Hit::Back) {
                c.rrect(r[0], r[1], r[2], r[3], 10.0, t.surface_hi);
            }
            centred(c, r[0] + 20.0, r[1] + 18.0, "\u{f060}", icon(16.0), t.muted);
            self.hits.push(r, Hit::Back);
            k.y += 64.0;
        }
        match self.page.clone() {
            Page::List(s) => self.list_page(cx, c, &t, &mut k, s, narrow),
            Page::Game(p) => self.game_page(cx, c, &t, &mut k, &p, narrow),
            Page::Pad(p) => self.pad_page(c, &t, &mut k, &p),
            Page::Find => self.find_page(cx, c, &t, &mut k),
            Page::Engine => self.engine_page(c, &t, &mut k),
        }
        c.unclip();
        self.hits.clip_since(0, [left, head, w - left, view]);
        self.max = (k.y - top + 24.0 - view).max(0.0);
        for e in &mut self.cells {
            e.1[1] -= top;
        }
        if self.found() {
            self.follow |= self.padded;
            cx.redraw();
        }
        let page = self.cells.len();
        let mut y = self.scroll;
        if std::mem::take(&mut self.follow)
            && let Some(e) = self.sel.map(|i| &self.cells[i])
        {
            y = y.min(if e.1[1] < 120.0 { 0.0 } else { e.1[1] - 16.0 }).max(e.1[1] + e.1[3] + 16.0 - view);
        }
        y = y.clamp(0.0, self.max);
        if y != self.scroll {
            self.scroll = y;
            cx.redraw();
        }
        if head > 0.0 {
            self.find_field(cx, c, &t, 0.0, w);
        }
        if !narrow {
            self.side(cx, c, &t, h);
        }
        if let Some(n) = &bar {
            self.bar(cx, c, &t, h, w, n);
        }
        if hint {
            self.hint(c, &t, h, w);
        }
        if let Some(n) = self.note.clone() {
            let f = ui(&t, t.fs_body, false);
            let s = fit(c, &n, f, w - left - 80.0);
            let nw = c.measure(&s, f) + 32.0;
            let r = [left + (w - left - nw) / 2.0, h - 58.0, nw, 40.0];
            c.rrect(r[0], r[1], r[2], r[3], 12.0, t.surface_hi);
            c.border(r[0], r[1], r[2], r[3], 12.0, 1.0, t.line_strong);
            c.text(r[0] + 16.0, r[1] + 20.0, &s, f, t.text);
            self.hits.push(r, Hit::ClearNote);
        }
        self.question(cx, c, &t, w, full);
        // The buttons of the bar and the question have keys of their own.
        self.cells.truncate(page);
    }

    fn key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, _: bool) {
        cx.redraw();
        let m = cx.mods;
        if self.ask.is_some() {
            return match e.keysym {
                Keysym::Return | Keysym::KP_Enter => self.click(cx, self.yes()),
                Keysym::Escape if self.ask.as_ref().is_some_and(|a| a.waits.is_none()) => self.ask = None,
                _ => {}
            };
        }
        match e.keysym {
            Keysym::f | Keysym::k if m.ctrl => {
                self.finding = true;
                self.find.field.select_all();
                if matches!(self.page, Page::Game(_) | Page::Pad(_) | Page::Engine) {
                    self.go(Page::List(None));
                    self.finding = true;
                }
            }
            Keysym::Up | Keysym::Down => self.step(e.keysym),
            Keysym::Left | Keysym::Right if !self.finding && !m.alt => self.step(e.keysym),
            Keysym::Page_Up | Keysym::Page_Down => {
                let d = cx.size().1 * 0.75;
                self.scroll = (self.scroll + if e.keysym == Keysym::Page_Down { d } else { -d }).clamp(0.0, self.max);
                (self.sel, self.want, self.padded) = (None, None, false);
            }
            Keysym::Escape if self.finding || self.page == Page::Find => self.clear_find(),
            Keysym::Escape if self.sel.is_some() && !self.padded => (self.sel, self.want) = (None, None),
            Keysym::Escape => self.back(),
            Keysym::Return | Keysym::KP_Enter => {
                let first = (self.page == Page::Find).then_some(0);
                let game = match &self.page {
                    Page::Game(p) if self.now.as_ref().is_none_or(|n| n.path != *p) => self.entry(p).map(|e| Hit::Start(p.clone(), e.saved)),
                    _ => None,
                };
                if let Some(h) = self.sel.or(first).and_then(|i| self.cells.get(i)).map(|c| c.0.clone()).or(game) {
                    self.click(cx, h);
                }
            }
            _ if self.finding => {
                let r = self.find.key(e, m);
                let changed = matches!(r, Edit::Changed | Edit::Cut(_));
                match r {
                    Edit::Copy(s) | Edit::Cut(s) => cx.copy_text(s),
                    Edit::Paste => cx.paste(),
                    _ => {}
                }
                if changed {
                    self.typed(cx);
                }
            }
            Keysym::Left if m.alt => self.back(),
            Keysym::BackSpace => self.back(),
            Keysym::slash => self.finding = true,
            Keysym::F5 => {
                (self.ready, self.collected) = (false, None);
                self.reload(cx);
            }
            _ => {}
        }
    }

    fn pointer(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Pointer) {
        let hit = self.hits.at(x, y).map(|h| h.1.clone());
        match p {
            Pointer::Move => {
                if matches!(&self.press, Some((_, _, Hit::Find))) {
                    self.find.drag(x, y);
                    return cx.redraw();
                }
                // The mouse took over: what it points at is enough.
                let moved = self.pointed.replace((x, y)).is_some_and(|o| (o.0 - x).abs().max((o.1 - y).abs()) > 2.0);
                if moved && std::mem::take(&mut self.padded) {
                    (self.sel, self.want) = (None, None);
                    cx.redraw();
                }
                if hit != self.hover {
                    cx.cursor(match hit {
                        None => Shape::Default,
                        Some(Hit::Find) => Shape::Text,
                        Some(_) => Shape::Pointer,
                    });
                    self.hover = hit;
                    cx.redraw();
                }
            }
            Pointer::Leave => {
                self.hover = None;
                cx.redraw();
            }
            Pointer::Press { button: 0x110, clicks } => {
                self.finding = hit == Some(Hit::Find) || (self.finding && self.page == Page::Find);
                if hit == Some(Hit::Find) {
                    self.find.press(x, y, clicks, cx.mods.shift);
                }
                self.press = hit.map(|h| (x, y, h));
                cx.redraw();
            }
            // The mouse's back button.
            Pointer::Press { button: 0x113, .. } => {
                self.back();
                cx.redraw();
            }
            Pointer::Release { button: 0x110 } => {
                cx.redraw();
                let Some((px, py, h)) = self.press.take() else { return };
                if (x - px).abs().max((y - py).abs()) <= 6.0 && hit.as_ref() == Some(&h) {
                    self.click(cx, h);
                }
            }
            Pointer::Scroll { dy, .. } if self.ask.is_none() => {
                self.scroll = (self.scroll + dy).clamp(0.0, self.max);
                cx.redraw();
            }
            _ => {}
        }
    }

    fn pasted(&mut self, cx: &mut Cx<Self>, p: Paste) {
        match p {
            Paste::Text(s) => {
                self.find.insert(s.trim());
                self.typed(cx);
                cx.redraw();
            }
            p => self.dropped(cx, 0.0, 0.0, p),
        }
    }

    fn drag_over(&mut self, _: &mut Cx<Self>, _: Option<(f32, f32)>) -> bool {
        true
    }

    /// Files are added; a folder becomes a collection to search in.
    fn dropped(&mut self, cx: &mut Cx<Self>, _: f32, _: f32, p: Paste) {
        let Paste::Files(files) = p else { return };
        for f in files {
            if !f.is_dir() {
                self.add(cx, f);
                continue;
            }
            match library::add_collection(&f) {
                Ok(()) => {
                    self.collected = None;
                    self.reload(cx);
                    self.say(cx, format!("The search looks into {} now", f.display()));
                }
                Err(e) => self.say(cx, e),
            }
        }
    }

    fn focus(&mut self, cx: &mut Cx<Self>, on: bool) {
        self.listen(cx, on);
        if on {
            // Started or added elsewhere meanwhile.
            self.reload(cx);
        }
        cx.redraw();
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (1180, 820)
    }
}

/// For checks: `--snapshot FILE WxH [list|find:WORDS|game:TITLE|pad:TITLE]` writes one frame as a picture,
/// `--find WORDS` types into the search, `--page game:TITLE` opens a page and `--clicks MS:X,Y;…` clicks into the open window at these times.
pub fn run(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let (mut t, mut given, mut shot, mut clicks, mut words) = (ThemeArgs::default(), false, None, Vec::new(), None);
    while let Some(a) = args.next() {
        if t.take(&a, || args.next())? {
            given = true;
        } else if a == "--snapshot" {
            shot = args.next().zip(args.next()).map(|(f, s)| (f, s, args.next().unwrap_or_default()));
        } else if a == "--find" {
            words = Some(format!("find:{}", args.next().ok_or("--find needs words")?));
        } else if a == "--page" {
            words = Some(args.next().ok_or("--page needs game:TITLE")?);
        } else if a == "--clicks" {
            let one = |s: &str| {
                let (ms, at) = s.split_once(':')?;
                let (x, y) = at.split_once(',')?;
                Some((ms.parse::<u64>().ok()?, x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))
            };
            clicks = args.next().and_then(|s| s.split(';').map(one).collect::<Option<Vec<_>>>()).ok_or("--clicks MS:X,Y;…")?;
        } else {
            return Err(format!("unknown argument {a}"));
        }
    }
    if !given {
        t = luneo_kit::desk::theme().unwrap_or_default();
    }
    let o = Options { app_id: "luneo-games", title: "Games".into(), min_size: Some((380, 420)), theme: t.theme(), scale120: 120, image_budget: 96 << 20 };
    let make = |cx: &mut Cx<Games>| {
        // The first frame already has its content (at most this wait).
        cx.hold(Duration::from_millis(250));
        let mut a = Games::new(Page::List(None));
        a.reload(cx);
        if let Some(q) = words {
            cx.after(Duration::from_millis(1500), move |a: &mut Games, cx| {
                a.open_at(cx, &q);
                cx.redraw();
            });
        }
        for (ms, x, y) in clicks {
            cx.after(Duration::from_millis(ms), move |a: &mut Games, cx| {
                use luneo_kit::App;
                for p in [Pointer::Move, Pointer::Press { button: 0x110, clicks: 1 }, Pointer::Release { button: 0x110 }] {
                    a.pointer(cx, x, y, p);
                }
            });
        }
        Ok(a)
    };
    let Some((file, size, page)) = shot else { return luneo_kit::run(o, make).map(|_| ()) };
    let (w, h) = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).ok_or("--snapshot FILE WxH")?;
    let make = |cx: &mut Cx<Games>| {
        let mut a = make(cx)?;
        a.conf = Conf::load()?;
        a.list = library::load(&a.conf);
        a.open_at(cx, &page);
        Ok(a)
    };
    let (_, w, h, px) = luneo_kit::snapshot(o, (w, h), make, |a| a.ready && !a.collecting && (a.page != Page::Engine || a.engine.ready))?;
    luneo_kit::draw::write_pam(&file, w, h, &px).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_go_by_place() {
        // A row over the whole width, a line of three buttons, one at the right, another row.
        let c = [[0.0, 0.0, 500.0, 64.0], [300.0, 100.0, 60.0, 30.0], [10.0, 100.0, 60.0, 30.0], [100.0, 100.0, 60.0, 30.0], [400.0, 160.0, 90.0, 30.0], [0.0, 220.0, 500.0, 64.0]];
        let go = |i, k| next(&c, i, k);
        assert_eq!([go(0, Keysym::Down), go(2, Keysym::Right), go(3, Keysym::Right), go(1, Keysym::Right)], [Some(2), Some(3), Some(1), None]);
        assert_eq!([go(1, Keysym::Left), go(2, Keysym::Down), go(4, Keysym::Down), go(5, Keysym::Up), go(4, Keysym::Up)], [Some(3), Some(4), Some(5), Some(4), Some(1)]);
        assert_eq!([go(2, Keysym::Up), go(0, Keysym::Up), go(5, Keysym::Down), go(0, Keysym::Left)], [Some(0), None, None, None]);
    }

    #[test]
    fn list_order_and_tags() {
        assert_eq!(tags("Mr. Nutz (Europe) (En,Fr) [!]"), "Europe · En, Fr");
        assert_eq!((tags("Great Giana Sisters").as_str(), when(0).as_str(), when(library::now() - 7300).as_str()), ("", "never", "2 h ago"));
        let entry = |title: &str, last, secs| Entry {
            game: crate::game::Game { path: title.into(), name: title.into(), system: &SYSTEMS[0], norm: Norm::Pal },
            title: title.into(),
            played: library::Played { last, secs, ..Default::default() },
            saved: false, steam: None,
        };
        let mut l = vec![entry("b", 5, 100), entry("C", 0, 0), entry("a", 0, 0), entry("d", 9, 50)];
        for (by, want) in [((Sort::Last, false), "dbaC"), ((Sort::Time, false), "bdaC"), ((Sort::Title, false), "abCd"), ((Sort::Title, true), "dCba")] {
            sort(&mut l, by);
            assert_eq!(l.iter().map(|e| e.title.as_str()).collect::<String>(), want, "{by:?}");
        }
    }

    #[test]
    fn times() {
        assert_eq!((span(30).as_str(), span(3000).as_str(), span(6000).as_str()), ("less than a minute", "50 min", "1 h 40 min"));
    }
}
