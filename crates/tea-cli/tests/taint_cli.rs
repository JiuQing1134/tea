//! Integration tests for `te taint status|clear` (CLI side of the
//! `taint/cleared` event; the kernel semantics are covered in tea-core).

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_root(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tea_cli_taint_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("ws").join(".tea/sessions/ses_test")).unwrap();
    std::fs::create_dir_all(dir.join("cfg")).unwrap();
    dir
}

/// Run `te` in the temp workspace with an isolated Tea home (`TEA_CONFIG_DIR`).
fn run(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_te")).current_dir(root.join("ws")).env("TEA_CONFIG_DIR", root.join("cfg")).args(args).output().expect("run te");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

fn seed_tainted_session(root: &Path) {
    let events = concat!(
        "{\"v\":1,\"id\":\"evt_1\",\"seq\":1,\"ts\":\"2026-01-01T00:00:00Z\",\"session_id\":\"ses_test\",\"parent_id\":null,\"type\":\"session/started\",\"data\":{}}\n",
        "{\"v\":1,\"id\":\"evt_2\",\"seq\":2,\"ts\":\"2026-01-01T00:00:01Z\",\"session_id\":\"ses_test\",\"parent_id\":null,\"type\":\"taint/raised\",\"data\":{\"tool\":\"read\",\"call_id\":\"c1\",\"source\":\"injected_file_content\",\"detail\":\"untrusted\"}}\n",
    );
    std::fs::write(root.join("ws/.tea/sessions/ses_test/events.jsonl"), events).unwrap();
}

#[test]
fn taint_status_and_clear_roundtrip() {
    let root = temp_root("roundtrip");
    let ws = root.join("ws");
    seed_tainted_session(&root);

    // Default session = most recent session (legacy workspace log is migrated
    // into the Tea home on access).
    let (code, stdout, stderr) = run(&root, &["taint", "status", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(v["session"], "ses_test");
    assert_eq!(v["tainted"], true);
    assert_eq!(v["source"], "injected_file_content");
    assert_eq!(v["events"], 2);
    let new_events = tea_workspace::sessions::sessions_root_in(&root.join("cfg"), &ws).join("ses_test").join("events.jsonl");
    let reported_path = v["path"].as_str().unwrap_or("").to_string();
    assert_eq!(Path::new(&reported_path), new_events.as_path(), "legacy session must be read from the Tea home after migration");
    assert!(new_events.is_file());
    assert!(!ws.join(".tea/sessions/ses_test").exists(), "legacy session directory is cleaned after migration");

    let (code, stdout, stderr) = run(&root, &["taint", "clear", "--json", "--reason", "checked by user"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(v["cleared"], true);
    assert_eq!(v["was_tainted"], true);
    assert_eq!(v["reason"], "checked by user");
    assert_eq!(v["seq"], 3);

    // The event was appended to the session's JSONL log in the Tea home.
    let raw = std::fs::read_to_string(&new_events).unwrap();
    let lines: Vec<Value> = raw.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[2]["type"], "taint/cleared");
    assert_eq!(lines[2]["seq"], 3);
    assert_eq!(lines[2]["data"]["by"], "cli");
    assert_eq!(lines[2]["data"]["was_tainted"], true);

    // Status now reports untainted.
    let (code, stdout, _) = run(&root, &["taint", "status", "--json"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(v["tainted"], false);
    assert_eq!(v["events"], 3);

    // Clearing an already-untainted session is idempotent (still appends).
    let (code, stdout, _) = run(&root, &["taint", "clear", "--session", "ses_test", "--json"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(v["was_tainted"], false);
    assert_eq!(v["seq"], 4);

    // Human-readable status works too.
    let (code, stdout, _) = run(&root, &["taint", "status"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("not tainted"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn taint_unknown_session_is_an_error() {
    let root = temp_root("unknown");
    // Remove the seeded legacy session: no sessions at all.
    let _ = std::fs::remove_dir_all(root.join("ws/.tea/sessions/ses_test"));
    let (code, _stdout, stderr) = run(&root, &["taint", "status", "--session", "ses_missing"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("not found"), "stderr: {stderr}");
    let (code, _stdout, stderr) = run(&root, &["taint", "status"]);
    assert_ne!(code, 0, "no sessions at all must fail");
    assert!(stderr.contains("no sessions found"), "stderr: {stderr}");
    let _ = std::fs::remove_dir_all(&root);
}
