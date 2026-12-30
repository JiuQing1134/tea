//! Headless (synthetic-event) property tests for the model popup outside-click fix
//! (BUG-089), task-item dropdown geometry (BUG-092), solid scroll gutters (BUG-094) and
//! the composer Enter/IME state machine (BUG-095).

use eframe::egui::{self, pos2, vec2, Event, FullOutput, Id, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};
use proptest::prelude::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app::NativeApp;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 4, max_shrink_iters: 256, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn ui_cfg() -> ProptestConfig {
    ProptestConfig { cases: 6, max_shrink_iters: 256, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("tea_native_headless_props_{tag}_{}_{}_{}", std::process::id(), nanos, n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Minimal headless harness: drives the real `ui::draw` with synthetic egui input only.
struct Headless {
    ctx: egui::Context,
    app: NativeApp,
    time: f64,
    screen: Rect,
}

impl Headless {
    fn new(tmp: &TempDir) -> Self {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let cfg = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let app = NativeApp::with_ctx_test(&ctx, cfg);
        let mut h = Self { ctx, app, time: 0.0, screen: Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)) };
        h.step(vec![]);
        h.step(vec![]);
        h
    }
    fn step_extra(&mut self, events: Vec<Event>, extra: f64, pre: impl FnOnce(&egui::Context, &mut NativeApp)) -> FullOutput {
        self.time += 1.0 / 60.0 + extra;
        let input = RawInput { screen_rect: Some(self.screen), time: Some(self.time), events, ..Default::default() };
        let app = &mut self.app;
        let mut pre = Some(pre);
        self.ctx.run(input, |ctx| {
            if let Some(f) = pre.take() {
                f(ctx, app);
            }
            crate::ui::draw(app, ctx);
        })
    }
    fn step(&mut self, events: Vec<Event>) -> FullOutput {
        self.step_extra(events, 0.0, |_, _| {})
    }
    fn click(&mut self, p: Pos2) {
        self.step(vec![Event::PointerMoved(p)]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
    }
}

// =====================================================================
// BUG-089: model popup outside-click is skipped while an egui popup is open
// =====================================================================

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-089: clicking a ComboBox dropdown option inside the model popup must not close
    /// the parent popup in the same frame. With the anchor recorded and the model popup
    /// open, an outside click is ignored while any egui popup is open (`Popup::is_any_open`)
    /// and closes the parent only on a later outside click; a click inside the popup keeps
    /// it open either way.
    #[test]
    fn prop_bug_089_model_popup_survives_clicks_while_a_dropdown_popup_is_open(
        outside_x in 330.0f32..=950.0,
        outside_y in 60.0f32..=300.0,
    ) {
        let tmp = TempDir::new("popup");
        let mut h = Headless::new(&tmp);
        h.app.settings.provider = "deepseek".into();
        h.app.settings.model.clear();
        h.step(vec![]);
        let anchor = h.app.model_anchor.expect("model chip rect is recorded");
        let outside = pos2(outside_x, outside_y);

        // Open the model popup through a real click on the model button.
        h.click(anchor.center());
        assert!(h.app.model_popup, "clicking the model chip opens the popup");
        h.step(vec![]);
        let popup = h.app.model_popup_rect.expect("model popup rect is recorded while open");
        prop_assume!(!popup.contains(outside) && !anchor.expand(2.0).contains(outside));

        // Click outside while an egui popup (the reason ComboBox dropdown) is open: the
        // parent popup must NOT close in this frame.
        h.step(vec![Event::PointerMoved(outside)]);
        h.step(vec![]);
        h.step(vec![Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        h.step(vec![]);
        h.step_extra(vec![Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }], 0.0, |ctx, _| {
            egui::Popup::open_id(ctx, Id::new("props-combo-dropdown"));
        });
        h.step(vec![]);
        assert!(h.app.model_popup, "outside click must be ignored while an egui popup is open");
        assert!(h.app.model_popup_rect.is_some(), "the parent popup stays drawn");

        // Now the same outside click with no popup open closes the parent popup.
        h.click(outside);
        assert!(!h.app.model_popup, "a later outside click closes the parent popup");

        // Reopen: a click inside the popup (top-left frame padding) does not close it.
        h.click(anchor.center());
        assert!(h.app.model_popup, "reopened");
        h.step(vec![]);
        let popup = h.app.model_popup_rect.expect("popup rect");
        let inside = pos2(popup.left() + 4.0, popup.top() + 4.0);
        h.click(inside);
        assert!(h.app.model_popup, "a click inside the popup keeps it open");
        assert!(h.app.model_popup_rect.is_some());
    }
}

// =====================================================================
// BUG-092: Task-mode item dropdown height / reachability
// =====================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Inbox,
    Item(usize),
    NewItem,
}

#[derive(Default)]
struct ComboState {
    selected: Option<usize>,
    new_clicks: usize,
    clicks: Vec<Row>,
    rows: Vec<(Row, Rect)>,
    button: Option<Rect>,
    open: bool,
}

/// One Task-item ComboBox frame mirroring the composer's configuration:
/// `ComboBox::from_id_salt("task-item-combo").width(128.0).height(220.0)` listing
/// Inbox, every item, a separator and "＋ New item".
fn combo_frame(ctx: &egui::Context, time: f64, events: Vec<Event>, items: &[String], st: &Rc<RefCell<ComboState>>) {
    st.borrow_mut().rows.clear();
    st.borrow_mut().clicks.clear();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(700.0, 420.0));
    let input = RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
    let s = st.clone();
    let _ = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let label = {
                let stb = s.borrow();
                match stb.selected {
                    Some(i) => items[i].clone(),
                    None => "Inbox".to_string(),
                }
            };
            let s_show = s.clone();
            let combo = egui::ComboBox::from_id_salt("task-item-combo").selected_text(label).width(128.0).height(220.0).show_ui(ui, |ui| {
                let mut stb = s_show.borrow_mut();
                let inbox = ui.selectable_label(stb.selected.is_none(), "Inbox");
                stb.rows.push((Row::Inbox, inbox.rect));
                if inbox.clicked() {
                    stb.selected = None;
                    stb.clicks.push(Row::Inbox);
                }
                for (i, title) in items.iter().enumerate() {
                    let r = ui.selectable_label(stb.selected == Some(i), title);
                    stb.rows.push((Row::Item(i), r.rect));
                    if r.clicked() {
                        stb.selected = Some(i);
                        stb.clicks.push(Row::Item(i));
                    }
                }
                ui.separator();
                let new_r = ui.selectable_label(false, "＋ New item");
                stb.rows.push((Row::NewItem, new_r.rect));
                if new_r.clicked() {
                    stb.new_clicks += 1;
                    stb.clicks.push(Row::NewItem);
                }
            });
            let mut stb = s.borrow_mut();
            stb.button = Some(combo.response.rect);
            stb.open = egui::Popup::is_any_open(ctx);
        });
    });
}

