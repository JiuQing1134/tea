//! Computer Use (CUA) backend abstraction for Tea.
//!
//! The crate backs Tea's two desktop-control tools:
//! * `computer` — read-only observation: list apps, list windows, screenshot, accessibility tree.
//! * `computer_act` — actions: invoke, set value, select, click, type, press keys, scroll, drag,
//!   move the mouse, show/activate windows, launch applications.
//!
//! Nothing in this crate asks for consent or enforces policy: authorisation (per-executable
//! consent keyed by [`AppInfo::stamp`], revocation) lives in the tool layer that calls a
//! [`CuaBackend`].
//!
//! # Backends
//! * [`WindowsBackend`] (`cfg(windows)`) — Windows 11 implementation built on Win32 (window
//!   enumeration, GDI screenshots, `SendInput` / `PostMessageW` input) and UI Automation for the
//!   accessibility tree and element actions.
//! * [`FakeBackend`] — deterministic in-memory test double that records every call.
//! * [`UnsupportedBackend`] — every method returns [`CuaError::Unsupported`]; this is what
//!   [`default_backend`] returns on non-Windows platforms.
//!
//! # Conventions
//! * Window ids are opaque strings (on Windows `"0x{:08x}"` around the `HWND`).
//! * Coordinates passed to a [`CuaBackend`] are **window-relative client pixels**; backends
//!   convert them to screen coordinates where the OS requires it.
//! * `use_system_input = true` injects real input through `SendInput` / the cursor (works with
//!   any app and triggers hover and focus); `false` posts synthetic window messages straight to
//!   the target window (no cursor movement, works in the background, but apps that require real
//!   input — including some WinUI/UWP surfaces — ignore it).
//! * Every public data type is `serde`-serialisable so the tool layer can hand results to the
//!   model as JSON.

mod fake;
mod keys;
mod picture;
mod png;
mod unsupported;
#[cfg(windows)]
mod windows;

pub use fake::FakeBackend;
pub use keys::{canonical_key, NAMED_KEYS};
pub use picture::{client_position, picture_size};
pub use png::encode_rgba_png;
pub use unsupported::UnsupportedBackend;
#[cfg(windows)]
pub use windows::WindowsBackend;

use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;

/// Errors returned by [`CuaBackend`] operations.
///
/// Use [`CuaError::code`] for the stable machine-readable code (`"APP_NOT_FOUND"`, …) that the
/// tool layer and the model see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CuaError {
    /// The requested application is not running, or its executable does not exist.
    AppNotFound(String),
    /// The window id is unknown, closed, or no longer valid.
    WindowNotFound(String),
    /// The caller supplied invalid arguments (bad key name, missing coordinates, unknown element
    /// id, out-of-range scroll amount, …).
    InvalidArgs(String),
    /// The operation is not supported on this platform or for this target (for example
    /// `launch` with a bare application name on Windows).
    Unsupported(String),
    /// Capturing or PNG-encoding a window screenshot failed.
    ScreenshotFailed(String),
    /// UI Automation is unavailable, or failed at the infrastructure level (COM, walker, …).
    UiaUnavailable(String),
    /// The operating system or target application rejected the operation (window vanished while
    /// acting on it, `SendInput` blocked by UIPI, element lacks the required pattern, …).
    OperationFailed(String),
    /// The action is not allowed by policy or consent. Reserved for the tool/consent layer;
    /// backends themselves never return this variant.
    NotAllowed(String),
}

impl CuaError {
    /// Stable machine-readable error code for this error.
    ///
    /// | Variant | Code |
    /// |---|---|
    /// | `AppNotFound` | `APP_NOT_FOUND` |
    /// | `WindowNotFound` | `WINDOW_NOT_FOUND` |
    /// | `InvalidArgs` | `INVALID_ARGS` |
    /// | `Unsupported` | `UNSUPPORTED` |
    /// | `ScreenshotFailed` | `SCREENSHOT_FAILED` |
    /// | `UiaUnavailable` | `UIA_UNAVAILABLE` |
    /// | `OperationFailed` | `OPERATION_FAILED` |
    /// | `NotAllowed` | `NOT_ALLOWED` |
    pub fn code(&self) -> &'static str {
        match self {
            CuaError::AppNotFound(_) => "APP_NOT_FOUND",
            CuaError::WindowNotFound(_) => "WINDOW_NOT_FOUND",
            CuaError::InvalidArgs(_) => "INVALID_ARGS",
            CuaError::Unsupported(_) => "UNSUPPORTED",
            CuaError::ScreenshotFailed(_) => "SCREENSHOT_FAILED",
            CuaError::UiaUnavailable(_) => "UIA_UNAVAILABLE",
            CuaError::OperationFailed(_) => "OPERATION_FAILED",
            CuaError::NotAllowed(_) => "NOT_ALLOWED",
        }
    }
}

