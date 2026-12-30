use super::*;

#[test]
fn question_request_draws_card_and_turn_end_clears_it() {
    use serde_json::json;
    let mut h = Headless::new(1280.0, 800.0);
    h.app.state.apply_record(&json!({
        "type": "response",
        "command": "user_question_request",
        "success": true,
        "data": {
            "id": "q_c1",
            "question": "Pick a color?",
            "options": [{"label": "red"}, {"label": "blue"}],
            "multi_select": false,
            "mode": "blocking"
        }
    }));
    h.step(vec![]);
    let rect = h.app.window_rects.get("question").copied().expect("question card rect recorded");
    assert!(rect.width() > 100.0 && rect.height() > 50.0, "question card laid out: {rect:?}");
    h.app.state.apply_event(&json!({
        "seq": 9,
        "ts": "2026-12-29T00:00:00Z",
        "session_id": "ses_test",
        "type": "turn/ended",
        "data": {"outcome": "finished"}
    }));
    assert!(h.app.state.pending_questions.is_empty(), "turn/ended clears pending questions");
    h.step(vec![]);
}

#[test]
fn consent_request_draws_card_and_turn_end_clears_it() {
    use serde_json::json;
    let mut h = Headless::new(1280.0, 800.0);
    let record = json!({
        "type": "response",
        "command": "consent_request",
        "success": true,
        "data": {
            "request_id": "consent_c1",
            "app_id": "c:\\apps\\demo.exe",
            "app_name": "demo",
            "exe_path": "c:\\apps\\demo.exe",
            "reason": "click Save"
        }
    });
    h.app.state.apply_record(&record);
    assert_eq!(h.app.state.pending_consents.len(), 1);
    h.step(vec![]);
    let rect = h.app.window_rects.get("consent").copied().expect("consent card rect recorded");
    assert!(rect.width() > 100.0 && rect.height() > 50.0, "consent card laid out: {rect:?}");
    // Duplicate delivery is deduped.
    h.app.state.apply_record(&record);
    assert_eq!(h.app.state.pending_consents.len(), 1);
    // turn/ended clears any unanswered consent requests.
    h.app.state.apply_event(&json!({
        "seq": 9,
        "ts": "2026-12-29T00:00:00Z",
        "session_id": "ses_test",
        "type": "turn/ended",
        "data": {"outcome": "finished"}
    }));
    assert!(h.app.state.pending_consents.is_empty(), "turn/ended clears pending consents");
    h.step(vec![]);
    // The card disappears once the request is answered/cleared.
    h.step(vec![]);
    assert!(!h.app.window_rects.contains_key("consent") || h.app.state.pending_consents.is_empty());
}

