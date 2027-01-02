//! Property tests for worktree merge/sync safety (BUG-067, BUG-068, BUG-069, BUG-071).
//!
//! These properties drive the real git-backed worktree helpers over tiny generated
//! repositories (1–2 commits, skipped gracefully when `git` is unavailable):
//!
//! - BUG-067: in a conflicted worktree, `diff_worktree` / `apply_worktree` refuse without
//!   touching the index (unmerged stages remain, no conflict markers get staged).
//! - BUG-068: `merge_worktree` integrates the worktree's ACTUAL HEAD (new branch, detached
//!   HEAD, branch commit or uncommitted work), reports `base_moved`, and safe cleanup
//!   never deletes a branch with unmerged commits.
//! - BUG-069: sync refuses while the agent is busy without touching the worktree; sync
//!   over a resolved-but-uncommitted merge never reports `clean: true`.
//! - BUG-071: failing checks leave main, the worktree and the agent branch untouched and
//!   remove the temporary integration worktree.

use proptest::prelude::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tea_agents::types::WorktreeInfo;
use tea_agents::worktree::{apply_worktree, create_worktree, diff_worktree, merge_worktree, remove_worktree, sync_worktree_with_main};
use tea_agents::{AgentPaths, Hub};

/// Real-git properties: a couple of cases (each case spawns ~10-25 tiny git processes, which
/// is slow on Windows/shared CI machines). Shrinking is disabled because every shrink
/// attempt would replay the whole git scenario.
fn prop_cfg_git() -> ProptestConfig {
    ProptestConfig { cases: 2, max_shrink_iters: 0, max_shrink_time: 0, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-agents-props-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn git_available() -> bool {
    std::process::Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn git_output(dir: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new("git").arg("-C").arg(dir).args(args).output().expect("run git")
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    git_output(dir, args).status.success()
}

fn git_stdout(dir: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(dir, args).stdout).trim().to_string()
}

fn head(dir: &Path) -> String {
    git_stdout(dir, &["rev-parse", "HEAD"])
}

fn ref_exists(dir: &Path, name: &str) -> bool {
    git_ok(dir, &["rev-parse", "-q", "--verify", name])
}

fn unmerged_entries(dir: &Path) -> String {
    git_stdout(dir, &["ls-files", "-u"])
}

fn read_norm(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display())).replace("\r\n", "\n")
}

/// Tiny repo with one committed file; local identity + no CRLF translation so generated
/// bytes stay exactly as written regardless of the host's global git config.
fn init_repo(dir: &Path, file: &str, content: &str) {
    std::fs::create_dir_all(dir).unwrap();
    assert!(git_ok(dir, &["init", "-q"]), "git init failed (is git available?)");
    let _ = git_ok(dir, &["config", "user.email", "tea-props@test.local"]);
    let _ = git_ok(dir, &["config", "user.name", "Tea Props"]);
    let _ = git_ok(dir, &["config", "core.autocrlf", "false"]);
    let _ = git_ok(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join(file), content).unwrap();
    assert!(git_ok(dir, &["add", "-A"]));
    assert!(git_ok(dir, &["commit", "-q", "-m", "init"]));
}

fn commit_all(dir: &Path, message: &str) {
    assert!(git_ok(dir, &["add", "-A"]));
    let out = git_output(dir, &["commit", "-q", "-m", message]);
    assert!(out.status.success(), "git commit failed: {}", String::from_utf8_lossy(&out.stderr));
}

/// Tea session event log with an optional open turn (`turn/started` without `turn/ended`
/// makes the hub report the agent as `Working`, i.e. busy).
fn write_tea_session(tea_home: &Path, session: &str, workspace: &Path, busy: bool) {
    let dir = tea_home.join("projects").join("props").join("sessions").join(session);
    std::fs::create_dir_all(&dir).unwrap();
    let mut lines: Vec<Value> = vec![
        json!({"seq": 1, "type": "session/created", "data": {"cwd": workspace.display().to_string(), "model": "mock", "provider": "mock"}}),
        json!({"seq": 2, "type": "message/user", "data": {"content": "work on the feature"}}),
        json!({"seq": 3, "type": "turn/started", "data": {"input": "work on the feature"}}),
    ];
    if !busy {
        lines.push(json!({"seq": 4, "type": "turn/ended", "data": {"text": "done"}}));
    }
    let body = lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n") + "\n";
    std::fs::write(dir.join("events.jsonl"), body).unwrap();
}

