//! Property tests for UI-layer pure helpers and headless frame geometry:
//! * BUG-101 keyboard shortcuts: exact modifier matching (Shift variants independent).
//! * BUG-102 sidebar sash drag state machine: hysteresis thresholds, no jitter, reopen.
//! * BUG-103 per-viewport label selection state isolation across child viewport passes.
//! * BUG-086 window-edge hit-test: the top band never starts a north resize.
//! * BUG-083 splitters (sidebar sash, sidebar-chat sash, composer boundary) follow the
//!   pointer in the same frame while dragging and request continuous repaints.

use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, ViewportId};
use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 48, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn ui_cfg() -> ProptestConfig {
    ProptestConfig { cases: 8, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

// ------------------------------------------------------------------ BUG-101 shortcuts

fn press_ev(key: Key, modifiers: Modifiers) -> Event {
    Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
}

/// Field names of `Hotkeys` in a fixed order (the same order the struct tests use).
const HOTKEY_FIELDS: [&str; 22] = [
    "quick_open",
    "command_palette",
    "quick_symbol",
    "find_in_files",
    "problems",
    "save",
    "new_chat",
    "close_tab",
    "next_tab",
    "prev_tab",
    "toggle_sidebar",
    "open_files",
    "external_terminal",
    "settings",
    "build",
    "run",
    "dbg_continue",
    "dbg_stop",
    "dbg_next",
    "dbg_step_in",
    "dbg_step_out",
    "escape",
];

fn field_of(h: &Hotkeys, name: &str) -> bool {
    match name {
        "quick_open" => h.quick_open,
        "command_palette" => h.command_palette,
        "quick_symbol" => h.quick_symbol,
        "find_in_files" => h.find_in_files,
        "problems" => h.problems,
        "save" => h.save,
        "new_chat" => h.new_chat,
        "close_tab" => h.close_tab,
        "next_tab" => h.next_tab,
        "prev_tab" => h.prev_tab,
        "toggle_sidebar" => h.toggle_sidebar,
        "open_files" => h.open_files,
        "external_terminal" => h.external_terminal,
        "settings" => h.settings,
        "build" => h.build,
        "run" => h.run,
        "dbg_continue" => h.dbg_continue,
        "dbg_stop" => h.dbg_stop,
        "dbg_next" => h.dbg_next,
        "dbg_step_in" => h.dbg_step_in,
        "dbg_step_out" => h.dbg_step_out,
        "escape" => h.escape,
        other => panic!("unknown Hotkeys field {other}"),
    }
}

/// The documented global-shortcut table (docs on `handle_shortcuts` / `take_hotkeys`):
/// (Key, exact modifiers, action field). Multiple rows may name the same field (aliases).
fn binding_table() -> Vec<(Key, Modifiers, &'static str)> {
    let cmd = Modifiers::COMMAND;
    let shift = Modifiers::SHIFT;
    let alt = Modifiers::ALT;
    let cmd_shift = Modifiers::COMMAND.plus(Modifiers::SHIFT);
    let cmd_alt = Modifiers::COMMAND.plus(Modifiers::ALT);
    vec![
        (Key::P, cmd, "quick_open"),
        (Key::P, cmd_shift, "command_palette"),
        (Key::O, cmd_shift, "quick_symbol"),
        (Key::F, cmd_shift, "find_in_files"),
        (Key::M, cmd_shift, "problems"),
        (Key::S, cmd, "save"),
        (Key::N, cmd, "new_chat"),
        (Key::W, cmd, "close_tab"),
        (Key::Tab, cmd, "next_tab"),
        (Key::Tab, Modifiers::CTRL, "next_tab"),
        (Key::Tab, cmd_shift, "prev_tab"),
        (Key::Tab, Modifiers::CTRL.plus(Modifiers::SHIFT), "prev_tab"),
        (Key::B, cmd, "toggle_sidebar"),
        (Key::E, cmd_shift, "open_files"),
        (Key::Num1, alt, "open_files"),
        (Key::Backtick, cmd, "external_terminal"),
        (Key::F12, alt, "external_terminal"),
        (Key::Comma, cmd, "settings"),
        (Key::S, cmd_alt, "settings"),
        (Key::B, cmd_shift, "build"),
        (Key::F9, cmd, "build"),
        (Key::F10, shift, "run"),
        (Key::F5, Modifiers::NONE, "dbg_continue"),
        (Key::F9, Modifiers::NONE, "dbg_continue"),
        (Key::F5, shift, "dbg_stop"),
        (Key::F2, cmd, "dbg_stop"),
        (Key::F10, Modifiers::NONE, "dbg_next"),
        (Key::F8, Modifiers::NONE, "dbg_next"),
        (Key::F11, Modifiers::NONE, "dbg_step_in"),
        (Key::F7, Modifiers::NONE, "dbg_step_in"),
        (Key::F11, shift, "dbg_step_out"),
        (Key::F8, shift, "dbg_step_out"),
        (Key::Escape, Modifiers::NONE, "escape"),
    ]
}

fn spec_fields(key: Key, mods: Modifiers, escape_allowed: bool) -> Vec<&'static str> {
    let table = binding_table();
    HOTKEY_FIELDS
        .iter()
        .copied()
        .filter(|field| {
            if *field == "escape" && !escape_allowed {
                return false;
            }
            table.iter().any(|(k, m, f)| *f == *field && *k == key && mods.matches_exact(*m))
        })
        .collect()
}

fn pressed_fields(h: &Hotkeys) -> Vec<&'static str> {
    HOTKEY_FIELDS.iter().copied().filter(|f| field_of(h, f)).collect()
}

