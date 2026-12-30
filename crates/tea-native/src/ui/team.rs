//! Shared Team board UI (crate `tea-team`).
//!
//! One component renders the board in both placements selected in
//! Settings → Agent & session → Team view:
//! - `activity_bar` (default): the Team view is its own activity-rail icon
//!   (`LeftView::Team`); [`draw_sidebar`] fills the sidebar and [`draw_main`] the main
//!   column.
//! - `agents_tab`: the Agents view adds an "Agents | Team" tab strip to its sidebar and
//!   main column; selecting the Team tab renders the same [`draw_sidebar`] / [`draw_main`]
//!   bodies.
//!
//! Mutations go through `NativeApp::team_act` (worker thread → `tea_team::tools::call_tool`
//! as the `user` actor → re-snapshot); `NativeApp::refresh_team` reloads the projection.

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, Sense, Stroke, Ui, UiBuilder};
use serde_json::{json, Value};
use tea_team::{BoardState, Member, MemberStatus, Task, TaskStatus, USER_MEMBER};

use crate::app::NativeApp;
use crate::i18n::t;
use crate::theme::Palette;
use crate::ui::{self, Btn};

/// Height of the "Agents | Team" tab strip drawn at the top of the main column when the
/// Team view is placed inside the Agents view (`agents_tab` placement).
pub const MAIN_TABS_H: f32 = 36.0;

/// Task sections in board order; `Cancelled` is only shown when it has tasks.
const TASK_SECTIONS: [TaskStatus; 6] =
    [TaskStatus::Todo, TaskStatus::InProgress, TaskStatus::Blocked, TaskStatus::Review, TaskStatus::Done, TaskStatus::Cancelled];

// ------------------------------------------------------------------ small helpers

fn member_display_name(m: &Member) -> String {
    let name = m.name.trim();
    if name.is_empty() {
        m.member_id.clone()
    } else {
        name.to_string()
    }
}

fn member_color(pal: &Palette, status: MemberStatus) -> Color32 {
    match status {
        MemberStatus::Idle => pal.success,
        MemberStatus::Working => pal.warning,
        MemberStatus::WaitingApproval => pal.warning,
        MemberStatus::Blocked => pal.danger,
        MemberStatus::Offline => pal.muted,
    }
}

fn member_status_label(status: MemberStatus) -> String {
    match status {
        MemberStatus::Idle => t("Idle"),
        MemberStatus::Working => t("Working"),
        MemberStatus::WaitingApproval => t("Waiting for approval"),
        MemberStatus::Blocked => t("Blocked"),
        MemberStatus::Offline => t("Offline"),
    }
}

fn member_status_style(pal: &Palette, status: MemberStatus) -> (Color32, Color32, Color32) {
    match status {
        MemberStatus::Idle => (pal.success, pal.success_soft, pal.success),
        MemberStatus::Working | MemberStatus::WaitingApproval => (pal.warning, pal.warning_soft, pal.warning),
        MemberStatus::Blocked => (pal.danger, pal.danger_soft, pal.danger),
        MemberStatus::Offline => (pal.muted, pal.surface_2, pal.border),
    }
}

fn task_status_label(status: TaskStatus) -> String {
    match status {
        TaskStatus::Todo => t("Todo"),
        TaskStatus::InProgress => t("In progress"),
        TaskStatus::Blocked => t("Blocked"),
        TaskStatus::Review => t("Review"),
        TaskStatus::Done => t("Done"),
        TaskStatus::Cancelled => t("Cancelled"),
    }
}

fn task_status_color(pal: &Palette, status: TaskStatus) -> Color32 {
    match status {
        TaskStatus::Todo => pal.muted,
        TaskStatus::InProgress => pal.primary,
        TaskStatus::Blocked => pal.danger,
        TaskStatus::Review => pal.violet,
        TaskStatus::Done => pal.success,
        TaskStatus::Cancelled => pal.muted,
    }
}

fn task_status_style(pal: &Palette, status: TaskStatus) -> (Color32, Color32, Color32) {
    match status {
        TaskStatus::Todo => (pal.text_2, pal.surface_2, pal.border),
        TaskStatus::InProgress => (pal.primary_ink, pal.primary_soft, pal.primary),
        TaskStatus::Blocked => (pal.danger, pal.danger_soft, pal.danger),
        TaskStatus::Review => (pal.violet, pal.violet_soft, pal.violet),
        TaskStatus::Done => (pal.success, pal.success_soft, pal.success),
        TaskStatus::Cancelled => (pal.muted, pal.surface_2, pal.border),
    }
}

fn priority_label(priority: &str) -> String {
    match priority.trim() {
        "high" => t("High"),
        "low" => t("Low"),
        _ => t("Normal"),
    }
}

fn priority_style(pal: &Palette, priority: &str) -> (Color32, Color32) {
    match priority.trim() {
        "high" => (pal.warning, pal.warning_soft),
        "low" => (pal.muted, pal.surface_2),
        _ => (pal.text_2, pal.surface_2),
    }
}

fn priority_rank(priority: &str) -> u8 {
    match priority.trim() {
        "high" => 0,
        "low" => 2,
        _ => 1,
    }
}

fn task_number(id: &str) -> u64 {
    id.strip_prefix("T-").and_then(|s| s.parse::<u64>().ok()).unwrap_or(u64::MAX)
}

/// Tasks in one status section, highest priority first, then by task number.
fn tasks_in_status(state: &BoardState, status: TaskStatus) -> Vec<Task> {
    let mut tasks: Vec<Task> = state.tasks.values().filter(|task| task.status == status).cloned().collect();
    tasks.sort_by(|a, b| {
        priority_rank(&a.priority).cmp(&priority_rank(&b.priority)).then_with(|| task_number(&a.id).cmp(&task_number(&b.id))).then_with(|| a.id.cmp(&b.id))
    });
    tasks
}

