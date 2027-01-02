//! Model-call tracing: append every Tea model call to `<session dir>/trace.jsonl`.
//!
//! Every call — main conversation, planner, verifier, compaction/summarizer,
//! subagent — is recorded with no size cap or truncation: the user's original
//! input, the exact request sent to the model (model + params, system prompt,
//! full message list, tool schemas), the model's thinking + signature, answer
//! text, tool calls, finish reason and token usage.
//!
//! Tracing is enabled by default. `TEA_TRACE=0` (or `off` / `false`) disables
//! recording; [`trace_enabled`] reports the effective state. Trace I/O errors
//! are never fatal to a turn: callers ignore or log the `Err`.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use tea_llm::provider::ModelRequest;
use tea_llm::Reply;
use tea_protocol::{Block, EventLog, FinishReason, Role, Usage};

pub use tea_trace::{CallRole, TraceSource};

/// Where one session's trace file lives: its directory and session id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceTarget {
    /// Session directory (the directory holding the session's `events.jsonl`);
    /// the trace file is `<dir>/trace.jsonl`.
    pub dir: PathBuf,
    /// Session id stamped on every record.
    pub session_id: String,
}

impl TraceTarget {
    pub fn new(dir: impl Into<PathBuf>, session_id: impl Into<String>) -> Self {
        Self { dir: dir.into(), session_id: session_id.into() }
    }

    /// Derive the target from a file-backed event log (session directory =
    /// parent directory of the log file). Returns `None` for in-memory logs.
    pub fn from_event_log(log: &EventLog) -> Option<Self> {
        let path = log.file_path()?;
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty())?;
        Some(Self { dir: dir.to_path_buf(), session_id: log.session_id.clone() })
    }
}

/// Everything the model returned for one call, normalized for recording.
#[derive(Debug, Clone, Default)]
pub struct TraceResponse {
    pub text: String,
    pub reasoning: Option<String>,
    pub reasoning_signature: Option<String>,
    pub tool_calls: Vec<tea_trace::ToolCallView>,
    pub finish_reason: Option<String>,
    pub usage: Option<tea_trace::TraceUsage>,
    pub tool_results: Vec<tea_trace::ToolResultView>,
}

impl From<&Reply> for TraceResponse {
    fn from(reply: &Reply) -> Self {
        Self {
            text: reply.text(),
            reasoning: Some(reply.reasoning()).filter(|reasoning| !reasoning.is_empty()),
            reasoning_signature: reply.signature().map(str::to_string),
            tool_calls: tool_call_views(&reply.calls()),
            finish_reason: reply.finish_reason.map(finish_reason_key),
            usage: reply.usage.as_ref().map(usage_view),
            tool_results: Vec::new(),
        }
    }
}

/// Convert the request the kernel is about to send into the trace model:
/// system text joined with `"\n\n"`, every non-system message kept in wire
/// `Message` JSON shape, tool schemas as JSON, and sampling params.
pub fn request_view(req: &ModelRequest) -> tea_trace::ModelRequest {
    let mut system_parts: Vec<&str> = Vec::new();
    for msg in &req.messages {
        if msg.role != Role::System {
            continue;
        }
        for block in &msg.content {
            if let Block::Text { text } = block {
                system_parts.push(text.as_str());
            }
        }
    }
    let messages = req.messages.iter().filter(|m| m.role != Role::System).map(|m| serde_json::to_value(m).unwrap_or(serde_json::Value::Null)).collect();
    let tools = req.tools.iter().map(|t| serde_json::to_value(t).unwrap_or(serde_json::Value::Null)).collect();
    let params = serde_json::json!({
        "max_output_tokens": req.max_output_tokens,
        "temperature": req.temperature,
        "reasoning_effort": req.reasoning_effort,
    });
    tea_trace::ModelRequest { model: req.model.clone(), system: system_parts.join("\n\n"), messages, tools, params }
}

