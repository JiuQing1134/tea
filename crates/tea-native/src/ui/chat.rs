//! Main chat column: top bar (title + tabs), welcome screen, timeline (messages, tool
//! cards, plan, notices, streaming), composer with its popovers (workspace, context,
//! model picker).

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Key, Layout, Margin, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Ui,
    UiBuilder,
};
use serde_json::Value;

use crate::app::{ComposerMode, ItemDraft, NativeApp, ProfileView, SettingsPage, TabKind};
use crate::i18n::{t, tv};
use crate::icons::{self, Icon};
use crate::state::{ChatState, Item, NoticeLevel};
use crate::theme::Palette;
use crate::ui::{alpha, btn_colors, Btn};

pub fn default_model_for_provider(provider: &str) -> &'static str {
    match provider {
        "deepseek" => "deepseek-flash",
        "anthropic" => "claude-sonnet-4-5",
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

// ------------------------------------------------------------------ top bar

pub fn draw_topbar(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let cy = rect.center().y;

    // ---- left: context title + session chip + tabs ----
    let mut x = rect.left() + 18.0;
    let active_tab = app.tabs.iter().find(|t| t.id == app.active_tab).cloned();
    let is_file = active_tab.as_ref().map(|t| t.kind == TabKind::File).unwrap_or(false);
    let title = match &active_tab {
        Some(t) if t.kind == TabKind::File => t.title.clone(),
        _ => {
            if app.state.connection == crate::state::Connection::Connected {
                t("Chat")
            } else {
                t("New chat")
            }
        }
    };
    let galley = ui.painter().layout_no_wrap(title.clone(), FontId::proportional(14.5), pal.text);
    let tw = galley.size().x.min(190.0);
    ui.painter().galley(pos2(x, cy - galley.size().y / 2.0), galley, pal.text);
    x += tw + 10.0;

    if !is_file {
        if let Some(sid) = app.state.session_id.clone() {
            if app.state.connection == crate::state::Connection::Connected {
                let short = crate::ui::short_id(&sid, 16);
                let (cwr, _) = ui.painter().layout_no_wrap(short.clone(), FontId::monospace(11.0), pal.text_2).size().into();
                let cr = Rect::from_min_size(pos2(x, cy - 11.0), vec2(cwr + 16.0, 22.0));
                let resp = ui.interact(cr, ui.id().with("sid-chip"), Sense::click());
                crate::ui::accessible_button(&resp, t("Copy session id"));
                let bg = if resp.hovered() { pal.primary_soft } else { alpha(pal.surface, 180) };
                ui.painter().rect_filled(cr, CornerRadius::same(255), bg);
                ui.painter().rect_stroke(cr, CornerRadius::same(255), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
                ui.painter().text(
                    cr.center(),
                    Align2::CENTER_CENTER,
                    &short,
                    FontId::monospace(11.0),
                    if resp.hovered() { pal.primary_ink } else { pal.text_2 },
                );
                let resp = resp.on_hover_text(t("Copy session id"));
                if resp.clicked() {
                    app.copy_text(ctx, &sid);
                }
                x += cr.width() + 8.0;
            }
        }
    }

    // Tabs
    let tabs = app.tabs.clone();
    let mut switch_to: Option<String> = None;
    let mut close_id: Option<String> = None;
    let tab_font = FontId::proportional(12.5);
    for tab in &tabs {
        let label = if tab.kind == TabKind::Agent { t("Chat") } else { tab.title.clone() };
        let marker_w = match tab.kind {
            TabKind::Agent => 8.0,
            TabKind::File => 24.0,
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
        if tr.right() > rect.right() - 150.0 {
            break;
        }
        let active = app.active_tab == tab.id;
        let resp = ui.interact(tr, ui.id().with(("tab", &tab.id)), Sense::click());
        crate::ui::accessible_button(&resp, format!("{} {label}", t("Switch to")));
        let fill = if active {
            pal.surface
        } else if resp.hovered() {
            alpha(pal.surface, 150)
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            ui.painter().rect_filled(tr, CornerRadius::same(crate::ui::R_MD), fill);
        }
        if active {
            ui.painter().rect_stroke(tr, CornerRadius::same(crate::ui::R_MD), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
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
        }
        let tcol = if active { pal.text } else { pal.text_2 };
        let text_x = tr.left() + 10.0 + marker_w + 6.0;
        ui.painter().text(pos2(text_x, cy), Align2::LEFT_CENTER, shown, tab_font.clone(), tcol);
        if has_close {
            if dirty {
                ui.painter().circle_filled(pos2(tr.right() - 6.0 - 20.0 - 7.0, cy), 3.0, pal.warning);
            }
            let cr = Rect::from_center_size(pos2(tr.right() - 6.0 - 9.0, cy), vec2(18.0, 18.0));
            let cresp = ui.interact(cr, ui.id().with(("tab-close", &tab.id)), Sense::click());
            crate::ui::accessible_button(&cresp, format!("{} {label}", t("Close")));
            if cresp.hovered() {
                ui.painter().rect_filled(cr, CornerRadius::same(6), pal.surface_3);
            }
            icons::draw(ui.painter(), Rect::from_center_size(cr.center(), vec2(10.0, 10.0)), Icon::Close, if cresp.hovered() { pal.text } else { pal.muted });
            if cresp.clicked() {
                close_id = Some(tab.id.clone());
            }
        }
        if resp.clicked() {
            switch_to = Some(tab.id.clone());
        }
        x += w + 4.0;
    }
    if let Some(id) = close_id {
        app.close_tab(&id);
    } else if let Some(id) = switch_to {
        app.set_active_tab(&id);
    }

    // ---- right: approval bell, problems, quick open ----
    let mut rx = rect.right() - 18.0;
    {
        let r = Rect::from_center_size(pos2(rx - 13.0, cy), vec2(28.0, 28.0));
        let resp = ui.interact(r, ui.id().with("top-quick-open"), Sense::click());
        crate::ui::paint_icon_button(ui, pal, r, &resp, Icon::Search, false, &t("Search"));
        if resp.on_hover_text(format!("{}  (Ctrl+P)", t("Search"))).clicked() {
            app.search.scope = crate::app::SearchScope::All;
            app.search.focus = true;
            app.search.hide_dropdown = false;
        }
        rx -= 32.0;
    }
    let pending = app.state.pending_approvals.len();
    if pending > 0 {
        let label = format!("{pending}");
        let w = 26.0 + label.chars().count() as f32 * 7.0;
        let r = Rect::from_center_size(pos2(rx - w / 2.0, cy), vec2(w, 24.0));
        let resp = ui.interact(r, ui.id().with("top-bell"), Sense::click());
        crate::ui::accessible_button(&resp, t("Pending approvals"));
        ui.painter().rect_filled(r, CornerRadius::same(255), pal.warning_soft);
        ui.painter().rect_stroke(r, CornerRadius::same(255), Stroke::new(1.0_f32, alpha(pal.warning, 90)), egui::StrokeKind::Inside);
        icons::draw(ui.painter(), Rect::from_center_size(pos2(r.left() + 13.0, cy), vec2(13.0, 13.0)), Icon::Bell, pal.warning);
        ui.painter().text(r.center() + vec2(7.0, 0.0), Align2::CENTER_CENTER, label, FontId::proportional(11.5), pal.warning);
        if resp.on_hover_text(tv("{count} pending approval(s)", &[("count", &pending.to_string())])).clicked() {
            // The modal is always shown while pending; nothing extra to open.
        }
        rx -= w + 8.0;
    }
    let errors = app.state.problems.iter().filter(|p| p.severity == "error").count();
    let warns = app.state.problems.iter().filter(|p| p.severity == "warning").count();
    if app.state.problem_info.is_some() || app.state.problem_unavailable.is_some() {
        let label = if errors == 0 && warns == 0 { "✓ 0".to_string() } else { format!("✕ {errors}  ▲ {warns}") };
        let col = if errors > 0 {
            pal.danger
        } else if warns > 0 {
            pal.warning
        } else {
            pal.success
        };
        let w = 22.0 + label.chars().count() as f32 * 7.5;
        let r = Rect::from_center_size(pos2(rx - w / 2.0, cy), vec2(w, 24.0));
        let resp = ui.interact(r, ui.id().with("top-problems"), Sense::click());
        crate::ui::accessible_button(&resp, t("Open Problems"));
        ui.painter().rect_filled(r, CornerRadius::same(255), pal.surface);
        ui.painter().rect_stroke(r, CornerRadius::same(255), Stroke::new(1.0_f32, alpha(col, 90)), egui::StrokeKind::Inside);
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.5), col);
        if resp.on_hover_text(t("Open Problems")).clicked() {
            crate::ui::toggle_problems(app, ctx);
        }
        rx -= w + 8.0;
    }
    let _ = rx;
}

// ------------------------------------------------------------------ chat view

pub fn draw_chat(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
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
    let auto_h = composer_auto_h(ctx, rect.width(), &app.composer_text, !app.pending_images.is_empty());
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
            // in the events before it instead of silently hiding them.
            let strip = Rect::from_min_max(pos2(msgs_rect.left() + 22.0, top), pos2(msgs_rect.right() - 22.0, top + 26.0));
            let mut sui = ui.new_child(UiBuilder::new().max_rect(strip).layout(Layout::left_to_right(Align::Center)));
            sui.spacing_mut().item_spacing.x = 8.0;
            sui.label(RichText::new(format!("… {}", t("Older events omitted"))).size(11.5).color(pal.muted));
            if crate::ui::text_button(&mut sui, pal, &t("Load older events"), Btn::Soft, true).clicked() {
                app.request_older_events();
            }
            top += 30.0;
        }
        let inner = Rect::from_min_max(pos2(msgs_rect.left() + 22.0, top), pos2(msgs_rect.right() - 22.0, msgs_rect.bottom() - 4.0));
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
        let textures = &app.image_textures;
        let timeline_state = &app.state;
        let model = app.settings.model.clone();
        ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
            egui::ScrollArea::vertical().id_salt("chat-scroll").auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                ui.set_width(ui.available_width());
                draw_timeline(ui, pal_t, timeline_state, &model, textures);
            });
        });
    }
    // Queued messages strip sits between the timeline and the composer.
    if queue_h > 0.0 {
        let strip = Rect::from_min_max(
            pos2(rect.left() + 22.0, rect.bottom() - composer_h - queue_h + 2.0),
            pos2(rect.right() - 22.0, rect.bottom() - composer_h - 2.0),
        );
        draw_queue_strip(app, ui, strip);
    }
    // Drag handle on the message/composer boundary: drag up to grow the input area.
    let boundary_y = rect.bottom() - composer_h;
    let handle = Rect::from_min_max(pos2(rect.left() + 30.0, boundary_y - 4.0), pos2(rect.right() - 30.0, boundary_y + 4.0));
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
    let comp_rect = Rect::from_min_max(pos2(rect.left() + 18.0, rect.bottom() - composer_h + 6.0), pos2(rect.right() - 18.0, rect.bottom() - 12.0));
    draw_composer(app, ui, comp_rect, ctx);
    draw_popups(app, ctx);
}

