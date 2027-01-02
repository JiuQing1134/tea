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
use std::sync::atomic::{AtomicU64, Ordering};
use tea_workspace::lock::{acquire_workspace_lock, default_lock_timeout, FileLockGuard};
use tea_workspace::text_file::diff_text;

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
    // `git status` would otherwise lock the index of an agent that is using git itself.
    c.env("GIT_OPTIONAL_LOCKS", "0");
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

/// Where `cwd` is in its repository: empty at the top, otherwise like `packages/app`.
pub fn folder_in_repo(cwd: &Path) -> Result<String, String> {
    let out = git_run(cwd, &["rev-parse", "--show-prefix"])?;
    if !out.status.success() {
        return Err(format!("git rev-parse failed: {}", stderr_trim(&out)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).trim_end_matches('/').to_string())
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

/// Keep Tea's worktree/lock directory out of `git status` without touching tracked files:
/// add `.tea/` to the repository's local `.git/info/exclude` once.
fn ensure_tea_excluded(repo: &Path) {
    let Ok(out) = git_run(repo, &["rev-parse", "--git-common-dir"]) else { return };
    if !out.status.success() {
        return;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return;
    }
    let dir = if Path::new(&raw).is_absolute() { PathBuf::from(&raw) } else { repo.join(&raw) };
    let info = dir.join("info");
    if std::fs::create_dir_all(&info).is_err() {
        return;
    }
    let exclude = info.join("exclude");
    // The other lines are the user's, in any encoding.
    let existing = match std::fs::read(&exclude) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return,
    };
    if existing.split(|b| *b == b'\n').any(|line| line.trim_ascii() == b".tea/") {
        return;
    }
    let separator = if existing.is_empty() || existing.ends_with(b"\n") { "" } else { "\n" };
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&exclude) {
        let _ = file.write_all(format!("{separator}.tea/\n").as_bytes());
    }
}

/// Create an isolated worktree for one agent. `wt_id` is a short filename/branch-safe
/// identifier (e.g. `agent_1a2b3c4d`).
pub fn create_worktree(cwd: &Path, wt_id: &str) -> Result<CreatedWorktree, String> {
    let repo = repo_root(cwd).ok_or_else(|| "workspace is not inside a git repository".to_string())?;
    let parent = repo.join(".tea").join("worktrees").join("agents");
    create_worktree_in(repo, &parent, wt_id, &format!("{AGENT_BRANCH_PREFIX}{wt_id}"))
}

/// Check out the current commit of `repo` in `<parent>/<wt_id>`, on the new branch `branch`.
pub fn create_worktree_in(repo: PathBuf, parent: &Path, wt_id: &str, branch: &str) -> Result<CreatedWorktree, String> {
    ensure_tea_excluded(&repo);
    let base_ref = head_commit(&repo)?;
    std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    let path = parent.join(wt_id);
    if path.exists() {
        return Err(format!("worktree path already exists: {}", path.display()));
    }
    let path_s = path.to_string_lossy().to_string();
    let out = git_run(&repo, &["worktree", "add", "-b", branch, &path_s, "HEAD"])?;
    if !out.status.success() {
        let _ = std::fs::remove_dir_all(&path);
        return Err(format!("git worktree add failed: {}", stderr_trim(&out)));
    }
    Ok(CreatedWorktree { worktree_id: wt_id.to_string(), repo_root: repo, path, branch: branch.to_string(), base_ref })
}

fn branch_exists(repo: &Path, branch: &str) -> Result<bool, String> {
    Ok(git_run(repo, &["rev-parse", "-q", "--verify", &format!("refs/heads/{branch}")])?.status.success())
}

/// How many commits nothing leads to any more once the worktree and `branch` are gone. An
/// agent may commit on its branch, on another one or on none at all. An empty `branch`
/// means that it stays.
pub fn commits_only_here(repo: &Path, wt_path: &Path, branch: &str) -> Result<u64, String> {
    let branch_ref = format!("refs/heads/{branch}");
    let mut args = vec!["rev-list", "--count"];
    let head = head_commit(wt_path).unwrap_or_default();
    if !head.is_empty() {
        args.push(&head);
    }
    if !branch.is_empty() && branch_exists(repo, branch)? {
        args.push(&branch_ref);
    }
    if args.len() == 2 {
        return Ok(0);
    }
    let except = format!("--exclude={branch}");
    args.push("--not");
    if !branch.is_empty() {
        args.push(&except);
    }
    args.extend(["--branches", "--tags", "--remotes", "HEAD"]);
    let out = git_run(repo, &args)?;
    String::from_utf8_lossy(&out.stdout).trim().parse().map_err(|_| format!("git rev-list failed: {}", stderr_trim(&out)))
}

/// Remove a worktree and its Tea branch. With `force`, dirty worktrees are removed too.
/// The branch is deleted with the safe `git branch -d` unless `force_branch_delete` is set
/// (the caller knows that no work is lost), so unmerged work is never silently lost
/// (matching Orca's verified-merged branch cleanup).
pub fn remove_worktree(repo: &Path, wt_path: &Path, branch: &str, force: bool, force_branch_delete: bool) -> Result<bool, String> {
    if !force && wt_path.is_dir() {
        let lost = commits_only_here(repo, wt_path, "")?;
        if lost > 0 {
            return Err(format!("the worktree has {lost} commit(s) that are on no branch; give them a branch, or pass force to lose them"));
        }
    }
    let path_s = wt_path.to_string_lossy().to_string();
    let mut args: Vec<&str> = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&path_s);
    let out = git_run(repo, &args)?;
    if !out.status.success() {
        if !force && wt_path.exists() {
            return Err(format!("git worktree remove failed (worktree has uncommitted changes; inspect the diff or pass force): {}", stderr_trim(&out)));
        }
        // Files can be locked on Windows (e.g. an agent still using the directory): keep the
        // metadata intact when the directory could not actually be removed so the user can
        // retry after closing the process.
        if wt_path.exists() {
            let _ = std::fs::remove_dir_all(wt_path);
        }
        if wt_path.exists() {
            return Err(format!(
                "git worktree remove --force failed and `{}` could not be deleted (files may still be in use); close the process using it and retry: {}",
                wt_path.display(),
                stderr_trim(&out)
            ));
        }
        let _ = git_run(repo, &["worktree", "prune"]);
    } else if wt_path.exists() {
        // Git can unregister the worktree but leave an empty directory on Windows when a
        // process (e.g. an agent stopped just before cleanup) was using it as its cwd.
        let _ = std::fs::remove_dir_all(wt_path);
    }
    if branch.is_empty() {
        return Ok(true);
    }
    let flag = if force_branch_delete { "-D" } else { "-d" };
    let deleted = git_run(repo, &["branch", flag, branch])?;
    if deleted.status.success() || !branch_exists(repo, branch)? {
        Ok(true)
    } else if force_branch_delete {
        Err(format!("worktree removed but deleting branch {branch} failed: {}", stderr_trim(&deleted)))
    } else {
        // Safe delete fails when the branch holds unmerged commits; preserve it then.
        Ok(false)
    }
}

