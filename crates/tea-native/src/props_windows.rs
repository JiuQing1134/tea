//! Headless property tests for overlay windows: session menu opened_at (BUG-104), window
//! area-id / layer-id consistency (BUG-106), and the Middle-window z-order with fail-closed
//! approval + click/entry-point raising (BUG-085).

use eframe::egui::{self, pos2, vec2, Event, Modifiers, Order, PointerButton, Pos2, RawInput, Rect};
use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app::{ActivityTab, BranchDraft, CloseConfirm, CloseIntent, Dialog, ItemDraft, NativeApp, PromptDraft, SessionMenu};
use crate::state::ApprovalRequest;
use crate::ui::overlays::{main_window_layer_id, raise_window, window_layer_id, window_order};
use crate::ui::revert_confirm::{AtStake, RevertConfirm};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 6, max_shrink_iters: 256, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("tea_native_windows_props_{tag}_{}_{}_{}", std::process::id(), nanos, n));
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
        let mut app = NativeApp::with_ctx_test(&ctx, cfg);
        app.sidebar_open = false;
        let mut h = Self { ctx, app, time: 0.0, screen: Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)) };
        h.step(vec![]);
        h.step(vec![]);
        h
    }
    fn step_extra(&mut self, events: Vec<Event>, extra: f64, pre: impl FnOnce(&egui::Context, &mut NativeApp)) -> f64 {
        self.time += 1.0 / 60.0 + extra;
        let t = self.time;
        let input = RawInput { screen_rect: Some(self.screen), time: Some(t), events, ..Default::default() };
        let app = &mut self.app;
        let mut pre = Some(pre);
        let _ = self.ctx.run(input, |ctx| {
            if let Some(f) = pre.take() {
                f(ctx, app);
            }
            crate::ui::draw(app, ctx);
        });
        t
    }
    fn step(&mut self, events: Vec<Event>) {
        let _ = self.step_extra(events, 0.0, |_, _| {});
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

fn approval_req() -> ApprovalRequest {
    ApprovalRequest {
        id: "apr".into(),
        call_id: "c".into(),
        tool: "shell".into(),
        action: "run".into(),
        resource: "ls".into(),
        reason: String::new(),
        preview: String::new(),
        rememberable: false,
        persistable: false,
        task_id: None,
        risk: None,
        diff: None,
    }
}

// =====================================================================
// BUG-104: session menu survives its opening click, closes on later outside click
// =====================================================================

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-104: the session "…" menu records `opened_at`; the outside-click handler must
    /// not dismiss it on the frame it opened. For any menu position and a click at an
    /// outside point: when `opened_at` equals the click frame's time the menu stays open
    /// (the opening click is not an outside click), while a click on a later frame
    /// (opened_at strictly earlier) closes it; a click inside the menu keeps it open even
    /// when it was not opened on this frame.
    #[test]
    fn prop_bug_104_session_menu_survives_open_frame_and_closes_later(
        menu_x in 300.0f32..=1000.0,
        menu_y in 60.0f32..=500.0,
        delta in prop::sample::select(vec![0.0f64, 1.0 / 60.0, 0.25]),
        click_inside in any::<bool>(),
    ) {
        let tmp = TempDir::new("session_menu");
        let mut h = Headless::new(&tmp);
        let px = menu_x.clamp(8.0, h.screen.right() - 200.0);
        let py = menu_y.clamp(44.0, h.screen.bottom() - 150.0);
        let outside = pos2(if px + 240.0 <= 1270.0 { px + 240.0 } else { px - 240.0 }, 50.0);
        // Top frame-margin strip: inside the menu's outer rect, above the first row button.
        let p = if click_inside { pos2(px + 90.0, py + 2.5) } else { outside };

        // Move, then press with the menu already open (so its rect is laid out before the
        // click frame, exactly like a menu opened on an earlier frame), then release the
        // click. opened_at is chosen so that on the release frame it equals
        // frame_time - delta (delta=0 means "opened on this click frame").
        h.step(vec![Event::PointerMoved(p)]);
        let release_time = h.time + 2.0 / 60.0;
        let opened_at = release_time - delta;
        let _ = h.step_extra(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }], 0.0, |_, app| {
            app.session_menu = Some(SessionMenu { id: "ses_1".into(), last_seq: 1, x: menu_x, y: menu_y, opened_at });
        });
        let _ = h.step_extra(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }], 0.0, |_, _| {});
        h.step(vec![]);
        let still_open = h.app.session_menu.is_some();
        if click_inside {
            assert!(still_open, "a click inside the menu never closes it (p={p:?}, menu at {px},{py})");
        } else {
            let opened_now = delta.abs() < 1e-6;
            assert_eq!(still_open, opened_now, "outside click: menu survives iff it was opened on this very frame (delta={delta}, p={p:?}, menu at {px},{py})");
        }
    }
}

