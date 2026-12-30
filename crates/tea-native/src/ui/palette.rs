//! Command palette (Ctrl+Shift+P): a single centered floating panel near the top of the
//! main window with a command filter box and at most ten matching commands. Entries reuse
//! existing Tea actions (views, settings pages, dialogs, dock placement, terminal, theme).
//!
//! Keyboard: ↑/↓ move the selection (wrapping), Enter runs it, Esc closes. Clicking a row
//! runs it; clicking outside closes the palette. Rects are recorded on `NativeApp` for the
//! headless UI tests.

use eframe::egui::{self, pos2, vec2, Align2, CornerRadius, FontId, Key, Margin, Modifiers, Rect, RichText, Sense, Stroke};

use crate::app::{ActivityTab, ChatDock, CmdPaletteState, Dialog, LeftView, NativeApp, SettingsPage};
use crate::i18n::{t, tv};
use crate::theme::ThemeId;
use crate::ui;

const PANEL_MIN_W: f32 = 460.0;
const PANEL_MAX_W: f32 = 620.0;
const PANEL_TOP: f32 = 80.0;
const FRAME_PAD: i8 = 10;
const ROW_H: f32 = 28.0;
const MAX_ROWS: usize = 10;
const INPUT_ID: &str = "cmd-palette-input";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CmdAction {
    View(LeftView),
    Settings(SettingsPage),
    NewChat,
    SessionDefaults,
    Trust,
    HostStatus,
    Problems,
    EventsOutput,
    ToggleSidebar,
    CycleTheme,
    DebugWindow,
    ExternalTerminal,
    CompactContext,
    Dock(ChatDock),
}

struct Cmd {
    label: String,
    /// Lowercase English keywords / translations of the label, matched by substring so
    /// commands stay findable in every interface language.
    keywords: String,
    action: CmdAction,
}

fn cmd(label: String, keywords: &str, action: CmdAction) -> Cmd {
    Cmd { label, keywords: keywords.to_lowercase(), action }
}

/// Every palette command, in display order for an empty query.
fn commands() -> Vec<Cmd> {
    let mut out = Vec::with_capacity(32);
    for view in LeftView::ALL {
        let name = view.label_key();
        out.push(cmd(
            tv("Go to {view}", &[("view", &t(name))]),
            &format!("go to {name} go to view navigate open {} {name}", view.key()),
            CmdAction::View(view),
        ));
    }
    out.push(cmd(t("Open settings"), "open settings settings preferences configuration options", CmdAction::Settings(SettingsPage::Home)));
    out.push(cmd(
        tv("Settings: {page}", &[("page", &t("Appearance & language"))]),
        "settings: appearance & language settings appearance language theme colour color palette",
        CmdAction::Settings(SettingsPage::Appearance),
    ));
    out.push(cmd(
        tv("Settings: {page}", &[("page", &t("Models & API"))]),
        "settings: models & api settings models api providers keys openai anthropic endpoints",
        CmdAction::Settings(SettingsPage::Providers),
    ));
    out.push(cmd(
        tv("Settings: {page}", &[("page", &t("Prompts"))]),
        "settings: prompts settings prompts templates",
        CmdAction::Settings(SettingsPage::Prompts),
    ));
    out.push(cmd(t("New chat"), "new chat new chat conversation session", CmdAction::NewChat));
    out.push(cmd(t("New session settings…"), "new session settings… new session settings defaults", CmdAction::SessionDefaults));
    out.push(cmd(t("Workspace trust & configuration…"), "workspace trust & configuration… workspace trust configuration", CmdAction::Trust));
    out.push(cmd(t("Host, balance & session…"), "host, balance & session… host balance session status", CmdAction::HostStatus));
    out.push(cmd(t("Problems…"), "problems… problems diagnostics errors warnings", CmdAction::Problems));
    out.push(cmd(t("Events & output…"), "events & output… events output logs", CmdAction::EventsOutput));
    out.push(cmd(t("Toggle sidebar"), "toggle sidebar toggle sidebar show hide collapse expand", CmdAction::ToggleSidebar));
    out.push(cmd(t("Cycle theme"), "cycle theme cycle theme next colour color appearance dark light", CmdAction::CycleTheme));
    out.push(cmd(t("Open debug window"), "open debug window open debug window debugger", CmdAction::DebugWindow));
    out.push(cmd(t("Open external terminal"), "open external terminal open external terminal shell", CmdAction::ExternalTerminal));
    out.push(cmd(t("Compact now"), "compact context now compact now context compress", CmdAction::CompactContext));
    out.push(cmd(t("Dock chat to main area"), "dock chat to main area dock chat main area center", CmdAction::Dock(ChatDock::Main)));
    out.push(cmd(t("Dock chat to sidebar"), "dock chat to sidebar dock chat sidebar", CmdAction::Dock(ChatDock::Sidebar)));
    out.push(cmd(t("Float chat"), "float chat float chat window detach undock dock", CmdAction::Dock(ChatDock::Float)));
    out
}