// ---- composer auto-height -----------------------------------------------------------------
// Geometry mirrored from `draw_composer` + the `comp_rect` insets in `draw_chat`:
//   `comp_rect` is inset 18 px left/right (36) and 6 px top / 12 px bottom (18) from the
//   chat pane; `draw_composer` shrinks it by 10 px top/bottom (20) and reserves a 30 px
//   bottom toolbar plus a 4 px gap (34); the TextEdit adds its default 2 px top/bottom
//   margin (4). The input rect height is therefore `composer_h - 72` without thumbnails
//   and `composer_h - 130` with the 54 px strip + 4 px gap.
const COMPOSER_FONT_SIZE: f32 = 13.5; // matches the composer TextEdit font / hint size
const COMPOSER_MIN_ROWS: f32 = 2.0; // matches `.desired_rows(2)` on the composer TextEdit
const COMPOSER_CHROME_H: f32 = 76.0; // 18 (card insets) + 20 (inner shrink) + 34 (toolbar) + 4 (edit margin)
const COMPOSER_THUMBS_H: f32 = 54.0; // pending-image thumbnail strip height
const COMPOSER_THUMBS_GAP: f32 = 4.0; // gap between the thumbnail strip and the text input
const COMPOSER_TEXT_CUSHION: f32 = 4.0; // breathing room below the last text row
const COMPOSER_BASE_H: f32 = 134.0; // previous fixed default; auto height never goes below it
const COMPOSER_MIN_H: f32 = 90.0; // hard lower clamp shared with the drag handler

