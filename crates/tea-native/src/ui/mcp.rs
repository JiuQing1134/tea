//! Settings → MCP services: installed MCP servers (user / trusted project / plugin
//! provided) with add/edit/enable/disable/delete/test controls, plus the marketplace
//! browser for the Claude Code, Codex and DeepSeek ecosystems.
//!
//! All configuration mutations go through `tea_config::mcp_config` (atomic writes to
//! `<config dir>/mcp_config.toml`); marketplace installs go through
//! `tea_workspace::mcp_market::install_market_entry_opts`. Connection tests and market
//! listings run on background workers (`NativeApp::test_mcp_server` /
//! `NativeApp::load_mcp_market`) so the UI thread never blocks on network or an MCP
//! server. Secret values (env, headers, OAuth client secret) are always rendered as
//! password fields and never logged.

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, Sense, Stroke, Ui};
use std::collections::HashSet;

use crate::app::{McpInstalledRow, McpSource, McpTab, McpTestResult, NativeApp};
use crate::i18n::{t, tv};
use crate::icons::Icon;
use crate::theme::Palette;
use crate::ui::Btn;

fn record(rects: &mut Vec<(String, Rect)>, key: impl Into<String>, rect: Rect) {
    rects.push((key.into(), rect));
}

/// Display name of a marketplace ecosystem (proper nouns, not translated).
fn eco_display(eco: &str) -> &'static str {
    match tea_workspace::mcp_market::normalize_market_ecosystem(eco) {
        Some("codex") => "Codex",
        Some("deepseek") => "DeepSeek",
        Some(_) => "Claude Code",
        None => "",
    }
}

/// Rounded chip used for tabs / transport / ecosystem selectors and form choice rows.
fn seg_chip(ui: &mut Ui, pal: &Palette, label: &str, active: bool) -> egui::Response {
    let font = FontId::proportional(12.5);
    let text_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::PLACEHOLDER).size().x;
    let w = 14.0 + text_w + 14.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click());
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
    ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), fill);
    let stroke = if active || pressed {
        Stroke::new(1.0_f32, pal.primary_ink)
    } else if hovered {
        Stroke::new(1.0_f32, pal.border_strong)
    } else {
        Stroke::new(1.0_f32, pal.border)
    };
    ui.painter().rect_stroke(rect, CornerRadius::same(crate::ui::R_MD), stroke, egui::StrokeKind::Inside);
    let fg = if active || pressed { pal.primary_ink } else { pal.text };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, font, fg);
    if hovered || pressed {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Custom pill switch for enabling / disabling a user MCP server.
fn toggle_switch(ui: &mut Ui, pal: &Palette, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(34.0, 20.0), Sense::click());
    crate::ui::accessible_button(&resp, t(if on { "Enabled" } else { "Disabled" }));
    let hovered = resp.hovered() || resp.is_pointer_button_down_on();
    let track = if on {
        if hovered {
            crate::ui::mix(pal.primary, Color32::BLACK, 0.12)
        } else {
            pal.primary
        }
    } else if hovered {
        pal.border_strong
    } else {
        pal.surface_3
    };
    ui.painter().rect_filled(rect, CornerRadius::same(255), track);
    ui.painter().rect_stroke(rect, CornerRadius::same(255), Stroke::new(1.0_f32, if on { track } else { pal.border }), egui::StrokeKind::Inside);
    let knob_r = 7.0_f32;
    let cx = if on { rect.right() - 3.0 - knob_r } else { rect.left() + 3.0 + knob_r };
    ui.painter().circle_filled(pos2(cx, rect.center().y), knob_r, Color32::WHITE);
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Password-masked single-line field (28 px tall like `ui::text_field`) for env values,
/// HTTP header values and the OAuth client secret.
fn password_field(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str, width: f32) -> egui::Response {
    ui.add(
        egui::TextEdit::singleline(value)
            .password(true)
            .hint_text(RichText::new(hint).size(12.0).color(pal.placeholder))
            .desired_width(width)
            .font(FontId::monospace(12.0))
            .text_color(pal.text)
            .margin(Margin::symmetric(8, 5))
            .min_size(vec2(0.0, 28.0))
            .vertical_align(Align::Center),
    )
}

fn multiline_field(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str, width: f32, rows: usize) -> egui::Response {
    ui.add(
        egui::TextEdit::multiline(value)
            .hint_text(RichText::new(hint).size(12.0).color(pal.placeholder))
            .desired_width(width)
            .desired_rows(rows)
            .font(FontId::monospace(12.0))
            .text_color(pal.text)
            .margin(Margin::symmetric(8, 5)),
    )
}

fn field_label(ui: &mut Ui, pal: &Palette, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(11.5).color(pal.text_2)).selectable(false));
    ui.add_space(2.0);
}

