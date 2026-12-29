//! Fake ACP agent CLI for `crates/tea-agents/tests/acp.rs`.
//!
//! Speaks ACP (JSON-RPC 2.0 over newline-delimited stdio) like a minimal real agent:
//! `initialize`, `session/new`, `session/load`, `session/prompt`, `session/cancel`.
//! Sessions live in memory only; nothing touches the real user home.
//!
//! Every `session/prompt` streams `session/update` notifications:
//!   1. `agent_thought_chunk`  "thinking"
//!   2. `agent_message_chunk`  "echo: <prompt text>"
//!   3. `tool_call`            id `fake-tool-<turn>`, title "Fake tool", kind "execute", status "pending"
//!   4. `tool_call_update`     status "completed", text + rawOutput "fake tool output"
//!
//! and finally answers the prompt request with `{"stopReason":"end_turn"}`.
//!
//! Optional behaviour switches (environment, read at startup):
//!   TEA_FAKE_ACP_PERMISSION=1       after `tool_call`, send `session/request_permission` (id 900,
//!                                   options accept_once/accept_always/deny_once) and wait for the
//!                                   client's response before continuing. A selected option is
//!                                   echoed as `permission selected: <optionId>`; a cancelled
//!                                   outcome as `permission cancelled` (then `tool_call_update`
//!                                   with status "failed" and the normal end_turn).
//!   TEA_FAKE_ACP_FS_READ=<path>     send `fs/read_text_file` (id 901) and echo the answer as
//!                                   `fs read: <content>` or `fs read error: <code>...`
//!   TEA_FAKE_ACP_FS_WRITE=<path>    send `fs/write_text_file` (id 902) and echo the answer as
//!                                   `fs write: ok` or `fs write error: <code>...`
//!   TEA_FAKE_ACP_UNKNOWN_REQUEST=1  send an unknown server request (id 903, method
//!                                   `fake/unknown_method`) and echo `unknown request: ok` or
//!                                   `unknown request error: <code>...`
//!   TEA_FAKE_ACP_EXTRAS=1           additionally emit a `plan` update and an
//!                                   `available_commands_update` update during each prompt
//!   TEA_FAKE_ACP_NOISE=1            emit an `agent_message_chunk` for another session id and a
//!                                   foreign notification (`fake/notice`) during each prompt
//!   TEA_FAKE_ACP_GARBAGE=1          print one non-JSON line to stdout before serving
//!   TEA_FAKE_ACP_FAIL=<stage>       `init` | `new` | `load` | `prompt` answer that request with a
//!                                   JSON-RPC error (-32603); `crash` exits with code 7 mid-prompt
//!                                   (after the thought/echo/tool_call updates, with two stderr
//!                                   lines and no prompt response); `exit` exits with code 3
//!                                   right after the startup notice.
//! A `--fail <stage>` / `--fail=<stage>` argument is equivalent to TEA_FAKE_ACP_FAIL.
//! `TEA_FAKE_ACP_MCP_CAPTURE=<file>` appends one JSON line per `session/new` /
//! `session/load` with the received `mcpServers` array (and rejects non-array values).
//!
//! `session/load` accepts any session id (creating it in memory if unseen) and replays its
//! stored assistant messages as `agent_message_chunk` notifications before answering `{}`,
//! as ACP's loadSession requires.
//!
//! A `session/cancel` notification that arrives while the fake is waiting for a permission
//! or probe response abandons the wait and answers the prompt with `{"stopReason":"cancelled"}`.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};

const PERMISSION_REQUEST_ID: u64 = 900;
const FS_READ_REQUEST_ID: u64 = 901;
const FS_WRITE_REQUEST_ID: u64 = 902;
const UNKNOWN_REQUEST_ID: u64 = 903;

struct SessionState {
    #[allow(dead_code)]
    cwd: String,
    /// Assistant message texts emitted for this session, replayed by `session/load`.
    history: Vec<String>,
    turns: u64,
}

enum AwaitOutcome {
    Result(Value),
    Error(String),
    TurnCancelled,
    Eof,
}

enum ProbeOutcome {
    Done,
    Cancelled,
    Gone,
}

