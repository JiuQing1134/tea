//! Dropdown for the title-bar global search box: one query, results grouped by
//! priority (files → symbols → text content → past sessions) with keyboard
//! navigation (↑/↓ select, Enter opens, Esc clears).

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, Ui};

use crate::app::{NativeApp, SearchScope};
use crate::i18n::t;
use crate::icons::{self, Icon};
use crate::theme::Palette;

const MAX_FILES: usize = 8;
const MAX_SYMBOLS: usize = 5;
const MAX_CONTENT: usize = 5;
const MAX_SESSIONS: usize = 3;
/// Tallest the dropdown gets before the result list scrolls.
const MAX_DROPDOWN_H: f32 = 420.0;

/// One selectable dropdown hit.
#[derive(Clone, Debug)]
pub enum Hit {
    File(String),
    Symbol { path: String, line: usize, col: usize },
    Content { path: String, line: usize, col: usize },
    Session(String),
}

/// Flattened keyboard-navigable hits, in display (priority) order.
pub fn hits(app: &NativeApp) -> Vec<Hit> {
    let mut out = Vec::new();
    if matches!(app.search.scope, SearchScope::All | SearchScope::Files) {
        for f in app.search.file_results.iter().take(MAX_FILES) {
            if let Some(p) = f.get("path").and_then(|v| v.as_str()) {
                out.push(Hit::File(p.to_string()));
            }
        }
    }
    if matches!(app.search.scope, SearchScope::All | SearchScope::Symbols) {
        for s in app.search.symbol_results.iter().take(MAX_SYMBOLS) {
            out.push(Hit::Symbol {
                path: s.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                line: s.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as usize,
                col: s.get("col").and_then(|v| v.as_u64()).unwrap_or(1) as usize,
            });
        }
    }
    if matches!(app.search.scope, SearchScope::All | SearchScope::Content) {
        for m in app.search.content_results.iter().take(MAX_CONTENT) {
            out.push(Hit::Content {
                path: m.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                line: m.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as usize,
                col: m.get("col").and_then(|v| v.as_u64()).unwrap_or(1) as usize,
            });
        }
    }
    if app.search.scope == SearchScope::All {
        for h in app.search.session_results.iter().take(MAX_SESSIONS) {
            if let Some(sid) = h.get("session_id").and_then(|v| v.as_str()) {
                out.push(Hit::Session(sid.to_string()));
            }
        }
    }
    out
}

/// Open a hit and dismiss the dropdown.
pub fn open(app: &mut NativeApp, hit: &Hit, ctx: &egui::Context) {
    // A blocking modal (fail-closed prompt / confirmation) sits above the search results:
    // Enter or a click must not navigate underneath it.
    if app.blocking_modal_active() {
        return;
    }
    app.search.hide_dropdown = true;
    app.search.focused = false;
    if let Some(id) = app.search.box_id {
        ctx.memory_mut(|m| m.surrender_focus(id));
    }
    match hit {
        Hit::File(p) => app.open_file(p),
        Hit::Symbol { path, line, col } | Hit::Content { path, line, col } => app.open_file_at(path, *line, *col),
        Hit::Session(sid) => app.start_session(Some(sid.clone()), ctx),
    }
}

/// Row fill + label colour for one search hit: the keyboard-selected and mouse-hovered
/// rows share the `selected` tint with primary-ink text (hover previews the selection and
/// also shows the pointing-hand cursor); holding the pointer down steps up to the stronger
/// `primary_soft_2` tint.
fn row_style(ui: &Ui, pal: &Palette, resp: &egui::Response, selected: bool) -> (Color32, Color32) {
    crate::ui::hand_cursor(ui, resp);
    let bg = crate::ui::row_fill(pal, resp, selected);
    let hot = selected || resp.hovered() || resp.is_pointer_button_down_on();
    (bg, if hot { pal.primary_ink } else { pal.text })
}

fn header(ui: &mut Ui, pal: &Palette, label: &str, count: usize) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        ui.label(RichText::new(label).size(11.0).color(pal.muted).strong());
        ui.label(RichText::new(count.to_string()).size(10.0).color(pal.muted));
    });
    ui.add_space(1.0);
}

