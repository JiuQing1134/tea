//! Left side of the window:
//! - the **activity rail** (`draw_rail`): a narrow vertical strip pinned to the far-left edge
//!   right under the brand wordmark, with the view icons Skills · Plugins · Files · Source
//!   Control · Items · Memory · Chats (the editor "activity bar" form) and the settings gear
//!   pinned to its bottom; it stays visible while the sidebar itself is collapsed;
//! - the **sidebar** (`draw`): the active view filling the full height between the title bar
//!   and the window bottom. The **Chats** view (rail speech-bubble icon) is the dedicated
//!   chat-history + New chat manager; the history is no longer pinned to the bottom of every
//!   other view.

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, Sense, Stroke, Ui, UiBuilder};
use serde_json::Value;

use crate::app::{ActivityTab, CatalogKind, CatalogMenu, Dialog, ItemDraft, LeftView, NativeApp, PluginsTab, RailMenu, SessionMenu, SettingsPage};
use crate::i18n::t;
use crate::icons::{self, Icon};
use crate::theme::Palette;
use crate::ui::{deepen, hand_cursor, row_fill, Btn as BtnStyle, CatalogRowAction};

/// Width of the always-visible activity rail at the far left of the body.
pub const RAIL_W: f32 = 46.0;
/// Vertical pitch of the activity-rail icons (34 px tile + 6 px gap).
const RAIL_PITCH: f32 = 40.0;

fn view_icon(view: LeftView) -> Icon {
    match view {
        LeftView::Skills => Icon::Skills,
        LeftView::Plugins => Icon::Plugins,
        LeftView::Files => Icon::Files,
        LeftView::SourceControl => Icon::GitBranch,
        LeftView::Items => Icon::Items,
        LeftView::Memory => Icon::Memory,
        LeftView::Chats => Icon::Chat,
        LeftView::Agents => Icon::Agents,
        LeftView::Team => Icon::Team,
    }
}

/// Index of the rail slot containing (or nearest to) pointer ordinate `pointer_y`: the
/// dragged icon lands in that slot when dropped.
fn rail_drop_index(pointer_y: f32, slots: &[(LeftView, Rect)]) -> usize {
    if slots.is_empty() {
        return 0;
    }
    let first = slots[0].1.center().y;
    let pitch = if slots.len() > 1 { slots[1].1.center().y - first } else { RAIL_PITCH };
    let raw = ((pointer_y - first) / pitch).round();
    raw.clamp(0.0, (slots.len() - 1) as f32) as usize
}

/// Header title for the Team sidebar: "Team · <open tasks>" once the board is loaded.
fn team_header_title(app: &NativeApp) -> String {
    if app.team.loaded.is_some() {
        format!("{} · {}", t("Team"), app.team.open_task_count())
    } else {
        t("Team")
    }
}

/// Switch the left sidebar to `view`. Loads the data that view needs (skills/plugins
/// catalogs, git changes, file tree, Items & Tasks, agent memory, chat sessions, the Team
/// board). In `agents_tab` placement the Team view falls back to the Agents view with its
/// Team tab selected.
pub fn select_view(app: &mut NativeApp, view: LeftView, ctx: &egui::Context) {
    let mut view = view;
    if view == LeftView::Team && app.team_in_agents_tab() {
        view = LeftView::Agents;
        app.team_tab = true;
    }
    app.left_view = view;
    // Navigating to a rail view leaves any selected agent detail / new-agent form behind,
    // so the main column is not hijacked by a stale selection under another left view.
    app.agents.selected = None;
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
        LeftView::Chats => {
            app.sessions_error = None;
            app.refresh_sessions(ctx);
        }
        LeftView::Agents => {
            if app.team_tab && app.team_in_agents_tab() {
                app.refresh_team(ctx);
            } else {
                app.refresh_agents(ctx);
            }
        }
        LeftView::Team => {
            app.refresh_team(ctx);
        }
    }
    app.save_settings();
}

