//! Title-bar menus (File · Edit · Run · Help) plus the `…` overflow holding the trailing
//! menus when the window is too narrow to show them all.
//!
//! The top-level text buttons are drawn inside the self-drawn title bar
//! (`titlebar::draw`), which records their screen rects in `NativeApp::menu_title_rects`.
//! The open drop-down is drawn from here as an `Order::Foreground` area so it floats above
//! the rest of the UI. Edit-menu commands never steal keyboard focus from the editor: the
//! last focused widget is restored at the start of the next frame and the keys / clipboard
//! viewport commands are delivered then (same approach as round 24).

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, CursorIcon, FontId, Margin, Modifiers, Rect, Stroke};

use crate::app::{ActivityTab, Dialog, Menu, NativeApp, ProjectAction, SearchScope, SettingsPage, TabKind};
use crate::i18n::t;

/// Every real top-level menu, in title-bar order (the `…` overflow is derived from this).
pub const TOP_LEVEL: [Menu; 4] = [Menu::File, Menu::Edit, Menu::Run, Menu::Help];

/// Localized title of a top-level menu.
pub fn title(menu: Menu) -> String {
    t(match menu {
        Menu::File => "File",
        Menu::Edit => "Edit",
        Menu::Run => "Run",
        Menu::Help => "Help",
        Menu::Overflow => "More",
    })
}

/// Commands reachable from the menu bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuAction {
    NewChat,
    OpenWorkspace,
    SessionDefaults,
    WorkspaceTrust,
    Save,
    CloseTab,
    Settings,
    Quit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    FindInFiles,
    Build,
    Run,
    Test,
    DebugStart,
    DebugStop,
    DebugNext,
    DebugStepIn,
    DebugStepOut,
    OpenDebugWindow,
    OpenExternalTerminal,
    OpenProblems,
    OpenEventsOutput,
    HostStatus,
    GitHubRepo,
    About,
}