/// Paths changed in a worktree relative to the commit it branched from (`base_ref`, or
/// HEAD when empty): committed changes on the branch + uncommitted/untracked files.
pub fn changed_paths(wt_path: &Path, base_ref: &str) -> Vec<String> {
    let base = if base_ref.is_empty() { "HEAD" } else { base_ref };
    let mut set: BTreeSet<String> = BTreeSet::new();
    if let Ok(committed) = git_run(wt_path, &["diff", "--name-only", "-z", base, "HEAD"]) {
        if committed.status.success() {
            for raw in committed.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
                let path = String::from_utf8_lossy(raw).replace('\\', "/");
                if !path.is_empty() && !path.starts_with(".tea/") {
                    set.insert(path.trim_start_matches("./").to_string());
                }
            }
        }
    }
    let Ok(out) = git_run(wt_path, &["-c", "core.quotepath=false", "status", "--porcelain=v1", "-z", "--untracked-files=all"]) else {
        return set.into_iter().collect();
    };
    if !out.status.success() {
        return set.into_iter().collect();
    }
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

/// What an agent changed itself, also while main is being merged into its worktree.
pub(crate) fn own_changes(wt_path: &Path, main_repo: &Path, base_ref: &str) -> Vec<String> {
    let merging = git_run(wt_path, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]);
    if !merging.is_ok_and(|out| out.status.success()) {
        return changed_paths(wt_path, &agent_delta_base(wt_path, main_repo, base_ref));
    }
    let Ok(out) = git_run(wt_path, &["diff", "--name-only", "-z", "MERGE_HEAD"]) else { return Vec::new() };
    let files: BTreeSet<String> =
        out.stdout.split(|b| *b == 0).filter(|name| !name.is_empty()).map(|name| String::from_utf8_lossy(name).into_owned()).collect();
    files.into_iter().collect()
}

/// A copy of a worktree's index, deleted again when it is dropped. Looking at a worktree
/// must not disturb whoever works in it, and may use git there right now.
struct IndexCopy(PathBuf);

impl IndexCopy {
    fn of(wt_path: &Path) -> Result<Self, String> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let name = format!("tea-index-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let [index, copy] = ["index", &name].map(|file| {
            let out = git_run(wt_path, &["rev-parse", "--git-path", file])?;
            if !out.status.success() {
                return Err(format!("git rev-parse failed: {}", stderr_trim(&out)));
            }
            Ok(wt_path.join(String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n'])))
        });
        let (index, copy) = (index?, Self(copy?));
        std::fs::copy(&index, &copy.0).map_err(|e| format!("copy {}: {e}", index.display()))?;
        Ok(copy)
    }
}

impl Drop for IndexCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Everything in a worktree that differs from `base_ref`: commits, uncommitted edits and
/// new files. `options` are more options for `git diff`.
pub fn worktree_delta(wt_path: &Path, base_ref: &str, options: &[&str]) -> Result<Vec<u8>, String> {
    let index = IndexCopy::of(wt_path)?;
    let run = |args: &[&str]| {
        let out = git_command(wt_path, args).env("GIT_INDEX_FILE", &index.0).output().map_err(|e| format!("failed to run git: {e}"))?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(format!("git could not compare the worktree: {}", stderr_trim(&out)))
        }
    };
    // `git diff` leaves out files that the index does not name.
    run(&["add", "--all", "--intent-to-add"])?;
    let base = if base_ref.is_empty() { "HEAD" } else { base_ref };
    run(&[&["-c", "core.quotepath=false", "diff", "--no-ext-diff", "--no-color"], options, &[base, "--"]].concat())
}

/// The uncommitted changes of files that git knows.
pub fn tracked_diff(dir: &Path) -> Result<Vec<u8>, String> {
    let out = git_run(dir, &["-c", "core.quotepath=false", "diff", "--no-ext-diff", "--no-color", "HEAD"])?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("git diff failed: {}", stderr_trim(&out)))
    }
}

/// Complete worktree delta against `base_ref` (the commit the worktree branched from), as
/// text to read. A patch for `git apply` needs the bytes of [`worktree_delta`].
pub fn diff_worktree(wt_path: &Path, base_ref: &str) -> Result<String, String> {
    ensure_no_in_progress_merge(wt_path)?;
    worktree_delta(wt_path, base_ref, &["--binary"]).map(|diff| diff_text(&diff))
}

/// Apply a worktree's complete delta to the main repository as an unstaged patch.
/// Refuses unless the main workspace has no tracked staged/unstaged changes and the
/// patch passes `git apply --check` (conflicts leave both sides untouched). `repo` is its
/// top folder: further down, `git apply` skips what lies outside and reports success.
pub fn apply_worktree(repo: &Path, wt_path: &Path, base_ref: &str) -> Result<(), String> {
    if !wt_path.is_dir() {
        return Err(format!("agent worktree does not exist: {}", wt_path.display()));
    }
    ensure_no_in_progress_merge(wt_path)?;
    let _turn = landing_turn(repo, default_lock_timeout())?;
    for args in [["diff", "--quiet"].as_slice(), ["diff", "--cached", "--quiet"].as_slice()] {
        let clean = git_run(repo, args)?;
        if clean.status.code() == Some(1) {
            return Err("main workspace has tracked staged or unstaged changes; commit/stash them before applying an agent worktree".into());
        }
        if !clean.status.success() && clean.status.code() != Some(0) {
            return Err(format!("git {} failed: {}", args.join(" "), stderr_trim(&clean)));
        }
    }
    let patch = worktree_delta(wt_path, base_ref, &["--binary"])?;
    if patch.is_empty() {
        return Err("agent worktree has no changes to apply".into());
    }
    if patch.len() > MAX_PATCH_BYTES {
        return Err(format!("agent patch is too large to apply safely ({} bytes; limit 20 MiB)", patch.len()));
    }
    let checked = git_run_with_input(repo, &["apply", "--check", "--binary", "-"], &patch)?;
    if !checked.status.success() {
        return Err(format!("agent patch does not apply cleanly: {}", stderr_trim(&checked)));
    }
    let applied = git_run_with_input(repo, &["apply", "--binary", "-"], &patch)?;
    if !applied.status.success() {
        return Err(format!("agent patch application failed: {}", stderr_trim(&applied)));
    }
    Ok(())
}

/// Outcome of one CI/verification command run on the integration worktree.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CheckOutcome {
    pub command: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub output: String,
}

/// Result of a CI-verified merge of an agent worktree.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MergeOutcome {
    /// True when the main branch HEAD moved since the worktree was created (the patch was
    /// replayed onto the newer HEAD and still applied cleanly).
    pub base_moved: bool,
    pub checks: Vec<CheckOutcome>,
    pub committed: bool,
}

/// Why a merge did not happen. Main is as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeFailure {
    pub message: String,
    /// Files that conflict with main. Empty if that is not the reason.
    pub conflicts: Vec<String>,
}

impl From<String> for MergeFailure {
    fn from(message: String) -> Self {
        Self { message, conflicts: Vec::new() }
    }
}

impl From<&str> for MergeFailure {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

/// Result of syncing the current main branch into an agent's branch (the local equivalent
/// of "Update branch" on a GitHub pull request so conflicts surface on the branch).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncOutcome {
    /// True when the sync either was already up to date or merged cleanly/aborted.
    pub clean: bool,
    /// True when main HEAD was already an ancestor of the agent branch.
    pub up_to_date: bool,
    /// Conflicting files left in the worktree for resolution when `clean` is false.
    pub conflicts: Vec<String>,
    /// Main HEAD commit that was merged (or would have been merged when aborting).
    pub main_head: String,
    /// Human-readable next step.
    pub message: String,
}

/// Files with unmerged index entries in `dir` (conflict state).
pub(crate) fn unmerged_paths(dir: &Path) -> Vec<String> {
    let Ok(out) = git_run(dir, &["diff", "--name-only", "--diff-filter=U"]) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut v: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| !l.is_empty()).map(|s| s.replace('\\', "/")).collect();
    v.sort();
    v.dedup();
    v
}

