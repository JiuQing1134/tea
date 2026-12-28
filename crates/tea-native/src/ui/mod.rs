//! UI rendering for the native Tea app: self-drawn title bar (brand, File / Edit /
//! Run / Help menus, embedded global search box with its results dropdown, sidebar toggle,
//! window controls), the left activity rail (Skills / Plugins / Files / Source Control /
//! Items / Memory icons pinned under the brand wordmark + the settings gear at the bottom), the
//! left sidebar (active view + bottom chat history with its New chat "+"), chat / editor
//! main area, the independent debug window (immediate viewport), settings hub and the small
//! dialogs / modals.

pub mod chat;
pub mod debug;
pub mod editor;
pub mod markdown;
pub mod menu;
pub mod overlays;
pub mod settings;
pub mod sidebar;
pub mod sources;
pub mod title_search;
pub mod titlebar;

use eframe::egui::{
    self, pos2, vec2, Color32, CornerRadius, CursorIcon, FontId, Key, Margin, Modifiers, Rect, Response, RichText, Sense, Stroke, Ui, UiBuilder, Vec2,
};
use std::time::Duration;

use crate::app::NativeApp;
use crate::i18n::t;
use crate::icons::{self, Icon};
use crate::theme::Palette;

pub const TITLEBAR_H: f32 = 36.0;
/// Corner radius scale (a consistent rounded language across every surface).
pub const R_XS: u8 = 6;
pub const R_SM: u8 = 8;
pub const R_MD: u8 = 10;
pub const R_LG: u8 = 12;
pub const R_XL: u8 = 14;
pub const R_XXL: u8 = 18;
/// Horizontal padding a `text_field` adds around its text (8 px on each side), so callers
/// computing a row width subtract it from the outer width they want the box to occupy.
pub const FIELD_PAD_X: f32 = 16.0;

// ------------------------------------------------------------------ small painting helpers

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()), lerp(a.a(), b.a()))
}

pub fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// The app's standard single-line text field: 28 px tall (same as `text_button`), 8/5 px
/// padding, 12.5 px proportional or 12 px monospace text and a matching hint. Every form
/// input uses this so boxes, button heights and type sizes stay in proportion. The
/// `min_size` pins the outer height to 28 px — the font row height alone would make a
/// monospace field ~24 px, visibly shorter than the button beside it.
pub fn text_field(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str, width: f32, mono: bool) -> Response {
    let font = if mono { FontId::monospace(12.0) } else { FontId::proportional(12.5) };
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(RichText::new(hint).size(12.0).color(pal.placeholder))
            .desired_width(width)
            .font(font)
            .text_color(pal.text)
            .margin(Margin::symmetric(8, 5))
            .min_size(Vec2::new(0.0, 28.0))
            .vertical_align(egui::Align::Center),
    )
}

/// Width a `text_button` needs for `label` (measured text + 2 × button padding; egui's
/// Button allocates the padding but not the stroke), so a row can give the remaining width
/// to a text field without clipping in any language.
pub fn button_width(ui: &Ui, label: &str) -> f32 {
    let tw = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(12.5), Color32::WHITE).size().x;
    tw + 2.0 * ui.spacing().button_padding.x
}

/// Side-panel scroll areas use solid scroll bars: they reserve their own gutter instead of
/// floating over the content, so right-aligned buttons and fields never sit underneath the
/// bar (which would swallow clicks near their right edge).
pub fn solid_scroll_style(ui: &mut Ui) {
    ui.style_mut().spacing.scroll = egui::style::ScrollStyle::solid();
}

/// A compact vector icon button with hover / active painting.
pub fn icon_button(ui: &mut Ui, pal: &Palette, icon: Icon, size: f32, active: bool, tooltip: impl AsRef<str>) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let tip = tooltip.as_ref();
    paint_icon_button(ui, pal, rect, &resp, icon, active, tip);
    if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

pub fn paint_icon_button(ui: &Ui, pal: &Palette, rect: Rect, resp: &Response, icon: Icon, active: bool, label: &str) {
    paint_icon_button_rotated(ui, pal, rect, resp, icon, active, label, 0.0);
}

