//! Left side of the window:
//! - the **activity rail** (`draw_rail`): a narrow vertical strip pinned to the far-left edge
//!   right under the brand wordmark, with the view icons Skills · Plugins · Files · Source
//!   Control · Items · Memory (the editor "activity bar" form) and the settings gear pinned
//!   to its bottom; it stays visible while the sidebar itself is collapsed;
//! - the **sidebar** (`draw`): the active view (its search box + list) on top and the chat
//!   history anchored at the bottom (its "+" button creates a new chat).

use eframe::egui::{self, pos2, vec2, Align, Color32, CornerRadius, CursorIcon, FontId, Layout, Margin, Rect, RichText, Sense, Stroke, Ui, UiBuilder};
use serde_json::Value;

use crate::app::{ItemDraft, LeftView, NativeApp, SessionMenu, SettingsPage};
use crate::i18n::t;
use crate::icons::{self, Icon};
use crate::theme::Palette;
use crate::ui::{deepen, hand_cursor, row_fill, Btn as BtnStyle};

/// Width of the always-visible activity rail at the far left of the body.
pub const RAIL_W: f32 = 46.0;
/// The rail icons, top to bottom: Skills · Plugins · Files · Source Control · Items · Memory.
const LEFT_TABS: [LeftView; 6] = [LeftView::Skills, LeftView::Plugins, LeftView::Files, LeftView::SourceControl, LeftView::Items, LeftView::Memory];

fn view_icon(view: LeftView) -> Icon {
    match view {
        LeftView::Skills => Icon::Skills,
        LeftView::Plugins => Icon::Plugins,
        LeftView::Files => Icon::Files,
        LeftView::SourceControl => Icon::GitBranch,
        LeftView::Items => Icon::Items,
        LeftView::Memory => Icon::Memory,
    }
}

/// Switch the left sidebar to `view`. Loads the data that view needs (skills/plugins
/// catalogs, git changes, file tree, Items & Tasks, agent memory).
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
        LeftView::SourceControl => {
            app.changes.pending = true;
            app.changes.last_change = Some(std::time::Instant::now());
        }
        LeftView::Items => {
            app.refresh_orch();
        }
        LeftView::Memory => {
            app.load_memory();
        }
    }
    app.save_settings();
}

/// The activity rail: a full-height strip flush with the far-left edge (directly under the
/// brand tile) with one icon per left view, separated from the sidebar by a 1 px hairline
/// divider like VS Code's activity bar. The active view gets a filled tile; clicking the
/// active view's icon again collapses the sidebar, clicking any other icon switches to that
/// view and opens the sidebar (editor activity-bar behaviour).
pub fn draw_rail(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    // Full-bleed strip (no floating-card inset) so the rail meets the title bar, the window
    // edge and the sidebar seam directly.
    let card = rect;
    if card.width() < 20.0 || card.height() < 60.0 {
        return;
    }
    ui.painter().rect_filled(card, 0.0, pal.rail);
    ui.painter().rect_filled(Rect::from_min_max(pos2(card.right() - 1.0, card.top()), card.max), 0.0, pal.border);
    let item = 34.0_f32;
    let pitch = 40.0_f32;
    // 12 px inset at the top (was card inset 6 + inner 6) keeps the icon stack at the same
    // height while the rail background itself reaches the title bar.
    let mut top = card.top() + 12.0;
    for view in LEFT_TABS {
        let r = Rect::from_center_size(pos2(card.center().x, top + item / 2.0), vec2(item, item));
        let resp = ui.interact(r, egui::Id::new(("tea-rail", view.key())), Sense::click());
        crate::ui::accessible_button(&resp, t(view.label_key()));
        let active = app.sidebar_open && app.left_view == view;
        let pressed = resp.is_pointer_button_down_on();
        // The rail's own tone is deepened on hover and again while pressed (a fixed
        // `surface_3` is nearly invisible on the green/cream rails); the active view keeps
        // the palette's selected tint.
        let bg = if pressed {
            deepen(pal.rail, pal, 0.26)
        } else if resp.hovered() {
            deepen(pal.rail, pal, 0.14)
        } else if active {
            pal.selected
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_MD), bg);
        }
        let col = if active || pressed {
            pal.primary_ink
        } else if resp.hovered() {
            pal.text
        } else {
            pal.text_2
        };
        icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(21.0, 21.0)), view_icon(view), col);
        hand_cursor(ui, &resp);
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
    // Settings gear pinned to the bottom of the rail (moved here from the sidebar footer
    // in round 31): opens / closes the settings sheet; highlighted while settings is open.
    // 12 px bottom inset matches the top inset and keeps the gear centre where it was.
    let gear_c = pos2(card.center().x, card.bottom() - 12.0 - item / 2.0);
    if gear_c.y - item / 2.0 > top + 4.0 {
        let r = Rect::from_center_size(gear_c, vec2(item, item));
        let resp = ui.interact(r, egui::Id::new(("tea-rail", "settings")), Sense::click());
        crate::ui::accessible_button(&resp, t("Settings"));
        let active = app.settings_open;
        let pressed = resp.is_pointer_button_down_on();
        let bg = if pressed {
            deepen(pal.rail, pal, 0.26)
        } else if resp.hovered() {
            deepen(pal.rail, pal, 0.14)
        } else if active {
            pal.selected
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_MD), bg);
        }
        let col = if active || pressed {
            pal.primary_ink
        } else if resp.hovered() {
            pal.text
        } else {
            pal.text_2
        };
        icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(21.0, 21.0)), Icon::Settings, col);
        hand_cursor(ui, &resp);
        let resp = resp.on_hover_text(t("Settings"));
        if resp.clicked() {
            if app.settings_open && app.settings_front_on_press {
                // The sheet was in front before this click (the press itself raised the main
                // window): toggle it closed.
                app.settings_open = false;
            } else {
                // Closed, or open but covered by the main window / another dialog: open it
                // and bring it back to the front.
                if !app.settings_open {
                    app.settings_page = SettingsPage::Appearance;
                }
                app.settings_open = true;
                app.refresh_profiles();
                app.refresh_trust();
                crate::ui::overlays::raise_window(ctx, "settings");
            }
        }
    }
}

