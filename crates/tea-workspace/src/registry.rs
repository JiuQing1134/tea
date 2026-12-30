//! Append-only session registry and tombstone projection.
//!
//! Every sessions root (`<home>/projects/<project-key>/sessions`) keeps a
//! `registry.jsonl` ledger recording lifecycle events: registration, forks,
//! deletion start (`SessionDeleting`) and deletion completion (`SessionDeleted`).
//! The ledger is the source of truth for which sessions exist and which are
//! being deleted; [`project_registry`] folds it into a [`RegistryState`].
//!
//! Deletion is two-phase: [`append_registry_event`] records `SessionDeleting`
//! before files are removed (the session is then *tombstoned*: hidden from
//! listings and resolution while its cleanup may still be pending), and
//! `SessionDeleted` once cleanup finished. A `SessionDeleting` without a later
//! `SessionDeleted` keeps the id tombstoned so `gc_tombstones` can finish the
//! job after a crash.
//!
//! Writers serialize ledger appends with an exclusive `fs2` lock on
//! `<sessions_root>/.registry.lock` (the lock file is never deleted).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Ledger file name inside a sessions root.
pub const REGISTRY_FILENAME: &str = "registry.jsonl";
/// Exclusive cross-process lock file guarding [`REGISTRY_FILENAME`].
pub const REGISTRY_LOCK: &str = ".registry.lock";

/// One registry lifecycle event (`kind` tag in JSON, `snake_case`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RegistryEvent {
    /// A session directory became known to the registry.
    SessionRegistered {
        session_id: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// A session was forked from `from` at `at_seq` (informational).
    SessionForked { session_id: String, from: String, at_seq: u64 },
    /// Deletion started: the session is tombstoned until `SessionDeleted`.
    SessionDeleting {
        session_id: String,
        actor: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Deletion finished; `reclaimed_bytes` is the directory size removed.
    SessionDeleted { session_id: String, actor: String, reclaimed_bytes: u64 },
}

/// One line of `registry.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryRecord {
    pub seq: u64,
    pub ts: String,
    pub event: RegistryEvent,
}

/// Folded view of one session from the registry ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrySession {
    pub session_id: String,
    pub path: String,
    pub parent_id: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub created_ts: String,
    /// True once deletion was started or completed for this id.
    pub deleted: bool,
}

/// Projected registry state: all known sessions plus deletion sets.
#[derive(Debug, Clone, Default)]
pub struct RegistryState {
    pub sessions: BTreeMap<String, RegistrySession>,
    /// Ids with a `SessionDeleting` not yet followed by `SessionDeleted`.
    pub deleting: BTreeSet<String>,
    /// Ids whose `SessionDeleted` was observed.
    pub deleted: BTreeSet<String>,
}

impl RegistryState {
    /// True when deletion started (`SessionDeleting`) and has not finished
    /// (`SessionDeleted`).
    pub fn is_tombstoned(&self, session_id: &str) -> bool {
        self.deleting.contains(session_id) && !self.deleted.contains(session_id)
    }
}

/// Current UTC time formatted as RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
pub(crate) fn now_rfc3339() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format_rfc3339_secs(secs)
}

/// Format Unix seconds as `YYYY-MM-DDTHH:MM:SSZ` (Howard Hinnant's
/// `civil_from_days` algorithm; no external date dependency).
fn format_rfc3339_secs(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Append one lifecycle event to `<sessions_root>/registry.jsonl`.
///
/// Takes the exclusive `<sessions_root>/.registry.lock`, computes the next
/// `seq` from the existing ledger (tolerating torn/malformed lines), appends
/// one compact JSON line, calls `sync_data`, and releases the lock. Returns
/// the record written.
pub fn append_registry_event(sessions_root: &Path, event: RegistryEvent) -> Result<RegistryRecord, String> {
    std::fs::create_dir_all(sessions_root).map_err(|e| format!("create sessions directory {}: {e}", sessions_root.display()))?;
    let lock_path = sessions_root.join(REGISTRY_LOCK);
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("open registry lock {}: {e}", lock_path.display()))?;
    fs2::FileExt::lock_exclusive(&lock_file).map_err(|e| format!("lock registry {}: {e}", lock_path.display()))?;

    let registry_path = sessions_root.join(REGISTRY_FILENAME);
    let mut next_seq = 1u64;
    let mut needs_newline = false;
    if let Ok(bytes) = std::fs::read(&registry_path) {
        needs_newline = bytes.last().map(|&b| b != b'\n').unwrap_or(false);
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
                if let Some(seq) = value.get("seq").and_then(|s| s.as_u64()) {
                    next_seq = next_seq.max(seq.saturating_add(1));
                }
            }
        }
    }

    let record = RegistryRecord { seq: next_seq, ts: now_rfc3339(), event };
    let write_result = (|| -> Result<(), String> {
        let mut line = String::new();
        if needs_newline {
            line.push('\n');
        }
        line.push_str(&serde_json::to_string(&record).map_err(|e| format!("encode registry record: {e}"))?);
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .truncate(false)
            .open(&registry_path)
            .map_err(|e| format!("open registry {}: {e}", registry_path.display()))?;
        file.write_all(line.as_bytes()).map_err(|e| format!("append registry {}: {e}", registry_path.display()))?;
        file.sync_data().map_err(|e| format!("sync registry {}: {e}", registry_path.display()))
    })();
    let _ = fs2::FileExt::unlock(&lock_file);
    write_result?;
    Ok(record)
}