/// `paint_icon_button` with the glyph rotated `angle` radians clockwise around its centre.
fn paint_icon_button_rotated(ui: &Ui, pal: &Palette, rect: Rect, resp: &Response, icon: Icon, active: bool, label: &str, angle: f32) {
    accessible_button(resp, if label.is_empty() { "Button" } else { label });
    let bg = if active {
        pal.selected
    } else if resp.hovered() {
        pal.surface_3
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(R_SM), bg);
    }
    let col = if active {
        pal.primary_ink
    } else if resp.hovered() {
        pal.text
    } else {
        pal.text_2
    };
    let sz = (rect.width() * 0.62).round().clamp(13.0, 20.0);
    let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(sz));
    if angle == 0.0 {
        icons::draw(ui.painter(), icon_rect, icon, col);
    } else {
        icons::draw_rotated(ui.painter(), icon_rect, icon, col, angle);
    }
}

/// Duration (seconds) of the click-feedback spin on `refresh_icon_button`.
const REFRESH_SPIN_SECS: f64 = 0.7;
/// Full turns the glyph makes during the click-feedback spin (whole turns so the glyph
/// lands upright again when the animation ends).
const REFRESH_SPIN_TURNS: f32 = 2.0;

/// A refresh (`Icon::Refresh`) icon button that spins its glyph with an ease-out animation
/// for ~0.7 s after every click, so even synchronous refreshes give immediate visual
/// feedback. The animation state lives in egui temp data keyed by `spin_key`, so every
/// button needs a distinct, stable key. While spinning it keeps requesting repaints.
pub fn refresh_icon_button(ui: &mut Ui, pal: &Palette, size: f32, tooltip: impl AsRef<str>, spin_key: impl std::hash::Hash) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let tip = tooltip.as_ref();
    let spin_id = egui::Id::new(("tea-refresh-spin", spin_key));
    let ctx = ui.ctx().clone();
    let now = ctx.input(|i| i.time);
    if resp.clicked() {
        ctx.data_mut(|d| d.insert_temp(spin_id, now));
    }
    let mut angle = 0.0_f32;
    if let Some(start) = ctx.data(|d| d.get_temp::<f64>(spin_id)) {
        let elapsed = now - start;
        if (0.0..REFRESH_SPIN_SECS).contains(&elapsed) {
            let p = (elapsed / REFRESH_SPIN_SECS) as f32;
            let eased = 1.0 - (1.0 - p).powi(3);
            // Negative angle = counterclockwise, matching the Refresh glyph's arrowhead.
            angle = -eased * REFRESH_SPIN_TURNS * std::f32::consts::TAU;
            ctx.request_repaint();
        } else {
            ctx.data_mut(|d| d.remove::<f64>(spin_id));
        }
    }
    paint_icon_button_rotated(ui, pal, rect, &resp, Icon::Refresh, false, tip, angle);
    if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

/// Attach a button role/name to a self-drawn interactive response. Native
/// egui widgets already publish their own WidgetInfo; this covers custom chrome.
pub fn accessible_button(response: &Response, label: impl Into<String>) {
    let label = label.into();
    response.widget_info(move || egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label.clone()));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    Primary,
    Soft,
    Ghost,
    Danger,
    DangerGhost,
    Subtle,
}

pub fn btn_colors(pal: &Palette, kind: Btn) -> (Color32, Color32, Color32) {
    match kind {
        Btn::Primary => (pal.primary, Color32::WHITE, pal.primary),
        Btn::Soft => (pal.primary_soft, pal.primary_ink, pal.primary_soft_2),
        Btn::Ghost => (pal.surface, pal.text_2, pal.border),
        Btn::Danger => (pal.danger, if pal.dark { pal.canvas } else { Color32::WHITE }, pal.danger),
        Btn::DangerGhost => (pal.danger_soft, pal.danger, pal.danger_soft),
        Btn::Subtle => (Color32::TRANSPARENT, pal.text_2, Color32::TRANSPARENT),
    }
}

