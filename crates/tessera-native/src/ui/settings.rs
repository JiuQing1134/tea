//! Settings hub overlay: category home + sub-pages (Appearance & language, Models &
//! API provider profiles, Prompts). The former New session settings, Workspace trust and
//! Host/balance/session pages are now small dialogs (`crate::ui::overlays::draw_dialog`)
//! that reuse the content functions below (`session_defaults`, `trust`, `about`).

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, ScrollArea, Sense, Stroke, Ui, UiBuilder};
use serde_json::Value;

use crate::app::{ComposerMode, NativeApp, ProfileDraft, PromptDraft, SettingsPage};
use crate::i18n::{self, t, tv, Lang};
use crate::icons::{self, Icon};
use crate::theme::{Palette, ThemeId};
use crate::ui::Btn;

fn page_title(p: SettingsPage) -> &'static str {
    match p {
        SettingsPage::Home => "Settings",
        SettingsPage::Appearance => "Appearance & language",
        SettingsPage::Providers => "Models & API",
        SettingsPage::Prompts => "Prompts",
        SettingsPage::Skills => "Skills",
        SettingsPage::Plugins => "Plugins",
        SettingsPage::AgentSession => "Agent & session",
        SettingsPage::Trust => "Workspace trust",
        SettingsPage::Host => "Host, balance & session",
    }
}

fn page_sub(p: SettingsPage) -> &'static str {
    match p {
        SettingsPage::Home => "",
        SettingsPage::Appearance => "Theme palette and interface language",
        SettingsPage::Providers => "OpenAI-compatible and Anthropic endpoints with their API keys",
        SettingsPage::Prompts => "Saved prompt templates — click one to insert it into the composer",
        SettingsPage::Skills => "Installed skills and the bundled catalog — install, remove or inspect",
        SettingsPage::Plugins => "Installed plugins and the bundled catalog — install, enable, disable or inspect",
        SettingsPage::AgentSession => "Agent permissions, reasoning, planning, verification and step budget for new and current sessions",
        SettingsPage::Trust => "Workspace trust, session safety and persisted approvals",
        SettingsPage::Host => "Sidecar binary, session state and provider balance",
    }
}

pub fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    if !app.settings_open {
        return;
    }
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let sheet_w = (screen.width() - 60.0).clamp(380.0, 940.0);
    let sheet_h = (screen.height() - 90.0).clamp(340.0, 660.0).min(screen.height() - 30.0);
    // Floating, draggable, non-modal sheet: no backdrop, clicks outside reach the main UI.
    let (pos, dragging) = crate::ui::overlays::float_pos(app, ctx, "settings", sheet_w, sheet_h);
    let page = if app.settings_page == SettingsPage::Home { SettingsPage::Appearance } else { app.settings_page };
    let area = egui::Area::new(egui::Id::new("settings-sheet")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_XXL))
            .inner_margin(Margin::same(0))
            .shadow(egui::Shadow { offset: [0, 12], blur: 40, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(sheet_w);
                ui.set_min_height(sheet_h);
                ui.set_max_height(sheet_h);
                let origin = ui.cursor().min;
                let total = Rect::from_min_size(origin, vec2(sheet_w, sheet_h));
                // Left nav column (settings categories, like a sidebar).
                let nav_w = 224.0_f32.min(sheet_w * 0.38);
                let nav_rect = Rect::from_min_max(total.min, pos2(total.left() + nav_w, total.bottom()));
                let content_rect = Rect::from_min_max(pos2(nav_rect.right(), total.top()), total.max);
                let nav_cr = CornerRadius { nw: crate::ui::R_XXL, ne: 0, sw: crate::ui::R_XXL, se: 0 };
                ui.painter().rect_filled(nav_rect, nav_cr, pal.surface_2);
                ui.painter().rect_filled(
                    Rect::from_min_max(pos2(nav_rect.right() - 1.0, nav_rect.top() + 16.0), pos2(nav_rect.right(), nav_rect.bottom() - 16.0)),
                    0.0,
                    pal.border,
                );
                ui.scope_builder(UiBuilder::new().max_rect(nav_rect.shrink2(vec2(10.0, 14.0))), |ui| {
                    draw_nav(app, ui, page, ctx);
                });
                // Right content: page header + scrollable body.
                let cr = content_rect.shrink2(vec2(22.0, 16.0));
                ui.scope_builder(UiBuilder::new().max_rect(cr).layout(Layout::top_down(Align::Min)), |ui| {
                    ui.set_width(cr.width());
                    ui.set_max_height(cr.height());
                    ui.horizontal(|ui| {
                        // Drag handle: the whole top strip of the content column, from the
                        // card's very top edge (including the 16 px frame margin above the
                        // header) down past the title row. The close/refresh buttons are
                        // registered afterwards and win clicks on their own rects.
                        let cursor_min = ui.cursor().min;
                        let strip = Rect::from_min_max(pos2(total.left() + nav_w, total.top()), pos2(total.right(), cursor_min.y + 40.0));
                        let _ = crate::ui::overlays::drag_region(ui, "settings", strip);
                        ui.vertical(|ui| {
                            ui.add(egui::Label::new(RichText::new(t(page_title(page))).size(16.5).color(pal.text).strong()).selectable(false));
                            if !page_sub(page).is_empty() {
                                ui.add(egui::Label::new(RichText::new(t(page_sub(page))).size(11.5).color(pal.muted)).selectable(false));
                            }
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if crate::ui::icon_button(ui, pal, Icon::Close, 26.0, false, t("Close")).clicked() {
                                app.settings_open = false;
                            }
                            if crate::ui::icon_button(ui, pal, Icon::Refresh, 26.0, false, t("Refresh")).clicked() {
                                match page {
                                    SettingsPage::Skills => app.load_skills(ctx),
                                    SettingsPage::Plugins => app.load_plugins(ctx),
                                    _ => {
                                        app.refresh_profiles();
                                        app.refresh_trust();
                                        app.refresh_persisted_approvals();
                                    }
                                }
                            }
                        });
                    });
                    ui.add_space(10.0);
                    let h = ui.available_height().max(40.0);
                    ScrollArea::vertical().id_salt(("settings-scroll", page_title(page))).max_height(h).auto_shrink([false, false]).show(ui, |ui| match page {
                        SettingsPage::Appearance => appearance(app, ui, ctx),
                        SettingsPage::Providers => providers(app, ui, ctx),
                        SettingsPage::Prompts => prompts(app, ui, ctx),
                        SettingsPage::Skills => {
                            if !app.skills.loaded && !app.skills.loading {
                                app.load_skills(ctx);
                            }
                            crate::ui::sidebar::draw_skills_embedded(app, ui, ctx);
                        }
                        SettingsPage::Plugins => {
                            if !app.plugins.loaded && !app.plugins.loading {
                                app.load_plugins(ctx);
                            }
                            crate::ui::sidebar::draw_plugins_embedded(app, ui, ctx);
                        }
                        SettingsPage::AgentSession => session_defaults(app, ui),
                        SettingsPage::Trust => trust(app, ui),
                        SettingsPage::Host => about(app, ui, ctx),
                        SettingsPage::Home => appearance(app, ui, ctx),
                    });
                });
            });
    });
    crate::ui::overlays::commit_window(app, "settings", pos, dragging, area.response.rect);
}

