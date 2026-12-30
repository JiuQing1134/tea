//! Poison-detection audit gate for third-party skills, plugins and MCP server
//! definitions (Tea §2.8).
//!
//! An artifact is audited **once on install, once on first use, and again
//! after any content change** (the content hash covers every file in the
//! artifact). A `safe` audit — or an explicit user override for this exact
//! content hash — lets the artifact be used without asking again.
//!
//! Pipeline:
//!
//! 1. **Collect** — [`collect_dir`] walks a skill/plugin directory (or
//!    [`collect_mcp`] renders an MCP config entry) into an [`AuditArtifact`]
//!    with a deterministic SHA-256 content hash over all files.
//! 2. **Deterministic pre-scan** — [`scan_artifact`] applies rules A1–H3 line by
//!    line. Any high-severity hit makes the artifact `Malicious` immediately,
//!    without spending an audit-model call ([`has_deterministic_malicious`]).
//! 3. **Audit model** — [`run_audit`] prompts the summarizer-role model (or the
//!    main model when none is configured) with the checklist-driven
//!    [`audit_system_prompt`] and the line-numbered artifact files from
//!    [`build_user_prompt`], parses its strict JSON reply
//!    ([`parse_audit_output`], one retry on bad output) and merges everything
//!    into a verdict ([`merge_verdicts`]).
//! 4. **Ledger & gate** — [`AuditLedger`] persists records keyed by
//!    `<kind>:<id>:<sha256>` and prompt version; [`ensure_audited`] allows cache
//!    hits, honors session-scoped [`allow_once`] and persistent
//!    [`AuditLedger::trust`], and otherwise audits on the spot.
//!
//! Failures never fail open: any audit error (model unavailable, timeout, bad
//! output, unreadable files) yields a `suspicious` verdict with
//! `audit_failed` set and a blocked gate decision that explains **why** and
//! offers the user three choices — 允许本次 / 信任并记录 / 取消.
//!
//! The audit prompt template and the audit skill live in the opt-in plugin
//! directory at the repository root (`plugins/tea-audit/prompts/audit_system.md`
//! and `plugins/tea-audit/skills/audit/SKILL.md`, [`audit_skill_md`]); `build.rs`
//! embeds XOR-obfuscated copies so Tea binaries carry no literal attack-command
//! strings. The gates only run while that plugin is installed and enabled.
//! Bump [`PROMPT_VERSION`] whenever either source changes materially — cached
//! records with an older prompt version are ignored and re-audited.

pub mod collect;
pub mod gate;
pub mod ledger;
pub mod prompt;
pub mod runner;
pub mod scan;
pub mod types;

pub use collect::{collect_dir, collect_mcp, McpAuditInput, DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_TOTAL_CHARS, MAX_FILE_CHARS};
pub use gate::{allow_once, block_options, decision_from_record, ensure_audited, explain_block, reason_from_failure, BlockReason, GateDecision, BLOCK_OPTIONS};
pub use ledger::{now_rfc3339, record_key, AuditLedger, LEDGER_SCHEMA};
pub use prompt::{
    audit_skill_md, audit_system_prompt, build_user_prompt, merge_verdicts, parse_audit_output, render_system_prompt, ParsedAudit, CHECKLIST_LETTERS,
    MAX_PROMPT_CONTENT_CHARS, PROMPT_VERSION,
};
pub use runner::{run_audit, AuditFailure, AuditOutcome};
pub use scan::{has_deterministic_malicious, scan_artifact, MAX_QUOTE_CHARS};
pub use types::{AuditArtifact, AuditError, AuditFile, AuditKind, AuditRecord, Finding, Severity, Verdict};
