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
//! - the centred **global search box** (file / symbol / content / session search with a
//!   results dropdown; Ctrl+P or Ctrl+Shift+F focus it);
//! - the layout toggles (right panel · terminal · sidebar) and the window controls.
//! Everything else lives where it belongs: the view icons (skills / plugins / files /
//! changes) on the activity rail right under the brand tile, the active view + chat history
//! (+ New chat) in the left sidebar, debugging in the right sidebar, prompts & settings in
//! the Settings sheet, model / workspace / context in the composer.

use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, CursorIcon, FontId, Rect, Response, RichText, Sense, Stroke, Ui, UiBuilder, ViewportCommand};

use crate::app::NativeApp;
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

    // ---- center: embedded global search box (files / symbols / content / sessions) ----
    let left_limit = brand_rect.right() + 12.0;
    let cc_w = (rect.width() * 0.40)
        .clamp(260.0, 560.0)
        .min((right_limit - left_limit - 24.0).max(0.0));
    app.search.anchor = None;
    if cc_w >= 160.0 {
        let center_x = (left_limit + right_limit) / 2.0;
        let cc_rect = Rect::from_center_size(pos2(center_x, cy), vec2(cc_w, 26.0));
        let cc = ui.interact(cc_rect, ui.id().with("cmd-center"), Sense::click());
        let box_focused = app.search.box_id.map(|id| ctx.memory(|m| m.has_focus(id))).unwrap_or(false);
        let fill = if cc.hovered() || box_focused { pal.command_center_hover } else { pal.command_center };
        painter.rect_filled(cc_rect, CornerRadius::same(crate::ui::R_SM), fill);
        painter.rect_stroke(cc_rect, CornerRadius::same(crate::ui::R_SM), Stroke::new(1.0_f32, pal.command_center_border), egui::StrokeKind::Inside);
        app.search.anchor = Some(cc_rect);
        let text_col = if focused { pal.titlebar_text } else { pal.titlebar_muted };
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(cc_rect.shrink2(vec2(9.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.spacing_mut().item_spacing.x = 6.0;
        let (ir, _) = child.allocate_exact_size(vec2(14.0, 20.0), Sense::hover());
        icons::draw(child.painter(), Rect::from_center_size(ir.center(), vec2(13.0, 13.0)), Icon::Search, pal.titlebar_muted);
        let hint = t("Search files, symbols, content…");
        let te = egui::TextEdit::singleline(&mut app.search.query)
            .frame(false)
            .hint_text(RichText::new(hint).color(pal.titlebar_muted).size(12.5))
            .desired_width((cc_rect.width() - 48.0).max(40.0))
            .font(FontId::proportional(12.5))
            .text_color(text_col);
        // A single-line TextEdit surrenders focus when Enter is pressed, so remember whether
        // the search box was focused before this frame's widget ran (for Enter / ↑ / ↓ / Esc).
        let focused_prev = app.search.box_id.map(|id| ctx.memory(|m| m.focused()) == Some(id)).unwrap_or(false);
        let tresp = child.add(te);
        app.search.box_id = Some(tresp.id);
        if app.search.focus {
            tresp.request_focus();
            app.search.focus = false;
            app.search.hide_dropdown = false;
            app.search.active = 0;
        }
        if cc.clicked() {
            tresp.request_focus();
            app.search.hide_dropdown = false;
        }
        if tresp.changed() {
            app.search.pending = true;
            app.search.last_change = Some(std::time::Instant::now());
            app.search.active = 0;
            app.search.hide_dropdown = false;
        }
        if tresp.has_focus() || focused_prev {
            let (down, up, enter, esc) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowDown),
                    i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::Enter),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            let rows = crate::ui::title_search::hits(app);
            let n = rows.len();
            if down && n > 0 {
                app.search.active = (app.search.active + 1) % n;
                app.search.scroll_active = true;
                app.search.hide_dropdown = false;
            }
            if up && n > 0 {
                app.search.active = if app.search.active == 0 { n - 1 } else { app.search.active - 1 };
                app.search.scroll_active = true;
                app.search.hide_dropdown = false;
            }
            if enter && n > 0 && !app.search.hide_dropdown {
                if let Some(h) = rows.get(app.search.active.min(n - 1)).cloned() {
                    crate::ui::title_search::open(app, &h, ctx);
                }
            }
            if esc {
                app.search.query.clear();
                app.search.hide_dropdown = true;
                app.search.pending = false;
                app.search.loading = false;
                app.search.pending_parts = 0;
                app.search.file_results.clear();
                app.search.symbol_results.clear();
                app.search.content_results.clear();
                app.search.session_results.clear();
                tresp.surrender_focus();
            }
        }
        crate::ui::title_search::draw(app, ctx, cc_rect, rect.bottom());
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
