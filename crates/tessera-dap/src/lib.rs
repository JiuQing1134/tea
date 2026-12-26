//! Minimal Debug Adapter Protocol (DAP) client for Tessera.
//!
//! Speaks DAP over a child process' stdio using `Content-Length` framing.
//! The client tracks requests by sequence number, routes events through a
//! broadcast channel, answers adapter→client reverse requests with a safe
//! error (so adapters never hang), and kills the adapter child on drop.
//!
//! Real adapters used in tests: `python -m debugpy.adapter` (debugpy) and
//! `lldb-dap` (C/C++/Rust; found on PATH or under `/usr/lib/llvm-*/bin`).
//! Deterministic test double: `tessera-fake-dap` (see [`fake_adapter`]).

pub mod fake_adapter;

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;

/// Default timeout for ordinary DAP requests.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Default timeout for waiting on a `stopped` / `terminated` event.
pub const DEFAULT_EVENT_TIMEOUT: Duration = Duration::from_secs(30);

/// A source breakpoint: 1-based line plus optional DAP breakpoint features:
/// - `condition`: expression that must be truthy to stop (e.g. `a > 2` for
///   debugpy / `$x == 3` for lldb-dap)
/// - `hit_condition`: stop only after the breakpoint has been hit this many
///   times (e.g. `5`, `>= 10`, `% 2`)
/// - `log_message`: logpoint message instead of stopping (adapters that
///   support it substitute `{expr}` in the message and keep running)
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BreakpointSpec {
    pub line: u32,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
    pub log_message: Option<String>,
}

impl BreakpointSpec {
    /// Unconditional breakpoint.
    pub fn line(line: u32) -> Self {
        Self { line, condition: None, hit_condition: None, log_message: None }
    }
}

impl BreakpointSpec {
    /// True when this is a plain line breakpoint without extra features.
    pub fn is_plain(&self) -> bool {
        self.condition.is_none() && self.hit_condition.is_none() && self.log_message.is_none()
    }
}

/// Normalize a breakpoint condition: trim, collapse newlines to spaces, empty
/// → `None`, cap at 500 chars.
pub fn normalize_breakpoint_condition(cond: Option<&str>) -> Option<String> {
    let raw = cond?;
    let cleaned: String = raw
        .replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.chars().take(500).collect())
    }
}

/// Normalize a logpoint message: trim, empty → `None`, cap at 500 chars
/// (newlines are kept so multi-line log messages survive).
pub fn normalize_log_message(msg: Option<&str>) -> Option<String> {
    let raw = msg?.trim();
    if raw.is_empty() {
        None
    } else {
        Some(raw.chars().take(500).collect())
    }
}

#[derive(Debug, Clone)]
pub struct StoppedEvent {
    pub reason: String,
    pub thread_id: Option<i64>,
    pub description: Option<String>,
    pub text: Option<String>,
}

struct Inner {
    stdin: tokio::sync::Mutex<ChildStdin>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>,
    /// Append-only log of adapter events; consumers advance `cursor`.
    events: Mutex<Vec<Value>>,
    cursor: Mutex<usize>,
    notify: tokio::sync::Notify,
    alive: AtomicBool,
    next_seq: AtomicI64,
    child: Mutex<Option<Child>>,
    last_exit: AtomicI64,
}

impl Inner {
    fn exit_code(&self) -> Option<i64> {
        let v = self.last_exit.load(Ordering::SeqCst);
        if v == i64::MIN {
            None
        } else {
            Some(v)
        }
    }
}

/// A connected debug adapter (one child process).
pub struct DapClient {
    inner: Arc<Inner>,
}

impl Clone for DapClient {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone() }
    }
}

impl Drop for DapClient {
    fn drop(&mut self) {
        // Kill the adapter when the last handle goes away.
        self.kill();
    }
}

async fn write_frame(stdin: &tokio::sync::Mutex<ChildStdin>, msg: &Value) -> Result<(), String> {
    let body = serde_json::to_vec(msg).map_err(|e| format!("serialize DAP message: {e}"))?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut guard = stdin.lock().await;
    guard
        .write_all(header.as_bytes())
        .await
        .map_err(|e| format!("write DAP header: {e}"))?;
    guard.write_all(&body).await.map_err(|e| format!("write DAP body: {e}"))?;
    guard.flush().await.map_err(|e| format!("flush DAP: {e}"))?;
    Ok(())
}

