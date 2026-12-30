//! Best-effort legacy view of a Tea session's `events.jsonl`.
//!
//! Older sessions (and sessions written before the kernel started appending
//! `trace.jsonl`) only have their event log. The event log does not contain
//! the wire request sent to the model, so the records produced here carry
//! `request: None` and a [`LEGACY_NOTE`] explaining the gap. Everything the
//! events do contain is preserved:
//!
//! * `message/user` → remembered as `user_input` for the following calls.
//! * `message/assistant` → one [`TraceRecord`] per non-empty assistant message
//!   (`blocks`: `text`, `reasoning`/`thinking`, `tool_call`), with
//!   `stop_reason` and `usage` when present. Empty-block stream-boundary
//!   events (retry discards) are skipped.
//! * `tool/result` → attached to the record whose `tool_call` id matches
//!   (`preview` as `output`, `is_error` when `status != "ok"`).

use crate::model::{CallRole, ModelResponse, ToolCallView, ToolResultView, TraceRecord, TraceSource, TraceUsage};
use crate::time::parse_rfc3339_ms;
use serde_json::Value;
use std::fs;
use std::path::Path;

/// Note attached to every record reconstructed from `events.jsonl`.
pub const LEGACY_NOTE: &str = "legacy events.jsonl view: the wire request sent to the model is not stored in the event log (request unavailable; user input, response blocks, tool calls and tool results only)";

/// Parse `<session dir>/events.jsonl` into [`TraceRecord`]s (best effort).
///
/// Malformed lines are skipped. Returns an empty vector when the file cannot
/// be read.
pub fn parse_tea_events(path: &Path) -> Vec<TraceRecord> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut records: Vec<TraceRecord> = Vec::new();
    let mut session_id = String::new();
    let mut last_user: Option<String> = None;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if session_id.is_empty() {
            if let Some(id) = value.get("session_id").and_then(Value::as_str) {
                session_id = id.to_string();
            }
        }
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        let data = value.get("data").cloned().unwrap_or(Value::Null);
        let ts_ms = value.get("ts").and_then(Value::as_str).and_then(parse_rfc3339_ms).unwrap_or(0);
        match kind {
            "message/user" => {
                if let Some(content) = data.get("content").and_then(Value::as_str) {
                    last_user = Some(content.to_string());
                }
            }
            "message/assistant" => {
                let Some(response) = response_from_data(&data) else {
                    continue;
                };
                let seq = records.len() as u64 + 1;
                records.push(TraceRecord {
                    seq,
                    ts_ms,
                    session_id: session_id.clone(),
                    source: TraceSource::Tea,
                    role: CallRole::Main,
                    role_label: None,
                    user_input: last_user.clone(),
                    request: None,
                    response: Some(response),
                    tool_results: Vec::new(),
                    note: Some(LEGACY_NOTE.to_string()),
                });
            }
            "tool/result" => {
                let call_id = data.get("call_id").and_then(Value::as_str).unwrap_or("");
                if call_id.is_empty() {
                    continue;
                }
                // Attach to the most recent record that requested this call.
                if let Some(record) = records.iter_mut().rev().find(|r| r.response.as_ref().is_some_and(|resp| resp.tool_calls.iter().any(|c| c.id == call_id)))
                {
                    let name = record.response.as_ref().and_then(|resp| resp.tool_calls.iter().find(|c| c.id == call_id)).map(|c| c.name.clone());
                    let status = data.get("status").and_then(Value::as_str).unwrap_or("");
                    record.tool_results.push(ToolResultView {
                        call_id: call_id.to_string(),
                        name,
                        output: data.get("preview").and_then(Value::as_str).unwrap_or("").to_string(),
                        is_error: !status.is_empty() && status != "ok",
                    });
                }
            }
            _ => {}
        }
    }
    records
}