/// The activity rail: a full-height strip flush with the far-left edge (directly under the
/// brand tile) with one icon per visible left view, separated from the sidebar by a 1 px
/// hairline divider like VS Code's activity bar. The active view gets a filled tile; clicking
/// the active view's icon again collapses the sidebar, clicking any other icon switches to
/// that view and opens the sidebar (editor activity-bar behaviour).
///
/// The rail is customizable: drag an icon onto another slot to reorder the icons (a
/// floating tile follows the pointer and an accent line marks the drop slot); right-click an
/// icon to hide it / open the "Customize sidebar icons" dialog; right-click the empty strip
/// for the same menu. The bottom [`Icon::Sliders`] button opens that dialog directly.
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
    let pitch = RAIL_PITCH;
    // 12 px inset at the top (was card inset 6 + inner 6) keeps the icon stack at the same
    // height while the rail background itself reaches the title bar.
    let top = card.top() + 12.0;
    let views = app.rail_visible_views();
    // Drop any drag whose icon was hidden while the pointer was still down.
    if let Some(dragged) = app.rail_drag {
        if !views.contains(&dragged) {
            app.rail_drag = None;
        }
    }
    let slots: Vec<(LeftView, Rect)> = views
        .iter()
        .enumerate()
        .map(|(i, view)| (*view, Rect::from_center_size(pos2(card.center().x, top + i as f32 * pitch + item / 2.0), vec2(item, item))))
        .collect();
    app.rail_icon_rects.clear();
    app.rail_customize_btn_rect = None;
    // Registered before the icons: catches right-clicks on the empty rail strip. Later
    // widgets (icons, bottom buttons, the sidebar sash) win hit-testing over it.
    let bg_resp = ui.interact(card, egui::Id::new("tea-rail-bg"), Sense::click());

    let mut clicked_view: Option<LeftView> = None;
    let mut secondary_view: Option<(LeftView, egui::Pos2)> = None;
    let mut drag_started: Option<LeftView> = None;
    let mut drag_stopped: Option<(LeftView, egui::Pos2)> = None;
    for (view, r) in &slots {
        let view = *view;
        let r = *r;
        let resp = ui.interact(r, egui::Id::new(("tea-rail", view.key())), Sense::click_and_drag());
        crate::ui::accessible_button(&resp, t(view.label_key()));
        app.rail_icon_rects.push((view, r));
        let active = app.sidebar_open && app.left_view == view;
        let pressed = resp.is_pointer_button_down_on();
        let is_dragged = app.rail_drag == Some(view);
        // The rail's own tone is deepened on hover and again while pressed (a fixed
        // `surface_3` is nearly invisible on the green/cream rails); the active view keeps
        // the palette's selected tint.
        let bg = if pressed {
            deepen(pal.rail, pal, 0.26)
        } else if resp.hovered() && !is_dragged {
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
        // While dragged, the original tile dims (the floating ghost follows the pointer).
        let col = if is_dragged { col.gamma_multiply(0.35) } else { col };
        icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(21.0, 21.0)), view_icon(view), col);
        if !is_dragged {
            hand_cursor(ui, &resp);
        }
        if resp.drag_started() {
            drag_started = Some(view);
        }
        if resp.drag_stopped() {
            drag_stopped = Some((view, resp.interact_pointer_pos().unwrap_or_else(|| ctx.pointer_latest_pos().unwrap_or(r.center()))));
        }
        if resp.clicked() {
            clicked_view = Some(view);
        }
        if resp.secondary_clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                secondary_view = Some((view, p));
            }
        }
        if !is_dragged && !resp.dragged() {
            let _ = resp.on_hover_text(t(view.label_key()));
        }
    }

    if let Some(view) = drag_started {
        app.rail_drag = Some(view);
        app.rail_menu = None;
        ctx.request_repaint();
    }
    if let Some((view, p)) = drag_stopped {
        // Only commit a drop while the drag is still active: Esc clears `rail_drag` mid-drag,
        // so the later pointer release must be ignored instead of reordering the rail.
        if app.rail_drag == Some(view) {
            let target = rail_drop_index(p.y, &slots);
            app.move_rail_view(view, target);
        }
        app.rail_drag = None;
        ctx.request_repaint();
    } else if let Some(view) = clicked_view {
        if app.sidebar_open && app.left_view == view {
            app.sidebar_open = false;
            app.save_settings();
        } else {
            select_view(app, view, ctx);
        }
    }
    if let Some((view, p)) = secondary_view {
        app.rail_menu = Some(RailMenu { view: Some(view), x: p.x, y: p.y, opened_at: ctx.input(|i| i.time) });
        app.session_menu = None;
        ctx.request_repaint();
    } else if bg_resp.secondary_clicked() {
        if let Some(p) = bg_resp.interact_pointer_pos() {
            app.rail_menu = Some(RailMenu { view: None, x: p.x, y: p.y, opened_at: ctx.input(|i| i.time) });
            app.session_menu = None;
            ctx.request_repaint();
        }
    }

    // Drag feedback: a floating tile under the pointer + an accent line at the slot the
    // dragged icon will occupy after the drop (drawn on a foreground layer so it is never
    // clipped by the rail's rect).
    if let Some(dragged) = app.rail_drag {
        if let Some(pos) = ctx.pointer_interact_pos() {
            let target = rail_drop_index(pos.y, &slots);
            let from = slots.iter().position(|(v, _)| *v == dragged).unwrap_or(0);
            let remaining: Vec<&Rect> = slots.iter().enumerate().filter(|(i, _)| *i != from).map(|(_, (_, r))| r).collect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("tea-rail-drag-ghost")));
            let line_y = if remaining.is_empty() {
                slots[from].1.bottom() + 3.0
            } else if target < remaining.len() {
                remaining[target].top() - 3.0
            } else {
                remaining[remaining.len() - 1].bottom() + 3.0
            };
            let line = Rect::from_min_max(pos2(card.left() + 6.0, line_y - 1.5), pos2(card.right() - 7.0, line_y + 1.5));
            painter.rect_filled(line, CornerRadius::same(2), pal.primary);
            let ghost = Rect::from_center_size(pos2(card.center().x, pos.y), vec2(item, item));
            painter.rect_filled(ghost, CornerRadius::same(crate::ui::R_MD), pal.selected);
            painter.rect_stroke(ghost, CornerRadius::same(crate::ui::R_MD), Stroke::new(1.0_f32, pal.primary), egui::StrokeKind::Inside);
            icons::draw(&painter, Rect::from_center_size(ghost.center(), vec2(21.0, 21.0)), view_icon(dragged), pal.primary_ink);
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }

    let icons_bottom = top + slots.len() as f32 * pitch;
    let gear_c = pos2(card.center().x, card.bottom() - 12.0 - item / 2.0);
    // "Customize sidebar icons" button pinned just above the settings gear: opens the
    // dialog with every view's show/hide toggle, order buttons and reset (also reachable
    // from the rail's right-click menu and Settings → Appearance → Activity bar).
    let customize_c = pos2(card.center().x, gear_c.y - pitch);
    if customize_c.y - item / 2.0 > icons_bottom + 4.0 {
        let r = Rect::from_center_size(customize_c, vec2(item, item));
        app.rail_customize_btn_rect = Some(r);
        let resp = ui.interact(r, egui::Id::new(("tea-rail", "customize")), Sense::click());
        crate::ui::accessible_button(&resp, t("Customize sidebar icons"));
        let pressed = resp.is_pointer_button_down_on();
        let bg = if pressed {
            deepen(pal.rail, pal, 0.26)
        } else if resp.hovered() {
            deepen(pal.rail, pal, 0.14)
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(r, CornerRadius::same(crate::ui::R_MD), bg);
        }
        let col = if pressed {
            pal.primary_ink
        } else if resp.hovered() {
            pal.text
        } else {
            pal.text_2
        };
        icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(21.0, 21.0)), Icon::Sliders, col);
        hand_cursor(ui, &resp);
        let resp = resp.on_hover_text(t("Customize sidebar icons"));
        if resp.clicked() {
            app.rail_menu = None;
            app.open_dialog(ctx, Dialog::SidebarIcons, ActivityTab::Problems);
        }
    }
    // Settings gear pinned to the bottom of the rail (moved here from the sidebar footer
    // in round 31): opens / closes the settings sheet; highlighted while settings is open.
    // 12 px bottom inset matches the top inset and keeps the gear centre where it was.
    if gear_c.y - item / 2.0 > icons_bottom + 4.0 {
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

// ------------------------------------------------------------------ customize icons dialog

/// Body of the `Dialog::SidebarIcons` floating window: every view in the stored rail order
/// with a show/hide toggle, ↑ / ↓ order buttons and a "Reset to defaults" action. Changes
/// apply to the rail immediately and are persisted. Row rects are recorded on the app for
/// the headless UI tests.
pub fn draw_icons_dialog(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    app.rail_dialog_toggle_rects.clear();
    app.rail_dialog_up_rects.clear();
    app.rail_dialog_down_rects.clear();
    app.rail_dialog_reset_rect = None;
    ui.add(egui::Label::new(RichText::new(t("Drag icons to reorder. Tick an icon to show it; untick it to hide it.")).size(11.5).color(pal.muted)).wrap());
    ui.add_space(6.0);
    // Reset sits above the list so it stays reachable without scrolling.
    let enabled = app.rail_customized();
    let reset_label = t("Reset to defaults");
    let reset_resp = crate::ui::text_button(ui, pal, &reset_label, BtnStyle::Ghost, enabled);
    app.rail_dialog_reset_rect = Some(reset_resp.rect);
    if enabled && reset_resp.clicked() {
        app.reset_rail_order(ctx);
    }
    ui.add_space(4.0);
    let order = app.rail_order.clone();
    let team_in_tab = app.team_in_agents_tab();
    let mut toggle: Option<LeftView> = None;
    let mut move_up: Option<LeftView> = None;
    let mut move_down: Option<LeftView> = None;
    // Rows are packed with no inter-item gap (the dialog has to fit the floating window's
    // default height); 9 × 28 px rows + hint + reset fit without scrolling.
    ui.spacing_mut().item_spacing.y = 0.0;
    for (i, view) in order.iter().copied().enumerate() {
        let shown = !app.rail_view_hidden(view);
        let can_toggle = if shown { app.rail_can_hide(view) } else { true };
        let row_w = ui.available_width();
        let (row_rect, _) = ui.allocate_exact_size(vec2(row_w, 28.0), Sense::hover());
        let cy = row_rect.center().y;
        // Show / hide toggle: a rounded checkbox with a check mark when the icon is shown.
        let toggle_rect = Rect::from_center_size(pos2(row_rect.left() + 11.0, cy), vec2(22.0, 22.0));
        app.rail_dialog_toggle_rects.push((view, toggle_rect));
        let toggle_sense = if can_toggle { Sense::click() } else { Sense::hover() };
        let tresp = ui.interact(toggle_rect, ui.id().with(("rail-dlg-toggle", view.key())), toggle_sense);
        let toggle_label = format!("{} {}", t(if shown { "Hide" } else { "Show" }), t(view.label_key()));
        crate::ui::accessible_button(&tresp, toggle_label);
        let box_rect = Rect::from_center_size(toggle_rect.center(), vec2(15.0, 15.0));
        if shown {
            let fill = if can_toggle { pal.primary } else { pal.muted };
            ui.painter().rect_filled(box_rect, CornerRadius::same(4), fill);
            let pts = vec![pos2(box_rect.left() + 3.3, cy + 0.2), pos2(box_rect.left() + 6.2, cy + 3.0), pos2(box_rect.right() - 3.0, cy - 3.2)];
            ui.painter().add(egui::Shape::line(pts, Stroke::new(1.8_f32, pal.primary_ink)));
        } else {
            let stroke_col = if tresp.hovered() { pal.primary } else { pal.border_strong };
            ui.painter().rect_filled(box_rect, CornerRadius::same(4), pal.surface_2);
            ui.painter().rect_stroke(box_rect, CornerRadius::same(4), Stroke::new(1.2_f32, stroke_col), egui::StrokeKind::Inside);
        }
        if can_toggle {
            hand_cursor(ui, &tresp);
            let tip = t(if shown { "Hide from the activity bar" } else { "Show on the activity bar" });
            let tresp = tresp.on_hover_text(tip);
            if tresp.clicked() {
                toggle = Some(view);
            }
        } else {
            let _ = tresp.on_hover_text(t("At least one icon must stay visible."));
        }
        // Leading view icon + label.
        icons::draw(
            ui.painter(),
            Rect::from_center_size(pos2(row_rect.left() + 40.0, cy), vec2(17.0, 17.0)),
            view_icon(view),
            if shown { pal.text } else { pal.muted },
        );
        let label_col = if shown { pal.text } else { pal.muted };
        let label = t(view.label_key());
        let label_gal = ui.painter().layout_no_wrap(label.clone(), FontId::proportional(12.5), label_col);
        let label_x = row_rect.left() + 56.0;
        ui.painter().galley(pos2(label_x, cy - label_gal.size().y / 2.0), label_gal.clone(), label_col);
        if view == LeftView::Team && team_in_tab {
            ui.painter().text(
                pos2(label_x + label_gal.size().x + 8.0, cy),
                Align2::LEFT_CENTER,
                t("shown in the Agents view"),
                FontId::proportional(10.5),
                pal.muted,
            );
        }
        // ↑ / ↓ order buttons at the right edge.
        let down_rect = Rect::from_center_size(pos2(row_rect.right() - 13.0, cy), vec2(22.0, 22.0));
        let up_rect = Rect::from_center_size(pos2(row_rect.right() - 37.0, cy), vec2(22.0, 22.0));
        app.rail_dialog_down_rects.push((view, down_rect));
        app.rail_dialog_up_rects.push((view, up_rect));
        let can_up = i > 0;
        let can_down = i + 1 < order.len();
        let up_label = format!("{} {}", t("Move up"), t(view.label_key()));
        if rail_arrow_button(ui, pal, up_rect, ("rail-dlg-up", view.key()), std::f32::consts::PI, can_up, &up_label) {
            move_up = Some(view);
        }
        let down_label = format!("{} {}", t("Move down"), t(view.label_key()));
        if rail_arrow_button(ui, pal, down_rect, ("rail-dlg-down", view.key()), 0.0, can_down, &down_label) {
            move_down = Some(view);
        }
    }
    if let Some(view) = toggle {
        let hide = !app.rail_view_hidden(view);
        app.set_rail_hidden(view, hide, ctx);
    }
    if let Some(view) = move_up {
        app.move_rail_order_entry(view, true, ctx);
    }
    if let Some(view) = move_down {
        app.move_rail_order_entry(view, false, ctx);
    }
}

/// Small square chevron button (`Icon::ChevronDown` rotated by `angle`) for the dialog's
/// move-up / move-down controls. Returns true when an enabled button was clicked.
fn rail_arrow_button(ui: &mut Ui, pal: &Palette, rect: Rect, id: impl std::hash::Hash, angle: f32, enabled: bool, label: &str) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, ui.id().with(id), sense);
    crate::ui::accessible_button(&resp, label.to_string());
    if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_SM), pal.selected);
    }
    let col = if !enabled {
        pal.border
    } else if resp.hovered() {
        pal.text
    } else {
        pal.text_2
    };
    icons::draw_rotated(ui.painter(), Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), Icon::ChevronDown, col, angle);
    let clicked = enabled && resp.clicked();
    if enabled {
        hand_cursor(ui, &resp);
        let _ = resp.on_hover_text(label);
    }
    clicked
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
        LeftView::Chats => app.refresh_sessions(ctx),
        LeftView::Agents => {
            if app.team_tab && app.team_in_agents_tab() {
                app.refresh_team(ctx);
            } else {
                app.refresh_agents(ctx);
            }
        }
        LeftView::Team => app.refresh_team(ctx),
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
            // 28 px slot (same row height as `ui::text_field`) so the search glyph and the
            // text share the row's centre line.
            crate::ui::icon_slot(ui, Icon::Search, pal.muted, vec2(14.0, 28.0), 13.0);
            let resp = ui.add(
                egui::TextEdit::singleline(value)
                    .frame(false)
                    .hint_text(RichText::new(hint).color(pal.placeholder).size(12.5))
                    .desired_width(ui.available_width() - 2.0)
                    .font(FontId::proportional(12.5))
                    .text_color(pal.text)
                    .min_size(vec2(0.0, 28.0))
                    .vertical_align(Align::Center),
            );
            resp.changed()
        })
        .inner
    });
    (out.inner, out.response.rect)
}

