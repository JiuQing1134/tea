//! Debug (DAP) side panel: launch form (program / args / adapter / stop on
//! entry), transport controls, breakpoint list with condition editing, call
//! stack, locals, evaluate and watch expressions.
//!
//! The heavy lifting (adapter process, DAP requests) happens on the debug
//! worker thread in `crate::debug`; this module only reads JSON snapshots from
//! `NativeApp::debug_state` and sends requests through `NativeApp::debug_*`.

use eframe::egui::{self, vec2, Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, Sense, Stroke, Ui};

use crate::app::NativeApp;
use crate::i18n::t;
use crate::theme::Palette;
use crate::ui::Btn;

fn file_name(path: &str) -> String {
    path.replace('\\', "/").rsplit('/').next().unwrap_or(path).to_string()
}

fn short_session(id: &str) -> String {
    id.to_string()
}

fn section_title(ui: &mut Ui, pal: &Palette, title: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(title).size(11.0).color(pal.muted).strong());
    ui.add_space(2.0);
}

/// A debug-panel input: the app-wide 28 px `text_field` in the 12 px monospace face, so the
/// boxes line up with the 28 px buttons beside them. `width` is the inner text width; the
/// outer box adds `FIELD_PAD_X`.
fn field(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str, width: f32) -> egui::Response {
    crate::ui::text_field(ui, pal, value, hint, width.max(40.0), true)
}

/// Inner width for a field that shares its row with a right-hand button labelled `label`,
/// so the field's outer box plus the button fill `ui.available_width()` exactly.
fn field_width(ui: &Ui, label: &str) -> f32 {
    (ui.available_width() - crate::ui::button_width(ui, label) - ui.spacing().item_spacing.x - crate::ui::FIELD_PAD_X).max(40.0)
}

