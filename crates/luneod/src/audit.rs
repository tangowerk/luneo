//! Frame audit (LUNEO_AUDIT=1, B-195): how often each surface paints a frame equal to the one
//! before (same instances, clips, size: the same pixels, wasted work and a needless commit).
//! Logged every 10 s while surfaces paint.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::app::Role;

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUNEO_AUDIT").is_some_and(|v| v != "0"))
}

#[derive(Default)]
struct Audit {
    /// Per role: (frames equal to the one before, frames).
    paints: BTreeMap<String, (u32, u32)>,
    /// Who asked for the coming paint (`panel::refresh` callers), and the same frames per asker.
    cause: Option<&'static std::panic::Location<'static>>,
    same_by: BTreeMap<String, u32>,
    since: Option<Instant>,
}

thread_local! {
    static A: RefCell<Audit> = RefCell::new(Audit::default());
}

/// The next paint was asked for at `at` (the first asker counts: a refresh_soon timer runs refresh).
pub fn cause(at: &'static std::panic::Location<'static>) {
    if on() {
        A.with_borrow_mut(|a| {
            a.cause.get_or_insert(at);
        });
    }
}

/// `role` painted a frame; `same`: equal to its last one.
pub fn paint(role: &Role, same: bool) {
    let line = A.with_borrow_mut(|a| {
        let name = format!("{role:?}");
        let p = a.paints.entry(name.split(['(', ' ', '{']).next().unwrap_or_default().to_string()).or_default();
        p.0 += u32::from(same);
        p.1 += 1;
        if let Some(at) = a.cause.take().filter(|_| same) {
            *a.same_by.entry(format!("{}:{}", at.file().trim_start_matches("crates/luneod/src/"), at.line())).or_default() += 1;
        }
        let since = *a.since.get_or_insert_with(Instant::now);
        if since.elapsed() < Duration::from_secs(10) {
            return None;
        }
        a.since = None;
        let parts: Vec<String> = std::mem::take(&mut a.paints).into_iter().map(|(k, (s, n))| format!("{k} {s}/{n}")).collect();
        let mut by: Vec<(String, u32)> = std::mem::take(&mut a.same_by).into_iter().collect();
        by.sort_by(|x, y| y.1.cmp(&x.1));
        let by: Vec<String> = by.iter().map(|(k, n)| format!("{k} {n}")).collect();
        Some(format!("{}; same frames asked by: {}", parts.join(", "), by.join(", ")))
    });
    if let Some(line) = line {
        eprintln!("luneod: audit paints (same as before/all): {line}");
    }
}
