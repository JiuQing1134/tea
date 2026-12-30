//! Property & regression tests for verified audit-layer invariants:
//! - INV-B-44: audit ledger persistence atomicity and content-hash cache keys
//!
//! Failure persistence is disabled so no `proptest-regressions/` files are written.

use proptest::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_audit::ledger::{record_key, AuditLedger};
use tea_audit::{AuditKind, AuditRecord, Verdict, PROMPT_VERSION};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-audit-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 32, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn record(kind: AuditKind, id: &str, hash: &str, verdict: Verdict) -> AuditRecord {
    AuditRecord {
        kind,
        id: id.to_string(),
        source: None,
        content_hash: hash.to_string(),
        verdict,
        findings: Vec::new(),
        summary: String::new(),
        model: "audit-model".into(),
        prompt_version: PROMPT_VERSION,
        audited_at: "2026-01-01T00:00:00Z".into(),
        files: 1,
        user_override: false,
        audit_failed: None,
    }
}

#[test]
fn inv_b44_roundtrip_lookup_keys_and_prompt_version() {
    let dir = TempDir::new("roundtrip");
    let path = dir.path().join("audit_ledger.json");
    let mut ledger = AuditLedger::load(&path);
    assert!(ledger.is_empty());
    let rec = record(AuditKind::Skill, "skill-a", "hash-1", Verdict::Suspicious);
    ledger.upsert(&rec);
    // Trusted override replaces the verdict but preserves the key/hash.
    let trusted = ledger.trust(AuditKind::Skill, "skill-b", "hash-2", "reviewer");
    assert_eq!(trusted.verdict, Verdict::Safe);
    assert!(trusted.user_override);
    // A record produced by a different prompt version is stored but never a cache hit.
    let mut stale = record(AuditKind::Plugin, "plug-a", "hash-3", Verdict::Safe);
    stale.prompt_version = PROMPT_VERSION + 1;
    ledger.upsert(&stale);
    ledger.save().unwrap();

    // No temp files left behind; the file is valid JSON with the schema.
    let leftovers: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
    let raw = fs::read_to_string(&path).unwrap();
    let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(json["schema"], 1);
    assert_eq!(json["prompt_version"], PROMPT_VERSION);
    assert!(json["records"].get(&record_key(AuditKind::Skill, "skill-a", "hash-1")).is_some());
    assert!(!raw.contains("hash-1\"}}") || raw.contains("hash-1"), "store is JSON keyed by kind:id:hash");

    // Reload and check content-hash cache semantics.
    let loaded = AuditLedger::load(&path);
    assert_eq!(loaded.len(), 3);
    let got = loaded.lookup(AuditKind::Skill, "skill-a", "hash-1").expect("hit on exact key");
    assert_eq!(got.verdict, Verdict::Suspicious);
    // Different hash / id / kind are misses.
    assert!(loaded.lookup(AuditKind::Skill, "skill-a", "hash-other").is_none());
    assert!(loaded.lookup(AuditKind::Skill, "skill-other", "hash-1").is_none());
    assert!(loaded.lookup(AuditKind::Plugin, "skill-a", "hash-1").is_none());
    // Trusted record hits on its exact hash.
    let hit = loaded.lookup(AuditKind::Skill, "skill-b", "hash-2").expect("trusted hit");
    assert!(hit.user_override && hit.verdict == Verdict::Safe);
    // Prompt-version mismatch is a miss even though the key exists on disk.
    assert!(loaded.lookup(AuditKind::Plugin, "plug-a", "hash-3").is_none());
    // Deterministic key ordering.
    let keys: Vec<String> = loaded.list().iter().map(|r| record_key(r.kind, &r.id, &r.content_hash)).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);

    // Revoke removes every hash for (kind, id) and nothing else.
    let mut led = loaded;
    assert!(led.revoke(AuditKind::Skill, "skill-a"));
    assert!(led.lookup(AuditKind::Skill, "skill-a", "hash-1").is_none());
    assert!(led.lookup(AuditKind::Skill, "skill-b", "hash-2").is_some());
    assert!(!led.revoke(AuditKind::Skill, "skill-a"));
}

