use super::*;

/// One sequential end-to-end headless flow (shares process-global env/config dir).
#[test]
fn headless_ui_flow() {
    let _env_guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = temp_dir("cfg");
    let ws = temp_dir("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/hello.txt"), "hello world\nsecond line\n").unwrap();
    std::fs::write(ws.join("README.md"), "# demo\n").unwrap();
    std::env::set_var("TEA_CONFIG_DIR", &root);
    std::env::set_var("TEA_LANG", "zh");
    std::env::set_var("TEA_BIN", "C:/definitely/missing/te.exe");
    std::env::remove_var("TEA_DEBUG_TB");
    std::env::remove_var("TEA_DEBUG_LAYOUT");

    let mut h = Headless::new(1280.0, 800.0);
    let full = h.app.state.workspace.clone();
    assert!(full.is_empty(), "no workspace should be remembered in a fresh config dir");

    // ---- initial layout: no right sidebar, no embedded terminal, left sidebar on Skills ----
    assert!(h.app.sidebar_open);
    assert_eq!(h.app.left_view, LeftView::Skills, "the left sidebar defaults to the Skills view");
    assert_eq!(h.app.settings.layout_version, 3, "round-31 layout generation is persisted");
    assert!(!h.app.debug_window_open, "the debug window starts closed");
    assert!(h.app.dialog.is_none());
    assert!(h.app.menu_open.is_none());

    // ---- title bar: only the sidebar toggle remains (placement differs on macOS) ----
    let toggle_x = titlebar_toggle_x();
    h.click(toggle_x, 17.5);
    assert!(!h.app.sidebar_open, "titlebar sidebar toggle collapses the sidebar");
    h.click(toggle_x, 17.5);
    assert!(h.app.sidebar_open);

    // ---- left activity rail: 7 view icons (… + Chats) + settings gear pinned at the bottom ----
    // Rail rect width 46 inset by (4,6) → card top = TITLEBAR_H + 6, centre x = 23.
    // Icons are 34px tiles with a 40px pitch; first centre = card top + 6 + 17.
    let rail_x = 4.0 + (crate::ui::sidebar::RAIL_W - 8.0) / 2.0;
    let rail_cy = |i: usize| crate::ui::TITLEBAR_H + 6.0 + 6.0 + 17.0 + i as f32 * 40.0;
    assert_eq!(rail_cy(5), 265.0);
    h.click(rail_x, rail_cy(2));
    assert_eq!(h.app.left_view, LeftView::Files, "Files icon on the rail opens the file tree");
    h.click(rail_x, rail_cy(3));
    assert_eq!(h.app.left_view, LeftView::SourceControl, "Git branch icon on the rail opens Source Control");
    h.step(vec![]);
    h.click(rail_x, rail_cy(4));
    assert_eq!(h.app.left_view, LeftView::Items, "Items icon on the rail opens Items & Tasks in the left sidebar");
    h.step(vec![]);
    h.step(vec![]);
    h.click(rail_x, rail_cy(5));
    assert_eq!(h.app.left_view, LeftView::Memory, "Memory icon on the rail opens the agent memory view");
    h.step(vec![]);
    h.step(vec![]);
    h.click(rail_x, rail_cy(1));
    assert_eq!(h.app.left_view, LeftView::Plugins, "Plugins icon on the rail opens the plugin list");
    h.click(rail_x, rail_cy(0));
    assert_eq!(h.app.left_view, LeftView::Skills, "Skills icon on the rail opens the skill list");

    // Memory view without a workspace: saving warns and writes nothing.
    h.click(rail_x, rail_cy(5));
    assert_eq!(h.app.left_view, LeftView::Memory);
    h.app.memory_text = "note".into();
    h.app.save_memory();
    assert!(
        h.app.state.toasts.last().map(|t| t.level == "warn" && t.text.contains("工作区")).unwrap_or(false),
        "saving memory without a workspace shows a localized warning toast: {:?}",
        h.app.state.toasts.last().map(|t| &t.text)
    );
    assert!(!ws.join(".tea").exists(), "no memory file is written outside a workspace");
    h.app.memory_text.clear();
    h.click(rail_x, rail_cy(0));
    assert_eq!(h.app.left_view, LeftView::Skills);

    // ---- Chats view (dedicated rail icon): full-height history manager + New chat ----
    // The old bottom mini chat-history pane is gone; history only shows in the Chats view.
    assert!(h.app.chats_new_rect.is_none(), "the Skills view no longer pins a mini chat-history pane at the bottom");
    h.click(rail_x, rail_cy(6));
    assert_eq!(h.app.left_view, LeftView::Chats, "the speech-bubble icon on the rail opens the Chats view");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.sidebar_open, "Chats opens the left sidebar");
    let new_chat_rect = h.app.chats_new_rect.expect("the Chats view shows a full-width New chat action");
    let chats_list_rect = h.app.chats_list_rect.expect("the Chats view shows the session list");
    assert!(chats_list_rect.height() > 400.0, "the Chats list fills the sidebar height (not a bottom mini pane): {:?}", chats_list_rect);
    h.app.active_tab = "file:src/hello.txt".into(); // start on another tab so the click is what switches back
    h.click(new_chat_rect.center().x, new_chat_rect.center().y);
    assert_eq!(h.app.active_tab, "agent", "the Chats New chat action starts a new chat (agent tab)");
    assert_eq!(h.app.left_view, LeftView::Chats, "New chat keeps the Chats view open");
    h.step(vec![]);
    h.click(rail_x, rail_cy(0));
    assert_eq!(h.app.left_view, LeftView::Skills);
    h.step(vec![]);
    assert!(h.app.chats_new_rect.is_none(), "leaving Chats removes the chat manager from the sidebar");
    assert!(h.app.chats_list_rect.is_none(), "the mini history pane does not appear in other views");

    // ---- settings: the gear pinned to the bottom of the activity rail opens / closes it ----
    // Rail card bottom = 800 − 6; gear centre = card bottom − 6 − 17 = 771, x = 23.
    let gear_y = 800.0 - 6.0 - 6.0 - 17.0;
    h.click(rail_x, gear_y);
    assert!(h.app.settings_open, "the activity-rail settings gear opens settings");
    assert_eq!(h.app.settings_page, SettingsPage::Appearance);
    // Theme picker (R5): one quiet row of 4 compact dot+name options (no 120×38 cards).
    h.step(vec![]);
    let theme_ids: Vec<crate::theme::ThemeId> = h.app.theme_item_rects.iter().map(|(th, _)| *th).collect();
    assert_eq!(theme_ids, crate::theme::ThemeId::ALL.to_vec(), "the theme row lists all four themes");
    assert!(
        h.app.theme_item_rects.iter().all(|(_, r)| r.height() <= 28.0 && r.width() < 140.0),
        "theme options are compact dot+name items: {:?}",
        h.app.theme_item_rects
    );
    assert!(h.app.theme_item_rects.windows(2).all(|w| w[1].1.left() >= w[0].1.right()), "theme dots flow left to right");
    let cream = h.app.theme_item_rects.iter().find(|(th, _)| *th == crate::theme::ThemeId::Cream).map(|(_, r)| *r).expect("cream theme dot");
    h.click(cream.center().x, cream.center().y);
    assert_eq!(h.app.theme, crate::theme::ThemeId::Cream, "clicking the Cream dot switches the theme");
    assert_eq!(h.app.settings.theme, "cream", "the theme choice is persisted in UiSettings");
    h.step(vec![]);
    let light = h.app.theme_item_rects.iter().find(|(th, _)| *th == crate::theme::ThemeId::Light).map(|(_, r)| *r).expect("light theme dot");
    h.click(light.center().x, light.center().y);
    assert_eq!(h.app.theme, crate::theme::ThemeId::Light, "clicking the Default dot switches back from Cream");
    assert_eq!(h.app.settings.theme, "light");
    // Grouped settings nav — General (Appearance, Models & API, Agent & session, Prompts),
    // Tools (Skills, Plugins, MCP services, Computer Use, Agents), Data (Usage & runtime,
    // Workspace trust, Agent Trace), Tea (About Tea).
    h.step(vec![]);
    let nav_order: Vec<SettingsPage> = h.app.settings_nav_rects.iter().map(|(p, _)| *p).collect();
    assert_eq!(
        nav_order,
        vec![
            SettingsPage::Appearance,
            SettingsPage::Providers,
            SettingsPage::AgentSession,
            SettingsPage::Prompts,
            SettingsPage::Skills,
            SettingsPage::Plugins,
            SettingsPage::Mcp,
            SettingsPage::ComputerUse,
            SettingsPage::Agents,
            SettingsPage::Host,
            SettingsPage::Trust,
            SettingsPage::AgentTrace,
            SettingsPage::About,
        ],
        "settings nav is grouped General / Tools / Data / Tea"
    );
    for expected in [
        SettingsPage::Providers,
        SettingsPage::AgentSession,
        SettingsPage::Prompts,
        SettingsPage::Skills,
        SettingsPage::Plugins,
        SettingsPage::Mcp,
        SettingsPage::ComputerUse,
        SettingsPage::Agents,
        SettingsPage::Host,
        SettingsPage::Trust,
        SettingsPage::AgentTrace,
        SettingsPage::About,
    ] {
        let p = settings_nav_center(&h.app, expected);
        h.click(p.x, p.y);
        h.step(vec![]);
        h.step(vec![]);
        assert_eq!(h.app.settings_page, expected, "settings nav selects {expected:?}");
    }
    let appearance_p = settings_nav_center(&h.app, SettingsPage::Appearance);
    h.click(appearance_p.x, appearance_p.y);
    assert_eq!(h.app.settings_page, SettingsPage::Appearance);
    let back = h.app.settings_nav_back_rect.expect("settings nav Back row rect");
    h.click(back.center().x, back.center().y);
    assert!(!h.app.settings_open, "Back closes the settings sheet");
    // The gear toggles settings closed again, and highlights while open.
    h.click(rail_x, gear_y);
    assert!(h.app.settings_open);
    h.click(rail_x, gear_y);
    assert!(!h.app.settings_open, "clicking the gear again closes settings");
    // Ctrl+, opens settings from anywhere.
    h.key(Key::Comma, Modifiers::COMMAND);
    assert!(h.app.settings_open, "Ctrl+, opens settings");
    h.key(Key::Escape, Modifiers::NONE);
    h.step(vec![]);
    if h.app.settings_open {
        h.app.settings_open = false;
        h.step(vec![]);
    }

    // ---- title-bar menus: File · Edit · Run · Help ----
    h.step(vec![]);
    let menus: Vec<Menu> = h.app.menu_title_rects.iter().map(|(m, _)| *m).collect();
    assert_eq!(menus, vec![Menu::File, Menu::Edit, Menu::Run, Menu::Help], "all four menus fit at 1280 px");
    let file_pt = h.menu_title(Menu::File);
    let edit_pt = h.menu_title(Menu::Edit);
    let run_pt = h.menu_title(Menu::Run);
    let help_pt = h.menu_title(Menu::Help);
    // The menu bar sits right of the borderless "Tea" brand wordmark (measured ink width at
    // 20 pt ink height, starting at x = 10) and left of the search box.
    let test_painter = h.ctx.layer_painter(egui::LayerId::background());
    let brand_end = 10.0 + crate::icons::brand_wordmark_size(&test_painter, 20.0).x;
    assert!(brand_end > 40.0 && brand_end < 90.0, "the 20 pt brand wordmark should be ~59 pt wide, got {brand_end}");
    assert!(file_pt.x > brand_end + 8.0, "menus start right of the brand wordmark");
    assert!(edit_pt.x > file_pt.x && run_pt.x > edit_pt.x && help_pt.x > run_pt.x, "menus run left to right after the brand");
    assert!(help_pt.x < h.app.search.anchor.map(|r| r.left()).unwrap_or(f32::MAX), "menus stay left of the search box");
    h.click(file_pt.x, file_pt.y);
    assert_eq!(h.app.menu_open, Some(Menu::File), "clicking File opens its drop-down");
    assert!(h.app.menu_popup_rect.is_some(), "the drop-down is laid out under the title");
    // While a menu is open, hovering another title switches to it.
    h.step(vec![Event::PointerMoved(edit_pt)]);
    h.step(vec![]);
    assert_eq!(h.app.menu_open, Some(Menu::Edit), "hovering Edit while a menu is open switches menus");
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.app.menu_open, None, "Esc closes the open menu");
    // Clicking the open menu title again toggles it closed; clicking outside closes it.
    h.click(file_pt.x, file_pt.y);
    assert_eq!(h.app.menu_open, Some(Menu::File));
    h.click(file_pt.x, file_pt.y);
    assert_eq!(h.app.menu_open, None, "clicking the open menu title again closes it");
    h.click(file_pt.x, file_pt.y);
    assert_eq!(h.app.menu_open, Some(Menu::File));
    h.click(1200.0, 60.0); // empty top-bar area of the main column
    assert_eq!(h.app.menu_open, None, "clicking outside the menu closes it");

    // File → Settings… opens the settings sheet; Esc closes it.
    h.menu_click(Menu::File, MenuAction::Settings);
    assert!(h.app.settings_open, "File → Settings… opens settings");
    assert_eq!(h.app.settings_page, SettingsPage::Appearance);
    assert_eq!(h.app.menu_open, None, "choosing a menu item closes the menu");
    h.key(Key::Escape, Modifiers::NONE);
    h.step(vec![]);
    assert!(!h.app.settings_open);

    // File → New session settings… opens the small dialog instead of a settings page.
    h.menu_click(Menu::File, MenuAction::SessionDefaults);
    assert_eq!(h.app.dialog, Some(Dialog::SessionDefaults));
    assert!(!h.app.settings_open);
    h.step(vec![]);
    h.step(vec![]);
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.app.dialog, None, "Esc closes the dialog");

    // Edit → Find in Files focuses the title-bar search box.
    h.menu_click(Menu::Edit, MenuAction::FindInFiles);
    h.step(vec![]);
    let box_focused = h.app.search.box_id.map(|id| h.ctx.memory(|m| m.focused()) == Some(id)).unwrap_or(false);
    assert!(box_focused, "Edit → Find in Files focuses the title-bar search box");
    assert!(!h.app.search.hide_dropdown);
    assert_eq!(h.app.search.scope, crate::app::SearchScope::Content, "Edit → Find in Files scopes the box to file content");
    h.key(Key::Escape, Modifiers::NONE);
    h.step(vec![]);

    // Run → Open debug window opens the independent OS debug window.
    h.menu_click(Menu::Run, MenuAction::OpenDebugWindow);
    assert!(h.app.debug_window_open, "Run → Open debug window opens the external debug window");
    assert_eq!(h.app.menu_open, None);
    h.step(vec![]);
    h.step(vec![]); // draws the debug window viewport (debug::draw) without panicking
    h.app.debug_window_open = false;
    h.step(vec![]);
    h.step(vec![]);

    // Run → Problems… opens the activity dialog; Esc closes it.
    h.menu_click(Menu::Run, MenuAction::OpenProblems);
    assert_eq!(h.app.dialog, Some(Dialog::Problems));
    assert_eq!(h.app.dialog_tab, ActivityTab::Problems);
    h.step(vec![]);
    h.step(vec![]);
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.app.dialog, None);

    // Run → Events & output… opens the same dialog on its Events tab.
    h.menu_click(Menu::Run, MenuAction::OpenEventsOutput);
    assert_eq!(h.app.dialog, Some(Dialog::EventsOutput));
    assert_eq!(h.app.dialog_tab, ActivityTab::Events);
    h.step(vec![]);
    h.step(vec![]);
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.app.dialog, None);

    // Ctrl+Shift+M opens the Problems dialog; Esc closes it.
    h.key(Key::M, Modifiers::COMMAND.plus(Modifiers::SHIFT));
    assert_eq!(h.app.dialog, Some(Dialog::Problems), "Ctrl+Shift+M opens the Problems dialog");
    assert_eq!(h.app.dialog_tab, ActivityTab::Problems);
    h.step(vec![]);
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.app.dialog, None);

    // Help → Host, balance & session… opens the host status dialog.
    h.menu_click(Menu::Help, MenuAction::HostStatus);
    assert_eq!(h.app.dialog, Some(Dialog::HostStatus));
    h.step(vec![]);
    h.step(vec![]);
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.app.dialog, None);

    // ---- round 34: floating windows are draggable and non-modal ----
    // Open the New session settings dialog: no blocking backdrop (the main UI underneath
    // stays clickable), dragging its title row moves the window and the position is
    // remembered; clicking outside neither closes it nor gets swallowed.
    h.app.dialog = Some(Dialog::SessionDefaults);
    h.step(vec![]);
    h.step(vec![]);
    let rect0 = h.app.window_rects.get("dialog-session").copied().expect("dialog rect recorded");
    assert!(rect0.width() > 300.0 && rect0.height() > 60.0, "dialog card laid out: {rect0:?}");
    let from = pos2(rect0.left() + 70.0, rect0.top() + 34.0); // title row (frame margin 20 + 14), left of the × button
    h.drag_steps(from, pos2(from.x + 120.0, from.y + 70.0), 4);
    let moved = h.app.window_rects.get("dialog-session").copied().expect("dialog rect after drag");
    assert!((moved.left() - rect0.left() - 120.0).abs() < 3.0, "title-row drag moves the dialog horizontally: {rect0:?} -> {moved:?}");
    assert!((moved.top() - rect0.top() - 70.0).abs() < 3.0, "title-row drag moves the dialog vertically: {rect0:?} -> {moved:?}");
    assert_eq!(h.app.dialog, Some(Dialog::SessionDefaults), "dragging keeps the dialog open");
    assert!(h.app.floating_positions.contains_key("dialog-session"), "dragged position is remembered");
    // Round 35: dragging the very top edge (inside the card's 20 px top margin) moves the
    // window too — not only the title row a little lower.
    let top_from = pos2(moved.left() + 70.0, moved.top() + 3.0);
    h.drag_steps(top_from, pos2(top_from.x + 50.0, top_from.y + 20.0), 4);
    let moved_top = h.app.window_rects.get("dialog-session").copied().expect("dialog rect after top-edge drag");
    assert!((moved_top.left() - moved.left() - 50.0).abs() < 3.0, "dragging the very top edge of a dialog moves it horizontally: {moved:?} -> {moved_top:?}");
    assert!((moved_top.top() - moved.top() - 20.0).abs() < 3.0, "dragging the very top edge of a dialog moves it vertically: {moved:?} -> {moved_top:?}");
    let moved = moved_top;
    // Clicking the activity rail outside the dialog reaches the main UI (switch to Files)
    // and the dialog stays open (non-modal, no click-outside close).
    h.click(rail_x, rail_cy(2));
    h.step(vec![]);
    assert_eq!(h.app.left_view, LeftView::Files, "clicks outside the floating window reach the main UI");
    assert_eq!(h.app.dialog, Some(Dialog::SessionDefaults), "a click outside does not close the floating window");
    // The composer still accepts clicking + typing while the dialog is open.
    let cx = (moved.left() - 40.0).max(310.0);
    h.click(cx, 710.0);
    h.text("typed under dialog");
    assert_eq!(h.app.composer_text, "typed under dialog", "the composer accepts input while a floating window is open");
    h.app.composer_text.clear();
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.app.dialog, None, "Esc still closes the floating window");

    // Settings sheet: draggable via its title block and non-modal (rail clicks reach the UI).
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Appearance;
    h.step(vec![]);
    h.step(vec![]);
    let srect0 = h.app.window_rects.get("settings").copied().expect("settings sheet rect recorded");
    let sfrom = pos2(srect0.left() + 224.0 + 60.0, srect0.top() + 28.0); // title block in the content header
    h.drag_steps(sfrom, pos2(sfrom.x - 60.0, sfrom.y + 40.0), 4);
    let smoved = h.app.window_rects.get("settings").copied().expect("settings sheet rect after drag");
    assert!((smoved.left() - srect0.left() + 60.0).abs() < 3.0, "settings sheet drags horizontally: {srect0:?} -> {smoved:?}");
    assert!((smoved.top() - srect0.top() - 40.0).abs() < 3.0, "settings sheet drags vertically: {srect0:?} -> {smoved:?}");
    assert!(h.app.settings_open, "dragging keeps the settings sheet open");
    // Clicking a rail icon outside the sheet reaches the rail (switches view).
    h.click(rail_x, rail_cy(0));
    h.step(vec![]);
    assert_eq!(h.app.left_view, LeftView::Skills, "clicks outside the settings sheet reach the activity rail");
    h.app.settings_open = false;
    // Reset remembered window positions / view so later assertions see default placement.
    h.app.floating_positions.clear();
    h.app.window_rects.clear();
    h.app.left_view = LeftView::Skills;

    // ---- round 35: the main desktop surface is a real window in the stack ----
    // Main window + settings + every floating window are reorderable Middle-order windows:
    // clicking the visible desktop raises it in front of settings/other windows; clicking a
    // floating window or reopening it from an entry point raises it back to the front.
    let main_layer = crate::ui::overlays::main_window_layer_id();
    let settings_layer = crate::ui::overlays::window_layer_id("settings");
    let prompt_layer = crate::ui::overlays::window_layer_id("prompt");
    let main_spot = pos2(1240.0, 420.0);
    h.app.settings_open = false;
    h.app.window_rects.clear();
    h.step(vec![]);
    h.click(rail_x, gear_y);
    assert!(h.app.settings_open, "gear opens settings");
    h.step(vec![]);
    h.step(vec![]);
    let srect = h.app.window_rects.get("settings").copied().expect("settings rect");
    assert!(!srect.contains(main_spot), "test point lies on the visible main window: {srect:?}");
    assert_eq!(h.ctx.layer_id_at(srect.center()), Some(settings_layer), "settings is in front after opening");
    // Dragging the very top edge (inside the card's top margin) moves the settings sheet.
    let top_from = pos2(srect.left() + 260.0, srect.top() + 3.0);
    h.drag_steps(top_from, pos2(top_from.x - 40.0, top_from.y + 30.0), 4);
    let srect_top = h.app.window_rects.get("settings").copied().expect("settings rect after top-edge drag");
    assert!((srect_top.left() - srect.left() + 40.0).abs() < 3.0, "dragging the settings sheet's top edge moves it horizontally: {srect:?} -> {srect_top:?}");
    assert!((srect_top.top() - srect.top() - 30.0).abs() < 3.0, "dragging the settings sheet's top edge moves it vertically: {srect:?} -> {srect_top:?}");
    // Put the sheet back at its centred default for the click-layout tests below.
    h.app.floating_positions.clear();
    h.step(vec![]);
    h.step(vec![]);
    let srect = h.app.window_rects.get("settings").copied().expect("settings rect re-centred");
    // Clicking a visible part of the main window raises the main window in front of settings.
    h.click(main_spot.x, main_spot.y);
    h.step(vec![]);
    assert_eq!(h.ctx.layer_id_at(srect.center()), Some(main_layer), "clicking the desktop window raises it in front of settings");
    assert!(h.app.settings_open, "settings stays open behind the main window");
    // Clicking the gear while settings is covered by the main window brings it back to the
    // front in one click (does not close it).
    h.click(rail_x, gear_y);
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.settings_open, "gear raises buried settings instead of closing it");
    assert_eq!(h.ctx.layer_id_at(srect.center()), Some(settings_layer), "gear brings settings back in front of the main window");
    // With settings already in front, the gear toggles it closed again.
    h.click(rail_x, gear_y);
    h.step(vec![]);
    assert!(!h.app.settings_open, "gear closes settings when it was already in front");

    // A child window opened from settings (prompt editor) appears in front of settings;
    // clicking the desktop covers it too, and reopening it from its entry raises it again.
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Prompts;
    h.step(vec![]);
    h.step(vec![]);
    h.app.prompt_draft = None;
    // Click the actual painted "+ New prompt" label instead of a hard-coded point: the
    // settings layout shifts slightly between platform fonts.
    let click_new_prompt = |h: &mut Headless| {
        let label = format!("+ {}", crate::i18n::t("New prompt"));
        let rect = find_text_rect(&h.shapes, &label).unwrap_or_else(|| panic!("+ New prompt button not found ({label})"));
        h.click(rect.center().x, rect.center().y);
    };
    click_new_prompt(&mut h);
    assert!(h.app.prompt_draft.is_some(), "clicking + New prompt opens the prompt editor");
    for _ in 0..3 {
        h.step(vec![]);
    }
    let prect = h.app.window_rects.get("prompt").copied().expect("prompt rect");
    assert_eq!(h.ctx.layer_id_at(prect.center()), Some(prompt_layer), "prompt editor opens in front of settings");
    h.click(main_spot.x, main_spot.y);
    h.step(vec![]);
    assert_eq!(h.ctx.layer_id_at(prect.center()), Some(main_layer), "clicking the desktop window covers the prompt editor");
    assert_eq!(h.ctx.layer_id_at(srect.center()), Some(main_layer), "clicking the desktop window covers settings too");
    assert!(h.app.prompt_draft.is_some(), "the prompt editor stays open behind the desktop window");
    // Bring settings back with the gear, then click + New prompt again: the already-open
    // prompt editor is raised in front of settings instead of staying buried.
    h.click(rail_x, gear_y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.ctx.layer_id_at(srect.center()), Some(settings_layer), "gear brings settings back in front");
    click_new_prompt(&mut h);
    for _ in 0..3 {
        h.step(vec![]);
    }
    assert_eq!(h.ctx.layer_id_at(prect.center()), Some(prompt_layer), "reopening a buried window from its entry raises it in front of settings");
    // Esc closes the prompt editor first; settings stays open.
    h.key(Key::Escape, Modifiers::NONE);
    h.step(vec![]);
    assert!(h.app.prompt_draft.is_none(), "Esc closes the prompt editor");
    assert!(h.app.settings_open, "Esc on the prompt editor leaves settings open");
    h.app.settings_open = false;
    h.app.floating_positions.clear();
    h.app.window_rects.clear();
    h.step(vec![]);
    h.step(vec![]);

    // Run → Compile without a workspace only toasts a warning.
    h.app.run_project_action(crate::app::ProjectAction::Build);
    assert!(h.app.state.toasts.last().map(|t| t.level == "warn").unwrap_or(false), "Compile without a workspace warns");

    // ---- workspace + title-bar global search (Ctrl+P focuses it) + editor ----
    let ws_str = ws.to_string_lossy().to_string();
    h.app.set_workspace(ws_str.clone(), &h.ctx);
    h.step(vec![]);
    assert!(h.app.root_path.is_some());
    assert!(h.app.tree_children.get("").map(|v| v.len()).unwrap_or(0) >= 2, "explorer lists workspace entries");
    assert!(h.app.memory_loaded && h.app.memory_error.is_none(), "set_workspace loads the (missing) memory file as empty");

    // ---- Memory view: view / edit <workspace>/.tea/MEMORY.md ----
    h.click(rail_x, rail_cy(5));
    assert_eq!(h.app.left_view, LeftView::Memory);
    h.app.memory_text = "- prefer Chinese\n- build: cargo test\n".into();
    h.app.save_memory();
    let mem_path = ws.join(".tea").join("MEMORY.md");
    assert_eq!(
        std::fs::read_to_string(&mem_path).unwrap_or_default(),
        "- prefer Chinese\n- build: cargo test\n",
        "Save memory writes .tea/MEMORY.md (creating .tea)"
    );
    assert!(h.app.state.toasts.last().map(|t| t.level == "success").unwrap_or(false), "saving memory toasts success");
    h.app.memory_text.clear();
    h.app.load_memory();
    assert!(h.app.memory_text.contains("prefer Chinese"), "Reload reads the memory file back");
    h.step(vec![]);
    h.step(vec![]); // renders the memory editor with text
    assert!(h.app.memory_error.is_none());

    h.key(Key::P, Modifiers::COMMAND);
    h.step(vec![]);
    let box_focused = h.app.search.box_id.map(|id| h.ctx.memory(|m| m.focused()) == Some(id)).unwrap_or(false);
    assert!(box_focused, "Ctrl+P focuses the title-bar search box");
    h.text("hello");
    assert_eq!(h.app.search.query, "hello", "typing goes into the title-bar search box");
    let found = h.wait_for(250, |a| !a.search.loading && a.search.file_results.iter().any(|f| f["path"] == "src/hello.txt"));
    assert!(found, "title-bar search returns files: {:?}", h.app.search.file_results);
    assert_eq!(h.app.search.file_results[0]["path"], "src/hello.txt", "an exact name match ranks first: {:?}", h.app.search.file_results);
    h.step(vec![]);
    assert!(h.app.search.dropdown.is_some(), "the results dropdown opens below the title-bar search box");
    assert!(
        h.app.search.content_results.iter().any(|m| m["path"] == "src/hello.txt"),
        "the same query also returns text-content matches: {:?}",
        h.app.search.content_results
    );
    assert_eq!(h.app.search.scope, crate::app::SearchScope::Files, "Ctrl+P scopes the command box to file names");
    let all_hits = crate::ui::title_search::hits(&h.app);
    assert!(
        all_hits.iter().all(|hit| matches!(hit, crate::ui::title_search::Hit::File(_))),
        "Ctrl+P must not mix content hits into file navigation: {all_hits:?}"
    );
    let dd = h.app.search.dropdown.expect("dropdown rect is recorded every frame");
    let files_only_h = 6.0 + 6.0 + 24.0 + 26.0; // frame margin + header + one file row
    assert!(
        dd.height() >= files_only_h && dd.height() < files_only_h + 80.0,
        "file-scoped dropdown contains only the file group (height {}, hits {})",
        dd.height(),
        all_hits.len()
    );
    h.key(Key::F, Modifiers::COMMAND.plus(Modifiers::SHIFT));
    h.step(vec![]);
    assert_eq!(h.app.search.scope, crate::app::SearchScope::Content);
    let content_hits = crate::ui::title_search::hits(&h.app);
    assert!(
        content_hits.iter().all(|hit| matches!(hit, crate::ui::title_search::Hit::Content { .. })),
        "Ctrl+Shift+F shows only content matches: {content_hits:?}"
    );
    h.key(Key::P, Modifiers::COMMAND);
    h.step(vec![]);
    assert_eq!(h.app.search.scope, crate::app::SearchScope::Files);
    h.key(Key::Enter, Modifiers::NONE);
    h.step(vec![]);
    assert!(h.app.search.hide_dropdown, "Enter dismisses the dropdown");
    assert_eq!(h.app.active_tab, "file:src/hello.txt");
    assert!(h.app.files.get("src/hello.txt").map(|b| b.content.contains("hello world")).unwrap_or(false), "file loaded into the editor");
    h.key(Key::F, Modifiers::COMMAND.plus(Modifiers::SHIFT));
    h.step(vec![]);
    h.key(Key::Escape, Modifiers::NONE);
    h.step(vec![]);
    assert!(h.app.search.query.is_empty(), "Escape in the focused search box clears the query");

    // Ctrl+S writes the active file to disk.
    if let Some(b) = h.app.files.get_mut("src/hello.txt") {
        b.content.push_str("edited\n");
        b.dirty = true;
    }
    h.key(Key::S, Modifiers::COMMAND);
    let saved = std::fs::read_to_string(ws.join("src/hello.txt")).unwrap_or_default();
    assert!(saved.contains("edited"), "Ctrl+S writes the active file: {saved:?}");

    // ---- back to chat + composer input ----
    h.app.set_active_tab("agent");
    // Sending requires a configured provider; use the env-keyed built-in here so the
    // session-start path is exercised (TEA_BIN is missing, so the spawn fails afterwards).
    h.app.settings.provider = "deepseek".into();
    h.step(vec![]);
    h.click(500.0, 700.0); // composer input area (main column sits right of the rail + sidebar)
    h.text("hi there");
    assert_eq!(h.app.composer_text, "hi there", "typing goes into the composer");

    // Enter sends: the prompt is queued (a session start is attempted; TEA_BIN is missing
    // in this test so the spawn fails afterwards) and the composer is cleared / remembered.
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(h.app.composer_text, "", "Enter sends the message and clears the composer");
    assert_eq!(h.app.pending_prompt.as_ref().map(|p| p.text.as_str()), Some("hi there"), "Enter queues the prompt for the session");
    assert_eq!(h.app.composer_history.last().map(String::as_str), Some("hi there"), "sent prompts are remembered for ↑ recall");
    h.app.pending_prompt = None;
    h.app.start_error.clear();

    // ↑ / ↓ recall sent prompts; ↓ past the newest restores what was being typed.
    h.step(vec![]);
    h.click(500.0, 700.0);
    h.text("draft");
    assert_eq!(h.app.composer_text, "draft");
    h.key(Key::ArrowUp, Modifiers::NONE);
    assert_eq!(h.app.composer_text, "hi there", "↑ recalls the last sent prompt");
    h.key(Key::ArrowDown, Modifiers::NONE);
    assert_eq!(h.app.composer_text, "draft", "↓ restores the draft after the newest history entry");
    h.app.composer_text.clear();

    // ---- provider profiles: multi-select model list + chat model picker choices ----
    let mut draft = crate::app::ProfileDraft::blank();
    draft.name = "Relay Test".into();
    draft.kind = "anthropic".into();
    draft.auth = "bearer".into();
    draft.base_url = "https://relay.example/v1".into();
    draft.model = "m-default".into();
    draft.picked = vec!["m-default".into(), "m-2".into()];
    h.app.profile_draft = Some(draft);
    h.app.save_profile_draft(&h.ctx);
    let saved = h.app.profiles.iter().find(|p| p.name == "Relay Test").cloned().expect("profile saved");
    assert_eq!(saved.models, vec!["m-default".to_string(), "m-2".to_string()], "picked models persist with the profile");
    let pid = saved.id.clone();
    h.app.settings.provider = format!("profile:{pid}");
    h.app.settings.model.clear();
    assert_eq!(
        crate::ui::chat::provider_model_choices(&h.app),
        vec!["m-default".to_string(), "m-2".to_string()],
        "chat model picker lists every saved model of the profile"
    );
    h.app.settings.model = "custom-x".into();
    assert_eq!(
        crate::ui::chat::provider_model_choices(&h.app),
        vec!["m-default".to_string(), "m-2".to_string(), "custom-x".to_string()],
        "a custom model id stays listed"
    );
    // The model popup draws with the dropdown (no panic) and the provider combo.
    h.app.settings.model.clear();
    h.app.model_popup = true;
    h.app.model_anchor = Some(Rect::from_min_size(pos2(700.0, 720.0), vec2(140.0, 24.0)));
    h.step(vec![]);
    h.step(vec![]);
    h.app.model_popup = false;
    h.step(vec![]);
    // Built-in providers expose their known models; bare endpoints keep the text field.
    h.app.settings.provider = "deepseek".into();
    h.app.settings.model.clear();
    assert_eq!(crate::ui::chat::provider_model_choices(&h.app), vec!["deepseek-flash".to_string(), "deepseek-v4-pro".to_string()]);
    h.app.settings.provider = "openai-compatible".into();
    assert!(crate::ui::chat::provider_model_choices(&h.app).is_empty(), "bare OpenAI-compatible endpoints keep a free-text model field");
    h.app.settings.provider.clear();
    h.app.delete_profile(&pid);
    h.app.save_settings();
    h.step(vec![]);

    // ---- debug window: breakpoints persist, and the debug panel draws inside the external
    //      viewport (no right sidebar any more) ----
    h.app.debug_toggle_bp("src/hello.txt", 2);
    assert_eq!(h.app.debug_bps.len(), 1);
    assert_eq!(h.app.debug_bps[0].line, 2);
    h.app.debug_window_open = true;
    h.step(vec![]);
    h.step(vec![]);
    h.app.debug_window_open = false;
    h.step(vec![]);
    h.app.debug_add_bp("src/hello.txt".into(), 2, Some("x > 0".into()));
    assert_eq!(h.app.debug_bps.len(), 1, "re-adding the same line updates the condition");
    assert_eq!(h.app.debug_bps[0].condition.as_deref(), Some("x > 0"));
    h.app.debug_set_bp_condition(0, String::new());
    assert!(h.app.debug_bps[0].condition.is_none());
    h.app.debug_remove_bp(0);
    assert!(h.app.debug_bps.is_empty());

    // ---- Items view: the old right-panel Items tab now renders inside the left sidebar ----
    h.click(rail_x, rail_cy(4));
    assert_eq!(h.app.left_view, LeftView::Items);
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.sidebar_open, "Items opens the left sidebar");
    h.click(rail_x, rail_cy(0));
    assert_eq!(h.app.left_view, LeftView::Skills);
    h.step(vec![]);

    // ---- the old collapsible bottom chat-history mini-pane is gone: Chats is always full height ----
    assert!(!h.app.settings.sessions_collapsed, "no collapsible bottom chat pane exists any more");
    h.click(rail_x, rail_cy(6));
    assert_eq!(h.app.left_view, LeftView::Chats);
    h.step(vec![]);
    assert!(!h.app.settings.sessions_collapsed, "selecting Chats does not collapse the history into a bottom bar");
    let list_rect = h.app.chats_list_rect.expect("Chats list rect");
    assert!(list_rect.top() < 220.0 && list_rect.height() > 500.0, "the Chats list sits under the New chat action and fills the sidebar: {:?}", list_rect);
    h.click(rail_x, rail_cy(0));
    assert_eq!(h.app.left_view, LeftView::Skills);
    h.step(vec![]);

    // ---- rail: clicking the active view icon collapses the sidebar; clicking it again reopens ----
    assert_eq!(h.app.left_view, LeftView::Skills);
    h.click(rail_x, rail_cy(0));
    assert!(!h.app.sidebar_open, "clicking the active view icon on the rail collapses the sidebar");
    h.click(rail_x, rail_cy(0));
    assert!(h.app.sidebar_open, "clicking the same rail icon again reopens the sidebar");
    let toggle_x = titlebar_toggle_x();
    h.click(toggle_x, 17.5); // titlebar PanelLeft toggle still collapses it too
    assert!(!h.app.sidebar_open, "titlebar sidebar toggle collapses the sidebar");
    h.click(toggle_x, 17.5);
    assert!(h.app.sidebar_open);

    // ---- collapsible settings cards (persisted titles) ----
    h.app.toggle_section("Theme");
    assert!(h.app.settings.collapsed_sections.iter().any(|s| s == "Theme"));
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Appearance;
    h.step(vec![]);
    h.step(vec![]);
    h.app.toggle_section("Theme");
    assert!(!h.app.settings.collapsed_sections.iter().any(|s| s == "Theme"));
    h.app.settings_open = false;
    h.step(vec![]);

    // ---- narrow layout: the rail stays pinned at the far left, opens the sidebar overlay,
    //      and the trailing menus collapse into the `…` overflow ----
    h.screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 700.0));
    h.app.sidebar_open = false;
    h.step(vec![]);
    h.step(vec![]);
    let narrow_menus: Vec<Menu> = h.app.menu_title_rects.iter().map(|(m, _)| *m).collect();
    assert_eq!(narrow_menus, vec![Menu::File, Menu::Edit, Menu::Run, Menu::Overflow], "narrow windows collapse the trailing menus into `…`");
    h.click(rail_x, rail_cy(2));
    assert_eq!(h.app.left_view, LeftView::Files, "narrow layout: the rail still switches views");
    assert!(h.app.sidebar_open, "narrow layout: a rail icon opens the sidebar overlay next to the rail");
    // The overflow menu lists Help and opens it.
    let more_pt = h.menu_title(Menu::Overflow);
    h.click(more_pt.x, more_pt.y);
    assert_eq!(h.app.menu_open, Some(Menu::Overflow), "`…` opens the overflow menu");
    assert_eq!(h.app.menu_item_hits.len(), 1, "only the hidden Help menu is in the overflow");
    let item = h.app.menu_item_hits[0].1.center();
    h.click(item.x, item.y);
    assert_eq!(h.app.menu_open, Some(Menu::Help), "choosing Help in the overflow opens the Help menu");
    let host_pt = h.menu_item(MenuAction::HostStatus);
    h.click(host_pt.x, host_pt.y);
    assert_eq!(h.app.dialog, Some(Dialog::HostStatus), "the overflow-opened Help menu runs its commands");
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.app.dialog, None);
    h.screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
    h.step(vec![]);
    h.step(vec![]);
    let wide_menus: Vec<Menu> = h.app.menu_title_rects.iter().map(|(m, _)| *m).collect();
    assert_eq!(wide_menus, vec![Menu::File, Menu::Edit, Menu::Run, Menu::Help], "the full menu bar returns at 1280 px");

    // ---- round 32: queued prompts, Esc cancel, reasoning/permission settings, splitters ----
    // Sending while a turn is running queues instead of failing.
    h.app.set_active_tab("agent");
    h.app.settings.provider = "deepseek".into();
    h.app.state.connection = crate::state::Connection::Connected;
    h.app.state.busy = true;
    assert!(h.app.send_prompt("queued while running".into(), &h.ctx), "a message sent while a turn runs is accepted into the queue");
    assert_eq!(h.app.queued_prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["queued while running"]);
    h.step(vec![]);
    h.step(vec![]); // draws the queued-messages strip between timeline and composer
                    // Esc while a turn is running asks the sidecar to cancel it (no sidecar here → toast).
    h.key(Key::Escape, Modifiers::NONE);
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "error" && t.text.contains("no rpc session")),
        "Esc while busy calls cancel_turn: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    h.app.queued_prompts.clear();
    h.app.state.busy = false;
    h.app.state.connection = crate::state::Connection::Disconnected;

    // A prompt rejected with "turn already running" (sidecar still finishing turn-end
    // hooks after forwarding turn/ended) returns to the head of the queue and schedules
    // a retry instead of being lost.
    h.app.state.busy = false;
    h.app.state.connection = crate::state::Connection::Connected;
    h.app.rpc = Some(crate::rpc::RpcHandle { pid: 0, stdin: None });
    h.app.pending.insert("c-race".into(), crate::app::Pending::Prompt { text: "retry me".into(), images: vec![] });
    h.app.awaiting_turn_start = true;
    h.app.handle_msg(
        crate::rpc::UiMsg::Record(
            serde_json::json!({"type": "response", "id": "c-race", "command": "prompt", "success": false, "error": "turn already running"}),
        ),
        &h.ctx,
    );
    assert_eq!(
        h.app.queued_prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
        vec!["retry me"],
        "a rejected prompt returns to the head of the queue"
    );
    assert!(h.app.drain_retry_at.is_some(), "a rejected prompt schedules a retry");
    assert!(!h.app.awaiting_turn_start, "the failed prompt releases the soft busy latch");
    h.app.queued_prompts.clear();
    h.app.drain_retry_at = None;
    h.app.rpc = None;
    h.app.pending.clear();
    h.app.state.busy = false;
    h.app.state.connection = crate::state::Connection::Disconnected;
    // Per-step timeout setting persists via its setter and clamps to 0..=3600.
    h.app.set_step_timeout(90);
    assert_eq!(h.app.settings.step_timeout_secs, 90);
    h.app.set_step_timeout(99999);
    assert_eq!(h.app.settings.step_timeout_secs, 3600);
    h.app.set_step_timeout(120);
    assert_eq!(h.app.settings.step_timeout_secs, 120);
    // Reasoning effort / permission mode persist via their setters.
    h.app.set_reasoning_effort("high");
    assert_eq!(h.app.settings.reasoning_effort, "high");
    h.app.set_reasoning_effort("xhigh");
    assert_eq!(h.app.settings.reasoning_effort, "xhigh");
    h.app.set_reasoning_effort("max");
    assert_eq!(h.app.settings.reasoning_effort, "max");
    h.app.set_reasoning_effort("bad level");
    assert_eq!(h.app.settings.reasoning_effort, "", "invalid reasoning effort falls back to the provider default");
    h.app.set_reasoning_effort("");
    h.app.set_policy_mode("read-only");
    assert_eq!(h.app.settings.policy_mode, "read-only");
    h.app.set_policy_mode("workspace-write");
    // PTC mode default is off and its setter persists (no sidecar connected here).
    assert!(!h.app.settings.ptc, "PTC mode defaults to off");
    h.app.set_ptc_mode(true);
    assert!(h.app.settings.ptc, "set_ptc_mode persists in UiSettings");
    h.app.set_ptc_mode(false);
    assert!(!h.app.settings.ptc);
    // Layout convention mode defaults to follow-config and its setter persists.
    assert!(h.app.settings.layout_mode.is_empty(), "layout mode defaults to follow config");
    h.app.set_layout_mode("fix");
    assert_eq!(h.app.settings.layout_mode, "fix", "set_layout_mode persists in UiSettings");
    h.app.set_layout_mode("off");
    assert_eq!(h.app.settings.layout_mode, "off");
    h.app.set_layout_mode("bogus");
    assert!(h.app.settings.layout_mode.is_empty(), "unknown layout mode falls back to follow config");
    h.app.set_layout_mode("enforce");
    h.app.set_layout_mode("");
    // The permissions popover draws above its chip without panicking.
    h.app.policy_popup = true;
    h.app.policy_anchor = Some(Rect::from_min_size(pos2(620.0, 700.0), vec2(96.0, 24.0)));
    h.step(vec![]);
    h.step(vec![]);
    h.app.policy_popup = false;
    h.step(vec![]);
    // Reasoning is rendered inside the assistant bubble behind a collapsible header.
    h.app.state.items.push(crate::state::Item::Assistant {
        seq: 999_999,
        text: String::new(),
        reasoning: "step-by-step private thought".into(),
        usage: None,
        stop_reason: None,
        elapsed_ms: 0,
    });
    h.step(vec![]);
    h.step(vec![]);
    h.app.state.items.pop();
    h.step(vec![]);

    // Drag the message/composer boundary to resize the input area — and verify that after
    // EVERY mouse-move frame the stored height already matches the pointer (the update is
    // applied before layout, so the boundary is drawn 1:1 under the cursor in the same
    // frame; the old drag_delta version lagged one frame behind).
    h.app.sidebar_open = true;
    h.app.settings.composer_h = None;
    h.step(vec![]);
    h.step(vec![]);
    // Default composer 134 px tall → boundary y = 800 − 134 = 666 (main column x 286..1280).
    let from = pos2(620.0, 666.0);
    h.step(vec![Event::PointerMoved(from)]);
    h.step(vec![]);
    h.step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    for y in [654.0_f32, 642.0, 626.0, 618.0] {
        h.step(vec![Event::PointerMoved(pos2(620.0, y))]);
        let got = h.app.settings.composer_h.expect("composer height follows every drag frame");
        let expected = 800.0 - y;
        assert!((got - expected).abs() < 0.75, "composer boundary must track the pointer in the same frame: pointer y={y}, height={got}, expected={expected}");
    }
    h.step(vec![Event::PointerButton { pos: pos2(620.0, 618.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    let ch = h.app.settings.composer_h.expect("dragging the boundary stores a custom composer height");
    assert!((ch - 182.0).abs() < 0.75, "released composer height matches the last pointer position: {ch}");
    h.app.settings.composer_h = None;
    h.step(vec![]);
    h.step(vec![]);

    // The old horizontal tool-view / chat-history resize seam is gone: dragging its old
    // position must not write the retired `sessions_h` setting.
    h.app.settings.sessions_h = None;
    h.step(vec![]);
    h.step(vec![]);
    let from = pos2(150.0, 622.0);
    h.step(vec![Event::PointerMoved(from)]);
    h.step(vec![]);
    h.step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    h.step(vec![Event::PointerMoved(pos2(150.0, 574.0))]);
    h.step(vec![Event::PointerButton { pos: pos2(150.0, 574.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    assert!(h.app.settings.sessions_h.is_none(), "there is no bottom chat-history seam to drag: {:?}", h.app.settings.sessions_h);
    // The sidebar/main boundary resizes the sidebar width by dragging, also per frame.
    h.app.side_w = 240.0;
    let from = pos2(286.0, 400.0);
    h.step(vec![Event::PointerMoved(from)]);
    h.step(vec![]);
    h.step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    for x in [294.0_f32, 304.0, 318.0] {
        h.step(vec![Event::PointerMoved(pos2(x, 400.0))]);
        let expected = x - crate::ui::sidebar::RAIL_W;
        assert!(
            (h.app.side_w - expected).abs() < 1.0,
            "sidebar edge must track the pointer in the same frame: pointer x={x}, side_w={}, expected={expected}",
            h.app.side_w
        );
    }
    h.step(vec![Event::PointerButton { pos: pos2(318.0, 400.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    assert!((h.app.side_w - 272.0).abs() < 1.0, "released sidebar width matches the last pointer position: {}", h.app.side_w);
    h.app.side_w = 240.0;
    h.app.save_settings();
    h.step(vec![]);

    // ---- round 33: image attachments in the composer + timeline ----
    h.app.set_active_tab("agent");
    h.app.state.connection = crate::state::Connection::Disconnected;
    h.app.state.busy = false;
    h.app.pending_images.clear();
    h.app.composer_text.clear();
    h.app.queued_prompts.clear();
    // Attach a 2×2 PNG (the same call the Ctrl+V clipboard handler uses).
    let png = crate::images::encode_png_rgba(&[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255], 2, 2).unwrap();
    assert!(h.app.attach_image_png(&png, 2, 2, &h.ctx), "PNG bytes attach to the composer");
    assert_eq!(h.app.pending_images.len(), 1);
    let img_path = h.app.pending_images[0].path.clone();
    assert!(std::path::Path::new(&img_path).is_file(), "attachment is saved on disk: {img_path}");
    assert!(img_path.replace('\\', "/").contains(".tea/attachments/"), "{img_path}");
    assert!(h.app.image_textures.contains_key(&img_path), "thumbnail texture decoded");
    h.step(vec![]);
    h.step(vec![]); // composer draws the pending thumbnail row with the input below it
                    // Sending with empty text but an image is allowed and carries the attachment.
    h.app.composer_text.clear();
    assert!(h.app.send_prompt(String::new(), &h.ctx), "image-only prompt is accepted");
    assert!(h.app.pending_images.is_empty(), "attachments move into the queued prompt");
    let sent = h.app.pending_prompt.as_ref().expect("stored for session start");
    assert_eq!(sent.text, "");
    assert_eq!(sent.images.len(), 1);
    assert_eq!(sent.images[0].path, img_path);
    let cmd = sent.command();
    assert_eq!(cmd["images"][0]["path"], img_path.as_str());
    assert_eq!(cmd["images"][0]["media_type"], "image/png");
    h.app.pending_prompt = None;
    h.app.start_error.clear();
    // A turn/started event with images produces a user item carrying the attachments
    // (rendered as thumbnails in the user bubble).
    h.app.handle_msg(
        crate::rpc::UiMsg::Record(serde_json::json!({
            "type": "event",
            "event": {"seq": 910_001, "ts": "2026-12-28T00:00:00Z", "type": "turn/started", "data": {"input": "describe", "images": [{"path": img_path, "media_type": "image/png"}]}}
        })),
        &h.ctx,
    );
    h.step(vec![]);
    h.step(vec![]);
    let user_item = h.app.state.items.iter().rev().find(|it| matches!(it, crate::state::Item::User { .. })).unwrap();
    assert!(matches!(user_item, crate::state::Item::User { text, images, .. } if text == "describe" && images.len() == 1 && images[0].path == img_path));
    // A prompt queued while a turn runs keeps its attachments too.
    h.app.state.connection = crate::state::Connection::Connected;
    h.app.state.busy = true;
    assert!(h.app.attach_image_file(std::path::Path::new(&img_path), &h.ctx));
    assert!(h.app.send_prompt("with image".into(), &h.ctx));
    assert_eq!(h.app.queued_prompts.len(), 1);
    assert_eq!(h.app.queued_prompts[0].images.len(), 1);
    assert_eq!(h.app.queued_prompts[0].command()["images"][0]["path"], img_path.as_str());
    h.app.queued_prompts.clear();
    h.app.state.busy = false;
    h.app.state.connection = crate::state::Connection::Disconnected;
    // Removing a pending image deletes the saved attachment file.
    assert!(h.app.attach_image_png(&png, 2, 2, &h.ctx));
    let rm_path = h.app.pending_images.last().unwrap().path.clone();
    h.app.remove_pending_image(h.app.pending_images.len() - 1);
    assert!(!std::path::Path::new(&rm_path).exists(), "removed pending attachment is deleted");
    assert!(h.app.pending_images.is_empty());

    // ---- round 33/36: scoped skill / plugin repositories (Sources dialog) ----
    // A local repository in Claude Code marketplace format (offers both skills and plugins).
    let repo = temp_dir("src-repo");
    std::fs::create_dir_all(repo.join(".claude-plugin")).unwrap();
    std::fs::write(
        repo.join(".claude-plugin/marketplace.json"),
        r#"{"name":"demo","plugins":[{"name":"demo-plug","description":"Demo Claude plugin","source":"./plugins/demo-plug"}]}"#,
    )
    .unwrap();
    let plug = repo.join("plugins/demo-plug");
    std::fs::create_dir_all(plug.join(".claude-plugin")).unwrap();
    std::fs::write(plug.join(".claude-plugin/plugin.json"), r#"{"name":"demo-plug","version":"1.0.0","description":"Demo Claude plugin"}"#).unwrap();
    std::fs::create_dir_all(plug.join("skills/demo-skill")).unwrap();
    std::fs::write(plug.join("skills/demo-skill/SKILL.md"), "---\nname: demo-skill\ndescription: from a connected Claude repo\n---\n# Demo\n").unwrap();
    std::fs::create_dir_all(repo.join("extra/repo-only")).unwrap();
    std::fs::write(repo.join("extra/repo-only/SKILL.md"), "---\nname: repo-only\ndescription: repo-only skill\n---\n").unwrap();

    // The Skills view toolbar carries its own "Skill repositories" entry scoped to skills:
    // clicking it opens the dialog listing only the skill presets.
    h.app.set_active_tab("agent");
    h.app.left_view = LeftView::Skills;
    h.app.skills.query.clear();
    h.app.dialog = None;
    h.step(vec![]);
    h.step(vec![]);
    let skill_entry = h.app.sources_entry_rects.get("skills").copied().expect("Skills toolbar records the repositories entry");
    h.click(skill_entry.center().x, skill_entry.center().y);
    assert_eq!(h.app.dialog, Some(Dialog::Sources), "the Skills toolbar entry opens the Sources dialog");
    assert_eq!(h.app.sources.scope_id(), "skills", "opening from Skills scopes the dialog to skill repositories");
    assert!(h.wait_for(200, |a| a.sources.loaded && !a.sources.loading), "skills source list loads");
    assert!(!h.app.sources.presets.is_empty(), "official skill presets are listed");
    assert!(h.app.sources.presets.iter().all(|p| p["scope"] == "skills"), "skills scope lists only skill presets: {:?}", h.app.sources.presets);
    assert!(h.app.sources.presets.iter().any(|p| p["id"] == "claude-skills"), "claude-skills preset is listed in the skills scope");
    assert!(h.app.sources.presets.iter().all(|p| p["id"] != "claude-plugins-official"), "the plugin preset is not listed in the skills scope");
    let preset_ecos: Vec<String> = h.app.sources.presets.iter().filter_map(|p| p.get("ecosystem").and_then(|e| e.as_str()).map(str::to_string)).collect();
    assert!(
        preset_ecos.iter().any(|e| e == "claude") && preset_ecos.iter().any(|e| e == "codex") && preset_ecos.iter().any(|e| e == "deepseek"),
        "{preset_ecos:?}"
    );
    assert_eq!(crate::ui::sources::scope_title_key(&h.app.sources.scope), "Skill repositories", "the dialog title names skill repositories");
    h.step(vec![]);
    h.step(vec![]); // draws the skills-scoped Sources dialog (presets + connected list) without panicking
    h.app.dialog = None;
    h.step(vec![]);

    // The Plugins view toolbar carries its own "Plugin repositories" entry scoped to plugins.
    h.app.left_view = LeftView::Plugins;
    h.step(vec![]);
    h.step(vec![]);
    let plugin_entry = h.app.sources_entry_rects.get("plugins").copied().expect("Plugins toolbar records the repositories entry");
    h.click(plugin_entry.center().x, plugin_entry.center().y);
    assert_eq!(h.app.dialog, Some(Dialog::Sources), "the Plugins toolbar entry opens the Sources dialog");
    assert_eq!(h.app.sources.scope_id(), "plugins", "opening from Plugins scopes the dialog to plugin repositories");
    assert!(h.wait_for(200, |a| a.sources.loaded && !a.sources.loading), "plugins source list loads");
    assert!(h.app.sources.list.is_empty(), "the plugins scope starts with no connected repositories");
    let plugin_preset_ids: Vec<&str> = h.app.sources.presets.iter().filter_map(|p| p.get("id").and_then(|v| v.as_str())).collect();
    assert_eq!(
        plugin_preset_ids,
        vec!["claude-plugins-official", "codex-plugins"],
        "plugins scope lists the official Claude and Codex plugin presets: {:?}",
        h.app.sources.presets
    );
    assert!(h.app.sources.presets.iter().all(|p| p["scope"] == "plugins"), "plugin presets stay in the plugins scope");
    assert_eq!(crate::ui::sources::scope_title_key(&h.app.sources.scope), "Plugin repositories", "the dialog title names plugin repositories");
    h.step(vec![]);
    h.step(vec![]); // draws the plugins-scoped Sources dialog without panicking
    h.app.dialog = None;
    h.step(vec![]);

    // Connect the local repo in the skills scope (same action as the dialog button).
    h.app.left_view = LeftView::Skills;
    h.app.open_sources("skills", &h.ctx);
    assert_eq!(h.app.dialog, Some(Dialog::Sources));
    assert_eq!(h.app.sources.scope_id(), "skills");
    assert!(h.wait_for(200, |a| a.sources.loaded && !a.sources.loading), "skills source list reloads");
    h.app.add_source(repo.to_string_lossy().as_ref(), &h.ctx);
    assert!(h.wait_for(300, |a| a.sources.list.len() == 1 && !a.sources.loading), "local repository connects in the skills scope: {:?}", h.app.sources.error);
    assert_eq!(h.app.sources.list[0]["kind"], "claude-marketplace");
    assert_eq!(h.app.sources.list[0]["ecosystem"], "claude");
    assert_eq!(h.app.sources.list[0]["scope"], "skills");
    assert_eq!(h.app.sources.list[0]["plugins"], 0, "a skills-scoped record only reports skills");
    assert!(h.app.sources.list[0]["skills"].as_u64().unwrap_or(0) >= 1, "a skills-scoped record reports its skills: {:?}", h.app.sources.list[0]);
    h.step(vec![]);
    // The skills catalog now lists the repo skill; installing copies the whole skill dir.
    h.app.search_skills(&h.ctx);
    assert!(h.wait_for(200, |a| a.skills.results.iter().any(|r| r["name"] == "repo-only")), "repo skill appears in the Skills catalog");
    let repo_entry = h.app.skills.results.iter().find(|r| r["name"] == "repo-only").unwrap().clone();
    assert_eq!(repo_entry["source"], "repo");
    assert_eq!(repo_entry["ecosystem"], "claude");
    assert_eq!(repo_entry["managed"], true);
    h.app.dialog = None;
    h.step(vec![]);
    h.step(vec![]); // renders the repo badge card in the Skills panel (with the toolbar repositories entry)
    h.app.skill_action(Some("repo-only"), None, None, false, &h.ctx);
    assert!(h.wait_for(300, |a| a.skills.error.is_none() && root.join("skills/repo-only/SKILL.md").is_file()), "repo skill installs into the Tea store");
    // Scope isolation: the skills-scoped repo does NOT feed the Plugins catalog.
    h.app.left_view = LeftView::Plugins;
    h.app.plugins.query.clear();
    h.app.search_plugins(&h.ctx);
    assert!(h.wait_for(200, |a| !a.plugins.loading), "plugins catalog search finishes");
    h.step(vec![]);
    h.step(vec![]);
    assert!(
        !h.app.plugins.results.iter().any(|r| r["name"] == "demo-plug" && r["source"] == "repo"),
        "a skills-scoped repository does not contribute to the Plugins catalog: {:?}",
        h.app.plugins.results
    );

    // Connect the same local repo again in the plugins scope (independent record).
    h.app.open_sources("plugins", &h.ctx);
    assert_eq!(h.app.dialog, Some(Dialog::Sources));
    assert_eq!(h.app.sources.scope_id(), "plugins");
    assert!(h.wait_for(200, |a| a.sources.loaded && !a.sources.loading), "plugins source list reloads");
    assert!(h.app.sources.list.is_empty(), "the skills-scoped record is not listed in the plugins scope");
    assert!(h.app.sources.presets.iter().any(|p| p["id"] == "claude-plugins-official" && p["connected"] == false));
    h.app.add_source(repo.to_string_lossy().as_ref(), &h.ctx);
    assert!(
        h.wait_for(300, |a| a.sources.list.len() == 1 && !a.sources.loading),
        "the same local repo connects separately in the plugins scope: {:?}",
        h.app.sources.error
    );
    assert_eq!(h.app.sources.list[0]["kind"], "claude-marketplace");
    assert_eq!(h.app.sources.list[0]["scope"], "plugins");
    assert_eq!(h.app.sources.list[0]["skills"], 0, "a plugins-scoped record only reports plugins");
    assert!(h.app.sources.list[0]["plugins"].as_u64().unwrap_or(0) >= 1, "a plugins-scoped record reports its plugins: {:?}", h.app.sources.list[0]);
    let plugin_src_id = h.app.sources.list[0]["id"].as_str().unwrap().to_string();
    h.step(vec![]);
    // Plugins catalog lists the Claude plugin from the repo and installs it (converted, disabled).
    h.app.left_view = LeftView::Plugins;
    h.app.search_plugins(&h.ctx);
    assert!(
        h.wait_for(200, |a| a.plugins.results.iter().any(|r| r["name"] == "demo-plug" && r["source"] == "repo")),
        "repo plugin appears in the Plugins catalog: {:?}",
        h.app.plugins.results
    );
    h.step(vec![]);
    h.step(vec![]); // renders the plugin eco badge and the toolbar repositories entry
    h.app.plugin_action("install", "demo-plug", &h.ctx);
    assert!(
        h.wait_for(300, |a| !a.plugins.loading && root.join("plugins/demo-plug/plugin.json").is_file()),
        "repo plugin converts + installs: {:?}",
        h.app.plugins.error
    );
    assert!(root.join("plugins/demo-plug/skills/demo-skill/SKILL.md").is_file());
    h.app.plugin_action("enable", "demo-plug", &h.ctx);
    assert!(
        h.wait_for(200, |_a| root.join("plugins/state.json").is_file()
            && std::fs::read_to_string(root.join("plugins/state.json")).map(|s| s.contains("\"demo-plug\": true")).unwrap_or(false)),
        "plugin enables"
    );
    assert!(
        h.wait_for(200, |a| a.plugins.results.iter().any(|r| r["name"] == "demo-plug" && r["installed"] == true && r["enabled"] == true)),
        "catalog reflects the installed + enabled plugin"
    );
    // Disconnecting in the plugins scope removes only that scope's record (local folder stays).
    h.app.remove_source(&plugin_src_id, &h.ctx);
    assert!(h.wait_for(300, |a| !a.sources.loading && a.sources.list.is_empty()), "plugins-scope source disconnects: {:?}", h.app.sources.error);
    assert!(repo.join(".claude-plugin/marketplace.json").is_file(), "local repo folder is untouched");
    // The skills-scope record of the same repo survives; refresh + remove work in that scope.
    h.app.open_sources("skills", &h.ctx);
    assert!(h.wait_for(200, |a| a.sources.loaded && !a.sources.loading), "skills source list reloads after the plugins-scope removal");
    assert_eq!(h.app.sources.list.len(), 1, "the skills-scope record survives removing the plugins-scope one");
    let skill_src_id = h.app.sources.list[0]["id"].as_str().unwrap().to_string();
    assert_ne!(skill_src_id, plugin_src_id, "each scope keeps its own record");
    h.app.refresh_source(&skill_src_id, &h.ctx);
    assert!(h.wait_for(300, |a| !a.sources.loading && a.sources.list.len() == 1), "skills-scope source refreshes: {:?}", h.app.sources.error);
    assert!(h.app.sources.list[0]["skills"].as_u64().unwrap_or(0) >= 1, "refresh keeps the scope counts");
    h.app.remove_source(&skill_src_id, &h.ctx);
    assert!(h.wait_for(300, |a| !a.sources.loading && a.sources.list.is_empty()), "skills-scope source disconnects: {:?}", h.app.sources.error);
    assert!(repo.join(".claude-plugin/marketplace.json").is_file(), "local repo folder is untouched");
    h.app.dialog = None;
    let _ = std::fs::remove_dir_all(&repo);
    // Let the background catalog reloads triggered by the last disconnect settle before the
    // scroll tests seed their own results.
    assert!(h.wait_for(200, |a| !a.skills.loading && !a.plugins.loading), "background catalog reloads settle");

    // ---- round 34: pinned Skills/Plugins search box while the list scrolls ----
    assert_eq!(
        crate::ui::sources::parse_targets("  one/repo \r\n\n two/repo  \none/repo\n D:/a folder  "),
        vec!["one/repo".to_string(), "two/repo".to_string(), "D:/a folder".to_string()],
        "multi-line input splits one target per line, trims, drops empties and duplicates"
    );
    h.app.set_active_tab("agent");
    h.app.left_view = LeftView::Skills;
    h.app.dialog = None;
    // A search text, so that the result of a reload that still runs is not taken over.
    h.app.skills.query = "skill".into();
    h.app.skills.loading = false;
    h.app.skills.error = None;
    h.app.skills.results = (0..30)
        .map(|i| serde_json::json!({"name": format!("skill-{i:02}"), "description": "demo skill entry used for scrolling", "installed": false, "source": "builtin", "managed": true}))
        .collect();
    h.step(vec![]);
    h.step(vec![]);
    let srect = h.app.skills_search_rect.expect("skills search rect recorded");
    let lrect = h.app.skills_list_rect.expect("skills list rect recorded");
    assert!(lrect.height() > 40.0, "skills list scroll area has height: {lrect:?}");
    assert_eq!(h.app.skills_scroll_offset, 0.0, "list starts at the top");
    // Wheel-scroll down over the list.
    let lc = lrect.center();
    h.step(vec![Event::PointerMoved(lc)]);
    h.step(vec![]);
    for _ in 0..4 {
        h.step(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -120.0), modifiers: Modifiers::NONE }]);
    }
    h.step(vec![]);
    assert!(h.app.skills_scroll_offset > 5.0, "wheel over the results scrolls the list: {}", h.app.skills_scroll_offset);
    let srect2 = h.app.skills_search_rect.expect("skills search rect after scroll");
    assert!(
        (srect2.top() - srect.top()).abs() < 0.5 && (srect2.left() - srect.left()).abs() < 0.5,
        "the search box stays pinned at the top while the list scrolls: {srect:?} -> {srect2:?}"
    );
    // The pinned search box is still clickable after scrolling: click it and type.
    h.app.skills.query.clear();
    h.click(srect2.center().x, srect2.center().y);
    h.text("pinned-query");
    assert_eq!(h.app.skills.query, "pinned-query", "typing after scrolling reaches the pinned search box");
    // Reset the Skills state for the remaining checks.
    h.app.skills.query.clear();
    h.app.skills.results.clear();
    h.step(vec![]);

    // Plugins view pins its toolbar too.
    h.app.left_view = LeftView::Plugins;
    h.app.plugins.query = "plugin".into();
    h.app.plugins.loading = false;
    h.app.plugins.error = None;
    h.app.plugins.results = (0..30)
        .map(|i| serde_json::json!({"name": format!("plugin-{i:02}"), "description": "demo plugin entry used for scrolling", "installed": false, "source": "builtin", "enabled": true}))
        .collect();
    h.step(vec![]);
    h.step(vec![]);
    let prect = h.app.plugins_search_rect.expect("plugins search rect recorded");
    let plrect = h.app.plugins_list_rect.expect("plugins list rect recorded");
    let pc = plrect.center();
    h.step(vec![Event::PointerMoved(pc)]);
    h.step(vec![]);
    for _ in 0..4 {
        h.step(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -120.0), modifiers: Modifiers::NONE }]);
    }
    h.step(vec![]);
    assert!(h.app.plugins_scroll_offset > 5.0, "wheel over the plugins list scrolls it: {}", h.app.plugins_scroll_offset);
    let prect2 = h.app.plugins_search_rect.expect("plugins search rect after scroll");
    assert!((prect2.top() - prect.top()).abs() < 0.5, "the plugins search box stays pinned: {prect:?} -> {prect2:?}");
    h.app.plugins.results.clear();
    h.app.plugins.query.clear();
    h.step(vec![]);

    // ---- round 34: batch connect from the Sources dialog (preset multi-select + clicks) ----
    let batch_a = temp_dir("batch-a");
    std::fs::create_dir_all(batch_a.join("skills/alpha-skill")).unwrap();
    std::fs::write(batch_a.join("skills/alpha-skill/SKILL.md"), "---\nname: alpha-skill\ndescription: batch a\n---\n").unwrap();
    let batch_b = temp_dir("batch-b");
    std::fs::create_dir_all(batch_b.join("skills/beta-skill")).unwrap();
    std::fs::write(batch_b.join("skills/beta-skill/SKILL.md"), "---\nname: beta-skill\ndescription: batch b\n---\n").unwrap();
    let pa = batch_a.to_string_lossy().to_string();
    let pb = batch_b.to_string_lossy().to_string();
    // Presets pointing at local folders so the batch runs without network. The batch connects
    // into the dialog's current scope (skills).
    h.app.sources.scope = "skills".into();
    h.app.sources.loaded = true;
    h.app.sources.presets = vec![
        serde_json::json!({"id": "batch-a", "name": "Batch A", "url": pa, "ecosystem": "claude", "description": "local A", "scope": "skills", "connected": false}),
        serde_json::json!({"id": "batch-b", "name": "Batch B", "url": pb, "ecosystem": "codex", "description": "local B", "scope": "skills", "connected": false}),
    ];
    h.app.sources.list.clear();
    h.app.sources.error = None;
    h.app.sources.loading = false;
    h.app.sources.selected.clear();
    h.app.sources.in_flight.clear();
    h.app.dialog = Some(Dialog::Sources);
    h.step(vec![]);
    h.step(vec![]);
    let select_all = h.app.sources.action_rects.get("select-all").copied().expect("Select all button recorded");
    h.click(select_all.center().x, select_all.center().y);
    h.step(vec![]);
    assert_eq!(h.app.sources.selected.len(), 2, "Select all selects every unconnected preset: {:?}", h.app.sources.selected);
    let connect_selected = h.app.sources.action_rects.get("connect-selected").copied().expect("Connect selected button recorded");
    h.click(connect_selected.center().x, connect_selected.center().y);
    h.step(vec![]);
    assert!(
        h.wait_for(300, |a| !a.sources.loading && a.sources.list.len() == 2),
        "batch connect registers both local repos: {:?} err={:?}",
        h.app.sources.list,
        h.app.sources.error
    );
    let names: Vec<String> = h.app.sources.list.iter().filter_map(|s| s.get("id").and_then(|v| v.as_str()).map(str::to_string)).collect();
    assert!(
        names.iter().any(|n| n.starts_with("tea_native_ui_batch-a")) && names.iter().any(|n| n.starts_with("tea_native_ui_batch-b")),
        "both batch repositories registered: {names:?}"
    );
    assert!(h.app.sources.selected.is_empty(), "selection cleared after starting the batch");
    // Progress events update in-flight state and surface per-item errors.
    h.app.sources.in_flight.clear();
    h.app.sources.error = None;
    h.app.handle_msg(
        crate::rpc::UiMsg::Cli(crate::rpc::CliResult::SourcesProgress {
            index: 0,
            target: "https://example.test/x".into(),
            started: true,
            ok: None,
            error: None,
        }),
        &h.ctx,
    );
    assert!(h.app.sources.in_flight.contains(&"https://example.test/x".to_string()), "started progress tracked as in flight");
    h.app.handle_msg(
        crate::rpc::UiMsg::Cli(crate::rpc::CliResult::SourcesProgress {
            index: 0,
            target: "https://example.test/x".into(),
            started: false,
            ok: Some(false),
            error: Some("boom".into()),
        }),
        &h.ctx,
    );
    assert!(h.app.sources.in_flight.is_empty(), "finished progress clears in-flight state");
    assert!(h.app.sources.error.as_deref().unwrap_or("").contains("boom"), "per-item failure surfaces in the dialog error line");
    h.app.dialog = None;
    assert!(h.wait_for(200, |a| !a.skills.loading && !a.plugins.loading), "batch catalog reloads settle before cleanup");
    let _ = std::fs::remove_dir_all(&batch_a);
    let _ = std::fs::remove_dir_all(&batch_b);

    // ---- close the workspace-tied background work quietly ----
    h.app.stop_session();
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn edge_resize_bands_skip_top_for_titlebar_drag() {
    use crate::ui::edge_resize_dir;
    use eframe::egui::ResizeDirection as D;
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0));
    // The top 5 px band belongs to the title bar's drag region, never a north resize.
    assert_eq!(edge_resize_dir(pos2(500.0, 0.0), screen), None);
    assert_eq!(edge_resize_dir(pos2(500.0, 1.0), screen), None);
    assert_eq!(edge_resize_dir(pos2(500.0, 4.9), screen), None);
    // Left / right / bottom bands.
    assert_eq!(edge_resize_dir(pos2(2.0, 350.0), screen), Some(D::West));
    assert_eq!(edge_resize_dir(pos2(998.0, 350.0), screen), Some(D::East));
    assert_eq!(edge_resize_dir(pos2(500.0, 698.0), screen), Some(D::South));
    // Corners: top-left within 5 px of the left edge is West (no north component);
    // top-right is East.
    assert_eq!(edge_resize_dir(pos2(2.0, 2.0), screen), Some(D::West));
    assert_eq!(edge_resize_dir(pos2(998.0, 2.0), screen), Some(D::East));
    assert_eq!(edge_resize_dir(pos2(2.0, 698.0), screen), Some(D::SouthWest));
    assert_eq!(edge_resize_dir(pos2(998.0, 698.0), screen), Some(D::SouthEast));
    // Outside every band (and outside the window) => no resize.
    assert_eq!(edge_resize_dir(pos2(500.0, 350.0), screen), None);
    assert_eq!(edge_resize_dir(pos2(20.0, 20.0), screen), None);
    assert_eq!(edge_resize_dir(pos2(-1.0, 350.0), screen), None);
    assert_eq!(edge_resize_dir(pos2(1001.0, 350.0), screen), None);
    assert_eq!(edge_resize_dir(pos2(500.0, -1.0), screen), None);
    assert_eq!(edge_resize_dir(pos2(500.0, 701.0), screen), None);
    // A non-zero-origin screen rect behaves the same.
    let moved = Rect::from_min_size(pos2(100.0, 50.0), vec2(800.0, 600.0));
    assert_eq!(edge_resize_dir(pos2(500.0, 51.0), moved), None);
    assert_eq!(edge_resize_dir(pos2(101.0, 51.0), moved), Some(D::West));
    assert_eq!(edge_resize_dir(pos2(899.0, 649.0), moved), Some(D::SouthEast));
}

#[test]
fn main_window_top_edge_drag_emits_start_drag_and_not_north_resize() {
    use egui::{ResizeDirection as D, ViewportCommand as C};
    let mut h = Headless::new(1280.0, 800.0);
    let has = |h: &Headless, pred: &dyn Fn(&C) -> bool| h.commands.iter().any(pred);
    let north_resize = |c: &C| matches!(c, C::BeginResize(D::North | D::NorthEast | D::NorthWest));

    // Drag starting at y=2 (the very top of the title bar). Before the fix this band belonged
    // to the north-resize handle and the title-bar StartDrag never fired there.
    let from = pos2(640.0, 2.0);
    let to = pos2(720.0, 46.0);
    h.step(vec![Event::PointerMoved(from)]);
    h.step(vec![]);
    h.step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
    let mut saw_start = has(&h, &|c| matches!(c, C::StartDrag));
    let mut saw_north = has(&h, &north_resize);
    for i in 1..=5 {
        let t = i as f32 / 5.0;
        let p = pos2(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
        h.step(vec![Event::PointerMoved(p)]);
        saw_start |= has(&h, &|c| matches!(c, C::StartDrag));
        saw_north |= has(&h, &north_resize);
    }
    h.step(vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    assert!(saw_start, "dragging the very top of the title bar must emit ViewportCommand::StartDrag");
    assert!(!saw_north, "the top band must never emit a north resize command");

    // Hand-drawn edge resize bands are the Windows/Linux path; macOS keeps native traffic
    // lights and window-manager resizing, so only assert the bands where they are enabled.
    if !cfg!(target_os = "macos") {
        // Side edges still resize: pressing within 5px of the left edge emits BeginResize(West).
        let edge = pos2(2.0, 420.0);
        h.step(vec![Event::PointerMoved(edge)]);
        h.step(vec![]);
        h.step(vec![Event::PointerButton { pos: edge, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        let resized_west = has(&h, &|c| matches!(c, C::BeginResize(D::West)));
        h.step(vec![Event::PointerButton { pos: edge, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.step(vec![]);
        assert!(resized_west, "the left edge resize band still emits BeginResize(West)");

        // Top-left corner is a west resize, not a north-west resize.
        let corner = pos2(2.0, 2.0);
        h.step(vec![Event::PointerMoved(corner)]);
        h.step(vec![]);
        h.step(vec![Event::PointerButton { pos: corner, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        let corner_west = has(&h, &|c| matches!(c, C::BeginResize(D::West)));
        let corner_north = has(&h, &north_resize);
        h.step(vec![Event::PointerButton { pos: corner, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.step(vec![]);
        assert!(corner_west, "top-left corner resizes from the west edge");
        assert!(!corner_north, "top-left corner must not emit a north resize");
    }
}

/// Round 54 (T9e): the independent Agent Trace window lists a Tea session from a temp
/// config/workspace, loads its records on selection, filters by keyword and role, and
/// renders the full read-only detail (system prompt, user input, reasoning, tool args).
#[test]
fn agent_trace_window_lists_loads_searches_filters_and_shows_details() {
    use serde_json::json;
    use tea_trace::{CallRole, ModelRequest, ModelResponse, ToolCallView, ToolResultView, TraceRecord, TraceSource, TraceUsage};

    let cfg = temp_dir("trace_view_cfg");
    let ws = temp_dir("trace_view_ws");
    let claude_home = temp_dir("trace_view_claude");
    let codex_home = temp_dir("trace_view_codex");
    let sessions_root = tea_workspace::sessions::sessions_root_in(&cfg, &ws);
    let session_dir = sessions_root.join("ses_trace_demo");
    std::fs::create_dir_all(&session_dir).unwrap();
    let main_record = TraceRecord {
        ts_ms: 1_700_000_000_000,
        session_id: "ses_trace_demo".into(),
        source: TraceSource::Tea,
        role: CallRole::Main,
        user_input: Some("Please inspect the quantum flux capacitor".into()),
        request: Some(ModelRequest {
            model: "trace-test-model".into(),
            system: "SYSTEM_PROMPT_BEACON you are a careful assistant".into(),
            messages: vec![json!({"role": "user", "content": "message payload beacon"})],
            tools: vec![json!({"name": "read_file", "description": "Read a workspace file"})],
            params: json!({"temperature": 0.2, "max_tokens": 512}),
        }),
        response: Some(ModelResponse {
            text: "ANSWER_TEXT_BEACON all done".into(),
            reasoning: Some("REASONING_BEACON step by step".into()),
            reasoning_signature: Some("SIGNATURE_BEACON".into()),
            tool_calls: vec![ToolCallView {
                id: "call_1".into(),
                name: "read_file".into(),
                arguments: json!({"path": "src/lib.rs", "marker": "TOOL_ARG_BEACON"}),
            }],
            finish_reason: Some("tool_use".into()),
            usage: Some(TraceUsage { input_tokens: 10, output_tokens: 20, cache_read_tokens: 3, cache_write_tokens: 4 }),
        }),
        tool_results: vec![ToolResultView { call_id: "call_1".into(), name: Some("read_file".into()), output: "TOOL_RESULT_BEACON".into(), is_error: false }],
        note: Some("NOTE_BEACON diagnostic".into()),
        ..TraceRecord::default()
    };
    let planner_record = TraceRecord {
        ts_ms: 1_700_000_001_000,
        session_id: "ses_trace_demo".into(),
        source: TraceSource::Tea,
        role: CallRole::Planner,
        user_input: Some("PLAN_ZEBRA_KEYWORD migrate the schema".into()),
        response: Some(ModelResponse { text: "PLAN_RESPONSE_BEACON".into(), ..ModelResponse::default() }),
        ..TraceRecord::default()
    };
    tea_trace::append_record(&session_dir, &main_record).unwrap();
    tea_trace::append_record(&session_dir, &planner_record).unwrap();

    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.root_path = Some(ws.clone());
    h.app.trace_homes_override = Some((claude_home.clone(), codex_home.clone()));
    h.app.open_trace_window();
    assert!(h.app.trace_window_open);
    assert_eq!(h.app.trace_sessions.len(), 1, "only the Tea session is listed: {:?}", h.app.trace_sessions);
    let summary = &h.app.trace_sessions[0];
    assert_eq!(summary.id, "ses_trace_demo");
    assert_eq!(summary.source, TraceSource::Tea);
    assert_eq!(summary.record_count, 2);
    assert!(h.app.trace_records.is_empty(), "records load on demand when a session is selected");

    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.window_rects.contains_key("trace"), "embedded trace window laid out");
    let row = h.app.trace_session_rects.iter().find(|(id, _)| id == "ses_trace_demo").map(|(_, r)| *r).expect("session row rect");
    h.click(row.center().x, row.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.trace_selected_session.as_deref(), Some("ses_trace_demo"));
    assert_eq!(h.app.trace_records.len(), 2, "selecting the session loads its records");
    assert_eq!(h.app.trace_selected_record, Some(0), "first record auto-selected");

    // Full detail text is rendered read-only/selectable: request (system prompt, ...),
    // user input, thinking + signature, response, tool call name/args, tool result.
    assert!(find_text_rect(&h.shapes, "read_file").is_some(), "tool call name/description rendered");
    for needle in
        ["SYSTEM_PROMPT_BEACON", "Please inspect the quantum flux capacitor", "REASONING_BEACON", "SIGNATURE_BEACON", "ANSWER_TEXT_BEACON", "TOOL_ARG_BEACON"]
    {
        assert!(find_text_rect(&h.shapes, needle).is_some(), "detail view shows {needle:?}");
    }
    assert_eq!(h.app.trace_records[0].tool_results[0].output, "TOOL_RESULT_BEACON", "tool results are loaded with the record");

    // Keyword search filters records and shows hit snippets.
    h.app.trace_query = "PLAN_ZEBRA_KEYWORD".into();
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.filtered_trace_records(), vec![1]);
    assert_eq!(h.app.trace_selected_record, Some(1), "selection follows the filtered record");
    assert_eq!(h.app.trace_record_rects.len(), 1, "only the matching record is listed");
    assert!(find_text_rect(&h.shapes, "PLAN_ZEBRA_KEYWORD").is_some(), "search hit snippet is visible");
    // Request/tool fields are searched too.
    h.app.trace_query = "TOOL_ARG_BEACON".into();
    h.step(vec![]);
    assert_eq!(h.app.filtered_trace_records(), vec![0]);
    assert_eq!(h.app.trace_selected_record, Some(0));
    // No matches yields an empty list and no selection.
    h.app.trace_query = "no-such-trace-token-xyz".into();
    h.step(vec![]);
    assert!(h.app.filtered_trace_records().is_empty());
    assert_eq!(h.app.trace_selected_record, None);
    assert!(h.app.trace_record_rects.is_empty());
    h.app.trace_query.clear();
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.filtered_trace_records(), vec![0, 1]);

    // Role filter chips come from the records' role_key().
    let role_rect = |h: &Headless, key: &str| {
        h.app
            .trace_role_rects
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("role chip {key:?} missing: {:?}", h.app.trace_role_rects.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>()))
    };
    let planner_chip = role_rect(&h, "planner");
    h.click(planner_chip.center().x, planner_chip.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.trace_role_filter, "planner");
    assert_eq!(h.app.filtered_trace_records(), vec![1]);
    assert_eq!(h.app.trace_selected_record, Some(1));
    assert_eq!(h.app.trace_record_rects.len(), 1);
    let all_chip = role_rect(&h, "");
    h.click(all_chip.center().x, all_chip.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.trace_role_filter.is_empty(), "All roles chip clears the role filter");
    assert_eq!(h.app.filtered_trace_records(), vec![0, 1]);

    // Clicking a record row selects it and shows its detail.
    let record0 = h.app.trace_record_rects.iter().find(|(idx, _)| *idx == 0).map(|(_, r)| *r).expect("record #1 row");
    h.click(record0.center().x, record0.center().y);
    h.step(vec![]);
    assert_eq!(h.app.trace_selected_record, Some(0));
    assert!(find_text_rect(&h.shapes, "SYSTEM_PROMPT_BEACON").is_some());

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&claude_home);
    let _ = std::fs::remove_dir_all(&codex_home);
}

/// Round 54 (T9e): `TEA_UI_STATE` parsing (`trace=1`, `settings=agent_trace`) opens the
/// trace window / page via the testable apply function while existing states keep working.
#[test]
fn agent_trace_ui_state_opens_trace_window_and_settings_page() {
    let cfg = temp_dir("trace_state_cfg");
    let claude_home = temp_dir("trace_state_claude");
    let codex_home = temp_dir("trace_state_codex");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.trace_homes_override = Some((claude_home.clone(), codex_home.clone()));
    assert!(!h.app.trace_window_open);
    h.app.apply_shot_state_str(&h.ctx, "trace=1");
    assert!(h.app.trace_window_open, "TEA_UI_STATE trace=1 opens the trace window at startup");
    h.step(vec![]);
    assert!(h.app.window_rects.contains_key("trace"));
    h.app.trace_window_open = false;
    h.app.apply_shot_state_str(&h.ctx, "trace=0");
    assert!(!h.app.trace_window_open, "trace=0 leaves the trace window closed");
    h.app.apply_shot_state_str(&h.ctx, "settings=agent_trace,debugwin=1");
    assert!(h.app.settings_open);
    assert_eq!(h.app.settings_page, SettingsPage::AgentTrace);
    assert!(h.app.debug_window_open, "existing TEA_UI_STATE states keep working");
    h.app.apply_shot_state_str(&h.ctx, "settings=appearance");
    assert_eq!(h.app.settings_page, SettingsPage::Appearance);

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&claude_home);
    let _ = std::fs::remove_dir_all(&codex_home);
}

/// Round 54 (T9e): the Agent Trace viewer is its own immediate viewport (not the DAP debug
/// viewport), honors OS close requests and can be reopened across cycles.
#[test]
fn agent_trace_window_native_viewport_close_and_reopen() {
    use eframe::egui::{ViewportEvent, ViewportId, ViewportInfo};
    use std::sync::{Arc, Mutex};

    struct Shared {
        builder: Option<egui::ViewportBuilder>,
        close: bool,
        time: f64,
        renders: usize,
    }

    let cfg = temp_dir("trace_native_cfg");
    let claude_home = temp_dir("trace_native_claude");
    let codex_home = temp_dir("trace_native_codex");
    let ctx = egui::Context::default();
    ctx.set_pixels_per_point(1.0);
    ctx.set_embed_viewports(false);
    let mut app = NativeApp::with_ctx_test(&ctx, cfg.clone());
    app.trace_homes_override = Some((claude_home.clone(), codex_home.clone()));

    let shared = Arc::new(Mutex::new(Shared { builder: None, close: false, time: 0.0, renders: 0 }));
    let s = shared.clone();
    egui::Context::set_immediate_viewport_renderer(move |egui_ctx, vp| {
        let mut sh = s.lock().unwrap();
        sh.builder = Some(vp.builder.clone());
        sh.renders += 1;
        let close = std::mem::replace(&mut sh.close, false);
        sh.time += 1.0 / 60.0;
        let mut info = ViewportInfo { parent: Some(ViewportId::ROOT), focused: Some(true), ..Default::default() };
        if close {
            info.events.push(ViewportEvent::Close);
        }
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(vp.ids.this, info);
        viewports.insert(
            ViewportId::ROOT,
            ViewportInfo {
                outer_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
                monitor_size: Some(vec2(1920.0, 1080.0)),
                focused: Some(true),
                ..Default::default()
            },
        );
        let input = RawInput {
            viewport_id: vp.ids.this,
            viewports,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1040.0, 700.0))),
            time: Some(sh.time),
            events: Vec::new(),
            ..Default::default()
        };
        drop(sh);
        let mut cb = vp.viewport_ui_cb;
        let _ = egui_ctx.run(input, |ctx| cb(ctx));
    });

    let mut time = 0.0_f64;
    let mut step = |app: &mut NativeApp| {
        time += 1.0 / 60.0;
        let trace_vp = crate::ui::trace::viewport_id();
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(
            ViewportId::ROOT,
            ViewportInfo {
                outer_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
                monitor_size: Some(vec2(1920.0, 1080.0)),
                focused: Some(true),
                ..Default::default()
            },
        );
        viewports.insert(trace_vp, ViewportInfo { parent: Some(ViewportId::ROOT), ..Default::default() });
        let input = RawInput {
            viewport_id: ViewportId::ROOT,
            viewports,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
            time: Some(time),
            events: Vec::new(),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| crate::ui::draw(app, ctx));
    };

    step(&mut app);
    assert_eq!(shared.lock().unwrap().renders, 0, "closed trace window creates no viewport");
    app.open_trace_window();
    step(&mut app);
    assert_eq!(shared.lock().unwrap().renders, 1, "opening the trace window renders its own viewport");
    let trace_vp = crate::ui::trace::viewport_id();
    assert_ne!(trace_vp, egui::ViewportId::ROOT);
    assert_ne!(trace_vp, crate::ui::settings::viewport_id());
    let builder = shared.lock().unwrap().builder.clone().expect("trace viewport builder recorded");
    assert!(builder.title.as_deref().is_some_and(|title| title.starts_with("Tea — ")), "trace window title: {:?}", builder.title);
    assert_eq!(builder.inner_size, Some(vec2(1040.0, 700.0)));
    assert_eq!(builder.min_inner_size, Some(vec2(720.0, 480.0)));
    assert!(app.trace_window_open);

    // OS close request flips trace_window_open; the viewport stops being created.
    shared.lock().unwrap().close = true;
    step(&mut app);
    assert!(!app.trace_window_open, "OS close request closes the trace window");
    let renders_after_close = shared.lock().unwrap().renders;
    step(&mut app);
    assert_eq!(shared.lock().unwrap().renders, renders_after_close, "closed trace window is not rendered again");

    // Reopen cycle works.
    app.open_trace_window();
    assert!(app.trace_window_open);
    step(&mut app);
    assert_eq!(shared.lock().unwrap().renders, renders_after_close + 1, "trace window reopens in a new viewport pass");

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&claude_home);
    let _ = std::fs::remove_dir_all(&codex_home);
}
