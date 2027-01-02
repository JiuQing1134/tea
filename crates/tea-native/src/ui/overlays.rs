//! Floating overlays: toasts, the approval modal, session context menu, Fork/Rewind
//! dialog, Item editor, catalog detail window, the prompt editor and the small dialogs
//! (new session settings / workspace trust / host status / problems / events & output).
//!
//! Every non-blocking floating window is **non-modal and draggable**: it has no
//! full-screen backdrop, clicks outside its card reach the main UI underneath, and its
//! title row moves the window (positions are remembered per window id in
//! `NativeApp::floating_positions`).
//!
//! Explicit overlay stack, lowest → highest:
//! 1. main desktop surface (`Order::Middle`, reorderable normal window);
//! 2. non-blocking floating windows / editors / settings sheet (`Order::Middle`,
//!    reorderable with the main surface) and menus/popovers (`Order::Foreground`);
//! 3. the command palette (`Order::Foreground`, see `ui::palette`);
//! 4. blocking modals — the fail-closed approval/question/consent prompts, the delete-chat
//!    confirmation and the unsaved-changes confirmation — drawn last by
//!    [`draw_blocking_modals`] in `Order::Foreground` and moved to the top every frame;
//! 5. toasts (`Order::Tooltip`).
//!
//! The main desktop surface and every non-blocking floating window are `Order::Middle`
//! areas — egui's reorderable *normal window* layer. Clicking a window's visible area
//! raises it above the others, and `raise_window` brings a window to the front when an
//! entry point opens/focuses it. On desktop Settings is a separate top-level OS window
//! (an eframe immediate viewport, see `ui::settings`); `raise_window("settings")` focuses
//! that native window, and dialogs opened from it are raised in the main window after
//! bringing main to the front.

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, UiBuilder};
use serde_json::Value;

use crate::app::{ActivityTab, BranchDraft, CatalogKind, Dialog, NativeApp, PromptDraft, RailMenuAction};
use crate::i18n::{t, tv};
use crate::icons::{self, Icon};
use crate::theme::Palette;
use crate::ui::Btn;

pub fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    // Open paths without an `egui::Context` (e.g. `close_tab` on a dirty tab) queue their
    // window raise here; apply it before the floating windows are drawn this pass.
    if let Some(window_id) = app.pending_window_raise.take() {
        raise_window(ctx, window_id);
    }
    draw_toasts(app, ctx);
    draw_session_menu(app, ctx);
    draw_rail_menu(app, ctx);
    draw_branch(app, ctx);
    draw_task_diff(app, ctx);
    draw_task_steer(app, ctx);
    draw_item_modal(app, ctx);
    draw_catalog_detail(app, ctx);
    draw_prompt_modal(app, ctx);
    draw_dialog(app, ctx);
}

/// Blocking modals, drawn together above every other overlay (after the command palette)
/// in priority order, lowest → highest: delete-chat confirmation, undo confirmation,
/// unsaved-changes confirmation, then the fail-closed pending prompts (approval / question
/// / consent).
/// All of them live on the top-most `Order::Foreground` layers and are moved to the top
/// every frame, so nothing (including the palette, menus and the search dropdown) can
/// cover them.
pub fn draw_blocking_modals(app: &mut NativeApp, ctx: &egui::Context) {
    draw_session_rename(app, ctx);
    draw_delete_session_confirm(app, ctx);
    super::revert_confirm::draw(app, ctx);
    draw_close_confirm(app, ctx);
    draw_approval_modal(app, ctx);
}

/// The approval modal is always the top-most foreground layer (fail-closed).
pub fn draw_approval_modal(app: &mut NativeApp, ctx: &egui::Context) {
    draw_approval(app, ctx);
    draw_question(app, ctx);
    draw_consent(app, ctx);
}

/// Consent card for Computer Use per-app access (`consent_request`): shows the
/// application, its executable path and why access is needed, with four
/// decisions — Allow once / Allow this session / Always allow / Deny.
fn draw_consent(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(req) = app.state.pending_consents.first().cloned() else { return };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let count = app.state.pending_consents.len();
    let w = (screen.width() - 40.0).clamp(320.0, 560.0);
    let (pos, dragging) = float_pos(app, ctx, "consent", w, 340.0);
    ctx.move_to_top(window_layer_id("consent"));

    let mut decision: Option<&'static str> = None;
    let area = egui::Area::new(egui::Id::new("consent-modal")).order(window_order("consent")).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(w - 36.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                let cursor_min = ui.cursor().min;
                let header_rect = Rect::from_min_size(pos2(cursor_min.x - 20.0, cursor_min.y - 20.0), vec2(ui.available_width().max(40.0) + 40.0, 60.0));
                let _ = drag_region(ui, "consent", header_rect);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("Computer Use access request")).size(15.5).color(pal.text).strong());
                    if count > 1 {
                        ui.label(RichText::new(tv("1 of {count} pending", &[("count", &count.to_string())])).size(11.5).color(pal.muted));
                    }
                });
                ui.add_space(8.0);
                let app_name = if req.app_name.trim().is_empty() { req.app_id.clone() } else { req.app_name.clone() };
                let rows: [(&str, String); 3] = [
                    ("Application", app_name),
                    ("Executable", req.exe_path.clone()),
                    ("Action", if req.reason.trim().is_empty() { t("Computer Use action") } else { req.reason.clone() }),
                ];
                let key_w = rows
                    .iter()
                    .map(|(k, _)| ui.painter().layout_no_wrap(t(*k), FontId::proportional(11.5), pal.muted).size().x)
                    .fold(58.0_f32, f32::max)
                    .min(120.0);
                egui::Frame::new()
                    .fill(pal.surface_2)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            let spacing = ui.spacing().item_spacing.x;
                            let key_font = FontId::proportional(11.5);
                            let value_font = FontId::proportional(12.0);
                            for (k, v) in rows {
                                let row_w = ui.available_width();
                                let key_text = crate::ui::truncate_width(ui.painter(), &t(k), key_font.clone(), key_w);
                                let key_gal = ui.painter().layout_no_wrap(key_text, key_font.clone(), pal.muted);
                                let value_w = (row_w - key_w - spacing).max(60.0);
                                let value_gal = ui.painter().layout(v.clone(), value_font.clone(), pal.text, value_w);
                                let row_h = value_gal.size().y.max(key_gal.size().y).max(ui.spacing().interact_size.y);
                                let (rect, _) = ui.allocate_exact_size(vec2(row_w, row_h), Sense::hover());
                                let cy = rect.center().y;
                                ui.painter().galley(pos2(rect.left(), cy - key_gal.size().y / 2.0), key_gal, pal.muted);
                                ui.painter().galley(pos2(rect.left() + key_w + spacing, cy - value_gal.size().y / 2.0), value_gal, pal.text);
                            }
                        });
                    });
                ui.add_space(8.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(t("Choose how long Tea may access this application. Nothing is controlled until you decide."))
                            .size(11.0)
                            .color(pal.muted),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                let deny_label = t("Deny");
                let allow_once_label = t("Allow once");
                let allow_session_label = t("Allow this session");
                let allow_always_label = t("Always allow");
                let leading = [crate::ui::RowButton::new(&deny_label, Btn::DangerGhost, true)];
                let trailing = [
                    crate::ui::RowButton::new(&allow_once_label, Btn::Ghost, true),
                    crate::ui::RowButton::new(&allow_session_label, Btn::Soft, true),
                    crate::ui::RowButton::new(&allow_always_label, Btn::Primary, true),
                ];
                decision = crate::ui::split_button_row(ui, pal, &leading, &trailing).map(|i| match i {
                    0 => "deny",
                    1 => "allow_once",
                    2 => "allow_session",
                    _ => "allow_always",
                });
            });
        });
    });
    commit_window(app, "consent", pos, dragging, area.response.rect);

    if let Some(d) = decision {
        app.respond_consent(&req.request_id, d);
    }
}

/// Question card for `ask_user_question`: option buttons (multi-select
/// accumulates + Submit), a free-text answer, and Cancel.
fn draw_question(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(req) = app.state.pending_questions.first().cloned() else { return };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let count = app.state.pending_questions.len();
    let w = (screen.width() - 40.0).clamp(320.0, 560.0);
    let (pos, dragging) = float_pos(app, ctx, "question", w, 340.0);
    ctx.move_to_top(window_layer_id("question"));

    let mut answer_selected: Option<Vec<String>> = None;
    let mut submit_text: Option<String> = None;
    let mut cancel = false;
    let mut toggled: Option<String> = None;

    let area = egui::Area::new(egui::Id::new("question-modal")).order(window_order("question")).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(w - 36.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                let cursor_min = ui.cursor().min;
                let header_rect = Rect::from_min_size(pos2(cursor_min.x - 20.0, cursor_min.y - 20.0), vec2(ui.available_width().max(40.0) + 40.0, 60.0));
                let _ = drag_region(ui, "question", header_rect);
                ui.label(RichText::new(t("Question from Tea")).size(15.5).color(pal.text).strong());
                if count > 1 {
                    ui.label(RichText::new(tv("1 of {count} pending", &[("count", &count.to_string())])).size(11.5).color(pal.muted));
                }
                ui.add_space(8.0);
                ui.add(egui::Label::new(RichText::new(req.question.clone()).size(13.5).color(pal.text)).wrap());
                ui.add_space(8.0);
                if !req.options.is_empty() {
                    for opt in &req.options {
                        let selected = app.state.question_selected.iter().any(|s| s == &opt.label);
                        let label = if selected { format!("✓ {}", opt.label) } else { opt.label.clone() };
                        let btn = if selected { Btn::Primary } else { Btn::Ghost };
                        if crate::ui::text_button(ui, pal, &label, btn, true).clicked() {
                            if req.multi_select {
                                toggled = Some(opt.label.clone());
                            } else {
                                answer_selected = Some(vec![opt.label.clone()]);
                            }
                        }
                        if let Some(desc) = &opt.description {
                            ui.label(RichText::new(desc).size(11.0).color(pal.muted));
                        }
                    }
                    if req.multi_select && !app.state.question_selected.is_empty() {
                        ui.add_space(4.0);
                        if crate::ui::text_button(ui, pal, &t("Submit answer"), Btn::Primary, true).clicked() {
                            answer_selected = Some(app.state.question_selected.clone());
                        }
                    }
                }
                ui.add_space(8.0);
                ui.label(RichText::new(t("Or type an answer")).size(11.5).color(pal.text_2).strong());
                ui.add(
                    egui::TextEdit::singleline(&mut app.state.question_text).desired_width(f32::INFINITY).hint_text(t("Type your answer…")).char_limit(2000),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::DangerGhost, true).clicked() {
                        cancel = true;
                    }
                    if crate::ui::text_button(ui, pal, &t("Submit"), Btn::Primary, true).clicked() {
                        let txt = app.state.question_text.trim().to_string();
                        if !txt.is_empty() {
                            submit_text = Some(txt);
                        }
                    }
                });
                if req.mode == "timed" {
                    let note = match req.timeout_secs {
                        Some(s) => tv("Timed question ({s}s) — it can still be answered after the timeout.", &[("s", &s.to_string())]),
                        None => t("Timed question — it can still be answered later."),
                    };
                    ui.label(RichText::new(note).size(11.0).color(pal.muted));
                }
            });
        });
    });
    commit_window(app, "question", pos, dragging, area.response.rect);

    if let Some(label) = toggled {
        if let Some(p) = app.state.question_selected.iter().position(|s| s == &label) {
            app.state.question_selected.remove(p);
        } else {
            app.state.question_selected.push(label);
        }
    }
    if let Some(sel) = answer_selected {
        app.respond_question_selected(&req.id, sel);
    } else if let Some(txt) = submit_text {
        app.respond_question_text(&req.id, &txt);
    } else if cancel {
        app.cancel_question(&req.id);
    }
}

