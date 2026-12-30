//! Catalog detail tab: the VS Code-style detail page opened by clicking a Skill / Plugin /
//! MCP row. It shows the repository / SKILL.md / manifest introduction, metadata and links
//! in the main editor column while the list stays visible in the sidebar.

use eframe::egui::{self, vec2, Align, CornerRadius, Layout, Margin, Rect, RichText, Stroke, Ui, UiBuilder};
use serde_json::Value;

use crate::app::{CatalogKind, NativeApp};
use crate::i18n::t;

fn kind_from_key(key: &str) -> CatalogKind {
    if key.starts_with("catalog:plugin:") {
        CatalogKind::Plugin
    } else if key.starts_with("catalog:ide-ext:") {
        CatalogKind::IdeExtension
    } else if key.starts_with("catalog:mcp-market:") {
        CatalogKind::McpMarket
    } else if key.starts_with("catalog:mcp-installed:") {
        CatalogKind::McpInstalled
    } else {
        CatalogKind::Skill
    }
}

fn kind_label(kind: CatalogKind) -> String {
    match kind {
        CatalogKind::Skill => t("Skill"),
        CatalogKind::Plugin => t("Plugin"),
        CatalogKind::McpInstalled | CatalogKind::McpMarket => t("MCP server"),
        CatalogKind::IdeExtension => t("IDE extension"),
    }
}

fn meta_rows(kind: CatalogKind, item: &Value) -> Vec<(String, String)> {
    let s = |k: &str| item.get(k).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let b = |k: &str| item.get(k).and_then(|v| v.as_bool());
    let mut rows: Vec<(String, String)> = Vec::new();
    if kind == CatalogKind::McpMarket {
        // The repository summary is embedded in `content`; keep the sidebar concise.
        if let Some(u) = item.get("homepage").and_then(|v| v.as_str()).filter(|u| !u.trim().is_empty()) {
            rows.push((t("Homepage"), u.trim().to_string()));
        }
        if let Some(u) = item.get("source_url").and_then(|v| v.as_str()).filter(|u| !u.trim().is_empty()) {
            rows.push((t("Repository"), u.trim().to_string()));
        }
    } else {
        if let Some(v) = b("installed") {
            rows.push((t("Status"), if v { t("Installed") } else { t("Not installed") }));
        }
        if kind == CatalogKind::Plugin {
            if let Some(v) = b("enabled") {
                rows.push((t("Enabled"), if v { t("Enabled") } else { t("Disabled") }));
            }
        }
        if kind == CatalogKind::McpInstalled {
            if let Some(v) = b("mcp_enabled") {
                rows.push((t("Enabled"), if v { t("Enabled") } else { t("Disabled") }));
            }
        }
        if kind == CatalogKind::IdeExtension && b("installed") == Some(true) {
            if let Some(v) = b("enabled") {
                rows.push((t("Enabled"), if v { t("Enabled") } else { t("Disabled") }));
            }
        }
        if let Some(v) = b("managed") {
            rows.push((t("Managed"), if v { t("Yes") } else { t("No") }));
        }
    }
    for (key, label) in [("source", t("Source")), ("version", t("Version")), ("author", t("Author")), ("ecosystem", t("Ecosystem")), ("origin", t("Origin"))] {
        let v = s(key);
        if !v.is_empty() {
            rows.push((label, v));
        }
    }
    for (key, label) in [("homepage", t("Homepage")), ("source_url", t("Repository"))] {
        if kind != CatalogKind::McpMarket {
            let v = s(key);
            if !v.is_empty() {
                rows.push((label, v));
            }
        }
    }
    for (key, label) in [("skills", t("Skills")), ("hooks", t("Hooks")), ("mcp", t("MCP servers"))] {
        if let Some(n) = item.get(key).and_then(|v| v.as_u64()) {
            rows.push((label, n.to_string()));
        }
    }
    if kind == CatalogKind::IdeExtension {
        for (key, label) in [("engine", t("VS Code engine")), ("runtime", t("Runtime"))] {
            let v = s(key);
            if !v.is_empty() {
                rows.push((label, v));
            }
        }
        if let Some(ok) = b("compatibility_ok") {
            rows.push((t("Compatibility"), if ok { t("Compatible") } else { t("Needs Node.js or Bun") }));
        }
        if let Some(acts) = item.get("activation_events").and_then(|v| v.as_array()) {
            let joined: Vec<&str> = acts.iter().filter_map(|v| v.as_str()).filter(|x| !x.trim().is_empty()).collect();
            if !joined.is_empty() {
                rows.push((t("Activation events"), joined.join(", ")));
            }
        }
        if let Some(cs) = item.get("contributes_summary") {
            if let Some(cmds) = cs.get("commands").and_then(|v| v.as_array()) {
                let joined: Vec<&str> = cmds.iter().filter_map(|v| v.as_str()).collect();
                if !joined.is_empty() {
                    rows.push((t("Commands"), joined.join(", ")));
                }
            }
            for (key, label) in [
                ("menus", "Menus"),
                ("keybindings", "Keybindings"),
                ("configuration", "Configuration"),
                ("languages", "Languages"),
                ("grammars", "Grammars"),
                ("snippets", "Snippets"),
                ("themes", "Themes"),
                ("views", "Views"),
            ] {
                if let Some(n) = cs.get(key).and_then(|v| v.as_u64()) {
                    if n > 0 {
                        rows.push((t(label), n.to_string()));
                    }
                }
            }
        }
        if let Some(cats) = item.get("categories").and_then(|v| v.as_array()) {
            let joined: Vec<&str> = cats.iter().filter_map(|v| v.as_str()).collect();
            if !joined.is_empty() {
                rows.push((t("Categories"), joined.join(", ")));
            }
        }
    }
    rows
}

