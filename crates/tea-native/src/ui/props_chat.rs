//! Property tests for chat timeline layout, model-popup outside-click handling and the
//! assistant reasoning bubble (BUG-084, BUG-089, BUG-096).

use eframe::egui::{self, pos2, vec2, Event, FullOutput, Id, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape};
use proptest::prelude::*;

use super::*;
use crate::theme::ThemeId;
use crate::ui::markdown::{FileLink, LinkCtx};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 16, max_shrink_iters: 1024, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn ui_cfg() -> ProptestConfig {
    ProptestConfig { cases: 8, max_shrink_iters: 256, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

// =====================================================================
// BUG-084: virtualized timeline layout vs full reference
// =====================================================================

fn height_of(item: &Item) -> f32 {
    match item {
        Item::User { text, images, .. } => 40.0 + text.len() as f32 + images.len() as f32 * 24.0,
        Item::Assistant { text, reasoning, usage, elapsed_ms, .. } => {
            let tokens = usage.as_ref().and_then(|u| u.get("input_tokens")).and_then(|v| v.as_f64()).unwrap_or(0.0) as usize % 97;
            46.0 + text.len() as f32 + reasoning.len() as f32 + (*elapsed_ms % 53) as f32 + tokens as f32
        }
        Item::Tool { name, preview, status, duration_ms, result_seq, .. } => {
            38.0 + preview.len() as f32 + name.len() as f32 + status.len() as f32 + (*duration_ms % 41) as f32 + (*result_seq % 19) as f32
        }
        Item::Notice { title, detail, level, .. } => 28.0 + title.len() as f32 + detail.len() as f32 + matches!(level, NoticeLevel::Error) as u8 as f32 * 5.0,
    }
}

fn height_of_plan(plan: Option<&Plan>) -> f32 {
    match plan {
        None => 0.0,
        Some(p) => 70.0 + 22.0 * (p.steps.len() + p.done_criteria.len()) as f32 + p.goal.len() as f32 * 0.5,
    }
}

fn user_item(seq: u64, text: &str) -> Item {
    Item::User { seq, text: text.to_string(), ts: None, images: Vec::new() }
}

fn assistant_item(seq: u64, text: &str, reasoning: &str) -> Item {
    Item::Assistant { seq, text: text.to_string(), reasoning: reasoning.to_string(), usage: None, stop_reason: None, elapsed_ms: 0 }
}

fn tool_item(seq: u64, status: &str, preview: &str) -> Item {
    Item::Tool {
        call_id: format!("call-{seq}"),
        name: "read".into(),
        args: serde_json::json!({}),
        status: status.into(),
        preview: preview.into(),
        exit_code: None,
        duration_ms: 0,
        seq,
        result_seq: 0,
    }
}

fn notice_item(seq: u64, level: NoticeLevel, title: &str, detail: &str) -> Item {
    Item::Notice { seq, level, title: title.to_string(), detail: detail.to_string() }
}

fn make_item(seq: u64, kind: u8, text: &str) -> Item {
    match kind % 4 {
        0 => user_item(seq, text),
        1 => assistant_item(seq, text, ""),
        2 => tool_item(seq, "ok", text),
        _ => notice_item(seq, NoticeLevel::Info, "notice", text),
    }
}

/// Mutate an item in a height-relevant way (different field per `mode`) and return what
/// was changed. The mutation must always change `item_sig`.
fn mutate_item(item: &mut Item, salt: &str, mode: u8) -> bool {
    let old = item_sig(item);
    match item {
        Item::User { text, images, .. } => match mode % 3 {
            0 => text.push_str(salt),
            1 => {
                text.insert(0, 'x');
            }
            _ => images.push(crate::state::UserImage { path: salt.to_string(), media_type: "image/png".into() }),
        },
        Item::Assistant { text, reasoning, elapsed_ms, usage, .. } => match mode % 4 {
            0 => text.push_str(salt),
            1 => reasoning.push_str(salt),
            2 => *elapsed_ms += 7,
            _ => {
                let n = usage.as_ref().and_then(|u| u.get("input_tokens")).and_then(|v| v.as_u64()).unwrap_or(0) + 17;
                *usage = Some(serde_json::json!({"input_tokens": n, "output_tokens": 3}));
            }
        },
        Item::Tool { preview, status, name, duration_ms, result_seq, .. } => match mode % 5 {
            0 => preview.push_str(salt),
            1 => *status = if status == "ok" { "done".into() } else { "ok".into() },
            2 => name.push_str(salt),
            3 => *duration_ms += 13,
            _ => *result_seq += 1,
        },
        Item::Notice { title, detail, level, .. } => match mode % 4 {
            0 => detail.push_str(salt),
            1 => title.push_str(salt),
            2 => {
                *level = match level {
                    NoticeLevel::Info => NoticeLevel::Success,
                    NoticeLevel::Success => NoticeLevel::Warn,
                    NoticeLevel::Warn => NoticeLevel::Error,
                    NoticeLevel::Error => NoticeLevel::Info,
                }
            }
            _ => detail.insert(0, '!'),
        },
    }
    item_sig(item) != old
}

fn viewport(offset: f32) -> Rect {
    Rect::from_min_size(egg_pos(0.0, offset), vec2(700.0, 120.0))
}

fn egg_pos(x: f32, y: f32) -> Pos2 {
    pos2(x, y)
}

/// Simulate a full measuring pass: commit true heights for every item and the plan.
fn commit_full(cache: &mut TimelineLayout, items: &[Item], plan: Option<&Plan>, width: f32, lang: &'static str, model: &str) {
    let entries: Vec<TimelineEntry> = items.iter().map(|it| TimelineEntry { sig: item_sig(it), height: height_of(it), measured: true }).collect();
    cache.commit_measured(entries, height_of_plan(plan), width, lang, model);
}

/// Assert a windowed pass matches the cached entries and simulate drawing the window
/// (recording true heights for visible items, the plan height when drawn).
fn drive_windowed(cache: &mut TimelineLayout, items: &[Item], plan: Option<&Plan>, width: f32, lang: &'static str, model: &str, vp: Rect) -> WindowedPlan {
    let pass = cache.prepare(items, plan, width, lang, model, vp);
    let TimelinePass::Windowed(p) = pass else {
        panic!("expected a windowed pass, got Measure (items={}, width={width}, lang={lang}, model={model}, plan={})", items.len(), plan.is_some());
    };
    let n = items.len();
    assert!(p.start <= p.end && p.end <= n, "window {:?} out of bounds for {n} items", p.start..p.end);
    // Recompute the expected window from the cached entries.
    let total: f32 = cache.entries.iter().map(entry_height).sum();
    assert!((total - p.items_total).abs() <= 1e-2, "items_total {} != cached sum {total}", p.items_total);
    if plan.is_none() {
        assert!(!p.draw_plan);
        assert_eq!(p.plan_height, 0.0, "no plan → zero plan height");
    } else {
        assert!(p.plan_height >= 1.0, "plan present → positive height");
    }
    let vis_min = vp.min.y - TIMELINE_OVERSCAN - p.plan_height;
    let vis_max = vp.max.y + TIMELINE_OVERSCAN - p.plan_height;
    let mut start = 0usize;
    let mut start_y = 0.0f32;
    while start < n {
        let h = entry_height(&cache.entries[start]);
        if start_y + h >= vis_min {
            break;
        }
        start_y += h;
        start += 1;
    }
    let mut end = start;
    let mut y = start_y;
    while end < n && y < vis_max {
        y += entry_height(&cache.entries[end]);
        end += 1;
    }
    assert_eq!((p.start, p.end), (start, end), "window range must match the full reference scan over cached heights");
    assert!((p.start_y - start_y).abs() <= 1e-2, "start_y {} != reference {start_y}", p.start_y);
    let want_heights: Vec<f32> = cache.entries[start..end].iter().map(entry_height).collect();
    assert_eq!(p.heights.len(), want_heights.len());
    for (i, (a, b)) in p.heights.iter().zip(&want_heights).enumerate() {
        assert!((a - b).abs() <= 1e-2, "window height[{i}] {a} != cached {b}");
    }
    // Simulate drawing the window: visible items are measured at their true heights.
    let updates: Vec<(usize, f32)> = (p.start..p.end).map(|i| (i, height_of(&items[i]))).collect();
    cache.record_visible(&updates);
    if p.draw_plan {
        cache.record_plan(height_of_plan(plan));
    }
    for (i, item) in items.iter().enumerate().take(p.end).skip(p.start) {
        assert!(cache.entries[i].measured, "drawn item {i} must now be measured");
        assert!((cache.entries[i].height - height_of(item)).abs() <= 1e-3, "drawn item {i} height differs from reference");
    }
    // Once every entry is measured, the cached layout must equal the full reference layout.
    if cache.entries.iter().all(|e| e.measured) {
        let cached_total: f32 = cache.entries.iter().map(entry_height).sum();
        let true_total: f32 = items.iter().map(height_of).sum();
        assert!((cached_total - true_total).abs() <= 1e-2, "cached total {cached_total} != full reference {true_total}");
        for (i, it) in items.iter().enumerate() {
            assert!((cache.entries[i].height - height_of(it)).abs() <= 1e-3, "entry {i} height differs from full reference");
            assert_eq!(cache.entries[i].sig, item_sig(it), "entry {i} signature tracks the item");
        }
    }
    p
}

#[derive(Clone, Debug)]
enum Op {
    Append(u8, String),
    Update(usize, String, u8),
    Scroll(f32),
    Width(f32),
    Lang,
    Model,
    Plan(bool, String),
}

fn gen_ops() -> impl Strategy<Value = Vec<(u8, usize, String, f32, f32, bool)>> {
    // (op kind, index, salt, width or scroll, scroll, plan on)
    prop::collection::vec((0u8..6, 0usize..=12, "[a-z]{1,5}", 480.0f32..=1000.0, 0.0f32..=4000.0, any::<bool>()), 1..=8)
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-084: over arbitrary sequences of appends, in-place updates (tool results /
    /// streaming reasoning / usage), scrolls, width changes, language/model switches and
    /// plan changes, the cached virtualized layout's windowed pass always matches a full
    /// reference scan over the cached heights, every drawn item is re-measured to its true
    /// height, and once all items are measured the cache equals the full layout (total
    /// height, per-item heights, signatures). Width changes are debounced to one
    /// re-measure once the new width settles.
    #[test]
    fn prop_bug_084_timeline_layout_matches_full_reference(
        init in prop::collection::vec((0u8..4, "[a-z ]{0,12}"), 1..=8),
        raw_ops in gen_ops(),
    ) {
        let mut items: Vec<Item> = init
            .iter()
            .enumerate()
            .map(|(i, (kind, text))| make_item(i as u64 + 1, *kind, text))
            .collect();
        let mut next_seq = items.len() as u64 + 1;
        let mut cache = TimelineLayout::default();
        let mut lang: &'static str = "en";
        let mut model = "model-1".to_string();
        let mut plan: Option<Plan> = None;
        let mut width = 800.0f32;
        let mut scroll = 0.0f32;

        // Cold cache: exactly one full measuring pass.
        assert!(matches!(cache.prepare(&items, plan.as_ref(), width, lang, &model, viewport(scroll)), TimelinePass::Measure), "cold cache must measure");
        commit_full(&mut cache, &items, plan.as_ref(), width, lang, &model);

        for (n, (kind, idx_seed, salt, w_seed, scroll_seed, plan_on)) in raw_ops.iter().enumerate() {
            let op = match kind % 6 {
                0 => Op::Append((kind / 6) % 4, salt.clone()),
                1 => Op::Update(idx_seed % items.len(), salt.clone(), kind % 7),
                2 => Op::Scroll(*scroll_seed),
                3 => Op::Width(*w_seed),
                4 => {
                    if n % 2 == 0 {
                        Op::Lang
                    } else {
                        Op::Model
                    }
                }
                _ => Op::Plan(*plan_on, salt.clone()),
            };
            match op {
                Op::Append(k, text) => {
                    items.push(make_item(next_seq, k, &text));
                    next_seq += 1;
                    // One append reconciles incrementally (never a full re-measure).
                    let _ = drive_windowed(&mut cache, &items, plan.as_ref(), width, lang, &model, viewport(scroll));
                }
                Op::Update(idx, salt, mode) => {
                    let changed = mutate_item(&mut items[idx], &salt, mode);
                    assert!(changed, "update of item {idx} must change its signature");
                    if idx == 0 {
                        // A changed front item is ambiguous with a MAX_ITEMS shift: the cache
                        // conservatively resets to a full measuring pass.
                        let pass = cache.prepare(&items, plan.as_ref(), width, lang, &model, viewport(scroll));
                        assert!(matches!(pass, TimelinePass::Measure), "changing the leading item re-measures");
                        commit_full(&mut cache, &items, plan.as_ref(), width, lang, &model);
                    }
                    let _ = drive_windowed(&mut cache, &items, plan.as_ref(), width, lang, &model, viewport(scroll));
                }
                Op::Scroll(offset) => {
                    scroll = offset;
                    let _ = drive_windowed(&mut cache, &items, plan.as_ref(), width, lang, &model, viewport(scroll));
                }
                Op::Width(w) => {
                    let changed_width = (cache.measured_width - w).abs() > TIMELINE_WIDTH_TOL;
                    if changed_width {
                        // First frame at the new width stays windowed (debounce), sets pending_width.
                        let pass = cache.prepare(&items, plan.as_ref(), w, lang, &model, viewport(scroll));
                        assert!(matches!(pass, TimelinePass::Windowed(_)), "first changed-width frame reuses cached heights");
                        assert_eq!(cache.pending_width, Some(w), "changed width is recorded as pending");
                        // A second consecutive frame at the settled width re-measures once.
                        let pass2 = cache.prepare(&items, plan.as_ref(), w, lang, &model, viewport(scroll));
                        assert!(matches!(pass2, TimelinePass::Measure), "settled width triggers one full measure");
                        width = w;
                        commit_full(&mut cache, &items, plan.as_ref(), width, lang, &model);
                        // The next frame at the same width is windowed again.
                        let _ = drive_windowed(&mut cache, &items, plan.as_ref(), width, lang, &model, viewport(scroll));
                    } else {
                        let _ = drive_windowed(&mut cache, &items, plan.as_ref(), w, lang, &model, viewport(scroll));
                    }
                }
                Op::Lang => {
                    lang = if lang == "en" { "zh" } else { "en" };
                    let pass = cache.prepare(&items, plan.as_ref(), width, lang, &model, viewport(scroll));
                    assert!(matches!(pass, TimelinePass::Measure), "language change re-measures immediately");
                    commit_full(&mut cache, &items, plan.as_ref(), width, lang, &model);
                    let _ = drive_windowed(&mut cache, &items, plan.as_ref(), width, lang, &model, viewport(scroll));
                }
                Op::Model => {
                    model = if model == "model-1" { "model-2".into() } else { "model-1".into() };
                    let pass = cache.prepare(&items, plan.as_ref(), width, lang, &model, viewport(scroll));
                    assert!(matches!(pass, TimelinePass::Measure), "effective-model change re-measures immediately");
                    commit_full(&mut cache, &items, plan.as_ref(), width, lang, &model);
                    let _ = drive_windowed(&mut cache, &items, plan.as_ref(), width, lang, &model, viewport(scroll));
                }
                Op::Plan(on, salt) => {
                    let old_sig = plan_signature(plan.as_ref());
                    // Include the operation index so two plan ops that happen to draw the
                    // same random salt still produce genuinely different plans (otherwise
                    // "replacing the plan changes its signature" is false by construction).
                    let salt = format!("{salt}-{n}");
                    plan = if on {
                        Some(Plan {
                            goal: format!("goal {salt}"),
                            done_criteria: vec![format!("done {salt}")],
                            steps: vec!["one".into(), "two".into()],
                        })
                    } else {
                        None
                    };
                    let new_sig = plan_signature(plan.as_ref());
                    if plan.is_some() {
                        assert_ne!(old_sig, new_sig, "setting or replacing the plan changes its signature");
                    } else {
                        assert_eq!(new_sig, 0, "no plan has signature 0");
                    }
                    let p = drive_windowed(&mut cache, &items, plan.as_ref(), width, lang, &model, viewport(scroll));
                    if plan.is_some() {
                        assert!(p.draw_plan, "a newly set/changed plan is drawn (and measured) on the next windowed pass");
                        assert!(cache.plan_measured, "simulated draw records the plan height");
                        // Scrolled far down, the unchanged plan is no longer laid out.
                        let far = drive_windowed(&mut cache, &items, plan.as_ref(), width, lang, &model, viewport(2000.0));
                        if far.start > 0 && far.plan_height > 0.0 {
                            assert!(!far.draw_plan, "an unchanged off-screen plan is not drawn");
                        }
                    } else {
                        assert_eq!(p.plan_height, 0.0);
                        assert!(!p.draw_plan);
                    }
                }
            }
        }
    }

    /// BUG-084: `item_sig` changes whenever any height-relevant field changes (text,
    /// reasoning, usage tokens, elapsed time, tool status/preview/name/duration/result,
    /// notice title/detail/level, image list, seq) and is stable for equal items.
    #[test]
    fn prop_bug_084_item_sig_tracks_height_relevant_changes(
        a in "[a-z]{0,40}",
        suffix in "[a-z]{1,8}",
        n in 1u64..=9999,
        kind in 0u8..4,
        mode in 0u8..5,
    ) {
        let mut item = make_item(n, kind, &a);
        let sig_before = item_sig(&item);
        assert_eq!(sig_before, item_sig(&item.clone()), "same item fields → same signature");
        assert!(mutate_item(&mut item, &suffix, mode), "mutation kind={kind} mode={mode} must change the signature");
        assert_ne!(item_sig(&item), sig_before);
        // Appending text always changes the signature (length + sampled blocks change).
        let mut u = user_item(n, &a);
        let s0 = item_sig(&u);
        if let Item::User { text, .. } = &mut u {
            text.push_str(&suffix);
        }
        assert_ne!(item_sig(&u), s0, "appended text changes the signature");
        // Seq identifies the item.
        assert_ne!(item_sig(&user_item(n, &a)), item_sig(&user_item(n + 1, &a)), "different seq → different signature");
        // Plan signatures: None is 0, Some is non-zero, content changes alter the hash.
        let p1 = Plan { goal: format!("g{a}"), done_criteria: vec!["c".into()], steps: vec!["s".into()] };
        let p2 = Plan { goal: format!("g{a}{suffix}"), ..p1.clone() };
        let p3 = Plan { steps: vec!["s".into(), suffix.clone()], ..p1.clone() };
        // Suffix alone can equal the default criterion "c"; add a suffix to it
        // so the criterion is guaranteed to differ from `p1`.
        let p4 = Plan { done_criteria: vec![format!("{suffix}-extra")], ..p1.clone() };
        assert_eq!(plan_signature(None), 0);
        assert_ne!(plan_signature(Some(&p1)), 0);
        assert_eq!(plan_signature(Some(&p1.clone())), plan_signature(Some(&p1)));
        assert_ne!(plan_signature(Some(&p1)), plan_signature(Some(&p2)));
        assert_ne!(plan_signature(Some(&p1)), plan_signature(Some(&p3)));
        assert_ne!(plan_signature(Some(&p1)), plan_signature(Some(&p4)));
    }
}

// =====================================================================
// BUG-089: popup outside-click handling
// =====================================================================

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-089: the parent popup's outside-click closure is skipped entirely while any
    /// egui popup (e.g. a ComboBox dropdown inside the model popup) is open, so clicking a
    /// dropdown option is delivered to the popup instead of closing the parent. With no
    /// popup open, a click closes the parent iff it lands outside both the anchor and the
    /// popup rect, and the reported click position is the pointer position.
    #[test]
    fn prop_bug_089_outside_click_defers_while_any_popup_is_open(
        ax in 60.0f32..=400.0,
        ay in 60.0f32..=360.0,
        aw in 40.0f32..=220.0,
        ah in 20.0f32..=70.0,
        px in 40.0f32..=460.0,
        py in 40.0f32..=420.0,
        pw in 40.0f32..=220.0,
        ph in 30.0f32..=160.0,
        cx in 0.0f32..=520.0,
        cy in 0.0f32..=440.0,
        popup_open in any::<bool>(),
        has_anchor in any::<bool>(),
        has_popup in any::<bool>(),
        do_click in any::<bool>(),
    ) {
        let anchor = has_anchor.then(|| Rect::from_min_size(pos2(ax, ay), vec2(aw, ah)));
        let popup = has_popup.then(|| Rect::from_min_size(pos2(px, py), vec2(pw, ph)));
        let p = pos2(cx, cy);
        let inside = anchor.is_some_and(|r| r.expand(2.0).contains(p)) || popup.is_some_and(|r| r.contains(p));
        let expected = if popup_open || !do_click {
            (false, None)
        } else if inside {
            (false, Some(p))
        } else {
            (true, Some(p))
        };

        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(520.0, 440.0));
        let result = std::cell::RefCell::new((true, Some(Pos2::ZERO)));
        // Frame 1: press (sets up egui's click state).
        if do_click {
            let input = RawInput { screen_rect: Some(screen), time: Some(0.0), events: vec![Event::PointerMoved(p)], ..Default::default() };
            let _ = ctx.run(input, |_| {});
            let input = RawInput { screen_rect: Some(screen), time: Some(0.1), events: vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }], ..Default::default() };
            let _ = ctx.run(input, |_| {});
        }
        // Frame 2: release (if clicking) and evaluate outside_click.
        let events = if do_click {
            vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]
        } else {
            vec![]
        };
        let input = RawInput { screen_rect: Some(screen), time: Some(0.2), events, ..Default::default() };
        let out: FullOutput = ctx.run(input, |ctx| {
            if popup_open {
                egui::Popup::open_id(ctx, Id::new(("props-combo-dropdown", 7u8)));
            }
            *result.borrow_mut() = outside_click(ctx, anchor, popup);
        });
        let _ = out;
        let got = *result.borrow();
        assert_eq!(got, expected, "popup_open={popup_open} click={do_click} inside={inside} anchor={anchor:?} popup={popup:?} p={p:?}");
        if popup_open {
            assert_eq!(got, (false, None), "any open egui popup suppresses the parent outside-click closure");
        }
    }
}

