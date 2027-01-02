//! Runner-level property tests, part 3: mid-stream retry, cancellation,
//! token-meter persistence, transient-error retry schedule and hook
//! environment restriction (BUG-041, BUG-042, BUG-049, BUG-100, BUG-034).

mod common;

use common::*;
use futures_util::StreamExt;
use proptest::prelude::*;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tea_core::hooks::{CommandHookRunner, HookEvent, HookRunner, HookSpec};
use tea_core::kernel::{DeltaHook, RunConfig, RunOutcome, Runner};
use tea_llm::provider::{EventStream, LlmError, ModelRequest, Provider, StreamEvent};
use tea_protocol::{EventLog, FinishReason, Usage};
use tea_tools::tool::{ToolCtx, ToolRegistry};
use tokio_util::sync::CancellationToken;

fn retry_cfg() -> ProptestConfig {
    ProptestConfig { cases: 4, max_shrink_iters: 256, max_shrink_time: 1_500, failure_persistence: None, ..ProptestConfig::default() }
}

fn cancel_cfg() -> ProptestConfig {
    ProptestConfig { cases: 6, max_shrink_iters: 256, max_shrink_time: 1_500, failure_persistence: None, ..ProptestConfig::default() }
}

// ---------------------------------------------------------------------------
// BUG-041 (kernel half): cancel during streaming keeps partial text, emits no
// error, and is reported as cancelled
// ---------------------------------------------------------------------------

struct DeltasThenPendingProvider {
    deltas: Mutex<VecDeque<String>>,
    calls: AtomicUsize,
}

