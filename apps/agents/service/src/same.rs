//! One form for all agents: the readers say what each agent writes, here it becomes the same words. The branch comes from
//! the folder, tools have one name each, models are named as people say them.

use std::path::{Path, PathBuf};

use crate::{Phase, Session};

/// `s` as luneod gets it.
pub fn form(s: &Session) -> Session {
    let mut s = s.clone();
    let d = &mut s.detail;
    d.model = model(&d.model);
    // Some keep the last call when its turn is over.
    if !matches!(s.phase, Phase::Working | Phase::NeedsYou) {
        d.activity = None;
    }
    if let Some((tool, target)) = &mut d.activity {
        *tool = self::tool(tool);
        *target = homes(target).replace('\n', " ");
    }
    d.branch = branch(&expand(&s.dir)).unwrap_or_default();
    s
}

/// The name of a model id: "claude-opus-5-6" is "Opus 5.6"; others without their provider.
fn model(id: &str) -> String {
    let id = id.rsplit('/').next().unwrap_or(id);
    let id = id.split('[').next().unwrap_or(id).trim();
    let Some(rest) = id.strip_prefix("claude-") else { return id.to_string() };
    let number = |p: &&str| p.bytes().all(|b| b.is_ascii_digit());
    let words: Vec<String> = rest.split('-').filter(|p| !number(p)).map(capital).collect();
    // Not the date at the end.
    let version: Vec<&str> = rest.split('-').filter(number).filter(|p| p.len() < 6).collect();
    [words.join(" "), version.join(".")].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
}

fn capital(w: &str) -> String {
    let mut c = w.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// What agents call the same thing differently.
fn tool(name: &str) -> String {
    let same = match name.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "run_command" | "exec_command" | "local_shell" | "local_shell_call" => "Shell",
        "read" | "read_file" | "view_file" => "Read",
        "write" | "write_file" | "write_to_file" => "Write",
        "edit" | "multiedit" | "apply_patch" | "patch" | "replace_file_content" | "multi_replace_file_content" => "Edit",
        "grep" | "glob" | "find" | "grep_search" | "find_by_name" => "Search",
        "ls" | "list" | "list_dir" => "List",
        "webfetch" | "fetch" | "read_url_content" => "Web page",
        "websearch" | "search_web" | "web_search" => "Web search",
        "task" | "agent" | "subagent" => "Subagent",
        "question" | "ask" | "ask_user" | "ask_user_question" | "askuserquestion" | "questionnaire" | "menu" => "Question",
        _ => return name.to_string(),
    };
    same.to_string()
}

fn homes(s: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if h.len() > 1 => s.replace(&format!("{h}/"), "~/"),
        _ => s.to_string(),
    }
}

fn expand(dir: &str) -> PathBuf {
    match (dir.strip_prefix('~'), std::env::var_os("HOME")) {
        (Some(r), Some(h)) => PathBuf::from(h).join(r.trim_start_matches('/')),
        _ => PathBuf::from(dir),
    }
}

/// The branch checked out in `dir` or above; its commit, shortened, when none is.
fn branch(dir: &Path) -> Option<String> {
    let git = dir.ancestors().map(|d| d.join(".git")).find(|g| g.exists())?;
    // A worktree's or submodule's .git is a file that names the folder.
    let git = if git.is_file() {
        let t = std::fs::read_to_string(&git).ok()?;
        git.parent()?.join(t.trim().strip_prefix("gitdir:")?.trim())
    } else {
        git
    };
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    Some(head.strip_prefix("ref: refs/heads/").map_or_else(|| head.chars().take(8).collect(), str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_models() {
        for (id, name) in [
            ("claude-opus-5-6", "Opus 5.6"), ("claude-opus-5-6[1m]", "Opus 5.6"), ("claude-haiku-5-5-20260930", "Haiku 5.5"),
            ("anthropic/claude-3-5-sonnet-20241022", "Sonnet 3.5"), ("claude-sonnet-5", "Sonnet 5"), ("spark/qwen4-35b", "qwen4-35b"), ("", ""),
        ] {
            assert_eq!(model(id), name, "{id}");
        }
    }

    #[test]
    fn names_tools() {
        assert_eq!(["Bash", "run_command", "exec_command", "shell"].map(tool), ["Shell"; 4]);
        assert_eq!((tool("view_file").as_str(), tool("luneo:screen").as_str()), ("Read", "luneo:screen"));
    }

    #[test]
    fn reads_the_branch() {
        let d = std::env::temp_dir().join(format!("luneo-branch-{}", std::process::id()));
        let (repo, tree) = (d.join("repo"), d.join("tree"));
        std::fs::create_dir_all(repo.join(".git/worktrees/tree")).unwrap();
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/work/one\n").unwrap();
        std::fs::write(repo.join(".git/worktrees/tree/HEAD"), "0123456789abcdef\n").unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", repo.join(".git/worktrees/tree").display())).unwrap();
        assert_eq!(branch(&repo.join("src/deep")).as_deref(), Some("work/one"));
        assert_eq!(branch(&tree).as_deref(), Some("01234567"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
