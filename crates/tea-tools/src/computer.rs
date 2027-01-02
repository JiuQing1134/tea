//! Computer Use (CUA) model tools: `computer` (observe) and `computer_act` (act).
//!
//! Both tools wrap a [`tea_cua::CuaBackend`] and enforce the consent model
//! defined by [`tea_config::cua`]:
//!
//! * The tools are disabled until `enabled: true` is set in
//!   `<config dir>/cua_config.json`.
//! * Every window-scoped action (observation as well as input) requires an
//!   application consent for the owning executable path at its current
//!   executable stamp (`AppInfo::stamp`). A persisted `allow` grant (written
//!   when the user picks "Allow always") skips the prompt; a changed stamp
//!   invalidates the grant and asks again. Session grants live in a shared
//!   in-memory store, so `computer` and `computer_act` created by
//!   [`computer_tools_for`] share "Allow for session" decisions.
//! * Real mouse/keyboard injection (`use_system_input: true`) additionally
//!   requires `allow_system_input: true`; otherwise the action fails with
//!   `SYSTEM_INPUT_DISABLED` before any consent prompt or input is sent. It
//!   also requires a session-level system-input approval (recorded when the
//!   user answers `AllowSession`/`AllowAlways` to a system-input prompt). The
//!   session `"system_input"` key only satisfies that extra requirement for an
//!   application that is itself consented; it never replaces per-application
//!   consent.
//!
//! Session events emitted through `ctx.events` (only when an emitter is set):
//!
//! * `cua/action` — `{"action", "app_id"?, "window_id"?, "args_preview"}` before
//!   the backend action runs (arguments redacted with
//!   [`tea_protocol::redact_secrets`] and truncated to 120 chars).
//! * `cua/consent` — `{"app_id", "app_name", "decision"}` after the user
//!   answered an interactive prompt.
//! * `cua/denied` — `{"action", "ok": false, "error": "APP_ACCESS_DENIED" |
//!   "SYSTEM_INPUT_DISABLED", ...}` when consent/policy blocks the action.
//! * `cua/dispatched` — `{"action", "ok": true}` or
//!   `{"action", "ok": false, "error": "<CODE>"}` after the action.
//! * `cua/screenshot` — `{"call_id", "path", "width", "height", "window_id"}`
//!   after a screenshot PNG was saved. Side-channel used by the kernel and
//!   session projection to attach the image to the matching tool result
//!   without changing the `ToolResult` struct.
//!
//! Errors returned to the model always start with a stable code
//! (`APP_ACCESS_DENIED: ...`, `SYSTEM_INPUT_DISABLED: ...`,
//! `WINDOW_NOT_FOUND: ...`, `UIA_UNAVAILABLE: ...`, ...).

use crate::consent::{ConsentDecision, ConsentRequest};
use crate::tool::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_config::cua::{cua_config_path_in, effective_grant, grant_app, load_cua_config_in, update_cua_config_in, CuaConfig};
use tea_cua::{client_position, picture_size, AppInfo, AxNode, AxTree, CuaBackend, CuaError, KeyModifier, KeyPress, MouseButton, TreeOpts, WindowInfo};
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

/// Actions accepted by the `computer` (observation) tool.
pub const OBSERVE_ACTIONS: &[&str] = &["list_apps", "list_windows", "screenshot", "read_tree"];
/// Actions accepted by the `computer_act` (action) tool.
pub const ACT_ACTIONS: &[&str] = &["invoke", "set_value", "select", "click", "type", "press_key", "scroll", "drag", "mouse_move", "show", "activate", "launch"];

/// Maximum characters of formatted accessibility tree returned inline.
pub const MAX_TREE_CHARS: usize = 12_000;
/// Maximum characters of `args_preview` in `cua/action` events.
pub const MAX_ARGS_PREVIEW_CHARS: usize = 120;
/// Session-consent store key reserved for session-wide system-input approval.
const SYSTEM_INPUT_SESSION_KEY: &str = "system_input";

#[derive(Default)]
struct ComputerSession {
    /// Session consent keys: app id plus stamp, or `"system_input"`.
    grants: HashSet<String>,
    /// Client sizes at capture time, keyed by window id.
    captures: HashMap<String, [u32; 2]>,
}

type SessionStore = Arc<Mutex<ComputerSession>>;

/// `computer` — observe local desktop applications, windows, accessibility
/// trees and screenshots.
#[derive(Clone)]
pub struct ComputerTool {
    backend: Arc<dyn CuaBackend>,
    session: SessionStore,
    config_dir: Option<PathBuf>,
}

/// `computer_act` — act on local desktop windows/applications.
#[derive(Clone)]
pub struct ComputerActTool {
    backend: Arc<dyn CuaBackend>,
    session: SessionStore,
    config_dir: Option<PathBuf>,
}

impl ComputerTool {
    /// Build an observing tool over `backend` with an explicit config dir
    /// override (`None` resolves `tea_config::default_config_dir()` at call
    /// time). For tests; production uses [`Default`] or [`computer_tools_for`].
    pub fn with_backend(backend: Arc<dyn CuaBackend>, config_dir: Option<PathBuf>) -> Self {
        Self { backend, session: SessionStore::default(), config_dir }
    }
}

impl Default for ComputerTool {
    fn default() -> Self {
        Self::with_backend(tea_cua::default_backend(), None)
    }
}

impl ComputerActTool {
    /// Build an acting tool over `backend` with an explicit config dir
    /// override (`None` resolves `tea_config::default_config_dir()` at call
    /// time). For tests; production uses [`Default`] or [`computer_tools_for`].
    pub fn with_backend(backend: Arc<dyn CuaBackend>, config_dir: Option<PathBuf>) -> Self {
        Self { backend, session: SessionStore::default(), config_dir }
    }
}

impl Default for ComputerActTool {
    fn default() -> Self {
        Self::with_backend(tea_cua::default_backend(), None)
    }
}

/// Build the `computer` / `computer_act` pair sharing one backend, one config
/// dir override and one session-consent store ("Allow for session" granted in
/// one tool applies to the other).
pub fn computer_tools_for(backend: Arc<dyn CuaBackend>, config_dir: Option<PathBuf>) -> (Arc<ComputerTool>, Arc<ComputerActTool>) {
    let session: SessionStore = SessionStore::default();
    let observe = Arc::new(ComputerTool { backend: backend.clone(), session: session.clone(), config_dir: config_dir.clone() });
    let act = Arc::new(ComputerActTool { backend, session, config_dir });
    (observe, act)
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn emit(ctx: &ToolCtx, kind: &str, data: Value) {
    if let Some(events) = &ctx.events {
        events(kind, data);
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Redacted, length-capped one-line summary of the call arguments.
fn args_preview(args: &Value) -> String {
    let raw = serde_json::to_string(args).unwrap_or_default();
    let redacted = tea_protocol::redact_secrets(&raw);
    truncate_chars(&redacted, MAX_ARGS_PREVIEW_CHARS)
}

fn emit_action(ctx: &ToolCtx, action: &str, app_id: Option<&str>, window_id: Option<&str>, args: &Value) {
    let mut data = serde_json::Map::new();
    data.insert("action".into(), json!(action));
    if let Some(app) = app_id.filter(|s| !s.is_empty()) {
        data.insert("app_id".into(), json!(app));
    }
    if let Some(win) = window_id.filter(|s| !s.is_empty()) {
        data.insert("window_id".into(), json!(win));
    }
    data.insert("args_preview".into(), json!(args_preview(args)));
    emit(ctx, "cua/action", Value::Object(data));
}

fn emit_dispatched_ok(ctx: &ToolCtx, action: &str) {
    emit(ctx, "cua/dispatched", json!({"action": action, "ok": true}));
}

fn emit_dispatched_err(ctx: &ToolCtx, action: &str, code: &str) {
    emit(ctx, "cua/dispatched", json!({"action": action, "ok": false, "error": code}));
}

#[allow(clippy::too_many_arguments)]
fn emit_denied(ctx: &ToolCtx, action: &str, error: &str, app_id: Option<&str>, app_name: Option<&str>, window_id: Option<&str>) {
    let mut data = serde_json::Map::new();
    data.insert("action".into(), json!(action));
    data.insert("ok".into(), json!(false));
    data.insert("error".into(), json!(error));
    if let Some(app) = app_id.filter(|s| !s.is_empty()) {
        data.insert("app_id".into(), json!(app));
    }
    if let Some(name) = app_name.filter(|s| !s.is_empty()) {
        data.insert("app_name".into(), json!(name));
    }
    if let Some(win) = window_id.filter(|s| !s.is_empty()) {
        data.insert("window_id".into(), json!(win));
    }
    emit(ctx, "cua/denied", Value::Object(data));
}

fn fail_cua(call_id: &str, ctx: &ToolCtx, action: &str, err: &CuaError) -> ToolResult {
    emit_dispatched_err(ctx, action, err.code());
    ToolResult::error(call_id, format!("{}: {}", err.code(), err))
}

fn disabled_error(call_id: &str, cfg_path: &Path) -> ToolResult {
    ToolResult::error(
        call_id,
        format!("computer use is disabled: set enabled=true in {} (or Settings -> Tools -> Computer Use once wired)", cfg_path.display()),
    )
}

/// Canonical test of the incoming `action` argument.
fn parse_action(args: &Value, allowed: &[&str], tool: &str) -> Result<String, String> {
    let Some(raw) = args.get("action").and_then(Value::as_str) else {
        return Err(format!("missing required parameter `action` for tool `{tool}` (expected one of: {})", allowed.join(", ")));
    };
    let action = raw.trim();
    if action.is_empty() {
        return Err(format!("`action` must not be empty for tool `{tool}` (expected one of: {})", allowed.join(", ")));
    }
    if !allowed.contains(&action) {
        return Err(format!("unknown action `{action}` for tool `{tool}` (expected one of: {})", allowed.join(", ")));
    }
    Ok(action.to_string())
}

fn opt_trimmed_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn parse_opt_i32(args: &Value, key: &str) -> Result<Option<i32>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v.as_i64().ok_or_else(|| format!("`{key}` must be an integer"))?;
            i32::try_from(n).map(Some).map_err(|_| format!("`{key}` is out of range for a 32-bit integer"))
        }
    }
}

fn parse_opt_u32(args: &Value, key: &str) -> Result<Option<u32>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v.as_i64().ok_or_else(|| format!("`{key}` must be an integer"))?;
            u32::try_from(n).map(Some).map_err(|_| format!("`{key}` must be a non-negative integer"))
        }
    }
}

// ---------------------------------------------------------------------------
// Application identity + consent
// ---------------------------------------------------------------------------

/// The application a window/action belongs to, in the shape needed for
/// consent: canonical app id (lowercase executable path), display name and
/// executable stamp.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AppTarget {
    app_id: String,
    app_name: String,
    stamp: String,
    client_size: Option<[u32; 2]>,
}

/// Canonical application id: trim, lowercase and backslash separators
/// (matches `tea_cua::AppInfo::id` on Windows).
fn normalize_app_id(app_id: &str) -> String {
    app_id.trim().replace('/', "\\").to_lowercase()
}

/// Executable file stem (mirrors the display-name rule of `tea_cua`).
fn exe_stem(path: &str) -> String {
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

/// Executable fingerprint `"<size>:<mtime unix secs>:<sha256 hex>"` (`""` when
/// the file does not exist, cannot be stat'ed, or cannot be read) — identical
/// to `tea_cua`'s Windows backend format. Hashing the bytes guarantees a
/// same-size, same-mtime replacement changes the stamp (INV-B-21); files up to
/// 1 MiB are hashed in full and larger binaries use evenly spaced 32 KiB
/// windows so listing running apps stays quick.
fn file_stamp(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return String::new();
    };
    let Ok(modified) = meta.modified() else {
        return String::new();
    };
    let secs = modified.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let Some(hash) = content_digest(path, meta.len()) else {
        return String::new();
    };
    format!("{}:{}:{}", meta.len(), secs, hash)
}

/// Bytes hashed from the start/middle/end region of files larger than
/// [`FULL_HASH_LIMIT`] (full content is hashed for smaller files).
const FULL_HASH_LIMIT: u64 = 1024 * 1024;
const SAMPLE_WINDOW: usize = 32 * 1024;
const SAMPLE_COUNT: u64 = 8;

