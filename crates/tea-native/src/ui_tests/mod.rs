//! Headless UI tests: drive the real `ui::draw` with synthetic egui events. Nothing here
//! touches the OS mouse, keyboard, cursor position or window focus — the user's real
//! pointer is never moved or grabbed.

use eframe::egui::{self, pos2, vec2, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::app::{ActivityTab, Dialog, LeftView, Menu, NativeApp, RailMenuAction, SettingsPage};
use crate::ui;
use crate::ui::menu::MenuAction;

/// Serializes tests that mutate process-wide environment variables (`TEA_CONFIG_DIR`, …):
/// `headless_ui_flow` and `settings_os_window_native_viewport_flow` both write
/// `TEA_CONFIG_DIR`; without this lock they can clobber each other while running in
/// parallel and make skill installs land in the wrong temp root.
///
/// Every `Headless` holds this lock for its whole lifetime as well, so a test running
/// concurrently with an env-mutating test can never build its app from the other test's
/// temporary config directory. The lock is reentrant: an env-mutating test takes the
/// guard explicitly and then constructs one or more `Headless` instances on the same
/// thread.
static ENV_TEST_LOCK: EnvLock = EnvLock::new();

struct EnvLockState {
    owner: Option<std::thread::ThreadId>,
    depth: usize,
}

struct EnvLock {
    state: std::sync::Mutex<EnvLockState>,
    ready: std::sync::Condvar,
}

impl EnvLock {
    const fn new() -> Self {
        Self { state: std::sync::Mutex::new(EnvLockState { owner: None, depth: 0 }), ready: std::sync::Condvar::new() }
    }

    fn lock(&'static self) -> Result<EnvGuard, EnvLockNever> {
        let me = std::thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match state.owner {
                None => {
                    state.owner = Some(me);
                    state.depth = 1;
                    return Ok(EnvGuard { lock: self });
                }
                Some(owner) if owner == me => {
                    state.depth += 1;
                    return Ok(EnvGuard { lock: self });
                }
                Some(_) => state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner()),
            }
        }
    }

    fn unlock(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.depth > 0 {
            state.depth -= 1;
            if state.depth == 0 {
                state.owner = None;
                self.ready.notify_one();
            }
        }
    }
}

struct EnvGuard {
    lock: &'static EnvLock,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        self.lock.unlock();
    }
}

/// The lock never fails; an uninhabited error keeps the existing
/// `ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())` call sites unchanged.
struct EnvLockNever {
    _never: std::convert::Infallible,
}

impl EnvLockNever {
    fn into_inner(self) -> EnvGuard {
        match self._never {}
    }
}

struct Headless {
    _env_guard: EnvGuard,
    ctx: egui::Context,
    app: NativeApp,
    time: f64,
    screen: Rect,
    /// Viewport commands emitted by the most recent frame (StartDrag / BeginResize / …).
    commands: Vec<egui::ViewportCommand>,
    /// Cursor icon requested by the most recent frame (platform output is moved into the
    /// `FullOutput` returned by `Context::run`, so it is captured here).
    cursor_icon: egui::CursorIcon,
    /// Shapes painted by the most recent frame (for indicator / geometry assertions).
    shapes: Vec<egui::epaint::ClippedShape>,
}