/// Left-hand category list inside the settings sheet (mirrors a sidebar: back + pages).
/// Every configurable area — including Skills, Plugins, agent/session defaults, workspace
/// trust and host status — is reachable from here.
fn draw_nav(app: &mut NativeApp, ui: &mut Ui, page: SettingsPage, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.set_width(ui.available_width());
    ui.with_layout(Layout::top_down(Align::Min), |ui| {
        let w = ui.available_width();
        // Back row (returns to the app)
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 36.0), Sense::click());
        crate::ui::accessible_button(&resp, t("Back"));
        if resp.hovered() {
            ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), pal.surface_3);
        }
        icons::draw(
            ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(15.0, 15.0)),
            Icon::Back,
            if resp.hovered() { pal.text } else { pal.text_2 },
        );
        ui.painter().text(
            pos2(rect.left() + 36.0, rect.center().y),
            Align2::LEFT_CENTER,
            t("Back"),
            FontId::proportional(13.0),
            if resp.hovered() { pal.text } else { pal.text_2 },
        );
        if resp.clicked() {
            app.settings_open = false;
        }
        ui.add_space(10.0);
        let avail_h = ui.available_height().max(40.0);
        egui::ScrollArea::vertical().id_salt("settings-nav-scroll").max_height(avail_h).auto_shrink([false, false]).show(ui, |ui| {
            let items: [(SettingsPage, Icon, &str); 8] = [
                (SettingsPage::Appearance, Icon::Sparkle, "Appearance & language"),
                (SettingsPage::Providers, Icon::Settings, "Models & API"),
                (SettingsPage::Prompts, Icon::Prompts, "Prompts"),
                (SettingsPage::Skills, Icon::Skills, "Skills"),
                (SettingsPage::Plugins, Icon::Plugins, "Plugins"),
                (SettingsPage::AgentSession, Icon::Sliders, "Agent & session"),
                (SettingsPage::Trust, Icon::Shield, "Workspace trust"),
                (SettingsPage::Host, Icon::Info, "Host, balance & session"),
            ];
            for (p, icon, label) in items {
                let active = page == p;
                let (rect, resp) = ui.allocate_exact_size(vec2(w, 38.0), Sense::click());
                crate::ui::accessible_button(&resp, t(label));
                let fill = if active {
                    pal.selected
                } else if resp.hovered() {
                    pal.surface_3
                } else {
                    Color32::TRANSPARENT
                };
                if fill != Color32::TRANSPARENT {
                    ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), fill);
                }
                let fg = if active {
                    pal.primary_ink
                } else if resp.hovered() {
                    pal.text
                } else {
                    pal.text_2
                };
                icons::draw(ui.painter(), Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(16.0, 16.0)), icon, fg);
                ui.painter().text(
                    pos2(rect.left() + 36.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    crate::ui::truncate(&t(label), 26),
                    FontId::proportional(13.0),
                    if active { pal.primary_ink } else { pal.text },
                );
                if resp.clicked() && !active {
                    app.settings_page = p;
                    match p {
                        SettingsPage::Providers => {
                            app.refresh_profiles();
                            app.profile_draft = None;
                        }
                        SettingsPage::Skills => {
                            if !app.skills.loaded {
                                app.load_skills(ctx);
                            }
                        }
                        SettingsPage::Plugins => {
                            if !app.plugins.loaded {
                                app.load_plugins(ctx);
                            }
                        }
                        SettingsPage::Trust => {
                            app.refresh_trust();
                            app.refresh_persisted_approvals();
                        }
                        _ => {}
                    }
                }
                ui.add_space(2.0);
            }
        });
        // Round 31 R8: the status summary that used to sit at the bottom of the nav
        // column (theme · language / saved providers / policy / workspace trust) was
        // removed — the user asked for those four lines not to be shown separately.
    });
}

