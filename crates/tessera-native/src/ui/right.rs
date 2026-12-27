//! Right sidebar (Items / Activity: Problems · Events · Output) and the terminal dock.

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Margin, Rect, RichText, Sense, Stroke, Ui, UiBuilder};
use serde_json::Value;

use crate::app::{ActivityTab, ItemDraft, NativeApp, RightTab};
use crate::i18n::t;
use crate::state::NoticeLevel;
use crate::theme::Palette;

pub fn draw(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let card = rect.shrink2(vec2(4.0, 6.0));
    if card.width() < 60.0 || card.height() < 60.0 {
        return;
    }
    ui.painter().rect_filled(card, CornerRadius::same(crate::ui::R_XL), pal.sidebar);
    ui.painter().rect_stroke(card, CornerRadius::same(crate::ui::R_XL), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);

    // The terminal dock lives at the bottom of the right panel (Items/Activity above it).
    let mut upper = card;
    if app.terminal_open && card.height() > 150.0 {
        let dock_h = app.terminal_height.clamp(110.0, 420.0).min(card.height() - 80.0).max(0.0);
        if dock_h >= 60.0 {
            let split_y = card.bottom() - dock_h - 4.0;
            let hz = Rect::from_min_max(pos2(card.left() + 10.0, split_y - 4.0), pos2(card.right() - 10.0, split_y + 4.0));
            let resp = ui.interact(hz, ui.id().with("rs-term-dock"), Sense::click_and_drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeRow);
                ui.painter().rect_filled(Rect::from_min_max(pos2(hz.left() + 16.0, hz.center().y - 0.5), pos2(hz.right() - 16.0, hz.center().y + 0.5)), 0.0, pal.primary);
            }
            if resp.dragged() {
                app.terminal_height = (app.terminal_height - resp.drag_delta().y).clamp(110.0, 420.0);
            }
            let dock_rect = Rect::from_min_max(pos2(card.left() + 5.0, split_y + 4.0), pos2(card.right() - 5.0, card.bottom() - 5.0));
            if dock_rect.height() >= 40.0 {
                ui.painter().rect_filled(dock_rect, CornerRadius::same(crate::ui::R_LG), pal.surface_2);
                ui.painter().rect_stroke(dock_rect, CornerRadius::same(crate::ui::R_LG), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
                ui.scope_builder(UiBuilder::new().max_rect(dock_rect), |ui| {
                    draw_terminal(app, ui, dock_rect, ctx, true);
                });
                upper = Rect::from_min_max(card.min, pos2(card.right(), split_y - 4.0));
            }
        }
    }

    let inner = upper.shrink2(vec2(10.0, 10.0));
    if inner.height() < 20.0 || inner.width() < 40.0 {
        return;
    }
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Min)), |ui| {
        ui.set_width(inner.width());
        ui.set_max_height(inner.height());
        // Header tabs
        ui.horizontal(|ui| {
            for (tab, label) in [(RightTab::Items, "Items"), (RightTab::Activity, "Activity")] {
                let active = app.right_tab == tab;
                if crate::ui::text_button(ui, pal, &t(label), if active { crate::ui::Btn::Soft } else { crate::ui::Btn::Subtle }, true).clicked() && !active {
                    app.right_tab = tab;
                    if tab == RightTab::Items {
                        app.refresh_orch();
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if crate::ui::icon_button(ui, pal, crate::icons::Icon::Close, 22.0, false, t("Hide items panel")).clicked() {
                    app.right_open = false;
                    app.save_settings();
                }
            });
        });
        ui.add_space(4.0);
        let h = ui.available_height().max(20.0);
        egui::ScrollArea::vertical().id_salt(("right-body", app.right_tab == RightTab::Items)).max_height(h).auto_shrink([false, false]).show(ui, |ui| {
            match app.right_tab {
                RightTab::Items => draw_items(app, ui, ctx),
                RightTab::Activity => draw_activity(app, ui, ctx),
            }
        });
    });
}

