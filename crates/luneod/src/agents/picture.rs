//! The picture of an agent's test monitor for the Agents window, which may not look at monitors itself: one still at a time,
//! when the window asks (about every second). A click there opens the live mirror.

use std::os::unix::fs::OpenOptionsExt;

use serde_json::{Value as Json, json};

use crate::app::App;
use crate::capture::wl::{Shot, Source, grab};

/// Writes the picture of test monitor `mon`, fitted into `w` × `h`, as RGBA pixels into a file of the runtime folder, and
/// tells its path and size. Whoever asked deletes it.
pub fn take(app: &mut App, mon: &str, w: u32, h: u32, done: impl FnOnce(&mut App, Result<Json, String>) + 'static) {
    if crate::lock::is_locked(app) {
        return done(app, Err("the screen is locked".into()));
    }
    // Never one of the person's monitors.
    if !app.cap.testmon.mons.iter().any(|m| m.name == mon) {
        return done(app, Err(format!("no test monitor {mon:?}")));
    }
    let file = format!("luneo-agents-{}-{mon}.rgba", std::process::id());
    let save = move |app: &mut App, r: Result<Shot, String>| {
        let made = r.and_then(|s| {
            let k = (w.clamp(16, 4096) as f64 / s.w.max(1) as f64).min(h.clamp(16, 4096) as f64 / s.h.max(1) as f64).min(1.0);
            let small = crate::capture::agent::resample(&s, ((s.w as f64 * k).round() as u32).max(1), ((s.h as f64 * k).round() as u32).max(1));
            let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
            let path = std::path::Path::new(&dir).join(&file);
            let part = path.with_extension("part");
            let e = |e: std::io::Error| format!("{}: {e}", part.display());
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&part).map_err(e)?;
            std::io::Write::write_all(&mut f, &small.px).map_err(e)?;
            std::fs::rename(&part, &path).map_err(e)?;
            Ok(json!({ "path": path, "w": small.w, "h": small.h }))
        });
        done(app, made);
    };
    grab(app, Source::Output(mon.to_string()), false, Box::new(save));
}
