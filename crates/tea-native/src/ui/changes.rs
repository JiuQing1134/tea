//! AI change review: the full-width Diff tab (`diff:<path>`) with a Before | After
//! side-by-side comparison and Confirm / Revert actions. The diff data comes from
//! `crate::diff::side_by_side`; the pre-image is fetched through `artifact_read`, the
//! current content is read from disk when the tab opens.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Galley, Layout, Pos2, Rect, Response, RichText, Sense, Ui, UiBuilder};

use crate::app::NativeApp;
use crate::diff::{side_by_side, side_stats, SideKind, SideRow};
use crate::i18n::t;
use crate::icons::{self, Icon};
use crate::theme::Palette;
use crate::ui::{hand_cursor, Btn};

/// Height of the tab header row.
const HEADER_H: f32 = 44.0;
/// Height of the Before / After column-label row.
const COL_H: f32 = 26.0;
/// Fixed height of one side-by-side diff row.
const ROW_H: f32 = 16.0;
/// Maximum number of rows drawn; the rest is summarized as "Diff truncated".
const MAX_DIFF_ROWS: usize = 4000;
/// Width of the right-aligned line-number gutter in each column cell.
const GUTTER_W: f32 = 34.0;

/// What the diff body shows this frame.
enum Body {
    Loading,
    Error(String),
    Ready { rows: Vec<SideRow>, stats: Option<(u32, u32)>, before_unknown: bool, truncated: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TextFp {
    len: usize,
    hash: u64,
}

fn text_fp(s: &str) -> TextFp {
    TextFp { len: s.len(), hash: crate::ui::hash_bytes(s.as_bytes()) }
}

/// Every input that determines [`Body`] for one path. Hashing the before/after text (plus
/// length) means any in-place refresh (`read_diff_after`, artifact_read answer, revert) is
/// picked up on the very next frame without extra invalidation hooks.
#[derive(Clone, Copy, PartialEq, Eq)]
struct DiffBodyKey {
    before: Option<TextFp>,
    after: Option<TextFp>,
    before_err: Option<TextFp>,
    after_err: Option<TextFp>,
    loading: bool,
}

/// Cached per-row painters for the visible Diff-tab rows: truncated cell texts and line
/// numbers laid out once into `Arc<Galley>` (keyed by row/side and cell width), so steady
/// frames paint cached galleys instead of re-truncating and re-laying out every cell.
#[derive(Default)]
struct RowCache {
    valid: bool,
    pal_hash: u64,
    left_w_bits: u32,
    right_w_bits: u32,
    cells: HashMap<(u32, u8), Arc<Galley>>,
    numbers: HashMap<u32, Arc<Galley>>,
}

const ROW_CACHE_MAX: usize = 10_000;

struct DiffBodyEntry {
    key: DiffBodyKey,
    body: Body,
    rows: Mutex<RowCache>,
}

#[derive(Default)]
struct DiffBodyCache {
    entries: HashMap<String, Arc<DiffBodyEntry>>,
}

fn paint_cached_text(p: &egui::Painter, pos: Pos2, align: Align2, galley: &Arc<Galley>, color: Color32) {
    let rect = align.anchor_size(pos, galley.size());
    p.galley(rect.min, Arc::clone(galley), color);
}

fn build_diff_body(before: Option<&str>, after: Option<&str>, before_err: Option<&str>, after_err: Option<&str>, loading: bool) -> Body {
    if loading && before.is_none() {
        Body::Loading
    } else if before.is_none() {
        match (before_err, after) {
            (Some(e), _) => Body::Error(e.to_string()),
            (None, None) => match after_err {
                Some(e) => Body::Error(e.to_string()),
                None => Body::Loading,
            },
            (None, Some(after_text)) => {
                let (rows, truncated) = capped_rows(side_by_side("", after_text));
                Body::Ready { rows, stats: None, before_unknown: true, truncated }
            }
        }
    } else if after.is_none() {
        match after_err {
            Some(e) => Body::Error(e.to_string()),
            None => {
                let (rows, truncated) = capped_rows(side_by_side(before.unwrap_or(""), ""));
                Body::Ready { rows, stats: None, before_unknown: false, truncated }
            }
        }
    } else {
        let (rows, truncated) = capped_rows(side_by_side(before.unwrap_or(""), after.unwrap_or("")));
        let stats = Some(side_stats(&rows));
        Body::Ready { rows, stats, before_unknown: false, truncated }
    }
}

/// Memoize the side-by-side LCS + stats per `(path, before, after, errors, loading)`; the
/// row rendering itself is already viewport-virtualised, so this removes the only O(n·m)
/// per-frame work in the Diff tab.
fn cached_diff_body(
    ctx: &egui::Context,
    path: &str,
    before: Option<&str>,
    after: Option<&str>,
    before_err: Option<&str>,
    after_err: Option<&str>,
    loading: bool,
) -> Arc<DiffBodyEntry> {
    let key =
        DiffBodyKey { before: before.map(text_fp), after: after.map(text_fp), before_err: before_err.map(text_fp), after_err: after_err.map(text_fp), loading };
    let cache = ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<DiffBodyCache>>>(egui::Id::new("tea-diff-body-cache")).clone());
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hit) = guard.entries.get(path) {
        if hit.key == key {
            return Arc::clone(hit);
        }
    }
    let entry = Arc::new(DiffBodyEntry { key, body: build_diff_body(before, after, before_err, after_err, loading), rows: Mutex::new(RowCache::default()) });
    if guard.entries.len() >= 8 && !guard.entries.contains_key(path) {
        guard.entries.clear();
    }
    guard.entries.insert(path.to_string(), Arc::clone(&entry));
    entry
}

