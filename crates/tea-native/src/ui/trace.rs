//! Agent Trace ("调用追踪") viewer: an independent OS window (eframe immediate viewport,
//! separate from the DAP debug window) for inspecting what each agent sent to the model,
//! what it thought, how it answered and which tools it called.
//!
//! Three columns: the session list (Tea `trace.jsonl`, legacy events, Claude Code
//! transcripts, Codex rollouts and captured proxy records), the record list of the selected
//! session (keyword search via `tea_trace::search` and role filter chips) and a read-only,
//! selectable/copyable detail pane with the full request (model, params, system prompt,
//! messages, tools), thinking + signature, response, tool calls, tool results, finish
//! reason, usage and diagnostic note.

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, ScrollArea, Sense, Stroke, Ui, UiBuilder};
use tea_trace::{TraceRecord, TraceSource};

use crate::app::NativeApp;
use crate::i18n::{t, tv};
use crate::theme::Palette;
use crate::trace_service::TraceSessionSummary;
use crate::ui::Btn;

/// Default inner size of the independent Agent Trace window.
const WINDOW_W: f32 = 1040.0;
const WINDOW_H: f32 = 700.0;
/// Minimum inner size of the independent Agent Trace window.
const MIN_W: f32 = 720.0;
const MIN_H: f32 = 480.0;

/// Dedicated viewport id of the Agent Trace OS window (separate from settings / debug).
pub(crate) fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("tea-trace-window")
}

/// Draw the independent Agent Trace window while `trace_window_open` is set. Embedded
/// backends (headless tests / no native viewports) get an in-window floating fallback.
pub fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    if !app.trace_window_open {
        app.trace_session_rects.clear();
        app.trace_record_rects.clear();
        app.trace_role_rects.clear();
        return;
    }
    let title = format!("Tea — {}", t("Agent Trace"));
    let builder =
        egui::ViewportBuilder::default().with_title(title).with_inner_size([WINDOW_W, WINDOW_H]).with_min_inner_size([MIN_W, MIN_H]).with_resizable(true);
    let id = viewport_id();
    crate::ui::with_viewport_label_selection(ctx, id, || {
        ctx.show_viewport_immediate(id, builder, |ctx, class| {
            if class == egui::ViewportClass::Embedded {
                draw_embedded(app, ctx);
                return;
            }
            if ctx.input(|i| i.viewport().close_requested()) {
                app.trace_window_open = false;
            }
            draw_window(app, ctx);
        });
    });
}

fn draw_embedded(app: &mut NativeApp, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let w = (screen.width() - 40.0).clamp(360.0, WINDOW_W).min((screen.width() - 16.0).max(240.0));
    let h = (screen.height() - 40.0).clamp(280.0, WINDOW_H).min((screen.height() - 16.0).max(200.0));
    let pos = pos2((screen.center().x - w / 2.0).round(), (screen.center().y - h / 2.0).round());
    let area = egui::Area::new(egui::Id::new("trace-window-sheet")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.canvas)
            .stroke(Stroke::new(1.0_f32, pal.border_strong))
            .corner_radius(CornerRadius::same(crate::ui::R_LG))
            .inner_margin(Margin::same(0))
            .shadow(egui::Shadow { offset: [0, 10], blur: 32, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(w);
                ui.set_min_height(h);
                ui.set_max_height(h);
                draw_view(app, ui, ctx);
            });
    });
    app.window_rects.insert("trace".to_string(), area.response.rect);
    crate::selection::finish_frame(ctx);
}

fn draw_window(app: &mut NativeApp, ctx: &egui::Context) {
    let pal = app.theme.palette();
    egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.canvas).inner_margin(Margin::same(0))).show(ctx, |ui| {
        draw_view(app, ui, ctx);
    });
    crate::selection::finish_frame(ctx);
    let rect = ctx.input(|i| i.viewport().outer_rect).unwrap_or_else(|| ctx.content_rect());
    app.window_rects.insert("trace".to_string(), rect);
}

