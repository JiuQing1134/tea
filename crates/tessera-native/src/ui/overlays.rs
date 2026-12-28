//! Floating overlays: toasts, the approval modal, session context menu, Fork/Rewind
//! dialog, Item editor, catalog detail modal, the prompt editor and the small dialogs
//! (new session settings / workspace trust / host status / problems / events & output).

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke};
use serde_json::Value;

use crate::app::{ActivityTab, BranchDraft, Dialog, NativeApp, PromptDraft};
use crate::i18n::{t, tv};
use crate::icons::{self, Icon};
use crate::theme::Palette;
use crate::ui::Btn;

pub fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    draw_toasts(app, ctx);
    draw_session_menu(app, ctx);
    draw_branch(app, ctx);
    draw_task_diff(app, ctx);
    draw_task_steer(app, ctx);
    draw_close_confirm(app, ctx);
    draw_item_modal(app, ctx);
    draw_catalog_detail(app, ctx);
    draw_prompt_modal(app, ctx);
    draw_dialog(app, ctx);
}

/// The approval modal is always the top-most foreground layer (fail-closed).
pub fn draw_approval_modal(app: &mut NativeApp, ctx: &egui::Context) {
    draw_approval(app, ctx);
}

fn overlay_frame(pal: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_XXL))
        .inner_margin(Margin::same(20))
        .shadow(egui::Shadow { offset: [0, 14], blur: 46, spread: 0, color: pal.shadow_color() })
}

fn backdrop(ctx: &egui::Context, id: &str) -> (bool, egui::Rect) {
    let screen = ctx.content_rect();
    let mut clicked = false;
    egui::Area::new(egui::Id::new((id, "backdrop"))).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
        let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
        ui.painter().rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(30, 41, 59, 56));
        if resp.clicked() {
            clicked = true;
        }
    });
    (clicked, screen)
}

fn centered(screen: egui::Rect, w: f32, h: f32) -> Pos2 {
    pos2((screen.center().x - w / 2.0).max(12.0), (screen.center().y - h / 2.0).max(44.0))
}

