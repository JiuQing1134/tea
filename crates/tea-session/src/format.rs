//! Session log format generations and in-memory migrations.
//!
//! Committed generation files are immutable: a format change never rewrites
//! an existing log in place. Instead, each generation has its own filename —
//! version 1 keeps the canonical legacy name `events.jsonl`, version `N >= 2`
//! lives in `session.v<N>.jsonl` — and a migration publishes a brand-new
//! generation file exclusively (`create_new`), leaving the old file untouched.
//!
//! Reading always resolves the highest generation present, migrates it in
//! memory to [`CURRENT_FORMAT`] through [`CHAIN`], and validates the result.
//! Appending opens the highest generation for the target version, or, when
//! the on-disk generation is older, migrates it into the next generation file
//! and then replays that file.
//!
//! With [`CURRENT_FORMAT`] at 1 and an empty [`CHAIN`] every existing session
//! and call site behaves exactly as before.

use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use tea_protocol::{Event, EventLog};

/// Current session log format version written by this build.
pub const CURRENT_FORMAT: u32 = 1;

/// Canonical filename of format version 1 (and the default for any version
/// `<= 1`): the historical `events.jsonl`.
pub const LEGACY_FILENAME: &str = "events.jsonl";

/// File name of the on-disk log for format `version` inside a session dir.
///
/// Version 1 (and anything older) maps to [`LEGACY_FILENAME`] so existing
/// sessions and call sites keep working unchanged; versions `>= 2` use
/// `session.v<N>.jsonl`.
pub fn generation_filename(version: u32) -> String {
    if version <= 1 {
        LEGACY_FILENAME.to_string()
    } else {
        format!("session.v{version}.jsonl")
    }
}

/// Errors from resolving, reading, migrating or publishing session log
/// generations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatError {
    /// Filesystem failure (message includes the affected path).
    Io(String),
    /// Structurally invalid session log, e.g. non-monotonic event sequence
    /// numbers after migration.
    Invalid(String),
    /// The log on disk was written by a newer format version than supported
    /// (`found > current`).
    FutureVersion { found: u32, current: u32 },
    /// No valid migration path from `from` to `to` (or a migration failed).
    Migration { from: u32, to: u32, message: String },
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormatError::Io(msg) => write!(f, "session format I/O error: {msg}"),
            FormatError::Invalid(msg) => write!(f, "invalid session log: {msg}"),
            FormatError::FutureVersion { found, current } => {
                write!(f, "session log format v{found} is newer than supported v{current}")
            }
            FormatError::Migration { from, to, message } => {
                write!(f, "cannot migrate session log from v{from} to v{to}: {message}")
            }
        }
    }
}

impl std::error::Error for FormatError {}

/// Result of reading a session directory: the logical version of `events`
/// (always [`CURRENT_FORMAT`] after in-memory migration), the on-disk file the
/// events came from, and the parsed events.
#[derive(Debug, Clone)]
pub struct OpenedGeneration {
    pub version: u32,
    pub path: PathBuf,
    pub events: Vec<Event>,
}

/// Parse a strict generation filename `session.v<N>.jsonl` with `N >= 2`.
/// Non-canonical names (leading zeros, non-digits, `.tmp` suffixes, `v1` used
/// with the session prefix) are ignored.
fn parse_generation_filename(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("session.v")?.strip_suffix(".jsonl")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if digits.len() > 1 && digits.starts_with('0') {
        return None;
    }
    let version: u32 = digits.parse().ok()?;
    (version >= 2).then_some(version)
}

/// Resolve the generation file to read for a session directory.
///
/// Picks the highest `N >= 2` among files named `session.v<N>.jsonl`
/// (strictly parsed; `.tmp` and other files are ignored). If none exist, falls
/// back to `events.jsonl` as version 1. Returns `Ok(None)` when the directory
/// (or any log file) does not exist.
pub fn resolve_generation(dir: &Path) -> Result<Option<(u32, PathBuf)>, FormatError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(FormatError::Io(format!("read {}: {error}", dir.display()))),
    };
    let mut best: Option<(u32, PathBuf)> = None;
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(version) = parse_generation_filename(&name) else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if best.as_ref().map(|(v, _)| version > *v).unwrap_or(true) {
            best = Some((version, path));
        }
    }
    if best.is_some() {
        return Ok(best);
    }
    let legacy = dir.join(LEGACY_FILENAME);
    if legacy.is_file() {
        return Ok(Some((1, legacy)));
    }
    Ok(None)
}

