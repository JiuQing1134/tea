//! Headless UI tests: drive the real `ui::draw` with synthetic egui events. Nothing here
//! touches the OS mouse, keyboard, cursor position or window focus — the user's real
//! pointer is never moved or grabbed.

use eframe::egui::{self, pos2, vec2, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::app::{ActivityTab, Dialog, LeftView, Menu, NativeApp, RailMenuAction, SettingsPage};
use crate::ui;
use crate::ui::menu::MenuAction;

/// Serializes tests that mutate process-wide environment variables (`TEA_CONFIG_DIR`, …):
/// `headless_ui_flow` and `settings_os_window_native_viewport_flow` both write
/// `TEA_CONFIG_DIR`; without this lock they can clobber each other while running in
/// parallel and make skill installs land in the wrong temp root.
static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Headless {
    ctx: egui::Context,
    app: NativeApp,
    time: f64,
    screen: Rect,
    /// Viewport commands emitted by the most recent frame (StartDrag / BeginResize / …).
    commands: Vec<egui::ViewportCommand>,
    /// Cursor icon requested by the most recent frame (platform output is moved into the
    /// `FullOutput` returned by `Context::run`, so it is captured here).
    cursor_icon: egui::CursorIcon,
    /// Shapes painted by the most recent frame (for indicator / geometry assertions).
    shapes: Vec<egui::epaint::ClippedShape>,
}

impl Headless {
    fn new(w: f32, h: f32) -> Self {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let app = NativeApp::with_ctx(&ctx);
        let mut h = Self {
            ctx,
            app,
            time: 0.0,
            screen: Rect::from_min_size(Pos2::ZERO, vec2(w, h)),
            commands: Vec::new(),
            cursor_icon: egui::CursorIcon::Default,
            shapes: Vec::new(),
        };
        h.step(vec![]);
        h.step(vec![]);
        h
    }
    /// Headless app bound to an explicit config directory so it never reads or writes the
    /// developer's real `~/.tea` and is independent of `TEA_CONFIG_DIR`.
    fn with_cfg(w: f32, h: f32, cfg: std::path::PathBuf) -> Self {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let app = NativeApp::with_ctx_test(&ctx, cfg);
        let mut out = Self {
            ctx,
            app,
            time: 0.0,
            screen: Rect::from_min_size(Pos2::ZERO, vec2(w, h)),
            commands: Vec::new(),
            cursor_icon: egui::CursorIcon::Default,
            shapes: Vec::new(),
        };
        out.step(vec![]);
        out.step(vec![]);
        out
    }
    fn step(&mut self, events: Vec<Event>) {
        self.time += 1.0 / 60.0;
        let input = RawInput { screen_rect: Some(self.screen), time: Some(self.time), events, ..Default::default() };
        let output = self.ctx.run(input, |ctx| ui::draw(&mut self.app, ctx));
        self.cursor_icon = output.platform_output.cursor_icon;
        self.commands.clear();
        for viewport in output.viewport_output.values() {
            self.commands.extend(viewport.commands.iter().cloned());
        }
        self.shapes = output.shapes;
    }
    /// Small filled circles painted by the most recent frame — the working-indicator pulse
    /// dots (radius 2.5 px; other status dots in the UI are ≥ 3 px or stroked rings).
    fn pulse_dots(&self) -> Vec<(Pos2, f32, eframe::egui::Color32)> {
        self.shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Circle(c) if c.fill.a() > 0 && c.radius < 2.8 => Some((c.center, c.radius, c.fill)),
                _ => None,
            })
            .collect()
    }
    fn click(&mut self, x: f32, y: f32) {
        let p = pos2(x, y);
        self.step(vec![Event::PointerMoved(p)]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
    }
    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.step(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        self.step(vec![Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }]);
        self.step(vec![]);
    }
    fn text(&mut self, s: &str) {
        self.step(vec![Event::Text(s.to_string())]);
        self.step(vec![]);
    }
    /// Press at `from`, move toward `to` over several frames (so egui's drag state engages
    /// across frames), then release — synthetic pointer events only, never the OS mouse.
    fn drag_steps(&mut self, from: Pos2, to: Pos2, steps: usize) {
        self.step(vec![Event::PointerMoved(from)]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let p = Pos2::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            self.step(vec![Event::PointerMoved(p)]);
        }
        self.step(vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
    }
    fn wait_for(&mut self, frames: usize, mut cond: impl FnMut(&NativeApp) -> bool) -> bool {
        for _ in 0..frames {
            std::thread::sleep(Duration::from_millis(15));
            self.step(vec![]);
            if cond(&self.app) {
                return true;
            }
        }
        false
    }
    /// Centre of a title-bar menu button (from the rects recorded by the title bar).
    fn menu_title(&self, menu: Menu) -> Pos2 {
        self.app
            .menu_title_rects
            .iter()
            .find(|(m, _)| *m == menu)
            .map(|(_, r)| r.center())
            .unwrap_or_else(|| panic!("menu title {menu:?} is not laid out (have {:?})", self.app.menu_title_rects.iter().map(|(m, _)| *m).collect::<Vec<_>>()))
    }
    /// Centre of an entry in the currently open drop-down menu.
    fn menu_item(&self, action: MenuAction) -> Pos2 {
        self.app
            .menu_item_hits
            .iter()
            .find(|(a, _)| *a == Some(action))
            .map(|(_, r)| r.center())
            .unwrap_or_else(|| panic!("menu entry {action:?} is not laid out"))
    }
    /// Open the title-bar `menu` and click the entry for `action`.
    fn menu_click(&mut self, menu: Menu, action: MenuAction) {
        let t = self.menu_title(menu);
        self.click(t.x, t.y);
        assert_eq!(self.app.menu_open, Some(menu), "clicking the {menu:?} title opens its menu");
        let p = self.menu_item(action);
        self.click(p.x, p.y);
    }
}

/// X centre of the title-bar sidebar toggle on the 1280-px test window. macOS draws native
/// traffic lights on the left and has no custom window controls on the right, so the
/// toggle sits 132 px closer to the right edge than on Windows/Linux.
fn titlebar_toggle_x() -> f32 {
    let controls = if cfg!(target_os = "macos") { 0.0 } else { 3.0 * 44.0 };
    1280.0 - controls - 8.0 - 15.0
}