fn danger_banner(ui: &mut Ui, pal: &Palette, msg: &str) {
    egui::Frame::new()
        .fill(pal.danger_soft)
        .stroke(Stroke::new(1.0_f32, crate::ui::alpha(pal.danger, 70)))
        .corner_radius(CornerRadius::same(crate::ui::R_MD))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(msg).size(11.5).color(pal.danger)).wrap());
        });
}

/// Page body for `SettingsPage::Mcp` (drawn inside the settings sheet's scroll area).
pub(crate) fn draw_page(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let mut rects: Vec<(String, Rect)> = Vec::new();
    let mut clicked_tab: Option<McpTab> = None;
    let mut add_clicked = false;
    let mut refresh_clicked = false;

    // Toolbar: segmented Installed / Marketplace tabs, right-aligned refresh + Add button.
    ui.horizontal(|ui| {
        for (tab, label, key) in [(McpTab::Installed, "Installed", "mcp_tab_installed"), (McpTab::Market, "Marketplace", "mcp_tab_market")] {
            let active = app.mcp.tab == tab;
            let resp = seg_chip(ui, pal, &t(label), active);
            record(&mut rects, key, resp.rect);
            if resp.clicked() && !active {
                clicked_tab = Some(tab);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if app.mcp.tab == McpTab::Installed {
                let label = t("Add MCP server");
                let resp = crate::ui::text_button(ui, pal, &label, Btn::Primary, true);
                record(&mut rects, "mcp_add", resp.rect);
                if resp.clicked() {
                    add_clicked = true;
                }
            }
            let resp = crate::ui::refresh_icon_button(ui, pal, 26.0, t("Refresh"), "mcp-refresh");
            record(&mut rects, "mcp_refresh", resp.rect);
            if resp.clicked() {
                refresh_clicked = true;
            }
        });
    });
    if !app.mcp.config_path.is_empty() {
        let line = format!("{}: {}", t("Config file"), app.mcp.config_path);
        let max_w = ui.available_width().max(60.0);
        let shown = crate::ui::truncate_width(ui.painter(), &line, FontId::proportional(11.0), max_w);
        let resp = ui.add(egui::Label::new(RichText::new(shown.clone()).size(11.0).color(pal.muted)).selectable(false));
        if shown != line {
            resp.on_hover_text(&line);
        }
    }
    ui.add_space(8.0);

    if let Some(tab) = clicked_tab {
        app.select_mcp_tab(tab, ctx);
    }
    if add_clicked && app.mcp.form.is_none() {
        app.start_add_mcp();
    }
    if refresh_clicked {
        app.refresh_mcp(ctx);
    }

    match app.mcp.tab {
        McpTab::Installed => installed_panel(app, ui, ctx, &mut rects),
        McpTab::Market => market_panel(app, ui, ctx, &mut rects),
    }
    app.mcp.action_rects = rects.into_iter().collect();
}

// ------------------------------------------------------------------ installed tab

