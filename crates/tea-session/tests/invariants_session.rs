//! Property tests for session projection invariants (INV-R-05, -13, -14, -15,
//! -17 helpers). No proptest-regressions files are persisted.

use proptest::prelude::*;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_protocol::{Block, Event, Message, Role, ToolResult, ToolStatus};
use tea_session::{derive_messages, fork_events, normalize_tool_results, unknown_tool_result_text};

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
        let path = std::env::temp_dir().join(format!("tea-session-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn ev(seq: u64, kind: &str, data: serde_json::Value) -> Event {
    Event { v: 1, id: format!("e{seq}"), seq, ts: "2026-01-01T00:00:00Z".into(), session_id: "ses_prop".into(), parent_id: None, kind: kind.into(), data }
}

/// Assert every assistant `ToolCall` is answered by a `ToolResult` for the
/// same id in the immediately following user message.
fn assert_pairs_balanced(messages: &[Message], what: &str) {
    for (i, m) in messages.iter().enumerate() {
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
        let next = messages.get(i + 1).unwrap_or_else(|| panic!("{what}: assistant tool_call at #{i} has no following message"));
        assert_eq!(next.role, Role::User, "{what}: tool results must follow in a user message (index {i})");
        let result_ids: Vec<&str> = next
            .content
            .iter()
            .filter_map(|b| match b {
                Block::ToolResult { call_id, .. } => Some(call_id.as_str()),
                _ => None,
            })
            .collect();
        for id in calls {
            assert!(result_ids.contains(&id), "{what}: tool call `{id}` has no matching result in next message (got {result_ids:?})");
        }
    }
}

// ---------------------------------------------------------------------------
// INV-R-13 / normalize_tool_results: idempotent, complete, one result per call.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Blk {
    Text,
    Call(u8),
    Result(u8),
}

/// Role-consistent blocks: only assistant messages carry `Call` blocks and
/// only user messages carry `Result` blocks, matching kernel-produced history.
fn blk_strategy(assistant: bool) -> BoxedStrategy<Blk> {
    if assistant {
        prop_oneof![Just(Blk::Text), (0u8..4).prop_map(Blk::Call)].boxed()
    } else {
        prop_oneof![Just(Blk::Text), (0u8..4).prop_map(Blk::Result)].boxed()
    }
}

fn role_msg_strategy() -> impl Strategy<Value = (bool, Vec<Blk>)> {
    any::<bool>().prop_flat_map(|assistant| (Just(assistant), prop::collection::vec(blk_strategy(assistant), 0..4)))
}

