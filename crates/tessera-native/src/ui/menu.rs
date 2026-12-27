//! Title-bar menu bar adapted to Tessera's own features (not a VS Code clone):
//! File / Edit / View / Go / Run / Terminal / Help, plus an overflow `…` menu
//! when the window is too narrow.
//!
//! The top-level buttons are drawn inside the self-drawn title bar
//! (`titlebar::draw`), which records their screen rects in
//! `NativeApp::menu_title_rects`. The open popup is drawn from here as an
//! `Order::Foreground` area so it floats above the rest of the UI.

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, CursorIcon, FontId, Margin, Modifiers, Rect, Stroke};

use crate::app::{NativeApp, SettingsPage, SidePanel};
use crate::i18n::t;

/// Top-level menus, in title-bar order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuId {
    File,
    Edit,
    View,
    Go,
    Run,
    Terminal,
    Help,
    /// Synthetic menu holding the top-level menus that did not fit in the bar.
    Overflow,
}

/// Every real top-level menu, in order (the overflow menu is derived from this).
pub const TOP_LEVEL: [MenuId; 7] = [
    MenuId::File,
    MenuId::Edit,
    MenuId::View,
    MenuId::Go,
    MenuId::Run,
    MenuId::Terminal,
    MenuId::Help,
];

/// Commands reachable from the menu bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuAction {
    NewChat,
    OpenWorkspace,
    Save,
    CloseTab,
    Settings,
    SettingsAppearance,
    SettingsAbout,
    Quit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    FindInFiles,
    QuickOpen,
    QuickSymbols,
    NextProblem,
    PrevProblem,
    OpenChatsPanel,
    OpenSearchPanel,
    OpenChangesPanel,
    OpenFilesPanel,
    OpenDebugPanel,
    OpenSkillsPanel,
    OpenPromptsPanel,
    OpenPluginsPanel,
    ToggleProblems,
    ToggleTerminal,
    OpenTerminalTab,
    ToggleSidebar,
    ToggleRightPanel,
    DebugStart,
    DebugStop,
    DebugNext,
    DebugStepIn,
    DebugStepOut,
}

/// One row of a drop-down menu (a command, or a separator when `separator` is true).
#[derive(Clone, Debug, Default)]
pub struct MenuEntry {
    pub label: String,
    pub shortcut: String,
    pub enabled: bool,
    pub checked: bool,
    pub action: Option<MenuAction>,
    /// Overflow entries: open this top-level menu instead of running a command.
    pub switch_to: Option<MenuId>,
    pub separator: bool,
}

impl MenuEntry {
    fn cmd(label: &str, shortcut: &str, action: MenuAction) -> Self {
        Self { label: t(label), shortcut: shortcut.to_string(), enabled: true, action: Some(action), ..Self::default() }
    }
    fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }
    fn sep() -> Self {
        Self { separator: true, ..Self::default() }
    }
}

/// Platform-appropriate shortcut label (Ctrl → ⌘ on macOS).
fn sc(s: &str) -> String {
    if cfg!(target_os = "macos") {
        s.replace("Ctrl", "⌘")
    } else {
        s.to_string()
    }
}

/// Localized title of a top-level menu.
pub fn title(id: MenuId) -> String {
    t(match id {
        MenuId::File => "File (F)",
        MenuId::Edit => "Edit (E)",
        MenuId::View => "View (V)",
        MenuId::Go => "Go (G)",
        MenuId::Run => "Run (R)",
        MenuId::Terminal => "Terminal (T)",
        MenuId::Help => "Help (H)",
        MenuId::Overflow => "More",
    })
}

