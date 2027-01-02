//! What is left of a conversation once it no longer fits the context window:
//! the request being worked on, the facts found so far, and a way to read files again.

mod common;

use common::TempDir;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tea_context::{estimate_messages_tokens, estimate_tool_specs_tokens};
use tea_core::{RunConfig, RunOutcome, Runner};
use tea_llm::mock::MockProvider as Mock;
use tea_llm::provider::{EventStream, LlmError, ModelRequest, Provider, StreamEvent};
use tea_protocol::{Block, EventLog, FinishReason, Message};
use tea_tools::tool::ToolCtx;
use tokio_util::sync::CancellationToken;

const REFUNDS: &str = "Now implement the refund endpoint. Requirements, all mandatory: \
(1) POST /refunds takes order_id and amount_cents; reject amounts above the captured total with HTTP 422. \
(2) Refunds must be idempotent by the Idempotency-Key header, stored for 24 hours. \
(3) NEVER modify billing/ledger.py, it is frozen for the audit. \
(4) The per-day refund cap is 7431 cents for unverified merchants. \
(5) Every rejection must write an audit row with reason code R-117.";

/// Refuses prompts that are larger than its window, like a real provider.
struct Windowed {
    script: Mock,
    window: u64,
    /// Never answers when it is asked for a summary.
    stalls: AtomicBool,
}

#[async_trait::async_trait]
impl Provider for Windowed {
    async fn stream(&self, req: ModelRequest, cancel: CancellationToken) -> Result<EventStream, LlmError> {
        if req.tools.is_empty() && self.stalls.load(Ordering::Relaxed) {
            return Ok(Box::pin(futures_util::stream::pending()));
        }
        let size = estimate_messages_tokens(&req.messages) + estimate_tool_specs_tokens(&req.tools);
        if size > self.window {
            return Err(LlmError::ContextOverflow(format!("prompt is too long: {size} tokens > {} maximum", self.window)));
        }
        self.script.stream(req, cancel).await
    }
}

struct Session {
    dir: TempDir,
    log: Arc<Mutex<EventLog>>,
    cfg: RunConfig,
    model: Arc<Windowed>,
    runner: Runner,
}

impl Session {
    /// A model with a window of 24,000 tokens, and a workspace with files to read.
    fn new(script: Vec<Vec<StreamEvent>>) -> Self {
        let dir = TempDir::new("long");
        for i in 0..16 {
            std::fs::write(dir.path().join(format!("src{i}.txt")), format!("line {i} of some source file being explored\n").repeat(120)).unwrap();
        }
        std::fs::write(dir.path().join("config.py"), "TIMEOUT = 5\nRETRY_LIMIT = 7431\n").unwrap();
        let mut cfg = RunConfig::new("mock");
        cfg.context_window = Some(24_000);
        cfg.max_output_tokens = Some(1024);
        cfg.compaction_headroom_tokens = 4096;
        let log = Arc::new(Mutex::new(EventLog::new("long")));
        let model = Arc::new(Windowed { script: Mock::new(script), window: 24_000, stalls: AtomicBool::new(false) });
        let artifacts = dir.path().join("artifacts");
        let tools = Arc::new(tea_tools::default_registry(artifacts.clone()));
        let runner = Runner::new(model.clone(), tools, log.clone(), ToolCtx::new(dir.path(), artifacts));
        Self { dir, log, cfg, model, runner }
    }

    async fn run(&self, history: Vec<Message>, request: &str) -> RunOutcome {
        self.runner.resume_turn(history, request, &self.cfg, CancellationToken::new()).await
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        self.log.lock().unwrap().events().iter().filter(|e| e.kind == kind).map(|e| e.data.clone()).collect()
    }

    fn result(&self, call_id: &str) -> String {
        let results = self.events("tool/result");
        results.iter().find(|r| r["call_id"] == call_id).unwrap()["preview"].as_str().unwrap().to_string()
    }

    fn last_prompt(&self) -> String {
        text_of(&self.model.script.requests().last().unwrap().messages)
    }
}

fn text_of(messages: &[Message]) -> String {
    fn walk(block: &Block, out: &mut String) {
        match block {
            Block::Text { text } => out.push_str(text),
            Block::ToolResult { content, .. } => content.iter().for_each(|part| walk(part, out)),
            _ => {}
        }
        out.push('\n');
    }
    let mut out = String::new();
    messages.iter().flat_map(|m| &m.content).for_each(|block| walk(block, &mut out));
    out
}

