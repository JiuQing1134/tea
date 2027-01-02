use super::*;
use crate::app::{FileBuf, Pending};

#[test]
fn command_only_changes_appear_without_revert_and_skip_git() {
    use serde_json::json;
    let ws = temp_dir("command_changes_ws");
    std::fs::write(ws.join("generated.rs"), "fn generated() {}\n").unwrap();
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = temp_dir("command_changes_cfg");
    h.app.root_path = Some(ws.clone());
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.sidebar_open = true;
    h.app.left_view = LeftView::SourceControl;
    h.app.state.apply_event(&json!({"seq": 1, "type": "workspace/changed", "data": {
        "tool": "shell", "from_git": true, "files": [{"path": "checkout.rs"}]
    }}));
    h.app.state.apply_event(&json!({"seq": 2, "type": "workspace/changed", "data": {
        "tool": "shell", "from_git": false, "files": [{"path": "./generated.rs", "change": "created"}]
    }}));
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.ai_change_rects.len(), 1);
    assert_eq!(h.app.ai_change_rects[0].0, "generated.rs");
    assert!(h.app.ai_changes()[0].command_only);
    h.app.open_diff_change("generated.rs");
    h.step(vec![]);
    assert!(h.app.diff_button_rects.iter().any(|(key, _)| key == "accept"));
    assert!(!h.app.diff_button_rects.iter().any(|(key, _)| key == "revert"));
    h.app.state.apply_event(&json!({"seq": 3, "type": "change/accepted", "data": {"path": "generated.rs"}}));
    assert!(h.app.ai_changes().is_empty());
}

#[test]
fn commands_before_and_after_an_edit_keep_the_first_edit_preimage() {
    use serde_json::json;
    let mut h = Headless::new(1280.0, 800.0);
    h.app.state.apply_event(&json!({"seq": 1, "type": "workspace/changed", "data": {"tool": "shell", "files": [{"path": "a"}]}}));
    h.app.state.apply_event(&json!({"seq": 2, "type": "file/changed", "data": {"path": "a", "handle": "old", "after": "new"}}));
    h.app.state.apply_event(&json!({"seq": 3, "type": "workspace/changed", "data": {"tool": "shell", "files": [{"path": "a", "after": "fmt"}]}}));
    let changes = h.app.ai_changes();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].handle.as_deref(), Some("old"));
    assert!(!changes[0].command_only);
    assert_eq!(changes[0].seq, 3);
    h.app.state.apply_event(&json!({"seq": 4, "type": "workspace/changed", "data": {"tool": "shell", "files": [{"path": "a", "after": "old"}]}}));
    assert!(h.app.ai_changes().is_empty());
}

/// The size of the file does not tell whether the editor has all of its text.
#[test]
fn files_in_other_encodings_are_shown_and_stay_editable_after_a_revert() {
    use serde_json::json;
    let ws = temp_dir("encodings_ws");
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = temp_dir("encodings_cfg");
    h.app.root_path = Some(ws.clone());
    h.app.state.workspace = ws.to_string_lossy().to_string();
    for (name, bytes, text, truncated) in [
        ("gbk.c", b"// \xD6\xD0\xCE\xC4\n".to_vec(), "// 中文\n".to_string(), false),
        ("mark.c", b"\xEF\xBB\xBF// ok\n".to_vec(), "// ok\n".to_string(), false),
        ("utf16.c", b"o\0k\0\n\0".to_vec(), "ok\n".to_string(), false),
        // 450 KB on the disk, and 630 KB as UTF-8.
        ("long.c", b"\xD6\xD0\xCE\xC4,".repeat(90_000), "中文,".repeat(90_000), true),
    ] {
        std::fs::write(ws.join(name), bytes).unwrap();
        h.app.files.insert(name.into(), FileBuf { dirty: true, ..Default::default() });
        h.app.pending.insert("c1".into(), Pending::ChangeRevert { path: name.into(), editor: Some(String::new()) });
        h.app.handle_msg(
            crate::rpc::UiMsg::Record(
                json!({"type": "response", "id": "c1", "command": "change_revert", "success": true, "data": {"path": name, "reverted": true, "existed": true}}),
            ),
            &h.ctx,
        );
        let buf = &h.app.files[name];
        assert_eq!(h.app.diff_after[name], buf.content, "{name}");
        assert!(text.starts_with(&buf.content) && !buf.content.is_empty(), "{name}");
        assert_eq!((buf.truncated, buf.content.len() < text.len()), (truncated, truncated), "{name}");
    }
    let _ = std::fs::remove_dir_all(&ws);
}