// ------------------------------------------------------------------ sidebar shell

pub fn draw(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    // Defensive: the Team rail view only exists in `activity_bar` placement; with
    // `agents_tab` it lives in the Agents view's Team tab.
    if app.left_view == LeftView::Team && app.team_in_agents_tab() {
        app.left_view = LeftView::Agents;
        app.team_tab = true;
    }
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
    // view (like an editor's sidebar title) and offers its refresh action. In the
    // `agents_tab` placement the Agents view replaces the title with an "Agents | Team"
    // tab strip (the Team board shares the Agents sidebar area).
    let agents_tabs = app.left_view == LeftView::Agents && app.team_in_agents_tab();
    let header_rect = Rect::from_min_size(inner.min, vec2(inner.width(), 28.0));
    if agents_tabs {
        ui.scope_builder(UiBuilder::new().max_rect(header_rect).layout(Layout::left_to_right(egui::Align::Center)), |ui| {
            crate::ui::team::draw_tabs(app, ui, ctx);
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::ui::refresh_icon_button(ui, pal, 24.0, t("Refresh"), "sidebar-header").clicked() {
                    if app.team_tab {
                        app.refresh_team(ctx);
                    } else {
                        app.refresh_agents(ctx);
                    }
                }
            });
        });
    } else {
        let header_title = match app.left_view {
            LeftView::Chats if !app.sessions.is_empty() => format!("{} · {}", t("Chats"), app.sessions.len()),
            LeftView::Agents if !app.agents.agents.is_empty() => format!("{} · {}", t("Agents"), app.agents.agents.len()),
            LeftView::Team => team_header_title(app),
            view => t(view.label_key()).to_string(),
        };
        ui.scope_builder(UiBuilder::new().max_rect(header_rect).layout(Layout::left_to_right(egui::Align::Center)), |ui| {
            ui.add_space(2.0);
            ui.label(RichText::new(header_title).size(13.0).color(pal.text).strong());
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::ui::refresh_icon_button(ui, pal, 24.0, t("Refresh"), "sidebar-header").clicked() {
                    refresh_current_view(app, ctx);
                }
            });
        });
    }

    // ---- content: the active view fills the whole sidebar below the header ----
    // The old bottom chat-history mini pane and its horizontal resize seam were removed:
    // chat history now lives in the dedicated full-height Chats view (`LeftView::Chats`),
    // opened from the speech-bubble icon on the activity rail.
    if app.left_view != LeftView::Chats {
        app.chats_new_rect = None;
        app.chats_list_rect = None;
        app.chats_row_rects.clear();
        app.chats_more_rects.clear();
    }
    let draws_agents_sidebar = app.left_view == LeftView::Agents && !(agents_tabs && app.team_tab);
    if !draws_agents_sidebar {
        app.agents.clear_sidebar_rects();
    }
    let content_rect = Rect::from_min_max(pos2(inner.left(), header_rect.bottom() + 2.0), inner.max);
    if content_rect.height() >= 60.0 {
        let ti = content_rect.shrink2(vec2(2.0, 2.0));
        ui.scope_builder(UiBuilder::new().max_rect(ti).layout(Layout::top_down(egui::Align::Min)), |ui| {
            ui.set_width(ti.width());
            ui.set_max_height(ti.height());
            let avail = ui.available_height().max(20.0);
            ui.scope(|ui| {
                crate::ui::solid_scroll_style(ui);
                match app.left_view {
                    LeftView::Chats => draw_chats(app, ui, ctx),
                    LeftView::Agents if agents_tabs && app.team_tab => crate::ui::team::draw_sidebar(app, ui, ctx),
                    LeftView::Agents => crate::ui::agents::draw_sidebar(app, ui, ctx),
                    LeftView::Team => crate::ui::team::draw_sidebar(app, ui, ctx),
                    LeftView::Skills => draw_skills(app, ui, ctx),
                    LeftView::Plugins => draw_plugins(app, ui, ctx),
                    view => {
                        egui::ScrollArea::vertical()
                            .scroll_source(crate::ui::wheel_scroll())
                            .id_salt(("left-view", view.key()))
                            .max_height(avail)
                            .auto_shrink([false, false])
                            .show(ui, |ui| match view {
                                LeftView::Files => draw_files(app, ui),
                                LeftView::SourceControl => draw_changes(app, ui, ctx),
                                LeftView::Items => draw_items(app, ui, ctx),
                                LeftView::Memory => draw_memory(app, ui, ctx),
                                LeftView::Skills | LeftView::Plugins | LeftView::Chats | LeftView::Agents | LeftView::Team => {}
                            });
                    }
                }
            });
        });
    }
}