/// Centre of a Settings navigation row recorded by the grouped nav.
fn settings_nav_center(app: &NativeApp, page: SettingsPage) -> Pos2 {
    app.settings_nav_rects
        .iter()
        .find(|(p, _)| *p == page)
        .map(|(_, r)| r.center())
        .unwrap_or_else(|| panic!("settings nav row {page:?} missing (have {:?})", app.settings_nav_rects.iter().map(|(p, _)| *p).collect::<Vec<_>>()))
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "tea_native_ui_{tag}_{}_{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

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
    h.click(430.0, 150.0); // "+ New prompt" button in Settings → Prompts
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
    h.click(430.0, 150.0);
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
    assert_eq!(h.app.sources.presets.len(), 1, "plugins scope lists only the official plugin preset: {:?}", h.app.sources.presets);
    assert_eq!(h.app.sources.presets[0]["id"], "claude-plugins-official");
    assert_eq!(h.app.sources.presets[0]["scope"], "plugins");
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
    assert!(h.wait_for(300, |_a| root.join("plugins/demo-plug/plugin.json").is_file()), "repo plugin converts + installs: {:?}", h.app.plugins.error);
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
    h.app.skills.query.clear();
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
    h.click(srect2.center().x, srect2.center().y);
    h.text("pinned-query");
    assert_eq!(h.app.skills.query, "pinned-query", "typing after scrolling reaches the pinned search box");
    // Reset the Skills state for the remaining checks.
    h.app.skills.query.clear();
    h.app.skills.results.clear();
    h.step(vec![]);

    // Plugins view pins its toolbar too.
    h.app.left_view = LeftView::Plugins;
    h.app.plugins.query.clear();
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

/// Multi-tasking: switching chats / starting a new chat detaches the running sidecar
/// into the background registry instead of shutting it down. Records from background
/// pids never touch the active chat, background turn ends update the background state
/// and chat list, re-selecting a background chat re-attaches its existing sidecar, and
/// background exits only drop that registry entry.
#[test]
fn switching_chats_keeps_running_sidecars_alive_in_background() {
    use crate::app::{Pending, QueuedPrompt};
    use crate::rpc::{RpcHandle, UiMsg};
    use crate::state::{Connection, Item};
    use serde_json::json;

    // Deterministic: never let `start_session` resolve/spawn a real `te` binary here.
    std::env::set_var("TEA_BIN", "C:/definitely/missing/te.exe");
    let ws = temp_dir("multitask_ws");
    let ws_str = ws.to_string_lossy().to_string();

    let mut h = Headless::new(1280.0, 800.0);
    // Isolate from whatever config the shared process environment loaded (other tests
    // run in parallel): reset to a clean single-session state in our own workspace.
    h.app.background.clear();
    h.app.rpc = None;
    h.app.pending.clear();
    h.app.queued_prompts.clear();
    h.app.pending_prompt = None;
    h.app.pending_dispatch = None;
    h.app.connecting = false;
    h.app.awaiting_turn_start = false;
    h.app.state.reset_timeline();
    h.app.state.workspace = ws_str.clone();
    h.app.state.toasts.clear();
    h.app.settings.provider = "deepseek".into();
    h.app.settings.model.clear();
    h.step(vec![]);
    h.step(vec![]);

    // ---- chat A is active, connected and in the middle of a turn (pid 101) ----
    h.app.rpc = Some(RpcHandle { pid: 101, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.state.session_id = Some("ses_A".into());
    h.app.state.busy = true;
    h.app.awaiting_turn_start = true;
    h.app.state.items.push(Item::User { seq: 1, text: "long task".into(), ts: None, images: vec![] });
    h.app.queued_prompts.push(QueuedPrompt { text: "follow-up".into(), images: vec![] });
    h.app.pending_prompt = Some(QueuedPrompt { text: "startup prompt".into(), images: vec![] });
    h.app.pending_dispatch = Some(("bg task".into(), None));
    h.app.pending.insert("c-old".into(), Pending::GetState);

    // ---- switch to chat B: A's sidecar is detached (kept alive), never shut down ----
    h.app.start_session(Some("ses_B".into()), &h.ctx);
    assert!(h.app.rpc.is_none(), "the old sidecar no longer owns the active slot");
    let bg_a = h.app.background.get("ses_A").expect("chat A's sidecar is retained in the background registry");
    assert_eq!(bg_a.handle.pid, 101, "the same child process is kept alive (no shutdown / respawn)");
    assert!(bg_a.handle.stdin.is_none(), "detach never closes anything on the retained handle");
    assert!(bg_a.busy, "a running turn stays marked busy in the background");
    assert_eq!(bg_a.session_id.as_deref(), Some("ses_A"));
    assert_eq!(
        bg_a.queued_prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
        vec!["startup prompt", "follow-up"],
        "queued / pending prompts stay with the chat they were written for"
    );
    assert!(h.app.pending_prompt.is_none() && h.app.pending_dispatch.is_none(), "the next chat never inherits the old pending prompt / task dispatch");
    assert!(h.app.pending.is_empty(), "in-flight requests of the detached sidecar are dropped");
    assert!(!h.app.connecting, "starting B failed (missing te binary) without disturbing the background chat");
    assert!(h.app.state.session_id.is_none(), "the active view no longer shows chat A");
    assert!(h.app.state.items.is_empty(), "the active timeline was reset for chat B");
    assert!(h.app.background_busy("ses_A"), "the chat list can show A as still running");
    assert!(!h.app.background_busy("ses_B"));

    // ---- chat B is active (pid 202); records from A's pid must not reach it ----
    h.app.rpc = Some(RpcHandle { pid: 202, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.state.session_id = Some("ses_B".into());
    h.app.state.busy = true;
    h.app.handle_msg(UiMsg::RpcRecord { pid: 101, record: json!({"type": "stream_delta", "item_id": "a-stream", "kind": "text", "delta": "from A"}) }, &h.ctx);
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "approval_request", "id": "apr-1", "call_id": "c1", "tool": "shell", "action": "run", "resource": "rm -rf x", "rememberable": false}),
        },
        &h.ctx,
    );
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 2, "ts": "2026-12-28T00:00:00Z", "session_id": "ses_A", "type": "message/assistant", "data": {"blocks": [{"type": "text", "text": "A done"}]}}}),
        },
        &h.ctx,
    );
    assert!(h.app.state.stream.is_empty(), "background stream deltas never leak into the active chat");
    assert!(h.app.state.items.is_empty(), "background events never leak into the active timeline");
    assert!(h.app.state.pending_approvals.is_empty(), "background approval requests never pop up in the active chat");
    assert_eq!(h.app.background["ses_A"].pending_approvals.len(), 1, "the background approval request is stashed for when the user returns");
    // Active records still apply normally.
    h.app.handle_msg(UiMsg::RpcRecord { pid: 202, record: json!({"type": "stream_delta", "item_id": "b-stream", "kind": "text", "delta": "from B"}) }, &h.ctx);
    assert_eq!(h.app.state.stream.get("b-stream").map(|s| s.text.as_str()), Some("from B"), "records of the active pid still apply");

    // ---- background turn/ended: marks A idle, clears its approvals, refreshes the list ----
    // Let any CLI work started by the initial setup drain first so `sessions_error` is a
    // clean signal for the refresh triggered by the background turn end.
    std::thread::sleep(Duration::from_millis(60));
    h.step(vec![]);
    h.step(vec![]);
    h.app.sessions_error = None;
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 3, "ts": "2026-12-28T00:00:01Z", "session_id": "ses_A", "type": "turn/ended", "data": {"outcome": "finished"}}}),
        },
        &h.ctx,
    );
    let bg_a = &h.app.background["ses_A"];
    assert!(!bg_a.busy, "turn/ended marks the background chat idle");
    assert!(bg_a.pending_approvals.is_empty(), "approvals of the ended background turn are cleared");
    assert!(!h.app.background_busy("ses_A"));
    assert!(h.app.state.busy, "a background turn ending must not clear the active chat's busy state");
    assert_eq!(h.app.state.session_id.as_deref(), Some("ses_B"));
    assert_eq!(h.app.state.stream.get("b-stream").map(|s| s.text.as_str()), Some("from B"));
    assert_eq!(h.app.state.toasts.iter().filter(|t| t.text.contains("Sidecar exited")).count(), 0);
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(202));
    assert!(h.wait_for(300, |a| a.sessions_error.is_some()), "a background turn/ended refreshes the chat list (CLI fails here because TEA_BIN is missing)");

    // ---- early-exit outcome (cancelled) also marks idle; a new turn can start again ----
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 4, "ts": "2026-12-28T00:00:02Z", "session_id": "ses_A", "type": "turn/started", "data": {"input": "second"}}}),
        },
        &h.ctx,
    );
    assert!(h.app.background_busy("ses_A"), "turn/started marks the background chat busy again");
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 5, "ts": "2026-12-28T00:00:03Z", "session_id": "ses_A", "type": "turn/ended", "data": {"outcome": "cancelled"}}}),
        },
        &h.ctx,
    );
    assert!(!h.app.background_busy("ses_A"), "an early-exit turn/ended also marks the background chat idle");
    assert!(h.app.state.busy, "still no effect on the active chat");
    // Third turn running in the background with a pending approval, for the re-attach.
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 6, "ts": "2026-12-28T00:00:04Z", "session_id": "ses_A", "type": "turn/started", "data": {"input": "long task"}}}),
        },
        &h.ctx,
    );
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "approval_request", "id": "apr-2", "call_id": "c2", "tool": "shell", "action": "run", "resource": "cargo test", "rememberable": true}),
        },
        &h.ctx,
    );
    assert_eq!(h.app.background["ses_A"].pending_approvals.len(), 1);

    // ---- switch back to A: B is detached, A's existing sidecar (pid 101) is promoted ----
    h.app.start_session(Some("ses_A".into()), &h.ctx);
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(101), "selecting A re-attaches its existing sidecar (no duplicate spawn)");
    assert!(!h.app.background.contains_key("ses_A"), "A was promoted out of the background registry");
    let bg_b = h.app.background.get("ses_B").expect("the chat we just left stays alive in the background");
    assert_eq!(bg_b.handle.pid, 202, "chat B's sidecar is retained when switching away from it");
    assert_eq!(h.app.state.session_id.as_deref(), Some("ses_A"), "the active view is A again");
    assert_eq!(h.app.state.connection, Connection::Connected);
    assert!(h.app.connecting, "startup hydration requests are in flight for the promoted chat");
    assert_eq!(h.app.start_in_flight, 2);
    assert_eq!(
        h.app.queued_prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
        vec!["startup prompt", "follow-up"],
        "A's queued prompts are restored with it"
    );
    assert_eq!(h.app.state.pending_approvals.len(), 1, "the stashed approval card is shown again right away");
    assert_eq!(h.app.state.pending_approvals[0].id, "apr-2");
    assert!(h.app.background_busy("ses_B"), "B's running state is tracked while detached");

    // Simulate the sidecar answering the hydration requests (the fake handle has no stdin,
    // so the sends themselves failed; register the pending requests and feed the answers).
    h.app.pending.insert("gs".into(), Pending::GetState);
    h.app.pending.insert("ge".into(), Pending::GetEvents);
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({
                "type": "response", "id": "gs", "command": "get_state", "success": true,
                "data": {"session_id": "ses_A", "workspace": ws_str, "provider": "deepseek", "model": "m", "policy_mode": "workspace-write", "active_turn": true}
            }),
        },
        &h.ctx,
    );
    assert!(h.app.state.is_busy(), "get_state restores the running-turn busy state");
    assert_eq!(h.app.state.policy_mode, "workspace-write");
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({
                "type": "response", "id": "ge", "command": "get_events", "success": true,
                "data": {"events": [
                    {"seq": 10, "ts": "2026-12-28T00:00:00Z", "session_id": "ses_A", "type": "turn/started", "data": {"input": "long task"}},
                    {"seq": 11, "ts": "2026-12-28T00:00:01Z", "session_id": "ses_A", "type": "message/assistant", "data": {"blocks": [{"type": "text", "text": "working"}]}}
                ], "has_more": false}
            }),
        },
        &h.ctx,
    );
    assert!(!h.app.connecting, "both hydration responses complete the re-attach");
    assert_eq!(h.app.start_in_flight, 0);
    assert!(h.app.state.is_busy(), "the re-attached chat still shows its in-flight turn as busy");
    assert_eq!(h.app.history_events.len(), 2);
    assert!(matches!(h.app.state.items.first(), Some(Item::User { text, .. }) if text == "long task"), "history is rehydrated from the sidecar log");
    assert!(matches!(h.app.state.items.get(1), Some(Item::Assistant { text, .. }) if text == "working"));
    assert_eq!(h.app.state.pending_approvals.len(), 1, "the pending approval survives the get_events hydration");
    assert_eq!(h.app.state.pending_approvals[0].id, "apr-2");
    assert!(
        !h.app.state.toasts.iter().any(|t| t.text.contains("Session started")),
        "re-attaching a background chat does not show a 'Session started' toast: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );

    // Live records from the re-attached sidecar flow into the active chat again.
    h.app.handle_msg(
        UiMsg::RpcRecord { pid: 101, record: json!({"type": "stream_delta", "item_id": "a-live", "kind": "text", "delta": "still working"}) },
        &h.ctx,
    );
    assert_eq!(h.app.state.stream.get("a-live").map(|s| s.text.as_str()), Some("still working"));

    // Clicking the already-active chat while it runs is a no-op (never cancel / restart).
    let items_before = h.app.state.items.len();
    let queued_before = h.app.queued_prompts.len();
    h.app.start_session(Some("ses_A".into()), &h.ctx);
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(101), "the active sidecar stays attached");
    assert!(!h.app.expecting_exit, "clicking the active chat never requests a shutdown");
    assert_eq!(h.app.state.session_id.as_deref(), Some("ses_A"));
    assert_eq!(h.app.state.items.len(), items_before);
    assert_eq!(h.app.queued_prompts.len(), queued_before);
    assert!(!h.app.background.contains_key("ses_A"));
    assert!(h.app.background.contains_key("ses_B"));

    // The still-running turn finishes live on the active sidecar.
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 12, "ts": "2026-12-28T00:00:05Z", "session_id": "ses_A", "type": "turn/ended", "data": {"outcome": "finished"}}}),
        },
        &h.ctx,
    );
    assert!(!h.app.state.busy, "the live turn/ended finishes the active turn");
    assert_eq!(h.app.state.outcome.as_ref().and_then(|o| o.get("outcome")).and_then(|v| v.as_str()), Some("finished"));

    // ---- new_chat while a chat is running detaches it instead of cancelling it ----
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 13, "ts": "2026-12-28T00:00:06Z", "session_id": "ses_A", "type": "turn/started", "data": {"input": "another"}}}),
        },
        &h.ctx,
    );
    assert!(h.app.state.busy);
    h.app.new_chat();
    assert!(h.app.rpc.is_none(), "the new chat starts without an active sidecar");
    assert!(h.app.state.session_id.is_none());
    assert!(h.app.state.session.is_none());
    assert_eq!(h.app.state.connection, Connection::Disconnected);
    assert!(h.app.state.items.is_empty());
    assert!(h.app.queued_prompts.is_empty(), "queued prompts moved to the detached chat");
    assert_eq!(h.app.active_tab, "agent");
    let bg_a = h.app.background.get("ses_A").expect("new_chat keeps the previous chat alive in the background");
    assert_eq!(bg_a.handle.pid, 101, "the same sidecar handles chat A after new_chat");
    assert!(bg_a.busy, "the running turn of the detached chat is still marked busy");
    assert_eq!(bg_a.queued_prompts.len(), queued_before, "A's queued prompts travel with it into the background");
    assert_eq!(h.app.background.get("ses_B").map(|b| b.handle.pid), Some(202), "older background chats are untouched by new_chat");
    assert!(h.app.background_busy("ses_A"));

    // ---- Exit for a background pid only drops that entry; active Exit behavior is unchanged ----
    h.app.rpc = Some(RpcHandle { pid: 303, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.state.session_id = Some("ses_C".into());
    h.app.state.busy = true;
    h.app.awaiting_turn_start = true;
    h.app.pending.insert("c-9".into(), Pending::Other);
    h.app.state.toasts.clear();
    h.app.handle_msg(UiMsg::Exit { pid: 101, code: Some(1), success: false }, &h.ctx);
    assert!(!h.app.background.contains_key("ses_A"), "the exited background pid is removed from the registry");
    assert!(h.app.background.values().all(|b| b.handle.pid != 101));
    assert!(h.app.background.contains_key("ses_B"), "other background chats stay registered");
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(303), "the active sidecar is unaffected");
    assert_eq!(h.app.state.connection, Connection::Connected);
    assert!(h.app.state.busy && h.app.awaiting_turn_start);
    assert!(h.app.pending.contains_key("c-9"));
    assert!(!h.app.state.toasts.iter().any(|t| t.text.contains("Sidecar exited")), "a background exit does not toast on the active chat");

    h.app.handle_msg(UiMsg::Exit { pid: 303, code: Some(0), success: true }, &h.ctx);
    assert!(h.app.rpc.is_none(), "the active sidecar is dropped on its own Exit");
    assert!(h.app.pending.is_empty());
    assert_eq!(h.app.state.connection, Connection::Exited);
    assert!(!h.app.state.busy);
    assert!(!h.app.awaiting_turn_start);
    assert!(!h.app.connecting);
    assert!(!h.app.expecting_exit);
    assert!(h.app.background.contains_key("ses_B"), "an active exit leaves background conversations untouched");

    // ---- shutdown_rpc / stop_session close the active sidecar and every background handle ----
    h.app.rpc = Some(RpcHandle { pid: 404, stdin: None });
    h.app.shutdown_rpc();
    assert!(h.app.background.is_empty(), "shutdown_rpc (app exit path) closes every background handle");
    assert!(h.app.expecting_exit, "shutdown_rpc marks the active sidecar as exiting");
    h.app.stop_session();
    assert!(h.app.rpc.is_none());
    assert!(h.app.background.is_empty());

    // ---- a brand-new sidecar (no session id yet) is re-keyed once get_state answers ----
    h.app.state.session_id = None;
    h.app.rpc = Some(RpcHandle { pid: 505, stdin: None });
    h.app.new_chat();
    assert!(h.app.background.contains_key("pid:505"), "a brand-new chat without an id is kept under a provisional key");
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 505,
            record: json!({"type": "response", "id": "bg-probe", "command": "get_state", "success": true, "data": {"session_id": "ses_D", "workspace": ws_str}}),
        },
        &h.ctx,
    );
    assert!(!h.app.background.contains_key("pid:505"), "the provisional key is replaced once the session id is known");
    let bg_d = h.app.background.get("ses_D").expect("the sidecar is indexed by its real session id");
    assert_eq!(bg_d.handle.pid, 505);
    assert_eq!(bg_d.session_id.as_deref(), Some("ses_D"));
    // Its live events are now routed by pid to the background (not to the active state).
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 505,
            record: json!({"type": "event", "event": {"seq": 1, "ts": "2026-12-28T00:00:07Z", "session_id": "ses_D", "type": "turn/started", "data": {"input": "brand new"}}}),
        },
        &h.ctx,
    );
    assert!(h.app.background_busy("ses_D"));
    assert!(h.app.state.items.is_empty(), "events of the detached brand-new chat do not touch the blank active chat");
    h.app.handle_msg(UiMsg::Exit { pid: 505, code: Some(0), success: true }, &h.ctx);
    assert!(h.app.background.is_empty());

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
fn reasoning_effort_choices_use_catalog_and_fallback() {
    use crate::reasoning::{effort_choices_with_catalog, effort_label, parse_catalog_json, FALLBACK_LEVELS};
    let catalog = parse_catalog_json(
        r#"{"models":[
            {"slug":"deepseek/deepseek-v4.1-flash","supported_reasoning_levels":[{"effort":"low"},{"effort":"high"},{"effort":"max"}]},
            {"slug":"gpt-6.3-astra","supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"xhigh"},{"effort":"max"}]}
        ]}"#,
    );
    // A catalog model offers exactly Default, Off + its own levels (no medium for deepseek).
    let live = effort_choices_with_catalog("", "deepseek/deepseek-v4.1-flash[1m]", &catalog);
    assert_eq!(live, vec!["", "off", "low", "high", "max"]);
    let astra = effort_choices_with_catalog("", "gpt-6.3-astra", &catalog);
    assert_eq!(astra, vec!["", "off", "low", "medium", "high", "xhigh", "max"]);
    // A model absent from the catalog (deterministic, independent of the machine's
    // ~/.codex) falls back to the comprehensive list: Default, Off + FALLBACK_LEVELS.
    let fallback = effort_choices_with_catalog("", "unit-test-model-x", &catalog);
    let mut expected: Vec<String> = vec![String::new(), "off".into()];
    expected.extend(FALLBACK_LEVELS.iter().map(|s| s.to_string()));
    assert_eq!(fallback, expected);
    assert!(fallback.iter().any(|c| c == "xhigh") && fallback.iter().any(|c| c == "max") && fallback.iter().any(|c| c == "ultrahigh"));
    // A persisted level outside the catalog stays selectable at the end of the list.
    let custom = effort_choices_with_catalog("ultrahigh", "deepseek/deepseek-v4.1-flash", &catalog);
    assert_eq!(custom, vec!["", "off", "low", "high", "max", "ultrahigh"]);
    // Labels are the English lowercase effort tokens regardless of UI language.
    for level in ["minimal", "xhigh", "max", "ultra", "ultrahigh"] {
        let label = effort_label(level);
        assert_eq!(label, level, "label for {level} is the raw English token");
    }
    assert_eq!(effort_label("tier2"), "tier2");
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