/// Snapshot of the app state that decides menu item enablement / check marks
/// and the overflow contents (kept separate from `NativeApp` so menus are
/// testable without building a full app).
#[derive(Clone, Debug, Default)]
pub struct MenuCtx {
    pub has_active_file: bool,
    pub close_tab_enabled: bool,
    pub debug_state: String,
    pub has_debug: bool,
    /// Top-level menus that fit in the title bar (plus `Overflow` when shown).
    pub visible: Vec<MenuId>,
    /// Sidebar view that is currently visible (`None` when the sidebar is closed
    /// or a modal is open).
    pub active_panel: Option<SidePanel>,
    pub sidebar_open: bool,
    pub right_open: bool,
    pub terminal_active: bool,
    pub problems_active: bool,
    pub problems_count: usize,
}

impl MenuCtx {
    pub fn from_app(app: &NativeApp) -> Self {
        let sidebar_visible = app.sidebar_open && !app.settings_open;
        Self {
            has_active_file: app.active_file().is_some(),
            close_tab_enabled: app.active_tab != "agent",
            debug_state: app.debug_state.get("state").and_then(|v| v.as_str()).unwrap_or("idle").to_string(),
            has_debug: app.debug_state.get("active_id").and_then(|v| v.as_str()).is_some(),
            visible: app.menu_title_rects.iter().map(|(id, _)| *id).collect(),
            active_panel: if sidebar_visible { Some(app.panel) } else { None },
            sidebar_open: app.sidebar_open,
            right_open: app.right_open,
            terminal_active: app.terminal_open || app.active_tab == "terminal",
            problems_active: app.right_open
                && app.right_tab == crate::app::RightTab::Activity
                && app.activity_tab == crate::app::ActivityTab::Problems,
            problems_count: app.state.problems.len(),
        }
    }
}

