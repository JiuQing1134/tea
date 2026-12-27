//! Left side of the window:
//! - the **activity rail** (`draw_rail`): a narrow vertical strip pinned to the far-left edge
//!   right under the brand tile, with the view icons Skills · Plugins · Files · Changes (the
//!   editor "activity bar" form); it stays visible while the sidebar itself is collapsed;
//! - the **sidebar** (`draw`): the active view (its search box + list), the chat history
//!   anchored at the bottom (its "+" button creates a new chat) and a footer with Settings
//!   + the local-connection indicator.

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Layout, Rect, RichText, Sense, Stroke, Ui, UiBuilder};

use crate::app::{LeftView, NativeApp, SessionMenu, SettingsPage};
use crate::icons::{self, Icon};
use crate::i18n::t;
use crate::theme::Palette;
use crate::ui::Btn as BtnStyle;

/// Width of the always-visible activity rail at the far left of the body.
pub const RAIL_W: f32 = 46.0;
/// The rail icons, top to bottom: the extension center (Skills, Plugins) then Files and Changes.
const LEFT_TABS: [LeftView; 4] = [LeftView::Skills, LeftView::Plugins, LeftView::Files, LeftView::Changes];

fn view_icon(view: LeftView) -> Icon {
    match view {
        LeftView::Skills => Icon::Skills,
        LeftView::Plugins => Icon::Plugins,
        LeftView::Files => Icon::Files,
        LeftView::Changes => Icon::Changes,
    }
}

/// Switch the left sidebar to `view`. Loads the data that view needs (skills/plugins
/// catalogs, git changes, file tree).
pub fn select_view(app: &mut NativeApp, view: LeftView, ctx: &egui::Context) {
    app.left_view = view;
    app.sidebar_open = true;
    app.settings_open = false;
    match view {
        LeftView::Skills => {
            if !app.skills.loaded {
                app.load_skills(ctx);
            }
        }
        LeftView::Plugins => {
            if !app.plugins.loaded {
                app.load_plugins(ctx);
            }
        }
        LeftView::Files => {
            if app.tree_children.is_empty() {
                app.refresh_explorer();
            }
        }
        LeftView::Changes => {
            app.changes.pending = true;
            app.changes.last_change = Some(std::time::Instant::now());
        }
    }
    app.save_settings();
}

/// The activity rail: a slim rounded card at the far-left edge (directly under the brand
/// tile) with one icon per left view. The active view gets a filled tile; clicking the
/// active view's icon again collapses the sidebar, clicking any other icon switches to that
/// view and opens the sidebar (editor activity-bar behaviour).
pub fn draw_rail(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let card = rect.shrink2(vec2(4.0, 6.0));
    if card.width() < 20.0 || card.height() < 60.0 {
        return;
    }
    ui.painter().rect_filled(card, CornerRadius::same(crate::ui::R_XL), pal.rail);
    ui.painter().rect_stroke(card, CornerRadius::same(crate::ui::R_XL), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    let item = 34.0_f32;
    let pitch = 40.0_f32;
    let mut top = card.top() + 6.0;
    for view in LEFT_TABS {
        let r = Rect::from_center_size(pos2(card.center().x, top + item / 2.0), vec2(item, item));
        let resp = ui.interact(r, egui::Id::new(("tessera-rail", view.key())), Sense::click());
        let active = app.sidebar_open && app.left_view == view;
        let bg = if active {
            pal.selected
        } else if resp.hovered() {
            pal.surface_3
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_MD), bg);
        }
        let col = if active { pal.primary_ink } else if resp.hovered() { pal.text } else { pal.text_2 };
        icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(21.0, 21.0)), view_icon(view), col);
        let resp = resp.on_hover_text(t(view.label_key()));
        if resp.clicked() {
            if active {
                app.sidebar_open = false;
                app.save_settings();
            } else {
                select_view(app, view, ctx);
            }
        }
        top += pitch;
    }
}