/// True unless `TEA_TRACE` is `0`, `off` or `false` (case-insensitive,
/// whitespace-trimmed). Defaults to true.
pub fn trace_enabled() -> bool {
    trace_enabled_value(std::env::var("TEA_TRACE").ok().as_deref())
}

fn trace_enabled_value(value: Option<&str>) -> bool {
    match value {
        Some(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"),
        None => true,
    }
}

/// Record one model call: build the [`tea_trace::TraceRecord`] and append it to
/// `<target.dir>/trace.jsonl` with the next `seq`.
///
/// Appends are serialized by a process-wide per-directory mutex so concurrent
/// writers (main loop, subagents, verifier, ...) never race on `seq`.
/// Returns the stored copy with its assigned `seq`. When tracing is disabled
/// via `TEA_TRACE`, the record is built and returned without being appended.
pub fn record_call(
    target: &TraceTarget,
    source: TraceSource,
    role: CallRole,
    role_label: Option<&str>,
    user_input: Option<&str>,
    req: &ModelRequest,
    response: &TraceResponse,
) -> io::Result<tea_trace::TraceRecord> {
    let mut record = tea_trace::TraceRecord {
        seq: 0,
        ts_ms: tea_trace::now_ms(),
        session_id: target.session_id.clone(),
        source,
        role,
        role_label: role_label.map(str::to_string),
        user_input: user_input.map(str::to_string),
        request: Some(request_view(req)),
        response: Some(tea_trace::ModelResponse {
            text: response.text.clone(),
            reasoning: response.reasoning.clone(),
            reasoning_signature: response.reasoning_signature.clone(),
            tool_calls: response.tool_calls.clone(),
            finish_reason: response.finish_reason.clone(),
            usage: response.usage,
        }),
        tool_results: response.tool_results.clone(),
        note: None,
    };
    if !trace_enabled() {
        return Ok(record);
    }
    let dir_lock = directory_lock(&target.dir);
    let _guard = dir_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    tea_trace::append_record_in_place(&target.dir, &mut record)?;
    Ok(record)
}

/// Process-wide per-directory append mutexes.
fn directory_lock(dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = locks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if map.len() > 512 {
        map.retain(|_, weak| weak.strong_count() > 0);
    }
    if let Some(existing) = map.get(dir).and_then(Weak::upgrade) {
        return existing;
    }
    let lock = Arc::new(Mutex::new(()));
    map.insert(dir.to_path_buf(), Arc::downgrade(&lock));
    lock
}

/// Record when a target exists and tracing is enabled; never panics and drops
/// any I/O error (callers treat tracing as best-effort).
pub(crate) fn record_if_enabled(
    target: Option<&TraceTarget>,
    source: TraceSource,
    role: CallRole,
    role_label: Option<&str>,
    user_input: Option<&str>,
    req: &ModelRequest,
    response: &TraceResponse,
) -> Option<tea_trace::TraceRecord> {
    if !trace_enabled() {
        return None;
    }
    let target = target?;
    record_call(target, source, role, role_label, user_input, req, response).ok()
}

pub(crate) fn tool_call_views(calls: &[tea_protocol::ToolCall]) -> Vec<tea_trace::ToolCallView> {
    calls.iter().map(|c| tea_trace::ToolCallView { id: c.id.clone(), name: c.name.clone(), arguments: c.arguments.clone() }).collect()
}

pub(crate) fn usage_view(usage: &Usage) -> tea_trace::TraceUsage {
    tea_trace::TraceUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_write_tokens: usage.cache_creation_tokens,
    }
}

pub(crate) fn finish_reason_key(reason: FinishReason) -> String {
    let key = match reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolCalls => "tool_calls",
        FinishReason::ContentFilter => "content_filter",
        FinishReason::Error => "error",
    };
    key.to_string()
}

