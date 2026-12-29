//! Git worktree helpers for hub-spawned agents.
//!
//! Each isolated agent works in `<repo>/.tea/worktrees/agents/<id>` on branch
//! `tea/agent-<id>`. Changes never touch the main workspace until `apply_worktree`
//! runs: the main workspace must have no tracked staged/unstaged changes and the
//! complete delta (new/binary files included) must pass `git apply --check`.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

pub const AGENT_BRANCH_PREFIX: &str = "tea/agent-";
const MAX_PATCH_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorktree {
    pub worktree_id: String,
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub base_ref: String,
}

fn git_command(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

fn git_run(dir: &Path, args: &[&str]) -> Result<Output, String> {
    git_command(dir, args).output().map_err(|e| format!("failed to run git: {e}"))
}

fn git_run_with_input(dir: &Path, args: &[&str], input: &[u8]) -> Result<Output, String> {
    let mut c = git_command(dir, args);
    c.stdin(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("failed to run git: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).map_err(|e| format!("write git stdin: {e}"))?;
    }
    child.wait_with_output().map_err(|e| format!("wait for git: {e}"))
}

fn stderr_trim(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim().to_string()
}

/// Absolute repository root for `cwd` (the directory may be a subdirectory).
pub fn repo_root(cwd: &Path) -> Option<PathBuf> {
    let out = git_run(cwd, &["rev-parse", "--show-toplevel"]).ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(PathBuf::from(text))
    }
}

/// True when `cwd` is inside a git repository that has at least one commit (so a
/// worktree can be created from HEAD).
pub fn worktree_supported(cwd: &Path) -> bool {
    let Some(root) = repo_root(cwd) else { return false };
    git_run(&root, &["rev-parse", "--verify", "HEAD"]).map(|o| o.status.success()).unwrap_or(false)
}

fn head_commit(repo: &Path) -> Result<String, String> {
    let out = git_run(repo, &["rev-parse", "HEAD"])?;
    if !out.status.success() {
        return Err(format!("git rev-parse HEAD failed: {}", stderr_trim(&out)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Create an isolated worktree for one agent. `wt_id` is a short filename/branch-safe
/// identifier (e.g. `agent_1a2b3c4d`).
pub fn create_worktree(cwd: &Path, wt_id: &str) -> Result<CreatedWorktree, String> {
    let repo = repo_root(cwd).ok_or_else(|| "workspace is not inside a git repository".to_string())?;
    let base_ref = head_commit(&repo)?;
    let parent = repo.join(".tea").join("worktrees").join("agents");
    std::fs::create_dir_all(&parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    let path = parent.join(wt_id);
    if path.exists() {
        return Err(format!("worktree path already exists: {}", path.display()));
    }
    let branch = format!("{AGENT_BRANCH_PREFIX}{wt_id}");
    let path_s = path.to_string_lossy().to_string();
    let out = git_run(&repo, &["worktree", "add", "-b", &branch, &path_s, "HEAD"])?;
    if !out.status.success() {
        let _ = std::fs::remove_dir_all(&path);
        return Err(format!("git worktree add failed: {}", stderr_trim(&out)));
    }
    Ok(CreatedWorktree { worktree_id: wt_id.to_string(), repo_root: repo, path, branch, base_ref })
}

/// Remove a worktree and its Tea branch. With `force`, dirty worktrees are removed too.
pub fn remove_worktree(repo: &Path, wt_path: &Path, branch: &str, force: bool) -> Result<(), String> {
    let path_s = wt_path.to_string_lossy().to_string();
    let mut args: Vec<&str> = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&path_s);
    let out = git_run(repo, &args)?;
    if !out.status.success() {
        if !force {
            return Err(format!(
                "git worktree remove failed (worktree has uncommitted changes; inspect the diff or pass force): {}",
                stderr_trim(&out)
            ));
        }
        let _ = std::fs::remove_dir_all(wt_path);
        let _ = git_run(repo, &["worktree", "prune"]);
    }
    if !branch.is_empty() {
        let _ = git_run(repo, &["branch", "-D", branch]);
    }
    Ok(())
}

/// Paths changed in a worktree, relative to the repository root.
pub fn changed_paths(wt_path: &Path) -> Vec<String> {
    let Ok(out) = git_run(wt_path, &["-c", "core.quotepath=false", "status", "--porcelain=v1", "-z", "--untracked-files=all"]) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut set: BTreeSet<String> = BTreeSet::new();
    let mut parts = out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty());
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0];
        let path = String::from_utf8_lossy(&entry[3..]).replace('\\', "/");
        if !path.is_empty() && !path.starts_with(".tea/") {
            set.insert(path.trim_start_matches("./").to_string());
        }
        if x == b'R' || x == b'C' {
            if let Some(old) = parts.next() {
                let old_path = String::from_utf8_lossy(old).replace('\\', "/");
                if !old_path.is_empty() && !old_path.starts_with(".tea/") {
                    set.insert(old_path.trim_start_matches("./").to_string());
                }
            }
        }
    }
    set.into_iter().collect()
}

/// Complete worktree delta (`git add -A` + `git diff --cached --binary HEAD`).
pub fn diff_worktree(wt_path: &Path) -> Result<String, String> {
    let add = git_run(wt_path, &["add", "-A"])?;
    if !add.status.success() {
        return Err(format!("git add in agent worktree failed: {}", stderr_trim(&add)));
    }
    let diff = git_run(wt_path, &["diff", "--cached", "--binary", "--no-ext-diff", "--no-color", "HEAD"])?;
    if !diff.status.success() {
        return Err(format!("git diff in agent worktree failed: {}", stderr_trim(&diff)));
    }
    Ok(String::from_utf8_lossy(&diff.stdout).into_owned())
}

/// Apply a worktree's complete delta to the main repository as an unstaged patch.
/// Refuses unless the main workspace has no tracked staged/unstaged changes and the
/// patch passes `git apply --check` (conflicts leave both sides untouched).
pub fn apply_worktree(repo: &Path, wt_path: &Path) -> Result<(), String> {
    if !wt_path.is_dir() {
        return Err(format!("agent worktree does not exist: {}", wt_path.display()));
    }
    for args in [["diff", "--quiet"].as_slice(), ["diff", "--cached", "--quiet"].as_slice()] {
        let clean = git_run(repo, args)?;
        if clean.status.code() == Some(1) {
            return Err("main workspace has tracked staged or unstaged changes; commit/stash them before applying an agent worktree".into());
        }
        if !clean.status.success() && clean.status.code() != Some(0) {
            return Err(format!("git {} failed: {}", args.join(" "), stderr_trim(&clean)));
        }
    }
    let add = git_run(wt_path, &["add", "-A"])?;
    if !add.status.success() {
        return Err(format!("git add in agent worktree failed: {}", stderr_trim(&add)));
    }
    let diff = git_run(wt_path, &["diff", "--cached", "--binary", "--no-ext-diff", "--no-color", "HEAD"])?;
    if !diff.status.success() {
        return Err(format!("git diff in agent worktree failed: {}", stderr_trim(&diff)));
    }
    if diff.stdout.is_empty() {
        return Err("agent worktree has no changes to apply".into());
    }
    if diff.stdout.len() > MAX_PATCH_BYTES {
        return Err(format!("agent patch is too large to apply safely ({} bytes; limit 20 MiB)", diff.stdout.len()));
    }
    let checked = git_run_with_input(repo, &["apply", "--check", "--binary", "-"], &diff.stdout)?;
    if !checked.status.success() {
        return Err(format!("agent patch does not apply cleanly: {}", stderr_trim(&checked)));
    }
    let applied = git_run_with_input(repo, &["apply", "--binary", "-"], &diff.stdout)?;
    if !applied.status.success() {
        return Err(format!("agent patch application failed: {}", stderr_trim(&applied)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> bool {
        git_run(dir, args).map(|o| o.status.success()).unwrap_or(false)
    }

    fn tmp_repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea-worktree-{name}-{}-{}", std::process::id(), crate::util::now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(git(&dir, &["init"]));
        assert!(git(&dir, &["-c", "user.name=Tea", "-c", "user.email=tea@example.invalid", "add", "-A"]), "initial add");
        std::fs::write(dir.join("README.md"), "base\n").unwrap();
        assert!(git(&dir, &["-c", "user.name=Tea", "-c", "user.email=tea@example.invalid", "add", "-A"]));
        assert!(git(&dir, &["-c", "user.name=Tea", "-c", "user.email=tea@example.invalid", "commit", "-m", "init"]));
        dir
    }

    #[test]
    fn worktree_create_diff_apply_and_conflict_refusal() {
        let repo = tmp_repo("apply");
        assert!(worktree_supported(&repo));
        let wt = create_worktree(&repo, "agent_test1").unwrap();
        assert!(wt.path.is_dir());
        assert_eq!(repo_root(&wt.path).unwrap().canonicalize().unwrap(), wt.path.canonicalize().unwrap(), "worktree root is itself");
        std::fs::write(wt.path.join("README.md"), "base\nfrom agent\n").unwrap();
        std::fs::write(wt.path.join("new.txt"), "new\n").unwrap();
        let changed = changed_paths(&wt.path);
        assert_eq!(changed, vec!["README.md".to_string(), "new.txt".to_string()]);
        let diff = diff_worktree(&wt.path).unwrap();
        assert!(diff.contains("from agent") && diff.contains("new.txt"), "{diff}");

        // Dirty main workspace -> refusal, main file untouched.
        std::fs::write(repo.join("README.md"), "dirty main\n").unwrap();
        let err = apply_worktree(&repo, &wt.path).unwrap_err();
        assert!(err.contains("main workspace has tracked"), "{err}");
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap(), "dirty main\n");
        assert!(!repo.join("new.txt").exists());

        // Clean main workspace -> applied as unstaged changes.
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        apply_worktree(&repo, &wt.path).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap(), "base\nfrom agent\n");
        assert_eq!(std::fs::read_to_string(repo.join("new.txt")).unwrap(), "new\n");

        // Main is dirty now; a second apply is refused until committed/stashed.
        let err = apply_worktree(&repo, &wt.path).unwrap_err();
        assert!(err.contains("main workspace has tracked"), "{err}");

        // Cleanup removes worktree + branch.
        remove_worktree(&repo, &wt.path, &wt.branch, true).unwrap();
        assert!(!wt.path.exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn non_git_directory_is_not_supported() {
        let dir = std::env::temp_dir().join(format!("tea-worktree-nogit-{}-{}", std::process::id(), crate::util::now_ms()));
        let _ = std::fs::create_dir_all(&dir);
        assert!(!worktree_supported(&dir));
        assert!(repo_root(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