impl DeltasThenPendingProvider {
    fn new(deltas: Vec<String>) -> Self {
        Self { deltas: Mutex::new(deltas.into()), calls: AtomicUsize::new(0) }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Provider for DeltasThenPendingProvider {
    async fn stream(&self, _req: ModelRequest, _cancel: CancellationToken) -> Result<EventStream, LlmError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let first: Vec<Result<StreamEvent, LlmError>> = self.deltas.lock().unwrap().drain(..).map(|d| Ok(StreamEvent::text(d))).collect();
        Ok(Box::pin(futures_util::stream::iter(first).chain(futures_util::stream::pending())))
    }
}

proptest! {
    #![proptest_config(cancel_cfg())]

    /// BUG-041: cancelling after any number of streamed deltas ends the turn as
    /// `Cancelled` promptly (even though the provider stream stays pending), emits
    /// zero error events, keeps the durable partial assistant message equal to a
    /// token prefix of the streamed deltas (at least the observed ones), and uses
    /// the cancelled outcome with no retry.
    #[test]
    fn prop_bug_041_cancel_mid_stream_keeps_partial_text(
        words in prop::collection::vec("[a-z]{1,5}", 1..=3),
        cancel_pick in any::<prop::sample::Index>(),
    ) {
        let deltas: Vec<String> = words.iter().enumerate().map(|(i, w)| format!("d{i}{w} ")).collect();
        let full: String = deltas.concat();
        let cancel_at = 1 + cancel_pick.index(deltas.len());
        let dir = TempDir::new("cancel");
        let log = Arc::new(Mutex::new(EventLog::new("ses_cancel")));
        let dir_path = dir.path().to_path_buf();
        let log_task = log.clone();
        let deltas_task = deltas.clone();
        let outcome: Result<usize, TestCaseError> = block_on(async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            let hook: DeltaHook = Arc::new(move |_step, kind, delta| {
                if kind == "text" {
                    let _ = tx.send(delta.to_string());
                }
            });
            let provider = Arc::new(DeltasThenPendingProvider::new(deltas_task));
            let ctx = ToolCtx::new(dir_path.clone(), dir_path.join("artifacts"));
            let runner = Arc::new(Runner::new(provider.clone(), Arc::new(ToolRegistry::new()), log_task, ctx).with_delta_hook(hook));
            let cancel = CancellationToken::new();
            let r2 = runner.clone();
            let c2 = cancel.clone();
            let handle = tokio::spawn(async move {
                let mut cfg = RunConfig::new("mock");
                cfg.verify_gate = false;
                r2.run_turn("write it", &cfg, c2).await
            });
            for _ in 0..cancel_at {
                match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
                    Ok(Some(_)) => {}
                    Ok(None) => return Err(TestCaseError::fail("delta channel closed before cancel")),
                    Err(_) => return Err(TestCaseError::fail("timed out waiting for a streamed delta")),
                }
            }
            cancel.cancel();
            let out = match tokio::time::timeout(Duration::from_secs(5), handle).await {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => return Err(TestCaseError::fail(format!("runner task panicked: {e:?}"))),
                Err(_) => return Err(TestCaseError::fail("cancel did not end the turn promptly")),
            };
            prop_assert!(matches!(out, RunOutcome::Cancelled), "outcome {:?}", out);
            Ok(provider.calls())
        });
        let calls = outcome?;
        prop_assert_eq!(calls, 1, "a cancelled turn is never retried");
        let events = log.lock().unwrap().events().to_vec();
        prop_assert_eq!(count_kind(&events, "error"), 0, "cancelled turn must not emit an error event");
        prop_assert_eq!(count_kind(&events, "model/retry"), 0, "cancelled turn must not retry");
        let ended = events.iter().rev().find(|e| e.kind == "turn/ended").expect("turn/ended");
        prop_assert_eq!(ended.data["outcome"].as_str(), Some("cancelled"));
        let partial = ended.data["text"].as_str().unwrap_or("").to_string();
        prop_assert!(full.starts_with(&partial), "partial text {:?} must be a prefix of {:?}", partial, full);
        let token_prefix = (cancel_at..=deltas.len()).any(|j| partial == deltas[..j].concat());
        prop_assert!(token_prefix, "partial text {:?} must cover at least {} whole deltas of {:?}", partial, cancel_at, deltas);
        let partial_msgs: Vec<_> = events.iter().filter(|e| e.kind == "message/assistant" && e.data["partial"] == true).collect();
        if partial.is_empty() {
            prop_assert!(partial_msgs.is_empty());
        } else {
            prop_assert_eq!(partial_msgs.len(), 1, "exactly one durable partial assistant message");
            prop_assert_eq!(partial_msgs[0].data["stop_reason"].as_str(), Some("cancelled"));
            prop_assert_eq!(partial_msgs[0].data["blocks"][0]["text"].as_str(), Some(partial.as_str()));
        }
        let history = tea_session::derive_messages(&events);
        if !partial.is_empty() {
            prop_assert_eq!(history.last().map(|m| m.text()), Some(partial.clone()));
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-042 (+ BUG-100): mid-stream errors — retryable ones retry twice with
// 250/500 ms backoff while discarding partial text; non-retryable ones fail
// immediately
// ---------------------------------------------------------------------------

fn retry_error(kind: usize, msg: String) -> LlmError {
    match kind {
        0 => LlmError::RateLimit(msg),
        1 => LlmError::Server(msg),
        2 => LlmError::Timeout(msg),
        3 => LlmError::Auth(msg),
        4 => LlmError::BadRequest(msg),
        _ => LlmError::Refusal(msg),
    }
}

proptest! {
    #![proptest_config(retry_cfg())]

    /// BUG-042: a retryable transport error after k deltas is retried (max 2);
    /// a recovered turn finishes with exactly one durable assistant message
    /// equal to the successful attempt's text (no stale partials in the log,
    /// one empty stream-reset boundary per discarded attempt, discarded_chars
    /// matching the partial length). Two failures followed by a third failure
    /// end as an Error after 3 calls; non-retryable mid-stream errors never
    /// retry.
    #[test]
    fn prop_bug_042_mid_stream_retry_state_machine(
        kind in 0usize..=5,
        k in 0usize..=2usize,
        exhaust in any::<bool>(),
        tag in "[a-z]{1,6}",
    ) {
        let dir = TempDir::new("midstream");
        let retryable = kind <= 2;
        let mut script: Vec<Vec<Result<StreamEvent, LlmError>>> = Vec::new();
        if retryable {
            let failing = if exhaust { 3 } else { k };
            for i in 0..failing {
                script.push(vec![Ok(StreamEvent::text(format!("stale{i} "))), Err(retry_error(kind, format!("{tag}-{i} reset")))]);
            }
            if !exhaust {
                script.push(vec![Ok(StreamEvent::text("final answer")), Ok(StreamEvent::finish(FinishReason::Stop))]);
            }
        } else {
            script.push(vec![Ok(StreamEvent::text("partial ")), Err(retry_error(kind, format!("{tag} hard")))]);
        }
        let provider = Arc::new(ScriptedProvider::new(script));
        let (r, log) = runner_with(provider.clone(), dir.path(), "ses_retry", ToolRegistry::new());
        let cfg = cfg_no_verify();
        let out = block_on(r.run_turn("hi", &cfg, CancellationToken::new()));
        let events = log.lock().unwrap().events().to_vec();
        let retries: Vec<_> = events.iter().filter(|e| e.kind == "model/retry").collect();
        if !retryable {
            prop_assert!(matches!(out, RunOutcome::Error { .. }), "outcome {:?}", out);
            prop_assert_eq!(provider.calls(), 1, "non-retryable mid-stream error must not retry");
            prop_assert!(retries.is_empty(), "no retry event for non-retryable error");
            let errors: Vec<_> = events.iter().filter(|e| e.kind == "error").collect();
            prop_assert_eq!(errors.len(), 1);
            prop_assert_eq!(errors[0].data["scope"].as_str(), Some("model_stream"));
            prop_assert!(events.iter().any(|e| e.kind == "turn/ended" && e.data["outcome"] == "error"));
            let durable: Vec<_> = events
                .iter()
                .filter(|e| e.kind == "message/assistant")
                .filter(|e| !e.data["blocks"].as_array().map(|b| b.is_empty()).unwrap_or(true))
                .collect();
            prop_assert!(durable.is_empty(), "hard stream failure must not persist a partial assistant message");
        } else if exhaust {
            prop_assert!(matches!(out, RunOutcome::Error { .. }), "outcome {:?}", out);
            prop_assert_eq!(provider.calls(), 3, "initial attempt plus two retries");
            prop_assert_eq!(retries.len(), 2);
            let delays: Vec<u64> = retries.iter().map(|e| e.data["delay_ms"].as_u64().unwrap()).collect();
            prop_assert_eq!(&delays, &vec![250u64, 500]);
            let attempts: Vec<u64> = retries.iter().map(|e| e.data["attempt"].as_u64().unwrap()).collect();
            prop_assert_eq!(&attempts, &vec![1u64, 2]);
            prop_assert!(retries.iter().all(|e| e.data["mid_stream"] == true));
            let errors: Vec<_> = events.iter().filter(|e| e.kind == "error").collect();
            prop_assert_eq!(errors.len(), 1);
            prop_assert_eq!(errors[0].data["scope"].as_str(), Some("model_stream"));
            prop_assert!(events.iter().any(|e| e.kind == "turn/ended" && e.data["outcome"] == "error"));
        } else {
            prop_assert!(matches!(&out, RunOutcome::Finished { text } if text == "final answer"), "outcome {:?}", out);
            prop_assert_eq!(provider.calls(), k + 1);
            prop_assert_eq!(retries.len(), k);
            let delays: Vec<u64> = retries.iter().map(|e| e.data["delay_ms"].as_u64().unwrap()).collect();
            prop_assert_eq!(delays, [250u64, 500][..k].to_vec());
            let attempts: Vec<u64> = retries.iter().map(|e| e.data["attempt"].as_u64().unwrap()).collect();
            prop_assert_eq!(attempts, (1..=k as u64).collect::<Vec<_>>());
            for (i, ev) in retries.iter().enumerate() {
                prop_assert_eq!(&ev.data["mid_stream"], &serde_json::json!(true));
                prop_assert_eq!(ev.data["discarded_chars"].as_u64(), Some(format!("stale{i} ").chars().count() as u64));
            }
            prop_assert_eq!(count_kind(&events, "error"), 0, "a recovered stream must not log an error");
            let durable: Vec<_> = events
                .iter()
                .filter(|e| e.kind == "message/assistant")
                .filter(|e| !e.data["blocks"].as_array().map(|b| b.is_empty()).unwrap_or(true))
                .collect();
            prop_assert_eq!(durable.len(), 1, "exactly one durable assistant message: {:?}", durable);
            prop_assert_eq!(durable[0].data["blocks"][0]["text"].as_str(), Some("final answer"));
            let resets: Vec<_> = events.iter().filter(|e| e.kind == "message/assistant" && e.data["blocks"] == serde_json::json!([])).collect();
            prop_assert_eq!(resets.len(), k, "one stream-reset boundary per discarded partial");
            prop_assert!(resets.iter().all(|e| e.data["reason"].as_str() == Some("stream_retry")));
            let joined = serde_json::to_string(&events).unwrap();
            prop_assert!(!joined.contains("stale0"), "discarded partial text must not land in the event log");
            let history = tea_session::derive_messages(&events);
            prop_assert_eq!(history.last().map(|m| m.text()), Some("final answer".to_string()));
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-049 (kernel half): token-meter calibration persists across turns on the
// same Runner and resets on a fresh Runner
// ---------------------------------------------------------------------------

fn usage_turn(n: u64) -> Vec<Result<StreamEvent, LlmError>> {
    vec![
        Ok(StreamEvent::text("ok")),
        Ok(StreamEvent::Usage { usage: Usage { input_tokens: n, output_tokens: 1, cache_read_tokens: 0, cache_creation_tokens: 0 } }),
        Ok(StreamEvent::finish(FinishReason::Stop)),
    ]
}

proptest! {
    #![proptest_config(cancel_cfg())]

    /// BUG-049: after a turn reporting far more prompt tokens than estimated,
    /// the Runner keeps the learned calibration for the next turn (whose
    /// `context/usage.estimated.total` is scaled up beyond the uncalibrated
    /// estimate), while a fresh Runner starts at correction 1.0.
    #[test]
    fn prop_bug_049_token_meter_calibration_persists_across_turns(n in 20_000u64..100_000) {
        let dir = TempDir::new("meter");
        let provider = Arc::new(ScriptedProvider::new(vec![usage_turn(n), usage_turn(n)]));
        let (r, log) = runner_with(provider, dir.path(), "ses_meter", ToolRegistry::new());
        let cfg = cfg_no_verify();
        prop_assert_eq!(r.token_meter_correction(), 1.0, "fresh Runner starts uncalibrated");
        let out1 = block_on(r.run_turn("hello", &cfg, CancellationToken::new()));
        prop_assert!(matches!(out1, RunOutcome::Finished { .. }), "outcome {:?}", out1);
        let c1 = r.token_meter_correction();
        prop_assert!(c1 > 1.0 && c1.is_finite(), "calibration must rise after large reported usage: {}", c1);
        let total1 = {
            let events = log.lock().unwrap().events().to_vec();
            events.iter().find(|e| e.kind == "context/usage").expect("turn1 usage event").data["estimated"]["total"].as_u64().unwrap()
        };
        // Fresh Runner resets the meter.
        let fresh_provider = Arc::new(ScriptedProvider::new(vec![usage_turn(n)]));
        let fresh_log = Arc::new(Mutex::new(EventLog::new("ses_meter_fresh")));
        let fresh_ctx = ToolCtx::new(dir.path(), dir.path().join("artifacts"));
        let fresh = Runner::new(fresh_provider, Arc::new(ToolRegistry::new()), fresh_log, fresh_ctx);
        prop_assert_eq!(fresh.token_meter_correction(), 1.0, "a new Runner must start from a clean meter");
        // Second turn on the same Runner starts from the persisted calibration.
        let out2 = block_on(r.run_turn("hello again", &cfg, CancellationToken::new()));
        prop_assert!(matches!(out2, RunOutcome::Finished { .. }), "outcome {:?}", out2);
        let events = log.lock().unwrap().events().to_vec();
        let usage_events: Vec<_> = events.iter().filter(|e| e.kind == "context/usage").collect();
        prop_assert_eq!(usage_events.len(), 2);
        let total2 = usage_events[1].data["estimated"]["total"].as_u64().unwrap();
        prop_assert!(total2 > total1, "second turn estimate must use the persisted calibration: {} vs {}", total1, total2);
        let c2 = r.token_meter_correction();
        prop_assert!(c2.is_finite() && (0.25..=4.0).contains(&c2), "correction stays bounded: {}", c2);
    }
}

// ---------------------------------------------------------------------------
// BUG-034: hook subprocesses run with the restricted baseline environment plus
// only the documented TEA_* variables (never the full parent environment)
// ---------------------------------------------------------------------------

fn parse_env_keys(text: &str) -> HashSet<String> {
    text.lines().filter_map(|line| line.split_once('=')).map(|(k, _)| k.trim().to_ascii_lowercase()).filter(|k| !k.is_empty()).collect()
}

async fn dump_env_keys(cmd: &mut tokio::process::Command) -> HashSet<String> {
    let out = cmd.output().await.expect("run env dump command");
    parse_env_keys(&String::from_utf8_lossy(&out.stdout))
}

#[tokio::test]
async fn prop_bug_034_hook_subprocess_env_is_restricted() {
    // Baseline: exactly what `apply_restricted_env` allows for a shell command.
    let mut base_cmd = if cfg!(windows) {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/C", "set"]);
        c
    } else {
        // Hooks run through `sh -c`; use the same shell for the baseline so variables the
        // shell itself exports (e.g. `PWD` on Linux) are not mistaken for leaks.
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", "env"]);
        c
    };
    tea_tools::shell::apply_restricted_env(&mut base_cmd);
    let baseline = dump_env_keys(&mut base_cmd).await;

    let tmp = TempDir::new("hook_env");
    let dump_cmd = if cfg!(windows) { "set > env.txt" } else { "env > env.txt" };
    let runner = CommandHookRunner {
        hooks: vec![HookSpec { event: "pre_tool".into(), command: dump_cmd.into(), timeout_ms: Some(5000), matcher: None }],
        workspace: tmp.path().to_path_buf(),
    };
    let outcomes = runner.run(&HookEvent::PreTool { call_id: "c1".into(), tool: "read".into(), args: serde_json::json!({"path": "a.txt"}) }).await;
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].error.is_none(), "hook failed to run: {:?}", outcomes[0]);
    assert!(!outcomes[0].timed_out);
    // `set`/`env` output may contain non-UTF-8 (OEM code page) values on Windows;
    // only the ASCII variable names matter here.
    let dumped_bytes = std::fs::read(tmp.path().join("env.txt")).expect("hook wrote env dump");
    let dumped = String::from_utf8_lossy(&dumped_bytes).into_owned();
    let keys = parse_env_keys(&dumped);
    assert!(!keys.is_empty(), "env dump was empty / unparsable: {:?}", dumped);

    // The last one is only set on Windows: programs come from PATH, not from the workspace.
    let tea_keys = ["tea_hook_event", "tea_call_id", "tea_tool_name", "tea_tool_args", "nodefaultcurrentdirectoryinexepath"];
    for key in &keys {
        assert!(
            baseline.contains(key) || tea_keys.contains(&key.as_str()),
            "hook environment leaked non-allowlisted variable `{key}` (baseline had {} keys)",
            baseline.len()
        );
    }
    // Every parent variable outside the allowlist is absent from the hook env.
    for (key, _) in std::env::vars() {
        let lower = key.to_ascii_lowercase();
        if !baseline.contains(&lower) && !tea_keys.contains(&lower.as_str()) {
            assert!(!keys.contains(&lower), "hook inherited non-allowlisted parent variable `{key}`");
        }
    }
    // The documented per-event variables are present and correct.
    for expected in ["TEA_HOOK_EVENT=pre_tool", "TEA_CALL_ID=c1", "TEA_TOOL_NAME=read", "TEA_TOOL_ARGS="] {
        assert!(dumped.contains(expected), "hook env missing `{expected}`: {:?}", dumped);
    }
}
