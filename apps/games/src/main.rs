//! luneo-games: games of old systems on the TV set, each in the mode of its console.
//!
//! `luneo-games`               the window
//! `luneo-games run FILE [--resume] [--system ID] [--norm pal|ntsc] [--screen NAME | --monitor]`
//! `luneo-games show FILE …`   says what `run` would do
//! `luneo-games steam APPID`   starts a Steam game and stays while it runs
//! `luneo-games geometry`      puts the desktop's picture on the TV set right
//! `luneo-games lag`           measures with a camera how much later than a monitor the TV set is
//! `luneo-games retroarch`     RetroArch's own menu, for its settings
//! `luneo-games systems`       lists the systems

mod arcade;
mod catalogue;
mod covers;
mod debug;
mod engine;
mod game;
mod geometry;
mod joypad;
mod lag;
mod launch;
mod library;
mod menu;
mod pad;
mod probe;
mod procs;
mod retroarch;
mod screen;
mod steam;
mod wait;
mod window;

use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use catalogue::Norm;
use game::Game;

const USAGE: &str = "usage: luneo-games [--theme T] [--override K=V]…\n       luneo-games run|show FILE [--resume] [--system ID] [--norm pal|ntsc] [--screen NAME | --monitor]\n       luneo-games steam APPID\n       luneo-games geometry [--screen NAME]\n       luneo-games lag [--screen NAME] [--monitor OUTPUT] [--camera FILE]\n       luneo-games retroarch\n       luneo-games systems";

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
    wait::knock();
}

static MENU: AtomicBool = AtomicBool::new(false);

extern "C" fn wants_menu(_: libc::c_int) {
    MENU.store(true, Ordering::Relaxed);
    wait::knock();
}

static WAKE: AtomicBool = AtomicBool::new(false);

extern "C" fn wake(_: libc::c_int) {
    WAKE.store(true, Ordering::Relaxed);
    wait::knock();
}

/// SIGUSR1 opens the menu over the game, SIGUSR2 goes on with one that rests.
fn menu_signals() {
    // SAFETY: the handlers only set flags and write to a pipe.
    unsafe {
        libc::signal(libc::SIGUSR1, wants_menu as *const () as libc::sighandler_t);
        libc::signal(libc::SIGUSR2, wake as *const () as libc::sighandler_t);
    }
}

/// A switch of this app in Setup; all are on by default.
pub fn setting(key: &str) -> bool {
    let doc: Option<toml::Table> = std::fs::read_to_string(luneo_wmconf::default_path()).ok().and_then(|t| t.parse().ok());
    doc.and_then(|d| d.get("app")?.get("games")?.get(key)?.as_bool()).unwrap_or(true)
}

/// `program` in a unit of its own, on this desktop: it stays when we end.
pub fn unit(name: &str, program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut c = luneo_proto::spawn::command("systemd-run");
    c.args(["--user", "--quiet", "--collect", &format!("--unit={name}-{}", library::now())]);
    for k in ["WAYLAND_DISPLAY", "DISPLAY", "XDG_CURRENT_DESKTOP", "DBUS_SESSION_BUS_ADDRESS", "XDG_STATE_HOME", "XDG_CONFIG_HOME", "LUNEO_CONFIG", "LUNEO_GAMES_EXTRA", "PIPEWIRE_REMOTE", "PULSE_SERVER"] {
        if let Ok(v) = std::env::var(k) {
            c.arg(format!("--setenv={k}={v}"));
        }
    }
    c.arg(program);
    c
}

#[derive(Default)]
struct Args {
    file: Option<PathBuf>,
    resume: bool,
    system: Option<String>,
    norm: Option<Norm>,
    screen: Option<String>,
    monitor: bool,
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// A program of ours: next to this one (the start menu's PATH lacks ~/.local/bin), else from PATH.
pub fn program(name: &str) -> PathBuf {
    std::env::current_exe().ok().map(|p| p.with_file_name(name)).filter(|p| p.is_file()).unwrap_or_else(|| name.into())
}

pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    base.unwrap_or_else(|| home().join(".local/state")).join("luneo/games")
}

fn args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--resume" => a.resume = true,
            "--monitor" => a.monitor = true,
            "--system" => a.system = Some(value()?),
            "--screen" => a.screen = Some(value()?),
            "--norm" => {
                a.norm = Some(match value()?.as_str() {
                    "pal" => Norm::Pal,
                    "ntsc" => Norm::Ntsc,
                    other => return Err(format!("--norm {other}: pal or ntsc")),
                })
            }
            _ if arg.starts_with("--") || a.file.is_some() => return Err(USAGE.into()),
            _ => a.file = Some(arg.into()),
        }
    }
    Ok(a)
}

