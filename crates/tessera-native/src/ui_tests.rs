//! Headless UI tests: drive the real `ui::draw` with synthetic egui events. Nothing here
//! touches the OS mouse, keyboard, cursor position or window focus — the user's real
//! pointer is never moved or grabbed.

use eframe::egui::{self, pos2, vec2, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::app::{NativeApp, SettingsPage};
use crate::ui;

struct Headless {
    ctx: egui::Context,
    app: NativeApp,
    time: f64,
    screen: Rect,
}

impl Headless {
    fn new(w: f32, h: f32) -> Self {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let app = NativeApp::with_ctx(&ctx);
        let mut h = Self { ctx, app, time: 0.0, screen: Rect::from_min_size(Pos2::ZERO, vec2(w, h)) };
        h.step(vec![]);
        h.step(vec![]);
        h
    }
    fn step(&mut self, events: Vec<Event>) {
        self.time += 1.0 / 60.0;
        let input = RawInput { screen_rect: Some(self.screen), time: Some(self.time), events, ..Default::default() };
        let _ = self.ctx.run(input, |ctx| ui::draw(&mut self.app, ctx));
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
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "tessera_native_ui_{tag}_{}_{}",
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
    let root = temp_dir("cfg");
    let ws = temp_dir("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/hello.txt"), "hello world\nsecond line\n").unwrap();
    std::fs::write(ws.join("README.md"), "# demo\n").unwrap();
    std::env::set_var("TESSERA_CONFIG_DIR", &root);
    std::env::set_var("TESSERA_LANG", "zh");
    std::env::set_var("TESSERA_BIN", "C:/definitely/missing/tessera.exe");
    std::env::remove_var("TESSERA_DEBUG_TB");
    std::env::remove_var("TESSERA_DEBUG_LAYOUT");

    let mut h = Headless::new(1280.0, 800.0);
    let full = h.app.state.workspace.clone();
    assert!(full.is_empty(), "no workspace should be remembered in a fresh config dir");

    // ---- title bar: sidebar toggle, terminal toggle (dock in right panel), right toggle ----
    assert!(h.app.sidebar_open);
    h.click(1065.0, 17.5); // PanelLeft toggle
    assert!(!h.app.sidebar_open, "titlebar sidebar toggle collapses the sidebar");
    h.click(1065.0, 17.5);
    assert!(h.app.sidebar_open);

    assert!(!h.app.terminal_open && !h.app.right_open);
    h.click(1095.0, 17.5); // Terminal toggle
    assert!(h.app.terminal_open, "terminal dock opens");
    assert!(h.app.right_open, "opening the terminal dock reveals the right panel it lives in");
    h.click(1095.0, 17.5);
    assert!(!h.app.terminal_open, "terminal toggle closes the dock");
    assert!(h.app.right_open, "the right panel stays open after closing the dock");
    h.click(1125.0, 17.5); // PanelRight toggle
    assert!(!h.app.right_open, "right panel toggle hides the right panel");

    // ---- title-bar "New chat" pill (the app's primary action lives in the title bar) ----
    let pill = h.app.new_chat_rect.expect("the New chat pill is drawn in the title bar");
    assert!(pill.width() > 40.0 && pill.height() >= 24.0, "pill has a sensible size: {pill:?}");

    // ---- Goose-style sidebar: nav rows, New chat row, footer Settings row ----
    let row_x = 100.0;
    let nav0_y = crate::ui::TITLEBAR_H + 6.0 + 8.0 + 28.0 + 2.0 + 34.0 + 4.0 + 15.0; // first nav row (Search) center
    let files_y = crate::ui::TITLEBAR_H + 6.0 + 8.0 + 28.0 + 2.0 + 34.0 + 4.0 + 2.0 * 32.0 + 15.0; // Files row center
    h.click(row_x, files_y);
    assert_eq!(h.app.panel, crate::app::SidePanel::Files, "clicking the Files nav row opens the Files view");
    assert!(h.app.settings.sessions_collapsed, "opening a tool view folds the Chats list into its bottom bar");
    assert!(h.app.sidebar_open);
    h.click(pill.center().x, pill.center().y);
    assert_eq!(h.app.panel, crate::app::SidePanel::Chats, "the title-bar New chat pill returns to the chats view");
    assert!(h.app.sidebar_open);
    let new_chat_y = crate::ui::TITLEBAR_H + 6.0 + 8.0 + 28.0 + 2.0 + 17.0; // New chat nav row center
    h.click(row_x, new_chat_y);
    assert_eq!(h.app.panel, crate::app::SidePanel::Chats, "clicking New chat returns to the chats view");

    // ---- settings: two-column sheet with the category list on the left ----
    // Footer settings row (bottom of the sidebar) opens the settings hub.
    let settings_y = 800.0 - 6.0 - 8.0 - 14.0;
    h.click(40.0, settings_y);
    assert!(h.app.settings_open, "the sidebar footer Settings row opens settings");
    assert_eq!(h.app.settings_page, SettingsPage::Appearance);
    // Nav rows: back (36) + 10 gap, item (38) + 2 … inside nav at (298..522) × (116..)
    let nav_x = 300.0;
    let nav_y0 = 84.0 + 36.0 + 8.0 + 10.0; // back row + item spacing + add_space
    h.click(nav_x, nav_y0 + 38.0 + 8.0 + 2.0 + 19.0);
    assert_eq!(h.app.settings_page, SettingsPage::Providers, "second nav row selects Models & API");
    h.click(nav_x, nav_y0 + 19.0);
    assert_eq!(h.app.settings_page, SettingsPage::Appearance);
    h.click(nav_x, nav_y0 - 30.0); // Back row
    assert!(!h.app.settings_open, "Back closes the settings sheet");
    // Ctrl+, opens settings from anywhere.
    h.key(Key::Comma, Modifiers::COMMAND);
    assert!(h.app.settings_open, "Ctrl+, opens settings");
    h.key(Key::Escape, Modifiers::NONE);
    h.step(vec![]);
    if h.app.settings_open {
        h.app.settings_open = false;
        h.step(vec![]);
    }

    // ---- workspace + quick open (Ctrl+P) + editor ----
    let ws_str = ws.to_string_lossy().to_string();
    h.app.set_workspace(ws_str.clone(), &h.ctx);
    h.step(vec![]);
    assert!(h.app.root_path.is_some());
    assert!(h.app.tree_children.get("").map(|v| v.len()).unwrap_or(0) >= 2, "explorer lists workspace entries");

    h.key(Key::P, Modifiers::COMMAND);
    assert!(h.app.quick.open, "Ctrl+P opens Quick Open");
    h.text("hello");
    assert_eq!(h.app.quick.query, "hello");
    // Wait until the debounced search for the typed query has replaced the initial list.
    let found = h.wait_for(200, |a| !a.quick.loading && a.quick.files.len() == 1 && a.quick.files[0]["path"] == "src/hello.txt");
    assert!(found, "fuzzy search finds src/hello.txt for the query: {:?}", h.app.quick.files);
    h.key(Key::Enter, Modifiers::NONE);
    assert!(!h.app.quick.open, "Enter closes the palette");
    assert_eq!(h.app.active_tab, "file:src/hello.txt");
    assert!(h.app.files.get("src/hello.txt").map(|b| b.content.contains("hello world")).unwrap_or(false), "file loaded into the editor");

    // Ctrl+S saves nothing when not dirty; editing marks dirty and Ctrl+S writes to disk.
    if let Some(b) = h.app.files.get_mut("src/hello.txt") {
        b.content.push_str("edited\n");
        b.dirty = true;
    }
    h.key(Key::S, Modifiers::COMMAND);
    let saved = std::fs::read_to_string(ws.join("src/hello.txt")).unwrap_or_default();
    assert!(saved.contains("edited"), "Ctrl+S writes the active file: {saved:?}");

    // ---- back to chat + composer input ----
    h.app.set_active_tab("agent");
    h.step(vec![]);
    h.click(500.0, 700.0); // composer input area
    h.text("hi there");
    assert_eq!(h.app.composer_text, "hi there", "typing goes into the composer");

    // ---- unified sidebar Search: one box, all result kinds, priority order ----
    h.click(row_x, nav0_y); // Search nav row
    assert_eq!(h.app.panel, crate::app::SidePanel::Search, "Search nav row opens the unified search");
    h.step(vec![]);
    h.text("hello");
    assert_eq!(h.app.search.query, "hello", "typing goes into the search box");
    let got = h.wait_for(250, |a| {
        !a.search.loading
            && a.search.file_results.iter().any(|f| f["path"] == "src/hello.txt")
            && a.search.content_results.iter().any(|m| m["path"] == "src/hello.txt")
    });
    assert!(got, "unified search returns files {:?} and content {:?}", h.app.search.file_results, h.app.search.content_results);
    h.app.search.query.clear();
    h.app.search.pending = false;
    h.click(row_x, new_chat_y);
    assert_eq!(h.app.panel, crate::app::SidePanel::Chats);

    // ---- debug (DAP) panel: breakpoints persist, panel draws in idle state ----
    h.app.debug_toggle_bp("src/hello.txt", 2);
    assert_eq!(h.app.debug_bps.len(), 1);
    assert_eq!(h.app.debug_bps[0].line, 2);
    h.app.sidebar_open = true;
    h.app.panel = crate::app::SidePanel::Debug;
    h.step(vec![]);
    h.step(vec![]);
    h.app.debug_add_bp("src/hello.txt".into(), 2, Some("x > 0".into()));
    assert_eq!(h.app.debug_bps.len(), 1, "re-adding the same line updates the condition");
    assert_eq!(h.app.debug_bps[0].condition.as_deref(), Some("x > 0"));
    h.app.debug_set_bp_condition(0, String::new());
    assert!(h.app.debug_bps[0].condition.is_none());
    h.app.debug_remove_bp(0);
    assert!(h.app.debug_bps.is_empty());

    // ---- collapsible sessions: collapsed → header bar at the very bottom of the sidebar ----
    assert!(!h.app.settings.sessions_collapsed);
    // Sidebar geometry: card inset (4,6) + inner pad 8 → inner top 50; header 28 + 2 = 80;
    // New chat row 34+4 → 118; 7 nav rows × 32 → 342; content top +4 → 346.
    // Content bottom = 800 − 6 − 8 (card/inner) − 28 (footer) − 4 = 754.
    let chev_x = 4.0 + 8.0 + 4.0 + 10.0;
    let content_top = crate::ui::TITLEBAR_H + 6.0 + 8.0 + 28.0 + 2.0 + 34.0 + 4.0 + 7.0 * 32.0 + 4.0;
    let content_bottom = 800.0 - 6.0 - 8.0 - 28.0 - 4.0;
    // With a tool view open (Debug) and Chats expanded, the Chats section is anchored to the
    // bottom: height = clamp(content_h * 0.36, 120, 240).
    let content_h = content_bottom - content_top;
    let chats_h = (content_h * 0.32).clamp(100.0, 200.0).min((content_h - 120.0).max(30.0));
    let tool_chats_chev_y = content_bottom - chats_h + 2.0 + 10.0;
    h.click(chev_x, tool_chats_chev_y);
    assert!(h.app.settings.sessions_collapsed, "the Chats header chevron collapses the sessions list");
    // Collapsed bar at the very bottom: content bottom 754, bar 30 tall, inner pad 2 → chevron centre y ≈ 736.
    let bar_chev_y = content_bottom - 30.0 + 2.0 + 10.0;
    h.click(chev_x, bar_chev_y);
    assert!(!h.app.settings.sessions_collapsed, "clicking the bottom bar expands the sessions list again");
    h.app.panel = crate::app::SidePanel::Chats;
    h.step(vec![]);
    // In the Chats view (expanded) the header is at the top (content top + sessions pad 2 + 10).
    let chats_view_chev_y = content_top + 2.0 + 10.0;
    h.click(chev_x, chats_view_chev_y);
    assert!(h.app.settings.sessions_collapsed, "collapsing in the Chats view moves the header to the bottom");
    h.click(chev_x, bar_chev_y);
    assert!(!h.app.settings.sessions_collapsed, "the Chats view collapses to the very bottom too");

    // ---- terminal tab: full-page terminal draws its toolbar, empty state and command field ----
    // (Without a workspace so no real shell process is spawned by the test.)
    let saved_root = h.app.root_path.take();
    h.app.open_terminal_tab();
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.active_tab, "terminal", "open_terminal_tab focuses the terminal tab");
    h.app.terminal_start();
    let terr = h.app.terminal_error.clone().expect("starting without a workspace reports an error");
    assert!(terr.contains("工作区"), "the terminal error is localized, not raw English: {terr}");
    h.app.root_path = saved_root;
    h.app.set_active_tab("agent");
    h.step(vec![]);

    // ---- sidebar header collapse button (Goose-style top-left control) ----
    h.click(24.0, crate::ui::TITLEBAR_H + 6.0 + 8.0 + 14.0);
    assert!(!h.app.sidebar_open, "the sidebar header button collapses the sidebar");
    h.click(1065.0, 17.5); // titlebar PanelLeft toggle brings it back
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

    // ---- close the workspace-tied background work quietly ----
    h.app.stop_session();
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&ws);
}
