//! High load as a `needs` item, from kernel PSI triggers (`/proc/pressure/{cpu,memory}`).
//!
//! A trigger costs no wakeups until the stall threshold is crossed. Unprivileged triggers
//! need windows in 2 s steps (10 s here). PSI files signal with EPOLLPRI, which calloop
//! can't express, so the trigger fds sit in an inner epoll whose fd calloop watches.
//! While pressure lasts a timer checks `avg10` and clears the item once it has dropped.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction, RegistrationToken};

use crate::app::App;
use crate::items::{self, Urgency};

const WINDOW_US: u64 = 10_000_000;
const RECOVER_CHECK: Duration = Duration::from_secs(5);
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

struct Trigger {
    res: Res,
    _file: File,
    pct: u8,
    active: bool,
}

pub struct Psi {
    triggers: Vec<Trigger>,
    source: Option<RegistrationToken>,
    recover: Option<RegistrationToken>,
}

struct Epoll(OwnedFd);
impl AsFd for Epoll {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// `some avg10` of a pressure file in percent.
fn avg10(res: Res) -> Option<f32> {
    let s = std::fs::read_to_string(res.path()).ok()?;
    let line = s.lines().find(|l| l.starts_with("some "))?;
    line.split_whitespace().find_map(|f| f.strip_prefix("avg10=")).and_then(|v| v.parse().ok())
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
                triggers.push(Trigger { res, _file: file, pct, active: false });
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
        for e in evs.iter().take(n.max(0) as usize) {
            let idx = e.u64 as usize;
            if e.events & libc::EPOLLERR as u32 != 0 {
                continue;
            }
            fired(app, idx);
        }
        Ok(PostAction::Continue)
    });
    match token {
        Ok(t) => app.core.psi = Some(Psi { triggers, source: Some(t), recover: None }),
        Err(e) => eprintln!("luneod: PSI source: {e}"),
    }
}

pub fn stop(app: &mut App) {
    if let Some(mut p) = app.core.psi.take() {
        if let Some(t) = p.source.take() {
            app.handle().remove(t);
        }
        if let Some(t) = p.recover.take() {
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

fn body(res: Res) -> String {
    let what = match res {
        Res::Cpu => "tasks waiting for CPU",
        Res::Memory => "tasks stalled on memory",
    };
    match avg10(res) {
        Some(v) => format!("{what} {v:.0} % of the last 10 s"),
        None => what.to_string(),
    }
}

fn fired(app: &mut App, idx: usize) {
    let Some(p) = &mut app.core.psi else { return };
    let Some(t) = p.triggers.get_mut(idx) else { return };
    let res = t.res;
    let was = t.active;
    t.active = true;
    let mut item = items::needs(res.id(), SOURCE, title(res), body(res), Urgency::Normal);
    item.dismissable = true;
    item.action = Some("Monitor".into());
    item.target = Some(items::Target::Command("xdg-terminal-exec btop".into()));
    if !was {
        crate::status::add_item(app, item);
    }
    ensure_recover(app);
}

fn ensure_recover(app: &mut App) {
    if app.core.psi.as_ref().is_none_or(|p| p.recover.is_some()) {
        return;
    }
    let token = app
        .handle()
        .insert_source(Timer::from_duration(RECOVER_CHECK), |_, _, app: &mut App| {
            let Some(p) = &mut app.core.psi else { return TimeoutAction::Drop };
            let mut cleared = Vec::new();
            let mut updates = Vec::new();
            for t in p.triggers.iter_mut().filter(|t| t.active) {
                // Below half the threshold over the last 10 s: recovered.
                match avg10(t.res) {
                    Some(v) if v < t.pct as f32 / 2.0 => {
                        t.active = false;
                        cleared.push(t.res);
                    }
                    _ => updates.push(t.res),
                }
            }
            let any = p.triggers.iter().any(|t| t.active);
            if !any {
                p.recover = None;
            }
            for res in cleared {
                if app.core.items.remove(res.id()).is_some() {
                    crate::status::items_changed(app);
                }
            }
            for res in updates {
                // Refresh the text of a still-present item without a new toast.
                if let Some(old) = app.core.items.get(res.id()).cloned() {
                    let b = body(res);
                    if b != old.body {
                        let mut it = old;
                        it.body = b;
                        app.core.items.add(it);
                        crate::status::items_changed(app);
                    }
                }
            }
            if any { TimeoutAction::ToDuration(RECOVER_CHECK) } else { TimeoutAction::Drop }
        })
        .ok();
    if let Some(p) = &mut app.core.psi {
        p.recover = token;
    }
}