/// A settings card with a clickable header that collapses/expands the section.
/// Returns `true` when the header was clicked (the caller flips the persisted
/// `collapsed_sections` entry), so the collapse state survives restarts.
/// Single-line form field with one consistent height (28px, like buttons / combo boxes)
/// and font across all Settings pages.
fn text_field(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str, width: f32, mono: bool) -> egui::Response {
    crate::ui::text_field(ui, pal, value, hint, width, mono)
}

fn section(pal: &Palette, ui: &mut Ui, title: &str, collapsed: bool, add: impl FnOnce(&mut Ui)) -> bool {
    let mut toggled = false;
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_XL))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    let icon = if collapsed { Icon::ChevronRight } else { Icon::ChevronDown };
                    let (r, ir) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::click());
                    crate::ui::accessible_button(&ir, format!("{} {}", t(if collapsed { "Expand" } else { "Collapse" }), t(title)));
                    icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(13.0, 13.0)), icon, if ir.hovered() { pal.text } else { pal.text_2 });
                    let lr = ui.add(egui::Label::new(RichText::new(t(title)).size(12.5).color(pal.text).strong()).sense(Sense::click()));
                    crate::ui::accessible_button(&lr, format!("{} {}", t(if collapsed { "Expand" } else { "Collapse" }), t(title)));
                    if ir.hovered() || lr.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if ir.clicked() || lr.clicked() {
                        toggled = true;
                    }
                });
                if !collapsed {
                    ui.add_space(6.0);
                    add(ui);
                }
            });
        });
    ui.add_space(8.0);
    toggled
}
fn appearance(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let current = app.theme;
    let mut pick: Option<ThemeId> = None;
    app.theme_item_rects.clear();
    let collapsed_0 = app.settings.collapsed_sections.iter().any(|s| s == "Theme");
    if section(pal, ui, "Theme", collapsed_0, |ui| {
        // Round 31 R5: one quiet row of borderless solid colour dots (each filled with
        // that theme's own canvas colour) followed by the theme name. The selected theme
        // is tinted with the primary ink and gets a small vector check mark — no large
        // filled cards, no outlines around the dots.
        egui::Frame::new().fill(pal.surface_2).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(10, 0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 2.0);
                for th in ThemeId::ALL {
                    let p = th.palette();
                    let active = current == th;
                    let text = t(th.label_key());
                    let font = FontId::proportional(12.5);
                    let text_w = ui.painter().layout_no_wrap(text.clone(), font.clone(), Color32::PLACEHOLDER).size().x;
                    // left pad 4 + dot 14 + gap 6 + name + [gap 2 + check 11] + right pad 10
                    let w = 4.0 + 14.0 + 6.0 + text_w + if active { 2.0 + 11.0 } else { 0.0 } + 10.0;
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click());
                    app.theme_item_rects.push((th, rect));
                    crate::ui::accessible_button(&resp, format!("{} {}{}", t("Theme"), text, if active { " ✓" } else { "" }));
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        if !active {
                            ui.painter().rect_filled(rect, CornerRadius::same(8), pal.surface_3);
                        }
                    }
                    // Borderless solid dot in the theme's own canvas colour.
                    ui.painter().circle_filled(pos2(rect.left() + 4.0 + 7.0, rect.center().y), 7.0, p.canvas);
                    let fg = if active { pal.primary_ink } else { pal.text_2 };
                    ui.painter().text(pos2(rect.left() + 24.0, rect.center().y), Align2::LEFT_CENTER, &text, font, fg);
                    if active {
                        // Tiny check mark centred in the trailing 11px slot.
                        let c = pos2(rect.right() - 10.0 - 5.5, rect.center().y);
                        let pts = vec![pos2(c.x - 4.0, c.y), pos2(c.x - 1.0, c.y + 3.0), pos2(c.x + 4.5, c.y - 3.5)];
                        ui.painter().add(egui::Shape::line(pts, Stroke::new(1.8_f32, pal.primary_ink)));
                    }
                    if resp.clicked() && !active {
                        pick = Some(th);
                    }
                }
            });
        });
        ui.add_space(6.0);
        ui.label(RichText::new(t("Color themes apply instantly and are remembered on this device.")).size(11.0).color(pal.muted));
    }) {
        app.toggle_section("Theme");
    };
    if let Some(th) = pick {
        app.set_theme(th, ctx);
    }
    let pal = app.theme.palette();
    let cur_lang = i18n::lang();
    let collapsed_1 = app.settings.collapsed_sections.iter().any(|s| s == "Language");
    if section(pal, ui, "Language", collapsed_1, |ui| {
        let mut selected = cur_lang;
        egui::ComboBox::from_id_salt("settings-lang").selected_text(RichText::new(cur_lang.label()).size(12.5).color(pal.text)).width(200.0).show_ui(
            ui,
            |ui| {
                for l in Lang::ALL {
                    if ui.selectable_label(l == cur_lang, l.label()).clicked() {
                        selected = l;
                    }
                }
            },
        );
        ui.label(RichText::new("简体中文 / English / 日本語 / 한국어 / Русский / Français / Deutsch").size(11.0).color(pal.muted));
        if selected != cur_lang {
            app.set_lang(selected, ctx);
        }
    }) {
        app.toggle_section("Language");
    };
    let _ = icons::Icon::Info;
}