pub(super) fn overlay_frame(pal: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_XXL))
        .inner_margin(Margin::same(20))
        .shadow(egui::Shadow { offset: [0, 14], blur: 46, spread: 0, color: pal.shadow_color() })
}

fn centered(screen: egui::Rect, w: f32, h: f32) -> Pos2 {
    pos2((screen.center().x - w / 2.0).max(12.0), (screen.center().y - h / 2.0).max(44.0))
}

/// Stable drag-handle id for floating window `id` (shared by `float_pos` and `window_header`).
fn drag_id(id: &str) -> egui::Id {
    egui::Id::new(("tea-window-drag", id))
}

/// Top-left position of floating window `id`: its remembered position (or centered on first
/// open) plus this frame's pointer delta while its title row is being dragged, clamped into
/// the screen. Returns `(pos, dragging)`.
pub(crate) fn float_pos(app: &NativeApp, ctx: &egui::Context, id: &str, w: f32, h: f32) -> (Pos2, bool) {
    let screen = ctx.content_rect();
    let base = app.floating_positions.get(id).copied().unwrap_or_else(|| centered(screen, w, h));
    // `dragged_id` is set while the title-row handle is held; `drag_stopped_id` covers the
    // release frame so the final pointer movement is not lost.
    let dragging = ctx.is_being_dragged(drag_id(id)) || ctx.drag_stopped_id() == Some(drag_id(id));
    let delta = if dragging { ctx.input(|i| i.pointer.delta()) } else { egui::Vec2::ZERO };
    let p = base + delta;
    let max_x = (screen.right() - w - 6.0).max(6.0);
    let max_y = (screen.bottom() - 64.0).max(36.0);
    (pos2(p.x.clamp(6.0, max_x), p.y.clamp(36.0, max_y)), dragging)
}

/// Store the window position while it is being dragged and record its screen rect (for
/// headless tests to hit-test the title row / card).
pub(crate) fn commit_window(app: &mut NativeApp, id: &str, pos: Pos2, dragging: bool, rect: egui::Rect) {
    if dragging {
        app.floating_positions.insert(id.to_string(), pos);
    }
    app.window_rects.insert(id.to_string(), rect);
}

/// Make `rect` a drag handle for floating window `id` (sets grab cursors).
pub(crate) fn drag_region(ui: &mut egui::Ui, id: &str, rect: Rect) -> bool {
    let resp = ui.interact(rect, drag_id(id), Sense::click_and_drag());
    if resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        true
    } else if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        true
    } else {
        false
    }
}

/// Area id of floating window `window_id` (the same key used by `floating_positions` /
/// `window_rects`; the approval card uses its `approval-modal` area id).
fn window_area_id(window_id: &str) -> &str {
    match window_id {
        "settings" => "settings-sheet",
        "branch" => "branch-dialog",
        "task-diff" => "task-diff-modal",
        "task-steer" => "task-steer-modal",
        "close-confirm" => "unsaved-close-modal",
        "delete-session-confirm" => "delete-session-confirm-modal",
        "session-rename" => "session-rename-modal",
        "item" => "item-modal",
        "catalog-detail" => "catalog-detail",
        "prompt" => "prompt-modal",
        "approval" => "approval-modal",
        "question" => "question-modal",
        "consent" => "consent-modal",
        id if id.starts_with("dialog-") => "tea-dialog",
        other => other,
    }
}

/// Layer order of window `window_id`: blocking modals (pending prompts, delete-chat and
/// unsaved-changes confirmations) sit on the top-most `Order::Foreground` layers above the
/// command palette and the other popups; every non-blocking floating window lives in
/// `Order::Middle` next to the main desktop surface, where egui raises whichever window is
/// clicked.
pub(crate) fn window_order(window_id: &str) -> egui::Order {
    match window_id {
        "approval" | "question" | "consent" | "delete-session-confirm" | "session-rename" | "revert-confirm" | "close-confirm" => egui::Order::Foreground,
        _ => egui::Order::Middle,
    }
}

/// Layer id of floating window `window_id` (see [`window_order`] for its stack order).
pub(crate) fn window_layer_id(window_id: &str) -> egui::LayerId {
    egui::LayerId::new(window_order(window_id), egui::Id::new(window_area_id(window_id)))
}

/// Layer id of the main desktop surface (a full-screen `Order::Middle` window too).
#[cfg(test)]
pub(crate) fn main_window_layer_id() -> egui::LayerId {
    egui::LayerId::new(egui::Order::Middle, egui::Id::new("main-window"))
}

/// Raise floating window `window_id` above the main desktop surface and every other floating
/// window. Called whenever an entry point opens or focuses a window — including when the
/// window is already open but currently covered by the main window or another dialog.
///
/// Settings is special: on desktop it is its own top-level OS window (an eframe immediate
/// viewport), so raising it means focusing that native window (clicking the main window
/// raises the main window automatically through the OS window manager). Dialogs opened from
/// the settings window (`prompt`, `dialog-sources`, `catalog-detail`, …) still live in the
/// main window's egui layer stack, so raising one from a child viewport brings the main
/// window to the front and queues the layer raise for the main viewport's next pass.
pub(crate) fn raise_window(ctx: &egui::Context, window_id: &str) {
    if window_id == "settings" && !ctx.embed_viewports() {
        // Only focus the settings viewport when it exists; the first-open pass focuses the
        // brand-new window from inside its own viewport callback (sending a command to a
        // non-existent viewport would make eframe create a phantom window).
        if crate::ui::settings::window_live(ctx) || ctx.viewport_id() == crate::ui::settings::viewport_id() {
            ctx.send_viewport_cmd_to(crate::ui::settings::viewport_id(), egui::ViewportCommand::Focus);
        }
        return;
    }
    if ctx.viewport_id() != egui::ViewportId::ROOT {
        let mut pending = ctx.data_mut(|d| d.get_temp::<Vec<String>>(pending_raises_id()).unwrap_or_default());
        if !pending.iter().any(|id| id.as_str() == window_id) {
            pending.push(window_id.to_string());
        }
        ctx.data_mut(|d| d.insert_temp(pending_raises_id(), pending));
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        return;
    }
    ctx.move_to_top(window_layer_id(window_id));
}

fn pending_raises_id() -> egui::Id {
    egui::Id::new("tea-pending-main-window-raises")
}

/// Window ids that the settings OS window asked the main viewport to raise on its next pass.
pub(crate) fn take_pending_raises(ctx: &egui::Context) -> Vec<String> {
    ctx.data_mut(|d| d.remove_temp::<Vec<String>>(pending_raises_id()).unwrap_or_default())
}

/// Is floating window `window_id` currently the top-most window at its own centre (not
/// covered by the main desktop surface or another floating window)? Reads the layer order
/// from the previous frame, i.e. the state before this frame's pointer press can reorder it.
pub(crate) fn window_is_front(app: &NativeApp, ctx: &egui::Context, window_id: &str) -> bool {
    let Some(rect) = app.window_rects.get(window_id) else { return false };
    ctx.layer_id_at(rect.center()) == Some(window_layer_id(window_id))
}

/// Draggable title row of floating window `id`: title on the left, optional × on the right.
/// Returns true when the close button was clicked.
pub(super) fn window_header(ui: &mut egui::Ui, pal: &Palette, id: &str, title: &str, close_button: bool) -> bool {
    let width = ui.available_width().max(40.0);
    let top_left = ui.cursor().min;
    // Register the drag handle BEFORE the row content so the close button (drawn later) wins
    // pointer clicks on its own rect while the rest of the strip drags the window. The strip
    // covers the whole card top — including the frame's 20 px inner top/side margin above
    // the title row — so grabbing the very top edge of the window moves it too.
    let _ = drag_region(ui, id, Rect::from_min_size(pos2(top_left.x - 20.0, top_left.y - 20.0), vec2(width + 40.0, 20.0 + 28.0)));
    // Truncate the title to the room left beside the × button: in a plain horizontal row a
    // long title (task id, catalog name) would otherwise push the close button out of the
    // card or overlap it.
    let title_show = if close_button {
        let reserved = 24.0 + ui.spacing().item_spacing.x + 4.0;
        crate::ui::truncate_width(ui.painter(), title, FontId::proportional(15.0), (width - reserved).max(40.0))
    } else {
        title.to_string()
    };
    let title_truncated = title_show != title;
    let mut close = false;
    ui.horizontal(|ui| {
        let lr = ui.add(egui::Label::new(RichText::new(title_show).size(15.0).color(pal.text).strong()).selectable(false));
        if title_truncated {
            lr.on_hover_text(title);
        }
        if close_button {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if crate::ui::icon_button(ui, pal, Icon::Close, 24.0, false, t("Close")).clicked() {
                    close = true;
                }
            });
        }
    });
    close
}