async fn read_frame<R: tokio::io::AsyncRead + Unpin>(reader: &mut BufReader<R>) -> Option<Vec<u8>> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.ok()?;
        if n == 0 {
            return None;
        }
        let t = line.trim_end_matches(['\r', '\n']);
        if t.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some(v) = t.strip_prefix("Content-Length:").or_else(|| t.strip_prefix("content-length:")) {
            len = v.trim().parse::<usize>().ok();
        }
    }
    let n = len?;
    let mut buf = vec![0u8; n];
    reader.read_exact(&mut buf).await.ok()?;
    Some(buf)
}

async fn reader_loop(inner: Arc<Inner>, stdout: tokio::process::ChildStdout) {
    let mut reader = BufReader::new(stdout);
    while let Some(bytes) = read_frame(&mut reader).await {
        let Ok(msg) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        match msg.get("type").and_then(|t| t.as_str()) {
            Some("response") => {
                let req_seq = msg.get("request_seq").and_then(|s| s.as_i64());
                if let Some(seq) = req_seq {
                    let sender = inner.pending.lock().unwrap().remove(&seq);
                    if let Some(tx) = sender {
                        let success = msg.get("success").and_then(|s| s.as_bool()).unwrap_or(true);
                        if success {
                            let body = msg.get("body").cloned().unwrap_or(Value::Null);
                            let _ = tx.send(Ok(body));
                        } else {
                            let message = msg
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or("DAP request failed")
                                .to_string();
                            let _ = tx.send(Err(message));
                        }
                    }
                }
            }
            Some("event") => {
                match msg.get("event").and_then(|e| e.as_str()) {
                    Some("exited") => {
                        if let Some(code) = msg.pointer("/body/exitCode").and_then(|c| c.as_i64()) {
                            inner.last_exit.store(code, Ordering::SeqCst);
                        } else {
                            inner.last_exit.store(-1, Ordering::SeqCst);
                        }
                    }
                    Some("terminated") => {
                        // Fall through: subscribers waiting for termination see it.
                    }
                    _ => {}
                }
                {
                    let mut log = inner.events.lock().unwrap();
                    if log.len() >= 4096 {
                        // Keep memory bounded; consumers only need recent events.
                        let drop_n = log.len() - 2048;
                        log.drain(0..drop_n);
                        let mut cur = inner.cursor.lock().unwrap();
                        *cur = cur.saturating_sub(drop_n);
                    }
                    log.push(msg);
                }
                inner.notify.notify_waiters();
            }
            Some("request") => {
                // Adapter → client reverse request (e.g. runInTerminal, source).
                // We have no terminal to hand out; answer with an error so the
                // adapter does not block forever.
                let seq = msg.get("seq").cloned().unwrap_or(Value::Null);
                let command = msg.get("command").and_then(|c| c.as_str()).unwrap_or("unknown");
                let resp = json!({
                    "seq": inner.next_seq.fetch_add(1, Ordering::SeqCst),
                    "type": "response",
                    "request_seq": seq,
                    "success": false,
                    "command": command,
                    "message": format!("reverse request `{command}` is not supported by tessera (use internalConsole / file output)")
                });
                let _ = write_frame(&inner.stdin, &resp).await;
            }
            _ => {}
        }
    }
    inner.alive.store(false, Ordering::SeqCst);
    let mut map = inner.pending.lock().unwrap();
    for (_, tx) in map.drain() {
        let _ = tx.send(Err("debug adapter exited".to_string()));
    }
    drop(map);
    inner.events.lock().unwrap().push(json!({"type": "event", "event": "dap-closed"}));
    inner.notify.notify_waiters();
}

