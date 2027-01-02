//! Agents view: fleet sidebar + main-column detail/new-agent panel.
//!
//! The sidebar lists every discovered agent (Tea / Claude Code / Codex) with live
//! status; the main column shows a normalized conversation, approval cards, a composer
//! for steering/follow-ups and an optional "guide to completion" directive panel.

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, FontId, Layout, Rect, Sense, Stroke, Ui, UiBuilder};
use tea_agents::catalog::{agent_icon_png, find_agent, AGENT_CATALOG};
use tea_agents::types::{AgentEvent, AgentEventKind, AgentStatus, AgentSummary, AgentTimeline, HubCommand, PendingApproval, Provider};

use crate::agents::{
    bus_detail_line, bus_line, bus_status_override, paint_brand_tile, status_color, AgentFilter, AgentMsg, AgentsState, BusPeerView, NEW_AGENT_KEY,
};
use crate::app::NativeApp;
use crate::i18n::{t, tv};
use crate::ui::{self, Btn};

enum Action {
    Select(String),
    NewAgent,
    Back,
    RefreshTimeline,
    ToggleDirective,
    SubmitDirective,
    StopDirective,
    Send { force: bool },
    StopAgent,
    Approval { key: String, request_id: String, decision: String },
    ResumeAgent,
}

fn provider_icon(provider: Provider) -> (&'static str, &'static str) {
    match provider {
        Provider::Claude => {
            let (icon, name) = find_agent("claude").map(|e| (e.icon, e.name)).unwrap_or(("claude", "Claude Code"));
            (icon, name)
        }
        Provider::Codex => {
            let (icon, name) = find_agent("codex").map(|e| (e.icon, e.name)).unwrap_or(("codex", "Codex"));
            (icon, name)
        }
        Provider::Acp => ("claude", "ACP"),
        Provider::Tea => ("tea", "Tea"),
    }
}

fn summary_icon(agent: &AgentSummary) -> (String, String) {
    if agent.provider == Provider::Acp {
        if let Some(e) = agent.agent_id.as_deref().and_then(find_agent) {
            return (e.icon.to_string(), e.name.to_string());
        }
        return ("claude".into(), "ACP".into());
    }
    let (icon, name) = provider_icon(agent.provider);
    (icon.to_string(), name.to_string())
}

fn icon_texture_for(ctx: &egui::Context, state: &mut AgentsState, provider: Provider, icon: &str, name: &str) -> Option<egui::TextureHandle> {
    let _ = name;
    let bytes = if provider == Provider::Tea { None } else { agent_icon_png(icon) };
    crate::agents::brand_texture(ctx, &mut state.icon_textures, &format!("agent:{icon}"), bytes)
}

fn status_label(status: AgentStatus) -> String {
    match status {
        AgentStatus::Working => t("Working"),
        AgentStatus::Idle => t("Idle"),
        AgentStatus::WaitingApproval => t("Needs approval"),
        AgentStatus::WaitingInput => t("Needs input"),
        AgentStatus::Stopped => t("Stopped"),
        AgentStatus::Failed => t("Failed"),
        AgentStatus::Offline => t("History"),
        AgentStatus::Unknown => t("Unknown"),
    }
}

/// Status text for an agent row / detail header: a bus peer blocked on approval or input
/// overrides the locally derived label so the fleet shows that it needs the user.
fn status_label_with_peer(agent: &AgentSummary, peer: Option<&BusPeerView>) -> String {
    match peer.and_then(|p| bus_status_override(&p.status)) {
        Some(key) => t(key),
        None => status_label(agent.status),
    }
}

fn fmt_time(ts: Option<i64>) -> String {
    let Some(ts) = ts.filter(|t| *t > 0) else { return String::new() };
    let now = tea_agents::util::now_secs();
    let d = (now - ts).max(0);
    if d < 60 {
        format!("{d}s")
    } else if d < 3600 {
        format!("{}m", d / 60)
    } else if d < 86_400 {
        format!("{}h", d / 3600)
    } else {
        format!("{}d", d / 86_400)
    }
}

fn chip_button(ui: &mut Ui, pal: &crate::theme::Palette, label: &str, selected: bool, enabled: bool) -> egui::Response {
    let text = egui::RichText::new(label).size(11.5);
    let fg = if selected { pal.primary_ink } else { pal.text_2 };
    let bg = if selected { pal.primary_soft } else { pal.surface };
    let border = if selected { pal.primary } else { pal.border };
    let btn =
        egui::Button::new(text.color(fg)).fill(bg).stroke(Stroke::new(1.0_f32, border)).corner_radius(egui::CornerRadius::same(10)).min_size(vec2(0.0, 22.0));
    ui.add_enabled(enabled, btn)
}

// ------------------------------------------------------------------ sidebar

