//! Desktop-like drag text selection across the whole window.
//!
//! egui's built-in label selection only spans widgets that happen to sit in the same
//! visual column, and only labels that opt in. Tea instead treats every painted text
//! row of the active layer as one document in paint order: pressing anywhere (not on
//! a draggable widget and not inside a focused text input) and dragging selects every
//! text row between the press point and the pointer — across panels, bubbles and
//! notices. Releasing copies the selected text to the clipboard; `Ctrl+C` copies it
//! again; a new press, Escape or a wheel scroll clears the selection.
//!
//! Widgets that claim a drag (window/title bar drag, sidebar sash, composer resize
//! handle, sliders, scroll bars, future file drag-and-drop) win: once egui reports an
//! active dragged widget no selection is started or kept.

use eframe::egui::layers::ShapeIdx;
use eframe::egui::text::CCursor;
use eframe::egui::text_selection::visuals::paint_text_selection;
use eframe::egui::text_selection::CCursorRange;
use eframe::egui::{Context, Event, Galley, Id, Key, LayerId, Pos2, Rect, Shape, Visuals};
use std::sync::Arc;

/// Pointer travel before a press turns into a drag selection. Matches egui's default
/// click threshold, so click-only widgets keep receiving their clicks.
const DRAG_THRESHOLD: f32 = 6.0;

/// Window-edge resize band (left / right / bottom) that must not start a selection.
const EDGE_RESIZE: f32 = 5.0;

#[derive(Clone, Debug, Default)]
struct SelectionState {
    /// Press that has not yet travelled far enough to become a drag.
    pending: Option<Pos2>,
    pending_layer: Option<LayerId>,
    dragging: bool,
    /// Selection endpoints in global (screen) coordinates.
    anchor: Option<Pos2>,
    focus: Option<Pos2>,
    layer: Option<LayerId>,
    /// Text of the current selection, kept for Ctrl+C.
    text: String,
    /// Screen-space bounding box of the selected text rows (for the right-click menu).
    bounds: Option<Rect>,
}

impl SelectionState {
    fn clear_selection(&mut self) {
        self.dragging = false;
        self.anchor = None;
        self.focus = None;
        self.layer = None;
        self.text.clear();
        self.bounds = None;
    }
}

fn state_key(ctx: &Context) -> Id {
    Id::new(("tea-text-selection", ctx.viewport_id()))
}

/// Current selected text (empty when nothing is selected).
#[cfg(test)]
pub(crate) fn selected_text(ctx: &Context) -> String {
    let key = state_key(ctx);
    ctx.data_mut(|d| d.get_temp::<SelectionState>(key).map(|s| s.text).unwrap_or_default())
}

/// The text currently selected by the global drag selection, as exposed to the UI so it
/// can float the "Quote" / "Side question" action pill next to the selection.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectionInfo {
    /// Selected text, trimmed (never empty).
    pub text: String,
    /// Focus (drag end) position of the selection in screen/global coordinates; the pill
    /// is anchored next to it.
    pub anchor: Pos2,
    /// Press (drag start) position in screen/global coordinates, so the UI can tell which
    /// side of the end the selected text lies on and place the pill on the other side.
    pub start: Pos2,
    /// True while the pointer button is still held and dragging the selection out; the
    /// pill stays hidden until the drag finishes.
    pub dragging: bool,
    /// Screen-space bounding box of the selected rows (used to decide whether a
    /// right-click lands on the highlighted text).
    pub bounds: Rect,
}

/// Current selection, or `None` when nothing (non-whitespace) is selected.
pub fn selection_info(ctx: &Context) -> Option<SelectionInfo> {
    let key = state_key(ctx);
    let state = ctx.data(|d| d.get_temp::<SelectionState>(key))?;
    let text = state.text.trim();
    if text.is_empty() {
        return None;
    }
    let anchor = state.focus.or(state.anchor)?;
    let start = state.anchor.unwrap_or(anchor);
    let bounds = state.bounds.unwrap_or_else(|| Rect::from_two_pos(start, anchor));
    Some(SelectionInfo { text: text.to_string(), anchor, start, dragging: state.dragging, bounds })
}