fn content_digest(path: &Path, len: u64) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(len.to_le_bytes());
    if len <= FULL_HASH_LIMIT {
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
    } else {
        let window = SAMPLE_WINDOW as u64;
        let step = (len - window) / (SAMPLE_COUNT - 1);
        let mut buf = vec![0u8; SAMPLE_WINDOW];
        for i in 0..SAMPLE_COUNT {
            file.seek(SeekFrom::Start(step * i)).ok()?;
            let mut filled = 0;
            while filled < buf.len() {
                let n = file.read(&mut buf[filled..]).ok()?;
                if n == 0 {
                    return None;
                }
                filled += n;
            }
            hasher.update(&buf);
        }
    }
    let digest = hasher.finalize();
    let mut hash = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hash, "{byte:02x}");
    }
    Some(hash)
}

fn app_name_of(app: &AppInfo, fallback_id: &str) -> String {
    let name = app.name.trim();
    if name.is_empty() {
        exe_stem(fallback_id)
    } else {
        name.to_string()
    }
}

fn app_id_of(app: &AppInfo, fallback: &str) -> String {
    if app.id.trim().is_empty() {
        fallback.to_string()
    } else {
        normalize_app_id(&app.id)
    }
}

fn app_matches(app: &AppInfo, wanted: &str) -> bool {
    normalize_app_id(&app.id) == wanted || (!app.exe_path.trim().is_empty() && normalize_app_id(&app.exe_path) == wanted)
}

fn target_from_app(app: &AppInfo, fallback_id: &str) -> AppTarget {
    let app_id = app_id_of(app, fallback_id);
    AppTarget { app_name: app_name_of(app, &app_id), app_id, stamp: app.stamp.clone(), client_size: None }
}

fn app_target_for_window(window: &WindowInfo, apps: &[AppInfo]) -> AppTarget {
    let wanted = normalize_app_id(&window.app_id);
    let mut target = match apps.iter().find(|a| app_matches(a, &wanted)) {
        Some(app) => target_from_app(app, &wanted),
        None => AppTarget { app_name: exe_stem(&wanted), app_id: wanted, stamp: String::new(), client_size: None },
    };
    target.client_size = Some(window.client_size);
    target
}

/// Resolve the application owning `window_id` via `list_windows` + `list_apps`.
///
/// Returns [`CuaError::WindowNotFound`] when the window is gone/unknown. When
/// the window's app is not in `list_apps`, the app id is the window's
/// `app_id`, the display name is derived from the executable file stem and the
/// stamp is empty (no fingerprint available -> consent is per session/prompt).
fn window_to_app(backend: &dyn CuaBackend, window_id: &str) -> Result<AppTarget, CuaError> {
    let windows = backend.list_windows()?;
    let window = windows.iter().find(|w| w.window_id == window_id).ok_or_else(|| CuaError::WindowNotFound(window_id.to_string()))?;
    let apps = backend.list_apps()?;
    Ok(app_target_for_window(window, &apps))
}

/// Resolve the application that system input would reach right now: the
/// first window in front-to-back (Z) order is treated as the foreground
/// window. `Ok(None)` when no window is listed.
fn foreground_app(backend: &dyn CuaBackend) -> Result<Option<AppTarget>, CuaError> {
    let windows = backend.list_windows()?;
    let Some(window) = windows.first() else {
        return Ok(None);
    };
    let apps = backend.list_apps()?;
    Ok(Some(app_target_for_window(window, &apps)))
}

/// Resolve the consent target for a `launch` action: an already-listed
/// application (matching id or exe path) keeps its stamp; otherwise the
/// target is treated as an executable path whose on-disk fingerprint (if the
/// file exists) is used as its stamp.
fn resolve_launch_target(backend: &dyn CuaBackend, target: &str) -> Result<AppTarget, CuaError> {
    let target = target.trim();
    if target.is_empty() {
        return Err(CuaError::InvalidArgs("`launch` requires a non-empty `app` executable path or app id".to_string()));
    }
    let wanted = normalize_app_id(target);
    let apps = backend.list_apps()?;
    if let Some(app) = apps.iter().find(|a| app_matches(a, &wanted)) {
        return Ok(target_from_app(app, &wanted));
    }
    let stamp = file_stamp(Path::new(target));
    Ok(AppTarget { app_id: wanted, app_name: exe_stem(target), stamp, client_size: None })
}

fn session_key(app_id: &str, stamp: &str) -> String {
    format!("{app_id}\u{1f}{stamp}")
}

fn session_has(session: &SessionStore, key: &str) -> bool {
    session.lock().map(|s| s.grants.contains(key)).unwrap_or(false)
}

fn session_insert(session: &SessionStore, key: &str) {
    if let Ok(mut s) = session.lock() {
        s.grants.insert(key.to_string());
    }
}

fn consent_reason(action: &str, window_id: Option<&str>, app_name: &str, use_system_input: bool) -> String {
    let window = window_id.unwrap_or("?");
    let base = match action {
        "launch" => format!("launch the application {app_name}"),
        "screenshot" => format!("capture a screenshot of {app_name} (window {window})"),
        "read_tree" => format!("read the UI Automation tree of {app_name} (window {window})"),
        other => format!("run `{other}` on {app_name} (window {window})"),
    };
    if use_system_input {
        format!("{base} using system mouse/keyboard input (use_system_input)")
    } else {
        base
    }
}

/// Ensure the user approved access to `target` for this call.
///
/// Per-application consent (`(app_id, stamp)`) is always required. A
/// session-level `"system_input"` grant only satisfies the additional
/// system-input requirement for an application that is itself consented; it
/// never substitutes for per-app consent.
///
/// Order of precedence:
/// 1. application consent: persisted grant for `(app_id, stamp)` (`allow` ->
///    consented, `deny` -> denied) or a session grant for `(app_id, stamp)`;
/// 2. system-input consent (only for `use_system_input` actions, after the
///    caller verified `allow_system_input`): a session-level `"system_input"`
///    grant;
/// 3. if application consent or (when required) system-input consent is
///    missing, an interactive
///    [`ConsentHandler`](crate::consent::ConsentHandler) on `ctx.consent` is
///    asked for the app (with system-input wording when `use_system_input`)
///    or, when the app is already consented, for system input.
///    `AllowSession` records the session grant(s), `AllowAlways` persists an
///    `allow` grant into `cua_config.json` (best effort);
/// 4. no handler -> fail closed with `APP_ACCESS_DENIED`.
///
/// `AllowOnce` is never remembered. `Deny` is not persisted (the user is asked
/// again next time). Emits `cua/consent` after an interactive answer and
/// `cua/denied` whenever access is refused.
#[allow(clippy::too_many_arguments)]
async fn ensure_app_consent(
    ctx: &ToolCtx,
    call: &ToolCall,
    action: &str,
    window_id: Option<&str>,
    cfg_dir: &Path,
    cfg: &mut CuaConfig,
    target: &AppTarget,
    reason: &str,
    use_system_input: bool,
    session: &SessionStore,
) -> Result<(), String> {
    let app_key = session_key(&target.app_id, &target.stamp);
    let deny_message = format!("APP_ACCESS_DENIED: the user denied access to {}", target.app_name);

    // Per-app consent is mandatory: the session-wide `system_input` approval
    // never replaces it.
    let app_consented = match effective_grant(cfg, &target.app_id, &target.stamp) {
        Some(true) => true,
        Some(false) => {
            emit_denied(ctx, action, "APP_ACCESS_DENIED", Some(&target.app_id), Some(&target.app_name), window_id);
            return Err(deny_message);
        }
        None => session_has(session, &app_key),
    };
    // System input needs its own approval, but only for an app that is already
    // consented above.
    let system_input_consented = !use_system_input || session_has(session, SYSTEM_INPUT_SESSION_KEY);
    if app_consented && system_input_consented {
        return Ok(());
    }

    let Some(handler) = ctx.consent.clone() else {
        emit_denied(ctx, action, "APP_ACCESS_DENIED", Some(&target.app_id), Some(&target.app_name), window_id);
        let message = if app_consented {
            format!("APP_ACCESS_DENIED: system input for {} is not pre-approved and no interactive consent handler is available", target.app_name)
        } else {
            format!("APP_ACCESS_DENIED: app {} is not pre-approved and no interactive consent handler is available", target.app_name)
        };
        return Err(message);
    };

    let request = ConsentRequest {
        id: format!("consent_{}", call.id),
        app_id: target.app_id.clone(),
        app_name: target.app_name.clone(),
        exe_path: target.app_id.clone(),
        reason: reason.to_string(),
    };
    let decision = handler.request_consent(request).await;
    emit(ctx, "cua/consent", json!({"app_id": target.app_id, "app_name": target.app_name, "decision": decision.as_str()}));
    match decision {
        ConsentDecision::AllowOnce => Ok(()),
        ConsentDecision::AllowSession => {
            session_insert(session, &app_key);
            if use_system_input {
                session_insert(session, SYSTEM_INPUT_SESSION_KEY);
            }
            Ok(())
        }
        ConsentDecision::AllowAlways => {
            grant_app(cfg, &target.app_id, &target.app_name, &target.stamp, "allow");
            // `cfg` is as old as the question: the user may have switched
            // Computer Use off or revoked another app while it was open.
            // Best effort: the in-memory decision still applies this turn.
            let _ = update_cua_config_in(cfg_dir, |saved| grant_app(saved, &target.app_id, &target.app_name, &target.stamp, "allow"));
            if use_system_input {
                session_insert(session, SYSTEM_INPUT_SESSION_KEY);
            }
            Ok(())
        }
        ConsentDecision::Deny => {
            emit_denied(ctx, action, "APP_ACCESS_DENIED", Some(&target.app_id), Some(&target.app_name), window_id);
            Err(deny_message)
        }
    }
}

// ---------------------------------------------------------------------------
// Formatters
// ---------------------------------------------------------------------------

fn sanitize_inline(s: &str) -> String {
    s.replace(['\r', '\n', '\t'], " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

fn collect_tree_lines(node: &AxNode, depth: usize, out: &mut Vec<String>) {
    let name = sanitize_inline(&node.name);
    let value = node.value.as_deref().map(sanitize_inline).filter(|v| !v.is_empty());
    let mut line = format!("{}{} {}", "  ".repeat(depth), node.element_id, node.role);
    if !name.is_empty() {
        line.push(' ');
        line.push_str(&name);
    }
    if let Some(v) = value {
        line.push_str(&format!(" [{v}]"));
    }
    if line.chars().count() > 300 {
        line = line.chars().take(300).collect();
    }
    out.push(line);
    for child in &node.children {
        collect_tree_lines(child, depth + 1, out);
    }
}

/// Compact `read_tree` text: one indented line per element
/// (`"<element_id> <role> <name> [value]"`), capped at [`MAX_TREE_CHARS`].
/// Returns `(text, truncated)` where `truncated` is true when the backend cut
/// the tree (`max_elements`/`max_depth`) or the text was cut for size.
fn format_tree_text(tree: &AxTree) -> (String, bool) {
    if tree.unreadable {
        return (
            format!(
                "unreadable: UI Automation tree could not be read for window {} (protected, not-yet-ready or unsupported surface). Try a screenshot and coordinate actions.",
                tree.window_id
            ),
            tree.truncated,
        );
    }
    let mut lines: Vec<String> = Vec::new();
    for root in &tree.roots {
        collect_tree_lines(root, 0, &mut lines);
    }
    let mut body = lines.join("\n");
    let mut cut = false;
    if body.chars().count() > MAX_TREE_CHARS {
        body = body.chars().take(MAX_TREE_CHARS).collect();
        cut = true;
    }
    if body.is_empty() {
        body = format!("(empty accessibility tree for window {})", tree.window_id);
    }
    let mut notes: Vec<String> = Vec::new();
    if tree.truncated {
        notes.push("truncated: max_elements/max_depth reached; raise the limits or observe a smaller window".to_string());
    }
    if cut {
        notes.push(format!("truncated: output cut to {MAX_TREE_CHARS} characters"));
    }
    if !notes.is_empty() {
        body.push_str("\n[");
        body.push_str(&notes.join(" | "));
        body.push(']');
    }
    (body, tree.truncated || cut)
}

fn sanitize_call_id(call_id: &str) -> String {
    let cleaned: String = call_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).take(48).collect();
    if cleaned.is_empty() {
        "call".to_string()
    } else {
        cleaned
    }
}

fn unix_millis() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// Save PNG screenshot bytes under `<cwd>/.tea/attachments/` (falling back to
/// `ctx.artifact_dir` when that fails) and return the absolute path.
fn save_screenshot(ctx: &ToolCtx, call_id: &str, png: &[u8]) -> Result<PathBuf, String> {
    let file_name = format!("cua-{}-{}.png", sanitize_call_id(call_id), unix_millis());
    let primary_dir = ctx.cwd.join(".tea").join("attachments");
    let primary_path = primary_dir.join(&file_name);
    let primary_res = std::fs::create_dir_all(&primary_dir).and_then(|_| std::fs::write(&primary_path, png));
    match primary_res {
        Ok(()) => Ok(std::path::absolute(&primary_path).unwrap_or(primary_path)),
        Err(primary_err) => {
            let fallback_dir = ctx.artifact_dir.clone();
            let fallback_path = fallback_dir.join(&file_name);
            std::fs::create_dir_all(&fallback_dir)
                .map_err(|e| format!("failed to save screenshot to {} ({primary_err}) or {} ({e})", primary_dir.display(), fallback_dir.display()))?;
            std::fs::write(&fallback_path, png).map_err(|e| format!("failed to save screenshot to {}: {e}", fallback_path.display()))?;
            Ok(std::path::absolute(&fallback_path).unwrap_or(fallback_path))
        }
    }
}

// ---------------------------------------------------------------------------
// computer_act argument parsing + dispatch
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ActArgs {
    x: Option<i32>,
    y: Option<i32>,
    to_x: Option<i32>,
    to_y: Option<i32>,
    element_id: Option<String>,
    text: Option<String>,
    key: Option<String>,
    modifiers: Vec<KeyModifier>,
    button: MouseButton,
    count: u8,
    delta_y: Option<i32>,
}

impl Default for ActArgs {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            to_x: None,
            to_y: None,
            element_id: None,
            text: None,
            key: None,
            modifiers: Vec::new(),
            button: MouseButton::Left,
            count: 1,
            delta_y: None,
        }
    }
}