/// Read a JSONL event log tolerantly: empty and malformed lines (e.g. a torn
/// trailing line from a killed writer, or invalid UTF-8) are skipped and every
/// valid [`Event`] line is kept.
fn read_events_file(path: &Path) -> Result<Vec<Event>, FormatError> {
    let bytes = std::fs::read(path).map_err(|error| FormatError::Io(format!("read {}: {error}", path.display())))?;
    let text = String::from_utf8_lossy(&bytes);
    let mut events = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<Event>(line) {
            events.push(event);
        }
    }
    Ok(events)
}

/// Read the highest generation of a session directory and migrate it in
/// memory to [`CURRENT_FORMAT`] (never writes to disk).
///
/// Returns `Ok(None)` when the directory has no session log, and
/// [`FormatError::FutureVersion`] when the log's version is newer than
/// [`CURRENT_FORMAT`].
pub fn read_generation(dir: &Path) -> Result<Option<OpenedGeneration>, FormatError> {
    let Some((version, path)) = resolve_generation(dir)? else {
        return Ok(None);
    };
    if version > CURRENT_FORMAT {
        return Err(FormatError::FutureVersion { found: version, current: CURRENT_FORMAT });
    }
    let events = read_events_file(&path)?;
    let events = migrate_events(events, version)?;
    validate_migrated(&events)?;
    Ok(Some(OpenedGeneration { version: CURRENT_FORMAT, path, events }))
}

/// One in-memory migration step: transforms events from format `a` to `a + 1`.
pub type MigrationFn = fn(Vec<Event>) -> Result<Vec<Event>, FormatError>;

/// Ordered migration chain from older to newer format versions. Steps are
/// adjacent (`from + 1 == to`); add a new entry here when bumping
/// [`CURRENT_FORMAT`]. Empty at format version 1.
pub const CHAIN: &[(u32, u32, MigrationFn)] = &[];

/// Apply adjacent migration steps in order from `from` to `to`.
///
/// Returns `events` unchanged when `from == to`. A missing adjacent step (or
/// an attempted downgrade) yields [`FormatError::Migration`]. Step functions
/// are invoked in ascending version order; a step's own error is propagated.
pub fn migrate_with_chain(mut events: Vec<Event>, from: u32, to: u32, chain: &[(u32, u32, MigrationFn)]) -> Result<Vec<Event>, FormatError> {
    if from == to {
        return Ok(events);
    }
    if from > to {
        return Err(FormatError::Migration { from, to, message: format!("cannot downgrade session log format from v{from} to v{to}") });
    }
    let mut current = from;
    while current < to {
        let next = current + 1;
        let Some((_, _, step)) = chain.iter().find(|(a, b, _)| *a == current && *b == next) else {
            return Err(FormatError::Migration { from, to, message: format!("missing migration step from v{current} to v{next}") });
        };
        events = step(events)?;
        current = next;
    }
    Ok(events)
}

/// Migrate `events` from `from` to [`CURRENT_FORMAT`] using [`CHAIN`].
/// Validation is the caller's job ([`validate_migrated`]).
pub fn migrate_events(events: Vec<Event>, from: u32) -> Result<Vec<Event>, FormatError> {
    migrate_with_chain(events, from, CURRENT_FORMAT, CHAIN)
}

/// Validate the events produced by a read/migration: `seq` must be strictly
/// increasing in file order. Gaps are allowed; duplicates and regressions are
/// rejected with [`FormatError::Invalid`].
pub fn validate_migrated(events: impl AsRef<[Event]>) -> Result<(), FormatError> {
    let events = events.as_ref();
    let mut previous: Option<u64> = None;
    for event in events {
        if let Some(prev) = previous {
            if event.seq <= prev {
                return Err(FormatError::Invalid(format!(
                    "event seq must be strictly increasing: seq {} (event {}, type {}) follows seq {prev}",
                    event.seq, event.id, event.kind
                )));
            }
        }
        previous = Some(event.seq);
    }
    Ok(())
}

/// Open a session directory for appending at [`CURRENT_FORMAT`].
///
/// See [`open_for_append_at`].
pub fn open_for_append(dir: &Path, session_id: &str) -> Result<(EventLog, u32), FormatError> {
    open_for_append_at(dir, session_id, CURRENT_FORMAT, CHAIN)
}