fn draw_view(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let full = ui.available_rect_before_wrap();
    ui.painter().rect_filled(full, 0.0, pal.canvas);
    let content = full.shrink2(vec2(10.0, 8.0));
    ui.scope_builder(UiBuilder::new().max_rect(content).layout(Layout::top_down(Align::Min)), |ui| {
        ui.set_width(content.width());
        ui.set_max_height(content.height());
        toolbar(app, ui, pal);
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);
        let top = ui.cursor().min.y;
        let body = Rect::from_min_max(pos2(content.left(), top), content.max);
        if body.width() < 60.0 || body.height() < 40.0 {
            return;
        }
        let session_w = (body.width() * 0.22).clamp(170.0, 260.0).min(body.width() * 0.35);
        let record_w = (body.width() * 0.27).clamp(200.0, 320.0).min((body.width() - session_w - 2.0).max(0.0) * 0.55);
        let sessions_rect = Rect::from_min_size(body.min, vec2(session_w, body.height()));
        let records_rect = Rect::from_min_size(pos2(sessions_rect.right() + 1.0, body.top()), vec2(record_w, body.height()));
        let detail_rect = Rect::from_min_max(pos2(records_rect.right() + 1.0, body.top()), body.max);
        ui.painter().rect_filled(sessions_rect, CornerRadius::same(crate::ui::R_MD), pal.surface_2);
        ui.painter().rect_filled(records_rect, CornerRadius::same(crate::ui::R_MD), pal.surface_2);
        ui.painter().rect_filled(detail_rect, CornerRadius::same(crate::ui::R_MD), pal.surface);
        ui.scope_builder(UiBuilder::new().max_rect(sessions_rect.shrink2(vec2(8.0, 8.0))).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_width(ui.available_width());
            ui.set_max_height(ui.available_height());
            draw_sessions(app, ui);
        });
        app.normalize_trace_selection();
        let filtered = app.filtered_trace_records();
        ui.scope_builder(UiBuilder::new().max_rect(records_rect.shrink2(vec2(8.0, 8.0))).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_width(ui.available_width());
            ui.set_max_height(ui.available_height());
            draw_records(app, ui, pal, &filtered);
        });
        ui.scope_builder(UiBuilder::new().max_rect(detail_rect.shrink2(vec2(10.0, 8.0))).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_width(ui.available_width());
            ui.set_max_height(ui.available_height());
            draw_detail_pane(app, ui, ctx, pal, &filtered);
        });
    });
}

fn toolbar(app: &mut NativeApp, ui: &mut Ui, pal: &Palette) {
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(RichText::new(t("Agent Trace")).size(17.0).color(pal.text).strong()).selectable(false));
        ui.add_space(8.0);
        if crate::ui::text_button(ui, pal, &t("Refresh"), Btn::Soft, true).clicked() {
            app.reload_trace_sessions();
        }
        ui.add_space(8.0);
        let clear_label = t("Clear");
        let clear_w = if app.trace_query.is_empty() { 0.0 } else { crate::ui::button_width(ui, &clear_label) + ui.spacing().item_spacing.x };
        ui.add(egui::Label::new(RichText::new(t("Search")).size(12.0).color(pal.text_2)).selectable(false));
        let search_w = (ui.available_width() - clear_w - 8.0).clamp(140.0, 360.0);
        crate::ui::text_field(ui, pal, &mut app.trace_query, &t("Search trace records…"), search_w, false);
        if !app.trace_query.is_empty() && crate::ui::text_button(ui, pal, &clear_label, Btn::Ghost, true).clicked() {
            app.trace_query.clear();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if crate::ui::text_button(ui, pal, &t("Close"), Btn::Ghost, true).clicked() {
                app.trace_window_open = false;
            }
        });
    });
}

fn paint_badge(painter: &egui::Painter, top_left: egui::Pos2, label: &str, fg: Color32, bg: Color32, pal: &Palette) -> f32 {
    let font = FontId::proportional(10.5);
    let text_w = painter.layout_no_wrap(label.to_string(), font.clone(), fg).size().x;
    let rect = Rect::from_min_size(top_left, vec2(text_w + 12.0, 16.0));
    painter.rect_filled(rect, CornerRadius::same(4), bg);
    painter.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    painter.text(rect.center(), Align2::CENTER_CENTER, label, font, fg);
    rect.width()
}