impl Headless {
    fn new(w: f32, h: f32) -> Self {
        let env_guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // An earlier env-mutating test can leave `TEA_CONFIG_DIR` pointing at a temp dir it
        // already removed; ignore such a stale override so the app loads its normal config.
        if std::env::var_os("TEA_CONFIG_DIR").is_some_and(|dir| !std::path::Path::new(&dir).exists()) {
            std::env::remove_var("TEA_CONFIG_DIR");
        }
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let app = NativeApp::with_ctx(&ctx);
        let mut h = Self {
            _env_guard: env_guard,
            ctx,
            app,
            time: 0.0,
            screen: Rect::from_min_size(Pos2::ZERO, vec2(w, h)),
            commands: Vec::new(),
            cursor_icon: egui::CursorIcon::Default,
            shapes: Vec::new(),
        };
        h.step(vec![]);
        h.step(vec![]);
        h.settle_startup_loads();
        h
    }
    /// Headless app bound to an explicit config directory so it never reads or writes the
    /// developer's real `~/.tea` and is independent of `TEA_CONFIG_DIR`.
    fn with_cfg(w: f32, h: f32, cfg: std::path::PathBuf) -> Self {
        let env_guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let app = NativeApp::with_ctx_test(&ctx, cfg);
        let mut out = Self {
            _env_guard: env_guard,
            ctx,
            app,
            time: 0.0,
            screen: Rect::from_min_size(Pos2::ZERO, vec2(w, h)),
            commands: Vec::new(),
            cursor_icon: egui::CursorIcon::Default,
            shapes: Vec::new(),
        };
        out.step(vec![]);
        out.step(vec![]);
        out
    }
    /// Pump frames until startup catalog loads (kicked off when the initial view is Skills
    /// or Plugins) settle, so a late async reply cannot overwrite state a test sets right
    /// after constructing the harness.
    fn settle_startup_loads(&mut self) {
        for _ in 0..200 {
            if !self.app.skills.loading && !self.app.plugins.loading {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
            self.step(vec![]);
        }
    }
    fn step(&mut self, events: Vec<Event>) {
        self.time += 1.0 / 60.0;
        let input = RawInput { screen_rect: Some(self.screen), time: Some(self.time), events, ..Default::default() };
        let output = self.ctx.run(input, |ctx| ui::draw(&mut self.app, ctx));
        self.cursor_icon = output.platform_output.cursor_icon;
        self.commands.clear();
        for viewport in output.viewport_output.values() {
            self.commands.extend(viewport.commands.iter().cloned());
        }
        self.shapes = output.shapes;
    }
    /// Small filled circles painted by the most recent frame — the working-indicator pulse
    /// dots (radius 2.5 px; other status dots in the UI are ≥ 3 px or stroked rings).
    fn pulse_dots(&self) -> Vec<(Pos2, f32, eframe::egui::Color32)> {
        self.shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Circle(c) if c.fill.a() > 0 && c.radius < 2.8 => Some((c.center, c.radius, c.fill)),
                _ => None,
            })
            .collect()
    }
    fn click(&mut self, x: f32, y: f32) {
        let p = pos2(x, y);
        self.step(vec![Event::PointerMoved(p)]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
    }
    fn right_click(&mut self, x: f32, y: f32) {
        let p = pos2(x, y);
        self.step(vec![Event::PointerMoved(p)]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: false, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
    }
    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.step(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        self.step(vec![Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }]);
        self.step(vec![]);
    }
    fn text(&mut self, s: &str) {
        self.step(vec![Event::Text(s.to_string())]);
        self.step(vec![]);
    }
    /// Press at `from`, move toward `to` over several frames (so egui's drag state engages
    /// across frames), then release — synthetic pointer events only, never the OS mouse.
    fn drag_steps(&mut self, from: Pos2, to: Pos2, steps: usize) {
        self.step(vec![Event::PointerMoved(from)]);
        self.step(vec![]);
        self.step(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let p = Pos2::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            self.step(vec![Event::PointerMoved(p)]);
        }
        self.step(vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        self.step(vec![]);
    }
    fn wait_for(&mut self, frames: usize, mut cond: impl FnMut(&NativeApp) -> bool) -> bool {
        for _ in 0..frames {
            std::thread::sleep(Duration::from_millis(15));
            self.step(vec![]);
            if cond(&self.app) {
                return true;
            }
        }
        false
    }
    /// Centre of a title-bar menu button (from the rects recorded by the title bar).
    fn menu_title(&self, menu: Menu) -> Pos2 {
        self.app
            .menu_title_rects
            .iter()
            .find(|(m, _)| *m == menu)
            .map(|(_, r)| r.center())
            .unwrap_or_else(|| panic!("menu title {menu:?} is not laid out (have {:?})", self.app.menu_title_rects.iter().map(|(m, _)| *m).collect::<Vec<_>>()))
    }
    /// Centre of an entry in the currently open drop-down menu.
    fn menu_item(&self, action: MenuAction) -> Pos2 {
        self.app
            .menu_item_hits
            .iter()
            .find(|(a, _)| *a == Some(action))
            .map(|(_, r)| r.center())
            .unwrap_or_else(|| panic!("menu entry {action:?} is not laid out"))
    }
    /// Open the title-bar `menu` and click the entry for `action`.
    fn menu_click(&mut self, menu: Menu, action: MenuAction) {
        let t = self.menu_title(menu);
        self.click(t.x, t.y);
        assert_eq!(self.app.menu_open, Some(menu), "clicking the {menu:?} title opens its menu");
        let p = self.menu_item(action);
        self.click(p.x, p.y);
    }
}

/// X centre of the title-bar sidebar toggle on the 1280-px test window. macOS draws native
/// traffic lights on the left and has no custom window controls on the right, so the
/// toggle sits 132 px closer to the right edge than on Windows/Linux.
fn titlebar_toggle_x() -> f32 {
    let controls = if cfg!(target_os = "macos") { 0.0 } else { 3.0 * 44.0 };
    1280.0 - controls - 8.0 - 15.0
}

/// Centre of a Settings navigation row recorded by the grouped nav.
fn settings_nav_center(app: &NativeApp, page: SettingsPage) -> Pos2 {
    app.settings_nav_rects
        .iter()
        .find(|(p, _)| *p == page)
        .map(|(_, r)| r.center())
        .unwrap_or_else(|| panic!("settings nav row {page:?} missing (have {:?})", app.settings_nav_rects.iter().map(|(p, _)| *p).collect::<Vec<_>>()))
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "tea_native_ui_{tag}_{}_{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// What the app sends to its sidecar while `act` runs.
fn sent(h: &mut Headless, act: impl FnOnce(&mut Headless)) -> Vec<serde_json::Value> {
    let notes = temp_dir("sent").join("sent.jsonl");
    let (shell, args) = if cfg!(windows) { ("cmd", ["/C", "more"]) } else { ("sh", ["-c", "cat"]) };
    let mut child =
        std::process::Command::new(shell).args(args).stdin(std::process::Stdio::piped()).stdout(std::fs::File::create(&notes).unwrap()).spawn().unwrap();
    h.app.rpc = Some(crate::rpc::RpcHandle { pid: child.id(), stdin: child.stdin.take() });
    act(h);
    h.app.rpc = None;
    child.wait().unwrap();
    let lines = std::fs::read_to_string(&notes).unwrap();
    let _ = std::fs::remove_dir_all(notes.parent().unwrap());
    lines.lines().filter(|line| !line.trim().is_empty()).map(|line| serde_json::from_str(line).unwrap()).collect()
}

/// Recursively find the first painted text shape whose galley contains `needle` and return
/// its screen rect (used to drag-select real chat text in the headless selection tests).
fn find_text_rect(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<Rect> {
    fn walk(shape: &egui::Shape, needle: &str, out: &mut Option<Rect>) {
        match shape {
            egui::Shape::Text(ts) if out.is_none() && ts.galley.text().contains(needle) => {
                *out = Some(Rect::from_min_size(ts.pos, ts.galley.size()));
            }
            egui::Shape::Vec(parts) => {
                for part in parts {
                    walk(part, needle, out);
                }
            }
            _ => {}
        }
    }
    let mut out = None;
    for clipped in shapes {
        walk(&clipped.shape, needle, &mut out);
    }
    out
}

/// Drag-select the painted assistant text containing `needle` in the chat timeline and
/// return the selection pill's two action rects.
fn select_chat_text(h: &mut Headless, needle: &str) -> (Rect, Rect, Rect) {
    let rect = find_text_rect(&h.shapes, needle).unwrap_or_else(|| panic!("painted chat text {needle:?} not found"));
    h.drag_steps(pos2(rect.left() + 1.0, rect.center().y), pos2(rect.right() - 1.0, rect.center().y), 5);
    let pill = h.app.selection_pill_rect.expect("selection pill is shown after selecting text");
    let quote = h.app.selection_pill_quote.expect("quote button rect");
    let side = h.app.selection_pill_side.expect("side question button rect");
    (pill, quote, side)
}

mod agents;
mod chat;
mod composer;
mod editor;
mod escape;
mod files;
mod misc;
mod overlays;
mod perf;
mod revert;
mod settings;
mod sidebar;
mod tasks;