/// The dedicated full-sidebar Chats view lists sessions with active/outcome styling and
/// opens the same session context menu (more button + right-click); its New chat action
/// starts a fresh chat without leaving the view.
#[test]
fn chats_view_lists_sessions_and_opens_session_menu() {
    let cfg = temp_dir("chats_cfg");
    let ws = temp_dir("chats_ws");

    let mut h = Headless::new(1280.0, 800.0);
    // Do not touch process-global env (other tests run in parallel and own TEA_CONFIG_DIR):
    // point this app instance at its own temp config dir instead.
    h.app.cfg_dir = cfg.clone();
    h.app.sidebar_open = true;
    h.app.side_w = 240.0;
    h.app.root_path = Some(ws.clone());
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.sessions = vec![
        serde_json::json!({
            "session": "ses_alpha",
            "first_prompt": "First chat title",
            "created_at": "2026-12-29T09:15:00Z",
            "last_outcome": "finished",
            "last_seq": 42,
        }),
        serde_json::json!({
            "session": "ses_beta",
            "first_prompt": "Second chat",
            "created_at": "2026-12-29T08:05:00Z",
            "last_outcome": "cancelled",
            "last_seq": 7,
        }),
    ];
    h.app.sessions_error = None;
    h.app.left_view = LeftView::Chats;
    h.step(vec![]);
    h.step(vec![]);

    let new_rect = h.app.chats_new_rect.expect("Chats view shows the New chat action");
    let list_rect = h.app.chats_list_rect.expect("Chats view shows the session list");
    assert!(new_rect.height() >= 30.0, "New chat action is a full-height button: {new_rect:?}");
    assert!(new_rect.bottom() <= list_rect.top(), "New chat sits above the session list: {new_rect:?} {list_rect:?}");
    assert!(list_rect.height() > 500.0, "the session list occupies the full sidebar height: {list_rect:?}");

    // The per-row "..." button opens the session context menu for that row.
    let more_rect = h.app.chats_more_rects.iter().find(|(id, _)| id == "ses_alpha").map(|(_, r)| *r).expect("ses_alpha row actions button");
    h.click(more_rect.center().x, more_rect.center().y);
    let menu = h.app.session_menu.as_ref().expect("the row actions button opens the session menu");
    assert_eq!(menu.id, "ses_alpha");
    assert_eq!(menu.last_seq, 42);
    h.app.session_menu = None;
    h.step(vec![]);

    // Right-clicking a row opens the same context menu at the pointer.
    let row_beta = h.app.chats_row_rects.iter().find(|(id, _)| id == "ses_beta").map(|(_, r)| *r).expect("ses_beta row rect");
    let p = pos2(row_beta.left() + 30.0, row_beta.center().y);
    h.step(vec![Event::PointerMoved(p)]);
    h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE }]);
    h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: false, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    let menu = h.app.session_menu.as_ref().expect("right-clicking a chat row opens the session menu");
    assert_eq!(menu.id, "ses_beta");
    assert_eq!(menu.last_seq, 7);
    h.app.session_menu = None;
    h.step(vec![]);

    // New chat resets to the agent tab and keeps the Chats manager visible.
    h.app.active_tab = "file:README.md".into();
    h.step(vec![]);
    let new_rect = h.app.chats_new_rect.expect("New chat rect");
    h.click(new_rect.center().x, new_rect.center().y);
    assert_eq!(h.app.active_tab, "agent", "New chat returns focus to the chat tab");
    assert_eq!(h.app.left_view, LeftView::Chats, "New chat keeps the Chats view open");
    h.step(vec![]);
    assert!(h.app.chats_list_rect.is_some(), "the session list stays visible after New chat");

    h.app.stop_session();
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn agents_view_lists_agents_detail_and_new_form_keep_chat_state_isolated() {
    use crate::agents::{AgentMsg, NEW_AGENT_KEY};
    use tea_agents::types::*;

    let mut h = Headless::new(1280.0, 800.0);
    let ws = temp_dir("agents-ws");
    h.app.root_path = Some(ws.clone());
    h.app.composer_text = "chat draft stays".into();
    let before_queued = h.app.queued_prompts.len();

    let claude = AgentSummary {
        key: "claude:cc1".into(),
        provider: Provider::Claude,
        native_id: "cc1".into(),
        title: "Claude worker".into(),
        preview: "fix the bug".into(),
        workspace: Some(ws.to_string_lossy().to_string()),
        status: AgentStatus::Working,
        live: true,
        managed: true,
        source: "background".into(),
        capabilities: Capabilities {
            follow_up: true,
            steer: true,
            steer_interrupts: true,
            interrupt: true,
            stop: true,
            fork: true,
            fork_required: false,
            same_session: true,
        },
        updated_at: Some(tea_agents::util::now_secs()),
        ..Default::default()
    };
    let codex = AgentSummary {
        key: "codex:cx1".into(),
        provider: Provider::Codex,
        native_id: "cx1".into(),
        title: "Codex reviewer".into(),
        preview: "review the diff".into(),
        workspace: Some(ws.to_string_lossy().to_string()),
        status: AgentStatus::Idle,
        live: true,
        managed: true,
        source: "app-server".into(),
        capabilities: Capabilities {
            follow_up: true,
            steer: true,
            steer_interrupts: false,
            interrupt: true,
            stop: true,
            fork: true,
            fork_required: false,
            same_session: true,
        },
        updated_at: Some(tea_agents::util::now_secs()),
        ..Default::default()
    };
    h.step(vec![]);
    h.app.handle_agents_msg(AgentMsg::Snapshot(HubSnapshot {
        agents: vec![claude, codex],
        approvals: vec![],
        directives: vec![],
        warnings: vec![],
        conflicts: vec![],
    }));
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    h.step(vec![]);
    h.step(vec![]);

    assert_eq!(h.app.left_view, LeftView::Agents);
    assert_eq!(h.app.agents.agents.len(), 2);
    assert!(h.app.agents.new_rect.is_some(), "New agent button is laid out");
    assert_eq!(h.app.agents.row_rects.len(), 2, "both agents are listed: {:?}", h.app.agents.row_rects.iter().map(|(k, _)| k).collect::<Vec<_>>());
    assert!(h.app.agent_cmd_log.iter().any(|c| matches!(c, tea_agents::types::HubCommand::Refresh)), "opening the view asks the hub to refresh");

    // Click the Claude row -> detail loads through the bridge command log.
    let row = h.app.agents.row_rects.iter().find(|(k, _)| k == "claude:cc1").expect("Claude row rect").1;
    h.click(row.center().x, row.center().y);
    assert_eq!(h.app.agents.selected.as_deref(), Some("claude:cc1"));
    assert!(
        h.app.agent_cmd_log.iter().any(|c| matches!(c, tea_agents::types::HubCommand::LoadTimeline { key } if key == "claude:cc1")),
        "selecting an agent loads its timeline"
    );

    let tl = AgentTimeline {
        key: "claude:cc1".into(),
        events: vec![
            AgentEvent::new("e1", AgentEventKind::User, "Please fix the build"),
            AgentEvent::new("e2", AgentEventKind::Assistant, "Working on it."),
            AgentEvent::new("e3", AgentEventKind::ToolCall, "cargo test").with_title("Shell"),
        ],
        total_events: 3,
        truncated: false,
        updated_at: tea_agents::util::now_secs(),
        turn_open: true,
    };
    h.app.handle_agents_msg(AgentMsg::Timeline(tl));
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.agents.detail_rect.is_some(), "detail paints in the main column");
    assert!(h.app.agents.composer_rect.is_some(), "composer is laid out");

    // Send through the Agents composer; the chat draft and queue are untouched.
    *h.app.agents.draft_mut("claude:cc1") = "Check the parser tests too".into();
    h.step(vec![]);
    let send = h.app.agents.send_rect.expect("Send button rect");
    h.click(send.center().x, send.center().y);
    assert!(
        h.app.agent_cmd_log.iter().any(
            |c| matches!(c, tea_agents::types::HubCommand::Send { key, text, force: false } if key == "claude:cc1" && text == "Check the parser tests too")
        ),
        "Send dispatches a hub command: {:?}",
        h.app.agent_cmd_log
    );
    assert!(h.app.agents.draft("claude:cc1").is_empty(), "agent draft clears after sending");
    assert_eq!(h.app.composer_text, "chat draft stays", "the active chat draft is not touched");
    assert_eq!(h.app.queued_prompts.len(), before_queued);

    // Steer now button appears for a busy Claude background session and uses force=true.
    h.step(vec![]);
    *h.app.agents.draft_mut("claude:cc1") = "Interrupt and do this instead".into();
    h.step(vec![]);
    let steer = h.app.agents.steer_rect.expect("Steer now button rect for busy Claude");
    h.click(steer.center().x, steer.center().y);
    assert!(
        h.app.agent_cmd_log.iter().any(
            |c| matches!(c, tea_agents::types::HubCommand::Send { key, text, force: true } if key == "claude:cc1" && text == "Interrupt and do this instead")
        ),
        "Steer now forces the send: {:?}",
        h.app.agent_cmd_log
    );

    // Stop button dispatches Stop for the selected agent.
    let stop = h.app.agents.stop_rect.expect("Stop button rect");
    h.click(stop.center().x, stop.center().y);
    assert!(h.app.agent_cmd_log.iter().any(|c| matches!(c, tea_agents::types::HubCommand::Stop { key } if key == "claude:cc1")));

    // Back returns to the chat with the draft intact.
    let back = h.app.agents.back_rect.expect("Back button rect");
    h.click(back.center().x, back.center().y);
    assert!(h.app.agents.selected.is_none());
    assert_eq!(h.app.composer_text, "chat draft stays");
    h.step(vec![]);

    // New agent form: launch dispatches Spawn with the current workspace and prompt.
    let new_rect = h.app.agents.new_rect.expect("New agent rect");
    h.click(new_rect.center().x, new_rect.center().y);
    assert_eq!(h.app.agents.selected.as_deref(), Some(NEW_AGENT_KEY));
    h.step(vec![]);
    assert!(h.app.agents.launch_rect.is_some(), "New agent form paints a Launch button");
    h.app.agents.new_agent.prompt = "Audit the repo".into();
    h.step(vec![]);
    let launch = h.app.agents.launch_rect.expect("Launch rect");
    h.click(launch.center().x, launch.center().y);
    assert!(
        h.app
            .agent_cmd_log
            .iter()
            .any(|c| matches!(c, tea_agents::types::HubCommand::Spawn { provider: Provider::Claude, prompt, .. } if prompt == "Audit the repo")),
        "Launch dispatches Spawn: {:?}",
        h.app.agent_cmd_log
    );
    assert_eq!(h.app.composer_text, "chat draft stays");

    // ACP tab: choose an ACP catalog agent and launch through the same Spawn command.
    assert_eq!(h.app.agents.provider_tab_rects.len(), 3, "Claude, Codex and ACP tabs are laid out");
    let acp_tab = h.app.agents.provider_tab_rects.iter().find(|(p, _)| *p == Provider::Acp).expect("ACP tab rect").1;
    h.click(acp_tab.center().x, acp_tab.center().y);
    assert_eq!(h.app.agents.new_agent.provider, Provider::Acp);
    h.step(vec![]);
    assert!(!h.app.agents.new_agent.agent_id.is_empty(), "an ACP catalog agent is preselected");
    h.app.agents.new_agent.prompt = "Review with ACP".into();
    h.step(vec![]);
    let launch = h.app.agents.launch_rect.expect("ACP Launch rect");
    h.click(launch.center().x, launch.center().y);
    assert!(
        h.app.agent_cmd_log.iter().any(|c| matches!(c, tea_agents::types::HubCommand::Spawn { provider: Provider::Acp, agent_id: Some(id), prompt, .. } if prompt == "Review with ACP" && !id.is_empty())),
        "ACP Launch dispatches Spawn with a catalog agent id: {:?}",
        h.app.agent_cmd_log
    );

    let _ = std::fs::remove_dir_all(&ws);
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