fn pill_rect_key(ctx: &Context) -> Id {
    Id::new(("tea-selection-pill-rect", ctx.viewport_id()))
}

/// Record the floating selection pill's screen rect for this frame. A press that starts
/// inside it belongs to a pill button, so `finish_frame` must not treat it as "press
/// elsewhere" and clear the selection (which would unmount the pill before its click is
/// delivered). `None` clears it (pill not shown this frame).
pub fn set_pill_rect(ctx: &Context, rect: Option<Rect>) {
    let key = pill_rect_key(ctx);
    ctx.data_mut(|d| match rect {
        Some(r) => d.insert_temp(key, r),
        None => d.remove::<Rect>(key),
    });
}

fn pill_rect(ctx: &Context) -> Option<Rect> {
    let key = pill_rect_key(ctx);
    ctx.data(|d| d.get_temp::<Rect>(key))
}

/// Drop the current selection (used after a pill action so the highlight and pill vanish).
pub fn clear_selection_public(ctx: &Context) {
    let key = state_key(ctx);
    ctx.data_mut(|d| {
        if let Some(mut state) = d.get_temp::<SelectionState>(key) {
            state.clear_selection();
            state.pending = None;
            state.pending_layer = None;
            d.insert_temp(key, state);
        }
    });
}

/// One painted text row of the active layer, in paint order.
struct RowRef {
    shape_idx: usize,
    shape_pos: Pos2,
    galley: Arc<Galley>,
    row: usize,
    rect: Rect,
    char_start: usize,
    row_end_col: usize,
}

#[derive(Clone)]
struct ShapeSel {
    shape_idx: usize,
    galley: Arc<Galley>,
    char_start: usize,
    char_end: usize,
    first_rect: Rect,
    last_rect: Rect,
}

#[derive(Default)]
struct BuiltSelection {
    text: String,
    /// `(shape_idx, start_char, end_char)` per selected text shape.
    ranges: Vec<(usize, usize, usize)>,
    /// Bounding box of the selected rows, in the layer's coordinates.
    bounds: Option<Rect>,
}

#[derive(Clone, Copy)]
struct Inputs {
    primary_pressed: bool,
    primary_down: bool,
    primary_released: bool,
    pointer: Option<Pos2>,
    copy: bool,
    escape: bool,
    scrolled: bool,
}

fn read_inputs(ctx: &Context) -> Inputs {
    ctx.input(|i| Inputs {
        primary_pressed: i.pointer.primary_pressed(),
        primary_down: i.pointer.primary_down(),
        primary_released: i.pointer.primary_released(),
        pointer: i.pointer.interact_pos().or(i.pointer.latest_pos()),
        copy: i.events.iter().any(|e| matches!(e, Event::Copy | Event::Cut)),
        escape: i.key_pressed(Key::Escape),
        scrolled: i.raw_scroll_delta != eframe::egui::Vec2::ZERO || i.smooth_scroll_delta != eframe::egui::Vec2::ZERO,
    })
}

/// True when `pos` falls inside the currently focused widget (a TextEdit that owns
/// its own text selection / editing).
fn press_inside_focused_widget(ctx: &Context, pos: Pos2) -> bool {
    ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).is_some_and(|r| r.rect.contains(pos))
}

/// True inside the undecorated window's resize band (left, right, bottom edges).
fn near_resize_edge(pos: Pos2, content: Rect) -> bool {
    if !content.contains(pos) {
        return false;
    }
    pos.x - content.left() < EDGE_RESIZE || content.right() - pos.x < EDGE_RESIZE || content.bottom() - pos.y < EDGE_RESIZE
}

