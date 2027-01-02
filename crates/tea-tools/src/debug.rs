//! `debug` tool: a real DAP (Debug Adapter Protocol) session driven by the model.
//!
//! Lets the agent launch a program under a debug adapter (`debugpy` for Python,
//! `lldb-dap` for Rust/C/C++, or an explicit/TEA_DAP_ADAPTER command), set
//! breakpoints, inspect the call stack and locals, evaluate expressions, step,
//! continue, pause and terminate. Sessions are kept in a per-`ToolCtx`
//! [`DapRegistry`] (shared across turns of a session; adapter children are
//! killed when the registry is dropped).

use crate::tool::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tea_dap::{adapter_command, describe_stop, fake_adapter_exe, finish_launch, split_command_line, BreakpointSpec, DapClient};

/// A breakpoint bound to a file: `(path, spec)` where the spec can carry a
/// condition, hit condition, or logpoint message on top of the 1-based line.
type Bp = (PathBuf, BreakpointSpec);

/// Human-readable breakpoint label: `path:line` plus any features.
fn format_bp(path: &Path, spec: &BreakpointSpec) -> String {
    let mut out = format!("{}:{}", path.display(), spec.line);
    if let Some(c) = &spec.condition {
        out.push_str(&format!(" if {c}"));
    }
    if let Some(h) = &spec.hit_condition {
        out.push_str(&format!(" hit {h}"));
    }
    if let Some(m) = &spec.log_message {
        let short: String = m.chars().take(40).collect();
        out.push_str(&format!(" log `{short}`"));
    }
    out
}
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

/// Live debug sessions keyed by session name (default `"default"`).
pub struct DapRegistry {
    sessions: Mutex<HashMap<String, Arc<DebugSession>>>,
}

impl Default for DapRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl DapRegistry {
    pub fn new() -> Self {
        Self { sessions: Mutex::new(HashMap::new()) }
    }
    pub fn get(&self, name: &str) -> Option<Arc<DebugSession>> {
        self.sessions.lock().unwrap().get(name).cloned()
    }
    pub fn insert(&self, name: impl Into<String>, session: Arc<DebugSession>) {
        self.sessions.lock().unwrap().insert(name.into(), session);
    }
    pub fn remove(&self, name: &str) -> Option<Arc<DebugSession>> {
        self.sessions.lock().unwrap().remove(name)
    }
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        v.sort();
        v
    }
    pub fn terminate_all(&self) {
        let sessions: Vec<Arc<DebugSession>> = self.sessions.lock().unwrap().drain().map(|(_, s)| s).collect();
        for s in sessions {
            s.client.kill();
        }
    }
}

impl Drop for DapRegistry {
    fn drop(&mut self) {
        if let Ok(mut g) = self.sessions.lock() {
            for (_, s) in g.drain() {
                s.client.kill();
            }
        }
    }
}

pub struct DebugSession {
    pub client: Arc<DapClient>,
    pub program: String,
    pub adapter: String,
    pub workdir: PathBuf,
    thread_id: AtomicI64,
    frame_id: AtomicI64,
    last_stop: Mutex<Option<Value>>,
    breakpoints: Mutex<Vec<Bp>>,
}

