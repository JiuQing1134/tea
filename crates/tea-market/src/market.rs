//! `plugin_market` tool backend: one dispatch over Tea's sources (connected
//! repositories), Skills/Plugins catalogs, and the Claude Code / Codex /
//! DeepSeek MCP marketplaces.
//!
//! Read actions (`list_sources`, `search`, `show`, `installed`) are side-effect
//! free. Write actions (`install`, `enable`, `disable`, `remove`) mutate the
//! user's Tea configuration / catalogs; the `tea-tools` wrapper is responsible
//! for the audit gate and policy decisions around them.
//!
//! Secret hygiene: MCP entries may carry tokens in `headers` / `env`; this
//! module only ever returns header/env NAMES, never values.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Default maximum results per catalog in `search`.
pub const DEFAULT_LIMIT: usize = 20;
/// Hard cap for `search` limits.
pub const MAX_LIMIT: usize = 100;

/// One `plugin_market` call, decoded from the model's JSON arguments.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MarketRequest {
    /// `list_sources` | `search` | `show` | `installed` | `install` | `enable` | `disable` | `remove`
    pub action: String,
    /// `skill` | `plugin` | `mcp` | `all` (default `all` for reads, required for writes)
    #[serde(default)]
    pub kind: Option<String>,
    /// Free-text query for `search` (also accepted as the item name fallback).
    #[serde(default)]
    pub query: Option<String>,
    /// Item name (skill/plugin name, MCP server name or market entry id).
    #[serde(default)]
    pub id: Option<String>,
    /// MCP marketplace filter: `claude` | `codex` | `deepseek` (default all).
    #[serde(default)]
    pub ecosystem: Option<String>,
    /// Local path for installing a skill/plugin.
    #[serde(default)]
    pub path: Option<String>,
    /// Git URL / source selector for installing a skill/plugin.
    #[serde(default)]
    pub url: Option<String>,
    /// Required environment values for an MCP marketplace install.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Bypass the MCP market cache.
    #[serde(default)]
    pub refresh: bool,
    /// Replace an existing MCP server of the same name on install.
    #[serde(default)]
    pub replace: bool,
    /// Search result cap (default [`DEFAULT_LIMIT`], max [`MAX_LIMIT`]).
    #[serde(default)]
    pub limit: Option<usize>,
}

fn norm_kind(raw: Option<&str>) -> String {
    match raw.unwrap_or("all").trim().to_ascii_lowercase().as_str() {
        "skill" | "skills" => "skill".into(),
        "plugin" | "plugins" => "plugin".into(),
        "mcp" | "mcps" | "mcp_server" => "mcp".into(),
        "all" | "" => "all".into(),
        other => other.to_string(),
    }
}

fn item_name(req: &MarketRequest) -> Result<String, String> {
    let id = req.id.as_deref().unwrap_or("").trim();
    if !id.is_empty() {
        return Ok(id.to_string());
    }
    let q = req.query.as_deref().unwrap_or("").trim();
    if !q.is_empty() {
        return Ok(q.to_string());
    }
    Err("missing id: pass the item name in `id`".into())
}

fn limit_of(req: &MarketRequest) -> usize {
    req.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

fn home_dir() -> Option<PathBuf> {
    tea_workspace::home_dir()
}

fn ecosystems_of(req: &MarketRequest) -> Vec<String> {
    match req.ecosystem.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) if !raw.eq_ignore_ascii_case("all") => {
            vec![tea_workspace::mcp_market::normalize_market_ecosystem(raw).unwrap_or(raw).to_string()]
        }
        _ => vec!["claude".to_string(), "codex".to_string(), "deepseek".to_string()],
    }
}

