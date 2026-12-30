//! The audit gate: decides whether an artifact may be used right now.
//!
//! [`ensure_audited`] checks the ledger cache (content hash + prompt version +
//! `safe`/`user_override`), then the session's `trusted_once` set, and
//! otherwise runs [`crate::run_audit`], persists the record and allows or
//! blocks. Every block carries a human-readable explanation with evidence
//! (`rule @ file:line` + quote) and the three user choices: 允许本次 /
//! 信任并记录 / 取消.

use crate::ledger::{now_rfc3339, record_key, AuditLedger};
use crate::prompt::PROMPT_VERSION;
use crate::runner::{run_audit, AuditFailure};
use crate::types::{AuditArtifact, AuditError, AuditKind, AuditRecord, Finding, Verdict};
use std::collections::HashSet;
use std::fmt;

/// Max evidence items rendered in [`explain_block`] before summarizing the rest.
const MAX_EVIDENCE_LINES: usize = 10;

/// The three choices always offered when an artifact is blocked.
pub const BLOCK_OPTIONS: [&str; 3] = ["允许本次", "信任并记录", "取消"];

/// The three choices as owned strings (for [`GateDecision::Blocked::options`]).
pub fn block_options() -> Vec<String> {
    BLOCK_OPTIONS.iter().map(|s| s.to_string()).collect()
}

/// Why the gate blocked an artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockReason {
    /// Verdict `malicious` (deterministic high finding or model verdict).
    Malicious,
    /// Verdict `suspicious` (medium findings, unread files, incomplete checklist, or model doubt).
    Suspicious,
    /// The audit could not complete (model unavailable, timeout, bad output).
    AuditFailed(String),
    /// A previously stored non-safe record needs an explicit user override.
    NeedsOverride,
}

impl BlockReason {
    /// Short machine-friendly category.
    pub fn as_str(&self) -> &'static str {
        match self {
            BlockReason::Malicious => "malicious",
            BlockReason::Suspicious => "suspicious",
            BlockReason::AuditFailed(_) => "audit_failed",
            BlockReason::NeedsOverride => "needs_override",
        }
    }
}

impl fmt::Display for BlockReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BlockReason::Malicious => f.write_str("malicious"),
            BlockReason::Suspicious => f.write_str("suspicious"),
            BlockReason::AuditFailed(msg) => write!(f, "audit_failed: {msg}"),
            BlockReason::NeedsOverride => f.write_str("needs_override"),
        }
    }
}

/// Outcome of the audit gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    /// The artifact may be used.
    Allowed {
        /// True when served from the ledger cache; false after a fresh audit or a once-only override.
        from_cache: bool,
        /// The audit record backing the decision.
        record: AuditRecord,
    },
    /// The artifact must not be used until the user picks one of `options`.
    Blocked {
        reason: BlockReason,
        /// Human-readable explanation including evidence and the three options.
        message: String,
        /// The record that was stored (if the audit ran or a cached record exists).
        record: Option<AuditRecord>,
        /// Evidence findings backing the block.
        findings: Vec<Finding>,
        /// Always [`BLOCK_OPTIONS`]: 允许本次 / 信任并记录 / 取消.
        options: Vec<String>,
    },
}

impl GateDecision {
    /// True for [`GateDecision::Allowed`].
    pub fn is_allowed(&self) -> bool {
        matches!(self, GateDecision::Allowed { .. })
    }

    /// The audit record attached to this decision, if any.
    pub fn record(&self) -> Option<&AuditRecord> {
        match self {
            GateDecision::Allowed { record, .. } => Some(record),
            GateDecision::Blocked { record, .. } => record.as_ref(),
        }
    }
}

fn reason_category(reason: &BlockReason) -> String {
    match reason {
        BlockReason::Malicious => "恶意（malicious）：发现高风险问题，可能造成数据泄露或系统破坏".to_string(),
        BlockReason::Suspicious => "可疑（suspicious）：未确认恶意，但存在中风险问题或未能完全检查的内容".to_string(),
        BlockReason::AuditFailed(msg) => format!("审计失败（audit failed）：{msg}"),
        BlockReason::NeedsOverride => "需要用户确认（needs override）：该版本此前的审计未通过，需要显式放行".to_string(),
    }
}