impl DebugSession {
    fn new(client: Arc<DapClient>, program: String, adapter: String, workdir: PathBuf, breakpoints: Vec<Bp>) -> Self {
        Self {
            client,
            program,
            adapter,
            workdir,
            thread_id: AtomicI64::new(0),
            frame_id: AtomicI64::new(0),
            last_stop: Mutex::new(None),
            breakpoints: Mutex::new(breakpoints),
        }
    }
    pub fn thread_id(&self) -> i64 {
        let t = self.thread_id.load(Ordering::SeqCst);
        if t > 0 {
            t
        } else {
            1
        }
    }
    pub fn frame_id(&self) -> i64 {
        self.frame_id.load(Ordering::SeqCst)
    }
    pub fn last_stop(&self) -> Option<Value> {
        self.last_stop.lock().unwrap().clone()
    }
    pub fn breakpoints(&self) -> Vec<Bp> {
        self.breakpoints.lock().unwrap().clone()
    }
    fn record_stop(&self, info: &Value) {
        let tid = info["thread_id"].as_i64().unwrap_or(0);
        if tid > 0 {
            self.thread_id.store(tid, Ordering::SeqCst);
        }
        if let Some(fid) = info.pointer("/frame/id").and_then(|v| v.as_i64()) {
            self.frame_id.store(fid, Ordering::SeqCst);
        }
        *self.last_stop.lock().unwrap() = Some(info.clone());
    }
    fn set_breakpoints_local(&self, path: &Path, specs: &[BreakpointSpec]) {
        let mut bps = self.breakpoints.lock().unwrap();
        bps.retain(|(p, _)| p != path);
        for spec in specs {
            bps.push((path.to_path_buf(), spec.clone()));
        }
    }
}

fn is_exit_error(e: &str) -> bool {
    e == "program terminated" || e.starts_with("program exited")
}

fn adapter_id_for(program: &str, args: &[String]) -> String {
    let joined = format!("{program} {}", args.join(" ")).to_lowercase();
    if joined.contains("debugpy") {
        "debugpy".to_string()
    } else if joined.contains("lldb-dap") {
        "lldb-dap".to_string()
    } else if joined.contains("fake-dap") {
        "tea-fake-dap".to_string()
    } else {
        "dap".to_string()
    }
}

fn stop_text(adapter: &str, info: &Value, verified: Option<(u64, u64)>) -> String {
    let mut out = String::new();
    let reason = info["reason"].as_str().unwrap_or("stopped");
    let frame = &info["frame"];
    let path = frame["path"].as_str().unwrap_or("?");
    let line = frame["line"].as_i64().unwrap_or(0);
    let col = frame["column"].as_i64().unwrap_or(0);
    let name = frame["name"].as_str().unwrap_or("?");
    let tid = info["thread_id"].as_i64().unwrap_or(0);
    out.push_str(&format!("stopped ({reason}) at {path}:{line}:{col} in {name} (thread {tid}) · adapter {adapter}"));
    if let Some((v, t)) = verified {
        out.push_str(&format!(" · breakpoints verified {v}/{t}"));
    }
    out.push('\n');
    let locals = info["locals"].as_array().cloned().unwrap_or_default();
    if locals.is_empty() {
        out.push_str("locals: (none)\n");
    } else {
        let items: Vec<String> = locals
            .iter()
            .map(|v| {
                let n = v["name"].as_str().unwrap_or("");
                let val = v["value"].as_str().unwrap_or("");
                let ty = v["type"].as_str().unwrap_or("");
                if ty.is_empty() {
                    format!("{n}={val}")
                } else {
                    format!("{n}={val} ({ty})")
                }
            })
            .collect();
        out.push_str(&format!("locals: {}\n", items.join(", ")));
    }
    if let Some(d) = info["description"].as_str() {
        if !d.is_empty() {
            out.push_str(&format!("description: {d}\n"));
        }
    }
    if let Some(t) = info["text"].as_str() {
        if !t.is_empty() {
            out.push_str(&format!("text: {t}\n"));
        }
    }
    out.trim_end().to_string()
}

/// Optional breakpoint features from a JSON object (`condition`,
/// `hitCondition`/`hit_condition`, `logMessage`/`log_message`).
fn bp_extras(obj: &Value) -> (Option<String>, Option<String>, Option<String>) {
    let pick = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| obj.get(*k).and_then(|v| v.as_str())).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    };
    (pick(&["condition"]), pick(&["hitCondition", "hit_condition"]), pick(&["logMessage", "log_message"]))
}