/// Composer height needed so `text` (wrapped at the composer's input width) and the
/// pending-image thumbnail strip fit without overlapping the bottom toolbar. `pane_w` is
/// the chat pane's width (`rect.width()` in `draw_chat`), not the inset composer card width.
/// The text is laid out with the same font and wrap width the composer TextEdit uses, so
/// the result tracks what egui actually paints. Never returns less than `COMPOSER_BASE_H`.
fn composer_auto_h(ctx: &egui::Context, pane_w: f32, text: &str, has_images: bool) -> f32 {
    let font_id = FontId::proportional(COMPOSER_FONT_SIZE);
    // Card width = pane_w - 36, input width = card width - 28 (14 px inner shrink each
    // side), and the TextEdit wraps at input width - its 4+4 px horizontal margin
    // (clamped to 24 px minimum, as the TextEdit does).
    let wrap_w = (pane_w - 36.0 - 28.0 - 8.0).max(24.0);
    let (row_h, galley_h) = ctx.fonts_mut(|f| {
        let row_h = f.row_height(&font_id);
        let galley_h = if text.is_empty() { 0.0 } else { f.layout(text.to_owned(), font_id.clone(), Color32::PLACEHOLDER, wrap_w).size().y };
        (row_h, galley_h)
    });
    // Mirrors TextEdit's `galley.size().y.max(desired_rows * row_height)`.
    let text_h = galley_h.max(row_h * COMPOSER_MIN_ROWS);
    let thumbs_h = if has_images { COMPOSER_THUMBS_H + COMPOSER_THUMBS_GAP } else { 0.0 };
    let content_h = COMPOSER_CHROME_H + thumbs_h + text_h + COMPOSER_TEXT_CUSHION;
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
    let inner = Rect::from_min_max(pos2(rect.left() + 4.0, rect.center().y - 13.0), pos2(rect.right() - 4.0, rect.center().y + 13.0));
    let mut send_now = false;
    let mut clear = false;
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
        let summary = format!("{} ({n}) · {first}{more}", t("Queued"));
        let summary = crate::ui::truncate_width(ui.painter(), &summary, FontId::proportional(11.5), (inner.width() - 150.0).max(60.0));
        ui.label(RichText::new(summary).size(11.5).color(pal.primary_ink).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if crate::ui::text_button(ui, pal, &t("Clear"), Btn::Subtle, true).clicked() {
                clear = true;
            }
            if !busy && crate::ui::text_button(ui, pal, &t("Send now"), Btn::Soft, true).clicked() {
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

fn draw_welcome(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let workspace = app.state.workspace.clone();
    let connected = app.state.connection == crate::state::Connection::Connected;
    ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Center)), |ui| {
        ui.add_space((rect.height() * 0.16).clamp(12.0, 90.0));
        // Borderless hand-written "Tea" wordmark, 60 pt ink height (~174 pt wide).
        let brand_size = icons::brand_wordmark_size(ui.painter(), 60.0);
        let (r, _) = ui.allocate_exact_size(brand_size, Sense::hover());
        icons::brand_wordmark(ui.painter(), r.center(), 60.0, pal);
        ui.add_space(10.0);
        ui.label(RichText::new(t("Tea makes work reliable.")).size(21.0).color(pal.text).strong());
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(vec2(rect.width().min(560.0), 60.0), Layout::top_down(Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(t("A local coding-agent harness with explicit gates — planner, read-before-edit ledger, approval modal, verify-on-stop and an independent verifier.")).size(12.5).color(pal.text_2)).wrap());
        });
        ui.add_space(8.0);
        let hint = if connected {
            String::new()
        } else if !workspace.is_empty() {
            t("Send a message below to start a session — or switch the composer to Task to dispatch background work.")
        } else {
            t("Open a workspace folder from the workspace button in the composer to begin.")
        };
        if !hint.is_empty() {
            ui.label(RichText::new(hint).size(12.0).color(pal.muted));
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
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(t("Configure a provider in Settings → Models & API")).size(12.0).color(pal.text),
                        );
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
        let _ = ctx;
    });
}