/// Collect every visible text row painted into `layer`, in paint order (which is the
/// app's document order: sidebar before main, messages top to bottom, inline pieces
/// left to right).
fn collect_rows(ctx: &Context, layer: LayerId) -> Vec<RowRef> {
    let mut rows = Vec::new();
    ctx.graphics(|layers| {
        let Some(list) = layers.get(layer) else {
            return;
        };
        for (shape_idx, clipped) in list.all_entries().enumerate() {
            let Shape::Text(ts) = &clipped.shape else {
                continue;
            };
            if ts.angle.abs() > 1e-4 || ts.opacity_factor <= 0.01 {
                continue;
            }
            let galley = &ts.galley;
            if galley.rows.is_empty() || galley.text().is_empty() {
                continue;
            }
            let mut char_start = 0usize;
            for (row, placed) in galley.rows.iter().enumerate() {
                let row_end_col = placed.char_count_excluding_newline();
                let rect = placed.rect().translate(ts.pos.to_vec2());
                let visible = rect.intersect(clipped.clip_rect);
                if row_end_col > 0 && visible.width() >= 1.0 && visible.height() >= 1.0 {
                    rows.push(RowRef { shape_idx, shape_pos: ts.pos, galley: ts.galley.clone(), row, rect, char_start, row_end_col });
                }
                char_start += placed.char_count_including_newline();
            }
        }
    });
    rows
}

/// Column (character index within the row) closest to `x` in layer coordinates.
fn column_at(row: &RowRef, x: f32) -> usize {
    let placed = &row.galley.rows[row.row];
    let local_x = x - (row.shape_pos.x + placed.pos.x);
    placed.char_at(local_x).min(row.row_end_col)
}

/// Map a point (in layer coordinates) to a `(row index in paint order, column)` cursor.
/// The nearest row wins; points in empty margins attach to the closest line so a drag
/// that starts or ends in padding still selects the neighbouring text.
fn resolve_cursor(rows: &[RowRef], p: Pos2) -> Option<(usize, usize)> {
    let mut best: Option<(f32, usize)> = None;
    for (i, r) in rows.iter().enumerate() {
        let dx = if p.x < r.rect.left() {
            r.rect.left() - p.x
        } else if p.x > r.rect.right() {
            p.x - r.rect.right()
        } else {
            0.0
        };
        let dy = if p.y < r.rect.top() {
            r.rect.top() - p.y
        } else if p.y > r.rect.bottom() {
            p.y - r.rect.bottom()
        } else {
            0.0
        };
        // Vertical closeness dominates: a pointer in the blank space to the right of a
        // paragraph belongs to that line, not to a shorter line further up/down.
        let score = if dx == 0.0 && dy == 0.0 { -1.0 } else { dy * 5.0 + dx };
        if best.is_none_or(|(b, _)| score < b) {
            best = Some((score, i));
        }
    }
    let (_, idx) = best?;
    Some((idx, column_at(&rows[idx], p.x)))
}

fn slice_by_chars(s: &str, start: usize, end: usize) -> &str {
    if end <= start {
        return "";
    }
    let start_byte = s.char_indices().nth(start).map(|(i, _)| i).unwrap_or(s.len());
    let end_byte = s.char_indices().nth(end).map(|(i, _)| i).unwrap_or(s.len());
    if start_byte >= end_byte {
        return "";
    }
    &s[start_byte..end_byte]
}

fn same_visual_line(a: Rect, b: Rect) -> bool {
    let overlap = a.bottom().min(b.bottom()) - a.top().max(b.top());
    let min_h = a.height().min(b.height()).max(1.0);
    overlap >= min_h * 0.4
}