fn refresh_current_view(app: &mut NativeApp, ctx: &egui::Context) {
    match app.left_view {
        LeftView::Skills => app.load_skills(ctx),
        LeftView::Plugins => app.load_plugins(ctx),
        LeftView::Files => app.refresh_explorer(),
        LeftView::Changes => {
            app.changes.pending = true;
            app.changes.last_change = Some(std::time::Instant::now());
        }
    }
}

fn hint_box(pal: &Palette) -> egui::Frame {
    egui::Frame::new().fill(pal.surface_2).stroke(Stroke::new(1.0_f32, pal.border)).corner_radius(CornerRadius::same(crate::ui::R_MD)).inner_margin(egui::Margin::symmetric(10, 6))
}

fn search_input(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str) -> bool {
    let resp = hint_box(pal).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (ir, _) = ui.allocate_exact_size(vec2(14.0, 20.0), Sense::hover());
            icons::draw(ui.painter(), Rect::from_center_size(ir.center(), vec2(13.0, 13.0)), Icon::Search, pal.muted);
            let resp = ui.add(
                egui::TextEdit::singleline(value)
                    .frame(false)
                    .hint_text(RichText::new(hint).color(pal.placeholder).size(12.5))
                    .desired_width(ui.available_width() - 2.0)
                    .font(FontId::proportional(12.5))
                    .text_color(pal.text),
            );
            resp.changed()
        })
        .inner
    });
    resp.inner
}

// ------------------------------------------------------------------ sidebar shell