fn draw_toasts(app: &mut NativeApp, ctx: &egui::Context) {
    if app.state.toasts.is_empty() {
        return;
    }
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let mut dismiss: Vec<u64> = Vec::new();
    // Clamp the strip into the screen so narrow windows do not push toasts off the left edge.
    let area_w = 360.0_f32.min((screen.width() - 16.0).max(200.0));
    let area_x = (screen.right() - area_w - 20.0).max(screen.left() + 8.0);
    egui::Area::new(egui::Id::new("toasts")).order(egui::Order::Tooltip).fixed_pos(pos2(area_x, screen.top() + 44.0)).show(ctx, |ui| {
        ui.set_width(area_w);
        ui.with_layout(Layout::top_down(Align::Max), |ui| {
            for toast in app.state.toasts.clone() {
                let (col, icon) = match toast.level.as_str() {
                    "error" => (pal.danger, Icon::Warn),
                    "warn" => (pal.warning, Icon::Warn),
                    "success" => (pal.success, Icon::Check),
                    _ => (pal.primary_ink, Icon::Info),
                };
                let frame = egui::Frame::new()
                    .fill(pal.surface)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(12, 9))
                    .shadow(egui::Shadow { offset: [0, 4], blur: 14, spread: 0, color: pal.shadow_color() })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
                            let text = ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&toast.text, 110)).size(12.0).color(pal.text)).wrap());
                            // Centre the icon on the label's actual rect: a single-line toast keeps
                            // it on the row centre, a wrapped toast centres it on the text block.
                            icons::draw(ui.painter(), Rect::from_center_size(pos2(r.center().x, text.rect.center().y), vec2(13.0, 13.0)), icon, col);
                        });
                    })
                    .response;
                let click = frame.interact(Sense::click());
                let pressed = click.is_pointer_button_down_on();
                if pressed || click.hovered() {
                    // Toasts are dismiss-on-click cards: show hover / pressed as an outline
                    // over the card (hover: stronger border; pressed: primary ring).
                    let (col, width) = if pressed { (pal.primary, 1.5_f32) } else { (pal.border_strong, 1.0_f32) };
                    ui.painter().rect_stroke(frame.rect, CornerRadius::same(12), Stroke::new(width, col), egui::StrokeKind::Inside);
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if click.on_hover_text(toast.text.clone()).clicked() {
                    dismiss.push(toast.id);
                }
                ui.add_space(5.0);
            }
        });
    });
    for id in dismiss {
        app.state.dismiss_toast(id);
    }
}

/// Small rounded risk pill painted inline next to the approval title.
fn paint_risk_pill(painter: &egui::Painter, rect: Rect, label: &str, fg: Color32, bg: Color32) {
    painter.rect_filled(rect, CornerRadius::same(255), bg);
    painter.rect_stroke(rect, CornerRadius::same(255), Stroke::new(1.0_f32, crate::ui::alpha(fg, 80)), egui::StrokeKind::Inside);
    painter.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(10.5), fg);
}