fn draw_timeline(ui: &mut Ui, pal: &Palette, st: &ChatState, fallback_model: &str, textures: &std::collections::HashMap<String, egui::TextureHandle>) {
    if let Some(plan) = &st.plan {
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
        ui.add_space(8.0);
    }
    for item in &st.items {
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
                                            ui.painter().add(egui::Shape::image(
                                                tex.id(),
                                                r,
                                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                                Color32::WHITE,
                                            ));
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
            Item::Assistant { seq, text, reasoning, usage, elapsed_ms, .. } => {
                draw_assistant(ui, pal, Id::new(("reasoning", *seq)), text, reasoning, false);
                if let Some(u) = usage {
                    let model = if !st.model_name.is_empty() { st.model_name.as_str() } else { fallback_model };
                    answer_stats(ui, pal, u, model, *elapsed_ms);
                }
                ui.add_space(6.0);
            }
            Item::Tool { name, args, status, preview, duration_ms, .. } => {
                draw_tool_card(ui, pal, name, args, status, preview, *duration_ms);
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
                        ui.add(egui::Label::new(RichText::new(crate::ui::truncate(detail, 220)).size(11.5).color(pal.text_2)).wrap());
                    }
                });
                ui.add_space(4.0);
            }
        }
    }
    // Streaming buffers (assistant text still arriving).
    let mut keys: Vec<&String> = st.stream.keys().collect();
    keys.sort();
    for k in keys {
        if let Some(buf) = st.stream.get(k) {
            if buf.text.is_empty() && buf.reasoning.is_empty() {
                continue;
            }
            let stream_text = if buf.text.is_empty() { String::new() } else { format!("{}▌", buf.text) };
            draw_assistant(ui, pal, Id::new(("reasoning-stream", st.turn_seq, k.as_str())), &stream_text, &buf.reasoning, true);
            ui.add_space(6.0);
        }
    }
    if st.is_busy() {
        ui.horizontal(|ui| {
            ui.spinner();
            let mut s = t("Tea is working");
            if st.step > 0 {
                s.push_str(&format!(" · {}", tv("step {n}", &[("n", &st.step.to_string())])));
            }
            s.push('…');
            ui.label(RichText::new(s).size(12.0).color(pal.text_2));
        });
        ui.add_space(6.0);
    }
    if let Some(out) = &st.outcome {
        let outcome = out.get("outcome").and_then(|v| v.as_str()).unwrap_or("");
        if !outcome.is_empty() && !st.is_busy() {
            let text = out.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let col = match outcome {
                "finished" => pal.success,
                "cancelled" => pal.muted,
                _ => pal.warning,
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new("●").size(9.0).color(col));
                ui.label(RichText::new(outcome).size(11.5).color(col).strong());
                if !text.is_empty() {
                    ui.label(RichText::new(crate::ui::truncate(text, 160)).size(11.0).color(pal.muted));
                }
            });
        }
    }
}