pub fn draw(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let card = rect.shrink2(vec2(4.0, 6.0));
    ui.painter().rect_filled(card, CornerRadius::same(crate::ui::R_XL), pal.sidebar);
    ui.painter().rect_stroke(card, CornerRadius::same(crate::ui::R_XL), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    let inner = card.shrink2(vec2(8.0, 8.0));
    if inner.width() < 80.0 || inner.height() < 140.0 {
        return;
    }

    // ---- header row: current view title (left) + refresh current view (right) ----
    // The view icons live on the activity rail; the sidebar header simply names the active
    // view (like an editor's sidebar title) and offers its refresh action.
    let header_rect = Rect::from_min_size(inner.min, vec2(inner.width(), 28.0));
    ui.scope_builder(UiBuilder::new().max_rect(header_rect).layout(Layout::left_to_right(egui::Align::Center)), |ui| {
        ui.add_space(4.0);
        ui.label(RichText::new(t(app.left_view.label_key())).size(13.0).color(pal.text).strong());
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            if crate::ui::icon_button(ui, pal, Icon::Refresh, 24.0, false, t("Refresh")).clicked() {
                refresh_current_view(app, ctx);
            }
        });
    });

    // ---- footer (pinned to the bottom): Settings row + local indicator ----
    let footer_h = 28.0_f32;
    let footer_rect = Rect::from_min_max(pos2(inner.left(), inner.bottom() - footer_h), inner.max);

    // ---- content: the active view on top, the chat history anchored at the bottom ----
    let content_rect = Rect::from_min_max(pos2(inner.left(), header_rect.bottom() + 4.0), pos2(inner.right(), footer_rect.top() - 4.0));
    if content_rect.height() >= 60.0 {
        let collapsed = app.settings.sessions_collapsed;
        let bar_h = 30.0_f32;
        let h = content_rect.height();
        let chats_h = if collapsed { bar_h } else { (h * 0.30).clamp(96.0, 170.0).min((h - 100.0).max(bar_h)) };
        let chats_rect = Rect::from_min_max(pos2(content_rect.left(), content_rect.bottom() - chats_h), content_rect.max);
        let tool_rect = Rect::from_min_max(content_rect.min, pos2(content_rect.right(), chats_rect.top() - 1.0));
        ui.scope_builder(UiBuilder::new().max_rect(tool_rect), |ui| {
            let ti = tool_rect.shrink2(vec2(4.0, 2.0));
            ui.scope_builder(UiBuilder::new().max_rect(ti).layout(Layout::top_down(egui::Align::Min)), |ui| {
                ui.set_width(ti.width());
                ui.set_max_height(ti.height());
                let avail = ui.available_height().max(20.0);
                ui.scope(|ui| {
                    crate::ui::solid_scroll_style(ui);
                    egui::ScrollArea::vertical().id_salt(("left-view", app.left_view.key())).max_height(avail).auto_shrink([false, false]).show(ui, |ui| {
                        match app.left_view {
                            LeftView::Skills => draw_skills(app, ui, ctx),
                            LeftView::Plugins => draw_plugins(app, ui, ctx),
                            LeftView::Files => draw_files(app, ui),
                            LeftView::Changes => draw_changes(app, ui, ctx),
                        }
                    });
                });
            });
        });
        ui.painter().rect_filled(
            Rect::from_min_max(pos2(content_rect.left() + 4.0, chats_rect.top() - 1.0), pos2(content_rect.right() - 4.0, chats_rect.top())),
            0.0,
            pal.border,
        );
        ui.scope_builder(UiBuilder::new().max_rect(chats_rect), |ui| {
            draw_sessions(app, ui, chats_rect, ctx);
        });
    }

    // Footer: Settings (left) + connection indicator (right).
    let settings_w = (footer_rect.width() - 72.0).max(56.0);
    let srect = Rect::from_min_size(footer_rect.min, vec2(settings_w, footer_rect.height()));
    let sresp = ui.interact(srect, ui.id().with("side-settings"), Sense::click());
    let s_active = app.settings_open;
    if sresp.hovered() || s_active {
        ui.painter().rect_filled(srect, CornerRadius::same(crate::ui::R_MD), if s_active { pal.selected } else { pal.surface_3 });
    }
    let scol = if s_active { pal.primary_ink } else if sresp.hovered() { pal.text } else { pal.text_2 };
    icons::draw(ui.painter(), Rect::from_center_size(pos2(srect.left() + 16.0, srect.center().y), vec2(16.0, 16.0)), Icon::Settings, scol);
    ui.painter().text(pos2(srect.left() + 34.0, srect.center().y), Align2::LEFT_CENTER, t("Settings"), FontId::proportional(12.5), if s_active { pal.primary_ink } else { pal.text });
    if sresp.on_hover_text(t("Settings & trust")).clicked() {
        if app.settings_open {
            app.settings_open = false;
        } else {
            app.settings_open = true;
            app.settings_page = SettingsPage::Appearance;
            app.refresh_profiles();
            app.refresh_trust();
        }
    }
    // Local connection indicator, right-aligned in the footer.
    let local = t("Local");
    let lgal = ui.painter().layout_no_wrap(local, FontId::proportional(10.0), pal.text_2);
    let lx = (footer_rect.right() - lgal.size().x - 2.0).max(srect.right() + 6.0);
    let ly = footer_rect.center().y - lgal.size().y / 2.0;
    ui.painter().galley(pos2(lx, ly), lgal, pal.text_2);
    let dot = pos2(lx - 9.0, footer_rect.center().y);
    ui.painter().circle_filled(dot, 6.5, crate::ui::alpha(pal.success, 40));
    ui.painter().circle_filled(dot, 3.5, pal.success);
}

// ------------------------------------------------------------------ tool views

