//! Persistent audit ledger (`~/.tea/audit_ledger.json` by convention).
//!
//! On disk:
//! ```json
//! {"schema":1,"prompt_version":1,"records":{"<kind>:<id>:<sha256>": AuditRecord}}
//! ```
//! A record is only a cache hit while its content hash, artifact kind/id and
//! [`PROMPT_VERSION`] all match. `user_override` records (created by
//! [`AuditLedger::trust`]) count as trusted until the content hash changes.
//!
//! Writes are atomic: the JSON is written to a temp file in the same directory,
//! flushed with `sync_all`, and renamed over the target while an advisory lock
//! (`<path>.lock`, via `fs2`) serializes concurrent writers.

use crate::types::{AuditError, AuditKind, AuditRecord, Verdict};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Ledger file format version.
pub const LEDGER_SCHEMA: u32 = 1;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Current UTC time as an RFC 3339 string (e.g. `2026-12-29T08:00:00.123456789Z`).
pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// Ledger key / `trusted_once` key: `<kind>:<id>:<sha256>`.
pub fn record_key(kind: AuditKind, id: &str, content_hash: &str) -> String {
    format!("{}:{}:{}", kind.as_str(), id, content_hash)
}

#[derive(Debug, Deserialize)]
struct LedgerFile {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    #[allow(dead_code)]
    prompt_version: u32,
    #[serde(default)]
    records: BTreeMap<String, AuditRecord>,
}

#[derive(Debug, Serialize)]
struct LedgerFileOut<'a> {
    schema: u32,
    prompt_version: u32,
    records: &'a BTreeMap<String, AuditRecord>,
}

/// In-memory view of the audit ledger with atomic persistence.
#[derive(Debug, Clone)]
pub struct AuditLedger {
    path: PathBuf,
    records: BTreeMap<String, AuditRecord>,
}

impl AuditLedger {
    /// Load the ledger at `path`. A missing or corrupt file yields an empty
    /// ledger (never an error); keys are normalised to `<kind>:<id>:<sha256>`.
    pub fn load(path: &Path) -> AuditLedger {
        let mut ledger = AuditLedger { path: path.to_path_buf(), records: BTreeMap::new() };
        let Ok(text) = fs::read_to_string(path) else {
            return ledger;
        };
        let Ok(file) = serde_json::from_str::<LedgerFile>(&text) else {
            return ledger;
        };
        if file.schema != LEDGER_SCHEMA {
            return ledger;
        }
        for (_, rec) in file.records {
            ledger.records.insert(record_key(rec.kind, &rec.id, &rec.content_hash), rec);
        }
        ledger
    }