/// A compact styled text button (12.5px, 8px corner radius).
pub fn text_button(ui: &mut Ui, pal: &Palette, label: &str, kind: Btn, enabled: bool) -> Response {
    let (fill, fg, border) = btn_colors(pal, kind);
    let text = RichText::new(label).size(12.5).color(if enabled { fg } else { pal.muted });
    let btn = egui::Button::new(text).fill(fill).stroke(Stroke::new(1.0_f32, border)).corner_radius(CornerRadius::same(R_SM)).min_size(vec2(0.0, 28.0));
    ui.add_enabled(enabled, btn)
}

pub fn pill(ui: &mut Ui, _pal: &Palette, text: &str, fg: Color32, bg: Color32, border: Color32) -> Response {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(11.0).color(fg)).selectable(false));
        })
        .response
}

/// Truncate a single-line string so its rendered width fits `max_w` pixels (adds `…`),
/// measured with the same font the caller paints with — prevents text running under
/// neighbouring right-aligned controls.
pub fn truncate_width(painter: &egui::Painter, s: &str, font: FontId, max_w: f32) -> String {
    let flat: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
    if max_w <= 0.0 {
        return String::new();
    }
    let full = painter.layout_no_wrap(flat.clone(), font.clone(), Color32::WHITE);
    if full.size().x <= max_w {
        return flat;
    }
    let ell_w = painter.layout_no_wrap("…".to_string(), font.clone(), Color32::WHITE).size().x;
    let mut out = String::new();
    let mut w = 0.0_f32;
    for ch in flat.chars() {
        let cw = painter.layout_no_wrap(ch.to_string(), font.clone(), Color32::WHITE).size().x;
        if w + cw + ell_w > max_w {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Truncate a single-line string to at most `max_chars` characters (adds …).
pub fn truncate(s: &str, max_chars: usize) -> String {
    let flat: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
    if flat.chars().count() <= max_chars {
        flat
    } else if max_chars <= 1 {
        "…".to_string()
    } else {
        let mut out: String = flat.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

pub fn short_id(id: &str, n: usize) -> String {
    id.chars().take(n).collect()
}

// ------------------------------------------------------------------ top-level frame

pub fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    // Before this frame draws/raises any window: on a pointer press remember whether the
    // settings sheet was in front. Pressing anything in the main window raises the main
    // window, so the rail gear must know the pre-press order to decide between closing
    // settings (it was already in front) and bringing it back to the front.
    if ctx.input(|i| i.pointer.any_pressed()) {
        app.settings_front_on_press = app.settings_open && overlays::window_is_front(app, ctx, "settings");
    }
    // Used to decide whether a click this frame lands outside an already-open title-bar menu.
    let menu_was_open = app.menu_open.is_some();
    // Menus must not steal keyboard focus from the editor: egui surrenders TextEdit focus
    // on any outside click, so while a menu is open restore the last focused widget
    // (Edit → Undo / Redo / Cut / Copy / Paste / Select all rely on it).
    if app.menu_open.is_some() || app.focus_restore {
        if let Some(id) = app.last_text_focus {
            if ctx.memory(|m| m.focused()).is_none() {
                ctx.memory_mut(|m| m.request_focus(id));
            }
        }
        app.focus_restore = false;
    }
    if !app.pending_edit_keys.is_empty() {
        let events = std::mem::take(&mut app.pending_edit_keys);
        ctx.input_mut(|i| i.events.extend(events));
    }
    if app.theme_applied != Some(app.theme) {
        app.theme.palette().install(ctx);
        app.theme_applied = Some(app.theme);
    }
    while let Ok(msg) = app.rx.try_recv() {
        app.handle_msg(msg, ctx);
    }
    // Dropping image files onto the window attaches them to the composer.
    let dropped: Vec<std::path::PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
    for path in dropped {
        if crate::images::is_image_path(&path) && app.attach_image_file(&path, ctx) {
            app.state.toast("info", format!("{}: {}", crate::i18n::t("Image attached"), path.display()));
        }
    }
    // Retry a queued/deferred request that the sidecar rejected mid-turn-end (hooks
    // still finishing): drain again shortly until the active turn is released.
    if let Some(at) = app.drain_retry_at {
        let now = std::time::Instant::now();
        if now >= at {
            app.drain_retry_at = None;
            app.drain_queued();
        } else {
            ctx.request_repaint_after(at.saturating_duration_since(now));
        }
    }
    // Intercept OS close requests (Alt+F4 / taskbar close) when manual editor
    // edits exist. The custom title-bar close button calls
    // `request_window_close` directly for the same confirmation flow.
    if ctx.input(|i| i.viewport().close_requested()) {
        let dirty = app.dirty_file_paths();
        if !dirty.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if app.close_confirm.is_none() {
                app.close_confirm = Some(crate::app::CloseConfirm { intent: crate::app::CloseIntent::App, paths: dirty });
                overlays::raise_window(ctx, "close-confirm");
            }
        }
    }
    app.pump();
    // Enforce the per-turn wall-clock limit (cancels a running turn when exceeded).
    app.check_turn_timeout(ctx);
    // Debug (DAP) worker snapshot: repaint while a launch/continue is pending.
    if app.poll_debug() {
        ctx.request_repaint_after(Duration::from_millis(80));
    }
    // Toasts dismiss themselves after a few seconds.
    if !app.state.toasts.is_empty() {
        app.state.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(5));
        if !app.state.toasts.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
    }
    // Debounced title-bar search (runs 100 ms after the last keystroke).
    let search_due = app.search.pending && app.search.last_change.map(|t| t.elapsed() >= Duration::from_millis(100)).unwrap_or(true);
    if search_due {
        app.search.pending = false;
        app.run_search(ctx);
    }
    let changes_due = app.changes.pending && app.changes.last_change.map(|t| t.elapsed() >= Duration::from_millis(30)).unwrap_or(true);
    if changes_due {
        app.changes.pending = false;
        app.refresh_changes(ctx);
    }
    if app.search.pending || app.changes.pending {
        ctx.request_repaint_after(Duration::from_millis(45));
    }

    handle_shortcuts(app, ctx);

    let pal = app.theme.palette();
    // The main desktop surface is itself a reorderable window (`Order::Middle`), just like
    // the settings sheet and the floating dialogs: clicking any visible part of the main UI
    // raises it above the floating windows (which stay open underneath), and clicking a
    // floating window (or opening/focusing it from an entry point) raises that window back
    // above the main surface.
    let screen = ctx.content_rect();
    let full = Rect::from_min_size(screen.min, screen.size());
    egui::Area::new(egui::Id::new("main-window")).order(egui::Order::Middle).fixed_pos(screen.min).movable(false).constrain(false).show(ctx, |ui| {
        ui.set_min_size(full.size());
        ui.painter().rect_filled(full, 0.0, pal.canvas);
        let title_rect = Rect::from_min_size(full.min, vec2(full.width(), TITLEBAR_H));
        ui.scope_builder(UiBuilder::new().max_rect(title_rect), |ui| {
            titlebar::draw(app, ui, title_rect, ctx);
        });
        let body = Rect::from_min_max(pos2(full.min.x, full.min.y + TITLEBAR_H), full.max);
        draw_body(app, ui, body, ctx);
    });

    // Independent OS debug window (eframe immediate viewport): the debug panel moved out
    // of the deleted right sidebar. Closing it only flips `debug_window_open`; the debug
    // worker thread and breakpoints stay alive and the menu can re-open it.
    if app.debug_window_open {
        let title = format!("Tea — {}", t("Debug"));
        let mut closed = false;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("tea-debug-window"),
            egui::ViewportBuilder::default().with_title(title).with_inner_size([340.0, 660.0]).with_min_inner_size([280.0, 360.0]).with_resizable(true),
            |ctx, _class| {
                let pal = app.theme.palette();
                egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.sidebar)).show(ctx, |ui| {
                    crate::ui::debug::draw(app, ui, ctx);
                });
                if ctx.input(|i| i.viewport().close_requested()) {
                    closed = true;
                }
            },
        );
        if closed {
            app.debug_window_open = false;
            ctx.request_repaint();
        }
    }

    overlays::draw(app, ctx);
    settings::draw(app, ctx);
    overlays::draw_approval_modal(app, ctx);
    window_edges(ctx);

    // Remember the focused widget so Edit-menu commands can restore it after egui's
    // click-outside focus surrender.
    if let Some(id) = ctx.memory(|m| m.focused()) {
        app.last_text_focus = Some(id);
    }

    // Click outside an open title-bar menu closes it (clicks on the menu titles or the
    // popup are handled by the title bar / popup itself).
    if menu_was_open && app.menu_open.is_some() {
        let click = ctx.input(|i| i.pointer.any_click().then(|| i.pointer.latest_pos()).flatten());
        if let Some(p) = click {
            let on_title = app.menu_title_rects.iter().any(|(_, r)| r.contains(p));
            let on_popup = app.menu_popup_rect.map(|r| r.contains(p)).unwrap_or(false);
            if !on_title && !on_popup {
                app.menu_open = None;
            }
        }
    }

    // Clicking outside the title-bar search box / its dropdown dismisses the dropdown.
    if !app.search.hide_dropdown {
        if let (Some(box_rect), Some(dd)) = (app.search.anchor, app.search.dropdown) {
            let click = ctx.input(|i| i.pointer.any_click().then(|| i.pointer.latest_pos()).flatten());
            if let Some(p) = click {
                if !box_rect.expand(2.0).contains(p) && !dd.contains(p) {
                    app.search.hide_dropdown = true;
                }
            }
        }
    }
}

