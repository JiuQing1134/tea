//! Main chat column: top bar (title + tabs), welcome screen, timeline (messages, tool
//! cards, plan, notices, streaming), composer with its popovers (workspace, context,
//! model picker).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Id, Key, Layout, Margin, Modifiers, Pos2, Rect, RichText, Sense,
    Stroke, Ui, UiBuilder,
};
use serde_json::Value;

use crate::app::{ChatDock, ComposerMode, NativeApp, ProfileView, SettingsPage, TabKind};
use crate::i18n::{t, tv};
use crate::icons::{self, Icon};
use crate::state::{ChatState, Item, NoticeLevel, Plan};
use crate::theme::Palette;
use crate::ui::{alpha, btn_state_colors, deepen, markdown, row_button_states, state_button, working, Btn};

pub fn default_model_for_provider(provider: &str) -> &'static str {
    match provider {
        "deepseek" => "deepseek-flash",
        "anthropic" => "claude-sonnet-5-6",
        _ => "",
    }
}

pub fn provider_display(provider: &str) -> String {
    match provider {
        "openai-compatible" => "OpenAI-compatible".into(),
        "deepseek" => "DeepSeek".into(),
        "anthropic" => "Anthropic".into(),
        _ => provider.to_string(),
    }
}

/// True when the active provider is not usable yet (unconfigured, legacy `mock`, a
/// missing profile, or a profile with no saved API key). Drives the welcome-screen
/// configure-provider hint and blocks sending; the desktop app no longer ships a local
/// mock provider.
fn provider_needs_setup(app: &NativeApp) -> bool {
    app.provider_needs_setup()
}

/// Horizontal inset shared by the top bar and the chat column's outer geometry (timeline,
/// queue strip, composer card). Tight padding keeps the conversation and composer close to
/// the sidebar, VS Code-style; `composer_auto_h` mirrors it for the composer's wrap width.
const CHAT_PAD_X: f32 = 8.0;

// ------------------------------------------------------------------ chat dock (grip, header, menu)

/// Size of the square icon buttons in the sidebar / floating chat panel header.
const CHAT_HEADER_BTN: f32 = 24.0;
/// Width of the chat drag grip slot (two columns of three dots).
pub(crate) const CHAT_GRIP_W: f32 = 20.0;

/// Paint the chat dock grip: two columns of three dots inside a 20 px wide slot.
pub(crate) fn paint_chat_grip(painter: &egui::Painter, pal: &Palette, rect: Rect, hot: bool) {
    let col = if hot { pal.text } else { pal.muted };
    let c = rect.center();
    for dx in [-2.5_f32, 2.5] {
        for dy in [-5.0_f32, 0.0, 5.0] {
            painter.circle_filled(pos2(c.x + dx, c.y + dy), 1.3, col);
        }
    }
}

/// Interactive chat drag grip (`Sense::click_and_drag`). Dragging starts a dock drag whose
/// drop zones are painted by `ui::draw_body`; right-clicking opens the dock context menu.
/// Records `rect` in `app.chat_handle_rect` (the active grip for the current dock).
pub(crate) fn chat_grip(app: &mut NativeApp, ui: &mut Ui, id_salt: impl std::hash::Hash, rect: Rect, ctx: &egui::Context) -> egui::Response {
    let pal = app.theme.palette();
    let resp = ui.interact(rect, ui.id().with(id_salt), Sense::click_and_drag());
    crate::ui::accessible_button(&resp, t("Drag to move the chat"));
    let hot = resp.hovered() || resp.is_pointer_button_down_on();
    paint_chat_grip(ui.painter(), pal, rect, hot);
    if resp.dragged() {
        ctx.set_cursor_icon(CursorIcon::Grabbing);
    } else if resp.hovered() {
        ctx.set_cursor_icon(CursorIcon::Grab);
    }
    app.chat_handle_rect = Some(rect);
    if resp.drag_started() {
        app.chat_drag = Some(crate::app::ChatDrag { pointer: resp.interact_pointer_pos().unwrap_or(rect.center()), origin: app.chat_dock });
        app.chat_menu = None;
        ctx.request_repaint();
    } else if resp.dragged() {
        if let Some(drag) = app.chat_drag.as_mut() {
            if let Some(p) = resp.interact_pointer_pos() {
                drag.pointer = p;
            }
        }
        ctx.request_repaint();
    }
    if resp.secondary_clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            open_chat_menu(app, p, ctx);
        }
    }
    resp.on_hover_text(t("Drag to move the chat"))
}

/// Small 24 px icon button used in the sidebar / floating chat panel headers.
pub(crate) fn chat_header_button(ui: &mut Ui, pal: &Palette, rect: Rect, id_salt: &'static str, icon: Icon, tip: &str) -> bool {
    let resp = ui.interact(rect, ui.id().with(id_salt), Sense::click());
    crate::ui::paint_icon_button(ui, pal, rect, &resp, icon, false, tip);
    resp.on_hover_text(tip).clicked()
}

/// Open the chat dock context menu at screen position `pos` (pointer position of the
/// right-click). Closes the other floating menus.
pub(crate) fn open_chat_menu(app: &mut NativeApp, pos: Pos2, ctx: &egui::Context) {
    app.chat_menu = Some(crate::app::ChatMenu { x: pos.x, y: pos.y, opened_at: ctx.input(|i| i.time) });
    app.session_menu = None;
    app.rail_menu = None;
    ctx.request_repaint();
}

/// Request a dock change from a header button. The header is drawn before the surface the
/// chat is moving to, so the change is applied at the start of the next frame by `ui::draw`
/// (applying it mid-frame would draw the chat twice in one frame, in two layers sharing
/// widget ids). `NativeApp::set_chat_dock` performs the actual move + persist.
pub(crate) fn request_chat_dock(app: &mut NativeApp, dock: ChatDock, ctx: &egui::Context) {
    app.pending_chat_dock = Some(dock);
    ctx.request_repaint();
}

/// Header row of the docked chat panel (sidebar bottom and floating window): drag grip,
/// "Chat" title and the dock buttons. `Sidebar`: dock-to-main + float; `Float`: dock-to-main
/// + dock-to-sidebar. Records the grip and button rects on the app for the headless tests.
pub(crate) fn draw_docked_header(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context, dock: ChatDock) {
    let pal = app.theme.palette();
    ui.painter().rect_filled(rect, 0.0, pal.surface);
    ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1.0), rect.max), 0.0, pal.border);
    let cy = rect.center().y;
    let grip = Rect::from_min_size(pos2(rect.left() + 8.0, cy - CHAT_GRIP_W / 2.0), vec2(CHAT_GRIP_W, CHAT_GRIP_W));
    let _ = chat_grip(app, ui, ("chat-panel-grip", dock.key()), grip, ctx);
    let right_reserve = 8.0 + 2.0 * CHAT_HEADER_BTN + 2.0 + 6.0;
    let title_rect = Rect::from_min_max(pos2(grip.right() + 2.0, rect.top()), pos2((rect.right() - right_reserve).max(grip.right() + 2.0), rect.bottom()));
    let title_resp = ui.interact(title_rect, ui.id().with(("chat-panel-title", dock.key())), Sense::click());
    ui.painter().text(pos2(title_rect.left() + 4.0, cy), Align2::LEFT_CENTER, t("Chat"), FontId::proportional(13.0), pal.text);
    if title_resp.secondary_clicked() {
        if let Some(p) = title_resp.interact_pointer_pos() {
            open_chat_menu(app, p, ctx);
        }
    }
    let main_rect =
        Rect::from_center_size(pos2(rect.right() - 8.0 - CHAT_HEADER_BTN / 2.0 - CHAT_HEADER_BTN - 2.0, cy), vec2(CHAT_HEADER_BTN, CHAT_HEADER_BTN));
    let other_rect = Rect::from_center_size(pos2(rect.right() - 8.0 - CHAT_HEADER_BTN / 2.0, cy), vec2(CHAT_HEADER_BTN, CHAT_HEADER_BTN));
    match dock {
        ChatDock::Sidebar => {
            let tip = t("Float chat");
            if chat_header_button(ui, pal, other_rect, "chat-panel-float", Icon::Restore, &tip) {
                request_chat_dock(app, ChatDock::Float, ctx);
            }
            app.chat_dock_float_rect = Some(other_rect);
            let tip = t("Dock chat to main area");
            if chat_header_button(ui, pal, main_rect, "chat-panel-main", Icon::PanelRight, &tip) {
                request_chat_dock(app, ChatDock::Main, ctx);
            }
            app.chat_dock_main_rect = Some(main_rect);
        }
        ChatDock::Float => {
            let tip = t("Dock chat to sidebar");
            if chat_header_button(ui, pal, other_rect, "chat-panel-sidebar", Icon::PanelLeft, &tip) {
                request_chat_dock(app, ChatDock::Sidebar, ctx);
            }
            app.chat_dock_sidebar_rect = Some(other_rect);
            let tip = t("Dock chat to main area");
            if chat_header_button(ui, pal, main_rect, "chat-panel-main", Icon::PanelRight, &tip) {
                request_chat_dock(app, ChatDock::Main, ctx);
            }
            app.chat_dock_main_rect = Some(main_rect);
        }
        ChatDock::Main => {}
    }
}

/// Right-click menu of the chat dock handle / chat tab: "Dock chat to sidebar", "Dock chat
/// to main area", "Float chat" (all go through `NativeApp::set_chat_dock`). Closes on an
/// outside click (Esc is handled in `ui::handle_shortcuts`).
pub fn draw_chat_menu(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(menu) = app.chat_menu.clone() else {
        app.chat_menu_hits.clear();
        return;
    };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let pos = pos2(menu.x.clamp(8.0, (screen.right() - 232.0).max(8.0)), menu.y.clamp(44.0, (screen.bottom() - 150.0).max(44.0)));
    // Close on any click outside the menu.
    let click = ctx.input(|i| if i.pointer.any_click() { i.pointer.interact_pos() } else { None });
    let entries = [(ChatDock::Sidebar, "Dock chat to sidebar"), (ChatDock::Main, "Dock chat to main area"), (ChatDock::Float, "Float chat")];
    let mut action: Option<ChatDock> = None;
    let mut hits: Vec<(ChatDock, Rect)> = Vec::new();
    let area = egui::Area::new(egui::Id::new("chat-dock-menu")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_LG))
            .inner_margin(Margin::same(5))
            .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(200.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    for (dock, key) in entries {
                        let states = row_button_states(pal, pal.text);
                        let row_w = ui.available_width();
                        let resp = state_button(ui, true, pal.muted, states, |ui| {
                            let b = egui::Button::new(RichText::new(t(key)).size(12.0)).corner_radius(CornerRadius::same(6)).min_size(vec2(row_w, 26.0));
                            ui.add(b)
                        });
                        hits.push((dock, resp.rect));
                        if resp.clicked() {
                            action = Some(dock);
                        }
                    }
                });
            });
    });
    app.chat_menu_hits = hits;
    let inside = area.response.rect.contains(click.unwrap_or(pos2(-1.0, -1.0)));
    // The right-click that opened the menu is still in this frame's input: never let it
    // dismiss the menu immediately.
    let opened_now = (ctx.input(|i| i.time) - menu.opened_at).abs() < 1e-6;
    if let Some(dock) = action {
        app.set_chat_dock(dock, ctx);
    } else if click.is_some() && !inside && !opened_now {
        app.chat_menu = None;
    }
}

// ------------------------------------------------------------------ top bar

pub fn draw_topbar(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let cy = rect.center().y;

    // ---- left: optional session chip + file/agent tabs ----
    // No redundant "New chat / Chat" title: chat creation lives in the dedicated Chats view
    // on the activity rail and the tab strip only appears once at least one file tab exists
    // (the lone agent tab is the default view and needs no pill).
    let mut x = rect.left() + CHAT_PAD_X;
    // Dock grip at the far left (before the session chip): drag it onto the sidebar / main
    // area / bottom float strip to move the chat; right-click opens the dock menu. When the
    // chat lives in the sidebar or a floating panel, that panel's own header carries the grip.
    if app.chat_dock == ChatDock::Main {
        let grip = Rect::from_min_size(pos2(x, cy - CHAT_GRIP_W / 2.0), vec2(CHAT_GRIP_W, CHAT_GRIP_W));
        let _ = chat_grip(app, ui, "chat-topbar-grip", grip, ctx);
        x += CHAT_GRIP_W + 6.0;
    }
    let active_tab = app.tabs.iter().find(|t| t.id == app.active_tab).cloned();
    let is_file = active_tab.as_ref().map(|t| t.kind == TabKind::File).unwrap_or(false);
    let split_mode = app.file_mode_split();

    // In split mode the chat always stays visible on the left (even while a file is shown
    // in the right pane), so the session chip stays reachable.
    if split_mode || !is_file {
        if let Some(sid) = app.state.session_id.clone() {
            if app.state.connection == crate::state::Connection::Connected {
                // Show the session's display name (user rename / agent-summarised title,
                // else `session-N`) instead of the raw `ses_…` id; clicking still copies
                // the id to the clipboard.
                let name = app.session_display_names().get(&sid).cloned().unwrap_or_else(|| format!("session-{}", app.sessions.len() + 1));
                let label = crate::ui::truncate_width(ui.painter(), &name, FontId::proportional(11.5), 220.0);
                let chip_font = FontId::proportional(11.5);
                let (cwr, _) = ui.painter().layout_no_wrap(label.clone(), chip_font.clone(), pal.text_2).size().into();
                let cr = Rect::from_min_size(pos2(x, cy - 11.0), vec2(cwr + 16.0, 22.0));
                let resp = ui.interact(cr, ui.id().with("sid-chip"), Sense::click());
                crate::ui::accessible_button(&resp, format!("{} {}", label, t("Copy session id")));
                let pressed = resp.is_pointer_button_down_on();
                let hovered = resp.hovered();
                let bg = if pressed {
                    pal.primary_soft_2
                } else if hovered {
                    pal.primary_soft
                } else {
                    alpha(pal.surface, 180)
                };
                ui.painter().rect_filled(cr, CornerRadius::same(255), bg);
                ui.painter().rect_stroke(
                    cr,
                    CornerRadius::same(255),
                    Stroke::new(1.0_f32, if hovered || pressed { pal.primary } else { pal.border }),
                    egui::StrokeKind::Inside,
                );
                ui.painter().text(cr.center(), Align2::CENTER_CENTER, &label, chip_font, if hovered || pressed { pal.primary_ink } else { pal.text });
                if hovered || pressed {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                let resp = resp.on_hover_text(format!("{name}\n{}", t("Copy session id")));
                if resp.clicked() {
                    app.copy_text(ctx, &sid);
                }
                x += cr.width() + 8.0;
            }
        }
    }

    // Measure the right-side controls (approval bell + problems pill) up front so the tab
    // strip reserves their real width instead of a hard-coded 150 px that large counts could
    // overflow and run underneath.
    let pending = app.state.pending_approvals.len();
    let errors = app.state.problems.iter().filter(|p| p.severity == "error").count();
    let warns = app.state.problems.iter().filter(|p| p.severity == "warning").count();
    let has_problems = app.state.problem_info.is_some() || app.state.problem_unavailable.is_some();
    let text_w = |s: &str| ui.painter().layout_no_wrap(s.to_string(), FontId::proportional(11.5), Color32::WHITE).size().x;
    let bell_label = (pending > 0).then(|| format!("{pending}"));
    // 7 px left pad + 13 px bell + 3 px gap + label + 7 px right pad.
    let bell_w = bell_label.as_deref().map(|l| 30.0 + text_w(l)).unwrap_or(0.0);
    let prob_label = has_problems.then(|| if errors == 0 && warns == 0 { "✓ 0".to_string() } else { format!("✕ {errors}  ▲ {warns}") });
    // 10 px pad each side around the measured label.
    let prob_w = prob_label.as_deref().map(|l| text_w(l) + 20.0).unwrap_or(0.0);
    let mut right_reserved = CHAT_PAD_X;
    if pending > 0 {
        right_reserved += bell_w + 8.0;
    }
    if has_problems {
        right_reserved += prob_w;
    }

    // Tabs. Tabs mode: browser-style tabs including the Chat tab (hidden while the lone
    // agent tab is the only tab). Split mode: the chat lives in the left pane, so only the
    // open file tabs are listed and clicking one swaps the right-hand file pane.
    let tabs = app.tabs.clone();
    let show_tabs =
        if split_mode { tabs.iter().any(|t| t.kind == TabKind::File || t.kind == TabKind::Diff || t.kind == TabKind::Catalog) } else { tabs.len() > 1 };
    let mut switch_to: Option<String> = None;
    let mut close_id: Option<String> = None;
    let mut chat_menu_at: Option<Pos2> = None;
    let tab_font = FontId::proportional(12.5);
    for tab in tabs.iter().filter(|_| show_tabs) {
        if split_mode && tab.kind == TabKind::Agent {
            continue;
        }
        let label = if tab.kind == TabKind::Agent { t("Chat") } else { tab.title.clone() };
        let marker_w = match tab.kind {
            TabKind::Agent => 8.0,
            TabKind::File | TabKind::Diff | TabKind::Catalog => 24.0,
        };
        let has_close = tab.kind != TabKind::Agent;
        let dirty = tab.path.as_ref().map(|p| app.files.get(p).map(|b| b.dirty).unwrap_or(false)).unwrap_or(false);
        // Measure the (truncated) title so the dirty dot / close button never overlap it.
        let mut shown = crate::ui::truncate(&label, 24);
        let mut text_w = ui.painter().layout_no_wrap(shown.clone(), tab_font.clone(), pal.text).size().x;
        while text_w > 150.0 && shown.chars().count() > 2 {
            shown = crate::ui::truncate(&shown, shown.chars().count() - 1);
            text_w = ui.painter().layout_no_wrap(shown.clone(), tab_font.clone(), pal.text).size().x;
        }
        let tail_w = if has_close { 6.0 + if dirty { 12.0 } else { 0.0 } + 20.0 } else { 0.0 };
        let w = (10.0 + marker_w + 6.0 + text_w + tail_w + 4.0).max(64.0);
        let tr = Rect::from_min_size(pos2(x, cy - 15.0), vec2(w, 30.0));
        if tr.right() > rect.right() - right_reserved - 8.0 {
            break;
        }
        let active = if split_mode {
            if tab.kind == TabKind::Diff {
                app.active_tab == tab.id
            } else {
                tab.path.is_some() && app.split_file.as_deref() == tab.path.as_deref()
            }
        } else {
            app.active_tab == tab.id
        };
        let resp = ui.interact(tr, ui.id().with(("tab", &tab.id)), Sense::click());
        crate::ui::accessible_button(&resp, format!("{} {label}", t("Switch to")));
        let pressed = resp.is_pointer_button_down_on();
        let hovered = resp.hovered();
        let fill = if active {
            if pressed {
                pal.surface_3
            } else {
                pal.surface
            }
        } else if pressed {
            deepen(pal.surface_3, pal, 0.12)
        } else if hovered {
            pal.surface_3
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            ui.painter().rect_filled(tr, CornerRadius::same(crate::ui::R_MD), fill);
        }
        if active {
            ui.painter().rect_stroke(tr, CornerRadius::same(crate::ui::R_MD), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
        }
        if hovered || pressed {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        // leading marker
        let mc = pos2(tr.left() + 10.0 + marker_w / 2.0, cy);
        match tab.kind {
            TabKind::Agent => {
                ui.painter().circle_filled(mc, 4.0, pal.primary);
            }
            TabKind::File => {
                let ext: String = tab.title.rsplit('.').next().unwrap_or("").chars().take(4).collect::<String>().to_ascii_uppercase();
                let chip = Rect::from_center_size(mc, vec2(24.0, 15.0));
                ui.painter().rect_filled(chip, CornerRadius::same(5), pal.primary_soft);
                ui.painter().text(chip.center(), Align2::CENTER_CENTER, &ext, FontId::proportional(8.0), pal.primary_ink);
            }
            TabKind::Diff => {
                let chip = Rect::from_center_size(mc, vec2(24.0, 15.0));
                ui.painter().rect_filled(chip, CornerRadius::same(5), pal.primary_soft);
                ui.painter().text(chip.center(), Align2::CENTER_CENTER, "DIFF", FontId::proportional(7.5), pal.primary_ink);
            }
            TabKind::Catalog => {
                let chip = Rect::from_center_size(mc, vec2(24.0, 15.0));
                ui.painter().rect_filled(chip, CornerRadius::same(5), pal.primary_soft);
                ui.painter().text(chip.center(), Align2::CENTER_CENTER, "EXT", FontId::proportional(7.5), pal.primary_ink);
            }
        }
        let tcol = if active || hovered || pressed { pal.text } else { pal.text_2 };
        let text_x = tr.left() + 10.0 + marker_w + 6.0;
        ui.painter().text(pos2(text_x, cy), Align2::LEFT_CENTER, shown, tab_font.clone(), tcol);
        if has_close {
            if dirty {
                ui.painter().circle_filled(pos2(tr.right() - 6.0 - 20.0 - 7.0, cy), 3.0, pal.warning);
            }
            let cr = Rect::from_center_size(pos2(tr.right() - 6.0 - 9.0, cy), vec2(18.0, 18.0));
            let cresp = ui.interact(cr, ui.id().with(("tab-close", &tab.id)), Sense::click());
            crate::ui::accessible_button(&cresp, format!("{} {label}", t("Close")));
            let cpress = cresp.is_pointer_button_down_on();
            if cpress {
                ui.painter().rect_filled(cr, CornerRadius::same(6), pal.primary_soft_2);
            } else if cresp.hovered() {
                ui.painter().rect_filled(cr, CornerRadius::same(6), pal.selected);
            }
            let ccol = if cpress {
                pal.primary_ink
            } else if cresp.hovered() {
                pal.text
            } else {
                pal.muted
            };
            icons::draw(ui.painter(), Rect::from_center_size(cr.center(), vec2(10.0, 10.0)), Icon::Close, ccol);
            if cresp.hovered() || cpress {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            if cresp.clicked() {
                close_id = Some(tab.id.clone());
            }
        }
        if resp.clicked() {
            switch_to = Some(tab.id.clone());
        }
        if tab.kind == TabKind::Agent && resp.secondary_clicked() {
            chat_menu_at = resp.interact_pointer_pos();
        }
        x += w + 4.0;
    }
    if let Some(id) = close_id {
        app.close_tab(&id);
    } else if let Some(id) = switch_to {
        app.set_active_tab(&id);
    }
    if let Some(p) = chat_menu_at {
        open_chat_menu(app, p, ctx);
    }

    // ---- right: approval bell, problems ----
    let mut rx = rect.right() - CHAT_PAD_X;
    if let Some(label) = bell_label.as_deref() {
        let w = bell_w;
        let r = Rect::from_center_size(pos2(rx - w / 2.0, cy), vec2(w, 24.0));
        let resp = ui.interact(r, ui.id().with("top-bell"), Sense::click());
        crate::ui::accessible_button(&resp, t("Pending approvals"));
        let pressed = resp.is_pointer_button_down_on();
        let hovered = resp.hovered();
        let bell_bg = if pressed {
            deepen(pal.warning_soft, pal, 0.18)
        } else if hovered {
            deepen(pal.warning_soft, pal, 0.09)
        } else {
            pal.warning_soft
        };
        ui.painter().rect_filled(r, CornerRadius::same(255), bell_bg);
        ui.painter().rect_stroke(
            r,
            CornerRadius::same(255),
            Stroke::new(1.0_f32, alpha(pal.warning, if hovered || pressed { 170 } else { 90 })),
            egui::StrokeKind::Inside,
        );
        // Leading bell glyph + measured count laid out from the pill's left pad (no manual
        // centre offset that undersized multi-digit / wide counts).
        icons::draw(ui.painter(), Rect::from_center_size(pos2(r.left() + 7.0 + 6.5, r.center().y), vec2(13.0, 13.0)), Icon::Bell, pal.warning);
        ui.painter().text(pos2(r.left() + 7.0 + 13.0 + 3.0, r.center().y), Align2::LEFT_CENTER, label, FontId::proportional(11.5), pal.warning);
        if hovered || pressed {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        if resp.on_hover_text(tv("{count} pending approval(s)", &[("count", &pending.to_string())])).clicked() {
            // The modal is always shown while pending; nothing extra to open.
        }
        rx -= w + 8.0;
    }
    if let Some(label) = prob_label {
        let col = if errors > 0 {
            pal.danger
        } else if warns > 0 {
            pal.warning
        } else {
            pal.success
        };
        let w = prob_w;
        let r = Rect::from_center_size(pos2(rx - w / 2.0, cy), vec2(w, 24.0));
        let resp = ui.interact(r, ui.id().with("top-problems"), Sense::click());
        crate::ui::accessible_button(&resp, t("Open Problems"));
        let pressed = resp.is_pointer_button_down_on();
        let hovered = resp.hovered();
        let prob_bg = if pressed {
            deepen(pal.surface_3, pal, 0.12)
        } else if hovered {
            pal.surface_3
        } else {
            pal.surface
        };
        ui.painter().rect_filled(r, CornerRadius::same(255), prob_bg);
        ui.painter().rect_stroke(
            r,
            CornerRadius::same(255),
            Stroke::new(1.0_f32, alpha(col, if hovered || pressed { 170 } else { 90 })),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.5), col);
        if hovered || pressed {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        if resp.on_hover_text(t("Open Problems")).clicked() {
            crate::ui::toggle_problems(app, ctx);
        }
        rx -= w + 8.0;
    }
    let _ = rx;
}

// ------------------------------------------------------------------ chat view

pub fn draw_chat(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    app.link_rects.clear();
    // Geometry record for the headless tests: where the chat body was drawn this frame
    // (main column / split pane / sidebar panel / floating panel). Reset at the start of
    // `ui::draw_body` so a hidden chat reads as `None`.
    app.chat_panel_rect = Some(rect);
    if rect.width() < 140.0 || rect.height() < 90.0 {
        return; // too small to lay out (e.g. while the window is being minimized/resized)
    }
    let pal = app.theme.palette();
    // Composer height auto-fits the wrapped composer text plus the pending-image thumbnail
    // strip (with the previous 134 px default as a floor). Dragging the boundary above the
    // input card stores a manual height in `settings.composer_h` that acts as an additional
    // floor (the composer still grows past it when the draft needs more room); double-click
    // clears it back to pure auto. Clamped so the timeline always keeps some room.
    let max_h = ((rect.height() * 0.68).max(90.0)).min((rect.height() - 100.0).max(90.0));
    let quote_h = composer_quote_total_h(ctx, rect.width() - 2.0 * CHAT_PAD_X, app.state.composer_quote.as_deref());
    let auto_h = composer_auto_h(ctx, rect.width(), &app.composer_text, !app.pending_images.is_empty(), quote_h);
    let auto_h = auto_h.clamp(COMPOSER_MIN_H, max_h.max(COMPOSER_MIN_H));
    let composer_resize_id = egui::Id::new("tea-resize-composer");
    let mut composer_h = match app.settings.composer_h {
        Some(h) => h.max(auto_h).clamp(COMPOSER_MIN_H, max_h.max(COMPOSER_MIN_H)),
        None => auto_h,
    };
    // Track the pointer 1:1 before laying out, so the boundary follows the cursor in the
    // same frame (no one-frame drag_delta lag).
    if let Some(p) = crate::ui::dragging_pointer(ctx, composer_resize_id) {
        composer_h = (rect.bottom() - p.y).clamp(COMPOSER_MIN_H, max_h.max(COMPOSER_MIN_H));
        app.settings.composer_h = Some(composer_h);
    }
    let queue_h = if app.queued_prompts.is_empty() { 0.0 } else { 34.0 };
    let msgs_rect = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - composer_h - queue_h));
    let empty = app.state.items.is_empty() && app.state.stream.is_empty() && app.state.plan.is_none();
    if empty {
        draw_welcome(app, ui, msgs_rect, ctx);
    } else {
        let mut top = msgs_rect.top() + 8.0;
        if app.state.has_older {
            // Only the newest window of a long session was loaded: offer to page
            // in the events before it instead of silently hiding them. The strip is one full
            // `text_button` row (28 px) so the label and the 28 px button share the same centre.
            let strip_h = ui.spacing().interact_size.y.max(28.0);
            let strip = Rect::from_min_max(pos2(msgs_rect.left() + CHAT_PAD_X, top), pos2(msgs_rect.right() - CHAT_PAD_X, top + strip_h));
            let mut sui = ui.new_child(UiBuilder::new().max_rect(strip).layout(Layout::left_to_right(Align::Center)));
            sui.spacing_mut().item_spacing.x = 8.0;
            sui.label(RichText::new(format!("… {}", t("Older events omitted"))).size(11.5).color(pal.muted));
            if crate::ui::text_button(&mut sui, pal, &t("Load older events"), Btn::Soft, true).clicked() {
                app.request_older_events();
            }
            top += strip_h + 4.0;
        }
        let inner = Rect::from_min_max(pos2(msgs_rect.left() + CHAT_PAD_X, top), pos2(msgs_rect.right() - CHAT_PAD_X, msgs_rect.bottom() - 4.0));
        // Decode any user-message image thumbnails before borrowing the timeline state
        // immutably (texture cache lives on the app).
        let image_paths: Vec<String> = app
            .state
            .items
            .iter()
            .filter_map(|it| match it {
                Item::User { images, .. } => Some(images.iter().map(|i| i.path.clone()).collect::<Vec<_>>()),
                _ => None,
            })
            .flatten()
            .collect();
        for path in image_paths {
            let _ = app.texture_for_image(ctx, &path);
        }
        let pal_t = app.theme.palette();
        let model = app.settings.model.clone();
        // Clickable file references inside assistant Markdown: the resolver canonicalizes
        // the workspace root once per frame; clicked links are collected locally (the
        // timeline borrows `app.state` immutably) and opened after the draw scope ends.
        let mut opened_link: Option<markdown::FileLink> = None;
        let mut link_rects: Vec<(markdown::FileLink, Rect)> = Vec::new();
        {
            let link_resolver = markdown::FileLinkResolver::new(app.root_path.as_deref());
            let textures = &app.image_textures;
            let timeline_state = &app.state;
            let mut on_open = |link: markdown::FileLink| {
                opened_link = Some(link);
            };
            let mut link_ctx = markdown::LinkCtx { resolver: Some(&link_resolver), on_open: &mut on_open, rects: Some(&mut link_rects) };
            ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
                // Long histories are virtualized: only the items intersecting the scroll viewport
                // (plus an overscan margin) are laid out each frame, positioned from cached item
                // heights. Short chats and the welcome screen keep the simple full layout.
                if timeline_state.items.len() >= TIMELINE_VIRTUALIZE_MIN {
                    draw_timeline_virtual(ui, pal_t, timeline_state, &model, textures, &mut link_ctx);
                } else {
                    egui::ScrollArea::vertical()
                        .scroll_source(crate::ui::wheel_scroll())
                        .id_salt("chat-scroll")
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            draw_timeline(ui, pal_t, timeline_state, &model, textures, &mut link_ctx);
                        });
                }
            });
        }
        app.link_rects = link_rects;
        if let Some(link) = opened_link {
            if link.line.is_some() {
                let (line, col) = link.line_col();
                app.open_file_at(&link.path, line, col);
            } else {
                app.open_file(&link.path);
            }
            ctx.request_repaint();
        }
    }
    // Queued messages strip sits between the timeline and the composer.
    if queue_h > 0.0 {
        let strip = Rect::from_min_max(
            pos2(rect.left() + CHAT_PAD_X, rect.bottom() - composer_h - queue_h + 2.0),
            pos2(rect.right() - CHAT_PAD_X, rect.bottom() - composer_h - 2.0),
        );
        draw_queue_strip(app, ui, strip);
    }
    // Drag handle on the message/composer boundary: drag up to grow the input area. Inset
    // 12 px inside the composer card edges (CHAT_PAD_X + 12, was 30 with an 18 px card inset).
    let boundary_y = rect.bottom() - composer_h;
    let handle_inset = CHAT_PAD_X + 12.0;
    let handle = Rect::from_min_max(pos2(rect.left() + handle_inset, boundary_y - 4.0), pos2(rect.right() - handle_inset, boundary_y + 4.0));
    let hresp = ui.interact(handle, composer_resize_id, Sense::click_and_drag());
    if hresp.hovered() || hresp.dragged() {
        ctx.set_cursor_icon(CursorIcon::ResizeVertical);
        ui.painter().rect_filled(Rect::from_min_max(pos2(handle.left() + 8.0, boundary_y - 0.5), pos2(handle.right() - 8.0, boundary_y + 0.5)), 0, pal.primary);
    }
    if hresp.double_clicked() {
        app.settings.composer_h = None;
        composer_h = auto_h;
        app.save_settings();
    }
    if hresp.drag_stopped() {
        app.save_settings();
    }
    let comp_rect = Rect::from_min_max(pos2(rect.left() + CHAT_PAD_X, rect.bottom() - composer_h + 6.0), pos2(rect.right() - CHAT_PAD_X, rect.bottom() - 12.0));
    draw_composer(app, ui, comp_rect, ctx);
    draw_popups(app, ctx);
}

