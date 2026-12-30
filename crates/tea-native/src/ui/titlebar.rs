//! Self-drawn, cross-platform window title bar.
//!
//! Windows/Linux: the OS window decorations are disabled (`with_decorations(false)`) and
//! this bar provides drag-to-move, double-click-to-maximize, minimize / maximize / close
//! and the sidebar toggle. macOS keeps the native traffic lights (full-size content view,
//! title hidden) and this bar draws underneath them with extra left padding. No Windows
//! DWM or other OS-native title-bar tinting APIs are used — the colours come from the
//! active Tea palette, so every platform gets the same themed chrome.
//!
//! What lives here (chosen for Tea, not copied from another editor):
//! - the borderless hand-written "Tea" brand wordmark;
//! - the text menus **File · Edit · Run · Help** right of the brand (the trailing menus
//!   collapse into a `…` overflow menu when the window is narrow; the open drop-down is
//!   drawn by `ui::menu`);
//! - the centred **global search box** (file / symbol / content / session search with a
//!   results dropdown; Ctrl+P or Ctrl+Shift+F focus it);
//! - the sidebar toggle and the window controls.
//!
//! Everything else lives where it belongs: the view icons (skills / plugins / files /
//! source control / items / memory / chats + settings gear) on the activity rail right under
//! the brand wordmark, the active full-height view (including the Chats history manager with
//! its New chat action) in the left sidebar, the debug panel in its own OS window, and the
//! small dialogs (session defaults / trust / host / problems / events & output) floating
//! over the main window.

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, CursorIcon, FontId, Rect, Response, RichText, Sense, Stroke, Ui, UiBuilder, ViewportCommand,
};

use crate::app::{Menu, NativeApp};
use crate::i18n::t;
use crate::icons::{self, Icon};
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

/// Pressed step for title-bar chrome: one shade stronger than `pal.titlebar_hover`.
fn titlebar_pressed(pal: &Palette) -> Color32 {
    crate::ui::deepen(pal.titlebar_hover, pal, 0.14)
}

fn tb_button(ui: &mut Ui, pal: &Palette, rect: Rect, id: &str, icon: Icon, active: bool, hover: Color32, icon_hover: Color32) -> Response {
    let resp = ui.interact(rect, ui.id().with(id), Sense::click());
    let pressed = resp.is_pointer_button_down_on();
    let bg = if pressed {
        titlebar_pressed(pal)
    } else if resp.hovered() {
        hover
    } else if active {
        pal.selected
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), bg);
    }
    let col = if pressed || resp.hovered() {
        icon_hover
    } else if active {
        pal.primary_ink
    } else {
        pal.titlebar_muted
    };
    crate::ui::hand_cursor(ui, &resp);
    let sz = (rect.width().min(rect.height()) * 0.56).clamp(12.0, 16.0);
    icons::draw(ui.painter(), Rect::from_center_size(rect.center(), vec2(sz, sz)), icon, col);
    resp
}

/// Width of a title-bar menu button: measured 12 px label + 10 px horizontal padding each side.
fn menu_button_width(ui: &Ui, label: &str) -> f32 {
    ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(12.0), Color32::WHITE).size().x + 20.0
}