fn handle_shortcuts(app: &mut NativeApp, ctx: &egui::Context) {
    // Global shortcuts are suspended only while a blocking modal is open (the fail-closed
    // approval gate and the unsaved-close confirmation). Floating dialogs/editors/detail
    // windows are non-modal: they can stay open while the main UI keeps working.
    let modal_open = !app.state.pending_approvals.is_empty() || app.close_confirm.is_some();
    let search_focused = app.search.focused || app.search.box_id.map(|id| ctx.memory(|memory| memory.has_focus(id))).unwrap_or(false);
    // A focused search box owns Escape so Enter/Escape don't dismiss the
    // dropdown through two competing handlers. Open modals take precedence.
    let consume_global_escape = !(search_focused && !modal_open);
    let (quick, quick_sym, find_files, problems, save, side, term, escape, settings_key, dbg_f5, dbg_stop, dbg_next, dbg_in, dbg_out) = ctx.input_mut(|i| {
        (
            i.consume_key(Modifiers::COMMAND, Key::P),
            i.consume_key(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::O),
            i.consume_key(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::F),
            i.consume_key(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::M),
            i.consume_key(Modifiers::COMMAND, Key::S),
            i.consume_key(Modifiers::COMMAND, Key::B),
            i.consume_key(Modifiers::COMMAND, Key::Backtick),
            consume_global_escape && i.consume_key(Modifiers::NONE, Key::Escape),
            i.consume_key(Modifiers::COMMAND, Key::Comma),
            // Debug shortcuts: F5 start/continue, Shift+F5 stop, F10 next,
            // F11 step in, Shift+F11 step out.
            i.consume_key(Modifiers::NONE, Key::F5),
            i.consume_key(Modifiers::SHIFT, Key::F5),
            i.consume_key(Modifiers::NONE, Key::F10),
            i.consume_key(Modifiers::NONE, Key::F11),
            i.consume_key(Modifiers::SHIFT, Key::F11),
        )
    });
    if escape {
        if app.close_confirm.take().is_some() {
            // Cancel the unsaved-changes confirmation only.
        } else if app.task_diff.take().is_some() {
            // Dismiss the task diff sheet.
        } else if app.task_steer.take().is_some() {
            // Dismiss the steering sheet.
        } else if app.profile_draft.take().is_some() {
            // The provider editor guarantees no partial data was saved.
        } else if app.item_modal.take().is_some() {
            // Cancel item editing.
        } else if app.branch_dialog.take().is_some() {
            // Cancel fork/rewind.
        } else if app.prompt_draft.take().is_some() {
            // Cancel the prompt editor.
        } else if app.skills.detail.take().is_some() || app.plugins.detail.take().is_some() {
            // Close the skill / plugin detail window.
            app.plugins.detail = None;
        } else if app.menu_open.take().is_some() {
            // Close the open title-bar menu.
        } else if app.dialog.take().is_some() {
            // Close the active dialog (SessionDefaults / Trust / HostStatus / Problems / EventsOutput).
        } else if app.settings_open {
            app.settings_open = false;
        } else if app.model_popup || app.ws_popup || app.ctx_popup || app.subagent_popup || app.policy_popup || app.session_menu.is_some() {
            // Close any open composer popover first.
            app.model_popup = false;
            app.ws_popup = false;
            app.ctx_popup = false;
            app.subagent_popup = false;
            app.policy_popup = false;
            app.session_menu = None;
        } else if !modal_open && app.state.is_busy() && !app.connecting {
            // Esc stops the running turn; anything queued is sent when it ends.
            app.cancel_turn();
        } else if !modal_open && !app.queued_prompts.is_empty() {
            // Esc sends the next queued message right away (when the session is idle).
            app.drain_queued();
        }
    }
    if modal_open {
        return;
    }
    if settings_key {
        if app.settings_open && overlays::window_is_front(app, ctx, "settings") {
            app.settings_open = false;
        } else {
            if !app.settings_open {
                app.settings_page = crate::app::SettingsPage::Appearance;
            }
            app.settings_open = true;
            app.refresh_profiles();
            app.refresh_trust();
            overlays::raise_window(ctx, "settings");
        }
    }
    // Ctrl+P (go to file), Ctrl+Shift+O (go to symbol) and Ctrl+Shift+F (find) all focus
    // the same command box but restrict its visible/navigable result scope.
    if quick || quick_sym || find_files {
        app.search.scope = if quick {
            crate::app::SearchScope::Files
        } else if quick_sym {
            crate::app::SearchScope::Symbols
        } else {
            crate::app::SearchScope::Content
        };
        app.search.focus = true;
        app.search.hide_dropdown = false;
        app.search.active = 0;
    }
    if problems {
        toggle_problems(app, ctx);
    }
    if save {
        app.save_active_file();
    }
    if side {
        app.sidebar_open = !app.sidebar_open;
        app.save_settings();
    }
    if term {
        app.open_external_terminal();
    }
    if dbg_f5 || dbg_stop || dbg_next || dbg_in || dbg_out {
        debug_shortcut(app, dbg_f5, dbg_stop, dbg_next, dbg_in, dbg_out);
    }
}

