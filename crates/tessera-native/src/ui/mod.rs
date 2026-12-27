//! UI rendering for the native Tessera app: self-drawn title bar (brand, embedded global
//! search box with its results dropdown, layout toggles, window controls), the left activity
//! rail (Skills / Plugins / Files / Changes icons pinned under the brand tile), the left
//! sidebar (active view + bottom chat history with its New chat "+"), chat / editor /
//! terminal main area, right sidebar (Debug panel by default, plus Items / Activity and the
//! terminal dock), settings hub (incl. Prompts) and modals.

pub mod chat;
pub mod debug;
pub mod editor;
pub mod overlays;
pub mod right;
pub mod settings;
pub mod sidebar;
pub mod titlebar;
pub mod title_search;

use eframe::egui::{
    self, pos2, vec2, Color32, CornerRadius, CursorIcon, FontId, Key, Margin, Modifiers, Rect, Response, RichText, Sense, Stroke, Ui,
    UiBuilder, Vec2,
};
use std::time::Duration;

use crate::app::NativeApp;
use crate::icons::{self, Icon};
use crate::theme::Palette;

pub const TITLEBAR_H: f32 = 36.0;
/// Corner radius scale (a consistent rounded language across every surface).
pub const R_XS: u8 = 6;
pub const R_SM: u8 = 8;
pub const R_MD: u8 = 10;
pub const R_LG: u8 = 12;
pub const R_XL: u8 = 14;
pub const R_XXL: u8 = 18;
/// Horizontal padding a `text_field` adds around its text (8 px on each side), so callers
/// computing a row width subtract it from the outer width they want the box to occupy.
pub const FIELD_PAD_X: f32 = 16.0;
/// Narrowest the right sidebar can be dragged: keeps the `Debug · Items · Activity` header
/// (plus its close button) fitting in every language, and leaves the debug form rows room.
pub const RIGHT_W_MIN: f32 = 280.0;
pub const RIGHT_W_MAX: f32 = 460.0;

// ------------------------------------------------------------------ small painting helpers

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()), lerp(a.a(), b.a()))
}

pub fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// The app's standard single-line text field: 28 px tall (same as `text_button`), 8/5 px
/// padding, 12.5 px proportional or 12 px monospace text and a matching hint. Every form
/// input uses this so boxes, button heights and type sizes stay in proportion. The
/// `min_size` pins the outer height to 28 px — the font row height alone would make a
/// monospace field ~24 px, visibly shorter than the button beside it.
pub fn text_field(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str, width: f32, mono: bool) -> Response {
    let font = if mono { FontId::monospace(12.0) } else { FontId::proportional(12.5) };
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(RichText::new(hint).size(12.0).color(pal.placeholder))
            .desired_width(width)
            .font(font)
            .text_color(pal.text)
            .margin(Margin::symmetric(8, 5))
            .min_size(Vec2::new(0.0, 28.0))
            .vertical_align(egui::Align::Center),
    )
}

/// Width a `text_button` needs for `label` (measured text + 2 × button padding; egui's
/// Button allocates the padding but not the stroke), so a row can give the remaining width
/// to a text field without clipping in any language.
pub fn button_width(ui: &Ui, label: &str) -> f32 {
    let tw = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(12.5), Color32::WHITE).size().x;
    tw + 2.0 * ui.spacing().button_padding.x
}

/// Side-panel scroll areas use solid scroll bars: they reserve their own gutter instead of
/// floating over the content, so right-aligned buttons and fields never sit underneath the
/// bar (which would swallow clicks near their right edge).
pub fn solid_scroll_style(ui: &mut Ui) {
    ui.style_mut().spacing.scroll = egui::style::ScrollStyle::solid();
}

