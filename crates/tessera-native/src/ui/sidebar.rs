//! Goose-style single-column left sidebar: a collapse button, a labelled
//! navigation list (New chat, Search, Changes, Files, Debug, Skills, Prompts,
//! Plugins), the active tool view / Chats session list, and a footer with
//! Settings + the local-connection indicator.

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, Ui, UiBuilder};

use crate::app::{NativeApp, PromptDraft, SessionMenu, SettingsPage, SidePanel};
use crate::icons::{self, Icon};
use crate::i18n::t;
use crate::theme::Palette;
use crate::ui::Btn as BtnStyle;

/// Feature entries of the sidebar navigation (New chat is rendered separately).
const NAV_ITEMS: [(SidePanel, Icon, &str, &str); 7] = [
    (SidePanel::Search, Icon::Search, "Search", "Search (Ctrl+Shift+F) · Quick Open (Ctrl+P)"),
    (SidePanel::Changes, Icon::Changes, "Changes", "Changes · diff review & notes"),
    (SidePanel::Files, Icon::Files, "Files", "Files / Explorer"),
    (SidePanel::Debug, Icon::Debug, "Debug", "Debug · DAP session, breakpoints, call stack & variables"),
    (SidePanel::Skills, Icon::Cap, "Skills", "Skills · reusable instructions & prompts"),
    (SidePanel::Prompts, Icon::Prompts, "Prompts", "Prompts · saved prompt templates"),
    (SidePanel::Plugins, Icon::Plugins, "Plugins", "Plugins"),
];

/// Open a sidebar view (from the nav list or the View menu). Always keeps the
/// sidebar open (unlike the old activity-rail toggle).
pub fn open_panel(app: &mut NativeApp, panel: SidePanel, ctx: &egui::Context) {
    app.panel = panel;
    app.sidebar_open = true;
    app.settings_open = false;
    match panel {
        SidePanel::Search => {
            app.search.pending = true;
            app.search.last_change = Some(std::time::Instant::now());
        }
        SidePanel::Changes => {
            app.changes.pending = true;
            app.changes.last_change = Some(std::time::Instant::now());
        }
        SidePanel::Skills => {
            if !app.skills.loaded {
                app.load_skills(ctx);
            }
        }
        SidePanel::Plugins => {
            if !app.plugins.loaded {
                app.load_plugins(ctx);
            }
        }
        _ => {}
    }
    app.save_settings();
}

