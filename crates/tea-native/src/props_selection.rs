//! Property tests for global drag text selection (BUG-116): egui's own label selection
//! could only extend within one column/block, so right-aligned bubbles and left-aligned
//! notices could not be selected across. `selection.rs` collects every painted text row as
//! one document; these properties drive synthetic pointer events over generated multi-column
//! label layouts and compare against a reference model of the documented semantics.

use eframe::egui::{
    self, pos2, vec2, Area, Context, Event, FullOutput, Galley, Id, Label, LayerId, Modifiers, Order, OutputCommand, PointerButton, Pos2, RawInput, Rect,
    RichText, Sense, Shape, TextEdit,
};
use proptest::prelude::*;
use std::cell::RefCell;
use std::sync::Arc;

use super::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 32, max_shrink_iters: 1_024, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

const SCREEN: Rect = Rect { min: Pos2 { x: 0.0, y: 0.0 }, max: Pos2 { x: 520.0, y: 420.0 } };
const SCENE_LAYER: &str = "sel-props-layer";
const FONT_SIZE: f32 = 13.5;

fn scene_layer_id() -> LayerId {
    LayerId::new(Order::Middle, Id::new(SCENE_LAYER))
}

#[derive(Clone, Debug)]
struct LabelDef {
    rect: Rect,
    text: String,
    wrap: bool,
}

/// One visible text row of the scene layer, in paint order.
#[derive(Clone)]
struct RowInfo {
    shape_idx: usize,
    shape_pos: Pos2,
    galley: Arc<Galley>,
    row: usize,
    rect: Rect,
    char_start: usize,
    row_end_col: usize,
}

fn frame_with(ctx: &Context, time: f64, events: Vec<Event>, ui_fn: impl FnMut(&Context)) -> FullOutput {
    let input = RawInput { screen_rect: Some(SCREEN), time: Some(time), events, ..Default::default() };
    ctx.run(input, ui_fn)
}

/// Draw the scene (optional drag widget, optional text edit, labels) and finish the
/// selection frame. `capture`, when present, receives the painted text rows.
fn draw_scene(ctx: &Context, labels: &[LabelDef], widget: Option<Rect>, edit: Option<(Rect, &RefCell<String>)>, capture: Option<&RefCell<Vec<RowInfo>>>) {
    Area::new(Id::new(SCENE_LAYER)).order(Order::Middle).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
        // Full-window invisible hover region: makes the scene layer cover the whole screen
        // (like the app's main window Area), so presses in empty margins belong to it.
        let _ = ui.allocate_rect(SCREEN, Sense::hover());
        if let Some(w) = widget {
            let _ = ui.allocate_rect(w, Sense::click_and_drag());
        }
        if let Some((r, draft)) = edit {
            let mut d = draft.borrow_mut();
            ui.put(r, TextEdit::singleline(&mut *d).desired_width(r.width()));
        }
        for l in labels {
            let label = Label::new(RichText::new(l.text.clone()).size(FONT_SIZE)).selectable(false);
            if l.wrap {
                ui.put(l.rect, label.wrap());
            } else {
                ui.put(l.rect, label);
            }
        }
    });
    if let Some(cap) = capture {
        let lid = scene_layer_id();
        let mut rows: Vec<RowInfo> = Vec::new();
        ctx.graphics(|layers| {
            let Some(list) = layers.get(lid) else { return };
            for (shape_idx, clipped) in list.all_entries().enumerate() {
                let Shape::Text(ts) = &clipped.shape else { continue };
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
                        rows.push(RowInfo { shape_idx, shape_pos: ts.pos, galley: ts.galley.clone(), row, rect, char_start, row_end_col });
                    }
                    char_start += placed.char_count_including_newline();
                }
            }
        });
        *cap.borrow_mut() = rows;
    }
    finish_frame(ctx);
}

