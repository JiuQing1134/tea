//! Deterministic in-memory [`CuaBackend`] for tests and tool-layer development.

use crate::png::{encode_client_png, test_pattern_rgba};
use crate::{
    canonical_key, encode_rgba_png, exe_stem, normalize_app_id, normalize_click_count, unknown_element_error, validate_scroll_delta, AppInfo, AxNode, AxTree,
    CuaBackend, CuaError, KeyModifier, KeyPress, MouseButton, Screenshot, TreeOpts, WindowInfo,
};
use std::sync::{Mutex, MutexGuard};

/// Deterministic, in-memory [`CuaBackend`] test double.
///
/// Nothing here touches the real desktop. Every trait method appends one human-readable record
/// to an internal call log (read it back with [`FakeBackend::recorded_calls`]), including calls
/// that fail validation. Arguments that are `None` are recorded as `-`.
///
/// # Recorded call formats
///
/// ```text
/// list_apps
/// list_windows
/// app_windows(<app_id>)
/// screenshot(<window_id>)
/// read_tree(<window_id>, max_elements=<n>, max_depth=<n>)
/// invoke(<window_id>, <element_id>)
/// set_value(<window_id>, <element_id>, <value>)
/// select(<window_id>, <element_id>)
/// click(window=<window_id>, x=<x|->, y=<y|->, element=<element_id|->, button=<left|right|middle>, count=<n>, system=<true|false>)
/// type_text(window=<window_id|->, text=<text>, system=<true|false>)
/// press_key(window=<window_id|->, key=<key>, mods=<m1+m2|->, system=<true|false>)
/// scroll(window=<window_id>, x=<x>, y=<y>, delta_y=<delta_y>, system=<true|false>)
/// drag(window=<window_id>, from=(<x>,<y>), to=(<x>,<y>), button=<left|right|middle>, system=<true|false>)
/// mouse_move(window=<window_id>, x=<x>, y=<y>, system=<true|false>)
/// show(<window_id>)
/// activate(<window_id>)
/// launch(<target>)
/// ```
///
/// # Behaviour
/// * Window-scoped calls validate `window_id` against the configured [`WindowInfo`] list and
///   return [`CuaError::WindowNotFound`] otherwise.
/// * Element-scoped calls (`invoke`, `set_value`, `select`, and element-targeted `click`)
///   validate `element_id` against the tree installed with [`FakeBackend::set_tree`] and return
///   [`CuaError::InvalidArgs`] when it is missing — mirroring the real backend, which only
///   knows ids from the last `read_tree`.
/// * Argument validation mirrors `WindowsBackend` (paired `x`/`y`, click count 1 or 2, scroll
///   range `-100..=100`, canonical key names, window required for non-system input).
/// * [`FakeBackend::read_tree`] returns the tree from [`FakeBackend::set_tree`] verbatim (with
///   `window_id` set to the requested window); `opts` is only recorded, never applied.
/// * [`FakeBackend::screenshot`] returns the PNG built by
///   [`FakeBackend::with_screenshot_png`] (default 4x4) and the client size at the window's origin.
/// * [`FakeBackend::launch`] returns a matching configured app, or synthesises and remembers an
///   [`AppInfo`] for the target (file stem as `name`, empty `stamp`, `pid: None`).
///
/// # Example
/// ```
/// use std::sync::Arc;
/// use tea_cua::{CuaBackend, FakeBackend, TreeOpts, WindowInfo};
///
/// let backend = FakeBackend::new().with_windows(vec![WindowInfo {
///     window_id: "0x00000042".into(),
///     title: "Demo".into(),
///     class: "DemoClass".into(),
///     app_id: "c:\\demo\\app.exe".into(),
///     pid: Some(7),
///     rect: [0, 0, 800, 600],
///     client_size: [800, 600],
///     minimized: false,
///     visible: true,
/// }]);
/// let backend: Arc<dyn CuaBackend> = Arc::new(backend);
/// let windows = backend.list_windows().unwrap();
/// assert_eq!(windows[0].window_id, "0x00000042");
/// assert!(backend.read_tree("0x00000042", &TreeOpts::default()).unwrap().roots.is_empty());
/// ```
pub struct FakeBackend {
    state: Mutex<FakeState>,
}