fn draw_toasts(app: &mut NativeApp, ctx: &egui::Context) {
    if app.state.toasts.is_empty() {
        return;
    }
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let mut dismiss: Vec<u64> = Vec::new();
    egui::Area::new(egui::Id::new("toasts")).order(egui::Order::Tooltip).fixed_pos(pos2(screen.right() - 380.0, screen.top() + 44.0)).show(ctx, |ui| {
        ui.set_width(360.0);
        ui.with_layout(Layout::top_down(Align::Max), |ui| {
            for toast in app.state.toasts.clone() {
                let (col, icon) = match toast.level.as_str() {
                    "error" => (pal.danger, Icon::Warn),
                    "warn" => (pal.warning, Icon::Warn),
                    "success" => (pal.success, Icon::Check),
                    _ => (pal.primary_ink, Icon::Info),
                };
                let resp = egui::Frame::new()
                    .fill(pal.surface)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(12, 9))
                    .shadow(egui::Shadow { offset: [0, 4], blur: 14, spread: 0, color: pal.shadow_color() })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
                            icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(13.0, 13.0)), icon, col);
                            ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&toast.text, 110)).size(12.0).color(pal.text)).wrap());
                        });
                    })
                    .response;
                if resp.interact(Sense::click()).on_hover_text(toast.text.clone()).clicked() {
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

fn draw_approval(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(req) = app.state.pending_approvals.first().cloned() else { return };
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let count = app.state.pending_approvals.len();
    // Backdrop (the approval is fail-closed; clicking outside does NOT dismiss it).
    egui::Area::new(egui::Id::new("approval-backdrop")).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
        let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
        ui.painter().rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(30, 41, 59, 70));
    });
    let w = (screen.width() - 40.0).clamp(320.0, 600.0);
    let pos = centered(screen, w, 420.0);
    egui::Area::new(egui::Id::new("approval-modal")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(w - 36.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
                    ui.painter().rect_filled(r, CornerRadius::same(10), pal.warning_soft);
                    icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(18.0, 18.0)), Icon::Warn, pal.warning);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(t("Approval required")).size(15.5).color(pal.text).strong());
                        let mut sub = t("Tessera wants to use a tool that needs your permission");
                        if count > 1 {
                            sub.push_str(&tv(" · 1 of {count} pending", &[("count", &count.to_string())]));
                        }
                        ui.label(RichText::new(sub).size(11.5).color(pal.muted));
                    });
                });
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
                egui::Frame::new()
                    .fill(pal.surface_2)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            for (k, v) in rows {
                                ui.horizontal_wrapped(|ui| {
                                    ui.add_sized(vec2(58.0, 18.0), egui::Label::new(RichText::new(t(k)).size(11.5).color(pal.muted)));
                                    ui.add(egui::Label::new(RichText::new(v).size(12.0).color(pal.text)).wrap());
                                });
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
                        egui::ScrollArea::vertical().id_salt("approval-preview").max_height(140.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(preview).font(FontId::monospace(11.0)).color(pal.text_2)).wrap());
                        });
                    });
                if !req.rememberable {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "{} {} {}",
                            t("This request is dynamic, unparseable or sensitive — it can only be"),
                            t("allowed once"),
                            t("; a session/always grant will not be remembered.")
                        ))
                        .size(11.0)
                        .color(pal.warning),
                    );
                }
                ui.add_space(6.0);
                ui.label(RichText::new(t("Feedback (optional)")).size(11.5).color(pal.text_2).strong());
                ui.add(
                    egui::TextEdit::multiline(&mut app.approval_feedback)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text(t("Tell Tessera what to do instead…"))
                        .char_limit(2000),
                );
                ui.add_space(8.0);
                let busy = app.approval_busy;
                let fb = app.approval_feedback.clone();
                let has_fb = !fb.trim().is_empty();
                let mut decision: Option<&str> = None;
                ui.horizontal_wrapped(|ui| {
                    if crate::ui::text_button(ui, pal, &t("Deny"), Btn::DangerGhost, !busy).clicked() {
                        decision = Some("deny");
                    }
                    if crate::ui::text_button(ui, pal, &t("Deny with feedback"), Btn::DangerGhost, !busy)
                        .on_hover_text(if has_fb { t("Deny and send the feedback to Tessera") } else { t("Deny and send the (optional) feedback") })
                        .clicked()
                    {
                        decision = Some("deny_with_feedback");
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::text_button(ui, pal, &t("Always allow"), Btn::Primary, !busy && req.rememberable).clicked() {
                            decision = Some("allow_always");
                        }
                        if crate::ui::text_button(ui, pal, &t("Allow for session"), Btn::Soft, !busy && req.rememberable).clicked() {
                            decision = Some("allow_session");
                        }
                        if crate::ui::text_button(ui, pal, &t("Allow once"), Btn::Ghost, !busy).clicked() {
                            decision = Some("allow_once");
                        }
                    });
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
                    for (key, label) in [("resume", "Resume"), ("fork", "Fork…"), ("rewind", "Rewind…"), ("copy", "Copy session id")] {
                        let b = egui::Button::new(RichText::new(t(label)).size(12.0).color(pal.text))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(6))
                            .min_size(vec2(ui.available_width(), 26.0));
                        if ui.add(b).clicked() {
                            action = Some(match key {
                                "resume" => "resume",
                                "fork" => "fork",
                                "rewind" => "rewind",
                                _ => "copy",
                            });
                        }
                    }
                });
            });
    });
    let inside = area.response.rect.contains(click.unwrap_or(pos2(-1.0, -1.0)));
    if let Some(a) = action {
        app.session_menu = None;
        match a {
            "resume" => {
                let id = menu.id.clone();
                app.start_session(Some(id), ctx);
            }
            "fork" => app.branch_dialog = Some(BranchDraft { session: menu.id.clone(), mode: "fork".into(), seq: menu.last_seq.max(1).to_string() }),
            "rewind" => app.branch_dialog = Some(BranchDraft { session: menu.id.clone(), mode: "rewind".into(), seq: menu.last_seq.max(1).to_string() }),
            _ => app.copy_text(ctx, &menu.id),
        }
    } else if click.is_some() && !inside {
        app.session_menu = None;
    }
}

