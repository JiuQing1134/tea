//! Read-only discovery of external agents' local session logs.
//!
//! * Claude Code: `<CLAUDE_CONFIG_DIR or ~/.claude>/projects/<project>/<session>.jsonl`
//!   (the main transcripts; `subagents/` and other nested files are not listed).
//! * Codex: `<CODEX_HOME or ~/.codex>/sessions/**/*.jsonl` (recursive; the
//!   date directories `YYYY/MM/DD/` are walked).
//!
//! The `*_in` variants take the agent's home directory explicitly (the
//! directory that contains `projects/` or `sessions/`) so they are testable
//! without touching environment variables.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Claude Code sessions under `$CLAUDE_CONFIG_DIR` (or `~/.claude`).
pub fn claude_sessions() -> Vec<PathBuf> {
    claude_config_dir().map(|home| claude_sessions_in(&home)).unwrap_or_default()
}

/// Claude Code sessions under an explicit config directory (the equivalent of
/// `~/.claude`): scans `<claude_home>/projects/*/*.jsonl`. Sorted, read-only.
pub fn claude_sessions_in(claude_home: &Path) -> Vec<PathBuf> {
    let projects = claude_home.join("projects");
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&projects) else {
        return out;
    };
    for project in entries.flatten() {
        let project_dir = project.path();
        if !project_dir.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&project_dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.is_file() && has_jsonl_extension(&path) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Codex sessions under `$CODEX_HOME` (or `~/.codex`).
pub fn codex_sessions() -> Vec<PathBuf> {
    codex_home().map(|home| codex_sessions_in(&home)).unwrap_or_default()
}

/// Codex sessions under an explicit Codex home directory (the equivalent of
/// `~/.codex`): recursively scans `<codex_home>/sessions/**/*.jsonl`. Sorted,
/// read-only.
pub fn codex_sessions_in(codex_home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_jsonl(&codex_home.join("sessions"), &mut out);
    out.sort();
    out
}

/// Claude Code config directory: `$CLAUDE_CONFIG_DIR` when set and non-empty,
/// otherwise `<home>/.claude`.
pub fn claude_config_dir() -> Option<PathBuf> {
    env_dir("CLAUDE_CONFIG_DIR").or_else(|| home_dir().map(|home| home.join(".claude")))
}

/// Codex home directory: `$CODEX_HOME` when set and non-empty, otherwise
/// `<home>/.codex`.
pub fn codex_home() -> Option<PathBuf> {
    env_dir("CODEX_HOME").or_else(|| home_dir().map(|home| home.join(".codex")))
}

/// User home directory from the usual environment variables.
fn home_dir() -> Option<PathBuf> {
    env_dir("HOME").or_else(|| env_dir("USERPROFILE")).or_else(|| {
        let drive = env_dir("HOMEDRIVE")?;
        let path = env_dir("HOMEPATH")?;
        Some(drive.join(path))
    })
}

fn env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn has_jsonl_extension(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
}

fn collect_jsonl(root: &Path, out: &mut Vec<PathBuf>) {
    // Iterative walk: date trees are shallow, and an explicit queue avoids
    // deep recursion on unexpected directory layouts.
    let mut queue = VecDeque::new();
    queue.push_back(root.to_path_buf());
    while let Some(dir) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                queue.push_back(path);
            } else if file_type.is_file() && has_jsonl_extension(&path) {
                out.push(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use std::fs;

    #[test]
    fn claude_sessions_in_scans_projects_star_jsonl_only() {
        let tmp = TempDir::new("discover_claude");
        let home = tmp.path().join(".claude");
        let proj_a = home.join("projects").join("d--proj-a");
        let proj_b = home.join("projects").join("d--proj-b");
        fs::create_dir_all(proj_a.join("6daa-subagents")).unwrap();
        fs::create_dir_all(&proj_b).unwrap();
        fs::write(proj_a.join("s1.jsonl"), "").unwrap();
        fs::write(proj_a.join("notes.txt"), "").unwrap();
        fs::write(proj_a.join("6daa-subagents").join("agent-x.jsonl"), "").unwrap();
        fs::write(proj_b.join("s2.jsonl"), "").unwrap();
        fs::write(home.join("projects").join("top-level.jsonl"), "").unwrap();

        let found = claude_sessions_in(&home);
        assert_eq!(found, vec![proj_a.join("s1.jsonl"), proj_b.join("s2.jsonl")]);
        assert!(found.iter().all(|p| p.is_file()));

        // Missing tree -> empty, no panic.
        assert!(claude_sessions_in(&tmp.path().join("missing")).is_empty());
    }

    #[test]
    fn codex_sessions_in_walks_the_date_tree_recursively() {
        let tmp = TempDir::new("discover_codex");
        let home = tmp.path().join(".codex");
        let day1 = home.join("sessions").join("2026").join("12").join("28");
        let day2 = home.join("sessions").join("2026").join("11").join("22");
        fs::create_dir_all(&day1).unwrap();
        fs::create_dir_all(&day2).unwrap();
        fs::write(day1.join("rollout-b.jsonl"), "").unwrap();
        fs::write(day2.join("rollout-a.jsonl"), "").unwrap();
        fs::write(day2.join("rollout-a.jsonl.tmp"), "").unwrap();
        fs::write(home.join("sessions").join("stray.jsonl"), "").unwrap();

        let found = codex_sessions_in(&home);
        assert_eq!(found, vec![day2.join("rollout-a.jsonl"), day1.join("rollout-b.jsonl"), home.join("sessions").join("stray.jsonl"),]);
        assert!(codex_sessions_in(&tmp.path().join("nope")).is_empty());
    }
}