/// One full-width navigation row: icon + label, highlighted when active/hovered.
fn nav_row(ui: &mut Ui, pal: &Palette, icon: Icon, label: &str, active: bool, primary: bool, tooltip: &str) -> bool {
    let w = ui.available_width();
    let h = if primary { 34.0 } else { 30.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let bg = if resp.hovered() {
        if primary || active { pal.selected } else { pal.surface_3 }
    } else if primary && active {
        pal.primary_soft
    } else if active {
        pal.selected
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_LG), bg);
    }
    let emphasized = active || primary;
    let col = if emphasized { pal.primary_ink } else if resp.hovered() { pal.text } else { pal.text_2 };
    icons::draw(ui.painter(), Rect::from_center_size(pos2(rect.left() + 17.0, rect.center().y), vec2(18.0, 18.0)), icon, col);
    let text_col = if emphasized { pal.primary_ink } else { pal.text };
    ui.painter().text(pos2(rect.left() + 36.0, rect.center().y), Align2::LEFT_CENTER, crate::ui::truncate(label, 24), FontId::proportional(13.5), text_col);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let resp = if tooltip.is_empty() { resp } else { resp.on_hover_text(t(tooltip)) };
    resp.clicked()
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

    // ---- header row: collapse-sidebar button (Goose's top-left control) ----
    let header_rect = Rect::from_min_size(inner.min, vec2(inner.width(), 28.0));
    ui.scope_builder(UiBuilder::new().max_rect(header_rect).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
        if crate::ui::icon_button(ui, pal, Icon::PanelLeft, 24.0, false, t("Collapse sidebar")).clicked() {
            app.sidebar_open = false;
            app.save_settings();
        }
    });

    // ---- navigation list (icon + label rows, Goose style) ----
    let mut y = header_rect.bottom() + 2.0;
    let chats_active = app.panel == SidePanel::Chats && !app.settings_open;
    {
        let r = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 34.0));
        let mut hit = false;
        ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
            hit = nav_row(ui, pal, Icon::ChatNew, &t("New chat"), chats_active, true, "New chat");
        });
        if hit {
            app.new_chat();
            app.panel = SidePanel::Chats;
            app.sidebar_open = true;
            app.settings_open = false;
            app.save_settings();
        }
        y += 34.0 + 4.0;
    }
    for (panel, icon, label, tip) in NAV_ITEMS {
        let r = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 30.0));
        let active = app.panel == panel && !app.settings_open;
        let mut hit = false;
        ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
            hit = nav_row(ui, pal, icon, &t(label), active, false, tip);
        });
        if hit {
            open_panel(app, panel, ctx);
        }
        y += 30.0 + 2.0;
    }

    // ---- footer (pinned to the bottom): Settings row + local indicator ----
    let footer_h = 28.0_f32;
    let footer_rect = Rect::from_min_max(pos2(inner.left(), inner.bottom() - footer_h), inner.max);

    // ---- content: the chats list, or the active tool view above the chats list ----
    let content_rect = Rect::from_min_max(pos2(inner.left(), y + 4.0), pos2(inner.right(), footer_rect.top() - 4.0));
    if content_rect.height() >= 44.0 {
        if app.panel == SidePanel::Chats {
            ui.scope_builder(UiBuilder::new().max_rect(content_rect), |ui| {
                draw_sessions(app, ui, content_rect, ctx, true);
            });
        } else {
            let h = content_rect.height();
            let tool_h = ((h * 0.55).max(120.0)).min((h - 110.0).max(120.0)).min(h - 28.0);
            let tool_rect = Rect::from_min_max(content_rect.min, pos2(content_rect.right(), content_rect.top() + tool_h.max(24.0)));
            let sess_rect = Rect::from_min_max(pos2(content_rect.left(), tool_rect.bottom() + 1.0), content_rect.max);
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(content_rect.left() + 4.0, tool_rect.bottom()), pos2(content_rect.right() - 4.0, tool_rect.bottom() + 1.0)),
                0.0,
                pal.border,
            );
            ui.scope_builder(UiBuilder::new().max_rect(tool_rect), |ui| {
                draw_tool(app, ui, tool_rect, ctx);
            });
            if sess_rect.height() > 24.0 {
                ui.scope_builder(UiBuilder::new().max_rect(sess_rect), |ui| {
                    draw_sessions(app, ui, sess_rect, ctx, false);
                });
            }
        }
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

fn draw_tool(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let inner = rect.shrink2(vec2(4.0, 2.0));
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
        ui.set_width(inner.width());
        ui.set_max_height(inner.height());
        // Header row: view title + close (returns to the Chats view).
        ui.horizontal(|ui| {
            ui.label(RichText::new(t(app.panel.title_key())).size(13.0).color(pal.text).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::ui::icon_button(ui, pal, Icon::Close, 22.0, false, t("Close")).clicked() {
                    open_panel(app, SidePanel::Chats, ctx);
                }
            });
        });
        ui.add_space(2.0);
        let avail_h = ui.available_height().max(40.0);
        egui::ScrollArea::vertical().id_salt(("side-tool", app.panel.title_key())).max_height(avail_h).auto_shrink([false, false]).show(ui, |ui| {
            match app.panel {
                SidePanel::Search => draw_search(app, ui, ctx),
                SidePanel::Changes => draw_changes(app, ui, ctx),
                SidePanel::Files => draw_files(app, ui),
                SidePanel::Debug => crate::ui::debug::draw(app, ui, ctx),
                SidePanel::Skills => draw_skills(app, ui, ctx),
                SidePanel::Plugins => draw_plugins(app, ui, ctx),
                SidePanel::Prompts => draw_prompts(app, ui),
                SidePanel::Chats => {}
            }
        });
    });
}

fn hint_box(pal: &Palette) -> egui::Frame {
    egui::Frame::new().fill(pal.surface_2).stroke(Stroke::new(1.0_f32, pal.border)).corner_radius(CornerRadius::same(crate::ui::R_MD)).inner_margin(egui::Margin::symmetric(10, 6))
}

fn search_input(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str) -> bool {
    let resp = hint_box(pal).show(ui, |ui| {
        ui.add(egui::TextEdit::singleline(value).frame(false).hint_text(RichText::new(hint).color(pal.placeholder)).desired_width(f32::INFINITY).font(FontId::proportional(12.0)).text_color(pal.text))
    });
    resp.inner.changed()
}

