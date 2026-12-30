//! Agent-files ledger (`.tea/agent-files.jsonl`) and cleanup helpers.
//!
//! Every file the agent creates through a tool (or `fix`-mode relocation) is
//! recorded with its SHA-256, so the desktop and `te layout clean` can tell
//! agent-created files from the user's own files and remove only files whose
//! content is still exactly what the agent wrote.

use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// One line of `.tea/agent-files.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LedgerEntry {
    /// Workspace-relative path with forward slashes.
    pub path: String,
    /// `created` | `removed`
    pub action: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub call_id: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub at_ms: u64,
    /// `source` | `test` | `doc` | `script` | `config` | `data` | `asset` | `other`
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

pub fn ledger_path(root: &Path) -> PathBuf {
    root.join(".tea").join("agent-files.jsonl")
}

/// Append one entry (creating `.tea/` if needed). Best-effort durable append.
pub fn append_entry(root: &Path, entry: &LedgerEntry) -> std::io::Result<()> {
    let path = ledger_path(root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(f, "{line}")?;
    f.flush()
}

/// Read all ledger entries (missing / malformed lines are skipped).
pub fn read_ledger(root: &Path) -> Vec<LedgerEntry> {
    let Ok(raw) = std::fs::read_to_string(ledger_path(root)) else {
        return Vec::new();
    };
    raw.lines().filter_map(|l| serde_json::from_str::<LedgerEntry>(l).ok()).collect()
}

/// Resolve a ledger/scratch path strictly under `root`: rejects absolute
/// paths, Windows drive prefixes, NTFS stream syntax and `.`/`..` traversal so
/// a committed ledger line or config value can never address a file outside
/// the workspace.
fn contained_rel(root: &Path, rel: &str) -> Option<PathBuf> {
    let cleaned = crate::rules::normalize_rel(rel);
    if cleaned.is_empty() || cleaned.starts_with('/') {
        return None;
    }
    let mut out = root.to_path_buf();
    for seg in cleaned.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(':') || seg.contains('\0') || seg.ends_with('.') || seg.ends_with(' ') {
            return None;
        }
        out.push(seg);
    }
    Some(out)
}

/// Files the agent created that still exist on disk (latest ledger action per
/// path is `created`). Entries whose path escapes the workspace are ignored.
pub fn agent_created_files(root: &Path) -> Vec<LedgerEntry> {
    let mut latest: BTreeMap<String, LedgerEntry> = BTreeMap::new();
    for e in read_ledger(root) {
        latest.insert(e.path.clone(), e);
    }
    latest
        .into_values()
        .filter(|e| e.action == "created" && contained_rel(root, &e.path).map(|p| p.is_file()).unwrap_or(false))
        .collect()
}

/// SHA-256 hex digest of a file, or `None` when it cannot be read.
pub fn sha256_file(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let mut h = sha2::Sha256::new();
    h.update(&bytes);
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanOutcome {
    pub dry_run: bool,
    /// Paths that were (or would be) removed.
    pub removed: Vec<String>,
    /// Paths inspected but kept (reason).
    pub skipped: Vec<String>,
}

/// Remove every file under the scratch directory (e.g. `.tea/scratch`) and the
/// directory itself. `apply = false` only lists what would be removed.
pub fn clean_scratch(root: &Path, scratch_rel: &str, apply: bool) -> CleanOutcome {
    let Some(dir) = contained_rel(root, scratch_rel) else {
        return CleanOutcome {
            dry_run: !apply,
            removed: Vec::new(),
            skipped: vec![format!("{scratch_rel}: not a safe workspace-relative directory (refusing to clean)")],
        };
    };
    let mut out = CleanOutcome { dry_run: !apply, ..Default::default() };
    let mut stack = vec![dir.clone()];
    let mut files: Vec<PathBuf> = Vec::new();
    while let Some(cur) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&cur) else { continue };
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                files.push(p);
            }
        }
    }
    files.sort();
    for f in files {
        let rel = f.strip_prefix(root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| f.display().to_string());
        if apply {
            match std::fs::remove_file(&f) {
                Ok(()) => out.removed.push(rel),
                Err(e) => out.skipped.push(format!("{rel}: {e}")),
            }
        } else {
            out.removed.push(rel);
        }
    }
    if apply {
        let _ = std::fs::remove_dir_all(&dir);
    }
    out
}