pub fn draw_sidebar(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    app.agents.clear_sidebar_rects();
    let pal = app.theme.palette();
    let mut action: Option<Action> = None;

    // New agent button
    let (new_rect, new_resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    app.agents.new_rect = Some(new_rect);
    {
        let hovered = new_resp.hovered();
        let fill = if hovered { pal.primary_soft_2 } else { pal.primary_soft };
        ui.painter().rect_filled(new_rect, egui::CornerRadius::same(8), fill);
        ui.painter().rect_stroke(new_rect, egui::CornerRadius::same(8), Stroke::new(1.0_f32, pal.primary), egui::StrokeKind::Inside);
        let color = pal.primary_ink;
        let icon_rect = Rect::from_center_size(pos2(new_rect.left() + 18.0, new_rect.center().y), vec2(14.0, 14.0));
        crate::icons::draw(ui.painter(), icon_rect, crate::icons::Icon::Plus, color);
        ui.painter().text(pos2(icon_rect.right() + 8.0, new_rect.center().y), Align2::LEFT_CENTER, t("New agent"), FontId::proportional(12.5), color);
    }
    ui::accessible_button(&new_resp, t("New agent"));
    if new_resp.clicked() {
        action = Some(Action::NewAgent);
    }
    ui.add_space(8.0);

    // Filter chips (two rows max, wrapped)
    let filter_labels: Vec<(AgentFilter, String, bool)> = AgentFilter::ALL.iter().map(|f| (*f, t(f.label_key()), *f == app.agents.filter)).collect();
    let mut clicked_filter: Option<AgentFilter> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
        for (filter, label, selected) in &filter_labels {
            let text = egui::RichText::new(label).size(11.5);
            let tw = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(11.5), pal.text).size().x;
            let (rect, resp) = ui.allocate_exact_size(vec2(tw + 18.0, 22.0), Sense::click());
            let hovered = resp.hovered();
            let fg = if *selected { pal.primary_ink } else { pal.text_2 };
            let bg = if *selected {
                pal.primary_soft
            } else if hovered {
                pal.surface_2
            } else {
                pal.surface
            };
            let border = if *selected { pal.primary } else { pal.border };
            ui.painter().rect_filled(rect, egui::CornerRadius::same(10), bg);
            ui.painter().rect_stroke(rect, egui::CornerRadius::same(10), Stroke::new(1.0_f32, border), egui::StrokeKind::Inside);
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.5), fg);
            let _ = text;
            ui::accessible_button(&resp, format!("{} ({})", label, filter.key()));
            app.agents.filter_rects.push((*filter, rect));
            if resp.clicked() {
                clicked_filter = Some(*filter);
            }
        }
    });
    if let Some(f) = clicked_filter {
        app.agents.filter = f;
    }
    ui.add_space(4.0);

    // Discovery warnings (Claude/Codex CLI missing / failing)
    for w in app.agents.warnings.iter().take(2).cloned().collect::<Vec<_>>() {
        let text = ui::truncate_width(ui.painter(), &w, FontId::proportional(11.0), (ui.available_width() - 4.0).max(40.0));
        ui.add(egui::Label::new(egui::RichText::new(text).size(11.0).color(pal.warning)).wrap());
    }

    let agents: Vec<AgentSummary> = app.agents.filtered().into_iter().cloned().collect();
    let selected = app.agents.selected.clone();
    let list_top = ui.cursor().top();
    let avail_h = (ui.available_height() - 4.0).max(60.0);
    let list_rect = Rect::from_min_size(pos2(ui.max_rect().left(), list_top), vec2(ui.available_width(), avail_h));
    app.agents.list_rect = Some(list_rect);
    if agents.is_empty() {
        let _ = ui.vertical(|ui| {
            ui.add_space(18.0);
            ui.label(egui::RichText::new(t("No agents yet.")).size(12.5).color(pal.text_2).strong());
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(t("Start Claude Code or Codex with New agent, or run one in your workspace.")).size(11.5).color(pal.muted),
                )
                .wrap(),
            );
        });
        if let Some(a) = action {
            apply_action(app, a, ctx);
        }
        return;
    }

    let mut rows: Vec<(String, Rect)> = Vec::new();
    let mut textures: Vec<Option<egui::TextureHandle>> = Vec::with_capacity(agents.len());
    let mut icons: Vec<(String, String)> = Vec::with_capacity(agents.len());
    for a in &agents {
        let (icon_key, icon_name) = summary_icon(a);
        textures.push(icon_texture_for(ctx, &mut app.agents, a.provider, &icon_key, &icon_name));
        icons.push((icon_key, icon_name));
    }
    // Interop bus state joined by agent key: the live operation line (if any) and the
    // attention status overriding the local label.
    let bus_lines: Vec<Option<String>> = agents.iter().map(|a| app.agents.bus_peers.get(&a.key).and_then(bus_line)).collect();
    let peer_status: Vec<String> = agents.iter().map(|a| status_label_with_peer(a, app.agents.bus_peers.get(&a.key))).collect();
    egui::ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("agents-list").max_height(avail_h).auto_shrink([false, false]).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            for (i, a) in agents.iter().enumerate() {
                let tex = &textures[i];
                let icon_name = icons[i].1.as_str();
                let bus = bus_lines[i].as_deref();
                let status_text = peer_status[i].as_str();
                let row_h = if bus.is_some() { 82.0 } else { 66.0 };
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                let is_sel = selected.as_deref() == Some(a.key.as_str());
                let hovered = resp.hovered();
                let bg = if is_sel {
                    pal.selected
                } else if hovered {
                    pal.surface_2
                } else {
                    Color32::TRANSPARENT
                };
                if bg != Color32::TRANSPARENT {
                    ui.painter().rect_filled(rect.shrink2(vec2(0.0, 2.0)), egui::CornerRadius::same(8), bg);
                }
                if is_sel {
                    ui.painter().rect_stroke(
                        rect.shrink2(vec2(0.0, 2.0)),
                        egui::CornerRadius::same(8),
                        Stroke::new(1.0_f32, pal.primary),
                        egui::StrokeKind::Inside,
                    );
                }
                let icon_rect = Rect::from_min_size(pos2(rect.left() + 7.0, rect.top() + 10.0), vec2(30.0, 30.0));
                paint_brand_tile(ui, icon_rect, pal, tex.as_ref(), icon_name);
                let text_left = icon_rect.right() + 8.0;
                let right = rect.right() - 8.0;
                let max_w = (right - text_left).max(30.0);
                let has_bus = bus.is_some();
                // line 1: status dot + title (+ optional compact bus operation line)
                let title_y = rect.top() + if has_bus { 15.0 } else { 17.0 };
                let dot = pos2(text_left + 3.0, title_y);
                ui.painter().circle_filled(dot, 3.2, status_color(pal, a.status));
                let title = ui::truncate_width(ui.painter(), &a.display_title(), FontId::proportional(12.5), max_w - 12.0);
                ui.painter().text(pos2(text_left + 11.0, title_y), Align2::LEFT_CENTER, title, FontId::proportional(12.5), pal.text);
                if let Some(line) = bus {
                    let line = ui::truncate_width(ui.painter(), line, FontId::proportional(10.5), max_w);
                    ui.painter().text(pos2(text_left, rect.top() + 31.0), Align2::LEFT_CENTER, line, FontId::proportional(10.5), pal.muted);
                }
                // line 2: provider · status · workspace
                let meta_y = rect.top() + if has_bus { 48.0 } else { 35.0 };
                let kind_label = if a.provider == Provider::Acp { icon_name } else { a.provider.display_name() };
                let mut meta = format!("{kind_label} · {status_text}");
                if a.paused {
                    meta.push_str(&format!(" · {}", t("Paused")));
                }
                if !a.workspace_label().is_empty() {
                    meta.push_str(&format!(" · {}", a.workspace_label()));
                }
                let meta = ui::truncate_width(ui.painter(), &meta, FontId::proportional(11.0), max_w);
                ui.painter().text(pos2(text_left, meta_y), Align2::LEFT_CENTER, meta, FontId::proportional(11.0), pal.muted);
                // line 3: snippet + age
                let age = fmt_time(a.updated_at);
                let snippet_max = max_w - if age.is_empty() { 0.0 } else { 34.0 };
                let snippet = ui::truncate_width(ui.painter(), &a.snippet(), FontId::proportional(11.0), snippet_max.max(20.0));
                let snippet_y = rect.top() + if has_bus { 64.0 } else { 52.0 };
                ui.painter().text(pos2(text_left, snippet_y), Align2::LEFT_CENTER, snippet, FontId::proportional(11.0), pal.text_2);
                if !age.is_empty() {
                    ui.painter().text(pos2(right, title_y), Align2::RIGHT_CENTER, age, FontId::proportional(10.5), pal.muted);
                }
                ui::accessible_button(&resp, format!("Agent {} · {} · {}", a.display_title(), a.provider.display_name(), status_text));
                rows.push((a.key.clone(), rect));
                if resp.clicked() {
                    action = Some(Action::Select(a.key.clone()));
                }
            }
        },
    );
    app.agents.row_rects = rows;
    if let Some(a) = action {
        apply_action(app, a, ctx);
    }
}

// ------------------------------------------------------------------ main detail