fn kv(ui: &mut Ui, pal: &Palette, key: &str, value: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.add(egui::Label::new(RichText::new(format!("{key}:")).size(11.5).color(pal.muted)).selectable(false));
        ui.add(egui::Label::new(RichText::new(value).size(11.5).color(pal.text)).selectable(false).wrap());
    });
}

/// Rounded surface card with an inner vertical scroll area, used by the task / member
/// detail panels and the new-task form.
fn detail_card(ui: &mut Ui, pal: &Palette, rect: Rect, id: impl std::hash::Hash, add: impl FnOnce(&mut Ui)) {
    ui.painter().rect_filled(rect, CornerRadius::same(12), pal.surface);
    ui.painter().rect_stroke(rect, CornerRadius::same(12), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    let inner = rect.shrink2(vec2(12.0, 10.0));
    if inner.width() < 60.0 || inner.height() < 40.0 {
        return;
    }
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Min)), |ui| {
        ui.set_width(inner.width());
        ui.set_max_height(inner.height());
        egui::ScrollArea::vertical()
            .scroll_source(crate::ui::wheel_scroll())
            .id_salt(("team-detail", id))
            .max_height(inner.height())
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                add(ui);
            });
    });
}

// ------------------------------------------------------------------ Agents | Team tabs

/// The "Agents | Team" tab buttons for the `agents_tab` placement. Drawn by the sidebar
/// header (inside the shared sidebar) and by the main-column tab strip.
pub fn draw_tabs(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
    for (is_team, label_key) in [(false, "Agents"), (true, "Team")] {
        let active = app.team_tab == is_team;
        let label = t(label_key);
        let resp = ui::text_button(ui, pal, &label, if active { Btn::Soft } else { Btn::Ghost }, true);
        ui::accessible_button(&resp, format!("{label} tab{}", if active { " (selected)" } else { "" }));
        if resp.clicked() && !active {
            app.set_team_tab(is_team, ctx);
        }
    }
}

// ------------------------------------------------------------------ sidebar

/// Team sidebar: New task button, member list with unread badges, compact inbox with
/// Mark read, and the message compose row (target selector + text + Send).
pub fn draw_sidebar(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let state = app.team.loaded.clone();

    // ---- New task button (toggles the inline form in the main column) ----
    let new_active = app.team.new_task_open;
    let (new_rect, new_resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    {
        let hovered = new_resp.hovered();
        let fill = if hovered || new_active { pal.primary_soft_2 } else { pal.primary_soft };
        ui.painter().rect_filled(new_rect, CornerRadius::same(8), fill);
        ui.painter().rect_stroke(new_rect, CornerRadius::same(8), Stroke::new(1.0_f32, pal.primary), egui::StrokeKind::Inside);
        let color = pal.primary_ink;
        let icon_rect = Rect::from_center_size(pos2(new_rect.left() + 18.0, new_rect.center().y), vec2(14.0, 14.0));
        crate::icons::draw(ui.painter(), icon_rect, crate::icons::Icon::Plus, color);
        ui.painter().text(pos2(icon_rect.right() + 8.0, new_rect.center().y), Align2::LEFT_CENTER, t("New task"), FontId::proportional(12.5), color);
    }
    ui::accessible_button(&new_resp, format!("{} {}", t("New task"), if new_active { "(open)" } else { "" }));
    if new_resp.clicked() {
        app.team.new_task_open = !new_active;
        if app.team.new_task_open {
            app.team.selected_task = None;
            app.team.selected_member = None;
        }
    }
    ui.add_space(8.0);

    // Reserve room for the pinned message compose at the bottom.
    let avail_h = ui.available_height().max(120.0);
    let reserve = 116.0_f32;
    let list_h = (avail_h - reserve).max(110.0);
    let members: Vec<Member> = state.as_ref().map(|s| s.members.values().cloned().collect()).unwrap_or_default();

    egui::ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("team-sidebar-scroll").max_height(list_h).auto_shrink([false, false]).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            // ---- Members section ----
            ui.label(RichText::new(format!("{} · {}", t("Members"), members.len())).size(11.5).color(pal.muted).strong());
            ui.add_space(2.0);
            if state.is_none() {
                if app.team.loading {
                    ui.label(RichText::new(t("Loading")).size(11.5).color(pal.muted));
                }
            } else if members.is_empty() {
                ui.label(RichText::new(t("No team members yet.")).size(11.5).color(pal.muted));
            }
            for member in &members {
                draw_member_row(app, ui, pal, member);
            }
            if let Some(st) = state.as_ref() {
                draw_inbox(app, ui, ctx, pal, st);
            }
        },
    );

    // ---- Message compose (pinned at the bottom of the sidebar) ----
    ui.add_space(6.0);
    ui.separator();
    draw_message_compose(app, ui, ctx, pal, &members);
}