// =====================================================================
// BUG-096: reasoning bubble / collapsible header layout
// =====================================================================

fn collect_shapes(shape: &Shape, out: &mut Vec<Shape>) {
    match shape {
        Shape::Vec(v) => {
            for s in v {
                collect_shapes(s, out);
            }
        }
        other => out.push(other.clone()),
    }
}

fn shapes_of(out: &FullOutput) -> Vec<Shape> {
    let mut v = Vec::new();
    for clipped in &out.shapes {
        collect_shapes(&clipped.shape, &mut v);
    }
    v
}

fn run_assistant_frame(ctx: &egui::Context, time: f64, events: Vec<Event>, text: &str, reasoning: &str, streaming: bool, seed: u64) -> Vec<Shape> {
    let pal = ThemeId::Light.palette();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(700.0, 500.0));
    let input = RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
    let out = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.set_width(520.0);
            let mut on_open = |_: FileLink| {};
            let mut lc = LinkCtx { resolver: None, on_open: &mut on_open, rects: None };
            draw_assistant(ui, pal, Id::new(("props-reasoning", seed)), text, reasoning, streaming, &mut lc);
        });
    });
    shapes_of(&out)
}

fn bubble_rects(shapes: &[Shape], pal: &Palette) -> Vec<Rect> {
    shapes
        .iter()
        .filter_map(|s| match s {
            Shape::Rect(r) if r.fill == pal.assistant_bubble => Some(r.rect),
            _ => None,
        })
        .collect()
}

