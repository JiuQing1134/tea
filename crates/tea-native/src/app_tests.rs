use super::*;

fn ev(seq: u64, t: &str, data: Value) -> Value {
    json!({"seq": seq, "ts": "2026-01-01T00:00:00Z", "session_id": "ses_t", "type": t, "data": data})
}

#[test]
fn ai_changes_track_pending_file_changes_across_accept_revert_and_readd() {
    let cfg = std::env::temp_dir().join(format!("tea_native_changes_cfg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cfg);
    std::fs::create_dir_all(&cfg).unwrap();
    let mut app = NativeApp::with_ctx_test(&egui::Context::default(), cfg.clone());

    // file/changed -> pending (path slashes normalized, handle/existed/tool kept).
    app.state.apply_event(&ev(
        10,
        "file/changed",
        json!({"call_id": "c1", "tool": "write", "path": "src\\a.rs", "handle": "h1", "existed": true, "scope_violation": false}),
    ));
    let list = app.ai_changes();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].path, "src/a.rs");
    assert_eq!(list[0].tool, "write");
    assert_eq!(list[0].handle.as_deref(), Some("h1"));
    assert!(list[0].existed);
    assert_eq!(list[0].call_id, "c1");
    assert_eq!(list[0].seq, 10);

    // change/accepted removes it (matching normalizes slashes).
    app.state.apply_event(&ev(11, "change/accepted", json!({"path": "src/a.rs"})));
    assert!(app.ai_changes().is_empty(), "accepted change leaves the pending list");

    // A brand-new file (existed = false, no handle) is kept with those flags.
    app.state.apply_event(&ev(12, "file/changed", json!({"call_id": "c2", "tool": "apply_patch", "path": "new.txt", "handle": null, "existed": false})));
    let list = app.ai_changes();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].path, "new.txt");
    assert!(!list[0].existed, "existed=false is preserved");
    assert!(list[0].handle.is_none());
    assert_eq!(list[0].tool, "apply_patch");

    // New change after reverted re-adds the path; history + live event lists merge by seq.
    app.history_events.push(ev(13, "file/changed", json!({"call_id": "c3", "tool": "edit", "path": "src/a.rs", "handle": "h3", "existed": true})));
    app.state.apply_event(&ev(14, "change/reverted", json!({"path": "new.txt", "existed": false})));
    let list = app.ai_changes();
    assert_eq!(list.len(), 1, "new.txt reverted, src/a.rs re-added");
    assert_eq!(list[0].path, "src/a.rs");
    assert_eq!(list[0].seq, 13, "re-added path carries the newest change seq");
    assert_eq!(list[0].handle.as_deref(), Some("h3"));

    // History duplicate of a live event is deduped by seq; newest change first.
    app.history_events.push(ev(13, "file/changed", json!({"call_id": "c3", "tool": "edit", "path": "src/a.rs", "handle": "h3", "existed": true})));
    app.state.apply_event(&ev(15, "file/changed", json!({"call_id": "c4", "tool": "write", "path": "b.rs", "handle": "h4", "existed": true})));
    let list = app.ai_changes();
    assert_eq!(list.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), vec!["b.rs", "src/a.rs"]);
    assert_eq!(list[0].seq, 15);
    assert_eq!(list[1].seq, 13);

    let _ = std::fs::remove_dir_all(&cfg);
}