pub fn draw(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let st = app.debug_state.clone();
    let state = st.get("state").and_then(|v| v.as_str()).unwrap_or("idle").to_string();
    let busy = app.debug.snapshot.lock().map(|s| s.busy).unwrap_or(false);
    let active_id = st.get("active_id").and_then(|v| v.as_str()).map(str::to_string);
    let has_session = active_id.is_some();

    // ---- status row: state pill + program + spinner while a request runs
    ui.horizontal(|ui| {
        let (fg, bg) = match state.as_str() {
            "stopped" => (pal.warning, pal.warning_soft),
            "running" => (pal.primary_ink, pal.primary_soft),
            _ => (pal.muted, pal.surface_2),
        };
        let label = if state == "idle" { t("idle") } else { t(&state) };
        crate::ui::pill(ui, pal, &label, fg, bg, crate::ui::alpha(fg, 60));
        if busy {
            ui.spinner();
        }
        if let Some(p) = st.get("program").and_then(|v| v.as_str()) {
            // Truncate by measured width to the room left beside the pill/spinner.
            let prog = file_name(p);
            let prog_show = crate::ui::truncate_width(ui.painter(), &prog, FontId::proportional(11.0), (ui.available_width() - 4.0).max(40.0));
            ui.label(RichText::new(prog_show).size(11.0).color(pal.muted));
        }
    });

    // Sessions (multi-session: click a chip to make it the active session).
    let sessions = st.get("sessions").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if sessions.len() > 1 {
        ui.horizontal_wrapped(|ui| {
            for s in &sessions {
                let id = s.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty() {
                    continue;
                }
                let active = active_id.as_deref() == Some(id);
                let tip =
                    format!("{} · {}\n{}", s.get("program").and_then(|v| v.as_str()).unwrap_or(""), s.get("state").and_then(|v| v.as_str()).unwrap_or(""), id);
                if crate::ui::text_button(ui, pal, &short_session(id), if active { Btn::Soft } else { Btn::Ghost }, true).on_hover_text(tip).clicked()
                    && !active
                {
                    app.debug_select_session(id);
                }
            }
        });
    }

    if let Some(err) = &app.debug_error {
        ui.add(egui::Label::new(RichText::new(err).size(11.0).color(pal.danger)).wrap());
    }
    if state == "exited" {
        if let Some(detail) = st.pointer("/exited/detail").and_then(|v| v.as_str()) {
            let code = st.pointer("/exited/code").and_then(|v| v.as_i64());
            let msg = match code {
                Some(c) => format!("{detail} (code {c})"),
                None => detail.to_string(),
            };
            ui.add(egui::Label::new(RichText::new(msg).size(11.0).color(pal.muted)).wrap());
        }
    }

    // ---- launch form
    section_title(ui, pal, &t("Launch"));
    ui.label(RichText::new(t("Program")).size(11.0).color(pal.text_2));
    field(ui, pal, &mut app.debug_program, &t("Program (e.g. script.py or target/debug/app)"), f32::INFINITY);
    ui.label(RichText::new(t("Arguments")).size(11.0).color(pal.text_2));
    field(ui, pal, &mut app.debug_args, "--flag value", f32::INFINITY);
    ui.label(RichText::new(t("Adapter")).size(11.0).color(pal.text_2));
    let saved_adapter = app.debug_adapter.clone();
    field(ui, pal, &mut app.debug_adapter, &t("auto (debugpy / lldb-dap)"), f32::INFINITY);
    if saved_adapter != app.debug_adapter {
        app.save_settings();
    }
    ui.checkbox(&mut app.debug_stop_on_entry, RichText::new(t("Stop on entry")).size(11.5).color(pal.text));
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        if crate::ui::text_button(ui, pal, &format!("▶ {}", t("Launch")), Btn::Primary, !busy).on_hover_text("F5").clicked() {
            app.debug_launch();
        }
        let mut stop_clicked = false;
        if crate::ui::text_button(ui, pal, &format!("■ {}", t("Stop")), Btn::DangerGhost, has_session).on_hover_text("Shift+F5").clicked() {
            stop_clicked = true;
        }
        if stop_clicked {
            let sid = app.debug_active_session();
            app.debug_action("terminate", sid);
        }
    });

    // ---- transport controls (only with a live session)
    if has_session {
        let stopped = state == "stopped";
        let running = state == "running";
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if running && crate::ui::text_button(ui, pal, &t("Pause"), Btn::Soft, !busy).clicked() {
                app.debug_action("pause", None);
            }
            if stopped && !busy {
                if crate::ui::text_button(ui, pal, &t("Continue"), Btn::Primary, true).on_hover_text("F5").clicked() {
                    app.debug_action("continue", None);
                }
                if crate::ui::text_button(ui, pal, &t("Next"), Btn::Soft, true).on_hover_text("F10").clicked() {
                    app.debug_action("next", None);
                }
                if crate::ui::text_button(ui, pal, &t("Step in"), Btn::Soft, true).on_hover_text("F11").clicked() {
                    app.debug_action("step_in", None);
                }
                if crate::ui::text_button(ui, pal, &t("Step out"), Btn::Soft, true).on_hover_text("Shift+F11").clicked() {
                    app.debug_action("step_out", None);
                }
            }
        });
        if stopped {
            if let Some(reason) = st.pointer("/stopped/reason").and_then(|v| v.as_str()) {
                let desc = st.pointer("/stopped/description").and_then(|v| v.as_str()).unwrap_or("");
                let text = if desc.is_empty() { reason.to_string() } else { format!("{reason} · {desc}") };
                ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&text, 70)).size(11.0).color(pal.muted)).wrap());
            }
        }
    }

    // ---- breakpoints
    section_title(ui, pal, &format!("{} ({})", t("Breakpoints"), app.debug_bps.len()));
    if app.debug_bps.is_empty() {
        ui.add(egui::Label::new(RichText::new(t("No breakpoints")).size(11.0).color(pal.muted)).wrap());
    }
    let mut remove_idx: Option<usize> = None;
    let mut set_cond: Option<(usize, String)> = None;
    let mut start_edit: Option<(usize, String)> = None;
    let mut cancel_edit = false;
    for (i, b) in app.debug_bps.clone().iter().enumerate() {
        let editing = app.debug_bp_edit.as_ref().map(|(ei, _)| *ei == i).unwrap_or(false);
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_MD))
            .inner_margin(Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        let (dot, _) = ui.allocate_exact_size(vec2(10.0, 14.0), Sense::hover());
                        ui.painter().circle_filled(dot.center(), 3.5, if b.condition.is_some() { pal.warning } else { pal.danger });
                        // Truncate to the room left beside the two 18 px icon buttons instead
                        // of a fixed 20-character cut that could still overlap them.
                        let spacing = ui.spacing().item_spacing.x;
                        let icons_w = 18.0 * 2.0 + spacing;
                        let label_max = (ui.available_width() - icons_w - spacing - 4.0).max(40.0);
                        let label = format!("{}:{}", file_name(&b.path), b.line);
                        let label_show = crate::ui::truncate_width(ui.painter(), &label, FontId::monospace(11.0), label_max);
                        ui.add(egui::Label::new(RichText::new(label_show).size(11.0).color(pal.text).monospace()).selectable(false));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if crate::ui::icon_button(ui, pal, crate::icons::Icon::Trash, 18.0, false, t("Remove")).clicked() {
                                remove_idx = Some(i);
                            }
                            if crate::ui::icon_button(ui, pal, crate::icons::Icon::Edit, 18.0, false, t("Condition")).clicked() {
                                start_edit = Some((i, b.condition.clone().unwrap_or_default()));
                            }
                        });
                    });
                    if let Some(c) = &b.condition {
                        if !editing {
                            ui.add(egui::Label::new(RichText::new(format!("{}: {c}", t("Condition"))).size(10.0).color(pal.warning)).wrap());
                        }
                    }
                    if editing {
                        let mut apply = false;
                        let mut cancel = false;
                        if let Some((_, buf)) = app.debug_bp_edit.as_mut() {
                            // Wrapped so long localized button labels (e.g. German "Abbrechen")
                            // drop to the next line in the narrowest panel instead of clipping.
                            ui.horizontal_wrapped(|ui| {
                                let save_label = t("Save");
                                let cancel_label = t("Cancel");
                                let gap = ui.spacing().item_spacing.x;
                                let w = (ui.available_width()
                                    - crate::ui::button_width(ui, &save_label)
                                    - crate::ui::button_width(ui, &cancel_label)
                                    - 2.0 * gap
                                    - crate::ui::FIELD_PAD_X)
                                    .max(40.0);
                                crate::ui::text_field(ui, pal, buf, &t("Expression"), w, true);
                                if crate::ui::text_button(ui, pal, &save_label, Btn::Soft, true).clicked() {
                                    apply = true;
                                }
                                if crate::ui::text_button(ui, pal, &cancel_label, Btn::Ghost, true).clicked() {
                                    cancel = true;
                                }
                            });
                            if apply {
                                set_cond = Some((i, buf.clone()));
                            }
                            if cancel {
                                cancel_edit = true;
                            }
                        }
                    }
                });
            });
        ui.add_space(3.0);
    }
    if let Some(i) = remove_idx {
        app.debug_remove_bp(i);
    }
    if let Some((i, c)) = set_cond {
        app.debug_set_bp_condition(i, c);
        app.debug_bp_edit = None;
    }
    if let Some(e) = start_edit {
        app.debug_bp_edit = Some(e);
    }
    if cancel_edit {
        app.debug_bp_edit = None;
    }
    // Add-breakpoint rows: path + line, then condition + Add. Every box is the same 28 px
    // tall field as the buttons beside it, and fills the row width.
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let line_outer = 64.0_f32; // outer box width of the line-number field
        let path_w = (ui.available_width() - line_outer - ui.spacing().item_spacing.x - crate::ui::FIELD_PAD_X).max(40.0);
        field(ui, pal, &mut app.debug_bp_path, "path", path_w);
        field(ui, pal, &mut app.debug_bp_line, "line", (line_outer - crate::ui::FIELD_PAD_X).max(24.0));
    });
    ui.horizontal(|ui| {
        let add_label = format!("+ {}", t("Add"));
        let cond_w = field_width(ui, &add_label);
        field(ui, pal, &mut app.debug_bp_cond, &t("Condition"), cond_w);
        if crate::ui::text_button(ui, pal, &add_label, Btn::Ghost, true).clicked() {
            let line = app.debug_bp_line.trim().parse::<u32>().unwrap_or(0);
            let path = app.debug_bp_path.trim().to_string();
            let cond = if app.debug_bp_cond.trim().is_empty() { None } else { Some(app.debug_bp_cond.trim().to_string()) };
            if !path.is_empty() && line > 0 {
                app.debug_add_bp(path, line, cond);
                app.debug_bp_path.clear();
                app.debug_bp_line.clear();
                app.debug_bp_cond.clear();
            }
        }
    });

    // ---- call stack
    let frames = st.get("frames").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if !frames.is_empty() {
        section_title(ui, pal, &format!("{} ({})", t("Call stack"), frames.len()));
        for (i, f) in frames.iter().enumerate() {
            let id = f.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let name = f.get("name").and_then(|v| v.as_str()).unwrap_or("?").to_string();
            let path = f.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let line = f.get("line").and_then(|v| v.as_i64()).unwrap_or(0);
            let col = f.get("column").and_then(|v| v.as_i64()).unwrap_or(0);
            let selected = app.debug_frame == id;
            let text = format!("#{i} {name}  {}", file_name(&path));
            let states = if selected {
                // Selected frame: static selected tint; a press flashes the stronger tint.
                let sel = (pal.selected, pal.primary_ink, Color32::TRANSPARENT);
                [sel, sel, (pal.primary_soft_2, pal.primary_ink, Color32::TRANSPARENT)]
            } else {
                crate::ui::row_button_states(pal, pal.text_2)
            };
            let row_w = ui.available_width();
            // Measured truncation inside the button's padding so the label never makes the
            // button grow past the panel width.
            let label_text =
                crate::ui::truncate_width(ui.painter(), &text, FontId::proportional(11.0), (row_w - 2.0 * ui.spacing().button_padding.x - 4.0).max(40.0));
            let label = RichText::new(label_text).size(11.0);
            let resp = crate::ui::state_button(ui, true, pal.muted, states, |ui| {
                let b = egui::Button::new(label).corner_radius(CornerRadius::same(crate::ui::R_XS)).min_size(vec2(row_w, 22.0));
                ui.add(b)
            });
            let resp = resp.on_hover_text(format!("{}:{line}:{col}", if path.is_empty() { "?" } else { path.as_str() }));
            if resp.clicked() {
                app.debug_frame = id;
                let sid = app.debug_active_session();
                app.debug.action("locals", None, Some(id), None, sid);
                if !path.is_empty() {
                    let rel = app.workspace_rel(&path);
                    app.open_file_at(&rel, line.max(1) as usize, col.max(1) as usize);
                }
            }
        }
    }

    // ---- variables (locals of the selected frame)
    let locals = st.get("locals").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if !locals.is_empty() {
        section_title(ui, pal, &format!("{} ({})", t("Variables"), locals.len()));
        for v in &locals {
            let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let value = v.get("value").and_then(|x| x.as_str()).unwrap_or("");
            let ty = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
            let text = if ty.is_empty() { format!("{name} = {value}") } else { format!("{name} = {value}  ({ty})") };
            ui.add(egui::Label::new(RichText::new(text).size(11.0).color(pal.text).monospace()).wrap());
        }
    }

    // ---- evaluate
    section_title(ui, pal, &t("Evaluate"));
    let mut submit_eval = false;
    ui.horizontal(|ui| {
        let eval_label = t("Evaluate");
        let w = field_width(ui, &eval_label);
        let resp = field(ui, pal, &mut app.debug_expr, &t("Expression"), w);
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            submit_eval = true;
        }
        if crate::ui::text_button(ui, pal, &eval_label, Btn::Soft, true).clicked() {
            submit_eval = true;
        }
    });
    if submit_eval && !app.debug_expr.trim().is_empty() {
        let expr = app.debug_expr.trim().to_string();
        app.debug_eval(expr);
    }
    if let Some(ev) = st.get("eval").filter(|v| !v.is_null()) {
        let expr = ev.get("expression").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(r) = ev.get("result").and_then(|v| v.as_str()) {
            ui.add(egui::Label::new(RichText::new(format!("{expr} = {r}")).size(11.0).color(pal.success).monospace()).wrap());
        } else if let Some(e) = ev.get("error").and_then(|v| v.as_str()) {
            ui.add(egui::Label::new(RichText::new(format!("{expr} → {e}")).size(11.0).color(pal.danger).monospace()).wrap());
        }
    }

    // ---- watch expressions (persisted in UiSettings; re-evaluated at every stop)
    let watches = app.settings.debug_watch.clone();
    section_title(ui, pal, &format!("{} ({})", t("Watch"), watches.len()));
    if watches.is_empty() {
        ui.add(egui::Label::new(RichText::new(t("No watches")).size(11.0).color(pal.muted)).wrap());
    }
    let wres = st.get("watch_results").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut remove_watch: Option<usize> = None;
    for (i, expr) in watches.iter().enumerate() {
        ui.horizontal(|ui| {
            if crate::ui::icon_button(ui, pal, crate::icons::Icon::Close, 16.0, false, t("Remove")).clicked() {
                remove_watch = Some(i);
            }
            let found = wres.iter().find(|r| r.get("expression").and_then(|v| v.as_str()) == Some(expr.as_str()));
            let (val, col) = match found {
                Some(r) if r.get("result").and_then(|v| v.as_str()).is_some() => {
                    (format!("= {}", r.get("result").and_then(|v| v.as_str()).unwrap_or("")), pal.text)
                }
                Some(r) => (format!("! {}", r.get("error").and_then(|v| v.as_str()).unwrap_or("error")), pal.danger),
                None => ("—".to_string(), pal.muted),
            };
            // Single-line row: truncate by measured width to the room left beside the 16 px
            // remove button (full expression + value in the hover tooltip) so a long watch
            // never wraps the text while the Close icon stays centred on the row.
            let line = format!("{expr} {val}");
            let max_w = (ui.available_width() - 2.0).max(40.0);
            let show = crate::ui::truncate_width(ui.painter(), &line, FontId::monospace(11.0), max_w);
            let resp = ui.add(egui::Label::new(RichText::new(show.clone()).size(11.0).color(col).monospace()).selectable(false));
            if show != line {
                resp.on_hover_text(&line);
            }
        });
    }
    let mut add_watch = false;
    ui.horizontal(|ui| {
        let add_label = t("Add");
        let w = field_width(ui, &add_label);
        let resp = field(ui, pal, &mut app.debug_watch_input, &t("Expression"), w);
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            add_watch = true;
        }
        if crate::ui::text_button(ui, pal, &add_label, Btn::Soft, true).clicked() {
            add_watch = true;
        }
    });
    if add_watch && !app.debug_watch_input.trim().is_empty() {
        let mut list = app.settings.debug_watch.clone();
        list.push(app.debug_watch_input.trim().to_string());
        app.debug_watch_input.clear();
        app.debug_set_watch(list);
    }
    if let Some(i) = remove_watch {
        let mut list = app.settings.debug_watch.clone();
        if i < list.len() {
            list.remove(i);
        }
        app.debug_set_watch(list);
    }

    // Keep repainting while a debug request is in flight (launch / continue).
    if busy {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}