/// Refuse read/apply operations that would mutate the index of a worktree while a sync
/// merge is in progress (staging conflict markers would silently "resolve" them).
fn ensure_no_in_progress_merge(dir: &Path) -> Result<(), String> {
    let pending = unmerged_paths(dir);
    if !pending.is_empty() {
        return Err(format!(
            "worktree has unresolved conflicts in: {}; resolve them, stage the resolved files with `git add`, then run `te agents merge <key>` (or `te agents sync <key> --abort` to cancel).",
            pending.join(", ")
        ));
    }
    let merging = git_run(dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?;
    if merging.status.success() {
        return Err("worktree has an in-progress sync merge; run `te agents merge <key>` to conclude it or `te agents sync <key> --abort` to cancel.".into());
    }
    Ok(())
}

fn merge_base_commit(dir: &Path, other: &str) -> Option<String> {
    let out = git_run(dir, &["merge-base", "HEAD", other]).ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Base commit for an agent's own delta: where the worktree started (`base_ref`), or the
/// merge-base with the main repository's current HEAD if that is further on. After
/// `sync_worktree_with_main` pulls main into the branch, changes that came from main are
/// excluded and only the agent's own work remains. A merge-base further back only says
/// that the main repository is on another branch now.
pub fn agent_delta_base(wt_path: &Path, main_repo: &Path, base_ref: &str) -> String {
    let merge_base = head_commit(main_repo).ok().and_then(|main_head| merge_base_commit(wt_path, &main_head));
    let further_on = |commit: &str| git_run(wt_path, &["merge-base", "--is-ancestor", base_ref, commit]).is_ok_and(|out| out.status.success());
    merge_base.filter(|commit| base_ref.is_empty() || further_on(commit)).unwrap_or_else(|| base_ref.to_string())
}

/// Only one agent at a time puts its work into the main workspace. Others wait
/// for their turn, up to `wait`.
fn landing_turn(repo: &Path, wait: std::time::Duration) -> Result<FileLockGuard, String> {
    let owner = format!("{}:{:?}", std::process::id(), std::thread::current().id());
    let target = repo.join(".tea").join("worktrees").join("landing");
    acquire_workspace_lock(repo, &target, &owner, "merge", wait).map_err(|e| {
        format!("another agent's work is still being put into the main workspace, which was not modified by this one; try again when it is done ({e})")
    })
}

pub(crate) fn main_is_clean(repo: &Path) -> Result<(), String> {
    for args in [["diff", "--quiet"].as_slice(), ["diff", "--cached", "--quiet"].as_slice()] {
        let clean = git_run(repo, args)?;
        if clean.status.code() == Some(1) {
            return Err("main workspace has tracked staged or unstaged changes; commit/stash them before merging an agent worktree".into());
        }
        if !clean.status.success() && clean.status.code() != Some(0) {
            return Err(format!("git {} failed: {}", args.join(" "), stderr_trim(&clean)));
        }
    }
    Ok(())
}

fn run_check(dir: &Path, command: &str, timeout: std::time::Duration) -> CheckOutcome {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.raw_arg("/D").raw_arg(tea_runner::launch::cmd_line(command)).creation_flags(0x0800_0000);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        use std::os::unix::process::CommandExt;
        let mut c = Command::new("sh");
        c.arg("-c").arg(command).process_group(0);
        c
    };
    cmd.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return CheckOutcome { command: command.to_string(), success: false, exit_code: None, output: format!("failed to start check: {e}") },
    };
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = std::io::Read::read_to_end(p, &mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = std::io::Read::read_to_end(p, &mut buf);
        }
        buf
    });
    let start = std::time::Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    timed_out = true;
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        let _ = Command::new("taskkill")
                            .args(["/F", "/T", "/PID", &child.id().to_string()])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .creation_flags(0x0800_0000)
                            .status();
                    }
                    // What the check has started holds its output open, and reading that
                    // would wait for it.
                    #[cfg(not(windows))]
                    tea_runner::launch::kill_group(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(_) => {
                let _ = child.kill();
                break None;
            }
        }
    };
    let out = String::from_utf8_lossy(&out_handle.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&err_handle.join().unwrap_or_default()).into_owned();
    let mut text = crate::util::strip_ansi(&out);
    let err_clean = crate::util::strip_ansi(&err);
    if !err_clean.trim().is_empty() {
        if !text.trim().is_empty() {
            text.push('\n');
        }
        text.push_str(&err_clean);
    }
    let exit_code = status.as_ref().and_then(|s| s.code());
    let mut output = crate::util::head_and_tail(text.trim(), 12_000);
    if timed_out {
        output = format!("timed out after {}s\n{output}", timeout.as_secs()).trim_end().to_string();
    }
    CheckOutcome { command: command.to_string(), success: status.as_ref().map(|s| s.success()).unwrap_or(false) && !timed_out, exit_code, output }
}

fn identity_missing(stderr: &str) -> bool {
    let e = stderr.to_ascii_lowercase();
    e.contains("author identity unknown")
        || e.contains("please tell me who you are")
        || e.contains("unable to auto-detect email")
        || e.contains("empty ident name")
}

fn git_commit_with_fallback(dir: &Path, message: &str) -> Result<Output, String> {
    let out = git_run(dir, &["commit", "-m", message])?;
    if out.status.success() || !identity_missing(&stderr_trim(&out)) {
        return Ok(out);
    }
    // Internal Tea merge commits still work on machines without a global git identity.
    git_run(dir, &["-c", "user.name=Tea", "-c", "user.email=tea@local", "commit", "-m", message])
}

/// Stage the entire working tree of `dir` and commit it when there are changes.
/// Returns `Ok(true)` if a commit was created, `Ok(false)` when the tree was already clean.
fn commit_all_changes(dir: &Path, message: &str) -> Result<bool, String> {
    let pending = unmerged_paths(dir);
    if !pending.is_empty() {
        return Err(format!(
            "worktree has unresolved conflicts in: {}; resolve them, stage the resolved files with `git add`, then retry (or run `te agents sync <key> --abort` to cancel the sync).",
            pending.join(", ")
        ));
    }
    let add = git_run(dir, &["add", "-A"])?;
    if !add.status.success() {
        return Err(format!("git add failed: {}", stderr_trim(&add)));
    }
    let staged = git_run(dir, &["diff", "--cached", "--quiet", "HEAD"])?;
    if staged.status.success() {
        return Ok(false);
    }
    if staged.status.code() != Some(1) {
        return Err(format!("git diff --cached --quiet failed: {}", stderr_trim(&staged)));
    }
    let out = git_commit_with_fallback(dir, message)?;
    if !out.status.success() {
        return Err(format!("git commit failed: {}", stderr_trim(&out)));
    }
    Ok(true)
}

