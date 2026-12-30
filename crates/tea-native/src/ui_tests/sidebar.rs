use super::*;

/// Round 48: the left activity rail is customizable — drag icons to reorder them,
/// right-click an icon to hide it, right-click the empty strip for the menu, and use the
/// "Customize sidebar icons" dialog (rail button / menu / Settings → Appearance) to toggle
/// visibility, move entries up/down and reset. Everything persists in `ui_config.json` and
/// at least one rail icon always stays visible.
#[test]
fn rail_customization_drag_reorder_hide_show_and_persist() {
    let cfg = temp_dir("rail_cfg");
    let mut h = Headless::new(1280.0, 800.0);
    // Isolate persistence from the real user config (no process-global env changes).
    h.app.cfg_dir = cfg.clone();
    h.app.rail_order = LeftView::ALL.to_vec();
    h.app.rail_hidden.clear();
    h.app.rail_drag = None;
    h.app.rail_menu = None;
    h.app.sidebar_open = true;
    h.app.left_view = LeftView::Skills;
    h.step(vec![]);
    h.step(vec![]);

    let icon_center = |h: &Headless, view: LeftView| -> Pos2 {
        h.app
            .rail_icon_rects
            .iter()
            .find(|(v, _)| *v == view)
            .map(|(_, r)| r.center())
            .unwrap_or_else(|| panic!("rail icon {view:?} missing (have {:?})", h.app.rail_icon_rects.iter().map(|(v, _)| *v).collect::<Vec<_>>()))
    };
    let rail_order = |h: &Headless| -> Vec<LeftView> { h.app.rail_icon_rects.iter().map(|(v, _)| *v).collect() };
    let right_click = |h: &mut Headless, p: Pos2| {
        h.step(vec![Event::PointerMoved(p)]);
        h.step(vec![]);
        h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE }]);
        h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: false, modifiers: Modifiers::NONE }]);
        h.step(vec![]);
    };
    let toggle_rect = |h: &Headless, view: LeftView| -> Rect {
        h.app.rail_dialog_toggle_rects.iter().find(|(v, _)| *v == view).map(|(_, r)| *r).unwrap_or_else(|| panic!("customize toggle for {view:?} missing"))
    };
    let button_rect = |rects: &[(LeftView, Rect)], view: LeftView| -> Rect {
        rects.iter().find(|(v, _)| *v == view).map(|(_, r)| *r).unwrap_or_else(|| panic!("button for {view:?} missing"))
    };

    // Default order: all nine views, in the built-in order.
    assert_eq!(rail_order(&h), LeftView::ALL.to_vec());
    let padded_rail = h.app.rail_icon_rects.iter().all(|(_, r)| r.width() == 34.0 && r.height() == 34.0);
    assert!(padded_rail, "rail icons keep their 34 px tile geometry");
    assert!(h.app.rail_customize_btn_rect.is_some(), "the rail shows the customize button above the settings gear");

    // ---- drag Skills down onto Plugins → swap ----
    let from = icon_center(&h, LeftView::Skills);
    let to = icon_center(&h, LeftView::Plugins);
    h.drag_steps(from, to, 8);
    h.step(vec![]);
    assert_eq!(&rail_order(&h)[..3], &[LeftView::Plugins, LeftView::Skills, LeftView::Files], "dragging the Skills icon onto Plugins swaps the two slots");
    assert_eq!(h.app.settings.rail_order.first().map(String::as_str), Some("plugins"), "the new order is persisted");
    assert!(h.app.rail_drag.is_none(), "the drag state clears on drop");

    // ---- drag an icon to the bottom of the rail ----
    let from = icon_center(&h, LeftView::Files);
    let to = icon_center(&h, LeftView::Team);
    h.drag_steps(from, to, 12);
    h.step(vec![]);
    let order = rail_order(&h);
    assert_eq!(order.last(), Some(&LeftView::Files), "dragging Files onto the last icon moves it to the end: {order:?}");
    assert_eq!(order.len(), 9);

    // ---- right-click an icon → Hide <view> ----
    let skills = icon_center(&h, LeftView::Skills);
    right_click(&mut h, skills);
    assert!(h.app.rail_menu.is_some(), "right-clicking a rail icon opens the rail menu");
    let hide_rect =
        h.app.rail_menu_hits.iter().find(|(a, _)| *a == RailMenuAction::Hide(LeftView::Skills)).map(|(_, r)| *r).expect("the rail menu offers Hide Skills");
    h.click(hide_rect.center().x, hide_rect.center().y);
    h.step(vec![]);
    assert!(h.app.rail_menu.is_none(), "picking Hide closes the menu");
    assert!(h.app.rail_hidden.contains(&LeftView::Skills));
    assert!(!rail_order(&h).contains(&LeftView::Skills), "the hidden icon leaves the rail");
    assert_eq!(rail_order(&h).len(), 8);
    assert_eq!(h.app.left_view, LeftView::Plugins, "hiding the active view switches to the first remaining rail view");
    assert_eq!(h.app.settings.rail_hidden, vec!["skills".to_string()], "the hidden set is persisted");

    // ---- right-click the empty rail strip → menu without a Hide row ----
    let empty = pos2(icon_center(&h, LeftView::Chats).x, 700.0);
    right_click(&mut h, empty);
    assert!(h.app.rail_menu.is_some(), "right-clicking the empty rail strip opens the menu");
    assert!(!h.app.rail_menu_hits.iter().any(|(a, _)| matches!(a, RailMenuAction::Hide(_))), "no Hide row when no icon was right-clicked");
    let customize_rect =
        h.app.rail_menu_hits.iter().find(|(a, _)| *a == RailMenuAction::Customize).map(|(_, r)| *r).expect("the menu offers Customize sidebar icons");
    h.click(customize_rect.center().x, customize_rect.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.dialog, Some(Dialog::SidebarIcons), "the menu entry opens the customize dialog");
    assert!(h.app.rail_dialog_toggle_rects.len() == 9, "the dialog lists all nine views (including hidden ones)");
    assert_eq!(h.app.rail_dialog_toggle_rects.iter().map(|(v, _)| *v).collect::<Vec<_>>(), h.app.rail_order, "dialog rows follow the stored order");
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.dialog.is_none(), "Esc closes the customize dialog");

    // ---- the rail's customize button opens the same dialog; reset restores defaults ----
    let btn = h.app.rail_customize_btn_rect.expect("customize button rect");
    h.click(btn.center().x, btn.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.dialog, Some(Dialog::SidebarIcons));
    let reset = h.app.rail_dialog_reset_rect.expect("Reset to defaults button");
    h.click(reset.center().x, reset.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.rail_order, LeftView::ALL.to_vec(), "Reset restores the built-in order");
    assert!(h.app.rail_hidden.is_empty(), "Reset shows every icon again");
    assert_eq!(rail_order(&h), LeftView::ALL.to_vec());
    assert_eq!(h.app.settings.rail_order, LeftView::ALL.iter().map(|v| v.key().to_string()).collect::<Vec<_>>());

    // ---- dialog toggles: hide Skills, then add it back ----
    let t = toggle_rect(&h, LeftView::Skills);
    h.click(t.center().x, t.center().y);
    h.step(vec![]);
    assert!(h.app.rail_hidden.contains(&LeftView::Skills), "unticking a row hides its rail icon");
    assert!(!rail_order(&h).contains(&LeftView::Skills));
    let t = toggle_rect(&h, LeftView::Skills);
    h.click(t.center().x, t.center().y);
    h.step(vec![]);
    assert!(!h.app.rail_hidden.contains(&LeftView::Skills), "ticking the row again shows the icon");
    assert!(rail_order(&h).contains(&LeftView::Skills));

    // ---- dialog ↑ / ↓ reorder buttons ----
    let up_plugins = button_rect(&h.app.rail_dialog_up_rects, LeftView::Plugins);
    h.click(up_plugins.center().x, up_plugins.center().y);
    h.step(vec![]);
    assert_eq!(h.app.rail_order[0], LeftView::Plugins, "↑ swaps the row with the one above");
    assert_eq!(&rail_order(&h)[..2], &[LeftView::Plugins, LeftView::Skills]);
    let down_plugins = button_rect(&h.app.rail_dialog_down_rects, LeftView::Plugins);
    h.click(down_plugins.center().x, down_plugins.center().y);
    h.step(vec![]);
    assert_eq!(h.app.rail_order, LeftView::ALL.to_vec(), "↓ moves the row back to its old slot");

    // ---- the last visible icon cannot be hidden (dialog toggle disabled + Hide menu row inert) ----
    h.app.rail_hidden = LeftView::ALL.iter().copied().filter(|v| *v != LeftView::Chats).collect();
    h.app.left_view = LeftView::Chats;
    h.app.rail_menu = None;
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(rail_order(&h), vec![LeftView::Chats], "only the Chats icon is left on the rail");
    let t = toggle_rect(&h, LeftView::Chats);
    h.click(t.center().x, t.center().y);
    h.step(vec![]);
    assert!(rail_order(&h) == vec![LeftView::Chats], "the last visible icon's toggle is disabled");
    assert!(!h.app.rail_hidden.contains(&LeftView::Chats));
    let chats = icon_center(&h, LeftView::Chats);
    right_click(&mut h, chats);
    assert!(h.app.rail_menu.is_some());
    let hide_chats =
        h.app.rail_menu_hits.iter().find(|(a, _)| *a == RailMenuAction::Hide(LeftView::Chats)).map(|(_, r)| *r).expect("disabled Hide row is still listed");
    h.click(hide_chats.center().x, hide_chats.center().y);
    h.step(vec![]);
    assert!(!h.app.rail_hidden.contains(&LeftView::Chats), "Hide is inert for the last visible icon");
    assert_eq!(rail_order(&h), vec![LeftView::Chats]);

    // ---- persistence round-trip + sanitizing unknown / duplicate keys ----
    h.app.dialog = None;
    h.app.rail_hidden = vec![LeftView::Skills, LeftView::Memory];
    h.app.save_settings();
    let saved = crate::settings::UiSettings::load(&cfg);
    assert!(saved.rail_hidden.contains(&"skills".to_string()) && saved.rail_hidden.contains(&"memory".to_string()));
    assert_eq!(saved.rail_order.len(), 9);
    let bad = serde_json::json!({
        "rail_order": ["bogus", "files", "files", "team"],
        "rail_hidden": ["bogus", "chats", "chats"],
    });
    std::fs::write(crate::settings::settings_path(&cfg), bad.to_string()).unwrap();
    let loaded = crate::settings::UiSettings::load(&cfg);
    assert_eq!(loaded.rail_order.len(), 9, "missing views are appended so the stored order names all nine");
    assert_eq!(&loaded.rail_order[..2], &["files".to_string(), "team".to_string()], "known keys keep the persisted order; duplicates/unknowns are dropped");
    assert_eq!(loaded.rail_hidden, vec!["chats".to_string()], "unknown/duplicate hidden keys are dropped");
    let all_hidden = serde_json::json!({
        "rail_hidden": LeftView::ALL.iter().map(|v| v.key()).collect::<Vec<_>>(),
    });
    std::fs::write(crate::settings::settings_path(&cfg), all_hidden.to_string()).unwrap();
    let loaded = crate::settings::UiSettings::load(&cfg);
    assert_eq!(loaded.rail_hidden.len(), 8, "hiding every view is normalized so at least one icon stays visible");

    let _ = std::fs::remove_dir_all(&cfg);
}