/// One game at a time; signals end it in order.
fn alone(state: &Path) -> Result<std::fs::File, String> {
    let lock = std::fs::File::create(state.join("lock")).map_err(|e| e.to_string())?;
    // SAFETY: plain syscall on an open file.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("A game is already running. Quit it first.".into());
    }
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only sets a flag.
        unsafe { libc::signal(signal, stop as *const () as libc::sighandler_t) };
    }
    Ok(lock)
}

/// RetroArch itself, for its settings.
fn retroarch_menu() -> Result<(), String> {
    let state = state_dir();
    std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
    let _lock = alone(&state)?;
    let (output, rate) = screen::outputs().into_iter().find(|o| !o.0.starts_with("NET-")).ok_or("No monitor found.")?;
    let config = retroarch::prepare_menu(&state, rate)?;
    let _running = library::Running::menu()?;
    screen::to_output("retroarch", output, false);
    play(None, &config, None, None)
}

fn start(a: &Args, dry: bool) -> Result<(), String> {
    let file = a.file.as_deref().ok_or(USAGE)?;
    let known = file.canonicalize().ok().and_then(|p| library::played().remove(&p)).unwrap_or_default();
    let game = Game::open(file, a.system.as_deref(), a.norm.or(known.norm))?;
    let core = retroarch::core(game.system.core);
    let missing = if core.is_some() && !dry { engine::files(game.system, &library::Conf::load().unwrap_or_default().collections()) } else { Vec::new() };
    let title = library::title(&arcade::full(game.system, &game.name));
    let board = match &core {
        Some(core) if game.system.id == arcade::ID => Some(arcade::board(core, &title, &game.name, &game.path)?),
        _ => None,
    };
    let own = board.as_ref().map(arcade::way);
    let way = own.as_ref().or(game.system.way(game.norm)).ok_or("no such norm")?;
    let monitor = a.monitor || (a.screen.is_none() && known.on_monitor(board.is_some_and(|b| b.upright)));
    if dry {
        println!("{}: {} {:?}, {}, picture {:?}", game.name, game.system.name, game.norm, way.mode, way.picture);
        println!("core: {}", core.as_deref().map_or("missing".into(), |p| p.display().to_string()));
        return Ok(());
    }
    let core = core.ok_or_else(|| format!("The core for {} is missing. The game's page can download it.", game.system.name))?;
    if !missing.is_empty() {
        return Err(format!("{} needs {}: put the file into {}.", game.system.name, missing.join(" and "), retroarch::home().join("system").display()));
    }
    let state = state_dir();
    std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
    let _lock = alone(&state)?;
    if board.is_some() {
        library::change(&game.path, |p| p.board = board)?;
    }
    menu_signals();
    let cut = way.cut(known.cut, monitor);
    let config = |rate| retroarch::prepare(&state, &game, way, cut, a.resume, rate);
    if monitor {
        let (output, rate) = screen::outputs().into_iter().find(|o| !o.0.starts_with("NET-")).ok_or("No monitor found.")?;
        let config = config(Some(rate))?;
        let mut running = library::Running::begin(&game, true)?;
        screen::to_output("retroarch", output.clone(), known.full);
        return play(Some((&core, &game.path)), &config, None, Some((&mut running, output)));
    }
    if board.is_some() && !geometry::fresh_wm() {
        return Err("luneo was updated: games of this kind need `luneo restart-wm` once before the TV set can show them.".into());
    }
    let config = config(None)?;
    let screen = screen::Screen::switch(luneo_wmconf::default_path(), &state, a.screen.as_deref(), way.mode)?;
    let mut running = library::Running::begin(&game, false)?;
    play(Some((&core, &game.path)), &config, Some(&screen.name), Some((&mut running, format!("NET-{}", screen.name))))
}