impl fmt::Display for CuaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CuaError::AppNotFound(m) => write!(f, "app not found: {m}"),
            CuaError::WindowNotFound(m) => write!(f, "window not found: {m}"),
            CuaError::InvalidArgs(m) => write!(f, "invalid arguments: {m}"),
            CuaError::Unsupported(m) => write!(f, "unsupported: {m}"),
            CuaError::ScreenshotFailed(m) => write!(f, "screenshot failed: {m}"),
            CuaError::UiaUnavailable(m) => write!(f, "UI Automation unavailable: {m}"),
            CuaError::OperationFailed(m) => write!(f, "operation failed: {m}"),
            CuaError::NotAllowed(m) => write!(f, "not allowed: {m}"),
        }
    }
}

impl std::error::Error for CuaError {}

/// An application that owns at least one top-level window, or one returned by
/// [`CuaBackend::launch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    /// Canonical application id: the lowercase executable path (Windows: `\` separators).
    pub id: String,
    /// Display name derived from the executable file stem (for example `"notepad"`).
    pub name: String,
    /// Executable path as reported by the OS (original case).
    pub exe_path: String,
    /// Whether a process for this application is currently running.
    pub is_running: bool,
    /// Process id of a running instance, when known.
    pub pid: Option<u32>,
    /// Executable fingerprint `"<file size>:<mtime unix secs>"`, or `""` when unknown.
    ///
    /// Consent is granted per `(id, stamp)` pair: a changed stamp means the executable on disk
    /// was replaced and the user must be asked again.
    pub stamp: String,
}

/// A top-level window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    /// Opaque window identifier (Windows: `"0x00010202"` style hex `HWND`).
    pub window_id: String,
    /// Window title (may be empty).
    pub title: String,
    /// Window class name (for example `"Notepad"`, `"Chrome_WidgetWin_1"`).
    pub class: String,
    /// Id of the owning application; matches [`AppInfo::id`].
    pub app_id: String,
    /// Process id of the owning process, when known.
    pub pid: Option<u32>,
    /// Bounding rectangle in screen pixels: `[left, top, right, bottom]`.
    ///
    /// For minimized windows this is the off-screen placeholder rectangle Windows reports
    /// (large negative coordinates); check `minimized` before using it.
    pub rect: [i32; 4],
    /// Client area size in pixels: `[width, height]`.
    pub client_size: [u32; 2],
    /// Whether the window is minimized (`IsIconic`).
    pub minimized: bool,
    /// Whether the window is visible. Backends only list visible windows, so this is normally
    /// `true`.
    pub visible: bool,
}

/// A PNG screenshot of a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Screenshot {
    /// PNG of the client area, possibly downscaled for the model.
    ///
    /// Serialise metadata (or base64-encode `png`) for tool results; the byte array is large.
    pub png: Vec<u8>,
    /// Encoded image width in pixels.
    pub width: u32,
    /// Encoded image height in pixels.
    pub height: u32,
    /// Window this screenshot belongs to.
    pub window_id: String,
    /// Original client rectangle in screen pixels: `[left, top, right, bottom]`.
    pub window_rect: [i32; 4],
}

/// One node of a window's accessibility tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxNode {
    /// Opaque element id, unique within the window's most recent [`CuaBackend::read_tree`]
    /// result (for example `"e-1"`).
    pub element_id: String,
    /// Lowercase control role, for example `"button"`, `"edit"`, `"text"`, `"listitem"`,
    /// `"pane"`, `"window"`, `"document"` (unknown control types map to `"custom"`).
    pub role: String,
    /// Accessible name.
    pub name: String,
    /// Current value for controls that expose a value pattern (edit boxes, combo boxes, …).
    #[serde(default)]
    pub value: Option<String>,
    /// Automation id when the application sets one.
    #[serde(default)]
    pub automation_id: Option<String>,
    /// Bounding rectangle in screen pixels `[left, top, right, bottom]`, when reported.
    #[serde(default)]
    pub bounds: Option<[f64; 4]>,
    /// Whether the control is enabled.
    pub enabled: bool,
    /// Child nodes, in tree order.
    #[serde(default)]
    pub children: Vec<AxNode>,
}

