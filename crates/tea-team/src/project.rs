//! Project key and board directory resolution.
//!
//! Project keys intentionally duplicate
//! `tea_workspace::sessions::project_key` (same sanitize + FNV-1a 64-bit folded
//! to 32 bits) so a workspace maps to the same `<project_key>` folder under
//! `<tea_home>/projects/` for both session logs and Team boards. Unlike the
//! sessions helper, the workspace path is first resolved to the MAIN git
//! repository root, so linked git worktrees share the board of the main
//! checkout.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Deterministic, readable per-workspace folder key:
/// `<sanitized-folder-name>-<8 hex hash of normalized workspace path>`
/// (e.g. `tea-a1b2c3d4`).
///
/// Linked git worktrees resolve to their main repository root before hashing,
/// so every worktree of a repository maps to the same key as the main
/// checkout.
pub fn project_key_for(workspace: &Path) -> String {
    let root = main_repo_root(workspace);
    project_key_for_root(&root)
}

pub(crate) fn project_key_for_root(root: &Path) -> String {
    let normalized = tea_config::normalize_workspace(root);
    let raw_name = root.file_name().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).or_else(|| normalized.rsplit('/').next()).unwrap_or("workspace");
    format!("{}-{:08x}", sanitize_project_name(raw_name), stable_path_hash(&normalized))
}

/// `TEA_TEAM_DIR` override when set and non-empty.
pub(crate) fn team_dir_env() -> Option<PathBuf> {
    std::env::var_os("TEA_TEAM_DIR").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

/// Board directory for `cwd`: `TEA_TEAM_DIR` when set and non-empty,
/// otherwise `<tea_home>/projects/<project_key(main_root(cwd))>/team`.
pub(crate) fn board_dir(cwd: &Path, tea_home: &Path) -> PathBuf {
    if let Some(dir) = team_dir_env() {
        return dir;
    }
    tea_home.join("projects").join(project_key_for(cwd)).join("team")
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|cwd| cwd.join(path)).unwrap_or_else(|_| path.to_path_buf())
    }
}

fn canonical_or(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Run `git rev-parse --git-common-dir` quietly (no shell) and return the
/// trimmed stdout, or `None` on any failure.
fn git_common_dir(dir: &Path) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(["rev-parse", "--git-common-dir"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: never flash a console window for the probe.
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Resolve `workspace` to the MAIN checkout root of its git repository.
///
/// `git rev-parse --git-common-dir` prints `.git` at a normal repository root,
/// a relative `../../.git` style path from a subdirectory, and the absolute
/// path of the main repository's `.git` directory from inside a linked
/// worktree. Any result that resolves to a `.../.git` directory maps to its
/// parent; otherwise (not a git checkout, bare repository, git unavailable,
/// any error) the canonical workspace path is used unchanged.
pub(crate) fn main_repo_root(workspace: &Path) -> PathBuf {
    let abs = absolute(workspace);
    let Some(raw) = git_common_dir(&abs) else { return canonical_or(&abs) };
    let trimmed = raw.trim_end_matches(['/', '\\']);
    if trimmed == ".git" || trimmed == "./.git" {
        return canonical_or(&abs);
    }
    let raw_path = Path::new(trimmed);
    let common = if raw_path.is_absolute() { raw_path.to_path_buf() } else { abs.join(raw_path) };
    let common = canonical_or(&common);
    if common.file_name().and_then(|s| s.to_str()) == Some(".git") {
        if let Some(parent) = common.parent() {
            return parent.to_path_buf();
        }
    }
    canonical_or(&abs)
}

// --- Helpers copied from crates/tea-workspace/src/sessions.rs -----------------
// Keep byte-for-byte semantics: session history and Team boards must land in
// the same `<tea_home>/projects/<project_key>/` folder for a given workspace.

fn stable_path_hash(normalized: &str) -> u32 {
    // FNV-1a 64-bit, folded to 32 bits (stable across platforms/Rust versions).
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in normalized.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    ((h >> 32) ^ h) as u32
}

fn sanitize_project_name(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        let keep = ch.is_ascii_alphanumeric() || ch == '_' || ch == '-';
        if keep {
            out.push(ch.to_ascii_lowercase());
            last_dash = ch == '-';
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "workspace".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_path_hash_matches_fnv1a_reference_vectors() {
        // Reference values computed independently with FNV-1a 64-bit folded to 32 bits.
        assert_eq!(stable_path_hash("d:/my agent/tea"), 0x55f4_2603);
        assert_eq!(stable_path_hash("d:/my agent/tea/crates/tea-team"), 0x2623_a3d2);
        assert_eq!(stable_path_hash("c:/users/test/tea"), 0x5299_6762);
    }

    #[test]
    fn sanitize_project_name_matches_sessions_helper() {
        assert_eq!(sanitize_project_name("tea"), "tea");
        assert_eq!(sanitize_project_name("My Agent!"), "my-agent");
        assert_eq!(sanitize_project_name("  --Hello__World--  "), "hello__world");
        assert_eq!(sanitize_project_name("!!!"), "workspace");
        assert_eq!(sanitize_project_name(""), "workspace");
        assert_eq!(sanitize_project_name("A很长的名字B"), "a-b");
        let long = "abcdefghij".repeat(8);
        assert_eq!(sanitize_project_name(&long).len(), 40);
    }
}