const KEYS: &[Key] = &[
    Key::P,
    Key::O,
    Key::F,
    Key::M,
    Key::S,
    Key::N,
    Key::W,
    Key::Tab,
    Key::B,
    Key::E,
    Key::Num1,
    Key::Num2,
    Key::Backtick,
    Key::F12,
    Key::Comma,
    Key::F9,
    Key::F10,
    Key::F5,
    Key::F2,
    Key::F8,
    Key::F11,
    Key::F7,
    Key::Escape,
    Key::Z,
    Key::C,
    Key::V,
    Key::X,
    Key::A,
    Key::D,
    Key::H,
    Key::G,
    Key::Slash,
    Key::Enter,
    Key::F6,
    Key::F1,
    Key::Space,
    Key::K,
    Key::Y,
    Key::ArrowUp,
    Key::ArrowLeft,
];

/// Modifier shapes seen from egui-winit on different platforms: plain, Command-only
/// (headless / macOS Cmd), Ctrl-only (physical Ctrl) and backend shape (Ctrl sets both
/// `ctrl` and `command`), each combined with arbitrary Shift/Alt bits.
fn gen_modifiers() -> impl Strategy<Value = Modifiers> {
    (any::<bool>(), any::<bool>(), any::<bool>(), 0u8..=3).prop_map(|(shift, alt, cmd_wanted, shape)| {
        let (ctrl, command) = match shape {
            0 => (false, false),
            1 => (false, cmd_wanted),
            2 => (cmd_wanted, false),
            _ => (cmd_wanted, cmd_wanted),
        };
        Modifiers { alt, ctrl, shift, mac_cmd: false, command }
    })
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-101: for every generated key and modifier combination, `take_hotkeys` triggers
    /// exactly the documented actions whose binding matches the key with *exact*
    /// modifiers (no superset matches such as Shift+F5 -> F5 or Ctrl+Shift+B -> Ctrl+B),
    /// consumes the event iff a binding matched, and leaves unbound keys untouched.
    #[test]
    fn prop_bug_101_take_hotkeys_matches_documented_bindings_modifier_exactly(
        key in prop::sample::select(KEYS.to_vec()),
        mods in gen_modifiers(),
        escape_allowed in any::<bool>(),
    ) {
        let mut events = vec![press_ev(key, mods)];
        let h = take_hotkeys(&mut events, escape_allowed);
        let expected = spec_fields(key, mods, escape_allowed);
        assert_eq!(pressed_fields(&h), expected.clone(), "key={key:?} mods={mods:?} escape_allowed={escape_allowed}");
        if expected.is_empty() {
            assert_eq!(events.len(), 1, "an unbound shortcut must not consume the event");
        } else {
            assert!(events.is_empty(), "a matched shortcut consumes its key event");
        }
        // Escape is the only binding gated by `escape_allowed`.
        if !escape_allowed {
            assert!(!h.escape);
        }
    }

    /// BUG-101: the documented binding table itself has no ambiguous entry: no two
    /// different actions share the same (key, modifiers) pair, and adding Shift (or Alt)
    /// to any Ctrl/Command binding never reaches a different action unless that is its own
    /// documented binding.
    #[test]
    fn prop_bug_101_binding_table_has_no_duplicate_or_shift_collision(
        idx in prop::sample::select((0..binding_table().len()).collect::<Vec<_>>()),
    ) {
        let table = binding_table();
        let (key, mods, field) = table[idx];
        // Unique (key, matches-exact class) across distinct fields.
        for (i, (k2, m2, f2)) in table.iter().enumerate() {
            if i == idx {
                continue;
            }
            let same_match = *k2 == key && mods.matches_exact(*m2) && m2.matches_exact(mods);
            assert!(!(same_match && *f2 != field), "ambiguous binding {key:?} {mods:?} -> {field} vs {f2}");
        }
        // A Shift-augmented variant is only reachable through an explicit Shift binding.
        let shifted = mods.plus(Modifiers::SHIFT);
        if !mods.shift {
            let mut ev = vec![press_ev(key, shifted)];
            let h = take_hotkeys(&mut ev, true);
            for f in pressed_fields(&h) {
                assert!(table.iter().any(|(k, m, ff)| *ff == f && *k == key && m.shift && shifted.matches_exact(*m)), "shifted {key:?} {shifted:?} unexpectedly fired {f}");
            }
        }
        // Base binding fires its own action.
        let mut ev = vec![press_ev(key, mods)];
        let h = take_hotkeys(&mut ev, true);
        assert!(pressed_fields(&h).contains(&field), "documented binding {key:?} {mods:?} must fire {field}");
    }

    /// BUG-101: Alt+1 drops the companion `Text` events Windows emits for the hotkey,
    /// while other non-text events survive; any other modifier shape leaves Text intact.
    #[test]
    fn prop_bug_101_alt_1_drops_only_companion_text_events(
        alt in any::<bool>(),
        shift in any::<bool>(),
        text in "[A-Za-z0-9!]{0,8}",
    ) {
        let mods = if alt { Modifiers { alt: true, shift, ..Default::default() } } else { Modifiers { alt: false, ctrl: true, shift, command: true, ..Default::default() } };
        let mut events = vec![press_ev(Key::Num1, mods), Event::Text(text.clone()), Event::Paste("keep-me".to_string()), Event::Text("1".to_string())];
        let h = take_hotkeys(&mut events, true);
        if alt && !shift {
            assert!(h.open_files, "Alt+1 opens the Files view");
            assert!(events.iter().all(|e| !matches!(e, Event::Text(_))), "companion Text events are dropped: {events:?}");
            assert_eq!(events.len(), 1, "only the Paste event survives");
            assert!(matches!(&events[0], Event::Paste(t) if t == "keep-me"));
        } else {
            assert!(!h.open_files, "Alt+Shift+1 / Ctrl+...1 are not the Files shortcut");
            assert_eq!(events.iter().filter(|e| matches!(e, Event::Text(_))).count(), 2, "Text events are untouched");
            assert_eq!(events.len(), 4);
        }
    }
}