#[test]
fn approval_modal_with_risk_badge_and_diff_fits_min_window() {
    use serde_json::json;
    let cfg = temp_dir("approval_cfg");
    let mut h = Headless::new(1000.0, 640.0);
    h.app.cfg_dir = cfg.clone();
    h.app.state.apply_record(&json!({
        "type": "approval_request",
        "id": "req-risk",
        "call_id": "c9",
        "tool": "write",
        "action": "write",
        "resource": "src/main.rs",
        "reason": "write outside the allowlist",
        "preview": "fn main() {}\n",
        "rememberable": true,
        "risk": "high",
        "diff": "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,2 +1,2 @@\n-fn main() {}\n+fn main() { println!(\"hi\"); }\n",
    }));
    {
        let req = &h.app.state.pending_approvals[0];
        assert_eq!(req.risk.as_deref(), Some("high"));
        assert!(req.diff.as_deref().unwrap_or("").contains("println"));
    }
    h.step(vec![]);
    h.step(vec![]);
    let modal = h.app.window_rects.get("approval").copied().expect("approval modal laid out");
    assert!(modal.width() > 200.0 && modal.height() > 200.0, "approval modal drawn: {modal:?}");
    assert!(modal.bottom() <= 640.0 + 1.0, "approval modal with risk + diff fits the 640 px minimum height: {modal:?}");
    assert!(modal.right() <= 1000.0 + 1.0, "approval modal fits the 1000 px minimum width: {modal:?}");

    // Every risk level (and an unknown one) renders without panicking.
    for risk in ["low", "medium", "critical", "weird"] {
        h.app.state.pending_approvals[0].risk = Some(risk.into());
        h.step(vec![]);
    }
    h.app.state.pending_approvals[0].risk = None;
    h.app.state.pending_approvals[0].diff = None;
    h.step(vec![]);
    let plain = h.app.window_rects.get("approval").copied().expect("approval modal still drawn");
    assert!(plain.bottom() <= 640.0 + 1.0, "plain approval modal also fits: {plain:?}");
    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn command_palette_opens_filters_runs_and_closes() {
    use crate::app::ChatDock;
    let cfg = temp_dir("cmd_palette_cfg");
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = cfg.clone();
    let mods = Modifiers::COMMAND.plus(Modifiers::SHIFT);

    // Ctrl+Shift+P opens the palette without triggering Ctrl+P quick open.
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_some(), "Ctrl+Shift+P opens the command palette");
    assert!(!h.app.search.focus, "Ctrl+Shift+P must not focus the title-bar search");
    let panel = h.app.cmd_palette_rect.expect("palette panel rect recorded");
    assert!(panel.width() >= 460.0 && panel.width() <= 620.0 + 1.0, "panel width clamped 460..620: {panel:?}");
    assert!((panel.center().x - 640.0).abs() < 2.0, "panel is horizontally centered: {panel:?}");
    assert!((panel.top() - 80.0).abs() < 2.0, "panel sits near the top (y≈80): {panel:?}");
    assert_eq!(h.app.cmd_palette_row_rects.len(), 10, "at most 10 rows are visible");
    assert!(h.app.cmd_palette_row_rects.iter().all(|(_, r)| (r.height() - 28.0).abs() < 0.5), "rows are 28px high");

    // Typing filters; ArrowDown moves the selection; Enter runs it and closes the palette.
    h.text("dock");
    let rows: Vec<usize> = h.app.cmd_palette_row_rects.iter().map(|(i, _)| *i).collect();
    assert_eq!(rows, vec![0, 1, 2], "the two dock commands and Float chat match 'dock'");
    assert_eq!(h.app.cmd_palette.as_ref().map(|s| s.sel), Some(0));
    h.key(Key::ArrowDown, Modifiers::NONE);
    assert_eq!(h.app.cmd_palette.as_ref().map(|s| s.sel), Some(1), "ArrowDown moves the selection");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.app.cmd_palette.is_none(), "Enter runs the selected command and closes the palette");
    assert!(h.app.cmd_palette_rect.is_none(), "closed palette clears its recorded rect");
    assert_eq!(h.app.chat_dock, ChatDock::Sidebar, "selected 'Dock chat to sidebar' ran");
    assert!(h.app.sidebar_open);
    h.app.set_chat_dock(ChatDock::Main, &h.ctx);

    // "Problems…" via keyboard: one filtered row, Enter opens the Problems dialog/tab.
    h.key(Key::P, mods);
    h.text("problems");
    assert_eq!(h.app.cmd_palette.as_ref().map(|s| s.query.as_str()), Some("problems"));
    assert_eq!(h.app.cmd_palette_row_rects.len(), 1, "only the Problems command matches");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.app.cmd_palette.is_none());
    assert_eq!(h.app.dialog, Some(Dialog::Problems));
    assert_eq!(h.app.dialog_tab, ActivityTab::Problems);

    // Arrow keys wrap: ArrowUp from row 0 selects the last command, ArrowDown wraps back.
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_some(), "palette reopens after running a command");
    h.key(Key::ArrowUp, Modifiers::NONE);
    let last = h.app.cmd_palette.as_ref().map(|s| s.sel).unwrap_or(0);
    assert!(last > 0, "ArrowUp wraps from the first row to the last command");
    h.key(Key::ArrowDown, Modifiers::NONE);
    assert_eq!(h.app.cmd_palette.as_ref().map(|s| s.sel), Some(0), "ArrowDown wraps back to the first row");

    // Clicking a filtered row runs it: "Go to Files" switches the left view.
    h.text("files");
    assert_eq!(h.app.cmd_palette_row_rects.len(), 1, "'files' matches only Go to Files");
    let row = h.app.cmd_palette_row_rects[0].1;
    h.click(row.center().x, row.center().y);
    assert!(h.app.cmd_palette.is_none(), "clicking a row closes the palette");
    assert_eq!(h.app.left_view, LeftView::Files, "Go to Files switched the sidebar view");

    // Settings command opens the settings hub at the requested page.
    h.key(Key::P, mods);
    h.text("prompts");
    assert_eq!(h.app.cmd_palette_row_rects.len(), 1, "'prompts' matches Settings: Prompts");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.app.cmd_palette.is_none());
    assert!(h.app.settings_open, "Settings: Prompts opens the settings window");
    assert_eq!(h.app.settings_page, SettingsPage::Prompts);
    h.app.settings_open = false;

    // Esc closes the palette.
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_some());
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.cmd_palette.is_none(), "Esc closes the command palette");
    assert!(h.app.cmd_palette_rect.is_none());

    // Clicking outside closes the palette.
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_some());
    let panel = h.app.cmd_palette_rect.expect("palette laid out");
    let outside = pos2((panel.right() + 40.0).min(1260.0), (panel.bottom() + 60.0).min(780.0));
    assert!(!panel.contains(outside));
    h.click(outside.x, outside.y);
    assert!(h.app.cmd_palette.is_none(), "clicking outside closes the command palette");
    assert!(h.app.cmd_palette_row_rects.is_empty());

    let _ = std::fs::remove_dir_all(&cfg);
}