fn draw_member_row(app: &mut NativeApp, ui: &mut Ui, pal: &Palette, m: &Member) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    let selected = app.team.selected_member.as_deref() == Some(m.member_id.as_str()) && app.team.selected_task.is_none();
    let hovered = resp.hovered();
    let bg = if selected {
        pal.selected
    } else if hovered {
        pal.surface_2
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect.shrink2(vec2(0.0, 2.0)), CornerRadius::same(8), bg);
    }
    if selected {
        ui.painter().rect_stroke(rect.shrink2(vec2(0.0, 2.0)), CornerRadius::same(8), Stroke::new(1.0_f32, pal.primary), egui::StrokeKind::Inside);
    }
    // line 1: status dot + display name + unread badge
    let dot = pos2(rect.left() + 10.0, rect.top() + 17.0);
    ui.painter().circle_filled(dot, 3.5, member_color(pal, m.status));
    let unread = app.team.unread_from(&m.member_id);
    let mut badge_w = 0.0_f32;
    if unread > 0 {
        let text = unread.to_string();
        let tw = ui.painter().layout_no_wrap(text.clone(), FontId::proportional(10.0), Color32::WHITE).size().x;
        let bw = (tw + 10.0).max(16.0);
        let br = Rect::from_min_size(pos2(rect.right() - bw - 6.0, rect.top() + 8.0), vec2(bw, 16.0));
        ui.painter().rect_filled(br, CornerRadius::same(8), pal.primary);
        ui.painter().text(br.center(), Align2::CENTER_CENTER, text, FontId::proportional(10.0), Color32::WHITE);
        badge_w = bw + 8.0;
    }
    let name = ui::truncate_width(ui.painter(), &member_display_name(m), FontId::proportional(12.5), (rect.width() - 30.0 - badge_w).max(30.0));
    ui.painter().text(pos2(rect.left() + 20.0, rect.top() + 17.0), Align2::LEFT_CENTER, name, FontId::proportional(12.5), pal.text);
    // line 2: vendor tag + status / preview (current task or context summary, ~40 chars)
    let vendor = m.vendor.trim();
    let vendor = if vendor.is_empty() { "—" } else { vendor };
    let vfont = FontId::proportional(10.0);
    let vw = (ui.painter().layout_no_wrap(vendor.to_string(), vfont.clone(), pal.primary_ink).size().x + 10.0).clamp(20.0, (rect.width() * 0.45).max(20.0));
    let vr = Rect::from_min_size(pos2(rect.left() + 8.0, rect.top() + 30.0), vec2(vw, 16.0));
    ui.painter().rect_filled(vr, CornerRadius::same(5), pal.primary_soft);
    let vendor_show = ui::truncate_width(ui.painter(), vendor, vfont.clone(), (vw - 6.0).max(8.0));
    ui.painter().text(vr.center(), Align2::CENTER_CENTER, vendor_show, vfont, pal.primary_ink);
    let preview =
        m.current_task.as_deref().map(str::trim).filter(|s| !s.is_empty()).or_else(|| m.context_summary.as_deref().map(str::trim).filter(|s| !s.is_empty()));
    let status_text = member_status_label(m.status);
    let meta = match preview {
        Some(p) => format!("{status_text} · {}", ui::truncate(p, 40)),
        None => status_text,
    };
    let meta_left = vr.right() + 6.0;
    let meta_max = (rect.right() - 6.0 - meta_left).max(20.0);
    let meta_show = ui::truncate_width(ui.painter(), &meta, FontId::proportional(11.0), meta_max);
    ui.painter().text(pos2(meta_left, rect.top() + 38.0), Align2::LEFT_CENTER, meta_show, FontId::proportional(11.0), pal.text_2);

    ui::accessible_button(&resp, format!("{} · {} · {}", member_display_name(m), m.vendor, m.status.as_str()));
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        app.team.selected_member = Some(m.member_id.clone());
        app.team.selected_task = None;
        app.team.new_task_open = false;
        app.team.message_to = m.member_id.clone();
    }
}

fn draw_inbox(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, pal: &Palette, state: &BoardState) {
    ui.add_space(10.0);
    ui.separator();
    let unread = app.team.user_unread();
    let cursor = app.team.user_cursor();
    let title = if unread > 0 { format!("{} · {} {}", t("Inbox"), unread, t("unread")) } else { t("Inbox") };
    let mut toggle = false;
    let mut mark = false;
    ui.horizontal(|ui| {
        let arrow = if app.team.inbox_open { crate::icons::Icon::ChevronDown } else { crate::icons::Icon::ChevronRight };
        ui::icon_slot(ui, arrow, pal.text_2, vec2(14.0, 24.0), 11.0);
        if ui::text_button(ui, pal, &title, Btn::Subtle, true).clicked() {
            toggle = true;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui::text_button(ui, pal, &t("Mark read"), Btn::Ghost, state.last_seq > cursor).clicked() {
                mark = true;
            }
        });
    });
    if toggle {
        app.team.inbox_open = !app.team.inbox_open;
    }
    if mark {
        app.team_act(ctx, "team_read", json!({ "last_seq": state.last_seq }));
    }
    if !app.team.inbox_open {
        return;
    }
    if state.messages.is_empty() {
        ui.label(RichText::new(t("No messages yet.")).size(11.0).color(pal.muted));
        return;
    }
    for m in state.messages.iter().rev().take(8) {
        let to = m.to.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("all");
        let unread_msg = m.seq > cursor && m.from != USER_MEMBER && (m.to.is_none() || m.to.as_deref() == Some(USER_MEMBER));
        let text = format!("{} → {}: {}", m.from, to, ui::truncate(&m.text, 48));
        let max_w = (ui.available_width() - 4.0).max(40.0);
        let line = ui::truncate_width(ui.painter(), &text, FontId::proportional(11.0), max_w);
        let col = if unread_msg { pal.text } else { pal.text_2 };
        let resp = ui.add(egui::Label::new(RichText::new(line).size(11.0).color(col)).selectable(false).wrap());
        resp.on_hover_text(format!("{} · {}", m.id, m.ts));
        ui.add_space(2.0);
    }
}