fn draw_approval(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(req) = app.state.pending_approvals.first().cloned() else { return };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let count = app.state.pending_approvals.len();
    // Fail-closed approval gate: the full-screen backdrop and the approval card are kept at
    // the top of the foreground stack (above the command palette, menus, the search
    // dropdown and every floating window) for as long as a request is pending — even a
    // raised main window or dialog stays below the backdrop and cannot be clicked.
    // The backdrop is moved to the top first so the card always stays above it.
    let order = window_order("approval");
    let backdrop_layer = egui::LayerId::new(order, egui::Id::new("approval-backdrop"));
    ctx.move_to_top(backdrop_layer);
    egui::Area::new(egui::Id::new("approval-backdrop")).order(order).fixed_pos(screen.min).show(ctx, |ui| {
        let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
        ui.painter().rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(30, 41, 59, 70));
    });
    let w = (screen.width() - 40.0).clamp(320.0, 600.0);
    let (pos, dragging) = float_pos(app, ctx, "approval", w, 420.0);
    ctx.move_to_top(window_layer_id("approval"));
    let area = egui::Area::new(egui::Id::new("approval-modal")).order(order).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(w - 36.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                // Cover the whole card top strip (frame inner top/side margin included) so
                // dragging anywhere at the very top of the approval card moves it.
                let cursor_min = ui.cursor().min;
                let header_rect = Rect::from_min_size(pos2(cursor_min.x - 20.0, cursor_min.y - 20.0), vec2(ui.available_width().max(40.0) + 40.0, 20.0 + 40.0));
                let _ = drag_region(ui, "approval", header_rect);
                // Header: a 34 px warning tile centred on the title + subtitle block (the
                // subtitle may wrap in narrow cards, so measure the block instead of assuming a
                // fixed two-line height; a nested `ui.vertical` would otherwise top-anchor).
                {
                    let spacing = ui.spacing().item_spacing.x;
                    let title_text = t("Approval required");
                    let mut sub = t("Tea wants to use a tool that needs your permission");
                    if count > 1 {
                        sub.push_str(&tv(" · 1 of {count} pending", &[("count", &count.to_string())]));
                    }
                    let avail = ui.available_width();
                    let text_w = (avail - 34.0 - spacing).max(80.0);
                    // Risk badge next to the title: low / medium / high / critical.
                    let risk_pill: Option<(String, Color32, Color32)> = match req.risk.as_deref().map(|r| r.trim().to_ascii_lowercase()).as_deref() {
                        Some("low") => Some((t("Low risk"), pal.success, pal.success_soft)),
                        Some("medium") => Some((t("Medium risk"), pal.warning, pal.warning_soft)),
                        Some("high") => Some((t("High risk"), pal.danger, pal.danger_soft)),
                        Some("critical") => Some((t("Critical risk"), pal.danger, pal.danger_soft)),
                        _ => None,
                    };
                    let title_font = FontId::proportional(15.5);
                    let pill_font = FontId::proportional(10.5);
                    let title_single_w = ui.painter().layout_no_wrap(title_text.clone(), title_font.clone(), pal.text).size().x;
                    let pill_w = risk_pill
                        .as_ref()
                        .map(|(label, fg, _)| ui.painter().layout_no_wrap(label.clone(), pill_font.clone(), *fg).size().x + 16.0)
                        .unwrap_or(0.0);
                    let pill_fits = risk_pill.is_some() && title_single_w + 8.0 + pill_w <= text_w;
                    let pill_below = risk_pill.is_some() && !pill_fits;
                    let title_h = ui.painter().layout(title_text.clone(), title_font, pal.text, text_w).size().y;
                    let sub_h = ui.painter().layout(sub.clone(), FontId::proportional(11.5), pal.muted, text_w).size().y;
                    let line_gap = 2.0_f32;
                    // A pill on its own line occupies ~18 px + two 2 px gaps.
                    let pill_extra = if pill_below { 22.0 } else { 0.0 };
                    let text_h = title_h + line_gap + pill_extra + sub_h;
                    let row_h = text_h.max(34.0);
                    let (row, _) = ui.allocate_exact_size(vec2(avail, row_h), Sense::hover());
                    let tile = Rect::from_min_size(pos2(row.left(), row.center().y - 17.0), vec2(34.0, 34.0));
                    ui.painter().rect_filled(tile, CornerRadius::same(10), pal.warning_soft);
                    icons::draw(ui.painter(), Rect::from_center_size(tile.center(), vec2(18.0, 18.0)), Icon::Warn, pal.warning);
                    let text_rect = Rect::from_min_size(pos2(row.left() + 34.0 + spacing, row.center().y - text_h / 2.0), vec2(text_w, text_h));
                    if let (true, Some((label, fg, bg))) = (pill_fits, &risk_pill) {
                        let pill_rect = Rect::from_min_size(
                            pos2(text_rect.left() + title_single_w + 8.0, text_rect.top() + ((title_h - 18.0) / 2.0).max(0.0)),
                            vec2(pill_w, 18.0),
                        );
                        paint_risk_pill(ui.painter(), pill_rect, label, *fg, *bg);
                    }
                    let mut text_ui = ui.new_child(UiBuilder::new().max_rect(text_rect).layout(Layout::top_down(Align::Min)));
                    text_ui.spacing_mut().item_spacing.y = line_gap;
                    text_ui.add(egui::Label::new(RichText::new(title_text).size(15.5).color(pal.text).strong()).selectable(false).wrap());
                    if let (true, Some((label, fg, bg))) = (pill_below, &risk_pill) {
                        text_ui.add_space(2.0);
                        crate::ui::pill(&mut text_ui, pal, label, *fg, *bg, crate::ui::alpha(*fg, 80));
                        text_ui.add_space(2.0);
                    }
                    text_ui.add(egui::Label::new(RichText::new(sub).size(11.5).color(pal.muted)).selectable(false).wrap());
                }
                // Keep the whole card inside the viewport (even at the 1000×640 minimum):
                // the middle of the card scrolls when a diff preview makes it tall, while
                // the header and the action buttons stay put.
                // Reserve enough room for the footer (buttons + notice) across platform font
                // metrics; any excess body content scrolls in the middle pane.
                let body_max_h = (screen.bottom() - pos.y - 188.0).max(120.0);
                let diff_text: Option<String> = req.diff.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(str::to_string);
                let preview_max_h = if diff_text.is_some() { 84.0 } else { 140.0 };
                crate::ui::solid_scroll_style(ui);
                egui::ScrollArea::vertical()
                    .scroll_source(crate::ui::wheel_scroll())
                    .id_salt("approval-body")
                    .max_height(body_max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add_space(8.0);
                        if let Some(tid) = &req.task_id {
                            let title = app
                                .state
                                .orch
                                .tasks
                                .iter()
                                .find(|x| x.get("id").and_then(|v| v.as_str()) == Some(tid.as_str()))
                                .and_then(|x| x.get("title").and_then(|v| v.as_str()).map(str::to_string))
                                .unwrap_or_else(|| tid.clone());
                            ui.label(RichText::new(format!("{}: {}", t("Task"), title)).size(11.5).color(pal.primary_ink));
                        }
                        let rows: [(&str, String); 4] = [
                            ("Tool", format!("{} ({})", req.tool, req.tool)),
                            ("Action", req.action.clone()),
                            ("Resource", req.resource.clone()),
                            ("Why", if req.reason.is_empty() { t("policy requires confirmation") } else { req.reason.clone() }),
                        ];
                        // Size the key column to the widest localized label so labels never clip and
                        // the values stay aligned across rows (with a sane cap; a key wider than the
                        // cap is truncated in its row).
                        let key_w = rows
                            .iter()
                            .map(|(k, _)| ui.painter().layout_no_wrap(t(*k), FontId::proportional(11.5), pal.muted).size().x)
                            .fold(58.0_f32, f32::max)
                            .min(120.0);
                        egui::Frame::new()
                            .fill(pal.surface_2)
                            .stroke(Stroke::new(1.0_f32, pal.border))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                    // Key/value rows: the key column is fixed-width and left-aligned;
                                    // both the key and the (possibly wrapped) value are centred vertically
                                    // on the row, so labels never float mid-cell or drift between lines.
                                    let spacing = ui.spacing().item_spacing.x;
                                    let key_font = FontId::proportional(11.5);
                                    let value_font = FontId::proportional(12.0);
                                    for (k, v) in rows {
                                        let row_w = ui.available_width();
                                        let key_text = crate::ui::truncate_width(ui.painter(), &t(k), key_font.clone(), key_w);
                                        let key_gal = ui.painter().layout_no_wrap(key_text, key_font.clone(), pal.muted);
                                        let value_w = (row_w - key_w - spacing).max(60.0);
                                        let value_gal = ui.painter().layout(v.clone(), value_font.clone(), pal.text, value_w);
                                        let row_h = value_gal.size().y.max(key_gal.size().y).max(ui.spacing().interact_size.y);
                                        let (rect, _) = ui.allocate_exact_size(vec2(row_w, row_h), Sense::hover());
                                        let cy = rect.center().y;
                                        ui.painter().galley(pos2(rect.left(), cy - key_gal.size().y / 2.0), key_gal, pal.muted);
                                        ui.painter().galley(pos2(rect.left() + key_w + spacing, cy - value_gal.size().y / 2.0), value_gal, pal.text);
                                    }
                                });
                            });
                        ui.add_space(6.0);
                        egui::Frame::new()
                            .fill(pal.surface_2)
                            .stroke(Stroke::new(1.0_f32, pal.border))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(9))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let preview = if req.preview.is_empty() { t("(no preview)") } else { req.preview.clone() };
                                egui::ScrollArea::vertical()
                                    .scroll_source(crate::ui::wheel_scroll())
                                    .id_salt("approval-preview")
                                    .max_height(preview_max_h)
                                    .show(ui, |ui| {
                                        ui.add(egui::Label::new(RichText::new(preview).font(FontId::monospace(11.0)).color(pal.text_2)).wrap());
                                    });
                            });
                        // Unified diff of the pending change (colored, scrollable, capped).
                        if let Some(diff) = diff_text.as_deref() {
                            ui.add_space(6.0);
                            ui.label(RichText::new(t("Changes")).size(11.5).color(pal.text_2).strong());
                            ui.add_space(4.0);
                            egui::Frame::new()
                                .fill(pal.surface_2)
                                .stroke(Stroke::new(1.0_f32, pal.border))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    egui::ScrollArea::vertical()
                                        .scroll_source(crate::ui::wheel_scroll())
                                        .id_salt("approval-diff")
                                        .max_height(200.0)
                                        .min_scrolled_height(60.0)
                                        .show(ui, |ui| {
                                            let row_h = 15.0;
                                            let diff_font = FontId::monospace(11.0);
                                            for line in diff.lines().take(2000) {
                                                let (fg, bg) = if line.starts_with("@@") {
                                                    (pal.primary_ink, Color32::TRANSPARENT)
                                                } else if line.starts_with('+') {
                                                    (pal.success, crate::ui::alpha(pal.success, 22))
                                                } else if line.starts_with('-') {
                                                    (pal.danger, crate::ui::alpha(pal.danger, 22))
                                                } else {
                                                    (pal.text_2, Color32::TRANSPARENT)
                                                };
                                                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
                                                if bg != Color32::TRANSPARENT {
                                                    ui.painter().rect_filled(r, 0.0, bg);
                                                }
                                                let shown = crate::ui::truncate_width(ui.painter(), line, diff_font.clone(), (r.width() - 6.0).max(20.0));
                                                ui.painter().text(pos2(r.left() + 2.0, r.center().y), Align2::LEFT_CENTER, shown, diff_font.clone(), fg);
                                            }
                                        });
                                });
                        }
                        let limit = if !req.rememberable {
                            Some(format!(
                                "{} {} {}",
                                t("This request is dynamic, unparseable or sensitive — it can only be"),
                                t("allowed once"),
                                t("; a session/always grant will not be remembered.")
                            ))
                        } else if !req.persistable {
                            Some(t("This command runs code from the repository — it can be allowed for this session, but not for good."))
                        } else {
                            None
                        };
                        if let Some(limit) = limit {
                            ui.add_space(4.0);
                            ui.label(RichText::new(limit).size(11.0).color(pal.warning));
                        }
                        ui.add_space(6.0);
                        ui.label(RichText::new(t("Feedback (optional)")).size(11.5).color(pal.text_2).strong());
                        ui.add(
                            egui::TextEdit::multiline(&mut app.approval_feedback)
                                .desired_rows(2)
                                .desired_width(f32::INFINITY)
                                .hint_text(t("Tell Tea what to do instead…"))
                                .char_limit(2000),
                        );
                    });
                ui.add_space(8.0);
                let busy = app.approval_busy;
                let fb = app.approval_feedback.clone();
                let has_fb = !fb.trim().is_empty();
                // Measured button row: Deny actions left, Allow actions right when every
                // localized label fits, wrapping onto a second line instead of overlapping
                // when the card is narrow (long de / fr / ru labels).
                let deny_label = t("Deny");
                let deny_fb_label = t("Deny with feedback");
                let allow_once_label = t("Allow once");
                let allow_session_label = t("Allow for session");
                let allow_always_label = t("Always allow");
                let deny_tip = if has_fb { t("Deny and send the feedback to Tea") } else { t("Deny and send the (optional) feedback") };
                let leading = [
                    crate::ui::RowButton::new(&deny_label, Btn::DangerGhost, !busy),
                    crate::ui::RowButton::new(&deny_fb_label, Btn::DangerGhost, !busy).tip(&deny_tip),
                ];
                let trailing = [
                    crate::ui::RowButton::new(&allow_once_label, Btn::Ghost, !busy),
                    crate::ui::RowButton::new(&allow_session_label, Btn::Soft, !busy && req.rememberable),
                    crate::ui::RowButton::new(&allow_always_label, Btn::Primary, !busy && req.rememberable && req.persistable),
                ];
                let decision = crate::ui::split_button_row(ui, pal, &leading, &trailing).map(|i| match i {
                    0 => "deny",
                    1 => "deny_with_feedback",
                    2 => "allow_once",
                    3 => "allow_session",
                    _ => "allow_always",
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(t("Nothing runs until you decide. Unanswered requests are denied after 300 s (fail-closed).")).size(11.0).color(pal.muted),
                );
                if let Some(d) = decision {
                    app.respond_approval(&req.id, d, &fb);
                }
            });
        });
    });
    commit_window(app, "approval", pos, dragging, area.response.rect);
}

fn draw_session_menu(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(menu) = app.session_menu.clone() else { return };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let pos = pos2(menu.x.clamp(8.0, screen.right() - 200.0), menu.y.clamp(44.0, screen.bottom() - 150.0));
    // Close on any click outside the menu.
    let click = ctx.input(|i| if i.pointer.any_click() { i.pointer.interact_pos() } else { None });
    let mut action: Option<&'static str> = None;
    let area = egui::Area::new(egui::Id::new("session-menu")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(5))
            .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(176.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    for (key, label) in [
                        ("resume", "Resume"),
                        ("rename", "Rename…"),
                        ("fork", "Fork…"),
                        ("rewind", "Rewind…"),
                        ("copy", "Copy session id"),
                        ("delete", "Delete chat"),
                    ] {
                        let color = if key == "delete" { pal.danger } else { pal.text };
                        let states = crate::ui::row_button_states(pal, color);
                        let row_w = ui.available_width();
                        let text = RichText::new(t(label)).size(12.0);
                        let resp = crate::ui::state_button(ui, true, pal.muted, states, |ui| {
                            let b = egui::Button::new(text).corner_radius(CornerRadius::same(6)).min_size(vec2(row_w, 26.0));
                            ui.add(b)
                        });
                        if resp.clicked() {
                            action = Some(match key {
                                "resume" => "resume",
                                "rename" => "rename",
                                "fork" => "fork",
                                "rewind" => "rewind",
                                "delete" => "delete",
                                _ => "copy",
                            });
                        }
                    }
                });
            });
    });
    let inside = area.response.rect.contains(click.unwrap_or(pos2(-1.0, -1.0)));
    // The click that opened the menu (e.g. the row's "…" button, which sits outside the
    // menu rect) is still in this frame's input; never let it immediately dismiss the menu.
    let opened_now = (ctx.input(|i| i.time) - menu.opened_at).abs() < 1e-6;
    if let Some(a) = action {
        app.session_menu = None;
        match a {
            "resume" => {
                let id = menu.id.clone();
                app.start_session(Some(id), ctx);
            }
            "rename" => app.open_session_rename(&menu.id),
            "fork" => {
                app.open_branch_dialog(ctx, BranchDraft { session: menu.id.clone(), mode: "fork".into(), seq: menu.last_seq.max(1).to_string() });
            }
            "rewind" => {
                app.open_branch_dialog(ctx, BranchDraft { session: menu.id.clone(), mode: "rewind".into(), seq: menu.last_seq.max(1).to_string() });
            }
            "delete" => app.request_delete_session(&menu.id, ctx),
            _ => app.copy_text(ctx, &menu.id),
        }
    } else if click.is_some() && !inside && !opened_now {
        app.session_menu = None;
    }
}