// ---- composer auto-height -----------------------------------------------------------------
// Geometry mirrored from `draw_composer` + the `comp_rect` insets in `draw_chat`:
//   `comp_rect` is inset `CHAT_PAD_X` (8 px) left/right (16) and 6 px top / 12 px bottom
//   (18) from the chat pane; `draw_composer` shrinks it by 10 px top/bottom (20) and
//   reserves a 30 px bottom toolbar plus a 4 px gap (34); the TextEdit adds its default
//   2 px top/bottom margin (4). The input rect height is therefore `composer_h - 72`
//   without thumbnails and `composer_h - 130` with the 54 px strip + 4 px gap.
const COMPOSER_FONT_SIZE: f32 = 13.5; // matches the composer TextEdit font / hint size
const COMPOSER_MIN_ROWS: f32 = 2.0; // matches `.desired_rows(2)` on the composer TextEdit
const COMPOSER_CHROME_H: f32 = 76.0; // 18 (card vertical insets: 6 top + 12 bottom) + 20 (inner shrink 10+10) + 34 (toolbar 30+4) + 4 (edit margin)
const COMPOSER_THUMBS_H: f32 = 54.0; // pending-image thumbnail strip height
const COMPOSER_THUMBS_GAP: f32 = 4.0; // gap between the thumbnail strip and the text input
const COMPOSER_TEXT_CUSHION: f32 = 4.0; // breathing room below the last text row
const COMPOSER_BASE_H: f32 = 134.0; // previous fixed default; auto height never goes below it
const COMPOSER_MIN_H: f32 = 90.0; // hard lower clamp shared with the drag handler

// ---- composer quote card ("引用") ---------------------------------------------------------
// A quoted block sits above the input inside the composer card: a surface_2 block with a
// 3 px primary accent bar, a small "Quote" label with a remove × button and a dimmed
// preview of the quoted text (whitespace collapsed, ~200 chars, at most 3 lines).
const QUOTE_PREVIEW_CHARS: usize = 200;
const QUOTE_FONT_SIZE: f32 = 12.0;
const QUOTE_PAD_Y: f32 = 5.0;
const QUOTE_HEADER_H: f32 = 16.0;
const QUOTE_HEADER_GAP: f32 = 2.0;
const QUOTE_TEXT_INSET_L: f32 = 11.0;
const QUOTE_TEXT_INSET_R: f32 = 8.0;
const QUOTE_LINES_MAX: f32 = 3.0;
/// Vertical gap between the quote card and the next element (thumbnails or input).
const QUOTE_GAP: f32 = 6.0;
/// Width of the quote card's inner text column for a composer card `card_w` px wide
/// (`card_w` is the composer card itself: pane width minus `2 * CHAT_PAD_X`).
fn quote_text_w(card_w: f32) -> f32 {
    (card_w - QUOTE_TEXT_INSET_L - QUOTE_TEXT_INSET_R - 2.0).max(24.0)
}

/// Single-line preview of a composer quote: whitespace collapsed, capped at
/// [`QUOTE_PREVIEW_CHARS`] characters with an ellipsis.
pub(crate) fn quote_preview(quote: &str) -> String {
    let flat = quote.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(QUOTE_PREVIEW_CHARS).collect();
    if flat.chars().count() > QUOTE_PREVIEW_CHARS {
        out.push('…');
    }
    out
}

/// Total vertical space the composer quote card needs above the input (card + gap), or
/// `0.0` when there is no quote. Mirrors the geometry painted by `draw_composer`.
fn composer_quote_total_h(ctx: &egui::Context, card_w: f32, quote: Option<&str>) -> f32 {
    let Some(q) = quote.map(str::trim).filter(|q| !q.is_empty()) else { return 0.0 };
    let preview = quote_preview(q);
    let font = FontId::proportional(QUOTE_FONT_SIZE);
    let (row_h, text_h) = ctx.fonts_mut(|f| {
        let row_h = f.row_height(&font);
        let h = if preview.is_empty() { 0.0 } else { f.layout(preview, font.clone(), Color32::PLACEHOLDER, quote_text_w(card_w)).size().y };
        (row_h, h)
    });
    let preview_h = text_h.min(row_h * QUOTE_LINES_MAX).max(row_h);
    QUOTE_PAD_Y * 2.0 + QUOTE_HEADER_H + QUOTE_HEADER_GAP + preview_h + QUOTE_GAP
}

/// Composer height needed so `text` (wrapped at the composer's input width), the pending
/// quote card and the pending-image thumbnail strip fit without overlapping the bottom
/// toolbar. `pane_w` is the chat pane's width (`rect.width()` in `draw_chat`), not the
/// inset composer card width; `quote_total_h` is `composer_quote_total_h` (0 without a
/// quote). The text is laid out with the same font and wrap width the composer TextEdit
/// uses, so the result tracks what egui actually paints. Never returns less than
/// `COMPOSER_BASE_H`.
fn composer_auto_h(ctx: &egui::Context, pane_w: f32, text: &str, has_images: bool, quote_total_h: f32) -> f32 {
    let font_id = FontId::proportional(COMPOSER_FONT_SIZE);
    // Card width = pane_w - 2 * CHAT_PAD_X, input width = card width - 28 (14 px inner
    // shrink each side), and the TextEdit wraps at input width - its 4+4 px horizontal
    // margin (clamped to 24 px minimum, as the TextEdit does).
    let wrap_w = (pane_w - 2.0 * CHAT_PAD_X - 28.0 - 8.0).max(24.0);
    let (row_h, galley_h) = ctx.fonts_mut(|f| {
        let row_h = f.row_height(&font_id);
        let galley_h = if text.is_empty() { 0.0 } else { f.layout(text.to_owned(), font_id.clone(), Color32::PLACEHOLDER, wrap_w).size().y };
        (row_h, galley_h)
    });
    // Mirrors TextEdit's `galley.size().y.max(desired_rows * row_height)`.
    let text_h = galley_h.max(row_h * COMPOSER_MIN_ROWS);
    let thumbs_h = if has_images { COMPOSER_THUMBS_H + COMPOSER_THUMBS_GAP } else { 0.0 };
    let content_h = COMPOSER_CHROME_H + quote_total_h + thumbs_h + text_h + COMPOSER_TEXT_CUSHION;
    content_h.max(COMPOSER_BASE_H)
}

/// Strip above the composer listing messages queued while a turn is running.
fn draw_queue_strip(app: &mut NativeApp, ui: &mut Ui, rect: Rect) {
    let pal = app.theme.palette();
    let n = app.queued_prompts.len();
    if n == 0 || rect.width() < 160.0 {
        return;
    }
    let first = crate::ui::truncate(&app.queued_prompts[0].text, 80);
    let first = if first.trim().is_empty() && !app.queued_prompts[0].images.is_empty() { format!("[{}]", t("Image")) } else { first };
    let more = if n > 1 { format!(" +{}", n - 1) } else { String::new() };
    let busy = app.state.is_busy() || app.connecting || app.awaiting_turn_start;
    // One full `text_button` row (28 px, `interact_size.y`) centred in the 30 px strip so the
    // summary label and the 28 px buttons share the strip's centre line without overhanging.
    let band_h = ui.spacing().interact_size.y.max(28.0);
    let inner = Rect::from_min_max(pos2(rect.left() + 4.0, rect.center().y - band_h / 2.0), pos2(rect.right() - 4.0, rect.center().y + band_h / 2.0));
    let mut send_now = false;
    let mut clear = false;
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
        // Reserve the measured widths of the right-aligned buttons so the queued summary is
        // truncated to the actual space left (never a fixed 150 px guess that long localized
        // labels could overflow).
        let gap = ui.spacing().item_spacing.x;
        let clear_label = t("Clear");
        let send_label = t("Send now");
        let mut buttons_w = crate::ui::button_width(ui, &clear_label) + gap;
        if !busy {
            buttons_w += crate::ui::button_width(ui, &send_label) + gap;
        }
        let summary = format!("{} ({n}) · {first}{more}", t("Queued"));
        let summary = crate::ui::truncate_width(ui.painter(), &summary, FontId::proportional(11.5), (inner.width() - buttons_w - 4.0).max(60.0));
        ui.label(RichText::new(summary).size(11.5).color(pal.primary_ink).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if crate::ui::text_button(ui, pal, &clear_label, Btn::Subtle, true).clicked() {
                clear = true;
            }
            if !busy && crate::ui::text_button(ui, pal, &send_label, Btn::Soft, true).clicked() {
                send_now = true;
            }
        });
    });
    if send_now {
        app.drain_queued();
    }
    if clear {
        app.queued_prompts.clear();
    }
}

/// Current local date + time for the welcome screen: `2026年12月30日 11:20`
/// in Chinese, `2026-12-30 11:20` otherwise. Returns the text plus the seconds
/// until the displayed minute rolls over (so the caller can schedule a repaint
/// exactly at the next minute tick). Falls back to UTC if the local offset is
/// unavailable.
fn welcome_clock_text() -> (String, u64) {
    let (year, month, day, hour, minute, second) = match time::OffsetDateTime::now_local() {
        Ok(dt) => (dt.year(), u8::from(dt.month()), dt.day(), dt.hour(), dt.minute(), dt.second()),
        Err(_) => {
            let dt = time::OffsetDateTime::now_utc();
            (dt.year(), u8::from(dt.month()), dt.day(), dt.hour(), dt.minute(), dt.second())
        }
    };
    let text = if crate::i18n::lang() == crate::i18n::Lang::Zh {
        format!("{year}年{month:02}月{day:02}日 {hour:02}:{minute:02}")
    } else {
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
    };
    let until_next = 60u64.saturating_sub(u64::from(second)).max(1);
    (text, until_next)
}

fn draw_welcome(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let workspace = app.state.workspace.clone();
    ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Center)), |ui| {
        ui.add_space((rect.height() * 0.16).clamp(12.0, 90.0));
        // Borderless hand-written "Tea" wordmark, 60 pt ink height (~174 pt wide).
        let brand_size = icons::brand_wordmark_size(ui.painter(), 60.0);
        let (r, _) = ui.allocate_exact_size(brand_size, Sense::hover());
        icons::brand_wordmark(ui.painter(), r.center(), 60.0, pal);
        ui.add_space(10.0);
        ui.label(RichText::new(t("Tea makes work reliable.")).size(21.0).color(pal.text).strong());
        ui.add_space(4.0);
        // Welcome subtitle: the current local date and time
        // (year-month-day hour:minute), refreshed at the next minute tick.
        // Replaces the old static harness description / start hint.
        let (clock_text, until_next_minute) = welcome_clock_text();
        ctx.request_repaint_after(std::time::Duration::from_secs(until_next_minute));
        let desc_w = rect.width().clamp(120.0, 560.0);
        let desc_h = ui.painter().layout(clock_text.clone(), FontId::proportional(14.0), pal.text_2, desc_w).size().y;
        let desc_reserve = 36.0_f32.max(desc_h);
        ui.allocate_ui_with_layout(vec2(desc_w, desc_reserve), Layout::top_down(Align::Center), |ui| {
            ui.add_space(((desc_reserve - desc_h) / 2.0).max(0.0));
            ui.add(egui::Label::new(RichText::new(clock_text).size(14.0).color(pal.text_2)).wrap());
        });
        ui.add_space(8.0);
        // Without a workspace there is still nothing to send to: keep the
        // pointer to the workspace button in the composer.
        if workspace.is_empty() {
            ui.label(RichText::new(t("Open a workspace folder from the workspace button in the composer to begin.")).size(12.0).color(pal.muted));
        }
        if provider_needs_setup(app) {
            // No usable provider configured yet: make that obvious and offer a
            // one-click path to the Models & API settings page.
            ui.add_space(10.0);
            egui::Frame::new()
                .fill(pal.warning_soft)
                .stroke(Stroke::new(1.0_f32, alpha(pal.warning, 90)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 8))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t("Configure a provider in Settings → Models & API")).size(12.0).color(pal.text));
                        if crate::ui::text_button(ui, pal, &t("Configure provider…"), Btn::Soft, true).clicked() {
                            app.model_popup = false;
                            app.ws_popup = false;
                            app.ctx_popup = false;
                            app.settings_open = true;
                            app.settings_page = SettingsPage::Providers;
                            app.refresh_profiles();
                            crate::ui::overlays::raise_window(ctx, "settings");
                        }
                    });
                });
        }
    });
}

/// Minimum number of timeline items before the timeline switches to viewport-windowed
/// rendering with cached item heights. Shorter lists (fresh chats, welcome screen) keep the
/// simple sequential layout, which is cheaper than consulting the height cache.
const TIMELINE_VIRTUALIZE_MIN: usize = 40;
/// Extra content pixels drawn above and below the visible viewport so fast scrolling does
/// not reveal blank rows for a frame.
const TIMELINE_OVERSCAN: f32 = 280.0;
/// Content widths within this many points share cached heights (wrapping is stable at this
/// tolerance, and visible items re-measure themselves whenever they are drawn).
const TIMELINE_WIDTH_TOL: f32 = 1.0;
/// A changed width must stay within this many points of the previous frame's width before
/// the cache pays for a full re-measure (debounces window resize / zoom transitions).
const TIMELINE_WIDTH_STABLE: f32 = 0.2;
/// Rough height used for newly appended or changed items until they are laid out in the
/// viewport (new items sit at the bottom, which is visible while streaming, so this only
/// covers a single frame).
const TIMELINE_ESTIMATE_H: f32 = 64.0;
/// Rough height of a plan block that appeared since the last layout pass.
const TIMELINE_PLAN_ESTIMATE_H: f32 = 160.0;
/// More changed items than this in one frame means the list was rebuilt/replaced (session
/// switch, hydration) rather than incrementally updated → full re-measure.
const TIMELINE_MAX_MUTATIONS: usize = 8;
/// More newly appended items than this in one frame → full re-measure.
const TIMELINE_MAX_APPEND: usize = 32;
/// Maximum number of leading items that may have been dropped by the `MAX_ITEMS` cap in one
/// frame while still reconciling incrementally.
const TIMELINE_MAX_SHIFT: usize = 8;

fn timeline_layout_id() -> Id {
    Id::new("chat-timeline-layout")
}

/// Cheap per-item fingerprint: changes whenever the item's rendered height could change.
/// It combines field lengths, scalar fields and a handful of sampled text bytes (O(1) per
/// item) instead of hashing whole message bodies, so checking every item each frame stays
/// cheap even in debug builds.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct ItemSig {
    kind: u8,
    seq: u64,
    aux: u64,
    len_a: u32,
    len_b: u32,
    fp_a: u64,
    fp_b: u64,
}

#[derive(Clone, Copy, Default)]
struct TimelineEntry {
    sig: ItemSig,
    height: f32,
    measured: bool,
}

/// Cached heights for the chat timeline, stored in egui temp data (`Context::data_mut`) so
/// they survive across frames while only `draw_chat` needs them.
#[derive(Clone, Default)]
struct TimelineLayout {
    /// Content width the cached heights were measured at.
    measured_width: f32,
    lang: &'static str,
    model: String,
    /// True once `entries` holds real measured heights for the current items and header.
    ready: bool,
    /// Width observed on the last frame while waiting for a width change to settle.
    pending_width: Option<f32>,
    entries: Vec<TimelineEntry>,
    plan_sig: u64,
    plan_height: f32,
    plan_measured: bool,
}

/// One frame's layout decision produced by [`TimelineLayout::prepare`].
enum TimelinePass {
    /// Draw every item sequentially and record the resulting heights.
    Measure,
    /// Draw only the items intersecting the viewport.
    Windowed(WindowedPlan),
}

struct WindowedPlan {
    /// Cached height of the plan block at the top (includes its trailing gap); 0 if none.
    plan_height: f32,
    /// Whether the plan block must be drawn this frame.
    draw_plan: bool,
    /// First visible item index.
    start: usize,
    /// One past the last visible item index.
    end: usize,
    /// Y offset of `items[start]` relative to the top of the item region (below the plan).
    start_y: f32,
    /// Cached heights of `items[start..end]`.
    heights: Vec<f32>,
    /// Total height of all items (excluding the plan block).
    items_total: f32,
}

fn clamp_u32(value: usize) -> u32 {
    value.min(u32::MAX as usize) as u32
}

fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash = (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// O(1) content fingerprint: length plus five sampled bytes (start, quarters, end). Enough to
/// catch streaming appends, replaced tool previews and edited text without scanning bodies.
fn text_fingerprint(text: &str) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ (n as u64);
    if n == 0 {
        return hash.wrapping_mul(PRIME);
    }
    for index in [0, n / 4, n / 2, (n / 4) * 3, n - 1] {
        hash = (hash ^ (bytes[index.min(n - 1)] as u64 + 1)).wrapping_mul(PRIME);
    }
    hash
}

/// Fingerprint of the token numbers that drive the answer stats line.
fn usage_fingerprint(usage: Option<&Value>) -> u64 {
    let Some(usage) = usage else { return 0 };
    let mut hash: u64 = 1;
    for key in ["input_tokens", "cache_read_tokens", "cache_creation_tokens", "output_tokens"] {
        let value = usage.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0);
        hash = (hash.rotate_left(13) ^ value.to_bits()).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    hash
}

fn item_sig(item: &Item) -> ItemSig {
    match item {
        Item::User { seq, text, images, .. } => {
            let mut fp = text_fingerprint(text);
            for image in images {
                fp = fp.rotate_left(9) ^ text_fingerprint(&image.path);
            }
            ItemSig { kind: 1, seq: *seq, aux: images.len() as u64, len_a: clamp_u32(text.len()), len_b: 0, fp_a: fp, fp_b: 0 }
        }
        Item::Assistant { seq, text, reasoning, usage, elapsed_ms, .. } => ItemSig {
            kind: 2,
            seq: *seq,
            aux: *elapsed_ms,
            len_a: clamp_u32(text.len()),
            len_b: clamp_u32(reasoning.len()),
            fp_a: text_fingerprint(text),
            fp_b: text_fingerprint(reasoning) ^ usage_fingerprint(usage.as_ref()).rotate_left(29),
        },
        Item::Tool { seq, result_seq, name, status, preview, duration_ms, .. } => ItemSig {
            kind: 3,
            seq: *seq,
            aux: (*result_seq) ^ (*duration_ms).rotate_left(24),
            len_a: clamp_u32(preview.len()),
            len_b: clamp_u32(name.len()),
            fp_a: text_fingerprint(preview),
            fp_b: text_fingerprint(name) ^ text_fingerprint(status).rotate_left(21),
        },
        Item::Notice { seq, level, title, detail } => ItemSig {
            kind: 4,
            seq: *seq,
            aux: match level {
                NoticeLevel::Info => 1,
                NoticeLevel::Success => 2,
                NoticeLevel::Warn => 3,
                NoticeLevel::Error => 4,
            },
            len_a: clamp_u32(detail.len()),
            len_b: clamp_u32(title.len()),
            fp_a: text_fingerprint(detail) ^ text_fingerprint(title).rotate_left(7),
            fp_b: 0,
        },
    }
}

/// Fingerprint of the plan card (0 means no plan). Plan text is short, so it is hashed in full.
fn plan_signature(plan: Option<&Plan>) -> u64 {
    let Some(plan) = plan else { return 0 };
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash = fnv1a(hash ^ 1, plan.goal.as_bytes());
    hash = fnv1a(hash ^ 2, &(plan.steps.len() as u64).to_le_bytes());
    for step in &plan.steps {
        hash = fnv1a(hash ^ 3, step.as_bytes());
    }
    hash = fnv1a(hash ^ 4, &(plan.done_criteria.len() as u64).to_le_bytes());
    for criterion in &plan.done_criteria {
        hash = fnv1a(hash ^ 5, criterion.as_bytes());
    }
    hash | 1 // never collide with "no plan" (0)
}

/// Stable widget-id salt for one timeline item. Items keep their collapsing/selection state
/// across frames because every item is laid out in a child UI keyed by this salt.
fn item_scope_salt(item: &Item) -> (&'static str, u64) {
    match item {
        Item::User { seq, .. } => ("chat-item-user", *seq),
        Item::Assistant { seq, .. } => ("chat-item-assistant", *seq),
        Item::Tool { seq, .. } => ("chat-item-tool", *seq),
        Item::Notice { seq, .. } => ("chat-item-notice", *seq),
    }
}

fn entry_height(entry: &TimelineEntry) -> f32 {
    if entry.height.is_finite() && entry.height > 0.0 {
        entry.height.max(1.0)
    } else {
        TIMELINE_ESTIMATE_H
    }
}

