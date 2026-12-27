//! Main chat column: top bar (title + tabs), welcome screen, timeline (messages, tool
//! cards, plan, notices, streaming), composer with its popovers (workspace, context,
//! model picker).

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Margin, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Ui, UiBuilder,
};
use serde_json::Value;

use crate::app::{ComposerMode, ItemDraft, NativeApp, SettingsPage, TabKind};
use crate::i18n::{t, tv};
use crate::icons::{self, Icon};
use crate::state::{ChatState, Item, NoticeLevel};
use crate::theme::Palette;
use crate::ui::{alpha, btn_colors, Btn};

pub fn default_model_for_provider(provider: &str) -> &'static str {
    match provider {
        "deepseek" => "deepseek-flash",
        "mock" => "mock-agent",
        "anthropic" => "claude-sonnet-4-5",
        _ => "",
    }
}

pub fn provider_display(provider: &str) -> String {
    match provider {
        "openai-compatible" => "OpenAI-compatible".into(),
        "deepseek" => "DeepSeek".into(),
        "anthropic" => "Anthropic".into(),
        "mock" => "Mock".into(),
        _ => provider.to_string(),
    }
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
            crate::ui::toggle_problems(app);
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
    let composer_h = 134.0_f32.min((rect.height() * 0.55).max(0.0));
    let msgs_rect = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - composer_h));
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
        ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
            egui::ScrollArea::vertical().id_salt("chat-scroll").auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                ui.set_width(ui.available_width());
                draw_timeline(ui, app.theme.palette(), &app.state, &app.settings.model);
            });
        });
    }
    let comp_rect = Rect::from_min_max(pos2(rect.left() + 18.0, rect.bottom() - composer_h + 6.0), pos2(rect.right() - 18.0, rect.bottom() - 12.0));
    draw_composer(app, ui, comp_rect, ctx);
    draw_popups(app, ctx);
}

fn draw_welcome(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let workspace = app.state.workspace.clone();
    let connected = app.state.connection == crate::state::Connection::Connected;
    ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Center)), |ui| {
        ui.add_space((rect.height() * 0.16).clamp(12.0, 90.0));
        let (r, _) = ui.allocate_exact_size(vec2(60.0, 60.0), Sense::hover());
        icons::brand_tile(ui.painter(), pos2(r.center().x - 30.0, r.center().y - 30.0), 60.0, pal);
        ui.add_space(10.0);
        ui.label(RichText::new(t("Tessera makes work reliable.")).size(21.0).color(pal.text).strong());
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
        if app.settings.provider == "mock" {
            // A fresh user lands on the mock provider when no key/profile is
            // configured: make that obvious and offer a one-click path to the
            // Models & API settings page.
            ui.add_space(10.0);
            egui::Frame::new()
                .fill(pal.warning_soft)
                .stroke(Stroke::new(1.0_f32, alpha(pal.warning, 90)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(t("Mock replies — configure a provider in Settings → Models & API"))
                                .size(12.0)
                                .color(pal.text),
                        );
                        if crate::ui::text_button(ui, pal, &t("Configure provider…"), Btn::Soft, true).clicked() {
                            app.model_popup = false;
                            app.ws_popup = false;
                            app.ctx_popup = false;
                            app.settings_open = true;
                            app.settings_page = SettingsPage::Providers;
                            app.refresh_profiles();
                        }
                    });
                });
        }
        let _ = ctx;
    });
}