fn status_tone(pal: &Palette, status: &str) -> (Color32, Color32) {
    match status {
        "running" => (pal.primary_ink, pal.primary_soft),
        "waiting_approval" => (pal.warning, pal.warning_soft),
        "done" | "finished" => (pal.success, pal.success_soft),
        "failed" | "error" => (pal.danger, pal.danger_soft),
        "paused" => (pal.violet, pal.violet_soft),
        _ => (pal.text_2, pal.surface_2),
    }
}

fn draw_items(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.horizontal(|ui| {
        let input = egui::TextEdit::singleline(&mut app.item_search).hint_text(t("Search items and tasks…")).desired_width(ui.available_width() - 6.0).font(FontId::proportional(12.0));
        ui.add(input);
    });
    ui.add_space(4.0);
    if app.state.connection != crate::state::Connection::Connected {
        ui.label(RichText::new(t("Start a session to load Items & Tasks.")).size(11.5).color(pal.muted));
        return;
    }
    ui.horizontal(|ui| {
        if crate::ui::text_button(ui, pal, &format!("+ {}", t("New item")), crate::ui::Btn::Soft, true).clicked() {
            app.item_modal = Some(ItemDraft { editing_id: None, title: String::new(), goal: String::new(), brief: String::new(), project: String::new() });
        }
        if crate::ui::icon_button(ui, pal, crate::icons::Icon::Refresh, 22.0, false, t("Refresh")).clicked() {
            app.refresh_orch();
        }
    });
    ui.add_space(4.0);
    let q = app.item_search.trim().to_lowercase();
    let match_q = |v: &Value, fields: &[&str]| -> bool {
        if q.is_empty() {
            return true;
        }
        fields.iter().any(|f| v.get(*f).and_then(|x| x.as_str()).map(|s| s.to_lowercase().contains(&q)).unwrap_or(false))
    };
    let items: Vec<Value> = app.state.orch.items.iter().filter(|i| match_q(i, &["title", "goal", "brief"])).cloned().collect();
    let tasks: Vec<Value> = app.state.orch.tasks.clone();
    if items.is_empty() && tasks.is_empty() {
        ui.label(RichText::new(t("No items or tasks yet. Use Task mode in the composer to dispatch background work.")).size(11.5).color(pal.muted));
    }
    let mut edit_item: Option<ItemDraft> = None;
    let mut del_item: Option<String> = None;
    let mut task_action: Option<(String, String)> = None;
    for it in &items {
        let id = it.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let title = it.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let goal = it.get("goal").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let brief = it.get("brief").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let projects = it.get("projects").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<_>>().join("\n")).unwrap_or_default();
        let my_tasks: Vec<&Value> = tasks.iter().filter(|t| t.get("item_id").and_then(|v| v.as_str()) == Some(id.as_str())).collect();
        egui::Frame::new().fill(pal.surface_2).stroke(Stroke::new(1.0_f32, pal.border)).corner_radius(CornerRadius::same(crate::ui::R_XL)).inner_margin(Margin::same(10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(title.clone()).size(12.5).color(pal.text).strong()).wrap());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::icon_button(ui, pal, crate::icons::Icon::Trash, 20.0, false, t("Delete")).clicked() {
                            del_item = Some(id.clone());
                        }
                        if crate::ui::icon_button(ui, pal, crate::icons::Icon::Edit, 20.0, false, t("Edit item")).clicked() {
                            edit_item = Some(ItemDraft { editing_id: Some(id.clone()), title: title.clone(), goal: goal.clone(), brief: brief.clone(), project: projects.clone() });
                        }
                    });
                });
                if !goal.is_empty() {
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&goal, 140)).size(11.5).color(pal.text_2)).wrap());
                }
                if !brief.is_empty() {
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&brief, 160)).size(11.0).color(pal.muted)).wrap());
                }
                ui.label(RichText::new(format!("{}: {}", t("Tasks"), my_tasks.len())).size(10.5).color(pal.muted));
                for task in my_tasks {
                    draw_task_row(app, ui, task, &mut task_action);
                }
            });
        });
        ui.add_space(5.0);
    }
    // Tasks not attached to a listed item (e.g. orphan/Inbox-less)
    let loose: Vec<&Value> = tasks.iter().filter(|t| t.get("item_id").and_then(|v| v.as_str()).map(|s| s.is_empty()).unwrap_or(true)).filter(|t| match_q(t, &["title", "prompt"])).collect();
    if !loose.is_empty() && items.is_empty() {
        for task in loose {
            draw_task_row(app, ui, task, &mut task_action);
        }
    }
    if let Some(d) = edit_item {
        app.item_modal = Some(d);
    }
    if let Some(id) = del_item {
        app.delete_item(&id);
    }
    if let Some((verb, id)) = task_action {
        app.task_action(&verb, &id);
    }
    let _ = ctx;
}

