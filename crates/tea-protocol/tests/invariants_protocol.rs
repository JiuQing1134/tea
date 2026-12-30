//! Property / exhaustive tests for `tea-protocol` invariants (INV-R-04, -05b/c,
//! -11, -14, -24, -25, -32, -38). No proptest-regressions files are persisted.

use proptest::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_protocol::redact::{redact_json, redact_secrets, REDACTED};
use tea_protocol::{orphan_calls, Block, Event, EventLog, Message, Role, Usage};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// RAII temp dir (pid + nanos + atomic counter), removed on drop.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-protocol-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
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

fn ev(seq: u64, kind: &str, data: serde_json::Value) -> Event {
    Event { v: 1, id: format!("evt_{seq}"), seq, ts: "2026-01-01T00:00:00Z".into(), session_id: "ses_prop".into(), parent_id: None, kind: kind.into(), data }
}

// ---------------------------------------------------------------------------
// INV-R-04: torn trailing line at ANY byte offset is tolerated; replay yields
// a contiguous prefix of complete events and never fails.
// ---------------------------------------------------------------------------

#[test]
fn inv_r_04_replay_any_byte_prefix_yields_contiguous_event_prefix() {
    let dir = TempDir::new("torn_every");
    let path = dir.path().join("events.jsonl");
    {
        let mut log = EventLog::with_file("ses_torn", &path).unwrap();
        log.emit("message/user", serde_json::json!({"content": "fix 中文 🚀 bug\nsecond line"}));
        log.emit("message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": "ok 好"}]}));
        log.emit("tool/call", serde_json::json!({"call_id": "c1", "name": "shell", "args": {"command": "echo 你好"}}));
        log.emit("tool/result", serde_json::json!({"call_id": "c1", "status": "ok", "preview": "你好"}));
    }
    let full = std::fs::read(&path).unwrap();
    let complete: Vec<Event> = EventLog::replay(&path).unwrap().events().to_vec();
    assert_eq!(complete.len(), 4);

    for cut in 0..=full.len() {
        std::fs::write(&path, &full[..cut]).unwrap();
        let log = EventLog::replay(&path).unwrap_or_else(|e| panic!("replay failed at byte cut {cut}: {e}"));
        let events = log.events();
        let k = events.len();
        assert!(k <= complete.len(), "cut={cut}: replay invented events");
        // Whatever bytes survive, the result is the FIRST k complete events.
        for (i, got) in events.iter().enumerate() {
            assert_eq!(got.seq, (i as u64) + 1, "cut={cut}: seq gap at #{i}");
            assert_eq!(got.kind, complete[i].kind, "cut={cut}: kind mismatch at #{i}");
            assert_eq!(got.data, complete[i].data, "cut={cut}: data mismatch at #{i}");
        }
        // A prefix ending mid-UTF-8 must never fail; and a cut that keeps the
        // first n `\n`-terminated lines must yield all n events.
        let newlines = full[..cut].iter().filter(|b| **b == b'\n').count();
        assert!(k >= newlines, "cut={cut}: complete lines dropped ({k} < {newlines})");
    }
}

// ---------------------------------------------------------------------------
// INV-R-25: JSONL framing — one event per line regardless of payload content.
// ---------------------------------------------------------------------------

