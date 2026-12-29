//! MCP marketplace catalog for the three agent ecosystems (`claude`, `codex`,
//! `deepseek`).
//!
//! The catalog is metadata-only: it never clones a repository and never runs
//! an MCP server. Installing an entry writes a normal
//! [`tea_config::McpServerEntry`] into `<config_dir>/mcp_config.toml` through
//! [`tea_config::mcp_config`], so an installed server is manageable like any
//! hand-written one.
//!
//! # Sources
//!
//! - **Claude Code** (`claude`): `anthropics/claude-plugins-official`
//!   `.claude-plugin/marketplace.json`. Plugins declare MCP servers in their
//!   `.mcp.json` (`{"mcpServers":{...}}` or a bare server map) or in
//!   `.claude-plugin/plugin.json` (`mcpServers` inline object or relative path
//!   string). Remote sources (`git-subdir`, `github`, `url`) are resolved to
//!   raw GitHub files of their repository; `command` sources are skipped.
//!   Local Claude marketplace checkouts under
//!   `~/.claude/plugins/marketplaces/*` are read in place when present.
//! - **Codex** (`codex`): `openai/plugins` manifests
//!   `.agents/plugins/marketplace.json`,
//!   `.agents/plugins/api_marketplace.json`,
//!   `.claude-plugin/marketplace.json` and
//!   `.cursor-plugin/marketplace.json`. Plugin metadata comes from
//!   `.codex-plugin/plugin.json` (or `.claude-plugin/plugin.json`); servers
//!   come from the manifest's `mcpServers` (inline object or path string)
//!   and/or the default `.mcp.json`. The local snapshot at
//!   `~/.codex/.tmp/plugins` (or `~/.codex/plugins`) is read in place when
//!   present.
//! - **DeepSeek Harness** (`deepseek`): there is no stable public MCP-only
//!   market API. This module ships a curated built-in list (`source =
//!   "DeepSeek built-in"`) derived from the DeepSeek Harness reference
//!   repository: its built-in connectors (`@deepseek-ai/dsh-linear`,
//!   `@deepseek-ai/dsh-notion`, `@deepseek-ai/dsh-tencent-docs`), the
//!   default-off memory server examples (Memorix, MCP Reference Memory,
//!   Engram), its browser-use / computer-use MCP presets, and the official
//!   MCP reference servers it documents. No secrets are embedded.
//!
//! # Caching and network bounds
//!
//! Parsed catalogs are cached per ecosystem in `<config_dir>/mcp-market-cache.json`
//! (small JSON metadata, 6 hour TTL). Without `refresh`, a fresh cache wins;
//! otherwise local Claude/Codex snapshots are preferred so discovery is fast
//! and works offline; otherwise raw GitHub files are fetched over HTTP with
//! bounded concurrency (16), a 15 second total deadline and per-request
//! timeouts. A failed refresh falls back to the stale cache (then a local
//! snapshot) before returning an error. `refresh = true` bypasses both the
//! cache and local snapshots unless the remote fetch fails.
//!
//! Raw GitHub requests go to `https://raw.githubusercontent.com` by default.
//! `TEA_MCP_MARKET_BASE` overrides that base URL (tests / mirrors /
//! proxies); `TEA_GITHUB_RAW_BASE` (the base used by `sources.rs`) is honored
//! as a fallback. A custom base disables the system proxy for those requests,
//! mirroring `sources.rs`.
//!
//! # Placeholders
//!
//! Manifest placeholders `${VAR}` and `${VAR:-default}` are preserved as
//! templates in `command`, `args`, `url`, `headers` and `env`. Default values
//! from `${VAR:-default}` are also exposed in [`McpMarketEntry::env`], and
//! every variable without a concrete default is listed in
//! [`McpMarketEntry::required_env`] so the UI can prompt for it. Placeholders
//! are expanded by [`install_market_entry`] from the caller-provided env map
//! (which overrides defaults). Plugin-root placeholders
//! (`${CLAUDE_PLUGIN_ROOT}`, `${CODEX_PLUGIN_ROOT}`, ...) and relative script
//! paths cannot be resolved without downloading plugin files, so those
//! entries are listed with `installable = false` and an explanatory `note`.

use crate::{is_valid_name, normalize_rel_path};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Ecosystems exposed by the MCP marketplace, in UI display order.
pub const MCP_MARKET_ECOSYSTEMS: [&str; 3] = ["claude", "codex", "deepseek"];
/// File name of the parsed marketplace cache under `<config_dir>`.
pub const MCP_MARKET_CACHE_FILE: &str = "mcp-market-cache.json";
/// Parsed marketplace metadata is refreshed after 6 hours (unless `refresh`).
pub const MCP_MARKET_CACHE_TTL_SECS: u64 = 6 * 60 * 60;

const MAX_MARKET_ENTRIES: usize = 500;
const MAX_MARKET_PLUGINS: usize = 400;
const REMOTE_FETCH_CONCURRENCY: usize = 16;
const REMOTE_FETCH_DEADLINE: Duration = Duration::from_secs(15);
const REMOTE_REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_REMOTE_JSON_BYTES: usize = 2 * 1024 * 1024;
const RAW_BASE_DEFAULT: &str = "https://raw.githubusercontent.com";
const CLAUDE_MARKET_OWNER: &str = "anthropics";
const CLAUDE_MARKET_REPO: &str = "claude-plugins-official";
const CODEX_MARKET_OWNER: &str = "openai";
const CODEX_MARKET_REPO: &str = "plugins";
const CODEX_MARKET_REPO_URL: &str = "https://github.com/openai/plugins";

/// OAuth metadata a marketplace item carries. Only non-secret public client
/// metadata is stored; an embedded vendor `client_secret` in a manifest is
/// deliberately ignored (Tea uses PKCE public clients / dynamic registration).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct McpMarketOAuth {
    pub authorization_server: Option<String>,
    pub client_id: Option<String>,
    pub client_secret_env: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub redirect_port: Option<u16>,
}

/// One installable MCP server discovered in a marketplace catalog.
///
/// Header values may contain bearer tokens/secrets (for example
/// `Authorization: Bearer ${GITHUB_TOKEN}`); `Debug` output redacts header
/// values and only shows header names.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpMarketEntry {
    /// Stable entry identity, e.g. `claude:context7:context7` or
    /// `deepseek:linear`.
    #[serde(default)]
    pub id: String,
    /// `"claude"` | `"codex"` | `"deepseek"`.
    #[serde(default)]
    pub ecosystem: String,
    /// Server name sanitized for `mcp_config.toml` (`[a-z0-9][a-z0-9_-]*`).
    #[serde(default)]
    pub name: String,
    /// Display title (plugin display name, or `Title (server)`).
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// Marketplace / repository label, or `"DeepSeek built-in"`.
    #[serde(default)]
    pub source: String,
    /// `"stdio"` or `"http"`.
    #[serde(default)]
    pub transport: String,
    /// Stdio executable (empty for HTTP entries); may contain `${VAR}`
    /// templates.
    #[serde(default)]
    pub command: String,
    /// Stdio arguments (empty for HTTP entries); may contain `${VAR}`
    /// templates.
    #[serde(default)]
    pub args: Vec<String>,
    /// HTTP endpoint URL (empty for stdio entries); may contain `${VAR}`
    /// templates.
    #[serde(default)]
    pub url: String,
    /// HTTP headers sent with every request (empty for stdio entries). Values
    /// may be `${VAR}` templates or literal secrets; never echo them in logs.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Default/placeholder environment values for stdio servers, plus defaults
    /// extracted from `${VAR:-default}` placeholders in any field.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Environment variable names without a concrete default that the user
    /// must provide at install time.
    #[serde(default)]
    pub required_env: Vec<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    /// `false` when installing cannot work without the plugin's own files
    /// (plugin-root placeholders, relative scripts) or the source is
    /// unsupported; `note` explains why.
    #[serde(default)]
    pub installable: bool,
    /// Human-readable caveats: unsupported fields, plugin-file requirements,
    /// ignored manifest fields, placeholder warnings, OAuth notes.
    #[serde(default)]
    pub note: String,
}

struct RedactedHeaders<'a>(&'a BTreeMap<String, String>);

impl std::fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.0.keys().map(|k| (k, "<redacted>"))).finish()
    }
}

impl std::fmt::Debug for McpMarketEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpMarketEntry")
            .field("id", &self.id)
            .field("ecosystem", &self.ecosystem)
            .field("name", &self.name)
            .field("title", &self.title)
            .field("description", &self.description)
            .field("source", &self.source)
            .field("transport", &self.transport)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("url", &self.url)
            .field("headers", &RedactedHeaders(&self.headers))
            .field("env", &self.env)
            .field("required_env", &self.required_env)
            .field("homepage", &self.homepage)
            .field("source_url", &self.source_url)
            .field("installable", &self.installable)
            .field("note", &self.note)
            .finish()
    }
}

/// Normalize a user/UI ecosystem selector (`claude` / `claude-code`,
/// `codex` / `openai`, `deepseek` / `dsh`) to its canonical name.
pub fn normalize_market_ecosystem(ecosystem: &str) -> Option<&'static str> {
    match ecosystem.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude_code" => Some("claude"),
        "codex" | "openai" => Some("codex"),
        "deepseek" | "dsh" | "deepseek-harness" => Some("deepseek"),
        _ => None,
    }
}