/// Result of [`CuaBackend::read_tree`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxTree {
    /// Window the tree was read from.
    pub window_id: String,
    /// Root nodes. Windows normally yields the single window root; empty when unreadable or when
    /// `max_elements` is 0.
    pub roots: Vec<AxNode>,
    /// Total number of nodes in `roots` (including all descendants).
    pub node_count: usize,
    /// `true` when at least one element was not emitted because `max_elements` or `max_depth`
    /// was reached.
    pub truncated: bool,
    /// `true` when the window exists but its accessibility tree could not be read at all (for
    /// example a protected or not-yet-ready surface). `roots` is empty in that case.
    pub unreadable: bool,
}

/// Limits for [`CuaBackend::read_tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TreeOpts {
    /// Maximum number of nodes to emit (default `2000`). `0` yields an empty tree.
    ///
    /// Backends may clamp very large values; [`crate::WindowsBackend`] caps this at 10 000.
    pub max_elements: usize,
    /// Maximum depth below the window root (default `25`). The root sits at depth 0, so `0`
    /// returns only the root node.
    ///
    /// Backends may clamp very large values; [`crate::WindowsBackend`] caps this at 64.
    pub max_depth: usize,
}

impl Default for TreeOpts {
    fn default() -> Self {
        Self { max_elements: 2000, max_depth: 25 }
    }
}

/// Mouse button used by [`CuaBackend::click`] and [`CuaBackend::drag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    /// Primary (left) button.
    Left,
    /// Secondary (right) button.
    Right,
    /// Auxiliary (middle) button.
    Middle,
}

impl MouseButton {
    /// Lowercase name (`"left"`, `"right"`, `"middle"`).
    pub fn as_str(self) -> &'static str {
        match self {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
        }
    }
}

/// Keyboard modifier held during a [`KeyPress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyModifier {
    /// Control.
    Ctrl,
    /// Shift.
    Shift,
    /// Alt / Menu.
    Alt,
    /// Windows / Super key.
    Win,
}

impl KeyModifier {
    /// Lowercase name (`"ctrl"`, `"shift"`, `"alt"`, `"win"`).
    pub fn as_str(self) -> &'static str {
        match self {
            KeyModifier::Ctrl => "ctrl",
            KeyModifier::Shift => "shift",
            KeyModifier::Alt => "alt",
            KeyModifier::Win => "win",
        }
    }
}

/// A key press with optional modifiers, passed to [`CuaBackend::press_key`].
///
/// `key` is either one of [`NAMED_KEYS`] (`"enter"`, `"esc"`, `"pageup"`, `"f1"`…`"f12"`, …) or
/// a single ASCII letter (`"a"`–`"z"`) or digit (`"0"`–`"9"`). Case and surrounding whitespace
/// are ignored by the backends (see [`canonical_key`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyPress {
    /// Key name (case-insensitive).
    pub key: String,
    /// Modifiers held down while `key` is pressed, in press order (duplicates are ignored).
    #[serde(default)]
    pub modifiers: Vec<KeyModifier>,
}

impl KeyPress {
    /// Create a key press without modifiers.
    pub fn new(key: impl Into<String>) -> Self {
        Self { key: key.into(), modifiers: Vec::new() }
    }

    /// Create a key press with modifiers.
    pub fn with_modifiers(key: impl Into<String>, modifiers: impl IntoIterator<Item = KeyModifier>) -> Self {
        Self { key: key.into(), modifiers: modifiers.into_iter().collect() }
    }