#[test]
fn inv_r_25_event_log_framing_roundtrips_tricky_content() {
    let tricky =
        ["line1\nline2", "cr\r\nlf\rmid", "separators \u{2028} \u{2029} \u{0085}", "emoji 🚀 中文 ط العربية", "quote \" backslash \\ tab \t nul-ish \\u0000"];
    let dir = TempDir::new("framing");
    let path = dir.path().join("events.jsonl");
    {
        let mut log = EventLog::with_file("ses_frame", &path).unwrap();
        for (i, s) in tricky.iter().enumerate() {
            log.emit("message/user", serde_json::json!({"content": s, "nested": {"text": s, "i": i}}));
        }
        let nd = log.to_ndjson();
        assert_eq!(nd.lines().count(), tricky.len(), "one event per line");
        for (i, line) in nd.lines().enumerate() {
            let parsed: Event = serde_json::from_str(line).unwrap_or_else(|e| panic!("line {i} not parseable: {e}"));
            assert_eq!(parsed.data["content"], tricky[i]);
        }
    }
    let raw = std::fs::read(&path).unwrap();
    assert_eq!(raw.iter().filter(|b| **b == b'\n').count(), tricky.len(), "no literal newline leaks into a payload");
    assert!(raw.ends_with(b"\n"));
    let replayed = EventLog::replay(&path).unwrap();
    assert_eq!(replayed.len(), tricky.len());
    for (i, e) in replayed.events().iter().enumerate() {
        assert_eq!(e.seq, (i as u64) + 1);
        assert_eq!(e.data["content"], tricky[i]);
    }
}

// ---------------------------------------------------------------------------
// INV-R-14: orphan_calls agrees with the specification over random event logs.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum EvOp {
    User,
    AssistantCalls(Vec<u8>),
    ToolCall(u8),
    ToolResult(u8),
    Snapshot(Vec<(bool, u8)>), // (true = tool_call, false = tool_result)
}

fn op_strategy() -> impl Strategy<Value = EvOp> {
    prop_oneof![
        Just(EvOp::User),
        prop::collection::vec(0u8..4, 0..3).prop_map(EvOp::AssistantCalls),
        (0u8..4).prop_map(EvOp::ToolCall),
        (0u8..4).prop_map(EvOp::ToolResult),
        prop::collection::vec((any::<bool>(), 0u8..4), 0..4).prop_map(EvOp::Snapshot),
    ]
}

fn build_events(ops: &[EvOp]) -> Vec<Event> {
    ops.iter()
        .enumerate()
        .map(|(i, op)| {
            let seq = (i as u64) + 1;
            match op {
                EvOp::User => ev(seq, "message/user", serde_json::json!({"content": "hi"})),
                EvOp::AssistantCalls(ids) => {
                    let blocks: Vec<serde_json::Value> =
                        ids.iter().map(|i| serde_json::json!({"type": "tool_call", "id": format!("c{i}"), "name": "read", "arguments": {}})).collect();
                    ev(seq, "message/assistant", serde_json::json!({"blocks": blocks}))
                }
                EvOp::ToolCall(i) => ev(seq, "tool/call", serde_json::json!({"call_id": format!("c{i}"), "name": "read", "args": {}})),
                EvOp::ToolResult(i) => ev(seq, "tool/result", serde_json::json!({"call_id": format!("c{i}"), "status": "ok", "preview": "p"})),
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
            }
        })
        .collect()
}