/// The "working / thinking" indicator (Agents timeline busy row, chat busy row and the
/// streaming bubble before answer text arrives) is a compact three-dot pulse — smaller
/// than the old 28 px `egui::Spinner` arc — whose brightness wave travels left → right and
/// schedules its own follow-up frames (~30 fps) so the animation runs without external
/// repaint plumbing. This test drives the widget helper directly; the real Agents/chat
/// paths are covered by `working_indicator_paints_in_agents_timeline_and_chat_busy_row`.
#[test]
fn working_indicator_paints_three_pulsing_dots_left_to_right() {
    use eframe::egui::{Color32, Shape, ViewportId};
    let ctx = egui::Context::default();
    let paint = |time: f64| {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(240.0, 80.0))), time: Some(time), ..Default::default() };
        let out = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                crate::ui::working::dots(ui, Color32::WHITE);
            });
        });
        // Filter to small filled circles so unrelated shapes from the panel can never be
        // mistaken for pulse dots (and future egui panel chrome is ignored).
        let dots: Vec<(Pos2, f32, Color32)> = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Circle(c) if c.fill.a() > 0 && c.radius < 2.8 => Some((c.center, c.radius, c.fill)),
                _ => None,
            })
            .collect();
        let delay = out.viewport_output.get(&ViewportId::ROOT).map(|v| v.repaint_delay).unwrap_or(Duration::MAX);
        (dots, delay)
    };

    // Warm-up frame: the very first frame on a fresh context always requests an immediate
    // repaint (font atlas / texture upload), which would mask the widget's own request.
    let _ = paint(0.0);
    let (dots, delay) = paint(0.0);
    assert_eq!(dots.len(), 3, "the busy indicator is exactly three dots: {dots:?}");
    assert!(dots.windows(2).all(|w| w[0].0.x < w[1].0.x), "dots sit left to right: {dots:?}");
    assert!(dots.iter().all(|(_, r, _)| *r <= 3.0), "dots stay far smaller than the old 28 px spinner arc: {dots:?}");
    assert!(dots[0].2.a() > dots[1].2.a() && dots[1].2.a() > dots[2].2.a(), "at t=0 the bright end of the wave is the left dot: {dots:?}");
    // ~30 fps: egui subtracts the predicted frame time (~16.7 ms) from the requested delay,
    // so the backend must still see ~33 ms — non-zero (not the old every-frame request) and
    // bounded (not a sluggish once-a-second tick).
    assert!((Duration::from_millis(25)..=Duration::from_millis(40)).contains(&delay), "the pulse asks for a ~30 fps follow-up frame: {delay:?}");

    let (middle, _) = paint(crate::ui::working::dot_peak_time(1));
    assert!(middle[1].2.a() > middle[0].2.a() && middle[1].2.a() > middle[2].2.a(), "the wave reaches the middle dot next: {middle:?}");
    let (right, _) = paint(crate::ui::working::dot_peak_time(2));
    assert!(right[2].2.a() > right[0].2.a() && right[2].2.a() > right[1].2.a(), "the wave finishes on the right dot: {right:?}");
}

/// Real UI paths: the Agents detail timeline paints the three-dot pulse in its working row
/// (only while the agent is Working), the chat timeline busy row adds the same three dots,
/// and a reasoning-only streaming bubble shows the pulse below its Reasoning header.
#[test]
fn working_indicator_paints_in_agents_timeline_and_chat_busy_row() {
    use crate::agents::AgentMsg;
    use crate::state::{Item, StreamBuf};
    use tea_agents::types::*;

    // --- Agents detail: idle shows no pulse, Working shows three dots inside the detail ---
    let mut h = Headless::new(1280.0, 800.0);
    let ws = temp_dir("working-agents");
    h.app.root_path = Some(ws.clone());
    let agent = AgentSummary {
        key: "claude:work1".into(),
        provider: Provider::Claude,
        native_id: "work1".into(),
        title: "Busy worker".into(),
        workspace: Some(ws.to_string_lossy().to_string()),
        status: AgentStatus::Idle,
        live: true,
        managed: true,
        source: "background".into(),
        capabilities: Capabilities { follow_up: true, interrupt: true, stop: true, ..Default::default() },
        updated_at: Some(tea_agents::util::now_secs()),
        ..Default::default()
    };
    let snapshot = |status: AgentStatus| HubSnapshot {
        agents: vec![AgentSummary { status, ..agent.clone() }],
        approvals: vec![],
        directives: vec![],
        warnings: vec![],
        conflicts: vec![],
    };
    h.app.handle_agents_msg(AgentMsg::Snapshot(snapshot(AgentStatus::Idle)));
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    h.step(vec![]);
    h.step(vec![]);
    let row = h.app.agents.row_rects.iter().find(|(k, _)| k == &agent.key).expect("agent row rect").1;
    h.click(row.center().x, row.center().y);
    h.app.handle_agents_msg(AgentMsg::Timeline(AgentTimeline {
        key: agent.key.clone(),
        events: vec![AgentEvent::new("e1", AgentEventKind::User, "Do the thing")],
        total_events: 1,
        truncated: false,
        updated_at: tea_agents::util::now_secs(),
        turn_open: false,
    }));
    h.step(vec![]);
    h.step(vec![]);
    let detail = h.app.agents.detail_rect.expect("agent detail rect");
    let inside = |dots: Vec<(Pos2, f32, eframe::egui::Color32)>| -> Vec<(Pos2, f32, eframe::egui::Color32)> {
        dots.into_iter().filter(|(p, _, _)| detail.contains(*p)).collect()
    };
    assert!(inside(h.pulse_dots()).is_empty(), "an idle agent's timeline shows no working pulse");

    h.app.handle_agents_msg(AgentMsg::Snapshot(snapshot(AgentStatus::Working)));
    h.step(vec![]);
    h.step(vec![]);
    let detail = h.app.agents.detail_rect.expect("agent detail rect");
    let busy_dots: Vec<(Pos2, f32, eframe::egui::Color32)> = h.pulse_dots().into_iter().filter(|(p, _, _)| detail.contains(*p)).collect();
    assert_eq!(busy_dots.len(), 3, "the Agents timeline working row paints three pulse dots inside the detail: {busy_dots:?}");
    let mut xs: Vec<(f32, f32)> = busy_dots.iter().map(|(p, _, _)| (p.x, p.y)).collect();
    xs.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert!(xs.windows(2).all(|w| (w[1].0 - w[0].0 - 6.8).abs() < 0.01 && (w[1].1 - w[0].1).abs() < 0.01), "dots sit in one row, left to right: {xs:?}");
    let _ = ws;

    // --- Chat busy row: a non-empty timeline paints three additional pulse dots ---
    let mut c = Headless::new(1280.0, 800.0);
    c.app.set_active_tab("agent");
    c.app.state.items.push(Item::User { seq: 1, text: "hello".into(), ts: None, images: vec![] });
    c.step(vec![]);
    let before = c.pulse_dots();
    c.app.state.busy = true;
    c.app.state.step = 2;
    c.step(vec![]);
    c.step(vec![]);
    let after = c.pulse_dots();
    let added: Vec<_> = after.iter().filter(|d| !before.iter().any(|b| (b.0 - d.0).length() < 0.5)).copied().collect();
    assert_eq!(added.len(), 3, "the chat busy row adds exactly three pulse dots: after={after:?} before={before:?}");
    let mut xs: Vec<(f32, f32)> = added.iter().map(|(p, _, _)| (p.x, p.y)).collect();
    xs.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert!(xs.windows(2).all(|w| (w[1].0 - w[0].0 - 6.8).abs() < 0.01 && (w[1].1 - w[0].1).abs() < 0.01), "busy-row dots sit in one row: {xs:?}");

    // --- Reasoning-only stream: the bubble shows the pulse below its Reasoning header ---
    c.app.state.busy = false;
    c.app.state.step = 0;
    c.step(vec![]);
    let idle = c.pulse_dots();
    c.app.state.stream.insert("s1".into(), StreamBuf { text: String::new(), reasoning: "still thinking".into() });
    c.step(vec![]);
    c.step(vec![]);
    let streamed = c.pulse_dots();
    let bubble: Vec<_> = streamed.iter().filter(|d| !idle.iter().any(|b| (b.0 - d.0).length() < 0.5)).copied().collect();
    assert_eq!(bubble.len(), 3, "a reasoning-only streaming bubble shows three pulse dots: streamed={streamed:?} idle={idle:?}");

    let _ = std::fs::remove_dir_all(&ws);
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
fn team_view_activity_bar_placement_loads_board_and_runs_actions() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = temp_dir("team-cfg");
    std::env::set_var("TEA_CONFIG_DIR", &cfg);
    let mut h = Headless::new(1280.0, 800.0);
    let dir = temp_dir("team-board");
    let board = tea_team::Board::open(&dir).unwrap();
    // Seed a member, a task claimed by it, a comment and a direct message to the user
    // through the same tool surface the desktop UI calls.
    let created = tea_team::tools::call_tool(
        &board,
        "user",
        "team_task_create",
        &serde_json::json!({"title": "Ship the Team board", "description": "Native desktop view", "priority": "high", "tags": ["ui"]}),
    )
    .unwrap();
    assert_eq!(created["task"]["id"], "T-1");
    tea_team::tools::call_tool(&board, "claude:abc", "team_join", &serde_json::json!({"name": "Claude worker", "vendor": "claude"})).unwrap();
    tea_team::tools::call_tool(&board, "claude:abc", "team_task_update", &serde_json::json!({"id": "T-1", "rev": 1, "claim": true, "status": "in_progress"}))
        .unwrap();
    tea_team::tools::call_tool(&board, "claude:abc", "team_task_comment", &serde_json::json!({"id": "T-1", "text": "Working on it"})).unwrap();
    tea_team::tools::call_tool(&board, "claude:abc", "team_message_send", &serde_json::json!({"to": "user", "text": "Started on T-1"})).unwrap();

    h.app.team_dir_override = Some(dir.clone());
    h.app.settings.team_view_placement = "activity_bar".into();
    assert!(h.app.team_in_activity_bar());

    // Activity rail: Team is the 9th icon (index 8) and opens the Team view.
    let rail_x = 4.0 + (crate::ui::sidebar::RAIL_W - 8.0) / 2.0;
    let rail_cy = |i: usize| crate::ui::TITLEBAR_H + 6.0 + 6.0 + 17.0 + i as f32 * 40.0;
    h.step(vec![]);
    h.click(rail_x, rail_cy(8));
    assert_eq!(h.app.left_view, LeftView::Team, "the Team rail icon opens the Team view");
    assert!(h.wait_for(200, |a| a.team.loaded.is_some() && !a.team.loading), "team snapshot loads: {:?}", h.app.team.error);
    let state = h.app.team.loaded.clone().expect("snapshot");
    assert_eq!(state.tasks.len(), 1);
    assert_eq!(state.members.len(), 1);
    assert!(h.app.team.error.is_none(), "{:?}", h.app.team.error);
    assert_eq!(h.app.team.open_task_count(), 1);
    assert_eq!(h.app.team.user_unread(), 1, "the direct message to the user is unread");
    assert_eq!(h.app.team.unread_from("claude:abc"), 1);
    h.step(vec![]);
    h.step(vec![]);

    // Member detail card (member selected, no task selected).
    h.app.team.selected_member = Some("claude:abc".into());
    h.step(vec![]);
    h.step(vec![]);
    // Task detail panel side-by-side with the board on a 1280px window.
    h.app.team.selected_member = None;
    h.app.team.selected_task = Some("T-1".into());
    h.step(vec![]);
    h.step(vec![]);
    // Narrow window: the detail panel takes the full main column (stacked layout).
    h.screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
    h.step(vec![]);
    h.step(vec![]);
    h.screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
    h.step(vec![]);
    h.step(vec![]);

    // Comment via the worker: the comment count grows and no error is reported.
    h.app.team_act(&h.ctx, "team_task_comment", serde_json::json!({"id": "T-1", "text": "Looks good"}));
    assert!(
        h.wait_for(200, |a| { a.team.loaded.as_ref().and_then(|s| s.tasks.get("T-1")).map(|t| t.comments.len() == 2).unwrap_or(false) && !a.team.loading }),
        "comment mutation re-snapshots: {:?}",
        h.app.team.error
    );
    assert!(h.app.team.error.is_none(), "{:?}", h.app.team.error);
    h.step(vec![]);

    // Complete with a result (rev 2 → 3).
    h.app.team_act(&h.ctx, "team_task_update", serde_json::json!({"id": "T-1", "rev": 2, "status": "done", "result": "shipped"}));
    assert!(
        h.wait_for(200, |a| {
            a.team.loaded.as_ref().and_then(|s| s.tasks.get("T-1")).map(|t| t.status == tea_team::TaskStatus::Done && t.rev == 3).unwrap_or(false)
                && !a.team.loading
        }),
        "complete mutation applied: {:?}",
        h.app.team.error
    );
    assert_eq!(h.app.team.loaded.as_ref().unwrap().tasks["T-1"].result.as_deref(), Some("shipped"));
    assert!(h.app.team.error.is_none());
    h.step(vec![]);

    // Stale revision: the tool error surfaces and the board is re-snapshotted at the current rev.
    h.app.team_act(&h.ctx, "team_task_update", serde_json::json!({"id": "T-1", "rev": 1, "status": "review"}));
    assert!(h.wait_for(200, |a| a.team.error.is_some() && !a.team.loading), "rev conflict surfaces");
    let err = h.app.team.error.clone().unwrap_or_default();
    assert!(err.contains("revision conflict"), "{err}");
    let task = h.app.team.loaded.as_ref().unwrap().tasks["T-1"].clone();
    assert_eq!(task.status, tea_team::TaskStatus::Done, "snapshot refreshed despite the tool error");
    assert_eq!(task.rev, 3);
    h.step(vec![]);
    h.step(vec![]);

    // Mark read advances the user's cursor past all messages.
    let last_seq = h.app.team.loaded.as_ref().unwrap().last_seq;
    h.app.team_act(&h.ctx, "team_read", serde_json::json!({"last_seq": last_seq}));
    assert!(h.wait_for(200, |a| a.team.error.is_none() && !a.team.loading && a.team.user_unread() == 0), "mark read clears unread: {:?}", h.app.team.error);
    assert!(h.app.team.loaded.as_ref().unwrap().read_cursors.get("user").copied().unwrap_or(0) >= last_seq);

    // Inline new-task form → create a second task through the worker.
    h.app.team.selected_task = None;
    h.app.team.new_task_open = true;
    h.step(vec![]);
    h.step(vec![]);
    h.app.team_act(&h.ctx, "team_task_create", serde_json::json!({"title": "Second task", "description": "from the form", "priority": "low"}));
    assert!(
        h.wait_for(200, |a| a.team.loaded.as_ref().map(|s| s.tasks.len() == 2).unwrap_or(false) && !a.team.loading),
        "new task appears: {:?}",
        h.app.team.error
    );
    assert!(h.app.team.loaded.as_ref().unwrap().tasks.values().any(|t| t.title == "Second task" && t.priority == "low"));
    assert!(h.app.team.error.is_none(), "{:?}", h.app.team.error);
    h.app.team.new_task_open = false;
    h.step(vec![]);

    // Broadcast message through the worker.
    let before = h.app.team.loaded.as_ref().unwrap().messages.len();
    h.app.team_act(&h.ctx, "team_message_send", serde_json::json!({"text": "Team broadcast"}));
    assert!(
        h.wait_for(200, |a| a.team.loaded.as_ref().map(|s| s.messages.len() == before + 1).unwrap_or(false) && !a.team.loading),
        "message send re-snapshots"
    );
    let last = h.app.team.loaded.as_ref().unwrap().messages.last().cloned().unwrap();
    assert_eq!(last.from, "user");
    assert!(last.to.is_none(), "broadcast has no recipient");
    h.step(vec![]);
    h.step(vec![]);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&cfg);
    std::env::remove_var("TEA_CONFIG_DIR");
}