/// Build a [`ModelResponse`] from a `message/assistant` event's `data`.
/// Returns `None` for empty-block boundary events (e.g. retry discards).
fn response_from_data(data: &Value) -> Option<ModelResponse> {
    let blocks = data.get("blocks").and_then(Value::as_array)?;
    if blocks.is_empty() {
        return None;
    }
    let mut texts: Vec<String> = Vec::new();
    let mut thinking: Vec<String> = Vec::new();
    let mut signature: Option<String> = None;
    let mut tool_calls: Vec<ToolCallView> = Vec::new();
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "text" => {
                if let Some(text) = block.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                    texts.push(text.to_string());
                }
            }
            "reasoning" | "thinking" => {
                if let Some(text) = block.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                    thinking.push(text.to_string());
                }
                if signature.is_none() {
                    signature = block.get("signature").and_then(Value::as_str).map(str::to_string);
                }
            }
            "tool_call" => {
                tool_calls.push(ToolCallView {
                    id: block.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                    name: block.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                    arguments: block.get("arguments").cloned().unwrap_or(Value::Null),
                });
            }
            _ => {}
        }
    }
    if texts.is_empty() && thinking.is_empty() && tool_calls.is_empty() {
        return None;
    }
    Some(ModelResponse {
        text: texts.join("\n\n"),
        reasoning: (!thinking.is_empty()).then(|| thinking.join("\n\n")),
        reasoning_signature: signature,
        tool_calls,
        finish_reason: data.get("stop_reason").and_then(Value::as_str).map(str::to_string),
        usage: data.get("usage").and_then(usage_from_value),
    })
}