#[cfg(test)]
// The test serialization guard intentionally stays locked across awaits so the
// process-global `TEA_TRACE` env-var test never overlaps another trace test.
#[allow(clippy::await_holding_lock)]
mod tests {
    use super::*;
    use crate::kernel::{RunConfig, RunOutcome, Runner};
    use crate::subagent::{SubagentConfig, SubagentTool};
    use crate::verifier::{ProviderVerifier, Verifier};
    use std::ffi::OsString;
    use tea_llm::mock::MockProvider;
    use tea_llm::provider::{ModelRequest, Provider, StreamEvent};
    use tea_protocol::Message;
    use tea_tools::tool::ToolCtx;
    use tokio_util::sync::CancellationToken;

    /// All tests touching recording (and especially `TEA_TRACE`) hold this
    /// guard so the env-mutating test never runs concurrently with another
    /// trace test in this process.
    static TRACE_TEST_GUARD: Mutex<()> = Mutex::new(());

    fn lock_tests() -> std::sync::MutexGuard<'static, ()> {
        TRACE_TEST_GUARD.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_core_trace_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Temp root + a file-backed session event log whose parent directory is
    /// the session trace directory.
    fn session_with_log(name: &str) -> (PathBuf, PathBuf, Arc<Mutex<EventLog>>) {
        let root = temp_dir(name);
        let session_dir = root.join("sessions").join("ses_trace");
        std::fs::create_dir_all(&session_dir).unwrap();
        let log = Arc::new(Mutex::new(EventLog::with_file("ses_trace", session_dir.join("events.jsonl")).unwrap()));
        (root, session_dir, log)
    }

    fn foldable_history() -> Vec<Message> {
        let mut messages = vec![Message::system("sys"), Message::user("fix the build")];
        for i in 0..3 {
            let id = format!("c{i}");
            messages.push(Message::assistant(vec![
                Block::text(format!("step {i}")),
                Block::ToolCall { id: id.clone(), name: "read".into(), arguments: serde_json::json!({"path": format!("src/f{i}.rs")}) },
            ]));
            messages.push(Message::user_blocks(vec![Block::ToolResult {
                call_id: id,
                content: vec![Block::text(format!("contents of f{i}.rs"))],
                is_error: false,
            }]));
        }
        messages.push(Message::assistant(vec![Block::text("done")]));
        messages
    }