#[test]
fn team_view_agents_tab_placement_falls_back_and_renders_settings() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = temp_dir("team-tab-cfg");
    std::env::set_var("TEA_CONFIG_DIR", &cfg);
    let mut h = Headless::new(1280.0, 800.0);
    let dir = temp_dir("team-tab-board");
    h.app.team_dir_override = Some(dir.clone());

    // Default placement is the activity bar.
    assert_eq!(h.app.settings.team_view_placement, "activity_bar");
    assert!(h.app.team_in_activity_bar());

    // Switch to the Agents tab placement: persisted, and selecting the Team view falls back
    // to the Agents view with its Team tab selected.
    h.app.set_team_placement("agents_tab");
    assert_eq!(h.app.settings.team_view_placement, "agents_tab");
    assert!(h.app.team_in_agents_tab());
    let saved = std::fs::read_to_string(cfg.join(crate::settings::UI_CONFIG_FILE)).unwrap();
    assert!(saved.contains("\"team_view_placement\": \"agents_tab\""), "{saved}");
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Team, &h.ctx);
    assert_eq!(h.app.left_view, LeftView::Agents, "Team view falls back to the Agents view in agents_tab placement");
    assert!(h.app.team_tab, "the Team tab is selected");
    assert!(h.wait_for(200, |a| a.team.loaded.is_some() && !a.team.loading), "team tab loads the board: {:?}", h.app.team.error);
    let empty = h.app.team.loaded.clone().unwrap();
    assert!(empty.tasks.is_empty());
    h.step(vec![]);
    h.step(vec![]);
    // Empty state + inline new-task form render without panicking.
    h.app.team.new_task_open = true;
    h.step(vec![]);
    h.step(vec![]);
    h.app.team.new_task_title = "First task".into();
    h.step(vec![]);
    h.app.team.new_task_open = false;

    // The Team tab creates a task through the same shared component.
    h.app.team_act(&h.ctx, "team_task_create", serde_json::json!({"title": "First task", "description": "", "priority": "normal"}));
    assert!(
        h.wait_for(200, |a| a.team.loaded.as_ref().map(|s| s.tasks.len() == 1).unwrap_or(false) && !a.team.loading),
        "create from the Team tab: {:?}",
        h.app.team.error
    );
    assert!(h.app.team.error.is_none(), "{:?}", h.app.team.error);
    h.app.team.selected_task = Some("T-1".into());
    h.step(vec![]);
    h.step(vec![]);
    h.app.team.selected_task = None;
    h.app.team.selected_member = Some("nobody".into()); // missing member shows the fallback card
    h.step(vec![]);
    h.app.team.selected_member = None;
    h.step(vec![]);

    // Switching back to the Agents tab keeps the Agents view; the Team tab is hidden.
    h.app.set_team_tab(false, &h.ctx);
    assert!(!h.app.team_tab);
    h.step(vec![]);
    h.step(vec![]);

    // Settings → Agent & session renders the placement control (both options).
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::AgentSession;
    h.step(vec![]);
    h.step(vec![]);
    h.app.settings_open = false;

    // activity_bar → agents_tab while the Team rail view is active moves to the Team tab.
    h.app.set_team_placement("activity_bar");
    assert!(h.app.team_in_activity_bar());
    assert!(!h.app.team_tab);
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Team, &h.ctx);
    assert_eq!(h.app.left_view, LeftView::Team);
    assert!(h.wait_for(200, |a| a.team.loaded.is_some() && !a.team.loading));
    h.step(vec![]);
    h.step(vec![]);
    h.app.set_team_placement("agents_tab");
    assert_eq!(h.app.left_view, LeftView::Agents);
    assert!(h.app.team_tab);
    h.step(vec![]);
    h.step(vec![]);

    // Unknown placement values normalize to the activity bar.
    h.app.set_team_placement("sideways");
    assert_eq!(h.app.settings.team_view_placement, "activity_bar");
    assert!(!h.app.team_tab);

    // Removing the selected task from the board drops the stale selection on snapshot.
    let mut snap = h.app.team.loaded.clone().unwrap();
    snap.tasks.clear();
    h.app.team.selected_task = Some("T-1".into());
    h.app.set_team_snapshot(snap);
    assert!(h.app.team.selected_task.is_none(), "a vanished task clears the selection");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&cfg);
    std::env::remove_var("TEA_CONFIG_DIR");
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
    app.save_cua_config(&toggled).unwrap();
    assert_eq!(app.load_cua_config(), toggled);

    // Revoke removes one grant (case-insensitively) and persists the rest.
    let mut revoked = toggled.clone();
    assert!(tea_config::cua::revoke_app(&mut revoked, "c:\\apps\\demo.exe"));
    app.save_cua_config(&revoked).unwrap();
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

/// Recursively find the first painted text shape whose galley contains `needle` and return
/// its screen rect (used to drag-select real chat text in the headless selection tests).
fn find_text_rect(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<Rect> {
    fn walk(shape: &egui::Shape, needle: &str, out: &mut Option<Rect>) {
        match shape {
            egui::Shape::Text(ts) if out.is_none() && ts.galley.text().contains(needle) => {
                *out = Some(Rect::from_min_size(ts.pos, ts.galley.size()));
            }
            egui::Shape::Vec(parts) => {
                for part in parts {
                    walk(part, needle, out);
                }
            }
            _ => {}
        }
    }
    let mut out = None;
    for clipped in shapes {
        walk(&clipped.shape, needle, &mut out);
    }
    out
}

/// Drag-select the painted assistant text containing `needle` in the chat timeline and
/// return the selection pill's two action rects.
fn select_chat_text(h: &mut Headless, needle: &str) -> (Rect, Rect, Rect) {
    let rect = find_text_rect(&h.shapes, needle).unwrap_or_else(|| panic!("painted chat text {needle:?} not found"));
    h.drag_steps(pos2(rect.left() + 1.0, rect.center().y), pos2(rect.right() - 1.0, rect.center().y), 5);
    let pill = h.app.selection_pill_rect.expect("selection pill is shown after selecting text");
    let quote = h.app.selection_pill_quote.expect("quote button rect");
    let side = h.app.selection_pill_side.expect("side question button rect");
    (pill, quote, side)
}

#[test]
fn selection_pill_quotes_text_and_opens_side_question() {
    use crate::state::{Connection, Item};
    let mut h = Headless::new(1280.0, 800.0);
    h.app.set_active_tab("agent");
    h.app.state.items.clear();
    h.app.state.items.push(Item::Assistant {
        seq: 1,
        text: "zebra phrase for selection".into(),
        reasoning: String::new(),
        usage: None,
        stop_reason: None,
        elapsed_ms: 0,
    });
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.selection_pill_rect.is_none(), "no pill without a text selection");

    // ---- "引用": the pill appears after the drag release and the click must not be
    // swallowed by the selection module's press-clears-selection rule. ----
    let (pill, quote_btn, side_btn) = select_chat_text(&mut h, "zebra phrase");
    assert!(pill.width() > 40.0 && pill.height() >= 24.0, "pill laid out: {pill:?}");
    assert!(pill.contains_rect(quote_btn) && pill.contains_rect(side_btn), "both actions sit inside the pill: {pill:?}");
    assert!(!quote_btn.intersects(side_btn), "the two actions do not overlap");
    h.click(quote_btn.center().x, quote_btn.center().y);
    let quoted = h.app.state.composer_quote.clone().expect("Quote puts the selection into the composer quote");
    assert!(quoted.contains("zebra phrase"), "quote holds the selected text: {quoted:?}");
    assert!(h.app.selection_pill_rect.is_none(), "pill disappears after the action");
    assert!(crate::selection::selection_info(&h.ctx).is_none(), "the selection is cleared after the action");

    // The composer quote card renders above the input and can be removed with its ×
    // without touching the typed draft.
    h.app.composer_text = "my take".into();
    h.step(vec![]);
    h.step(vec![]);
    let qr = h.app.composer_quote_rect.expect("composer quote card drawn");
    assert!(qr.width() > 120.0 && qr.height() >= 24.0, "quote card laid out: {qr:?}");
    let xr = h.app.composer_quote_remove_rect.expect("remove × rect");
    assert!(qr.contains(xr.center()));

    // Sending with a pending quote prefixes the markdown blockquote and clears the quote.
    h.app.settings.provider = "deepseek".into();
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = true; // idle+connected would need a real sidecar; queueing is enough
    assert!(h.app.send_prompt(h.app.composer_text.clone(), &h.ctx), "send with a quote is accepted");
    assert_eq!(h.app.queued_prompts.len(), 1);
    let sent = h.app.queued_prompts[0].text.clone();
    assert_eq!(sent, format!("> {quoted}\n\nmy take"), "quote lines are prefixed with `> ` before the draft");
    assert_eq!(h.app.queued_prompts[0].command()["text"], serde_json::json!(sent), "the prompt command carries the quoted text");
    assert!(h.app.state.composer_quote.is_none(), "the quote is consumed by the send");
    h.app.queued_prompts.clear();
    // A quote alone (empty draft) is sent as the blockquote only.
    h.app.state.composer_quote = Some("quoted alone".into());
    assert!(h.app.send_prompt(String::new(), &h.ctx), "a quote without draft text is sendable");
    assert_eq!(h.app.queued_prompts[0].text, "> quoted alone");
    assert!(h.app.state.composer_quote.is_none());
    h.app.queued_prompts.clear();
    // A rejected send keeps the pending quote for the next attempt.
    h.app.settings.provider.clear();
    h.app.state.composer_quote = Some("keep me".into());
    assert!(!h.app.send_prompt("draft".into(), &h.ctx), "no provider rejects the send");
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("keep me"), "rejected sends keep the quote");
    h.app.state.composer_quote = None;
    h.app.state.busy = false;
    h.app.state.connection = Connection::Disconnected;
    h.app.state.toasts.clear();
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.composer_quote_rect.is_none(), "no quote card after the quote was sent/cleared");

    // ---- "旁问": opens the side panel with the selected text pre-quoted in its input. ----
    let (_, _, side_btn) = select_chat_text(&mut h, "zebra phrase");
    h.click(side_btn.center().x, side_btn.center().y);
    assert!(h.app.side_chat.open, "Side question opens the side panel");
    assert!(h.app.side_chat.draft.starts_with("> "), "selected text is pre-quoted in the side input: {:?}", h.app.side_chat.draft);
    assert!(h.app.side_chat.draft.contains("zebra phrase"), "the selection text is preserved: {:?}", h.app.side_chat.draft);
    assert!(h.app.selection_pill_rect.is_none(), "pill disappears after opening the side panel");
    h.step(vec![]);
    h.step(vec![]);
    let side_rect = h.app.side_chat_rect.expect("side panel laid out after opening");
    assert!(side_rect.right() <= 1280.5 && side_rect.width() >= 200.0, "panel docks on the right: {side_rect:?}");
    assert!(h.app.side_chat_input_rect.is_some(), "side input laid out");
    assert!(h.app.side_chat_send_rect.is_some(), "side send button laid out");
}