/// Path of the parsed marketplace cache (`<config_dir>/mcp-market-cache.json`).
pub fn mcp_market_cache_path(config_dir: &Path) -> PathBuf {
    config_dir.join(MCP_MARKET_CACHE_FILE)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MarketCacheFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    ecosystems: BTreeMap<String, MarketCacheSlot>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MarketCacheSlot {
    #[serde(default)]
    fetched_at: u64,
    #[serde(default)]
    entries: Vec<McpMarketEntry>,
}

fn read_cache(config_dir: &Path) -> MarketCacheFile {
    let Ok(text) = std::fs::read_to_string(mcp_market_cache_path(config_dir)) else {
        return MarketCacheFile::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn read_cache_slot(config_dir: &Path, ecosystem: &str) -> Option<MarketCacheSlot> {
    read_cache(config_dir).ecosystems.remove(ecosystem)
}

fn write_cache_slot(config_dir: &Path, ecosystem: &str, slot: &MarketCacheSlot) -> Result<(), String> {
    let mut cache = read_cache(config_dir);
    cache.version = 1;
    cache.ecosystems.insert(ecosystem.to_string(), slot.clone());
    let json = serde_json::to_string_pretty(&cache).map_err(|e| format!("serialize MCP market cache: {e}"))?;
    tea_config::write_private_atomic(&mcp_market_cache_path(config_dir), json.as_bytes())
        .map_err(|e| format!("write {}: {e}", mcp_market_cache_path(config_dir).display()))
}

/// Raw GitHub endpoint used by the marketplace fetch. `TEA_MCP_MARKET_BASE`
/// overrides it; `TEA_GITHUB_RAW_BASE` is accepted as a fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MarketEndpoints {
    raw: String,
}

impl MarketEndpoints {
    fn resolve() -> Self {
        let raw = ["TEA_MCP_MARKET_BASE", "TEA_GITHUB_RAW_BASE"]
            .iter()
            .find_map(|key| std::env::var(key).ok().map(|s| s.trim().trim_end_matches('/').to_string()).filter(|s| !s.is_empty()))
            .unwrap_or_else(|| RAW_BASE_DEFAULT.to_string());
        Self { raw }
    }

    fn is_custom(&self) -> bool {
        self.raw != RAW_BASE_DEFAULT
    }
}

/// List MCP marketplace entries for `ecosystem` (`claude`, `codex`,
/// `deepseek`; aliases accepted by [`normalize_market_ecosystem`]).
///
/// `refresh = false` uses the 6 hour cache when fresh, then local
/// Claude/Codex snapshots, then the network. `refresh = true` fetches fresh
/// remote metadata first and only falls back to the stale cache / local
/// snapshot when the network fetch fails. DeepSeek entries are built in and
/// never require the network.
pub fn list_mcp_market(config_dir: &Path, ecosystem: &str, refresh: bool) -> Result<Vec<McpMarketEntry>, String> {
    let eco = normalize_market_ecosystem(ecosystem).ok_or_else(|| format!("unknown MCP marketplace `{ecosystem}` (expected claude | codex | deepseek)"))?;
    let endpoints = MarketEndpoints::resolve();
    let home = crate::home_dir();
    list_mcp_market_impl(config_dir, eco, refresh, home.as_deref(), &endpoints, now_secs())
}

fn list_mcp_market_impl(
    config_dir: &Path,
    eco: &'static str,
    refresh: bool,
    home: Option<&Path>,
    endpoints: &MarketEndpoints,
    now: u64,
) -> Result<Vec<McpMarketEntry>, String> {
    if eco == "deepseek" {
        return Ok(deepseek_builtin_entries());
    }
    let cached = read_cache_slot(config_dir, eco);
    if !refresh {
        if let Some(slot) = &cached {
            if now.saturating_sub(slot.fetched_at) < MCP_MARKET_CACHE_TTL_SECS {
                return Ok(slot.entries.clone());
            }
        }
    }
    // Prefer local Claude/Codex snapshots unless an explicit refresh was asked for.
    if !refresh {
        if let Some(local) = discover_local(eco, home, now) {
            if !local.is_empty() {
                let _ = write_cache_slot(config_dir, eco, &MarketCacheSlot { fetched_at: now, entries: local.clone() });
                return Ok(local);
            }
        }
    }
    match fetch_remote_sync(eco, endpoints) {
        Ok(entries) if !entries.is_empty() => {
            let _ = write_cache_slot(config_dir, eco, &MarketCacheSlot { fetched_at: now, entries: entries.clone() });
            Ok(entries)
        }
        Ok(_) => {
            if let Some(slot) = cached.filter(|s| !s.entries.is_empty()) {
                return Ok(slot.entries);
            }
            if let Some(local) = discover_local(eco, home, now).filter(|e| !e.is_empty()) {
                return Ok(local);
            }
            Err(format!("MCP marketplace `{eco}` returned no MCP servers"))
        }
        Err(err) => {
            // Failures fall back to the stale cache first, then a local snapshot.
            if let Some(slot) = cached.filter(|s| !s.entries.is_empty()) {
                return Ok(slot.entries);
            }
            if let Some(local) = discover_local(eco, home, now).filter(|e| !e.is_empty()) {
                return Ok(local);
            }
            Err(err)
        }
    }
}

fn discover_local(eco: &'static str, home: Option<&Path>, now: u64) -> Option<Vec<McpMarketEntry>> {
    let home = home?;
    let entries = match eco {
        "claude" => discover_claude_local(home, now),
        "codex" => discover_codex_local(home, now),
        _ => return None,
    };
    Some(entries)
}

// ---------------------------------------------------------------------------
// Placeholders
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Placeholder {
    name: String,
    default: Option<String>,
}

fn parse_placeholder_content(content: &str) -> Option<Placeholder> {
    if content.starts_with("credential:") {
        return None;
    }
    if let Some((name, default)) = content.split_once(":-") {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        Some(Placeholder { name: name.to_string(), default: Some(default.to_string()) })
    } else {
        let name = content.trim();
        if name.is_empty() {
            return None;
        }
        Some(Placeholder { name: name.to_string(), default: None })
    }
}

fn scan_placeholders(input: &str) -> Vec<Placeholder> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'$' && bytes[i + 1] == b'{' {
            if let Some(rel_end) = input[i + 2..].find('}') {
                let end = i + 2 + rel_end;
                if let Some(ph) = parse_placeholder_content(&input[i + 2..end]) {
                    out.push(ph);
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

const PLUGIN_ROOT_TOKENS: &[&str] =
    &["${CLAUDE_PLUGIN_ROOT}", "$CLAUDE_PLUGIN_ROOT", "${CODEX_PLUGIN_ROOT}", "$CODEX_PLUGIN_ROOT", "${CURSOR_PLUGIN_ROOT}", "$CURSOR_PLUGIN_ROOT"];

fn is_plugin_root_name(name: &str) -> bool {
    matches!(name, "CLAUDE_PLUGIN_ROOT" | "CODEX_PLUGIN_ROOT" | "CURSOR_PLUGIN_ROOT")
}

fn string_has_plugin_root(s: &str) -> bool {
    PLUGIN_ROOT_TOKENS.iter().any(|token| s.contains(token))
}

fn is_relative_script(s: &str) -> bool {
    s.starts_with("./") || s.starts_with("../") || s.starts_with(".\\") || s.starts_with("..\\")
}

fn concrete_env_value(v: &str) -> bool {
    let t = v.trim();
    !t.is_empty() && !v.contains("${")
}

#[derive(Default)]
struct TemplateAnalysis {
    required: Vec<String>,
    defaults: BTreeMap<String, String>,
}

fn analyze_template(input: &str, out: &mut TemplateAnalysis) {
    for ph in scan_placeholders(input) {
        if is_plugin_root_name(&ph.name) {
            continue;
        }
        match ph.default {
            Some(default) => {
                out.defaults.entry(ph.name).or_insert(default);
            }
            None => {
                if !out.required.contains(&ph.name) {
                    out.required.push(ph.name);
                }
            }
        }
    }
}

/// Replace `${NAME:-default}` with its default and leave `${NAME}` intact.
fn expand_defaults_only(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut last = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'$' && bytes[i + 1] == b'{' {
            if let Some(rel_end) = input[i + 2..].find('}') {
                let end = i + 2 + rel_end;
                if let Some(ph) = parse_placeholder_content(&input[i + 2..end]) {
                    if is_plugin_root_name(&ph.name) {
                        i = end + 1;
                        continue;
                    }
                    out.push_str(&input[last..i]);
                    match &ph.default {
                        Some(default) => out.push_str(default),
                        None => out.push_str(&input[i..=end]),
                    }
                    i = end + 1;
                    last = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&input[last..]);
    out
}

fn expand_template(
    input: &str,
    provided: &BTreeMap<String, String>,
    defaults: &BTreeMap<String, String>,
    skip_key: Option<&str>,
    missing: &mut BTreeSet<String>,
) -> String {
    expand_template_depth(input, provided, defaults, skip_key, missing, 4)
}

fn expand_template_depth(
    input: &str,
    provided: &BTreeMap<String, String>,
    defaults: &BTreeMap<String, String>,
    skip_key: Option<&str>,
    missing: &mut BTreeSet<String>,
    depth: u8,
) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut last = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'$' && bytes[i + 1] == b'{' {
            if let Some(rel_end) = input[i + 2..].find('}') {
                let end = i + 2 + rel_end;
                let content = &input[i + 2..end];
                if let Some(ph) = parse_placeholder_content(content) {
                    if is_plugin_root_name(&ph.name) {
                        // Leave plugin-root tokens untouched; install rejects entries needing them.
                        i = end + 1;
                        continue;
                    }
                    out.push_str(&input[last..i]);
                    let provided_val = provided.get(&ph.name).map(String::as_str).filter(|v| !v.trim().is_empty());
                    let default_val =
                        if skip_key == Some(ph.name.as_str()) { None } else { defaults.get(&ph.name).map(String::as_str).filter(|v| concrete_env_value(v)) };
                    let chosen: Option<String> = if let Some(v) = provided_val {
                        Some(v.to_string())
                    } else if let Some(d) = default_val {
                        Some(d.to_string())
                    } else {
                        ph.default.clone()
                    };
                    match chosen {
                        Some(v) if depth > 0 => {
                            out.push_str(&expand_template_depth(&v, provided, defaults, skip_key, missing, depth - 1));
                        }
                        Some(v) if !v.contains("${") => out.push_str(&v),
                        _ => {
                            missing.insert(ph.name.clone());
                            out.push_str(&input[i..=end]);
                        }
                    }
                    i = end + 1;
                    last = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&input[last..]);
    out
}

fn expand_env_map(
    env: &BTreeMap<String, String>,
    provided: &BTreeMap<String, String>,
    defaults: &BTreeMap<String, String>,
    missing: &mut BTreeSet<String>,
) -> BTreeMap<String, String> {
    env.iter().map(|(key, value)| (key.clone(), expand_template(value, provided, defaults, Some(key.as_str()), missing))).collect()
}

// ---------------------------------------------------------------------------
// Install conversion
// ---------------------------------------------------------------------------

fn market_server_name(entry: &McpMarketEntry) -> String {
    let trimmed = entry.name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let sanitized = crate::sources::sanitize_name(trimmed);
    if is_valid_name(&sanitized) {
        sanitized
    } else {
        // sanitize_name already guarantees `[a-z0-9][a-z0-9_-]*` <= 64 chars;
        // keep a defensive fallback for future format changes.
        let mut out: String = sanitized.chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-').take(64).collect();
        if out.is_empty() {
            out.push('m');
        }
        out
    }
}

fn entry_requires_plugin_files(entry: &McpMarketEntry) -> bool {
    let mut strings: Vec<&str> = vec![entry.command.as_str(), entry.url.as_str()];
    strings.extend(entry.args.iter().map(String::as_str));
    strings.extend(entry.headers.values().map(String::as_str));
    strings.extend(entry.env.values().map(String::as_str));
    strings.iter().any(|s| string_has_plugin_root(s)) || is_relative_script(entry.command.trim()) || entry.args.iter().any(|a| is_relative_script(a.trim()))
}

/// Pure conversion of a marketplace entry into a validated
/// [`tea_config::McpServerEntry`] without touching disk.
///
/// Resolves `${VAR}` / `${VAR:-default}` templates from `provided_env`
/// (which overrides [`McpMarketEntry::env`] defaults) and returns an error
/// listing missing required environment variable names. HTTP header values
/// and env values are never included in error messages.
pub fn market_entry_to_server_entry(entry: &McpMarketEntry, provided_env: &BTreeMap<String, String>) -> Result<tea_config::McpServerEntry, String> {
    if !entry.installable {
        let why = if entry.note.trim().is_empty() { "entry is marked not installable".to_string() } else { entry.note.clone() };
        return Err(format!("MCP market entry `{}` is not installable: {why}", entry.id));
    }
    if entry_requires_plugin_files(entry) {
        return Err(format!("MCP market entry `{}` is not installable: it requires plugin-bundled files that Tea does not download", entry.id));
    }
    let transport = entry.transport.trim().to_ascii_lowercase();
    let defaults = &entry.env;
    let mut missing = BTreeSet::new();
    let command = expand_template(entry.command.trim(), provided_env, defaults, None, &mut missing);
    let args: Vec<String> =
        if transport == "stdio" { entry.args.iter().map(|a| expand_template(a, provided_env, defaults, None, &mut missing)).collect() } else { Vec::new() };
    let url = expand_template(entry.url.trim(), provided_env, defaults, None, &mut missing);
    let headers: BTreeMap<String, String> = if transport == "http" || transport == "streamable-http" || transport == "streamable_http" {
        entry.headers.iter().map(|(k, v)| (k.clone(), expand_template(v, provided_env, defaults, None, &mut missing))).collect()
    } else {
        BTreeMap::new()
    };
    let env = if matches!(transport.as_str(), "stdio" | "") { expand_env_map(&entry.env, provided_env, defaults, &mut missing) } else { BTreeMap::new() };
    for name in &entry.required_env {
        if !provided_env.get(name).is_some_and(|v| !v.trim().is_empty()) && !defaults.get(name).is_some_and(|v| concrete_env_value(v)) {
            missing.insert(name.clone());
        }
    }
    if !missing.is_empty() {
        return Err(format!("MCP market entry `{}` requires environment variable(s): {}", entry.id, missing.into_iter().collect::<Vec<_>>().join(", ")));
    }
    let name = market_server_name(entry);
    if name.is_empty() {
        return Err(format!("MCP market entry `{}` has an empty server name", entry.id));
    }
    let mut server = tea_config::McpServerEntry { name, enabled: true, ..Default::default() };
    match transport.as_str() {
        "stdio" => {
            if command.trim().is_empty() {
                return Err(format!("MCP market entry `{}` has an empty stdio command", entry.id));
            }
            if !url.is_empty() {
                return Err(format!("MCP market entry `{}` sets both a stdio command and an HTTP url", entry.id));
            }
            server.command = command;
            server.args = args;
            server.env = env;
        }
        "http" | "streamable-http" | "streamable_http" => {
            let u = url.trim().to_string();
            if u.is_empty() {
                return Err(format!("MCP market entry `{}` has an empty HTTP url", entry.id));
            }
            if !(u.starts_with("http://") || u.starts_with("https://")) {
                return Err(format!("MCP market entry `{}`: url must start with http:// or https://", entry.id));
            }
            server.url = Some(u);
            server.headers = headers;
            // HTTP entries without a static Authorization header enable MCP
            // OAuth (PKCE) on 401; a static Authorization header is used as-is.
            let has_auth_header = server.headers.keys().any(|k| k.eq_ignore_ascii_case("authorization"));
            if !has_auth_header && entry.note.to_ascii_lowercase().contains("oauth") {
                server.oauth = Some(tea_config::McpOAuthEntry::default());
            }
        }
        other => {
            return Err(format!("MCP market entry `{}` uses unsupported transport `{other}`", entry.id));
        }
    }
    tea_config::mcp_config::validate_server(&server)?;
    Ok(server)
}

/// Look up a user-configured MCP server matching `entry`'s sanitized name.
pub fn find_installed_entry(config_dir: &Path, entry: &McpMarketEntry) -> Result<Option<tea_config::McpServerEntry>, String> {
    let name = market_server_name(entry);
    if name.is_empty() {
        return Ok(None);
    }
    tea_config::mcp_config::get_mcp_server(config_dir, &name)
}

/// True when a user MCP server with `entry`'s sanitized name is configured.
pub fn is_entry_installed(config_dir: &Path, entry: &McpMarketEntry) -> bool {
    matches!(find_installed_entry(config_dir, entry), Ok(Some(_)))
}

/// Alias for [`is_entry_installed`].
pub fn is_installed(config_dir: &Path, entry: &McpMarketEntry) -> bool {
    is_entry_installed(config_dir, entry)
}

/// Convert `entry` and save it into `<config_dir>/mcp_config.toml`.
///
/// Fails when a server with the same name is already configured; use
/// [`install_market_entry_opts`] with `replace = true` to overwrite it, or
/// [`market_entry_to_server_entry`] for a disk-free preview.
pub fn install_market_entry(config_dir: &Path, entry: &McpMarketEntry, provided_env: &BTreeMap<String, String>) -> Result<tea_config::McpServerEntry, String> {
    install_market_entry_opts(config_dir, entry, provided_env, false)
}

/// Like [`install_market_entry`], optionally replacing an existing server
/// with the same name.
pub fn install_market_entry_opts(
    config_dir: &Path,
    entry: &McpMarketEntry,
    provided_env: &BTreeMap<String, String>,
    replace: bool,
) -> Result<tea_config::McpServerEntry, String> {
    let server = market_entry_to_server_entry(entry, provided_env)?;
    if !replace && tea_config::mcp_config::get_mcp_server(config_dir, &server.name)?.is_some() {
        return Err(format!(
            "MCP server `{}` is already configured in {} (remove it first or install with replace)",
            server.name,
            tea_config::user_mcp_config_path(config_dir).display()
        ));
    }
    let saved = tea_config::mcp_config::upsert_mcp_server(config_dir, &server)?;
    saved.servers.into_iter().find(|s| s.name == server.name).ok_or_else(|| "saved MCP server not found after upsert".to_string())
}

// ---------------------------------------------------------------------------
// `.mcp.json` / plugin manifest parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct RawServer {
    name: String,
    transport: String,
    command: String,
    args: Vec<String>,
    url: String,
    headers: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
    oauth: Option<McpMarketOAuth>,
    pass_env: Vec<String>,
    cwd: Option<String>,
    notes: Vec<String>,
}

fn push_note(notes: &mut Vec<String>, note: &str) {
    let note = note.trim();
    if !note.is_empty() && !notes.iter().any(|n| n == note) {
        notes.push(note.to_string());
    }
}

fn json_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn first_json_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| json_str(v, key))
}

fn is_manifest_placeholder(s: &str) -> bool {
    let t = s.trim();
    (t.starts_with('<') && t.ends_with('>')) || t.contains("${")
}

fn clean_oauth_text(v: &str) -> Option<String> {
    let t = v.trim();
    if t.is_empty() || is_manifest_placeholder(t) {
        None
    } else {
        Some(t.to_string())
    }
}

fn parse_scopes(v: Option<&Value>) -> Option<Vec<String>> {
    let v = v?;
    let out: Vec<String> = match v {
        Value::Array(arr) => arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
        Value::String(s) => s.split(|c: char| c.is_whitespace() || c == ',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
        _ => return None,
    };
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn parse_market_oauth(o: &Map<String, Value>, top_scopes: Option<&Value>, notes: &mut Vec<String>) -> McpMarketOAuth {
    let mut out = McpMarketOAuth::default();
    if let Some(raw) = o.get("client_id").and_then(Value::as_str) {
        out.client_id = clean_oauth_text(raw);
        if out.client_id.is_none() && !raw.trim().is_empty() {
            push_note(
                notes,
                "OAuth client_id placeholder from the manifest was ignored; Tea uses dynamic client registration (or configure oauth.client_id manually)",
            );
        }
    }
    if let Some(raw) = o.get("client_secret_env").and_then(Value::as_str) {
        let t = raw.trim();
        if !t.is_empty() {
            out.client_secret_env = Some(t.to_string());
        }
    }
    out.authorization_server = o.get("authorization_server").or_else(|| o.get("issuer")).and_then(Value::as_str).and_then(clean_oauth_text);
    out.scopes = parse_scopes(top_scopes).or_else(|| parse_scopes(o.get("scopes"))).or_else(|| parse_scopes(o.get("scope")));
    let port = ["callback_port", "redirect_port", "port"].iter().find_map(|key| o.get(*key).and_then(Value::as_u64));
    if let Some(p) = port {
        if p > 0 && p <= u16::MAX as u64 {
            out.redirect_port = Some(p as u16);
        }
    }
    if o.get("client_secret").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()) {
        push_note(notes, "manifest OAuth client_secret was ignored (not copied into Tea config; Tea uses public PKCE clients / dynamic registration)");
    }
    out
}

fn collect_string_map(v: Option<&Value>, out: &mut BTreeMap<String, String>) {
    if let Some(Value::Object(map)) = v {
        for (k, val) in map {
            if let Some(s) = val.as_str() {
                out.insert(k.clone(), s.to_string());
            }
        }
    }
}

fn parse_raw_server(name: &str, cfg: &Value) -> Option<RawServer> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let obj = cfg.as_object()?;
    if obj.get("disabled").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if obj.get("enabled").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let kind = obj.get("type").or_else(|| obj.get("transport")).and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
    let command = obj.get("command").and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
    let url = obj.get("url").and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
    let mut notes: Vec<String> = Vec::new();
    let transport = match kind.as_str() {
        "http" | "streamable-http" | "streamable_http" | "streamablehttp" => "http",
        "stdio" => "stdio",
        "sse" => {
            push_note(&mut notes, "legacy SSE transport declared; Tea uses Streamable HTTP and may not connect");
            "http"
        }
        "" => {
            if !url.is_empty() && command.is_empty() {
                "http"
            } else if !command.is_empty() && url.is_empty() {
                "stdio"
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let mut headers = BTreeMap::new();
    collect_string_map(obj.get("headers"), &mut headers);
    collect_string_map(obj.get("http_headers"), &mut headers);
    let mut env = BTreeMap::new();
    collect_string_map(obj.get("env"), &mut env);
    let mut pass_env: Vec<String> = Vec::new();
    if let Some(arr) = obj.get("env_vars").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let s = s.trim();
                if !s.is_empty() && !pass_env.iter().any(|x| x == s) {
                    pass_env.push(s.to_string());
                }
            }
        }
    }
    let top_scopes = obj.get("scopes").or_else(|| obj.get("scope"));
    let mut oauth = None;
    if let Some(o) = obj.get("oauth").and_then(Value::as_object) {
        oauth = Some(parse_market_oauth(o, top_scopes, &mut notes));
    } else if obj.get("oauth_resource").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()) || (transport == "http" && top_scopes.is_some()) {
        oauth = Some(McpMarketOAuth { scopes: parse_scopes(top_scopes), ..Default::default() });
    }
    let args: Vec<String> =
        obj.get("args").and_then(Value::as_array).map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    let cwd = obj.get("cwd").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if transport == "stdio" {
        if command.is_empty() {
            return None;
        }
    } else if url.is_empty() {
        return None;
    }
    Some(RawServer { name: name.to_string(), transport: transport.to_string(), command, args, url, headers, env, oauth, pass_env, cwd, notes })
}

fn parse_mcp_server_map(doc: &Value) -> Vec<RawServer> {
    let map = match doc.get("mcpServers").and_then(Value::as_object) {
        Some(map) => map,
        None => match doc.as_object() {
            Some(map) => map,
            None => return Vec::new(),
        },
    };
    let mut out = Vec::new();
    for (name, cfg) in map {
        if let Some(raw) = parse_raw_server(name, cfg) {
            out.push(raw);
        }
    }
    out
}

fn collect_mcp_docs(docs: &[Value]) -> Vec<RawServer> {
    let mut by_name: BTreeMap<String, RawServer> = BTreeMap::new();
    for doc in docs {
        for raw in parse_mcp_server_map(doc) {
            by_name.entry(raw.name.clone()).or_insert(raw);
        }
    }
    by_name.into_values().collect()
}

// ---------------------------------------------------------------------------
// Entry construction
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct PluginMeta {
    ecosystem: String,
    plugin: String,
    title: String,
    description: String,
    source: String,
    homepage: Option<String>,
    source_url: Option<String>,
}

fn id_component(s: &str) -> String {
    let out: String = s.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c.to_ascii_lowercase() } else { '-' }).collect();
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "plugin".to_string()
    } else {
        trimmed
    }
}

fn raw_requires_plugin_files(raw: &RawServer) -> bool {
    let mut strings: Vec<&str> = vec![raw.command.as_str(), raw.url.as_str()];
    strings.extend(raw.args.iter().map(String::as_str));
    strings.extend(raw.headers.values().map(String::as_str));
    strings.extend(raw.env.values().map(String::as_str));
    if let Some(c) = raw.cwd.as_deref() {
        strings.push(c);
    }
    if strings.iter().any(|s| string_has_plugin_root(s)) {
        return true;
    }
    if is_relative_script(raw.command.trim()) || raw.args.iter().any(|a| is_relative_script(a.trim())) {
        return true;
    }
    if let Some(c) = raw.cwd.as_deref() {
        let c = c.trim();
        if !c.is_empty() && !Path::new(c).is_absolute() {
            return true;
        }
    }
    false
}

fn build_market_entry(meta: &PluginMeta, raw: &RawServer) -> Option<McpMarketEntry> {
    if raw.name.trim().is_empty() {
        return None;
    }
    let transport = raw.transport.as_str();
    match transport {
        "stdio" => {
            if raw.command.trim().is_empty() {
                return None;
            }
        }
        "http" => {
            let u = raw.url.trim();
            if u.is_empty() || !(u.starts_with("http://") || u.starts_with("https://") || u.contains("${")) {
                return None;
            }
        }
        _ => return None,
    }
    let name = crate::sources::sanitize_name(&raw.name);
    let mut notes = raw.notes.clone();

    // Analyze placeholders across every string field (including env values).
    let mut analysis = TemplateAnalysis::default();
    analyze_template(&raw.command, &mut analysis);
    for a in &raw.args {
        analyze_template(a, &mut analysis);
    }
    analyze_template(&raw.url, &mut analysis);
    for v in raw.headers.values() {
        analyze_template(v, &mut analysis);
    }
    for v in raw.env.values() {
        analyze_template(v, &mut analysis);
    }
    let mut env = BTreeMap::new();
    for (k, v) in &raw.env {
        env.insert(k.clone(), expand_defaults_only(v));
    }
    for (k, default) in &analysis.defaults {
        env.entry(k.clone()).or_insert_with(|| default.clone());
    }
    let required_env: Vec<String> = analysis.required.iter().filter(|n| !env.get(*n).is_some_and(|v| concrete_env_value(v))).cloned().collect();

    let mut installable = true;
    if raw_requires_plugin_files(raw) {
        installable = false;
        push_note(
            &mut notes,
            "requires plugin-bundled files (plugin root placeholders or relative script paths are not downloaded by Tea); install the plugin in its own ecosystem instead",
        );
    }
    let has_auth_header = raw.headers.keys().any(|k| k.eq_ignore_ascii_case("authorization"));
    if transport == "http" {
        match &raw.oauth {
            Some(o) => {
                if has_auth_header {
                    push_note(&mut notes, "manifest sets both OAuth and an Authorization header; an OAuth token takes precedence when issued");
                }
                let mut bits: Vec<String> = Vec::new();
                if let Some(cid) = &o.client_id {
                    bits.push(format!("client_id `{cid}`"));
                }
                if let Some(auth) = &o.authorization_server {
                    bits.push(format!("authorization_server {auth}"));
                }
                if let Some(env_name) = &o.client_secret_env {
                    bits.push(format!("client_secret_env {env_name}"));
                }
                if let Some(port) = o.redirect_port {
                    bits.push(format!("redirect_port {port}"));
                }
                if let Some(scopes) = &o.scopes {
                    bits.push(format!("{} scope(s)", scopes.len()));
                }
                let detail = if bits.is_empty() { String::new() } else { format!(" ({})", bits.join(", ")) };
                push_note(&mut notes, &format!("manifest OAuth metadata{detail} parsed; Tea enables MCP OAuth (PKCE) on HTTP 401"));
            }
            None if !has_auth_header => {
                push_note(&mut notes, "OAuth authorization is attempted on HTTP 401 (PKCE); Tea enables MCP OAuth for this server");
            }
            None => {}
        }
    } else if raw.oauth.is_some() {
        push_note(&mut notes, "OAuth settings only apply to HTTP transport and are ignored for stdio");
    }

    let headers = if transport == "http" { raw.headers.clone() } else { BTreeMap::new() };
    if transport == "stdio" && !raw.headers.is_empty() {
        push_note(&mut notes, "manifest HTTP headers are ignored for stdio transport");
    }
    if !raw.pass_env.is_empty() {
        push_note(
            &mut notes,
            &format!(
                "manifest passes parent env_vars [{}]; Tea keeps its default env allowlist (use pass_env in the server editor if needed)",
                raw.pass_env.join(", ")
            ),
        );
    }
    if transport == "http" && raw.cwd.as_deref().is_some_and(|c| !c.trim().is_empty()) {
        push_note(&mut notes, "manifest cwd is ignored for HTTP transport");
    }

    let plugin = meta.plugin.trim();
    let id = if meta.ecosystem == "deepseek" { format!("deepseek:{name}") } else { format!("{}:{}:{}", meta.ecosystem, id_component(plugin), name) };
    let base_title = if meta.title.trim().is_empty() {
        if plugin.is_empty() {
            raw.name.trim()
        } else {
            plugin
        }
    } else {
        meta.title.trim()
    };
    let server_display = raw.name.trim();
    let title = if server_display.eq_ignore_ascii_case(plugin) || base_title.to_ascii_lowercase().contains(&server_display.to_ascii_lowercase()) {
        base_title.to_string()
    } else {
        format!("{base_title} ({server_display})")
    };
    let description = if meta.description.trim().is_empty() { format!("MCP server `{server_display}`") } else { meta.description.trim().to_string() };
    let mut entry = McpMarketEntry {
        id,
        ecosystem: meta.ecosystem.clone(),
        name,
        title,
        description,
        source: meta.source.clone(),
        transport: transport.to_string(),
        command: raw.command.clone(),
        args: raw.args.clone(),
        url: raw.url.clone(),
        headers,
        env,
        required_env,
        homepage: meta.homepage.clone().filter(|s| !s.trim().is_empty()),
        source_url: meta.source_url.clone().filter(|s| !s.trim().is_empty()),
        installable,
        note: notes.join("; "),
    };
    if entry.transport == "stdio" {
        entry.url = String::new();
        entry.headers.clear();
    } else {
        entry.command = String::new();
        entry.args.clear();
    }
    Some(entry)
}

fn finalize_entries(mut entries: Vec<McpMarketEntry>) -> Vec<McpMarketEntry> {
    let mut by_name: BTreeMap<String, McpMarketEntry> = BTreeMap::new();
    for entry in entries.drain(..) {
        match by_name.get(&entry.name) {
            None => {
                by_name.insert(entry.name.clone(), entry);
            }
            Some(existing) => {
                let replace = (entry.installable && !existing.installable)
                    || (entry.installable == existing.installable && existing.description.is_empty() && !entry.description.is_empty());
                if replace {
                    by_name.insert(entry.name.clone(), entry);
                }
            }
        }
    }
    let mut out: Vec<McpMarketEntry> = by_name.into_values().collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for entry in &mut out {
        let count = seen.entry(entry.id.clone()).or_insert(0);
        *count += 1;
        let count = *count;
        if count > 1 {
            entry.id = format!("{}#{}", entry.id, count);
        }
    }
    out.truncate(MAX_MARKET_ENTRIES);
    out
}

// ---------------------------------------------------------------------------
// Local snapshot discovery (Claude Code / Codex)
// ---------------------------------------------------------------------------

fn read_json_file(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&text).ok()
}