fn refresh_current_view(app: &mut NativeApp, ctx: &egui::Context) {
    match app.left_view {
        LeftView::Skills => app.load_skills(ctx),
        LeftView::Plugins => app.load_plugins(ctx),
        LeftView::Files => app.refresh_explorer(),
        LeftView::SourceControl => {
            app.changes.pending = true;
            app.changes.last_change = Some(std::time::Instant::now());
        }
        LeftView::Items => app.refresh_orch(),
        LeftView::Memory => app.load_memory(),
    }
}

fn hint_box(pal: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_MD))
        .inner_margin(egui::Margin::symmetric(10, 6))
}

/// Sidebar search box. Returns `(changed, outer_rect)`; the rect is recorded by the
/// Skills/Plugins toolbars so headless tests can verify the box stays pinned.
fn search_input(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str) -> (bool, Rect) {
    let out = hint_box(pal).show(ui, |ui| {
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
    (out.inner, out.response.rect)
}

// ------------------------------------------------------------------ sidebar shell

pub fn draw(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    // VS Code-style pane: full-bleed from the title bar to the window bottom, flush with
    // the activity rail on the left and separated from both the rail and the main column
    // by solid 1 px vertical lines (no floating rounded card, no transparent seam gap).
    let card = rect;
    ui.painter().rect_filled(card, 0.0, pal.sidebar);
    // Right border between the sidebar and the chat/editor column (the rail draws the
    // matching left hairline at its own right edge, so both seams are continuous).
    ui.painter().rect_filled(Rect::from_min_max(pos2(card.right() - 1.0, card.top()), card.max), 0.0, pal.border);
    // 8 px horizontal / 8 px vertical inner padding keeps the header title and lists at
    // the same positions as before (the pane itself now reaches the title bar and bottom).
    let inner = card.shrink2(vec2(8.0, 8.0));
    if inner.width() < 80.0 || inner.height() < 140.0 {
        return;
    }

    // ---- header row: current view title (left) + refresh current view (right) ----
    // The view icons live on the activity rail; the sidebar header simply names the active
    // view (like an editor's sidebar title) and offers its refresh action.
    let header_rect = Rect::from_min_size(inner.min, vec2(inner.width(), 28.0));
    ui.scope_builder(UiBuilder::new().max_rect(header_rect).layout(Layout::left_to_right(egui::Align::Center)), |ui| {
        ui.add_space(2.0);
        ui.label(RichText::new(t(app.left_view.label_key())).size(13.0).color(pal.text).strong());
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            if crate::ui::refresh_icon_button(ui, pal, 24.0, t("Refresh"), "sidebar-header").clicked() {
                refresh_current_view(app, ctx);
            }
        });
    });

    // ---- content: the active view on top, the chat history anchored at the bottom ----
    // (The old footer — Settings row + local indicator — was removed in round 31: settings
    // now lives on the activity rail's bottom gear and the local indicator is gone.)
    let content_rect = Rect::from_min_max(pos2(inner.left(), header_rect.bottom() + 2.0), inner.max);
    if content_rect.height() >= 60.0 {
        let collapsed = app.settings.sessions_collapsed;
        let bar_h = 30.0_f32;
        let h = content_rect.height();
        let max_chats = (h - 100.0).max(bar_h);
        let default_chats = (h * 0.30).clamp(96.0, 170.0).min(max_chats);
        let chats_resize_id = egui::Id::new("tea-resize-chats");
        let mut chats_h = if collapsed { bar_h } else { app.settings.sessions_h.unwrap_or(default_chats).clamp(60.0_f32.min(max_chats), max_chats) };
        // Track the pointer 1:1 before laying out, so the seam and both panes follow the
        // cursor in the same frame (no one-frame drag_delta lag).
        if !collapsed {
            if let Some(p) = crate::ui::dragging_pointer(ctx, chats_resize_id) {
                chats_h = (content_rect.bottom() - p.y).clamp(60.0_f32.min(max_chats), max_chats);
                app.settings.sessions_h = Some(chats_h);
            }
        }
        let chats_rect = Rect::from_min_max(pos2(content_rect.left(), content_rect.bottom() - chats_h), content_rect.max);
        let tool_rect = Rect::from_min_max(content_rect.min, pos2(content_rect.right(), chats_rect.top() - 1.0));
        ui.scope_builder(UiBuilder::new().max_rect(tool_rect), |ui| {
            let ti = tool_rect.shrink2(vec2(2.0, 2.0));
            ui.scope_builder(UiBuilder::new().max_rect(ti).layout(Layout::top_down(egui::Align::Min)), |ui| {
                ui.set_width(ti.width());
                ui.set_max_height(ti.height());
                let avail = ui.available_height().max(20.0);
                ui.scope(|ui| {
                    crate::ui::solid_scroll_style(ui);
                    // Skills / Plugins pin their toolbar (search box) at the top of the tool
                    // pane and scroll only the result cards beneath it.
                    match app.left_view {
                        LeftView::Skills => draw_skills(app, ui, ctx),
                        LeftView::Plugins => draw_plugins(app, ui, ctx),
                        view => {
                            egui::ScrollArea::vertical().id_salt(("left-view", view.key())).max_height(avail).auto_shrink([false, false]).show(ui, |ui| {
                                match view {
                                    LeftView::Files => draw_files(app, ui),
                                    LeftView::SourceControl => draw_changes(app, ui, ctx),
                                    LeftView::Items => draw_items(app, ui, ctx),
                                    LeftView::Memory => draw_memory(app, ui, ctx),
                                    LeftView::Skills | LeftView::Plugins => {}
                                }
                            });
                        }
                    }
                });
            });
        });
        ui.scope_builder(UiBuilder::new().max_rect(chats_rect), |ui| {
            draw_sessions(app, ui, chats_rect, ctx);
        });
        // Drag the seam above the chat-history list to resize it (double-click resets to
        // the default 30% height). Registered after the content so it wins hit-testing.
        let seam_y = chats_rect.top();
        if !collapsed {
            let handle = Rect::from_min_max(pos2(content_rect.left(), seam_y - 4.0), pos2(content_rect.right(), seam_y + 4.0));
            let resp = ui.interact(handle, chats_resize_id, Sense::click_and_drag());
            let hot = resp.hovered() || resp.dragged() || resp.is_pointer_button_down_on();
            if hot {
                ctx.set_cursor_icon(CursorIcon::ResizeVertical);
            }
            // Thin horizontal analog of the sidebar's vertical sash: 1 px seam + three small
            // horizontal grip dots; hover/press/drag turns it into a slim primary bar with
            // punched-out dots.
            if hot {
                ui.painter().rect_filled(
                    Rect::from_min_max(pos2(content_rect.left() + 2.0, seam_y - 0.75), pos2(content_rect.right() - 2.0, seam_y + 0.75)),
                    0.0,
                    pal.primary,
                );
                for k in -1..=1 {
                    ui.painter().circle_filled(pos2(content_rect.center().x + k as f32 * 4.0, seam_y), 1.15, pal.surface);
                }
            } else {
                ui.painter().rect_filled(
                    Rect::from_min_max(pos2(content_rect.left() + 2.0, seam_y - 1.0), pos2(content_rect.right() - 2.0, seam_y)),
                    0.0,
                    pal.border,
                );
                for k in -1..=1 {
                    ui.painter().circle_filled(pos2(content_rect.center().x + k as f32 * 4.0, seam_y - 0.5), 1.0, pal.muted);
                }
            }
            if resp.double_clicked() {
                app.settings.sessions_h = None;
                app.save_settings();
            }
            if resp.drag_stopped() {
                app.save_settings();
            }
        } else {
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(content_rect.left() + 2.0, seam_y - 1.0), pos2(content_rect.right() - 2.0, seam_y)),
                0.0,
                pal.border,
            );
        }
    }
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
        let fill = row_fill(pal, &resp, false);
        if fill != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
        }
        hand_cursor(ui, &resp);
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
                        let sign = match kind {
                            "add" => "+",
                            "del" => "-",
                            _ => " ",
                        };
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
        let fill = row_fill(pal, &resp, false);
        if fill != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
        }
        hand_cursor(ui, &resp);
        let x = rect.left() + 4.0 + depth as f32 * 12.0;
        if e.is_dir {
            icons::draw(
                ui.painter(),
                Rect::from_center_size(pos2(x + 5.0, rect.center().y), vec2(10.0, 10.0)),
                if expanded { Icon::ChevronDown } else { Icon::ChevronRight },
                pal.muted,
            );
        }
        icons::draw(
            ui.painter(),
            Rect::from_center_size(pos2(x + 20.0, rect.center().y), vec2(14.0, 14.0)),
            if e.is_dir { Icon::Folder } else { Icon::File },
            if e.is_dir {
                pal.primary_ink
            } else if resp.hovered() || resp.is_pointer_button_down_on() {
                pal.text_2
            } else {
                pal.muted
            },
        );
        let col = if e.is_dir || resp.hovered() || resp.is_pointer_button_down_on() { pal.text } else { pal.text_2 };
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

