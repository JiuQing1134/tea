//! Property tests for the event log (BUG-011 orphan detection, BUG-054 sticky
//! write-error semantics and torn-tail replay).
//!
//! Uses a per-case RAII temp dir (PID + nanos + atomic counter) and the public
//! `tea_protocol::event` API only.

use proptest::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_protocol::{orphan_calls, Event, EventLog, Message, ToolResult, UNKNOWN_RESULT_PREVIEW};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-protocol-props-{tag}-{}-{nanos}-{n}", std::process::id()));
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

/// Write a temp fixture, retrying briefly on transient Windows sharing errors
/// (antivirus/indexers can hold a freshly-created file for a few ms).
fn write_retry(path: &Path, bytes: &[u8]) {
    for attempt in 0..5 {
        match std::fs::write(path, bytes) {
            Ok(()) => return,
            Err(e) if attempt == 4 => panic!("write {}: {e}", path.display()),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
}

fn pool_id() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["c0", "c1", "c2", "c3", "c4"]).prop_map(|s| s.to_string())
}

/// One generated log operation; expanded to events by [`expand_ops`].
#[derive(Clone, Debug)]
enum Op {
    User,
    Assistant(Vec<String>),
    ToolCall(String),
    ToolResult(String),
    Snapshot { calls: Vec<String>, results: Vec<String> },
}

fn gen_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        1 => Just(Op::User),
        4 => prop::collection::vec(pool_id(), 0..3).prop_map(Op::Assistant),
        4 => pool_id().prop_map(Op::ToolCall),
        4 => pool_id().prop_map(Op::ToolResult),
        1 => (prop::collection::vec(pool_id(), 0..3), prop::collection::vec(pool_id(), 0..3))
            .prop_map(|(calls, results)| Op::Snapshot { calls, results }),
    ]
}

fn snapshot_messages(calls: &[String], results: &[String]) -> Vec<Message> {
    let mut msgs = Vec::new();
    if !calls.is_empty() {
        let blocks = calls.iter().map(|id| tea_protocol::Block::ToolCall { id: id.clone(), name: "read".into(), arguments: serde_json::json!({}) }).collect();
        msgs.push(Message::assistant(blocks));
    }
    if !results.is_empty() {
        let blocks = results
            .iter()
            .map(|id| tea_protocol::Block::ToolResult { call_id: id.clone(), content: vec![tea_protocol::Block::text("ok")], is_error: false })
            .collect();
        msgs.push(Message::user_blocks(blocks));
    }
    msgs
}

fn expand_ops(ops: &[Op]) -> Vec<Event> {
    let mut events = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let seq = i as u64 + 1;
        let (kind, data) = match op {
            Op::User => ("message/user", serde_json::json!({"content": "hi"})),
            Op::Assistant(ids) => {
                let mut blocks = vec![serde_json::json!({"type": "text", "text": "working"})];
                for id in ids {
                    blocks.push(serde_json::json!({"type": "tool_call", "id": id, "name": "read", "arguments": {}}));
                }
                ("message/assistant", serde_json::json!({"blocks": blocks}))
            }
            Op::ToolCall(id) => ("tool/call", serde_json::json!({"call_id": id, "name": "read", "args": {}})),
            Op::ToolResult(id) => ("tool/result", serde_json::to_value(ToolResult::ok(id, "ok")).unwrap()),
            Op::Snapshot { calls, results } => {
                let msgs = snapshot_messages(calls, results);
                ("context/snapshot", serde_json::json!({"messages": msgs, "reason": "manual"}))
            }
        };
        events.push(Event {
            v: 1,
            id: format!("evt_{seq}"),
            seq,
            ts: "2026-01-01T00:00:00Z".into(),
            session_id: "ses_prop".into(),
            parent_id: None,
            kind: kind.into(),
            data,
        });
    }
    events
}

