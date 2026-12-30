//! Audit orchestration: deterministic scan → audit-LLM call (with one parse
//! retry) → verdict merge → [`AuditRecord`].
//!
//! The LLM is injected as a plain closure `FnMut(system_prompt, user_prompt) ->
//! Result<String, String>` so the crate stays free of any provider/tokio
//! dependency and can be unit-tested with mock closures. The integration layer
//! supplies the summarizer-role model (or the main model when no summarizer is
//! configured) and records its name in the ledger.

use crate::ledger::now_rfc3339;
use crate::prompt::{build_user_prompt_with_report, merge_verdicts, parse_audit_output, render_system_prompt, PROMPT_VERSION};
use crate::scan::{has_deterministic_malicious, scan_artifact};
use crate::types::{AuditArtifact, AuditRecord, Finding, Severity, Verdict};
use std::fmt;

/// Why an audit could not complete. Any failure makes the record `suspicious`
/// and carries `audit_failed`; the gate blocks with `BlockReason::AuditFailed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditFailure {
    /// The model call returned an error (network, provider, configuration).
    ModelUnavailable(String),
    /// The model call timed out.
    Timeout(String),
    /// The model replied, but the reply was not valid audit JSON (even after one retry).
    BadOutput(String),
    /// An artifact file could not be read/collected.
    Read(String),
}

impl AuditFailure {
    /// Short category name.
    pub fn kind(&self) -> &'static str {
        match self {
            AuditFailure::ModelUnavailable(_) => "model_unavailable",
            AuditFailure::Timeout(_) => "timeout",
            AuditFailure::BadOutput(_) => "bad_output",
            AuditFailure::Read(_) => "read",
        }
    }

    /// The underlying message.
    pub fn message(&self) -> &str {
        match self {
            AuditFailure::ModelUnavailable(m) | AuditFailure::Timeout(m) | AuditFailure::BadOutput(m) | AuditFailure::Read(m) => m,
        }
    }
}

impl fmt::Display for AuditFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuditFailure::ModelUnavailable(m) => write!(f, "model unavailable: {m}"),
            AuditFailure::Timeout(m) => write!(f, "model timeout: {m}"),
            AuditFailure::BadOutput(m) => write!(f, "bad model output: {m}"),
            AuditFailure::Read(m) => write!(f, "artifact read failed: {m}"),
        }
    }
}

impl std::error::Error for AuditFailure {}

/// Result of [`run_audit`]: the record to store plus the structured failure (if any).
#[derive(Debug, Clone)]
pub struct AuditOutcome {
    pub record: AuditRecord,
    pub audit_failed: Option<AuditFailure>,
}