#[test]
fn composer_quote_card_grows_with_quote_and_enter_sends_quote_alone() {
    use crate::state::Connection;
    let mut h = Headless::new(1280.0, 800.0);
    h.app.set_active_tab("agent");
    h.app.sidebar_open = true;
    h.app.side_w = 240.0;
    h.app.settings.composer_h = None;
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.composer_quote_rect.is_none(), "no quote card without a pending quote");
    h.app.quote_to_composer("first quoted line\nsecond quoted line", &h.ctx);
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("first quoted line\nsecond quoted line"));
    assert!(h.app.composer_focus && h.app.composer_cursor_end, "the composer is focused and the caret moved to the end");
    h.step(vec![]);
    h.step(vec![]);
    let qr = h.app.composer_quote_rect.expect("quote card drawn above the composer input");
    assert!(qr.width() > 200.0 && qr.height() >= 24.0, "quote card laid out: {qr:?}");
    assert!(qr.bottom() <= 800.0 - 34.0, "quote card sits inside the composer card above the toolbar: {qr:?}");
    let xr = h.app.composer_quote_remove_rect.expect("remove button rect");
    assert!(qr.contains(xr.center()));
    // Clicking × clears the quote (and keeps the draft untouched).
    h.app.composer_text = "draft reply".into();
    h.click(xr.center().x, xr.center().y);
    assert!(h.app.state.composer_quote.is_none(), "remove × clears the pending quote");
    assert_eq!(h.app.composer_text, "draft reply", "the typed draft is untouched");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.composer_quote_rect.is_none(), "quote card disappears after removal");

    // A new quote replaces an existing one; long selections are capped at a char boundary.
    h.app.quote_to_composer("old", &h.ctx);
    h.app.quote_to_composer("new quote", &h.ctx);
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("new quote"));
    let huge = "ab".repeat(5000);
    h.app.quote_to_composer(&huge, &h.ctx);
    assert_eq!(h.app.state.composer_quote.as_ref().map(|q| q.chars().count()), Some(crate::state::MAX_QUOTE_CHARS));
    h.app.state.composer_quote = None;
    h.step(vec![]);

    // Pending quote + empty draft: Enter in the focused composer sends the quote alone.
    h.app.settings.provider = "deepseek".into();
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = true;
    h.app.state.composer_quote = Some("quoted line".into());
    h.app.composer_text.clear();
    h.app.composer_focus = true;
    h.step(vec![]);
    h.step(vec![]);
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(h.app.queued_prompts.len(), 1, "Enter sends the pending quote with an empty draft");
    assert_eq!(h.app.queued_prompts[0].text, "> quoted line");
    assert!(h.app.state.composer_quote.is_none(), "the quote clears after sending");
    h.app.queued_prompts.clear();
    h.app.state.busy = false;
    h.app.state.connection = Connection::Disconnected;
    h.app.settings.provider.clear();
}

#[test]
fn side_question_panel_streams_cancels_quotes_and_resets() {
    use crate::app::side_question_command;
    use crate::rpc::UiMsg;
    use serde_json::json;

    let mut h = Headless::new(1280.0, 800.0);
    // ---- command shape ----
    let cmd = side_question_command("side_q_1", "why?");
    assert_eq!(cmd["type"], "side_question");
    assert_eq!(cmd["id"], "side_q_1");
    assert_eq!(cmd["text"], "why?");

    // ---- open with a quote: blockquote block at the top of the side input ----
    h.app.open_side_question(Some("selected line 1\nselected line 2"), &h.ctx);
    assert!(h.app.side_chat.open);
    assert_eq!(h.app.side_chat.draft, "> selected line 1\n> selected line 2\n\n");
    // A second quote replaces the leading quote block but keeps the typed question.
    h.app.side_chat.draft.push_str("explain this");
    h.app.open_side_question(Some("new quote"), &h.ctx);
    assert_eq!(h.app.side_chat.draft, "> new quote\n\nexplain this");
    h.step(vec![]);
    h.step(vec![]);
    let panel = h.app.side_chat_rect.expect("panel drawn while open");
    assert!(panel.width() >= 200.0, "panel laid out: {panel:?}");
    let send_btn = h.app.side_chat_send_rect.expect("send button rect");
    assert!(panel.contains(send_btn.center()), "send button sits inside the panel");

    // ---- sending without a connected sidecar marks the message with an error ----
    h.app.rpc = None;
    h.click(send_btn.center().x, send_btn.center().y);
    assert_eq!(h.app.side_chat.messages.len(), 1, "the question is recorded as a message");
    assert_eq!(h.app.side_chat.messages[0].question, "> new quote\n\nexplain this");
    assert!(h.app.side_chat.messages[0].error.is_some(), "no rpc is reported on the message");
    assert!(!h.app.side_chat.messages[0].streaming);
    assert!(!h.app.side_chat.streaming);
    assert!(h.app.side_chat.pending_id.is_none());
    assert!(h.app.side_chat.draft.is_empty(), "the draft is cleared on send");
    h.step(vec![]);
    // Send with an empty draft does nothing.
    let send_btn = h.app.side_chat_send_rect.expect("send button rect");
    h.click(send_btn.center().x, send_btn.center().y);
    assert_eq!(h.app.side_chat.messages.len(), 1, "an empty draft is not sent");

    // ---- reset (清空) clears the conversation and keeps the panel open ----
    let reset_btn = h.app.side_chat_reset_rect.expect("reset button rect");
    h.click(reset_btn.center().x, reset_btn.center().y);
    assert!(h.app.side_chat.messages.is_empty(), "reset clears the side conversation");
    assert!(h.app.side_chat.open, "reset keeps the panel open");
    h.step(vec![]);
    h.step(vec![]);

    // ---- streaming: deltas through the real record path, then cancel + final response ----
    h.app.side_chat.draft = "what changed?".into();
    let id = h.app.queue_side_question().expect("question registered");
    assert_eq!(id, "side_q_2", "ids increment per app as side_q_<n>");
    assert!(h.app.side_chat.streaming);
    assert_eq!(h.app.side_chat.pending_id.as_deref(), Some("side_q_2"));
    assert!(h.app.side_chat.messages[0].streaming);
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_stop_rect.is_some(), "Stop is shown while streaming");
    assert!(h.app.side_chat_quote_rects.is_empty(), "no quote button while streaming");
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "text", "delta": "It "}})),
        &h.ctx,
    );
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "text", "delta": "changed."}})),
        &h.ctx,
    );
    assert_eq!(h.app.side_chat.messages[0].answer, "It changed.");
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "reasoning", "delta": "hmm"}})),
        &h.ctx,
    );
    assert_eq!(h.app.side_chat.messages[0].reasoning, "hmm");
    h.step(vec![]);
    h.step(vec![]);
    // Clicking Stop sends the cancel command; the final response resolves it as cancelled.
    let stop_btn = h.app.side_chat_stop_rect.expect("stop button rect");
    h.app.rpc = Some(crate::rpc::RpcHandle { pid: 0, stdin: None });
    h.click(stop_btn.center().x, stop_btn.center().y);
    assert!(h.app.side_chat.streaming, "the panel stays streaming until the server answers");
    h.app.rpc = None;
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question", "success": true, "id": "side_q_2", "data": {"answer": "It changed (final).", "cancelled": true}})),
        &h.ctx,
    );
    assert_eq!(h.app.side_chat.messages[0].answer, "It changed (final).", "the final answer is authoritative");
    assert!(h.app.side_chat.messages[0].cancelled, "cancelled flag from the response is stored");
    assert!(!h.app.side_chat.messages[0].streaming);
    assert!(!h.app.side_chat.streaming);
    assert!(h.app.side_chat.pending_id.is_none());
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_stop_rect.is_none(), "Stop disappears once resolved");

    // The completed answer shows a "Quote to composer" button that fills the main composer.
    let (qi, quote_rect) = h.app.side_chat_quote_rects.first().copied().expect("quote button for the completed answer");
    assert_eq!(qi, 0);
    h.click(quote_rect.center().x, quote_rect.center().y);
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("It changed (final)."), "quote button puts the answer in the main composer");

    // ---- error response: stored on the message, never toasted in the main chat ----
    let toasts_before = h.app.state.toasts.len();
    h.app.state.composer_quote = None;
    h.app.side_chat.draft = "fail please".into();
    let id = h.app.queue_side_question().expect("second question");
    assert_eq!(id, "side_q_3");
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question", "success": false, "id": "side_q_3", "error": "upstream exploded"})),
        &h.ctx,
    );
    assert_eq!(h.app.side_chat.messages.len(), 2);
    assert_eq!(h.app.side_chat.messages[1].error.as_deref(), Some("upstream exploded"));
    assert!(!h.app.side_chat.streaming);
    assert!(h.app.side_chat.pending_id.is_none());
    assert_eq!(h.app.state.toasts.len(), toasts_before, "side-question failures never toast in the main chat");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_stop_rect.is_none());
    assert_eq!(h.app.side_chat_quote_rects.len(), 1, "failed answers get no quote button");

    // ---- close × hides the panel but keeps the conversation; reopening keeps the draft ----
    let close_btn = h.app.side_chat_close_rect.expect("close button rect");
    h.click(close_btn.center().x, close_btn.center().y);
    assert!(!h.app.side_chat.open, "close × hides the panel");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_rect.is_none(), "closed panel stops drawing");
    assert!(h.app.side_chat_send_rect.is_none());
    assert_eq!(h.app.side_chat.messages.len(), 2, "closing keeps the conversation for reopening");
    h.app.side_chat.draft = "kept draft".into();
    h.app.open_side_question(None, &h.ctx);
    assert!(h.app.side_chat.open);
    assert_eq!(h.app.side_chat.draft, "kept draft", "opening without a quote keeps the draft");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_rect.is_some());

    // ---- session switch / new chat hides the panel and drops its conversation ----
    h.app.new_chat();
    assert!(!h.app.side_chat.open, "new chat hides the side panel");
    assert!(h.app.side_chat.messages.is_empty());
    assert!(h.app.side_chat.draft.is_empty());
    assert!(h.app.side_chat.pending_id.is_none());
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_rect.is_none(), "panel is gone after a new chat");
}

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
    h.app.pending.insert("c11".into(), Pending::ChangeRevert { path: "src/a.rs".into() });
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

