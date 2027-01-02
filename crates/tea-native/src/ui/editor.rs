//! File editor tab (plain monospace text editor with line numbers, save, jump-to-line)
//! and the structural Office preview (docx paragraphs/tables, pptx slides, xlsx sheets).

use std::sync::{Arc, Mutex};

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Galley, Margin, Rect, RichText, Sense, Stroke, TextStyle, Ui, UiBuilder};
use serde_json::Value;

use crate::app::NativeApp;
use crate::i18n::{t, tv};
use crate::ui::Btn;

// ------------------------------------------------------------------ editor render cache

/// Line-count / widest-line statistics for one buffer text.
struct EditorStatsEntry {
    text: Arc<str>,
    line_count: usize,
    max_line_chars: usize,
}

/// Highlighted `LayoutJob` layout for one (text, path, font, palette, wrap) combination.
/// `syntax::highlight` tokenizes the whole buffer and egui hashes the resulting job on every
/// `layout_job` call; caching the returned `Arc<Galley>` makes idle editor frames compare
/// the buffer text and return the cached galley without either cost.
struct EditorGalleyEntry {
    text: Arc<str>,
    path: String,
    font: FontId,
    pal_hash: u64,
    ppp_bits: u32,
    wrap_bits: u32,
    galley: Arc<Galley>,
}

#[derive(Default)]
struct EditorRenderCache {
    stats: Option<Arc<EditorStatsEntry>>,
    galley: Option<Arc<EditorGalleyEntry>>,
}

#[derive(Default, Clone)]
struct EditorCachePool {
    /// Bounded LRU list (most recently used last); keeps per-file caches from
    /// accumulating forever in egui temp data as tabs are opened.
    entries: Vec<(String, Arc<Mutex<EditorRenderCache>>)>,
}

const EDITOR_CACHE_POOL_CAP: usize = 16;

fn editor_render_cache(ctx: &egui::Context, path: &str) -> Arc<Mutex<EditorRenderCache>> {
    // Per-file cache: split panes or tab switches must not evict one another's
    // highlighted galley and line stats.
    ctx.data_mut(|d| {
        let pool = d.get_temp_mut_or_default::<EditorCachePool>(egui::Id::new("tea-editor-render-cache-pool"));
        if let Some(pos) = pool.entries.iter().position(|(key, _)| key == path) {
            let entry = pool.entries.remove(pos);
            let cache = entry.1.clone();
            pool.entries.push(entry);
            return cache;
        }
        let cache = Arc::new(Mutex::new(EditorRenderCache::default()));
        pool.entries.push((path.to_string(), cache.clone()));
        if pool.entries.len() > EDITOR_CACHE_POOL_CAP {
            pool.entries.remove(0);
        }
        cache
    })
}

/// `(line_count, max_line_chars)` for `text` with the same semantics as
/// `text.lines().count().max(1)` / `text.lines().map(chars().count()).max().unwrap_or(0)`,
/// memoized on exact text equality (byte comparison — no false cache hits on edits).
fn editor_stats_cached(ctx: &egui::Context, path: &str, text: &str) -> (usize, usize) {
    let cache = editor_render_cache(ctx, path);
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.stats.as_ref() {
            if hit.text.as_bytes() == text.as_bytes() {
                return (hit.line_count, hit.max_line_chars);
            }
        }
    }
    let line_count = text.lines().count().max(1);
    let max_line_chars = text.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    if let Ok(mut guard) = cache.lock() {
        guard.stats = Some(Arc::new(EditorStatsEntry { text: Arc::from(text), line_count, max_line_chars }));
    }
    (line_count, max_line_chars)
}