fn installed_panel(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, rects: &mut Vec<(String, Rect)>) {
    let pal = app.theme.palette();
    if let Some(err) = app.mcp.installed_error.clone() {
        danger_banner(ui, pal, &err);
        ui.add_space(6.0);
    }
    if app.mcp.form.is_some() {
        draw_form(app, ui, rects);
        ui.add_space(8.0);
    }
    let rows = app.mcp.installed.clone();
    if rows.is_empty() && app.mcp.form.is_none() {
        ui.add(
            egui::Label::new(
                RichText::new(t("No MCP servers configured yet. Add one manually or install one from the Marketplace.")).size(12.0).color(pal.muted),
            )
            .wrap(),
        );
        return;
    }
    let mut toggle: Option<(String, bool)> = None;
    let mut test: Option<String> = None;
    let mut edit: Option<String> = None;
    let mut delete_arm: Option<String> = None;
    let mut delete_do: Option<String> = None;
    let mut delete_cancel = false;

    for row in &rows {
        let name = row.name().to_string();
        draw_installed_row(app, ui, pal, row, &name, rects, &mut toggle, &mut test, &mut edit, &mut delete_arm, &mut delete_do, &mut delete_cancel);
        ui.add_space(6.0);
    }

    if let Some((name, enabled)) = toggle {
        app.toggle_mcp_server(&name, enabled);
    }
    if let Some(name) = test {
        app.test_mcp_server(&name, ctx);
    }
    if let Some(name) = edit {
        app.start_edit_mcp(&name);
    }
    if let Some(name) = delete_arm {
        app.mcp.confirm_delete = Some(name);
    }
    if delete_cancel {
        app.mcp.confirm_delete = None;
    }
    if let Some(name) = delete_do {
        app.delete_mcp_server(&name);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_installed_row(
    app: &NativeApp,
    ui: &mut Ui,
    pal: &Palette,
    row: &McpInstalledRow,
    name: &str,
    rects: &mut Vec<(String, Rect)>,
    toggle: &mut Option<(String, bool)>,
    test: &mut Option<String>,
    edit: &mut Option<String>,
    delete_arm: &mut Option<String>,
    delete_do: &mut Option<String>,
    delete_cancel: &mut bool,
) {
    let running = matches!(app.mcp.test_results.get(name), Some(McpTestResult::Running));
    let confirming_delete = app.mcp.confirm_delete.as_deref() == Some(name);
    let card = egui::Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_MD))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                // Row 1: server name + enable/disable switch (user servers only).
                ui.horizontal(|ui| {
                    let spacing = ui.spacing().item_spacing.x;
                    let toggle_w = if row.is_user() { 34.0 + spacing } else { 0.0 };
                    let name_max = (ui.available_width() - toggle_w - spacing - 4.0).max(48.0);
                    let shown = crate::ui::truncate_width(ui.painter(), name, FontId::proportional(13.0), name_max);
                    let name_resp =
                        ui.add(egui::Label::new(RichText::new(shown.clone()).size(13.0).color(pal.text).strong()).selectable(false)).on_hover_text(name);
                    let _ = name_resp;
                    if row.is_user() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let on = row.entry.enabled;
                            let resp = toggle_switch(ui, pal, on);
                            record(rects, format!("mcp_toggle:{name}"), resp.rect);
                            let resp = resp.on_hover_text(t(if on { "Enabled" } else { "Disabled" }));
                            if resp.clicked() {
                                *toggle = Some((name.to_string(), !on));
                            }
                        });
                    }
                });
                // Row 2: transport / source / status pills.
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    crate::ui::pill(ui, pal, row.transport(), pal.primary_ink, pal.primary_soft, pal.primary_soft_2);
                    match &row.source {
                        McpSource::User => {
                            crate::ui::pill(ui, pal, &t("User"), pal.text_2, pal.surface, pal.border);
                        }
                        McpSource::Project => {
                            crate::ui::pill(ui, pal, &t("Project"), pal.text_2, pal.surface, pal.border);
                        }
                        McpSource::Plugin(plugin) => {
                            let label = tv("Plugin: {name}", &[("name", plugin)]);
                            crate::ui::pill(ui, pal, &label, pal.violet, pal.violet_soft, crate::ui::alpha(pal.violet, 70));
                        }
                    }
                    if row.entry.enabled {
                        crate::ui::pill(ui, pal, &t("Enabled"), pal.success, pal.success_soft, crate::ui::alpha(pal.success, 60));
                    } else {
                        crate::ui::pill(ui, pal, &t("Disabled"), pal.warning, pal.warning_soft, crate::ui::alpha(pal.warning, 60));
                    }
                    if row.error.is_some() {
                        crate::ui::pill(ui, pal, &t("Error"), pal.danger, pal.danger_soft, crate::ui::alpha(pal.danger, 60));
                    }
                });
                // Summary: command + args or URL (full text on hover).
                let summary = row.summary();
                if !summary.trim().is_empty() {
                    let max_w = ui.available_width().max(40.0);
                    let shown = crate::ui::truncate_width(ui.painter(), &summary, FontId::monospace(11.0), max_w);
                    let resp = ui
                        .add(egui::Label::new(RichText::new(shown.clone()).font(FontId::monospace(11.0)).color(pal.text_2)).selectable(false))
                        .on_hover_text(&summary);
                    let _ = resp;
                }
                // Metadata line: names only (never env/header values).
                let mut meta: Vec<String> = Vec::new();
                if !row.entry.env.is_empty() {
                    meta.push(format!("env: {}", row.entry.env.keys().cloned().collect::<Vec<_>>().join(", ")));
                }
                if !row.entry.headers.is_empty() {
                    meta.push(format!("headers: {}", row.entry.headers.keys().cloned().collect::<Vec<_>>().join(", ")));
                }
                if !row.entry.pass_env.is_empty() {
                    meta.push(format!("pass_env: {}", row.entry.pass_env.join(", ")));
                }
                if let Some(cwd) = row.entry.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                    meta.push(format!("cwd: {cwd}"));
                }
                if let Some(tools) = row.entry.allow_tools.as_ref().filter(|v| !v.is_empty()) {
                    meta.push(format!("allow_tools: {}", tools.join(", ")));
                }
                if let Some(ms) = row.entry.timeout_ms {
                    meta.push(format!("timeout: {ms} ms"));
                }
                if !meta.is_empty() {
                    let text = meta.join(" · ");
                    let max_w = ui.available_width().max(40.0);
                    let shown = crate::ui::truncate_width(ui.painter(), &text, FontId::proportional(10.5), max_w);
                    let resp = ui.add(egui::Label::new(RichText::new(shown.clone()).size(10.5).color(pal.muted)).selectable(false));
                    if shown != text {
                        resp.on_hover_text(&text);
                    }
                }
                match &row.source {
                    McpSource::Plugin(plugin) => {
                        ui.add(
                            egui::Label::new(RichText::new(tv("Managed by plugin {plugin} (read-only)", &[("plugin", plugin)])).size(11.0).color(pal.violet))
                                .wrap(),
                        );
                    }
                    McpSource::Project => {
                        ui.add(egui::Label::new(RichText::new(t("Read-only: trusted project config")).size(11.0).color(pal.muted)).wrap());
                    }
                    McpSource::User => {}
                }
                if let Some(err) = &row.error {
                    ui.add(egui::Label::new(RichText::new(err).size(11.5).color(pal.danger)).wrap());
                }
                // Test result.
                if let Some(res) = app.mcp.test_results.get(name) {
                    ui.add_space(3.0);
                    match res {
                        McpTestResult::Running => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new(t("Testing…")).size(11.0).color(pal.muted));
                            });
                        }
                        McpTestResult::Connected { transport, tools, server_info } => {
                            ui.horizontal_wrapped(|ui| {
                                crate::ui::pill(
                                    ui,
                                    pal,
                                    &tv("Connected — {n} tool(s)", &[("n", &tools.len().to_string())]),
                                    pal.success,
                                    pal.success_soft,
                                    crate::ui::alpha(pal.success, 60),
                                );
                                if let Some(info) = server_info {
                                    let label = info.get("name").and_then(|v| v.as_str()).map(|n| {
                                        let ver = info.get("version").and_then(|v| v.as_str()).unwrap_or("").trim();
                                        if ver.is_empty() {
                                            format!("{n} ({transport})")
                                        } else {
                                            format!("{n} {ver} ({transport})")
                                        }
                                    });
                                    if let Some(label) = label {
                                        ui.label(RichText::new(label).size(11.0).color(pal.muted));
                                    }
                                }
                            });
                            if tools.is_empty() {
                                ui.add(egui::Label::new(RichText::new(t("No tools reported by this server.")).size(11.0).color(pal.muted)).wrap());
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    for tool in tools {
                                        let base = if tool.full_name.is_empty() { tool.name.clone() } else { tool.full_name.clone() };
                                        let label = if tool.exposed { base } else { format!("{} ({})", base, t("filtered")) };
                                        let pill = crate::ui::pill(ui, pal, &label, pal.text_2, pal.surface, pal.border);
                                        if !tool.description.is_empty() {
                                            pill.on_hover_text(&tool.description);
                                        }
                                    }
                                });
                            }
                        }
                        McpTestResult::Failed(err) => {
                            ui.add(egui::Label::new(RichText::new(tv("Connection failed: {error}", &[("error", err)])).size(11.5).color(pal.danger)).wrap());
                        }
                    }
                }
                // Actions.
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if row.error.is_none() {
                        let test_label = t(if running { "Testing…" } else { "Test" });
                        let resp = crate::ui::text_button(ui, pal, &test_label, Btn::Soft, !running);
                        record(rects, format!("mcp_test:{name}"), resp.rect);
                        if resp.clicked() && !running {
                            *test = Some(name.to_string());
                        }
                    }
                    if row.is_user() {
                        if confirming_delete {
                            ui.label(RichText::new(tv("Delete MCP server `{name}`?", &[("name", name)])).size(11.5).color(pal.danger));
                            let resp = crate::ui::text_button(ui, pal, &t("Confirm delete"), Btn::Danger, true);
                            record(rects, format!("mcp_confirm_delete:{name}"), resp.rect);
                            if resp.clicked() {
                                *delete_do = Some(name.to_string());
                            }
                            let resp = crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true);
                            record(rects, format!("mcp_cancel_delete:{name}"), resp.rect);
                            if resp.clicked() {
                                *delete_cancel = true;
                            }
                        } else {
                            let resp = crate::ui::text_button(ui, pal, &t("Edit"), Btn::Ghost, true);
                            record(rects, format!("mcp_edit:{name}"), resp.rect);
                            if resp.clicked() {
                                *edit = Some(name.to_string());
                            }
                            let resp = crate::ui::text_button(ui, pal, &t("Delete"), Btn::DangerGhost, true);
                            record(rects, format!("mcp_delete:{name}"), resp.rect);
                            if resp.clicked() {
                                *delete_arm = Some(name.to_string());
                            }
                        }
                    }
                });
            });
        });
    record(rects, format!("mcp_row:{name}"), card.response.rect);
}