/// An agent may change a file while it is open in the editor.
#[test]
fn saving_waits_for_an_agent_and_does_not_undo_its_work() {
    use tea_workspace::lock::acquire_workspace_lock;
    let ws = temp_dir("shared_ws");
    let memory = ws.join(".tea").join("MEMORY.md");
    std::fs::create_dir_all(memory.parent().unwrap()).unwrap();
    std::fs::write(&memory, "- old\n").unwrap();
    std::fs::write(ws.join("a.txt"), "old\n").unwrap();
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = temp_dir("shared_cfg");
    h.app.set_workspace(ws.to_string_lossy().to_string(), &h.ctx);
    h.app.open_file("a.txt");
    let edit = |h: &mut Headless| {
        let buf = h.app.files.get_mut("a.txt").unwrap();
        buf.content = "mine\n".into();
        buf.dirty = true;
        h.app.memory_text = "- mine\n".into();
    };
    for (target, save) in [(ws.join("a.txt"), (|app| app.save_file_path("a.txt")) as fn(&mut NativeApp)), (memory.clone(), |app| app.save_memory())] {
        edit(&mut h);
        let (locked, wait) = std::sync::mpsc::channel();
        let agent = std::thread::spawn({
            let (ws, target) = (ws.clone(), target.clone());
            move || {
                let _lock = acquire_workspace_lock(&ws, &target, "agent", "edit", std::time::Duration::from_secs(5)).unwrap();
                locked.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(300));
                std::fs::write(&target, "agent\n").unwrap();
            }
        });
        wait.recv().unwrap();
        save(&mut h.app);
        agent.join().unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "agent\n", "{}", target.display());
        assert_eq!(h.app.state.toasts.last().unwrap().level, "error");
    }
    // After a look at the new text, saving works again.
    h.app.load_memory();
    h.app.memory_text.push_str("mine\n");
    h.app.save_memory();
    h.app.memory_text.push_str("more\n");
    h.app.save_memory();
    assert_eq!(std::fs::read_to_string(&memory).unwrap(), "agent\nmine\nmore\n");
    let _ = std::fs::remove_dir_all(&ws);
}

