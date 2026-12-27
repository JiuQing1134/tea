use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Append-only event envelope (§16.1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub v: u32,
    pub id: String,
    pub seq: u64,
    pub ts: String,
    pub session_id: String,
    pub parent_id: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub data: serde_json::Value,
}

pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// In-memory + optional JSONL-backed event log.
pub struct EventLog {
    pub session_id: String,
    events: Vec<Event>,
    next_seq: u64,
    file: Option<PathBuf>,
    /// Sticky append failure. Once any durable event cannot be written, later
    /// events stay in memory for diagnostics but are not appended out of order;
    /// callers must fail closed before starting another side effect.
    write_error: Option<String>,
}

impl EventLog {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self { session_id: session_id.into(), events: Vec::new(), next_seq: 1, file: None, write_error: None }
    }

    pub fn with_file(session_id: impl Into<String>, path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(Self { session_id: session_id.into(), events: Vec::new(), next_seq: 1, file: Some(path), write_error: None })
    }

    pub fn set_file(&mut self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        self.file = Some(path);
        Ok(())
    }

    /// Rebuild a log from an existing JSONL file (crash recovery, §16.1).
    /// A truncated or malformed trailing line is skipped: the append-only writer
    /// may have been killed mid-write. The log keeps appending to the same file
    /// with `seq` continuing after the last valid event.
    pub fn replay(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path)?;
        // If the previous writer died mid-line, terminate the torn line so
        // events appended after recovery start on a fresh line.
        if !content.is_empty() && !content.ends_with('\n') {
            if let Ok(mut f) = OpenOptions::new().append(true).open(path) {
                let _ = f.write_all(b"\n");
            }
        }
        let mut events: Vec<Event> = Vec::new();
        let mut next_seq = 1u64;
        let mut session_id = String::new();
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Event>(line) else {
                continue;
            };
            if session_id.is_empty() {
                session_id = ev.session_id.clone();
            }
            next_seq = next_seq.max(ev.seq + 1);
            events.push(ev);
        }
        Ok(Self { session_id, events, next_seq, file: Some(path.to_path_buf()), write_error: None })
    }

    /// Emit a synthetic `tool/result` with `status: "unknown"` for every tool
    /// call that has no recorded result (used after a crash).
    pub fn mark_orphans_unknown(&mut self) -> Vec<String> {
        let orphans = self.orphan_calls();
        for id in &orphans {
            self.emit("tool/result", unknown_tool_result(id));
        }
        orphans
    }

    pub fn emit(&mut self, kind: impl Into<String>, mut data: serde_json::Value) -> &Event {
        // Secret redaction (Phase 5): events are persistent and may be read by
        // the UI/model/CLI, so credential-looking strings never land verbatim.
        crate::redact::redact_json(&mut data);
        let ev = Event {
            v: 1,
            id: format!("evt_{}", uuid::Uuid::new_v4().simple()),
            seq: self.next_seq,
            ts: now_rfc3339(),
            session_id: self.session_id.clone(),
            parent_id: None,
            kind: kind.into(),
            data,
        };
        self.next_seq += 1;
        if self.write_error.is_none() {
            if let Some(path) = &self.file {
                let write_result = (|| -> std::io::Result<()> {
                    let mut line = serde_json::to_string(&ev).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
                    line.push('\n');
                    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
                    file.write_all(line.as_bytes())?;
                    file.sync_data()?;
                    Ok(())
                })();
                if let Err(error) = write_result {
                    self.write_error = Some(format!("cannot append event {} to {}: {error}", ev.seq, path.display()));
                }
            }
        }
        self.events.push(ev);
        self.events.last().expect("just pushed")
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// First durable append failure, if the log can no longer be trusted to
    /// represent every event in order.
    pub fn write_error(&self) -> Option<&str> {
        self.write_error.as_deref()
    }

    pub fn to_ndjson(&self) -> String {
        self.events.iter().filter_map(|e| serde_json::to_string(e).ok()).collect::<Vec<_>>().join("\n")
    }

    /// Replay helper: tool call ids that never received a result (crash recovery, §16.1).
    pub fn orphan_calls(&self) -> Vec<String> {
        orphan_calls(&self.events)
    }
}

