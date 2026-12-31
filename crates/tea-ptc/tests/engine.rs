use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tea_ptc::{compile_program, spawn_program, PtcLimits, SubcallReply, SubcallRequest};
use tokio::sync::mpsc;

async fn run_program(js_src: &str, tools: &[&str], limits: PtcLimits, handler: impl Fn(SubcallRequest) + Send + 'static) -> tea_ptc::PtcOutcome {
    let js = compile_program(js_src).expect("compile program");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = spawn_program(js, tools.iter().map(|s| s.to_string()).collect(), limits, tx);
    let responder = tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            handler(req);
        }
    });
    let outcome = handle.outcome.await.expect("engine outcome");
    responder.abort();
    outcome
}

#[tokio::test]
async fn program_prints_inspects_and_returns_value() {
    let out = run_program(
        r#"
inspect("hello", { a: 1 });
console.log("second", 2);
return { done: true };
"#,
        &[],
        PtcLimits::default(),
        |_req| {},
    )
    .await;
    assert!(out.ok, "{out:?}");
    assert!(out.output.contains("hello"), "{}", out.output);
    assert!(out.output.contains("\"a\": 1"), "{}", out.output);
    assert!(out.output.contains("second 2"), "{}", out.output);
    assert!(out.output.contains("\"done\": true"), "{}", out.output);
    assert!(!out.timed_out && !out.cancelled && !out.limit_exceeded);
    assert_eq!(out.subcalls, 0);
}

#[tokio::test]
async fn typescript_annotations_are_stripped_and_bindings_work() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_in = calls.clone();
    let out = run_program(
        r#"
interface Note { path: string; text: string }
const want: string = "a.txt";
const raw: string = await tools.read({ path: want });
const note: Note = { path: want, text: raw } as Note;
inspect(note.path, "=>", note.text.length);
return note.text.toUpperCase() as string;
"#,
        &["read"],
        PtcLimits::default(),
        move |req| {
            calls_in.fetch_add(1, Ordering::SeqCst);
            assert_eq!(req.tool, "read");
            assert_eq!(req.args, serde_json::json!({"path": "a.txt"}));
            let _ = req.reply.send(SubcallReply::ok("hello"));
        },
    )
    .await;
    assert!(out.ok, "{out:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(out.output.contains("a.txt => 5"), "{}", out.output);
    assert!(out.output.contains("HELLO"), "{}", out.output);
    assert_eq!(out.subcalls, 1);
}

#[tokio::test]
async fn promise_all_overlaps_host_calls() {
    let js = compile_program(
        r#"
const t0 = Date.now();
const values = await Promise.all([tools.delay({ ms: 90 }), tools.delay({ ms: 90 }), tools.delay({ ms: 90 })]);
console.log(values.join(","));
"#,
    )
    .expect("compile");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = spawn_program(js, vec!["delay".into()], PtcLimits::default(), tx);
    let started = Instant::now();
    let responder = tokio::spawn(async move {
        let mut tasks = Vec::new();
        while let Some(req) = rx.recv().await {
            let ms = req.args.get("ms").and_then(|v| v.as_u64()).unwrap_or(0);
            tasks.push(tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                let _ = req.reply.send(SubcallReply::ok("slept"));
            }));
        }
        for t in tasks {
            let _ = t.await;
        }
    });
    let out = handle.outcome.await.expect("outcome");
    let elapsed = started.elapsed();
    responder.abort();
    assert!(out.ok, "{out:?}");
    assert!(out.output.contains("slept,slept,slept"), "{}", out.output);
    assert!(elapsed < Duration::from_millis(400), "Promise.all must overlap host calls, took {elapsed:?}");
    assert!(elapsed >= Duration::from_millis(80), "host delay must actually be awaited, took {elapsed:?}");
}