proptest! {
    #![proptest_config(prop_cfg_git())]

    /// BUG-067 + BUG-069: when main's new commit and the agent's commit touch the same
    /// line of a file, `sync_worktree_with_main` leaves conflict markers + unmerged
    /// stages; `diff_worktree` and `apply_worktree` must return Err without `git add -A`
    /// (unmerged entries remain, main untouched). When they touch different lines the sync
    /// merges cleanly and diff succeeds. After resolving + `git add` (still uncommitted),
    /// sync must NOT report clean, diff/apply stay refused while MERGE_HEAD exists, and
    /// `merge_worktree` commits the resolution and lands it on main.
    #[test]
    fn prop_bug_067_069_sync_conflict_blocks_diff_apply_and_staged_sync_is_not_clean(
        n_lines in 4usize..=6,
        agent_pick in 0usize..6,
        distinct in any::<bool>(),
        pick in 0usize..6,
        word in "[a-z]{2,8}",
    ) {
        if !git_available() {
            return Ok(());
        }
        let i_agent = agent_pick % n_lines;
        // `distinct`: change a line separated by at least one untouched line (clean merge in
        // git); otherwise change the same or an adjacent line (conflict in git).
        let i_main = if distinct {
            let candidates: Vec<usize> = (0..n_lines).filter(|m| m.abs_diff(i_agent) >= 2).collect();
            candidates[pick % candidates.len()]
        } else {
            let candidates: Vec<usize> = (0..n_lines).filter(|m| m.abs_diff(i_agent) <= 1).collect();
            candidates[pick % candidates.len()]
        };
        let base: Vec<String> = (0..n_lines).map(|i| format!("line{i}-{word}")).collect();
        let base_text = format!("{}\n", base.join("\n"));

        let d = TempDir::new("conflict");
        let repo = d.path().join("repo");
        init_repo(&repo, "note.txt", &base_text);

        let wt = create_worktree(&repo, "agent_c").expect("create worktree");
        // The agent commits a change to line `i_agent` on its branch.
        let mut agent_lines = base.clone();
        agent_lines[i_agent] = format!("agent-{i_agent}-{word}");
        let agent_text = format!("{}\n", agent_lines.join("\n"));
        std::fs::write(wt.path.join("note.txt"), &agent_text).unwrap();
        commit_all(&wt.path, "agent edit");
        // Main advances with a change to line `i_main`.
        let mut main_lines = base.clone();
        main_lines[i_main] = format!("main-{i_main}-{word}");
        let main_text = format!("{}\n", main_lines.join("\n"));
        std::fs::write(repo.join("note.txt"), &main_text).unwrap();
        commit_all(&repo, "main edit");
        let main_head = head(&repo);

        let synced = sync_worktree_with_main(&wt.path, &repo, &wt.branch, false).expect("sync returns an outcome");

        // Git's line-based three-way merge combines changes separated by at least one
        // unchanged line; same-line and adjacent-line edits are conflicts.
        if distinct {
            // Non-overlapping edits: clean three-way merge, both changes present.
            prop_assert!(synced.clean && !synced.up_to_date, "different lines must merge cleanly: {:?}", synced);
            prop_assert!(synced.conflicts.is_empty());
            let merged = read_norm(&wt.path.join("note.txt"));
            prop_assert!(merged.contains(&format!("agent-{i_agent}-{word}")), "{}", merged);
            prop_assert!(merged.contains(&format!("main-{i_main}-{word}")), "{}", merged);
            // No merge in progress: diff works and reports both changes against the base.
            let diff = diff_worktree(&wt.path, &wt.base_ref).expect("diff after a clean sync must succeed");
            prop_assert!(diff.contains(&format!("+agent-{i_agent}-{word}")), "{}", diff);
            prop_assert!(diff.contains(&format!("+main-{i_main}-{word}")), "{}", diff);
            let _ = remove_worktree(&repo, &wt.path, &wt.branch, true, true);
            return Ok(());
        }

        // Same-line or adjacent-line edits: a real conflict is left in the worktree.
        prop_assert!(!synced.clean, "same-line edits must conflict: {:?}", synced);
        prop_assert_eq!(synced.conflicts.clone(), vec!["note.txt".to_string()]);
        prop_assert_eq!(head(&repo), main_head.clone(), "main must not move on a sync conflict");
        let conflicted = read_norm(&wt.path.join("note.txt"));
        prop_assert!(conflicted.contains("<<<<<<<") && conflicted.contains(">>>>>>>"), "{}", conflicted);
        prop_assert!(!unmerged_entries(&wt.path).is_empty(), "worktree must have unmerged index stages");

        // BUG-067: diff/apply refuse in the conflict state and keep the unmerged stages.
        let derr = diff_worktree(&wt.path, &wt.base_ref).expect_err("diff must refuse a conflicted worktree");
        prop_assert!(derr.contains("unresolved conflicts") && derr.contains("note.txt"), "{}", derr);
        let aerr = apply_worktree(&repo, &wt.path, &wt.base_ref).expect_err("apply must refuse a conflicted worktree");
        prop_assert!(aerr.contains("unresolved conflicts") && aerr.contains("note.txt"), "{}", aerr);
        prop_assert!(!unmerged_entries(&wt.path).is_empty(), "diff/apply must not stage conflict markers as resolved");
        prop_assert_eq!(head(&repo), main_head.clone(), "main untouched by refused apply");
        prop_assert!(!repo.join("note.txt").exists() || read_norm(&repo.join("note.txt")) == main_text, "main file untouched");
        // A second sync still reports the unresolved conflict (nothing was silently staged).
        let still = sync_worktree_with_main(&wt.path, &repo, &wt.branch, false).expect("second sync outcome");
        prop_assert!(!still.clean && still.conflicts == vec!["note.txt".to_string()], "{:?}", still);

        // Abort restores the agent's own pre-sync branch state.
        let aborted = sync_worktree_with_main(&wt.path, &repo, &wt.branch, true).expect("abort sync");
        prop_assert!(aborted.clean && !aborted.up_to_date, "{:?}", aborted);
        prop_assert!(!ref_exists(&wt.path, "MERGE_HEAD"), "abort must clear MERGE_HEAD");
        prop_assert_eq!(read_norm(&wt.path.join("note.txt")), agent_text.clone(), "abort restores the agent's version");

        // Conflict again, resolve it in the worktree and stage the resolution (uncommitted).
        let again = sync_worktree_with_main(&wt.path, &repo, &wt.branch, false).expect("re-sync conflict");
        prop_assert!(!again.clean && again.conflicts == vec!["note.txt".to_string()], "{:?}", again);
        let resolved = format!("resolved-{word}\n");
        std::fs::write(wt.path.join("note.txt"), &resolved).unwrap();
        prop_assert!(git_ok(&wt.path, &["add", "note.txt"]), "stage resolution");
        prop_assert!(unmerged_entries(&wt.path).is_empty(), "staging clears the unmerged stages");

        // BUG-069: resolved-but-uncommitted is NOT clean: it advises `merge`, and diff/apply
        // still refuse because the merge is in progress (MERGE_HEAD).
        let staged = sync_worktree_with_main(&wt.path, &repo, &wt.branch, false).expect("sync over staged resolution");
        prop_assert!(!staged.clean, "resolved-but-uncommitted sync must not report clean: {:?}", staged);
        prop_assert!(staged.conflicts.is_empty(), "all conflicts are staged: {:?}", staged);
        prop_assert!(staged.message.to_lowercase().contains("merge") && staged.message.contains("staged"), "{}", staged.message);
        prop_assert!(diff_worktree(&wt.path, &wt.base_ref).is_err(), "diff must refuse while a sync merge is in progress");
        prop_assert!(apply_worktree(&repo, &wt.path, &wt.base_ref).is_err(), "apply must refuse while a sync merge is in progress");
        prop_assert_eq!(head(&repo), main_head.clone(), "main untouched before merge");

        // Merge commits the staged resolution and lands it on main.
        let out = merge_worktree(&repo, &wt.path, &wt.branch, &wt.base_ref, &[], true, Duration::from_secs(30), "merge_resolved").expect("merge must succeed after resolving");
        prop_assert!(out.committed, "{:?}", out);
        prop_assert_eq!(read_norm(&repo.join("note.txt")), resolved.clone(), "resolved content lands on main");
        prop_assert!(git_stdout(&repo, &["status", "--porcelain"]).is_empty(), "main clean after merge commit");
        let _ = remove_worktree(&repo, &wt.path, &wt.branch, true, false);
    }

    /// BUG-068: `merge_worktree` integrates the worktree's actual HEAD commit — a commit on
    /// a new branch, a detached HEAD or the tea branch, or uncommitted work — and reports
    /// `base_moved` iff main advanced since the worktree was created; cleanup deletes the
    /// merged tea branch safely.
    #[test]
    fn prop_bug_068_merge_integrates_actual_worktree_head(
        mode in 0u8..3,
        committed in any::<bool>(),
        advance_main in any::<bool>(),
        word in "[a-z][a-z0-9]{1,7}",
    ) {
        if !git_available() {
            return Ok(());
        }
        let d = TempDir::new("merge_head");
        let repo = d.path().join("repo");
        init_repo(&repo, "note.txt", "base\n");
        let wt = create_worktree(&repo, "agent_m").expect("create worktree");

        if advance_main {
            std::fs::write(repo.join("main-advance.txt"), "main\n").unwrap();
            commit_all(&repo, "main advance");
        }
        // The agent may commit on the tea branch, on a brand-new branch, or on a detached
        // HEAD; or leave its change uncommitted.
        let branch_name = format!("feature-{word}");
        match mode {
            0 => {}
            1 => prop_assert!(git_ok(&wt.path, &["checkout", "-q", "-b", &branch_name]), "checkout new branch"),
            _ => prop_assert!(git_ok(&wt.path, &["checkout", "-q", "--detach"]), "detach HEAD"),
        }
        let file = format!("new-{word}.txt");
        let content = format!("agent-{word}\n");
        std::fs::write(wt.path.join(&file), &content).unwrap();
        if committed {
            commit_all(&wt.path, &format!("agent commit {word}"));
        }
        let main_before = head(&repo);

        let outcome = merge_worktree(&repo, &wt.path, &wt.branch, &wt.base_ref, &[], true, Duration::from_secs(30), "merge_prop")
            .expect("merge must integrate the worktree's actual HEAD");
        prop_assert!(outcome.committed, "{:?}", outcome);
        prop_assert_eq!(outcome.base_moved, advance_main, "base_moved must reflect whether main moved (mode {}, committed {})", mode, committed);
        prop_assert_eq!(read_norm(&repo.join(&file)), content.clone(), "agent change must land in main (mode {}, committed {})", mode, committed);
        if advance_main {
            prop_assert_eq!(read_norm(&repo.join("main-advance.txt")), "main\n", "main's own commit must be preserved");
        }
        prop_assert_ne!(head(&repo), main_before, "main HEAD must advance with the merge commit");
        prop_assert!(git_stdout(&repo, &["status", "--porcelain"]).is_empty(), "main must be clean after a committed merge: {}", git_stdout(&repo, &["status", "--porcelain"]));

        // The tea branch is an ancestor of main in every mode -> safe delete succeeds and reports true.
        let deleted = remove_worktree(&repo, &wt.path, &wt.branch, true, false).expect("remove worktree");
        prop_assert!(deleted, "merged tea branch must be deleted by safe cleanup (mode {}, committed {})", mode, committed);
        prop_assert!(!wt.path.exists(), "worktree directory removed");
        prop_assert!(!ref_exists(&repo, &format!("refs/heads/{}", wt.branch)), "merged branch ref gone");
    }

    /// BUG-068: safe cleanup (`force_branch_delete = false`) never deletes a branch with
    /// unmerged commits: it removes the worktree, keeps the branch and reports `false`.
    #[test]
    fn prop_bug_068_unmerged_branch_is_preserved_on_cleanup(word in "[a-z][a-z0-9]{1,7}") {
        if !git_available() {
            return Ok(());
        }
        let d = TempDir::new("unmerged_branch");
        let repo = d.path().join("repo");
        init_repo(&repo, "note.txt", "base\n");
        let wt = create_worktree(&repo, "agent_u").expect("create worktree");
        std::fs::write(wt.path.join(format!("wip-{word}.txt")), format!("wip-{word}\n")).unwrap();
        commit_all(&wt.path, "wip");
        let branch_ref = format!("refs/heads/{}", wt.branch);
        let tip = git_stdout(&repo, &["rev-parse", &branch_ref]);
        prop_assert!(!tip.is_empty());

        let deleted = remove_worktree(&repo, &wt.path, &wt.branch, true, false).expect("remove worktree");
        prop_assert!(!deleted, "a branch with unmerged commits must be preserved, not deleted");
        prop_assert!(!wt.path.exists(), "the worktree directory itself is removed");
        prop_assert!(ref_exists(&repo, &branch_ref), "unmerged branch must still exist");
        prop_assert_eq!(git_stdout(&repo, &["rev-parse", &branch_ref]), tip, "unmerged branch must keep its tip commit");
        // Explicit force is the only way to drop it.
        prop_assert!(git_ok(&repo, &["branch", "-D", &wt.branch]));
        prop_assert!(!ref_exists(&repo, &branch_ref));
    }

    /// BUG-071: `merge_worktree` runs every check in a temporary integration worktree. All
    /// checks passing lands and commits the change; ANY failing check refuses the merge,
    /// leaves main HEAD/content untouched and clean, keeps the agent worktree content and
    /// its branch, and removes the temporary integration worktree.
    #[test]
    fn prop_bug_071_merge_checks_decide_landing_and_failures_leave_everything_untouched(
        word in "[a-z][a-z0-9]{1,7}",
        check_results in prop::collection::vec(any::<bool>(), 1..=3),
    ) {
        if !git_available() {
            return Ok(());
        }
        let d = TempDir::new("checks");
        let repo = d.path().join("repo");
        init_repo(&repo, "note.txt", "base\n");
        let wt = create_worktree(&repo, "agent_k").expect("create worktree");
        let file = format!("out-{word}.txt");
        let content = format!("agent-{word}\n");
        std::fs::write(wt.path.join(&file), &content).unwrap();

        let checks: Vec<String> = check_results
            .iter()
            .enumerate()
            .map(|(i, pass)| {
                if *pass {
                    "git rev-parse --verify HEAD".to_string()
                } else {
                    format!("git rev-parse --verify refs/heads/no-such-branch-{word}-{i}")
                }
            })
            .collect();
        let all_pass = check_results.iter().all(|p| *p);
        let main_before = head(&repo);
        let main_note_before = read_norm(&repo.join("note.txt"));

        let result = merge_worktree(&repo, &wt.path, &wt.branch, &wt.base_ref, &checks, true, Duration::from_secs(30), "merge_071");
        if all_pass {
            let out = result.expect("all checks pass -> merge lands");
            prop_assert!(out.committed);
            prop_assert_eq!(out.checks.len(), checks.len());
            prop_assert!(out.checks.iter().all(|c| c.success), "{:?}", out.checks);
            prop_assert_eq!(read_norm(&repo.join(&file)), content.clone(), "verified change lands on main");
            prop_assert_ne!(head(&repo), main_before, "main HEAD advances");
            prop_assert_eq!(read_norm(&repo.join("note.txt")), main_note_before.clone(), "main's own files are kept");
            prop_assert!(!repo.join(".tea/worktrees/integration/merge_071").exists(), "integration worktree cleaned up");
        } else {
            let err = result.expect_err("a failing check must refuse the merge").message;
            prop_assert!(err.contains("CI check failed"), "{}", err);
            prop_assert_eq!(head(&repo), main_before.clone(), "main HEAD must be unchanged when a check fails");
            prop_assert!(!repo.join(&file).exists(), "no agent file may land on main when a check fails");
            prop_assert_eq!(read_norm(&repo.join("note.txt")), main_note_before.clone(), "main files untouched");
            prop_assert!(git_stdout(&repo, &["status", "--porcelain"]).is_empty(), "main stays clean: {}", git_stdout(&repo, &["status", "--porcelain"]));
            prop_assert_eq!(read_norm(&wt.path.join(&file)), content.clone(), "agent worktree content preserved");
            prop_assert!(ref_exists(&repo, &format!("refs/heads/{}", wt.branch)), "agent branch preserved");
            prop_assert!(!repo.join(".tea/worktrees/integration/merge_071").exists(), "temporary integration worktree removed after failure");
        }
        let _ = remove_worktree(&repo, &wt.path, &wt.branch, true, true);
    }

    /// BUG-069: `Hub::agent_sync` refuses while the agent is busy (`Working`) without
    /// touching the worktree; once the turn ends (idle) the same sync merges main into the
    /// agent branch cleanly (or reports up-to-date when main did not move).
    #[test]
    fn prop_bug_069_agent_sync_refuses_busy_agent_without_touching_worktree(
        busy in any::<bool>(),
        advance_main in any::<bool>(),
    ) {
        if !git_available() {
            return Ok(());
        }
        let d = TempDir::new("sync_busy");
        let root = d.path();
        let repo = root.join("repo");
        init_repo(&repo, "note.txt", "base\n");
        let wt = create_worktree(&repo, "agent_s").expect("create worktree");
        // Uncommitted agent work in the worktree.
        std::fs::write(wt.path.join("agent.txt"), "agent\n").unwrap();
        let wt_head_before = head(&wt.path);
        if advance_main {
            std::fs::write(repo.join("main.txt"), "main\n").unwrap();
            commit_all(&repo, "main advance");
        }

        let session = "ses_sync_prop";
        let key = format!("tea:{session}");
        let tea_home = root.join(".tea");
        write_tea_session(&tea_home, session, &repo, busy);
        let info = WorktreeInfo {
            id: "agent_s".into(),
            repo_root: repo.display().to_string(),
            path: wt.path.display().to_string(),
            branch: wt.branch.clone(),
            base_ref: wt.base_ref.clone(),
            created_at: 0,
        };
        std::fs::create_dir_all(&tea_home).unwrap();
        std::fs::write(tea_home.join("agents-state.json"), serde_json::to_vec(&json!({"version": 1, "worktrees": {key.clone(): info}})).unwrap()).unwrap();

        let paths = AgentPaths::for_root(root).with_bins(Some(root.join("no-such-claude")), Some(root.join("no-such-codex")));
        let mut hub = Hub::new(paths);
        let snap = hub.refresh();
        let agent = snap.agents.iter().find(|a| a.key == key).unwrap_or_else(|| panic!("tea session {key} not discovered: {:?}", snap.agents.iter().map(|a| &a.key).collect::<Vec<_>>()));
        prop_assert!(agent.worktree.is_some(), "persisted worktree must be attached to {}", key);
        prop_assert_eq!(agent.status.is_busy(), busy, "session turns: {:?}", agent.status);

        let result = hub.agent_sync(&key, false);
        if busy {
            let err = result.expect_err("sync while the agent is busy must be rejected");
            prop_assert!(err.contains("still working"), "{}", err);
            prop_assert_eq!(head(&wt.path), wt_head_before.clone(), "busy sync must not touch the worktree HEAD");
            prop_assert_eq!(read_norm(&wt.path.join("agent.txt")), "agent\n", "busy sync must not touch worktree files");
            prop_assert!(!wt.path.join("main.txt").exists(), "busy sync must not merge main into the worktree");
            prop_assert!(!ref_exists(&wt.path, "MERGE_HEAD"), "busy sync must not start a merge");
        } else {
            let outcome = result.expect("idle agent sync must run");
            prop_assert!(outcome.clean, "clean sync expected: {:?}", outcome);
            prop_assert_eq!(outcome.up_to_date, !advance_main, "up_to_date must reflect whether main moved: {:?}", outcome);
            if advance_main {
                prop_assert!(wt.path.join("main.txt").is_file(), "idle sync brings main's commit into the worktree");
                prop_assert_eq!(read_norm(&wt.path.join("main.txt")), "main\n");
                prop_assert_eq!(read_norm(&wt.path.join("agent.txt")), "agent\n", "agent work preserved");
            }
        }
        let _ = remove_worktree(&repo, &wt.path, &wt.branch, true, true);
    }
}