// ------------------------------------------------------------------ add / edit form

fn draw_kv_rows(ui: &mut Ui, pal: &Palette, rows: &mut Vec<(String, String)>, header: bool, salt: &str, width: f32, rects: &mut Vec<(String, Rect)>) {
    let spacing = ui.spacing().item_spacing.x;
    let key_w = (width * 0.36).clamp(90.0, 150.0);
    let val_w = (width - key_w - 22.0 - spacing * 2.0).max(80.0);
    let key_hint = if header { "HEADER" } else { "NAME" };
    let mut remove: Option<usize> = None;
    for (i, (k, v)) in rows.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            crate::ui::text_field(ui, pal, k, key_hint, key_w, true);
            password_field(ui, pal, v, "VALUE", val_w);
            if crate::ui::icon_button(ui, pal, Icon::Close, 20.0, false, t("Remove")).clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        rows.remove(i);
    }
    let add_label = format!("+ {}", t(if header { "Add header" } else { "Add environment variable" }));
    let resp = crate::ui::text_button(ui, pal, &add_label, Btn::Ghost, true);
    record(rects, format!("{salt}_add"), resp.rect);
    if resp.clicked() {
        rows.push((String::new(), String::new()));
    }
}

fn draw_form(app: &mut NativeApp, ui: &mut Ui, rects: &mut Vec<(String, Rect)>) {
    let pal = app.theme.palette();
    let (save, cancel) = {
        let Some(draft) = app.mcp.form.as_mut() else { return };
        let mut save = false;
        let mut cancel = false;
        let title = t(if draft.editing.is_some() { "Edit MCP server" } else { "Add MCP server" });
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border_strong))
            .corner_radius(CornerRadius::same(crate::ui::R_LG))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.add(egui::Label::new(RichText::new(title).size(13.0).color(pal.text).strong()).selectable(false));
                    ui.add_space(6.0);
                    let w = (ui.available_width() - 8.0).clamp(160.0, 460.0);

                    // Name (fixed while editing: the config entry is keyed by name).
                    field_label(ui, pal, &t("Name"));
                    if draft.editing.is_some() {
                        let shown = crate::ui::truncate_width(ui.painter(), &draft.name, FontId::monospace(12.0), w);
                        ui.add(egui::Label::new(RichText::new(shown).font(FontId::monospace(12.0)).color(pal.muted)).selectable(false));
                    } else {
                        let resp = crate::ui::text_field(ui, pal, &mut draft.name, "my-server", w, true);
                        record(rects, "mcp_form_name", resp.rect);
                    }
                    ui.add_space(6.0);

                    // Transport.
                    field_label(ui, pal, &t("Transport"));
                    ui.horizontal(|ui| {
                        let resp = seg_chip(ui, pal, "stdio", draft.transport != "http");
                        record(rects, "mcp_form_stdio", resp.rect);
                        if resp.clicked() {
                            draft.transport = "stdio".into();
                        }
                        let resp = seg_chip(ui, pal, "HTTP", draft.transport == "http");
                        record(rects, "mcp_form_http", resp.rect);
                        if resp.clicked() {
                            draft.transport = "http".into();
                        }
                    });
                    ui.add_space(6.0);

                    if draft.transport == "http" {
                        field_label(ui, pal, &t("URL"));
                        let resp = crate::ui::text_field(ui, pal, &mut draft.url, "https://example.com/mcp", w, true);
                        record(rects, "mcp_form_url", resp.rect);
                        ui.add_space(6.0);

                        field_label(ui, pal, &t("Headers"));
                        draw_kv_rows(ui, pal, &mut draft.headers, true, "mcp_form_headers", w, rects);
                        ui.add_space(6.0);

                        field_label(ui, pal, "OAuth");
                        ui.checkbox(&mut draft.oauth_enabled, RichText::new(t("OAuth 2.1 (PKCE)")).size(12.0).color(pal.text));
                        if draft.oauth_enabled {
                            ui.add_space(4.0);
                            ui.indent("mcp-form-oauth", |ui| {
                                let ow = (ui.available_width() - 10.0).clamp(140.0, 420.0);
                                field_label(ui, pal, &t("Authorization server"));
                                crate::ui::text_field(ui, pal, &mut draft.oauth_authorization_server, &t("Discovered automatically when empty"), ow, true);
                                ui.add_space(5.0);
                                field_label(ui, pal, &t("Client ID"));
                                crate::ui::text_field(ui, pal, &mut draft.oauth_client_id, &t("Optional"), ow, true);
                                ui.add_space(5.0);
                                field_label(ui, pal, &t("Client secret env var"));
                                crate::ui::text_field(ui, pal, &mut draft.oauth_client_secret_env, &t("Optional"), ow, true);
                                ui.add_space(5.0);
                                field_label(ui, pal, &t("Client secret"));
                                password_field(ui, pal, &mut draft.oauth_client_secret, &t("Discouraged: stored in the config file"), ow);
                                ui.add_space(5.0);
                                field_label(ui, pal, &t("Scopes"));
                                crate::ui::text_field(ui, pal, &mut draft.oauth_scopes, &t("Optional"), ow, true);
                                ui.add_space(5.0);
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        field_label(ui, pal, &t("Redirect port"));
                                        crate::ui::text_field(ui, pal, &mut draft.oauth_redirect_port, &t("Optional"), 110.0, true);
                                    });
                                    ui.add_space(8.0);
                                    ui.vertical(|ui| {
                                        field_label(ui, pal, &t("Token file"));
                                        let tw = (ui.available_width() - 4.0).clamp(90.0, 240.0);
                                        crate::ui::text_field(ui, pal, &mut draft.oauth_token_file, &t("Optional"), tw, true);
                                    });
                                });
                            });
                        }
                        ui.add_space(6.0);
                    } else {
                        field_label(ui, pal, &t("Command"));
                        let resp = crate::ui::text_field(ui, pal, &mut draft.command, "npx", w, true);
                        record(rects, "mcp_form_command", resp.rect);
                        ui.add_space(6.0);

                        field_label(ui, pal, &t("Args"));
                        multiline_field(ui, pal, &mut draft.args, &t("One argument per line"), w, 3);
                        ui.add_space(6.0);

                        field_label(ui, pal, &t("Environment variables"));
                        draw_kv_rows(ui, pal, &mut draft.env, false, "mcp_form_env", w, rects);
                        ui.add_space(6.0);

                        field_label(ui, pal, &t("Pass environment variables"));
                        crate::ui::text_field(ui, pal, &mut draft.pass_env, &t("Comma or space separated variable names"), w, true);
                        ui.add_space(6.0);

                        ui.checkbox(&mut draft.inherit_env, RichText::new(t("Inherit the full parent environment")).size(12.0).color(pal.text));
                        ui.add_space(6.0);

                        field_label(ui, pal, &t("Working directory"));
                        crate::ui::text_field(ui, pal, &mut draft.cwd, &t("Optional"), w, true);
                        ui.add_space(6.0);
                    }

                    // Shared settings.
                    field_label(ui, pal, &t("Timeout (ms)"));
                    let resp = crate::ui::text_field(ui, pal, &mut draft.timeout_ms, &t("Default 30000"), 140.0, true);
                    record(rects, "mcp_form_timeout", resp.rect);
                    ui.add_space(6.0);

                    field_label(ui, pal, &t("Allowed tools"));
                    multiline_field(ui, pal, &mut draft.allow_tools, &t("One tool name per line (globs allowed)"), w, 2);
                    ui.add_space(6.0);

                    if let Some(err) = &draft.error {
                        ui.add(egui::Label::new(RichText::new(err).size(11.5).color(pal.danger)).wrap());
                        ui.add_space(4.0);
                    }
                    ui.horizontal_wrapped(|ui| {
                        let resp = crate::ui::text_button(ui, pal, &t("Save"), Btn::Primary, true);
                        record(rects, "mcp_form_save", resp.rect);
                        if resp.clicked() {
                            save = true;
                        }
                        let resp = crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true);
                        record(rects, "mcp_form_cancel", resp.rect);
                        if resp.clicked() {
                            cancel = true;
                        }
                    });
                });
            });
        (save, cancel)
    };
    if cancel {
        app.mcp.form = None;
    }
    if save {
        app.save_mcp_draft();
    }
}

