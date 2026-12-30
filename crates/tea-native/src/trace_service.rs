//! Agent Trace capture service and trace viewer data API for the native app.
//!
//! * **Capture** — [`TraceCapture`] runs the loopback capture proxy from
//!   `tea-capture` for Claude Code (`/a/claude`) and Codex (`/a/codex`) and
//!   publishes the two route URLs through [`CAPTURE_CLAUDE_ENV`] /
//!   [`CAPTURE_CODEX_ENV`]; `tea-agents` reads those variables when it spawns
//!   a child so the child's model traffic passes through the local proxy.
//!   Captured exchanges are appended to `<config dir>/agent-trace/captured-
//!   claude.jsonl` and `captured-codex.jsonl`.
//! * **Upstream resolution** — pure helpers read only the upstream base URL:
//!   Claude Code's `env.ANTHROPIC_BASE_URL` from `<claude home>/settings.json`
//!   and Codex's `[model_providers.<model_provider>] base_url` from
//!   `<codex home>/config.toml`. No credentials are ever read, logged or
//!   returned by this module.
//! * **Trace conversion** — [`record_from_exchange`] maps one
//!   [`CapturedExchange`] into a [`TraceRecord`] (Anthropic Messages, OpenAI
//!   Responses and OpenAI chat request bodies are understood).
//! * **Viewer data API** — [`list_trace_sessions_in`] /
//!   [`list_trace_sessions_in_with_homes`] list Tea sessions, Claude Code
//!   transcripts, Codex rollouts and captured files; [`load_trace_records`]
//!   loads the records of one [`TraceSessionSummary`].

use serde_json::{json, Map, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tea_capture::{CapturedExchange, ExchangeSink, JsonlSink, ProxyConfig, ProxyHandle, Route};
use tea_trace::{CallRole, ModelRequest, ModelResponse, ToolCallView, TraceRecord, TraceSource, TraceUsage};

/// Environment variable holding the loopback base URL Claude Code must use
/// while Agent Trace capture is running (`tea-agents` maps it to
/// `ANTHROPIC_BASE_URL` for the child process).
pub const CAPTURE_CLAUDE_ENV: &str = "TEA_CAPTURE_CLAUDE_BASE_URL";
/// Environment variable holding the loopback base URL Codex must use while
/// Agent Trace capture is running (`tea-agents` maps it to a
/// `-c model_providers.<name>.base_url` override for the child process).
pub const CAPTURE_CODEX_ENV: &str = "TEA_CAPTURE_CODEX_BASE_URL";

/// Capture route name for Claude Code traffic.
pub const ROUTE_CLAUDE: &str = "claude";
/// Capture route path prefix for Claude Code traffic.
pub const CLAUDE_ROUTE_PREFIX: &str = "/a/claude";
/// Capture route name for Codex traffic.
pub const ROUTE_CODEX: &str = "codex";
/// Capture route path prefix for Codex traffic.
pub const CODEX_ROUTE_PREFIX: &str = "/a/codex";

/// Upstream used for Claude Code when neither an explicit base nor
/// `~/.claude/settings.json` names one.
pub const DEFAULT_CLAUDE_UPSTREAM: &str = "https://api.anthropic.com";
/// Upstream used for Codex when `~/.codex/config.toml` does not name one.
pub const DEFAULT_CODEX_UPSTREAM: &str = "https://api.openai.com/v1";

/// Directory under the config dir holding captured traffic and its JSONL files.
pub const CAPTURE_DIR_NAME: &str = "agent-trace";
/// Captured exchanges for the `claude` route.
pub const CAPTURED_CLAUDE_FILE: &str = "captured-claude.jsonl";
/// Captured exchanges for the `codex` route.
pub const CAPTURED_CODEX_FILE: &str = "captured-codex.jsonl";

/// Prefix of the session id / summary id used for captured proxy traffic.
pub const CAPTURED_SESSION_PREFIX: &str = "capture:";

/// Record counts are computed by parsing files up to this size; larger files
/// report `0` so listing huge transcript directories stays cheap.
const MAX_COUNT_PARSE_BYTES: u64 = 2 * 1024 * 1024;
/// Number of leading event lines scanned for a cheap Tea session title.
const MAX_TITLE_SCAN_LINES: usize = 200;
/// Longest title derived from an event file, in characters.
const TITLE_MAX_CHARS: usize = 80;

/// Loopback bind address for the capture proxy: an ephemeral port on
/// `127.0.0.1` so several instances never collide.
pub fn default_bind_addr() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

// ---------------------------------------------------------------------------
// Upstream resolution (pure, reads only base URLs)
// ---------------------------------------------------------------------------

/// Resolve the Claude Code upstream base URL.
///
/// Precedence: `explicit_base` when non-empty, else
/// `<claude_home>/settings.json` → `env.ANTHROPIC_BASE_URL` when non-empty,
/// else [`DEFAULT_CLAUDE_UPSTREAM`]. `claude_home` is Claude Code's config
/// directory (`~/.claude` or `$CLAUDE_CONFIG_DIR`); pass `None` to skip the
/// settings file. Only the `env.ANTHROPIC_BASE_URL` value is read.
pub fn resolve_claude_upstream(explicit_base: Option<&str>, claude_home: Option<&Path>) -> String {
    if let Some(base) = explicit_base.map(str::trim).filter(|base| !base.is_empty()) {
        return base.to_string();
    }
    if let Some(home) = claude_home {
        if let Some(base) = claude_settings_base_url(&home.join("settings.json")) {
            return base;
        }
    }
    DEFAULT_CLAUDE_UPSTREAM.to_string()
}

fn claude_settings_base_url(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let base = value.get("env")?.get("ANTHROPIC_BASE_URL")?.as_str()?.trim();
    (!base.is_empty()).then(|| base.to_string())
}

/// Resolve the Codex upstream base URL.
///
/// Reads `model_provider` and the matching `[model_providers.<name>]`
/// `base_url` from `<codex_home>/config.toml`; falls back to
/// [`DEFAULT_CODEX_UPSTREAM`] when the home, file, provider or key is absent
/// or blank. `codex_home` is Codex's home directory (`~/.codex` or
/// `$CODEX_HOME`). Only those two keys are read.
pub fn resolve_codex_upstream(codex_home: Option<&Path>) -> String {
    if let Some(home) = codex_home {
        if let Some(base) = std::fs::read_to_string(home.join("config.toml")).ok().and_then(|raw| parse_codex_provider_base_url(&raw)) {
            return base;
        }
    }
    DEFAULT_CODEX_UPSTREAM.to_string()
}

/// Line-oriented parser for the small subset of `config.toml` needed here:
/// top-level `model_provider = "..."` and `[model_providers.<name>]`
/// `base_url = "..."`. Handles double/single quoted values, inline `#`
/// comments and quoted table keys (`[model_providers."name"]`).
fn parse_codex_provider_base_url(text: &str) -> Option<String> {
    let mut provider: Option<String> = None;
    let mut section: Option<String> = None;
    let mut provider_bases: Vec<(String, String)> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            section = Some(rest.trim().to_string());
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = parse_toml_scalar(value);
        match section.as_deref() {
            None => {
                if key == "model_provider" {
                    if let Some(value) = value.filter(|value| !value.is_empty()) {
                        provider = Some(value);
                    }
                }
            }
            Some(section) => {
                let Some(name) = section.strip_prefix("model_providers.") else {
                    continue;
                };
                let name = parse_toml_scalar(name).unwrap_or_else(|| name.trim().to_string());
                // Only the direct `[model_providers.<name>]` table, not nested subtables.
                if name.is_empty() || name.contains('.') {
                    continue;
                }
                if key == "base_url" {
                    if let Some(base) = value.filter(|base| !base.is_empty()) {
                        provider_bases.push((name, base));
                    }
                }
            }
        }
    }
    let provider = provider?;
    provider_bases.into_iter().rev().find(|(name, _)| *name == provider).map(|(_, base)| base)
}