impl TimelineLayout {
    /// Reconcile the cached entries with the current items/plan and decide how to draw this
    /// frame. Window coordinates (`viewport`, `plan_height`, `start_y`) are content-space:
    /// `viewport.min.y` is the scroll offset and 0 is the top of the scroll content.
    fn prepare(&mut self, items: &[Item], plan: Option<&Plan>, width: f32, lang: &'static str, model: &str, viewport: Rect) -> TimelinePass {
        let plan_sig = plan_signature(plan);
        let header_changed = !self.ready || self.lang != lang || self.model.as_str() != model;
        if header_changed {
            return self.begin_measure(width, lang, model, plan_sig, plan.is_some());
        }
        if (self.measured_width - width).abs() > TIMELINE_WIDTH_TOL {
            // Width moved (window / pane resize, zoom). Defer the full re-measure until it
            // stops changing so dragging a window edge does not trigger one per frame.
            if self.pending_width.is_some_and(|pending| (pending - width).abs() <= TIMELINE_WIDTH_STABLE) {
                return self.begin_measure(width, lang, model, plan_sig, plan.is_some());
            }
            self.pending_width = Some(width);
        } else {
            self.pending_width = None;
        }
        if self.sync_entries(items) {
            return self.begin_measure(width, lang, model, plan_sig, plan.is_some());
        }
        if self.plan_sig != plan_sig {
            self.plan_sig = plan_sig;
            self.plan_measured = false;
            if plan_sig == 0 {
                self.plan_height = 0.0;
                self.plan_measured = true;
            } else if self.plan_height <= 0.0 {
                self.plan_height = TIMELINE_PLAN_ESTIMATE_H;
            }
        }
        let plan_height = if plan_sig == 0 { 0.0 } else { self.plan_height.max(1.0) };
        let draw_plan = plan_sig != 0 && (!self.plan_measured || viewport.min.y <= plan_height + TIMELINE_OVERSCAN);
        self.window(items.len(), plan_height, draw_plan, viewport)
    }

    fn begin_measure(&mut self, width: f32, lang: &'static str, model: &str, plan_sig: u64, has_plan: bool) -> TimelinePass {
        self.entries.clear();
        self.ready = false;
        self.pending_width = None;
        self.measured_width = width;
        self.lang = lang;
        self.model.clear();
        self.model.push_str(model);
        self.plan_sig = plan_sig;
        self.plan_measured = false;
        self.plan_height = if has_plan { self.plan_height.max(1.0) } else { 0.0 };
        TimelinePass::Measure
    }

    /// Align `entries` with `items`. Returns true when the cache shape no longer matches and
    /// a full re-measure is needed.
    fn sync_entries(&mut self, items: &[Item]) -> bool {
        let n = items.len();
        let old = self.entries.len();
        if old == n {
            let mut mismatches: Vec<usize> = Vec::new();
            for (index, item) in items.iter().enumerate() {
                if item_sig(item) != self.entries[index].sig {
                    mismatches.push(index);
                    if mismatches.len() > TIMELINE_MAX_MUTATIONS {
                        break;
                    }
                }
            }
            if mismatches.is_empty() {
                return false;
            }
            if mismatches[0] == 0 {
                // The front item changed. With the `MAX_ITEMS` cap the list shifts left by
                // one whenever a new item is appended, so look for that alignment first.
                let max_shift = TIMELINE_MAX_SHIFT.min(old / 2);
                let mut shift = 0usize;
                for candidate in 1..=max_shift {
                    if items[..n - candidate].iter().zip(&self.entries[candidate..]).all(|(item, entry)| item_sig(item) == entry.sig) {
                        shift = candidate;
                        break;
                    }
                }
                if shift == 0 {
                    return true;
                }
                self.entries.drain(..shift);
                for item in &items[n - shift..] {
                    self.entries.push(TimelineEntry { sig: item_sig(item), height: TIMELINE_ESTIMATE_H, measured: false });
                }
                return false;
            }
            if mismatches.len() > TIMELINE_MAX_MUTATIONS {
                return true;
            }
            for index in mismatches {
                self.entries[index].sig = item_sig(&items[index]);
                self.entries[index].measured = false;
            }
            return false;
        }
        if n > old && old > 0 {
            // Appends are the normal streaming path (new user / tool / assistant items).
            let mut mismatches: Vec<usize> = Vec::new();
            for (index, item) in items.iter().take(old).enumerate() {
                if item_sig(item) != self.entries[index].sig {
                    mismatches.push(index);
                    if mismatches.len() > TIMELINE_MAX_MUTATIONS {
                        break;
                    }
                }
            }
            let appended = n - old;
            if mismatches.first() == Some(&0) || mismatches.len() > TIMELINE_MAX_MUTATIONS || appended > TIMELINE_MAX_APPEND {
                return true;
            }
            for index in mismatches {
                self.entries[index].sig = item_sig(&items[index]);
                self.entries[index].measured = false;
            }
            for item in &items[old..] {
                self.entries.push(TimelineEntry { sig: item_sig(item), height: TIMELINE_ESTIMATE_H, measured: false });
            }
            return false;
        }
        true
    }

    fn window(&self, item_count: usize, plan_height: f32, draw_plan: bool, viewport: Rect) -> TimelinePass {
        let items_total: f32 = self.entries.iter().map(entry_height).sum();
        // `viewport` is in content coordinates (0 = top of the scroll content); items start
        // below the plan block.
        let vis_min = viewport.min.y - TIMELINE_OVERSCAN - plan_height;
        let vis_max = viewport.max.y + TIMELINE_OVERSCAN - plan_height;
        let mut start = 0usize;
        let mut start_y = 0.0f32;
        while start < item_count {
            let height = entry_height(&self.entries[start]);
            if start_y + height >= vis_min {
                break;
            }
            start_y += height;
            start += 1;
        }
        let mut end = start;
        let mut y = start_y;
        while end < item_count && y < vis_max {
            y += entry_height(&self.entries[end]);
            end += 1;
        }
        let heights: Vec<f32> = self.entries[start..end].iter().map(entry_height).collect();
        TimelinePass::Windowed(WindowedPlan { plan_height, draw_plan, start, end, start_y, heights, items_total })
    }

    fn record_plan(&mut self, height: f32) {
        if self.plan_sig != 0 {
            self.plan_height = height.max(1.0);
            self.plan_measured = true;
        }
    }

    fn record_visible(&mut self, updates: &[(usize, f32)]) {
        for &(index, height) in updates {
            let Some(entry) = self.entries.get_mut(index) else { continue };
            if !height.is_finite() || height <= 0.0 {
                continue;
            }
            let height = height.max(1.0);
            if !entry.measured || (entry.height - height).abs() > 0.01 {
                entry.height = height;
            }
            entry.measured = true;
        }
    }

    fn commit_measured(&mut self, entries: Vec<TimelineEntry>, plan_height: f32, width: f32, lang: &'static str, model: &str) {
        self.entries = entries;
        self.measured_width = width;
        self.lang = lang;
        self.model.clear();
        self.model.push_str(model);
        self.plan_height = if self.plan_sig == 0 { 0.0 } else { plan_height.max(1.0) };
        self.plan_measured = true;
        self.pending_width = None;
        self.ready = true;
    }
}

/// Child-UI scope for the optional plan card. Returns its measured height including the gap
/// that separates it from the first timeline item.
fn draw_plan_at(ui: &mut Ui, pal: &Palette, plan: &Plan, left: f32, top: f32, width: f32) -> f32 {
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, 0.0));
    let resp = ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)).id_salt("chat-timeline-plan"), |pui| {
        pui.set_width(width);
        draw_plan(pui, pal, plan);
        pui.add_space(8.0);
    });
    resp.response.rect.height().max(1.0)
}

/// Draw one timeline item in its own child UI positioned at `(left, top)` with `width`.
/// Returns the height the item occupied (including its trailing spacing). `max_h` is the
/// cached height hint when windowed (0.0 during measuring passes).
#[allow(clippy::too_many_arguments)]
fn draw_item_at(
    ui: &mut Ui,
    pal: &Palette,
    item: &Item,
    st: &ChatState,
    fallback_model: &str,
    textures: &std::collections::HashMap<String, egui::TextureHandle>,
    links: &mut markdown::LinkCtx<'_>,
    left: f32,
    top: f32,
    width: f32,
    max_h: f32,
) -> f32 {
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, max_h));
    let resp = ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)).id_salt(item_scope_salt(item)), |item_ui| {
        item_ui.set_width(width);
        draw_timeline_item(item_ui, pal, item, st, fallback_model, textures, links);
    });
    resp.response.rect.height().max(1.0)
}

/// Child-UI scope for the streaming / busy / outcome tail below the recorded items. Returns
/// its height (0 when nothing trails the items).
fn draw_tail_at(ui: &mut Ui, pal: &Palette, st: &ChatState, links: &mut markdown::LinkCtx<'_>, left: f32, top: f32, width: f32) -> f32 {
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, 0.0));
    let resp = ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)).id_salt("chat-timeline-tail"), |tui| {
        tui.set_width(width);
        draw_timeline_tail(tui, pal, st, links);
    });
    let height = resp.response.rect.height();
    if height.is_finite() && height > 0.0 {
        height
    } else {
        0.0
    }
}

/// Full sequential timeline: plan card, every item, then the streaming / busy / outcome tail.
/// Used for short histories; each entry is laid out in a child UI at its computed offset so
/// widget ids and spacing match the windowed renderer exactly.
fn draw_timeline(
    ui: &mut Ui,
    pal: &Palette,
    st: &ChatState,
    fallback_model: &str,
    textures: &std::collections::HashMap<String, egui::TextureHandle>,
    links: &mut markdown::LinkCtx<'_>,
) {
    let width = ui.available_width();
    let left = ui.max_rect().left();
    let top = ui.max_rect().top();
    ui.set_width(width);
    let mut y = 0.0f32;
    if let Some(plan) = st.plan.as_ref() {
        y += draw_plan_at(ui, pal, plan, left, top + y, width);
    }
    for item in &st.items {
        y += draw_item_at(ui, pal, item, st, fallback_model, textures, links, left, top + y, width, 0.0);
    }
    y += draw_tail_at(ui, pal, st, links, left, top + y, width);
    ui.expand_to_include_y(top + y);
}

/// Windowed timeline renderer for long histories: lays out only the items intersecting the
/// scroll viewport, positioned from cached item heights (see [`TimelineLayout`]). A cold
/// cache (first frame, width / language / model change, session switch) costs one full
/// measuring pass; every following frame only draws the visible window plus an overscan
/// margin. Appends and in-place item updates are reconciled incrementally, so streaming at
/// the bottom of a long session never triggers another full pass.
fn draw_timeline_virtual(
    ui: &mut Ui,
    pal: &Palette,
    st: &ChatState,
    fallback_model: &str,
    textures: &std::collections::HashMap<String, egui::TextureHandle>,
    links: &mut markdown::LinkCtx<'_>,
) {
    let ctx = ui.ctx().clone();
    let lang = crate::i18n::lang().code();
    let model = if !st.model_name.is_empty() { st.model_name.as_str() } else { fallback_model };
    egui::ScrollArea::vertical()
        .scroll_source(crate::ui::wheel_scroll())
        .id_salt("chat-scroll")
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show_viewport(ui, |ui, viewport| {
            let width = ui.available_width();
            let content_left = ui.max_rect().left();
            let content_top = ui.max_rect().top();
            ui.set_width(width);
            let pass = ctx.data_mut(|d| {
                d.get_temp_mut_or_default::<TimelineLayout>(timeline_layout_id()).prepare(&st.items, st.plan.as_ref(), width, lang, model, viewport)
            });
            match pass {
                TimelinePass::Measure => {
                    let mut entries: Vec<TimelineEntry> = Vec::with_capacity(st.items.len());
                    let mut plan_h = 0.0f32;
                    let mut y = 0.0f32;
                    if let Some(plan) = st.plan.as_ref() {
                        plan_h = draw_plan_at(ui, pal, plan, content_left, content_top, width);
                        y = plan_h;
                    }
                    for item in &st.items {
                        let height = draw_item_at(ui, pal, item, st, fallback_model, textures, links, content_left, content_top + y, width, 0.0);
                        entries.push(TimelineEntry { sig: item_sig(item), height, measured: true });
                        y += height;
                    }
                    let tail_h = draw_tail_at(ui, pal, st, links, content_left, content_top + y, width);
                    ui.expand_to_include_y(content_top + y + tail_h);
                    ctx.data_mut(|d| {
                        d.get_temp_mut_or_default::<TimelineLayout>(timeline_layout_id()).commit_measured(entries, plan_h, width, lang, model);
                    });
                }
                TimelinePass::Windowed(plan) => {
                    // Reserve the full content height up front (cursor is still at the content
                    // origin) so the scroll bar and stick-to-bottom see the whole timeline.
                    ui.set_height(plan.plan_height + plan.items_total);
                    let mut plan_h = plan.plan_height;
                    let plan_to_draw = if plan.draw_plan { st.plan.as_ref() } else { None };
                    if let Some(active_plan) = plan_to_draw {
                        plan_h = draw_plan_at(ui, pal, active_plan, content_left, content_top, width);
                        ctx.data_mut(|d| d.get_temp_mut_or_default::<TimelineLayout>(timeline_layout_id()).record_plan(plan_h));
                    }
                    let mut updates: Vec<(usize, f32)> = Vec::with_capacity(plan.heights.len());
                    // Lay out the visible run contiguously from the heights measured this frame:
                    // an item that grew/shrank (expanded reasoning, streamed preview) pushes the
                    // items below it instead of overlapping them for a frame.
                    let mut y = plan_h + plan.start_y;
                    let mut items_total = plan.items_total;
                    for (offset, (&cached, item)) in plan.heights.iter().zip(&st.items[plan.start..plan.end]).enumerate() {
                        let index = plan.start + offset;
                        let actual = draw_item_at(ui, pal, item, st, fallback_model, textures, links, content_left, content_top + y, width, cached);
                        items_total += actual - cached;
                        y += actual;
                        updates.push((index, actual));
                    }
                    let items_total = items_total.max(0.0);
                    let tail_h = draw_tail_at(ui, pal, st, links, content_left, content_top + plan_h + items_total, width);
                    ui.expand_to_include_y(content_top + plan_h + items_total + tail_h);
                    ctx.data_mut(|d| d.get_temp_mut_or_default::<TimelineLayout>(timeline_layout_id()).record_visible(&updates));
                }
            }
        });
}

fn draw_plan(ui: &mut Ui, pal: &Palette, plan: &Plan) {
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_XL))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(t("Plan")).size(12.0).color(pal.violet).strong());
            if !plan.goal.is_empty() {
                ui.label(RichText::new(&plan.goal).size(13.0).color(pal.text).strong());
            }
            for (i, s) in plan.steps.iter().enumerate() {
                ui.label(RichText::new(format!("{}. {}", i + 1, s)).size(12.5).color(pal.text_2));
            }
            if !plan.done_criteria.is_empty() {
                ui.label(RichText::new(format!("{}: {}", t("Done when"), plan.done_criteria.join("; "))).size(11.5).color(pal.muted));
            }
        });
}

/// Draw one timeline item, including the trailing gap that separates it from the next item.
fn draw_timeline_item(
    ui: &mut Ui,
    pal: &Palette,
    item: &Item,
    st: &ChatState,
    _fallback_model: &str,
    textures: &std::collections::HashMap<String, egui::TextureHandle>,
    links: &mut markdown::LinkCtx<'_>,
) {
    match item {
        Item::User { text, images, .. } => {
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                egui::Frame::new().fill(pal.user_bubble).corner_radius(CornerRadius::same(14)).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                    ui.set_max_width((ui.available_width() * 0.72).max(120.0));
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        if !images.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                for img in images {
                                    if let Some(tex) = textures.get(&img.path) {
                                        let [tw, th] = tex.size();
                                        let scale = (230.0 / tw.max(1) as f32).min(1.0);
                                        let size = vec2((tw as f32 * scale).max(8.0), (th as f32 * scale).max(8.0));
                                        let (r, resp) = ui.allocate_exact_size(size, Sense::hover());
                                        ui.painter().add(egui::Shape::image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE));
                                        let resp = resp.on_hover_text(img.path.clone());
                                        crate::ui::accessible_button(&resp, t("Attached image"));
                                    } else {
                                        crate::ui::pill(ui, pal, &format!("🖼 {}", t("Image")), Color32::WHITE, pal.surface_2, pal.border)
                                            .on_hover_text(img.path.clone());
                                    }
                                }
                            });
                            if !text.trim().is_empty() {
                                ui.add_space(2.0);
                            }
                        }
                        if !text.trim().is_empty() {
                            ui.add(egui::Label::new(RichText::new(text).size(13.5).color(Color32::WHITE)).wrap());
                        }
                    });
                });
            });
            ui.add_space(6.0);
        }
        Item::Assistant { seq, text, reasoning, .. } => {
            // Per-answer stats (tokens/cache/speed/elapsed) are not repeated under every
            // bubble: they are shown once beside the completion status in the tail line.
            draw_assistant(ui, pal, Id::new(("reasoning", *seq)), text, reasoning, false, links);
            ui.add_space(6.0);
        }
        Item::Tool { call_id, name, args, status, preview, duration_ms, seq, .. } => {
            // Stable collapse-state key: session + call identity + seq survive streaming
            // (tool/call → tool/result replaces the preview in place, seq never changes) and
            // keep the open/closed choice while the card scrolls in and out of the virtual
            // window or across frames.
            let toggle_id = Id::new(("tool-open", st.session_id.as_deref().unwrap_or(""), *seq, call_id.as_str()));
            draw_tool_card(ui, pal, toggle_id, name, args, status, preview, *duration_ms, links);
            ui.add_space(4.0);
        }
        Item::Notice { level, title, detail, .. } => {
            let (col, icon) = match level {
                NoticeLevel::Info => (pal.primary_ink, Icon::Info),
                NoticeLevel::Success => (pal.success, Icon::Check),
                NoticeLevel::Warn => (pal.warning, Icon::Warn),
                NoticeLevel::Error => (pal.danger, Icon::Warn),
            };
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(14.0, 14.0)), icon, col);
                ui.label(RichText::new(t(title)).size(12.0).color(col).strong());
                if !detail.is_empty() {
                    // Keep the notice on one centred line: truncate the detail to the width
                    // actually left beside the icon and title (full text in the hover tooltip)
                    // so a long detail never wraps the row taller than its icon/title.
                    let spacing = ui.spacing().item_spacing.x;
                    let max_w = (ui.available_width() - spacing - 2.0).max(40.0);
                    let show = crate::ui::truncate_width(ui.painter(), detail, FontId::proportional(11.5), max_w);
                    let resp = ui.add(egui::Label::new(RichText::new(show.clone()).size(11.5).color(pal.text_2)).selectable(false));
                    if show != *detail {
                        resp.on_hover_text(detail.as_str());
                    }
                }
            });
            ui.add_space(4.0);
        }
    }
}

/// Streaming buffers (assistant text still arriving), busy spinner and outcome line trailing
/// the recorded timeline items.
fn draw_timeline_tail(ui: &mut Ui, pal: &Palette, st: &ChatState, links: &mut markdown::LinkCtx<'_>) {
    let mut keys: Vec<&String> = st.stream.keys().collect();
    keys.sort();
    for k in keys {
        if let Some(buf) = st.stream.get(k) {
            if buf.text.is_empty() && buf.reasoning.is_empty() {
                continue;
            }
            let stream_text = if buf.text.is_empty() { String::new() } else { format!("{}▌", buf.text) };
            draw_assistant(ui, pal, Id::new(("reasoning-stream", st.turn_seq, k.as_str())), &stream_text, &buf.reasoning, true, links);
            ui.add_space(6.0);
        }
    }
    if st.is_busy() {
        let now = ui.input(|i| i.time);
        // Anchor the rotation to when this busy stretch began (first phrase gets a full beat)
        // and vary it per session and per turn so long chats keep some variety.
        let session_key = st.session_id.as_deref().unwrap_or("tea");
        let busy_key = ("chat", session_key);
        let elapsed = working::busy_elapsed(ui.ctx(), busy_key, now);
        let rotation = working::offset_for(session_key) ^ (st.turn_seq as usize);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            working::dots(ui, pal.text_2);
            let full = working::phrase(elapsed, rotation);
            let step = if st.step > 0 { format!(" · {}", tv("step {n}", &[("n", &st.step.to_string())])) } else { String::new() };
            // Truncate the phrase (not the suffix) so a long translation never pushes the step
            // counter off a narrow pane; the full phrase stays available as a tooltip.
            let font = FontId::proportional(12.0);
            let avail = (ui.available_width() - 4.0).max(80.0);
            let step_w = if step.is_empty() { 0.0 } else { ui.painter().layout_no_wrap(step.clone(), font.clone(), pal.text_2).size().x };
            let shown = crate::ui::truncate_width(ui.painter(), &full, font, (avail - step_w).max(40.0));
            let mut text = shown.clone();
            text.push_str(&step);
            let resp = ui.label(RichText::new(text).size(12.0).color(pal.text_2));
            if shown != full {
                resp.on_hover_text(full.as_str());
            }
        });
        ui.add_space(6.0);
    } else {
        working::reset_busy(ui.ctx(), ("chat", st.session_id.as_deref().unwrap_or("tea")));
    }
    if let Some(out) = &st.outcome {
        let outcome = out.get("outcome").and_then(|v| v.as_str()).unwrap_or("");
        if !outcome.is_empty() && !st.is_busy() {
            let col = match outcome {
                "finished" => pal.success,
                "cancelled" => pal.muted,
                _ => pal.warning,
            };
            // Only the completion status is shown (no truncated answer text after it);
            // the latest answer's token/cache/speed/elapsed stats sit on the same line to
            // save vertical room in the conversation.
            let stats = st.items.iter().rev().find_map(|it| match it {
                Item::Assistant { usage: Some(u), elapsed_ms, .. } => Some((u, *elapsed_ms)),
                _ => None,
            });
            let bits = stats.map(|(u, elapsed)| answer_stats_bits(u, &st.model_name, elapsed)).unwrap_or_default();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new("●").size(9.0).color(col));
                ui.label(RichText::new(t(outcome)).size(11.5).color(col).strong());
                if !bits.is_empty() {
                    ui.label(RichText::new(bits.join(" · ")).size(11.0).color(pal.muted));
                }
            });
        }
    }
}

/// One assistant message bubble. Reasoning lives INSIDE the bubble behind a collapsible
/// "Reasoning" header: collapsed it is just a compact header (never an empty bubble), and
/// expanding it shows the full reasoning text inside the bubble above the answer.
fn draw_assistant(ui: &mut Ui, pal: &Palette, reasoning_id: Id, text: &str, reasoning: &str, streaming: bool, links: &mut markdown::LinkCtx<'_>) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_max_width((ui.available_width() - 34.0).max(180.0));
            let has_reasoning = !reasoning.trim().is_empty();
            let has_text = !text.is_empty();
            egui::Frame::new().fill(pal.assistant_bubble).corner_radius(CornerRadius::same(14)).inner_margin(Margin::symmetric(15, 11)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if has_reasoning {
                    egui::CollapsingHeader::new(RichText::new(t("Reasoning")).size(11.5).color(pal.muted)).id_salt(reasoning_id).default_open(false).show(
                        ui,
                        |ui| {
                            ui.add(egui::Label::new(RichText::new(reasoning).size(12.0).color(pal.muted)).wrap());
                            if has_text {
                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(4.0);
                            }
                        },
                    );
                }
                if has_text {
                    if links.resolver.is_some() {
                        markdown::draw_with_links(ui, pal, text, links.resolver, &mut *links.on_open, links.rects.as_deref_mut());
                    } else {
                        markdown::draw(ui, pal, text);
                    }
                } else if streaming {
                    // Answer text hasn't arrived yet (fresh stream or reasoning-only): show the
                    // thinking pulse, below the collapsed Reasoning header when there is one.
                    working::dots(ui, pal.muted);
                }
            });
        });
    });
}

/// Per-answer stats bits: prompt/output tokens, cache-hit %, speed (tok/s), elapsed time
/// and the ≈ CNY cost estimate (reference pricing table). Rendered inline beside the
/// completion status instead of on its own line under each assistant bubble.
fn answer_stats_bits(usage: &Value, model: &str, elapsed_ms: u64) -> Vec<String> {
    use crate::pricing;
    let n = |k: &str| usage.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0);
    let inp = n("input_tokens");
    let cr = n("cache_read_tokens");
    let cw = n("cache_creation_tokens");
    let out = n("output_tokens");
    let prompt_tokens = inp + cr + cw;
    if prompt_tokens + out <= 0.0 {
        return Vec::new();
    }
    let cache_pct = if prompt_tokens > 0.0 { (cr / prompt_tokens * 100.0).round() as i64 } else { 0 };
    let mut bits: Vec<String> = vec![
        tv("in {n}", &[("n", &pricing::fmt_tokens(prompt_tokens))]),
        tv("out {n}", &[("n", &pricing::fmt_tokens(out))]),
        tv("cache {n}%", &[("n", &cache_pct.to_string())]),
    ];
    let speed = pricing::tokens_per_second(out, elapsed_ms as f64);
    if speed > 0.0 {
        let s = if speed >= 10.0 { format!("{}", speed.round() as u64) } else { format!("{speed:.1}") };
        bits.push(tv("{n} tok/s", &[("n", &s)]));
    }
    if elapsed_ms > 0 {
        bits.push(pricing::fmt_duration(elapsed_ms as f64));
    }
    if let Some(cost) = pricing::estimate_cost_cny(usage, model) {
        bits.push(format!("≈{}", pricing::fmt_cny(cost)));
    }
    bits
}

/// Maximum number of preview characters rendered inside an expanded tool card. `read`
/// previews can reach ~50 KB; capping keeps a pathological card from laying out tens of
/// thousands of glyphs every frame while staying far above normal `limit=60` reads (a note is
/// shown whenever the cap kicks in).
const TOOL_PREVIEW_MAX_CHARS: usize = 24_000;

/// Markdown body size inside a tool card: slightly smaller than chat replies so the rendered
/// document reads as an embedded preview rather than a second assistant message.
const TOOL_MARKDOWN_SIZE: f32 = 12.8;

/// How a tool result preview should be formatted once expanded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewKind {
    /// Rendered Markdown document (`.md` / `.markdown` / `.mdx` file content).
    Markdown,
    /// Syntax-highlighted source code (file extension decides the language).
    Code,
    /// Unified diff / `apply_patch` summary with per-line addition/deletion tints.
    Diff,
    /// Plain preformatted text (shell output, logs, messages, unknown files).
    Text,
}

/// A raw tool preview after display normalisation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CleanedPreview {
    /// Content with display line-number prefixes and trailing meta notes removed.
    body: String,
    /// 1-based first / last file line numbers when the preview was line-numbered.
    first_line: u64,
    last_line: u64,
    /// True when the preview carried `N| content` display line numbers (`read` /
    /// `read_handle`).
    numbered: bool,
    /// Trailing bracketed backend notes (`[truncated: …]`, `[pre-image: …]`, `[unchanged] …`).
    notes: Vec<String>,
}