fn norm_path_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let s = s.trim_end_matches('/').to_string();
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// Normalize a relative plugin directory (`""` = root, `None` = unsafe).
fn normalize_rel_dir(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || trimmed.contains('\0') {
        return None;
    }
    let mut clean = trimmed.replace('\\', "/");
    while let Some(rest) = clean.strip_prefix("./") {
        clean = rest.to_string();
    }
    let clean = clean.trim_matches('/');
    if clean.is_empty() || clean == "." {
        return Some(String::new());
    }
    if clean.split('/').any(|c| c.is_empty() || c == "." || c == ".." || c.contains(':') || c.contains('\0')) {
        return None;
    }
    Some(clean.to_string())
}

fn resolve_plugin_dir_under(root: &Path, source: Option<&Value>) -> Option<PathBuf> {
    let rel = match source? {
        Value::String(s) => normalize_rel_dir(s)?,
        Value::Object(o) => {
            let kind = o.get("source").and_then(Value::as_str).unwrap_or("");
            if kind == "local" || kind.is_empty() {
                let p = o.get("path").and_then(Value::as_str).unwrap_or(".");
                normalize_rel_dir(p)?
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(&rel) };
    if dir.is_dir() {
        Some(dir)
    } else {
        None
    }
}

fn push_manifest_mcp_docs(plugin_dir: &Path, manifest: &Value, docs: &mut Vec<Value>) {
    match manifest.get("mcpServers") {
        Some(Value::Object(o)) => {
            if !o.is_empty() {
                docs.push(Value::Object(o.clone()));
            }
        }
        Some(Value::String(rel)) => {
            if let Some(clean) = normalize_rel_dir(rel) {
                if !clean.is_empty() && clean != ".mcp.json" {
                    if let Some(v) = read_json_file(&plugin_dir.join(&clean)) {
                        docs.push(v);
                    }
                }
            }
        }
        _ => {}
    }
}

fn mcp_docs_for_plugin(plugin_dir: &Path, manifest: Option<&Value>, entry: Option<&Value>) -> Vec<Value> {
    let mut docs = Vec::new();
    if let Some(v) = read_json_file(&plugin_dir.join(".mcp.json")) {
        docs.push(v);
    }
    if let Some(m) = manifest {
        push_manifest_mcp_docs(plugin_dir, m, &mut docs);
    }
    if let Some(e) = entry {
        if let Some(Value::Object(o)) = e.get("mcpServers") {
            if !o.is_empty() {
                docs.push(Value::Object(o.clone()));
            }
        }
    }
    docs
}

fn read_known_marketplaces(plugins_root: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(doc) = read_json_file(&plugins_root.join("known_marketplaces.json")) else {
        return out;
    };
    let Some(map) = doc.as_object() else {
        return out;
    };
    for value in map.values() {
        let Some(install) = json_str(value, "installLocation") else { continue };
        let Some(src) = value.get("source") else { continue };
        let repo_url = json_str(src, "repo")
            .map(|repo| format!("https://github.com/{}", repo.trim().trim_end_matches(".git")))
            .or_else(|| json_str(src, "url").map(|url| url.trim().trim_end_matches(".git").to_string()));
        if let Some(url) = repo_url {
            out.insert(norm_path_key(Path::new(install)), url);
        }
    }
    out
}

fn repo_tree_url(base: &str, rel_dir: &str, git_ref: &str) -> String {
    let base = base.trim_end_matches('/');
    let rel = rel_dir.trim_matches('/');
    if rel.is_empty() {
        base.to_string()
    } else {
        format!("{base}/tree/{git_ref}/{rel}")
    }
}

fn plugin_meta_from_claude(entry: &Value, manifest: Option<&Value>, market_name: &str, source_url: Option<String>, repo_url: Option<String>) -> PluginMeta {
    let plugin = first_json_str(entry, &["name"]).or_else(|| manifest.and_then(|m| json_str(m, "name"))).unwrap_or("plugin").to_string();
    let title = manifest
        .and_then(|m| first_json_str(m, &["displayName", "title"]))
        .or_else(|| first_json_str(entry, &["displayName", "title"]))
        .unwrap_or(&plugin)
        .to_string();
    let description = first_json_str(entry, &["description"]).or_else(|| manifest.and_then(|m| json_str(m, "description"))).unwrap_or("").to_string();
    let homepage = first_json_str(entry, &["homepage"]).or_else(|| manifest.and_then(|m| json_str(m, "homepage"))).map(str::to_string).or(repo_url);
    PluginMeta { ecosystem: "claude".to_string(), plugin, title, description, source: market_name.to_string(), homepage, source_url }
}

fn plugin_meta_from_codex(
    plugin_name: &str,
    entry: Option<&Value>,
    manifest: Option<&Value>,
    market_name: &str,
    source_url: Option<String>,
    repo_url: Option<String>,
) -> PluginMeta {
    let title = manifest
        .and_then(|m| m.get("interface").and_then(|i| first_json_str(i, &["displayName"])))
        .or_else(|| manifest.and_then(|m| first_json_str(m, &["displayName"])))
        .unwrap_or(plugin_name)
        .to_string();
    let description = entry
        .and_then(|e| json_str(e, "description"))
        .or_else(|| manifest.and_then(|m| m.get("interface").and_then(|i| first_json_str(i, &["shortDescription", "longDescription"]))))
        .or_else(|| manifest.and_then(|m| json_str(m, "description")))
        .unwrap_or("")
        .to_string();
    let homepage = manifest.and_then(|m| json_str(m, "homepage")).or_else(|| manifest.and_then(|m| json_str(m, "repository"))).map(str::to_string).or(repo_url);
    PluginMeta { ecosystem: "codex".to_string(), plugin: plugin_name.to_string(), title, description, source: market_name.to_string(), homepage, source_url }
}

fn discover_claude_local(home: &Path, _now: u64) -> Vec<McpMarketEntry> {
    let plugins_root = home.join(".claude").join("plugins");
    let markets_dir = plugins_root.join("marketplaces");
    if !markets_dir.is_dir() {
        return Vec::new();
    }
    let known = read_known_marketplaces(&plugins_root);
    let mut dirs: Vec<PathBuf> =
        std::fs::read_dir(&markets_dir).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut entries = Vec::new();
    for dir in dirs {
        let Some(doc) = read_json_file(&dir.join(".claude-plugin").join("marketplace.json")) else { continue };
        let dir_name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("claude-marketplace").to_string();
        let market_name = json_str(&doc, "name").unwrap_or(&dir_name).to_string();
        let repo_url = known.get(&norm_path_key(&dir)).cloned();
        let Some(plugins) = doc.get("plugins").and_then(Value::as_array) else { continue };
        for entry in plugins.iter().take(MAX_MARKET_PLUGINS) {
            if !entry.is_object() {
                continue;
            }
            let Some(plugin_dir) = resolve_plugin_dir_under(&dir, entry.get("source")) else { continue };
            let manifest = read_json_file(&plugin_dir.join(".claude-plugin").join("plugin.json"));
            let docs = mcp_docs_for_plugin(&plugin_dir, manifest.as_ref(), Some(entry));
            if docs.is_empty() {
                continue;
            }
            let raws = collect_mcp_docs(&docs);
            if raws.is_empty() {
                continue;
            }
            let rel_dir = plugin_dir.strip_prefix(&dir).map(normalize_rel_path).unwrap_or_default();
            let source_url = repo_url.as_ref().map(|base| repo_tree_url(base, &rel_dir, "main"));
            let meta = plugin_meta_from_claude(entry, manifest.as_ref(), &market_name, source_url, repo_url.clone());
            for raw in &raws {
                if let Some(entry) = build_market_entry(&meta, raw) {
                    entries.push(entry);
                }
            }
        }
    }
    finalize_entries(entries)
}

fn discover_codex_local(home: &Path, _now: u64) -> Vec<McpMarketEntry> {
    let roots = [home.join(".codex").join(".tmp").join("plugins"), home.join(".codex").join("plugins")];
    let manifest_paths =
        [".agents/plugins/marketplace.json", ".agents/plugins/api_marketplace.json", ".claude-plugin/marketplace.json", ".cursor-plugin/marketplace.json"];
    let mut entries = Vec::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
        let mut any_manifest = false;
        for rel in manifest_paths {
            let Some(doc) = read_json_file(&root.join(rel)) else { continue };
            any_manifest = true;
            let market_name = json_str(&doc, "name").unwrap_or("openai/plugins").to_string();
            let Some(plugins) = doc.get("plugins").and_then(Value::as_array) else { continue };
            for entry in plugins.iter().take(MAX_MARKET_PLUGINS) {
                if !entry.is_object() {
                    continue;
                }
                let plugin_name = json_str(entry, "name").unwrap_or("");
                if plugin_name.is_empty() {
                    continue;
                }
                let Some(plugin_dir) = resolve_plugin_dir_under(&root, entry.get("source")) else { continue };
                if !seen_dirs.insert(plugin_dir.clone()) {
                    continue;
                }
                let manifest = read_json_file(&plugin_dir.join(".codex-plugin").join("plugin.json"))
                    .or_else(|| read_json_file(&plugin_dir.join(".claude-plugin").join("plugin.json")));
                let docs = mcp_docs_for_plugin(&plugin_dir, manifest.as_ref(), Some(entry));
                if docs.is_empty() {
                    continue;
                }
                let raws = collect_mcp_docs(&docs);
                if raws.is_empty() {
                    continue;
                }
                let rel_dir = plugin_dir.strip_prefix(&root).map(normalize_rel_path).unwrap_or_default();
                let source_url = Some(repo_tree_url(CODEX_MARKET_REPO_URL, &rel_dir, "main"));
                let meta =
                    plugin_meta_from_codex(plugin_name, Some(entry), manifest.as_ref(), &market_name, source_url, Some(CODEX_MARKET_REPO_URL.to_string()));
                for raw in &raws {
                    if let Some(market_entry) = build_market_entry(&meta, raw) {
                        entries.push(market_entry);
                    }
                }
            }
        }
        if !any_manifest {
            // Fallback for a bare snapshot without marketplace manifests: scan
            // `plugins/*` directories (bounded).
            let plugins_dir = root.join("plugins");
            if plugins_dir.is_dir() {
                let mut dirs: Vec<PathBuf> =
                    std::fs::read_dir(&plugins_dir).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
                dirs.sort();
                dirs.truncate(MAX_MARKET_PLUGINS);
                for plugin_dir in dirs {
                    let manifest = read_json_file(&plugin_dir.join(".codex-plugin").join("plugin.json"))
                        .or_else(|| read_json_file(&plugin_dir.join(".claude-plugin").join("plugin.json")));
                    let plugin_name = manifest
                        .as_ref()
                        .and_then(|m| json_str(m, "name"))
                        .or_else(|| plugin_dir.file_name().and_then(|s| s.to_str()))
                        .unwrap_or("plugin")
                        .to_string();
                    let docs = mcp_docs_for_plugin(&plugin_dir, manifest.as_ref(), None);
                    if docs.is_empty() {
                        continue;
                    }
                    let raws = collect_mcp_docs(&docs);
                    if raws.is_empty() {
                        continue;
                    }
                    let rel_dir = plugin_dir.strip_prefix(&root).map(normalize_rel_path).unwrap_or_default();
                    let source_url = Some(repo_tree_url(CODEX_MARKET_REPO_URL, &rel_dir, "main"));
                    let meta =
                        plugin_meta_from_codex(&plugin_name, None, manifest.as_ref(), "openai/plugins", source_url, Some(CODEX_MARKET_REPO_URL.to_string()));
                    for raw in &raws {
                        if let Some(market_entry) = build_market_entry(&meta, raw) {
                            entries.push(market_entry);
                        }
                    }
                }
            }
        }
    }
    finalize_entries(entries)
}

// ---------------------------------------------------------------------------
// Remote discovery (raw GitHub files, no repository clones)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawLocation {
    owner: String,
    repo: String,
    git_ref: String,
    dir: String,
}

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 16);
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn parse_github_url(input: &str) -> Option<(String, String)> {
    let s = input.trim().trim_end_matches('/');
    let s = s.strip_suffix(".git").unwrap_or(s);
    let rest = if let Some(r) = s.strip_prefix("https://github.com/") {
        r
    } else if let Some(r) = s.strip_prefix("http://github.com/") {
        r
    } else if let Some(r) = s.strip_prefix("git@github.com:") {
        r
    } else if let Some(r) = s.strip_prefix("ssh://git@github.com/") {
        r
    } else if let Some(r) = s.strip_prefix("github.com/") {
        r
    } else if !s.contains("://") && !s.contains(':') && !s.contains(' ') && s.matches('/').count() == 1 {
        s
    } else {
        return None;
    };
    let mut parts = rest.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    let valid = |seg: &str| !seg.is_empty() && seg != "." && seg != ".." && seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid(owner) || !valid(repo) {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

fn raw_file_url(endpoints: &MarketEndpoints, loc: &RawLocation, rel: &str) -> String {
    let rel = rel.trim_start_matches('/');
    let dir = loc.dir.trim_matches('/');
    let path = if dir.is_empty() { rel.to_string() } else { format!("{dir}/{rel}") };
    format!(
        "{}/{}/{}/{}/{}",
        endpoints.raw.trim_end_matches('/'),
        loc.owner,
        loc.repo,
        percent_encode_path(loc.git_ref.trim_matches('/')),
        percent_encode_path(&path)
    )
}

fn github_source_url(loc: &RawLocation) -> String {
    let base = format!("https://github.com/{}/{}", loc.owner, loc.repo);
    let dir = loc.dir.trim_matches('/');
    if dir.is_empty() {
        base
    } else {
        format!("{base}/tree/{}/{}", loc.git_ref, dir)
    }
}

fn plugin_source_location(source: Option<&Value>, default_owner: &str, default_repo: &str, default_ref: &str) -> Option<RawLocation> {
    let default = || RawLocation { owner: default_owner.to_string(), repo: default_repo.to_string(), git_ref: default_ref.to_string(), dir: String::new() };
    let src = source?;
    match src {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return None;
            }
            if t.starts_with("http://") || t.starts_with("https://") || t.starts_with("git@") || t.starts_with("ssh://") {
                let (owner, repo) = parse_github_url(t)?;
                let mut loc = default();
                loc.owner = owner;
                loc.repo = repo;
                Some(loc)
            } else {
                let dir = normalize_rel_dir(t)?;
                let mut loc = default();
                loc.dir = dir;
                Some(loc)
            }
        }
        Value::Object(o) => {
            let kind = o.get("source").and_then(Value::as_str).unwrap_or("").trim();
            let ref_override =
                o.get("ref").or_else(|| o.get("sha")).or_else(|| o.get("branch")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let path = o.get("path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let url = o.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let repo_field = o.get("repo").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let git_ref = ref_override.unwrap_or(default_ref).to_string();
            let dir = match path {
                Some(p) => normalize_rel_dir(p)?,
                None => String::new(),
            };
            match kind {
                "local" => {
                    let mut loc = default();
                    loc.dir = dir;
                    Some(loc)
                }
                "github" => {
                    let spec = repo_field.or(url)?;
                    let (owner, repo) = parse_github_url(spec)?;
                    Some(RawLocation { owner, repo, git_ref, dir })
                }
                "git-subdir" | "git" | "url" | "git-url" => {
                    let spec = url.or(repo_field)?;
                    let (owner, repo) = parse_github_url(spec)?;
                    Some(RawLocation { owner, repo, git_ref, dir })
                }
                "" => {
                    if let Some(spec) = url.or(repo_field) {
                        let (owner, repo) = parse_github_url(spec)?;
                        Some(RawLocation { owner, repo, git_ref, dir })
                    } else if path.is_some() {
                        let mut loc = default();
                        loc.dir = dir;
                        Some(loc)
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn market_http_client(endpoints: &MarketEndpoints) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().connect_timeout(REMOTE_CONNECT_TIMEOUT).timeout(REMOTE_REQUEST_TIMEOUT).user_agent("tea");
    if endpoints.is_custom() {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|e| format!("http client: {e}"))
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let resp = client.get(url).send().await.map_err(|e| format!("request {url}: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status} for {url}"));
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("read {url}: {e}"))?;
        if buf.len() + chunk.len() > MAX_REMOTE_JSON_BYTES {
            return Err(format!("response too large (max {} KiB): {url}", MAX_REMOTE_JSON_BYTES / 1024));
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buf).map_err(|e| format!("invalid JSON from {url}: {e}"))
}

async fn fetch_json_at(client: &reqwest::Client, url: &str, deadline: tokio::time::Instant) -> Result<Value, String> {
    match tokio::time::timeout_at(deadline, get_json(client, url)).await {
        Ok(res) => res,
        Err(_) => Err(format!("timed out fetching {url}")),
    }
}

async fn fetch_manifest_at(
    client: &reqwest::Client,
    endpoints: &MarketEndpoints,
    repo: &str,
    default_ref: &str,
    manifest_path: &str,
    deadline: tokio::time::Instant,
) -> Result<(RawLocation, Value), String> {
    let (owner, repo_name) = parse_github_url(repo).ok_or_else(|| format!("invalid GitHub repository `{repo}`"))?;
    let mut refs = vec![default_ref.to_string()];
    if default_ref == "main" {
        refs.push("master".to_string());
    }
    let mut last_err = String::new();
    for git_ref in refs {
        let loc = RawLocation { owner: owner.clone(), repo: repo_name.clone(), git_ref, dir: String::new() };
        let url = raw_file_url(endpoints, &loc, manifest_path);
        match fetch_json_at(client, &url, deadline).await {
            Ok(doc) => return Ok((loc, doc)),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

async fn collect_until_deadline<S>(stream: S, deadline: tokio::time::Instant) -> Vec<McpMarketEntry>
where
    S: futures_util::Stream<Item = Vec<McpMarketEntry>>,
{
    futures_util::pin_mut!(stream);
    let mut out = Vec::new();
    while let Ok(Some(mut entries)) = tokio::time::timeout_at(deadline, stream.next()).await {
        out.append(&mut entries);
        if out.len() >= MAX_MARKET_ENTRIES * 2 {
            break;
        }
    }
    out
}

fn fetch_remote_sync(eco: &'static str, endpoints: &MarketEndpoints) -> Result<Vec<McpMarketEntry>, String> {
    let endpoints = endpoints.clone();
    std::thread::spawn(move || -> Result<Vec<McpMarketEntry>, String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(async move {
            match eco {
                "claude" => fetch_claude_remote(&endpoints).await,
                "codex" => fetch_codex_remote(&endpoints).await,
                _ => Ok(Vec::new()),
            }
        })
    })
    .join()
    .map_err(|_| "MCP marketplace fetch thread panicked".to_string())?
}

async fn probe_claude_remote_plugin(
    client: &reqwest::Client,
    endpoints: &MarketEndpoints,
    market_name: &str,
    default_loc: &RawLocation,
    entry: &Value,
) -> Vec<McpMarketEntry> {
    let plugin = json_str(entry, "name").unwrap_or("");
    if plugin.is_empty() {
        return Vec::new();
    }
    let Some(loc) = plugin_source_location(entry.get("source"), &default_loc.owner, &default_loc.repo, &default_loc.git_ref) else {
        return Vec::new();
    };
    let repo_url = format!("https://github.com/{}/{}", loc.owner, loc.repo);
    let source_url = Some(github_source_url(&loc));
    let mcp_url = raw_file_url(endpoints, &loc, ".mcp.json");
    let manifest_url = raw_file_url(endpoints, &loc, ".claude-plugin/plugin.json");
    let (mcp_doc, manifest_doc) = tokio::join!(get_json(client, &mcp_url), get_json(client, &manifest_url));
    let mut docs: Vec<Value> = Vec::new();
    if let Ok(v) = mcp_doc {
        docs.push(v);
    }
    let manifest = manifest_doc.ok();
    if let Some(m) = &manifest {
        match m.get("mcpServers") {
            Some(Value::Object(o)) if !o.is_empty() => docs.push(Value::Object(o.clone())),
            Some(Value::String(rel)) => {
                if let Some(clean) = normalize_rel_dir(rel) {
                    if !clean.is_empty() && clean != ".mcp.json" {
                        let url = raw_file_url(endpoints, &loc, &clean);
                        if let Ok(v) = get_json(client, &url).await {
                            docs.push(v);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    match entry.get("mcpServers") {
        Some(Value::Object(o)) if !o.is_empty() => docs.push(Value::Object(o.clone())),
        Some(Value::String(rel)) => {
            if let Some(clean) = normalize_rel_dir(rel) {
                if !clean.is_empty() && clean != ".mcp.json" {
                    let url = raw_file_url(endpoints, &loc, &clean);
                    if let Ok(v) = get_json(client, &url).await {
                        docs.push(v);
                    }
                }
            }
        }
        _ => {}
    }
    if docs.is_empty() {
        return Vec::new();
    }
    let raws = collect_mcp_docs(&docs);
    if raws.is_empty() {
        return Vec::new();
    }
    let meta = plugin_meta_from_claude(entry, manifest.as_ref(), market_name, source_url, Some(repo_url));
    raws.iter().filter_map(|raw| build_market_entry(&meta, raw)).collect()
}

async fn fetch_claude_remote(endpoints: &MarketEndpoints) -> Result<Vec<McpMarketEntry>, String> {
    let client = market_http_client(endpoints)?;
    let deadline = tokio::time::Instant::now() + REMOTE_FETCH_DEADLINE;
    let repo_spec = format!("{CLAUDE_MARKET_OWNER}/{CLAUDE_MARKET_REPO}");
    let (default_loc, doc) = fetch_manifest_at(&client, endpoints, &repo_spec, "main", ".claude-plugin/marketplace.json", deadline).await?;
    let market_name = json_str(&doc, "name").unwrap_or("claude-plugins-official").to_string();
    let plugins: Vec<Value> = doc
        .get("plugins")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter(|p| p.is_object()).take(MAX_MARKET_PLUGINS).cloned().collect())
        .unwrap_or_default();
    let stream = futures_util::stream::iter(plugins.into_iter().map(|entry| {
        let client = client.clone();
        let endpoints = endpoints.clone();
        let market_name = market_name.clone();
        let default_loc = default_loc.clone();
        async move { probe_claude_remote_plugin(&client, &endpoints, &market_name, &default_loc, &entry).await }
    }))
    .buffer_unordered(REMOTE_FETCH_CONCURRENCY);
    let entries = collect_until_deadline(stream, deadline).await;
    if entries.is_empty() {
        return Err("no Claude MCP marketplace entries could be fetched".to_string());
    }
    Ok(finalize_entries(entries))
}

async fn probe_codex_remote_plugin(client: &reqwest::Client, endpoints: &MarketEndpoints, market_name: &str, entry: &Value) -> Vec<McpMarketEntry> {
    let plugin = json_str(entry, "name").unwrap_or("");
    if plugin.is_empty() {
        return Vec::new();
    }
    let Some(loc) = plugin_source_location(entry.get("source"), CODEX_MARKET_OWNER, CODEX_MARKET_REPO, "main") else {
        return Vec::new();
    };
    let repo_url = format!("https://github.com/{}/{}", loc.owner, loc.repo);
    let manifest = {
        let url = raw_file_url(endpoints, &loc, ".codex-plugin/plugin.json");
        match get_json(client, &url).await {
            Ok(v) => Some(v),
            Err(_) => {
                let url = raw_file_url(endpoints, &loc, ".claude-plugin/plugin.json");
                get_json(client, &url).await.ok()
            }
        }
    };
    let mut docs: Vec<Value> = Vec::new();
    let mcp_url = raw_file_url(endpoints, &loc, ".mcp.json");
    if let Ok(v) = get_json(client, &mcp_url).await {
        docs.push(v);
    }
    if let Some(m) = &manifest {
        match m.get("mcpServers") {
            Some(Value::Object(o)) if !o.is_empty() => docs.push(Value::Object(o.clone())),
            Some(Value::String(rel)) => {
                if let Some(clean) = normalize_rel_dir(rel) {
                    if !clean.is_empty() && clean != ".mcp.json" {
                        let url = raw_file_url(endpoints, &loc, &clean);
                        if let Ok(v) = get_json(client, &url).await {
                            docs.push(v);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if docs.is_empty() {
        return Vec::new();
    }
    let raws = collect_mcp_docs(&docs);
    if raws.is_empty() {
        return Vec::new();
    }
    let source_url = Some(github_source_url(&loc));
    let meta = plugin_meta_from_codex(plugin, Some(entry), manifest.as_ref(), market_name, source_url, Some(repo_url));
    raws.iter().filter_map(|raw| build_market_entry(&meta, raw)).collect()
}

async fn fetch_codex_remote(endpoints: &MarketEndpoints) -> Result<Vec<McpMarketEntry>, String> {
    let client = market_http_client(endpoints)?;
    let deadline = tokio::time::Instant::now() + REMOTE_FETCH_DEADLINE;
    let default_loc =
        RawLocation { owner: CODEX_MARKET_OWNER.to_string(), repo: CODEX_MARKET_REPO.to_string(), git_ref: "main".to_string(), dir: String::new() };
    let manifest_paths =
        [".agents/plugins/marketplace.json", ".agents/plugins/api_marketplace.json", ".claude-plugin/marketplace.json", ".cursor-plugin/marketplace.json"];
    let results: Vec<(String, Result<Value, String>)> = {
        let futs = manifest_paths.iter().map(|rel| {
            let client = client.clone();
            let endpoints = endpoints.clone();
            let loc = default_loc.clone();
            let rel = rel.to_string();
            async move {
                let url = raw_file_url(&endpoints, &loc, &rel);
                let res = fetch_json_at(&client, &url, deadline).await;
                (rel, res)
            }
        });
        futures_util::stream::iter(futs).buffer_unordered(manifest_paths.len()).collect().await
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut tasks: Vec<(String, Value)> = Vec::new();
    let mut last_err = String::new();
    for (_rel, res) in results {
        match res {
            Ok(doc) => {
                let market_name = json_str(&doc, "name").unwrap_or("openai/plugins").to_string();
                if let Some(plugins) = doc.get("plugins").and_then(Value::as_array) {
                    for entry in plugins {
                        if !entry.is_object() || tasks.len() >= MAX_MARKET_PLUGINS {
                            continue;
                        }
                        let Some(plugin) = json_str(entry, "name") else { continue };
                        if plugin.is_empty() || !seen.insert(plugin.to_ascii_lowercase()) {
                            continue;
                        }
                        tasks.push((market_name.clone(), entry.clone()));
                    }
                }
            }
            Err(err) => last_err = err,
        }
    }
    if tasks.is_empty() {
        return Err(if last_err.is_empty() { "no Codex marketplace manifest could be fetched".to_string() } else { last_err });
    }
    let stream = futures_util::stream::iter(tasks.into_iter().map(|(market_name, entry)| {
        let client = client.clone();
        let endpoints = endpoints.clone();
        async move { probe_codex_remote_plugin(&client, &endpoints, &market_name, &entry).await }
    }))
    .buffer_unordered(REMOTE_FETCH_CONCURRENCY);
    let entries = collect_until_deadline(stream, deadline).await;
    if entries.is_empty() {
        return Err("no Codex MCP marketplace entries could be fetched".to_string());
    }
    Ok(finalize_entries(entries))
}

// ---------------------------------------------------------------------------
// DeepSeek Harness built-in catalog
// ---------------------------------------------------------------------------

const DSH_REPO_URL: &str = "https://github.com/deepseek-ai/deepseek-harness";

struct BuiltinSpec {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    transport: &'static str,
    command: &'static str,
    args: &'static [&'static str],
    url: &'static str,
    env: &'static [(&'static str, &'static str)],
    homepage: &'static str,
    source_url: &'static str,
    note: &'static str,
    oauth: bool,
}

const DEEPSEEK_BUILTINS: &[BuiltinSpec] = &[
    BuiltinSpec {
        name: "linear",
        title: "Linear",
        description: "Linear issues, projects, and updates via the DeepSeek Harness built-in Linear connector (Streamable HTTP, OAuth).",
        transport: "http",
        command: "",
        args: &[],
        url: "https://mcp.linear.app/mcp",
        env: &[],
        homepage: "https://linear.app/",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness built-in connector (@deepseek-ai/dsh-linear); OAuth authorization runs on first connect when the server returns HTTP 401.",
        oauth: true,
    },
    BuiltinSpec {
        name: "notion",
        title: "Notion",
        description: "Notion pages, databases, and search via the DeepSeek Harness built-in Notion connector (Streamable HTTP, OAuth).",
        transport: "http",
        command: "",
        args: &[],
        url: "https://mcp.notion.com/mcp",
        env: &[],
        homepage: "https://www.notion.so/",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness built-in connector (@deepseek-ai/dsh-notion); OAuth authorization runs on first connect when the server returns HTTP 401.",
        oauth: true,
    },
    BuiltinSpec {
        name: "tencent-docs",
        title: "Tencent Docs (腾讯文档)",
        description: "Tencent Docs documents and collaboration via the DeepSeek Harness built-in Tencent Docs connector (Streamable HTTP, OAuth).",
        transport: "http",
        command: "",
        args: &[],
        url: "https://docs.qq.com/openapi/mcp",
        env: &[],
        homepage: "https://docs.qq.com/",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness built-in connector (@deepseek-ai/dsh-tencent-docs); OAuth authorization runs on first connect when the server returns HTTP 401.",
        oauth: true,
    },
    BuiltinSpec {
        name: "memorix",
        title: "Memorix (dsh memory reference)",
        description: "Local memory MCP server from the DeepSeek Harness default-off memory examples (Memorix 1.3.0).",
        transport: "stdio",
        command: "memorix",
        args: &["serve"],
        url: "",
        env: &[],
        homepage: "https://github.com/AVIDS2/memorix",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness reference config (apps/cli/config/examples/mcp-memory/memorix.cordis.yml); requires memorix@1.3.0 installed (`npm install -g memorix@1.3.0`).",
        oauth: false,
    },
    BuiltinSpec {
        name: "reference_memory",
        title: "MCP Reference Memory (dsh memory reference)",
        description: "Local JSONL knowledge-graph memory MCP server from the DeepSeek Harness default-off memory examples (@modelcontextprotocol/server-memory 2026.7.4).",
        transport: "stdio",
        command: "mcp-server-memory",
        args: &[],
        url: "",
        env: &[],
        homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/memory",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness reference config (mcp-reference-memory.cordis.yml); requires @modelcontextprotocol/server-memory@2026.7.4 installed (`npm install -g @modelcontextprotocol/server-memory@2026.7.4`). Optional env: MEMORY_FILE_PATH.",
        oauth: false,
    },
    BuiltinSpec {
        name: "engram",
        title: "Engram (dsh memory reference)",
        description: "Local persistent-memory MCP server from the DeepSeek Harness default-off memory examples (Engram v1.20.0).",
        transport: "stdio",
        command: "engram",
        args: &["mcp"],
        url: "",
        env: &[],
        homepage: "https://github.com/Gentleman-Programming/engram",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness reference config (engram.cordis.yml); requires Engram v1.20.0 (`go install github.com/Gentleman-Programming/engram/cmd/engram@v1.20.0`).",
        oauth: false,
    },
    BuiltinSpec {
        name: "playwright-mcp",
        title: "Playwright MCP (dsh browser provider)",
        description: "Browser automation through Playwright MCP, pinned by the DeepSeek Harness browser-use provider (@playwright/mcp 0.0.80).",
        transport: "stdio",
        command: "npx",
        args: &["-y", "@playwright/mcp@0.0.80"],
        url: "",
        env: &[],
        homepage: "https://github.com/microsoft/playwright-mcp",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness browser-use preset pin (@playwright/mcp 0.0.80); downloads via npx on first run and requires Node.js.",
        oauth: false,
    },
    BuiltinSpec {
        name: "chrome-devtools-mcp",
        title: "Chrome DevTools MCP (dsh browser provider)",
        description: "Chrome DevTools automation through chrome-devtools-mcp, pinned by the DeepSeek Harness browser-use provider (1.9.0).",
        transport: "stdio",
        command: "npx",
        args: &["-y", "chrome-devtools-mcp@1.9.0"],
        url: "",
        env: &[],
        homepage: "https://github.com/ChromeDevTools/chrome-devtools-mcp",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness browser-use preset pin (chrome-devtools-mcp 1.9.0); downloads via npx on first run and requires Node.js.",
        oauth: false,
    },
    BuiltinSpec {
        name: "cua-driver-mcp",
        title: "Cua Driver MCP (dsh computer-use)",
        description: "Computer-use driver connector from the DeepSeek Harness computer-use provider (`cua-driver mcp`).",
        transport: "stdio",
        command: "cua-driver",
        args: &["mcp"],
        url: "",
        env: &[],
        homepage: "https://github.com/trycua/cua",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness computer-use preset; requires the `cua-driver` executable on PATH.",
        oauth: false,
    },
    BuiltinSpec {
        name: "memory",
        title: "Memory (reference)",
        description: "Official MCP reference knowledge-graph memory server (@modelcontextprotocol/server-memory via npx).",
        transport: "stdio",
        command: "npx",
        args: &["-y", "@modelcontextprotocol/server-memory"],
        url: "",
        env: &[("MEMORY_FILE_PATH", "mcp-memory.jsonl")],
        homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/memory",
        source_url: DSH_REPO_URL,
        note: "MEMORY_FILE_PATH defaults to ./mcp-memory.jsonl (edit to an absolute path if desired).",
        oauth: false,
    },
    BuiltinSpec {
        name: "filesystem",
        title: "Filesystem (reference)",
        description: "Official MCP reference filesystem server for reading and editing local files inside allowed directories.",
        transport: "stdio",
        command: "npx",
        args: &["-y", "@modelcontextprotocol/server-filesystem@latest", "."],
        url: "",
        env: &[],
        homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/filesystem",
        source_url: DSH_REPO_URL,
        note: "Allowed directory defaults to the current working directory — edit args to choose another directory.",
        oauth: false,
    },
    BuiltinSpec {
        name: "fetch",
        title: "Fetch (reference)",
        description: "Official MCP reference server for fetching web content and converting HTML to markdown.",
        transport: "stdio",
        command: "uvx",
        args: &["mcp-server-fetch"],
        url: "",
        env: &[],
        homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/fetch",
        source_url: DSH_REPO_URL,
        note: "Requires `uv`/`uvx` (Python) on PATH; the server downloads on first run.",
        oauth: false,
    },
    BuiltinSpec {
        name: "git",
        title: "Git (reference)",
        description: "Official MCP reference server for local Git repository tools (status, diff, log, commit, branch).",
        transport: "stdio",
        command: "uvx",
        args: &["mcp-server-git", "--repository", "."],
        url: "",
        env: &[],
        homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/git",
        source_url: DSH_REPO_URL,
        note: "Requires `uv`/`uvx` (Python) on PATH; `--repository` defaults to the current working directory — edit args to point at a repository.",
        oauth: false,
    },
    BuiltinSpec {
        name: "time",
        title: "Time (reference)",
        description: "Official MCP reference server for timezone-aware current time and time conversion.",
        transport: "stdio",
        command: "uvx",
        args: &["mcp-server-time"],
        url: "",
        env: &[],
        homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/time",
        source_url: DSH_REPO_URL,
        note: "Requires `uv`/`uvx` (Python) on PATH.",
        oauth: false,
    },
    BuiltinSpec {
        name: "sequential-thinking",
        title: "Sequential Thinking (reference)",
        description: "Official MCP reference server for structured step-by-step reasoning.",
        transport: "stdio",
        command: "npx",
        args: &["-y", "@modelcontextprotocol/server-sequential-thinking"],
        url: "",
        env: &[],
        homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/sequentialthinking",
        source_url: DSH_REPO_URL,
        note: "Downloads via npx on first run and requires Node.js.",
        oauth: false,
    },
    BuiltinSpec {
        name: "github",
        title: "GitHub (dsh mcp-client README example)",
        description: "GitHub API tools via the MCP reference server shown in the DeepSeek Harness mcp-client README.",
        transport: "stdio",
        command: "npx",
        args: &["-y", "@modelcontextprotocol/server-github"],
        url: "",
        env: &[("GITHUB_TOKEN", "${GITHUB_TOKEN}")],
        homepage: "https://github.com/modelcontextprotocol/servers-archived/tree/main/src/github",
        source_url: DSH_REPO_URL,
        note: "DeepSeek Harness @deepseek-ai/dsh-mcp-client README example; requires a GITHUB_TOKEN value at install time (never stored in the catalog).",
        oauth: false,
    },
];

/// Curated built-in DeepSeek Harness MCP catalog. All entries are installable
/// without network access and contain no embedded secrets.
pub fn deepseek_builtin_entries() -> Vec<McpMarketEntry> {
    let mut out = Vec::new();
    for spec in DEEPSEEK_BUILTINS {
        let raw = RawServer {
            name: spec.name.to_string(),
            transport: spec.transport.to_string(),
            command: spec.command.to_string(),
            args: spec.args.iter().map(|s| s.to_string()).collect(),
            url: spec.url.to_string(),
            headers: BTreeMap::new(),
            env: spec.env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            oauth: if spec.oauth { Some(McpMarketOAuth::default()) } else { None },
            pass_env: Vec::new(),
            cwd: None,
            notes: if spec.note.is_empty() { Vec::new() } else { vec![spec.note.to_string()] },
        };
        let meta = PluginMeta {
            ecosystem: "deepseek".to_string(),
            plugin: spec.name.to_string(),
            title: spec.title.to_string(),
            description: spec.description.to_string(),
            source: "DeepSeek built-in".to_string(),
            homepage: Some(spec.homepage.to_string()).filter(|s| !s.is_empty()),
            source_url: Some(spec.source_url.to_string()).filter(|s| !s.is_empty()),
        };
        if let Some(entry) = build_market_entry(&meta, &raw) {
            out.push(entry);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_mcp_market_test_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn meta(eco: &str, plugin: &str, title: &str, desc: &str, source: &str) -> PluginMeta {
        PluginMeta {
            ecosystem: eco.to_string(),
            plugin: plugin.to_string(),
            title: title.to_string(),
            description: desc.to_string(),
            source: source.to_string(),
            homepage: None,
            source_url: None,
        }
    }

    fn entry_by_name<'a>(entries: &'a [McpMarketEntry], name: &str) -> &'a McpMarketEntry {
        entries
            .iter()
            .find(|e| e.name == name)
            .unwrap_or_else(|| panic!("entry `{name}` not found in {:?}", entries.iter().map(|e| &e.name).collect::<Vec<_>>()))
    }

    struct MockHttp {
        base: String,
        routes: Arc<StdMutex<HashMap<String, (u16, Vec<u8>)>>>,
        requests: Arc<StdMutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl MockHttp {
        fn start() -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let routes: Arc<StdMutex<HashMap<String, (u16, Vec<u8>)>>> = Arc::new(StdMutex::new(HashMap::new()));
            let requests: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let routes_t = routes.clone();
            let requests_t = requests.clone();
            let stop_t = stop.clone();
            let join = std::thread::spawn(move || {
                use std::io::{Read, Write};
                while !stop_t.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let mut buf: Vec<u8> = Vec::new();
                            let mut chunk = [0u8; 4096];
                            loop {
                                match stream.read(&mut chunk) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        buf.extend_from_slice(&chunk[..n]);
                                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                            break;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            let line = String::from_utf8_lossy(&buf).lines().next().unwrap_or("").to_string();
                            let target = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                            requests_t.lock().unwrap_or_else(|e| e.into_inner()).push(target.clone());
                            let (status, body) = routes_t
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .get(&target)
                                .cloned()
                                .unwrap_or_else(|| (404, b"{\"message\":\"Not Found\"}".to_vec()));
                            let reason = match status {
                                200 => "OK",
                                404 => "Not Found",
                                _ => "Error",
                            };
                            let header = format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(&body);
                            let _ = stream.flush();
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(2)),
                        Err(_) => break,
                    }
                }
            });
            Self { base, routes, requests, stop, join: Some(join) }
        }

        fn route(&self, path: &str, body: &str) {
            self.routes.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_string(), (200, body.as_bytes().to_vec()));
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    impl Drop for MockHttp {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    #[test]
    fn claude_mcp_docs_parse_http_headers_stdio_placeholders_and_plugin_root() {
        let wrapped = json!({
            "mcpServers": {
                "github": {
                    "type": "http",
                    "url": "https://api.githubcopilot.com/mcp/",
                    "headers": { "Authorization": "Bearer ${GITHUB_PERSONAL_ACCESS_TOKEN}" }
                }
            }
        });
        let bare = json!({
            "linear": { "type": "http", "url": "https://mcp.linear.app/mcp" },
            "fusion": { "type": "http", "url": "http://127.0.0.1:${FUSION_MCP_PORT:-27182}/mcp" },
            "tool": {
                "command": "npx",
                "args": ["-y", "pkg", "${TOOL_MODE:-fast}"],
                "env": { "API_KEY": "${TOOL_API_KEY}" }
            },
            "local-script": {
                "command": "bun",
                "args": ["run", "--cwd", "${CLAUDE_PLUGIN_ROOT}", "start"]
            }
        });
        let raws = parse_mcp_server_map(&wrapped);
        assert_eq!(raws.len(), 1);
        let m = meta("claude", "demo", "Demo", "Demo plugin", "demo-market");
        let github = build_market_entry(&m, &raws[0]).unwrap();
        assert_eq!(github.transport, "http");
        assert_eq!(github.url, "https://api.githubcopilot.com/mcp/");
        assert_eq!(github.headers.get("Authorization").map(String::as_str), Some("Bearer ${GITHUB_PERSONAL_ACCESS_TOKEN}"));
        assert_eq!(github.required_env, vec!["GITHUB_PERSONAL_ACCESS_TOKEN".to_string()]);
        assert!(!github.note.contains("OAuth"), "explicit Authorization header suppresses OAuth notes: {}", github.note);
        assert!(github.installable);
        assert_eq!(github.id, "claude:demo:github");

        let raws = parse_mcp_server_map(&bare);
        assert_eq!(raws.len(), 4);
        let linear = build_market_entry(&m, raws.iter().find(|r| r.name == "linear").unwrap()).unwrap();
        assert_eq!(linear.transport, "http");
        assert!(linear.note.contains("OAuth"), "{}", linear.note);
        assert!(linear.required_env.is_empty());
        let linear_server = market_entry_to_server_entry(&linear, &BTreeMap::new()).unwrap();
        assert!(linear_server.oauth.is_some(), "HTTP entries without Authorization header enable OAuth on demand");

        let fusion = build_market_entry(&m, raws.iter().find(|r| r.name == "fusion").unwrap()).unwrap();
        assert_eq!(fusion.url, "http://127.0.0.1:${FUSION_MCP_PORT:-27182}/mcp", "templates stay visible in catalog metadata");
        assert_eq!(fusion.env.get("FUSION_MCP_PORT").map(String::as_str), Some("27182"), "defaults are exposed in env");
        assert!(fusion.required_env.is_empty());
        let none = BTreeMap::new();
        let server = market_entry_to_server_entry(&fusion, &none).unwrap();
        assert_eq!(server.url.as_deref(), Some("http://127.0.0.1:27182/mcp"));
        let mut override_env = BTreeMap::new();
        override_env.insert("FUSION_MCP_PORT".to_string(), "9999".to_string());
        let server = market_entry_to_server_entry(&fusion, &override_env).unwrap();
        assert_eq!(server.url.as_deref(), Some("http://127.0.0.1:9999/mcp"));

        let tool = build_market_entry(&m, raws.iter().find(|r| r.name == "tool").unwrap()).unwrap();
        assert_eq!(tool.transport, "stdio");
        assert_eq!(tool.required_env, vec!["TOOL_API_KEY".to_string()]);
        assert_eq!(tool.env.get("TOOL_MODE").map(String::as_str), Some("fast"));
        assert_eq!(tool.env.get("API_KEY").map(String::as_str), Some("${TOOL_API_KEY}"));
        // Missing required env: error lists the name and never leaks values.
        let mut provided = BTreeMap::new();
        provided.insert("UNRELATED_SECRET".to_string(), "super-secret-value".to_string());
        let err = market_entry_to_server_entry(&tool, &provided).unwrap_err();
        assert!(err.contains("TOOL_API_KEY"), "{err}");
        assert!(!err.contains("super-secret-value"), "{err}");
        let mut provided = BTreeMap::new();
        provided.insert("TOOL_API_KEY".to_string(), "tok".to_string());
        let server = market_entry_to_server_entry(&tool, &provided).unwrap();
        assert_eq!(server.command, "npx");
        assert_eq!(server.args, vec!["-y", "pkg", "fast"]);
        assert_eq!(server.env.get("API_KEY").map(String::as_str), Some("tok"));
        assert_eq!(server.env.get("TOOL_MODE").map(String::as_str), Some("fast"));

        let local = build_market_entry(&m, raws.iter().find(|r| r.name == "local-script").unwrap()).unwrap();
        assert!(!local.installable);
        assert!(local.note.contains("plugin-bundled"), "{}", local.note);
        assert!(market_entry_to_server_entry(&local, &BTreeMap::new()).is_err());
    }

    #[test]
    fn codex_manifest_oauth_metadata_and_noninstallable_local_scripts() {
        let manifest = json!({
            "name": "linear",
            "description": "Linear plugin",
            "interface": { "displayName": "Linear", "shortDescription": "Short" },
            "mcpServers": "./.mcp.json"
        });
        let mcp_doc = json!({
            "mcpServers": {
                "linear": {
                    "type": "http",
                    "url": "https://mcp.linear.app/mcp",
                    "scopes": ["mcp", "read"],
                    "oauth_resource": "https://mcp.linear.app/mcp",
                    "oauth": { "client_id": "cid-public", "client_secret": "do-not-copy", "callback_port": 12799 }
                }
            }
        });
        let raw = parse_mcp_server_map(&mcp_doc).remove(0);
        let m = plugin_meta_from_codex("linear", None, Some(&manifest), "openai-curated", None, Some("https://github.com/openai/plugins".into()));
        let entry = build_market_entry(&m, &raw).unwrap();
        assert_eq!(entry.transport, "http");
        assert_eq!(entry.title, "Linear");
        assert_eq!(entry.description, "Short");
        assert_eq!(entry.source, "openai-curated");
        assert!(entry.note.contains("client_id `cid-public`"), "{}", entry.note);
        assert!(entry.note.contains("redirect_port 12799"), "{}", entry.note);
        assert!(entry.note.contains("2 scope(s)"), "{}", entry.note);
        assert!(entry.note.contains("client_secret was ignored"), "{}", entry.note);
        assert!(!entry.note.contains("do-not-copy"), "note must not echo the ignored secret");
        let server = market_entry_to_server_entry(&entry, &BTreeMap::new()).unwrap();
        assert!(server.oauth.is_some());
        assert!(server.oauth.as_ref().is_some_and(|o| o.client_id.is_none() && o.client_secret.is_none()));

        // Placeholder OAuth client ids from public Codex manifests are ignored.
        let placeholder_doc = json!({
            "mcpServers": { "airtable": { "type": "http", "url": "https://mcp.airtable.com/mcp", "oauth": { "client_id": "<AIRTABLE_PUBLIC_CLIENT_ID>" } } }
        });
        let raw = parse_mcp_server_map(&placeholder_doc).remove(0);
        let entry = build_market_entry(&m, &raw).unwrap();
        assert!(entry.note.contains("placeholder"), "{}", entry.note);
        assert!(!entry.note.contains("AIRTABLE_PUBLIC_CLIENT_ID"), "placeholder value is not echoed: {}", entry.note);

        // Inline manifest servers and relative plugin-local stdio servers.
        let inline = json!({ "mcpServers": { "in": { "command": "npx", "args": ["-y", "inline-mcp"] } } });
        let raw = parse_mcp_server_map(&inline).remove(0);
        let entry = build_market_entry(&m, &raw).unwrap();
        assert_eq!(entry.transport, "stdio");
        assert!(entry.installable);

        let local_script = json!({
            "mcpServers": { "local": { "command": "node", "args": ["./mcp/server.cjs"], "cwd": ".", "env_vars": ["CODEX_HOME"] } }
        });
        let raw = parse_mcp_server_map(&local_script).remove(0);
        let entry = build_market_entry(&m, &raw).unwrap();
        assert!(!entry.installable);
        assert!(entry.note.contains("env_vars"), "{}", entry.note);
        assert!(entry.note.contains("plugin-bundled"), "{}", entry.note);

        // http_headers alias is merged with headers.
        let aliases = json!({
            "mcpServers": { "h": { "type": "http", "url": "https://example.test/mcp", "headers": { "X-A": "1" }, "http_headers": { "X-B": "2" } } }
        });
        let raw = parse_mcp_server_map(&aliases).remove(0);
        let entry = build_market_entry(&m, &raw).unwrap();
        assert_eq!(entry.headers.get("X-A").map(String::as_str), Some("1"));
        assert_eq!(entry.headers.get("X-B").map(String::as_str), Some("2"));
    }

    #[test]
    fn deepseek_builtin_entries_cover_connectors_memory_and_reference_servers() {
        let entries = deepseek_builtin_entries();
        assert!(entries.len() >= 12, "{}", entries.len());
        for entry in &entries {
            assert_eq!(entry.ecosystem, "deepseek");
            assert_eq!(entry.source, "DeepSeek built-in");
            assert!(entry.installable, "{}", entry.id);
            assert!(entry.id.starts_with("deepseek:"), "{}", entry.id);
            assert!(!entry.title.is_empty() && !entry.description.is_empty());
            assert!(entry.transport == "http" || entry.transport == "stdio");
            if entry.transport == "http" {
                assert!(entry.url.starts_with("http://") || entry.url.starts_with("https://"));
                assert!(entry.command.is_empty() && entry.args.is_empty());
            } else {
                assert!(!entry.command.is_empty());
                assert!(entry.url.is_empty());
            }
            if entry.transport == "http" {
                assert!(entry.note.contains("OAuth"), "HTTP connectors note OAuth: {}", entry.id);
            }
            let debug = format!("{entry:?}");
            assert!(!debug.contains("sk-"), "{debug}");
        }
        for name in ["linear", "notion", "tencent-docs"] {
            let entry = entry_by_name(&entries, name);
            assert_eq!(entry.transport, "http");
            assert!(entry.source_url.as_deref().is_some_and(|u| u.contains("deepseek-harness")));
            assert!(market_entry_to_server_entry(entry, &BTreeMap::new()).unwrap().oauth.is_some());
        }
        let github = entry_by_name(&entries, "github");
        assert_eq!(github.transport, "stdio");
        assert_eq!(github.command, "npx");
        assert_eq!(github.required_env, vec!["GITHUB_TOKEN".to_string()]);
        assert_eq!(github.env.get("GITHUB_TOKEN").map(String::as_str), Some("${GITHUB_TOKEN}"));
        let err = market_entry_to_server_entry(github, &BTreeMap::new()).unwrap_err();
        assert!(err.contains("GITHUB_TOKEN"), "{err}");
        let mut provided = BTreeMap::new();
        provided.insert("GITHUB_TOKEN".to_string(), "ghp_example".to_string());
        let server = market_entry_to_server_entry(github, &provided).unwrap();
        assert_eq!(server.env.get("GITHUB_TOKEN").map(String::as_str), Some("ghp_example"));
        assert!(entry_by_name(&entries, "memory").env.contains_key("MEMORY_FILE_PATH"));
        assert!(entries.iter().any(|e| e.name == "reference_memory"));
        assert!(entries.iter().any(|e| e.name == "engram"));
        assert!(entries.iter().any(|e| e.name == "playwright-mcp"));
    }

    #[test]
    fn install_market_entry_writes_headers_and_handles_conflicts_and_secrets() {
        let cfg_dir = tmp("install");
        let entry = McpMarketEntry {
            id: "claude:demo:remote".into(),
            ecosystem: "claude".into(),
            name: "Remote_Server".into(),
            title: "Remote".into(),
            description: "d".into(),
            source: "demo".into(),
            transport: "http".into(),
            command: String::new(),
            args: vec![],
            url: "https://example.test/mcp".into(),
            headers: [("Authorization".to_string(), "Bearer ${API_TOKEN}".to_string()), ("X-Mode".to_string(), "${MODE:-safe}".to_string())]
                .into_iter()
                .collect(),
            env: [("MODE".to_string(), "safe".to_string())].into_iter().collect(),
            required_env: vec!["API_TOKEN".into()],
            homepage: None,
            source_url: None,
            installable: true,
            note: String::new(),
        };
        // Debug output redacts header values.
        let dbg = format!("{entry:?}");
        assert!(!dbg.contains("Bearer"), "{dbg}");
        assert!(dbg.contains("Authorization") && dbg.contains("<redacted>"), "{dbg}");

        // Missing required env fails without writing.
        let err = install_market_entry(&cfg_dir, &entry, &BTreeMap::new()).unwrap_err();
        assert!(err.contains("API_TOKEN"), "{err}");
        assert!(!tea_config::user_mcp_config_path(&cfg_dir).exists());
        assert!(!is_entry_installed(&cfg_dir, &entry));

        let mut provided = BTreeMap::new();
        provided.insert("API_TOKEN".to_string(), "tok-123".to_string());
        let saved = install_market_entry(&cfg_dir, &entry, &provided).unwrap();
        assert_eq!(saved.name, "remote_server", "server names are sanitized for mcp_config");
        assert!(saved.enabled);
        assert_eq!(saved.url.as_deref(), Some("https://example.test/mcp"));
        assert_eq!(saved.headers.get("Authorization").map(String::as_str), Some("Bearer tok-123"));
        assert_eq!(saved.headers.get("X-Mode").map(String::as_str), Some("safe"));
        assert!(saved.env.is_empty(), "env is not stored for HTTP servers");
        assert!(saved.oauth.is_none(), "static Authorization header entries do not force OAuth");
        let disk = tea_config::mcp_config::load_user_mcp_config(&cfg_dir).unwrap();
        assert_eq!(disk.servers, vec![saved.clone()]);
        let text = std::fs::read_to_string(tea_config::user_mcp_config_path(&cfg_dir)).unwrap();
        assert!(text.contains("Authorization"), "{text}");
        assert!(text.contains("Bearer tok-123"), "{text}");
        assert!(!text.contains("${API_TOKEN}"), "{text}");
        // Config Debug output must not leak the installed header value either.
        assert!(!format!("{saved:?}").contains("tok-123"));
        assert!(is_entry_installed(&cfg_dir, &entry));
        let found = find_installed_entry(&cfg_dir, &entry).unwrap().unwrap();
        assert_eq!(found.name, "remote_server");

        // Same name without replace is rejected; original stays intact.
        let mut replacement = entry.clone();
        replacement.headers.insert("Authorization".into(), "Bearer ${API_TOKEN}".into());
        replacement.url = "https://new.example.test/mcp".into();
        let mut provided2 = BTreeMap::new();
        provided2.insert("API_TOKEN".to_string(), "tok-456".to_string());
        let err = install_market_entry(&cfg_dir, &replacement, &provided2).unwrap_err();
        assert!(err.contains("already configured"), "{err}");
        assert_eq!(tea_config::mcp_config::get_mcp_server(&cfg_dir, "remote_server").unwrap().unwrap().url.as_deref(), Some("https://example.test/mcp"));

        // replace = true overwrites in place.
        let updated = install_market_entry_opts(&cfg_dir, &replacement, &provided2, true).unwrap();
        assert_eq!(updated.url.as_deref(), Some("https://new.example.test/mcp"));
        assert_eq!(updated.headers.get("Authorization").map(String::as_str), Some("Bearer tok-456"));
        assert_eq!(tea_config::mcp_config::load_user_mcp_config(&cfg_dir).unwrap().servers.len(), 1);

        // Stdio entry with env placeholders/defaults.
        let stdio = McpMarketEntry {
            id: "deepseek:demo".into(),
            ecosystem: "deepseek".into(),
            name: "stdio-demo".into(),
            title: "Stdio".into(),
            description: String::new(),
            source: "DeepSeek built-in".into(),
            transport: "stdio".into(),
            command: "npx".into(),
            args: vec!["-y".into(), "pkg".into(), "${MODE:-fast}".into()],
            url: String::new(),
            headers: BTreeMap::new(),
            env: [("TOKEN".to_string(), "${TOKEN}".to_string()), ("MODE".to_string(), "fast".to_string())].into_iter().collect(),
            required_env: vec!["TOKEN".into()],
            homepage: None,
            source_url: None,
            installable: true,
            note: String::new(),
        };
        let mut stdio_env = BTreeMap::new();
        stdio_env.insert("TOKEN".to_string(), "secret-x".to_string());
        let saved = install_market_entry(&cfg_dir, &stdio, &stdio_env).unwrap();
        assert_eq!(saved.command, "npx");
        assert_eq!(saved.args, vec!["-y", "pkg", "fast"]);
        assert_eq!(saved.env.get("TOKEN").map(String::as_str), Some("secret-x"));
        assert_eq!(saved.env.get("MODE").map(String::as_str), Some("fast"));

        // Non-installable entry is rejected.
        let mut bad = entry.clone();
        bad.name = "bad-plugin".into();
        bad.installable = false;
        bad.note = "needs plugin files".into();
        let err = install_market_entry(&cfg_dir, &bad, &provided).unwrap_err();
        assert!(err.contains("not installable") && err.contains("needs plugin files"), "{err}");
        let _ = std::fs::remove_dir_all(&cfg_dir);
    }

    fn claude_mock_fixture(mock: &MockHttp) {
        mock.route(
            "/anthropics/claude-plugins-official/main/.claude-plugin/marketplace.json",
            &json!({
                "name": "claude-demo-market",
                "owner": { "name": "Demo" },
                "plugins": [
                    { "name": "demo", "description": "Demo plugin description", "source": "./plugins/demo", "homepage": "https://demo.example" },
                    { "name": "ext", "description": "External plugin", "source": { "source": "git-subdir", "url": "https://github.com/acme/ext.git", "path": "pkg", "ref": "main" } },
                    { "name": "cmd", "description": "Command source", "source": { "source": "command", "command": "echo hi" } }
                ]
            })
            .to_string(),
        );
        mock.route(
            "/anthropics/claude-plugins-official/main/plugins/demo/.claude-plugin/plugin.json",
            &json!({ "name": "demo", "displayName": "Demo Plugin", "description": "Manifest description" }).to_string(),
        );
        mock.route(
            "/anthropics/claude-plugins-official/main/plugins/demo/.mcp.json",
            &json!({
                "mcpServers": {
                    "demo-http": {
                        "type": "http",
                        "url": "https://mcp.demo.example/mcp",
                        "headers": { "Authorization": "Bearer ${DEMO_TOKEN}" }
                    },
                    "demo-stdio": { "command": "npx", "args": ["-y", "demo-mcp"] }
                }
            })
            .to_string(),
        );
        mock.route(
            "/acme/ext/main/pkg/.mcp.json",
            &json!({
                "ext-http": { "type": "http", "url": "https://mcp.ext.example/mcp" }
            })
            .to_string(),
        );
    }

    #[test]
    fn remote_claude_fetch_cache_roundtrip_refresh_and_stale_fallback() {
        let mock = MockHttp::start();
        claude_mock_fixture(&mock);
        let endpoints = MarketEndpoints { raw: mock.base.clone() };
        let cfg_dir = tmp("claude_cache_cfg");
        let home = tmp("claude_cache_home_empty"); // no ~/.claude snapshot

        let entries = list_mcp_market_impl(&cfg_dir, "claude", false, Some(&home), &endpoints, 1_000).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["demo-http", "demo-stdio", "ext-http"], "{entries:?}");
        let http = entry_by_name(&entries, "demo-http");
        assert_eq!(http.ecosystem, "claude");
        assert_eq!(http.title, "Demo Plugin (demo-http)");
        assert_eq!(http.description, "Demo plugin description");
        assert_eq!(http.source, "claude-demo-market");
        assert_eq!(http.homepage.as_deref(), Some("https://demo.example"));
        assert_eq!(http.source_url.as_deref(), Some("https://github.com/anthropics/claude-plugins-official/tree/main/plugins/demo"));
        assert_eq!(http.id, "claude:demo:demo-http");
        assert_eq!(http.required_env, vec!["DEMO_TOKEN".to_string()]);
        assert!(http.installable);
        let ext = entry_by_name(&entries, "ext-http");
        assert_eq!(ext.source_url.as_deref(), Some("https://github.com/acme/ext/tree/main/pkg"));
        assert!(ext.note.contains("OAuth"), "{}", ext.note);
        assert!(market_entry_to_server_entry(ext, &BTreeMap::new()).unwrap().oauth.is_some());
        assert!(mock.requests().iter().any(|r| r == "/acme/ext/main/pkg/.mcp.json"), "{:?}", mock.requests());

        // Cache was written and a second non-refresh call is served without network.
        assert!(mcp_market_cache_path(&cfg_dir).is_file());
        let before = mock.requests().len();
        let cached = list_mcp_market_impl(&cfg_dir, "claude", false, Some(&home), &endpoints, 1_500).unwrap();
        assert_eq!(cached.len(), 3);
        assert_eq!(mock.requests().len(), before, "fresh cache must not hit the network");

        // Explicit refresh bypasses the cache and picks up new marketplace data.
        mock.route(
            "/anthropics/claude-plugins-official/main/.claude-plugin/marketplace.json",
            &json!({
                "name": "claude-demo-market",
                "plugins": [
                    { "name": "demo", "description": "Demo plugin description", "source": "./plugins/demo", "homepage": "https://demo.example" },
                    { "name": "fresh", "description": "Fresh plugin", "source": "./plugins/fresh" }
                ]
            })
            .to_string(),
        );
        mock.route(
            "/anthropics/claude-plugins-official/main/plugins/fresh/.mcp.json",
            &json!({ "mcpServers": { "fresh-http": { "type": "http", "url": "https://fresh.example/mcp" } } }).to_string(),
        );
        let refreshed = list_mcp_market_impl(&cfg_dir, "claude", true, Some(&home), &endpoints, 2_000).unwrap();
        assert!(refreshed.iter().any(|e| e.name == "fresh-http"), "{refreshed:?}");
        assert!(mock.requests().len() > before);

        // A failing refresh falls back to the stale cache instead of erroring.
        let dead = MockHttp::start(); // all routes 404
        let dead_endpoints = MarketEndpoints { raw: dead.base.clone() };
        let stale = list_mcp_market_impl(&cfg_dir, "claude", true, Some(&home), &dead_endpoints, 999_999).unwrap();
        assert!(stale.iter().any(|e| e.name == "fresh-http"));
        assert!(stale.iter().any(|e| e.name == "demo-http"));
        assert!(!dead.requests().is_empty());

        // With no cache and a dead endpoint, an error is returned.
        let empty_cfg = tmp("claude_cache_cfg_empty");
        let err = list_mcp_market_impl(&empty_cfg, "claude", true, None, &dead_endpoints, 1).unwrap_err();
        assert!(!err.is_empty());

        // Unknown ecosystem errors clearly.
        let err = list_mcp_market(&cfg_dir, "unknown", false).unwrap_err();
        assert!(err.contains("unknown MCP marketplace"), "{err}");
        let _ = std::fs::remove_dir_all(&cfg_dir);
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&empty_cfg);
    }

    #[test]
    fn local_claude_and_codex_snapshots_are_preferred_over_network() {
        let home = tmp("local_home");
        let cfg_dir = tmp("local_cfg");

        // Claude local marketplace checkout.
        let market = home.join(".claude/plugins/marketplaces/demo-market");
        std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(market.join("plugins/p1/.claude-plugin")).unwrap();
        std::fs::write(
            market.join(".claude-plugin/marketplace.json"),
            json!({
                "name": "demo-market",
                "plugins": [ { "name": "p1", "description": "Local Claude plugin", "source": "./plugins/p1" } ]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(market.join("plugins/p1/.claude-plugin/plugin.json"), json!({ "name": "p1", "displayName": "Local P1" }).to_string()).unwrap();
        std::fs::write(
            market.join("plugins/p1/.mcp.json"),
            json!({
                "mcpServers": {
                    "local-claude-http": {
                        "type": "http",
                        "url": "https://local.example/mcp",
                        "headers": { "Authorization": "Bearer ${LOCAL_TOKEN}" }
                    },
                    "local-claude-stdio": { "command": "npx", "args": ["-y", "local-mcp"] }
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            home.join(".claude/plugins/known_marketplaces.json"),
            json!({ "demo-market": { "source": { "source": "github", "repo": "acme/demo-market" }, "installLocation": market.display().to_string() } })
                .to_string(),
        )
        .unwrap();

        // Codex local snapshot.
        let codex_root = home.join(".codex/.tmp/plugins");
        std::fs::create_dir_all(codex_root.join(".agents/plugins")).unwrap();
        std::fs::create_dir_all(codex_root.join("plugins/cx/.codex-plugin")).unwrap();
        std::fs::write(
            codex_root.join(".agents/plugins/marketplace.json"),
            json!({
                "name": "openai-curated",
                "plugins": [ { "name": "cx", "source": { "source": "local", "path": "./plugins/cx" } } ]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            codex_root.join("plugins/cx/.codex-plugin/plugin.json"),
            json!({
                "name": "cx",
                "description": "Codex local plugin",
                "interface": { "displayName": "Codex Demo" },
                "mcpServers": "./.mcp.json"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            codex_root.join("plugins/cx/.mcp.json"),
            json!({ "mcpServers": { "cx-http": { "type": "http", "url": "https://cx.example/mcp" } } }).to_string(),
        )
        .unwrap();

        let dead = MockHttp::start();
        let endpoints = MarketEndpoints { raw: dead.base.clone() };

        let claude = list_mcp_market_impl(&cfg_dir, "claude", false, Some(&home), &endpoints, 1_000).unwrap();
        let names: Vec<&str> = claude.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["local-claude-http", "local-claude-stdio"]);
        let http = entry_by_name(&claude, "local-claude-http");
        assert_eq!(http.source, "demo-market");
        assert_eq!(http.title, "Local P1 (local-claude-http)");
        assert_eq!(http.required_env, vec!["LOCAL_TOKEN".to_string()]);
        assert_eq!(http.headers.get("Authorization").map(String::as_str), Some("Bearer ${LOCAL_TOKEN}"));
        assert_eq!(http.source_url.as_deref(), Some("https://github.com/acme/demo-market/tree/main/plugins/p1"));

        let codex = list_mcp_market_impl(&cfg_dir, "codex", false, Some(&home), &endpoints, 1_000).unwrap();
        assert_eq!(codex.len(), 1, "{codex:?}");
        let cx = entry_by_name(&codex, "cx-http");
        assert_eq!(cx.ecosystem, "codex");
        assert_eq!(cx.title, "Codex Demo (cx-http)");
        assert_eq!(cx.description, "Codex local plugin");
        assert_eq!(cx.source, "openai-curated");
        assert_eq!(cx.source_url.as_deref(), Some("https://github.com/openai/plugins/tree/main/plugins/cx"));
        assert!(dead.requests().is_empty(), "local snapshots must not touch the network: {:?}", dead.requests());

        // Refresh bypasses local snapshots and fetches the remote catalog.
        let mock = MockHttp::start();
        mock.route(
            "/openai/plugins/main/.agents/plugins/marketplace.json",
            &json!({
                "name": "openai-curated",
                "plugins": [ { "name": "remote", "source": { "source": "local", "path": "./plugins/remote" } } ]
            })
            .to_string(),
        );
        mock.route(
            "/openai/plugins/main/plugins/remote/.codex-plugin/plugin.json",
            &json!({ "name": "remote", "description": "Remote plugin", "mcpServers": "./.mcp.json" }).to_string(),
        );
        mock.route(
            "/openai/plugins/main/plugins/remote/.mcp.json",
            &json!({ "mcpServers": { "remote-http": { "type": "http", "url": "https://remote.example/mcp" } } }).to_string(),
        );
        let remote_endpoints = MarketEndpoints { raw: mock.base.clone() };
        let refreshed = list_mcp_market_impl(&cfg_dir, "codex", true, Some(&home), &remote_endpoints, 2_000).unwrap();
        assert_eq!(refreshed.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["remote-http"]);
        assert!(mock.requests().iter().any(|r| r == "/openai/plugins/main/plugins/remote/.mcp.json"));

        let _ = std::fs::remove_dir_all(&cfg_dir);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn remote_codex_fetch_parses_manifests_inline_and_default_mcp_json() {
        let mock = MockHttp::start();
        mock.route(
            "/openai/plugins/main/.agents/plugins/marketplace.json",
            &json!({
                "name": "openai-curated",
                "plugins": [
                    { "name": "linear", "source": { "source": "local", "path": "./plugins/linear" }, "category": "Productivity" },
                    { "name": "inline", "source": { "source": "local", "path": "./plugins/inline" } }
                ]
            })
            .to_string(),
        );
        mock.route(
            "/openai/plugins/main/plugins/linear/.codex-plugin/plugin.json",
            &json!({
                "name": "linear",
                "description": "Linear plugin",
                "homepage": "https://linear.app/",
                "interface": { "displayName": "Linear", "shortDescription": "Linear issues" },
                "mcpServers": "./.mcp.json"
            })
            .to_string(),
        );
        mock.route(
            "/openai/plugins/main/plugins/linear/.mcp.json",
            &json!({
                "mcpServers": {
                    "linear": { "type": "http", "url": "https://mcp.linear.app/mcp", "oauth": { "client_id": "linear-public-client", "callback_port": 12799 }, "scopes": ["read", "write"] }
                }
            })
            .to_string(),
        );
        mock.route(
            "/openai/plugins/main/plugins/inline/.codex-plugin/plugin.json",
            &json!({
                "name": "inline",
                "description": "Inline MCP plugin",
                "interface": { "displayName": "Inline" },
                "mcpServers": { "inline-srv": { "command": "npx", "args": ["-y", "inline-srv@1"] } }
            })
            .to_string(),
        );
        let cfg_dir = tmp("codex_remote_cfg");
        let home = tmp("codex_remote_home");
        let endpoints = MarketEndpoints { raw: mock.base.clone() };
        let entries = list_mcp_market_impl(&cfg_dir, "codex", true, Some(&home), &endpoints, 1_000).unwrap();
        assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["inline-srv", "linear"]);
        let linear = entry_by_name(&entries, "linear");
        assert_eq!(linear.ecosystem, "codex");
        assert_eq!(linear.title, "Linear");
        assert_eq!(linear.source, "openai-curated");
        assert_eq!(linear.description, "Linear issues");
        assert_eq!(linear.homepage.as_deref(), Some("https://linear.app/"));
        assert_eq!(linear.source_url.as_deref(), Some("https://github.com/openai/plugins/tree/main/plugins/linear"));
        assert!(linear.note.contains("client_id `linear-public-client`"), "{}", linear.note);
        assert!(linear.note.contains("redirect_port 12799"), "{}", linear.note);
        assert!(linear.note.contains("2 scope(s)"), "{}", linear.note);
        assert!(market_entry_to_server_entry(linear, &BTreeMap::new()).unwrap().oauth.is_some());
        assert_eq!(linear.id, "codex:linear:linear");

        let inline = entry_by_name(&entries, "inline-srv");
        assert_eq!(inline.title, "Inline (inline-srv)");
        assert_eq!(inline.transport, "stdio");
        assert_eq!(inline.command, "npx");
        assert_eq!(inline.args, vec!["-y", "inline-srv@1"]);
        assert!(inline.installable);

        let _ = std::fs::remove_dir_all(&cfg_dir);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn env_base_override_is_resolved_and_used_for_mock_http() {
        static LOCK: StdMutex<()> = StdMutex::new(());
        struct Guard(Vec<(String, Option<String>)>);
        impl Drop for Guard {
            fn drop(&mut self) {
                for (key, value) in &self.0 {
                    match value {
                        Some(v) => std::env::set_var(key, v),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
        let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mock = MockHttp::start();
        mock.route(
            "/anthropics/claude-plugins-official/main/.claude-plugin/marketplace.json",
            &json!({
                "name": "override-market",
                "plugins": [ { "name": "demo", "description": "Override", "source": "./plugins/demo" } ]
            })
            .to_string(),
        );
        mock.route(
            "/anthropics/claude-plugins-official/main/plugins/demo/.mcp.json",
            &json!({ "mcpServers": { "override-http": { "type": "http", "url": "https://override.example/mcp" } } }).to_string(),
        );
        let prev = ("TEA_MCP_MARKET_BASE".to_string(), std::env::var("TEA_MCP_MARKET_BASE").ok());
        std::env::set_var("TEA_MCP_MARKET_BASE", format!("{}/", mock.base));
        let _guard = Guard(vec![prev]);
        let endpoints = MarketEndpoints::resolve();
        assert_eq!(endpoints.raw, mock.base);
        assert!(endpoints.is_custom());
        let cfg_dir = tmp("env_override_cfg");
        let entries = fetch_remote_sync("claude", &endpoints).unwrap();
        assert!(entries.iter().any(|e| e.name == "override-http"), "{entries:?}");
        assert!(mock.requests().iter().any(|r| r == "/anthropics/claude-plugins-official/main/.claude-plugin/marketplace.json"));
        let _ = std::fs::remove_dir_all(&cfg_dir);
    }
}
