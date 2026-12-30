use super::*;

/// Round 53 (T8): the single Esc dispatcher handles the delete-chat confirmation first
/// and dismisses ONLY the confirmation — a running turn underneath must not be cancelled.
#[test]
fn esc_at_delete_session_confirm_dismisses_only_the_confirm() {
    use crate::state::Connection;
    let cfg = temp_dir("delete_confirm_esc_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    // A turn is running in the active chat.
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = true;
    h.app.rpc = None;
    h.app.state.toasts.clear();

    h.app.request_delete_session("ses-delete-me", &h.ctx);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.delete_session_confirm.as_deref(), Some("ses-delete-me"));
    assert!(h.app.window_rects.contains_key("delete-session-confirm"), "delete confirmation is drawn");
    assert!(h.app.blocking_modal_active(), "the delete confirmation is a blocking modal");

    // Esc dismisses only the confirmation; the running turn keeps running.
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.delete_session_confirm.is_none(), "Esc dismisses the delete-session confirmation");
    assert!(h.app.state.is_busy(), "the running turn stays busy");
    assert!(
        !h.app.state.toasts.iter().any(|t| t.text.contains("no rpc session")),
        "Esc at the delete confirmation must not call cancel_turn: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );

    // Once the confirmation is gone, the next Esc reaches the main window and cancels the turn.
    h.key(Key::Escape, Modifiers::NONE);
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "error" && t.text.contains("no rpc session")),
        "a following Esc cancels the running turn: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&cfg);
}

/// Round 53 (T8): the command palette sits below the blocking modals. It cannot open while
/// a pending approval / question / consent prompt or the delete-chat confirmation is
/// active, and a palette that was open when a modal appeared is closed instead of drawn
/// above it.
#[test]
fn command_palette_cannot_open_or_draw_above_a_blocking_modal() {
    use serde_json::json;
    let cfg = temp_dir("palette_modal_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    let mods = Modifiers::COMMAND.plus(Modifiers::SHIFT);

    // No modal: Ctrl+Shift+P opens the palette normally.
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_some(), "palette opens when no blocking modal is active");
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.cmd_palette.is_none(), "Esc closes the palette");

    // Pending approval prompt: the palette cannot open, and a forced open palette is closed.
    h.app.state.apply_record(&json!({
        "type": "approval_request", "id": "apr-block", "call_id": "c1", "tool": "shell",
        "action": "run", "resource": "cargo test", "rememberable": false
    }));
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.blocking_modal_active(), "approval prompt is a blocking modal");
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_none(), "Ctrl+Shift+P must not open the palette while an approval prompt is pending");
    assert!(h.app.cmd_palette_rect.is_none());
    crate::ui::palette::open(&mut h.app, &h.ctx);
    assert!(h.app.cmd_palette.is_none(), "palette::open refuses while a blocking modal is active");
    h.app.cmd_palette = Some(crate::app::CmdPaletteState { focus_input: true, ..Default::default() });
    h.step(vec![]);
    assert!(h.app.cmd_palette.is_none(), "a palette open while an approval is pending is closed, not drawn");
    assert!(h.app.cmd_palette_rect.is_none(), "no palette panel is laid out over the approval modal");
    let approval = h.app.window_rects.get("approval").copied().expect("approval modal rect");
    assert_eq!(
        h.ctx.layer_id_at(approval.center()),
        Some(crate::ui::overlays::window_layer_id("approval")),
        "the approval modal sits on the top-most overlay layer above the palette"
    );
    h.app.state.pending_approvals.clear();

    // Pending question prompt blocks the palette too.
    h.app.state.apply_record(&json!({
        "type": "response", "command": "user_question_request", "success": true,
        "data": {"id": "q-block", "question": "Pick?", "options": [{"label": "a"}], "mode": "blocking"}
    }));
    h.step(vec![]);
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_none(), "pending question prompt blocks the palette");
    h.app.state.pending_questions.clear();

    // Pending Computer Use consent prompt blocks the palette too.
    h.app.state.apply_record(&json!({
        "type": "response", "command": "consent_request", "success": true,
        "data": {"request_id": "consent-block", "app_id": "c:\\apps\\demo.exe", "app_name": "demo", "exe_path": "c:\\apps\\demo.exe", "reason": "click"}
    }));
    h.step(vec![]);
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_none(), "pending consent prompt blocks the palette");
    h.app.state.pending_consents.clear();

    // Delete-chat confirmation blocks the palette.
    h.app.request_delete_session("ses-block", &h.ctx);
    h.step(vec![]);
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_none(), "the delete-session confirmation blocks the palette");
    assert!(h.app.delete_session_confirm.is_some(), "the palette shortcut does not dismiss the confirmation");
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.delete_session_confirm.is_none());

    // After the modal clears, the palette opens again.
    h.key(Key::P, mods);
    assert!(h.app.cmd_palette.is_some(), "palette opens again once the blocking modal is gone");
    let _ = std::fs::remove_dir_all(&cfg);
}