/// Parse a display line-number prefix such as `   64| text`, `64: text`, `64│ text` or a
/// blank numbered line (`   65| `). Returns the 1-based line number and the line content with
/// exactly one separating space removed (extra indentation is preserved for code/Markdown).
fn parse_numbered_line(line: &str) -> Option<(u64, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    let digits_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let digits = i - digits_start;
    if digits == 0 || digits > 9 {
        return None;
    }
    let n: u64 = line[digits_start..i].parse().ok()?;
    if n == 0 {
        return None;
    }
    let rest = &line[i..];
    let rest = if let Some(r) = rest.strip_prefix('|') {
        r.strip_prefix(' ').unwrap_or(r)
    } else if let Some(r) = rest.strip_prefix('│') {
        r.strip_prefix(' ').unwrap_or(r)
    } else {
        // Require a space (or nothing) after a colon so timestamps like `12:30:00` are not
        // mistaken for line numbers.
        let r = rest.strip_prefix(':')?;
        if let Some(r) = r.strip_prefix(' ') {
            r
        } else if r.is_empty() {
            r
        } else {
            return None;
        }
    };
    Some((n, rest))
}

/// True for backend meta lines that trail a tool preview (and bare gap markers such as
/// `...`), which are shown as subtle notes instead of file content.
fn is_preview_meta_line(trimmed: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "[truncated",
        "[unchanged]",
        "[artifact continues",
        "[artifact truncated",
        "[pre-image:",
        "[diff truncated",
        "...[diff truncated",
        "[captured output saved",
        "[full captured output saved",
        "[output truncated",
        "[line truncated",
    ];
    PREFIXES.iter().any(|p| trimmed.starts_with(p)) || matches!(trimmed, "..." | "…" | "[truncated]" | "... (truncated)")
}

/// Normalise a raw tool preview: pull trailing meta notes off, and if the text is a
/// line-numbered file view (`read` / `read_handle` format) strip the display line numbers.
fn clean_tool_preview(preview: &str) -> CleanedPreview {
    let normalized = preview.replace("\r\n", "\n").replace('\r', "\n");
    let raw_lines: Vec<&str> = normalized.split('\n').collect();

    // 1) trailing meta / notice lines (blank separators between them are ignored).
    let mut end = raw_lines.len();
    let mut notes: Vec<String> = Vec::new();
    while end > 0 {
        let candidate = raw_lines[end - 1].trim();
        if candidate.is_empty() {
            end -= 1;
            continue;
        }
        if is_preview_meta_line(candidate) {
            notes.push(candidate.to_string());
            end -= 1;
            continue;
        }
        break;
    }
    notes.reverse();
    let body_lines = &raw_lines[..end];

    // 2) line-numbered detection: at least one numbered line, numbers strictly ascending,
    //    and ≥ 80 % of considered lines carry a prefix.
    let mut parsed: Vec<Option<(u64, &str)>> = Vec::with_capacity(body_lines.len());
    let mut considered = 0usize;
    let mut matched = 0usize;
    let mut last_n = 0u64;
    let mut ordered = true;
    for &line in body_lines {
        let parsed_line = parse_numbered_line(line);
        if let Some((n, _)) = parsed_line {
            if n <= last_n {
                ordered = false;
            }
            last_n = n;
            matched += 1;
            if !line.trim().is_empty() {
                considered += 1;
            }
        } else if !line.trim().is_empty() && !is_preview_meta_line(line.trim()) {
            considered += 1;
        }
        parsed.push(parsed_line);
    }
    let numbered = matched >= 1 && ordered && matched * 100 >= considered * 80;
    if !numbered {
        let mut kept: Vec<&str> = body_lines.iter().map(|&line| line.trim_end()).collect();
        while kept.last().is_some_and(|line| line.trim().is_empty()) {
            kept.pop();
        }
        let start = kept.iter().position(|line| !line.trim().is_empty()).unwrap_or(kept.len());
        return CleanedPreview { body: kept[start..].join("\n"), first_line: 0, last_line: 0, numbered: false, notes };
    }

    let mut out_lines: Vec<&str> = Vec::with_capacity(body_lines.len());
    let mut inline_notes: Vec<String> = Vec::new();
    let mut first_line = 0u64;
    let mut last_line = 0u64;
    for (index, &line) in body_lines.iter().enumerate() {
        if let Some((n, content)) = parsed[index] {
            if first_line == 0 {
                first_line = n;
            }
            last_line = n;
            out_lines.push(content);
        } else {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                out_lines.push("");
            } else if is_preview_meta_line(trimmed) {
                inline_notes.push(trimmed.to_string());
            } else {
                // Unrecognised gap line: keep it as content so nothing vanishes.
                out_lines.push(line);
            }
        }
    }
    while out_lines.last().is_some_and(|line| line.trim().is_empty()) {
        out_lines.pop();
    }
    // Notes keep document order: inline gap markers first, then trailing backend notes.
    inline_notes.extend(notes);
    CleanedPreview { body: out_lines.join("\n"), first_line, last_line, numbered: true, notes: inline_notes }
}

/// First path-like argument of a tool call (`path`, `file_path`, `filePath`, …).
fn args_file_path(args: &Value) -> Option<String> {
    const KEYS: [&str; 8] = ["path", "file_path", "filePath", "filename", "file_name", "file", "target", "notebook_path"];
    let object = args.as_object()?;
    for key in KEYS {
        if let Some(value) = object.get(key).and_then(|v| v.as_str()) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Lowercased extension of the file basename (empty when there is no extension).
fn path_extension(path: &str) -> String {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match base.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

const MARKDOWN_EXTS: &[&str] = &["md", "markdown", "mdx"];

fn is_markdown_path(path: &str) -> bool {
    MARKDOWN_EXTS.contains(&path_extension(path).as_str())
}

/// Extensions rendered as a syntax-highlighted code block (even when the lightweight
/// tokeniser only has a plain fallback, the monospace block + language caption still beat
/// wrapped prose).
fn is_code_extension(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "py"
            | "pyi"
            | "js"
            | "mjs"
            | "cjs"
            | "jsx"
            | "ts"
            | "tsx"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hh"
            | "hpp"
            | "hxx"
            | "json"
            | "jsonc"
            | "toml"
            | "yaml"
            | "yml"
            | "ini"
            | "cfg"
            | "conf"
            | "properties"
            | "sh"
            | "bash"
            | "zsh"
            | "ps1"
            | "psm1"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "rb"
            | "php"
            | "lua"
            | "sql"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "xml"
            | "svg"
            | "vue"
            | "svelte"
            | "swift"
            | "cs"
            | "dart"
            | "r"
            | "scala"
    )
}

fn is_read_like_tool(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "read" | "read_file" | "readfile" | "view" | "view_file" | "read_handle" | "cat" | "open_file")
}

fn looks_like_json(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 48_000 || !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return false;
    }
    serde_json::from_str::<Value>(trimmed).is_ok()
}

/// An `apply_patch` per-file summary line (`A path (+N lines)`, `M path (-a +b) …`,
/// `D path (pre-image: …)`).
fn looks_like_patch_summary(line: &str) -> bool {
    let mut chars = line.chars();
    let action = chars.next();
    if !matches!(action, Some('A' | 'M' | 'D')) || chars.next() != Some(' ') {
        return false;
    }
    line.contains(" (+") || line.contains(" (-") || line.contains("pre-image") || line.contains(" -> ")
}

/// True when preview text is a unified diff or an `apply_patch` summary rather than plain
/// output.
fn looks_like_diff(text: &str) -> bool {
    let mut hunks = 0usize;
    let mut changes = 0usize;
    let mut summary = 0usize;
    let mut total = 0usize;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        total += 1;
        if (line.starts_with("@@ ") && line.contains("@@"))
            || line.starts_with("*** Begin Patch")
            || line.starts_with("*** Update File:")
            || line.starts_with("*** Add File:")
            || line.starts_with("*** Delete File:")
        {
            hunks += 1;
        } else if (line.starts_with('+') && !line.starts_with("+++ ")) || (line.starts_with('-') && !line.starts_with("--- ")) {
            changes += 1;
        } else if looks_like_patch_summary(line) {
            summary += 1;
        }
    }
    if hunks > 0 && (changes > 0 || summary > 0 || text.contains("*** Begin Patch")) {
        return true;
    }
    // apply_patch previews that only list touched files.
    summary > 0 && summary == total
}

/// Decide how a cleaned tool preview should be rendered. `ok` is the tool result status:
/// failed `read` calls carry an error message rather than file content, so they stay plain
/// text instead of being interpreted by the file extension.
fn classify_preview(name: &str, path: Option<&str>, cleaned: &CleanedPreview, ok: bool) -> PreviewKind {
    let body = cleaned.body.trim_start();
    let ext = path.map(path_extension).unwrap_or_default();
    let markdown_ext = path.map(is_markdown_path).unwrap_or(false);
    let code_ext = is_code_extension(&ext);
    if cleaned.numbered {
        // Line-numbered file content: the extension is authoritative; differences/other
        // interpretations never apply to a `read` view.
        if markdown_ext {
            return PreviewKind::Markdown;
        }
        if code_ext {
            return PreviewKind::Code;
        }
        if path.is_none() && looks_like_json(body) {
            return PreviewKind::Code;
        }
        return PreviewKind::Text;
    }
    if looks_like_diff(body) {
        return PreviewKind::Diff;
    }
    if body.is_empty() {
        return PreviewKind::Text;
    }
    if ok && is_read_like_tool(name) {
        if markdown_ext {
            return PreviewKind::Markdown;
        }
        if code_ext {
            return PreviewKind::Code;
        }
        if looks_like_json(body) {
            return PreviewKind::Code;
        }
        return PreviewKind::Text;
    }
    if path.is_none() && looks_like_json(body) {
        return PreviewKind::Code;
    }
    PreviewKind::Text
}

fn lang_display_name(ext: &str) -> String {
    let name = match ext {
        "rs" => "Rust",
        "py" | "pyi" => "Python",
        "js" | "mjs" | "cjs" | "jsx" => "JavaScript",
        "ts" | "tsx" => "TypeScript",
        "c" | "h" => "C",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => "C++",
        "json" | "jsonc" => "JSON",
        "md" | "markdown" | "mdx" => "Markdown",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "ini" | "cfg" | "conf" | "properties" => "INI",
        "sh" | "bash" | "zsh" => "Shell",
        "ps1" | "psm1" => "PowerShell",
        "go" => "Go",
        "java" => "Java",
        "kt" | "kts" => "Kotlin",
        "rb" => "Ruby",
        "php" => "PHP",
        "lua" => "Lua",
        "sql" => "SQL",
        "html" | "htm" => "HTML",
        "css" => "CSS",
        "scss" | "sass" | "less" => "SCSS",
        "xml" | "svg" => "XML",
        "swift" => "Swift",
        "cs" => "C#",
        "dart" => "Dart",
        "" => return "Code".to_string(),
        other => return other.to_ascii_uppercase(),
    };
    name.to_string()
}

fn preview_lang_label(path: Option<&str>, kind: PreviewKind, body: &str) -> String {
    match kind {
        PreviewKind::Markdown => "Markdown".to_string(),
        PreviewKind::Diff => "Diff".to_string(),
        PreviewKind::Text => "Text".to_string(),
        PreviewKind::Code => {
            let ext = match path {
                Some(p) => path_extension(p),
                None => {
                    if looks_like_json(body) {
                        "json".to_string()
                    } else {
                        String::new()
                    }
                }
            };
            lang_display_name(&ext)
        }
    }
}

/// Cap `body` at `max` characters (char-boundary safe); returns `(shown, dropped_chars)`.
fn cap_preview_chars(body: &str, max: usize) -> (String, usize) {
    match body.char_indices().nth(max) {
        Some((byte_index, _)) => (body[..byte_index].to_string(), body[byte_index..].chars().count()),
        None => (body.to_string(), 0),
    }
}

fn draw_preview_caption(ui: &mut Ui, pal: &Palette, label: &str, numbered: bool, first_line: u64, last_line: u64) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(10.5).color(pal.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if numbered && first_line > 0 {
                let range = if last_line > first_line { format!("L{}–{}", first_line, last_line) } else { format!("L{}", first_line) };
                ui.label(RichText::new(range).size(10.5).color(pal.muted));
            }
        });
    });
}

fn draw_preview_notes(ui: &mut Ui, pal: &Palette, notes: &[String]) {
    for note in notes {
        ui.add_space(3.0);
        ui.add(egui::Label::new(RichText::new(note.as_str()).size(10.8).color(pal.muted)).wrap().selectable(false));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffLineKind {
    Hunk,
    Add,
    Del,
    Meta,
    Context,
}

fn classify_diff_line(line: &str) -> DiffLineKind {
    if line.starts_with("@@") {
        DiffLineKind::Hunk
    } else if line.starts_with("+++ ") || line.starts_with("--- ") {
        DiffLineKind::Meta
    } else if line.starts_with('+') {
        DiffLineKind::Add
    } else if line.starts_with('-') {
        DiffLineKind::Del
    } else if line.starts_with("*** ") || line.starts_with("diff --git") || looks_like_patch_summary(line) {
        DiffLineKind::Meta
    } else {
        DiffLineKind::Context
    }
}

fn plain_text_format(font: &FontId, color: Color32) -> egui::text::TextFormat {
    egui::text::TextFormat { font_id: font.clone(), color, ..Default::default() }
}

fn append_diff_line(job: &mut egui::text::LayoutJob, line: &str, pal: &Palette, font: &FontId) {
    let base = plain_text_format(font, pal.text);
    match classify_diff_line(line) {
        DiffLineKind::Add | DiffLineKind::Del => {
            let (color, tint) = if classify_diff_line(line) == DiffLineKind::Add { (pal.success, 26) } else { (pal.danger, 26) };
            let (sign, rest) = line.split_at(1);
            let mut marker = plain_text_format(font, color);
            marker.background = alpha(color, tint);
            let mut content = base;
            content.background = alpha(color, tint);
            job.append(sign, 0.0, marker);
            job.append(rest, 0.0, content);
        }
        DiffLineKind::Hunk => {
            let mut format = base;
            format.color = pal.primary_ink;
            job.append(line, 0.0, format);
        }
        DiffLineKind::Meta => {
            if looks_like_patch_summary(line) {
                let action = line.as_bytes()[0];
                let color = match action {
                    b'A' => pal.success,
                    b'D' => pal.danger,
                    _ => pal.primary_ink,
                };
                job.append(&line[..1], 0.0, plain_text_format(font, color));
                job.append(&line[1..], 0.0, base);
            } else {
                job.append(line, 0.0, plain_text_format(font, pal.muted));
            }
        }
        DiffLineKind::Context => job.append(line, 0.0, base),
    }
}

/// All non-empty diff preview lines in one unwrapped job (one row per line, same formats as
/// the previous per-line labels). Rendering a single galley instead of one `Label` per line
/// keeps the per-frame cost independent of the line count while producing the same rows.
fn diff_preview_job(diff: &str, pal: &Palette, font: &FontId) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let mut first = true;
    for line in diff.split('\n') {
        if line.is_empty() {
            continue;
        }
        if !first {
            job.append("\n", 0.0, plain_text_format(font, pal.text));
        }
        first = false;
        append_diff_line(&mut job, line, pal, font);
    }
    job
}

/// Paint a cached, fully laid-out preview galley inside the preview's horizontal scroll
/// area (replaces `Label::new(job)` + per-frame job hashing/galley lookup). The manual
/// allocate + paint is equivalent to `Label::new(job).selectable(false)` with an unwrapped
/// `LayoutJob` in a vertical layout.
fn draw_preview_galley(ui: &mut Ui, id_salt: Id, salt: &'static str, galley: &Arc<Galley>) {
    ui.add_space(3.0);
    crate::ui::solid_scroll_style(ui);
    egui::ScrollArea::horizontal().scroll_source(crate::ui::wheel_scroll()).id_salt((salt, id_salt)).auto_shrink([false, true]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let (rect, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
        ui.painter().galley(rect.min, Arc::clone(galley), ui.visuals().text_color());
    });
}

/// Pre-built render payload for a processed tool preview. Galleys embed palette colours
/// and are laid out with the context fonts, so the cache key includes the palette hash and
/// pixels-per-point.
enum PreviewRender {
    Markdown,
    Code(Arc<Galley>),
    Diff(Arc<Galley>),
    Text(Arc<Galley>),
}

/// Everything derived from `(name, args path, preview, ok, palette)` that the per-frame
/// draw path needs: cleaned/capped body, classification, notes, caption and the pre-built
/// highlighted galley(s). Rebuilt only when its key changes; streaming tool previews mutate
/// the preview in place between `tool/call` and `tool/result` (same seq), which the content
/// hash + length in the key detects.
struct ProcessedPreview {
    key: PreviewCacheKey,
    label: String,
    numbered: bool,
    first_line: u64,
    last_line: u64,
    notes: Vec<String>,
    body: String,
    dropped_chars: usize,
    empty: bool,
    render: PreviewRender,
}

#[derive(Clone, PartialEq, Eq)]
struct PreviewCacheKey {
    name: String,
    path: Option<String>,
    ok: bool,
    pal_hash: u64,
    ppp_bits: u32,
    preview_len: usize,
    preview_hash: u64,
}

impl PreviewCacheKey {
    fn matches(&self, name: &str, path: Option<&str>, ok: bool, pal_hash: u64, ppp_bits: u32, preview_len: usize, preview_hash: u64) -> bool {
        self.name == name
            && self.path.as_deref() == path
            && self.ok == ok
            && self.pal_hash == pal_hash
            && self.ppp_bits == ppp_bits
            && self.preview_len == preview_len
            && self.preview_hash == preview_hash
    }
}

#[derive(Default)]
struct ToolPreviewCache {
    entries: HashMap<Id, Arc<ProcessedPreview>>,
}

/// Bound on cached tool cards (a long chat can scroll through many; entries are small
/// once bounded to the latest frame's working set).
const TOOL_PREVIEW_CACHE_MAX: usize = 32;

fn build_processed_preview(ui: &Ui, key: PreviewCacheKey, name: &str, preview: &str, ok: bool, pal: &Palette, path: Option<&str>) -> ProcessedPreview {
    let cleaned = clean_tool_preview(preview);
    let kind = classify_preview(name, path, &cleaned, ok);
    let (body, dropped_chars) = cap_preview_chars(&cleaned.body, TOOL_PREVIEW_MAX_CHARS);
    let label = preview_lang_label(path, kind, &body);
    let empty = body.trim().is_empty();
    let render = match kind {
        PreviewKind::Markdown => PreviewRender::Markdown,
        PreviewKind::Code => {
            let highlight_path = match path {
                Some(p) => p.to_string(),
                None if looks_like_json(&body) => "preview.json".to_string(),
                None => "preview.txt".to_string(),
            };
            let job = crate::syntax::highlight(&highlight_path, &body, &FontId::monospace(11.6), pal);
            PreviewRender::Code(ui.fonts_mut(|f| f.layout_job(job)))
        }
        PreviewKind::Diff => {
            let font = FontId::monospace(11.4);
            let job = diff_preview_job(&body, pal, &font);
            PreviewRender::Diff(ui.fonts_mut(|f| f.layout_job(job)))
        }
        PreviewKind::Text => {
            let mut job = egui::text::LayoutJob::default();
            job.wrap.max_width = f32::INFINITY;
            job.append(&body, 0.0, plain_text_format(&FontId::monospace(11.6), pal.text));
            PreviewRender::Text(ui.fonts_mut(|f| f.layout_job(job)))
        }
    };
    ProcessedPreview {
        key,
        label,
        numbered: cleaned.numbered,
        first_line: cleaned.first_line,
        last_line: cleaned.last_line,
        notes: cleaned.notes,
        body,
        dropped_chars,
        empty,
        render,
    }
}

fn cached_processed_preview(ui: &Ui, pal: &Palette, name: &str, args: &Value, preview: &str, id_salt: Id, ok: bool) -> Arc<ProcessedPreview> {
    let pal_hash = crate::ui::palette_hash(pal);
    let ppp_bits = ui.ctx().pixels_per_point().to_bits();
    let path = args_file_path(args);
    let preview_hash = crate::ui::hash_bytes(preview.as_bytes());
    let cache = ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<ToolPreviewCache>>>(Id::new("tea-tool-preview-cache")).clone());
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hit) = guard.entries.get(&id_salt) {
        if hit.key.matches(name, path.as_deref(), ok, pal_hash, ppp_bits, preview.len(), preview_hash) {
            return Arc::clone(hit);
        }
    }
    let key = PreviewCacheKey { name: name.to_string(), path: path.clone(), ok, pal_hash, ppp_bits, preview_len: preview.len(), preview_hash };
    let built = Arc::new(build_processed_preview(ui, key, name, preview, ok, pal, path.as_deref()));
    if guard.entries.len() >= TOOL_PREVIEW_CACHE_MAX && !guard.entries.contains_key(&id_salt) {
        guard.entries.clear();
    }
    guard.entries.insert(id_salt, Arc::clone(&built));
    built
}

/// Render a tool result preview according to the tool call's file type: Markdown files are
/// rendered as documents, source files as highlighted code, diffs with addition/deletion
/// tints, and everything else as preformatted text.
#[allow(clippy::too_many_arguments)]
fn draw_tool_preview(ui: &mut Ui, pal: &Palette, name: &str, args: &Value, preview: &str, id_salt: Id, ok: bool, links: &mut markdown::LinkCtx<'_>) {
    let processed = cached_processed_preview(ui, pal, name, args, preview, id_salt, ok);
    if !processed.empty {
        let fill = match &processed.render {
            PreviewRender::Markdown => pal.surface_2,
            _ => pal.code_bg,
        };
        egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_MD))
            .inner_margin(Margin::symmetric(11, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                draw_preview_caption(ui, pal, &processed.label, processed.numbered, processed.first_line, processed.last_line);
                match &processed.render {
                    PreviewRender::Markdown => {
                        ui.add_space(4.0);
                        if links.resolver.is_some() {
                            markdown::draw_with_links_sized(
                                ui,
                                pal,
                                &processed.body,
                                links.resolver,
                                &mut *links.on_open,
                                links.rects.as_deref_mut(),
                                TOOL_MARKDOWN_SIZE,
                            );
                        } else {
                            markdown::draw_sized(ui, pal, &processed.body, TOOL_MARKDOWN_SIZE);
                        }
                    }
                    PreviewRender::Code(galley) => draw_preview_galley(ui, id_salt, "tool-code-scroll", galley),
                    PreviewRender::Diff(galley) => draw_preview_galley(ui, id_salt, "tool-diff-scroll", galley),
                    PreviewRender::Text(galley) => draw_preview_galley(ui, id_salt, "tool-text-scroll", galley),
                }
            });
    }
    if processed.dropped_chars > 0 {
        let note = tv("Preview truncated ({n} more characters)", &[("n", &processed.dropped_chars.to_string())]);
        draw_preview_notes(ui, pal, &[note]);
    }
    if !processed.notes.is_empty() {
        draw_preview_notes(ui, pal, &processed.notes);
    }
}

/// The `key: value · …` argument line (path emphasized), shown above an expanded preview.
fn draw_args_summary(ui: &mut Ui, pal: &Palette, brief: &str) {
    let font = FontId::monospace(11.0);
    let shown = crate::ui::truncate(brief, 180);
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = ui.available_width().max(80.0);
    let mut first = true;
    for part in shown.split(" · ") {
        if !first {
            job.append(" · ", 0.0, plain_text_format(&font, pal.muted));
        }
        first = false;
        let is_path = part.starts_with("path:") || part.starts_with("file_path:") || part.starts_with("filePath:") || part.starts_with("file:");
        let color = if is_path { pal.text } else { pal.text_2 };
        job.append(part, 0.0, plain_text_format(&font, color));
    }
    ui.add(egui::Label::new(job).wrap().selectable(false));
}

/// One collapsible tool card. Header row (chevron + code icon + name + status pill +
/// duration) toggles the body; the open/closed choice persists per tool call in egui temp
/// data and defaults to open so finished results stay visible.
#[allow(clippy::too_many_arguments)]
fn draw_tool_card(
    ui: &mut Ui,
    pal: &Palette,
    toggle_id: Id,
    name: &str,
    args: &Value,
    status: &str,
    preview: &str,
    duration_ms: u64,
    links: &mut markdown::LinkCtx<'_>,
) {
    let ok = matches!(status, "ok" | "success" | "finished" | "completed");
    let running = status == "running";
    let (col, label) = if running {
        (pal.primary_ink, t("Running"))
    } else if ok {
        (pal.success, t("OK"))
    } else {
        (pal.danger, if status.is_empty() { "error".to_string() } else { status.to_string() })
    };
    let mut open = ui.ctx().data(|d| d.get_temp::<bool>(toggle_id)).unwrap_or(true);
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_LG))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Reserve the header-hover shape slot before the row widgets so the highlight
            // paints behind them; it is filled only once the row rect is known.
            let bg_idx = ui.painter().add(egui::Shape::Noop);
            let row_start = ui.cursor().min;
            let inner_width = ui.available_width();
            let row = ui.horizontal(|ui| {
                // Leading chevron mirrors the reasoning panel: down = open, right = collapsed.
                let chevron = if open { Icon::ChevronDown } else { Icon::ChevronRight };
                crate::ui::icon_slot(ui, chevron, pal.muted, vec2(13.0, 18.0), 12.0);
                // Allocate the leading icon slot through egui's layout (instead of painting at
                // a hand-computed cursor offset + add_space) so the name starts after the icon
                // with the normal item spacing and every widget shares the row's centre line.
                crate::ui::icon_slot(ui, Icon::Code, pal.text_2, vec2(16.0, 18.0), 14.0);
                // Reserve the measured pill and duration widths so a long tool name truncates
                // instead of pushing the pill/duration outside the card or over them.
                let spacing = ui.spacing().item_spacing.x;
                let pill_w = crate::ui::pill_width(ui, &label);
                let duration_text = (duration_ms > 0).then(|| format!("{duration_ms} ms"));
                let duration_w =
                    duration_text.as_ref().map(|s| ui.painter().layout_no_wrap(s.clone(), FontId::proportional(11.0), Color32::WHITE).size().x).unwrap_or(0.0);
                let duration_reserve = if duration_text.is_some() { spacing + duration_w } else { 0.0 };
                let reserved = pill_w + duration_reserve + spacing;
                let name_max = (ui.available_width() - reserved).max(40.0);
                let name_show = crate::ui::truncate_width(ui.painter(), name, FontId::proportional(12.5), name_max);
                let name_truncated = name_show != name;
                let name_resp = ui.add(egui::Label::new(RichText::new(name_show).size(12.5).color(pal.text).strong()).selectable(false));
                if name_truncated {
                    name_resp.on_hover_text(name);
                }
                crate::ui::pill(ui, pal, &label, col, alpha(col, 24), alpha(col, 60));
                if let Some(dur) = duration_text {
                    ui.add(egui::Label::new(RichText::new(dur).size(11.0).color(pal.muted)).selectable(false));
                }
            });
            // Whole header row is one clickable toggle (chevron, icon, name, pill, duration).
            let row_rect = Rect::from_min_max(
                pos2(row_start.x - 4.0, row.response.rect.top() - 2.0),
                pos2(row_start.x + inner_width + 4.0, row.response.rect.bottom() + 2.0),
            );
            let header = ui.interact(row_rect, toggle_id.with("header"), Sense::click());
            crate::ui::accessible_button(&header, format!("{} {}", t(if open { "Collapse" } else { "Expand" }), name));
            // `row_fill` uses the response's hover state; also accept a raw pointer-over-row
            // check so the highlight stays consistent whichever child glyph is under the cursor.
            let pressed = header.is_pointer_button_down_on();
            let mut fill = crate::ui::row_fill(pal, &header, false);
            if fill == Color32::TRANSPARENT && !pressed && ui.rect_contains_pointer(row_rect) {
                fill = pal.selected;
            }
            if fill != Color32::TRANSPARENT {
                ui.painter().set(bg_idx, egui::Shape::rect_filled(row_rect, CornerRadius::same(crate::ui::R_SM), fill));
            }
            if pressed || header.hovered() || ui.rect_contains_pointer(row_rect) {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if header.clicked() {
                open = !open;
                ui.ctx().data_mut(|d| d.insert_temp(toggle_id, open));
            }
            let _ = header.on_hover_text(format!("{} {}", t(if open { "Collapse" } else { "Expand" }), name));
            if open {
                let brief = summarize_args(args);
                let has_preview = !preview.is_empty();
                if !brief.is_empty() || has_preview {
                    ui.add_space(5.0);
                    if !brief.is_empty() {
                        draw_args_summary(ui, pal, &brief);
                    }
                    if has_preview {
                        if !brief.is_empty() {
                            ui.add_space(5.0);
                        }
                        draw_tool_preview(ui, pal, name, args, preview, toggle_id, ok, links);
                    }
                }
            }
        });
}