// ------------------------------------------------------------------ BUG-102 sash state machine

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-102: the sidebar sash drag state machine follows one threshold chosen at press
    /// time: an open-sidebar drag collapses below 120 px and re-opens at the minimum width
    /// once the pointer crosses back, a collapsed-sidebar drag only opens past 24 px, widths
    /// stay clamped to [min, max], collapse preserves the last width, the pointer band
    /// [24, 120) never oscillates, and a resting pointer reproduces the same state.
    #[test]
    fn prop_bug_102_sash_drag_state_hysteresis_clamp_and_fixed_point(
        started_open in any::<bool>(),
        press_dx in prop_oneof![Just(None), (-40.0f32..800.0).prop_map(Some)],
        fallback_open in any::<bool>(),
        width in 0.0f32..=1200.0,
        intended in -200.0f32..=2000.0,
        min_w in 20.0f32..=320.0,
        max_w in 20.0f32..=1600.0,
    ) {
        // Press-origin threshold selection.
        let started = sash_drag_started_open(press_dx, fallback_open);
        match press_dx {
            Some(dx) => assert_eq!(started, dx >= SIDE_OPEN_ORIGIN_AT),
            None => assert_eq!(started, fallback_open),
        }

        let eff_max = max_w.max(min_w);
        let (open, w) = sash_drag_state(started_open, width, intended, min_w, max_w);
        let want_open = if started_open { intended >= SIDE_COLLAPSE_AT } else { intended > SIDE_OPEN_DRAG_AT };
        assert_eq!(open, want_open, "started_open={started_open} intended={intended}");
        if open {
            assert!((w - intended.clamp(min_w, eff_max)).abs() <= 1e-4, "open width tracks pointer clamped: intended={intended} w={w} bounds=[{min_w},{eff_max}]");
            assert!(w >= min_w - 1e-4 && w <= eff_max + 1e-4);
        } else {
            assert_eq!(w, width, "collapsing keeps the last valid width");
        }
        // Resting pointer: applying the same intended position again is a fixed point.
        let (open2, w2) = sash_drag_state(started_open, w, intended, min_w, max_w);
        assert_eq!((open2, w2), (open, w));
        // Re-opening after a collapse in the same drag happens at the clamped width (>= min).
        if started_open && !open {
            let reopened = sash_drag_state(true, w, SIDE_COLLAPSE_AT + 1.0, min_w, max_w);
            assert!(reopened.0, "crossing back above the collapse threshold re-opens the sidebar");
            assert!((reopened.1 - (SIDE_COLLAPSE_AT + 1.0).clamp(min_w, eff_max)).abs() <= 1e-4);
        }
    }

    /// BUG-102: monotone pointer paths cross the hysteresis threshold at most once (no
    /// oscillation), and within the band [SIDE_OPEN_DRAG_AT, SIDE_COLLAPSE_AT) the state
    /// depends only on where the drag started, not on the instantaneous width.
    #[test]
    fn prop_bug_102_monotone_drag_crosses_threshold_at_most_once(
        started_open in any::<bool>(),
        start in -100.0f32..=1600.0,
        steps in prop::collection::vec(0.0f32..=60.0, 1..=24),
        increasing in any::<bool>(),
        min_w in 60.0f32..=260.0,
        max_w_extra in 0.0f32..=500.0,
    ) {
        let max_w = min_w + max_w_extra;
        let mut x = start;
        let mut prev_open = sash_drag_state(started_open, 240.0, x, min_w, max_w).0;
        let mut transitions = 0usize;
        for step in steps {
            x += if increasing { step } else { -step };
            let (open, w) = sash_drag_state(started_open, 240.0, x, min_w, max_w);
            assert!(w >= min_w.min(240.0) - 1e-4);
            if open != prev_open {
                transitions += 1;
                assert!(transitions <= 1, "monotone pointer path must cross the threshold once, saw another flip at x={x}");
                prev_open = open;
            }
        }
        // Hysteresis band: no width- or history-dependent oscillation.
        for intended in [SIDE_OPEN_DRAG_AT + 0.01, 60.0, 100.0, SIDE_COLLAPSE_AT - 0.01] {
            let (open_open_drag, _) = sash_drag_state(true, 240.0, intended, SIDE_MIN_W, 900.0);
            let (open_closed_drag, _) = sash_drag_state(false, 240.0, intended, SIDE_MIN_W, 900.0);
            assert!(!open_open_drag, "an open-origin drag is collapsed inside the band (intended={intended})");
            assert!(open_closed_drag, "a closed-origin drag is open inside the band (intended={intended})");
            for _ in 0..3 {
                let a = sash_drag_state(true, 240.0, intended, SIDE_MIN_W, 900.0);
                let b = sash_drag_state(true, a.1, intended, SIDE_MIN_W, 900.0);
                assert_eq!(a, b, "resting in the band must not flicker");
            }
        }
    }
}