fn draw_message_compose(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, pal: &Palette, members: &[Member]) {
    let raw_to = app.team.message_to.trim().to_string();
    let cur_to = if raw_to == "*" { String::new() } else { raw_to };
    let selected_text = if cur_to.is_empty() { format!("* ({})", t("Everyone")) } else { cur_to.clone() };
    let mut next_to: Option<String> = None;
    egui::ComboBox::from_id_salt("team-msg-to")
        .selected_text(RichText::new(selected_text).size(11.5).color(pal.text))
        .width((ui.available_width() - 4.0).clamp(120.0, 300.0))
        .show_ui(ui, |ui| {
            if ui.selectable_label(cur_to.is_empty(), format!("* ({})", t("Everyone"))).clicked() {
                next_to = Some(String::new());
            }
            for m in members {
                let id = m.member_id.clone();
                let label = format!("{} ({})", member_display_name(m), m.member_id);
                if ui.selectable_label(cur_to == id, label).clicked() {
                    next_to = Some(id);
                }
            }
        });
    if let Some(to) = next_to {
        app.team.message_to = to;
    }
    ui.add_space(4.0);
    let send_label = t("Send");
    let send_w = ui::button_width(ui, &send_label);
    let input_w = (ui.available_width() - send_w - 8.0).max(60.0);
    let mut send = false;
    ui.horizontal(|ui| {
        let resp = ui::text_field(ui, pal, &mut app.team.message_draft, &t("Write a message…"), input_w, false);
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let can_send = !app.team.message_draft.trim().is_empty();
        if ui::text_button(ui, pal, &send_label, Btn::Primary, can_send).clicked() || (enter && can_send) {
            send = true;
        }
    });
    if send {
        let text = app.team.message_draft.trim().to_string();
        if !text.is_empty() {
            let to = app.team.message_to.trim().trim_start_matches('*').trim().to_string();
            let mut args = json!({ "text": text, "kind": "note" });
            if !to.is_empty() {
                args["to"] = json!(to);
            }
            app.team.message_draft.clear();
            app.team_act(ctx, "team_message_send", args);
        }
    }
}

// ------------------------------------------------------------------ main column

/// Team main column: the task board (grouped by status), the task detail panel, the
/// member detail card or the inline new-task form.
pub fn draw_main(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.painter().rect_filled(rect, 0.0, pal.canvas);
    let inner = rect.shrink2(vec2(18.0, 14.0));
    if inner.width() < 120.0 || inner.height() < 100.0 {
        return;
    }
    let state = app.team.loaded.clone();

    // ---- header: title + counts + refresh / New task ----
    let header_h = 42.0;
    let header = Rect::from_min_size(inner.min, vec2(inner.width(), header_h));
    ui.painter().text(pos2(header.left(), header.top() + 9.0), Align2::LEFT_CENTER, t("Team"), FontId::proportional(15.5), pal.text);
    let sub = match state.as_ref() {
        Some(s) => format!("{}: {} · {}: {}", t("Tasks"), s.tasks.len(), t("Members"), s.members.len()),
        None if app.team.loading => t("Loading"),
        None => String::new(),
    };
    if !sub.is_empty() {
        let sub = ui::truncate_width(ui.painter(), &sub, FontId::proportional(11.0), header.width() - 170.0);
        ui.painter().text(pos2(header.left(), header.top() + 29.0), Align2::LEFT_CENTER, sub, FontId::proportional(11.0), pal.muted);
    }
    let mut toggle_new = false;
    let mut refresh = false;
    ui.scope_builder(UiBuilder::new().max_rect(header).layout(Layout::right_to_left(Align::Center)), |ui| {
        let active = app.team.new_task_open;
        if ui::text_button(ui, pal, &t("New task"), if active { Btn::Soft } else { Btn::Primary }, true).clicked() {
            toggle_new = true;
        }
        if ui::icon_button(ui, pal, crate::icons::Icon::Refresh, 28.0, false, t("Refresh")).clicked() {
            refresh = true;
        }
    });
    if toggle_new {
        app.team.new_task_open = !app.team.new_task_open;
        if app.team.new_task_open {
            app.team.selected_task = None;
            app.team.selected_member = None;
        }
    }
    if refresh {
        app.refresh_team(ctx);
    }

    // ---- error banner ----
    let mut top = header.bottom() + 6.0;
    if let Some(err) = app.team.error.clone() {
        let banner = Rect::from_min_size(pos2(inner.left(), top), vec2(inner.width(), 30.0));
        ui.painter().rect_filled(banner, CornerRadius::same(8), pal.danger_soft);
        ui.painter().rect_stroke(banner, CornerRadius::same(8), Stroke::new(1.0_f32, pal.danger), egui::StrokeKind::Inside);
        let text = ui::truncate_width(ui.painter(), &err, FontId::proportional(11.5), (banner.width() - 20.0).max(40.0));
        ui.painter().text(pos2(banner.left() + 10.0, banner.center().y), Align2::LEFT_CENTER, text, FontId::proportional(11.5), pal.danger);
        let resp = ui.interact(banner, egui::Id::new("team-error-banner"), Sense::hover());
        resp.on_hover_text(err);
        top = banner.bottom() + 8.0;
    }
    let content = Rect::from_min_max(pos2(inner.left(), top), inner.max);
    if content.height() < 40.0 {
        return;
    }

    if app.team.new_task_open {
        draw_new_task_form(app, ui, content, ctx);
        return;
    }
    let Some(state) = state else {
        if app.team.loading {
            ui.scope_builder(UiBuilder::new().max_rect(content).layout(Layout::top_down(Align::Min)), |ui| {
                ui.label(RichText::new(t("Loading")).size(12.0).color(pal.muted));
            });
        }
        return;
    };
    if app.team.selected_task.is_none() {
        if let Some(member_id) = app.team.selected_member.clone() {
            draw_member_detail(app, ui, content, ctx, &state, &member_id);
            return;
        }
    }
    if let Some(task_id) = app.team.selected_task.clone() {
        let detail_w = (content.width() * 0.42).clamp(300.0, 400.0);
        if content.width() >= 700.0 {
            let board_rect = Rect::from_min_max(content.min, pos2(content.right() - detail_w - 14.0, content.bottom()));
            let detail_rect = Rect::from_min_max(pos2(content.right() - detail_w, content.top()), content.max);
            draw_board(app, ui, board_rect, ctx, &state);
            let sep_x = detail_rect.left() - 7.0;
            ui.painter().rect_filled(Rect::from_min_max(pos2(sep_x, content.top()), pos2(sep_x + 1.0, content.bottom())), 0.0, pal.border);
            draw_task_detail(app, ui, detail_rect, ctx, &state, &task_id);
        } else {
            draw_task_detail(app, ui, content, ctx, &state, &task_id);
        }
        return;
    }
    draw_board(app, ui, content, ctx, &state);
}

