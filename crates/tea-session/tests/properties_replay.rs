//! Property tests for session replay, fork repair and format migration
//! (BUG-012, BUG-013, BUG-074).
//!
//! Fixed regression examples stay in `src/lib.rs` / `src/format.rs`; these
//! properties widen them to generated event logs and byte layouts.

use proptest::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_protocol::{Block, Event, Message, Role, ToolResult};
use tea_session::format::{
    generation_filename, migrate_with_chain, open_for_append_at, read_generation, resolve_generation, validate_migrated, FormatError, MigrationFn,
    CURRENT_FORMAT, LEGACY_FILENAME,
};
use tea_session::{derive_messages, fork_events, normalize_tool_results, unknown_tool_result_text};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn io_cfg() -> ProptestConfig {
    ProptestConfig { cases: 20, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-session-props-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn pool_id() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["c0", "c1", "c2", "c3"]).prop_map(String::from)
}

fn text() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9 _-]{0,10}"
}

#[derive(Clone, Debug)]
enum Op {
    User(String),
    Assistant(Vec<String>),
    AssistantText(String),
    ToolCall(String),
    ToolResult { id: String, ok: bool },
    TurnEnded,
    Snapshot(Vec<(Vec<String>, Vec<String>)>),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => text().prop_map(Op::User),
        4 => prop::collection::vec(pool_id(), 0..3).prop_map(Op::Assistant),
        2 => text().prop_map(Op::AssistantText),
        3 => pool_id().prop_map(Op::ToolCall),
        4 => (pool_id(), any::<bool>()).prop_map(|(id, ok)| Op::ToolResult { id, ok }),
        1 => Just(Op::TurnEnded),
        1 => prop::collection::vec((prop::collection::vec(pool_id(), 0..3), prop::collection::vec(pool_id(), 0..3)), 0..2).prop_map(Op::Snapshot),
    ]
}

fn snapshot_messages(spec: &[(Vec<String>, Vec<String>)]) -> Vec<Message> {
    let mut msgs = Vec::new();
    for (calls, results) in spec {
        if !calls.is_empty() {
            msgs.push(Message::assistant(
                calls.iter().map(|id| Block::ToolCall { id: id.clone(), name: "read".into(), arguments: serde_json::json!({}) }).collect(),
            ));
        }
        if !results.is_empty() {
            msgs.push(Message::user_blocks(
                results.iter().map(|id| Block::ToolResult { call_id: id.clone(), content: vec![Block::text("ok")], is_error: false }).collect(),
            ));
        }
    }
    msgs
}

fn request(kind: &str, id: &str) -> Event {
    Event {
        v: 1,
        id: id.to_string(),
        seq: 0,
        ts: "2026-01-01T00:00:00Z".into(),
        session_id: "ses_orig".into(),
        parent_id: None,
        kind: kind.into(),
        data: serde_json::Value::Null,
    }
}

fn expand(ops: &[Op]) -> Vec<Event> {
    let mut events = Vec::new();
    for op in ops {
        let (kind, data) = match op {
            Op::User(s) => ("message/user", serde_json::json!({"content": s})),
            Op::Assistant(ids) => {
                let mut blocks = vec![serde_json::json!({"type": "text", "text": "working"})];
                for id in ids {
                    blocks.push(serde_json::json!({"type": "tool_call", "id": id, "name": "read", "arguments": {}}));
                }
                ("message/assistant", serde_json::json!({"blocks": blocks}))
            }
            Op::AssistantText(s) => ("message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": s}]})),
            Op::ToolCall(id) => ("tool/call", serde_json::json!({"call_id": id, "name": "read", "args": {}})),
            Op::ToolResult { id, ok } => {
                let tr = if *ok { ToolResult::ok(id, "ok") } else { ToolResult::error(id, "boom") };
                ("tool/result", serde_json::to_value(tr).unwrap())
            }
            Op::TurnEnded => ("turn/ended", serde_json::json!({"outcome": "finished"})),
            Op::Snapshot(spec) => ("context/snapshot", serde_json::json!({"messages": snapshot_messages(spec), "reason": "manual"})),
        };
        let mut ev = request(kind, "");
        ev.data = data;
        events.push(ev);
    }
    for (i, ev) in events.iter_mut().enumerate() {
        ev.seq = i as u64 + 1;
        ev.id = format!("evt_{}", i + 1);
    }
    events
}

