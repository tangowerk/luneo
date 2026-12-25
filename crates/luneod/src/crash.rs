//! Crash notifications (B-051, replaces Omarchy's crash watch): systemd-coredump stores a core
//! per crash as `/var/lib/systemd/coredump/core.<comm>.<uid>.<boot id>.<pid>.<usec>.<ext>`. luneod
//! watches that directory (inotify, no idle cost), takes the user's own crashes from the file
//! names, waits [`BATCH`] for a burst to end and shows one toast in plain words ("<program> closed
//! unexpectedly"; "Details" folds out the process and the coredumpctl command, then opens the
//! full report). Rust test threads (`tests::x`) and cargo build artefacts
//! (`name-<hash>`) are left out, and a program toasts at most once per [`QUIET`].

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction};
use inotify::{Inotify, WatchMask};
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::items::{Item, Kind, Target, Urgency};

const DIR: &str = "/var/lib/systemd/coredump";
const BATCH: Duration = Duration::from_secs(2);
const QUIET: Duration = Duration::from_secs(600);

#[derive(Default)]
pub struct State {
    pub watching: bool,
    /// Crashes waiting for the batch to end: (program, pid).
    pending: Vec<(String, u32)>,
    timer: bool,
    /// Last toast per program.
    last: HashMap<String, Instant>,
    /// Crashes seen / toasted since start (for introspect).
    seen: u32,
    shown: u32,
}

/// (program, uid, pid) from a core file name.
fn parse(name: &str) -> Option<(String, u32, u32)> {
    let rest = name.strip_prefix("core.")?;
    // The program name may contain dots: take the fixed fields from the right.
    let parts: Vec<&str> = rest.split('.').collect();
    // comm . uid . bootid . pid . usec [. ext]
    let n = parts.len();
    let ext = usize::from(parts.last().is_some_and(|p| p.parse::<u64>().is_err()));
    if n < 5 + ext {
        return None;
    }
    let usec_i = n - 1 - ext;
    let pid: u32 = parts[usec_i - 1].parse().ok()?;
    let uid: u32 = parts[usec_i - 3].parse().ok()?;
    let comm = parts[..usec_i - 3].join(".");
    (!comm.is_empty()).then_some((comm, uid, pid))
}

/// Crashes nobody needs a toast for: test threads and cargo build artefacts.
fn ignored(comm: &str) -> bool {
    if comm.contains("::") || comm.starts_with("test") {
        return true;
    }
    // cargo names test and build-script binaries `name-<16 hex>`; comm keeps 15 characters,
    // so a dash followed by hex digits up to the end is the sign.
    if let Some((head, tail)) = comm.rsplit_once('-') {
        return !head.is_empty() && !tail.is_empty() && tail.chars().all(|c| c.is_ascii_hexdigit()) && comm.len() >= 14;
    }
    false
}

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }
}

pub fn start(app: &mut App) {
    // A guest watches only when asked to (LUNEO_GUEST_CRASH=1, for testing the toast).
    if (crate::guest() && std::env::var_os("LUNEO_GUEST_CRASH").is_none()) || !Path::new(DIR).is_dir() {
        return;
    }
    let ino = match Inotify::init().and_then(|i| i.watches().add(DIR, WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::CREATE).map(|_| i)) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("luneod: crash watch: {e}");
            return;
        }
    };
    let me = uid();
    let mut buf = vec![0u8; 4096];
    let r = app.handle().insert_source(Generic::new(ino, Interest::READ, Mode::Level), move |_, ino, app: &mut App| {
        // SAFETY: reading events does not move or close the fd calloop watches.
        let ino = unsafe { ino.get_mut() };
        let mut new = Vec::new();
        while let Ok(events) = ino.read_events(&mut buf) {
            let mut any = false;
            for e in events {
                any = true;
                if let Some((comm, u, pid)) = e.name.and_then(|n| n.to_str()).and_then(parse)
                    && u == me
                {
                    new.push((comm, pid));
                }
            }
            if !any {
                break;
            }
        }
        if !new.is_empty() {
            crashed(app, new);
        }
        Ok(PostAction::Continue)
    });
    app.core.crash.watching = r.is_ok();
}