impl DapClient {
    /// Spawn a debug adapter process (`program args...`) and return a client.
    pub fn spawn(program: &str, args: &[String]) -> Result<DapClient, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| format!("failed to start debug adapter `{program}`: {e}"))?;
        let stdin = child.stdin.take().ok_or_else(|| "debug adapter has no stdin".to_string())?;
        let stdout = child.stdout.take().ok_or_else(|| "debug adapter has no stdout".to_string())?;
        let inner = Arc::new(Inner {
            stdin: tokio::sync::Mutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            events: Mutex::new(Vec::new()),
            cursor: Mutex::new(0),
            notify: tokio::sync::Notify::new(),
            alive: AtomicBool::new(true),
            next_seq: AtomicI64::new(1),
            child: Mutex::new(Some(child)),
            last_exit: AtomicI64::new(i64::MIN),
        });
        let reader_inner = inner.clone();
        tokio::spawn(async move {
            reader_loop(reader_inner, stdout).await;
        });
        Ok(DapClient { inner })
    }

    /// Send a DAP request without waiting for its response.
    async fn begin_request(&self, command: &str, arguments: Value) -> Result<PendingRequest, String> {
        if !self.inner.alive.load(Ordering::SeqCst) {
            return Err(format!("debug adapter is not running (cannot send `{command}`)"));
        }
        let seq = self.inner.next_seq.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(seq, tx);
        let msg = json!({"seq": seq, "type": "request", "command": command, "arguments": arguments});
        if let Err(e) = write_frame(&self.inner.stdin, &msg).await {
            self.inner.pending.lock().unwrap().remove(&seq);
            return Err(e);
        }
        Ok(PendingRequest { inner: self.inner.clone(), seq, rx, command: command.to_string() })
    }

    /// Send a DAP request and wait for its response body.
    pub async fn request(&self, command: &str, arguments: Value, timeout: Duration) -> Result<Value, String> {
        let pending = self.begin_request(command, arguments).await?;
        match pending.wait(timeout).await {
            Ok(Ok(body)) => Ok(body),
            Ok(Err(message)) => Err(format!("{command} failed: {message}")),
            Err(e) if e == "__timeout__" => {
                Err(format!("DAP request `{command}` timed out after {} ms", timeout.as_millis()))
            }
            Err(e) => Err(e),
        }
    }

    pub async fn initialize(&self, client_id: &str, adapter_id: &str, cwd: Option<&Path>) -> Result<Value, String> {
        let mut args = json!({
            "clientID": client_id,
            "clientName": "tessera",
            "adapterID": adapter_id,
            "locale": "en-US",
            "linesStartAt1": true,
            "columnsStartAt1": true,
            "pathFormat": "path",
            "supportsRunInTerminalRequest": false,
        });
        if let Some(cwd) = cwd {
            args["cwd"] = json!(cwd.to_string_lossy());
        }
        self.request("initialize", args, DEFAULT_REQUEST_TIMEOUT).await
    }

    fn launch_args(program: &Path, args: &[String], cwd: &Path, stop_on_entry: Option<bool>) -> Value {
        json!({
            "program": program.to_string_lossy(),
            "args": args,
            "cwd": cwd.to_string_lossy(),
            "stopOnEntry": stop_on_entry.unwrap_or(false),
            "console": "internalConsole",
            "justMyCode": true,
        })
    }

    /// Send `launch` without waiting for its response. Some adapters (debugpy)
    /// only answer `launch` after `configurationDone`; use [`finish_launch`]
    /// afterwards. For adapters that answer immediately the response is simply
    /// delivered to the pending handle.
    pub async fn launch_begin(
        &self,
        program: &Path,
        args: &[String],
        cwd: &Path,
        stop_on_entry: Option<bool>,
    ) -> Result<PendingRequest, String> {
        self.begin_request("launch", Self::launch_args(program, args, cwd, stop_on_entry)).await
    }

    pub async fn launch(
        &self,
        program: &Path,
        args: &[String],
        cwd: &Path,
        stop_on_entry: Option<bool>,
    ) -> Result<Value, String> {
        let pending = self.launch_begin(program, args, cwd, stop_on_entry).await?;
        match pending.wait(DEFAULT_REQUEST_TIMEOUT).await {
            Ok(Ok(body)) => Ok(body),
            Ok(Err(message)) => Err(format!("launch failed: {message}")),
            Err(e) if e == "__timeout__" => Err(format!(
                "DAP request `launch` timed out after {} ms",
                DEFAULT_REQUEST_TIMEOUT.as_millis()
            )),
            Err(e) => Err(e),
        }
    }

    pub async fn attach(&self, config: Value) -> Result<Value, String> {
        self.request("attach", config, DEFAULT_REQUEST_TIMEOUT).await
    }

    /// Set source breakpoints with optional conditions (`condition` is sent
    /// only when non-empty after trimming; newlines are collapsed to spaces
    /// and the string is capped at 500 chars).
    pub async fn set_breakpoints_specs(&self, path: &Path, specs: &[BreakpointSpec]) -> Result<Vec<Value>, String> {
        let bps: Vec<Value> = specs
            .iter()
            .map(|s| {
                let mut obj = json!({"line": s.line});
                if let Some(cond) = normalize_breakpoint_condition(s.condition.as_deref()) {
                    obj["condition"] = json!(cond);
                }
                if let Some(hit) = normalize_breakpoint_condition(s.hit_condition.as_deref()) {
                    obj["hitCondition"] = json!(hit);
                }
                if let Some(msg) = normalize_log_message(s.log_message.as_deref()) {
                    obj["logMessage"] = json!(msg);
                }
                obj
            })
            .collect();
        let body = self
            .request(
                "setBreakpoints",
                json!({"source": {"path": path.to_string_lossy()}, "breakpoints": bps}),
                DEFAULT_REQUEST_TIMEOUT,
            )
            .await?;
        Ok(body.get("breakpoints").and_then(|b| b.as_array()).cloned().unwrap_or_default())
    }

    pub async fn set_breakpoints(&self, path: &Path, lines: &[u32]) -> Result<Vec<Value>, String> {
        let specs: Vec<BreakpointSpec> = lines.iter().map(|l| BreakpointSpec::line(*l)).collect();
        self.set_breakpoints_specs(path, &specs).await
    }

    pub async fn set_exception_breakpoints(&self, filters: Vec<String>) -> Result<(), String> {
        self.request("setExceptionBreakpoints", json!({"filters": filters}), DEFAULT_REQUEST_TIMEOUT)
            .await
            .map(|_| ())
    }

    pub async fn configuration_done(&self) -> Result<(), String> {
        self.request("configurationDone", json!({}), DEFAULT_REQUEST_TIMEOUT).await.map(|_| ())
    }

    pub async fn threads(&self) -> Result<Vec<Value>, String> {
        let body = self.request("threads", json!({}), DEFAULT_REQUEST_TIMEOUT).await?;
        Ok(body.get("threads").and_then(|t| t.as_array()).cloned().unwrap_or_default())
    }

    pub async fn stack_trace(&self, thread_id: i64) -> Result<Vec<Value>, String> {
        let body = self
            .request(
                "stackTrace",
                json!({"threadId": thread_id, "startFrame": 0, "levels": 20}),
                DEFAULT_REQUEST_TIMEOUT,
            )
            .await?;
        Ok(body.get("stackFrames").and_then(|f| f.as_array()).cloned().unwrap_or_default())
    }

    pub async fn scopes(&self, frame_id: i64) -> Result<Vec<Value>, String> {
        let body = self.request("scopes", json!({"frameId": frame_id}), DEFAULT_REQUEST_TIMEOUT).await?;
        Ok(body.get("scopes").and_then(|s| s.as_array()).cloned().unwrap_or_default())
    }

    pub async fn variables(&self, reference: i64) -> Result<Vec<Value>, String> {
        let body = self
            .request("variables", json!({"variablesReference": reference}), DEFAULT_REQUEST_TIMEOUT)
            .await?;
        Ok(body.get("variables").and_then(|v| v.as_array()).cloned().unwrap_or_default())
    }

    pub async fn evaluate(&self, expression: &str, frame_id: Option<i64>, context: Option<&str>) -> Result<String, String> {
        let mut args = json!({"expression": expression, "context": context.unwrap_or("repl")});
        if let Some(f) = frame_id {
            args["frameId"] = json!(f);
        }
        let body = self.request("evaluate", args, DEFAULT_REQUEST_TIMEOUT).await?;
        let raw = body.get("result").and_then(|r| r.as_str()).unwrap_or("");
        Ok(clean_eval_result(raw))
    }

    async fn thread_cmd(&self, command: &str, thread_id: i64) -> Result<(), String> {
        self.request(command, json!({"threadId": thread_id}), DEFAULT_REQUEST_TIMEOUT).await.map(|_| ())
    }
    pub async fn continue_(&self, thread_id: i64) -> Result<(), String> {
        self.thread_cmd("continue", thread_id).await
    }
    pub async fn next(&self, thread_id: i64) -> Result<(), String> {
        self.thread_cmd("next", thread_id).await
    }
    pub async fn step_in(&self, thread_id: i64) -> Result<(), String> {
        self.thread_cmd("stepIn", thread_id).await
    }
    pub async fn step_out(&self, thread_id: i64) -> Result<(), String> {
        self.thread_cmd("stepOut", thread_id).await
    }
    pub async fn pause(&self, thread_id: i64) -> Result<(), String> {
        self.thread_cmd("pause", thread_id).await
    }

    /// Best-effort `disconnect`, then kill the adapter child process.
    pub async fn disconnect(&self, terminate: bool) {
        self.inner.alive.store(true, Ordering::SeqCst);
        let _ = tokio::time::timeout(
            Duration::from_millis(1500),
            self.request("disconnect", json!({"terminateDebuggee": terminate}), Duration::from_millis(1500)),
        )
        .await;
        self.kill();
    }

    /// Kill the adapter child immediately (sync; safe from `Drop`).
    pub fn kill(&self) {
        self.inner.alive.store(false, Ordering::SeqCst);
        if let Ok(mut g) = self.inner.child.lock() {
            if let Some(mut child) = g.take() {
                let _ = child.start_kill();
            }
        }
        let mut map = self.inner.pending.lock().unwrap();
        for (_, tx) in map.drain() {
            let _ = tx.send(Err("debug adapter killed".to_string()));
        }
    }

    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::SeqCst)
    }

    pub fn exit_code(&self) -> Option<i64> {
        self.inner.exit_code()
    }

    /// Wait for the next queued adapter event (advancing the shared cursor).
    async fn next_event(&self, deadline: tokio::time::Instant) -> Result<Value, String> {
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let log = self.inner.events.lock().unwrap();
                let mut cur = self.inner.cursor.lock().unwrap();
                if *cur < log.len() {
                    let ev = log[*cur].clone();
                    *cur += 1;
                    return Ok(ev);
                }
            }
            match tokio::time::timeout_at(deadline, notified).await {
                Ok(()) => continue,
                Err(_) => return Err("__timeout__".into()),
            }
        }
    }

    /// Wait for the next `stopped` event. `Err("program terminated")` (or
    /// `"program exited with code N"`) when the debuggee ends first.
    pub async fn wait_stopped(&self, timeout: Duration) -> Result<StoppedEvent, String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let ev = match self.next_event(deadline).await {
                Ok(v) => v,
                Err(e) if e == "__timeout__" => {
                    return Err(format!("timed out after {} ms waiting for the debugger to stop", timeout.as_millis()))
                }
                Err(e) => return Err(e),
            };
            match ev.get("event").and_then(|e| e.as_str()) {
                Some("stopped") => {
                    let body = ev.get("body").cloned().unwrap_or(Value::Null);
                    return Ok(StoppedEvent {
                        reason: body.get("reason").and_then(|r| r.as_str()).unwrap_or("unknown").to_string(),
                        thread_id: body.get("threadId").and_then(|t| t.as_i64()),
                        description: body.get("description").and_then(|d| d.as_str()).map(str::to_string),
                        text: body.get("text").and_then(|t| t.as_str()).map(str::to_string),
                    });
                }
                Some("terminated") => {
                    return Err(match self.inner.exit_code() {
                        Some(c) => format!("program exited with code {c}"),
                        None => "program terminated".to_string(),
                    });
                }
                Some("dap-closed") => {
                    return Err(match self.inner.exit_code() {
                        Some(c) => format!("program exited with code {c}"),
                        None => "debug adapter exited".to_string(),
                    });
                }
                _ => {}
            }
        }
    }

    /// Wait until the debuggee exits (`exited` or `terminated` event).
    pub async fn wait_terminated(&self, timeout: Duration) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let ev = match self.next_event(deadline).await {
                Ok(v) => v,
                Err(e) if e == "__timeout__" => {
                    return Err(format!("timed out after {} ms waiting for the program to exit", timeout.as_millis()))
                }
                Err(e) => return Err(e),
            };
            match ev.get("event").and_then(|e| e.as_str()) {
                Some("exited") | Some("terminated") | Some("dap-closed") => return Ok(()),
                _ => {}
            }
        }
    }
}