// ------------------------------------------------------------------ BUG-103 viewport label selection

fn sel_root_frame(ctx: &egui::Context, time: f64, events: Vec<Event>) {
    let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 200.0));
    let input = RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
    let _ = ctx.run(input, |ctx| {
        egui::Area::new(egui::Id::new("props-select-test")).fixed_pos(egui::pos2(20.0, 20.0)).show(ctx, |ui| {
            ui.add(egui::Label::new("hello selectable world").selectable(true));
        });
    });
}

fn establish_root_selection(ctx: &egui::Context) {
    sel_root_frame(ctx, 0.0, vec![]);
    sel_root_frame(ctx, 0.1, vec![Event::PointerMoved(egui::pos2(24.0, 29.0))]);
    sel_root_frame(
        ctx,
        0.2,
        vec![Event::PointerButton { pos: egui::pos2(24.0, 29.0), button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }],
    );
    sel_root_frame(ctx, 0.3, vec![Event::PointerMoved(egui::pos2(140.0, 29.0))]);
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-103: a child viewport pass (settings/debug OS window) must never clear or alter
    /// the main viewport's in-progress label selection. Over generated sequences of child
    /// passes (each optionally clearing its own state), the root selection state is
    /// identical before and after every pass, every child pass starts with an empty
    /// selection state of its own, and the plugin lock is not held while the callback runs.
    #[test]
    fn prop_bug_103_child_viewport_passes_preserve_root_label_selection(
        root_selected in any::<bool>(),
        child_clear in prop::collection::vec(any::<bool>(), 1..=5),
        child_variant in 0u64..8,
    ) {
        use egui::text_selection::LabelSelectionState;
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        ctx.set_embed_viewports(false);
        if root_selected {
            establish_root_selection(&ctx);
        } else {
            sel_root_frame(&ctx, 0.0, vec![]);
            sel_root_frame(&ctx, 0.1, vec![]);
            sel_root_frame(&ctx, 0.2, vec![]);
        }
        let before = ctx.plugin::<LabelSelectionState>().lock().has_selection();
        assert_eq!(before, root_selected, "fixture selection state set up correctly");

        let child = egui::ViewportId::from_hash_of(("tea-props-child", child_variant));
        for clear in child_clear {
            let mut child_started_empty = false;
            with_viewport_label_selection(&ctx, child, || {
                // Would deadlock if the wrapper held the plugin lock across the callback.
                let plugin = ctx.plugin::<LabelSelectionState>();
                let mut guard = plugin.lock();
                child_started_empty = !guard.has_selection();
                if clear {
                    guard.clear_selection();
                }
            });
            assert!(child_started_empty, "every child viewport pass starts with its own empty selection state");
            assert_eq!(
                ctx.plugin::<LabelSelectionState>().lock().has_selection(),
                root_selected,
                "root selection state must be identical before and after the child pass"
            );
        }
        // A root pass after the child passes still sees the same state.
        sel_root_frame(&ctx, 0.4, vec![]);
        assert_eq!(ctx.plugin::<LabelSelectionState>().lock().has_selection(), root_selected);

        // Embedded-viewport fallback (headless): no swap happens; the closure sees the live
        // root state and the root state is preserved.
        ctx.set_embed_viewports(true);
        let child2 = egui::ViewportId::from_hash_of(("tea-props-child-embedded", child_variant));
        let mut saw_root = false;
        with_viewport_label_selection(&ctx, child2, || {
            saw_root = ctx.plugin::<LabelSelectionState>().lock().has_selection();
        });
        assert_eq!(saw_root, root_selected);
        assert_eq!(ctx.plugin::<LabelSelectionState>().lock().has_selection(), root_selected);
    }
}

