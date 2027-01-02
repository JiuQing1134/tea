//! Per-session trace store: one append-only JSONL file per session,
//! `<session dir>/trace.jsonl`, living in the same directory as the session's
//! `events.jsonl`.
//!
//! * No size cap, no truncation, no rolling drop: whatever the caller passes is
//!   written verbatim as one JSON line per model call.
//! * Deleting the session removes the trace with it: deleting the session
//!   directory (`fs::remove_dir_all`) removes `trace.jsonl`, and
//!   [`delete_trace`] removes just the trace file (for explicit delete flows
//!   and orphan cleanup).
//! * A torn trailing line (writer killed mid-write) is tolerated on read and
//!   never glued to the next appended record.

use crate::model::{TraceRecord, TraceSource};
use crate::time::now_ms;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Name of the per-session trace file inside the session directory.
pub const TRACE_FILE_NAME: &str = "trace.jsonl";

/// Path of the trace file for a session directory (`<dir>/trace.jsonl`).
pub fn trace_path(dir: &Path) -> PathBuf {
    dir.join(TRACE_FILE_NAME)
}

/// True when the session directory contains a trace file.
pub fn session_has_trace(dir: &Path) -> bool {
    trace_path(dir).is_file()
}

/// Remove `<dir>/trace.jsonl` if present. Returns `Ok(true)` when a file was
/// removed, `Ok(false)` when there was nothing to remove.
///
/// Call this from every chat-delete path that does not delete the whole
/// session directory. When the whole session directory is removed
/// (`fs::remove_dir_all`), the trace file inside it is removed with it.
pub fn delete_trace(dir: &Path) -> io::Result<bool> {
    match fs::remove_file(trace_path(dir)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Read every record of `<dir>/trace.jsonl` in file order.
///
/// Returns an empty vector when the file does not exist. Lines that fail to
/// parse — notably a torn final line left by a crashed writer — are skipped so
/// one partial write never hides the rest of the trace.
pub fn read_records(dir: &Path) -> io::Result<Vec<TraceRecord>> {
    Ok(read_trace_file(dir)?.0)
}

/// Append one record to `<dir>/trace.jsonl`, returning the stored copy with
/// its assigned `seq` (1-based; one past the highest existing `seq` and past
/// the number of existing lines). The session directory must already exist.
///
/// If the existing file ends in a torn line without a newline, a newline is
/// written before the new record so the new record starts on its own line.
pub fn append_record(dir: &Path, record: &TraceRecord) -> io::Result<TraceRecord> {
    let mut stored = record.clone();
    append_record_in_place(dir, &mut stored)?;
    Ok(stored)
}

/// Append `record` to `<dir>/trace.jsonl`, stamping its `seq` in place. Equivalent to
/// [`append_record`] but avoids cloning the (potentially large) record; the hot kernel
/// path uses this.
pub fn append_record_in_place(dir: &Path, record: &mut TraceRecord) -> io::Result<()> {
    let path = trace_path(dir);
    let mut cache = APPEND_CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = Instant::now();
    if cache.len() >= 64 {
        cache.retain(|_, entry| now.duration_since(entry.last_used) < Duration::from_secs(60));
    }
    if cache.len() >= 256 && !cache.contains_key(&path) {
        if let Some(oldest) = cache.iter().min_by_key(|(_, entry)| entry.last_used).map(|(key, _)| key.clone()) {
            cache.remove(&oldest);
        }
    }
    // Fast path: the previous append through this API recorded the file's
    // length/mtime, the next sequence number and an open append handle, so this
    // append is O(record) instead of re-reading and re-parsing the whole
    // (uncapped) trace file on every model call. Any external modification
    // (another writer, a delete, a `TraceLog`) changes length or mtime and
    // falls back to the full scan.
    if let Some(entry) = cache.get_mut(&path) {
        let meta = fs::metadata(&path).ok();
        let unchanged = meta.as_ref().is_some_and(|m| m.len() == entry.len && m.modified().ok() == entry.modified && m.is_file());
        if unchanged {
            let seq = entry.next_seq;
            record.seq = seq;
            let written = write_line_to(&mut entry.file, record, entry.needs_newline)?;
            entry.len += written as u64;
            entry.modified = fs::metadata(&path).ok().and_then(|m| m.modified().ok());
            entry.next_seq = seq.saturating_add(1);
            entry.needs_newline = false;
            entry.last_used = now;
            return Ok(());
        }
        cache.remove(&path);
    }
    // Cold path (first append in this process, or the file changed under us):
    // stream existing lines to continue `seq` without retaining all TraceRecords.
    let (seq, needs_newline) = scan_trace_meta(&path)?;
    record.seq = seq;
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    let written = write_line_to(&mut file, record, needs_newline)?;
    let meta = fs::metadata(&path).ok();
    cache.insert(
        path,
        AppendState {
            file,
            len: meta.as_ref().map(|m| m.len()).unwrap_or(written as u64),
            modified: meta.and_then(|m| m.modified().ok()),
            next_seq: seq.saturating_add(1),
            needs_newline: false,
            last_used: now,
        },
    );
    Ok(())
}

/// Cached append state for [`append_record_in_place`]: the open append handle,
/// the file length/mtime observed after the last append, and the next sequence
/// number / torn-tail flag.
struct AppendState {
    file: File,
    len: u64,
    modified: Option<SystemTime>,
    next_seq: u64,
    needs_newline: bool,
    last_used: Instant,
}

static APPEND_CACHE: LazyLock<Mutex<HashMap<PathBuf, AppendState>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Anything that can durably accept model-call trace records (e.g. the
/// kernel's trace hook). Implemented for [`TraceLog`] and `Vec<TraceRecord>`
/// (in-memory sink, handy for tests).
pub trait TraceSink: Send {
    /// Store `record`; returns the stored copy (with `seq` assigned).
    fn record(&mut self, record: &TraceRecord) -> io::Result<TraceRecord>;
}

impl TraceSink for Vec<TraceRecord> {
    fn record(&mut self, record: &TraceRecord) -> io::Result<TraceRecord> {
        let mut stored = record.clone();
        stored.seq = self.len() as u64 + 1;
        self.push(stored.clone());
        Ok(stored)
    }
}

/// Handle for appending to one session's trace file.
///
/// Keeps the next `seq` in memory so appends are O(1) after [`TraceLog::open`]
/// (which scans the existing file once). Appends are serialized by `&mut self`
/// within one process; two processes writing the same session at once can
/// race on `seq`, but every record stays a complete JSON line.
#[derive(Debug, Clone)]
pub struct TraceLog {
    dir: PathBuf,
    session_id: String,
    source: TraceSource,
    next_seq: u64,
    needs_newline: bool,
}

impl TraceLog {
    /// Open (or create on first append) `<dir>/trace.jsonl`, continuing `seq`
    /// after the highest existing record.
    pub fn open(dir: impl Into<PathBuf>, session_id: impl Into<String>, source: TraceSource) -> io::Result<Self> {
        let dir = dir.into();
        let (next_seq, needs_newline) = scan_trace_meta(&trace_path(&dir))?;
        Ok(Self { dir, session_id: session_id.into(), source, next_seq, needs_newline })
    }

    /// Session directory this log writes to.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Trace file path (`<dir>/trace.jsonl`).
    pub fn path(&self) -> PathBuf {
        trace_path(&self.dir)
    }

    /// `seq` that the next appended record will receive.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Append `record`, stamping `seq` (next sequence number). Fills
    /// `session_id` when empty, sets `source` to the log's source, and fills
    /// `ts_ms` with the current clock when it is 0.
    pub fn append(&mut self, record: &TraceRecord) -> io::Result<TraceRecord> {
        let mut stored = record.clone();
        stored.seq = self.next_seq;
        if stored.session_id.is_empty() {
            stored.session_id = self.session_id.clone();
        }
        stored.source = self.source;
        if stored.ts_ms == 0 {
            stored.ts_ms = now_ms();
        }
        write_record_line(&trace_path(&self.dir), &stored, self.needs_newline)?;
        self.needs_newline = false;
        self.next_seq = self.next_seq.saturating_add(1);
        Ok(stored)
    }

    /// Owned variant of [`TraceLog::append`].
    pub fn append_record(&mut self, record: TraceRecord) -> io::Result<TraceRecord> {
        self.append(&record)
    }

    /// Current contents of the trace file.
    pub fn records(&self) -> io::Result<Vec<TraceRecord>> {
        read_records(&self.dir)
    }

    /// Delete the trace file and reset the sequence to 1. Returns `Ok(true)`
    /// when a file was removed.
    pub fn delete(&mut self) -> io::Result<bool> {
        let removed = delete_trace(&self.dir)?;
        self.next_seq = 1;
        self.needs_newline = false;
        Ok(removed)
    }
}

impl TraceSink for TraceLog {
    fn record(&mut self, record: &TraceRecord) -> io::Result<TraceRecord> {
        self.append(record)
    }
}

/// Load a Tea session's trace: prefer `<dir>/trace.jsonl` when present
/// (authoritative, [`read_records`]), otherwise fall back to the best-effort
/// legacy view of `<dir>/events.jsonl` ([`crate::tea_events::parse_tea_events`]).
/// Returns an empty vector when neither file exists.
pub fn load_tea_session_trace(session_dir: &Path) -> io::Result<Vec<TraceRecord>> {
    if session_has_trace(session_dir) {
        return read_records(session_dir);
    }
    let events = session_dir.join("events.jsonl");
    if events.is_file() {
        return Ok(crate::tea_events::parse_tea_events(&events));
    }
    Ok(Vec::new())
}

/// Stream existing lines to compute `(next_seq, needs_newline)` with the exact
/// same acceptance rule as `parse_records_bytes`, but retaining only one line
/// at a time instead of the entire unbounded trace in memory.
fn scan_trace_meta(path: &Path) -> io::Result<(u64, bool)> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((1, false)),
        Err(error) => return Err(error),
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut highest = 0u64;
    let mut count = 0u64;
    let mut saw_any = false;
    let mut last_byte = 0u8;
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        saw_any = true;
        last_byte = line[line.len() - 1];
        let mut start = 0usize;
        let mut end = line.len();
        while start < end && line[start].is_ascii_whitespace() {
            start += 1;
        }
        while end > start && line[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        if start == end {
            continue;
        }
        if let Ok(record) = serde_json::from_slice::<TraceRecord>(&line[start..end]) {
            highest = highest.max(record.seq);
            count += 1;
        }
    }
    let needs_newline = saw_any && last_byte != b'\n';
    Ok((highest.max(count).saturating_add(1), needs_newline))
}

/// Read the trace file, also reporting whether it ends in a torn line that
/// needs a newline before the next append.
fn read_trace_file(dir: &Path) -> io::Result<(Vec<TraceRecord>, bool)> {
    match fs::read(trace_path(dir)) {
        Ok(bytes) => {
            let needs_newline = !bytes.is_empty() && !bytes.ends_with(b"\n");
            Ok((parse_records_bytes(&bytes), needs_newline))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((Vec::new(), false)),
        Err(error) => Err(error),
    }
}

fn parse_records_bytes(bytes: &[u8]) -> Vec<TraceRecord> {
    let text = String::from_utf8_lossy(bytes);
    let mut records = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(record) = serde_json::from_str::<TraceRecord>(line) {
            records.push(record);
        }
    }
    records
}

fn write_line_to(file: &mut File, record: &TraceRecord, needs_newline: bool) -> io::Result<usize> {
    let mut line = serde_json::to_string(record).map_err(io::Error::other)?;
    line.push('\n');
    if needs_newline {
        file.write_all(b"\n")?;
    }
    file.write_all(line.as_bytes())?;
    Ok(line.len() + usize::from(needs_newline))
}

fn write_record_line(path: &Path, record: &TraceRecord, needs_newline: bool) -> io::Result<usize> {
    let mut line = serde_json::to_string(record).map_err(io::Error::other)?;
    line.push('\n');
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    if needs_newline {
        file.write_all(b"\n")?;
    }
    file.write_all(line.as_bytes())?;
    Ok(line.len() + usize::from(needs_newline))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CallRole, ModelResponse};
    use crate::test_support::TempDir;

    fn sample(role: CallRole, text: &str) -> TraceRecord {
        TraceRecord {
            session_id: "ses_store".into(),
            source: TraceSource::Tea,
            role,
            user_input: Some("hello".into()),
            response: Some(ModelResponse { text: text.into(), ..ModelResponse::default() }),
            ..TraceRecord::default()
        }
    }

    #[test]
    fn append_three_read_back_and_seq_increments() {
        let tmp = TempDir::new("store_append3");
        let dir = tmp.path();
        assert!(!session_has_trace(dir));
        assert_eq!(read_records(dir).unwrap(), Vec::new());

        let a = append_record(dir, &sample(CallRole::Main, "one")).unwrap();
        let b = append_record(dir, &sample(CallRole::Subagent, "two")).unwrap();
        let c = append_record(dir, &sample(CallRole::Verifier, "three")).unwrap();
        assert_eq!((a.seq, b.seq, c.seq), (1, 2, 3));
        assert_eq!(trace_path(dir), dir.join("trace.jsonl"));
        assert!(session_has_trace(dir));

        let back = read_records(dir).unwrap();
        assert_eq!(back.len(), 3);
        assert_eq!(back[0], a);
        assert_eq!(back[1], b);
        assert_eq!(back[2], c);
        assert_eq!(back[0].response.as_ref().unwrap().text, "one");
        assert_eq!(back[2].role, CallRole::Verifier);
        // One JSON line per record -> 3 lines in the file.
        let raw = fs::read_to_string(trace_path(dir)).unwrap();
        assert_eq!(raw.lines().count(), 3);
        assert!(raw.ends_with('\n'));
    }

    #[test]
    fn reopen_continues_seq_and_trace_log_matches_append_record() {
        let tmp = TempDir::new("store_reopen");
        let dir = tmp.path();
        append_record(dir, &sample(CallRole::Main, "a")).unwrap();
        append_record(dir, &sample(CallRole::Main, "b")).unwrap();

        // A fresh append_record call (no in-memory state) continues after seq 2.
        let c = append_record(dir, &sample(CallRole::Main, "c")).unwrap();
        assert_eq!(c.seq, 3);

        // TraceLog::open scans the existing file and continues at 4.
        let mut log = TraceLog::open(dir, "ses_store", TraceSource::Tea).unwrap();
        assert_eq!(log.next_seq(), 4);
        assert_eq!(log.path(), trace_path(dir));
        assert_eq!(log.dir(), dir);
        let d = log.append(&sample(CallRole::Planner, "d")).unwrap();
        assert_eq!(d.seq, 4);
        let e = log.record(&sample(CallRole::Summarizer, "e")).unwrap();
        assert_eq!(e.seq, 5);
        let f = log.append_record(sample(CallRole::Main, "f")).unwrap();
        assert_eq!(f.seq, 6);
        assert_eq!(log.records().unwrap().len(), 6);
        assert_eq!(log.records().unwrap().iter().map(|r| r.seq).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn trace_log_fills_session_source_and_timestamp_but_keeps_explicit_values() {
        let tmp = TempDir::new("store_fill");
        let mut log = TraceLog::open(tmp.path(), "ses_fill", TraceSource::Tea).unwrap();
        let bare = TraceRecord { source: TraceSource::Claude, ..TraceRecord::default() };
        let stored = log.append(&bare).unwrap();
        assert_eq!(stored.session_id, "ses_fill");
        assert_eq!(stored.source, TraceSource::Tea);
        assert!(stored.ts_ms > 1_577_836_800_000, "ts_ms=0 is filled with the current clock");

        let explicit = TraceRecord { session_id: "other".into(), ts_ms: 42, source: TraceSource::Claude, ..TraceRecord::default() };
        let stored = log.append(&explicit).unwrap();
        assert_eq!(stored.session_id, "other");
        assert_eq!(stored.ts_ms, 42);
        assert_eq!(stored.source, TraceSource::Tea);
        assert_eq!(stored.seq, 2);
    }

    #[test]
    fn delete_removes_file_and_returns_whether_it_existed() {
        let tmp = TempDir::new("store_delete");
        let dir = tmp.path();
        assert!(!delete_trace(dir).unwrap());
        append_record(dir, &sample(CallRole::Main, "x")).unwrap();
        assert!(session_has_trace(dir));
        assert!(delete_trace(dir).unwrap());
        assert!(!session_has_trace(dir));
        assert!(!trace_path(dir).exists());
        assert_eq!(read_records(dir).unwrap(), Vec::new());
        assert!(!delete_trace(dir).unwrap());

        // TraceLog::delete resets the sequence and removes the file.
        let mut log = TraceLog::open(dir, "ses_store", TraceSource::Tea).unwrap();
        log.append(&sample(CallRole::Main, "y")).unwrap();
        assert!(log.delete().unwrap());
        assert_eq!(log.next_seq(), 1);
        assert!(!session_has_trace(dir));
        let again = log.append(&sample(CallRole::Main, "z")).unwrap();
        assert_eq!(again.seq, 1);
    }

    #[test]
    fn removing_the_session_directory_removes_the_trace_with_it() {
        let tmp = TempDir::new("store_rmdir");
        let session_dir = tmp.path().join("sessions").join("ses_gone");
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(session_dir.join("events.jsonl"), "").unwrap();
        append_record(&session_dir, &sample(CallRole::Main, "bye")).unwrap();
        assert!(session_has_trace(&session_dir));

        // Deleting the chat deletes the whole session directory; the trace
        // file lives inside it and disappears with it.
        fs::remove_dir_all(&session_dir).unwrap();
        assert!(!session_dir.exists());
        assert!(!session_has_trace(&session_dir));
        assert!(!trace_path(&session_dir).exists());
    }

    #[test]
    fn torn_last_line_is_tolerated_and_next_append_starts_a_fresh_line() {
        let tmp = TempDir::new("store_torn");
        let dir = tmp.path();
        append_record(dir, &sample(CallRole::Main, "first")).unwrap();
        // Simulate a writer killed mid-line.
        {
            let mut f = OpenOptions::new().append(true).open(trace_path(dir)).unwrap();
            f.write_all(b"{\"seq\":2,\"ts_ms\":1,\"session_id\":\"ses_store\",\"ty").unwrap();
        }
        let back = read_records(dir).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].seq, 1);

        // Appending after the torn line must not glue the new record to it.
        let next = append_record(dir, &sample(CallRole::Main, "second")).unwrap();
        assert_eq!(next.seq, 2);
        let back = read_records(dir).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].seq, 1);
        assert_eq!(back[1].seq, 2);
        assert_eq!(back[1].response.as_ref().unwrap().text, "second");

        // TraceLog also repairs a torn tail before its first append.
        {
            let mut f = OpenOptions::new().append(true).open(trace_path(dir)).unwrap();
            f.write_all(b"{\"seq\":3").unwrap();
        }
        let mut log = TraceLog::open(dir, "ses_store", TraceSource::Tea).unwrap();
        assert_eq!(log.next_seq(), 3);
        let third = log.append(&sample(CallRole::Main, "third")).unwrap();
        assert_eq!(third.seq, 3);
        assert_eq!(log.records().unwrap().len(), 3);
    }

    #[test]
    fn garbage_lines_are_skipped_and_seq_uses_max_and_line_count() {
        let tmp = TempDir::new("store_garbage");
        let dir = tmp.path();
        let file = trace_path(dir);
        let body = format!(
            "{}\nnot json\n{}\n",
            serde_json::to_string(&TraceRecord { seq: 10, session_id: "s".into(), ..TraceRecord::default() }).unwrap(),
            serde_json::to_string(&TraceRecord { seq: 0, session_id: "s".into(), ..TraceRecord::default() }).unwrap(),
        );
        fs::write(&file, body).unwrap();
        let back = read_records(dir).unwrap();
        assert_eq!(back.len(), 2);
        let next = append_record(dir, &sample(CallRole::Main, "next")).unwrap();
        assert_eq!(next.seq, 11, "one past the highest valid seq");
    }

    #[test]
    fn vec_sink_and_load_tea_session_trace_prefers_trace_file() {
        let tmp = TempDir::new("store_load");
        let dir = tmp.path();
        let mut sink: Vec<TraceRecord> = Vec::new();
        let r = sink.record(&sample(CallRole::Main, "mem")).unwrap();
        assert_eq!(r.seq, 1);
        assert_eq!(sink.len(), 1);
        assert_eq!(sink.record(&sample(CallRole::Main, "mem2")).unwrap().seq, 2);

        // Neither file -> empty, no error.
        assert_eq!(load_tea_session_trace(dir).unwrap(), Vec::new());

        // Only events.jsonl -> legacy view.
        let events = dir.join("events.jsonl");
        fs::write(
            &events,
            "{\"v\":1,\"id\":\"e1\",\"seq\":1,\"ts\":\"2026-12-30T05:14:15.000Z\",\"session_id\":\"ses_legacy\",\"type\":\"message/user\",\"data\":{\"content\":\"hi\"}}\n\
             {\"v\":1,\"id\":\"e2\",\"seq\":2,\"ts\":\"2026-12-30T05:14:16.000Z\",\"session_id\":\"ses_legacy\",\"type\":\"message/assistant\",\"data\":{\"blocks\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n",
        )
        .unwrap();
        let legacy = load_tea_session_trace(dir).unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].source, TraceSource::Tea);
        assert_eq!(legacy[0].response.as_ref().unwrap().text, "hello");

        // With trace.jsonl present, the authoritative store wins.
        append_record(dir, &sample(CallRole::Main, "authoritative")).unwrap();
        let preferred = load_tea_session_trace(dir).unwrap();
        assert_eq!(preferred.len(), 1);
        assert_eq!(preferred[0].response.as_ref().unwrap().text, "authoritative");
    }
}
