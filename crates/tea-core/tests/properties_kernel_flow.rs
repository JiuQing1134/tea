//! Runner-level property tests, part 1: resume repair, no-plan verify,
//! finish_reason=length continuations and orphaned compaction recovery
//! (BUG-014, BUG-024, BUG-040, BUG-073).

mod common;

use common::*;
use proptest::prelude::*;
use std::sync::Arc;
use tea_core::kernel::{RunOutcome, Runner};
use tea_llm::mock::MockProvider;
use tea_llm::provider::StreamEvent;
use tea_protocol::{Block, EventLog, FinishReason, Message};
use tea_tools::tool::ToolRegistry;
use tokio_util::sync::CancellationToken;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 10, max_shrink_iters: 512, max_shrink_time: 1_500, failure_persistence: None, ..ProptestConfig::default() }
}

// ---------------------------------------------------------------------------
// BUG-014: resume_turn repairs dangling history tool calls before the request
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum HistItem {
    User(String),
    Assistant(Vec<(String, String)>),
    Results(Vec<String>),
}

fn hist_item() -> impl Strategy<Value = HistItem> {
    prop_oneof![
        2 => "[a-z]{1,8}".prop_map(HistItem::User),
        3 => prop::collection::vec(
            (
                prop::sample::select(vec!["c0", "c1", "c2"]).prop_map(String::from),
                prop::sample::select(vec!["read", "write", "shell"]).prop_map(String::from),
            ),
            0..3,
        )
            .prop_map(HistItem::Assistant),
        3 => prop::collection::vec(prop::sample::select(vec!["c0", "c1", "c2"]).prop_map(String::from), 0..3).prop_map(HistItem::Results),
    ]
}

