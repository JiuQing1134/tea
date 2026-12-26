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

    // ---- settings: two-column sheet with the category list on the left ----
    h.click(25.0, 362.0); // gear in the activity rail
    assert!(h.app.settings_open, "gear opens settings");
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
    h.app.panel = crate::app::SidePanel::Chats;
    h.step(vec![]);

    // ---- collapsible sessions list (header chevron) ----
    assert!(!h.app.settings.sessions_collapsed);
    let chev_x = crate::ui::RAIL_W + 4.0 + 8.0 + 10.0;
    let chev_y = crate::ui::TITLEBAR_H + 6.0 + 8.0 + 10.0;
    h.click(chev_x, chev_y);
    assert!(h.app.settings.sessions_collapsed, "the sessions header chevron collapses the list");
    h.click(chev_x, chev_y);
    assert!(!h.app.settings.sessions_collapsed, "clicking again expands it");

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