fn draw_task_row(app: &mut NativeApp, ui: &mut Ui, task: &Value, action: &mut Option<(String, String)>) {
    let pal = app.theme.palette();
    let id = task.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let title = task.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let status = task.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let (fg, bg) = status_tone(pal, &status);
    ui.add_space(3.0);
    egui::Frame::new().fill(pal.surface).stroke(Stroke::new(1.0_f32, pal.border)).corner_radius(CornerRadius::same(crate::ui::R_LG)).inner_margin(Margin::same(9)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            ui.horizontal(|ui| {
                let label = if title.is_empty() { id.clone() } else { title.clone() };
                ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&label, 28)).size(12.0).color(pal.text)).wrap());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    crate::ui::pill(ui, pal, &t(&status), fg, bg, crate::ui::alpha(fg, 60));
                });
            });
            if let Some(stream) = app.state.orch.streams.get(&id) {
                if !stream.is_empty() {
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(stream, 240)).size(11.0).color(pal.text_2)).wrap());
                }
            }
            ui.horizontal(|ui| {
                let active = matches!(status.as_str(), "queued" | "running" | "waiting_approval");
                if active {
                    if crate::ui::text_button(ui, pal, &t("Pause"), crate::ui::Btn::Ghost, true).clicked() {
                        *action = Some(("pause".into(), id.clone()));
                    }
                    if crate::ui::text_button(ui, pal, &t("Cancel"), crate::ui::Btn::DangerGhost, true).clicked() {
                        *action = Some(("cancel".into(), id.clone()));
                    }
                } else if status == "paused" {
                    if crate::ui::text_button(ui, pal, &t("Cancel"), crate::ui::Btn::DangerGhost, true).clicked() {
                        *action = Some(("cancel".into(), id.clone()));
                    }
                }
            });
        });
    });
}

fn draw_activity(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.horizontal(|ui| {
        for (tab, label) in [(ActivityTab::Problems, "Problems"), (ActivityTab::Events, "Events"), (ActivityTab::Output, "Output")] {
            let active = app.activity_tab == tab;
            let mut text = t(label);
            if tab == ActivityTab::Problems {
                let errs = app.state.problems.iter().filter(|p| p.severity == "error").count();
                if errs > 0 {
                    text = format!("{text} ({errs})");
                }
            }
            if crate::ui::text_button(ui, pal, &text, if active { crate::ui::Btn::Soft } else { crate::ui::Btn::Subtle }, true).clicked() {
                app.activity_tab = tab;
            }
        }
    });
    ui.add_space(4.0);
    match app.activity_tab {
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
                if resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(6), pal.surface_2);
                }
                let loc = format!("{}:{}:{}", p.file, p.line, p.character);
                let loc_show = crate::ui::truncate_width(ui.painter(), &loc, FontId::proportional(11.0), (rect.width() - 8.0).max(30.0));
                ui.painter().text(pos2(rect.left() + 4.0, rect.top() + 10.0), Align2::LEFT_CENTER, loc_show, FontId::proportional(11.0), col);
                let msg_show = crate::ui::truncate_width(ui.painter(), &p.message, FontId::proportional(11.0), (rect.width() - 8.0).max(30.0));
                ui.painter().text(pos2(rect.left() + 4.0, rect.top() + 25.0), Align2::LEFT_CENTER, msg_show, FontId::proportional(11.0), pal.text_2);
                if resp.on_hover_text(format!("{}\n{}", p.message, p.code.clone().unwrap_or_default())).clicked() {
                    open = Some((p.file.clone(), p.line as usize, p.character.max(1) as usize));
                }
            }
            if let Some((path, line, col)) = open {
                app.open_file_at(&path, line, col);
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
                ui.add(egui::Label::new(RichText::new(format!("#{seq} {etype}  {detail}")).size(10.5).color(pal.text_2)).wrap());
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
    let _ = NoticeLevel::Info;
}