/// Sanitized view of a user-configured MCP server (env/header VALUES never leak).
fn sanitized_server(s: &tea_config::McpServerEntry) -> Value {
    json!({
        "name": s.name,
        "enabled": s.enabled,
        "transport": if s.url.is_some() { "http" } else { "stdio" },
        "command": s.command,
        "args": s.args,
        "url": s.url,
        "env_keys": s.env.keys().collect::<Vec<_>>(),
        "header_keys": s.headers.keys().collect::<Vec<_>>(),
        "timeout_ms": s.timeout_ms,
        "allow_tools": s.allow_tools,
    })
}

/// Sanitized view of a marketplace MCP entry (never includes header/env values).
fn sanitized_market_entry(e: &tea_workspace::mcp_market::McpMarketEntry) -> Value {
    json!({
        "id": e.id,
        "ecosystem": e.ecosystem,
        "name": e.name,
        "title": e.title,
        "description": e.description,
        "source": e.source,
        "transport": e.transport,
        "command": e.command,
        "args": e.args,
        "url": e.url,
        "required_env": e.required_env,
        "homepage": e.homepage,
        "installable": e.installable,
        "note": e.note,
    })
}

fn skill_entry_json(c: &tea_workspace::skills::CatalogEntry, with_content: bool) -> Value {
    let mut v = json!({
        "name": c.name,
        "description": c.description,
        "tags": c.tags,
        "source": c.source,
        "installed": c.installed,
        "managed": c.managed,
        "removable": c.removable,
        "ecosystem": c.ecosystem,
        "origin": c.origin,
    });
    if with_content {
        if let Some(content) = &c.content {
            v["content"] = json!(content);
        }
    }
    v
}

fn plugin_entry_json(p: &tea_workspace::plugins::PluginSearchResult) -> Value {
    serde_json::to_value(p).unwrap_or(Value::Null)
}

fn load_market_entries(config_dir: &Path, ecosystems: &[String], refresh: bool) -> (Vec<tea_workspace::mcp_market::McpMarketEntry>, Vec<Value>) {
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    for eco in ecosystems {
        match tea_workspace::mcp_market::list_mcp_market(config_dir, eco, refresh) {
            Ok(entries) => out.extend(entries),
            Err(e) => warnings.push(json!({"ecosystem": eco, "error": e})),
        }
    }
    (out, warnings)
}

fn search_skills(cwd: &Path, config_dir: &Path, q: &str, limit: usize) -> Vec<Value> {
    tea_workspace::skills::search_all(cwd, config_dir, q, home_dir().as_deref()).iter().take(limit).map(|c| skill_entry_json(c, false)).collect()
}

fn search_plugins(cwd: &Path, config_dir: &Path, q: &str, limit: usize) -> Vec<Value> {
    tea_workspace::plugins::search_all(cwd, config_dir, q, home_dir().as_deref()).iter().take(limit).map(plugin_entry_json).collect()
}

fn search_mcp(config_dir: &Path, req: &MarketRequest, limit: usize) -> (Vec<Value>, Vec<Value>) {
    let q = req.query.as_deref().unwrap_or("").trim().to_lowercase();
    let (entries, warnings) = load_market_entries(config_dir, &ecosystems_of(req), req.refresh);
    let hits: Vec<Value> = entries
        .iter()
        .filter(|e| q.is_empty() || format!("{} {} {} {} {}", e.id, e.name, e.title, e.description, e.source).to_lowercase().contains(&q))
        .take(limit)
        .map(sanitized_market_entry)
        .collect();
    (hits, warnings)
}

fn installed_json(cwd: &Path, config_dir: &Path) -> Result<Value, String> {
    let skills = tea_workspace::skills::list_installed(cwd, config_dir);
    let plugins = tea_workspace::plugins::list(cwd, config_dir);
    let mcp = tea_config::mcp_config::load_user_mcp_config(config_dir)?;
    Ok(json!({
        "skills": skills,
        "plugins": plugins,
        "mcp": mcp.servers.iter().map(sanitized_server).collect::<Vec<_>>(),
    }))
}

