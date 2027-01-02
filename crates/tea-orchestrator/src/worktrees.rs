//! Isolated tasks: the worktree that a task works in, what it holds in the end,
//! and how that gets into the main workspace.

use super::*;
use std::time::{Duration, Instant};
use tea_agents::worktree;
use tea_workspace::text_file::diff_text;

/// How much of a diff is shown for review.
const MAX_DIFF_BYTES: usize = 200_000;
/// How long `cleanup` waits for an agent that it has stopped.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

impl TaskWorktree {
    /// Create the worktree of a new task from the current commit.
    pub(crate) fn create(workspace: &Path, task_id: &str) -> Result<Self, String> {
        let repo = worktree::repo_root(workspace).ok_or("workspace is not inside a git repository")?;
        let folder = worktree::folder_in_repo(workspace)?;
        let parent = workspace.join(".tea").join("worktrees");
        let created = worktree::create_worktree_in(repo, &parent, task_id, &format!("{WORKTREE_BRANCH_PREFIX}{task_id}"))?;
        let created = Self { path: created.path.to_string_lossy().into_owned(), branch: created.branch, base_ref: Some(created.base_ref), folder };
        // Git knows no empty folders.
        std::fs::create_dir_all(created.workdir()).map_err(|e| format!("create {}: {e}", created.workdir().display()))?;
        Ok(created)
    }

    /// The folder that the task works in: the counterpart of the workspace.
    pub fn workdir(&self) -> PathBuf {
        let path = PathBuf::from(&self.path);
        if self.folder.is_empty() {
            path
        } else {
            path.join(&self.folder)
        }
    }

    /// Where the work of the task begins.
    fn base(&self, repo: &Path) -> String {
        worktree::agent_delta_base(Path::new(&self.path), repo, self.base_ref.as_deref().unwrap_or(""))
    }

    /// Undo `create`.
    pub(crate) fn discard(&self, workspace: &Path) {
        let _ = worktree::remove_worktree(workspace, Path::new(&self.path), &self.branch, true, true);
    }
}

impl Orchestrator {
    /// Remove the git worktree created for an isolated task and optionally
    /// delete its branch. Refuses active tasks unless `force` (which cancels
    /// first and waits for the worker to stop), and refuses to lose
    /// uncommitted files or commits unless `force`.
    pub fn cleanup(&self, task_id: &str, force: bool, delete_branch: bool) -> Result<Task, String> {
        let task = self.get_task(task_id)?;
        let Some(wt) = task.worktree.clone() else {
            return Err("task has no worktree to clean up".into());
        };
        if matches!(task.status, TaskStatus::Running | TaskStatus::WaitingApproval) || self.inner.has_worker(&task) {
            if !force {
                return Err(format!("task is {:?}; pass force to cancel it and clean up the worktree", task.status));
            }
            let _ = self.cancel(task_id);
            let asked = Instant::now();
            while self.inner.has_worker(&self.get_task(task_id)?) {
                if asked.elapsed() > STOP_TIMEOUT {
                    return Err("the agent of this task has not stopped yet; try again in a moment".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let repo = worktree::repo_root(&self.inner.workspace).ok_or("the workspace is not in a git repository any more")?;
        let path = Path::new(&wt.path);
        let branch = if delete_branch { wt.branch.as_str() } else { "" };
        if !force {
            let lost = worktree::commits_only_here(&repo, path, branch)?;
            if lost > 0 {
                return Err(format!(
                    "{lost} commit(s) of this task are in no other branch and would be lost; merge them or use force{}",
                    if delete_branch { ", or keep the branch" } else { "" }
                ));
            }
        }
        worktree::remove_worktree(&repo, path, branch, force, true).map_err(|e| format!("{e}\n`te task diff {task_id}` shows what the task has changed"))?;
        self.inner.update_task(task_id, |t| t.worktree = None).ok_or_else(|| format!("task not found after cleanup: {task_id}"))
    }

    /// What an isolated task has changed since it started, new files and
    /// commits included. A task without a worktree shares the workspace with
    /// everybody else: that is `git diff HEAD`. Capped at ~200 KB.
    pub fn task_diff(&self, task_id: &str) -> Result<String, String> {
        let task = self.get_task(task_id)?;
        let workspace = &self.inner.workspace;
        let diff = match &task.worktree {
            Some(wt) if !Path::new(&wt.path).is_dir() => return Err(format!("diff directory does not exist: {}", wt.path)),
            Some(wt) => worktree::worktree_delta(Path::new(&wt.path), &wt.base(workspace), &[])?,
            None => worktree::tracked_diff(workspace)?,
        };
        let mut text = diff_text(&diff);
        if text.len() > MAX_DIFF_BYTES {
            let mut cut = MAX_DIFF_BYTES;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push_str("\n[... diff truncated ...]\n");
        }
        Ok(text)
    }

    /// Apply everything that an isolated task has changed (new and binary
    /// files and commits included) to the main workspace as an unstaged patch.
    ///
    /// The main workspace must have no staged or unstaged tracked changes. The
    /// patch is checked before application, so a conflict leaves both sides
    /// untouched. The worktree and branch remain available for review/cleanup.
    pub fn apply(&self, task_id: &str) -> Result<Task, String> {
        let task = self.get_task(task_id)?;
        let Some(wt) = &task.worktree else {
            return Err("task has no isolated worktree to apply".into());
        };
        if self.inner.has_worker(&task) {
            return Err("task worker is still active; wait for completion or pause/cancel it first".into());
        }
        let repo = worktree::repo_root(&self.inner.workspace).ok_or("the workspace is not in a git repository any more")?;
        worktree::apply_worktree(&repo, Path::new(&wt.path), &wt.base(&repo))?;
        Ok(task)
    }
}