// ------------------------------------------------------------------ terminal

pub fn draw_terminal_dock(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let card = rect.shrink2(vec2(6.0, 4.0));
    ui.painter().rect_filled(card, CornerRadius::same(crate::ui::R_XL), pal.surface_2);
    ui.painter().rect_stroke(card, CornerRadius::same(crate::ui::R_XL), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    draw_terminal(app, ui, card, ctx, true);
}

/// The terminal opened as a full main-area tab: a proper console page with a toolbar,
/// the working directory, a large output area and a command field.
pub fn draw_terminal_tab(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let card = rect.shrink2(vec2(14.0, 10.0));
    ui.painter().rect_filled(card, CornerRadius::same(crate::ui::R_XL), pal.surface_2);
    ui.painter().rect_stroke(card, CornerRadius::same(crate::ui::R_XL), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    draw_terminal(app, ui, card, ctx, false);
}

fn shell_label(shell: &str) -> String {
    match shell {
        "powershell" => "PowerShell".into(),
        "cmd" => "cmd".into(),
        "sh" => "sh".into(),
        "" => String::new(),
        other => other.to_string(),
    }
}

/// Shared terminal renderer for the right-panel dock (`dock = true`, compact) and the
/// editor tab (`dock = false`, full page). Both show the same persistent shell session.
fn draw_terminal(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context, dock: bool) {
    if rect.width() < 160.0 || rect.height() < 72.0 {
        return;
    }
    let pal = app.theme.palette();
    let (running, shell, cwd) = {
        let s = app.terminal.shared.lock().unwrap();
        (s.running, s.shell.clone(), s.cwd.clone())
    };
    let head_h = if dock { 28.0 } else { 42.0 };
    let head = Rect::from_min_size(rect.min, vec2(rect.width(), head_h));
    let pad_x = if dock { 8.0 } else { 14.0 };
    // Toolbar: title + shell chip (+ working directory in the tab form). Buttons are laid
    // out from the right edge; text is clipped so it can never run under the buttons.
    let title_font = FontId::proportional(if dock { 12.0 } else { 13.5 });
    let title = t("Terminal");
    let title_w = ui.painter().layout_no_wrap(title.clone(), title_font.clone(), pal.text).size().x;
    ui.painter().text(pos2(head.left() + pad_x, head.center().y), Align2::LEFT_CENTER, title, title_font, pal.text);
    let mut text_right = head.right() - pad_x;
    // Buttons (right → left)
    let btn_size = if dock { vec2(22.0, 20.0) } else { vec2(26.0, 24.0) };
    let mut bx = head.right() - if dock { 4.0 } else { 8.0 };
    let mut btn = |ui: &mut Ui, bx: &mut f32, icon: crate::icons::Icon, tip: &str, active: bool| -> bool {
        let r = Rect::from_center_size(pos2(*bx - btn_size.x / 2.0, head.center().y), btn_size);
        let resp = ui.interact(r, ui.id().with(("term-btn", tip)), Sense::click());
        crate::ui::paint_icon_button(ui, pal, r, &resp, icon, active);
        *bx -= btn_size.x + 2.0;
        resp.on_hover_text(tip).clicked()
    };
    if dock {
        let open_tip = t("Open in editor tab");
        if btn(ui, &mut bx, crate::icons::Icon::PanelRight, &open_tip, false) {
            app.open_terminal_tab();
        }
        if btn(ui, &mut bx, crate::icons::Icon::Close, &t("Close"), false) {
            app.terminal_open = false;
        }
    }
    if running {
        if btn(ui, &mut bx, crate::icons::Icon::Stop, &t("Stop"), false) {
            app.terminal.stop();
        }
    } else if btn(ui, &mut bx, crate::icons::Icon::Play, &t("Start"), false) {
        app.terminal_start();
    }
    if btn(ui, &mut bx, crate::icons::Icon::Trash, &t("Clear"), false) {
        app.terminal.clear();
    }
    text_right = bx - 6.0;

    // Shell chip + status dot after the title.
    let shell_txt = shell_label(&shell);
    let mut cx = head.left() + pad_x + title_w + 8.0;
    if !shell_txt.is_empty() {
        let sw = ui.painter().layout_no_wrap(shell_txt.clone(), FontId::proportional(10.5), pal.text_2).size().x + 14.0;
        if cx + sw < text_right {
            let chip = Rect::from_min_size(pos2(cx, head.center().y - 9.0), vec2(sw, 18.0));
            ui.painter().rect_filled(chip, CornerRadius::same(9), pal.surface_3);
            ui.painter().text(chip.center(), Align2::CENTER_CENTER, shell_txt, FontId::proportional(10.5), pal.text_2);
            cx = chip.right() + 8.0;
        }
    }
    // Working directory (tab form only; truncated to the free space before the buttons).
    if !dock && !cwd.is_empty() && text_right - cx > 40.0 {
        let shown = crate::ui::truncate_width(ui.painter(), &cwd, FontId::monospace(10.5), text_right - cx - 22.0);
        let gal = ui.painter().layout_no_wrap(shown, FontId::monospace(10.5), pal.muted);
        let w = gal.size().x;
        let x = text_right - w - 4.0;
        if x > cx {
            ui.painter().galley(pos2(x, head.center().y - gal.size().y / 2.0), gal, pal.muted);
            let dot = pos2(x - 10.0, head.center().y);
            ui.painter().circle_filled(dot, 3.0, if running { pal.success } else { pal.muted });
        }
    }

    // Body: [error banner] [output / empty state] [input row].
    let body = Rect::from_min_max(
        pos2(rect.left() + if dock { 4.0 } else { 10.0 }, head.bottom()),
        pos2(rect.right() - if dock { 4.0 } else { 10.0 }, rect.bottom() - if dock { 4.0 } else { 10.0 }),
    );
    if body.height() < 24.0 {
        return;
    }
    let mut top = body.top();
    // Error banner (localized, wrapped inside the body — never painted over the toolbar).
    if let Some(err) = app.terminal_error.clone() {
        if !err.is_empty() && body.height() > 70.0 {
            let er = Rect::from_min_size(pos2(body.left(), top), vec2(body.width(), 24.0));
            ui.painter().rect_filled(er, CornerRadius::same(6), pal.danger_soft);
            let shown = crate::ui::truncate_width(ui.painter(), &err, FontId::proportional(11.0), er.width() - 14.0);
            ui.painter().text(pos2(er.left() + 8.0, er.center().y), Align2::LEFT_CENTER, shown, FontId::proportional(11.0), pal.danger);
            top = er.bottom() + 4.0;
        }
    }
    let input_h = if dock { 28.0 } else { 36.0 };
    let in_rect = Rect::from_min_max(pos2(body.left(), body.bottom() - input_h), body.max);
    let out_rect = Rect::from_min_max(pos2(body.left(), top), pos2(body.right(), (in_rect.top() - 4.0).max(top)));
    let has_ws = app.root_path.is_some();

    if out_rect.height() > 10.0 {
        if app.terminal_output.is_empty() && !running {
            // Friendly empty state instead of a blank void. The compact dock gets a single
            // line (its toolbar already has the ▶ button); the full tab gets an icon,
            // explanation and a primary action.
            if dock {
                ui.scope_builder(UiBuilder::new().max_rect(out_rect).layout(Layout::top_down(Align::Center)), |ui| {
                    ui.add_space((out_rect.height() * 0.5 - 10.0).max(2.0));
                    let msg = if has_ws {
                        t("Terminal is not running — press ▶ to start.")
                    } else {
                        t("Open a workspace first")
                    };
                    ui.add(egui::Label::new(RichText::new(msg).size(11.5).color(pal.muted)).wrap());
                });
            } else {
                let mut go_chat = false;
                let mut start = false;
                ui.scope_builder(UiBuilder::new().max_rect(out_rect).layout(Layout::top_down(Align::Center)), |ui| {
                    ui.add_space((out_rect.height() * 0.5 - 78.0).max(8.0));
                    let (ir, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
                    crate::icons::draw(ui.painter(), Rect::from_center_size(ir.center(), vec2(30.0, 30.0)), crate::icons::Icon::Terminal, pal.muted);
                    ui.add_space(6.0);
                    let (msg, sub) = if has_ws {
                        (t("Terminal is not running"), t("Commands are typed below and run in the workspace folder."))
                    } else {
                        (t("Open a workspace first"), t("The terminal starts in the workspace folder."))
                    };
                    ui.add(egui::Label::new(RichText::new(msg).size(13.0).color(pal.text).strong()).wrap());
                    ui.add(egui::Label::new(RichText::new(sub).size(11.5).color(pal.muted)).wrap());
                    ui.add_space(8.0);
                    if has_ws {
                        if crate::ui::text_button(ui, pal, &t("Start terminal"), crate::ui::Btn::Primary, true).clicked() {
                            start = true;
                        }
                    } else if crate::ui::text_button(ui, pal, &t("Go to chat"), crate::ui::Btn::Soft, true).clicked() {
                        go_chat = true;
                    }
                });
                if start {
                    app.terminal_start();
                }
                if go_chat {
                    app.set_active_tab("agent");
                    app.ws_popup = true;
                    app.ws_path_input = app.state.workspace.clone();
                    app.model_popup = false;
                    app.ctx_popup = false;
                }
            }
        } else {
            ui.scope_builder(UiBuilder::new().max_rect(out_rect), |ui| {
                egui::ScrollArea::vertical().id_salt("term-out").auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                    if !app.terminal_output.is_empty() {
                        ui.add(egui::Label::new(RichText::new(&app.terminal_output).font(FontId::monospace(if dock { 11.5 } else { 12.5 })).color(pal.text)).wrap());
                    }
                });
            });
        }
    }

    // Input row inside a rounded field.
    ui.painter().rect_filled(in_rect, CornerRadius::same(8), pal.surface);
    ui.painter().rect_stroke(in_rect, CornerRadius::same(8), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    let mut child = ui.new_child(UiBuilder::new().max_rect(in_rect.shrink2(vec2(10.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
    child.label(RichText::new(">").size(12.5).color(pal.primary).strong());
    let resp = child.add(
        egui::TextEdit::singleline(&mut app.terminal_input)
            .frame(false)
            .font(FontId::monospace(if dock { 12.0 } else { 12.5 }))
            .hint_text(RichText::new(t("Type a command and press Enter (↑/↓ history)")).size(11.5).color(pal.placeholder))
            .desired_width(in_rect.width() - 36.0),
    );
    // History navigation
    if resp.has_focus() {
        let (up, down) = ctx.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
        if up && !app.terminal_history.is_empty() {
            let idx = match app.terminal_hist_idx {
                None => app.terminal_history.len() - 1,
                Some(i) => i.saturating_sub(1),
            };
            app.terminal_hist_idx = Some(idx);
            app.terminal_input = app.terminal_history[idx].clone();
        } else if down {
            if let Some(i) = app.terminal_hist_idx {
                if i + 1 < app.terminal_history.len() {
                    app.terminal_hist_idx = Some(i + 1);
                    app.terminal_input = app.terminal_history[i + 1].clone();
                } else {
                    app.terminal_hist_idx = None;
                    app.terminal_input.clear();
                }
            }
        }
    }
    let enter = resp.has_focus() && ctx.input(|i| i.key_pressed(Key::Enter));
    if enter {
        app.terminal_submit();
    }
    // Re-poll soon while running.
    if running {
        ctx.request_repaint_after(std::time::Duration::from_millis(160));
    }
}
