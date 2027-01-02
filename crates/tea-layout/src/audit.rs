//! Workspace audit for `te layout check`: every file checked as if it were new
//! (read-only; nothing is moved or deleted).

use crate::check::{inspect, settle, New, Violation, FOREIGN_DIRS};
use crate::project::{join, listed, Project};
use crate::rules::LayoutRules;
use std::collections::BTreeSet;

const MAX_DEPTH: usize = 12;
const MAX_FILES: usize = 20_000;
const MAX_FINDINGS: usize = 200;

struct Audit<'a> {
    project: Project<'a>,
    files_left: usize,
    folders: BTreeSet<String>,
    findings: Vec<Violation>,
}

impl Audit<'_> {
    fn full(&self) -> bool {
        self.files_left == 0 || self.findings.len() >= MAX_FINDINGS
    }

    fn file(&mut self, rel: &str) {
        self.files_left -= 1;
        let Some(found) = inspect(&self.project, rel, New::All) else { return };
        // A folder is at fault only once, whatever is in it.
        let violation = match &found.folder {
            Some(folder) if !self.folders.insert(folder.clone()) => None,
            Some(_) => found.with_folder(),
            None => Some(settle(&self.project, rel, found)),
        };
        self.findings.extend(violation);
    }

    fn walk(&mut self, dir: &str, depth: usize) {
        let listing = self.project.listing(dir);
        for name in &listing.files {
            if self.full() {
                return;
            }
            self.file(&join(dir, name));
        }
        for name in &listing.folders {
            let rel = join(dir, name);
            let skipped = name.starts_with('.') || listed(FOREIGN_DIRS, name) || self.project.rules.ignore_match(&format!("{rel}/x"));
            // A link leads to files that have another path of their own.
            let skipped = skipped || self.project.rules.root.join(&rel).is_symlink();
            if depth < MAX_DEPTH && !skipped && !self.full() {
                self.walk(&rel, depth + 1);
            }
        }
    }
}

/// Audit the workspace tree against `rules`.
pub fn audit_workspace(rules: &LayoutRules) -> Vec<Violation> {
    let mut audit = Audit { project: Project::read(rules), files_left: MAX_FILES, folders: BTreeSet::new(), findings: Vec::new() };
    audit.walk("", 0);
    audit.findings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_at_fault_is_reported_once() {
        let root = std::env::temp_dir().join(format!("tea_layout_audit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for file in ["Cargo.toml", "src/lib.rs", "misc/one.rs", "misc/two.rs", "test/old.rs", "tests/cli.rs", "tests/api.rs", "node_modules/a/1.js"] {
            let path = root.join(file);
            assert!(path.parent().is_some_and(|p| std::fs::create_dir_all(p).is_ok()) && std::fs::write(path, "").is_ok());
        }
        let findings = audit_workspace(&LayoutRules::build(&root, None, None, None, false));
        let found: Vec<(&str, &str)> = findings.iter().map(|f| (f.path.as_str(), f.rule.as_str())).collect();
        assert_eq!(found, [("misc/", "root-dir"), ("test/", "duplicate-dir")], "{findings:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