/// Parse one TOML scalar value: a quoted string (`"..."` / `'...'`) or a bare
/// token, dropping trailing inline comments. Returns `None` when unterminated.
fn parse_toml_scalar(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let first = raw.chars().next()?;
    if first == '"' || first == '\'' {
        let mut out = String::new();
        let mut escaped = false;
        for ch in raw[first.len_utf8()..].chars() {
            if first == '"' && escaped {
                out.push(ch);
                escaped = false;
            } else if first == '"' && ch == '\\' {
                escaped = true;
            } else if ch == first {
                return Some(out.trim().to_string());
            } else {
                out.push(ch);
            }
        }
        return None;
    }
    let value = raw.split('#').next().unwrap_or("").trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Proxy routes for the two capture endpoints: `claude` (`/a/claude`) and
/// `codex` (`/a/codex`), each forwarding to its resolved upstream.
pub fn capture_routes(claude_upstream: impl Into<String>, codex_upstream: impl Into<String>) -> Vec<Route> {
    vec![
        Route { name: ROUTE_CLAUDE.to_string(), prefix: CLAUDE_ROUTE_PREFIX.to_string(), upstream: claude_upstream.into() },
        Route { name: ROUTE_CODEX.to_string(), prefix: CODEX_ROUTE_PREFIX.to_string(), upstream: codex_upstream.into() },
    ]
}

// ---------------------------------------------------------------------------
// TraceCapture lifecycle
// ---------------------------------------------------------------------------

/// Snapshot of the capture proxy state for the settings UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceCaptureStatus {
    /// True while the loopback proxy is accepting connections.
    pub running: bool,
    /// Bound loopback address (resolved ephemeral port), when running.
    pub addr: Option<SocketAddr>,
    /// Loopback base URL for Claude Code (`http://127.0.0.1:<port>/a/claude`).
    pub claude_url: Option<String>,
    /// Loopback base URL for Codex (`http://127.0.0.1:<port>/a/codex`).
    pub codex_url: Option<String>,
    /// Directory holding the captured JSONL files (`<config dir>/agent-trace`).
    pub capture_dir: PathBuf,
    /// Proxy start failure, when capture could not be started.
    pub error: Option<String>,
}

type EnvSetter = Box<dyn Fn(&str, Option<&str>) + Send + Sync>;

/// Running (or stopped) Agent Trace capture proxy.
///
/// Dropping the value stops the proxy and removes the capture environment
/// variables, like [`TraceCapture::stop`].
pub struct TraceCapture {
    proxy: Option<ProxyHandle>,
    capture_dir: PathBuf,
    claude_url: Option<String>,
    codex_url: Option<String>,
    error: Option<String>,
    set_env: Option<EnvSetter>,
}

impl TraceCapture {
    /// Start capture with the process environment and the real homes:
    /// `$ANTHROPIC_BASE_URL` (when set) as the explicit Claude upstream,
    /// [`tea_trace::claude_config_dir`] and [`tea_trace::codex_home`] for the
    /// upstream settings files, and `std::env::set_var`/`remove_var` for
    /// publishing/removing [`CAPTURE_CLAUDE_ENV`] and [`CAPTURE_CODEX_ENV`].
    pub fn start_with(config_dir: &Path, bind: SocketAddr) -> Self {
        let claude_home = tea_trace::claude_config_dir();
        let codex_home = tea_trace::codex_home();
        let explicit_claude_base = std::env::var("ANTHROPIC_BASE_URL").ok();
        Self::start_with_env(config_dir, bind, claude_home.as_deref(), codex_home.as_deref(), explicit_claude_base.as_deref(), |key, value| match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        })
    }

    /// Start capture with explicit homes and a pluggable environment setter.
    ///
    /// `claude_home` / `codex_home` are the Claude Code / Codex config
    /// directories used for upstream resolution (pass `None` to skip them, as
    /// hermetic tests do). `explicit_claude_base` overrides the Claude
    /// upstream when non-empty. `set_env` receives `(name, Some(value))` for
    /// each route URL once the proxy is listening and `(name, None)` from
    /// [`TraceCapture::stop`] / drop.
    ///
    /// On failure (sinks or proxy could not start) the returned capture has
    /// `running = false`, `error = Some(message)` and `set_env` is never
    /// called.
    pub fn start_with_env(
        config_dir: &Path,
        bind: SocketAddr,
        claude_home: Option<&Path>,
        codex_home: Option<&Path>,
        explicit_claude_base: Option<&str>,
        set_env: impl Fn(&str, Option<&str>) + Send + Sync + 'static,
    ) -> Self {
        let capture_dir = config_dir.join(CAPTURE_DIR_NAME);
        let started = start_capture(&capture_dir, bind, resolve_claude_upstream(explicit_claude_base, claude_home), resolve_codex_upstream(codex_home));
        match started {
            Ok((proxy, claude_url, codex_url)) => {
                set_env(CAPTURE_CLAUDE_ENV, Some(&claude_url));
                set_env(CAPTURE_CODEX_ENV, Some(&codex_url));
                Self {
                    proxy: Some(proxy),
                    capture_dir,
                    claude_url: Some(claude_url),
                    codex_url: Some(codex_url),
                    error: None,
                    set_env: Some(Box::new(set_env)),
                }
            }
            Err(message) => Self { proxy: None, capture_dir, claude_url: None, codex_url: None, error: Some(message), set_env: None },
        }
    }

    /// A stopped capture bound to `config_dir` (no proxy, no environment
    /// variables touched).
    pub fn stopped(config_dir: &Path) -> Self {
        Self { proxy: None, capture_dir: config_dir.join(CAPTURE_DIR_NAME), claude_url: None, codex_url: None, error: None, set_env: None }
    }

    /// Stop the proxy (if running), remove the capture environment variables
    /// and clear any recorded error. Idempotent.
    pub fn stop(&mut self) {
        if let Some(proxy) = self.proxy.take() {
            proxy.stop();
        }
        self.claude_url = None;
        self.codex_url = None;
        self.error = None;
        if let Some(set_env) = self.set_env.take() {
            set_env(CAPTURE_CLAUDE_ENV, None);
            set_env(CAPTURE_CODEX_ENV, None);
        }
    }

    /// True while the proxy is accepting connections.
    #[allow(dead_code)] // public lifecycle status for the trace settings UI (follow-up task)
    pub fn is_running(&self) -> bool {
        self.proxy.as_ref().is_some_and(ProxyHandle::is_running)
    }

    /// Directory holding the captured JSONL files.
    #[allow(dead_code)] // accessor for the trace settings UI (follow-up task)
    pub fn capture_dir(&self) -> &Path {
        &self.capture_dir
    }

    /// Current proxy state for the settings UI.
    #[allow(dead_code)] // read by the trace settings UI (follow-up task)
    pub fn status(&self) -> TraceCaptureStatus {
        TraceCaptureStatus {
            running: self.is_running(),
            addr: self.proxy.as_ref().map(|proxy| proxy.addr),
            claude_url: self.claude_url.clone(),
            codex_url: self.codex_url.clone(),
            capture_dir: self.capture_dir.clone(),
            error: self.error.clone(),
        }
    }
}

impl Drop for TraceCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Open the two per-route JSONL sinks and start the proxy. The returned URLs
/// are the loopback base URLs for the `claude` and `codex` routes.
fn start_capture(capture_dir: &Path, bind: SocketAddr, claude_upstream: String, codex_upstream: String) -> Result<(ProxyHandle, String, String), String> {
    let claude_sink = JsonlSink::open(capture_dir.join(CAPTURED_CLAUDE_FILE))?;
    let codex_sink = JsonlSink::open(capture_dir.join(CAPTURED_CODEX_FILE))?;
    let claude_handle = claude_sink.sink();
    let codex_handle = codex_sink.sink();
    let sink: ExchangeSink = Arc::new(move |exchange: CapturedExchange| match exchange.route.as_str() {
        ROUTE_CLAUDE => claude_handle(exchange),
        ROUTE_CODEX => codex_handle(exchange),
        _ => {}
    });
    let config = ProxyConfig { bind, routes: capture_routes(claude_upstream, codex_upstream) };
    let proxy = tea_capture::start(config, sink)?;
    let claude_url = proxy.route_url(ROUTE_CLAUDE).ok_or_else(|| "capture proxy missing the claude route".to_string())?;
    let codex_url = proxy.route_url(ROUTE_CODEX).ok_or_else(|| "capture proxy missing the codex route".to_string())?;
    Ok((proxy, claude_url, codex_url))
}

// ---------------------------------------------------------------------------
// Captured exchange → TraceRecord
// ---------------------------------------------------------------------------