/// One assistant message bubble. Reasoning lives INSIDE the bubble behind a collapsible
/// "Reasoning" header: collapsed it is just a compact header (never an empty bubble), and
/// expanding it shows the full reasoning text inside the bubble above the answer.
fn draw_assistant(ui: &mut Ui, pal: &Palette, reasoning_id: Id, text: &str, reasoning: &str, streaming: bool) {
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
                    crate::ui::markdown::draw(ui, pal, text);
                } else if streaming && !has_reasoning {
                    ui.spinner();
                }
            });
        });
    });
}

/// Per-answer stats line under an assistant bubble: prompt/output tokens, cache-hit %,
/// speed (tok/s), elapsed time and the ≈ CNY cost estimate (reference pricing table).
fn answer_stats(ui: &mut Ui, pal: &Palette, usage: &Value, model: &str, elapsed_ms: u64) {
    use crate::pricing;
    let n = |k: &str| usage.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0);
    let inp = n("input_tokens");
    let cr = n("cache_read_tokens");
    let cw = n("cache_creation_tokens");
    let out = n("output_tokens");
    let prompt_tokens = inp + cr + cw;
    if prompt_tokens + out <= 0.0 {
        return;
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
    ui.horizontal(|ui| {
        ui.add_space(32.0);
        ui.add(egui::Label::new(RichText::new(bits.join(" · ")).size(11.5).color(pal.muted)).wrap());
    });
}

