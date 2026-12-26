//! In-process DAP (Debug Adapter Protocol) engine for the native desktop app.
//!
//! Ported from the previous Tauri host (`debug_launch_impl` / `debug_action_impl`
//! / `debug_set_breakpoints_impl`): the UI sends requests over a channel to a
//! worker thread that owns a tokio runtime and the live [`DebugRegistry`], and
//! reads back JSON snapshots (the same shape the old web UI consumed).
//!
//! Supported: multiple concurrent sessions, launch with breakpoints (condition /
//! hitCondition / logMessage), live breakpoint sync, pause/continue/next/step
//! in/step out, call stack, locals, evaluate, threads, and watch expressions
//! (re-evaluated at every stop, persisted by the UI settings).

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

const DEBUG_LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);
const DEBUG_ACTION_TIMEOUT_MS: u64 = 15_000;
const DEBUG_MAX_VARS: usize = 40;

/// Breakpoints as the UI edits them: `(raw path, 1-based line, optional condition)`.
pub type Breakpoints = Vec<(String, u32, Option<String>)>;

/// Parameters for starting a new debug session.
#[derive(Clone, Debug, Default)]
pub struct DebugLaunchParams {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub adapter: Option<String>,
    pub breakpoints: Breakpoints,
    pub stop_on_entry: bool,
}

/// One live debug session. `state` is "running" | "stopped" | "exited";
/// `last_stopped` is the most recent stop summary (null while running/after
/// exit); `frames`/`locals` are cached so switching back to this session from
/// the UI restores its call stack and variables.
struct DebugSession {
    id: String,
    client: tessera_dap::DapClient,
    adapter: String,
    program: String,
    breakpoints: Value,
    thread_id: i64,
    frame_id: i64,
    last_stopped: Value,
    frames: Vec<Value>,
    locals: Vec<Value>,
    state: &'static str,
    exited: Option<Value>,
    /// Absolute source paths that currently have breakpoints set on the adapter.
    bp_paths: Vec<PathBuf>,
}

#[derive(Default)]
struct DebugRegistry {
    sessions: Vec<DebugSession>,
    active: Option<String>,
    next_id: u64,
    /// Watch expressions (persisted by the UI settings).
    watch: Vec<String>,
    /// Last evaluation of `watch` at a stop.
    watch_results: Vec<Value>,
    /// Result of the most recent `eval` action.
    last_eval: Value,
    /// Most recent thread list (from `threads`).
    threads: Vec<Value>,
}

impl DebugRegistry {
    fn summaries(&self) -> Vec<Value> {
        self.sessions
            .iter()
            .map(|s| {
                json!({
                    "session_id": s.id,
                    "adapter": s.adapter,
                    "program": s.program,
                    "state": s.state,
                    "running": s.state != "exited",
                })
            })
            .collect()
    }
    fn index_of(&self, id: &str) -> Option<usize> {
        self.sessions.iter().position(|s| s.id == id)
    }
}

/// Snapshot of the debug registry in the idle state (no sessions).
fn idle_state() -> Value {
    json!({
        "running": false,
        "state": "idle",
        "adapter": Value::Null,
        "program": Value::Null,
        "breakpoints": {"verified": 0, "total": 0, "items": []},
        "stopped": Value::Null,
        "exited": Value::Null,
        "session_id": Value::Null,
        "active_id": Value::Null,
        "sessions": [],
        "frames": [],
        "locals": [],
    })
}

/// Idle state snapshot (no debug sessions) — the initial UI value.
pub fn idle_value() -> Value {
    idle_state()
}

fn state_json(reg: &DebugRegistry) -> Value {
    let mut out = match reg.active.as_deref().and_then(|id| reg.index_of(id)).map(|i| &reg.sessions[i]) {
        None => idle_state(),
        Some(s) => json!({
            "running": s.state != "exited",
            "state": s.state,
            "adapter": s.adapter,
            "program": s.program,
            "breakpoints": s.breakpoints,
            "stopped": if s.last_stopped.is_null() { Value::Null } else { s.last_stopped.clone() },
            "exited": s.exited.clone().unwrap_or(Value::Null),
            "session_id": s.id,
            "active_id": reg.active.clone(),
            "sessions": reg.summaries(),
            "frames": s.frames,
            "locals": s.locals,
        }),
    };
    if let Some(obj) = out.as_object_mut() {
        obj.insert("watch".into(), json!(reg.watch));
        obj.insert("watch_results".into(), json!(reg.watch_results));
        obj.insert("eval".into(), reg.last_eval.clone());
        obj.insert("threads".into(), json!(reg.threads));
    }
    out
}