fn build_history(items: &[HistItem]) -> Vec<Message> {
    let mut msgs = Vec::new();
    for item in items {
        match item {
            HistItem::User(s) => msgs.push(Message::user(s)),
            HistItem::Assistant(calls) => msgs.push(Message::assistant(
                calls.iter().map(|(id, name)| Block::ToolCall { id: id.clone(), name: name.clone(), arguments: serde_json::json!({}) }).collect(),
            )),
            HistItem::Results(ids) => msgs.push(Message::user_blocks(
                ids.iter()
                    .map(|id| Block::ToolResult { call_id: id.clone(), content: vec![Block::text(format!("real-result-{id}"))], is_error: false })
                    .collect(),
            )),
        }
    }
    msgs
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-014: `resume_turn` repairs any history (including logs cut mid
    /// tool-call batch) so the first provider request is protocol-valid; the
    /// number of synthetic unknown results equals the exact number of missing
    /// results, existing results are preserved in order, and the turn finishes.
    #[test]
    fn prop_bug_014_resume_turn_repairs_dangling_history(items in prop::collection::vec(hist_item(), 0..6)) {
        let dir = TempDir::new("resume");
        let history = build_history(&items);
        let (provider, seen) = RecordingProvider::new(vec![MockProvider::text("resumed ok")]);
        let provider: Arc<dyn tea_llm::provider::Provider> = Arc::new(provider);
        let (r, log) = runner_with(provider, dir.path(), "ses_resume", ToolRegistry::new());
        let cfg = cfg_no_verify();
        let out = block_on(r.resume_turn(history.clone(), "continue", &cfg, CancellationToken::new()));
        prop_assert!(matches!(out, RunOutcome::Finished { .. }), "outcome {:?}", out);
        let seen_guard = seen.lock().unwrap();
        prop_assert_eq!(seen_guard.len(), 1, "one model request expected");
        let req = &seen_guard[0];
        prop_assert_eq!(req[0].role, tea_protocol::Role::System);
        let last_user = req.last().unwrap().text();
        prop_assert_eq!(last_user.as_str(), "continue");
        let body = &req[1..req.len() - 1];
        if let Some(bad) = first_unanswered(body) {
            prop_assert!(false, "resumed request has dangling tool call: {} :: {:#?}", bad, body);
        }
        let expected = expected_missing_results(&history);
        let got_blocks = result_blocks(body);
        let synthetic: Vec<&(String, String, bool)> = got_blocks.iter().filter(|(_, text, is_error)| *is_error && text.contains("outcome unknown")).collect();
        prop_assert_eq!(synthetic.len(), expected, "synthesized unknown results must match the missing calls exactly");
        // Existing (real) results survive unchanged and in order.
        let history_real: Vec<(String, String, bool)> = result_blocks(&history);
        let body_real: Vec<(String, String, bool)> = got_blocks.iter().filter(|(_, text, _)| !text.contains("outcome unknown")).cloned().collect();
        prop_assert_eq!(&body_real, &history_real, "existing tool results must be preserved");
        // Every synthetic result names the called tool and is an error.
        for (_, text, is_error) in &synthetic {
            prop_assert!(*is_error);
            prop_assert!(text.starts_with('[') && text.contains(": Unknown]"), "synthetic text shape: {}", text);
        }
        drop(seen_guard);
        let events = log.lock().unwrap().events().to_vec();
        prop_assert!(log.lock().unwrap().orphan_calls().is_empty());
        let derived = tea_session::derive_messages(&events);
        if let Some(bad) = first_unanswered(&derived) {
            prop_assert!(false, "derived history unbalanced after resume: {}", bad);
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-024: verify without a plan is a terminal not_applicable state
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-024: in a workspace with no verify plan (auto-verify or a model
    /// `verify` call), the turn ends `finished` with `verified:
    /// not_applicable`; there is no error, no verify gate, no auto-verify
    /// retry loop, and no failed verify result.
    #[test]
    fn prop_bug_024_verify_without_plan_is_terminal_not_applicable(
        model_calls_verify in any::<bool>(),
        file_word in "[a-z]{1,8}",
    ) {
        let dir = TempDir::new("noplan");
        let name = format!("out_{file_word}.txt");
        let registry = tea_tools::default_registry(dir.path().join("artifacts"));
        let mut script = vec![MockProvider::tool_call("w1", "write", serde_json::json!({"path": name, "content": "hello\n"}))];
        if model_calls_verify {
            script.push(MockProvider::tool_call("v1", "verify", serde_json::json!({})));
        }
        script.push(MockProvider::text("done"));
        let mock = Arc::new(MockProvider::new(script));
        let (r, log) = runner_with(mock.clone(), dir.path(), "ses_noplan", registry);
        let cfg = tea_core::kernel::RunConfig::new("mock"); // verify_gate on by default
        let out = block_on(r.run_turn("create the file", &cfg, CancellationToken::new()));
        prop_assert!(matches!(out, RunOutcome::Finished { .. }), "outcome {:?}", out);
        let events = log.lock().unwrap().events().to_vec();
        prop_assert_eq!(count_kind(&events, "error"), 0, "no-plan must not be an error");
        prop_assert_eq!(count_kind(&events, "verify/required"), 0, "the verify gate must not fire when no plan exists");
        let ended = events.iter().rev().find(|e| e.kind == "turn/ended").expect("turn/ended");
        prop_assert_eq!(ended.data["outcome"].as_str(), Some("finished"));
        prop_assert_eq!(ended.data["verified"].as_str(), Some("not_applicable"));
        let failed: Vec<_> = events.iter().filter(|e| e.kind == "verify/result" && e.data["passed"] == false && e.data["not_applicable"] != true).collect();
        prop_assert!(failed.is_empty(), "no-plan must never be recorded as a failed verify: {:?}", failed);
        if model_calls_verify {
            let res: Vec<_> = events.iter().filter(|e| e.kind == "verify/result").collect();
            prop_assert_eq!(res.len(), 1, "model verify result recorded once");
            prop_assert_eq!(res[0].data["not_applicable"].as_bool(), Some(true));
            prop_assert_eq!(res[0].data["reason"].as_str(), Some("no_verify_plan"));
            prop_assert_eq!(count_kind(&events, "verify/auto"), 0, "not_applicable is terminal; auto-verify must not rerun");
        } else {
            let autos: Vec<_> = events.iter().filter(|e| e.kind == "verify/auto").collect();
            prop_assert_eq!(autos.len(), 1, "exactly one skipped auto-verify");
            prop_assert_eq!(autos[0].data["skipped"].as_bool(), Some(true));
            prop_assert_eq!(autos[0].data["not_applicable"].as_bool(), Some(true));
            prop_assert_eq!(autos[0].data["reason"].as_str(), Some("no_verify_plan"));
        }
        let expected_reqs = if model_calls_verify { 3 } else { 2 };
        let reqs = mock.requests();
        prop_assert_eq!(reqs.len(), expected_reqs, "no extra gate round-trip expected");
        let last = reqs.last().unwrap().messages.iter().map(|m| m.text()).collect::<Vec<_>>().join("\n");
        prop_assert!(!last.contains("[verify gate]"), "unexpected verify gate nudge: {}", last);
        prop_assert!(!last.contains("[auto-verify]"), "unexpected auto-verify nudge: {}", last);
    }
}

// ---------------------------------------------------------------------------
// BUG-040: finish_reason=length requests continuation and never finishes on
// truncated output
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-040: a `length` finish is never accepted as the final answer: the
    /// kernel re-prompts (at most twice). With 0..=2 truncated responses a
    /// following normal response finishes the turn with the final text only;
    /// a third consecutive `length` ends as an error, never `finished`.
    #[test]
    fn prop_bug_040_finish_reason_length_requests_continuation(lengths in 0usize..=4, tag in "[a-z]{1,6}") {
        let dir = TempDir::new("length");
        let mut script: Vec<Vec<StreamEvent>> = Vec::new();
        for i in 0..lengths {
            script.push(vec![
                StreamEvent::text(format!("truncated-{tag}-{i}")),
                StreamEvent::Finish { reason: FinishReason::Length, raw: Some("length".into()) },
            ]);
        }
        if lengths <= 2 {
            script.push(MockProvider::text(format!("final-{tag}")));
        }
        let mock = Arc::new(MockProvider::new(script));
        let (r, log) = runner_with(mock.clone(), dir.path(), "ses_length", ToolRegistry::new());
        let cfg = cfg_no_verify();
        let out = block_on(r.run_turn("write the whole thing", &cfg, CancellationToken::new()));
        let events = log.lock().unwrap().events().to_vec();
        let conts: Vec<_> = events.iter().filter(|e| e.kind == "model/continuation").collect();
        let expected_conts = lengths.min(2);
        prop_assert_eq!(conts.len(), expected_conts, "one continuation per truncated response (max 2)");
        for (i, ev) in conts.iter().enumerate() {
            prop_assert_eq!(ev.data["attempt"].as_u64(), Some(i as u64 + 1));
            prop_assert_eq!(ev.data["reason"].as_str(), Some("finish_reason_length"));
        }
        if lengths <= 2 {
            let want = format!("final-{tag}");
            prop_assert!(matches!(&out, RunOutcome::Finished { text } if text == &want), "outcome {:?}", out);
            prop_assert_eq!(mock.requests().len(), lengths + 1);
            prop_assert_eq!(count_kind(&events, "error"), 0);
            let ended: Vec<_> = events.iter().filter(|e| e.kind == "turn/ended" && e.data["outcome"] == "finished").collect();
            prop_assert_eq!(ended.len(), 1);
            prop_assert_eq!(ended[0].data["text"].as_str(), Some(want.as_str()));
            prop_assert!(!events.iter().any(|e| e.kind == "turn/ended" && e.data["outcome"] == "finished" && e.data["text"] != want.as_str()), "truncated text must never be reported as finished");
        } else {
            prop_assert!(matches!(out, RunOutcome::Error { .. }), "three lengths must fail, got {:?}", out);
            prop_assert_eq!(mock.requests().len(), 3, "initial request plus two continuations");
            let errors: Vec<_> = events.iter().filter(|e| e.kind == "error").collect();
            prop_assert_eq!(errors.len(), 1);
            prop_assert_eq!(errors[0].data["code"].as_str(), Some("length_limit"));
            prop_assert!(errors[0].data["message"].as_str().unwrap_or("").contains("output limit"));
            prop_assert!(!events.iter().any(|e| e.kind == "turn/ended" && e.data["outcome"] == "finished"), "truncated output must never finish the turn");
            prop_assert!(events.iter().any(|e| e.kind == "turn/ended" && e.data["outcome"] == "error"));
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-073: orphaned context/compaction_started is recovered exactly once
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum CompOp {
    Started(u8),
    Finished(u8),
    Recovered(u8),
    Snapshot,
    Other,
}

fn comp_op() -> impl Strategy<Value = CompOp> {
    prop_oneof![
        3 => (0u8..2).prop_map(CompOp::Started),
        3 => (0u8..2).prop_map(CompOp::Finished),
        2 => (0u8..2).prop_map(CompOp::Recovered),
        1 => Just(CompOp::Snapshot),
        2 => Just(CompOp::Other),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 10, max_shrink_iters: 512, max_shrink_time: 1_500, failure_persistence: None, ..ProptestConfig::default() })]

    /// BUG-073: on the next turn, an unmatched `context/compaction_started`
    /// (no later finished/recovered for the same id and no later snapshot) is
    /// recovered with exactly one `context/compaction_recovered` event naming
    /// that id, before the new turn starts; matched brackets are untouched and
    /// a second turn emits no further recovery.
    #[test]
    fn prop_bug_073_orphaned_compaction_recovered_exactly_once(ops in prop::collection::vec(comp_op(), 0..8)) {
        let dir = TempDir::new("compact_rec");
        let log = Arc::new(std::sync::Mutex::new(EventLog::new("ses_compact")));
        for op in &ops {
            let mut l = log.lock().unwrap();
            match op {
                CompOp::Started(id) => {
                    l.emit("context/compaction_started", serde_json::json!({"compaction_id": format!("cmp_{id}"), "reason": "auto"}));
                }
                CompOp::Finished(id) => {
                    l.emit("context/compaction_finished", serde_json::json!({"compaction_id": format!("cmp_{id}")}));
                }
                CompOp::Recovered(id) => {
                    l.emit("context/compaction_recovered", serde_json::json!({"compaction_id": format!("cmp_{id}")}));
                }
                CompOp::Snapshot => {
                    l.emit("context/snapshot", serde_json::json!({"messages": [], "reason": "auto"}));
                }
                CompOp::Other => {
                    l.emit("message/user", serde_json::json!({"content": "hi"}));
                }
            }
        }
        let seeded = log.lock().unwrap().events().to_vec();
        // Independent reference: last `compaction_started` is orphaned iff no
        // later finished/recovered with the same id and no later snapshot.
        let expected_id: Option<String> = {
            let tail = &seeded[seeded.len().saturating_sub(50)..];
            if let Some(idx) = tail.iter().rposition(|e| e.kind == "context/compaction_started") {
                let id = tail[idx].data.get("compaction_id").and_then(|v| v.as_str()).map(str::to_string);
                match id {
                    None => None,
                    Some(id) => {
                        let later = &tail[idx + 1..];
                        let same = |kind: &str| later.iter().any(|e| e.kind == kind && e.data.get("compaction_id").and_then(|v| v.as_str()) == Some(id.as_str()));
                        if same("context/compaction_finished") || same("context/compaction_recovered") || later.iter().any(|e| e.kind == "context/snapshot") {
                            None
                        } else {
                            Some(id)
                        }
                    }
                }
            } else {
                None
            }
        };
        let mock = Arc::new(MockProvider::new(vec![MockProvider::text("ok"), MockProvider::text("ok2")]));
        let (r, _) = {
            let ctx = tea_tools::tool::ToolCtx::new(dir.path(), dir.path().join("artifacts"));
            let r = Runner::new(mock.clone(), Arc::new(ToolRegistry::new()), log.clone(), ctx);
            (r, ())
        };
        let cfg = cfg_no_verify();
        let out1 = block_on(r.run_turn("one", &cfg, CancellationToken::new()));
        prop_assert!(matches!(out1, RunOutcome::Finished { .. }), "outcome {:?}", out1);
        let after1 = log.lock().unwrap().events().to_vec();
        let new1: Vec<_> = after1[seeded.len()..].iter().filter(|e| e.kind == "context/compaction_recovered").collect();
        match &expected_id {
            Some(id) => {
                prop_assert_eq!(new1.len(), 1, "exactly one recovery event for orphan {}", id);
                prop_assert_eq!(new1[0].data["compaction_id"].as_str(), Some(id.as_str()));
                let turn_started = after1[seeded.len()..].iter().find(|e| e.kind == "turn/started").map(|e| e.seq);
                if let Some(ts) = turn_started {
                    prop_assert!(new1[0].seq < ts, "recovery must be emitted before the new turn starts");
                }
            }
            None => prop_assert!(new1.is_empty(), "no recovery expected, got {:?}", new1),
        }
        let out2 = block_on(r.run_turn("two", &cfg, CancellationToken::new()));
        prop_assert!(matches!(out2, RunOutcome::Finished { .. }), "outcome {:?}", out2);
        let after2 = log.lock().unwrap().events().to_vec();
        let seeded_recovered = seeded.iter().filter(|e| e.kind == "context/compaction_recovered").count();
        let total_recovered = after2.iter().filter(|e| e.kind == "context/compaction_recovered").count();
        prop_assert_eq!(total_recovered, seeded_recovered + usize::from(expected_id.is_some()), "recovery is emitted at most once");
    }
}