/// Round 53 (T8): Esc pressed in the main window closes Settings only while the settings
/// window is live and in front; a buried Settings window stays open and Esc goes to the
/// main window (e.g. cancels the running turn).
#[test]
fn esc_in_main_does_not_close_buried_settings() {
    use crate::state::Connection;
    let cfg = temp_dir("buried_settings_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    let settings_layer = crate::ui::overlays::window_layer_id("settings");

    // Open Settings (embedded sheet) and let it lay out in front.
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Appearance;
    crate::ui::overlays::raise_window(&h.ctx, "settings");
    h.step(vec![]);
    h.step(vec![]);
    let srect = h.app.window_rects.get("settings").copied().expect("settings sheet rect");
    assert_eq!(h.ctx.layer_id_at(srect.center()), Some(settings_layer), "settings is in front after opening");

    // Esc while Settings is in front closes it.
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.app.settings_open, "Esc closes Settings when its sheet is in front");

    // Reopen Settings and click a visible part of the main window to bury it.
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Appearance;
    crate::ui::overlays::raise_window(&h.ctx, "settings");
    h.step(vec![]);
    h.step(vec![]);
    let srect = h.app.window_rects.get("settings").copied().expect("settings sheet rect");
    let main_spot = pos2(1240.0, 420.0);
    assert!(!srect.contains(main_spot), "test point lies on the visible main window");
    h.click(main_spot.x, main_spot.y);
    h.step(vec![]);
    assert!(h.app.settings_open, "clicking the main window leaves Settings open behind it");
    assert_ne!(h.ctx.layer_id_at(srect.center()), Some(settings_layer), "Settings is buried behind the main window");

    // Esc in the main window must NOT close the buried Settings window.
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.settings_open, "Esc in the main window must not close buried Settings");

    // With a running turn in the main window, Esc cancels the turn instead of closing
    // Settings, and Settings stays open behind.
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = true;
    h.app.rpc = None;
    h.app.state.toasts.clear();
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.settings_open, "buried Settings stays open while the main window handles Esc");
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "error" && t.text.contains("no rpc session")),
        "the main-window Esc reaches cancel_turn: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    h.app.state.busy = false;
    h.app.state.connection = Connection::Disconnected;

    // Bringing Settings back to the front makes Esc close it once more.
    h.app.settings_open = true;
    crate::ui::overlays::raise_window(&h.ctx, "settings");
    h.step(vec![]);
    assert_eq!(h.ctx.layer_id_at(srect.center()), Some(settings_layer), "Settings is back in front");
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.app.settings_open, "Esc closes Settings again once it is live and in front");
    let _ = std::fs::remove_dir_all(&cfg);
}

/// Round 53 (T8): Esc cancels an in-progress activity-rail drag: rail_drag clears (the
/// ghost stops following the pointer) and the later pointer release does not commit
/// move_rail_view.
#[test]
fn esc_cancels_activity_rail_drag_and_ignores_pointer_release() {
    let cfg = temp_dir("rail_drag_esc_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.rail_order = LeftView::ALL.to_vec();
    h.app.rail_hidden.clear();
    h.app.rail_drag = None;
    h.app.rail_menu = None;
    h.app.sidebar_open = true;
    h.app.left_view = LeftView::Skills;
    h.step(vec![]);
    h.step(vec![]);
    let order_before: Vec<LeftView> = h.app.rail_icon_rects.iter().map(|(v, _)| *v).collect();
    assert_eq!(order_before, LeftView::ALL.to_vec());
    let from = h.app.rail_icon_rects.iter().find(|(v, _)| *v == LeftView::Skills).map(|(_, r)| r.center()).expect("Skills rail icon");

    // Press on the first rail icon and drag it down past the next slot, holding the button.
    h.step(vec![Event::PointerMoved(from)]);
    h.step(vec![]);
    h.step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    let mid = pos2(from.x, from.y + 45.0);
    h.step(vec![Event::PointerMoved(mid)]);
    h.step(vec![]);
    assert_eq!(h.app.rail_drag, Some(LeftView::Skills), "dragging a rail icon starts the rail drag");

    // Esc cancels the drag: the ghost stops following the pointer.
    h.step(vec![Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
    assert!(h.app.rail_drag.is_none(), "Esc clears rail_drag");
    h.step(vec![Event::Key { key: Key::Escape, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE }]);
    h.step(vec![]);

    // Move further and release: the release must not commit move_rail_view.
    let far = pos2(from.x, from.y + 130.0);
    h.step(vec![Event::PointerMoved(far)]);
    h.step(vec![]);
    assert!(h.app.rail_drag.is_none(), "the drag stays cancelled while the pointer moves");
    h.step(vec![Event::PointerButton { pos: far, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    h.step(vec![]);
    let order_after: Vec<LeftView> = h.app.rail_icon_rects.iter().map(|(v, _)| *v).collect();
    assert_eq!(order_after, order_before, "releasing after Esc does not reorder the rail");
    assert_eq!(h.app.rail_order, LeftView::ALL.to_vec(), "the stored rail order is unchanged");
    assert!(h.app.rail_drag.is_none());
    let _ = std::fs::remove_dir_all(&cfg);
}
