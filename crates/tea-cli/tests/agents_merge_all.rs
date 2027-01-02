//! `te agents merge --all` as a command.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tea_agents::types::WorktreeInfo;
use tea_agents::worktree::create_worktree;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repository with an agent for each of `changes`, which are a file and its new text.
fn setup(name: &str, changes: &[(&str, &str)]) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("tea-cli-merge-all-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(root.join("cfg")).unwrap();
    git(&repo, &["init"]);
    git(&repo, &["config", "user.name", "Tea Test"]);
    git(&repo, &["config", "user.email", "tea-test@example.invalid"]);
    std::fs::write(repo.join("note.txt"), "base\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-m", "init"]);
    let mut worktrees = BTreeMap::new();
    for (n, (file, text)) in changes.iter().enumerate() {
        let wt = create_worktree(&repo, &format!("agent_{n}")).unwrap();
        std::fs::write(wt.path.join(file), text).unwrap();
        let session = root.join("cfg/projects/p/sessions").join(format!("ses_{n}"));
        std::fs::create_dir_all(&session).unwrap();
        let events = [
            json!({"seq": 1, "type": "session/created", "data": {"cwd": repo, "model": "mock", "provider": "mock"}}),
            json!({"seq": 2, "type": "message/user", "data": {"content": "work"}}),
            json!({"seq": 3, "type": "turn/started", "data": {"input": "work"}}),
            json!({"seq": 4, "type": "turn/ended", "data": {"text": "done"}}),
        ];
        std::fs::write(session.join("events.jsonl"), events.iter().map(|event| format!("{event}\n")).collect::<String>()).unwrap();
        let info = WorktreeInfo {
            id: wt.worktree_id,
            repo_root: repo.display().to_string(),
            path: wt.path.display().to_string(),
            branch: wt.branch,
            base_ref: wt.base_ref,
            created_at: n as i64,
        };
        worktrees.insert(format!("tea:ses_{n}"), info);
    }
    std::fs::write(root.join("cfg/agents-state.json"), json!({"version": 1, "worktrees": worktrees}).to_string()).unwrap();
    (root, repo)
}

fn merge(root: &Path, repo: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_te"));
    command.current_dir(repo).args(["agents", "merge"]).args(args).env("TEA_CONFIG_DIR", root.join("cfg"));
    for (name, folder) in [("TEA_CLAUDE_HOME", "claude"), ("TEA_CODEX_HOME", "codex"), ("HOME", "home"), ("USERPROFILE", "home")] {
        command.env(name, root.join(folder));
    }
    for name in ["TEA_CLAUDE_BIN", "TEA_CODEX_BIN", "TEA_BRIDGE_BIN"] {
        command.env(name, root.join("missing"));
    }
    command.output().unwrap()
}

#[test]
fn it_says_who_changed_the_same_file_and_goes_on_after_a_conflict() {
    let (root, repo) = setup("text", &[("note.txt", "one\n"), ("note.txt", "two\n"), ("new.txt", "three\n")]);
    let refused = merge(&root, &repo, &["--all"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("No CI check available"), "{refused:?}");

    let out = merge(&root, &repo, &["--all", "--check", "git rev-parse HEAD"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    for line in [
        "  note.txt: tea:ses_0, tea:ses_1",
        "✓ tea:ses_0: merged",
        "✓ tea:ses_2: merged",
        "✗ tea:ses_1: not merged, conflicts in note.txt",
        "2 merged, 1 not merged, 0 skipped.",
    ] {
        assert!(text.contains(line), "{line:?} is missing in:\n{text}");
    }
    assert!(text.contains("The agent could not be asked"), "{text}");
    assert_eq!(git(&repo, &["show", "HEAD:note.txt"]), "one\n");
    assert_eq!(git(&repo, &["show", "HEAD:new.txt"]), "three\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_failed_check_only_stops_its_own_agent() {
    let (root, repo) = setup("check", &[("bad.txt", "bad\n"), ("note.txt", "one\n"), ("note.txt", "two\n")]);
    // The first agent has neither of these words.
    let out = merge(&root, &repo, &["--all", "--json", "--no-hand-back", "--check", "git grep -q -e one -e two"]);
    let result: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let results: Vec<(&str, &str)> =
        result["results"].as_array().unwrap().iter().map(|r| (r["agent"].as_str().unwrap(), r["result"].as_str().unwrap())).collect();
    assert_eq!(results, [("tea:ses_0", "failed"), ("tea:ses_1", "merged"), ("tea:ses_2", "conflict")], "{result:#}");
    assert_eq!((out.status.code(), &result["ok"]), (Some(1), &json!(false)));
    // With --no-hand-back, the worktree of the agent is as it was.
    assert_eq!(result["results"][2]["in_worktree"], json!(false));
    assert_eq!(std::fs::read_to_string(repo.join(".tea/worktrees/agents/agent_2/note.txt")).unwrap(), "two\n");
    assert_eq!(git(&repo, &["show", "HEAD:note.txt"]), "one\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn it_is_one_agent_or_all_of_them() {
    let (root, repo) = setup("args", &[]);
    for args in [&[][..], &["--all", "tea:ses_0"], &["--all", "--no-commit"], &["tea:ses_0", "--no-hand-back"]] {
        assert_eq!(merge(&root, &repo, args).status.code(), Some(2), "{args:?}");
    }
    let nothing = merge(&root, &repo, &["--all"]);
    assert!(nothing.status.success() && String::from_utf8_lossy(&nothing.stdout).contains("No agent has work to merge"), "{nothing:?}");
    let _ = std::fs::remove_dir_all(&root);
}