fn draw_board(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context, state: &BoardState) {
    let pal = app.theme.palette();
    let _ = ctx;
    ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)), |ui| {
        ui.set_width(rect.width());
        ui.set_max_height(rect.height());
        if state.tasks.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(t("No tasks yet — create one")).size(13.0).color(pal.text_2).strong());
                ui.add_space(8.0);
                if ui::text_button(ui, pal, &t("New task"), Btn::Primary, true).clicked() {
                    app.team.new_task_open = true;
                    app.team.selected_task = None;
                    app.team.selected_member = None;
                }
            });
            return;
        }
        egui::ScrollArea::vertical()
            .scroll_source(crate::ui::wheel_scroll())
            .id_salt("team-board-scroll")
            .max_height(rect.height())
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add_space(2.0);
                for status in TASK_SECTIONS {
                    let tasks = tasks_in_status(state, status);
                    if status == TaskStatus::Cancelled && tasks.is_empty() {
                        continue;
                    }
                    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
                    ui.painter().circle_filled(pos2(head.left() + 6.0, head.center().y), 3.6, task_status_color(pal, status));
                    ui.painter().text(
                        pos2(head.left() + 16.0, head.center().y),
                        Align2::LEFT_CENTER,
                        task_status_label(status),
                        FontId::proportional(12.5),
                        pal.text,
                    );
                    ui.painter().text(
                        pos2(head.right() - 2.0, head.center().y),
                        Align2::RIGHT_CENTER,
                        format!("({})", tasks.len()),
                        FontId::proportional(11.0),
                        pal.muted,
                    );
                    if tasks.is_empty() {
                        let (empty, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                        ui.painter().text(pos2(empty.left() + 16.0, empty.center().y), Align2::LEFT_CENTER, "—", FontId::proportional(11.0), pal.muted);
                    }
                    for task in &tasks {
                        draw_task_card(app, ui, pal, task);
                    }
                    ui.add_space(8.0);
                }
            });
    });
}

fn draw_task_card(app: &mut NativeApp, ui: &mut Ui, pal: &Palette, task: &Task) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::click());
    let selected = app.team.selected_task.as_deref() == Some(task.id.as_str());
    let hovered = resp.hovered();
    let bg = if selected {
        pal.selected
    } else if hovered {
        pal.surface_2
    } else {
        pal.surface
    };
    ui.painter().rect_filled(rect.shrink2(vec2(0.0, 2.0)), CornerRadius::same(9), bg);
    let stroke = if selected { Stroke::new(1.0_f32, pal.primary) } else { Stroke::new(1.0_f32, pal.border) };
    ui.painter().rect_stroke(rect.shrink2(vec2(0.0, 2.0)), CornerRadius::same(9), stroke, egui::StrokeKind::Inside);
    let top = rect.top() + 2.0;

    // line 1: id + title + priority tag
    let id_font = FontId::monospace(10.5);
    let id_w = ui.painter().layout_no_wrap(task.id.clone(), id_font.clone(), pal.muted).size().x;
    ui.painter().text(pos2(rect.left() + 10.0, top + 17.0), Align2::LEFT_CENTER, &task.id, id_font, pal.muted);
    let (p_fg, p_bg) = priority_style(pal, &task.priority);
    let p_text = priority_label(&task.priority);
    let p_w = ui.painter().layout_no_wrap(p_text.clone(), FontId::proportional(10.0), p_fg).size().x + 12.0;
    let p_rect = Rect::from_min_size(pos2(rect.right() - p_w - 8.0, top + 8.0), vec2(p_w, 17.0));
    ui.painter().rect_filled(p_rect, CornerRadius::same(8), p_bg);
    ui.painter().text(p_rect.center(), Align2::CENTER_CENTER, p_text, FontId::proportional(10.0), p_fg);
    let title_left = rect.left() + 10.0 + id_w + 8.0;
    let title_max = (p_rect.left() - 8.0 - title_left).max(30.0);
    let title = ui::truncate_width(ui.painter(), &task.title, FontId::proportional(12.5), title_max);
    ui.painter().text(pos2(title_left, top + 17.0), Align2::LEFT_CENTER, title, FontId::proportional(12.5), pal.text);

    // line 2: owner + tags ... comment count
    let owner_label = match task.owner.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(owner) => format!("{}: {}", t("Owner"), owner),
        None => t("Unassigned"),
    };
    let mut meta = owner_label;
    if !task.tags.is_empty() {
        let tags: Vec<String> = task.tags.iter().map(|tag| format!("#{tag}")).collect();
        meta.push_str(" · ");
        meta.push_str(&ui::truncate(&tags.join(" "), 36));
    }
    let comments_text = format!("{}: {}", t("Comments"), task.comments.len());
    let cw = ui.painter().layout_no_wrap(comments_text.clone(), FontId::proportional(10.5), pal.muted).size().x;
    ui.painter().text(pos2(rect.right() - 10.0, top + 38.0), Align2::RIGHT_CENTER, comments_text, FontId::proportional(10.5), pal.muted);
    let meta_max = (rect.right() - 10.0 - cw - 8.0 - (rect.left() + 10.0)).max(30.0);
    let meta_show = ui::truncate_width(ui.painter(), &meta, FontId::proportional(11.0), meta_max);
    ui.painter().text(pos2(rect.left() + 10.0, top + 38.0), Align2::LEFT_CENTER, meta_show, FontId::proportional(11.0), pal.text_2);

    ui::accessible_button(&resp, format!("{} {} · {}", task.id, task.title, task_status_label(task.status)));
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        app.team.selected_task = Some(task.id.clone());
        app.team.selected_member = None;
        app.team.new_task_open = false;
    }
}