pub fn draw(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let painter = ui.painter().clone();
    let minimized_maximized = ctx.input(|i| i.viewport().maximized).unwrap_or(false);
    let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);

    // Background: square corners — the bar sits flush above the body (no rounded bottom corners).
    painter.rect_filled(rect, CornerRadius::same(0), pal.titlebar);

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

    // Right-side limit (window controls + the sidebar toggle), needed before placing the
    // menus and the command center.
    let mut right_limit = rect.right() - 10.0 - (30.0 + 8.0);
    if WIN_CONTROLS {
        right_limit -= 3.0 * 44.0;
    }

    // ---- left: borderless "Tea" brand wordmark (after the macOS traffic lights) ----
    // 20 pt ink height; the script's natural aspect makes it ~59 pt wide. The menus sit
    // right of the measured ink rect.
    const BRAND_H: f32 = 20.0;
    let brand_size = icons::brand_wordmark_size(&painter, BRAND_H);
    let brand_x = rect.left() + TRAFFIC_LIGHTS_PAD + 10.0;
    let brand_rect = Rect::from_min_size(pos2(brand_x, cy - brand_size.y / 2.0), brand_size);
    icons::brand_wordmark(&painter, brand_rect.center(), BRAND_H, pal);

    // ---- left: text menus File · Edit · Run · Help (trailing menus collapse into `…`) ----
    let menu_font = FontId::proportional(12.0);
    let menu_gap = 2.0_f32;
    let overflow_w = 30.0_f32;
    let menu_x = brand_rect.right() + 8.0;
    let widths: Vec<f32> = menu::TOP_LEVEL.iter().map(|m| menu_button_width(ui, &menu::title(*m))).collect();
    // Keep room for the centred search box (min 260 px) between the menus and right_limit.
    let menu_room = (right_limit - menu_x - 24.0 - 260.0).max(0.0);
    // Narrow windows (< 1100 px) collapse the trailing menus into the `…` overflow.
    let max_visible = if rect.width() < 1100.0 { 3 } else { 4 };
    let mut shown: Vec<Menu> = Vec::new();
    let mut used = 0.0_f32;
    for (i, m) in menu::TOP_LEVEL.into_iter().enumerate() {
        if i >= max_visible {
            break;
        }
        let w = widths[i] + if shown.is_empty() { 0.0 } else { menu_gap };
        // When this is not the last menu, keep the overflow button's width in reserve.
        let reserve = if i == 3 { 0.0 } else { overflow_w + menu_gap };
        if used + w + reserve > menu_room {
            break;
        }
        used += w;
        shown.push(m);
    }
    let show_overflow = shown.len() < menu::TOP_LEVEL.len();
    app.menu_title_rects.clear();
    let mut mx = menu_x;
    for m in &shown {
        let label = menu::title(*m);
        let w = menu_button_width(ui, &label);
        let r = Rect::from_min_size(pos2(mx, cy - 13.0), vec2(w, 26.0));
        let resp = ui.interact(r, ui.id().with(("menu-title", m.key())), Sense::click());
        crate::ui::accessible_button(&resp, label.clone());
        let open = app.menu_open == Some(*m);
        let pressed = resp.is_pointer_button_down_on();
        if pressed {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_XS), titlebar_pressed(pal));
        } else if open {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_XS), pal.selected);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_XS), pal.titlebar_hover);
        }
        if resp.hovered() || pressed {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        let col = if open { pal.primary_ink } else { pal.titlebar_text };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, menu_font.clone(), col);
        if resp.clicked() {
            app.menu_open = if open { None } else { Some(*m) };
        } else if app.menu_open.is_some() && resp.hovered() {
            // Menu-bar behaviour: while a menu is open, hovering another title switches to it.
            app.menu_open = Some(*m);
        }
        app.menu_title_rects.push((*m, r));
        mx += w + menu_gap;
    }
    if show_overflow {
        let r = Rect::from_min_size(pos2(mx, cy - 13.0), vec2(overflow_w, 26.0));
        let resp = ui.interact(r, ui.id().with("menu-overflow"), Sense::click());
        crate::ui::accessible_button(&resp, t("More"));
        let open = app.menu_open == Some(Menu::Overflow);
        let pressed = resp.is_pointer_button_down_on();
        if pressed {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_XS), titlebar_pressed(pal));
        } else if open {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_XS), pal.selected);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_XS), pal.titlebar_hover);
        }
        if resp.hovered() || pressed {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, "…", FontId::proportional(14.0), if open { pal.primary_ink } else { pal.titlebar_text });
        let resp = resp.on_hover_text(t("More"));
        if resp.clicked() {
            app.menu_open = if open { None } else { Some(Menu::Overflow) };
        } else if app.menu_open.is_some() && resp.hovered() {
            app.menu_open = Some(Menu::Overflow);
        }
        app.menu_title_rects.push((Menu::Overflow, r));
        mx = r.right();
    }
    let menus_right = mx;

    // ---- center: embedded global search box (files / symbols / content / sessions) ----
    let left_limit = menus_right + 12.0;
    let cc_w = (rect.width() * 0.40).clamp(260.0, 560.0).min((right_limit - left_limit - 24.0).max(0.0));
    app.search.anchor = None;
    if cc_w >= 160.0 {
        let center_x = (left_limit + right_limit) / 2.0;
        let cc_rect = Rect::from_center_size(pos2(center_x, cy), vec2(cc_w, 26.0));
        let cc = ui.interact(cc_rect, ui.id().with("cmd-center"), Sense::click());
        let box_focused = app.search.focused || app.search.box_id.map(|id| ctx.memory(|m| m.has_focus(id))).unwrap_or(false);
        // Consume before TextEdit runs: egui's editor also handles Escape and
        // would otherwise hide the event from the explicit clear-and-surrender
        // path below.
        let esc = box_focused && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let fill = if cc.is_pointer_button_down_on() {
            crate::ui::deepen(pal.command_center_hover, pal, 0.12)
        } else if cc.hovered() || box_focused {
            pal.command_center_hover
        } else {
            pal.command_center
        };
        painter.rect_filled(cc_rect, CornerRadius::same(crate::ui::R_SM), fill);
        painter.rect_stroke(cc_rect, CornerRadius::same(crate::ui::R_SM), Stroke::new(1.0_f32, pal.command_center_border), egui::StrokeKind::Inside);
        app.search.anchor = Some(cc_rect);
        let text_col = if focused { pal.titlebar_text } else { pal.titlebar_muted };
        let mut child = ui.new_child(UiBuilder::new().max_rect(cc_rect.shrink2(vec2(9.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        child.spacing_mut().item_spacing.x = 6.0;
        let (ir, _) = child.allocate_exact_size(vec2(14.0, 20.0), Sense::hover());
        icons::draw(child.painter(), Rect::from_center_size(ir.center(), vec2(13.0, 13.0)), Icon::Search, pal.titlebar_muted);
        let hint = t(app.search.scope.hint_key());
        let te = egui::TextEdit::singleline(&mut app.search.query)
            .frame(false)
            .hint_text(RichText::new(hint).color(pal.titlebar_muted).size(12.5))
            .desired_width((cc_rect.width() - 48.0).max(40.0))
            .font(FontId::proportional(12.5))
            .text_color(text_col)
            // Fill the 26 px search box and centre the text vertically in it (the default
            // top-aligned galley sits ~1 px high inside the taller allocated rect).
            .min_size(vec2(0.0, 26.0))
            .vertical_align(egui::Align::Center);
        // A single-line TextEdit surrenders focus when Enter is pressed, so remember whether
        // the search box was focused before this frame's widget ran (for Enter / ↑ / ↓ / Esc).
        let focused_prev = app.search.box_id.map(|id| ctx.memory(|m| m.focused()) == Some(id)).unwrap_or(false);
        let tresp = child.add(te);
        app.search.box_id = Some(tresp.id);
        let mut requested_focus = false;
        if app.search.focus {
            tresp.request_focus();
            requested_focus = true;
            app.search.focus = false;
            app.search.hide_dropdown = false;
            app.search.active = 0;
        }
        if cc.clicked() {
            tresp.request_focus();
            requested_focus = true;
            app.search.hide_dropdown = false;
        }
        if tresp.changed() {
            app.search.pending = true;
            app.search.last_change = Some(std::time::Instant::now());
            app.search.active = 0;
            app.search.hide_dropdown = false;
        }
        if tresp.has_focus() || focused_prev {
            let (down, up, enter) = ctx.input(|i| (i.key_pressed(egui::Key::ArrowDown), i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::Enter)));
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
            if enter && n > 0 && !app.search.hide_dropdown && !app.blocking_modal_active() {
                if let Some(h) = rows.get(app.search.active.min(n - 1)).cloned() {
                    crate::ui::title_search::open(app, &h, ctx);
                }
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
            app.search.focused = false;
        } else {
            app.search.focused = tresp.has_focus() || requested_focus;
        }
        crate::ui::title_search::draw(app, ctx, cc_rect, rect.bottom());
    }

    // ---- right: sidebar toggle + window controls ----
    let mut x = rect.right();
    if WIN_CONTROLS {
        // Window-control hit rects: 40×28 centred exactly on the bar's centre line inside each
        // 44 px column, so the icons (drawn at the rect centre) sit on the title-bar midline.
        // Close
        let r_close = Rect::from_center_size(pos2(x - 24.0, cy), vec2(40.0, 28.0));
        let resp = ui.interact(r_close, ui.id().with("wc-close"), Sense::click());
        crate::ui::accessible_button(&resp, t("Close"));
        let pressed = resp.is_pointer_button_down_on();
        if pressed {
            painter.rect_filled(r_close, CornerRadius::same(crate::ui::R_SM), crate::ui::mix(CLOSE_HOVER, Color32::BLACK, 0.16));
        } else if resp.hovered() {
            painter.rect_filled(r_close, CornerRadius::same(crate::ui::R_SM), CLOSE_HOVER);
        }
        icons::draw(
            &painter,
            Rect::from_center_size(r_close.center(), vec2(13.5, 13.5)),
            Icon::Close,
            if resp.hovered() || pressed {
                Color32::WHITE
            } else if focused {
                pal.titlebar_text
            } else {
                pal.titlebar_muted
            },
        );
        if resp.clicked() {
            app.request_window_close(ctx);
        }
        let _ = resp.on_hover_text(t("Close"));
        x -= 44.0;

        // Maximize / restore
        let r_max = Rect::from_center_size(pos2(x - 24.0, cy), vec2(40.0, 28.0));
        let resp = ui.interact(r_max, ui.id().with("wc-max"), Sense::click());
        crate::ui::accessible_button(&resp, if minimized_maximized { t("Restore") } else { t("Maximize") });
        let pressed = resp.is_pointer_button_down_on();
        if pressed {
            painter.rect_filled(r_max, CornerRadius::same(crate::ui::R_SM), titlebar_pressed(pal));
        } else if resp.hovered() {
            painter.rect_filled(r_max, CornerRadius::same(crate::ui::R_SM), pal.titlebar_hover);
        }
        icons::draw(
            &painter,
            Rect::from_center_size(r_max.center(), vec2(13.5, 13.5)),
            if minimized_maximized { Icon::Restore } else { Icon::Maximize },
            if focused || resp.hovered() || pressed { pal.titlebar_text } else { pal.titlebar_muted },
        );
        if resp.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!minimized_maximized));
        }
        let _ = resp.on_hover_text(if minimized_maximized { t("Restore") } else { t("Maximize") });
        x -= 44.0;

        // Minimize
        let r_min = Rect::from_center_size(pos2(x - 24.0, cy), vec2(40.0, 28.0));
        let resp = ui.interact(r_min, ui.id().with("wc-min"), Sense::click());
        crate::ui::accessible_button(&resp, t("Minimize"));
        let pressed = resp.is_pointer_button_down_on();
        if pressed {
            painter.rect_filled(r_min, CornerRadius::same(crate::ui::R_SM), titlebar_pressed(pal));
        } else if resp.hovered() {
            painter.rect_filled(r_min, CornerRadius::same(crate::ui::R_SM), pal.titlebar_hover);
        }
        icons::draw(
            &painter,
            Rect::from_center_size(r_min.center(), vec2(13.5, 13.5)),
            Icon::Minimize,
            if focused || resp.hovered() || pressed { pal.titlebar_text } else { pal.titlebar_muted },
        );
        if resp.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        }
        let _ = resp.on_hover_text(t("Minimize"));
        x -= 44.0;

        x -= 8.0;
    } else {
        // macOS: the native traffic lights are drawn by the OS in the overlay strip; the
        // right side hosts the sidebar toggle.
        x -= 8.0;
    }
    // Sidebar toggle (the only layout toggle left: the right panel and terminal dock are gone).
    {
        let r = Rect::from_center_size(pos2(x - 15.0, cy), vec2(28.0, 26.0));
        let resp = tb_button(ui, pal, r, "toggle-title-sidebar", Icon::PanelLeft, app.sidebar_open, pal.titlebar_hover, pal.titlebar_text);
        crate::ui::accessible_button(&resp, t("Collapse sidebar"));
        let resp = resp.on_hover_text(t("Collapse sidebar"));
        if resp.clicked() {
            app.set_sidebar_open(!app.sidebar_open, ctx);
        }
    }

    // Open drop-down menu (drawn last so it floats above the search box).
    menu::draw_popup(app, ctx, rect);

    let _ = focused;
}