/// Skills toolbar: the search box (the Repositories entry lives in Settings → Skills).
/// Drawn every frame outside the list's scroll area so it stays pinned at the top of the
/// panel.
fn skills_toolbar(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let (changed, rect) = search_input(ui, pal, &mut app.skills.query, &t("Search skills…"));
    app.skills_search_rect = Some(rect);
    if changed {
        app.search_skills(ctx);
    }
    ui.add_space(4.0);
}

/// Skills results body: error line, result cards and the empty-state label.
fn skills_results(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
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
        let managed = r.get("managed").and_then(|v| v.as_bool()).unwrap_or(true);
        let ecosystem = r.get("ecosystem").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let origin = r.get("origin").and_then(|v| v.as_str()).unwrap_or("").to_string();
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_MD))
            .inner_margin(egui::Margin::same(9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Name + description on top, action buttons in their own wrapping row: long
                // skill names and long translations can never overlap the buttons.
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    let name_show = crate::ui::truncate_width(ui.painter(), &name, FontId::proportional(12.0), ui.available_width());
                    ui.add(egui::Label::new(RichText::new(name_show).size(12.0).color(pal.text).strong()).selectable(false)).on_hover_text(&name);
                    if source == "external" || source == "repo" {
                        let label = crate::ui::sources::eco_label(&ecosystem).unwrap_or(if source == "repo" { "Repository" } else { "External" });
                        crate::ui::pill(ui, pal, label, pal.violet, pal.violet_soft, crate::ui::alpha(pal.violet, 70)).on_hover_text(origin.clone());
                        ui.add_space(2.0);
                    }
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&desc, 110)).size(11.0).color(pal.muted)).wrap());
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if installed && managed {
                            if crate::ui::text_button(ui, pal, &t("Remove"), BtnStyle::DangerGhost, !app.skills.loading).clicked() {
                                app.skill_action(Some(&name), None, None, true, ctx);
                            }
                        } else if !installed && crate::ui::text_button(ui, pal, &t("Install"), BtnStyle::Soft, !app.skills.loading).clicked() {
                            app.skill_action(Some(&name), None, None, false, ctx);
                        }
                        if crate::ui::text_button(ui, pal, &t("View"), BtnStyle::Ghost, true).clicked() {
                            app.skills.detail = Some(r.clone());
                            crate::ui::overlays::raise_window(ctx, "catalog-detail");
                        }
                    });
                });
            });
        ui.add_space(3.0);
    }
    if results_empty && !app.skills.loading && app.skills.error.is_none() {
        ui.label(RichText::new(t("No skills found")).size(11.5).color(pal.muted));
    }
}

