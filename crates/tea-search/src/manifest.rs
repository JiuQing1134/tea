//! Index manifest (`manifest.json`): one entry per indexed session.
//!
//! Written atomically (`manifest.json.tmp` + rename). A missing, corrupt or
//! wrong-version manifest loads as an empty index; the next [`sync`] rebuilds
//! every provided session from its event log.
//!
//! [`sync`]: crate::SessionSearch::sync

use crate::types::SearchError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

/// Manifest schema version written by this crate.
/// Version 3 tracks pending assistant calls across sync boundaries. Earlier
/// indexes may have duplicated those calls and must rebuild on the next sync.
pub(crate) const MANIFEST_VERSION: u32 = 3;
/// Manifest file name inside the index directory.
pub(crate) const MANIFEST_FILE: &str = "manifest.json";
/// Temporary file used for atomic manifest replacement.
pub(crate) const MANIFEST_TMP_FILE: &str = "manifest.json.tmp";

/// Root of `manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub version: u32,
    #[serde(default)]
    pub sessions: BTreeMap<String, SessionEntry>,
}

/// Indexed state of one session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SessionEntry {
    /// `events.jsonl` path (lossy UTF-8) the index was built from. A different
    /// path for the same session id forces a rebuild.
    pub path: String,
    /// File size in bytes observed at the last sync (may exceed `cursor` when
    /// the log ends with a torn, incomplete line).
    pub size: u64,
    /// File mtime in nanoseconds since the epoch at the last sync.
    pub mtime_ns: u64,
    /// Byte offset just past the last complete (`\n`-terminated) line that
    /// has been consumed.
    pub cursor: u64,
    /// Assistant tool calls already indexed but awaiting a matching tool/call.
    pub pending_calls: BTreeSet<String>,
    /// Total docs indexed for this session (across all segment chunks).
    pub docs: usize,
    /// Session title (from the title doc), if any.
    #[serde(default)]
    pub title: Option<String>,
    /// RFC-3339 UTC timestamp of the event log's mtime at the last sync.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Highest event `seq` seen in this session (0 when unknown).
    #[serde(default)]
    pub last_seq: u64,
}

impl Manifest {
    /// Empty manifest at the current schema version.
    pub fn empty() -> Self {
        Self { version: MANIFEST_VERSION, sessions: BTreeMap::new() }
    }
}

/// Load `manifest.json` from `index_dir`. Missing, unreadable, malformed or
/// wrong-version manifests yield an empty manifest (treated as no index so
/// the next sync rebuilds).
pub(crate) fn load_manifest(index_dir: &Path) -> Manifest {
    let path = index_dir.join(MANIFEST_FILE);
    let Ok(bytes) = std::fs::read(&path) else { return Manifest::empty() };
    match serde_json::from_slice::<Manifest>(&bytes) {
        Ok(m) if m.version == MANIFEST_VERSION => m,
        _ => Manifest::empty(),
    }
}

/// Atomically replace `manifest.json` (write `manifest.json.tmp`, fsync,
/// rename) and return the number of bytes written.
pub(crate) fn write_manifest(index_dir: &Path, manifest: &Manifest) -> Result<u64, SearchError> {
    let json = serde_json::to_vec(manifest)?;
    let tmp = index_dir.join(MANIFEST_TMP_FILE);
    let dst = index_dir.join(MANIFEST_FILE);
    {
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&tmp)?;
        f.write_all(&json)?;
        let _ = f.sync_data();
    }
    std::fs::rename(&tmp, &dst)?;
    Ok(json.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_search_manifest_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrips_and_ignores_corrupt_or_wrong_version() {
        let dir = tmp("roundtrip");
        assert_eq!(load_manifest(&dir), Manifest::empty(), "missing manifest -> empty");
        let mut m = Manifest::empty();
        m.sessions.insert(
            "ses_1".into(),
            SessionEntry {
                path: "C:/x/events.jsonl".into(),
                size: 10,
                mtime_ns: 99,
                cursor: 10,
                pending_calls: BTreeSet::from(["call_1".to_string()]),
                docs: 2,
                title: Some("T".into()),
                updated_at: Some("2026-01-01T00:00:00Z".into()),
                last_seq: 7,
            },
        );
        let n = write_manifest(&dir, &m).unwrap();
        assert!(n > 0);
        assert_eq!(load_manifest(&dir), m);
        assert!(!dir.join(MANIFEST_TMP_FILE).exists());
        // JSON field names are part of the on-disk contract.
        let raw = std::fs::read_to_string(dir.join(MANIFEST_FILE)).unwrap();
        for key in
            ["\"version\"", "\"sessions\"", "\"path\"", "\"size\"", "\"mtime_ns\"", "\"cursor\"", "\"docs\"", "\"title\"", "\"updated_at\"", "\"last_seq\""]
        {
            assert!(raw.contains(key), "missing {key} in {raw}");
        }
        // Corrupt JSON -> empty index (rebuilt on next sync).
        std::fs::write(dir.join(MANIFEST_FILE), b"{not json").unwrap();
        assert_eq!(load_manifest(&dir), Manifest::empty());
        // Wrong version -> empty index.
        std::fs::write(dir.join(MANIFEST_FILE), br#"{"version":999,"sessions":{}}"#).unwrap();
        assert_eq!(load_manifest(&dir), Manifest::empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