fn draw_task_detail(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context, state: &BoardState, task_id: &str) {
    let pal = app.theme.palette();
    let Some(task) = state.tasks.get(task_id).cloned() else {
        let mut back = false;
        detail_card(ui, pal, rect, "task-missing", |ui| {
            if ui::text_button(ui, pal, &t("Back"), Btn::Ghost, true).clicked() {
                back = true;
            }
            ui.label(RichText::new(t("Task not found")).size(12.5).color(pal.text_2));
        });
        if back {
            app.team.selected_task = None;
        }
        return;
    };
    let _ = ctx;
    let mut back = false;
    let mut update: Option<Value> = None;
    let mut clear_result = false;
    let mut submit_comment = false;
    let task_for_card = task.clone();
    detail_card(ui, pal, rect, ("task", task.id.clone()), |ui| {
        let task = &task_for_card;
        // ---- top row: Back + status pill + revision ----
        ui.horizontal(|ui| {
            if ui::text_button(ui, pal, &t("Back"), Btn::Ghost, true).clicked() {
                back = true;
            }
            let (fg, bg, border) = task_status_style(pal, task.status);
            ui::pill(ui, pal, &task_status_label(task.status), fg, bg, border);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{} {}", t("Revision"), task.rev)).size(10.5).color(pal.muted));
            });
        });
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(&task.title).size(15.0).color(pal.text).strong()).wrap());
        ui.add_space(2.0);
        ui.label(RichText::new(format!("{} · {}: {}", task.id, t("Created by"), task.created_by)).size(10.5).color(pal.muted));
        ui.add_space(8.0);

        // ---- meta ----
        let owner = task.owner.clone().unwrap_or_else(|| t("Unassigned"));
        kv(ui, pal, &t("Owner"), &owner);
        kv(ui, pal, &t("Priority"), &priority_label(&task.priority));
        if !task.deps.is_empty() {
            kv(ui, pal, &t("Deps"), &task.deps.join(", "));
        }
        if !task.files.is_empty() {
            kv(ui, pal, &t("Files"), &task.files.join(", "));
        }
        if !task.tags.is_empty() {
            let tags: Vec<String> = task.tags.iter().map(|tag| format!("#{tag}")).collect();
            kv(ui, pal, &t("Tags"), &tags.join(" "));
        }
        if let Some(result) = task.result.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            kv(ui, pal, &t("Result"), result);
        }
        ui.add_space(8.0);
        ui.label(RichText::new(t("Description")).size(11.5).color(pal.text_2).strong());
        if task.description.trim().is_empty() {
            ui.label(RichText::new("—").size(12.0).color(pal.muted));
        } else {
            ui.add(egui::Label::new(RichText::new(&task.description).size(12.0).color(pal.text)).wrap());
        }
        ui.add_space(10.0);

        // ---- actions (optimistic rev carried from the snapshot) ----
        let terminal = matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled);
        let rev = task.rev;
        let make = |extra: Value| -> Value {
            let mut obj = json!({ "id": task.id, "rev": rev });
            if let (Some(dst), Some(src)) = (obj.as_object_mut(), extra.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
            obj
        };
        if !terminal {
            ui.label(RichText::new(t("Result (optional)")).size(11.0).color(pal.text_2));
            ui::text_field(ui, pal, &mut app.team.result_draft, &t("Result (optional)"), ui.available_width().clamp(80.0, 360.0), false);
            ui.add_space(6.0);
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            if !terminal {
                // Claim only unowned tasks; Release only the user's own claim.
                if task.owner.is_none() {
                    if ui::text_button(ui, pal, &t("Claim"), Btn::Soft, true).clicked() {
                        update = Some(make(json!({ "claim": true })));
                    }
                } else if task.owner.as_deref() == Some(USER_MEMBER) && ui::text_button(ui, pal, &t("Release"), Btn::Ghost, true).clicked() {
                    update = Some(make(json!({ "release": true })));
                }
                match task.status {
                    TaskStatus::Todo => {
                        if ui::text_button(ui, pal, &t("Start"), Btn::Primary, true).clicked() {
                            update = Some(make(json!({ "status": "in_progress" })));
                        }
                        if ui::text_button(ui, pal, &t("Block"), Btn::Ghost, true).clicked() {
                            update = Some(make(json!({ "status": "blocked" })));
                        }
                    }
                    TaskStatus::InProgress => {
                        if ui::text_button(ui, pal, &t("Block"), Btn::Ghost, true).clicked() {
                            update = Some(make(json!({ "status": "blocked" })));
                        }
                        if ui::text_button(ui, pal, &t("Review"), Btn::Soft, true).clicked() {
                            update = Some(make(json!({ "status": "review" })));
                        }
                    }
                    TaskStatus::Blocked | TaskStatus::Review => {
                        if ui::text_button(ui, pal, &t("Start"), Btn::Primary, true).clicked() {
                            update = Some(make(json!({ "status": "in_progress" })));
                        }
                    }
                    TaskStatus::Done | TaskStatus::Cancelled => {}
                }
                if matches!(task.status, TaskStatus::Todo | TaskStatus::InProgress | TaskStatus::Blocked | TaskStatus::Review)
                    && ui::text_button(ui, pal, &t("Complete"), Btn::Primary, true).clicked()
                {
                    let mut args = make(json!({ "status": "done" }));
                    let result = app.team.result_draft.trim().to_string();
                    if !result.is_empty() {
                        args["result"] = json!(result);
                    }
                    update = Some(args);
                    clear_result = true;
                }
                if ui::text_button(ui, pal, &t("Cancel"), Btn::DangerGhost, true).clicked() {
                    update = Some(make(json!({ "status": "cancelled" })));
                }
            } else if ui::text_button(ui, pal, &t("Reopen"), Btn::Soft, true).clicked() {
                update = Some(make(json!({ "status": "todo" })));
            }
        });
        ui.add_space(12.0);

        // ---- comments ----
        ui.label(RichText::new(format!("{} · {}", t("Comments"), task.comments.len())).size(11.5).color(pal.text_2).strong());
        ui.add_space(2.0);
        if task.comments.is_empty() {
            ui.label(RichText::new(t("No comments yet.")).size(11.5).color(pal.muted));
        } else {
            for comment in &task.comments {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.add(egui::Label::new(RichText::new(format!("{}:", comment.actor)).size(11.5).color(pal.primary_ink).strong()).selectable(false));
                    ui.add(egui::Label::new(RichText::new(&comment.text).size(11.5).color(pal.text)).wrap());
                });
                if !comment.ts.is_empty() {
                    ui.label(RichText::new(&comment.ts).size(9.5).color(pal.muted));
                }
                ui.add_space(4.0);
            }
        }
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::multiline(&mut app.team.comment_draft)
                .hint_text(RichText::new(t("Add a comment…")).size(12.0).color(pal.placeholder))
                .desired_width(ui.available_width())
                .desired_rows(2)
                .font(FontId::proportional(12.0))
                .text_color(pal.text)
                .margin(Margin::symmetric(8, 5)),
        );
        ui.add_space(6.0);
        let can_comment = !app.team.comment_draft.trim().is_empty();
        if ui::text_button(ui, pal, &t("Add comment"), Btn::Primary, can_comment).clicked() && can_comment {
            submit_comment = true;
        }
    });
    if back {
        app.team.selected_task = None;
        return;
    }
    if let Some(args) = update {
        if clear_result {
            app.team.result_draft.clear();
        }
        app.team_act(ctx, "team_task_update", args);
    } else if submit_comment {
        let text = app.team.comment_draft.trim().to_string();
        app.team.comment_draft.clear();
        app.team_act(ctx, "team_task_comment", json!({ "id": task.id, "text": text }));
    }
}

