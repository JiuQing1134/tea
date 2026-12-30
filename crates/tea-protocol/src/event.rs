use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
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

/// Name of the exclusive writer lock kept next to an event log (in the
/// session/artifact directory). Never deleted by [`EventLog`].
const WRITER_LOCK_FILENAME: &str = ".writer.lock";
/// Best-effort writer-lock wait budget before continuing without the lock.
const WRITER_LOCK_TIMEOUT: Duration = Duration::from_millis(2000);
/// Poll interval while waiting for a contended writer lock.
const WRITER_LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(25);

/// Exclusive OS lock on `<log dir>/.writer.lock`, held for as long as the
/// guard (and its [`File`]) lives. Dropping it releases the lock; the lock
/// file itself is intentionally kept.
struct WriterLock {
    file: File,
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

/// Serializes file-backed `emit` within this process (keyed by log path), so
/// concurrent `EventLog` handles on one file never race on seq allocation.
static APPEND_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn append_lock_for(path: &Path) -> Arc<Mutex<()>> {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().map(|cwd| cwd.join(path)).unwrap_or_else(|_| path.to_path_buf())
        }
    });
    let mut map = APPEND_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}

fn trim_line_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some((first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Highest `seq` among the last complete parseable event lines of `file`.
/// Reads backwards in chunks so the common path scans only the tail.
fn last_persisted_seq(file: &mut File) -> Option<u64> {
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut start = len;
    loop {
        let chunk = start.min(64 * 1024);
        start -= chunk;
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut part = vec![0u8; chunk as usize];
        file.read_exact(&mut part).ok()?;
        part.extend_from_slice(&buf);
        buf = part;
        for line in buf.rsplit(|&b| b == b'\n') {
            let line = trim_line_bytes(line);
            if line.is_empty() {
                continue;
            }
            if let Ok(ev) = serde_json::from_slice::<Event>(line) {
                return Some(ev.seq);
            }
        }
        if start == 0 {
            return None;
        }
    }
}

/// Try to take the exclusive writer lock next to `log_path`.
///
/// Contention is retried every 25 ms for up to ~2 s. Any failure (contention
/// timeout, read-only directory, unsupported filesystem) is non-fatal and
/// returns `None`: the lock only coordinates writers, it must never prevent
/// logging.
fn try_acquire_writer_lock(log_path: &Path) -> Option<WriterLock> {
    let parent = match log_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let lock_path = parent.join(WRITER_LOCK_FILENAME);
    let contended = fs2::lock_contended_error().raw_os_error();
    let deadline = Instant::now() + WRITER_LOCK_TIMEOUT;
    loop {
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock_path).ok()?;
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Some(WriterLock { file }),
            Err(error) => {
                let is_contended = error.kind() == std::io::ErrorKind::WouldBlock || (contended.is_some() && error.raw_os_error() == contended);
                if !is_contended {
                    return None;
                }
                let now = Instant::now();
                if now >= deadline {
                    return None;
                }
                std::thread::sleep(WRITER_LOCK_RETRY_INTERVAL.min(deadline - now));
            }
        }
    }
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
    /// Best-effort exclusive lock on the log's directory, held until this log
    /// is dropped (or [`EventLog::set_file`] switches to another file).
    writer_lock: Option<WriterLock>,
}