/// Skills view with a pinned toolbar: the search box stays fixed at the top of the sidebar
/// while only the result cards scroll beneath it. Changing the query changes the list's id
/// salt, which resets the scroll position to the top.
pub(crate) fn draw_skills(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    skills_toolbar(app, ui, ctx);
    let query = app.skills.query.clone();
    let list_h = ui.available_height().max(24.0);
    let out = ui
        .scope(|ui| {
            crate::ui::solid_scroll_style(ui);
            egui::ScrollArea::vertical()
                .id_salt(("skills-list", query.as_str()))
                .max_height(list_h)
                .auto_shrink([false, false])
                .show(ui, |ui| skills_results(app, ui, ctx))
        })
        .inner;
    app.skills_list_rect = Some(out.inner_rect);
    app.skills_scroll_offset = out.state.offset.y;
}

/// Skills view rendered inline (toolbar + list, no inner scroll area) for the Settings
/// sheet, whose page body already scrolls.
pub(crate) fn draw_skills_embedded(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    skills_toolbar(app, ui, ctx);
    skills_results(app, ui, ctx);
}

/// Plugins toolbar: the search box (the Repositories entry lives in Settings → Plugins).
/// Drawn every frame outside the list's scroll area so it stays pinned at the top of the
/// panel.
fn plugins_toolbar(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let (changed, rect) = search_input(ui, pal, &mut app.plugins.query, &t("Search plugins…"));
    app.plugins_search_rect = Some(rect);
    if changed {
        app.search_plugins(ctx);
    }
    ui.add_space(4.0);
}