fn draw_tool_card(ui: &mut Ui, pal: &Palette, name: &str, args: &Value, status: &str, preview: &str, duration_ms: u64) {
    let ok = matches!(status, "ok" | "success" | "finished" | "completed");
    let running = status == "running";
    let (col, label) = if running {
        (pal.primary_ink, t("Running"))
    } else if ok {
        (pal.success, t("OK"))
    } else {
        (pal.danger, if status.is_empty() { "error".to_string() } else { status.to_string() })
    };
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_LG))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                icons::draw(ui.painter(), Rect::from_center_size(ui.cursor().left_center() + vec2(8.0, 9.0), vec2(14.0, 14.0)), Icon::Code, pal.text_2);
                ui.add_space(16.0);
                ui.label(RichText::new(name).size(12.5).color(pal.text).strong());
                crate::ui::pill(ui, pal, &label, col, alpha(col, 24), alpha(col, 60));
                if duration_ms > 0 {
                    ui.label(RichText::new(format!("{duration_ms} ms")).size(11.0).color(pal.muted));
                }
            });
            let brief = summarize_args(args);
            if !brief.is_empty() {
                ui.label(RichText::new(crate::ui::truncate(&brief, 180)).font(FontId::monospace(11.0)).color(pal.text_2));
            }
            if !preview.is_empty() {
                ui.add(egui::Label::new(RichText::new(crate::ui::truncate(preview, 1200)).font(FontId::monospace(11.0)).color(pal.text_2)).wrap());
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
    // Pending image thumbnails sit above the text input inside the composer card.
    let thumbs_h = if app.pending_images.is_empty() { 0.0 } else { 54.0 };
    let thumbs_rect = Rect::from_min_max(inner.min, pos2(inner.right(), (inner.top() + thumbs_h).min(input_bottom)));
    let input_top = if thumbs_h > 0.0 { (inner.top() + thumbs_h + 4.0).min(input_bottom) } else { inner.top() };
    let input_rect = Rect::from_min_max(pos2(inner.left(), input_top), pos2(inner.right(), input_bottom));
    let bar_top = (inner.bottom() - bottom_h).max(input_rect.bottom() + 2.0);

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
            tui.painter().circle_filled(xr.center(), 8.0, pal.surface);
            tui.painter().circle_stroke(xr.center(), 8.0, Stroke::new(1.0_f32, pal.border_strong));
            icons::draw(tui.painter(), Rect::from_center_size(xr.center(), vec2(9.0, 9.0)), Icon::Close, pal.text_2);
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

    // Bottom bar
    let bar = Rect::from_min_max(pos2(inner.left(), bar_top), pos2(inner.right(), (bar_top + bottom_h).max(inner.bottom())));
    let mut bui = ui.new_child(UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)));
    bui.spacing_mut().item_spacing.x = 6.0;

    // Mode toggle: Chat | Task
    for (mode, key) in [(ComposerMode::Chat, "Chat"), (ComposerMode::Task, "Task")] {
        let active = app.composer_mode == mode;
        let (fill, fg, _) = if active { btn_colors(pal, Btn::Soft) } else { (Color32::TRANSPARENT, pal.muted, Color32::TRANSPARENT) };
        let b = egui::Button::new(RichText::new(t(key)).size(11.5).color(fg))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(7))
            .min_size(vec2(40.0, 24.0));
        if bui.add(b).clicked() {
            app.composer_mode = mode;
            if mode == ComposerMode::Task {
                // Load the user's Items so the item picker lists every real option (not just Inbox).
                app.refresh_orch();
            }
        }
    }

    // Agent permissions chip (shield icon + active policy mode): switch the live
    // permission mode right from the composer.
    let policy_label = t(match app.active_policy_mode() {
        "read-only" => "Read only",
        "full-access" => "Full access",
        _ => "Smart authorization",
    });
    let pol_resp =
        icon_chip(&mut bui, pal, Icon::Shield, &policy_label, app.policy_popup, 110.0).on_hover_text(format!("{}: {policy_label}", t("Agent permissions")));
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
        app.ws_popup = !app.ws_popup;
        app.model_popup = false;
        app.ctx_popup = false;
        app.policy_popup = false;
        app.ws_path_input = app.state.workspace.clone();
    }
    app.ws_anchor = Some(ws_rect);

    // Task-mode item picker: Inbox (default bucket for Tasks not grouped under an Item)
    // + the user's Items. Always interactive — even with zero Items the dropdown still
    // exposes "＋ New item", so an Item can be created straight from the composer.
    if app.composer_mode == ComposerMode::Task {
        let items = app.state.orch.items.clone();
        let current = app
            .task_item_id
            .as_ref()
            .and_then(|id| items.iter().find(|i| i.get("id").and_then(|v| v.as_str()) == Some(id.as_str())))
            .and_then(|i| i.get("title").and_then(|v| v.as_str()).map(str::to_string));
        let label = current.unwrap_or_else(|| t("Inbox"));
        let mut new_item = false;
        let combo = egui::ComboBox::from_id_salt("task-item-combo")
            .selected_text(RichText::new(crate::ui::truncate(&label, 16)).size(11.5).color(pal.text_2))
            .width(120.0)
            .height(24.0)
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
            app.item_modal = Some(ItemDraft { editing_id: None, title: String::new(), goal: String::new(), brief: String::new(), project: String::new() });
            crate::ui::overlays::raise_window(ctx, "item");
        }
    }

    // Context usage ring
    let (total, window, pct) = context_usage(&app.state, &app.settings.context_window);
    let ring_rect = bui.allocate_exact_size(vec2(24.0, 24.0), Sense::click()).0;
    let ring_resp = bui.interact(ring_rect, bui.id().with("ctx-ring"), Sense::click());
    let center = ring_rect.center();
    let radius = 7.5;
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
    let ring_click = bui.interact(ring_rect, bui.id().with("ctx-ring2"), Sense::click());
    crate::ui::accessible_button(&ring_click, t("Context usage"));
    if ring_click.on_hover_text(tip).clicked() || ring_resp.clicked() {
        app.ctx_popup = !app.ctx_popup;
        app.model_popup = false;
        app.ws_popup = false;
        app.policy_popup = false;
    }
    app.ctx_anchor = Some(ring_rect);

    // Subagent chip (when subagents exist): click to open the list / live events popup.
    if !app.state.subagents.is_empty() {
        let running = app.state.subagents.iter().filter(|s| s.status == "running").count();
        let label = format!("{} {}/{}", t("Subagents"), running, app.state.subagents.len());
        let resp = crate::ui::pill(&mut bui, pal, &label, pal.violet, pal.violet_soft, alpha(pal.violet, 70));
        let resp = bui.interact(resp.rect, bui.id().with("subagent-chip"), Sense::click());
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
    if active_tasks > 0 {
        let label = format!("{} {}", t("Active tasks"), active_tasks);
        let resp = crate::ui::pill(&mut bui, pal, &label, pal.warning, pal.warning_soft, alpha(pal.warning, 70));
        let resp = bui.interact(resp.rect, bui.id().with("active-tasks-chip"), Sense::click());
        crate::ui::accessible_button(&resp, t("Show items panel"));
        let resp = resp.on_hover_text(t("Show items panel"));
        if resp.clicked() {
            crate::ui::sidebar::select_view(app, crate::app::LeftView::Items, ctx);
        }
    }

    // Right side: model button + send/stop
    bui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let show_stop = app.state.is_busy() || app.connecting;
        let queue_mode = show_stop || app.awaiting_turn_start;
        if show_stop {
            let b = egui::Button::new(RichText::new("■").size(12.0).color(pal.danger))
                .fill(pal.danger_soft)
                .stroke(Stroke::new(1.0_f32, alpha(pal.danger, 80)))
                .corner_radius(CornerRadius::same(8))
                .min_size(vec2(30.0, 24.0));
            if ui.add(b).on_hover_text(t("Stop")).clicked() {
                if app.connecting {
                    app.stop_session();
                    app.connecting = false;
                } else {
                    app.cancel_turn();
                }
            }
        }
        // Send button stays available while a turn is running so a new message can be
        // queued with the mouse (Enter queues it too).
        let has_text = !app.composer_text.trim().is_empty();
        let (fill, fg) = if has_text { (pal.primary, Color32::WHITE) } else { (pal.surface_3, pal.muted) };
        let b = egui::Button::new(RichText::new("↑").size(14.0).color(fg).strong())
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(8))
            .min_size(vec2(30.0, 24.0));
        let tip = if queue_mode { t("Queue message") } else { t("Send") };
        if ui.add(b).on_hover_text(tip).clicked() && has_text {
            let text = app.composer_text.clone();
            if app.send_prompt(text, ctx) {
                app.composer_text.clear();
            }
        }
        // Model button: provider · model
        let model_label = model_button_label(app);
        let mb = egui::Button::new(RichText::new(model_label).size(11.5).color(pal.text_2))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, Color32::TRANSPARENT))
            .corner_radius(CornerRadius::same(7))
            .min_size(vec2(0.0, 24.0));
        let mresp = ui.add(mb).on_hover_text(t("Provider, model and Base URL are set from the model button at the bottom-right of the composer."));
        if mresp.clicked() {
            app.model_popup = !app.model_popup;
            app.ws_popup = false;
            app.ctx_popup = false;
            app.policy_popup = false;
        }
        app.model_anchor = Some(mresp.rect);
    });
}