fn read(id: &str, path: &str) -> Vec<StreamEvent> {
    Mock::tool_call(id, "read", json!({"path": path}))
}

/// Enough reading to push everything before it out of the window.
fn exploring() -> Vec<Vec<StreamEvent>> {
    (0..16).map(|i| read(&format!("n{i}"), &format!("src{i}.txt"))).collect()
}

fn script(parts: Vec<Vec<Vec<StreamEvent>>>) -> Vec<Vec<StreamEvent>> {
    parts.into_iter().flatten().chain([Mock::text("done")]).collect()
}

#[tokio::test]
async fn a_request_made_later_in_the_chat_keeps_all_its_requirements() {
    let s = Session::new(script(vec![exploring()]));
    let mut history = vec![Message::user("Fix the typo in README.md: 'teh' -> 'the'."), Message::assistant(vec![Block::text("Fixed the typo.")])];
    for i in 1..=30 {
        history.extend([Message::user(format!("Small question number {i}")), Message::assistant(vec![Block::text(format!("Answer {i}."))])]);
    }
    s.run(history, REFUNDS).await;
    assert!(s.events("context/compacted").len() > 1);
    let prompt = s.last_prompt();
    assert_eq!(prompt.matches(REFUNDS).count(), 1, "{prompt}");
    assert_eq!(prompt.matches("[compacted] ").count(), 1, "{prompt}");
    assert!(s.events("context/checkpoint").iter().all(|cp| cp["goal"].as_str().unwrap().starts_with("Now implement the refund endpoint")));

    // The next turn starts from the recorded history.
    let resumed = tea_session::derive_messages(s.log.lock().unwrap().events());
    assert_eq!(text_of(&resumed).matches(REFUNDS).count(), 1);
}

#[tokio::test]
async fn a_file_can_be_read_again_once_its_text_is_gone() {
    let s = Session::new(script(vec![vec![read("first", "config.py"), read("again", "config.py")], exploring(), vec![read("later", "config.py")]]));
    s.run(vec![], "inspect the config").await;
    assert!(s.result("first").contains("RETRY_LIMIT = 7431"));
    assert!(s.result("again").starts_with("[unchanged]"), "the text is still in the conversation");
    assert!(!s.events("context/compacted").is_empty());
    assert!(s.result("later").contains("RETRY_LIMIT = 7431"), "{}", s.result("later"));
    assert!(s.last_prompt().contains("RETRY_LIMIT = 7431"));
}

#[tokio::test]
async fn a_file_the_model_removed_from_its_context_can_be_read_again() {
    let drop = Mock::tool_call("drop", "context", json!({"action": "drop", "from": 2, "to": 3}));
    let s = Session::new(script(vec![vec![read("first", "config.py"), drop, read("later", "config.py")]]));
    s.run(vec![], "inspect the config").await;
    assert_eq!(s.events("context/edit").len(), 1);
    assert!(s.result("later").contains("RETRY_LIMIT = 7431"), "{}", s.result("later"));
}

/// The next turn can belong to another conversation on the same runner.
#[tokio::test]
async fn a_new_turn_can_read_the_files_of_an_earlier_one() {
    let s = Session::new(vec![read("first", "config.py"), Mock::text("done"), read("later", "config.py"), Mock::text("done")]);
    s.run(vec![], "inspect the config").await;
    s.run(vec![], "inspect the config").await;
    assert!(s.result("later").contains("RETRY_LIMIT = 7431"), "{}", s.result("later"));
}

/// A file the model wrote itself has never been shown to it as a whole.
#[tokio::test]
async fn the_first_read_after_a_write_shows_the_file() {
    let write = Mock::tool_call("write", "write", json!({"path": "new.py", "content": "A = 1\nPORT = 9917\n"}));
    let edit = Mock::tool_call("edit", "edit", json!({"path": "new.py", "old_string": "A = 1", "new_string": "A = 2"}));
    let s = Session::new(script(vec![vec![write, read("r1", "new.py"), edit, read("r2", "new.py"), read("r3", "new.py")]]));
    s.run(vec![], "add the settings").await;
    assert!(s.result("r1").contains("PORT = 9917"));
    assert!(s.result("r2").contains("A = 2"));
    assert!(s.result("r3").starts_with("[unchanged]"));
}

