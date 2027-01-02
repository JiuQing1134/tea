//! `Hub::merge_all` with the fake Claude CLI. It is set up with environment
//! variables, so there is only one test in this file.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tea_agents::merge_all::{MergeResult, Overlap};
use tea_agents::types::*;
use tea_agents::{AgentPaths, Hub};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

#[test]
fn a_conflict_goes_back_to_its_agent_and_the_others_are_merged() {
    let root = std::env::temp_dir().join(format!("tea-merge-all-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init"]);
    git(&repo, &["config", "user.name", "Tea Test"]);
    git(&repo, &["config", "user.email", "tea-test@example.invalid"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-m", "init"]);

    let paths = AgentPaths::for_root(&root).with_bins(Some(PathBuf::from(env!("CARGO_BIN_EXE_tea-fake-claude"))), None);
    std::fs::create_dir_all(&paths.claude_home).unwrap();
    std::env::set_var("TEA_FAKE_CLAUDE_DIR", &paths.claude_home);
    std::env::set_var("TEA_FAKE_CLAUDE_TURN_MS", "100");

    let mut hub = Hub::new(paths.clone());
    let mut agents = Vec::new();
    for (name, file, text) in [("first", "README.md", "one\n"), ("second", "README.md", "two\n"), ("third", "new.txt", "three\n"), ("idle", "", "")] {
        let spawned = hub
            .spawn(SpawnRequest {
                provider: Provider::Claude,
                agent_id: None,
                cwd: repo.to_string_lossy().into_owned(),
                prompt: name.into(),
                model: None,
                permission: None,
                isolate: Some(true),
            })
            .unwrap();
        let worktree = PathBuf::from(spawned.worktree.unwrap().path);
        if !file.is_empty() {
            std::fs::write(worktree.join(file), text).unwrap();
        }
        agents.push((spawned.key, worktree));
        // They are merged in the order they were started, which is known to the second.
        std::thread::sleep(Duration::from_millis(1100));
    }
    let key = |n: usize| agents[n].0.clone();

    // Each `te agents …` command starts with a hub of its own.
    let mut hub = Hub::new(paths.clone());
    hub.refresh();
    let plan = hub.merge_plan(&repo);
    assert_eq!(plan.agents, [key(0), key(1), key(2)]);
    assert_eq!(plan.overlaps, [Overlap { path: "README.md".into(), agents: vec![key(0), key(1)] }]);
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].agent, key(3));

    let check = ["git rev-parse --verify HEAD".to_string()];
    let mut order = Vec::new();
    let reports = hub.merge_all(&plan, &check, 60, true, &mut |report| order.push(report.agent.clone())).unwrap();
    assert_eq!(order, [key(0), key(2), key(1)], "a conflict is handed back after the others have landed");
    assert!(matches!(reports[0].result, MergeResult::Merged { .. }), "{reports:?}");
    assert!(matches!(reports[1].result, MergeResult::Merged { .. }), "{reports:?}");
    let MergeResult::Conflict { files, in_worktree: true, sent: Some(sent), .. } = &reports[2].result else { panic!("{reports:?}") };
    assert_eq!(files, &["README.md"]);
    assert_eq!((read(repo.join("README.md")), read(repo.join("new.txt"))), ("one\n".into(), "three\n".into()));
    assert!(git(&repo, &["status", "--porcelain", "--untracked-files=no"]).is_empty());

    // The agent has both versions in front of it, and was told which file it is about.
    let worktree = &agents[1].1;
    let conflict = read(worktree.join("README.md"));
    assert!(conflict.contains("one\n") && conflict.contains("two\n") && conflict.contains("<<<<<<<"), "{conflict}");
    assert!(worktree.join("new.txt").is_file());
    let timeline = hub.timeline(&sent.key).unwrap();
    assert!(timeline.events.iter().any(|event| event.kind == AgentEventKind::User && event.text.contains("README.md")), "{timeline:?}");

    // Until the conflict is resolved there is nothing to merge. Claude may have gone
    // on in a copy, and then the copy is the one that owns the worktree.
    std::thread::sleep(Duration::from_millis(300));
    let mut hub = Hub::new(paths);
    hub.refresh();
    let plan = hub.merge_plan(&repo);
    assert!(plan.agents.is_empty(), "{plan:?}");
    let waiting = plan.skipped.iter().find(|report| report.agent == sent.key).unwrap();
    let MergeResult::Skipped { reason } = &waiting.result else { panic!("{waiting:?}") };
    assert!(reason.contains("unresolved conflicts in README.md"), "{reason}");

    std::fs::write(worktree.join("README.md"), "one and two\n").unwrap();
    git(worktree, &["add", "README.md"]);
    let plan = hub.merge_plan(&repo);
    assert_eq!(plan.agents, std::slice::from_ref(&sent.key));
    let reports = hub.merge_all(&plan, &check, 60, true, &mut |_| {}).unwrap();
    assert!(matches!(reports[0].result, MergeResult::Merged { .. }), "{reports:?}");
    assert_eq!(read(repo.join("README.md")), "one and two\n");

    // Nothing is merged into a main workspace with changes of the user.
    std::fs::write(worktree.join("README.md"), "more\n").unwrap();
    std::fs::write(repo.join("README.md"), "mine\n").unwrap();
    let plan = hub.merge_plan(&repo);
    assert_eq!(plan.agents.len(), 1);
    assert!(hub.merge_all(&plan, &check, 60, true, &mut |_| {}).is_err());
    assert_eq!(read(repo.join("README.md")), "mine\n");
    let _ = std::fs::remove_dir_all(&root);
}