// ------------------------------------------------------------------ tool views

fn draw_changes(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    app.ai_change_rects.clear();
    // Scope filter: wraps onto a second line in long translations instead of overflowing
    // the sidebar. "AI changes" (pending file edits from the agent event log) leads;
    // Working / Staged / Branch remain git views. Refresh lives in the sidebar header.
    ui.horizontal_wrapped(|ui| {
        for (scope, label) in [("ai", "AI changes"), ("working", "Working"), ("staged", "Staged"), ("branch", "Branch")] {
            let active = app.changes.scope == scope;
            if crate::ui::text_button(ui, pal, &t(label), if active { BtnStyle::Soft } else { BtnStyle::Subtle }, true).clicked() && !active {
                app.changes.scope = scope.to_string();
                if scope == "ai" {
                    app.changes.pending = false;
                    app.changes.loading = false;
                    app.changes.loading_since = None;
                } else {
                    app.changes.loading = true;
                    app.changes.pending = true;
                    app.changes.last_change = Some(std::time::Instant::now());
                }
            }
        }
    });
    ui.add_space(4.0);
    if app.changes.scope == "ai" {
        draw_ai_changes(app, ui);
        return;
    }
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

/// Compact uppercase tool label for the change rows (e.g. `WRITE`, `EDIT`, `PATCH`).
fn change_tool_chip(tool: &str) -> String {
    let lower = tool.trim().to_ascii_lowercase();
    if lower.contains("patch") {
        "PATCH".into()
    } else if lower.contains("write") {
        "WRITE".into()
    } else if lower.contains("edit") {
        "EDIT".into()
    } else if lower.contains("revert") {
        "REVERT".into()
    } else if lower.contains("delete") || lower.contains("remove") {
        "DELETE".into()
    } else if lower.is_empty() {
        "CHANGE".into()
    } else {
        lower.chars().take(8).collect::<String>().to_ascii_uppercase()
    }
}

/// Pending AI file changes from the session event log (no git needed). Each 24 px row:
/// uppercase tool chip, truncated path, "Pending" status; clicking opens the Diff tab.
fn draw_ai_changes(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    let changes = app.ai_changes();
    if changes.is_empty() {
        ui.label(RichText::new(t("No pending AI changes")).size(11.5).color(pal.muted));
        return;
    }
    let status_font = FontId::proportional(10.5);
    let chip_font = FontId::proportional(9.5);
    for change in changes {
        let status_label = if change.command_only { t("Cannot undo") } else { t("Pending") };
        let status_w = ui.painter().layout_no_wrap(status_label.clone(), status_font.clone(), pal.muted).size().x;
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
        let fill = row_fill(pal, &resp, false);
        if fill != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
        }
        hand_cursor(ui, &resp);
        let chip_label = change_tool_chip(&change.tool);
        let chip_w = (ui.painter().layout_no_wrap(chip_label.clone(), chip_font.clone(), pal.primary_ink).size().x + 10.0).clamp(34.0, 62.0);
        let chip_rect = Rect::from_center_size(pos2(rect.left() + 4.0 + chip_w / 2.0, rect.center().y), vec2(chip_w, 15.0));
        ui.painter().rect_filled(chip_rect, CornerRadius::same(4), pal.primary_soft);
        ui.painter().text(chip_rect.center(), Align2::CENTER_CENTER, &chip_label, chip_font.clone(), pal.primary_ink);
        let status_x = rect.right() - 4.0;
        ui.painter().text(pos2(status_x, rect.center().y), Align2::RIGHT_CENTER, &status_label, status_font.clone(), pal.muted);
        let mut path_left = chip_rect.right() + 6.0;
        // A brand-new file created by the agent (no pre-image) gets a "new file" tag.
        if !change.existed {
            let new_label = t("new file");
            let new_w = ui.painter().layout_no_wrap(new_label.clone(), chip_font.clone(), pal.success).size().x;
            ui.painter().text(pos2(path_left, rect.center().y), Align2::LEFT_CENTER, &new_label, chip_font.clone(), pal.success);
            path_left += new_w + 6.0;
        }
        let path_max = (status_x - status_w - 6.0 - path_left).max(24.0);
        let path_show = crate::ui::truncate_width(ui.painter(), &change.path, FontId::proportional(11.5), path_max);
        ui.painter().text(pos2(path_left, rect.center().y), Align2::LEFT_CENTER, &path_show, FontId::proportional(11.5), pal.text);
        app.ai_change_rects.push((change.path.clone(), rect));
        let hint = if change.command_only { format!("{}\n{}", change.path, t("Changed by command, cannot be undone")) } else { change.path.clone() };
        let resp = resp.on_hover_text(hint);
        if resp.clicked() {
            app.open_diff_change(&change.path);
        }
    }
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
        let name_font = FontId::proportional(12.0);
        let name_show = crate::ui::truncate_width(ui.painter(), &e.name, name_font.clone(), name_max);
        ui.painter().text(pos2(x + 31.0, rect.center().y), egui::Align2::LEFT_CENTER, name_show.clone(), name_font.clone(), col);
        // Agent-created files (from `.tea/agent-files.jsonl`) get a small primary dot.
        let agent_created = !e.is_dir && app.agent_files.contains(&e.path);
        if agent_created {
            let w = ui.painter().layout_no_wrap(name_show.clone(), name_font.clone(), col).size().x;
            let dot = pos2((x + 31.0 + w + 5.0).min(rect.right() - 5.0), rect.center().y);
            ui.painter().circle_filled(dot, 2.2, pal.primary);
        }
        let r = resp.on_hover_text(if agent_created {
            format!(
                "{}
{}",
                e.path,
                t("Created by agent")
            )
        } else {
            e.path.clone()
        });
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

/// Compact "Skill repositories" / "Plugin repositories" entry below the search box: opens
/// the shared Sources dialog scoped to this view (Skills manages only skill repositories,
/// Plugins manages only plugin repositories). Its rect is recorded per scope for the
/// headless tests.
fn repositories_entry_button(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, scope: &str) {
    let pal = app.theme.palette();
    let label = t(crate::ui::sources::scope_title_key(scope));
    let max_w = (ui.available_width() - 2.0).max(40.0);
    let shown = crate::ui::truncate_width(ui.painter(), &label, FontId::proportional(12.5), max_w);
    let resp = crate::ui::text_button(ui, pal, &shown, BtnStyle::Soft, true).on_hover_text(t(crate::ui::sources::scope_entry_tip_key(scope)));
    app.sources_entry_rects.insert(scope.to_string(), resp.rect);
    if resp.clicked() {
        app.open_sources(scope, ctx);
    }
}

/// Skills toolbar: the search box plus the scoped "Skill repositories" entry (the Settings
/// → Skills page shows its own entry above the inline toolbar instead). Drawn every frame
/// outside the list's scroll area so it stays pinned at the top of the panel.
fn skills_toolbar(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, show_repositories: bool) {
    let pal = app.theme.palette();
    let (changed, rect) = search_input(ui, pal, &mut app.skills.query, &t("Search skills…"));
    app.skills_search_rect = Some(rect);
    if changed {
        app.search_skills(ctx);
    }
    if show_repositories {
        ui.add_space(4.0);
        repositories_entry_button(app, ui, ctx, tea_workspace::sources::SCOPE_SKILLS);
    }
    ui.add_space(4.0);
}

/// Skills results body: compact rows (name + small Install button, or a small gear menu
/// once installed). Clicking the name opens the detail tab in the main column.
fn skills_results(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    if let Some(e) = &app.skills.error {
        ui.label(RichText::new(e).size(11.5).color(pal.danger));
    }
    let results = app.skills.results.clone();
    let loading = app.skills.loading;
    let results_empty = results.is_empty();
    let mut open: Option<Value> = None;
    let mut pending: Option<(String, bool)> = None; // (name, remove)
    let mut menu: Option<CatalogMenu> = None;
    for r in results {
        let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let installed = r.get("installed").and_then(|v| v.as_bool()).unwrap_or(false);
        let removable = r.get("removable").and_then(|v| v.as_bool()).unwrap_or(installed);
        let install_label = t("Install");
        let gear_tip = t("Settings");
        let action = if installed {
            if removable {
                CatalogRowAction::Gear { enabled: !loading, tip: &gear_tip }
            } else {
                CatalogRowAction::None
            }
        } else {
            CatalogRowAction::Button { label: &install_label, kind: BtnStyle::Soft, enabled: !loading, tip: "" }
        };
        let row = crate::ui::catalog_row(ui, pal, &name, action);
        app.catalog_row_rects.push((format!("skill:{name}"), row.row_rect));
        if row.opened {
            open = Some(r.clone());
        }
        if row.button_clicked && !loading {
            if installed {
                if let Some(anchor) = row.button_rect {
                    menu = Some(CatalogMenu { kind: CatalogKind::Skill, item: r.clone(), anchor });
                }
            } else {
                pending = Some((name.clone(), false));
            }
        }
        ui.add_space(3.0);
    }
    if let Some(item) = open {
        app.open_catalog_tab(CatalogKind::Skill, item);
    }
    if let Some((name, remove)) = pending {
        app.skill_action(Some(&name), None, None, remove, ctx);
    }
    if let Some(m) = menu {
        app.catalog_menu = Some(m);
    }
    crate::ui::overlays::draw_catalog_menu(app, ctx);
    if results_empty && !app.skills.loading && app.skills.error.is_none() {
        ui.label(RichText::new(t("No skills found")).size(11.5).color(pal.muted));
    }
}

/// Skills view with a pinned toolbar: the search box stays fixed at the top of the sidebar
/// while only the result cards scroll beneath it. Changing the query changes the list's id
/// salt, which resets the scroll position to the top.
pub(crate) fn draw_skills(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    skills_toolbar(app, ui, ctx, true);
    let query = app.skills.query.clone();
    let list_h = ui.available_height().max(24.0);
    let out = ui
        .scope(|ui| {
            crate::ui::solid_scroll_style(ui);
            egui::ScrollArea::vertical()
                .scroll_source(crate::ui::wheel_scroll())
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
    skills_toolbar(app, ui, ctx, false);
    skills_results(app, ui, ctx);
}

/// Plugins toolbar: the search box plus the scoped "Plugin repositories" entry (the
/// Settings → Plugins page shows its own entry above the inline toolbar instead). Drawn
/// every frame outside the list's scroll area so it stays pinned at the top of the panel.
fn plugins_toolbar(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, show_repositories: bool) {
    let pal = app.theme.palette();
    let (changed, rect) = search_input(ui, pal, &mut app.plugins.query, &t("Search plugins…"));
    app.plugins_search_rect = Some(rect);
    if changed {
        app.search_plugins(ctx);
    }
    if show_repositories {
        ui.add_space(4.0);
        repositories_entry_button(app, ui, ctx, tea_workspace::sources::SCOPE_PLUGINS);
    }
    ui.add_space(4.0);
}

/// Plugins results body: compact rows (name + small Install button, or a small gear menu
/// once installed). Clicking the name opens the detail tab in the main column.
fn plugins_results(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    if let Some(e) = &app.plugins.error {
        ui.label(RichText::new(e).size(11.5).color(pal.danger));
    }
    let results = app.plugins.results.clone();
    let loading = app.plugins.loading;
    let results_empty = results.is_empty();
    let mut open: Option<Value> = None;
    let mut install: Option<String> = None;
    let mut menu: Option<CatalogMenu> = None;
    for r in results {
        let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let installed = r.get("installed").and_then(|v| v.as_bool()).unwrap_or(false);
        let removable = r.get("removable").and_then(|v| v.as_bool()).unwrap_or(installed);
        let install_label = t("Install");
        let gear_tip = t("Settings");
        let action = if installed {
            if removable {
                CatalogRowAction::Gear { enabled: !loading, tip: &gear_tip }
            } else {
                CatalogRowAction::None
            }
        } else {
            CatalogRowAction::Button { label: &install_label, kind: BtnStyle::Soft, enabled: !loading, tip: "" }
        };
        let row = crate::ui::catalog_row(ui, pal, &name, action);
        app.catalog_row_rects.push((format!("plugin:{name}"), row.row_rect));
        if row.opened {
            open = Some(r.clone());
        }
        if row.button_clicked && !loading {
            if installed {
                if let Some(anchor) = row.button_rect {
                    menu = Some(CatalogMenu { kind: CatalogKind::Plugin, item: r.clone(), anchor });
                }
            } else {
                install = Some(name.clone());
            }
        }
        ui.add_space(3.0);
    }
    if let Some(item) = open {
        app.open_catalog_tab(CatalogKind::Plugin, item);
    }
    if let Some(name) = install {
        app.plugin_action("install", &name, ctx);
    }
    if let Some(m) = menu {
        app.catalog_menu = Some(m);
    }
    crate::ui::overlays::draw_catalog_menu(app, ctx);
    if results_empty && !app.plugins.loading && app.plugins.error.is_none() {
        ui.label(RichText::new(t("No plugins found")).size(11.5).color(pal.muted));
    }
}

/// Plugins view with a pinned toolbar: the search box stays fixed at the top of the sidebar
/// while only the result cards scroll beneath it. Changing the query changes the list's id
/// salt, which resets the scroll position to the top.
pub(crate) fn draw_plugins(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    draw_plugins_tabs(app, ui, ctx);
    match app.plugins_tab {
        PluginsTab::Agent => {
            plugins_toolbar(app, ui, ctx, true);
            let query = app.plugins.query.clone();
            let list_h = ui.available_height().max(24.0);
            let out = ui
                .scope(|ui| {
                    crate::ui::solid_scroll_style(ui);
                    egui::ScrollArea::vertical()
                        .scroll_source(crate::ui::wheel_scroll())
                        .id_salt(("plugins-list", query.as_str()))
                        .max_height(list_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| plugins_results(app, ui, ctx))
                })
                .inner;
            app.plugins_list_rect = Some(out.inner_rect);
            app.plugins_scroll_offset = out.state.offset.y;
        }
        PluginsTab::Ide => {
            ide_ext_toolbar(app, ui);
            let query = app.ide_ext.query.clone();
            let list_h = ui.available_height().max(24.0);
            let out = ui
                .scope(|ui| {
                    crate::ui::solid_scroll_style(ui);
                    egui::ScrollArea::vertical()
                        .scroll_source(crate::ui::wheel_scroll())
                        .id_salt(("ide-ext-list", query.as_str()))
                        .max_height(list_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| ide_ext_results(app, ui, ctx))
                })
                .inner;
            app.plugins_list_rect = Some(out.inner_rect);
            app.plugins_scroll_offset = out.state.offset.y;
        }
    }
}

/// Plugins view rendered inline (toolbar + list, no inner scroll area) for the Settings
/// sheet, whose page body already scrolls. Caller draws `draw_plugins_tabs` above this and
/// only calls this for the Agent plugins tab.
pub(crate) fn draw_plugins_embedded(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    plugins_toolbar(app, ui, ctx, false);
    plugins_results(app, ui, ctx);
}

// ------------------------------------------------------------------ IDE extensions (VS Code)

/// Top-level segmented control of the Plugins page: Agent plugins (`plugin.json`) and
/// IDE extensions (VS Code `package.json` + `vscode` API). Both share the same compact
/// row/detail-tab UX but load from completely separate stores, searches and actions.
pub(crate) fn draw_plugins_tabs(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let mut switch: Option<PluginsTab> = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (tab, label, key) in [(PluginsTab::Agent, "Agent plugins", "plugins_tab_agent"), (PluginsTab::Ide, "IDE extensions", "plugins_tab_ide")] {
            let active = app.plugins_tab == tab;
            let resp = crate::ui::mcp::seg_chip(ui, pal, &t(label), active);
            app.plugins_tab_rects.push((key.to_string(), resp.rect));
            if resp.clicked() && !active {
                switch = Some(tab);
            }
        }
    });
    if let Some(tab) = switch {
        app.plugins_tab = tab;
        app.catalog_menu = None;
        if tab == PluginsTab::Ide && !app.ide_ext.loaded && !app.ide_ext.loading {
            app.load_ide_extensions(ctx);
        }
    }
    ui.add_space(4.0);
}

/// Toolbar of the IDE extensions tab: client-side search box + runtime availability line.
fn ide_ext_toolbar(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    let (_, _rect) = search_input(ui, pal, &mut app.ide_ext.query, &t("Search IDE extensions…"));
    ui.add_space(2.0);
    // Until the background load reports the detected runtime, do not claim none exists.
    if app.ide_ext.loaded || !app.ide_ext.loading {
        match app.ide_ext_runtime.clone() {
            Some(rt) => {
                ui.add(egui::Label::new(RichText::new(format!("{}: {rt}", t("JavaScript runtime"))).size(11.0).color(pal.muted)).selectable(false));
            }
            None => {
                ui.add(egui::Label::new(RichText::new(t("No JavaScript runtime found (install Node.js or Bun)")).size(11.0).color(pal.warning)).wrap());
            }
        }
    }
    ui.add(egui::Label::new(RichText::new(t("Extensions stay disabled until enabled from the gear menu")).size(10.5).color(pal.muted)).wrap());
    ui.add_space(4.0);
}

/// IDE extension list body: compact rows with a small Install button for candidates found
/// in local VS Code installs, or a small gear menu (Enable/Disable/Uninstall) for installed
/// extensions. Clicking the name opens the detail tab in the main column.
fn ide_ext_results(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    if let Some(e) = &app.ide_ext.error {
        ui.label(RichText::new(e).size(11.5).color(pal.danger));
    }
    if !app.ide_ext.loaded {
        if !app.ide_ext.loading {
            app.load_ide_extensions(ctx);
        }
        ui.label(RichText::new(t("Loading")).size(11.5).color(pal.muted));
        return;
    }
    let query = app.ide_ext.query.trim().to_ascii_lowercase();
    let rows: Vec<Value> = app
        .ide_ext
        .results
        .iter()
        .filter(|r| {
            if query.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {} {}",
                r.get("id").and_then(Value::as_str).unwrap_or(""),
                r.get("name").and_then(Value::as_str).unwrap_or(""),
                r.get("description").and_then(Value::as_str).unwrap_or(""),
                r.get("author").and_then(Value::as_str).unwrap_or(""),
            );
            hay.to_ascii_lowercase().contains(&query)
        })
        .cloned()
        .collect();
    let empty = rows.is_empty();
    let mut open: Option<Value> = None;
    let mut install: Option<String> = None;
    let mut menu: Option<CatalogMenu> = None;
    for r in rows {
        let id = r.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let display = r.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let installed = r.get("installed").and_then(Value::as_bool).unwrap_or(false);
        let enabled = r.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        let install_label = t("Install");
        let gear_tip = t("Settings");
        // Candidates need no ecosystem badge (every row here is a VS Code extension);
        // only an installed-but-disabled extension carries the muted "Disabled" tag.
        let badge: Option<String> = if installed && !enabled { Some(t("Disabled")) } else { None };
        let action = if installed {
            CatalogRowAction::Gear { enabled: true, tip: &gear_tip }
        } else {
            CatalogRowAction::Button { label: &install_label, kind: BtnStyle::Soft, enabled: true, tip: "" }
        };
        let row = crate::ui::catalog_row_with_badge(ui, pal, &display, badge.as_deref(), action);
        app.catalog_row_rects.push((format!("ide-ext:{id}"), row.row_rect));
        if row.opened {
            open = Some(r.clone());
        }
        if row.button_clicked {
            if installed {
                if let Some(anchor) = row.button_rect {
                    menu = Some(CatalogMenu { kind: CatalogKind::IdeExtension, item: r.clone(), anchor });
                }
            } else {
                install = Some(id.clone());
            }
        }
        ui.add_space(3.0);
    }
    if let Some(item) = open {
        app.open_catalog_tab(CatalogKind::IdeExtension, item);
    }
    if let Some(id) = install {
        app.ide_ext_install(&id, ctx);
    }
    if let Some(m) = menu {
        app.catalog_menu = Some(m);
    }
    crate::ui::overlays::draw_catalog_menu(app, ctx);
    if empty && app.ide_ext.loaded {
        ui.label(RichText::new(t("No IDE extensions found")).size(11.5).color(pal.muted));
    }
}

