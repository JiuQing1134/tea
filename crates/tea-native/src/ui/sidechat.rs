//! Side-question panel: a docked right-hand column beside the chat that asks the model
//! about the conversation (usually quoting selected text) without touching the main chat's
//! history, turn or composer. Questions are sent as `side_question` RPC commands on the
//! active chat's sidecar; answers stream in through `side_question_delta` records and are
//! resolved by the final `side_question` response (see `NativeApp::handle_side_record`).

use eframe::egui::{self, pos2, vec2, Align, Color32, CornerRadius, FontId, Id, Key, Layout, Margin, Rect, RichText, ScrollArea, Stroke, Ui, UiBuilder};

use crate::app::NativeApp;
use crate::i18n::t;
use crate::icons::Icon;
use crate::state::SideMessage;
use crate::theme::Palette;
use crate::ui::{markdown, Btn};

/// Horizontal padding inside the panel.
const PAD: f32 = 12.0;
/// Header height (title + subtitle row, above the separator).
const HEADER_H: f32 = 56.0;
/// Font size used inside the side conversation bubbles.
const BODY_SIZE: f32 = 12.2;

/// Clear the per-frame rects recorded for the headless tests (called when the panel is closed).
pub fn clear_rects(app: &mut NativeApp) {
    app.side_chat_rect = None;
    app.side_chat_reset_rect = None;
    app.side_chat_close_rect = None;
    app.side_chat_input_rect = None;
    app.side_chat_send_rect = None;
    app.side_chat_stop_rect = None;
    app.side_chat_quote_rects.clear();
}

/// Height of the side composer's text input for `draft` (2 rows minimum, 7 rows maximum;
/// longer drafts scroll inside the input).
fn input_height(ctx: &egui::Context, draft: &str, width: f32) -> f32 {
    let font = FontId::proportional(12.5);
    let (row_h, text_h) = ctx.fonts_mut(|f| {
        let row_h = f.row_height(&font);
        let h = if draft.is_empty() { 0.0 } else { f.layout(draft.to_string(), font.clone(), Color32::PLACEHOLDER, width.max(40.0)).size().y };
        (row_h, h)
    });
    (text_h.max(row_h * 2.0) + 6.0).min(row_h * 7.0 + 6.0)
}

/// Height of the composer card (input + button row + paddings).
fn composer_height(ctx: &egui::Context, draft: &str, width: f32) -> f32 {
    input_height(ctx, draft, width - 16.0) + 6.0 + 28.0 + 14.0
}