/// Accepting or reverting is about all pending edits of a file, so the diff has to start
/// from what the file was before the first of them.
#[test]
fn ai_changes_of_a_file_add_up() {
    let changed = |seq: u64, tool: &str, before: Value, after: Value| {
        ev(seq, "file/changed", json!({"call_id": "c", "tool": tool, "path": "a.rs", "handle": before, "existed": !before.is_null(), "after": after}))
    };
    let edits = [changed(1, "edit", json!("h1"), json!("h2")), changed(2, "write", json!("h2"), json!("h3"))];
    let list = fold_ai_changes(&edits, &[]);
    assert_eq!(list.len(), 1);
    assert_eq!((list[0].handle.as_deref(), list[0].existed, list[0].tool.as_str(), list[0].seq), (Some("h1"), true, "write", 2));

    // A file that the AI created stays a new one.
    let created = [changed(1, "write", json!(null), json!("h1")), changed(2, "edit", json!("h1"), json!("h2"))];
    let list = fold_ai_changes(&created, &[]);
    assert_eq!((list[0].handle.as_deref(), list[0].existed), (None, false));

    // After a decision the count starts again.
    let accepted = [ev(3, "change/accepted", json!({"path": "a.rs"})), changed(4, "edit", json!("h3"), json!("h4"))];
    assert_eq!(fold_ai_changes(&edits, &accepted)[0].handle.as_deref(), Some("h3"));

    // Only the newest part of a long session is loaded. Then the event says where it began.
    let mut late = changed(9, "edit", json!("h8"), json!("h9"));
    late["data"]["original"] = json!({"handle": null, "existed": false});
    let list = fold_ai_changes(&[late], &[]);
    assert_eq!((list[0].handle.as_deref(), list[0].existed), (None, false));

    // The AI took its own change back.
    assert!(fold_ai_changes(&edits, &[changed(3, "revert", json!("h3"), json!("h1"))]).is_empty());
    assert!(fold_ai_changes(&created, &[changed(3, "apply_patch", json!("h2"), json!(null))]).is_empty());
}

#[test]
fn file_hits_ranked_by_name_then_score() {
    let mut hits = vec![
        json!({"path": "src/other.rs", "score": 40}),
        json!({"path": "src/mailer.rs", "score": 5}),
        json!({"path": "src/email_list.rs", "score": 30}),
        json!({"path": "docs/mail.txt", "score": 10}),
    ];
    rank_file_hits(&mut hits, "mail");
    let order: Vec<&str> = hits.iter().map(|v| v["path"].as_str().unwrap()).collect();
    // exact stem "mail" > stem prefix ("mailer") > name contains ("email_list") > fuzzy-only
    assert_eq!(order, vec!["docs/mail.txt", "src/mailer.rs", "src/email_list.rs", "src/other.rs"]);
}

#[test]
fn symbol_hits_ranked_by_tier_then_length() {
    let mut hits = vec![
        json!({"name": "handle_mail", "kind": "fn", "path": "a.rs", "line": 1, "col": 1}),
        json!({"name": "mailer", "kind": "fn", "path": "a.rs", "line": 2, "col": 1}),
        json!({"name": "mail", "kind": "fn", "path": "a.rs", "line": 3, "col": 1}),
    ];
    rank_symbol_hits(&mut hits, "mail");
    let order: Vec<&str> = hits.iter().map(|v| v["name"].as_str().unwrap()).collect();
    assert_eq!(order, vec!["mail", "mailer", "handle_mail"]);
}

#[test]
fn folder_picker_guard_allows_only_one_open_dialog() {
    let mut open = false;
    assert!(begin_folder_picker(&mut open), "first trigger spawns the picker");
    assert!(open);
    assert!(!begin_folder_picker(&mut open), "second trigger must raise the existing picker, not spawn another");
    assert!(open, "the guard stays set until FolderPicked arrives");
    // `UiMsg::FolderPicked` clears the flag, after which a new picker may be opened.
    open = false;
    assert!(begin_folder_picker(&mut open), "after the picker closed a new one can open");
    assert!(open);
}

#[test]
fn left_view_keys_round_trip_and_legacy_changes_maps_to_source_control() {
    for v in [
        LeftView::Skills,
        LeftView::Plugins,
        LeftView::Files,
        LeftView::SourceControl,
        LeftView::Items,
        LeftView::Memory,
        LeftView::Chats,
        LeftView::Agents,
        LeftView::Team,
    ] {
        assert_eq!(LeftView::from_key(v.key()), v);
    }
    assert_eq!(LeftView::Chats.key(), "chats");
    assert_eq!(LeftView::Chats.label_key(), "Chats");
    assert_eq!(LeftView::Team.key(), "team");
    assert_eq!(LeftView::from_key(" TEAM "), LeftView::Team);
    assert_eq!(LeftView::Team.label_key(), "Team");
    assert_eq!(LeftView::SourceControl.key(), "source_control");
    assert_eq!(LeftView::from_key("changes"), LeftView::SourceControl, "round-30 persisted `changes` maps to Source Control");
    assert_eq!(LeftView::from_key(" CHANGES "), LeftView::SourceControl);
    assert_eq!(LeftView::from_key("items"), LeftView::Items);
    assert_eq!(LeftView::from_key("memory"), LeftView::Memory);
    assert_eq!(LeftView::from_key("nonsense"), LeftView::Skills);
    assert_eq!(LeftView::default(), LeftView::Skills);
    assert_eq!(LeftView::Memory.label_key(), "Memory");
    assert_eq!(LeftView::SourceControl.label_key(), "Source Control");
}

