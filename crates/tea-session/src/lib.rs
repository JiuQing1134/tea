//! Session event projection, resume and fork (M1).
//!
//! The append-only event log is the source of truth; `derive_messages` folds it
//! back into the exact message sequence the model would have seen, so a
//! session can be resumed or forked without storing a second copy of history.

pub mod format;

use std::collections::HashMap;
use tea_protocol::{Block, Event, Message, Role, ToolResult, Usage};

#[derive(Debug, Clone, Default)]
pub struct SessionState {
    pub session_id: String,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub messages: Vec<Message>,
}

fn flush_pending(messages: &mut Vec<Message>, pending: &mut Vec<Block>) {
    if !pending.is_empty() {
        messages.push(Message::user_blocks(std::mem::take(pending)));
    }
}

/// Text of the synthetic tool result for a dangling call. Matches what
/// `derive_messages` produces from a `mark_orphans_unknown()` event
/// (`status: unknown` → `content_text` header + preview).
pub fn unknown_tool_result_text(tool_name: &str) -> String {
    format!("[{tool_name}: Unknown]\n{}", tea_protocol::UNKNOWN_RESULT_PREVIEW)
}

/// Defensively repair a projected message list: every assistant message that
/// carries `ToolCall` blocks must be immediately followed by tool results for
/// those calls (OpenAI/Anthropic-style APIs reject assistant tool_calls with
/// no matching tool result). Missing results are synthesized with the same
/// `unknown` error payload as `EventLog::mark_orphans_unknown`, appended to
/// the existing tool-result message or inserted right after the assistant
/// message. Existing results (including stray ones) are left untouched.
/// Returns the number of synthesized results.
pub fn normalize_tool_results(messages: &mut Vec<Message>) -> usize {
    let mut synthesized = 0usize;
    let mut i = 0usize;
    while i < messages.len() {
        if messages[i].role != Role::Assistant {
            i += 1;
            continue;
        }
        let calls: Vec<(String, String)> = messages[i]
            .content
            .iter()
            .filter_map(|b| match b {
                Block::ToolCall { id, name, .. } => Some((id.clone(), name.clone())),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            i += 1;
            continue;
        }
        // Results for this assistant step must live in the message immediately
        // following it (the protocol shape OpenAI/Anthropic requests require).
        // A result sitting in a later user message does not answer the call:
        // the provider would reject the request even though the id appears
        // somewhere later in the history.
        let next_is_result_msg =
            messages.get(i + 1).map(|m| m.role == Role::User && m.content.iter().any(|b| matches!(b, Block::ToolResult { .. }))).unwrap_or(false);
        let mut present: std::collections::HashSet<String> = std::collections::HashSet::new();
        if next_is_result_msg {
            for b in &messages[i + 1].content {
                if let Block::ToolResult { call_id, .. } = b {
                    present.insert(call_id.clone());
                }
            }
        }
        let missing: Vec<(String, String)> = calls.into_iter().filter(|(id, _)| !present.contains(id)).collect();
        if missing.is_empty() {
            i += 1;
            continue;
        }
        synthesized += missing.len();
        let synthetic: Vec<Block> = missing
            .iter()
            .map(|(id, name)| Block::ToolResult { call_id: id.clone(), content: vec![Block::text(unknown_tool_result_text(name))], is_error: true })
            .collect();
        if next_is_result_msg {
            messages[i + 1].content.extend(synthetic);
        } else {
            messages.insert(i + 1, Message::user_blocks(synthetic));
        }
        i += 1;
    }
    synthesized
}

/// Project events into model-facing messages (system prompt excluded; the
/// caller prepends the current system prompt on resume).
pub fn derive_messages(events: &[Event]) -> Vec<Message> {
    let mut messages: Vec<Message> = Vec::new();
    let mut pending: Vec<Block> = Vec::new();
    let mut call_names: HashMap<String, String> = HashMap::new();
    // `cua/screenshot` side-channel events recorded before their `tool/result`
    // (call_id -> absolute PNG paths); consumed when the result is projected.
    // `cua/screenshot` side-channel: (path, optional inline base64 snapshot).
    let mut screenshot_paths: HashMap<String, Vec<(String, Option<String>)>> = HashMap::new();

    for e in events {
        match e.kind.as_str() {
            "message/user" => {
                flush_pending(&mut messages, &mut pending);
                if let Some(content) = e.data.get("content").and_then(|v| v.as_str()) {
                    // New logs carry a self-contained snapshot of the live user blocks
                    // (INV-R-05b); legacy logs fall back to rebuilding from image paths.
                    if let Some(blocks) = e.data.get("blocks").cloned().and_then(|v| serde_json::from_value::<Vec<Block>>(v).ok()).filter(|b| !b.is_empty()) {
                        messages.push(Message::user_blocks(blocks));
                    } else {
                        let images: Vec<tea_protocol::ImageRef> =
                            e.data.get("images").cloned().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
                        // Reconstruct the multimodal user message through the shared protocol
                        // helper so count/total-byte caps and omission notes stay in lockstep
                        // with the live request.
                        messages.push(tea_protocol::user_message_with_images(content, &images));
                    }
                }
            }
            "message/injected" => {
                flush_pending(&mut messages, &mut pending);
                if let Some(content) = e.data.get("content").and_then(|v| v.as_str()) {
                    messages.push(Message::user(content));
                }
            }
            "message/assistant" => {
                flush_pending(&mut messages, &mut pending);
                let blocks: Vec<Block> = e.data.get("blocks").cloned().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
                if blocks.is_empty() {
                    continue;
                }
                // Calls in the assistant blocks identify tool results even when
                // the per-call `tool/call` event was never emitted (INV-R-05c).
                for block in &blocks {
                    if let Block::ToolCall { id, name, .. } = block {
                        call_names.insert(id.clone(), name.clone());
                    }
                }
                let usage: Option<Usage> = e.data.get("usage").cloned().and_then(|v| serde_json::from_value(v).ok());
                messages.push(Message { role: Role::Assistant, content: blocks, usage });
            }
            "tool/call" => {
                if let (Some(id), Some(name)) = (e.data.get("call_id").and_then(|v| v.as_str()), e.data.get("name").and_then(|v| v.as_str())) {
                    call_names.insert(id.to_string(), name.to_string());
                }
            }
            "cua/screenshot" => {
                // Computer Use screenshot side-channel: remember the PNG path
                // for the matching call so its ToolResult carries image content.
                if let (Some(id), Some(path)) = (e.data.get("call_id").and_then(|v| v.as_str()), e.data.get("path").and_then(|v| v.as_str())) {
                    let data = e.data.get("data").and_then(|v| v.as_str()).map(str::to_string);
                    screenshot_paths.entry(id.to_string()).or_default().push((path.to_string(), data));
                }
            }
            "tool/result" => {
                let Ok(tr) = serde_json::from_value::<ToolResult>(e.data.clone()) else {
                    continue;
                };
                let name = call_names.get(&tr.call_id).map(String::as_str).unwrap_or("tool");
                let text = tr.content_text(name);
                let mut content = vec![Block::text(text)];
                // Attach screenshots taken during this call (missing/unreadable
                // files are skipped so resumed history stays valid).
                for (path, data) in screenshot_paths.remove(&tr.call_id).unwrap_or_default() {
                    if let Some(data) = data.filter(|d| !d.is_empty()) {
                        content.push(Block::Image { media_type: "image/png".into(), data });
                    } else if let Ok(image) = Block::image_from_file(std::path::Path::new(&path)) {
                        content.push(image);
                    }
                }
                pending.push(Block::ToolResult { call_id: tr.call_id.clone(), content, is_error: tr.status.is_error() });
            }
            "turn/ended" => flush_pending(&mut messages, &mut pending),
            // Manual or automatic compaction committed a compacted history
            // (summary + kept recent messages): replace everything projected so far.
            "context/snapshot" => {
                flush_pending(&mut messages, &mut pending);
                if let Some(parsed) = e.data.get("messages").and_then(|v| serde_json::from_value::<Vec<Message>>(v.clone()).ok()) {
                    messages = parsed.into_iter().filter(|m| m.role != Role::System).collect();
                    call_names.clear();
                    screenshot_paths.clear();
                }
            }
            _ => {}
        }
    }
    flush_pending(&mut messages, &mut pending);
    // Defensive normalization: a crash, hard budget stop or fork cut may leave
    // assistant tool_calls without matching results in the log; synthesize
    // `unknown` results so resumed history is always protocol-valid.
    normalize_tool_results(&mut messages);
    messages
}

/// Full resume state: session metadata + projected messages.
pub fn resume_state(events: &[Event]) -> SessionState {
    let mut state = SessionState::default();
    if let Some(first) = events.first() {
        state.session_id = first.session_id.clone();
    }
    for e in events {
        if e.kind == "session/created" {
            state.cwd = e.data.get("cwd").and_then(|v| v.as_str()).map(str::to_string);
            state.model = e.data.get("model").and_then(|v| v.as_str()).map(str::to_string);
            state.provider = e.data.get("provider").and_then(|v| v.as_str()).map(str::to_string);
        }
    }
    state.messages = derive_messages(events);
    state
}

/// Fork a session up to and including `upto_seq`. Copied events get the new
/// session id and point `parent_id` at their original event id.
///
/// A fork/rewind cut can land inside an assistant tool_call / tool_result
/// pair (e.g. on `message/assistant` or `tool/call` before its result). To
/// keep the forked history protocol-valid, synthetic `unknown` tool results —
/// the same event shape `EventLog::mark_orphans_unknown` writes — are appended
/// for any call left without a result. (Alternative: round the cut back to
/// the previous safe boundary; rejected because it would silently discard the
/// cut-point message.)
pub fn fork_events(events: &[Event], upto_seq: u64, new_session_id: &str) -> Vec<Event> {
    let mut forked: Vec<Event> = events
        .iter()
        .filter(|e| e.seq <= upto_seq)
        .map(|e| {
            let mut copied = e.clone();
            copied.id = format!("evt_{}", uuid_like());
            copied.parent_id = Some(e.id.clone());
            copied.session_id = new_session_id.to_string();
            copied
        })
        .collect();
    let next_seq = forked.iter().map(|e| e.seq).max().unwrap_or(0) + 1;
    for (seq, id) in (next_seq..).zip(tea_protocol::orphan_calls(&forked)) {
        forked.push(Event {
            v: 1,
            id: format!("evt_{}", uuid_like()),
            seq,
            ts: tea_protocol::now_rfc3339(),
            session_id: new_session_id.to_string(),
            parent_id: None,
            kind: "tool/result".to_string(),
            data: tea_protocol::unknown_tool_result(&id),
        });
    }
    forked
}

fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{t:x}{n:04x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tea_protocol::{EventLog, ToolStatus};

    fn sample_events() -> Vec<Event> {
        let mut log = EventLog::new("ses_a");
        log.emit("session/created", serde_json::json!({"cwd": "/w", "model": "mock", "provider": "mock"}));
        log.emit("message/user", serde_json::json!({"content": "fix bug"}));
        log.emit(
            "message/assistant",
            serde_json::json!({
                "blocks": [
                    {"type": "text", "text": "checking"},
                    {"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "cargo test"}}
                ],
                "usage": {"input_tokens": 10, "output_tokens": 3},
                "stop_reason": "tool_calls"
            }),
        );
        log.emit("tool/call", serde_json::json!({"call_id": "c1", "name": "shell", "args": {"command": "cargo test"}}));
        let res =
            ToolResult { call_id: "c1".into(), status: ToolStatus::Error, exit_code: Some(101), preview: "test failed".into(), ..ToolResult::ok("c1", "") };
        log.emit("tool/result", serde_json::to_value(res).unwrap());
        log.emit(
            "message/assistant",
            serde_json::json!({
                "blocks": [{"type": "text", "text": "done"}],
                "usage": {"input_tokens": 20, "output_tokens": 2},
                "stop_reason": "stop"
            }),
        );
        log.emit("turn/ended", serde_json::json!({"outcome": "finished", "text": "done"}));
        log.events().to_vec()
    }

    #[test]
    fn derives_messages_like_kernel() {
        let events = sample_events();
        let msgs = derive_messages(&events);
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0].role, Role::User);
        assert_eq!(msgs[0].text(), "fix bug");
        assert_eq!(msgs[1].role, Role::Assistant);
        assert_eq!(msgs[1].content.len(), 2);
        assert_eq!(msgs[1].usage.as_ref().unwrap().input_tokens, 10);
        assert_eq!(msgs[2].role, Role::User);
        match &msgs[2].content[0] {
            Block::ToolResult { call_id, content, is_error } => {
                assert_eq!(call_id, "c1");
                assert!(*is_error);
                assert_eq!(content[0].as_text().unwrap(), "[shell: Error, exit_code=101]\ntest failed");
            }
            other => panic!("unexpected block {other:?}"),
        }
        assert_eq!(msgs[3].text(), "done");

        let state = resume_state(&events);
        assert_eq!(state.session_id, "ses_a");
        assert_eq!(state.cwd.as_deref(), Some("/w"));
        assert_eq!(state.model.as_deref(), Some("mock"));
    }

    #[test]
    fn fork_rewrites_identity_and_truncates() {
        let events = sample_events();
        let forked = fork_events(&events, 3, "ses_b");
        // Cut lands on the assistant tool_call message: the original 3 events
        // plus one synthetic `unknown` tool/result appended by fork_events.
        assert_eq!(forked.len(), 4);
        assert!(forked.iter().all(|e| e.session_id == "ses_b"));
        assert_eq!(forked[0].parent_id.as_deref(), Some(events[0].id.as_str()));
        assert_ne!(forked[0].id, events[0].id);
        assert_eq!(forked[3].kind, "tool/result");
        assert_eq!(forked[3].data["call_id"], "c1");
        assert_eq!(forked[3].data["status"], "unknown");
        assert!(tea_protocol::orphan_calls(&forked).is_empty());
        let msgs = derive_messages(&forked);
        assert_eq!(msgs.len(), 3, "user + assistant + repaired tool result: {msgs:?}");
        assert_tool_pairs_balanced(&msgs);
        match &msgs[2].content[0] {
            Block::ToolResult { call_id, content, is_error } => {
                assert_eq!(call_id, "c1");
                assert!(*is_error);
                // The cut excluded `tool/call`, but derive_messages recovers the
                // tool name from the assistant tool_call block.
                assert_eq!(content[0].as_text().unwrap(), unknown_tool_result_text("shell"));
            }
            other => panic!("unexpected block {other:?}"),
        }

        // Cut between `tool/call` and `tool/result` (seq 4): also repaired.
        let forked_mid = fork_events(&events, 4, "ses_b2");
        assert_eq!(forked_mid.len(), 5);
        assert_eq!(forked_mid.last().unwrap().kind, "tool/result");
        assert!(tea_protocol::orphan_calls(&forked_mid).is_empty());
        assert_tool_pairs_balanced(&derive_messages(&forked_mid));

        // Cut after the real result (seq 5): nothing to synthesize.
        let forked_ok = fork_events(&events, 5, "ses_b3");
        assert_eq!(forked_ok.len(), 5);
        assert_eq!(forked_ok.iter().filter(|e| e.kind == "tool/result").count(), 1);
        let msgs = derive_messages(&forked_ok);
        assert_eq!(msgs.len(), 3);
        assert_tool_pairs_balanced(&msgs);
    }

    /// Assert every assistant ToolCall is matched by a ToolResult in the very
    /// next message (the protocol shape OpenAI/Anthropic requests require).
    fn assert_tool_pairs_balanced(messages: &[Message]) {
        for (i, m) in messages.iter().enumerate() {
            let call_ids: Vec<&str> = m
                .content
                .iter()
                .filter_map(|b| match b {
                    Block::ToolCall { id, .. } => Some(id.as_str()),
                    _ => None,
                })
                .collect();
            if call_ids.is_empty() {
                continue;
            }
            let next = messages.get(i + 1).unwrap_or_else(|| panic!("assistant tool call without a following message at #{i}: {messages:?}"));
            assert_eq!(next.role, Role::User, "tool results must follow in a user message: {messages:?}");
            let result_ids: Vec<&str> = next
                .content
                .iter()
                .filter_map(|b| match b {
                    Block::ToolResult { call_id, .. } => Some(call_id.as_str()),
                    _ => None,
                })
                .collect();
            for id in call_ids {
                assert!(result_ids.contains(&id), "assistant tool call `{id}` has no matching result (got {result_ids:?})");
            }
        }
    }

    #[test]
    fn derive_messages_repairs_dangling_assistant_tool_calls() {
        let mut log = EventLog::new("ses_orphan");
        log.emit("message/user", serde_json::json!({"content": "hi"}));
        log.emit(
            "message/assistant",
            serde_json::json!({
                "blocks": [
                    {"type": "text", "text": "running"},
                    {"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "echo hi"}}
                ],
                "usage": {"input_tokens": 5, "output_tokens": 2},
                "stop_reason": "tool_calls"
            }),
        );
        // No tool/call, no tool/result: the process died (or budget stopped)
        // right after the assistant message, then the user sent a new prompt.
        log.emit("message/user", serde_json::json!({"content": "next"}));
        log.emit("message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": "ok"}]}));
        let msgs = derive_messages(log.events());
        assert_eq!(msgs.len(), 5, "{msgs:?}");
        assert_tool_pairs_balanced(&msgs);
        assert_eq!(msgs[0].role, Role::User);
        assert_eq!(msgs[1].role, Role::Assistant);
        assert_eq!(msgs[2].role, Role::User);
        match &msgs[2].content[0] {
            Block::ToolResult { call_id, content, is_error } => {
                assert_eq!(call_id, "c1");
                assert!(*is_error, "synthetic unknown result must be an error");
                assert_eq!(content[0].as_text().unwrap(), "[shell: Unknown]\nno tool result recorded before crash; outcome unknown (do not assume success)");
            }
            other => panic!("expected synthetic tool result, got {other:?}"),
        }
        assert_eq!(msgs[3].text(), "next");
        assert_eq!(msgs[4].text(), "ok");

        // Idempotent: running the normalizer again inserts nothing.
        let mut again = msgs.clone();
        assert_eq!(normalize_tool_results(&mut again), 0);
        assert_eq!(again, msgs);
    }

    #[test]
    fn derive_messages_repairs_only_the_missing_results_in_a_partial_batch() {
        let mut log = EventLog::new("ses_partial");
        log.emit("message/user", serde_json::json!({"content": "run two"}));
        log.emit(
            "message/assistant",
            serde_json::json!({
                "blocks": [
                    {"type": "tool_call", "id": "c1", "name": "read", "arguments": {"path": "a"}},
                    {"type": "tool_call", "id": "c2", "name": "read", "arguments": {"path": "b"}}
                ]
            }),
        );
        log.emit("tool/call", serde_json::json!({"call_id": "c1", "name": "read", "args": {"path": "a"}}));
        log.emit("tool/call", serde_json::json!({"call_id": "c2", "name": "read", "args": {"path": "b"}}));
        log.emit("tool/result", serde_json::json!({"call_id": "c1", "status": "ok", "preview": "file a contents"}));
        // Crash before c2's result was recorded; user continues.
        log.emit("message/user", serde_json::json!({"content": "next"}));
        let msgs = derive_messages(log.events());
        assert_tool_pairs_balanced(&msgs);
        let results = &msgs[2].content;
        assert_eq!(results.len(), 2, "real result + one synthetic result: {results:?}");
        match (&results[0], &results[1]) {
            (Block::ToolResult { call_id: a, content: ca, is_error: ea }, Block::ToolResult { call_id: b, content: cb, is_error: eb }) => {
                assert_eq!(a, "c1");
                assert!(!*ea);
                assert!(ca[0].as_text().unwrap().contains("file a contents"));
                assert_eq!(b, "c2");
                assert!(*eb);
                assert_eq!(cb[0].as_text().unwrap(), unknown_tool_result_text("read"));
            }
            other => panic!("unexpected blocks {other:?}"),
        }
        assert_eq!(msgs[3].text(), "next");
    }

    /// Minimal valid 1x1 RGBA PNG.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08,
        0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00,
        0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn derive_messages_attaches_cua_screenshots_to_tool_results() {
        let dir = std::env::temp_dir().join(format!("tea_session_cua_shot_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.png");
        std::fs::write(&png, TINY_PNG).unwrap();

        let mut log = EventLog::new("ses_shot");
        log.emit("message/user", serde_json::json!({"content": "take a screenshot"}));
        log.emit(
            "message/assistant",
            serde_json::json!({
                "blocks": [{"type": "tool_call", "id": "c1", "name": "computer", "arguments": {"action": "screenshot", "window_id": "w1"}}],
                "usage": {"input_tokens": 10, "output_tokens": 2}
            }),
        );
        log.emit("tool/call", serde_json::json!({"call_id": "c1", "name": "computer", "args": {"action": "screenshot", "window_id": "w1"}}));
        log.emit("cua/screenshot", serde_json::json!({"call_id": "c1", "path": png.to_string_lossy(), "width": 1, "height": 1, "window_id": "w1"}));
        log.emit("tool/result", serde_json::to_value(ToolResult::ok("c1", "screenshot w1 saved (1x1 px)")).unwrap());
        log.emit("turn/ended", serde_json::json!({"outcome": "finished"}));

        let msgs = derive_messages(log.events());
        let results = &msgs[2].content;
        match &results[0] {
            Block::ToolResult { call_id, content, is_error } => {
                assert_eq!(call_id, "c1");
                assert!(!*is_error);
                assert!(content[0].as_text().unwrap().contains("screenshot w1 saved"), "{content:?}");
                assert!(
                    content.iter().any(|b| matches!(b, Block::Image { media_type, data } if media_type == "image/png" && !data.is_empty())),
                    "screenshot image appended to the tool result: {content:?}"
                );
            }
            other => panic!("unexpected block {other:?}"),
        }

        // A missing PNG path is skipped without panicking; the text block stays.
        log.emit("message/assistant", serde_json::json!({"blocks": [{"type": "tool_call", "id": "c2", "name": "computer", "arguments": {}}]}));
        log.emit("tool/call", serde_json::json!({"call_id": "c2", "name": "computer", "args": {}}));
        log.emit("cua/screenshot", serde_json::json!({"call_id": "c2", "path": dir.join("missing.png").to_string_lossy(), "width": 1, "height": 1}));
        log.emit("tool/result", serde_json::to_value(ToolResult::ok("c2", "screenshot saved")).unwrap());
        let msgs = derive_messages(log.events());
        let c2 = msgs
            .iter()
            .flat_map(|m| m.content.iter())
            .find_map(|b| match b {
                Block::ToolResult { call_id, content, .. } if call_id == "c2" => Some(content),
                _ => None,
            })
            .expect("c2 result projected");
        assert_eq!(c2.len(), 1, "missing screenshot file is skipped: {c2:?}");
        assert!(c2[0].as_text().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn derive_messages_honours_context_snapshot_and_folds_later_events() {
        let mut log = EventLog::new("ses_snap");
        log.emit("message/user", serde_json::json!({"content": "old task"}));
        log.emit(
            "message/assistant",
            serde_json::json!({"blocks": [{"type": "text", "text": "old answer"}], "usage": {"input_tokens": 5, "output_tokens": 1}}),
        );
        log.emit("message/user", serde_json::json!({"content": "second turn"}));
        log.emit(
            "message/assistant",
            serde_json::json!({"blocks": [{"type": "text", "text": "second answer"}], "usage": {"input_tokens": 6, "output_tokens": 1}}),
        );
        assert_eq!(derive_messages(log.events()).len(), 4);
        // Snapshot: a compacted history (task message carrying the [compacted] summary + kept recent answer).
        let snapshot = vec![
            Message {
                role: Role::User,
                content: vec![Block::text("old task\n[compacted] 2 earlier messages folded"), Block::text("summary body")],
                usage: None,
            },
            Message::assistant(vec![Block::text("kept recent answer")]),
        ];
        log.emit("context/snapshot", serde_json::json!({"messages": snapshot, "reason": "manual"}));
        let msgs = derive_messages(log.events());
        assert_eq!(msgs.len(), 2, "snapshot replaces everything before it: {msgs:?}");
        assert!(msgs[0].text().contains("[compacted]"), "{:?}", msgs[0]);
        assert_eq!(msgs[1].text(), "kept recent answer");
        // A system message inside a snapshot is stripped.
        let with_sys = vec![Message::system("sys"), Message::user("task after sys snapshot")];
        log.emit("context/snapshot", serde_json::json!({"messages": with_sys, "reason": "manual"}));
        let msgs = derive_messages(log.events());
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, Role::User);
        // Events after the snapshot keep folding on top.
        log.emit("message/user", serde_json::json!({"content": "next ask"}));
        log.emit(
            "message/assistant",
            serde_json::json!({"blocks": [{"type": "text", "text": "next answer"}], "usage": {"input_tokens": 7, "output_tokens": 1}}),
        );
        let msgs = derive_messages(log.events());
        assert_eq!(msgs.len(), 3, "{msgs:?}");
        assert_eq!(msgs[1].text(), "next ask");
        assert_eq!(msgs[2].text(), "next answer");
    }
}