/// Map one captured loopback exchange into a [`TraceRecord`].
///
/// `route` selects the source (`claude` → Claude, `codex` → Codex, anything
/// else → Tea) and the session id `capture:<route>`. The request is
/// reconstructed from `ex.request_json`:
///
/// * Anthropic Messages — `model`, `system` (string or text blocks joined with
///   `"\n\n"`), `messages`, `tools`, remaining keys as `params`;
/// * OpenAI Responses — `model`, `instructions` as `system`, `input` as
///   `messages`, `tools`, remaining keys as `params`;
/// * OpenAI chat — `model`, `messages`, `tools`, remaining keys as `params`.
///
/// The response is mapped from `ex.summary`; a diagnostic `note` records the
/// route, HTTP status and elapsed time.
#[allow(dead_code)] // public converter for the trace viewer (follow-up task)
pub fn record_from_exchange(route: &str, ex: &CapturedExchange) -> TraceRecord {
    let source = match route {
        ROUTE_CLAUDE => TraceSource::Claude,
        ROUTE_CODEX => TraceSource::Codex,
        _ => TraceSource::Tea,
    };
    let body = ex.request_json.as_ref().filter(|value| value.is_object());
    let request = ModelRequest {
        model: body.and_then(|body| body.get("model")).and_then(Value::as_str).unwrap_or("").to_string(),
        system: body.map(request_system).unwrap_or_default(),
        messages: body.map(request_messages).unwrap_or_default(),
        tools: body.and_then(|body| body.get("tools")).and_then(Value::as_array).cloned().unwrap_or_default(),
        params: body.map(request_params).unwrap_or(Value::Null),
    };
    let response = ModelResponse {
        text: ex.summary.text.clone(),
        reasoning: ex.summary.reasoning.clone(),
        reasoning_signature: ex.summary.reasoning_signature.clone(),
        tool_calls: ex
            .summary
            .tool_calls
            .iter()
            .map(|call| ToolCallView { id: call.id.clone(), name: call.name.clone(), arguments: call.arguments.clone() })
            .collect(),
        finish_reason: ex.summary.finish_reason.clone(),
        usage: ex.summary.usage.map(|usage| TraceUsage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
        }),
    };
    TraceRecord {
        ts_ms: ex.ts_ms,
        session_id: format!("{CAPTURED_SESSION_PREFIX}{route}"),
        source,
        role: CallRole::Main,
        user_input: last_user_text(body),
        request: Some(request),
        response: Some(response),
        note: Some(format!("captured via loopback proxy (route {route}, status {}, {} ms)", ex.status, ex.elapsed_ms)),
        ..TraceRecord::default()
    }
}

fn request_system(body: &Value) -> String {
    if let Some(system) = body.get("system") {
        return content_text(system).unwrap_or_default();
    }
    body.get("instructions").and_then(Value::as_str).unwrap_or("").to_string()
}

fn request_messages(body: &Value) -> Vec<Value> {
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        return messages.clone();
    }
    match body.get("input") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(text)) if !text.trim().is_empty() => vec![json!({"role": "user", "content": text})],
        _ => Vec::new(),
    }
}

/// Keys that carry the request itself; everything else is kept in `params`.
const REQUEST_CORE_KEYS: &[&str] = &["model", "system", "messages", "tools", "instructions", "input"];

fn request_params(body: &Value) -> Value {
    let Some(map) = body.as_object() else {
        return Value::Null;
    };
    let mut params = Map::new();
    for (key, value) in map {
        if REQUEST_CORE_KEYS.contains(&key.as_str()) {
            continue;
        }
        params.insert(key.clone(), value.clone());
    }
    Value::Object(params)
}

/// Text of a content value: a plain string, or the text blocks of an array
/// (`text` / `input_text` / `output_text` / `reasoning_text` blocks joined
/// with `"\n\n"`). Non-text blocks (tool calls, tool results, images) are
/// ignored.
fn content_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => (!text.trim().is_empty()).then(|| text.clone()),
        Value::Array(items) => {
            let mut parts: Vec<&str> = Vec::new();
            for item in items {
                let text = match item {
                    Value::String(text) => Some(text.as_str()),
                    Value::Object(_) => {
                        let kind = item.get("type").and_then(Value::as_str);
                        let is_text = match kind {
                            Some("text" | "input_text" | "output_text" | "reasoning_text") => true,
                            None => item.get("text").is_some(),
                            _ => false,
                        };
                        if is_text {
                            item.get("text").and_then(Value::as_str)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(text) = text.filter(|text| !text.is_empty()) {
                    parts.push(text);
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        }
        _ => None,
    }
}

/// Last user prompt in `messages` / `input`, best effort: scans backwards for
/// the most recent `role: "user"` entry with extractable text (tool-result-only
/// user entries are skipped).
fn last_user_text(body: Option<&Value>) -> Option<String> {
    let body = body?;
    let lists = [body.get("messages").and_then(Value::as_array), body.get("input").and_then(Value::as_array)];
    for list in lists.into_iter().flatten() {
        for message in list.iter().rev() {
            if message.get("role").and_then(Value::as_str) != Some("user") {
                continue;
            }
            if let Some(text) = message.get("content").and_then(content_text) {
                return Some(text);
            }
        }
    }
    body.get("input").and_then(Value::as_str).filter(|text| !text.trim().is_empty()).map(str::to_string)
}

// ---------------------------------------------------------------------------
// Viewer data API
// ---------------------------------------------------------------------------

/// One trace source shown in the trace viewer's session list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceSessionSummary {
    /// Stable list key. Tea: session directory name; Claude/Codex: transcript
    /// or rollout file stem; captured files: `capture:claude` / `capture:codex`.
    pub id: String,
    /// Which agent produced the trace.
    pub source: TraceSource,
    /// Display label: a cheap title from Tea events when available, otherwise
    /// the session id / file stem / captured route.
    pub label: String,
    /// Tea: the session directory (passed to `load_tea_session_trace`);
    /// external / captured: the JSONL file path.
    pub path: String,
    /// Best-effort record count (parsed for files up to 2 MiB, otherwise 0).
    pub record_count: usize,
    /// Last update time (Unix epoch milliseconds) from the primary file mtime.
    pub updated_ms: u64,
}

/// List trace sessions for `workspace` using the real homes for Claude Code
/// (`~/.claude` / `$CLAUDE_CONFIG_DIR`) and Codex (`~/.codex` / `$CODEX_HOME`).
#[allow(dead_code)] // public viewer API for the trace view UI (follow-up task)
pub fn list_trace_sessions_in(config_dir: &Path, workspace: &Path) -> Vec<TraceSessionSummary> {
    let claude_home = tea_trace::claude_config_dir();
    let codex_home = tea_trace::codex_home();
    list_trace_sessions_in_with_homes(config_dir, workspace, claude_home.as_deref(), codex_home.as_deref())
}

/// List trace sessions with explicit Claude/Codex home directories (so tests
/// never touch the real user home):
///
/// * Tea sessions under [`tea_workspace::sessions::sessions_root_in`] that
///   have a `trace.jsonl` or a session event log (`events.jsonl` /
///   `session.v<N>.jsonl`);
/// * Claude Code transcripts from [`tea_trace::claude_sessions_in`];
/// * Codex rollouts from [`tea_trace::codex_sessions_in`];
/// * captured proxy files `<config_dir>/agent-trace/captured-claude.jsonl`
///   (source Claude) and `captured-codex.jsonl` (source Codex).
///
/// Sorted newest first (`updated_ms` descending), ties by `id`.
#[allow(dead_code)] // public viewer API for the trace view UI (follow-up task)
pub fn list_trace_sessions_in_with_homes(
    config_dir: &Path,
    workspace: &Path,
    claude_home: Option<&Path>,
    codex_home: Option<&Path>,
) -> Vec<TraceSessionSummary> {
    let mut out = Vec::new();
    collect_tea_sessions(config_dir, workspace, &mut out);
    if let Some(home) = claude_home {
        for path in tea_trace::claude_sessions_in(home) {
            out.push(external_summary(path, TraceSource::Claude, claude_record_count));
        }
    }
    if let Some(home) = codex_home {
        for path in tea_trace::codex_sessions_in(home) {
            out.push(external_summary(path, TraceSource::Codex, codex_record_count));
        }
    }
    collect_captured_sessions(&config_dir.join(CAPTURE_DIR_NAME), &mut out);
    out.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| a.id.cmp(&b.id)));
    out
}

fn collect_tea_sessions(config_dir: &Path, workspace: &Path, out: &mut Vec<TraceSessionSummary>) {
    let root = tea_workspace::sessions::sessions_root_in(config_dir, workspace);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(id) = dir.file_name().and_then(|name| name.to_str()).map(str::to_string) else {
            continue;
        };
        // Skip temp / hidden directories (e.g. migration leftovers).
        if tea_workspace::sessions::validate_session_id(&id).is_err() {
            continue;
        }
        let trace_file = tea_trace::trace_path(&dir);
        let has_trace = trace_file.is_file();
        let events_file = tea_workspace::sessions::session_log_file_in_dir(&dir);
        if !has_trace && events_file.is_none() {
            continue;
        }
        let primary: &Path = if has_trace { &trace_file } else { events_file.as_deref().unwrap_or(&dir) };
        let record_count = if has_trace {
            if small_file(&trace_file) {
                tea_trace::read_records(&dir).map(|records| records.len()).unwrap_or(0)
            } else {
                0
            }
        } else if let Some(events) = events_file.as_deref().filter(|events| small_file(events)) {
            tea_trace::parse_tea_events(events).len()
        } else {
            0
        };
        let label = events_file.as_deref().and_then(cheap_title_from_events).unwrap_or_else(|| id.clone());
        out.push(TraceSessionSummary {
            id,
            source: TraceSource::Tea,
            label,
            path: dir.to_string_lossy().into_owned(),
            record_count,
            updated_ms: file_mtime_ms(primary),
        });
    }
}