fn draw_member_detail(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context, state: &BoardState, member_id: &str) {
    let pal = app.theme.palette();
    let _ = ctx;
    let Some(member) = state.members.get(member_id).cloned() else {
        let mut back = false;
        detail_card(ui, pal, rect, "member-missing", |ui| {
            if ui::text_button(ui, pal, &t("Back"), Btn::Ghost, true).clicked() {
                back = true;
            }
            ui.label(RichText::new(t("Member not found")).size(12.5).color(pal.text_2));
        });
        if back {
            app.team.selected_member = None;
        }
        return;
    };
    let owned: Vec<Task> = state.tasks.values().filter(|task| task.owner.as_deref() == Some(member_id)).cloned().collect();
    let mut recent: Vec<(String, tea_team::Comment)> = Vec::new();
    for task in state.tasks.values() {
        for comment in &task.comments {
            if comment.actor == member_id {
                recent.push((task.id.clone(), comment.clone()));
            }
        }
    }
    recent.sort_by(|a, b| b.1.seq.cmp(&a.1.seq).then_with(|| a.0.cmp(&b.0)));
    recent.truncate(8);
    let member_for_card = member.clone();
    let mut back = false;
    let mut open_task: Option<String> = None;
    detail_card(ui, pal, rect, ("member", member.member_id.clone()), |ui| {
        let member = &member_for_card;
        ui.horizontal(|ui| {
            if ui::text_button(ui, pal, &t("Back"), Btn::Ghost, true).clicked() {
                back = true;
            }
            let (fg, bg, border) = member_status_style(pal, member.status);
            ui::pill(ui, pal, &member_status_label(member.status), fg, bg, border);
        });
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(member_display_name(member)).size(15.0).color(pal.text).strong()).wrap());
        ui.label(RichText::new(&member.member_id).font(FontId::monospace(11.0)).color(pal.muted));
        ui.add_space(8.0);
        let vendor = if member.vendor.trim().is_empty() { "—" } else { member.vendor.trim() };
        kv(ui, pal, &t("Vendor"), vendor);
        kv(ui, pal, &t("Status"), &member_status_label(member.status));
        if let Some(current) = member.current_task.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            kv(ui, pal, &t("Current task"), current);
        }
        if let Some(note) = member.note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            kv(ui, pal, &t("Note"), note);
        }
        if let Some(summary) = member.context_summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            kv(ui, pal, &t("Context"), summary);
        }
        if let Some(branch) = member.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            kv(ui, pal, &t("Branch"), branch);
        }
        if let Some(worktree) = member.worktree.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            kv(ui, pal, &t("Worktree"), worktree);
        }
        if let Some(ts) = member.last_activity_at.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            kv(ui, pal, &t("Last activity"), ts);
        }
        ui.add_space(10.0);

        // ---- tasks owned by this member ----
        ui.label(RichText::new(format!("{} · {}", t("Owned tasks"), owned.len())).size(11.5).color(pal.text_2).strong());
        ui.add_space(2.0);
        if owned.is_empty() {
            ui.label(RichText::new("—").size(11.5).color(pal.muted));
        }
        for task in &owned {
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
            let hovered = resp.hovered();
            if hovered {
                ui.painter().rect_filled(row.shrink2(vec2(0.0, 2.0)), CornerRadius::same(8), pal.surface_2);
            }
            ui.painter().circle_filled(pos2(row.left() + 8.0, row.center().y), 3.2, task_status_color(pal, task.status));
            let id_font = FontId::monospace(10.5);
            let id_w = ui.painter().layout_no_wrap(task.id.clone(), id_font.clone(), pal.muted).size().x;
            ui.painter().text(pos2(row.left() + 17.0, row.center().y), Align2::LEFT_CENTER, &task.id, id_font, pal.muted);
            let title = ui::truncate_width(ui.painter(), &task.title, FontId::proportional(12.0), (row.width() - id_w - 30.0).max(30.0));
            ui.painter().text(pos2(row.left() + 17.0 + id_w + 6.0, row.center().y), Align2::LEFT_CENTER, title, FontId::proportional(12.0), pal.text);
            ui::accessible_button(&resp, format!("{} {}", task.id, task.title));
            if hovered {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                open_task = Some(task.id.clone());
            }
        }
        ui.add_space(10.0);

        // ---- recent comments by this member ----
        ui.label(RichText::new(format!("{} · {}", t("Recent comments"), recent.len())).size(11.5).color(pal.text_2).strong());
        ui.add_space(2.0);
        if recent.is_empty() {
            ui.label(RichText::new(t("No comments yet.")).size(11.5).color(pal.muted));
        }
        for (task_id, comment) in &recent {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add(egui::Label::new(RichText::new(format!("{task_id} · {}:", comment.actor)).size(11.0).color(pal.primary_ink).strong()).selectable(false));
                ui.add(egui::Label::new(RichText::new(&comment.text).size(11.5).color(pal.text)).wrap());
            });
            ui.add_space(3.0);
        }
    });
    if let Some(task_id) = open_task {
        app.team.selected_member = None;
        app.team.selected_task = Some(task_id);
    } else if back {
        app.team.selected_member = None;
    }
}