/// lldb-dap's `repl` evaluation context formats expressions the way the LLDB
/// console does: `(int) $0 = 5` (or `$0 = 5` for untyped values). Callers want
/// the value itself, so strip a leading `(type) $N = ` / `$N = ` prefix.
/// debugpy and the fake adapter return plain values and pass through unchanged.
fn clean_eval_result(raw: &str) -> String {
    if let Some(idx) = raw.find(" = ") {
        let head = raw[..idx].trim();
        let is_lldb_prefix = !head.is_empty()
            && head.len() <= 120
            && !head.contains('\n')
            && !head.contains('=')
            && (head.starts_with('$') || head.starts_with('('));
        if is_lldb_prefix {
            return raw[idx + 3..].trim().to_string();
        }
    }
    raw.to_string()
}

/// A request sent to the adapter whose response has not been awaited yet.
pub struct PendingRequest {
    inner: Arc<Inner>,
    seq: i64,
    rx: oneshot::Receiver<Result<Value, String>>,
    command: String,
}

impl PendingRequest {
    pub fn seq(&self) -> i64 {
        self.seq
    }
    pub fn command(&self) -> &str {
        &self.command
    }
    /// Wait for the response. `Ok(Ok(body))` success, `Ok(Err(msg))` adapter
    /// error response, `Err("__timeout__")` timeout, `Err(other)` transport.
    pub async fn wait(self, timeout: Duration) -> Result<Result<Value, String>, String> {
        match tokio::time::timeout(timeout, self.rx).await {
            Ok(Ok(res)) => Ok(res),
            Ok(Err(_)) => Err(format!("debug adapter closed while waiting for `{}`", self.command)),
            Err(_) => {
                self.inner.pending.lock().unwrap().remove(&self.seq);
                Err("__timeout__".to_string())
            }
        }
    }
}