/// F5 / Shift+F5 / F10 / F11 / Shift+F11 — start/continue, stop, next, step
/// in, step out. Keyed off the active debug session state. Shared with the Run menu.
pub(crate) fn debug_shortcut(app: &mut NativeApp, f5: bool, stop: bool, next: bool, step_in: bool, step_out: bool) {
    let state = app.debug_state.get("state").and_then(|v| v.as_str()).unwrap_or("idle").to_string();
    let has = app.debug_state.get("active_id").and_then(|v| v.as_str()).is_some();
    if f5 {
        if has && state == "stopped" {
            app.debug_action("continue", None);
        } else if !has || state == "exited" {
            app.debug_launch();
        }
    }
    if stop && has {
        let sid = app.debug_active_session();
        app.debug_action("terminate", sid);
    }
    if state == "stopped" {
        if next {
            app.debug_action("next", None);
        }
        if step_in {
            app.debug_action("step_in", None);
        }
        if step_out {
            app.debug_action("step_out", None);
        }
    }
}

/// Pointer position while the widget `handle_id` is being dragged (egui computes the drag
/// state at the start of the frame). Splitter drags read this BEFORE laying out the frame
/// so the boundary follows the cursor 1:1 in the same frame, instead of applying a
/// one-frame-late `drag_delta` after the old layout has already been drawn. Also keeps
/// repainting at display rate while the drag is active so fast mouse moves stay in sync.
pub(crate) fn dragging_pointer(ctx: &egui::Context, handle_id: egui::Id) -> Option<egui::Pos2> {
    if ctx.is_being_dragged(handle_id) {
        ctx.request_repaint();
        ctx.input(|i| i.pointer.latest_pos().or_else(|| i.pointer.interact_pos()))
    } else {
        None
    }
}