fn providers(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    if app.profile_draft.is_some() {
        profile_editor(app, ui, ctx);
        return;
    }
    let profiles = app.profiles.clone();
    let collapsed_2 = app.settings.collapsed_sections.iter().any(|s| s == "Saved providers");
    if section(pal, ui, "Saved providers", collapsed_2, |ui| {
        if profiles.is_empty() {
            ui.label(RichText::new(t("No providers yet. Add one to use OpenAI / Anthropic endpoints with your own API key.")).size(12.0).color(pal.muted));
        }
        let mut edit: Option<ProfileDraft> = None;
        let mut del: Option<String> = None;
        for p in &profiles {
            let kind = if p.kind == "anthropic" { "Anthropic Messages" } else { "OpenAI-compatible" };
            egui::Frame::new()
                .fill(pal.surface_2)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(CornerRadius::same(crate::ui::R_LG))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&p.name).size(13.0).color(pal.text).strong());
                            crate::ui::pill(ui, pal, kind, pal.primary_ink, pal.primary_soft, pal.primary_soft_2);
                            ui.label(
                                RichText::new(format!("{}: {}", t("API Key"), if p.has_key { p.key_hint.clone() } else { t("No API key saved").to_string() }))
                                    .size(11.0)
                                    .color(pal.muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if crate::ui::icon_button(ui, pal, Icon::Trash, 22.0, false, t("Delete")).clicked() {
                                    del = Some(p.id.clone());
                                }
                                if crate::ui::icon_button(ui, pal, Icon::Edit, 22.0, false, t("Edit")).clicked() {
                                    edit = Some(ProfileDraft::from_view(p));
                                }
                            });
                        });
                        ui.label(RichText::new(crate::ui::truncate(&p.base_url, 70)).font(FontId::monospace(10.5)).color(pal.text_2));
                        if !p.model.is_empty() {
                            ui.label(RichText::new(format!("{}: {}", t("Default model"), p.model)).size(11.0).color(pal.muted));
                        }
                    });
                });
            ui.add_space(5.0);
        }
        if let Some(d) = edit {
            app.profile_draft = Some(d);
        }
        if let Some(id) = del {
            app.delete_profile(&id);
        }
        ui.add_space(4.0);
        if crate::ui::text_button(ui, pal, &format!("+ {}", t("Add provider")), Btn::Primary, true).clicked() {
            app.profile_draft = Some(ProfileDraft::blank());
        }
    }) {
        app.toggle_section("Saved providers");
    };
    let collapsed_3 = app.settings.collapsed_sections.iter().any(|s| s == "Providers");
    if section(pal, ui, "Providers", collapsed_3, |ui| {
        ui.label(RichText::new(t("Saved profiles are used from the composer model button; the API key is passed to the sidecar through its environment only (never on the command line).")).size(11.5).color(pal.muted));
        ui.label(RichText::new(format!("{}: {}", t("Stored at"), app.providers_path)).font(FontId::monospace(10.5)).color(pal.muted));
    }) {
        app.toggle_section("Providers");
    };
    let _ = ctx;
}