pub(crate) fn draw(app: &mut NativeApp, ui: &mut Ui, rect: Rect, _ctx: &egui::Context, key: &str) {
    let pal = app.theme.palette();
    let item = app.catalog_details.get(key).cloned().unwrap_or(Value::Null);
    let kind = kind_from_key(key);
    let name = item
        .get("name")
        .and_then(|v| v.as_str())
        .or_else(|| item.get("title").and_then(|v| v.as_str()))
        .unwrap_or(key.rsplit(':').next().unwrap_or(""))
        .trim()
        .to_string();
    let desc = item.get("description").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let mut content = item.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if kind == CatalogKind::McpInstalled {
        if let Some(res) = app.mcp.test_results.get(&name) {
            content.push_str("\n\n");
            match res {
                crate::app::McpTestResult::Running => content.push_str(&t("Testing connection…")),
                crate::app::McpTestResult::Connected { transport, tools, server_info } => {
                    let server = server_info.as_ref().and_then(|v| v.get("name")).and_then(|v| v.as_str()).unwrap_or("");
                    content.push_str(&format!("Connected ({transport}, {} tool(s)){}{}", tools.len(), if server.is_empty() { "" } else { " · " }, server));
                }
                crate::app::McpTestResult::Failed(err) => content.push_str(&format!("Connection test failed: {err}")),
            }
        }
    }
    let mut open_url: Option<String> = None;

    // Background + padding.
    ui.painter().rect_filled(rect, 0.0, pal.canvas);
    let pad = 18.0;
    let body = rect.shrink2(vec2(pad, 14.0));
    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        // Header
        ui.horizontal(|ui| {
            let badge = kind_label(kind);
            crate::ui::pill(ui, pal, &badge, pal.primary_ink, pal.primary_soft, pal.primary_soft_2);
            ui.add(egui::Label::new(RichText::new(&name).size(19.0).color(pal.text).strong()).selectable(false));
        });
        if !desc.is_empty() {
            ui.add(egui::Label::new(RichText::new(&desc).size(12.5).color(pal.text_2)).wrap());
        }
        if kind != CatalogKind::McpMarket {
            ui.horizontal_wrapped(|ui| {
                let rows = meta_rows(kind, &item);
                for (label, value) in &rows {
                    if (label == &t("Homepage") || label == &t("Repository")) && (value.starts_with("http://") || value.starts_with("https://")) {
                        let resp = crate::ui::compact_button(ui, pal, value, crate::ui::Btn::Subtle, true);
                        if resp.clicked() {
                            open_url = Some(value.clone());
                        }
                    } else {
                        ui.add(egui::Label::new(RichText::new(format!("{label}: {value}")).size(11.5).color(pal.muted)).selectable(false));
                    }
                }
            });
        }
        ui.add_space(2.0);
        ui.separator();
        // Body: repository introduction / SKILL.md / manifest on the left, official summary
        // links on the right when the column is wide enough.
        let avail = ui.available_size();
        let side_w = if avail.x > 620.0 { 190.0 } else { 0.0 };
        ui.horizontal_top(|ui| {
            let main_w = if side_w > 0.0 { avail.x - side_w - 12.0 } else { avail.x };
            ui.allocate_ui_with_layout(vec2(main_w, avail.y), Layout::top_down(Align::Min), |ui| {
                ui.set_width(main_w);
                crate::ui::solid_scroll_style(ui);
                egui::ScrollArea::vertical().id_salt(("catalog-tab-body", key)).auto_shrink([false, false]).show(ui, |ui| {
                    let text = if content.trim().is_empty() {
                        if desc.is_empty() {
                            t("No details available.").to_string()
                        } else {
                            desc.clone()
                        }
                    } else {
                        content.clone()
                    };
                    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(pal.text_2)).wrap().selectable(true));
                });
            });
            if side_w > 0.0 {
                egui::Frame::new()
                    .fill(pal.surface_2)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(crate::ui::R_MD))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(side_w);
                        ui.add(egui::Label::new(RichText::new(t("Details")).size(12.0).color(pal.text).strong()).selectable(false));
                        ui.add_space(3.0);
                        let rows = meta_rows(kind, &item);
                        if rows.is_empty() {
                            ui.add(egui::Label::new(RichText::new(t("Source repository introduction")).size(11.0).color(pal.muted)).wrap());
                        }
                        for (label, value) in rows {
                            ui.add(egui::Label::new(RichText::new(label).size(10.5).color(pal.muted)).selectable(false));
                            ui.add(egui::Label::new(RichText::new(value).size(11.5).color(pal.text_2)).wrap());
                            ui.add_space(2.0);
                        }
                    });
            }
        });
    });
    if let Some(url) = open_url {
        app.open_mcp_url(&url);
    }
}
