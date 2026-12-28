//! "Skill & plugin repositories" dialog body: connect Claude Code / Codex /
//! DeepSeek repositories (preset one-click, multi-select batch, or custom
//! multi-line URL / local folder input), list connected repositories,
//! refresh / remove them.

use crate::app::NativeApp;
use crate::i18n::{t, tv};
use crate::ui::{alpha, Btn};
use eframe::egui::{self, Align, CornerRadius, FontId, Layout, Margin, RichText, Stroke, Ui};

/// Human-readable label for an ecosystem id; `None` for unknown/empty.
pub fn eco_label(eco: &str) -> Option<&'static str> {
    match eco {
        "claude" => Some("Claude Code"),
        "codex" => Some("Codex"),
        "deepseek" => Some("DeepSeek"),
        "generic" => Some("Generic"),
        _ => None,
    }
}

fn field_str<'a>(v: &'a serde_json::Value, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

/// Parse the multi-line repository input into targets: one per line, trimmed
/// (including a trailing `\r`), empty lines dropped, duplicates removed while
/// preserving the first-seen order.
pub fn parse_targets(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in input.split('\n') {
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty() || out.iter().any(|x| x == line) {
            continue;
        }
        out.push(line.to_string());
    }
    out
}

pub fn draw(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    app.sources.action_rects.clear();
    ui.add(
        egui::Label::new(
            RichText::new(t(
                "Connect Claude Code, Codex and DeepSeek skill & plugin repositories. Connected repositories add installable entries to the Skills and Plugins panels; skills and plugins already installed by those agents on this machine are listed automatically.",
            ))
            .size(11.5)
            .color(pal.muted),
        )
        .wrap(),
    );
    ui.add_space(6.0);

    // ---- connect repositories by URL / owner/repo / local folder (one per line) ----
    let loading = app.sources.loading;
    let hint = t("One repository per line: URL (https://…, owner/repo) or local folder path");
    ui.add(
        egui::TextEdit::multiline(&mut app.sources.add_input)
            .id_salt("sources-add-input")
            .desired_rows(2)
            .desired_width(f32::INFINITY)
            .hint_text(RichText::new(hint).size(12.0).color(pal.placeholder))
            .font(FontId::proportional(12.5))
            .text_color(pal.text)
            .margin(Margin::symmetric(8, 6)),
    );
    ui.add_space(4.0);
    let targets = parse_targets(&app.sources.add_input);
    let mut connect_targets: Option<Vec<String>> = None;
    let mut connect_rect: Option<egui::Rect> = None;
    ui.horizontal(|ui| {
        let label = if targets.len() > 1 { tv("Connect {n}", &[("n", &targets.len().to_string())]) } else { t("Connect") };
        let resp = crate::ui::text_button(ui, pal, &label, Btn::Primary, !loading && !targets.is_empty());
        connect_rect = Some(resp.rect);
        if resp.clicked() {
            connect_targets = Some(targets.clone());
        }
    });
    if let Some(r) = connect_rect {
        app.sources.action_rects.insert("connect".into(), r);
    }
    if let Some(targets) = connect_targets {
        app.add_sources(targets, ctx);
    }
    if let Some(e) = app.sources.error.clone() {
        ui.add_space(3.0);
        ui.add(egui::Label::new(RichText::new(e).size(11.5).color(pal.danger)).wrap());
    }
    if loading {
        ui.add_space(3.0);
        let inflight = app.sources.in_flight.len();
        let text = if inflight > 0 { format!("{} ({inflight})", t("Working…")) } else { t("Working…") };
        ui.label(RichText::new(text).size(11.5).color(pal.muted));
    }

    // ---- official presets (Claude Code / Codex / DeepSeek): multi-select batch connect ----
    ui.add_space(8.0);
    let presets = app.sources.presets.clone();
    let in_flight = app.sources.in_flight.clone();
    let unconnected_ids: Vec<String> = presets
        .iter()
        .filter(|p| !p.get("connected").and_then(|c| c.as_bool()).unwrap_or(false))
        .map(|p| field_str(p, "id").to_string())
        .filter(|id| !id.is_empty())
        .collect();
    let selected_ids: Vec<String> = unconnected_ids.iter().filter(|id| app.sources.selected.contains(*id)).cloned().collect();
    let n_selected = selected_ids.len();
    let all_selected = !unconnected_ids.is_empty() && n_selected == unconnected_ids.len();
    let mut connect_selected = false;
    let mut toggle_all = false;
    let mut toggle_all_rect: Option<egui::Rect> = None;
    let mut connect_selected_rect: Option<egui::Rect> = None;
    ui.horizontal(|ui| {
        // Reserve the measured widths of the two right-aligned batch buttons so the heading
        // truncates instead of colliding with them at narrow dialog widths / long locales.
        let spacing = ui.spacing().item_spacing.x;
        let toggle_label = if all_selected { t("Clear selection") } else { t("Select all") };
        let sel_label = if n_selected == 0 { t("Connect selected") } else { tv("Connect selected ({n})", &[("n", &n_selected.to_string())]) };
        let btns_w = crate::ui::button_width(ui, &toggle_label) + crate::ui::button_width(ui, &sel_label) + 2.0 * spacing + 4.0;
        let head_max = (ui.available_width() - btns_w).max(40.0);
        let head = crate::ui::truncate_width(ui.painter(), &t("Official repositories"), FontId::proportional(12.0), head_max);
        ui.add(egui::Label::new(RichText::new(head).size(12.0).color(pal.text).strong()).selectable(false));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let resp = crate::ui::text_button(ui, pal, &toggle_label, Btn::Ghost, !unconnected_ids.is_empty());
            toggle_all_rect = Some(resp.rect);
            if resp.clicked() {
                toggle_all = true;
            }
            let resp = crate::ui::text_button(ui, pal, &sel_label, Btn::Soft, !loading && n_selected > 0);
            connect_selected_rect = Some(resp.rect);
            if resp.clicked() {
                connect_selected = true;
            }
        });
    });
    if let Some(r) = toggle_all_rect {
        app.sources.action_rects.insert("select-all".into(), r);
    }
    if let Some(r) = connect_selected_rect {
        app.sources.action_rects.insert("connect-selected".into(), r);
    }
    ui.add_space(3.0);
    let mut toggle_id: Option<String> = None;
    let mut connect_url: Option<String> = None;
    let mut preset_action_rects: Vec<(String, egui::Rect)> = Vec::new();
    for p in &presets {
        let id = field_str(p, "id").to_string();
        let name = field_str(p, "name").to_string();
        let url = field_str(p, "url").to_string();
        let target = if url.is_empty() { id.clone() } else { url.clone() };
        let ecosystem = field_str(p, "ecosystem").to_string();
        let description = field_str(p, "description").to_string();
        let connected = p.get("connected").and_then(|c| c.as_bool()).unwrap_or(false);
        let selected = app.sources.selected.contains(&id);
        let connecting = !connected && (in_flight.contains(&url) || in_flight.contains(&id));
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_MD))
            .inner_margin(Margin::same(9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(egui::Label::new(RichText::new(&name).size(12.0).color(pal.text).strong()).selectable(false));
                        if let Some(label) = eco_label(&ecosystem) {
                            crate::ui::pill(ui, pal, label, pal.violet, pal.violet_soft, alpha(pal.violet, 70));
                        }
                    });
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&description, 120)).size(11.0).color(pal.muted)).wrap());
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&url, 90)).size(10.5).color(pal.muted)).wrap());
                    ui.add_space(3.0);
                    ui.horizontal_wrapped(|ui| {
                        if connected {
                            crate::ui::pill(ui, pal, &t("Connected"), pal.success, pal.success_soft, alpha(pal.success, 70));
                        } else if connecting {
                            crate::ui::pill(ui, pal, &t("Connecting…"), pal.warning, pal.warning_soft, alpha(pal.warning, 70));
                        } else {
                            let sel_label = if selected { t("Selected") } else { t("Select") };
                            let sel_kind = if selected { Btn::Soft } else { Btn::Ghost };
                            let sel_resp = crate::ui::text_button(ui, pal, &sel_label, sel_kind, true);
                            preset_action_rects.push((format!("preset-select:{id}"), sel_resp.rect));
                            if sel_resp.clicked() {
                                toggle_id = Some(id.clone());
                            }
                            let conn_resp = crate::ui::text_button(ui, pal, &t("Connect"), Btn::Soft, !loading);
                            preset_action_rects.push((format!("preset-connect:{id}"), conn_resp.rect));
                            if conn_resp.clicked() {
                                connect_url = Some(target.clone());
                            }
                        }
                    });
                });
            });
        ui.add_space(3.0);
    }
    for (key, rect) in preset_action_rects {
        app.sources.action_rects.insert(key, rect);
    }
    if let Some(id) = toggle_id {
        if !app.sources.selected.remove(&id) {
            app.sources.selected.insert(id);
        }
    }
    if toggle_all {
        if all_selected {
            app.sources.selected.clear();
        } else {
            for id in &unconnected_ids {
                app.sources.selected.insert(id.clone());
            }
        }
    }
    if connect_selected {
        let urls: Vec<String> = presets
            .iter()
            .filter(|p| selected_ids.iter().any(|s| s == field_str(p, "id")))
            .map(|p| {
                let url = field_str(p, "url");
                if url.is_empty() {
                    field_str(p, "id").to_string()
                } else {
                    url.to_string()
                }
            })
            .filter(|u| !u.is_empty())
            .collect();
        app.add_sources(urls, ctx);
        for id in &selected_ids {
            app.sources.selected.remove(id);
        }
    }
    if let Some(url) = connect_url {
        app.add_sources(vec![url], ctx);
    }

    // ---- connected repositories ----
    ui.add_space(6.0);
    ui.label(RichText::new(t("Connected repositories")).size(12.0).color(pal.text).strong());
    ui.add_space(3.0);
    let list = app.sources.list.clone();
    if list.is_empty() {
        ui.add(egui::Label::new(RichText::new(t("No repositories connected yet.")).size(11.5).color(pal.muted)).wrap());
    }
    let mut refresh_id: Option<String> = None;
    let mut remove_id: Option<String> = None;
    for s in &list {
        let id = field_str(s, "id").to_string();
        let name = field_str(s, "name").to_string();
        let url = field_str(s, "url").to_string();
        let ecosystem = field_str(s, "ecosystem").to_string();
        let kind = field_str(s, "kind").to_string();
        let path = field_str(s, "path").to_string();
        let remote = s.get("remote").and_then(|r| r.as_bool()).unwrap_or(false);
        let skills = s.get("skills").and_then(|x| x.as_u64()).unwrap_or(0);
        let plugins = s.get("plugins").and_then(|x| x.as_u64()).unwrap_or(0);
        let connecting = in_flight.contains(&url) || in_flight.contains(&id);
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_MD))
            .inner_margin(Margin::same(9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let name_show = crate::ui::truncate_width(ui.painter(), &name, FontId::proportional(12.0), (ui.available_width() - 60.0).max(40.0));
                        ui.add(egui::Label::new(RichText::new(name_show).size(12.0).color(pal.text).strong()).selectable(false)).on_hover_text(&name);
                        if let Some(label) = eco_label(&ecosystem) {
                            crate::ui::pill(ui, pal, label, pal.violet, pal.violet_soft, alpha(pal.violet, 70));
                        }
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{kind} · {skills} skills · {plugins} plugins · {}", if remote { "git" } else { "local" }))
                                .size(11.0)
                                .color(pal.muted),
                        )
                        .wrap(),
                    );
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&path, 90)).size(10.5).color(pal.muted)).wrap());
                    ui.add_space(3.0);
                    ui.horizontal_wrapped(|ui| {
                        if connecting {
                            crate::ui::pill(ui, pal, &t("Connecting…"), pal.warning, pal.warning_soft, alpha(pal.warning, 70));
                        }
                        if crate::ui::text_button(ui, pal, &t("Refresh"), Btn::Ghost, !loading).clicked() {
                            refresh_id = Some(id.clone());
                        }
                        if crate::ui::text_button(ui, pal, &t("Remove"), Btn::DangerGhost, !loading).clicked() {
                            remove_id = Some(id.clone());
                        }
                    });
                });
            });
        ui.add_space(3.0);
    }
    if let Some(id) = refresh_id {
        app.refresh_source(&id, ctx);
    }
    if let Some(id) = remove_id {
        app.remove_source(&id, ctx);
    }
}