struct FakeState {
    apps: Vec<AppInfo>,
    windows: Vec<WindowInfo>,
    png: Vec<u8>,
    png_size: (u32, u32),
    tree: Option<AxTree>,
    calls: Vec<String>,
}

impl Default for FakeState {
    fn default() -> Self {
        let (w, h) = (4, 4);
        let png = encode_rgba_png(&test_pattern_rgba(w, h), w, h).unwrap_or_default();
        Self { apps: Vec::new(), windows: Vec::new(), png, png_size: (w, h), tree: None, calls: Vec::new() }
    }
}

impl Default for FakeBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeBackend {
    /// Create an empty backend: no apps, no windows, a 4x4 placeholder screenshot and no tree.
    pub fn new() -> Self {
        Self { state: Mutex::new(FakeState::default()) }
    }

    /// Seed the applications returned by [`CuaBackend::list_apps`] (builder style).
    pub fn with_apps(mut self, apps: Vec<AppInfo>) -> Self {
        self.state_mut().apps = apps;
        self
    }

    /// Seed the windows returned by [`CuaBackend::list_windows`] and accepted by window-scoped
    /// calls (builder style).
    pub fn with_windows(mut self, windows: Vec<WindowInfo>) -> Self {
        self.state_mut().windows = windows;
        self
    }

    /// Generate the PNG returned by [`CuaBackend::screenshot`] as a deterministic opaque pattern
    /// of `width x height` client pixels, subject to the same downscaling as a real capture.
    pub fn with_screenshot_png(mut self, width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let (png, w, h) = encode_client_png(test_pattern_rgba(w, h), w, h).expect("valid screenshot fixture");
        let state = self.state_mut();
        state.png = png;
        state.png_size = (w, h);
        self
    }

    /// Replace the configured apps.
    pub fn set_apps(&self, apps: Vec<AppInfo>) {
        self.state().apps = apps;
    }

    /// Replace the configured windows.
    pub fn set_windows(&self, windows: Vec<WindowInfo>) {
        self.state().windows = windows;
    }

    /// Install the accessibility tree returned by [`CuaBackend::read_tree`] and used to validate
    /// element ids.
    pub fn set_tree(&self, tree: AxTree) {
        self.state().tree = Some(tree);
    }

    /// Return a copy of every call recorded so far, oldest first.
    pub fn recorded_calls(&self) -> Vec<String> {
        self.state().calls.clone()
    }

    fn state(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn state_mut(&mut self) -> &mut FakeState {
        self.state.get_mut().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Record `call` and run `f` against the locked state.
    fn record_and<R>(&self, call: String, f: impl FnOnce(&FakeState) -> R) -> R {
        let mut state = self.state();
        state.calls.push(call);
        f(&state)
    }
}

fn window<'a>(state: &'a FakeState, window_id: &str) -> Result<&'a WindowInfo, CuaError> {
    state.windows.iter().find(|w| w.window_id == window_id).ok_or_else(|| CuaError::WindowNotFound(window_id.to_string()))
}

fn node_exists(nodes: &[AxNode], element_id: &str) -> bool {
    nodes.iter().any(|n| n.element_id == element_id || node_exists(&n.children, element_id))
}

fn element_exists(state: &FakeState, element_id: &str) -> bool {
    state.tree.as_ref().is_some_and(|tree| node_exists(&tree.roots, element_id))
}

fn opt_str(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}

fn opt_i32(value: Option<i32>) -> String {
    value.map_or_else(|| "-".to_string(), |n| n.to_string())
}

fn format_modifiers(modifiers: &[KeyModifier]) -> String {
    if modifiers.is_empty() {
        "-".to_string()
    } else {
        modifiers.iter().map(|m| m.as_str()).collect::<Vec<_>>().join("+")
    }
}

