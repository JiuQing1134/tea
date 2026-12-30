//! Workspace audit for `te layout check`: reports files/directories that do
//! not follow the convention (read-only; nothing is moved or deleted).

use crate::check::audit_path;
use crate::rules::{normalize_rel, LayoutRules};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditFinding {
    pub path: String,
    /// `root-file` | `root-dir` | `naming` | `junk` | `scratch`
    pub rule: String,
    pub message: String,
    pub suggestion: Option<String>,
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".tea",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    ".nuxt",
    ".cache",
    ".turbo",
    "coverage",
    ".idea",
    ".vscode",
];

const MAX_FILES: usize = 20_000;
const MAX_FINDINGS: usize = 200;

/// Audit the workspace tree against `rules` (read-only). Legitimate legacy
/// files are reported where the convention would complain if they were new.
pub fn audit_workspace(rules: &LayoutRules) -> Vec<AuditFinding> {
    let mut findings: Vec<AuditFinding> = Vec::new();
    let mut seen_root_dir: BTreeSet<String> = BTreeSet::new();
    let mut files_seen = 0usize;
    walk(rules, &rules.root, "", 0, &mut files_seen, &mut seen_root_dir, &mut findings);
    findings
}

fn push_finding(findings: &mut Vec<AuditFinding>, f: AuditFinding) {
    if findings.len() < MAX_FINDINGS {
        findings.push(f);
    }
}

fn walk(
    rules: &LayoutRules,
    dir: &std::path::Path,
    rel_dir: &str,
    depth: usize,
    files_seen: &mut usize,
    seen_root_dir: &mut BTreeSet<String>,
    findings: &mut Vec<AuditFinding>,
) {
    if depth > 12 || *files_seen >= MAX_FILES || findings.len() >= MAX_FINDINGS {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(String, bool)> = rd
        .filter_map(|e| e.ok())
        .map(|e| (e.file_name().to_string_lossy().to_string(), e.path().is_dir()))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, is_dir) in entries {
        let rel = if rel_dir.is_empty() { name.clone() } else { format!("{rel_dir}/{name}") };
        if is_dir {
            if SKIP_DIRS.contains(&name.as_str()) || name.starts_with('.') {
                continue;
            }
            if rules.ignore_match(&format!("{rel}/x")) {
                continue;
            }
            // Non-canonical top-level directory: report once and keep walking for naming issues.
            if depth == 0 && !rules.declared_root_dirs.contains(&name) && !rules.existing_root_dirs.contains(&name) {
                // fall through: files inside will produce a root-dir finding keyed by this dir.
            }
            walk(rules, &dir.join(&name), &rel, depth + 1, files_seen, seen_root_dir, findings);
        } else {
            if *files_seen >= MAX_FILES {
                return;
            }
            *files_seen += 1;
            if rules.ignore_match(&rel) || rules.in_scratch(&rel) {
                continue;
            }
            let Some(v) = audit_path(rules, &rel) else { continue };
            if v.rule == "root-dir" {
                let top = normalize_rel(&rel).split('/').next().unwrap_or("").to_string();
                if !seen_root_dir.insert(top.clone()) {
                    continue;
                }
                push_finding(
                    findings,
                    AuditFinding {
                        path: format!("{top}/"),
                        rule: "root-dir".into(),
                        message: v.message,
                        suggestion: None,
                    },
                );
            } else {
                push_finding(findings, AuditFinding { path: v.path, rule: v.rule, message: v.message, suggestion: v.suggestion });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::LayoutRules;
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_layout_audit_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn audit_reports_root_files_junk_names_and_stray_dirs_but_skips_canonical() {
        let d = tmp("rust");
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/parser.rs"), "").unwrap();
        std::fs::write(d.join("src/JsonParser.rs"), "").unwrap();
        std::fs::write(d.join("utils.py"), "").unwrap();
        std::fs::write(d.join("untitled.txt"), "").unwrap();
        std::fs::create_dir_all(d.join("misc")).unwrap();
        std::fs::write(d.join("misc/notes.md"), "").unwrap();
        std::fs::create_dir_all(d.join("docs")).unwrap();
        std::fs::write(d.join("docs/guide.md"), "").unwrap();
        let r = LayoutRules::build(&d, None, None, None, false);
        let findings = audit_workspace(&r);
        let paths: Vec<&str> = findings.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"utils.py"), "{findings:?}");
        assert!(paths.contains(&"untitled.txt"), "{findings:?}");
        assert!(paths.contains(&"src/JsonParser.rs"), "{findings:?}");
        assert!(paths.contains(&"misc/"), "stray top-level dir reported once: {findings:?}");
        assert!(!paths.contains(&"src/parser.rs"), "{findings:?}");
        assert!(!paths.contains(&"docs/guide.md"), "{findings:?}");
        assert!(!paths.contains(&"Cargo.toml"), "{findings:?}");
        assert_eq!(findings.iter().filter(|f| f.path == "misc/").count(), 1);
        let utils = findings.iter().find(|f| f.path == "utils.py").unwrap();
        assert_eq!(utils.suggestion.as_deref(), Some("src/utils.py"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn audit_skips_build_dirs_and_respects_ignore() {
        let d = tmp("skip");
        std::fs::write(d.join("package.json"), "{}").unwrap();
        std::fs::create_dir_all(d.join("node_modules/pkg")).unwrap();
        std::fs::write(d.join("node_modules/pkg/index.js"), "BadName").unwrap();
        std::fs::create_dir_all(d.join("vendor")).unwrap();
        std::fs::write(d.join("vendor/Odd Name.c"), "").unwrap();
        let file = crate::rules::LayoutFile { ignore: crate::rules::LayoutIgnoreFile { paths: vec!["vendor/**".into()] }, ..Default::default() };
        let r = LayoutRules::build(&d, Some(file), None, None, false);
        let findings = audit_workspace(&r);
        assert!(findings.iter().all(|f| !f.path.starts_with("node_modules")), "{findings:?}");
        assert!(findings.iter().all(|f| !f.path.starts_with("vendor")), "{findings:?}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
