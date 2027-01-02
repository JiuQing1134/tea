//! Catalog detail tab: the VS Code-style detail page opened by clicking a Skill / Plugin /
//! IDE extension / MCP row. It shows the repository / SKILL.md / manifest introduction
//! rendered as Markdown, the description and metadata links in the main editor column while
//! the list stays visible in the sidebar.

use eframe::egui::{self, vec2, Align, CornerRadius, Label, Layout, Margin, Rect, RichText, Stroke, Ui, UiBuilder};
use serde_json::Value;

use crate::app::{CatalogKind, NativeApp};
use crate::i18n::t;
use crate::theme::Palette;
use crate::ui::markdown;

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
        // An "Enabled" state only exists for an installed item; an uninstalled catalog
        // entry cannot be enabled.
        if b("installed") == Some(true) {
            match kind {
                CatalogKind::Plugin => {
                    if let Some(v) = b("enabled") {
                        rows.push((t("Enabled"), if v { t("Enabled") } else { t("Disabled") }));
                    }
                }
                CatalogKind::McpInstalled => {
                    if let Some(v) = b("mcp_enabled") {
                        rows.push((t("Enabled"), if v { t("Enabled") } else { t("Disabled") }));
                    }
                }
                CatalogKind::IdeExtension => {
                    if let Some(v) = b("enabled") {
                        rows.push((t("Enabled"), if v { t("Enabled") } else { t("Disabled") }));
                    }
                }
                CatalogKind::Skill | CatalogKind::McpMarket => {}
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

/// Strip a leading YAML frontmatter block (`---` … `---`) from `SKILL.md` text so the
/// metadata does not leak into the rendered Markdown.
fn strip_front_matter(text: &str) -> &str {
    let t = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = t.split_inclusive('\n');
    let Some(first) = lines.next() else { return t };
    if first.trim() != "---" {
        return t;
    }
    let mut offset = first.len();
    for line in lines {
        offset += line.len();
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            return t[offset..].trim_start_matches(['\r', '\n']);
        }
    }
    t
}

fn is_link_row(label: &str, value: &str) -> bool {
    (label == t("Homepage") || label == t("Repository")) && (value.starts_with("http://") || value.starts_with("https://"))
}

pub(crate) fn draw(app: &mut NativeApp, ui: &mut Ui, rect: Rect, _ctx: &egui::Context, key: &str) {
    let pal = app.theme.palette();
    // Live listing state wins over the snapshot taken when the tab opened, so install /
    // enable / disable / uninstall is reflected immediately.
    let item = app.catalog_item_live(key).or_else(|| app.catalog_details.get(key).cloned()).unwrap_or(Value::Null);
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
    ui.scope_builder(UiBuilder::new().max_rect(body).layout(Layout::top_down(Align::Min)), |ui| {
        ui.set_width(body.width());
        ui.set_height(body.height());
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        // Header: kind badge + name, then the one-line description.
        ui.horizontal(|ui| {
            let badge = kind_label(kind);
            crate::ui::pill(ui, pal, &badge, pal.primary_ink, pal.primary_soft, pal.primary_soft_2);
            ui.add(Label::new(RichText::new(&name).size(19.0).color(pal.text).strong()).wrap().selectable(false));
        });
        if !desc.is_empty() {
            ui.add(Label::new(RichText::new(&desc).size(12.5).color(pal.text_2)).wrap());
        }
        ui.add_space(2.0);
        ui.separator();

        let rows = meta_rows(kind, &item);
        let avail = ui.available_size();
        let wide = avail.x > 640.0 && !rows.is_empty();
        let side_w = 230.0_f32;
        ui.horizontal_top(|ui| {
            // Main column: Markdown body (and, when the column is too narrow for the side
            // card, the metadata list stacked above it so nothing is cut off).
            let main_w = if wide { (avail.x - side_w - 12.0).max(160.0) } else { avail.x.max(160.0) };
            ui.allocate_ui_with_layout(vec2(main_w, avail.y.max(1.0)), Layout::top_down(Align::Min), |ui| {
                ui.set_width(main_w);
                ui.set_max_height(avail.y.max(1.0));
                crate::ui::solid_scroll_style(ui);
                egui::ScrollArea::vertical().id_salt(("catalog-tab-body", key)).auto_shrink([false, false]).show(ui, |ui| {
                    if !wide && !rows.is_empty() {
                        meta_list(ui, pal, &rows, false, &mut open_url);
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);
                    }
                    let text = if content.trim().is_empty() {
                        if desc.is_empty() {
                            t("No details available.")
                        } else {
                            desc.clone()
                        }
                    } else {
                        strip_front_matter(&content).to_string()
                    };
                    if text.trim().is_empty() {
                        ui.add(Label::new(RichText::new(t("No details available.")).size(12.5).color(pal.text_2)).wrap());
                    } else {
                        markdown::draw_sized(ui, pal, &text, 13.0);
                    }
                });
            });
            // Side "Details" card: one vertical list of label/value rows (its own scroll
            // area so long activation-event / command lists stay reachable).
            if wide {
                ui.allocate_ui_with_layout(vec2(side_w, avail.y.max(1.0)), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(side_w);
                    ui.set_max_height(avail.y.max(1.0));
                    egui::Frame::new()
                        .fill(pal.surface_2)
                        .stroke(Stroke::new(1.0_f32, pal.border))
                        .corner_radius(CornerRadius::same(crate::ui::R_MD))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width((side_w - 22.0).max(60.0));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                ui.add(Label::new(RichText::new(t("Details")).size(12.0).color(pal.text).strong()).selectable(false));
                                crate::ui::solid_scroll_style(ui);
                                egui::ScrollArea::vertical()
                                    .id_salt(("catalog-tab-meta", key))
                                    .max_height((avail.y - 44.0).max(40.0))
                                    .auto_shrink([false, true])
                                    .show(ui, |ui| {
                                        meta_list(ui, pal, &rows, true, &mut open_url);
                                    });
                            });
                        });
                });
            }
        });
    });
    if let Some(url) = open_url {
        app.open_mcp_url(&url);
    }
}

/// Draw metadata rows as label-over-value pairs (`side_card == true`) or compact
/// `label: value` lines. Link-valued rows (homepage / repository) stay clickable buttons.
fn meta_list(ui: &mut Ui, pal: &Palette, rows: &[(String, String)], side_card: bool, open_url: &mut Option<String>) {
    if side_card {
        for (label, value) in rows {
            ui.add(Label::new(RichText::new(label).size(10.5).color(pal.muted)).selectable(false));
            if is_link_row(label, value) {
                let resp = crate::ui::compact_button(ui, pal, value, crate::ui::Btn::Subtle, true);
                if resp.clicked() {
                    *open_url = Some(value.clone());
                }
            } else {
                ui.add(Label::new(RichText::new(value).size(11.5).color(pal.text_2)).wrap());
            }
            ui.add_space(3.0);
        }
    } else {
        for (label, value) in rows {
            if is_link_row(label, value) {
                let resp = crate::ui::compact_button(ui, pal, &format!("{label}: {value}"), crate::ui::Btn::Subtle, true);
                if resp.clicked() {
                    *open_url = Some(value.clone());
                }
            } else {
                ui.add(Label::new(RichText::new(format!("{label}: {value}")).size(11.5).color(pal.muted)).wrap().selectable(false));
            }
        }
    }
}