fn summarize_args(args: &Value) -> String {
    match args {
        Value::Object(o) if o.is_empty() => String::new(),
        Value::Object(o) => {
            let parts: Vec<String> = o
                .iter()
                .take(3)
                .map(|(k, v)| match v {
                    Value::String(s) => format!("{k}: {}", crate::ui::truncate(s, 50)),
                    other => format!("{k}: {}", crate::ui::truncate(&other.to_string(), 40)),
                })
                .collect();
            parts.join(" · ")
        }
        other => other.to_string(),
    }
}

// ------------------------------------------------------------------ composer

fn draw_composer(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    app.composer_quote_rect = None;
    app.composer_quote_remove_rect = None;
    if rect.width() < 120.0 || rect.height() < 70.0 {
        return;
    }
    let pal = app.theme.palette();
    let bg = ui.painter().clone();
    bg.rect_filled(rect, CornerRadius::same(16), pal.surface);
    bg.rect_stroke(rect, CornerRadius::same(16), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);

    let inner = rect.shrink2(vec2(14.0, 10.0));
    let bottom_h = 30.0;
    let input_bottom = (inner.bottom() - bottom_h - 4.0).max(inner.top() + 10.0);
    // Pending quote card ("引用") sits at the top, above the image thumbnails and the input.
    let quote = app.state.composer_quote.as_deref().map(str::trim).filter(|q| !q.is_empty()).map(str::to_string);
    let quote_total_h = composer_quote_total_h(ctx, rect.width(), quote.as_deref());
    let quote_rect =
        (quote_total_h > 0.0).then(|| Rect::from_min_max(inner.min, pos2(inner.right(), (inner.top() + quote_total_h - QUOTE_GAP).min(input_bottom))));
    let after_quote = if quote_total_h > 0.0 { (inner.top() + quote_total_h).min(input_bottom) } else { inner.top() };
    // Pending image thumbnails sit above the text input inside the composer card.
    let thumbs_h = if app.pending_images.is_empty() { 0.0 } else { 54.0 };
    let thumbs_rect = Rect::from_min_max(pos2(inner.left(), after_quote), pos2(inner.right(), (after_quote + thumbs_h).min(input_bottom)));
    let input_top = if thumbs_h > 0.0 { (after_quote + thumbs_h + 4.0).min(input_bottom) } else { after_quote };
    let input_rect = Rect::from_min_max(pos2(inner.left(), input_top), pos2(inner.right(), input_bottom));
    let bar_top = (inner.bottom() - bottom_h).max(input_rect.bottom() + 2.0);

    // Quoted block card: accent bar, "Quote" label, dimmed preview (flattened and clipped to
    // at most three lines) and a remove × button. It never takes keyboard focus away from typing.
    if let (Some(q), Some(qr)) = (quote.as_deref(), quote_rect) {
        let accent = Rect::from_min_max(pos2(qr.left(), qr.top() + 5.0), pos2(qr.left() + 3.0, qr.bottom() - 5.0));
        bg.rect_filled(qr, CornerRadius::same(8), pal.surface_2);
        bg.rect_filled(accent, CornerRadius::same(2), pal.primary);
        bg.text(
            pos2(qr.left() + QUOTE_TEXT_INSET_L, qr.top() + QUOTE_PAD_Y + QUOTE_HEADER_H * 0.5),
            Align2::LEFT_CENTER,
            t("Quote"),
            FontId::proportional(10.5),
            pal.primary_ink,
        );
        let preview = quote_preview(q);
        let font = FontId::proportional(QUOTE_FONT_SIZE);
        let galley = ui.painter().layout(preview, font, pal.text_2, quote_text_w(qr.width()));
        let text_pos = pos2(qr.left() + QUOTE_TEXT_INSET_L, qr.top() + QUOTE_PAD_Y + QUOTE_HEADER_H + QUOTE_HEADER_GAP);
        let clip = Rect::from_min_max(pos2(qr.left() + QUOTE_TEXT_INSET_L - 2.0, text_pos.y - 1.0), pos2(qr.right() - QUOTE_TEXT_INSET_R, qr.bottom() - 2.0));
        bg.with_clip_rect(clip).galley(text_pos, galley, pal.text_2);
        let xr = Rect::from_min_size(pos2(qr.right() - 24.0, qr.top() + 3.0), vec2(20.0, 20.0));
        let xresp = ui.interact(xr, ui.id().with("composer-quote-remove"), Sense::click());
        let hot = xresp.hovered() || xresp.is_pointer_button_down_on();
        if hot {
            bg.rect_filled(xr, CornerRadius::same(6), pal.surface_3);
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        icons::draw(&bg, Rect::from_center_size(xr.center(), vec2(9.0, 9.0)), Icon::Close, if hot { pal.text } else { pal.muted });
        let xresp = xresp.on_hover_text(t("Remove quote"));
        app.composer_quote_rect = Some(qr);
        app.composer_quote_remove_rect = Some(xr);
        if xresp.clicked() {
            app.state.composer_quote = None;
            app.composer_focus = true;
            app.composer_cursor_end = true;
        }
    }

    // Input box. A stable id lets ↑/↓ recall sent prompts before the TextEdit sees the keys
    // (and lets us move the caret to the end of a recalled prompt).
    let composer_id = egui::Id::new("composer-input");
    let focused_prev = ctx.memory(|m| m.has_focus(composer_id));
    // Ctrl+V (or Shift+Insert on Windows) with an image on the clipboard attaches the image
    // instead of pasting text.
    //
    // egui-winit's `on_keyboard_input` intercepts paste shortcuts and returns early while the
    // key is PRESSED: it pushes `Event::Paste(text)` when the clipboard has non-empty text, or
    // pushes nothing at all for an image-only clipboard — it never pushes
    // `Event::Key { key: V, pressed: true }`. What it does forward is the key RELEASE, so
    // `PasteTracker` combines `Event::Paste`, non-swallowed Ctrl/Cmd+V presses, and release
    // events (including Ctrl-released-before-V and auto-repeat) into one attach attempt per
    // chord. If the clipboard holds no image, `attach_clipboard_image` returns false and the
    // `Event::Paste` stays in place, so normal text paste still works.
    let pid = egui::Id::new("tea-composer-paste-tracker");
    let mut tracker = ctx.data(|d| d.get_temp::<crate::images::PasteTracker>(pid)).unwrap_or_default();
    let (now, modifiers, sig) = ctx.input(|i| (i.time, i.modifiers, crate::images::paste_signals(&i.events)));
    if let Some(step) = tracker.step(focused_prev, &modifiers, sig, now) {
        let attached = app.attach_clipboard_image(ctx);
        tracker.note_result(step, attached, sig);
        if attached {
            // Swallow the text-paste event that came with this Ctrl+V (if the clipboard
            // carried both text and an image) so the TextEdit doesn't also insert it.
            ctx.input_mut(|i| {
                i.events.retain(|e| !matches!(e, egui::Event::Paste(_)));
            });
        }
    }
    ctx.data_mut(|d| d.insert_temp(pid, tracker));
    // IME guard: while a preedit (composition) is active, Enter confirms the candidate
    // instead of sending. A Commit event in the same frame as Enter consumes the Enter
    // without sending; the next Enter sends the committed text.
    let (ime_preedit, ime_committed) = ctx.input(|i| {
        let mut preedit = app.composer_ime_active;
        let mut committed = false;
        for ev in &i.events {
            if let egui::Event::Ime(ime) = ev {
                match ime {
                    egui::ImeEvent::Preedit(t) => preedit = !t.is_empty(),
                    egui::ImeEvent::Commit(_) => {
                        preedit = false;
                        committed = true;
                    }
                    egui::ImeEvent::Disabled => preedit = false,
                    egui::ImeEvent::Enabled => {}
                }
            }
        }
        (preedit, committed)
    });
    app.composer_ime_active = ime_preedit;
    // Plain Enter sends: consume the key BEFORE the multiline TextEdit sees it, so it
    // never inserts a newline first. Shift+Enter keeps inserting a newline.
    let enter_send = focused_prev
        && !ime_preedit
        && ctx.input_mut(|i| {
            let plain_enter =
                |e: &egui::Event| matches!(e, egui::Event::Key { key: Key::Enter, pressed: true, modifiers, .. } if !modifiers.shift && !modifiers.alt);
            let had = i.events.iter().any(plain_enter);
            if had {
                i.events.retain(|e| !plain_enter(e));
            }
            had
        });
    let enter_commit_only = enter_send && ime_committed;
    // Shift+Tab cycles the permission mode in Mode-menu order (read-only → workspace-write
    // → full-access → read-only) while the composer is focused, instead of letting the
    // multiline TextEdit dedent or egui move focus. Only plain Shift+Tab is intercepted:
    // plain Tab, Ctrl/Alt/Command+Shift+Tab and Shift+Tab during an IME preedit keep their
    // default behaviour.
    let cycle_policy = focused_prev
        && !ime_preedit
        && ctx.input_mut(|i| {
            let shift_tab = |e: &egui::Event| {
                matches!(
                    e,
                    egui::Event::Key { key: Key::Tab, pressed: true, modifiers, .. }
                        if modifiers.shift && !modifiers.ctrl && !modifiers.command && !modifiers.alt
                )
            };
            let had = i.events.iter().any(shift_tab);
            if had {
                i.events.retain(|e| !shift_tab(e));
            }
            had
        });
    if cycle_policy {
        // `Memory::begin_pass` already scanned the raw input for Tab and recorded a
        // "focus previous widget" request before this handler ran. Clear it so the
        // composer keeps focus instead of egui moving focus away at the end of the frame.
        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
        let next = next_policy_mode(app.active_policy_mode());
        app.set_policy_mode(next);
    }
    if focused_prev {
        let (up, down) = ctx.input(|i| {
            let plain = !i.modifiers.shift && !i.modifiers.ctrl && !i.modifiers.command && !i.modifiers.alt;
            (plain && i.key_pressed(Key::ArrowUp), plain && i.key_pressed(Key::ArrowDown))
        });
        // ↑ recalls history from single-line input; multi-line drafts keep normal caret movement.
        let single_line = app.composer_text.is_empty() || !app.composer_text.contains('\n');
        let want_up = up && single_line && !app.composer_history.is_empty();
        let want_down = down && app.composer_hist_idx.is_some();
        if want_up || want_down {
            ctx.input_mut(|i| {
                if want_up {
                    i.consume_key(Modifiers::NONE, Key::ArrowUp);
                }
                if want_down {
                    i.consume_key(Modifiers::NONE, Key::ArrowDown);
                }
            });
            let len = app.composer_history.len();
            if want_up {
                let next = match app.composer_hist_idx {
                    Some(i) => i.saturating_sub(1),
                    None => {
                        app.composer_draft = Some(app.composer_text.clone());
                        len - 1
                    }
                };
                app.composer_text = app.composer_history[next].clone();
                app.composer_hist_idx = Some(next);
                app.composer_cursor_end = true;
            } else if let Some(i) = app.composer_hist_idx {
                if i + 1 < len {
                    app.composer_text = app.composer_history[i + 1].clone();
                    app.composer_hist_idx = Some(i + 1);
                } else {
                    app.composer_text = app.composer_draft.take().unwrap_or_default();
                    app.composer_hist_idx = None;
                }
                app.composer_cursor_end = true;
            }
        }
    }
    // Pending image thumbnails (hover for details, ✕ removes the attachment).
    if !app.pending_images.is_empty() && thumbs_h > 0.0 {
        let imgs = app.pending_images.clone();
        let mut remove_idx: Option<usize> = None;
        let mut tui = ui.new_child(UiBuilder::new().max_rect(thumbs_rect).layout(Layout::left_to_right(Align::Center)));
        tui.spacing_mut().item_spacing.x = 6.0;
        for (i, img) in imgs.iter().enumerate() {
            let (r, _resp) = tui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
            tui.painter().rect_filled(r, CornerRadius::same(8), pal.surface_2);
            if let Some(tex) = app.image_textures.get(&img.path) {
                let [tw, th] = tex.size();
                let scale = (46.0 / tw.max(1) as f32).min(46.0 / th.max(1) as f32);
                let img_rect = Rect::from_center_size(r.center(), vec2((tw as f32 * scale).max(2.0), (th as f32 * scale).max(2.0)));
                tui.painter().add(egui::Shape::image(tex.id(), img_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE));
            } else {
                let name: String = std::path::Path::new(&img.path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| crate::ui::truncate(n, 8))
                    .unwrap_or_else(|| t("Image").to_string());
                tui.painter().text(r.center(), Align2::CENTER_CENTER, name, FontId::proportional(9.5), pal.muted);
            }
            tui.painter().rect_stroke(r, CornerRadius::same(8), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
            let xr = Rect::from_min_size(pos2(r.right() - 15.0, r.top() - 3.0), vec2(18.0, 18.0));
            let xresp = tui.interact(xr, tui.id().with(("pending-img-remove", i)), Sense::click());
            let xpress = xresp.is_pointer_button_down_on();
            let (xbg, xstroke, xfg) = if xpress {
                (pal.danger, pal.danger, if pal.dark { pal.canvas } else { Color32::WHITE })
            } else if xresp.hovered() {
                (pal.danger_soft, pal.danger, pal.danger)
            } else {
                (pal.surface, pal.border_strong, pal.text_2)
            };
            tui.painter().circle_filled(xr.center(), 8.0, xbg);
            tui.painter().circle_stroke(xr.center(), 8.0, Stroke::new(1.0_f32, xstroke));
            icons::draw(tui.painter(), Rect::from_center_size(xr.center(), vec2(9.0, 9.0)), Icon::Close, xfg);
            if xresp.hovered() || xpress {
                tui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if xresp.on_hover_text(t("Remove image")).clicked() {
                remove_idx = Some(i);
            }
            let tip = if img.width > 0 { format!("{}×{} · {}", img.width, img.height, img.path) } else { img.path.clone() };
            let _ = _resp.on_hover_text(tip);
        }
        if let Some(i) = remove_idx {
            app.remove_pending_image(i);
        }
    }
    let mut child = ui.new_child(UiBuilder::new().max_rect(input_rect));
    let input = egui::TextEdit::multiline(&mut app.composer_text)
        .id(composer_id)
        .frame(false)
        .hint_text(RichText::new(t("Send a message… (Enter to send, Shift+Enter for newline)")).color(pal.placeholder).size(13.5))
        .desired_width(input_rect.width())
        .desired_rows(2)
        // Fill the whole allocated input rect (min_size), so clicking anywhere in the
        // resized composer focuses the editor while the text stays top-left aligned.
        .min_size(input_rect.size())
        .font(FontId::proportional(13.5))
        .text_color(pal.text);
    // Left-aligned, top-anchored input. (`add_sized` centres its widget, which made the
    // typed text look centred instead of left-aligned.)
    let resp = child
        .allocate_ui_with_layout(input_rect.size(), Layout::top_down(Align::Min), |ui| {
            ui.set_width(input_rect.width());
            ui.add(input)
        })
        .inner;
    if app.composer_focus {
        resp.request_focus();
        app.composer_focus = false;
    }
    if app.composer_cursor_end {
        app.composer_cursor_end = false;
        if let Some(mut state) = egui::widgets::text_edit::TextEditState::load(ctx, composer_id) {
            let end = egui::text::CCursor::new(app.composer_text.chars().count());
            state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.store(ctx, composer_id);
        }
    }
    if resp.changed() && app.composer_hist_idx.is_some() {
        // The user kept typing after recalling a prompt: leave history-browsing mode.
        app.composer_hist_idx = None;
        app.composer_draft = None;
    }
    if enter_send && !enter_commit_only {
        let text = app.composer_text.clone();
        if app.send_prompt(text, ctx) {
            app.composer_text.clear();
        }
    }

    // Bottom bar. Narrow docks (e.g. the ~240 px sidebar chat panel) hide the secondary
    // chips so the mode toggle, context ring, send/stop and model button never spill out
    // of the composer card; the full toolbar returns as soon as the pane is wide enough.
    let bar = Rect::from_min_max(pos2(inner.left(), bar_top), pos2(inner.right(), (bar_top + bottom_h).max(inner.bottom())));
    let compact = inner.width() < 440.0;
    let tight = inner.width() < 260.0;
    let mut bui = ui.new_child(UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)));
    bui.spacing_mut().item_spacing.x = 6.0;

    // Mode toggle: Chat | Task
    for (mode, key) in [(ComposerMode::Chat, "Chat"), (ComposerMode::Task, "Task")] {
        let active = app.composer_mode == mode;
        let states = if active { btn_state_colors(pal, Btn::Soft) } else { row_button_states(pal, pal.muted) };
        let label = RichText::new(t(key)).size(11.5);
        let resp = state_button(&mut bui, true, pal.muted, states, |ui| {
            let b = egui::Button::new(label).corner_radius(CornerRadius::same(7)).min_size(vec2(40.0, 24.0));
            ui.add(b)
        });
        if resp.clicked() {
            app.composer_mode = mode;
            if mode == ComposerMode::Task {
                // Load the user's Items so the item picker lists every real option (not just Inbox).
                app.refresh_orch();
            }
        }
    }

    // Permission mode chip (shield icon + active mode label): opens the Mode menu to
    // switch the live permission mode right from the composer (Shift+Tab cycles it too).
    // Hidden in the compact (narrow-pane) toolbar; Shift+Tab and Settings still work.
    if compact {
        app.policy_anchor = None;
        app.ws_anchor = None;
    } else {
        let policy_label = t(match app.active_policy_mode() {
            "read-only" => "Read only",
            "full-access" => "Full access",
            _ => "Smart authorization",
        });
        let pol_resp = icon_chip(&mut bui, pal, Icon::Shield, &policy_label, app.policy_popup, 110.0).on_hover_text(format!("{}: {policy_label}", t("Mode")));
        let pol_rect = pol_resp.rect;
        if pol_resp.clicked() {
            app.policy_popup = !app.policy_popup;
            app.model_popup = false;
            app.ws_popup = false;
            app.ctx_popup = false;
            app.subagent_popup = false;
        }
        app.policy_anchor = Some(pol_rect);

        // Workspace chip: folder icon + workspace folder name.
        let ws_name = app.workspace_name();
        let ws_label = if ws_name.is_empty() { t("Open workspace…") } else { ws_name };
        let ws_resp = icon_chip(&mut bui, pal, Icon::Folder, &ws_label, app.ws_popup, 120.0).on_hover_text(if app.state.workspace.is_empty() {
            t("Workspace folder path").to_string()
        } else {
            app.state.workspace.clone()
        });
        let ws_rect = ws_resp.rect;
        if ws_resp.clicked() {
            if app.folder_picker_open && crate::folder_picker::focus_folder_dialog() {
                // The native folder picker is already open: focus that existing window instead
                // of opening the workspace popup again (one workspace chooser at a time).
                app.ws_popup = false;
            } else {
                app.ws_popup = !app.ws_popup;
                app.ws_path_input = app.state.workspace.clone();
            }
            app.model_popup = false;
            app.ctx_popup = false;
            app.policy_popup = false;
        }
        app.ws_anchor = Some(ws_rect);
    }

    // Task-mode item picker: Inbox (default bucket for Tasks not grouped under an Item)
    // + the user's Items. Always interactive — even with zero Items the dropdown still
    // exposes "＋ New item", so an Item can be created straight from the composer.
    if app.composer_mode == ComposerMode::Task && !compact {
        let items = app.state.orch.items.clone();
        let current = app
            .task_item_id
            .as_ref()
            .and_then(|id| items.iter().find(|i| i.get("id").and_then(|v| v.as_str()) == Some(id.as_str())))
            .and_then(|i| i.get("title").and_then(|v| v.as_str()).map(str::to_string));
        let label = current.unwrap_or_else(|| t("Inbox"));
        let mut new_item = false;
        // Keep the selected item title inside the 128 px combo's text area (measured width,
        // not a char count that CJK / long titles overflow).
        let label_show = crate::ui::truncate_width(bui.painter(), &label, FontId::proportional(11.5), 88.0);
        let combo = egui::ComboBox::from_id_salt("task-item-combo")
            .selected_text(RichText::new(label_show).size(11.5).color(pal.text_2))
            .width(128.0)
            // `height` is the popup's max outer height (not the button height): 24 px
            // clipped the Inbox row / menu; allow the list to open fully above the bar.
            .height(220.0)
            .show_ui(&mut bui, |ui| {
                let inbox = ui
                    .selectable_label(app.task_item_id.is_none(), t("Inbox"))
                    .on_hover_text(t("Items group related tasks and their delivered files. Create one, or dispatch a task — it is filed under Inbox."));
                if inbox.clicked() {
                    app.task_item_id = None;
                }
                for it in &items {
                    let id = it.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let title = it.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if ui.selectable_label(app.task_item_id.as_deref() == Some(id.as_str()), title).clicked() {
                        app.task_item_id = Some(id);
                    }
                }
                ui.separator();
                let new_opt = ui
                    .selectable_label(false, format!("＋ {}", t("New item")))
                    .on_hover_text(t("An item groups related tasks, their progress and delivered files."));
                if new_opt.clicked() {
                    new_item = true;
                }
            });
        let _ = combo.response.on_hover_text(t("Item this task is filed under"));
        if new_item {
            app.open_new_item(ctx);
        }
    }

    // Context usage ring
    let (total, window, pct) = context_usage(&app.state, &app.settings.context_window);
    let ring_rect = bui.allocate_exact_size(vec2(24.0, 24.0), Sense::click()).0;
    let ring_resp = bui.interact(ring_rect, bui.id().with("ctx-ring"), Sense::click());
    let ring_click = bui.interact(ring_rect, bui.id().with("ctx-ring2"), Sense::click());
    let center = ring_rect.center();
    let radius = 7.5;
    let ring_pressed = ring_click.is_pointer_button_down_on() || ring_resp.is_pointer_button_down_on();
    let ring_hovered = !ring_pressed && (ring_click.hovered() || ring_resp.hovered());
    let ring_bg = if ring_pressed {
        pal.primary_soft_2
    } else if ring_hovered {
        pal.selected
    } else {
        Color32::TRANSPARENT
    };
    if ring_bg != Color32::TRANSPARENT {
        bui.painter().circle_filled(center, 11.0, ring_bg);
    }
    if ring_hovered || ring_pressed {
        bui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    bui.painter().circle_stroke(center, radius, Stroke::new(2.0_f32, pal.border_strong));
    if pct > 0.0 {
        let n = ((pct.clamp(0.0, 1.0) * 28.0).ceil() as usize).max(1);
        let pts: Vec<Pos2> = (0..=n)
            .map(|i| {
                let a = -std::f32::consts::FRAC_PI_2 + i as f32 / 28.0 * std::f32::consts::TAU;
                center + vec2(a.cos() * radius, a.sin() * radius)
            })
            .collect();
        let col = if pct > 0.85 {
            pal.danger
        } else if pct > 0.65 {
            pal.warning
        } else {
            pal.primary
        };
        bui.painter().add(egui::Shape::line(pts, Stroke::new(2.0_f32, col)));
    }
    let tip = if window > 0 {
        tv("{total} / {window} tokens ({pct}%)", &[("total", &total.to_string()), ("window", &window.to_string()), ("pct", &format!("{:.0}", pct * 100.0))])
    } else {
        tv("{total} tokens · context window not set", &[("total", &total.to_string())])
    };
    crate::ui::accessible_button(&ring_click, t("Context usage"));
    if ring_click.on_hover_text(tip).clicked() || ring_resp.clicked() {
        app.ctx_popup = !app.ctx_popup;
        app.model_popup = false;
        app.ws_popup = false;
        app.policy_popup = false;
    }
    app.ctx_anchor = Some(ring_rect);

    // Subagent chip (when subagents exist): click to open the list / live events popup.
    if compact {
        app.subagent_anchor = None;
    } else if !app.state.subagents.is_empty() {
        let running = app.state.subagents.iter().filter(|s| s.status == "running").count();
        let label = format!("{} {}/{}", t("Subagents"), running, app.state.subagents.len());
        let chip_id = bui.id().with("subagent-chip");
        let resp = status_chip(&mut bui, pal, chip_id, &label, pal.violet, pal.violet_soft);
        crate::ui::accessible_button(&resp, t("Subagents"));
        let resp = resp.on_hover_text(t("Subagents"));
        if resp.clicked() {
            app.subagent_popup = !app.subagent_popup;
            app.model_popup = false;
            app.ws_popup = false;
            app.ctx_popup = false;
            app.policy_popup = false;
        }
        app.subagent_anchor = Some(resp.rect);
    }

    // Active task chip: background Tasks still queued / running / awaiting approval.
    let active_tasks = app
        .state
        .orch
        .tasks
        .iter()
        .filter(|task| matches!(task.get("status").and_then(|v| v.as_str()).unwrap_or(""), "queued" | "running" | "waiting_approval"))
        .count();
    if active_tasks > 0 && !compact {
        let label = format!("{} {}", t("Active tasks"), active_tasks);
        let chip_id = bui.id().with("active-tasks-chip");
        let resp = status_chip(&mut bui, pal, chip_id, &label, pal.warning, pal.warning_soft);
        crate::ui::accessible_button(&resp, t("Show items panel"));
        let resp = resp.on_hover_text(t("Show items panel"));
        if resp.clicked() {
            crate::ui::sidebar::select_view(app, crate::app::LeftView::Items, ctx);
        }
    }

    // Right side: model button + send/stop
    bui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        // Width left for this right-aligned group (after the left-hand chips). The model
        // label is truncated to what remains beside the 30 px send/stop buttons so it never
        // overlaps them or spills out of the composer on a narrow window.
        let right_avail = ui.available_width().max(0.0);
        let show_stop = app.state.is_busy() || app.connecting || app.is_compacting();
        let queue_mode = show_stop || app.awaiting_turn_start;
        if show_stop {
            let danger_fg = if pal.dark { pal.canvas } else { Color32::WHITE };
            let states = [
                (pal.danger_soft, pal.danger, alpha(pal.danger, 80)),
                (deepen(pal.danger_soft, pal, 0.10), deepen(pal.danger, pal, 0.15), pal.danger),
                (pal.danger, danger_fg, pal.danger),
            ];
            let label = RichText::new("■").size(12.0);
            let sresp = state_button(ui, true, pal.muted, states, |ui| {
                let b = egui::Button::new(label).corner_radius(CornerRadius::same(8)).min_size(vec2(30.0, 24.0));
                ui.add(b)
            });
            if sresp.on_hover_text(t("Stop")).clicked() {
                if app.connecting {
                    app.stop_session();
                    app.connecting = false;
                } else {
                    app.cancel_turn();
                }
            }
        }
        // Send button stays available while a turn is running so a new message can be
        // queued with the mouse (Enter queues it too). A pending quote can be sent on its own.
        let has_text = !app.composer_text.trim().is_empty() || app.state.composer_quote.as_deref().is_some_and(|q| !q.trim().is_empty());
        let states = if has_text {
            btn_state_colors(pal, Btn::Primary)
        } else {
            // Empty composer: the send glyph stays inert — no hover / pressed colour change.
            let idle = (pal.surface_3, pal.muted, Color32::TRANSPARENT);
            [idle, idle, idle]
        };
        let label = RichText::new("↑").size(14.0);
        let sresp = state_button(ui, has_text, pal.muted, states, |ui| {
            let b = egui::Button::new(label).corner_radius(CornerRadius::same(8)).min_size(vec2(30.0, 24.0));
            ui.add(b)
        });
        let tip = if queue_mode { t("Queue message") } else { t("Send") };
        if sresp.on_hover_text(tip).clicked() && has_text {
            let text = app.composer_text.clone();
            if app.send_prompt(text, ctx) {
                app.composer_text.clear();
            }
        }
        // Model button: provider · model (hidden in the tightest toolbar; the model stays
        // selectable from a wider chat or the main-column composer).
        if tight {
            app.model_anchor = None;
        } else {
            let model_label = model_button_label(app);
            let btn_gap = ui.spacing().item_spacing.x;
            let buttons_w = if show_stop { 60.0 + 2.0 * btn_gap } else { 30.0 + btn_gap };
            let fixed_w = buttons_w + 4.0;
            let model_label = crate::ui::truncate_width(ui.painter(), &model_label, FontId::proportional(11.5), (right_avail - fixed_w).max(72.0));
            let states = row_button_states(pal, pal.text_2);
            let label = RichText::new(model_label).size(11.5);
            let mresp = state_button(ui, true, pal.muted, states, |ui| {
                let mb = egui::Button::new(label).corner_radius(CornerRadius::same(7)).min_size(vec2(0.0, 24.0));
                ui.add(mb)
            });
            let mresp = mresp.on_hover_text(t("Provider, model and Base URL are set from the model button at the bottom-right of the composer."));
            if mresp.clicked() {
                app.model_popup = !app.model_popup;
                app.ws_popup = false;
                app.ctx_popup = false;
                app.policy_popup = false;
            }
            app.model_anchor = Some(mresp.rect);
        }
    });
}