    #[test]
    fn target_from_event_log_and_trace_env_parsing() {
        let dir = temp_dir("target");
        let log = EventLog::with_file("ses_a", dir.join("events.jsonl")).unwrap();
        let target = TraceTarget::from_event_log(&log).expect("file log has a trace target");
        assert_eq!(target.dir, dir);
        assert_eq!(target.session_id, "ses_a");
        assert!(TraceTarget::from_event_log(&EventLog::new("ses_mem")).is_none());
        drop(log);
        assert!(trace_enabled_value(None), "default is enabled");
        assert!(trace_enabled_value(Some("1")));
        assert!(trace_enabled_value(Some("true")));
        assert!(!trace_enabled_value(Some("0")));
        assert!(!trace_enabled_value(Some("off")));
        assert!(!trace_enabled_value(Some(" FALSE ")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn main_loop_records_full_requests_and_responses_with_increasing_seq() {
        let _guard = lock_tests();
        let (root, session_dir, log) = session_with_log("main_loop");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("hello.txt"), "hi from file\n").unwrap();
        let script = vec![
            vec![
                StreamEvent::ReasoningDelta { text: "thinking about it".into() },
                StreamEvent::ReasoningSignature { signature: "sig-1".into() },
                StreamEvent::text("answer part"),
                StreamEvent::tool_call_done("c1", "read", serde_json::json!({"path": "hello.txt"})),
                StreamEvent::Usage { usage: Usage { input_tokens: 11, output_tokens: 7, cache_read_tokens: 3, cache_creation_tokens: 2 } },
                StreamEvent::finish(FinishReason::ToolCalls),
            ],
            vec![
                StreamEvent::ReasoningDelta { text: "final thought".into() },
                StreamEvent::ReasoningSignature { signature: "sig-2".into() },
                StreamEvent::text("all done"),
                StreamEvent::Usage { usage: Usage { input_tokens: 20, output_tokens: 5, cache_read_tokens: 4, cache_creation_tokens: 0 } },
                StreamEvent::finish(FinishReason::Stop),
            ],
        ];
        let mock = Arc::new(MockProvider::new(script));
        let provider: Arc<dyn Provider> = mock.clone();
        let registry = Arc::new(tea_tools::default_registry(root.join("artifacts")));
        let ctx = ToolCtx::new(&ws, root.join("artifacts"));
        let runner = Runner::new(provider, registry, log, ctx);
        let mut cfg = RunConfig::new("mock-trace-model");
        cfg.verify_gate = false;
        cfg.max_output_tokens = Some(321);
        cfg.temperature = Some(0.25);
        cfg.reasoning_effort = Some("high".into());
        // Long input proves there is no size cap/truncation on user_input or messages.
        let input = format!("please read hello.txt {}END-MARKER", "data ".repeat(3000));
        let out = runner.run_turn(&input, &cfg, CancellationToken::new()).await;
        assert!(matches!(out, RunOutcome::Finished { ref text } if text == "all done"), "{out:?}");

        let records = tea_trace::read_records(&session_dir).unwrap();
        assert_eq!(records.len(), 2, "one record per model step");
        assert_eq!(records[0].seq, 1);
        assert_eq!(records[1].seq, 2);
        let sent = mock.requests();
        assert_eq!(sent.len(), 2);
        for (i, rec) in records.iter().enumerate() {
            assert_eq!(rec.session_id, "ses_trace");
            assert_eq!(rec.source, TraceSource::Tea);
            assert_eq!(rec.role, CallRole::Main);
            assert!(rec.role_label.is_none());
            assert_eq!(rec.user_input.as_deref(), Some(input.as_str()), "full user input, untruncated");
            assert!(rec.ts_ms > 0);
            assert!(rec.tool_results.is_empty());
            let req = rec.request.as_ref().expect("request recorded");
            assert_eq!(req, &request_view(&sent[i]), "exact request sent must be recorded");
            assert_eq!(req.model, "mock-trace-model");
            assert!(!req.system.is_empty());
            assert!(req.system.contains("You are Tea"), "system prompt recorded: {}", &req.system[..req.system.len().min(120)]);
            assert_eq!(req.params["max_output_tokens"], 321);
            assert_eq!(req.params["temperature"], 0.25);
            assert_eq!(req.params["reasoning_effort"], "high");
            assert!(!req.tools.is_empty(), "tool schemas recorded");
            assert!(req.tools.iter().any(|t| t["name"] == "read"), "read schema expected: {:?}", req.tools);
            assert!(req.messages.iter().all(|m| m["role"] != "system"), "system messages stay out of messages");
            assert_eq!(req.messages.len(), sent[i].messages.iter().filter(|m| m.role != Role::System).count());
            let first = serde_json::to_string(&req.messages[0]).unwrap();
            assert_eq!(req.messages[0]["role"], "user");
            assert!(first.contains("END-MARKER"), "full user message kept in wire shape: {}", first.len());
        }
        let r0 = records[0].response.as_ref().expect("response");
        assert_eq!(r0.text, "answer part");
        assert_eq!(r0.reasoning.as_deref(), Some("thinking about it"));
        assert_eq!(r0.reasoning_signature.as_deref(), Some("sig-1"));
        assert_eq!(r0.tool_calls, vec![tea_trace::ToolCallView { id: "c1".into(), name: "read".into(), arguments: serde_json::json!({"path": "hello.txt"}) }]);
        assert_eq!(r0.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(r0.usage, Some(tea_trace::TraceUsage { input_tokens: 11, output_tokens: 7, cache_read_tokens: 3, cache_write_tokens: 2 }));

        let r1 = records[1].response.as_ref().expect("response");
        assert_eq!(r1.text, "all done");
        assert_eq!(r1.reasoning.as_deref(), Some("final thought"));
        assert_eq!(r1.reasoning_signature.as_deref(), Some("sig-2"));
        assert!(r1.tool_calls.is_empty());
        assert_eq!(r1.finish_reason.as_deref(), Some("stop"));
        assert_eq!(r1.usage, Some(tea_trace::TraceUsage { input_tokens: 20, output_tokens: 5, cache_read_tokens: 4, cache_write_tokens: 0 }));
        // Second step request carries the full prior assistant/tool history.
        let second_req = records[1].request.as_ref().unwrap();
        assert!(second_req.messages.len() > 1, "prior messages included: {:?}", second_req.messages.len());
        assert!(second_req.messages.iter().any(|m| m["role"] == "assistant"), "{:?}", second_req.messages);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn compaction_summarizer_records_compaction_role() {
        let _guard = lock_tests();
        let (root, session_dir, log) = session_with_log("compaction");
        let mock = Arc::new(MockProvider::new(vec![MockProvider::text("LLM narrative: enough words for the summary.")]));
        let provider: Arc<dyn Provider> = mock.clone();
        let registry = Arc::new(tea_tools::default_registry(root.join("artifacts")));
        let runner = Runner::new(provider, registry, log, ToolCtx::new(&root, root.join("artifacts")));
        let mut cfg = RunConfig::new("main-model");
        cfg.compaction_llm = true;
        cfg.role_models.summarizer = Some("summarizer-model".into());
        let messages = foldable_history();
        let folded = runner.compact_messages_with_keep_recent(&messages, "fix the build", &cfg, 4).await;
        assert!(folded.is_some(), "history must fold");

        let records = tea_trace::read_records(&session_dir).unwrap();
        assert_eq!(records.len(), 1, "one summarizer model call");
        let rec = &records[0];
        assert_eq!(rec.role, CallRole::Compaction);
        assert_eq!(rec.source, TraceSource::Tea);
        assert_eq!(rec.session_id, "ses_trace");
        assert_eq!(rec.user_input.as_deref(), Some("fix the build"));
        let req = rec.request.as_ref().unwrap();
        assert_eq!(req, &request_view(&mock.requests()[0]));
        assert_eq!(req.model, "summarizer-model");
        assert!(!req.system.is_empty());
        assert!(req.tools.is_empty());
        assert_eq!(req.params["max_output_tokens"], 2048);
        let resp = rec.response.as_ref().unwrap();
        assert_eq!(resp.text, "LLM narrative: enough words for the summary.");
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn planner_prepass_records_planner_role_then_main() {
        let _guard = lock_tests();
        let (root, session_dir, log) = session_with_log("planner");
        let mock =
            Arc::new(MockProvider::new(vec![MockProvider::text(r#"{"goal":"g","done_criteria":["done"],"steps":["s1"]}"#), MockProvider::text("main answer")]));
        let provider: Arc<dyn Provider> = mock.clone();
        let registry = Arc::new(tea_tools::default_registry(root.join("artifacts")));
        let runner = Runner::new(provider, registry, log, ToolCtx::new(&root, root.join("artifacts")));
        let mut cfg = RunConfig::new("main-model");
        cfg.verify_gate = false;
        cfg.plan_first = true;
        cfg.role_models.planner = Some("planner-model".into());
        let out = runner.run_turn("plan and do the task", &cfg, CancellationToken::new()).await;
        assert!(matches!(out, RunOutcome::Finished { ref text } if text == "main answer"), "{out:?}");

        let records = tea_trace::read_records(&session_dir).unwrap();
        assert_eq!(records.len(), 2, "planner call + main call");
        assert_eq!(records.iter().map(|r| r.role).collect::<Vec<_>>(), vec![CallRole::Planner, CallRole::Main]);
        assert_eq!((records[0].seq, records[1].seq), (1, 2));
        let planner_rec = &records[0];
        assert_eq!(planner_rec.user_input.as_deref(), Some("plan and do the task"));
        let planner_req = planner_rec.request.as_ref().unwrap();
        assert_eq!(planner_req, &request_view(&mock.requests()[0]));
        assert_eq!(planner_req.model, "planner-model");
        assert!(planner_req.system.contains("planner role"));
        assert!(planner_req.messages.iter().any(|m| serde_json::to_string(m).unwrap().contains("plan and do the task")));
        let planner_resp = planner_rec.response.as_ref().unwrap();
        assert_eq!(planner_resp.text, r#"{"goal":"g","done_criteria":["done"],"steps":["s1"]}"#);
        assert_eq!(planner_resp.finish_reason.as_deref(), Some("stop"));
        assert_eq!(records[1].request.as_ref().unwrap().model, "main-model");
        assert_eq!(records[1].response.as_ref().unwrap().text, "main answer");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn provider_verifier_with_trace_records_verifier_role() {
        let _guard = lock_tests();
        let dir = temp_dir("verifier");
        let target = TraceTarget::new(&dir, "ses_verify");
        let mock = Arc::new(MockProvider::new(vec![MockProvider::text(r#"{"pass": true, "failures": [], "evidence": ["ok"]}"#)]));
        let provider: Arc<dyn Provider> = mock.clone();
        let verifier = ProviderVerifier::new(provider, "mock-verifier").with_trace(target.clone());
        let verdict = verifier.verify("fix the bug", "done", &["verify PASSED".into()]).await;
        assert!(verdict.pass, "{verdict:?}");

        let records = tea_trace::read_records(&target.dir).unwrap();
        assert_eq!(records.len(), 1);
        let rec = &records[0];
        assert_eq!(rec.role, CallRole::Verifier);
        assert_eq!(rec.source, TraceSource::Tea);
        assert_eq!(rec.session_id, "ses_verify");
        assert_eq!(rec.user_input.as_deref(), Some("fix the bug"));
        let req = rec.request.as_ref().unwrap();
        assert_eq!(req, &request_view(&mock.requests()[0]));
        assert_eq!(req.model, "mock-verifier");
        assert_eq!(req.params["max_output_tokens"], 2048);
        let resp = rec.response.as_ref().unwrap();
        assert_eq!(resp.text, r#"{"pass": true, "failures": [], "evidence": ["ok"]}"#);
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn subagent_child_calls_record_into_parent_trace_with_subagent_role() {
        let _guard = lock_tests();
        let (root, session_dir, log) = session_with_log("subagent");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("notes.txt"), "child detail\n").unwrap();
        let child_provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![
            MockProvider::tool_call("r1", "read", serde_json::json!({"path": "notes.txt"})),
            MockProvider::text("SUMMARY: child found notes"),
        ]));
        let policy = Arc::new(tea_policy::PolicyEngine::new(&ws, tea_policy::PolicyMode::FullAccess, vec![]));
        let mut reg = tea_tools::default_registry(root.join("artifacts"));
        let tools = reg.tools();
        reg.register(Arc::new(SubagentTool::new(child_provider, tools, policy.clone(), "child-model", SubagentConfig::default())));
        let registry = Arc::new(reg);
        let parent_provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![
            MockProvider::tool_call("s1", "subagent", serde_json::json!({"task": "read notes.txt"})),
            MockProvider::text("parent done"),
        ]));
        let ctx = ToolCtx::new(&ws, root.join("artifacts"));
        let runner = Runner::new(parent_provider, registry, log, ctx).with_policy(policy);
        let mut cfg = RunConfig::new("parent-model");
        cfg.verify_gate = false;
        let out = runner.run_turn("use the subagent", &cfg, CancellationToken::new()).await;
        assert!(matches!(out, RunOutcome::Finished { ref text } if text == "parent done"), "{out:?}");

        let records = tea_trace::read_records(&session_dir).unwrap();
        let roles: Vec<CallRole> = records.iter().map(|r| r.role).collect();
        assert_eq!(roles, vec![CallRole::Main, CallRole::Subagent, CallRole::Subagent, CallRole::Main], "{records:?}");
        assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        assert!(records.iter().all(|r| r.session_id == "ses_trace" && r.source == TraceSource::Tea));
        for rec in &records[1..3] {
            assert_eq!(rec.user_input.as_deref(), Some("read notes.txt"));
            assert_eq!(rec.request.as_ref().unwrap().model, "child-model");
        }
        assert_eq!(records[1].response.as_ref().unwrap().tool_calls.len(), 1);
        assert_eq!(records[2].response.as_ref().unwrap().text, "SUMMARY: child found notes");
        assert_eq!(records[0].request.as_ref().unwrap().model, "parent-model");
        assert_eq!(records[3].request.as_ref().unwrap().model, "parent-model");
        assert_eq!(records[3].response.as_ref().unwrap().text, "parent done");
        // The child event log stays in the artifact directory, not the session dir.
        assert!(root.join("artifacts").join("subagent_s1.jsonl").is_file());
        assert!(!session_dir.join("subagent_s1.jsonl").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn in_memory_event_log_writes_no_trace() {
        let _guard = lock_tests();
        let root = temp_dir("in_memory");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let log = Arc::new(Mutex::new(EventLog::new("ses_mem")));
        assert!(TraceTarget::from_event_log(&log.lock().unwrap()).is_none());
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![MockProvider::text("done")]));
        let registry = Arc::new(tea_tools::default_registry(root.join("artifacts")));
        let runner = Runner::new(provider, registry, log, ToolCtx::new(&ws, root.join("artifacts")));
        let mut cfg = RunConfig::new("mock");
        cfg.verify_gate = false;
        let out = runner.run_turn("hello", &cfg, CancellationToken::new()).await;
        assert!(matches!(out, RunOutcome::Finished { .. }), "{out:?}");

        fn has_trace(dir: &Path) -> bool {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return false;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if has_trace(&path) {
                        return true;
                    }
                } else if path.file_name().map(|n| n == "trace.jsonl").unwrap_or(false) {
                    return true;
                }
            }
            false
        }
        assert!(!has_trace(&root), "in-memory session log must not write a trace");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn tea_trace_env_zero_disables_recording() {
        let _guard = lock_tests();
        struct EnvGuard(Option<OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => std::env::set_var("TEA_TRACE", v),
                    None => std::env::remove_var("TEA_TRACE"),
                }
            }
        }
        let _env = EnvGuard(std::env::var_os("TEA_TRACE"));
        std::env::set_var("TEA_TRACE", "0");

        let (root, session_dir, log) = session_with_log("disabled");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![MockProvider::text("done")]));
        let registry = Arc::new(tea_tools::default_registry(root.join("artifacts")));
        let runner = Runner::new(provider, registry, log, ToolCtx::new(&ws, root.join("artifacts")));
        let mut cfg = RunConfig::new("mock");
        cfg.verify_gate = false;
        let out = runner.run_turn("hello", &cfg, CancellationToken::new()).await;
        assert!(matches!(out, RunOutcome::Finished { .. }), "{out:?}");
        assert!(!trace_enabled());
        assert!(!session_dir.join("trace.jsonl").exists(), "TEA_TRACE=0 must write nothing");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_record_calls_get_unique_sequential_seq() {
        let _guard = lock_tests();
        let dir = temp_dir("concurrent");
        let target = Arc::new(TraceTarget::new(&dir, "ses_conc"));
        let req = ModelRequest { model: "mock".into(), messages: vec![], tools: vec![], max_output_tokens: None, temperature: None, reasoning_effort: None };
        let response = TraceResponse { text: "x".into(), ..TraceResponse::default() };
        std::thread::scope(|scope| {
            for t in 0..8 {
                let target = target.clone();
                let req = req.clone();
                let response = response.clone();
                scope.spawn(move || {
                    for i in 0..5 {
                        let input = format!("in-{t}-{i}");
                        let rec = record_call(&target, TraceSource::Tea, CallRole::Main, None, Some(input.as_str()), &req, &response).unwrap();
                        assert!(rec.seq >= 1);
                    }
                });
            }
        });
        let records = tea_trace::read_records(&dir).unwrap();
        assert_eq!(records.len(), 40);
        let mut seqs: Vec<u64> = records.iter().map(|r| r.seq).collect();
        seqs.sort_unstable();
        assert_eq!(seqs, (1..=40).collect::<Vec<_>>());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