/// A compact vector icon button with hover / active painting.
pub fn icon_button(ui: &mut Ui, pal: &Palette, icon: Icon, size: f32, active: bool, tooltip: impl AsRef<str>) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    paint_icon_button(ui, pal, rect, &resp, icon, active);
    let tip = tooltip.as_ref();
    if tip.is_empty() { resp } else { resp.on_hover_text(tip) }
}

pub fn paint_icon_button(ui: &Ui, pal: &Palette, rect: Rect, resp: &Response, icon: Icon, active: bool) {
    let bg = if active {
        pal.selected
    } else if resp.hovered() {
        pal.surface_3
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(R_SM), bg);
    }
    let col = if active { pal.primary_ink } else if resp.hovered() { pal.text } else { pal.text_2 };
    let sz = (rect.width() * 0.62).round().clamp(13.0, 20.0);
    icons::draw(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(sz)), icon, col);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    Primary,
    Soft,
    Ghost,
    Danger,
    DangerGhost,
    Subtle,
}

pub fn btn_colors(pal: &Palette, kind: Btn) -> (Color32, Color32, Color32) {
    match kind {
        Btn::Primary => (pal.primary, Color32::WHITE, pal.primary),
        Btn::Soft => (pal.primary_soft, pal.primary_ink, pal.primary_soft_2),
        Btn::Ghost => (pal.surface, pal.text_2, pal.border),
        Btn::Danger => (pal.danger, Color32::WHITE, pal.danger),
        Btn::DangerGhost => (pal.danger_soft, pal.danger, pal.danger_soft),
        Btn::Subtle => (Color32::TRANSPARENT, pal.text_2, Color32::TRANSPARENT),
    }
}

/// A compact styled text button (12.5px, 8px corner radius).
pub fn text_button(ui: &mut Ui, pal: &Palette, label: &str, kind: Btn, enabled: bool) -> Response {
    let (fill, fg, border) = btn_colors(pal, kind);
    let text = RichText::new(label).size(12.5).color(if enabled { fg } else { pal.muted });
    let btn = egui::Button::new(text)
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(R_SM))
        .min_size(vec2(0.0, 28.0));
    ui.add_enabled(enabled, btn)
}

pub fn pill(ui: &mut Ui, _pal: &Palette, text: &str, fg: Color32, bg: Color32, border: Color32) -> Response {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(11.0).color(fg)).selectable(false));
        })
        .response
}

pub fn card(pal: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(R_XL))
        .inner_margin(egui::Margin::same(14))
}

pub fn card2(pal: &Palette) -> egui::Frame {
    card(pal).fill(pal.surface_2)
}

pub fn danger_soft(pal: &Palette) -> Color32 {
    pal.danger_soft
}