/// Indices into `cmds` matching `query` (case-insensitive substring over the label and
/// keywords; an empty query matches every command).
fn matching(cmds: &[Cmd], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    cmds.iter().enumerate().filter_map(|(i, c)| (q.is_empty() || c.label.to_lowercase().contains(&q) || c.keywords.contains(&q)).then_some(i)).collect()
}

/// Next theme in [`ThemeId::ALL`] order, wrapping around.
fn next_theme(current: ThemeId) -> ThemeId {
    let all = ThemeId::ALL;
    match all.iter().position(|t| *t == current) {
        Some(i) => all[(i + 1) % all.len()],
        None => all[0],
    }
}

fn close_state(app: &mut NativeApp) {
    app.cmd_palette = None;
    app.cmd_palette_rect = None;
    app.cmd_palette_row_rects.clear();
}

/// Close the palette (Esc, or any programmatic dismissal).
pub(crate) fn close(app: &mut NativeApp) {
    close_state(app);
}

/// Open the palette with an empty query, or re-focus the input when it is already open.
/// Opening dismisses transient popovers / menus so the palette floats over a calm surface.
/// A blocking modal (pending approval/question/consent prompt, delete-chat confirmation or
/// unsaved-changes confirmation) sits above the palette, so the palette refuses to open
/// while one is active and closes any palette that is already open.
pub(crate) fn open(app: &mut NativeApp, ctx: &egui::Context) {
    if app.blocking_modal_active() {
        close_state(app);
        return;
    }
    app.menu_open = None;
    app.model_popup = false;
    app.ws_popup = false;
    app.ctx_popup = false;
    app.policy_popup = false;
    app.subagent_popup = false;
    app.search.hide_dropdown = true;
    app.search.focus = false;
    match app.cmd_palette.as_mut() {
        Some(st) => st.focus_input = true,
        None => {
            app.cmd_palette = Some(CmdPaletteState { query: String::new(), sel: 0, focus_input: true, opened_at: ctx.input(|i| i.time) });
        }
    }
    ctx.request_repaint();
}

fn execute(app: &mut NativeApp, action: CmdAction, ctx: &egui::Context) {
    match action {
        CmdAction::View(view) => crate::ui::sidebar::select_view(app, view, ctx),
        CmdAction::Settings(page) => open_settings_page(app, page, ctx),
        CmdAction::NewChat => app.new_chat(),
        CmdAction::SessionDefaults => app.open_dialog(ctx, Dialog::SessionDefaults, ActivityTab::Problems),
        CmdAction::Trust => {
            app.refresh_trust();
            app.refresh_persisted_approvals();
            app.open_dialog(ctx, Dialog::Trust, ActivityTab::Problems);
        }
        CmdAction::HostStatus => app.open_dialog(ctx, Dialog::HostStatus, ActivityTab::Problems),
        CmdAction::Problems => {
            app.open_dialog(ctx, Dialog::Problems, ActivityTab::Problems);
            app.dialog_tab = ActivityTab::Problems;
        }
        CmdAction::EventsOutput => {
            app.open_dialog(ctx, Dialog::EventsOutput, ActivityTab::Events);
            app.dialog_tab = ActivityTab::Events;
        }
        CmdAction::ToggleSidebar => {
            app.sidebar_open = !app.sidebar_open;
            app.save_settings();
        }
        CmdAction::CycleTheme => {
            let next = next_theme(app.theme);
            app.set_theme(next, ctx);
        }
        CmdAction::DebugWindow => app.debug_window_open = true,
        CmdAction::ExternalTerminal => app.open_external_terminal(),
        CmdAction::CompactContext => {
            let _ = app.compact_context();
        }
        CmdAction::Dock(dock) => app.set_chat_dock(dock, ctx),
    }
}

