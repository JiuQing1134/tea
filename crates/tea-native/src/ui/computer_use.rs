//! Settings → Computer Use page (`<config dir>/cua_config.json`).
//!
//! Reads and writes `tea_config::cua`'s `CuaConfig`: the master enable switch,
//! the `allow_system_input` toggle and the per-application consent grants
//! recorded by the `computer` / `computer_act` tools. Changes apply to new
//! sessions (tool registration happens at session start).

use eframe::egui::{self, Align, CornerRadius, FontId, Layout, Margin, RichText, Ui};
use tea_config::cua::{revoke_app, AppGrant};

use crate::app::NativeApp;
use crate::i18n::{t, tv};
use crate::theme::Palette;
use crate::ui::Btn;

/// Page body for `SettingsPage::ComputerUse` (drawn inside the settings
/// sheet's scroll area).
pub(crate) fn draw_computer_use_page(app: &mut NativeApp, ui: &mut Ui, _ctx: &egui::Context) {
    let pal = app.theme.palette();
    let path = app.cua_config_path();
    let mut cfg = app.load_cua_config();
    app.cua_enable_rect = None;
    app.cua_system_input_rect = None;
    app.cua_revoke_rects.clear();

    ui.add(
        egui::Label::new(
            RichText::new(t(
                "Tea can observe and control local applications on this computer. It is off by default; approval is granted per application and tied to its executable path.",
            ))
            .size(11.5)
            .color(pal.muted),
        )
        .wrap(),
    );
    ui.add_space(8.0);

    let collapsed_main = app.settings.collapsed_sections.iter().any(|s| s == "Computer Use");
    let before = cfg.clone();
    if crate::ui::settings::section(pal, ui, "Computer Use", collapsed_main, |ui| {
        let enable_resp = ui.checkbox(&mut cfg.enabled, RichText::new(t("Enable Computer Use")).size(12.0).color(pal.text));
        app.cua_enable_rect = Some(enable_resp.rect);
        ui.add(egui::Label::new(RichText::new(t("Applies to new sessions — tool registration happens at session start.")).size(11.0).color(pal.muted)).wrap());
        ui.add_space(8.0);
        let system_input_resp = ui
            .add_enabled_ui(cfg.enabled, |ui| {
                ui.checkbox(&mut cfg.allow_system_input, RichText::new(t("Allow system mouse & keyboard")).size(12.0).color(pal.text))
            })
            .inner;
        app.cua_system_input_rect = Some(system_input_resp.rect);
        if cfg.enabled {
            ui.add(
                egui::Label::new(
                    RichText::new(t("Only needed for real mouse and keyboard input (SendInput); synthetic window messages work without it."))
                        .size(11.0)
                        .color(pal.muted),
                )
                .wrap(),
            );
        }
    }) {
        app.toggle_section("Computer Use");
    }

    let collapsed_apps = app.settings.collapsed_sections.iter().any(|s| s == "Authorized applications");
    let mut revoke: Option<String> = None;
    if crate::ui::settings::section(pal, ui, "Authorized applications", collapsed_apps, |ui| {
        if cfg.app_grants.is_empty() {
            ui.add(
                egui::Label::new(
                    RichText::new(t("No applications are authorized yet. Approve an app in a consent request to see it here.")).size(11.5).color(pal.muted),
                )
                .wrap(),
            );
        } else {
            for (app_id, grant) in &cfg.app_grants {
                grant_row(ui, pal, app_id, grant, &mut revoke, &mut app.cua_revoke_rects);
                ui.add_space(5.0);
            }
        }
    }) {
        app.toggle_section("Authorized applications");
    }
    if cfg != before || revoke.is_some() {
        let saved = app.update_cua_config(|current| {
            current.enabled = cfg.enabled;
            current.allow_system_input = cfg.allow_system_input;
            if let Some(app_id) = &revoke {
                revoke_app(current, app_id);
            }
        });
        if let Err(e) = saved {
            app.state.toast("error", tv("Saving Computer Use settings failed: {error}", &[("error", &e)]));
        }
    }

    ui.add_space(8.0);
    let path_text = path.display().to_string();
    let line = tv("Config file: {path}", &[("path", &path_text)]);
    let show = crate::ui::truncate_width(ui.painter(), &line, FontId::monospace(11.0), (ui.available_width() - 4.0).max(40.0));
    let resp = ui.add(egui::Label::new(RichText::new(show.clone()).font(FontId::monospace(11.0)).color(pal.muted)).selectable(false));
    if show != line {
        resp.on_hover_text(&line);
    }
}

/// One authorized-application row: app name + decision pill, executable path,
/// fingerprint/grant timestamp, and a Revoke button.
fn grant_row(ui: &mut Ui, pal: &Palette, app_id: &str, grant: &AppGrant, revoke: &mut Option<String>, revoke_rects: &mut Vec<(String, egui::Rect)>) {
    let decision = grant.decision.trim().to_ascii_lowercase();
    let name = if grant.app_name.trim().is_empty() { app_id } else { grant.app_name.trim() };
    egui::Frame::new().fill(pal.surface_2).corner_radius(CornerRadius::same(crate::ui::R_MD)).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let spacing = ui.spacing().item_spacing.x;
            let revoke_label = t("Revoke");
            let revoke_w = crate::ui::button_width(ui, &revoke_label);
            let text_max = (ui.available_width() - revoke_w - spacing - 6.0).max(60.0);
            ui.vertical(|ui| {
                ui.set_max_width(text_max);
                ui.horizontal(|ui| {
                    let pill_w = 64.0;
                    let title_show = crate::ui::truncate_width(ui.painter(), name, FontId::proportional(12.0), (text_max - pill_w - 6.0).max(40.0));
                    let title_resp = ui.add(egui::Label::new(RichText::new(title_show.clone()).size(12.0).color(pal.text).strong()).selectable(false));
                    if title_show != name {
                        title_resp.on_hover_text(name);
                    }
                    let (label, fg, bg) = match decision.as_str() {
                        "allow" => ("Allowed", pal.success, pal.success_soft),
                        "deny" => ("Denied", pal.danger, pal.danger_soft),
                        _ => ("Unknown", pal.muted, pal.surface_3),
                    };
                    crate::ui::pill(ui, pal, &t(label), fg, bg, pal.border);
                });
                let path_show = crate::ui::truncate_width(ui.painter(), app_id, FontId::monospace(11.0), text_max);
                let path_resp = ui.add(egui::Label::new(RichText::new(path_show.clone()).font(FontId::monospace(11.0)).color(pal.text_2)).selectable(false));
                if path_show != app_id {
                    path_resp.on_hover_text(app_id);
                }
                let stamp = if grant.stamp.trim().is_empty() { "—" } else { grant.stamp.trim() };
                let when = if grant.granted_at.trim().is_empty() { "—" } else { grant.granted_at.trim() };
                let detail = tv("Fingerprint {stamp} · granted {when}", &[("stamp", stamp), ("when", when)]);
                let detail_show = crate::ui::truncate_width(ui.painter(), &detail, FontId::proportional(11.0), text_max);
                let detail_resp = ui.add(egui::Label::new(RichText::new(detail_show.clone()).size(11.0).color(pal.muted)).selectable(false));
                if detail_show != detail {
                    detail_resp.on_hover_text(&detail);
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let resp = crate::ui::text_button(ui, pal, &revoke_label, Btn::Ghost, true);
                revoke_rects.push((app_id.to_string(), resp.rect));
                if resp.clicked() {
                    *revoke = Some(app_id.to_string());
                }
            });
        });
    });
}