fn profile_editor(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let Some(draft) = app.profile_draft.as_mut() else { return };
    let mut save = false;
    let mut cancel = false;
    let mut fetch = false;
    let mut preset: Option<&'static str> = None;
    let mut select_all = false;
    let mut clear_models = false;
    ui.label(RichText::new(t(if draft.editing_id.is_some() { "Edit provider" } else { "Add provider" })).size(13.0).color(pal.text).strong());
    ui.add_space(6.0);
    let mut copy_key = String::new();
    let mut copy_requested = false;
    egui::Grid::new("prov-grid").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
        ui.label(RichText::new(t("Name")).size(12.0).color(pal.text_2));
        text_field(ui, pal, &mut draft.name, &t("e.g. company account"), 360.0, false);
        ui.end_row();
        ui.label(RichText::new(t("Note")).size(12.0).color(pal.text_2));
        text_field(ui, pal, &mut draft.note, "", 360.0, false);
        ui.end_row();
        ui.label(RichText::new(t("Website")).size(12.0).color(pal.text_2));
        text_field(ui, pal, &mut draft.website, "https://…", 360.0, false);
        ui.end_row();
        ui.label(RichText::new(t("Upstream format")).size(12.0).color(pal.text_2));
        ui.horizontal(|ui| {
            let is_oai = draft.kind == "openai";
            if ui.selectable_label(!is_oai, t("Anthropic Messages")).clicked() {
                draft.kind = "anthropic".into();
            }
            if ui.selectable_label(is_oai, t("OpenAI-compatible (/chat/completions)")).clicked() {
                draft.kind = "openai".into();
                draft.auth = "bearer".into();
            }
        });
        ui.end_row();
        if draft.kind == "anthropic" {
            ui.label(RichText::new("Auth").size(12.0).color(pal.text_2));
            ui.horizontal(|ui| {
                let xkey = draft.auth != "bearer";
                if ui.selectable_label(xkey, "x-api-key").clicked() {
                    draft.auth = "x-api-key".into();
                }
                if ui.selectable_label(!xkey, "Authorization: Bearer").clicked() {
                    draft.auth = "bearer".into();
                }
            });
            ui.end_row();
        }
        ui.label(RichText::new(t("Request URL")).size(12.0).color(pal.text_2));
        text_field(ui, pal, &mut draft.base_url, "https://api.example.com/v1", 360.0, true);
        ui.end_row();
        ui.label(RichText::new("API Key").size(12.0).color(pal.text_2));
        ui.horizontal(|ui| {
            let hint = if draft.editing_id.is_some() {
                let masked = if draft.key_hint.is_empty() { "••••".to_string() } else { draft.key_hint.clone() };
                t("Saved ({hint}) — leave blank to keep").replace("{hint}", &masked)
            } else {
                t("sk-…")
            };
            let te = egui::TextEdit::singleline(&mut draft.api_key)
                .password(!draft.show_key)
                .hint_text(RichText::new(hint).size(12.0).color(pal.placeholder))
                .desired_width(250.0)
                .font(FontId::monospace(12.0))
                .text_color(pal.text)
                .margin(Margin::symmetric(8, 5));
            ui.add(te);
            if crate::ui::text_button(ui, pal, &t(if draft.show_key { "Hide key" } else { "Show key" }), Btn::Ghost, true).clicked() {
                draft.show_key = !draft.show_key;
            }
            copy_key = draft.api_key.clone();
            let copy_enabled = !copy_key.trim().is_empty();
            let _ = &copy_key;
            if crate::ui::text_button(ui, pal, &t("Copy"), Btn::Ghost, copy_enabled).clicked() {
                copy_requested = true;
            }
        });
        ui.end_row();
        ui.label(RichText::new(t("Default model")).size(12.0).color(pal.text_2));
        ui.horizontal(|ui| {
            text_field(ui, pal, &mut draft.model, "", 240.0, true);
            if crate::ui::text_button(ui, pal, &t("Fetch model list"), Btn::Soft, !draft.models_loading).clicked() {
                fetch = true;
            }
        });
        ui.end_row();
    });
    // The fetch progress sits below the grid: inside the "Default model" row the spinner and
    // the localized label overflowed the settings sheet in de / fr / ru.
    if draft.models_loading {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(t("Fetching models…")).size(11.0).color(pal.muted));
        });
    }
    if copy_requested && !copy_key.trim().is_empty() {
        ctx.copy_text(copy_key.trim().to_string());
    }
    let _ = &copy_requested;
    if let Some(err) = &draft.error {
        ui.label(RichText::new(err).size(11.5).color(pal.danger));
    }
    if !draft.models.is_empty() {
        ui.add_space(4.0);
        let picked_n = draft.models.iter().filter(|m| draft.picked.contains(m)).count();
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Available models")).size(11.0).color(pal.muted).strong());
            ui.label(
                RichText::new(tv("{picked} / {total} models selected", &[("picked", &picked_n.to_string()), ("total", &draft.models.len().to_string())]))
                    .size(11.0)
                    .color(pal.success),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if crate::ui::text_button(ui, pal, &t("Clear"), Btn::Subtle, picked_n > 0).clicked() {
                    clear_models = true;
                }
                if crate::ui::text_button(ui, pal, &t("Select all"), Btn::Subtle, picked_n < draft.models.len()).clicked() {
                    select_all = true;
                }
            });
        });
        ScrollArea::vertical().id_salt("fetched-models").max_height(110.0).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for m in draft.models.clone() {
                    let picked = draft.picked.contains(&m);
                    let is_default = draft.model.trim() == m;
                    // ✓ = offered in the chat model picker, ★ = default model for new sessions.
                    // Click a chip to toggle it in/out of the provider's model list.
                    let label = match (picked, is_default) {
                        (true, true) => format!("✓★ {m}"),
                        (true, false) => format!("✓ {m}"),
                        (false, true) => format!("★ {m}"),
                        (false, false) => m.clone(),
                    };
                    if crate::ui::text_button(ui, pal, &label, if picked { Btn::Soft } else { Btn::Subtle }, true).clicked() {
                        if let Some(pos) = draft.picked.iter().position(|x| x == &m) {
                            draft.picked.remove(pos);
                        } else {
                            draft.picked.push(m.clone());
                            if draft.model.trim().is_empty() {
                                draft.model = m.clone();
                            }
                        }
                    }
                }
            });
        });
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(t("Quick fill")).size(11.0).color(pal.muted));
        for (label, id) in [("Anthropic", "anthropic"), ("OpenAI", "openai"), ("DeepSeek", "deepseek")] {
            if crate::ui::text_button(ui, pal, label, Btn::Ghost, true).clicked() {
                preset = Some(id);
            }
        }
    });
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if crate::ui::text_button(ui, pal, &t("Save provider"), Btn::Primary, true).clicked() {
            save = true;
        }
        if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
            cancel = true;
        }
    });
    // Apply deferred actions (avoid holding the &mut draft borrow).
    if let Some(p) = preset {
        if let Some(d) = app.profile_draft.as_mut() {
            match p {
                "anthropic" => {
                    d.kind = "anthropic".into();
                    d.auth = "x-api-key".into();
                    d.base_url = "https://api.anthropic.com".into();
                    if d.model.is_empty() {
                        d.model = "claude-sonnet-4-5".into();
                    }
                }
                "openai" => {
                    d.kind = "openai".into();
                    d.auth = "bearer".into();
                    d.base_url = "https://api.openai.com/v1".into();
                }
                _ => {
                    d.kind = "openai".into();
                    d.auth = "bearer".into();
                    d.base_url = "https://api.deepseek.com".into();
                    if d.model.is_empty() {
                        d.model = "deepseek-flash".into();
                    }
                }
            }
        }
    }
    if select_all {
        if let Some(d) = app.profile_draft.as_mut() {
            d.picked = d.models.clone();
            if d.model.trim().is_empty() {
                d.model = d.models.first().cloned().unwrap_or_default();
            }
        }
    }
    if clear_models {
        if let Some(d) = app.profile_draft.as_mut() {
            d.picked.clear();
        }
    }
    if fetch {
        app.fetch_models_for_draft(ctx);
        // keep the just-set loading flag visible even though the draft was borrowed above
        ctx.request_repaint();
    }
    if cancel {
        app.profile_draft = None;
    }
    if save {
        app.save_profile_draft(ctx);
    }
}