/// Compact 24px chip with a leading vector icon and a truncated label (workspace folder
/// chip and agent-permissions chip in the composer toolbar).
fn icon_chip(ui: &mut Ui, pal: &Palette, icon: Icon, label: &str, active: bool, max_text_w: f32) -> egui::Response {
    let font = FontId::proportional(11.5);
    let text = crate::ui::truncate_width(ui.painter(), label, font.clone(), max_text_w.max(30.0));
    let tw = ui.painter().layout_no_wrap(text.clone(), font.clone(), pal.text_2).size().x;
    let w = 8.0 + 13.0 + 5.0 + tw + 9.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::click());
    let hovered = resp.hovered();
    let fill = if active {
        pal.selected
    } else if hovered {
        pal.surface_2
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
    }
    if active || hovered {
        ui.painter().rect_stroke(rect, CornerRadius::same(7), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    }
    let fg = if active {
        pal.primary_ink
    } else if hovered {
        pal.text
    } else {
        pal.text_2
    };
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
            let total_w = 232.0 + POPUP_PAD;
            let x = anchor.left().min(screen.right() - total_w - 8.0).max(8.0);
            let area = egui::Area::new(egui::Id::new("policy-popup"))
                .order(egui::Order::Foreground)
                .pivot(Align2::LEFT_BOTTOM)
                .fixed_pos(pos2(x, anchor.top() - POPUP_GAP));
            let inner = area.show(ctx, |ui| {
                popup_frame(pal).show(ui, |ui| {
                    ui.set_width(232.0);
                    draw_policy_popup(app, ui);
                });
            });
            app.policy_popup_rect = Some(inner.response.rect);
        } else {
            app.policy_popup = false;
        }
    }
}