    /// Parse a `+`-separated key combo such as `"ctrl+shift+t"` or `"enter"`.
    ///
    /// Modifier names are `ctrl`/`control`, `shift`, `alt` and `win`/`meta`/`super`
    /// (case-insensitive); duplicates are dropped. The final segment must be a valid key name
    /// (validated with [`canonical_key`]).
    pub fn parse(spec: &str) -> Result<KeyPress, CuaError> {
        let parts: Vec<&str> = spec.split('+').map(str::trim).collect();
        let Some((key_part, modifier_parts)) = parts.split_last() else {
            return Err(CuaError::InvalidArgs("empty key combination".to_string()));
        };
        let mut modifiers = Vec::new();
        for part in modifier_parts {
            let modifier = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => KeyModifier::Ctrl,
                "shift" => KeyModifier::Shift,
                "alt" => KeyModifier::Alt,
                "win" | "meta" | "super" => KeyModifier::Win,
                _ => return Err(CuaError::InvalidArgs(format!("`{part}` is not a modifier (expected ctrl, shift, alt or win) in key combination `{spec}`"))),
            };
            if !modifiers.contains(&modifier) {
                modifiers.push(modifier);
            }
        }
        let key = canonical_key(key_part)?;
        Ok(KeyPress { key, modifiers })
    }
}

/// Abstraction over a desktop automation backend.
///
/// All methods are synchronous and may block for a short time (UI Automation walks, window
/// activation polling, launch probing). Implementations must be cheap to share across threads
/// (`Send + Sync`) and are typically used through `Arc<dyn CuaBackend>`.
///
/// # Coordinates
/// Every `x`/`y` pair in this trait is a **window-relative client coordinate** in pixels
/// (origin at the top-left of the window's client area).
///
/// # Errors
/// * Window-scoped methods return [`CuaError::WindowNotFound`] for unknown or closed windows and
///   [`CuaError::InvalidArgs`] for a malformed window id.
/// * Element-scoped methods return [`CuaError::InvalidArgs`] for element ids that are not in the
///   most recent [`CuaBackend::read_tree`] result for that window.
pub trait CuaBackend: Send + Sync {
    /// List running applications that own at least one top-level window, sorted by [`AppInfo::id`].
    fn list_apps(&self) -> Result<Vec<AppInfo>, CuaError>;

    /// List visible top-level windows in front-to-back (Z) order.
    fn list_windows(&self) -> Result<Vec<WindowInfo>, CuaError>;

    /// List the top-level windows belonging to `app_id` (canonical or original-case exe path).
    ///
    /// Returns [`CuaError::AppNotFound`] when no listed top-level window belongs to the app.
    fn app_windows(&self, app_id: &str) -> Result<Vec<WindowInfo>, CuaError>;

    /// Size of the client area in pixels: `[width, height]`.
    fn client_size(&self, window_id: &str) -> Result<[u32; 2], CuaError>;

    /// Capture the client area as a PNG with the same origin as pointer actions.
    /// See [`client_position`] for the position in the window that belongs to one in the picture.
    fn screenshot(&self, window_id: &str) -> Result<Screenshot, CuaError>;

    /// Read the window's accessibility tree, populating the backend's element cache for `invoke`,
    /// `set_value`, `select` and element-targeted `click`.
    fn read_tree(&self, window_id: &str, opts: &TreeOpts) -> Result<AxTree, CuaError>;

    /// Activate the cached element through `InvokePattern` (falling back to the legacy default
    /// action).
    fn invoke(&self, window_id: &str, element_id: &str) -> Result<(), CuaError>;

    /// Set the cached element's value through `ValuePattern`.
    fn set_value(&self, window_id: &str, element_id: &str, value: &str) -> Result<(), CuaError>;

    /// Select the cached element through `SelectionItemPattern`.
    fn select(&self, window_id: &str, element_id: &str) -> Result<(), CuaError>;

    /// Click a window at client coordinates `(x, y)` or on an accessibility element.
    ///
    /// * When `element_id` is given and cached, a plain left single click first tries the
    ///   element's invoke / default action, then falls back to clicking the centre of its bounds.
    /// * Otherwise `x` and `y` must both be provided.
    /// * `count` 0 or 1 is a single click, 2 is a double click; larger values are rejected with
    ///   [`CuaError::InvalidArgs`].
    fn click(
        &self,
        window_id: &str,
        x: Option<i32>,
        y: Option<i32>,
        element_id: Option<&str>,
        button: MouseButton,
        count: u8,
        use_system_input: bool,
    ) -> Result<(), CuaError>;

    /// Type text.
    ///
    /// With `use_system_input = true` the text is injected as Unicode keyboard input into
    /// whatever currently has keyboard focus (`window_id` is validated when given, but does not
    /// redirect focus). With `use_system_input = false`, `window_id` is required and the text is
    /// posted to that window as character messages.
    fn type_text(&self, window_id: Option<&str>, text: &str, use_system_input: bool) -> Result<(), CuaError>;

