//! Scoped repository dialog body: the Skills view / Settings → Skills manages skill
//! repositories and the Plugins view / Settings → Plugins manages plugin repositories
//! (official presets one-click, multi-select batch, or custom multi-line GitHub URL /
//! local folder input), list the connected repositories of the current scope and
//! refresh / remove them.
//!
//! Remote repositories connect by GitHub URL only — nothing is cloned or fully downloaded;
//! Tea browses their lightweight metadata lazily and downloads only the selected entry on
//! install. Local folders are scanned in place.

use crate::app::NativeApp;
use crate::i18n::{t, tv};
use crate::ui::{alpha, Btn};
use eframe::egui::{self, Align, CornerRadius, FontId, Layout, Margin, RichText, Stroke, Ui};
use tea_workspace::sources::{SCOPE_PLUGINS, SCOPE_SKILLS};

/// Canonical scope (`skills` / `plugins`) for a raw scope string; defaults to skills.
pub fn scope_of(scope: &str) -> &'static str {
    tea_workspace::sources::normalize_scope(scope).unwrap_or(SCOPE_SKILLS)
}

/// True when `scope` is the plugin-repository scope.
pub fn is_plugins_scope(scope: &str) -> bool {
    scope_of(scope) == SCOPE_PLUGINS
}

/// Translated dialog window title / scope entry label for a repository scope.
pub fn scope_title_key(scope: &str) -> &'static str {
    if is_plugins_scope(scope) {
        "Plugin repositories"
    } else {
        "Skill repositories"
    }
}

/// Explanation shown at the top of the dialog for the current scope.
fn scope_description_key(scope: &str) -> &'static str {
    if is_plugins_scope(scope) {
        "Connect plugin repositories from GitHub (https://github.com/owner/repo or owner/repo) or a local folder. They only feed the Plugins panel. Nothing is cloned or fully downloaded when connecting: Tea browses repositories lazily and downloads only the plugin you choose to install."
    } else {
        "Connect skill repositories from GitHub (https://github.com/owner/repo or owner/repo) or a local folder. They only feed the Skills panel. Nothing is cloned or fully downloaded when connecting: Tea browses repositories lazily and downloads only the skill you choose to install."
    }
}

/// Tooltip of the toolbar entry that opens the repository dialog for `scope`.
pub fn scope_entry_tip_key(scope: &str) -> &'static str {
    if is_plugins_scope(scope) {
        "Connect, refresh or remove plugin repositories (GitHub URL or local folder)"
    } else {
        "Connect, refresh or remove skill repositories (GitHub URL or local folder)"
    }
}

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
    let scope = app.sources.scope_id();
    let plugins_scope = is_plugins_scope(scope);
    app.sources.action_rects.clear();
    ui.add(egui::Label::new(RichText::new(t(scope_description_key(scope))).size(11.5).color(pal.muted)).wrap());
    ui.add_space(6.0);

    // ---- connect repositories by GitHub URL / owner/repo / local folder (one per line) ----
    let loading = app.sources.loading;
    let hint = t("One repository per line: GitHub URL (https://…, owner/repo) or local folder path");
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
                    // Name + ecosystem pill on one centred line: reserve the measured pill width
                    // so a long preset name truncates (full name on hover) instead of squeezing
                    // the pill into wrapping.
                    let eco = eco_label(&ecosystem);
                    ui.horizontal_wrapped(|ui| {
                        let spacing = ui.spacing().item_spacing.x;
                        let reserve = eco.map(|label| crate::ui::pill_width(ui, label) + spacing + 4.0).unwrap_or(0.0);
                        let name_max = (ui.available_width() - reserve).max(40.0);
                        let name_show = crate::ui::truncate_width(ui.painter(), &name, FontId::proportional(12.0), name_max);
                        let name_resp = ui.add(egui::Label::new(RichText::new(name_show.clone()).size(12.0).color(pal.text).strong()).selectable(false));
                        if name_show != name {
                            name_resp.on_hover_text(&name);
                        }
                        if let Some(label) = eco {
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
        // The backend only reports the count of the record's own scope.
        let count = if plugins_scope { plugins } else { skills };
        let count_label = if plugins_scope { tv("{n} plugins", &[("n", &count.to_string())]) } else { tv("{n} skills", &[("n", &count.to_string())]) };
        // Remote (URL-only) records keep no local clone: show their repository URL. Local
        // folders show the scanned directory path.
        let location = if remote {
            if url.is_empty() {
                path.clone()
            } else {
                url.clone()
            }
        } else if path.is_empty() {
            url.clone()
        } else {
            path.clone()
        };
        let connecting = in_flight.contains(&url) || in_flight.contains(&id);
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_MD))
            .inner_margin(Margin::same(9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    // Name + ecosystem + origin pills on one centred line: measure both pills
                    // (the ecosystem label is wider than a fixed 60 px allowance) so long names
                    // truncate instead of squeezing a pill into wrapping.
                    let eco = eco_label(&ecosystem);
                    let origin = if remote { t("Remote") } else { t("Local") };
                    ui.horizontal_wrapped(|ui| {
                        let spacing = ui.spacing().item_spacing.x;
                        let mut trailing_w = crate::ui::pill_width(ui, &origin);
                        if let Some(label) = eco {
                            trailing_w += crate::ui::pill_width(ui, label) + spacing;
                        }
                        let name_max = (ui.available_width() - trailing_w - spacing - 4.0).max(40.0);
                        let name_show = crate::ui::truncate_width(ui.painter(), &name, FontId::proportional(12.0), name_max);
                        let name_resp = ui.add(egui::Label::new(RichText::new(name_show.clone()).size(12.0).color(pal.text).strong()).selectable(false));
                        if name_show != name {
                            name_resp.on_hover_text(&name);
                        }
                        if let Some(label) = eco {
                            crate::ui::pill(ui, pal, label, pal.violet, pal.violet_soft, alpha(pal.violet, 70));
                        }
                        crate::ui::pill(ui, pal, &origin, pal.muted, pal.surface_3, pal.border);
                    });
                    ui.add(egui::Label::new(RichText::new(format!("{kind} · {count_label}")).size(11.0).color(pal.muted)).wrap());
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&location, 100)).size(10.5).color(pal.muted)).wrap()).on_hover_text(&location);
                    if remote && count == 0 && !connecting && !loading {
                        ui.add(
                            egui::Label::new(
                                RichText::new(t("Metadata not browsed yet — it loads with the catalog, or press Refresh to fetch it now."))
                                    .size(10.5)
                                    .color(pal.muted),
                            )
                            .wrap(),
                        );
                    }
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