// ------------------------------------------------------------------ BUG-086 edge resize hit-test

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-086: the window-edge hit-test keeps only left/right/bottom 5 px bands. No
    /// pointer position ever produces a north/north-west/north-east resize: the entire top
    /// band (excluding the 5 px corner columns) is free for the title-bar drag, corners map
    /// to West/East/SoouthWest/SouthEast, and points outside the screen map to None.
    #[test]
    fn prop_bug_086_edge_resize_never_north_and_matches_band_model(
        x0 in -60.0f32..=60.0,
        y0 in -60.0f32..=60.0,
        w in 10.0f32..=4000.0,
        h in 10.0f32..=3000.0,
        px in -90.0f32..=4100.0,
        py in -90.0f32..=3100.0,
    ) {
        let screen = Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x0 + w, y0 + h));
        let p = egui::pos2(px, py);
        let got = edge_resize_dir(p, screen);
        use egui::ResizeDirection as D;
        let expected = if !(px >= screen.left() && px <= screen.right() && py >= screen.top() && py <= screen.bottom()) {
            None
        } else {
            let l = px - screen.left() < 5.0;
            let r = screen.right() - px < 5.0;
            let b = screen.bottom() - py < 5.0;
            match (l, r, b) {
                (true, _, true) => Some(D::SouthWest),
                (_, true, true) => Some(D::SouthEast),
                (true, _, _) => Some(D::West),
                (_, true, _) => Some(D::East),
                (_, _, true) => Some(D::South),
                _ => None,
            }
        };
        assert_eq!(got, expected, "pointer {p:?} on screen {screen:?}");
        assert!(!matches!(got, Some(D::North | D::NorthWest | D::NorthEast)), "north resize must never be produced");
        // Entire top 5 px band (away from the side edges) belongs to the title bar drag.
        if py >= screen.top() && py - screen.top() < 5.0 && px - screen.left() >= 5.0 && screen.right() - px >= 5.0 {
            assert_eq!(got, None, "top band must stay free for StartDrag/double-click maximize");
        }
    }
}