fn draw_changes(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    // Scope filter: wraps onto a second line in long translations instead of overflowing
    // the sidebar. Refresh lives in the sidebar header (↻ refreshes the active view).
    ui.horizontal_wrapped(|ui| {
        for (scope, label) in [("working", "Working"), ("staged", "Staged"), ("branch", "Branch")] {
            let active = app.changes.scope == scope;
            if crate::ui::text_button(ui, pal, &t(label), if active { BtnStyle::Soft } else { BtnStyle::Subtle }, true).clicked() && !active {
                app.changes.scope = scope.to_string();
                app.changes.loading = true;
                app.changes.pending = true;
                app.changes.last_change = Some(std::time::Instant::now());
            }
        }
    });
    ui.add_space(4.0);
    if let Some(e) = &app.changes.error {
        ui.label(RichText::new(e).size(11.5).color(pal.danger));
    }
    if app.changes.loading && app.changes.files.is_empty() {
        ui.label(RichText::new(t("Loading")).size(11.5).color(pal.muted));
    }
    if app.changes.files.is_empty() && !app.changes.loading && app.changes.error.is_none() {
        ui.label(RichText::new(t("No changes")).size(11.5).color(pal.muted));
    }
    let files = app.changes.files.clone();
    for f in files {
        let path = f.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let status = f.get("status").and_then(|v| v.as_str()).unwrap_or("modified").to_string();
        let add = f.get("additions").and_then(|v| v.as_u64()).unwrap_or(0);
        let del = f.get("deletions").and_then(|v| v.as_u64()).unwrap_or(0);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(rect, CornerRadius::same(6), pal.surface_2);
        }
        let path_max = (rect.right() - 48.0 - 8.0 - (rect.left() + 4.0)).max(30.0);
        let path_show = crate::ui::truncate_width(ui.painter(), &path, FontId::proportional(11.5), path_max);
        ui.painter().text(pos2(rect.left() + 4.0, rect.center().y), egui::Align2::LEFT_CENTER, path_show, FontId::proportional(11.5), pal.text);
        ui.painter().text(pos2(rect.right() - 48.0, rect.center().y), egui::Align2::RIGHT_CENTER, format!("+{add}"), FontId::monospace(10.0), pal.success);
        ui.painter().text(pos2(rect.right() - 4.0, rect.center().y), egui::Align2::RIGHT_CENTER, format!("-{del}"), FontId::monospace(10.0), pal.danger);
        let _ = status;
        let resp = resp.on_hover_text(path.clone());
        if resp.clicked() {
            app.open_file(&path);
        }
        // Show hunks for the first file that has them (compact: all lines, capped).
        if let Some(hunks) = f.get("hunks").and_then(|v| v.as_array()) {
            for h in hunks {
                if let Some(lines) = h.get("lines").and_then(|v| v.as_array()) {
                    for l in lines.iter().take(200) {
                        let kind = l.get("kind").and_then(|v| v.as_str()).unwrap_or("ctx");
                        let text = l.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        let (fg, bg) = match kind {
                            "add" => (pal.success, crate::ui::alpha(pal.success, 24)),
                            "del" => (pal.danger, crate::ui::alpha(pal.danger, 24)),
                            _ => (pal.text_2, Color32::TRANSPARENT),
                        };
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
                        if bg != Color32::TRANSPARENT {
                            ui.painter().rect_filled(r, 0.0, bg);
                        }
                        let sign = match kind { "add" => "+", "del" => "-", _ => " " };
                        let hunk = format!("{sign}{text}");
                        let hunk_show = crate::ui::truncate_width(ui.painter(), &hunk, FontId::monospace(10.0), (r.width() - 8.0).max(20.0));
                        ui.painter().text(pos2(r.left() + 4.0, r.center().y), egui::Align2::LEFT_CENTER, hunk_show, FontId::monospace(10.0), fg);
                    }
                }
            }
        }
    }
    let _ = ctx;
}

fn draw_files(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    if let Some(e) = &app.tree_error {
        ui.label(RichText::new(e).size(11.5).color(pal.danger));
    }
    if app.state.workspace.is_empty() {
        ui.label(RichText::new(t("Open a workspace folder to browse files.")).size(11.5).color(pal.muted));
        return;
    }
    tree_nodes(app, ui, "", 0);
    if app.tree_children.get("").map(|v| v.is_empty()).unwrap_or(false) {
        ui.label(RichText::new(t("Empty folder (or still loading…)")).size(11.5).color(pal.muted));
    }
}

