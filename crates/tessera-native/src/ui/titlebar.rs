//! Self-drawn, cross-platform window title bar.
//!
//! Windows/Linux: the OS window decorations are disabled (`with_decorations(false)`) and
//! this bar provides drag-to-move, double-click-to-maximize, minimize / maximize / close
//! and the layout toggles. macOS keeps the native traffic lights (full-size content view,
//! title hidden) and this bar draws underneath them with extra left padding. No Windows
//! DWM or other OS-native title-bar tinting APIs are used — the colours come from the
//! active Tessera palette, so every platform gets the same themed chrome.
//!
//! What lives here (chosen for Tessera, not copied from another editor):
//! - the green "Tea" brand tile;
//! - a primary **New chat** pill (chat is the app's main action, reachable even when the
//!   sidebar is collapsed or an editor tab is focused);
//! - the centred **command center** (workspace name → Quick Open);
//! - the layout toggles (right panel · terminal · sidebar) and the window controls.
//! Everything else lives where it belongs: views and Settings in the sidebar, model /
//! workspace / context in the composer, editing & debugging via their own shortcuts.

use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, CursorIcon, FontId, Rect, Response, Sense, Stroke, Ui, ViewportCommand};
use eframe::egui::Align2;

use crate::app::{NativeApp, SidePanel};
use crate::icons::{self, Icon};
use crate::i18n::t;
use crate::theme::Palette;

pub const CLOSE_HOVER: Color32 = Color32::from_rgb(0xe8, 0x11, 0x23);

#[cfg(target_os = "macos")]
pub const TRAFFIC_LIGHTS_PAD: f32 = 78.0;
#[cfg(not(target_os = "macos"))]
pub const TRAFFIC_LIGHTS_PAD: f32 = 0.0;

#[cfg(not(target_os = "macos"))]
const WIN_CONTROLS: bool = true;
#[cfg(target_os = "macos")]
const WIN_CONTROLS: bool = false;

fn tb_button(ui: &mut Ui, pal: &Palette, rect: Rect, id: &str, icon: Icon, active: bool, hover: Color32, icon_hover: Color32) -> Response {
    let resp = ui.interact(rect, ui.id().with(id), Sense::click());
    let bg = if resp.hovered() { hover } else if active { pal.selected } else { Color32::TRANSPARENT };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), bg);
    }
    let col = if resp.hovered() { icon_hover } else if active { pal.primary_ink } else { pal.titlebar_muted };
    let sz = (rect.width().min(rect.height()) * 0.56).clamp(12.0, 16.0);
    icons::draw(ui.painter(), Rect::from_center_size(rect.center(), vec2(sz, sz)), icon, col);
    resp
}