// ------------------------------------------------------------------ BUG-083 headless splitter drags

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("tea_native_props_{tag}_{}_{}_{}", std::process::id(), nanos, n));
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

struct Harness {
    ctx: egui::Context,
    app: crate::app::NativeApp,
    time: f64,
    screen: Rect,
    repaint_delay: Duration,
}

impl Harness {
    fn new(cfg: &Path) -> Self {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let app = crate::app::NativeApp::with_ctx_test(&ctx, cfg.to_path_buf());
        let mut h = Self { ctx, app, time: 0.0, screen: Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 800.0)), repaint_delay: Duration::ZERO };
        h.step(vec![]);
        h.step(vec![]);
        h
    }
    fn step(&mut self, events: Vec<Event>) {
        self.time += 1.0 / 60.0;
        let input = RawInput { screen_rect: Some(self.screen), time: Some(self.time), events, ..Default::default() };
        let out = self.ctx.run(input, |ctx| crate::ui::draw(&mut self.app, ctx));
        self.repaint_delay = out.viewport_output.get(&ViewportId::ROOT).map(|v| v.repaint_delay).unwrap_or(Duration::ZERO);
    }
    fn press_at(&mut self, p: Pos2) {
        self.step(vec![Event::PointerMoved(p)]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
    }
    fn release_at(&mut self, p: Pos2) {
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
    }
}