/// Prompt templates (moved here from the left sidebar): create / edit / delete reusable
/// prompts and insert one into the composer with a click.
fn prompts(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.horizontal(|ui| {
        if crate::ui::text_button(ui, pal, &format!("+ {}", t("New prompt")), Btn::Primary, true).clicked() {
            app.prompt_draft = Some(PromptDraft { index: None, title: String::new(), text: String::new() });
            crate::ui::overlays::raise_window(ctx, "prompt");
        }
    });
    ui.add_space(8.0);
    if app.settings.prompts.is_empty() {
        ui.label(RichText::new(t("No prompts yet. Save reusable prompts and click one to insert it into the composer.")).size(12.0).color(pal.muted));
    }
    let mut use_idx: Option<usize> = None;
    let mut edit_idx: Option<usize> = None;
    let mut del_idx: Option<usize> = None;
    for (i, p) in app.settings.prompts.iter().enumerate() {
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_LG))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(if p.title.is_empty() { t("(untitled)") } else { p.title.clone() }).size(13.0).color(pal.text).strong());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if crate::ui::icon_button(ui, pal, Icon::Trash, 22.0, false, t("Delete")).clicked() {
                                del_idx = Some(i);
                            }
                            if crate::ui::icon_button(ui, pal, Icon::Edit, 22.0, false, t("Edit prompt")).clicked() {
                                edit_idx = Some(i);
                            }
                        });
                    });
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&p.text, 220)).size(11.5).color(pal.muted)).wrap());
                    ui.add_space(4.0);
                    if crate::ui::text_button(ui, pal, &t("Use prompt"), Btn::Soft, true).clicked() {
                        use_idx = Some(i);
                    }
                });
            });
        ui.add_space(6.0);
    }
    if let Some(i) = use_idx {
        if let Some(p) = app.settings.prompts.get(i).cloned() {
            app.composer_mode = ComposerMode::Chat;
            app.composer_text = p.text;
            app.composer_focus = true;
            app.active_tab = "agent".into();
            app.settings_open = false;
        }
    }
    if let Some(i) = edit_idx {
        if let Some(p) = app.settings.prompts.get(i).cloned() {
            app.prompt_draft = Some(PromptDraft { index: Some(i), title: p.title, text: p.text });
            crate::ui::overlays::raise_window(ctx, "prompt");
        }
    }
    if let Some(i) = del_idx {
        app.settings.prompts.remove(i);
        let _ = app.settings.save(&app.cfg_dir);
    }
}

pub(crate) fn session_defaults(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    let collapsed_4 = app.settings.collapsed_sections.iter().any(|s| s == "Policy");
    if section(pal, ui, "Policy", collapsed_4, |ui| {
        ui.horizontal(|ui| {
            for (mode, label) in [("workspace-write", "Smart authorization"), ("read-only", "Read only"), ("full-access", "Full access")] {
                // Highlight what the running sidecar actually enforces (server state),
                // falling back to the saved setting when disconnected.
                let active = app.active_policy_mode() == mode;
                if crate::ui::text_button(ui, pal, &t(label), if active { Btn::Soft } else { Btn::Ghost }, true).clicked() && !active {
                    app.set_policy_mode(mode);
                }
            }
        });
    }) {
        app.toggle_section("Policy");
    };
    let collapsed_5 = app.settings.collapsed_sections.iter().any(|s| s == "Plan");
    if section(pal, ui, "Plan", collapsed_5, |ui| {
        ui.checkbox(&mut app.settings.plan_first, RichText::new(t("Plan before acting (plan_first)")).size(12.0).color(pal.text));
        ui.checkbox(&mut app.settings.verify_gate, RichText::new(t("Verify on stop (verify_gate)")).size(12.0).color(pal.text));
    }) {
        app.toggle_section("Plan");
    };
    let collapsed_reasoning = app.settings.collapsed_sections.iter().any(|s| s == "Reasoning");
    if section(pal, ui, "Reasoning", collapsed_reasoning, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Reasoning effort")).size(12.0).color(pal.text_2));
            let cur = app.settings.reasoning_effort.clone();
            let mut pick: Option<&'static str> = None;
            let current_label = match cur.as_str() {
                "off" => t("Off"),
                "low" => t("Low"),
                "medium" => t("Medium"),
                "high" => t("High"),
                _ => t("Default"),
            };
            egui::ComboBox::from_id_salt("sd-reasoning-effort")
                .selected_text(RichText::new(current_label).size(12.5).color(pal.text))
                .height(28.0)
                .width(180.0)
                .show_ui(ui, |ui| {
                    for (value, label) in [("", "Default"), ("off", "Off"), ("low", "Low"), ("medium", "Medium"), ("high", "High")] {
                        if ui.selectable_label(cur == value, t(label)).clicked() && cur != value {
                            pick = Some(value);
                        }
                    }
                });
            if let Some(v) = pick {
                app.set_reasoning_effort(v);
            }
        });
    }) {
        app.toggle_section("Reasoning");
    };
    let collapsed_steps = app.settings.collapsed_sections.iter().any(|s| s == "Step budget");
    if section(pal, ui, "Step budget", collapsed_steps, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Max steps per turn")).size(12.0).color(pal.text_2));
            let mut n = app.settings.max_steps.clamp(1, 2000);
            if ui.add(egui::DragValue::new(&mut n).range(1..=2000).speed(1.0)).changed() && n != app.settings.max_steps {
                app.set_max_steps(n);
            }
        });
        let mut auto = app.settings.auto_continue;
        if ui.checkbox(&mut auto, RichText::new(t("Auto-continue when the step limit is reached")).size(12.0).color(pal.text)).changed() {
            app.settings.auto_continue = auto;
            let _ = app.settings.save(&app.cfg_dir);
        }
    }) {
        app.toggle_section("Step budget");
    };
    let collapsed_6 = app.settings.collapsed_sections.iter().any(|s| s == "Context window");
    if section(pal, ui, "Context window", collapsed_6, |ui| {
        text_field(ui, pal, &mut app.settings.context_window, &t("auto"), 160.0, true);
        ui.label(
            RichText::new(t("Optional — override the model's context window in tokens. Leave empty to use the model default.")).size(11.0).color(pal.muted),
        );
    }) {
        app.toggle_section("Context window");
    };
    let collapsed_7 = app.settings.collapsed_sections.iter().any(|s| s == "Provider");
    if section(pal, ui, "Provider", collapsed_7, |ui| {
        let mut options: Vec<(String, String)> = vec![
            ("mock".into(), "Mock (no key)".into()),
            ("deepseek".into(), "DeepSeek".into()),
            ("openai-compatible".into(), "OpenAI-compatible".into()),
            ("anthropic".into(), "Anthropic".into()),
        ];
        for p in &app.profiles {
            options.push((format!("profile:{}", p.id), format!("{} · {}", p.name, if p.kind == "anthropic" { "Anthropic" } else { "OpenAI" })));
        }
        let cur = app.settings.provider.clone();
        let mut next: Option<String> = None;
        egui::ComboBox::from_id_salt("sd-provider")
            .selected_text(
                RichText::new(options.iter().find(|(v, _)| *v == cur).map(|(_, l)| l.clone()).unwrap_or_else(|| cur.clone())).size(12.5).color(pal.text),
            )
            .height(28.0)
            .width(300.0)
            .show_ui(ui, |ui| {
                for (v, l) in &options {
                    if ui.selectable_label(*v == cur, l).clicked() && *v != cur {
                        next = Some(v.clone());
                    }
                }
            });
        if let Some(v) = next {
            crate::settings::set_provider(&mut app.settings, &v);
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Model")).size(12.0).color(pal.text_2));
            text_field(ui, pal, &mut app.settings.model, "", 220.0, true);
        });
        let _ = (pal.surface, Btn::Primary);
    }) {
        app.toggle_section("Provider");
    };
    let _ = app.settings.save(&app.cfg_dir);
    let _ = i18n::lang();
}