fn debug_adapter_id(program: &str, args: &[String]) -> String {
    let joined = format!("{program} {}", args.join(" ")).to_lowercase();
    if joined.contains("debugpy") {
        "debugpy".to_string()
    } else if joined.contains("lldb-dap") {
        "lldb-dap".to_string()
    } else if joined.contains("fake-dap") {
        "tessera-fake-dap".to_string()
    } else {
        "dap".to_string()
    }
}

fn debug_resolve_path(root: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw.trim());
    if p.is_absolute() {
        p
    } else {
        root.join(p)
    }
}

fn debug_frame_json(frame: &Value) -> Value {
    let raw_path = frame.pointer("/source/path").and_then(|v| v.as_str()).unwrap_or("");
    // debugpy on Windows reports verbatim paths (`\\?\C:\...`); strip the
    // prefix so pills, tabs and file lookups show the plain path.
    let path = raw_path.strip_prefix(r"\\?\").unwrap_or(raw_path);
    json!({
        "id": frame.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
        "name": frame.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
        "path": path,
        "line": frame.get("line").and_then(|v| v.as_i64()).unwrap_or(0),
        "column": frame.get("column").and_then(|v| v.as_i64()).unwrap_or(0),
    })
}

/// `wait_stopped` errors that mean the debuggee (or its adapter) ended.
fn debug_is_exit_error(e: &str) -> bool {
    e == "program terminated" || e.starts_with("program exited") || e == "debug adapter exited"
}

/// Stop summary shaped for the Debug panel: like `tessera_dap::describe_stop`
/// but `frames` is the full frame array (not a count) and `frame` is its top.
async fn debug_stop_info(
    client: &tessera_dap::DapClient,
    stop: &tessera_dap::StoppedEvent,
    fallback_thread: i64,
) -> Value {
    let thread_id = stop.thread_id.unwrap_or(fallback_thread);
    let mut info = tessera_dap::describe_stop(client, stop, DEBUG_MAX_VARS).await;
    info["thread_id"] = json!(thread_id);
    let frames: Vec<Value> = client
        .stack_trace(thread_id)
        .await
        .unwrap_or_default()
        .iter()
        .map(debug_frame_json)
        .collect();
    if let Some(top) = frames.first() {
        info["frame"] = top.clone();
    }
    info["frames"] = Value::Array(frames);
    info
}

/// Locals from the "Locals" scope (or the first scope) of `frame_id`.
async fn debug_locals(client: &tessera_dap::DapClient, frame_id: i64) -> Result<Vec<Value>, String> {
    let scopes = client.scopes(frame_id).await?;
    let scope = scopes
        .iter()
        .find(|s| {
            s.get("name")
                .and_then(|n| n.as_str())
                .map(|n| n.eq_ignore_ascii_case("locals"))
                .unwrap_or(false)
        })
        .or_else(|| scopes.first());
    let Some(reference) = scope.and_then(|s| s.get("variablesReference")).and_then(|v| v.as_i64()) else {
        return Ok(Vec::new());
    };
    let vars = client.variables(reference).await?;
    Ok(vars
        .iter()
        .take(200)
        .map(|v| {
            json!({
                "name": v.get("name").and_then(|n| n.as_str()).unwrap_or(""),
                "value": v.get("value").and_then(|n| n.as_str()).unwrap_or(""),
                "type": v.get("type").and_then(|n| n.as_str()).unwrap_or(""),
            })
        })
        .collect())
}

fn debug_normalize_condition(c: Option<&str>) -> Option<String> {
    tessera_dap::normalize_breakpoint_condition(c)
}

fn breakpoint_spec(line: u32, cond: Option<&str>) -> tessera_dap::BreakpointSpec {
    let mut spec = tessera_dap::BreakpointSpec::line(line);
    spec.condition = debug_normalize_condition(cond);
    spec
}

fn debug_breakpoint_items(bps: &[(String, u32, Option<String>)]) -> Vec<Value> {
    bps.iter()
        .map(|(path, line, cond)| {
            let mut item = json!({"path": path, "line": line, "verified": false});
            if let Some(c) = debug_normalize_condition(cond.as_deref()) {
                item["condition"] = json!(c);
            }
            item
        })
        .collect()
}

/// Push the full breakpoint set to `sess`'s adapter: clears files that no
/// longer have breakpoints, groups the rest by resolved path, sends
/// `setBreakpoints` with conditions, and records verified flags.
async fn debug_apply_breakpoints(
    sess: &mut DebugSession,
    root: &Path,
    bps: &[(String, u32, Option<String>)],
) -> Result<Value, String> {
    let total = bps.len();
    let mut items = debug_breakpoint_items(bps);
    let mut groups: Vec<(PathBuf, Vec<usize>)> = Vec::new();
    for (i, (raw, _, _)) in bps.iter().enumerate() {
        let abs = debug_resolve_path(root, raw);
        match groups.iter_mut().find(|(p, _)| *p == abs) {
            Some((_, idxs)) => idxs.push(i),
            None => groups.push((abs, vec![i])),
        }
    }
    for old in &sess.bp_paths {
        if !groups.iter().any(|(p, _)| p == old) {
            sess.client.set_breakpoints_specs(old, &[]).await?;
        }
    }
    let mut verified: u64 = 0;
    for (abs, idxs) in &groups {
        let specs: Vec<tessera_dap::BreakpointSpec> = idxs
            .iter()
            .map(|&i| breakpoint_spec(bps[i].1, bps[i].2.as_deref()))
            .collect();
        let res = sess.client.set_breakpoints_specs(abs, &specs).await?;
        for (j, &i) in idxs.iter().enumerate() {
            let ok = res
                .get(j)
                .and_then(|b| b.get("verified"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            items[i]["verified"] = json!(ok);
            if ok {
                verified += 1;
            }
        }
    }
    sess.bp_paths = groups.into_iter().map(|(p, _)| p).collect();
    let breakpoints = json!({"verified": verified, "total": total, "items": items});
    sess.breakpoints = breakpoints.clone();
    Ok(breakpoints)
}

/// Evaluate every watch expression in `frame_id` (0 → no frame), returning
/// `{expression, result | error}` entries.
async fn eval_watch(client: &tessera_dap::DapClient, watch: &[String], frame_id: i64) -> Vec<Value> {
    let mut out = Vec::new();
    let fid = if frame_id > 0 { Some(frame_id) } else { None };
    for expr in watch {
        let expr = expr.trim();
        if expr.is_empty() {
            continue;
        }
        match client.evaluate(expr, fid, Some("repl")).await {
            Ok(r) => out.push(json!({"expression": expr, "result": r})),
            Err(e) => out.push(json!({"expression": expr, "error": e})),
        }
    }
    out
}

async fn launch_impl(reg: &mut DebugRegistry, root: &Path, params: DebugLaunchParams) -> Result<Value, String> {
    let program_raw = params.program.trim().to_string();
    if program_raw.is_empty() {
        return Err("program is required".into());
    }
    let program_path = debug_resolve_path(root, &program_raw);
    let cwd_path = match params.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => debug_resolve_path(root, c),
        None => root.to_path_buf(),
    };
    // Adapter precedence: explicit `adapter` > TESSERA_DAP_ADAPTER > by extension.
    let (adapter_prog, adapter_args) = match params.adapter.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => tessera_dap::split_command_line(a),
        None => tessera_dap::adapter_command(&program_path).ok_or_else(|| {
            format!(
                "no debug adapter configured for `{program_raw}` (install debugpy for Python or lldb-dap, or set TESSERA_DAP_ADAPTER)"
            )
        })?,
    };
    if adapter_prog.trim().is_empty() {
        return Err("empty debug adapter command".into());
    }
    let adapter_id = debug_adapter_id(&adapter_prog, &adapter_args);
    // New sessions never replace existing ones; the id only advances on success.
    let id = format!("dbg_{}", reg.next_id + 1);
    let client = tessera_dap::DapClient::spawn(&adapter_prog, &adapter_args)?;

    enum Launched {
        Stopped { stopped: Value, thread_id: i64, frame_id: i64, frames: Vec<Value>, locals: Vec<Value> },
        Exited { exited: Value },
    }
    let run: Result<(Value, Vec<PathBuf>, Launched), String> = async {
        client.initialize("tessera", &adapter_id, Some(&cwd_path)).await?;
        let pending = client
            .launch_begin(&program_path, &params.args, &cwd_path, Some(params.stop_on_entry))
            .await?;

        // Group breakpoints by resolved file path; keep the caller's order and
        // raw path strings in the items list so the UI can match them.
        let total = params.breakpoints.len();
        let mut items = debug_breakpoint_items(&params.breakpoints);
        let mut groups: Vec<(PathBuf, Vec<usize>)> = Vec::new();
        for (i, (raw, _, _)) in params.breakpoints.iter().enumerate() {
            let abs = debug_resolve_path(root, raw);
            match groups.iter_mut().find(|(p, _)| *p == abs) {
                Some((_, idxs)) => idxs.push(i),
                None => groups.push((abs, vec![i])),
            }
        }
        let mut verified: u64 = 0;
        for (abs, idxs) in &groups {
            let specs: Vec<tessera_dap::BreakpointSpec> = idxs
                .iter()
                .map(|&i| breakpoint_spec(params.breakpoints[i].1, params.breakpoints[i].2.as_deref()))
                .collect();
            let res = client.set_breakpoints_specs(abs, &specs).await?;
            for (j, &i) in idxs.iter().enumerate() {
                let ok = res
                    .get(j)
                    .and_then(|b| b.get("verified"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                items[i]["verified"] = json!(ok);
                if ok {
                    verified += 1;
                }
            }
        }
        let breakpoints = json!({"verified": verified, "total": total, "items": items});
        let bp_paths: Vec<PathBuf> = groups.into_iter().map(|(p, _)| p).collect();
        let _ = client.set_exception_breakpoints(vec![]).await;
        client.configuration_done().await?;
        tessera_dap::finish_launch(pending, Duration::from_millis(1500)).await?;
        match client.wait_stopped(DEBUG_LAUNCH_TIMEOUT).await {
            Ok(stop) => {
                let thread_id = stop.thread_id.unwrap_or(1);
                let info = debug_stop_info(&client, &stop, thread_id).await;
                let frame_id = info.pointer("/frame/id").and_then(|v| v.as_i64()).unwrap_or(0);
                let frames = info.get("frames").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                let locals = info.get("locals").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                Ok((breakpoints, bp_paths, Launched::Stopped { stopped: info, thread_id, frame_id, frames, locals }))
            }
            Err(e) if debug_is_exit_error(&e) => {
                let exited = json!({"detail": e, "code": client.exit_code()});
                Ok((breakpoints, bp_paths, Launched::Exited { exited }))
            }
            Err(e) => Err(e),
        }
    }
    .await;

    match run {
        Ok((breakpoints, bp_paths, Launched::Stopped { stopped, thread_id, frame_id, frames, locals })) => {
            let program_display = crate::app::display_path(&program_path);
            let watch = reg.watch.clone();
            let watch_results = eval_watch(&client, &watch, frame_id).await;
            reg.sessions.push(DebugSession {
                id: id.clone(),
                client,
                adapter: adapter_id,
                program: program_display,
                breakpoints,
                thread_id,
                frame_id,
                last_stopped: stopped,
                frames,
                locals,
                state: "stopped",
                exited: None,
                bp_paths,
            });
            reg.active = Some(id);
            reg.next_id += 1;
            reg.watch_results = watch_results;
            Ok(state_json(reg))
        }
        Ok((breakpoints, bp_paths, Launched::Exited { exited })) => {
            let program_display = crate::app::display_path(&program_path);
            reg.sessions.push(DebugSession {
                id: id.clone(),
                client,
                adapter: adapter_id,
                program: program_display,
                breakpoints,
                thread_id: 1,
                frame_id: 0,
                last_stopped: Value::Null,
                frames: Vec::new(),
                locals: Vec::new(),
                state: "exited",
                exited: Some(exited),
                bp_paths,
            });
            reg.active = Some(id);
            reg.next_id += 1;
            Ok(state_json(reg))
        }
        Err(e) => {
            client.disconnect(true).await;
            Err(e)
        }
    }
}

async fn action_impl(
    reg: &mut DebugRegistry,
    target_session: Option<&str>,
    action: &str,
    expression: Option<&str>,
    frame_id: Option<i64>,
    thread_id: Option<i64>,
    timeout_ms: Option<u64>,
) -> Result<Value, String> {
    let action = action.trim();
    if action == "status" {
        return Ok(state_json(reg));
    }
    if action == "select" {
        let id = target_session.ok_or_else(|| "session_id is required".to_string())?;
        if reg.index_of(id).is_none() {
            return Err(format!("unknown debug session `{id}`"));
        }
        reg.active = Some(id.to_string());
        return Ok(state_json(reg));
    }
    if action == "terminate" {
        let target = match target_session {
            Some(id) => Some(id.to_string()),
            None => reg.active.clone(),
        };
        let Some(id) = target else {
            return Err("no active debug session".into());
        };
        let Some(idx) = reg.index_of(&id) else {
            return Err(format!("unknown debug session `{id}`"));
        };
        let removed = reg.sessions.remove(idx);
        removed.client.disconnect(true).await;
        if reg.active.as_deref() == Some(id.as_str()) {
            reg.active = reg.sessions.last().map(|s| s.id.clone());
        }
        return Ok(state_json(reg));
    }

    let target_id = match target_session {
        Some(id) => id.to_string(),
        None => reg.active.clone().ok_or_else(|| "no active debug session".to_string())?,
    };
    let idx = reg
        .index_of(&target_id)
        .ok_or_else(|| format!("unknown debug session `{target_id}`"))?;
    let watch = reg.watch.clone();
    let base: Result<Value, String> = {
        let sess = &mut reg.sessions[idx];
        match action {
            "threads" => match sess.client.threads().await {
                Ok(threads) => {
                    let list: Vec<Value> = threads
                        .iter()
                        .map(|t| {
                            json!({
                                "id": t.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                                "name": t.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                            })
                        })
                        .collect();
                    Ok(json!({"threads": list}))
                }
                Err(e) => Err(e),
            },
            "stack" => {
                if sess.state != "stopped" {
                    Err(format!(
                        "cannot read the call stack while the debuggee is {}; pause or stop it first",
                        sess.state
                    ))
                } else {
                    let tid = thread_id.unwrap_or(sess.thread_id);
                    match sess.client.stack_trace(tid).await {
                        Ok(stack) => {
                            let frames: Vec<Value> = stack.iter().map(debug_frame_json).collect();
                            sess.frames = frames.clone();
                            Ok(json!({"frames": frames, "thread_id": tid}))
                        }
                        Err(e) => Err(e),
                    }
                }
            }
            "locals" => {
                if sess.state != "stopped" {
                    Err(format!(
                        "cannot read variables while the debuggee is {}; pause or stop it first",
                        sess.state
                    ))
                } else {
                    let fid = frame_id.unwrap_or(sess.frame_id);
                    if fid <= 0 {
                        Err("no stack frame selected".into())
                    } else {
                        match debug_locals(&sess.client, fid).await {
                            Ok(locals) => {
                                sess.locals = locals.clone();
                                Ok(json!({"locals": locals, "frame_id": fid}))
                            }
                            Err(e) => Err(e),
                        }
                    }
                }
            }
            "eval" => {
                let expr = expression.unwrap_or("").trim().to_string();
                if expr.is_empty() {
                    Err("expression is required".into())
                } else {
                    let fid = match frame_id {
                        Some(f) if f > 0 => Some(f),
                        _ if sess.state == "stopped" && sess.frame_id > 0 => Some(sess.frame_id),
                        _ => None,
                    };
                    // Adapter evaluation errors are returned inline (Ok + `error`) so the
                    // panel can show them next to the expression instead of as a toast.
                    match sess.client.evaluate(&expr, fid, Some("repl")).await {
                        Ok(result) => Ok(json!({"expression": expr, "result": result})),
                        Err(e) => Ok(json!({"expression": expr, "error": e})),
                    }
                }
            }
            "continue" | "next" | "step_in" | "step_out" | "pause" => {
                if sess.state == "exited" {
                    Err("the debuggee has exited; launch the program again".into())
                } else if action == "pause" {
                    if sess.state != "running" {
                        Err("cannot pause: the program is already stopped".into())
                    } else {
                        let tid = thread_id.unwrap_or(sess.thread_id);
                        match sess.client.pause(tid).await {
                            Err(e) => Err(e),
                            Ok(()) => {
                                let wait = Duration::from_millis(timeout_ms.unwrap_or(DEBUG_ACTION_TIMEOUT_MS).clamp(100, 120_000));
                                match sess.client.wait_stopped(wait).await {
                                    Ok(stop) => {
                                        let st_tid = stop.thread_id.unwrap_or(tid);
                                        let info = debug_stop_info(&sess.client, &stop, st_tid).await;
                                        let fid = info.pointer("/frame/id").and_then(|v| v.as_i64()).unwrap_or(0);
                                        sess.frames = info.get("frames").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                                        sess.locals = info.get("locals").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                                        sess.state = "stopped";
                                        sess.thread_id = st_tid;
                                        sess.frame_id = fid;
                                        sess.last_stopped = info.clone();
                                        sess.exited = None;
                                        Ok(json!({"running": true, "state": "stopped", "stopped": info}))
                                    }
                                    Err(e) if debug_is_exit_error(&e) => {
                                        let exited = json!({"detail": e, "code": sess.client.exit_code()});
                                        sess.state = "exited";
                                        sess.last_stopped = Value::Null;
                                        sess.frames.clear();
                                        sess.locals.clear();
                                        sess.exited = Some(exited.clone());
                                        Ok(json!({"running": false, "state": "exited", "exited": exited}))
                                    }
                                    Err(e) if e.starts_with("timed out after") => {
                                        sess.state = "running";
                                        sess.last_stopped = Value::Null;
                                        sess.frames.clear();
                                        sess.locals.clear();
                                        Ok(json!({"running": true, "state": "running", "note": e}))
                                    }
                                    Err(e) => Err(e),
                                }
                            }
                        }
                    }
                } else if sess.state != "stopped" {
                    Err(format!("cannot {action}: the program is running"))
                } else {
                    let tid = thread_id.unwrap_or(sess.thread_id);
                    let sent = match action {
                        "continue" => sess.client.continue_(tid).await,
                        "next" => sess.client.next(tid).await,
                        "step_in" => sess.client.step_in(tid).await,
                        "step_out" => sess.client.step_out(tid).await,
                        _ => unreachable!(),
                    };
                    match sent {
                        Err(e) => Err(e),
                        Ok(()) => {
                            let wait = Duration::from_millis(timeout_ms.unwrap_or(DEBUG_ACTION_TIMEOUT_MS).clamp(100, 120_000));
                            match sess.client.wait_stopped(wait).await {
                                Ok(stop) => {
                                    let st_tid = stop.thread_id.unwrap_or(tid);
                                    let info = debug_stop_info(&sess.client, &stop, st_tid).await;
                                    let fid = info.pointer("/frame/id").and_then(|v| v.as_i64()).unwrap_or(0);
                                    sess.frames = info.get("frames").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                                    sess.locals = info.get("locals").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                                    sess.state = "stopped";
                                    sess.thread_id = st_tid;
                                    sess.frame_id = fid;
                                    sess.last_stopped = info.clone();
                                    sess.exited = None;
                                    Ok(json!({"running": true, "state": "stopped", "stopped": info}))
                                }
                                Err(e) if debug_is_exit_error(&e) => {
                                    let exited = json!({"detail": e, "code": sess.client.exit_code()});
                                    sess.state = "exited";
                                    sess.last_stopped = Value::Null;
                                    sess.frames.clear();
                                    sess.locals.clear();
                                    sess.exited = Some(exited.clone());
                                    Ok(json!({"running": false, "state": "exited", "exited": exited}))
                                }
                                Err(e) if e.starts_with("timed out after") => {
                                    sess.state = "running";
                                    sess.last_stopped = Value::Null;
                                    sess.frames.clear();
                                    sess.locals.clear();
                                    Ok(json!({"running": true, "state": "running", "note": e}))
                                }
                                Err(e) => Err(e),
                            }
                        }
                    }
                }
            }
            other => Err(format!(
                "unknown debug action `{other}` (expected continue|next|step_in|step_out|pause|stack|locals|eval|threads|terminate|status|select)"
            )),
        }
    };
    let out = base?;
    if action == "eval" {
        reg.last_eval = out.clone();
    }
    if action == "threads" {
        reg.threads = out.get("threads").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    }
    if matches!(action, "continue" | "next" | "step_in" | "step_out" | "pause") {
        let (stopped, fid) = {
            let s = &reg.sessions[idx];
            (s.state == "stopped", s.frame_id)
        };
        if stopped {
            reg.watch_results = eval_watch(&reg.sessions[idx].client, &watch, fid).await;
        } else {
            reg.watch_results = Vec::new();
        }
    }
    Ok(state_json(reg))
}

async fn set_breakpoints_impl(
    reg: &mut DebugRegistry,
    root: &Path,
    target_session: Option<&str>,
    bps: &[(String, u32, Option<String>)],
) -> Result<Value, String> {
    let target = match target_session {
        Some(id) => id.to_string(),
        None => reg.active.clone().ok_or_else(|| "no active debug session".to_string())?,
    };
    let idx = reg
        .index_of(&target)
        .ok_or_else(|| format!("unknown debug session `{target}`"))?;
    {
        let sess = &mut reg.sessions[idx];
        debug_apply_breakpoints(sess, root, bps).await?;
    }
    Ok(state_json(reg))
}

// ------------------------------------------------------------------ bridge

enum DebugRequest {
    Launch { root: PathBuf, params: DebugLaunchParams },
    Action { action: String, expression: Option<String>, frame_id: Option<i64>, thread_id: Option<i64>, session_id: Option<String> },
    SetBreakpoints { root: PathBuf, session_id: Option<String>, bps: Breakpoints },
    SetWatch { exprs: Vec<String> },
}

/// Last snapshot published by the debug worker thread.
#[derive(Clone)]
pub struct DebugSnapshot {
    /// Full state JSON (idle shape when no session exists).
    pub state: Value,
    /// Error from the most recent request (cleared on the next success).
    pub error: Option<String>,
    /// Incremented after every completed request.
    pub seq: u64,
    /// True while a request is in flight (launch/continue can take seconds).
    pub busy: bool,
}

impl Default for DebugSnapshot {
    fn default() -> Self {
        Self { state: idle_state(), error: None, seq: 0, busy: false }
    }
}

/// Handle to the debug worker thread (cheap to clone: channel sender + shared snapshot).
#[derive(Clone)]
pub struct DebugBridge {
    tx: UnboundedSender<DebugRequest>,
    pub snapshot: Arc<Mutex<DebugSnapshot>>,
}

impl DebugBridge {
    /// Spawn the worker thread that owns the tokio runtime and debug sessions.
    pub fn spawn() -> Self {
        let (tx, mut rx) = unbounded_channel::<DebugRequest>();
        let snapshot = Arc::new(Mutex::new(DebugSnapshot::default()));
        let snap = snapshot.clone();
        let spawned = std::thread::Builder::new().name("tessera-dap".into()).spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    let mut s = snap.lock().unwrap();
                    s.error = Some(format!("debug runtime failed to start: {e}"));
                    s.seq += 1;
                    return;
                }
            };
            rt.block_on(async move {
                let mut reg = DebugRegistry::default();
                while let Some(req) = rx.recv().await {
                    {
                        let mut s = snap.lock().unwrap();
                        s.busy = true;
                    }
                    let res: Result<Value, String> = match req {
                        DebugRequest::Launch { root, params } => launch_impl(&mut reg, &root, params).await,
                        DebugRequest::Action { action, expression, frame_id, thread_id, session_id } => {
                            action_impl(&mut reg, session_id.as_deref(), &action, expression.as_deref(), frame_id, thread_id, None).await
                        }
                        DebugRequest::SetBreakpoints { root, session_id, bps } => {
                            set_breakpoints_impl(&mut reg, &root, session_id.as_deref(), &bps).await
                        }
                        DebugRequest::SetWatch { exprs } => {
                            reg.watch = exprs;
                            Ok(state_json(&reg))
                        }
                    };
                    let mut s = snap.lock().unwrap();
                    s.seq += 1;
                    s.busy = false;
                    match res {
                        Ok(v) => {
                            s.state = v;
                            s.error = None;
                        }
                        Err(e) => {
                            s.error = Some(e);
                            s.state = state_json(&reg);
                        }
                    }
                }
            });
        });
        if spawned.is_err() {
            let mut s = snapshot.lock().unwrap();
            s.error = Some("failed to spawn debug worker thread".into());
            s.seq += 1;
        }
        Self { tx, snapshot }
    }

    pub fn launch(&self, root: PathBuf, params: DebugLaunchParams) {
        let _ = self.tx.send(DebugRequest::Launch { root, params });
    }

    pub fn action(&self, action: &str, expression: Option<String>, frame_id: Option<i64>, thread_id: Option<i64>, session_id: Option<String>) {
        let _ = self.tx.send(DebugRequest::Action { action: action.to_string(), expression, frame_id, thread_id, session_id });
    }

    pub fn set_breakpoints(&self, root: PathBuf, session_id: Option<String>, bps: Breakpoints) {
        let _ = self.tx.send(DebugRequest::SetBreakpoints { root, session_id, bps });
    }

    pub fn set_watch(&self, exprs: Vec<String>) {
        let _ = self.tx.send(DebugRequest::SetWatch { exprs });
    }
}

