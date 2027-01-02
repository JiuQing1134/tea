//! MCP server configuration management (`<config dir>/mcp_config.toml`).
//!
//! MCP servers live in a dedicated file, `~/.tea/mcp_config.toml`, using one
//! top-level `[[servers]]` table per server (same fields as
//! [`McpServerEntry`]). The legacy `[mcp]` / `[[mcp.servers]]` section in the
//! user general config (`tea_config.toml`, or the older `config.toml`) is
//! still read and migrated into the new file on load; the legacy file is kept
//! untouched.
//!
//! All mutating helpers validate entries, preserve unrelated servers and write
//! atomically (owner-private permissions on Unix). Env values, HTTP header
//! values and OAuth secrets are never logged by these helpers.

use crate::{mcp_env_entry_valid, mcp_env_key_valid, mcp_header_entry_valid, write_private_atomic, ConfigLock, McpConfig, McpServerEntry};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub use crate::{project_mcp_config_path, user_mcp_config_path};

/// Which configuration layer an MCP server came from.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpServerSource {
    User,
    Project,
}

impl McpServerSource {
    pub fn as_str(self) -> &'static str {
        match self {
            McpServerSource::User => "user",
            McpServerSource::Project => "project",
        }
    }
}

/// One configured MCP server tagged with its source layer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServerInfo {
    pub source: McpServerSource,
    pub server: McpServerEntry,
}

/// Read `path` as a top-level `[[servers]]` MCP config without losing the
/// "missing" vs "corrupt" distinction. An empty file means an empty config.
pub(crate) fn read_mcp_config_strict(path: &Path) -> std::io::Result<Option<McpConfig>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if text.trim().is_empty() {
        return Ok(Some(McpConfig::default()));
    }
    toml::from_str::<McpConfig>(&text)
        .map(Some)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("invalid MCP config file {}: {e}", path.display())))
}

/// Validate one MCP server entry (name, exactly one transport, URL scheme,
/// env keys/values, HTTP header names/values, `pass_env` names, `cwd` NUL
/// bytes). Unknown fields are already rejected while parsing
/// (`deny_unknown_fields`). Error messages never echo env or header values.
pub fn validate_server(s: &McpServerEntry) -> Result<(), String> {
    if s.name.trim().is_empty() {
        return Err("MCP server name is required".to_string());
    }
    let name = s.name.trim();
    let has_cmd = !s.command.trim().is_empty();
    let url = s.url.as_deref().map(str::trim).unwrap_or("");
    let has_url = !url.is_empty();
    if has_cmd && has_url {
        return Err(format!("MCP server `{name}`: both command and url set — server ignored (choose one transport)"));
    }
    if !has_cmd && !has_url {
        return Err(format!("MCP server `{name}`: empty command and url — set `command` (stdio) or `url` (HTTP)"));
    }
    if has_url && !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("MCP server `{name}`: url must start with http:// or https://"));
    }
    if let Some((k, _)) = s.env.iter().find(|(k, v)| !mcp_env_entry_valid(k, v)) {
        return Err(format!("MCP server `{name}`: invalid env entry `{k}` (key must be non-empty without `=`; no NUL bytes)"));
    }
    if let Some((k, _)) = s.headers.iter().find(|(k, v)| !mcp_header_entry_valid(k, v)) {
        return Err(format!(
            "MCP server `{name}`: invalid header entry `{k}` (name must be a valid HTTP header token; value must not contain CR/LF/NUL bytes)"
        ));
    }
    if let Some(k) = s.pass_env.iter().find(|k| !mcp_env_key_valid(k)) {
        return Err(format!("MCP server `{name}`: invalid pass_env name `{k}` (must be non-empty without `=`; no NUL bytes)"));
    }
    if s.cwd.as_deref().map(|c| c.contains('\0')).unwrap_or(false) {
        return Err(format!("MCP server `{name}`: cwd contains a NUL byte"));
    }
    Ok(())
}

fn normalize_config(mut config: McpConfig) -> McpConfig {
    for s in &mut config.servers {
        s.name = s.name.trim().to_string();
    }
    config
}