/// Right-click menu on the left activity rail: "Hide <view>" for a right-clicked icon,
/// "Reset sidebar icons" once the rail is customized, and "Customize sidebar icons…" to
/// open the full show/hide + order dialog. Closes on outside click (Escape is handled in
/// `ui::handle_shortcuts`).
fn draw_rail_menu(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(menu) = app.rail_menu.clone() else {
        app.rail_menu_hits.clear();
        return;
    };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let pos = pos2(menu.x.clamp(8.0, (screen.right() - 232.0).max(8.0)), menu.y.clamp(44.0, (screen.bottom() - 130.0).max(44.0)));
    // Close on any click outside the menu.
    let click = ctx.input(|i| if i.pointer.any_click() { i.pointer.interact_pos() } else { None });
    let can_hide = menu.view.map(|v| app.rail_can_hide(v)).unwrap_or(false);
    let customized = app.rail_customized();
    let hide_label = menu.view.map(|v| {
        let name = t(v.label_key());
        tv("Hide {name}", &[("name", &name)])
    });
    let mut action: Option<RailMenuAction> = None;
    let mut hits: Vec<(RailMenuAction, Rect)> = Vec::new();
    let area = egui::Area::new(egui::Id::new("rail-menu")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(5))
            .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(200.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    let row = |ui: &mut egui::Ui, label: &str, enabled: bool| -> egui::Response {
                        let states = crate::ui::row_button_states(pal, pal.text);
                        let row_w = ui.available_width();
                        crate::ui::state_button(ui, enabled, pal.muted, states, |ui| {
                            let b = egui::Button::new(RichText::new(label).size(12.0)).corner_radius(CornerRadius::same(6)).min_size(vec2(row_w, 26.0));
                            ui.add_enabled(enabled, b)
                        })
                    };
                    if let (Some(view), Some(label)) = (menu.view, hide_label.as_deref()) {
                        let resp = row(ui, label, can_hide);
                        hits.push((RailMenuAction::Hide(view), resp.rect));
                        if can_hide && resp.clicked() {
                            action = Some(RailMenuAction::Hide(view));
                        }
                    }
                    if customized {
                        let label = t("Reset sidebar icons");
                        let resp = row(ui, &label, true);
                        hits.push((RailMenuAction::Reset, resp.rect));
                        if resp.clicked() {
                            action = Some(RailMenuAction::Reset);
                        }
                    }
                    let label = t("Customize sidebar icons");
                    let resp = row(ui, &label, true);
                    hits.push((RailMenuAction::Customize, resp.rect));
                    if resp.clicked() {
                        action = Some(RailMenuAction::Customize);
                    }
                });
            });
    });
    app.rail_menu_hits = hits;
    let inside = area.response.rect.contains(click.unwrap_or(pos2(-1.0, -1.0)));
    // The click that opened the menu (the right-click on the rail) is still in this frame's
    // input; never let it immediately dismiss the menu.
    let opened_now = (ctx.input(|i| i.time) - menu.opened_at).abs() < 1e-6;
    if let Some(a) = action {
        app.rail_menu = None;
        match a {
            RailMenuAction::Hide(view) => app.set_rail_hidden(view, true, ctx),
            RailMenuAction::Customize => app.open_dialog(ctx, Dialog::SidebarIcons, ActivityTab::Problems),
            RailMenuAction::Reset => app.reset_rail_order(ctx),
        }
    } else if click.is_some() && !inside && !opened_now {
        app.rail_menu = None;
    }
}

/// Inline Rename chat dialog (session menu → Rename…): edits the draft title, saves to
/// the session directory's `title.json` on Save/Enter, cancels on Esc/×/Cancel.
fn draw_session_rename(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(mut draft) = app.session_rename.clone() else { return };
    let pal = app.theme.palette();
    let (pos, dragging) = float_pos(app, ctx, "session-rename", 420.0, 176.0);
    ctx.move_to_top(window_layer_id("session-rename"));
    let mut save = false;
    let mut cancel = false;
    let area = egui::Area::new(egui::Id::new("session-rename-modal")).order(window_order("session-rename")).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(380.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, "session-rename", &t("Rename chat"), true) {
                    cancel = true;
                }
                ui.label(RichText::new(t("Session name")).size(11.5).color(pal.text_2));
                ui.add_space(4.0);
                let resp = crate::ui::text_field(ui, pal, &mut draft.title, &t("Session name"), ui.available_width(), true);
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    save = true;
                }
                ui.add_space(10.0);
                let cancel_label = t("Cancel");
                let save_label = t("Save");
                let leading = [crate::ui::RowButton::new(&cancel_label, Btn::Ghost, true)];
                let trailing = [crate::ui::RowButton::new(&save_label, Btn::Primary, true)];
                match crate::ui::split_button_row(ui, pal, &leading, &trailing) {
                    Some(0) => cancel = true,
                    Some(1) => save = true,
                    _ => {}
                }
            });
        });
    });
    commit_window(app, "session-rename", pos, dragging, area.response.rect);
    if save {
        let id = draft.id.clone();
        app.rename_session(&id, &draft.title, ctx);
    } else if cancel {
        app.session_rename = None;
    } else {
        app.session_rename = Some(draft);
    }
}

fn draw_delete_session_confirm(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(sid) = app.delete_session_confirm.clone() else { return };
    let pal = app.theme.palette();
    let (pos, dragging) = float_pos(app, ctx, "delete-session-confirm", 400.0, 168.0);
    ctx.move_to_top(window_layer_id("delete-session-confirm"));
    let mut confirm = false;
    let mut cancel = false;
    // Esc is handled by the single Esc dispatcher (`ui::dispatch_escape`), which dismisses
    // only this confirmation without cancelling a running turn.
    let area = egui::Area::new(egui::Id::new("delete-session-confirm-modal")).order(window_order("delete-session-confirm")).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(360.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, "delete-session-confirm", &t("Delete chat"), true) {
                    cancel = true;
                }
                let show = crate::ui::truncate_width(ui.painter(), &sid, FontId::monospace(10.5), (ui.available_width() - 4.0).max(40.0));
                let resp = ui.label(RichText::new(show.clone()).font(FontId::monospace(10.5)).color(pal.muted));
                if show != sid {
                    resp.on_hover_text(&sid);
                }
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(RichText::new(t("Delete this chat and all of its messages? This cannot be undone.")).size(12.0).color(pal.text_2)).wrap(),
                );
                ui.add_space(10.0);
                let cancel_label = t("Cancel");
                let delete_label = t("Delete");
                let leading = [crate::ui::RowButton::new(&cancel_label, Btn::Ghost, true)];
                let trailing = [crate::ui::RowButton::new(&delete_label, Btn::Danger, true)];
                match crate::ui::split_button_row(ui, pal, &leading, &trailing) {
                    Some(0) => cancel = true,
                    Some(1) => confirm = true,
                    _ => {}
                }
            });
        });
    });
    commit_window(app, "delete-session-confirm", pos, dragging, area.response.rect);
    if confirm {
        app.confirm_delete_session(ctx);
    } else if cancel {
        app.cancel_delete_session();
    }
}

fn draw_branch(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(mut draft) = app.branch_dialog.clone() else { return };
    let pal = app.theme.palette();
    let (pos, dragging) = float_pos(app, ctx, "branch", 420.0, 180.0);
    let mut confirm = false;
    let mut cancel = false;
    let area = egui::Area::new(egui::Id::new("branch-dialog")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(384.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, "branch", &t(if draft.mode == "fork" { "Fork session" } else { "Rewind session" }), true) {
                    cancel = true;
                }
                let session_line = format!("{} {}", t("Session"), draft.session);
                let session_show = crate::ui::truncate_width(ui.painter(), &session_line, FontId::monospace(10.5), (ui.available_width() - 4.0).max(40.0));
                let session_resp = ui.label(RichText::new(session_show.clone()).font(FontId::monospace(10.5)).color(pal.muted));
                if session_show != session_line {
                    session_resp.on_hover_text(&session_line);
                }
                ui.add_space(6.0);
                ui.label(RichText::new(t("Event number")).size(11.5).color(pal.text_2));
                let resp = crate::ui::text_field(ui, pal, &mut draft.seq, "", 120.0, true);
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    confirm = true;
                }
                ui.add_space(8.0);
                let cancel_label = t("Cancel");
                let confirm_label = t(if draft.mode == "fork" { "Fork" } else { "Rewind" });
                ui.horizontal_wrapped(|ui| {
                    if crate::ui::text_button(ui, pal, &cancel_label, Btn::Ghost, true).clicked() {
                        cancel = true;
                    }
                    if crate::ui::text_button(ui, pal, &confirm_label, Btn::Primary, true).clicked() {
                        confirm = true;
                    }
                });
            });
        });
    });
    commit_window(app, "branch", pos, dragging, area.response.rect);
    app.branch_dialog = Some(draft.clone());
    if cancel {
        app.branch_dialog = None;
    }
    if confirm {
        let seq = draft.seq.trim().parse::<u64>().unwrap_or(1).max(1);
        app.branch_dialog = None;
        app.branch_session(&draft.session, seq, &draft.mode, ctx);
    }
}

fn draw_task_diff(app: &mut NativeApp, ctx: &egui::Context) {
    let Some((task_id, diff)) = app.task_diff.clone() else { return };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let w = (screen.width() - 48.0).clamp(360.0, 760.0);
    let h = (screen.height() - 72.0).clamp(300.0, 560.0);
    let (pos, dragging) = float_pos(app, ctx, "task-diff", w, h);
    let mut close = false;
    let mut apply = false;
    let area = egui::Area::new(egui::Id::new("task-diff-modal")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(w - 36.0);
            ui.set_max_height(h - 36.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, "task-diff", &format!("{} · {}", t("Task diff"), task_id), true) {
                    close = true;
                }
                ui.label(RichText::new(t("Review the isolated worktree change before applying it to the main workspace.")).size(11.5).color(pal.muted));
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(pal.code_bg)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        crate::ui::solid_scroll_style(ui);
                        egui::ScrollArea::both()
                            .scroll_source(crate::ui::wheel_scroll())
                            .id_salt(("task-diff-scroll", &task_id))
                            .max_height(h - 150.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(if diff.is_empty() { t("No changes.") } else { diff.clone() })
                                            .font(FontId::monospace(11.0))
                                            .color(pal.text_2),
                                    )
                                    .wrap(),
                                );
                            });
                    });
                ui.add_space(8.0);
                let close_label = t("Close");
                let apply_label = t("Apply");
                let leading = [crate::ui::RowButton::new(&close_label, Btn::Ghost, true)];
                let trailing = [crate::ui::RowButton::new(&apply_label, Btn::Primary, !diff.is_empty())];
                match crate::ui::split_button_row(ui, pal, &leading, &trailing) {
                    Some(0) => close = true,
                    Some(1) => apply = true,
                    _ => {}
                }
            });
        });
    });
    commit_window(app, "task-diff", pos, dragging, area.response.rect);
    if apply {
        app.task_diff = None;
        app.task_action("apply", &task_id);
    } else if close {
        app.task_diff = None;
    }
}