fn show_json(cwd: &Path, config_dir: &Path, kind: &str, name: &str) -> Result<Value, String> {
    let try_skill = || -> Option<Value> {
        let entries = tea_workspace::skills::search_all(cwd, config_dir, name, home_dir().as_deref());
        entries.iter().find(|c| c.name == name).map(|c| skill_entry_json(c, true))
    };
    let try_plugin = || -> Option<Value> {
        let entries = tea_workspace::plugins::search_all(cwd, config_dir, name, home_dir().as_deref());
        entries.iter().find(|p| p.name == name).map(plugin_entry_json)
    };
    let try_mcp = || -> Option<Value> {
        let ecos = vec!["claude".to_string(), "codex".to_string(), "deepseek".to_string()];
        let (entries, _) = load_market_entries(config_dir, &ecos, false);
        if let Some(e) = entries.iter().find(|e| e.id == name || e.name == name || e.id.ends_with(&format!(":{name}"))) {
            return Some(sanitized_market_entry(e));
        }
        tea_config::mcp_config::get_mcp_server(config_dir, name).ok().flatten().map(|s| sanitized_server(&s))
    };
    match kind {
        "skill" => try_skill().map(|v| json!({"kind": "skill", "item": v})).ok_or_else(|| format!("skill not found: {name}")),
        "plugin" => try_plugin().map(|v| json!({"kind": "plugin", "item": v})).ok_or_else(|| format!("plugin not found: {name}")),
        "mcp" => try_mcp().map(|v| json!({"kind": "mcp", "item": v})).ok_or_else(|| format!("MCP server or market entry not found: {name}")),
        other => Err(format!("unknown kind `{other}` (use skill | plugin | mcp)")),
    }
}

fn install_item(cwd: &Path, config_dir: &Path, req: &MarketRequest, kind: &str) -> Result<Value, String> {
    let name = item_name(req)?;
    match kind {
        "skill" => {
            let info = tea_workspace::skills::install(cwd, config_dir, Some(&name), req.path.as_deref(), req.url.as_deref())?;
            Ok(json!({"installed": true, "kind": "skill", "name": info.name, "path": info.path, "info": info}))
        }
        "plugin" => {
            let info = tea_workspace::plugins::install(cwd, config_dir, Some(&name), req.path.as_deref(), req.url.as_deref())?;
            Ok(json!({
                "installed": true,
                "kind": "plugin",
                "name": info.name,
                "path": info.path,
                "enabled": info.enabled,
                "info": info,
            }))
        }
        "mcp" => {
            let ecos = ecosystems_of(req);
            let (entries, warnings) = load_market_entries(config_dir, &ecos, req.refresh);
            let Some(entry) = entries.iter().find(|e| e.id == name || e.name == name || e.id.ends_with(&format!(":{name}"))) else {
                return Err(format!(
                    "MCP market entry `{name}` not found (searched ecosystems {ecos:?}; run search kind=mcp first){}",
                    if warnings.is_empty() { String::new() } else { format!("; warnings: {warnings:?}") }
                ));
            };
            let missing: Vec<&String> = entry.required_env.iter().filter(|v| !req.env.contains_key(*v) && !entry.env.contains_key(*v)).collect();
            if !missing.is_empty() {
                return Err(format!(
                    "MCP server `{}` requires environment value(s) {}: it needs secrets, so ask the user to fill them in Settings -> Tools -> MCP services (or pass env:{{\"VAR\":\"value\"}} when the user supplied the values).",
                    entry.name,
                    missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                ));
            }
            let saved = tea_workspace::mcp_market::install_market_entry_opts(config_dir, entry, &req.env, req.replace)?;
            Ok(json!({
                "installed": true,
                "kind": "mcp",
                "name": saved.name,
                "server": sanitized_server(&saved),
                "market": sanitized_market_entry(entry),
            }))
        }
        other => Err(format!("unknown kind `{other}` (use skill | plugin | mcp)")),
    }
}