fn draw_timeline(ui: &mut Ui, pal: &Palette, st: &ChatState, fallback_model: &str) {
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
            Item::User { text, .. } => {
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    egui::Frame::new().fill(pal.user_bubble).corner_radius(CornerRadius::same(14)).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                        ui.set_max_width((ui.available_width() * 0.72).max(120.0));
                        ui.add(egui::Label::new(RichText::new(text).size(13.5).color(Color32::WHITE)).wrap());
                    });
                });
                ui.add_space(6.0);
            }
            Item::Assistant { text, reasoning, usage, elapsed_ms, .. } => {
                draw_assistant(ui, pal, text, reasoning, false);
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
            draw_assistant(ui, pal, &format!("{}▌", buf.text), &buf.reasoning, true);
            ui.add_space(6.0);
        }
    }
    if st.is_busy() {
        ui.horizontal(|ui| {
            ui.spinner();
            let mut s = t("Tessera is working");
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

fn draw_assistant(ui: &mut Ui, pal: &Palette, text: &str, reasoning: &str, streaming: bool) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_max_width((ui.available_width() - 34.0).max(180.0));
            if !reasoning.is_empty() {
                egui::CollapsingHeader::new(RichText::new(t("Reasoning")).size(11.5).color(pal.muted))
                    .id_salt(("reasoning", text.len(), reasoning.len()))
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(reasoning).size(12.0).color(pal.muted)).wrap());
                    });
            }
            egui::Frame::new().fill(pal.assistant_bubble).corner_radius(CornerRadius::same(14)).inner_margin(Margin::symmetric(15, 11)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                crate::ui::markdown::draw(ui, pal, text);
                if streaming && text.is_empty() {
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
    let input_rect = Rect::from_min_max(inner.min, pos2(inner.right(), input_bottom));
    let bar_top = (inner.bottom() - bottom_h).max(input_rect.bottom() + 2.0);

    // Input box. A stable id lets ↑/↓ recall sent prompts before the TextEdit sees the keys
    // (and lets us move the caret to the end of a recalled prompt).
    let composer_id = egui::Id::new("composer-input");
    let focused_prev = ctx.memory(|m| m.has_focus(composer_id));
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
    let mut child = ui.new_child(UiBuilder::new().max_rect(input_rect));
    let input = egui::TextEdit::multiline(&mut app.composer_text)
        .id(composer_id)
        .frame(false)
        .hint_text(RichText::new(t("Send a message… (Enter to send, Shift+Enter for newline)")).color(pal.placeholder).size(13.5))
        .desired_width(input_rect.width())
        .desired_rows(2)
        .font(FontId::proportional(13.5))
        .text_color(pal.text);
    let resp = child.add_sized(input_rect.size(), input);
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
    let enter = resp.has_focus() && ctx.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift && !i.modifiers.alt);
    if enter {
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

    // Workspace chip
    let ws_name = app.workspace_name();
    let ws_label = if ws_name.is_empty() { t("Open workspace…") } else { ws_name };
    let ws_label = crate::ui::truncate_width(bui.painter(), &ws_label, FontId::proportional(11.5), 150.0);
    let (wfill, wfg, wb) = btn_colors(pal, Btn::Subtle);
    let ws_btn = egui::Button::new(RichText::new(format!("▸ {ws_label}")).size(11.5).color(wfg))
        .fill(wfill)
        .stroke(Stroke::new(1.0_f32, wb))
        .corner_radius(CornerRadius::same(7))
        .min_size(vec2(0.0, 24.0));
    let ws_resp =
        bui.add(ws_btn).on_hover_text(if app.state.workspace.is_empty() { t("Workspace folder path").to_string() } else { app.state.workspace.clone() });
    if ws_resp.clicked() {
        app.ws_popup = !app.ws_popup;
        app.model_popup = false;
        app.ctx_popup = false;
        app.ws_path_input = app.state.workspace.clone();
    }
    app.ws_anchor = Some(ws_resp.rect);

    // Task-mode item picker: Inbox (default) + the user's Items. When no custom Item
    // exists yet a one-option dropdown would be noise, so just show the Inbox chip.
    if app.composer_mode == ComposerMode::Task {
        let items = app.state.orch.items.clone();
        if items.is_empty() {
            let resp = crate::ui::pill(&mut bui, pal, &t("Inbox"), pal.text_2, pal.surface_2, pal.border);
            let _ = resp.on_hover_text(t("Tasks are filed under Inbox. Create Items in the right-hand Items panel to group related work."));
        } else {
            let current = app
                .task_item_id
                .as_ref()
                .and_then(|id| items.iter().find(|i| i.get("id").and_then(|v| v.as_str()) == Some(id.as_str())))
                .and_then(|i| i.get("title").and_then(|v| v.as_str()).map(str::to_string));
            let label = current.unwrap_or_else(|| t("Inbox"));
            let mut new_item = false;
            egui::ComboBox::from_id_salt("task-item-combo")
                .selected_text(RichText::new(crate::ui::truncate(&label, 16)).size(11.5).color(pal.text_2))
                .width(120.0)
                .height(24.0)
                .show_ui(&mut bui, |ui| {
                    if ui.selectable_label(app.task_item_id.is_none(), t("Inbox")).clicked() {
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
                    if ui.selectable_label(false, format!("＋ {}", t("New item"))).clicked() {
                        new_item = true;
                    }
                });
            if new_item {
                app.item_modal = Some(ItemDraft { editing_id: None, title: String::new(), goal: String::new(), brief: String::new(), project: String::new() });
            }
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
        let busy = app.state.is_busy() || app.connecting;
        if busy {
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
        } else {
            let has_text = !app.composer_text.trim().is_empty();
            let (fill, fg) = if has_text { (pal.primary, Color32::WHITE) } else { (pal.surface_3, pal.muted) };
            let b = egui::Button::new(RichText::new("↑").size(14.0).color(fg).strong())
                .fill(fill)
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(8))
                .min_size(vec2(30.0, 24.0));
            if ui.add(b).on_hover_text(t("Send")).clicked() && has_text {
                let text = app.composer_text.clone();
                if app.send_prompt(text, ctx) {
                    app.composer_text.clear();
                }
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
        }
        app.model_anchor = Some(mresp.rect);
    });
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
        .or_else(|| settings_window.trim().parse::<u64>().ok())
        .or_else(|| crate::pricing::context_window_for(&st.model_name))
        .unwrap_or(0);
    let pct = if window > 0 { total as f32 / window as f32 } else { 0.0 };
    (total, window, pct)
}

/// The model id the model picker currently targets (explicit field, profile default, or the
/// provider's default model).
fn selected_model_name(app: &NativeApp) -> String {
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
    } else {
        match provider.as_str() {
            "deepseek" => {
                add(&mut out, "deepseek-flash");
                add(&mut out, "deepseek-v4-pro");
            }
            "mock" => {
                add(&mut out, "mock-agent");
                add(&mut out, "mock");
            }
            _ => {}
        }
    }
    if !out.is_empty() {
        add(&mut out, &app.settings.model);
    }
    out
}

// ------------------------------------------------------------------ popups (areas)

fn outside_click(ctx: &egui::Context, anchor: Option<Rect>, popup: Option<Rect>) -> (bool, Option<Pos2>) {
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
}

fn popup_frame(pal: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(12))
        .shadow(egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: pal.shadow_color() })
}