fn draw_task_steer(app: &mut NativeApp, ctx: &egui::Context) {
    let Some((task_id, mut text)) = app.task_steer.clone() else { return };
    let pal = app.theme.palette();
    let (pos, dragging) = float_pos(app, ctx, "task-steer", 480.0, 280.0);
    let mut send = false;
    let mut cancel = false;
    let area = egui::Area::new(egui::Id::new("task-steer-modal")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(444.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, "task-steer", &format!("{} · {}", t("Steer task"), task_id), true) {
                    cancel = true;
                }
                ui.label(RichText::new(t("The instruction is queued after the current turn and runs in the same task session.")).size(11.5).color(pal.muted));
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::multiline(&mut text).desired_rows(5).desired_width(f32::INFINITY).hint_text(t("Tell the task what to change or continue…")),
                );
                ui.add_space(8.0);
                let cancel_label = t("Cancel");
                let steer_label = t("Steer");
                let leading = [crate::ui::RowButton::new(&cancel_label, Btn::Ghost, true)];
                let trailing = [crate::ui::RowButton::new(&steer_label, Btn::Primary, !text.trim().is_empty())];
                match crate::ui::split_button_row(ui, pal, &leading, &trailing) {
                    Some(0) => cancel = true,
                    Some(1) => send = true,
                    _ => {}
                }
            });
        });
    });
    commit_window(app, "task-steer", pos, dragging, area.response.rect);
    if send {
        app.steer_task(&task_id, text);
    } else if cancel {
        app.task_steer = None;
    } else {
        app.task_steer = Some((task_id, text));
    }
}

fn draw_close_confirm(app: &mut NativeApp, ctx: &egui::Context) {
    let Some((intent, paths)) = app.close_confirm.as_ref().map(|c| (c.intent.clone(), c.paths.clone())) else {
        return;
    };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let w = (screen.width() - 48.0).clamp(360.0, 560.0);
    let h = (screen.height() - 80.0).clamp(260.0, 420.0);
    let (pos, dragging) = float_pos(app, ctx, "close-confirm", w, h);
    ctx.move_to_top(window_layer_id("close-confirm"));
    let mut save = false;
    let mut discard = false;
    let mut cancel = false;
    let area = egui::Area::new(egui::Id::new("unsaved-close-modal")).order(window_order("close-confirm")).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(w - 36.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, "close-confirm", &t("Unsaved changes"), true) {
                    cancel = true;
                }
                let lead = match intent {
                    crate::app::CloseIntent::App => t("Save these files before closing Tea?"),
                    crate::app::CloseIntent::Tab(_) => t("Save this file before closing the tab?"),
                };
                ui.label(RichText::new(lead).size(11.5).color(pal.text_2));
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(pal.surface_2)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        crate::ui::solid_scroll_style(ui);
                        egui::ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("unsaved-paths").max_height((h - 170.0).max(70.0)).show(
                            ui,
                            |ui| {
                                for path in &paths {
                                    ui.add(egui::Label::new(RichText::new(path).font(FontId::monospace(11.0)).color(pal.text)).wrap());
                                }
                            },
                        );
                    });
                ui.add_space(8.0);
                let cancel_label = t("Cancel");
                let discard_label = t("Discard");
                let save_label = t("Save & close");
                let leading = [crate::ui::RowButton::new(&cancel_label, Btn::Ghost, true), crate::ui::RowButton::new(&discard_label, Btn::DangerGhost, true)];
                let trailing = [crate::ui::RowButton::new(&save_label, Btn::Primary, true)];
                match crate::ui::split_button_row(ui, pal, &leading, &trailing) {
                    Some(0) => cancel = true,
                    Some(1) => discard = true,
                    Some(2) => save = true,
                    _ => {}
                }
                ui.label(RichText::new(t("Recovery drafts remain until saved or explicitly discarded.")).size(11.0).color(pal.muted));
            });
        });
    });
    commit_window(app, "close-confirm", pos, dragging, area.response.rect);
    if save {
        app.save_and_confirm_close(ctx);
    } else if discard {
        app.discard_and_confirm_close(ctx);
    } else if cancel {
        app.cancel_close_confirm();
    }
}

fn draw_item_modal(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(mut draft) = app.item_modal.clone() else { return };
    let pal = app.theme.palette();
    let (pos, dragging) = float_pos(app, ctx, "item", 520.0, 380.0);
    let mut save = false;
    let mut cancel = false;
    let area = egui::Area::new(egui::Id::new("item-modal")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(484.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, "item", &t(if draft.editing_id.is_some() { "Edit item" } else { "New item" }), true) {
                    cancel = true;
                }
                ui.label(RichText::new(t("An item groups related tasks, their progress and delivered files.")).size(11.5).color(pal.muted));
                ui.add_space(6.0);
                ui.label(RichText::new(t("Title")).size(11.5).color(pal.text_2));
                crate::ui::text_field(ui, pal, &mut draft.title, "", f32::INFINITY, false);
                ui.label(RichText::new(t("Goal")).size(11.5).color(pal.text_2));
                ui.add(egui::TextEdit::multiline(&mut draft.goal).desired_rows(2).desired_width(f32::INFINITY));
                ui.label(RichText::new(t("Brief")).size(11.5).color(pal.text_2));
                ui.add(egui::TextEdit::multiline(&mut draft.brief).desired_rows(2).desired_width(f32::INFINITY));
                ui.label(RichText::new(t("Projects (one path per line)")).size(11.5).color(pal.text_2));
                ui.add(egui::TextEdit::multiline(&mut draft.project).desired_rows(2).desired_width(f32::INFINITY).font(FontId::monospace(11.5)));
                ui.add_space(8.0);
                let cancel_label = t("Cancel");
                let save_label = t("Save");
                ui.horizontal_wrapped(|ui| {
                    if crate::ui::text_button(ui, pal, &cancel_label, Btn::Ghost, true).clicked() {
                        cancel = true;
                    }
                    if crate::ui::text_button(ui, pal, &save_label, Btn::Primary, !draft.title.trim().is_empty()).clicked() {
                        save = true;
                    }
                });
            });
        });
    });
    commit_window(app, "item", pos, dragging, area.response.rect);
    if cancel {
        app.item_modal = None;
    } else if save {
        let d = draft.clone();
        app.item_modal = Some(draft);
        app.save_item_draft(d);
    } else {
        app.item_modal = Some(draft);
    }
}