/// Compact uppercase tool label shown in the header chip.
fn tool_chip_label(tool: &str) -> String {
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
        String::new()
    } else {
        lower.chars().take(8).collect::<String>().to_ascii_uppercase()
    }
}

/// Header action button: styled with the normal button colors when enabled, muted when
/// not. Unlike a disabled egui button it stays clickable so a click without a running
/// session can explain itself ("No session running") instead of silently doing nothing.
fn header_action(ui: &mut Ui, pal: &Palette, label: &str, kind: Btn, enabled: bool) -> Response {
    let states = if enabled {
        crate::ui::btn_state_colors(pal, kind)
    } else {
        let (fill, _, border) = crate::ui::btn_colors(pal, kind);
        [(fill, pal.muted, border); 3]
    };
    let text = RichText::new(label).size(12.5);
    crate::ui::state_button(ui, enabled, pal.muted, states, |ui| {
        let btn = egui::Button::new(text).corner_radius(CornerRadius::same(crate::ui::R_SM)).min_size(vec2(0.0, 28.0));
        ui.add(btn)
    })
}

/// Cap the displayed rows at [`MAX_DIFF_ROWS`]; returns `(rows, truncated)`.
fn capped_rows(mut rows: Vec<SideRow>) -> (Vec<SideRow>, bool) {
    let truncated = rows.len() > MAX_DIFF_ROWS;
    if truncated {
        rows.truncate(MAX_DIFF_ROWS);
    }
    (rows, truncated)
}