fn validate_config(config: &McpConfig) -> Result<(), String> {
    let mut names: Vec<&str> = Vec::with_capacity(config.servers.len());
    for (i, s) in config.servers.iter().enumerate() {
        validate_server(s).map_err(|e| format!("servers[{i}]: {e}"))?;
        let name = s.name.trim();
        if names.contains(&name) {
            return Err(format!("servers[{i}]: duplicate MCP server name `{name}`"));
        }
        names.push(name);
    }
    Ok(())
}

fn write_mcp_config(config_dir: &Path, config: &McpConfig) -> Result<(), String> {
    std::fs::create_dir_all(config_dir).map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    let body = toml::to_string_pretty(config).map_err(|e| format!("serialize MCP config: {e}"))?;
    let path = user_mcp_config_path(config_dir);
    write_private_atomic(&path, body.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Read the raw user MCP config (`<config dir>/mcp_config.toml`).
///
/// - `mcp_config.toml` present: it wins; corrupt content is an error so
///   mutating callers never overwrite it.
/// - `mcp_config.toml` missing: the legacy `[mcp]` section of the user general
///   config (`tea_config.toml`, else `config.toml`) is used and copied to
///   `mcp_config.toml` (best effort). A corrupt general config is an error.
/// - Neither file: empty config.
///
/// The returned list includes disabled and structurally invalid entries
/// exactly as stored; use [`validate_server`] or
/// [`EffectiveConfig::mcp_servers`](crate::EffectiveConfig::mcp_servers) for
/// the active set.
pub fn load_user_mcp_config(config_dir: &Path) -> Result<McpConfig, String> {
    let mcp_path = user_mcp_config_path(config_dir);
    if mcp_path.is_file() {
        return match read_mcp_config_strict(&mcp_path) {
            Ok(Some(cfg)) => Ok(cfg),
            Ok(None) => Ok(McpConfig::default()),
            Err(e) => Err(format!("{e}")),
        };
    }
    // Legacy location: `[mcp]` inside the user general config. Only after the
    // general file parsed cleanly do we migrate the general file name too.
    match crate::read_user_general_strict(config_dir) {
        Ok(Some(cfg)) => {
            let _ = crate::migrate_config_file(config_dir, crate::USER_CONFIG_FILE, crate::LEGACY_USER_CONFIG_FILE);
            if let Some(legacy) = cfg.mcp {
                if let Ok(bytes) = toml::to_string_pretty(&legacy) {
                    let _ = write_private_atomic(&mcp_path, bytes.as_bytes());
                }
                Ok(legacy)
            } else {
                Ok(McpConfig::default())
            }
        }
        Ok(None) => Ok(McpConfig::default()),
        Err(e) => Err(format!("{e}")),
    }
}

/// Validate and atomically replace the entire user MCP config. Invalid
/// entries and duplicate names are rejected; server names are trimmed before
/// writing. Returns the normalized saved config.
pub fn save_user_mcp_config(config_dir: &Path, config: &McpConfig) -> Result<McpConfig, String> {
    let config = normalize_config(config.clone());
    validate_config(&config)?;
    let _lock = ConfigLock::acquire(config_dir).map_err(|e| e.to_string())?;
    write_mcp_config(config_dir, &config)?;
    Ok(config)
}

/// Add a server or replace the existing entry with the same (trimmed) name,
/// preserving all other entries and their order.
pub fn upsert_mcp_server(config_dir: &Path, entry: &McpServerEntry) -> Result<McpConfig, String> {
    let mut entry = entry.clone();
    entry.name = entry.name.trim().to_string();
    validate_server(&entry)?;
    let _lock = ConfigLock::acquire(config_dir).map_err(|e| e.to_string())?;
    let mut config = load_user_mcp_config(config_dir)?;
    // Existing hand-edited configs may contain duplicate names; keep the first
    // slot and drop later duplicates.
    let mut replaced = false;
    let mut kept: Vec<McpServerEntry> = Vec::with_capacity(config.servers.len() + 1);
    for s in config.servers.drain(..) {
        if s.name.trim() == entry.name {
            if !replaced {
                kept.push(entry.clone());
                replaced = true;
            }
        } else {
            kept.push(s);
        }
    }
    if !replaced {
        kept.push(entry);
    }
    config.servers = kept;
    write_mcp_config(config_dir, &config)?;
    Ok(config)
}

/// Remove a user MCP server by name; returns the remaining config.
pub fn delete_mcp_server(config_dir: &Path, name: &str) -> Result<McpConfig, String> {
    let name = name.trim();
    let _lock = ConfigLock::acquire(config_dir).map_err(|e| e.to_string())?;
    let mut config = load_user_mcp_config(config_dir)?;
    let before = config.servers.len();
    config.servers.retain(|s| s.name.trim() != name);
    if config.servers.len() == before {
        return Err(format!("MCP server `{name}` not found in {}", user_mcp_config_path(config_dir).display()));
    }
    write_mcp_config(config_dir, &config)?;
    Ok(config)
}

/// Enable or disable a user MCP server by name; returns the updated config.
pub fn set_mcp_server_enabled(config_dir: &Path, name: &str, enabled: bool) -> Result<McpConfig, String> {
    let name = name.trim();
    let _lock = ConfigLock::acquire(config_dir).map_err(|e| e.to_string())?;
    let mut config = load_user_mcp_config(config_dir)?;
    let Some(slot) = config.servers.iter_mut().find(|s| s.name.trim() == name) else {
        return Err(format!("MCP server `{name}` not found in {}", user_mcp_config_path(config_dir).display()));
    };
    slot.enabled = enabled;
    write_mcp_config(config_dir, &config)?;
    Ok(config)
}

/// Look up one user MCP server by name (raw stored entry, including secrets).
pub fn get_mcp_server(config_dir: &Path, name: &str) -> Result<Option<McpServerEntry>, String> {
    let name = name.trim();
    Ok(load_user_mcp_config(config_dir)?.servers.into_iter().find(|s| s.name.trim() == name))
}

/// Read the raw project-level MCP config for `workspace`: `.tea/mcp_config.toml`
/// when present, otherwise the legacy `[mcp]` section of the project general
/// config (`.tea/tea_config.toml`, else `.tea/config.toml`). Never writes to
/// the workspace. Project servers only take effect for trusted workspaces.
pub fn load_project_mcp_config(workspace: &Path) -> (McpConfig, Vec<String>) {
    let mut warnings = Vec::new();
    let mcp_path = project_mcp_config_path(workspace);
    if mcp_path.is_file() {
        return match read_mcp_config_strict(&mcp_path) {
            Ok(Some(cfg)) => (cfg, warnings),
            Ok(None) => (McpConfig::default(), warnings),
            Err(e) => {
                warnings.push(format!("ignored invalid config {}: {e}", mcp_path.display()));
                (McpConfig::default(), warnings)
            }
        };
    }
    let new = crate::project_config_path(workspace);
    let legacy = crate::legacy_project_config_path(workspace);
    let path = if new.is_file() {
        Some(new)
    } else if legacy.is_file() {
        Some(legacy)
    } else {
        None
    };
    let Some(path) = path else {
        return (McpConfig::default(), warnings);
    };
    match crate::read_config_strict(&path) {
        Ok(Some(cfg)) => (cfg.mcp.unwrap_or_default(), warnings),
        Ok(None) => (McpConfig::default(), warnings),
        Err(e) => {
            warnings.push(format!("ignored invalid config {}: {e}", path.display()));
            (McpConfig::default(), warnings)
        }
    }
}

/// Configured user + trusted-project MCP servers with their source layer, in
/// effective merge order: all raw user entries (including disabled/invalid),
/// then project entries (only when `workspace` is trusted) whose name is not
/// already used by a user entry. Plugin-contributed servers are not visible
/// here (tea-config cannot depend on tea-workspace); combine with
/// `tea_workspace::plugins::enabled_plugin_mcp_with_source`.
pub fn configured_servers(workspace: &Path, config_dir: &Path) -> Vec<McpServerInfo> {
    let mut out = Vec::new();
    let user = load_user_mcp_config(config_dir).unwrap_or_default();
    for server in user.servers {
        out.push(McpServerInfo { source: McpServerSource::User, server });
    }
    if crate::is_trusted(workspace, config_dir) {
        let (project, _) = load_project_mcp_config(workspace);
        for server in project.servers {
            if out.iter().any(|e| e.server.name.trim() == server.name.trim()) {
                continue;
            }
            out.push(McpServerInfo { source: McpServerSource::Project, server });
        }
    }
    out
}