/// Reference implementation of the documented `orphan_calls` specification.
fn reference_orphans(events: &[Event]) -> Vec<String> {
    let mut called: Vec<String> = Vec::new();
    let mut resulted: HashSet<String> = HashSet::new();
    let push_call = |id: String, called: &mut Vec<String>| {
        if !called.iter().any(|c| c == &id) {
            called.push(id);
        }
    };
    for e in events {
        match e.kind.as_str() {
            "message/assistant" => {
                for b in e.data.get("blocks").and_then(|v| v.as_array()).into_iter().flatten() {
                    if b.get("type").and_then(|v| v.as_str()) == Some("tool_call") {
                        if let Some(id) = b.get("id").and_then(|v| v.as_str()) {
                            push_call(id.to_string(), &mut called);
                        }
                    }
                }
            }
            "tool/call" => {
                if let Some(id) = e.data.get("call_id").and_then(|v| v.as_str()) {
                    push_call(id.to_string(), &mut called);
                }
            }
            "tool/result" => {
                if let Some(id) = e.data.get("call_id").and_then(|v| v.as_str()) {
                    resulted.insert(id.to_string());
                }
            }
            "context/snapshot" => {
                called.clear();
                resulted.clear();
                for m in e.data.get("messages").and_then(|v| v.as_array()).into_iter().flatten() {
                    let Ok(msg) = serde_json::from_value::<Message>(m.clone()) else { continue };
                    for b in msg.content {
                        match b {
                            Block::ToolCall { id, .. } => push_call(id, &mut called),
                            Block::ToolResult { call_id, .. } => {
                                resulted.insert(call_id);
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    called.into_iter().filter(|id| !resulted.contains(id)).collect()
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_inv_r_14_orphan_calls_matches_spec_and_is_repaired(ops in prop::collection::vec(op_strategy(), 0..24)) {
        let events = build_events(&ops);
        let got = orphan_calls(&events);
        let expected = reference_orphans(&events);
        prop_assert_eq!(&got, &expected);
        // No duplicates.
        let unique: HashSet<&String> = got.iter().collect();
        prop_assert_eq!(unique.len(), got.len());
        // Appending one synthetic `unknown` tool/result per orphan (the
        // `mark_orphans_unknown` shape) resolves every orphan.
        let mut repaired = events.clone();
        let base_seq = repaired.iter().map(|e| e.seq).max().unwrap_or(0) + 1;
        for (seq, id) in (base_seq..).zip(got.iter()) {
            repaired.push(ev(seq, "tool/result", serde_json::json!({
                "call_id": id,
                "status": "unknown",
                "preview": tea_protocol::UNKNOWN_RESULT_PREVIEW,
            })));
        }
        prop_assert!(orphan_calls(&repaired).is_empty());
    }

    #[test]
    fn prop_inv_r_24_usage_merge_max_is_join(
        a in (0u64..100_000, 0u64..100_000, 0u64..100_000, 0u64..100_000),
        b in (0u64..100_000, 0u64..100_000, 0u64..100_000, 0u64..100_000),
        c in (0u64..100_000, 0u64..100_000, 0u64..100_000, 0u64..100_000),
    ) {
        let ua = Usage { input_tokens: a.0, output_tokens: a.1, cache_read_tokens: a.2, cache_creation_tokens: a.3 };
        let ub = Usage { input_tokens: b.0, output_tokens: b.1, cache_read_tokens: b.2, cache_creation_tokens: b.3 };
        let uc = Usage { input_tokens: c.0, output_tokens: c.1, cache_read_tokens: c.2, cache_creation_tokens: c.3 };
        let mut ab = ua.clone();
        ab.merge_max(&ub);
        let mut ba = ub.clone();
        ba.merge_max(&ua);
        prop_assert_eq!(&ab, &ba, "merge_max is commutative");
        prop_assert_eq!(ab.input_tokens, ua.input_tokens.max(ub.input_tokens));
        prop_assert_eq!(ab.output_tokens, ua.output_tokens.max(ub.output_tokens));
        prop_assert_eq!(ab.cache_read_tokens, ua.cache_read_tokens.max(ub.cache_read_tokens));
        prop_assert_eq!(ab.cache_creation_tokens, ua.cache_creation_tokens.max(ub.cache_creation_tokens));
        prop_assert_eq!(ab.total_input(), ab.input_tokens + ab.cache_read_tokens + ab.cache_creation_tokens);
        // Idempotent.
        let mut twice = ab.clone();
        twice.merge_max(&ab);
        prop_assert_eq!(&twice, &ab);
        // Associative.
        let mut abc = ab.clone();
        abc.merge_max(&uc);
        let mut bc = ub.clone();
        bc.merge_max(&uc);
        let mut a_bc = ua.clone();
        a_bc.merge_max(&bc);
        prop_assert_eq!(&abc, &a_bc);
    }

    #[test]
    fn prop_inv_r_38_redact_secrets_idempotent_and_tokens_removed(
        left in "[a-z ]{0,12}",
        right in "[a-z ]{0,12}",
        prefix in prop::sample::select(vec!["sk-", "ghp_", "AKIA", "Bearer ", "npm_"]),
        body in "[A-Za-z0-9]{16,28}",
    ) {
        let token = format!("{prefix}{body}");
        let input = format!("{left} {token} {right}");
        let once = redact_secrets(&input);
        prop_assert!(!once.contains(&body), "secret body survived redaction: {once}");
        prop_assert!(once.contains(REDACTED), "{once}");
        prop_assert_eq!(redact_secrets(&once), once, "redaction is idempotent");
    }

    #[test]
    fn prop_inv_r_38_redact_json_is_idempotent_and_preserves_shape(
        values in prop::collection::vec(("[a-z ]{0,8}", "[A-Za-z0-9]{0,24}"), 0..5),
    ) {
        let mut v = serde_json::json!({
            "items": values.iter().map(|(k, s)| serde_json::json!({"key": k, "text": format!("sk-{s}0000000000000000")})).collect::<Vec<_>>(),
            "n": 42,
            "nested": {"flag": true, "list": [null, 1, "sk-abcdefghijklmnopqrstuvwxyz012345"]},
        });
        let before = v.clone();
        redact_json(&mut v);
        let once = v.clone();
        redact_json(&mut v);
        prop_assert_eq!(&once, &v, "redact_json idempotent");
        prop_assert_eq!(&v["n"], &before["n"]);
        prop_assert_eq!(&v["nested"]["flag"], &before["nested"]["flag"]);
        prop_assert_eq!(v["items"].as_array().map(Vec::len), before["items"].as_array().map(Vec::len));
        prop_assert!(!serde_json::to_string(&v).unwrap().contains("sk-abcdefghijklmnopqrstuvwxyz012345"));
    }
}

// ---------------------------------------------------------------------------
// INV-R-05 (b/c): derive_messages placeholder name and disk dependence are
// exercised in tea-session; here we pin the redaction behaviour of emitted
// events (INV-R-38 / INV-B-47) and image limits (INV-R-32 constants).
// ---------------------------------------------------------------------------

#[test]
fn inv_r_38_emitted_event_data_is_redacted_in_memory_and_on_disk() {
    let dir = TempDir::new("redact_emit");
    let path = dir.path().join("events.jsonl");
    let secret = "sk-live_0123456789abcdefghij";
    {
        let mut log = EventLog::with_file("ses_redact", &path).unwrap();
        log.emit("tool/call", serde_json::json!({"call_id": "c1", "name": "shell", "args": {"command": format!("export KEY={secret}")}}));
        log.emit("tool/result", serde_json::json!({"call_id": "c1", "status": "ok", "preview": format!("token is {secret} done")}));
        for e in log.events() {
            assert!(!e.data.to_string().contains(secret), "secret leaked into in-memory event: {}", e.data);
        }
    }
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains(secret), "secret leaked to disk: {raw}");
    let replayed = EventLog::replay(&path).unwrap();
    assert_eq!(replayed.len(), 2);
    assert!(replayed.events()[1].data["preview"].as_str().unwrap().contains(REDACTED));
}

#[test]
fn inv_r_32_message_helpers_expose_image_limits() {
    assert_eq!(tea_protocol::MAX_IMAGES_PER_PROMPT, 9);
    assert_eq!(tea_protocol::MAX_IMAGE_BYTES, 20 * 1024 * 1024);
    assert_eq!(tea_protocol::MAX_TOTAL_IMAGE_BYTES, 40 * 1024 * 1024);
    // ImageRef round-trips through JSON (used in message/user events).
    let r = tea_protocol::ImageRef::new("a/b.png", "image/png");
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["path"], "a/b.png");
    let back: tea_protocol::ImageRef = serde_json::from_value(v).unwrap();
    assert_eq!(back, r);
    // A missing / empty / directory path is rejected by image_from_file, never panics.
    let dir = TempDir::new("img");
    assert!(Block::image_from_file(&dir.path().join("missing.png")).is_err());
    let empty = dir.path().join("empty.png");
    std::fs::write(&empty, b"").unwrap();
    assert!(Block::image_from_file(&empty).is_err());
    assert!(Block::image_from_file(dir.path()).is_err());
}

/// INV-R-08 (UNFOUNDED design limitation): two `EventLog`s opened on the same
/// file each start `next_seq` at 1 (a live log is not re-read; the writer lock
/// is best-effort and falls back to unlocked after ~2 s), so alternating
/// writers produce duplicate `seq` values. This test pins the CURRENT
/// behaviour; the strength of the guarantee is documented in the catalog.
#[test]
fn inv_r_08_concurrent_writers_can_emit_duplicate_seq_values() {
    let dir = TempDir::new("two_writers");
    let path = dir.path().join("events.jsonl");
    let mut a = EventLog::with_file("ses_shared", &path).unwrap();
    assert!(a.holds_writer_lock(), "first writer holds the lock");
    let mut b = EventLog::with_file("ses_shared", &path).unwrap();
    assert!(!b.holds_writer_lock(), "second writer proceeds after the best-effort lock timeout");
    // Both independently assign seq 1.
    a.emit("message/user", serde_json::json!({"content": "from a"}));
    b.emit("message/user", serde_json::json!({"content": "from b"}));
    a.emit("message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": "a2"}]}));
    b.emit("message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": "b2"}]}));
    drop(a);
    drop(b);
    let text = std::fs::read_to_string(&path).unwrap();
    let seqs: Vec<u64> = text.lines().map(|l| serde_json::from_str::<Event>(l).unwrap().seq).collect();
    assert_eq!(seqs, vec![1, 1, 2, 2], "duplicate seqs are written by concurrent writers (current behaviour)");
    // Consequence: `read_generation`-style strict validation would reject the
    // log forever (see tea-session `open_for_append` test); replay is tolerant.
    let replayed = EventLog::replay(&path).unwrap();
    assert_eq!(replayed.len(), 4);
    assert_eq!(replayed.events()[0].data["content"], "from a");
    // Both emitted events with seq 3, so the recovered next_seq is 3 and a
    // later emit collides AGAIN with the existing 3s.
    let mut c = replayed;
    let ev = c.emit("turn/ended", serde_json::json!({"outcome": "finished"}));
    assert_eq!(ev.seq, 3);
}