fn open_settings_page(app: &mut NativeApp, page: SettingsPage, ctx: &egui::Context) {
    app.settings_open = true;
    app.settings_page = page;
    app.model_popup = false;
    app.ws_popup = false;
    app.ctx_popup = false;
    app.refresh_profiles();
    app.refresh_trust();
    crate::ui::overlays::raise_window(ctx, "settings");
}

pub(crate) fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    app.cmd_palette_rect = None;
    app.cmd_palette_row_rects.clear();
    // Blocking modals render above the palette (fail-closed): never draw or execute the
    // palette while one is active, and close a palette that was open when one appeared.
    if app.blocking_modal_active() {
        close_state(app);
        return;
    }
    let Some(mut st) = app.cmd_palette.take() else { return };
    let pal = app.theme.palette();

    // Esc is handled by the single Esc dispatcher (`ui::dispatch_escape`) before this draw.

    // Consume navigation keys before the TextEdit is drawn so the input never moves its
    // caret / inserts a newline instead of driving the list.
    let (down, up, enter) = ctx.input_mut(|i| {
        let down = super::consume_key_exact(&mut i.events, Modifiers::NONE, Key::ArrowDown);
        let up = super::consume_key_exact(&mut i.events, Modifiers::NONE, Key::ArrowUp);
        let enter = super::consume_key_exact(&mut i.events, Modifiers::NONE, Key::Enter);
        (down, up, enter)
    });
    let cmds = commands();
    let mut hits = matching(&cmds, &st.query);
    if hits.is_empty() {
        st.sel = 0;
    } else {
        st.sel = st.sel.min(hits.len() - 1);
        if down {
            st.sel = (st.sel + 1) % hits.len();
        }
        if up {
            st.sel = (st.sel + hits.len() - 1) % hits.len();
        }
    }
    if enter {
        if let Some(&ci) = hits.get(st.sel) {
            let action = cmds[ci].action;
            close_state(app);
            execute(app, action, ctx);
            return;
        }
    }

    let screen = ctx.content_rect();
    let panel_w = (screen.width() * 0.42).clamp(PANEL_MIN_W, PANEL_MAX_W).min((screen.width() - 16.0).max(280.0));
    let inner_w = (panel_w - 2.0 * FRAME_PAD as f32).max(120.0);
    let x = screen.center().x - panel_w * 0.5;
    let y = screen.top() + PANEL_TOP;
    let avail_h = (screen.bottom() - y - 12.0).max(120.0);
    let max_rows = (((avail_h - 62.0) / ROW_H).floor() as usize).clamp(1, MAX_ROWS);

    let input_id = egui::Id::new(INPUT_ID);

    let mut clicked: Option<usize> = None;
    let mut row_rects: Vec<(usize, Rect)> = Vec::new();
    let area =
        egui::Area::new(egui::Id::new("cmd-palette")).order(egui::Order::Foreground).fixed_pos(pos2(x, y)).movable(false).constrain(false).show(ctx, |ui| {
            egui::Frame::new()
                .fill(pal.surface)
                .stroke(Stroke::new(1.0_f32, pal.border_strong))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(FRAME_PAD))
                .shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: pal.shadow_color() })
                .show(ui, |ui| {
                    ui.set_width(inner_w);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut st.query)
                            .id(input_id)
                            .hint_text(RichText::new(t("Type a command…")).size(13.0).color(pal.placeholder))
                            .font(FontId::proportional(13.5))
                            .text_color(pal.text)
                            .desired_width(inner_w)
                            .margin(Margin::symmetric(8, 6)),
                    );
                    if st.focus_input {
                        resp.request_focus();
                        st.focus_input = false;
                    }
                    if resp.changed() {
                        st.sel = 0;
                        hits = matching(&cmds, &st.query);
                    }
                    ui.add_space(6.0);
                    if hits.is_empty() {
                        ui.add_space(4.0);
                        ui.label(RichText::new(t("No matching commands")).size(11.5).color(pal.muted));
                        ui.add_space(4.0);
                    } else {
                        st.sel = st.sel.min(hits.len() - 1);
                        let visible = max_rows.min(hits.len());
                        let start = st.sel.saturating_sub(visible - 1);
                        for row in 0..visible {
                            let idx = start + row;
                            let Some(&ci) = hits.get(idx) else { break };
                            let (rect, row_resp) = ui.allocate_exact_size(vec2(inner_w, ROW_H), Sense::click());
                            let selected = idx == st.sel;
                            if selected || row_resp.hovered() {
                                ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), CornerRadius::same(7), pal.selected);
                            }
                            if selected {
                                let bar = Rect::from_min_size(pos2(rect.left() + 1.0, rect.top() + 5.0), vec2(2.5, rect.height() - 10.0));
                                ui.painter().rect_filled(bar, CornerRadius::same(2), pal.primary);
                            }
                            let label = ui::truncate_width(ui.painter(), &cmds[ci].label, FontId::proportional(12.5), (inner_w - 24.0).max(40.0));
                            ui.painter().text(
                                pos2(rect.left() + 12.0, rect.center().y),
                                Align2::LEFT_CENTER,
                                label,
                                FontId::proportional(12.5),
                                if selected { pal.text } else { pal.text_2 },
                            );
                            ui::hand_cursor(ui, &row_resp);
                            ui::accessible_button(&row_resp, cmds[ci].label.clone());
                            row_rects.push((idx, rect));
                            if row_resp.clicked() {
                                clicked = Some(idx);
                            }
                        }
                    }
                });
        });
    let panel_rect = area.response.rect;
    app.cmd_palette_rect = Some(panel_rect);
    app.cmd_palette_row_rects = row_rects;

    if let Some(idx) = clicked {
        if let Some(&ci) = hits.get(idx) {
            let action = cmds[ci].action;
            close_state(app);
            execute(app, action, ctx);
            return;
        }
    }
    let outside = ctx.input(|i| {
        i.pointer.any_click().then(|| i.pointer.interact_pos()).flatten().map(|p| i.time > st.opened_at && !panel_rect.contains(p)).unwrap_or(false)
    });
    if outside {
        close_state(app);
        return;
    }
    app.cmd_palette = Some(st);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_is_case_insensitive_substring_over_label_and_keywords() {
        let cmds = commands();
        let files = matching(&cmds, "FILES");
        assert!(files.iter().any(|&i| cmds[i].action == CmdAction::View(LeftView::Files)), "Go to Files is reachable by its English keywords");
        let problems = matching(&cmds, "problems");
        assert!(problems.iter().any(|&i| cmds[i].action == CmdAction::Problems));
        let dock = matching(&cmds, "dock chat");
        assert_eq!(dock.len(), 2, "both dock-to-main and dock-to-sidebar match 'dock chat'");
        assert_eq!(matching(&cmds, "zzz-no-such-command").len(), 0);
        assert_eq!(matching(&cmds, "   ").len(), cmds.len(), "an empty query lists every command");
        // Every view has a command.
        for v in LeftView::ALL {
            assert!(cmds.iter().any(|c| c.action == CmdAction::View(v)), "missing view command for {v:?}");
        }
    }

    #[test]
    fn next_theme_cycles_through_all_themes_and_wraps() {
        assert_eq!(next_theme(ThemeId::Light), ThemeId::Cream);
        assert_eq!(next_theme(ThemeId::Cream), ThemeId::Green);
        assert_eq!(next_theme(ThemeId::Green), ThemeId::Black);
        assert_eq!(next_theme(ThemeId::Black), ThemeId::Light);
    }
}
