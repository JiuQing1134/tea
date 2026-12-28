//! Integration tests for `te sessions list/show/search/delete` with an
//! isolated Tea home (`TEA_CONFIG_DIR`), verifying media layout under
//! `<home>/projects/<project-key>/sessions/<id>/events.jsonl` and legacy
//! `<workspace>/.tea/sessions` visibility/migration.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_root(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tea_cli_sessions_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("cfg")).unwrap();
    dir
}

/// Run `te` in `<root>/ws` with an isolated Tea home at `<root>/cfg`.
fn run(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_te"))
        .current_dir(root.join("ws"))
        .env("TEA_CONFIG_DIR", root.join("cfg"))
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("TEA_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .args(args)
        .output()
        .expect("run te");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

fn json_of(stdout: &str) -> Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("stdout is not JSON: {e}\n{stdout}"))
}

#[test]
fn mock_run_stores_events_in_tea_home_and_sessions_list_show_delete_roundtrip() {
    let root = temp_root("roundtrip");
    let ws = root.join("ws");
    let cfg = root.join("cfg");

    // 1) A headless mock run writes its event log under the Tea home.
    let (code, _stdout, stderr) = run(&root, &["run", "--provider", "mock", "--task", "hello", "--no-plan", "--no-verify"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let events_line = stderr.lines().find_map(|l| l.strip_prefix("events: ")).unwrap_or_else(|| panic!("no events path in stderr: {stderr}"));
    let events_path = PathBuf::from(events_line.trim());
    assert!(events_path.is_file(), "event log missing at {}", events_path.display());
    assert!(events_path.starts_with(cfg.join("projects")), "events must live under <home>/projects: {}", events_path.display());
    let session_id = events_path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()).expect("session id in path").to_string();
    assert!(session_id.starts_with("ses_"), "{session_id}");
    let sessions_root = tea_workspace::sessions::sessions_root_in(&cfg, &ws);
    assert!(events_path.starts_with(&sessions_root), "{} not under {}", events_path.display(), sessions_root.display());
    assert!(sessions_root.parent().unwrap().join("project.json").is_file(), "project metadata written");
    assert!(!ws.join(".tea").join("sessions").exists(), "workspace must not receive session logs anymore");

    // 2) `sessions list --json` finds it.
    let (code, stdout, stderr) = run(&root, &["sessions", "list", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let rows = json_of(&stdout);
    let row = rows
        .as_array()
        .and_then(|a| a.iter().find(|r| r["session"].as_str() == Some(session_id.as_str())))
        .unwrap_or_else(|| panic!("session {session_id} missing from list: {stdout}"));
    assert_eq!(row["first_prompt"], "hello");
    assert_eq!(row["model"], "mock");
    assert!(row["events"].as_u64().unwrap_or(0) > 0);

    // 3) `sessions show --json` prints the events.
    let (code, stdout, stderr) = run(&root, &["sessions", "show", &session_id, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("\"type\":\"session/created\""), "{stdout}");
    assert!(stdout.contains("\"type\":\"message/user\""), "{stdout}");

    // 4) `sessions delete --json` removes the directory from the Tea home.
    let (code, stdout, stderr) = run(&root, &["sessions", "delete", &session_id, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v = json_of(&stdout);
    assert_eq!(v["ok"], true);
    assert_eq!(v["session"].as_str(), Some(session_id.as_str()));
    let deleted = v["deleted"].as_str().unwrap_or("").to_string();
    assert_eq!(Path::new(&deleted), events_path.parent().unwrap());
    assert!(!events_path.parent().unwrap().exists(), "session directory must be removed");

    // 5) It is gone, deleting again fails, and traversal ids are rejected.
    let (code, stdout, _) = run(&root, &["sessions", "list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json_of(&stdout), serde_json::json!([]));
    let (code, _, stderr) = run(&root, &["sessions", "delete", &session_id, "--json"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("not found"), "{stderr}");
    let (code, _, stderr) = run(&root, &["sessions", "delete", "../sessions/x", "--json"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("invalid session id"), "{stderr}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn legacy_workspace_sessions_are_shown_searched_listed_migrated_and_deleted() {
    let root = temp_root("legacy");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let legacy_dir = ws.join(".tea/sessions/ses_legacy");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let events = concat!(
        "{\"v\":1,\"id\":\"evt_1\",\"seq\":1,\"ts\":\"2026-01-01T00:00:00Z\",\"session_id\":\"ses_legacy\",\"parent_id\":null,\"type\":\"session/created\",\"data\":{\"cwd\":\"/legacy\",\"model\":\"mock\",\"provider\":\"mock\"}}\n",
        "{\"v\":1,\"id\":\"evt_2\",\"seq\":2,\"ts\":\"2026-01-01T00:00:01Z\",\"session_id\":\"ses_legacy\",\"parent_id\":null,\"type\":\"message/user\",\"data\":{\"content\":\"legacy hello\"}}\n",
    );
    std::fs::write(legacy_dir.join("events.jsonl"), events).unwrap();
    let new_events = tea_workspace::sessions::sessions_root_in(&cfg, &ws).join("ses_legacy").join("events.jsonl");

    // `show` resolves the legacy id, migrates it into the Tea home and prints it.
    let (code, stdout, stderr) = run(&root, &["sessions", "show", "ses_legacy", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("\"type\":\"message/user\""), "{stdout}");
    assert!(new_events.is_file(), "legacy session must be migrated to {}", new_events.display());
    assert!(!legacy_dir.exists(), "legacy session directory is cleaned after migration");

    // `search` finds the migrated session.
    let (code, stdout, stderr) = run(&root, &["sessions", "search", "legacy hello", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let hits = json_of(&stdout);
    assert!(hits["hits"].as_array().map(|a| a.iter().any(|h| h["session_id"] == "ses_legacy")).unwrap_or(false), "{stdout}");

    // `list` shows it (with metadata parsed from the migrated log).
    let (code, stdout, stderr) = run(&root, &["sessions", "list", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let rows = json_of(&stdout);
    let row = rows.as_array().and_then(|a| a.iter().find(|r| r["session"] == "ses_legacy")).unwrap_or_else(|| panic!("legacy session missing: {stdout}"));
    assert_eq!(row["first_prompt"], "legacy hello");
    assert_eq!(row["events"], 2);

    // `delete` accepts the id and removes it from the Tea home.
    let (code, stdout, stderr) = run(&root, &["sessions", "delete", "ses_legacy", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v = json_of(&stdout);
    assert_eq!(v["ok"], true);
    let deleted = v["deleted"].as_str().unwrap_or("").to_string();
    assert_eq!(Path::new(&deleted), new_events.parent().unwrap());
    assert!(!new_events.parent().unwrap().exists());
    let (code, stdout, _) = run(&root, &["sessions", "list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json_of(&stdout), serde_json::json!([]));
    let _ = std::fs::remove_dir_all(&root);
}