// ------------------------------------------------------------------ marketplace tab

enum MarketAction {
    Install { entry: Box<tea_workspace::mcp_market::McpMarketEntry>, replace: bool },
    OpenUrl(String),
    ArmReplace(String),
    CancelReplace,
    OpenEnv(String),
    Error(String, String),
}

fn market_panel(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, rects: &mut Vec<(String, Rect)>) {
    let pal = app.theme.palette();
    let mut pick_eco: Option<&'static str> = None;
    let mut refresh_clicked = false;
    ui.horizontal(|ui| {
        for (eco, label) in [("claude", "Claude Code"), ("codex", "Codex"), ("deepseek", "DeepSeek")] {
            let active = app.mcp.market_ecosystem == eco;
            let resp = seg_chip(ui, pal, label, active);
            record(rects, format!("mcp_eco_{eco}"), resp.rect);
            if resp.clicked() && !active {
                pick_eco = Some(eco);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let resp = crate::ui::refresh_icon_button(ui, pal, 26.0, t("Refresh marketplace"), "mcp-market-refresh");
            record(rects, "mcp_market_refresh", resp.rect);
            if resp.clicked() {
                refresh_clicked = true;
            }
        });
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let w = ui.available_width().max(80.0);
        crate::ui::text_field(ui, pal, &mut app.mcp.market_query, &t("Search marketplace…"), w, false);
    });
    ui.add_space(6.0);

    if let Some(eco) = pick_eco {
        app.select_mcp_ecosystem(eco, ctx);
    }
    if refresh_clicked {
        let eco = app.mcp.market_ecosystem.clone();
        app.load_mcp_market(ctx, &eco, true);
    }

    let eco = app.mcp.market_ecosystem.clone();
    let state = app.mcp.market.get(&eco).cloned().unwrap_or_default();
    let loading = state.loading;
    if loading {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(t("Loading marketplace…")).size(11.5).color(pal.muted));
        });
        ui.add_space(4.0);
    }
    if let Some(err) = &state.error {
        danger_banner(ui, pal, err);
        if !state.entries.is_empty() {
            ui.label(RichText::new(t("Showing cached entries.")).size(11.0).color(pal.muted));
        }
        ui.add_space(4.0);
    }
    let q = app.mcp.market_query.trim().to_lowercase();
    let entries: Vec<tea_workspace::mcp_market::McpMarketEntry> = state
        .entries
        .iter()
        .filter(|e| {
            if q.is_empty() {
                return true;
            }
            let hay = format!("{} {} {} {}", e.title, e.name, e.description, e.source).to_lowercase();
            hay.contains(&q)
        })
        .cloned()
        .collect();
    if entries.is_empty() {
        if state.loaded && !loading {
            ui.add(egui::Label::new(RichText::new(t("No marketplace entries found.")).size(11.5).color(pal.muted)).wrap());
        }
        return;
    }
    // Names of user-configured servers (the synchronously loaded installed list).
    let user_names: HashSet<String> = app.mcp.installed.iter().filter(|r| r.is_user()).map(|r| r.name().to_string()).collect();
    let mut actions: Vec<MarketAction> = Vec::new();
    for entry in &entries {
        draw_market_card(app, ui, pal, entry, &user_names, rects, &mut actions);
        ui.add_space(6.0);
    }
    for action in actions {
        match action {
            MarketAction::Install { entry, replace } => {
                app.install_mcp_market_entry(&entry, replace);
            }
            MarketAction::OpenUrl(url) => app.open_mcp_url(&url),
            MarketAction::ArmReplace(id) => {
                app.mcp.market_replace_armed = Some(id);
            }
            MarketAction::CancelReplace => {
                app.mcp.market_replace_armed = None;
            }
            MarketAction::OpenEnv(id) => {
                app.mcp.market_env_open.insert(id);
            }
            MarketAction::Error(id, msg) => {
                app.mcp.market_install_error.insert(id, msg);
            }
        }
    }
}