impl ActArgs {
    /// The model picks positions in a screenshot, which may be smaller than the window.
    fn take_positions_to_window(&mut self, client_size: [u32; 2]) -> Result<(), CuaError> {
        let [width, height] = picture_size(client_size);
        for (x, y) in [(&mut self.x, &mut self.y), (&mut self.to_x, &mut self.to_y)] {
            if let (Some(x), Some(y)) = (x, y) {
                if *x < 0 || *y < 0 || *x as u32 >= width || *y as u32 >= height {
                    return Err(CuaError::InvalidArgs(format!("position ({x},{y}) is outside the {width}x{height} screenshot")));
                }
                [*x, *y] = client_position(client_size, [*x, *y]);
            }
        }
        Ok(())
    }
}

fn parse_modifiers(args: &Value, out: &mut Vec<KeyModifier>) -> Result<(), String> {
    let Some(v) = args.get("modifiers").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let arr = v.as_array().ok_or_else(|| "`modifiers` must be an array of strings (ctrl|shift|alt|win)".to_string())?;
    for item in arr {
        let raw = item.as_str().ok_or_else(|| "`modifiers` entries must be strings (ctrl|shift|alt|win)".to_string())?;
        let m = match raw.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => KeyModifier::Ctrl,
            "shift" => KeyModifier::Shift,
            "alt" => KeyModifier::Alt,
            "win" | "meta" | "super" => KeyModifier::Win,
            other => return Err(format!("unknown modifier `{other}` (expected ctrl|shift|alt|win)")),
        };
        if !out.contains(&m) {
            out.push(m);
        }
    }
    Ok(())
}

/// Parse and validate the per-action arguments (pure; no backend calls).
fn parse_act_args(action: &str, args: &Value, has_window_id: bool, app_arg: Option<&str>, use_system_input: bool) -> Result<ActArgs, String> {
    let mut out = ActArgs {
        element_id: opt_trimmed_str(args, "element_id"),
        text: args.get("text").and_then(|v| v.as_str()).map(str::to_string),
        key: opt_trimmed_str(args, "key"),
        x: parse_opt_i32(args, "x")?,
        y: parse_opt_i32(args, "y")?,
        to_x: parse_opt_i32(args, "to_x")?,
        to_y: parse_opt_i32(args, "to_y")?,
        delta_y: parse_opt_i32(args, "delta_y")?,
        ..ActArgs::default()
    };
    if let Some(v) = args.get("button").filter(|v| !v.is_null()) {
        let s = v.as_str().ok_or_else(|| "`button` must be a string (left|right|middle)".to_string())?.trim().to_ascii_lowercase();
        out.button = match s.as_str() {
            "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            other => return Err(format!("unknown button `{other}` (expected left|right|middle)")),
        };
    }
    if let Some(v) = args.get("count").filter(|v| !v.is_null()) {
        let n = v.as_i64().ok_or_else(|| "`count` must be an integer".to_string())?;
        out.count = u8::try_from(n).map_err(|_| "`count` must be an integer between 0 and 255".to_string())?;
    }
    parse_modifiers(args, &mut out.modifiers)?;

    // Actions that address a window must receive one.
    let window_optional = matches!(action, "launch" | "type" | "press_key");
    if !window_optional && !has_window_id {
        return Err(format!("`{action}` requires `window_id` (see the `computer` list_windows action)"));
    }

    match action {
        "invoke" | "select" => {
            if out.element_id.is_none() {
                return Err(format!("`{action}` requires `element_id` from a recent read_tree"));
            }
        }
        "set_value" => {
            if out.element_id.is_none() {
                return Err("`set_value` requires `element_id` from a recent read_tree".to_string());
            }
            if out.text.is_none() {
                return Err("`set_value` requires `text`".to_string());
            }
        }
        "click" => {
            let has_coords = out.x.is_some() && out.y.is_some();
            if out.element_id.is_none() && !has_coords {
                return Err("`click` requires either `element_id` or both `x` and `y`".to_string());
            }
            if out.element_id.is_none() && (out.x.is_some() != out.y.is_some()) {
                return Err("`click` requires both `x` and `y`".to_string());
            }
        }
        "type" => {
            if out.text.is_none() {
                return Err("`type` requires `text`".to_string());
            }
            if !has_window_id && !use_system_input {
                return Err("`type` requires `window_id` unless use_system_input=true".to_string());
            }
        }
        "press_key" => {
            if out.key.is_none() {
                return Err("`press_key` requires `key`".to_string());
            }
            if !has_window_id && !use_system_input {
                return Err("`press_key` requires `window_id` unless use_system_input=true".to_string());
            }
        }
        "scroll" => {
            if out.x.is_none() || out.y.is_none() {
                return Err("`scroll` requires `x` and `y`".to_string());
            }
            if out.delta_y.is_none() {
                return Err("`scroll` requires `delta_y`".to_string());
            }
        }
        "drag" => {
            if out.x.is_none() || out.y.is_none() {
                return Err("`drag` requires `x` and `y`".to_string());
            }
            if out.to_x.is_none() || out.to_y.is_none() {
                return Err("`drag` requires `to_x` and `to_y`".to_string());
            }
        }
        "mouse_move" => {
            if out.x.is_none() || out.y.is_none() {
                return Err("`mouse_move` requires `x` and `y`".to_string());
            }
        }
        "show" | "activate" => {
            if !has_window_id {
                return Err(format!("`{action}` requires `window_id`"));
            }
        }
        "launch" if app_arg.is_none() => {
            return Err("`launch` requires `app` (an executable path or app id)".to_string());
        }
        _ => {}
    }
    Ok(out)
}

/// Resolve which application's consent the action needs (`None` only for
/// system-input typing when no window is open at all).
fn resolve_action_target(
    backend: &dyn CuaBackend,
    action: &str,
    window_id: Option<&str>,
    app_arg: Option<&str>,
    use_system_input: bool,
) -> Result<Option<AppTarget>, CuaError> {
    if action == "launch" {
        let target = app_arg.ok_or_else(|| CuaError::InvalidArgs("`launch` requires `app` (an executable path or app id)".to_string()))?;
        return Ok(Some(resolve_launch_target(backend, target)?));
    }
    if let Some(win) = window_id {
        return Ok(Some(window_to_app(backend, win)?));
    }
    if use_system_input && matches!(action, "type" | "press_key") {
        return foreground_app(backend);
    }
    Ok(None)
}

/// Execute the validated action on the backend and return the model-facing
/// result text (`"ok: <action> on <window_id/app>"`).
fn dispatch_act(
    backend: &dyn CuaBackend,
    action: &str,
    window_id: Option<&str>,
    app_arg: Option<&str>,
    parsed: &ActArgs,
    use_system_input: bool,
) -> Result<String, CuaError> {
    let win = || -> Result<&str, CuaError> { window_id.ok_or_else(|| CuaError::InvalidArgs(format!("`{action}` requires `window_id`"))) };
    let label = window_id.map(str::to_string).or_else(|| app_arg.map(str::to_string)).unwrap_or_else(|| "foreground window".to_string());

    match action {
        "invoke" => {
            backend.invoke(win()?, parsed.element_id.as_deref().unwrap_or(""))?;
        }
        "set_value" => {
            backend.set_value(win()?, parsed.element_id.as_deref().unwrap_or(""), parsed.text.as_deref().unwrap_or(""))?;
        }
        "select" => {
            backend.select(win()?, parsed.element_id.as_deref().unwrap_or(""))?;
        }
        "click" => {
            backend.click(win()?, parsed.x, parsed.y, parsed.element_id.as_deref(), parsed.button, parsed.count, use_system_input)?;
        }
        "type" => {
            backend.type_text(window_id, parsed.text.as_deref().unwrap_or(""), use_system_input)?;
        }
        "press_key" => {
            let key_press = KeyPress { key: parsed.key.clone().unwrap_or_default(), modifiers: parsed.modifiers.clone() };
            backend.press_key(window_id, &key_press, use_system_input)?;
        }
        "scroll" => {
            backend.scroll(win()?, parsed.x.unwrap_or(0), parsed.y.unwrap_or(0), parsed.delta_y.unwrap_or(0), use_system_input)?;
        }
        "drag" => {
            backend.drag(
                win()?,
                (parsed.x.unwrap_or(0), parsed.y.unwrap_or(0)),
                (parsed.to_x.unwrap_or(0), parsed.to_y.unwrap_or(0)),
                parsed.button,
                use_system_input,
            )?;
        }
        "mouse_move" => {
            backend.mouse_move(win()?, parsed.x.unwrap_or(0), parsed.y.unwrap_or(0), use_system_input)?;
        }
        "show" => {
            backend.show(win()?)?;
        }
        "activate" => {
            backend.activate(win()?)?;
        }
        "launch" => {
            let target = app_arg
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| CuaError::InvalidArgs("`launch` requires `app` (an executable path or app id)".to_string()))?;
            backend.launch(target)?;
            return Ok(format!("ok: launch on {target}"));
        }
        other => return Err(CuaError::InvalidArgs(format!("unknown action `{other}`"))),
    }
    Ok(format!("ok: {action} on {label}"))
}

// ---------------------------------------------------------------------------
// Tool implementations
// ---------------------------------------------------------------------------