fn tree_nodes(app: &mut NativeApp, ui: &mut Ui, rel: &str, depth: usize) {
    let pal = app.theme.palette();
    let entries = app.tree_children.get(rel).cloned().unwrap_or_default();
    for e in entries {
        let expanded = e.is_dir && app.tree_expanded.contains(&e.path);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(rect, CornerRadius::same(5), pal.surface_2);
        }
        let x = rect.left() + 4.0 + depth as f32 * 12.0;
        if e.is_dir {
            icons::draw(ui.painter(), Rect::from_center_size(pos2(x + 5.0, rect.center().y), vec2(10.0, 10.0)), if expanded { Icon::ChevronDown } else { Icon::ChevronRight }, pal.muted);
        }
        icons::draw(ui.painter(), Rect::from_center_size(pos2(x + 20.0, rect.center().y), vec2(14.0, 14.0)), if e.is_dir { Icon::Folder } else { Icon::File }, if e.is_dir { pal.primary_ink } else { pal.muted });
        let col = if e.is_dir { pal.text } else { pal.text_2 };
        let name_max = (rect.right() - 4.0 - (x + 31.0)).max(24.0);
        let name_show = crate::ui::truncate_width(ui.painter(), &e.name, FontId::proportional(12.0), name_max);
        ui.painter().text(pos2(x + 31.0, rect.center().y), egui::Align2::LEFT_CENTER, name_show, FontId::proportional(12.0), col);
        let r = resp.on_hover_text(e.path.clone());
        if r.clicked() {
            if e.is_dir {
                app.toggle_dir(&e.path);
            } else {
                app.open_file(&e.path);
            }
        }
        if expanded {
            tree_nodes(app, ui, &e.path, depth + 1);
        }
    }
}

fn draw_skills(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let changed = search_input(ui, pal, &mut app.skills.query, &t("Search skills…"));
    if changed {
        app.search_skills(ctx);
    }
    ui.add_space(4.0);
    if let Some(e) = &app.skills.error {
        ui.label(RichText::new(e).size(11.5).color(pal.danger));
    }
    let results = app.skills.results.clone();
    let results_empty = results.is_empty();
    for r in results {
        let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let desc = r.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let installed = r.get("installed").and_then(|v| v.as_bool()).unwrap_or(false);
        let source = r.get("source").and_then(|v| v.as_str()).unwrap_or("").to_string();
        egui::Frame::new().fill(pal.surface_2).stroke(Stroke::new(1.0_f32, pal.border)).corner_radius(CornerRadius::same(crate::ui::R_MD)).inner_margin(egui::Margin::same(9)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Name + description on top, action buttons in their own wrapping row: long
            // skill names and long translations can never overlap the buttons.
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                let name_show = crate::ui::truncate_width(ui.painter(), &name, FontId::proportional(12.0), ui.available_width());
                ui.add(egui::Label::new(RichText::new(name_show).size(12.0).color(pal.text).strong()).selectable(false)).on_hover_text(&name);
                ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&desc, 110)).size(11.0).color(pal.muted)).wrap());
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if installed {
                        if crate::ui::text_button(ui, pal, &t("Remove"), BtnStyle::DangerGhost, !app.skills.loading).clicked() {
                            app.skill_action(Some(&name), None, None, true, ctx);
                        }
                    } else if crate::ui::text_button(ui, pal, &t("Install"), BtnStyle::Soft, !app.skills.loading).clicked() {
                        app.skill_action(Some(&name), None, None, false, ctx);
                    }
                    if crate::ui::text_button(ui, pal, &t("View"), BtnStyle::Ghost, true).clicked() {
                        app.skills.detail = Some(r.clone());
                    }
                });
            });
            let _ = source;
        });
        ui.add_space(3.0);
    }
    if results_empty && !app.skills.loading && app.skills.error.is_none() {
        ui.label(RichText::new(t("No skills found")).size(11.5).color(pal.muted));
    }
}