fn parse_breakpoints(args: &Value, ctx: &ToolCtx, default_path: Option<&Path>) -> Result<Vec<Bp>, String> {
    let mut out: Vec<Bp> = Vec::new();
    if let Some(arr) = args.get("breakpoints").and_then(|b| b.as_array()) {
        for b in arr {
            let line = b.get("line").and_then(|l| l.as_u64()).ok_or_else(|| "breakpoint entry needs an integer `line`".to_string())?;
            let path = match b.get("path").and_then(|p| p.as_str()) {
                Some(p) if !p.trim().is_empty() => ctx.resolve(p),
                _ => default_path.map(|p| p.to_path_buf()).ok_or_else(|| "breakpoint entry needs `path`".to_string())?,
            };
            let (condition, hit_condition, log_message) = bp_extras(b);
            out.push((path, BreakpointSpec { line: line as u32, condition, hit_condition, log_message }));
        }
    } else if let Some(line) = args.get("line").and_then(|l| l.as_u64()) {
        let path = match args.get("path").and_then(|p| p.as_str()) {
            Some(p) if !p.trim().is_empty() => ctx.resolve(p),
            _ => default_path.map(|p| p.to_path_buf()).ok_or_else(|| "breakpoint needs `path`".to_string())?,
        };
        let (condition, hit_condition, log_message) = bp_extras(args);
        out.push((path, BreakpointSpec { line: line as u32, condition, hit_condition, log_message }));
    }
    Ok(out)
}

fn group_by_file(bps: &[Bp]) -> Vec<(PathBuf, Vec<BreakpointSpec>)> {
    let mut grouped: Vec<(PathBuf, Vec<BreakpointSpec>)> = Vec::new();
    for (path, spec) in bps {
        match grouped.iter_mut().find(|(p, _)| p == path) {
            Some((_, specs)) => {
                if !specs.contains(spec) {
                    specs.push(spec.clone());
                }
            }
            None => grouped.push((path.clone(), vec![spec.clone()])),
        }
    }
    grouped
}

pub struct DebugTool;

#[async_trait]
impl Tool for DebugTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "debug".into(),
            description: "Drive a real debugger via DAP: launch a program under a debug adapter (debugpy for Python, lldb-dap for Rust/C/C++, or an explicit adapter command), set breakpoints, stop and inspect stack frames/locals, evaluate expressions, step (next/step_in/step_out), continue, pause and terminate. Sessions persist across calls (keyed by `session`). Use this instead of guessing when a bug depends on runtime values; clean up with action=terminate.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["launch", "break", "continue", "next", "step_in", "step_out", "pause", "stack", "locals", "eval", "threads", "status", "terminate"],
                        "description": "launch starts a debug session and runs to the first breakpoint (or entry with stop_on_entry). break adds/replaces breakpoints on a running session. continue/next/step_in/step_out/pause resume or step the stopped program. stack/locals/eval/threads inspect the stopped program; eval evaluates an expression in the selected frame. terminate ends the session."
                    },
                    "session": { "type": "string", "description": "Debug session name (default `default`)." },
                    "program": { "type": "string", "description": "launch: program to debug (relative paths resolve against the workspace)." },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "launch: program arguments." },
                    "cwd": { "type": "string", "description": "launch: working directory for the program." },
                    "breakpoints": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "line": { "type": "integer", "description": "1-based line number." },
                                "condition": { "type": "string", "description": "Optional conditional-breakpoint expression (stop only when truthy, e.g. `a > 2`)." },
                                "hitCondition": { "type": "string", "description": "Optional hit-count condition (e.g. `5`, `>= 10`, `% 2`)." },
                                "logMessage": { "type": "string", "description": "Optional logpoint message; adapters that support it log `{expr}` interpolations and keep running instead of stopping." }
                            },
                            "required": ["line"]
                        },
                        "description": "launch/break: breakpoints (`line` 1-based; `path` defaults to the launch program for launch; optional `condition`/`hitCondition`/`logMessage`)."
                    },
                    "path": { "type": "string", "description": "break: single breakpoint file (alternative to breakpoints; requires line)." },
                    "line": { "type": "integer", "description": "break: single breakpoint line." },
                    "condition": { "type": "string", "description": "break (single-breakpoint form): conditional expression." },
                    "hitCondition": { "type": "string", "description": "break (single-breakpoint form): hit-count condition." },
                    "logMessage": { "type": "string", "description": "break (single-breakpoint form): logpoint message." },
                    "stop_on_entry": { "type": "boolean", "description": "launch: stop at program entry before running." },
                    "adapter": { "type": "string", "description": "Optional debug adapter command line (e.g. `python -m debugpy.adapter`); `fake` selects the built-in test adapter. Default: TEA_DAP_ADAPTER env or inferred from the program extension." },
                    "expression": { "type": "string", "description": "eval: expression to evaluate." },
                    "frame_id": { "type": "integer", "description": "locals/eval: stack frame id (default: top frame of the last stop)." },
                    "thread_id": { "type": "integer", "description": "continue/next/step_*/pause/stack: thread id (default: last stopped thread)." },
                    "timeout_ms": { "type": "integer", "description": "Max wait for a stop/exit event (default 15000, clamp 500..120000)." }
                },
                "required": ["action"]
            }),
            read_only: false,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        match execute_debug(call, ctx).await {
            Ok(text) => ToolResult::ok(&call.id, text),
            Err(e) => ToolResult::error(&call.id, format!("debug: {e}")),
        }
    }
}