/// Fold `<sessions_root>/registry.jsonl` into a [`RegistryState`].
///
/// Missing ledgers yield an empty state. Malformed or truncated lines are
/// skipped (tolerant parse). Effects:
/// - `SessionRegistered` inserts/updates a session (keeping the original
///   `created_ts`), clearing its `deleted` flag.
/// - `SessionDeleting` marks the session `deleted` and adds the id to
///   `deleting` (tombstone).
/// - `SessionDeleted` marks the session `deleted`, removes the id from
///   `deleting`, and adds it to `deleted`.
/// - `SessionForked` is informational and does not change the projection.
pub fn project_registry(sessions_root: &Path) -> RegistryState {
    let mut state = RegistryState::default();
    let path = sessions_root.join(REGISTRY_FILENAME);
    let Ok(bytes) = std::fs::read(&path) else {
        return state;
    };
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<RegistryRecord>(line) else {
            continue;
        };
        match record.event {
            RegistryEvent::SessionRegistered { session_id, path, parent_id, cwd, title } => {
                let created_ts = state.sessions.get(&session_id).map(|s| s.created_ts.clone()).unwrap_or_else(|| record.ts.clone());
                state.sessions.insert(session_id.clone(), RegistrySession { session_id, path, parent_id, cwd, title, created_ts, deleted: false });
            }
            RegistryEvent::SessionForked { .. } => {}
            RegistryEvent::SessionDeleting { session_id, .. } => {
                if let Some(session) = state.sessions.get_mut(&session_id) {
                    session.deleted = true;
                }
                state.deleting.insert(session_id);
            }
            RegistryEvent::SessionDeleted { session_id, .. } => {
                state.deleting.remove(&session_id);
                if let Some(session) = state.sessions.get_mut(&session_id) {
                    session.deleted = true;
                }
                state.deleted.insert(session_id);
            }
        }
    }
    state
}

/// True when `session_id` has a pending deletion (`SessionDeleting` without a
/// later `SessionDeleted`) in `<sessions_root>/registry.jsonl`.
pub fn is_tombstoned(sessions_root: &Path, session_id: &str) -> bool {
    project_registry(sessions_root).is_tombstoned(session_id)
}

/// Convenience wrapper emitting `SessionRegistered`; idempotent (returns
/// `Ok(())` without appending when the session id is already registered).
pub fn register_session(
    sessions_root: &Path,
    session_id: &str,
    path: &str,
    parent_id: Option<&str>,
    cwd: Option<&str>,
    title: Option<&str>,
) -> Result<(), String> {
    if project_registry(sessions_root).sessions.contains_key(session_id) {
        return Ok(());
    }
    append_registry_event(
        sessions_root,
        RegistryEvent::SessionRegistered {
            session_id: session_id.to_string(),
            path: path.to_string(),
            parent_id: parent_id.map(str::to_string),
            cwd: cwd.map(str::to_string),
            title: title.map(str::to_string),
        },
    )?;
    Ok(())
}