fn session_badge(summary: &TraceSessionSummary, pal: &Palette) -> (String, Color32, Color32) {
    if summary.id.starts_with(crate::trace_service::CAPTURED_SESSION_PREFIX) {
        (t("Captured"), pal.violet, pal.violet_soft)
    } else {
        match summary.source {
            TraceSource::Tea => ("Tea".to_string(), pal.primary_ink, pal.primary_soft),
            TraceSource::Claude => ("Claude Code".to_string(), pal.warning, pal.warning_soft),
            TraceSource::Codex => ("Codex".to_string(), pal.success, pal.success_soft),
            TraceSource::Acp => ("ACP".to_string(), pal.text_2, pal.surface_3),
        }
    }
}

fn empty_state(ui: &mut Ui, pal: &Palette, key: &str) {
    ui.add_space(10.0);
    ui.add(egui::Label::new(RichText::new(t(key)).size(11.5).color(pal.muted)).wrap());
}

fn draw_sessions(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    let mut rects: Vec<(String, egui::Rect)> = Vec::new();
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(RichText::new(t("Sessions")).size(12.0).color(pal.text).strong()).selectable(false));
        ui.add(egui::Label::new(RichText::new(format!("{}", app.trace_sessions.len())).size(10.5).color(pal.muted)).selectable(false));
    });
    ui.add_space(4.0);
    let sessions = &app.trace_sessions;
    if sessions.is_empty() {
        app.trace_session_rects = rects;
        empty_state(ui, pal, "No trace sessions found.");
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                RichText::new(t("Tea sessions, Claude Code transcripts, Codex rollouts and captured proxy records appear here.")).size(11.0).color(pal.muted),
            )
            .wrap(),
        );
        return;
    }
    let selected = app.trace_selected_session.clone();
    let mut pick: Option<String> = None;
    let h = ui.available_height().max(40.0);
    crate::ui::solid_scroll_style(ui);
    ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("trace-sessions-scroll").max_height(h).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for summary in sessions {
            let is_selected = selected.as_deref() == Some(summary.id.as_str());
            let w = ui.available_width();
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 58.0), Sense::click());
            rects.push((summary.id.clone(), rect));
            let fill = crate::ui::row_fill(pal, &resp, is_selected);
            if fill != Color32::TRANSPARENT {
                ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), fill);
            }
            crate::ui::accessible_button(&resp, format!("{} {}", summary.label, summary.id));
            crate::ui::hand_cursor(ui, &resp);
            if resp.clicked() {
                pick = Some(summary.id.clone());
            }
            let (badge, fg, bg) = session_badge(summary, pal);
            let badge_w = paint_badge(ui.painter(), pos2(rect.left() + 8.0, rect.top() + 7.0), &badge, fg, bg, pal);
            let label_max = (rect.width() - 16.0 - badge_w - 6.0).max(20.0);
            let label = crate::ui::truncate_width(ui.painter(), &summary.label, FontId::proportional(12.0), label_max);
            ui.painter().text(
                pos2(rect.left() + 8.0 + badge_w + 6.0, rect.top() + 15.0),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(12.0),
                if is_selected { pal.primary_ink } else { pal.text },
            );
            let id_text = crate::ui::truncate_width(ui.painter(), &summary.id, FontId::monospace(10.5), (rect.width() - 16.0).max(20.0));
            ui.painter().text(pos2(rect.left() + 8.0, rect.top() + 32.0), Align2::LEFT_CENTER, id_text, FontId::monospace(10.5), pal.muted);
            let count = tv("{count} records", &[("count", &summary.record_count.to_string())]);
            ui.painter().text(pos2(rect.left() + 8.0, rect.top() + 47.0), Align2::LEFT_CENTER, count, FontId::proportional(10.5), pal.text_2);
            ui.add_space(2.0);
        }
    });
    app.trace_session_rects = rects;
    if let Some(id) = pick {
        app.load_trace_session(&id);
    }
}

fn role_keys(records: &[TraceRecord]) -> Vec<String> {
    let mut roles: Vec<String> = Vec::new();
    for record in records {
        let key = record.role_key();
        if !roles.iter().any(|role| role == key) {
            roles.push(key.to_string());
        }
    }
    roles
}