/// Plugins results body: error line, result cards and the empty-state label.
fn plugins_results(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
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
        let ecosystem = r.get("ecosystem").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let origin = r.get("origin").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let source = r.get("source").and_then(|v| v.as_str()).unwrap_or("").to_string();
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_MD))
            .inner_margin(egui::Margin::same(9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Name + description on top, action buttons in their own wrapping row: three
                // buttons (Remove / Disable / View) fit under the text instead of over it.
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    let name_show = crate::ui::truncate_width(ui.painter(), &name, FontId::proportional(12.0), ui.available_width());
                    ui.add(egui::Label::new(RichText::new(name_show).size(12.0).color(pal.text).strong()).selectable(false)).on_hover_text(&name);
                    if !ecosystem.is_empty() && source != "installed" {
                        let label = crate::ui::sources::eco_label(&ecosystem).unwrap_or("External");
                        crate::ui::pill(ui, pal, label, pal.violet, pal.violet_soft, crate::ui::alpha(pal.violet, 70)).on_hover_text(origin.clone());
                        ui.add_space(2.0);
                    }
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&desc, 110)).size(11.0).color(pal.muted)).wrap());
                    if installed && !enabled {
                        ui.add_space(3.0);
                        crate::ui::pill(ui, pal, &t("Installed · disabled"), pal.warning, pal.warning_soft, pal.border)
                            .on_hover_text(t("Review before enabling: disabled plugins cannot run hooks, MCP servers, or tools."));
                    }
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if installed {
                            if crate::ui::text_button(ui, pal, &t("Remove"), BtnStyle::DangerGhost, !app.plugins.loading).clicked() {
                                app.plugin_action("remove", &name, ctx);
                            }
                            let verb = if enabled { "disable" } else { "enable" };
                            if crate::ui::text_button(ui, pal, &t(if enabled { "Disable" } else { "Enable" }), BtnStyle::Ghost, !app.plugins.loading).clicked()
                            {
                                app.plugin_action(verb, &name, ctx);
                            }
                        } else if crate::ui::text_button(ui, pal, &t("Install"), BtnStyle::Soft, !app.plugins.loading).clicked() {
                            app.plugin_action("install", &name, ctx);
                        }
                        if crate::ui::text_button(ui, pal, &t("View"), BtnStyle::Ghost, true).clicked() {
                            app.plugins.detail = Some(r.clone());
                            crate::ui::overlays::raise_window(ctx, "catalog-detail");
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

/// Plugins view with a pinned toolbar: the search box stays fixed at the top of the sidebar
/// while only the result cards scroll beneath it. Changing the query changes the list's id
/// salt, which resets the scroll position to the top.
pub(crate) fn draw_plugins(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    plugins_toolbar(app, ui, ctx);
    let query = app.plugins.query.clone();
    let list_h = ui.available_height().max(24.0);
    let out = ui
        .scope(|ui| {
            crate::ui::solid_scroll_style(ui);
            egui::ScrollArea::vertical()
                .id_salt(("plugins-list", query.as_str()))
                .max_height(list_h)
                .auto_shrink([false, false])
                .show(ui, |ui| plugins_results(app, ui, ctx))
        })
        .inner;
    app.plugins_list_rect = Some(out.inner_rect);
    app.plugins_scroll_offset = out.state.offset.y;
}

/// Plugins view rendered inline (toolbar + list, no inner scroll area) for the Settings
/// sheet, whose page body already scrolls.
pub(crate) fn draw_plugins_embedded(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    plugins_toolbar(app, ui, ctx);
    plugins_results(app, ui, ctx);
}

// ------------------------------------------------------------------ Items & Tasks (moved from the old right sidebar)

fn status_tone(pal: &Palette, status: &str) -> (Color32, Color32) {
    match status {
        "running" => (pal.primary_ink, pal.primary_soft),
        "waiting_approval" => (pal.warning, pal.warning_soft),
        "done" | "finished" => (pal.success, pal.success_soft),
        "failed" | "error" => (pal.danger, pal.danger_soft),
        "paused" => (pal.violet, pal.violet_soft),
        _ => (pal.text_2, pal.surface_2),
    }
}

/// `LeftView::Items`: the Items & Tasks panel that used to live in the right sidebar,
/// laid out for the sidebar width (search box, new item, item cards with their tasks, and
/// loose tasks that are not attached to a listed item).
fn draw_items(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.horizontal(|ui| {
        crate::ui::text_field(ui, pal, &mut app.item_search, &t("Search items and tasks…"), f32::INFINITY, false);
    });
    ui.add_space(4.0);
    if app.state.connection != crate::state::Connection::Connected {
        ui.label(RichText::new(t("Start a session to load Items & Tasks.")).size(11.5).color(pal.muted));
        return;
    }
    ui.horizontal(|ui| {
        if crate::ui::text_button(ui, pal, &format!("+ {}", t("New item")), crate::ui::Btn::Soft, true).clicked() {
            app.item_modal = Some(ItemDraft { editing_id: None, title: String::new(), goal: String::new(), brief: String::new(), project: String::new() });
            crate::ui::overlays::raise_window(ctx, "item");
        }
        if crate::ui::refresh_icon_button(ui, pal, 22.0, t("Refresh"), "items-refresh").clicked() {
            app.refresh_orch();
        }
    });
    ui.add_space(4.0);
    let q = app.item_search.trim().to_lowercase();
    let match_q = |v: &Value, fields: &[&str]| -> bool {
        if q.is_empty() {
            return true;
        }
        fields.iter().any(|f| v.get(*f).and_then(|x| x.as_str()).map(|s| s.to_lowercase().contains(&q)).unwrap_or(false))
    };
    let items: Vec<Value> = app.state.orch.items.iter().filter(|i| match_q(i, &["title", "goal", "brief"])).cloned().collect();
    let tasks: Vec<Value> = app.state.orch.tasks.clone();
    if items.is_empty() && tasks.is_empty() {
        ui.label(RichText::new(t("No items or tasks yet. Use Task mode in the composer to dispatch background work.")).size(11.5).color(pal.muted));
    }
    let mut edit_item: Option<ItemDraft> = None;
    let mut del_item: Option<String> = None;
    let mut task_action: Option<(String, String)> = None;
    for it in &items {
        let id = it.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let title = it.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let goal = it.get("goal").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let brief = it.get("brief").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let projects = it
            .get("projects")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        let my_tasks: Vec<&Value> = tasks.iter().filter(|t| t.get("item_id").and_then(|v| v.as_str()) == Some(id.as_str())).collect();
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_XL))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(title.clone()).size(12.5).color(pal.text).strong()).wrap());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if crate::ui::icon_button(ui, pal, crate::icons::Icon::Trash, 20.0, false, t("Delete")).clicked() {
                                del_item = Some(id.clone());
                            }
                            if crate::ui::icon_button(ui, pal, crate::icons::Icon::Edit, 20.0, false, t("Edit item")).clicked() {
                                edit_item = Some(ItemDraft {
                                    editing_id: Some(id.clone()),
                                    title: title.clone(),
                                    goal: goal.clone(),
                                    brief: brief.clone(),
                                    project: projects.clone(),
                                });
                            }
                        });
                    });
                    if !goal.is_empty() {
                        ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&goal, 140)).size(11.5).color(pal.text_2)).wrap());
                    }
                    if !brief.is_empty() {
                        ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&brief, 160)).size(11.0).color(pal.muted)).wrap());
                    }
                    ui.label(RichText::new(format!("{}: {}", t("Tasks"), my_tasks.len())).size(11.0).color(pal.muted));
                    for task in my_tasks {
                        draw_task_row(app, ui, ctx, task, &mut task_action);
                    }
                });
            });
        ui.add_space(5.0);
    }
    // Tasks not attached to a listed item (e.g. orphan/Inbox-less)
    let loose: Vec<&Value> = tasks
        .iter()
        .filter(|t| t.get("item_id").and_then(|v| v.as_str()).map(|s| s.is_empty()).unwrap_or(true))
        .filter(|t| match_q(t, &["title", "prompt"]))
        .collect();
    if !loose.is_empty() && items.is_empty() {
        for task in loose {
            draw_task_row(app, ui, ctx, task, &mut task_action);
        }
    }
    if let Some(d) = edit_item {
        app.item_modal = Some(d);
        crate::ui::overlays::raise_window(ctx, "item");
    }
    if let Some(id) = del_item {
        app.delete_item(&id);
    }
    if let Some((verb, id)) = task_action {
        app.task_action(&verb, &id);
    }
    let _ = ctx;
}