#[derive(Clone)]
enum CatalogMenuAct {
    SkillRemove(String),
    PluginVerb(&'static str, String),
    McpToggle(String, bool),
    McpEdit(String),
    McpTest(String),
    McpDelete(String),
    IdeExtVerb(&'static str, String),
}

/// One row of the catalog gear menu. Destructive actions (Uninstall) are painted in the
/// danger colour, carry the trash glyph and sit in their own section below a hairline
/// separator so they never read as just another command.
struct CatalogMenuEntry {
    key: String,
    label: String,
    act: CatalogMenuAct,
    danger: bool,
}

impl CatalogMenuEntry {
    fn action(key: String, label: String, act: CatalogMenuAct) -> Self {
        Self { key, label, act, danger: false }
    }

    fn destructive(key: String, label: String, act: CatalogMenuAct) -> Self {
        Self { key, label, act, danger: true }
    }
}

pub(crate) fn draw_catalog_menu(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(menu) = app.catalog_menu.clone() else { return };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let name = menu.item.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let mut entries: Vec<CatalogMenuEntry> = Vec::new();
    match menu.kind {
        CatalogKind::Skill => {
            let removable = menu.item.get("removable").and_then(|v| v.as_bool()).unwrap_or(false);
            if removable && !name.is_empty() {
                entries.push(CatalogMenuEntry::destructive(format!("skill_remove:{name}"), t("Uninstall"), CatalogMenuAct::SkillRemove(name.clone())));
            }
        }
        CatalogKind::Plugin => {
            let live = app.plugins.results.iter().find(|r| r.get("name").and_then(|v| v.as_str()) == Some(name.as_str())).cloned().unwrap_or(menu.item.clone());
            let installed = live.get("installed").and_then(|v| v.as_bool()).unwrap_or(true);
            let enabled = live.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
            let removable = live.get("removable").and_then(|v| v.as_bool()).unwrap_or(true);
            if installed {
                entries.push(CatalogMenuEntry::action(
                    format!("plugin_{}:{name}", if enabled { "disable" } else { "enable" }),
                    t(if enabled { "Disable" } else { "Enable" }),
                    CatalogMenuAct::PluginVerb(if enabled { "disable" } else { "enable" }, name.clone()),
                ));
            }
            if removable {
                entries.push(CatalogMenuEntry::destructive(
                    format!("plugin_remove:{name}"),
                    t("Uninstall"),
                    CatalogMenuAct::PluginVerb("remove", name.clone()),
                ));
            }
        }
        CatalogKind::McpInstalled => {
            if let Some(row) = app.mcp.installed.iter().find(|r| r.name() == name).cloned() {
                if row.is_user() {
                    entries.push(CatalogMenuEntry::action(
                        format!("mcp_toggle:{name}"),
                        t(if row.entry.enabled { "Disable" } else { "Enable" }),
                        CatalogMenuAct::McpToggle(name.clone(), !row.entry.enabled),
                    ));
                    entries.push(CatalogMenuEntry::action(format!("mcp_edit:{name}"), t("Edit"), CatalogMenuAct::McpEdit(name.clone())));
                }
                entries.push(CatalogMenuEntry::action(format!("mcp_test:{name}"), t("Test connection"), CatalogMenuAct::McpTest(name.clone())));
                if row.is_user() {
                    entries.push(CatalogMenuEntry::destructive(format!("mcp_delete:{name}"), t("Uninstall"), CatalogMenuAct::McpDelete(name.clone())));
                }
            }
        }
        CatalogKind::IdeExtension => {
            let id = menu.item.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let live =
                app.ide_ext.results.iter().find(|r| r.get("id").and_then(|v| v.as_str()) == Some(id.as_str())).cloned().unwrap_or_else(|| menu.item.clone());
            let installed = live.get("installed").and_then(|v| v.as_bool()).unwrap_or(false);
            if installed && !id.is_empty() {
                let enabled = live.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                entries.push(CatalogMenuEntry::action(
                    format!("ide_ext_toggle:{id}"),
                    t(if enabled { "Disable" } else { "Enable" }),
                    CatalogMenuAct::IdeExtVerb(if enabled { "disable" } else { "enable" }, id.clone()),
                ));
                entries.push(CatalogMenuEntry::destructive(format!("ide_ext_remove:{id}"), t("Uninstall"), CatalogMenuAct::IdeExtVerb("remove", id.clone())));
            }
        }
        CatalogKind::McpMarket => {
            let entry_name = menu.item.get("mcp_name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if let Some(row) = app.mcp.installed.iter().find(|r| r.is_user() && r.name() == entry_name).cloned() {
                entries.push(CatalogMenuEntry::action(
                    format!("mcp_toggle:{entry_name}"),
                    t(if row.entry.enabled { "Disable" } else { "Enable" }),
                    CatalogMenuAct::McpToggle(entry_name.clone(), !row.entry.enabled),
                ));
                entries.push(CatalogMenuEntry::destructive(format!("mcp_delete:{entry_name}"), t("Uninstall"), CatalogMenuAct::McpDelete(entry_name.clone())));
            }
        }
    }
    if entries.is_empty() {
        app.catalog_menu = None;
        return;
    }
    // Compact popup menu in the same visual language as the title-bar dropdown and the
    // session menu (R_LG corners, 5 px inset, 28 px rows). The modal `overlay_frame` used
    // to draw these menus: its 20 px inner margin and 18 px radius turned a single
    // "Uninstall" row into a huge pill floating over the main pane.
    let font = FontId::proportional(12.5);
    let row_h = 28.0f32;
    let inset = 5.0f32;
    let icon_size = 13.0f32;
    let icon_x = 9.0f32;
    let label_x = icon_x + icon_size + 7.0;
    let trailing_pad = 12.0f32;
    let divider_h = 9.0f32; // 4 px above + 1 px hairline + 4 px below
    let label_w = entries.iter().map(|e| ctx.fonts_mut(|f| f.layout_no_wrap(e.label.clone(), font.clone(), Color32::WHITE).size().x)).fold(0.0f32, f32::max);
    let content_w = (label_x + label_w + trailing_pad).clamp(132.0, 240.0);
    let divider_before = |idx: usize| idx > 0 && entries[idx].danger && !entries[..idx].iter().any(|p| p.danger);
    let divider_count = (0..entries.len()).filter(|&i| divider_before(i)).count();
    let total_w = content_w + 2.0 * inset;
    let total_h = 2.0 * inset + entries.len() as f32 * row_h + divider_count as f32 * divider_h;
    // Open right-aligned under the gear (which sits at the row's right edge) so the menu
    // drops over the list instead of spilling across the main pane; flip above the gear
    // when the bottom edge would clip off-screen.
    let max_x = (screen.right() - total_w - 8.0).max(screen.left() + 8.0);
    let x = (menu.anchor.right() - total_w).clamp(screen.left() + 8.0, max_x);
    let y = if menu.anchor.bottom() + 3.0 + total_h <= screen.bottom() - 8.0 {
        menu.anchor.bottom() + 3.0
    } else {
        (menu.anchor.top() - total_h - 3.0).max(screen.top() + 8.0)
    };
    let pos = pos2(x, y);
    let mut chosen: Option<usize> = None;
    let mut rects: Vec<(String, Rect)> = Vec::new();
    let area = egui::Area::new(egui::Id::new("catalog-menu")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_LG))
            .inner_margin(Margin::same(inset as i8))
            .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(content_w);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for (idx, e) in entries.iter().enumerate() {
                    if divider_before(idx) {
                        ui.add_space(4.0);
                        let (r, _) = ui.allocate_exact_size(vec2(content_w, 1.0), Sense::hover());
                        ui.painter().rect_filled(r.shrink2(vec2(2.0, 0.0)), 0.0, pal.border);
                        ui.add_space(4.0);
                    }
                    let (rect, resp) = ui.allocate_exact_size(vec2(content_w, row_h), Sense::click());
                    let hovered = resp.hovered();
                    let pressed = resp.is_pointer_button_down_on();
                    let (bg, fg) = if e.danger {
                        if pressed {
                            (crate::ui::deepen(pal.danger_soft, pal, 0.12), crate::ui::deepen(pal.danger, pal, 0.2))
                        } else if hovered {
                            (pal.danger_soft, crate::ui::deepen(pal.danger, pal, 0.1))
                        } else {
                            (Color32::TRANSPARENT, pal.danger)
                        }
                    } else if pressed {
                        (pal.primary_soft_2, pal.text)
                    } else if hovered {
                        (pal.selected, pal.text)
                    } else {
                        (Color32::TRANSPARENT, pal.text)
                    };
                    if bg != Color32::TRANSPARENT {
                        ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), bg);
                    }
                    if e.danger {
                        let icon_rect = Rect::from_center_size(pos2(rect.left() + icon_x + icon_size / 2.0, rect.center().y), vec2(icon_size, icon_size));
                        icons::draw(ui.painter(), icon_rect, Icon::Trash, fg);
                    }
                    let label_max = (content_w - label_x - trailing_pad).max(24.0);
                    let shown = crate::ui::truncate_width(ui.painter(), &e.label, font.clone(), label_max);
                    ui.painter().text(pos2(rect.left() + label_x, rect.center().y), Align2::LEFT_CENTER, &shown, font.clone(), fg);
                    crate::ui::accessible_button(&resp, &e.label);
                    let resp = if shown != e.label { resp.on_hover_text(&e.label) } else { resp };
                    crate::ui::hand_cursor(ui, &resp);
                    if resp.clicked() {
                        chosen = Some(idx);
                    }
                    rects.push((e.key.clone(), rect));
                }
            });
    });
    app.catalog_action_rects.extend(rects.iter().cloned());
    for (key, rect) in &rects {
        if key.starts_with("mcp_") {
            app.mcp.action_rects.insert(key.clone(), *rect);
        }
    }
    let clicked_outside =
        ctx.input(|i| i.pointer.primary_clicked() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p) && !menu.anchor.contains(p)));
    if let Some(i) = chosen {
        match &entries[i].act {
            CatalogMenuAct::SkillRemove(name) => app.skill_action(Some(name.as_str()), None, None, true, ctx),
            CatalogMenuAct::PluginVerb(verb, name) => app.plugin_action(verb, name, ctx),
            CatalogMenuAct::McpToggle(name, enabled) => app.toggle_mcp_server(name, *enabled),
            CatalogMenuAct::McpEdit(name) => app.start_edit_mcp(name),
            CatalogMenuAct::McpTest(name) => app.test_mcp_server(name, ctx),
            CatalogMenuAct::McpDelete(name) => app.delete_mcp_server(name),
            CatalogMenuAct::IdeExtVerb(verb, id) => app.ide_ext_action(verb, id, ctx),
        }
        app.catalog_menu = None;
    } else if clicked_outside {
        app.catalog_menu = None;
    }
}

fn draw_catalog_detail(app: &mut NativeApp, ctx: &egui::Context) {
    let detail: Option<(Value, bool)> = app.skills.detail.clone().map(|d| (d, false)).or_else(|| app.plugins.detail.clone().map(|d| (d, true)));
    let Some((d, is_plugin)) = detail else { return };
    let pal = app.theme.palette();
    let name = d.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let desc = d.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let content = d.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let (pos, dragging) = float_pos(app, ctx, "catalog-detail", 600.0, 460.0);
    let mut close = false;
    let area = egui::Area::new(egui::Id::new("catalog-detail")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(564.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, "catalog-detail", &format!("{} {}", t(if is_plugin { "Plugin" } else { "Skill" }), name), true) {
                    close = true;
                }
                let desc = desc.clone();
                ui.add(egui::Label::new(RichText::new(desc.clone()).size(12.0).color(pal.text_2)).wrap());
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(pal.surface_2)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        crate::ui::solid_scroll_style(ui);
                        egui::ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("catalog-content").max_height(300.0).show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(if content.is_empty() { crate::ui::truncate(&desc, 600) } else { content })
                                        .font(FontId::monospace(11.0))
                                        .color(pal.text_2),
                                )
                                .wrap(),
                            );
                        });
                    });
            });
        });
    });
    commit_window(app, "catalog-detail", pos, dragging, area.response.rect);
    if close {
        app.skills.detail = None;
        app.plugins.detail = None;
    }
}

