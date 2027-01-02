use super::*;

/// Split view (default) vs tabs file opening, the Settings → Appearance choice, and
/// clickable file references in assistant Markdown.
#[test]
fn split_and_tabs_file_opening_and_clickable_chat_links() {
    use crate::app::{Tab, TabKind};

    let ws = temp_dir("split_ws");
    std::fs::create_dir_all(ws.join("docs")).unwrap();
    std::fs::write(ws.join("README.md"), "# demo\nline two\n").unwrap();
    std::fs::write(ws.join("docs/HELP.md"), "# help\n").unwrap();
    let ws_canon = ws.canonicalize().unwrap();

    let mut h = Headless::new(1280.0, 800.0);
    // Isolate from whatever settings/workspace the shared config dir loaded (tests run in
    // parallel): reset the file/tab/mode state for our own workspace.
    h.app.settings.file_open_mode = "split".into();
    h.app.root_path = Some(ws_canon.clone());
    h.app.state.workspace = ws_canon.to_string_lossy().to_string();
    h.app.tabs = vec![Tab { id: "agent".into(), kind: TabKind::Agent, title: "Chat".into(), path: None }];
    h.app.active_tab = "agent".into();
    h.app.split_file = None;
    h.app.files.clear();
    h.app.close_confirm = None;
    h.app.sidebar_open = true;
    h.app.side_w = 240.0;
    h.app.settings.composer_h = None;
    h.app.settings.sessions_h = None;
    h.app.settings.collapsed_sections.clear();
    h.app.state.reset_timeline();
    h.app.state.toasts.clear();
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.settings.file_open_mode, "split", "split is the default file opening mode");

    // ---- assistant Markdown: inline code and Markdown links naming a workspace file are
    //      clickable; commands and external URLs stay plain ----
    h.app.state.items.push(crate::state::Item::Assistant {
        seq: 1,
        text:
            "已写入 `README.md`（5109 字节），运行 `cargo test`，另见 [帮助](docs/HELP.md#L2) 与 [web](https://example.test)。\n\n- 列表里的 `docs/HELP.md:1`\n"
                .into(),
        reasoning: String::new(),
        usage: None,
        stop_reason: None,
        elapsed_ms: 0,
    });
    h.step(vec![]);
    h.step(vec![]);
    let links: Vec<(String, Option<usize>, Option<usize>)> = h.app.link_rects.iter().map(|(l, _)| (l.path.clone(), l.line, l.col)).collect();
    assert!(links.contains(&("README.md".to_string(), None, None)), "inline-code file reference is recorded: {links:?}");
    assert!(links.contains(&("docs/HELP.md".to_string(), Some(2), None)), "Markdown link with #L2 records its line: {links:?}");
    assert!(links.contains(&("docs/HELP.md".to_string(), Some(1), None)), "list-item file reference with :1 records its line: {links:?}");
    assert!(!links.iter().any(|(p, _, _)| p.contains("cargo") || p.contains("example")), "commands and external URLs stay plain: {links:?}");
    let readme_rect = h.app.link_rects.iter().find(|(l, _)| l.path == "README.md").map(|(_, r)| *r).expect("README.md link rect");
    let center = readme_rect.center();

    // Hovering the file reference shows the pointing-hand cursor.
    h.step(vec![Event::PointerMoved(center)]);
    assert!(matches!(h.cursor_icon, egui::CursorIcon::PointingHand), "hovering a file reference shows the pointing hand");
    h.step(vec![]);

    // A drag-select across the reference selects text and must NOT open the file.
    h.drag_steps(pos2(readme_rect.left() + 4.0, center.y), pos2(readme_rect.right() + 30.0, center.y), 5);
    assert_eq!(h.app.split_file, None, "drag-selecting text does not open the file link");
    assert!(h.app.files.is_empty(), "drag-selecting does not load any file");

    // A plain click opens the file in the right-hand split pane while the chat stays active.
    h.click(center.x, center.y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.split_file.as_deref(), Some("README.md"), "clicking the reference opens the right-hand split pane");
    assert_eq!(h.app.active_tab, "file:README.md");
    assert!(h.app.files.get("README.md").map(|b| b.content.contains("# demo")).unwrap_or(false), "the referenced file is loaded");
    assert!(h.app.tabs.iter().any(|t| t.id == "file:README.md"), "the open file is tracked as a tab");
    assert_eq!(h.app.split_file_path(), Some("README.md"));

    // Clicking another file (file tree / search) swaps the right pane content.
    h.app.open_file("docs/HELP.md");
    assert_eq!(h.app.split_file.as_deref(), Some("docs/HELP.md"), "another file replaces the split pane content");
    assert!(h.app.files.contains_key("docs/HELP.md"));
    // Line jumps work in split mode (the jump target is stored on the buffer).
    h.app.open_file_at("docs/HELP.md", 4, 2);
    assert_eq!(h.app.files.get("docs/HELP.md").and_then(|b| b.jump), Some((4, 2)));
    assert_eq!(h.app.split_file.as_deref(), Some("docs/HELP.md"));
    h.step(vec![]);
    h.step(vec![]);

    // Closing the split file (editor × / Ctrl+W / tab ×) returns to the full-width chat.
    h.app.close_tab("file:docs/HELP.md");
    assert_eq!(h.app.split_file, None, "closing the split file closes the right pane");
    assert_eq!(h.app.active_tab, "agent");
    assert!(!h.app.files.contains_key("docs/HELP.md"));
    h.step(vec![]);

    // A modified split file asks before closing; Discard closes the pane.
    h.app.open_file("README.md");
    assert_eq!(h.app.split_file.as_deref(), Some("README.md"), "reopening README shows it in the split pane");
    if let Some(buf) = h.app.files.get_mut("README.md") {
        buf.content.push_str("edited\n");
        buf.dirty = true;
    }
    h.app.close_tab("file:README.md");
    assert!(h.app.close_confirm.is_some(), "closing a dirty split file asks for confirmation");
    assert_eq!(h.app.split_file.as_deref(), Some("README.md"), "the pane stays open until the confirm dialog is answered");
    h.step(vec![]);
    h.app.discard_and_confirm_close(&h.ctx);
    assert_eq!(h.app.split_file, None);
    assert_eq!(h.app.active_tab, "agent");
    assert!(!h.app.files.contains_key("README.md"));
    h.step(vec![]);

    // ---- Settings → Appearance: "File opening" offers split view / tabs; clicking applies
    //      immediately and persists ----
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Appearance;
    h.step(vec![]);
    h.step(vec![]);
    let mode_ids: Vec<String> = h.app.file_mode_item_rects.iter().map(|(m, _)| m.clone()).collect();
    assert_eq!(mode_ids, vec!["split".to_string(), "tabs".to_string()], "Settings → Appearance lists both file opening modes");
    assert!(h.app.file_mode_item_rects.windows(2).all(|w| w[1].1.top() >= w[0].1.bottom()), "the option cards stack top to bottom");
    let tabs_rect = h.app.file_mode_item_rects.iter().find(|(m, _)| m.as_str() == "tabs").map(|(_, r)| *r).expect("tabs option rect");
    h.click(tabs_rect.center().x, tabs_rect.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.settings.file_open_mode, "tabs", "clicking Tabs applies immediately");
    let split_rect = h.app.file_mode_item_rects.iter().find(|(m, _)| m.as_str() == "split").map(|(_, r)| *r).expect("split option rect");
    h.click(split_rect.center().x, split_rect.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.settings.file_open_mode, "split", "clicking Split view switches back");
    h.app.settings_open = false;
    h.step(vec![]);

    // ---- tabs mode preserves the original browser-tab behavior ----
    h.app.set_file_open_mode("tabs");
    assert_eq!(h.app.settings.file_open_mode, "tabs");
    assert_eq!(h.app.split_file_path(), None, "no right-hand split pane in tabs mode");
    h.app.open_file("README.md");
    assert_eq!(h.app.active_tab, "file:README.md", "tabs mode activates the opened file's tab in the main column");
    assert_eq!(h.app.split_file, None, "tabs mode does not set a split file");
    h.step(vec![]);
    h.step(vec![]);
    // Closing the active file tab returns to the chat tab.
    h.app.close_tab("file:README.md");
    assert_eq!(h.app.active_tab, "agent");
    assert!(!h.app.files.contains_key("README.md"));
    h.step(vec![]);

    // Open a file tab, then switch tabs → split: the chat stays left and the active file
    // moves into the right pane.
    h.app.open_file("README.md");
    assert_eq!(h.app.active_tab, "file:README.md");
    h.app.set_file_open_mode("split");
    assert_eq!(h.app.settings.file_open_mode, "split");
    assert_eq!(h.app.split_file.as_deref(), Some("README.md"), "tabs → split moves the active file into the right pane");
    assert_eq!(h.app.active_tab, "file:README.md");
    h.step(vec![]);
    h.step(vec![]);

    // Split → tabs activates the split file's tab in the main column.
    h.app.set_file_open_mode("tabs");
    assert_eq!(h.app.active_tab, "file:README.md", "split → tabs activates the split file tab");
    assert_eq!(h.app.split_file_path(), None);
    h.step(vec![]);
    h.step(vec![]);

    // Switching workspaces clears the split file state.
    h.app.set_file_open_mode("split");
    assert_eq!(h.app.split_file.as_deref(), Some("README.md"));
    h.app.set_workspace(ws_canon.to_string_lossy().to_string(), &h.ctx);
    assert_eq!(h.app.split_file, None, "switching workspaces clears the split pane");
    assert_eq!(h.app.active_tab, "agent");
    h.step(vec![]);

    h.app.stop_session();
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn diff_tab_rpc_responses_update_cache_buffer_and_decisions() {
    use crate::app::{FileBuf, Pending};
    use serde_json::json;
    let cfg = temp_dir("diffrpc_cfg");
    let ws = temp_dir("diffrpc_ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/a.rs"), "after\n").unwrap();
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = cfg.clone();
    h.app.root_path = Some(ws.clone());
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.state.apply_event(
        &json!({"seq": 1, "type": "file/changed", "data": {"call_id": "c1", "tool": "edit", "path": "src/a.rs", "handle": "h1", "existed": true}}),
    );
    h.app.open_diff_change("src/a.rs");
    // Pretend the artifact_read request is in flight and answer it.
    h.app.diff_loading.insert("src/a.rs".into());
    h.app.pending.insert("c9".into(), Pending::ArtifactRead { path: "src/a.rs".into(), handle: "h1".into() });
    h.app.handle_msg(
        crate::rpc::UiMsg::Record(json!({"type": "response", "id": "c9", "command": "artifact_read", "success": true, "data": {"handle": "h1", "content": "before\n", "bytes": 7, "truncated": false}})),
        &h.ctx,
    );
    assert_eq!(h.app.diff_before.get("src/a.rs").map(String::as_str), Some("before\n"));
    assert!(!h.app.diff_loading.contains("src/a.rs"), "loading cleared on response");
    assert!(h.app.diff_before_error.is_empty());

    // Open an editor buffer for the same file (dirty) to check revert reloads it.
    h.app.files.insert("src/a.rs".into(), FileBuf { content: "after\n".into(), original: "after\n".into(), dirty: true, ..Default::default() });

    // change_accept response: decision recorded + success toast.
    h.app.pending.insert("c10".into(), Pending::ChangeAccept { path: "src/a.rs".into() });
    let toasts = h.app.state.toasts.len();
    h.app.handle_msg(
        crate::rpc::UiMsg::Record(
            json!({"type": "response", "id": "c10", "command": "change_accept", "success": true, "data": {"path": "src/a.rs", "accepted": true}}),
        ),
        &h.ctx,
    );
    assert_eq!(h.app.diff_decisions.get("src/a.rs").map(String::as_str), Some("accepted"));
    assert!(h.app.state.toasts.len() > toasts && h.app.state.toasts.last().map(|t| t.level.as_str()) == Some("success"));

    // change_revert response: sidecar restored the pre-image on disk; the app re-reads the
    // "after" text, reloads the open dirty buffer, marks the change and refreshes git changes.
    std::fs::write(ws.join("src/a.rs"), "before\n").unwrap();
    h.app.pending.insert("c11".into(), Pending::ChangeRevert { path: "src/a.rs".into(), editor: Some("after\n".into()) });
    h.app.handle_msg(
        crate::rpc::UiMsg::Record(json!({"type": "response", "id": "c11", "command": "change_revert", "success": true, "data": {"path": "src/a.rs", "reverted": true, "existed": true}})),
        &h.ctx,
    );
    assert_eq!(h.app.diff_decisions.get("src/a.rs").map(String::as_str), Some("reverted"));
    assert_eq!(h.app.diff_after.get("src/a.rs").map(String::as_str), Some("before\n"), "after text re-read from disk");
    let buf = h.app.files.get("src/a.rs").expect("open buffer kept");
    assert_eq!(buf.content, "before\n");
    assert_eq!(buf.original, "before\n");
    assert!(!buf.dirty, "revert clears the dirty flag");
    assert!(h.app.changes.pending, "git changes refreshed after revert");
    assert_eq!(h.app.state.toasts.last().map(|t| t.level.as_str()), Some("success"));

    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.diff_view_rect.is_some());
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&cfg);
}
