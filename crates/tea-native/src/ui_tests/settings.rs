use super::*;

#[test]
fn raise_window_from_settings_viewport_focuses_main_and_queues_dialog_raise() {
    use crate::ui::overlays;
    let ctx = egui::Context::default();
    let settings_vp = crate::ui::settings::viewport_id();
    let mut viewports = egui::ViewportIdMap::default();
    let info = egui::ViewportInfo { parent: Some(egui::ViewportId::ROOT), ..Default::default() };
    viewports.insert(settings_vp, info);
    viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo::default());
    let input = RawInput {
        viewport_id: settings_vp,
        viewports,
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(940.0, 660.0))),
        time: Some(0.0),
        ..Default::default()
    };
    let out = ctx.run(input, |ctx| {
        assert_eq!(ctx.viewport_id(), settings_vp, "inside the settings viewport pass");
        // Opening a dialog (e.g. Settings → Skills → Repositories) from the settings OS
        // window: the dialog is drawn by the main window, so the main window must come to
        // the front and its layer stack must be told to raise the dialog layer.
        overlays::raise_window(ctx, "prompt");
    });
    let root_cmds = &out.viewport_output.get(&egui::ViewportId::ROOT).expect("root viewport output").commands;
    assert!(root_cmds.contains(&egui::ViewportCommand::Focus), "a dialog opened from settings focuses the main window: {root_cmds:?}");
    assert_eq!(overlays::take_pending_raises(&ctx), vec!["prompt".to_string()], "the main viewport is asked to raise the dialog layer");
    assert!(overlays::take_pending_raises(&ctx).is_empty(), "pending raises are consumed once");
}