fn draw_task_row(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, task: &Value, action: &mut Option<(String, String)>) {
    let pal = app.theme.palette();
    let id = task.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let title = task.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let status = task.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let has_worktree = task.get("worktree").map(|v| !v.is_null()).unwrap_or(false);
    let (fg, bg) = status_tone(pal, &status);
    ui.add_space(3.0);
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_LG))
        .inner_margin(Margin::same(9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    let label = if title.is_empty() { id.clone() } else { title.clone() };
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&label, 28)).size(12.0).color(pal.text)).wrap());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        crate::ui::pill(ui, pal, &t(&status), fg, bg, crate::ui::alpha(fg, 60));
                    });
                });
                if let Some(stream) = app.state.orch.streams.get(&id) {
                    if !stream.is_empty() {
                        ui.add(egui::Label::new(RichText::new(crate::ui::truncate(stream, 240)).size(11.0).color(pal.text_2)).wrap());
                    }
                }
                if let Some(error) = task.get("error").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(error, 220)).size(11.0).color(pal.danger)).wrap());
                } else if let Some(summary) = task.pointer("/report/summary").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(summary, 220)).size(11.0).color(pal.text_2)).wrap());
                }
                ui.horizontal_wrapped(|ui| {
                    let active = matches!(status.as_str(), "queued" | "running" | "waiting_approval");
                    if active {
                        if crate::ui::text_button(ui, pal, &t("Pause"), crate::ui::Btn::Ghost, true).clicked() {
                            *action = Some(("pause".into(), id.clone()));
                        }
                        if crate::ui::text_button(ui, pal, &t("Cancel"), crate::ui::Btn::DangerGhost, true).clicked() {
                            *action = Some(("cancel".into(), id.clone()));
                        }
                        if crate::ui::text_button(ui, pal, &t("Steer"), crate::ui::Btn::Ghost, true).clicked() {
                            app.task_steer = Some((id.clone(), String::new()));
                            crate::ui::overlays::raise_window(ctx, "task-steer");
                        }
                    } else if status == "paused" {
                        if crate::ui::text_button(ui, pal, &t("Steer"), crate::ui::Btn::Soft, true).clicked() {
                            app.task_steer = Some((id.clone(), String::new()));
                            crate::ui::overlays::raise_window(ctx, "task-steer");
                        }
                        if crate::ui::text_button(ui, pal, &t("Cancel"), crate::ui::Btn::DangerGhost, true).clicked() {
                            *action = Some(("cancel".into(), id.clone()));
                        }
                    } else if has_worktree {
                        if crate::ui::text_button(ui, pal, &t("Diff"), crate::ui::Btn::Ghost, true).clicked() {
                            *action = Some(("diff".into(), id.clone()));
                        }
                        if crate::ui::text_button(ui, pal, &t("Apply"), crate::ui::Btn::Primary, true).clicked() {
                            *action = Some(("apply".into(), id.clone()));
                        }
                        if crate::ui::text_button(ui, pal, &t("Clean up"), crate::ui::Btn::DangerGhost, true).clicked() {
                            *action = Some(("cleanup".into(), id.clone()));
                        }
                    }
                });
            });
        });
}