/// The entries of `menu`, reflecting the current app / debug state.
pub fn entries(mc: &MenuCtx, menu: MenuId) -> Vec<MenuEntry> {
    let dbg_state = mc.debug_state.as_str();
    let has_debug = mc.has_debug;
    let stopped = dbg_state == "stopped";
    let viewing = |p: SidePanel| mc.active_panel == Some(p);
    match menu {
        MenuId::File => vec![
            MenuEntry::cmd("New chat", "", MenuAction::NewChat),
            MenuEntry::cmd("Open workspace…", "", MenuAction::OpenWorkspace),
            MenuEntry::sep(),
            MenuEntry::cmd("Save", &sc("Ctrl+S"), MenuAction::Save).enabled(mc.has_active_file),
            MenuEntry::cmd("Close tab", "", MenuAction::CloseTab).enabled(mc.close_tab_enabled),
            MenuEntry::sep(),
            MenuEntry::cmd("Settings…", &sc("Ctrl+,"), MenuAction::Settings),
            MenuEntry::cmd("Exit", "", MenuAction::Quit),
        ],
        MenuId::Edit => vec![
            MenuEntry::cmd("Undo", &sc("Ctrl+Z"), MenuAction::Undo),
            MenuEntry::cmd("Redo", &sc("Ctrl+Y"), MenuAction::Redo),
            MenuEntry::sep(),
            MenuEntry::cmd("Cut", &sc("Ctrl+X"), MenuAction::Cut),
            MenuEntry::cmd("Copy", &sc("Ctrl+C"), MenuAction::Copy),
            MenuEntry::cmd("Paste", &sc("Ctrl+V"), MenuAction::Paste),
            MenuEntry::cmd("Select all", &sc("Ctrl+A"), MenuAction::SelectAll),
            MenuEntry::sep(),
            MenuEntry::cmd("Find in Files", &sc("Ctrl+Shift+F"), MenuAction::FindInFiles),
        ],
        MenuId::View => vec![
            MenuEntry::cmd("Chats", "", MenuAction::OpenChatsPanel).checked(viewing(SidePanel::Chats)),
            MenuEntry::sep(),
            MenuEntry::cmd("Search", &sc("Ctrl+Shift+F"), MenuAction::OpenSearchPanel).checked(viewing(SidePanel::Search)),
            MenuEntry::cmd("Changes", "", MenuAction::OpenChangesPanel).checked(viewing(SidePanel::Changes)),
            MenuEntry::cmd("Files", "", MenuAction::OpenFilesPanel).checked(viewing(SidePanel::Files)),
            MenuEntry::cmd("Debug", "", MenuAction::OpenDebugPanel).checked(viewing(SidePanel::Debug)),
            MenuEntry::cmd("Skills", "", MenuAction::OpenSkillsPanel).checked(viewing(SidePanel::Skills)),
            MenuEntry::cmd("Prompts", "", MenuAction::OpenPromptsPanel).checked(viewing(SidePanel::Prompts)),
            MenuEntry::cmd("Plugins", "", MenuAction::OpenPluginsPanel).checked(viewing(SidePanel::Plugins)),
            MenuEntry::sep(),
            MenuEntry::cmd("Problems", &sc("Ctrl+Shift+M"), MenuAction::ToggleProblems).checked(mc.problems_active),
            MenuEntry::cmd("Terminal", &sc("Ctrl+`"), MenuAction::ToggleTerminal).checked(mc.terminal_active),
            MenuEntry::sep(),
            MenuEntry::cmd("Quick Open", &sc("Ctrl+P"), MenuAction::QuickOpen),
            MenuEntry::cmd("Appearance & language", "", MenuAction::SettingsAppearance),
            MenuEntry::sep(),
            MenuEntry::cmd("Toggle Primary Sidebar", &sc("Ctrl+B"), MenuAction::ToggleSidebar).checked(mc.sidebar_open),
            MenuEntry::cmd("Toggle Right Panel", "", MenuAction::ToggleRightPanel).checked(mc.right_open),
        ],
        MenuId::Go => vec![
            MenuEntry::cmd("Go to File…", &sc("Ctrl+P"), MenuAction::QuickOpen),
            MenuEntry::cmd("Go to Symbol…", &sc("Ctrl+Shift+O"), MenuAction::QuickSymbols),
            MenuEntry::sep(),
            MenuEntry::cmd("Next Problem", "", MenuAction::NextProblem).enabled(mc.problems_count > 0),
            MenuEntry::cmd("Previous Problem", "", MenuAction::PrevProblem).enabled(mc.problems_count > 0),
        ],
        MenuId::Run => vec![
            MenuEntry::cmd("Start Debugging", &sc("F5"), MenuAction::DebugStart).enabled(!(has_debug && dbg_state == "running")),
            MenuEntry::cmd("Stop Debugging", &sc("Shift+F5"), MenuAction::DebugStop).enabled(has_debug),
            MenuEntry::sep(),
            MenuEntry::cmd("Step Over", &sc("F10"), MenuAction::DebugNext).enabled(stopped),
            MenuEntry::cmd("Step Into", &sc("F11"), MenuAction::DebugStepIn).enabled(stopped),
            MenuEntry::cmd("Step Out", &sc("Shift+F11"), MenuAction::DebugStepOut).enabled(stopped),
            MenuEntry::sep(),
            MenuEntry::cmd("Open Debug Panel", "", MenuAction::OpenDebugPanel),
        ],
        MenuId::Terminal => vec![
            MenuEntry::cmd("Toggle Terminal", &sc("Ctrl+`"), MenuAction::ToggleTerminal).checked(mc.terminal_active),
            MenuEntry::cmd("Open in editor tab", "", MenuAction::OpenTerminalTab),
        ],
        MenuId::Help => vec![MenuEntry::cmd("About Tessera", "", MenuAction::SettingsAbout)],
        MenuId::Overflow => {
            // Menus that did not fit in the title bar (their rects are not recorded).
            TOP_LEVEL
                .iter()
                .filter(|id| !mc.visible.contains(id))
                .map(|id| MenuEntry { label: title(*id), switch_to: Some(*id), enabled: true, ..MenuEntry::default() })
                .collect()
        }
    }
}