pub fn draw_detail(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    app.agents.reset_detail_rects();
    app.agents.detail_rect = Some(rect);
    let pal = app.theme.palette();
    ui.painter().rect_filled(rect, 0.0, pal.canvas);
    let Some(selected) = app.agents.selected.clone() else { return };
    if selected == NEW_AGENT_KEY {
        draw_new_form(app, ui, rect, ctx);
        return;
    }
    let Some(agent) = app.agents.agents.iter().find(|a| a.key == selected).cloned() else {
        draw_missing(app, ui, rect, ctx);
        return;
    };
    let timeline: Option<AgentTimeline> = app.agents.timelines.get(&selected).cloned();
    let approvals: Vec<PendingApproval> = app.agents.approvals.iter().filter(|p| p.key == selected).cloned().collect();
    let directive = app.agents.directive_for(&selected).cloned();
    let directive_open = app.agents.directive_open;
    let status_text = app.agents.status.clone();
    let conflict_note: Option<String> = app.agents.conflicts.iter().find(|c| c.agents.iter().any(|k| k == &selected)).map(|c| c.message.clone());
    let peer = app.agents.bus_peers.get(&selected).cloned();
    let bus_text = peer.as_ref().and_then(bus_detail_line);

    let mut action: Option<Action> = None;
    let inner_l = rect.left() + 18.0;
    let inner_r = rect.right() - 18.0;
    let inner_w = (inner_r - inner_l).max(200.0);

    // ---- header ----
    let header = Rect::from_min_size(pos2(inner_l, rect.top() + 12.0), vec2(inner_w, 44.0));
    let mut header_x = inner_l;
    {
        let back = Rect::from_min_size(pos2(header_x, header.top() + 8.0), vec2(28.0, 28.0));
        let resp = ui.interact(back, egui::Id::new("agent-back"), Sense::click());
        crate::ui::paint_icon_button(ui, pal, back, &resp, crate::icons::Icon::Back, false, &t("Back"));
        ui::accessible_button(&resp, t("Back"));
        app.agents.back_rect = Some(back);
        if resp.clicked() {
            action = Some(Action::Back);
        }
        header_x = back.right() + 8.0;
    }
    let (icon_key, icon_name) = summary_icon(&agent);
    let tex = icon_texture_for(ctx, &mut app.agents, agent.provider, &icon_key, &icon_name);
    let icon_rect = Rect::from_min_size(pos2(header_x, header.top() + 5.0), vec2(34.0, 34.0));
    paint_brand_tile(ui, icon_rect, pal, tex.as_ref(), &icon_name);
    let title_left = icon_rect.right() + 10.0;
    let right_buttons_w = 150.0;
    let title_w = (inner_r - title_left - right_buttons_w).max(80.0);
    let title = ui::truncate_width(ui.painter(), &agent.display_title(), FontId::proportional(14.5), title_w);
    ui.painter().text(pos2(title_left, header.top() + 12.0), Align2::LEFT_CENTER, title, FontId::proportional(14.5), pal.text);
    let kind_label = if agent.provider == Provider::Acp { icon_name.as_str() } else { agent.provider.display_name() };
    let mut sub = format!("{kind_label} · {}", status_label_with_peer(&agent, peer.as_ref()));
    if let Some(ws) = &agent.workspace {
        let short = ws.replace('\\', "/");
        let short = short.trim_end_matches('/').rsplit('/').next().unwrap_or(ws.as_str()).to_string();
        sub.push_str(&format!(" · {short}"));
    }
    if let Some(m) = &agent.model {
        if !m.trim().is_empty() {
            sub.push_str(&format!(" · {}", ui::truncate_width(ui.painter(), m, FontId::proportional(11.0), 140.0)));
        }
    }
    let sub = ui::truncate_width(ui.painter(), &sub, FontId::proportional(11.5), title_w);
    ui.painter().text(pos2(title_left, header.top() + 31.0), Align2::LEFT_CENTER, sub, FontId::proportional(11.5), pal.muted);
    // right controls: refresh + stop/interrupt
    let mut bx = inner_r;
    if agent.capabilities.interrupt || agent.capabilities.stop {
        let label = t("Stop");
        let w = ui::button_width(ui, &label);
        bx -= w;
        let r = Rect::from_min_size(pos2(bx, header.top() + 8.0), vec2(w, 28.0));
        let enabled = agent.status.is_busy() || agent.status == AgentStatus::WaitingApproval || agent.status == AgentStatus::WaitingInput || agent.live;
        let resp = ui.scope_builder(UiBuilder::new().max_rect(r), |ui| ui::text_button(ui, pal, &label, Btn::DangerGhost, enabled)).inner;
        app.agents.stop_rect = Some(r);
        if resp.clicked() {
            action = Some(Action::StopAgent);
        }
        bx -= 6.0;
    }
    {
        let r = Rect::from_min_size(pos2(bx - 28.0, header.top() + 8.0), vec2(28.0, 28.0));
        let resp = ui.interact(r, egui::Id::new("agent-refresh"), Sense::click());
        crate::ui::paint_icon_button(ui, pal, r, &resp, crate::icons::Icon::Refresh, false, &t("Refresh"));
        ui::accessible_button(&resp, t("Refresh"));
        if resp.clicked() {
            action = Some(Action::RefreshTimeline);
        }
    }

    // ---- bottom composer + directive geometry ----
    let _ = status_text;
    let guide_h = 34.0;
    let composer_h = 94.0;
    let directive_panel_h = if directive_open { 138.0 } else { 0.0 };
    let bottom_h = composer_h + guide_h + directive_panel_h + 14.0;
    let composer_rect = Rect::from_min_size(pos2(inner_l, rect.bottom() - 12.0 - composer_h), vec2(inner_w, composer_h));
    let guide_rect = Rect::from_min_size(pos2(inner_l, composer_rect.top() - guide_h - 6.0), vec2(inner_w, guide_h));
    let directive_rect = Rect::from_min_size(pos2(inner_l, guide_rect.top() - directive_panel_h - 4.0), vec2(inner_w, directive_panel_h));
    app.agents.composer_rect = Some(composer_rect);

    // ---- compact interop-bus status line (operation + progress + current task) ----
    let mut timeline_top = header.bottom() + 8.0;
    if let Some(line) = &bus_text {
        let show = ui::truncate_width(ui.painter(), line, FontId::proportional(11.0), inner_w);
        ui.painter().text(pos2(inner_l, header.bottom() + 14.0), Align2::LEFT_CENTER, show, FontId::proportional(11.0), pal.muted);
        timeline_top = header.bottom() + 26.0;
    }
    let timeline_bottom = (guide_rect.top() - 6.0).max(timeline_top + 40.0);
    let timeline_rect = Rect::from_min_max(pos2(inner_l, timeline_top), pos2(inner_r, timeline_bottom.min(rect.bottom() - bottom_h)));

    // ---- advisory banner for externally-controlled sessions ----
    let mut tl_top = timeline_rect.top();
    if agent.capabilities.fork_required && agent.provider != Provider::Tea {
        let msg = if agent.provider == Provider::Codex {
            t("This external Codex session will be forked into a Tea-managed copy when you send a message.")
        } else {
            t("This external session is observed read-only. Sending a message takes over a copy and leaves the original untouched.")
        };
        let banner = Rect::from_min_size(pos2(inner_l, tl_top), vec2(inner_w, 30.0));
        ui.painter().rect_filled(banner, egui::CornerRadius::same(8), pal.warning_soft);
        ui.painter().rect_stroke(banner, egui::CornerRadius::same(8), Stroke::new(1.0_f32, pal.warning), egui::StrokeKind::Inside);
        let text = ui::truncate_width(ui.painter(), &msg, FontId::proportional(11.5), inner_w - 16.0);
        ui.painter().text(pos2(banner.left() + 8.0, banner.center().y), Align2::LEFT_CENTER, text, FontId::proportional(11.5), pal.text);
        tl_top = banner.bottom() + 6.0;
    }
    if agent.paused {
        let banner = Rect::from_min_size(pos2(inner_l, tl_top), vec2(inner_w, 34.0));
        ui.painter().rect_filled(banner, egui::CornerRadius::same(8), pal.warning_soft);
        ui.painter().rect_stroke(banner, egui::CornerRadius::same(8), Stroke::new(1.0_f32, pal.warning), egui::StrokeKind::Inside);
        let btn_w = 86.0_f32;
        let note = agent.conflict_note.clone().unwrap_or_else(|| t("Paused"));
        let text = ui::truncate_width(ui.painter(), &note, FontId::proportional(11.5), (inner_w - btn_w - 24.0).max(60.0));
        ui.painter().text(pos2(banner.left() + 8.0, banner.center().y), Align2::LEFT_CENTER, text, FontId::proportional(11.5), pal.text);
        let r = Rect::from_min_size(pos2(banner.right() - btn_w - 4.0, banner.top() + 3.0), vec2(btn_w, 28.0));
        let label = t("Resume");
        let resp = ui.scope_builder(UiBuilder::new().max_rect(r), |ui| ui::text_button(ui, pal, &label, Btn::Primary, true)).inner;
        app.agents.resume_rect = Some(r);
        if resp.clicked() {
            action = Some(Action::ResumeAgent);
        }
        tl_top = banner.bottom() + 6.0;
    } else if let Some(note) = conflict_note {
        // Warn mode (default): both agents keep working; show the overlap without pausing.
        let banner = Rect::from_min_size(pos2(inner_l, tl_top), vec2(inner_w, 34.0));
        ui.painter().rect_filled(banner, egui::CornerRadius::same(8), pal.warning_soft);
        ui.painter().rect_stroke(banner, egui::CornerRadius::same(8), Stroke::new(1.0_f32, pal.warning), egui::StrokeKind::Inside);
        let text = ui::truncate_width(ui.painter(), &note, FontId::proportional(11.5), inner_w - 16.0);
        ui.painter().text(pos2(banner.left() + 8.0, banner.center().y), Align2::LEFT_CENTER, text, FontId::proportional(11.5), pal.text);
        tl_top = banner.bottom() + 6.0;
    }

    // ---- timeline + approvals ----
    let tl_rect = Rect::from_min_max(pos2(inner_l, tl_top), pos2(inner_r, timeline_rect.bottom().max(tl_top + 40.0)));
    let mut send_clicked = false;
    let mut steer_clicked = false;
    let mut draft_changed = false;
    let mut draft = app.agents.draft(&selected).to_string();
    let working = agent.status.is_busy();
    let follow_up = agent.capabilities.follow_up && agent.provider != Provider::Tea;
    {
        ui.scope_builder(UiBuilder::new().max_rect(tl_rect).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_width(tl_rect.width());
            ui.set_max_height(tl_rect.height());
            ui::solid_scroll_style(ui);
            egui::ScrollArea::vertical()
                .scroll_source(crate::ui::wheel_scroll())
                .id_salt(("agent-timeline", selected.as_str()))
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().max(120.0));
                    // approval cards
                    for ap in &approvals {
                        draw_approval_card(ui, pal, ap, &selected, &mut action);
                        ui.add_space(8.0);
                    }
                    match &timeline {
                        None => {
                            ui.add_space(24.0);
                            ui.vertical_centered(|ui| {
                                ui.spinner();
                                ui.label(egui::RichText::new(t("Loading conversation…")).size(12.5).color(pal.muted));
                            });
                        }
                        Some(tl) if tl.events.is_empty() => {
                            ui.add_space(24.0);
                            ui.vertical_centered(|ui| {
                                ui.label(egui::RichText::new(t("No messages yet.")).size(12.5).color(pal.muted));
                            });
                        }
                        Some(tl) => {
                            if tl.truncated {
                                ui.vertical_centered(|ui| {
                                    ui.label(egui::RichText::new(t("Older messages omitted")).size(11.0).color(pal.muted));
                                });
                            }
                            for (i, ev) in tl.events.iter().enumerate() {
                                draw_event(ui, pal, ev, &selected, i);
                                ui.add_space(8.0);
                            }
                        }
                    }
                    let busy_key = ("agent", selected.as_str());
                    if working {
                        let now = ui.input(|i| i.time);
                        let elapsed = ui::working::busy_elapsed(ui.ctx(), busy_key, now);
                        let rotation = ui::working::offset_for(&selected);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui::working::dots(ui, pal.text_2);
                            let full = ui::working::phrase(elapsed, rotation);
                            let shown = ui::truncate_width(ui.painter(), &full, FontId::proportional(11.5), (ui.available_width() - 4.0).max(60.0));
                            let resp = ui.label(egui::RichText::new(&shown).size(11.5).color(pal.muted));
                            if shown != full {
                                resp.on_hover_text(full.as_str());
                            }
                        });
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
                    } else {
                        ui::working::reset_busy(ui.ctx(), busy_key);
                        if agent.status == AgentStatus::WaitingApproval {
                            ui.label(egui::RichText::new(t("Needs approval")).size(11.5).color(pal.warning).strong());
                        }
                    }
                    ui.add_space(6.0);
                });
        });
    }

    // ---- guide row ----
    {
        let sel = directive.as_ref().filter(|d| d.active || d.completed);
        let (g_rect, resp) = (guide_rect, ui.interact(guide_rect, egui::Id::new("agent-guide-row"), Sense::click()));
        app.agents.directive_toggle_rect = Some(g_rect);
        let hovered = resp.hovered();
        ui.painter().rect_filled(g_rect, egui::CornerRadius::same(8), if hovered { pal.surface_2 } else { pal.surface });
        ui.painter().rect_stroke(g_rect, egui::CornerRadius::same(8), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
        let glyph = if directive_open { crate::icons::Icon::ChevronDown } else { crate::icons::Icon::ChevronRight };
        crate::icons::draw(ui.painter(), Rect::from_center_size(pos2(g_rect.left() + 14.0, g_rect.center().y), vec2(12.0, 12.0)), glyph, pal.muted);
        let label = match sel {
            Some(d) if d.completed => format!("{} · {}", t("Auto-guidance"), t("Goal completed")),
            Some(d) if d.active => format!(
                "{} · {}/{} · {}",
                t("Auto-guidance"),
                d.nudges,
                d.max_nudges,
                ui::truncate_width(ui.painter(), &d.goal, FontId::proportional(11.5), (g_rect.width() - 160.0).max(60.0))
            ),
            _ => t("Guide to completion"),
        };
        let label = ui::truncate_width(ui.painter(), &label, FontId::proportional(11.5), g_rect.width() - 46.0);
        ui.painter().text(pos2(g_rect.left() + 26.0, g_rect.center().y), Align2::LEFT_CENTER, label, FontId::proportional(11.5), pal.text_2);
        ui::accessible_button(&resp, t("Guide to completion"));
        let mut stop_guide = false;
        if directive.as_ref().filter(|d| d.active).is_some() {
            let r = Rect::from_min_size(pos2(g_rect.right() - 92.0, g_rect.top() + 4.0), vec2(86.0, 26.0));
            let stop_label = t("Stop guiding");
            let sresp = ui.scope_builder(UiBuilder::new().max_rect(r), |ui| ui::text_button(ui, pal, &stop_label, Btn::DangerGhost, true)).inner;
            if sresp.clicked() {
                stop_guide = true;
            }
        }
        if stop_guide {
            action = Some(Action::StopDirective);
        } else if resp.clicked() {
            action = Some(Action::ToggleDirective);
        }
    }

    // ---- directive panel ----
    if directive_open {
        draw_directive_panel(app, ui, directive_rect, pal, directive.as_ref(), &mut action);
    }

    // ---- composer ----
    {
        ui.scope_builder(UiBuilder::new().max_rect(composer_rect).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_width(composer_rect.width());
            ui.set_height(composer_rect.height());
            egui::Frame::new()
                .fill(pal.surface)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_min_size(vec2(composer_rect.width() - 16.0, composer_rect.height() - 16.0));
                    if follow_up {
                        let resp = ui.add(
                            egui::TextEdit::multiline(&mut draft)
                                .id(egui::Id::new(("agent-composer", selected.as_str())))
                                .frame(false)
                                .hint_text(egui::RichText::new(t("Send a message or guidance…")).size(12.5).color(pal.placeholder))
                                .font(FontId::proportional(12.5))
                                .text_color(pal.text)
                                .desired_width(f32::INFINITY)
                                .desired_rows(2),
                        );
                        if resp.changed() {
                            draft_changed = true;
                        }
                    } else {
                        ui.add(egui::Label::new(egui::RichText::new(t("Tea sessions are answered in Tea Chats.")).size(12.0).color(pal.muted)).wrap());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let has_text = !draft.trim().is_empty();
                        let send_label = t("Send");
                        let send_enabled = follow_up && has_text;
                        let resp = ui::text_button(ui, pal, &send_label, Btn::Primary, send_enabled);
                        app.agents.send_rect = Some(resp.rect);
                        if resp.clicked() {
                            send_clicked = true;
                        }
                        if working && agent.capabilities.steer && agent.capabilities.steer_interrupts {
                            let steer_label = t("Steer now");
                            let resp = ui::text_button(ui, pal, &steer_label, Btn::Soft, has_text);
                            app.agents.steer_rect = Some(resp.rect);
                            if resp.clicked() {
                                steer_clicked = true;
                            }
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let hint: String = if !follow_up {
                                t("Read-only mirror")
                            } else if working && agent.capabilities.steer_interrupts {
                                t("Working — Send queues; Steer now interrupts and sends")
                            } else if working && agent.capabilities.steer {
                                t("Working — Send steers the active turn")
                            } else if working && agent.provider == Provider::Acp {
                                t("Working — Send queues for the next turn")
                            } else if agent.capabilities.fork_required {
                                t("Sending forks a managed copy")
                            } else {
                                String::new()
                            };
                            if !hint.is_empty() {
                                let hint = ui::truncate_width(ui.painter(), &hint, FontId::proportional(11.0), (ui.available_width() - 8.0).max(40.0));
                                ui.label(egui::RichText::new(hint).size(11.0).color(pal.muted));
                            }
                        });
                    });
                });
        });
    }
    if draft_changed {
        *app.agents.draft_mut(&selected) = draft;
    }
    if steer_clicked {
        action = Some(Action::Send { force: true });
    } else if send_clicked {
        action = Some(Action::Send { force: false });
    }

    if let Some(a) = action {
        apply_action(app, a, ctx);
    }
}