/// Draggable / dockable chat panel: the chat starts in the main column, can be dragged by
/// its grip to the sidebar column (or the float strip / main area), docked back by dragging
/// again, floated through the right-click dock menu, and every dock choice is persisted in
/// `ui_config.json`. Also covers the sidebar/chat split sash, the float header dock button
/// and Esc cancelling an in-progress drag.
#[test]
fn chat_dock_drag_between_zones_and_persist() {
    use crate::app::ChatDock;
    let cfg = temp_dir("chat_dock_cfg");

    let mut h = Headless::new(1280.0, 800.0);
    // Isolate persistence from the real user config without touching process-wide env vars
    // (other tests run in parallel and own TEA_CONFIG_DIR): point this app at the temp dir
    // and reset the layout state to the built-in defaults.
    h.app.cfg_dir = cfg.clone();
    let _ = std::fs::remove_file(crate::settings::settings_path(&cfg));
    h.app.chat_dock = ChatDock::Main;
    h.app.chat_float = None;
    h.app.chat_sidebar_ratio = 0.5;
    h.app.chat_drag = None;
    h.app.chat_menu = None;
    h.app.pending_chat_dock = None;
    h.app.settings.chat_dock = "main".into();
    h.app.settings.chat_float = None;
    h.app.settings.chat_sidebar_ratio = 0.5;
    h.app.sidebar_open = true;
    h.app.side_w = 240.0;
    h.app.left_view = LeftView::Skills;
    h.app.team_tab = false;
    h.app.settings_open = false;
    h.app.dialog = None;
    h.app.menu_open = None;
    h.app.debug_window_open = false;
    h.app.side_chat.open = false;
    h.app.settings.file_open_mode = "split".into();
    h.app.settings.composer_h = None;
    h.step(vec![]);
    h.step(vec![]);
    let right_click = |h: &mut Headless, p: Pos2| {
        h.step(vec![Event::PointerMoved(p)]);
        h.step(vec![]);
        h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE }]);
        h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: false, modifiers: Modifiers::NONE }]);
        h.step(vec![]);
    };
    // Grab the active chat grip (main topbar / sidebar panel / float header) and drag it to
    // `to`; checks that the dock drag is active mid-way and the pointer is tracked.
    let drag_grip = |h: &mut Headless, to: Pos2| {
        let from = h.app.chat_handle_rect.expect("chat drag grip").center();
        let origin = h.app.chat_dock;
        h.step(vec![Event::PointerMoved(from)]);
        h.step(vec![]);
        h.step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        h.step(vec![]);
        let mut mid = None;
        for i in 1..=10 {
            let t = i as f32 / 10.0;
            let p = Pos2::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            h.step(vec![Event::PointerMoved(p)]);
            if i == 5 {
                mid = Some((h.app.chat_drag, p));
            }
        }
        let (drag, p5) = mid.expect("mid-drag sample");
        let drag = drag.expect("dragging the chat grip starts a dock drag");
        assert_eq!(drag.origin, origin, "the drag remembers where the chat came from");
        assert!((drag.pointer.x - p5.x).abs() < 1.5 && (drag.pointer.y - p5.y).abs() < 1.5, "drag pointer tracks the cursor: {:?} vs {p5:?}", drag.pointer);
        h.step(vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.step(vec![]);
        assert!(h.app.chat_drag.is_none(), "the drag ends on release");
    };
    let saved_dock = |cfg: &std::path::Path| crate::settings::UiSettings::load(cfg).chat_dock;

    // ---- default: chat lives in the main column, grip at the far left of the main topbar ----
    assert_eq!(h.app.chat_dock, ChatDock::Main, "chat starts in the main column");
    assert_eq!(h.app.settings.chat_dock, "main");
    assert_eq!((h.app.chat_sidebar_ratio, h.app.settings.chat_sidebar_ratio), (0.5, 0.5));
    let main_panel = h.app.chat_panel_rect.expect("chat body drawn in the main column");
    let main_handle = h.app.chat_handle_rect.expect("chat drag grip in the main topbar");
    assert!((main_handle.width() - 20.0).abs() < 0.5 && (main_handle.height() - 20.0).abs() < 0.5, "20 px grip slot: {main_handle:?}");
    assert!(main_handle.top() >= 36.0 && main_handle.bottom() <= 84.0, "grip sits in the 48 px topbar: {main_handle:?}");
    assert!(main_handle.left() < 306.0, "grip sits at the far left of the topbar, before the session chip/tabs: {main_handle:?}");
    assert!(main_panel.left() >= 286.0 && main_panel.width() > 800.0, "chat body fills the main column: {main_panel:?}");

    // ---- drag the topbar grip into the left sidebar column -> docked in the sidebar ----
    drag_grip(&mut h, pos2(140.0, 420.0));
    assert_eq!(h.app.chat_dock, ChatDock::Sidebar, "dropping over the sidebar column docks the chat in the sidebar");
    assert_eq!(h.app.settings.chat_dock, "sidebar");
    assert_eq!(saved_dock(&cfg), "sidebar", "dock choice persisted to ui_config.json");
    let raw = std::fs::read_to_string(crate::settings::settings_path(&cfg)).expect("ui_config.json written");
    assert!(raw.contains("\"chat_dock\": \"sidebar\""), "ui_config.json records the dock: {raw}");
    let sidebar = Rect::from_min_max(pos2(46.0, 36.0), pos2(286.0, 800.0));
    let panel = h.app.chat_panel_rect.expect("chat body drawn in the sidebar panel");
    let handle = h.app.chat_handle_rect.expect("sidebar chat header grip");
    assert!(sidebar.contains_rect(panel), "sidebar chat body {panel:?} sits inside the sidebar {sidebar:?}");
    assert!(panel.width() > 180.0 && panel.height() > 150.0, "docked chat stays usable: {panel:?}");
    assert!(handle.top() >= sidebar.top() && handle.bottom() < panel.top(), "grip in the sidebar chat header above the body: {handle:?} {panel:?}");
    assert!(h.app.chat_sash_rect.is_some(), "6 px split sash between the sidebar view and the chat");
    assert!(h.app.chat_dock_float_rect.is_some() && h.app.chat_dock_main_rect.is_some(), "sidebar header offers dock-to-main and float buttons");

    // The timeline + composer render at the ~240 px sidebar width without panicking.
    h.app.state.items.push(crate::state::Item::User { seq: 1, text: "hello from the sidebar".into(), ts: None, images: Vec::new() });
    h.app.state.items.push(crate::state::Item::Assistant {
        seq: 2,
        text: "A reply with `inline code` and a paragraph that wraps across several lines inside the narrow sidebar chat panel.".into(),
        reasoning: String::new(),
        usage: None,
        stop_reason: Some("stop".into()),
        elapsed_ms: 42,
    });
    h.step(vec![]);
    let with_msgs = h.app.chat_panel_rect.expect("sidebar chat still drawn with messages");
    assert!(sidebar.contains_rect(with_msgs), "messages render inside the sidebar chat body: {with_msgs:?}");
    h.app.state.items.clear();
    h.step(vec![]);

    // Split-view consistency: with the chat docked in the sidebar, an open file fills the
    // main column on its own while the chat stays live in the sidebar (split mode and tabs mode).
    h.app.open_file("README.md");
    h.step(vec![]);
    assert_eq!(h.app.split_file_path(), Some("README.md"));
    assert!(
        sidebar.contains_rect(h.app.chat_panel_rect.expect("chat stays in the sidebar while a file is open")),
        "chat stays docked in the sidebar beside the full-width editor"
    );
    h.app.close_split_file();
    h.step(vec![]);
    assert_eq!(h.app.split_file_path(), None);
    assert!(sidebar.contains_rect(h.app.chat_panel_rect.expect("chat back in the sidebar after closing the file")));
    h.app.settings.file_open_mode = "tabs".into();
    h.app.open_file("README.md");
    h.step(vec![]);
    assert_eq!(h.app.split_file_path(), None, "tabs mode has no split pane");
    assert!(
        sidebar.contains_rect(h.app.chat_panel_rect.expect("chat stays in the sidebar in tabs mode")),
        "active file tab fills the main column, chat keeps its sidebar dock"
    );
    h.app.close_tab("file:README.md");
    h.app.settings.file_open_mode = "split".into();
    h.step(vec![]);

    // ---- drag the sidebar panel's grip back into the main area -> Main ----
    drag_grip(&mut h, pos2(800.0, 320.0));
    assert_eq!(h.app.chat_dock, ChatDock::Main, "dropping over the main area docks the chat back in the main column");
    assert_eq!(h.app.settings.chat_dock, "main");
    assert_eq!(saved_dock(&cfg), "main");
    let back = h.app.chat_panel_rect.expect("chat body back in the main column");
    assert!(back.left() >= 286.0 && back.width() > 800.0, "chat body fills the main column again: {back:?}");

    // ---- right-click the grip -> dock menu -> Float chat ----
    let grip = h.app.chat_handle_rect.expect("main grip");
    right_click(&mut h, grip.center());
    assert!(h.app.chat_menu.is_some(), "right-clicking the chat grip opens the dock menu");
    assert_eq!(h.app.chat_menu_hits.len(), 3, "menu lists sidebar, main area and float");
    assert!(h.app.chat_menu_hits.iter().any(|(d, _)| *d == ChatDock::Sidebar) && h.app.chat_menu_hits.iter().any(|(d, _)| *d == ChatDock::Main));
    let float_entry = h.app.chat_menu_hits.iter().find(|(d, _)| *d == ChatDock::Float).map(|(_, r)| *r).expect("Float chat entry");
    h.click(float_entry.center().x, float_entry.center().y);
    h.step(vec![]);
    assert!(h.app.chat_menu.is_none(), "picking an entry closes the menu");
    assert_eq!(h.app.chat_dock, ChatDock::Float, "Float chat floats the chat panel");
    assert_eq!(h.app.settings.chat_dock, "float");
    assert_eq!(saved_dock(&cfg), "float");
    let float_rect = h.app.chat_float.expect("default float rect seeded");
    assert!(float_rect.width() >= 320.0 && float_rect.height() >= 320.0, "float panel respects its minimum size: {float_rect:?}");
    assert!(
        float_rect.left() >= 0.0 && float_rect.top() >= 36.0 && float_rect.right() <= 1280.0 && float_rect.bottom() <= 800.0,
        "float panel clamped into the window: {float_rect:?}"
    );
    let saved = crate::settings::UiSettings::load(&cfg);
    assert!(saved.chat_float.is_some(), "float rect persisted: {:?}", saved.chat_float);
    let float_panel = h.app.chat_panel_rect.expect("floating chat body drawn");
    assert!(float_panel.width() > 100.0 && float_panel.height() > 100.0, "floating chat rect is nonzero: {float_panel:?}");
    assert!(h.app.chat_handle_rect.is_some(), "floating header carries the drag grip");
    assert!(h.app.chat_float_move_rect.is_some() && h.app.chat_float_resize_rect.is_some(), "float header move area and resize grip drawn");
    assert!(h.app.chat_dock_main_rect.is_some() && h.app.chat_dock_sidebar_rect.is_some(), "float header offers main / sidebar dock buttons");

    // ---- float header "dock to main" button restores the main column ----
    let to_main = h.app.chat_dock_main_rect.expect("float header dock-to-main button");
    h.click(to_main.center().x, to_main.center().y);
    h.step(vec![]);
    assert_eq!(h.app.chat_dock, ChatDock::Main, "the float header's main button docks the chat back");
    assert_eq!(saved_dock(&cfg), "main");
    assert!(h.app.chat_panel_rect.expect("main chat body").left() >= 286.0);

    // ---- context menu "Dock chat to sidebar" ----
    let grip = h.app.chat_handle_rect.expect("main grip");
    right_click(&mut h, grip.center());
    let sidebar_entry = h.app.chat_menu_hits.iter().find(|(d, _)| *d == ChatDock::Sidebar).map(|(_, r)| *r).expect("Dock chat to sidebar entry");
    h.click(sidebar_entry.center().x, sidebar_entry.center().y);
    h.step(vec![]);
    assert_eq!(h.app.chat_dock, ChatDock::Sidebar, "the context menu docks the chat to the sidebar");
    assert!(h.app.sidebar_open);
    assert_eq!(saved_dock(&cfg), "sidebar");

    // ---- sidebar/chat split sash: drag resizes and persists, double-click resets to 50/50 ----
    let sash = h.app.chat_sash_rect.expect("sidebar/chat split sash");
    assert!((sash.height() - 6.0).abs() < 0.5, "6 px split sash: {sash:?}");
    let before = h.app.chat_sidebar_ratio;
    h.drag_steps(sash.center(), pos2(sash.center().x, sash.top() - 80.0), 8);
    h.step(vec![]);
    let after = h.app.chat_sidebar_ratio;
    assert!(after > before + 0.05 && after <= 0.75, "dragging the sash up enlarges the chat share: {before} -> {after}");
    let persisted = crate::settings::UiSettings::load(&cfg).chat_sidebar_ratio;
    assert!((persisted - after).abs() < 1e-4, "split ratio persisted on drag release: {persisted} vs {after}");
    let sash = h.app.chat_sash_rect.expect("split sash after resize");
    // Let egui's multi-click window expire so the earlier menu click cannot turn the second
    // click into a triple click (triple clicks are not reported as `double_clicked`).
    for _ in 0..45 {
        h.step(vec![]);
    }
    let p = sash.center();
    h.step(vec![Event::PointerMoved(p)]);
    h.step(vec![]);
    for _ in 0..2 {
        h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    }
    h.step(vec![]);
    assert_eq!(h.app.chat_sidebar_ratio, 0.5, "double-clicking the split sash resets the split to 50/50");
    assert_eq!(crate::settings::UiSettings::load(&cfg).chat_sidebar_ratio, 0.5, "Reset split is persisted");

    // ---- sidebar header buttons: Float chat -> float; the float header's sidebar button -> back ----
    let float_btn = h.app.chat_dock_float_rect.expect("sidebar header float button");
    h.click(float_btn.center().x, float_btn.center().y);
    h.step(vec![]);
    assert_eq!(h.app.chat_dock, ChatDock::Float, "the sidebar header's float button floats the chat");
    assert_eq!(saved_dock(&cfg), "float");
    let sidebar_btn = h.app.chat_dock_sidebar_rect.expect("float header dock-to-sidebar button");
    h.click(sidebar_btn.center().x, sidebar_btn.center().y);
    h.step(vec![]);
    assert_eq!(h.app.chat_dock, ChatDock::Sidebar, "the float header's sidebar button docks the chat to the sidebar");
    assert_eq!(saved_dock(&cfg), "sidebar");

    // ---- drag onto the bottom float strip -> Float, then drag the float header grip onto
    //      the main area -> Main (the float header grip starts the same dock drag) ----
    drag_grip(&mut h, pos2(800.0, 776.0));
    assert_eq!(h.app.chat_dock, ChatDock::Float, "dropping on the bottom float strip floats the chat");
    assert_eq!(saved_dock(&cfg), "float");
    assert!(h.app.chat_handle_rect.expect("float header grip").top() >= 36.0, "drag now starts from the float header grip");

    // The "Chat" title drags the floating panel (persisting the new rect on release) and the
    // bottom-right corner grip resizes it (min 320×320, persisted on release).
    let move_rect = h.app.chat_float_move_rect.expect("float title move area");
    let before_move = h.app.chat_float.expect("float rect before moving");
    let from = pos2(move_rect.left() + 20.0, move_rect.center().y);
    h.drag_steps(from, pos2(from.x - 30.0, from.y + 16.0), 6);
    h.step(vec![]);
    let moved = h.app.chat_float.expect("float rect after moving");
    assert!(
        (moved.left() - (before_move.left() - 30.0)).abs() < 2.0 && (moved.top() - (before_move.top() + 16.0)).abs() < 2.0,
        "dragging the title moves the float panel: {before_move:?} -> {moved:?}"
    );
    let saved = crate::settings::UiSettings::load(&cfg);
    assert!((saved.chat_float.expect("persisted float rect")[0] - moved.left()).abs() < 0.5, "float move persisted on drag stop");
    let grip = h.app.chat_float_resize_rect.expect("float corner resize grip");
    let from = grip.center();
    h.drag_steps(from, pos2(from.x - 80.0, from.y - 60.0), 6);
    h.step(vec![]);
    let resized = h.app.chat_float.expect("float rect after resizing");
    assert!(
        resized.width() < moved.width() - 40.0 && resized.height() < moved.height() - 30.0,
        "dragging the corner grip resizes the float panel: {moved:?} -> {resized:?}"
    );
    assert!(resized.width() >= 320.0 && resized.height() >= 320.0, "float panel keeps its 320x320 minimum: {resized:?}");
    let saved = crate::settings::UiSettings::load(&cfg);
    assert!((saved.chat_float.expect("persisted float rect")[2] - resized.width()).abs() < 0.5, "float resize persisted on drag stop");

    drag_grip(&mut h, pos2(1000.0, 200.0));
    assert_eq!(h.app.chat_dock, ChatDock::Main, "dragging the float header grip onto the main area docks the chat back");
    assert_eq!(saved_dock(&cfg), "main");

    // ---- Esc cancels an in-progress drag: the release is ignored ----
    h.app.set_chat_dock(ChatDock::Main, &h.ctx);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.chat_dock, ChatDock::Main);
    let from = h.app.chat_handle_rect.expect("main grip").center();
    h.step(vec![Event::PointerMoved(from)]);
    h.step(vec![]);
    h.step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    for i in 1..=8 {
        let t = i as f32 / 8.0;
        h.step(vec![Event::PointerMoved(pos2(from.x + (120.0 - from.x) * t, from.y + (420.0 - from.y) * t))]);
    }
    assert!(h.app.chat_drag.is_some(), "drag is active before Esc");
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.chat_drag.is_none(), "Esc cancels the chat dock drag");
    h.step(vec![Event::PointerButton { pos: pos2(120.0, 420.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    assert_eq!(h.app.chat_dock, ChatDock::Main, "releasing after Esc does not drop the chat");
    assert_eq!(saved_dock(&cfg), "main");

    // Restore the default dock at the end.
    h.app.set_chat_dock(ChatDock::Main, &h.ctx);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(saved_dock(&cfg), "main");

    h.app.stop_session();
    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn sidebar_toggles_redock_chat_and_persist() {
    use crate::app::ChatDock;

    let cfg = temp_dir("sidebar_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());

    // Dock the chat in the sidebar; the sidebar opens.
    h.app.set_chat_dock(ChatDock::Sidebar, &h.ctx);
    assert_eq!(h.app.chat_dock, ChatDock::Sidebar);
    assert!(h.app.sidebar_open);

    // Ctrl+B collapses the sidebar and re-docks the chat to the main column.
    h.key(Key::B, Modifiers::COMMAND);
    assert!(!h.app.sidebar_open, "Ctrl+B collapses the sidebar");
    assert_eq!(h.app.chat_dock, ChatDock::Main, "collapsing the sidebar re-docks a sidebar-docked chat");
    assert_eq!(h.app.ui_snapshot()["chat_dock"], "main");
    let saved = crate::settings::UiSettings::load(&cfg);
    assert_eq!(saved.chat_dock, "main", "the re-dock is persisted");
    assert!(!saved.sidebar_open, "the collapsed sidebar is persisted");

    // Ctrl+B reopens the sidebar; the chat stays in the main column.
    h.key(Key::B, Modifiers::COMMAND);
    assert!(h.app.sidebar_open);
    assert_eq!(h.app.chat_dock, ChatDock::Main);

    // The titlebar PanelLeft button collapses and re-docks too.
    h.app.set_chat_dock(ChatDock::Sidebar, &h.ctx);
    assert!(h.app.sidebar_open);
    let toggle_x = titlebar_toggle_x();
    h.click(toggle_x, 17.5);
    assert!(!h.app.sidebar_open, "titlebar toggle collapses the sidebar");
    assert_eq!(h.app.chat_dock, ChatDock::Main, "titlebar toggle re-docks a sidebar-docked chat");
    assert_eq!(crate::settings::UiSettings::load(&cfg).chat_dock, "main");

    // Clicking the active rail icon (which collapses the sidebar directly) re-docks within
    // the frame so the chat never disappears.
    h.app.set_chat_dock(ChatDock::Sidebar, &h.ctx);
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Skills, &h.ctx);
    h.step(vec![]);
    h.step(vec![]);
    let rail_x = 4.0 + (crate::ui::sidebar::RAIL_W - 8.0) / 2.0;
    let rail_cy = crate::ui::TITLEBAR_H + 6.0 + 6.0 + 17.0;
    h.click(rail_x, rail_cy);
    assert!(!h.app.sidebar_open, "clicking the active rail icon collapses the sidebar");
    assert_eq!(h.app.chat_dock, ChatDock::Main, "rail collapse re-docks the chat");

    // The helper itself closes the sidebar, re-docks, and persists.
    h.app.sidebar_open = true;
    h.app.save_settings();
    h.app.set_chat_dock(ChatDock::Sidebar, &h.ctx);
    h.app.set_sidebar_open(false, &h.ctx);
    assert!(!h.app.sidebar_open);
    assert_eq!(h.app.chat_dock, ChatDock::Main);
    assert_eq!(crate::settings::UiSettings::load(&cfg).chat_dock, "main");

    // Toggling the sidebar through the command palette re-docks the chat too.
    h.app.set_chat_dock(ChatDock::Sidebar, &h.ctx);
    h.key(Key::P, Modifiers::COMMAND.plus(Modifiers::SHIFT));
    assert!(h.app.cmd_palette.is_some());
    h.text("toggle sidebar");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.app.cmd_palette.is_none());
    assert!(!h.app.sidebar_open, "the command palette toggle collapses the sidebar");
    assert_eq!(h.app.chat_dock, ChatDock::Main, "the command palette toggle re-docks the chat");
    assert_eq!(crate::settings::UiSettings::load(&cfg).chat_dock, "main");

    // A direct field write that bypasses the helper is repaired at the next frame.
    h.app.set_chat_dock(ChatDock::Sidebar, &h.ctx);
    h.app.sidebar_open = false;
    h.step(vec![]);
    assert_eq!(h.app.chat_dock, ChatDock::Main, "the render pass repairs a collapsed sidebar with a sidebar-docked chat");

    // Persisted legacy state (collapsed sidebar + sidebar dock) is repaired on startup.
    let legacy_cfg = temp_dir("sidebar_legacy_cfg");
    let legacy = crate::settings::UiSettings { sidebar_open: false, chat_dock: "sidebar".into(), ..Default::default() };
    legacy.save(&legacy_cfg).unwrap();
    let h2 = Headless::with_cfg(1280.0, 800.0, legacy_cfg.clone());
    assert!(!h2.app.sidebar_open);
    assert_eq!(h2.app.chat_dock, ChatDock::Main, "a broken persisted dock is repaired on startup");
    assert_eq!(crate::settings::UiSettings::load(&legacy_cfg).chat_dock, "main", "the startup repair is persisted");

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&legacy_cfg);
}