fn external_summary(path: PathBuf, source: TraceSource, count: fn(&Path) -> usize) -> TraceSessionSummary {
    let id =
        path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).filter(|stem| !stem.is_empty()).unwrap_or_else(|| path.to_string_lossy().into_owned());
    let record_count = count(&path);
    let updated_ms = file_mtime_ms(&path);
    TraceSessionSummary { label: id.clone(), id, source, path: path.to_string_lossy().into_owned(), record_count, updated_ms }
}

fn claude_record_count(path: &Path) -> usize {
    if !small_file(path) {
        return 0;
    }
    tea_trace::ClaudeTranscript::open(path).map(|transcript| transcript.len()).unwrap_or(0)
}

fn codex_record_count(path: &Path) -> usize {
    if !small_file(path) {
        return 0;
    }
    tea_trace::parse_codex_rollout(path).len()
}

fn collect_captured_sessions(capture_dir: &Path, out: &mut Vec<TraceSessionSummary>) {
    for (route, file_name, source) in [(ROUTE_CLAUDE, CAPTURED_CLAUDE_FILE, TraceSource::Claude), (ROUTE_CODEX, CAPTURED_CODEX_FILE, TraceSource::Codex)] {
        let path = capture_dir.join(file_name);
        if !path.is_file() {
            continue;
        }
        let record_count = if small_file(&path) { read_captured_exchanges(&path).len() } else { 0 };
        out.push(TraceSessionSummary {
            id: format!("{CAPTURED_SESSION_PREFIX}{route}"),
            source,
            label: format!("captured-{route}"),
            path: path.to_string_lossy().into_owned(),
            record_count,
            updated_ms: file_mtime_ms(&path),
        });
    }
}

/// Load the records of one listed trace session. Missing or corrupt files
/// yield an empty vector (or skip malformed lines); this never panics.
#[allow(dead_code)] // public viewer API for the trace view UI (follow-up task)
pub fn load_trace_records(summary: &TraceSessionSummary) -> Vec<TraceRecord> {
    let path = Path::new(&summary.path);
    if let Some(route) = captured_route(summary) {
        return read_captured_exchanges(path)
            .iter()
            .enumerate()
            .map(|(index, exchange)| {
                let mut record = record_from_exchange(route, exchange);
                record.seq = index as u64 + 1;
                record
            })
            .collect();
    }
    match summary.source {
        TraceSource::Tea => tea_trace::load_tea_session_trace(path).unwrap_or_default(),
        TraceSource::Claude => tea_trace::parse_claude_transcript(path),
        TraceSource::Codex => tea_trace::parse_codex_rollout(path),
        TraceSource::Acp => Vec::new(),
    }
}

/// Route of a captured-proxy summary: recognized by the captured file name
/// (`captured-claude.jsonl` / `captured-codex.jsonl`) or, failing that, by
/// its `capture:<route>` id.
fn captured_route(summary: &TraceSessionSummary) -> Option<&'static str> {
    let name = Path::new(&summary.path).file_name().and_then(|name| name.to_str()).unwrap_or("");
    match name {
        CAPTURED_CLAUDE_FILE => Some(ROUTE_CLAUDE),
        CAPTURED_CODEX_FILE => Some(ROUTE_CODEX),
        _ => match summary.id.as_str() {
            "capture:claude" => Some(ROUTE_CLAUDE),
            "capture:codex" => Some(ROUTE_CODEX),
            _ => None,
        },
    }
}

fn read_captured_exchanges(path: &Path) -> Vec<CapturedExchange> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(exchange) = serde_json::from_str::<CapturedExchange>(line) {
            out.push(exchange);
        }
    }
    out
}

fn small_file(path: &Path) -> bool {
    std::fs::metadata(path).map(|meta| meta.is_file() && meta.len() <= MAX_COUNT_PARSE_BYTES).unwrap_or(false)
}