fn draw_new_task_form(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let mut create = false;
    let mut clear = false;
    let mut cancel = false;
    detail_card(ui, pal, rect, "new-task-form", |ui| {
        ui.add_space(2.0);
        ui.label(RichText::new(t("New task")).size(15.0).color(pal.text).strong());
        ui.add_space(8.0);
        let field_w = ui.available_width().clamp(120.0, 520.0);
        ui.label(RichText::new(t("Title")).size(11.5).color(pal.text_2).strong());
        ui::text_field(ui, pal, &mut app.team.new_task_title, &t("Title"), field_w, false);
        ui.add_space(8.0);
        ui.label(RichText::new(t("Description")).size(11.5).color(pal.text_2).strong());
        ui.add(
            egui::TextEdit::multiline(&mut app.team.new_task_description)
                .hint_text(RichText::new(t("What needs to be done?")).size(12.0).color(pal.placeholder))
                .desired_width(field_w)
                .desired_rows(4)
                .font(FontId::proportional(12.5))
                .text_color(pal.text)
                .margin(Margin::symmetric(8, 6)),
        );
        ui.add_space(8.0);
        ui.label(RichText::new(t("Priority")).size(11.5).color(pal.text_2).strong());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
            for (value, label_key) in [("normal", "Normal"), ("high", "High"), ("low", "Low")] {
                let active = app.team.new_task_priority.as_str() == value;
                if ui::text_button(ui, pal, &t(label_key), if active { Btn::Soft } else { Btn::Ghost }, true).clicked() && !active {
                    app.team.new_task_priority = value.to_string();
                }
            }
        });
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            let can_create = !app.team.new_task_title.trim().is_empty();
            if ui::text_button(ui, pal, &t("Create task"), Btn::Primary, can_create).clicked() {
                create = true;
            }
            if ui::text_button(ui, pal, &t("Clear"), Btn::Ghost, true).clicked() {
                clear = true;
            }
            if ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
                cancel = true;
            }
        });
    });
    if clear {
        app.team.new_task_title.clear();
        app.team.new_task_description.clear();
        app.team.new_task_priority = "normal".into();
    }
    if cancel {
        app.team.new_task_open = false;
    }
    if create {
        let title = app.team.new_task_title.trim().to_string();
        if !title.is_empty() {
            let description = app.team.new_task_description.trim().to_string();
            let priority = {
                let p = app.team.new_task_priority.trim();
                if p.is_empty() {
                    "normal".to_string()
                } else {
                    p.to_string()
                }
            };
            app.team.new_task_title.clear();
            app.team.new_task_description.clear();
            app.team.new_task_priority = "normal".into();
            app.team.new_task_open = false;
            app.team_act(ctx, "team_task_create", json!({ "title": title, "description": description, "priority": priority }));
        }
    }
}
