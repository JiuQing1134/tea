//! Quick Open palette (Ctrl+P files, Ctrl+Shift+O / `@` symbols).

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Key, Margin, Rect, RichText, Sense, Stroke};
use serde_json::Value;

use crate::app::NativeApp;
use crate::icons::{self, Icon};
use crate::i18n::t;

enum Pick {
    None,
    File(String),
    Symbol(String, usize, usize),
}

pub fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    if !app.quick.open {
        return;
    }
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let mut backdrop_clicked = false;
    egui::Area::new(egui::Id::new("quick-backdrop")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
        let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
        ui.painter().rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(30, 41, 59, 64));
        if resp.clicked() {
            backdrop_clicked = true;
        }
    });
    if backdrop_clicked {
        app.quick.open = false;
        return;
    }

    let q = app.quick.query.trim().to_string();
    let at_prefix = q.starts_with('@');
    let stripped = if at_prefix { q[1..].trim().to_string() } else { q.clone() };
    let symbols_only = app.quick.symbols_only || at_prefix;
    let want_symbols = stripped.chars().count() >= if symbols_only { 1 } else { 2 };

    // Build the row list first so keyboard navigation matches what is drawn.
    let mut rows: Vec<(String, String, Pick)> = Vec::new();
    if !symbols_only {
        for (i, f) in app.quick.files.iter().enumerate() {
            if i >= 14 {
                break;
            }
            let path = f.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
            rows.push((path.clone(), String::new(), Pick::File(path)));
        }
    }
    if want_symbols {
        for (i, s) in app.quick.symbols.iter().enumerate() {
            if i >= 12 {
                break;
            }
            let name = s.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let kind = s.get("kind").and_then(|v| v.as_str()).unwrap_or("symbol").to_string();
            let path = s.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let line = s.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let col = s.get("col").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            rows.push((name, format!("{kind} · {path}:{line}"), Pick::Symbol(path, line, col)));
        }
    }
    let n = rows.len();
    if n == 0 {
        app.quick.active = 0;
    } else {
        app.quick.active = app.quick.active.min(n - 1);
    }

    // Keyboard navigation (works while the input has focus).
    let (down, up, enter, esc) = ctx.input(|i| (i.key_pressed(Key::ArrowDown), i.key_pressed(Key::ArrowUp), i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    if esc {
        app.quick.open = false;
        return;
    }
    if down && n > 0 {
        app.quick.active = (app.quick.active + 1) % n;
    }
    if up && n > 0 {
        app.quick.active = if app.quick.active == 0 { n - 1 } else { app.quick.active - 1 };
    }
    let mut pick: Pick = Pick::None;
    if enter && n > 0 {
        if let Some((_, _, p)) = rows.get(app.quick.active) {
            pick = match p {
                Pick::File(path) => Pick::File(path.clone()),
                Pick::Symbol(path, line, col) => Pick::Symbol(path.clone(), *line, *col),
                Pick::None => Pick::None,
            };
        }
    }

    let w = (screen.width() - 60.0).clamp(320.0, 620.0);
    let pos = pos2((screen.center().x - w / 2.0).max(8.0), screen.top() + 72.0);
    egui::Area::new(egui::Id::new("quick-palette")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::same(10))
            .shadow(egui::Shadow { offset: [0, 12], blur: 40, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(w - 20.0);
                // Input row
                ui.horizontal(|ui| {
                    let (ir, _) = ui.allocate_exact_size(vec2(20.0, 24.0), Sense::hover());
                    icons::draw(ui.painter(), Rect::from_center_size(ir.center(), vec2(15.0, 15.0)), Icon::Search, pal.muted);
                    let hint = if symbols_only { t("Search workspace symbols…") } else { t("Search files by name…  (type @ to search symbols)") };
                    let te = egui::TextEdit::singleline(&mut app.quick.query).frame(false).hint_text(RichText::new(hint).color(pal.placeholder).size(14.0)).desired_width(w - 60.0).font(FontId::proportional(14.0)).text_color(pal.text);
                    let resp = ui.add(te);
                    if app.quick.focus {
                        resp.request_focus();
                        app.quick.focus = false;
                    }
                    if resp.changed() {
                        app.quick.pending = true;
                        app.quick.last_change = Some(std::time::Instant::now());
                        app.quick.active = 0;
                        ctx.request_repaint_after(std::time::Duration::from_millis(50));
                    }
                });
                ui.add_space(2.0);
                ui.painter().rect_filled(Rect::from_center_size(ui.cursor().center_top(), vec2(ui.available_width(), 1.0)), 0.0, pal.border);
                ui.add_space(4.0);
                if app.quick.loading && n == 0 {
                    ui.label(RichText::new(t("Loading")).size(12.0).color(pal.muted));
                }
                if let Some(e) = &app.quick.error {
                    ui.label(RichText::new(e).size(12.0).color(pal.danger));
                }
                let max_rows = 14;
                egui::ScrollArea::vertical().id_salt("quick-rows").max_height(360.0).auto_shrink([false, true]).show(ui, |ui| {
                    for (i, (title, sub, p)) in rows.iter().enumerate().take(max_rows) {
                        let active = i == app.quick.active;
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
                        if active {
                            ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), pal.selected);
                        } else if resp.hovered() {
                            ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), pal.surface_2);
                        }
                        let ico = match p {
                            Pick::File(_) => Icon::File,
                            Pick::Symbol(..) => Icon::Code,
                            Pick::None => Icon::File,
                        };
                        icons::draw(ui.painter(), Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(14.0, 14.0)), ico, if active { pal.primary_ink } else { pal.muted });
                        ui.painter().text(pos2(rect.left() + 28.0, rect.center().y), Align2::LEFT_CENTER, crate::ui::truncate(title, 52), FontId::proportional(12.5), if active { pal.primary_ink } else { pal.text });
                        if !sub.is_empty() {
                            ui.painter().text(pos2(rect.right() - 8.0, rect.center().y), Align2::RIGHT_CENTER, crate::ui::truncate(sub, 44), FontId::proportional(10.5), pal.muted);
                        }
                        if resp.clicked() {
                            // handled after the closure via the Pick slot below
                            app.quick.active = i;
                        }
                        if resp.double_clicked() {
                            app.quick.active = i;
                        }
                    }
                });
                if n == 0 && !app.quick.loading && app.quick.error.is_none() {
                    ui.label(RichText::new(t("No matching files")).size(12.0).color(pal.muted));
                }
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    let idx = app.quick.indexed.unwrap_or(0);
                    ui.label(RichText::new(crate::i18n::tv("indexed {n} file", &[("n", &idx.to_string())])).size(10.5).color(pal.muted));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new("↑↓ · Enter · Esc").size(10.5).color(pal.muted));
                    });
                });
            });
    });

    // Resolve click selection (outside the closure borrow).
    let clicked = ctx.input(|i| i.pointer.primary_clicked().then(|| i.pointer.interact_pos()).flatten());
    if let Some(p) = clicked {
        // If the click landed on a row inside the palette, use the active row.
        if let Some((_, _, pk)) = rows.get(app.quick.active) {
            // Only treat as a pick when the click was not on the input line (top 40px) or footer.
            if p.y > pos.y + 44.0 && p.y < pos.y + 44.0 + 360.0 && p.x > pos.x && p.x < pos.x + w {
                pick = match pk {
                    Pick::File(path) => Pick::File(path.clone()),
                    Pick::Symbol(path, line, col) => Pick::Symbol(path.clone(), *line, *col),
                    Pick::None => Pick::None,
                };
            }
        }
    }
    if let Pick::File(path) = &pick {
        if !path.is_empty() {
            app.quick.open = false;
            app.quick.query.clear();
            app.open_file(path);
        }
    }
    if let Pick::Symbol(path, line, col) = &pick {
        if !path.is_empty() {
            app.quick.open = false;
            app.quick.query.clear();
            app.open_file_at(path, *line, *col);
        }
    }
    let _ = Value::Null;
    let _: Option<String> = None;
}