/// Truncate a single-line string so its rendered width fits `max_w` pixels (adds `…`),
/// measured with the same font the caller paints with — prevents text running under
/// neighbouring right-aligned controls.
pub fn truncate_width(painter: &egui::Painter, s: &str, font: FontId, max_w: f32) -> String {
    let flat: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
    if max_w <= 0.0 {
        return String::new();
    }
    let full = painter.layout_no_wrap(flat.clone(), font.clone(), Color32::WHITE);
    if full.size().x <= max_w {
        return flat;
    }
    let ell_w = painter.layout_no_wrap("…".to_string(), font.clone(), Color32::WHITE).size().x;
    let mut out = String::new();
    let mut w = 0.0_f32;
    for ch in flat.chars() {
        let cw = painter.layout_no_wrap(ch.to_string(), font.clone(), Color32::WHITE).size().x;
        if w + cw + ell_w > max_w {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Truncate a single-line string to at most `max_chars` characters (adds …).
pub fn truncate(s: &str, max_chars: usize) -> String {
    let flat: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
    if flat.chars().count() <= max_chars {
        flat
    } else if max_chars <= 1 {
        "…".to_string()
    } else {
        let mut out: String = flat.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

pub fn short_id(id: &str, n: usize) -> String {
    id.chars().take(n).collect()
}

// ------------------------------------------------------------------ top-level frame

pub fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    if app.theme_applied != Some(app.theme) {
        app.theme.palette().install(ctx);
        app.theme_applied = Some(app.theme);
    }
    while let Ok(msg) = app.rx.try_recv() {
        app.handle_msg(msg, ctx);
    }
    let running = app.poll_terminal();
    if app.terminal_open && running {
        ctx.request_repaint_after(Duration::from_millis(140));
    }
    // Debug (DAP) worker snapshot: repaint while a launch/continue is pending.
    if app.poll_debug() {
        ctx.request_repaint_after(Duration::from_millis(80));
    }
    // Toasts dismiss themselves after a few seconds.
    if !app.state.toasts.is_empty() {
        app.state.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(5));
        if !app.state.toasts.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
    }
    // Debounced title-bar search (runs 100 ms after the last keystroke).
    let search_due = app.search.pending && app.search.last_change.map(|t| t.elapsed() >= Duration::from_millis(100)).unwrap_or(true);
    if search_due {
        app.search.pending = false;
        app.run_search(ctx);
    }
    let changes_due = app.changes.pending && app.changes.last_change.map(|t| t.elapsed() >= Duration::from_millis(30)).unwrap_or(true);
    if changes_due {
        app.changes.pending = false;
        app.refresh_changes(ctx);
    }
    if app.search.pending || app.changes.pending {
        ctx.request_repaint_after(Duration::from_millis(45));
    }

    handle_shortcuts(app, ctx);

    let pal = app.theme.palette();
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(pal.canvas))
        .show(ctx, |ui| {
            let full = ui.max_rect();
            let title_rect = Rect::from_min_size(full.min, vec2(full.width(), TITLEBAR_H));
            ui.scope_builder(UiBuilder::new().max_rect(title_rect), |ui| {
                titlebar::draw(app, ui, title_rect, ctx);
            });
            let body = Rect::from_min_max(pos2(full.min.x, full.min.y + TITLEBAR_H), full.max);
            draw_body(app, ui, body, ctx);
        });

    overlays::draw(app, ctx);
    settings::draw(app, ctx);
    overlays::draw_approval_modal(app, ctx);
    window_edges(ctx);

    // Clicking outside the title-bar search box / its dropdown dismisses the dropdown.
    if !app.search.hide_dropdown {
        if let (Some(box_rect), Some(dd)) = (app.search.anchor, app.search.dropdown) {
            let click = ctx.input(|i| i.pointer.any_click().then(|| i.pointer.latest_pos()).flatten());
            if let Some(p) = click {
                if !box_rect.expand(2.0).contains(p) && !dd.contains(p) {
                    app.search.hide_dropdown = true;
                }
            }
        }
    }
}

fn handle_shortcuts(app: &mut NativeApp, ctx: &egui::Context) {
    // Global shortcuts are suspended while a blocking modal is open (except Esc).
    let modal_open = !app.state.pending_approvals.is_empty() || app.settings_open || app.profile_draft.is_some() || app.item_modal.is_some() || app.branch_dialog.is_some();
    let (quick, quick_sym, find_files, problems, save, term, side, panel, escape, settings_key, dbg_f5, dbg_stop, dbg_next, dbg_in, dbg_out) = ctx.input_mut(|i| {
        (
            i.consume_key(Modifiers::COMMAND, Key::P),
            i.consume_key(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::O),
            i.consume_key(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::F),
            i.consume_key(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::M),
            i.consume_key(Modifiers::COMMAND, Key::S),
            i.consume_key(Modifiers::COMMAND, Key::Backtick),
            i.consume_key(Modifiers::COMMAND, Key::B),
            i.consume_key(Modifiers::COMMAND, Key::J),
            i.consume_key(Modifiers::NONE, Key::Escape),
            i.consume_key(Modifiers::COMMAND, Key::Comma),
            // Debug shortcuts: F5 start/continue, Shift+F5 stop, F10 next,
            // F11 step in, Shift+F11 step out.
            i.consume_key(Modifiers::NONE, Key::F5),
            i.consume_key(Modifiers::SHIFT, Key::F5),
            i.consume_key(Modifiers::NONE, Key::F10),
            i.consume_key(Modifiers::NONE, Key::F11),
            i.consume_key(Modifiers::SHIFT, Key::F11),
        )
    });
    if escape {
        app.model_popup = false;
        app.ws_popup = false;
        app.ctx_popup = false;
        app.session_menu = None;
    }
    if modal_open {
        return;
    }
    if settings_key {
        if app.settings_open {
            app.settings_open = false;
        } else {
            app.settings_open = true;
            app.settings_page = crate::app::SettingsPage::Appearance;
            app.refresh_profiles();
            app.refresh_trust();
        }
    }
    // Ctrl+P (go to file), Ctrl+Shift+O (go to symbol) and Ctrl+Shift+F (find) all focus
    // the global search box embedded in the title bar.
    if quick || quick_sym || find_files {
        app.search.focus = true;
        app.search.hide_dropdown = false;
    }
    if problems {
        toggle_problems(app);
    }
    if save {
        app.save_active_file();
    }
    if term {
        app.terminal_toggle();
    }
    if side {
        app.sidebar_open = !app.sidebar_open;
        app.save_settings();
    }
    if panel {
        app.terminal_toggle();
    }
    if dbg_f5 || dbg_stop || dbg_next || dbg_in || dbg_out {
        debug_shortcut(app, dbg_f5, dbg_stop, dbg_next, dbg_in, dbg_out);
    }
}

/// F5 / Shift+F5 / F10 / F11 / Shift+F11 — start/continue, stop, next, step
/// in, step out. Keyed off the active debug session state.
fn debug_shortcut(app: &mut NativeApp, f5: bool, stop: bool, next: bool, step_in: bool, step_out: bool) {
    let state = app.debug_state.get("state").and_then(|v| v.as_str()).unwrap_or("idle").to_string();
    let has = app.debug_state.get("active_id").and_then(|v| v.as_str()).is_some();
    if f5 {
        if has && state == "stopped" {
            app.debug_action("continue", None);
        } else if !has || state == "exited" {
            app.debug_launch();
        }
    }
    if stop && has {
        let sid = app.debug_active_session();
        app.debug_action("terminate", sid);
    }
    if state == "stopped" {
        if next {
            app.debug_action("next", None);
        }
        if step_in {
            app.debug_action("step_in", None);
        }
        if step_out {
            app.debug_action("step_out", None);
        }
    }
}

pub fn toggle_problems(app: &mut NativeApp) {
    use crate::app::{ActivityTab, RightTab};
    let showing = app.right_open && app.right_tab == RightTab::Activity && app.activity_tab == ActivityTab::Problems;
    if showing {
        app.right_open = false;
    } else {
        app.right_open = true;
        app.right_tab = RightTab::Activity;
        app.activity_tab = ActivityTab::Problems;
    }
    app.save_settings();
}

fn draw_body(app: &mut NativeApp, ui: &mut Ui, body: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let narrow = body.width() < 860.0;
    let avail = body.width();
    // The activity rail is pinned to the far-left edge right under the brand tile (like an
    // editor's activity bar). It stays visible when the sidebar itself is collapsed, so its
    // icons (Skills · Plugins · Files · Changes) are always one click away.
    let rail_w = sidebar::RAIL_W;
    let rail_rect = Rect::from_min_max(pos2(body.min.x, body.min.y), pos2(body.min.x + rail_w, body.max.y));
    ui.scope_builder(UiBuilder::new().max_rect(rail_rect), |ui| {
        sidebar::draw_rail(app, ui, rail_rect, ctx);
    });

    let side_w = if app.sidebar_open { app.side_w.clamp(184.0, 360.0).min((avail - rail_w - 380.0).max(184.0)) } else { 0.0 };
    let right_w = if app.right_open { app.right_w.clamp(RIGHT_W_MIN, RIGHT_W_MAX).min((avail - rail_w - side_w - 380.0).max(RIGHT_W_MIN)) } else { 0.0 };
    let mut main_left = body.min.x + rail_w;
    let mut main_right = body.max.x;

    if !narrow {
        if app.sidebar_open && side_w > 0.0 {
            let side_rect = Rect::from_min_max(pos2(main_left, body.min.y), pos2(main_left + side_w, body.max.y));
            ui.scope_builder(UiBuilder::new().max_rect(side_rect), |ui| {
                sidebar::draw(app, ui, side_rect, ctx);
            });
            let rz = Rect::from_min_max(pos2(main_left + side_w - 3.0, body.min.y), pos2(main_left + side_w + 3.0, body.max.y));
            let resp = ui.interact(rz, ui.id().with("rs-side"), Sense::click_and_drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(CursorIcon::ResizeColumn);
                ui.painter().rect_filled(Rect::from_min_max(pos2(rz.center().x - 0.5, rz.top()), pos2(rz.center().x + 0.5, rz.bottom())), 0, pal.primary);
            }
            if resp.dragged() {
                app.side_w = (app.side_w + resp.drag_delta().x).clamp(184.0, 360.0);
            }
            if resp.double_clicked() {
                app.side_w = 240.0;
            }
            if resp.drag_stopped() {
                app.save_settings();
            }
            main_left += side_w;
        }
        if app.right_open && right_w > 0.0 {
            let rr = Rect::from_min_max(pos2(body.max.x - right_w, body.min.y), pos2(body.max.x, body.max.y));
            ui.scope_builder(UiBuilder::new().max_rect(rr), |ui| {
                right::draw(app, ui, rr, ctx);
            });
            let rz = Rect::from_min_max(pos2(body.max.x - right_w - 3.0, body.min.y), pos2(body.max.x - right_w + 3.0, body.max.y));
            let resp = ui.interact(rz, ui.id().with("rs-right"), Sense::click_and_drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(CursorIcon::ResizeColumn);
                ui.painter().rect_filled(Rect::from_min_max(pos2(rz.center().x - 0.5, rz.top()), pos2(rz.center().x + 0.5, rz.bottom())), 0, pal.primary);
            }
            if resp.dragged() {
                app.right_w = (app.right_w - resp.drag_delta().x).clamp(RIGHT_W_MIN, RIGHT_W_MAX);
            }
            if resp.double_clicked() {
                app.right_w = 300.0;
            }
            if resp.drag_stopped() {
                app.save_settings();
            }
            main_right -= right_w;
        }
        if main_right - main_left < 100.0 {
            main_right = main_left + 100.0;
        }
        let main_rect = Rect::from_min_max(pos2(main_left, body.min.y), pos2(main_right.min(body.max.x), body.max.y));
        ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
            draw_main(app, ui, main_rect, ctx);
        });
    } else {
        // Narrow layout: overlays for drawers, chat/editor always full width.
        let main_rect = Rect::from_min_max(pos2(main_left, body.min.y), body.max);
        ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
            draw_main(app, ui, main_rect, ctx);
        });
        if app.sidebar_open {
            let w = app.side_w.clamp(200.0, 320.0).min(body.width() - rail_w - 20.0).max(200.0);
            let sr = Rect::from_min_max(pos2(main_left, body.min.y), pos2(main_left + w, body.max.y));
            ui.painter().rect_filled(Rect::from_min_max(pos2(body.min.x + rail_w, body.min.y), pos2((sr.right() + 16.0).min(body.max.x), body.max.y)), 0, Color32::from_black_alpha(24));
            ui.scope_builder(UiBuilder::new().max_rect(sr), |ui| {
                sidebar::draw(app, ui, sr, ctx);
            });
        }
        if app.right_open {
            let w = app.right_w.clamp(RIGHT_W_MIN, 420.0).min(body.width() - rail_w - 20.0).max(220.0);
            let rr = Rect::from_min_max(pos2(body.max.x - w, body.min.y), body.max);
            ui.painter().rect_filled(rr.expand2(vec2(16.0, 0.0)), 0, Color32::from_black_alpha(24));
            ui.scope_builder(UiBuilder::new().max_rect(rr), |ui| {
                right::draw(app, ui, rr, ctx);
            });
        }
    }
}

