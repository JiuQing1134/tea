//! Workspace tooling for Tea: a fast in-memory file index with fuzzy
//! search and content search (Everything / Telescope inspired), plus the
//! Skills and Plugins catalogs (search / install / remove / enable).

pub mod index;
pub mod lock;
pub mod mcp_market;
pub mod plugins;
pub mod registry;
pub mod sessions;
pub mod skills;
pub mod sources;
pub mod symbols;
pub mod symbols_ts;

use std::path::PathBuf;

pub use tea_context::text_file;

/// Persistent registry of skills/plugins removed from Tea's UI without
/// deleting their source files (`<config_dir>/hidden_config.json`; legacy
/// `hidden.json` is read and migrated on load), implemented in
/// `tea_context::prompt` so prompt assembly and the workspace catalog share it.
pub use tea_context::prompt::{
    clear_hidden_plugin, clear_hidden_plugin_skills, clear_hidden_skill, hidden_contains, hidden_entry_matches, hidden_registry_path, hide_plugin, hide_skill,
    load_hidden, HiddenEntry, HiddenRegistry,
};

/// The current user's home directory (`HOME` / `USERPROFILE`), used to locate
/// skills and plugins installed by Claude Code, Codex and DeepSeek Harness.
pub fn home_dir() -> Option<PathBuf> {
    tea_context::prompt::default_home_dir()
}

/// The user's Tea home directory (`~/.tea`, like `~/.claude` / `~/.codex`),
/// holding `tea_config.toml` (general harness config), `mcp_config.toml`,
/// `providers_config.json`, `ui_config.json`, `approvals_config.toml`,
/// `hidden_config.json` (skills/plugins removed from Tea's UI),
/// `sources_config.json` (connected repositories), `skills/`, `plugins/`,
/// `sources/` and `projects/` (session logs). Legacy file names (`config.toml`,
/// `providers.json`, `native-ui.json`, `approvals.toml`, `hidden.json`,
/// `sources.json`) are read and migrated automatically on load. Delegates to
/// [`tea_config::default_config_dir`] so every crate resolves (and migrates
/// the legacy config dir) identically.
pub fn config_dir() -> PathBuf {
    tea_config::default_config_dir()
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
