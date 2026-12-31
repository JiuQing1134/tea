//! Embedded JavaScript engine for `run_code` programs (Boa, pure Rust).
//!
//! Architecture: `boa_engine::Context` is `!Send` (it holds `Rc` state), so
//! each program runs on a dedicated OS thread with its own current-thread
//! tokio runtime. The engine never touches the filesystem, network or child
//! processes: every tool call goes back to the host as a [`SubcallRequest`]
//! over an unbounded channel, and the host resolves it with a
//! [`SubcallReply`]. The host (kernel) owns policy, approvals, taint and
//! concurrency control; this module owns only program execution and limits.
//!
//! The program body is wrapped in an async IIFE `(async () => { ... })()`,
//! which gives it top-level `await` and `return`; Boa's job queue (`SimpleJobExecutor`)
//! polls the async host-binding promises until the IIFE settles.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use boa_engine::{
    builtins::promise::PromiseState,
    job::{JobExecutor, SimpleJobExecutor},
    js_string,
    object::{builtins::JsPromise, ObjectInitializer},
    property::Attribute,
    Context, JsArgs, JsError, JsNativeError, JsResult, JsString, JsValue, NativeFunction, Source,
};
use serde_json::Value as JsonValue;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::sdk::PtcLimits;

/// A tool call raised by a program binding (`tools.<name>(args)`).
pub struct SubcallRequest {
    /// 1-based attempt number within this program (every attempt counts,
    /// including rejected or denied ones).
    pub seq: usize,
    pub tool: String,
    pub args: JsonValue,
    /// Channel the host uses to settle the binding's promise.
    pub reply: oneshot::Sender<SubcallReply>,
}

/// Host reply for one subcall. On success `value` is the tool's text result
/// (the same text the tool would return to the model); on failure `error` is
/// a human-readable message surfaced to the program as `ToolCallError`.
#[derive(Debug, Clone)]
pub struct SubcallReply {
    pub ok: bool,
    pub value: String,
    pub error: String,
}

impl SubcallReply {
    pub fn ok(value: impl Into<String>) -> Self {
        Self { ok: true, value: value.into(), error: String::new() }
    }
    pub fn err(error: impl Into<String>) -> Self {
        Self { ok: false, value: String::new(), error: error.into() }
    }
}

/// Shared, bounded program output buffer (`inspect` / `console.*` lines).
#[derive(Debug, Default)]
pub struct OutputBuffer {
    text: String,
    truncated: bool,
    limit: usize,
}

impl OutputBuffer {
    pub fn new(limit: usize) -> Self {
        Self { text: String::new(), truncated: false, limit }
    }

    fn push_line(&mut self, line: &str) {
        if self.truncated {
            return;
        }
        let mut addition = String::with_capacity(line.len() + 1);
        addition.push_str(line);
        addition.push('\n');
        let current = self.text.chars().count();
        let remaining = self.limit.saturating_sub(current);
        if remaining == 0 {
            self.truncated = true;
            return;
        }
        let add_chars = addition.chars().count();
        if add_chars > remaining {
            self.text.extend(addition.chars().take(remaining));
            self.truncated = true;
        } else {
            self.text.push_str(&addition);
        }
    }

    /// Snapshot of the captured text (trimmed of the trailing newline) and
    /// whether anything was dropped after the cap.
    pub fn snapshot(&self) -> (String, bool) {
        (self.text.trim_end_matches('\n').to_string(), self.truncated)
    }
}

/// Final outcome of one program.
#[derive(Debug, Clone, Default)]
pub struct PtcOutcome {
    pub ok: bool,
    pub output: String,
    pub output_truncated: bool,
    pub error: Option<String>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub limit_exceeded: bool,
    /// Number of subcall attempts the program made.
    pub subcalls: usize,
    pub duration_ms: u64,
}

impl PtcOutcome {
    pub fn error_text(&self) -> String {
        self.error.clone().unwrap_or_else(|| "program failed".to_string())
    }
}

/// Handle to a running program on its own engine thread.
pub struct ProgramHandle {
    /// Resolves once the engine settles (fulfilled, rejected, timeout or cancel).
    pub outcome: oneshot::Receiver<PtcOutcome>,
    /// Shared output buffer (readable even after the caller stops waiting).
    pub output: Arc<Mutex<OutputBuffer>>,
    /// Cancel the program (also wakes the job loop; the engine stops settling jobs).
    pub cancel: CancellationToken,
}