/// Main column: top bar (title + tabs) + content (chat/editor) + terminal dock.
fn draw_main(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    // Subtle top gradient like the web UI (canvas-top → canvas over 240px).
    let top_h = 240.0_f32.min(rect.height());
    if pal.canvas_top != pal.canvas {
        let steps = 24;
        for i in 0..steps {
            let t = i as f32 / steps as f32;
            let col = mix(pal.canvas_top, pal.canvas, t);
            let y0 = rect.top() + top_h * (i as f32 / steps as f32);
            let y1 = rect.top() + top_h * ((i + 1) as f32 / steps as f32);
            ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), y0), pos2(rect.right(), y1 + 0.5)), 0, col);
        }
        ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), rect.top() + top_h), rect.max), 0, pal.canvas);
    }
    let topbar_h = 48.0;
    let top_rect = Rect::from_min_size(rect.min, vec2(rect.width(), topbar_h));
    ui.scope_builder(UiBuilder::new().max_rect(top_rect), |ui| {
        chat::draw_topbar(app, ui, top_rect, ctx);
    });
    let content = Rect::from_min_max(pos2(rect.left(), rect.top() + topbar_h), rect.max);
    ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
        match app.active_tab.as_str() {
            "agent" => chat::draw_chat(app, ui, content, ctx),
            "terminal" => right::draw_terminal_tab(app, ui, content, ctx),
            _ => {
                if app.tabs.iter().any(|t| t.id == app.active_tab && t.kind == crate::app::TabKind::File) {
                    editor::draw_editor(app, ui, content, ctx);
                } else {
                    chat::draw_chat(app, ui, content, ctx);
                }
            }
        }
    });
}