/// Preview text used for synthetic `tool/result` events that stand in for a
/// tool call whose real result was never recorded (crash, hard budget stop, or
/// a fork/rewind cut inside a tool-call/result pair).
pub const UNKNOWN_RESULT_PREVIEW: &str = "no tool result recorded before crash; outcome unknown (do not assume success)";

/// Payload of a synthetic `unknown` `tool/result` event. Shared by
/// [`EventLog::mark_orphans_unknown`] and `tessera_session::fork_events` so
/// both write the exact same event shape.
pub fn unknown_tool_result(call_id: &str) -> serde_json::Value {
    serde_json::json!({
        "call_id": call_id,
        "status": "unknown",
        "preview": UNKNOWN_RESULT_PREVIEW,
    })
}

/// Tool call ids in `events` that never received a `tool/result`, in call
/// order.
///
/// A call is recognised from both `tool/call` events and the `tool_call`
/// blocks of `message/assistant` events. The kernel writes `message/assistant`
/// (carrying the tool_calls) before `tool/call` and `tool/result`, so a crash
/// between them — or a hard stop before `tool/call` is emitted (budget) —
/// leaves the assistant block without a result. (Alternative considered:
/// emit `tool/call` before/with the assistant message; rejected because it
/// would change the event order renderers/eval rely on and would not cover a
/// fork/rewind cut inside the pair.)
///
/// A `context/snapshot` replaces the projected history: calls/results before
/// it no longer belong to the model-facing conversation, so the scan restarts
/// from the snapshot's own messages.
pub fn orphan_calls(events: &[Event]) -> Vec<String> {
    let mut called: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut resulted: std::collections::HashSet<String> = std::collections::HashSet::new();
    for e in events {
        match e.kind.as_str() {
            "message/assistant" => {
                if let Some(blocks) = e.data.get("blocks").and_then(|v| v.as_array()) {
                    for b in blocks {
                        if b.get("type").and_then(|v| v.as_str()) == Some("tool_call") {
                            if let Some(id) = b.get("id").and_then(|v| v.as_str()) {
                                if seen.insert(id.to_string()) {
                                    called.push(id.to_string());
                                }
                            }
                        }
                    }
                }
            }
            "tool/call" => {
                if let Some(id) = e.data.get("call_id").and_then(|v| v.as_str()) {
                    if seen.insert(id.to_string()) {
                        called.push(id.to_string());
                    }
                }
            }
            "tool/result" => {
                if let Some(id) = e.data.get("call_id").and_then(|v| v.as_str()) {
                    resulted.insert(id.to_string());
                }
            }
            "context/snapshot" => {
                called.clear();
                seen.clear();
                resulted.clear();
                if let Some(msgs) = e.data.get("messages").and_then(|v| v.as_array()) {
                    for m in msgs {
                        let Ok(msg) = serde_json::from_value::<crate::Message>(m.clone()) else {
                            continue;
                        };
                        for b in msg.content {
                            match b {
                                crate::Block::ToolCall { id, .. } => {
                                    if seen.insert(id.clone()) {
                                        called.push(id);
                                    }
                                }
                                crate::Block::ToolResult { call_id, .. } => {
                                    resulted.insert(call_id);
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    called.into_iter().filter(|id| !resulted.contains(id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seq_monotonic_and_orphans() {
        let mut log = EventLog::new("ses_test");
        log.emit("session/created", serde_json::json!({"cwd": "."}));
        log.emit("tool/call", serde_json::json!({"call_id": "c1", "name": "read"}));
        assert_eq!(log.orphan_calls(), vec!["c1".to_string()]);
        log.emit("tool/result", serde_json::json!({"call_id": "c1", "status": "ok"}));
        assert!(log.orphan_calls().is_empty());
        let seqs: Vec<u64> = log.events().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3]);
        let line = log.events().last().unwrap();
        assert_eq!(line.kind, "tool/result");
    }

    #[test]
    fn replay_recovers_from_truncated_tail() {
        let dir = std::env::temp_dir().join(format!("tessera_evlog_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        {
            let mut log = EventLog::with_file("ses_replay", &path).unwrap();
            log.emit("session/created", serde_json::json!({"cwd": "."}));
            log.emit("tool/call", serde_json::json!({"call_id": "c1", "name": "read"}));
        }
        // Simulate a writer killed mid-line.
        {
            use std::io::Write;
            let mut f = OpenOptions::new().append(true).open(&path).unwrap();
            write!(f, "{{\"v\":1,\"id\":\"evt_torn\",\"seq\":3").unwrap();
        }
        let mut log = EventLog::replay(&path).unwrap();
        assert_eq!(log.session_id, "ses_replay");
        assert_eq!(log.len(), 2);
        assert_eq!(log.orphan_calls(), vec!["c1".to_string()]);
        let marked = log.mark_orphans_unknown();
        assert_eq!(marked, vec!["c1".to_string()]);
        assert!(log.orphan_calls().is_empty());
        let ev = log.emit("turn/ended", serde_json::json!({"outcome": "interrupted"}));
        assert_eq!(ev.seq, 4);
        // Replay again: all 4 events readable from disk.
        let again = EventLog::replay(&path).unwrap();
        assert_eq!(again.len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_failure_is_explicit_and_sticky() {
        let dir = std::env::temp_dir().join(format!("tessera_evlog_write_fail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        std::fs::create_dir(&path).unwrap();
        let mut log = EventLog::with_file("ses_write_fail", &path).unwrap();
        log.emit("turn/started", serde_json::json!({}));
        let first = log.write_error().unwrap().to_string();
        assert!(first.contains("cannot append event 1"), "{first}");
        assert_eq!(log.len(), 1, "the in-memory diagnostic event is retained");

        std::fs::remove_dir(&path).unwrap();
        log.emit("message/user", serde_json::json!({"content": "x"}));
        assert_eq!(log.write_error(), Some(first.as_str()), "a failed prefix must stay sticky rather than appending a later gap");
        assert!(!path.exists(), "later events must not silently repair the gap");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn orphan_calls_detects_assistant_tool_calls_without_results() {
        let mut log = EventLog::new("ses_orphan_blocks");
        // Crash between message/assistant and tool/call: no tool/call event at all.
        log.emit(
            "message/assistant",
            serde_json::json!({
                "blocks": [
                    {"type": "text", "text": "running"},
                    {"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "echo hi"}}
                ]
            }),
        );
        assert_eq!(log.orphan_calls(), vec!["c1".to_string()]);
        // `tool/call` for the same id must not duplicate the orphan.
        log.emit("tool/call", serde_json::json!({"call_id": "c1", "name": "shell", "args": {}}));
        log.emit("tool/call", serde_json::json!({"call_id": "c2", "name": "shell", "args": {}}));
        assert_eq!(log.orphan_calls(), vec!["c1".to_string(), "c2".to_string()]);
        // Marking appends one unknown result per orphan with the shared shape.
        let marked = log.mark_orphans_unknown();
        assert_eq!(marked, vec!["c1".to_string(), "c2".to_string()]);
        assert!(log.orphan_calls().is_empty());
        let last = log.events().last().unwrap();
        assert_eq!(last.kind, "tool/result");
        assert_eq!(last.data["status"], "unknown");
        assert_eq!(last.data["preview"], UNKNOWN_RESULT_PREVIEW);

        // A partial result only leaves the remaining call orphaned.
        log.emit(
            "message/assistant",
            serde_json::json!({
                "blocks": [
                    {"type": "tool_call", "id": "c3", "name": "read", "arguments": {}},
                    {"type": "tool_call", "id": "c4", "name": "read", "arguments": {}}
                ]
            }),
        );
        log.emit("tool/result", serde_json::json!({"call_id": "c3", "status": "ok"}));
        assert_eq!(log.orphan_calls(), vec!["c4".to_string()]);

        // A context/snapshot supersedes earlier calls: pre-snapshot orphans are
        // dropped, while dangling calls inside the snapshot itself are seen.
        let snapshot = vec![crate::Message {
            role: crate::Role::Assistant,
            content: vec![crate::Block::ToolCall { id: "snap1".into(), name: "read".into(), arguments: serde_json::json!({}) }],
            usage: None,
        }];
        log.emit("context/snapshot", serde_json::json!({"messages": snapshot, "reason": "manual"}));
        assert_eq!(log.orphan_calls(), vec!["snap1".to_string()]);
    }
}