struct EngineState {
    limit_exceeded: AtomicBool,
    calls_attempted: AtomicUsize,
}

#[derive(Clone)]
struct HostBridge {
    req_tx: mpsc::UnboundedSender<SubcallRequest>,
    tool_names: Arc<Vec<String>>,
    output: Arc<Mutex<OutputBuffer>>,
    state: Arc<EngineState>,
    max_subcalls: usize,
}

const BOOTSTRAP_JS: &str = r#"
class ToolCallError extends Error {
  constructor(toolName, message) {
    super(message);
    this.name = "ToolCallError";
    this.toolName = toolName;
  }
}
function __ptc_fmt(v) {
  if (typeof v === "string") return v;
  if (typeof v === "undefined") return "undefined";
  if (v === null) return "null";
  if (v instanceof Error) {
    var head = (v.name || "Error") + ": " + (v.message || "");
    if (v.toolName) head += " (tool: " + v.toolName + ")";
    return head;
  }
  try {
    var s = JSON.stringify(v, null, 2);
    return s === undefined ? String(v) : s;
  } catch (e) {
    return String(v);
  }
}
function __ptc_join(values) {
  return values.map(__ptc_fmt).join(" ");
}
function inspect(...values) { __ptc_log(__ptc_join(values)); }
var console = {
  log: (...a) => __ptc_log(__ptc_join(a)),
  info: (...a) => __ptc_log(__ptc_join(a)),
  warn: (...a) => __ptc_log(__ptc_join(a)),
  error: (...a) => __ptc_log(__ptc_join(a)),
  debug: (...a) => __ptc_log(__ptc_join(a)),
};
"#;

/// Compile a program body and start it on its own engine thread.
///
/// `calls_tx` is the sending half of the host-side subcall channel; the caller
/// keeps the receiving half and answers every [`SubcallRequest`].
pub fn spawn_program(compiled_js: String, tool_names: Vec<String>, limits: PtcLimits, calls_tx: mpsc::UnboundedSender<SubcallRequest>) -> ProgramHandle {
    let limits = limits.normalized();
    let output = Arc::new(Mutex::new(OutputBuffer::new(limits.max_output_chars)));
    let state = Arc::new(EngineState { limit_exceeded: AtomicBool::new(false), calls_attempted: AtomicUsize::new(0) });
    let cancel = CancellationToken::new();
    let (done_tx, done_rx) = oneshot::channel();

    let thread_output = Arc::clone(&output);
    let thread_state = Arc::clone(&state);
    let thread_cancel = cancel.clone();
    let max_subcalls = limits.max_subcalls;
    let timeout_ms = limits.timeout_ms;
    let loop_limit = limits.loop_iteration_limit;

    let spawned = std::thread::Builder::new().name("tea-ptc-engine".to_string()).spawn(move || {
        let bridge = HostBridge {
            req_tx: calls_tx,
            tool_names: Arc::new(tool_names),
            output: Arc::clone(&thread_output),
            state: Arc::clone(&thread_state),
            max_subcalls,
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_engine(compiled_js, bridge, loop_limit, timeout_ms, thread_cancel)))
            .unwrap_or_else(|payload| {
                let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "non-string panic payload".to_string()
                };
                PtcOutcome { ok: false, error: Some(format!("engine thread panicked: {msg}")), ..Default::default() }
            });
        let _ = done_tx.send(outcome);
    });

    if let Err(e) = spawned {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(PtcOutcome { ok: false, error: Some(format!("failed to spawn engine thread: {e}")), ..Default::default() });
        return ProgramHandle { outcome: rx, output, cancel };
    }

    ProgramHandle { outcome: done_rx, output, cancel }
}