/// Render the explanation shown to the user when an artifact is blocked.
///
/// Includes the reason category, the artifact identity and summary when a
/// record is given, one evidence line per finding (`[severity] rule @
/// file:line — "quote" — reason`, at most 10 shown), the model failure when
/// relevant, and the three options 允许本次 / 信任并记录 / 取消.
pub fn explain_block(reason: &BlockReason, record: Option<&AuditRecord>, findings: &[Finding]) -> String {
    let mut out = String::new();
    out.push_str("审计未通过 — ");
    out.push_str(&reason_category(reason));
    out.push('\n');

    if let Some(rec) = record {
        let source = rec.source.as_deref().unwrap_or("未知来源");
        out.push_str(&format!("对象：{} / {}（来源：{source}）\n", rec.kind.as_str(), rec.id));
        if !rec.summary.trim().is_empty() {
            out.push_str(&format!("摘要：{}\n", rec.summary.trim()));
        }
        if let Some(failed) = &rec.audit_failed {
            if !matches!(reason, BlockReason::AuditFailed(_)) {
                out.push_str(&format!("失败原因：{failed}\n"));
            }
        }
    }

    let evidence: &[Finding] = if findings.is_empty() { record.map(|r| r.findings.as_slice()).unwrap_or(&[]) } else { findings };
    if evidence.is_empty() {
        out.push_str("证据：无具体条目（审计未完成或未返回可定位的问题）\n");
    } else {
        out.push_str(&format!("证据（{} 项）：\n", evidence.len()));
        for f in evidence.iter().take(MAX_EVIDENCE_LINES) {
            let mut line = format!("  - [{}] {} @ {}", f.severity.as_str(), f.rule, f.location());
            if let Some(q) = f.quote.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
                line.push_str(&format!(" — \"{q}\""));
            }
            if !f.reason.trim().is_empty() {
                line.push_str(&format!(" — {}", f.reason.trim()));
            }
            out.push_str(&line);
            out.push('\n');
        }
        if evidence.len() > MAX_EVIDENCE_LINES {
            out.push_str(&format!("  … 其余 {} 项见审计记录\n", evidence.len() - MAX_EVIDENCE_LINES));
        }
    }

    out.push_str("请选择：\n");
    out.push_str("  1. 允许本次 — 仅放行当前版本这一次，不写入信任记录（allow once）\n");
    out.push_str("  2. 信任并记录 — 信任当前内容哈希对应的版本，内容变化后会重新审计（trust and record）\n");
    out.push_str("  3. 取消 — 不安装、不使用此内容（cancel）\n");
    out
}

fn blocked_with(reason: BlockReason, record: AuditRecord) -> GateDecision {
    let findings = record.findings.clone();
    let message = explain_block(&reason, Some(&record), &findings);
    GateDecision::Blocked { reason, message, record: Some(record), findings, options: block_options() }
}

/// Build a gate decision from an existing record without calling a model:
/// `safe` / `user_override` records are allowed from cache; anything else is
/// blocked (`AuditFailed` when the audit failed, `Malicious`,
/// `NeedsOverride` for a stored non-safe verdict).
pub fn decision_from_record(record: &AuditRecord) -> GateDecision {
    if record.user_override || record.verdict == Verdict::Safe {
        return GateDecision::Allowed { from_cache: true, record: record.clone() };
    }
    let reason = match (&record.audit_failed, record.verdict) {
        (Some(msg), _) => BlockReason::AuditFailed(msg.clone()),
        (None, Verdict::Malicious) => BlockReason::Malicious,
        (None, _) => BlockReason::NeedsOverride,
    };
    blocked_with(reason, record.clone())
}