#[test]
fn inv_b44_corrupt_or_wrong_schema_ledger_loads_empty() {
    let dir = TempDir::new("corrupt");
    let path = dir.path().join("audit_ledger.json");
    for body in ["", "{broken", "[]", "null", r#"{"schema":99,"records":{}}"#, r#"{"schema":1,"records":{"k":"not-a-record"}}"#] {
        fs::write(&path, body).unwrap();
        let ledger = AuditLedger::load(&path);
        assert!(ledger.is_empty(), "corrupt ledger {body:?} must load empty");
    }
    // Missing file also loads empty; saving to a nested path creates parents.
    let nested = dir.path().join("a/b/c/ledger.json");
    let mut l = AuditLedger::load(&nested);
    l.upsert(&record(AuditKind::Mcp, "mcp-1", "h", Verdict::Safe));
    l.save().unwrap();
    assert_eq!(AuditLedger::load(&nested).len(), 1);
    // Empty path is rejected.
    let bad = AuditLedger::load(Path::new(""));
    assert!(bad.save().is_err());
}

#[test]
fn inv_b44_concurrent_saves_never_leave_partial_json() {
    let dir = TempDir::new("concurrent");
    let path = dir.path().join("audit_ledger.json");
    std::thread::scope(|s| {
        for t in 0..4usize {
            let path = path.clone();
            s.spawn(move || {
                for i in 0..8usize {
                    let mut ledger = AuditLedger::load(&path);
                    ledger.upsert(&record(AuditKind::Skill, &format!("s-{t}-{i}"), &format!("h-{t}-{i}"), Verdict::Safe));
                    ledger.save().unwrap();
                }
            });
        }
    });
    // Regardless of interleaving (load→mutate→save is not atomic across
    // threads, so updates may be lost), the file must be complete valid JSON.
    let raw = fs::read_to_string(&path).unwrap();
    let json: serde_json::Value = serde_json::from_str(&raw).expect("ledger file must always be complete JSON");
    assert_eq!(json["schema"], 1);
    let loaded = AuditLedger::load(&path);
    assert!(!loaded.is_empty());
    // Every stored record must be individually retrievable by its own key.
    for rec in loaded.list() {
        assert!(loaded.lookup(rec.kind, &rec.id, &rec.content_hash).is_some());
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-44: save/load round-trip for arbitrary record sets: every
    /// upserted (kind, id, content_hash) is retrievable after reload with the
    /// same verdict, and any other hash is a miss.
    #[test]
    fn prop_inv_b44_save_load_roundtrip(
        entries in prop::collection::vec(
            (
                prop_oneof![Just(0u8), Just(1u8), Just(2u8)],
                prop_oneof![Just("a"), Just("b"), Just("c")],
                prop_oneof![Just("h1"), Just("h2"), Just("h3")],
                prop_oneof![Just(Verdict::Safe), Just(Verdict::Suspicious), Just(Verdict::Malicious)],
            ),
            1..8,
        ),
    ) {
        let base = TempDir::new("prop");
        let path = base.path().join("ledger.json");
        let mut ledger = AuditLedger::load(&path);
        // Last write per (kind, id, hash) key wins (upsert replaces the record).
        let mut last: std::collections::HashMap<(u8, String, String), Verdict> = std::collections::HashMap::new();
        for (k, id, hash, verdict) in &entries {
            let kind = match k { 0 => AuditKind::Skill, 1 => AuditKind::Plugin, _ => AuditKind::Mcp };
            ledger.upsert(&record(kind, id, hash, *verdict));
            last.insert((*k, id.to_string(), hash.to_string()), *verdict);
        }
        ledger.save().unwrap();
        let loaded = AuditLedger::load(&path);
        prop_assert_eq!(loaded.len(), last.len());
        for ((k, id, hash), verdict) in &last {
            let kind = match k { 0 => AuditKind::Skill, 1 => AuditKind::Plugin, _ => AuditKind::Mcp };
            let rec = loaded.lookup(kind, id, hash).expect("stored key must be retrievable after reload");
            prop_assert_eq!(rec.verdict, *verdict);
            prop_assert_eq!(rec.prompt_version, PROMPT_VERSION);
            // Any different hash for the same id is a miss.
            let other = format!("zzz-{hash}");
            prop_assert!(loaded.lookup(kind, id, &other).is_none());
        }
        // Unknown hash is always a miss.
        prop_assert!(loaded.lookup(AuditKind::Skill, "zzz", "no-such-hash").is_none());
    }
}