/// Wait briefly for a previously sent `launch` response. Adapters that hold
/// the response until `configurationDone` (debugpy) are tolerated: a timeout
/// here is treated as success as long as the adapter is still alive.
pub async fn finish_launch(pending: PendingRequest, timeout: Duration) -> Result<(), String> {
    match pending.wait(timeout).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(message)) => Err(format!("launch failed: {message}")),
        Err(e) if e == "__timeout__" => Ok(()),
        Err(e) => Err(e),
    }
}

/// Split a command line into program + args (whitespace separated; double
/// quotes group tokens).
pub fn split_command_line(line: &str) -> (String, Vec<String>) {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in line.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    let mut it = tokens.into_iter();
    let program = it.next().unwrap_or_default();
    (program, it.collect())
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into())
            .split(';')
            .map(|s| s.to_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        if cfg!(windows) {
            for ext in &exts {
                let cand = dir.join(format!("{name}{ext}"));
                if cand.is_file() {
                    return Some(cand);
                }
            }
        } else {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Look at the first bytes of `program` to recognise a native executable
/// (ELF, Mach-O, or PE/COFF) — C/C++ targets are usually compiled binaries
/// without a source extension.
fn is_native_binary(program: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(program) else { return false };
    let mut magic = [0u8; 4];
    if f.read_exact(&mut magic).is_err() {
        return false;
    }
    magic[0..4] == [0x7f, b'E', b'L', b'F']
        || magic == [0xfe, 0xed, 0xfa, 0xce]
        || magic == [0xfe, 0xed, 0xfa, 0xcf]
        || magic == [0xce, 0xfa, 0xed, 0xfe]
        || magic == [0xcf, 0xfa, 0xed, 0xfe]
        || magic[0..2] == [b'M', b'Z']
}

/// Pick a debug adapter for `program`:
/// 1. `TESSERA_DAP_ADAPTER` env override (full command line);
/// 2. `.py` → `python -m debugpy.adapter`;
/// 3. `.rs/.c/.cc/.cpp/.cxx/.h/.hpp` sources, `.exe`, or native ELF/Mach-O/PE
///    binaries → `lldb-dap` if found (PATH or `/usr/lib/llvm-*/bin`);
/// 4. otherwise `None`.
pub fn adapter_command(program: &Path) -> Option<(String, Vec<String>)> {
    if let Ok(over) = std::env::var("TESSERA_DAP_ADAPTER") {
        let over = over.trim();
        if !over.is_empty() {
            let (p, a) = split_command_line(over);
            if !p.is_empty() {
                return Some((p, a));
            }
        }
    }
    let ext = program.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    match ext.as_str() {
        "py" | "pyw" => Some(("python".to_string(), vec!["-m".to_string(), "debugpy.adapter".to_string()])),
        "rs" | "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "hxx" => {
            find_lldb_dap().map(|path| (path, Vec::new()))
        }
        _ if is_native_binary(program) => find_lldb_dap().map(|path| (path, Vec::new())),
        _ => None,
    }
}

/// Locate an LLDB DAP adapter binary. Most distros ship it as `lldb-dap`, but
/// Ubuntu 24.04 only symlinks versioned names (`lldb-dap-18`) into PATH and
/// keeps the unversioned binary under `/usr/lib/llvm-*/bin/`.
fn find_lldb_dap() -> Option<String> {
    for name in ["lldb-dap", "lldb-dap-18", "lldb-dap-19", "lldb-vscode", "lldb-vscode-18"] {
        if find_on_path(name).is_some() {
            return Some(name.to_string());
        }
    }
    #[cfg(unix)]
    {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/usr/lib") {
            for e in entries.flatten() {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("llvm-") {
                    dirs.push(e.path().join("bin"));
                }
            }
        }
        dirs.sort();
        for dir in dirs.into_iter().rev() {
            for bin in ["lldb-dap", "lldb-vscode"] {
                let cand = dir.join(bin);
                if cand.is_file() {
                    return Some(cand.to_string_lossy().to_string());
                }
            }
        }
    }
    None
}