fn set_enabled(config_dir: &Path, req: &MarketRequest, kind: &str, enabled: bool) -> Result<Value, String> {
    let name = item_name(req)?;
    match kind {
        "plugin" => {
            let info = tea_workspace::plugins::set_enabled(config_dir, &name, enabled)?;
            Ok(json!({"ok": true, "kind": "plugin", "name": info.name, "enabled": info.enabled}))
        }
        "mcp" => {
            if tea_config::mcp_config::get_mcp_server(config_dir, &name)?.is_none() {
                return Err(format!("MCP server not found: {name}"));
            }
            let _ = tea_config::mcp_config::set_mcp_server_enabled(config_dir, &name, enabled)?;
            Ok(json!({"ok": true, "kind": "mcp", "name": name, "enabled": enabled}))
        }
        "skill" => Err("skills have no enabled/disabled flag; use install or remove instead".into()),
        other => Err(format!("unknown kind `{other}` (use skill | plugin | mcp)")),
    }
}

fn remove_item(cwd: &Path, config_dir: &Path, req: &MarketRequest, kind: &str) -> Result<Value, String> {
    let name = item_name(req)?;
    match kind {
        "skill" => {
            let removed = tea_workspace::skills::remove_with_home(cwd, config_dir, &name, home_dir().as_deref())?;
            Ok(json!({"removed": removed, "kind": "skill", "name": name}))
        }
        "plugin" => {
            let removed = tea_workspace::plugins::remove_with_home(cwd, config_dir, &name, home_dir().as_deref())?;
            Ok(json!({"removed": removed, "kind": "plugin", "name": name}))
        }
        "mcp" => {
            if tea_config::mcp_config::get_mcp_server(config_dir, &name)?.is_none() {
                return Ok(json!({"removed": false, "kind": "mcp", "name": name}));
            }
            let _ = tea_config::mcp_config::delete_mcp_server(config_dir, &name)?;
            Ok(json!({"removed": true, "kind": "mcp", "name": name}))
        }
        other => Err(format!("unknown kind `{other}` (use skill | plugin | mcp)")),
    }
}