pub(crate) fn trust(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    match app.trust.clone() {
        None => {
            ui.label(RichText::new(t("Open a workspace folder first.")).size(12.0).color(pal.muted));
        }
        Some(tr) => {
            let trusted = tr.get("trusted").and_then(|v| v.as_bool()).unwrap_or(false);
            let root = tr.get("root").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let collapsed_8 = app.settings.collapsed_sections.iter().any(|s| s == "Workspace");
            if section(pal, ui, "Workspace", collapsed_8, |ui| {
                ui.label(RichText::new(&root).font(FontId::monospace(11.5)).color(pal.text));
                ui.horizontal(|ui| {
                    crate::ui::pill(
                        ui,
                        pal,
                        &t(if trusted { "trusted" } else { "not trusted" }),
                        if trusted { pal.success } else { pal.warning },
                        if trusted { pal.success_soft } else { pal.warning_soft },
                        pal.border,
                    );
                    if crate::ui::text_button(ui, pal, &t("Trust workspace"), Btn::Primary, !trusted).clicked() {
                        app.set_trust(true);
                    }
                    if crate::ui::text_button(ui, pal, &t("Revoke trust"), Btn::Ghost, trusted).clicked() {
                        app.set_trust(false);
                    }
                });
                if let Some(warn) = tr.get("warnings").and_then(|v| v.as_array()) {
                    for w in warn {
                        if let Some(s) = w.as_str() {
                            ui.label(RichText::new(format!("⚠ {s}")).size(11.5).color(pal.warning));
                        }
                    }
                }
            }) {
                app.toggle_section("Workspace");
            };
            let collapsed_security = app.settings.collapsed_sections.iter().any(|name| name == "Session safety");
            if section(pal, ui, "Session safety", collapsed_security, |ui| {
                ui.horizontal_wrapped(|ui| {
                    crate::ui::pill(
                        ui,
                        pal,
                        &t(if app.state.tainted { "Untrusted content in context" } else { "Context clean" }),
                        if app.state.tainted { pal.warning } else { pal.success },
                        if app.state.tainted { pal.warning_soft } else { pal.success_soft },
                        pal.border,
                    );
                    if app.state.tainted && crate::ui::text_button(ui, pal, &t("Clear taint"), Btn::Ghost, !app.state.is_busy() && !app.connecting).clicked() {
                        app.clear_taint();
                    }
                });
                if let Some(reason) = app.state.taint_reason.as_deref() {
                    ui.add(egui::Label::new(RichText::new(format!("{}: {reason}", t("Source"))).size(11.5).color(pal.muted)).wrap());
                } else {
                    ui.label(RichText::new(t("Untrusted tool output is quarantined until its source is reviewed.")).size(11.5).color(pal.muted));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} ({})", t("Persisted approvals"), app.persisted_approvals.len())).size(12.0).color(pal.text).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::text_button(ui, pal, &t("Refresh"), Btn::Ghost, !app.persisted_approvals_loading).clicked() {
                            app.refresh_persisted_approvals();
                        }
                        if app.persisted_approvals_loading {
                            ui.spinner();
                        }
                    });
                });
                if let Some(error) = &app.persisted_approvals_error {
                    ui.add(
                        egui::Label::new(RichText::new(tv("Could not read persisted approvals: {error}", &[("error", error)])).size(11.5).color(pal.warning))
                            .wrap(),
                    );
                }
                let approvals = app.persisted_approvals.clone();
                if approvals.is_empty() {
                    ui.label(RichText::new(t("No always-allow approvals are saved for this workspace.")).size(11.5).color(pal.muted));
                } else {
                    for (position, grant) in approvals.iter().enumerate() {
                        let action = grant.get("action").and_then(|value| value.as_str()).unwrap_or("action");
                        let resource = grant.get("resource").and_then(|value| value.as_str()).unwrap_or("?");
                        let tool = grant.get("tool").and_then(|value| value.as_str()).unwrap_or("");
                        let created = grant.get("created_at").and_then(|value| value.as_str()).unwrap_or("");
                        egui::Frame::new().fill(pal.surface_2).corner_radius(CornerRadius::same(crate::ui::R_MD)).inner_margin(Margin::symmetric(10, 8)).show(
                            ui,
                            |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(RichText::new(format!("{action} · {}", crate::ui::truncate(resource, 72))).size(11.5).color(pal.text));
                                        let detail = [tool, created].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ");
                                        if !detail.is_empty() {
                                            ui.label(RichText::new(detail).size(11.0).color(pal.muted));
                                        }
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if crate::ui::text_button(ui, pal, &t("Revoke"), Btn::Ghost, true).clicked() {
                                            app.revoke_persisted_approval(Some(position + 1));
                                        }
                                    });
                                });
                            },
                        );
                        ui.add_space(5.0);
                    }
                    ui.horizontal(|ui| {
                        if app.approval_clear_confirm {
                            if crate::ui::text_button(ui, pal, &t("Confirm clear all"), Btn::Danger, true).clicked() {
                                app.approval_clear_confirm = false;
                                app.revoke_persisted_approval(None);
                            }
                            if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
                                app.approval_clear_confirm = false;
                            }
                        } else if crate::ui::text_button(ui, pal, &t("Clear all approvals"), Btn::Ghost, true).clicked() {
                            app.approval_clear_confirm = true;
                        }
                    });
                }
            }) {
                app.toggle_section("Session safety");
            };
            if let Some(eff) = tr.get("effective") {
                let collapsed_9 = app.settings.collapsed_sections.iter().any(|s| s == "Effective settings");
                if section(pal, ui, "Effective settings", collapsed_9, |ui| {
                    let ei = eff.as_object().cloned().unwrap_or_default();
                    egui::Grid::new("trust-grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                        for (k, v) in ei.iter() {
                            let txt = match v {
                                Value::String(s) => s.clone(),
                                Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "),
                                other => other.to_string(),
                            };
                            ui.label(RichText::new(k).size(11.5).color(pal.muted));
                            ui.label(RichText::new(if txt.is_empty() { "—".into() } else { txt }).font(FontId::monospace(11.0)).color(pal.text_2));
                            ui.end_row();
                        }
                    });
                }) {
                    app.toggle_section("Effective settings");
                };
            }
        }
    }
}