/// Live (non-deleted, non-tombstoned) sessions from the registry, ordered by
/// session id.
pub fn list_registered(sessions_root: &Path) -> Vec<RegistrySession> {
    let state = project_registry(sessions_root);
    state.sessions.values().filter(|s| !s.deleted && !state.is_tombstoned(&s.session_id)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_session_registry_{name}_{}_{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn registered(id: &str) -> RegistryEvent {
        RegistryEvent::SessionRegistered {
            session_id: id.to_string(),
            path: format!("/sessions/{id}"),
            parent_id: None,
            cwd: Some("/work".to_string()),
            title: Some(format!("title {id}")),
        }
    }

    #[test]
    fn format_rfc3339_matches_known_timestamps() {
        assert_eq!(format_rfc3339_secs(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339_secs(1_709_210_096), "2024-02-29T12:34:56Z");
        assert_eq!(format_rfc3339_secs(1_735_689_599), "2024-12-31T23:59:59Z");
        let now = now_rfc3339();
        assert_eq!(now.len(), 20, "{now}");
        assert!(now.ends_with('Z') && now.contains('T'), "{now}");
    }

    #[test]
    fn append_assigns_monotonic_seq_and_compact_jsonl_lines() {
        let root = tmp("append");
        let r1 = append_registry_event(&root, registered("ses_a")).unwrap();
        let r2 = append_registry_event(&root, RegistryEvent::SessionForked { session_id: "ses_b".into(), from: "ses_a".into(), at_seq: 3 }).unwrap();
        let r3 =
            append_registry_event(&root, RegistryEvent::SessionDeleting { session_id: "ses_a".into(), actor: "tester".into(), reason: Some("delete".into()) })
                .unwrap();
        assert_eq!((r1.seq, r2.seq, r3.seq), (1, 2, 3));
        for r in [&r1, &r2, &r3] {
            assert!(r.ts.ends_with('Z'), "{}", r.ts);
            assert_eq!(r.ts.len(), 20, "{}", r.ts);
        }
        let text = std::fs::read_to_string(root.join(REGISTRY_FILENAME)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(text.ends_with('\n'));
        // Compact (single-line) records with the `kind` tag.
        let v: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(v["seq"], 2);
        assert_eq!(v["event"]["kind"], "session_forked");
        assert_eq!(v["event"]["from"], "ses_a");
        assert!(root.join(REGISTRY_LOCK).is_file(), "lock file is kept in the sessions root");

        // Roundtrip into typed records.
        let back: RegistryRecord = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(back, r1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_registry_tracks_sessions_and_tombstones() {
        let root = tmp("project");
        append_registry_event(&root, registered("ses_a")).unwrap();
        append_registry_event(&root, registered("ses_live")).unwrap();
        append_registry_event(&root, RegistryEvent::SessionForked { session_id: "ses_fork".into(), from: "ses_a".into(), at_seq: 2 }).unwrap();
        assert!(!is_tombstoned(&root, "ses_a"));
        assert_eq!(list_registered(&root).iter().map(|s| s.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_a", "ses_live"]);

        // ses_a: deleting without deleted -> tombstoned.
        append_registry_event(&root, RegistryEvent::SessionDeleting { session_id: "ses_a".into(), actor: "user".into(), reason: Some("cleanup".into()) })
            .unwrap();
        // ses_b: deleting then deleted -> tombstone cleared, moved to deleted.
        append_registry_event(&root, registered("ses_b")).unwrap();
        append_registry_event(&root, RegistryEvent::SessionDeleting { session_id: "ses_b".into(), actor: "user".into(), reason: None }).unwrap();
        append_registry_event(&root, RegistryEvent::SessionDeleted { session_id: "ses_b".into(), actor: "user".into(), reclaimed_bytes: 42 }).unwrap();

        let state = project_registry(&root);
        assert_eq!(state.deleting.iter().cloned().collect::<Vec<_>>(), vec!["ses_a".to_string()]);
        assert_eq!(state.deleted.iter().cloned().collect::<Vec<_>>(), vec!["ses_b".to_string()]);
        assert!(state.is_tombstoned("ses_a"));
        assert!(!state.is_tombstoned("ses_b"), "completed deletion is not a pending tombstone");
        assert!(!state.is_tombstoned("ses_unknown"));
        assert!(is_tombstoned(&root, "ses_a"));
        assert!(!is_tombstoned(&root, "ses_b"));

        let a = &state.sessions["ses_a"];
        assert_eq!(a.path, "/sessions/ses_a");
        assert_eq!(a.cwd.as_deref(), Some("/work"));
        assert_eq!(a.title.as_deref(), Some("title ses_a"));
        assert!(a.deleted);
        assert!(!a.created_ts.is_empty());
        assert!(state.sessions["ses_b"].deleted);
        assert!(!state.sessions["ses_live"].deleted);
        assert_eq!(state.sessions["ses_live"].parent_id, None);

        // Only the live, non-tombstoned session is listed.
        assert_eq!(list_registered(&root).iter().map(|s| s.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_live"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_registry_tolerates_corrupt_and_truncated_lines() {
        let root = tmp("tolerant");
        let good = RegistryRecord { seq: 4, ts: "2026-01-01T00:00:00Z".into(), event: registered("ses_ok") };
        let content = format!("not json at all\n\n{}\n{{\"seq\":5,\"ts\":\"t\",\"event\":{{\"kind\":\"session_reg", serde_json::to_string(&good).unwrap());
        std::fs::write(root.join(REGISTRY_FILENAME), content).unwrap();
        let state = project_registry(&root);
        assert_eq!(state.sessions.len(), 1);
        assert!(state.sessions.contains_key("ses_ok"));
        assert_eq!(state.sessions["ses_ok"].created_ts, "2026-01-01T00:00:00Z");
        assert!(state.deleting.is_empty() && state.deleted.is_empty());

        // Missing ledger -> empty state.
        let empty = tmp("missing");
        assert!(project_registry(&empty).sessions.is_empty());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn append_handles_torn_tail_and_never_reuses_seq() {
        let root = tmp("torn_tail");
        append_registry_event(&root, registered("ses_1")).unwrap();
        // Simulate a crash mid-line (no trailing newline).
        let mut content = std::fs::read_to_string(root.join(REGISTRY_FILENAME)).unwrap();
        content.push_str("{\"seq\":2,\"ts\":\"t\",\"event\":");
        std::fs::write(root.join(REGISTRY_FILENAME), content).unwrap();
        let next = append_registry_event(&root, registered("ses_2")).unwrap();
        assert_eq!(next.seq, 2, "torn line does not hide its seq");
        let state = project_registry(&root);
        assert!(state.sessions.contains_key("ses_1"));
        assert!(state.sessions.contains_key("ses_2"), "torn tail must not merge with the appended record");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn register_session_is_idempotent_and_preserves_metadata() {
        let root = tmp("register");
        register_session(&root, "ses_a", "/sessions/a", Some("ses_parent"), Some("/w"), Some("My session")).unwrap();
        register_session(&root, "ses_a", "/sessions/other", None, None, None).unwrap();
        let text = std::fs::read_to_string(root.join(REGISTRY_FILENAME)).unwrap();
        assert_eq!(text.lines().count(), 1, "second registration must be a no-op");
        let list = list_registered(&root);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].session_id, "ses_a");
        assert_eq!(list[0].path, "/sessions/a");
        assert_eq!(list[0].parent_id.as_deref(), Some("ses_parent"));
        assert_eq!(list[0].cwd.as_deref(), Some("/w"));
        assert_eq!(list[0].title.as_deref(), Some("My session"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_appends_are_serialized_by_the_registry_lock() {
        let root = Arc::new(tmp("concurrent"));
        let mut handles = Vec::new();
        for worker in 0..4 {
            let root = Arc::clone(&root);
            handles.push(std::thread::spawn(move || {
                let mut seqs = Vec::new();
                for i in 0..5 {
                    let id = format!("ses_{worker}_{i}");
                    let record = append_registry_event(&root, registered(&id)).unwrap();
                    seqs.push(record.seq);
                }
                seqs
            }));
        }
        let mut all: Vec<u64> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
        all.sort_unstable();
        assert_eq!(all, (1..=20).collect::<Vec<_>>(), "seqs must be unique and contiguous");
        let state = project_registry(&root);
        assert_eq!(state.sessions.len(), 20);
        let text = std::fs::read_to_string(root.join(REGISTRY_FILENAME)).unwrap();
        assert_eq!(text.lines().count(), 20);
        let _ = std::fs::remove_dir_all(root.as_path());
    }

    #[test]
    fn registry_event_json_shapes_are_stable() {
        let cases = [
            (
                RegistryEvent::SessionRegistered { session_id: "s".into(), path: "p".into(), parent_id: None, cwd: None, title: None },
                "\"kind\":\"session_registered\"",
            ),
            (RegistryEvent::SessionForked { session_id: "s".into(), from: "f".into(), at_seq: 1 }, "\"kind\":\"session_forked\""),
            (RegistryEvent::SessionDeleting { session_id: "s".into(), actor: "a".into(), reason: None }, "\"kind\":\"session_deleting\""),
            (RegistryEvent::SessionDeleted { session_id: "s".into(), actor: "a".into(), reclaimed_bytes: 9 }, "\"kind\":\"session_deleted\""),
        ];
        for (event, needle) in cases {
            let json = serde_json::to_string(&event).unwrap();
            assert!(json.contains(needle), "{json}");
            let back: RegistryEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(back, event, "roundtrip {json}");
        }
        // Records written by hand (e.g. with null/missing optional fields) parse.
        let manual = r#"{"kind":"session_registered","session_id":"s","path":"p","parent_id":null,"cwd":null,"title":null}"#;
        let parsed: RegistryEvent = serde_json::from_str(manual).unwrap();
        assert_eq!(parsed, RegistryEvent::SessionRegistered { session_id: "s".into(), path: "p".into(), parent_id: None, cwd: None, title: None });
        let minimal = r#"{"kind":"session_registered","session_id":"s","path":"p"}"#;
        let parsed: RegistryEvent = serde_json::from_str(minimal).unwrap();
        assert_eq!(parsed, RegistryEvent::SessionRegistered { session_id: "s".into(), path: "p".into(), parent_id: None, cwd: None, title: None });
    }
}