fn draw_plugins(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let changed = search_input(ui, pal, &mut app.plugins.query, &t("Search plugins…"));
    if changed {
        app.search_plugins(ctx);
    }
    ui.add_space(4.0);
    if let Some(e) = &app.plugins.error {
        ui.label(RichText::new(e).size(11.5).color(pal.danger));
    }
    let results = app.plugins.results.clone();
    let results_empty = results.is_empty();
    for r in results {
        let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let desc = r.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let installed = r.get("installed").and_then(|v| v.as_bool()).unwrap_or(false);
        let enabled = r.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
        egui::Frame::new().fill(pal.surface_2).stroke(Stroke::new(1.0_f32, pal.border)).corner_radius(CornerRadius::same(crate::ui::R_MD)).inner_margin(egui::Margin::same(9)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Name + description on top, action buttons in their own wrapping row: three
            // buttons (Remove / Disable / View) fit under the text instead of over it.
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                let name_show = crate::ui::truncate_width(ui.painter(), &name, FontId::proportional(12.0), ui.available_width());
                ui.add(egui::Label::new(RichText::new(name_show).size(12.0).color(pal.text).strong()).selectable(false)).on_hover_text(&name);
                ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&desc, 110)).size(11.0).color(pal.muted)).wrap());
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if installed {
                        if crate::ui::text_button(ui, pal, &t("Remove"), BtnStyle::DangerGhost, !app.plugins.loading).clicked() {
                            app.plugin_action("remove", &name, ctx);
                        }
                        let verb = if enabled { "disable" } else { "enable" };
                        if crate::ui::text_button(ui, pal, &t(if enabled { "Disable" } else { "Enable" }), BtnStyle::Ghost, !app.plugins.loading).clicked() {
                            app.plugin_action(verb, &name, ctx);
                        }
                    } else if crate::ui::text_button(ui, pal, &t("Install"), BtnStyle::Soft, !app.plugins.loading).clicked() {
                        app.plugin_action("install", &name, ctx);
                    }
                    if crate::ui::text_button(ui, pal, &t("View"), BtnStyle::Ghost, true).clicked() {
                        app.plugins.detail = Some(r.clone());
                    }
                });
            });
        });
        ui.add_space(3.0);
    }
    if results_empty && !app.plugins.loading && app.plugins.error.is_none() {
        ui.label(RichText::new(t("No plugins found")).size(11.5).color(pal.muted));
    }
}

// ------------------------------------------------------------------ sessions list

fn fmt_time_short(iso: &str) -> String {
    iso.get(11..16).unwrap_or("").to_string()
}

