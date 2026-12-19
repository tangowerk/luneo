//! High load as a `needs` item, from kernel PSI triggers (`/proc/pressure/{cpu,memory}`).
//!
//! A trigger costs no wakeups until the stall threshold is crossed. Unprivileged triggers
//! need windows in 2 s steps (10 s here). PSI files signal with EPOLLPRI, which calloop
//! can't express, so the trigger fds sit in an inner epoll whose fd calloop watches; the
//! outer readiness check consumes the event, so a wakeup without events counts for every trigger.
//! A fresh trigger fires once or twice in its first ~15 s even on an idle system (measured
//! 2026-12-19: ~10 ms stall in 10 s), so a firing only starts a check: the item appears when
//! the stall time itself (`total`) over the next 10 s reaches the threshold. While it shows, a
//! timer measures every 5 s and clears it once the share has dropped below half.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction, RegistrationToken};

use crate::app::App;
use crate::items::{self, Urgency};

const WINDOW_US: u64 = 10_000_000;
const CHECK: Duration = Duration::from_secs(5);
/// How long a firing is measured before the item appears (the trigger's window).
const CONFIRM: Duration = Duration::from_micros(WINDOW_US);
const SOURCE: &str = "load";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Res {
    Cpu,
    Memory,
}

impl Res {
    fn path(self) -> &'static str {
        match self {
            Res::Cpu => "/proc/pressure/cpu",
            Res::Memory => "/proc/pressure/memory",
        }
    }
    fn id(self) -> &'static str {
        match self {
            Res::Cpu => "load.cpu",
            Res::Memory => "load.memory",
        }
    }
}

/// Where a trigger stands; the instant and stall total are the start of the current measurement.
#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Idle,
    /// Fired: measuring whether the pressure is real.
    Pending(Instant, u64),
    /// The item shows.
    Active(Instant, u64),
}

struct Trigger {
    res: Res,
    _file: File,
    pct: u8,
    state: State,
}

pub struct Psi {
    triggers: Vec<Trigger>,
    source: Option<RegistrationToken>,
    check: Option<RegistrationToken>,
}