fn draw_branch(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(mut draft) = app.branch_dialog.clone() else { return };
    let pal = app.theme.palette();
    let (clicked_bg, screen) = backdrop(ctx, "branch");
    if clicked_bg {
        app.branch_dialog = None;
        return;
    }
    let pos = centered(screen, 420.0, 180.0);
    let mut confirm = false;
    let mut cancel = false;
    egui::Area::new(egui::Id::new("branch-dialog")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(384.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new(t(if draft.mode == "fork" { "Fork session" } else { "Rewind session" })).size(15.0).color(pal.text).strong());
                ui.label(RichText::new(format!("{} {}", t("Session"), draft.session)).font(FontId::monospace(10.5)).color(pal.muted));
                ui.add_space(6.0);
                ui.label(RichText::new(t("Event number")).size(11.5).color(pal.text_2));
                let resp = crate::ui::text_field(ui, pal, &mut draft.seq, "", 120.0, true);
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    confirm = true;
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
                        cancel = true;
                    }
                    if crate::ui::text_button(ui, pal, &t(if draft.mode == "fork" { "Fork" } else { "Rewind" }), Btn::Primary, true).clicked() {
                        confirm = true;
                    }
                });
            });
        });
    });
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
    let (clicked_bg, screen) = backdrop(ctx, "task-diff");
    if clicked_bg {
        app.task_diff = None;
        return;
    }
    let w = (screen.width() - 48.0).clamp(360.0, 760.0);
    let h = (screen.height() - 72.0).clamp(300.0, 560.0);
    let pos = centered(screen, w, h);
    let mut close = false;
    let mut apply = false;
    egui::Area::new(egui::Id::new("task-diff-modal")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(w - 36.0);
            ui.set_max_height(h - 36.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} · {}", t("Task diff"), task_id)).size(15.0).color(pal.text).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::icon_button(ui, pal, Icon::Close, 24.0, false, t("Close")).clicked() {
                            close = true;
                        }
                    });
                });
                ui.label(RichText::new(t("Review the isolated worktree change before applying it to the main workspace.")).size(11.5).color(pal.muted));
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(pal.code_bg)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::both().id_salt(("task-diff-scroll", &task_id)).max_height(h - 150.0).auto_shrink([false, false]).show(ui, |ui| {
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
                ui.horizontal(|ui| {
                    if crate::ui::text_button(ui, pal, &t("Close"), Btn::Ghost, true).clicked() {
                        close = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::text_button(ui, pal, &t("Apply"), Btn::Primary, !diff.is_empty()).clicked() {
                            apply = true;
                        }
                    });
                });
            });
        });
    });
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
    let (clicked_bg, screen) = backdrop(ctx, "task-steer");
    if clicked_bg {
        app.task_steer = None;
        return;
    }
    let pos = centered(screen, 480.0, 280.0);
    let mut send = false;
    let mut cancel = false;
    egui::Area::new(egui::Id::new("task-steer-modal")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(444.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new(format!("{} · {}", t("Steer task"), task_id)).size(15.0).color(pal.text).strong());
                ui.label(RichText::new(t("The instruction is queued after the current turn and runs in the same task session.")).size(11.5).color(pal.muted));
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::multiline(&mut text).desired_rows(5).desired_width(f32::INFINITY).hint_text(t("Tell the task what to change or continue…")),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
                        cancel = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::text_button(ui, pal, &t("Steer"), Btn::Primary, !text.trim().is_empty()).clicked() {
                            send = true;
                        }
                    });
                });
            });
        });
    });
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
    let (clicked_bg, screen) = backdrop(ctx, "unsaved-close");
    if clicked_bg {
        app.cancel_close_confirm();
        return;
    }
    let w = (screen.width() - 48.0).clamp(360.0, 560.0);
    let h = (screen.height() - 80.0).clamp(260.0, 420.0);
    let pos = centered(screen, w, h);
    let mut save = false;
    let mut discard = false;
    let mut cancel = false;
    egui::Area::new(egui::Id::new("unsaved-close-modal")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(w - 36.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new(t("Unsaved changes")).size(15.0).color(pal.text).strong());
                let lead = match intent {
                    crate::app::CloseIntent::App => t("Save these files before closing Tessera?"),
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
                        egui::ScrollArea::vertical().id_salt("unsaved-paths").max_height((h - 170.0).max(70.0)).show(ui, |ui| {
                            for path in &paths {
                                ui.label(RichText::new(path).font(FontId::monospace(11.0)).color(pal.text));
                            }
                        });
                    });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
                        cancel = true;
                    }
                    if crate::ui::text_button(ui, pal, &t("Discard"), Btn::DangerGhost, true).clicked() {
                        discard = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::text_button(ui, pal, &t("Save & close"), Btn::Primary, true).clicked() {
                            save = true;
                        }
                    });
                });
                ui.label(RichText::new(t("Recovery drafts remain until saved or explicitly discarded.")).size(11.0).color(pal.muted));
            });
        });
    });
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
    let (clicked_bg, screen) = backdrop(ctx, "item");
    if clicked_bg {
        app.item_modal = None;
        return;
    }
    let pos = centered(screen, 520.0, 380.0);
    let mut save = false;
    let mut cancel = false;
    egui::Area::new(egui::Id::new("item-modal")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(484.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new(t(if draft.editing_id.is_some() { "Edit item" } else { "New item" })).size(15.0).color(pal.text).strong());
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
                ui.horizontal(|ui| {
                    if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
                        cancel = true;
                    }
                    if crate::ui::text_button(ui, pal, &t("Save"), Btn::Primary, !draft.title.trim().is_empty()).clicked() {
                        save = true;
                    }
                });
            });
        });
    });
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

