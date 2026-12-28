//! Workspace tooling for Tessera: a fast in-memory file index with fuzzy
//! search and content search (Everything / Telescope inspired), plus the
//! Skills and Plugins catalogs (search / install / remove / enable).

pub mod index;
pub mod plugins;
pub mod sessions;
pub mod skills;
pub mod sources;
pub mod symbols;
pub mod symbols_ts;

use std::path::PathBuf;

/// The current user's home directory (`HOME` / `USERPROFILE`), used to locate
/// skills and plugins installed by Claude Code, Codex and DeepSeek Harness.
pub fn home_dir() -> Option<PathBuf> {
    tessera_context::prompt::default_home_dir()
}

/// Config directory used for installed skills/plugins. Same resolution order
/// as `tessera_config::default_config_dir` (kept local so this crate stays
/// lightweight for the desktop host).
pub fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("TESSERA_CONFIG_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    if cfg!(windows) {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("tessera");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("tessera");
        }
    }
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".config").join("tessera")
}

/// Validate a skill / plugin identifier (`[a-z0-9][a-z0-9_-]*`, max 64 chars).
pub fn is_valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

/// Atomically write a small text file (tmp file in the same directory + rename).
pub(crate) fn write_atomic(path: &std::path::Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let file_name = path.file_name().and_then(|s| s.to_str()).ok_or_else(|| format!("invalid path: {}", path.display()))?;
    let tmp = path.with_file_name(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    std::fs::write(&tmp, content).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename to {}: {e}", path.display()));
    }
    Ok(())
}

/// Lowercase a relative path with forward slashes (`a\b\c` → `a/b/c`).
pub(crate) fn normalize_rel_path(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    s.trim_start_matches("./").to_string()
}