fn draw_search(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let tabs = ["Files", "Symbols", "Sessions", "Content"];
    ui.horizontal_wrapped(|ui| {
        for (i, label) in tabs.iter().enumerate() {
            let active = app.search.tab == i;
            let (rect, resp) = ui.allocate_exact_size(vec2(58.0, 24.0), Sense::click());
            let bg = if active { pal.selected } else if resp.hovered() { pal.surface_3 } else { Color32::TRANSPARENT };
            if bg != Color32::TRANSPARENT {
                ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
            }
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, t(label), FontId::proportional(11.5), if active { pal.primary_ink } else { pal.text_2 });
            if resp.clicked() && app.search.tab != i {
                app.search.tab = i;
                app.search.loading = true;
                app.search.pending = true;
                app.search.last_change = Some(std::time::Instant::now());
            }
        }
    });
    ui.add_space(4.0);
    let hint = match app.search.tab {
        0 => t("Search files by name…"),
        1 => t("Search workspace symbols…"),
        2 => t("Search past sessions…"),
        _ => t("Search across workspace text files"),
    };
    let mut changed = if app.search.tab == 3 {
        let c = search_input(ui, pal, &mut app.search.content_query, &hint);
        ui.horizontal(|ui| {
            let a = ui.checkbox(&mut app.search.case_sensitive, RichText::new("Aa").size(11.0).color(pal.text_2)).changed();
            let b = ui.checkbox(&mut app.search.regex, RichText::new(".*").size(11.0).color(pal.text_2)).changed();
            let submit = crate::ui::text_button(ui, pal, &t("Search"), BtnStyle::Soft, true).clicked();
            c || a || b || submit
        });
        c || app.search.case_sensitive || app.search.regex
    } else {
        let c = search_input(ui, pal, &mut app.search.query, &hint);
        if app.search.tab == 2 {
            ui.horizontal(|ui| {
                if crate::ui::text_button(ui, pal, &t("Search"), BtnStyle::Soft, true).clicked() {
                    app.search.pending = true;
                    app.search.last_change = Some(std::time::Instant::now());
                }
            });
        }
        c
    };
    if app.search.tab == 3 {
        changed = true; // content search always re-runs when flags change
    }
    if changed {
        app.search.pending = true;
        app.search.last_change = Some(std::time::Instant::now());
    }
    ui.add_space(4.0);
    if let Some(e) = &app.search.error {
        if !e.is_empty() && (app.search.loading || !app.search.content_results.is_empty() || !app.search.file_results.is_empty() || !app.search.symbol_results.is_empty() || !app.search.session_results.is_empty() || e != "search query must not be empty") {
            if app.search.tab == 3 && e.contains("must not be empty") {
                // ignore empty-query message
            } else {
                ui.label(RichText::new(e).size(11.5).color(pal.danger));
            }
        }
    }
    match app.search.tab {
        0 => {
            let items = app.search.file_results.clone();
            if items.is_empty() && !app.search.loading {
                ui.label(RichText::new(t("No matching files")).size(11.5).color(pal.muted));
            }
            for f in items {
                let path = f.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(6), pal.surface_2);
                }
                icons::draw(ui.painter(), Rect::from_center_size(pos2(rect.left() + 10.0, rect.center().y), vec2(13.0, 13.0)), Icon::File, pal.muted);
                ui.painter().text(pos2(rect.left() + 22.0, rect.center().y), egui::Align2::LEFT_CENTER, crate::ui::truncate(&path, 34), FontId::proportional(11.5), pal.text);
                if resp.on_hover_text(path.clone()).clicked() {
                    app.open_file(&path);
                }
            }
        }
        1 => {
            let items = app.search.symbol_results.clone();
            if items.is_empty() && !app.search.loading {
                ui.label(RichText::new(crate::i18n::tv("Type at least {n} character to search workspace symbols.", &[("n", "2")])).size(11.5).color(pal.muted));
            }
            for s in items {
                let name = s.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let kind = s.get("kind").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let path = s.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let line = s.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                let col = s.get("col").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(6), pal.surface_2);
                }
                let kchip = Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(26.0, 16.0));
                ui.painter().rect_filled(kchip, CornerRadius::same(4), pal.primary_soft);
                ui.painter().text(kchip.center(), egui::Align2::CENTER_CENTER, kind.chars().take(3).collect::<String>(), FontId::proportional(9.0), pal.primary_ink);
                ui.painter().text(pos2(rect.left() + 34.0, rect.center().y), egui::Align2::LEFT_CENTER, crate::ui::truncate(&name, 18), FontId::proportional(11.5), pal.text);
                ui.painter().text(pos2(rect.right() - 4.0, rect.center().y), egui::Align2::RIGHT_CENTER, truncate_right(&format!("{path}:{line}"), 22), FontId::proportional(10.0), pal.muted);
                if resp.on_hover_text(format!("{path}:{line}:{col}")).clicked() {
                    app.open_file_at(&path, line, col);
                }
            }
        }
        2 => {
            let items = app.search.session_results.clone();
            if items.is_empty() && !app.search.loading {
                ui.label(RichText::new(t("Search past sessions…")).size(11.5).color(pal.muted));
            }
            for h in items {
                let sid = h.get("session_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let snippet = h.get("snippet").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let kind = h.get("kind").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let resp = ui.add(egui::Button::new(RichText::new(format!("{} · {}", crate::ui::short_id(&sid, 8), crate::ui::truncate(&snippet, 48))).size(11.5).color(pal.text)).fill(Color32::TRANSPARENT).stroke(Stroke::NONE).corner_radius(CornerRadius::same(6)).min_size(vec2(ui.available_width(), 24.0)));
                if resp.on_hover_text(format!("{kind} · {sid}")).clicked() {
                    app.start_session(Some(sid), ctx);
                }
            }
        }
        _ => {
            let items = app.search.content_results.clone();
            if items.is_empty() && !app.search.loading {
                ui.label(RichText::new(t("No matches")).size(11.5).color(pal.muted));
            }
            if app.search.content_truncated {
                ui.label(RichText::new(format!("… {} · {}", t("truncated"), app.search.content_files_scanned)).size(10.5).color(pal.muted));
            }
            for m in items {
                let path = m.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let line = m.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                let col = m.get("col").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                let preview = m.get("preview").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(6), pal.surface_2);
                }
                ui.painter().text(pos2(rect.left() + 4.0, rect.top() + 10.0), egui::Align2::LEFT_CENTER, crate::ui::truncate(&format!("{path}:{line}:{col}"), 38), FontId::proportional(11.0), pal.primary_ink);
                ui.painter().text(pos2(rect.left() + 4.0, rect.top() + 25.0), egui::Align2::LEFT_CENTER, crate::ui::truncate(&preview, 46), FontId::monospace(10.5), pal.text_2);
                if resp.on_hover_text(preview).clicked() {
                    app.open_file_at(&path, line, col);
                }
            }
        }
    }
}