/// Remove agent-created files whose content still matches the SHA-256 recorded
/// at creation (`apply = false` only plans). Files the user edited, or entries
/// without a hash, are skipped.
pub fn clean_agent_files(root: &Path, apply: bool) -> CleanOutcome {
    let mut out = CleanOutcome { dry_run: !apply, ..Default::default() };
    let mut latest: BTreeMap<String, LedgerEntry> = BTreeMap::new();
    for e in read_ledger(root) {
        latest.insert(e.path.clone(), e);
    }
    for e in latest.into_values().filter(|e| e.action == "created") {
        let Some(full) = contained_rel(root, &e.path) else {
            out.skipped.push(format!("{}: path escapes the workspace (not removed)", e.path));
            continue;
        };
        if !full.is_file() {
            continue;
        }
        let recorded = e.sha256.as_deref().unwrap_or("");
        let current = sha256_file(&full);
        if recorded.is_empty() {
            out.skipped.push(format!("{}: no recorded hash (not removed)", e.path));
            continue;
        }
        if current.as_deref() != Some(recorded) {
            out.skipped.push(format!("{}: modified since the agent wrote it (not removed)", e.path));
            continue;
        }
        if apply {
            match std::fs::remove_file(&full) {
                Ok(()) => {
                    out.removed.push(e.path.clone());
                    let _ = append_entry(
                        root,
                        &LedgerEntry {
                            path: e.path.clone(),
                            action: "removed".into(),
                            tool: "layout_clean".into(),
                            call_id: String::new(),
                            session_id: String::new(),
                            at_ms: now_ms(),
                            kind: e.kind.clone(),
                            sha256: e.sha256.clone(),
                        },
                    );
                }
                Err(err) => out.skipped.push(format!("{}: {err}", e.path)),
            }
        } else {
            out.removed.push(e.path.clone());
        }
    }
    out
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_layout_ledger_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ledger_tracks_creation_modification_and_removal() {
        let d = tmp("track");
        std::fs::create_dir_all(d.join("src")).unwrap();
        let f = d.join("src/parser.rs");
        std::fs::write(&f, "fn main() {}\n").unwrap();
        let hash = sha256_file(&f).unwrap();
        append_entry(
            &d,
            &LedgerEntry {
                path: "src/parser.rs".into(),
                action: "created".into(),
                tool: "write".into(),
                call_id: "c1".into(),
                session_id: "s1".into(),
                at_ms: 1,
                kind: "source".into(),
                sha256: Some(hash),
            },
        )
        .unwrap();
        let created = agent_created_files(&d);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].path, "src/parser.rs");
        // Dry-run clean plans the deletion but keeps the file.
        let plan = clean_agent_files(&d, false);
        assert!(plan.dry_run);
        assert_eq!(plan.removed, vec!["src/parser.rs".to_string()]);
        assert!(f.is_file());
        // Modify the file: clean refuses.
        std::fs::write(&f, "// user edit\n").unwrap();
        let out = clean_agent_files(&d, true);
        assert!(out.removed.is_empty(), "{out:?}");
        assert!(out.skipped.iter().any(|s| s.contains("modified")), "{out:?}");
        assert!(f.is_file());
        // Restore original content: clean removes and records the removal.
        std::fs::write(&f, "fn main() {}\n").unwrap();
        let out = clean_agent_files(&d, true);
        assert_eq!(out.removed, vec!["src/parser.rs".to_string()]);
        assert!(!f.exists());
        assert!(agent_created_files(&d).is_empty());
        let last = read_ledger(&d).pop().unwrap();
        assert_eq!(last.action, "removed");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn scratch_clean_removes_files_and_dir() {
        let d = tmp("scratch");
        std::fs::create_dir_all(d.join(".tea/scratch/sub")).unwrap();
        std::fs::write(d.join(".tea/scratch/a.txt"), "a").unwrap();
        std::fs::write(d.join(".tea/scratch/sub/b.txt"), "b").unwrap();
        let dry = clean_scratch(&d, ".tea/scratch", false);
        assert_eq!(dry.removed.len(), 2);
        assert!(d.join(".tea/scratch/sub/b.txt").is_file());
        let real = clean_scratch(&d, ".tea/scratch", true);
        assert_eq!(real.removed.len(), 2);
        assert!(!d.join(".tea/scratch").exists());
        let again = clean_scratch(&d, ".tea/scratch", true);
        assert!(again.removed.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