/// Cached highlighted galley for the editor's custom layouter. Validity requires exact text
/// equality plus identical path (syntax language), font, palette, pixels-per-point and wrap
/// width; any edit / file switch / theme switch / resize recomputes once.
#[allow(clippy::too_many_arguments)]
fn editor_layout_cached(
    ui: &Ui,
    cache: &Arc<Mutex<EditorRenderCache>>,
    path: &str,
    text: &str,
    font: &FontId,
    pal: &crate::theme::Palette,
    pal_hash: u64,
    wrap: f32,
) -> Arc<Galley> {
    let wrap_bits = wrap.to_bits();
    let ppp_bits = ui.ctx().pixels_per_point().to_bits();
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.galley.as_ref() {
            if hit.wrap_bits == wrap_bits
                && hit.ppp_bits == ppp_bits
                && hit.pal_hash == pal_hash
                && hit.font == *font
                && hit.path == path
                && hit.text.as_bytes() == text.as_bytes()
            {
                return Arc::clone(&hit.galley);
            }
        }
    }
    let job = crate::syntax::highlight(path, text, font, pal);
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    if let Ok(mut guard) = cache.lock() {
        guard.galley = Some(Arc::new(EditorGalleyEntry {
            text: Arc::from(text),
            path: path.to_string(),
            font: font.clone(),
            pal_hash,
            ppp_bits,
            wrap_bits,
            galley: Arc::clone(&galley),
        }));
    }
    galley
}

/// Editor shown for the active file tab (tabs mode: the file replaces the chat in the main
/// column).
pub fn draw_editor(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    let Some(tab) = app.tabs.iter().find(|t| t.id == app.active_tab && t.kind == crate::app::TabKind::File).cloned() else { return };
    let Some(path) = tab.path.clone() else { return };
    draw_editor_for(app, ui, rect, ctx, &path, false);
}