fn truncate_right(s: &str, max_chars: usize) -> String {
    let n = s.chars().count();
    if n <= max_chars {
        s.to_string()
    } else {
        let skip = n - max_chars + 1;
        format!("…{}", s.chars().skip(skip).collect::<String>())
    }
}

fn draw_changes(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.horizontal(|ui| {
        for (scope, label) in [("working", "Working"), ("staged", "Staged"), ("branch", "Branch")] {
            let active = app.changes.scope == scope;
            if crate::ui::text_button(ui, pal, &t(label), if active { BtnStyle::Soft } else { BtnStyle::Subtle }, true).clicked() && !active {
                app.changes.scope = scope.to_string();
                app.changes.loading = true;
                app.changes.pending = true;
                app.changes.last_change = Some(std::time::Instant::now());
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if crate::ui::icon_button(ui, pal, Icon::Refresh, 22.0, false, t("Refresh")).clicked() {
                app.changes.loading = true;
                app.changes.pending = true;
                app.changes.last_change = Some(std::time::Instant::now());
            }
        });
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
        ui.painter().text(pos2(rect.left() + 4.0, rect.center().y), egui::Align2::LEFT_CENTER, crate::ui::truncate(&path, 26), FontId::proportional(11.5), pal.text);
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
                        ui.painter().text(pos2(r.left() + 4.0, r.center().y), egui::Align2::LEFT_CENTER, format!("{sign}{}", crate::ui::truncate(text, 56)), FontId::monospace(10.0), fg);
                    }
                }
            }
        }
    }
    let _ = ctx;
}