/// One row of a drop-down menu (a command, or a separator when `separator` is true).
#[derive(Clone, Debug, Default)]
pub struct MenuEntry {
    pub label: String,
    pub shortcut: String,
    pub enabled: bool,
    pub action: Option<MenuAction>,
    /// Overflow entries: open this top-level menu instead of running a command.
    pub switch_to: Option<Menu>,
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

/// Snapshot of the app state that decides menu item enablement and the overflow contents.
#[derive(Clone, Debug, Default)]
pub struct MenuCtx {
    pub has_active_file: bool,
    pub close_tab_enabled: bool,
    pub debug_state: String,
    pub has_debug: bool,
    /// Top-level menus that fit in the title bar (plus `Overflow` when it is shown).
    pub visible: Vec<Menu>,
}

impl MenuCtx {
    pub fn from_app(app: &NativeApp) -> Self {
        Self {
            has_active_file: app.tabs.iter().any(|t| t.id == app.active_tab && t.kind == TabKind::File),
            close_tab_enabled: app.active_tab != "agent",
            debug_state: app.debug_state.get("state").and_then(|v| v.as_str()).unwrap_or("idle").to_string(),
            has_debug: app.debug_state.get("active_id").and_then(|v| v.as_str()).is_some(),
            visible: app.menu_title_rects.iter().map(|(m, _)| *m).collect(),
        }
    }
}

/// The entries of `menu`, reflecting the current app / debug state.
pub fn entries(mc: &MenuCtx, menu: Menu) -> Vec<MenuEntry> {
    let dbg_state = mc.debug_state.as_str();
    let has_debug = mc.has_debug;
    let stopped = dbg_state == "stopped";
    match menu {
        Menu::File => vec![
            MenuEntry::cmd("New chat", "", MenuAction::NewChat),
            MenuEntry::cmd("Open workspace…", "", MenuAction::OpenWorkspace),
            MenuEntry::sep(),
            MenuEntry::cmd("New session settings…", "", MenuAction::SessionDefaults),
            MenuEntry::cmd("Workspace trust & configuration…", "", MenuAction::WorkspaceTrust),
            MenuEntry::sep(),
            MenuEntry::cmd("Save", &sc("Ctrl+S"), MenuAction::Save).enabled(mc.has_active_file),
            MenuEntry::cmd("Close tab", "", MenuAction::CloseTab).enabled(mc.close_tab_enabled),
            MenuEntry::sep(),
            MenuEntry::cmd("Settings…", &sc("Ctrl+,"), MenuAction::Settings),
            MenuEntry::cmd("Exit", "", MenuAction::Quit),
        ],
        Menu::Edit => vec![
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
        Menu::Run => vec![
            MenuEntry::cmd("Compile", "", MenuAction::Build),
            MenuEntry::cmd("Run", "", MenuAction::Run),
            MenuEntry::cmd("Test", "", MenuAction::Test),
            MenuEntry::sep(),
            MenuEntry::cmd("Start / Continue Debugging", &sc("F5"), MenuAction::DebugStart).enabled(!(has_debug && dbg_state == "running")),
            MenuEntry::cmd("Stop Debugging", &sc("Shift+F5"), MenuAction::DebugStop).enabled(has_debug),
            MenuEntry::cmd("Step Over", &sc("F10"), MenuAction::DebugNext).enabled(stopped),
            MenuEntry::cmd("Step Into", &sc("F11"), MenuAction::DebugStepIn).enabled(stopped),
            MenuEntry::cmd("Step Out", &sc("Shift+F11"), MenuAction::DebugStepOut).enabled(stopped),
            MenuEntry::cmd("Open debug window", "", MenuAction::OpenDebugWindow),
            MenuEntry::cmd("Open external terminal", "", MenuAction::OpenExternalTerminal),
            MenuEntry::sep(),
            MenuEntry::cmd("Problems…", &sc("Ctrl+Shift+M"), MenuAction::OpenProblems),
            MenuEntry::cmd("Events & output…", "", MenuAction::OpenEventsOutput),
        ],
        Menu::Help => vec![
            MenuEntry::cmd("Host, balance & session…", "", MenuAction::HostStatus),
            MenuEntry::sep(),
            MenuEntry::cmd("GitHub repository", "", MenuAction::GitHubRepo),
            MenuEntry::cmd("About Tea", "", MenuAction::About),
        ],
        Menu::Overflow => TOP_LEVEL
            .iter()
            .filter(|m| !mc.visible.contains(m))
            .map(|m| MenuEntry { label: title(*m), switch_to: Some(*m), enabled: true, ..MenuEntry::default() })
            .collect(),
    }
}

/// Draw the open drop-down menu (if any). Called from the title bar after the top-level
/// buttons recorded their rects.
pub fn draw_popup(app: &mut NativeApp, ctx: &egui::Context, bar_rect: Rect) {
    let Some(menu) = app.menu_open else {
        app.menu_popup_rect = None;
        app.menu_item_hits.clear();
        return;
    };
    // A menu opened from the `…` overflow anchors under the overflow button.
    let anchor = app
        .menu_title_rects
        .iter()
        .find(|(m, _)| *m == menu)
        .map(|(_, r)| *r)
        .or_else(|| app.menu_title_rects.iter().find(|(m, _)| *m == Menu::Overflow).map(|(_, r)| *r));
    let Some(anchor) = anchor else {
        app.menu_popup_rect = None;
        app.menu_item_hits.clear();
        return;
    };
    let list = entries(&MenuCtx::from_app(app), menu);
    if list.is_empty() {
        app.menu_popup_rect = None;
        app.menu_item_hits.clear();
        return;
    }
    let pal = app.theme.palette();
    let font = FontId::proportional(12.5);
    let sfont = FontId::proportional(11.0);
    let mut content_w = 196.0_f32;
    for e in &list {
        if e.separator {
            continue;
        }
        let lw = ctx.fonts_mut(|f| f.layout_no_wrap(e.label.clone(), font.clone(), Color32::WHITE).size().x);
        let sw =
            if e.shortcut.is_empty() { 0.0 } else { ctx.fonts_mut(|f| f.layout_no_wrap(e.shortcut.clone(), sfont.clone(), Color32::WHITE).size().x) + 26.0 };
        content_w = content_w.max(lw + sw + 28.0);
    }
    let w = content_w.min(460.0);
    let x = anchor.left().min(bar_rect.right() - w - 6.0).max(bar_rect.left() + 6.0);
    let pos = pos2(x, bar_rect.bottom() + 1.0);
    let mut chosen: Option<MenuAction> = None;
    let mut switch: Option<Menu> = None;
    let mut hits: Vec<(Option<MenuAction>, Rect)> = Vec::new();
    let area = egui::Area::new(egui::Id::new("tea-menu-popup")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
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
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), egui::Sense::click());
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
                    ui.painter().text(pos2(rect.left() + 10.0, rect.center().y), Align2::LEFT_CENTER, e.label.clone(), font.clone(), fg);
                    if !e.shortcut.is_empty() {
                        ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, e.shortcut.clone(), sfont.clone(), pal.muted);
                    }
                    if hover {
                        ctx.set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if resp.clicked() && e.enabled {
                        if let Some(m) = e.switch_to {
                            switch = Some(m);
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
    if let Some(m) = switch {
        app.menu_open = Some(m);
        ctx.request_repaint();
    }
    if let Some(action) = chosen {
        app.menu_open = None;
        execute(app, action, ctx);
    }
}

/// Queue a key press + release for the focused text editor (undo / redo / select all)
/// and ask the next frame to restore the editor focus that the menu click surrendered.
fn queue_edit_key(app: &mut NativeApp, key: egui::Key, modifiers: Modifiers) {
    app.focus_restore = true;
    app.pending_edit_keys.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    app.pending_edit_keys.push(egui::Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
}

fn open_settings(app: &mut NativeApp, ctx: &egui::Context) {
    app.settings_open = true;
    app.settings_page = SettingsPage::Appearance;
    app.refresh_profiles();
    app.refresh_trust();
    app.model_popup = false;
    app.ws_popup = false;
    app.ctx_popup = false;
    crate::ui::overlays::raise_window(ctx, "settings");
}

fn open_dialog(app: &mut NativeApp, ctx: &egui::Context, dlg: Dialog, tab: ActivityTab) {
    app.settings_open = false;
    app.model_popup = false;
    app.ws_popup = false;
    app.ctx_popup = false;
    app.dialog_tab = tab;
    app.dialog = Some(dlg);
    crate::ui::overlays::raise_window(ctx, crate::ui::overlays::dialog_window_id(dlg));
}

/// Open `url` in the system default browser.
pub fn open_url(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("cmd").args(["/C", "start", "", url]).creation_flags(CREATE_NO_WINDOW).spawn().map(|_| ()).map_err(|e| format!("cmd: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn().map(|_| ()).map_err(|e| format!("open: {e}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn().map(|_| ()).map_err(|e| format!("xdg-open: {e}"))
    }
}

/// Run a menu command.
pub fn execute(app: &mut NativeApp, action: MenuAction, ctx: &egui::Context) {
    match action {
        MenuAction::NewChat => app.new_chat(),
        MenuAction::OpenWorkspace => {
            app.set_active_tab("agent");
            app.ws_popup = true;
            app.ws_path_input = app.state.workspace.clone();
            app.model_popup = false;
            app.ctx_popup = false;
        }
        MenuAction::SessionDefaults => open_dialog(app, ctx, Dialog::SessionDefaults, ActivityTab::Problems),
        MenuAction::WorkspaceTrust => {
            app.refresh_trust();
            app.refresh_persisted_approvals();
            open_dialog(app, ctx, Dialog::Trust, ActivityTab::Problems);
        }
        MenuAction::Save => app.save_active_file(),
        MenuAction::CloseTab => {
            let id = app.active_tab.clone();
            if id != "agent" {
                app.close_tab(&id);
            }
        }
        MenuAction::Settings => open_settings(app, ctx),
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
            // `RequestPaste` only delivers clipboard TEXT (eframe reads the text clipboard
            // and emits nothing for image-only clipboards), so when the composer is the
            // paste target try to attach a clipboard image first and only fall back to the
            // text-paste command when there is no image.
            let composer = egui::Id::new("composer-input");
            let composer_target = ctx.memory(|m| m.has_focus(composer)) || app.last_text_focus == Some(composer);
            if !(composer_target && app.attach_clipboard_image(ctx)) {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
        }
        MenuAction::SelectAll => queue_edit_key(app, egui::Key::A, Modifiers::COMMAND),
        MenuAction::FindInFiles => {
            app.search.scope = SearchScope::Content;
            app.search.focus = true;
            app.search.hide_dropdown = false;
            app.search.active = 0;
        }
        MenuAction::Build => app.run_project_action(ProjectAction::Build),
        MenuAction::Run => app.run_project_action(ProjectAction::Run),
        MenuAction::Test => app.run_project_action(ProjectAction::Test),
        MenuAction::DebugStart => crate::ui::debug_shortcut(app, true, false, false, false, false),
        MenuAction::DebugStop => crate::ui::debug_shortcut(app, false, true, false, false, false),
        MenuAction::DebugNext => crate::ui::debug_shortcut(app, false, false, true, false, false),
        MenuAction::DebugStepIn => crate::ui::debug_shortcut(app, false, false, false, true, false),
        MenuAction::DebugStepOut => crate::ui::debug_shortcut(app, false, false, false, false, true),
        MenuAction::OpenDebugWindow => app.debug_window_open = true,
        MenuAction::OpenExternalTerminal => app.open_external_terminal(),
        MenuAction::OpenProblems => open_dialog(app, ctx, Dialog::Problems, ActivityTab::Problems),
        MenuAction::OpenEventsOutput => open_dialog(app, ctx, Dialog::EventsOutput, ActivityTab::Events),
        MenuAction::HostStatus => open_dialog(app, ctx, Dialog::HostStatus, ActivityTab::Problems),
        MenuAction::GitHubRepo => {
            if let Err(e) = open_url("https://github.com/JiuQing1134/tea") {
                app.state.toast("error", e);
            }
        }
        MenuAction::About => open_dialog(app, ctx, Dialog::HostStatus, ActivityTab::Problems),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_level_menus_have_expected_entries() {
        let mut mc = MenuCtx { visible: vec![Menu::File, Menu::Edit, Menu::Run, Menu::Help], ..MenuCtx::default() };

        let file = entries(&mc, Menu::File);
        assert!(file.iter().any(|e| e.action == Some(MenuAction::NewChat)));
        assert!(file.iter().any(|e| e.action == Some(MenuAction::SessionDefaults)));
        assert!(file.iter().any(|e| e.action == Some(MenuAction::WorkspaceTrust)));
        assert!(file.iter().any(|e| e.action == Some(MenuAction::Quit)));
        assert!(file.iter().any(|e| e.separator));
        assert!(!file.iter().find(|e| e.action == Some(MenuAction::Save)).unwrap().enabled);
        assert!(!file.iter().find(|e| e.action == Some(MenuAction::CloseTab)).unwrap().enabled);
        mc.has_active_file = true;
        mc.close_tab_enabled = true;
        let file = entries(&mc, Menu::File);
        assert!(file.iter().find(|e| e.action == Some(MenuAction::Save)).unwrap().enabled);
        assert!(file.iter().find(|e| e.action == Some(MenuAction::CloseTab)).unwrap().enabled);

        let edit = entries(&mc, Menu::Edit);
        for a in [MenuAction::Undo, MenuAction::Redo, MenuAction::Cut, MenuAction::Copy, MenuAction::Paste, MenuAction::SelectAll, MenuAction::FindInFiles] {
            assert!(edit.iter().any(|e| e.action == Some(a)), "missing {a:?}");
        }

        let run = entries(&mc, Menu::Run);
        for a in [
            MenuAction::Build,
            MenuAction::Run,
            MenuAction::Test,
            MenuAction::DebugStart,
            MenuAction::DebugStop,
            MenuAction::DebugNext,
            MenuAction::DebugStepIn,
            MenuAction::DebugStepOut,
            MenuAction::OpenDebugWindow,
            MenuAction::OpenExternalTerminal,
            MenuAction::OpenProblems,
            MenuAction::OpenEventsOutput,
        ] {
            assert!(run.iter().any(|e| e.action == Some(a)), "missing {a:?}");
        }
        // Debug enablement follows the session state.
        assert!(run.iter().find(|e| e.action == Some(MenuAction::DebugStart)).unwrap().enabled);
        assert!(!run.iter().find(|e| e.action == Some(MenuAction::DebugStop)).unwrap().enabled);
        assert!(!run.iter().find(|e| e.action == Some(MenuAction::DebugNext)).unwrap().enabled);
        mc.has_debug = true;
        mc.debug_state = "stopped".into();
        let run = entries(&mc, Menu::Run);
        assert!(run.iter().find(|e| e.action == Some(MenuAction::DebugStart)).unwrap().enabled);
        assert!(run.iter().find(|e| e.action == Some(MenuAction::DebugStop)).unwrap().enabled);
        assert!(run.iter().find(|e| e.action == Some(MenuAction::DebugNext)).unwrap().enabled);
        mc.debug_state = "running".into();
        let run = entries(&mc, Menu::Run);
        assert!(!run.iter().find(|e| e.action == Some(MenuAction::DebugStart)).unwrap().enabled);
        assert!(!run.iter().find(|e| e.action == Some(MenuAction::DebugNext)).unwrap().enabled);

        let help = entries(&mc, Menu::Help);
        for a in [MenuAction::HostStatus, MenuAction::GitHubRepo, MenuAction::About] {
            assert!(help.iter().any(|e| e.action == Some(a)), "missing {a:?}");
        }

        // Overflow lists exactly the menus that are not visible.
        mc.visible = vec![Menu::File, Menu::Edit, Menu::Run, Menu::Overflow];
        let over = entries(&mc, Menu::Overflow);
        let hidden: Vec<Menu> = over.iter().filter_map(|e| e.switch_to).collect();
        assert_eq!(hidden, vec![Menu::Help]);
        mc.visible = vec![Menu::File, Menu::Edit, Menu::Run, Menu::Help];
        assert!(entries(&mc, Menu::Overflow).is_empty());

        for m in TOP_LEVEL {
            assert!(entries(&mc, m).iter().any(|e| !e.separator && e.action.is_some()), "empty menu {m:?}");
        }
    }
}