fn draw_catalog_detail(app: &mut NativeApp, ctx: &egui::Context) {
    let detail: Option<(Value, bool)> = app.skills.detail.clone().map(|d| (d, false)).or_else(|| app.plugins.detail.clone().map(|d| (d, true)));
    let Some((d, is_plugin)) = detail else { return };
    let pal = app.theme.palette();
    let (clicked_bg, screen) = backdrop(ctx, "catalog");
    if clicked_bg {
        app.skills.detail = None;
        app.plugins.detail = None;
        return;
    }
    let name = d.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let desc = d.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let content = d.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let pos = centered(screen, 600.0, 460.0);
    let mut close = false;
    egui::Area::new(egui::Id::new("catalog-detail")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(564.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} {}", t(if is_plugin { "Plugin" } else { "Skill" }), name)).size(15.0).color(pal.text).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::icon_button(ui, pal, Icon::Close, 24.0, false, t("Close")).clicked() {
                            close = true;
                        }
                    });
                });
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
                        egui::ScrollArea::vertical().id_salt("catalog-content").max_height(300.0).show(ui, |ui| {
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
    if close {
        app.skills.detail = None;
        app.plugins.detail = None;
    }
}

fn draw_prompt_modal(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(mut d) = app.prompt_draft.clone() else { return };
    let pal = app.theme.palette();
    let (clicked_bg, screen) = backdrop(ctx, "prompt");
    if clicked_bg {
        app.prompt_draft = None;
        return;
    }
    let pos = centered(screen, 480.0, 320.0);
    let mut save = false;
    let mut cancel = false;
    egui::Area::new(egui::Id::new("prompt-modal")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(444.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new(t(if d.index.is_some() { "Edit prompt" } else { "New prompt" })).size(15.0).color(pal.text).strong());
                ui.add_space(4.0);
                ui.label(RichText::new(t("Title")).size(11.5).color(pal.text_2));
                crate::ui::text_field(ui, pal, &mut d.title, "", f32::INFINITY, false);
                ui.label(RichText::new(t("Prompt")).size(11.5).color(pal.text_2));
                ui.add(egui::TextEdit::multiline(&mut d.text).desired_rows(6).desired_width(f32::INFINITY));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
                        cancel = true;
                    }
                    if crate::ui::text_button(ui, pal, &t("Save"), Btn::Primary, !d.text.trim().is_empty()).clicked() {
                        save = true;
                    }
                });
            });
        });
    });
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