/// Editor for an explicit workspace-relative file `path`. `closable` adds a × button in
/// the header: used by the right-hand split pane, where the file is shown beside the chat
/// (closing asks before discarding unsaved edits, exactly like closing a file tab).
pub fn draw_editor_for(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context, path: &str, closable: bool) {
    let path = path.to_string();
    let pal = app.theme.palette();
    if !app.files.contains_key(&path) {
        return;
    }

    // Header: path, status pill, size, save button.
    let head_h = 44.0;
    let head = Rect::from_min_size(rect.min, vec2(rect.width(), head_h));
    ui.painter().rect_filled(head, 0.0, pal.canvas);
    ui.painter().rect_filled(Rect::from_min_max(pos2(head.left(), head.bottom() - 1.0), head.max), 0.0, pal.border);
    let is_office = app.files.get(&path).map(|b| b.office.is_some()).unwrap_or(false);
    let dirty = app.files.get(&path).map(|b| b.dirty).unwrap_or(false);
    let truncated = app.files.get(&path).map(|b| b.truncated).unwrap_or(false);
    let size = app.files.get(&path).map(|b| b.size).unwrap_or(0);
    let status = if is_office {
        "preview".to_string()
    } else if dirty {
        t("modified")
    } else {
        t("saved")
    };
    let status_col = if dirty { pal.warning } else { pal.success };
    let status_bg = if dirty { pal.warning_soft } else { pal.success_soft };
    let sgal = ui.painter().layout_no_wrap(status.clone(), FontId::proportional(10.5), status_col);
    let sw = sgal.size().x;
    let pill_w = sw + 16.0;

    // Save button (right aligned). Measure its label first so long localized captions grow
    // the button instead of clipping, and so the header text reserves its real width.
    let save_label = format!("{}  Ctrl+S", t("Save"));
    let save_text_w = ui.painter().layout_no_wrap(save_label.clone(), FontId::proportional(11.5), Color32::WHITE).size().x;
    let save_w = (save_text_w + 24.0).max(92.0);
    // Split pane: a close × sits to the right of Save and closes the file pane.
    let close_size = 26.0;
    let close_rect =
        closable.then(|| Rect::from_min_size(pos2(head.right() - 10.0 - close_size, head.center().y - close_size / 2.0), vec2(close_size, close_size)));
    let save_right_pad = if close_rect.is_some() { 10.0 + close_size + 6.0 } else { 12.0 };
    let save_rect = Rect::from_min_size(pos2(head.right() - save_right_pad - save_w, head.center().y - 13.0), vec2(save_w, 26.0));

    // Header left block: path (measured galley width, truncated to the room left beside the
    // status pill), then the pill, then the size/truncation hint when there is still space
    // before the Save button. Measuring the actual galleys keeps CJK / long / monospace paths
    // from running under the pill or pushing the hint beneath the button.
    let path_font = FontId::proportional(12.5);
    let hint_font = FontId::proportional(10.5);
    let text_left = head.left() + 14.0;
    let gap = 10.0;
    let right_limit = save_rect.left() - 10.0;
    let hint = if is_office {
        String::new()
    } else if truncated {
        format!("{} · {}", fmt_bytes(size), t("truncated read, editing disabled"))
    } else {
        fmt_bytes(size)
    };
    let hint_w = if hint.is_empty() { 0.0 } else { ui.painter().layout_no_wrap(hint.clone(), hint_font.clone(), pal.muted).size().x };
    // Reserve a slice for the hint only when the header has room for it; on narrow headers
    // the path keeps the space and the hint is truncated to whatever room remains.
    let hint_reserve = if hint.is_empty() { 0.0 } else { (hint_w.min(180.0) + gap).min(((right_limit - text_left) * 0.4).max(0.0)) };
    let path_max = (right_limit - text_left - gap - pill_w - hint_reserve).max(40.0);
    let path_show = crate::ui::truncate_width(ui.painter(), &path, path_font.clone(), path_max);
    let path_w = ui.painter().layout_no_wrap(path_show.clone(), path_font.clone(), pal.text).size().x;
    let path_resp = ui.interact(
        Rect::from_min_size(pos2(text_left, head.center().y - 10.0), vec2(path_w.max(8.0), 20.0)),
        ui.id().with(("editor-path", &path)),
        Sense::hover(),
    );
    if path_show != path {
        let _ = path_resp.on_hover_text(&path);
    }
    ui.painter().text(pos2(text_left, head.center().y), Align2::LEFT_CENTER, &path_show, path_font, pal.text);
    let pill_rect = Rect::from_min_size(pos2(text_left + path_w + gap, head.center().y - 10.0), vec2(pill_w, 20.0));
    ui.painter().rect_filled(pill_rect, CornerRadius::same(255), status_bg);
    ui.painter().text(pill_rect.center(), Align2::CENTER_CENTER, status, FontId::proportional(10.5), status_col);
    if !hint.is_empty() {
        let hint_x = pill_rect.right() + gap;
        let hint_room = right_limit - hint_x;
        if hint_room >= 24.0 {
            let hint_show = crate::ui::truncate_width(ui.painter(), &hint, hint_font.clone(), hint_room);
            ui.painter().text(pos2(hint_x, head.center().y), Align2::LEFT_CENTER, hint_show, hint_font, pal.muted);
        }
    }
    let sresp = ui.interact(save_rect, ui.id().with(("save", &path)), Sense::click());
    crate::ui::accessible_button(&sresp, t("Save"));
    let enabled = dirty && !truncated && !is_office;
    let save_press = enabled && sresp.is_pointer_button_down_on();
    let sfill = if !enabled {
        pal.surface_3
    } else if save_press {
        crate::ui::mix(pal.primary, Color32::BLACK, 0.26)
    } else if sresp.hovered() {
        crate::ui::mix(pal.primary, Color32::BLACK, 0.12)
    } else {
        pal.primary
    };
    ui.painter().rect_filled(save_rect, CornerRadius::same(8), sfill);
    ui.painter().text(save_rect.center(), Align2::CENTER_CENTER, &save_label, FontId::proportional(11.5), if enabled { Color32::WHITE } else { pal.muted });
    if enabled {
        crate::ui::hand_cursor(ui, &sresp);
    }
    if sresp.clicked() && enabled {
        app.save_file_path(&path);
    }
    if let Some(crect) = close_rect {
        let cresp = ui.interact(crect, ui.id().with(("editor-close", &path)), Sense::click());
        crate::ui::accessible_button(&cresp, t("Close"));
        let cpress = cresp.is_pointer_button_down_on();
        if cpress {
            ui.painter().rect_filled(crect, CornerRadius::same(8), pal.primary_soft_2);
        } else if cresp.hovered() {
            ui.painter().rect_filled(crect, CornerRadius::same(8), pal.selected);
        }
        let ccol = if cpress {
            pal.primary_ink
        } else if cresp.hovered() {
            pal.text
        } else {
            pal.muted
        };
        crate::icons::draw(ui.painter(), Rect::from_center_size(crect.center(), vec2(12.0, 12.0)), crate::icons::Icon::Close, ccol);
        if cresp.hovered() || cpress {
            crate::ui::hand_cursor(ui, &cresp);
        }
        let cresp = cresp.on_hover_text(t("Close"));
        if cresp.clicked() {
            app.close_split_file();
        }
    }

    let body = Rect::from_min_max(pos2(rect.left(), rect.top() + head_h), rect.max);
    // Breakpoints for this file shown in the gutter (click the gutter to toggle).
    let tab_norm = path.replace('\\', "/");
    let bp_lines: Vec<(u32, bool)> = app
        .debug_bps
        .iter()
        .filter(|b| {
            let bp = b.path.replace('\\', "/");
            bp == tab_norm || bp.ends_with(&format!("/{tab_norm}"))
        })
        .map(|b| (b.line, b.condition.is_some()))
        .collect();
    let Some(buf) = app.files.get_mut(&path) else { return };
    if let Some(err) = &buf.error {
        ui.scope_builder(UiBuilder::new().max_rect(body.shrink(18.0)), |ui| {
            ui.label(RichText::new(format!("{} {}", t("Cannot open"), path)).size(13.0).color(pal.danger).strong());
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(err).font(FontId::monospace(11.5)).color(pal.text_2)).wrap());
        });
        return;
    }
    if let Some(view) = &buf.office {
        draw_office(ui, pal, body, view);
        return;
    }

    // Text editor: line-number gutter + monospace TextEdit inside a scroll area.
    // The scroll area lives in its own child UI restricted to `body`, so it never
    // overlaps the header (which must stay clickable).
    let mut body_ui = ui.new_child(UiBuilder::new().max_rect(body));
    // Reserve a gutter for the scrollbars instead of letting them float over the code text.
    crate::ui::solid_scroll_style(&mut body_ui);
    let font = FontId::monospace(12.5);
    let row_h = body_ui.fonts_mut(|f| f.row_height(&font));
    let scroll = buf.jump.take().map(|(line, _)| ((line.saturating_sub(4)) as f32 * row_h).max(0.0));
    let (line_count, max_line_chars) = editor_stats_cached(ctx, &path, &buf.content);
    let content_w = (max_line_chars as f32 * 7.6 + 60.0).max(body.width() - 20.0);
    let read_only = buf.truncated;
    let mut changed = false;
    let mut toggle_bp: Option<u32> = None;
    let editing = &mut buf.content;

    let card = body.shrink2(vec2(6.0, 6.0));
    ui.painter().rect_filled(card, CornerRadius::same(crate::ui::R_XL), pal.surface);
    ui.painter().rect_stroke(card, CornerRadius::same(crate::ui::R_XL), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    let body_inner = Rect::from_min_max(pos2(card.left() + 1.0, card.top() + 1.0), pos2(card.right() - 1.0, card.bottom() - 1.0));
    let mut sa = egui::ScrollArea::both().scroll_source(crate::ui::wheel_scroll()).id_salt(("editor-scroll", &path)).auto_shrink([false, false]);
    if let Some(off) = scroll {
        sa = sa.vertical_scroll_offset(off);
    }
    sa.show(&mut body_ui, |ui| {
        ui.scope_builder(UiBuilder::new().max_rect(Rect::from_min_size(body_inner.min, vec2(body_inner.width(), 1.0))), |_ui| {});
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            // Gutter: wide enough to keep the breakpoint dot (left) and line-number digits
            // (right-aligned at right - 8) separated for any digit count.
            let digits = line_count.to_string().len().max(3) as f32;
            let gw = digits * 7.6 + 26.0;
            let total_h = (line_count as f32 * row_h).max(body_inner.height());
            let (grect, gresp) = ui.allocate_exact_size(vec2(gw, total_h), Sense::click());
            let gp = ui.painter().clone();
            let gpress = gresp.is_pointer_button_down_on();
            // The line under the pointer gets a hover highlight in the gutter (the stronger
            // primary tint while the pointer is held down) and a brighter line number.
            let hover_line: Option<usize> = gresp
                .hover_pos()
                .map(|p| ((p.y - grect.top()) / row_h).floor())
                .filter(|idx| *idx >= 0.0 && (*idx as usize) < line_count)
                .map(|idx| idx as usize);
            let first = ((ui.clip_rect().top() - grect.top()) / row_h).floor().max(0.0) as usize;
            let last = (((ui.clip_rect().bottom() - grect.top()) / row_h).ceil() as usize).min(line_count);
            for i in first..last {
                let y0 = grect.top() + i as f32 * row_h;
                let hot = hover_line == Some(i);
                if hot {
                    let bg = if gpress { pal.primary_soft_2 } else { pal.surface_3 };
                    gp.rect_filled(Rect::from_min_max(pos2(grect.left() + 2.0, y0), pos2(grect.right() - 3.0, y0 + row_h)), CornerRadius::same(4), bg);
                }
                gp.text(
                    pos2(grect.right() - 8.0, y0 + row_h * 0.5),
                    Align2::RIGHT_CENTER,
                    (i + 1).to_string(),
                    FontId::monospace(11.0),
                    if hot { pal.text } else { pal.muted },
                );
            }
            // Breakpoint dots (red = plain, amber = conditional).
            for (bp_line, has_cond) in &bp_lines {
                let idx = bp_line.saturating_sub(1) as usize;
                if idx >= first && idx < last {
                    let c = pos2(grect.left() + 8.0, grect.top() + idx as f32 * row_h + row_h * 0.5);
                    gp.circle_filled(c, 4.0, if *has_cond { pal.warning } else { pal.danger });
                }
            }
            if gresp.hovered() || gpress {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if gresp.clicked() {
                if let Some(pos) = gresp.interact_pointer_pos() {
                    let idx = ((pos.y - grect.top()) / row_h).floor();
                    if idx >= 0.0 && (idx as usize) < line_count {
                        toggle_bp = Some(idx as u32 + 1);
                    }
                }
            }
            gp.rect_filled(Rect::from_min_max(pos2(grect.right() - 1.0, grect.top()), pos2(grect.right(), grect.top() + total_h)), 0.0, pal.border);
            // Text
            let text_color = pal.text;
            let font_clone = font.clone();
            let path_for_syntax = path.clone();
            let editor_pal_hash = crate::ui::palette_hash(pal);
            let editor_cache = editor_render_cache(ctx, &path_for_syntax);
            let mut layouter = move |ui: &Ui, s: &dyn egui::TextBuffer, wrap: f32| {
                editor_layout_cached(ui, &editor_cache, &path_for_syntax, s.as_str(), &font_clone, pal, editor_pal_hash, wrap)
            };
            let te = egui::TextEdit::multiline(editing)
                .id_salt(("editor", &path))
                .frame(false)
                .desired_width(content_w)
                .desired_rows(line_count.max(12))
                .cursor_at_end(false)
                .margin(Margin::symmetric(8, 0))
                .text_color(text_color)
                .font(font.clone())
                .layouter(&mut layouter);
            let resp = ui.add_enabled(!read_only, te);
            if resp.changed() {
                changed = true;
            }
            if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::S) && i.modifiers.command) {
                let _ = ctx;
            }
        });
    });
    if changed {
        if let Some(b) = app.files.get_mut(&path) {
            b.dirty = b.content != b.original;
        }
        if let (Some(root), Some(buf)) = (app.root_path.as_ref(), app.files.get(&path)) {
            if buf.dirty {
                if let Err(e) = crate::settings::save_editor_draft(&app.cfg_dir, root, &path, &buf.content, &buf.original) {
                    app.state.toast("warn", format!("Could not save crash-recovery draft: {e}"));
                }
            } else {
                crate::settings::clear_editor_draft(&app.cfg_dir, root, &path);
            }
        }
    }
    if let Some(line) = toggle_bp {
        app.debug_toggle_bp(&path, line);
    }
    let _ = TextStyle::Body;
    let _ = Margin::same(0);
}