/// Several large files read in one step.
fn large_step(s: &Session) -> Vec<StreamEvent> {
    let mut step: Vec<StreamEvent> = (0..6)
        .map(|i| {
            let text: String = (0..800).map(|line| format!("file {i} line {line} {}\n", "x".repeat(30))).collect();
            std::fs::write(s.dir.path().join(format!("large{i}.txt")), format!("START{i}\n{text}END{i}\n")).unwrap();
            StreamEvent::tool_call_done(format!("big{i}"), "read", json!({"path": format!("large{i}.txt")}))
        })
        .collect();
    step.push(StreamEvent::finish(FinishReason::ToolCalls));
    step
}

/// Recent results alone can exceed the window. Folding older messages does not
/// help then, and the turn used to end with the provider's refusal.
#[tokio::test]
async fn one_step_with_more_than_fits_does_not_end_the_turn() {
    for known_window in [true, false] {
        let mut s = Session::new(vec![]);
        let step = large_step(&s);
        s.model = Arc::new(Windowed { script: Mock::new(vec![step, Mock::text("done")]), window: 24_000, stalls: AtomicBool::new(false) });
        let artifacts = s.dir.path().join("artifacts");
        let tools = Arc::new(tea_tools::default_registry(artifacts.clone()));
        s.runner = Runner::new(s.model.clone(), tools, s.log.clone(), ToolCtx::new(s.dir.path(), artifacts));
        if !known_window {
            // The model is believed to take far more than it does.
            s.cfg.context_window = Some(1_000_000);
        }
        let outcome = s.run(vec![], REFUNDS).await;
        assert!(matches!(outcome, RunOutcome::Finished { ref text } if text == "done"), "known window {known_window}: {outcome:?}");
        let prompt = s.last_prompt();
        assert!(prompt.contains(REFUNDS));
        for i in 0..6 {
            assert!(prompt.contains(&format!("START{i}")) && prompt.contains(&format!("END{i}")), "both ends of every file are shown");
        }
        assert!(prompt.contains("repeat the call with a narrower range"));
        let compacted = s.events("context/compacted");
        assert!(compacted.iter().any(|c| c["shortened_results"] == 6), "{compacted:?}");
        // What was recorded is what the model saw, so a resumed session goes on from there.
        let resumed = tea_session::derive_messages(s.log.lock().unwrap().events());
        assert!(!text_of(&resumed).contains("file 3 line 400 "));
    }
}

/// A request that can never fit still ends with the provider's message.
/// A few short messages take less room than a checkpoint of them.
#[tokio::test]
async fn history_is_not_replaced_by_something_longer() {
    let s = Session::new(vec![Mock::text("done")]);
    let history = (0..5).flat_map(|i| [Message::user(format!("Next {i}")), Message::assistant(vec![Block::text(format!("Done {i}"))])]).collect();
    let tools = estimate_tool_specs_tokens(&tea_tools::default_registry(s.dir.path().join("artifacts")).specs());
    let request = "a long request ".repeat(1000);
    let threshold = 24_000 - 4096;
    // The prompt lists the skills that are installed on this computer.
    let prompt = estimate_messages_tokens(&[Message::system(s.runner.build_system_prompt_for(&s.cfg))]);
    let filler = (threshold + 1000 - tools - prompt - estimate_messages_tokens(&[Message::user(request.clone())])) as usize;
    let request = format!("{request}{}", "abc ".repeat(filler));
    assert!(matches!(s.run(history, &request).await, RunOutcome::Finished { .. }));
    assert!(s.events("context/compacted").is_empty());
    assert!(s.last_prompt().contains("Next 0"));
}

#[tokio::test]
async fn a_hopeless_overflow_is_reported() {
    let mut s = Session::new(vec![Mock::text("unreachable")]);
    s.cfg.context_window = Some(1_000_000);
    let outcome = s.run(vec![], &"word ".repeat(40_000)).await;
    assert!(matches!(outcome, RunOutcome::Error { ref message } if message.contains("prompt is too long")), "{outcome:?}");
}