/// Compact rounded status chip for the composer toolbar (subagent / active-task chips):
/// the same pill geometry as `ui::pill`, but clickable with hover and pressed colour
/// states — the soft tint deepens on hover and again while pressed, and the accent border
/// strengthens so the chip clearly reads as interactive.
fn status_chip(ui: &mut Ui, pal: &Palette, id: egui::Id, label: &str, accent: Color32, soft: Color32) -> egui::Response {
    let font = FontId::proportional(11.0);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::PLACEHOLDER);
    // Same outer size as `ui::pill`: 8/2 inner padding plus the 1 px frame stroke on each side.
    let size = vec2(galley.size().x + 18.0, galley.size().y + 6.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let resp = ui.interact(rect, id, Sense::click());
    let pressed = resp.is_pointer_button_down_on();
    let hovered = resp.hovered();
    let fill = if pressed {
        deepen(soft, pal, 0.18)
    } else if hovered {
        deepen(soft, pal, 0.09)
    } else {
        soft
    };
    ui.painter().rect_filled(rect, CornerRadius::same(255), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(255),
        Stroke::new(1.0_f32, if hovered || pressed { accent } else { alpha(accent, 70) }),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, font, accent);
    if hovered || pressed {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// Compact 24px chip with a leading vector icon and a truncated label (workspace folder
/// chip and agent-permissions chip in the composer toolbar).
fn icon_chip(ui: &mut Ui, pal: &Palette, icon: Icon, label: &str, active: bool, max_text_w: f32) -> egui::Response {
    let font = FontId::proportional(11.5);
    let text = crate::ui::truncate_width(ui.painter(), label, font.clone(), max_text_w.max(30.0));
    let tw = ui.painter().layout_no_wrap(text.clone(), font.clone(), pal.text_2).size().x;
    let w = 8.0 + 13.0 + 5.0 + tw + 9.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::click());
    let pressed = resp.is_pointer_button_down_on();
    let hovered = resp.hovered();
    let fill = if pressed {
        pal.primary_soft_2
    } else if active {
        pal.selected
    } else if hovered {
        pal.surface_3
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
    }
    if active || hovered || pressed {
        let stroke = if hovered || pressed { pal.border_strong } else { pal.border };
        ui.painter().rect_stroke(rect, CornerRadius::same(7), Stroke::new(1.0_f32, stroke), egui::StrokeKind::Inside);
    }
    let fg = if pressed || active {
        pal.primary_ink
    } else if hovered {
        pal.text
    } else {
        pal.text_2
    };
    if hovered || pressed {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    icons::draw(ui.painter(), Rect::from_center_size(pos2(rect.left() + 8.0 + 6.5, rect.center().y), vec2(13.0, 13.0)), icon, fg);
    ui.painter().text(pos2(rect.left() + 8.0 + 13.0 + 5.0, rect.center().y), Align2::LEFT_CENTER, text, font, fg);
    resp
}

fn model_button_label(app: &NativeApp) -> String {
    let provider = &app.settings.provider;
    let prov = if let Some(id) = provider.strip_prefix("profile:") {
        app.profiles.iter().find(|p| p.id == id).map(|p| p.name.clone()).unwrap_or_else(|| "Profile".into())
    } else {
        provider_display(provider)
    };
    let model = if !app.settings.model.trim().is_empty() {
        app.settings.model.trim().to_string()
    } else if let Some(id) = provider.strip_prefix("profile:") {
        app.profiles.iter().find(|p| p.id == id).map(|p| p.model.clone()).unwrap_or_default()
    } else {
        default_model_for_provider(provider).to_string()
    };
    if model.is_empty() {
        prov
    } else {
        format!("{prov} · {}", crate::ui::truncate(&model, 22))
    }
}

pub fn context_usage(st: &ChatState, settings_window: &str) -> (u64, u64, f32) {
    let ctx = st.context.as_ref();
    let reported = ctx.and_then(|c| c.get("reported_input_tokens")).and_then(|v| v.as_u64());
    let est = ctx.and_then(|c| c.get("estimated")).and_then(|e| e.get("total")).and_then(|v| v.as_u64());
    let total = reported.or(est).unwrap_or(0);
    let window = ctx
        .and_then(|c| c.get("context_window"))
        .and_then(|v| v.as_u64())
        .filter(|w| *w > 0)
        .or_else(|| crate::settings::parse_context_window(settings_window))
        .or_else(|| crate::pricing::context_window_for(&st.model_name))
        .unwrap_or(0);
    let pct = if window > 0 { total as f32 / window as f32 } else { 0.0 };
    (total, window, pct)
}

/// The model id the model picker currently targets (explicit field, profile default, or the
/// provider's default model).
pub(crate) fn selected_model_name(app: &NativeApp) -> String {
    if !app.settings.model.trim().is_empty() {
        return app.settings.model.trim().to_string();
    }
    if let Some(id) = app.settings.provider.strip_prefix("profile:") {
        if let Some(p) = app.profiles.iter().find(|p| p.id == id) {
            if !p.model.trim().is_empty() {
                return p.model.clone();
            }
        }
    }
    default_model_for_provider(&app.settings.provider).to_string()
}

/// Every model the chat model picker can offer for the currently selected provider: a
/// provider profile's saved model list (chosen in the provider editor), or the built-in
/// provider's known models. Empty → the picker falls back to a free-text model id field.
/// A currently selected model id that is not in the list is appended so it stays visible.
pub(crate) fn provider_model_choices(app: &NativeApp) -> Vec<String> {
    fn add(out: &mut Vec<String>, m: &str) {
        let m = m.trim();
        if !m.is_empty() && !out.iter().any(|x| x == m) {
            out.push(m.to_string());
        }
    }
    let provider = &app.settings.provider;
    let mut out: Vec<String> = Vec::new();
    if let Some(id) = provider.strip_prefix("profile:") {
        if let Some(p) = app.profiles.iter().find(|p| p.id == id) {
            for m in &p.models {
                add(&mut out, m);
            }
        }
    } else if provider == "deepseek" {
        add(&mut out, "deepseek-flash");
        add(&mut out, "deepseek-v4-pro");
    }
    if !out.is_empty() {
        add(&mut out, &app.settings.model);
    }
    out
}

// ------------------------------------------------------------------ popups (areas)

fn outside_click(ctx: &egui::Context, anchor: Option<Rect>, popup: Option<Rect>) -> (bool, Option<Pos2>) {
    // A ComboBox dropdown inside one of our popovers (provider / model / reasoning
    // effort in the model popup) renders in its own egui layer outside `popup`. If we
    // closed the parent popover on the same click that picks an option, the parent
    // would vanish before the dropdown ever saw the click — selecting any tier
    // (e.g. `ultrahigh`) would silently do nothing. Let egui handle clicks while one
    // of its popups is open; the parent closes on the next outside click.
    if egui::Popup::is_any_open(ctx) {
        return (false, None);
    }
    let pos = ctx.input(|i| if i.pointer.any_click() { i.pointer.interact_pos() } else { None });
    match pos {
        Some(p) => {
            let in_anchor = anchor.map(|r| r.expand(2.0).contains(p)).unwrap_or(false);
            let in_popup = popup.map(|r| r.contains(p)).unwrap_or(false);
            (!in_anchor && !in_popup, Some(p))
        }
        None => (false, None),
    }
}

fn draw_popups(app: &mut NativeApp, ctx: &egui::Context) {
    let pal = app.theme.palette();
    // Close on outside click (state was toggled by the button this frame if it was the anchor).
    let (out_m, _) = outside_click(ctx, app.model_anchor, app.model_popup_rect);
    if out_m {
        app.model_popup = false;
    }
    let (out_w, _) = outside_click(ctx, app.ws_anchor, app.ws_popup_rect);
    if out_w {
        app.ws_popup = false;
    }
    let (out_c, _) = outside_click(ctx, app.ctx_anchor, app.ctx_popup_rect);
    if out_c {
        app.ctx_popup = false;
    }
    let (out_s, _) = outside_click(ctx, app.subagent_anchor, app.subagent_popup_rect);
    if out_s {
        app.subagent_popup = false;
    }
    if app.subagent_popup && app.state.subagents.is_empty() {
        app.subagent_popup = false;
    }
    let (out_p, _) = outside_click(ctx, app.policy_anchor, app.policy_popup_rect);
    if out_p {
        app.policy_popup = false;
    }

    // Every composer popover is anchored by its *bottom* edge to the top of the control
    // that opened it (egui pivot), so it always sits directly above that control no matter
    // how tall its content is — never floating in the middle of the screen.
    const POPUP_GAP: f32 = 8.0;
    const POPUP_PAD: f32 = 24.0; // popup_frame inner margin × 2
    let screen = ctx.content_rect();
    if app.model_popup {
        if let Some(anchor) = app.model_anchor {
            let total_w = 340.0 + POPUP_PAD;
            let right = anchor.right().min(screen.right() - 8.0).max(8.0 + total_w);
            let area = egui::Area::new(egui::Id::new("model-popup"))
                .order(egui::Order::Foreground)
                .pivot(Align2::RIGHT_BOTTOM)
                .fixed_pos(pos2(right, anchor.top() - POPUP_GAP));
            let inner = area.show(ctx, |ui| {
                popup_frame(pal).show(ui, |ui| {
                    ui.set_width(340.0);
                    draw_model_popup(app, ui, ctx);
                });
            });
            app.model_popup_rect = Some(inner.response.rect);
        } else {
            app.model_popup = false;
        }
    }
    if app.ws_popup {
        if let Some(anchor) = app.ws_anchor {
            let total_w = 300.0 + POPUP_PAD;
            let x = anchor.left().min(screen.right() - total_w - 8.0).max(8.0);
            let area = egui::Area::new(egui::Id::new("ws-popup"))
                .order(egui::Order::Foreground)
                .pivot(Align2::LEFT_BOTTOM)
                .fixed_pos(pos2(x, anchor.top() - POPUP_GAP));
            let inner = area.show(ctx, |ui| {
                popup_frame(pal).show(ui, |ui| {
                    ui.set_width(300.0);
                    draw_ws_popup(app, ui, ctx);
                });
            });
            app.ws_popup_rect = Some(inner.response.rect);
        } else {
            app.ws_popup = false;
        }
    }
    if app.subagent_popup {
        if let Some(anchor) = app.subagent_anchor {
            let total_w = 380.0 + POPUP_PAD;
            let x = anchor.left().min(screen.right() - total_w - 8.0).max(8.0);
            let area = egui::Area::new(egui::Id::new("subagent-popup"))
                .order(egui::Order::Foreground)
                .pivot(Align2::LEFT_BOTTOM)
                .fixed_pos(pos2(x, anchor.top() - POPUP_GAP));
            let inner = area.show(ctx, |ui| {
                popup_frame(pal).show(ui, |ui| {
                    ui.set_width(380.0);
                    draw_subagent_popup(app, ui);
                });
            });
            app.subagent_popup_rect = Some(inner.response.rect);
        } else {
            app.subagent_popup = false;
        }
    }
    if app.ctx_popup {
        if let Some(anchor) = app.ctx_anchor {
            let total_w = 312.0 + POPUP_PAD;
            let x = anchor.left().min(screen.right() - total_w - 8.0).max(8.0);
            let area = egui::Area::new(egui::Id::new("ctx-popup"))
                .order(egui::Order::Foreground)
                .pivot(Align2::LEFT_BOTTOM)
                .fixed_pos(pos2(x, anchor.top() - POPUP_GAP));
            let inner = area.show(ctx, |ui| {
                popup_frame(pal).show(ui, |ui| {
                    ui.set_width(312.0);
                    draw_ctx_popup(app, ui);
                });
            });
            app.ctx_popup_rect = Some(inner.response.rect);
        } else {
            app.ctx_popup = false;
        }
    }
    if app.policy_popup {
        if let Some(anchor) = app.policy_anchor {
            let total_w = POLICY_POPUP_W + POPUP_PAD;
            let x = anchor.left().min(screen.right() - total_w - 8.0).max(8.0);
            let area = egui::Area::new(egui::Id::new("policy-popup"))
                .order(egui::Order::Foreground)
                .pivot(Align2::LEFT_BOTTOM)
                .fixed_pos(pos2(x, anchor.top() - POPUP_GAP));
            let inner = area.show(ctx, |ui| {
                popup_frame(pal).show(ui, |ui| {
                    ui.set_width(POLICY_POPUP_W);
                    draw_policy_popup(app, ui);
                });
            });
            app.policy_popup_rect = Some(inner.response.rect);
        } else {
            app.policy_popup = false;
        }
    }
}

/// Content width of the Mode popup (outer width adds `POPUP_PAD`). Wide enough for the
/// two-line mode cards (icon + title/description + trailing check mark).
const POLICY_POPUP_W: f32 = 340.0;

/// Permission modes in menu order, from least to most permissive, as
/// `(mode id, title i18n key, description i18n key)`. Shared by the Mode menu and
/// Shift+Tab cycling in the composer.
pub(crate) fn policy_modes() -> &'static [(&'static str, &'static str, &'static str)] {
    &[
        ("read-only", "Read only", "Reads files only; edits and commands are blocked or need approval"),
        ("workspace-write", "Smart authorization", "Runs lower-risk actions; asks before risky ones"),
        ("full-access", "Full access", "Edits files and runs commands without asking"),
    ]
}

/// Next permission mode in [`policy_modes`] order, wrapping `full-access` back to
/// `read-only` (Shift+Tab in the composer). Unknown/empty values resolve to the
/// least-permissive mode.
pub(crate) fn next_policy_mode(current: &str) -> &'static str {
    let modes = policy_modes();
    match modes.iter().position(|(mode, _, _)| *mode == current) {
        Some(i) => modes[(i + 1) % modes.len()].0,
        None => modes[0].0,
    }
}

/// Small rounded keyboard keycap (e.g. `Shift`, `Tab`). `right` is the keycap's right
/// edge; returns its left edge so callers can lay out a hint row right-to-left.
fn draw_keycap(painter: &egui::Painter, pal: &Palette, right: f32, cy: f32, label: &str, font: &FontId) -> f32 {
    let tw = painter.layout_no_wrap(label.to_string(), font.clone(), pal.text_2).size().x;
    let w = tw + 10.0;
    let h = 17.0;
    let rect = Rect::from_min_max(pos2(right - w, cy - h / 2.0), pos2(right, cy + h / 2.0));
    painter.rect_filled(rect, CornerRadius::same(4), pal.surface_2);
    painter.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    painter.text(rect.center(), Align2::CENTER_CENTER, label, font.clone(), pal.text_2);
    rect.left()
}

/// Claude Code-style permission "Mode" menu (opened from the shield chip in the
/// composer): a header row (`Mode` · `Shift` `Tab` keycaps · "to switch") followed by one
/// clickable card per mode from least to most permissive. The active card gets a
/// full-width rounded highlight bar and a trailing check mark on the right (never a
/// leading checkbox); the danger mode (`full-access`) is painted in the palette's danger
/// colours.
fn draw_policy_popup(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    ui.spacing_mut().item_spacing.y = 0.0;
    let width = ui.available_width();

    // Header: "Mode" on the left; "Shift" "Tab" keycaps + "to switch" on the right.
    let (hdr, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
    let key_font = FontId::proportional(10.0);
    let hint_font = FontId::proportional(10.5);
    ui.painter().text(pos2(hdr.left(), hdr.center().y), Align2::LEFT_CENTER, t("Mode"), FontId::proportional(11.5), pal.text_2);
    {
        let p = ui.painter();
        let hint = t("to switch");
        let hw = p.layout_no_wrap(hint.clone(), hint_font.clone(), pal.muted).size().x;
        let hint_left = hdr.right() - hw;
        p.text(pos2(hint_left, hdr.center().y), Align2::LEFT_CENTER, hint, hint_font, pal.muted);
        let tab_left = draw_keycap(p, pal, hint_left - 6.0, hdr.center().y, "Tab", &key_font);
        let _ = draw_keycap(p, pal, tab_left - 4.0, hdr.center().y, "Shift", &key_font);
    }
    ui.add_space(8.0);

    let current = app.active_policy_mode().to_string();
    let mut pick: Option<&'static str> = None;
    for (idx, &(mode, title_key, desc_key)) in policy_modes().iter().enumerate() {
        if idx > 0 {
            ui.add_space(3.0);
        }
        let active = current == mode;
        let danger = mode == "full-access";
        let title_col = if danger {
            pal.danger
        } else if active {
            pal.primary_ink
        } else {
            pal.text
        };
        let desc_col = if active { pal.text_2 } else { pal.muted };
        let icon = match mode {
            "read-only" => Icon::File,
            "full-access" => Icon::Warn,
            _ => Icon::Shield,
        };
        // Lay the two text lines out first so a long description wraps (instead of being
        // truncated) and the card grows to fit it; short ones stay on a single ~52 px row.
        const PAD_X: f32 = 14.0;
        const ICON_SIZE: f32 = 18.0;
        const ICON_GAP: f32 = 10.0;
        const CHECK_SIZE: f32 = 15.0;
        const CHECK_GAP: f32 = 8.0;
        let text_x_off = PAD_X + ICON_SIZE + ICON_GAP;
        let text_w = (width - text_x_off - PAD_X - CHECK_GAP - CHECK_SIZE).max(40.0);
        let title_gal = ui.painter().layout(t(title_key), FontId::proportional(12.5), title_col, text_w);
        let desc_gal = ui.painter().layout(t(desc_key), FontId::proportional(11.0), desc_col, text_w);
        let line_gap = 2.0;
        let title_h = title_gal.size().y;
        let text_h = title_h + line_gap + desc_gal.size().y;
        let row_h = (text_h + 18.0).max(52.0);

        let (rect, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        crate::ui::accessible_button(&resp, t(title_key));
        let hovered = resp.hovered();
        let pressed = resp.is_pointer_button_down_on();
        let row_fill = if active {
            if danger {
                pal.danger_soft
            } else {
                pal.selected
            }
        } else if pressed {
            if danger {
                deepen(pal.danger_soft, pal, 0.12)
            } else {
                pal.primary_soft_2
            }
        } else if hovered {
            pal.surface_3
        } else {
            Color32::TRANSPARENT
        };
        let icon_col = if danger {
            pal.danger
        } else if active || pressed {
            pal.primary_ink
        } else if hovered {
            pal.text
        } else {
            pal.text_2
        };
        let p = ui.painter();
        if row_fill != Color32::TRANSPARENT {
            p.rect_filled(rect, CornerRadius::same(10), row_fill);
        }
        let icon_rect = Rect::from_center_size(pos2(rect.left() + PAD_X + ICON_SIZE / 2.0, rect.center().y), vec2(ICON_SIZE, ICON_SIZE));
        icons::draw(p, icon_rect, icon, icon_col);
        let text_x = rect.left() + text_x_off;
        let text_top = rect.center().y - text_h / 2.0;
        p.galley(pos2(text_x, text_top), title_gal, title_col);
        p.galley(pos2(text_x, text_top + title_h + line_gap), desc_gal, desc_col);
        // Trailing check mark on the active card only (drawn with the vector icon, so it
        // never renders as tofu and never sits at the leading edge).
        if active {
            let check_col = if danger { pal.danger } else { pal.primary_ink };
            let check_rect = Rect::from_center_size(pos2(rect.right() - PAD_X - CHECK_SIZE / 2.0, rect.center().y), vec2(CHECK_SIZE, CHECK_SIZE));
            icons::draw(p, check_rect, Icon::Check, check_col);
        }
        if resp.clicked() && !active {
            pick = Some(mode);
        }
    }
    if let Some(mode) = pick {
        app.set_policy_mode(mode);
        app.policy_popup = false;
    }
}

fn popup_frame(pal: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(12))
        .shadow(egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: pal.shadow_color() })
}

fn profile_kind_label(kind: &str) -> &'static str {
    if kind == "anthropic" {
        "Anthropic"
    } else {
        "OpenAI"
    }
}

fn profile_option_label(p: &ProfileView) -> String {
    format!("{} · {}", p.name, profile_kind_label(&p.kind))
}

/// Provider choices that actually have an API configured, mirroring `settings::first_run_provider`:
/// - saved profiles with a stored (non-empty) API key (`has_key`), labelled `"<name> · <kind>"`;
/// - built-in env-keyed providers: `deepseek` when `TEA_API_KEY`/`DEEPSEEK_API_KEY` is set,
///   `anthropic` when `TEA_API_KEY`/`ANTHROPIC_API_KEY` is set, and `openai-compatible` when
///   `TEA_API_KEY`/`OPENAI_API_KEY`/`DEEPSEEK_API_KEY` is set **and** `base_url` is non-empty
///   (a bare endpoint without a URL is not usable).
///
/// Blank/whitespace-only env values count as unset, and `mock` is never offered. The active
/// provider is appended by [`provider_picker_options`] when it is not in this list.
pub(crate) fn configured_provider_options(profiles: &[ProfileView], base_url: &str, env: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let has_env = |keys: &[&str]| keys.iter().any(|k| env(k).map(|v| !v.trim().is_empty()).unwrap_or(false));
    let mut options: Vec<(String, String)> = Vec::new();
    for p in profiles.iter().filter(|p| p.has_key) {
        options.push((format!("profile:{}", p.id), profile_option_label(p)));
    }
    if has_env(&["TEA_API_KEY", "DEEPSEEK_API_KEY"]) {
        options.push(("deepseek".into(), "DeepSeek".into()));
    }
    if has_env(&["TEA_API_KEY", "OPENAI_API_KEY", "DEEPSEEK_API_KEY"]) && !base_url.trim().is_empty() {
        options.push(("openai-compatible".into(), "OpenAI-compatible".into()));
    }
    if has_env(&["TEA_API_KEY", "ANTHROPIC_API_KEY"]) {
        options.push(("anthropic".into(), "Anthropic".into()));
    }
    options
}

/// Options for the Provider combo box in the model popup: [`configured_provider_options`] plus
/// the currently active provider `current` appended (when missing) so it always stays displayed
/// and selectable — e.g. a profile whose key was removed, or an env-keyed provider without a
/// key / Base URL. Returns `(options, any_configured)`; when `any_configured` is false no
/// provider has a usable API and the popup shows a hint.
pub(crate) fn provider_picker_options(
    profiles: &[ProfileView],
    base_url: &str,
    current: &str,
    env: impl Fn(&str) -> Option<String>,
) -> (Vec<(String, String)>, bool) {
    let mut options = configured_provider_options(profiles, base_url, env);
    let any_configured = !options.is_empty();
    if !current.trim().is_empty() && current != "mock" && !options.iter().any(|(v, _)| v == current) {
        let label = if let Some(id) = current.strip_prefix("profile:") {
            profiles.iter().find(|p| p.id == id).map(profile_option_label).unwrap_or_else(|| provider_display(current))
        } else {
            provider_display(current)
        };
        options.push((current.to_string(), label));
    }
    (options, any_configured)
}