fn outcome_from(bridge: &HostBridge, started: Instant, ok: bool, error: Option<String>, timed_out: bool, cancelled: bool) -> PtcOutcome {
    let (text, truncated) = bridge.output.lock().unwrap_or_else(|e| e.into_inner()).snapshot();
    PtcOutcome {
        ok,
        output: text,
        output_truncated: truncated,
        error,
        timed_out,
        cancelled,
        limit_exceeded: bridge.state.limit_exceeded.load(Ordering::SeqCst),
        subcalls: bridge.state.calls_attempted.load(Ordering::SeqCst),
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

fn run_engine(js: String, bridge: HostBridge, loop_limit: u64, timeout_ms: u64, cancel: CancellationToken) -> PtcOutcome {
    let started = Instant::now();

    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_time().build() else {
        return outcome_from(&bridge, started, false, Some("failed to build engine runtime".to_string()), false, false);
    };

    rt.block_on(async move {
        let make = |ok: bool, error: Option<String>, timed_out: bool, cancelled: bool| -> PtcOutcome {
            outcome_from(&bridge, started, ok, error, timed_out, cancelled)
        };
        let mut context = Context::default();
        context.runtime_limits_mut().set_loop_iteration_limit(loop_limit);
        if let Err(e) = install_host(&mut context, bridge.clone()) {
            return make(false, Some(format!("failed to install host bindings: {e}")), false, false);
        }
        if cancel.is_cancelled() {
            return make(false, Some("program was cancelled".to_string()), false, true);
        }

        // Evaluate the bootstrap + the program.
        let evaluated = context.eval(Source::from_bytes(&js));
        let value = match evaluated {
            Ok(v) => v,
            Err(err) => {
                let msg = format_eval_error(&err);
                return make(false, Some(msg), false, false);
            }
        };

        // The wrapped program returns a promise; plain non-promise values are
        // accepted too (e.g. a constant expression).
        let promise = value.as_object().and_then(|obj| JsPromise::from_object(obj).ok());
        let Some(promise) = promise else {
            return finish_fulfilled(&mut context, &value, &bridge, &make);
        };

        let Some(executor) = context.downcast_job_executor::<SimpleJobExecutor>() else {
            return make(false, Some("unexpected Boa job executor".to_string()), false, false);
        };

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Stop {
            Done,
            JobsFailed,
            TimedOut,
            Cancelled,
        }
        let settle = {
            let ctx_cell = RefCell::new(&mut context);
            let run = executor.run_jobs_async(&ctx_cell);
            tokio::pin!(run);
            let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
            tokio::pin!(deadline);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Stop::Cancelled,
                _ = &mut deadline => Stop::TimedOut,
                r = &mut run => if r.is_ok() { Stop::Done } else { Stop::JobsFailed },
            }
        };

        match settle {
            Stop::TimedOut => {
                cancel.cancel();
                make(false, Some(format!("program timed out after {timeout_ms} ms")), true, false)
            }
            Stop::Cancelled => {
                cancel.cancel();
                make(false, Some("program was cancelled".to_string()), false, true)
            }
            Stop::JobsFailed => {
                // The job queue aborted on an engine error (e.g. runtime limit).
                // The promise may have rejected with the same diagnostic; prefer
                // the rejection message when available.
                if let PromiseState::Rejected(reason) = promise.state() {
                    make(false, Some(format_rejection(&reason, &mut context)), false, false)
                } else {
                    make(false, Some("engine job loop failed (runtime limit or internal error)".to_string()), false, false)
                }
            }
            Stop::Done => match promise.state() {
                PromiseState::Pending => {
                    make(false, Some("program did not settle: promise is still pending after the job queue drained".to_string()), false, false)
                }
                PromiseState::Rejected(reason) => {
                    let msg = format_rejection(&reason, &mut context);
                    make(false, Some(msg), false, false)
                }
                PromiseState::Fulfilled(v) => finish_fulfilled(&mut context, &v, &bridge, &make),
            },
        }
    })
}

fn finish_fulfilled(context: &mut Context, value: &JsValue, bridge: &HostBridge, make: &impl Fn(bool, Option<String>, bool, bool) -> PtcOutcome) -> PtcOutcome {
    // `undefined` (no explicit return) adds nothing; any other completion
    // value is appended to the captured output.
    if !value.is_undefined() {
        let rendered = format_value(value, context);
        if !rendered.is_empty() {
            bridge.output.lock().unwrap_or_else(|e| e.into_inner()).push_line(&rendered);
        }
    }
    if bridge.state.limit_exceeded.load(Ordering::SeqCst) {
        return make(false, Some(limit_message(bridge.max_subcalls)), false, false);
    }
    make(true, None, false, false)
}

fn limit_message(max: usize) -> String {
    format!(
        "run_code exceeded its limit of {max} tool calls; the next call was not dispatched. The program may contain an infinite loop — check loop termination or split the work into smaller run_code calls."
    )
}

fn format_eval_error(err: &JsError) -> String {
    if err.as_engine().is_some() {
        format!("engine error: {err}")
    } else {
        format!("{err}")
    }
}

fn format_rejection(reason: &JsValue, context: &mut Context) -> String {
    if let Some(obj) = reason.as_object() {
        let get_str = |obj: &boa_engine::object::JsObject, key: &str, ctx: &mut Context| -> Option<String> {
            obj.get(js_string!(key), ctx).ok().filter(|v| !v.is_null_or_undefined()).and_then(|v| v.to_string(ctx).ok()).map(|s| s.to_std_string_escaped())
        };
        let name = get_str(&obj, "name", context);
        let message = get_str(&obj, "message", context);
        let tool = get_str(&obj, "toolName", context);
        match (name, message) {
            (Some(name), Some(message)) if !message.is_empty() => {
                if let Some(tool) = tool {
                    return format!("{name}: {message} (tool: {tool})");
                }
                return format!("{name}: {message}");
            }
            (_, Some(message)) if !message.is_empty() => return message,
            _ => {}
        }
    }
    if let Ok(s) = reason.to_string(context) {
        s.to_std_string_escaped()
    } else {
        format!("<unprintable rejection of type {}>", reason.type_of())
    }
}

fn format_value(value: &JsValue, context: &mut Context) -> String {
    if let Some(s) = value.as_string() {
        return s.to_std_string_escaped();
    }
    match value.to_json(context) {
        Ok(Some(json)) => match &json {
            JsonValue::String(s) => s.clone(),
            other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
        },
        Ok(None) => String::new(),
        Err(_) => value.to_string(context).map(|s| s.to_std_string_escaped()).unwrap_or_default(),
    }
}

fn install_host(context: &mut Context, bridge: HostBridge) -> JsResult<()> {
    let bootstrap = context.eval(Source::from_bytes(BOOTSTRAP_JS))?;
    let _ = bootstrap;
    context.register_global_builtin_callable(js_string!("__ptc_log"), 1, NativeFunction::from_fn_ptr(ptc_log))?;

    let names = bridge.tool_names.clone();
    let mut init = ObjectInitializer::new(context);
    // `tools.<name>` for every allowed tool. Each function is a fresh
    // `from_copy_closure_with_captures` whose only capture is the tool index
    // (a `usize`, safely GC-traced as an empty trace); the host bridge lives in
    // the context's host-defined data.
    for (idx, name) in names.iter().enumerate() {
        let f = NativeFunction::from_copy_closure_with_captures(tool_binding, idx);
        init.function(f, JsString::from(name.as_str()), 1);
    }
    let tools = init.build();
    context.register_global_property(js_string!("tools"), tools, Attribute::all())?;
    context.insert_data(bridge);
    Ok(())
}

fn ptc_log(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let text = args.get_or_undefined(0).as_string().map(|s| s.to_std_string_escaped()).unwrap_or_default();
    if let Some(bridge) = context.get_data::<HostBridge>().cloned() {
        bridge.output.lock().unwrap_or_else(|e| e.into_inner()).push_line(&text);
    }
    Ok(JsValue::undefined())
}

fn tool_call_error_value(ctx: &RefCell<&mut Context>, tool: &str, message: &str) -> JsValue {
    let mut c = ctx.borrow_mut();
    let global = c.global_object().clone();
    let proto = global
        .get(js_string!("ToolCallError"), &mut c)
        .ok()
        .and_then(|ctor| ctor.as_object().and_then(|f| f.get(js_string!("prototype"), &mut c).ok()))
        .and_then(|p| p.as_object());
    let mut init = ObjectInitializer::new(&mut c);
    init.property(js_string!("name"), JsValue::from(js_string!("ToolCallError")), Attribute::all())
        .property(js_string!("message"), JsValue::from(JsString::from(message)), Attribute::all())
        .property(js_string!("toolName"), JsValue::from(JsString::from(tool)), Attribute::all());
    let obj = init.build();
    if let Some(proto) = proto {
        obj.set_prototype(Some(proto));
    }
    obj.into()
}

/// JavaScript has only IEEE-754 doubles, so a numeric value computed at runtime (or stored
/// in an array) reaches the host as a JSON float (`20.0`) even when it is mathematically an
/// integer. Tool argument schemas use integer types (`usize`/`u64`/`i64`, e.g.
/// `plugin_market.limit`, `read.limit`); serde_json rejects `20.0` for those. Convert
/// integral floats within the JS safe-integer range back to JSON integers recursively,
/// leaving fractional numbers and huge magnitudes as floats.
fn normalize_js_numbers(value: JsonValue) -> JsonValue {
    const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
    match value {
        JsonValue::Number(n) => {
            if n.is_f64() {
                if let Some(f) = n.as_f64() {
                    if f.is_finite() && f.fract() == 0.0 && f.abs() <= MAX_SAFE_INTEGER {
                        return if f >= 0.0 { JsonValue::from(f as u64) } else { JsonValue::from(f as i64) };
                    }
                }
            }
            JsonValue::Number(n)
        }
        JsonValue::Array(items) => JsonValue::Array(items.into_iter().map(normalize_js_numbers).collect()),
        JsonValue::Object(map) => JsonValue::Object(map.into_iter().map(|(k, v)| (k, normalize_js_numbers(v))).collect()),
        other => other,
    }
}

fn tool_binding(_this: &JsValue, args: &[JsValue], idx: &usize, context: &mut Context) -> JsResult<JsValue> {
    let Some(bridge) = context.get_data::<HostBridge>().cloned() else {
        return Err(JsNativeError::error().with_message("PTC host bridge is not installed").into());
    };
    let Some(tool_name) = bridge.tool_names.get(*idx).cloned() else {
        return Err(JsNativeError::error().with_message("PTC binding index out of range").into());
    };

    let arg = args.get_or_undefined(0);
    let json_args: JsonValue = if arg.is_undefined() || arg.is_null() {
        serde_json::json!({})
    } else if arg.is_object() {
        match arg.to_json(context) {
            Ok(Some(v)) => normalize_js_numbers(v),
            Ok(None) => serde_json::json!({}),
            Err(e) => {
                return Err(JsNativeError::typ().with_message(format!("tools.{tool_name}: arguments must be JSON-serializable ({e})")).into());
            }
        }
    } else {
        return Err(JsNativeError::typ().with_message(format!("tools.{tool_name} expects a single object argument")).into());
    };

    let seq = bridge.state.calls_attempted.fetch_add(1, Ordering::SeqCst) + 1;
    if seq > bridge.max_subcalls {
        bridge.state.limit_exceeded.store(true, Ordering::SeqCst);
        let message = format!("run_code exceeded its limit of {} tool calls; call {seq} was not dispatched", bridge.max_subcalls);
        let err_value = tool_call_error_value(&RefCell::new(context), &tool_name, &message);
        return Ok(JsPromise::reject(JsError::from_opaque(err_value), context)?.into());
    }

    let (reply_tx, reply_rx) = oneshot::channel();
    if bridge.req_tx.send(SubcallRequest { seq, tool: tool_name.clone(), args: json_args, reply: reply_tx }).is_err() {
        let message = "host is no longer accepting tool calls";
        let err_value = tool_call_error_value(&RefCell::new(context), &tool_name, message);
        return Ok(JsPromise::reject(JsError::from_opaque(err_value), context)?.into());
    }

    let promise = JsPromise::from_async_fn(
        async move |ctx: &RefCell<&mut Context>| -> JsResult<JsValue> {
            match reply_rx.await {
                Ok(reply) if reply.ok => Ok(JsValue::from(JsString::from(reply.value))),
                Ok(reply) => {
                    let message = if reply.error.is_empty() { "tool call failed".to_string() } else { reply.error };
                    let err_value = tool_call_error_value(ctx, &tool_name, &message);
                    Err(JsError::from_opaque(err_value))
                }
                Err(_) => {
                    let err_value = tool_call_error_value(ctx, &tool_name, "tool call was cancelled before the host replied");
                    Err(JsError::from_opaque(err_value))
                }
            }
        },
        context,
    );
    Ok(promise.into())
}