// ------------------------------------------------------------------ agent memory

/// `LeftView::Memory`: view / edit `<workspace>/.tea/MEMORY.md`.
fn draw_memory(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.add(egui::Label::new(RichText::new(t("Agent memory for this workspace — stored in .tea/MEMORY.md")).size(11.5).color(pal.muted)).wrap());
    ui.add_space(4.0);
    if app.state.workspace.is_empty() {
        ui.add(egui::Label::new(RichText::new(t("Open a workspace folder first.")).size(11.5).color(pal.muted)).wrap());
        return;
    }
    if let Some(e) = app.memory_error.clone() {
        ui.add(egui::Label::new(RichText::new(e).size(11.5).color(pal.danger)).wrap());
        ui.add_space(3.0);
    }
    egui::Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_MD))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::TextEdit::multiline(&mut app.memory_text)
                    .font(FontId::monospace(11.5))
                    .text_color(pal.text)
                    .hint_text(RichText::new(t("Write notes for the agent…")).size(11.5).color(pal.placeholder))
                    .desired_rows(14)
                    .desired_width(f32::INFINITY),
            );
        });
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if crate::ui::text_button(ui, pal, &t("Save memory"), BtnStyle::Primary, true).clicked() {
            app.save_memory();
        }
        if crate::ui::text_button(ui, pal, &t("Reload"), BtnStyle::Ghost, true).clicked() {
            app.load_memory();
        }
    });
    let _ = ctx;
}