fn draw_model_popup(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.label(RichText::new(t("Provider")).size(11.0).color(pal.muted).strong());
    let mut options: Vec<(String, String)> = vec![
        ("mock".into(), t("Mock (no key)")),
        ("deepseek".into(), "DeepSeek".into()),
        ("openai-compatible".into(), "OpenAI-compatible".into()),
        ("anthropic".into(), "Anthropic".into()),
    ];
    for p in &app.profiles {
        let kind = if p.kind == "anthropic" { "Anthropic" } else { "OpenAI" };
        options.push((format!("profile:{}", p.id), format!("{} · {kind}", p.name)));
    }
    let current = app.settings.provider.clone();
    egui::ComboBox::from_id_salt("model-popup-provider")
        .selected_text(
            RichText::new(options.iter().find(|(v, _)| *v == current).map(|(_, l)| l.clone()).unwrap_or_else(|| provider_display(&current)))
                .size(12.0)
                .color(pal.text),
        )
        .width(ui.available_width())
        .show_ui(ui, |ui| {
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
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if crate::ui::text_button(ui, pal, &t("All settings…"), Btn::Subtle, true).clicked() {
                app.model_popup = false;
                app.settings_open = false;
                app.dialog = Some(crate::app::Dialog::SessionDefaults);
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
            if crate::ui::text_button(ui, pal, &t("Compact now"), Btn::Soft, !app.state.is_busy()).clicked() {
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