fn build_selection(rows: &[RowRef], anchor: Pos2, focus: Pos2) -> BuiltSelection {
    let Some(a) = resolve_cursor(rows, anchor) else {
        return BuiltSelection::default();
    };
    let Some(f) = resolve_cursor(rows, focus) else {
        return BuiltSelection::default();
    };
    let (start, end) = if (a.0, a.1) <= (f.0, f.1) { (a, f) } else { (f, a) };
    if start == end {
        return BuiltSelection::default();
    }

    let mut groups: Vec<ShapeSel> = Vec::new();
    for (idx, r) in rows.iter().enumerate().take(end.0 + 1).skip(start.0) {
        let c0 = if idx == start.0 { start.1 } else { 0 };
        let c1 = if idx == end.0 { end.1 } else { r.row_end_col };
        if c0 >= c1 {
            continue;
        }
        let g_start = r.char_start + c0;
        let g_end = r.char_start + c1;
        if let Some(last) = groups.last_mut().filter(|last| last.shape_idx == r.shape_idx) {
            last.char_end = last.char_end.max(g_end);
            last.last_rect = r.rect;
        } else {
            groups.push(ShapeSel {
                shape_idx: r.shape_idx,
                galley: r.galley.clone(),
                char_start: g_start,
                char_end: g_end,
                first_rect: r.rect,
                last_rect: r.rect,
            });
        }
    }

    let mut text = String::new();
    let mut prev_rect: Option<Rect> = None;
    let mut ranges = Vec::with_capacity(groups.len());
    let mut bounds: Option<Rect> = None;
    for g in &groups {
        let piece = slice_by_chars(g.galley.text(), g.char_start, g.char_end);
        if piece.is_empty() {
            continue;
        }
        if !text.is_empty() {
            if let Some(prev) = prev_rect {
                if same_visual_line(prev, g.first_rect) {
                    let starts_space = piece.chars().next().is_some_and(char::is_whitespace);
                    if !text.chars().last().is_some_and(char::is_whitespace) && !starts_space {
                        text.push(' ');
                    }
                } else if !text.ends_with('\n') {
                    text.push('\n');
                }
            }
        }
        text.push_str(piece);
        prev_rect = Some(g.last_rect);
        let gb = g.first_rect.union(g.last_rect);
        bounds = Some(match bounds {
            Some(b) => b.union(gb),
            None => gb,
        });
        ranges.push((g.shape_idx, g.char_start, g.char_end));
    }
    BuiltSelection { text, ranges, bounds }
}

/// Paint the selection highlight by mutating each selected text shape's galley (the
/// same mesh colouring egui's own label selection uses), so the highlight sits behind
/// glyphs and selected text turns white.
fn paint_ranges(ctx: &Context, layer: LayerId, ranges: &[(usize, usize, usize)], visuals: &Visuals) {
    ctx.graphics_mut(|layers| {
        let Some(list) = layers.get_mut(layer) else {
            return;
        };
        for &(shape_idx, start, end) in ranges {
            list.mutate_shape(ShapeIdx(shape_idx), |clipped| {
                if let Shape::Text(ts) = &mut clipped.shape {
                    let mut galley = ts.galley.clone();
                    let range = CCursorRange::two(CCursor::new(start), CCursor::new(end));
                    paint_text_selection(&mut galley, visuals, &range, None);
                    ts.galley = galley;
                }
            });
        }
    });
}