/// Native-viewport flow for the settings OS window: a fake immediate-viewport renderer runs
/// the settings viewport pass in its own 940×660 coordinate space (like eframe does with a
/// real second OS window), so the desktop-only code path (`show_viewport_immediate` ->
/// `draw_window`) is exercised in a headless test without creating any OS window.
#[test]
fn settings_os_window_native_viewport_flow() {
    let _env_guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use egui::{ViewportCommand as C, ViewportEvent, ViewportId, ViewportInfo};
    use std::sync::{Arc, Mutex};

    let root = temp_dir("settings_window");
    std::env::set_var("TEA_CONFIG_DIR", &root);

    const WIN_W: f32 = 940.0;
    const WIN_H: f32 = 660.0;
    let main_outer = Rect::from_min_size(pos2(100.0, 50.0), vec2(1280.0, 860.0));
    let monitor_size = vec2(1920.0, 1080.0);

    struct Shared {
        events: Vec<Event>,
        close: bool,
        focused: Option<bool>,
        builder: Option<egui::ViewportBuilder>,
        time: f64,
    }
    struct Native {
        ctx: egui::Context,
        app: NativeApp,
        shared: Arc<Mutex<Shared>>,
        main_screen: Rect,
        time: f64,
        root_cmds: Vec<C>,
        settings_cmds: Vec<C>,
    }
    fn root_info(main_outer: Rect, monitor_size: egui::Vec2) -> ViewportInfo {
        ViewportInfo { outer_rect: Some(main_outer), monitor_size: Some(monitor_size), focused: Some(true), ..Default::default() }
    }
    impl Native {
        fn new(main_outer: Rect, monitor_size: egui::Vec2) -> Self {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.0);
            ctx.set_embed_viewports(false);
            let app = NativeApp::with_ctx(&ctx);
            let shared = Arc::new(Mutex::new(Shared { events: Vec::new(), close: false, focused: None, builder: None, time: 0.0 }));
            let s = shared.clone();
            egui::Context::set_immediate_viewport_renderer(move |egui_ctx, vp| {
                let mut sh = s.lock().unwrap();
                sh.builder = Some(vp.builder.clone());
                let events = std::mem::take(&mut sh.events);
                let close = std::mem::replace(&mut sh.close, false);
                sh.time += 1.0 / 60.0;
                let mut info = ViewportInfo { parent: Some(ViewportId::ROOT), focused: sh.focused, ..Default::default() };
                if close {
                    info.events.push(ViewportEvent::Close);
                }
                let mut viewports = egui::ViewportIdMap::default();
                viewports.insert(vp.ids.this, info);
                viewports.insert(ViewportId::ROOT, root_info(main_outer, monitor_size));
                let input = RawInput {
                    viewport_id: vp.ids.this,
                    viewports,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIN_W, WIN_H))),
                    time: Some(sh.time),
                    events,
                    ..Default::default()
                };
                drop(sh);
                let mut cb = vp.viewport_ui_cb;
                let _ = egui_ctx.run(input, |ctx| cb(ctx));
            });
            let mut n = Self {
                ctx,
                app,
                shared,
                main_screen: Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)),
                time: 0.0,
                root_cmds: Vec::new(),
                settings_cmds: Vec::new(),
            };
            n.step_main(vec![]);
            n.step_main(vec![]);
            n
        }
        fn step_main(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let settings_vp = crate::ui::settings::viewport_id();
            let mut viewports = egui::ViewportIdMap::default();
            viewports.insert(ViewportId::ROOT, root_info(self.main_outer(), self.monitor_size()));
            viewports.insert(settings_vp, ViewportInfo { parent: Some(ViewportId::ROOT), ..Default::default() });
            let input =
                RawInput { viewport_id: ViewportId::ROOT, viewports, screen_rect: Some(self.main_screen), time: Some(self.time), events, ..Default::default() };
            let out = self.ctx.run(input, |ctx| crate::ui::draw(&mut self.app, ctx));
            self.root_cmds = out.viewport_output.get(&ViewportId::ROOT).map(|o| o.commands.clone()).unwrap_or_default();
            self.settings_cmds = out.viewport_output.get(&settings_vp).map(|o| o.commands.clone()).unwrap_or_default();
        }
        fn main_outer(&self) -> Rect {
            Rect::from_min_size(pos2(100.0, 50.0), vec2(1280.0, 860.0))
        }
        fn monitor_size(&self) -> egui::Vec2 {
            vec2(1920.0, 1080.0)
        }
        fn settings_step(&mut self, events: Vec<Event>) {
            self.shared.lock().unwrap().events.extend(events);
            self.step_main(vec![]);
        }
        /// Click in the main window; returns every command emitted across the click frames.
        fn main_click(&mut self, x: f32, y: f32) -> Vec<C> {
            let p = pos2(x, y);
            let moves = [
                vec![Event::PointerMoved(p)],
                vec![],
                vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }],
                vec![],
                vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }],
                vec![],
            ];
            let mut cmds = Vec::new();
            for ev in moves {
                self.step_main(ev);
                cmds.extend(self.root_cmds.iter().cloned());
                cmds.extend(self.settings_cmds.iter().cloned());
            }
            cmds
        }
        /// Click inside the settings OS window (local window coordinates).
        fn settings_click(&mut self, x: f32, y: f32) -> (Vec<C>, Vec<C>) {
            let p = pos2(x, y);
            let steps = [
                vec![Event::PointerMoved(p)],
                vec![],
                vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }],
                vec![],
                vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }],
                vec![],
            ];
            let mut root_cmds = Vec::new();
            let mut settings_cmds = Vec::new();
            for ev in steps {
                self.settings_step(ev);
                root_cmds.extend(self.root_cmds.iter().cloned());
                settings_cmds.extend(self.settings_cmds.iter().cloned());
            }
            (root_cmds, settings_cmds)
        }
        fn builder(&self) -> egui::ViewportBuilder {
            self.shared.lock().unwrap().builder.clone().expect("settings viewport builder recorded")
        }
    }

    let mut n = Native::new(main_outer, monitor_size);
    assert!(!n.app.settings_open);

    // ---- open from the activity-rail gear: creates/focuses the settings OS window ----
    let gear = pos2(23.0, 800.0 - 6.0 - 6.0 - 17.0);
    n.step_main(vec![Event::PointerMoved(gear)]);
    n.step_main(vec![]);
    n.step_main(vec![Event::PointerButton { pos: gear, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
    n.step_main(vec![]);
    n.step_main(vec![Event::PointerButton { pos: gear, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    assert!(n.app.settings_open, "the rail gear opens settings");
    assert!(n.settings_cmds.contains(&C::Focus), "the freshly created settings OS window is focused: {:?}", n.settings_cmds);
    n.step_main(vec![]);

    let b = n.builder();
    assert!(b.title.as_deref().map(|s| s.starts_with("Tea — ")).unwrap_or(false), "window title carries the page title: {:?}", b.title);
    assert_eq!(b.inner_size, Some(vec2(WIN_W, WIN_H)));
    assert_eq!(b.min_inner_size, Some(vec2(WIN_W, WIN_H)), "settings window is fixed-size (min = 940×660)");
    assert_eq!(b.max_inner_size, Some(vec2(WIN_W, WIN_H)), "settings window is fixed-size (max = 940×660)");
    assert_eq!(b.resizable, Some(false), "settings window cannot be resized by dragging");
    assert_eq!(b.maximized, Some(false), "settings window does not maximize");
    assert_eq!(b.maximize_button, Some(false), "settings window hides the maximize button");
    assert_eq!(b.window_level, None, "settings is a normal top-level window, never always-on-top");
    #[cfg(target_os = "macos")]
    assert_eq!(b.decorations, Some(true));
    #[cfg(not(target_os = "macos"))]
    assert_eq!(b.decorations, Some(false));
    let expected_pos = crate::ui::settings::initial_window_pos(main_outer, Some(monitor_size));
    assert_eq!(b.position, Some(expected_pos), "first open places the window near the main window on its monitor");
    let srect = n.app.window_rects.get("settings").copied().expect("settings window rect recorded");
    assert_eq!(srect, Rect::from_min_size(Pos2::ZERO, vec2(WIN_W, WIN_H)), "settings lays out in its own window's local coordinates");
    assert!(n.app.theme_item_rects.iter().all(|(_, r)| srect.contains(r.center())), "settings controls are laid out inside the settings window");
    assert!(n.app.settings_window_front, "opening brings settings to the front");

    // ---- nav click inside the settings window selects a page + updates the window title ----
    let title_before = n.builder().title.clone();
    let providers_nav = settings_nav_center(&n.app, SettingsPage::Providers);
    let _ = n.settings_click(providers_nav.x, providers_nav.y);
    assert_eq!(n.app.settings_page, SettingsPage::Providers, "nav row in the settings window selects Models & API");
    n.step_main(vec![]);
    let title_after = n.builder().title.clone();
    assert!(title_after.is_some() && title_after != title_before, "changing page updates the OS window title: {title_before:?} -> {title_after:?}");
    assert!(title_after.as_deref().map(|s| s.starts_with("Tea — ")).unwrap_or(false));

    // ---- header drag moves the OS window (StartDrag, not an in-window Area drag) ----
    // Windows/Linux use Tea's borderless custom chrome; macOS uses the native title bar.
    #[cfg(not(target_os = "macos"))]
    {
        let from = pos2(520.0, 20.0);
        n.settings_step(vec![Event::PointerMoved(from)]);
        n.settings_step(vec![]);
        n.settings_step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        n.settings_step(vec![]);
        let mut saw_start = false;
        for i in 1..=4 {
            let p = pos2(from.x + 12.0 * i as f32, from.y);
            n.settings_step(vec![Event::PointerMoved(p)]);
            saw_start |= n.settings_cmds.contains(&C::StartDrag);
        }
        n.settings_step(vec![Event::PointerButton {
            pos: pos2(from.x + 48.0, from.y),
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
        n.step_main(vec![]);
        assert!(saw_start, "dragging the settings header emits ViewportCommand::StartDrag to move the OS window");

        // Fixed-size settings window: the old borderless edge-resize bands are gone; pressing
        // and dragging a side edge must NOT emit BeginResize (no resizing beyond the screen).
        for edge in [pos2(2.0, 300.0), pos2(WIN_W - 2.0, 300.0), pos2(400.0, WIN_H - 2.0)] {
            n.settings_step(vec![Event::PointerMoved(edge)]);
            n.settings_step(vec![Event::PointerButton { pos: edge, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            n.settings_step(vec![Event::PointerMoved(pos2(edge.x + 40.0, edge.y + 20.0))]);
            assert!(
                !n.settings_cmds.iter().any(|c| matches!(c, C::BeginResize(_))),
                "fixed-size settings window never starts an OS resize from {edge:?}: {:?}",
                n.settings_cmds
            );
            n.settings_step(vec![Event::PointerButton {
                pos: pos2(edge.x + 40.0, edge.y + 20.0),
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }]);
            n.settings_step(vec![]);
        }
    }

    // ---- clicking main puts main in front; the gear then re-focuses (not closes) settings ----
    n.main_click(1240.0, 420.0);
    assert!(n.app.settings_open, "clicking the main window leaves the settings OS window open");
    assert!(!n.app.settings_window_front, "clicking the main window takes front status away from settings");
    let cmds = n.main_click(gear.x, gear.y);
    assert!(n.app.settings_open, "gear re-focuses a settings window that is not in front instead of closing it");
    assert!(cmds.contains(&C::Focus), "gear sends ViewportCommand::Focus to the settings OS window: {cmds:?}");

    // ---- Esc inside the focused settings window closes it and returns focus to main ----
    let esc = |pressed: bool| vec![Event::Key { key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }];
    n.settings_step(esc(true));
    let root_cmds = n.root_cmds.clone();
    n.settings_step(esc(false));
    assert!(!n.app.settings_open, "Esc in the settings window closes settings");
    assert!(root_cmds.contains(&C::Focus), "closing settings returns focus to the main window: {root_cmds:?}");
    n.step_main(vec![]);

    // ---- reopen with the gear; Back closes; OS close request closes ----
    let cmds = n.main_click(gear.x, gear.y);
    assert!(n.app.settings_open, "gear reopens the settings OS window");
    assert!(cmds.contains(&C::Focus), "freshly opened settings window is focused again");
    let (root_cmds, _) = n.settings_click(100.0, 14.0 + 18.0); // Back row in the nav column (top row, 36 px tall)
    assert!(!n.app.settings_open, "Back closes the settings OS window");
    assert!(root_cmds.contains(&C::Focus), "Back returns focus to the main window");
    n.step_main(vec![]);

    n.main_click(gear.x, gear.y);
    assert!(n.app.settings_open);
    n.shared.lock().unwrap().close = true;
    n.step_main(vec![]);
    assert!(!n.app.settings_open, "an OS close request (Alt+F4 / native close) closes settings");
    assert!(n.root_cmds.contains(&C::Focus), "OS close returns focus to the main window: {:?}", n.root_cmds);
    n.step_main(vec![]);
    assert!(n.app.window_rects.contains_key("settings"), "window rect record stays available to tests");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn settings_agents_catalog_and_provider_library_render_embedded_brand_icons() {
    let mut h = Headless::new(1280.0, 900.0);
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Agents;
    h.step(vec![]);
    h.step(vec![]);
    h.step(vec![]);
    let agent_icons: Vec<&String> = h.app.agents.icon_textures.keys().filter(|k| k.starts_with("agentcat:")).collect();
    assert!(agent_icons.len() >= 10, "Settings → Agents decodes the embedded agent catalog icons: {:?}", agent_icons);

    h.app.settings_page = SettingsPage::Providers;
    h.app.profile_draft = None;
    h.step(vec![]);
    h.step(vec![]);
    h.step(vec![]);
    let provider_icons: Vec<&String> = h.app.agents.icon_textures.keys().filter(|k| k.starts_with("providercat:")).collect();
    assert!(provider_icons.len() >= 10, "Models & API → Provider library decodes embedded provider icons: {:?}", provider_icons);
    // Existing provider presets and custom editor still render in the same page.
    assert!(h.app.profile_draft.is_none());
}

#[test]
fn mcp_services_page_manual_crud_plugin_rows_market_and_install() {
    let root = temp_dir("mcp_cfg");
    let ws = temp_dir("mcp_ws");
    let cfg = root.join("tea");
    std::fs::create_dir_all(&cfg).unwrap();
    // A plugin contributing a read-only MCP server (enabled by default).
    let plug = cfg.join("plugins").join("plug-one");
    std::fs::create_dir_all(&plug).unwrap();
    std::fs::write(plug.join("plugin.json"), r#"{"name":"plug-one","version":"1.0.0","mcp":[{"name":"plug-mcp","command":"plug-cmd","args":["--stdio"]}]}"#)
        .unwrap();

    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = cfg.clone();
    h.app.root_path = Some(ws.clone());
    h.app.settings_open = true;
    h.app.open_mcp_page(&h.ctx);
    h.step(vec![]);
    h.step(vec![]);
    let menu_rect = |h: &Headless, key: &str| -> Rect {
        h.app
            .catalog_action_rects
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("missing menu rect {key}: {:?}", h.app.catalog_action_rects))
    };
    let menu_has = |h: &Headless, key: &str| h.app.catalog_action_rects.iter().any(|(k, _)| k == key);
    assert_eq!(h.app.settings_page, SettingsPage::Mcp);
    assert!(h.app.settings_nav_rects.iter().any(|(p, _)| *p == SettingsPage::Mcp), "Tools nav includes MCP services");
    assert!(h.app.mcp.installed.iter().any(|r| r.name() == "plug-mcp" && matches!(r.source, crate::app::McpSource::Plugin(_))));
    assert!(h.app.mcp.action_rects.contains_key("mcp_add"));
    assert!(h.app.mcp.action_rects.contains_key("mcp_row:plug-mcp"));
    assert!(h.app.mcp.action_rects.contains_key("mcp_menu:plug-mcp"), "installed rows show a small gear menu button");
    assert!(!menu_has(&h, "mcp_edit:plug-mcp"), "plugin MCP rows are read-only");
    assert!(!menu_has(&h, "mcp_delete:plug-mcp"));
    assert!(!menu_has(&h, "mcp_test:plug-mcp"), "test lives in the gear menu");
    h.app.state.toasts.clear();
    let gear = *h.app.mcp.action_rects.get("mcp_menu:plug-mcp").expect("plugin gear rect");
    h.click(gear.center().x, gear.center().y);
    h.step(vec![]);
    assert!(h.app.catalog_menu.is_some(), "gear opens the row action menu");
    assert!(menu_has(&h, "mcp_test:plug-mcp"), "plugin MCP gear menu offers Test connection");
    assert!(!menu_has(&h, "mcp_edit:plug-mcp"), "plugin rows stay read-only in the menu");
    assert!(!menu_has(&h, "mcp_delete:plug-mcp"), "plugin-managed servers cannot be uninstalled here");
    h.app.catalog_menu = None;
    h.step(vec![]);

    // Manual add through the form state + save path (writes mcp_config.toml).
    h.app.start_add_mcp();
    {
        let d = h.app.mcp.form.as_mut().expect("form open");
        d.name = "demo".into();
        d.command = "demo-mcp".into();
        d.args = "--stdio\n--flag value".into();
        d.env.push(("API_KEY".into(), "secret-value".into()));
    }
    h.step(vec![]);
    assert!(h.app.mcp.action_rects.contains_key("mcp_form_save"));
    assert!(h.app.save_mcp_draft(), "manual save succeeds");
    assert!(cfg.join("mcp_config.toml").is_file());
    let raw = std::fs::read_to_string(cfg.join("mcp_config.toml")).unwrap();
    assert!(raw.contains("demo-mcp") && raw.contains("API_KEY"), "{raw}");
    h.step(vec![]);
    let added = h.app.mcp.installed.iter().find(|r| r.name() == "demo").expect("demo row listed").clone();
    assert!(added.entry.enabled && added.entry.args == vec!["--stdio", "--flag value"]);
    assert!(h.app.mcp.action_rects.contains_key("mcp_row:demo"));
    assert!(h.app.mcp.action_rects.contains_key("mcp_menu:demo"));
    assert!(!menu_has(&h, "mcp_toggle:demo"), "list keeps only name + gear");
    assert!(!menu_has(&h, "mcp_edit:demo"));
    assert!(!menu_has(&h, "mcp_delete:demo"));

    // Toggle disabled through the gear menu.
    h.app.state.toasts.clear();
    let gear = *h.app.mcp.action_rects.get("mcp_menu:demo").expect("demo gear rect");
    h.click(gear.center().x, gear.center().y);
    h.step(vec![]);
    assert!(menu_has(&h, "mcp_toggle:demo"));
    assert!(menu_has(&h, "mcp_edit:demo"));
    assert!(menu_has(&h, "mcp_test:demo"));
    assert!(menu_has(&h, "mcp_delete:demo"));
    let toggle = menu_rect(&h, "mcp_toggle:demo");
    h.click(toggle.center().x, toggle.center().y);
    h.step(vec![]);
    assert!(!h.app.mcp.installed.iter().find(|r| r.name() == "demo").unwrap().entry.enabled);
    let stored = tea_config::mcp_config::load_user_mcp_config(&cfg).unwrap();
    assert!(!stored.servers.iter().find(|s| s.name == "demo").unwrap().enabled);

    // Edit via the gear menu: change command/args and save.
    h.app.state.toasts.clear();
    let gear = *h.app.mcp.action_rects.get("mcp_menu:demo").expect("demo gear rect");
    h.click(gear.center().x, gear.center().y);
    h.step(vec![]);
    let edit = menu_rect(&h, "mcp_edit:demo");
    h.click(edit.center().x, edit.center().y);
    h.step(vec![]);
    {
        let d = h.app.mcp.form.as_mut().expect("edit form");
        d.command = "demo-mcp-v2".into();
        d.timeout_ms = "45000".into();
    }
    assert!(h.app.save_mcp_draft());
    let stored = tea_config::mcp_config::load_user_mcp_config(&cfg).unwrap();
    let edited = stored.servers.iter().find(|s| s.name == "demo").unwrap();
    assert_eq!(edited.command, "demo-mcp-v2");
    assert_eq!(edited.timeout_ms, Some(45000));
    assert_eq!(edited.env.get("API_KEY").map(String::as_str), Some("secret-value"), "edit preserves existing secrets");

    // Uninstall via the gear menu removes the user server immediately.
    h.step(vec![]);
    h.app.state.toasts.clear();
    let gear = *h.app.mcp.action_rects.get("mcp_menu:demo").expect("demo gear rect");
    h.click(gear.center().x, gear.center().y);
    h.step(vec![]);
    let del = menu_rect(&h, "mcp_delete:demo");
    h.click(del.center().x, del.center().y);
    h.step(vec![]);
    assert!(!h.app.mcp.installed.iter().any(|r| r.name() == "demo"));
    assert!(!tea_config::mcp_config::load_user_mcp_config(&cfg).unwrap().servers.iter().any(|s| s.name == "demo"));

    // Test connection via the gear menu launches the background test and stores a failure
    // for an unknown binary (no server process needs to exist).
    h.app.start_add_mcp();
    {
        let d = h.app.mcp.form.as_mut().unwrap();
        d.name = "bad".into();
        d.command = "tea-mcp-binary-that-does-not-exist-xyz".into();
    }
    assert!(h.app.save_mcp_draft());
    h.step(vec![]);
    h.app.state.toasts.clear();
    let gear = *h.app.mcp.action_rects.get("mcp_menu:bad").expect("bad gear rect");
    h.app.state.toasts.clear();
    h.click(gear.center().x, gear.center().y);
    h.step(vec![]);
    let test_rect = menu_rect(&h, "mcp_test:bad");
    h.click(test_rect.center().x, test_rect.center().y);
    assert!(matches!(h.app.mcp.test_results.get("bad"), Some(crate::app::McpTestResult::Running)));
    assert!(
        h.wait_for(300, |app| matches!(app.mcp.test_results.get("bad"), Some(crate::app::McpTestResult::Failed(_)))),
        "connection test finishes with a failure for a missing binary: {:?}",
        h.app.mcp.test_results.get("bad")
    );

    // Marketplace tab renders entries and installs via the card's Install button.
    h.app.mcp.tab = crate::app::McpTab::Market;
    h.app.mcp.market_ecosystem = "deepseek".into();
    let market_entry = tea_workspace::mcp_market::McpMarketEntry {
        id: "deepseek:market-demo".into(),
        ecosystem: "deepseek".into(),
        name: "market-demo".into(),
        title: "Market Demo".into(),
        description: "A demo entry".into(),
        source: "test".into(),
        transport: "stdio".into(),
        command: "npx".into(),
        args: vec!["-y".into(), "@demo/mcp".into()],
        installable: true,
        ..Default::default()
    };
    h.app.mcp.market.insert("deepseek".into(), crate::app::McpMarketState { entries: vec![market_entry], loaded: true, loading: false, error: None });
    h.step(vec![]);
    let install_rect = *h.app.mcp.action_rects.get("mcp_install:deepseek:market-demo").expect("install rect");
    assert!(install_rect.width() > 10.0 && install_rect.height() > 10.0);
    // Install via the action method directly if the rect is off-screen in the fixed window;
    // both paths call the same backend and the rect confirms the control is laid out.
    let installed_entry = h.app.mcp.market["deepseek"].entries[0].clone();
    assert!(h.app.install_mcp_market_entry(&installed_entry, false));
    h.step(vec![]);
    let stored = tea_config::mcp_config::load_user_mcp_config(&cfg).unwrap();
    assert!(stored.servers.iter().any(|s| s.name == "market-demo" && s.command == "npx"), "{stored:?}");
    assert!(h.app.mcp.installed.iter().any(|r| r.name() == "market-demo"));

    // Required-env gating: an entry with a required variable refuses install until provided,
    // without leaking the value into errors.
    let mut secret_entry = h.app.mcp.market["deepseek"].entries[0].clone();
    secret_entry.id = "deepseek:secret-demo".into();
    secret_entry.name = "secret-demo".into();
    secret_entry.required_env = vec!["DEMO_TOKEN".into()];
    secret_entry.env.insert("DEMO_TOKEN".into(), "${DEMO_TOKEN}".into());
    assert!(!h.app.install_mcp_market_entry(&secret_entry, false));
    let err = h.app.mcp.market_install_error.get("deepseek:secret-demo").cloned().unwrap_or_default();
    assert!(err.contains("DEMO_TOKEN") || err.to_lowercase().contains("required") || err.contains("placeholder"), "{err}");
    let mut env = std::collections::BTreeMap::new();
    env.insert("DEMO_TOKEN".to_string(), "tok-xyz".to_string());
    h.app.mcp.market_env.insert("deepseek:secret-demo".into(), env);
    assert!(h.app.install_mcp_market_entry(&secret_entry, false));
    assert!(!h.app.mcp.market_install_error.contains_key("deepseek:secret-demo"));
    let raw = std::fs::read_to_string(cfg.join("mcp_config.toml")).unwrap();
    assert!(raw.contains("DEMO_TOKEN"), "{raw}");
    assert!(!format!("{:?}", h.app.mcp.installed).contains("secret-value"), "debug view must not leak env secrets");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn cua_settings_save_load_roundtrip() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = temp_dir("cua-rt-cfg");
    let cua_dir = temp_dir("cua-rt-dir");
    std::env::set_var("TEA_CONFIG_DIR", &root);

    // Standalone helpers take an explicit config directory (the temp dir override parameter).
    let mut cfg = tea_config::cua::CuaConfig { enabled: true, allow_system_input: true, app_grants: Default::default() };
    tea_config::cua::grant_app(&mut cfg, "C:\\Apps\\Demo.EXE", "demo", "10:20", "allow");
    tea_config::cua::grant_app(&mut cfg, "C:\\Apps\\Other.EXE", "other", "1:2", "deny");
    crate::app::save_cua_config_to(&cua_dir, &cfg).unwrap();
    assert!(tea_config::cua::cua_config_path_in(&cua_dir).is_file());
    assert_eq!(crate::app::load_cua_config_from(&cua_dir), cfg);

    // NativeApp helpers read/write the override directory instead of the real ~/.tea.
    let ctx = egui::Context::default();
    let mut app = NativeApp::with_ctx(&ctx);
    app.cua_dir_override = Some(cua_dir.clone());
    assert_eq!(app.cua_config_dir(), cua_dir);
    assert_eq!(app.cua_config_path(), cua_dir.join("cua_config.json"));
    assert_eq!(app.load_cua_config(), cfg);

    let mut toggled = cfg.clone();
    toggled.enabled = false;
    toggled.allow_system_input = false;
    app.update_cua_config(|cfg| *cfg = toggled.clone()).unwrap();
    assert_eq!(app.load_cua_config(), toggled);

    // Revoke removes one grant (case-insensitively) and persists the rest.
    app.update_cua_config(|cfg| assert!(tea_config::cua::revoke_app(cfg, "c:\\apps\\demo.exe"))).unwrap();
    let loaded = app.load_cua_config();
    assert_eq!(loaded.app_grants.len(), 1);
    assert_eq!(loaded.app_grants["c:\\apps\\other.exe"].decision, "deny");

    let _ = std::fs::remove_dir_all(&cua_dir);
    let _ = std::fs::remove_dir_all(&root);
    std::env::remove_var("TEA_CONFIG_DIR");
}

#[test]
fn computer_use_settings_page_draws_and_persists_changes() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cfg_root = temp_dir("cua-page-cfg");
    std::env::set_var("TEA_CONFIG_DIR", &cfg_root);
    let cua_dir = temp_dir("cua-page-dir");
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cua_dir_override = Some(cua_dir.clone());

    // Seed one allowed and one denied grant so both list rows render.
    let mut seeded = tea_config::cua::CuaConfig { enabled: false, allow_system_input: false, app_grants: Default::default() };
    tea_config::cua::grant_app(&mut seeded, "C:\\Apps\\demo.exe", "demo", "10:20", "allow");
    tea_config::cua::grant_app(&mut seeded, "C:\\Apps\\bad.exe", "bad", "1:2", "deny");
    crate::app::save_cua_config_to(&cua_dir, &seeded).unwrap();

    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::ComputerUse;
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.settings_open);
    assert_eq!(h.app.settings_page, SettingsPage::ComputerUse);
    assert!(h.app.settings_nav_rects.iter().any(|(p, _)| *p == SettingsPage::ComputerUse), "Tools nav includes Computer Use");
    // Rendering reads the config but never writes it.
    assert_eq!(crate::app::load_cua_config_from(&cua_dir), seeded);

    // Toggling "Enable Computer Use" saves immediately.
    let enable = h.app.cua_enable_rect.expect("enable checkbox laid out");
    h.click(enable.center().x, enable.center().y);
    h.step(vec![]);
    let after_enable = crate::app::load_cua_config_from(&cua_dir);
    assert!(after_enable.enabled, "enabled flag persisted: {after_enable:?}");
    assert!(!after_enable.allow_system_input);

    // Once enabled, "Allow system mouse & keyboard" is interactive and persists.
    let sys = h.app.cua_system_input_rect.expect("system input checkbox laid out");
    h.click(sys.center().x, sys.center().y);
    h.step(vec![]);
    assert!(crate::app::load_cua_config_from(&cua_dir).allow_system_input, "system input flag persisted");

    // Revoking an application removes its grant and persists.
    let revoke = h.app.cua_revoke_rects.iter().find(|(id, _)| id == "c:\\apps\\demo.exe").map(|(_, r)| *r).expect("revoke button for demo.exe laid out");
    h.click(revoke.center().x, revoke.center().y);
    h.step(vec![]);
    let after_revoke = crate::app::load_cua_config_from(&cua_dir);
    assert!(!after_revoke.app_grants.contains_key("c:\\apps\\demo.exe"), "demo.exe grant revoked: {after_revoke:?}");
    assert!(after_revoke.app_grants.contains_key("c:\\apps\\bad.exe"), "deny grant kept: {after_revoke:?}");
    assert!(h.app.cua_revoke_rects.iter().all(|(id, _)| id != "c:\\apps\\demo.exe"), "revoked row disappears from the list");

    h.app.settings_open = false;
    h.step(vec![]);
    let _ = std::fs::remove_dir_all(&cua_dir);
    let _ = std::fs::remove_dir_all(&cfg_root);
    std::env::remove_var("TEA_CONFIG_DIR");
}

#[test]
fn local_cli_subscriptions_render_in_settings_and_start_agent() {
    use tea_agents::subscription::CliSubscription;
    let cfg = temp_dir("cli_subs_cfg");
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = cfg.clone();
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Providers;
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.settings_page, SettingsPage::Providers);
    assert!(h.app.cli_subs.is_none(), "detection starts in the loading state");

    let subs = vec![
        CliSubscription {
            provider: "claude".into(),
            display_name: "Claude Code".into(),
            installed: true,
            binary: Some(std::path::PathBuf::from("/usr/bin/claude")),
            version: Some("2.1.0".into()),
            logged_in: true,
            auth_kind: "oauth".into(),
            note: "version 2.1.0 · OAuth login".into(),
        },
        CliSubscription {
            provider: "codex".into(),
            display_name: "Codex".into(),
            installed: true,
            binary: Some(std::path::PathBuf::from("/usr/bin/codex")),
            version: Some("0.5.0".into()),
            logged_in: false,
            auth_kind: "none".into(),
            note: "installed, not logged in".into(),
        },
        CliSubscription {
            provider: "other".into(),
            display_name: "Other CLI".into(),
            installed: false,
            binary: None,
            version: None,
            logged_in: false,
            auth_kind: "none".into(),
            note: "not installed".into(),
        },
    ];
    h.app.cli_subs = Some(subs.clone());
    h.step(vec![]);
    h.step(vec![]);

    // The background probe delivers its result through the normal UiMsg channel.
    h.app.cli_subs = None;
    h.app.handle_msg(crate::rpc::UiMsg::CliSubs(subs), &h.ctx);
    h.step(vec![]);
    assert_eq!(h.app.cli_subs.as_ref().map(|v| v.len()), Some(3), "CliSubs UiMsg populates the list");

    // "New session with Claude Code" opens the Agents New agent form for Claude.
    h.app.start_subscription_agent("claude");
    assert_eq!(h.app.left_view, LeftView::Agents);
    assert!(h.app.sidebar_open);
    assert_eq!(h.app.agents.selected.as_deref(), Some(crate::agents::NEW_AGENT_KEY));
    assert_eq!(h.app.agents.new_agent.provider, tea_agents::types::Provider::Claude);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.left_view, LeftView::Agents);

    // Codex maps to the Codex provider.
    h.app.start_subscription_agent("codex");
    assert_eq!(h.app.agents.new_agent.provider, tea_agents::types::Provider::Codex);
    assert_eq!(h.app.agents.selected.as_deref(), Some(crate::agents::NEW_AGENT_KEY));
    h.step(vec![]);
    let _ = std::fs::remove_dir_all(&cfg);
}

/// Settings → Plugins → security-audit-plugin card: install / enable / disable /
/// remove are explicit user actions, the card starts not-installed with the risk
/// warning visible, installing never enables the gate, and only explicit Enable
/// activates `audit_plugin_active`.
#[test]
fn settings_plugins_audit_plugin_card_installs_enables_and_warns() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = temp_dir("audit-cfg");
    std::env::set_var("TEA_CONFIG_DIR", &cfg);
    // Local stand-in for the GitHub-hosted `plugins/tea-audit` plugin directory.
    let src = temp_dir("audit-plugin-src");
    std::fs::create_dir_all(src.join("skills/audit")).unwrap();
    std::fs::create_dir_all(src.join("prompts")).unwrap();
    std::fs::write(
        src.join("plugin.json"),
        r#"{"name":"tea-audit","version":"1.0.0","description":"Security audit plugin","author":"Tea","skills":["skills/audit"]}"#,
    )
    .unwrap();
    std::fs::write(src.join("skills/audit/SKILL.md"), "---\nname: audit\ndescription: audit\n---\n# Audit\n").unwrap();
    std::fs::write(src.join("prompts/audit_system.md"), "audit prompt\n").unwrap();
    // Prebuilt engine stub: install_audit_plugin skips the local cargo build
    // when `bin/` already contains the engine binary (keeps the UI test fast).
    std::fs::create_dir_all(src.join("bin")).unwrap();
    let stub = r#"{"blocked":false,"from_cache":false,"verdict":"safe","summary":"ok","model":"stub","kind":"skill","id":"demo"}"#;
    #[cfg(windows)]
    std::fs::write(src.join("bin/tea-audit-plugin.cmd"), format!("@echo off\r\nmore >nul\r\necho {}\r\n", stub)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = src.join("bin/tea-audit-plugin");
        std::fs::write(&p, format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{}'\n", stub)).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::env::set_var("TEA_AUDIT_PLUGIN_PATH", &src);

    let mut h = Headless::new(1280.0, 800.0);
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Plugins;
    h.step(vec![]);
    assert!(h.wait_for(200, |a| a.plugins.loaded && !a.plugins.loading), "plugins catalog settles");
    h.step(vec![]);
    h.step(vec![]);

    // Card renders: title + risk warning are visible before any opt-in, and the
    // only action is Install (no enable control until the plugin is installed).
    let title = crate::i18n::t("Security audit plugin");
    let risk = crate::i18n::t("Risk of enabling: the audit plugin contains realistic attack-command examples (PowerShell download / encoded commands) used as detection signatures. Antivirus software (e.g. Huorong) may falsely flag and delete these files or binaries containing them (Backdoor/Meterpreter.bd on 2026-12-29).");
    assert!(find_text_rect(&h.shapes, &title).is_some(), "audit plugin card title rendered");
    assert!(find_text_rect(&h.shapes, &risk).is_some(), "risk warning rendered next to the opt-in controls");
    assert!(h.app.audit_plugin_rects.contains_key("install"), "install control shown: {:?}", h.app.audit_plugin_rects.keys().collect::<Vec<_>>());
    assert!(!h.app.audit_plugin_rects.contains_key("enable"), "not installed yet: no enable control");
    assert!(!tea_workspace::plugins::audit_plugin_active(&cfg), "gate dormant before install");

    // Click Install: background install copies the plugin (installed, disabled).
    let install = h.app.audit_plugin_rects["install"];
    h.click(install.center().x, install.center().y);
    assert!(
        h.wait_for(400, |a| a.audit_plugin_rects.contains_key("enable") && !a.plugins.loading && cfg.join("plugins/tea-audit/plugin.json").is_file()),
        "install completes and the card offers Enable audit: {:?}",
        h.app.plugins.error
    );
    assert!(cfg.join("plugins/tea-audit/skills/audit/SKILL.md").is_file(), "plugin skill installed");
    assert!(!tea_workspace::plugins::audit_plugin_active(&cfg), "installing must not enable the audit gate");

    // Click Enable: explicit opt-in turns the gate on.
    let enable = h.app.audit_plugin_rects["enable"];
    h.click(enable.center().x, enable.center().y);
    assert!(h.wait_for(400, |a| a.audit_plugin_rects.contains_key("disable") && !a.plugins.loading), "enable action completes");
    assert!(tea_workspace::plugins::audit_plugin_active(&cfg), "audit gate is active after explicit enable");
    let state = std::fs::read_to_string(cfg.join("plugins/state.json")).unwrap();
    assert!(state.contains("\"tea-audit\": true"), "{state}");

    // Click Disable: back to dormant; the risk warning stays visible.
    let disable = h.app.audit_plugin_rects["disable"];
    h.click(disable.center().x, disable.center().y);
    assert!(h.wait_for(400, |a| a.audit_plugin_rects.contains_key("enable") && !a.plugins.loading), "disable action completes");
    assert!(!tea_workspace::plugins::audit_plugin_active(&cfg));
    assert!(find_text_rect(&h.shapes, &risk).is_some(), "risk warning remains visible");

    // Click Remove: plugin files are deleted and the card returns to Install.
    let remove = h.app.audit_plugin_rects["remove"];
    h.click(remove.center().x, remove.center().y);
    assert!(h.wait_for(400, |a| a.audit_plugin_rects.contains_key("install") && !a.plugins.loading), "remove action completes");
    assert!(!cfg.join("plugins/tea-audit").exists(), "plugin files removed");
    assert!(!tea_workspace::plugins::audit_plugin_active(&cfg));

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&src);
    std::env::remove_var("TEA_AUDIT_PLUGIN_PATH");
    std::env::remove_var("TEA_CONFIG_DIR");
}

/// Round 54 (T9e): Settings → Data → Agent Trace page, capture-proxy toggle persistence
/// and the entry button that opens the independent trace window.
#[test]
fn agent_trace_settings_page_toggle_and_open_window() {
    let cfg = temp_dir("trace_settings_cfg");
    let claude_home = temp_dir("trace_settings_claude");
    let codex_home = temp_dir("trace_settings_codex");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.trace_homes_override = Some((claude_home.clone(), codex_home.clone()));
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::AgentTrace;
    h.step(vec![]);
    h.step(vec![]);

    // The Data group carries the Agent Trace entry (translated through i18n).
    let nav: Vec<SettingsPage> = h.app.settings_nav_rects.iter().map(|(p, _)| *p).collect();
    let trace_pos = nav.iter().position(|p| *p == SettingsPage::AgentTrace).expect("Agent Trace nav row");
    let trust_pos = nav.iter().position(|p| *p == SettingsPage::Trust).expect("Workspace trust nav row");
    let about_pos = nav.iter().position(|p| *p == SettingsPage::About).expect("About nav row");
    assert!(trust_pos < trace_pos && trace_pos < about_pos, "Agent Trace lives in the Data group before About: {nav:?}");

    // Page content: title + capture proxy section + stopped status + open button.
    assert!(find_text_rect(&h.shapes, &crate::i18n::t("Agent Trace")).is_some(), "Agent Trace page title rendered");
    assert!(find_text_rect(&h.shapes, &crate::i18n::t("Capture proxy")).is_some(), "capture proxy section rendered");
    assert!(find_text_rect(&h.shapes, &crate::i18n::t("Capture proxy is stopped.")).is_some(), "stopped status line rendered");
    let toggle = h.app.trace_capture_toggle_rect.expect("capture toggle rect");
    let open = h.app.trace_open_button_rect.expect("open trace window button rect");
    assert!(!h.app.trace_window_open, "trace window starts closed");
    assert!(h.app.settings.agent_trace_capture, "capture toggle defaults on");

    // The toggle is bound to settings.agent_trace_capture: turning it off persists false
    // and never starts the proxy (tests never enable capture, which would bind a port).
    assert!(!h.app.trace_capture.status().running, "headless capture proxy starts stopped");
    h.click(toggle.center().x, toggle.center().y);
    h.step(vec![]);
    assert!(!h.app.settings.agent_trace_capture, "clicking the toggle turns capture off");
    assert!(!crate::settings::UiSettings::load(&cfg).agent_trace_capture, "capture choice persisted in ui_config.json");
    assert!(!h.app.trace_capture.status().running, "turning capture off leaves the proxy stopped");

    // set_agent_trace_capture(false) is idempotent, persists and does not start a proxy.
    h.app.set_agent_trace_capture(false);
    assert!(!crate::settings::UiSettings::load(&cfg).agent_trace_capture);
    assert!(!h.app.trace_capture.status().running);

    // Primary button opens the independent window and reloads sessions.
    h.click(open.center().x, open.center().y);
    assert!(h.app.trace_window_open, "Open Agent Trace window opens the independent trace window");
    assert!(h.app.trace_sessions.is_empty(), "empty test homes yield no trace sessions");
    h.step(vec![]);
    assert!(h.app.window_rects.contains_key("trace"), "trace window is laid out");

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&claude_home);
    let _ = std::fs::remove_dir_all(&codex_home);
}

#[test]
fn compact_catalog_rows_open_detail_tabs_and_gear_menu() {
    let mut h = Headless::new(1280.0, 800.0);
    h.app.left_view = LeftView::Skills;
    h.app.skills.loading = false;
    h.app.skills.error = None;
    h.app.skills.results = vec![
        serde_json::json!({
            "name": "alpha",
            "description": "Alpha repository introduction",
            "installed": false,
            "removable": true,
            "managed": true,
            "source": "repo",
            "content": "# Alpha\nRepository introduction body"
        }),
        serde_json::json!({
            "name": "beta",
            "description": "Beta repository introduction",
            "installed": true,
            "removable": true,
            "managed": true,
            "source": "installed",
            "content": "# Beta\nInstalled skill body"
        }),
    ];
    h.app.plugins.loading = false;
    h.app.plugins.error = None;
    h.app.plugins.results = vec![serde_json::json!({
        "name": "plug",
        "description": "Plugin repository introduction",
        "installed": true,
        "enabled": true,
        "removable": true,
        "source": "repo",
        "content": "# plug\nPlugin body"
    })];
    h.step(vec![]);
    h.step(vec![]);

    let row = |h: &Headless, key: &str| -> Rect {
        h.app.catalog_row_rects.iter().find(|(k, _)| k == key).map(|(_, r)| *r).unwrap_or_else(|| panic!("missing {key}: {:?}", h.app.catalog_row_rects))
    };
    let alpha = row(&h, "skill:alpha");
    let beta = row(&h, "skill:beta");
    assert!(alpha.height() <= 36.0 && beta.height() <= 36.0, "compact rows: {alpha:?} {beta:?}");
    assert!(find_text_rect(&h.shapes, "Alpha repository introduction").is_none(), "list rows keep only the name; description lives in the detail tab");
    assert!(find_text_rect(&h.shapes, "beta").is_some());

    // Clicking a row opens a VS Code-style detail tab in the main column.
    h.click(alpha.center().x, alpha.center().y);
    h.step(vec![]);
    assert_eq!(h.app.active_tab, "catalog:skill:alpha");
    assert!(h.app.tabs.iter().any(|t| t.id == "catalog:skill:alpha" && t.kind == crate::app::TabKind::Catalog));
    assert!(h.app.catalog_details.contains_key("catalog:skill:alpha"));
    h.step(vec![]);
    assert!(find_text_rect(&h.shapes, "Repository introduction body").is_some(), "detail tab renders the repository introduction");
    assert!(find_text_rect(&h.shapes, "Alpha repository introduction").is_some(), "detail tab shows the description/intro");

    // Clicking another row opens/updates its own detail tab; closing removes its cache.
    h.click(beta.center().x, beta.center().y);
    h.step(vec![]);
    assert_eq!(h.app.active_tab, "catalog:skill:beta");
    assert!(h.app.tabs.iter().any(|t| t.id == "catalog:skill:alpha"), "prior detail tab stays available");
    h.app.close_tab("catalog:skill:alpha");
    assert!(!h.app.catalog_details.contains_key("catalog:skill:alpha"));

    // Installed rows show a small gear; its menu contains real actions and closes on blank click.
    h.app.state.toasts.clear();
    let gear = pos2(beta.right() - 18.0, beta.center().y);
    h.click(gear.x, gear.y);
    h.step(vec![]);
    assert!(h.app.catalog_menu.is_some(), "gear opens the action menu");
    assert!(h.app.catalog_action_rects.iter().any(|(k, _)| k == "skill_remove:beta"), "skill gear menu offers Uninstall: {:?}", h.app.catalog_action_rects);
    h.click(640.0, 10.0);
    h.step(vec![]);
    assert!(h.app.catalog_menu.is_none(), "clicking blank closes the gear menu");

    // Plugins use the same compact row/gear pattern with Enable/Disable + Uninstall.
    h.app.left_view = LeftView::Plugins;
    h.step(vec![]);
    h.step(vec![]);
    let prow = row(&h, "plugin:plug");
    assert!(prow.height() <= 36.0, "compact plugin row: {prow:?}");
    assert!(find_text_rect(&h.shapes, "Plugin repository introduction").is_none(), "plugin description lives in details");
    h.app.state.toasts.clear();
    h.click(prow.right() - 18.0, prow.center().y);
    h.step(vec![]);
    assert!(h.app.catalog_menu.is_some());
    assert!(h.app.catalog_action_rects.iter().any(|(k, _)| k == "plugin_disable:plug"), "enabled plugin menu offers Disable: {:?}", h.app.catalog_action_rects);
    assert!(h.app.catalog_action_rects.iter().any(|(k, _)| k == "plugin_remove:plug"), "gear menu owns Uninstall");
    h.app.catalog_menu = None;
}

/// The gear menu is a compact dropdown anchored to its gear (12 px corners, 5 px inset,
/// 28 px rows) — not the modal card whose 20 px padding + 18 px radius turned a lone
/// "Uninstall" row into a giant pill — and Uninstall is a danger-coloured row with the
/// trash glyph below a hairline separator. Esc dismisses the menu.
#[test]
fn catalog_gear_menu_is_a_compact_popup_with_a_destructive_uninstall_row() {
    fn walk(shape: &egui::Shape, f: &mut dyn FnMut(&egui::Shape)) {
        f(shape);
        if let egui::Shape::Vec(parts) = shape {
            for part in parts {
                walk(part, f);
            }
        }
    }

    let mut h = Headless::new(1280.0, 800.0);
    h.app.left_view = LeftView::Skills;
    h.app.skills.loading = false;
    h.app.skills.error = None;
    h.app.skills.results = vec![serde_json::json!({
        "name": "beta",
        "description": "Beta repository introduction",
        "installed": true,
        "removable": true,
        "managed": true,
        "source": "installed",
        "content": "# Beta\nbody"
    })];
    h.app.plugins.loading = false;
    h.app.plugins.error = None;
    h.app.plugins.results = vec![serde_json::json!({
        "name": "plug",
        "description": "Plugin repository introduction",
        "installed": true,
        "enabled": true,
        "removable": true,
        "source": "repo",
        "content": "# plug\nbody"
    })];
    h.step(vec![]);
    h.step(vec![]);

    let row = |h: &Headless, key: &str| -> Rect {
        h.app.catalog_row_rects.iter().find(|(k, _)| k == key).map(|(_, r)| *r).unwrap_or_else(|| panic!("missing row {key}: {:?}", h.app.catalog_row_rects))
    };
    let action = |h: &Headless, key: &str| -> Rect {
        h.app
            .catalog_action_rects
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("missing menu row {key}: {:?}", h.app.catalog_action_rects))
    };
    let pal = h.app.theme.palette();
    let uninstall_label = crate::i18n::t("Uninstall");

    // Skills: a single Uninstall entry still renders as a small dropdown card under the gear.
    let skill_row = row(&h, "skill:beta");
    h.click(skill_row.right() - 18.0, skill_row.center().y);
    // Let the popup's open animation settle so every painted shape is fully opaque.
    for _ in 0..10 {
        h.step(vec![]);
    }
    assert!(h.app.catalog_menu.is_some(), "gear opens the action menu");
    let uninstall = action(&h, "skill_remove:beta");
    assert!((uninstall.height() - 28.0).abs() < 0.5, "menu rows are 28 px tall: {uninstall:?}");
    assert!(uninstall.width() <= 240.0, "menu width follows its label (<= 240 px): {uninstall:?}");
    // Right-aligned under the gear (its 20 px box ends 8 px before the row's right edge; the
    // panel adds a 5 px inset), so the dropdown stays over the list column.
    assert!((uninstall.right() - (skill_row.right() - 13.0)).abs() <= 1.0, "menu right-aligns with the gear: row {skill_row:?} menu {uninstall:?}");
    assert!(uninstall.top() >= skill_row.bottom(), "menu opens below its row: row {skill_row:?} menu {uninstall:?}");
    assert!(uninstall.right() <= skill_row.right(), "menu stays over the list column instead of spilling across the main pane");

    let mut texts: Vec<(String, egui::Color32, Rect)> = Vec::new();
    let mut rects: Vec<egui::epaint::RectShape> = Vec::new();
    let mut paths: Vec<Pos2> = Vec::new();
    let mut danger_path = false;
    for clipped in &h.shapes {
        walk(&clipped.shape, &mut |shape| match shape {
            egui::Shape::Text(ts) => {
                let col = ts.galley.job.sections.first().map(|s| s.format.color).unwrap_or(ts.fallback_color);
                texts.push((ts.galley.text().to_string(), col, Rect::from_min_size(ts.pos, ts.galley.size())));
            }
            egui::Shape::Rect(r) => rects.push(r.clone()),
            egui::Shape::Path(p) => {
                if matches!(&p.stroke.color, egui::epaint::ColorMode::Solid(c) if *c == pal.danger) {
                    danger_path = true;
                    paths.extend(p.points.iter().copied());
                }
            }
            _ => {}
        });
    }
    // The popup panel is exactly the row plus the 5 px inset and 1 px border (40 px tall),
    // drawn with R_LG corners — the old overlay_frame made it 76 px tall / 216 px wide with
    // 18 px corners.
    let panel = rects
        .iter()
        .find(|r| r.rect.contains(uninstall.center()) && r.blur_width == 0.0 && r.stroke.width > 0.0)
        .unwrap_or_else(|| panic!("no painted popup panel around the menu row {uninstall:?}"));
    assert_eq!(panel.corner_radius, egui::CornerRadius::same(crate::ui::R_LG), "compact popup corners");
    let want = uninstall.expand(6.0);
    assert!(
        (panel.rect.min - want.min).length() <= 1.0 && (panel.rect.max - want.max).length() <= 1.0,
        "panel hugs the rows with a 5 px inset + 1 px border: panel {:?} row {:?}",
        panel.rect,
        uninstall
    );
    // Uninstall reads as destructive: danger-coloured label and trash glyph inside its row.
    assert!(
        texts.iter().any(|(txt, col, rect)| txt.contains(&uninstall_label) && *col == pal.danger && uninstall.contains(rect.center())),
        "Uninstall label is danger-coloured inside its row: {texts:?}"
    );
    assert!(danger_path && paths.iter().any(|p| p.x < uninstall.left() + 29.0 && uninstall.contains(*p)), "trash glyph painted in the row's icon column");

    // Hovering the destructive row fills it with the soft danger tint.
    h.step(vec![Event::PointerMoved(uninstall.center())]);
    h.step(vec![]);
    let hovered = h.shapes.iter().any(|clipped| {
        let mut hit = false;
        walk(&clipped.shape, &mut |shape| {
            if let egui::Shape::Rect(r) = shape {
                if (r.rect.min - uninstall.min).length() <= 0.5 && (r.rect.max - uninstall.max).length() <= 0.5 && r.fill == pal.danger_soft {
                    hit = true;
                }
            }
        });
        hit
    });
    assert!(hovered, "hovering Uninstall paints the danger-soft row fill");

    // Esc dismisses the gear menu.
    h.step(vec![Event::PointerMoved(pos2(700.0, 400.0))]);
    h.step(vec![]);
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.catalog_menu.is_none(), "Esc closes the catalog gear menu");

    // Plugins: regular actions first, then a hairline separator, then the destructive row.
    h.app.left_view = LeftView::Plugins;
    h.step(vec![]);
    h.step(vec![]);
    let prow = row(&h, "plugin:plug");
    h.click(prow.right() - 18.0, prow.center().y);
    h.step(vec![]);
    let disable = action(&h, "plugin_disable:plug");
    let remove = action(&h, "plugin_remove:plug");
    assert!((disable.height() - 28.0).abs() < 0.5 && (remove.height() - 28.0).abs() < 0.5, "uniform 28 px rows: {disable:?} {remove:?}");
    assert!((disable.left() - remove.left()).abs() < 0.5 && (disable.width() - remove.width()).abs() < 0.5, "menu rows share one column");
    assert!(remove.top() > disable.bottom(), "Uninstall sits below the regular actions");
    assert!((remove.top() - disable.bottom() - 9.0).abs() <= 0.5, "a hairline separator (4 + 1 + 4 px) divides the destructive row: {disable:?} {remove:?}");
}

#[test]
fn plugins_tabs_separate_agent_plugins_and_ide_extensions() {
    let cfg = temp_dir("plugins-tabs-cfg");
    let store = tea_ext::ExtensionsStore::new(cfg.clone());
    let src = temp_dir("plugins-tabs-src");
    std::fs::create_dir_all(src.join("out")).unwrap();
    std::fs::write(
        src.join("package.json"),
        serde_json::json!({
            "publisher": "test",
            "name": "ide-ext",
            "version": "1.2.3",
            "displayName": "IDE Demo",
            "description": "IDE extension demo",
            "main": "./out/extension.js",
            "engines": {"vscode": "^1.90.0"},
            "homepage": "https://example.com/ide-demo",
            "repository": {"type": "git", "url": "https://github.com/acme/ide-demo"},
            "contributes": {
                "commands": [{"command": "ide.demo.hello", "title": "Hello"}],
                "menus": {"commandPalette": [{"command": "ide.demo.hello"}]},
                "keybindings": [{"command": "ide.demo.hello", "key": "ctrl+alt+h"}],
                "configuration": {"title": "Demo", "properties": {"ide.demo.enabled": {"type": "boolean"}}},
                "languages": [{"id": "demo"}],
                "grammars": [{"language": "demo", "scopeName": "source.demo", "path": "./syntaxes/demo.tmLanguage.json"}],
                "snippets": [{"language": "demo", "path": "./snippets/demo.json"}],
                "themes": [{"label": "Demo Theme", "uiTheme": "vs-dark", "path": "./themes/demo.json"}]
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(src.join("out/extension.js"), "exports.activate = () => {};").unwrap();
    let info = store.install_dir(&src).unwrap();
    assert!(!info.enabled, "IDE extensions are installed disabled by default");
    // An Agent plugin in `<cfg>/plugins` must never leak into the IDE extensions tab.
    std::fs::create_dir_all(cfg.join("plugins/agent-only")).unwrap();
    std::fs::write(cfg.join("plugins/agent-only/plugin.json"), r#"{"name":"agent-only","version":"0.1.0","description":"Agent plugin only"}"#).unwrap();

    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.left_view = LeftView::Plugins;
    h.app.plugins.loading = false;
    h.app.plugins.loaded = true;
    h.app.plugins.error = None;
    h.app.plugins.results = vec![serde_json::json!({
        "name": "agent-only",
        "description": "Agent plugin only",
        "installed": true,
        "enabled": true,
        "removable": true,
        "content": "# agent-only"
    })];
    h.step(vec![]);
    h.step(vec![]);

    let row_keys = |h: &Headless| -> Vec<String> { h.app.catalog_row_rects.iter().map(|(k, _)| k.clone()).collect() };
    let tab_rect = |h: &Headless, key: &str| -> Rect {
        h.app.plugins_tab_rects.iter().find(|(k, _)| k == key).map(|(_, r)| *r).unwrap_or_else(|| panic!("missing tab {key}: {:?}", h.app.plugins_tab_rects))
    };
    // Default tab is Agent plugins: only Agent plugin rows are listed.
    assert!(row_keys(&h).iter().any(|k| k == "plugin:agent-only"), "agent rows: {:?}", row_keys(&h));
    assert!(!row_keys(&h).iter().any(|k| k.starts_with("ide-ext:")), "IDE rows hidden on Agent tab: {:?}", row_keys(&h));
    assert!(tab_rect(&h, "plugins_tab_agent").is_positive());
    assert!(tab_rect(&h, "plugins_tab_ide").is_positive());

    // Switch to the IDE extensions tab: the list loads on a background worker (the window
    // never blocks on the local VS Code scan / runtime probe), then the installed IDE
    // extension appears with a gear + Disabled badge.
    let ide_tab = tab_rect(&h, "plugins_tab_ide");
    h.click(ide_tab.center().x, ide_tab.center().y);
    h.step(vec![]);
    assert_eq!(h.app.plugins_tab, crate::app::PluginsTab::Ide);
    assert!(h.wait_for(300, |a| a.ide_ext.loaded && !a.ide_ext.loading), "IDE extensions finish loading off the UI thread");
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.plugins_tab, crate::app::PluginsTab::Ide);
    assert!(row_keys(&h).iter().any(|k| k == "ide-ext:test.ide-ext"), "ide rows: {:?}", row_keys(&h));
    assert!(!row_keys(&h).iter().any(|k| k == "plugin:agent-only"), "agent rows must not appear in IDE tab: {:?}", row_keys(&h));
    let ide_row = h.app.catalog_row_rects.iter().find(|(k, _)| k == "ide-ext:test.ide-ext").map(|(_, r)| *r).unwrap();
    assert!(ide_row.height() <= 36.0, "compact IDE row: {ide_row:?}");
    assert!(find_text_rect(&h.shapes, "IDE Demo").is_some());
    assert!(find_text_rect(&h.shapes, "Disabled").or_else(|| find_text_rect(&h.shapes, "停用")).is_some(), "disabled extensions carry a Disabled badge");

    // Clicking the name opens the detail tab with contributes / compatibility / links.
    h.click(ide_row.left() + 20.0, ide_row.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.active_tab, "catalog:ide-ext:test.ide-ext");
    assert!(h.app.tabs.iter().any(|t| t.id == "catalog:ide-ext:test.ide-ext" && t.kind == crate::app::TabKind::Catalog));
    let detail = h.app.catalog_details.get("catalog:ide-ext:test.ide-ext").cloned().unwrap();
    assert_eq!(detail["contributes_summary"]["commands"][0], "ide.demo.hello");
    assert_eq!(detail["engine"], "^1.90.0");
    assert!(detail["activation_events"].is_array());
    let content = detail["content"].as_str().unwrap();
    assert!(content.contains("ide.demo.hello") && content.contains("engines.vscode: ^1.90.0"), "detail content: {content}");
    assert!(find_text_rect(&h.shapes, "ide.demo.hello").is_some(), "detail tab renders contributed commands");
    assert!(find_text_rect(&h.shapes, "https://github.com/acme/ide-demo").is_some(), "repository link shown");

    // Gear menu: Enable toggles the store; menu closes; badge disappears.
    h.app.state.toasts.clear();
    let gear = pos2(ide_row.right() - 18.0, ide_row.center().y);
    h.click(gear.x, gear.y);
    h.step(vec![]);
    assert!(h.app.catalog_menu.is_some(), "gear opens IDE extension menu");
    assert!(h.app.catalog_action_rects.iter().any(|(k, _)| k == "ide_ext_toggle:test.ide-ext"), "menu: {:?}", h.app.catalog_action_rects);
    assert!(h.app.catalog_action_rects.iter().any(|(k, _)| k == "ide_ext_remove:test.ide-ext"), "menu owns Uninstall");
    let enable_rect = h.app.catalog_action_rects.iter().find(|(k, _)| k == "ide_ext_toggle:test.ide-ext").map(|(_, r)| *r).unwrap();
    h.click(enable_rect.center().x, enable_rect.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.catalog_menu.is_none());
    assert!(store.get("test.ide-ext").unwrap().enabled, "gear Enable persisted to the extensions store");
    assert!(h.wait_for(300, |a| a.ide_ext.results.iter().any(|r| r["id"] == "test.ide-ext" && r["enabled"] == true && !a.ide_ext.loading)));

    // Gear menu now offers Disable + Uninstall; Uninstall removes it and closes its detail tab.
    h.step(vec![]);
    let ide_row = h.app.catalog_row_rects.iter().find(|(k, _)| k == "ide-ext:test.ide-ext").map(|(_, r)| *r).unwrap();
    h.click(ide_row.right() - 18.0, ide_row.center().y);
    h.step(vec![]);
    assert!(h.app.catalog_action_rects.iter().any(|(k, _)| k == "ide_ext_toggle:test.ide-ext"));
    let remove_rect = h.app.catalog_action_rects.iter().find(|(k, _)| k == "ide_ext_remove:test.ide-ext").map(|(_, r)| *r).unwrap();
    h.click(remove_rect.center().x, remove_rect.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert!(store.get("test.ide-ext").is_none(), "Uninstall deleted the installed extension");
    assert!(!h.app.tabs.iter().any(|t| t.id == "catalog:ide-ext:test.ide-ext"), "detail tab closed on uninstall");
    assert!(cfg.join("plugins/agent-only/plugin.json").is_file(), "Agent plugin store untouched");
    assert!(h.wait_for(300, |a| !a.ide_ext.loading), "reload after uninstall settles before the test edits the list");

    // Candidate row from a local VS Code directory: small Install button imports it (disabled).
    let cand = temp_dir("plugins-tabs-cand");
    std::fs::create_dir_all(cand.join("out")).unwrap();
    std::fs::write(
        cand.join("package.json"),
        serde_json::json!({
            "publisher": "test", "name": "cand-ext", "version": "0.3.0",
            "displayName": "Candidate Ext", "description": "From local VS Code",
            "main": "./out/extension.js", "engines": {"vscode": "^1.85.0"},
            "contributes": {"commands": [{"command": "cand.hello", "title": "Cand"}]}
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(cand.join("out/extension.js"), "exports.activate = () => {};").unwrap();
    h.app.ide_ext.results.push(serde_json::json!({
        "id": "test.cand-ext", "name": "Candidate Ext", "description": "From local VS Code",
        "installed": false, "enabled": false, "removable": false, "candidate": true,
        "origin": cand.display().to_string(), "author": "test", "version": "0.3.0",
        "source": "VS Code (local)", "ecosystem": "VS Code", "content": "# Candidate Ext"
    }));
    h.app.ide_ext.query.clear();
    h.step(vec![]);
    let crow = h
        .app
        .catalog_row_rects
        .iter()
        .find(|(k, _)| k == "ide-ext:test.cand-ext")
        .map(|(_, r)| *r)
        .unwrap_or_else(|| panic!("candidate row missing: {:?}", row_keys(&h)));
    assert!(find_text_rect(&h.shapes, "VS Code").is_none(), "candidate rows carry no redundant VS Code badge");
    h.click(crow.right() - 22.0, crow.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert!(store.get("test.cand-ext").is_some(), "Install button imported the candidate into the extensions store");
    assert!(!store.get("test.cand-ext").unwrap().enabled, "imported extensions stay disabled until enabled");
    assert!(h.wait_for(300, |a| a.ide_ext.results.iter().any(|r| r["id"] == "test.cand-ext" && r["installed"] == true && r["enabled"] == false)));

    // Search filters client-side on the IDE tab only.
    h.app.ide_ext.query = "zzz-no-match".into();
    h.step(vec![]);
    assert!(!row_keys(&h).iter().any(|k| k.starts_with("ide-ext:")));
    assert!(find_text_rect(&h.shapes, "No IDE extensions found").or_else(|| find_text_rect(&h.shapes, "未找到 IDE 扩展")).is_some());
    h.app.ide_ext.query.clear();
    h.step(vec![]);

    // Settings → Plugins page exposes the same two primary tabs; Agent tab still shows only plugins.
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::Plugins;
    h.app.plugins_tab = crate::app::PluginsTab::Agent;
    crate::ui::overlays::raise_window(&h.ctx, "settings");
    h.step(vec![]);
    h.step(vec![]);
    assert!(crate::ui::overlays::window_is_front(&h.app, &h.ctx, "settings"), "settings sheet must be front");
    assert!(row_keys(&h).iter().any(|k| k == "plugin:agent-only"), "settings agent rows: {:?}", row_keys(&h));
    assert!(!row_keys(&h).iter().any(|k| k.starts_with("ide-ext:")));
    let ide_tab = h.app.plugins_tab_rects.iter().rev().find(|(k, _)| k == "plugins_tab_ide").map(|(_, r)| *r).expect("settings ide tab");
    h.click(ide_tab.center().x, ide_tab.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.plugins_tab, crate::app::PluginsTab::Ide);
    assert!(row_keys(&h).iter().any(|k| k == "ide-ext:test.cand-ext"), "settings IDE tab lists installed extensions: {:?}", row_keys(&h));
    assert!(!row_keys(&h).iter().any(|k| k == "plugin:agent-only"));
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&cand);
}

/// In the desktop app nobody sees the warnings that `te` prints.
#[test]
fn the_trust_page_says_why_a_layout_file_is_not_in_use() {
    let root = temp_dir("layout-warning");
    std::fs::create_dir_all(root.join(".tea")).unwrap();
    std::fs::write(root.join(".tea/layout.toml"), "mode = \"off\"\n").unwrap();
    let view = crate::app::trust_view(&root);
    assert!(view["warnings"].to_string().contains("`.tea/layout.toml` is not in use: this workspace is not trusted"), "{view}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_search_still_applies_after_installing_what_it_found() {
    let root = temp_dir("catalog_search");
    let mut h = Headless::new(1280.0, 800.0);
    std::env::set_var("TEA_CONFIG_DIR", &root);
    let names = |items: &[serde_json::Value]| items.iter().map(|item| item["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();

    h.app.skills.query = "commit".into();
    h.app.search_skills(&h.ctx);
    assert!(h.wait_for(200, |a| !a.skills.loading));
    let found = names(&h.app.skills.results);
    assert!(found.contains(&"commit-message".to_owned()) && !found.contains(&"docx-report".to_owned()), "{found:?}");
    h.app.skill_action(Some("commit-message"), None, None, false, &h.ctx);
    assert!(h.wait_for(300, |a| !a.skills.loading && a.skills.installed.iter().any(|s| s["name"] == "commit-message")));
    assert_eq!(names(&h.app.skills.results), found);

    h.app.plugins.query = "debug".into();
    h.app.search_plugins(&h.ctx);
    assert!(h.wait_for(200, |a| !a.plugins.loading));
    let found = names(&h.app.plugins.results);
    assert!(found.contains(&"debug-kit".to_owned()), "{found:?}");
    h.app.plugin_action("install", "debug-kit", &h.ctx);
    assert!(h.wait_for(300, |a| !a.plugins.loading && a.plugins.installed.iter().any(|p| p["name"] == "debug-kit")));
    assert_eq!(names(&h.app.plugins.results), found);

    std::env::remove_var("TEA_CONFIG_DIR");
    let _ = std::fs::remove_dir_all(&root);
}

/// B150–B152: the detail page keeps metadata in a vertical side card (never cut off or
/// squeezed into one row), renders `content` as Markdown with `SKILL.md` frontmatter
/// stripped, and reflects live install / enable state instead of the snapshot from when
/// the tab was opened.
#[test]
fn catalog_detail_renders_markdown_live_status_and_vertical_metadata() {
    use crate::i18n::t;
    let mut h = Headless::new(1280.0, 800.0);
    h.app.left_view = LeftView::Skills;
    h.app.skills.loading = false;
    h.app.skills.loaded = true;
    h.app.skills.error = None;
    let skill_content = "---\nname: alpha\ndescription: hidden frontmatter\n---\n# Alpha Heading\n\nBody paragraph text.\n\n- first item\n- second item\n\n```rust\nlet x = 1;\n```\n";
    h.app.skills.results = vec![serde_json::json!({
        "name": "alpha",
        "description": "Alpha intro",
        "source": "builtin",
        "installed": false,
        "managed": true,
        "removable": false,
        "content": skill_content
    })];
    h.app.plugins.loading = false;
    h.app.plugins.loaded = true;
    h.app.plugins.error = None;
    h.app.plugins.results = vec![serde_json::json!({
        "name": "uninstalled-plug",
        "description": "Bundled plugin intro",
        "source": "builtin",
        "installed": false,
        "enabled": false,
        "removable": false,
        "skills": 1,
        "hooks": 0,
        "mcp": 0,
        "content": "# uninstalled-plug\n\nPlugin body."
    })];
    h.step(vec![]);
    h.step(vec![]);

    // ---- Skill detail: Markdown body + stripped frontmatter. ----
    let row = h.app.catalog_row_rects.iter().find(|(k, _)| k == "skill:alpha").map(|(_, r)| *r).expect("skill row");
    h.click(row.center().x, row.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.active_tab, "catalog:skill:alpha");
    assert!(find_text_rect(&h.shapes, "Alpha Heading").is_some(), "heading rendered as Markdown");
    assert!(find_text_rect(&h.shapes, "Body paragraph text.").is_some(), "paragraph rendered");
    assert!(find_text_rect(&h.shapes, "first item").is_some(), "list item rendered");
    assert!(find_text_rect(&h.shapes, "let x = 1;").is_some(), "code block text rendered");
    assert!(find_text_rect(&h.shapes, "hidden frontmatter").is_none(), "YAML frontmatter is stripped");
    assert!(find_text_rect(&h.shapes, "```").is_none(), "raw code fences are not shown");
    assert!(find_text_rect(&h.shapes, "# Alpha Heading").is_none(), "raw Markdown heading marker is not shown");

    // Metadata rows are stacked vertically in the side card: value below its label, not
    // beside it on the same row (the old horizontal-layout bug squeezed them together).
    let status_label = find_text_rect(&h.shapes, &t("Status")).expect("status label painted");
    let status_value = find_text_rect(&h.shapes, &t("Not installed")).expect("status value painted");
    assert!(status_value.top() >= status_label.bottom() - 0.5, "status value sits below its label: {status_label:?} {status_value:?}");
    assert!(status_value.left() >= status_label.left() - 0.5, "value stays inside the card: {status_label:?} {status_value:?}");

    // ---- Plugin detail: uninstalled entry never claims to be Enabled. ----
    h.app.left_view = LeftView::Plugins;
    h.step(vec![]);
    h.step(vec![]);
    let prow = h.app.catalog_row_rects.iter().find(|(k, _)| k == "plugin:uninstalled-plug").map(|(_, r)| *r).expect("plugin row");
    h.click(prow.center().x, prow.center().y);
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.active_tab, "catalog:plugin:uninstalled-plug");
    assert!(find_text_rect(&h.shapes, &t("Not installed")).is_some(), "uninstalled plugin shows Not installed");
    assert!(find_text_rect(&h.shapes, &t("Enabled")).is_none(), "uninstalled plugin has no Enabled row: {:?}", t("Enabled"));

    // ---- Live status: the detail tab follows the list state without being reopened. ----
    h.app.plugins.results[0]["installed"] = serde_json::json!(true);
    h.app.plugins.results[0]["enabled"] = serde_json::json!(false);
    h.step(vec![]);
    assert!(find_text_rect(&h.shapes, &t("Installed")).is_some(), "installed state updates live");
    assert!(find_text_rect(&h.shapes, &t("Disabled")).is_some(), "disabled state updates live");
    h.app.plugins.results[0]["enabled"] = serde_json::json!(true);
    h.step(vec![]);
    assert!(find_text_rect(&h.shapes, &t("Enabled")).is_some(), "enabled state updates live");
}