/// Agent-permission mode selector (opened from the shield chip in the composer).
fn draw_policy_popup(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    ui.label(RichText::new(t("Agent permissions")).size(11.5).color(pal.text).strong());
    ui.add_space(4.0);
    let current = app.active_policy_mode().to_string();
    let mut pick: Option<&'static str> = None;
    for (mode, label) in [("workspace-write", "Smart authorization"), ("read-only", "Read only"), ("full-access", "Full access")] {
        let active = current == mode;
        // Selected rows are conveyed by the filled highlight bar alone; no leading
        // checkbox/checkmark glyph (the user found it ugly and it rendered as tofu).
        let resp = ui.add(
            egui::Button::new(RichText::new(t(label)).size(12.0).color(if active { pal.primary_ink } else { pal.text }))
                .fill(if active { pal.selected } else { Color32::TRANSPARENT })
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(7))
                .min_size(vec2(ui.available_width(), 28.0)),
        );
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
    if let Some(id) = app.settings.provider.strip_prefix("profile:").map(str::to_string) {
        if let Some(p) = app.profiles.iter().find(|p| p.id == id).cloned() {
            ui.label(RichText::new(format!("{}: {}", t("Endpoint"), p.base_url)).size(11.0).color(pal.muted));
            ui.label(
                RichText::new(format!("API Key: {}", if p.has_key { format!("{} ({})", t("saved"), p.key_hint) } else { t("No API key saved") }))
                    .size(11.0)
                    .color(pal.muted),
            );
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
    ui.horizontal(|ui| {
        if connected {
            let apply = crate::ui::text_button(ui, pal, &t("Apply to this session"), Btn::Soft, !busy && sid.is_some());
            if apply.on_hover_text(t("Switch models inside a conversation: the sidecar restarts with the same session resumed.")).clicked() {
                if let Some(sid) = sid {
                    app.model_popup = false;
                    app.start_session(Some(sid), ctx);
                }
            }
        }
        if crate::ui::text_button(ui, pal, &t("New chat"), Btn::Ghost, !busy).clicked() {
            app.new_chat();
            app.model_popup = false;
        }
    });
    ui.add_space(2.0);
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
                app.model_popup = false;
                app.settings_open = false;
                app.dialog = Some(crate::app::Dialog::SessionDefaults);
                crate::ui::overlays::raise_window(ctx, "dialog-session");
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
        ui.label(RichText::new(crate::ui::truncate(&app.state.workspace, 52)).font(FontId::monospace(10.5)).color(pal.muted));
    }
    ui.add_space(2.0);
    let mut submit = false;
    ui.horizontal(|ui| {
        let open_label = t("Open");
        let w = (ui.available_width() - crate::ui::button_width(ui, &open_label) - ui.spacing().item_spacing.x - crate::ui::FIELD_PAD_X).max(40.0);
        let resp = crate::ui::text_field(ui, pal, &mut app.ws_path_input, &t("Workspace folder path"), w, true);
        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            submit = true;
        }
        if crate::ui::text_button(ui, pal, &open_label, Btn::Primary, true).clicked() {
            submit = true;
        }
    });
    if submit {
        let p = app.ws_path_input.clone();
        app.open_workspace(&p, ctx);
        app.ws_popup = false;
    }
    ui.add_space(4.0);
    if crate::ui::text_button(ui, pal, &t("Choose folder…"), Btn::Soft, true).clicked() {
        app.pick_workspace_folder();
    }
    let recent = app.settings.recent_workspaces.clone();
    if !recent.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(t("Recent workspaces")).size(11.0).color(pal.muted).strong());
        for r in recent {
            let active = r == app.state.workspace;
            let name = r.replace('\\', "/").rsplit('/').next().unwrap_or(&r).to_string();
            let label_raw = format!("{name}    {r}");
            let label = crate::ui::truncate_width(ui.painter(), &label_raw, FontId::proportional(11.5), (ui.available_width() - 16.0).max(40.0));
            if ui
                .add(
                    egui::Button::new(RichText::new(label).size(11.5).color(if active { pal.primary_ink } else { pal.text }))
                        .fill(if active { pal.selected } else { Color32::TRANSPARENT })
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(vec2(ui.available_width(), 22.0)),
                )
                .clicked()
            {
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
        ui.label(RichText::new(crate::ui::truncate(&model, 48)).font(FontId::monospace(10.5)).color(pal.muted));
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
    egui::ScrollArea::vertical().id_salt("subagent-list").max_height(300.0).show(ui, |ui| {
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
                            let task_show =
                                crate::ui::truncate_width(ui.painter(), &s.task, FontId::proportional(12.0), (ui.available_width() - 96.0).max(60.0));
                            ui.add(egui::Label::new(RichText::new(task_show).size(12.0).color(pal.text).strong()).selectable(false));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                crate::ui::pill(ui, pal, &t(&s.status), col, bg, alpha(col, 60));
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
}