/// Ctrl+Shift+M / Run → Problems…: toggle the Problems dialog.
pub fn toggle_problems(app: &mut NativeApp, ctx: &egui::Context) {
    use crate::app::{ActivityTab, Dialog};
    if app.dialog == Some(Dialog::Problems) {
        if overlays::window_is_front(app, ctx, "dialog-problems") {
            app.dialog = None;
        } else {
            // Open but covered by the main window / another window: bring it back to front.
            overlays::raise_window(ctx, "dialog-problems");
        }
    } else {
        app.dialog = Some(Dialog::Problems);
        app.dialog_tab = ActivityTab::Problems;
        overlays::raise_window(ctx, "dialog-problems");
    }
}

fn draw_body(app: &mut NativeApp, ui: &mut Ui, body: Rect, ctx: &egui::Context) {
    // The viewport minimum is 1000 px. Keep the compact drawer layout
    // reachable at that minimum instead of using a threshold the window can
    // never cross.
    let narrow = body.width() <= 1000.0;
    let avail = body.width();
    // The activity rail is pinned to the far-left edge right under the brand wordmark (like an
    // editor's activity bar). It stays visible when the sidebar itself is collapsed, so its
    // icons (Skills · Plugins · Files · Source Control · Items · Memory + settings gear) are
    // always one click away.
    let rail_w = sidebar::RAIL_W;
    let rail_rect = Rect::from_min_max(pos2(body.min.x, body.min.y), pos2(body.min.x + rail_w, body.max.y));
    ui.scope_builder(UiBuilder::new().max_rect(rail_rect), |ui| {
        sidebar::draw_rail(app, ui, rail_rect, ctx);
    });

    let side_max = 360.0_f32.min((avail - rail_w - 380.0).max(184.0)).max(184.0);
    let mut side_w = if app.sidebar_open { app.side_w.clamp(184.0, 360.0).min((avail - rail_w - 380.0).max(184.0)) } else { 0.0 };
    let mut main_left = body.min.x + rail_w;
    let main_right = body.max.x;
    let side_resize_id = egui::Id::new("tea-resize-side");

    if !narrow {
        if app.sidebar_open && side_w > 0.0 {
            // Track the pointer 1:1 before laying out the sidebar and main column, so the
            // divider is drawn at the cursor position in the same frame (no drag_delta lag).
            if let Some(p) = dragging_pointer(ctx, side_resize_id) {
                side_w = (p.x - main_left).clamp(184.0, side_max);
                app.side_w = side_w;
            }
            let side_rect = Rect::from_min_max(pos2(main_left, body.min.y), pos2(main_left + side_w, body.max.y));
            ui.scope_builder(UiBuilder::new().max_rect(side_rect), |ui| {
                sidebar::draw(app, ui, side_rect, ctx);
            });
            let rz = Rect::from_min_max(pos2(main_left + side_w - 3.0, body.min.y), pos2(main_left + side_w + 3.0, body.max.y));
            let resp = ui.interact(rz, side_resize_id, Sense::click_and_drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(CursorIcon::ResizeColumn);
                let pal = app.theme.palette();
                ui.painter().rect_filled(Rect::from_min_max(pos2(rz.center().x - 0.5, rz.top()), pos2(rz.center().x + 0.5, rz.bottom())), 0, pal.primary);
            }
            if resp.double_clicked() {
                side_w = 240.0_f32.clamp(184.0, side_max);
                app.side_w = side_w;
                app.save_settings();
            }
            if resp.drag_stopped() {
                app.save_settings();
            }
            main_left += side_w;
        }
        let main_rect = Rect::from_min_max(pos2(main_left, body.min.y), pos2(main_right.max(main_left + 100.0).min(body.max.x), body.max.y));
        ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
            draw_main(app, ui, main_rect, ctx);
        });
    } else {
        // Narrow layout: rail + sidebar drawer overlay + chat/editor full width.
        let main_rect = Rect::from_min_max(pos2(main_left, body.min.y), body.max);
        ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
            draw_main(app, ui, main_rect, ctx);
        });
        if app.sidebar_open {
            let w = app.side_w.clamp(200.0, 320.0).min(body.width() - rail_w - 20.0).max(200.0);
            let sr = Rect::from_min_max(pos2(main_left, body.min.y), pos2(main_left + w, body.max.y));
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(body.min.x + rail_w, body.min.y), pos2((sr.right() + 16.0).min(body.max.x), body.max.y)),
                0,
                Color32::from_black_alpha(24),
            );
            ui.scope_builder(UiBuilder::new().max_rect(sr), |ui| {
                sidebar::draw(app, ui, sr, ctx);
            });
        }
    }
}