fn draw_files(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    ui.horizontal(|ui| {
        ui.label(RichText::new(t("Files")).size(12.0).color(pal.text_2).strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if crate::ui::icon_button(ui, pal, Icon::Refresh, 22.0, false, t("Refresh files")).clicked() {
                app.refresh_explorer();
            }
        });
    });
    if app.state.workspace.is_empty() {
        ui.label(RichText::new(t("Open a workspace folder to browse files.")).size(11.5).color(pal.muted));
        return;
    }
    if let Some(e) = &app.tree_error {
        ui.label(RichText::new(e).size(11.5).color(pal.danger));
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
        ui.painter().text(pos2(x + 31.0, rect.center().y), egui::Align2::LEFT_CENTER, crate::ui::truncate(&e.name, 26), FontId::proportional(12.0), col);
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
            ui.horizontal(|ui| {
                ui.label(RichText::new(&name).size(12.0).color(pal.text).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
            ui.label(RichText::new(crate::ui::truncate(&desc, 110)).size(11.0).color(pal.muted));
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
            ui.horizontal(|ui| {
                ui.label(RichText::new(&name).size(12.0).color(pal.text).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
            ui.label(RichText::new(crate::ui::truncate(&desc, 110)).size(11.0).color(pal.muted));
        });
        ui.add_space(3.0);
    }
    if results_empty && !app.plugins.loading && app.plugins.error.is_none() {
        ui.label(RichText::new(t("No plugins found")).size(11.5).color(pal.muted));
    }
}

fn draw_prompts(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    ui.horizontal(|ui| {
        if crate::ui::text_button(ui, pal, &format!("+ {}", t("New prompt")), BtnStyle::Soft, true).clicked() {
            app.prompt_draft = Some(PromptDraft { index: None, title: String::new(), text: String::new() });
        }
    });
    ui.add_space(4.0);
    if app.settings.prompts.is_empty() {
        ui.label(RichText::new(t("No prompts yet. Save reusable prompts and click one to insert it into the composer.")).size(11.5).color(pal.muted));
    }
    let mut use_idx: Option<usize> = None;
    let mut edit_idx: Option<usize> = None;
    let mut del_idx: Option<usize> = None;
    for (i, p) in app.settings.prompts.iter().enumerate() {
        egui::Frame::new().fill(pal.surface_2).stroke(Stroke::new(1.0_f32, pal.border)).corner_radius(CornerRadius::same(crate::ui::R_MD)).inner_margin(egui::Margin::same(9)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(if p.title.is_empty() { t("(untitled)") } else { p.title.clone() }).size(12.0).color(pal.text).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if crate::ui::icon_button(ui, pal, Icon::Trash, 22.0, false, t("Delete")).clicked() {
                        del_idx = Some(i);
                    }
                    if crate::ui::icon_button(ui, pal, Icon::Edit, 22.0, false, t("Edit prompt")).clicked() {
                        edit_idx = Some(i);
                    }
                });
            });
            ui.label(RichText::new(crate::ui::truncate(&p.text, 100)).size(11.0).color(pal.muted));
            if crate::ui::text_button(ui, pal, &t("Use prompt"), BtnStyle::Ghost, true).clicked() {
                use_idx = Some(i);
            }
        });
        ui.add_space(3.0);
    }
    if let Some(i) = use_idx {
        if let Some(p) = app.settings.prompts.get(i).cloned() {
            app.composer_mode = crate::app::ComposerMode::Chat;
            app.composer_text = p.text;
            app.composer_focus = true;
        }
    }
    if let Some(i) = edit_idx {
        if let Some(p) = app.settings.prompts.get(i).cloned() {
            app.prompt_draft = Some(PromptDraft { index: Some(i), title: p.title, text: p.text });
        }
    }
    if let Some(i) = del_idx {
        app.settings.prompts.remove(i);
        let _ = app.settings.save(&app.cfg_dir);
    }
}

// ------------------------------------------------------------------ sessions list

fn fmt_time_short(iso: &str) -> String {
    iso.get(11..16).unwrap_or("").to_string()
}

fn draw_sessions(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context, chats_only: bool) {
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
            let title = t("Chats");
            ui.label(RichText::new(title).size(11.0).color(pal.muted).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::ui::icon_button(ui, pal, Icon::Refresh, 22.0, false, t("Refresh sessions")).clicked() {
                    app.refresh_sessions(ctx);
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
        egui::ScrollArea::vertical().id_salt(("sessions-list", chats_only)).max_height(h).auto_shrink([false, false]).show(ui, |ui| {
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
                ui.painter().text(pos2(rect.left() + 18.0, rect.center().y), egui::Align2::LEFT_CENTER, crate::ui::truncate(&title, 24), FontId::proportional(12.0), if active { pal.text } else { pal.text_2 });
                let last_seq = s.get("last_seq").and_then(|v| v.as_u64()).unwrap_or(1);
                // Reserve the right edge for the "..." actions button; the
                // timestamp sits just to its left.
                let more_rect = Rect::from_min_size(pos2(rect.right() - 26.0, rect.center().y - 10.0), vec2(20.0, 20.0));
                ui.painter().text(pos2(more_rect.left() - 4.0, rect.center().y), egui::Align2::RIGHT_CENTER, time, FontId::proportional(10.0), pal.muted);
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