/// Draw the results dropdown directly below the title-bar search box.
pub fn draw(app: &mut NativeApp, ctx: &egui::Context, anchor: Rect, bar_bottom: f32) {
    // Hidden while a blocking modal is active (the modal sits above it and owns the UI).
    if app.blocking_modal_active() {
        app.search.dropdown = None;
        return;
    }
    let query_empty = app.search.query.trim().is_empty();
    if app.search.hide_dropdown || query_empty {
        app.search.dropdown = None;
        return;
    }
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let w = (anchor.width() + 180.0).clamp(440.0, 660.0).min(screen.width() - 16.0);
    let x = anchor.left().min(screen.right() - w - 8.0).max(8.0);
    let pos = pos2(x, bar_bottom + 2.0);

    let files = app.search.file_results.clone();
    let symbols = app.search.symbol_results.clone();
    let contents = app.search.content_results.clone();
    let sessions = app.search.session_results.clone();
    let scope = app.search.scope;
    let loading = app.search.loading;
    let error = app.search.error.clone();
    let flat = hits(app);
    let n = flat.len();
    let active = if n == 0 { 0 } else { app.search.active.min(n - 1) };
    app.search.active = active;
    let scroll_active = app.search.scroll_active;
    let mut clicked: Option<Hit> = None;

    let area = egui::Area::new(egui::Id::new("title-search-dropdown")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_LG))
            .inner_margin(egui::Margin::same(6))
            .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(w - 12.0);
                // Solid scrollbar gutter: the floating bar used to overlay the right-aligned
                // path/line labels of the result rows.
                crate::ui::solid_scroll_style(ui);
                let out = egui::ScrollArea::vertical()
                    .scroll_source(crate::ui::wheel_scroll())
                    .id_salt("title-search-scroll")
                    .max_height(MAX_DROPDOWN_H)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let mut idx = 0usize;
                        // 1) Files
                        if matches!(scope, SearchScope::All | SearchScope::Files) && !files.is_empty() {
                            header(ui, pal, &t("Files"), files.len());
                            for f in files.iter().take(MAX_FILES) {
                                let path = f.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let is_sel = idx == active;
                                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                                crate::ui::accessible_button(&resp, format!("{} {path}", t("Open file")));
                                let (bg, tcol) = row_style(ui, pal, &resp, is_sel);
                                if bg != Color32::TRANSPARENT {
                                    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
                                }
                                icons::draw(
                                    ui.painter(),
                                    Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(13.0, 13.0)),
                                    Icon::File,
                                    pal.muted,
                                );
                                let show = crate::ui::truncate_width(ui.painter(), &path, FontId::proportional(12.0), rect.width() - 34.0);
                                ui.painter().text(pos2(rect.left() + 26.0, rect.center().y), Align2::LEFT_CENTER, show, FontId::proportional(12.0), tcol);
                                if resp.clicked() {
                                    clicked = Some(Hit::File(path));
                                }
                                if is_sel && scroll_active {
                                    ui.scroll_to_rect(rect, Some(egui::Align::Center));
                                }
                                idx += 1;
                            }
                        }
                        // 2) Symbols
                        if matches!(scope, SearchScope::All | SearchScope::Symbols) && !symbols.is_empty() {
                            header(ui, pal, &t("Symbols"), symbols.len());
                            for sym in symbols.iter().take(MAX_SYMBOLS) {
                                let name = sym.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let kind = sym.get("kind").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let path = sym.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let line = sym.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                                let col = sym.get("col").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                                let is_sel = idx == active;
                                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                                crate::ui::accessible_button(&resp, format!("{} {name}", t("Go to symbol")));
                                let (bg, tcol) = row_style(ui, pal, &resp, is_sel);
                                if bg != Color32::TRANSPARENT {
                                    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
                                }
                                let kchip = Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(26.0, 16.0));
                                ui.painter().rect_filled(kchip, CornerRadius::same(4), pal.primary_soft);
                                ui.painter().text(
                                    kchip.center(),
                                    Align2::CENTER_CENTER,
                                    kind.chars().take(3).collect::<String>(),
                                    FontId::proportional(9.0),
                                    pal.primary_ink,
                                );
                                let loc = format!("{path}:{line}");
                                let loc_show = crate::ui::truncate_width(ui.painter(), &loc, FontId::proportional(10.0), (rect.width() * 0.42).max(50.0));
                                let loc_w = ui.painter().layout_no_wrap(loc_show.clone(), FontId::proportional(10.0), pal.muted).size().x;
                                ui.painter().text(
                                    pos2(rect.right() - 6.0, rect.center().y),
                                    Align2::RIGHT_CENTER,
                                    loc_show,
                                    FontId::proportional(10.0),
                                    pal.muted,
                                );
                                let name_show =
                                    crate::ui::truncate_width(ui.painter(), &name, FontId::proportional(12.0), (rect.width() - 42.0 - loc_w - 10.0).max(30.0));
                                ui.painter().text(pos2(rect.left() + 36.0, rect.center().y), Align2::LEFT_CENTER, name_show, FontId::proportional(12.0), tcol);
                                if resp.clicked() {
                                    clicked = Some(Hit::Symbol { path, line, col });
                                }
                                if is_sel && scroll_active {
                                    ui.scroll_to_rect(rect, Some(egui::Align::Center));
                                }
                                idx += 1;
                            }
                        }
                        // 3) Text content
                        if matches!(scope, SearchScope::All | SearchScope::Content) && !contents.is_empty() {
                            header(ui, pal, &t("Content"), contents.len());
                            for m in contents.iter().take(MAX_CONTENT) {
                                let path = m.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let line = m.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                                let col = m.get("col").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                                let preview = m.get("preview").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                                let is_sel = idx == active;
                                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                                crate::ui::accessible_button(&resp, format!("{} {path}:{line}", t("Open match")));
                                let (bg, _tcol) = row_style(ui, pal, &resp, is_sel);
                                if bg != Color32::TRANSPARENT {
                                    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
                                }
                                // Two 11/10.5 px lines on a 15 px pitch, anchored symmetrically around
                                // the row's centre so the pair is exactly centred in the 36 px row.
                                let cy = rect.center().y;
                                let loc = format!("{path}:{line}:{col}");
                                let loc_show = crate::ui::truncate_width(ui.painter(), &loc, FontId::proportional(11.0), rect.width() - 20.0);
                                ui.painter().text(
                                    pos2(rect.left() + 6.0, cy - 7.5),
                                    Align2::LEFT_CENTER,
                                    loc_show,
                                    FontId::proportional(11.0),
                                    pal.primary_ink,
                                );
                                let prev_show = crate::ui::truncate_width(ui.painter(), &preview, FontId::monospace(10.5), rect.width() - 20.0);
                                let prev_col = if is_sel || resp.hovered() || resp.is_pointer_button_down_on() { pal.text } else { pal.text_2 };
                                ui.painter().text(pos2(rect.left() + 6.0, cy + 7.5), Align2::LEFT_CENTER, prev_show, FontId::monospace(10.5), prev_col);
                                if resp.clicked() {
                                    clicked = Some(Hit::Content { path, line, col });
                                }
                                if is_sel && scroll_active {
                                    ui.scroll_to_rect(rect, Some(egui::Align::Center));
                                }
                                idx += 1;
                            }
                        }
                        // 4) Past sessions
                        if scope == SearchScope::All && !sessions.is_empty() {
                            header(ui, pal, &t("Sessions"), sessions.len());
                            for h in sessions.iter().take(MAX_SESSIONS) {
                                let sid = h.get("session_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let snippet = h.get("snippet").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let is_sel = idx == active;
                                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                                crate::ui::accessible_button(&resp, format!("{} {snippet}", t("Open chat")));
                                let (bg, tcol) = row_style(ui, pal, &resp, is_sel);
                                if bg != Color32::TRANSPARENT {
                                    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
                                }
                                let text = format!("{} · {}", crate::ui::short_id(&sid, 8), snippet);
                                let show = crate::ui::truncate_width(ui.painter(), &text, FontId::proportional(12.0), rect.width() - 16.0);
                                ui.painter().text(pos2(rect.left() + 6.0, rect.center().y), Align2::LEFT_CENTER, show, FontId::proportional(12.0), tcol);
                                if resp.clicked() {
                                    clicked = Some(Hit::Session(sid));
                                }
                                if is_sel && scroll_active {
                                    ui.scroll_to_rect(rect, Some(egui::Align::Center));
                                }
                                idx += 1;
                            }
                        }
                        // Status rows when there is nothing (yet).
                        if flat.is_empty() {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.add_space(6.0);
                                if loading {
                                    ui.spinner();
                                    ui.label(RichText::new(t("Searching…")).size(12.0).color(pal.muted));
                                } else if let Some(e) = error.as_ref().filter(|e| !e.is_empty()) {
                                    ui.label(RichText::new(e.clone()).size(12.0).color(pal.danger));
                                } else {
                                    ui.label(RichText::new(t("No matches")).size(12.0).color(pal.muted));
                                }
                            });
                            ui.add_space(6.0);
                        }
                    });
                // An Area is sized from the previous frame's content, so a ScrollArea inside
                // it can never grow past the height it had when it first appeared (a list that
                // gains the content/session groups after the files would stay clipped).
                // Claim the height the full list needs so the next frame's area is tall enough.
                let need = out.content_size.y.min(MAX_DROPDOWN_H);
                let have = out.inner_rect.height();
                if have + 0.5 < need {
                    ui.add_space(need - have);
                    ui.ctx().request_repaint();
                }
            });
    });
    app.search.dropdown = Some(area.response.rect);
    app.search.scroll_active = false;
    if let Some(hit) = clicked {
        open(app, &hit, ctx);
    }
}