fn role_chip(ui: &mut Ui, pal: &Palette, label: &str, active: bool) -> egui::Response {
    let font = FontId::proportional(11.5);
    let text_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::PLACEHOLDER).size().x;
    let w = 14.0 + text_w + 14.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::click());
    crate::ui::accessible_button(&resp, format!("{label}{}", if active { " ✓" } else { "" }));
    let pressed = resp.is_pointer_button_down_on();
    let hovered = resp.hovered();
    let fill = if pressed {
        pal.primary_soft_2
    } else if active {
        pal.selected
    } else if hovered {
        pal.surface_3
    } else {
        pal.surface_2
    };
    ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), fill);
    let stroke = if active || pressed {
        Stroke::new(1.0_f32, pal.primary_ink)
    } else if hovered {
        Stroke::new(1.0_f32, pal.border_strong)
    } else {
        Stroke::new(1.0_f32, pal.border)
    };
    ui.painter().rect_stroke(rect, CornerRadius::same(crate::ui::R_SM), stroke, egui::StrokeKind::Inside);
    let fg = if active || pressed { pal.primary_ink } else { pal.text_2 };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, font, fg);
    if hovered || pressed {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

struct RecordRow {
    index: usize,
    seq: u64,
    role: String,
    time: String,
    preview: String,
    hits: Vec<(String, String)>,
}

impl RecordRow {
    fn new(index: usize, record: &TraceRecord, query: &str) -> Self {
        let hits = if query.is_empty() {
            Vec::new()
        } else {
            tea_trace::search(std::slice::from_ref(record), query).into_iter().map(|hit| (hit.field, hit.snippet)).collect()
        };
        Self { index, seq: record.seq, role: record.role_key().to_string(), time: format_time_short(record.ts_ms), preview: preview_text(record), hits }
    }
}

#[derive(Default)]
pub(crate) struct TraceViewState {
    pub(crate) filter_cache: Option<TraceFilterCache>,
    pub(crate) rows: TraceRowsCache,
    pub(crate) detail: TraceDetailCache,
}

#[derive(Default)]
pub(crate) struct TraceFilterCache {
    pub(crate) key: (u64, String, String),
    pub(crate) indices: Vec<usize>,
}

#[derive(Default)]
pub(crate) struct TraceRowsCache {
    key: Option<(u64, String, String)>,
    roles: Vec<String>,
    rows: Vec<RecordRow>,
    /// Prefix sums of row strides: `offsets.len() == rows.len() + 1`.
    offsets: Vec<f32>,
}

#[derive(Default)]
pub(crate) struct TraceDetailCache {
    key: Option<(u64, usize, String)>,
    params: String,
    messages: String,
    tools: String,
    tool_args: Vec<String>,
    hits: Vec<(String, String)>,
}

fn row_stride(row: &RecordRow) -> f32 {
    40.0 + 15.0 * row.hits.len().min(2) as f32 + 2.0
}

fn preview_text(record: &TraceRecord) -> String {
    let raw = record
        .user_input
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .or_else(|| record.response.as_ref().map(|response| response.text.as_str()).filter(|text| !text.trim().is_empty()))
        .or_else(|| record.response.as_ref().and_then(|response| response.reasoning.as_deref()).filter(|text| !text.trim().is_empty()))
        .unwrap_or("");
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        if let Some(response) = &record.response {
            if let Some(call) = response.tool_calls.first() {
                return format!("→ {}", call.name);
            }
        }
        return "—".to_string();
    }
    crate::ui::truncate(&collapsed, 240)
}