#[test]
fn context_popup_draws_session_usage_ring_and_legend() {
    use crate::state::Usage;
    let cfg = temp_dir("ctx_usage_cfg");
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = cfg.clone();
    h.app.ctx_anchor = Some(Rect::from_min_size(pos2(600.0, 720.0), vec2(120.0, 28.0)));
    h.app.ctx_popup = true;
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.ctx_popup, "ctx popup stays open without clicks");
    let base = h.app.ctx_popup_rect.expect("ctx popup laid out");
    assert!(base.width() > 300.0, "popup keeps its width: {base:?}");

    // Session totals > 0 add the ring + legend even before a context snapshot exists.
    h.app.state.context = None;
    h.app.state.usage = Usage { input: 12_000, output: 3_000, cache_read: 36_000, cache_write: 4_000, requests: 5 };
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.ctx_popup, "ctx popup still open with usage");
    let with_usage = h.app.ctx_popup_rect.expect("ctx popup laid out with session usage");
    assert!(with_usage.height() > base.height() + 40.0, "session ring block grows the popup: base={base:?} usage={with_usage:?}");
    assert!(with_usage.bottom() <= base.bottom() + 1.0, "the popup stays anchored by its bottom edge");

    // Ring + legend and the context category table render together.
    h.app.state.context = Some(serde_json::json!({
        "reported_input_tokens": 50_000,
        "estimated": {"system": 2_000.0, "rules": 1_000.0, "memory": 0.0, "skills": 500.0, "tools_builtin": 1_500.0, "tools_mcp": 0.0, "messages": 8_000.0, "total": 13_000.0}
    }));
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.ctx_popup, "ctx popup renders with usage + context categories");
    let with_ctx = h.app.ctx_popup_rect.expect("ctx popup rect with context");
    assert!(with_ctx.height() > with_usage.height(), "context categories add below the usage block");

    // Zero usage renders no session block (the popup shrinks back).
    h.app.state.usage = Usage::default();
    h.step(vec![]);
    h.step(vec![]);
    let no_usage = h.app.ctx_popup_rect.expect("ctx popup rect without usage");
    assert!(no_usage.height() < with_ctx.height());

    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn agents_view_bus_peers_add_operation_line_and_attention_status() {
    use crate::agents::{AgentMsg, BusPeerView};
    use tea_agents::types::{AgentStatus, AgentSummary, Capabilities, HubSnapshot, Provider};
    let mut h = Headless::new(1280.0, 800.0);
    let ws = temp_dir("agents_bus_ws");
    let agent = AgentSummary {
        key: "claude:cc1".into(),
        provider: Provider::Claude,
        native_id: "cc1".into(),
        title: "Claude worker".into(),
        workspace: Some(ws.to_string_lossy().to_string()),
        status: AgentStatus::Working,
        live: true,
        managed: true,
        source: "background".into(),
        capabilities: Capabilities { follow_up: true, steer: true, interrupt: true, stop: true, ..Default::default() },
        ..Default::default()
    };
    h.app.handle_agents_msg(AgentMsg::Snapshot(HubSnapshot {
        agents: vec![agent],
        approvals: vec![],
        directives: vec![],
        warnings: vec![],
        conflicts: vec![],
    }));
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    h.step(vec![]);
    let plain_row = h.app.agents.row_rects.iter().find(|(k, _)| k == "claude:cc1").expect("agent row").1;
    assert!((plain_row.height() - 66.0).abs() < 0.5, "without bus state rows keep their 66px height");

    h.app.handle_agents_msg(AgentMsg::BusPeers(vec![BusPeerView {
        peer: "claude:cc1".into(),
        status: "waiting_approval".into(),
        operation: Some(("bash".into(), "cargo test".into())),
        progress: Some((2, 5, None)),
        current_task: Some("Fix the parser".into()),
    }]));
    h.step(vec![]);
    h.step(vec![]);
    let bus_row = h.app.agents.row_rects.iter().find(|(k, _)| k == "claude:cc1").expect("agent row with bus").1;
    assert!(bus_row.height() > plain_row.height(), "bus operation line makes room under the name: {bus_row:?}");
    assert!(h.app.agents.bus_peers.contains_key("claude:cc1"));

    // Selecting the row draws the detail header bus line (operation + progress + task).
    h.click(bus_row.center().x, bus_row.center().y);
    assert_eq!(h.app.agents.selected.as_deref(), Some("claude:cc1"));
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.agents.detail_rect.is_some());
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn session_phase_and_ui_snapshot_cover_lifecycle_states() {
    use crate::app::{ChatDock, CmdPaletteState, QueuedPrompt};
    use crate::rpc::RpcHandle;
    use crate::state::{Connection, PendingQuestion};
    use serde_json::json;

    let cfg = temp_dir("phase_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());

    // Fresh app: no RPC handle, no start in flight → idle, with the default chrome.
    assert_eq!(h.app.session_phase(), "idle");
    let s = h.app.ui_snapshot();
    assert_eq!(s["session_phase"], "idle");
    assert_eq!(s["connection"], "disconnected");
    assert_eq!(s["awaiting_turn_start"], false);
    assert_eq!(s["busy"], false);
    assert_eq!(s["queued_prompts"], 0);
    assert_eq!(s["pending_approvals"], 0);
    assert_eq!(s["pending_questions"], 0);
    assert_eq!(s["start_error"], false);
    assert_eq!(s["sidebar_open"], true);
    assert_eq!(s["chat_dock"], "main");
    assert_eq!(s["left_view"], "skills");
    assert_eq!(s["active_tab"], "agent");
    assert_eq!(s["dialog"], serde_json::Value::Null);
    assert_eq!(s["settings_open"], false);
    assert_eq!(s["cmd_palette"], false);
    assert_eq!(s["search_open"], false);
    assert_eq!(s["agents_selected"], serde_json::Value::Null);

    // starting: the connecting flag or in-flight start steps take priority.
    h.app.connecting = true;
    assert_eq!(h.app.session_phase(), "starting");
    assert_eq!(h.app.ui_snapshot()["session_phase"], "starting");
    h.app.connecting = false;
    h.app.start_in_flight = 2;
    assert_eq!(h.app.session_phase(), "starting");
    h.app.start_in_flight = 0;

    // failed: no RPC handle + a recorded start error (outranks exited / idle).
    h.app.start_error = "boom".into();
    assert_eq!(h.app.session_phase(), "failed");
    let s = h.app.ui_snapshot();
    assert_eq!(s["session_phase"], "failed");
    assert_eq!(s["start_error"], true);

    // exited: no RPC handle, no start error, Connection::Exited.
    h.app.start_error.clear();
    h.app.state.connection = Connection::Exited;
    assert_eq!(h.app.session_phase(), "exited");
    let s = h.app.ui_snapshot();
    assert_eq!(s["connection"], "exited");
    assert_eq!(s["session_phase"], "exited");

    // idle again once the connection is merely disconnected.
    h.app.state.connection = Connection::Disconnected;
    assert_eq!(h.app.session_phase(), "idle");

    // A live (fake) RPC handle makes the session ready.
    h.app.rpc = Some(RpcHandle { pid: 4242, stdin: None });
    h.app.state.connection = Connection::Connected;
    assert_eq!(h.app.session_phase(), "ready");
    let s = h.app.ui_snapshot();
    assert_eq!(s["connection"], "connected");
    assert_eq!(s["session_phase"], "ready");

    h.app.state.busy = true;
    assert_eq!(h.app.session_phase(), "running");
    assert_eq!(h.app.ui_snapshot()["busy"], true);
    h.app.state.busy = false;

    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(std::time::Instant::now());
    assert_eq!(h.app.session_phase(), "turn_pending");
    assert_eq!(h.app.ui_snapshot()["awaiting_turn_start"], true);
    h.app.clear_awaiting_turn_start();
    assert_eq!(h.app.session_phase(), "ready");

    h.app.state.pending_questions.push(PendingQuestion {
        id: "q1".into(),
        question: "Pick one?".into(),
        options: vec![],
        multi_select: false,
        mode: "blocking".into(),
        timeout_secs: None,
    });
    assert_eq!(h.app.session_phase(), "waiting_input");
    assert_eq!(h.app.ui_snapshot()["pending_questions"], 1);

    h.app.state.apply_record(&json!({
        "type": "approval_request", "id": "apr-1", "call_id": "c1", "tool": "shell",
        "action": "run", "resource": "cargo test", "rememberable": false
    }));
    // Approval beats input in the documented priority order.
    assert_eq!(h.app.session_phase(), "waiting_approval");
    let s = h.app.ui_snapshot();
    assert_eq!(s["pending_approvals"], 1);
    assert_eq!(s["pending_questions"], 1);
    h.app.state.pending_approvals.clear();
    h.app.state.pending_questions.clear();
    assert_eq!(h.app.session_phase(), "ready");

    h.app.queued_prompts.push(QueuedPrompt { text: "later".into(), images: vec![] });
    assert_eq!(h.app.ui_snapshot()["queued_prompts"], 1);
    h.app.queued_prompts.clear();

    // UI chrome fields surface through the snapshot.
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Files, &h.ctx);
    h.app.set_chat_dock(ChatDock::Float, &h.ctx);
    h.app.set_sidebar_open(false, &h.ctx);
    h.app.active_tab = "file:src/lib.rs".into();
    h.app.dialog = Some(Dialog::Trust);
    h.app.settings_open = true;
    h.app.cmd_palette = Some(CmdPaletteState::default());
    h.app.search.query = "hello".into();
    h.app.search.hide_dropdown = false;
    h.app.search.focused = true;
    h.app.agents.selected = Some("claude:cc1".into());
    let s = h.app.ui_snapshot();
    assert_eq!(s["sidebar_open"], false);
    assert_eq!(s["chat_dock"], "float");
    assert_eq!(s["left_view"], "files");
    assert_eq!(s["active_tab"], "file:src/lib.rs");
    assert_eq!(s["dialog"], json!(Dialog::Trust.title_key()));
    assert_eq!(s["settings_open"], true);
    assert_eq!(s["cmd_palette"], true);
    assert_eq!(s["search_open"], true);
    assert_eq!(s["agents_selected"], "claude:cc1");
    // A dismissed dropdown is not "open" even while the query text remains in the box.
    h.app.search.hide_dropdown = true;
    h.app.search.focused = false;
    assert_eq!(h.app.ui_snapshot()["search_open"], false);

    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn send_prompt_without_rpc_keeps_draft_attachments_and_quote() {
    use crate::images::PendingImage;
    use crate::rpc::RpcHandle;
    use crate::state::Connection;

    let cfg = temp_dir("send_fail_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.settings.provider = "deepseek".into();
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = false;
    h.app.rpc = None;
    h.app.pending.clear();
    h.app.composer_history.clear();
    h.app.queued_prompts.clear();
    h.app.state.composer_quote = Some("quoted context".into());
    h.app.pending_images.push(PendingImage { path: "shot.png".into(), media_type: "image/png".into(), width: 2, height: 2 });
    h.app.state.toasts.clear();

    // No RPC handle: rpc_request fails (and toasts), so the send is rejected.
    assert!(!h.app.send_prompt("hello".into(), &h.ctx), "a prompt that never reached a sidecar is not accepted");
    assert_eq!(h.app.pending_images.len(), 1, "attachments stay in the composer when the send fails");
    assert_eq!(h.app.pending_images[0].path, "shot.png");
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("quoted context"), "the quote is only consumed by an accepted send");
    assert!(h.app.composer_history.is_empty(), "a failed send is not remembered for recall");
    assert!(!h.app.awaiting_turn_start, "a failed send never arms the awaiting-turn-start latch");
    assert!(h.app.queued_prompts.is_empty(), "a failed send is not queued");
    assert!(h.app.pending.is_empty(), "a failed send registers no pending RPC request");
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "error"),
        "the failure is surfaced: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );

    // Write failure (handle with closed stdin) behaves identically.
    h.app.rpc = Some(RpcHandle { pid: 7, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.state.toasts.clear();
    assert!(!h.app.send_prompt("second".into(), &h.ctx), "a failed RPC write rejects the prompt");
    assert_eq!(h.app.pending_images.len(), 1);
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("quoted context"));
    assert!(h.app.composer_history.is_empty());
    assert!(!h.app.awaiting_turn_start);
    assert!(h.app.queued_prompts.is_empty());
    assert!(h.app.pending.is_empty());
    assert!(h.app.state.toasts.iter().any(|t| t.level == "error"));

    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn awaiting_turn_start_times_out_and_esc_cancels_pending_start() {
    use crate::rpc::RpcHandle;
    use crate::state::Connection;
    use std::time::{Duration, Instant};

    let cfg = temp_dir("awaiting_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.settings.provider = "deepseek".into();
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = false;
    h.app.rpc = Some(RpcHandle { pid: 77, stdin: None });
    h.app.state.toasts.clear();
    h.app.composer_history.clear();

    // Inside the 30 s grace period the latch stays armed.
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now() - Duration::from_secs(29));
    assert_eq!(h.app.session_phase(), "turn_pending");
    h.app.pump();
    assert!(h.app.awaiting_turn_start, "29 s is still inside the grace period");
    assert!(h.app.awaiting_since.is_some());
    assert_eq!(h.app.awaiting_turn_start_remaining().map(|d| d.as_secs() < 30), Some(true));

    // A latch armed without a clock (e.g. a direct test assignment) starts its clock lazily.
    h.app.clear_awaiting_turn_start();
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = None;
    h.app.pump();
    assert!(h.app.awaiting_turn_start);
    assert!(h.app.awaiting_since.is_some(), "the timeout clock is initialised on the first pump");

    // Past the grace period the latch is released with a warning toast.
    h.app.awaiting_since = Some(Instant::now() - Duration::from_secs(31));
    h.app.state.toasts.clear();
    h.app.pump();
    assert!(!h.app.awaiting_turn_start, "the timeout releases the soft busy latch");
    assert!(h.app.awaiting_since.is_none(), "the timeout clears its clock with the latch");
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "warn" && !t.text.is_empty()),
        "the timeout warns the user: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    assert_eq!(h.app.session_phase(), "ready");
    // Composer/queue are usable again: the next send is attempted directly and rejected
    // by the dead fake handle instead of being queued behind the stale latch.
    assert!(!h.app.send_prompt("after timeout".into(), &h.ctx));
    assert!(h.app.queued_prompts.is_empty(), "the timed-out latch no longer forces messages into the queue");
    assert!(!h.app.awaiting_turn_start);

    // Esc cancels a pending start: Cancel is sent to the sidecar, the latch clears and
    // the queue is drained.
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now());
    h.app.state.toasts.clear();
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.app.awaiting_turn_start, "Esc clears the awaiting-turn-start latch");
    assert!(h.app.awaiting_since.is_none(), "Esc clears the timeout clock with the latch");
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "error"),
        "Esc attempts Cancel on the fake handle (write fails and toasts): {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );

    // Without an RPC handle Esc clears the latch locally without a spurious cancel toast.
    h.app.rpc = None;
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now());
    h.app.state.toasts.clear();
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.app.awaiting_turn_start);
    assert!(h.app.awaiting_since.is_none());
    assert!(!h.app.state.toasts.iter().any(|t| t.level == "error"), "no RPC handle: Esc does not toast a cancel failure");

    // Even with `busy` also set, Esc releases the pending-start latch.
    h.app.state.busy = true;
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now());
    h.app.state.toasts.clear();
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.app.awaiting_turn_start);
    assert!(h.app.awaiting_since.is_none());
    h.app.state.busy = false;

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