/// A file that could not be read used to look empty, and was lost on saving.
#[test]
fn saving_the_memory_keeps_its_encoding_and_what_cannot_be_read() {
    let ws = temp_dir("memory_ws");
    let path = ws.join(".tea").join("MEMORY.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"- \xD6\xD0\xCE\xC4\n").unwrap();
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = temp_dir("memory_cfg");
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.load_memory();
    assert_eq!(h.app.memory_text, "- 中文\n");
    h.app.memory_text.push_str("- 文中\n");
    h.app.save_memory();
    assert_eq!(std::fs::read(&path).unwrap(), b"- \xD6\xD0\xCE\xC4\n- \xCE\xC4\xD6\xD0\n");

    let unreadable = b"\xff\xfe-\x00\x00\x00";
    std::fs::write(&path, unreadable).unwrap();
    h.app.load_memory();
    h.app.save_memory();
    assert!(h.app.memory_error.is_some());
    assert_eq!(std::fs::read(&path).unwrap(), unreadable);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn ai_change_review_lists_opens_diff_tab_and_accepts() {
    use serde_json::json;
    let cfg = temp_dir("changes_cfg");
    let ws = temp_dir("changes_ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/a.rs"), "let x = 2;\nlet y = 3;\n").unwrap();
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = cfg.clone();
    h.app.root_path = Some(ws.clone());
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.sidebar_open = true;
    h.app.left_view = LeftView::SourceControl;
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.changes.scope, "ai", "Source Control defaults to the AI changes scope");
    assert!(h.app.ai_changes().is_empty());
    assert!(h.app.ai_change_rects.is_empty(), "no pending rows in the empty state");

    // file/changed -> pending; a brand-new file (existed=false, no handle) is kept too.
    h.app.state.apply_event(&json!({"seq": 1, "type": "file/changed", "data": {"call_id": "c1", "tool": "write", "path": "src/a.rs", "handle": "h1", "existed": true, "scope_violation": false}}));
    h.app.state.apply_event(
        &json!({"seq": 2, "type": "file/changed", "data": {"call_id": "c2", "tool": "apply_patch", "path": "new.txt", "handle": null, "existed": false}}),
    );
    h.step(vec![]);
    let pending: Vec<(String, bool)> = h.app.ai_changes().into_iter().map(|c| (c.path, c.existed)).collect();
    assert_eq!(pending, vec![("new.txt".to_string(), false), ("src/a.rs".to_string(), true)], "newest change first; existed=false preserved");
    let rows: Vec<String> = h.app.ai_change_rects.iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(rows, vec!["new.txt", "src/a.rs"], "pending AI rows listed in the sidebar");
    let row = h.app.ai_change_rects.iter().find(|(p, _)| p == "src/a.rs").map(|(_, r)| *r).expect("src/a.rs row");
    assert!((row.height() - 24.0).abs() < 0.5, "AI change rows are 24 px high: {row:?}");

    // Clicking the row opens the Diff tab (id diff:<path>).
    h.click(row.center().x, row.center().y);
    assert_eq!(h.app.active_tab, "diff:src/a.rs", "clicking an AI change opens its Diff tab");
    assert!(h.app.tabs.iter().any(|t| t.id == "diff:src/a.rs" && t.kind == crate::app::TabKind::Diff));
    // No sidecar is running: no artifact fetch is launched, the "after" text comes from disk.
    assert!(!h.app.diff_loading.contains("src/a.rs"), "no artifact fetch without a running session");
    assert_eq!(h.app.diff_after.get("src/a.rs").map(String::as_str), Some("let x = 2;\nlet y = 3;\n"));
    h.app.diff_before.insert("src/a.rs".into(), "let x = 1;\nlet y = 3;\n".into());
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.diff_tab_rect.is_some(), "Diff tab fills the main column");
    assert!(h.app.diff_view_rect.is_some(), "Diff body laid out");
    let btns: Vec<String> = h.app.diff_button_rects.iter().map(|(k, _)| k.clone()).collect();
    assert!(btns.contains(&"accept".to_string()) && btns.contains(&"revert".to_string()), "Diff header exposes accept/revert: {btns:?}");

    // Confirm without a running session: toasts an error, never panics, change stays pending.
    let accept = h.app.diff_button_rects.iter().find(|(k, _)| k == "accept").map(|(_, r)| *r).expect("accept button rect");
    let toasts_before = h.app.state.toasts.len();
    h.click(accept.center().x, accept.center().y);
    assert!(h.app.state.toasts.len() > toasts_before, "clicking confirm without a session explains why");
    assert_eq!(h.app.state.toasts.last().map(|t| t.level.as_str()), Some("error"));
    assert!(h.app.ai_changes().iter().any(|c| c.path == "src/a.rs"), "failed confirm leaves the change pending");

    // existed=false change: empty pre-image directly, no RPC needed.
    h.app.open_diff_change("new.txt");
    assert_eq!(h.app.diff_before.get("new.txt").map(String::as_str), Some(""), "new file has an empty pre-image");
    h.step(vec![]);
    assert!(h.app.diff_view_rect.is_some());

    // change/accepted removes the path from the pending list; the open tab stays done.
    h.app.open_diff_change("src/a.rs");
    h.app.state.apply_event(&json!({"seq": 3, "type": "change/accepted", "data": {"path": "src/a.rs"}}));
    h.step(vec![]);
    assert!(h.app.ai_changes().iter().all(|c| c.path != "src/a.rs"), "accepted change leaves the pending list");
    assert_eq!(h.app.active_tab, "diff:src/a.rs");
    assert!(h.app.diff_view_rect.is_some(), "done Diff tab still renders");
    h.app.left_view = LeftView::SourceControl;
    h.step(vec![]);
    let rows: Vec<String> = h.app.ai_change_rects.iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(rows, vec!["new.txt"], "accepted change row disappears from the sidebar");

    // change/reverted removes the remaining one too.
    h.app.state.apply_event(&json!({"seq": 4, "type": "change/reverted", "data": {"path": "new.txt", "existed": false}}));
    h.step(vec![]);
    assert!(h.app.ai_changes().is_empty(), "reverted change leaves the pending list");
    assert!(h.app.ai_change_rects.is_empty());

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&cfg);
}
#[test]
fn saving_memory_does_not_remove_newer_entries() {
    let ws = temp_dir("memory_ws");
    let path = ws.join(".tea/MEMORY.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "- initial\n").unwrap();
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = temp_dir("memory_cfg");
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.load_memory();
    assert_eq!(h.app.memory_text, "- initial\n");
    h.app.memory_text.push_str("- local\n");
    std::fs::write(&path, "- initial\n- from other window\n").unwrap();
    h.app.save_memory();
    let disk = std::fs::read_to_string(&path).unwrap();
    assert!(disk.contains("from other window"), "unexpected overwrite: {disk:?}");
}

#[test]
fn saving_does_not_cut_off_what_was_added_beyond_the_loaded_part() {
    let ws = temp_dir("append_ws");
    let path = ws.join("main.txt");
    let prefix = "x".repeat(tea_host::fsops::MAX_READ_BYTES);
    std::fs::write(&path, &prefix).unwrap();
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = temp_dir("append_cfg");
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.root_path = Some(ws.clone());
    h.app.open_file("main.txt");
    let buf = h.app.files.get_mut("main.txt").unwrap();
    assert!(!buf.truncated && buf.original == prefix);
    buf.content.replace_range(0..1, "y");
    buf.dirty = true;
    std::fs::write(&path, format!("{prefix}\nnewer part")).unwrap();
    h.app.save_file_path("main.txt");
    let contents = std::fs::read_to_string(&path).unwrap();
    assert!(contents.ends_with("newer part"), "truncated to {} bytes", contents.len());
}

#[test]
fn text_typed_while_an_undo_runs_is_kept() {
    use serde_json::json;
    let ws = temp_dir("pending_ws");
    std::fs::write(ws.join("main.txt"), "ai edit\n").unwrap();
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = temp_dir("pending_cfg");
    h.app.root_path = Some(ws.clone());
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.open_file("main.txt");
    assert!(!h.app.files["main.txt"].dirty);
    h.app.pending.insert("c1".into(), Pending::ChangeRevert { path: "main.txt".into(), editor: Some("ai edit\n".into()) });
    let buf = h.app.files.get_mut("main.txt").unwrap();
    buf.content.push_str("new unsaved edit\n");
    buf.dirty = true;
    std::fs::write(ws.join("main.txt"), "before ai\n").unwrap();
    h.app.handle_msg(
        crate::rpc::UiMsg::Record(
            json!({"type":"response","id":"c1","command":"change_revert","success":true,"data":{"path":"main.txt","reverted":true,"existed":true}}),
        ),
        &h.ctx,
    );
    let buf = &h.app.files["main.txt"];
    assert!(buf.dirty && buf.content.contains("new unsaved edit"), "dirty={}, buffer={:?}", buf.dirty, buf.content);
}