fn usage_from_value(usage: &Value) -> Option<TraceUsage> {
    if !usage.is_object() {
        return None;
    }
    let field = |names: &[&str]| -> u64 { names.iter().find_map(|name| usage.get(*name).and_then(Value::as_u64)).unwrap_or(0) };
    Some(TraceUsage {
        input_tokens: field(&["input_tokens"]),
        output_tokens: field(&["output_tokens"]),
        cache_read_tokens: field(&["cache_read_tokens", "cache_read_input_tokens"]),
        cache_write_tokens: field(&["cache_creation_tokens", "cache_write_tokens", "cache_creation_input_tokens"]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use crate::time::parse_rfc3339_ms;
    use serde_json::json;
    use std::fs;

    #[test]
    fn legacy_note_is_non_empty() {
        assert!(!LEGACY_NOTE.is_empty());
    }

    /// One event line in the exact envelope `tea_protocol::EventLog` writes.
    fn event_line(seq: u64, ts: &str, kind: &str, data: Value) -> String {
        serde_json::to_string(&json!({
            "v": 1,
            "id": format!("evt_{seq}"),
            "seq": seq,
            "ts": ts,
            "session_id": "ses_events",
            "parent_id": null,
            "type": kind,
            "data": data,
        }))
        .unwrap()
    }

    #[test]
    fn parses_kernel_event_shapes_into_records() {
        let tmp = TempDir::new("tea_events_kernel");
        let path = tmp.path().join("events.jsonl");
        let lines = vec![
            event_line(1, "2026-12-29T03:00:00Z", "session/created", json!({"cwd": "."})),
            event_line(2, "2026-12-29T03:00:01Z", "turn/started", json!({"input": "fix the bug"})),
            event_line(3, "2026-12-29T03:00:01.100Z", "message/user", json!({"content": "fix the bug"})),
            // Kernel message/assistant: blocks (reasoning/text/tool_call) + usage + stop_reason.
            event_line(
                4,
                "2026-12-29T03:00:05.250Z",
                "message/assistant",
                json!({
                    "blocks": [
                        {"type": "reasoning", "text": "let me think", "signature": "sig-x"},
                        {"type": "text", "text": "Inspecting."},
                        {"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "dir"}}
                    ],
                    "usage": {"input_tokens": 10, "output_tokens": 4, "cache_read_tokens": 3, "cache_creation_tokens": 2},
                    "stop_reason": "tool_calls"
                }),
            ),
            // Kernel tool/result: serialized ToolResult.
            event_line(
                5,
                "2026-12-29T03:00:06Z",
                "tool/result",
                json!({"call_id": "c1", "status": "ok", "exit_code": 0, "preview": "ok output", "truncated": false, "duration_ms": 3, "changed_paths": []}),
            ),
            // Stream-boundary discard: empty blocks, skipped.
            event_line(
                6,
                "2026-12-29T03:00:07Z",
                "message/assistant",
                json!({"blocks": [], "usage": null, "stop_reason": "discarded", "reason": "stream_retry"}),
            ),
            event_line(7, "2026-12-29T03:00:08Z", "message/user", json!({"content": "second prompt"})),
            event_line(
                8,
                "2026-12-29T03:00:09Z",
                "message/assistant",
                json!({
                    "blocks": [
                        {"type": "text", "text": "Part A"},
                        {"type": "text", "text": "Part B"},
                        {"type": "tool_call", "id": "c2", "name": "read", "arguments": {"path": "a.rs"}}
                    ],
                    "usage": {"input_tokens": 20, "output_tokens": 5, "cache_read_tokens": 0, "cache_creation_tokens": 1},
                    "stop_reason": "tool_calls"
                }),
            ),
            event_line(
                9,
                "2026-12-29T03:00:10Z",
                "tool/result",
                json!({"call_id": "c2", "status": "error", "preview": "boom", "truncated": false, "duration_ms": 1}),
            ),
            // Partial cancelled message: usage null, keeps the partial blocks.
            event_line(
                10,
                "2026-12-29T03:00:11Z",
                "message/assistant",
                json!({
                    "blocks": [{"type": "reasoning", "text": "partial thought"}, {"type": "text", "text": "partial answer"}],
                    "usage": null,
                    "stop_reason": "cancelled",
                    "partial": true
                }),
            ),
            "{torn line".to_string(),
        ];
        fs::write(&path, lines.join("\n") + "\n").unwrap();

        let records = parse_tea_events(&path);
        assert_eq!(records.len(), 3);
        for (i, record) in records.iter().enumerate() {
            assert_eq!(record.seq, i as u64 + 1);
            assert_eq!(record.session_id, "ses_events");
            assert_eq!(record.source, TraceSource::Tea);
            assert_eq!(record.role, CallRole::Main);
            assert!(record.request.is_none(), "the legacy event log never contains the wire request");
            assert_eq!(record.note.as_deref(), Some(LEGACY_NOTE));
        }

        // Record 1: first assistant message + its tool result.
        let r1 = &records[0];
        assert_eq!(r1.ts_ms, parse_rfc3339_ms("2026-12-29T03:00:05.250Z").unwrap());
        assert_eq!(r1.user_input.as_deref(), Some("fix the bug"));
        let resp1 = r1.response.as_ref().unwrap();
        assert_eq!(resp1.text, "Inspecting.");
        assert_eq!(resp1.reasoning.as_deref(), Some("let me think"));
        assert_eq!(resp1.reasoning_signature.as_deref(), Some("sig-x"));
        assert_eq!(resp1.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(resp1.usage, Some(TraceUsage { input_tokens: 10, output_tokens: 4, cache_read_tokens: 3, cache_write_tokens: 2 }));
        assert_eq!(resp1.tool_calls, vec![ToolCallView { id: "c1".into(), name: "shell".into(), arguments: json!({"command": "dir"}) }]);
        assert_eq!(r1.tool_results, vec![ToolResultView { call_id: "c1".into(), name: Some("shell".into()), output: "ok output".into(), is_error: false }]);

        // Record 2: new user input, texts joined, error tool result attached.
        let r2 = &records[1];
        assert_eq!(r2.user_input.as_deref(), Some("second prompt"));
        let resp2 = r2.response.as_ref().unwrap();
        assert_eq!(resp2.text, "Part A\n\nPart B");
        assert!(resp2.reasoning.is_none());
        assert_eq!(resp2.usage, Some(TraceUsage { input_tokens: 20, output_tokens: 5, cache_read_tokens: 0, cache_write_tokens: 1 }));
        assert_eq!(r2.tool_results, vec![ToolResultView { call_id: "c2".into(), name: Some("read".into()), output: "boom".into(), is_error: true }]);

        // Record 3: partial cancelled message keeps its blocks and has no usage.
        let r3 = &records[2];
        assert_eq!(r3.user_input.as_deref(), Some("second prompt"));
        let resp3 = r3.response.as_ref().unwrap();
        assert_eq!(resp3.text, "partial answer");
        assert_eq!(resp3.reasoning.as_deref(), Some("partial thought"));
        assert_eq!(resp3.reasoning_signature, None);
        assert_eq!(resp3.finish_reason.as_deref(), Some("cancelled"));
        assert_eq!(resp3.usage, None);
        assert!(r3.tool_results.is_empty());
    }

    #[test]
    fn missing_file_yields_no_records() {
        let tmp = TempDir::new("tea_events_missing");
        assert!(parse_tea_events(&tmp.path().join("absent.jsonl")).is_empty());
    }
}