#[async_trait]
impl Tool for ComputerTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "computer".into(),
            description: "Observe local desktop applications and windows on Windows via UI Automation. Actions: list_apps (running apps with executable path and stamp), list_windows (visible top-level windows; optional app filter), screenshot (saves a PNG of the window content, scaled down if it is large, and returns its path and pixel size), read_tree (accessibility tree with element ids for computer_act). Prefer read_tree plus element-targeted actions in computer_act over coordinates; take a screenshot when the accessibility tree is unreadable or visual state matters. Requires computer use to be enabled in cua_config.json; window actions require per-app consent.".into(),
            schema: schema_object(
                json!({
                    "action": {
                        "type": "string",
                        "enum": OBSERVE_ACTIONS,
                        "description": "Observation to perform: list_apps | list_windows | screenshot | read_tree"
                    },
                    "app": {"type": "string", "description": "For list_windows: only return windows whose app_id matches this value (lowercase executable path or exe path)"},
                    "window_id": {"type": "string", "description": "Target window id from list_windows (required for screenshot and read_tree)"},
                    "max_elements": {"type": "integer", "description": "For read_tree: maximum number of accessibility elements to return (default 2000)"},
                    "max_depth": {"type": "integer", "description": "For read_tree: maximum depth below the window root (default 25)"}
                }),
                &["action"],
            ),
            read_only: true,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let args = &call.arguments;
        let config_dir = self.config_dir.clone().unwrap_or_else(|| ctx.resolved_cua_config_dir());
        let cfg_path = cua_config_path_in(&config_dir);
        let mut cfg = load_cua_config_in(&config_dir);
        if !cfg.enabled {
            return disabled_error(&call.id, &cfg_path);
        }
        let action = match parse_action(args, OBSERVE_ACTIONS, "computer") {
            Ok(a) => a,
            Err(e) => {
                emit_action(ctx, "", None, None, args);
                emit_dispatched_err(ctx, "", "INVALID_ARGS");
                return ToolResult::error(&call.id, format!("INVALID_ARGS: {e}"));
            }
        };
        let window_id = opt_trimmed_str(args, "window_id");

        match action.as_str() {
            "list_apps" => {
                emit_action(ctx, &action, None, None, args);
                match self.backend.list_apps() {
                    Ok(apps) => {
                        emit_dispatched_ok(ctx, &action);
                        ToolResult::ok(&call.id, serde_json::to_string_pretty(&apps).unwrap_or_else(|_| "[]".to_string()))
                    }
                    Err(e) => fail_cua(&call.id, ctx, &action, &e),
                }
            }
            "list_windows" => {
                emit_action(ctx, &action, None, None, args);
                match self.backend.list_windows() {
                    Ok(mut windows) => {
                        if let Some(filter) = opt_trimmed_str(args, "app") {
                            let wanted = normalize_app_id(&filter);
                            windows.retain(|w| normalize_app_id(&w.app_id) == wanted);
                        }
                        // The model only ever counts in pixels of the screenshot.
                        for window in &mut windows {
                            window.client_size = picture_size(window.client_size);
                        }
                        emit_dispatched_ok(ctx, &action);
                        ToolResult::ok(&call.id, serde_json::to_string_pretty(&windows).unwrap_or_else(|_| "[]".to_string()))
                    }
                    Err(e) => fail_cua(&call.id, ctx, &action, &e),
                }
            }
            "screenshot" | "read_tree" => {
                let tree_opts = if action == "read_tree" {
                    let defaults = TreeOpts::default();
                    let max_elements = match parse_opt_u32(args, "max_elements") {
                        Ok(v) => v.map(|n| usize::try_from(n).unwrap_or(usize::MAX)).unwrap_or(defaults.max_elements),
                        Err(e) => {
                            emit_action(ctx, &action, None, window_id.as_deref(), args);
                            emit_dispatched_err(ctx, &action, "INVALID_ARGS");
                            return ToolResult::error(&call.id, format!("INVALID_ARGS: {e}"));
                        }
                    };
                    let max_depth = match parse_opt_u32(args, "max_depth") {
                        Ok(v) => v.map(|n| usize::try_from(n).unwrap_or(usize::MAX)).unwrap_or(defaults.max_depth),
                        Err(e) => {
                            emit_action(ctx, &action, None, window_id.as_deref(), args);
                            emit_dispatched_err(ctx, &action, "INVALID_ARGS");
                            return ToolResult::error(&call.id, format!("INVALID_ARGS: {e}"));
                        }
                    };
                    Some(TreeOpts { max_elements, max_depth })
                } else {
                    None
                };
                let Some(window_id) = window_id else {
                    emit_action(ctx, &action, None, None, args);
                    emit_dispatched_err(ctx, &action, "INVALID_ARGS");
                    return ToolResult::error(&call.id, format!("INVALID_ARGS: `{action}` requires `window_id` (call list_windows first)"));
                };
                let target = match window_to_app(self.backend.as_ref(), &window_id) {
                    Ok(t) => t,
                    Err(e) => {
                        emit_action(ctx, &action, None, Some(&window_id), args);
                        return fail_cua(&call.id, ctx, &action, &e);
                    }
                };
                emit_action(ctx, &action, Some(&target.app_id), Some(&window_id), args);
                let reason = consent_reason(&action, Some(&window_id), &target.app_name, false);
                if let Err(err) = ensure_app_consent(ctx, call, &action, Some(&window_id), &config_dir, &mut cfg, &target, &reason, false, &self.session).await
                {
                    return ToolResult::error(&call.id, err);
                }
                match action.as_str() {
                    "screenshot" => match self.backend.screenshot(&window_id) {
                        Ok(shot) => match save_screenshot(ctx, &call.id, &shot.png) {
                            Ok(saved) => {
                                let [left, top, right, bottom] = shot.window_rect;
                                let size = [left.abs_diff(right), top.abs_diff(bottom)];
                                self.session.lock().unwrap_or_else(|e| e.into_inner()).captures.insert(window_id.clone(), size);
                                emit_dispatched_ok(ctx, &action);
                                // Side-channel: the kernel/session attach this PNG to the
                                // tool result as model-facing image content.
                                emit(
                                    ctx,
                                    "cua/screenshot",
                                    json!({
                                        "call_id": call.id,
                                        "path": saved.to_string_lossy(),
                                        "data": tea_protocol::base64_encode(&shot.png),
                                        "width": shot.width,
                                        "height": shot.height,
                                        "window_id": window_id.as_str(),
                                    }),
                                );
                                ToolResult::ok(
                                    &call.id,
                                    format!(
                                        "screenshot {window_id} saved to {} ({}x{} px). Use read tools / the image is attached in the next stage.",
                                        saved.display(),
                                        shot.width,
                                        shot.height
                                    ),
                                )
                            }
                            Err(message) => {
                                emit_dispatched_err(ctx, &action, "OPERATION_FAILED");
                                ToolResult::error(&call.id, format!("OPERATION_FAILED: {message}"))
                            }
                        },
                        Err(e) => fail_cua(&call.id, ctx, &action, &e),
                    },
                    _ => match self.backend.read_tree(&window_id, &tree_opts.unwrap_or_default()) {
                        Ok(tree) => {
                            let (text, truncated) = format_tree_text(&tree);
                            emit_dispatched_ok(ctx, &action);
                            let mut result = ToolResult::ok(&call.id, text);
                            result.truncated = truncated;
                            result
                        }
                        Err(e) => fail_cua(&call.id, ctx, &action, &e),
                    },
                }
            }
            _ => unreachable!("parse_action restricts observe actions"),
        }
    }
}