// =====================================================================
// BUG-106: every drawn window's Area id matches window_layer_id
// =====================================================================

const WINDOW_KINDS: usize = 11;

fn open_window_kind(h: &mut Headless, kind: usize) -> &'static str {
    match kind % WINDOW_KINDS {
        0 => {
            h.app.delete_session_confirm = Some("ses_x".into());
            "delete-session-confirm"
        }
        1 => {
            let item = serde_json::json!({"name": "demo", "description": "detail"});
            h.step_extra(vec![], 0.0, |ctx, app| app.open_catalog_detail(ctx, item, true));
            "catalog-detail"
        }
        2 => {
            h.app.task_diff = Some(("task-1".into(), "diff --git a/x b/x\n".into()));
            "task-diff"
        }
        3 => {
            h.app.task_steer = Some(("task-1".into(), String::new()));
            "task-steer"
        }
        4 => {
            h.app.item_modal = Some(ItemDraft { editing_id: None, title: "t".into(), goal: String::new(), brief: String::new(), project: String::new() });
            "item"
        }
        5 => {
            h.app.prompt_draft = Some(PromptDraft { index: None, title: "t".into(), text: String::new() });
            "prompt"
        }
        6 => {
            h.app.branch_dialog = Some(BranchDraft { session: "ses_x".into(), mode: "fork".into(), seq: "1".into() });
            "branch"
        }
        7 => {
            h.app.dialog = Some(Dialog::Problems);
            h.app.dialog_tab = ActivityTab::Problems;
            "dialog-problems"
        }
        8 => {
            h.app.settings_open = true;
            "settings"
        }
        9 => {
            h.app.revert_confirm = Some(RevertConfirm { path: "x.txt".into(), at_stake: AtStake::OtherChanges });
            "revert-confirm"
        }
        _ => {
            h.app.close_confirm = Some(CloseConfirm { intent: CloseIntent::App, paths: vec!["x.txt".into()] });
            "close-confirm"
        }
    }
}

/// BUG-106: for every floating window kind, the layer egui records at the window's own
/// centre is exactly `window_layer_id(window_id)` — i.e. the Area id used when drawing
/// the window is consistent with the id table used for raise/rect bookkeeping (the old
/// `delete-session-confirm` mismatch drew a different Area id than `window_layer_id`).
#[test]
fn prop_bug_106_drawn_window_area_ids_match_window_layer_ids() {
    for kind in 0..WINDOW_KINDS {
        let tmp = TempDir::new("window_ids");
        let mut h = Headless::new(&tmp);
        let id = open_window_kind(&mut h, kind);
        h.step(vec![]);
        h.step(vec![]);
        let rect = h
            .app
            .window_rects
            .get(id)
            .copied()
            .unwrap_or_else(|| panic!("window `{id}` rect was not recorded (have {:?})", h.app.window_rects.keys().collect::<Vec<_>>()));
        assert!(rect.width() > 20.0 && rect.height() > 20.0, "{id}: window rect too small: {rect:?}");
        let layer = window_layer_id(id);
        // T8: blocking confirmations live in the top-most Order::Foreground stack;
        // every other floating window stays in the reorderable Order::Middle stack.
        assert_eq!(layer.order, window_order(id), "{id}: layer order must match window_order");
        assert_eq!(layer.order, expected_order(id), "{id}: blocking confirmations are Foreground, other windows Middle");
        if layer.order == Order::Middle {
            assert_ne!(layer.id, main_window_layer_id().id, "{id}: must not share the main window's layer");
        }
        assert_eq!(h.ctx.layer_id_at(rect.center()), Some(layer), "{id}: layer at window centre {rect:?}");
    }
}