    /// Path of the ledger file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Number of records.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// True when no record is stored.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Persist the ledger atomically (temp file + `sync_all` + rename under an
    /// advisory lock). Creates parent directories as needed.
    pub fn save(&self) -> Result<(), AuditError> {
        if self.path.as_os_str().is_empty() || self.path.file_name().is_none() {
            return Err(AuditError::Serialize("ledger path is empty".to_string()));
        }
        let parent = self.path.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        fs::create_dir_all(&parent).map_err(|e| AuditError::io(&parent, e))?;

        let file = LedgerFileOut { schema: LEDGER_SCHEMA, prompt_version: crate::PROMPT_VERSION, records: &self.records };
        let body = serde_json::to_string_pretty(&file).map_err(|e| AuditError::Serialize(e.to_string()))?;

        let lock_path = lock_path_for(&self.path);
        let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&lock_path).map_err(|e| AuditError::io(&lock_path, e))?;
        fs2::FileExt::lock_exclusive(&lock).map_err(|e| AuditError::io(&lock_path, e))?;
        let res = self.write_atomic(&body);
        let _ = fs2::FileExt::unlock(&lock);
        drop(lock);
        res
    }

    fn write_atomic(&self, body: &str) -> Result<(), AuditError> {
        let parent = self.path.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        let stem = self.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "ledger".to_string());
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{stem}.{}.{nanos}.{seq}.tmp", std::process::id()));

        let res = (|| -> Result<(), AuditError> {
            let mut f = fs::File::create(&tmp).map_err(|e| AuditError::io(&tmp, e))?;
            f.write_all(body.as_bytes()).map_err(|e| AuditError::io(&tmp, e))?;
            f.sync_all().map_err(|e| AuditError::io(&tmp, e))?;
            drop(f);
            // Windows can transiently refuse the replace (another handle open);
            // retry a few times before giving up.
            let mut last_err = None;
            for attempt in 0..3 {
                match fs::rename(&tmp, &self.path) {
                    Ok(()) => {
                        last_err = None;
                        break;
                    }
                    Err(e) => {
                        last_err = Some(e);
                        if attempt < 2 {
                            std::thread::sleep(std::time::Duration::from_millis(25));
                        }
                    }
                }
            }
            if let Some(e) = last_err {
                return Err(AuditError::io(&self.path, e));
            }
            Ok(())
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res?;
        #[cfg(unix)]
        if let Ok(dir) = fs::File::open(&parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    /// Look up a record for this exact content hash. Misses when the hash is
    /// unknown, the kind/id disagree, or the record was produced by a different
    /// prompt version. Trusted (`user_override`) records are returned like any
    /// other record; the gate treats them as trusted until the hash changes.
    pub fn lookup(&self, kind: AuditKind, id: &str, content_hash: &str) -> Option<AuditRecord> {
        let key = record_key(kind, id, content_hash);
        let rec = self.records.get(&key)?;
        if rec.kind != kind || rec.id != id || rec.content_hash != content_hash {
            return None;
        }
        if rec.prompt_version != crate::PROMPT_VERSION {
            return None;
        }
        Some(rec.clone())
    }

    /// Insert or replace the record for its `(kind, id, content_hash)` key.
    pub fn upsert(&mut self, record: &AuditRecord) {
        self.records.insert(record_key(record.kind, &record.id, &record.content_hash), record.clone());
    }

    /// Remove every record (all hashes) for `(kind, id)`. Returns true when
    /// something was removed.
    pub fn revoke(&mut self, kind: AuditKind, id: &str) -> bool {
        let before = self.records.len();
        self.records.retain(|_, r| !(r.kind == kind && r.id == id));
        self.records.len() != before
    }

    /// All records in deterministic key order.
    pub fn list(&self) -> Vec<AuditRecord> {
        self.records.values().cloned().collect()
    }

    /// Record an explicit user override trusting this exact content hash.
    ///
    /// The stored record has `user_override = true`, verdict `Safe`, summary
    /// `"user trusted this version"`, and the caller-supplied `model`. Prior
    /// findings are preserved as audit history. Call [`AuditLedger::save`] to
    /// persist.
    pub fn trust(&mut self, kind: AuditKind, id: &str, content_hash: &str, model: &str) -> AuditRecord {
        let key = record_key(kind, id, content_hash);
        let mut record = self.records.get(&key).cloned().unwrap_or(AuditRecord {
            kind,
            id: id.to_string(),
            source: None,
            content_hash: content_hash.to_string(),
            verdict: Verdict::Safe,
            findings: Vec::new(),
            summary: String::new(),
            model: String::new(),
            prompt_version: crate::PROMPT_VERSION,
            audited_at: String::new(),
            files: 0,
            user_override: false,
            audit_failed: None,
        });
        record.verdict = Verdict::Safe;
        record.summary = "user trusted this version".to_string();
        record.user_override = true;
        record.model = model.to_string();
        record.prompt_version = crate::PROMPT_VERSION;
        record.audited_at = now_rfc3339();
        record.audit_failed = None;
        self.records.insert(key, record.clone());
        record
    }
}

fn lock_path_for(path: &Path) -> PathBuf {
    let stem = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "ledger".to_string());
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    parent.join(format!("{stem}.lock"))
}