proptest! {
    #![proptest_config(ui_cfg())]

    /// BUG-083 (composer boundary): dragging the message/composer handle updates the
    /// stored composer height from the absolute pointer position BEFORE layout, so after
    /// every pointer frame the height already equals clamped(panel_bottom - pointer_y)
    /// (zero-frame lag), the drag requests a repaint, and the release keeps the last height.
    #[test]
    fn prop_bug_083_composer_boundary_tracks_pointer_same_frame(ys in prop::collection::vec(60.0f32..=760.0, 1..=8)) {
        let tmp = TempDir::new("split_composer");
        let mut h = Harness::new(tmp.path());
        h.app.settings.composer_h = Some(300.0);
        h.step(vec![]);
        h.step(vec![]);
        let rect = h.app.chat_panel_rect.expect("chat panel rect is recorded");
        let max_h = ((rect.height() * 0.68).max(90.0)).min((rect.height() - 100.0).max(90.0));
        let initial_h = 300.0f32.min(max_h.max(90.0));
        let boundary_y = rect.bottom() - initial_h;
        let handle_x = rect.center().x;
        assert!(boundary_y > rect.top() + 40.0, "test fixture must leave room above the composer boundary");

        h.press_at(egui::pos2(handle_x, boundary_y));
        let mut ys = ys;
        if (ys[0] - boundary_y).abs() < 10.0 {
            ys[0] = if ys[0] >= boundary_y { boundary_y + 18.0 } else { boundary_y - 18.0 };
        }
        for y in ys {
            h.step(vec![Event::PointerMoved(egui::pos2(handle_x, y))]);
            let expected = (rect.bottom() - y).clamp(90.0, max_h.max(90.0));
            let got = h.app.settings.composer_h.expect("dragging stores a custom composer height");
            assert!((got - expected).abs() <= 0.75, "composer boundary lagged: pointer_y={y}, stored={got}, expected={expected}");
            assert!(h.repaint_delay.is_zero(), "an active splitter drag must request continuous repaints");
        }
    }

    /// BUG-083 (sidebar sash): dragging the sidebar/main sash updates sidebar_open and
    /// side_w from the absolute pointer x in the same frame (through the hysteresis state
    /// machine), requests repaint, and never lags behind the pointer by a frame.
    #[test]
    fn prop_bug_083_sidebar_sash_tracks_pointer_same_frame(offsets in prop::collection::vec(-220i32..=700, 1..=8)) {
        let tmp = TempDir::new("split_sidebar");
        let mut h = Harness::new(tmp.path());
        h.app.sidebar_open = true;
        h.app.side_w = 240.0;
        h.app.settings.side_w = Some(240.0);
        h.step(vec![]);
        h.step(vec![]);
        let rail = crate::ui::sidebar::RAIL_W;
        let press_x = rail + 240.0;
        let side_max = sidebar_max_width(h.screen.width(), rail);
        h.press_at(egui::pos2(press_x, 400.0));

        let mut offsets = offsets;
        if offsets[0].abs() < 14 {
            offsets[0] = if offsets[0] >= 0 { 20 } else { -20 };
        }
        let mut prev_w = 240.0f32;
        let mut expect_open = true;
        for &off in &offsets {
            let x = press_x + off as f32;
            h.step(vec![Event::PointerMoved(egui::pos2(x, 400.0))]);
            let (open, w) = sash_drag_state(true, prev_w, x - rail, SIDE_MIN_W, side_max);
            expect_open = open;
            if open {
                prev_w = w;
            }
            assert_eq!(h.app.sidebar_open, expect_open, "x={x}: sidebar open state must follow the pointer in the same frame");
            assert!((h.app.side_w - prev_w).abs() <= 0.75, "x={x}: sidebar width lagged: stored={} expected={prev_w}", h.app.side_w);
            assert!(h.repaint_delay.is_zero(), "an active sash drag must request continuous repaints");
        }
        let last_x = press_x + offsets.last().copied().unwrap_or(0) as f32;
        h.release_at(egui::pos2(last_x, 400.0));
        assert_eq!(h.app.sidebar_open, expect_open);
        assert!((h.app.side_w - prev_w).abs() <= 0.75);
    }

    /// BUG-083 (sidebar-chat split): dragging the horizontal sash between the sidebar view
    /// and the sidebar-docked chat updates chat_sidebar_ratio from the absolute pointer y
    /// before layout, so the drawn sash sits under the pointer in the same frame and the
    /// repaint is requested continuously.
    #[test]
    fn prop_bug_083_sidebar_chat_sash_tracks_pointer_same_frame(targets in prop::collection::vec(45.0f32..=790.0, 1..=8)) {
        let tmp = TempDir::new("split_chat");
        let mut h = Harness::new(tmp.path());
        h.app.sidebar_open = true;
        h.app.side_w = 240.0;
        h.app.chat_dock = crate::app::ChatDock::Sidebar;
        h.app.chat_sidebar_ratio = 0.5;
        h.step(vec![]);
        h.step(vec![]);
        let sash = h.app.chat_sash_rect.expect("chat sidebar sash is drawn");
        let side_top = TITLEBAR_H;
        let side_bottom = h.screen.bottom();
        let total = (side_bottom - side_top - CHAT_SPLIT_SASH_H).max(1.0);
        let min_part = CHAT_SPLIT_MIN_H.min(total * 0.5);
        let press = sash.center();
        h.press_at(press);

        let mut targets = targets;
        if (targets[0] - press.y).abs() < 10.0 {
            targets[0] = if targets[0] >= press.y { press.y + 16.0 } else { press.y - 16.0 };
        }
        for y in targets {
            h.step(vec![Event::PointerMoved(egui::pos2(press.x, y))]);
            let top_h = (y - side_top - CHAT_SPLIT_SASH_H * 0.5).clamp(min_part, (total - min_part).max(min_part));
            let expected_ratio = crate::settings::normalize_chat_sidebar_ratio((total - top_h) / total);
            assert!(
                (h.app.chat_sidebar_ratio - expected_ratio).abs() <= 1e-4,
                "pointer_y={y}: ratio lagged: stored={} expected={expected_ratio}",
                h.app.chat_sidebar_ratio
            );
            let drawn = h.app.chat_sash_rect.expect("sash rect updated every frame");
            let expected_top_h = (total * expected_ratio).clamp(min_part, (total - min_part).max(min_part));
            let expected_sash_top = side_top + (total - expected_top_h);
            assert!((drawn.top() - expected_sash_top).abs() <= 1.0, "pointer_y={y}: drawn sash at {drawn:?}, expected top {expected_sash_top} (ratio {expected_ratio})");
            assert!(h.repaint_delay.is_zero(), "an active sidebar-chat sash drag must request continuous repaints");
        }
    }
}