async fn execute_debug(call: &ToolCall, ctx: &ToolCtx) -> Result<String, String> {
    let args = &call.arguments;
    let action = args.get("action").and_then(|a| a.as_str()).ok_or_else(|| "missing `action`".to_string())?;
    let name = args.get("session").and_then(|s| s.as_str()).unwrap_or("default").to_string();
    let timeout = Duration::from_millis(args.get("timeout_ms").and_then(|t| t.as_u64()).unwrap_or(15_000).clamp(500, 120_000));

    match action {
        "launch" => {
            let program_arg = args.get("program").and_then(|p| p.as_str()).ok_or_else(|| "launch requires `program`".to_string())?;
            let program = ctx.resolve(program_arg);
            if !program.is_file() {
                return Err(format!("program not found: {}", program.display()));
            }
            let program_str = program.to_string_lossy().to_string();
            let program_args: Vec<String> =
                args.get("args").and_then(|a| a.as_array()).map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
            let workdir = match args.get("cwd").and_then(|c| c.as_str()) {
                Some(c) if !c.trim().is_empty() => ctx.resolve(c),
                _ => program.parent().filter(|p| !p.as_os_str().is_empty()).map(|p| p.to_path_buf()).unwrap_or_else(|| ctx.cwd.as_ref().clone()),
            };
            let stop_on_entry = args.get("stop_on_entry").and_then(|b| b.as_bool()).unwrap_or(false);

            let (adapter_prog, adapter_args) = match args.get("adapter").and_then(|a| a.as_str()) {
                Some(spec) if !spec.trim().is_empty() => {
                    if spec.trim() == "fake" {
                        let exe = fake_adapter_exe()
                            .ok_or_else(|| "built-in fake debug adapter binary not found (build tea-dap / set TEA_FAKE_DAP_BIN)".to_string())?;
                        (exe.to_string_lossy().to_string(), Vec::new())
                    } else {
                        split_command_line(spec)
                    }
                }
                _ => adapter_command(&program).ok_or_else(|| {
                    format!("no debug adapter for `{}` (install debugpy for Python or lldb-dap for Rust/C/C++, or pass `adapter`)", program.display())
                })?,
            };
            if adapter_prog.is_empty() {
                return Err("empty debug adapter command".into());
            }
            // Replace an existing session with the same name.
            if let Some(old) = ctx.debug.remove(&name) {
                old.client.disconnect(true).await;
            }
            let client = Arc::new(DapClient::spawn_restricted(&adapter_prog, &adapter_args)?);
            let adapter = adapter_id_for(&adapter_prog, &adapter_args);
            let bps = parse_breakpoints(args, ctx, Some(&program))?;
            let session = Arc::new(DebugSession::new(client.clone(), program_str.clone(), adapter.clone(), workdir.clone(), bps.clone()));
            ctx.debug.insert(name.clone(), session.clone());
            let run: Result<String, String> = async {
                client.initialize("tea", &adapter, Some(&workdir)).await?;
                let launch_pending = client.launch_begin(&program, &program_args, &workdir, Some(stop_on_entry)).await?;
                let mut verified = 0u64;
                let mut total = 0u64;
                for (path, specs) in group_by_file(&bps) {
                    let res = client.set_breakpoints_specs(&path, &specs).await?;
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
                        let info = describe_stop(&client, &stop, 40).await;
                        session.record_stop(&info);
                        Ok(stop_text(&adapter, &info, Some((verified, total))))
                    }
                    Err(e) if is_exit_error(&e) => Ok(format!("program exited before stopping: {e} (exit code {:?}) · adapter {adapter}", client.exit_code())),
                    Err(e) => Err(e),
                }
            }
            .await;
            match run {
                Ok(text) => Ok(text),
                Err(e) => {
                    ctx.debug.remove(&name);
                    client.kill();
                    Err(e)
                }
            }
        }
        "status" => {
            if let Some(s) = ctx.debug.get(&name) {
                let bps = s.breakpoints().iter().map(|(p, spec)| format_bp(p, spec)).collect::<Vec<_>>().join(", ");
                let last = s
                    .last_stop()
                    .map(|i| {
                        format!(
                            "{}:{} ({})",
                            i["frame"]["path"].as_str().unwrap_or("?"),
                            i["frame"]["line"].as_i64().unwrap_or(0),
                            i["reason"].as_str().unwrap_or("?")
                        )
                    })
                    .unwrap_or_else(|| "none".into());
                Ok(format!(
                    "session `{name}`: program={} adapter={} alive={} breakpoints=[{}] last_stop={last}\nother sessions: {:?}",
                    s.program,
                    s.adapter,
                    s.client.is_alive(),
                    bps,
                    ctx.debug.names()
                ))
            } else {
                Ok(format!("no debug session named `{name}` (sessions: {:?})", ctx.debug.names()))
            }
        }
        "terminate" => match ctx.debug.remove(&name) {
            Some(s) => {
                s.client.disconnect(true).await;
                Ok(format!("debug session `{name}` terminated"))
            }
            None => Ok(format!("no debug session named `{name}`")),
        },
        _ => {
            let session = ctx.debug.get(&name).ok_or_else(|| format!("no debug session named `{name}` — call action=launch first"))?;
            let client = session.client.clone();
            match action {
                "break" => {
                    let bps = parse_breakpoints(args, ctx, Some(Path::new(&session.program)))?;
                    if bps.is_empty() {
                        return Err("break requires `breakpoints` or `path`+`line`".into());
                    }
                    let mut verified = 0u64;
                    let mut total = 0u64;
                    let mut lines_out: Vec<String> = Vec::new();
                    for (path, specs) in group_by_file(&bps) {
                        let res = client.set_breakpoints_specs(&path, &specs).await?;
                        session.set_breakpoints_local(&path, &specs);
                        total += specs.len() as u64;
                        for (i, bp) in res.iter().enumerate() {
                            let ok = bp.get("verified").and_then(|v| v.as_bool()).unwrap_or(false);
                            if ok {
                                verified += 1;
                            }
                            let line = bp.get("line").and_then(|l| l.as_i64()).or_else(|| specs.get(i).map(|s| s.line as i64)).unwrap_or(0);
                            let mut label = format!("{}:{} {}", path.display(), line, if ok { "verified" } else { "unverified" });
                            if let Some(spec) = specs.get(i) {
                                if let Some(c) = &spec.condition {
                                    label.push_str(&format!(" if {c}"));
                                }
                                if let Some(h) = &spec.hit_condition {
                                    label.push_str(&format!(" hit {h}"));
                                }
                                if spec.log_message.is_some() {
                                    label.push_str(" log");
                                }
                            }
                            lines_out.push(label);
                        }
                    }
                    Ok(format!("breakpoints set (verified {verified}/{total}): {}", lines_out.join(", ")))
                }
                "continue" | "next" | "step_in" | "step_out" | "pause" => {
                    let tid = args.get("thread_id").and_then(|t| t.as_i64()).unwrap_or_else(|| session.thread_id());
                    match action {
                        "continue" => client.continue_(tid).await?,
                        "next" => client.next(tid).await?,
                        "step_in" => client.step_in(tid).await?,
                        "step_out" => client.step_out(tid).await?,
                        _ => client.pause(tid).await?,
                    }
                    match client.wait_stopped(timeout).await {
                        Ok(stop) => {
                            let info = describe_stop(&client, &stop, 40).await;
                            session.record_stop(&info);
                            Ok(stop_text(&session.adapter, &info, None))
                        }
                        Err(e) if is_exit_error(&e) => Ok(format!("program exited: {e} (exit code {:?})", client.exit_code())),
                        Err(e) => Err(e),
                    }
                }
                "stack" => {
                    let tid = match args.get("thread_id").and_then(|t| t.as_i64()) {
                        Some(t) => t,
                        None => {
                            let threads = client.threads().await?;
                            threads.first().and_then(|t| t.get("id").and_then(|v| v.as_i64())).unwrap_or_else(|| session.thread_id())
                        }
                    };
                    let frames = client.stack_trace(tid).await?;
                    if frames.is_empty() {
                        return Ok(format!("no stack frames for thread {tid}"));
                    }
                    let mut out = format!("stack (thread {tid}, {} frame(s)):\n", frames.len());
                    for (i, f) in frames.iter().take(20).enumerate() {
                        let name = f.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                        let path = f.pointer("/source/path").and_then(|v| v.as_str()).unwrap_or("?");
                        let line = f.get("line").and_then(|v| v.as_i64()).unwrap_or(0);
                        let col = f.get("column").and_then(|v| v.as_i64()).unwrap_or(0);
                        let id = f.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                        out.push_str(&format!("  #{i} {name} at {path}:{line}:{col} [frame_id={id}]\n"));
                    }
                    Ok(out.trim_end().to_string())
                }
                "locals" => {
                    let frame_id = args.get("frame_id").and_then(|f| f.as_i64()).unwrap_or_else(|| session.frame_id());
                    if frame_id <= 0 {
                        return Err("no active stack frame yet (program not stopped, or pass frame_id)".into());
                    }
                    let scopes = client.scopes(frame_id).await?;
                    let scope = scopes
                        .iter()
                        .find(|s| s.get("name").and_then(|n| n.as_str()).map(|n| n.eq_ignore_ascii_case("locals")).unwrap_or(false))
                        .or_else(|| scopes.iter().find(|s| s.get("variablesReference").and_then(|r| r.as_i64()).unwrap_or(0) > 0));
                    let Some(scope) = scope else {
                        return Ok("no scopes available for this frame".into());
                    };
                    let scope_name = scope.get("name").and_then(|n| n.as_str()).unwrap_or("scope");
                    let reference = scope.get("variablesReference").and_then(|r| r.as_i64()).unwrap_or(0);
                    let vars = client.variables(reference).await?;
                    if vars.is_empty() {
                        return Ok(format!("{scope_name}: (empty)"));
                    }
                    let mut out = format!("{scope_name} (frame {frame_id}):\n");
                    for v in vars.iter().take(80) {
                        let n = v.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        let val = v.get("value").and_then(|x| x.as_str()).unwrap_or("");
                        let ty = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
                        if ty.is_empty() {
                            out.push_str(&format!("  {n} = {val}\n"));
                        } else {
                            out.push_str(&format!("  {n} = {val} ({ty})\n"));
                        }
                    }
                    if vars.len() > 80 {
                        out.push_str(&format!("  … {} more\n", vars.len() - 80));
                    }
                    Ok(out.trim_end().to_string())
                }
                "eval" => {
                    let expr = args
                        .get("expression")
                        .and_then(|e| e.as_str())
                        .filter(|e| !e.trim().is_empty())
                        .ok_or_else(|| "eval requires `expression`".to_string())?;
                    let frame = match args.get("frame_id").and_then(|f| f.as_i64()) {
                        Some(f) if f > 0 => Some(f),
                        _ => {
                            let f = session.frame_id();
                            if f > 0 {
                                Some(f)
                            } else {
                                None
                            }
                        }
                    };
                    let result = client.evaluate(expr, frame, Some("repl")).await?;
                    Ok(format!("{expr} = {result}"))
                }
                "threads" => {
                    let threads = client.threads().await?;
                    let items: Vec<String> = threads
                        .iter()
                        .map(|t| {
                            format!("id={} name={}", t.get("id").and_then(|v| v.as_i64()).unwrap_or(0), t.get("name").and_then(|v| v.as_str()).unwrap_or("?"))
                        })
                        .collect();
                    Ok(if items.is_empty() { "no threads".to_string() } else { format!("threads: {}", items.join(", ")) })
                }
                other => Err(format!("unknown action `{other}`")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tea_protocol::ToolCall;

    fn call(args: Value) -> ToolCall {
        ToolCall { id: "c1".into(), name: "debug".into(), arguments: args }
    }

    fn ctx(dir: &Path) -> ToolCtx {
        ToolCtx::new(dir, dir.join("artifacts"))
    }

    fn fake_adapter() -> String {
        tea_dap::fake_adapter_exe().expect("tea-fake-dap binary should be found (build tea-dap or set TEA_FAKE_DAP_BIN)").to_string_lossy().to_string()
    }

    #[test]
    fn spec_is_non_read_only_and_lists_actions() {
        let spec = DebugTool.spec();
        assert_eq!(spec.name, "debug");
        assert!(!spec.read_only);
        let actions = spec.schema["properties"]["action"]["enum"].as_array().unwrap();
        for a in ["launch", "break", "continue", "next", "step_in", "step_out", "pause", "stack", "locals", "eval", "threads", "status", "terminate"] {
            assert!(actions.iter().any(|v| v == a), "missing action {a}");
        }
    }

    #[test]
    fn parses_conditional_hit_and_log_breakpoints() {
        let dir = std::env::temp_dir().join(format!("tea_debug_bp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ctx(&dir);
        let bps = parse_breakpoints(
            &json!({"breakpoints": [
                {"path": "a.py", "line": 3, "condition": "x > 1"},
                {"path": "a.py", "line": 5, "hitCondition": ">= 3"},
                {"path": "a.py", "line": 7, "logMessage": "x={x}"}
            ]}),
            &ctx,
            None,
        )
        .unwrap();
        assert_eq!(bps.len(), 3);
        assert_eq!(bps[0].1.line, 3);
        assert_eq!(bps[0].1.condition.as_deref(), Some("x > 1"));
        assert_eq!(bps[1].1.hit_condition.as_deref(), Some(">= 3"));
        assert_eq!(bps[2].1.log_message.as_deref(), Some("x={x}"));
        let grouped = group_by_file(&bps);
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].1.len(), 3);
        // Single-breakpoint form accepts top-level condition as well.
        let single = parse_breakpoints(&json!({"path": "a.py", "line": 9, "condition": "ok"}), &ctx, None).unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].1.condition.as_deref(), Some("ok"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn debug_tool_launch_eval_next_continue_and_terminate_with_fake_adapter() {
        let dir = std::env::temp_dir().join(format!("tea_debug_tool_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("prog.py"), "print('hi')\n").unwrap();
        let ctx = ctx(&dir);
        let tool = DebugTool;
        let adapter = fake_adapter();

        // Launch with a breakpoint at line 12 → stops there.
        let r = tool
            .execute(
                &call(json!({
                    "action": "launch",
                    "program": "prog.py",
                    "adapter": adapter,
                    "breakpoints": [{"path": "prog.py", "line": 12}]
                })),
                &ctx,
            )
            .await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("stopped (breakpoint)"), "{}", r.preview);
        assert!(r.preview.contains("prog.py:12"), "{}", r.preview);
        assert!(r.preview.contains("in main"), "{}", r.preview);
        assert!(r.preview.contains("breakpoints verified 1/1"), "{}", r.preview);
        assert!(r.preview.contains("x=42 (int)"), "{}", r.preview);

        // eval
        let r = tool.execute(&call(json!({"action": "eval", "expression": "x+1"})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok);
        assert_eq!(r.preview, "x+1 = 43");

        // locals
        let r = tool.execute(&call(json!({"action": "locals"})), &ctx).await;
        assert!(r.preview.contains("Locals"), "{}", r.preview);
        assert!(r.preview.contains("x = 42 (int)"), "{}", r.preview);

        // stack
        let r = tool.execute(&call(json!({"action": "stack"})), &ctx).await;
        assert!(r.preview.contains("#0 main"), "{}", r.preview);
        assert!(r.preview.contains("frame_id=1"), "{}", r.preview);

        // threads
        let r = tool.execute(&call(json!({"action": "threads"})), &ctx).await;
        assert!(r.preview.contains("id=1 name=main"), "{}", r.preview);

        // next → line 13
        let r = tool.execute(&call(json!({"action": "next"})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("stopped (step)"), "{}", r.preview);
        assert!(r.preview.contains("prog.py:13"), "{}", r.preview);

        // break (adds another breakpoint)
        let r = tool.execute(&call(json!({"action": "break", "path": "prog.py", "line": 20})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("verified 1/1"), "{}", r.preview);
        assert!(r.preview.contains("prog.py:20"), "{}", r.preview);

        // status
        let r = tool.execute(&call(json!({"action": "status"})), &ctx).await;
        assert!(r.preview.contains("session `default`"), "{}", r.preview);
        assert!(r.preview.contains("prog.py:20"), "{}", r.preview);

        // continue → program exits
        let r = tool.execute(&call(json!({"action": "continue"})), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("program exited"), "{}", r.preview);

        // terminate
        let r = tool.execute(&call(json!({"action": "terminate"})), &ctx).await;
        assert!(r.preview.contains("terminated"), "{}", r.preview);
        assert!(ctx.debug.names().is_empty());

        // unknown session errors cleanly
        let r = tool.execute(&call(json!({"action": "stack"})), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("no debug session named `default`"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The debugged program inherits the environment of the adapter.
    #[tokio::test]
    async fn a_debugged_program_does_not_see_api_keys() {
        let dir = std::env::temp_dir().join(format!("tea_debug_tool_env_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("prog.py"), "print('hi')\n").unwrap();
        std::env::set_var("TEA_DEBUG_TEST_API_KEY", "not-a-real-key");
        let ctx = ctx(&dir);
        let launch = json!({"action": "launch", "program": "prog.py", "adapter": fake_adapter(), "breakpoints": [{"path": "prog.py", "line": 12}]});
        let r = DebugTool.execute(&call(launch), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        let r = DebugTool.execute(&call(json!({"action": "eval", "expression": "env:TEA_DEBUG_TEST_API_KEY"})), &ctx).await;
        assert!(r.preview.ends_with("= unset"), "{}", r.preview);
        let r = DebugTool.execute(&call(json!({"action": "eval", "expression": "env:PATH"})), &ctx).await;
        assert!(!r.preview.ends_with("= unset"), "{}", r.preview);
        DebugTool.execute(&call(json!({"action": "terminate"})), &ctx).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn debug_tool_reports_errors_for_missing_program_and_adapter() {
        let dir = std::env::temp_dir().join(format!("tea_debug_tool_err_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ctx(&dir);
        let tool = DebugTool;
        let r = tool.execute(&call(json!({"action": "launch", "program": "nope.py"})), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("program not found"), "{}", r.preview);
        // Existing file with an unknown extension and no adapter → clear error.
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        let r = tool.execute(&call(json!({"action": "launch", "program": "notes.txt"})), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("no debug adapter"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