/// Main column: top bar (title + tabs) + content (chat / editor).
fn draw_main(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    // Subtle top gradient like the web UI (canvas-top → canvas over 240px).
    let top_h = 240.0_f32.min(rect.height());
    if pal.canvas_top != pal.canvas {
        let steps = 24;
        for i in 0..steps {
            let t = i as f32 / steps as f32;
            let col = mix(pal.canvas_top, pal.canvas, t);
            let y0 = rect.top() + top_h * (i as f32 / steps as f32);
            let y1 = rect.top() + top_h * ((i + 1) as f32 / steps as f32);
            ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), y0), pos2(rect.right(), y1 + 0.5)), 0, col);
        }
        ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), rect.top() + top_h), rect.max), 0, pal.canvas);
    }
    let topbar_h = 48.0;
    let top_rect = Rect::from_min_size(rect.min, vec2(rect.width(), topbar_h));
    ui.scope_builder(UiBuilder::new().max_rect(top_rect), |ui| {
        chat::draw_topbar(app, ui, top_rect, ctx);
    });
    let content = Rect::from_min_max(pos2(rect.left(), rect.top() + topbar_h), rect.max);
    ui.scope_builder(UiBuilder::new().max_rect(content), |ui| match app.active_tab.as_str() {
        "agent" => chat::draw_chat(app, ui, content, ctx),
        _ => {
            if app.tabs.iter().any(|t| t.id == app.active_tab && t.kind == crate::app::TabKind::File) {
                editor::draw_editor(app, ui, content, ctx);
            } else {
                chat::draw_chat(app, ui, content, ctx);
            }
        }
    });
}