/// Draw the Diff tab for `path` filling `rect` (below the top bar).
pub fn draw_diff_view(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context, path: &str) {
    let pal = app.theme.palette();
    let painter = ui.painter().with_clip_rect(rect);

    let change = app.ai_changes().into_iter().find(|c| c.path == path);
    let command_only = change.as_ref().is_some_and(|c| c.command_only);
    let decision = app.diff_decisions.get(path).cloned();
    let tool = change.as_ref().map(|c| c.tool.clone()).or_else(|| app.diff_tool.get(path).cloned()).unwrap_or_default();
    let loading = app.diff_loading.contains(path);
    let before_err = app.diff_before_error.get(path).map(String::as_str);
    let after_err = app.diff_after_error.get(path).map(String::as_str);

    let entry = {
        let before = app.diff_before.get(path).map(String::as_str);
        let after = app.diff_after.get(path).map(String::as_str);
        cached_diff_body(ctx, path, before, after, before_err, after_err, loading)
    };

    // Pending = still in the event log and no local decision yet. Once the path leaves
    // `ai_changes` (accepted / reverted event) with no local decision, treat it as
    // accepted so the header reflects the finished state.
    let pending = change.is_some() && decision.is_none();
    let can_act = pending && app.rpc.is_some();
    let done_label: Option<(String, Color32, Color32)> = match decision.as_deref() {
        Some("reverted") => Some((t("Reverted"), pal.danger, pal.danger_soft)),
        Some("accepted") => Some((t("Accepted"), pal.success, pal.success_soft)),
        Some(_) => None,
        None if change.is_none() => Some((t("Accepted"), pal.success, pal.success_soft)),
        None => None,
    };

    // ---- background + header ----
    painter.rect_filled(rect, 0.0, pal.canvas);
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER_H));
    painter.rect_filled(Rect::from_min_max(pos2(rect.left(), header.bottom() - 1.0), pos2(rect.right(), header.bottom())), 0.0, pal.border);

    let mut action: Option<&'static str> = None;
    let mut close_clicked = false;
    let mut buttons_left = rect.right() - 12.0;
    ui.scope_builder(UiBuilder::new().max_rect(header).layout(Layout::right_to_left(egui::Align::Center)), |ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
        // Close ×
        let (cr, cresp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
        buttons_left = buttons_left.min(cr.left());
        if cresp.hovered() || cresp.is_pointer_button_down_on() {
            ui.painter().rect_filled(cr, CornerRadius::same(6), pal.selected);
        }
        let ccol = if cresp.hovered() || cresp.is_pointer_button_down_on() { pal.text } else { pal.muted };
        icons::draw(ui.painter(), Rect::from_center_size(cr.center(), vec2(11.0, 11.0)), Icon::Close, ccol);
        crate::ui::accessible_button(&cresp, t("Close"));
        hand_cursor(ui, &cresp);
        if cresp.clicked() {
            close_clicked = true;
        }
        app.diff_button_rects.push(("close".to_string(), cr));

        if !command_only {
            // Revert change
            let revert_label = t("Revert change");
            let rresp = header_action(ui, pal, &revert_label, Btn::DangerGhost, can_act);
            buttons_left = buttons_left.min(rresp.rect.left());
            app.diff_button_rects.push(("revert".to_string(), rresp.rect));
            if rresp.clicked() {
                action = Some("revert");
            }
        }
        // Confirm change
        let confirm_label = t("Confirm change");
        let aresp = header_action(ui, pal, &confirm_label, Btn::Primary, can_act);
        buttons_left = buttons_left.min(aresp.rect.left());
        app.diff_button_rects.push(("accept".to_string(), aresp.rect));
        if aresp.clicked() {
            action = Some("accept");
        }
        // Done state label
        if let Some((label, fg, bg)) = &done_label {
            let pill_font = FontId::proportional(11.0);
            let w = ui.painter().layout_no_wrap(label.clone(), pill_font.clone(), *fg).size().x + 18.0;
            let (pr, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
            ui.painter().rect_filled(pr, CornerRadius::same(255), *bg);
            ui.painter().text(pr.center(), Align2::CENTER_CENTER, label, pill_font, *fg);
            buttons_left = buttons_left.min(pr.left());
        }
    });

    // Left header content: path, tool chip, +N / -M counts.
    let left = rect.left() + 16.0;
    let avail_w = (buttons_left - 12.0 - left).max(40.0);
    let chip_label = {
        let c = tool_chip_label(&tool);
        if !c.is_empty() {
            c
        } else if decision.as_deref() == Some("reverted") {
            "REVERT".to_string()
        } else {
            String::new()
        }
    };
    let chip_font = FontId::proportional(9.5);
    let chip_w = if chip_label.is_empty() { 0.0 } else { ui.painter().layout_no_wrap(chip_label.clone(), chip_font.clone(), pal.primary_ink).size().x + 12.0 };
    let stats_font = FontId::monospace(11.0);
    let stats = match &entry.body {
        Body::Ready { stats, .. } => *stats,
        _ => None,
    };
    let (add_s, del_s) = stats.map(|(a, d)| (format!("+{a}"), format!("-{d}"))).unwrap_or_default();
    let stats_w = if stats.is_some() {
        let aw = ui.painter().layout_no_wrap(add_s.clone(), stats_font.clone(), pal.success).size().x;
        let dw = ui.painter().layout_no_wrap(del_s.clone(), stats_font.clone(), pal.danger).size().x;
        aw + 6.0 + dw
    } else {
        0.0
    };
    let mut reserved = 0.0;
    if chip_w > 0.0 {
        reserved += chip_w + 8.0;
    }
    if stats_w > 0.0 {
        reserved += stats_w + 10.0;
    }
    let path_max = (avail_w - reserved).max(40.0);
    let path_font = FontId::proportional(13.0);
    let path_show = crate::ui::truncate_width(ui.painter(), path, path_font.clone(), path_max);
    let path_w = ui.painter().layout_no_wrap(path_show.clone(), path_font.clone(), pal.text).size().x;
    painter.text(pos2(left, header.center().y), Align2::LEFT_CENTER, &path_show, path_font, pal.text);
    let mut x = left + path_w.min(avail_w) + 8.0;
    if chip_w > 0.0 && x + chip_w <= buttons_left - 12.0 {
        let chip_rect = Rect::from_center_size(pos2(x + chip_w / 2.0, header.center().y), vec2(chip_w, 16.0));
        painter.rect_filled(chip_rect, CornerRadius::same(4), pal.primary_soft);
        painter.text(chip_rect.center(), Align2::CENTER_CENTER, &chip_label, chip_font, pal.primary_ink);
        x = chip_rect.right() + 8.0;
    }
    if stats.is_some() && x + stats_w <= buttons_left - 12.0 {
        let y = header.center().y;
        painter.text(pos2(x, y), Align2::LEFT_CENTER, &add_s, stats_font.clone(), pal.success);
        let aw = painter.layout_no_wrap(add_s.clone(), stats_font.clone(), pal.success).size().x;
        painter.text(pos2(x + aw + 6.0, y), Align2::LEFT_CENTER, &del_s, stats_font.clone(), pal.danger);
    }

    // ---- body ----
    let body_rect = Rect::from_min_max(pos2(rect.left(), header.bottom()), rect.max);
    app.diff_tab_rect = Some(rect);
    app.diff_view_rect = Some(body_rect);
    let mid = body_rect.center().x;
    let col_rect = Rect::from_min_size(pos2(body_rect.left(), body_rect.top()), vec2(body_rect.width(), COL_H));
    painter.rect_filled(col_rect, 0.0, pal.canvas);
    painter.rect_filled(Rect::from_min_max(pos2(body_rect.left(), col_rect.bottom() - 1.0), pos2(body_rect.right(), col_rect.bottom())), 0.0, pal.border);
    // 1 px vertical divider between Before and After.
    painter.rect_filled(Rect::from_min_max(pos2(mid - 0.5, col_rect.bottom()), pos2(mid + 0.5, body_rect.bottom())), 0.0, pal.border);
    let col_font = FontId::proportional(11.0);
    painter.text(pos2(body_rect.left() + 10.0, col_rect.center().y), Align2::LEFT_CENTER, t("Before"), col_font.clone(), pal.muted);
    painter.text(pos2(mid + 10.0, col_rect.center().y), Align2::LEFT_CENTER, t("After"), col_font, pal.muted);

    let rows_area = Rect::from_min_max(pos2(body_rect.left(), col_rect.bottom()), body_rect.max);

    match &entry.body {
        Body::Loading => {
            painter.text(rows_area.center(), Align2::CENTER_CENTER, t("Reading pre-image…"), FontId::proportional(12.0), pal.muted);
        }
        Body::Error(e) => {
            let galley = painter.layout(e.clone(), FontId::proportional(12.0), pal.danger, (rows_area.width() - 32.0).max(80.0));
            painter.galley(pos2(rows_area.left() + 16.0, rows_area.top() + 14.0), galley, pal.danger);
        }
        Body::Ready { rows, before_unknown, truncated, .. } => {
            let note_prefix = usize::from(*before_unknown);
            let note_suffix = usize::from(*truncated);
            let total_rows = note_prefix + rows.len() + note_suffix;
            if total_rows == 0 {
                painter.text(rows_area.center(), Align2::CENTER_CENTER, t("No changes"), FontId::proportional(12.0), pal.muted);
            } else {
                let before_note = if command_only { t("Changed by command, cannot be undone") } else { t("pre-image unavailable") };
                let trunc_note = t("Diff truncated");
                ui.scope_builder(UiBuilder::new().max_rect(rows_area), |ui| {
                    ui.set_width(rows_area.width());
                    ui.set_height(rows_area.height());
                    egui::ScrollArea::vertical()
                        .scroll_source(crate::ui::wheel_scroll())
                        .id_salt(("diff-rows", path))
                        .auto_shrink([false, false])
                        .show_viewport(ui, |ui, viewport| {
                            let width = ui.available_width();
                            let content_left = ui.max_rect().left();
                            let content_top = ui.max_rect().top();
                            let content_h = total_rows as f32 * ROW_H;
                            ui.allocate_space(vec2(width, content_h));
                            let first = ((viewport.min.y / ROW_H).floor().max(0.0) as usize).min(total_rows);
                            let last = ((viewport.max.y / ROW_H).ceil().max(0.0) as usize).clamp(first, total_rows);
                            let p = ui.painter();
                            let cell_mid = content_left + width / 2.0;
                            let right_edge = content_left + width;
                            let line_font = FontId::monospace(11.0);
                            let no_font = FontId::monospace(10.0);
                            // Cell widths match `left_cell.width()` / `right_cell.width()` below
                            // bit-for-bit (same expressions, evaluated once per frame).
                            let left_max_w = ((cell_mid - 0.5 - content_left) - GUTTER_W - 6.0).max(20.0);
                            let right_max_w = ((right_edge - (cell_mid + 0.5)) - GUTTER_W - 6.0).max(20.0);
                            let pal_hash = crate::ui::palette_hash(pal);
                            let mut rc = entry.rows.lock().unwrap_or_else(|e| e.into_inner());
                            if !rc.valid || rc.pal_hash != pal_hash || rc.left_w_bits != left_max_w.to_bits() || rc.right_w_bits != right_max_w.to_bits() {
                                rc.cells.clear();
                                rc.numbers.clear();
                                rc.pal_hash = pal_hash;
                                rc.left_w_bits = left_max_w.to_bits();
                                rc.right_w_bits = right_max_w.to_bits();
                                rc.valid = true;
                            }
                            for idx in first..last {
                                let y = content_top + idx as f32 * ROW_H;
                                let cy = y + ROW_H / 2.0;
                                if idx < note_prefix {
                                    let max_w = (cell_mid - content_left - 12.0).max(40.0);
                                    let shown = crate::ui::truncate_width(p, &before_note, FontId::proportional(11.0), max_w);
                                    p.text(pos2(content_left + 10.0, cy), Align2::LEFT_CENTER, shown, FontId::proportional(11.0), pal.muted);
                                    continue;
                                }
                                let row_idx = idx - note_prefix;
                                if row_idx >= rows.len() {
                                    let max_w = (width - 20.0).max(40.0);
                                    let shown = crate::ui::truncate_width(p, &trunc_note, FontId::proportional(11.0), max_w);
                                    p.text(pos2(content_left + 10.0, cy), Align2::LEFT_CENTER, shown, FontId::proportional(11.0), pal.warning);
                                    continue;
                                }
                                let row = &rows[row_idx];
                                let (left_bg, right_bg) = match row.kind {
                                    SideKind::Context => (Color32::TRANSPARENT, Color32::TRANSPARENT),
                                    SideKind::Removed => (crate::ui::alpha(pal.danger, 24), Color32::TRANSPARENT),
                                    SideKind::Added => (Color32::TRANSPARENT, crate::ui::alpha(pal.success, 24)),
                                    SideKind::Changed => (crate::ui::alpha(pal.danger, 24), crate::ui::alpha(pal.success, 24)),
                                };
                                let left_cell = Rect::from_min_max(pos2(content_left, y), pos2(cell_mid - 0.5, y + ROW_H));
                                let right_cell = Rect::from_min_max(pos2(cell_mid + 0.5, y), pos2(right_edge, y + ROW_H));
                                if left_bg != Color32::TRANSPARENT {
                                    p.rect_filled(left_cell, 0.0, left_bg);
                                }
                                if right_bg != Color32::TRANSPARENT {
                                    p.rect_filled(right_cell, 0.0, right_bg);
                                }
                                let fg = if row.kind == SideKind::Context { pal.text_2 } else { pal.text };
                                if let Some(no) = row.old_no {
                                    if rc.numbers.len() >= ROW_CACHE_MAX {
                                        rc.numbers.clear();
                                    }
                                    let gal = rc.numbers.entry(no).or_insert_with(|| p.layout_no_wrap(no.to_string(), no_font.clone(), pal.muted));
                                    paint_cached_text(p, pos2(left_cell.left() + GUTTER_W - 2.0, cy), Align2::RIGHT_CENTER, gal, pal.muted);
                                }
                                if !row.old.is_empty() {
                                    if rc.cells.len() >= ROW_CACHE_MAX {
                                        rc.cells.clear();
                                    }
                                    let row_idx = row_idx as u32;
                                    let gal = rc.cells.entry((row_idx, 0)).or_insert_with(|| {
                                        let shown = crate::ui::truncate_width(p, &row.old, line_font.clone(), left_max_w);
                                        p.layout_no_wrap(shown, line_font.clone(), fg)
                                    });
                                    paint_cached_text(p, pos2(left_cell.left() + GUTTER_W + 2.0, cy), Align2::LEFT_CENTER, gal, fg);
                                }
                                if let Some(no) = row.new_no {
                                    if rc.numbers.len() >= ROW_CACHE_MAX {
                                        rc.numbers.clear();
                                    }
                                    let gal = rc.numbers.entry(no).or_insert_with(|| p.layout_no_wrap(no.to_string(), no_font.clone(), pal.muted));
                                    paint_cached_text(p, pos2(right_cell.left() + GUTTER_W - 2.0, cy), Align2::RIGHT_CENTER, gal, pal.muted);
                                }
                                if !row.new.is_empty() {
                                    if rc.cells.len() >= ROW_CACHE_MAX {
                                        rc.cells.clear();
                                    }
                                    let row_idx = row_idx as u32;
                                    let gal = rc.cells.entry((row_idx, 1)).or_insert_with(|| {
                                        let shown = crate::ui::truncate_width(p, &row.new, line_font.clone(), right_max_w);
                                        p.layout_no_wrap(shown, line_font.clone(), fg)
                                    });
                                    paint_cached_text(p, pos2(right_cell.left() + GUTTER_W + 2.0, cy), Align2::LEFT_CENTER, gal, fg);
                                }
                            }
                        });
                });
            }
        }
    }

    // ---- actions (after drawing so this frame's state is consistent) ----
    if close_clicked {
        app.close_tab(&format!("diff:{path}"));
        return;
    }
    if let Some(act) = action {
        if pending && decision.is_none() {
            match act {
                "accept" => app.request_change_accept(path),
                "revert" => app.request_change_revert(path),
                _ => {}
            }
        }
    }
    let _ = ctx;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_body_cache_reuses_identical_inputs_and_invalidates_on_change() {
        let ctx = egui::Context::default();
        let a = cached_diff_body(&ctx, "src/a.rs", Some("a\nb\n"), Some("a\nc\n"), None, None, false);
        let b = cached_diff_body(&ctx, "src/a.rs", Some("a\nb\n"), Some("a\nc\n"), None, None, false);
        assert!(Arc::ptr_eq(&a, &b), "identical inputs reuse the cached diff body");
        // Same lengths, different content: the text hash in the key must invalidate.
        let c = cached_diff_body(&ctx, "src/a.rs", Some("a\nb\n"), Some("a\nd\n"), None, None, false);
        assert!(!Arc::ptr_eq(&a, &c), "changed after-text invalidates the cache");
        let rows_of = |e: &Arc<DiffBodyEntry>| -> (Vec<SideRow>, Option<(u32, u32)>) {
            match &e.body {
                Body::Ready { rows, stats, .. } => (rows.clone(), *stats),
                _ => panic!("expected a ready body"),
            }
        };
        let (rows_a, stats_a) = rows_of(&a);
        let (rows_c, stats_c) = rows_of(&c);
        assert!(rows_a.iter().any(|r| r.new == "c") && !rows_a.iter().any(|r| r.new == "d"));
        assert!(rows_c.iter().any(|r| r.new == "d") && !rows_c.iter().any(|r| r.new == "c"));
        assert_eq!(stats_a, Some((1, 1)));
        assert_eq!(stats_c, Some((1, 1)));
        let err = cached_diff_body(&ctx, "src/a.rs", None, None, Some("boom"), None, false);
        assert!(matches!(&err.body, Body::Error(e) if e == "boom"));
    }
}