pub fn fmt_bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1048576.0)
    }
}

fn draw_office(ui: &mut Ui, pal: &crate::theme::Palette, rect: Rect, view: &Value) {
    let card = rect.shrink2(vec2(6.0, 6.0));
    ui.painter().rect_filled(card, CornerRadius::same(crate::ui::R_XL), pal.canvas);
    ui.painter().rect_stroke(card, CornerRadius::same(crate::ui::R_XL), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    ui.scope_builder(UiBuilder::new().max_rect(card), |ui| {
        crate::ui::solid_scroll_style(ui);
        egui::ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("office-scroll").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(14.0);
            ui.vertical_centered(|ui| {
                ui.set_max_width((card.width() - 60.0).clamp(320.0, 900.0));
                // check banner
                if let Some(check) = view.get("check") {
                    let ok = check.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                    let placeholders: Vec<String> = check
                        .get("unresolved_placeholders")
                        .and_then(|v| v.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    let problems: Vec<String> = check
                        .get("problems")
                        .and_then(|v| v.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    egui::Frame::new()
                        .fill(if ok { pal.success_soft } else { pal.danger_soft })
                        .stroke(Stroke::new(1.0_f32, if ok { pal.success } else { pal.danger }))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            if ok {
                                ui.label(RichText::new(t("Structure check passed")).size(12.0).color(pal.success).strong());
                            } else {
                                ui.label(RichText::new(t("Office check: issues found")).size(12.0).color(pal.danger).strong());
                                if !placeholders.is_empty() {
                                    ui.label(
                                        RichText::new(format!("{} {}", t("Unresolved placeholders:"), placeholders.join(", "))).size(11.5).color(pal.text),
                                    );
                                }
                                for p in problems.iter().take(12) {
                                    ui.label(RichText::new(format!("• {p}")).size(11.5).color(pal.text));
                                }
                            }
                        });
                    ui.add_space(10.0);
                }
                let kind = view.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                match kind {
                    "docx" => {
                        let paras: Vec<String> = view
                            .get("paragraphs")
                            .and_then(|v| v.as_array())
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                            .unwrap_or_default();
                        egui::Frame::new()
                            .fill(pal.surface)
                            .stroke(Stroke::new(1.0_f32, pal.border))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(22))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                    for (i, p) in paras.iter().enumerate() {
                                        if i == 0 {
                                            ui.label(RichText::new(p).size(18.0).color(pal.text).strong());
                                        } else {
                                            ui.add(egui::Label::new(RichText::new(p).size(13.0).color(pal.text)).wrap());
                                        }
                                        ui.add_space(3.0);
                                    }
                                });
                            });
                        if let Some(tables) = view.get("tables").and_then(|v| v.as_array()) {
                            for (ti, tbl) in tables.iter().enumerate() {
                                ui.add_space(8.0);
                                let rows = tbl.as_array().cloned().unwrap_or_default();
                                // Wide tables scroll horizontally instead of spilling past the card.
                                egui::ScrollArea::horizontal().scroll_source(crate::ui::wheel_scroll()).id_salt(("docx-table-scroll", ti)).show(ui, |ui| {
                                    egui::Grid::new(("docx-table", ti)).striped(true).show(ui, |ui| {
                                        for (ri, row) in rows.iter().enumerate() {
                                            if let Some(cells) = row.as_array() {
                                                for c in cells {
                                                    let txt = c.as_str().map(str::to_string).unwrap_or_else(|| c.to_string());
                                                    ui.label(RichText::new(txt).size(12.0).color(pal.text).strong());
                                                }
                                                ui.end_row();
                                            }
                                            let _ = ri;
                                        }
                                    });
                                });
                            }
                        }
                    }
                    "pptx" => {
                        let slides = view.get("slides").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                        for (i, slide) in slides.iter().enumerate() {
                            let items: Vec<String> =
                                slide.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
                            egui::Frame::new()
                                .fill(pal.surface)
                                .stroke(Stroke::new(1.0_f32, pal.border))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::same(16))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                        ui.label(RichText::new(format!("{} {}", t("Slide"), i + 1)).size(11.0).color(pal.muted));
                                        if let Some(first) = items.first() {
                                            ui.label(RichText::new(first).size(16.0).color(pal.text).strong());
                                        }
                                        for b in items.iter().skip(1) {
                                            ui.add(egui::Label::new(RichText::new(format!("• {b}")).size(12.5).color(pal.text_2)).wrap());
                                        }
                                    });
                                });
                            ui.add_space(8.0);
                        }
                    }
                    "xlsx" => {
                        let sheets = view.get("sheets").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                        for (si, sh) in sheets.iter().enumerate() {
                            let name = sh.get("name").and_then(|v| v.as_str()).unwrap_or("Sheet");
                            let rows = sh.get("cells").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                            egui::Frame::new()
                                .fill(pal.surface)
                                .stroke(Stroke::new(1.0_f32, pal.border))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                        ui.label(RichText::new(name).size(13.0).color(pal.text).strong());
                                        egui::ScrollArea::horizontal().scroll_source(crate::ui::wheel_scroll()).id_salt(("xlsx-h", si)).show(ui, |ui| {
                                            egui::Grid::new(("xlsx-grid", si)).striped(true).show(ui, |ui| {
                                                for row in &rows {
                                                    if let Some(cells) = row.as_array() {
                                                        for c in cells {
                                                            let txt = c.as_str().map(str::to_string).unwrap_or_else(|| c.to_string());
                                                            ui.label(RichText::new(crate::ui::truncate(&txt, 32)).size(11.5).color(pal.text));
                                                        }
                                                        ui.end_row();
                                                    }
                                                }
                                            });
                                        });
                                    });
                                });
                            ui.add_space(8.0);
                        }
                    }
                    _ => {
                        ui.label(RichText::new(tv("Unsupported preview kind: {kind}", &[("kind", kind)])).size(12.0).color(pal.muted));
                    }
                }
            });
            ui.add_space(16.0);
        });
    });
    let _ = Btn::Ghost;
}

#[cfg(test)]
mod editor_cache_tests {
    use super::*;

    #[test]
    fn two_file_paths_have_distinct_persistent_editor_caches() {
        let ctx = egui::Context::default();
        let a1 = editor_render_cache(&ctx, "src/a.rs");
        let b1 = editor_render_cache(&ctx, "src/b.rs");
        let a2 = editor_render_cache(&ctx, "src/a.rs");
        assert!(Arc::ptr_eq(&a1, &a2), "re-fetching same path must find its own cache");
        assert!(!Arc::ptr_eq(&a1, &b1), "different files must not share one eviction slot");
        for i in 0..EDITOR_CACHE_POOL_CAP {
            let _ = editor_render_cache(&ctx, &format!("src/extra_{i}.rs"));
        }
        let a3 = editor_render_cache(&ctx, "src/a.rs");
        assert!(!Arc::ptr_eq(&a1, &a3), "oldest cache must be evicted once pool exceeds cap");
    }
}