fn draw_prompt_modal(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(mut d) = app.prompt_draft.clone() else { return };
    let pal = app.theme.palette();
    let (pos, dragging) = float_pos(app, ctx, "prompt", 480.0, 320.0);
    let mut save = false;
    let mut cancel = false;
    let area = egui::Area::new(egui::Id::new("prompt-modal")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(444.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, "prompt", &t(if d.index.is_some() { "Edit prompt" } else { "New prompt" }), true) {
                    cancel = true;
                }
                ui.add_space(4.0);
                ui.label(RichText::new(t("Title")).size(11.5).color(pal.text_2));
                crate::ui::text_field(ui, pal, &mut d.title, "", f32::INFINITY, false);
                ui.label(RichText::new(t("Prompt")).size(11.5).color(pal.text_2));
                ui.add(egui::TextEdit::multiline(&mut d.text).desired_rows(6).desired_width(f32::INFINITY));
                ui.add_space(8.0);
                let cancel_label = t("Cancel");
                let save_label = t("Save");
                ui.horizontal_wrapped(|ui| {
                    if crate::ui::text_button(ui, pal, &cancel_label, Btn::Ghost, true).clicked() {
                        cancel = true;
                    }
                    if crate::ui::text_button(ui, pal, &save_label, Btn::Primary, !d.text.trim().is_empty()).clicked() {
                        save = true;
                    }
                });
            });
        });
    });
    commit_window(app, "prompt", pos, dragging, area.response.rect);
    if cancel {
        app.prompt_draft = None;
    } else if save {
        let item = crate::settings::PromptItem {
            id: format!("p-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)),
            title: d.title.trim().to_string(),
            text: d.text.trim().to_string(),
        };
        match d.index {
            Some(i) if i < app.settings.prompts.len() => app.settings.prompts[i] = item,
            _ => app.settings.prompts.push(item),
        }
        let _ = app.settings.save(&app.cfg_dir);
        app.prompt_draft = None;
    } else {
        app.prompt_draft = Some(d);
    }
    let _ = PromptDraft { index: None, title: String::new(), text: String::new() };
    let _ = tv("", &[]);
}

// ------------------------------------------------------------------ small dialogs (round 31)

/// Window id used for a dialog's remembered position / drag state.
pub(crate) fn dialog_window_id(dlg: Dialog) -> &'static str {
    match dlg {
        Dialog::SessionDefaults => "dialog-session",
        Dialog::Trust => "dialog-trust",
        Dialog::HostStatus => "dialog-host",
        Dialog::Problems => "dialog-problems",
        Dialog::EventsOutput => "dialog-events",
        Dialog::Sources => "dialog-sources",
        Dialog::SidebarIcons => "dialog-sidebar-icons",
    }
}

/// Small floating dialog: a card (~470–560 px wide) with a title + ×. It is **draggable**
/// (drag the title row) and **non-modal** (no backdrop: clicks outside the card reach the
/// main UI). Closes on × or Esc (handled in `ui::handle_shortcuts`).
/// - SessionDefaults / Trust / HostStatus reuse the former Settings page bodies.
/// - Problems / EventsOutput reuse the former right-panel Activity view with a
///   Problems · Events · Output tab row bound to `app.dialog_tab`.
fn draw_dialog(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(dlg) = app.dialog else { return };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let win_id = dialog_window_id(dlg);
    let is_activity = matches!(dlg, Dialog::Problems | Dialog::EventsOutput);
    let w = (screen.width() - 48.0).clamp(360.0, if is_activity { 560.0 } else { 520.0 });
    let inner_w = w - 40.0;
    let max_h = (screen.height() - 120.0).clamp(220.0, if is_activity { 480.0 } else { 560.0 });
    let (pos, dragging) = float_pos(app, ctx, win_id, w, if is_activity { max_h } else { max_h.min(420.0) });
    let mut close = false;
    let area = egui::Area::new(egui::Id::new("tea-dialog")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(inner_w);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                // The repository dialog is scoped: its title names the current scope
                // (skill repositories vs plugin repositories).
                let title = match dlg {
                    Dialog::Sources => t(crate::ui::sources::scope_title_key(app.sources.scope_id())),
                    _ => t(dlg.title_key()),
                };
                if window_header(ui, pal, win_id, &title, true) {
                    close = true;
                }
                ui.add_space(4.0);
                // Reserve a scrollbar gutter so the floating bar never covers right-aligned
                // buttons in the reused settings bodies (same reason as the settings sheet).
                crate::ui::solid_scroll_style(ui);
                match dlg {
                    Dialog::SessionDefaults => {
                        egui::ScrollArea::vertical()
                            .scroll_source(crate::ui::wheel_scroll())
                            .id_salt("dialog-session-defaults")
                            .max_height(max_h - 64.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                crate::ui::settings::session_defaults(app, ui);
                            });
                    }
                    Dialog::Trust => {
                        egui::ScrollArea::vertical()
                            .scroll_source(crate::ui::wheel_scroll())
                            .id_salt("dialog-trust")
                            .max_height(max_h - 64.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                crate::ui::settings::trust(app, ui);
                            });
                    }
                    Dialog::HostStatus => {
                        egui::ScrollArea::vertical()
                            .scroll_source(crate::ui::wheel_scroll())
                            .id_salt("dialog-host")
                            .max_height(max_h - 64.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                crate::ui::settings::about(app, ui, ctx);
                            });
                    }
                    Dialog::Problems | Dialog::EventsOutput => {
                        draw_activity_tabs(app, ui);
                        ui.add_space(4.0);
                        let salt = match app.dialog_tab {
                            ActivityTab::Problems => "problems",
                            ActivityTab::Events => "events",
                            ActivityTab::Output => "output",
                        };
                        egui::ScrollArea::vertical()
                            .scroll_source(crate::ui::wheel_scroll())
                            .id_salt(("dialog-activity", salt))
                            .max_height(max_h - 110.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                draw_activity_body(app, ui, ctx);
                            });
                    }
                    Dialog::Sources => {
                        if !app.sources.loaded && !app.sources.loading {
                            app.load_sources(ctx);
                        }
                        egui::ScrollArea::vertical()
                            .scroll_source(crate::ui::wheel_scroll())
                            .id_salt("dialog-sources")
                            .max_height(max_h - 64.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                crate::ui::sources::draw(app, ui, ctx);
                            });
                    }
                    Dialog::SidebarIcons => {
                        egui::ScrollArea::vertical()
                            .scroll_source(crate::ui::wheel_scroll())
                            .id_salt("dialog-sidebar-icons")
                            .max_height(max_h - 64.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                crate::ui::sidebar::draw_icons_dialog(app, ui, ctx);
                            });
                    }
                }
            });
        });
    });
    commit_window(app, win_id, pos, dragging, area.response.rect);
    if close {
        app.dialog = None;
    }
}

/// Problems · Events · Output tab row of the activity dialog.
fn draw_activity_tabs(app: &mut NativeApp, ui: &mut egui::Ui) {
    let pal = app.theme.palette();
    ui.horizontal(|ui| {
        for (tab, label) in [(ActivityTab::Problems, "Problems"), (ActivityTab::Events, "Events"), (ActivityTab::Output, "Output")] {
            let active = app.dialog_tab == tab;
            let mut text = t(label);
            if tab == ActivityTab::Problems {
                let errs = app.state.problems.iter().filter(|p| p.severity == "error").count();
                if errs > 0 {
                    text = format!("{text} ({errs})");
                }
            }
            if crate::ui::text_button(ui, pal, &text, if active { Btn::Soft } else { Btn::Subtle }, true).clicked() {
                app.dialog_tab = tab;
            }
        }
    });
}

/// Body of the active `dialog_tab` (moved here from the deleted right-panel Activity view).
fn draw_activity_body(app: &mut NativeApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    match app.dialog_tab {
        ActivityTab::Problems => {
            if let Some(unavail) = &app.state.problem_unavailable {
                ui.label(RichText::new(unavail).size(11.5).color(pal.muted));
            }
            if app.state.problems.is_empty() && app.state.problem_info.is_none() {
                ui.label(RichText::new(t("No problems reported yet.")).size(11.5).color(pal.muted));
            }
            let mut open: Option<(String, usize, usize)> = None;
            for p in &app.state.problems {
                let col = match p.severity.as_str() {
                    "error" => pal.danger,
                    "warning" => pal.warning,
                    "info" => pal.primary_ink,
                    _ => pal.muted,
                };
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                let fill = crate::ui::row_fill(pal, &resp, false);
                if fill != Color32::TRANSPARENT {
                    ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
                }
                crate::ui::hand_cursor(ui, &resp);
                // Two 11 px lines on a 15 px pitch, anchored symmetrically around the row's
                // centre so the pair is exactly centred vertically in the 34 px row.
                let cy = rect.center().y;
                let loc = format!("{}:{}:{}", p.file, p.line, p.character);
                let loc_show = crate::ui::truncate_width(ui.painter(), &loc, FontId::proportional(11.0), (rect.width() - 8.0).max(30.0));
                ui.painter().text(pos2(rect.left() + 4.0, cy - 7.5), Align2::LEFT_CENTER, loc_show, FontId::proportional(11.0), col);
                let msg_show = crate::ui::truncate_width(ui.painter(), &p.message, FontId::proportional(11.0), (rect.width() - 8.0).max(30.0));
                let msg_col = if resp.hovered() || resp.is_pointer_button_down_on() { pal.text } else { pal.text_2 };
                ui.painter().text(pos2(rect.left() + 4.0, cy + 7.5), Align2::LEFT_CENTER, msg_show, FontId::proportional(11.0), msg_col);
                if resp.on_hover_text(format!("{}\n{}", p.message, p.code.clone().unwrap_or_default())).clicked() {
                    open = Some((p.file.clone(), p.line as usize, p.character.max(1) as usize));
                }
            }
            if let Some((path, line, col)) = open {
                app.open_file_at(&path, line, col);
                app.dialog = None;
            }
        }
        ActivityTab::Events => {
            if app.state.events.is_empty() {
                ui.label(RichText::new(t("No events yet.")).size(11.5).color(pal.muted));
            }
            let events = &app.state.events;
            for ev in events.iter().rev().take(300) {
                let seq = ev.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
                let etype = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let detail = ev.get("data").map(|d| crate::ui::truncate(&d.to_string(), 70)).unwrap_or_default();
                ui.add(egui::Label::new(RichText::new(format!("#{seq} {etype}  {detail}")).size(11.0).color(pal.text_2)).wrap());
            }
        }
        ActivityTab::Output => {
            if app.state.log.is_empty() {
                ui.label(RichText::new(t("No sidecar output yet.")).size(11.5).color(pal.muted));
            }
            for l in app.state.log.iter().rev().take(300) {
                let col = if l.stream == "stderr" { pal.warning } else { pal.text_2 };
                ui.add(egui::Label::new(RichText::new(&l.line).font(FontId::monospace(10.5)).color(col)).wrap());
            }
        }
    }
    let _ = ctx;
}
