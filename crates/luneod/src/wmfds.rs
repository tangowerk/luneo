//! Watches how many files luneo-wm holds open: a leak (2026-12-21: toplevel icons, ~8 fds/s with
//! a Chrome app changing its favicon) shows up as a notification long before luneo-wm's limit
//! (4096, crates/wm main.rs), where clients start dying.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};

use crate::app::App;

/// How often to count, and from where on to warn (again at each further step).
const EVERY: Duration = Duration::from_secs(60);
const WARN: usize = 1024;

pub fn start(app: &mut App) {
    // Guest tests: LUNEO_GUEST_FDS_WARN=<n> warns from n on, counting every 2 s.
    let test = crate::guest().then(|| std::env::var("LUNEO_GUEST_FDS_WARN").ok()?.parse::<usize>().ok()).flatten();
    let (warn_at, every) = test.map_or((WARN, EVERY), |n| (n.max(1), Duration::from_secs(2)));
    let mut warned = 0usize;
    let r = app.handle().insert_source(Timer::from_duration(every), move |_, _, app: &mut App| {
        if let Some(pid) = app.compositor_pid()
            && let Ok(d) = std::fs::read_dir(format!("/proc/{pid}/fd"))
        {
            let n = d.count();
            let step = n / warn_at;
            if step > warned {
                eprintln!("luneod: luneo-wm holds {n} open files (a leak? at 4096 clients lose their connection)");
                warn(app, n, pid);
            }
            warned = step;
        }
        TimeoutAction::ToDuration(every)
    });
    if let Err(e) = r {
        eprintln!("luneod: wm fd watch: {e}");
    }
}

fn warn(app: &mut App, n: usize, pid: i32) {
    let req = crate::notify::Request {
        app: "luneo".into(),
        summary: format!("luneo-wm holds {n} open files"),
        body: crate::notify::markup::escape(&format!(
            "Probably a leak (usual: about 150). At 4096 apps start losing their connection; logging out \
             and in resets it. What is open: ls -l /proc/{pid}/fd"
        )),
        icon: "dialog-warning".into(),
        tag: Some("luneo-wm-fds".into()),
        ..Default::default()
    };
    crate::notify::notify(app, req);
}