// ------------------------------------------------------------------ sessions list

fn fmt_time_short(iso: &str) -> String {
    iso.get(11..16).unwrap_or("").to_string()
}

fn draw_sessions(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    // 2 px horizontal inset (was 4) aligns the Chats header with the sidebar title row.
    let inner = rect.shrink2(vec2(2.0, 2.0));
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
                if crate::ui::refresh_icon_button(ui, pal, 22.0, t("Refresh sessions"), "sessions-refresh").clicked() {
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
                // A detached sidecar may still be running a turn in the background;
                // show an amber halo on its dot so parallel chats are visible at a glance.
                let bg_busy = !active && app.background_busy(&id);
                let prompt = s.get("first_prompt").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let time = fmt_time_short(s.get("created_at").and_then(|v| v.as_str()).unwrap_or(""));
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
                let fill = row_fill(pal, &resp, active);
                if fill != Color32::TRANSPARENT {
                    ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), fill);
                }
                hand_cursor(ui, &resp);
                let dot_col = if active {
                    pal.primary
                } else if bg_busy {
                    pal.warning
                } else if ok {
                    pal.success
                } else {
                    pal.muted
                };
                let dot_pos = pos2(rect.left() + 8.0, rect.center().y);
                if bg_busy {
                    ui.painter().circle_filled(dot_pos, 5.5, pal.warning_soft);
                }
                ui.painter().circle_filled(dot_pos, 3.0, dot_col);
                let title = if prompt.is_empty() { t("(no prompt recorded)") } else { prompt.clone() };
                crate::ui::accessible_button(&resp, format!("{} {}", t("Open chat"), title));
                let last_seq = s.get("last_seq").and_then(|v| v.as_u64()).unwrap_or(1);
                // Reserve the right edge for the "..." actions button; the timestamp sits
                // just to its left and the title is truncated to the pixels that remain
                // (so long CJK titles never run under the time / button).
                let more_rect = Rect::from_min_size(pos2(rect.right() - 26.0, rect.center().y - 10.0), vec2(20.0, 20.0));
                ui.painter().text(
                    pos2(more_rect.left() - 4.0, rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    time.clone(),
                    FontId::proportional(10.0),
                    pal.muted,
                );
                let time_w = ui.painter().layout_no_wrap(time, FontId::proportional(10.0), pal.muted).size().x;
                let title_max = (more_rect.left() - 4.0 - time_w - 6.0 - (rect.left() + 18.0)).max(16.0);
                let shown = crate::ui::truncate_width(ui.painter(), &title, FontId::proportional(12.0), title_max);
                ui.painter().text(
                    pos2(rect.left() + 18.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    shown,
                    FontId::proportional(12.0),
                    if active || resp.hovered() || resp.is_pointer_button_down_on() { pal.text } else { pal.text_2 },
                );
                let more = ui.interact(more_rect, ui.id().with(("sess-more", id.as_str())), Sense::click());
                crate::ui::paint_icon_button(ui, pal, more_rect, &more, Icon::More, false, &t("Session actions"));
                let more = more.on_hover_text(t("Session actions"));
                let resp = resp.on_hover_text(format!("{title}\n{}", id));
                if more.clicked() {
                    menu = Some(SessionMenu { id: id.clone(), last_seq, x: more_rect.left(), y: rect.bottom() });
                } else if resp.clicked() {
                    // Clicking the chat that is already open is a no-op: it must never
                    // cancel a running turn or re-attach a sidecar onto itself.
                    let same_active = active || (app.connecting && app.state.session_id.as_deref() == Some(id.as_str()));
                    if !same_active {
                        resume = Some(id.clone());
                    }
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
