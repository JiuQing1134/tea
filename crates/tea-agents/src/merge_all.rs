//! Merging the work of all agents of a repository, one after the other. What
//! conflicts with the work of others goes back to the agent that wrote it.

use crate::hub::{normalize_scope, Hub};
use crate::types::SendOutcome;
use crate::worktree::{self, MergeFailure, MergeOutcome};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

/// A file that several agents have changed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Overlap {
    pub path: String,
    pub agents: Vec<String>,
}

/// What a merge of all agents would do.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MergePlan {
    pub repo: String,
    /// Agents with work to merge, the one that started first at the front.
    pub agents: Vec<String>,
    /// Agents that are left out.
    pub skipped: Vec<MergeReport>,
    pub overlaps: Vec<Overlap>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MergeReport {
    pub agent: String,
    #[serde(flatten)]
    pub result: MergeResult,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum MergeResult {
    Merged {
        merge: MergeOutcome,
    },
    /// The work of this agent is not on main.
    Conflict {
        files: Vec<String>,
        /// The conflict is marked in the files of the agent's worktree.
        in_worktree: bool,
        /// The agent was asked to resolve it.
        sent: Option<Box<SendOutcome>>,
        /// Why it could not be asked.
        error: Option<String>,
    },
    Failed {
        error: String,
    },
    Skipped {
        reason: String,
    },
}

impl MergeResult {
    /// Whether somebody has to do something before this work can be merged.
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Conflict { .. } | Self::Failed { .. })
    }
}

fn please_resolve(files: &[String]) -> String {
    format!(
        "Your work conflicts with changes that are on the main branch by now, for example from other agents. Main has been merged into your worktree, and there are conflict markers in: {}. Resolve them so that both your work and the changes from main are kept, and check that the project still works. Then stage the resolved files with `git add`. Do not abort the merge and do not drop the changes from main.",
        files.join(", ")
    )
}

impl Hub {
    /// Which agents have work for the repository at `repo`, and which files
    /// more than one of them has changed.
    pub fn merge_plan(&self, repo: &Path) -> MergePlan {
        let scope = normalize_scope(repo);
        let mut worktrees: Vec<_> = self.worktrees().iter().filter(|(_, wt)| normalize_scope(Path::new(&wt.repo_root)) == scope).collect();
        worktrees.sort_by_key(|(key, wt)| (wt.created_at, key.to_string()));
        let mut plan = MergePlan { repo: repo.to_string_lossy().into_owned(), agents: Vec::new(), skipped: Vec::new(), overlaps: Vec::new() };
        let mut changed_by: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (key, wt) in worktrees {
            let path = Path::new(&wt.path);
            let unresolved = worktree::unmerged_paths(path);
            let changed = worktree::own_changes(path, Path::new(&wt.repo_root), &wt.base_ref);
            let agent = self.agents().iter().find(|agent| agent.key == *key);
            let reason = match agent {
                _ if !path.is_dir() => Some("its worktree is gone".to_string()),
                None => Some("its session was not found".to_string()),
                Some(agent) if agent.status.is_occupied() => Some("it is still working".to_string()),
                Some(_) if !unresolved.is_empty() => Some(format!(
                    "it has unresolved conflicts in {}; resolve them and stage the files with `git add`, or run `te agents sync {key} --abort`",
                    unresolved.join(", ")
                )),
                Some(_) if changed.is_empty() => Some("it has nothing to merge".to_string()),
                Some(_) => None,
            };
            for file in changed {
                changed_by.entry(file).or_default().push(key.clone());
            }
            match reason {
                Some(reason) => plan.skipped.push(MergeReport { agent: key.clone(), result: MergeResult::Skipped { reason } }),
                None => plan.agents.push(key.clone()),
            }
        }
        plan.overlaps = changed_by.into_iter().filter(|(_, agents)| agents.len() > 1).map(|(path, agents)| Overlap { path, agents }).collect();
        plan
    }

    /// Merge the agents of `plan`, each on top of those before it. A conflict or a
    /// failed check stops only the agent that it is about. With `hand_back`, main
    /// is merged into the worktree of an agent with a conflict, and the agent is
    /// asked to resolve it. That comes last, so that it gets to see all the others' work.
    pub fn merge_all(
        &mut self,
        plan: &MergePlan,
        checks: &[String],
        timeout_secs: u64,
        hand_back: bool,
        on_result: &mut dyn FnMut(&MergeReport),
    ) -> Result<Vec<MergeReport>, String> {
        worktree::main_is_clean(Path::new(&plan.repo))?;
        let mut reports = Vec::new();
        let mut report = |agent: &str, result: MergeResult| {
            let report = MergeReport { agent: agent.to_string(), result };
            on_result(&report);
            reports.push(report);
        };
        let mut conflicts = Vec::new();
        for key in &plan.agents {
            // Checks take a while, and the agent may be at work again.
            self.refresh();
            match self.merge_one(key, checks, true, timeout_secs) {
                Ok(merge) => report(key, MergeResult::Merged { merge }),
                Err(failure) if failure.conflicts.is_empty() => report(key, MergeResult::Failed { error: failure.message }),
                Err(failure) => conflicts.push((key, failure.conflicts)),
            }
        }
        for (key, files) in conflicts {
            let result = if hand_back {
                self.hand_back(key, checks, timeout_secs).unwrap_or_else(|failure| MergeResult::Failed { error: failure.message })
            } else {
                MergeResult::Conflict { files, in_worktree: false, sent: None, error: None }
            };
            report(key, result);
        }
        Ok(reports)
    }

    fn hand_back(&mut self, key: &str, checks: &[String], timeout_secs: u64) -> Result<MergeResult, MergeFailure> {
        self.refresh();
        let synced = self.agent_sync(key, false)?;
        if synced.clean {
            // The others have landed something in the meantime that settles it.
            return Ok(MergeResult::Merged { merge: self.merge_one(key, checks, true, timeout_secs)? });
        }
        let files = synced.conflicts;
        let (sent, error) = match self.send(key, &please_resolve(&files), false) {
            Ok(sent) => (Some(Box::new(sent)), None),
            Err(error) => (None, Some(error)),
        };
        Ok(MergeResult::Conflict { files, in_worktree: true, sent, error })
    }
}