pub(crate) fn about(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let collapsed_10 = app.settings.collapsed_sections.iter().any(|s| s == "Host");
    if section(pal, ui, "Host", collapsed_10, |ui| {
        ui.label(
            RichText::new(format!("Tessera {} · native Rust UI (egui) · {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH))
                .size(12.0)
                .color(pal.text),
        );
        let bin = tessera_host::sidecar::resolve_tessera_bin();
        match &bin {
            Ok(p) => ui.label(RichText::new(format!("sidecar: {}", p.display())).font(FontId::monospace(11.0)).color(pal.text_2)),
            Err(e) => ui.label(RichText::new(format!("sidecar: {e}")).size(11.0).color(pal.danger)),
        };
    }) {
        app.toggle_section("Host");
    };
    let collapsed_11 = app.settings.collapsed_sections.iter().any(|s| s == "Session");
    if section(pal, ui, "Session", collapsed_11, |ui| {
        let st = &app.state;
        ui.label(RichText::new(format!("{}: {:?}", t("Connection"), st.connection)).size(12.0).color(pal.text));
        if let Some(sid) = &st.session_id {
            ui.label(RichText::new(format!("session: {sid}")).font(FontId::monospace(11.0)).color(pal.text_2));
        }
        if !st.provider_name.is_empty() || !st.model_name.is_empty() {
            ui.label(RichText::new(format!("{} · {}", st.provider_name, st.model_name)).size(12.0).color(pal.text_2));
        }
        if !st.is_busy() && st.connection == crate::state::Connection::Connected {
            if crate::ui::text_button(ui, pal, &t("Stop session"), Btn::Danger, true).clicked() {
                app.stop_session();
                ctx.request_repaint();
            }
        } else if st.is_busy() {
            ui.label(RichText::new(t("Tessera is working")).size(11.5).color(pal.muted));
        } else {
            ui.label(RichText::new(t("No session running.")).size(11.5).color(pal.muted));
        }
    }) {
        app.toggle_section("Session");
    };
    let collapsed_12 = app.settings.collapsed_sections.iter().any(|s| s == "Balance");
    if section(pal, ui, "Balance", collapsed_12, |ui| {
        ui.horizontal(|ui| {
            if crate::ui::text_button(ui, pal, &t("Refresh"), Btn::Ghost, !app.balance_loading).clicked() {
                app.refresh_balance(ctx);
            }
            if app.balance_loading {
                ui.spinner();
            }
        });
        if let Some(b) = &app.balance {
            let supported = b.get("supported").and_then(|v| v.as_bool()).unwrap_or(true);
            if let Some(err) = b.get("error").and_then(|v| v.as_str()) {
                if !err.is_empty() {
                    ui.label(RichText::new(err).size(11.5).color(pal.warning));
                }
            }
            if supported {
                let text = serde_json::to_string(b).unwrap_or_default();
                ui.label(RichText::new(crate::ui::truncate(&text, 220)).font(FontId::monospace(10.5)).color(pal.text_2));
            }
        } else {
            ui.label(RichText::new(t("Balance not loaded yet.")).size(11.5).color(pal.muted));
        }
    }) {
        app.toggle_section("Balance");
    };
}