fn draw_sessions(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let inner = rect.shrink2(vec2(4.0, 2.0));
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
        ui.set_width(inner.width());
        ui.set_max_height(inner.height());
        ui.horizontal(|ui| {
            let chev = if app.settings.sessions_collapsed { Icon::ChevronRight } else { Icon::ChevronDown };
            if crate::ui::icon_button(ui, pal, chev, 20.0, false, t("Collapse or expand sessions")).clicked() {
                app.settings.sessions_collapsed = !app.settings.sessions_collapsed;
                app.save_settings();
            }
            let title = if app.sessions.is_empty() { t("Chats") } else { format!("{} · {}", t("Chats"), app.sessions.len()) };
            ui.label(RichText::new(title).size(12.0).color(pal.text_2).strong());
            // "+" right next to the chat history creates a new chat; refresh reloads the list.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::ui::icon_button(ui, pal, Icon::Refresh, 22.0, false, t("Refresh sessions")).clicked() {
                    app.refresh_sessions(ctx);
                }
                if crate::ui::icon_button(ui, pal, Icon::Plus, 22.0, false, t("New chat")).clicked() {
                    app.new_chat();
                }
            });
        });
        ui.add_space(2.0);
        if app.settings.sessions_collapsed {
            return;
        }
        if let Some(e) = &app.sessions_error {
            ui.label(RichText::new(e).size(11.5).color(pal.danger));
        }
        let h = ui.available_height().max(30.0);
        let mut resume: Option<String> = None;
        let mut menu: Option<SessionMenu> = None;
        egui::ScrollArea::vertical().id_salt("sessions-list").max_height(h).auto_shrink([false, false]).show(ui, |ui| {
            if app.sessions.is_empty() && app.sessions_error.is_none() {
                ui.label(RichText::new(t("No sessions yet in this workspace. Send a message or start a session to create one.")).size(11.5).color(pal.muted));
            }
            for s in app.sessions.clone() {
                let id = s.get("session").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if id.is_empty() {
                    continue;
                }
                let outcome = s.get("last_outcome").and_then(|v| v.as_str()).unwrap_or("-").to_string();
                let ok = outcome == "finished";
                let active = app.state.session_id.as_deref() == Some(id.as_str()) && app.state.connection == crate::state::Connection::Connected;
                let prompt = s.get("first_prompt").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let time = fmt_time_short(s.get("created_at").and_then(|v| v.as_str()).unwrap_or(""));
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
                if resp.hovered() || active {
                    ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), if active { pal.selected } else { pal.surface_2 });
                }
                let dot_col = if active { pal.primary } else if ok { pal.success } else { pal.muted };
                ui.painter().circle_filled(pos2(rect.left() + 8.0, rect.center().y), 3.0, dot_col);
                let title = if prompt.is_empty() { t("(no prompt recorded)") } else { prompt.clone() };
                let last_seq = s.get("last_seq").and_then(|v| v.as_u64()).unwrap_or(1);
                // Reserve the right edge for the "..." actions button; the timestamp sits
                // just to its left and the title is truncated to the pixels that remain
                // (so long CJK titles never run under the time / button).
                let more_rect = Rect::from_min_size(pos2(rect.right() - 26.0, rect.center().y - 10.0), vec2(20.0, 20.0));
                ui.painter().text(pos2(more_rect.left() - 4.0, rect.center().y), egui::Align2::RIGHT_CENTER, time.clone(), FontId::proportional(10.0), pal.muted);
                let time_w = ui.painter().layout_no_wrap(time, FontId::proportional(10.0), pal.muted).size().x;
                let title_max = (more_rect.left() - 4.0 - time_w - 6.0 - (rect.left() + 18.0)).max(16.0);
                let shown = crate::ui::truncate_width(ui.painter(), &title, FontId::proportional(12.0), title_max);
                ui.painter().text(pos2(rect.left() + 18.0, rect.center().y), egui::Align2::LEFT_CENTER, shown, FontId::proportional(12.0), if active { pal.text } else { pal.text_2 });
                let more = ui.interact(more_rect, ui.id().with(("sess-more", id.as_str())), Sense::click());
                crate::ui::paint_icon_button(ui, pal, more_rect, &more, Icon::More, false);
                let more = more.on_hover_text(t("Session actions"));
                let resp = resp.on_hover_text(format!("{title}\n{}", id));
                if more.clicked() {
                    menu = Some(SessionMenu { id: id.clone(), last_seq, x: more_rect.left(), y: rect.bottom() });
                } else if resp.clicked() {
                    resume = Some(id.clone());
                } else if resp.secondary_clicked() {
                    if let Some(p) = resp.interact_pointer_pos() {
                        menu = Some(SessionMenu { id: id.clone(), last_seq, x: p.x, y: p.y });
                    }
                }
            }
        });
        if let Some(id) = resume {
            app.start_session(Some(id), ctx);
        }
        if let Some(m) = menu {
            app.session_menu = Some(m);
        }
    });
}
