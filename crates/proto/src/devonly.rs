//! luneo's development tools (the guest desktop of scripts/wm-guest.sh, script-held test
//! outputs, `luneo mcp --guest`) are for work on luneo itself (B-211, 2026-12-20). A coding
//! agent of another project uses its own test monitor instead (MCP test_monitor, no grant needed):
//! enforced here, not left to a CLAUDE.md rule.
//!
//! The check walks up from a process to the first coding agent (Claude Code, opencode, agy,
//! Codex, Pi, by program name) and looks at that agent's own working directory: a `cd` in a script
//! doesn't change it. No agent above: a person (a terminal) or a service, allowed.

use std::path::Path;

/// Programs of coding agents (as `luneod::agents::Agent::command`).
const AGENTS: [&str; 5] = ["claude", "opencode", "agy", "codex", "pi"];

/// The coding agent above `pid` (`pid` itself included) whose working directory is not a luneo
/// checkout: its program and directory. None: no agent above, or one working on luneo.
pub fn outside_agent(pid: i32) -> Option<(String, String)> {
    let mut p = pid;
    for _ in 0..64 {
        if p <= 1 {
            return None;
        }
        if let Some(a) = agent_program(p, &AGENTS) {
            let cwd = std::fs::read_link(format!("/proc/{p}/cwd")).ok()?;
            return (!is_checkout(&cwd)).then(|| (a.to_string(), cwd.to_string_lossy().into_owned()));
        }
        p = parent(p)?;
    }
    None
}

/// Which of the agents `names` process `pid` is, by its name or its program's.
pub fn agent_program<'a>(pid: i32, names: &[&'a str]) -> Option<&'a str> {
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
    names.iter().copied().find(|n| is_program(n, comm.trim(), &exe))
}

/// A Claude Code session in its own daemon is named after its version (`…/claude/versions/2.1.0`); only the daemon, one for
/// all sessions and in a folder of its own, is called `claude`.
fn is_program(name: &str, comm: &str, exe: &Path) -> bool {
    let versions = || exe.parent().is_some_and(|d| d.ends_with("claude/versions"));
    comm == name || exe.file_name().is_some_and(|f| f == name) || (name == "claude" && versions())
}

/// Whether `dir` is (inside) a luneo source checkout: a folder up from it holds crates/wm and
/// crates/luneod.
pub fn is_checkout(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join("crates/wm/Cargo.toml").is_file() && d.join("crates/luneod/Cargo.toml").is_file())
}

/// The refusal for `agent` working in `dir`.
pub fn refusal(what: &str, agent: &str, dir: &str) -> String {
    format!(
        "{what} is for luneo's own development only, and {agent} works in {dir}. Use your own test monitor instead: \
         luneo's MCP test_monitor (create), then app:exec with its name as monitor; coding agents get it without asking"
    )
}

fn parent(pid: i32) -> Option<i32> {
    let st = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    st.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_in_claudes_daemon_is_claude() {
        let exe = Path::new("/home/user/.local/share/claude/versions/2.1.0");
        assert!(is_program("claude", "2.1.0", exe));
        assert!(!is_program("codex", "2.1.0", exe));
        assert!(is_program("pi", "pi", Path::new("/usr/bin/node")));
        assert!(!is_program("claude", "bash", Path::new("/usr/bin/bash")));
    }

    #[test]
    fn checkout_is_found_from_inside() {
        let d = std::env::temp_dir().join(format!("luneo-devonly-{}", std::process::id()));
        for c in ["wm", "luneod"] {
            std::fs::create_dir_all(d.join("crates").join(c)).unwrap();
            std::fs::write(d.join("crates").join(c).join("Cargo.toml"), "").unwrap();
        }
        std::fs::create_dir_all(d.join("scripts")).unwrap();
        assert!(is_checkout(&d));
        assert!(is_checkout(&d.join("scripts")));
        assert!(!is_checkout(&std::env::temp_dir()));
        let _ = std::fs::remove_dir_all(&d);
    }
}