pub fn draw(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let painter = ui.painter().clone();
    let minimized_maximized = ctx.input(|i| i.viewport().maximized).unwrap_or(false);
    let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);

    // Background: rounded bottom corners (a soft sheet above the body).
    let bar_radius = egui::CornerRadius { nw: 0, ne: 0, sw: crate::ui::R_XL, se: crate::ui::R_XL };
    painter.rect_filled(rect, bar_radius, pal.titlebar);

    // Drag / double-click region for the whole bar (buttons registered later win hit tests).
    let bg = ui.interact(rect, ui.id().with("titlebar-drag"), Sense::click_and_drag());
    if bg.drag_started() && !minimized_maximized {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }
    if bg.double_clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!minimized_maximized));
    }
    if bg.dragged() {
        ctx.set_cursor_icon(CursorIcon::Grabbing);
    }

    let cy = rect.center().y;

    // Right-side limit (window controls + layout toggles), needed before placing the
    // New chat pill and the command center. Layout toggles exist on every platform.
    let mut right_limit = rect.right() - 10.0 - (3.0 * 30.0 + 8.0);
    if WIN_CONTROLS {
        right_limit -= 3.0 * 44.0;
    }

    // ---- left: brand tile (after the macOS traffic lights) ----
    let brand_x = rect.left() + TRAFFIC_LIGHTS_PAD + 10.0;
    let brand_rect = Rect::from_min_size(pos2(brand_x, cy - 10.0), vec2(20.0, 20.0));
    icons::brand_tile(&painter, brand_rect.min, 20.0, pal);

    // ---- left: primary "New chat" pill ----
    let mut left_limit = brand_rect.right() + 12.0;
    app.new_chat_rect = None;
    {
        let label = t("New chat");
        let font = FontId::proportional(12.5);
        let text_w = painter.layout_no_wrap(label.clone(), font.clone(), pal.titlebar_text).size().x;
        let pill_h = 26.0_f32;
        let pill_w = 10.0 + 15.0 + 6.0 + text_w + 12.0;
        let r = Rect::from_min_size(pos2(brand_rect.right() + 10.0, cy - pill_h / 2.0), vec2(pill_w, pill_h));
        // Only draw the pill when a usable command center still fits beside it.
        if right_limit - r.right() >= 280.0 {
            let resp = ui.interact(r, ui.id().with("title-new-chat"), Sense::click());
            let fill = if resp.hovered() { pal.selected } else { pal.primary_soft };
            let radius = CornerRadius::same((pill_h / 2.0) as u8);
            painter.rect_filled(r, radius, fill);
            painter.rect_stroke(r, radius, Stroke::new(1.0_f32, pal.primary_soft_2), egui::StrokeKind::Inside);
            let fg = if resp.hovered() { pal.primary_ink } else { pal.primary_ink };
            icons::draw(&painter, Rect::from_center_size(pos2(r.left() + 10.0 + 7.5, cy), vec2(15.0, 15.0)), Icon::ChatNew, fg);
            painter.text(pos2(r.left() + 10.0 + 15.0 + 6.0, cy), Align2::LEFT_CENTER, label, font, fg);
            let resp = resp.on_hover_text(t("New chat"));
            if resp.clicked() {
                app.new_chat();
                app.panel = SidePanel::Chats;
                app.sidebar_open = true;
                app.settings_open = false;
                app.settings.sessions_collapsed = false;
                app.save_settings();
            }
            app.new_chat_rect = Some(r);
            left_limit = r.right() + 12.0;
        }
    }

    // ---- center: command center (workspace name → Quick Open), centred in the free space ----
    let cc_w = (rect.width() * 0.36)
        .clamp(220.0, 520.0)
        .min((right_limit - left_limit - 24.0).max(0.0));
    if cc_w >= 120.0 {
        let center_x = (left_limit + right_limit) / 2.0;
        let cc_rect = Rect::from_center_size(pos2(center_x, cy), vec2(cc_w, 26.0));
        let cc = ui.interact(cc_rect, ui.id().with("cmd-center"), Sense::click());
        let fill = if cc.hovered() { pal.command_center_hover } else { pal.command_center };
        painter.rect_filled(cc_rect, CornerRadius::same(crate::ui::R_SM), fill);
        painter.rect_stroke(cc_rect, CornerRadius::same(crate::ui::R_SM), Stroke::new(1.0_f32, pal.command_center_border), egui::StrokeKind::Inside);
        let ws = app.workspace_name();
        let label = if ws.is_empty() { "Tessera".to_string() } else { ws };
        let text_col = if focused { pal.titlebar_text } else { pal.titlebar_muted };
        let icon_col = pal.titlebar_muted;
        let icon_rect = Rect::from_center_size(pos2(cc_rect.left() + 15.0, cy), vec2(12.5, 12.5));
        icons::draw(&painter, icon_rect, Icon::Search, icon_col);
        let galley = painter.layout(label.clone(), FontId::proportional(12.5), text_col, cc_w - 44.0);
        let text_pos = pos2(cc_rect.left() + 27.0, cy - galley.size().y / 2.0);
        painter.galley(text_pos, galley, text_col);
        let cc = cc.on_hover_text(format!("{}  (Ctrl+P)", t("Quick Open")));
        if cc.clicked() {
            app.open_quick(true, false);
        }
    }

    // ---- right: layout toggles + window controls ----
    let mut x = rect.right();
    if WIN_CONTROLS {
        // Close
        let r_close = Rect::from_min_max(pos2(x - 44.0, rect.top() + 2.0), pos2(x - 4.0, rect.bottom() - 3.0));
        let resp = ui.interact(r_close, ui.id().with("wc-close"), Sense::click());
        if resp.hovered() {
            painter.rect_filled(r_close, CornerRadius::same(crate::ui::R_SM), CLOSE_HOVER);
        }
        icons::draw(&painter, Rect::from_center_size(r_close.center(), vec2(13.5, 13.5)), Icon::Close, if resp.hovered() { Color32::WHITE } else if focused { pal.titlebar_text } else { pal.titlebar_muted });
        if resp.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        let _ = resp.on_hover_text(t("Close"));
        x -= 44.0;

        // Maximize / restore
        let r_max = Rect::from_min_max(pos2(x - 44.0, rect.top() + 2.0), pos2(x - 4.0, rect.bottom() - 3.0));
        let resp = ui.interact(r_max, ui.id().with("wc-max"), Sense::click());
        if resp.hovered() {
            painter.rect_filled(r_max, CornerRadius::same(crate::ui::R_SM), pal.titlebar_hover);
        }
        icons::draw(
            &painter,
            Rect::from_center_size(r_max.center(), vec2(13.5, 13.5)),
            if minimized_maximized { Icon::Restore } else { Icon::Maximize },
            if focused { pal.titlebar_text } else { pal.titlebar_muted },
        );
        if resp.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!minimized_maximized));
        }
        let _ = resp.on_hover_text(if minimized_maximized { t("Restore") } else { t("Maximize") });
        x -= 44.0;

        // Minimize
        let r_min = Rect::from_min_max(pos2(x - 44.0, rect.top() + 2.0), pos2(x - 4.0, rect.bottom() - 3.0));
        let resp = ui.interact(r_min, ui.id().with("wc-min"), Sense::click());
        if resp.hovered() {
            painter.rect_filled(r_min, CornerRadius::same(crate::ui::R_SM), pal.titlebar_hover);
        }
        icons::draw(&painter, Rect::from_center_size(r_min.center(), vec2(13.5, 13.5)), Icon::Minimize, if focused { pal.titlebar_text } else { pal.titlebar_muted });
        if resp.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        }
        let _ = resp.on_hover_text(t("Minimize"));
        x -= 44.0;

        x -= 8.0;
    } else {
        // macOS: the native traffic lights are drawn by the OS in the overlay strip; the
        // right side hosts the same layout toggles.
        x -= 8.0;
    }
    // Layout toggles (right panel · terminal · primary sidebar).
    let toggles: [(Icon, bool, &str, &str); 3] = [
        (Icon::PanelRight, app.right_open, "toggle-title-right", "Show items panel"),
        (Icon::Terminal, app.terminal_open, "toggle-title-terminal", "Toggle terminal panel (Ctrl+`)"),
        (Icon::PanelLeft, app.sidebar_open, "toggle-title-sidebar", "Collapse sidebar"),
    ];
    for (icon, active, id, tip) in toggles {
        let r = Rect::from_center_size(pos2(x - 15.0, cy), vec2(28.0, 26.0));
        let resp = tb_button(ui, pal, r, id, icon, active, pal.titlebar_hover, pal.titlebar_text);
        let resp = resp.on_hover_text(t(tip));
        if resp.clicked() {
            match id {
                "toggle-title-sidebar" => {
                    app.sidebar_open = !app.sidebar_open;
                    app.save_settings();
                }
                "toggle-title-terminal" => app.terminal_toggle(),
                _ => {
                    app.right_open = !app.right_open;
                    if app.right_open {
                        app.refresh_orch();
                    }
                    app.save_settings();
                }
            }
        }
        x -= 30.0;
    }

    let _ = focused;
}