/// Independent reference scan: from the last `context/snapshot` onward (or the
/// whole log), a call id is orphaned iff it appears as a call
/// (`message/assistant` tool_call block, `tool/call`, or a snapshot message's
/// `ToolCall`) and never appears as a `tool/result` (event or snapshot
/// `ToolResult`); order = first appearance.
fn reference_orphans(events: &[Event]) -> Vec<String> {
    let start = events.iter().rposition(|e| e.kind == "context/snapshot");
    let slice = match start {
        Some(i) => &events[i..],
        None => events,
    };
    let mut calls: Vec<String> = Vec::new();
    let mut results: HashSet<String> = HashSet::new();
    let mut note_call = |id: &str| {
        if !calls.iter().any(|c| c == id) {
            calls.push(id.to_string());
        }
    };
    for e in slice {
        match e.kind.as_str() {
            "message/assistant" => {
                for b in e.data["blocks"].as_array().into_iter().flatten() {
                    if b["type"] == "tool_call" {
                        if let Some(id) = b["id"].as_str() {
                            note_call(id);
                        }
                    }
                }
            }
            "tool/call" => {
                if let Some(id) = e.data["call_id"].as_str() {
                    note_call(id);
                }
            }
            "tool/result" => {
                if let Some(id) = e.data["call_id"].as_str() {
                    results.insert(id.to_string());
                }
            }
            "context/snapshot" => {
                for m in e.data["messages"].as_array().into_iter().flatten() {
                    let Ok(msg) = serde_json::from_value::<Message>(m.clone()) else { continue };
                    for b in msg.content {
                        match b {
                            tea_protocol::Block::ToolCall { id, .. } => note_call(&id),
                            tea_protocol::Block::ToolResult { call_id, .. } => {
                                results.insert(call_id);
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    calls.into_iter().filter(|c| !results.contains(c)).collect()
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-011: `orphan_calls` agrees with the reference scan for arbitrary
    /// mixes of assistant tool_call blocks, tool/call, tool/result and
    /// context/snapshot events.
    #[test]
    fn prop_bug_011_orphan_calls_matches_reference(ops in prop::collection::vec(gen_op(), 0..12)) {
        let events = expand_ops(&ops);
        let got = orphan_calls(&events);
        let want = reference_orphans(&events);
        prop_assert_eq!(&got, &want);
        for id in &got {
            prop_assert!(events.iter().any(|e| e.data["call_id"] == id.as_str() || serde_json::to_string(&e.data).unwrap_or_default().contains(id)), "orphan {id} must have been called");
        }
    }
}

#[test]
fn prop_bug_011_mark_orphans_unknown_balances_log() {
    let cfg = ProptestConfig { cases: 64, ..ProptestConfig::default() };
    let mut runner = proptest::test_runner::TestRunner::new(cfg);
    let strategy = prop::collection::vec(gen_op(), 0..12);
    runner
        .run(&strategy, |ops| {
            let mut log = EventLog::new("ses_prop");
            for op in &ops {
                match op {
                    Op::User => {
                        log.emit("message/user", serde_json::json!({"content": "hi"}));
                    }
                    Op::Assistant(ids) => {
                        let mut blocks = vec![serde_json::json!({"type": "text", "text": "working"})];
                        for id in ids {
                            blocks.push(serde_json::json!({"type": "tool_call", "id": id, "name": "read", "arguments": {}}));
                        }
                        log.emit("message/assistant", serde_json::json!({"blocks": blocks}));
                    }
                    Op::ToolCall(id) => {
                        log.emit("tool/call", serde_json::json!({"call_id": id, "name": "read", "args": {}}));
                    }
                    Op::ToolResult(id) => {
                        log.emit("tool/result", serde_json::to_value(ToolResult::ok(id, "ok")).unwrap());
                    }
                    Op::Snapshot { calls, results } => {
                        log.emit("context/snapshot", serde_json::json!({"messages": snapshot_messages(calls, results), "reason": "manual"}));
                    }
                }
            }
            let before = log.orphan_calls();
            prop_assert_eq!(&before, &reference_orphans(log.events()));
            let total_before = log.len();
            let marked = log.mark_orphans_unknown();
            prop_assert_eq!(&marked, &before);
            prop_assert_eq!(log.len(), total_before + marked.len());
            prop_assert!(log.orphan_calls().is_empty(), "after marking, no call may remain orphaned");
            // Seq stays contiguous 1..=len.
            let seqs: Vec<u64> = log.events().iter().map(|e| e.seq).collect();
            prop_assert_eq!(seqs, (1..=log.len() as u64).collect::<Vec<_>>());
            // Within the scope after the latest snapshot, each previously
            // orphaned id now has exactly one result event, and it is the
            // synthetic unknown result. (An older result before a snapshot is
            // superseded by the snapshot and stays untouched.)
            let scope_start = log.events().iter().rposition(|e| e.kind == "context/snapshot").unwrap_or(0);
            for id in &marked {
                let results: Vec<&Event> =
                    log.events()[scope_start..].iter().filter(|e| e.kind == "tool/result" && e.data["call_id"].as_str() == Some(id.as_str())).collect();
                prop_assert_eq!(results.len(), 1, "orphan {} must get exactly one in-scope result", id);
                prop_assert_eq!(results[0].data["status"].as_str(), Some("unknown"));
                prop_assert_eq!(results[0].data["preview"].as_str(), Some(UNKNOWN_RESULT_PREVIEW));
            }
            // Calling it again is a no-op.
            let again = log.mark_orphans_unknown();
            prop_assert!(again.is_empty());
            prop_assert_eq!(log.len(), total_before + marked.len());
            Ok(())
        })
        .unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() })]

    /// BUG-054: a durable append failure at any event index is recorded once,
    /// stays sticky even after the filesystem recovers, and leaves the on-disk
    /// prefix contiguous (`seq` 1..=j, replayed cleanly).
    #[test]
    fn prop_bug_054_append_failure_is_sticky_from_any_index(j in 0usize..6, k in 1usize..6) {
        let tmp = TempDir::new("sticky");
        let path = tmp.path().join("events.jsonl");
        let mut log = EventLog::with_file("ses_fault", &path).unwrap();
        for i in 0..j {
            log.emit("message/user", serde_json::json!({"content": format!("before {i}")}));
        }
        prop_assert!(log.write_error().is_none());

        let saved = tmp.path().join("saved.jsonl");
        if j == 0 {
            std::fs::create_dir(&path).unwrap();
        } else {
            std::fs::rename(&path, &saved).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
        for i in 0..k {
            log.emit("message/user", serde_json::json!({"content": format!("after {i}")}));
        }
        let err = log.write_error().expect("write error must be recorded").to_string();
        prop_assert!(err.contains(&format!("cannot append event {}", j + 1)), "err={}", err);
        prop_assert_eq!(log.len(), j + k, "in-memory events stay available for diagnostics");
        let seqs: Vec<u64> = log.events().iter().map(|e| e.seq).collect();
        prop_assert_eq!(seqs, (1..=(j + k) as u64).collect::<Vec<_>>());

        // Restore writable storage: the sticky error must NOT clear and the
        // later event must NOT be appended out of order.
        std::fs::remove_dir(&path).unwrap();
        if j > 0 {
            std::fs::rename(&saved, &path).unwrap();
        }
        log.emit("message/user", serde_json::json!({"content": "after recovery"}));
        prop_assert_eq!(log.write_error(), Some(err.as_str()));
        prop_assert_eq!(log.len(), j + k + 1);
        if j > 0 {
            let on_disk = std::fs::read_to_string(&path).unwrap();
            prop_assert_eq!(on_disk.lines().count(), j, "only the pre-failure prefix is durable");
            prop_assert!(!on_disk.contains("after recovery"));
            drop(log);
            let replayed = EventLog::replay(&path).unwrap();
            prop_assert_eq!(replayed.len(), j);
            prop_assert!(replayed.write_error().is_none());
            prop_assert!(replayed.orphan_calls().is_empty());
            let seqs: Vec<u64> = replayed.events().iter().map(|e| e.seq).collect();
            prop_assert_eq!(seqs, (1..=j as u64).collect::<Vec<_>>());
        } else {
            drop(log);
            prop_assert!(!path.exists(), "nothing may be written after an event-1 failure");
        }
    }

    /// BUG-054: replaying any byte prefix of a JSONL log yields exactly the
    /// complete records (never a torn record, never a panic), repairs the torn
    /// tail with a newline, and continues `seq` right after the valid prefix.
    #[test]
    fn prop_bug_054_replay_torn_tail_is_contiguous_prefix(
        contents in prop::collection::vec(
            prop_oneof!["[a-zA-Z0-9 _-]{0,12}", Just("中文🙂data".to_string()), Just(String::new())],
            0..=6,
        ),
        line_idx in any::<prop::sample::Index>(),
        frac in prop_oneof![Just(0.0f64), Just(1.0f64), Just(0.5f64), 0.0f64..=1.0f64],
    ) {
        let mut events = Vec::new();
        let mut line_starts: Vec<usize> = Vec::new();
        let mut line_json: Vec<String> = Vec::new();
        let mut full = Vec::new();
        for (i, content) in contents.iter().enumerate() {
            let ev = Event {
                v: 1,
                id: format!("evt_{}", i + 1),
                seq: i as u64 + 1,
                ts: "2026-01-01T00:00:00Z".into(),
                session_id: "ses_torn".into(),
                parent_id: None,
                kind: "message/user".into(),
                data: serde_json::json!({"content": content}),
            };
            let json = serde_json::to_string(&ev).unwrap();
            line_starts.push(full.len());
            line_json.push(json.clone());
            full.extend_from_slice(json.as_bytes());
            full.push(b'\n');
            events.push(ev);
        }
        let n = events.len();
        let cut = if n == 0 {
            0
        } else {
            let li = line_idx.index(n);
            let li = li.min(n - 1);
            let start = line_starts[li];
            let end = start + line_json[li].len() + 1; // include the newline
            let len = end - start;
            (start + ((len as f64) * frac).round() as usize).min(full.len())
        };

        // Expected: every record whose terminating newline is inside the prefix,
        // plus the final record if the cut lands exactly on its closing `}`.
        let mut expected_len = 0usize;
        let mut pos = 0usize;
        for (i, json) in line_json.iter().enumerate() {
            let line_end = pos + json.len() + 1;
            if line_end <= cut {
                expected_len = i + 1;
            }
            pos = line_end;
        }
        if expected_len < n {
            let start = line_starts[expected_len];
            if cut > start && full[start..cut] == *line_json[expected_len].as_bytes() {
                expected_len += 1;
            }
        }

        let tmp = TempDir::new("torn");
        let path = tmp.path().join("events.jsonl");
        write_retry(&path, &full[..cut]);

        let replayed = EventLog::replay(&path).unwrap();
        prop_assert_eq!(replayed.len(), expected_len);
        for (got, want) in replayed.events().iter().zip(events.iter()) {
            prop_assert_eq!(got.seq, want.seq);
            prop_assert_eq!(&got.data, &want.data);
        }
        let seqs: Vec<u64> = replayed.events().iter().map(|e| e.seq).collect();
        prop_assert_eq!(seqs, (1..=expected_len as u64).collect::<Vec<_>>());
        if cut > 0 {
            let bytes = std::fs::read(&path).unwrap();
            prop_assert!(bytes.ends_with(b"\n"), "replay must terminate a torn tail with a newline");
        }
        drop(replayed);
        let mut again = EventLog::replay(&path).unwrap();
        prop_assert_eq!(again.len(), expected_len);
        let next = again.emit("turn/ended", serde_json::json!({"outcome": "finished"}));
        prop_assert_eq!(next.seq, expected_len as u64 + 1, "seq continues after the valid prefix");
    }
}
