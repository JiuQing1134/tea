//! VS Code-style, self-drawn window title bar (cross-platform).
//!
//! Windows/Linux: the OS window decorations are disabled (`with_decorations(false)`) and
//! this bar provides drag-to-move, double-click-to-maximize, minimize / maximize / close
//! and the layout toggles. macOS keeps the native traffic lights (full-size content view,
//! title hidden) and this bar draws underneath them with extra left padding. No Windows
//! DWM or other OS-native title-bar tinting APIs are used — the colours come from the
//! active Tessera palette, so every platform gets the same themed chrome.

use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, CursorIcon, FontId, Rect, Response, RichText, Sense, Stroke, Ui, ViewportCommand};
use eframe::egui::Align2;

use crate::app::NativeApp;
use crate::icons::{self, Icon};
use crate::i18n::t;
use crate::theme::Palette;
use crate::ui::menu;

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

    let _h = rect.height();
    let cy = rect.center().y;

    // ---- left: brand tile (after the macOS traffic lights) ----
    let brand_x = rect.left() + TRAFFIC_LIGHTS_PAD + 10.0;
    let brand_rect = Rect::from_min_size(pos2(brand_x, cy - 10.0), vec2(20.0, 20.0));
    icons::brand_tile(&painter, brand_rect.min, 20.0, pal);

    // Right-side limit (window controls + layout toggles), needed before placing the menu bar.
    // (Layout toggles exist on every platform, so always reserve their 3x30px + gaps.)
    let mut right_limit = rect.right() - 10.0 - (3.0 * 30.0 + 8.0);
    if WIN_CONTROLS {
        right_limit -= 3.0 * 44.0;
    }

    // ---- left: menu bar (File / Edit / View / Go / Run / Terminal / Help + overflow …) ----
    // Menu commands are Tessera's own (chat / workspace / editor / debug / terminal / panels).
    app.menu_title_rects.clear();
    let menu_font = FontId::proportional(12.5);
    let menu_limit = (right_limit - 200.0).max(brand_rect.right());
    let menu_start = brand_rect.right() + 8.0;
    let labels: Vec<(menu::MenuId, String, f32)> = menu::TOP_LEVEL
        .iter()
        .map(|id| {
            let label = menu::title(*id);
            let w = painter.layout_no_wrap(label.clone(), menu_font.clone(), pal.titlebar_text).size().x + 14.0;
            (*id, label, w)
        })
        .collect();
    let overflow_w = 28.0_f32;
    let mut fits = 0usize;
    let mut used = 0.0_f32;
    while fits < labels.len() && menu_start + used + labels[fits].2 + 2.0 <= menu_limit {
        used += labels[fits].2 + 2.0;
        fits += 1;
    }
    if fits < labels.len() {
        // Make room for the overflow button when not every menu fits.
        while fits > 0 && menu_start + used + overflow_w > menu_limit {
            fits -= 1;
            used -= labels[fits].2 + 2.0;
        }
    }
    let mut mx = menu_start;
    let open_menu = app.menu_open;
    let mut click_menu: Option<Option<menu::MenuId>> = None; // Some(None) = close
    let mut hover_switch: Option<menu::MenuId> = None;
    for (i, (id, label, w)) in labels.iter().enumerate() {
        if i >= fits {
            break;
        }
        let r = Rect::from_min_size(pos2(mx, rect.top() + 4.0), vec2(*w, rect.height() - 8.0));
        let resp = ui.interact(r, ui.id().with(("menu-title", *id as usize)), Sense::click());
        let is_open = open_menu == Some(*id);
        if is_open {
            painter.rect_filled(r, CornerRadius::same(crate::ui::R_SM), pal.selected);
        } else if resp.hovered() {
            painter.rect_filled(r, CornerRadius::same(crate::ui::R_SM), pal.titlebar_hover);
        }
        let col = if is_open {
            pal.primary_ink
        } else if resp.hovered() || focused {
            pal.titlebar_text
        } else {
            pal.titlebar_muted
        };
        painter.text(r.center(), Align2::CENTER_CENTER, label.clone(), menu_font.clone(), col);
        if resp.clicked() {
            click_menu = Some(if is_open { None } else { Some(*id) });
        } else if resp.hovered() && open_menu.is_some() && !is_open {
            hover_switch = Some(*id);
        }
        app.menu_title_rects.push((*id, r));
        mx += *w + 2.0;
    }
    if fits < labels.len() {
        let r = Rect::from_min_size(pos2(mx, rect.top() + 4.0), vec2(overflow_w, rect.height() - 8.0));
        let resp = ui.interact(r, ui.id().with("menu-title-overflow"), Sense::click());
        let is_open = open_menu == Some(menu::MenuId::Overflow);
        if is_open {
            painter.rect_filled(r, CornerRadius::same(crate::ui::R_SM), pal.selected);
        } else if resp.hovered() {
            painter.rect_filled(r, CornerRadius::same(crate::ui::R_SM), pal.titlebar_hover);
        }
        let col = if is_open {
            pal.primary_ink
        } else if resp.hovered() || focused {
            pal.titlebar_text
        } else {
            pal.titlebar_muted
        };
        for dx in [-4.5_f32, 0.0, 4.5] {
            painter.circle_filled(pos2(r.center().x + dx, r.center().y), 1.3, col);
        }
        let resp = resp.on_hover_text(t("More"));
        if resp.clicked() {
            click_menu = Some(if is_open { None } else { Some(menu::MenuId::Overflow) });
        }
        app.menu_title_rects.push((menu::MenuId::Overflow, r));
        mx += overflow_w + 2.0;
    }
    match click_menu {
        Some(sel) => app.menu_open = sel,
        None => {
            if let Some(id) = hover_switch {
                app.menu_open = Some(id);
            }
        }
    }

    // ---- center: command center (workspace name → Quick Open), centred in the free space ----
    let left_limit = mx + 8.0;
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
        let galley = painter.layout(
            label.clone(),
            FontId::proportional(12.5),
            text_col,
            cc_w - 44.0,
        );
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
        icons::draw(&painter, Rect::from_center_size(r_close.center(), vec2(13.5, 13.5)), Icon::Close, if resp.hovered() { Color32::WHITE } else { if focused { pal.titlebar_text } else { pal.titlebar_muted } });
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
        // Layout toggles (VS Code: primary sidebar · panel · secondary sidebar)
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
    } else {
        // macOS: the native traffic lights are drawn by the OS in the overlay strip; the
        // right side hosts the same layout toggles (no HTML window buttons).
        x -= 8.0;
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
                        app.save_settings();
                    }
                }
            }
            x -= 30.0;
        }
    }

    // Open drop-down menu (foreground area above the rest of the UI).
    menu::draw_popup(app, ctx, rect);

    // Dimmed title when the window is unfocused.
    let _ = focused;
    let _ = RichText::new("");
}
