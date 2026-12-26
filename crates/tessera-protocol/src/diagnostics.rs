//! Shared diagnostics vocabulary (LSP diagnostics fed back into the kernel and
//! shown in the Problems panel). Kept in `tessera-protocol` so the core, the
//! LSP client and the RPC/desktop layers agree on one shape.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One diagnostic, normalized for events and UI (line is 1-based, column 0-based).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiagnostic {
    /// Workspace-relative path with forward slashes when resolvable, otherwise
    /// the absolute path / URI reported by the language server.
    pub file: String,
    /// 1-based line number (LSP's 0-based line + 1, converted once here).
    pub line: u32,
    /// 0-based column (LSP native, UTF-16 code units).
    #[serde(default)]
    pub character: u32,
    /// `error` | `warning` | `info` | `hint`.
    pub severity: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl FileDiagnostic {
    pub fn is_error(&self) -> bool {
        self.severity == "error"
    }
}

/// Map LSP severity numbers (1=Error, 2=Warning, 3=Info, 4=Hint) to our labels.
pub fn severity_label(lsp_severity: u8) -> &'static str {
    match lsp_severity {
        1 => "error",
        2 => "warning",
        3 => "info",
        _ => "hint",
    }
}

/// Summary counts derived from a diagnostic list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticCounts {
    pub errors: usize,
    pub warnings: usize,
    pub total: usize,
}

pub fn count_diagnostics(list: &[FileDiagnostic]) -> DiagnosticCounts {
    let mut errors = 0;
    let mut warnings = 0;
    for d in list {
        match d.severity.as_str() {
            "error" => errors += 1,
            "warning" => warnings += 1,
            _ => {}
        }
    }
    DiagnosticCounts { errors, warnings, total: list.len() }
}

/// Result of one diagnostics pass over a set of files.
#[derive(Debug, Clone, Default)]
pub struct DiagnosticsReport {
    /// Diagnostics for the requested files, sorted by (file, line, character).
    pub diagnostics: Vec<FileDiagnostic>,
    /// `false` when no language server is usable (missing, crashed, timed out
    /// before producing anything). The caller must degrade, never block on it.
    pub available: bool,
    /// Human-readable explanation: skip reason, timeout, server failure, etc.
    pub note: Option<String>,
    /// Files that were actually sent to the language server.
    pub files: Vec<String>,
}

impl DiagnosticsReport {
    pub fn counts(&self) -> DiagnosticCounts {
        count_diagnostics(&self.diagnostics)
    }

    /// Compact grouping used for prompts / summaries: `file:line:col message`.
    pub fn format_lines(&self, limit: usize) -> Vec<String> {
        self.diagnostics
            .iter()
            .take(limit)
            .map(|d| {
                let sev = if d.is_error() { "error" } else { d.severity.as_str() };
                format!("{}:{}:{}: {sev}: {}", d.file, d.line, d.character, d.message)
            })
            .collect()
    }
}

/// Group diagnostics by file for the Problems panel / event payloads.
pub fn group_by_file(list: &[FileDiagnostic]) -> BTreeMap<String, Vec<FileDiagnostic>> {
    let mut map: BTreeMap<String, Vec<FileDiagnostic>> = BTreeMap::new();
    for d in list {
        map.entry(d.file.clone()).or_default().push(d.clone());
    }
    map
}

/// Source of diagnostics attached to the kernel `Runner`.
#[async_trait]
pub trait DiagnosticsProvider: Send + Sync {
    /// Whether this provider can diagnose `file` (workspace-relative path).
    /// The kernel only asks about files the provider handles, so non-source
    /// files (e.g. office documents) never trigger language-server passes.
    fn handles(&self, _file: &str) -> bool {
        true
    }

    /// Collect (and refresh) diagnostics for the given workspace-relative
    /// files. Implementations must time out and degrade to `available: false`
    /// instead of hanging or failing the turn.
    async fn diagnose(&self, files: &[String]) -> DiagnosticsReport;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(file: &str, line: u32, sev: &str) -> FileDiagnostic {
        FileDiagnostic {
            file: file.into(),
            line,
            character: 0,
            severity: sev.into(),
            message: format!("{sev} at {line}"),
            code: None,
            source: None,
        }
    }

    #[test]
    fn counts_and_labels() {
        let list = vec![d("a.rs", 1, "error"), d("a.rs", 3, "warning"), d("b.rs", 2, "hint")];
        let c = count_diagnostics(&list);
        assert_eq!(c, DiagnosticCounts { errors: 1, warnings: 1, total: 3 });
        assert_eq!(severity_label(1), "error");
        assert_eq!(severity_label(2), "warning");
        assert_eq!(severity_label(3), "info");
        assert_eq!(severity_label(99), "hint");
        let report = DiagnosticsReport {
            diagnostics: list.clone(),
            available: true,
            note: None,
            files: vec!["a.rs".into(), "b.rs".into()],
        };
        let lines = report.format_lines(10);
        assert_eq!(lines[0], "a.rs:1:0: error: error at 1");
        let grouped = group_by_file(&list);
        assert_eq!(grouped["a.rs"].len(), 2);
        assert_eq!(grouped["b.rs"].len(), 1);
    }
}