/// Open a session directory for appending at `target_version`.
///
/// - No log yet: create `dir` and a fresh empty log at
///   [`generation_filename(target_version)`].
/// - Existing log at `target_version`: replay it.
/// - Existing log newer than `target_version`: [`FormatError::FutureVersion`].
/// - Existing log older than `target_version`: read it, migrate in memory
///   through `chain`, validate, then publish the migrated log as a new
///   generation file exclusively (`create_new`). The old generation file is
///   left untouched. If another writer published the target generation first,
///   that file wins and is replayed. The returned log replays the target
///   generation and appends new events there.
pub fn open_for_append_at(dir: &Path, session_id: &str, target_version: u32, chain: &[(u32, u32, MigrationFn)]) -> Result<(EventLog, u32), FormatError> {
    let Some((version, path)) = resolve_generation(dir)? else {
        std::fs::create_dir_all(dir).map_err(|error| FormatError::Io(format!("create {}: {error}", dir.display())))?;
        let target_path = dir.join(generation_filename(target_version));
        let log = EventLog::with_file(session_id, &target_path).map_err(|error| FormatError::Io(format!("open {}: {error}", target_path.display())))?;
        return Ok((log, target_version));
    };

    if version == target_version {
        let log = EventLog::replay(&path).map_err(|error| FormatError::Io(format!("replay {}: {error}", path.display())))?;
        // Same structural invariant as the read path: never append to a log
        // whose seq numbers duplicate or regress (that would make
        // `read_generation` reject the session forever).
        validate_migrated(log.events())?;
        return Ok((log, version));
    }
    if version > target_version {
        return Err(FormatError::FutureVersion { found: version, current: target_version });
    }

    // Older generation: migrate in memory and publish a new generation file.
    let events = read_events_file(&path)?;
    let migrated = migrate_with_chain(events, version, target_version, chain)?;
    validate_migrated(&migrated)?;
    let mut bytes: Vec<u8> = Vec::new();
    for event in &migrated {
        let line = serde_json::to_string(event).map_err(|error| FormatError::Invalid(format!("encode event {}: {error}", event.seq)))?;
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
    }
    let final_name = generation_filename(target_version);
    let final_path = dir.join(&final_name);
    let tmp_path = dir.join(format!("{final_name}.tmp"));
    write_tmp_and_publish(&tmp_path, &final_path, &bytes, dir)?;
    let log = EventLog::replay(&final_path).map_err(|error| FormatError::Io(format!("replay {}: {error}", final_path.display())))?;
    Ok((log, target_version))
}

