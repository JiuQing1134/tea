//! Session event projection, resume and fork (M1).
//!
//! The append-only event log is the source of truth; `derive_messages` folds it
//! back into the exact message sequence the model would have seen, so a
//! session can be resumed or forked without storing a second copy of history.

use std::collections::HashMap;
use tessera_protocol::{Block, Event, Message, Role, ToolResult, Usage};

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

/// Project events into model-facing messages (system prompt excluded; the
/// caller prepends the current system prompt on resume).
pub fn derive_messages(events: &[Event]) -> Vec<Message> {
    let mut messages: Vec<Message> = Vec::new();
    let mut pending: Vec<Block> = Vec::new();
    let mut call_names: HashMap<String, String> = HashMap::new();

    for e in events {
        match e.kind.as_str() {
            "message/user" => {
                flush_pending(&mut messages, &mut pending);
                if let Some(content) = e.data.get("content").and_then(|v| v.as_str()) {
                    messages.push(Message::user(content));
                }
            }
            "message/assistant" => {
                flush_pending(&mut messages, &mut pending);
                let blocks: Vec<Block> = e
                    .data
                    .get("blocks")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                if blocks.is_empty() {
                    continue;
                }
                let usage: Option<Usage> = e
                    .data
                    .get("usage")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok());
                messages.push(Message { role: Role::Assistant, content: blocks, usage });
            }
            "tool/call" => {
                if let (Some(id), Some(name)) = (
                    e.data.get("call_id").and_then(|v| v.as_str()),
                    e.data.get("name").and_then(|v| v.as_str()),
                ) {
                    call_names.insert(id.to_string(), name.to_string());
                }
            }
            "tool/result" => {
                let Ok(tr) = serde_json::from_value::<ToolResult>(e.data.clone()) else {
                    continue;
                };
                let name = call_names.get(&tr.call_id).map(String::as_str).unwrap_or("tool");
                let text = tr.content_text(name);
                pending.push(Block::ToolResult {
                    call_id: tr.call_id.clone(),
                    content: vec![Block::text(text)],
                    is_error: tr.status.is_error(),
                });
            }
            "turn/ended" => flush_pending(&mut messages, &mut pending),
            // Manual or automatic compaction committed a compacted history
            // (summary + kept recent messages): replace everything projected so far.
            "context/snapshot" => {
                flush_pending(&mut messages, &mut pending);
                if let Some(parsed) = e
                    .data
                    .get("messages")
                    .and_then(|v| serde_json::from_value::<Vec<Message>>(v.clone()).ok())
                {
                    messages = parsed.into_iter().filter(|m| m.role != Role::System).collect();
                    call_names.clear();
                }
            }
            _ => {}
        }
    }
    flush_pending(&mut messages, &mut pending);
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
pub fn fork_events(events: &[Event], upto_seq: u64, new_session_id: &str) -> Vec<Event> {
    events
        .iter()
        .filter(|e| e.seq <= upto_seq)
        .map(|e| {
            let mut copied = e.clone();
            copied.id = format!("evt_{}", uuid_like());
            copied.parent_id = Some(e.id.clone());
            copied.session_id = new_session_id.to_string();
            copied
        })
        .collect()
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
    use tessera_protocol::{EventLog, ToolStatus};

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
        let res = ToolResult {
            call_id: "c1".into(),
            status: ToolStatus::Error,
            exit_code: Some(101),
            preview: "test failed".into(),
            ..ToolResult::ok("c1", "")
        };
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
        assert_eq!(forked.len(), 3);
        assert!(forked.iter().all(|e| e.session_id == "ses_b"));
        assert_eq!(forked[0].parent_id.as_deref(), Some(events[0].id.as_str()));
        assert_ne!(forked[0].id, events[0].id);
        let msgs = derive_messages(&forked);
        assert_eq!(msgs.len(), 2); // user + assistant (no tool result yet)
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
