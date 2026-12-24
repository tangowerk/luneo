//! Remembered agent grants (B-187 step 2, SPEC 2026-12-18): the grant dialog's "remember" switch
//! keeps a read / testmonitor / app / window grant (never desktop) for the program behind the
//! connection, as the kernel names it, in its working directory. A new connection of that program
//! there gets it without asking. Setup → Features lists them with their last use and revokes them;
//! one unused for 30 days is forgotten. Stored in `$XDG_STATE_HOME/luneo/agent-grants.json`.

use serde::{Deserialize, Serialize};

use super::scope::Scope;
use crate::app::App;

/// Unused this long (seconds), a remembered grant is forgotten.
const FORGET: u64 = 30 * 86400;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// The program's kernel name (shown).
    pub name: String,
    /// Its executable ([`crate::ipc::peer_identity`]).
    pub program: String,
    pub cwd: String,
    /// [`Scope::name`].
    pub scope: String,
    /// Unix seconds.
    pub since: u64,
    pub last: u64,
}

/// Read when luneod starts (a small file); every change is written at once.
pub struct List {
    entries: Vec<Entry>,
    loaded: bool,
}

impl Default for List {
    fn default() -> Self {
        let mut l = List { entries: Vec::new(), loaded: false };
        if !cfg!(test) {
            l.load();
        }
        l
    }
}

fn path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    base.join("luneo/agent-grants.json")
}

/// Whether the dialog offers to remember `scope`.
pub fn rememberable(scope: &Scope) -> bool {
    !matches!(scope, Scope::Desktop)
}

impl List {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.entries = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        self.prune(crate::items::unix_now());
    }

    fn save(&self) {
        let p = path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = p.with_extension("json.tmp");
        if let Ok(b) = serde_json::to_vec_pretty(&self.entries)
            && std::fs::write(&tmp, b).is_ok()
        {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    /// Drops entries unused for [`FORGET`]; true when one went.
    fn prune(&mut self, now: u64) -> bool {
        let n = self.entries.len();
        self.entries.retain(|e| now.saturating_sub(e.last) < FORGET);
        self.entries.len() != n
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The remembered scope for (program, cwd), marking it used.
    fn take(&mut self, program: &str, cwd: &str, now: u64) -> Option<String> {
        self.load();
        if self.prune(now) {
            self.save();
        }
        let e = self.entries.iter_mut().find(|e| e.program == program && e.cwd == cwd)?;
        e.last = now;
        let s = e.scope.clone();
        self.save();
        Some(s)
    }

    /// Remembers `scope` for (program, cwd), replacing what was remembered there.
    fn put(&mut self, name: String, program: String, cwd: String, scope: String, now: u64) {
        self.load();
        self.entries.retain(|e| !(e.program == program && e.cwd == cwd));
        self.entries.push(Entry { name, program, cwd, scope, since: now, last: now });
        self.save();
    }

    /// Forgets what `program` got in `cwd`; returns it.
    pub fn forget(&mut self, program: &str, cwd: &str) -> Option<Entry> {
        self.load();
        let i = self.entries.iter().position(|e| e.program == program && e.cwd == cwd)?;
        let e = self.entries.remove(i);
        self.save();
        Some(e)
    }
}

/// A remembered grant for this connection's program in its directory, still valid (an app or
/// window scope whose window is gone is not used).
pub fn lookup(app: &mut App, client: u64) -> Option<Scope> {
    let (_, program, cwd) = crate::ipc::peer_identity(app, client)?;
    let s = app.cap.agent.remembered.take(&program, &cwd, crate::items::unix_now())?;
    publish(app);
    let scope = Scope::parse(&s).ok()?;
    if let Scope::Window(w) = &scope
        && super::scope::window(app, w).is_none()
    {
        return None;
    }
    Some(scope)
}

/// The dialog's switch was on when the user allowed `scope`.
pub fn remember(app: &mut App, client: u64, scope: &Scope) {
    if !rememberable(scope) {
        return;
    }
    let Some((name, program, cwd)) = crate::ipc::peer_identity(app, client) else { return };
    app.cap.agent.remembered.put(name, program, cwd, scope.name(), crate::items::unix_now());
    publish(app);
}

/// The remembered grants as rows of Setup → Features → Desktop access; Enter twice revokes one.
pub fn publish(app: &mut App) {
    let day = |t: u64| {
        let (t, mut buf) = (t as libc::time_t, [0u8; 32]);
        // SAFETY: localtime_r and strftime with valid pointers and the buffer's size; tm is plain data.
        let n = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&t, &mut tm);
            libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%Y-%m-%d".as_ptr(), &tm)
        };
        String::from_utf8_lossy(&buf[..n]).into_owned()
    };
    let row = |e: &Entry| {
        let scope = Scope::parse(&e.scope).map_or(e.scope.clone(), |s| s.label(app));
        serde_json::json!({
            "label": format!("{} · {}", e.name, short_dir(&e.cwd)), "value": scope,
            "about": format!("doesn't ask again · since {} · last used {}", day(e.since), day(e.last)),
            "action": "access.forget", "params": { "program": e.program, "folder": e.cwd },
            "confirm": {
                "question": format!("Forget the access of {} in {}?", e.name, short_dir(&e.cwd)),
                "effect": "It asks next time. A connection that has the access keeps it until it ends.", "yes": "forget",
            },
        })
    };
    let rows: Vec<serde_json::Value> = app.cap.agent.remembered.entries().iter().map(row).collect();
    crate::optional::said(app, "access", &serde_json::json!({ "event": "publish", "publish": { "rows": rows } }));
}

/// `~/…` for the user's home.
pub fn short_dir(cwd: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && cwd.starts_with(&h) => format!("~{}", &cwd[h.len()..]),
        _ => cwd.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> List {
        List { entries: Vec::new(), loaded: true }
    }

    #[test]
    fn program_key_keeps_through_updates() {
        let k = crate::ipc::program_key("/home/user/.local/share/claude/versions/2.1.353");
        assert_eq!(k, "/home/user/.local/share/claude/versions/*");
        assert_eq!(crate::ipc::program_key("/usr/bin/codex (deleted)"), "/usr/bin/codex");
    }

    #[test]
    fn forgotten_after_30_days_unused() {
        let mut l = list();
        let now = 100 * 86400;
        l.entries.push(Entry { name: "a".into(), program: "/p".into(), cwd: "/w".into(), scope: "read".into(), since: now, last: now });
        l.entries.push(Entry { name: "a".into(), program: "/p".into(), cwd: "/x".into(), scope: "testmonitor".into(), since: now - 31 * 86400, last: now - 31 * 86400 });
        assert!(l.prune(now));
        assert_eq!(l.entries.len(), 1);
        assert_eq!(l.entries[0].cwd, "/w");
        assert!(!rememberable(&Scope::Desktop));
        assert!(rememberable(&Scope::TestMonitor));
    }
}