#[tokio::test]
async fn failed_tool_call_rejects_with_tool_call_error_and_is_catchable() {
    let out = run_program(
        r#"
let handled = false;
try {
  await tools.write({ path: "x.txt", content: "hi" });
} catch (e) {
  handled = true;
  inspect(e.name, e.toolName, e.message);
}
inspect("handled", handled);
return "continued";
"#,
        &["write"],
        PtcLimits::default(),
        |req| {
            let _ = req.reply.send(SubcallReply::err("permission denied by policy"));
        },
    )
    .await;
    assert!(out.ok, "{out:?}");
    assert!(out.output.contains("ToolCallError write permission denied by policy"), "{}", out.output);
    assert!(out.output.contains("handled true"), "{}", out.output);
    assert!(out.output.contains("continued"), "{}", out.output);
}

#[tokio::test]
async fn uncaught_error_reports_name_and_message() {
    let out = run_program(
        r#"
await tools.ping({});
"#,
        &["ping"],
        PtcLimits::default(),
        |req| {
            let _ = req.reply.send(SubcallReply::err("bridge exploded"));
        },
    )
    .await;
    assert!(!out.ok, "{out:?}");
    let err = out.error.unwrap_or_default();
    assert!(err.contains("ToolCallError"), "{err}");
    assert!(err.contains("bridge exploded"), "{err}");
}

#[tokio::test]
async fn exceeding_max_subcalls_fails_the_program() {
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_in = seen.clone();
    let limits = PtcLimits { max_subcalls: 2, ..PtcLimits::default() };
    let out = run_program(
        r#"
for (let i = 0; i < 5; i++) {
  try { await tools.ping({ i }); } catch (e) { inspect("caught", i); }
}
return "done";
"#,
        &["ping"],
        limits,
        move |req| {
            seen_in.fetch_add(1, Ordering::SeqCst);
            let _ = req.reply.send(SubcallReply::ok("pong"));
        },
    )
    .await;
    assert!(seen.load(Ordering::SeqCst) <= 2, "host must not receive calls beyond the limit: {}", seen.load(Ordering::SeqCst));
    assert!(!out.ok, "limit exhaustion must fail the program even when caught: {out:?}");
    assert!(out.limit_exceeded, "{out:?}");
    let err = out.error.unwrap_or_default();
    assert!(err.contains("exceeded its limit of 2 tool calls"), "{err}");
}

#[tokio::test]
async fn runaway_sync_loop_is_stopped_by_loop_limit() {
    let limits = PtcLimits { loop_iteration_limit: 100_000, timeout_ms: 10_000, ..PtcLimits::default() };
    let started = Instant::now();
    let out = run_program("while (true) {}", &[], limits, |_| {}).await;
    assert!(!out.ok, "{out:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "loop limit must stop the VM promptly, took {:?}", started.elapsed());
    let err = out.error.as_deref().unwrap_or_default().to_lowercase();
    assert!(err.contains("loop") || err.contains("limit"), "unexpected error: {err}");
    assert!(!out.timed_out, "a sync loop is caught by the VM loop limit, not the wall clock: {out:?}");
}

#[tokio::test]
async fn timeout_stops_an_awaiting_program() {
    let limits = PtcLimits { timeout_ms: 1_000, ..PtcLimits::default() };
    let started = Instant::now();
    let js = compile_program("inspect('waiting'); await tools.hang({}); return 'late';").expect("compile");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = spawn_program(js, vec!["hang".into()], limits.clone(), tx);
    // Keep the request (and its reply sender) alive without replying.
    let keeper = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Some(req) = rx.recv().await {
            held.push(req);
        }
    });
    let out = handle.outcome.await.expect("outcome");
    keeper.abort();
    assert!(!out.ok, "{out:?}");
    assert!(out.timed_out, "{out:?}");
    assert!(out.error.as_deref().unwrap_or_default().contains("timed out"), "{out:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let (partial, _) = handle.output.lock().unwrap().snapshot();
    assert!(partial.contains("waiting"), "partial output survives the timeout: {partial}");
}

