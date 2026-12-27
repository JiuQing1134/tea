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

    // ---- initial layout: right sidebar open with the Debug tab; left sidebar on Skills ----
    assert!(h.app.sidebar_open);
    assert!(h.app.right_open, "the right sidebar (debugging) is open by default");
    assert_eq!(h.app.right_tab, crate::app::RightTab::Debug, "the right sidebar defaults to the Debug tab");
    assert_eq!(h.app.left_view, crate::app::LeftView::Skills, "the left sidebar defaults to the Skills view");

    // ---- title bar: sidebar toggle, terminal toggle (dock in right panel), right toggle ----
    h.click(1065.0, 17.5); // PanelLeft toggle
    assert!(!h.app.sidebar_open, "titlebar sidebar toggle collapses the sidebar");
    h.click(1065.0, 17.5);
    assert!(h.app.sidebar_open);

    h.click(1095.0, 17.5); // Terminal toggle
    assert!(h.app.terminal_open, "terminal dock opens in the right panel");
    h.click(1095.0, 17.5);
    assert!(!h.app.terminal_open, "terminal toggle closes the dock");
    h.click(1125.0, 17.5); // PanelRight toggle
    assert!(!h.app.right_open, "right panel toggle hides the right panel");
    h.click(1125.0, 17.5);
    assert!(h.app.right_open, "right panel toggle shows it again");

    // ---- left activity rail: view icons (技能 · 插件 · 文件 · 更改) pinned at the far left ----
    // Rail rect width 46 inset by (4,6) → card top = TITLEBAR_H + 6, centre x = 4 + 19 = 23.
    // Icons are 34px tiles with a 40px pitch; first centre = card top + 6 + 17.
    let rail_x = 4.0 + (crate::ui::sidebar::RAIL_W - 8.0) / 2.0;
    let rail_cy = |i: usize| crate::ui::TITLEBAR_H + 6.0 + 6.0 + 17.0 + i as f32 * 40.0;
    h.click(rail_x, rail_cy(2));
    assert_eq!(h.app.left_view, crate::app::LeftView::Files, "Files icon on the rail opens the file tree");
    h.click(rail_x, rail_cy(3));
    assert_eq!(h.app.left_view, crate::app::LeftView::Changes, "Changes icon on the rail opens the diff view");
    h.click(rail_x, rail_cy(1));
    assert_eq!(h.app.left_view, crate::app::LeftView::Plugins, "Plugins icon on the rail opens the plugin list");
    h.click(rail_x, rail_cy(0));
    assert_eq!(h.app.left_view, crate::app::LeftView::Skills, "Skills icon on the rail opens the skill list");

    // ---- chat history: the "+" next to the history title creates a new chat ----
    // Sidebar sits right of the rail: inner left = RAIL_W + 4 + 8 = 58; header 28 → content top 82;
    // content bottom = 800 − 6 − 8 − 28 − 4 = 754; content height 672;
    // history height = clamp(672 × 0.30, 96, 170) = 170 → top 584 (+2 pad → header 586, centre 596).
    let content_top = crate::ui::TITLEBAR_H + 6.0 + 8.0 + 28.0 + 4.0;
    let content_bottom = 800.0 - 6.0 - 8.0 - 28.0 - 4.0;
    let content_h = content_bottom - content_top;
    let chats_h = (content_h * 0.30).clamp(96.0, 170.0).min((content_h - 100.0).max(30.0));
    let chats_header_cy = content_bottom - chats_h + 2.0 + 10.0;
    // Right-to-left in the history header: refresh (22px) at the inner right edge
    // (RAIL_W + 240 − 16 = 270 → 248..270), then an 8px gap and the "+" (22px) at 218..240
    // → centre x = 229 = inner right − 22 − 8 − 11.
    let chats_inner_right = crate::ui::sidebar::RAIL_W + 240.0 - 4.0 - 8.0 - 4.0;
    h.app.active_tab = "terminal".into(); // start on another tab so the click is what switches back
    h.step(vec![]);
    h.click(chats_inner_right - 41.0, chats_header_cy);
    assert_eq!(h.app.active_tab, "agent", "the + next to the chat history starts a new chat (agent tab)");
    assert_eq!(h.app.left_view, crate::app::LeftView::Skills, "New chat keeps the left sidebar view");

    // ---- settings: two-column sheet with the category list on the left ----
    // Footer settings row (bottom of the sidebar) opens the settings hub.
    let settings_y = 800.0 - 6.0 - 8.0 - 14.0;
    h.click(100.0, settings_y);
    assert!(h.app.settings_open, "the sidebar footer Settings row opens settings");
    assert_eq!(h.app.settings_page, SettingsPage::Appearance);
    // Nav rows: back (36) + gap + item (38) + gap … inside the nav column.
    let nav_x = 300.0;
    let nav_y0 = 84.0 + 36.0 + 8.0 + 10.0;
    h.click(nav_x, nav_y0 + 38.0 + 8.0 + 2.0 + 19.0);
    assert_eq!(h.app.settings_page, SettingsPage::Providers, "second nav row selects Models & API");
    h.click(nav_x, nav_y0 + 2.0 * 48.0 + 19.0);
    assert_eq!(h.app.settings_page, SettingsPage::Prompts, "third nav row selects Prompts (moved into Settings)");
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

    // ---- workspace + title-bar global search (Ctrl+P focuses it) + editor ----
    let ws_str = ws.to_string_lossy().to_string();
    h.app.set_workspace(ws_str.clone(), &h.ctx);
    h.step(vec![]);
    assert!(h.app.root_path.is_some());
    assert!(h.app.tree_children.get("").map(|v| v.len()).unwrap_or(0) >= 2, "explorer lists workspace entries");

    h.key(Key::P, Modifiers::COMMAND);
    h.step(vec![]);
    let box_focused = h.app.search.box_id.map(|id| h.ctx.memory(|m| m.focused()) == Some(id)).unwrap_or(false);
    assert!(box_focused, "Ctrl+P focuses the title-bar search box");
    h.text("hello");
    assert_eq!(h.app.search.query, "hello", "typing goes into the title-bar search box");
    let found = h.wait_for(250, |a| {
        !a.search.loading && a.search.file_results.iter().any(|f| f["path"] == "src/hello.txt")
    });
    assert!(found, "title-bar search returns files: {:?}", h.app.search.file_results);
    assert_eq!(h.app.search.file_results[0]["path"], "src/hello.txt", "an exact name match ranks first: {:?}", h.app.search.file_results);
    h.step(vec![]);
    assert!(h.app.search.dropdown.is_some(), "the results dropdown opens below the title-bar search box");
    assert!(
        h.app.search.content_results.iter().any(|m| m["path"] == "src/hello.txt"),
        "the same query also returns text-content matches: {:?}",
        h.app.search.content_results
    );
    // All four groups are laid out in the dropdown: file hits come first, then
    // content hits, so the dropdown must be tall enough to contain both.
    let all_hits = crate::ui::title_search::hits(&h.app);
    assert!(
        all_hits.iter().any(|x| matches!(x, crate::ui::title_search::Hit::Content { path, .. } if path == "src/hello.txt")),
        "content hits are part of the keyboard-navigable dropdown list: {all_hits:?}"
    );
    let dd = h.app.search.dropdown.expect("dropdown rect is recorded every frame");
    let files_only_h = 6.0 + 6.0 + 24.0 + 26.0; // frame margin + header + one file row
    assert!(
        dd.height() > files_only_h + 40.0,
        "dropdown renders the content group below the file group (height {}, hits {})",
        dd.height(),
        all_hits.len()
    );
    h.key(Key::Enter, Modifiers::NONE);
    h.step(vec![]);
    assert!(h.app.search.hide_dropdown, "Enter dismisses the dropdown");
    assert_eq!(h.app.active_tab, "file:src/hello.txt");
    assert!(h.app.files.get("src/hello.txt").map(|b| b.content.contains("hello world")).unwrap_or(false), "file loaded into the editor");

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
    h.step(vec![]);
    h.click(500.0, 700.0); // composer input area (main column sits right of the rail + sidebar)
    h.text("hi there");
    assert_eq!(h.app.composer_text, "hi there", "typing goes into the composer");

    // Enter sends: the prompt is queued (a session start is attempted; TESSERA_BIN is missing
    // in this test so the spawn fails afterwards) and the composer is cleared / remembered.
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(h.app.composer_text, "", "Enter sends the message and clears the composer");
    assert_eq!(h.app.pending_prompt.as_deref(), Some("hi there"), "Enter queues the prompt for the session");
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
    assert_eq!(crate::ui::chat::provider_model_choices(&h.app), vec!["m-default".to_string(), "m-2".to_string()], "chat model picker lists every saved model of the profile");
    h.app.settings.model = "custom-x".into();
    assert_eq!(crate::ui::chat::provider_model_choices(&h.app), vec!["m-default".to_string(), "m-2".to_string(), "custom-x".to_string()], "a custom model id stays listed");
    // The model popup draws with the dropdown (no panic) and the provider combo.
    h.app.settings.model.clear();
    h.app.right_open = true;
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
    h.app.settings.provider = "mock".into();
    h.app.delete_profile(&pid);
    h.app.save_settings();
    h.step(vec![]);

    // ---- right sidebar: Debug panel (default tab) — breakpoints persist, panel draws idle ----
    h.app.debug_toggle_bp("src/hello.txt", 2);
    assert_eq!(h.app.debug_bps.len(), 1);
    assert_eq!(h.app.debug_bps[0].line, 2);
    h.app.right_open = true;
    h.app.right_tab = crate::app::RightTab::Debug;
    h.step(vec![]);
    h.step(vec![]);
    h.app.debug_add_bp("src/hello.txt".into(), 2, Some("x > 0".into()));
    assert_eq!(h.app.debug_bps.len(), 1, "re-adding the same line updates the condition");
    assert_eq!(h.app.debug_bps[0].condition.as_deref(), Some("x > 0"));
    h.app.debug_set_bp_condition(0, String::new());
    assert!(h.app.debug_bps[0].condition.is_none());
    h.app.debug_remove_bp(0);
    assert!(h.app.debug_bps.is_empty());
    // Items and Activity remain reachable as secondary right-sidebar tabs.
    h.app.right_tab = crate::app::RightTab::Items;
    h.step(vec![]);
    h.app.right_tab = crate::app::RightTab::Activity;
    h.step(vec![]);
    h.app.right_tab = crate::app::RightTab::Debug;
    h.step(vec![]);

    // ---- collapsible chat history: collapsed → header bar at the very bottom ----
    assert!(!h.app.settings.sessions_collapsed);
    let chev_x = crate::ui::sidebar::RAIL_W + 4.0 + 8.0 + 4.0 + 10.0;
    h.click(chev_x, chats_header_cy);
    assert!(h.app.settings.sessions_collapsed, "the Chats header chevron collapses the history list");
    // Collapsed bar at the very bottom: content bottom 754, bar 30 tall, inner pad 2 → chevron centre y = 736.
    let bar_chev_y = content_bottom - 30.0 + 2.0 + 10.0;
    h.click(chev_x, bar_chev_y);
    assert!(!h.app.settings.sessions_collapsed, "clicking the bottom bar expands the history again");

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

    // ---- rail: clicking the active view icon collapses the sidebar; clicking it again reopens ----
    assert_eq!(h.app.left_view, crate::app::LeftView::Skills);
    h.click(rail_x, rail_cy(0));
    assert!(!h.app.sidebar_open, "clicking the active view icon on the rail collapses the sidebar");
    h.click(rail_x, rail_cy(0));
    assert!(h.app.sidebar_open, "clicking the same rail icon again reopens the sidebar");
    h.click(1065.0, 17.5); // titlebar PanelLeft toggle still collapses it too
    assert!(!h.app.sidebar_open, "titlebar sidebar toggle collapses the sidebar");
    h.click(1065.0, 17.5);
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

    // ---- narrow layout: the rail stays pinned at the far left and opens the sidebar overlay ----
    h.screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 700.0));
    h.app.sidebar_open = false;
    h.step(vec![]);
    h.step(vec![]);
    h.click(rail_x, rail_cy(2));
    assert_eq!(h.app.left_view, crate::app::LeftView::Files, "narrow layout: the rail still switches views");
    assert!(h.app.sidebar_open, "narrow layout: a rail icon opens the sidebar overlay next to the rail");
    h.screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
    h.step(vec![]);
    h.step(vec![]);

    // ---- close the workspace-tied background work quietly ----
    h.app.stop_session();
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&ws);
}