fn draw_claim(ctx: &Context, use_text_edit: bool, draft: &RefCell<String>, rects: &RefCell<(Rect, Rect)>) {
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(520.0, 420.0));
    let _ = screen;
    egui::CentralPanel::default().show(ctx, |ui| {
        if use_text_edit {
            let mut d = draft.borrow_mut();
            let resp = ui.add(TextEdit::singleline(&mut *d).desired_width(240.0));
            let lresp = ui.add(Label::new(RichText::new("body text for the selection drag").size(FONT_SIZE)).selectable(false));
            *rects.borrow_mut() = (resp.rect, lresp.rect);
        } else {
            let (wrect, _) = ui.allocate_exact_size(vec2(140.0, 30.0), Sense::click_and_drag());
            let lresp = ui.put(
                Rect::from_min_size(pos2(20.0, 190.0), vec2(360.0, 26.0)),
                Label::new(RichText::new("body text for the selection drag").size(FONT_SIZE)).selectable(false),
            );
            *rects.borrow_mut() = (wrect, lresp.rect);
        }
    });
    finish_frame(ctx);
}

fn press(p: Pos2) -> Event {
    Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }
}

fn release(p: Pos2) -> Event {
    Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }
}

fn copy_commands(out: &FullOutput) -> Vec<String> {
    out.platform_output
        .commands
        .iter()
        .filter_map(|c| match c {
            OutputCommand::CopyText(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------- reference model
// Mirrors the documented semantics of the global selection (ordered text rows, one
// character slice per row, shapes merged, ' ' between same-line runs, '\n' between lines).

fn column_at(row: &RowInfo, x: f32) -> usize {
    let placed = &row.galley.rows[row.row];
    let local_x = x - (row.shape_pos.x + placed.pos.x);
    placed.char_at(local_x).min(row.row_end_col)
}

fn resolve_cursor(rows: &[RowInfo], p: Pos2) -> Option<(usize, usize)> {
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

/// Reference selection text for a drag from `anchor` to `focus` over `rows`.
fn expected_selection(rows: &[RowInfo], anchor: Pos2, focus: Pos2) -> String {
    let Some(a) = resolve_cursor(rows, anchor) else { return String::new() };
    let Some(f) = resolve_cursor(rows, focus) else { return String::new() };
    let (start, end) = if (a.0, a.1) <= (f.0, f.1) { (a, f) } else { (f, a) };
    if start == end {
        return String::new();
    }
    struct Group {
        shape_idx: usize,
        galley: Arc<Galley>,
        char_start: usize,
        char_end: usize,
        first_rect: Rect,
        last_rect: Rect,
    }
    let mut groups: Vec<Group> = Vec::new();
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
            groups.push(Group {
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
    }
    text
}

/// A point on glyph `glyph` of row `row` (middle of the glyph).
fn glyph_point(row: &RowInfo, glyph: usize) -> Pos2 {
    let placed = &row.galley.rows[row.row];
    let g = &placed.glyphs[glyph.min(placed.glyphs.len() - 1)];
    let r = g.logical_rect().translate(placed.pos.to_vec2() + row.shape_pos.to_vec2());
    r.center()
}

// ---------------------------------------------------------------- generators

#[derive(Clone, Debug)]
struct LabelCfg {
    col: usize,
    dy: usize,
    text: String,
    wrap: bool,
}

#[derive(Clone, Debug)]
struct PointSpec {
    on_glyph: bool,
    row_sel: usize,
    glyph_sel: usize,
    x: f32,
    y: f32,
}

#[derive(Clone, Debug)]
struct DragCase {
    labels: Vec<LabelCfg>,
    anchor: PointSpec,
    focus: PointSpec,
}

fn gen_labels() -> impl Strategy<Value = Vec<LabelCfg>> {
    // 1..=3 labels placed in distinct rows; each row either a one-line label in one of
    // three columns or a wrapped narrow paragraph (the exact cross-column / wrapped mix).
    (1usize..=3, prop::collection::vec((0usize..=2, 0usize..=24, any::<bool>(), prop::collection::vec("[a-z]{3,5}", 2..=8)), 3)).prop_map(|(n, rest)| {
        rest.into_iter()
            .take(n)
            .map(|(col, dy, wrap, mut words)| {
                if !wrap && words.len() > 3 {
                    words.truncate(3);
                }
                LabelCfg { col, dy, text: words.join(" "), wrap }
            })
            .collect()
    })
}

fn gen_point() -> impl Strategy<Value = PointSpec> {
    (any::<bool>(), 0usize..=10, 0usize..=48, 8.0f32..=495.0, 8.0f32..=360.0).prop_map(|(on_glyph, row_sel, glyph_sel, x, y)| PointSpec {
        on_glyph,
        row_sel,
        glyph_sel,
        x,
        y,
    })
}

fn gen_case() -> impl Strategy<Value = DragCase> {
    (gen_labels(), gen_point(), gen_point()).prop_map(|(labels, anchor, focus)| DragCase { labels, anchor, focus })
}

fn build_labels(cfgs: &[LabelCfg]) -> Vec<LabelDef> {
    const COLS: [f32; 3] = [14.0, 180.0, 348.0];
    cfgs.iter()
        .enumerate()
        .map(|(i, c)| {
            let top = 18.0 + i as f32 * 108.0 + c.dy as f32;
            let width = if c.wrap { 126.0 } else { 196.0 };
            let height = if c.wrap { 84.0 } else { 26.0 };
            LabelDef { rect: Rect::from_min_size(pos2(COLS[c.col.min(2)], top), vec2(width, height)), text: c.text.clone(), wrap: c.wrap }
        })
        .collect()
}

fn resolve_spec(spec: &PointSpec, rows: &[RowInfo]) -> Pos2 {
    if spec.on_glyph && !rows.is_empty() {
        let row = &rows[spec.row_sel % rows.len()];
        if !row.galley.rows[row.row].glyphs.is_empty() {
            return glyph_point(row, spec.glyph_sel);
        }
    }
    pos2(spec.x, spec.y)
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-116: for generated multi-column / wrapped label layouts and a drag between two
    /// arbitrary points, the selected text equals the reference document selection
    /// (ordered rows between the anchors, shapes merged without injecting breaks, same-line
    /// runs joined by a space, distinct lines by '\n'), is symmetric in anchor/focus, and
    /// release copies exactly that text to the clipboard.
    #[test]
    fn prop_bug_116_drag_selects_reference_text_across_columns_and_releases_copy(case in gen_case()) {
        let labels = build_labels(&case.labels);
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);

        // Warm-up pass (an Area's first frame is a sizing pass with no painted text), then
        // probe the painted text rows.
        frame_with(&ctx, 0.0, vec![], |ctx| draw_scene(ctx, &labels, None, None, None));
        let captured: RefCell<Vec<RowInfo>> = RefCell::new(Vec::new());
        frame_with(&ctx, 0.01, vec![], |ctx| draw_scene(ctx, &labels, None, None, Some(&captured)));
        let rows = captured.into_inner();
        assert!(!rows.is_empty(), "generated labels must paint at least one text row");

        let anchor = resolve_spec(&case.anchor, &rows);
        let focus = resolve_spec(&case.focus, &rows);
        prop_assume!(anchor.distance(focus) >= 8.0);
        let expected = expected_selection(&rows, anchor, focus);
        assert_eq!(expected_selection(&rows, focus, anchor), expected.clone(), "selection must not depend on drag direction");

        // Press, drag through a mid-point, then to the focus point.
        frame_with(&ctx, 0.1, vec![Event::PointerMoved(anchor), press(anchor)], |ctx| draw_scene(ctx, &labels, None, None, None));
        let mid = anchor + (focus - anchor) * 0.5;
        frame_with(&ctx, 0.2, vec![Event::PointerMoved(mid)], |ctx| draw_scene(ctx, &labels, None, None, None));
        frame_with(&ctx, 0.3, vec![Event::PointerMoved(focus)], |ctx| draw_scene(ctx, &labels, None, None, None));
        let selected = selected_text(&ctx);
        assert_eq!(&selected, &expected);

        // Release copies exactly the selected text (and nothing when empty).
        let out = frame_with(&ctx, 0.4, vec![Event::PointerMoved(focus), release(focus)], |ctx| draw_scene(ctx, &labels, None, None, None));
        let copies = copy_commands(&out);
        if expected.is_empty() {
            assert!(copies.is_empty(), "empty selection must not copy: {copies:?}");
        } else {
            assert!(copies.contains(&expected), "release must copy the selection {expected:?}, got {copies:?}");
        }

        // A wrapped single-shape paragraph never gains a newline from wrapped rows.
        if labels.len() == 1 && labels[0].wrap {
            let newlines = expected.matches('\n').count();
            assert_eq!(newlines, 0, "wrapped lines of one paragraph must join without '\\n': {expected:?}");
            let full = &labels[0].text;
            assert!(full.contains(expected.trim()), "wrapped selection is a contiguous slice of the paragraph: {expected:?}");
        }
    }

    /// BUG-116: a drag whose press is claimed by another widget (click-and-drag control) or
    /// starts inside a text input never starts the global text selection, no matter where
    /// the pointer is dragged afterwards.
    #[test]
    fn prop_bug_116_drag_claimed_by_widget_or_textedit_never_selects(
        use_text_edit in any::<bool>(),
        press_fx in 0.05f32..0.9,
        press_fy in 0.15f32..0.8,
        target_fx in 0.05f32..0.85,
        target_fy in 0.25f32..0.8,
    ) {
        let draft = RefCell::new(String::from("editable composer text"));
        let rects: RefCell<(Rect, Rect)> = RefCell::new((Rect::NOTHING, Rect::NOTHING));
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);
        let frame = |time: f64, events: Vec<Event>| {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(520.0, 420.0));
            let input = RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
            ctx.run(input, |ctx| draw_claim(ctx, use_text_edit, &draft, &rects))
        };
        frame(0.0, vec![]);
        let (drag_rect, label_rect) = *rects.borrow();
        let press_at = drag_rect.min + vec2(drag_rect.width() * press_fx, drag_rect.height() * press_fy);
        let target = label_rect.min + vec2(label_rect.width() * target_fx, label_rect.height() * target_fy);
        prop_assume!(press_at.distance(target) >= 10.0);
        frame(0.1, vec![Event::PointerMoved(press_at), press(press_at)]);
        frame(0.2, vec![Event::PointerMoved(press_at + (target - press_at) * 0.5)]);
        frame(0.3, vec![Event::PointerMoved(target)]);
        prop_assert_eq!(selected_text(&ctx), "", "a claimed drag / text-edit press must not select text");
        let out = frame(0.4, vec![Event::PointerMoved(target), release(target)]);
        prop_assert!(copy_commands(&out).is_empty(), "no copy command when the drag belongs to another widget");
        prop_assert_eq!(selected_text(&ctx), "");
    }

    /// BUG-116: pointer travel below the 6 px drag threshold never starts a selection (so
    /// clicks on labels remain clicks).
    #[test]
    fn prop_bug_116_drag_below_threshold_selects_nothing(
        start_x in 24.0f32..320.0,
        start_y in 24.0f32..60.0,
        dx in -4.0f32..=4.0,
        dy in -4.0f32..=4.0,
    ) {
        let labels = vec![LabelDef {
            rect: Rect::from_min_size(pos2(20.0, 18.0), vec2(380.0, 60.0)),
            text: "alpha beta gamma delta epsilon zeta eta theta".into(),
            wrap: true,
        }];
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);
        let start = pos2(start_x, start_y);
        let end = start + vec2(dx, dy);
        prop_assume!(start.distance(end) < 6.0);
        let draw = |ctx: &Context| draw_scene(ctx, &labels, None, None, None);
        frame_with(&ctx, 0.0, vec![], draw);
        frame_with(&ctx, 0.1, vec![Event::PointerMoved(start), press(start)], draw);
        frame_with(&ctx, 0.2, vec![Event::PointerMoved(end)], draw);
        assert_eq!(selected_text(&ctx), "", "sub-threshold travel must not start a selection");
        let out = frame_with(&ctx, 0.3, vec![Event::PointerMoved(end), release(end)], draw);
        assert!(copy_commands(&out).is_empty());
        assert_eq!(selected_text(&ctx), "");
    }
}