fn draw_market_card(
    app: &mut NativeApp,
    ui: &mut Ui,
    pal: &Palette,
    entry: &tea_workspace::mcp_market::McpMarketEntry,
    user_names: &HashSet<String>,
    rects: &mut Vec<(String, Rect)>,
    actions: &mut Vec<MarketAction>,
) {
    let id = entry.id.clone();
    let installed = user_names.contains(entry.name.as_str());
    let env_open = app.mcp.market_env_open.contains(&id);
    let replace_armed = app.mcp.market_replace_armed.as_deref() == Some(id.as_str());
    let install_err = app.mcp.market_install_error.get(&id).cloned();
    let required_missing =
        entry.required_env.iter().any(|var| app.mcp.market_env.get(&id).and_then(|m| m.get(var)).map(|v| v.trim().is_empty()).unwrap_or(true));
    let title = if entry.title.trim().is_empty() { entry.name.clone() } else { entry.title.clone() };
    let transport = if entry.transport.trim().is_empty() { "stdio" } else { entry.transport.trim() };
    let eco_label = eco_display(&entry.ecosystem);
    let summary = if transport.eq_ignore_ascii_case("http") {
        entry.url.trim().to_string()
    } else {
        let mut parts = vec![entry.command.trim().to_string()];
        parts.extend(entry.args.iter().cloned());
        parts.join(" ")
    };

    egui::Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_MD))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                let title_w = ui.available_width().max(60.0);
                let shown = crate::ui::truncate_width(ui.painter(), &title, FontId::proportional(13.0), title_w);
                let resp = ui.add(egui::Label::new(RichText::new(shown.clone()).size(13.0).color(pal.text).strong()).selectable(false));
                if shown != title {
                    resp.on_hover_text(&title);
                }
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    crate::ui::pill(ui, pal, transport, pal.primary_ink, pal.primary_soft, pal.primary_soft_2);
                    if !eco_label.is_empty() {
                        crate::ui::pill(ui, pal, eco_label, pal.violet, pal.violet_soft, crate::ui::alpha(pal.violet, 70));
                    }
                    if !entry.source.trim().is_empty() {
                        let src = crate::ui::truncate(entry.source.trim(), 36);
                        let r = crate::ui::pill(ui, pal, &src, pal.text_2, pal.surface, pal.border);
                        if src != entry.source {
                            r.on_hover_text(&entry.source);
                        }
                    }
                    if installed {
                        crate::ui::pill(ui, pal, &t("Installed"), pal.success, pal.success_soft, crate::ui::alpha(pal.success, 60));
                    }
                });
                if !entry.description.trim().is_empty() {
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(entry.description.trim(), 280)).size(11.5).color(pal.text_2)).wrap());
                }
                if !summary.trim().is_empty() {
                    let max_w = ui.available_width().max(40.0);
                    let shown = crate::ui::truncate_width(ui.painter(), &summary, FontId::monospace(10.5), max_w);
                    let resp = ui.add(egui::Label::new(RichText::new(shown.clone()).font(FontId::monospace(10.5)).color(pal.muted)).selectable(false));
                    if shown != summary {
                        resp.on_hover_text(&summary);
                    }
                }
                if !entry.required_env.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(egui::Label::new(RichText::new(t("Required environment variables")).size(11.0).color(pal.muted)).selectable(false));
                        for var in &entry.required_env {
                            crate::ui::pill(ui, pal, var, pal.warning, pal.warning_soft, crate::ui::alpha(pal.warning, 60));
                        }
                    });
                }
                if env_open && !entry.required_env.is_empty() {
                    ui.add_space(4.0);
                    let vals = app.mcp.market_env.entry(id.clone()).or_default();
                    for var in &entry.required_env {
                        let val = vals.entry(var.clone()).or_default();
                        ui.horizontal(|ui| {
                            let spacing = ui.spacing().item_spacing.x;
                            let label_w = (ui.available_width() * 0.42).clamp(70.0, 190.0);
                            let shown = crate::ui::truncate_width(ui.painter(), var, FontId::monospace(11.5), label_w);
                            let lr = ui.add(egui::Label::new(RichText::new(shown.clone()).font(FontId::monospace(11.5)).color(pal.text_2)).selectable(false));
                            if shown != *var {
                                lr.on_hover_text(var);
                            }
                            let w = (ui.available_width() - spacing - 2.0).max(80.0);
                            let resp = password_field(ui, pal, val, var, w);
                            record(rects, format!("mcp_env:{id}:{var}"), resp.rect);
                        });
                    }
                }
                if !entry.note.trim().is_empty() {
                    let color = if entry.installable { pal.muted } else { pal.danger };
                    ui.add(egui::Label::new(RichText::new(entry.note.trim()).size(11.0).color(color)).wrap());
                }
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if !entry.installable {
                        let resp = crate::ui::text_button(ui, pal, &t("Install"), Btn::Soft, false);
                        record(rects, format!("mcp_install:{id}"), resp.rect);
                        ui.add(egui::Label::new(RichText::new(t("Not installable")).size(11.0).color(pal.danger)).selectable(false));
                    } else if installed {
                        if replace_armed {
                            let name = entry.name.clone();
                            ui.add(
                                egui::Label::new(RichText::new(tv("Replace the existing server `{name}`?", &[("name", &name)])).size(11.5).color(pal.warning))
                                    .selectable(false),
                            );
                            let resp = crate::ui::text_button(ui, pal, &t("Confirm replace"), Btn::Danger, true);
                            record(rects, format!("mcp_confirm_replace:{id}"), resp.rect);
                            if resp.clicked() {
                                if required_missing {
                                    actions.push(MarketAction::OpenEnv(id.clone()));
                                    actions.push(MarketAction::Error(id.clone(), t("Enter values for the required environment variables first.")));
                                } else {
                                    actions.push(MarketAction::Install { entry: Box::new(entry.clone()), replace: true });
                                }
                            }
                            let resp = crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true);
                            record(rects, format!("mcp_cancel_replace:{id}"), resp.rect);
                            if resp.clicked() {
                                actions.push(MarketAction::CancelReplace);
                            }
                        } else {
                            let resp = crate::ui::text_button(ui, pal, &t("Replace"), Btn::Ghost, true);
                            record(rects, format!("mcp_replace:{id}"), resp.rect);
                            if resp.clicked() {
                                if required_missing {
                                    actions.push(MarketAction::OpenEnv(id.clone()));
                                }
                                actions.push(MarketAction::ArmReplace(id.clone()));
                            }
                        }
                    } else {
                        let resp = crate::ui::text_button(ui, pal, &t("Install"), Btn::Primary, true);
                        record(rects, format!("mcp_install:{id}"), resp.rect);
                        if resp.clicked() {
                            if required_missing {
                                actions.push(MarketAction::OpenEnv(id.clone()));
                                actions.push(MarketAction::Error(id.clone(), t("Enter values for the required environment variables first.")));
                            } else {
                                actions.push(MarketAction::Install { entry: Box::new(entry.clone()), replace: false });
                            }
                        }
                    }
                    let link = entry
                        .homepage
                        .as_deref()
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                        .map(|u| (u, "Homepage"))
                        .or_else(|| entry.source_url.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(|u| (u, "Source")));
                    if let Some((url, key)) = link {
                        let resp = crate::ui::text_button(ui, pal, &t(key), Btn::Ghost, true);
                        record(rects, format!("mcp_link:{id}"), resp.rect);
                        if resp.clicked() {
                            actions.push(MarketAction::OpenUrl(url.to_string()));
                        }
                    }
                });
                if let Some(err) = &install_err {
                    ui.add(egui::Label::new(RichText::new(err).size(11.5).color(pal.danger)).wrap());
                }
            });
        });
}
