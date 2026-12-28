//! "Skill & plugin repositories" dialog body: connect Claude Code / Codex /
//! DeepSeek repositories (preset one-click or custom URL / local folder), list
//! connected repositories, refresh / remove them.

use crate::app::NativeApp;
use crate::i18n::t;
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

pub fn draw(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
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

    // ---- connect a repository by URL / owner/repo / local folder ----
    let loading = app.sources.loading;
    let mut connect_clicked = false;
    ui.horizontal(|ui| {
        let btn_w = crate::ui::button_width(ui, &t("Connect")) + 2.0;
        let field_w = (ui.available_width() - btn_w - 6.0).max(100.0);
        let resp =
            crate::ui::text_field(ui, pal, &mut app.sources.add_input, &t("Repository URL (https://…, owner/repo) or local folder path"), field_w, false);
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            connect_clicked = true;
        }
        if crate::ui::text_button(ui, pal, &t("Connect"), Btn::Primary, !loading && !app.sources.add_input.trim().is_empty()).clicked() {
            connect_clicked = true;
        }
    });
    if connect_clicked {
        let target = app.sources.add_input.trim().to_string();
        if !target.is_empty() {
            app.add_source(&target, ctx);
        }
    }
    if let Some(e) = app.sources.error.clone() {
        ui.add_space(3.0);
        ui.add(egui::Label::new(RichText::new(e).size(11.5).color(pal.danger)).wrap());
    }
    if loading {
        ui.add_space(3.0);
        ui.label(RichText::new(t("Working…")).size(11.5).color(pal.muted));
    }

    // ---- official presets (Claude Code / Codex / DeepSeek) ----
    ui.add_space(8.0);
    ui.label(RichText::new(t("Official repositories")).size(12.0).color(pal.text).strong());
    ui.add_space(3.0);
    let presets = app.sources.presets.clone();
    let mut connect_url: Option<String> = None;
    for p in &presets {
        let id = field_str(p, "id").to_string();
        let name = field_str(p, "name").to_string();
        let url = field_str(p, "url").to_string();
        let ecosystem = field_str(p, "ecosystem").to_string();
        let description = field_str(p, "description").to_string();
        let connected = p.get("connected").and_then(|c| c.as_bool()).unwrap_or(false);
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
                        } else if crate::ui::text_button(ui, pal, &t("Connect"), Btn::Soft, !loading).clicked() {
                            connect_url = Some(if url.is_empty() { id.clone() } else { url.clone() });
                        }
                    });
                });
            });
        ui.add_space(3.0);
    }
    if let Some(url) = connect_url {
        app.add_source(&url, ctx);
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
        let ecosystem = field_str(s, "ecosystem").to_string();
        let kind = field_str(s, "kind").to_string();
        let path = field_str(s, "path").to_string();
        let remote = s.get("remote").and_then(|r| r.as_bool()).unwrap_or(false);
        let skills = s.get("skills").and_then(|x| x.as_u64()).unwrap_or(0);
        let plugins = s.get("plugins").and_then(|x| x.as_u64()).unwrap_or(0);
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
