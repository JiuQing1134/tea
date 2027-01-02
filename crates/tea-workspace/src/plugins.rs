//! Plugins manager: bundled catalog + install (bundled name, local directory
//! containing `plugin.json`, or git URL), list/search, enable/disable (state
//! persisted in `<config_dir>/plugins/state.json`) and remove.
//!
//! A plugin is a directory under `<config_dir>/plugins/<name>/` with a
//! `plugin.json` manifest and optional `skills/*/SKILL.md` (or explicit
//! `skills` dirs). Hooks and MCP entries in a manifest are parsed, counted
//! and exposed via [`enabled_plugin_hooks`] / [`enabled_plugin_mcp`] for
//! callers to wire up; this module never executes them itself.

use crate::is_valid_name;
use crate::skills::{bundled_skill_content, plugin_skill_dirs};
use crate::text_file::read_text;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAX_PLUGIN_FILES: usize = 200;
const MAX_PLUGIN_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PluginHook {
    pub event: String,
    /// Imported Claude Code commands expect Claude's stdin event format.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claude_code: bool,
    pub command: String,
    #[serde(default)]
    pub matcher: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PluginManifest {
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    /// Optional explicit skill directories relative to the plugin root.
    /// Empty = auto-discover `skills/*/SKILL.md`.
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub hooks: Vec<PluginHook>,
    #[serde(default)]
    pub mcp: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginInfo {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    /// Always `installed` for installed plugins.
    pub source: String,
    pub path: String,
    pub enabled: bool,
    pub skills: usize,
    pub hooks: usize,
    pub mcp: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginSearchResult {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    /// `builtin` for bundled catalog entries, `installed` for plugins installed in
    /// Tea's store, `repo` for plugins offered by a connected repository,
    /// `claude` / `codex` for plugins installed by those agents on this machine
    /// (importable with one click).
    pub source: String,
    pub installed: bool,
    pub enabled: bool,
    pub skills: usize,
    pub hooks: usize,
    pub mcp: usize,
    /// Ecosystem of the plugin (`claude` | `codex` | `deepseek` | ...); empty for
    /// Tea's own bundled/installed plugins.
    #[serde(default)]
    pub ecosystem: String,
    /// Human-readable origin (repository name, `Claude Code · marketplace`, ...).
    #[serde(default)]
    pub origin: Option<String>,
    /// True when `plugins::remove` can remove this plugin from Tea: a
    /// Tea-installed copy is deleted from `<config_dir>/plugins`, while
    /// external (Claude Code / Codex) and connected-repository entries are
    /// hidden in `<config_dir>/hidden.json` without touching their source
    /// directories. Uninstalled bundled catalog entries are not removable.
    #[serde(default)]
    pub removable: bool,
    /// Human-readable detail view: manifest + contributed skill descriptions.
    pub content: Option<String>,
}

struct BundledPlugin {
    name: &'static str,
    version: &'static str,
    description: &'static str,
    author: &'static str,
    skills: &'static [&'static str],
}

const BUNDLED_PLUGINS: &[BundledPlugin] = &[
    BundledPlugin {
        name: "office-kit",
        version: "1.0.0",
        description: "Office document workflow: report writing skill for docx, pptx and xlsx deliverables",
        author: "Tea",
        skills: &["docx-report"],
    },
    BundledPlugin {
        name: "review-kit",
        version: "1.0.0",
        description: "Code review & commit-message skills for reviewing diffs and writing commits",
        author: "Tea",
        skills: &["code-review-checklist", "commit-message"],
    },
    BundledPlugin {
        name: "debug-kit",
        version: "1.0.0",
        description: "Systematic debugging skill: reproduce, isolate, root-cause, verify",
        author: "Tea",
        skills: &["systematic-debugging"],
    },
];

fn plugins_root(config_dir: &Path) -> PathBuf {
    config_dir.join("plugins")
}

fn load_state(config_dir: &Path) -> BTreeMap<String, bool> {
    std::fs::read_to_string(plugins_root(config_dir).join("state.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Change which plugins are enabled while other processes wait. Enabled
/// plugins run hooks, so a lost update could switch one back on.
pub(crate) fn update_state(config_dir: &Path, change: impl FnOnce(&mut BTreeMap<String, bool>)) -> Result<BTreeMap<String, bool>, String> {
    let _lock = tea_config::ConfigLock::acquire(config_dir).map_err(|e| e.to_string())?;
    let mut state = load_state(config_dir);
    change(&mut state);
    let json = serde_json::to_string_pretty(&state).map_err(|e| format!("serialize state: {e}"))?;
    crate::write_atomic(&plugins_root(config_dir).join("state.json"), json.as_bytes())?;
    Ok(state)
}

fn normalize_manifest(mut m: PluginManifest) -> Result<PluginManifest, String> {
    m.name = m.name.trim().to_string();
    if !is_valid_name(&m.name) {
        return Err(format!("invalid plugin name `{}` (use [a-z0-9][a-z0-9_-]*, max 64 chars)", m.name));
    }
    m.version = m.version.trim().to_string();
    if m.version.is_empty() {
        m.version = "0.0.0".into();
    }
    if m.version.chars().count() > 32 {
        return Err("plugin version must be at most 32 characters".into());
    }
    for rel in &m.skills {
        let p = Path::new(rel);
        let safe = !rel.trim().is_empty() && !p.is_absolute() && p.components().all(|c| matches!(c, std::path::Component::Normal(_)));
        if !safe {
            return Err(format!("invalid skills dir `{rel}` (must be a relative path without `..`)"));
        }
    }
    for h in &m.hooks {
        if h.event.trim().is_empty() || h.command.trim().is_empty() {
            return Err("plugin hooks require non-empty `event` and `command`".into());
        }
    }
    m.description = m.description.trim().to_string();
    m.author = m.author.trim().to_string();
    Ok(m)
}

fn read_manifest(dir: &Path) -> Result<PluginManifest, String> {
    let raw = std::fs::read_to_string(dir.join("plugin.json")).map_err(|e| format!("read {}/plugin.json: {e}", dir.display()))?;
    let m: PluginManifest = serde_json::from_str(&raw).map_err(|e| format!("invalid plugin.json in {}: {e}", dir.display()))?;
    normalize_manifest(m)
}

fn skill_summaries(plugin_dir: &Path, manifest: &PluginManifest) -> Vec<(String, String)> {
    plugin_skill_dirs(plugin_dir, &manifest.skills)
        .into_iter()
        .filter_map(|dir| {
            let content = read_text(&dir.join("SKILL.md")).ok()?;
            let fallback = dir.file_name().and_then(|s| s.to_str()).unwrap_or("skill");
            Some(tea_context::prompt::parse_skill_md(&content, fallback))
        })
        .collect()
}

fn bundled_manifest(b: &BundledPlugin) -> PluginManifest {
    PluginManifest {
        name: b.name.to_string(),
        version: b.version.to_string(),
        description: b.description.to_string(),
        author: b.author.to_string(),
        skills: b.skills.iter().map(|s| format!("skills/{s}")).collect(),
        hooks: Vec::new(),
        mcp: Vec::new(),
    }
}

fn bundled_skill_summaries(b: &BundledPlugin) -> Vec<(String, String)> {
    b.skills
        .iter()
        .filter_map(|name| {
            let content = bundled_skill_content(name)?;
            Some(tea_context::prompt::parse_skill_md(content, name))
        })
        .collect()
}

fn detail_view(manifest: &PluginManifest, summaries: &[(String, String)]) -> String {
    let manifest_json = serde_json::to_string_pretty(manifest).unwrap_or_default();
    let mut out = format!(
        "# {} {}\n\n{}\n\nauthor: {}\nskills: {} · hooks: {} · mcp: {}\n\n## plugin.json\n```json\n{}\n```\n",
        manifest.name,
        manifest.version,
        manifest.description,
        manifest.author,
        summaries.len(),
        manifest.hooks.len(),
        manifest.mcp.len(),
        manifest_json
    );
    if !summaries.is_empty() {
        out.push_str("\n## Skills\n");
        for (name, desc) in summaries {
            out.push_str(&format!("- `{name}`: {desc}\n"));
        }
    }
    out
}

fn info_from_dir(dir: &Path, _config_dir: &Path, state: &BTreeMap<String, bool>) -> Option<PluginInfo> {
    let manifest = read_manifest(dir).ok()?;
    let skills = skill_summaries(dir, &manifest).len();
    let enabled = state.get(&manifest.name).copied().unwrap_or(false);
    Some(PluginInfo {
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        description: manifest.description,
        author: manifest.author,
        source: "installed".into(),
        path: dir.display().to_string(),
        enabled,
        skills,
        hooks: manifest.hooks.len(),
        mcp: manifest.mcp.len(),
    })
}

/// Installed plugins (sorted by name). `cwd` is accepted for API symmetry
/// with project-level plugins (currently all plugins live in config_dir).
pub fn list(_cwd: &Path, config_dir: &Path) -> Vec<PluginInfo> {
    let state = load_state(config_dir);
    let mut out: Vec<PluginInfo> = Vec::new();
    for (dir, _, _) in installed_dirs(config_dir) {
        if let Some(info) = info_from_dir(&dir, config_dir, &state) {
            out.push(info);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    out
}

/// Plugin dirs with a readable `plugin.json` (skips staging/tmp dirs).
fn installed_dirs(config_dir: &Path) -> Vec<(PathBuf, String, bool)> {
    let root = plugins_root(config_dir);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).map(|n| !n.starts_with('.')).unwrap_or(false))
        .collect();
    dirs.sort();
    let mut out = Vec::new();
    for dir in dirs {
        if let Ok(manifest) = read_manifest(&dir) {
            out.push((dir, manifest.name, true));
        }
    }
    out
}

fn score_plugin(tokens: &[String], hay: &str, name: &str) -> i64 {
    if tokens.is_empty() {
        return 0;
    }
    let name_l = name.to_lowercase();
    let hay_l = hay.to_lowercase();
    let mut score = 0;
    for t in tokens {
        if name_l == *t {
            score += 200;
        } else if name_l.contains(t.as_str()) {
            score += 120;
        }
        if hay_l.contains(t.as_str()) {
            score += 20;
        }
    }
    score
}

/// Search installed + bundled plugins. Empty query lists installed first then
/// the remaining bundled catalog (alphabetical within each group). A query is
/// an AND over whitespace-separated tokens against name, description, author,
/// version and contributed skill names.
pub fn search(_cwd: &Path, config_dir: &Path, query: &str) -> Vec<PluginSearchResult> {
    search_all(_cwd, config_dir, query, None)
}

/// Identity probe for a plugin installed by Claude Code / Codex on this machine.
fn probe_for_external_plugin(p: &crate::sources::ExternalLocalPlugin) -> tea_context::prompt::HiddenEntry {
    crate::sources::external_plugin_probe(p)
}

/// Identity probe for a plugin offered by a connected repository.
fn probe_for_repo_plugin(sp: &crate::sources::SourcePlugin) -> tea_context::prompt::HiddenEntry {
    tea_context::prompt::HiddenEntry {
        name: sp.name.clone(),
        ecosystem: sp.ecosystem.clone(),
        origin: format!("{} · {}", sp.ecosystem, sp.source_name),
        path: if sp.dir.is_empty() { None } else { Some(sp.dir.clone()) },
        scope: "repo".into(),
    }
}

/// Like [`search`], additionally listing:
/// - plugins offered by connected repositories (`source: "repo"`, installed on
///   demand via the Claude Code / Codex → Tea converter);
/// - plugins installed by Claude Code / Codex under `home` (`source: "claude"` /
///   `"codex"`, importable with one click).
///
/// Pass `home = None` to skip the other agents' installations.
pub fn search_all(_cwd: &Path, config_dir: &Path, query: &str, home: Option<&Path>) -> Vec<PluginSearchResult> {
    let state = load_state(config_dir);
    let hidden = tea_context::prompt::load_hidden(config_dir);
    let tokens: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
    let mut entries: Vec<(i64, PluginSearchResult)> = Vec::new();
    let mut installed_names: Vec<String> = Vec::new();
    for (dir, _, _) in installed_dirs(config_dir) {
        let Ok(manifest) = read_manifest(&dir) else { continue };
        if installed_names.contains(&manifest.name) {
            continue;
        }
        let summaries = skill_summaries(&dir, &manifest);
        let mut hay = format!(
            "{} {} {} {} {}",
            manifest.name,
            manifest.description,
            manifest.author,
            manifest.version,
            summaries.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(" ")
        );
        hay = hay.to_lowercase();
        if !tokens.iter().all(|t| hay.contains(t)) {
            continue;
        }
        let enabled = state.get(&manifest.name).copied().unwrap_or(false);
        let score = score_plugin(&tokens, &hay, &manifest.name);
        let info = PluginSearchResult {
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            author: manifest.author.clone(),
            source: "installed".into(),
            installed: true,
            enabled,
            skills: summaries.len(),
            hooks: manifest.hooks.len(),
            mcp: manifest.mcp.len(),
            ecosystem: String::new(),
            origin: None,
            removable: true,
            content: Some(detail_view(&manifest, &summaries)),
        };
        installed_names.push(manifest.name);
        entries.push((score, info));
    }
    for b in BUNDLED_PLUGINS {
        if installed_names.iter().any(|n| n == b.name) {
            continue;
        }
        let manifest = bundled_manifest(b);
        let summaries = bundled_skill_summaries(b);
        let hay = format!(
            "{} {} {} {} {}",
            manifest.name,
            manifest.description,
            manifest.author,
            manifest.version,
            summaries.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(" ")
        )
        .to_lowercase();
        if !tokens.iter().all(|t| hay.contains(t)) {
            continue;
        }
        let score = score_plugin(&tokens, &hay, &manifest.name);
        entries.push((
            score,
            PluginSearchResult {
                name: manifest.name.clone(),
                version: manifest.version.clone(),
                description: manifest.description.clone(),
                author: manifest.author.clone(),
                source: "builtin".into(),
                installed: false,
                enabled: true,
                skills: summaries.len(),
                hooks: manifest.hooks.len(),
                mcp: manifest.mcp.len(),
                ecosystem: String::new(),
                origin: None,
                removable: false,
                content: Some(detail_view(&manifest, &summaries)),
            },
        ));
    }
    // Plugins offered by connected repositories (plugins-scoped repositories only).
    let mut seen_names: Vec<String> = installed_names.clone();
    seen_names.extend(BUNDLED_PLUGINS.iter().map(|b| b.name.to_string()));
    for sp in crate::sources::catalog_plugins(config_dir).plugins {
        if tea_context::prompt::hidden_contains(&hidden.plugins, &probe_for_repo_plugin(&sp)) {
            continue;
        }
        if seen_names.iter().any(|n| n == &sp.name) {
            continue;
        }
        let hay = format!("{} {} {} {} {}", sp.name, sp.description, sp.author, sp.ecosystem, sp.source_name).to_lowercase();
        if !tokens.iter().all(|t| hay.contains(t)) {
            continue;
        }
        seen_names.push(sp.name.clone());
        let enabled = state.get(&sp.name).copied().unwrap_or(false);
        let score = score_plugin(&tokens, &hay, &sp.name);
        let what = match sp.ecosystem.as_str() {
            "claude" => "Claude Code plugin",
            "codex" => "Codex plugin",
            "deepseek" => "DeepSeek plugin",
            _ => "plugin",
        };
        let detail = format!(
            "# {} {}\n\n{}\n\nauthor: {}\n{}\nrepository: {} ({})\nskills: {} · hooks: {} · mcp: {}\n\nInstalling converts {} into Tea's plugin format (skills, commands/agents as skills, hooks → pre_tool/post_tool/turn_end, MCP servers). The plugin starts disabled; review it, then Enable it.\n",
            sp.name, sp.version, sp.description, sp.author, what, sp.source_name, sp.ecosystem, sp.skills, sp.hooks, sp.mcp, what
        );
        entries.push((
            score,
            PluginSearchResult {
                name: sp.name,
                version: sp.version,
                description: sp.description,
                author: sp.author,
                source: "repo".into(),
                installed: sp.installed,
                enabled: if sp.installed { enabled } else { true },
                skills: sp.skills,
                hooks: sp.hooks,
                mcp: sp.mcp,
                ecosystem: sp.ecosystem.clone(),
                origin: Some(format!("{} · {}", sp.ecosystem, sp.source_name)),
                removable: true,
                content: Some(detail),
            },
        ));
    }
    // Plugins installed by Claude Code / Codex on this machine (one-click import).
    if let Some(home) = home {
        for ext in crate::sources::external_local_plugins_filtered(home, &hidden.plugins) {
            if seen_names.iter().any(|n| n == &ext.name) {
                continue;
            }
            let hay = format!("{} {} {} {} {}", ext.name, ext.description, ext.author, ext.ecosystem, ext.origin).to_lowercase();
            if !tokens.iter().all(|t| hay.contains(t)) {
                continue;
            }
            seen_names.push(ext.name.clone());
            let score = score_plugin(&tokens, &hay, &ext.name);
            let detail = format!(
                "# {} {}\n\n{}\n\nauthor: {}\norigin: {}\nskills: {} · hooks: {} · mcp: {}\n\nInstalled by {}. Importing converts it into Tea's plugin format; the imported plugin starts disabled until enabled.\n",
                ext.name, ext.version, ext.description, ext.author, ext.origin, ext.skills, ext.hooks, ext.mcp,
                if ext.ecosystem == "claude" { "Claude Code" } else { "Codex" }
            );
            entries.push((
                score,
                PluginSearchResult {
                    name: ext.name,
                    version: ext.version,
                    description: ext.description,
                    author: ext.author,
                    source: ext.ecosystem.clone(),
                    installed: false,
                    enabled: true,
                    skills: ext.skills,
                    hooks: ext.hooks,
                    mcp: ext.mcp,
                    ecosystem: ext.ecosystem.clone(),
                    origin: Some(ext.origin.clone()),
                    removable: true,
                    content: Some(detail),
                },
            ));
        }
    }
    if tokens.is_empty() {
        entries.sort_by(|a, b| b.1.installed.cmp(&a.1.installed).then_with(|| a.1.name.cmp(&b.1.name)));
    } else {
        entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    }
    entries.into_iter().map(|(_, e)| e).collect()
}

/// Copy a plugin directory into staging with limits: at most
/// [`MAX_PLUGIN_FILES`] files and [`MAX_PLUGIN_BYTES`] bytes, no symlinks,
/// skips hidden entries (e.g. `.git`).
fn copy_plugin_tree(src: &Path, dst: &Path, budget: &mut (usize, u64)) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("create {}: {e}", dst.display()))?;
    let mut entries: Vec<PathBuf> =
        std::fs::read_dir(src).map_err(|e| format!("read {}: {e}", src.display()))?.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("plugin contains a symlink (not allowed): {}", path.display()));
        }
        let target = dst.join(name);
        if meta.is_dir() {
            copy_plugin_tree(&path, &target, budget)?;
        } else if meta.is_file() {
            budget.0 += 1;
            budget.1 += meta.len();
            if budget.0 > MAX_PLUGIN_FILES {
                return Err(format!("plugin has too many files (max {MAX_PLUGIN_FILES})"));
            }
            if budget.1 > MAX_PLUGIN_BYTES {
                return Err(format!("plugin is too large (max {} bytes)", MAX_PLUGIN_BYTES));
            }
            std::fs::copy(&path, &target).map_err(|e| format!("copy {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

fn tmp_name(prefix: &str) -> String {
    format!(".{prefix}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0))
}

fn finalize_install(config_dir: &Path, staging: &Path, manifest: &PluginManifest) -> Result<PluginInfo, String> {
    let dest = plugins_root(config_dir).join(&manifest.name);
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| format!("replace {}: {e}", dest.display()))?;
    }
    if let Err(e) = std::fs::rename(staging, &dest) {
        let _ = std::fs::remove_dir_all(staging);
        return Err(format!("install to {}: {e}", dest.display()));
    }
    // Third-party plugins can contribute executable hooks and MCP commands.
    // Installing files must not also activate code execution: the user
    // explicitly enables the plugin after reviewing its detail page.
    let state = update_state(config_dir, |state| {
        state.insert(manifest.name.clone(), false);
    })?;
    // An explicit install clears any previous "removed from Tea" mark so the
    // freshly installed copy (and its skills) is visible again.
    let _ = tea_context::prompt::clear_hidden_plugin(config_dir, &manifest.name);
    let _ = tea_context::prompt::clear_hidden_plugin_skills(config_dir, &manifest.name);
    info_from_dir(&dest, config_dir, &state).ok_or_else(|| "installed plugin is unreadable".to_string())
}

/// Install a plugin from exactly one source:
/// - `name`: a bundled catalog plugin;
/// - `path`: a local directory containing `plugin.json` (copied; ≤ 200 files,
///   ≤ 5 MB, no symlinks);
/// - `url`: an `https://` or `git@` git repository with `plugin.json` at the
///   root or one level deep (`git clone --depth 1`).
pub fn install(_cwd: &Path, config_dir: &Path, name: Option<&str>, path: Option<&str>, url: Option<&str>) -> Result<PluginInfo, String> {
    let name = name.map(str::trim).filter(|s| !s.is_empty());
    let path = path.map(str::trim).filter(|s| !s.is_empty());
    let url = url.map(str::trim).filter(|s| !s.is_empty());
    let sources = [name.is_some(), path.is_some(), url.is_some()].iter().filter(|b| **b).count();
    if sources != 1 {
        return Err("provide exactly one of `name`, `path` or `url`".into());
    }
    let root = plugins_root(config_dir);
    if let Some(name) = name {
        if !is_valid_name(name) {
            return Err(format!("invalid plugin name `{name}`"));
        }
        let Some(b) = BUNDLED_PLUGINS.iter().find(|p| p.name == name) else {
            // The opt-in security-audit plugin is hosted in the Tea GitHub
            // repository (`plugins/tea-audit/`), not bundled in the binary.
            // Installing it is always an explicit user action.
            if name == AUDIT_PLUGIN_NAME {
                return install_audit_plugin(config_dir);
            }
            // Not bundled: try plugins offered by connected repositories, then plugins
            // installed by Claude Code / Codex on this machine (converted on import).
            if let Ok(info) = crate::sources::install_source_plugin(config_dir, name) {
                return Ok(info);
            }
            if let Some(home) = tea_context::prompt::default_home_dir() {
                if let Ok(info) = crate::sources::install_external_plugin(config_dir, name, &home) {
                    return Ok(info);
                }
            }
            return Err(format!(
                "no bundled plugin named `{name}` (available: {}), no connected repository offers it, and no Claude Code / Codex plugin with that name is installed",
                BUNDLED_PLUGINS.iter().map(|p| p.name).collect::<Vec<_>>().join(", ")
            ));
        };
        let staging = root.join(tmp_name("tmp-install"));
        let result = (|| -> Result<PluginInfo, String> {
            std::fs::create_dir_all(&staging).map_err(|e| format!("create staging: {e}"))?;
            let manifest = bundled_manifest(b);
            let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
            crate::write_atomic(&staging.join("plugin.json"), manifest_json.as_bytes())?;
            for skill in b.skills {
                let content = bundled_skill_content(skill).ok_or_else(|| format!("bundled plugin `{}` references unknown skill `{skill}`", b.name))?;
                crate::write_atomic(&staging.join("skills").join(skill).join("SKILL.md"), content.as_bytes())?;
            }
            finalize_install(config_dir, &staging, &manifest)
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        return result;
    }
    if let Some(path) = path {
        let src = PathBuf::from(path);
        if !src.is_dir() {
            return Err(format!("plugin path is not a directory: {}", src.display()));
        }
        // Claude Code / Codex plugin folder (manifest under `.claude-plugin` / `.codex-plugin`):
        // convert into Tea's plugin layout. A root `plugin.json` keeps the native path.
        if !src.join("plugin.json").is_file() && crate::sources::find_external_manifest(&src).is_some() {
            let hint = src.file_name().and_then(|n| n.to_str()).unwrap_or("plugin");
            return crate::sources::convert_plugin_install(config_dir, &src, hint, &[], false);
        }
        let manifest = read_manifest(&src)?;
        let staging = root.join(tmp_name("tmp-install"));
        let result = (|| -> Result<PluginInfo, String> {
            let mut budget = (0usize, 0u64);
            copy_plugin_tree(&src, &staging, &mut budget)?;
            // The manifest inside the copy must still be valid.
            let copied = read_manifest(&staging)?;
            if copied.name != manifest.name {
                return Err("plugin.json changed while copying".into());
            }
            finalize_install(config_dir, &staging, &copied)
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        return result;
    }
    // url
    let url = url.unwrap();
    if !(url.starts_with("https://") || url.starts_with("git@")) {
        return Err("url must start with https:// or git@".into());
    }
    let clone_dir = root.join(tmp_name("tmp-clone"));
    let clone_res = crate::sources::fetch_repo(url, &clone_dir);
    let result = (|| -> Result<PluginInfo, String> {
        clone_res?;
        // Claude Code / Codex plugin repository (manifest under `.claude-plugin` etc.).
        if !clone_dir.join("plugin.json").is_file() && crate::sources::find_external_manifest(&clone_dir).is_some() {
            let hint = url.trim_end_matches('/').rsplit('/').next().unwrap_or("plugin").trim_end_matches(".git");
            return crate::sources::convert_plugin_install(config_dir, &clone_dir, hint, &[], false);
        }
        // plugin.json at root or one level deep.
        let plugin_src = if clone_dir.join("plugin.json").is_file() {
            clone_dir.clone()
        } else {
            let mut candidates: Vec<PathBuf> = std::fs::read_dir(&clone_dir)
                .map_err(|e| format!("read clone dir: {e}"))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.is_dir()
                        && !p.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false)
                        && (p.join("plugin.json").is_file() || crate::sources::find_external_manifest(p).is_some())
                })
                .collect();
            candidates.sort();
            candidates
                .into_iter()
                .next()
                .ok_or_else(|| "repository does not contain a plugin.json or Claude Code / Codex plugin manifest (root or one level deep)".to_string())?
        };
        if !plugin_src.join("plugin.json").is_file() && crate::sources::find_external_manifest(&plugin_src).is_some() {
            let hint = plugin_src.file_name().and_then(|n| n.to_str()).unwrap_or("plugin");
            return crate::sources::convert_plugin_install(config_dir, &plugin_src, hint, &[], false);
        }
        let _manifest = read_manifest(&plugin_src)?; // validates manifest before copying
        let staging = root.join(tmp_name("tmp-install"));
        let result = (|| -> Result<PluginInfo, String> {
            let mut budget = (0usize, 0u64);
            copy_plugin_tree(&plugin_src, &staging, &mut budget)?;
            let copied = read_manifest(&staging)?;
            finalize_install(config_dir, &staging, &copied)
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        result
    })();
    let _ = std::fs::remove_dir_all(&clone_dir);
    result
}

/// Remove a plugin from Tea.
///
/// - An installed Tea plugin (`<config_dir>/plugins/<name>`) is deleted from
///   disk together with its enable state, as before.
/// - An external plugin installed by Claude Code / Codex or a plugin offered
///   by a connected repository is recorded in `<config_dir>/hidden.json` and
///   filtered from the catalog; the Claude Code / Codex source directory is
///   never deleted.
///
/// Explicitly installing/importing a plugin with the same name clears its
/// hidden mark. For external plugins the `home` directory is resolved with
/// [`crate::home_dir`]; use [`remove_with_home`] to pass an explicit home.
pub fn remove(cwd: &Path, config_dir: &Path, name: &str) -> Result<bool, String> {
    remove_with_home(cwd, config_dir, name, crate::home_dir().as_deref())
}

/// Like [`remove`], but resolves Claude Code / Codex plugins under an explicit
/// `home` directory.
pub fn remove_with_home(_cwd: &Path, config_dir: &Path, name: &str, home: Option<&Path>) -> Result<bool, String> {
    let name = name.trim();
    if !is_valid_name(name) {
        return Err(format!("invalid plugin name `{name}`"));
    }
    // 1) Tea-managed plugin store: delete the installed copy and its enable state.
    let dest = plugins_root(config_dir).join(name);
    if dest.is_dir() {
        std::fs::remove_dir_all(&dest).map_err(|e| format!("remove {}: {e}", dest.display()))?;
        let _ = update_state(config_dir, |state| {
            state.remove(name);
        });
        let _ = tea_context::prompt::clear_hidden_plugin(config_dir, name);
        return Ok(true);
    }
    // 2) Uninstalled bundled catalog entries keep the existing error.
    if BUNDLED_PLUGINS.iter().any(|b| b.name == name) {
        return Err(format!("plugin `{name}` is not installed"));
    }
    let hidden = tea_context::prompt::load_hidden(config_dir);
    // 3) Connected-repository plugin entries: hide from the catalog.
    let repo_match = crate::sources::catalog_plugins(config_dir)
        .plugins
        .into_iter()
        .find(|p| p.name == name && !tea_context::prompt::hidden_contains(&hidden.plugins, &probe_for_repo_plugin(p)));
    if let Some(sp) = repo_match {
        let probe = probe_for_repo_plugin(&sp);
        tea_context::prompt::hide_plugin(config_dir, &probe)?;
        return Ok(true);
    }
    // 4) External plugins installed by Claude Code / Codex: hide, never touch their files.
    if let Some(home) = home {
        let ext_match = crate::sources::external_local_plugins_filtered(home, &hidden.plugins).into_iter().find(|p| p.name == name);
        if let Some(ext) = ext_match {
            let probe = probe_for_external_plugin(&ext);
            tea_context::prompt::hide_plugin(config_dir, &probe)?;
            return Ok(true);
        }
    }
    Err(format!("plugin `{name}` is not installed"))
}

/// Enable or disable an installed plugin (persisted in `plugins/state.json`).
pub fn set_enabled(config_dir: &Path, name: &str, enabled: bool) -> Result<PluginInfo, String> {
    let name = name.trim();
    if !is_valid_name(name) {
        return Err(format!("invalid plugin name `{name}`"));
    }
    let dest = plugins_root(config_dir).join(name);
    if !dest.is_dir() {
        return Err(format!("plugin `{name}` is not installed"));
    }
    let manifest = read_manifest(&dest)?;
    let state = update_state(config_dir, |state| {
        state.insert(manifest.name.clone(), enabled);
    })?;
    info_from_dir(&dest, config_dir, &state).ok_or_else(|| "plugin is unreadable".to_string())
}

// ---------------------------------------------------------------------------
// Opt-in security audit plugin (`tea-audit`, engine compiled on install)
// ---------------------------------------------------------------------------

/// Name of the opt-in security-audit plugin. Its canonical source — including
/// the standalone Rust crate that builds the `tea-audit-plugin` engine — lives
/// in the Tea GitHub repository under [`AUDIT_PLUGIN_DIR`]. Tea's own binaries
/// compile none of it; the audit gate in `tea-tools` / `tea-cli` only runs when
/// the plugin is installed, its engine binary has been compiled and it is
/// enabled.
pub const AUDIT_PLUGIN_NAME: &str = "tea-audit";
/// GitHub repository hosting the audit plugin.
pub const AUDIT_PLUGIN_REPO: &str = "https://github.com/JiuQing1134/tea";
/// Directory of the audit plugin inside [`AUDIT_PLUGIN_REPO`].
pub const AUDIT_PLUGIN_DIR: &str = "plugins/tea-audit";
/// File name of the compiled plugin engine inside `<plugin>/bin/`.
pub const AUDIT_PLUGIN_BIN: &str = "tea-audit-plugin";
/// Pinned git ref (tag) of the plugin source inside [`AUDIT_PLUGIN_REPO`].
/// Bump this tag and push it whenever `plugins/tea-audit` changes; installs
/// also verify the embedded SHA-256 manifest of the plugin tree.
pub const AUDIT_PLUGIN_SOURCE_REF: &str = "tea-audit-v1.0.0";

// Generated by `crates/tea-workspace/build.rs`: SHA-256 manifest of the
// repository's `plugins/tea-audit/` source tree at build time.
include!(concat!(env!("OUT_DIR"), "/audit_plugin_manifest.rs"));

/// SHA-256 manifest of the `plugins/tea-audit/` source tree this binary was
/// built with, as `(relative path, sha256 hex)` pairs sorted by path. Empty
/// when the crate was built without the plugin directory.
pub fn audit_plugin_source_manifest() -> Vec<(String, String)> {
    AUDIT_PLUGIN_FILES.iter().map(|(path, sha)| ((*path).to_string(), (*sha).to_string())).collect()
}

/// SHA-256 digest of the embedded audit-plugin source tree (see
/// [`verify_audit_plugin_source_files`]); empty when the manifest is unavailable.
pub fn audit_plugin_tree_sha256() -> &'static str {
    AUDIT_PLUGIN_TREE_SHA256
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(digest.as_slice())
}

/// SHA-256 tree digest over `relpath + NUL + file_sha256_hex + LF` lines,
/// sorted by path. Matches the digest emitted by `build.rs`.
fn audit_plugin_tree_digest(entries: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (path, hex) in sorted {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(hex.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    hex_encode(digest.as_slice())
}

/// Verify downloaded audit-plugin source files against the embedded SHA-256
/// manifest: the file sets must match exactly (no missing, unexpected or
/// duplicate files), every file's SHA-256 must match, and the resulting tree
/// digest must equal `AUDIT_PLUGIN_TREE_SHA256`. Returns the tree digest.
pub fn verify_audit_plugin_source_files(files: &[(String, Vec<u8>)]) -> Result<String, String> {
    if !AUDIT_PLUGIN_MANIFEST_AVAILABLE {
        return Err(
            "embedded audit plugin source manifest is unavailable (built without the plugins/tea-audit directory); refusing to verify plugin source".into()
        );
    }
    let mut actual: BTreeMap<&str, &[u8]> = BTreeMap::new();
    for (path, bytes) in files {
        if actual.insert(path.as_str(), bytes.as_slice()).is_some() {
            return Err(format!("duplicate file in plugin source: `{path}`"));
        }
    }
    let expected: BTreeMap<&str, &str> = AUDIT_PLUGIN_FILES.iter().copied().collect();
    let missing: Vec<&str> = expected.keys().filter(|p| !actual.contains_key(**p)).copied().collect();
    if !missing.is_empty() {
        return Err(format!("plugin source is missing expected file(s): {}", missing.join(", ")));
    }
    let unexpected: Vec<&str> = actual.keys().filter(|p| !expected.contains_key(**p)).copied().collect();
    if !unexpected.is_empty() {
        return Err(format!("plugin source contains unexpected file(s): {}", unexpected.join(", ")));
    }
    let mut entries: Vec<(String, String)> = Vec::with_capacity(expected.len());
    for (path, want) in &expected {
        let got = sha256_hex(actual[*path]);
        if got != **want {
            return Err(format!("sha256 mismatch for `{path}`: expected {want}, got {got}"));
        }
        entries.push(((*path).to_string(), got));
    }
    let digest = audit_plugin_tree_digest(&entries);
    if digest != AUDIT_PLUGIN_TREE_SHA256 {
        return Err(format!("plugin source tree sha256 mismatch: expected {}, got {digest}", AUDIT_PLUGIN_TREE_SHA256));
    }
    Ok(digest)
}

/// File name of the audit plugin install record inside
/// `<config_dir>/plugins/tea-audit/`.
const AUDIT_PLUGIN_INSTALL_RECORD: &str = "INSTALL.json";
const AUDIT_PLUGIN_INSTALL_SCHEMA: u32 = 1;

/// Record written to `<config_dir>/plugins/tea-audit/INSTALL.json` after a
/// successful audit-plugin install and engine build. It records where the
/// installed source came from, which pinned ref was used and the SHA-256
/// manifest digest of the plugin source tree (`verified` = the source was
/// verified against the embedded manifest).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditPluginInstallRecord {
    pub schema: u32,
    /// `github` (pinned ref download, manifest-verified) or `local`
    /// (`TEA_AUDIT_PLUGIN_PATH` development source, trusted as-is).
    pub source: String,
    pub repo: String,
    pub source_ref: String,
    pub manifest_sha256: String,
    pub file_count: usize,
    pub verified: bool,
    pub installed_at_unix: u64,
}

/// Read the audit plugin install record written by [`install_audit_plugin`].
/// Returns `None` when the plugin/record is missing or unreadable, or when the
/// record's schema version is unsupported.
pub fn read_audit_plugin_install_record(config_dir: &Path) -> Option<AuditPluginInstallRecord> {
    let raw = std::fs::read_to_string(audit_plugin_dir(config_dir).join(AUDIT_PLUGIN_INSTALL_RECORD)).ok()?;
    let rec: AuditPluginInstallRecord = serde_json::from_str(&raw).ok()?;
    (rec.schema == AUDIT_PLUGIN_INSTALL_SCHEMA).then_some(rec)
}

/// Installation / activation state of the opt-in audit plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditPluginStatus {
    pub name: String,
    pub installed: bool,
    /// True only when installed **and** explicitly enabled in `plugins/state.json`.
    pub enabled: bool,
    /// True when the compiled plugin engine exists (`bin/tea-audit-plugin[.exe]`).
    #[serde(default)]
    pub ready: bool,
    pub version: String,
    pub path: String,
}

/// Location of the installed audit plugin (`<config_dir>/plugins/tea-audit`).
pub fn audit_plugin_dir(config_dir: &Path) -> PathBuf {
    plugins_root(config_dir).join(AUDIT_PLUGIN_NAME)
}

/// Hidden-console command builder (Windows GUI hosts must not flash a console
/// for the plugin engine / cargo).
fn quiet_command(program: &std::ffi::OsStr) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn audit_plugin_bin_in(plugin_dir: &Path) -> Option<PathBuf> {
    let bin_dir = plugin_dir.join("bin");
    let exe = if cfg!(windows) { format!("{AUDIT_PLUGIN_BIN}.exe") } else { AUDIT_PLUGIN_BIN.to_string() };
    let p = bin_dir.join(exe);
    if p.is_file() {
        return Some(p);
    }
    // Test / scripting fallback: a `.cmd` wrapper on Windows (run through cmd /C).
    #[cfg(windows)]
    {
        let cmd = bin_dir.join(format!("{AUDIT_PLUGIN_BIN}.cmd"));
        if cmd.is_file() {
            return Some(cmd);
        }
    }
    None
}

/// Path of the compiled audit plugin engine for `config_dir`, if installed.
/// `TEA_AUDIT_PLUGIN_BIN` overrides the location (development / tests).
pub fn audit_plugin_bin(config_dir: &Path) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("TEA_AUDIT_PLUGIN_BIN").filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    audit_plugin_bin_in(&audit_plugin_dir(config_dir))
}

/// Current state of the opt-in audit plugin. A plugin directory only counts as
/// installed when its `plugin.json` parses and names `tea-audit`; enabled
/// requires an explicit `true` entry in `plugins/state.json` (installing a
/// plugin always writes `false`); `ready` means the compiled plugin engine is
/// present.
pub fn audit_plugin_status(config_dir: &Path) -> AuditPluginStatus {
    let dir = audit_plugin_dir(config_dir);
    let manifest = read_manifest(&dir).ok().filter(|m| m.name == AUDIT_PLUGIN_NAME);
    let installed = manifest.is_some();
    let enabled = installed && load_state(config_dir).get(AUDIT_PLUGIN_NAME).copied().unwrap_or(false);
    let ready = installed && audit_plugin_bin_in(&dir).is_some();
    AuditPluginStatus {
        name: AUDIT_PLUGIN_NAME.to_string(),
        installed,
        enabled,
        ready,
        version: manifest.map(|m| m.version).unwrap_or_default(),
        path: if installed { dir.display().to_string() } else { String::new() },
    }
}

/// True when the audit gate should run: the `tea-audit` plugin is installed,
/// its compiled engine binary is present and it is enabled. Every audit call
/// site (the `plugin_market` tool, the `skill` first-use gate, the CLI install
/// gates and `te audit ...`) checks this; without it the gates are dormant.
pub fn audit_plugin_active(config_dir: &Path) -> bool {
    let st = audit_plugin_status(config_dir);
    st.enabled && st.ready
}

/// Invoke the compiled audit plugin engine with one JSON request (written to
/// stdin) and parse its single-JSON-object reply (stdout). See
/// `plugins/tea-audit/src/protocol.rs`.
pub fn call_audit_plugin(config_dir: &Path, request: &serde_json::Value) -> Result<serde_json::Value, String> {
    let bin =
        audit_plugin_bin(config_dir).ok_or_else(|| "tea-audit plugin engine is not installed (install the audit plugin in Settings → Plugins)".to_string())?;
    let mut cmd = quiet_command(bin.as_os_str());
    cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("failed to start audit plugin `{}`: {e}", bin.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(request.to_string().as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| format!("audit plugin failed: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let value: serde_json::Value = serde_json::from_str(stdout.trim()).map_err(|e| {
        let mut detail = stdout.trim().chars().take(300).collect::<String>();
        if !stderr.trim().is_empty() {
            detail.push_str(&format!(" [stderr: {}]", stderr.trim().chars().take(300).collect::<String>()));
        }
        format!("audit plugin returned invalid JSON ({e}): {detail}")
    })?;
    if let Some(err) = value.get("error").and_then(|e| e.as_str()) {
        return Err(err.to_string());
    }
    Ok(value)
}

/// Find `cargo` for building the plugin engine: `CARGO` env → `cargo` on PATH
/// → `<home>/.cargo/bin/cargo[.exe]`.
fn find_cargo() -> Option<PathBuf> {
    if let Some(c) = std::env::var_os("CARGO").filter(|p| !p.is_empty()) {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    if quiet_command(std::ffi::OsStr::new("cargo"))
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        return Some(PathBuf::from("cargo"));
    }
    if let Some(home) = tea_context::prompt::default_home_dir() {
        let exe = if cfg!(windows) { "cargo.exe" } else { "cargo" };
        let p = home.join(".cargo").join("bin").join(exe);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn copy_plugin_source_tree(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("create {}: {e}", dst.display()))?;
    let entries = std::fs::read_dir(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if name_s == "target" || name_s == "bin" || name_s.starts_with('.') {
            continue;
        }
        let target = dst.join(&name);
        let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            copy_plugin_source_tree(&path, &target)?;
        } else if meta.is_file() {
            std::fs::copy(&path, &target).map_err(|e| format!("copy {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// Installed rustup toolchains (`rustup toolchain list`), used as build
/// fallbacks when the inherited/default toolchain cannot build the plugin
/// (e.g. a rustup directory override on the Tea checkout does not apply to the
/// out-of-tree build directory, or the default MSVC toolchain is unavailable on
/// a Windows GNU-only machine). Windows GNU toolchains are preferred, then
/// non-nightly ones.
fn rustup_toolchains(cargo: &Path) -> Vec<String> {
    let rustup = match cargo.parent().map(|p| p.join(if cfg!(windows) { "rustup.exe" } else { "rustup" })) {
        Some(p) if p.is_file() => p,
        _ => PathBuf::from("rustup"),
    };
    let output = match quiet_command(rustup.as_os_str()).args(["toolchain", "list"]).stdin(std::process::Stdio::null()).output() {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };
    let mut names: Vec<String> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| l.split_whitespace().next().map(str::to_string)).filter(|n| !n.is_empty()).collect();
    names.sort_by_key(|n| (!n.contains("windows-gnu"), n.contains("nightly"), n.clone()));
    names
}

/// Compile the standalone `plugins/tea-audit` crate (`tea-audit-plugin` engine)
/// and place the result at `<plugin_dir>/bin/tea-audit-plugin[.exe]`.
///
/// The source is copied to an ASCII-only build directory (Windows `%PUBLIC%`,
/// else the temp dir) so non-ASCII user-profile paths never reach the toolchain.
/// Dependencies come from the plugin's own `Cargo.lock`; the first attempt is
/// offline (crates already cached by a Tea build), falling back to online.
/// Returns the installed binary path.
pub fn build_audit_plugin_binary(config_dir: &Path) -> Result<PathBuf, String> {
    let plugin_dir = audit_plugin_dir(config_dir);
    if !plugin_dir.join("Cargo.toml").is_file() {
        return Err(format!("audit plugin source is missing in {} (reinstall the plugin)", plugin_dir.display()));
    }
    if let Some(existing) = audit_plugin_bin_in(&plugin_dir) {
        return Ok(existing);
    }
    let cargo = find_cargo().ok_or_else(|| {
        "Rust toolchain not found: installing the audit plugin compiles its engine and needs `cargo` (install Rust or add `~/.cargo/bin` to PATH)".to_string()
    })?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let base = if cfg!(windows) {
        std::env::var_os("PUBLIC").map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(std::env::temp_dir)
    } else {
        std::env::temp_dir()
    };
    let build_dir = base.join(format!("tea-audit-build-{}-{stamp}", std::process::id()));
    let result = (|| -> Result<PathBuf, String> {
        copy_plugin_source_tree(&plugin_dir, &build_dir)?;
        let target_dir = build_dir.join("target");
        let manifest = build_dir.join("Cargo.toml");
        // Attempts: offline with the inherited toolchain, online, then each
        // installed rustup toolchain (preferring *-windows-gnu) — the Tea source
        // checkout pins its GNU toolchain via a directory override that does not
        // apply to this out-of-tree build directory.
        let mut attempts: Vec<(bool, Option<String>)> = vec![(true, None), (false, None)];
        for tc in rustup_toolchains(&cargo) {
            attempts.push((true, Some(tc.clone())));
            attempts.push((false, Some(tc)));
        }
        let mut last_err = String::new();
        let mut built = false;
        for (offline, toolchain) in attempts {
            let mut cmd = quiet_command(cargo.as_os_str());
            cmd.arg("build").arg("--release").arg("--locked").arg("--manifest-path").arg(&manifest);
            if offline {
                cmd.arg("--offline");
            }
            cmd.env("CARGO_TARGET_DIR", &target_dir);
            if let Some(tc) = &toolchain {
                cmd.env("RUSTUP_TOOLCHAIN", tc);
            }
            let output = cmd.output().map_err(|e| format!("failed to run cargo: {e}"))?;
            if output.status.success() {
                built = true;
                break;
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail = stderr.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
            last_err = format!("cargo build failed: {}", tail.trim());
        }
        if !built {
            return Err(format!("failed to compile the audit plugin engine ({last_err})"));
        }
        let exe = if cfg!(windows) { format!("{AUDIT_PLUGIN_BIN}.exe") } else { AUDIT_PLUGIN_BIN.to_string() };
        let built_bin = target_dir.join("release").join(&exe);
        if !built_bin.is_file() {
            return Err(format!("cargo build succeeded but {} is missing", built_bin.display()));
        }
        let bin_dir = plugin_dir.join("bin");
        std::fs::create_dir_all(&bin_dir).map_err(|e| format!("create {}: {e}", bin_dir.display()))?;
        let dest = bin_dir.join(&exe);
        std::fs::copy(&built_bin, &dest).map_err(|e| format!("install {}: {e}", dest.display()))?;
        Ok(dest)
    })();
    let _ = std::fs::remove_dir_all(&build_dir);
    result
}

/// Read the source files of a local audit-plugin directory using the same
/// walk rules as `build.rs` (skip `target`, `bin`, dot-prefixed entries and
/// symlinks; `/` separators, sorted by relative path). Used to compute the
/// manifest digest recorded for `TEA_AUDIT_PLUGIN_PATH` installs.
fn read_local_plugin_source_files(dir: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, Vec<u8>)>) -> Result<(), String> {
        let mut entries: Vec<std::fs::DirEntry> = std::fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            let file_type = entry.file_type().map_err(|e| format!("stat {}: {e}", entry.path().display()))?;
            if file_type.is_symlink() {
                continue;
            }
            let rel = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
            if file_type.is_dir() {
                if name == "target" || name == "bin" {
                    continue;
                }
                walk(&entry.path(), &rel, out)?;
            } else if file_type.is_file() {
                let bytes = std::fs::read(entry.path()).map_err(|e| format!("read {}: {e}", entry.path().display()))?;
                out.push((rel, bytes));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Install the opt-in `tea-audit` plugin on explicit user request (Settings →
/// Plugins → security audit plugin, or `te plugins install --name tea-audit`).
///
/// 1. Downloads only `plugins/tea-audit/` from [`AUDIT_PLUGIN_REPO`] at the
///    pinned [`AUDIT_PLUGIN_SOURCE_REF`] via the GitHub API (no full-repository
///    clone, no default-branch tracking), verifies the downloaded files
///    against the embedded SHA-256 manifest and installs the plugin
///    **disabled**;
/// 2. compiles its standalone Rust crate into `<plugin>/bin/tea-audit-plugin[.exe]`
///    (Tea's own binaries contain no audit engine);
/// 3. leaves enabling to a separate explicit user step;
/// 4. records provenance and manifest digest in
///    `<plugin>/INSTALL.json` ([`AuditPluginInstallRecord`]).
///
/// `TEA_AUDIT_PLUGIN_PATH` overrides the source with a local plugin directory
/// (development / offline / tests); local sources are trusted as-is and
/// recorded with `source: "local"`.
pub fn install_audit_plugin(config_dir: &Path) -> Result<PluginInfo, String> {
    let (info, source, source_ref, manifest_sha256, file_count, verified) =
        if let Some(path) = std::env::var_os("TEA_AUDIT_PLUGIN_PATH").filter(|p| !p.is_empty()) {
            let dir = PathBuf::from(path);
            if !dir.join("plugin.json").is_file() {
                return Err(format!("TEA_AUDIT_PLUGIN_PATH is not a plugin directory (missing plugin.json): {}", dir.display()));
            }
            let files = read_local_plugin_source_files(&dir)?;
            let entries: Vec<(String, String)> = files.iter().map(|(p, bytes)| (p.clone(), sha256_hex(bytes))).collect();
            let manifest_sha256 = audit_plugin_tree_digest(&entries);
            let file_count = files.len();
            let info = install(Path::new("."), config_dir, None, Some(&dir.to_string_lossy()), None)?;
            (info, "local".to_string(), "local".to_string(), manifest_sha256, file_count, false)
        } else {
            let verify: crate::sources::PluginSourceVerifier<'_> = &verify_audit_plugin_source_files;
            let info = crate::sources::install_github_plugin_dir_at(
                config_dir,
                AUDIT_PLUGIN_REPO,
                AUDIT_PLUGIN_DIR,
                AUDIT_PLUGIN_NAME,
                Some(AUDIT_PLUGIN_SOURCE_REF),
                Some(verify),
            )?;
            (info, "github".to_string(), AUDIT_PLUGIN_SOURCE_REF.to_string(), AUDIT_PLUGIN_TREE_SHA256.to_string(), AUDIT_PLUGIN_FILES.len(), true)
        };
    let plugin_dir = audit_plugin_dir(config_dir);
    if audit_plugin_bin_in(&plugin_dir).is_none() {
        build_audit_plugin_binary(config_dir)?;
    }
    let record = AuditPluginInstallRecord {
        schema: AUDIT_PLUGIN_INSTALL_SCHEMA,
        source,
        repo: AUDIT_PLUGIN_REPO.to_string(),
        source_ref,
        manifest_sha256,
        file_count,
        verified,
        installed_at_unix: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    };
    let json = serde_json::to_string_pretty(&record).map_err(|e| format!("serialize audit plugin install record: {e}"))?;
    crate::write_atomic(&plugin_dir.join(AUDIT_PLUGIN_INSTALL_RECORD), json.as_bytes())?;
    Ok(info)
}

fn enabled_manifests(config_dir: &Path) -> Vec<(PathBuf, PluginManifest)> {
    let state = load_state(config_dir);
    let mut out = Vec::new();
    for (dir, _, _) in installed_dirs(config_dir) {
        let Ok(manifest) = read_manifest(&dir) else { continue };
        if !state.get(&manifest.name).copied().unwrap_or(true) {
            continue;
        }
        out.push((dir, manifest));
    }
    out
}

/// Hooks contributed by installed, enabled plugins, paired with the plugin
/// name that declared each hook (plugin-name order).
pub fn enabled_plugin_hooks_with_source(config_dir: &Path) -> Vec<(String, PluginHook)> {
    let mut out = Vec::new();
    for (_, manifest) in enabled_manifests(config_dir) {
        for hook in manifest.hooks {
            out.push((manifest.name.clone(), hook));
        }
    }
    out
}

/// Hooks contributed by installed, enabled plugins (in plugin-name order).
pub fn enabled_plugin_hooks(config_dir: &Path) -> Vec<PluginHook> {
    enabled_plugin_hooks_with_source(config_dir).into_iter().map(|(_, h)| h).collect()
}

/// MCP server entries contributed by installed, enabled plugins, paired with
/// the plugin name that declared each entry (plugin-name order).
pub fn enabled_plugin_mcp_with_source(config_dir: &Path) -> Vec<(String, serde_json::Value)> {
    let mut out = Vec::new();
    for (_, manifest) in enabled_manifests(config_dir) {
        for entry in manifest.mcp {
            out.push((manifest.name.clone(), entry));
        }
    }
    out
}

/// MCP server entries contributed by installed, enabled plugins.
pub fn enabled_plugin_mcp(config_dir: &Path) -> Vec<serde_json::Value> {
    enabled_plugin_mcp_with_source(config_dir).into_iter().map(|(_, v)| v).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_workspace_plugins_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bundled_plugins_search_install_toggle_and_remove() {
        let root = tmp("bundled");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();

        // Catalog search with empty query lists all bundled plugins, uninstalled.
        let all = search(&cwd, &cfg, "");
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["debug-kit", "office-kit", "review-kit"], "{all:?}");
        assert!(all.iter().all(|p| !p.installed && p.source == "builtin" && p.enabled));
        let review = all.iter().find(|p| p.name == "review-kit").unwrap();
        assert_eq!(review.skills, 2);
        assert!(review.content.as_deref().unwrap().contains("\"name\": \"review-kit\""));
        assert!(review.content.as_deref().unwrap().contains("code-review-checklist"));

        // Token queries.
        let hits = search(&cwd, &cfg, "office docx");
        assert_eq!(hits[0].name, "office-kit");
        let hits = search(&cwd, &cfg, "commit");
        assert_eq!(hits[0].name, "review-kit");
        assert!(hits.iter().any(|p| p.name == "review-kit"));
        assert!(search(&cwd, &cfg, "zzz-nothing").is_empty());

        // Install bundled review-kit.
        let info = install(&cwd, &cfg, Some("review-kit"), None, None).unwrap();
        assert_eq!(info.name, "review-kit");
        assert_eq!(info.version, "1.0.0");
        assert_eq!(info.source, "installed");
        assert!(!info.enabled, "installing must not activate executable extensions");
        assert_eq!((info.skills, info.hooks, info.mcp), (2, 0, 0));
        assert!(cfg.join("plugins/review-kit/plugin.json").is_file());
        assert!(cfg.join("plugins/review-kit/skills/commit-message/SKILL.md").is_file());
        assert_eq!(list(&cwd, &cfg).len(), 1);

        // Search now reports it installed; it sorts first for empty query.
        let all = search(&cwd, &cfg, "");
        assert_eq!(all[0].name, "review-kit");
        assert!(all[0].installed && all[0].source == "installed" && !all[0].enabled);
        assert_eq!(all.len(), 3);

        // Skills remain inactive until the user explicitly enables the plugin.
        let skills = tea_context::discover_skills_in(&cwd, &cfg);
        assert!(skills.is_empty(), "{skills:?}");
        set_enabled(&cfg, "review-kit", true).unwrap();
        let skills = tea_context::discover_skills_in(&cwd, &cfg);
        let names: Vec<&str> = skills.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"commit-message"));
        assert!(names.contains(&"code-review-checklist"));
        assert!(!names.contains(&"docx-report"), "office-kit is not installed: {names:?}");

        // Disable → plugin skills disappear from discovery, state/list reflect it.
        let off = set_enabled(&cfg, "review-kit", false).unwrap();
        assert!(!off.enabled);
        let skills = tea_context::discover_skills_in(&cwd, &cfg);
        assert!(skills.is_empty(), "{skills:?}");
        assert!(!list(&cwd, &cfg)[0].enabled);
        let s = search(&cwd, &cfg, "review");
        let r = s.iter().find(|p| p.name == "review-kit").unwrap();
        assert!(r.installed && !r.enabled);

        // Re-enable.
        let on = set_enabled(&cfg, "review-kit", true).unwrap();
        assert!(on.enabled);
        assert_eq!(tea_context::discover_skills_in(&cwd, &cfg).len(), 2);

        // Validation / errors.
        assert!(install(&cwd, &cfg, Some("nope"), None, None).is_err());
        assert!(install(&cwd, &cfg, Some("Bad Name"), None, None).is_err());
        assert!(install(&cwd, &cfg, None, None, None).is_err());
        assert!(install(&cwd, &cfg, Some("review-kit"), Some("/x"), None).is_err());
        assert!(set_enabled(&cfg, "missing", true).is_err());
        assert!(remove(&cwd, &cfg, "missing").is_err());

        // Remove → catalog shows it as not installed again.
        assert!(remove(&cwd, &cfg, "review-kit").unwrap());
        assert!(list(&cwd, &cfg).is_empty());
        assert!(!cfg.join("plugins/review-kit").exists());
        let all = search(&cwd, &cfg, "");
        assert!(all.iter().all(|p| !p.installed));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_from_local_directory_with_hooks_mcp_and_limits() {
        let root = tmp("local");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();
        let src = root.join("local-plug");
        std::fs::create_dir_all(src.join("skills/extra")).unwrap();
        std::fs::write(
            src.join("plugin.json"),
            r#"{
  "name": "local-plug",
  "version": "0.2.0",
  "description": "A local test plugin",
  "author": "me",
  "hooks": [{"event": "pre_tool", "command": "echo hi", "matcher": "shell*", "timeout_ms": 1000}],
  "mcp": [{"name": "demo", "command": "demo-mcp", "args": ["--stdio"]}]
}"#,
        )
        .unwrap();
        std::fs::write(src.join("skills/extra/SKILL.md"), "---\nname: extra-skill\ndescription: from a local plugin\n---\nbody\n").unwrap();
        // Also drop a .git dir which must be skipped when copying.
        std::fs::create_dir_all(src.join(".git")).unwrap();
        std::fs::write(src.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

        let info = install(&cwd, &cfg, None, Some(src.to_str().unwrap()), None).unwrap();
        assert_eq!(info.name, "local-plug");
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.author, "me");
        assert_eq!((info.skills, info.hooks, info.mcp), (1, 1, 1));
        assert!(!info.enabled);
        assert!(!cfg.join("plugins/local-plug/.git").exists(), ".git must not be copied");
        assert!(cfg.join("plugins/local-plug/skills/extra/SKILL.md").is_file());

        // Hooks/MCP remain inactive after install and appear only on explicit enable.
        assert!(enabled_plugin_hooks(&cfg).is_empty());
        assert!(enabled_plugin_mcp(&cfg).is_empty());
        set_enabled(&cfg, "local-plug", true).unwrap();
        let hooks = enabled_plugin_hooks(&cfg);
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].event, "pre_tool");
        assert_eq!(hooks[0].matcher.as_deref(), Some("shell*"));
        assert_eq!(enabled_plugin_mcp(&cfg).len(), 1);
        let skills = tea_context::discover_skills_in(&cwd, &cfg);
        assert!(skills.iter().any(|(n, _)| n == "extra-skill"), "{skills:?}");
        set_enabled(&cfg, "local-plug", false).unwrap();
        assert!(enabled_plugin_hooks(&cfg).is_empty());
        assert!(enabled_plugin_mcp(&cfg).is_empty());
        assert!(tea_context::discover_skills_in(&cwd, &cfg).is_empty());
        set_enabled(&cfg, "local-plug", true).unwrap();

        // Invalid manifest (bad name) is rejected.
        let bad = root.join("bad-plug");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("plugin.json"), r#"{"name":"Bad Name!"}"#).unwrap();
        assert!(install(&cwd, &cfg, None, Some(bad.to_str().unwrap()), None).is_err());

        // Too many files rejected (> 200).
        let big = root.join("big-plug");
        std::fs::create_dir_all(big.join("skills")).unwrap();
        std::fs::write(big.join("plugin.json"), r#"{"name":"big-plug"}"#).unwrap();
        for i in 0..205 {
            std::fs::write(big.join("skills").join(format!("f{i}.txt")), "x").unwrap();
        }
        let err = install(&cwd, &cfg, None, Some(big.to_str().unwrap()), None).unwrap_err();
        assert!(err.contains("too many files"), "{err}");

        // Explicit skills dir escaping the plugin root is rejected.
        let esc = root.join("esc-plug");
        std::fs::create_dir_all(&esc).unwrap();
        std::fs::write(esc.join("plugin.json"), r#"{"name":"esc-plug","skills":["../outside"]}"#).unwrap();
        assert!(install(&cwd, &cfg, None, Some(esc.to_str().unwrap()), None).is_err());

        // No plugin.json in the source directory → error.
        let empty = root.join("empty-plug");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(install(&cwd, &cfg, None, Some(empty.to_str().unwrap()), None).is_err());

        // URL validation.
        assert!(install(&cwd, &cfg, None, None, Some("http://example.com/x.git")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn repo_plugin_search_and_install_only_use_plugins_scope() {
        let root = tmp("repo_scope");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();
        let repo = root.join("market-repo");
        write_file(
            &repo.join(".claude-plugin/marketplace.json"),
            r#"{"name":"demo","plugins":[{"name":"scope-plug","description":"scoped plugin","source":"./plugins/scope-plug"}]}"#,
        );
        write_file(&repo.join("plugins/scope-plug/.claude-plugin/plugin.json"), r#"{"name":"scope-plug","version":"0.5.0","description":"scoped plugin"}"#);
        write_file(&repo.join("plugins/scope-plug/skills/scope-plug-skill/SKILL.md"), "---\nname: scope-plug-skill\ndescription: scoped skill\n---\n");

        // Connected only in the skills scope: it must not contribute plugins.
        crate::sources::add_source_scoped(&cfg, repo.to_str().unwrap(), None, "skills").unwrap();
        assert!(
            search_all(&cwd, &cfg, "", None).iter().all(|p| p.name != "scope-plug" || p.source != "repo"),
            "skills-scope repositories must not contribute plugins"
        );
        assert!(crate::sources::install_source_plugin(&cfg, "scope-plug").is_err());

        // Connected independently in the plugins scope: now offered and installable.
        let rec = crate::sources::add_source_scoped(&cfg, repo.to_str().unwrap(), None, "plugins").unwrap();
        let hit = search_all(&cwd, &cfg, "", None).into_iter().find(|p| p.name == "scope-plug").expect("plugin from plugins-scope repo listed");
        assert_eq!(hit.source, "repo");
        assert_eq!(hit.ecosystem, "claude");
        let info = crate::sources::install_source_plugin(&cfg, "scope-plug").unwrap();
        assert_eq!(info.version, "0.5.0");
        assert!(!info.enabled);
        assert_eq!(info.skills, 1);

        // Removing the plugins-scope record leaves the skills-scope record intact.
        crate::sources::remove_source_scoped(&cfg, "plugins", &rec.id).unwrap();
        assert_eq!(crate::sources::list_sources_scoped(&cfg, "skills").len(), 1);
        assert!(search_all(&cwd, &cfg, "", None).iter().all(|p| p.name != "scope-plug" || p.source != "repo"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn installing_over_existing_plugin_replaces_it() {
        let root = tmp("replace");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();
        let i1 = install(&cwd, &cfg, Some("office-kit"), None, None).unwrap();
        assert_eq!(i1.skills, 1);
        let i2 = install(&cwd, &cfg, Some("office-kit"), None, None).unwrap();
        assert_eq!(i2.skills, 1);
        assert_eq!(list(&cwd, &cfg).len(), 1);
        assert!(cfg.join("plugins/office-kit/skills/docx-report/SKILL.md").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn search_all_lists_external_local_plugins_and_imports_them() {
        let root = tmp("external");
        let home = root.join("home");
        let cfg = root.join("cfg");
        let cwd = root.join("ws");
        std::fs::create_dir_all(&cwd).unwrap();
        // Claude Code installed plugin listed in installed_plugins.json.
        let plug = home.join(".claude/plugins/cache/demo-market/demo-plug/1.0.0");
        std::fs::create_dir_all(plug.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(plug.join("skills/ext-skill")).unwrap();
        std::fs::write(plug.join(".claude-plugin/plugin.json"), r#"{"name":"demo-plug","description":"From Claude","version":"1.0.0"}"#).unwrap();
        std::fs::write(plug.join("skills/ext-skill/SKILL.md"), "---\nname: ext-skill\ndescription: ext\n---\n").unwrap();
        std::fs::create_dir_all(home.join(".claude/plugins")).unwrap();
        std::fs::write(
            home.join(".claude/plugins/installed_plugins.json"),
            format!(r#"{{"version":2,"plugins":{{"demo-plug@demo-market":[{{"installPath":{:?}}}]}}}}"#, plug.to_string_lossy()),
        )
        .unwrap();

        // With home: listed as an importable Claude Code plugin.
        let all = search_all(&cwd, &cfg, "", Some(&home));
        let ext = all.iter().find(|p| p.name == "demo-plug").expect("external plugin listed");
        assert_eq!(ext.source, "claude");
        assert_eq!(ext.ecosystem, "claude");
        assert!(!ext.installed);
        assert_eq!(ext.skills, 1);
        assert!(ext.origin.as_deref().unwrap().contains("demo-market"));
        // Without home: absent.
        assert!(search_all(&cwd, &cfg, "", None).iter().all(|p| p.name != "demo-plug"));

        // Import by name converts it into Tea's plugin store (disabled until enabled).
        let info = crate::sources::install_external_plugin(&cfg, "demo-plug", &home).unwrap();
        assert_eq!(info.name, "demo-plug");
        assert!(!info.enabled);
        assert!(cfg.join("plugins/demo-plug/skills/ext-skill/SKILL.md").is_file());
        crate::plugins::set_enabled(&cfg, "demo-plug", true).unwrap();
        let skills = tea_context::discover_skills_in(&cwd, &cfg);
        assert!(skills.iter().any(|(n, _)| n == "ext-skill"), "{skills:?}");
        // Once imported the external entry is hidden (the installed Tea entry wins).
        let after = search_all(&cwd, &cfg, "", Some(&home));
        let matches: Vec<&PluginSearchResult> = after.iter().filter(|p| p.name == "demo-plug").collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].source, "installed");
        assert!(matches[0].installed && matches[0].enabled);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn write_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn claude_plugin_fixture(home: &Path, name: &str, market: &str, skill: &str) -> PathBuf {
        let plug = home.join(format!(".claude/plugins/cache/{market}/{name}/1.0.0"));
        write_file(&plug.join(".claude-plugin/plugin.json"), &format!(r#"{{"name":"{name}","description":"From Claude","version":"1.0.0"}}"#));
        write_file(&plug.join(format!("skills/{skill}/SKILL.md")), &format!("---\nname: {skill}\ndescription: ext\n---\n"));
        write_file(
            &home.join(".claude/plugins/installed_plugins.json"),
            &format!(r#"{{"version":2,"plugins":{{"{name}@{market}":[{{"installPath":{:?}}}]}}}}"#, plug.to_string_lossy()),
        );
        plug
    }

    #[test]
    fn external_plugin_remove_hides_without_deleting_source_and_persists() {
        let root = tmp("hide_external");
        let home = root.join("home");
        let cfg = root.join("cfg");
        let cwd = root.join("ws");
        std::fs::create_dir_all(&cwd).unwrap();
        let plug = claude_plugin_fixture(&home, "demo-plug", "demo-market", "ext-skill");
        // Same-named plugin installed by Codex (distinct ecosystem/origin).
        let codex_plug = home.join(".codex/plugins/demo-plug");
        write_file(&codex_plug.join(".codex-plugin/plugin.json"), r#"{"name":"demo-plug","description":"From Codex","version":"1.0.0"}"#);
        write_file(&codex_plug.join("skills/cx-skill/SKILL.md"), "---\nname: cx-skill\ndescription: codex ext\n---\n");

        let all = search_all(&cwd, &cfg, "", Some(&home));
        let ext = all.iter().find(|p| p.name == "demo-plug").expect("external plugin listed");
        assert_eq!(ext.source, "claude");
        assert_eq!(ext.ecosystem, "claude");
        assert!(!ext.installed && ext.removable);
        // Both external plugins contribute skills to prompt discovery initially.
        let prompted = tea_context::prompt::discover_external_skills_in(&cwd, &home, &cfg);
        assert!(prompted.iter().any(|s| s.name == "ext-skill"));
        assert!(prompted.iter().any(|s| s.name == "cx-skill"));

        // Removing hides it from Tea; Claude Code's files stay untouched.
        assert!(remove_with_home(&cwd, &cfg, "demo-plug", Some(&home)).unwrap());
        assert!(plug.join(".claude-plugin/plugin.json").is_file(), "Claude plugin source files stay");
        assert!(plug.join("skills/ext-skill/SKILL.md").is_file());
        // The same-named Codex plugin becomes visible (distinct identity).
        let all = search_all(&cwd, &cfg, "", Some(&home));
        let ext = all.iter().find(|p| p.name == "demo-plug").expect("codex plugin visible after hiding claude one");
        assert_eq!(ext.source, "codex");
        assert_eq!(ext.ecosystem, "codex");
        assert!(search_all(&cwd, &cfg, "claude", Some(&home)).iter().all(|p| p.name != "demo-plug"));
        // The hidden Claude plugin no longer contributes skills; Codex's still do.
        let prompted = tea_context::prompt::discover_external_skills_in(&cwd, &home, &cfg);
        assert!(prompted.iter().all(|s| s.name != "ext-skill"), "hidden Claude plugin must not contribute skills");
        assert!(prompted.iter().any(|s| s.name == "cx-skill"), "Codex plugin still contributes skills");
        // Registry persists on disk.
        let hidden = tea_context::prompt::load_hidden(&cfg);
        assert_eq!(hidden.plugins.len(), 1);
        assert_eq!(hidden.plugins[0].name, "demo-plug");
        assert_eq!(hidden.plugins[0].ecosystem, "claude");
        assert_eq!(hidden.plugins[0].scope, "external");
        let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(tea_context::prompt::hidden_registry_path(&cfg)).unwrap()).unwrap();
        assert!(raw["plugins"].is_array());
        // Hiding the Codex one too: no demo-plug remains visible; sources still intact.
        assert!(remove_with_home(&cwd, &cfg, "demo-plug", Some(&home)).unwrap());
        assert_eq!(tea_context::prompt::load_hidden(&cfg).plugins.len(), 2);
        assert!(search_all(&cwd, &cfg, "", Some(&home)).iter().all(|p| p.name != "demo-plug"));
        assert!(search_all(&cwd, &cfg, "demo", Some(&home)).iter().all(|p| p.name != "demo-plug"));
        let prompted = tea_context::prompt::discover_external_skills_in(&cwd, &home, &cfg);
        assert!(prompted.iter().all(|s| s.name != "ext-skill" && s.name != "cx-skill"), "{prompted:?}");
        assert!(codex_plug.join(".codex-plugin/plugin.json").is_file());
        assert!(plug.join(".claude-plugin/plugin.json").is_file());
        // Installed plugins list stays empty (nothing was installed in Tea).
        assert!(list(&cwd, &cfg).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn importing_external_plugin_clears_hidden_mark() {
        let root = tmp("import_clears");
        let home = root.join("home");
        let cfg = root.join("cfg");
        let cwd = root.join("ws");
        std::fs::create_dir_all(&cwd).unwrap();
        let plug = claude_plugin_fixture(&home, "demo-plug", "demo-market", "ext-skill");
        assert!(remove_with_home(&cwd, &cfg, "demo-plug", Some(&home)).unwrap());
        assert!(search_all(&cwd, &cfg, "", Some(&home)).iter().all(|p| p.name != "demo-plug"));
        assert_eq!(tea_context::prompt::load_hidden(&cfg).plugins.len(), 1);

        // Explicit import/install clears the hidden mark and installs the Tea copy.
        let info = crate::sources::install_external_plugin(&cfg, "demo-plug", &home).unwrap();
        assert_eq!(info.name, "demo-plug");
        assert!(!info.enabled);
        assert!(tea_context::prompt::load_hidden(&cfg).plugins.is_empty(), "hidden mark cleared on import");
        let all = search_all(&cwd, &cfg, "", Some(&home));
        let installed: Vec<&PluginSearchResult> = all.iter().filter(|p| p.name == "demo-plug").collect();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].source, "installed");
        assert!(installed[0].installed && installed[0].removable);
        assert!(plug.join("skills/ext-skill/SKILL.md").is_file(), "source plugin stays");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_skill_can_be_hidden_and_reinstall_clears_it() {
        let root = tmp("plugin_skill_hide");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();
        install(&cwd, &cfg, Some("office-kit"), None, None).unwrap();
        set_enabled(&cfg, "office-kit", true).unwrap();
        assert!(crate::skills::list_installed(&cwd, &cfg).iter().any(|s| s.name == "docx-report" && s.source == "plugin"));
        assert!(crate::skills::remove(&cwd, &cfg, "docx-report").unwrap());
        assert!(cfg.join("plugins/office-kit/skills/docx-report/SKILL.md").is_file(), "plugin files stay");
        assert!(crate::skills::list_installed(&cwd, &cfg).iter().all(|s| s.name != "docx-report"));
        assert!(tea_context::prompt::discover_skills_in(&cwd, &cfg).iter().all(|(n, _)| n != "docx-report"));
        // Reinstalling the plugin clears hidden plugin skills; enabling makes it visible again.
        install(&cwd, &cfg, Some("office-kit"), None, None).unwrap();
        assert!(tea_context::prompt::load_hidden(&cfg).skills.iter().all(|e| e.name != "docx-report"));
        set_enabled(&cfg, "office-kit", true).unwrap();
        assert!(tea_context::prompt::discover_skills_in(&cwd, &cfg).iter().any(|(n, _)| n == "docx-report"));
        assert!(crate::skills::list_installed(&cwd, &cfg).iter().any(|s| s.name == "docx-report"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Serializes tests that set the process-wide `TEA_AUDIT_PLUGIN_PATH`.
    static AUDIT_PLUGIN_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct EnvVar {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl EnvVar {
        fn set(key: &'static str, value: &Path) -> Self {
            let prev = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, prev }
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// Prebuilt engine stub: `install_audit_plugin` skips compilation when
    /// `bin/` already contains the engine binary (tests / scripting).
    fn write_audit_plugin_stub(bin_dir: &Path) {
        std::fs::create_dir_all(bin_dir).unwrap();
        let stub = r#"{"blocked":false,"from_cache":false,"verdict":"safe","summary":"ok","model":"stub","kind":"skill","id":"demo"}"#;
        #[cfg(windows)]
        std::fs::write(bin_dir.join("tea-audit-plugin.cmd"), format!("@echo off\r\nmore >nul\r\necho {}\r\n", stub)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = bin_dir.join("tea-audit-plugin");
            std::fs::write(&path, format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{}'\n", stub)).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// A fixture plugin directory mirroring `plugins/tea-audit/` in the repo.
    fn audit_plugin_fixture(root: &Path) -> PathBuf {
        let dir = root.join("repo-plugins/tea-audit");
        std::fs::create_dir_all(dir.join("skills/audit")).unwrap();
        std::fs::create_dir_all(dir.join("prompts")).unwrap();
        std::fs::write(
            dir.join("plugin.json"),
            r#"{"name":"tea-audit","version":"1.0.0","description":"Security audit plugin","author":"Tea","skills":["skills/audit"]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("skills/audit/SKILL.md"),
            "---\nname: audit\ndescription: Audit a third-party artifact for poison before install\n---\n\n# Audit\n",
        )
        .unwrap();
        std::fs::write(dir.join("prompts/audit_system.md"), "audit prompt fixture\n").unwrap();
        write_audit_plugin_stub(&dir.join("bin"));
        dir
    }

    /// The repository's `plugins/tea-audit/` files walked with the same rules
    /// as `build.rs` (skip `target`, `bin`, dot-prefixed entries and symlinks).
    fn repo_audit_plugin_source_files() -> Vec<(String, Vec<u8>)> {
        fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, Vec<u8>)>) {
            let mut entries: Vec<std::fs::DirEntry> = std::fs::read_dir(dir).unwrap().filter_map(Result::ok).collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                let file_type = entry.file_type().unwrap();
                if file_type.is_symlink() {
                    continue;
                }
                let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
                if file_type.is_dir() {
                    if name == "target" || name == "bin" {
                        continue;
                    }
                    walk(&entry.path(), &rel, out);
                } else if file_type.is_file() {
                    out.push((rel, std::fs::read(entry.path()).unwrap()));
                }
            }
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("plugins").join("tea-audit");
        let mut out = Vec::new();
        walk(&dir, "", &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    #[test]
    fn audit_plugin_embedded_manifest_matches_repo_plugin_tree() {
        if !AUDIT_PLUGIN_MANIFEST_AVAILABLE {
            return; // packaged crate without the repository plugin directory
        }
        let manifest = audit_plugin_source_manifest();
        assert!(!manifest.is_empty(), "embedded manifest lists the plugin source files");
        assert_eq!(audit_plugin_tree_sha256().len(), 64, "tree digest is a SHA-256 hex string");
        assert!(manifest.windows(2).all(|w| w[0].0 < w[1].0), "manifest paths are sorted");
        let paths: Vec<&str> = manifest.iter().map(|(p, _)| p.as_str()).collect();
        for expected in ["Cargo.lock", "Cargo.toml", "plugin.json", "prompts/audit_system.md", "skills/audit/SKILL.md"] {
            assert!(paths.contains(&expected), "{expected} missing from embedded manifest: {paths:?}");
        }
        assert!(paths.iter().all(|p| !p.starts_with('.') && !p.starts_with("target/") && !p.starts_with("bin/")));
        let files = repo_audit_plugin_source_files();
        let digest = verify_audit_plugin_source_files(&files).expect("repo plugins/tea-audit matches the embedded manifest");
        assert_eq!(digest, audit_plugin_tree_sha256());
        assert_eq!(paths.len(), files.len());
    }

    #[test]
    fn audit_plugin_source_verification_rejects_tampering_missing_and_extra_files() {
        if !AUDIT_PLUGIN_MANIFEST_AVAILABLE {
            return;
        }
        let files = repo_audit_plugin_source_files();

        // A single tampered byte fails with the affected file name.
        let mut tampered = files.clone();
        let path = {
            let (path, bytes) = tampered.iter_mut().find(|(p, _)| p.as_str() == "plugin.json").expect("plugin.json in plugin tree");
            bytes[0] ^= 0x01;
            path.clone()
        };
        let err = verify_audit_plugin_source_files(&tampered).expect_err("tampered byte must fail");
        assert!(err.contains("sha256 mismatch") && err.contains(path.as_str()), "{err}");

        // A missing expected file fails and names it.
        let missing: Vec<(String, Vec<u8>)> = files.iter().filter(|(p, _)| p.as_str() != "Cargo.lock").cloned().collect();
        let err = verify_audit_plugin_source_files(&missing).expect_err("missing file must fail");
        assert!(err.contains("missing") && err.contains("Cargo.lock"), "{err}");

        // An unexpected extra file fails and names it.
        let mut extra = files.clone();
        extra.push(("extra.txt".to_string(), b"surprise".to_vec()));
        let err = verify_audit_plugin_source_files(&extra).expect_err("unexpected file must fail");
        assert!(err.contains("unexpected") && err.contains("extra.txt"), "{err}");

        // A duplicate path is rejected as well.
        let mut duplicate = files.clone();
        duplicate.push(files[0].clone());
        let err = verify_audit_plugin_source_files(&duplicate).expect_err("duplicate file must fail");
        assert!(err.contains("duplicate") && err.contains(files[0].0.as_str()), "{err}");
    }

    #[test]
    fn local_audit_plugin_install_writes_install_record_matching_manifest() {
        let _env_lock = AUDIT_PLUGIN_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !AUDIT_PLUGIN_MANIFEST_AVAILABLE {
            return;
        }
        let root = tmp("audit_local_record");
        let cfg = root.join("cfg");
        let src = root.join("repo-plugins/tea-audit");
        for (rel, bytes) in repo_audit_plugin_source_files() {
            let path = src.join(&rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
        }
        write_audit_plugin_stub(&src.join("bin"));
        std::fs::create_dir_all(&cfg).unwrap();

        // No record before the plugin is installed.
        assert!(read_audit_plugin_install_record(&cfg).is_none());

        let _env = EnvVar::set("TEA_AUDIT_PLUGIN_PATH", &src);
        let info = install_audit_plugin(&cfg).expect("local audit plugin install");
        assert_eq!(info.name, "tea-audit");
        assert!(!info.enabled);
        let record = read_audit_plugin_install_record(&cfg).expect("INSTALL.json written after install + build");
        assert_eq!(record.schema, 1);
        assert_eq!(record.source, "local");
        assert_eq!(record.repo, AUDIT_PLUGIN_REPO);
        assert_eq!(record.source_ref, "local");
        assert!(!record.verified, "local dev source is trusted, not manifest-verified");
        assert_eq!(record.manifest_sha256, audit_plugin_tree_sha256(), "computed digest matches the embedded manifest (bin/ stub skipped)");
        assert_eq!(record.file_count, audit_plugin_source_manifest().len());
        assert!(record.installed_at_unix > 0);
        let raw = std::fs::read_to_string(audit_plugin_dir(&cfg).join("INSTALL.json")).unwrap();
        assert!(raw.contains("\n  \"schema\": 1,"), "INSTALL.json is pretty-printed: {raw}");
        assert_eq!(serde_json::from_str::<AuditPluginInstallRecord>(&raw).unwrap(), record);
        let st = audit_plugin_status(&cfg);
        assert!(st.installed && !st.enabled && st.ready, "{st:?}");
        drop(_env);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn audit_plugin_is_inactive_until_installed_and_enabled() {
        let _env_lock = AUDIT_PLUGIN_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp("audit_opt_in");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();
        let fixture = audit_plugin_fixture(&root);

        // Fresh config: not installed → the audit gate is dormant.
        let st = audit_plugin_status(&cfg);
        assert!(!st.installed && !st.enabled, "{st:?}");
        assert!(!audit_plugin_active(&cfg));

        // A state entry alone (no plugin files) must not activate the gate.
        std::fs::create_dir_all(cfg.join("plugins")).unwrap();
        std::fs::write(cfg.join("plugins/state.json"), r#"{"tea-audit": true}"#).unwrap();
        assert!(!audit_plugin_status(&cfg).installed);
        assert!(!audit_plugin_active(&cfg));

        // Plugin files without an explicit `state.json` entry: installed but NOT enabled.
        std::fs::create_dir_all(cfg.join("plugins/tea-audit/skills/audit")).unwrap();
        std::fs::write(cfg.join("plugins/tea-audit/plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        std::fs::remove_file(cfg.join("plugins/state.json")).unwrap();
        let st = audit_plugin_status(&cfg);
        assert!(st.installed && !st.enabled && !st.ready, "{st:?}");
        assert!(!audit_plugin_active(&cfg));
        // Enabled + files present but no compiled engine → still dormant.
        std::fs::write(cfg.join("plugins/state.json"), r#"{"tea-audit": true}"#).unwrap();
        let st = audit_plugin_status(&cfg);
        assert!(st.installed && st.enabled && !st.ready, "{st:?}");
        assert!(!audit_plugin_active(&cfg), "enabled without the compiled engine must stay dormant");
        std::fs::remove_file(cfg.join("plugins/state.json")).unwrap();
        std::fs::remove_dir_all(cfg.join("plugins/tea-audit")).unwrap();

        // Explicit install (Settings / `te plugins install --name tea-audit`) routes the
        // audit plugin name to install_audit_plugin; the local fixture stands in
        // for the GitHub-hosted plugin dir. Installed plugins start disabled.
        let _env = EnvVar::set("TEA_AUDIT_PLUGIN_PATH", &fixture);
        let info = install(&cwd, &cfg, Some("tea-audit"), None, None).expect("install audit plugin");
        assert_eq!(info.name, "tea-audit");
        assert!(!info.enabled, "installing must never enable the audit gate");
        assert!(cfg.join("plugins/tea-audit/plugin.json").is_file());
        assert!(cfg.join("plugins/tea-audit/skills/audit/SKILL.md").is_file());
        assert!(cfg.join("plugins/tea-audit/prompts/audit_system.md").is_file());
        let rec = read_audit_plugin_install_record(&cfg).expect("install record written");
        assert_eq!((rec.schema, rec.source.as_str(), rec.source_ref.as_str(), rec.verified), (1, "local", "local", false));
        assert_eq!(rec.manifest_sha256.len(), 64);
        assert_eq!(rec.file_count, 3, "bin/ stub is excluded from the source manifest");
        let st = audit_plugin_status(&cfg);
        assert!(st.installed && !st.enabled && st.ready && st.version == "1.0.0", "{st:?}");
        assert!(!audit_plugin_active(&cfg));
        assert!(tea_context::discover_skills_in(&cwd, &cfg).is_empty(), "disabled plugin skills stay hidden");

        // Enable → gate active and the `audit` skill becomes discoverable.
        set_enabled(&cfg, "tea-audit", true).unwrap();
        assert!(audit_plugin_active(&cfg));
        let skills = tea_context::discover_skills_in(&cwd, &cfg);
        assert!(skills.iter().any(|(n, _)| n == "audit"), "{skills:?}");
        // The compiled engine is reachable through the generic JSON bridge.
        let reply = call_audit_plugin(&cfg, &serde_json::json!({"op": "gate", "kind": "skill", "id": "demo", "ledger": "x"})).expect("stub engine replies");
        assert_eq!(reply["blocked"], false, "{reply}");
        assert_eq!(reply["verdict"], "safe", "{reply}");

        // Disable → dormant again; remove → gone entirely.
        set_enabled(&cfg, "tea-audit", false).unwrap();
        assert!(!audit_plugin_active(&cfg));
        assert!(remove(&cwd, &cfg, "tea-audit").unwrap());
        let st = audit_plugin_status(&cfg);
        assert!(!st.installed && !st.enabled, "{st:?}");
        assert!(!audit_plugin_active(&cfg));
        drop(_env);
        let _ = std::fs::remove_dir_all(&root);
    }
}