/// Record that the user chose "允许本次" for this exact artifact version, for
/// this session only. Returns the `trusted_once` key (`<kind>:<id>:<sha256>`).
pub fn allow_once(trusted_once: &mut HashSet<String>, kind: AuditKind, id: &str, content_hash: &str) -> String {
    let key = record_key(kind, id, content_hash);
    trusted_once.insert(key.clone());
    key
}

fn synthetic_once_record(artifact: &AuditArtifact, model_name: &str) -> AuditRecord {
    AuditRecord {
        kind: artifact.kind,
        id: artifact.id.clone(),
        source: artifact.source.clone(),
        content_hash: artifact.content_hash.clone(),
        verdict: Verdict::Safe,
        findings: Vec::new(),
        summary: "allowed once by user (not persisted)".to_string(),
        model: model_name.to_string(),
        prompt_version: PROMPT_VERSION,
        audited_at: now_rfc3339(),
        files: artifact.files.len(),
        user_override: false,
        audit_failed: None,
    }
}

/// Gate an artifact before install or use.
///
/// 1. **Cache hit** — a ledger record with the same kind, id, content hash and
///    [`PROMPT_VERSION`] whose verdict is `safe` or `user_override` is returned
///    as `Allowed { from_cache: true }` without calling `llm`.
/// 2. **Once-only override** — if `trusted_once` contains `<kind>:<id>:<sha256>`
///    (added by [`allow_once`]) the artifact is allowed without calling `llm`.
/// 3. **Audit now** — [`run_audit`] runs, its record is upserted into `ledger`
///    and persisted with [`AuditLedger::save`]. `safe` (with no failure) is
///    `Allowed { from_cache: false }`; anything else is `Blocked` with reason
///    `Malicious` / `Suspicious` / `AuditFailed(msg)`, the record, its findings,
///    the evidence-and-options message and the three options.
///
/// An [`AuditError`] is returned only when the ledger cannot be saved; the
/// audit record is still upserted in memory at that point.
pub fn ensure_audited(
    ledger: &mut AuditLedger,
    artifact: &AuditArtifact,
    model_name: &str,
    llm: &mut dyn FnMut(&str, &str) -> Result<String, String>,
    trusted_once: &mut HashSet<String>,
) -> Result<GateDecision, AuditError> {
    let key = record_key(artifact.kind, &artifact.id, &artifact.content_hash);

    // 1. Cache: safe or explicitly trusted record for this exact content hash.
    let cached = ledger.lookup(artifact.kind, &artifact.id, &artifact.content_hash);
    if let Some(record) = &cached {
        if record.user_override || record.verdict == Verdict::Safe {
            return Ok(GateDecision::Allowed { from_cache: true, record: record.clone() });
        }
    }

    // 2. Session-scoped "allow once" for this exact version.
    if trusted_once.contains(&key) {
        return Ok(GateDecision::Allowed { from_cache: false, record: synthetic_once_record(artifact, model_name) });
    }

    // 3. Run the audit, remember the result, allow or block.
    let outcome = run_audit(artifact, model_name, llm);
    let record = outcome.record;
    ledger.upsert(&record);
    ledger.save()?;

    if record.verdict == Verdict::Safe && outcome.audit_failed.is_none() {
        return Ok(GateDecision::Allowed { from_cache: false, record });
    }
    let reason = match (&outcome.audit_failed, record.verdict) {
        (Some(failure), _) => BlockReason::AuditFailed(failure.to_string()),
        (None, Verdict::Malicious) => BlockReason::Malicious,
        (None, Verdict::Suspicious) => BlockReason::Suspicious,
        (None, Verdict::Safe) => BlockReason::NeedsOverride,
    };
    let findings = record.findings.clone();
    let message = explain_block(&reason, Some(&record), &findings);
    Ok(GateDecision::Blocked { reason, message, record: Some(record), findings, options: block_options() })
}

/// Convenience: map an [`AuditFailure`] (e.g. produced while collecting files)
/// to the block reason the gate uses.
pub fn reason_from_failure(failure: &AuditFailure) -> BlockReason {
    BlockReason::AuditFailed(failure.to_string())
}