struct Epoll(OwnedFd);
impl AsFd for Epoll {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// `some total` of a pressure file: stall time in µs since boot.
fn total(res: Res) -> Option<u64> {
    parse_total(&std::fs::read_to_string(res.path()).ok()?)
}

fn parse_total(s: &str) -> Option<u64> {
    let line = s.lines().find(|l| l.starts_with("some "))?;
    line.split_whitespace().find_map(|f| f.strip_prefix("total=")).and_then(|v| v.parse().ok())
}

/// Share of `elapsed` (percent) that the stall total grew by since `from`.
fn share(from: u64, to: u64, elapsed: Duration) -> f32 {
    let us = elapsed.as_micros().max(1) as f32;
    (to.saturating_sub(from) as f32 / us * 100.0).min(100.0)
}

fn open_trigger(res: Res, pct: u8) -> Result<File, String> {
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(res.path())
        .map_err(|e| format!("{}: {e}", res.path()))?;
    let stall = WINDOW_US * pct.clamp(1, 100) as u64 / 100;
    f.write_all(format!("some {stall} {WINDOW_US}\0").as_bytes())
        .map_err(|e| format!("{} trigger: {e}", res.path()))?;
    Ok(f)
}

/// (Re)starts the triggers from the config; 0 % turns a resource off.
pub fn start(app: &mut App) {
    stop(app);
    let cfg = &app.core.config.panel;
    let wanted = [(Res::Cpu, cfg.psi_cpu_pct), (Res::Memory, cfg.psi_memory_pct)];
    // SAFETY: plain syscall; the fd is owned right away.
    let ep = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    if ep < 0 {
        eprintln!("luneod: epoll for PSI: {}", std::io::Error::last_os_error());
        return;
    }
    // SAFETY: `ep` is a fresh fd nobody else owns.
    let ep = unsafe { OwnedFd::from_raw_fd(ep) };
    let mut triggers = Vec::new();
    for (res, pct) in wanted.into_iter().filter(|(_, p)| *p > 0) {
        match open_trigger(res, pct) {
            Ok(file) => {
                let mut ev = libc::epoll_event { events: libc::EPOLLPRI as u32, u64: triggers.len() as u64 };
                // SAFETY: valid fds and event struct.
                if unsafe { libc::epoll_ctl(ep.as_raw_fd(), libc::EPOLL_CTL_ADD, file.as_raw_fd(), &mut ev) } < 0 {
                    eprintln!("luneod: epoll_ctl PSI: {}", std::io::Error::last_os_error());
                    continue;
                }
                triggers.push(Trigger { res, _file: file, pct, state: State::Idle });
            }
            Err(e) => eprintln!("luneod: {e}; high-load notice off"),
        }
    }
    if triggers.is_empty() {
        return;
    }
    let token = app.handle().insert_source(Generic::new(Epoll(ep), Interest::READ, Mode::Level), |_, ep, app: &mut App| {
        let mut evs = [libc::epoll_event { events: 0, u64: 0 }; 4];
        // SAFETY: valid epoll fd, buffer of 4 events, no wait.
        let n = unsafe { libc::epoll_wait(ep.0.as_raw_fd(), evs.as_mut_ptr(), evs.len() as i32, 0) };
        let mut which: Vec<usize> =
            evs.iter().take(n.max(0) as usize).filter(|e| e.events & libc::EPOLLERR as u32 == 0).map(|e| e.u64 as usize).collect();
        // The outer epoll's readiness check already consumed the trigger's event (psi_trigger_poll
        // clears it), so the inner wait often returns nothing: then any trigger may have fired.
        if n == 0 {
            which = (0..app.core.psi.as_ref().map_or(0, |p| p.triggers.len())).collect();
        }
        for idx in which {
            fired(app, idx);
        }
        Ok(PostAction::Continue)
    });
    match token {
        Ok(t) => app.core.psi = Some(Psi { triggers, source: Some(t), check: None }),
        Err(e) => eprintln!("luneod: PSI source: {e}"),
    }
}

pub fn stop(app: &mut App) {
    if let Some(mut p) = app.core.psi.take() {
        if let Some(t) = p.source.take() {
            app.handle().remove(t);
        }
        if let Some(t) = p.check.take() {
            app.handle().remove(t);
        }
    }
    if app.core.items.remove_source(SOURCE) > 0 {
        crate::status::items_changed(app);
    }
}

fn title(res: Res) -> &'static str {
    match res {
        Res::Cpu => "High CPU load",
        Res::Memory => "Memory pressure",
    }
}

fn body(res: Res, pct: f32) -> String {
    let what = match res {
        Res::Cpu => "tasks waiting for CPU",
        Res::Memory => "tasks stalled on memory",
    };
    format!("{what} {pct:.0} % of the last 10 s")
}

fn fired(app: &mut App, idx: usize) {
    let Some(p) = &mut app.core.psi else { return };
    let Some(t) = p.triggers.get_mut(idx) else { return };
    if t.state != State::Idle {
        return;
    }
    let Some(now) = total(t.res) else { return };
    t.state = State::Pending(Instant::now(), now);
    ensure_check(app);
}

fn item(res: Res, pct: f32) -> items::Item {
    let mut item = items::needs(res.id(), SOURCE, title(res), body(res, pct), Urgency::Normal);
    item.dismissable = true;
    item.action = Some("Monitor".into());
    item.target = Some(items::Target::Command("xdg-terminal-exec btop".into()));
    item
}

/// What a check does with one trigger.
enum Step {
    Keep,
    Show(Res, f32),
    Update(Res, f32),
    Clear(Res),
}

