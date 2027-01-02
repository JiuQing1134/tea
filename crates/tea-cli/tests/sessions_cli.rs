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
    assert!(v["reclaimed_bytes"].as_u64().unwrap_or(0) > 0, "delete reports reclaimed bytes: {v}");
    assert!(v["waited_ms"].is_u64(), "delete reports waited_ms: {v}");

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
fn listing_is_read_only_even_with_an_empty_home_log() {
    let root = temp_root("list_collision");
    let ws = root.join("ws");
    let legacy = ws.join(".tea/sessions/ses_a/events.jsonl");
    let home = tea_workspace::sessions::sessions_root_in(&root.join("cfg"), &ws).join("ses_a/events.jsonl");
    let mut log = tea_protocol::EventLog::new("ses_a");
    log.emit("message/user", serde_json::json!({"content":"only saved request"}));
    let original = log.to_ndjson() + "\n";
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, &original).unwrap();
    let (code, stdout, stderr) = run(&root, &["sessions", "list", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(json_of(&stdout)[0]["first_prompt"], "only saved request");
    assert!(!home.exists());
    std::fs::create_dir_all(home.parent().unwrap()).unwrap();
    std::fs::write(&home, "").unwrap();
    let (code, stdout, stderr) = run(&root, &["sessions", "list", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(std::fs::read_to_string(&legacy).unwrap(), original);
    assert_eq!(std::fs::metadata(&home).unwrap().len(), 0);
    // On macOS the folder for temporary files is behind a link, which `te` resolves.
    let reported = std::fs::canonicalize(json_of(&stdout)[0]["legacy_copy"].as_str().unwrap()).unwrap();
    assert_eq!(reported, std::fs::canonicalize(&legacy).unwrap());
    std::fs::remove_dir_all(root).unwrap();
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

fn write_session_events(sessions_root: &Path, session_id: &str, events: &str) {
    let dir = sessions_root.join(session_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("events.jsonl"), events).unwrap();
}

fn event_line(session_id: &str, seq: u64, kind: &str, data: Value) -> String {
    serde_json::json!({
        "v": 1,
        "id": format!("evt_{seq}"),
        "seq": seq,
        "ts": format!("2026-01-01T00:00:{seq:02}Z"),
        "session_id": session_id,
        "parent_id": null,
        "type": kind,
        "data": data,
    })
    .to_string()
}

#[test]
fn search_supports_filters_within_stream_legacy_keys_and_gc_collects_tombstones() {
    let root = temp_root("search_ext");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let sessions_root = tea_workspace::sessions::sessions_root_in(&cfg, &ws);
    let alpha_events = [
        event_line(
            "ses_alpha",
            1,
            "session/created",
            serde_json::json!({"cwd": ws.display().to_string(), "model": "mock", "provider": "mock", "title": "Widget Cache Design"}),
        ),
        event_line("ses_alpha", 2, "message/user", serde_json::json!({"content": "please refactor the widget cache alpha layer"})),
        event_line(
            "ses_alpha",
            3,
            "message/assistant",
            serde_json::json!({"blocks": [{"type": "text", "text": "the widget cache is refactored with alpha support"}]}),
        ),
    ]
    .join("\n")
        + "\n";
    write_session_events(&sessions_root, "ses_alpha", &alpha_events);
    let beta_events = [
        event_line("ses_beta", 1, "session/created", serde_json::json!({"cwd": ws.display().to_string(), "model": "mock", "provider": "mock"})),
        event_line("ses_beta", 2, "message/user", serde_json::json!({"content": "unrelated beta prompt"})),
        event_line("ses_beta", 3, "message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": "widget only mentioned by the assistant"}]})),
    ]
    .join("\n")
        + "\n";
    write_session_events(&sessions_root, "ses_beta", &beta_events);

    // 1) JSON hits keep the legacy keys (`session_id`, `seq`, `kind`, `snippet`) plus the superset.
    let (code, stdout, stderr) = run(&root, &["sessions", "search", "widget", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v = json_of(&stdout);
    let hits = v["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2, "{stdout}");
    let alpha = hits.iter().find(|h| h["session_id"] == "ses_alpha").unwrap_or_else(|| panic!("alpha hit missing: {stdout}"));
    assert_eq!(alpha["kind"], "title");
    assert_eq!(alpha["seq"], alpha["best_seq"]);
    assert_eq!(alpha["seq"], 1);
    assert!(alpha["snippet"].as_str().unwrap().to_lowercase().contains("widget"));
    for key in ["session_id", "seq", "kind", "snippet", "score", "title", "updated_at", "spans", "snippet_start", "best_seq", "match_count"] {
        assert!(alpha.get(key).is_some(), "hit missing `{key}`: {alpha}");
    }
    assert!(alpha["match_count"].as_u64().unwrap() >= 1);
    assert!(alpha["spans"].is_array());
    assert!(v.get("within").is_none(), "within is only added with --within: {stdout}");

    // 2) --session restricts to one session id.
    let (code, stdout, stderr) = run(&root, &["sessions", "search", "widget", "--session", "ses_beta", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v = json_of(&stdout);
    let hits = v["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{stdout}");
    assert_eq!(hits[0]["session_id"], "ses_beta");

    // 3) --fields restricts matching docs (beta only mentions widget in the assistant message).
    let (code, stdout, stderr) = run(&root, &["sessions", "search", "widget", "--fields", "user", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v = json_of(&stdout);
    let hits = v["hits"].as_array().unwrap();
    assert!(hits.iter().any(|h| h["session_id"] == "ses_alpha"), "{stdout}");
    assert!(!hits.iter().any(|h| h["session_id"] == "ses_beta"), "{stdout}");
    let (code, _, stderr) = run(&root, &["sessions", "search", "widget", "--fields", "bogus"]);
    assert_ne!(code, 0, "unknown field must fail");
    assert!(stderr.contains("unknown search field"), "{stderr}");

    // 4) --within adds per-document hits under `within`.
    let (code, stdout, stderr) = run(&root, &["sessions", "search", "widget", "--within", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v = json_of(&stdout);
    let docs = v["within"]["ses_alpha"].as_array().unwrap_or_else(|| panic!("within missing: {stdout}"));
    let seqs: Vec<u64> = docs.iter().map(|d| d["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, vec![1, 2, 3], "within hits are ordered by seq asc: {stdout}");
    let fields: Vec<&str> = docs.iter().map(|d| d["field"].as_str().unwrap()).collect();
    assert_eq!(fields, vec!["title", "user", "assistant"]);
    assert!(docs[0].get("spans").is_some() && docs[0].get("score").is_some());

    // 5) --within text output: session hit lines, then indented within lines.
    let (code, stdout, stderr) = run(&root, &["sessions", "search", "widget", "--within", "--session", "ses_alpha"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(lines.iter().any(|l| l.starts_with("ses_alpha  1  title  ")), "{stdout}");
    assert!(lines.iter().any(|l| l.starts_with("  1  title  ")), "{stdout}");
    assert!(lines.iter().any(|l| l.starts_with("  2  user  ")), "{stdout}");
    assert!(lines.iter().any(|l| l.starts_with("  3  assistant  ")), "{stdout}");

    // 6) --stream prints one JSON frame per line: session_hits, within_session, done.
    let (code, stdout, stderr) = run(&root, &["sessions", "search", "widget", "--within", "--stream"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let frames: Vec<Value> = stdout.lines().map(json_of).collect();
    assert!(!frames.is_empty(), "{stdout}");
    let last = frames.last().unwrap();
    assert_eq!(last["type"], "done");
    assert!(last["elapsed_ms"].is_u64());
    assert!(last["truncated"].is_boolean());
    let first = &frames[0];
    assert_eq!(first["type"], "session_hits");
    assert!(first["hits"].as_array().unwrap().iter().all(|h| h.get("seq").is_some() && h.get("best_seq").is_some() && h.get("session_id").is_some()));
    let within_frame = frames
        .iter()
        .find(|f| f["type"] == "within_session" && f["session_id"] == "ses_alpha")
        .unwrap_or_else(|| panic!("no within_session frame for ses_alpha: {stdout}"));
    assert_eq!(within_frame["hits"].as_array().unwrap().len(), 3);

    // 7) Empty query matches the old behavior: "no session matches" text / {"hits":[]} JSON, exit 0.
    let (code, stdout, _) = run(&root, &["sessions", "search", ""]);
    assert_eq!(code, 0);
    assert!(stdout.contains("no session matches for"), "{stdout}");
    let (code, stdout, _) = run(&root, &["sessions", "search", "", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json_of(&stdout), serde_json::json!({"hits": []}));

    // 8) `sessions gc` finishes pending tombstones and reports the ids.
    write_session_events(&sessions_root, "ses_gc", &(event_line("ses_gc", 1, "message/user", serde_json::json!({"content": "tombstoned session"})) + "\n"));
    tea_workspace::registry::append_registry_event(
        &sessions_root,
        tea_workspace::registry::RegistryEvent::SessionDeleting { session_id: "ses_gc".into(), actor: "tester".into(), reason: Some("delete".into()) },
    )
    .unwrap();
    // Tombstoned sessions are hidden from search before gc.
    let (code, stdout, _) = run(&root, &["sessions", "search", "tombstoned", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json_of(&stdout)["hits"].as_array().unwrap().len(), 0, "{stdout}");
    let (code, stdout, stderr) = run(&root, &["sessions", "gc", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(json_of(&stdout), serde_json::json!({"finished": ["ses_gc"]}));
    assert!(!sessions_root.join("ses_gc").exists(), "gc removes the tombstoned session directory");
    let (code, stdout, stderr) = run(&root, &["sessions", "gc"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("no tombstones to collect"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn delete_reports_busy_session_and_gc_finishes_after_writer_releases() {
    let root = temp_root("busy");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let events_path = tea_workspace::sessions::sessions_root_in(&cfg, &ws).join("ses_busy").join("events.jsonl");

    // Hold the session writer lock through a live EventLog (like a running turn).
    let mut log = tea_protocol::EventLog::with_file("ses_busy", &events_path).unwrap();
    log.emit("session/created", serde_json::json!({"cwd": ws.display().to_string(), "model": "mock", "provider": "mock"}));
    log.emit("message/user", serde_json::json!({"content": "busy session body"}));
    assert!(log.holds_writer_lock(), "test must hold the session writer lock");

    let (code, _, stderr) = run(&root, &["sessions", "delete", "ses_busy", "--timeout", "60", "--json"]);
    assert_ne!(code, 0, "busy delete must exit non-zero: {stderr}");
    assert!(stderr.contains("session is busy (a writer holds the lock after"), "{stderr}");
    assert!(stderr.contains("a tombstone remains, retry or run te sessions gc"), "{stderr}");
    assert!(events_path.is_file(), "busy delete leaves the session directory for gc");

    // A tombstoned session is hidden from list/search until collected.
    let (code, stdout, _) = run(&root, &["sessions", "list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json_of(&stdout), serde_json::json!([]));

    // Releasing the writer lets `sessions gc` finish the deletion.
    drop(log);
    let (code, stdout, stderr) = run(&root, &["sessions", "gc", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(json_of(&stdout), serde_json::json!({"finished": ["ses_busy"]}));
    assert!(!events_path.parent().unwrap().exists(), "gc removes the tombstoned session directory");
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// Registry registration, fork ancestry and delete cascade
// ---------------------------------------------------------------------------

/// Like [`run`], with an isolated Team board directory at `<root>/team`
/// (`TEA_TEAM_DIR`).
fn run_with_team(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_te"))
        .current_dir(root.join("ws"))
        .env("TEA_CONFIG_DIR", root.join("cfg"))
        .env("TEA_TEAM_DIR", root.join("team"))
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("TEA_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .args(args)
        .output()
        .expect("run te");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

fn registry_records(sessions_root: &Path) -> Vec<tea_workspace::registry::RegistryRecord> {
    let path = sessions_root.join(tea_workspace::registry::REGISTRY_FILENAME);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read registry {}: {e}", path.display()));
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn seed_session(sessions_root: &Path, session: &str) {
    write_session_events(
        sessions_root,
        session,
        &(event_line(session, 1, "session/created", serde_json::json!({"cwd": "/ws", "model": "mock", "provider": "mock"})) + "\n"),
    );
}

/// Fake Team board: member `tea:<session>` owns T-1 (in_progress) and T-2
/// (done); `user` owns T-3 (in_progress).
fn seed_team_board(team_dir: &Path, session: &str) {
    use tea_team::{Board, MemberJoin, NewTask, TaskPatch, TaskStatus};
    let board = Board::open(team_dir).expect("open team board");
    let member = format!("tea:{session}");
    board
        .join_member(&MemberJoin {
            member_id: member.clone(),
            vendor: "tea".into(),
            name: "Tea agent".into(),
            attached: true,
            session_key: None,
            session_id: Some(session.to_string()),
            cwd: None,
            branch: None,
            worktree: None,
        })
        .expect("join member");
    let t1 = board.task_create("user", &NewTask { title: "Active work".into(), description: "in progress".into(), ..Default::default() }).expect("create T-1");
    board
        .task_update(&member, &t1.id, t1.rev, &TaskPatch { owner: Some(Some(member.clone())), status: Some(TaskStatus::InProgress), ..Default::default() })
        .expect("claim T-1");
    let t2 = board.task_create("user", &NewTask { title: "Finished work".into(), description: "done".into(), ..Default::default() }).expect("create T-2");
    board
        .task_update(&member, &t2.id, t2.rev, &TaskPatch { owner: Some(Some(member.clone())), status: Some(TaskStatus::Done), ..Default::default() })
        .expect("claim + finish T-2");
    let t3 = board.task_create("user", &NewTask { title: "Other work".into(), description: "other".into(), ..Default::default() }).expect("create T-3");
    board
        .task_update("user", &t3.id, t3.rev, &TaskPatch { owner: Some(Some("user".into())), status: Some(TaskStatus::InProgress), ..Default::default() })
        .expect("assign T-3");
}

/// Fake orchestrator store: `T-1` running on `session`, `T-2` running on
/// another session, `T-3` done on `session`.
fn seed_orchestrator_store(ws: &Path, session: &str) {
    let dir = ws.join(".tea");
    std::fs::create_dir_all(&dir).unwrap();
    let task = |id: &str, sid: &str, status: &str| {
        serde_json::json!({
            "id": id,
            "item_id": "item_1",
            "title": format!("task {id}"),
            "prompt": "do it",
            "status": status,
            "session_id": sid,
            "created_at": 1_700_000_000u64,
            "updated_at": 1_700_000_000u64,
            "model": "mock",
        })
    };
    let data = serde_json::json!({
        "items": [],
        "tasks": [
            task("T-1", session, "running"),
            task("T-2", "ses_other", "running"),
            task("T-3", session, "done"),
        ],
    });
    std::fs::write(dir.join("orchestrator.json"), serde_json::to_string_pretty(&data).unwrap()).unwrap();
}

/// Fake agent hub state: directives + worktree entry keyed `tea:<session>`,
/// plus an unrelated `tea:ses_other` directive.
fn seed_agents_state(cfg: &Path, session: &str) {
    let directive = serde_json::json!({
        "goal": "finish",
        "auto_continue": true,
        "max_nudges": 8,
        "nudges": 0,
        "active": true,
        "completed": false,
        "last_busy": false,
    });
    let mut directives = serde_json::Map::new();
    directives.insert(format!("tea:{session}"), directive.clone());
    directives.insert("tea:ses_other".to_string(), directive);
    let mut worktrees = serde_json::Map::new();
    worktrees.insert(format!("tea:{session}"), serde_json::json!({"path": "/tmp/wt", "branch": "tea/t"}));
    let state = serde_json::json!({
        "version": 1,
        "directives": directives,
        "claude_bg": {},
        "codex_owned": [],
        "worktrees": worktrees,
    });
    std::fs::write(cfg.join("agents-state.json"), serde_json::to_string_pretty(&state).unwrap()).unwrap();
}

#[test]
fn new_sessions_register_and_fork_records_parent_and_fork_event() {
    let root = temp_root("registry_fork");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let sessions_root = tea_workspace::sessions::sessions_root_in(&cfg, &ws);

    // Headless `te run` registers its new session in registry.jsonl.
    let (code, _stdout, stderr) = run(&root, &["run", "--provider", "mock", "--task", "hello registry", "--no-plan", "--no-verify"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let events_line = stderr.lines().find_map(|l| l.strip_prefix("events: ")).unwrap_or_else(|| panic!("no events path in stderr: {stderr}"));
    let events_path = PathBuf::from(events_line.trim());
    let source_id = events_path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()).expect("session id in path").to_string();

    let recs = registry_records(&sessions_root);
    let source = recs
        .iter()
        .find_map(|r| match &r.event {
            tea_workspace::registry::RegistryEvent::SessionRegistered { session_id, path, parent_id, cwd, title } if session_id == &source_id => {
                Some((path.clone(), parent_id.clone(), cwd.clone(), title.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("new session {source_id} not registered: {recs:?}"));
    assert_eq!(source.0, events_path.display().to_string(), "registered path is the events path");
    assert!(source.1.is_none(), "top-level session has no parent");
    assert!(source.2.as_deref().is_some_and(|c| c.replace('\\', "/").ends_with("/ws")), "cwd recorded: {source:?}");
    assert_eq!(source.3.as_deref(), Some("hello registry"), "task prompt used as title");

    // Fork: the new session is registered with the source as parent, and a
    // SessionForked event records the branch point.
    let (code, stdout, stderr) = run(&root, &["sessions", "fork", &source_id, "--upto", "1", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let fork = json_of(&stdout);
    let new_id = fork["session"].as_str().expect("fork session id").to_string();
    let new_path = fork["path"].as_str().expect("fork path").to_string();
    let recs = registry_records(&sessions_root);
    let child = recs
        .iter()
        .find_map(|r| match &r.event {
            tea_workspace::registry::RegistryEvent::SessionRegistered { session_id, path, parent_id, .. } if session_id == &new_id => {
                Some((path.clone(), parent_id.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("forked session {new_id} not registered: {recs:?}"));
    assert_eq!(child.0, new_path);
    assert_eq!(child.1.as_deref(), Some(source_id.as_str()), "forked session parent_id is the source session");
    let forked = recs
        .iter()
        .find_map(|r| match &r.event {
            tea_workspace::registry::RegistryEvent::SessionForked { session_id, from, at_seq } if session_id == &new_id => Some((from.clone(), *at_seq)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("SessionForked event missing for {new_id}: {recs:?}"));
    assert_eq!(forked, (source_id.clone(), 1));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn delete_cascade_cleans_team_board_orchestrator_and_agent_state() {
    let root = temp_root("delete_cascade");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let sid = "ses_cascade";
    let member = format!("tea:{sid}");
    let sessions_root = tea_workspace::sessions::sessions_root_in(&cfg, &ws);
    seed_session(&sessions_root, sid);
    seed_team_board(&root.join("team"), sid);
    seed_orchestrator_store(&ws, sid);
    seed_agents_state(&cfg, sid);

    let ws_s = ws.to_string_lossy().to_string();
    let (code, stdout, stderr) = run_with_team(&root, &["sessions", "delete", sid, "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(json_of(&stdout)["ok"], true);
    assert!(!sessions_root.join(sid).exists(), "session directory removed");

    // Team board: active task released with a note, done/other tasks untouched,
    // the session's member marked offline.
    let snap = tea_team::Board::open(root.join("team")).unwrap().snapshot().unwrap();
    let active = &snap.tasks["T-1"];
    assert!(active.owner.is_none(), "owned non-terminal task released: {active:?}");
    assert_eq!(active.status, tea_team::TaskStatus::InProgress, "release keeps the task status");
    assert_eq!(active.comments.last().map(|c| c.text.as_str()), Some("owner session deleted"));
    assert_eq!(snap.tasks["T-2"].owner.as_deref(), Some(member.as_str()), "terminal (done) task untouched");
    assert_eq!(snap.tasks["T-3"].owner.as_deref(), Some("user"), "other owners untouched");
    assert_eq!(snap.members[&member].status, tea_team::MemberStatus::Offline, "member marked offline");

    // Orchestrator store: tasks bound to the deleted session cancelled; others untouched.
    let store = tea_orchestrator::Store::open(&ws).unwrap();
    let tasks = store.data().tasks.clone();
    let by_id = |id: &str| tasks.iter().find(|t| t.id == id).unwrap_or_else(|| panic!("task {id} missing: {tasks:?}"));
    assert_eq!(by_id("T-1").status, tea_orchestrator::TaskStatus::Cancelled);
    assert!(by_id("T-1").finished_at.is_some(), "cancelled task gets finished_at");
    assert_eq!(by_id("T-2").status, tea_orchestrator::TaskStatus::Running, "other session's task untouched");
    assert_eq!(by_id("T-3").status, tea_orchestrator::TaskStatus::Done, "terminal task untouched");
    drop(store);

    // Agent hub state: only the `tea:<sid>` entries are dropped.
    let state: Value = serde_json::from_str(&std::fs::read_to_string(cfg.join("agents-state.json")).unwrap()).unwrap();
    let directives = state["directives"].as_object().unwrap();
    assert!(!directives.contains_key(&member), "directive for deleted session dropped: {state}");
    assert!(directives.contains_key("tea:ses_other"), "other directives kept: {state}");
    assert!(!state["worktrees"].as_object().unwrap().contains_key(&member), "worktree entry dropped: {state}");
    assert_eq!(state["version"], 1, "unrelated fields preserved");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn delete_no_cascade_leaves_team_board_orchestrator_and_agent_state_untouched() {
    let root = temp_root("delete_no_cascade");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let sid = "ses_keep";
    let member = format!("tea:{sid}");
    let sessions_root = tea_workspace::sessions::sessions_root_in(&cfg, &ws);
    seed_session(&sessions_root, sid);
    seed_team_board(&root.join("team"), sid);
    seed_orchestrator_store(&ws, sid);
    seed_agents_state(&cfg, sid);

    let ws_s = ws.to_string_lossy().to_string();
    let (code, stdout, stderr) = run_with_team(&root, &["sessions", "delete", sid, "--no-cascade", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(json_of(&stdout)["ok"], true);
    assert!(!sessions_root.join(sid).exists(), "session directory still removed");

    let snap = tea_team::Board::open(root.join("team")).unwrap().snapshot().unwrap();
    assert_eq!(snap.tasks["T-1"].owner.as_deref(), Some(member.as_str()), "--no-cascade must not release owned tasks");
    assert_ne!(snap.members[&member].status, tea_team::MemberStatus::Offline, "--no-cascade must not take the member offline");

    let store = tea_orchestrator::Store::open(&ws).unwrap();
    let tasks = store.data().tasks.clone();
    let running = tasks.iter().find(|t| t.id == "T-1").expect("T-1");
    assert_eq!(running.status, tea_orchestrator::TaskStatus::Running, "--no-cascade must not cancel orchestrator tasks");
    drop(store);

    let state: Value = serde_json::from_str(&std::fs::read_to_string(cfg.join("agents-state.json")).unwrap()).unwrap();
    assert!(state["directives"].as_object().unwrap().contains_key(&member), "--no-cascade must not drop directives");
    assert!(state["worktrees"].as_object().unwrap().contains_key(&member), "--no-cascade must not drop worktrees");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn sessions_list_exposes_user_and_agent_titles() {
    let root = temp_root("titles");
    let ws = root.join("ws");
    let ws_s = ws.to_string_lossy().to_string();

    // A mock run creates one session in the Tea home.
    let (code, _out, stderr) = run(&root, &["run", "--provider", "mock", "--task", "explain the widget", "--no-plan", "--no-verify"]);
    assert_eq!(code, 0, "stderr: {stderr}");

    let list = |root: &Path, ws_s: &str| -> Vec<Value> {
        let (code, stdout, stderr) = run(root, &["sessions", "list", "--json", "--cwd", ws_s]);
        assert_eq!(code, 0, "stderr: {stderr}");
        json_of(&stdout).as_array().cloned().unwrap_or_default()
    };
    let rows = list(&root, &ws_s);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert!(row["title"].is_null(), "no title before the agent or user names it: {}", row["title"]);
    assert_eq!(row["renamed"], false);
    let session_id = row["session"].as_str().unwrap().to_string();
    let dir = PathBuf::from(row["dir"].as_str().expect("session dir in list row"));
    assert_eq!(dir.file_name().and_then(|s| s.to_str()), Some(session_id.as_str()));

    // The agent's summarised title lives in a `session/titled` event.
    let log_path = tea_workspace::sessions::session_log_file_in_dir(&dir).expect("session log");
    let mut log = tea_protocol::EventLog::with_file(session_id.clone(), &log_path).unwrap();
    log.emit("session/titled", serde_json::json!({"title": "Widget explanation", "model": "mock"}));
    drop(log);
    let rows = list(&root, &ws_s);
    assert_eq!(rows[0]["title"], "Widget explanation");
    assert_eq!(rows[0]["renamed"], false);

    // A user rename (`title.json` in the session directory) wins over the agent title.
    tea_workspace::sessions::write_session_title(&dir, "My renamed chat").unwrap();
    assert_eq!(tea_workspace::sessions::read_session_title(&dir).as_deref(), Some("My renamed chat"));
    let rows = list(&root, &ws_s);
    assert_eq!(rows[0]["title"], "My renamed chat");
    assert_eq!(rows[0]["renamed"], true);

    // Clearing the rename falls back to the agent title.
    tea_workspace::sessions::write_session_title(&dir, "   ").unwrap();
    assert!(tea_workspace::sessions::read_session_title(&dir).is_none());
    let rows = list(&root, &ws_s);
    assert_eq!(rows[0]["title"], "Widget explanation");
    assert_eq!(rows[0]["renamed"], false);
    let _ = std::fs::remove_dir_all(&root);
}
