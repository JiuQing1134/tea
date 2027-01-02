//! Integration tests for the `te item` / `te task` CLI subcommands
//! (orchestration layer: items, tasks, deferred enqueue, --wait runs,
//! cancel/pause/steer, JSON output).

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tea_cli_orch_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("cfg")).unwrap();
    dir
}

struct RunOut {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_orch(root: &Path, args: &[&str]) -> RunOut {
    let bin = env!("CARGO_BIN_EXE_te");
    let mut cmd = Command::new(bin);
    cmd.current_dir(root.join("ws"))
        .env("TEA_CONFIG_DIR", root.join("cfg"))
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("TEA_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY");
    for k in ["TEA_CONFIG_DIR2", "TEA_MODEL", "TEA_PROVIDER", "TEA_LIVE_TESTS"] {
        cmd.env_remove(k);
    }
    cmd.args(args);
    let out = cmd.output().expect("run te");
    RunOut {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn json_of(stdout: &str) -> Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("stdout is not JSON: {e}\n{stdout}"))
}

#[test]
fn item_crud_json_and_human() {
    let root = temp_dir("items");
    let out = run_orch(&root, &["item", "list", "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(json_of(&out.stdout)["items"], serde_json::json!([]));

    let out = run_orch(&root, &["item", "create", "--title", "Docs", "--goal", "update docs", "--brief", "brief", "--project", "/p/a", "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let v = json_of(&out.stdout);
    let id = v["item"]["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("item_"));
    assert_eq!(v["item"]["title"], "Docs");
    assert_eq!(v["item"]["goal"], "update docs");
    assert_eq!(v["item"]["brief"], "brief");
    assert_eq!(v["item"]["projects"], serde_json::json!(["/p/a"]));

    let out = run_orch(&root, &["item", "update", &id, "--goal", "ship it", "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let v = json_of(&out.stdout);
    assert_eq!(v["item"]["goal"], "ship it");
    assert_eq!(v["item"]["title"], "Docs", "unspecified fields stay unchanged");
    assert_eq!(v["item"]["projects"], serde_json::json!(["/p/a"]));

    let out = run_orch(&root, &["item", "show", &id, "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(json_of(&out.stdout)["item"]["goal"], "ship it");

    // Human-readable output.
    let out = run_orch(&root, &["item", "list"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains(&id) && out.stdout.contains("Docs"), "{}", out.stdout);

    let out = run_orch(&root, &["item", "delete", &id, "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(json_of(&out.stdout)["deleted"], true);
    let out = run_orch(&root, &["item", "list", "--json"]);
    assert_eq!(json_of(&out.stdout)["items"], serde_json::json!([]));

    // Missing item → error exit 2.
    let out = run_orch(&root, &["item", "show", "item_missing"]);
    assert_eq!(out.code, 2, "stderr: {}", out.stderr);
    assert!(out.stderr.contains("item not found"), "{}", out.stderr);
    // Empty title is rejected.
    let out = run_orch(&root, &["item", "create", "--title", "  "]);
    assert_eq!(out.code, 2);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn deferred_dispatch_cancel_pause_and_delete_guard() {
    let root = temp_dir("deferred");
    let out = run_orch(&root, &["item", "create", "--title", "Keep", "--json"]);
    let item_id = json_of(&out.stdout)["item"]["id"].as_str().unwrap().to_string();

    // Without --wait the task is only recorded as queued (no execution here).
    let out = run_orch(&root, &["task", "dispatch", "--item", &item_id, "--title", "Later", "--json", "do this later"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let v = json_of(&out.stdout);
    let t1 = v["task"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["task"]["status"], "queued");
    assert_eq!(v["task"]["title"], "Later");
    assert_eq!(v["task"]["item_id"], item_id.as_str());
    assert!(v["task"]["session_id"].as_str().unwrap().starts_with("ses_"));
    assert!(!out.stdout.contains("mock done"), "no worker may run for non-wait dispatch");

    // task list / show
    let out = run_orch(&root, &["task", "list", "--item", &item_id, "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(json_of(&out.stdout)["tasks"].as_array().unwrap().len(), 1);
    let out = run_orch(&root, &["task", "show", &t1, "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(json_of(&out.stdout)["task"]["status"], "queued");
    let out = run_orch(&root, &["task", "list"]);
    assert!(out.stdout.contains(&t1) && out.stdout.contains("[queued]"), "{}", out.stdout);

    // An item with an active task cannot be deleted.
    let out = run_orch(&root, &["item", "delete", &item_id]);
    assert_ne!(out.code, 0, "delete must be refused while a task is active");
    assert!(out.stderr.contains("active task"), "{}", out.stderr);

    // Pause a queued task → paused; cancel it → cancelled (terminal).
    let out = run_orch(&root, &["task", "pause", &t1, "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(json_of(&out.stdout)["task"]["status"], "paused");
    let out = run_orch(&root, &["task", "cancel", &t1, "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(json_of(&out.stdout)["task"]["status"], "cancelled");
    let out = run_orch(&root, &["task", "cancel", &t1]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stderr.contains("already cancelled"), "{}", out.stderr);
    let out = run_orch(&root, &["task", "pause", &t1, "--json"]);
    assert_eq!(out.code, 1, "terminal task cannot be paused");
    // A cancelled task cannot be steered.
    let out = run_orch(&root, &["task", "steer", &t1, "resume", "--wait", "--provider", "mock", "--no-plan", "--no-verify", "--json"]);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(out.stderr.contains("cancelled"), "{}", out.stderr);

    // Now the item can be deleted (its cancelled task is removed too).
    let out = run_orch(&root, &["item", "delete", &item_id, "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let out = run_orch(&root, &["task", "list", "--json"]);
    assert_eq!(json_of(&out.stdout)["tasks"], serde_json::json!([]));
    let _ = std::fs::remove_dir_all(&root);
}

/// A desktop window has the task; the terminal only writes into the store.
#[test]
fn a_running_task_can_be_paused_and_cancelled_from_a_terminal() {
    let root = temp_dir("remote_stop");
    let out = run_orch(&root, &["task", "dispatch", "--json", "a long job"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let store = root.join("ws/.tea/orchestrator.json");
    for (command, from, to) in [("pause", "running", "paused"), ("cancel", "waiting_approval", "cancelled")] {
        let mut data = json_of(&std::fs::read_to_string(&store).unwrap());
        data["tasks"][0]["status"] = from.into();
        let id = data["tasks"][0]["id"].as_str().unwrap().to_string();
        std::fs::write(&store, data.to_string()).unwrap();
        let out = run_orch(&root, &["task", command, &id, "--json"]);
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert_eq!(json_of(&out.stdout)["task"]["status"], to);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wait_dispatch_runs_mock_task_and_steer_resumes_session() {
    let root = temp_dir("wait");
    let out = run_orch(&root, &["item", "create", "--title", "Work", "--json"]);
    let item_id = json_of(&out.stdout)["item"]["id"].as_str().unwrap().to_string();

    let out = run_orch(
        &root,
        &["task", "dispatch", "--item", &item_id, "--title", "Mock task", "--wait", "--provider", "mock", "--no-plan", "--no-verify", "--json", "say hello"],
    );
    assert_eq!(out.code, 0, "stdout: {}\nstderr: {}", out.stdout, out.stderr);
    let v = json_of(&out.stdout);
    let task = &v["task"];
    let t1 = task["id"].as_str().unwrap().to_string();
    assert_eq!(task["status"], "done");
    assert_eq!(task["title"], "Mock task");
    assert_eq!(task["summary"], "mock done");
    assert_eq!(task["steps"], 1);
    assert_eq!(task["report"]["summary"], "mock done");
    assert_eq!(task["report"]["files"], serde_json::json!([]));
    assert_eq!(task["report"]["risks"], serde_json::json!([]));
    let session_id = task["session_id"].as_str().unwrap().to_string();

    // Persisted: task list/show see the finished task.
    let out = run_orch(&root, &["task", "list", "--json"]);
    assert_eq!(out.code, 0);
    assert_eq!(json_of(&out.stdout)["tasks"][0]["status"], "done");
    let out = run_orch(&root, &["task", "show", &t1, "--json"]);
    assert_eq!(json_of(&out.stdout)["task"]["id"], t1.as_str());

    // Steer the done task with --wait → follow-up turn on the same session.
    let out = run_orch(&root, &["task", "steer", &t1, "one more thing", "--wait", "--provider", "mock", "--no-plan", "--no-verify", "--json"]);
    assert_eq!(out.code, 0, "stdout: {}\nstderr: {}", out.stdout, out.stderr);
    let v = json_of(&out.stdout);
    assert_eq!(v["task"]["status"], "done");
    assert_eq!(v["task"]["steps"], 2);
    assert_eq!(v["task"]["session_id"], session_id.as_str());
    // Both turns are in the same session event log in the Tea home
    // (`TEA_CONFIG_DIR/projects/<key>/sessions/<session_id>/events.jsonl`).
    let log_path = tea_workspace::sessions::sessions_root_in(&root.join("cfg"), &root.join("ws")).join(&session_id).join("events.jsonl");
    let log = std::fs::read_to_string(&log_path).expect("session log");
    assert_eq!(log.matches("\"type\":\"turn/started\"").count(), 2, "{log}");
    assert!(log.contains("\"type\":\"session/created\""), "{log}");
    assert!(!root.join("ws/.tea/sessions").exists(), "session logs live in the Tea home, not the workspace");

    // The store file is written under .tea/orchestrator.json and survives restarts.
    assert!(root.join("ws/.tea/orchestrator.json").exists());

    // Steer without --wait explains that it needs --wait.
    let out = run_orch(&root, &["task", "steer", &t1, "again"]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("--wait"), "{}", out.stderr);
    let _ = std::fs::remove_dir_all(&root);
}