fn draw_records(app: &mut NativeApp, ui: &mut Ui, pal: &Palette, filtered: &[usize]) {
    let mut role_rects: Vec<(String, egui::Rect)> = Vec::new();
    let mut record_rects: Vec<(usize, egui::Rect)> = Vec::new();
    if app.trace_selected_session.is_none() {
        app.trace_role_rects = role_rects;
        app.trace_record_rects = record_rects;
        empty_state(ui, pal, "Select a session to inspect its trace records.");
        return;
    }
    if app.trace_records.is_empty() {
        app.trace_role_rects = role_rects;
        app.trace_record_rects = record_rects;
        empty_state(ui, pal, "This session has no trace records.");
        return;
    }
    let total = app.trace_records.len();
    let query = app.trace_query.trim().to_string();
    let key = (app.trace_records_version, query.clone(), app.trace_role_filter.clone());
    // Cache the derived roles, row previews and search hits once per (records, query,
    // role filter); steady-state repaints reuse them instead of re-searching + re-collapsing
    // every record's text on every frame.
    if app.trace_view.rows.key.as_ref() != Some(&key) {
        let roles = role_keys(&app.trace_records);
        let mut rows: Vec<RecordRow> = Vec::with_capacity(filtered.len());
        for &index in filtered {
            if let Some(record) = app.trace_records.get(index) {
                rows.push(RecordRow::new(index, record, &query));
            }
        }
        let mut offsets: Vec<f32> = Vec::with_capacity(rows.len() + 1);
        offsets.push(0.0);
        let mut y = 0.0f32;
        for row in &rows {
            y += row_stride(row);
            offsets.push(y);
        }
        app.trace_view.rows = TraceRowsCache { key: Some(key), roles, rows, offsets };
    }
    let cache = &app.trace_view.rows;
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(RichText::new(t("Records")).size(12.0).color(pal.text).strong()).selectable(false));
        ui.add(egui::Label::new(RichText::new(format!("{}/{}", filtered.len(), total)).size(10.5).color(pal.muted)).selectable(false));
    });
    ui.add_space(4.0);
    let current_role = app.trace_role_filter.clone();
    let mut pick_role: Option<String> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        let all_label = t("All roles");
        let resp = role_chip(ui, pal, &all_label, current_role.is_empty());
        role_rects.push((String::new(), resp.rect));
        if resp.clicked() && !current_role.is_empty() {
            pick_role = Some(String::new());
        }
        for role in &cache.roles {
            let active = current_role == *role;
            let label = crate::ui::truncate(role, 28);
            let resp = role_chip(ui, pal, &label, active);
            role_rects.push((role.clone(), resp.rect));
            if resp.clicked() && !active {
                pick_role = Some(role.clone());
            }
        }
    });
    ui.add_space(4.0);
    let mut pick_record: Option<usize> = None;
    if cache.rows.is_empty() {
        empty_state(ui, pal, "No records match the current search and role filter.");
    } else {
        let selected = app.trace_selected_record;
        let h = ui.available_height().max(40.0);
        let total_h = cache.offsets.last().copied().unwrap_or(0.0);
        crate::ui::solid_scroll_style(ui);
        ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("trace-records-scroll").max_height(h).auto_shrink([false, false]).show_viewport(
            ui,
            |ui, viewport| {
                let width = ui.available_width();
                let content_left = ui.max_rect().left();
                let content_top = ui.max_rect().top();
                ui.allocate_space(vec2(width, total_h));
                let n = cache.rows.len();
                let first = cache.offsets.partition_point(|&off| off <= viewport.min.y).saturating_sub(1).min(n);
                let last = cache.offsets.partition_point(|&off| off < viewport.max.y).min(n);
                for r in first..last {
                    let row = &cache.rows[r];
                    let y = content_top + cache.offsets[r];
                    let row_h = cache.offsets[r + 1] - cache.offsets[r] - 2.0;
                    let rect = Rect::from_min_size(pos2(content_left, y), vec2(width.max(1.0), row_h));
                    let resp = ui.allocate_rect(rect, Sense::click());
                    record_rects.push((row.index, rect));
                    let is_selected = selected == Some(row.index);
                    let fill = crate::ui::row_fill(pal, &resp, is_selected);
                    if fill != Color32::TRANSPARENT {
                        ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), fill);
                    }
                    crate::ui::accessible_button(&resp, format!("#{} {}", row.seq, row.role));
                    crate::ui::hand_cursor(ui, &resp);
                    if resp.clicked() {
                        pick_record = Some(row.index);
                    }
                    let seq_text = format!("#{}", row.seq);
                    let seq_font = FontId::monospace(11.0);
                    let seq_w = ui.painter().layout_no_wrap(seq_text.clone(), seq_font.clone(), pal.primary_ink).size().x;
                    ui.painter().text(pos2(rect.left() + 8.0, rect.top() + 12.0), Align2::LEFT_CENTER, seq_text, seq_font, pal.primary_ink);
                    let badge_x = rect.left() + 8.0 + seq_w + 6.0;
                    let time_font = FontId::monospace(10.0);
                    let time_w = ui.painter().layout_no_wrap(row.time.clone(), time_font.clone(), pal.muted).size().x;
                    let badge_max = (rect.right() - 8.0 - time_w - 6.0 - badge_x).max(20.0);
                    let role_label = crate::ui::truncate_width(ui.painter(), &row.role, FontId::proportional(10.5), badge_max);
                    paint_badge(ui.painter(), pos2(badge_x, rect.top() + 4.0), &role_label, pal.text_2, pal.surface_3, pal);
                    ui.painter().text(pos2(rect.right() - 8.0, rect.top() + 12.0), Align2::RIGHT_CENTER, &row.time, time_font, pal.muted);
                    let preview = crate::ui::truncate_width(ui.painter(), &row.preview, FontId::proportional(11.5), (rect.width() - 16.0).max(20.0));
                    ui.painter().text(pos2(rect.left() + 8.0, rect.top() + 27.0), Align2::LEFT_CENTER, preview, FontId::proportional(11.5), pal.text);
                    for (i, (field, snippet)) in row.hits.iter().take(2).enumerate() {
                        let full = format!("{field}: {snippet}");
                        let line = crate::ui::truncate_width(ui.painter(), &full, FontId::proportional(10.5), (rect.width() - 16.0).max(20.0));
                        ui.painter().text(
                            pos2(rect.left() + 8.0, rect.top() + 43.0 + 15.0 * i as f32),
                            Align2::LEFT_CENTER,
                            line,
                            FontId::proportional(10.5),
                            pal.primary_ink,
                        );
                    }
                }
            },
        );
    }
    app.trace_role_rects = role_rects;
    app.trace_record_rects = record_rects;
    if let Some(role) = pick_role {
        app.set_trace_role_filter(&role);
    }
    if let Some(index) = pick_record {
        app.select_trace_record(index);
    }
}