fn crashed(app: &mut App, new: Vec<(String, u32)>) {
    let st = &mut app.core.crash;
    st.seen += new.len() as u32;
    st.pending.extend(new.into_iter().filter(|(c, _)| !ignored(c)));
    if st.pending.is_empty() || st.timer {
        return;
    }
    st.timer = true;
    let _ = app.handle().insert_source(Timer::from_duration(BATCH), |_, _, app: &mut App| {
        app.core.crash.timer = false;
        flush(app);
        TimeoutAction::Drop
    });
}

fn flush(app: &mut App) {
    let now = Instant::now();
    let st = &mut app.core.crash;
    let pending = std::mem::take(&mut st.pending);
    // One per program, and not again within QUIET.
    let mut progs: Vec<(String, u32)> = Vec::new();
    for (c, pid) in pending {
        if progs.iter().any(|(p, _)| *p == c) || st.last.get(&c).is_some_and(|t| now.duration_since(*t) < QUIET) {
            continue;
        }
        progs.push((c, pid));
    }
    if progs.is_empty() || !app.core.config.crash.toasts {
        return;
    }
    for (c, _) in &progs {
        st.last.insert(c.clone(), now);
    }
    st.shown += 1;
    // Plain words first (2026-12-11); the technical part folds out with "Details".
    let name = |c: &str| app.ui.search.apps.for_class(c).map(|a| a.name.clone()).unwrap_or_else(|| c.to_string());
    let (title, body, details, then) = match progs.as_slice() {
        [(c, pid)] => (
            format!("{} closed unexpectedly", name(c)),
            "It crashed; whatever was unsaved in it is lost. Starting it again usually works.".to_string(),
            format!("{c} (process {pid}) left a core dump · coredumpctl info {pid}"),
            Target::Command(format!("coredumpctl info {pid}")),
        ),
        many => (
            format!("{} programs closed unexpectedly", many.len()),
            many.iter().map(|(c, _)| name(c)).collect::<Vec<_>>().join(", "),
            format!(
                "Core dumps of {} · coredumpctl list --since=-10min",
                many.iter().map(|(c, pid)| format!("{c} ({pid})")).collect::<Vec<_>>().join(", ")
            ),
            Target::Command("coredumpctl list --since=-10min".into()),
        ),
    };
    let target = Some(Target::Expand { details, label: "Full report".into(), then: Box::new(then) });
    let item = Item {
        id: format!("crash:{}", progs[0].1),
        kind: Kind::Notice,
        source: "crash".into(),
        title,
        body,
        urgency: Urgency::Normal,
        target,
        action: Some("Details".into()),
        dismissable: true,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: None,
    };
    crate::status::add_item(app, item);
}

pub fn state(app: &App) -> Json {
    let st = &app.core.crash;
    json!({ "watching": st.watching, "seen": st.seen, "toasts": st.shown, "pending": st.pending.len() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(
            parse("core.kitty.1000.475a6058255c4fb4b4acf885be63b22f.64179.1796468710000000.zst"),
            Some(("kitty".into(), 1000, 64179))
        );
        assert_eq!(parse("core.python3.12.1000.abc.5.17"), Some(("python3.12".into(), 1000, 5)));
        assert_eq!(parse("core.x.zst"), None);
        assert_eq!(parse("other"), None);
    }

    #[test]
    fn filters() {
        assert!(ignored("tests::forbidde"));
        assert!(ignored("flash_sandbox-b"));
        assert!(ignored("luneod-49c786b0"));
        assert!(!ignored("kitty"));
        assert!(!ignored("google-chrome"));
        assert!(!ignored("Hyprland"));
        assert!(!ignored("xdg-desktop-por"));
    }
}