struct Fake {
    sessions: HashMap<String, SessionState>,
    next_session: u64,
    permission: bool,
    fs_read: Option<String>,
    fs_write: Option<String>,
    unknown_request: bool,
    extras: bool,
    noise: bool,
    fail: Option<String>,
}

fn main() {
    let fail = parse_fail();
    let mut fake = Fake {
        sessions: HashMap::new(),
        next_session: 0,
        permission: env_flag("TEA_FAKE_ACP_PERMISSION"),
        fs_read: env_string("TEA_FAKE_ACP_FS_READ"),
        fs_write: env_string("TEA_FAKE_ACP_FS_WRITE"),
        unknown_request: env_flag("TEA_FAKE_ACP_UNKNOWN_REQUEST"),
        extras: env_flag("TEA_FAKE_ACP_EXTRAS"),
        noise: env_flag("TEA_FAKE_ACP_NOISE"),
        fail,
    };
    eprintln!("tea-fake-acp: ready (fake ACP agent, protocol v1)");
    if fake.fail.as_deref() == Some("exit") {
        eprintln!("tea-fake-acp: exiting at startup (fail=exit)");
        std::process::exit(3);
    }
    if env_flag("TEA_FAKE_ACP_GARBAGE") {
        println!("this line is not json {{");
        let _ = std::io::stdout().flush();
    }
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    fake.run(&mut reader);
}

fn env_flag(name: &str) -> bool {
    match std::env::var(name) {
        Ok(value) => {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
        }
        Err(_) => false,
    }
}

fn env_string(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

/// Validate the ACP `mcpServers` param when present (schema expects an array).
fn validate_mcp_servers(params: &Value) -> Result<(), String> {
    match params.get("mcpServers") {
        None => Ok(()),
        Some(Value::Array(_)) => Ok(()),
        Some(_) => Err("mcpServers must be an array".into()),
    }
}

/// When `TEA_FAKE_ACP_MCP_CAPTURE=<file>` is set, append one JSON line per
/// `session/new` / `session/load` recording the received `mcpServers` so tests
/// can assert session-scoped harness injection reaches the agent.
fn capture_mcp_servers(method: &str, session_id: Option<&str>, params: &Value) {
    let Ok(path) = std::env::var("TEA_FAKE_ACP_MCP_CAPTURE") else { return };
    let path = path.trim().to_string();
    if path.is_empty() {
        return;
    }
    let record = json!({
        "method": method,
        "sessionId": session_id,
        "cwd": params.get("cwd").cloned().unwrap_or(Value::Null),
        "mcpServers": params.get("mcpServers").cloned().unwrap_or(Value::Null),
    });
    if let Some(parent) = std::path::Path::new(&path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{}", record);
    }
}

fn parse_fail() -> Option<String> {
    let mut fail = env_string("TEA_FAKE_ACP_FAIL");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--fail" {
            fail = Some(args.get(index + 1).cloned().unwrap_or_else(|| "init".to_string()));
            index += 2;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("--fail=") {
            fail = Some(if rest.is_empty() { "init".to_string() } else { rest.to_string() });
        }
        index += 1;
    }
    fail
}