fn draw_missing(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let back = Rect::from_min_size(pos2(rect.left() + 18.0, rect.top() + 20.0), vec2(28.0, 28.0));
    let resp = ui.interact(back, egui::Id::new("agent-back-missing"), Sense::click());
    crate::ui::paint_icon_button(ui, pal, back, &resp, crate::icons::Icon::Back, false, &t("Back"));
    app.agents.back_rect = Some(back);
    ui.painter().text(
        pos2(back.right() + 12.0, back.center().y),
        Align2::LEFT_CENTER,
        t("This agent is no longer available."),
        FontId::proportional(13.0),
        pal.text_2,
    );
    if resp.clicked() {
        apply_action(app, Action::Back, ctx);
    }
}

fn draw_event(ui: &mut Ui, pal: &crate::theme::Palette, ev: &AgentEvent, key: &str, idx: usize) {
    let time = fmt_time(ev.timestamp);
    match ev.kind {
        AgentEventKind::User => {
            egui::Frame::new().fill(pal.user_bubble).corner_radius(egui::CornerRadius::same(10)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(t("You")).size(11.0).color(pal.muted).strong());
                    if !time.is_empty() {
                        ui.label(egui::RichText::new(format!("· {time}")).size(10.5).color(pal.muted));
                    }
                });
                ui.add(egui::Label::new(egui::RichText::new(&ev.text).size(12.8).color(pal.text)).wrap().selectable(false));
            });
        }
        AgentEventKind::Assistant => {
            egui::Frame::new().fill(pal.assistant_bubble).corner_radius(egui::CornerRadius::same(10)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(t("Assistant")).size(11.0).color(pal.muted).strong());
                    if let Some(title) = ev.title.as_deref().filter(|t| !t.is_empty()) {
                        ui.label(egui::RichText::new(format!("· {title}")).size(10.5).color(pal.muted));
                    }
                    if !time.is_empty() {
                        ui.label(egui::RichText::new(format!("· {time}")).size(10.5).color(pal.muted));
                    }
                });
                crate::ui::markdown::draw_sized(ui, pal, &ev.text, 12.8);
            });
        }
        AgentEventKind::Reasoning => {
            egui::CollapsingHeader::new(egui::RichText::new(t("Reasoning")).size(11.5).color(pal.muted).italics())
                .id_salt(("agent-reasoning", key, idx, ev.id.as_str()))
                .default_open(false)
                .show(ui, |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(&ev.text).monospace().size(11.3).color(pal.text_2)).wrap().selectable(false));
                });
        }
        AgentEventKind::ToolCall => {
            egui::Frame::new()
                .fill(pal.surface_2)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let title = ev.title.clone().unwrap_or_else(|| t("Tool"));
                    ui.horizontal(|ui| {
                        crate::icons::draw(
                            ui.painter(),
                            Rect::from_min_size(ui.cursor().min + vec2(0.0, 3.0), vec2(12.0, 12.0)),
                            crate::icons::Icon::Code,
                            pal.primary_ink,
                        );
                        ui.add_space(16.0);
                        ui.label(egui::RichText::new(title).size(11.8).color(pal.text).strong());
                        if !time.is_empty() {
                            ui.label(egui::RichText::new(format!("· {time}")).size(10.5).color(pal.muted));
                        }
                    });
                    if !ev.text.trim().is_empty() {
                        ui.add(
                            egui::Label::new(egui::RichText::new(tea_agents::util::truncate_chars(&ev.text, 1200)).monospace().size(11.3).color(pal.text_2))
                                .wrap()
                                .selectable(false),
                        );
                    }
                    if let Some(detail) = ev.detail.as_deref().filter(|d| !d.trim().is_empty()) {
                        ui.add_space(2.0);
                        egui::CollapsingHeader::new(egui::RichText::new(t("Details")).size(10.8).color(pal.muted))
                            .id_salt(("agent-tool-detail", key, idx, ev.id.as_str()))
                            .default_open(false)
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(tea_agents::util::truncate_chars(detail, 6000)).monospace().size(11.0).color(pal.text_2),
                                    )
                                    .wrap()
                                    .selectable(false),
                                );
                            });
                    }
                });
        }
        AgentEventKind::ToolResult => {
            let border = if ev.is_error { pal.danger } else { pal.border };
            egui::Frame::new()
                .fill(pal.surface)
                .stroke(Stroke::new(1.0_f32, border))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let title = ev.title.clone().unwrap_or_else(|| t("Result"));
                    ui.label(egui::RichText::new(title).size(11.3).color(if ev.is_error { pal.danger } else { pal.muted }).strong());
                    ui.add(
                        egui::Label::new(egui::RichText::new(tea_agents::util::truncate_chars(&ev.text, 4000)).monospace().size(11.0).color(if ev.is_error {
                            pal.danger
                        } else {
                            pal.text_2
                        }))
                        .wrap()
                        .selectable(false),
                    );
                });
        }
        AgentEventKind::Notice => {
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(format!("— {} —", tea_agents::util::truncate_chars(&ev.text, 200))).size(10.8).color(pal.muted));
            });
        }
        AgentEventKind::Error => {
            egui::Frame::new().fill(pal.danger_soft).corner_radius(egui::CornerRadius::same(8)).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new(tea_agents::util::truncate_chars(&ev.text, 1500)).size(11.8).color(pal.danger));
            });
        }
        AgentEventKind::Approval => {
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(&ev.text).size(11.0).color(pal.warning));
            });
        }
    }
}

