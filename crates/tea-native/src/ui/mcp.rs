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

use eframe::egui::{self, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, Sense, Stroke, Ui};
use serde_json::Value;
use std::collections::HashSet;

use crate::app::{CatalogKind, CatalogMenu, McpInstalledRow, McpSource, McpTab, NativeApp};
use crate::i18n::t;
use crate::icons::Icon;
use crate::theme::Palette;
use crate::ui::{Btn, CatalogRowAction};

fn record(rects: &mut Vec<(String, Rect)>, key: impl Into<String>, rect: Rect) {
    rects.push((key.into(), rect));
}

/// Rounded chip used for tabs / transport / ecosystem selectors and form choice rows.
pub(crate) fn seg_chip(ui: &mut Ui, pal: &Palette, label: &str, active: bool) -> egui::Response {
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
    let mut open: Option<Value> = None;
    let mut menu: Option<CatalogMenu> = None;
    for row in &rows {
        let name = row.name().to_string();
        let gear_tip = t("Settings");
        let action = CatalogRowAction::Gear { enabled: true, tip: &gear_tip };
        let hit = crate::ui::catalog_row(ui, pal, &name, action);
        app.catalog_row_rects.push((format!("mcp:{name}"), hit.row_rect));
        record(rects, format!("mcp_row:{name}"), hit.name_rect);
        if let Some(br) = hit.button_rect {
            record(rects, format!("mcp_menu:{name}"), br);
        }
        let detail = installed_detail_value(row);
        if hit.opened {
            open = Some(detail.clone());
        }
        if hit.button_clicked {
            if let Some(anchor) = hit.button_rect {
                menu = Some(CatalogMenu { kind: CatalogKind::McpInstalled, item: detail, anchor });
            }
        }
        ui.add_space(3.0);
    }
    if let Some(item) = open {
        app.open_catalog_tab(CatalogKind::McpInstalled, item);
    }
    if let Some(m) = menu {
        app.catalog_menu = Some(m);
    }
    crate::ui::overlays::draw_catalog_menu(app, ctx);
}

fn installed_detail_value(row: &McpInstalledRow) -> Value {
    let name = row.name().to_string();
    let source = match &row.source {
        McpSource::User => "User".to_string(),
        McpSource::Project => "Project".to_string(),
        McpSource::Plugin(p) => format!("Plugin: {p}"),
    };
    let mut content = String::new();
    content.push_str(&format!("# {name}\n\n"));
    content.push_str(&format!("- transport: {}\n", row.transport()));
    content.push_str(&format!("- source: {source}\n"));
    content.push_str(&format!("- status: {}\n", if row.entry.enabled { "enabled" } else { "disabled" }));
    let summary = row.summary();
    if !summary.trim().is_empty() {
        content.push_str(&format!("- command: `{summary}`\n"));
    }
    if !row.entry.env.is_empty() {
        content.push_str(&format!("- env: {}\n", row.entry.env.keys().cloned().collect::<Vec<_>>().join(", ")));
    }
    if !row.entry.headers.is_empty() {
        content.push_str(&format!("- headers: {}\n", row.entry.headers.keys().cloned().collect::<Vec<_>>().join(", ")));
    }
    if !row.entry.pass_env.is_empty() {
        content.push_str(&format!("- pass_env: {}\n", row.entry.pass_env.join(", ")));
    }
    if let Some(cwd) = row.entry.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        content.push_str(&format!("- cwd: {cwd}\n"));
    }
    if let Some(tools) = row.entry.allow_tools.as_ref().filter(|v| !v.is_empty()) {
        content.push_str(&format!("- allow_tools: {}\n", tools.join(", ")));
    }
    if let Some(ms) = row.entry.timeout_ms {
        content.push_str(&format!("- timeout: {ms} ms\n"));
    }
    if let Some(err) = &row.error {
        content.push_str(&format!("\nError: {err}\n"));
    }
    match &row.source {
        McpSource::Plugin(plugin) => content.push_str(&format!("\nManaged by plugin {plugin} (read-only).\n")),
        McpSource::Project => content.push_str("\nRead-only: trusted project config.\n"),
        McpSource::User => {}
    }
    serde_json::json!({
        "name": name,
        "description": summary,
        "content": content,
        "mcp_enabled": row.entry.enabled,
    })
}