/// Draw the docked side-question panel inside `rect` (the right-hand column of the main
/// content area). The caller only invokes this while `app.side_chat.open` is true.
pub fn draw(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    clear_rects(app);
    app.side_chat_rect = Some(rect);
    if rect.width() < 120.0 || rect.height() < 140.0 {
        return; // too small to lay out (e.g. while the window is being minimized/resized)
    }
    let pal: &'static Palette = app.theme.palette();
    ui.painter().rect_filled(rect, 0.0, pal.surface);
    // 1 px seam on the left edge, matching the splitter divider.
    ui.painter().rect_filled(Rect::from_min_max(rect.min, pos2(rect.left() + 1.0, rect.bottom())), 0.0, pal.border);

    let messages = app.side_chat.messages.clone();
    let streaming = app.side_chat.streaming;
    let draft_empty = app.side_chat.draft.trim().is_empty();

    // ---- header: title + subtitle, Clear + close ----
    let header = Rect::from_min_max(pos2(rect.left() + PAD, rect.top() + 2.0), pos2(rect.right() - PAD, rect.top() + HEADER_H));
    let sep_y = rect.top() + HEADER_H;
    ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), sep_y), pos2(rect.right(), sep_y + 1.0)), 0.0, pal.border);
    let close_rect = Rect::from_min_size(pos2(header.right() - 26.0, header.top() + 7.0), vec2(26.0, 26.0));
    let reset_label = t("Clear");
    let reset_w = crate::ui::button_width(ui, &reset_label);
    let reset_rect = Rect::from_min_size(pos2(close_rect.left() - 4.0 - reset_w, header.top() + 6.0), vec2(reset_w, 28.0));
    let title_rect = Rect::from_min_max(header.min, pos2(reset_rect.left() - 8.0, header.bottom()));
    let title = t("Side question");
    let subtitle_full = t("Asks only — does not affect the main conversation");
    let subtitle = crate::ui::truncate_width(ui.painter(), &subtitle_full, FontId::proportional(10.5), title_rect.width());
    ui.scope_builder(UiBuilder::new().max_rect(title_rect).layout(Layout::top_down(Align::Min)), |ui| {
        ui.add_space(4.0);
        ui.label(RichText::new(title).size(14.5).color(pal.text).strong());
        ui.label(RichText::new(subtitle).size(10.5).color(pal.muted));
    });
    let can_reset = !messages.is_empty() || streaming;
    let reset_resp = ui
        .scope_builder(UiBuilder::new().max_rect(reset_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
            crate::ui::text_button(ui, pal, &reset_label, Btn::Subtle, can_reset)
        })
        .inner
        .on_hover_text(t("Clear the side conversation"));
    app.side_chat_reset_rect = Some(reset_resp.rect);
    let close_resp = ui
        .scope_builder(UiBuilder::new().max_rect(close_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
            crate::ui::icon_button(ui, pal, Icon::Close, 26.0, false, t("Close"))
        })
        .inner;
    app.side_chat_close_rect = Some(close_resp.rect);

    // ---- composer geometry (bottom) ----
    let comp_w = (rect.width() - 2.0 * PAD).max(80.0);
    let comp_h = composer_height(ctx, &app.side_chat.draft, comp_w);
    let composer_rect = Rect::from_min_max(pos2(rect.left() + PAD, rect.bottom() - 10.0 - comp_h), pos2(rect.right() - PAD, rect.bottom() - 10.0));
    let msgs_rect = Rect::from_min_max(pos2(rect.left() + PAD, sep_y + 8.0), pos2(rect.right() - PAD, (composer_rect.top() - 8.0).max(sep_y + 8.0)));

    // ---- message list ----
    let mut quote_click: Option<usize> = None;
    let mut quote_rects: Vec<(usize, Rect)> = Vec::new();
    let hint = t("Ask a question about this conversation without changing it. Select text in the chat and choose “Side question” to quote it here.");
    ui.scope_builder(UiBuilder::new().max_rect(msgs_rect), |ui| {
        ui.set_clip_rect(msgs_rect);
        crate::ui::solid_scroll_style(ui);
        ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("sidechat-scroll").auto_shrink([false, false]).stick_to_bottom(true).show(
            ui,
            |ui| {
                ui.set_width(ui.available_width());
                if messages.is_empty() {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(RichText::new(&hint).size(12.0).color(pal.muted)).wrap());
                    return;
                }
                for (idx, msg) in messages.iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(12.0);
                    }
                    draw_question(ui, pal, &msg.question);
                    ui.add_space(5.0);
                    let (quote_rect, clicked) = draw_answer(ui, pal, idx, msg);
                    if let Some(r) = quote_rect {
                        quote_rects.push((idx, r));
                    }
                    if clicked {
                        quote_click = Some(idx);
                    }
                }
            },
        );
    });
    app.side_chat_quote_rects = quote_rects;

    // ---- composer card: multiline input + buttons row ----
    let bg = ui.painter().clone();
    bg.rect_filled(composer_rect, CornerRadius::same(12), pal.surface_2);
    bg.rect_stroke(composer_rect, CornerRadius::same(12), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    let inner = composer_rect.shrink2(vec2(8.0, 7.0));
    let row_h = 28.0;
    let input_rect = Rect::from_min_max(inner.min, pos2(inner.right(), (inner.bottom() - row_h - 4.0).max(inner.top() + 20.0)));
    let row_rect = Rect::from_min_max(pos2(inner.left(), (inner.bottom() - row_h).max(input_rect.bottom() + 2.0)), inner.max);

    let input_id = Id::new("side-question-input");
    let focused_prev = ctx.memory(|m| m.has_focus(input_id));
    // IME guard (same rule as the main composer): while a preedit is active, Enter confirms
    // the composition instead of sending; a commit in the same frame as Enter suppresses send.
    let (ime_preedit, ime_committed) = ctx.input(|i| {
        let mut preedit = app.side_chat.ime_active;
        let mut committed = false;
        for ev in &i.events {
            if let egui::Event::Ime(ime) = ev {
                match ime {
                    egui::ImeEvent::Preedit(text) => preedit = !text.is_empty(),
                    egui::ImeEvent::Commit(_) => {
                        preedit = false;
                        committed = true;
                    }
                    egui::ImeEvent::Disabled => preedit = false,
                    egui::ImeEvent::Enabled => {}
                }
            }
        }
        (preedit, committed)
    });
    app.side_chat.ime_active = ime_preedit;
    // Plain Enter sends (consumed before the multiline TextEdit sees it); Shift+Enter keeps
    // inserting a newline.
    let enter_send = focused_prev
        && !ime_preedit
        && ctx.input_mut(|i| {
            let plain_enter =
                |e: &egui::Event| matches!(e, egui::Event::Key { key: Key::Enter, pressed: true, modifiers, .. } if !modifiers.shift && !modifiers.alt);
            let had = i.events.iter().any(plain_enter);
            if had {
                i.events.retain(|e| !plain_enter(e));
            }
            had
        });
    let enter_commit_only = enter_send && ime_committed;

    let placeholder = t("Ask a side question… (Enter to send, Shift+Enter for newline)");
    let want_focus = app.side_chat.focus;
    app.side_chat.focus = false;
    let input_h = input_rect.height();
    let resp = ui
        .scope_builder(UiBuilder::new().max_rect(input_rect), |ui| {
            ScrollArea::vertical()
                .scroll_source(crate::ui::wheel_scroll())
                .id_salt("sidechat-input-scroll")
                .max_height(input_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let edit = egui::TextEdit::multiline(&mut app.side_chat.draft)
                        .id(input_id)
                        .frame(false)
                        .hint_text(RichText::new(placeholder).color(pal.placeholder).size(12.0))
                        .desired_width(ui.available_width())
                        .desired_rows(2)
                        .font(FontId::proportional(12.5))
                        .text_color(pal.text);
                    ui.add(edit)
                })
                .inner
        })
        .inner;
    app.side_chat_input_rect = Some(resp.rect);
    if want_focus {
        resp.request_focus();
        if let Some(mut state) = egui::widgets::text_edit::TextEditState::load(ctx, input_id) {
            let end = egui::text::CCursor::new(app.side_chat.draft.chars().count());
            state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.store(ctx, input_id);
        }
    }
    if resp.changed() {
        ctx.request_repaint();
    }
    if enter_send && !enter_commit_only {
        app.send_side_question();
    }

    // ---- buttons row: hint on the left, Stop (while streaming) + Send on the right ----
    let mut send = false;
    let mut stop = false;
    let can_send = !draft_empty && !streaming;
    let hint_text = if streaming { t("Answering…") } else { t("Enter to send · Shift+Enter for newline") };
    let send_label = t("Send");
    let stop_label = t("Stop");
    ui.scope_builder(UiBuilder::new().max_rect(row_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let send_resp = crate::ui::text_button(ui, pal, &send_label, Btn::Primary, can_send).on_hover_text(t("Send the side question"));
            app.side_chat_send_rect = Some(send_resp.rect);
            if send_resp.clicked() && can_send {
                send = true;
            }
            if streaming {
                let stop_resp = crate::ui::text_button(ui, pal, &stop_label, Btn::DangerGhost, true).on_hover_text(t("Stop the side question"));
                app.side_chat_stop_rect = Some(stop_resp.rect);
                if stop_resp.clicked() {
                    stop = true;
                }
            }
            let avail = ui.available_width().max(0.0);
            let shown = crate::ui::truncate_width(ui.painter(), &hint_text, FontId::proportional(10.5), (avail - 4.0).max(30.0));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(shown).size(10.5).color(pal.muted)).selectable(false));
            });
        });
    });

    // ---- apply header / answer actions after all drawing finished ----
    if close_resp.clicked() {
        app.close_side_question();
    } else if reset_resp.clicked() && can_reset {
        app.reset_side_question();
    }
    if stop {
        app.cancel_side_question();
    }
    if send {
        app.send_side_question();
    }
    if let Some(i) = quote_click {
        if let Some(msg) = messages.get(i) {
            let answer = msg.answer.clone();
            app.quote_to_composer(&answer, ctx);
        }
    }
}