// =====================================================================
// BUG-085: z-order: Middle windows, Foreground menus, Tooltip toasts, approval on top
// =====================================================================

fn window_ids() -> Vec<&'static str> {
    vec![
        "settings",
        "branch",
        "task-diff",
        "task-steer",
        "close-confirm",
        "delete-session-confirm",
        "revert-confirm",
        "item",
        "catalog-detail",
        "prompt",
        "approval",
        "question",
        "consent",
        "dialog-problems",
        "dialog-trust",
        "dialog-sources",
    ]
}

/// T8 explicit overlay stack: these blocking confirmations/modal prompts sit in the
/// top-most `Order::Foreground` stack; everything else is a reorderable `Order::Middle`
/// window next to the main surface.
fn expected_order(id: &str) -> Order {
    if matches!(id, "approval" | "question" | "consent" | "delete-session-confirm" | "revert-confirm" | "close-confirm") {
        Order::Foreground
    } else {
        Order::Middle
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-085: T8 explicit overlay stack — non-blocking floating windows and the main
    /// surface live in Order::Middle, blocking prompts/confirmations in Order::Foreground
    /// (above menus/palette), toasts in Order::Tooltip; dialog-* windows share the single
    /// tea-dialog area; the approval card / backdrop have distinct Foreground layers.
    /// (Old pre-T8 contract: every window in Middle.) is a total order with consistent ids: every floating
    /// window and the main surface live in Order::Middle; menu/dropdown layers are
    /// Foreground (above Middle); toasts are Tooltip (above Foreground); dialog-* windows
    /// share the single tea-dialog area; the approval card / backdrop have distinct
    /// Middle layers from every normal window; dropdown/dialog window ids never collide
    /// with the main window layer.
    #[test]
    fn prop_bug_085_layer_table_orders_middle_foreground_tooltip(idx in 0usize..window_ids().len(), idx2 in 0usize..window_ids().len()) {
        let ids = window_ids();
        let a = ids[idx % ids.len()];
        let b = ids[idx2 % ids.len()];
        let la = window_layer_id(a);
        let lb = window_layer_id(b);
        assert_eq!(la.order, expected_order(a), "{a}");
        assert_eq!(lb.order, expected_order(b), "{b}");
        assert_eq!(main_window_layer_id(), egui::LayerId::new(Order::Middle, egui::Id::new("main-window")));
        assert_eq!(main_window_layer_id().order, Order::Middle);
        if a == b {
            assert_eq!(la, lb);
        } else if a.starts_with("dialog-") && b.starts_with("dialog-") {
            assert_eq!(la.id, egui::Id::new("tea-dialog"), "all small dialogs share one area id");
        } else {
            assert_ne!(la.id, lb.id, "distinct windows {a} / {b} must have distinct layers");
            assert_ne!(la.id, main_window_layer_id().id);
        }
        assert_ne!(la.id, egui::Id::new("approval-backdrop"), "window layer must not collide with the approval backdrop");
        if a != "approval" {
            assert_ne!(la.id, egui::Id::new("approval-modal"), "only the approval window uses the approval-modal layer");
        }
        // Ordering constants documented by the fix: Middle < Foreground < Tooltip.
        assert!(Order::Middle < Order::Foreground && Order::Foreground < Order::Tooltip, "egui layer order must keep Middle < Foreground < Tooltip");
    }
}

/// BUG-085: floating windows and the main surface are reorderable Middle areas:
/// `raise_window` puts a floater above the other floaters at their overlap; clicking a
/// floater's visible area raises it to the front; a pending approval request is
/// fail-closed on top of every normal window (its card and full-screen backdrop cover
/// the floaters), and closing the approval restores the previous floating order.
#[test]
fn prop_bug_085_floating_windows_raise_and_approval_stays_on_top() {
    for click_to_raise in [false, true] {
        for reverse in [false, true] {
            let tmp = TempDir::new("zorder");
            let mut h = Headless::new(&tmp);
            h.app.floating_positions.insert("catalog-detail".into(), pos2(120.0, 80.0));
            h.app.floating_positions.insert("item".into(), pos2(620.0, 120.0));
            let item = serde_json::json!({"name": "demo"});
            h.step_extra(vec![], 0.0, |ctx, app| app.open_catalog_detail(ctx, item, true));
            h.app.item_modal = Some(ItemDraft { editing_id: None, title: "t".into(), goal: String::new(), brief: String::new(), project: String::new() });
            h.step(vec![]);
            h.step(vec![]);
            let c = h.app.window_rects.get("catalog-detail").copied().expect("catalog rect");
            let d = h.app.window_rects.get("item").copied().expect("item rect");
            let inter = c.intersect(d);
            assert!(inter.width() > 10.0 && inter.height() > 10.0, "windows must overlap: catalog {c:?}, item {d:?}");
            let common = inter.center();
            let unique_d = pos2(d.center().x.max(c.right() + 15.0).min(d.right() - 8.0), d.center().y);
            assert!(d.contains(unique_d) && !c.contains(unique_d), "unique item point {unique_d:?} inside {d:?} outside {c:?}");

            let first = if reverse { "item" } else { "catalog-detail" };
            let second = if reverse { "catalog-detail" } else { "item" };
            // Entry-point raise: the target comes to the front at the windows' overlap.
            h.step_extra(vec![], 0.0, |ctx, _| raise_window(ctx, first));
            h.step(vec![]);
            assert_eq!(h.ctx.layer_id_at(common), Some(window_layer_id(first)), "raise_window({first}) must put {first} on top");
            h.step_extra(vec![], 0.0, |ctx, _| raise_window(ctx, second));
            h.step(vec![]);
            assert_eq!(h.ctx.layer_id_at(common), Some(window_layer_id(second)), "raise_window({second}) must put {second} on top");

            if click_to_raise {
                // Catalog on top; then a click on the delete window's visible area raises delete.
                h.step_extra(vec![], 0.0, |ctx, _| raise_window(ctx, "catalog-detail"));
                h.step(vec![]);
                assert_eq!(h.ctx.layer_id_at(common), Some(window_layer_id("catalog-detail")));
                h.click(unique_d);
                h.step(vec![]);
                assert_eq!(h.ctx.layer_id_at(common), Some(window_layer_id("item")), "egui Middle areas raise the clicked floating window above the others");
            }
            let top_floater = if click_to_raise { "item" } else { second };

            // Approval is fail-closed: its backdrop + card sit on top of every Middle window.
            h.app.state.pending_approvals.push(approval_req());
            h.step(vec![]);
            h.step(vec![]);
            let approval_rect = h.app.window_rects.get("approval").copied().expect("approval card rect recorded");
            assert_eq!(h.ctx.layer_id_at(approval_rect.center()), Some(window_layer_id("approval")), "approval card above its backdrop");
            let backdrop = egui::LayerId::new(Order::Foreground, egui::Id::new("approval-backdrop"));
            assert_eq!(h.ctx.layer_id_at(pos2(3.0, 797.0)), Some(backdrop), "approval backdrop covers the screen corner above main/floaters");
            assert_eq!(h.ctx.layer_id_at(pos2(640.0, 60.0)), Some(backdrop), "approval backdrop covers the upper main area");
            let at_common = h.ctx.layer_id_at(common);
            assert_ne!(at_common, Some(window_layer_id("catalog-detail")), "no floater draws above the approval gate");
            assert_ne!(at_common, Some(window_layer_id("item")));
            assert_ne!(at_common, Some(main_window_layer_id()), "main window is below the approval gate");
            assert!(at_common == Some(window_layer_id("approval")) || at_common == Some(backdrop), "overlap lies on approval/backdrop, got {at_common:?}");

            // Closing the approval restores the floating-window stack.
            h.app.state.pending_approvals.clear();
            h.step(vec![]);
            h.step(vec![]);
            assert_eq!(h.ctx.layer_id_at(common), Some(window_layer_id(top_floater)), "after approval closes the previous top floater is visible again");
        }
    }
}