fn source_name(source: TraceSource) -> &'static str {
    match source {
        TraceSource::Tea => "Tea",
        TraceSource::Claude => "Claude Code",
        TraceSource::Codex => "Codex",
        TraceSource::Acp => "ACP",
    }
}

fn timestamp(ts_ms: u64) -> Option<time::OffsetDateTime> {
    let secs = i64::try_from(ts_ms / 1000).ok()?;
    time::OffsetDateTime::from_unix_timestamp(secs).ok()
}

fn format_time_short(ts_ms: u64) -> String {
    let Some(dt) = timestamp(ts_ms) else { return String::new() };
    format!("{:02}:{:02}:{:02}Z", dt.hour(), dt.minute(), dt.second())
}

fn format_time_full(ts_ms: u64) -> String {
    let Some(dt) = timestamp(ts_ms) else { return String::new() };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC", dt.year(), u8::from(dt.month()), dt.day(), dt.hour(), dt.minute(), dt.second())
}

fn pretty<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn selectable_text(ui: &mut Ui, pal: &Palette, text: &str, mono: bool, present: bool) {
    let color = if present { pal.text } else { pal.muted };
    let rich = if mono { RichText::new(text).font(FontId::monospace(11.5)).color(color) } else { RichText::new(text).size(12.0).color(color) };
    ui.add(egui::Label::new(rich).selectable(true).wrap());
}

fn detail_heading(ui: &mut Ui, pal: &Palette, ctx: &egui::Context, title: &str, copy: Option<&str>) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(RichText::new(title).size(12.0).color(pal.text).strong()).selectable(false));
        if let Some(text) = copy.filter(|text| !text.is_empty()) {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if crate::ui::text_button(ui, pal, &t("Copy"), Btn::Ghost, true).clicked() {
                    ctx.copy_text(text.to_string());
                }
            });
        }
    });
}

fn text_section(ui: &mut Ui, pal: &Palette, ctx: &egui::Context, title_key: &str, value: Option<&str>, mono: bool) {
    let value = value.filter(|text| !text.trim().is_empty());
    detail_heading(ui, pal, ctx, &t(title_key), value);
    selectable_text(ui, pal, value.unwrap_or("—"), mono, value.is_some());
}

