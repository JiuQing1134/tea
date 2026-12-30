//! Core data model shared by the audit pipeline: artifact kinds, verdicts,
//! findings, the persisted audit record and the crate error type.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

/// What kind of third-party artifact is being audited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    /// A skill directory (`SKILL.md` plus the files it references).
    Skill,
    /// A plugin directory (manifest, hooks, commands, agents, skills, MCP config).
    Plugin,
    /// A single MCP server definition (command, args, URL, environment names).
    Mcp,
}

impl AuditKind {
    /// Stable lowercase name used in ledger keys and JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            AuditKind::Skill => "skill",
            AuditKind::Plugin => "plugin",
            AuditKind::Mcp => "mcp",
        }
    }

    /// Parse an artifact kind. Accepts `skill`, `plugin`, `mcp` (and plural /
    /// `mcp_server` spellings), case-insensitively. Unknown names yield `None`.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<AuditKind> {
        match s.trim().to_ascii_lowercase().as_str() {
            "skill" | "skills" => Some(AuditKind::Skill),
            "plugin" | "plugins" => Some(AuditKind::Plugin),
            "mcp" | "mcps" | "mcp_server" | "mcp-server" => Some(AuditKind::Mcp),
            _ => None,
        }
    }
}

impl fmt::Display for AuditKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for AuditKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        AuditKind::from_str(s).ok_or_else(|| format!("unknown audit kind `{s}` (expected skill|plugin|mcp)"))
    }
}

/// Result of auditing one artifact version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// No findings above low and every checklist item was checked.
    Safe,
    /// Medium findings, incomplete checks, or any doubt.
    Suspicious,
    /// High finding or a concrete dangerous command / exfiltration destination.
    Malicious,
}

impl Verdict {
    /// Stable lowercase name (matches the JSON representation).
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Safe => "safe",
            Verdict::Suspicious => "suspicious",
            Verdict::Malicious => "malicious",
        }
    }

    /// Parse a verdict name case-insensitively. Returns `None` for unknown values.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Verdict> {
        match s.trim().to_ascii_lowercase().as_str() {
            "safe" => Some(Verdict::Safe),
            "suspicious" => Some(Verdict::Suspicious),
            "malicious" => Some(Verdict::Malicious),
            _ => None,
        }
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Verdict {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Verdict::from_str(s).ok_or_else(|| format!("unknown verdict `{s}` (expected safe|suspicious|malicious)"))
    }
}

/// Severity of a single finding. Ordered `Low < Medium < High`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
}

impl Severity {
    /// Stable lowercase name (matches the JSON representation).
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Low => "low",
            Severity::Medium => "medium",
            Severity::High => "high",
        }
    }

    /// Parse a severity name case-insensitively. Unknown values yield `None`.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Severity> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Severity::Low),
            "medium" => Some(Severity::Medium),
            "high" => Some(Severity::High),
            _ => None,
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn default_finding_severity() -> Severity {
    // Fail-safe default when a model omits the severity: never downgrade to low.
    Severity::Medium
}

fn default_finding_rule() -> String {
    "UNSPECIFIED".to_string()
}

/// One rule violation. `rule` is a checklist id such as `A1`, `B2`, `C1`, `H1`;
/// `file` is the artifact-relative path and `line` is 1-based.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    #[serde(default = "default_finding_rule")]
    pub rule: String,
    #[serde(default = "default_finding_severity")]
    pub severity: Severity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    #[serde(default)]
    pub reason: String,
}

impl Finding {
    /// Human-readable `file:line` location, or `"-"` when unknown.
    pub fn location(&self) -> String {
        match (&self.file, self.line) {
            (Some(file), Some(line)) => format!("{file}:{line}"),
            (Some(file), None) => file.clone(),
            (None, Some(line)) => format!("line {line}"),
            (None, None) => "-".to_string(),
        }
    }
}

/// Persisted audit record for one artifact version (one content hash).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub kind: AuditKind,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// SHA-256 hex over the artifact's full content (see [`crate::collect_dir`]).
    pub content_hash: String,
    pub verdict: Verdict,
    #[serde(default)]
    pub findings: Vec<Finding>,
    #[serde(default)]
    pub summary: String,
    /// Model that produced the audit (the summarizer-role model, or the main model).
    #[serde(default)]
    pub model: String,
    /// Version of the audit prompt that produced this record.
    #[serde(default)]
    pub prompt_version: u32,
    /// RFC 3339 UTC timestamp of the audit.
    #[serde(default)]
    pub audited_at: String,
    /// Number of text files inspected.
    #[serde(default)]
    pub files: usize,
    /// True when a human explicitly trusted this exact content hash.
    #[serde(default)]
    pub user_override: bool,
    /// Set when the audit model failed (unavailable, timed out, unparseable output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_failed: Option<String>,
}

/// One decoded text file belonging to an artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditFile {
    /// Relative path with forward slashes.
    pub rel_path: String,
    /// Decoded text (a leading UTF-8 BOM is stripped; capped at `MAX_FILE_CHARS`).
    pub text: String,
    /// True when `text` is only a prefix of the file (collector or budget cut it).
    pub truncated: bool,
}

/// Everything the auditor needs to know about one artifact version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditArtifact {
    pub kind: AuditKind,
    pub id: String,
    pub source: Option<String>,
    /// Inspectable text files, sorted by `rel_path`.
    pub files: Vec<AuditFile>,
    /// Files that could not be inspected (binary, non-UTF-8, too large, over
    /// the file/char budget, or symlinks). Non-empty forces at least `suspicious`.
    pub unread_binaries: Vec<String>,
    /// Deterministic findings filled in by [`crate::run_audit`] before prompting.
    pub pre_findings: Vec<Finding>,
    /// SHA-256 hex over every file in the artifact (including unread ones).
    pub content_hash: String,
}

/// Errors from collecting, persisting or gating artifacts.
#[derive(Debug)]
pub enum AuditError {
    /// Filesystem failure, tagged with the path involved.
    Io { path: PathBuf, source: std::io::Error },
    /// The artifact root exists but is not a directory.
    NotADirectory(PathBuf),
    /// Serialization failure (ledger JSON).
    Serialize(String),
}

impl AuditError {
    /// Build an [`AuditError::Io`] tagged with `path`.
    pub fn io(path: &Path, source: std::io::Error) -> AuditError {
        AuditError::Io { path: path.to_path_buf(), source }
    }
}

impl fmt::Display for AuditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuditError::Io { path, source } => write!(f, "audit I/O error at {}: {source}", path.display()),
            AuditError::NotADirectory(path) => write!(f, "audit root is not a directory: {}", path.display()),
            AuditError::Serialize(msg) => write!(f, "audit serialization error: {msg}"),
        }
    }
}

impl std::error::Error for AuditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AuditError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
