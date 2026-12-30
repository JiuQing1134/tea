//! CLI-level property tests (BUG-071, BUG-072).
//!
//! - BUG-071: `te agents merge` refuses to merge when no `--check` is given and no project
//!   test plan is detected, unless `--no-detect` explicitly opts out. Decision table over
//!   (checks provided / plan detected / --no-detect): merge is allowed iff checks are
//!   non-empty OR a plan is detected OR `--no-detect`; a failing check leaves main HEAD,
//!   main files and the agent branch untouched.
//! - BUG-072: `te sessions delete` waits for the session writer lock and reports busy
//!   (leaving a tombstone + directory) while a live EventLog writer holds `.writer.lock`;
//!   after the writer releases, `te sessions gc` finishes the deletion exactly once.

use proptest::prelude::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tea_agents::types::WorktreeInfo;
use tea_agents::worktree::create_worktree;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-cli-props-{tag}-{}-{nanos}-{n}", std::process::id()));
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

struct CmdOut {
    code: i32,
    stdout: String,
    stderr: String,
}

impl CmdOut {
    fn combined(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// Run the real `te` binary with fully isolated config/agent homes under `root`.
fn run_te(root: &Path, cwd: &Path, args: &[&str]) -> CmdOut {
    let out = Command::new(env!("CARGO_BIN_EXE_te"))
        .current_dir(cwd)
        .args(args)
        .env("TEA_CONFIG_DIR", root.join("cfg"))
        .env("TEA_CLAUDE_HOME", root.join("claude-home"))
        .env("TEA_CODEX_HOME", root.join("codex-home"))
        .env("TEA_CLAUDE_BIN", root.join("no-such-claude-bin"))
        .env("TEA_CODEX_BIN", root.join("no-such-codex-bin"))
        .env("TEA_BRIDGE_BIN", root.join("no-such-bridge-bin"))
        .env("TEA_TEAM_DIR", root.join("team"))
        .env("TEA_BUS_DIR", root.join("bus"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env_remove("TEA_MODEL")
        .env_remove("TEA_PROVIDER")
        .env_remove("TEA_API_KEY")
        .env_remove("TEA_BASE_URL")
        .env_remove("TEA_AGENT_CONFLICT_POLICY")
        .env_remove("TEA_AGENT_ISOLATE")
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .output()
        .expect("spawn te");
    CmdOut {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn git_available() -> bool {
    Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn git_output(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git").arg("-C").arg(dir).args(args).output().expect("run git")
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

fn read_norm(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default().replace("\r\n", "\n")
}

fn init_repo(dir: &Path, files: &[(&str, &str)]) {
    std::fs::create_dir_all(dir).unwrap();
    assert!(git_ok(dir, &["init", "-q"]), "git init failed");
    let _ = git_ok(dir, &["config", "user.email", "tea-props@test.local"]);
    let _ = git_ok(dir, &["config", "user.name", "Tea Props"]);
    let _ = git_ok(dir, &["config", "core.autocrlf", "false"]);
    let _ = git_ok(dir, &["config", "commit.gpgsign", "false"]);
    for (name, content) in files {
        std::fs::write(dir.join(name), content).unwrap();
    }
    assert!(git_ok(dir, &["add", "-A"]));
    assert!(git_ok(dir, &["commit", "-q", "-m", "init"]));
}

/// Seed an idle Tea session (discovered by `Hub::refresh` as `tea:<sid>`) that owns the
/// worktree `wt` via the persisted hub state.
fn seed_agent(root: &Path, repo: &Path, wt: &tea_agents::worktree::CreatedWorktree) -> String {
    let cfg = root.join("cfg");
    let session = "ses_props_merge";
    let sess_dir = cfg.join("projects").join("props").join("sessions").join(session);
    std::fs::create_dir_all(&sess_dir).unwrap();
    let events = [
        json!({"seq": 1, "type": "session/created", "data": {"cwd": repo.display().to_string(), "model": "mock", "provider": "mock"}}),
        json!({"seq": 2, "type": "message/user", "data": {"content": "change the file"}}),
        json!({"seq": 3, "type": "turn/started", "data": {"input": "change the file"}}),
        json!({"seq": 4, "type": "turn/ended", "data": {"text": "done"}}),
    ];
    let body = events.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n") + "\n";
    std::fs::write(sess_dir.join("events.jsonl"), body).unwrap();

    let key = format!("tea:{session}");
    let info = WorktreeInfo {
        id: wt.worktree_id.clone(),
        repo_root: repo.display().to_string(),
        path: wt.path.display().to_string(),
        branch: wt.branch.clone(),
        base_ref: wt.base_ref.clone(),
        created_at: 0,
    };
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("agents-state.json"), serde_json::to_vec(&json!({"version": 1, "worktrees": {key.clone(): info}})).unwrap()).unwrap();
    key
}

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// CLI-spawning properties over tiny git repos: a few cases per property.
fn prop_cfg_cli() -> ProptestConfig {
    ProptestConfig { cases: 3, max_shrink_iters: 0, max_shrink_time: 0, failure_persistence: None, ..ProptestConfig::default() }
}

/// `te sessions delete` + `gc` properties (each case spawns 3–4 short-lived `te` processes).
fn prop_cfg_sessions() -> ProptestConfig {
    ProptestConfig { cases: 3, max_shrink_iters: 8, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-072 (CLI parse surface): arbitrary session ids are never accepted for deletion —
    /// invalid/traversal ids fail without creating or removing anything.
    #[test]
    fn prop_bug_072_delete_rejects_invalid_ids_via_cli(
        id in prop_oneof!["[./\\\\:a-z 0-9]{0,12}", "[A-Za-z0-9]{1,8}\\.[a-z]{1,4}"],
    ) {
        // Only assert the pure reject class here; valid id behaviour is covered by the
        // busy/idle property below.
        prop_assume!(!(id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.') && !id.starts_with('.') && !id.is_empty() && id.len() <= 255) || id.contains('/') || id.contains('\\') || id.contains(' '));
        let d = TempDir::new("delete-invalid");
        let ws = d.path().join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let out = run_te(d.path(), &ws, &["sessions", "delete", &id, "--json", "--timeout", "20"]);
        prop_assert_ne!(out.code, 0, "invalid id {:?} must be rejected: {}", id, out.combined());
        let msg = out.combined();
        prop_assert!(msg.contains("invalid session id") || msg.contains("not found"), "unexpected error for {:?}: {}", id, msg);
        prop_assert!(!d.path().join("cfg").join("projects").exists() || std::fs::read_dir(d.path().join("cfg").join("projects")).map(|mut rd| rd.next().is_none()).unwrap_or(true), "invalid delete must not create project state");
    }
}

proptest! {
    #![proptest_config(prop_cfg_cli())]

    /// BUG-071: decision table for `te agents merge` — with no `--check`, the merge is
    /// allowed only when a project plan is detected or `--no-detect` is passed; otherwise it
    /// refuses with the "No CI check available" guidance and leaves main untouched. Explicit
    /// checks always run: a failing check refuses the merge and preserves main + branch; a
    /// passing check (or `--no-detect`, or a detected plan that passes) lands the change.
    #[test]
    fn prop_bug_071_merge_decision_table(
        check_mode in 0u8..3, // 0 = no --check, 1 = passing --check, 2 = failing --check
        plan_detected in any::<bool>(),
        no_detect in any::<bool>(),
        word in "[a-z0-9]{2,6}",
    ) {
        if !git_available() {
            return Ok(());
        }
        let d = TempDir::new("merge_gate");
        let root = d.path();
        let repo = root.join("repo");
        let base_files: Vec<(&str, &str)> = if plan_detected { vec![("note.txt", "base\n"), ("pyproject.toml", "[project]\nname = \"props\"\n")] } else { vec![("note.txt", "base\n")] };
        init_repo(&repo, &base_files);
        let wt = create_worktree(&repo, "agent_m").expect("create worktree");
        let file = format!("agent-{word}.txt");
        let content = format!("agent-{word}\n");
        std::fs::write(wt.path.join(&file), &content).unwrap();
        let key = seed_agent(root, &repo, &wt);
        let main_before = head(&repo);

        let mut args: Vec<String> = vec!["agents".into(), "merge".into(), key.clone(), "--timeout-secs".into(), "30".into(), "--json".into()];
        if check_mode == 1 {
            args.push("--check".into());
            args.push("git rev-parse --verify HEAD".into());
        } else if check_mode == 2 {
            args.push("--check".into());
            args.push(format!("git rev-parse --verify refs/heads/no-such-branch-{word}"));
        }
        if no_detect {
            args.push("--no-detect".into());
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run_te(root, &repo, &arg_refs);
        let msg = out.combined();

        let allowed = check_mode != 0 || no_detect || plan_detected;
        if !allowed {
            prop_assert_ne!(out.code, 0, "merge without checks, plan or --no-detect must be refused: {}", msg);
            prop_assert!(msg.contains("No CI check available"), "refusal must guide the user: {}", msg);
            prop_assert_eq!(head(&repo), main_before.clone(), "refused merge must not move main HEAD");
            prop_assert!(!repo.join(&file).exists(), "refused merge must not land the agent file");
            prop_assert!(git_stdout(&repo, &["status", "--porcelain"]).is_empty(), "main stays clean: {}", git_stdout(&repo, &["status", "--porcelain"]));
            prop_assert!(ref_exists(&repo, &format!("refs/heads/{}", wt.branch)), "agent branch preserved after refusal");
            return Ok(());
        }

        // Explicit failing check: deterministic refusal with CI error and untouched main/branch.
        if check_mode == 2 {
            prop_assert_ne!(out.code, 0, "a failing --check must refuse the merge: {}", msg);
            prop_assert!(msg.contains("CI check failed"), "{}", msg);
            prop_assert!(!msg.contains("No CI check available"), "explicit checks skip plan detection: {}", msg);
            prop_assert_eq!(head(&repo), main_before.clone(), "failing check must not move main HEAD");
            prop_assert!(!repo.join(&file).exists(), "failing check must not land files on main");
            prop_assert!(git_stdout(&repo, &["status", "--porcelain"]).is_empty(), "main stays clean: {}", git_stdout(&repo, &["status", "--porcelain"]));
            prop_assert!(ref_exists(&repo, &format!("refs/heads/{}", wt.branch)), "agent branch preserved after failing check");
            let parsed: Value = serde_json::from_str(out.stdout.trim()).unwrap_or(Value::Null);
            prop_assert!(parsed.is_null(), "no JSON success payload on refusal: {}", out.stdout);
            return Ok(());
        }

        // Explicit passing check or --no-detect: deterministic success.
        if check_mode == 1 || no_detect {
            prop_assert_eq!(out.code, 0, "merge should land: {}", msg);
            prop_assert_eq!(read_norm(&repo.join(&file)), content.clone(), "agent change landed on main");
            prop_assert_eq!(read_norm(&repo.join("note.txt")), "base\n", "existing main files kept");
            prop_assert_ne!(head(&repo), main_before.clone(), "main HEAD advanced with the merge commit");
            prop_assert!(git_stdout(&repo, &["status", "--porcelain"]).is_empty(), "main clean after merge commit");
            let parsed: Value = serde_json::from_str(out.stdout.trim()).expect("merge --json prints JSON");
            prop_assert_eq!(parsed["ok"].as_bool(), Some(true), "{}", out.stdout);
            prop_assert_eq!(parsed["merge"]["committed"].as_bool(), Some(true));
            return Ok(());
        }

        // check_mode == 0, plan detected, no --no-detect: the detected plan runs; its
        // environment-dependent outcome must be a genuine merge or a CI failure — never the
        // "No CI check available" refusal.
        prop_assert!(!msg.contains("No CI check available"), "a detected plan must bypass the refusal: {}", msg);
        if out.code == 0 {
            prop_assert_eq!(read_norm(&repo.join(&file)), content.clone(), "detected-plan merge landed the change");
            prop_assert_ne!(head(&repo), main_before.clone());
        } else {
            prop_assert!(msg.contains("CI check failed"), "detected plan failure must be a CI failure: {}", msg);
            prop_assert_eq!(head(&repo), main_before.clone(), "failed detected-plan check must not move main HEAD");
            prop_assert!(!repo.join(&file).exists(), "failed detected-plan check must not land files");
            prop_assert!(ref_exists(&repo, &format!("refs/heads/{}", wt.branch)), "agent branch preserved");
        }
    }
}

proptest! {
    #![proptest_config(prop_cfg_sessions())]

    /// BUG-072: `te sessions delete` while a live EventLog writer holds the session lock
    /// exits busy, leaves the session directory + tombstone in place and hides the session
    /// from listings; after the writer releases, `te sessions gc` finishes the deletion
    /// exactly once (registry records deleting → deleted). Without a writer the delete
    /// completes directly. Sibling sessions are never affected.
    #[test]
    fn prop_bug_072_session_delete_waits_for_writer_then_gc_finishes(
        suffix in "[a-z0-9]{2,8}",
        siblings in 0usize..=3,
        hold_writer in any::<bool>(),
        timeout_ms in 20u64..=60,
    ) {
        let d = TempDir::new("session_busy");
        let root = d.path();
        let ws = root.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let cfg = root.join("cfg");
        let sessions_root = tea_workspace::sessions::sessions_root_in(&cfg, &ws);
        let sid = format!("ses_{suffix}");
        let dir = sessions_root.join(&sid);
        std::fs::create_dir_all(&dir).unwrap();
        let sibling_ids: Vec<String> = (0..siblings).map(|i| format!("ses_keep_{i}_{suffix}")).collect();
        for s in &sibling_ids {
            let sd = sessions_root.join(s);
            std::fs::create_dir_all(&sd).unwrap();
            std::fs::write(sd.join("events.jsonl"), "{\"seq\":1,\"type\":\"session/created\",\"data\":{\"cwd\":\"/ws\"}}\n").unwrap();
        }

        // Hold the writer lock exactly like a running turn (optional).
        let mut held: Option<tea_protocol::EventLog> = None;
        if hold_writer {
            let mut log = tea_protocol::EventLog::with_file(sid.as_str(), dir.join("events.jsonl")).expect("open session log");
            log.emit("session/created", json!({"cwd": ws.display().to_string(), "model": "mock", "provider": "mock"}));
            log.emit("message/user", json!({"content": "busy session body"}));
            assert!(log.holds_writer_lock(), "test must hold the writer lock");
            held = Some(log);
        } else {
            std::fs::write(dir.join("events.jsonl"), "{\"seq\":1,\"type\":\"session/created\",\"data\":{\"cwd\":\"/ws\"}}\n").unwrap();
        }

        let timeout_s = timeout_ms.to_string();
        let out = run_te(root, &ws, &["sessions", "delete", &sid, "--timeout", &timeout_s, "--json"]);

        if hold_writer {
            prop_assert_ne!(out.code, 0, "delete while a writer holds the lock must fail: {}", out.combined());
            let msg = out.combined();
            prop_assert!(msg.contains("busy"), "error must report the session as busy: {}", msg);
            prop_assert!(msg.contains("tombstone"), "error must mention the tombstone: {}", msg);
            prop_assert!(dir.join("events.jsonl").is_file(), "busy delete must leave the session directory intact");
            prop_assert!(dir.join(".deleting.json").is_file(), "busy delete must leave the .deleting marker for gc");
            // The tombstoned session is hidden from listings while pending; siblings remain.
            let list = run_te(root, &ws, &["sessions", "list", "--json"]);
            prop_assert_eq!(list.code, 0, "list failed: {}", list.combined());
            let rows: Value = serde_json::from_str(list.stdout.trim()).expect("sessions list --json");
            let rows = rows.as_array().expect("rows array");
            prop_assert!(rows.iter().all(|r| r["session"] != json!(sid.as_str())), "tombstoned session must be hidden: {}", list.stdout);
            prop_assert_eq!(rows.len(), siblings, "sibling sessions listed: {}", list.stdout);

            // Release the writer: gc completes the deletion and reports the finished id.
            drop(held.take());
            let gc = run_te(root, &ws, &["sessions", "gc", "--json"]);
            prop_assert_eq!(gc.code, 0, "gc failed: {}", gc.combined());
            let gc_json: Value = serde_json::from_str(gc.stdout.trim()).expect("gc --json");
            prop_assert_eq!(gc_json, json!({"finished": [sid.as_str()]}), "gc must finish only the tombstoned session");
            prop_assert!(!dir.exists(), "gc removes the tombstoned session directory");
            // Registry recorded the two-phase lifecycle in order.
            let registry_text = std::fs::read_to_string(sessions_root.join("registry.jsonl")).expect("registry ledger");
            let kinds: Vec<String> = registry_text
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter_map(|r| r["event"]["kind"].as_str().map(str::to_string))
                .collect();
            prop_assert_eq!(kinds, vec!["session_deleting".to_string(), "session_deleted".to_string()], "registry: {}", registry_text);
            // A second gc is a no-op.
            let gc2 = run_te(root, &ws, &["sessions", "gc", "--json"]);
            prop_assert_eq!(gc2.code, 0);
            prop_assert_eq!(serde_json::from_str::<Value>(gc2.stdout.trim()).unwrap(), json!({"finished": []}));
        } else {
            prop_assert_eq!(out.code, 0, "idle session delete must succeed: {}", out.combined());
            prop_assert!(!dir.exists(), "idle delete removes the session directory");
            let list = run_te(root, &ws, &["sessions", "list", "--json"]);
            prop_assert_eq!(list.code, 0);
            let rows: Value = serde_json::from_str(list.stdout.trim()).expect("sessions list --json");
            prop_assert_eq!(rows.as_array().map(Vec::len), Some(siblings), "only sibling sessions remain: {}", list.stdout);
            let registry_text = std::fs::read_to_string(sessions_root.join("registry.jsonl")).expect("registry ledger");
            prop_assert!(registry_text.contains("\"session_deleting\"") && registry_text.contains("\"session_deleted\""), "registry: {}", registry_text);
        }

        // All sibling sessions survive regardless of the branch taken.
        for s in &sibling_ids {
            prop_assert!(sessions_root.join(s).join("events.jsonl").is_file(), "sibling session {} must not be touched", s);
        }
        // Keep the duration import used on all paths.
        prop_assert!(Duration::from_millis(timeout_ms).as_millis() > 0);
    }
}