/// Undecorated-window edge resizing (Windows/Linux). macOS keeps its native traffic
/// lights and resize behaviour through the overlay-style title bar.
fn window_edges(ctx: &egui::Context) {
    if cfg!(target_os = "macos") {
        return;
    }
    let (maximized, screen, pointer, pressed) = ctx.input(|i| {
        (
            i.viewport().maximized.unwrap_or(false),
            i.content_rect(),
            i.pointer.hover_pos(),
            i.pointer.primary_pressed(),
        )
    });
    if maximized {
        return;
    }
    let Some(p) = pointer else { return };
    let m = 5.0;
    let (l, r, t, b) = (p.x - screen.left() < m, screen.right() - p.x < m, p.y - screen.top() < m, screen.bottom() - p.y < m);
    if !(l || r || t || b) {
        return;
    }
    use egui::ResizeDirection as D;
    let dir = match (l, r, t, b) {
        (true, _, true, _) => D::NorthWest,
        (_, true, true, _) => D::NorthEast,
        (true, _, _, true) => D::SouthWest,
        (_, true, _, true) => D::SouthEast,
        (true, _, _, _) => D::West,
        (_, true, _, _) => D::East,
        (_, _, true, _) => D::North,
        _ => D::South,
    };
    ctx.set_cursor_icon(match dir {
        D::NorthWest | D::SouthEast => CursorIcon::ResizeNwSe,
        D::NorthEast | D::SouthWest => CursorIcon::ResizeNeSw,
        D::North | D::South => CursorIcon::ResizeVertical,
        _ => CursorIcon::ResizeHorizontal,
    });
    if pressed {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}
