//! ACP (Agent Client Protocol) client for Tea.
//!
//! A small, synchronous, std-only client for the Agent Client Protocol (Zed's JSON-RPC 2.0
//! protocol over stdio) as spoken by Gemini CLI, OpenCode, Goose, Cline, Cursor, Copilot,
//! Kimi, Droid, Qwen Code, CodeBuddy, Grok and other ACP agents.
//!
//! Transport (verified against Orca's `src/main/acp/transport/acp-json-rpc-peer.ts` and the
//! generated `acp-protocol.generated.ts` schema): **newline-delimited JSON (NDJSON / JSONL)** —
//! one JSON-RPC 2.0 object per `\n`-terminated line on stdin/stdout, with no Content-Length
//! framing. Lines are capped at [`MAX_LINE_BYTES`]; an oversized line is discarded up to its
//! newline and classified from its prefix so a pending call fails instead of hanging.
//!
//! Handshake: `initialize` (protocolVersion 1) → `session/new` | `session/load` →
//! `session/prompt`, which blocks until the turn's `stopReason` arrives while interleaved
//! `session/update` notifications and server-initiated requests (`session/request_permission`,
//! `fs/read_text_file`, `fs/write_text_file`) are handled on the calling thread. ACP has no
//! `initialized` notification; the `initialize` response completes the handshake.
//!
//! The client is read-only-safe: it advertises `fs.readTextFile` and never `fs.writeTextFile`,
//! implements `fs/read_text_file` locally (absolute or launch-cwd-relative paths), declines
//! `fs/write_text_file` and answers unknown server requests with JSON-RPC `-32601`.

use crate::cli::spawn_long_lived;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tea_workspace::text_file::TextFile;

/// Wire protocol version Tea speaks (`protocolVersion` in `initialize`).
pub const ACP_PROTOCOL_VERSION: u32 = 1;

/// Maximum accepted stdout line from the agent (bytes). Longer lines are discarded.
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// How long `initialize`, `session/new` and `session/load` may take.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum bytes of an oversized line kept for prefix classification.
const OVERSIZED_PREFIX_BYTES: usize = 4096;
/// Longest accepted stderr line (bytes); longer lines are truncated to this length.
const STDERR_LINE_CAP: usize = 64 * 1024;
/// Number of stderr lines kept for error messages.
const STDERR_TAIL_LINES: usize = 20;
/// Individual stderr lines are truncated to this many characters in the tail.
const STDERR_LINE_CHARS: usize = 300;

/// How to launch an ACP agent CLI.
#[derive(Debug, Clone)]
pub struct AcpLaunch {
    /// Executable path, or a bare command name resolved on `PATH`.
    pub command: PathBuf,
    pub args: Vec<String>,
    /// Working directory of the agent process (also the base for relative `fs/read_text_file`).
    pub cwd: PathBuf,
    /// Extra environment variables overlaid on the inherited environment.
    pub env: Vec<(String, String)>,
}

/// One streamed update derived from a `session/update` notification.
#[derive(Debug, Clone, PartialEq)]
pub enum AcpUpdate {
    /// `agent_message_chunk` with a text content block.
    AgentMessage(String),
    /// `agent_thought_chunk` with a text content block.
    AgentThought(String),
    /// `tool_call`: a new tool call. `detail` carries `rawInput` (string or compact JSON),
    /// falling back to text content blocks.
    ToolCall { id: String, title: String, kind: Option<String>, status: Option<String>, detail: Option<String> },
    /// `tool_call_update`: progress/completion of an existing tool call. `detail` carries
    /// text content blocks, falling back to `rawOutput` (string, `{stdout, stderr}`, or JSON).
    ToolCallUpdate { id: String, status: Option<String>, detail: Option<String> },
    /// `plan`: entries rendered as `- [status] content` lines joined by `\n`.
    Plan(String),
    /// Any other update (`user_message_chunk`, `available_commands_update`,
    /// `current_mode_update`, non-text chunks, ...): the raw `update` object, including its
    /// `sessionUpdate` field.
    Other(Value),
}

/// Why a `session/prompt` turn ended (`stopReason`).
#[derive(Debug, Clone, PartialEq)]
pub enum AcpStop {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    Other(String),
}

/// Map a wire `stopReason` string to [`AcpStop`].
pub fn stop_reason_from_str(s: &str) -> AcpStop {
    match s {
        "end_turn" => AcpStop::EndTurn,
        "max_tokens" => AcpStop::MaxTokens,
        "max_turn_requests" => AcpStop::MaxTurnRequests,
        "refusal" => AcpStop::Refusal,
        "cancelled" => AcpStop::Cancelled,
        other => AcpStop::Other(other.to_string()),
    }
}

/// Synchronous ACP client owning one agent process (stdin writer, stdout reader thread,
/// stderr tail collector). No borrowed callbacks are stored, so it can be moved to a
/// worker thread and driven from there.
pub struct AcpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Incoming>,
    next_id: u64,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_thread: Option<JoinHandle<()>>,
    cwd: PathBuf,
    initialize_result: Option<Value>,
    closed: Option<String>,
}