/// Draw the open drop-down menu (if any). Called from the title bar after the
/// top-level buttons recorded their rects.
pub fn draw_popup(app: &mut NativeApp, ctx: &egui::Context, bar_rect: Rect) {
    let Some(menu) = app.menu_open else {
        app.menu_popup_rect = None;
        app.menu_item_hits.clear();
        return;
    };
    let Some(&(_, anchor)) = app.menu_title_rects.iter().find(|(id, _)| *id == menu) else {
        return;
    };
    let list = entries(&MenuCtx::from_app(app), menu);
    if list.is_empty() {
        return;
    }
    let pal = app.theme.palette();
    let font = FontId::proportional(12.5);
    let sfont = FontId::proportional(11.0);
    let check_w = 18.0_f32;
    let mut content_w = 196.0_f32;
    for e in &list {
        if e.separator {
            continue;
        }
        let lw = ctx.fonts_mut(|f| f.layout_no_wrap(e.label.clone(), font.clone(), Color32::WHITE).size().x);
        let sw = if e.shortcut.is_empty() {
            0.0
        } else {
            ctx.fonts_mut(|f| f.layout_no_wrap(e.shortcut.clone(), sfont.clone(), Color32::WHITE).size().x) + 26.0
        };
        content_w = content_w.max(lw + sw + check_w + 20.0);
    }
    let w = content_w.min(460.0);
    let x = anchor.left().min(bar_rect.right() - w - 6.0).max(bar_rect.left() + 6.0);
    let pos = pos2(x, bar_rect.bottom() + 1.0);
    let mut chosen: Option<MenuAction> = None;
    let mut switch: Option<MenuId> = None;
    let mut hits: Vec<(Option<MenuAction>, Rect)> = Vec::new();
    let area = egui::Area::new(egui::Id::new("tessera-menu-popup"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(pal.surface)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(CornerRadius::same(crate::ui::R_LG))
                .inner_margin(Margin::symmetric(5, 5))
                .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: pal.shadow_color() })
                .show(ui, |ui| {
                    ui.set_width(w);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    for e in &list {
                        if e.separator {
                            ui.add_space(4.0);
                            let (r, _) = ui.allocate_exact_size(vec2(w, 1.0), egui::Sense::hover());
                            ui.painter().rect_filled(r.shrink2(vec2(2.0, 0.0)), 0.0, pal.border);
                            ui.add_space(4.0);
                            continue;
                        }
                        let (rect, resp) = ui.allocate_exact_size(vec2(w, 26.0), egui::Sense::click());
                        let hover = e.enabled && resp.hovered();
                        if hover {
                            ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), pal.selected);
                        }
                        let fg = if !e.enabled {
                            pal.muted
                        } else if hover {
                            pal.primary_ink
                        } else {
                            pal.text
                        };
                        if e.checked {
                            // Vector check mark (the UI fonts have no U+2713 glyph).
                            let c = pos2(rect.left() + 13.5, rect.center().y);
                            let pts = vec![pos2(c.x - 4.0, c.y + 0.0), pos2(c.x - 1.0, c.y + 3.0), pos2(c.x + 4.5, c.y - 3.5)];
                            ui.painter().add(egui::Shape::line(pts, Stroke::new(1.7_f32, fg)));
                        }
                        ui.painter().text(pos2(rect.left() + check_w + 4.0, rect.center().y), Align2::LEFT_CENTER, e.label.clone(), font.clone(), fg);
                        if !e.shortcut.is_empty() {
                            ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, e.shortcut.clone(), sfont.clone(), pal.muted);
                        }
                        if hover {
                            ctx.set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if resp.clicked() && e.enabled {
                            if let Some(id) = e.switch_to {
                                switch = Some(id);
                            } else if let Some(a) = e.action {
                                chosen = Some(a);
                            }
                        }
                        hits.push((e.action, rect));
                    }
                });
        });
    app.menu_popup_rect = Some(area.response.rect);
    app.menu_item_hits = hits;
    if let Some(id) = switch {
        app.menu_open = Some(id);
        ctx.request_repaint();
    }
    if let Some(action) = chosen {
        app.menu_open = None;
        execute(app, action, ctx);
    }
}