fn draw_detail_pane(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, pal: &Palette, filtered: &[usize]) {
    if app.trace_selected_session.is_none() {
        empty_state(ui, pal, "Select a session to inspect its trace records.");
        return;
    }
    if app.trace_records.is_empty() {
        empty_state(ui, pal, "This session has no trace records.");
        return;
    }
    if filtered.is_empty() {
        empty_state(ui, pal, "No records match the current search and role filter.");
        return;
    }
    let Some(index) = app.trace_selected_record.filter(|index| *index < app.trace_records.len()) else {
        empty_state(ui, pal, "Select a record to inspect its full content.");
        return;
    };
    let query = app.trace_query.trim().to_string();
    let key = (app.trace_records_version, index, query.clone());
    // Pretty-printing the full request (messages/tools) can be hundreds of KB; do it once
    // per selected record + query instead of on every repaint.
    if app.trace_view.detail.key.as_ref() != Some(&key) {
        let record = &app.trace_records[index];
        let (params, messages, tools, tool_args, hits) = {
            let params = record.request.as_ref().map(|request| pretty(&request.params)).unwrap_or_default();
            let messages = record.request.as_ref().map(|request| pretty(&request.messages)).unwrap_or_default();
            let tools = record.request.as_ref().map(|request| pretty(&request.tools)).unwrap_or_default();
            let tool_args = record
                .response
                .as_ref()
                .map(|response| response.tool_calls.iter().map(|call| pretty(&call.arguments)).collect())
                .unwrap_or_default();
            let hits = if query.is_empty() {
                Vec::new()
            } else {
                tea_trace::search(std::slice::from_ref(record), &query).into_iter().map(|hit| (hit.field, hit.snippet)).collect()
            };
            (params, messages, tools, tool_args, hits)
        };
        app.trace_view.detail = TraceDetailCache { key: Some(key), params, messages, tools, tool_args, hits };
    }
    let record = &app.trace_records[index];
    let detail = &app.trace_view.detail;
    let response = record.response.as_ref();

    ui.horizontal_wrapped(|ui| {
        ui.add(egui::Label::new(RichText::new(format!("#{}", record.seq)).font(FontId::monospace(14.0)).color(pal.text).strong()).selectable(false));
        crate::ui::pill(ui, pal, record.role_key(), pal.primary_ink, pal.primary_soft, pal.primary_soft_2);
        crate::ui::pill(ui, pal, source_name(record.source), pal.text_2, pal.surface_2, pal.border);
        let time = format_time_full(record.ts_ms);
        if !time.is_empty() {
            ui.add(egui::Label::new(RichText::new(time).font(FontId::monospace(10.5)).color(pal.muted)).selectable(false));
        }
    });
    crate::ui::solid_scroll_style(ui);
    let h = ui.available_height().max(40.0);
    ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt(("trace-detail-scroll", index)).max_height(h).auto_shrink([false, false]).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());

            if !query.is_empty() {
                detail_heading(ui, pal, ctx, &t("Search hits"), None);
                if detail.hits.is_empty() {
                    selectable_text(ui, pal, "—", false, false);
                } else {
                    let joined = detail.hits.iter().map(|(field, snippet)| format!("{field}: {snippet}")).collect::<Vec<_>>().join("\n");
                    selectable_text(ui, pal, &joined, false, true);
                }
            }

            text_section(ui, pal, ctx, "User input", record.user_input.as_deref(), false);

            detail_heading(ui, pal, ctx, &t("Request"), None);
            if let Some(request) = &record.request {
                ui.add_space(2.0);
                let model = if request.model.trim().is_empty() { "—" } else { request.model.as_str() };
                ui.add(egui::Label::new(RichText::new(format!("{}: {}", t("Model"), model)).size(11.5).color(pal.text)).selectable(true).wrap());
                let params_has_value = !request.params.is_null();
                detail_heading(ui, pal, ctx, &t("Parameters"), params_has_value.then_some(detail.params.as_str()));
                selectable_text(ui, pal, if params_has_value { &detail.params } else { "—" }, true, params_has_value);
                let has_system = !request.system.trim().is_empty();
                detail_heading(ui, pal, ctx, &t("System prompt"), has_system.then_some(request.system.as_str()));
                selectable_text(ui, pal, if has_system { &request.system } else { "—" }, false, has_system);
            } else {
                selectable_text(ui, pal, "—", false, false);
            }

            let reasoning = response.and_then(|response| response.reasoning.as_deref()).filter(|text| !text.trim().is_empty());
            detail_heading(ui, pal, ctx, &t("Thinking"), reasoning);
            selectable_text(ui, pal, reasoning.unwrap_or("—"), false, reasoning.is_some());
            let signature = response.and_then(|response| response.reasoning_signature.as_deref()).filter(|text| !text.trim().is_empty());
            let signature_line = format!("{}: {}", t("Signature"), signature.unwrap_or("—"));
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(RichText::new(signature_line).font(FontId::monospace(11.0)).color(if signature.is_some() { pal.text_2 } else { pal.muted }))
                    .selectable(true)
                    .wrap(),
            );

            let answer = response.map(|response| response.text.as_str()).filter(|text| !text.trim().is_empty());
            text_section(ui, pal, ctx, "Response", answer, false);

            detail_heading(ui, pal, ctx, &t("Tool calls"), None);
            match response.map(|response| response.tool_calls.as_slice()).filter(|calls| !calls.is_empty()) {
                Some(calls) => {
                    for (call_index, call) in calls.iter().enumerate() {
                        ui.add_space(3.0);
                        let name_line = if call.id.trim().is_empty() { call.name.clone() } else { format!("{} · {}", call.name, call.id) };
                        ui.add(egui::Label::new(RichText::new(name_line).size(12.0).color(pal.text).strong()).selectable(true).wrap());
                        let args = detail.tool_args.get(call_index).map(String::as_str).unwrap_or("null");
                        let has_args = !args.trim().is_empty();
                        selectable_text(ui, pal, if has_args { args } else { "—" }, true, has_args);
                    }
                }
                None => selectable_text(ui, pal, "—", false, false),
            }

            detail_heading(ui, pal, ctx, &t("Tool results"), None);
            if record.tool_results.is_empty() {
                selectable_text(ui, pal, "—", false, false);
            } else {
                for result in &record.tool_results {
                    ui.add_space(3.0);
                    ui.horizontal_wrapped(|ui| {
                        let name = result.name.as_deref().filter(|name| !name.trim().is_empty()).unwrap_or("—");
                        let line = if result.call_id.trim().is_empty() { name.to_string() } else { format!("{name} · {}", result.call_id) };
                        ui.add(egui::Label::new(RichText::new(line).size(12.0).color(pal.text).strong()).selectable(true).wrap());
                        if result.is_error {
                            crate::ui::pill(ui, pal, &t("Error"), pal.danger, pal.danger_soft, pal.border);
                        }
                    });
                    let has_output = !result.output.trim().is_empty();
                    selectable_text(ui, pal, if has_output { &result.output } else { "—" }, true, has_output);
                }
            }

            ui.add_space(10.0);
            let finish_reason = response.and_then(|response| response.finish_reason.as_deref()).filter(|text| !text.trim().is_empty());
            ui.add(
                egui::Label::new(RichText::new(format!("{}: {}", t("Finish reason"), finish_reason.unwrap_or("—"))).size(12.0).color(pal.text))
                    .selectable(true)
                    .wrap(),
            );
            let usage = response.and_then(|response| response.usage);
            detail_heading(ui, pal, ctx, &t("Usage"), None);
            let usage_text = match usage {
                Some(usage) => format!(
                    "input_tokens: {} · output_tokens: {} · cache_read_tokens: {} · cache_write_tokens: {}",
                    usage.input_tokens, usage.output_tokens, usage.cache_read_tokens, usage.cache_write_tokens
                ),
                None => "—".to_string(),
            };
            selectable_text(ui, pal, &usage_text, true, usage.is_some());

            if let Some(request) = &record.request {
                let has_messages = !request.messages.is_empty();
                detail_heading(ui, pal, ctx, &t("Messages"), has_messages.then_some(detail.messages.as_str()));
                selectable_text(ui, pal, if has_messages { &detail.messages } else { "—" }, true, has_messages);
                let has_tools = !request.tools.is_empty();
                detail_heading(ui, pal, ctx, &t("Tools"), has_tools.then_some(detail.tools.as_str()));
                selectable_text(ui, pal, if has_tools { &detail.tools } else { "—" }, true, has_tools);
            }

            text_section(ui, pal, ctx, "Note", record.note.as_deref(), false);
            ui.add_space(8.0);
        },
    );
}