fn draw_approval_card(ui: &mut Ui, pal: &crate::theme::Palette, ap: &PendingApproval, key: &str, action: &mut Option<Action>) {
    egui::Frame::new()
        .fill(pal.warning_soft)
        .stroke(Stroke::new(1.0_f32, pal.warning))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(format!("{} · {}", t("Approval needed"), ap.title)).size(12.0).color(pal.text).strong());
            if !ap.detail.trim().is_empty() {
                ui.add(
                    egui::Label::new(egui::RichText::new(tea_agents::util::truncate_chars(&ap.detail, 800)).monospace().size(11.3).color(pal.text_2)).wrap(),
                );
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let label = t("Approve");
                let r = ui::text_button(ui, pal, &label, Btn::Primary, true);
                if r.clicked() {
                    *action = Some(Action::Approval { key: key.to_string(), request_id: ap.request_id.clone(), decision: "accept".into() });
                }
                let label = t("Deny");
                let r = ui::text_button(ui, pal, &label, Btn::DangerGhost, true);
                if r.clicked() {
                    *action = Some(Action::Approval { key: key.to_string(), request_id: ap.request_id.clone(), decision: "decline".into() });
                }
            });
        });
}

fn draw_directive_panel(
    app: &mut NativeApp,
    ui: &mut Ui,
    rect: Rect,
    pal: &crate::theme::Palette,
    directive: Option<&tea_agents::types::Directive>,
    action: &mut Option<Action>,
) {
    if rect.height() < 60.0 {
        return;
    }
    let mut submit = false;
    {
        ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_width(rect.width());
            egui::Frame::new()
                .fill(pal.surface)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_min_width(rect.width() - 20.0);
                    ui.label(egui::RichText::new(t("Auto-guidance")).size(12.0).color(pal.text).strong());
                    let hint = ui::truncate_width(
                        ui.painter(),
                        &t("Tea keeps nudging on idle until the agent ends its final message with [TEA_DONE]."),
                        FontId::proportional(10.8),
                        (rect.width() - 24.0).max(80.0),
                    );
                    ui.label(egui::RichText::new(hint).size(10.8).color(pal.muted));
                    let edit = egui::TextEdit::singleline(&mut app.agents.directive_goal)
                        .id(egui::Id::new("agent-directive-goal"))
                        .hint_text(egui::RichText::new(t("What should this agent achieve?")).size(12.0).color(pal.placeholder))
                        .font(FontId::proportional(12.0))
                        .text_color(pal.text)
                        .desired_width(f32::INFINITY);
                    ui.add(edit);
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut app.agents.directive_auto, egui::RichText::new(t("Auto-continue on idle")).size(11.5).color(pal.text_2));
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(t("Max nudges")).size(11.5).color(pal.text_2));
                        ui.add(egui::DragValue::new(&mut app.agents.directive_max).range(1..=50).speed(0.2));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let has_goal = !app.agents.directive_goal.trim().is_empty();
                            let label = if directive.is_some_and(|d| d.active) { t("Update guidance") } else { t("Start guiding") };
                            let r = ui::text_button(ui, pal, &label, Btn::Primary, has_goal);
                            app.agents.directive_submit_rect = Some(r.rect);
                            if r.clicked() {
                                submit = true;
                            }
                        });
                    });
                });
        });
    }
    if submit {
        *action = Some(Action::SubmitDirective);
    }
}