#[test]
fn start_failures_clear_armed_prompts_and_approval_latch() {
    use crate::app::{BackgroundSession, Pending, QueuedPrompt};
    use crate::rpc::{RpcHandle, UiMsg};
    use crate::state::Connection;
    use std::time::Instant;

    let cfg = temp_dir("start_fail_cfg");
    let ws = temp_dir("start_fail_ws");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    let ws_str = ws.to_string_lossy().to_string();
    h.app.state.workspace = ws_str.clone();
    h.app.state.connection = Connection::Disconnected;
    h.app.rpc = None;
    h.app.connecting = false;

    // ---- resolve_start failure (unknown profile): armed prompt/dispatch are dropped ----
    h.app.settings.provider = "profile:missing-profile".into();
    h.app.pending_prompt = Some(QueuedPrompt { text: "armed".into(), images: vec![] });
    h.app.pending_dispatch = Some(("task".into(), None));
    h.app.approval_busy = true;
    h.app.approval_feedback = "draft feedback".into();
    h.app.clear_awaiting_turn_start();
    h.app.start_error.clear();
    h.app.start_session(None, &h.ctx);
    assert!(h.app.pending_prompt.is_none(), "resolve_start failure drops the armed prompt");
    assert!(h.app.pending_dispatch.is_none(), "resolve_start failure drops the armed task dispatch");
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty(), "spawn_session_now resets the approval latch and feedback");
    assert!(!h.app.connecting);
    assert!(!h.app.start_error.is_empty());
    assert_eq!(h.app.session_phase(), "failed");
    assert_eq!(h.app.ui_snapshot()["start_error"], true);

    // ---- provider empty branch keeps clearing them too (and resets approval state) ----
    h.app.settings.provider = String::new();
    h.app.pending_prompt = Some(QueuedPrompt { text: "armed2".into(), images: vec![] });
    h.app.pending_dispatch = Some(("task2".into(), None));
    h.app.approval_busy = true;
    h.app.approval_feedback = "fb2".into();
    h.app.start_session(None, &h.ctx);
    assert!(h.app.pending_prompt.is_none() && h.app.pending_dispatch.is_none());
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty());
    assert!(!h.app.start_error.is_empty());
    assert_eq!(h.app.session_phase(), "failed");

    // ---- spawn failure (workspace is a file, not a directory) drops them as well ----
    let not_a_dir = ws.join("not_a_dir.txt");
    std::fs::write(&not_a_dir, "x").unwrap();
    h.app.state.workspace = not_a_dir.to_string_lossy().to_string();
    h.app.settings.provider = "deepseek".into();
    h.app.pending_prompt = Some(QueuedPrompt { text: "armed3".into(), images: vec![] });
    h.app.pending_dispatch = Some(("task3".into(), None));
    h.app.approval_busy = true;
    h.app.approval_feedback = "fb3".into();
    h.app.start_session(None, &h.ctx);
    assert!(h.app.pending_prompt.is_none(), "spawn failure drops the armed prompt");
    assert!(h.app.pending_dispatch.is_none(), "spawn failure drops the armed task dispatch");
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty());
    assert!(!h.app.connecting);
    assert!(!h.app.start_error.is_empty());
    assert_eq!(h.app.session_phase(), "failed");

    // ---- UiMsg::Exit for the active sidecar clears every latch ----
    h.app.state.workspace = ws_str.clone();
    h.app.start_error.clear();
    h.app.rpc = Some(RpcHandle { pid: 909, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.connecting = true;
    h.app.start_in_flight = 2;
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now());
    h.app.approval_busy = true;
    h.app.approval_feedback = "fb4".into();
    h.app.pending_prompt = Some(QueuedPrompt { text: "armed4".into(), images: vec![] });
    h.app.pending_dispatch = Some(("task4".into(), None));
    h.app.pending.insert("c1".into(), Pending::Other);
    h.app.handle_msg(UiMsg::Exit { pid: 909, code: Some(1), success: false }, &h.ctx);
    assert!(h.app.rpc.is_none());
    assert!(!h.app.awaiting_turn_start && h.app.awaiting_since.is_none(), "Exit clears the awaiting-turn-start latch and clock");
    assert!(h.app.pending_prompt.is_none() && h.app.pending_dispatch.is_none(), "Exit drops armed prompts so they cannot fire into the next session");
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty(), "Exit resets the approval latch and feedback");
    assert_eq!(h.app.session_phase(), "exited");
    assert_eq!(h.app.ui_snapshot()["connection"], "exited");

    // ---- promote_background resets the approval latch / feedback too ----
    h.app.approval_busy = true;
    h.app.approval_feedback = "fb5".into();
    h.app.background.insert(
        "ses_p".into(),
        BackgroundSession {
            handle: RpcHandle { pid: 911, stdin: None },
            session_id: Some("ses_p".into()),
            busy: false,
            queued_prompts: vec![],
            pending_compact: false,
            pending_approvals: vec![],
            pending_consents: vec![],
        },
    );
    h.app.start_session(Some("ses_p".into()), &h.ctx);
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(911), "the detached sidecar was promoted");
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty(), "promote_background resets the approval latch and feedback");

    // ---- a failed approval write releases the busy latch so the card stays answerable ----
    h.app.rpc = Some(RpcHandle { pid: 910, stdin: None });
    h.app.state.connection = Connection::Disconnected;
    h.app.approval_busy = false;
    h.app.state.toasts.clear();
    h.app.respond_approval("apr-x", "allow", "");
    assert!(!h.app.approval_busy, "a failed approval write does not leave the approval card stuck busy");
    assert!(h.app.state.toasts.iter().any(|t| t.level == "error"));

    let _ = std::fs::remove_dir_all(&ws);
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

/// Round 53 (T8): `resolve_surface` derives the main-column surface from left_view +
/// active_tab + split_file + agents.selected, and rail navigation clears a selected agent
/// so another view is never hijacked by a stale agent detail.
#[test]
fn resolve_surface_covers_agent_selection_and_rail_views() {
    use crate::agents::NEW_AGENT_KEY;
    use crate::app::{MainSurface, Tab, TabKind};
    let cfg = temp_dir("surface_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    // Baseline: chat tab active, no selection.
    h.app.settings.file_open_mode = "split".into();
    h.app.settings.team_view_placement = "activity_bar".into();
    h.app.tabs = vec![Tab { id: "agent".into(), kind: TabKind::Agent, title: "Chat".into(), path: None }];
    h.app.active_tab = "agent".into();
    h.app.split_file = None;
    h.app.files.clear();
    h.app.agents.selected = None;
    h.app.team_tab = false;
    h.app.left_view = LeftView::Skills;
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat, "default main column is the chat");

    // A stale selection only matters while the Agents view is current: under another rail
    // view it must not hijack the main column.
    h.app.agents.selected = Some("claude:cc1".into());
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat, "a selection under Skills does not hijack the main column");

    // Rail navigation (select_view) clears the selected agent.
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    assert!(h.app.agents.selected.is_none(), "rail navigation clears the selected agent");
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat, "Agents view with no selection falls back to the chat");

    // Selecting an agent inside the Agents view resolves to its detail surface.
    h.app.select_agent("claude:cc1", &h.ctx);
    assert_eq!(h.app.resolve_surface(), MainSurface::AgentDetail { key: "claude:cc1".into() });

    // Clicking another rail icon (Files) leaves the agent detail behind.
    let files_icon = h.app.rail_icon_rects.iter().find(|(v, _)| *v == LeftView::Files).map(|(_, r)| r.center()).expect("Files rail icon");
    h.click(files_icon.x, files_icon.y);
    assert_eq!(h.app.left_view, LeftView::Files, "clicking the rail switches the left view");
    assert!(h.app.agents.selected.is_none(), "rail click clears the selected agent");
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat, "the Files view shows the chat, not the stale agent detail");

    // New-agent form resolves only under the Agents view, and rail navigation clears it.
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    h.app.open_new_agent_form();
    assert_eq!(h.app.agents.selected.as_deref(), Some(NEW_AGENT_KEY));
    assert_eq!(h.app.resolve_surface(), MainSurface::NewAgentForm);
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Memory, &h.ctx);
    assert!(h.app.agents.selected.is_none());
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat);

    // Team board: the activity-bar view and the Agents view's Team tab.
    h.app.left_view = LeftView::Team;
    assert_eq!(h.app.resolve_surface(), MainSurface::Team);
    h.app.settings.team_view_placement = "agents_tab".into();
    h.app.left_view = LeftView::Agents;
    h.app.agents.selected = Some("claude:cc1".into());
    h.app.team_tab = false;
    assert_eq!(h.app.resolve_surface(), MainSurface::AgentDetail { key: "claude:cc1".into() });
    h.app.team_tab = true;
    assert_eq!(h.app.resolve_surface(), MainSurface::Team, "the Agents view's Team tab resolves to Team");
    h.app.team_tab = false;
    h.app.agents.selected = None;
    h.app.settings.team_view_placement = "activity_bar".into();

    // Diff tab takes the main column; switching back to the agent tab returns to Chat.
    h.app.left_view = LeftView::Files;
    h.app.open_diff_change("src/lib.rs");
    assert_eq!(h.app.resolve_surface(), MainSurface::Diff { path: "src/lib.rs".into() });
    h.app.set_active_tab("agent");
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat);

    // Split mode: the split-pane file resolves to File; closing it returns to Chat.
    h.app.open_file("src/main.rs");
    assert_eq!(h.app.resolve_surface(), MainSurface::File { path: "src/main.rs".into() });
    h.app.close_tab("file:src/main.rs");
    assert_eq!(h.app.split_file, None);
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat);

    // Tabs mode: the active file tab resolves to File, the agent tab back to Chat.
    h.app.settings.file_open_mode = "tabs".into();
    h.app.open_file("src/tabs.rs");
    assert_eq!(h.app.resolve_surface(), MainSurface::File { path: "src/tabs.rs".into() });
    h.app.set_active_tab("agent");
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat);
    let _ = std::fs::remove_dir_all(&cfg);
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