/// Runs RetroArch until it ends or we are asked to stop.
/// `over`: where the menu over the game goes.
fn play(game: Option<(&Path, &Path)>, config: &Path, screen: Option<&str>, mut over: Option<(&mut library::Running, String)>) -> Result<(), String> {
    let mut cmd = Command::new("retroarch");
    cmd.arg("-c").arg(config);
    match game {
        Some((core, game)) => cmd.arg("-L").arg(core).arg(game),
        None => cmd.arg("--menu"),
    };
    // The sound output of the TV set (luneo-wm).
    let sound = config.with_file_name("sound.cfg");
    // LUNEO_GAMES_EXTRA: more lines for RetroArch, for checks.
    let extra = std::env::var("LUNEO_GAMES_EXTRA").unwrap_or_default();
    let device = screen.map_or(String::new(), |s| format!("audio_device = \"luneo-beam-{s}\"\n"));
    std::fs::write(&sound, format!("{device}{extra}\n")).map_err(|e| e.to_string())?;
    cmd.arg("--appendconfig").arg(&sound);
    // Its commands come from here.
    cmd.stdin(Stdio::piped());
    // SAFETY: prctl is async-signal-safe. RetroArch must not outlive us, nobody would put the mode back.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    };
    let waiter = wait::Waiter::new();
    let mut child = cmd.spawn().map_err(|e| format!("retroarch: {e}"))?;
    let ends = wait::Ends::of(child.id() as i32);
    let mut asked: Option<Instant> = None;
    let title = game.map(|g| library::title_of(g.1)).unwrap_or_default();
    // RetroArch pauses itself: its sound ends cleanly.
    let mut rests = false;
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return if status.success() || asked.is_some() { Ok(()) } else { Err(format!("RetroArch ended with {status}.")) };
        }
        let (wants, wake) = (MENU.swap(false, Ordering::Relaxed), WAKE.swap(false, Ordering::Relaxed));
        if let Some((running, output)) = over.as_mut().filter(|_| asked.is_none() && (wants || (wake && rests))) {
            if !std::mem::replace(&mut rests, true) {
                tell(&mut child, "PAUSE_TOGGLE");
            }
            let choice = if wants { menu::ask(output, &title, menu::Kind::Retro, || STOP.load(Ordering::Relaxed) || !matches!(child.try_wait(), Ok(None))) } else { None };
            // Pressed while the menu was open.
            MENU.store(false, Ordering::Relaxed);
            if choice == Some(menu::Choice::Games) {
                running.phase(library::Phase::Rests)?;
                screen::show_games();
                continue;
            }
            tell(&mut child, "PAUSE_TOGGLE");
            rests = false;
            running.phase(library::Phase::Runs)?;
            screen::windows_of(0, |p| p == child.id() as i32).iter().for_each(|w| screen::focus_window(w.id));
            match choice {
                Some(menu::Choice::Save) => tell(&mut child, "SAVE_STATE"),
                Some(menu::Choice::Load) => tell(&mut child, "LOAD_STATE"),
                Some(menu::Choice::RetroArch) => tell(&mut child, "MENU_TOGGLE"),
                Some(menu::Choice::Quit) => STOP.store(true, Ordering::Relaxed),
                _ => {}
            }
        }
        match asked {
            None if STOP.load(Ordering::Relaxed) => {
                // SAFETY: our own child, not waited for yet.
                unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
                asked = Some(Instant::now());
            }
            Some(t) if t.elapsed() > Duration::from_secs(5) => {
                let _ = child.kill();
            }
            _ => {}
        }
        // Nothing to do while the game runs; without `ends` (an old kernel) it looks as before.
        let quiet = ends.is_some() && asked.is_none() && !STOP.load(Ordering::Relaxed);
        waiter.sleep(ends.as_ref(), Duration::from_millis(if quiet { 10_000 } else { 50 }));
    }
}

/// One of RetroArch's commands.
fn tell(child: &mut std::process::Child, what: &str) {
    if let Some(Err(e)) = child.stdin.as_mut().map(|i| i.write_all(format!("{what}\n").as_bytes())) {
        eprintln!("luneo-games: {e}");
    }
    // It reads one command a frame.
    std::thread::sleep(Duration::from_millis(60));
}

fn main() -> ExitCode {
    let mut it = std::env::args().skip(1);
    let command = it.next().unwrap_or_default();
    let done = match command.as_str() {
        "systems" => {
            for s in catalogue::SYSTEMS {
                let core = if retroarch::core(s.core).is_some() { "" } else { " (missing)" };
                println!("{:13} {:15} {}{core}: {}", s.id, s.name, s.core, s.types.join(" "));
            }
            Ok(())
        }
        "retroarch" => retroarch_menu(),
        "steam" => it.next().and_then(|a| a.parse().ok()).ok_or(USAGE.into()).and_then(launch::run),
        "menu" => menu::run(it),
        "probe" => probe::run(it),
        "geometry" => geometry::run(it),
        "lag" => lag::run(it),
        "run" | "show" => args(it).and_then(|a| start(&a, command == "show")),
        c if c.is_empty() || c == "--theme" || c == "--override" || c == "--snapshot" || c == "--clicks" || c == "--find" || c == "--page" => window::run(std::env::args().skip(1)),
        _ => Err(USAGE.into()),
    };
    let Err(e) = done else { return ExitCode::SUCCESS };
    eprintln!("luneo-games: {e}");
    // Started from the menu nobody sees stderr.
    if ["run", "steam", "retroarch", "geometry", "lag"].contains(&command.as_str()) {
        let _ = Command::new("notify-send").args(["-a", "luneo", "Games", &e]).status();
    }
    ExitCode::FAILURE
}