// ------------------------------------------------------------------ new agent form

fn draw_new_form(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let mut action: Option<Action> = None;
    let inner_l = rect.left() + 18.0;
    let inner_r = rect.right() - 18.0;

    let back = Rect::from_min_size(pos2(inner_l, rect.top() + 12.0), vec2(28.0, 28.0));
    let resp = ui.interact(back, egui::Id::new("agent-back-new"), Sense::click());
    crate::ui::paint_icon_button(ui, pal, back, &resp, crate::icons::Icon::Back, false, &t("Back"));
    ui::accessible_button(&resp, t("Back"));
    app.agents.back_rect = Some(back);
    if resp.clicked() {
        action = Some(Action::Back);
    }
    ui.painter().text(pos2(back.right() + 10.0, back.center().y), Align2::LEFT_CENTER, t("New agent"), FontId::proportional(15.0), pal.text);

    let form_w = (inner_r - inner_l).min(620.0);
    let form_l = inner_l + ((inner_r - inner_l - form_w) * 0.5).max(0.0);
    let form_top = rect.top() + 56.0;
    let form = Rect::from_min_size(pos2(form_l, form_top), vec2(form_w, (rect.bottom() - form_top - 12.0).max(100.0)));
    let mut launch = false;
    let mut new_cwd = app.agents.new_agent.cwd.clone();
    let mut new_prompt = app.agents.new_agent.prompt.clone();
    let mut new_model = app.agents.new_agent.model.clone();
    let mut new_agent_id = app.agents.new_agent.agent_id.clone();
    let mut pick_provider: Option<Provider> = None;
    let mut pick_permission: Option<String> = None;
    let mut use_current = false;
    let mut choose_workspace = false;

    {
        ui.scope_builder(UiBuilder::new().max_rect(form).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_width(form.width());
            ui::solid_scroll_style(ui);
            egui::ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("agent-new-form").auto_shrink([false, false]).show(ui, |ui| {
                ui.set_width(form.width());
                ui.label(egui::RichText::new(t("Agent type")).size(12.0).color(pal.text_2).strong());
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for provider in [Provider::Claude, Provider::Codex, Provider::Acp] {
                        let (label, desc) = match provider {
                            Provider::Claude => ("Claude Code", "Background session · --bg / --resume"),
                            Provider::Codex => ("Codex", "Tea-managed app-server thread"),
                            Provider::Acp => ("ACP agent", "Any ACP CLI from the catalog"),
                            Provider::Tea => continue,
                        };
                        let w = ((form.width() - 12.0) / 3.0).max(110.0);
                        let (r, resp) = ui.allocate_exact_size(vec2(w, 54.0), Sense::click());
                        let selected = app.agents.new_agent.provider == provider;
                        let bg = if selected {
                            pal.primary_soft
                        } else if resp.hovered() {
                            pal.surface_2
                        } else {
                            pal.surface
                        };
                        let border = if selected { pal.primary } else { pal.border };
                        ui.painter().rect_filled(r, egui::CornerRadius::same(8), bg);
                        ui.painter().rect_stroke(
                            r,
                            egui::CornerRadius::same(8),
                            Stroke::new(if selected { 1.5_f32 } else { 1.0_f32 }, border),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(pos2(r.left() + 10.0, r.top() + 18.0), Align2::LEFT_CENTER, label, FontId::proportional(12.8), pal.text);
                        ui.painter().text(pos2(r.left() + 10.0, r.top() + 37.0), Align2::LEFT_CENTER, desc, FontId::proportional(10.6), pal.muted);
                        ui::accessible_button(&resp, label);
                        app.agents.provider_tab_rects.push((provider, r));
                        if resp.clicked() {
                            pick_provider = Some(provider);
                        }
                    }
                });
                // Local CLI subscription note: whether the selected provider reuses the
                // installed CLI's own login / subscription on this machine.
                if matches!(app.agents.new_agent.provider, Provider::Claude | Provider::Codex) {
                    let want = if app.agents.new_agent.provider == Provider::Claude { "claude" } else { "codex" };
                    let sub = app.cli_subs.as_ref().and_then(|subs| subs.iter().find(|s| s.provider.eq_ignore_ascii_case(want)));
                    if let Some(sub) = sub {
                        let (note, color) = if sub.installed && sub.logged_in {
                            (tv("Reuses your local {name} login (subscription) - no API key needed.", &[("name", &sub.display_name)]), pal.success)
                        } else if sub.installed {
                            (tv("{name} is installed but not signed in - sign in with its CLI first.", &[("name", &sub.display_name)]), pal.warning)
                        } else {
                            (tv("{name} CLI was not found on PATH.", &[("name", &sub.display_name)]), pal.muted)
                        };
                        ui.add_space(6.0);
                        ui.add(egui::Label::new(egui::RichText::new(note).size(11.0).color(color)).wrap());
                    }
                }
                if app.agents.new_agent.provider == Provider::Acp {
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(t("ACP agent")).size(12.0).color(pal.text_2).strong());
                    ui.add_space(4.0);
                    let acp_entries: Vec<&'static tea_agents::catalog::AgentCatalogEntry> = AGENT_CATALOG.iter().filter(|e| e.supports_acp).collect();
                    let current = acp_entries.iter().copied().find(|e| e.id == new_agent_id).or_else(|| acp_entries.first().copied());
                    let current_text = current.map(|e| format!("{} — {}", e.name, e.notes)).unwrap_or_else(|| t("Choose an ACP agent from the catalog."));
                    let mut picked_id: Option<String> = None;
                    egui::ComboBox::from_id_salt("agent-new-acp-select")
                        .selected_text(egui::RichText::new(current_text).size(12.0))
                        .width(form.width() - 8.0)
                        .show_ui(ui, |ui| {
                            for e in &acp_entries {
                                let tex =
                                    crate::agents::brand_texture(ctx, &mut app.agents.icon_textures, &format!("agentpick:{}", e.icon), agent_icon_png(e.icon));
                                let is_sel = new_agent_id == e.id || (new_agent_id.is_empty() && current.map(|c| c.id) == Some(e.id));
                                let clicked = ui
                                    .horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                                        paint_brand_tile(ui, r, pal, tex.as_ref(), e.name);
                                        ui.selectable_label(is_sel, format!("{} — {}", e.name, e.notes)).clicked()
                                    })
                                    .inner;
                                if clicked {
                                    picked_id = Some(e.id.to_string());
                                }
                            }
                        });
                    if let Some(id) = picked_id {
                        new_agent_id = id;
                    }
                    if new_agent_id.trim().is_empty() {
                        if let Some(c) = current {
                            new_agent_id = c.id.to_string();
                        }
                    }
                    ui.add_space(10.0);
                }

                ui.label(egui::RichText::new(t("Workspace")).size(12.0).color(pal.text_2).strong());
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let choose_label = t("Choose workspace");
                    let use_label = t("Use current");
                    let reserve = ui::button_width(ui, &choose_label) + ui::button_width(ui, &use_label) + ui.spacing().item_spacing.x * 2.0 + ui::FIELD_PAD_X;
                    let field_w = (form.width() - reserve).max(120.0);
                    let _ = form_w;
                    let resp = ui::text_field(ui, pal, &mut new_cwd, &t("Workspace path"), field_w, true);
                    let _ = resp;
                    if ui::text_button(ui, pal, &choose_label, Btn::Soft, true).clicked() {
                        choose_workspace = true;
                    }
                    let r = ui::text_button(ui, pal, &use_label, Btn::Soft, app.root_path.is_some() || !app.settings.last_workspace.is_empty());
                    if r.clicked() {
                        use_current = true;
                    }
                });
                ui.add_space(10.0);

                ui.label(egui::RichText::new(t("Prompt")).size(12.0).color(pal.text_2).strong());
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(pal.surface)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut new_prompt)
                                .id(egui::Id::new("agent-new-prompt"))
                                .frame(false)
                                .hint_text(egui::RichText::new(t("What should this agent do?")).size(12.5).color(pal.placeholder))
                                .font(FontId::proportional(12.5))
                                .text_color(pal.text)
                                .desired_width(f32::INFINITY)
                                .desired_rows(5),
                        );
                    });
                ui.add_space(10.0);

                if app.agents.new_agent.provider == Provider::Claude {
                    ui.label(egui::RichText::new(t("Permission mode")).size(12.0).color(pal.text_2).strong());
                    ui.add_space(4.0);
                    let modes = [("acceptEdits", "Accept edits"), ("plan", "Plan (read-only)"), ("auto", "Auto"), ("bypassPermissions", "Bypass permissions")];
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                        for (mode, label) in modes {
                            let selected = app.agents.new_agent.permission == mode;
                            let text = t(label);
                            let shown = if mode == "bypassPermissions" { t("Bypass permissions") } else { text };
                            if chip_button(ui, pal, &shown, selected, true).clicked() {
                                pick_permission = Some(mode.to_string());
                            }
                        }
                    });
                    ui.add_space(10.0);
                }

                if app.agents.new_agent.provider != Provider::Acp {
                    ui.label(egui::RichText::new(t("Model (optional)")).size(12.0).color(pal.text_2).strong());
                    ui.add_space(4.0);
                    let _ = ui::text_field(ui, pal, &mut new_model, "e.g. deepseek/deepseek-v4.1-flash", form.width(), true);
                    ui.add_space(12.0);
                }

                let cwd_ok = !new_cwd.trim().is_empty() && std::path::Path::new(new_cwd.trim()).is_dir();
                let acp_ok = app.agents.new_agent.provider != Provider::Acp || find_agent(new_agent_id.trim()).map(|e| e.supports_acp).unwrap_or(false);
                let can_launch = !new_prompt.trim().is_empty() && cwd_ok && acp_ok;
                if !new_cwd.trim().is_empty() && !cwd_ok {
                    ui.label(egui::RichText::new(t("Workspace not found")).size(11.5).color(pal.danger));
                } else if app.agents.new_agent.provider == Provider::Acp && !acp_ok {
                    ui.label(egui::RichText::new(t("Choose an ACP agent from the catalog.")).size(11.5).color(pal.danger));
                } else if new_prompt.trim().is_empty() {
                    ui.label(egui::RichText::new(t("Enter a prompt to launch this agent.")).size(11.5).color(pal.muted));
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let label = t("Launch");
                    let r = ui::text_button(ui, pal, &label, Btn::Primary, can_launch);
                    app.agents.launch_rect = Some(r.rect);
                    if r.clicked() {
                        launch = true;
                    }
                    let label = t("Cancel");
                    if ui::text_button(ui, pal, &label, Btn::Ghost, true).clicked() {
                        action = Some(Action::Back);
                    }
                });
                ui.add_space(8.0);
                let note = if app.agents.new_agent.provider == Provider::Acp {
                    t("ACP agents run over the Agent Client Protocol; permission requests appear as approval cards.")
                } else {
                    t("Claude Code runs as a background session; Codex runs as a Tea-managed app-server thread.")
                };
                ui.add(egui::Label::new(egui::RichText::new(note).size(11.0).color(pal.muted)).wrap());
                if app.agents.new_agent.provider == Provider::Claude {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(t("Claude Code requires the workspace to be trusted once (run `claude` there and accept)."))
                                .size(11.0)
                                .color(pal.muted),
                        )
                        .wrap(),
                    );
                }
                if app.agents.new_agent.provider == Provider::Acp {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(t("The CLI must be installed on PATH; the session lives while Tea is running.")).size(11.0).color(pal.muted),
                        )
                        .wrap(),
                    );
                }
            });
        });
    }
    if let Some(p) = pick_provider {
        app.agents.new_agent.provider = p;
    }
    if let Some(m) = pick_permission {
        app.agents.new_agent.permission = m;
    }
    if use_current {
        if let Some(root) = app.root_path.as_ref() {
            new_cwd = crate::app::display_path(root);
        } else if !app.settings.last_workspace.is_empty() {
            new_cwd = app.settings.last_workspace.clone();
        }
    }
    app.agents.new_agent.cwd = new_cwd;
    app.agents.new_agent.prompt = new_prompt;
    app.agents.new_agent.model = new_model;
    app.agents.new_agent.agent_id = new_agent_id;
    if choose_workspace {
        app.pick_new_agent_folder();
    }
    if launch {
        app.launch_new_agent(ctx);
        return;
    }
    if let Some(a) = action {
        apply_action(app, a, ctx);
    }
}