/// Next state of a trigger at a check: pending ones are judged after CONFIRM, active ones on
/// every check (below half the threshold: recovered).
fn step(state: State, pct: u8, res: Res, at: Instant, now: u64) -> (State, Step) {
    match state {
        State::Idle => (State::Idle, Step::Keep),
        State::Pending(t0, v0) if at.duration_since(t0) >= CONFIRM => {
            let got = share(v0, now, at.duration_since(t0));
            if got >= pct as f32 { (State::Active(at, now), Step::Show(res, got)) } else { (State::Idle, Step::Keep) }
        }
        State::Pending(..) => (state, Step::Keep),
        State::Active(t0, v0) => {
            let got = share(v0, now, at.duration_since(t0));
            if got < pct as f32 / 2.0 { (State::Idle, Step::Clear(res)) } else { (State::Active(at, now), Step::Update(res, got)) }
        }
    }
}

fn ensure_check(app: &mut App) {
    if app.core.psi.as_ref().is_none_or(|p| p.check.is_some()) {
        return;
    }
    let token = app
        .handle()
        .insert_source(Timer::from_duration(CHECK), |_, _, app: &mut App| {
            let Some(p) = &mut app.core.psi else { return TimeoutAction::Drop };
            let at = Instant::now();
            let mut steps = Vec::new();
            for t in &mut p.triggers {
                let Some(now) = total(t.res) else { continue };
                let (next, s) = step(t.state, t.pct, t.res, at, now);
                t.state = next;
                steps.push(s);
            }
            let any = p.triggers.iter().any(|t| t.state != State::Idle);
            if !any {
                p.check = None;
            }
            for s in steps {
                match s {
                    Step::Keep => {}
                    Step::Show(res, pct) => {
                        crate::status::add_item(app, item(res, pct));
                    }
                    Step::Clear(res) => {
                        if app.core.items.remove(res.id()).is_some() {
                            crate::status::items_changed(app);
                        }
                    }
                    // Refresh the text of a still-present item without a new toast.
                    Step::Update(res, pct) => {
                        if let Some(mut it) = app.core.items.get(res.id()).cloned() {
                            let b = body(res, pct);
                            if b != it.body {
                                it.body = b;
                                app.core.items.add(it);
                                crate::status::items_changed(app);
                            }
                        }
                    }
                }
            }
            if any { TimeoutAction::ToDuration(CHECK) } else { TimeoutAction::Drop }
        })
        .ok();
    if let Some(p) = &mut app.core.psi {
        p.check = token;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_from_pressure_file() {
        let s = "some avg10=0.00 avg60=0.12 avg300=0.20 total=3909552065\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(parse_total(s), Some(3_909_552_065));
    }

    #[test]
    fn a_firing_on_an_idle_system_shows_nothing() {
        let t0 = Instant::now();
        let s = State::Pending(t0, 1_000);
        // 5 s later: still measuring.
        let (s, _) = step(s, 50, Res::Cpu, t0 + CHECK, 1_005);
        assert_eq!(s, State::Pending(t0, 1_000));
        // 10 s later: 10 ms of stall is 0.1 %, nothing shows.
        let (s, st) = step(s, 50, Res::Cpu, t0 + CONFIRM, 11_000);
        assert_eq!(s, State::Idle);
        assert!(matches!(st, Step::Keep));
    }

    #[test]
    fn real_pressure_shows_and_clears() {
        let t0 = Instant::now();
        let (s, st) = step(State::Pending(t0, 0), 50, Res::Cpu, t0 + CONFIRM, 7_000_000);
        assert!(matches!(st, Step::Show(Res::Cpu, p) if (p - 70.0).abs() < 0.1));
        let t1 = t0 + CONFIRM;
        // Still 40 % over the next 5 s: stays (above half the threshold).
        let (s, st) = step(s, 50, Res::Cpu, t1 + CHECK, 9_000_000);
        assert!(matches!(st, Step::Update(Res::Cpu, p) if (p - 40.0).abs() < 0.1));
        // 10 % over the next 5 s: recovered.
        let (s, st) = step(s, 50, Res::Cpu, t1 + CHECK * 2, 9_500_000);
        assert_eq!(s, State::Idle);
        assert!(matches!(st, Step::Clear(Res::Cpu)));
    }
}