fn draw_model_popup(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.label(RichText::new(t("Provider")).size(11.0).color(pal.muted).strong());
    // Only providers with an API configured (saved profile with a key, or an env-keyed
    // built-in); the active provider is appended when missing so it is never blank.
    let (options, any_configured) = provider_picker_options(&app.profiles, &app.settings.base_url, &app.settings.provider, |k| std::env::var(k).ok());
    let current = app.settings.provider.clone();
    let selected_provider_label = options.iter().find(|(v, _)| *v == current).map(|(_, l)| l.clone()).unwrap_or_else(|| {
        if current.trim().is_empty() {
            t("Configure provider…")
        } else {
            provider_display(&current)
        }
    });
    egui::ComboBox::from_id_salt("model-popup-provider")
        .selected_text(RichText::new(selected_provider_label).size(12.0).color(pal.text))
        .width(ui.available_width())
        .show_ui(ui, |ui| {
            if !any_configured {
                ui.add(
                    egui::Label::new(
                        RichText::new(t("No providers yet. Add one to use OpenAI / Anthropic endpoints with your own API key.")).size(11.5).color(pal.muted),
                    )
                    .wrap(),
                );
                ui.add_space(2.0);
            }
            for (value, label) in &options {
                if ui.selectable_label(*value == current, label).clicked() && *value != current {
                    crate::settings::set_provider(&mut app.settings, value);
                    app.save_settings();
                }
            }
        });
    ui.add_space(4.0);
    ui.label(RichText::new(t("Model")).size(11.0).color(pal.muted).strong());
    let choices = provider_model_choices(app);
    if choices.is_empty() {
        // No model list for this provider (e.g. a bare OpenAI-compatible / Anthropic endpoint):
        // keep a free-text model id field.
        let hint = default_model_for_provider(&app.settings.provider).to_string();
        crate::ui::text_field(ui, pal, &mut app.settings.model, &hint, f32::INFINITY, true);
    } else {
        // Every model the provider offers: the profile's saved models (picked in the provider
        // editor) or the built-in provider's known models — click one to select it.
        let current_model = selected_model_name(app);
        egui::ComboBox::from_id_salt("model-popup-model")
            .selected_text(RichText::new(if current_model.is_empty() { t("Default") } else { current_model.clone() }).size(12.0).color(pal.text))
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for m in &choices {
                    if ui.selectable_label(*m == current_model, m).clicked() {
                        app.settings.model = m.clone();
                    }
                }
            });
    }
    if app.settings.provider == "openai-compatible" || app.settings.provider == "anthropic" {
        ui.label(RichText::new(t("Request URL")).size(11.0).color(pal.muted).strong());
        crate::ui::text_field(ui, pal, &mut app.settings.base_url, "https://…", f32::INFINITY, true);
    }
    ui.add_space(4.0);
    ui.label(RichText::new(t("Reasoning effort")).size(11.0).color(pal.muted).strong());
    {
        let cur = app.settings.reasoning_effort.clone();
        let choices = crate::reasoning::effort_choices(&cur, &selected_model_name(app));
        let mut pick: Option<String> = None;
        egui::ComboBox::from_id_salt("model-popup-effort")
            .selected_text(RichText::new(crate::reasoning::effort_label(&cur)).size(12.0).color(pal.text))
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for value in &choices {
                    let label = crate::reasoning::effort_label(value);
                    if ui.selectable_label(cur == *value, label).clicked() && cur != *value {
                        pick = Some(value.clone());
                    }
                }
            });
        if let Some(v) = pick {
            app.set_reasoning_effort(&v);
        }
    }
    // Reference price + context window of the selected model (when known).
    {
        let sel_model = selected_model_name(app);
        if let Some(p) = crate::pricing::pricing_for(&sel_model) {
            let num = |v: f64| if (v.fract()).abs() < 1e-9 { format!("{}", v as i64) } else { format!("{v}") };
            ui.label(
                RichText::new(tv(
                    "Price / 1M tokens (CNY): in ¥{input} · cache read ¥{cacheRead} · cache write ¥{cacheWrite} · out ¥{output}",
                    &[("input", &num(p.input)), ("cacheRead", &num(p.cache_read)), ("cacheWrite", &num(p.cache_write)), ("output", &num(p.output))],
                ))
                .size(11.0)
                .color(pal.muted),
            );
            if let Some(w) = p.context_window {
                ui.label(RichText::new(format!("{}: {}", t("Context window"), crate::pricing::fmt_tokens_short(w))).size(11.0).color(pal.muted));
            }
        }
    }
    ui.add_space(6.0);
    let connected = app.state.connection == crate::state::Connection::Connected;
    let sid = app.state.session_id.clone();
    let busy = app.state.is_busy();
    if connected {
        ui.horizontal(|ui| {
            let apply = crate::ui::text_button(ui, pal, &t("Apply to this session"), Btn::Soft, !busy && sid.is_some());
            if apply.on_hover_text(t("Switch models inside a conversation: the sidecar restarts with the same session resumed.")).clicked() {
                if let Some(sid) = sid {
                    app.model_popup = false;
                    app.start_session(Some(sid), ctx);
                }
            }
        });
        ui.add_space(2.0);
    }
    ui.horizontal(|ui| {
        if crate::ui::text_button(ui, pal, &t("Manage providers…"), Btn::Subtle, true).clicked() {
            app.model_popup = false;
            app.settings_open = true;
            app.settings_page = SettingsPage::Providers;
            app.refresh_profiles();
            crate::ui::overlays::raise_window(ctx, "settings");
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if crate::ui::text_button(ui, pal, &t("All settings…"), Btn::Subtle, true).clicked() {
                app.open_dialog(ctx, crate::app::Dialog::SessionDefaults, crate::app::ActivityTab::Problems);
            }
        });
    });
    ui.label(RichText::new(format!("{} · {}", t("Policy"), app.active_policy_mode())).size(11.0).color(pal.muted));
    app.save_settings();
}

fn draw_ws_popup(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.label(RichText::new(t("Workspace")).size(11.5).color(pal.text).strong());
    if !app.state.workspace.is_empty() {
        // Measure the path so long / CJK folder paths truncate inside the popup instead of
        // spilling past its right edge.
        let path_show = crate::ui::truncate_width(ui.painter(), &app.state.workspace, FontId::monospace(10.5), (ui.available_width() - 4.0).max(40.0));
        let path_resp = ui.label(RichText::new(path_show.clone()).font(FontId::monospace(10.5)).color(pal.muted));
        if path_show != app.state.workspace {
            path_resp.on_hover_text(&app.state.workspace);
        }
    }
    ui.add_space(2.0);
    let mut submit = false;
    ui.horizontal(|ui| {
        // The button beside the path field is the native "choose folder" picker (label
        // shortened to "Select"); typing a path still works and Enter opens it.
        let select_label = t("Select");
        let w = (ui.available_width() - crate::ui::button_width(ui, &select_label) - ui.spacing().item_spacing.x - crate::ui::FIELD_PAD_X).max(40.0);
        let resp = crate::ui::text_field(ui, pal, &mut app.ws_path_input, &t("Workspace folder path"), w, true);
        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            submit = true;
        }
        if crate::ui::text_button(ui, pal, &select_label, Btn::Primary, true).clicked() {
            app.pick_workspace_folder();
        }
    });
    if submit {
        let p = app.ws_path_input.clone();
        app.open_workspace(&p, ctx);
        app.ws_popup = false;
    }
    let recent = app.settings.recent_workspaces.clone();
    if !recent.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(t("Recent workspaces")).size(11.0).color(pal.muted).strong());
        for r in recent {
            let active = r == app.state.workspace;
            let name = r.replace('\\', "/").rsplit('/').next().unwrap_or(&r).to_string();
            let label_raw = format!("{name}    {r}");
            let row_w = ui.available_width();
            // The row button adds `button_padding` on both sides and its 1 px border; keep
            // the truncated label inside that content box so the button never grows past the
            // popup width.
            let label_max = (row_w - 2.0 * ui.spacing().button_padding.x - 4.0).max(40.0);
            let label_show = crate::ui::truncate_width(ui.painter(), &label_raw, FontId::proportional(11.5), label_max);
            let states = if active {
                // Already-open workspace: static selected row.
                let sel = (pal.selected, pal.primary_ink, Color32::TRANSPARENT);
                [sel, sel, sel]
            } else {
                row_button_states(pal, pal.text)
            };
            let label = RichText::new(label_show).size(11.5);
            let resp = state_button(ui, true, pal.muted, states, |ui| {
                let b = egui::Button::new(label).corner_radius(CornerRadius::same(6)).min_size(vec2(row_w, 22.0));
                ui.add(b)
            });
            if resp.clicked() {
                if !active {
                    app.open_workspace(&r, ctx);
                }
                app.ws_popup = false;
            }
        }
    }
}

/// Split `estimated` into display categories and scale them so they add up to the exact
/// provider-reported prompt total (the raw estimator split is approximate).
fn context_categories(c: &Value) -> (Vec<(&'static str, f64)>, f64) {
    let e = c.get("estimated");
    let num = |k: &str| e.and_then(|x| x.get(k)).and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0);
    let reported = c.get("reported_input_tokens").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0);
    let est_total = e.and_then(|x| x.get("total")).and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0);
    let total = if reported > 0.0 { reported } else { est_total };
    let raw: Vec<(&'static str, f64)> = vec![
        ("System prompt", num("system") + num("volatile")),
        ("Project rules", num("rules")),
        ("Memory files", num("memory")),
        ("Skills index", num("skills")),
        ("Built-in tools", num("tools_builtin")),
        ("MCP tools", num("tools_mcp")),
        ("Messages", num("messages")),
    ];
    let raw_sum: f64 = raw.iter().map(|(_, v)| *v).sum();
    if total > 0.0 && raw_sum > 0.0 {
        let mut cats: Vec<(&'static str, f64)> = raw.iter().map(|(k, v)| (*k, (v * total / raw_sum).round())).collect();
        let diff = total - cats.iter().map(|(_, v)| *v).sum::<f64>();
        if diff.abs() >= 1.0 {
            if let Some((idx, _)) = cats.iter().enumerate().max_by(|a, b| a.1 .1.partial_cmp(&b.1 .1).unwrap_or(std::cmp::Ordering::Equal)) {
                cats[idx].1 = (cats[idx].1 + diff).max(0.0);
            }
        }
        (cats, total)
    } else if total > 0.0 {
        (vec![("Messages", total)], total)
    } else {
        (Vec::new(), 0.0)
    }
}

/// Total tokens recorded for the session across input, cache read, cache write and output.
fn usage_total(u: &crate::state::Usage) -> u64 {
    u.input.saturating_add(u.output).saturating_add(u.cache_read).saturating_add(u.cache_write)
}

/// Session cache-hit percentage: `cache_read / (input + cache_read)`, `None` when there
/// was no prompt-side input at all.
fn cache_hit_pct(u: &crate::state::Usage) -> Option<f32> {
    let denom = u.input.saturating_add(u.cache_read);
    (denom > 0).then_some(u.cache_read as f32 / denom as f32 * 100.0)
}

/// Donut ring for session usage: a `pal.surface_3` track with four clockwise segments
/// (uncached input, cache read, cache write, output) starting at the top (-90°), drawn as
/// 40-point polylines with an 8 px stroke on a 24 px centre-line radius (56 px diameter).
fn draw_usage_ring(painter: &egui::Painter, center: Pos2, pal: &Palette, u: &crate::state::Usage, total: u64) {
    let radius = 24.0_f32;
    let width = 8.0_f32;
    painter.circle_stroke(center, radius, Stroke::new(width, pal.surface_3));
    if total == 0 {
        return;
    }
    let segments: [(u64, Color32); 4] = [(u.input, pal.primary), (u.cache_read, pal.success), (u.cache_write, pal.violet), (u.output, pal.warning)];
    let mut start = -std::f32::consts::FRAC_PI_2;
    for (n, color) in segments {
        if n == 0 {
            continue;
        }
        let sweep = std::f32::consts::TAU * (n as f64 / total as f64) as f32;
        let steps = 40usize;
        let pts: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let angle = start + sweep * (i as f32 / steps as f32);
                center + vec2(angle.cos(), angle.sin()) * radius
            })
            .collect();
        painter.add(egui::Shape::line(pts, Stroke::new(width, color)));
        start += sweep;
    }
}

fn usage_legend_row(ui: &mut Ui, pal: &Palette, color: Color32, label: &str, tokens: u64) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let (dot, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
        ui.painter().circle_filled(dot.center(), 3.0, color);
        ui.label(RichText::new(label).size(10.5).color(pal.text_2));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(crate::pricing::fmt_tokens(tokens as f64)).font(FontId::monospace(10.0)).color(if tokens > 0 {
                pal.text_2
            } else {
                pal.muted
            }));
        });
    });
}

/// Session totals block at the top of the context popover: donut ring + legend of input /
/// cache read / cache write / output, then the total and cache-hit rate. Renders nothing
/// until the session has recorded some usage.
fn draw_session_usage(ui: &mut Ui, pal: &Palette, u: &crate::state::Usage) {
    let total = usage_total(u);
    if total == 0 {
        return;
    }
    ui.label(RichText::new(t("Session usage")).size(11.5).color(pal.text).strong());
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let (ring, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
        draw_usage_ring(ui.painter(), ring.center(), pal, u, total);
        let legend_w = (ui.available_width() - 8.0).max(120.0);
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(vec2(legend_w, 56.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(legend_w);
            ui.spacing_mut().item_spacing.y = 1.0;
            usage_legend_row(ui, pal, pal.primary, &t("Input"), u.input);
            usage_legend_row(ui, pal, pal.success, &t("Cache read"), u.cache_read);
            usage_legend_row(ui, pal, pal.violet, &t("Cache write"), u.cache_write);
            usage_legend_row(ui, pal, pal.warning, &t("Output"), u.output);
        });
    });
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let total_text = tv("Total {n} tokens", &[("n", &crate::pricing::fmt_tokens(total as f64))]);
        ui.label(RichText::new(total_text).size(10.5).color(pal.text_2));
        if let Some(pct) = cache_hit_pct(u) {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{} {:.0}%", t("Cache hit"), pct)).size(10.5).color(pal.muted));
            });
        }
    });
    ui.add_space(4.0);
    let (rule, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rule, 0.0, pal.border);
    ui.add_space(4.0);
}

fn draw_ctx_popup(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    let (total, window, pct) = context_usage(&app.state, &app.settings.context_window);
    ui.horizontal(|ui| {
        ui.label(RichText::new(t("Context usage")).size(12.0).color(pal.text).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Always clickable: when a turn is running the compaction is deferred and
            // runs as soon as the turn ends (see NativeApp::compact_context / on_turn_ended).
            if crate::ui::text_button(ui, pal, &t("Compact now"), Btn::Soft, true).clicked() {
                app.compact_context();
                app.ctx_popup = false;
            }
        });
    });
    draw_session_usage(ui, pal, &app.state.usage);
    let Some(c) = app.state.context.clone() else {
        ui.label(RichText::new(t("No context usage yet — it appears after the first model call.")).size(11.5).color(pal.muted));
        return;
    };
    let (cats, total_f) = context_categories(&c);
    if total_f <= 0.0 && total == 0 {
        ui.label(RichText::new(t("No context usage yet — it appears after the first model call.")).size(11.5).color(pal.muted));
        return;
    }
    let model = if !app.state.model_name.is_empty() { app.state.model_name.clone() } else { selected_model_name(app) };
    if !model.is_empty() {
        let model_show = crate::ui::truncate_width(ui.painter(), &model, FontId::monospace(10.5), (ui.available_width() - 4.0).max(40.0));
        ui.label(RichText::new(model_show).font(FontId::monospace(10.5)).color(pal.muted));
    }
    let tt = crate::pricing::fmt_tokens(total_f);
    let wt = crate::pricing::fmt_tokens(window as f64);
    let pct_i = (pct * 100.0).round() as i64;
    let total_text = if window > 0 {
        tv("{total} / {window} tokens ({pct}%)", &[("total", &tt), ("window", &wt), ("pct", &pct_i.to_string())])
    } else {
        tv("{total} tokens · context window not set", &[("total", &tt)])
    };
    ui.label(RichText::new(total_text).size(12.0).color(pal.text_2));
    let buffer =
        c.get("reserve_tokens").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0) + c.get("safety_tokens").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0);
    let buffer = buffer.min(window as f64);
    // usage bar: used (coloured) + autocompact buffer (muted)
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(4), pal.surface_3);
    if window > 0 {
        let used_w = r.width() * pct.clamp(0.0, 1.0);
        let col = if pct > 0.85 {
            pal.danger
        } else if pct > 0.65 {
            pal.warning
        } else {
            pal.primary
        };
        if used_w > 0.0 {
            ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(used_w, r.height())), CornerRadius::same(4), col);
        }
        let buf_w = (r.width() * (buffer / window as f64) as f32).min(r.width() - used_w);
        if buf_w > 0.0 {
            ui.painter().rect_filled(Rect::from_min_size(pos2(r.left() + used_w, r.top()), vec2(buf_w, r.height())), CornerRadius::same(4), pal.border_strong);
        }
    }
    ui.add_space(4.0);
    let row = |ui: &mut Ui, label: String, tokens: String, pct_text: String, muted: bool| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).size(11.0).color(if muted { pal.muted } else { pal.text_2 }));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(pct_text).font(FontId::monospace(10.5)).color(pal.muted));
                ui.add_space(6.0);
                ui.label(RichText::new(tokens).font(FontId::monospace(10.5)).color(if muted { pal.muted } else { pal.text_2 }));
            });
        });
    };
    row(ui, t("Category"), t("Tokens"), "%".to_string(), true);
    let pct_of = |n: f64| if window > 0 { format!("{:.1}%", n / window as f64 * 1000.0 / 10.0) } else { "—".to_string() };
    for (key, n) in &cats {
        if *n > 0.0 {
            row(ui, t(*key), crate::pricing::fmt_tokens(*n), pct_of(*n), false);
        }
    }
    if window > 0 {
        let free = (window as f64 - total_f - buffer).max(0.0);
        row(ui, t("Free space"), crate::pricing::fmt_tokens(free), pct_of(free), true);
        row(ui, t("Autocompact buffer"), crate::pricing::fmt_tokens(buffer), pct_of(buffer), true);
    }
    ui.add_space(2.0);
    ui.add(
        egui::Label::new(
            RichText::new(t("Total prompt tokens come from the provider usage (exact); the category split is estimated.")).size(10.0).color(pal.muted),
        )
        .wrap(),
    );
}