// ------------------------------------------------------------------ actions

fn apply_action(app: &mut NativeApp, action: Action, ctx: &egui::Context) {
    match action {
        Action::Select(key) => app.select_agent(&key, ctx),
        Action::NewAgent => app.open_new_agent(ctx),
        Action::Back => app.close_agent_detail(),
        Action::RefreshTimeline => {
            if let Some(key) = app.agents.selected.clone() {
                if key != NEW_AGENT_KEY {
                    app.agent_cmd(HubCommand::LoadTimeline { key }, ctx);
                }
            }
        }
        Action::ToggleDirective => {
            app.agents.directive_open = !app.agents.directive_open;
            if app.agents.directive_open {
                if let Some(key) = app.agents.selected.as_deref() {
                    if let Some(d) = app.agents.directive_for(key).cloned() {
                        app.agents.directive_goal = d.goal;
                        app.agents.directive_auto = d.auto_continue;
                        app.agents.directive_max = d.max_nudges;
                    }
                }
            }
        }
        Action::SubmitDirective => app.set_selected_directive(ctx),
        Action::StopDirective => app.clear_selected_directive(ctx),
        Action::Send { force } => app.send_agent_prompt(force, ctx),
        Action::StopAgent => app.stop_selected_agent(ctx),
        Action::Approval { key, request_id, decision } => app.answer_agent_approval(&key, &request_id, &decision, ctx),
        Action::ResumeAgent => app.resume_selected_agent(ctx),
    }
}

// Keep the handler reachable for tests that inject AgentMsg snapshots without running a worker.
#[allow(dead_code)]
pub fn inject_snapshot(app: &mut NativeApp, snap: tea_agents::types::HubSnapshot) {
    app.handle_agents_msg(AgentMsg::Snapshot(snap));
}

#[allow(dead_code)]
pub fn allowed_filter_keys() -> Vec<&'static str> {
    AgentFilter::ALL.iter().map(|f| f.key()).collect()
}

#[allow(dead_code)]
fn _agent_state_type_check(_s: &AgentsState) {}