/// Run one `plugin_market` action against `cwd` (workspace) and `config_dir`
/// (Tea home). Returns a JSON object on success or a model-readable error.
pub fn dispatch(cwd: &Path, config_dir: &Path, req: &MarketRequest) -> Result<Value, String> {
    let action = req.action.trim().to_ascii_lowercase();
    let kind = norm_kind(req.kind.as_deref());
    match action.as_str() {
        "list_sources" => {
            let sources = tea_workspace::sources::list_sources(config_dir);
            Ok(json!({"sources": sources}))
        }
        "installed" => installed_json(cwd, config_dir),
        "search" => {
            if kind != "all" && !matches!(kind.as_str(), "skill" | "plugin" | "mcp") {
                return Err(format!("unknown kind `{kind}` (use skill | plugin | mcp | all)"));
            }
            let limit = limit_of(req);
            let q = req.query.as_deref().unwrap_or("").trim();
            let mut out = serde_json::Map::new();
            if kind == "skill" || kind == "all" {
                out.insert("skills".into(), json!(search_skills(cwd, config_dir, q, limit)));
            }
            if kind == "plugin" || kind == "all" {
                out.insert("plugins".into(), json!(search_plugins(cwd, config_dir, q, limit)));
            }
            if kind == "mcp" || kind == "all" {
                let (hits, warnings) = search_mcp(config_dir, req, limit);
                out.insert("mcp".into(), json!(hits));
                if !warnings.is_empty() {
                    out.insert("mcp_warnings".into(), json!(warnings));
                }
            }
            Ok(Value::Object(out))
        }
        "show" => {
            if kind == "all" {
                let name = item_name(req)?;
                // Try each catalog in a fixed order; the first hit wins.
                for k in ["skill", "plugin", "mcp"] {
                    if let Ok(v) = show_json(cwd, config_dir, k, &name) {
                        return Ok(v);
                    }
                }
                return Err(format!("item not found in skills, plugins or MCP market: {name}"));
            }
            let name = item_name(req)?;
            show_json(cwd, config_dir, &kind, &name)
        }
        "install" => {
            if kind == "all" {
                return Err("kind is required for install (skill | plugin | mcp)".into());
            }
            install_item(cwd, config_dir, req, &kind)
        }
        "enable" | "disable" => {
            if kind == "all" {
                return Err(format!("kind is required for {action} (plugin | mcp)"));
            }
            set_enabled(config_dir, req, &kind, action == "enable")
        }
        "remove" => {
            if kind == "all" {
                return Err("kind is required for remove (skill | plugin | mcp)".into());
            }
            remove_item(cwd, config_dir, req, &kind)
        }
        other => Err(format!("unknown action `{other}` (use list_sources | search | show | installed | install | enable | disable | remove)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tea_market_test_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn list_sources_and_installed_on_empty_home() {
        let home = temp_dir("home");
        let cwd = temp_dir("cwd");
        let out = dispatch(&cwd, &home, &MarketRequest { action: "list_sources".into(), ..Default::default() }).unwrap();
        assert_eq!(out["sources"].as_array().unwrap().len(), 0);
        let installed = dispatch(&cwd, &home, &MarketRequest { action: "installed".into(), ..Default::default() }).unwrap();
        assert_eq!(installed["skills"].as_array().unwrap().len(), 0);
        assert_eq!(installed["plugins"].as_array().unwrap().len(), 0);
        assert_eq!(installed["mcp"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn search_bundled_skills_omits_content() {
        let home = temp_dir("home");
        let cwd = temp_dir("cwd");
        let out =
            dispatch(&cwd, &home, &MarketRequest { action: "search".into(), kind: Some("skill".into()), query: Some("commit".into()), ..Default::default() })
                .unwrap();
        let skills = out["skills"].as_array().unwrap();
        assert!(skills.iter().any(|s| s["name"] == "commit-message"), "bundled skill expected: {skills:?}");
        assert!(skills.iter().all(|s| s.get("content").is_none()), "search must omit content");
    }

    #[test]
    fn show_skill_includes_content() {
        let home = temp_dir("home");
        let cwd = temp_dir("cwd");
        let out = dispatch(
            &cwd,
            &home,
            &MarketRequest { action: "show".into(), kind: Some("skill".into()), id: Some("commit-message".into()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(out["kind"], "skill");
        assert!(out["item"]["content"].as_str().unwrap().contains("commit"));
    }

    #[test]
    fn unknown_action_and_kind_errors() {
        let home = temp_dir("home");
        let cwd = temp_dir("cwd");
        let err = dispatch(&cwd, &home, &MarketRequest { action: "frobnicate".into(), ..Default::default() }).unwrap_err();
        assert!(err.contains("unknown action"), "{err}");
        let err = dispatch(&cwd, &home, &MarketRequest { action: "install".into(), ..Default::default() }).unwrap_err();
        assert!(err.contains("kind is required"), "{err}");
        let err = dispatch(&cwd, &home, &MarketRequest { action: "enable".into(), kind: Some("skill".into()), id: Some("x".into()), ..Default::default() })
            .unwrap_err();
        assert!(err.contains("no enabled/disabled"), "{err}");
        let err =
            dispatch(&cwd, &home, &MarketRequest { action: "remove".into(), kind: Some("mcp".into()), id: Some("nope".into()), ..Default::default() }).unwrap();
        assert_eq!(err["removed"], false);
    }

    #[test]
    fn enable_disable_mcp_requires_existing_server() {
        let home = temp_dir("home");
        let cwd = temp_dir("cwd");
        let err =
            dispatch(&cwd, &home, &MarketRequest { action: "disable".into(), kind: Some("mcp".into()), id: Some("missing".into()), ..Default::default() })
                .unwrap_err();
        assert!(err.contains("MCP server not found"), "{err}");
    }
}