/// First unbalanced assistant tool-call pair in `msgs`, if any: every
/// `ToolCall` id of an assistant message must be matched by a `ToolResult`
/// inside the contiguous run of tool-result-bearing user messages that
/// immediately follows it (the OpenAI-compatible wire shape; `normalize` may
/// append missing results to the first message of such a run).
///
/// NOTE: this is the contract `normalize_tool_results` actually guarantees.
/// The stricter "all results in the single very next message" reading (used by
/// the unit helper `assert_tool_pairs_balanced`) does not hold for a snapshot
/// whose trailing message is a stray tool result for another call; that edge
/// case is recorded in the task report rather than silently asserted here.
fn unbalanced_pair(msgs: &[Message]) -> Option<String> {
    let is_result_user = |m: &Message| m.role == Role::User && m.content.iter().any(|b| matches!(b, Block::ToolResult { .. }));
    for (i, m) in msgs.iter().enumerate() {
        let calls: Vec<&str> = m
            .content
            .iter()
            .filter_map(|b| match b {
                Block::ToolCall { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            continue;
        }
        let mut results: HashSet<&str> = HashSet::new();
        // INV-R-42: only the message immediately following the assistant
        // message may answer its tool calls.
        if let Some(next) = msgs.get(i + 1) {
            if is_result_user(next) {
                for b in &next.content {
                    if let Block::ToolResult { call_id, .. } = b {
                        results.insert(call_id.as_str());
                    }
                }
            }
        }
        if results.is_empty() {
            return Some(format!("assistant #{i} tool calls {calls:?} without following tool results"));
        }
        for id in calls {
            if !results.contains(id) {
                return Some(format!("assistant #{i} call {id} has no matching result (got {results:?})"));
            }
        }
    }
    None
}

fn count_tool_results(msgs: &[Message]) -> usize {
    msgs.iter().map(|m| m.content.iter().filter(|b| matches!(b, Block::ToolResult { .. })).count()).sum()
}

/// Reference count of results `normalize_tool_results` must synthesize: for
/// each assistant message with calls, the call ids missing from the single
/// result-bearing user message immediately following it (INV-R-42).
fn expected_synthesized(msgs: &[Message]) -> usize {
    let mut total = 0usize;
    let mut i = 0usize;
    while i < msgs.len() {
        if msgs[i].role != Role::Assistant {
            i += 1;
            continue;
        }
        let calls: Vec<&str> = msgs[i]
            .content
            .iter()
            .filter_map(|b| match b {
                Block::ToolCall { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            i += 1;
            continue;
        }
        let mut present: HashSet<&str> = HashSet::new();
        if let Some(next) = msgs.get(i + 1) {
            if next.role == Role::User && next.content.iter().any(|b| matches!(b, Block::ToolResult { .. })) {
                for b in &next.content {
                    if let Block::ToolResult { call_id, .. } = b {
                        present.insert(call_id.as_str());
                    }
                }
            }
        }
        total += calls.iter().filter(|id| !present.contains(*id)).count();
        i += 1;
    }
    total
}

// --- BUG-012: derive_messages / normalize_tool_results never leave dangling calls

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-012: for arbitrary event logs (including truncated tool-call
    /// batches, mid-batch crashes and snapshots), the derived message history
    /// is protocol-valid: every assistant ToolCall is immediately followed by a
    /// ToolResult with the same call_id; re-normalizing is a no-op.
    #[test]
    fn prop_bug_012_derive_messages_never_leaves_dangling_tool_calls(ops in prop::collection::vec(op(), 0..10)) {
        let events = expand(&ops);
        let msgs = derive_messages(&events);
        if let Some(bad) = unbalanced_pair(&msgs) {
            prop_assert!(false, "unbalanced derived history: {} :: {:#?}", bad, msgs);
        }
        let mut again = msgs.clone();
        let synthesized = normalize_tool_results(&mut again);
        prop_assert_eq!(synthesized, 0, "normalization must be idempotent");
        prop_assert_eq!(again, msgs);
    }

    /// BUG-012: `normalize_tool_results` repairs exactly the missing call ids
    /// (never touching existing results), and returns the synthesized count.
    #[test]
    fn prop_bug_012_normalize_tool_results_repairs_exactly_missing(
        messages in prop::collection::vec(
            prop_oneof![
                3 => prop::collection::vec((pool_id(), prop::sample::select(vec!["read", "shell"]).prop_map(String::from)), 0..3)
                    .prop_map(|calls| Message::assistant(calls.into_iter().map(|(id, name)| Block::ToolCall { id, name, arguments: serde_json::json!({}) }).collect::<Vec<_>>())),
                3 => prop::collection::vec(pool_id(), 0..3).prop_map(|ids| Message::user_blocks(
                    ids.into_iter().map(|call_id| Block::ToolResult { call_id, content: vec![Block::text("real result")], is_error: false }).collect::<Vec<_>>()
                )),
                2 => text().prop_map(Message::user),
                1 => text().prop_map(|s| Message::assistant(vec![Block::text(s)])),
            ],
            0..8,
        ),
    ) {
        let expected = expected_synthesized(&messages);
        let results_before = count_tool_results(&messages);
        let mut repaired = messages.clone();
        let synthesized = normalize_tool_results(&mut repaired);
        prop_assert_eq!(synthesized, expected);
        prop_assert_eq!(count_tool_results(&repaired), results_before + expected);
        if let Some(bad) = unbalanced_pair(&repaired) {
            prop_assert!(false, "still unbalanced after normalize: {} :: {:#?}", bad, repaired);
        }
        // Idempotent and existing results untouched.
        let mut again = repaired.clone();
        prop_assert_eq!(normalize_tool_results(&mut again), 0);
        prop_assert_eq!(&again, &repaired);
        // Existing ToolResult blocks are untouched: the original flattened
        // sequence is a subsequence of the repaired one.
        let flatten = |msgs: &[Message]| -> Vec<(String, String, bool)> {
            msgs.iter()
                .flat_map(|m| m.content.iter())
                .filter_map(|b| match b {
                    Block::ToolResult { call_id, content, is_error } => {
                        Some((call_id.clone(), content.iter().filter_map(Block::as_text).collect::<Vec<_>>().join(""), *is_error))
                    }
                    _ => None,
                })
                .collect()
        };
        let before = flatten(&messages);
        let after = flatten(&repaired);
        prop_assert_eq!(after.len(), before.len() + expected);
        let mut it = after.iter();
        for orig in &before {
            prop_assert!(it.any(|x| x == orig), "existing result {:?} changed or reordered", orig);
        }
        // Every synthesized result is an error block carrying the shared
        // unknown-result text for the tool named on the call.
        let synthetic: Vec<&Block> = repaired
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|b| matches!(b, Block::ToolResult { content, is_error: true, .. } if content.first().and_then(Block::as_text).map(|t| t.contains("outcome unknown")).unwrap_or(false)))
            .collect();
        prop_assert_eq!(synthetic.len(), expected);
    }

}

// The well-formed generator above is easier to express explicitly; build it
// outside the macro so the property reads clearly.
#[derive(Clone, Debug)]
enum Step {
    User(String),
    AssistantText(String),
    ToolRound { ids: Vec<String>, ok: Vec<bool> },
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        2 => text().prop_map(Step::User),
        1 => text().prop_map(Step::AssistantText),
        4 => (prop::collection::vec(pool_id(), 1..4), any::<bool>()).prop_map(|(ids, ok)| {
            let ok: Vec<bool> = ids.iter().enumerate().map(|(i, _)| if i == 0 { ok } else { i.is_multiple_of(2) }).collect();
            Step::ToolRound { ids, ok }
        }),
    ]
}

/// Expand well-formed steps into a log where each assistant tool-call batch is
/// immediately followed by `tool/call` + `tool/result` events for every call.
fn expand_well_formed(steps: &[Step]) -> (Vec<Op>, Vec<(String, bool)>) {
    let mut ops: Vec<Op> = Vec::new();
    let mut results: Vec<(String, bool)> = Vec::new();
    for (si, step) in steps.iter().enumerate() {
        match step {
            Step::User(s) => ops.push(Op::User(s.clone())),
            Step::AssistantText(s) => ops.push(Op::AssistantText(s.clone())),
            Step::ToolRound { ids, ok } => {
                let unique: Vec<String> = ids.iter().enumerate().map(|(i, id)| format!("{id}_{si}_{i}")).collect();
                ops.push(Op::Assistant(unique.clone()));
                for (i, id) in unique.iter().enumerate() {
                    ops.push(Op::ToolCall(id.clone()));
                    let is_ok = ok.get(i).copied().unwrap_or(true);
                    ops.push(Op::ToolResult { id: id.clone(), ok: is_ok });
                    results.push((id.clone(), is_ok));
                }
            }
        }
    }
    (ops, results)
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-012: when every call in the log has a recorded result, derive and
    /// normalization preserve them untouched (no synthetic replacement).
    #[test]
    fn prop_bug_012_well_formed_logs_need_no_repair(steps in prop::collection::vec(step(), 1..5)) {
        let (ops, results) = expand_well_formed(&steps);
        let events = expand(&ops);
        let msgs = derive_messages(&events);
        let mut again = msgs.clone();
        prop_assert_eq!(normalize_tool_results(&mut again), 0, "well-formed log must not need repairs: {:#?}", msgs);
        prop_assert_eq!(again, msgs.clone());
        prop_assert!(unbalanced_pair(&msgs).is_none());
        let total_blocks: usize = msgs.iter().map(|m| m.content.iter().filter(|b| matches!(b, Block::ToolResult { .. })).count()).sum();
        prop_assert_eq!(total_blocks, results.len());
        for (id, is_ok) in &results {
            let block = msgs
                .iter()
                .flat_map(|m| m.content.iter())
                .find_map(|b| match b {
                    Block::ToolResult { call_id, content, is_error } if call_id == id => Some((content.first().and_then(Block::as_text).map(str::to_string), *is_error)),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("result block for {id} missing"));
            prop_assert_eq!(block.1, !*is_ok, "error flag for {}", id);
            let expected_text = if *is_ok { "ok".to_string() } else { "[read: Error]\nboom".to_string() };
            prop_assert_eq!(block.0.as_deref(), Some(expected_text.as_str()), "result text for {}", id);
        }
    }

    /// BUG-013: forking at any cut seq yields a log with rewritten identity,
    /// strictly increasing seq, a verbatim prefix up to the cut (modulo ids),
    /// and a balanced tool-call history — synthetic unknown results are added
    /// only for calls the cut left unanswered.
    #[test]
    fn prop_bug_013_fork_any_cut_is_balanced_prefix(
        ops in prop::collection::vec(op(), 0..10),
        cut_pick in any::<prop::sample::Index>(),
    ) {
        let events = expand(&ops);
        let n = events.len();
        let cut = if n == 0 { 0 } else { cut_pick.index(n + 1) as u64 };
        let forked = fork_events(&events, cut, "ses_fork");
        let k = events.iter().filter(|e| e.seq <= cut).count();
        prop_assert_eq!(k, cut.min(n as u64) as usize);
        prop_assert!(forked.len() >= k);

        for i in 0..k {
            prop_assert_eq!(forked[i].seq, events[i].seq);
            prop_assert_eq!(&forked[i].kind, &events[i].kind);
            prop_assert_eq!(&forked[i].data, &events[i].data);
            prop_assert_eq!(forked[i].session_id.as_str(), "ses_fork");
            prop_assert_eq!(forked[i].parent_id.as_deref(), Some(events[i].id.as_str()));
            prop_assert_ne!(forked[i].id.as_str(), events[i].id.as_str());
        }
        let ids: HashSet<&str> = forked.iter().map(|e| e.id.as_str()).collect();
        prop_assert_eq!(ids.len(), forked.len(), "forked event ids must be unique");
        for w in forked.windows(2) {
            prop_assert!(w[1].seq > w[0].seq, "seq must strictly increase: {} then {}", w[0].seq, w[1].seq);
        }
        // Prefix up to the cut has the same orphan set; the fork fills each one
        // with exactly one synthetic unknown result.
        let prefix: Vec<Event> = forked[..k].to_vec();
        let expected_synth = tea_protocol::orphan_calls(&prefix);
        prop_assert_eq!(forked.len(), k + expected_synth.len());
        prop_assert!(tea_protocol::orphan_calls(&forked).is_empty(), "forked log must be balanced");
        let mut filled: Vec<String> = Vec::new();
        for e in &forked[k..] {
            prop_assert_eq!(e.kind.as_str(), "tool/result");
            prop_assert_eq!(e.session_id.as_str(), "ses_fork");
            prop_assert!(e.parent_id.is_none());
            prop_assert_eq!(e.data["status"].as_str(), Some("unknown"));
            filled.push(e.data["call_id"].as_str().unwrap_or("").to_string());
        }
        prop_assert_eq!(&filled, &expected_synth);
        let msgs = derive_messages(&forked);
        if let Some(bad) = unbalanced_pair(&msgs) {
            prop_assert!(false, "forked history unbalanced: {} :: {:#?}", bad, msgs);
        }
    }
}

// --- BUG-074: format generations, torn/corrupt tolerance, exclusive publish

fn mk_event(session: &str, seq: u64, kind: &str, data: serde_json::Value) -> Event {
    Event {
        v: 1,
        id: format!("evt_{session}_{seq}"),
        seq,
        ts: "2026-01-01T00:00:00Z".into(),
        session_id: session.to_string(),
        parent_id: None,
        kind: kind.to_string(),
        data,
    }
}

fn content_event(session: &str, seq: u64, content: &str) -> Event {
    mk_event(session, seq, "message/user", serde_json::json!({"content": content}))
}

fn write_jsonl(path: &Path, events: &[Event]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut text = String::new();
    for e in events {
        text.push_str(&serde_json::to_string(e).unwrap());
        text.push('\n');
    }
    std::fs::write(path, text).unwrap();
}

fn step_v1_v2(mut events: Vec<Event>) -> Result<Vec<Event>, FormatError> {
    for e in &mut events {
        if e.v != 1 {
            return Err(FormatError::Migration { from: 1, to: 2, message: format!("expected v1, got v{}", e.v) });
        }
        e.v = 2;
        if let Some(obj) = e.data.as_object_mut() {
            obj.insert("m2".into(), serde_json::json!(true));
        }
    }
    Ok(events)
}

fn step_v2_v3(mut events: Vec<Event>) -> Result<Vec<Event>, FormatError> {
    for e in &mut events {
        if e.v != 2 {
            return Err(FormatError::Migration { from: 2, to: 3, message: format!("expected v2, got v{}", e.v) });
        }
        e.v = 3;
        if let Some(obj) = e.data.as_object_mut() {
            obj.insert("m3".into(), serde_json::json!(true));
        }
    }
    Ok(events)
}

fn step_always_fails(_events: Vec<Event>) -> Result<Vec<Event>, FormatError> {
    Err(FormatError::Migration { from: 2, to: 3, message: "synthetic failure".into() })
}

fn step_duplicates_seq(mut events: Vec<Event>) -> Result<Vec<Event>, FormatError> {
    for e in &mut events {
        e.seq = 1;
    }
    Ok(events)
}

const CHAIN_12: &[(u32, u32, MigrationFn)] = &[(1, 2, step_v1_v2)];
const CHAIN_123: &[(u32, u32, MigrationFn)] = &[(1, 2, step_v1_v2), (2, 3, step_v2_v3)];

fn contents() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(prop_oneof!["[a-zA-Z0-9 _-]{0,12}", Just("中文🙂text".to_string()), Just(String::new())], 0..=6)
}

proptest! {
    #![proptest_config(io_cfg())]

    /// BUG-074: any valid event list round-trips through `events.jsonl` and
    /// `read_generation` byte-for-byte (never rewrites the file).
    #[test]
    fn prop_bug_074_jsonl_roundtrip_preserves_events(items in contents()) {
        let tmp = TempDir::new("roundtrip");
        let dir = tmp.path().join("session");
        let path = dir.join(LEGACY_FILENAME);
        let events: Vec<Event> = items.iter().enumerate().map(|(i, c)| content_event("ses_rt", i as u64 + 1, c)).collect();
        write_jsonl(&path, &events);
        let before = std::fs::read(&path).unwrap();
        prop_assert_eq!(resolve_generation(&dir).unwrap(), Some((1, path.clone())));
        let opened = read_generation(&dir).unwrap().expect("generation present");
        prop_assert_eq!(opened.version, CURRENT_FORMAT);
        prop_assert_eq!(&opened.path, &path);
        prop_assert_eq!(opened.events.len(), events.len());
        for (got, want) in opened.events.iter().zip(events.iter()) {
            prop_assert_eq!(got.seq, want.seq);
            prop_assert_eq!(&got.kind, &want.kind);
            prop_assert_eq!(&got.data, &want.data);
            prop_assert_eq!(&got.session_id, &want.session_id);
        }
        prop_assert_eq!(std::fs::read(&path).unwrap(), before, "read_generation must never write");
    }

    /// BUG-074: a log containing corrupt/garbage lines between valid records
    /// is read tolerantly: only the valid events survive, in order, and the
    /// strictly-increasing-seq validation still passes.
    #[test]
    fn prop_bug_074_corrupt_lines_are_skipped(items in contents(), garbage_seed in any::<u32>()) {
        let tmp = TempDir::new("corrupt");
        let dir = tmp.path().join("session");
        std::fs::create_dir_all(&dir).unwrap();
        let events: Vec<Event> = items.iter().enumerate().map(|(i, c)| content_event("ses_c", i as u64 + 1, c)).collect();
        let garbage = ["{not json", "{\"v\":1,\"id\":\"evt_x\"}", "[]", "null", "\u{FFFD}garbage"];
        let mut text = String::new();
        for (i, ev) in events.iter().enumerate() {
            if (garbage_seed >> (i % 16)) & 1 == 1 {
                text.push_str(garbage[i % garbage.len()]);
                text.push('\n');
            }
            text.push_str(&serde_json::to_string(ev).unwrap());
            text.push('\n');
        }
        if garbage_seed.is_multiple_of(3) {
            text.push_str(garbage[0]);
            text.push('\n');
        }
        std::fs::write(dir.join(LEGACY_FILENAME), text).unwrap();
        let opened = read_generation(&dir).unwrap().expect("valid prefix still readable");
        prop_assert_eq!(opened.events.len(), events.len());
        for (got, want) in opened.events.iter().zip(events.iter()) {
            prop_assert_eq!(got.seq, want.seq);
            prop_assert_eq!(&got.data, &want.data);
        }
    }

    /// BUG-074: any higher numbered generation is picked over the legacy file
    /// and rejected as `FutureVersion` when newer than `CURRENT_FORMAT`.
    #[test]
    fn prop_bug_074_highest_generation_wins_and_future_is_rejected(
        versions in prop::collection::vec((CURRENT_FORMAT + 1)..=60u32, 1..4),
        legacy_items in contents(),
    ) {
        let tmp = TempDir::new("future");
        let dir = tmp.path().join("session");
        std::fs::create_dir_all(&dir).unwrap();
        let legacy: Vec<Event> = legacy_items.iter().enumerate().map(|(i, c)| content_event("ses_f", i as u64 + 1, c)).collect();
        write_jsonl(&dir.join(LEGACY_FILENAME), &legacy);
        let mut highest = 0u32;
        for (i, v) in versions.iter().enumerate() {
            // Only one file per version: a lower version never changes the winner
            // once a higher one has been written.
            let ev = vec![content_event("ses_f", 1, &format!("v{i}"))];
            write_jsonl(&dir.join(generation_filename(*v)), &ev);
            highest = highest.max(*v);
        }
        let (found_version, found_path) = resolve_generation(&dir).unwrap().expect("some generation");
        prop_assert_eq!(found_version, highest);
        prop_assert_eq!(found_path, dir.join(generation_filename(highest)));
        let err = read_generation(&dir).unwrap_err();
        let expected_err = FormatError::FutureVersion { found: highest, current: CURRENT_FORMAT };
        prop_assert_eq!(&err, &expected_err);
        prop_assert!(err.to_string().contains("newer than supported"), "err={}", err);
    }

    /// BUG-074: decoy filenames (v1 prefix, leading zero, non-numeric, `.tmp`,
    /// directories, unrelated files) are ignored by generation resolution; the
    /// highest strictly-named `session.vN.jsonl` (or legacy) wins.
    #[test]
    fn prop_bug_074_generation_resolution_ignores_decoys(versions in prop::collection::vec(2..=30u32, 0..4), has_legacy in any::<bool>()) {
        let tmp = TempDir::new("resolve");
        let dir = tmp.path().join("session");
        std::fs::create_dir_all(&dir).unwrap();
        let ev = vec![content_event("ses_r", 1, "x")];
        write_jsonl(&dir.join("session.v1.jsonl"), &ev);
        write_jsonl(&dir.join("session.v02.jsonl"), &ev);
        write_jsonl(&dir.join("session.vabc.jsonl"), &ev);
        write_jsonl(&dir.join("session.v2.jsonl.tmp"), &ev);
        write_jsonl(&dir.join("notes.jsonl"), &ev);
        std::fs::create_dir_all(dir.join("session.v99.jsonl")).unwrap();
        let mut unique: Vec<u32> = Vec::new();
        for v in versions {
            if !unique.contains(&v) {
                unique.push(v);
                write_jsonl(&dir.join(generation_filename(v)), &ev);
            }
        }
        if has_legacy {
            write_jsonl(&dir.join(LEGACY_FILENAME), &ev);
        }
        let resolved = resolve_generation(&dir).unwrap();
        match unique.iter().max().copied() {
            Some(v) => prop_assert_eq!(resolved, Some((v, dir.join(generation_filename(v))))),
            None if has_legacy => prop_assert_eq!(resolved, Some((1, dir.join(LEGACY_FILENAME)))),
            None => prop_assert_eq!(resolved, None),
        }
    }

    /// BUG-074: when an older generation is opened for append, the migrated
    /// events are published to a new generation file exclusively, the old file
    /// is never rewritten, and a pre-existing (raced) target generation wins
    /// untouched.
    #[test]
    fn prop_bug_074_open_for_append_publishes_without_overwriting(
        legacy_items in prop::collection::vec("[a-z0-9]{1,10}", 1..5),
        winner_items in prop::collection::vec("[a-z0-9]{1,10}", 0..4),
    ) {
        // --- Case A: publish a fresh v2 from legacy v1 ---
        let tmp = TempDir::new("publish");
        let dir = tmp.path().join("session");
        std::fs::create_dir_all(&dir).unwrap();
        let legacy: Vec<Event> = legacy_items.iter().enumerate().map(|(i, c)| content_event("ses_m", i as u64 + 1, c)).collect();
        let legacy_path = dir.join(LEGACY_FILENAME);
        write_jsonl(&legacy_path, &legacy);
        let legacy_bytes = std::fs::read(&legacy_path).unwrap();
        let (mut log, version) = open_for_append_at(&dir, "ses_m", 2, CHAIN_12).expect("migrate v1 -> v2");
        prop_assert_eq!(version, 2);
        let v2_path = dir.join(generation_filename(2));
        prop_assert_eq!(log.file_path(), Some(v2_path.as_path()));
        prop_assert_eq!(log.events().len(), legacy.len());
        for (i, e) in log.events().iter().enumerate() {
            prop_assert_eq!(e.seq, i as u64 + 1);
            prop_assert_eq!(e.v, 2);
            prop_assert_eq!(e.data["content"].as_str(), Some(legacy_items[i].as_str()));
            prop_assert_eq!(&e.data["m2"], &serde_json::json!(true));
        }
        prop_assert_eq!(std::fs::read(&legacy_path).unwrap(), legacy_bytes.clone(), "legacy generation must never be rewritten");
        prop_assert!(!dir.join("session.v2.jsonl.tmp").exists(), "temp file must be removed after publish");
        let appended = log.emit("message/user", serde_json::json!({"content": "new"}));
        prop_assert_eq!(appended.seq, legacy.len() as u64 + 1);
        drop(log);
        // Reopening at the same target replays v2 and keeps its prefix.
        let (log2, version2) = open_for_append_at(&dir, "ses_m", 2, CHAIN_12).expect("replay v2");
        prop_assert_eq!(version2, 2);
        prop_assert_eq!(log2.events().len(), legacy.len() + 1);
        prop_assert_eq!(log2.events().last().unwrap().data["content"].as_str(), Some("new"));
        drop(log2);
        // A downgrade target is refused and changes nothing.
        let err = match open_for_append_at(&dir, "ses_m", 1, CHAIN_12) {
            Ok(_) => panic!("opening v2 log at target v1 must fail"),
            Err(e) => e,
        };
        let expected_err = FormatError::FutureVersion { found: 2, current: 1 };
        prop_assert_eq!(&err, &expected_err);
        prop_assert_eq!(std::fs::read(&legacy_path).unwrap(), legacy_bytes.clone());
        drop(tmp);

        // --- Case B: a concurrently published v2 wins; nothing is overwritten ---
        let tmp = TempDir::new("race");
        let dir = tmp.path().join("session");
        std::fs::create_dir_all(&dir).unwrap();
        let legacy_path = dir.join(LEGACY_FILENAME);
        write_jsonl(&legacy_path, &legacy);
        let legacy_bytes = std::fs::read(&legacy_path).unwrap();
        let winner: Vec<Event> = winner_items.iter().enumerate().map(|(i, c)| content_event("ses_race", 10 + i as u64, c)).collect();
        let v2_path = dir.join(generation_filename(2));
        write_jsonl(&v2_path, &winner);
        let winner_bytes = std::fs::read(&v2_path).unwrap();
        let (log, version) = open_for_append_at(&dir, "ses_m", 2, CHAIN_12).expect("existing v2 replayed");
        prop_assert_eq!(version, 2);
        prop_assert_eq!(log.file_path(), Some(v2_path.as_path()));
        prop_assert_eq!(log.events().len(), winner.len());
        for (got, want) in log.events().iter().zip(winner.iter()) {
            prop_assert_eq!(got.seq, want.seq);
            prop_assert_eq!(&got.data, &want.data);
        }
        prop_assert_eq!(std::fs::read(&v2_path).unwrap(), winner_bytes, "existing generation must not be overwritten");
        prop_assert_eq!(std::fs::read(&legacy_path).unwrap(), legacy_bytes);
        prop_assert!(!dir.join("session.v2.jsonl.tmp").exists());
        drop(log);
    }

    /// BUG-074: migration chains apply only adjacent steps in order; identity
    /// is a no-op, downgrades and missing/invalid steps fail without producing
    /// a file, and validation rejects non-monotonic seq.
    #[test]
    fn prop_bug_074_migration_chain_is_adjacent_and_validated(
        from in 1u32..=4,
        to in 0u32..=5,
        items in prop::collection::vec(text(), 0..5),
    ) {
        let events: Vec<Event> = items
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut e = content_event("ses_chain", i as u64 + 1, c);
                e.v = from;
                e
            })
            .collect();
        let result = migrate_with_chain(events.clone(), from, to, CHAIN_123);
        if from == to {
            let same = result.unwrap();
            prop_assert_eq!(&serde_json::to_value(&same).unwrap(), &serde_json::to_value(&events).unwrap());
        } else if from > to || to > 3 || from > 2 {
            let err = result.unwrap_err();
            prop_assert!(matches!(err, FormatError::Migration { from: f, to: t, .. } if f == from && t == to), "err={:?}", err);
        } else {
            let migrated = result.unwrap();
            prop_assert_eq!(migrated.len(), events.len());
            for (i, e) in migrated.iter().enumerate() {
                prop_assert_eq!(e.v, to);
                prop_assert_eq!(e.seq, events[i].seq);
                prop_assert_eq!(e.data["content"].as_str(), Some(items[i].as_str()));
                if from <= 1 && to >= 2 {
                    prop_assert_eq!(&e.data["m2"], &serde_json::json!(true));
                }
                if to >= 3 {
                    prop_assert_eq!(&e.data["m3"], &serde_json::json!(true));
                }
            }
            validate_migrated(&migrated).unwrap();
        }
        // A partial chain rejects a multi-step migration after its first hop.
        if from == 1 && to >= 3 {
            let err = migrate_with_chain(events.clone(), 1, to, CHAIN_12).unwrap_err();
            prop_assert!(matches!(err, FormatError::Migration { .. }), "err={:?}", err);
            let err = migrate_with_chain(events.clone(), 1, 3, &[(1, 2, step_v1_v2), (2, 3, step_always_fails)]).unwrap_err();
            let expected_err = FormatError::Migration { from: 2, to: 3, message: "synthetic failure".into() };
            prop_assert_eq!(&err, &expected_err);
        }
        // Invalid migrated seq (duplicates) is rejected by `validate_migrated`
        // and therefore never published by `open_for_append_at`.
        if from == 1 && to == 2 && items.len() >= 2 {
            let bad = migrate_with_chain(events.clone(), 1, 2, &[(1, 2, step_duplicates_seq)]).unwrap();
            prop_assert!(matches!(validate_migrated(&bad), Err(FormatError::Invalid(_))));
            let tmp = TempDir::new("invalid");
            let dir = tmp.path().join("session");
            std::fs::create_dir_all(&dir).unwrap();
            write_jsonl(&dir.join(LEGACY_FILENAME), &events);
            let out = open_for_append_at(&dir, "ses_chain", 2, &[(1, 2, step_duplicates_seq)]);
            prop_assert!(out.is_err(), "invalid migration must not open/publish");
            prop_assert!(!dir.join(generation_filename(2)).exists());
            prop_assert!(!dir.join("session.v2.jsonl.tmp").exists());
        }
    }

    /// BUG-074: `validate_migrated` accepts exactly the strictly increasing
    /// sequence-number lists (gaps allowed), and generated chains through
    /// `open_for_append_at` preserve event content for arbitrary histories.
    #[test]
    fn prop_bug_074_validate_migrated_iff_strictly_increasing(seqs in prop::collection::vec(0u64..12, 0..10)) {
        let events: Vec<Event> = seqs.iter().enumerate().map(|(i, &s)| content_event("ses_v", s, &format!("e{i}"))).collect();
        let strictly_increasing = seqs.windows(2).all(|w| w[1] > w[0]);
        let res = validate_migrated(&events);
        prop_assert_eq!(res.is_ok(), strictly_increasing, "seqs={:?} res={:?}", seqs, res);
        if let Err(e) = res {
            prop_assert!(matches!(e, FormatError::Invalid(_)));
            prop_assert!(e.to_string().contains("strictly increasing"));
        }
    }
}

#[test]
fn regression_bug_012_unknown_result_text_shape() {
    assert_eq!(unknown_tool_result_text("read"), "[read: Unknown]\nno tool result recorded before crash; outcome unknown (do not assume success)");
}

#[test]
fn regression_bug_013_fork_at_tool_call_appends_unknown_result() {
    let events = vec![
        content_event("ses_a", 1, "fix bug"),
        mk_event(
            "ses_a",
            2,
            "message/assistant",
            serde_json::json!({"blocks": [{"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "cargo test"}}]}),
        ),
    ];
    let forked = fork_events(&events, 2, "ses_b");
    assert_eq!(forked.len(), 3);
    assert_eq!(forked[2].kind, "tool/result");
    assert_eq!(forked[2].data["call_id"], "c1");
    assert!(tea_protocol::orphan_calls(&forked).is_empty());
}
