//! luneo-games: games of old systems on the TV set, each in the mode of its console.
//!
//! `luneo-games`               the window
//! `luneo-games run FILE [--resume] [--system ID] [--norm pal|ntsc] [--screen NAME | --monitor]`
//! `luneo-games show FILE …`   says what `run` would do
//! `luneo-games geometry`      puts the desktop's picture on the TV set right
//! `luneo-games lag`           measures with a camera how much later than a monitor the TV set is
//! `luneo-games retroarch`     RetroArch's own menu, for its settings
//! `luneo-games systems`       lists the systems

mod catalogue;
mod covers;
mod engine;
mod game;
mod geometry;
mod joypad;
mod lag;
mod library;
mod pad;
mod retroarch;
mod screen;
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

const USAGE: &str = "usage: luneo-games [--theme T] [--override K=V]…\n       luneo-games run|show FILE [--resume] [--system ID] [--norm pal|ntsc] [--screen NAME | --monitor]\n       luneo-games geometry [--screen NAME]\n       luneo-games lag [--screen NAME] [--monitor OUTPUT] [--camera FILE]\n       luneo-games retroarch\n       luneo-games systems";

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

static MENU: AtomicBool = AtomicBool::new(false);

extern "C" fn menu(_: libc::c_int) {
    MENU.store(true, Ordering::Relaxed);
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

/// One RetroArch at a time; signals end it in order.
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
    screen::to_output("retroarch", output);
    play(None, &config, None)
}

fn start(a: &Args, dry: bool) -> Result<(), String> {
    let file = a.file.as_deref().ok_or(USAGE)?;
    let known = file.canonicalize().ok().and_then(|p| library::played().remove(&p)).unwrap_or_default();
    let monitor = a.monitor || (known.monitor && a.screen.is_none());
    let game = Game::open(file, a.system.as_deref(), a.norm.or(known.norm))?;
    let way = game.system.way(game.norm).ok_or("no such norm")?;
    let core = retroarch::core(game.system.core);
    if dry {
        println!("{}: {} {:?}, {}, picture {:?}", game.name, game.system.name, game.norm, way.mode, way.picture);
        println!("core: {}", core.as_deref().map_or("missing".into(), |p| p.display().to_string()));
        return Ok(());
    }
    let core = core.ok_or_else(|| format!("The core for {} is missing. The game's page can download it.", game.system.name))?;
    let missing = engine::files(game.system, &library::Conf::load().unwrap_or_default().collections());
    if !missing.is_empty() {
        return Err(format!("{} needs {}: put the file into {}.", game.system.name, missing.join(" and "), retroarch::home().join("system").display()));
    }
    let state = state_dir();
    std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
    let _lock = alone(&state)?;
    // SAFETY: as above.
    unsafe { libc::signal(libc::SIGUSR1, menu as *const () as libc::sighandler_t) };
    let cut = way.cut(known.cut, monitor);
    let config = |rate| retroarch::prepare(&state, &game, way, cut, a.resume, rate);
    if monitor {
        let (output, rate) = screen::outputs().into_iter().find(|o| !o.0.starts_with("NET-")).ok_or("No monitor found.")?;
        let config = config(Some(rate))?;
        let _running = library::Running::begin(&game, true)?;
        screen::to_output("retroarch", output);
        return play(Some((&core, &game.path)), &config, None);
    }
    let config = config(None)?;
    let screen = screen::Screen::switch(luneo_wmconf::default_path(), &state, a.screen.as_deref(), way.mode)?;
    let _running = library::Running::begin(&game, false)?;
    play(Some((&core, &game.path)), &config, Some(&screen.name))
}

/// Runs RetroArch until it ends or we are asked to stop.
fn play(game: Option<(&Path, &Path)>, config: &Path, screen: Option<&str>) -> Result<(), String> {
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
    let mut child = cmd.spawn().map_err(|e| format!("retroarch: {e}"))?;
    let mut asked: Option<Instant> = None;
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return if status.success() || asked.is_some() { Ok(()) } else { Err(format!("RetroArch ended with {status}.")) };
        }
        if MENU.swap(false, Ordering::Relaxed)
            && let Some(Err(e)) = child.stdin.as_mut().map(|i| i.write_all(b"MENU_TOGGLE\n"))
        {
            eprintln!("luneo-games: {e}");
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
        std::thread::sleep(Duration::from_millis(50));
    }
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
        "geometry" => geometry::run(it),
        "lag" => lag::run(it),
        "run" | "show" => args(it).and_then(|a| start(&a, command == "show")),
        c if c.is_empty() || c == "--theme" || c == "--override" || c == "--snapshot" || c == "--clicks" || c == "--find" || c == "--page" => window::run(std::env::args().skip(1)),
        _ => Err(USAGE.into()),
    };
    let Err(e) = done else { return ExitCode::SUCCESS };
    eprintln!("luneo-games: {e}");
    // Started from the menu nobody sees stderr.
    if ["run", "retroarch", "geometry", "lag"].contains(&command.as_str()) {
        let _ = Command::new("notify-send").args(["-a", "luneo", "Games", &e]).status();
    }
    ExitCode::FAILURE
}
