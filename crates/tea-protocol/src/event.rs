use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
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

fn normalized_lock_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().map(|cwd| cwd.join(path)).unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

/// Serializes file-backed `emit` within this process (keyed by log path), so
/// concurrent `EventLog` handles on one file never race on seq allocation.
/// Values are `Weak` so completed sessions do not pin mutexes forever.
static APPEND_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn append_lock_for_key(key: &Path) -> Arc<Mutex<()>> {
    let mut map = APPEND_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 512 {
        map.retain(|_, weak| weak.strong_count() > 0);
    }
    if let Some(lock) = map.get(key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    map.insert(key.to_path_buf(), Arc::downgrade(&lock));
    lock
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
/// Reads backwards in chunks. Incomplete-line fragments live in a `VecDeque`
/// so a single multi-megabyte trailing line is assembled at most once (O(bytes)
/// total) instead of prepending/copying the whole suffix per chunk.
fn last_persisted_seq(file: &mut File) -> Option<u64> {
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let mut carry: VecDeque<u8> = VecDeque::new();
    let mut start = len;
    loop {
        let chunk = start.min(64 * 1024);
        start -= chunk;
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut part = vec![0u8; chunk as usize];
        file.read_exact(&mut part).ok()?;
        match part.iter().rposition(|&b| b == b'\n') {
            Some(last_nl) => {
                let mut boundary = Vec::with_capacity(part.len() - last_nl - 1 + carry.len());
                boundary.extend_from_slice(&part[last_nl + 1..]);
                boundary.extend(carry.iter().copied());
                if let Some(seq) = persisted_line_seq(&boundary) {
                    return Some(seq);
                }
                let head = &part[..last_nl];
                let mut right = head.len();
                while let Some(prev_nl) = head[..right].iter().rposition(|&b| b == b'\n') {
                    if let Some(seq) = persisted_line_seq(&head[prev_nl + 1..right]) {
                        return Some(seq);
                    }
                    right = prev_nl;
                }
                carry = head[..right].iter().copied().collect();
            }
            None => {
                for &b in part.iter().rev() {
                    carry.push_front(b);
                }
            }
        }
        if start == 0 {
            return persisted_line_seq(carry.make_contiguous());
        }
    }
}

fn persisted_line_seq(bytes: &[u8]) -> Option<u64> {
    let line = trim_line_bytes(bytes);
    if line.is_empty() {
        return None;
    }
    serde_json::from_slice::<Event>(line).ok().map(|ev| ev.seq)
}

fn is_lock_contention(error: &std::io::Error) -> bool {
    let contended = fs2::lock_contended_error().raw_os_error();
    error.kind() == std::io::ErrorKind::WouldBlock || (contended.is_some() && error.raw_os_error() == contended)
}

fn open_nonblocking_writer_lock(log_path: &Path) -> std::io::Result<Option<WriterLock>> {
    let parent = match log_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let lock_path = parent.join(WRITER_LOCK_FILENAME);
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock_path)?;
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(WriterLock { file })),
        Err(error) if is_lock_contention(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn session_lease_lock_path(log_path: &Path) -> PathBuf {
    let mut name = log_path.file_name().map(|s| s.to_os_string()).unwrap_or_else(|| "events".into());
    name.push(".session.lock");
    log_path.with_file_name(name)
}

const SESSION_DELETING_FILENAME: &str = ".deleting.json";

fn session_dir_deleting(log_path: &Path) -> bool {
    let dir = log_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    dir.join(SESSION_DELETING_FILENAME).exists()
}

/// Nonblocking per-log-file execution lock (`<log>.session.lock`). Unlike the
/// directory-level `.writer.lock`, distinct log files in one shared directory
/// (nested/parallel subagent logs) never block each other.
fn open_nonblocking_session_lock(log_path: &Path) -> std::io::Result<Option<WriterLock>> {
    let lock_path = session_lease_lock_path(log_path);
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock_path)?;
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(WriterLock { file })),
        Err(error) if is_lock_contention(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Pre-open an existing regular log without creating new files or failing on a
/// directory/unopenable target (preserving lazy failure on first `emit`).
fn open_existing_log_handle(path: &Path) -> (Option<File>, u64, Option<u64>) {
    let Ok(mut file) = OpenOptions::new().read(true).write(true).open(path) else {
        return (None, 0, None);
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        return (Some(file), 0, None);
    }
    let next_seq = last_persisted_seq(&mut file).map(|seq| seq.saturating_add(1)).unwrap_or(1);
    let known_len = file.metadata().map(|m| m.len()).unwrap_or(len);
    (Some(file), known_len, Some(next_seq))
}

fn metadata_matches_path(meta: &std::fs::Metadata, path: &Path) -> bool {
    let Ok(path_meta) = std::fs::metadata(path) else { return false };
    if !path_meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.dev() == path_meta.dev() && meta.ino() == path_meta.ino()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.creation_time() == path_meta.creation_time() && meta.last_write_time() == path_meta.last_write_time() && meta.file_size() == path_meta.file_size()
    }
    #[cfg(not(any(unix, windows)))]
    {
        meta.len() == path_meta.len() && meta.modified().ok() == path_meta.modified().ok()
    }
}

fn handle_matches_path(handle: &File, path: &Path) -> bool {
    handle.metadata().map(|meta| metadata_matches_path(&meta, path)).unwrap_or(false)
}

fn parse_event_bytes(bytes: &[u8]) -> (String, Vec<Event>, u64) {
    let content = String::from_utf8_lossy(bytes);
    let mut events: Vec<Event> = Vec::new();
    let mut next_seq = 1u64;
    let mut session_id = String::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Event>(line) else { continue };
        if session_id.is_empty() {
            session_id = ev.session_id.clone();
        }
        next_seq = next_seq.max(ev.seq.saturating_add(1));
        events.push(ev);
    }
    (session_id, events, next_seq)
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

/// Exclusive per-session execution lease. The `Runner` holds the strong `Arc`;
/// [`EventLog`] only keeps a `Weak`, so dropping the `Runner` releases the OS
/// writer lock even when other holders keep the `EventLog` alive.
pub struct SessionLease {
    _lock: Option<WriterLock>,
}

/// In-memory + optional JSONL-backed event log.
pub struct EventLog {
    pub session_id: String,
    events: Vec<Event>,
    next_seq: u64,
    file: Option<PathBuf>,
    file_handle: Option<File>,
    known_file_len: u64,
    lock_key: Option<PathBuf>,
    /// Runner enables deferred `sync_data`; side-effect barriers and terminal
    /// guards call [`EventLog::sync_pending`]. Defaults to false for callers.
    defer_sync: bool,
    pending_sync: bool,
    /// Sticky append failure. Once any durable event cannot be written, later
    /// events stay in memory for diagnostics but are not appended out of order;
    /// callers must fail closed before starting another side effect.
    write_error: Option<String>,
    /// Best-effort exclusive lock on the log's directory, held until this log
    /// is dropped (or [`EventLog::set_file`] switches to another file).
    writer_lock: Option<WriterLock>,
    session_lease: Option<Weak<SessionLease>>,
}

impl EventLog {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            events: Vec::new(),
            next_seq: 1,
            file: None,
            file_handle: None,
            known_file_len: 0,
            lock_key: None,
            defer_sync: false,
            pending_sync: false,
            write_error: None,
            writer_lock: None,
            session_lease: None,
        }
    }

    pub fn with_file(session_id: impl Into<String>, path: impl AsRef<Path>) -> std::io::Result<Self> {
        Self::with_file_kind(session_id, path.as_ref(), true)
    }

    /// Open a non-primary log colocated in a shared directory (e.g. subagent
    /// `subagent_<id>.jsonl` files under a session's `artifacts/`). Skips the
    /// directory-level `.writer.lock` so opening N child logs never waits up to
    /// 2s each on an unrelated sibling's lock. Same-file ordering is still
    /// enforced by the per-file execution lease and append locks; do NOT use
    /// this for primary session directory logs managed by `sessions delete`.
    pub fn with_file_in_shared_dir(session_id: impl Into<String>, path: impl AsRef<Path>) -> std::io::Result<Self> {
        Self::with_file_kind(session_id, path.as_ref(), false)
    }

    fn with_file_kind(session_id: impl Into<String>, path: &Path, lock_directory: bool) -> std::io::Result<Self> {
        let path = path.to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let writer_lock = if lock_directory { try_acquire_writer_lock(&path) } else { None };
        let (file_handle, known_file_len, tail_next) = open_existing_log_handle(&path);
        let next_seq = tail_next.unwrap_or(1);
        let lock_key = Some(normalized_lock_key(&path));
        Ok(Self {
            session_id: session_id.into(),
            events: Vec::new(),
            next_seq,
            file: Some(path),
            file_handle,
            known_file_len,
            lock_key,
            defer_sync: false,
            pending_sync: false,
            write_error: None,
            writer_lock,
            session_lease: None,
        })
    }

    pub fn set_file(&mut self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Release the previous directory's lock first: locking the same path
        // again from this process would contend with our own handle.
        self.writer_lock = None;
        self.session_lease = None;
        self.file_handle = None;
        self.pending_sync = false;
        let writer_lock = try_acquire_writer_lock(&path);
        let (file_handle, known_file_len, tail_next) = open_existing_log_handle(&path);
        self.known_file_len = known_file_len;
        if let Some(next_seq) = tail_next {
            self.next_seq = next_seq.max(self.next_seq);
        }
        self.lock_key = Some(normalized_lock_key(&path));
        self.file_handle = file_handle;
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
        // Take exclusive ownership BEFORE reading or repairing the file so a
        // second replayer cannot append a newline into a live writer's stream.
        // Unlike best-effort `with_file`, refusing to replay a busy session is
        // fail-closed and returns `WouldBlock` to the caller.
        // Hold the per-file execution lease across the entire read + tail
        // repair so a live Runner or second replayer cannot interleave writes.
        if session_dir_deleting(path) {
            return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, format!("session deletion is in progress: {}", path.display())));
        }
        let session_guard = open_nonblocking_session_lock(path)?
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::WouldBlock, format!("session writer lock is busy: {}", path.display())))?;
        if session_dir_deleting(path) {
            return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, format!("session deletion is in progress: {}", path.display())));
        }
        // Read raw bytes and decode lossily (like `tea_session::format`'s
        // tolerant reader): a writer killed inside a multi-byte UTF-8 sequence
        // leaves an invalid trailing line, which must be skipped as torn rather
        // than making the whole log fail to replay. The torn line then fails
        // JSON parsing below and is skipped.
        let bytes = std::fs::read(path)?;
        let mut file_handle = OpenOptions::new().read(true).write(true).open(path)?;
        // If the previous writer died mid-line, terminate the torn line so
        // events appended after recovery start on a fresh line.
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            file_handle.seek(SeekFrom::End(0))?;
            file_handle.write_all(b"\n")?;
            file_handle.sync_data()?;
        }
        let (session_id, events, next_seq) = parse_event_bytes(&bytes);
        let known_file_len = file_handle.metadata()?.len();
        let lock_key = Some(normalized_lock_key(path));
        let writer_lock = open_nonblocking_writer_lock(path)?;
        drop(session_guard);
        Ok(Self {
            session_id,
            events,
            next_seq,
            file: Some(path.to_path_buf()),
            file_handle: Some(file_handle),
            known_file_len,
            lock_key,
            defer_sync: false,
            pending_sync: false,
            write_error: None,
            writer_lock,
            session_lease: None,
        })
    }

    /// Read-only snapshot for inspection (`sessions list/show/export`, taint
    /// status, fork/rewind source): parses the same tolerant complete/torn line
    /// view as `replay` WITHOUT repairing bytes on disk or acquiring writer
    /// locks. The returned EventLog is detached (`file: None`); use `replay`
    /// when you intend to append/crash-recover an exclusive session.
    pub fn read_snapshot(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let bytes = std::fs::read(path.as_ref())?;
        let (session_id, events, next_seq) = parse_event_bytes(&bytes);
        Ok(Self {
            session_id,
            events,
            next_seq,
            file: None,
            file_handle: None,
            known_file_len: 0,
            lock_key: None,
            defer_sync: false,
            pending_sync: false,
            write_error: None,
            writer_lock: None,
            session_lease: None,
        })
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
                // INV-R-08 for raw append handles: under the per-file OS lock,
                // verify seq only when the observed file length changed since
                // this handle's last append. A single live Runner (which holds
                // SessionLease) therefore skips tail JSON parsing per event.
                let key = self.lock_key.clone().unwrap_or_else(|| normalized_lock_key(&path));
                self.lock_key = Some(key.clone());
                let path_lock = append_lock_for_key(&key);
                let _in_process = path_lock.lock().unwrap_or_else(|e| e.into_inner());
                if self.file_handle.as_ref().is_some_and(|handle| !handle_matches_path(handle, &path)) {
                    // File rotated/replaced/deleted externally: never keep
                    // appending into a renamed inode while path points elsewhere.
                    self.file_handle = None;
                    self.known_file_len = 0;
                }
                if self.file_handle.is_none() {
                    match OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path) {
                        Ok(handle) => {
                            // Keep known len 0 so a pre-existing non-empty file
                            // triggers the locked tail-seq rescan before append.
                            self.known_file_len = 0;
                            self.file_handle = Some(handle);
                        }
                        Err(error) => {
                            self.write_error = Some(format!("cannot append event {} to {}: {error}", ev.seq, path.display()));
                        }
                    }
                }
                let write_result = (|| -> std::io::Result<u64> {
                    if self.file_handle.is_none() {
                        return Err(std::io::Error::other("event log file handle unavailable"));
                    }
                    let known_len = self.known_file_len;
                    let defer_sync = self.defer_sync;
                    let file = self.file_handle.as_mut().expect("file handle initialized");
                    fs2::FileExt::lock_exclusive(file)?;
                    // Cached handle: always unlock explicitly, including errors.
                    let inner: std::io::Result<u64> = (|| {
                        let handle_meta = file.metadata()?;
                        if !metadata_matches_path(&handle_meta, &path) {
                            return Err(std::io::Error::other("event log path identity changed before append"));
                        }
                        let disk_len = handle_meta.len();
                        if disk_len != known_len {
                            let next_persisted = last_persisted_seq(file).map(|last| last.saturating_add(1)).unwrap_or(1);
                            ev.seq = ev.seq.max(next_persisted);
                        }
                        let mut line = serde_json::to_string(&ev).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
                        line.push('\n');
                        let end_offset = file.seek(SeekFrom::End(0))?;
                        file.write_all(line.as_bytes())?;
                        let new_len = end_offset.saturating_add(line.len() as u64);
                        if !defer_sync {
                            file.sync_data()?;
                        }
                        Ok(new_len)
                    })();
                    let unlock_result = fs2::FileExt::unlock(file);
                    match (inner, unlock_result) {
                        (Ok(new_len), Ok(())) => Ok(new_len),
                        (Err(error), _) => Err(error),
                        (Ok(_), Err(error)) => Err(error),
                    }
                })();
                match write_result {
                    Ok(new_len) => {
                        self.known_file_len = new_len;
                        if self.defer_sync {
                            self.pending_sync = true;
                        }
                    }
                    Err(error) => {
                        self.write_error = Some(format!("cannot append event {} to {}: {error}", ev.seq, path.display()));
                    }
                }
            }
        }
        self.next_seq = ev.seq.saturating_add(1);
        self.events.push(ev);
        self.events.last().expect("just pushed")
    }

    /// Opt into deferred `sync_data` for subsequent appends. Bytes are still
    /// written to the file immediately; durability barriers must call
    /// [`EventLog::sync_pending`] before external side effects.
    pub fn set_deferred_sync(&mut self, deferred: bool) {
        self.defer_sync = deferred;
    }

    /// Flush and fsync any deferred appends. A failure marks the log sticky,
    /// just like an immediate append failure.
    pub fn sync_pending(&mut self) -> std::io::Result<()> {
        if !self.pending_sync {
            if let Some(error) = &self.write_error {
                return Err(std::io::Error::other(error.clone()));
            }
            return Ok(());
        }
        let sync_result = match self.file_handle.as_mut() {
            Some(file) => file.sync_data(),
            None => Ok(()),
        };
        match sync_result {
            Ok(()) => {
                self.pending_sync = false;
                if let Some(error) = &self.write_error {
                    Err(std::io::Error::other(error.clone()))
                } else {
                    Ok(())
                }
            }
            Err(error) => {
                self.write_error = Some(format!("cannot sync event log: {error}"));
                Err(error)
            }
        }
    }

    /// Nonblocking session execution lease for one `Runner` lifetime.
    pub fn try_acquire_session_lease(&mut self, current: Option<&Arc<SessionLease>>) -> std::io::Result<Option<Arc<SessionLease>>> {
        if let Some(existing) = self.session_lease.as_ref().and_then(Weak::upgrade) {
            if current.is_some_and(|cur| Arc::ptr_eq(cur, &existing)) {
                return Ok(Some(existing));
            }
            return Ok(None);
        }
        let Some(path) = self.file.as_deref() else {
            let lease = Arc::new(SessionLease { _lock: None });
            self.session_lease = Some(Arc::downgrade(&lease));
            return Ok(Some(lease));
        };
        if session_dir_deleting(path) {
            return Ok(None);
        }
        let lock = match open_nonblocking_session_lock(path)? {
            Some(lock) => lock,
            None => return Ok(None),
        };
        if session_dir_deleting(path) {
            drop(lock);
            return Ok(None);
        }
        let lease = Arc::new(SessionLease { _lock: Some(lock) });
        self.session_lease = Some(Arc::downgrade(&lease));
        Ok(Some(lease))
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
        self.writer_lock.is_some() || self.session_lease.as_ref().and_then(Weak::upgrade).is_some()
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
    // The same provider id can name a later call. A result only closes
    // the pending occurrence; assistant and dispatch records name it twice.
    let mut pending = HashMap::<String, usize>::new();
    let mut order = 0;
    let mut open = |pending: &mut HashMap<String, usize>, id: &str| {
        pending.entry(id.to_owned()).or_insert_with(|| {
            order += 1;
            order
        });
    };
    for e in events {
        match e.kind.as_str() {
            "message/assistant" => {
                if let Some(blocks) = e.data.get("blocks").and_then(|v| v.as_array()) {
                    for b in blocks {
                        if b.get("type").and_then(|v| v.as_str()) == Some("tool_call") {
                            if let Some(id) = b.get("id").and_then(|v| v.as_str()) {
                                open(&mut pending, id);
                            }
                        }
                    }
                }
            }
            "tool/call" => {
                if let Some(id) = e.data.get("call_id").and_then(|v| v.as_str()) {
                    open(&mut pending, id);
                }
            }
            "tool/result" => {
                if let Some(id) = e.data.get("call_id").and_then(|v| v.as_str()) {
                    pending.remove(id);
                }
            }
            "context/snapshot" => {
                pending.clear();
                if let Some(msgs) = e.data.get("messages").and_then(|v| v.as_array()) {
                    for m in msgs {
                        let Ok(msg) = serde_json::from_value::<crate::Message>(m.clone()) else {
                            continue;
                        };
                        for b in msg.content {
                            match b {
                                crate::Block::ToolCall { id, .. } => {
                                    open(&mut pending, &id);
                                }
                                crate::Block::ToolResult { call_id, .. } => {
                                    pending.remove(&call_id);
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
    let mut ordered: Vec<_> = pending.into_iter().collect();
    ordered.sort_unstable_by_key(|(_, position)| *position);
    ordered.into_iter().map(|(id, _)| id).collect()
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
    fn repeated_id_starts_a_new_occurrence_after_result() {
        let mut log = EventLog::new("reused");
        log.emit("tool/call", serde_json::json!({"call_id":"call_0"}));
        log.emit("tool/result", serde_json::json!({"call_id":"call_0"}));
        log.emit("tool/call", serde_json::json!({"call_id":"other"}));
        log.emit("message/assistant", serde_json::json!({"blocks":[{"type":"tool_call","id":"call_0"}]}));
        log.emit("tool/call", serde_json::json!({"call_id":"call_0"}));
        assert_eq!(log.mark_orphans_unknown(), ["other", "call_0"]);
        assert!(log.orphan_calls().is_empty());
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

    #[test]
    fn session_lease_is_exclusive_reusable_and_released_when_last_arc_drops() {
        let dir = std::env::temp_dir().join(format!("tea_session_lease_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let mut log = EventLog::with_file("ses_lease", &path).unwrap();

        let first = log.try_acquire_session_lease(None).unwrap().expect("first lease succeeds");
        assert!(log.holds_writer_lock());
        assert!(open_nonblocking_session_lock(&path).unwrap().is_none(), "exec lock is held by lease even while EventLog stays alive");
        assert!(log.try_acquire_session_lease(None).unwrap().is_none(), "a different live owner cannot acquire the same session lease");
        let reused = log.try_acquire_session_lease(Some(&first)).unwrap().expect("the owning caller can reuse its lease");
        assert!(Arc::ptr_eq(&first, &reused));
        drop(reused);
        assert!(log.holds_writer_lock());

        drop(first);
        assert!(open_nonblocking_session_lock(&path).unwrap().is_some(), "Weak lease in EventLog must not keep OS exec lock alive");
        assert!(log.holds_writer_lock(), "directory writer lock stays with EventLog, not the turn lease");
        let second = log.try_acquire_session_lease(None).unwrap().expect("lock can be reacquired after prior owner drops");
        drop(second);
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deferred_sync_persists_batches_and_large_tail_seq_rescan_is_exact() {
        let dir = std::env::temp_dir().join(format!("tea_deferred_sync_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        {
            let mut log = EventLog::with_file("ses_sync", &path).unwrap();
            log.set_deferred_sync(true);
            log.emit("tool/result", serde_json::json!({"preview": "x".repeat(300 * 1024)}));
            log.emit("step/started", serde_json::json!({"step": 1}));
            // Deferred writes are already in the kernel file view and seqs stay ordered.
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(text.lines().count(), 2);
            log.sync_pending().unwrap();
            assert!(log.write_error().is_none());
            log.emit("message/assistant", serde_json::json!({"text": "ok"}));
            log.sync_pending().unwrap();
            let mut mem_log = EventLog::new("ses_mem");
            assert!(mem_log.try_acquire_session_lease(None).unwrap().is_some());
        }
        let mut replayed = EventLog::replay(&path).unwrap();
        assert_eq!(replayed.events().len(), 3);
        let ev = replayed.emit("turn/ended", serde_json::json!({}));
        assert_eq!(ev.seq, 4);
        drop(replayed);
        let reread = EventLog::replay(&path).unwrap();
        assert_eq!(reread.events().iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nonblocking_writer_lock_reports_external_contention_without_sleeping() {
        let dir = std::env::temp_dir().join(format!("tea_nb_writer_lock_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        std::fs::write(&path, b"").unwrap();
        let lock_file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(WRITER_LOCK_FILENAME)).unwrap();
        fs2::FileExt::lock_exclusive(&lock_file).unwrap();
        assert!(open_nonblocking_writer_lock(&path).unwrap().is_none());
        fs2::FileExt::unlock(&lock_file).unwrap();
        assert!(open_nonblocking_writer_lock(&path).unwrap().is_some());
        drop(lock_file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_snapshot_works_during_lease_without_repairing_and_replay_is_nonblocking_busy() {
        let dir = std::env::temp_dir().join(format!("tea_snapshot_vs_lease_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let mut log = EventLog::with_file("ses_snap", &path).unwrap();
        log.emit("session/created", serde_json::json!({}));
        let lease = log.try_acquire_session_lease(None).unwrap().expect("lease acquired");
        {
            use std::io::Write;
            let mut tail = OpenOptions::new().append(true).open(&path).unwrap();
            tail.write_all(b"{\"torn\":").unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        let snap = EventLog::read_snapshot(&path).unwrap();
        assert_eq!(snap.events().len(), 1, "snapshot returns complete prefix");
        assert_eq!(std::fs::read(&path).unwrap(), before, "read_snapshot never repairs/writes the file");
        let replay_err = EventLog::replay(&path).err().expect("active lease blocks replay");
        assert_eq!(replay_err.kind(), std::io::ErrorKind::WouldBlock);
        drop(lease);
        assert!(EventLog::replay(&path).is_ok(), "replay succeeds once lease releases");
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_leases_for_distinct_logs_in_one_directory_do_not_contend() {
        let dir = std::env::temp_dir().join(format!("tea_session_perfile_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut parent_log = EventLog::with_file("parent", dir.join("subagent_parent.jsonl")).unwrap();
        let mut child_log = EventLog::with_file("child", dir.join("subagent_child.jsonl")).unwrap();
        let parent_lease = parent_log.try_acquire_session_lease(None).unwrap().expect("parent lease");
        let child_lease = child_log.try_acquire_session_lease(None).unwrap().expect("child lease in same artifacts dir");
        assert!(!Arc::ptr_eq(&parent_lease, &child_lease));
        drop(child_lease);
        drop(parent_lease);
        drop(child_log);
        drop(parent_log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_marker_blocks_new_session_lease_and_replay_until_removed() {
        let dir = std::env::temp_dir().join(format!("tea_deleting_gate_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let mut log = EventLog::with_file("ses_gate", &path).unwrap();
        log.emit("session/created", serde_json::json!({}));
        let marker = dir.join(SESSION_DELETING_FILENAME);
        std::fs::write(&marker, b"{\"reason\":\"delete\"}").unwrap();
        assert!(log.try_acquire_session_lease(None).unwrap().is_none(), "marker blocks new execution lease");
        let replay_err = EventLog::replay(&path).err().expect("marker blocks replay");
        assert_eq!(replay_err.kind(), std::io::ErrorKind::WouldBlock);
        std::fs::remove_file(&marker).unwrap();
        let lease = log.try_acquire_session_lease(None).unwrap().expect("lease allowed after marker removal");
        drop(lease);
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_dir_log_open_skips_directory_lock_without_waiting() {
        let dir = std::env::temp_dir().join(format!("tea_shared_dir_open_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let primary_path = dir.join("events.jsonl");
        let primary = EventLog::with_file("ses_main", &primary_path).unwrap();
        assert!(primary.holds_writer_lock(), "primary log holds directory writer lock");
        let started = Instant::now();
        let mut a = EventLog::with_file_in_shared_dir("sub_a", dir.join("subagent_a.jsonl")).unwrap();
        let mut b = EventLog::with_file_in_shared_dir("sub_b", dir.join("subagent_b.jsonl")).unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "opening sibling artifact logs must not wait 2s on directory lock");
        assert!(!a.holds_writer_lock() && !b.holds_writer_lock());
        let la = a.try_acquire_session_lease(None).unwrap().expect("lease a");
        let lb = b.try_acquire_session_lease(None).unwrap().expect("lease b");
        assert_eq!(a.emit("step/started", serde_json::json!({})).seq, 1);
        assert_eq!(b.emit("step/started", serde_json::json!({})).seq, 1);
        drop(lb);
        drop(la);
        drop(b);
        drop(a);
        assert!(primary.holds_writer_lock(), "primary directory lock untouched by shared-dir children");
        drop(primary);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