impl CuaBackend for FakeBackend {
    fn list_apps(&self) -> Result<Vec<AppInfo>, CuaError> {
        Ok(self.record_and("list_apps".to_string(), |state| state.apps.clone()))
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, CuaError> {
        Ok(self.record_and("list_windows".to_string(), |state| state.windows.clone()))
    }

    fn app_windows(&self, app_id: &str) -> Result<Vec<WindowInfo>, CuaError> {
        self.record_and(format!("app_windows({app_id})"), |state| {
            let wanted = normalize_app_id(app_id);
            let matching: Vec<WindowInfo> = state.windows.iter().filter(|w| normalize_app_id(&w.app_id) == wanted).cloned().collect();
            if matching.is_empty() {
                Err(CuaError::AppNotFound(app_id.to_string()))
            } else {
                Ok(matching)
            }
        })
    }

    fn client_size(&self, window_id: &str) -> Result<[u32; 2], CuaError> {
        self.record_and(format!("client_size({window_id})"), |state| Ok(window(state, window_id)?.client_size))
    }

    fn screenshot(&self, window_id: &str) -> Result<Screenshot, CuaError> {
        self.record_and(format!("screenshot({window_id})"), |state| {
            let win = window(state, window_id)?;
            Ok(Screenshot {
                png: state.png.clone(),
                width: state.png_size.0,
                height: state.png_size.1,
                window_id: window_id.to_string(),
                window_rect: [win.rect[0], win.rect[1], win.rect[0] + win.client_size[0] as i32, win.rect[1] + win.client_size[1] as i32],
            })
        })
    }

    fn read_tree(&self, window_id: &str, opts: &TreeOpts) -> Result<AxTree, CuaError> {
        let call = format!("read_tree({window_id}, max_elements={}, max_depth={})", opts.max_elements, opts.max_depth);
        self.record_and(call, |state| {
            let _ = window(state, window_id)?;
            match &state.tree {
                Some(tree) => {
                    let mut tree = tree.clone();
                    tree.window_id = window_id.to_string();
                    Ok(tree)
                }
                None => Ok(AxTree { window_id: window_id.to_string(), roots: Vec::new(), node_count: 0, truncated: false, unreadable: false }),
            }
        })
    }

    fn invoke(&self, window_id: &str, element_id: &str) -> Result<(), CuaError> {
        self.record_and(format!("invoke({window_id}, {element_id})"), |state| {
            let _ = window(state, window_id)?;
            if !element_exists(state, element_id) {
                return Err(unknown_element_error(element_id));
            }
            Ok(())
        })
    }

    fn set_value(&self, window_id: &str, element_id: &str, value: &str) -> Result<(), CuaError> {
        self.record_and(format!("set_value({window_id}, {element_id}, {value})"), |state| {
            let _ = window(state, window_id)?;
            if !element_exists(state, element_id) {
                return Err(unknown_element_error(element_id));
            }
            Ok(())
        })
    }

    fn select(&self, window_id: &str, element_id: &str) -> Result<(), CuaError> {
        self.record_and(format!("select({window_id}, {element_id})"), |state| {
            let _ = window(state, window_id)?;
            if !element_exists(state, element_id) {
                return Err(unknown_element_error(element_id));
            }
            Ok(())
        })
    }

    fn click(
        &self,
        window_id: &str,
        x: Option<i32>,
        y: Option<i32>,
        element_id: Option<&str>,
        button: MouseButton,
        count: u8,
        use_system_input: bool,
    ) -> Result<(), CuaError> {
        let call = format!(
            "click(window={window_id}, x={}, y={}, element={}, button={}, count={count}, system={use_system_input})",
            opt_i32(x),
            opt_i32(y),
            opt_str(element_id),
            button.as_str()
        );
        self.record_and(call, |state| {
            if x.is_some() != y.is_some() {
                return Err(CuaError::InvalidArgs("x and y must be provided together".to_string()));
            }
            let _ = normalize_click_count(count)?;
            let _ = window(state, window_id)?;
            let has_coords = x.is_some();
            match element_id {
                Some(eid) if !has_coords && !element_exists(state, eid) => Err(unknown_element_error(eid)),
                Some(_) => Ok(()),
                None if has_coords => Ok(()),
                None => Err(CuaError::InvalidArgs("click requires either element_id or both x and y".to_string())),
            }
        })
    }

    fn type_text(&self, window_id: Option<&str>, text: &str, use_system_input: bool) -> Result<(), CuaError> {
        let call = format!("type_text(window={}, text={text}, system={use_system_input})", opt_str(window_id));
        self.record_and(call, |state| {
            if let Some(id) = window_id {
                let _ = window(state, id)?;
            } else if !use_system_input {
                return Err(CuaError::InvalidArgs("type_text without system input requires a window_id".to_string()));
            }
            Ok(())
        })
    }

    fn press_key(&self, window_id: Option<&str>, key: &KeyPress, use_system_input: bool) -> Result<(), CuaError> {
        let call = format!("press_key(window={}, key={}, mods={}, system={use_system_input})", opt_str(window_id), key.key, format_modifiers(&key.modifiers));
        self.record_and(call, |state| {
            let _ = canonical_key(&key.key)?;
            if let Some(id) = window_id {
                let _ = window(state, id)?;
            } else if !use_system_input {
                return Err(CuaError::InvalidArgs("press_key without system input requires a window_id".to_string()));
            }
            Ok(())
        })
    }

    fn scroll(&self, window_id: &str, x: i32, y: i32, delta_y: i32, use_system_input: bool) -> Result<(), CuaError> {
        let call = format!("scroll(window={window_id}, x={x}, y={y}, delta_y={delta_y}, system={use_system_input})");
        self.record_and(call, |state| {
            let _ = window(state, window_id)?;
            let _ = validate_scroll_delta(delta_y)?;
            Ok(())
        })
    }

    fn drag(&self, window_id: &str, from: (i32, i32), to: (i32, i32), button: MouseButton, use_system_input: bool) -> Result<(), CuaError> {
        let call =
            format!("drag(window={window_id}, from=({},{}), to=({},{}), button={}, system={use_system_input})", from.0, from.1, to.0, to.1, button.as_str());
        self.record_and(call, |state| {
            let _ = window(state, window_id)?;
            Ok(())
        })
    }

    fn mouse_move(&self, window_id: &str, x: i32, y: i32, use_system_input: bool) -> Result<(), CuaError> {
        let call = format!("mouse_move(window={window_id}, x={x}, y={y}, system={use_system_input})");
        self.record_and(call, |state| {
            let _ = window(state, window_id)?;
            Ok(())
        })
    }

    fn show(&self, window_id: &str) -> Result<(), CuaError> {
        self.record_and(format!("show({window_id})"), |state| {
            let _ = window(state, window_id)?;
            Ok(())
        })
    }

    fn activate(&self, window_id: &str) -> Result<(), CuaError> {
        self.record_and(format!("activate({window_id})"), |state| {
            let _ = window(state, window_id)?;
            Ok(())
        })
    }

    fn launch(&self, target: &str) -> Result<AppInfo, CuaError> {
        let mut state = self.state();
        state.calls.push(format!("launch({target})"));
        let target = target.trim();
        if target.is_empty() {
            return Err(CuaError::InvalidArgs("launch target must not be empty".to_string()));
        }
        let wanted = normalize_app_id(target);
        if let Some(app) = state.apps.iter().find(|a| normalize_app_id(&a.id) == wanted || normalize_app_id(&a.exe_path) == wanted) {
            return Ok(app.clone());
        }
        let app = AppInfo { id: wanted, name: exe_stem(target), exe_path: target.to_string(), is_running: true, pid: None, stamp: String::new() };
        state.apps.push(app.clone());
        Ok(app)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str) -> AppInfo {
        AppInfo { id: id.to_string(), name: exe_stem(id), exe_path: id.replace("c:\\", "C:\\"), is_running: true, pid: Some(7), stamp: "100:200".into() }
    }

    fn win(id: &str, app_id: &str) -> WindowInfo {
        WindowInfo {
            window_id: id.to_string(),
            title: format!("Title {id}"),
            class: "TestClass".into(),
            app_id: app_id.to_string(),
            pid: Some(7),
            rect: [10, 20, 310, 220],
            client_size: [300, 200],
            minimized: false,
            visible: true,
        }
    }

    fn node(id: &str, children: Vec<AxNode>) -> AxNode {
        AxNode {
            element_id: id.to_string(),
            role: "pane".into(),
            name: format!("node {id}"),
            value: None,
            automation_id: None,
            bounds: None,
            enabled: true,
            children,
        }
    }

    const APP: &str = "c:\\demo\\app.exe";
    const WIN: &str = "0x00000042";

    fn backend() -> FakeBackend {
        let tree = AxTree {
            window_id: WIN.into(),
            roots: vec![node("e-1", vec![node("e-2", vec![node("e-3", vec![])])])],
            node_count: 3,
            truncated: false,
            unreadable: false,
        };
        let b = FakeBackend::new().with_apps(vec![app(APP)]).with_windows(vec![win(WIN, APP), win("0x00000043", APP)]);
        b.set_tree(tree);
        b
    }

    #[test]
    fn lists_apps_and_windows_and_records_calls() {
        let b = backend();
        assert_eq!(b.list_apps().unwrap(), vec![app(APP)]);
        let windows = b.list_windows().unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window_id, WIN);
        assert_eq!(b.recorded_calls(), vec!["list_apps".to_string(), "list_windows".to_string()]);
    }