/// GitHub-style "update branch": merge the current main HEAD into the agent's branch inside
/// its worktree so main's newer commits are included and any conflicts surface as normal
/// git conflict markers in the worktree (where the agent or the user can resolve them).
/// - Clean merge: creates a merge commit on the agent branch and returns `clean: true`.
/// - Conflict: leaves the merge in progress (`MERGE_HEAD` + conflict markers) and returns
///   `clean: false` with the conflicting paths; resolve, `git add` the resolved files, then
///   `te agents merge <key>` commits the resolution as part of merging the branch. Use
///   `abort: true` to cancel an in-progress sync merge.
pub fn sync_worktree_with_main(wt_path: &Path, main_repo: &Path, branch: &str, abort: bool) -> Result<SyncOutcome, String> {
    if !wt_path.is_dir() {
        return Err(format!("agent worktree does not exist: {}", wt_path.display()));
    }
    let main_head = head_commit(main_repo)?;
    let short = main_head[..main_head.len().min(7)].to_string();
    let merging = git_run(wt_path, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?;
    let in_merge = merging.status.success();
    if abort {
        if !in_merge {
            return Err("No in-progress sync merge in the agent worktree to abort.".into());
        }
        let out = git_run(wt_path, &["merge", "--abort"])?;
        if !out.status.success() {
            return Err(format!("git merge --abort failed: {}", stderr_trim(&out)));
        }
        return Ok(SyncOutcome {
            clean: true,
            up_to_date: false,
            conflicts: Vec::new(),
            main_head,
            message: format!("Aborted the in-progress sync merge in {branch}; the worktree is back to its pre-sync state."),
        });
    }
    if in_merge {
        // A previous sync left conflicts (or a resolved-but-uncommitted merge) behind.
        let conflicts = unmerged_paths(wt_path);
        let message = if conflicts.is_empty() {
            format!("A sync merge is in progress in {branch} with all conflicts staged; run `te agents merge <key>` to commit and land it, or `te agents sync <key> --abort` to cancel.")
        } else {
            format!(
                "A sync merge is already in progress in {branch} with unresolved conflicts in: {}. Resolve them, stage with `git add`, then run `te agents merge <key>`; or run `te agents sync <key> --abort`.",
                conflicts.join(", ")
            )
        };
        return Ok(SyncOutcome { clean: false, up_to_date: false, conflicts, main_head, message });
    }

    // Save the agent's own work on its branch before bringing main in.
    commit_all_changes(wt_path, &format!("Agent worktree {branch}: save changes before syncing with main"))?;
    let ancestor = git_run(wt_path, &["merge-base", "--is-ancestor", &main_head, "HEAD"])?;
    if ancestor.status.success() {
        return Ok(SyncOutcome {
            clean: true,
            up_to_date: true,
            conflicts: Vec::new(),
            main_head: main_head.clone(),
            message: format!("{branch} already contains main HEAD {short}; nothing to sync."),
        });
    }
    let merged = git_run(wt_path, &["merge", "--no-ff", "--no-commit", &main_head])?;
    if merged.status.success() {
        let msg = format!("Sync {branch} with main {short}");
        let committed = git_commit_with_fallback(wt_path, &msg)?;
        if !committed.status.success() {
            let _ = git_run(wt_path, &["merge", "--abort"]);
            return Err(format!("merged main {short} into {branch} but committing the sync merge failed: {}", stderr_trim(&committed)));
        }
        return Ok(SyncOutcome {
            clean: true,
            up_to_date: false,
            conflicts: Vec::new(),
            main_head,
            message: format!("Merged main {short} into {branch} cleanly; retry `te agents merge` when the agent is done."),
        });
    }
    let conflicts = unmerged_paths(wt_path);
    if conflicts.is_empty() {
        let _ = git_run(wt_path, &["merge", "--abort"]);
        return Err(format!("git merge of main {short} into {branch} failed: {}", stderr_trim(&merged)));
    }
    Ok(SyncOutcome {
        clean: false,
        up_to_date: false,
        conflicts: conflicts.clone(),
        main_head,
        message: format!(
            "Merged main {short} into {branch} with conflicts in: {}. Resolve them in the worktree (or let the agent), stage the resolved files with `git add`, then run `te agents merge`; or run `te agents sync <key> --abort` to cancel.",
            conflicts.join(", ")
        ),
    })
}

/// CI-verified three-way merge of an isolated agent worktree (Orca-style worktree → CI →
/// land, local equivalent of a hosted PR auto-merge / merge queue):
///
/// Merges into one repository take turns, each on top of those before it. One that is
/// not its turn within `timeout` fails.
/// 1. require a clean main workspace (tracked files);
/// 2. commit any uncommitted worktree changes on the agent branch `tea/agent-<id>`;
/// 3. create a temporary detached integration worktree at the current HEAD, three-way
///    merge the agent branch into it (`git merge --no-ff --no-commit` + commit) — this
///    auto-combines non-overlapping edits when main already contains other agents' merges,
///    and reports exact conflict files when both sides changed the same region;
/// 4. run `checks` in the clean merged integration tree; fail → remove it, main untouched;
/// 5. all checks pass and main is still clean → land the verified merge on the main
///    workspace: with `commit`, perform the same merge as a real merge commit (the agent
///    branch becomes an ancestor, so cleanup can safely delete it); without `commit`,
///    apply the merged delta as unstaged changes;
/// 6. remove the temporary integration worktree (the agent worktree/branch are kept for
///    inspection or `cleanup`).
pub fn merge_worktree(
    repo: &Path,
    wt_path: &Path,
    branch: &str,
    base_ref: &str,
    checks: &[String],
    commit: bool,
    timeout: std::time::Duration,
    integration_id: &str,
) -> Result<MergeOutcome, MergeFailure> {
    if !wt_path.is_dir() {
        return Err(format!("agent worktree does not exist: {}", wt_path.display()).into());
    }
    let _turn = landing_turn(repo, timeout)?;
    main_is_clean(repo)?;
    let current_head = head_commit(repo)?;
    let base_moved = !base_ref.is_empty() && base_ref != current_head;

    // Commit uncommitted worktree changes on the agent branch so it can take part in a
    // three-way merge (no-op when the agent already committed or nothing changed).
    commit_all_changes(wt_path, &format!("Agent worktree {integration_id}: changes from {branch}"))?;
    let merge_base = merge_base_commit(wt_path, &current_head).ok_or_else(|| format!("agent branch {branch} and main have no common history to merge"))?;
    let up_to_date = git_run(wt_path, &["diff", "--quiet", &merge_base, "HEAD"])?;
    if up_to_date.status.success() {
        return Err("agent worktree has no changes to merge".into());
    }
    // Integrate the worktree's actual HEAD commit, not the cached branch ref: the agent may
    // have switched branches or detached HEAD inside its worktree after spawning.
    let agent_commit = head_commit(wt_path)?;

    let int_parent = repo.join(".tea").join("worktrees").join("integration");
    std::fs::create_dir_all(&int_parent).map_err(|e| format!("create {}: {e}", int_parent.display()))?;
    let int_path = int_parent.join(integration_id);
    if int_path.exists() {
        let _ = std::fs::remove_dir_all(&int_path);
    }
    let int_s = int_path.to_string_lossy().to_string();
    let added = git_run(repo, &["worktree", "add", "--detach", &int_s, &current_head])?;
    if !added.status.success() {
        let _ = std::fs::remove_dir_all(&int_path);
        return Err(format!("git worktree add (integration) failed: {}", stderr_trim(&added)).into());
    }
    let cleanup_int = || {
        let _ = git_run(repo, &["worktree", "remove", "--force", &int_s]);
        let _ = std::fs::remove_dir_all(&int_path);
        let _ = git_run(repo, &["worktree", "prune"]);
    };

    // Three-way merge the agent branch into the integration tree.
    let merged = match git_run(&int_path, &["merge", "--no-ff", "--no-commit", &agent_commit]) {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            let conflicts = unmerged_paths(&int_path);
            let _ = git_run(&int_path, &["merge", "--abort"]);
            cleanup_int();
            let message = if conflicts.is_empty() {
                format!("git merge of {branch} onto current HEAD failed: {}", stderr_trim(&o))
            } else {
                format!(
                    "merge conflict between {branch} and current HEAD in: {}; main workspace was not modified. Run `te agents sync <key>` to merge main into the agent branch and resolve the conflicts there, then retry `te agents merge <key>`; or clean it up.",
                    conflicts.join(", ")
                )
            };
            return Err(MergeFailure { message, conflicts });
        }
        Err(e) => {
            cleanup_int();
            return Err(e.into());
        }
    };
    let _ = merged;
    let int_commit = format!("Integration merge {integration_id}: {branch}");
    let int_committed = git_commit_with_fallback(&int_path, &int_commit)?;
    if !int_committed.status.success() {
        let _ = git_run(&int_path, &["merge", "--abort"]);
        cleanup_int();
        return Err(format!("could not commit the integration merge: {}", stderr_trim(&int_committed)).into());
    }

    let mut outcomes: Vec<CheckOutcome> = Vec::new();
    for check in checks {
        let outcome = run_check(&int_path, check, timeout);
        let failed = !outcome.success;
        outcomes.push(outcome.clone());
        if failed {
            cleanup_int();
            return Err(format!(
                "CI check failed: `{check}` (exit {:?}); main workspace was not modified.\n{}",
                outcome.exit_code,
                crate::util::head_and_tail(&outcome.output, 4000)
            )
            .into());
        }
    }
    // The main workspace must still be clean after the checks ran.
    if let Err(e) = main_is_clean(repo) {
        cleanup_int();
        return Err(format!("{e} (main workspace changed while CI was running; retry the merge)").into());
    }
    // The user may have committed meanwhile, and that was not part of the check.
    if head_commit(repo).as_ref() != Ok(&current_head) {
        cleanup_int();
        return Err("the main branch has a new commit that the checks did not include; main workspace was not modified. Retry the merge".into());
    }

    let mut committed = false;
    if commit {
        // A real merge commit: the agent branch becomes an ancestor of main (verified
        // merge), so `te agents cleanup` can safely delete it with `git branch -d`.
        let merge_main = git_run(repo, &["merge", "--no-ff", "--no-commit", &agent_commit])?;
        if !merge_main.status.success() {
            let _ = git_run(repo, &["merge", "--abort"]);
            cleanup_int();
            return Err(format!("verified merge could not be applied to the main workspace: {}", stderr_trim(&merge_main)).into());
        }
        let message = format!("Merge agent worktree {integration_id} ({branch})");
        let commit_out = git_commit_with_fallback(repo, &message)?;
        if !commit_out.status.success() {
            let _ = git_run(repo, &["merge", "--abort"]);
            cleanup_int();
            return Err(format!("checks passed but the merge commit failed (merge aborted; main workspace restored): {}", stderr_trim(&commit_out)).into());
        }
        committed = true;
    } else {
        // Land the verified merged tree (main HEAD → integration HEAD) as unstaged changes.
        let diff = git_run(&int_path, &["diff", "--binary", "--no-ext-diff", "--no-color", &current_head, "HEAD"])?;
        if !diff.status.success() {
            cleanup_int();
            return Err(format!("git diff of the integration merge failed: {}", stderr_trim(&diff)).into());
        }
        if diff.stdout.is_empty() {
            cleanup_int();
            return Err("agent merge produced no changes to apply".into());
        }
        if diff.stdout.len() > MAX_PATCH_BYTES {
            cleanup_int();
            return Err(format!("agent patch is too large to merge safely ({} bytes; limit 20 MiB)", diff.stdout.len()).into());
        }
        let checked = git_run_with_input(repo, &["apply", "--check", "--binary", "-"], &diff.stdout)?;
        if !checked.status.success() {
            cleanup_int();
            return Err(format!("verified merge result does not apply to the main workspace: {}", stderr_trim(&checked)).into());
        }
        let landed = git_run_with_input(repo, &["apply", "--binary", "-"], &diff.stdout)?;
        if !landed.status.success() {
            cleanup_int();
            return Err(format!("agent merge application failed: {}", stderr_trim(&landed)).into());
        }
    }
    cleanup_int();
    Ok(MergeOutcome { base_moved, checks: outcomes, committed })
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
        assert!(git(&dir, &["config", "user.name", "Tea"]));
        assert!(git(&dir, &["config", "user.email", "tea@example.invalid"]));
        assert!(git(&dir, &["-c", "user.name=Tea", "-c", "user.email=tea@example.invalid", "add", "-A"]), "initial add");
        std::fs::write(dir.join("README.md"), "base\n").unwrap();
        assert!(git(&dir, &["-c", "user.name=Tea", "-c", "user.email=tea@example.invalid", "add", "-A"]));
        assert!(git(&dir, &["-c", "user.name=Tea", "-c", "user.email=tea@example.invalid", "commit", "-m", "init"]));
        dir
    }

    #[test]
    fn the_exclude_file_and_diffs_may_be_in_another_encoding() {
        let repo = tmp_repo("encodings");
        let exclude = repo.join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(&exclude, b"# \xD6\xD0\xCE\xC4\n*.bak").unwrap();
        let wt = create_worktree(&repo, "agent_encoding1").unwrap();
        create_worktree(&repo, "agent_encoding2").unwrap();
        assert_eq!(std::fs::read(&exclude).unwrap(), b"# \xD6\xD0\xCE\xC4\n*.bak\n.tea/\n");
        std::fs::write(wt.path.join("sum.c"), b"// \xD6\xD0\xCE\xC4\n").unwrap();
        let diff = diff_worktree(&wt.path, &wt.base_ref).unwrap();
        assert!(diff.contains("\n+// 中文\n"), "{diff}");
        let _ = std::fs::remove_dir_all(&repo);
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
        let changed = changed_paths(&wt.path, &wt.base_ref);
        assert_eq!(changed, vec!["README.md".to_string(), "new.txt".to_string()]);
        let diff = diff_worktree(&wt.path, &wt.base_ref).unwrap();
        assert!(diff.contains("from agent") && diff.contains("new.txt"), "{diff}");

        // Dirty main workspace -> refusal, main file untouched.
        std::fs::write(repo.join("README.md"), "dirty main\n").unwrap();
        let err = apply_worktree(&repo, &wt.path, &wt.base_ref).unwrap_err();
        assert!(err.contains("main workspace has tracked"), "{err}");
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap(), "dirty main\n");
        assert!(!repo.join("new.txt").exists());

        // Clean main workspace -> applied as unstaged changes.
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        apply_worktree(&repo, &wt.path, &wt.base_ref).unwrap();
        let readme = std::fs::read_to_string(repo.join("README.md")).unwrap().replace("\r\n", "\n");
        assert_eq!(readme, "base\nfrom agent\n");
        assert_eq!(std::fs::read_to_string(repo.join("new.txt")).unwrap().replace("\r\n", "\n"), "new\n");

        // Main is dirty now; a second apply is refused until committed/stashed.
        let err = apply_worktree(&repo, &wt.path, &wt.base_ref).unwrap_err();
        assert!(err.contains("main workspace has tracked"), "{err}");

        // Cleanup removes worktree + branch.
        remove_worktree(&repo, &wt.path, &wt.branch, true, true).unwrap();
        assert!(!wt.path.exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn ci_verified_merge_checks_integration_then_lands_and_commits() {
        let repo = tmp_repo("merge");
        let wt = create_worktree(&repo, "agent_m1").unwrap();
        std::fs::write(wt.path.join("README.md"), "base\nagent merge\n").unwrap();
        std::fs::write(wt.path.join("merged.txt"), "merged\n").unwrap();

        // A failing check rejects the merge and leaves the main workspace untouched.
        let bad = merge_worktree(
            &repo,
            &wt.path,
            &wt.branch,
            &wt.base_ref,
            &["git rev-parse --verify refs/heads/does-not-exist".to_string()],
            false,
            std::time::Duration::from_secs(30),
            "merge_fail1",
        )
        .unwrap_err()
        .message;
        assert!(bad.contains("CI check failed"), "{bad}");
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap().replace("\r\n", "\n"), "base\n");
        assert!(!repo.join("merged.txt").exists());
        assert!(!repo.join(".tea/worktrees/integration/merge_fail1").exists());

        // A passing check lands the patch and creates a local commit.
        let out = merge_worktree(
            &repo,
            &wt.path,
            &wt.branch,
            &wt.base_ref,
            &["git rev-parse --verify HEAD".to_string()],
            true,
            std::time::Duration::from_secs(30),
            "merge_ok1",
        )
        .unwrap();
        assert_eq!(out.checks.len(), 1);
        assert!(out.checks[0].success);
        assert!(out.committed);
        assert!(!out.base_moved);
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap().replace("\r\n", "\n"), "base\nagent merge\n");
        assert_eq!(std::fs::read_to_string(repo.join("merged.txt")).unwrap().replace("\r\n", "\n"), "merged\n");
        assert!(!repo.join(".tea/worktrees/integration/merge_ok1").exists());
        let status = git_run(&repo, &["status", "--porcelain"]).unwrap();
        assert!(status.stdout.is_empty(), "main workspace clean after commit: {}", String::from_utf8_lossy(&status.stdout));
        let log = git_run(&repo, &["log", "-1", "--pretty=%s"]).unwrap();
        assert!(String::from_utf8_lossy(&log.stdout).contains("Merge agent worktree merge_ok1"), "{}", String::from_utf8_lossy(&log.stdout));

        // User cleanup removes the worktree; safe branch delete keeps only merged branches.
        remove_worktree(&repo, &wt.path, &wt.branch, true, false).unwrap();
        assert!(!wt.path.exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn three_way_merge_combines_two_agents_same_file_and_reports_real_conflicts() {
        let repo = tmp_repo("twoway");
        let base_text = "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\n";
        std::fs::write(repo.join("README.md"), base_text).unwrap();
        assert!(git(&repo, &["add", "-A"]) && git(&repo, &["commit", "-m", "ten lines"]));

        let check = vec!["git rev-parse --verify HEAD".to_string()];
        // Agent A changes the top line; Agent B (same base) changes the bottom line.
        let wt_a = create_worktree(&repo, "agent_a").unwrap();
        let wt_b = create_worktree(&repo, "agent_b").unwrap();
        let wt_c = create_worktree(&repo, "agent_c").unwrap();
        std::fs::write(wt_a.path.join("README.md"), base_text.replacen("line1", "line1-A", 1)).unwrap();
        std::fs::write(wt_b.path.join("README.md"), base_text.replacen("line10", "line10-B", 1)).unwrap();
        std::fs::write(wt_c.path.join("README.md"), base_text.replacen("line1", "line1-C", 1)).unwrap();

        let out_a = merge_worktree(&repo, &wt_a.path, &wt_a.branch, &wt_a.base_ref, &check, true, std::time::Duration::from_secs(30), "merge_a").unwrap();
        assert!(out_a.committed && !out_a.base_moved);
        let after_a = std::fs::read_to_string(repo.join("README.md")).unwrap().replace("\r\n", "\n");
        assert!(after_a.contains("line1-A") && after_a.contains("\nline10\n"), "{after_a}");

        // B is based on the old commit, but the three-way merge combines both edits cleanly.
        let out_b = merge_worktree(&repo, &wt_b.path, &wt_b.branch, &wt_b.base_ref, &check, true, std::time::Duration::from_secs(30), "merge_b").unwrap();
        assert!(out_b.committed && out_b.base_moved, "main moved since B branched: {out_b:?}");
        let after_b = std::fs::read_to_string(repo.join("README.md")).unwrap().replace("\r\n", "\n");
        assert!(after_b.contains("line1-A") && after_b.contains("line10-B"), "both features present:\n{after_b}");
        assert!(git(&repo, &["status", "--porcelain"]));

        // C (also branched from the original base) changes the same line as A differently
        // -> real 3-way conflict, main untouched.
        let err =
            merge_worktree(&repo, &wt_c.path, &wt_c.branch, &wt_c.base_ref, &check, true, std::time::Duration::from_secs(30), "merge_c").unwrap_err().message;
        assert!(err.contains("merge conflict") && err.contains("README.md"), "{err}");
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap().replace("\r\n", "\n"), after_b, "main untouched on conflict");
        assert!(!repo.join(".tea/worktrees/integration/merge_c").exists());

        // Merged agent branches can be deleted safely (git branch -d succeeds).
        remove_worktree(&repo, &wt_a.path, &wt_a.branch, true, false).unwrap();
        remove_worktree(&repo, &wt_b.path, &wt_b.branch, true, false).unwrap();
        remove_worktree(&repo, &wt_c.path, &wt_c.branch, true, true).unwrap();
        let branches = git_run(&repo, &["branch", "--list", "tea/agent-*"]).unwrap();
        let text = String::from_utf8_lossy(&branches.stdout);
        assert!(!text.contains("agent_a") && !text.contains("agent_b"), "merged branches removed safely: {text}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// Three merges at once take turns: what lands on main is what the checks
    /// have seen, with the work of those that landed before.
    #[test]
    fn merges_at_the_same_time_only_land_what_was_checked() {
        let repo = tmp_repo("queue");
        let lines: Vec<String> = (0..30).map(|n| format!("line{n}\n")).collect();
        std::fs::write(repo.join("README.md"), lines.concat()).unwrap();
        assert!(git(&repo, &["add", "-A"]) && git(&repo, &["commit", "-m", "lines"]));
        let agents: Vec<_> = (0..3)
            .map(|n| {
                let wt = create_worktree(&repo, &format!("agent_q{n}")).unwrap();
                let mut lines = lines.clone();
                lines[n * 12] = format!("agent {n}\n");
                std::fs::write(wt.path.join("README.md"), lines.concat()).unwrap();
                wt
            })
            .collect();
        let merge = |n: usize, check: &str| {
            let wt = &agents[n];
            merge_worktree(&repo, &wt.path, &wt.branch, &wt.base_ref, &[check.to_string()], true, std::time::Duration::from_secs(60), &format!("queue{n}"))
        };
        let mut checked: Vec<String> = std::thread::scope(|scope| {
            let running: Vec<_> = (0..3).map(|n| scope.spawn(move || merge(n, "git log -1 --format=%T"))).collect();
            running.into_iter().map(|merge| merge.join().unwrap().unwrap().checks[0].output.trim().to_string()).collect()
        });
        let landed = git_run(&repo, &["log", "--first-parent", "-3", "--format=%T"]).unwrap();
        let mut landed: Vec<String> = String::from_utf8_lossy(&landed.stdout).lines().map(str::to_string).collect();
        checked.sort();
        landed.sort();
        assert_eq!(landed, checked);
        let merged = std::fs::read_to_string(repo.join("README.md")).unwrap();
        assert!((0..3).all(|n| merged.contains(&format!("agent {n}"))), "{merged}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// The user may commit while the checks of a merge are running.
    #[test]
    fn a_merge_does_not_land_on_a_commit_that_it_was_not_checked_with() {
        let repo = tmp_repo("moved");
        let wt = create_worktree(&repo, "agent_moved").unwrap();
        std::fs::write(wt.path.join("new.txt"), "new\n").unwrap();
        let check = format!("git -C \"{}\" commit --allow-empty -m meanwhile", repo.display());
        let merge = |checks: &[String]| merge_worktree(&repo, &wt.path, &wt.branch, &wt.base_ref, checks, true, std::time::Duration::from_secs(60), "moved");
        let error = merge(&[check]).unwrap_err().message;
        assert!(error.contains("new commit") && !repo.join("new.txt").exists(), "{error}");
        merge(&[]).unwrap();
        assert!(repo.join("new.txt").exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn sync_with_main_auto_merges_then_exposes_conflicts_for_resolution() {
        let repo = tmp_repo("sync");
        let base_text = "line1\nline2\nline3\nline4\nline5\n";
        std::fs::write(repo.join("README.md"), base_text).unwrap();
        assert!(git(&repo, &["add", "-A"]) && git(&repo, &["commit", "-m", "five lines"]));

        let wt_b = create_worktree(&repo, "agent_sync_b").unwrap();
        let wt_c = create_worktree(&repo, "agent_sync_c").unwrap();
        // B changes the bottom line; C changes the top line differently from what main will get.
        std::fs::write(wt_b.path.join("README.md"), base_text.replacen("line5", "line5-B", 1)).unwrap();
        std::fs::write(wt_c.path.join("README.md"), base_text.replacen("line1", "line1-C", 1)).unwrap();
        // Main advances with another agent's edit to the top line.
        std::fs::write(repo.join("README.md"), base_text.replacen("line1", "line1-main", 1)).unwrap();
        assert!(git(&repo, &["add", "-A"]) && git(&repo, &["commit", "-m", "main top edit"]));

        // Sync B: clean merge of main into B's branch, both changes present in B's worktree.
        let synced = sync_worktree_with_main(&wt_b.path, &repo, &wt_b.branch, false).unwrap();
        assert!(synced.clean && !synced.up_to_date, "{synced:?}");
        let b_text = std::fs::read_to_string(wt_b.path.join("README.md")).unwrap().replace("\r\n", "\n");
        assert!(b_text.contains("line1-main") && b_text.contains("line5-B"), "{b_text}");
        // A second sync without main moving reports up to date.
        let again = sync_worktree_with_main(&wt_b.path, &repo, &wt_b.branch, false).unwrap();
        assert!(again.clean && again.up_to_date, "{again:?}");
        // The agent's own delta excludes main's synced change.
        let mb = agent_delta_base(&wt_b.path, &repo, &wt_b.base_ref);
        assert_eq!(mb, head_commit(&repo).unwrap());
        let diff = diff_worktree(&wt_b.path, &mb).unwrap();
        let changed_lines: Vec<&str> =
            diff.lines().filter(|l| (l.starts_with('+') && !l.starts_with("+++")) || (l.starts_with('-') && !l.starts_with("---"))).collect();
        assert!(changed_lines.iter().any(|l| l.contains("line5-B")), "{diff}");
        assert!(!changed_lines.iter().any(|l| l.contains("line1-main")), "main's synced change must not be in the agent delta:\n{diff}");
        // Merging the synced branch into main lands only B's remaining delta.
        let out_b = merge_worktree(&repo, &wt_b.path, &wt_b.branch, &wt_b.base_ref, &[], true, std::time::Duration::from_secs(30), "merge_sync_b").unwrap();
        assert!(out_b.committed && out_b.base_moved);
        let main_after_b = std::fs::read_to_string(repo.join("README.md")).unwrap().replace("\r\n", "\n");
        assert!(main_after_b.contains("line1-main") && main_after_b.contains("line5-B"), "{main_after_b}");

        // Sync C: real conflict; main is untouched and the worktree carries conflict markers.
        let conflict = sync_worktree_with_main(&wt_c.path, &repo, &wt_c.branch, false).unwrap();
        assert!(!conflict.clean && !conflict.up_to_date, "{conflict:?}");
        assert_eq!(conflict.conflicts, vec!["README.md".to_string()]);
        let c_text = std::fs::read_to_string(wt_c.path.join("README.md")).unwrap();
        assert!(c_text.contains("<<<<<<<") && c_text.contains("line1-C") && c_text.contains("line1-main"), "{c_text}");
        assert!(git(&wt_c.path, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]));
        // Merging before resolving is refused, naming the conflicting file; main stays untouched.
        let err = merge_worktree(&repo, &wt_c.path, &wt_c.branch, &wt_c.base_ref, &[], true, std::time::Duration::from_secs(30), "merge_sync_c_unresolved")
            .unwrap_err()
            .message;
        assert!(err.contains("unresolved conflicts") && err.contains("README.md"), "{err}");
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap().replace("\r\n", "\n"), main_after_b);
        // diff/apply must not `git add -A` a conflicted worktree (which would silently
        // mark the conflict resolved and could commit conflict markers).
        let derr = diff_worktree(&wt_c.path, &wt_c.base_ref).unwrap_err();
        assert!(derr.contains("unresolved conflicts") && derr.contains("README.md"), "{derr}");
        let aerr = apply_worktree(&repo, &wt_c.path, &wt_c.base_ref).unwrap_err();
        assert!(aerr.contains("unresolved conflicts"), "{aerr}");
        let still = sync_worktree_with_main(&wt_c.path, &repo, &wt_c.branch, false).unwrap();
        assert!(!still.clean && still.conflicts == vec!["README.md".to_string()], "diff/apply must not stage conflicted files: {still:?}");

        // Abort restores C's pre-sync branch state (no MERGE_HEAD, no markers).
        let aborted = sync_worktree_with_main(&wt_c.path, &repo, &wt_c.branch, true).unwrap();
        assert!(aborted.clean && !aborted.up_to_date);
        assert!(!git(&wt_c.path, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]));
        let restored = std::fs::read_to_string(wt_c.path.join("README.md")).unwrap().replace("\r\n", "\n");
        assert_eq!(restored, base_text.replacen("line1", "line1-C", 1));

        // Sync again -> conflict, resolve in the worktree, `git add`, then merge commits the resolution.
        let conflict2 = sync_worktree_with_main(&wt_c.path, &repo, &wt_c.branch, false).unwrap();
        assert!(!conflict2.clean && conflict2.conflicts == vec!["README.md".to_string()]);
        let resolved = "line1-resolved\nline2\nline3\nline4\nline5-B\n";
        std::fs::write(wt_c.path.join("README.md"), resolved).unwrap();
        assert!(git(&wt_c.path, &["add", "README.md"]));
        let out_c =
            merge_worktree(&repo, &wt_c.path, &wt_c.branch, &wt_c.base_ref, &[], true, std::time::Duration::from_secs(30), "merge_sync_c_resolved").unwrap();
        assert!(out_c.committed && out_c.base_moved);
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap().replace("\r\n", "\n"), resolved);
        assert!(git(&repo, &["status", "--porcelain"]));

        // All three branches are merged into main -> safe cleanup removes them.
        remove_worktree(&repo, &wt_b.path, &wt_b.branch, true, false).unwrap();
        remove_worktree(&repo, &wt_c.path, &wt_c.branch, true, false).unwrap();
        let branches = git_run(&repo, &["branch", "--list", "tea/agent-*"]).unwrap();
        assert!(branches.stdout.is_empty(), "all merged branches safely deleted: {}", String::from_utf8_lossy(&branches.stdout));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn merge_integrates_actual_worktree_head_after_branch_switch_and_reports_unmerged_branch() {
        let repo = tmp_repo("head-switch");
        let wt = create_worktree(&repo, "agent_sw").unwrap();
        // The agent creates and switches to its own branch inside the worktree, commits C1,
        // then leaves C2 uncommitted. Merging must include both (not just the cached tea branch).
        assert!(git(&wt.path, &["checkout", "-b", "feature"]));
        std::fs::write(wt.path.join("one.txt"), "one\n").unwrap();
        assert!(git(&wt.path, &["add", "-A"]) && git(&wt.path, &["commit", "-m", "C1"]));
        std::fs::write(wt.path.join("two.txt"), "two\n").unwrap();
        let out = merge_worktree(&repo, &wt.path, &wt.branch, &wt.base_ref, &[], true, std::time::Duration::from_secs(30), "merge_sw").unwrap();
        assert!(out.committed, "{out:?}");
        assert_eq!(std::fs::read_to_string(repo.join("one.txt")).unwrap().replace("\r\n", "\n"), "one\n");
        assert_eq!(std::fs::read_to_string(repo.join("two.txt")).unwrap().replace("\r\n", "\n"), "two\n");
        assert!(git(&repo, &["status", "--porcelain"]));
        // Cleanup of the cached tea branch succeeds because it is an ancestor of main.
        assert!(remove_worktree(&repo, &wt.path, &wt.branch, true, false).unwrap(), "merged tea branch deleted");

        // A committed-but-unmerged branch is preserved by safe cleanup (returns false).
        let wt2 = create_worktree(&repo, "agent_unmerged").unwrap();
        std::fs::write(wt2.path.join("wip.txt"), "wip\n").unwrap();
        assert!(git(&wt2.path, &["add", "-A"]) && git(&wt2.path, &["commit", "-m", "wip"]));
        assert!(!remove_worktree(&repo, &wt2.path, &wt2.branch, true, false).unwrap(), "unmerged branch must be preserved");
        let branches = git_run(&repo, &["branch", "--list", wt2.branch.as_str()]).unwrap();
        assert!(String::from_utf8_lossy(&branches.stdout).contains(&wt2.branch));
        assert!(git(&repo, &["branch", "-D", &wt2.branch]));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn looking_at_a_worktree_finds_everything_and_changes_nothing() {
        let repo = tmp_repo("delta");
        let wt = create_worktree(&repo, "agent_delta").unwrap();
        std::fs::write(wt.path.join("committed.txt"), "one\n").unwrap();
        assert!(git(&wt.path, &["add", "-A"]) && git(&wt.path, &["commit", "-m", "one"]));
        std::fs::write(wt.path.join("staged.txt"), "two\n").unwrap();
        assert!(git(&wt.path, &["add", "-A"]));
        std::fs::write(wt.path.join("新文件.txt"), "three\n").unwrap();
        std::fs::remove_file(wt.path.join("README.md")).unwrap();
        std::fs::create_dir_all(wt.path.join(".tea/artifacts")).unwrap();
        std::fs::write(wt.path.join(".tea/artifacts/art_1"), "internal\n").unwrap();
        let index = wt.path.join(String::from_utf8_lossy(&git_run(&wt.path, &["rev-parse", "--git-path", "index"]).unwrap().stdout).trim());
        let before = std::fs::read(&index).unwrap();

        // The agent may be staging files at this very moment.
        let lock = index.with_extension("lock");
        std::fs::write(&lock, "").unwrap();
        let diff = diff_worktree(&wt.path, &wt.base_ref).unwrap();
        std::fs::remove_file(&lock).unwrap();
        for file in ["committed.txt", "staged.txt", "新文件.txt", "README.md"] {
            assert!(diff.contains(&format!("diff --git a/{file}")), "{file} is missing:\n{diff}");
        }
        assert!(!diff.contains(".tea/"), "{diff}");
        assert_eq!(std::fs::read(&index).unwrap(), before, "the agent's index is its own");
        let left = std::fs::read_dir(index.parent().unwrap()).unwrap().flatten().filter(|f| f.file_name().to_string_lossy().contains("tea-index")).count();
        assert_eq!(left, 0);

        apply_worktree(&repo, &wt.path, &wt.base_ref).unwrap();
        assert!(repo.join("committed.txt").is_file() && repo.join("staged.txt").is_file() && repo.join("新文件.txt").is_file());
        assert!(!repo.join("README.md").exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn the_delta_starts_where_the_agent_did() {
        let repo = tmp_repo("delta-base");
        assert!(git(&repo, &["checkout", "-q", "-b", "feature"]));
        std::fs::write(repo.join("feature.txt"), "not the agent's\n").unwrap();
        assert!(git(&repo, &["add", "-A"]) && git(&repo, &["commit", "-m", "feature"]));
        let wt = create_worktree(&repo, "agent_base").unwrap();
        std::fs::write(wt.path.join("agent.txt"), "agent\n").unwrap();
        // The user goes back to the main branch, which does not have the feature.
        assert!(git(&repo, &["checkout", "-q", "-"]));
        let base = agent_delta_base(&wt.path, &repo, &wt.base_ref);
        assert_eq!(base, wt.base_ref);
        let diff = diff_worktree(&wt.path, &base).unwrap();
        assert!(diff.contains("agent.txt") && !diff.contains("feature.txt"), "{diff}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn commits_on_no_branch_are_not_thrown_away() {
        let repo = tmp_repo("detached");
        let wt = create_worktree(&repo, "agent_detached").unwrap();
        assert!(git(&wt.path, &["checkout", "-q", "--detach"]));
        std::fs::write(wt.path.join("work.txt"), "work\n").unwrap();
        assert!(git(&wt.path, &["add", "-A"]) && git(&wt.path, &["commit", "-m", "work"]));
        assert_eq!(commits_only_here(&repo, &wt.path, &wt.branch).unwrap(), 1);
        let err = remove_worktree(&repo, &wt.path, &wt.branch, false, false).unwrap_err();
        assert!(err.contains("1 commit(s) that are on no branch"), "{err}");
        assert!(wt.path.is_dir());

        assert!(git(&wt.path, &["branch", "rescued"]));
        assert_eq!(commits_only_here(&repo, &wt.path, &wt.branch).unwrap(), 0);
        assert!(remove_worktree(&repo, &wt.path, &wt.branch, false, false).unwrap());
        assert_eq!(commits_only_here(&repo, &wt.path, &wt.branch).unwrap(), 0, "nothing is there any more");
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// A build tool keeps running after its shell is gone, and holds the output open.
    #[test]
    #[cfg(unix)]
    fn a_check_that_hangs_is_stopped_and_says_how_far_it_got() {
        let started = std::time::Instant::now();
        let outcome = run_check(&std::env::temp_dir(), "echo compiling; sleep 60 & wait", std::time::Duration::from_secs(1));
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
        assert!(!outcome.success);
        assert_eq!(outcome.output, "timed out after 1s\ncompiling");
    }

    #[test]
    fn a_failed_check_shows_how_it_ended() {
        let print = if cfg!(windows) {
            "(for /L %i in (1,1,3000) do @echo passed %i) & echo FAILED here & exit 1"
        } else {
            "seq -f 'passed %.0f' 3000; echo FAILED here; exit 1"
        };
        let outcome = run_check(&std::env::temp_dir(), print, std::time::Duration::from_secs(60));
        assert!(!outcome.success);
        assert!(outcome.output.starts_with("passed 1") && outcome.output.ends_with("FAILED here"), "{}", outcome.output);
        assert!(outcome.output.chars().count() < 12_100);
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