fn file_mtime_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Cheap Tea session title: an explicit `title` field (top-level or under
/// `data`) in the leading events, otherwise a short preview of the first user
/// prompt.
fn cheap_title_from_events(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);
    use std::io::BufRead;
    let mut first_user: Option<String> = None;
    for line in reader.lines().take(MAX_TITLE_SCAN_LINES) {
        let Ok(line) = line else {
            break;
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let title = value
            .get("title")
            .and_then(Value::as_str)
            .or_else(|| value.get("data").and_then(|data| data.get("title")).and_then(Value::as_str))
            .map(str::trim)
            .filter(|title| !title.is_empty());
        if let Some(title) = title {
            return Some(truncate_chars(&collapse_ws(title), TITLE_MAX_CHARS));
        }
        if first_user.is_none() {
            let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
            let data = value.get("data");
            let text = match kind {
                "message/user" => data.and_then(|data| data.get("content")).and_then(Value::as_str),
                "turn/started" => data.and_then(|data| data.get("input")).and_then(Value::as_str),
                _ => None,
            };
            if let Some(text) = text.map(collapse_ws).filter(|text| !text.is_empty()) {
                first_user = Some(truncate_chars(&text, TITLE_MAX_CHARS));
            }
        }
    }
    first_user
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tea_capture::{ResponseSummary, TokenUsage, ToolCall};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_nanos()).unwrap_or(0);
            let dir =
                std::env::temp_dir().join(format!("tea_native_trace_{tag}_{}_{}_{nanos}", std::process::id(), TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone, Default)]
    struct RecordedEnv(Arc<Mutex<Vec<(String, Option<String>)>>>);

    impl RecordedEnv {
        fn setter(&self) -> impl Fn(&str, Option<&str>) + Send + Sync + 'static {
            let log = Arc::clone(&self.0);
            move |key: &str, value: Option<&str>| {
                log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((key.to_string(), value.map(str::to_string)));
            }
        }

        fn last(&self, key: &str) -> Option<Option<String>> {
            self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().rev().find(|(name, _)| name == key).map(|(_, value)| value.clone())
        }

        fn calls(&self) -> Vec<(String, Option<String>)> {
            self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
        }
    }

    // ---------------------------------------------------------------- upstream resolution

    #[test]
    fn resolves_claude_upstream_from_explicit_settings_file_or_default() {
        let tmp = TempDir::new("claude_upstream");
        let home = tmp.path().join("claude");
        fs::create_dir_all(&home).unwrap();

        // Missing settings.json / missing home -> default.
        assert_eq!(resolve_claude_upstream(None, Some(&home)), DEFAULT_CLAUDE_UPSTREAM);
        assert_eq!(resolve_claude_upstream(None, None), DEFAULT_CLAUDE_UPSTREAM);
        assert_eq!(resolve_claude_upstream(None, Some(&tmp.path().join("missing"))), DEFAULT_CLAUDE_UPSTREAM);

        // settings.json env.ANTHROPIC_BASE_URL is used (other keys ignored).
        fs::write(home.join("settings.json"), r#"{"env":{"ANTHROPIC_BASE_URL":"https://relay.example/anthropic","OTHER":"ignored"},"theme":"dark"}"#).unwrap();
        assert_eq!(resolve_claude_upstream(None, Some(&home)), "https://relay.example/anthropic");

        // Explicit base wins when non-empty; blank explicit is ignored.
        assert_eq!(resolve_claude_upstream(Some("https://explicit.example"), Some(&home)), "https://explicit.example");
        assert_eq!(resolve_claude_upstream(Some("  https://trimmed.example  "), Some(&home)), "https://trimmed.example");
        assert_eq!(resolve_claude_upstream(Some("   "), Some(&home)), "https://relay.example/anthropic");
        assert_eq!(resolve_claude_upstream(Some("https://explicit.example"), None), "https://explicit.example");

        // Blank / non-string / missing env value, corrupt JSON -> default.
        for body in [r#"{"env":{"ANTHROPIC_BASE_URL":"  "}}"#, r#"{"env":{"ANTHROPIC_BASE_URL":42}}"#, r#"{"env":{}}"#, r#"{"other":1}"#, "{not json"] {
            fs::write(home.join("settings.json"), body).unwrap();
            assert_eq!(resolve_claude_upstream(None, Some(&home)), DEFAULT_CLAUDE_UPSTREAM, "body {body}");
        }
    }

    #[test]
    fn resolves_codex_upstream_from_config_toml_or_default() {
        let tmp = TempDir::new("codex_upstream");
        let home = tmp.path().join("codex");
        fs::create_dir_all(&home).unwrap();

        // Missing config / missing home -> default.
        assert_eq!(resolve_codex_upstream(Some(&home)), DEFAULT_CODEX_UPSTREAM);
        assert_eq!(resolve_codex_upstream(None), DEFAULT_CODEX_UPSTREAM);
        assert_eq!(resolve_codex_upstream(Some(&tmp.path().join("missing"))), DEFAULT_CODEX_UPSTREAM);

        let config = "# comment\nmodel = \"gpt-5-codex\"\nmodel_provider = \"relay\"\n\n[model_providers.openai]\nbase_url = \"https://api.openai.com/v1\"\n\n[model_providers.relay]\nname = \"Relay\"\nbase_url = \"https://relay.example/provider/v1\" # inline comment\nwire_api = \"responses\"\n";
        fs::write(home.join("config.toml"), config).unwrap();
        assert_eq!(resolve_codex_upstream(Some(&home)), "https://relay.example/provider/v1");

        // Single-quoted values and a quoted provider table key.
        fs::write(home.join("config.toml"), "model_provider = 'custom'\n\n[model_providers.\"custom\"]\nbase_url = 'https://single.example/v1'\n").unwrap();
        assert_eq!(resolve_codex_upstream(Some(&home)), "https://single.example/v1");

        // Unknown provider, missing base_url or missing model_provider -> default.
        for body in [
            "model_provider = \"missing\"\n[model_providers.relay]\nbase_url = \"https://relay.example\"\n",
            "model_provider = \"relay\"\n[model_providers.relay]\nname = \"no base\"\n",
            "model_provider = \"relay\"\n[model_providers.relay]\nbase_url = \"  \"\n",
            "[model_providers.relay]\nbase_url = \"https://relay.example\"\n",
            "model_provider = \"relay\"\n[model_providers.relay.http_headers]\nbase_url = \"https://nested.example\"\n",
            "not toml at all [[[",
            "",
        ] {
            fs::write(home.join("config.toml"), body).unwrap();
            assert_eq!(resolve_codex_upstream(Some(&home)), DEFAULT_CODEX_UPSTREAM, "body {body:?}");
        }
    }

    #[test]
    fn routes_cover_claude_and_codex_prefixes() {
        let routes = capture_routes("https://a.example", "https://b.example");
        assert_eq!(
            routes,
            vec![
                Route { name: "claude".into(), prefix: "/a/claude".into(), upstream: "https://a.example".into() },
                Route { name: "codex".into(), prefix: "/a/codex".into(), upstream: "https://b.example".into() },
            ]
        );
        assert_eq!(default_bind_addr(), "127.0.0.1:0".parse().unwrap());
    }

    // ---------------------------------------------------------------- TraceCapture lifecycle

    #[test]
    fn start_with_env_reports_running_sets_route_env_vars_and_stop_clears_them() {
        let tmp = TempDir::new("capture_lifecycle");
        let cfg_dir = tmp.path().join("cfg");
        let claude_home = tmp.path().join("claude");
        let codex_home = tmp.path().join("codex");
        fs::create_dir_all(&claude_home).unwrap();
        fs::create_dir_all(&codex_home).unwrap();
        let env = RecordedEnv::default();

        let mut capture = TraceCapture::start_with_env(&cfg_dir, default_bind_addr(), Some(&claude_home), Some(&codex_home), None, env.setter());
        let status = capture.status();
        assert!(status.running, "error: {:?}", status.error);
        assert_eq!(status.error, None);
        let addr = status.addr.expect("bound addr");
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        assert_ne!(addr.port(), 0);
        let expected_claude = format!("http://{addr}/a/claude");
        let expected_codex = format!("http://{addr}/a/codex");
        assert_eq!(status.claude_url.as_deref(), Some(expected_claude.as_str()));
        assert_eq!(status.codex_url.as_deref(), Some(expected_codex.as_str()));
        assert_eq!(status.capture_dir, cfg_dir.join("agent-trace"));
        assert_eq!(capture.capture_dir(), cfg_dir.join("agent-trace"));
        assert!(cfg_dir.join("agent-trace").join(CAPTURED_CLAUDE_FILE).is_file());
        assert!(cfg_dir.join("agent-trace").join(CAPTURED_CODEX_FILE).is_file());
        assert_eq!(env.last(CAPTURE_CLAUDE_ENV), Some(Some(expected_claude)));
        assert_eq!(env.last(CAPTURE_CODEX_ENV), Some(Some(expected_codex)));

        capture.stop();
        let status = capture.status();
        assert!(!status.running);
        assert_eq!(status.addr, None);
        assert_eq!(status.claude_url, None);
        assert_eq!(status.codex_url, None);
        assert_eq!(status.error, None);
        assert_eq!(env.last(CAPTURE_CLAUDE_ENV), Some(None));
        assert_eq!(env.last(CAPTURE_CODEX_ENV), Some(None));

        // Stopping a stopped capture is a no-op and never touches env again.
        let calls = env.calls().len();
        capture.stop();
        assert_eq!(env.calls().len(), calls);
    }

    #[test]
    fn start_failure_reports_error_and_never_touches_env() {
        let tmp = TempDir::new("capture_fail");
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bind = occupied.local_addr().unwrap();
        let env = RecordedEnv::default();
        let capture = TraceCapture::start_with_env(&tmp.path().join("cfg"), bind, Some(tmp.path()), Some(tmp.path()), None, env.setter());
        let status = capture.status();
        assert!(!status.running);
        assert_eq!(status.addr, None);
        assert_eq!(status.claude_url, None);
        assert_eq!(status.codex_url, None);
        assert!(status.error.as_deref().is_some_and(|error| !error.is_empty()));
        assert_eq!(status.capture_dir, tmp.path().join("cfg").join("agent-trace"));
        assert!(env.calls().is_empty(), "env must not be set on failure: {:?}", env.calls());

        // Dropping a failed capture must not remove env vars either.
        drop(capture);
        assert!(env.calls().is_empty(), "drop must not touch env after failure: {:?}", env.calls());
    }

    #[test]
    fn stopping_via_drop_and_stopped_constructor_are_safe() {
        let tmp = TempDir::new("capture_drop");
        let env = RecordedEnv::default();
        {
            let capture = TraceCapture::start_with_env(tmp.path(), default_bind_addr(), None, None, None, env.setter());
            assert!(capture.status().running);
            assert_eq!(env.last(CAPTURE_CLAUDE_ENV).map(|value| value.is_some()), Some(true));
        }
        assert_eq!(env.last(CAPTURE_CLAUDE_ENV), Some(None), "Drop stops the proxy and removes env");
        assert_eq!(env.last(CAPTURE_CODEX_ENV), Some(None));

        let env = RecordedEnv::default();
        let mut stopped = TraceCapture::stopped(tmp.path());
        let status = stopped.status();
        assert!(!status.running);
        assert_eq!(status.addr, None);
        assert_eq!(status.error, None);
        assert_eq!(status.capture_dir, tmp.path().join("agent-trace"));
        stopped.stop();
        assert!(env.calls().is_empty());
    }

    #[test]
    fn proxy_forwards_to_settings_upstream_and_writes_captured_jsonl() {
        let tmp = TempDir::new("capture_forward");
        let cfg_dir = tmp.path().join("cfg");
        let claude_home = tmp.path().join("claude");
        let codex_home = tmp.path().join("codex");
        fs::create_dir_all(&claude_home).unwrap();
        fs::create_dir_all(&codex_home).unwrap();

        // Fake loopback upstream (tokio TcpListener on an ephemeral port).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let upstream_body = r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-x","content":[{"type":"text","text":"hello from fake"}],"stop_reason":"end_turn","usage":{"input_tokens":9,"output_tokens":4}}"#;
        let (request_tx, request_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async move {
                use tokio::io::AsyncWriteExt;
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_http_request(&mut stream).await;
                let _ = request_tx.send(request);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{upstream_body}",
                    upstream_body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.flush().await.unwrap();
            });
        });

        // settings.json points the Claude route at the fake upstream.
        let upstream_url = format!("http://{upstream_addr}");
        fs::write(claude_home.join("settings.json"), json!({"env": {"ANTHROPIC_BASE_URL": upstream_url}}).to_string()).unwrap();
        // config.toml points the Codex route at the fake upstream too.
        fs::write(codex_home.join("config.toml"), format!("model_provider = \"relay\"\n[model_providers.relay]\nbase_url = \"{upstream_url}/v1\"\n")).unwrap();

        let env = RecordedEnv::default();
        let mut capture = TraceCapture::start_with_env(&cfg_dir, default_bind_addr(), Some(&claude_home), Some(&codex_home), None, env.setter());
        let status = capture.status();
        assert!(status.running, "error: {:?}", status.error);
        let addr = status.addr.unwrap();

        let request_body = json!({
            "model": "claude-x",
            "max_tokens": 64,
            "system": [{"type": "text", "text": "be brief"}],
            "messages": [{"role": "user", "content": "ping"}]
        })
        .to_string();
        let response_text = send_http_post(addr, "/a/claude/v1/messages?beta=true", &request_body);
        assert!(response_text.starts_with("HTTP/1.1 200"), "unexpected response: {response_text}");
        assert!(response_text.contains("hello from fake"), "{response_text}");

        // The fake upstream saw the prefix stripped and the body verbatim.
        let upstream_request = request_rx.recv_timeout(Duration::from_secs(10)).expect("upstream request");
        assert!(upstream_request.starts_with("POST /v1/messages?beta=true HTTP/1.1\r\n"), "{upstream_request}");
        assert!(upstream_request.ends_with(&request_body), "{upstream_request}");

        // captured-claude.jsonl gets exactly one valid exchange line.
        let captured_path = cfg_dir.join("agent-trace").join(CAPTURED_CLAUDE_FILE);
        let mut lines: Vec<String> = Vec::new();
        for _ in 0..200 {
            let text = fs::read_to_string(&captured_path).unwrap_or_default();
            lines = text.lines().filter(|line| !line.trim().is_empty()).map(str::to_string).collect();
            if !lines.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        capture.stop();
        let _ = server.join();
        assert_eq!(lines.len(), 1, "expected one captured exchange: {lines:?}");
        let exchange: CapturedExchange = serde_json::from_str(&lines[0]).expect("captured line is a CapturedExchange");
        assert_eq!(exchange.route, "claude");
        assert_eq!(exchange.status, 200);
        assert_eq!(exchange.provider_kind, "anthropic");
        assert_eq!(exchange.request_json.as_ref().and_then(|body| body.get("model")).and_then(Value::as_str), Some("claude-x"));
        assert_eq!(exchange.summary.text, "hello from fake");

        // The captured exchange maps straight back into a trace record.
        let record = record_from_exchange(ROUTE_CLAUDE, &exchange);
        assert_eq!(record.source, TraceSource::Claude);
        assert_eq!(record.user_input.as_deref(), Some("ping"));
        assert_eq!(record.request.as_ref().unwrap().system, "be brief");
        assert_eq!(record.response.as_ref().unwrap().text, "hello from fake");

        // The codex captured file stayed empty.
        let codex_text = fs::read_to_string(cfg_dir.join("agent-trace").join(CAPTURED_CODEX_FILE)).unwrap_or_default();
        assert!(codex_text.trim().is_empty(), "{codex_text}");
    }

    /// Read one HTTP/1.1 request (headers + `Content-Length` body) from a tokio stream.
    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break position;
            }
            let read = stream.read(&mut chunk).await.unwrap_or(0);
            if read == 0 {
                break buffer.len();
            }
            buffer.extend_from_slice(&chunk[..read]);
        };
        let head = String::from_utf8_lossy(&buffer[..head_end.min(buffer.len())]).into_owned();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim().eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().ok()).flatten()
            })
            .unwrap_or(0);
        let body_start = (head_end + 4).min(buffer.len());
        while buffer.len() < body_start + content_length {
            let read = stream.read(&mut chunk).await.unwrap_or(0);
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        let body_end = buffer.len().min(body_start + content_length);
        format!("{head}\r\n\r\n{}", String::from_utf8_lossy(&buffer[body_start..body_end]))
    }

    /// Blocking HTTP/1.1 POST through the loopback proxy; returns the raw response.
    fn send_http_post(addr: SocketAddr, path: &str, body: &str) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(addr).expect("connect proxy");
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    // ---------------------------------------------------------------- record_from_exchange

    #[test]
    fn record_from_exchange_maps_anthropic_request_and_summary() {
        let request_json = json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 4096,
            "temperature": 0.5,
            "thinking": {"type": "enabled", "budget_tokens": 2048},
            "system": [{"type": "text", "text": "sys one"}, {"type": "text", "text": "sys two"}],
            "messages": [
                {"role": "user", "content": "first prompt"},
                {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
                {"role": "user", "content": [{"type": "text", "text": "second prompt"}]}
            ],
            "tools": [{"name": "Bash", "description": "run", "input_schema": {"type": "object"}}],
            "stream": true
        });
        let ex = CapturedExchange {
            ts_ms: 1_798_607_655_664,
            route: "claude".into(),
            status: 200,
            elapsed_ms: 12,
            request_json: Some(request_json.clone()),
            summary: ResponseSummary {
                text: "answer".into(),
                reasoning: Some("thinking".into()),
                reasoning_signature: Some("sig".into()),
                tool_calls: vec![ToolCall { id: "toolu_1".into(), name: "Bash".into(), arguments: json!({"command": "ls"}) }],
                finish_reason: Some("tool_use".into()),
                usage: Some(TokenUsage { input_tokens: 10, output_tokens: 5, cache_read_tokens: 3, cache_write_tokens: 2 }),
            },
            ..CapturedExchange::default()
        };

        let record = record_from_exchange("claude", &ex);
        assert_eq!(record.source, TraceSource::Claude);
        assert_eq!(record.session_id, "capture:claude");
        assert_eq!(record.ts_ms, 1_798_607_655_664);
        assert_eq!(record.role, CallRole::Main);
        assert_eq!(record.seq, 0);
        assert_eq!(record.user_input.as_deref(), Some("second prompt"));
        assert_eq!(record.note.as_deref(), Some("captured via loopback proxy (route claude, status 200, 12 ms)"));

        let request = record.request.as_ref().expect("request");
        assert_eq!(request.model, "claude-sonnet-4-5");
        assert_eq!(request.system, "sys one\n\nsys two");
        assert_eq!(request.messages, request_json["messages"].as_array().unwrap().clone());
        assert_eq!(request.tools, request_json["tools"].as_array().unwrap().clone());
        assert_eq!(request.params["max_tokens"], 4096);
        assert_eq!(request.params["temperature"], 0.5);
        assert_eq!(request.params["thinking"]["budget_tokens"], 2048);
        assert_eq!(request.params["stream"], true);
        for key in ["model", "system", "messages", "tools"] {
            assert!(request.params.get(key).is_none(), "{key} belongs to the request, not params");
        }

        let response = record.response.as_ref().expect("response");
        assert_eq!(response.text, "answer");
        assert_eq!(response.reasoning.as_deref(), Some("thinking"));
        assert_eq!(response.reasoning_signature.as_deref(), Some("sig"));
        assert_eq!(response.tool_calls, vec![ToolCallView { id: "toolu_1".into(), name: "Bash".into(), arguments: json!({"command": "ls"}) }]);
        assert_eq!(response.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!(response.usage, Some(TraceUsage { input_tokens: 10, output_tokens: 5, cache_read_tokens: 3, cache_write_tokens: 2 }));
        assert!(record.tool_results.is_empty());

        // System as a plain string; a trailing tool_result-only user entry falls back
        // to the last real user text.
        let follow_up = CapturedExchange {
            request_json: Some(json!({
                "model": "claude-x",
                "system": "plain system",
                "messages": [
                    {"role": "user", "content": "real question"},
                    {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]},
                    {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "tool output"}]}
                ]
            })),
            ..CapturedExchange::default()
        };
        let record = record_from_exchange("claude", &follow_up);
        let request = record.request.as_ref().unwrap();
        assert_eq!(request.system, "plain system");
        assert_eq!(record.user_input.as_deref(), Some("real question"));
        let response = record.response.as_ref().unwrap();
        assert_eq!(response.text, "");
        assert_eq!(response.reasoning, None);
        assert_eq!(response.finish_reason, None);
        assert_eq!(response.usage, None);
        assert!(request.params.is_object() && request.params.as_object().unwrap().is_empty());
    }

    #[test]
    fn record_from_exchange_maps_openai_responses_request_and_summary() {
        let request_json = json!({
            "model": "gpt-5-codex",
            "instructions": "You are Codex.",
            "input": [
                {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "rules"}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "run tests"}]}
            ],
            "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}],
            "stream": true,
            "reasoning": {"effort": "high"},
            "store": false
        });
        let ex = CapturedExchange {
            ts_ms: 42,
            route: "codex".into(),
            status: 200,
            elapsed_ms: 30,
            request_json: Some(request_json.clone()),
            summary: ResponseSummary {
                text: "Done".into(),
                reasoning: Some("plan".into()),
                reasoning_signature: None,
                tool_calls: vec![ToolCall { id: "call_1".into(), name: "shell".into(), arguments: json!({"cmd": "cargo test"}) }],
                finish_reason: Some("completed".into()),
                usage: Some(TokenUsage { input_tokens: 30, output_tokens: 12, cache_read_tokens: 4, cache_write_tokens: 0 }),
            },
            ..CapturedExchange::default()
        };

        let record = record_from_exchange("codex", &ex);
        assert_eq!(record.source, TraceSource::Codex);
        assert_eq!(record.session_id, "capture:codex");
        assert_eq!(record.ts_ms, 42);
        assert_eq!(record.user_input.as_deref(), Some("run tests"));
        assert_eq!(record.note.as_deref(), Some("captured via loopback proxy (route codex, status 200, 30 ms)"));

        let request = record.request.as_ref().expect("request");
        assert_eq!(request.model, "gpt-5-codex");
        assert_eq!(request.system, "You are Codex.");
        assert_eq!(request.messages, request_json["input"].as_array().unwrap().clone());
        assert_eq!(request.tools, request_json["tools"].as_array().unwrap().clone());
        assert_eq!(request.params["stream"], true);
        assert_eq!(request.params["reasoning"]["effort"], "high");
        assert_eq!(request.params["store"], false);
        for key in ["model", "instructions", "input", "tools"] {
            assert!(request.params.get(key).is_none(), "{key} belongs to the request, not params");
        }

        let response = record.response.as_ref().expect("response");
        assert_eq!(response.text, "Done");
        assert_eq!(response.reasoning.as_deref(), Some("plan"));
        assert_eq!(response.reasoning_signature, None);
        assert_eq!(response.finish_reason.as_deref(), Some("completed"));
        assert_eq!(response.tool_calls, vec![ToolCallView { id: "call_1".into(), name: "shell".into(), arguments: json!({"cmd": "cargo test"}) }]);
        assert_eq!(response.usage, Some(TraceUsage { input_tokens: 30, output_tokens: 12, cache_read_tokens: 4, cache_write_tokens: 0 }));
    }

    #[test]
    fn record_from_exchange_maps_chat_body_and_defaults_unknown_route_to_tea() {
        let request_json = json!({
            "model": "gpt-4.1",
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "weather?"}
            ],
            "tools": [{"type": "function", "function": {"name": "get_weather"}}],
            "temperature": 0.1
        });
        let ex = CapturedExchange { ts_ms: 7, request_json: Some(request_json.clone()), ..CapturedExchange::default() };
        let record = record_from_exchange("other", &ex);
        assert_eq!(record.source, TraceSource::Tea);
        assert_eq!(record.session_id, "capture:other");
        assert_eq!(record.user_input.as_deref(), Some("weather?"));
        let request = record.request.as_ref().expect("request");
        assert_eq!(request.model, "gpt-4.1");
        assert_eq!(request.system, "");
        assert_eq!(request.messages, request_json["messages"].as_array().unwrap().clone());
        assert_eq!(request.tools, request_json["tools"].as_array().unwrap().clone());
        assert_eq!(request.params["temperature"], 0.1);
        assert_eq!(record.response.as_ref().unwrap().text, "");
        assert_eq!(record.note.as_deref(), Some("captured via loopback proxy (route other, status 0, 0 ms)"));

        // A Responses body whose `input` is a plain string still yields a user message.
        let string_input = CapturedExchange { request_json: Some(json!({"model": "gpt-5", "input": "hello"})), ..CapturedExchange::default() };
        let record = record_from_exchange("codex", &string_input);
        assert_eq!(record.user_input.as_deref(), Some("hello"));
        assert_eq!(record.request.as_ref().unwrap().messages, vec![json!({"role": "user", "content": "hello"})]);

        // Missing request_json: still yields request/response shells without panicking.
        let empty = record_from_exchange("codex", &CapturedExchange::default());
        assert_eq!(empty.source, TraceSource::Codex);
        assert_eq!(empty.user_input, None);
        let request = empty.request.as_ref().unwrap();
        assert_eq!(request.model, "");
        assert!(request.messages.is_empty());
        assert!(request.tools.is_empty());
        assert_eq!(request.params, Value::Null);
        assert!(empty.response.is_some());
    }

    // ---------------------------------------------------------------- viewer API

    fn write_json_lines(path: &Path, lines: &[Value]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let body: String = lines.iter().map(|line| format!("{}\n", line)).collect();
        fs::write(path, body).unwrap();
    }

    #[test]
    fn lists_and_loads_tea_claude_codex_and_captured_sessions() {
        let tmp = TempDir::new("viewer");
        let config_dir = tmp.path().join("config");
        let workspace = tmp.path().join("workspace");
        let claude_home = tmp.path().join("claude-home");
        let codex_home = tmp.path().join("codex-home");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&claude_home).unwrap();
        fs::create_dir_all(&codex_home).unwrap();

        // (a) Tea session with trace.jsonl (2 records).
        let sessions_root = tea_workspace::sessions::sessions_root_in(&config_dir, &workspace);
        let tea_dir = sessions_root.join("ses_demo");
        fs::create_dir_all(&tea_dir).unwrap();
        for text in ["answer one", "answer two"] {
            let record = TraceRecord {
                session_id: "ses_demo".into(),
                source: TraceSource::Tea,
                role: CallRole::Main,
                user_input: Some("hello".into()),
                response: Some(ModelResponse { text: text.into(), ..ModelResponse::default() }),
                ..TraceRecord::default()
            };
            tea_trace::append_record(&tea_dir, &record).unwrap();
        }
        // Legacy-only Tea session with events.jsonl (1 assistant message; label from the prompt).
        let legacy_dir = sessions_root.join("ses_legacy");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(
            legacy_dir.join("events.jsonl"),
            concat!(
                r#"{"seq":1,"session_id":"ses_legacy","type":"message/user","data":{"content":"Explain the legacy events"}}"#,
                "\n",
                r#"{"seq":2,"session_id":"ses_legacy","type":"message/assistant","data":{"blocks":[{"type":"text","text":"Legacy answer"}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        // A hidden temp directory without a session log must be ignored.
        fs::create_dir_all(sessions_root.join(".ses_demo.migrating-1")).unwrap();

        // (b) Synthetic Claude Code transcript.
        let claude_file = claude_home.join("projects").join("d-proj").join("claude-sess-1.jsonl");
        write_json_lines(
            &claude_file,
            &[
                json!({"type": "api-request-shape", "sessionId": "claude-sess-1", "shapeHash": "sh1", "shape": {"system": [{"type": "text", "text": "claude sys"}], "tools": []}}),
                json!({"type": "api-request-blob", "sessionId": "claude-sess-1", "hash": "h-user", "message": {"role": "user", "content": [{"type": "text", "text": "hi claude"}]}}),
                json!({"type": "user", "uuid": "u1", "isSidechain": false, "sessionId": "claude-sess-1", "timestamp": "2026-12-30T05:14:14.000Z", "message": {"role": "user", "content": [{"type": "text", "text": "hi claude"}]}}),
                json!({"type": "api-request", "sessionId": "claude-sess-1", "id": "req-1", "timestamp": "2026-12-30T05:14:15.000Z", "querySource": "sdk", "shapeHash": "sh1", "params": {"model": "claude-x", "max_tokens": 100}, "keep": 0, "tail": ["h-user"]}),
                json!({"type": "assistant", "uuid": "a1", "isSidechain": false, "apiBlockIndex": 0, "requestRef": "req-1", "sessionId": "claude-sess-1", "timestamp": "2026-12-30T05:14:16.000Z", "message": {"id": "msg-1", "type": "message", "role": "assistant", "model": "claude-x", "stop_reason": "end_turn", "content": [{"type": "text", "text": "All green."}], "usage": {"input_tokens": 10, "output_tokens": 2}}}),
            ],
        );

        // (c) Synthetic Codex rollout.
        let codex_file = codex_home.join("sessions").join("2026").join("12").join("30").join("rollout-2026-12-30T00-00-00-codex-1.jsonl");
        write_json_lines(
            &codex_file,
            &[
                json!({"timestamp": "2026-12-30T00:00:00.000Z", "ordinal": 0, "type": "session_meta", "payload": {"session_id": "codex-ses", "id": "codex-ses", "cwd": "D:\\work", "model_provider": "openai", "cli_version": "0.99.0", "base_instructions": {"text": "You are Codex."}}}),
                json!({"timestamp": "2026-12-30T00:00:01.000Z", "ordinal": 0, "type": "response_item", "payload": {"type": "message", "id": "msg-user", "role": "user", "content": [{"type": "input_text", "text": "run the tests"}]}}),
                json!({"timestamp": "2026-12-30T00:00:02.000Z", "ordinal": 1, "type": "turn_context", "payload": {"turn_id": "turn-1", "model": "gpt-codex", "effort": "high", "cwd": "D:\\work"}}),
                json!({"timestamp": "2026-12-30T00:00:03.000Z", "ordinal": 2, "type": "response_item", "payload": {"type": "message", "id": "msg-asst", "role": "assistant", "content": [{"type": "output_text", "text": "Running the test suite."}]}}),
                json!({"timestamp": "2026-12-30T00:00:04.000Z", "ordinal": 3, "type": "token_usage_record", "payload": {"thread_id": "th-1", "turn_id": "turn-1", "session_id": "codex-ses", "response_id": "resp_1", "model": "gpt-codex", "usage": {"input_tokens": 100, "cached_input_tokens": 40, "cache_write_input_tokens": 7, "output_tokens": 20, "total_tokens": 120}}}),
            ],
        );

        // (d) Captured proxy files (a corrupt line in the claude file must be skipped).
        let capture_dir = config_dir.join(CAPTURE_DIR_NAME);
        fs::create_dir_all(&capture_dir).unwrap();
        let captured_claude = capture_dir.join(CAPTURED_CLAUDE_FILE);
        let captured_codex = capture_dir.join(CAPTURED_CODEX_FILE);
        let claude_exchange = CapturedExchange {
            ts_ms: 1_798_607_655_664,
            route: "claude".into(),
            status: 200,
            elapsed_ms: 8,
            request_json: Some(json!({"model": "claude-x", "system": "sys", "messages": [{"role": "user", "content": "captured prompt"}]})),
            summary: ResponseSummary { text: "captured answer".into(), finish_reason: Some("end_turn".into()), ..ResponseSummary::default() },
            ..CapturedExchange::default()
        };
        fs::write(&captured_claude, format!("{}\nnot json at all\n", serde_json::to_string(&claude_exchange).unwrap())).unwrap();
        let codex_exchange = CapturedExchange {
            ts_ms: 2,
            route: "codex".into(),
            status: 200,
            elapsed_ms: 4,
            request_json: Some(
                json!({"model": "gpt-5", "instructions": "sys", "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "codex prompt"}]}]}),
            ),
            summary: ResponseSummary { text: "codex answer".into(), ..ResponseSummary::default() },
            ..CapturedExchange::default()
        };
        fs::write(&captured_codex, format!("{}\n", serde_json::to_string(&codex_exchange).unwrap())).unwrap();

        // ---- list
        let sessions = list_trace_sessions_in_with_homes(&config_dir, &workspace, Some(&claude_home), Some(&codex_home));
        let find = |id: &str| sessions.iter().find(|summary| summary.id == id).unwrap_or_else(|| panic!("missing summary {id}: {sessions:?}"));
        assert_eq!(sessions.len(), 6, "{sessions:#?}");
        assert!(sessions.windows(2).all(|pair| pair[0].updated_ms >= pair[1].updated_ms), "newest first: {sessions:#?}");

        let tea = find("ses_demo");
        assert_eq!(tea.source, TraceSource::Tea);
        assert_eq!(tea.label, "ses_demo");
        assert_eq!(Path::new(&tea.path), tea_dir.as_path());
        assert_eq!(tea.record_count, 2);
        assert!(tea.updated_ms > 0);

        let legacy = find("ses_legacy");
        assert_eq!(legacy.source, TraceSource::Tea);
        assert_eq!(legacy.label, "Explain the legacy events");
        assert_eq!(Path::new(&legacy.path), legacy_dir.as_path());
        assert_eq!(legacy.record_count, 1);

        let claude = find("claude-sess-1");
        assert_eq!(claude.source, TraceSource::Claude);
        assert_eq!(claude.label, "claude-sess-1");
        assert_eq!(Path::new(&claude.path), claude_file.as_path());
        assert_eq!(claude.record_count, 1);

        let codex = find("rollout-2026-12-30T00-00-00-codex-1");
        assert_eq!(codex.source, TraceSource::Codex);
        assert_eq!(Path::new(&codex.path), codex_file.as_path());
        assert_eq!(codex.record_count, 1);

        let captured_c = find("capture:claude");
        assert_eq!(captured_c.source, TraceSource::Claude);
        assert_eq!(Path::new(&captured_c.path), captured_claude.as_path());
        assert_eq!(captured_c.record_count, 1, "the corrupt line is not counted");

        let captured_x = find("capture:codex");
        assert_eq!(captured_x.source, TraceSource::Codex);
        assert_eq!(Path::new(&captured_x.path), captured_codex.as_path());
        assert_eq!(captured_x.record_count, 1);

        // Missing config + no homes -> empty, no panic.
        assert!(list_trace_sessions_in_with_homes(&tmp.path().join("no-config"), &workspace, None, None).is_empty());

        // ---- load
        let tea_records = load_trace_records(tea);
        assert_eq!(tea_records.len(), 2);
        assert_eq!(tea_records[0].response.as_ref().unwrap().text, "answer one");
        assert_eq!(tea_records[1].response.as_ref().unwrap().text, "answer two");
        assert_eq!(tea_records[0].source, TraceSource::Tea);

        let legacy_records = load_trace_records(legacy);
        assert_eq!(legacy_records.len(), 1);
        assert_eq!(legacy_records[0].response.as_ref().unwrap().text, "Legacy answer");

        let claude_records = load_trace_records(claude);
        assert_eq!(claude_records.len(), 1);
        assert_eq!(claude_records[0].source, TraceSource::Claude);
        assert_eq!(claude_records[0].user_input.as_deref(), Some("hi claude"));
        assert_eq!(claude_records[0].request.as_ref().unwrap().system, "claude sys");
        assert_eq!(claude_records[0].response.as_ref().unwrap().text, "All green.");

        let codex_records = load_trace_records(codex);
        assert_eq!(codex_records.len(), 1);
        assert_eq!(codex_records[0].source, TraceSource::Codex);
        assert_eq!(codex_records[0].user_input.as_deref(), Some("run the tests"));
        assert_eq!(codex_records[0].response.as_ref().unwrap().text, "Running the test suite.");
        assert_eq!(
            codex_records[0].response.as_ref().unwrap().usage,
            Some(TraceUsage { input_tokens: 100, output_tokens: 20, cache_read_tokens: 40, cache_write_tokens: 7 })
        );

        let captured_claude_records = load_trace_records(captured_c);
        assert_eq!(captured_claude_records.len(), 1, "corrupt captured lines are skipped");
        let record = &captured_claude_records[0];
        assert_eq!(record.seq, 1);
        assert_eq!(record.source, TraceSource::Claude);
        assert_eq!(record.session_id, "capture:claude");
        assert_eq!(record.ts_ms, 1_798_607_655_664);
        assert_eq!(record.user_input.as_deref(), Some("captured prompt"));
        assert_eq!(record.request.as_ref().unwrap().model, "claude-x");
        assert_eq!(record.response.as_ref().unwrap().text, "captured answer");
        assert_eq!(record.note.as_deref(), Some("captured via loopback proxy (route claude, status 200, 8 ms)"));

        let captured_codex_records = load_trace_records(captured_x);
        assert_eq!(captured_codex_records.len(), 1);
        let record = &captured_codex_records[0];
        assert_eq!(record.seq, 1);
        assert_eq!(record.source, TraceSource::Codex);
        assert_eq!(record.session_id, "capture:codex");
        assert_eq!(record.user_input.as_deref(), Some("codex prompt"));
        assert_eq!(record.request.as_ref().unwrap().system, "sys");
        assert_eq!(record.response.as_ref().unwrap().text, "codex answer");
    }

    #[test]
    fn list_ignores_sessions_without_trace_or_events() {
        let tmp = TempDir::new("viewer_empty");
        let config_dir = tmp.path().join("config");
        let workspace = tmp.path().join("workspace");
        let sessions_root = tea_workspace::sessions::sessions_root_in(&config_dir, &workspace);
        fs::create_dir_all(sessions_root.join("ses_empty")).unwrap();
        fs::write(sessions_root.join("not-a-dir"), "x").unwrap();
        assert!(list_trace_sessions_in_with_homes(&config_dir, &workspace, None, None).is_empty());
    }

    #[test]
    fn load_trace_records_never_panics_on_missing_or_corrupt_files() {
        let tmp = TempDir::new("viewer_missing");
        let missing = tmp.path().join("nope.jsonl");
        let corrupt = tmp.path().join("corrupt.jsonl");
        fs::write(&corrupt, "{broken\n\0not json\n").unwrap();
        let cases = [
            (TraceSource::Tea, "tea", tmp.path().join("missing-session")),
            (TraceSource::Claude, "claude", missing.clone()),
            (TraceSource::Codex, "codex", missing.clone()),
            (TraceSource::Claude, "capture:claude", corrupt.clone()),
            (TraceSource::Codex, "capture:codex", missing.clone()),
            (TraceSource::Acp, "acp", missing.clone()),
        ];
        for (source, id, path) in cases {
            let summary =
                TraceSessionSummary { id: id.into(), source, label: id.into(), path: path.to_string_lossy().into_owned(), record_count: 0, updated_ms: 0 };
            assert!(load_trace_records(&summary).is_empty(), "{id} should load nothing");
        }

        // A Tea session whose trace.jsonl only contains garbage.
        let bad_session = tmp.path().join("bad-session");
        fs::create_dir_all(&bad_session).unwrap();
        fs::write(bad_session.join("trace.jsonl"), "not json\n{\"seq\":1,\"source\":\"tea\"}\n").unwrap();
        let summary = TraceSessionSummary {
            id: "bad".into(),
            source: TraceSource::Tea,
            label: "bad".into(),
            path: bad_session.to_string_lossy().into_owned(),
            record_count: 0,
            updated_ms: 0,
        };
        let records = load_trace_records(&summary);
        assert!(records.len() <= 1, "garbage lines are skipped: {records:?}");
    }
}