    #[test]
    fn app_windows_filters_and_reports_unknown_apps() {
        let b = FakeBackend::new().with_windows(vec![win(WIN, APP), win("0x99", "c:\\other\\other.exe")]);
        let windows = b.app_windows("C:/Demo/APP.EXE").unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].window_id, WIN);
        let err = b.app_windows("c:\\missing\\missing.exe").unwrap_err();
        assert_eq!(err.code(), "APP_NOT_FOUND");
        assert_eq!(b.recorded_calls(), vec!["app_windows(C:/Demo/APP.EXE)", "app_windows(c:\\missing\\missing.exe)"]);
    }

    #[test]
    fn screenshot_returns_valid_png_and_window_rect() {
        let b = backend().with_screenshot_png(2, 3);
        let shot = b.screenshot(WIN).unwrap();
        assert_eq!((shot.width, shot.height), (2, 3));
        assert_eq!(shot.window_id, WIN);
        assert_eq!(shot.window_rect, [10, 20, 310, 220]);
        let decoded = image::load_from_memory(&shot.png).expect("valid png").to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (2, 3));
        assert_eq!(b.screenshot("0xbad").unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(b.recorded_calls(), vec![format!("screenshot({WIN})"), "screenshot(0xbad)".to_string()]);
    }

    #[test]
    fn default_screenshot_is_tiny_valid_png() {
        let b = FakeBackend::new().with_windows(vec![win(WIN, APP)]);
        let shot = b.screenshot(WIN).unwrap();
        assert_eq!((shot.width, shot.height), (4, 4));
        assert!(image::load_from_memory(&shot.png).is_ok());
        // Zero dimensions clamp to 1x1 instead of producing an invalid PNG.
        let b = FakeBackend::new().with_windows(vec![win(WIN, APP)]).with_screenshot_png(0, 0);
        let shot = b.screenshot(WIN).unwrap();
        assert_eq!((shot.width, shot.height), (1, 1));
        assert!(image::load_from_memory(&shot.png).is_ok());
    }

    #[test]
    fn read_tree_returns_configured_tree_or_empty() {
        let b = backend();
        let tree = b.read_tree(WIN, &TreeOpts { max_elements: 10, max_depth: 3 }).unwrap();
        assert_eq!(tree.node_count, 3);
        assert_eq!(tree.roots[0].children[0].children[0].element_id, "e-3");
        // window_id always reflects the requested window.
        let other = b.read_tree("0x00000043", &TreeOpts::default()).unwrap();
        assert_eq!(other.window_id, "0x00000043");
        assert_eq!(other.node_count, 3);
        // No tree configured -> empty, readable tree.
        let empty = FakeBackend::new().with_windows(vec![win(WIN, APP)]);
        let tree = empty.read_tree(WIN, &TreeOpts::default()).unwrap();
        assert!(tree.roots.is_empty());
        assert_eq!(tree.node_count, 0);
        assert!(!tree.truncated && !tree.unreadable);
        assert_eq!(b.read_tree("0xbad", &TreeOpts::default()).unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(
            b.recorded_calls(),
            vec![
                format!("read_tree({WIN}, max_elements=10, max_depth=3)"),
                "read_tree(0x00000043, max_elements=2000, max_depth=25)".to_string(),
                "read_tree(0xbad, max_elements=2000, max_depth=25)".to_string(),
            ]
        );
    }

    #[test]
    fn element_actions_validate_window_and_element() {
        let b = backend();
        b.invoke(WIN, "e-2").unwrap();
        b.set_value(WIN, "e-3", "hello world").unwrap();
        b.select(WIN, "e-1").unwrap();
        assert_eq!(b.invoke(WIN, "e-404").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(b.invoke("0xbad", "e-1").unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(b.set_value(WIN, "e-404", "x").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(b.select(WIN, "e-404").unwrap_err().code(), "INVALID_ARGS");
        // No tree configured -> no element can be found.
        let bare = FakeBackend::new().with_windows(vec![win(WIN, APP)]);
        assert_eq!(bare.invoke(WIN, "e-1").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(
            b.recorded_calls(),
            vec![
                format!("invoke({WIN}, e-2)"),
                format!("set_value({WIN}, e-3, hello world)"),
                format!("select({WIN}, e-1)"),
                format!("invoke({WIN}, e-404)"),
                "invoke(0xbad, e-1)".to_string(),
                format!("set_value({WIN}, e-404, x)"),
                format!("select({WIN}, e-404)"),
            ]
        );
    }

    #[test]
    fn click_validation_and_recording() {
        let b = backend();
        b.click(WIN, Some(5), Some(6), None, MouseButton::Left, 1, false).unwrap();
        b.click(WIN, None, None, Some("e-2"), MouseButton::Right, 2, true).unwrap();
        // Unknown element with explicit coordinates falls back to coordinates (as on Windows).
        b.click(WIN, Some(1), Some(2), Some("e-404"), MouseButton::Middle, 0, false).unwrap();
        // Unknown element without coordinates is rejected.
        assert_eq!(b.click(WIN, None, None, Some("e-404"), MouseButton::Left, 1, false).unwrap_err().code(), "INVALID_ARGS");
        // Missing coordinates and element.
        assert_eq!(b.click(WIN, None, None, None, MouseButton::Left, 1, false).unwrap_err().code(), "INVALID_ARGS");
        // Only one coordinate.
        assert_eq!(b.click(WIN, Some(1), None, None, MouseButton::Left, 1, false).unwrap_err().code(), "INVALID_ARGS");
        // Triple click unsupported.
        assert_eq!(b.click(WIN, Some(1), Some(2), None, MouseButton::Left, 3, false).unwrap_err().code(), "INVALID_ARGS");
        // Unknown window.
        assert_eq!(b.click("0xbad", Some(1), Some(2), None, MouseButton::Left, 1, false).unwrap_err().code(), "WINDOW_NOT_FOUND");

        assert_eq!(
            b.recorded_calls(),
            vec![
                format!("click(window={WIN}, x=5, y=6, element=-, button=left, count=1, system=false)"),
                format!("click(window={WIN}, x=-, y=-, element=e-2, button=right, count=2, system=true)"),
                format!("click(window={WIN}, x=1, y=2, element=e-404, button=middle, count=0, system=false)"),
                format!("click(window={WIN}, x=-, y=-, element=e-404, button=left, count=1, system=false)"),
                format!("click(window={WIN}, x=-, y=-, element=-, button=left, count=1, system=false)"),
                format!("click(window={WIN}, x=1, y=-, element=-, button=left, count=1, system=false)"),
                format!("click(window={WIN}, x=1, y=2, element=-, button=left, count=3, system=false)"),
                "click(window=0xbad, x=1, y=2, element=-, button=left, count=1, system=false)".to_string(),
            ]
        );
    }

    #[test]
    fn type_text_validation_and_recording() {
        let b = backend();
        b.type_text(Some(WIN), "hello", false).unwrap();
        b.type_text(None, "world", true).unwrap();
        assert_eq!(b.type_text(None, "x", false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(b.type_text(Some("0xbad"), "x", true).unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(
            b.recorded_calls(),
            vec![
                format!("type_text(window={WIN}, text=hello, system=false)"),
                "type_text(window=-, text=world, system=true)".to_string(),
                "type_text(window=-, text=x, system=false)".to_string(),
                "type_text(window=0xbad, text=x, system=true)".to_string(),
            ]
        );
    }

    #[test]
    fn press_key_validation_and_recording() {
        let b = backend();
        b.press_key(Some(WIN), &KeyPress::with_modifiers("T", [KeyModifier::Ctrl, KeyModifier::Shift]), false).unwrap();
        b.press_key(None, &KeyPress::new("enter"), true).unwrap();
        assert_eq!(b.press_key(None, &KeyPress::new("enter"), false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(b.press_key(Some(WIN), &KeyPress::new("bogus"), false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(b.press_key(Some("0xbad"), &KeyPress::new("a"), false).unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(
            b.recorded_calls(),
            vec![
                format!("press_key(window={WIN}, key=T, mods=ctrl+shift, system=false)"),
                "press_key(window=-, key=enter, mods=-, system=true)".to_string(),
                "press_key(window=-, key=enter, mods=-, system=false)".to_string(),
                format!("press_key(window={WIN}, key=bogus, mods=-, system=false)"),
                "press_key(window=0xbad, key=a, mods=-, system=false)".to_string(),
            ]
        );
    }

    #[test]
    fn scroll_drag_mouse_move_show_activate() {
        let b = backend();
        b.scroll(WIN, 10, 20, -3, true).unwrap();
        b.drag(WIN, (1, 2), (30, 40), MouseButton::Left, false).unwrap();
        b.mouse_move(WIN, 7, 8, true).unwrap();
        b.show(WIN).unwrap();
        b.activate(WIN).unwrap();

        assert_eq!(b.scroll(WIN, 0, 0, 0, true).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(b.scroll(WIN, 0, 0, 101, false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(b.scroll("0xbad", 0, 0, 1, false).unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(b.drag("0xbad", (0, 0), (1, 1), MouseButton::Left, false).unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(b.mouse_move("0xbad", 0, 0, false).unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(b.show("0xbad").unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(b.activate("0xbad").unwrap_err().code(), "WINDOW_NOT_FOUND");

        assert_eq!(
            b.recorded_calls(),
            vec![
                format!("scroll(window={WIN}, x=10, y=20, delta_y=-3, system=true)"),
                format!("drag(window={WIN}, from=(1,2), to=(30,40), button=left, system=false)"),
                format!("mouse_move(window={WIN}, x=7, y=8, system=true)"),
                format!("show({WIN})"),
                format!("activate({WIN})"),
                format!("scroll(window={WIN}, x=0, y=0, delta_y=0, system=true)"),
                format!("scroll(window={WIN}, x=0, y=0, delta_y=101, system=false)"),
                "scroll(window=0xbad, x=0, y=0, delta_y=1, system=false)".to_string(),
                "drag(window=0xbad, from=(0,0), to=(1,1), button=left, system=false)".to_string(),
                "mouse_move(window=0xbad, x=0, y=0, system=false)".to_string(),
                "show(0xbad)".to_string(),
                "activate(0xbad)".to_string(),
            ]
        );
    }

    #[test]
    fn launch_returns_known_app_or_synthesises_one() {
        let b = FakeBackend::new().with_apps(vec![app(APP)]);
        let known = b.launch("C:/Demo/App.exe").unwrap();
        assert_eq!(known, app(APP));
        let synthetic = b.launch("C:\\Tools\\NewTool.exe").unwrap();
        assert_eq!(synthetic.id, "c:\\tools\\newtool.exe");
        assert_eq!(synthetic.name, "NewTool");
        assert_eq!(synthetic.exe_path, "C:\\Tools\\NewTool.exe");
        assert!(synthetic.is_running);
        assert_eq!(synthetic.pid, None);
        assert_eq!(synthetic.stamp, "");
        // The synthesised app is remembered and returned by list_apps and later launches.
        assert_eq!(b.launch("c:\\tools\\newtool.exe").unwrap(), synthetic);
        assert_eq!(b.list_apps().unwrap().len(), 2);
        assert_eq!(b.launch("   ").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(
            b.recorded_calls(),
            vec![
                "launch(C:/Demo/App.exe)".to_string(),
                "launch(C:\\Tools\\NewTool.exe)".to_string(),
                "launch(c:\\tools\\newtool.exe)".to_string(),
                "list_apps".to_string(),
                "launch(   )".to_string(),
            ]
        );
    }

    #[test]
    fn state_accessors_work_after_construction() {
        let b = FakeBackend::new();
        b.set_apps(vec![app(APP)]);
        b.set_windows(vec![win(WIN, APP)]);
        assert_eq!(b.list_apps().unwrap().len(), 1);
        assert_eq!(b.list_windows().unwrap().len(), 1);
        b.close_poisoned_for_test();
    }

    impl FakeBackend {
        fn close_poisoned_for_test(&self) {
            // Poison the mutex and make sure later calls still work (we recover the inner state).
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _guard = self.state.lock().unwrap();
                panic!("poison");
            }));
            assert_eq!(self.list_windows().unwrap().len(), 1);
        }
    }
}