/// Which window edge (if any) the pointer is over for undecorated-window resizing.
///
/// Only LEFT, RIGHT and BOTTOM have 5 px resize bands. The TOP band is intentionally excluded:
/// it is reserved for the title bar's drag-to-move region, so pressing/gripping the very top
/// of the window must reach the title bar's `StartDrag`, not start a north resize. winit 0.30
/// removes `WS_SIZEBOX` for undecorated windows and provides no `NCHITTEST` border, so this
/// helper is the only edge-resize path. Corner precedence: bottom+left => SouthWest,
/// bottom+right => SouthEast; top-left within 5 px of the left edge => West and top-right =>
/// East (no north component).
pub(crate) fn edge_resize_dir(pointer: egui::Pos2, screen: Rect) -> Option<egui::ResizeDirection> {
    use egui::ResizeDirection as D;
    const EDGE: f32 = 5.0;
    if !screen.contains(pointer) {
        return None;
    }
    let l = pointer.x - screen.left() < EDGE;
    let r = screen.right() - pointer.x < EDGE;
    let b = screen.bottom() - pointer.y < EDGE;
    match (l, r, b) {
        (true, _, true) => Some(D::SouthWest),
        (_, true, true) => Some(D::SouthEast),
        (true, _, _) => Some(D::West),
        (_, true, _) => Some(D::East),
        (_, _, true) => Some(D::South),
        _ => None,
    }
}

/// Undecorated-window edge resizing (Windows/Linux). macOS keeps its native traffic
/// lights and resize behaviour through the overlay-style title bar.
fn window_edges(ctx: &egui::Context) {
    if cfg!(target_os = "macos") {
        return;
    }
    let (maximized, screen, pointer, pressed) =
        ctx.input(|i| (i.viewport().maximized.unwrap_or(false), i.content_rect(), i.pointer.hover_pos(), i.pointer.primary_pressed()));
    if maximized {
        return;
    }
    let Some(p) = pointer else { return };
    let Some(dir) = edge_resize_dir(p, screen) else { return };
    use egui::ResizeDirection as D;
    ctx.set_cursor_icon(match dir {
        D::NorthWest | D::SouthEast => CursorIcon::ResizeNwSe,
        D::NorthEast | D::SouthWest => CursorIcon::ResizeNeSw,
        D::North | D::South => CursorIcon::ResizeVertical,
        _ => CursorIcon::ResizeHorizontal,
    });
    if pressed {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}