/// One right-aligned question bubble. The question may open with a `> ` blockquote of the
/// text the user selected in the chat; Markdown renders that as a quote card.
fn draw_question(ui: &mut Ui, pal: &Palette, question: &str) {
    let avail = ui.available_width();
    if avail < 60.0 {
        return;
    }
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        egui::Frame::new().fill(pal.primary_soft).corner_radius(CornerRadius::same(12)).inner_margin(Margin::symmetric(11, 7)).show(ui, |ui| {
            ui.set_max_width((avail * 0.86).max(100.0));
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                markdown::draw_sized(ui, pal, question, BODY_SIZE);
            });
        });
    });
}

/// One answer bubble: optional reasoning header, streamed Markdown answer (with a caret
/// while streaming), cancelled tag, error text and — for completed answers — the
/// "Quote to composer" button. Returns `(button rect, clicked)` for that button.
fn draw_answer(ui: &mut Ui, pal: &Palette, idx: usize, msg: &SideMessage) -> (Option<Rect>, bool) {
    let mut quote_rect = None;
    let mut clicked = false;
    egui::Frame::new().fill(pal.assistant_bubble).corner_radius(CornerRadius::same(12)).inner_margin(Margin::symmetric(11, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if !msg.reasoning.trim().is_empty() {
            egui::CollapsingHeader::new(RichText::new(t("Reasoning")).size(11.0).color(pal.muted))
                .id_salt(("sidechat-reasoning", idx))
                .default_open(false)
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(&msg.reasoning).size(11.5).color(pal.muted)).wrap());
                });
            ui.add_space(3.0);
        }
        if msg.answer.is_empty() {
            if msg.streaming {
                ui.horizontal(|ui| {
                    crate::ui::working::dots(ui, pal.muted);
                });
            }
        } else if msg.streaming {
            markdown::draw_sized(ui, pal, &format!("{}▌", msg.answer), BODY_SIZE);
        } else {
            markdown::draw_sized(ui, pal, &msg.answer, BODY_SIZE);
        }
        if msg.cancelled {
            ui.label(RichText::new(format!("({})", t("Cancelled"))).size(11.0).color(pal.muted));
        }
        if let Some(err) = &msg.error {
            ui.add(egui::Label::new(RichText::new(err).size(11.5).color(pal.danger)).wrap());
        }
        if !msg.streaming && msg.error.is_none() && !msg.answer.trim().is_empty() {
            ui.add_space(2.0);
            let resp =
                crate::ui::text_button(ui, pal, &t("Quote to composer"), Btn::Subtle, true).on_hover_text(t("Put this answer in the main composer as a quote"));
            quote_rect = Some(resp.rect);
            if resp.clicked() {
                clicked = true;
            }
        }
    });
    (quote_rect, clicked)
}