/// Facts found before the first compaction are still there after the second,
/// also when the written summary no longer mentions them.
#[tokio::test]
async fn a_written_summary_does_not_replace_recorded_failures() {
    let mut s = Session::new(vec![Mock::text("The first run failed. ".repeat(30)), Mock::text("The next run completed successfully.")]);
    s.cfg.compaction_llm = true;
    let run = |i: usize, output: &str| {
        let arguments = json!({"command": format!("cargo test -p part{i}")});
        [
            Message::assistant(vec![Block::ToolCall { id: format!("c{i}"), name: "shell".into(), arguments }]),
            Message::user_blocks(vec![Block::ToolResult {
                call_id: format!("c{i}"),
                content: vec![Block::text(output)],
                is_error: output.starts_with("Error"),
            }]),
        ]
    };
    let mut history = vec![Message::user("Check project")];
    history.extend([run(0, "Error: CASE_FIRST_FAILED"), run(1, "Success"), run(2, "Success")].into_iter().flatten());
    let (mut history, _) = s.runner.compact_messages_with_keep_recent(&history, "Check project", &s.cfg, 4).await.unwrap();
    history.extend(run(3, "Success"));
    let (history, _) = s.runner.compact_messages_with_keep_recent(&history, "Check project", &s.cfg, 4).await.unwrap();
    let text = text_of(&history);
    assert!(text.contains("CASE_FIRST_FAILED"), "{text}");
    assert!(text.contains("The next run completed successfully.") && !text.contains("The first run failed."), "{text}");
    let asked = s.model.script.requests().last().unwrap().messages[1].text();
    assert!(asked.contains("The first run failed."), "the summarizer builds on the previous summary: {asked}");
}

#[tokio::test(start_paused = true)]
async fn a_summary_that_never_comes_does_not_end_the_turn() {
    let mut s = Session::new(script(vec![exploring()]));
    s.cfg.compaction_llm = true;
    s.model.stalls.store(true, Ordering::Relaxed);
    let outcome = s.run(vec![], "read all files").await;
    assert!(matches!(outcome, RunOutcome::Finished { ref text } if text == "done"), "{outcome:?}");
    let summaries = s.events("context/llm_summary");
    assert!(!summaries.is_empty());
    assert!(summaries.iter().all(|summary| summary["ok"] == false && summary["error"].as_str().unwrap().contains("timed out")), "{summaries:?}");
}

/// Claude refuses its own thinking when anything around it has changed.
#[tokio::test]
async fn a_reply_stays_in_the_history_as_it_came() {
    let signed = |text: &str, signature: &str| {
        let mut events = vec![StreamEvent::ReasoningSignature { signature: signature.into() }, StreamEvent::BlockEnd];
        if !text.is_empty() {
            events.insert(0, StreamEvent::ReasoningDelta { text: text.into() });
        }
        events
    };
    let reply = [
        signed("look first", "sig-1"),
        vec![StreamEvent::text("I will look."), StreamEvent::BlockEnd],
        signed("", "sig-2"),
        vec![StreamEvent::RedactedReasoning { data: "c2VjcmV0".into() }],
        read("c1", "config.py"),
    ];
    let s = Session::new(vec![reply.concat(), Mock::text("done")]);
    s.run(vec![Message::user("hi"), Message::assistant(vec![Block::text("hello")])], "inspect the config").await;

    let sent = s.model.script.requests().last().unwrap().messages.clone();
    let reasoning = |text: &str, signature: &str| Block::Reasoning { text: text.into(), signature: Some(signature.into()) };
    let call = Block::ToolCall { id: "c1".into(), name: "read".into(), arguments: json!({"path": "config.py"}) };
    let expected =
        [reasoning("look first", "sig-1"), Block::text("I will look."), reasoning("", "sig-2"), Block::RedactedReasoning { data: "c2VjcmV0".into() }, call];
    assert_eq!(sent[sent.len() - 2].content, expected);

    // The next turn starts from the recorded history. It has to be the same.
    let recorded = tea_session::derive_messages(s.log.lock().unwrap().events());
    let text = |messages: &[Message]| messages.iter().map(|m| serde_json::to_string(&(m.role, &m.content)).unwrap()).collect::<Vec<_>>();
    assert_eq!(text(&recorded[..recorded.len() - 1]), text(&sent[sent.len() - 3..]));
}