/// Parse a whitespace-separated program argument string (used by the Debug
/// panel's Args field). Single/double quotes group words; no shell expansion.
pub fn split_args(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    for ch in input.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    has = true;
                } else if ch.is_whitespace() {
                    if has || !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        has = false;
                    }
                } else {
                    cur.push(ch);
                }
            }
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_state_shape() {
        let reg = DebugRegistry::default();
        let v = state_json(&reg);
        assert_eq!(v["state"], "idle");
        assert_eq!(v["running"], false);
        assert!(v["sessions"].as_array().unwrap().is_empty());
        assert!(v["watch_results"].as_array().unwrap().is_empty());
    }

    #[test]
    fn splits_program_args() {
        assert_eq!(split_args("a b  c"), vec!["a", "b", "c"]);
        assert_eq!(split_args("--name \"hello world\" 'x y'"), vec!["--name", "hello world", "x y"]);
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn breakpoint_items_carry_condition() {
        let bps = vec![("a.py".to_string(), 3u32, Some(" x > 1 ".to_string())), ("a.py".to_string(), 5, None)];
        let items = debug_breakpoint_items(&bps);
        assert_eq!(items[0]["condition"], "x > 1");
        assert!(items[1].get("condition").is_none());
        assert_eq!(items[0]["verified"], false);
    }
    fn wait_seq(bridge: &DebugBridge, after: u64, timeout: Duration) -> DebugSnapshot {
        let start = std::time::Instant::now();
        loop {
            {
                let s = bridge.snapshot.lock().unwrap();
                if s.seq > after && !s.busy {
                    return s.clone();
                }
            }
            if start.elapsed() > timeout {
                let s = bridge.snapshot.lock().unwrap();
                panic!("debug request timed out: state={} err={:?}", s.state, s.error);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    #[test]
    fn worker_drives_fake_adapter_end_to_end() {
        let Some(fake) = tessera_dap::fake_adapter_exe() else {
            eprintln!("skipping: tessera-fake-dap binary not built");
            return;
        };
        let dir = std::env::temp_dir().join(format!("tessera_native_dbg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("prog.py"), "print('hi')\n").unwrap();
        let bridge = DebugBridge::spawn();
        bridge.set_watch(vec!["x+1".into()]);
        let snap = wait_seq(&bridge, 0, Duration::from_secs(5));
        assert_eq!(snap.state["watch"][0], "x+1");

        let seq0 = snap.seq;
        bridge.launch(
            dir.clone(),
            DebugLaunchParams {
                program: "prog.py".into(),
                args: vec![],
                cwd: None,
                adapter: Some(fake.to_string_lossy().to_string()),
                breakpoints: vec![("prog.py".into(), 12, None)],
                stop_on_entry: false,
            },
        );
        let snap = wait_seq(&bridge, seq0, Duration::from_secs(30));
        assert!(snap.error.is_none(), "launch error: {:?}", snap.error);
        assert_eq!(snap.state["state"], "stopped", "{}", snap.state);
        assert_eq!(snap.state["stopped"]["frame"]["line"], 12);
        assert_eq!(snap.state["frames"][0]["name"], "main");
        assert!(snap.state["locals"].as_array().unwrap().iter().any(|v| v["name"] == "x" && v["value"].as_str().unwrap_or("").contains("42")), "{}", snap.state["locals"]);
        // Watch expression was evaluated at the stop.
        let wr = snap.state["watch_results"].as_array().unwrap();
        assert_eq!(wr[0]["expression"], "x+1");
        assert!(wr[0]["result"].as_str().unwrap_or("").contains("43"), "{:?}", wr[0]);

        // evaluate in the selected frame
        let seq0 = snap.seq;
        bridge.action("eval", Some("x+1".into()), None, None, None);
        let snap = wait_seq(&bridge, seq0, Duration::from_secs(20));
        assert!(snap.error.is_none(), "{:?}", snap.error);
        assert_eq!(snap.state["eval"]["expression"], "x+1");
        assert!(snap.state["eval"]["result"].as_str().unwrap_or("").contains("43"), "{}", snap.state["eval"]);

        // step over → line 13
        let seq0 = snap.seq;
        bridge.action("next", None, None, None, None);
        let snap = wait_seq(&bridge, seq0, Duration::from_secs(20));
        assert!(snap.error.is_none(), "{:?}", snap.error);
        assert_eq!(snap.state["stopped"]["frame"]["line"], 13, "{}", snap.state["stopped"]);

        // live breakpoint sync with a condition
        let seq0 = snap.seq;
        bridge.set_breakpoints(dir.clone(), None, vec![("prog.py".into(), 20, Some("x > 0".into()))]);
        let snap = wait_seq(&bridge, seq0, Duration::from_secs(20));
        assert!(snap.error.is_none(), "{:?}", snap.error);
        assert_eq!(snap.state["breakpoints"]["total"], 1);
        assert_eq!(snap.state["breakpoints"]["items"][0]["condition"], "x > 0");

        // terminate → back to idle
        let seq0 = snap.seq;
        bridge.action("terminate", None, None, None, None);
        let snap = wait_seq(&bridge, seq0, Duration::from_secs(20));
        assert_eq!(snap.state["state"], "idle");
        let _ = std::fs::remove_dir_all(&dir);
    }

}