    /// Press a key (with optional modifiers).
    ///
    /// With `use_system_input = true` the key goes to the foreground window; `window_id` is
    /// validated when given. With `use_system_input = false`, `window_id` is required and key
    /// messages are posted to it.
    fn press_key(&self, window_id: Option<&str>, key: &KeyPress, use_system_input: bool) -> Result<(), CuaError>;

    /// Scroll the wheel at client position `(x, y)`.
    ///
    /// `delta_y` is in wheel notches: positive scrolls down, negative scrolls up; accepted range
    /// is `-100..=100` and `0` is rejected with [`CuaError::InvalidArgs`].
    fn scroll(&self, window_id: &str, x: i32, y: i32, delta_y: i32, use_system_input: bool) -> Result<(), CuaError>;

    /// Drag with `button` from client point `from` to client point `to` (interpolated).
    fn drag(&self, window_id: &str, from: (i32, i32), to: (i32, i32), button: MouseButton, use_system_input: bool) -> Result<(), CuaError>;

    /// Move the pointer to client position `(x, y)`.
    fn mouse_move(&self, window_id: &str, x: i32, y: i32, use_system_input: bool) -> Result<(), CuaError>;

    /// Restore the window if minimized, otherwise show it without activating it.
    fn show(&self, window_id: &str) -> Result<(), CuaError>;

    /// Restore (if minimized), show and try to bring the window to the foreground.
    ///
    /// Best effort: Windows' foreground lock can keep another window in front; the call still
    /// succeeds when the window exists and was restored/raised.
    fn activate(&self, window_id: &str) -> Result<(), CuaError>;

    /// Launch an application.
    ///
    /// `target` is an executable path (absolute on Windows) or the [`AppInfo::id`] of an
    /// already-running application (which is then returned as-is). Launching is detached from
    /// Tea (no console window, no inherited handles). The returned [`AppInfo`] reports
    /// `is_running: false` when the new process exited before a window appeared.
    fn launch(&self, target: &str) -> Result<AppInfo, CuaError>;
}

/// Create the default backend for the current platform.
///
/// On Windows this is a [`WindowsBackend`] (falling back to [`UnsupportedBackend`] only if the
/// backend cannot be constructed); on every other platform it is [`UnsupportedBackend`], whose
/// methods all return [`CuaError::Unsupported`].
pub fn default_backend() -> Arc<dyn CuaBackend> {
    #[cfg(windows)]
    {
        match WindowsBackend::new() {
            Ok(backend) => Arc::new(backend),
            Err(_) => Arc::new(UnsupportedBackend),
        }
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedBackend)
    }
}

/// Normalise an application id / executable path for comparison: trim, lowercase, and use
/// backslash separators (canonical form of [`AppInfo::id`]).
pub(crate) fn normalize_app_id(app_id: &str) -> String {
    app_id.trim().replace('/', "\\").to_lowercase()
}

/// Error for element ids that are not in the most recent `read_tree` result for a window.
pub(crate) fn unknown_element_error(element_id: &str) -> CuaError {
    CuaError::InvalidArgs(format!("unknown element id `{element_id}` for this window; call read_tree first"))
}

/// Normalise a click count: `0` and `1` are a single click, `2` is a double click, anything else
/// is rejected.
pub(crate) fn normalize_click_count(count: u8) -> Result<u8, CuaError> {
    match count {
        0 | 1 => Ok(1),
        2 => Ok(2),
        other => Err(CuaError::InvalidArgs(format!("click count must be 1 or 2 (0 means 1), got {other}"))),
    }
}

/// Maximum supported scroll amount in either direction, in wheel notches.
pub(crate) const MAX_SCROLL_NOTCHES: i32 = 100;

/// Validate a scroll amount in wheel notches: non-zero and within `-100..=100`.
pub(crate) fn validate_scroll_delta(delta_y: i32) -> Result<i32, CuaError> {
    if delta_y == 0 {
        return Err(CuaError::InvalidArgs("delta_y must be non-zero".to_string()));
    }
    if !(-MAX_SCROLL_NOTCHES..=MAX_SCROLL_NOTCHES).contains(&delta_y) {
        return Err(CuaError::InvalidArgs(format!("delta_y {delta_y} is out of range; expected -{MAX_SCROLL_NOTCHES}..={MAX_SCROLL_NOTCHES} wheel notches")));
    }
    Ok(delta_y)
}