impl AcpClient {
    /// Spawn the ACP agent process (no console window on Windows, piped stdio,
    /// cwd = `launch.cwd`). Bare command names are resolved on `PATH`; `.cmd`/`.bat`
    /// shims are handled by `crate::cli::spawn_long_lived`.
    ///
    /// ACP agents are not routed through Tea's loopback capture proxy: only Claude Code
    /// (via `ANTHROPIC_BASE_URL`) and Codex (via `-c model_providers.*.base_url`) get
    /// capture overrides; `launch.env` is passed through unchanged.
    pub fn spawn(launch: &AcpLaunch) -> Result<Self, String> {
        let program = resolve_program(&launch.command);
        let envs: Vec<(&str, &str)> = launch.env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let cwd_opt = (!launch.cwd.as_os_str().is_empty()).then_some(launch.cwd.as_path());
        let mut child = spawn_long_lived(&program, &launch.args, cwd_opt, &envs)?;

        let stdin = match child.stdin.take() {
            Some(s) => s,
            None => return Err(kill_and_message(&mut child, "ACP agent stdin unavailable")),
        };
        let stdout = match child.stdout.take() {
            Some(s) => s,
            None => return Err(kill_and_message(&mut child, "ACP agent stdout unavailable")),
        };
        let stderr = match child.stderr.take() {
            Some(s) => s,
            None => return Err(kill_and_message(&mut child, "ACP agent stderr unavailable")),
        };

        let (tx, rx) = mpsc::channel::<Incoming>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let incoming = match read_line_capped(&mut reader, MAX_LINE_BYTES) {
                    Ok(LineRead::Line(bytes)) => {
                        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
                            continue;
                        }
                        match serde_json::from_slice::<Value>(&bytes) {
                            Ok(value) => Incoming::Message(value),
                            Err(error) => Incoming::Ignore(format!("invalid JSON: {error}")),
                        }
                    }
                    Ok(LineRead::TooLong { prefix, total }) => Incoming::Oversized(classify_oversized(&prefix, total)),
                    Ok(LineRead::Eof) => Incoming::Eof { detail: None },
                    Err(error) => Incoming::Eof { detail: Some(format!("read error: {error}")) },
                };
                let eof = matches!(incoming, Incoming::Eof { .. });
                if tx.send(incoming).is_err() || eof {
                    break;
                }
            }
        });

        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_thread = {
            let tail = Arc::clone(&stderr_tail);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stderr);
                loop {
                    match read_line_capped(&mut reader, STDERR_LINE_CAP) {
                        Ok(LineRead::Line(bytes)) => {
                            let raw = String::from_utf8_lossy(&bytes);
                            let clean = crate::util::strip_ansi(&raw);
                            let clean = clean.trim();
                            if clean.is_empty() {
                                continue;
                            }
                            if let Ok(mut lines) = tail.lock() {
                                lines.push_back(crate::util::truncate_chars(clean, STDERR_LINE_CHARS));
                                while lines.len() > STDERR_TAIL_LINES {
                                    lines.pop_front();
                                }
                            }
                        }
                        Ok(LineRead::TooLong { .. }) => continue,
                        Ok(LineRead::Eof) | Err(_) => break,
                    }
                }
            })
        };

        let cwd = if launch.cwd.as_os_str().is_empty() { std::env::current_dir().unwrap_or_default() } else { launch.cwd.clone() };
        Ok(Self { child, stdin: Some(stdin), rx, next_id: 1, stderr_tail, stderr_thread: Some(stderr_thread), cwd, initialize_result: None, closed: None })
    }

    /// The raw `initialize` result, once [`AcpClient::initialize`] has succeeded.
    pub fn initialize_result(&self) -> Option<&Value> {
        self.initialize_result.as_ref()
    }

    /// Whether the agent process is still running and the client usable.
    pub fn is_alive(&mut self) -> bool {
        self.closed.is_none() && matches!(self.child.try_wait(), Ok(None))
    }

    /// ACP `initialize` handshake (`protocolVersion: 1`, fs read-only capabilities,
    /// terminal unsupported). Returns the raw result (protocolVersion, agentCapabilities, ...).
    pub fn initialize(&mut self) -> Result<Value, String> {
        let params = json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {"readTextFile": true, "writeTextFile": false},
                "terminal": false
            },
            "clientInfo": {
                "name": "tea",
                "title": "Tea",
                "version": env!("CARGO_PKG_VERSION")
            }
        });
        let result = self.rpc("initialize", params, CONTROL_TIMEOUT, None, &mut cancel_permission)?;
        self.initialize_result = Some(result.clone());
        Ok(result)
    }

    /// `session/new {cwd, mcpServers: []}` → `sessionId`.
    pub fn new_session(&mut self, cwd: &Path) -> Result<String, String> {
        self.new_session_with_servers(cwd, &[])
    }

    /// `session/new {cwd, mcpServers}` → `sessionId`. `mcp_servers` follows the ACP
    /// `McpServer` schema: stdio `{name, command, args, env: [{name, value}]}` and
    /// HTTP `{type: "http", name, url, headers: [{name, value}]}`. Tea passes the
    /// session-scoped Tea MCP servers plus the ephemeral harness bridge here; the
    /// agent starts/stops them as children of its own session.
    pub fn new_session_with_servers(&mut self, cwd: &Path, mcp_servers: &[Value]) -> Result<String, String> {
        let params = json!({"cwd": cwd_string(cwd), "mcpServers": mcp_servers});
        let result = self.rpc("session/new", params, CONTROL_TIMEOUT, None, &mut cancel_permission)?;
        result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("ACP `session/new` response is missing `sessionId`: {}", brief(&result)))
    }

    /// `session/load {sessionId, cwd, mcpServers: []}` for resuming an existing session.
    /// Any conversation replay notifications the agent emits before answering are ignored.
    pub fn load_session(&mut self, session_id: &str, cwd: &Path) -> Result<(), String> {
        self.load_session_with_servers(session_id, cwd, &[])
    }

    /// `session/load {sessionId, cwd, mcpServers}`: resume an existing session and
    /// re-inject the session-scoped MCP servers (Tea MCP + bridge) for the loaded session.
    pub fn load_session_with_servers(&mut self, session_id: &str, cwd: &Path, mcp_servers: &[Value]) -> Result<(), String> {
        let params = json!({
            "sessionId": session_id,
            "cwd": cwd_string(cwd),
            "mcpServers": mcp_servers
        });
        self.rpc("session/load", params, CONTROL_TIMEOUT, None, &mut cancel_permission)?;
        Ok(())
    }

    /// `session/prompt`, streaming updates until the turn finishes.
    ///
    /// `on_update` receives each mapped `session/update` for `session_id` (updates for other
    /// sessions are ignored). `approve` receives the raw `session/request_permission` params
    /// and must return the chosen `optionId`, or `"cancel"` / `""` to cancel; an option id
    /// that is not offered in `params.options` is also answered as cancelled. Blocking: the
    /// turn runs to completion (there is no hard timeout; a dead agent process fails the
    /// call with its stderr tail).
    pub fn prompt(
        &mut self,
        session_id: &str,
        text: &str,
        on_update: &mut dyn FnMut(AcpUpdate),
        approve: &mut dyn FnMut(&Value) -> String,
    ) -> Result<AcpStop, String> {
        let params = json!({
            "sessionId": session_id,
            "prompt": [{"type": "text", "text": text}]
        });
        let id = self.send_request("session/prompt", params)?;
        let response = self.wait_for(id, "session/prompt", None, Some(session_id), on_update, approve)?;
        let result = response.get("result").cloned().unwrap_or(Value::Null);
        let reason = result
            .get("stopReason")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("ACP `session/prompt` response is missing `stopReason`: {}", brief(&result)))?;
        Ok(stop_reason_from_str(reason))
    }

    /// `session/cancel` notification for the given session.
    pub fn cancel(&mut self, session_id: &str) -> Result<(), String> {
        self.notify("session/cancel", json!({"sessionId": session_id}))
    }

    /// Send an arbitrary JSON-RPC notification.
    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.send_message(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    /// Close stdin, terminate the agent process and wait for it to exit. Idempotent.
    pub fn shutdown(&mut self) {
        self.closed = Some("shutdown".to_string());
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }

    // ----- request / response machinery ------------------------------------------------

    fn rpc(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        session_filter: Option<&str>,
        approve: &mut dyn FnMut(&Value) -> String,
    ) -> Result<Value, String> {
        let id = self.send_request(method, params)?;
        let deadline = Instant::now() + timeout;
        let mut ignore_update = |_update: AcpUpdate| {};
        let response = self.wait_for(id, method, Some(deadline), session_filter, &mut ignore_update, approve)?;
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    fn send_request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send_message(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        Ok(id)
    }

    fn respond(&mut self, raw_id: &Value, result: Value) -> Result<(), String> {
        self.send_message(&json!({"jsonrpc": "2.0", "id": raw_id, "result": result}))
    }

    fn respond_error(&mut self, raw_id: &Value, code: i64, message: &str) -> Result<(), String> {
        self.send_message(&json!({"jsonrpc": "2.0", "id": raw_id, "error": {"code": code, "message": message}}))
    }

    fn send_message(&mut self, value: &Value) -> Result<(), String> {
        if let Some(reason) = &self.closed {
            return Err(format!("ACP connection is closed: {reason}"));
        }
        let Some(stdin) = self.stdin.as_mut() else {
            return Err("ACP agent stdin is closed".to_string());
        };
        let mut line = serde_json::to_string(value).map_err(|e| format!("encode ACP message: {e}"))?;
        line.push('\n');
        let written = stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush());
        if let Err(error) = written {
            // Never panic on a dead pipe: surface the process state and stderr tail instead.
            self.stdin.take();
            let label = value.get("method").and_then(Value::as_str).unwrap_or("response");
            let context = format!("failed to write to ACP agent during `{label}`: {error}");
            return Err(self.terminal_error(&context));
        }
        Ok(())
    }

    fn wait_for(
        &mut self,
        id: u64,
        method: &str,
        deadline: Option<Instant>,
        session_filter: Option<&str>,
        on_update: &mut dyn FnMut(AcpUpdate),
        approve: &mut dyn FnMut(&Value) -> String,
    ) -> Result<Value, String> {
        loop {
            let incoming = self.recv_incoming(method, deadline)?;
            if let Some(response) = self.handle_incoming(incoming, id, method, session_filter, on_update, approve)? {
                return Ok(response);
            }
        }
    }

    fn recv_incoming(&mut self, method: &str, deadline: Option<Instant>) -> Result<Incoming, String> {
        match deadline {
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(format!("ACP `{method}` timed out waiting for a response{}", self.stderr_hint()));
                }
                match self.rx.recv_timeout(deadline - now) {
                    Ok(incoming) => Ok(incoming),
                    Err(RecvTimeoutError::Timeout) => Err(format!("ACP `{method}` timed out waiting for a response{}", self.stderr_hint())),
                    Err(RecvTimeoutError::Disconnected) => {
                        let context = format!("ACP agent closed its output while waiting for `{method}`");
                        Err(self.terminal_error(&context))
                    }
                }
            }
            None => match self.rx.recv() {
                Ok(incoming) => Ok(incoming),
                Err(_) => {
                    let context = format!("ACP agent closed its output while waiting for `{method}`");
                    Err(self.terminal_error(&context))
                }
            },
        }
    }

    /// Handle one incoming item. Returns `Ok(Some(response))` when `expected_id`'s response
    /// arrived, `Ok(None)` when the loop should keep waiting.
    fn handle_incoming(
        &mut self,
        incoming: Incoming,
        expected_id: u64,
        method: &str,
        session_filter: Option<&str>,
        on_update: &mut dyn FnMut(AcpUpdate),
        approve: &mut dyn FnMut(&Value) -> String,
    ) -> Result<Option<Value>, String> {
        match incoming {
            Incoming::Ignore(_line) => Ok(None),
            Incoming::Eof { detail } => {
                let mut context = format!("ACP agent closed its output while waiting for `{method}`");
                if let Some(detail) = detail {
                    context.push_str(&format!(" ({detail})"));
                }
                Err(self.terminal_error(&context))
            }
            Incoming::Oversized(info) => match info {
                Oversized::Notification => Ok(None),
                Oversized::ServerRequest(raw_id) => {
                    self.respond_error(&raw_id, -32600, &format!("ACP request exceeds the {MAX_LINE_BYTES}-byte line limit"))?;
                    Ok(None)
                }
                Oversized::Response(Some(raw_id)) => {
                    if response_id_matches(&raw_id, expected_id) {
                        Err(format!("ACP `{method}` response exceeded the {MAX_LINE_BYTES}-byte line limit"))
                    } else {
                        Ok(None)
                    }
                }
                Oversized::Response(None) => {
                    Err(format!("ACP agent sent a response larger than the {MAX_LINE_BYTES}-byte line limit while waiting for `{method}`"))
                }
            },
            Incoming::Message(message) => {
                let Some(object) = message.as_object() else {
                    return Ok(None);
                };
                let msg_method = object.get("method").and_then(Value::as_str);
                let msg_id = object.get("id");
                if let Some(msg_method) = msg_method {
                    // Server-initiated request: `method` + non-null `id`.
                    if let Some(raw_id) = msg_id.filter(|id| !id.is_null()) {
                        let params = object.get("params").cloned().unwrap_or(Value::Null);
                        let method_name = msg_method.to_string();
                        let raw_id = raw_id.clone();
                        self.handle_server_request(&raw_id, &method_name, &params, approve)?;
                        return Ok(None);
                    }
                    // Notification.
                    if msg_method == "session/update" {
                        if let Some(update) = session_update_from_params(object.get("params"), session_filter) {
                            if let Some(mapped) = map_session_update(update) {
                                on_update(mapped);
                            }
                        }
                    }
                    return Ok(None);
                }
                // Response.
                if let Some(resp_id) = msg_id {
                    if response_id_matches(resp_id, expected_id) {
                        if let Some(error) = object.get("error").filter(|e| !e.is_null()) {
                            return Err(rpc_error_message(method, error));
                        }
                        return Ok(Some(message));
                    }
                }
                Ok(None)
            }
        }
    }

    fn handle_server_request(&mut self, raw_id: &Value, method: &str, params: &Value, approve: &mut dyn FnMut(&Value) -> String) -> Result<(), String> {
        match method {
            "session/request_permission" => {
                let chosen = approve(params);
                let offered = params
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|options| options.iter().any(|option| option.get("optionId").and_then(Value::as_str) == Some(chosen.as_str())))
                    .unwrap_or(false);
                let outcome = if !chosen.is_empty() && chosen != "cancel" && offered {
                    json!({"outcome": {"outcome": "selected", "optionId": chosen}})
                } else {
                    json!({"outcome": {"outcome": "cancelled"}})
                };
                self.respond(raw_id, outcome)
            }
            "fs/read_text_file" => match read_text_file(&self.cwd, params) {
                Ok(content) => self.respond(raw_id, json!({"content": content})),
                Err((code, message)) => self.respond_error(raw_id, code, &message),
            },
            "fs/write_text_file" => self.respond_error(raw_id, -32601, "fs/write_text_file is not supported (Tea's ACP client is read-only)"),
            _ => self.respond_error(raw_id, -32601, &format!("Method not found: {method}")),
        }
    }

    /// Mark the connection dead, reap the process, join the stderr reader and compose an
    /// error including the exit status and the last [`STDERR_TAIL_LINES`] stderr lines.
    fn terminal_error(&mut self, context: &str) -> String {
        self.closed = Some("agent process is gone".to_string());
        self.stdin.take();
        // Give the process a moment to exit on its own; a lingering process whose stdout
        // closed is useless for ACP, so kill it.
        let mut status = self.child.try_wait().ok().flatten();
        if status.is_none() {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(200) {
                std::thread::sleep(Duration::from_millis(10));
                match self.child.try_wait() {
                    Ok(Some(exited)) => {
                        status = Some(exited);
                        break;
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        }
        if status.is_none() {
            let _ = self.child.kill();
            status = self.child.wait().ok();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
        let mut out = String::from(context);
        match status {
            Some(status) => match status.code() {
                Some(code) => out.push_str(&format!(" (exit code {code})")),
                None => out.push_str(" (terminated by signal)"),
            },
            None => out.push_str(" (exit status unavailable)"),
        }
        let tail: Vec<String> = self.stderr_tail.lock().map(|lines| lines.iter().cloned().collect()).unwrap_or_default();
        if !tail.is_empty() {
            out.push_str("\nstderr:\n");
            out.push_str(&tail.join("\n"));
        }
        out
    }

    fn stderr_hint(&self) -> String {
        let last = self.stderr_tail.lock().ok().and_then(|tail| tail.iter().rev().find(|line| !line.trim().is_empty()).cloned());
        match last {
            Some(line) => format!(" (stderr: {line})"),
            None => String::new(),
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn cancel_permission(_params: &Value) -> String {
    String::new()
}

fn resolve_program(command: &Path) -> PathBuf {
    if command.is_absolute() {
        return command.to_path_buf();
    }
    if command.components().count() > 1 {
        // Relative path with a separator: anchor it to our process cwd, because the child
        // runs in `launch.cwd`.
        return std::path::absolute(command).unwrap_or_else(|_| command.to_path_buf());
    }
    crate::cli::find_on_path(&command.to_string_lossy()).unwrap_or_else(|| command.to_path_buf())
}

fn kill_and_message(child: &mut Child, message: &str) -> String {
    let _ = child.kill();
    let _ = child.wait();
    message.to_string()
}

fn cwd_string(cwd: &Path) -> String {
    let absolute = std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    absolute.to_string_lossy().into_owned()
}

fn brief(value: &Value) -> String {
    crate::util::truncate_chars(&value.to_string(), 300)
}

fn rpc_error_message(method: &str, error: &Value) -> String {
    let code = error.get("code").and_then(Value::as_i64);
    let message = error.get("message").and_then(Value::as_str);
    let mut out = match (code, message) {
        (Some(code), Some(message)) => format!("ACP `{method}` failed ({code}): {message}"),
        (Some(code), None) => format!("ACP `{method}` failed ({code}): {}", brief(error)),
        (None, Some(message)) => format!("ACP `{method}` failed: {message}"),
        (None, None) => format!("ACP `{method}` failed: {}", brief(error)),
    };
    if let Some(data) = error.get("data").filter(|data| !data.is_null()) {
        out.push_str(&format!(" [data: {}]", brief(data)));
    }
    out
}

fn response_id_matches(resp_id: &Value, expected: u64) -> bool {
    match resp_id {
        Value::Number(number) => number.as_u64() == Some(expected),
        Value::String(text) => text.parse::<u64>().ok() == Some(expected),
        _ => false,
    }
}

// ----- session/update mapping ----------------------------------------------------------

/// Pick the `update` object out of `session/update` params, enforcing the session filter.
fn session_update_from_params<'a>(params: Option<&'a Value>, session_filter: Option<&str>) -> Option<&'a Value> {
    let params = params?;
    let session_id = params.get("sessionId").and_then(Value::as_str)?;
    if let Some(expected) = session_filter {
        if session_id != expected {
            return None;
        }
    }
    let update = params.get("update")?;
    if !update.is_object() {
        return None;
    }
    update.get("sessionUpdate").and_then(Value::as_str)?;
    Some(update)
}

/// Map one ACP `SessionUpdate` object to [`AcpUpdate`].
fn map_session_update(update: &Value) -> Option<AcpUpdate> {
    let kind = update.get("sessionUpdate")?.as_str()?;
    Some(match kind {
        "agent_message_chunk" => match content_block_text(update.get("content")) {
            Some(text) => AcpUpdate::AgentMessage(text),
            None => AcpUpdate::Other(update.clone()),
        },
        "agent_thought_chunk" => match content_block_text(update.get("content")) {
            Some(text) => AcpUpdate::AgentThought(text),
            None => AcpUpdate::Other(update.clone()),
        },
        "tool_call" => AcpUpdate::ToolCall {
            id: str_field(update, "toolCallId").unwrap_or_default(),
            title: str_field(update, "title").unwrap_or_default(),
            kind: str_field(update, "kind"),
            status: str_field(update, "status"),
            detail: tool_call_detail(update),
        },
        "tool_call_update" => AcpUpdate::ToolCallUpdate {
            id: str_field(update, "toolCallId").unwrap_or_default(),
            status: str_field(update, "status"),
            detail: tool_output_detail(update),
        },
        "plan" => AcpUpdate::Plan(plan_text(update.get("entries"))),
        _ => AcpUpdate::Other(update.clone()),
    })
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Text of a `ContentBlock`: only `{"type":"text","text":...}` maps to a string.
fn content_block_text(content: Option<&Value>) -> Option<String> {
    let content = content?;
    if content.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    content.get("text").and_then(Value::as_str).map(str::to_string)
}

/// Join text from `ToolCallContent` blocks of type `content`
/// (`{"type":"content","content":{"type":"text","text":"..."}}`).
fn tool_content_text(content: Option<&Value>) -> Option<String> {
    let blocks = content?.as_array()?;
    let mut parts: Vec<String> = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("content") {
            continue;
        }
        if let Some(text) = content_block_text(block.get("content")) {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn tool_call_detail(update: &Value) -> Option<String> {
    if let Some(raw_input) = update.get("rawInput").filter(|value| !value.is_null()) {
        return Some(value_text(raw_input));
    }
    tool_content_text(update.get("content"))
}

fn tool_output_detail(update: &Value) -> Option<String> {
    if let Some(text) = tool_content_text(update.get("content")) {
        return Some(text);
    }
    update.get("rawOutput").filter(|value| !value.is_null()).map(output_text)
}

fn output_text(raw_output: &Value) -> String {
    match raw_output {
        Value::String(text) => text.clone(),
        Value::Object(map) => {
            let stdout = map.get("stdout").and_then(Value::as_str);
            let stderr = map.get("stderr").and_then(Value::as_str);
            if stdout.is_some() || stderr.is_some() {
                let mut parts: Vec<&str> = Vec::new();
                for stream in [stdout, stderr].into_iter().flatten() {
                    if !stream.is_empty() {
                        parts.push(stream);
                    }
                }
                parts.join("\n")
            } else {
                raw_output.to_string()
            }
        }
        other => other.to_string(),
    }
}

fn plan_text(entries: Option<&Value>) -> String {
    let Some(entries) = entries.and_then(Value::as_array) else {
        return String::new();
    };
    let mut lines: Vec<String> = Vec::new();
    for entry in entries {
        let Some(content) = entry.get("content").and_then(Value::as_str) else {
            continue;
        };
        if content.trim().is_empty() {
            continue;
        }
        let status = entry.get("status").and_then(Value::as_str).unwrap_or("pending");
        lines.push(format!("- [{status}] {content}"));
    }
    lines.join("\n")
}

// ----- fs/read_text_file -----------------------------------------------------------------

/// Read a text file for `fs/read_text_file`: absolute path or relative to the launch cwd,
/// optional 1-based `line` and `limit` (in lines). Returns `(jsonrpc_code, message)` errors.
fn read_text_file(cwd: &Path, params: &Value) -> Result<String, (i64, String)> {
    let raw_path = params.get("path").and_then(Value::as_str).ok_or_else(|| (-32602, "fs/read_text_file: missing `path`".to_string()))?;
    let requested = Path::new(raw_path);
    let path = if requested.is_absolute() { requested.to_path_buf() } else { cwd.join(requested) };
    let content = TextFile::read(&path, None).map_err(|error| (-32603, format!("fs/read_text_file: failed to read {}: {error}", path.display())))?.text;
    let line = params.get("line").and_then(Value::as_u64).filter(|line| *line > 0);
    let limit = params.get("limit").and_then(Value::as_u64);
    if line.is_none() && limit.is_none() {
        return Ok(content);
    }
    let start = line.unwrap_or(1) as usize - 1;
    let take = limit.map(|n| n.min(usize::MAX as u64) as usize).unwrap_or(usize::MAX);
    let selected: Vec<&str> = content.lines().skip(start).take(take).collect();
    Ok(selected.join("\n"))
}

// ----- NDJSON framing ----------------------------------------------------------------------

enum Incoming {
    Message(Value),
    Ignore(String),
    Oversized(Oversized),
    Eof { detail: Option<String> },
}

/// Classification of a line that exceeded [`MAX_LINE_BYTES`], from its prefix.
#[derive(Debug, Clone, PartialEq)]
enum Oversized {
    Notification,
    ServerRequest(Value),
    Response(Option<Value>),
}

enum LineRead {
    /// A complete line with the trailing `\n` (and optional `\r`) removed.
    Line(Vec<u8>),
    /// A line longer than the cap; it was discarded up to its terminating newline.
    TooLong { prefix: Vec<u8>, total: u64 },
    /// Clean end of stream.
    Eof,
}

/// Read one `\n`-terminated line (handling lines split across arbitrary reads) with a hard
/// byte cap. An oversized line is consumed through its newline and reported as `TooLong`
/// with the first [`OVERSIZED_PREFIX_BYTES`] bytes kept for classification.
fn read_line_capped<R: BufRead>(reader: &mut R, max: usize) -> std::io::Result<LineRead> {
    let mut out: Vec<u8> = Vec::new();
    let mut prefix: Vec<u8> = Vec::new();
    let mut total: u64 = 0;
    let mut too_long = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            if too_long {
                return Ok(LineRead::TooLong { prefix, total });
            }
            if out.is_empty() {
                return Ok(LineRead::Eof);
            }
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(LineRead::Line(out));
        }
        let newline = available.iter().position(|&byte| byte == b'\n');
        let piece = match newline {
            Some(position) => &available[..position],
            None => available,
        };
        total += piece.len() as u64;
        if !too_long {
            if out.len() + piece.len() > max {
                too_long = true;
                prefix = out[..out.len().min(OVERSIZED_PREFIX_BYTES)].to_vec();
                if prefix.len() < OVERSIZED_PREFIX_BYTES {
                    let room = OVERSIZED_PREFIX_BYTES - prefix.len();
                    prefix.extend_from_slice(&piece[..piece.len().min(room)]);
                }
                out = Vec::new();
            } else {
                out.extend_from_slice(piece);
            }
        }
        match newline {
            Some(position) => {
                reader.consume(position + 1);
                if too_long {
                    return Ok(LineRead::TooLong { prefix, total });
                }
                if out.last() == Some(&b'\r') {
                    out.pop();
                }
                return Ok(LineRead::Line(out));
            }
            None => {
                let consumed = available.len();
                reader.consume(consumed);
            }
        }
    }
}

/// Guess what an oversized line was, from its first bytes, so the pending call can be
/// settled instead of waiting forever.
fn classify_oversized(prefix: &[u8], _total: u64) -> Oversized {
    let text = String::from_utf8_lossy(prefix);
    let method_pos = text.find("\"method\"");
    let id_pos = text.find("\"id\"");
    let result_pos = match (text.find("\"result\""), text.find("\"error\"")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let looks_like_response = match (result_pos, method_pos) {
        (Some(result), Some(method)) => result < method,
        (Some(_), None) => true,
        (None, _) => method_pos.is_none(),
    };
    if looks_like_response {
        let id = id_pos.and_then(|position| parse_json_value_at(&text[position + 4..])).filter(|value| !value.is_null());
        return Oversized::Response(id);
    }
    match (method_pos, id_pos) {
        (Some(method), Some(id)) if id < method => match parse_json_value_at(&text[id + 4..]).filter(|value| !value.is_null()) {
            Some(raw_id) => Oversized::ServerRequest(raw_id),
            None => Oversized::Notification,
        },
        _ => Oversized::Notification,
    }
}

/// Parse the JSON value following an `"id"` key (`:900,...`). Returns `None` when the
/// value is cut off by the end of the prefix (so we never answer a guessed id).
fn parse_json_value_at(rest: &str) -> Option<Value> {
    let rest = rest.trim_start();
    let rest = rest.strip_prefix(':')?;
    let rest = rest.trim_start();
    let mut iter = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
    let value = iter.next()?.ok()?;
    let consumed = iter.byte_offset();
    let after = rest[consumed..].trim_start();
    match after.as_bytes().first() {
        Some(b',') | Some(b'}') => Some(value),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn assert_send<T: Send>() {}

    #[test]
    fn client_is_send() {
        assert_send::<AcpClient>();
    }

    #[test]
    fn stop_reason_from_str_maps_known_and_unknown_reasons() {
        assert_eq!(stop_reason_from_str("end_turn"), AcpStop::EndTurn);
        assert_eq!(stop_reason_from_str("max_tokens"), AcpStop::MaxTokens);
        assert_eq!(stop_reason_from_str("max_turn_requests"), AcpStop::MaxTurnRequests);
        assert_eq!(stop_reason_from_str("refusal"), AcpStop::Refusal);
        assert_eq!(stop_reason_from_str("cancelled"), AcpStop::Cancelled);
        assert_eq!(stop_reason_from_str("something_else"), AcpStop::Other("something_else".into()));
    }

    #[test]
    fn read_line_capped_reassembles_lines_split_across_reads() {
        // BufReader with capacity 1 hands out one byte at a time, forcing every line to be
        // split across fill_buf calls.
        let data = b"first line\r\nsecond line\n\nlast without newline";
        let mut reader = BufReader::with_capacity(1, Cursor::new(&data[..]));
        match read_line_capped(&mut reader, 1024).unwrap() {
            LineRead::Line(bytes) => assert_eq!(bytes, b"first line"),
            _ => panic!("expected first line"),
        }
        match read_line_capped(&mut reader, 1024).unwrap() {
            LineRead::Line(bytes) => assert_eq!(bytes, b"second line"),
            _ => panic!("expected second line"),
        }
        match read_line_capped(&mut reader, 1024).unwrap() {
            LineRead::Line(bytes) => assert!(bytes.is_empty()),
            _ => panic!("expected empty line"),
        }
        match read_line_capped(&mut reader, 1024).unwrap() {
            LineRead::Line(bytes) => assert_eq!(bytes, b"last without newline"),
            _ => panic!("expected unterminated final line"),
        }
        assert!(matches!(read_line_capped(&mut reader, 1024).unwrap(), LineRead::Eof));
    }

    #[test]
    fn read_line_capped_skips_oversized_lines_and_resyncs() {
        let mut data = Vec::new();
        data.extend_from_slice(b"ok\n");
        data.extend(std::iter::repeat_n(b'a', 100));
        data.push(b'\n');
        data.extend_from_slice(b"next\n");
        let mut reader = BufReader::with_capacity(7, Cursor::new(data));
        match read_line_capped(&mut reader, 32).unwrap() {
            LineRead::Line(bytes) => assert_eq!(bytes, b"ok"),
            _ => panic!("expected ok"),
        }
        match read_line_capped(&mut reader, 32).unwrap() {
            LineRead::TooLong { prefix, total } => {
                assert_eq!(total, 100);
                assert!(!prefix.is_empty() && prefix.len() <= OVERSIZED_PREFIX_BYTES);
                assert!(prefix.iter().all(|&b| b == b'a'));
            }
            _ => panic!("expected oversized line"),
        }
        match read_line_capped(&mut reader, 32).unwrap() {
            LineRead::Line(bytes) => assert_eq!(bytes, b"next"),
            _ => panic!("expected next line after oversized one"),
        }
        assert!(matches!(read_line_capped(&mut reader, 32).unwrap(), LineRead::Eof));
    }

    #[test]
    fn read_line_capped_accepts_exact_limit_and_rejects_limit_plus_one() {
        let exact = vec![b'x'; 16];
        let mut reader = Cursor::new(exact);
        match read_line_capped(&mut reader, 16).unwrap() {
            LineRead::Line(bytes) => assert_eq!(bytes.len(), 16),
            _ => panic!("line of exactly the cap must be accepted"),
        }
        let over = vec![b'x'; 17];
        let mut reader = Cursor::new(over);
        match read_line_capped(&mut reader, 16).unwrap() {
            LineRead::TooLong { total, .. } => assert_eq!(total, 17),
            _ => panic!("line over the cap must be rejected"),
        }
    }

    #[test]
    fn oversized_lines_are_classified_from_their_prefix() {
        assert_eq!(classify_oversized(br#"{"jsonrpc":"2.0","id":7,"result":{"x":""#, 100), Oversized::Response(Some(json!(7))));
        assert_eq!(
            classify_oversized(br#"{"jsonrpc":"2.0","id":900,"method":"session/request_permission","params":{"#, 100),
            Oversized::ServerRequest(json!(900))
        );
        assert_eq!(classify_oversized(br#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","#, 100), Oversized::Notification);
        // A response whose result happens to contain a "method" key is still a response.
        assert_eq!(classify_oversized(br#"{"jsonrpc":"2.0","id":2,"result":{"method":"x","data":""#, 100), Oversized::Response(Some(json!(2))));
        // Unknown response id (prefix cut before the id): reported as None so pending calls fail.
        assert_eq!(classify_oversized(br#"{"jsonrpc":"2.0","res"#, 100), Oversized::Response(None));
    }

    #[test]
    fn map_session_update_maps_chunks_tools_plan_and_unknown() {
        let message = map_session_update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "hello"}
        }))
        .unwrap();
        assert_eq!(message, AcpUpdate::AgentMessage("hello".into()));

        let thought = map_session_update(&json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": "hmm"}
        }))
        .unwrap();
        assert_eq!(thought, AcpUpdate::AgentThought("hmm".into()));

        let image_chunk = map_session_update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "image", "data": "AAAA", "mimeType": "image/png"}
        }))
        .unwrap();
        match image_chunk {
            AcpUpdate::Other(value) => assert_eq!(value["sessionUpdate"], "agent_message_chunk"),
            other => panic!("expected Other, got {other:?}"),
        }

        let tool = map_session_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Run tests",
            "kind": "execute",
            "status": "pending",
            "rawInput": {"command": "cargo test"},
            "content": [{"type": "content", "content": {"type": "text", "text": "ignored when rawInput exists"}}]
        }))
        .unwrap();
        assert_eq!(
            tool,
            AcpUpdate::ToolCall {
                id: "t1".into(),
                title: "Run tests".into(),
                kind: Some("execute".into()),
                status: Some("pending".into()),
                detail: Some("{\"command\":\"cargo test\"}".into()),
            }
        );

        // tool_call without rawInput falls back to text content blocks.
        let tool_no_raw = map_session_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t2",
            "title": "Read file",
            "content": [
                {"type": "content", "content": {"type": "text", "text": "line one"}},
                {"type": "diff", "path": "a.txt", "newText": "x"}
            ]
        }))
        .unwrap();
        match tool_no_raw {
            AcpUpdate::ToolCall { id, title, kind, status, detail } => {
                assert_eq!(id, "t2");
                assert_eq!(title, "Read file");
                assert_eq!(kind, None);
                assert_eq!(status, None);
                assert_eq!(detail.as_deref(), Some("line one"));
            }
            other => panic!("unexpected {other:?}"),
        }

        // tool_call_update prefers text content blocks ...
        let update = map_session_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "all green"}}],
            "rawOutput": {"stdout": "ignored", "stderr": ""}
        }))
        .unwrap();
        assert_eq!(update, AcpUpdate::ToolCallUpdate { id: "t1".into(), status: Some("completed".into()), detail: Some("all green".into()) });

        // ... then rawOutput streams, then rawOutput strings.
        let streams = map_session_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "rawOutput": {"stdout": "out", "stderr": "err"}
        }))
        .unwrap();
        assert_eq!(streams, AcpUpdate::ToolCallUpdate { id: "t1".into(), status: None, detail: Some("out\nerr".into()) });
        let string_output = map_session_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "status": "completed",
            "rawOutput": "plain text"
        }))
        .unwrap();
        assert_eq!(string_output, AcpUpdate::ToolCallUpdate { id: "t1".into(), status: Some("completed".into()), detail: Some("plain text".into()) });
        let no_detail = map_session_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "status": "in_progress"
        }))
        .unwrap();
        assert_eq!(no_detail, AcpUpdate::ToolCallUpdate { id: "t1".into(), status: Some("in_progress".into()), detail: None });

        let plan = map_session_update(&json!({
            "sessionUpdate": "plan",
            "entries": [
                {"content": "One", "priority": "high", "status": "completed"},
                {"content": "Two", "priority": "medium", "status": "in_progress"},
                {"content": "  ", "priority": "low", "status": "pending"},
                {"content": "Three", "priority": "low"}
            ]
        }))
        .unwrap();
        assert_eq!(plan, AcpUpdate::Plan("- [completed] One\n- [in_progress] Two\n- [pending] Three".into()));

        let unknown = map_session_update(&json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [{"name": "x", "description": "y"}]
        }))
        .unwrap();
        match unknown {
            AcpUpdate::Other(value) => assert_eq!(value["sessionUpdate"], "available_commands_update"),
            other => panic!("expected Other, got {other:?}"),
        }

        assert!(map_session_update(&json!({"noSessionUpdate": true})).is_none());
    }

    #[test]
    fn session_update_from_params_filters_other_sessions_and_malformed_envelopes() {
        let params = json!({
            "sessionId": "s1",
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "x"}}
        });
        assert!(session_update_from_params(Some(&params), Some("s1")).is_some());
        assert!(session_update_from_params(Some(&params), Some("s2")).is_none());
        assert!(session_update_from_params(Some(&params), None).is_some());
        let no_session = json!({"update": {"sessionUpdate": "plan", "entries": []}});
        assert!(session_update_from_params(Some(&no_session), None).is_none());
        let no_update = json!({"sessionId": "s1"});
        assert!(session_update_from_params(Some(&no_update), None).is_none());
        let bad_update = json!({"sessionId": "s1", "update": "nope"});
        assert!(session_update_from_params(Some(&bad_update), None).is_none());
        let no_kind = json!({"sessionId": "s1", "update": {"x": 1}});
        assert!(session_update_from_params(Some(&no_kind), None).is_none());
        assert!(session_update_from_params(None, None).is_none());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tea-acp-unit-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_text_file_supports_absolute_relative_and_line_windows() {
        let dir = temp_dir("read");
        let file = dir.join("data.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\n").unwrap();

        let absolute = file.to_string_lossy().into_owned();
        assert_eq!(read_text_file(&dir, &json!({"path": absolute})).unwrap(), "one\ntwo\nthree\nfour\n");
        assert_eq!(read_text_file(&dir, &json!({"path": "data.txt"})).unwrap(), "one\ntwo\nthree\nfour\n");
        assert_eq!(read_text_file(&dir, &json!({"path": "data.txt", "line": 2, "limit": 2})).unwrap(), "two\nthree");
        assert_eq!(read_text_file(&dir, &json!({"path": "data.txt", "line": 3})).unwrap(), "three\nfour");
        assert_eq!(read_text_file(&dir, &json!({"path": "data.txt", "limit": 1})).unwrap(), "one");
        assert_eq!(read_text_file(&dir, &json!({"path": "data.txt", "line": 10})).unwrap(), "");

        let missing = read_text_file(&dir, &json!({"path": "nope.txt"})).unwrap_err();
        assert_eq!(missing.0, -32603);
        let no_path = read_text_file(&dir, &json!({})).unwrap_err();
        assert_eq!(no_path.0, -32602);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