impl EventLog {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self { session_id: session_id.into(), events: Vec::new(), next_seq: 1, file: None, write_error: None, writer_lock: None }
    }

    pub fn with_file(session_id: impl Into<String>, path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let writer_lock = try_acquire_writer_lock(&path);
        Ok(Self { session_id: session_id.into(), events: Vec::new(), next_seq: 1, file: Some(path), write_error: None, writer_lock })
    }

    pub fn set_file(&mut self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Release the previous directory's lock first: locking the same path
        // again from this process would contend with our own handle.
        self.writer_lock = None;
        let writer_lock = try_acquire_writer_lock(&path);
        self.file = Some(path);
        self.writer_lock = writer_lock;
        Ok(())
    }

    /// Rebuild a log from an existing JSONL file (crash recovery, §16.1).
    /// A truncated or malformed trailing line is skipped: the append-only writer
    /// may have been killed mid-write. The log keeps appending to the same file
    /// with `seq` continuing after the last valid event.
    pub fn replay(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref();
        // Read raw bytes and decode lossily (like `tea_session::format`'s
        // tolerant reader): a writer killed inside a multi-byte UTF-8 sequence
        // leaves an invalid trailing line, which must be skipped as torn rather
        // than making the whole log fail to replay. The torn line then fails
        // JSON parsing below and is skipped.
        let bytes = std::fs::read(path)?;
        let content = String::from_utf8_lossy(&bytes);
        // If the previous writer died mid-line, terminate the torn line so
        // events appended after recovery start on a fresh line.
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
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
            next_seq = next_seq.max(ev.seq.saturating_add(1));
            events.push(ev);
        }
        let writer_lock = try_acquire_writer_lock(path);
        Ok(Self { session_id, events, next_seq, file: Some(path.to_path_buf()), write_error: None, writer_lock })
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
        let mut ev = Event {
            v: 1,
            id: format!("evt_{}", uuid::Uuid::new_v4().simple()),
            seq: self.next_seq,
            ts: now_rfc3339(),
            session_id: self.session_id.clone(),
            parent_id: None,
            kind: kind.into(),
            data,
        };
        if self.write_error.is_none() {
            if let Some(path) = self.file.clone() {
                // INV-R-08: allocate the seq and append under an exclusive lock
                // on the log file (plus the in-process per-path mutex), reading
                // the last persisted seq while holding it. Concurrent EventLogs
                // (even across processes) therefore never write duplicate seqs.
                let path_lock = append_lock_for(&path);
                let _in_process = path_lock.lock().unwrap_or_else(|e| e.into_inner());
                let write_result = (|| -> std::io::Result<()> {
                    let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)?;
                    fs2::FileExt::lock_exclusive(&file)?;
                    let next_persisted = last_persisted_seq(&mut file).map(|last| last.saturating_add(1)).unwrap_or(1);
                    ev.seq = ev.seq.max(next_persisted);
                    let mut line = serde_json::to_string(&ev).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
                    line.push('\n');
                    file.seek(SeekFrom::End(0))?;
                    file.write_all(line.as_bytes())?;
                    file.sync_data()?;
                    let _ = fs2::FileExt::unlock(&file);
                    Ok(())
                })();
                if let Err(error) = write_result {
                    self.write_error = Some(format!("cannot append event {} to {}: {error}", ev.seq, path.display()));
                }
            }
        }
        self.next_seq = ev.seq.saturating_add(1);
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

    /// Path of the JSONL file this log appends to, if it is file-backed.
    pub fn file_path(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// True when this log currently holds the exclusive `.writer.lock` for its
    /// directory. Acquisition is best-effort, so `false` does not necessarily
    /// mean another writer holds the lock.
    pub fn holds_writer_lock(&self) -> bool {
        self.writer_lock.is_some()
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
/// [`EventLog::mark_orphans_unknown`] and `tea_session::fork_events` so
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
        let dir = std::env::temp_dir().join(format!("tea_evlog_test_{}", std::process::id()));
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
    fn replay_tolerates_torn_multibyte_utf8_tail() {
        let dir = std::env::temp_dir().join(format!("tea_evlog_utf8_tail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        {
            let mut log = EventLog::with_file("ses_utf8", &path).unwrap();
            log.emit("message/user", serde_json::json!({"content": "你好世界"}));
            log.emit("message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": "🚀 done"}]}));
        }
        // Simulate a writer killed in the middle of a multi-byte UTF-8
        // character on the second line.
        let full = std::fs::read(&path).unwrap();
        let emoji_at = full.windows(4).position(|w| w == "🚀".as_bytes()).expect("emoji bytes present");
        std::fs::write(&path, &full[..emoji_at + 2]).unwrap();
        assert!(std::str::from_utf8(&std::fs::read(&path).unwrap()).is_err(), "tail is invalid UTF-8");

        let mut log = EventLog::replay(&path).expect("torn multibyte tail must not fail replay");
        assert_eq!(log.len(), 1, "complete first line survives");
        assert_eq!(log.session_id, "ses_utf8");
        assert_eq!(log.events()[0].data["content"], "你好世界");
        let next = log.emit("turn/ended", serde_json::json!({"outcome": "interrupted"}));
        assert_eq!(next.seq, 2, "next_seq continues after the last complete event");
        let again = EventLog::replay(&path).unwrap();
        assert_eq!(again.len(), 2, "the torn line was terminated and skipped; the new event is readable");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_failure_is_explicit_and_sticky() {
        let dir = std::env::temp_dir().join(format!("tea_evlog_write_fail_{}", std::process::id()));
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

    #[test]
    fn writer_lock_is_held_while_open_moves_with_file_and_releases_on_drop() {
        let dir = std::env::temp_dir().join(format!("tea_evlog_writer_lock_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        {
            let mut log = EventLog::with_file("ses_lock", &path).unwrap();
            assert!(log.holds_writer_lock());
            assert_eq!(log.file_path(), Some(path.as_path()));
            assert!(dir.join(".writer.lock").is_file(), "lock file lives next to the log and is kept");
            log.emit("session/created", serde_json::json!({}));
        }
        // Dropping the log released the lock, so replay acquires it immediately.
        let log = EventLog::replay(&path).unwrap();
        assert!(log.holds_writer_lock(), "replay must also take the writer lock");
        assert_eq!(log.file_path(), Some(path.as_path()));
        drop(log);

        // set_file moves the lock to the new log's directory.
        let mut moved = EventLog::new("ses_moved");
        moved.set_file(&path).unwrap();
        assert!(moved.holds_writer_lock());
        let other_dir = dir.join("other");
        let other = other_dir.join("events.jsonl");
        moved.set_file(&other).unwrap();
        assert!(moved.holds_writer_lock());
        assert_eq!(moved.file_path(), Some(other.as_path()));
        assert!(other_dir.join(".writer.lock").is_file());
        // The previous directory's lock was released when switching files.
        let reacquired = EventLog::replay(&path).unwrap();
        assert!(reacquired.holds_writer_lock());
        drop(reacquired);
        drop(moved);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