/// Run once at the end of every viewport pass, after all widgets and text are painted.
pub fn finish_frame(ctx: &Context) {
    let key = state_key(ctx);
    let mut state = ctx.data_mut(|d| d.get_temp::<SelectionState>(key)).unwrap_or_default();
    let input = read_inputs(ctx);

    if input.escape {
        state.clear_selection();
        state.pending = None;
        state.pending_layer = None;
    }
    if input.scrolled && !state.dragging {
        state.clear_selection();
    }

    if input.primary_pressed {
        // A press on the floating selection action pill belongs to its buttons: keep the
        // selection alive (the pill must stay mounted until the click is delivered on
        // release) and do not start a new drag. Any other press ends the previous selection.
        let on_pill = input.pointer.is_some_and(|p| pill_rect(ctx).is_some_and(|r| r.contains(p)));
        if !on_pill {
            state.clear_selection();
            state.pending = None;
            state.pending_layer = None;
            if let Some(pos) = input.pointer {
                if !press_inside_focused_widget(ctx, pos) && !near_resize_edge(pos, ctx.content_rect()) {
                    if let Some(layer) = ctx.layer_id_at(pos) {
                        state.pending = Some(pos);
                        state.pending_layer = Some(layer);
                    }
                }
            }
        }
    }

    if let Some(origin) = state.pending {
        if input.primary_down || input.primary_released {
            // A widget owning the drag (title bar / splitter / slider / scroll bar /
            // text edit / future file drag) or a text input that just took focus wins.
            if ctx.dragged_id().is_some() || press_inside_focused_widget(ctx, origin) {
                state.pending = None;
                state.pending_layer = None;
            } else if input.primary_down {
                if let Some(p) = input.pointer {
                    if origin.distance(p) >= DRAG_THRESHOLD {
                        state.pending = None;
                        state.dragging = true;
                        state.anchor = Some(origin);
                        state.focus = Some(p);
                        state.layer = state.pending_layer.take();
                    }
                }
            }
        } else {
            state.pending = None;
            state.pending_layer = None;
        }
    }
    if input.primary_released {
        state.pending = None;
        state.pending_layer = None;
    }

    let released_drag = state.dragging && input.primary_released;
    if state.dragging {
        if ctx.dragged_id().is_some() {
            // Another widget claimed the drag: yield to it.
            state.clear_selection();
        } else if input.primary_released {
            state.dragging = false;
        } else if !input.primary_down {
            state.clear_selection();
        } else if let Some(p) = input.pointer {
            state.focus = Some(p);
        }
    }

    if let (Some(layer), Some(anchor), Some(focus)) = (state.layer, state.anchor, state.focus) {
        let from_global = ctx.layer_transform_from_global(layer).unwrap_or_default();
        let rows = collect_rows(ctx, layer);
        let built = build_selection(&rows, from_global * anchor, from_global * focus);
        if !built.ranges.is_empty() {
            let visuals = ctx.style().visuals.clone();
            paint_ranges(ctx, layer, &built.ranges, &visuals);
        }
        state.text = built.text;
        // Convert the layer-space row bounds back to screen coordinates for hit-testing
        // the right-click selection menu.
        let inv = from_global.inverse();
        state.bounds = built.bounds.map(|b| Rect::from_two_pos(inv * b.min, inv * b.max));
        if released_drag && !state.text.is_empty() {
            ctx.copy_text(state.text.clone());
        }
    } else {
        state.text.clear();
        state.bounds = None;
    }
    if state.text.trim().is_empty() {
        // Nothing selected: a pill rect recorded earlier this frame is stale.
        let pill_key = pill_rect_key(ctx);
        ctx.data_mut(|d| d.remove::<Rect>(pill_key));
    }

    if input.copy && !state.text.is_empty() && !ctx.wants_keyboard_input() {
        ctx.copy_text(state.text.clone());
    }

    ctx.data_mut(|d| d.insert_temp(key, state));
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Modifiers;
    use eframe::egui::{pos2, vec2, Area, Context, Label, PointerButton, RawInput, Rect, Sense};

    const SCREEN: Rect = Rect { min: Pos2 { x: 0.0, y: 0.0 }, max: Pos2 { x: 400.0, y: 300.0 } };

    fn frame(ctx: &Context, time: f64, events: Vec<Event>, ui_fn: impl FnMut(&Context)) -> Vec<eframe::egui::OutputCommand> {
        let input = RawInput { screen_rect: Some(SCREEN), time: Some(time), events, ..Default::default() };
        let out = ctx.run(input, ui_fn);
        out.platform_output.commands
    }

    fn draw_two_labels(ctx: &Context) {
        // Right-aligned "bubble" text and a left-aligned notice: different columns, the
        // exact case egui's own multi-label selection refuses to span.
        Area::new(Id::new("test-layer")).order(eframe::egui::Order::Middle).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
            ui.put(Rect::from_min_size(pos2(180.0, 20.0), vec2(160.0, 24.0)), Label::new("bubble text").selectable(false));
            ui.put(Rect::from_min_size(pos2(20.0, 60.0), vec2(240.0, 24.0)), Label::new("notice line").selectable(false));
            ui.put(Rect::from_min_size(pos2(20.0, 100.0), vec2(240.0, 24.0)), Label::new("third line").selectable(false));
        });
        finish_frame(ctx);
    }

    fn press(p: Pos2) -> Event {
        Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }
    }
    fn release(p: Pos2) -> Event {
        Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }
    }

    #[test]
    fn drag_selects_across_different_columns_and_copies_on_release() {
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);
        frame(&ctx, 0.0, vec![], draw_two_labels);
        // Press at the start of "bubble text" (right column), drag down-left into "notice line".
        let start = pos2(228.0, 30.0);
        frame(&ctx, 0.1, vec![Event::PointerMoved(start), press(start)], draw_two_labels);
        frame(&ctx, 0.2, vec![Event::PointerMoved(pos2(170.0, 50.0))], draw_two_labels);
        frame(&ctx, 0.3, vec![Event::PointerMoved(pos2(168.0, 72.0))], draw_two_labels);
        let text = selected_text(&ctx);
        assert!(text.contains("bubble"), "selection should start in the bubble: {text:?}");
        assert!(text.contains("notice"), "selection should span into the notice: {text:?}");
        let cmds = frame(&ctx, 0.4, vec![Event::PointerMoved(pos2(168.0, 72.0)), release(pos2(168.0, 72.0))], draw_two_labels);
        assert!(
            cmds.iter().any(|c| matches!(c, eframe::egui::OutputCommand::CopyText(t) if t.contains("bubble") && t.contains("notice"))),
            "release copies selection: {cmds:?}"
        );
    }

    #[test]
    fn drag_starting_in_empty_space_still_selects_text() {
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);
        frame(&ctx, 0.0, vec![], draw_two_labels);
        // Press in blank space to the left of the notice (clear of the window's resize
        // edge band), drag across the lines.
        let start = pos2(10.0, 72.0);
        frame(&ctx, 0.1, vec![Event::PointerMoved(start), press(start)], draw_two_labels);
        frame(&ctx, 0.2, vec![Event::PointerMoved(pos2(60.0, 100.0))], draw_two_labels);
        frame(&ctx, 0.3, vec![Event::PointerMoved(pos2(160.0, 115.0))], draw_two_labels);
        let text = selected_text(&ctx);
        assert!(text.contains("notice"), "empty-space drag selects the swept text: {text:?}");
        assert!(text.contains("third"), "and continues into the next line: {text:?}");
    }

    #[test]
    fn drag_claimed_by_another_widget_does_not_select() {
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);
        let rects = std::cell::Cell::new(Rect::NOTHING);
        let drag_widget = |ctx: &Context| {
            eframe::egui::CentralPanel::default().show(ctx, |ui| {
                ui.add(Label::new("draggable title").selectable(false));
                let (rect, _resp) = ui.allocate_exact_size(vec2(200.0, 30.0), Sense::click_and_drag());
                rects.set(rect);
                ui.add(Label::new("body text").selectable(false));
            });
            finish_frame(ctx);
        };
        frame(&ctx, 0.0, vec![], &drag_widget);
        let start = rects.get().center();
        frame(&ctx, 0.1, vec![Event::PointerMoved(start), press(start)], &drag_widget);
        frame(&ctx, 0.2, vec![Event::PointerMoved(start + vec2(40.0, 20.0))], &drag_widget);
        frame(&ctx, 0.3, vec![Event::PointerMoved(start + vec2(80.0, 60.0))], &drag_widget);
        assert!(ctx.dragged_id().is_some(), "the drag widget owns the drag");
        assert!(selected_text(&ctx).is_empty(), "a widget drag must not start text selection: {:?}", selected_text(&ctx));
    }

    #[test]
    fn press_inside_text_edit_leaves_selection_to_the_edit() {
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);
        let draft = std::cell::RefCell::new(String::from("editable composer text"));
        let edit_rect = std::cell::Cell::new(Rect::NOTHING);
        let with_edit = |ctx: &Context| {
            let mut text = draft.borrow().clone();
            eframe::egui::CentralPanel::default().show(ctx, |ui| {
                let resp = ui.add(eframe::egui::TextEdit::singleline(&mut text).desired_width(200.0));
                edit_rect.set(resp.rect);
                ui.add(Label::new("plain label").selectable(false));
            });
            *draft.borrow_mut() = text;
            finish_frame(ctx);
        };
        frame(&ctx, 0.0, vec![], &with_edit);
        let start = edit_rect.get().center();
        frame(&ctx, 0.1, vec![Event::PointerMoved(start), press(start)], &with_edit);
        frame(&ctx, 0.2, vec![Event::PointerMoved(start + vec2(40.0, 8.0))], &with_edit);
        frame(&ctx, 0.3, vec![Event::PointerMoved(pos2(60.0, 80.0))], &with_edit);
        assert!(selected_text(&ctx).is_empty(), "dragging inside a TextEdit must not trigger the global selection");
    }

    #[test]
    fn selection_spans_wrapped_paragraph_text_without_inserting_breaks() {
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);
        let draw = |ctx: &Context| {
            Area::new(Id::new("test-layer")).order(eframe::egui::Order::Middle).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
                ui.put(Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 80.0)), Label::new("alpha beta gamma delta epsilon zeta").wrap().selectable(false));
            });
            finish_frame(ctx);
        };
        frame(&ctx, 0.0, vec![], draw);
        let start = pos2(22.0, 28.0);
        frame(&ctx, 0.1, vec![Event::PointerMoved(start), press(start)], draw);
        frame(&ctx, 0.2, vec![Event::PointerMoved(pos2(60.0, 60.0))], draw);
        frame(&ctx, 0.3, vec![Event::PointerMoved(pos2(80.0, 70.0))], draw);
        let text = selected_text(&ctx);
        assert!(text.starts_with("alpha"), "starts at the anchor: {text:?}");
        assert!(text.contains("beta") && text.contains("gamma"), "wrapped rows join seamlessly: {text:?}");
        // Wrapped visual rows are one continuous string: no '\n' in the middle of the sentence.
        assert!(!text.contains("alpha\n"), "wrapped line break must not become a newline: {text:?}");
    }

    /// INV-B-34: selection offsets are char indices; `slice_by_chars` slices on
    /// char boundaries, matches `chars[start..end]`, clamps out-of-range ends
    /// and returns "" for empty/inverted/past-the-end ranges (never panics).
    mod inv_b34_props {
        use super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            #[test]
            fn prop_inv_b34_slice_by_chars_uses_char_indices(
                s in prop::collection::vec(any::<char>(), 0..40).prop_map(|v| v.into_iter().collect::<String>()),
                a in 0usize..50,
                b in 0usize..50,
            ) {
                let (start, end) = if a <= b { (a, b) } else { (b, a) };
                let chars: Vec<char> = s.chars().collect();
                let expected: String = if start >= chars.len() {
                    String::new()
                } else {
                    chars[start..end.min(chars.len())].iter().collect()
                };
                let got = slice_by_chars(&s, start, end);
                prop_assert_eq!(got, expected);
                // Inverted/empty ranges are empty; past-the-end never panics.
                prop_assert_eq!(slice_by_chars(&s, end, start), "");
                prop_assert_eq!(slice_by_chars(&s, start, start), "");
                let _ = slice_by_chars(&s, usize::MAX / 2, usize::MAX);
                // Every returned slice is a valid UTF-8 borrow (by type) and a
                // substring of the input.
                prop_assert!(s.contains(got));
            }
        }
    }
}

#[cfg(test)]
#[path = "props_selection.rs"]
mod props;