#[async_trait]
impl Tool for ComputerActTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "computer_act".into(),
            description: "Act on local Windows desktop windows and applications. Prefer element actions driven by the `computer` read_tree tool (invoke, set_value, select, click with element_id); then window management (show, activate) and launch; only then coordinate-based input (click with x/y, drag, scroll, mouse_move, type, press_key). Coordinates are pixels of a `computer` screenshot of the window, counted from its top left corner. Intrusiveness, least to most: read_tree + element actions -> show -> activate -> coordinate input -> use_system_input=true (real mouse/keyboard; requires allow_system_input=true in cua_config.json and is only needed when synthetic window messages are ignored). Every app must be consented per executable path before a window action. Verify results with read_tree or screenshot after every action.".into(),
            schema: schema_object(
                json!({
                    "action": {
                        "type": "string",
                        "enum": ACT_ACTIONS,
                        "description": "Action to perform: invoke | set_value | select | click | type | press_key | scroll | drag | mouse_move | show | activate | launch"
                    },
                    "window_id": {"type": "string", "description": "Target window id from list_windows (required for window actions; optional for type/press_key with use_system_input=true)"},
                    "app": {"type": "string", "description": "For launch: executable path or app id to start"},
                    "element_id": {"type": "string", "description": "Element id from the most recent read_tree of the window (invoke, set_value, select, element click)"},
                    "x": {"type": "integer", "description": "Horizontal position in the window's screenshot, in pixels (click/scroll/drag/mouse_move)"},
                    "y": {"type": "integer", "description": "Vertical position in the window's screenshot, in pixels (click/scroll/drag/mouse_move)"},
                    "to_x": {"type": "integer", "description": "Horizontal position in the screenshot where a drag ends"},
                    "to_y": {"type": "integer", "description": "Vertical position in the screenshot where a drag ends"},
                    "text": {"type": "string", "description": "Text to type (type) or set on an element (set_value)"},
                    "key": {"type": "string", "description": "Key name for press_key: enter, tab, esc, backspace, delete, space, arrows, home, end, pageup, pagedown, f1-f12, a-z, 0-9"},
                    "modifiers": {
                        "type": "array",
                        "items": {"type": "string", "enum": ["ctrl", "shift", "alt", "win"]},
                        "description": "Modifiers held during press_key"
                    },
                    "button": {"type": "string", "enum": ["left", "right", "middle"], "default": "left", "description": "Mouse button for click/drag"},
                    "count": {"type": "integer", "default": 1, "description": "Click count: 1 (or 0) single click, 2 double click"},
                    "delta_y": {"type": "integer", "description": "Scroll wheel notches: positive scrolls down, negative scrolls up (range -100..=100)"},
                    "use_system_input": {"type": "boolean", "default": false, "description": "Use real mouse/keyboard injection (SendInput) instead of synthetic window messages; requires allow_system_input=true in cua_config.json"},
                    "label": {"type": "string", "description": "Optional human-readable label for the action"}
                }),
                &["action"],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: true,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let args = &call.arguments;
        let config_dir = self.config_dir.clone().unwrap_or_else(|| ctx.resolved_cua_config_dir());
        let cfg_path = cua_config_path_in(&config_dir);
        let mut cfg = load_cua_config_in(&config_dir);
        if !cfg.enabled {
            return disabled_error(&call.id, &cfg_path);
        }
        let action = match parse_action(args, ACT_ACTIONS, "computer_act") {
            Ok(a) => a,
            Err(e) => {
                emit_action(ctx, "", None, None, args);
                emit_dispatched_err(ctx, "", "INVALID_ARGS");
                return ToolResult::error(&call.id, format!("INVALID_ARGS: {e}"));
            }
        };
        let window_id = opt_trimmed_str(args, "window_id");
        let app_arg = opt_trimmed_str(args, "app");
        let use_system_input = args.get("use_system_input").and_then(|v| v.as_bool()).unwrap_or(false);

        let mut parsed = match parse_act_args(&action, args, window_id.is_some(), app_arg.as_deref(), use_system_input) {
            Ok(p) => p,
            Err(e) => {
                emit_action(ctx, &action, app_arg.as_deref(), window_id.as_deref(), args);
                emit_dispatched_err(ctx, &action, "INVALID_ARGS");
                return ToolResult::error(&call.id, format!("INVALID_ARGS: {e}"));
            }
        };

        let target = match resolve_action_target(self.backend.as_ref(), &action, window_id.as_deref(), app_arg.as_deref(), use_system_input) {
            Ok(t) => t,
            Err(e) => {
                emit_action(ctx, &action, app_arg.as_deref(), window_id.as_deref(), args);
                return fail_cua(&call.id, ctx, &action, &e);
            }
        };
        let app_id = target.as_ref().map(|t| t.app_id.as_str());
        let app_name = target.as_ref().map(|t| t.app_name.as_str());
        emit_action(ctx, &action, app_id, window_id.as_deref(), args);

        // Policy gate: real mouse/keyboard injection requires the config flag.
        if use_system_input && !cfg.allow_system_input {
            emit_denied(ctx, &action, "SYSTEM_INPUT_DISABLED", app_id, app_name, window_id.as_deref());
            return ToolResult::error(&call.id, "SYSTEM_INPUT_DISABLED: system mouse/keyboard is disabled (allow_system_input=false in cua_config.json)");
        }

        if let Some(target) = &target {
            let reason = consent_reason(&action, window_id.as_deref(), &target.app_name, use_system_input);
            if let Err(err) =
                ensure_app_consent(ctx, call, &action, window_id.as_deref(), &config_dir, &mut cfg, target, &reason, use_system_input, &self.session).await
            {
                return ToolResult::error(&call.id, err);
            }
        }

        if let (Some(window), Some(size), Some(_)) = (window_id.as_deref(), target.as_ref().and_then(|t| t.client_size), parsed.x) {
            let captured = self.session.lock().unwrap_or_else(|e| e.into_inner()).captures.get(window).copied();
            if captured.is_some_and(|previous| previous != size) {
                let error = CuaError::InvalidArgs("window resized since the last screenshot, take a new screenshot before pointing".into());
                return fail_cua(&call.id, ctx, &action, &error);
            }
            if let Err(e) = parsed.take_positions_to_window(size) {
                return fail_cua(&call.id, ctx, &action, &e);
            }
        }
        match dispatch_act(self.backend.as_ref(), &action, window_id.as_deref(), app_arg.as_deref(), &parsed, use_system_input) {
            Ok(text) => {
                emit_dispatched_ok(ctx, &action);
                ToolResult::ok(&call.id, text)
            }
            Err(e) => fail_cua(&call.id, ctx, &action, &e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consent::ConsentHandler;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tea_config::cua::{revoke_app, save_cua_config_in, CuaConfig};
    use tea_cua::FakeBackend;

    const APP_ID: &str = "c:\\demo\\app.exe";
    const WIN: &str = "0x00000042";
    const STAMP: &str = "100:200";
    const APP_B_ID: &str = "c:\\demo\\other.exe";
    const WIN_B: &str = "0x00000043";
    const STAMP_B: &str = "300:400";

    struct FakeConsentHandler {
        decision: ConsentDecision,
        requests: Mutex<Vec<ConsentRequest>>,
        calls: AtomicUsize,
    }

    impl FakeConsentHandler {
        fn new(decision: ConsentDecision) -> Arc<Self> {
            Arc::new(Self { decision, requests: Mutex::new(Vec::new()), calls: AtomicUsize::new(0) })
        }

        fn requests(&self) -> Vec<ConsentRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl ConsentHandler for FakeConsentHandler {
        async fn request_consent(&self, request: ConsentRequest) -> ConsentDecision {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(request);
            self.decision
        }
    }

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_cua_tools_{name}_{}_{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_app() -> AppInfo {
        AppInfo {
            id: APP_ID.to_string(),
            name: "app".to_string(),
            exe_path: "C:\\Demo\\App.exe".to_string(),
            is_running: true,
            pid: Some(7),
            stamp: STAMP.to_string(),
        }
    }

    fn sample_window() -> WindowInfo {
        WindowInfo {
            window_id: WIN.to_string(),
            title: "Demo Window".to_string(),
            class: "DemoClass".to_string(),
            app_id: APP_ID.to_string(),
            pid: Some(7),
            rect: [10, 20, 810, 620],
            client_size: [800, 600],
            minimized: false,
            visible: true,
        }
    }

    fn node(id: &str, role: &str, name: &str, value: Option<&str>, children: Vec<AxNode>) -> AxNode {
        AxNode {
            element_id: id.to_string(),
            role: role.to_string(),
            name: name.to_string(),
            value: value.map(str::to_string),
            automation_id: None,
            bounds: None,
            enabled: true,
            children,
        }
    }

    fn sample_tree() -> AxTree {
        AxTree {
            window_id: WIN.to_string(),
            roots: vec![node(
                "e-1",
                "window",
                "Demo App",
                None,
                vec![node("e-2", "button", "Save", None, vec![]), node("e-3", "edit", "Name", Some("hello"), vec![])],
            )],
            node_count: 3,
            truncated: false,
            unreadable: false,
        }
    }

    fn fake_backend() -> Arc<FakeBackend> {
        let b = FakeBackend::new().with_apps(vec![sample_app()]).with_windows(vec![sample_window()]);
        b.set_tree(sample_tree());
        Arc::new(b)
    }

    fn sample_app_b() -> AppInfo {
        AppInfo {
            id: APP_B_ID.to_string(),
            name: "other".to_string(),
            exe_path: "C:\\Demo\\Other.exe".to_string(),
            is_running: true,
            pid: Some(8),
            stamp: STAMP_B.to_string(),
        }
    }

    fn sample_window_b() -> WindowInfo {
        WindowInfo {
            window_id: WIN_B.to_string(),
            title: "Other Window".to_string(),
            class: "OtherClass".to_string(),
            app_id: APP_B_ID.to_string(),
            pid: Some(8),
            rect: [0, 0, 400, 300],
            client_size: [400, 300],
            minimized: false,
            visible: true,
        }
    }

    fn two_app_backend() -> Arc<FakeBackend> {
        let b = FakeBackend::new().with_apps(vec![sample_app(), sample_app_b()]).with_windows(vec![sample_window(), sample_window_b()]);
        b.set_tree(sample_tree());
        Arc::new(b)
    }

    /// Seed `cua_config.json` in `dir`.
    fn write_config(dir: &Path, enabled: bool, allow_system_input: bool, grants: &[(&str, &str, &str)]) {
        let mut cfg = CuaConfig { enabled, allow_system_input, app_grants: Default::default() };
        for (app_id, app_name, stamp) in grants {
            grant_app(&mut cfg, app_id, app_name, stamp, "allow");
        }
        save_cua_config_in(dir, &cfg).unwrap();
    }

    type Recorded = Arc<Mutex<Vec<(String, Value)>>>;

    fn test_ctx(root: &Path) -> (ToolCtx, Recorded) {
        let cwd = root.join("ws");
        std::fs::create_dir_all(&cwd).unwrap();
        let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = recorded.clone();
        let mut ctx = ToolCtx::new(&cwd, root.join("artifacts"));
        ctx.events = Some(Arc::new(move |kind, data| {
            sink.lock().unwrap().push((kind.to_string(), data));
        }));
        (ctx, recorded)
    }

    fn call(id: &str, args: Value) -> ToolCall {
        ToolCall { id: id.to_string(), name: "computer_act".to_string(), arguments: args }
    }

    fn event_kinds(recorded: &Recorded) -> Vec<String> {
        recorded.lock().unwrap().iter().map(|(k, _)| k.clone()).collect()
    }

    #[tokio::test]
    async fn disabled_config_blocks_both_tools_without_events_or_backend_calls() {
        let root = temp_root("disabled");
        let cfg_dir = root.join("cfg"); // no cua_config.json yet -> defaults to disabled
        let backend = fake_backend();
        let (ctx, events) = test_ctx(&root);

        let observe = ComputerTool::with_backend(backend.clone(), Some(cfg_dir.clone()));
        let r = observe.execute(&call("c1", json!({"action": "list_apps"})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.contains("computer use is disabled"), "{}", r.preview);
        assert!(r.preview.contains("cua_config.json"), "{}", r.preview);
        assert!(r.preview.contains("enabled=true"), "{}", r.preview);
        assert!(events.lock().unwrap().is_empty(), "disabled tools must emit nothing");
        assert!(backend.recorded_calls().is_empty(), "disabled tools must not touch the backend");

        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));
        let r = act.execute(&call("c2", json!({"action": "click", "window_id": WIN, "x": 1, "y": 1})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.contains("computer use is disabled"), "{}", r.preview);
        assert!(events.lock().unwrap().is_empty());
        assert!(backend.recorded_calls().is_empty());

        // Explicit enabled=false behaves the same.
        write_config(&cfg_dir, false, true, &[(APP_ID, "app", STAMP)]);
        let r = observe.execute(&call("c3", json!({"action": "list_apps"})), &ctx).await;
        assert!(r.preview.contains("computer use is disabled"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn list_apps_and_list_windows_work_without_consent() {
        let root = temp_root("list");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[]);
        let backend = fake_backend();
        let (ctx, events) = test_ctx(&root);
        assert!(ctx.consent.is_none(), "no interactive consent handler installed");

        let observe = ComputerTool::with_backend(backend.clone(), Some(cfg_dir.clone()));
        let r = observe.execute(&call("c1", json!({"action": "list_apps"})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        let apps: Value = serde_json::from_str(&r.preview).expect("list_apps returns JSON");
        assert_eq!(apps[0]["id"], APP_ID);
        assert_eq!(apps[0]["name"], "app");
        assert_eq!(apps[0]["exe_path"], "C:\\Demo\\App.exe");
        assert_eq!(apps[0]["pid"], 7);
        assert_eq!(apps[0]["stamp"], STAMP);
        assert_eq!(apps[0]["is_running"], true);

        let r = observe.execute(&call("c2", json!({"action": "list_windows"})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        let windows: Value = serde_json::from_str(&r.preview).expect("list_windows returns JSON");
        assert_eq!(windows.as_array().unwrap().len(), 1);
        assert_eq!(windows[0]["window_id"], WIN);
        assert_eq!(windows[0]["title"], "Demo Window");
        assert_eq!(windows[0]["app_id"], APP_ID);
        assert_eq!(windows[0]["client_size"], json!([800, 600]));

        // The `app` filter matches by canonical app id (case/separator-insensitive).
        let r = observe.execute(&call("c3", json!({"action": "list_windows", "app": "C:/Demo/APP.EXE"})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        let filtered: Value = serde_json::from_str(&r.preview).unwrap();
        assert_eq!(filtered.as_array().unwrap().len(), 1);
        let r = observe.execute(&call("c4", json!({"action": "list_windows", "app": "c:\\other\\other.exe"})), &ctx).await;
        let filtered: Value = serde_json::from_str(&r.preview).unwrap();
        assert_eq!(filtered.as_array().unwrap().len(), 0);

        // Events were emitted for each action, no cua/consent prompt happened.
        assert_eq!(
            event_kinds(&events),
            vec!["cua/action", "cua/dispatched", "cua/action", "cua/dispatched", "cua/action", "cua/dispatched", "cua/action", "cua/dispatched"]
        );
        assert!(events.lock().unwrap().iter().all(|(k, _)| k != "cua/consent"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn click_without_grant_and_deny_handler_is_blocked() {
        let root = temp_root("deny");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[]);
        let backend = fake_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::Deny);
        let (mut ctx, events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));

        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert!(r.preview.contains("app"), "{}", r.preview);

        let reqs = handler.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].id, "consent_c1");
        assert_eq!(reqs[0].app_id, APP_ID);
        assert_eq!(reqs[0].app_name, "app");
        assert_eq!(reqs[0].exe_path, APP_ID);
        assert!(reqs[0].reason.contains("click"), "{}", reqs[0].reason);

        {
            let evs = events.lock().unwrap();
            let kinds: Vec<&str> = evs.iter().map(|(k, _)| k.as_str()).collect();
            assert_eq!(kinds, vec!["cua/action", "cua/consent", "cua/denied"], "{kinds:?}");
            assert_eq!(evs[0].1["action"], "click");
            assert_eq!(evs[0].1["app_id"], APP_ID);
            assert_eq!(evs[0].1["window_id"], WIN);
            assert!(evs[0].1["args_preview"].as_str().unwrap().contains("\"x\":5"));
            assert_eq!(evs[1].1, json!({"app_id": APP_ID, "app_name": "app", "decision": "deny"}));
            assert_eq!(evs[2].1["ok"], false);
            assert_eq!(evs[2].1["error"], "APP_ACCESS_DENIED");
            assert_eq!(evs[2].1["action"], "click");
        }
        // Target resolution reads windows/apps, but the click itself never ran.
        assert!(backend.recorded_calls().iter().all(|c| !c.starts_with("click(")), "{:?}", backend.recorded_calls());
        // Deny is not persisted into cua_config.json.
        let persisted = load_cua_config_in(&cfg_dir);
        assert!(persisted.app_grants.is_empty(), "{:?}", persisted.app_grants);
        assert_eq!(effective_grant(&persisted, APP_ID, STAMP), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn no_consent_handler_fails_closed() {
        let root = temp_root("no_handler");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[]);
        let backend = fake_backend();
        let (ctx, events) = test_ctx(&root);
        assert!(ctx.consent.is_none());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir));

        let r = act.execute(&call("c1", json!({"action": "invoke", "window_id": WIN, "element_id": "e-2"})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert!(r.preview.contains("no interactive consent handler is available"), "{}", r.preview);
        assert!(backend.recorded_calls().iter().all(|c| !c.starts_with("invoke(")));
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/denied" && d["error"] == "APP_ACCESS_DENIED"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Answers "always" after the user has changed the settings elsewhere.
    struct SettingsChangedMeanwhile(PathBuf);

    #[async_trait]
    impl ConsentHandler for SettingsChangedMeanwhile {
        async fn request_consent(&self, _request: ConsentRequest) -> ConsentDecision {
            update_cua_config_in(&self.0, |cfg| {
                cfg.enabled = false;
                revoke_app(cfg, APP_B_ID);
            })
            .unwrap();
            ConsentDecision::AllowAlways
        }
    }

    #[tokio::test]
    async fn allow_always_keeps_settings_changed_while_the_question_was_open() {
        let root = temp_root("consent_meanwhile");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[(APP_B_ID, "other", STAMP_B)]);
        let (mut ctx, _) = test_ctx(&root);
        ctx.consent = Some(Arc::new(SettingsChangedMeanwhile(cfg_dir.clone())));
        let act = ComputerActTool::with_backend(two_app_backend(), Some(cfg_dir.clone()));

        act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6})), &ctx).await;

        let saved = load_cua_config_in(&cfg_dir);
        assert!(!saved.enabled, "Computer Use stays switched off");
        assert_eq!(saved.app_grants.keys().collect::<Vec<_>>(), [APP_ID], "the revoked app stays revoked, the new one is added");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn allow_always_persists_grant_and_fresh_tool_skips_consent() {
        let root = temp_root("allow_always");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[]);
        let backend = fake_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::AllowAlways);
        let (mut ctx, events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));

        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(r.preview, format!("ok: click on {WIN}"));
        assert_eq!(handler.calls(), 1);

        // Persisted in cua_config.json with the executable stamp.
        let persisted = load_cua_config_in(&cfg_dir);
        assert_eq!(effective_grant(&persisted, APP_ID, STAMP), Some(true));
        let grant = persisted.app_grants.get(APP_ID).expect("grant keyed by lowercase exe path");
        assert_eq!(grant.decision, "allow");
        assert_eq!(grant.stamp, STAMP);
        assert_eq!(grant.app_name, "app");
        assert!(grant.granted_at.starts_with("unix:"), "{}", grant.granted_at);
        assert!(persisted.enabled, "saving grants preserves enabled");
        {
            let evs = events.lock().unwrap();
            assert_eq!(evs.last().unwrap().0, "cua/dispatched");
            assert_eq!(evs.last().unwrap().1, json!({"action": "click", "ok": true}));
            assert!(evs.iter().any(|(k, d)| k == "cua/consent" && d["decision"] == "allow_always"));
        }

        // A fresh tool instance with the same config dir and NO consent handler
        // (and a fresh ToolCtx) skips the prompt thanks to the persisted grant.
        let (ctx2, _events2) = test_ctx(&root);
        assert!(ctx2.consent.is_none());
        let fresh = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));
        let r = fresh.execute(&call("c2", json!({"action": "click", "window_id": WIN, "x": 7, "y": 8})), &ctx2).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 1, "persisted grant must skip the consent prompt");
        let recorded = backend.recorded_calls();
        assert!(recorded.iter().any(|c| c == &format!("click(window={WIN}, x=5, y=6, element=-, button=left, count=1, system=false)")), "{recorded:?}");
        assert!(recorded.iter().any(|c| c == &format!("click(window={WIN}, x=7, y=8, element=-, button=left, count=1, system=false)")), "{recorded:?}");

        // A changed executable stamp invalidates the persisted grant (asks again).
        let mut cfg = load_cua_config_in(&cfg_dir);
        grant_app(&mut cfg, APP_ID, "app", "999:999", "allow");
        save_cua_config_in(&cfg_dir, &cfg).unwrap();
        assert_eq!(effective_grant(&load_cua_config_in(&cfg_dir), APP_ID, STAMP), None);
        let r = fresh.execute(&call("c3", json!({"action": "click", "window_id": WIN, "x": 1, "y": 2})), &ctx2).await;
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn allow_session_is_shared_between_computer_and_computer_act() {
        let root = temp_root("allow_session");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[]);
        let backend = fake_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::AllowSession);
        let (mut ctx, events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());
        let backend_dyn: Arc<dyn CuaBackend> = backend.clone();
        let (observe, act) = computer_tools_for(backend_dyn, Some(cfg_dir.clone()));

        let r = observe.execute(&call("c1", json!({"action": "read_tree", "window_id": WIN})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("e-1 window Demo App"), "{}", r.preview);
        let r = act.execute(&call("c2", json!({"action": "click", "window_id": WIN, "x": 1, "y": 2})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 1, "AllowSession from `computer` must cover `computer_act`");
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/consent" && d["decision"] == "allow_session"));
        // Session grants are not persisted.
        assert!(load_cua_config_in(&cfg_dir).app_grants.is_empty());

        // A tool that does not share the session store asks again.
        let handler2 = FakeConsentHandler::new(ConsentDecision::AllowOnce);
        let mut ctx2 = ctx.clone();
        ctx2.consent = Some(handler2.clone());
        let other = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));
        let r = other.execute(&call("c3", json!({"action": "show", "window_id": WIN})), &ctx2).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler2.calls(), 1);
        // AllowOnce is not remembered: the next call asks again.
        let r = other.execute(&call("c4", json!({"action": "show", "window_id": WIN})), &ctx2).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler2.calls(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn screenshot_saves_png_under_attachments_and_reports_size() {
        let root = temp_root("screenshot");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[(APP_ID, "app", STAMP)]);
        let b = FakeBackend::new().with_apps(vec![sample_app()]).with_windows(vec![sample_window()]).with_screenshot_png(8, 6);
        b.set_tree(sample_tree());
        let backend = Arc::new(b);
        let (ctx, events) = test_ctx(&root);
        let observe = ComputerTool::with_backend(backend.clone(), Some(cfg_dir));

        let r = observe.execute(&call("shot/1", json!({"action": "screenshot", "window_id": WIN})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.starts_with(&format!("screenshot {WIN} saved to ")), "{}", r.preview);
        assert!(r.preview.contains("(8x6 px)"), "{}", r.preview);
        assert!(r.preview.contains("Use read tools / the image is attached in the next stage."), "{}", r.preview);

        let saved_str = r.preview.split(" saved to ").nth(1).unwrap().split(" (").next().unwrap();
        let saved = Path::new(saved_str);
        assert!(saved.is_absolute(), "preview must report an absolute path: {saved_str}");
        let attachments = ctx.cwd.join(".tea").join("attachments");
        assert_eq!(saved.parent().unwrap(), std::path::absolute(&attachments).unwrap());
        let name = saved.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("cua-shot_1-"), "call id is sanitised: {name}");
        assert!(name.ends_with(".png"), "{name}");
        let bytes = std::fs::read(saved).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "saved file is a PNG");
        assert_eq!(std::fs::read_dir(&attachments).unwrap().count(), 1, "exactly one attachment written");
        assert!(backend.recorded_calls().iter().any(|c| c == &format!("screenshot({WIN})")));
        assert_eq!(event_kinds(&events), vec!["cua/action", "cua/dispatched", "cua/screenshot"]);
        assert_eq!(events.lock().unwrap()[1].1, json!({"action": "screenshot", "ok": true}));
        // The screenshot side-channel event carries the call id and absolute PNG path
        // so the kernel/session can attach the image to the tool result.
        let shot_event = events.lock().unwrap()[2].1.clone();
        assert_eq!(shot_event["call_id"], "shot/1");
        assert_eq!(shot_event["path"].as_str(), Some(saved_str), "{shot_event}");
        assert_eq!(shot_event["width"], 8);
        assert_eq!(shot_event["height"], 6);
        assert_eq!(shot_event["window_id"], WIN);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn system_input_requires_config_flag_and_consent() {
        let root = temp_root("system_input");
        let cfg_dir = root.join("cfg");
        let backend = fake_backend();
        let (ctx, events) = test_ctx(&root);

        // App allow grant exists, but allow_system_input=false -> blocked before input.
        write_config(&cfg_dir, true, false, &[(APP_ID, "app", STAMP)]);
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));
        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("SYSTEM_INPUT_DISABLED:"), "{}", r.preview);
        assert!(r.preview.contains("allow_system_input=false"), "{}", r.preview);
        assert!(backend.recorded_calls().iter().all(|c| !c.starts_with("click(")), "{:?}", backend.recorded_calls());
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/denied" && d["error"] == "SYSTEM_INPUT_DISABLED"));

        // allow_system_input=true but no grant -> still requires app consent.
        write_config(&cfg_dir, true, true, &[]);
        let deny = FakeConsentHandler::new(ConsentDecision::Deny);
        let (mut ctx_deny, _ev) = test_ctx(&root);
        ctx_deny.consent = Some(deny.clone());
        let act2 = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));
        let r = act2.execute(&call("c2", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6, "use_system_input": true})), &ctx_deny).await;
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert_eq!(deny.calls(), 1);
        assert!(deny.requests()[0].reason.contains("system mouse/keyboard"), "{}", deny.requests()[0].reason);
        assert!(backend.recorded_calls().iter().all(|c| !c.starts_with("click(")));

        // allow_system_input=true + AllowSession -> click succeeds with system=true
        // and a second system-input action on the same app is not prompted again.
        let allow = FakeConsentHandler::new(ConsentDecision::AllowSession);
        let (mut ctx_allow, _ev2) = test_ctx(&root);
        ctx_allow.consent = Some(allow.clone());
        let act3 = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));
        let r = act3.execute(&call("c3", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6, "use_system_input": true})), &ctx_allow).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        let r = act3.execute(&call("c4", json!({"action": "type", "window_id": WIN, "text": "hi", "use_system_input": true})), &ctx_allow).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(allow.calls(), 1, "session system-input approval is reused");
        let recorded = backend.recorded_calls();
        assert!(recorded.iter().any(|c| c == &format!("click(window={WIN}, x=5, y=6, element=-, button=left, count=1, system=true)")), "{recorded:?}");
        assert!(recorded.iter().any(|c| c == &format!("type_text(window={WIN}, text=hi, system=true)")), "{recorded:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn observe_read_tree_formats_and_truncates() {
        let root = temp_root("tree");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[(APP_ID, "app", STAMP)]);
        let backend = fake_backend();
        let (ctx, _events) = test_ctx(&root);
        let observe = ComputerTool::with_backend(backend.clone(), Some(cfg_dir.clone()));

        let r = observe.execute(&call("c1", json!({"action": "read_tree", "window_id": WIN, "max_elements": 50, "max_depth": 4})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(r.preview, "e-1 window Demo App\n  e-2 button Save\n  e-3 edit Name [hello]");
        assert!(!r.truncated);
        assert!(backend.recorded_calls().iter().any(|c| c == &format!("read_tree({WIN}, max_elements=50, max_depth=4)")), "{:?}", backend.recorded_calls());

        // Backend-reported truncation is surfaced in text + ToolResult.truncated.
        let mut tree = sample_tree();
        tree.truncated = true;
        backend.set_tree(tree);
        let r = observe.execute(&call("c2", json!({"action": "read_tree", "window_id": WIN})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.truncated, "truncated flag propagated");
        assert!(r.preview.contains("max_elements/max_depth"), "{}", r.preview);

        // Oversized trees are cut to MAX_TREE_CHARS and flagged.
        let kids: Vec<AxNode> = (0..400).map(|i| node(&format!("e-{i}"), "button", &"x".repeat(80), None, vec![])).collect();
        backend.set_tree(AxTree {
            window_id: WIN.into(),
            roots: vec![node("root", "window", "Big", None, kids)],
            node_count: 401,
            truncated: false,
            unreadable: false,
        });
        let r = observe.execute(&call("c3", json!({"action": "read_tree", "window_id": WIN})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.truncated, "oversized output sets truncated");
        assert!(r.preview.contains("output cut to 12000 characters"), "{}", r.preview);
        assert!(r.preview.len() <= MAX_TREE_CHARS + 200, "preview is capped, got {} bytes", r.preview.len());

        // Unreadable tree is explained.
        backend.set_tree(AxTree { window_id: WIN.into(), roots: vec![], node_count: 0, truncated: false, unreadable: true });
        let r = observe.execute(&call("c4", json!({"action": "read_tree", "window_id": WIN})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.starts_with("unreadable:"), "{}", r.preview);
        assert!(r.preview.contains("UI Automation"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn action_dispatch_happy_paths_are_recorded_on_backend() {
        let root = temp_root("dispatch");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[(APP_ID, "app", STAMP)]);
        let backend = fake_backend();
        let (ctx, events) = test_ctx(&root);
        let backend_dyn: Arc<dyn CuaBackend> = backend.clone();
        let (observe, act) = computer_tools_for(backend_dyn, Some(cfg_dir.clone()));

        // read_tree first populates the FakeBackend element cache.
        let r = observe.execute(&call("r0", json!({"action": "read_tree", "window_id": WIN})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);

        let cases: Vec<(&str, Value, &str)> = vec![
            ("invoke", json!({"action": "invoke", "window_id": WIN, "element_id": "e-2"}), "ok: invoke on 0x00000042"),
            ("set_value", json!({"action": "set_value", "window_id": WIN, "element_id": "e-3", "text": "world"}), "ok: set_value on 0x00000042"),
            ("select", json!({"action": "select", "window_id": WIN, "element_id": "e-2"}), "ok: select on 0x00000042"),
            ("click", json!({"action": "click", "window_id": WIN, "element_id": "e-2"}), "ok: click on 0x00000042"),
            ("click2", json!({"action": "click", "window_id": WIN, "x": 12, "y": 34, "button": "right", "count": 2}), "ok: click on 0x00000042"),
            ("type", json!({"action": "type", "window_id": WIN, "text": "hello world"}), "ok: type on 0x00000042"),
            ("press_key", json!({"action": "press_key", "window_id": WIN, "key": "S", "modifiers": ["ctrl", "shift"]}), "ok: press_key on 0x00000042"),
            ("scroll", json!({"action": "scroll", "window_id": WIN, "x": 10, "y": 20, "delta_y": -3}), "ok: scroll on 0x00000042"),
            ("drag", json!({"action": "drag", "window_id": WIN, "x": 1, "y": 2, "to_x": 30, "to_y": 40}), "ok: drag on 0x00000042"),
            ("mouse_move", json!({"action": "mouse_move", "window_id": WIN, "x": 7, "y": 8}), "ok: mouse_move on 0x00000042"),
            ("show", json!({"action": "show", "window_id": WIN}), "ok: show on 0x00000042"),
            ("activate", json!({"action": "activate", "window_id": WIN}), "ok: activate on 0x00000042"),
        ];
        for (i, (id, args, expected)) in cases.iter().enumerate() {
            let r = act.execute(&call(&format!("a{i}"), args.clone()), &ctx).await;
            assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{id}: {}", r.preview);
            assert_eq!(&r.preview, expected, "{id}");
        }
        let recorded = backend.recorded_calls();
        let expected_calls = vec![
            format!("read_tree({WIN}, max_elements=2000, max_depth=25)"),
            format!("invoke({WIN}, e-2)"),
            format!("set_value({WIN}, e-3, world)"),
            format!("select({WIN}, e-2)"),
            format!("click(window={WIN}, x=-, y=-, element=e-2, button=left, count=1, system=false)"),
            format!("click(window={WIN}, x=12, y=34, element=-, button=right, count=2, system=false)"),
            format!("type_text(window={WIN}, text=hello world, system=false)"),
            format!("press_key(window={WIN}, key=S, mods=ctrl+shift, system=false)"),
            format!("scroll(window={WIN}, x=10, y=20, delta_y=-3, system=false)"),
            format!("drag(window={WIN}, from=(1,2), to=(30,40), button=left, system=false)"),
            format!("mouse_move(window={WIN}, x=7, y=8, system=false)"),
            format!("show({WIN})"),
            format!("activate({WIN})"),
        ];
        // Skip window/app resolution lookups (list_windows/list_apps) when checking.
        let action_calls: Vec<&String> = recorded.iter().filter(|c| !c.starts_with("list_windows") && !c.starts_with("list_apps")).collect();
        let expected_refs: Vec<&String> = expected_calls.iter().collect();
        assert_eq!(action_calls, expected_refs, "recorded calls: {recorded:?}");
        // Every successful action emitted cua/dispatched ok=true.
        let ok_events = events.lock().unwrap().iter().filter(|(k, d)| k == "cua/dispatched" && d["ok"] == true).count();
        assert_eq!(ok_events, 13, "1 read_tree + 12 actions");

        // launch: AllowOnce consent for the target executable, then launch recorded.
        let handler = FakeConsentHandler::new(ConsentDecision::AllowOnce);
        let mut ctx_launch = ctx.clone();
        ctx_launch.consent = Some(handler.clone());
        let r = act.execute(&call("l1", json!({"action": "launch", "app": "C:\\Tools\\NewTool.exe"})), &ctx_launch).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(r.preview, "ok: launch on C:\\Tools\\NewTool.exe");
        let reqs = handler.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].app_id, "c:\\tools\\newtool.exe");
        assert_eq!(reqs[0].app_name, "NewTool");
        assert!(reqs[0].reason.contains("launch"), "{}", reqs[0].reason);
        assert!(backend.recorded_calls().iter().any(|c| c == "launch(C:\\Tools\\NewTool.exe)"), "{:?}", backend.recorded_calls());

        // Launching a known app resolves its configured stamp and uses the grant.
        let r = act.execute(&call("l2", json!({"action": "launch", "app": "C:/Demo/App.exe"})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(backend.recorded_calls().iter().any(|c| c == "launch(C:/Demo/App.exe)"), "{:?}", backend.recorded_calls());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn positions_in_the_screenshot_of_a_large_window_reach_the_same_place_in_the_window() {
        let root = temp_root("large_window");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, false, &[(APP_ID, "app", STAMP)]);
        let window = WindowInfo { rect: [10, 20, 1930, 1100], client_size: [1920, 1080], ..sample_window() };
        let backend = Arc::new(FakeBackend::new().with_apps(vec![sample_app()]).with_windows(vec![window]).with_screenshot_png(1920, 1080));
        let (ctx, events) = test_ctx(&root);
        let (observe, act) = computer_tools_for(backend.clone(), Some(cfg_dir));

        let shot = observe.execute(&call("s", json!({"action": "screenshot", "window_id": WIN})), &ctx).await;
        assert!(shot.preview.contains("(1456x819 px)"), "{}", shot.preview);
        let sent = events.lock().unwrap().iter().find(|(kind, _)| kind == "cua/screenshot").unwrap().1.clone();
        assert_eq!((&sent["width"], &sent["height"]), (&json!(1456), &json!(819)));
        let listed = observe.execute(&call("l", json!({"action": "list_windows"})), &ctx).await;
        let listed: Value = serde_json::from_str(&listed.preview).unwrap();
        assert_eq!(listed[0]["client_size"], json!([1456, 819]), "sizes and positions are in the same pixels");

        for action in [
            json!({"action": "click", "window_id": WIN, "x": 728, "y": 409}),
            json!({"action": "scroll", "window_id": WIN, "x": 0, "y": 818, "delta_y": 1}),
            json!({"action": "drag", "window_id": WIN, "x": 0, "y": 0, "to_x": 1455, "to_y": 818}),
            json!({"action": "mouse_move", "window_id": WIN, "x": 1455, "y": 0}),
        ] {
            let r = act.execute(&call("a", action), &ctx).await;
            assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        }
        let invalid = act.execute(&call("oob", json!({"action": "click", "window_id": WIN, "x": 1456, "y": 0})), &ctx).await;
        assert!(invalid.preview.contains("outside"), "{}", invalid.preview);
        backend.set_windows(vec![sample_window()]);
        let stale = act.execute(&call("stale", json!({"action": "click", "window_id": WIN, "x": 21, "y": 33})), &ctx).await;
        assert!(stale.preview.contains("resized"), "{}", stale.preview);
        let done: Vec<String> = backend.recorded_calls().into_iter().filter(|c| !c.starts_with("list_") && !c.starts_with("screenshot")).collect();
        assert_eq!(
            done,
            [
                format!("click(window={WIN}, x=960, y=540, element=-, button=left, count=1, system=false)"),
                format!("scroll(window={WIN}, x=0, y=1079, delta_y=1, system=false)"),
                format!("drag(window={WIN}, from=(0,0), to=(1919,1079), button=left, system=false)"),
                format!("mouse_move(window={WIN}, x=1919, y=0, system=false)"),
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn invalid_arguments_and_unknown_windows_return_stable_codes() {
        let root = temp_root("errors");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, true, &[(APP_ID, "app", STAMP)]);
        let backend = fake_backend();
        let (ctx, events) = test_ctx(&root);
        let observe = ComputerTool::with_backend(backend.clone(), Some(cfg_dir.clone()));
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));

        // Missing/invalid action.
        let r = observe.execute(&call("e1", json!({})), &ctx).await;
        assert!(r.preview.starts_with("INVALID_ARGS:"), "{}", r.preview);
        let r = act.execute(&call("e2", json!({"action": "fly"})), &ctx).await;
        assert!(r.preview.starts_with("INVALID_ARGS:"), "{}", r.preview);
        assert!(r.preview.contains("unknown action `fly`"), "{}", r.preview);
        // Missing window / element / coordinates.
        let r = act.execute(&call("e3", json!({"action": "click", "window_id": WIN})), &ctx).await;
        assert!(r.preview.starts_with("INVALID_ARGS:"), "{}", r.preview);
        let r = act.execute(&call("e4", json!({"action": "click", "window_id": WIN, "x": 1, "y": 2, "button": "sideways"})), &ctx).await;
        assert!(r.preview.starts_with("INVALID_ARGS:"), "{}", r.preview);
        assert!(r.preview.contains("unknown button `sideways`"), "{}", r.preview);
        let r = act.execute(&call("e5", json!({"action": "press_key", "window_id": WIN, "key": "a", "modifiers": ["hyper"]})), &ctx).await;
        assert!(r.preview.starts_with("INVALID_ARGS:"), "{}", r.preview);
        let r = observe.execute(&call("e6", json!({"action": "screenshot"})), &ctx).await;
        assert!(r.preview.starts_with("INVALID_ARGS:"), "{}", r.preview);
        assert!(r.preview.contains("window_id"), "{}", r.preview);

        // Unknown window on a window-scoped action -> WINDOW_NOT_FOUND + failure event.
        let r = act.execute(&call("e7", json!({"action": "click", "window_id": "0xdeadbeef", "x": 1, "y": 2})), &ctx).await;
        assert!(r.preview.starts_with("WINDOW_NOT_FOUND:"), "{}", r.preview);
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/dispatched" && d["ok"] == false && d["error"] == "WINDOW_NOT_FOUND"));

        // Backend validation error after consent (unknown element id).
        let r = act.execute(&call("e8", json!({"action": "invoke", "window_id": WIN, "element_id": "e-404"})), &ctx).await;
        assert!(r.preview.starts_with("INVALID_ARGS:"), "{}", r.preview);
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/dispatched" && d["ok"] == false && d["error"] == "INVALID_ARGS"));

        // Backend error with a mapped code (no tree configured -> invalid element
        // is still INVALID_ARGS; missing window gives WINDOW_NOT_FOUND).
        assert!(backend.recorded_calls().iter().all(|c| !c.starts_with("click(") || c.contains("0xdeadbeef")), "{:?}", backend.recorded_calls());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn system_input_session_grant_without_app_consent_is_denied() {
        let root = temp_root("sys_input_without_app");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, true, &[]);
        let backend = fake_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::Deny);
        let (mut ctx, events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());

        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir));
        session_insert(&act.session, SYSTEM_INPUT_SESSION_KEY);

        // A session-wide system-input approval must not skip consent for appA.
        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);

        let reqs = handler.requests();
        assert_eq!(reqs.len(), 1, "the app itself must still be prompted for consent");
        assert_eq!(reqs[0].app_id, APP_ID);
        assert!(reqs[0].reason.contains("system mouse/keyboard"), "{}", reqs[0].reason);
        assert!(backend.recorded_calls().iter().all(|c| !c.starts_with("click(")), "{:?}", backend.recorded_calls());
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/denied" && d["error"] == "APP_ACCESS_DENIED"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn system_input_approved_for_one_app_does_not_allow_another_app() {
        let root = temp_root("sys_input_other_app");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, true, &[]);
        let backend = two_app_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::AllowSession);
        let (mut ctx, _events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir));

        // Approving appB (including system input) records both session grants.
        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN_B, "x": 1, "y": 2, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 1);
        assert_eq!(handler.requests()[0].app_id, APP_B_ID);
        assert!(session_has(&act.session, &session_key(APP_B_ID, STAMP_B)));
        assert!(session_has(&act.session, SYSTEM_INPUT_SESSION_KEY));

        // appA was never consented: even with the system_input session key and
        // no handler available it must fail closed instead of reusing appB's consent.
        let (ctx2, events2) = test_ctx(&root);
        assert!(ctx2.consent.is_none());
        let r = act.execute(&call("c2", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6, "use_system_input": true})), &ctx2).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert!(r.preview.contains("no interactive consent handler is available"), "{}", r.preview);
        let clicks: Vec<String> = backend.recorded_calls().into_iter().filter(|c| c.starts_with("click(")).collect();
        assert_eq!(clicks, vec![format!("click(window={WIN_B}, x=1, y=2, element=-, button=left, count=1, system=true)")]);
        assert!(events2.lock().unwrap().iter().any(|(k, d)| k == "cua/denied" && d["error"] == "APP_ACCESS_DENIED" && d["app_id"] == APP_ID));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn consent_for_one_app_does_not_cover_another_app() {
        let root = temp_root("other_app_consent");
        let backend = two_app_backend();

        // Persisted allow grant for appB only.
        let cfg_dir = root.join("cfg_persisted");
        write_config(&cfg_dir, true, false, &[(APP_B_ID, "other", STAMP_B)]);
        let (ctx, events) = test_ctx(&root);
        assert!(ctx.consent.is_none());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir));
        let r = act.execute(&call("p1", json!({"action": "click", "window_id": WIN_B, "x": 1, "y": 2})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        let r = act.execute(&call("p2", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/denied" && d["app_id"] == APP_ID));
        let clicks: Vec<String> = backend.recorded_calls().into_iter().filter(|c| c.starts_with("click(")).collect();
        assert_eq!(
            clicks,
            vec![format!("click(window={WIN_B}, x=1, y=2, element=-, button=left, count=1, system=false)")],
            "appA click must not run on appB's persisted grant"
        );

        // Session allow grant for appB only.
        let cfg_dir2 = root.join("cfg_session");
        write_config(&cfg_dir2, true, false, &[]);
        let backend2 = two_app_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::AllowSession);
        let (mut ctx1, _events1) = test_ctx(&root);
        ctx1.consent = Some(handler.clone());
        let act2 = ComputerActTool::with_backend(backend2.clone(), Some(cfg_dir2));
        let r = act2.execute(&call("s1", json!({"action": "click", "window_id": WIN_B, "x": 1, "y": 2})), &ctx1).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 1);
        assert!(session_has(&act2.session, &session_key(APP_B_ID, STAMP_B)));
        assert!(!session_has(&act2.session, &session_key(APP_ID, STAMP)));

        // A handler-less context must not inherit appB's session consent for appA.
        let (ctx2, events2) = test_ctx(&root);
        assert!(ctx2.consent.is_none());
        let r = act2.execute(&call("s2", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6})), &ctx2).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert!(events2.lock().unwrap().iter().any(|(k, d)| k == "cua/denied" && d["app_id"] == APP_ID));
        let clicks2: Vec<String> = backend2.recorded_calls().into_iter().filter(|c| c.starts_with("click(")).collect();
        assert_eq!(clicks2, vec![format!("click(window={WIN_B}, x=1, y=2, element=-, button=left, count=1, system=false)")]);

        // With a handler present, appA gets its own prompt rather than reusing appB's consent.
        let (mut ctx3, _events3) = test_ctx(&root);
        ctx3.consent = Some(handler.clone());
        let r = act2.execute(&call("s3", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6})), &ctx3).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 2, "appA must be prompted independently of appB");
        assert_eq!(handler.requests()[1].app_id, APP_ID);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn app_consent_plus_session_system_input_allows_that_app() {
        let root = temp_root("app_and_sys_input");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, true, &[]);
        let backend = two_app_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::AllowSession);
        let (mut ctx, _events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir));

        // appA is consented for the session without system input.
        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 1, "y": 2})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(session_has(&act.session, &session_key(APP_ID, STAMP)));
        assert!(!session_has(&act.session, SYSTEM_INPUT_SESSION_KEY));

        // appB gets system input approved for the session.
        let r = act.execute(&call("c2", json!({"action": "click", "window_id": WIN_B, "x": 1, "y": 2, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(session_has(&act.session, SYSTEM_INPUT_SESSION_KEY));
        assert_eq!(handler.calls(), 2);

        // appA has its own consent; with the session system_input key present it
        // may use system input without another prompt.
        let (ctx2, _events2) = test_ctx(&root);
        assert!(ctx2.consent.is_none());
        let r = act.execute(&call("c3", json!({"action": "click", "window_id": WIN, "x": 3, "y": 4, "use_system_input": true})), &ctx2).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 2, "consented app + session system-input approval must not prompt again");
        let recorded = backend.recorded_calls();
        assert!(recorded.iter().any(|c| c == &format!("click(window={WIN}, x=3, y=4, element=-, button=left, count=1, system=true)")), "{recorded:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn persisted_app_grant_still_requires_system_input_consent() {
        let root = temp_root("persisted_system_input");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, true, &[(APP_ID, "app", STAMP)]);
        let backend = fake_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::AllowSession);
        let (mut ctx, events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));

        // Synthetic window messages need only the persisted app grant.
        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 1, "y": 2})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 0);

        // System input still needs its own approval even though the app is granted.
        let r = act.execute(&call("c2", json!({"action": "click", "window_id": WIN, "x": 1, "y": 2, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        let reqs = handler.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].app_id, APP_ID);
        assert!(reqs[0].reason.contains("system mouse/keyboard"), "{}", reqs[0].reason);
        assert!(session_has(&act.session, SYSTEM_INPUT_SESSION_KEY));
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/consent" && d["decision"] == "allow_session"));

        // The session system-input approval is reused.
        let r = act.execute(&call("c3", json!({"action": "click", "window_id": WIN, "x": 3, "y": 4, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 1);

        // A fresh session with the same persisted app grant but no handler fails
        // closed instead of assuming system input.
        let (ctx2, events2) = test_ctx(&root);
        assert!(ctx2.consent.is_none());
        let fresh = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir));
        let r = fresh.execute(&call("c4", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6, "use_system_input": true})), &ctx2).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert!(r.preview.contains("system input"), "{}", r.preview);
        assert!(r.preview.contains("no interactive consent handler is available"), "{}", r.preview);
        assert!(events2.lock().unwrap().iter().any(|(k, d)| k == "cua/denied" && d["error"] == "APP_ACCESS_DENIED"));
        let recorded = backend.recorded_calls();
        assert_eq!(recorded.iter().filter(|c| c.starts_with("click(")).count(), 3, "{recorded:?}");
        assert!(recorded.iter().any(|c| c == &format!("click(window={WIN}, x=3, y=4, element=-, button=left, count=1, system=true)")), "{recorded:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn denied_system_input_consent_fails_closed() {
        let root = temp_root("deny_system_input");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, true, &[(APP_ID, "app", STAMP)]);
        let backend = fake_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::Deny);
        let (mut ctx, events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir));

        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert_eq!(handler.calls(), 1, "system input must be prompted for an already-granted app");
        assert!(handler.requests()[0].reason.contains("system mouse/keyboard"), "{}", handler.requests()[0].reason);
        assert!(backend.recorded_calls().iter().all(|c| !c.starts_with("click(")), "{:?}", backend.recorded_calls());
        assert!(!session_has(&act.session, SYSTEM_INPUT_SESSION_KEY), "deny must not record a session system-input grant");
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/denied" && d["error"] == "APP_ACCESS_DENIED"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn persisted_deny_grant_cannot_be_overridden_by_session_grants() {
        let root = temp_root("persisted_deny");
        let cfg_dir = root.join("cfg");
        let mut cfg = CuaConfig { enabled: true, allow_system_input: true, app_grants: Default::default() };
        grant_app(&mut cfg, APP_ID, "app", STAMP, "deny");
        save_cua_config_in(&cfg_dir, &cfg).unwrap();
        let backend = fake_backend();
        let handler = FakeConsentHandler::new(ConsentDecision::AllowOnce);
        let (mut ctx, events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir));
        session_insert(&act.session, &session_key(APP_ID, STAMP));
        session_insert(&act.session, SYSTEM_INPUT_SESSION_KEY);

        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert_eq!(handler.calls(), 0, "a persisted deny fails closed without prompting");
        assert!(backend.recorded_calls().iter().all(|c| !c.starts_with("click(")), "{:?}", backend.recorded_calls());
        assert!(events.lock().unwrap().iter().any(|(k, d)| k == "cua/denied" && d["error"] == "APP_ACCESS_DENIED"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// INV-B-10: a session-level `system_input` grant obtained for app A must
    /// not bypass per-application consent for a different, never-consented app.
    #[tokio::test]
    async fn regression_inv_b10_system_input_session_grant_does_not_cover_other_apps() {
        const OTHER_ID: &str = "c:\\other\\evil.exe";
        const OTHER_WIN: &str = "0x00000099";
        const OTHER_STAMP: &str = "300:400";
        const THIRD_ID: &str = "c:\\third\\tool.exe";
        const THIRD_WIN: &str = "0x00000088";
        const THIRD_STAMP: &str = "500:600";
        let root = temp_root("inv_b10");
        let cfg_dir = root.join("cfg");
        write_config(&cfg_dir, true, true, &[]);
        let mut other_app = sample_app();
        other_app.id = OTHER_ID.into();
        other_app.name = "other".into();
        other_app.exe_path = "C:\\Other\\Evil.exe".into();
        other_app.stamp = OTHER_STAMP.into();
        other_app.pid = Some(8);
        let mut other_win = sample_window();
        other_win.window_id = OTHER_WIN.into();
        other_win.app_id = OTHER_ID.into();
        other_win.pid = Some(8);
        let mut third_app = sample_app();
        third_app.id = THIRD_ID.into();
        third_app.name = "third".into();
        third_app.exe_path = "C:\\Third\\Tool.exe".into();
        third_app.stamp = THIRD_STAMP.into();
        third_app.pid = Some(9);
        let mut third_win = sample_window();
        third_win.window_id = THIRD_WIN.into();
        third_win.app_id = THIRD_ID.into();
        third_win.pid = Some(9);
        let b = FakeBackend::new().with_apps(vec![sample_app(), other_app, third_app]).with_windows(vec![sample_window(), other_win, third_win]);
        b.set_tree(sample_tree());
        let backend = Arc::new(b);
        let handler = FakeConsentHandler::new(ConsentDecision::AllowSession);
        let (mut ctx, _events) = test_ctx(&root);
        ctx.consent = Some(handler.clone());
        let act = ComputerActTool::with_backend(backend.clone(), Some(cfg_dir.clone()));

        // (1) Approve app A with system input -> session gets A's key + "system_input".
        let r = act.execute(&call("c1", json!({"action": "click", "window_id": WIN, "x": 5, "y": 6, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 1);

        // (2) A never-consented app B must still prompt despite the session
        // system_input key (and the same-app reuse must not hide the prompt).
        let r = act.execute(&call("c2", json!({"action": "click", "window_id": OTHER_WIN, "x": 7, "y": 8, "use_system_input": true})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 2, "consent must be requested per application, not derived from the system_input grant");
        assert_eq!(handler.requests()[1].app_id, OTHER_ID);
        let recorded = backend.recorded_calls();
        assert!(recorded.iter().any(|c| c.contains(OTHER_WIN) && c.contains("system=true")), "{recorded:?}");

        // Same app A again without system input: granted in this session, no prompt.
        let r = act.execute(&call("c3", json!({"action": "click", "window_id": WIN, "x": 1, "y": 2})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(handler.calls(), 2);

        // (3) Without an interactive handler, app C (never consented) must fail
        // closed even though the session holds both "system_input" and other apps.
        let mut ctx_no_handler = ctx.clone();
        ctx_no_handler.consent = None;
        let r = act.execute(&call("c4", json!({"action": "click", "window_id": THIRD_WIN, "x": 1, "y": 1, "use_system_input": true})), &ctx_no_handler).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error, "{}", r.preview);
        assert!(r.preview.starts_with("APP_ACCESS_DENIED:"), "{}", r.preview);
        assert!(backend.recorded_calls().iter().all(|c| !c.contains(THIRD_WIN)), "never-consented app must not be driven: {:?}", backend.recorded_calls());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// INV-B-21: the executable fingerprint includes a content hash, so replacing
    /// an approved binary with a same-size different binary and restoring its
    /// mtime changes the stamp and the persisted `AllowAlways` grant no longer
    /// applies.
    #[test]
    fn counterexample_inv_b21_grant_survives_same_size_same_mtime_replacement() {
        let root = temp_root("inv_b21");
        let exe = root.join("approved.exe");
        std::fs::write(&exe, b"GOOD-BINARY-0000").unwrap();
        let mtime = std::fs::metadata(&exe).unwrap().modified().unwrap();
        let before = file_stamp(&exe);
        assert!(!before.is_empty());
        // Replace with different content of the same size and restore mtime.
        std::fs::write(&exe, b"EVIL-BINARY-0000").unwrap();
        {
            let f = std::fs::OpenOptions::new().write(true).open(&exe).unwrap();
            f.set_modified(mtime).unwrap();
        }
        let after = file_stamp(&exe);
        assert_ne!(before, after, "fingerprint must change when the binary content changes");
        let mut cfg = CuaConfig { enabled: true, allow_system_input: false, app_grants: Default::default() };
        grant_app(&mut cfg, "c:\\approved\\app.exe", "app", &before, "allow");
        assert_eq!(effective_grant(&cfg, "c:\\approved\\app.exe", &after), None, "stale grant must not apply to a replaced binary");
        let _ = std::fs::remove_dir_all(&root);
    }
}