/// INV-R-32: `MAX_IMAGES_PER_PROMPT` is enforced at every entry point — the RPC
/// `Prompt` handler rejects overflow, `user_message_with_images` attaches at
/// most the limit and records one omission note, and `derive_messages` applies
/// the same cap when replaying persisted `message/user` events.
#[test]
fn inv_r_32_user_message_with_images_caps_image_count() {
    let dir = TempDir::new("img_cap");
    let png = dir.path().join("tiny.png");
    // Valid 1x1 RGBA PNG (format validation requires a decodable header).
    std::fs::write(
        &png,
        [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
            0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ],
    )
    .unwrap();
    let path = png.to_string_lossy().into_owned();
    let refs: Vec<tea_protocol::ImageRef> =
        (0..tea_protocol::MAX_IMAGES_PER_PROMPT + 1).map(|_| tea_protocol::ImageRef::new(path.clone(), "image/png")).collect();
    let msg = tea_protocol::user_message_with_images("look", &refs);
    let images = msg.content.iter().filter(|b| matches!(b, Block::Image { .. })).count();
    assert!(images <= tea_protocol::MAX_IMAGES_PER_PROMPT, "user_message_with_images produced {images} images for {} attachments", refs.len());
    assert_eq!(images, tea_protocol::MAX_IMAGES_PER_PROMPT);
    let notes: usize = msg.content.iter().filter(|b| matches!(b, Block::Text { text } if text.contains("omitted"))).count();
    assert_eq!(notes, 1, "overflow attachments are replaced by one explicit omission note");
}