#[tokio::test]
async fn cancel_token_stops_the_program() {
    let js = compile_program("await tools.hang({}); return 'late';").expect("compile");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = spawn_program(js, vec!["hang".into()], PtcLimits::default(), tx);
    let cancel = handle.cancel.clone();
    let keeper = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Some(req) = rx.recv().await {
            held.push(req);
        }
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    cancel.cancel();
    let out = handle.outcome.await.expect("outcome");
    keeper.abort();
    assert!(!out.ok, "{out:?}");
    assert!(out.cancelled, "{out:?}");
}

#[tokio::test]
async fn non_identifier_tool_names_are_callable_via_brackets() {
    let out = run_program(r#"const r = await tools["mcp.srv/tool"]({ q: "x" }); return r;"#, &["mcp.srv/tool", "plain"], PtcLimits::default(), |req| {
        assert_eq!(req.tool, "mcp.srv/tool");
        assert_eq!(req.args, serde_json::json!({"q": "x"}));
        let _ = req.reply.send(SubcallReply::ok("quoted-ok"));
    })
    .await;
    assert!(out.ok, "{out:?}");
    assert_eq!(out.output, "quoted-ok");
}

#[tokio::test]
async fn invalid_argument_shape_is_rejected_without_a_host_call() {
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_in = seen.clone();
    let out = run_program(
        r#"
try {
  await tools.read("not-an-object");
} catch (e) {
  inspect(e.message);
}
"#,
        &["read"],
        PtcLimits::default(),
        move |req| {
            seen_in.fetch_add(1, Ordering::SeqCst);
            let _ = req.reply.send(SubcallReply::ok("unexpected"));
        },
    )
    .await;
    assert!(out.ok, "{out:?}");
    assert_eq!(seen.load(Ordering::SeqCst), 0, "invalid arguments must not reach the host");
    assert!(out.output.contains("expects a single object argument"), "{}", out.output);
}

#[tokio::test]
async fn output_is_capped_and_truncation_is_reported() {
    let limits = PtcLimits { max_output_chars: 256, ..PtcLimits::default() };
    let out = run_program(r#"console.log("x".repeat(1000)); return "tail";"#, &[], limits, |_| {}).await;
    assert!(out.ok, "{out:?}");
    assert!(out.output_truncated, "{out:?}");
    assert_eq!(out.output.chars().count(), 256, "output must stop at the cap: {}", out.output.chars().count());
}

#[tokio::test]
async fn program_without_output_or_return_succeeds_with_empty_output() {
    let out = run_program("const x = 1 + 1;", &[], PtcLimits::default(), |_| {}).await;
    assert!(out.ok, "{out:?}");
    assert_eq!(out.output, "");
    assert!(!out.output_truncated);
}

#[tokio::test]
async fn integral_js_numbers_reach_tools_as_json_integers() {
    use std::sync::Mutex;
    let seen: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let seen_in = seen.clone();
    let out = run_program(
        r#"
const r = await tools.demo({ limit: 20, ratio: 1.5, neg: -3, nested: { n: 7 }, arr: [1, 2.5] });
return r;
"#,
        &["demo"],
        PtcLimits::default(),
        move |req| {
            *seen_in.lock().unwrap() = Some(req.args.clone());
            let _ = req.reply.send(SubcallReply::ok("ok"));
        },
    )
    .await;
    assert!(out.ok, "{out:?}");
    let args = seen.lock().unwrap().clone().expect("tool called");
    assert_eq!(args, serde_json::json!({"limit": 20, "ratio": 1.5, "neg": -3, "nested": {"n": 7}, "arr": [1, 2.5]}), "args: {args:?}");
    assert!(args["limit"].is_u64() || args["limit"].is_i64(), "integral number must not be a float: {args:?}");
    assert!(args["nested"]["n"].is_u64() || args["nested"]["n"].is_i64(), "nested integral number must not be a float: {args:?}");
    assert!(args["ratio"].is_f64(), "non-integral numbers stay floats: {args:?}");
}