/// Derive a display name from an executable path: the file stem, or the final path segment when
/// there is no stem, or the whole input when it ends in a separator.
pub(crate) fn exe_stem(path: &str) -> String {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = match file.rfind('.') {
        Some(idx) if idx > 0 => &file[..idx],
        _ => file,
    };
    if stem.is_empty() {
        path.to_string()
    } else {
        stem.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_are_stable() {
        let cases: [(CuaError, &str); 8] = [
            (CuaError::AppNotFound("a".into()), "APP_NOT_FOUND"),
            (CuaError::WindowNotFound("0x1".into()), "WINDOW_NOT_FOUND"),
            (CuaError::InvalidArgs("bad".into()), "INVALID_ARGS"),
            (CuaError::Unsupported("nope".into()), "UNSUPPORTED"),
            (CuaError::ScreenshotFailed("black".into()), "SCREENSHOT_FAILED"),
            (CuaError::UiaUnavailable("com".into()), "UIA_UNAVAILABLE"),
            (CuaError::OperationFailed("denied".into()), "OPERATION_FAILED"),
            (CuaError::NotAllowed("consent".into()), "NOT_ALLOWED"),
        ];
        for (err, code) in cases {
            assert_eq!(err.code(), code);
            assert!(!err.to_string().is_empty());
        }
        // Display includes the detail payload.
        assert!(CuaError::WindowNotFound("0xdead".into()).to_string().contains("0xdead"));
        // Usable as a std error.
        let _: Box<dyn std::error::Error> = Box::new(CuaError::Unsupported("x".into()));
    }

    #[test]
    fn tree_opts_defaults_and_serde() {
        let opts = TreeOpts::default();
        assert_eq!(opts.max_elements, 2000);
        assert_eq!(opts.max_depth, 25);
        // Missing fields fall back to the defaults.
        let partial: TreeOpts = serde_json::from_str(r#"{"max_elements": 5}"#).expect("valid json");
        assert_eq!(partial, TreeOpts { max_elements: 5, max_depth: 25 });
        let round = serde_json::to_string(&opts).expect("serialise");
        assert_eq!(serde_json::from_str::<TreeOpts>(&round).expect("deserialise"), opts);
    }

    #[test]
    fn mouse_button_and_modifier_serde_names() {
        assert_eq!(serde_json::to_string(&MouseButton::Left).unwrap(), "\"left\"");
        assert_eq!(serde_json::to_string(&MouseButton::Middle).unwrap(), "\"middle\"");
        assert_eq!(serde_json::to_string(&KeyModifier::Ctrl).unwrap(), "\"ctrl\"");
        assert_eq!(serde_json::to_string(&KeyModifier::Win).unwrap(), "\"win\"");
        let b: MouseButton = serde_json::from_str("\"right\"").unwrap();
        assert_eq!(b, MouseButton::Right);
        assert_eq!(b.as_str(), "right");
        assert_eq!(KeyModifier::Shift.as_str(), "shift");
    }

    #[test]
    fn app_and_window_info_serde_roundtrip() {
        let app = AppInfo {
            id: "c:\\windows\\notepad.exe".into(),
            name: "notepad".into(),
            exe_path: "C:\\Windows\\notepad.exe".into(),
            is_running: true,
            pid: Some(42),
            stamp: "123:1700000000".into(),
        };
        let json = serde_json::to_string(&app).unwrap();
        assert_eq!(serde_json::from_str::<AppInfo>(&json).unwrap(), app);

        let win = WindowInfo {
            window_id: "0x00010202".into(),
            title: "Untitled - Notepad".into(),
            class: "Notepad".into(),
            app_id: app.id.clone(),
            pid: Some(42),
            rect: [10, 20, 810, 620],
            client_size: [784, 561],
            minimized: false,
            visible: true,
        };
        let json = serde_json::to_string(&win).unwrap();
        assert_eq!(serde_json::from_str::<WindowInfo>(&json).unwrap(), win);
    }

    #[test]
    fn ax_tree_serde_roundtrip() {
        let leaf = AxNode {
            element_id: "e-2".into(),
            role: "edit".into(),
            name: "Search".into(),
            value: Some(String::new()),
            automation_id: Some("search-box".into()),
            bounds: Some([1.0, 2.0, 30.5, 12.25]),
            enabled: true,
            children: Vec::new(),
        };
        let root = AxNode {
            element_id: "e-1".into(),
            role: "window".into(),
            name: "App".into(),
            value: None,
            automation_id: None,
            bounds: Some([0.0, 0.0, 100.0, 100.0]),
            enabled: true,
            children: vec![leaf],
        };
        let tree = AxTree { window_id: "0x1".into(), roots: vec![root], node_count: 2, truncated: false, unreadable: false };
        let json = serde_json::to_string(&tree).unwrap();
        assert_eq!(serde_json::from_str::<AxTree>(&json).unwrap(), tree);
    }

    #[test]
    fn key_press_constructors() {
        let k = KeyPress::new("Enter");
        assert_eq!(k.key, "Enter");
        assert!(k.modifiers.is_empty());
        let k = KeyPress::with_modifiers("t", [KeyModifier::Ctrl, KeyModifier::Shift]);
        assert_eq!(k.key, "t");
        assert_eq!(k.modifiers, vec![KeyModifier::Ctrl, KeyModifier::Shift]);
        let parsed: KeyPress = serde_json::from_str(r#"{"key":"c","modifiers":["ctrl"]}"#).unwrap();
        assert_eq!(parsed, KeyPress::with_modifiers("c", [KeyModifier::Ctrl]));
        let plain: KeyPress = serde_json::from_str(r#"{"key":"c"}"#).unwrap();
        assert!(plain.modifiers.is_empty());
    }

    #[test]
    fn app_id_normalisation() {
        assert_eq!(normalize_app_id("  C:/Windows/Notepad.EXE "), "c:\\windows\\notepad.exe");
        assert_eq!(normalize_app_id("C:\\Windows\\notepad.exe"), "c:\\windows\\notepad.exe");
        assert_eq!(normalize_app_id(""), "");
    }

    #[test]
    fn click_count_normalisation() {
        assert_eq!(normalize_click_count(0), Ok(1));
        assert_eq!(normalize_click_count(1), Ok(1));
        assert_eq!(normalize_click_count(2), Ok(2));
        for bad in [3u8, 4, 255] {
            let err = normalize_click_count(bad).expect_err("must reject");
            assert_eq!(err.code(), "INVALID_ARGS");
        }
    }

    #[test]
    fn scroll_delta_validation() {
        assert_eq!(validate_scroll_delta(1), Ok(1));
        assert_eq!(validate_scroll_delta(-100), Ok(-100));
        assert_eq!(validate_scroll_delta(100), Ok(100));
        for bad in [0, 101, -101, i32::MAX, i32::MIN] {
            let err = validate_scroll_delta(bad).expect_err("must reject");
            assert_eq!(err.code(), "INVALID_ARGS", "delta {bad}");
        }
    }

    #[test]
    fn unknown_element_error_is_invalid_args() {
        let err = unknown_element_error("e-9");
        assert_eq!(err.code(), "INVALID_ARGS");
        assert!(err.to_string().contains("e-9"));
        assert!(err.to_string().contains("read_tree"));
    }

    #[test]
    fn exe_stem_examples() {
        assert_eq!(exe_stem("C:\\Windows\\System32\\notepad.exe"), "notepad");
        assert_eq!(exe_stem("C:\\Program Files\\App\\MY.APP.EXE"), "MY.APP");
        assert_eq!(exe_stem("/usr/bin/bash"), "bash");
        assert_eq!(exe_stem("plain"), "plain");
        assert_eq!(exe_stem(".hidden"), ".hidden");
        assert_eq!(exe_stem("C:\\trailing\\"), "C:\\trailing\\");
    }

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn backends_are_send_and_sync() {
        assert_send_sync::<FakeBackend>();
        assert_send_sync::<UnsupportedBackend>();
        #[cfg(windows)]
        assert_send_sync::<WindowsBackend>();
        // `default_backend` returns a shareable trait object.
        let backend: Arc<dyn CuaBackend> = default_backend();
        let cloned = Arc::clone(&backend);
        assert!(Arc::strong_count(&backend) == 2);
        drop(cloned);
    }
}
