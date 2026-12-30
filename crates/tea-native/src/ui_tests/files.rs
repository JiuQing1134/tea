use super::*;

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