impl Fake {
    fn run<R: BufRead>(&mut self, reader: &mut R) {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => break,
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(object) = message.as_object() else {
                continue;
            };
            let method = object.get("method").and_then(Value::as_str).map(str::to_string);
            let id = object.get("id").cloned();
            let params = object.get("params").cloned().unwrap_or(Value::Null);
            match (method, id) {
                (Some(method), Some(id)) if !id.is_null() => self.handle_request(&method, id, &params, reader),
                // Notifications (`session/cancel` at idle) and stray responses are ignored.
                _ => {}
            }
        }
    }

    fn handle_request<R: BufRead>(&mut self, method: &str, id: Value, params: &Value, reader: &mut R) {
        match method {
            "initialize" => {
                if self.fail.as_deref() == Some("init") {
                    self.send_error(id, -32603, "fake failure: initialize (fail=init)");
                    return;
                }
                self.send_result(
                    id,
                    json!({
                        "protocolVersion": 1,
                        "agentInfo": {
                            "name": "tea-fake-acp",
                            "title": "Tea Fake ACP",
                            "version": env!("CARGO_PKG_VERSION")
                        },
                        "agentCapabilities": {
                            "loadSession": true,
                            "promptCapabilities": {
                                "image": false,
                                "audio": false,
                                "embeddedContext": false
                            }
                        },
                        "authMethods": []
                    }),
                );
            }
            "session/new" => {
                if self.fail.as_deref() == Some("new") {
                    self.send_error(id, -32603, "fake failure: session/new (fail=new)");
                    return;
                }
                if let Err(msg) = validate_mcp_servers(params) {
                    self.send_error(id, -32602, &format!("session/new: {msg}"));
                    return;
                }
                let cwd = params.get("cwd").and_then(Value::as_str).unwrap_or("").to_string();
                self.next_session += 1;
                let session_id = format!("fake-session-{}", self.next_session);
                capture_mcp_servers("session/new", Some(&session_id), params);
                self.sessions.insert(session_id.clone(), SessionState { cwd, history: Vec::new(), turns: 0 });
                self.send_result(id, json!({"sessionId": session_id}));
            }
            "session/load" => {
                if self.fail.as_deref() == Some("load") {
                    self.send_error(id, -32603, "fake failure: session/load (fail=load)");
                    return;
                }
                let Some(session_id) = params.get("sessionId").and_then(Value::as_str).map(str::to_string) else {
                    self.send_error(id, -32602, "session/load: missing sessionId");
                    return;
                };
                if let Err(msg) = validate_mcp_servers(params) {
                    self.send_error(id, -32602, &format!("session/load: {msg}"));
                    return;
                }
                capture_mcp_servers("session/load", Some(&session_id), params);
                let cwd = params.get("cwd").and_then(Value::as_str).unwrap_or("").to_string();
                let history = self.session_mut(&session_id, &cwd).history.clone();
                for text in history {
                    self.notify_update(
                        &session_id,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": text}
                        }),
                    );
                }
                self.send_result(id, json!({}));
            }
            "session/prompt" => self.handle_prompt(id, params, reader),
            _ => self.send_error(id, -32601, &format!("Method not found: {method}")),
        }
    }

    fn handle_prompt<R: BufRead>(&mut self, id: Value, params: &Value, reader: &mut R) {
        let crash = match self.fail.as_deref() {
            Some("prompt") => {
                self.send_error(id, -32603, "fake failure: session/prompt (fail=prompt)");
                return;
            }
            Some("crash") => true,
            _ => false,
        };
        let Some(session_id) = params.get("sessionId").and_then(Value::as_str).map(str::to_string) else {
            self.send_error(id, -32602, "session/prompt: missing sessionId");
            return;
        };
        let cwd = params.get("cwd").and_then(Value::as_str).unwrap_or("").to_string();
        let text = prompt_text(params);
        let (turn, tool_id) = {
            let session = self.session_mut(&session_id, &cwd);
            session.turns += 1;
            (session.turns, format!("fake-tool-{}", session.turns))
        };

        if self.noise {
            self.notify_update(
                "some-other-session",
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "other session noise"}
                }),
            );
            self.send(json!({
                "jsonrpc": "2.0",
                "method": "fake/notice",
                "params": {"note": "foreign notification"}
            }));
        }

        self.notify_update(
            &session_id,
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": {"type": "text", "text": "thinking"}
            }),
        );

        let echo = format!("echo: {text}");
        self.emit_assistant(&session_id, &echo);

        if self.extras {
            self.notify_update(
                &session_id,
                json!({
                    "sessionUpdate": "plan",
                    "entries": [
                        {"content": "Inspect the request", "priority": "high", "status": "completed"},
                        {"content": "Run the fake tool", "priority": "medium", "status": "in_progress"},
                        {"content": "Report back", "priority": "low", "status": "pending"}
                    ]
                }),
            );
            self.notify_update(
                &session_id,
                json!({
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": [{"name": "fake", "description": "fake command"}]
                }),
            );
        }

        self.notify_update(
            &session_id,
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": tool_id,
                "title": "Fake tool",
                "kind": "execute",
                "status": "pending",
                "rawInput": {"command": "echo hi", "turn": turn}
            }),
        );

        if crash {
            eprintln!("tea-fake-acp: deliberate crash before answering session/prompt");
            eprintln!("tea-fake-acp: exiting with code 7 (fail=crash)");
            let _ = std::io::stdout().flush();
            std::process::exit(7);
        }

        let mut any_cancelled = false;
        let mut permission_cancelled = false;

        if self.permission {
            match self.ask_permission(&session_id, &tool_id, reader) {
                AwaitOutcome::Result(value) => {
                    let outcome = value.get("outcome");
                    let kind = outcome.and_then(|o| o.get("outcome")).and_then(Value::as_str).unwrap_or("");
                    if kind == "selected" {
                        let option_id = outcome.and_then(|o| o.get("optionId")).and_then(Value::as_str).unwrap_or("").to_string();
                        let note = format!("permission selected: {option_id}");
                        self.emit_assistant(&session_id, &note);
                    } else {
                        permission_cancelled = true;
                    }
                }
                AwaitOutcome::Error(message) => {
                    let note = format!("permission error: {message}");
                    self.emit_assistant(&session_id, &note);
                    permission_cancelled = true;
                }
                AwaitOutcome::TurnCancelled => any_cancelled = true,
                AwaitOutcome::Eof => return,
            }
        }
        if permission_cancelled {
            self.emit_assistant(&session_id, "permission cancelled");
        }

        if !any_cancelled {
            if let Some(path) = self.fs_read.clone() {
                let outcome = self.probe(
                    &session_id,
                    reader,
                    FS_READ_REQUEST_ID,
                    "fs/read_text_file",
                    json!({"sessionId": session_id, "path": path}),
                    "fs read",
                    "fs read error",
                );
                match outcome {
                    ProbeOutcome::Done => {}
                    ProbeOutcome::Cancelled => any_cancelled = true,
                    ProbeOutcome::Gone => return,
                }
            }
        }
        if !any_cancelled {
            if let Some(path) = self.fs_write.clone() {
                let outcome = self.probe(
                    &session_id,
                    reader,
                    FS_WRITE_REQUEST_ID,
                    "fs/write_text_file",
                    json!({
                        "sessionId": session_id,
                        "path": path,
                        "content": "tea fake must never write this"
                    }),
                    "fs write",
                    "fs write error",
                );
                match outcome {
                    ProbeOutcome::Done => {}
                    ProbeOutcome::Cancelled => any_cancelled = true,
                    ProbeOutcome::Gone => return,
                }
            }
        }
        if !any_cancelled && self.unknown_request {
            let outcome = self.probe(
                &session_id,
                reader,
                UNKNOWN_REQUEST_ID,
                "fake/unknown_method",
                json!({"sessionId": session_id}),
                "unknown request",
                "unknown request error",
            );
            match outcome {
                ProbeOutcome::Done => {}
                ProbeOutcome::Cancelled => any_cancelled = true,
                ProbeOutcome::Gone => return,
            }
        }

        if any_cancelled {
            self.emit_assistant(&session_id, "turn cancelled");
            self.send_result(id, json!({"stopReason": "cancelled"}));
            return;
        }

        let (status, stdout_text, stderr_text) = if permission_cancelled {
            ("failed", String::new(), "permission cancelled".to_string())
        } else {
            ("completed", "fake tool output".to_string(), String::new())
        };
        let text_block = if stdout_text.is_empty() { &stderr_text } else { &stdout_text };
        self.notify_update(
            &session_id,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": tool_id,
                "status": status,
                "content": [{"type": "content", "content": {"type": "text", "text": text_block}}],
                "rawOutput": {"stdout": stdout_text, "stderr": stderr_text}
            }),
        );

        self.send_result(id, json!({"stopReason": "end_turn"}));
    }

    fn ask_permission<R: BufRead>(&mut self, session_id: &str, tool_id: &str, reader: &mut R) -> AwaitOutcome {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": PERMISSION_REQUEST_ID,
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {
                    "toolCallId": tool_id,
                    "title": "Fake tool",
                    "kind": "execute",
                    "status": "pending"
                },
                "options": [
                    {"optionId": "accept_once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "accept_always", "name": "Always allow", "kind": "allow_always"},
                    {"optionId": "deny_once", "name": "Deny once", "kind": "reject_once"}
                ]
            }
        }));
        self.await_response(PERMISSION_REQUEST_ID, reader)
    }

    /// Send a server request, wait for its response, and report the outcome as an assistant
    /// message update (`"<ok_label>: <content|ok>"` or `"<error_label>: <code>: <msg>"`).
    #[allow(clippy::too_many_arguments)]
    fn probe<R: BufRead>(
        &mut self,
        session_id: &str,
        reader: &mut R,
        request_id: u64,
        method: &str,
        params: Value,
        ok_label: &str,
        error_label: &str,
    ) -> ProbeOutcome {
        self.send(json!({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}));
        match self.await_response(request_id, reader) {
            AwaitOutcome::Result(value) => {
                let text = value.get("content").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| "ok".to_string());
                let note = format!("{ok_label}: {text}");
                self.emit_assistant(session_id, &note);
                ProbeOutcome::Done
            }
            AwaitOutcome::Error(message) => {
                let note = format!("{error_label}: {message}");
                self.emit_assistant(session_id, &note);
                ProbeOutcome::Done
            }
            AwaitOutcome::TurnCancelled => ProbeOutcome::Cancelled,
            AwaitOutcome::Eof => ProbeOutcome::Gone,
        }
    }

    /// Read stdin until the client answers request `want_id` (or cancels the turn).
    fn await_response<R: BufRead>(&mut self, want_id: u64, reader: &mut R) -> AwaitOutcome {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => return AwaitOutcome::Eof,
                Ok(_) => {}
                Err(_) => return AwaitOutcome::Eof,
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(object) = message.as_object() else {
                continue;
            };
            let method = object.get("method").and_then(Value::as_str);
            let id = object.get("id");
            if method.is_none() {
                if id.and_then(Value::as_u64) == Some(want_id) {
                    if let Some(error) = object.get("error").filter(|error| !error.is_null()) {
                        return AwaitOutcome::Error(error_text(error));
                    }
                    return AwaitOutcome::Result(object.get("result").cloned().unwrap_or(Value::Null));
                }
                continue; // stale or unrelated response
            }
            match method {
                Some("session/cancel") => return AwaitOutcome::TurnCancelled,
                Some("session/prompt") | Some("session/new") | Some("session/load") | Some("initialize") => {
                    // A new client request while this single-threaded fake waits for an
                    // answer: refuse it instead of recursing.
                    if let Some(request_id) = id.filter(|value| !value.is_null()) {
                        self.send_error(request_id.clone(), -32603, "fake agent is busy waiting for a client response");
                    }
                }
                Some(other) => {
                    if let Some(request_id) = id.filter(|value| !value.is_null()) {
                        self.send_error(request_id.clone(), -32601, &format!("Method not found: {other}"));
                    }
                }
                None => {}
            }
        }
    }

    fn session_mut(&mut self, session_id: &str, cwd: &str) -> &mut SessionState {
        self.sessions.entry(session_id.to_string()).or_insert_with(|| SessionState { cwd: cwd.to_string(), history: Vec::new(), turns: 0 })
    }

    fn record_assistant(&mut self, session_id: &str, text: &str) {
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.history.push(text.to_string());
        }
    }

    fn emit_assistant(&mut self, session_id: &str, text: &str) {
        self.record_assistant(session_id, text);
        self.notify_update(
            session_id,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text}
            }),
        );
    }

    fn notify_update(&mut self, session_id: &str, update: Value) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": session_id, "update": update}
        }));
    }

    fn send_result(&mut self, id: Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn send_error(&mut self, id: Value, code: i64, message: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message}
        }));
    }

    fn send(&mut self, value: Value) {
        let Ok(line) = serde_json::to_string(&value) else {
            return;
        };
        let stdout = std::io::stdout();
        let mut lock = stdout.lock();
        let _ = lock.write_all(line.as_bytes());
        let _ = lock.write_all(b"\n");
        let _ = lock.flush();
    }
}

fn prompt_text(params: &Value) -> String {
    let Some(blocks) = params.get("prompt").and_then(Value::as_array) else {
        return String::new();
    };
    let mut parts: Vec<&str> = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                parts.push(text);
            }
        }
    }
    parts.join("\n")
}

fn error_text(error: &Value) -> String {
    let code = error.get("code").and_then(Value::as_i64);
    let message = error.get("message").and_then(Value::as_str).unwrap_or("");
    match (code, message.is_empty()) {
        (Some(code), true) => format!("{code}"),
        (Some(code), false) => format!("{code}: {message}"),
        (None, _) => message.to_string(),
    }
}