proptest! {
    #![proptest_config(ui_cfg())]

    /// BUG-092: the Task-mode Item dropdown configured like the composer (width 128,
    /// max menu height 220) opens a menu tall enough for Inbox + all N items + "+ New item"
    /// for any N in 0..=6 generated item titles: every row is laid out, and clicking any row
    /// (including the last one and "+ New item") selects that row and closes the menu; with
    /// zero items Inbox and "+ New item" are still reachable.
    #[test]
    fn prop_bug_092_task_item_dropdown_rows_are_all_reachable(titles in prop::collection::vec("[A-Za-z0-9 ]{1,14}", 0..=6)) {
        let items: Vec<String> = titles.iter().enumerate().map(|(i, t)| format!("{} {t}", i + 1)).collect();
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let st = Rc::new(RefCell::new(ComboState::default()));
        // Start with a non-Inbox selection when possible so clicking Inbox is observable.
        st.borrow_mut().selected = if items.is_empty() { None } else { Some(items.len() - 1) };
        let mut time = 0.0f64;
        let mut frame = |events: Vec<Event>, time: &mut f64| {
            *time += 1.0 / 60.0;
            combo_frame(&ctx, *time, events, &items, &st);
        };
        frame(vec![], &mut time);
        frame(vec![], &mut time);
        let button = st.borrow().button.expect("combo button rect recorded");
        let bc = button.center();

        let open_menu = |frame: &mut dyn FnMut(Vec<Event>, &mut f64), time: &mut f64| {
            // Click the button if the menu is not already open, then let it settle.
            for _ in 0..2 {
                if st.borrow().open && !st.borrow().rows.is_empty() {
                    break;
                }
                let bc = st.borrow().button.expect("button").center();
                frame(vec![Event::PointerMoved(bc)], time);
                frame(vec![Event::PointerButton { pos: bc, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }], time);
                frame(vec![Event::PointerButton { pos: bc, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }], time);
                frame(vec![], time);
                frame(vec![], time);
            }
        };

        let mut expected_rows = vec![Row::Inbox];
        for i in 0..items.len() {
            expected_rows.push(Row::Item(i));
        }
        expected_rows.push(Row::NewItem);

        open_menu(&mut frame, &mut time);
        assert!(st.borrow().open && !st.borrow().rows.is_empty(), "menu opens on click");
        let rows = st.borrow().rows.clone();
        assert_eq!(rows.iter().map(|(r, _)| *r).collect::<Vec<_>>(), expected_rows.clone(), "all rows are laid out (Inbox + items + New item)");
        // Rows are stacked top-to-bottom without overlap and inside the screen.
        for w in rows.windows(2) {
            assert!(w[1].1.top() >= w[0].1.bottom() - 0.5, "row {:?} overlaps the next: {:?} then {:?}", w[0].0, w[0].1, w[1].1);
        }
        for (_, r) in &rows {
            assert!(r.width() > 10.0 && r.height() > 8.0, "row {r:?} has a clickable size");
            assert!(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 420.0)).contains(r.center()), "row centre {r:?} is on screen");
        }
        // The menu popup itself must be tall enough to contain the last row (the old
        // height(24) clipped the list in the same frame).
        let last = rows.last().unwrap().1;
        assert!(last.bottom() - rows.first().unwrap().1.top() <= 225.0, "menu spans multiple rows within the 220 px popup cap");
        assert!(last.bottom() <= 420.0, "the bottom row (New item) is inside the visible window");

        // Click every row in turn; each click must select exactly that row and close the menu.
        for target in expected_rows.clone() {
            open_menu(&mut frame, &mut time);
            assert!(st.borrow().open, "menu re-opens for {target:?}");
            let rows_now = st.borrow().rows.clone();
            let (_, rect) = rows_now.iter().find(|(r, _)| *r == target).expect("target row present");
            let p = rect.center();
            st.borrow_mut().clicks.clear();
            let before_new = st.borrow().new_clicks;
            frame(vec![Event::PointerMoved(p)], &mut time);
            frame(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }], &mut time);
            frame(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }], &mut time);
            let clicked = st.borrow().clicks.clone();
            frame(vec![], &mut time);
            frame(vec![], &mut time);
            assert!(clicked.contains(&target), "clicking row {target:?} at {p:?} must register on that row (clicks={clicked:?})");
            match target {
                Row::Inbox => assert_eq!(st.borrow().selected, None, "Inbox selected"),
                Row::Item(i) => assert_eq!(st.borrow().selected, Some(i), "item {i} selected"),
                Row::NewItem => assert_eq!(st.borrow().new_clicks, before_new + 1, "New item action fired"),
            }
            assert!(!st.borrow().open, "selecting {target:?} closes the dropdown");
        }
        let _ = bc;
    }
}