/// Stage `bytes` in `tmp_path`, then publish `final_path` exclusively.
///
/// The old generation file is never touched. If `final_path` already exists
/// (a concurrent writer published first), the staged temp file is dropped and
/// the caller replays the existing file.
fn write_tmp_and_publish(tmp_path: &Path, final_path: &Path, bytes: &[u8], dir: &Path) -> Result<(), FormatError> {
    let write_tmp = || -> std::io::Result<()> {
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).open(tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()
    };
    if let Err(error) = write_tmp() {
        let _ = std::fs::remove_file(tmp_path);
        return Err(FormatError::Io(format!("write {}: {error}", tmp_path.display())));
    }

    let published = match OpenOptions::new().write(true).create_new(true).open(final_path) {
        Ok(mut file) => {
            if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
                drop(file);
                let _ = std::fs::remove_file(final_path);
                let _ = std::fs::remove_file(tmp_path);
                return Err(FormatError::Io(format!("publish {}: {error}", final_path.display())));
            }
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => {
            let _ = std::fs::remove_file(tmp_path);
            return Err(FormatError::Io(format!("publish {}: {error}", final_path.display())));
        }
    };

    let _ = std::fs::remove_file(tmp_path);
    if published {
        // Best-effort directory fsync so the new directory entry is durable.
        // Windows has no directory fsync equivalent; skip it there.
        let _ = dir;
        #[cfg(unix)]
        {
            let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_session_format_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn event(session: &str, seq: u64, kind: &str, data: serde_json::Value) -> Event {
        Event {
            v: 1,
            id: format!("evt_{session}_{seq}"),
            seq,
            ts: "2026-01-01T00:00:00Z".to_string(),
            session_id: session.to_string(),
            parent_id: None,
            kind: kind.to_string(),
            data,
        }
    }

    fn write_jsonl(path: &Path, events: &[Event]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut text = String::new();
        for e in events {
            text.push_str(&serde_json::to_string(e).unwrap());
            text.push('\n');
        }
        std::fs::write(path, text).unwrap();
    }

    fn read_lines_as_events(path: &Path) -> Vec<Event> {
        std::fs::read_to_string(path).unwrap().lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str::<Event>(l).unwrap()).collect()
    }

    /// Extract the error from `open_for_append*` (its `Ok` type has no `Debug`,
    /// so `unwrap_err` is unavailable).
    fn open_err(result: Result<(EventLog, u32), FormatError>) -> FormatError {
        match result {
            Ok((_, version)) => panic!("expected an error, opened format v{version}"),
            Err(error) => error,
        }
    }

    /// Synthetic v1 -> v2 step: bump `v` and tag `data.migrated_v2`.
    fn v1_to_v2(mut events: Vec<Event>) -> Result<Vec<Event>, FormatError> {
        for e in &mut events {
            assert_eq!(e.v, 1, "v1_to_v2 expects v1 events");
            e.v = 2;
            if let Some(obj) = e.data.as_object_mut() {
                obj.insert("migrated_v2".to_string(), serde_json::Value::Bool(true));
            }
        }
        Ok(events)
    }

    /// Synthetic v2 -> v3 step: requires v2 events, bumps `v` and tags
    /// `data.migrated_v3`.
    fn v2_to_v3(mut events: Vec<Event>) -> Result<Vec<Event>, FormatError> {
        for e in &mut events {
            if e.v != 2 {
                return Err(FormatError::Migration { from: 2, to: 3, message: format!("expected v2 event, got v{}", e.v) });
            }
            e.v = 3;
            if let Some(obj) = e.data.as_object_mut() {
                obj.insert("migrated_v3".to_string(), serde_json::Value::Bool(true));
            }
        }
        Ok(events)
    }

    fn v1_to_v2_duplicate_seq(mut events: Vec<Event>) -> Result<Vec<Event>, FormatError> {
        for e in &mut events {
            e.v = 2;
            e.seq = 1;
        }
        Ok(events)
    }

    /// Directory used by the concurrent-publisher migration test below.
    static CONCURRENT_PUBLISH_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

    /// Migration step that simulates another writer publishing `session.v2.jsonl`
    /// while this process is still migrating the v1 log.
    fn v1_to_v2_with_concurrent_publisher(events: Vec<Event>) -> Result<Vec<Event>, FormatError> {
        if let Some(dir) = CONCURRENT_PUBLISH_DIR.lock().map(|g| g.clone()).unwrap_or(None) {
            let winner = vec![event("ses_race", 7, "message/user", serde_json::json!({"content": "published first"}))];
            write_jsonl(&dir.join("session.v2.jsonl"), &winner);
        }
        v1_to_v2(events)
    }

    #[test]
    fn open_for_append_tolerates_torn_multibyte_tail_and_rejects_duplicate_seqs() {
        let dir = tmp_dir("torn_utf8");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let e1 = event("ses_t", 1, "message/user", serde_json::json!({"content": "你好世界"}));
        let e2 = event("ses_t", 2, "message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": "🚀 done"}]}));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(serde_json::to_string(&e1).unwrap().as_bytes());
        bytes.push(b'\n');
        let line2 = serde_json::to_string(&e2).unwrap();
        let cut_in_line2 = line2.find('🚀').unwrap() + 2; // mid 4-byte UTF-8 sequence
        bytes.extend_from_slice(&line2.as_bytes()[..cut_in_line2]);
        std::fs::write(&path, &bytes).unwrap();

        // Tolerant read and append-on-open agree on the complete prefix.
        let opened = read_generation(&dir).unwrap().expect("events.jsonl generation");
        assert_eq!(opened.events.len(), 1);
        assert_eq!(opened.events[0].seq, 1);
        let (mut log, version) = open_for_append(&dir, "ses_t").expect("torn multibyte tail must be tolerated on append");
        assert_eq!(version, CURRENT_FORMAT);
        assert_eq!(log.events().len(), 1);
        assert_eq!(log.events()[0].data["content"], "你好世界");
        let ev = log.emit("turn/ended", serde_json::json!({"outcome": "interrupted"}));
        assert_eq!(ev.seq, 2, "seq continues after the last complete event");
        drop(log);
        let reopened = read_generation(&dir).unwrap().expect("generation readable");
        assert_eq!(reopened.events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
        let _ = std::fs::remove_dir_all(&dir);

        // Duplicate seqs are rejected by both the read path and the append path.
        let dir = tmp_dir("dup_seq");
        std::fs::create_dir_all(&dir).unwrap();
        write_jsonl(
            &dir.join("events.jsonl"),
            &[event("ses_d", 1, "message/user", serde_json::json!({"content": "a"})), event("ses_d", 1, "message/user", serde_json::json!({"content": "b"}))],
        );
        assert!(matches!(read_generation(&dir), Err(FormatError::Invalid(_))));
        assert!(matches!(open_for_append(&dir, "ses_d"), Err(FormatError::Invalid(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generation_filename_keeps_v1_canonical_and_numbers_later_versions() {
        assert_eq!(generation_filename(0), "events.jsonl");
        assert_eq!(generation_filename(1), "events.jsonl");
        assert_eq!(generation_filename(2), "session.v2.jsonl");
        assert_eq!(generation_filename(10), "session.v10.jsonl");
        assert_eq!(CURRENT_FORMAT, 1);
        assert_eq!(LEGACY_FILENAME, "events.jsonl");
    }

    #[test]
    fn resolve_generation_picks_highest_valid_generation() {
        let dir = tmp_dir("resolve");
        assert_eq!(resolve_generation(&dir).unwrap(), None, "missing dir has no generation");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(resolve_generation(&dir).unwrap(), None, "empty dir has no generation");

        // Only legacy events.jsonl -> version 1.
        let legacy = dir.join("events.jsonl");
        write_jsonl(&legacy, &[event("s", 1, "session/created", serde_json::json!({}))]);
        assert_eq!(resolve_generation(&dir).unwrap(), Some((1, legacy.clone())));

        // Ignored names: v1 prefix, leading zero, non-numeric, .tmp, other files, dirs.
        write_jsonl(&dir.join("session.v1.jsonl"), &[]);
        write_jsonl(&dir.join("session.v02.jsonl"), &[]);
        write_jsonl(&dir.join("session.vabc.jsonl"), &[]);
        write_jsonl(&dir.join("session.v2.jsonl.tmp"), &[]);
        write_jsonl(&dir.join("notes.jsonl"), &[]);
        std::fs::create_dir_all(dir.join("session.v99.jsonl")).unwrap();
        assert_eq!(resolve_generation(&dir).unwrap(), Some((1, legacy.clone())));

        // Highest valid numbered generation wins over legacy and lower numbers.
        write_jsonl(&dir.join("session.v2.jsonl"), &[]);
        write_jsonl(&dir.join("session.v9.jsonl"), &[]);
        write_jsonl(&dir.join("session.v3.jsonl"), &[]);
        assert_eq!(resolve_generation(&dir).unwrap(), Some((9, dir.join("session.v9.jsonl"))));

        std::fs::remove_file(dir.join("session.v9.jsonl")).unwrap();
        assert_eq!(resolve_generation(&dir).unwrap(), Some((3, dir.join("session.v3.jsonl"))));
        std::fs::remove_file(dir.join("session.v3.jsonl")).unwrap();
        std::fs::remove_file(dir.join("session.v2.jsonl")).unwrap();
        assert_eq!(resolve_generation(&dir).unwrap(), Some((1, legacy)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_generation_skips_torn_lines_and_returns_valid_events() {
        let dir = tmp_dir("torn");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let e1 = event("s", 1, "session/created", serde_json::json!({"cwd": "/w"}));
        let e2 = event("s", 2, "message/user", serde_json::json!({"content": "hi"}));
        let content = format!("{}\n\n{{\"v\":1,\"id\":\"evt_torn\"\n{}\n", serde_json::to_string(&e1).unwrap(), serde_json::to_string(&e2).unwrap());
        std::fs::write(&path, content).unwrap();

        let opened = read_generation(&dir).unwrap().expect("events.jsonl is a generation");
        assert_eq!(opened.version, CURRENT_FORMAT);
        assert_eq!(opened.path, path);
        let seqs: Vec<u64> = opened.events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2], "valid lines survive, torn line is skipped");
        assert_eq!(opened.events[0].kind, "session/created");
        assert_eq!(opened.events[1].data["content"], "hi");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_generation_returns_none_without_log_and_rejects_future_version() {
        let dir = tmp_dir("future");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(read_generation(&dir).unwrap().is_none());

        // A newer numbered generation is picked first and rejected as future.
        write_jsonl(&dir.join("events.jsonl"), &[event("s", 1, "session/created", serde_json::json!({}))]);
        write_jsonl(&dir.join("session.v2.jsonl"), &[event("s", 1, "session/created", serde_json::json!({}))]);
        let err = read_generation(&dir).unwrap_err();
        assert_eq!(err, FormatError::FutureVersion { found: 2, current: CURRENT_FORMAT });
        assert!(err.to_string().contains("newer than supported"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrate_with_chain_applies_adjacent_steps_in_order_and_reports_missing_steps() {
        let chain: &[(u32, u32, MigrationFn)] = &[(1, 2, v1_to_v2), (2, 3, v2_to_v3)];
        let events =
            vec![event("s", 1, "session/created", serde_json::json!({"cwd": "/w"})), event("s", 2, "message/user", serde_json::json!({"content": "hi"}))];

        // from == to is a no-op, even without a chain.
        let same = migrate_with_chain(events.clone(), 1, 1, &[]).unwrap();
        assert_eq!(same.len(), 2);
        assert!(same.iter().all(|e| e.v == 1 && e.data.get("migrated_v2").is_none()));

        let migrated = migrate_with_chain(events.clone(), 1, 3, chain).unwrap();
        assert_eq!(migrated.len(), 2);
        for e in &migrated {
            assert_eq!(e.v, 3, "both steps applied in order");
            assert_eq!(e.data["migrated_v2"], serde_json::json!(true));
            assert_eq!(e.data["migrated_v3"], serde_json::json!(true));
        }
        assert_eq!(migrated[1].data["content"], "hi");

        // Partial chain (1 -> 2 only).
        let v2 = migrate_with_chain(events.clone(), 1, 2, chain).unwrap();
        assert!(v2.iter().all(|e| e.v == 2 && e.data.get("migrated_v3").is_none()));

        // Missing adjacent step: 1 -> 2 exists, 2 -> 3 does not.
        let err = migrate_with_chain(events.clone(), 1, 3, &[(1, 2, v1_to_v2)]).unwrap_err();
        assert!(matches!(&err, FormatError::Migration { from: 1, to: 3, .. }), "{err:?}");
        assert!(err.to_string().contains("missing migration step from v2 to v3"), "{err}");

        // Non-adjacent chain entries are not applied as if they were adjacent.
        let err = migrate_with_chain(events.clone(), 1, 3, &[(1, 3, v2_to_v3)]).unwrap_err();
        assert!(matches!(err, FormatError::Migration { from: 1, to: 3, .. }), "{err:?}");

        // Empty chain cannot migrate 1 -> 2.
        let err = migrate_with_chain(events.clone(), 1, 2, &[]).unwrap_err();
        assert!(err.to_string().contains("missing migration step from v1 to v2"), "{err}");

        // Downgrades are rejected.
        let err = migrate_with_chain(events.clone(), 3, 1, chain).unwrap_err();
        assert!(matches!(err, FormatError::Migration { from: 3, to: 1, .. }), "{err:?}");

        // Step errors propagate.
        let bad = migrate_with_chain(vec![event("s", 1, "message/user", serde_json::json!({}))], 2, 3, chain);
        assert!(matches!(bad, Err(FormatError::Migration { from: 2, to: 3, .. })));
    }

    #[test]
    fn migrate_events_uses_current_chain_and_is_identity_at_current_format() {
        let events = vec![event("s", 1, "session/created", serde_json::json!({})), event("s", 2, "message/user", serde_json::json!({"content": "hi"}))];
        let out = migrate_events(events.clone(), CURRENT_FORMAT).unwrap();
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|e| e.v == 1));
        assert!(CHAIN.is_empty(), "format v1 has no migration steps yet");
    }

    #[test]
    fn validate_migrated_requires_strictly_increasing_seq() {
        let seqs = |list: &[u64]| -> Vec<Event> { list.iter().map(|&s| event("s", s, "message/user", serde_json::json!({}))).collect() };
        assert!(validate_migrated(seqs(&[])).is_ok());
        assert!(validate_migrated(seqs(&[1])).is_ok());
        assert!(validate_migrated(seqs(&[1, 2, 3])).is_ok());
        assert!(validate_migrated(seqs(&[1, 3, 7])).is_ok(), "gaps are allowed");
        for bad in [vec![1, 1], vec![2, 1], vec![1, 2, 2], vec![3, 2, 4]] {
            let err = validate_migrated(seqs(&bad)).unwrap_err();
            assert!(matches!(err, FormatError::Invalid(_)), "{bad:?}: {err:?}");
            assert!(err.to_string().contains("strictly increasing"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn open_for_append_creates_legacy_events_file_for_current_format() {
        let dir = tmp_dir("new_session").join("ses_new");
        let (mut log, version) = open_for_append(&dir, "ses_new").unwrap();
        assert_eq!(version, CURRENT_FORMAT);
        let file = dir.join("events.jsonl");
        assert_eq!(log.file_path(), Some(file.as_path()));
        assert!(log.holds_writer_lock());
        assert!(!dir.join("session.v1.jsonl").exists(), "v1 keeps the legacy filename");
        log.emit("session/created", serde_json::json!({"cwd": "/w"}));
        log.emit("message/user", serde_json::json!({"content": "hello"}));
        drop(log);
        let events = read_lines_as_events(&file);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].seq, 1);
        assert!(dir.join(".writer.lock").is_file());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn open_for_append_at_migrates_legacy_log_to_new_generation_and_keeps_old_file() {
        let dir = tmp_dir("migrate_append");
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("events.jsonl");
        write_jsonl(
            &legacy,
            &[
                event("ses_mig", 1, "session/created", serde_json::json!({"cwd": "/w"})),
                event("ses_mig", 2, "message/user", serde_json::json!({"content": "old"})),
            ],
        );
        let legacy_before = std::fs::read(&legacy).unwrap();

        let (mut log, version) = open_for_append_at(&dir, "ses_mig", 2, &[(1, 2, v1_to_v2)]).unwrap();
        assert_eq!(version, 2);
        let v2_path = dir.join("session.v2.jsonl");
        assert_eq!(log.file_path(), Some(v2_path.as_path()));
        assert!(log.holds_writer_lock());
        assert_eq!(log.events().len(), 2);
        assert!(log.events().iter().all(|e| e.v == 2 && e.data["migrated_v2"] == serde_json::json!(true)));
        assert_eq!(log.events()[1].data["content"], "old");
        // Published generation is complete; temp file is gone; v1 untouched.
        let published = read_lines_as_events(&v2_path);
        assert_eq!(published.len(), 2);
        assert!(published.iter().all(|e| e.v == 2));
        assert!(!dir.join("session.v2.jsonl.tmp").exists(), "temp file must be removed after publish");
        assert_eq!(std::fs::read(&legacy).unwrap(), legacy_before, "events.jsonl must never be rewritten");
        assert_eq!(resolve_generation(&dir).unwrap(), Some((2, v2_path.clone())));

        // New events append to the new generation, continuing the seq.
        let new_event = log.emit("message/user", serde_json::json!({"content": "new"}));
        assert_eq!(new_event.seq, 3);
        assert_eq!(read_lines_as_events(&v2_path).len(), 3);
        assert_eq!(std::fs::read(&legacy).unwrap(), legacy_before, "old generation still untouched");
        drop(log);

        // Opening again with the same target replays v2 and appends to it.
        let (mut log2, version2) = open_for_append_at(&dir, "ses_mig", 2, &[(1, 2, v1_to_v2)]).unwrap();
        assert_eq!(version2, 2);
        assert_eq!(log2.file_path(), Some(v2_path.as_path()));
        assert_eq!(log2.events().len(), 3, "replays the migrated + appended events");
        assert_eq!(log2.events()[2].data["content"], "new");
        let fourth = log2.emit("message/assistant", serde_json::json!({"blocks": []}));
        assert_eq!(fourth.seq, 4);
        drop(log2);
        let final_lines = read_lines_as_events(&v2_path);
        assert_eq!(final_lines.len(), 4);
        assert_eq!(final_lines[3].seq, 4);
        assert_eq!(std::fs::read(&legacy).unwrap(), legacy_before, "events.jsonl must stay untouched");

        // Opening with a lower target than the on-disk generation is refused.
        let err = open_err(open_for_append_at(&dir, "ses_mig", 1, &[(1, 2, v1_to_v2)]));
        assert_eq!(err, FormatError::FutureVersion { found: 2, current: 1 });
        assert_eq!(read_lines_as_events(&legacy).len(), 2, "legacy log is still intact");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_for_append_at_picks_existing_published_generation_without_overwriting() {
        let dir = tmp_dir("concurrent_existing");
        let v2 = dir.join("session.v2.jsonl");
        write_jsonl(&dir.join("events.jsonl"), &[event("ses_c", 1, "message/user", serde_json::json!({"content": "old"}))]);
        let winner = vec![
            event("ses_race", 10, "message/user", serde_json::json!({"content": "already published"})),
            event("ses_race", 11, "message/assistant", serde_json::json!({"blocks": []})),
        ];
        write_jsonl(&v2, &winner);
        let v2_before = std::fs::read(&v2).unwrap();

        let (log, version) = open_for_append_at(&dir, "ses_c", 2, &[(1, 2, v1_to_v2)]).unwrap();
        assert_eq!(version, 2);
        assert_eq!(log.file_path(), Some(v2.as_path()));
        assert_eq!(log.events().len(), 2, "existing v2 content wins; migration was not published");
        assert_eq!(log.events()[0].seq, 10);
        assert_eq!(log.events()[0].data["content"], "already published");
        assert_eq!(std::fs::read(&v2).unwrap(), v2_before, "existing generation must not be overwritten");
        assert!(!dir.join("session.v2.jsonl.tmp").exists());
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_for_append_at_loses_publish_race_to_concurrent_writer() {
        let dir = tmp_dir("concurrent_race");
        write_jsonl(&dir.join("events.jsonl"), &[event("ses_race", 1, "message/user", serde_json::json!({"content": "old"}))]);
        *CONCURRENT_PUBLISH_DIR.lock().unwrap() = Some(dir.clone());
        let result = open_for_append_at(&dir, "ses_race", 2, &[(1, 2, v1_to_v2_with_concurrent_publisher)]);
        *CONCURRENT_PUBLISH_DIR.lock().unwrap() = None;

        let (log, version) = result.unwrap();
        assert_eq!(version, 2);
        let v2 = dir.join("session.v2.jsonl");
        assert_eq!(log.file_path(), Some(v2.as_path()));
        assert_eq!(log.events().len(), 1, "the concurrently published file wins");
        assert_eq!(log.events()[0].seq, 7);
        assert_eq!(log.events()[0].data["content"], "published first");
        assert!(!dir.join("session.v2.jsonl.tmp").exists(), "losing temp file must be removed");
        let published = read_lines_as_events(&v2);
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].seq, 7);
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_for_append_at_errors_do_not_publish_anything() {
        // Missing migration step.
        let dir = tmp_dir("missing_step");
        write_jsonl(
            &dir.join("events.jsonl"),
            &[
                event("ses_e", 1, "message/user", serde_json::json!({"content": "x"})),
                event("ses_e", 2, "message/assistant", serde_json::json!({"blocks": []})),
            ],
        );
        let err = open_err(open_for_append_at(&dir, "ses_e", 3, &[(1, 2, v1_to_v2)]));
        assert!(matches!(err, FormatError::Migration { from: 1, to: 3, .. }), "{err:?}");
        assert!(!dir.join("session.v3.jsonl").exists());
        assert!(!dir.join("session.v3.jsonl.tmp").exists());
        assert_eq!(resolve_generation(&dir).unwrap().unwrap().0, 1);

        // Invalid sequence produced by migration (duplicate seq 1, 1).
        let err = open_err(open_for_append_at(&dir, "ses_e", 2, &[(1, 2, v1_to_v2_duplicate_seq)]));
        assert!(matches!(err, FormatError::Invalid(_)), "{err:?}");
        assert!(!dir.join("session.v2.jsonl").exists(), "invalid migration must not be published");
        assert!(!dir.join("session.v2.jsonl.tmp").exists());
        assert_eq!(std::fs::read_to_string(dir.join("events.jsonl")).unwrap().lines().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_generation_migrates_in_memory_never_writes() {
        // With CURRENT_FORMAT = 1 and an empty CHAIN, reading v1 is identity
        // and leaves the directory exactly as it was.
        let dir = tmp_dir("read_only");
        let legacy = dir.join("events.jsonl");
        write_jsonl(&legacy, &[event("s", 1, "session/created", serde_json::json!({}))]);
        let before: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        let opened = read_generation(&dir).unwrap().unwrap();
        assert_eq!(opened.events.len(), 1);
        let after: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(before, after, "read_generation must not create or rewrite files");
        assert!(!dir.join("session.v2.jsonl").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