#[test]
fn step_timeout_is_clamped_to_one_hour() {
    assert_eq!(clamp_step_timeout_secs(120), 120);
    assert_eq!(clamp_step_timeout_secs(0), 0, "0 keeps meaning no limit");
    assert_eq!(clamp_step_timeout_secs(3600), 3600);
    assert_eq!(clamp_step_timeout_secs(99_999), 3600);
}

#[test]
fn project_command_detects_common_project_types() {
    let tmp = |tag: &str| {
        let d = std::env::temp_dir().join(format!("tea_native_proj_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    };
    // Unknown project type.
    let empty = tmp("empty");
    assert_eq!(project_command(&empty, ProjectAction::Build), Err("No project type detected"));
    assert_eq!(project_command(&empty, ProjectAction::Run), Err("No project type detected"));
    let _ = std::fs::remove_dir_all(&empty);

    // Cargo.toml.
    let rust = tmp("rust");
    std::fs::write(rust.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    assert_eq!(project_command(&rust, ProjectAction::Build).as_deref(), Ok("cargo build"));
    assert_eq!(project_command(&rust, ProjectAction::Run).as_deref(), Ok("cargo run"));
    assert_eq!(project_command(&rust, ProjectAction::Test).as_deref(), Ok("cargo test"));
    let _ = std::fs::remove_dir_all(&rust);

    // package.json.
    let node = tmp("node");
    std::fs::write(node.join("package.json"), "{}").unwrap();
    assert_eq!(project_command(&node, ProjectAction::Build).as_deref(), Ok("npm run build"));
    assert_eq!(project_command(&node, ProjectAction::Run).as_deref(), Ok("npm start"));
    assert_eq!(project_command(&node, ProjectAction::Test).as_deref(), Ok("npm test"));
    let _ = std::fs::remove_dir_all(&node);

    // CMakeLists.txt.
    let cmake = tmp("cmake");
    std::fs::write(cmake.join("CMakeLists.txt"), "project(x)\n").unwrap();
    assert_eq!(project_command(&cmake, ProjectAction::Build).as_deref(), Ok("cmake --build build"));
    assert_eq!(project_command(&cmake, ProjectAction::Run).as_deref(), Ok("cmake --build build"));
    assert_eq!(project_command(&cmake, ProjectAction::Test).as_deref(), Ok("ctest --test-dir build"));
    let _ = std::fs::remove_dir_all(&cmake);

    // main.py only.
    let py = tmp("py_main");
    std::fs::write(py.join("main.py"), "print('hi')\n").unwrap();
    assert_eq!(project_command(&py, ProjectAction::Build), Err("No build command for this project"));
    assert_eq!(project_command(&py, ProjectAction::Run).as_deref(), Ok("python main.py"));
    assert_eq!(project_command(&py, ProjectAction::Test).as_deref(), Ok("pytest"));
    let _ = std::fs::remove_dir_all(&py);

    // pyproject.toml without main.py.
    let pyproj = tmp("py_pyproject");
    std::fs::write(pyproj.join("pyproject.toml"), "[project]\nname = \"x\"\n").unwrap();
    assert_eq!(project_command(&pyproj, ProjectAction::Build), Err("No build command for this project"));
    assert_eq!(project_command(&pyproj, ProjectAction::Run), Err("No run command for this project"));
    assert_eq!(project_command(&pyproj, ProjectAction::Test).as_deref(), Ok("pytest"));
    let _ = std::fs::remove_dir_all(&pyproj);
}