// =====================================================================
// BUG-094: solid scroll style reserves the scrollbar gutter
// =====================================================================

#[derive(Clone)]
struct ScrollShot {
    outer: Rect,
    inner: Rect,
    button: Rect,
    floating: bool,
    bar_width: f32,
    gutter: f32,
}

impl Default for ScrollShot {
    fn default() -> Self {
        Self { outer: Rect::NOTHING, inner: Rect::NOTHING, button: Rect::NOTHING, floating: false, bar_width: 0.0, gutter: 0.0 }
    }
}

fn scroll_frame(ctx: &egui::Context, time: f64, w: f32, h: f32, rows: usize, offset: f32, solid: bool) -> ScrollShot {
    let shot = Rc::new(RefCell::new(ScrollShot::default()));
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
    let input = RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
    let sh = shot.clone();
    let _ = ctx.run(input, |ctx| {
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
            ui.set_width(w);
            if solid {
                crate::ui::solid_scroll_style(ui);
            }
            let style = ui.style().spacing.scroll;
            let outer = ui.available_rect_before_wrap();
            let out = egui::ScrollArea::vertical().id_salt("props-scroll-area").max_height(h).auto_shrink([false, false]).vertical_scroll_offset(offset).show(
                ui,
                |ui| {
                    ui.set_width(ui.available_width());
                    for row in 0..rows {
                        ui.add_space(22.0);
                        ui.label(format!("row {row}"));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let b = ui.button("Repositories");
                        sh.borrow_mut().button = b.rect;
                    });
                },
            );
            let mut s = sh.borrow_mut();
            s.outer = outer;
            s.inner = out.inner_rect;
            s.floating = style.floating;
            s.bar_width = style.bar_width;
            s.gutter = style.bar_inner_margin + style.bar_width + style.bar_outer_margin;
        });
    });
    let s = shot.borrow().clone();
    s
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-094: `solid_scroll_style` switches the scroll area to non-floating bars that
    /// allocate a gutter, so content (including right-aligned buttons) is narrower than the
    /// outer rect by the bar gutter, never overlaps the right-hand scrollbar column, and
    /// stays contained at every scroll offset; a default floating scroll area instead lets
    /// right-aligned content run underneath the bar column (the bug being fixed).
    #[test]
    fn prop_bug_094_solid_scroll_reserves_gutter_and_keeps_controls_clear(
        w in 240.0f32..=520.0,
        h in 120.0f32..=280.0,
        rows in 12usize..=28,
        offsets in prop::collection::vec(0.0f32..=180.0, 1..=3),
    ) {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        // Warm-up frames let the bar visibility animation settle (bar shows because the
        // content is taller than the viewport).
        let mut time = 0.0f64;
        let mut last = ScrollShot::default();
        for _ in 0..3 {
            time += 0.25;
            last = scroll_frame(&ctx, time, w, h, rows, 0.0, true);
        }
        assert!(!last.floating, "solid_scroll_style makes scroll bars non-floating");
        assert!(last.bar_width > 0.0);
        let gutter = last.gutter;
        assert!(gutter >= last.bar_width, "gutter includes the bar width");
        assert!(
            ((last.outer.width() - last.inner.width()) - gutter).abs() <= 0.75,
            "solid scroll must reserve exactly the gutter: outer {} inner {} expected gutter {gutter}",
            last.outer.width(),
            last.inner.width()
        );
        // Right-aligned button stays inside the content rect and left of the scrollbar column.
        assert!(last.button.right() <= last.inner.right() + 0.6, "button {:?} not inside content {:?}", last.button, last.inner);
        assert!(last.button.right() <= last.outer.right() - last.bar_width + 0.6, "button {:?} intrudes into the scrollbar column at x >= {}", last.button, last.outer.right() - last.bar_width);
        assert!(last.button.left() >= last.inner.left() - 0.6);

        // At arbitrary scroll offsets the content width (and the right-aligned control's
        // horizontal position) must not change or overlap the bar column.
        for off in offsets {
            assert!(off >= 0.0);
            time += 0.05;
            let s = scroll_frame(&ctx, time, w, h, rows, off, true);
            assert!(((s.outer.width() - s.inner.width()) - gutter).abs() <= 0.75, "offset {off}: gutter changed");
            assert!(s.button.right() <= s.inner.right() + 0.6, "offset {off}: button escapes content");
            assert!(s.button.right() <= s.outer.right() - s.bar_width + 0.6, "offset {off}: button overlaps scrollbar");
        }

        // Contrast with the default (floating) scroll style: no gutter is reserved, and a
        // right-aligned button extends into the scrollbar column — exactly the overlap the
        // solid style fixes.
        let ctx2 = egui::Context::default();
        ctx2.set_pixels_per_point(1.0);
        let mut t2 = 0.0f64;
        let mut floating = ScrollShot::default();
        for _ in 0..3 {
            t2 += 0.25;
            floating = scroll_frame(&ctx2, t2, w, h, rows, 0.0, false);
        }
        assert!(floating.floating, "default scroll style is floating");
        assert!((floating.outer.width() - floating.inner.width()).abs() <= 0.75, "floating scroll reserves no gutter");
        assert!(floating.button.right() > floating.outer.right() - floating.bar_width, "floating right-aligned controls sit in the scrollbar column (the bug)");
    }
}

