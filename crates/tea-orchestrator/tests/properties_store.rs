//! Property tests for the orchestrator store and live policy propagation.
//!
//! - BUG-064: concurrent item creation against one workspace never loses updates
//!   (the fs2 store lock + uuid temp + atomic rename serialize read-modify-write),
//!   a corrupt store is reported and never wiped, and orphan temp files are ignored.
//! - BUG-029: an isolated worktree task reads the shared PolicyEngine's LIVE mode
//!   (`active_mode()`), not the startup snapshot copied into `OrchestratorConfig`.

use async_trait::async_trait;
use proptest::prelude::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tea_core::{ApprovalDecision, ApprovalRequest, RunConfig};
use tea_llm::mock::MockProvider;
use tea_llm::provider::StreamEvent;
use tea_orchestrator::{Orchestrator, OrchestratorConfig, OrchestratorData, Store, TaskApprovalHandler, TaskStatus};
use tea_policy::{PolicyEngine, PolicyMode};
use tea_tools::default_registry;

/// Concurrency / filesystem properties: a few bounded iterations per case.
fn prop_cfg_io() -> ProptestConfig {
    ProptestConfig { cases: 8, max_shrink_iters: 256, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Real-git worktree properties: tiny case count (each case initializes a repo and runs a task).
fn prop_cfg_git() -> ProptestConfig {
    ProptestConfig { cases: 2, max_shrink_iters: 8, max_shrink_time: 0, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-orch-props-{tag}-{}-{nanos}-{n}", std::process::id()));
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

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("build runtime").block_on(fut)
}

fn orch_quiet(dir: &Path) -> Orchestrator {
    let registry = Arc::new(default_registry(dir.join(".tea/artifacts")));
    let policy = Arc::new(PolicyEngine::new(dir, PolicyMode::FullAccess, vec![]));
    let mut run_cfg = RunConfig::new("mock");
    run_cfg.verify_gate = false;
    run_cfg.plan_first = false;
    Orchestrator::new(OrchestratorConfig {
        workspace: dir.to_path_buf(),
        provider: Arc::new(MockProvider::new(vec![])),
        registry,
        policy,
        policy_mode: PolicyMode::FullAccess,
        policy_rules: vec![],
        grant_sink: None,
        hooks: None,
        verifier_model: None,
        verify_commands: vec![],
        run_cfg,
        max_concurrent: 2,
        approver: Arc::new(tea_orchestrator::DenyAllApprover),
    })
}

/// Files in `<workspace>/.tea` whose name looks like an in-flight store temp file.
fn leftover_store_temps(ws: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(ws.join(".tea"))
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with("orchestrator.") && n.ends_with(".tmp"))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

proptest! {
    #![proptest_config(prop_cfg_io())]

    /// BUG-064: N threads each creating distinct items concurrently against the same
    /// workspace never lose or duplicate an item (the store lock serializes every
    /// read-modify-write, uuid temps cannot collide, and rename publishes whole JSON).
    #[test]
    fn prop_bug_064_concurrent_item_creates_never_lose_updates(
        prefix_words in prop::collection::vec("[a-z][a-z0-9]{1,8}", 0..=3),
        batches in prop::collection::vec(prop::collection::vec("[a-z0-9]{1,8}", 1..=2), 1..=4),
    ) {
        let d = TempDir::new("concurrent");
        let ws = d.path();
        let orch = orch_quiet(ws);

        // Pre-existing items (deduped like `create_item` would store them).
        let mut initial: Vec<String> = Vec::new();
        for w in &prefix_words {
            let title = format!("init-{w}");
            if !initial.contains(&title) {
                orch.create_item(&title, "", "", vec![]).expect("create initial item");
                initial.push(title);
            }
        }
        // Unique per-thread titles.
        let mut expected: Vec<String> = initial.clone();
        let mut per_thread: Vec<Vec<String>> = Vec::new();
        for (ti, batch) in batches.iter().enumerate() {
            let titles: Vec<String> = batch.iter().enumerate().map(|(bi, w)| format!("t{ti}-{bi}-{w}")).collect();
            for t in &titles {
                expected.push(t.clone());
            }
            per_thread.push(titles);
        }

        let handles: Vec<std::thread::JoinHandle<()>> = per_thread
            .into_iter()
            .map(|titles| {
                let o = orch.clone();
                std::thread::spawn(move || {
                    for title in titles {
                        let goal = format!("goal-{title}");
                        let brief = format!("brief-{title}");
                        let item = o.create_item(&title, &goal, &brief, vec![]).expect("concurrent create_item must not fail");
                        assert_eq!(item.title, title);
                        assert_eq!(item.goal, goal);
                        assert_eq!(item.brief, brief);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("creator thread must not panic");
        }

        // Final projection: every item exactly once, with intact fields and unique ids.
        let items = orch.list_items().expect("list items after concurrent creates");
        prop_assert_eq!(items.len(), expected.len(), "lost or duplicated items: got {} want {}", items.len(), expected.len());
        let mut got_titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
        got_titles.sort_unstable();
        let mut want_titles: Vec<&str> = expected.iter().map(String::as_str).collect();
        want_titles.sort_unstable();
        prop_assert_eq!(got_titles, want_titles);
        let mut ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        prop_assert_eq!(ids.len(), expected.len(), "item ids must be unique");
        for item in &items {
            if let Some(title) = expected.iter().find(|t| *t == &item.title) {
                prop_assert!(null_or_eq(&item.goal, title), "goal of {} changed: {:?}", title, item.goal);
            }
        }

        // On disk: valid JSON, no leftover temp files, and a fresh Store::open agrees.
        let raw = std::fs::read_to_string(ws.join(".tea/orchestrator.json")).expect("read orchestrator.json");
        let value: Value = serde_json::from_str(&raw).expect("store file must stay valid JSON");
        prop_assert_eq!(value["items"].as_array().map(Vec::len), Some(expected.len()));
        prop_assert!(leftover_store_temps(ws).is_empty(), "temp files leaked: {:?}", leftover_store_temps(ws));
        let reopened = Store::open(ws).expect("reopen store");
        prop_assert_eq!(reopened.data().items.len(), expected.len());
    }

    /// BUG-064: a store loaded/saved across processes preserves the full data set and
    /// ignores orphan `.tmp` files left by a crashed writer (arbitrary bytes in a
    /// uuid-shaped temp next to the real store), and `save()` never leaves its own temp.
    #[test]
    fn prop_bug_064_store_roundtrip_ignores_orphan_temps(
        titles in prop::collection::vec("[a-z][a-z0-9-]{1,12}", 0..=6),
        garbage in prop::collection::vec(any::<u8>(), 0..=64),
        orphan_suffix in "[0-9a-f]{8}",
    ) {
        let d = TempDir::new("roundtrip");
        let ws = d.path();
        let orch = orch_quiet(ws);
        let mut expected: Vec<String> = Vec::new();
        for t in &titles {
            let title = format!("item-{t}");
            if !expected.contains(&title) {
                orch.create_item(&title, &format!("goal-{t}"), "", vec![]).expect("create item");
                expected.push(title);
            }
        }
        // Simulate a crashed writer's partial temp file: it must never be read as the store.
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        let orphan = ws.join(".tea").join(format!("orchestrator.999999.{orphan_suffix}.tmp"));
        std::fs::write(&orphan, &garbage).unwrap();

        let store = Store::open(ws).expect("open store with orphan temp present");
        prop_assert_eq!(store.data().items.len(), expected.len(), "orphan temp must not affect the store");
        // Saving again publishes the same data and leaves the foreign orphan untouched.
        store.save().expect("save store");
        // Release the exclusive store lock before opening the next read-modify-write.
        drop(store);
        let reopened = Store::open(ws).expect("reopen");
        prop_assert_eq!(reopened.data().items.len(), expected.len());
        let titles_now: Vec<&str> = reopened.data().items.iter().map(|i| i.title.as_str()).collect();
        for title in &expected {
            prop_assert!(titles_now.contains(&title.as_str()), "missing {} after roundtrip: {:?}", title, titles_now);
        }
        prop_assert!(leftover_store_temps(ws).len() <= 1, "save() left its own temp behind: {:?}", leftover_store_temps(ws));
        prop_assert_eq!(std::fs::read(&orphan).unwrap(), garbage, "foreign orphan temp is not touched");
        let _: Value = serde_json::from_str(&std::fs::read_to_string(ws.join(".tea/orchestrator.json")).unwrap()).expect("store JSON valid");
    }

    /// BUG-064: a corrupt store file is reported as an error and never wiped or
    /// overwritten (no list/create silently resets it to `{}`).
    #[test]
    fn prop_bug_064_corrupt_store_is_reported_and_never_wiped(
        garbage in prop::collection::vec(any::<u8>(), 1..=128),
    ) {
        let text_ok = std::str::from_utf8(&garbage).ok().map(|t| !t.trim().is_empty() && serde_json::from_str::<OrchestratorData>(t).is_err()).unwrap_or(false);
        let invalid_utf8 = std::str::from_utf8(&garbage).is_err();
        prop_assume!(text_ok || invalid_utf8);
        let d = TempDir::new("corrupt");
        let ws = d.path();
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        let path = ws.join(".tea/orchestrator.json");
        std::fs::write(&path, &garbage).unwrap();

        let err = Store::open(ws).err().expect("corrupt store must be reported, not silently reset");
        prop_assert!(!err.is_empty());
        if text_ok {
            prop_assert!(err.contains("corrupt orchestrator store"), "{}", err);
        }
        prop_assert_eq!(std::fs::read(&path).unwrap(), garbage.clone(), "corrupt bytes must be preserved untouched");
        // Listing through an orchestrator also fails and does not replace the file.
        let orch = orch_quiet(ws);
        prop_assert!(orch.list_items().is_err());
        prop_assert!(orch.create_item("new item", "", "", vec![]).is_err(), "creating must not wipe a corrupt store");
        prop_assert_eq!(std::fs::read(&path).unwrap(), garbage);
    }
}

fn null_or_eq(goal: &str, title: &str) -> bool {
    goal.is_empty() || goal == format!("goal-{title}")
}

// ---------------------------------------------------------------------------
// BUG-029 — isolated worktree task follows the live shared policy mode
// ---------------------------------------------------------------------------

fn git_available() -> bool {
    std::process::Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn git(dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn init_repo(dir: &Path) {
    assert!(git(dir, &["init", "-q"]), "git init failed (is git installed?)");
    let _ = git(dir, &["config", "user.email", "tea-props@test.local"]);
    let _ = git(dir, &["config", "user.name", "Tea Props"]);
    let _ = git(dir, &["config", "core.autocrlf", "false"]);
    let _ = git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("note.txt"), "base\n").unwrap();
    assert!(git(dir, &["add", "-A"]));
    assert!(git(dir, &["commit", "-q", "-m", "init"]));
}

/// Isolated Tea home for this test binary: task session logs live under
/// `<config>/projects/<key>/sessions` instead of the real `~/.tea`.
fn test_config_root() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("tea-orch-props-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("TEA_CONFIG_DIR", &dir);
        dir
    })
    .clone()
}

struct RecordingApprover {
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl TaskApprovalHandler for RecordingApprover {
    async fn approve_task(&self, task_id: &str, _req: ApprovalRequest) -> ApprovalDecision {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).push(task_id.to_string());
        ApprovalDecision::AllowOnce
    }
}

fn worktree_script() -> Vec<Vec<StreamEvent>> {
    vec![MockProvider::tool_call("w1", "write", json!({"path": "tests/live.rs", "content": "fn live() {}\n"})), MockProvider::text("wrote tests/live.rs")]
}

fn orchestrator_with_policy(dir: &Path, policy: Arc<PolicyEngine>, approver: Arc<dyn TaskApprovalHandler>, snapshot_mode: PolicyMode) -> Orchestrator {
    let registry = Arc::new(default_registry(dir.join(".tea/artifacts")));
    let mut run_cfg = RunConfig::new("mock");
    run_cfg.verify_gate = false;
    run_cfg.plan_first = false;
    Orchestrator::new(OrchestratorConfig {
        workspace: dir.to_path_buf(),
        provider: Arc::new(MockProvider::new(worktree_script())),
        registry,
        policy,
        // Startup snapshot intentionally differs from the live mode set before dispatch:
        // isolated tasks must follow the shared PolicyEngine, not this snapshot.
        policy_mode: snapshot_mode,
        policy_rules: vec![],
        grant_sink: None,
        hooks: None,
        verifier_model: None,
        verify_commands: vec![],
        run_cfg,
        max_concurrent: 1,
        approver,
    })
}

proptest! {
    #![proptest_config(prop_cfg_git())]

    /// BUG-029: whatever the startup snapshot (`OrchestratorConfig.policy_mode`) was, a
    /// worktree-isolated task dispatched after live `PolicyEngine::set_mode` switches
    /// (including random intermediate toggles) behaves according to the final LIVE mode:
    /// FullAccess → no TaskApprover call; WorkspaceWrite → exactly one approval request
    /// for the test-file write. The write must land in the worktree.
    #[test]
    fn prop_bug_029_worktree_task_follows_live_policy_mode(
        snapshot_full in any::<bool>(),
        toggles in prop::collection::vec(any::<bool>(), 0..=3),
    ) {
        if !git_available() {
            return Ok(());
        }
        let _ = test_config_root();
        let d = TempDir::new("live_policy");
        init_repo(d.path());

        let snapshot_mode = if snapshot_full { PolicyMode::FullAccess } else { PolicyMode::WorkspaceWrite };
        let final_mode = if snapshot_full { PolicyMode::WorkspaceWrite } else { PolicyMode::FullAccess };
        let policy = Arc::new(PolicyEngine::new(d.path(), snapshot_mode, vec![]));
        let approver = Arc::new(RecordingApprover { calls: Mutex::new(Vec::new()) });
        let orch = orchestrator_with_policy(d.path(), policy.clone(), approver.clone(), snapshot_mode);

        // Live switches after construction; the last one is the opposite of the snapshot.
        for t in &toggles {
            policy.set_mode(if *t { PolicyMode::FullAccess } else { PolicyMode::WorkspaceWrite });
        }
        policy.set_mode(final_mode);

        prop_assert_ne!(snapshot_mode, final_mode);

        // `dispatch` spawns the worker on the current Tokio runtime, so it must run inside
        // one; the wait loop polls the persisted task record until it is terminal.
        let (task, done) = block_on(async {
            let task = orch.dispatch(None, Some("Isolated"), "Add a test file in the worktree", None).expect("dispatch isolated task");
            let start = Instant::now();
            let done = loop {
                let t = orch.get_task(&task.id).expect("task record");
                if t.status.is_terminal() || start.elapsed() > Duration::from_secs(20) {
                    break t;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            };
            (task, done)
        });
        let wt = task.worktree.clone().expect("git repo must auto-isolate the task");
        prop_assert!(done.status.is_terminal(), "worktree task did not become terminal: {:?}", done);
        prop_assert_eq!(done.status, TaskStatus::Done, "task failed: {:?}", done);
        let wt_file = PathBuf::from(&wt.path).join("tests/live.rs");
        prop_assert!(wt_file.is_file(), "write must land in the worktree {} ({:?})", wt_file.display(), done);
        let calls = approver.calls.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match final_mode {
            PolicyMode::FullAccess => {
                prop_assert!(calls.is_empty(), "live FullAccess (snapshot {:?}) must not call the approver: {:?}", snapshot_mode, calls);
            }
            _ => {
                prop_assert_eq!(calls.as_slice(), std::slice::from_ref(&task.id), "live WorkspaceWrite (snapshot {:?}) must ask once", snapshot_mode);
            }
        }
        let _ = orch.cleanup(&task.id, true, true);
    }
}