fn market_detail_value(entry: &tea_workspace::mcp_market::McpMarketEntry, installed: bool) -> Value {
    let title = if entry.title.trim().is_empty() { entry.name.clone() } else { entry.title.clone() };
    let mut content = String::new();
    content.push_str(&format!("# {title}\n\n{}\n\n", entry.description.trim()));
    content.push_str(&format!("- source: {}\n", entry.source.trim()));
    if !entry.ecosystem.trim().is_empty() {
        content.push_str(&format!("- ecosystem: {}\n", entry.ecosystem.trim()));
    }
    let transport = if entry.transport.trim().is_empty() { "stdio" } else { entry.transport.trim() };
    content.push_str(&format!("- transport: {transport}\n"));
    if transport.eq_ignore_ascii_case("http") {
        if !entry.url.trim().is_empty() {
            content.push_str(&format!("- url: {}\n", entry.url.trim()));
        }
    } else if !entry.command.trim().is_empty() {
        let mut cmd = vec![entry.command.trim().to_string()];
        cmd.extend(entry.args.iter().cloned());
        content.push_str(&format!("- command: `{}`\n", cmd.join(" ")));
    }
    if !entry.required_env.is_empty() {
        content.push_str(&format!("- required env: {}\n", entry.required_env.join(", ")));
    }
    if let Some(u) = entry.homepage.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        content.push_str(&format!("- homepage: {u}\n"));
    }
    if let Some(u) = entry.source_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        content.push_str(&format!("- repository: {u}\n"));
    }
    if !entry.note.trim().is_empty() {
        content.push_str(&format!("\n{}\n", entry.note.trim()));
    }
    if installed {
        content.push_str("\nInstalled in your MCP configuration.\n");
    }
    serde_json::json!({
        "name": title,
        "description": entry.description,
        "content": content,
        "mcp_market_id": entry.id,
        "mcp_name": entry.name,
        "mcp_installed": installed,
        "homepage": entry.homepage,
        "source_url": entry.source_url,
    })
}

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
    Install { entry: Box<tea_workspace::mcp_market::McpMarketEntry> },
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
    let user_names: HashSet<String> = app.mcp.installed.iter().filter(|r| r.is_user()).map(|r| r.name().to_string()).collect();
    let mut actions: Vec<MarketAction> = Vec::new();
    let mut open_detail: Option<Value> = None;
    let mut menu: Option<CatalogMenu> = None;
    let install_label = t("Install");
    let gear_tip = t("Settings");
    for entry in &entries {
        let id = entry.id.clone();
        let title = if entry.title.trim().is_empty() { entry.name.clone() } else { entry.title.clone() };
        let installed = user_names.contains(entry.name.as_str());
        let required_missing =
            entry.required_env.iter().any(|var| app.mcp.market_env.get(&id).and_then(|m| m.get(var)).map(|v| v.trim().is_empty()).unwrap_or(true));
        let action = if installed {
            CatalogRowAction::Gear { enabled: true, tip: &gear_tip }
        } else if !entry.installable {
            CatalogRowAction::Button { label: &install_label, kind: Btn::Soft, enabled: false, tip: entry.note.as_str() }
        } else {
            CatalogRowAction::Button { label: &install_label, kind: Btn::Soft, enabled: !loading, tip: "" }
        };
        let hit = crate::ui::catalog_row(ui, pal, &title, action);
        app.catalog_row_rects.push((format!("mcp-market:{id}"), hit.row_rect));
        let detail = market_detail_value(entry, installed);
        if hit.opened {
            open_detail = Some(detail.clone());
        }
        if hit.button_clicked && !loading {
            if installed {
                if let Some(anchor) = hit.button_rect {
                    menu = Some(CatalogMenu { kind: CatalogKind::McpMarket, item: detail, anchor });
                }
            } else if entry.installable {
                if required_missing {
                    app.mcp.market_env_open.insert(id.clone());
                    actions.push(MarketAction::Error(id.clone(), t("Enter values for the required environment variables first.")));
                } else {
                    actions.push(MarketAction::Install { entry: Box::new(entry.clone()) });
                }
            }
        }
        if let Some(br) = hit.button_rect {
            let key = if installed { format!("mcp_uninstall:{id}") } else { format!("mcp_install:{id}") };
            record(rects, key, br);
        }
        if app.mcp.market_env_open.contains(&id) && !entry.required_env.is_empty() {
            ui.add_space(2.0);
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
        if let Some(err) = app.mcp.market_install_error.get(&id).cloned() {
            ui.add(egui::Label::new(RichText::new(err).size(11.5).color(pal.danger)).wrap());
        }
        ui.add_space(3.0);
    }
    if let Some(item) = open_detail {
        app.open_catalog_tab(CatalogKind::McpMarket, item);
    }
    if let Some(m) = menu {
        app.catalog_menu = Some(m);
    }
    crate::ui::overlays::draw_catalog_menu(app, ctx);
    for action in actions {
        match action {
            MarketAction::Install { entry } => {
                app.install_mcp_market_entry(&entry, false);
            }
            MarketAction::Error(id, msg) => {
                app.mcp.market_install_error.insert(id, msg);
            }
        }
    }
}