// =====================================================================
// BUG-095: composer Enter / IME state machine
// =====================================================================

fn composer_setup(h: &mut Headless, draft: &str) {
    h.app.settings.provider = "deepseek".into();
    h.app.settings.model.clear();
    h.app.state.connection = crate::state::Connection::Connected;
    h.app.state.busy = true; // sends are queued client-side; no sidecar write is attempted
    h.app.active_tab = "agent".into();
    h.step(vec![]);
    h.step(vec![]);
    // Click into the composer input area (main column right of the sidebar).
    h.click(pos2(500.0, 700.0));
    assert!(h.ctx.memory(|m| m.has_focus(Id::new("composer-input"))), "clicking the composer input focuses it");
    h.app.composer_text = draft.to_string();
    h.app.composer_cursor_end = true;
    h.step(vec![]);
    assert!(h.ctx.memory(|m| m.has_focus(Id::new("composer-input"))), "composer keeps focus while typing");
}

fn press_enter(h: &mut Headless, modifiers: Modifiers) {
    h.step(vec![Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers }]);
    h.step(vec![Event::Key { key: Key::Enter, physical_key: None, pressed: false, repeat: false, modifiers }]);
    h.step(vec![]);
}

proptest! {
    #![proptest_config(ui_cfg())]

    /// BUG-095: Enter sends exactly the current composer content once (trimmed, with no
    /// trailing inserted newline) and clears the composer; an empty/whitespace draft is not
    /// sent and stays in the box; Shift+Enter inserts a newline and does not send; a
    /// Commit+Enter frame consumes Enter without sending; repeated idle frames never
    /// resend.
    #[test]
    fn prop_bug_095_enter_sends_exactly_current_text_once(
        draft in "[A-Za-z0-9 ,]{0,24}(\\n[A-Za-z0-9 ,]{0,16})?",
        scenario in 0u8..3,
        ime_word in "[a-z]{1,6}",
    ) {
        let tmp = TempDir::new("composer");
        let mut h = Headless::new(&tmp);
        composer_setup(&mut h, &draft);
        let trimmed = draft.trim().to_string();
        match scenario {
            0 => {
                press_enter(&mut h, Modifiers::NONE);
                if trimmed.is_empty() {
                    assert!(h.app.queued_prompts.is_empty(), "empty draft must not send");
                    assert_eq!(&h.app.composer_text, &draft, "empty draft stays in the composer");
                } else {
                    assert_eq!(h.app.queued_prompts.len(), 1, "Enter sends once (busy → queued)");
                    assert_eq!(&h.app.queued_prompts[0].text, &trimmed, "sent content is exactly the draft (trimmed), no inserted newline");
                    assert!(!h.app.queued_prompts[0].text.ends_with('\n'), "no trailing newline from TextEdit");
                    assert_eq!(h.app.composer_text, "", "composer clears after sending");
                    assert!(!h.app.awaiting_turn_start, "queued send does not latch awaiting_turn_start");
                }
                h.step(vec![]);
                h.step(vec![]);
                assert_eq!(h.app.queued_prompts.len(), usize::from(!trimmed.is_empty()), "idle frames never resend");
            }
            1 => {
                // Shift+Enter grows the draft with a newline and does not send.
                press_enter(&mut h, Modifiers::SHIFT);
                assert!(h.app.queued_prompts.is_empty(), "Shift+Enter must not send");
                assert_eq!(&h.app.composer_text, &format!("{draft}\n"), "Shift+Enter inserts a newline into the draft");
                press_enter(&mut h, Modifiers::NONE);
                if trimmed.is_empty() {
                    assert!(h.app.queued_prompts.is_empty(), "only whitespace → no send");
                    assert_eq!(&h.app.composer_text, &format!("{draft}\n"));
                } else {
                    assert_eq!(h.app.queued_prompts.len(), 1);
                    assert_eq!(&h.app.queued_prompts[0].text, &trimmed, "multiline draft trimmed of the trailing newline");
                    assert_eq!(h.app.composer_text, "", "composer cleared after the send");
                }
            }
            _ => {
                // Commit + Enter in the same frame: Enter is consumed without sending; the
                // next Enter sends the committed content exactly once.
                h.step(vec![Event::Ime(egui::ImeEvent::Commit(ime_word.clone())), Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
                assert!(h.app.queued_prompts.is_empty(), "commit+Enter in one frame must not send prematurely");
                h.step(vec![]);
                let composed = h.app.composer_text.clone();
                press_enter(&mut h, Modifiers::NONE);
                let ct = composed.trim().to_string();
                if ct.is_empty() {
                    assert!(h.app.queued_prompts.is_empty());
                    assert_eq!(h.app.composer_text, composed);
                } else {
                    assert_eq!(h.app.queued_prompts.len(), 1);
                    assert_eq!(&h.app.queued_prompts[0].text, &ct, "Enter sends the committed content");
                    assert_eq!(h.app.composer_text, "");
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ui_cfg())]

    /// BUG-095: while an IME preedit (composition) is active, Enter neither sends the draft
    /// nor leaves a partial composition as a message; once the composition commits, the
    /// next Enter sends exactly the committed composer text once.
    #[test]
    fn prop_bug_095_ime_preedit_enter_never_sends(ime_word in "[a-z]{1,8}", tail in "[a-z]{1,6}") {
        let tmp = TempDir::new("ime");
        let mut h = Headless::new(&tmp);
        composer_setup(&mut h, "");
        // Start composition.
        h.step(vec![Event::Ime(egui::ImeEvent::Preedit(ime_word.clone()))]);
        assert!(h.app.queued_prompts.is_empty(), "starting a preedit does not send");
        assert!(h.app.composer_ime_active, "preedit marks the composer as composing");
        // Enter while composing: not intercepted by the app, never sends.
        h.step(vec![Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        h.step(vec![]);
        assert!(h.app.queued_prompts.is_empty(), "Enter during IME preedit must not send a message");
        assert!(h.app.composer_ime_active, "still composing");
        // End composition with an empty preedit.
        h.step(vec![Event::Ime(egui::ImeEvent::Preedit(String::new()))]);
        assert!(!h.app.composer_ime_active, "empty preedit ends composition");
        assert!(h.app.queued_prompts.is_empty());
        // Commit and type a tail: still no send.
        h.step(vec![Event::Ime(egui::ImeEvent::Commit(ime_word.clone()))]);
        h.step(vec![Event::Text(tail.clone())]);
        assert!(h.app.queued_prompts.is_empty(), "typing/committing never sends without Enter");
        let composed = h.app.composer_text.clone();
        assert!(!composed.is_empty(), "composer contains the committed/typed text: {composed:?}");
        // A real Enter now sends exactly the composed text once.
        press_enter(&mut h, Modifiers::NONE);
        let expected = composed.trim().to_string();
        assert_eq!(h.app.queued_prompts.len(), 1, "Enter after composition sends once");
        assert_eq!(&h.app.queued_prompts[0].text, &expected);
        assert_eq!(h.app.composer_text, "");
    }
}