/// Locate the `tessera-fake-dap` test double binary (for tests / the `debug`
/// tool's `"adapter": "fake"` shortcut). Searches `TESSERA_FAKE_DAP_BIN`,
/// next to the current executable, the Cargo target dirs, then PATH.
pub fn fake_adapter_exe() -> Option<PathBuf> {
    let bin = if cfg!(windows) { "tessera-fake-dap.exe" } else { "tessera-fake-dap" };
    if let Ok(p) = std::env::var("TESSERA_FAKE_DAP_BIN") {
        let pb = PathBuf::from(&p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let mut seen: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            seen.push(dir.join(bin));
            if let Some(parent) = dir.parent() {
                seen.push(parent.join(bin));
                seen.push(parent.join("debug").join(bin));
                seen.push(parent.join("release").join(bin));
            }
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo) = manifest.parent().and_then(|p| p.parent()) {
        seen.push(repo.join("target").join("debug").join(bin));
        seen.push(repo.join("target").join("release").join(bin));
    }
    seen.push(PathBuf::from("C:/tessera-target/debug").join(bin));
    seen.push(PathBuf::from("C:/tessera-target/release").join(bin));
    for cand in seen {
        if cand.is_file() {
            return Some(cand);
        }
    }
    find_on_path("tessera-fake-dap")
}

/// Extract a compact stop summary from a stopped debuggee: top frame,
/// locals (first scope), etc.
pub async fn describe_stop(client: &DapClient, stop: &StoppedEvent, max_vars: usize) -> Value {
    let thread_id = stop.thread_id.unwrap_or(1);
    let frames = client.stack_trace(thread_id).await.unwrap_or_default();
    let top = frames.first().cloned().unwrap_or(Value::Null);
    let frame_id = top.get("id").and_then(|v| v.as_i64()).unwrap_or(1);
    let frame = json!({
        "id": frame_id,
        "name": top.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
        "path": top.pointer("/source/path").and_then(|v| v.as_str()).unwrap_or(""),
        "line": top.get("line").and_then(|v| v.as_i64()).unwrap_or(0),
        "column": top.get("column").and_then(|v| v.as_i64()).unwrap_or(0),
    });
    let mut locals: Vec<Value> = Vec::new();
    if let Ok(scopes) = client.scopes(frame_id).await {
        if let Some(scope) = scopes
            .iter()
            .find(|s| s.get("name").and_then(|n| n.as_str()).map(|n| n.eq_ignore_ascii_case("locals")).unwrap_or(false))
            .or_else(|| scopes.first())
        {
            if let Some(r) = scope.get("variablesReference").and_then(|v| v.as_i64()) {
                if let Ok(vars) = client.variables(r).await {
                    for v in vars.into_iter().take(max_vars) {
                        locals.push(json!({
                            "name": v.get("name").and_then(|n| n.as_str()).unwrap_or(""),
                            "value": v.get("value").and_then(|n| n.as_str()).unwrap_or(""),
                            "type": v.get("type").and_then(|n| n.as_str()).unwrap_or(""),
                        }));
                    }
                }
            }
        }
    }
    json!({
        "reason": stop.reason,
        "thread_id": thread_id,
        "description": stop.description,
        "text": stop.text,
        "frame": frame,
        "locals": locals,
        "frames": frames.len(),
    })
}

fn adapter_id_for(program: &str, args: &[String]) -> String {
    let joined = format!("{program} {}", args.join(" ")).to_lowercase();
    if joined.contains("debugpy") {
        "debugpy".to_string()
    } else if joined.contains("lldb-dap") || joined.contains("lldb-vscode") {
        "lldb-dap".to_string()
    } else if joined.contains("fake-dap") {
        "tessera-fake-dap".to_string()
    } else {
        "dap".to_string()
    }
}

/// High-level: spawn an adapter, launch `program`, set breakpoints, stop on
/// entry or at the first breakpoint, collect stop info + evaluations, then
/// disconnect. Returns a JSON summary:
/// `{adapter, breakpoints_verified, breakpoints_total, stopped: {reason, thread_id, frame:{...}, locals:[...]}, evals:[{expr,result}], exited?}`.
pub async fn debug_program(
    program: &Path,
    program_args: &[String],
    breakpoints: &[(PathBuf, u32)],
    stop_on_entry: bool,
    adapter_override: Option<&str>,
    cwd: Option<&Path>,
    evals: &[String],
    timeout: Duration,
) -> Result<Value, String> {
    let specs: Vec<(PathBuf, BreakpointSpec)> =
        breakpoints.iter().map(|(p, l)| (p.clone(), BreakpointSpec::line(*l))).collect();
    debug_program_specs(
        program,
        program_args,
        &specs,
        stop_on_entry,
        adapter_override,
        cwd,
        evals,
        timeout,
    )
    .await
}

/// Like [`debug_program`] but each breakpoint carries full [`BreakpointSpec`]
/// features (condition / hitCondition / logMessage).
pub async fn debug_program_specs(
    program: &Path,
    program_args: &[String],
    breakpoints: &[(PathBuf, BreakpointSpec)],
    stop_on_entry: bool,
    adapter_override: Option<&str>,
    cwd: Option<&Path>,
    evals: &[String],
    timeout: Duration,
) -> Result<Value, String> {
    let (adapter_prog, adapter_args) = match adapter_override {
        Some(a) if !a.trim().is_empty() => split_command_line(a),
        _ => adapter_command(program).ok_or_else(|| {
            format!(
                "no debug adapter configured for `{}` (install debugpy for Python or lldb-dap, or set TESSERA_DAP_ADAPTER)",
                program.display()
            )
        })?,
    };
    if adapter_prog.is_empty() {
        return Err("empty debug adapter command".into());
    }
    let adapter = adapter_id_for(&adapter_prog, &adapter_args);
    let cwd_path = cwd.map(|p| p.to_path_buf()).unwrap_or_else(|| {
        program.parent().filter(|p| !p.as_os_str().is_empty()).map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."))
    });
    let client = DapClient::spawn(&adapter_prog, &adapter_args)?;
    let result: Result<Value, String> = async {
        client.initialize("tessera", &adapter, Some(&cwd_path)).await?;
        let launch_pending = client.launch_begin(program, program_args, &cwd_path, Some(stop_on_entry)).await?;
        // Group breakpoints by file.
        let mut by_file: Vec<(PathBuf, Vec<BreakpointSpec>)> = Vec::new();
        for (path, spec) in breakpoints {
            match by_file.iter_mut().find(|(p, _)| p == path) {
                Some((_, specs)) => specs.push(spec.clone()),
                None => by_file.push((path.clone(), vec![spec.clone()])),
            }
        }
        let mut verified = 0u64;
        let mut total = 0u64;
        for (path, specs) in &by_file {
            let res = client.set_breakpoints_specs(path, specs).await?;
            total += specs.len() as u64;
            for bp in &res {
                if bp.get("verified").and_then(|v| v.as_bool()).unwrap_or(false) {
                    verified += 1;
                }
            }
        }
        let _ = client.set_exception_breakpoints(vec![]).await;
        client.configuration_done().await?;
        finish_launch(launch_pending, Duration::from_millis(1500)).await?;
        match client.wait_stopped(timeout).await {
            Ok(stop) => {
                let mut info = describe_stop(&client, &stop, 40).await;
                let frame_id = info.pointer("/frame/id").and_then(|v| v.as_i64());
                let mut eval_results: Vec<Value> = Vec::new();
                for expr in evals {
                    match client.evaluate(expr, frame_id, Some("repl")).await {
                        Ok(r) => eval_results.push(json!({"expr": expr, "result": r})),
                        Err(e) => eval_results.push(json!({"expr": expr, "error": e})),
                    }
                }
                info["evals"] = json!(eval_results);
                Ok(json!({
                    "adapter": adapter,
                    "breakpoints_verified": verified,
                    "breakpoints_total": total,
                    "stopped": info,
                }))
            }
            Err(e) if e == "program terminated" || e.starts_with("program exited") => {
                Ok(json!({
                    "adapter": adapter,
                    "breakpoints_verified": verified,
                    "breakpoints_total": total,
                    "stopped": Value::Null,
                    "exited": {"detail": e, "code": client.exit_code()},
                }))
            }
            Err(e) => Err(e),
        }
    }
    .await;
    client.disconnect(true).await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_eval_result_strips_lldb_repl_prefix() {
        assert_eq!(clean_eval_result("(int) $0 = 5"), "5");
        assert_eq!(clean_eval_result("(const char *) $1 = 0x000000000000\"hi\""), "0x000000000000\"hi\"");
        assert_eq!(clean_eval_result("$0 = 42"), "42");
        assert_eq!(clean_eval_result("5"), "5");
        assert_eq!(clean_eval_result(""), "");
        assert_eq!(clean_eval_result("True"), "True");
        assert_eq!(clean_eval_result("'a = b'"), "'a = b'");
    }

    #[test]
    fn split_command_line_groups_quotes() {
        let (p, a) = split_command_line(r#""C:/Program Files/python.exe" -m debugpy.adapter"#);
        assert_eq!(p, "C:/Program Files/python.exe");
        assert_eq!(a, vec!["-m".to_string(), "debugpy.adapter".to_string()]);
    }

    #[test]
    fn detects_native_binary_magic() {
        let dir = std::env::temp_dir().join(format!("tessera_dap_magic_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let elf = dir.join("prog");
        std::fs::write(&elf, b"\x7fELF\x02\x01\x01rest").unwrap();
        assert!(is_native_binary(&elf));
        let pe = dir.join("prog.exe");
        std::fs::write(&pe, b"MZ\x90\x00rest").unwrap();
        assert!(is_native_binary(&pe));
        let txt = dir.join("notes");
        std::fs::write(&txt, b"not a binary").unwrap();
        assert!(!is_native_binary(&txt));
        assert!(!is_native_binary(&dir.join("missing")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
