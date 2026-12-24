//! Which process has which session, for agents that don't say so (Pi, opencode): by folder and time.

use std::collections::HashMap;

pub struct Proc {
    pub pid: i64,
    /// Unix milliseconds.
    pub started: u64,
    pub cwd: String,
    /// The session it had at the last scan.
    pub had: Option<String>,
}

/// A session: its id, Unix milliseconds when it was made and last changed.
pub trait Kept {
    fn id(&self) -> &str;
    fn created(&self) -> u64;
    fn changed(&self) -> u64;
}

/// All of one folder, `kept` newest change first: a session stays with the process that had it; a new one belongs to the
/// process started last before it was made, one without a session first; an older one (resumed) to one without a session.
/// Two processes in one folder can be mixed up for a moment when the older one starts anew (`/new`).
pub fn assign<K: Kept>(procs: &[&Proc], kept: Vec<K>) -> HashMap<i64, K> {
    let mut found: HashMap<i64, K> = HashMap::new();
    for f in kept {
        let free = || procs.iter().filter(|p| !found.contains_key(&p.pid) && f.changed() >= p.started);
        let owner = free()
            .find(|p| p.had.as_deref() == Some(f.id()))
            // Of a process that has its session already: one it left.
            .or_else(|| {
                let left = procs.iter().any(|p| p.had.as_deref() == Some(f.id()));
                free().filter(|p| !left && p.started <= f.created()).max_by_key(|p| (p.had.is_none(), p.started))
            })
            .or_else(|| free().filter(|p| p.had.is_none()).max_by_key(|p| p.started))
            .map(|p| p.pid);
        if let Some(pid) = owner {
            found.insert(pid, f);
        }
    }
    found
}