/// Small centered dialog: a card (~470–560 px wide) over a dim backdrop with a title + ×.
/// Closes on ×, Esc (handled in `ui::handle_shortcuts`) or a click outside the card.
/// - SessionDefaults / Trust / HostStatus reuse the former Settings page bodies.
/// - Problems / EventsOutput reuse the former right-panel Activity view with a
///   Problems · Events · Output tab row bound to `app.dialog_tab`.
fn draw_dialog(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(dlg) = app.dialog else { return };
    let pal = app.theme.palette();
    let (clicked_bg, screen) = backdrop(ctx, "dialog");
    if clicked_bg {
        app.dialog = None;
        return;
    }
    let is_activity = matches!(dlg, Dialog::Problems | Dialog::EventsOutput);
    let w = (screen.width() - 48.0).clamp(360.0, if is_activity { 560.0 } else { 520.0 });
    let inner_w = w - 40.0;
    let max_h = (screen.height() - 120.0).clamp(220.0, if is_activity { 480.0 } else { 560.0 });
    let pos = centered(screen, w, if is_activity { max_h } else { max_h.min(420.0) });
    let mut close = false;
    egui::Area::new(egui::Id::new("tessera-dialog")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(inner_w);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t(dlg.title_key())).size(15.0).color(pal.text).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::icon_button(ui, pal, Icon::Close, 24.0, false, t("Close")).clicked() {
                            close = true;
                        }
                    });
                });
                ui.add_space(4.0);
                match dlg {
                    Dialog::SessionDefaults => {
                        egui::ScrollArea::vertical().id_salt("dialog-session-defaults").max_height(max_h - 64.0).auto_shrink([false, false]).show(ui, |ui| {
                            crate::ui::settings::session_defaults(app, ui);
                        });
                    }
                    Dialog::Trust => {
                        egui::ScrollArea::vertical().id_salt("dialog-trust").max_height(max_h - 64.0).auto_shrink([false, false]).show(ui, |ui| {
                            crate::ui::settings::trust(app, ui);
                        });
                    }
                    Dialog::HostStatus => {
                        egui::ScrollArea::vertical().id_salt("dialog-host").max_height(max_h - 64.0).auto_shrink([false, false]).show(ui, |ui| {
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
                        egui::ScrollArea::vertical().id_salt(("dialog-activity", salt)).max_height(max_h - 110.0).auto_shrink([false, false]).show(ui, |ui| {
                            draw_activity_body(app, ui, ctx);
                        });
                    }
                    Dialog::Sources => {
                        if !app.sources.loaded && !app.sources.loading {
                            app.load_sources(ctx);
                        }
                        egui::ScrollArea::vertical().id_salt("dialog-sources").max_height(max_h - 64.0).auto_shrink([false, false]).show(ui, |ui| {
                            crate::ui::sources::draw(app, ui, ctx);
                        });
                    }
                }
            });
        });
    });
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
