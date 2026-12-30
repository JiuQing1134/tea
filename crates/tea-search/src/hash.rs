//! Stable hashing and workspace project-key helpers.
//!
//! `tea-workspace`'s `project_key` / `sanitize_project_name` /
//! `stable_path_hash` are private (and this crate must not depend on
//! `tea-workspace`), so the tiny deterministic helpers are mirrored here to
//! derive `<tea_home>/projects/<project_key>/search-index`. Keep them in sync
//! with `crates/tea-workspace/src/sessions.rs`.

use std::path::{Path, PathBuf};

/// 64-bit FNV-1a over bytes (stable across platforms and Rust versions).
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// FNV-1a 64-bit folded to 32 bits (exactly `tea_workspace::sessions`).
pub(crate) fn stable_path_hash(normalized: &str) -> u32 {
    let h = fnv1a64(normalized.as_bytes());
    ((h >> 32) ^ h) as u32
}

/// Sanitize a workspace folder name (exactly `tea_workspace::sessions`):
/// lowercase ASCII alphanumerics, `_` and `-` are kept, other chars collapse
/// into a single `-`, result trimmed of `-`, at most 40 bytes, fallback
/// `"workspace"`.
pub(crate) fn sanitize_project_name(raw: &str) -> String {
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

/// Deterministic per-workspace folder key:
/// `<sanitized-folder-name>-<8 hex of folded FNV-1a of normalized path>`.
/// Mirrors `tea_workspace::sessions::project_key`.
pub(crate) fn project_key(workspace: &Path) -> String {
    let normalized = tea_config::normalize_workspace(workspace);
    let raw_name = workspace.file_name().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).or_else(|| normalized.rsplit('/').next()).unwrap_or("workspace");
    format!("{}-{:08x}", sanitize_project_name(raw_name), stable_path_hash(&normalized))
}

/// `<tea_home>/projects/<project_key>/search-index`.
pub(crate) fn index_dir_in(tea_home: &Path, workspace: &Path) -> PathBuf {
    tea_home.join("projects").join(project_key(workspace)).join("search-index")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_search_hash_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fnv_and_sanitize_match_reference_behaviour() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(sanitize_project_name("My Project"), "my-project");
        assert_eq!(sanitize_project_name("we ird@@dir"), "we-ird-dir");
        assert_eq!(sanitize_project_name("---"), "workspace");
        assert_eq!(sanitize_project_name(""), "workspace");
        assert!(sanitize_project_name(&"a".repeat(100)).len() <= 40);
        let h = stable_path_hash("d:/my agent/tea");
        assert_eq!(h, ((fnv1a64(b"d:/my agent/tea") >> 32) ^ fnv1a64(b"d:/my agent/tea")) as u32);
    }

    #[test]
    fn project_key_shape_matches_tea_workspace_contract() {
        let root = tmp("key");
        let ws_a = root.join("a").join("My Project");
        let ws_b = root.join("b").join("My Project");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let k = project_key(&ws_a);
        assert_eq!(k, project_key(&ws_a), "deterministic");
        assert!(k.starts_with("my-project-"), "{k}");
        let suffix = k.strip_prefix("my-project-").unwrap();
        assert_eq!(suffix.len(), 8);
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(k, project_key(&ws_b));
        // Index dir is <home>/projects/<key>/search-index.
        let home = root.join("home");
        assert_eq!(index_dir_in(&home, &ws_a), home.join("projects").join(&k).join("search-index"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