fn text_shots(shapes: &[Shape]) -> Vec<(String, Rect)> {
    shapes
        .iter()
        .filter_map(|s| match s {
            Shape::Text(t) => Some((t.galley.text().to_string(), Rect::from_min_size(t.pos, t.galley.size()))),
            _ => None,
        })
        .collect()
}

fn small_filled_circles(shapes: &[Shape]) -> Vec<(Pos2, f32)> {
    shapes
        .iter()
        .filter_map(|s| match s {
            Shape::Circle(c) if c.fill.a() > 0 && c.radius < 2.8 => Some((c.center, c.radius)),
            _ => None,
        })
        .collect()
}

fn click_frames(ctx: &egui::Context, time0: f64, at: Pos2, draw: &mut dyn FnMut(&egui::Context, f64, Vec<Event>)) {
    draw(ctx, time0 + 0.05, vec![Event::PointerMoved(at)]);
    draw(ctx, time0 + 0.10, vec![]);
    draw(ctx, time0 + 0.15, vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
    draw(ctx, time0 + 0.20, vec![]);
    draw(ctx, time0 + 0.25, vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    draw(ctx, time0 + 0.30, vec![]);
}

proptest! {
    #![proptest_config(ui_cfg())]

    /// BUG-096: for generated (text, reasoning, streaming) message shapes the assistant
    /// bubble is never empty: a reasoning header is rendered INSIDE the bubble when
    /// reasoning exists, body text renders inside the bubble when text exists, a streaming
    /// message with no body shows the working pulse inside the bubble, and toggling the
    /// Reasoning header expands the bubble (showing the reasoning text inside it) and
    /// collapses it back to the compact height.
    #[test]
    fn prop_bug_096_reasoning_header_lives_inside_bubble_and_toggles_height(
        text in prop::option::of("[A-Za-z][A-Za-z0-9 ]{0,36}"),
        reasoning in prop::option::of("[A-Za-z][A-Za-z0-9 ]{0,48}"),
        streaming in any::<bool>(),
        seed in any::<u64>(),
    ) {
        let text = text.unwrap_or_default();
        let reasoning = reasoning.unwrap_or_default();
        let has_text = !text.is_empty();
        let has_reasoning = !reasoning.trim().is_empty();
        // The reasoning is looked for among all texts, and must not be found in the body.
        prop_assume!(!has_reasoning || !text.contains(reasoning.trim()));
        let pal = ThemeId::Light.palette();
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);

        let draw = |c: &egui::Context, tm: f64, ev: Vec<Event>| run_assistant_frame(c, tm, ev, &text, &reasoning, streaming, seed);
        let shapes = draw(&ctx, 0.0, vec![]);
        let bubbles = bubble_rects(&shapes, pal);
        assert_eq!(bubbles.len(), 1, "exactly one assistant bubble for one message");
        let bubble = bubbles[0];
        assert!(bubble.width() > 10.0 && bubble.height() > 5.0, "bubble must not be empty: {bubble:?}");
        let shots = text_shots(&shapes);
        // Structural header detection (independent of the UI language): the collapsed
        // Reasoning header is the first text shape painted inside the bubble; without
        // reasoning no header exists.
        let inside_shots: Vec<(String, Rect)> = shots.iter().filter(|(_, r)| bubble.contains(r.center())).cloned().collect();
        let header = if has_reasoning { inside_shots.first().cloned() } else { None };

        if has_reasoning {
            let (_, hrect) = header.clone().ok_or_else(|| TestCaseError::fail(format!("reasoning header missing; shots: {:?}", shots.iter().map(|s| &s.0).collect::<Vec<_>>())))?;
            assert!(bubble.contains(hrect.center()), "reasoning header {hrect:?} must live inside the bubble {bubble:?}");
        } else if has_text {
            assert!(
                inside_shots.iter().all(|(txt, _)| txt.trim() == text.trim()),
                "without reasoning the bubble contains only the body text: {inside_shots:?}"
            );
        } else {
            assert!(inside_shots.is_empty(), "no reasoning header/text without reasoning content: {inside_shots:?}");
        }
        if has_text {
            let body = inside_shots.iter().find(|(txt, _)| txt.trim() == text.trim());
            let (_, brect) = body.ok_or_else(|| TestCaseError::fail(format!("assistant text missing; shots: {:?}", shots.iter().map(|s| &s.0).collect::<Vec<_>>())))?;
            assert!(bubble.contains(brect.center()), "assistant text {brect:?} must be inside the bubble {bubble:?}");
        }
        let dots = small_filled_circles(&shapes);
        let dots_inside: Vec<_> = dots.iter().filter(|(c, _)| bubble.contains(*c)).collect();
        if !has_text && streaming {
            assert!(!dots_inside.is_empty(), "a streaming message with no body must show the working pulse inside the bubble");
        }
        if !has_text && !streaming {
            assert!(dots_inside.is_empty(), "a finished reasoning-only message shows no working pulse");
        }
        if has_reasoning {
            let collapsed_h = bubble.height();
            let (_, hrect) = header.expect("header present");
            click_frames(&ctx, 0.4, hrect.center(), &mut |c, tm, ev| {
                let _ = draw(c, tm, ev);
            });
            let expanded_shapes = draw(&ctx, 0.9, vec![]);
            let expanded = bubble_rects(&expanded_shapes, pal);
            assert_eq!(expanded.len(), 1);
            let expanded_h = expanded[0].height();
            assert!(expanded_h > collapsed_h + 3.0, "expanding the reasoning header must grow the bubble: {collapsed_h} -> {expanded_h}");
            let expanded_shots = text_shots(&expanded_shapes);
            let rtrim = reasoning.trim();
            let rshot = expanded_shots.iter().find(|(txt, _)| txt.contains(rtrim));
            assert!(rshot.is_some(), "expanded reasoning text must be rendered; shots: {:?}", expanded_shots.iter().map(|s| &s.0).collect::<Vec<_>>());
            let rrect = rshot.unwrap().1;
            assert!(expanded[0].contains(rrect.center()), "expanded reasoning text {rrect:?} must live inside the bubble {:?}", expanded[0]);
            // Collapse again: back to the compact height and the reasoning text hidden.
            let expanded_inside: Vec<(String, Rect)> = expanded_shots.iter().filter(|(_, r)| expanded[0].contains(r.center())).cloned().collect();
            let header2 = expanded_inside
                .iter()
                .find(|(txt, _)| txt.trim() != text.trim() && !txt.contains(rtrim))
                .expect("header still present when expanded");
            click_frames(&ctx, 1.0, header2.1.center(), &mut |c, tm, ev| {
                let _ = draw(c, tm, ev);
            });
            let collapsed_shapes = draw(&ctx, 1.5, vec![]);
            let collapsed2 = bubble_rects(&collapsed_shapes, pal);
            assert_eq!(collapsed2.len(), 1);
            assert!((collapsed2[0].height() - collapsed_h).abs() <= 2.0, "collapsing restores the compact bubble height: {} vs {collapsed_h}", collapsed2[0].height());
            let hidden = text_shots(&collapsed_shapes).iter().any(|(txt, _)| txt.contains(rtrim));
            assert!(!hidden, "collapsed reasoning text is not laid out");
        }
    }
}