/// IDE extensions tab rendered inline for the Settings sheet (page body scrolls).
pub(crate) fn draw_ide_extensions_embedded(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    if !app.ide_ext.loaded && !app.ide_ext.loading {
        app.load_ide_extensions(ctx);
    }
    ide_ext_toolbar(app, ui);
    ide_ext_results(app, ui, ctx);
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
            app.open_new_item(ctx);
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
                        // Reserve the measured widths of the two 20 px trailing icon buttons
                        // and keep the title on one truncated line (hover shows the full title)
                        // so the row stays a single 28 px band with title and buttons centred.
                        let spacing = ui.spacing().item_spacing.x;
                        let icons_w = 20.0 * 2.0 + spacing;
                        let title_max = (ui.available_width() - icons_w - spacing - 4.0).max(48.0);
                        let title_show = crate::ui::truncate_width(ui.painter(), &title, FontId::proportional(12.5), title_max);
                        let title_resp = ui.add(egui::Label::new(RichText::new(title_show.clone()).size(12.5).color(pal.text).strong()).selectable(false));
                        if title_show != title {
                            title_resp.on_hover_text(&title);
                        }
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
        app.open_item_modal(ctx, d);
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
                    // Reserve the measured status pill so the title truncates on one line
                    // (full title on hover) and the row stays a centred 28 px band.
                    let label = if title.is_empty() { id.clone() } else { title.clone() };
                    let status_label = t(&status);
                    let spacing = ui.spacing().item_spacing.x;
                    let pill_w = crate::ui::pill_width(ui, &status_label);
                    let title_max = (ui.available_width() - pill_w - spacing - 4.0).max(40.0);
                    let title_show = crate::ui::truncate_width(ui.painter(), &label, FontId::proportional(12.0), title_max);
                    let title_resp = ui.add(egui::Label::new(RichText::new(title_show.clone()).size(12.0).color(pal.text)).selectable(false));
                    if title_show != label {
                        title_resp.on_hover_text(&label);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        crate::ui::pill(ui, pal, &status_label, fg, bg, crate::ui::alpha(fg, 60));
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
                            app.open_task_steer(ctx, id.clone());
                        }
                    } else if status == "paused" {
                        if crate::ui::text_button(ui, pal, &t("Steer"), crate::ui::Btn::Soft, true).clicked() {
                            app.open_task_steer(ctx, id.clone());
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
                        let refused = app.task_cleanup_refused.as_deref() == Some(id.as_str());
                        let (label, kind) = if refused { ("Discard changes", crate::ui::Btn::Danger) } else { ("Clean up", crate::ui::Btn::DangerGhost) };
                        if crate::ui::text_button(ui, pal, &t(label), kind, true).clicked() {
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

// ------------------------------------------------------------------ chats view (full sidebar)

fn fmt_time_short(iso: &str) -> String {
    iso.get(11..16).unwrap_or("").to_string()
}

/// `LeftView::Chats`: the dedicated full-height chat-history manager opened from the
/// speech-bubble icon on the activity rail. Top: a full-width New chat action; below: the
/// scrollable list of sessions for the current workspace (active highlight, background
/// running halo, context menu with Resume / Fork / Rewind / Copy id / Delete).
fn draw_chats(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    // Full-width New chat action at the top of the view.
    let (new_rect, new_resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    let (fill, border, fg) = if new_resp.is_pointer_button_down_on() {
        (deepen(pal.primary_soft_2, pal, 0.10), pal.primary, pal.primary_ink)
    } else if new_resp.hovered() {
        (pal.primary_soft_2, pal.primary, pal.primary_ink)
    } else {
        (pal.primary_soft, pal.primary_soft_2, pal.primary_ink)
    };
    ui.painter().rect_filled(new_rect, CornerRadius::same(crate::ui::R_MD), fill);
    ui.painter().rect_stroke(new_rect, CornerRadius::same(crate::ui::R_MD), Stroke::new(1.0_f32, border), egui::StrokeKind::Inside);
    let icon_rect = Rect::from_center_size(pos2(new_rect.left() + 18.0, new_rect.center().y), vec2(15.0, 15.0));
    icons::draw(ui.painter(), icon_rect, Icon::ChatNew, fg);
    ui.painter().text(pos2(new_rect.left() + 32.0, new_rect.center().y), egui::Align2::LEFT_CENTER, t("New chat"), FontId::proportional(12.5), fg);
    hand_cursor(ui, &new_resp);
    crate::ui::accessible_button(&new_resp, t("New chat"));
    app.chats_new_rect = Some(new_rect);
    if new_resp.clicked() {
        app.new_chat();
    }
    ui.add_space(8.0);
    if let Some(e) = &app.sessions_error {
        ui.add(egui::Label::new(RichText::new(e).size(11.5).color(pal.danger)).wrap());
        ui.add_space(4.0);
    }
    let list_h = ui.available_height().max(30.0);
    let display_names = app.session_display_names();
    let mut resume: Option<String> = None;
    let mut menu: Option<SessionMenu> = None;
    let mut row_rects: Vec<(String, Rect)> = Vec::new();
    let mut more_rects: Vec<(String, Rect)> = Vec::new();
    let out = egui::ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("chats-list").max_height(list_h).auto_shrink([false, false]).show(
        ui,
        |ui| {
            if app.sessions.is_empty() && app.sessions_error.is_none() {
                ui.add(
                    egui::Label::new(
                        RichText::new(t("No sessions yet in this workspace. Send a message or start a session to create one.")).size(11.5).color(pal.muted),
                    )
                    .wrap(),
                );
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
                let (row_rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                let fill = row_fill(pal, &resp, active);
                if fill != Color32::TRANSPARENT {
                    ui.painter().rect_filled(row_rect, CornerRadius::same(crate::ui::R_SM), fill);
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
                let dot_pos = pos2(row_rect.left() + 9.0, row_rect.center().y);
                if bg_busy {
                    ui.painter().circle_filled(dot_pos, 5.5, pal.warning_soft);
                }
                ui.painter().circle_filled(dot_pos, 3.0, dot_col);
                // Row title: user rename / agent-summarised title, else `session-N` by
                // creation order. The first prompt and the raw id stay in the tooltip.
                let title = display_names.get(&id).cloned().unwrap_or_else(|| id.clone());
                crate::ui::accessible_button(&resp, format!("{} {}", t("Open chat"), title));
                let last_seq = s.get("last_seq").and_then(|v| v.as_u64()).unwrap_or(1);
                // Reserve the right edge for the "..." actions button; the timestamp sits
                // just to its left and the title is truncated to the pixels that remain
                // (so long CJK titles never run under the time / button).
                let more_rect = Rect::from_min_size(pos2(row_rect.right() - 28.0, row_rect.center().y - 11.0), vec2(22.0, 22.0));
                ui.painter().text(
                    pos2(more_rect.left() - 4.0, row_rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    time.clone(),
                    FontId::proportional(10.0),
                    pal.muted,
                );
                let time_w = ui.painter().layout_no_wrap(time, FontId::proportional(10.0), pal.muted).size().x;
                let title_max = (more_rect.left() - 4.0 - time_w - 6.0 - (row_rect.left() + 20.0)).max(16.0);
                let shown = crate::ui::truncate_width(ui.painter(), &title, FontId::proportional(12.0), title_max);
                ui.painter().text(
                    pos2(row_rect.left() + 20.0, row_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    shown,
                    FontId::proportional(12.0),
                    if active || resp.hovered() || resp.is_pointer_button_down_on() { pal.text } else { pal.text_2 },
                );
                let more = ui.interact(more_rect, ui.id().with(("sess-more", id.as_str())), Sense::click());
                row_rects.push((id.clone(), row_rect));
                more_rects.push((id.clone(), more_rect));
                crate::ui::paint_icon_button(ui, pal, more_rect, &more, Icon::More, false, &t("Session actions"));
                let more = more.on_hover_text(t("Session actions"));
                let hint = if prompt.is_empty() { format!("{title}\n{id}") } else { format!("{title}\n{prompt}\n{id}") };
                let resp = resp.on_hover_text(hint);
                if more.clicked() {
                    menu = Some(SessionMenu { id: id.clone(), last_seq, x: more_rect.left(), y: row_rect.bottom(), opened_at: ctx.input(|i| i.time) });
                } else if resp.clicked() {
                    // Clicking the chat that is already open is a no-op: it must never
                    // cancel a running turn or re-attach a sidecar onto itself.
                    let same_active = active || (app.connecting && app.state.session_id.as_deref() == Some(id.as_str()));
                    if !same_active {
                        resume = Some(id.clone());
                    }
                } else if resp.secondary_clicked() {
                    if let Some(p) = resp.interact_pointer_pos() {
                        menu = Some(SessionMenu { id: id.clone(), last_seq, x: p.x, y: p.y, opened_at: ctx.input(|i| i.time) });
                    }
                }
            }
        },
    );
    app.chats_list_rect = Some(out.inner_rect);
    app.chats_row_rects = row_rects;
    app.chats_more_rects = more_rects;
    if let Some(id) = resume {
        app.start_session(Some(id), ctx);
    }
    if let Some(m) = menu {
        app.session_menu = Some(m);
    }
}