/// Queue a key press + release for the focused text editor (undo / redo / select all)
/// and ask the next frame to restore the editor focus that the menu click surrendered.
/// (Injecting into the current frame would not work: the click that picked the menu
/// item makes the TextEdit surrender focus before it reads the events.)
fn queue_edit_key(app: &mut NativeApp, key: egui::Key, modifiers: Modifiers) {
    app.focus_restore = true;
    app.pending_edit_keys.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    app.pending_edit_keys.push(egui::Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
}

fn open_settings(app: &mut NativeApp, page: SettingsPage) {
    app.settings_open = true;
    app.settings_page = page;
    app.refresh_profiles();
    app.refresh_trust();
    app.menu_open = None;
    app.model_popup = false;
    app.ws_popup = false;
    app.ctx_popup = false;
}

/// Jump to the next (forward) or previous problem in the Problems list, cycling.
fn jump_problem(app: &mut NativeApp, forward: bool) {
    let problems = app.state.problems.clone();
    let n = problems.len();
    if n == 0 {
        return;
    }
    let idx = if forward {
        app.problem_cursor % n
    } else {
        (app.problem_cursor + n - 1) % n
    };
    let p = &problems[idx];
    let rel = app.workspace_rel(&p.file);
    app.open_file_at(&rel, p.line.max(1) as usize, p.character.max(1) as usize);
    app.problem_cursor = if forward { (idx + 1) % n } else { idx };
}

/// Run a menu command.
pub fn execute(app: &mut NativeApp, action: MenuAction, ctx: &egui::Context) {
    match action {
        MenuAction::NewChat => {
            app.new_chat();
            app.panel = SidePanel::Chats;
        }
        MenuAction::OpenWorkspace => {
            app.set_active_tab("agent");
            app.ws_popup = true;
            app.ws_path_input = app.state.workspace.clone();
            app.model_popup = false;
            app.ctx_popup = false;
        }
        MenuAction::Save => app.save_active_file(),
        MenuAction::CloseTab => {
            let id = app.active_tab.clone();
            if id != "agent" {
                app.close_tab(&id);
            }
        }
        MenuAction::Settings | MenuAction::SettingsAppearance => open_settings(app, SettingsPage::Appearance),
        MenuAction::SettingsAbout => open_settings(app, SettingsPage::About),
        MenuAction::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        MenuAction::Undo => queue_edit_key(app, egui::Key::Z, Modifiers::COMMAND),
        MenuAction::Redo => queue_edit_key(app, egui::Key::Y, Modifiers::COMMAND),
        MenuAction::Cut => {
            app.focus_restore = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestCut);
        }
        MenuAction::Copy => {
            app.focus_restore = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestCopy);
        }
        MenuAction::Paste => {
            app.focus_restore = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        }
        MenuAction::SelectAll => queue_edit_key(app, egui::Key::A, Modifiers::COMMAND),
        MenuAction::FindInFiles => {
            crate::ui::sidebar::open_panel(app, SidePanel::Search, ctx);
            app.search.tab = 3;
            app.search.loading = true;
            app.search.pending = true;
            app.search.last_change = Some(std::time::Instant::now());
        }
        MenuAction::QuickOpen => app.open_quick(true, false),
        MenuAction::QuickSymbols => app.open_quick(true, true),
        MenuAction::NextProblem => jump_problem(app, true),
        MenuAction::PrevProblem => jump_problem(app, false),
        MenuAction::OpenChatsPanel => crate::ui::sidebar::open_panel(app, SidePanel::Chats, ctx),
        MenuAction::OpenSearchPanel => crate::ui::sidebar::open_panel(app, SidePanel::Search, ctx),
        MenuAction::OpenChangesPanel => crate::ui::sidebar::open_panel(app, SidePanel::Changes, ctx),
        MenuAction::OpenFilesPanel => crate::ui::sidebar::open_panel(app, SidePanel::Files, ctx),
        MenuAction::OpenDebugPanel => crate::ui::sidebar::open_panel(app, SidePanel::Debug, ctx),
        MenuAction::OpenSkillsPanel => crate::ui::sidebar::open_panel(app, SidePanel::Skills, ctx),
        MenuAction::OpenPromptsPanel => crate::ui::sidebar::open_panel(app, SidePanel::Prompts, ctx),
        MenuAction::OpenPluginsPanel => crate::ui::sidebar::open_panel(app, SidePanel::Plugins, ctx),
        MenuAction::ToggleProblems => crate::ui::toggle_problems(app),
        MenuAction::ToggleTerminal => app.terminal_toggle(),
        MenuAction::OpenTerminalTab => app.open_terminal_tab(),
        MenuAction::ToggleSidebar => {
            app.sidebar_open = !app.sidebar_open;
            app.save_settings();
        }
        MenuAction::ToggleRightPanel => {
            app.right_open = !app.right_open;
            if app.right_open {
                app.refresh_orch();
            }
            app.save_settings();
        }
        MenuAction::DebugStart => crate::ui::debug_shortcut(app, true, false, false, false, false),
        MenuAction::DebugStop => crate::ui::debug_shortcut(app, false, true, false, false, false),
        MenuAction::DebugNext => crate::ui::debug_shortcut(app, false, false, true, false, false),
        MenuAction::DebugStepIn => crate::ui::debug_shortcut(app, false, false, false, true, false),
        MenuAction::DebugStepOut => crate::ui::debug_shortcut(app, false, false, false, false, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_level_title_keys_are_translated() {
        // Titles must come from the dictionaries (no raw key fallback for zh).
        crate::i18n::set_lang(crate::i18n::Lang::Zh);
        assert_eq!(title(MenuId::File), "文件(F)");
        assert_eq!(title(MenuId::Edit), "编辑(E)");
        assert_eq!(title(MenuId::View), "查看(V)");
        assert_eq!(title(MenuId::Run), "运行(R)");
        crate::i18n::set_lang(crate::i18n::Lang::En);
        assert_eq!(title(MenuId::Help), "Help (H)");
        crate::i18n::set_lang(crate::i18n::Lang::Zh);
    }

    #[test]
    fn menu_entries_have_actions_and_separators() {
        let mut mc = MenuCtx::default();
        mc.visible = vec![MenuId::File, MenuId::Edit, MenuId::View, MenuId::Go];
        mc.sidebar_open = true;
        mc.active_panel = Some(SidePanel::Chats);

        let file = entries(&mc, MenuId::File);
        assert!(file.iter().any(|e| e.action == Some(MenuAction::NewChat)));
        assert!(file.iter().any(|e| e.action == Some(MenuAction::Quit)));
        assert!(file.iter().any(|e| e.separator));
        // No active file / agent tab active → Save and Close tab disabled.
        assert!(!file.iter().find(|e| e.action == Some(MenuAction::Save)).unwrap().enabled);
        assert!(!file.iter().find(|e| e.action == Some(MenuAction::CloseTab)).unwrap().enabled);
        mc.has_active_file = true;
        mc.close_tab_enabled = true;
        let file = entries(&mc, MenuId::File);
        assert!(file.iter().find(|e| e.action == Some(MenuAction::Save)).unwrap().enabled);
        assert!(file.iter().find(|e| e.action == Some(MenuAction::CloseTab)).unwrap().enabled);

        let edit = entries(&mc, MenuId::Edit);
        for a in [MenuAction::Undo, MenuAction::Redo, MenuAction::Cut, MenuAction::Copy, MenuAction::Paste, MenuAction::SelectAll] {
            assert!(edit.iter().any(|e| e.action == Some(a)), "missing {a:?}");
        }

        // View menu: every sidebar panel is reachable and the active one is checked.
        let view = entries(&mc, MenuId::View);
        for a in [
            MenuAction::OpenChatsPanel,
            MenuAction::OpenSearchPanel,
            MenuAction::OpenChangesPanel,
            MenuAction::OpenFilesPanel,
            MenuAction::OpenDebugPanel,
            MenuAction::OpenSkillsPanel,
            MenuAction::OpenPromptsPanel,
            MenuAction::OpenPluginsPanel,
        ] {
            assert!(view.iter().any(|e| e.action == Some(a)), "missing {a:?}");
        }
        assert!(view.iter().find(|e| e.action == Some(MenuAction::OpenChatsPanel)).unwrap().checked);
        assert!(!view.iter().find(|e| e.action == Some(MenuAction::OpenSearchPanel)).unwrap().checked);
        mc.active_panel = Some(SidePanel::Debug);
        let view = entries(&mc, MenuId::View);
        assert!(view.iter().find(|e| e.action == Some(MenuAction::OpenDebugPanel)).unwrap().checked);
        assert!(!view.iter().find(|e| e.action == Some(MenuAction::OpenChatsPanel)).unwrap().checked);
        // Sidebar closed → nothing checked.
        mc.active_panel = None;
        mc.sidebar_open = false;
        let view = entries(&mc, MenuId::View);
        assert!(view.iter().filter(|e| e.checked).count() == 0);

        // Go menu: problem navigation only enabled when there are problems.
        let go = entries(&mc, MenuId::Go);
        assert!(!go.iter().find(|e| e.action == Some(MenuAction::NextProblem)).unwrap().enabled);
        mc.problems_count = 3;
        let go = entries(&mc, MenuId::Go);
        assert!(go.iter().find(|e| e.action == Some(MenuAction::NextProblem)).unwrap().enabled);
        assert!(go.iter().find(|e| e.action == Some(MenuAction::PrevProblem)).unwrap().enabled);

        // Run menu states follow the debug session state.
        let run = entries(&mc, MenuId::Run);
        assert!(run.iter().find(|e| e.action == Some(MenuAction::DebugStart)).unwrap().enabled);
        assert!(!run.iter().find(|e| e.action == Some(MenuAction::DebugStop)).unwrap().enabled);
        assert!(!run.iter().find(|e| e.action == Some(MenuAction::DebugNext)).unwrap().enabled);
        mc.has_debug = true;
        mc.debug_state = "stopped".into();
        let run = entries(&mc, MenuId::Run);
        assert!(run.iter().find(|e| e.action == Some(MenuAction::DebugStart)).unwrap().enabled);
        assert!(run.iter().find(|e| e.action == Some(MenuAction::DebugStop)).unwrap().enabled);
        assert!(run.iter().find(|e| e.action == Some(MenuAction::DebugNext)).unwrap().enabled);
        mc.debug_state = "running".into();
        let run = entries(&mc, MenuId::Run);
        assert!(!run.iter().find(|e| e.action == Some(MenuAction::DebugStart)).unwrap().enabled);
        assert!(run.iter().find(|e| e.action == Some(MenuAction::DebugStop)).unwrap().enabled);
        assert!(!run.iter().find(|e| e.action == Some(MenuAction::DebugNext)).unwrap().enabled);

        // Overflow lists exactly the menus that are not visible.
        let over = entries(&mc, MenuId::Overflow);
        let hidden: Vec<MenuId> = over.iter().filter_map(|e| e.switch_to).collect();
        assert_eq!(hidden, vec![MenuId::Run, MenuId::Terminal, MenuId::Help]);

        // Every top-level menu yields at least one command.
        for id in TOP_LEVEL {
            assert!(entries(&mc, id).iter().any(|e| !e.separator && e.action.is_some()), "empty menu {id:?}");
        }
    }
}