fn build_message(role: Role, blocks: &[Blk]) -> Message {
    let content: Vec<Block> = blocks
        .iter()
        .map(|b| match b {
            Blk::Text => Block::text("t"),
            Blk::Call(i) => Block::ToolCall { id: format!("c{i}"), name: "read".into(), arguments: serde_json::json!({}) },
            Blk::Result(i) => Block::ToolResult { call_id: format!("c{i}"), content: vec![Block::text("r")], is_error: false },
        })
        .collect();
    Message { role, content, usage: None }
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_normalize_tool_results_is_idempotent_and_complete(
        msgs in prop::collection::vec(role_msg_strategy(), 0..12),
    ) {
        let mut messages: Vec<Message> = msgs
            .iter()
            .map(|(assistant, b)| build_message(if *assistant { Role::Assistant } else { Role::User }, b))
            .collect();
        let total_calls: usize = messages.iter().map(|m| m.content.iter().filter(|b| matches!(b, Block::ToolCall { .. })).count()).sum();
        let first = normalize_tool_results(&mut messages);
        prop_assert!(first <= total_calls, "synthesized {first} results for {total_calls} calls");
        let after_first = messages.clone();
        let second = normalize_tool_results(&mut messages);
        prop_assert_eq!(second, 0, "normalize must be idempotent");
        prop_assert_eq!(&messages, &after_first, "second normalize must not change messages");
        assert_pairs_balanced(&messages, "normalize_tool_results");
        // Every tool result for a missing call is an error with the shared unknown shape.
        for m in &messages {
            for b in &m.content {
                if let Block::ToolResult { call_id, content, is_error } = b {
                    if let Some(text) = content.first().and_then(|c| c.as_text()) {
                        if text.starts_with("[") && text.contains(": Unknown]") {
                            prop_assert!(*is_error);
                            let name = text.trim_start_matches('[').split(':').next().unwrap_or("tool");
                            let expected = unknown_tool_result_text(name);
                            prop_assert_eq!(text, expected.as_str());
                            prop_assert!(!call_id.is_empty());
                        }
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // INV-R-13 / INV-R-14 / INV-R-05: derive_messages output is always
    // protocol-paired, deterministic and already normalized.
    // -----------------------------------------------------------------------

    #[test]
    fn prop_derive_messages_is_paired_deterministic_and_normalized(ops in prop::collection::vec(ev_op_strategy(), 0..28)) {
        let events = build_events(&ops);
        let once = derive_messages(&events);
        let twice = derive_messages(&events);
        prop_assert_eq!(&once, &twice, "derive_messages is deterministic");
        assert_pairs_balanced(&once, "derive_messages");
        let mut normalized = once.clone();
        prop_assert_eq!(normalize_tool_results(&mut normalized), 0, "derive_messages output is already normalized");
        prop_assert_eq!(&normalized, &once);
    }

    // -----------------------------------------------------------------------
    // INV-R-15: fork_events yields a prefix-faithful, identity-renamed,
    // protocol-valid log with fresh unique ids and consecutive seqs.
    // -----------------------------------------------------------------------

    #[test]
    fn prop_fork_events_prefix_identity_and_pairing(
        ops in prop::collection::vec(ev_op_strategy(), 0..24),
        upto_frac in 0u64..=100,
    ) {
        let events = build_events(&ops);
        let n = events.len() as u64;
        let upto = (n * upto_frac) / 100;
        let forked = fork_events(&events, upto, "ses_forked");
        let prefix_len = events.iter().filter(|e| e.seq <= upto).count();
        prop_assert!(forked.len() >= prefix_len);
        // Prefix fidelity + identity rewrite.
        for i in 0..prefix_len {
            let orig = &events[i];
            let copy = &forked[i];
            prop_assert_eq!(copy.seq, orig.seq);
            prop_assert_eq!(&copy.kind, &orig.kind);
            prop_assert_eq!(&copy.data, &orig.data);
            prop_assert_eq!(&copy.session_id, "ses_forked");
            prop_assert_eq!(copy.parent_id.as_deref(), Some(orig.id.as_str()));
            prop_assert_ne!(&copy.id, &orig.id);
        }
        // Synthetic repair events only, with consecutive seqs after the prefix.
        for (offset, extra) in forked.iter().enumerate().skip(prefix_len) {
            prop_assert_eq!(&extra.kind, "tool/result");
            prop_assert_eq!(extra.seq, forked[prefix_len - 1].seq + 1 + (offset - prefix_len) as u64);
            prop_assert_eq!(&extra.data["status"], "unknown");
            prop_assert_eq!(&extra.parent_id, &None);
            prop_assert_eq!(&extra.session_id, "ses_forked");
        }
        // Strictly increasing seqs, unique ids.
        let mut prev = 0u64;
        let mut ids = HashSet::new();
        for e in &forked {
            prop_assert!(e.seq > prev, "seqs strictly increasing");
            prev = e.seq;
            prop_assert!(ids.insert(e.id.clone()), "fork ids are unique");
        }
        // Protocol validity.
        prop_assert!(tea_protocol::orphan_calls(&forked).is_empty(), "forked log has no orphan tool calls");
        let msgs = derive_messages(&forked);
        assert_pairs_balanced(&msgs, "forked derive_messages");
    }
}

#[derive(Debug, Clone)]
enum EvOp {
    User,
    AssistantText,
    AssistantCalls(Vec<u8>),
    ToolCall(u8),
    ToolResult(u8, bool),
    Snapshot(Vec<(bool, u8)>),
    TurnEnded,
}

fn ev_op_strategy() -> impl Strategy<Value = EvOp> {
    prop_oneof![
        Just(EvOp::User),
        Just(EvOp::AssistantText),
        prop::collection::vec(0u8..4, 0..3).prop_map(EvOp::AssistantCalls),
        (0u8..4).prop_map(EvOp::ToolCall),
        (0u8..4, any::<bool>()).prop_map(|(i, err)| EvOp::ToolResult(i, err)),
        prop::collection::vec((any::<bool>(), 0u8..4), 0..3).prop_map(EvOp::Snapshot),
        Just(EvOp::TurnEnded),
    ]
}

fn build_events(ops: &[EvOp]) -> Vec<Event> {
    ops.iter()
        .enumerate()
        .map(|(i, op)| {
            let seq = (i as u64) + 1;
            match op {
                EvOp::User => ev(seq, "message/user", serde_json::json!({"content": "hi"})),
                EvOp::AssistantText => ev(seq, "message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": "ok"}]})),
                EvOp::AssistantCalls(ids) => {
                    let blocks: Vec<serde_json::Value> =
                        ids.iter().map(|i| serde_json::json!({"type": "tool_call", "id": format!("c{i}"), "name": "read", "arguments": {}})).collect();
                    ev(seq, "message/assistant", serde_json::json!({"blocks": blocks}))
                }
                EvOp::ToolCall(i) => ev(seq, "tool/call", serde_json::json!({"call_id": format!("c{i}"), "name": "read", "args": {}})),
                EvOp::ToolResult(i, err) => {
                    let tr = ToolResult {
                        call_id: format!("c{i}"),
                        status: if *err { ToolStatus::Error } else { ToolStatus::Ok },
                        ..ToolResult::ok(format!("c{i}"), "done")
                    };
                    ev(seq, "tool/result", serde_json::to_value(tr).unwrap())
                }
                EvOp::Snapshot(items) => {
                    let mut msgs: Vec<Message> = Vec::new();
                    for (is_call, i) in items {
                        if *is_call {
                            msgs.push(Message {
                                role: Role::Assistant,
                                content: vec![Block::ToolCall { id: format!("c{i}"), name: "read".into(), arguments: serde_json::json!({}) }],
                                usage: None,
                            });
                        } else {
                            msgs.push(Message::user_blocks(vec![Block::ToolResult {
                                call_id: format!("c{i}"),
                                content: vec![Block::text("done")],
                                is_error: false,
                            }]));
                        }
                    }
                    ev(seq, "context/snapshot", serde_json::json!({"messages": msgs, "reason": "test"}))
                }
                EvOp::TurnEnded => ev(seq, "turn/ended", serde_json::json!({"outcome": "finished"})),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// INV-R-05 (b, c): image snapshots and tool-name fallback.
// ---------------------------------------------------------------------------

/// Minimal valid 1x1 RGBA PNG.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06,
    0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D,
    0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

#[test]
fn inv_r_05b_derive_messages_uses_embedded_image_snapshot_not_disk() {
    let dir = TempDir::new("image_reload");
    let png = dir.path().join("shot.png");
    std::fs::write(&png, TINY_PNG).unwrap();
    let data = tea_protocol::base64_encode(TINY_PNG);
    let blocks = serde_json::to_value(vec![Block::text("look"), Block::Image { media_type: "image/png".into(), data: data.clone() }]).unwrap();
    let events = vec![ev(
        1,
        "message/user",
        serde_json::json!({
            "content": "look",
            "images": [{"path": png.to_string_lossy(), "media_type": "image/png"}],
            "blocks": blocks,
        }),
    )];
    let with_file = derive_messages(&events);
    assert!(
        with_file[0].content.iter().any(|b| matches!(b, Block::Image { media_type, data: d } if media_type == "image/png" && d == &data)),
        "snapshot image is projected: {:?}",
        with_file[0]
    );
    // Deleting or changing the original file no longer changes the projection:
    // the event's snapshot blocks are the source of truth.
    std::fs::remove_file(&png).unwrap();
    let without_file = derive_messages(&events);
    assert_eq!(without_file, with_file, "replay is independent of files on disk");
    // Legacy path-only events still fall back to reading the file path.
    let legacy = vec![ev(2, "message/user", serde_json::json!({"content": "legacy", "images": [{"path": png.to_string_lossy(), "media_type": "image/png"}]}))];
    let legacy_projected = derive_messages(&legacy);
    let note = legacy_projected[0].content.iter().filter_map(|b| b.as_text()).collect::<Vec<_>>().join(" ");
    assert!(note.contains("[image unavailable:"), "missing legacy file becomes a text note: {note}");
}

#[test]
fn inv_r_05b_cua_screenshot_snapshot_survives_file_deletion() {
    let data = tea_protocol::base64_encode(TINY_PNG);
    let tr = ToolResult::ok("c1", "screenshot saved");
    let events = vec![
        ev(1, "message/user", serde_json::json!({"content": "look"})),
        ev(2, "message/assistant", serde_json::json!({"blocks": [{"type": "tool_call", "id": "c1", "name": "computer", "arguments": {}}]})),
        ev(
            3,
            "cua/screenshot",
            serde_json::json!({"call_id": "c1", "path": "/nonexistent/deleted.png", "data": data, "width": 1, "height": 1, "window_id": "w1"}),
        ),
        ev(4, "tool/result", serde_json::to_value(tr).unwrap()),
    ];
    let msgs = derive_messages(&events);
    let has_image = msgs.iter().any(|m| {
        m.content.iter().any(|b| match b {
            Block::ToolResult { content, .. } => {
                content.iter().any(|inner| matches!(inner, Block::Image { media_type, data: d } if media_type == "image/png" && d == &data))
            }
            _ => false,
        })
    });
    assert!(has_image, "embedded screenshot snapshot must be projected without the file: {msgs:?}");
}

#[test]
fn inv_r_05c_derive_messages_uses_placeholder_name_without_tool_call_event() {
    // A tool/result without a preceding tool/call event (e.g. budget-skipped
    // calls, which the kernel emits without a tool/call event): the projection
    // falls back to the placeholder tool name.
    let tr = ToolResult::error("c1", "not executed: budget");
    let events = vec![
        ev(1, "message/user", serde_json::json!({"content": "run"})),
        ev(2, "message/assistant", serde_json::json!({"blocks": [{"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "echo hi"}}]})),
        ev(3, "tool/result", serde_json::to_value(tr).unwrap()),
    ];
    let msgs = derive_messages(&events);
    let text = match &msgs[2].content[0] {
        Block::ToolResult { content, .. } => content[0].as_text().unwrap().to_string(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(text, "[shell: Error]\nnot executed: budget", "tool name is recovered from the assistant tool_call block");
    // With the tool/call event present the real tool name is used too.
    let mut with_call = events.clone();
    with_call.insert(2, ev(3, "tool/call", serde_json::json!({"call_id": "c1", "name": "shell", "args": {}})));
    with_call[3].seq = 4;
    let msgs = derive_messages(&with_call);
    let text = match &msgs[2].content[0] {
        Block::ToolResult { content, .. } => content[0].as_text().unwrap().to_string(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(text, "[shell: Error]\nnot executed: budget");
}

#[test]
fn inv_r_42_normalize_repairs_call_when_result_sits_only_in_a_later_user_message() {
    // [Assistant(c1), User(TR c0), User(TR c1)]: c1's result is in the SECOND
    // user message; provider APIs require the result in the message immediately
    // following the tool_call. normalize_tool_results must not treat the later
    // message as answering c1.
    let mut msgs = vec![
        Message {
            role: Role::Assistant,
            content: vec![Block::ToolCall { id: "c1".into(), name: "read".into(), arguments: serde_json::json!({}) }],
            usage: None,
        },
        Message::user_blocks(vec![Block::ToolResult { call_id: "c0".into(), content: vec![Block::text("stale")], is_error: false }]),
        Message::user_blocks(vec![Block::ToolResult { call_id: "c1".into(), content: vec![Block::text("real")], is_error: false }]),
    ];
    let repaired = normalize_tool_results(&mut msgs);
    assert!(repaired >= 1, "c1 had no result in the immediately following message");
    let next_ids: Vec<&str> = msgs[1]
        .content
        .iter()
        .filter_map(|b| match b {
            Block::ToolResult { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    assert!(next_ids.contains(&"c1"), "the immediately following message must answer c1: {next_ids:?}");
    assert_pairs_balanced(&msgs, "INV-R-42");
    assert_eq!(normalize_tool_results(&mut msgs), 0, "idempotent after repair");
}