fn classify_model_error(msg: &str) -> AuditFailure {
    let lower = msg.to_ascii_lowercase();
    let timeout = ["timeout", "timed out", "time out", "deadline exceeded", "deadline has elapsed", "etimedout"].iter().any(|k| lower.contains(k));
    if timeout {
        AuditFailure::Timeout(msg.to_string())
    } else {
        AuditFailure::ModelUnavailable(msg.to_string())
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

fn deterministic_summary(findings: &[Finding], unread: &[String]) -> String {
    for sev in [Severity::High, Severity::Medium, Severity::Low] {
        if let Some(f) = findings.iter().find(|f| f.severity == sev) {
            return format!("确定性扫描发现 {} 项问题，最高风险 {}（{}）位于 {}：{}", findings.len(), f.rule, sev.as_str(), f.location(), f.reason);
        }
    }
    if !unread.is_empty() {
        let names: Vec<&str> = unread.iter().take(3).map(|s| s.as_str()).collect();
        let suffix = if unread.len() > 3 { " 等" } else { "" };
        return format!("有 {} 个文件无法检查：{}{}", unread.len(), names.join("、"), suffix);
    }
    "未发现确定性问题".to_string()
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !value.is_empty() && !list.iter().any(|v| v == value) {
        list.push(value.to_string());
    }
}

#[allow(clippy::too_many_arguments)]
fn make_record(
    artifact: &AuditArtifact,
    model_name: &str,
    verdict: Verdict,
    findings: Vec<Finding>,
    summary: String,
    audit_failed: Option<String>,
) -> AuditRecord {
    AuditRecord {
        kind: artifact.kind,
        id: artifact.id.clone(),
        source: artifact.source.clone(),
        content_hash: artifact.content_hash.clone(),
        verdict,
        findings,
        summary,
        model: model_name.to_string(),
        prompt_version: PROMPT_VERSION,
        audited_at: now_rfc3339(),
        files: artifact.files.len(),
        user_override: false,
        audit_failed,
    }
}

fn failed_outcome(artifact: &AuditArtifact, model_name: &str, det: Vec<Finding>, failure: AuditFailure, summary: String) -> AuditOutcome {
    let record = make_record(artifact, model_name, Verdict::Suspicious, det, summary, Some(failure.to_string()));
    AuditOutcome { record, audit_failed: Some(failure) }
}

/// Audit one artifact version.
///
/// 1. Run the deterministic scan. Any high-severity finding yields `Malicious`
///    immediately, without calling `llm`.
/// 2. Otherwise render system + user prompts and call
///    `llm(system_prompt, user_prompt)`.
///    * `Err(msg)` → `Suspicious` + [`AuditFailure::ModelUnavailable`] (or
///      [`AuditFailure::Timeout`] when the message indicates a timeout).
///    * Unparseable reply → retry once with the parse error appended to the user
///      prompt; a second failure → `Suspicious` + [`AuditFailure::BadOutput`].
///    * Valid reply → merge deterministic findings, parsed output, unread
///      binaries, collector-truncated files and prompt-omitted files.
/// 3. `audited_at` is set to the current RFC 3339 UTC time.
pub fn run_audit(artifact: &AuditArtifact, model_name: &str, llm: &mut dyn FnMut(&str, &str) -> Result<String, String>) -> AuditOutcome {
    let det = scan_artifact(artifact);

    if has_deterministic_malicious(&det) {
        let summary = deterministic_summary(&det, &artifact.unread_binaries);
        let record = make_record(artifact, model_name, Verdict::Malicious, det, summary, None);
        return AuditOutcome { record, audit_failed: None };
    }

    // Feed the deterministic findings to the model as leads and render prompts.
    let mut prepared = artifact.clone();
    prepared.pre_findings = det.clone();
    let system = render_system_prompt(&prepared);
    let (user, omitted_by_prompt) = build_user_prompt_with_report(&prepared);

    // Not-fully-inspected files: unread binaries + collector truncation +
    // prompt-budget truncation/omission + anything the model itself reports.
    let mut not_fully_checked: Vec<String> = artifact.unread_binaries.clone();
    for f in &artifact.files {
        if f.truncated {
            push_unique(&mut not_fully_checked, &f.rel_path);
        }
    }
    for rel in &omitted_by_prompt {
        push_unique(&mut not_fully_checked, rel);
    }

    let mut last_parse_error: Option<String> = None;
    for attempt in 0..2 {
        let prompt = match &last_parse_error {
            None => user.clone(),
            Some(err) => format!(
                "{user}\n\n[INVALID PREVIOUS REPLY] Your previous reply could not be parsed: {err}. Reply again with ONLY one valid JSON object matching the schema; no markdown fences and no extra text."
            ),
        };
        let raw = match llm(&system, &prompt) {
            Ok(raw) => raw,
            Err(msg) => {
                let failure = classify_model_error(&msg);
                let summary = match &failure {
                    AuditFailure::Timeout(_) => format!("审计模型超时：{msg}"),
                    _ => format!("审计模型不可用：{msg}"),
                };
                return failed_outcome(artifact, model_name, det, failure, truncate(&summary, 200));
            }
        };
        match parse_audit_output(&raw) {
            Ok(parsed) => {
                let mut unread = not_fully_checked.clone();
                for u in &parsed.unread_binaries {
                    push_unique(&mut unread, u);
                }
                let (verdict, findings, summary) = merge_verdicts(&det, Some(&parsed), &unread);
                let record = make_record(artifact, model_name, verdict, findings, summary, None);
                return AuditOutcome { record, audit_failed: None };
            }
            Err(err) if attempt == 0 => {
                last_parse_error = Some(truncate(&err, 300));
            }
            Err(err) => {
                let failure = AuditFailure::BadOutput(err.clone());
                let summary = truncate(&format!("审计模型输出无法解析：{err}"), 200);
                return failed_outcome(artifact, model_name, det, failure, summary);
            }
        }
    }
    // The loop always returns on the second iteration; this is a defensive fallback.
    let failure = AuditFailure::BadOutput(last_parse_error.unwrap_or_else(|| "no output".to_string()));
    let summary = "审计模型输出无法解析".to_string();
    failed_outcome(artifact, model_name, det, failure, summary)
}