/// Subagent list + live events (composer chip popup).
fn draw_subagent_popup(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    ui.label(RichText::new(t("Subagents")).size(12.0).color(pal.text).strong());
    let subs = app.state.subagents.clone();
    // Solid scrollbar: the floating one overlaid the status pills at the right of each row.
    crate::ui::solid_scroll_style(ui);
    egui::ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("subagent-list").max_height(300.0).show(ui, |ui| {
        for s in &subs {
            let (col, bg) = if s.status == "running" {
                (pal.primary_ink, pal.primary_soft)
            } else if s.status == "finished" || s.status == "done" || s.outcome == "ok" {
                (pal.success, pal.success_soft)
            } else {
                (pal.warning, pal.warning_soft)
            };
            egui::Frame::new()
                .fill(pal.surface_2)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(CornerRadius::same(crate::ui::R_MD))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.horizontal(|ui| {
                            // Reserve the measured status pill width so the task title truncates
                            // on one line instead of squeezing the pill into wrapping.
                            let status_label = t(&s.status);
                            let spacing = ui.spacing().item_spacing.x;
                            let pill_w = crate::ui::pill_width(ui, &status_label);
                            let task_max = (ui.available_width() - pill_w - spacing - 4.0).max(60.0);
                            let task_show = crate::ui::truncate_width(ui.painter(), &s.task, FontId::proportional(12.0), task_max);
                            let task_resp = ui.add(egui::Label::new(RichText::new(task_show.clone()).size(12.0).color(pal.text).strong()).selectable(false));
                            if task_show != s.task {
                                task_resp.on_hover_text(&s.task);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                crate::ui::pill(ui, pal, &status_label, col, bg, alpha(col, 60));
                            });
                        });
                        let mut meta: Vec<String> = Vec::new();
                        if !s.model.is_empty() {
                            meta.push(s.model.clone());
                        }
                        if s.steps > 0 {
                            meta.push(format!("{} {}", t("steps"), s.steps));
                        }
                        if s.duration_ms > 0 {
                            meta.push(crate::pricing::fmt_duration(s.duration_ms as f64));
                        }
                        let prompt = s.input_tokens + s.cache_read_tokens + s.cache_creation_tokens;
                        if prompt + s.output_tokens > 0 {
                            let cache_pct = if prompt > 0 { (s.cache_read_tokens as f64 / prompt as f64 * 100.0).round() as i64 } else { 0 };
                            meta.push(tv("in {n}", &[("n", &crate::pricing::fmt_tokens(prompt as f64))]));
                            meta.push(tv("out {n}", &[("n", &crate::pricing::fmt_tokens(s.output_tokens as f64))]));
                            if s.cache_read_tokens + s.cache_creation_tokens > 0 {
                                meta.push(tv("cache {n}%", &[("n", &cache_pct.to_string())]));
                            }
                        }
                        if s.read_only {
                            meta.push(t("Read only"));
                        }
                        if !meta.is_empty() {
                            ui.label(RichText::new(meta.join(" · ")).size(11.0).color(pal.muted));
                        }
                        for ev in s.events.iter().rev().take(8).rev() {
                            ui.add(
                                egui::Label::new(RichText::new(format!("• {} {}", ev.kind, crate::ui::truncate(&ev.summary, 60))).size(11.0).color(pal.text_2))
                                    .wrap(),
                            );
                        }
                    });
                });
            ui.add_space(4.0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prof(id: &str, name: &str, kind: &str, has_key: bool) -> ProfileView {
        ProfileView {
            id: id.into(),
            name: name.into(),
            note: String::new(),
            website: String::new(),
            kind: kind.into(),
            base_url: "https://example.test/v1".into(),
            auth: String::new(),
            model: String::new(),
            models: Vec::new(),
            has_key,
            key_hint: String::new(),
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn policy_modes_are_ordered_from_least_to_most_permissive() {
        let modes: Vec<&str> = policy_modes().iter().map(|(mode, _, _)| *mode).collect();
        assert_eq!(modes, vec!["read-only", "workspace-write", "full-access"], "Mode menu order: least → most permissive");
        // Titles reuse the existing legacy dictionary keys; every mode has a description key.
        let titles: Vec<&str> = policy_modes().iter().map(|(_, title, _)| *title).collect();
        assert_eq!(titles, vec!["Read only", "Smart authorization", "Full access"]);
        for (mode, title, desc) in policy_modes() {
            assert!(!title.is_empty(), "{mode} has a title");
            assert!(!desc.is_empty(), "{mode} has a description");
        }
    }

    #[test]
    fn next_policy_mode_cycles_in_menu_order() {
        assert_eq!(next_policy_mode("read-only"), "workspace-write");
        assert_eq!(next_policy_mode("workspace-write"), "full-access");
        assert_eq!(next_policy_mode("full-access"), "read-only", "full-access wraps back to read-only");
        // A full cycle returns to the starting mode.
        let mut mode = "read-only";
        for _ in 0..policy_modes().len() {
            mode = next_policy_mode(mode);
        }
        assert_eq!(mode, "read-only");
        // Unknown/empty values fall back to the least-permissive mode.
        assert_eq!(next_policy_mode(""), "read-only");
        assert_eq!(next_policy_mode("bogus"), "read-only");
    }

    #[test]
    fn configured_options_only_include_providers_with_a_key() {
        let profiles = vec![prof("prv_a", "Relay A", "anthropic", true), prof("prv_b", "Relay B", "openai", false)];
        let opts = configured_provider_options(&profiles, "https://api.example/v1", no_env);
        assert_eq!(opts, vec![("profile:prv_a".to_string(), "Relay A · Anthropic".to_string())]);
        assert!(opts.iter().all(|(v, _)| v != "mock"), "mock is never offered");
        assert!(!opts.iter().any(|(v, _)| v == "profile:prv_b"), "profiles without a saved key are hidden");
    }

    #[test]
    fn configured_options_follow_env_and_require_a_base_url() {
        let env_deepseek = |k: &str| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string());
        assert_eq!(
            configured_provider_options(&[], "", env_deepseek),
            vec![("deepseek".to_string(), "DeepSeek".to_string())],
            "no Base URL → openai-compatible is not offered even though the key is set"
        );
        assert_eq!(
            configured_provider_options(&[], "  https://relay.example/v1  ", env_deepseek),
            vec![("deepseek".to_string(), "DeepSeek".to_string()), ("openai-compatible".to_string(), "OpenAI-compatible".to_string())]
        );
        let env_anthropic = |k: &str| (k == "ANTHROPIC_API_KEY").then(|| "sk-ant".to_string());
        assert_eq!(configured_provider_options(&[], "", env_anthropic), vec![("anthropic".to_string(), "Anthropic".to_string())]);
        let env_tea = |k: &str| (k == "TEA_API_KEY").then(|| "sk-tea".to_string());
        assert_eq!(
            configured_provider_options(&[], "https://relay.example/v1", env_tea),
            vec![
                ("deepseek".to_string(), "DeepSeek".to_string()),
                ("openai-compatible".to_string(), "OpenAI-compatible".to_string()),
                ("anthropic".to_string(), "Anthropic".to_string())
            ],
            "TEA_API_KEY unlocks every env-keyed built-in"
        );
        let blank = |k: &str| (k == "DEEPSEEK_API_KEY").then(|| "   ".to_string());
        assert!(configured_provider_options(&[], "https://relay.example/v1", blank).is_empty(), "blank env values count as unset");
    }

    #[test]
    fn picker_appends_the_active_provider_and_reports_whether_anything_is_configured() {
        let profiles = vec![prof("prv_a", "Relay A", "anthropic", true), prof("prv_b", "Relay B", "openai", false)];
        // Active configured profile: listed once, nothing appended.
        let (opts, any) = provider_picker_options(&profiles, "", "profile:prv_a", no_env);
        assert!(any);
        assert_eq!(opts, vec![("profile:prv_a".to_string(), "Relay A · Anthropic".to_string())]);
        // Fresh install with no provider configured: nothing offered, nothing appended.
        let (opts, any) = provider_picker_options(&[], "", "", no_env);
        assert!(!any);
        assert!(opts.is_empty());
        // A legacy mock selection is treated as unconfigured too (no mock label/entry).
        let (opts, any) = provider_picker_options(&[], "", "mock", no_env);
        assert!(!any);
        assert!(opts.is_empty());
        // Active profile without a key / an unconfigured env provider stays visible.
        let (opts, any) = provider_picker_options(&profiles, "", "profile:prv_b", no_env);
        assert!(any);
        assert!(opts.iter().any(|(v, l)| v == "profile:prv_b" && l == "Relay B · OpenAI"));
        let (opts, any) = provider_picker_options(&[], "", "deepseek", no_env);
        assert!(!any);
        assert_eq!(opts, vec![("deepseek".to_string(), "DeepSeek".to_string())]);
        // Active name already configured → listed once.
        let env_ds = |k: &str| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string());
        let (opts, any) = provider_picker_options(&[], "", "deepseek", env_ds);
        assert!(any);
        assert_eq!(opts.iter().filter(|(v, _)| v == "deepseek").count(), 1);
    }

    fn user_item(seq: u64, text: &str) -> Item {
        Item::User { seq, text: text.to_string(), ts: None, images: Vec::new() }
    }

    fn tool_item(seq: u64, status: &str, preview: &str) -> Item {
        Item::Tool {
            call_id: format!("call-{seq}"),
            name: "read".into(),
            args: serde_json::json!({}),
            status: status.into(),
            preview: preview.into(),
            exit_code: None,
            duration_ms: 0,
            seq,
            result_seq: 0,
        }
    }

    fn measured_cache(items: &[Item], height: f32, width: f32) -> TimelineLayout {
        let mut cache = TimelineLayout::default();
        let entries: Vec<TimelineEntry> = items.iter().map(|item| TimelineEntry { sig: item_sig(item), height, measured: true }).collect();
        cache.commit_measured(entries, 0.0, width, "en", "model");
        cache
    }

    fn windowed(cache: &mut TimelineLayout, items: &[Item], plan: Option<&Plan>, width: f32, viewport: Rect) -> WindowedPlan {
        match cache.prepare(items, plan, width, "en", "model", viewport) {
            TimelinePass::Windowed(plan) => plan,
            TimelinePass::Measure => panic!("expected a windowed pass"),
        }
    }

    #[test]
    fn timeline_item_signatures_track_height_relevant_changes() {
        assert_eq!(item_sig(&user_item(1, "hello")), item_sig(&user_item(1, "hello")), "unchanged items keep their signature");
        assert_ne!(item_sig(&user_item(1, "hello")), item_sig(&user_item(1, "hello!")), "appended text changes the signature");
        assert_ne!(item_sig(&user_item(1, "hello")), item_sig(&user_item(2, "hello")), "seq identifies the item");
        assert_ne!(item_sig(&user_item(1, "hello")), item_sig(&user_item(1, "a much longer message")), "longer text changes the signature");
        let running = tool_item(3, "running", "");
        let done = tool_item(3, "ok", "fn main() {}");
        assert_ne!(item_sig(&running), item_sig(&done), "a tool result changes the signature");
        let plan = Plan { goal: "a".into(), done_criteria: vec![], steps: vec!["one".into()] };
        let same = Plan { goal: "a".into(), done_criteria: vec![], steps: vec!["one".into()] };
        let edited = Plan { goal: "a".into(), done_criteria: vec![], steps: vec!["two".into()] };
        assert_eq!(plan_signature(None), 0, "no plan is fingerprint 0");
        assert_ne!(plan_signature(Some(&plan)), 0);
        assert_eq!(plan_signature(Some(&plan)), plan_signature(Some(&same)));
        assert_ne!(plan_signature(Some(&plan)), plan_signature(Some(&edited)));
    }

    #[test]
    fn timeline_layout_measures_once_then_windows_and_reconciles_streaming() {
        let mut items: Vec<Item> = (0..20).map(|i| user_item(i, "hello")).collect();
        let bottom = Rect::from_min_size(pos2(0.0, 500.0), vec2(600.0, 100.0));
        let top = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 100.0));

        // Cold cache → one measuring pass, then steady state → windowed.
        let mut cache = TimelineLayout::default();
        assert!(matches!(cache.prepare(&items, None, 800.0, "en", "model", bottom), TimelinePass::Measure), "cold cache needs one measuring pass");
        let entries: Vec<TimelineEntry> = items.iter().map(|item| TimelineEntry { sig: item_sig(item), height: 50.0, measured: true }).collect();
        cache.commit_measured(entries, 0.0, 800.0, "en", "model");
        let plan = windowed(&mut cache, &items, None, 800.0, bottom);
        assert_eq!(plan.items_total, 1000.0);
        assert_eq!(plan.plan_height, 0.0);
        assert!(!plan.draw_plan);
        assert_eq!((plan.start, plan.end), (4, 18), "50 px rows: viewport+overscan [220, 880] covers items 4..18");
        assert_eq!(plan.start_y, 200.0);
        assert_eq!(plan.heights.len(), 14);
        let top_plan = windowed(&mut cache, &items, None, 800.0, top);
        assert_eq!((top_plan.start, top_plan.end), (0, 8), "viewport+overscan [-280, 380] covers items 0..8");
        assert_eq!(top_plan.start_y, 0.0);

        // Streaming appends are reconciled without a full re-measure; the new row is measured
        // when its window is drawn.
        items.push(user_item(99, "new"));
        let appended = windowed(&mut cache, &items, None, 800.0, Rect::from_min_size(pos2(0.0, 1000.0), vec2(600.0, 100.0)));
        assert_eq!(cache.entries.len(), 21);
        assert!(!cache.entries[20].measured, "appended item starts unmeasured");
        assert_eq!(cache.entries[20].height, TIMELINE_ESTIMATE_H);
        assert_eq!(appended.items_total, 1000.0 + TIMELINE_ESTIMATE_H);
        assert_eq!(appended.end, 21, "the new bottom row is inside the window");
        cache.record_visible(&[(20, 72.0), (99, 10.0)]);
        assert!(cache.entries[20].measured);
        assert_eq!(cache.entries[20].height, 72.0);
        let _ = windowed(&mut cache, &items, None, 800.0, bottom);
        assert_eq!(cache.entries[20].height, 72.0, "an out-of-range update is ignored");

        // In-place updates (tool result / streamed preview) mark only that row unmeasured and
        // keep its old height as the estimate until it is drawn again.
        items[5] = tool_item(5, "ok", "some preview");
        let _ = windowed(&mut cache, &items, None, 800.0, bottom);
        assert!(!cache.entries[5].measured);
        assert_eq!(cache.entries[5].height, 50.0);
        assert!(cache.entries[4].measured && cache.entries[6].measured);

        // A width change is debounced: the changed frame stays windowed, the settled width
        // triggers exactly one full measuring pass.
        assert!(
            matches!(cache.prepare(&items, None, 700.0, "en", "model", bottom), TimelinePass::Windowed(_)),
            "first changed-width frame reuses cached heights"
        );
        assert!(matches!(cache.prepare(&items, None, 700.0, "en", "model", bottom), TimelinePass::Measure), "settled width re-measures once");

        // Language / effective-model changes re-measure immediately.
        let entries: Vec<TimelineEntry> = items.iter().map(|item| TimelineEntry { sig: item_sig(item), height: 50.0, measured: true }).collect();
        cache.commit_measured(entries, 0.0, 700.0, "en", "model");
        assert!(matches!(cache.prepare(&items, None, 700.0, "zh", "model", bottom), TimelinePass::Measure), "language change re-measures immediately");
        let entries: Vec<TimelineEntry> = items.iter().map(|item| TimelineEntry { sig: item_sig(item), height: 50.0, measured: true }).collect();
        cache.commit_measured(entries, 0.0, 700.0, "en", "model");
        assert!(matches!(cache.prepare(&items, None, 700.0, "en", "model-2", bottom), TimelinePass::Measure), "effective model change re-measures immediately");
        let entries: Vec<TimelineEntry> = items.iter().map(|item| TimelineEntry { sig: item_sig(item), height: 50.0, measured: true }).collect();
        cache.commit_measured(entries, 0.0, 700.0, "en", "model");
        assert!(matches!(cache.prepare(&items, None, 700.0, "en", "model", bottom), TimelinePass::Windowed(_)), "committed cache is used again");

        // MAX_ITEMS trimming drops the leading row and appends one in the same frame:
        // reconciled by shifting the cache, not by a full re-measure.
        let mut trimmed: Vec<Item> = items[1..].to_vec();
        trimmed.push(user_item(1000, "tail"));
        let _ = windowed(&mut cache, &trimmed, None, 700.0, bottom);
        assert_eq!(cache.entries.len(), trimmed.len());
        assert!(!cache.entries.last().unwrap().measured);
        assert!(cache.entries[..trimmed.len() - 1].iter().all(|entry| entry.measured), "shifted entries keep their heights");

        // Replacing the leading row without a matching shift (session switch / hydration)
        // falls back to a full re-measure.
        let mut replaced = trimmed.clone();
        replaced[0] = user_item(2000, "different session");
        assert!(matches!(cache.prepare(&replaced, None, 700.0, "en", "model", bottom), TimelinePass::Measure), "unreconcilable list resets the cache");
    }

    #[test]
    fn timeline_layout_tracks_plan_height_without_a_full_re_measure() {
        let items: Vec<Item> = (0..5).map(|i| user_item(i, "hello")).collect();
        let top = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 300.0));
        let far_down = Rect::from_min_size(pos2(0.0, 1000.0), vec2(600.0, 300.0));
        let mut cache = measured_cache(&items, 50.0, 800.0);
        let plan = Plan { goal: "ship it".into(), done_criteria: vec!["tests pass".into()], steps: vec!["one".into(), "two".into()] };

        // A new plan appears: still windowed, drawn once against an estimated height.
        let first = windowed(&mut cache, &items, Some(&plan), 800.0, top);
        assert!(first.draw_plan);
        assert_eq!(first.plan_height, TIMELINE_PLAN_ESTIMATE_H);
        assert_eq!(first.start, 0);

        // Once measured, the plan is only laid out while its block is near the viewport.
        cache.record_plan(123.0);
        let near_top = windowed(&mut cache, &items, Some(&plan), 800.0, top);
        assert!(near_top.draw_plan);
        assert_eq!(near_top.plan_height, 123.0);
        let away = windowed(&mut cache, &items, Some(&plan), 800.0, far_down);
        assert!(!away.draw_plan, "an unchanged off-screen plan is not laid out");
        assert_eq!(away.plan_height, 123.0);
        assert_eq!((away.start, away.end), (5, 5), "window is below the last item");

        // Editing the plan re-measures it even when scrolled away, without a full item pass.
        let edited = Plan { goal: "ship it today".into(), ..plan.clone() };
        let changed_plan = matches!(cache.prepare(&items, Some(&edited), 800.0, "en", "model", far_down), TimelinePass::Windowed(plan) if plan.draw_plan);
        assert!(changed_plan, "a changed plan is re-measured on the next windowed pass");

        // Removing the plan frees its space immediately.
        let none = windowed(&mut cache, &items, None, 800.0, top);
        assert!(!none.draw_plan);
        assert_eq!(none.plan_height, 0.0);
        assert!(
            !matches!(cache.prepare(&items, Some(&edited), 800.0, "en", "model", top), TimelinePass::Measure),
            "plan edits never trigger a full measuring pass"
        );
    }

    #[test]
    fn tool_preview_strips_display_line_numbers_and_extracts_notes() {
        // `read` format: right-aligned 5-digit number, `| `, content (blank lines are `65| `).
        let raw = "   64| **观测指标**: 每阶段 token 数。\n   65| \n   66| --\n   67| \n   68| ## 反恶性循环协议（针对“压缩失真 → 再膨胀”）\n   69| \n   70|     indented code\n[truncated: showing lines 64..70 of 200; next offset=71]";
        let cleaned = clean_tool_preview(raw);
        assert!(cleaned.numbered);
        assert_eq!((cleaned.first_line, cleaned.last_line), (64, 70));
        assert_eq!(cleaned.body, "**观测指标**: 每阶段 token 数。\n\n--\n\n## 反恶性循环协议（针对“压缩失真 → 再膨胀”）\n\n    indented code");
        assert_eq!(cleaned.notes, vec!["[truncated: showing lines 64..70 of 200; next offset=71]".to_string()]);
        assert!(!cleaned.body.contains("64|"));

        // Colon and box-drawing separators, blank numbered lines, extra indentation kept.
        let colon = clean_tool_preview("1: first line\n2: \n3:   indented\n4: second");
        assert!(colon.numbered);
        assert_eq!(colon.body, "first line\n\n  indented\nsecond");
        assert_eq!((colon.first_line, colon.last_line), (1, 4));
        let bar = clean_tool_preview("10│ alpha\n11│     beta\n12│");
        assert!(bar.numbered);
        assert_eq!(bar.body, "alpha\n    beta");
        assert_eq!((bar.first_line, bar.last_line), (10, 12));

        // A gap marker inside a numbered read stays a subtle note, rest still stripped.
        let gapped = clean_tool_preview("   1| one\n...\n   3| three\n[truncated]");
        assert!(gapped.numbered);
        assert_eq!(gapped.body, "one\nthree");
        assert_eq!(gapped.notes, vec!["...".to_string(), "[truncated]".to_string()]);

        // Shell output with timestamps is not line-numbered content and stays verbatim.
        let shell = clean_tool_preview("12:30:01 INFO started\n12:30:02 INFO done");
        assert!(!shell.numbered);
        assert_eq!(shell.body, "12:30:01 INFO started\n12:30:02 INFO done");
        assert!(shell.notes.is_empty());
    }

    #[test]
    fn markdown_previews_are_cleaned_and_classified_by_extension() {
        let raw = "    1| # 上下文方案\n    2| \n    3| **首选方案 3**：阶段性总结。\n    4| \n    5| | 指标 | 值 |\n    6| | --- | --- |\n    7| | token | 10 |\n    8| ```python\n    9| print('hi')\n   10| ```\n[truncated: showing lines 1..10 of 40; next offset=11]";
        let cleaned = clean_tool_preview(raw);
        assert!(cleaned.numbered);
        assert!(cleaned.body.starts_with("# 上下文方案\n"));
        assert!(cleaned.body.contains("**首选方案 3**"));
        assert!(cleaned.body.contains("| token | 10 |"));
        assert!(cleaned.body.contains("```python\nprint('hi')\n```"));
        assert!(!cleaned.body.contains("1| "));
        assert_eq!(cleaned.notes, vec!["[truncated: showing lines 1..10 of 40; next offset=11]".to_string()]);
        assert_eq!(classify_preview("read", Some("docs/recommendation.md"), &cleaned, true), PreviewKind::Markdown);
        assert_eq!(classify_preview("read_file", Some("NOTES.MDX"), &cleaned, true), PreviewKind::Markdown);
        assert_eq!(classify_preview("read", Some("guide.markdown"), &cleaned, true), PreviewKind::Markdown);
        assert_eq!(classify_preview("read", Some("notes.txt"), &cleaned, true), PreviewKind::Text);
        assert_eq!(path_extension("C:\\repo\\v1.2\\README.MD"), "md");
        assert_eq!(path_extension("Makefile"), "");
        assert!(is_markdown_path("docs/a.mdx"));

        // Path extraction from the tool-call args (the screenshot's args order).
        let args = serde_json::json!({"limit": 60, "offset": 64, "path": "recommendation.md"});
        assert_eq!(args_file_path(&args).as_deref(), Some("recommendation.md"));
        assert_eq!(args_file_path(&serde_json::json!({"file_path": "src/lib.rs"})).as_deref(), Some("src/lib.rs"));
        assert_eq!(args_file_path(&serde_json::json!({"filePath": "a.tsx"})).as_deref(), Some("a.tsx"));
        assert_eq!(args_file_path(&serde_json::json!({"command": "ls"})), None);

        // A failed read carries an error message, not numbered file content: stay plain text.
        let err = clean_tool_preview("read failed: docs/recommendation.md: No such file or directory");
        assert!(!err.numbered);
        assert_eq!(classify_preview("read", Some("docs/recommendation.md"), &err, false), PreviewKind::Text);
    }

    #[test]
    fn python_and_rust_previews_keep_indentation_and_map_to_code() {
        let raw =
            "    10| def add(a, b):\n    11|     \"\"\"Sum two numbers.\"\"\"\n    12|     # comment\n    13|     total = a + b\n    14|     return total\n";
        let cleaned = clean_tool_preview(raw);
        assert_eq!(
            cleaned.body, "def add(a, b):\n    \"\"\"Sum two numbers.\"\"\"\n    # comment\n    total = a + b\n    return total",
            "only the display prefix and its single separating space are removed; Python indentation stays"
        );
        assert_eq!((cleaned.first_line, cleaned.last_line), (10, 14));
        let args = serde_json::json!({"limit": 60, "offset": 10, "path": "app/math_utils.py"});
        let path = args_file_path(&args);
        assert_eq!(classify_preview("read", path.as_deref(), &cleaned, true), PreviewKind::Code);
        assert_eq!(preview_lang_label(path.as_deref(), PreviewKind::Code, &cleaned.body), "Python");
        assert_eq!(crate::syntax::lang_for("app/math_utils.py"), crate::syntax::Lang::Python);

        let rs = clean_tool_preview("    1| fn main() {\n    2|     let x = 1;\n    3| }");
        assert_eq!(rs.body, "fn main() {\n    let x = 1;\n}");
        assert_eq!(classify_preview("read", Some("src/main.rs"), &rs, true), PreviewKind::Code);
        assert_eq!(preview_lang_label(Some("src/main.rs"), PreviewKind::Code, &rs.body), "Rust");

        let toml = clean_tool_preview("    1| [package]\n    2| name = \"tea\"");
        assert_eq!(classify_preview("read", Some("Cargo.toml"), &toml, true), PreviewKind::Code);
        assert_eq!(preview_lang_label(Some("Cargo.toml"), PreviewKind::Code, &toml.body), "TOML");
        assert_eq!(crate::syntax::lang_for("Cargo.toml"), crate::syntax::Lang::Config);
        let sh = clean_tool_preview("    1| #!/bin/sh\n    2| if true; then echo hi; fi");
        assert_eq!(classify_preview("read", Some("deploy.sh"), &sh, true), PreviewKind::Code);
        assert_eq!(preview_lang_label(Some("deploy.sh"), PreviewKind::Code, &sh.body), "Shell");
        // Extensions without a dedicated tokeniser still render as a captioned code block.
        let html = clean_tool_preview("    1| <h1>Hi</h1>");
        assert_eq!(classify_preview("read", Some("index.html"), &html, true), PreviewKind::Code);
        assert_eq!(preview_lang_label(Some("index.html"), PreviewKind::Code, &html.body), "HTML");
    }

    #[test]
    fn diff_previews_are_classified_and_colored_by_line_kind() {
        let edit_preview = "@@ -10,2 +10,2 @@\n-   10| let x = 1;\n+   10| let x = 2;\n context\n[pre-image: abc123; use revert(path=\"src/main.rs\", handle=\"abc123\") to undo]";
        let cleaned = clean_tool_preview(edit_preview);
        assert!(!cleaned.numbered, "diff +/- prefixes are not display line numbers");
        assert_eq!(cleaned.body, "@@ -10,2 +10,2 @@\n-   10| let x = 1;\n+   10| let x = 2;\n context");
        assert_eq!(cleaned.notes, vec!["[pre-image: abc123; use revert(path=\"src/main.rs\", handle=\"abc123\") to undo]".to_string()]);
        assert_eq!(classify_preview("edit", Some("src/main.rs"), &cleaned, true), PreviewKind::Diff);
        assert_eq!(classify_diff_line("@@ -1,2 +1,2 @@"), DiffLineKind::Hunk);
        assert_eq!(classify_diff_line("-   10| let x = 1;"), DiffLineKind::Del);
        assert_eq!(classify_diff_line("+   10| let x = 2;"), DiffLineKind::Add);
        assert_eq!(classify_diff_line(" context"), DiffLineKind::Context);

        // apply_patch summary-only previews and `*** Begin Patch` diffs.
        let patch = "A docs/new.md (+3 lines)\nD old.txt (pre-image: h1; revert(path=\"old.txt\", handle=\"h1\"))";
        assert!(looks_like_diff(patch));
        assert_eq!(classify_preview("apply_patch", None, &clean_tool_preview(patch), true), PreviewKind::Diff);
        assert!(looks_like_diff("*** Begin Patch\n*** Update File: a.rs\n@@\n-a\n+b\n*** End Patch"));

        // Plain shell output with a lone `+` line is not a diff.
        assert!(!looks_like_diff("cargo test\nrunning 2 tests\n+1 passed\nok"));
        let shell = clean_tool_preview("cargo test\nrunning 2 tests\nok\n[captured output saved: handle=h1. Use read_handle]");
        assert_eq!(classify_preview("shell", None, &shell, true), PreviewKind::Text);
        assert_eq!(shell.notes, vec!["[captured output saved: handle=h1. Use read_handle]".to_string()]);
        // `write` result previews are messages, not file content, even for .md targets.
        let write =
            clean_tool_preview("wrote 5109 bytes (120 lines) to docs/README.md\n[pre-image: h9; use revert(path=\"docs/README.md\", handle=\"h9\") to undo]");
        assert_eq!(classify_preview("write", Some("docs/README.md"), &write, true), PreviewKind::Text);
        assert_eq!(write.notes.len(), 1);
    }

    #[test]
    fn extensionless_previews_fall_back_to_json_or_plain_text() {
        let json_preview = "{\n  \"name\": \"tea\",\n  \"count\": 3\n}";
        let cleaned = clean_tool_preview(json_preview);
        assert_eq!(classify_preview("web_fetch", None, &cleaned, true), PreviewKind::Code);
        assert_eq!(preview_lang_label(None, PreviewKind::Code, &cleaned.body), "JSON");
        let plain = clean_tool_preview("line one\nline two");
        assert_eq!(classify_preview("shell", None, &plain, true), PreviewKind::Text);
        assert_eq!(preview_lang_label(None, PreviewKind::Text, &plain.body), "Text");
        // Numbered read without a path falls back to plain text unless it is JSON.
        let numbered_json = clean_tool_preview("   1| {\n   2|   \"a\": 1\n   3| }");
        assert_eq!(numbered_json.body, "{\n  \"a\": 1\n}");
        assert_eq!(classify_preview("read", None, &numbered_json, true), PreviewKind::Code);
        let numbered_plain = clean_tool_preview("   1| hello\n   2| world");
        assert_eq!(classify_preview("read", None, &numbered_plain, true), PreviewKind::Text);
    }

    #[test]
    fn preview_cap_truncates_on_char_boundaries() {
        let body = "一二三四五";
        let (shown, dropped) = cap_preview_chars(body, 2);
        assert_eq!(shown, "一二");
        assert_eq!(dropped, 3);
        let (same, none) = cap_preview_chars(body, 99);
        assert_eq!((same.as_str(), none), (body, 0));
    }

    #[test]
    fn tool_card_is_open_by_default_and_collapses_via_persisted_state() {
        fn render_card(ctx: &egui::Context, pal: &Palette, toggle_id: Id, args: &Value, preview: &str, links: &mut markdown::LinkCtx<'_>) -> f32 {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 900.0))), ..Default::default() };
            let mut height = 0.0f32;
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_width(600.0);
                    let top = ui.cursor().top();
                    draw_tool_card(ui, pal, toggle_id, "read", args, "ok", preview, 2, links);
                    height = ui.cursor().top() - top;
                });
            });
            height
        }
        let pal = crate::theme::ThemeId::Light.palette();
        let ctx = egui::Context::default();
        let toggle_id = Id::new(("tool-open", "", 7u64, "call-7"));
        let args = serde_json::json!({"limit": 60, "offset": 64, "path": "recommendation.md"});
        let preview = "   64| # 标题\n   65| \n   66| **观测指标**: 每阶段 token 数。\n   67| \n   68| - 第一项\n   69| - 第二项\n";
        let mut on_open = |_: markdown::FileLink| {};
        let mut links = markdown::LinkCtx { resolver: None, on_open: &mut on_open, rects: None };
        // Default state is expanded: renders args + preview document.
        let open_h = render_card(&ctx, pal, toggle_id, &args, preview, &mut links);
        // Collapsed via temp data: only the single header row remains.
        ctx.data_mut(|d| d.insert_temp(toggle_id, false));
        let closed_h = render_card(&ctx, pal, toggle_id, &args, preview, &mut links);
        assert!(open_h > closed_h + 25.0, "expanded card ({open_h}) is taller than collapsed header ({closed_h})");
        // State persists across frames until toggled again.
        let still_closed_h = render_card(&ctx, pal, toggle_id, &args, preview, &mut links);
        assert!((still_closed_h - closed_h).abs() < 0.01, "collapsed state survives across frames");
        ctx.data_mut(|d| d.insert_temp(toggle_id, true));
        let reopened_h = render_card(&ctx, pal, toggle_id, &args, preview, &mut links);
        assert!((reopened_h - open_h).abs() < 0.5, "reopening restores the expanded height");
    }

    #[test]
    fn welcome_clock_text_shows_current_date_and_time() {
        // The welcome subtitle is the current local date/time (year/month/day +
        // hour:minute) with a repaint delay that lands on the next minute tick.
        let (text, until_next) = welcome_clock_text();
        assert!((1..=60).contains(&until_next), "repaint delay must fall within the next minute: {until_next}");
        let now = match time::OffsetDateTime::now_local() {
            Ok(dt) => dt,
            Err(_) => time::OffsetDateTime::now_utc(),
        };
        assert!(text.contains(&now.year().to_string()), "text must contain the current year: {text}");
        assert!(text.contains(':'), "text must include hour:minute: {text}");
        if crate::i18n::lang() == crate::i18n::Lang::Zh {
            assert!(text.contains('年') && text.contains('月') && text.contains('日'), "Chinese year-month-day format expected: {text}");
        } else {
            assert!(text.contains('-'), "ISO-like year-month-day format expected: {text}");
        }
    }
    #[test]
    fn tool_preview_cache_tracks_in_place_preview_mutation() {
        let pal = crate::theme::ThemeId::Light.palette();
        let ctx = egui::Context::default();
        let id_salt = Id::new(("tool-open", "", 42u64, "call-42"));
        let args = serde_json::json!({"path": "src/main.rs"});
        let mut on_open = |_: markdown::FileLink| {};
        let mut links = markdown::LinkCtx { resolver: None, on_open: &mut on_open, rects: None };
        let mut render = |ctx: &egui::Context, preview: &str| -> f32 {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 900.0))), ..Default::default() };
            let mut height = 0.0f32;
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_width(600.0);
                    let top = ui.cursor().top();
                    draw_tool_preview(ui, pal, "read", &args, preview, id_salt, true, &mut links);
                    height = ui.cursor().top() - top;
                });
            });
            height
        };
        let short = "   1| fn main() {\n   2| }\n";
        let long: String = (1..=40).map(|i| format!("{i:>4}| let x_{i} = {i};\n")).collect();
        let h1 = render(&ctx, short);
        let h2 = render(&ctx, short);
        assert!((h1 - h2).abs() < 0.5, "unchanged preview reuses the cache with identical height ({h1} vs {h2})");
        let h3 = render(&ctx, &long);
        assert!(h3 > h1 + 100.0, "in-place preview mutation (same id/seq) re-renders with the new content: {h1} -> {h3}");
    }
}

#[cfg(test)]
#[path = "props_chat.rs"]
mod props;
