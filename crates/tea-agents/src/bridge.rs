//! Ephemeral stdio MCP bridge (`tea-mcp-bridge`).
//!
//! A tiny, std-only newline-delimited JSON-RPC 2.0 MCP server that exposes a
//! **read-only** view of the Tea harness for one Tea-managed session:
//!
//! - effective skills (project `.tea/skills` / `.claude/skills` / `.agents/skills` /
//!   `.dsh/skills`, global `<tea_home>/skills`, enabled plugin skills, external
//!   Claude/Codex/DeepSeek skills), honouring the hidden registry;
//! - project/user rules (`AGENTS.md`, `CLAUDE.md`) and curated memory (`MEMORY.md`);
//! - enabled plugins with their skills, hooks, MCP server names and commands.
//!
//! The bridge never writes anything; it only reads Tea's config directory, the
//! workspace and (optionally) external skill roots. It is spawned by the external
//! agent as a normal stdio MCP server for the duration of a Tea-managed session and
//! exits when its stdin reaches EOF (session ended), so no daemon or persistent
//! endpoint exists.
//!
//! stdout carries only MCP protocol messages; diagnostics (never used for normal
//! operation) go to stderr.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

/// Default server key used in injected MCP configs.
pub const BRIDGE_SERVER_NAME: &str = "tea_harness";
/// Default vendor label for team-mode members that do not declare one.
pub const DEFAULT_TEAM_VENDOR: &str = "ext";
/// Sentence appended to the MCP `initialize` instructions in team mode.
pub const TEAM_INSTRUCTIONS: &str = "This bridge is in team mode: team coordination tools (team_status, team_inbox, team_task_list/create/update/comment, team_message_send, team_member_read) connect the agent to the shared workspace Team board; interop bus tools (agent_list, agent_status, agent_transcript, agent_tasks, agent_send, agent_inbox, agent_handoff) let every agent read other agents' status, tasks, progress and chat transcripts and hand off work. Start with team_status and agent_list, check team_inbox and agent_inbox for messages, and use agent_transcript to read another agent's conversation before acting.";
/// Binary name installed next to `te` / `tea-native`.
pub const BRIDGE_BIN_NAME: &str = "tea-mcp-bridge";
/// MCP protocol revision advertised when the client does not send one.
pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
/// Maximum characters returned by a single load tool call.
pub const MAX_LOAD_CHARS: usize = 32_000;
const MAX_INDEX_ITEMS: usize = 40;
const MAX_INDEX_CHARS: usize = 1600;
const DEFAULT_SEARCH_LIMIT: usize = 20;
const MAX_SEARCH_LIMIT: usize = 200;

/// Runtime configuration of one bridge process.
#[derive(Debug, Clone)]
pub struct BridgeConfig {
    /// Workspace whose project skills / rules are exposed.
    pub cwd: PathBuf,
    /// Tea home (`~/.tea` or an explicit `--config-dir`).
    pub config_dir: PathBuf,
    /// Informational Tea session key (`claude:<id>`, `codex:<id>`, `acp:...`).
    pub session: Option<String>,
    /// Home directory used to find skills installed by Claude Code / Codex /
    /// DeepSeek (`~/.claude/skills`, ...). `None` disables external skill discovery.
    pub home: Option<PathBuf>,
    /// Team mode: also expose the `team_*` coordination tools over the shared
    /// workspace Team board and join the acting member on it.
    pub team: bool,
    /// Explicit team member id (e.g. `claude:abc`). When `None`, a stable
    /// per-process `ext:<vendor>:<pid><nanos>` id is generated.
    pub team_member: Option<String>,
    /// Vendor recorded for the team member; defaults to the explicit member id
    /// prefix, then [`DEFAULT_TEAM_VENDOR`].
    pub team_vendor: Option<String>,
    /// Friendly team display name (defaults to the member id).
    pub team_name: Option<String>,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self { cwd: PathBuf::new(), config_dir: PathBuf::new(), session: None, home: None, team: false, team_member: None, team_vendor: None, team_name: None }
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl BridgeConfig {
    /// Parse `--cwd`, `--config-dir` (`--tea-home` alias), `--session`, `--home`,
    /// team-mode flags `--mode <bridge|team>`, `--vendor`, `--member`, `--name`,
    /// and the positional `team` mode selector (`tea-mcp-bridge team --cwd ...`).
    ///
    /// Env defaults: `TEA_TEAM_MODE=team`, `TEA_TEAM_MEMBER` (non-empty implies
    /// team mode), `TEA_TEAM_VENDOR`, `TEA_TEAM_NAME`. Explicit flags win over env.
    /// Unknown flags are ignored for forward compatibility.
    pub fn parse_args<I>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = String>,
    {
        let mut cwd: Option<PathBuf> = None;
        let mut config_dir: Option<PathBuf> = None;
        let mut session: Option<String> = None;
        let mut home: Option<PathBuf> = None;
        let mut team = non_empty_env("TEA_TEAM_MODE").map(|m| m.eq_ignore_ascii_case("team")).unwrap_or(false);
        let mut team_member = non_empty_env("TEA_TEAM_MEMBER");
        if team_member.is_some() {
            team = true;
        }
        let mut team_vendor = non_empty_env("TEA_TEAM_VENDOR");
        let mut team_name = non_empty_env("TEA_TEAM_NAME");
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            let (key, inline) = match arg.split_once('=') {
                Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(v.to_string())),
                _ => (arg.clone(), None),
            };
            let mut value = |name: &str| -> Result<String, String> {
                if let Some(v) = inline.clone() {
                    return Ok(v);
                }
                it.next().ok_or_else(|| format!("tea-mcp-bridge: missing value for {name}"))
            };
            match key.as_str() {
                "--cwd" => cwd = Some(PathBuf::from(value("--cwd")?)),
                "--config-dir" | "--tea-home" => config_dir = Some(PathBuf::from(value("--config-dir")?)),
                "--session" => session = Some(value("--session")?),
                "--home" => home = Some(PathBuf::from(value("--home")?)),
                "--mode" => {
                    let mode = value("--mode")?;
                    team = match mode.trim().to_ascii_lowercase().as_str() {
                        "team" => true,
                        "bridge" => false,
                        other => return Err(format!("tea-mcp-bridge: unknown --mode `{other}` (expected bridge|team)")),
                    };
                }
                "--vendor" => team_vendor = Some(value("--vendor")?),
                "--member" => team_member = Some(value("--member")?),
                "--name" => team_name = Some(value("--name")?),
                "team" if inline.is_none() => team = true,
                _ => {}
            }
        }
        let cwd = cwd.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let config_dir = config_dir.unwrap_or_else(tea_config::default_config_dir);
        let cwd = absolute(cwd);
        let config_dir = absolute(config_dir);
        let home = match home {
            Some(h) => Some(absolute(h)),
            None => default_home(&config_dir),
        };
        Ok(Self { cwd, config_dir, session, home, team, team_member, team_vendor, team_name })
    }
}

/// Stable per-process suffix for auto-generated team member ids.
fn auto_team_member_suffix() -> &'static str {
    static SUFFIX: OnceLock<String> = OnceLock::new();
    SUFFIX.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        format!("{:x}{:x}", std::process::id(), (nanos & 0xffff_ffff) as u32)
    })
}

/// Resolve the acting team member id and vendor for `cfg`.
///
/// An explicit `team_member` wins; its vendor is `team_vendor`, else the id
/// prefix before `:` (falling back to [`DEFAULT_TEAM_VENDOR`]). Without an
/// explicit member, a stable per-process `ext:<vendor>:<pid><nanos>` id is
/// used with vendor `team_vendor` or [`DEFAULT_TEAM_VENDOR`].
pub fn resolve_team_member(cfg: &BridgeConfig) -> (String, String) {
    let explicit_vendor = cfg.team_vendor.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    if let Some(member) = cfg.team_member.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        let vendor = explicit_vendor.unwrap_or_else(|| {
            let prefix = member.split(':').next().unwrap_or("").trim();
            if prefix.is_empty() || prefix == member {
                DEFAULT_TEAM_VENDOR.to_string()
            } else {
                prefix.to_string()
            }
        });
        return (member.to_string(), vendor);
    }
    let vendor = explicit_vendor.unwrap_or_else(|| DEFAULT_TEAM_VENDOR.to_string());
    (format!("ext:{vendor}:{}", auto_team_member_suffix()), vendor)
}

fn join_params(cfg: &BridgeConfig, member: &str, vendor: &str) -> tea_team::MemberJoin {
    tea_team::MemberJoin {
        member_id: member.to_string(),
        vendor: vendor.to_string(),
        name: cfg.team_name.clone().map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| member.to_string()),
        attached: true,
        session_key: cfg.session.clone(),
        session_id: None,
        cwd: Some(cfg.cwd.display().to_string()),
        branch: None,
        worktree: None,
    }
}

/// Discover the workspace board and ensure the acting team member has joined (best effort).
fn ensure_team_member(cfg: &BridgeConfig) -> (tea_team::Board, String) {
    let board = tea_team::Board::discover(&cfg.cwd, &cfg.config_dir);
    let (member, vendor) = resolve_team_member(cfg);
    if !board.is_member(&member).unwrap_or(false) {
        let _ = board.join_member(&join_params(cfg, &member, &vendor));
    }
    (board, member)
}

fn absolute(p: PathBuf) -> PathBuf {
    std::path::absolute(&p).unwrap_or(p)
}

/// Default home for external skill discovery: the parent of a `.tea` config dir
/// (so `~/.tea` pairs with `~`), else the user's home directory from the
/// environment.
fn default_home(config_dir: &Path) -> Option<PathBuf> {
    if config_dir.file_name().and_then(|n| n.to_str()) == Some(".tea") {
        if let Some(parent) = config_dir.parent() {
            return Some(parent.to_path_buf());
        }
    }
    crate::paths::home_dir()
}

// ---------------------------------------------------------------------------
// Skills
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    /// `tea` | `claude` | `codex` | `deepseek`
    pub ecosystem: String,
    /// Human-readable origin: `.tea/skills`, plugin name, `~/.claude/skills`, ...
    pub origin: String,
    /// `project` | `global` | `plugin` | `external`
    pub scope: String,
    pub plugin: Option<String>,
    /// `SKILL.md` path discovered by scanning allowed roots.
    pub path: PathBuf,
}

fn read_skill_dir(dir: &Path) -> Option<(String, String)> {
    let content = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let fallback = dir.file_name().and_then(|s| s.to_str()).unwrap_or("skill");
    Some(tea_context::prompt::parse_skill_md(&content, fallback))
}

fn push_skill(out: &mut Vec<SkillEntry>, entry: SkillEntry) {
    if !out.iter().any(|s| s.name == entry.name) {
        out.push(entry);
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_skill_root(
    root: &Path,
    ecosystem: &str,
    origin: &str,
    scope: &str,
    plugin: Option<&str>,
    hidden: Option<&[tea_context::prompt::HiddenEntry]>,
    hidden_ecosystem: &str,
    hidden_origin: &str,
    out: &mut Vec<SkillEntry>,
) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        let skill_file = dir.join("SKILL.md");
        if !skill_file.is_file() {
            continue;
        }
        let Some((name, description)) = read_skill_dir(&dir) else { continue };
        if let Some(hidden) = hidden {
            let probe = tea_context::prompt::HiddenEntry {
                name: name.clone(),
                ecosystem: hidden_ecosystem.to_string(),
                origin: hidden_origin.to_string(),
                path: Some(skill_file.display().to_string()),
                scope: scope.to_string(),
            };
            if tea_context::prompt::hidden_contains(hidden, &probe) {
                continue;
            }
        }
        push_skill(
            out,
            SkillEntry {
                name,
                description,
                ecosystem: ecosystem.to_string(),
                origin: origin.to_string(),
                scope: scope.to_string(),
                plugin: plugin.map(str::to_string),
                path: skill_file,
            },
        );
    }
}

fn plugin_enabled_map(config_dir: &Path) -> BTreeMap<String, bool> {
    let path = config_dir.join("plugins").join("state.json");
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn safe_relative_skill_dir(rel: &str) -> Option<PathBuf> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return None;
    }
    if !rel_path.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    Some(rel_path.to_path_buf())
}

/// Mirrors `tea_context::prompt::discover_skills_in`'s plugin scan: enabled plugins
/// from `<config_dir>/plugins/*` (dot dirs skipped), explicit `skills` entries or
/// `skills/*/SKILL.md`, filtered through the hidden registry.
fn scan_plugin_skills(config_dir: &Path, hidden: &[tea_context::prompt::HiddenEntry], out: &mut Vec<SkillEntry>) {
    let plugins_root = config_dir.join("plugins");
    let Ok(entries) = std::fs::read_dir(&plugins_root) else { return };
    let state = plugin_enabled_map(config_dir);
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).map(|n| !n.starts_with('.')).unwrap_or(false))
        .collect();
    dirs.sort();
    for dir in dirs {
        let dir_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let Ok(raw) = std::fs::read_to_string(dir.join("plugin.json")) else { continue };
        let Ok(manifest) = serde_json::from_str::<Value>(&raw) else { continue };
        let name = manifest.get("name").and_then(|v| v.as_str()).unwrap_or(&dir_name).to_string();
        if !state.get(&name).copied().unwrap_or(true) {
            continue;
        }
        let explicit: Vec<String> =
            manifest.get("skills").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        if !explicit.is_empty() {
            for rel in explicit {
                let Some(rel_path) = safe_relative_skill_dir(&rel) else { continue };
                let skill_dir = dir.join(rel_path);
                let Some((skill_name, skill_desc)) = read_skill_dir(&skill_dir) else { continue };
                let probe = tea_context::prompt::HiddenEntry {
                    name: skill_name.clone(),
                    ecosystem: "tea".to_string(),
                    origin: name.clone(),
                    path: Some(skill_dir.join("SKILL.md").display().to_string()),
                    scope: "plugin".to_string(),
                };
                if tea_context::prompt::hidden_contains(hidden, &probe) {
                    continue;
                }
                push_skill(
                    out,
                    SkillEntry {
                        name: skill_name,
                        description: skill_desc,
                        ecosystem: "tea".to_string(),
                        origin: name.clone(),
                        scope: "plugin".to_string(),
                        plugin: Some(name.clone()),
                        path: skill_dir.join("SKILL.md"),
                    },
                );
            }
        } else {
            scan_skill_root(&dir.join("skills"), "tea", &name, "plugin", Some(&name), Some(hidden), "tea", &name, out);
        }
    }
}

/// Effective skills for this bridge's workspace, in the same precedence order as
/// Tea's own skill index: project roots → global `<config_dir>/skills` → enabled
/// plugin skills → external Claude/Codex/DeepSeek skills (first name wins).
pub fn effective_skills(cfg: &BridgeConfig) -> Vec<SkillEntry> {
    let hidden = tea_context::prompt::load_hidden(&cfg.config_dir);
    let mut out: Vec<SkillEntry> = Vec::new();
    let project_roots: [(&str, PathBuf); 4] = [
        (".tea/skills", cfg.cwd.join(".tea").join("skills")),
        (".claude/skills", cfg.cwd.join(".claude").join("skills")),
        (".agents/skills", cfg.cwd.join(".agents").join("skills")),
        (".dsh/skills", cfg.cwd.join(".dsh").join("skills")),
    ];
    for (origin, root) in &project_roots {
        let ecosystem = tea_context::prompt::project_skill_ecosystem(origin);
        scan_skill_root(root, ecosystem, origin, "project", None, Some(&hidden.skills), ecosystem, origin, &mut out);
    }
    scan_skill_root(&cfg.config_dir.join("skills"), "tea", "global", "global", None, None, "tea", "", &mut out);
    scan_plugin_skills(&cfg.config_dir, &hidden.skills, &mut out);
    if let Some(home) = &cfg.home {
        for s in tea_context::prompt::discover_external_skills_in(&cfg.cwd, home, &cfg.config_dir) {
            push_skill(
                &mut out,
                SkillEntry {
                    name: s.name,
                    description: s.description,
                    ecosystem: s.ecosystem.to_string(),
                    origin: s.origin,
                    scope: "external".to_string(),
                    plugin: s.plugin,
                    path: s.path,
                },
            );
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn skill_json(s: &SkillEntry) -> Value {
    json!({
        "name": s.name,
        "description": s.description,
        "scope": s.scope,
        "origin": s.origin,
        "ecosystem": s.ecosystem,
        "plugin": s.plugin,
    })
}

// ---------------------------------------------------------------------------
// Rules / memory
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RuleEntry {
    pub id: String,
    pub title: String,
    /// Display path of the source file.
    pub source: String,
    /// `global` | `project`
    pub scope: String,
    /// `rule` | `memory`
    pub kind: String,
    pub path: PathBuf,
    /// Content capped at [`MAX_LOAD_CHARS`].
    pub content: String,
    pub chars: usize,
    pub truncated: bool,
}

fn read_capped(path: &Path, cap_chars: usize) -> Option<(String, usize, bool)> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let total = text.chars().count();
    if total > cap_chars {
        let mut s: String = text.chars().take(cap_chars).collect();
        s.push_str("\n[... truncated ...]");
        Some((s, total, true))
    } else {
        Some((text, total, false))
    }
}

fn unique_id(used: &mut Vec<String>, base: &str) -> String {
    if !used.iter().any(|u| u == base) {
        used.push(base.to_string());
        return base.to_string();
    }
    let mut n = 2;
    loop {
        let candidate = format!("{base}-{n}");
        if !used.iter().any(|u| u == &candidate) {
            used.push(candidate.clone());
            return candidate;
        }
        n += 1;
    }
}

/// Effective rules and curated memory for this workspace:
/// global `<config_dir>/AGENTS.md` / `MEMORY.md`, ancestor `AGENTS.md` files,
/// workspace `AGENTS.md` / `CLAUDE.md`, and project `.tea/MEMORY.md`.
pub fn effective_rules(cfg: &BridgeConfig) -> Vec<RuleEntry> {
    let mut out: Vec<RuleEntry> = Vec::new();
    let mut used: Vec<String> = Vec::new();
    let push = |out: &mut Vec<RuleEntry>, used: &mut Vec<String>, id_base: &str, title: &str, scope: &str, kind: &str, path: PathBuf| {
        if !path.is_file() {
            return;
        }
        let Some((content, chars, truncated)) = read_capped(&path, MAX_LOAD_CHARS) else { return };
        if content.trim().is_empty() {
            return;
        }
        let id = unique_id(used, id_base);
        out.push(RuleEntry {
            id,
            title: title.to_string(),
            source: path.display().to_string(),
            scope: scope.to_string(),
            kind: kind.to_string(),
            path,
            content,
            chars,
            truncated,
        });
    };

    let global_agents = cfg.config_dir.join("AGENTS.md");
    push(&mut out, &mut used, "agents:global", "Global AGENTS.md", "global", "rule", global_agents.clone());
    let global_memory = cfg.config_dir.join("MEMORY.md");
    push(&mut out, &mut used, "memory:global", "Global MEMORY.md", "global", "memory", global_memory);

    let mut chain: Vec<PathBuf> = Vec::new();
    let mut cur = Some(cfg.cwd.clone());
    while let Some(dir) = cur {
        chain.push(dir.clone());
        cur = dir.parent().map(Path::to_path_buf);
    }
    chain.reverse();
    for dir in &chain {
        let is_cwd = dir == &cfg.cwd;
        for name in ["AGENTS.md", "CLAUDE.md"] {
            if !is_cwd && name == "CLAUDE.md" {
                continue;
            }
            let path = dir.join(name);
            if path == global_agents {
                continue;
            }
            if is_cwd {
                let base = if name == "CLAUDE.md" { "claude:project" } else { "agents:project" };
                let title = if name == "CLAUDE.md" { "Project CLAUDE.md" } else { "Project AGENTS.md" };
                push(&mut out, &mut used, base, title, "project", "rule", path);
            } else {
                let dir_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("parent");
                let base = format!("agents:{dir_name}");
                let title = format!("AGENTS.md ({dir_name})");
                push(&mut out, &mut used, &base, &title, "project", "rule", path);
            }
        }
    }
    let project_memory = cfg.cwd.join(".tea").join("MEMORY.md");
    push(&mut out, &mut used, "memory:project", "Project MEMORY.md", "project", "memory", project_memory);
    out
}

fn rule_json(r: &RuleEntry) -> Value {
    json!({
        "id": r.id,
        "title": r.title,
        "source": r.source,
        "scope": r.scope,
        "kind": r.kind,
        "chars": r.chars,
    })
}

fn normalize_for_match(raw: &str) -> String {
    let s = raw.trim().replace('\\', "/");
    let s = s.trim_end_matches('/');
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s.to_string()
    }
}

fn find_rule<'a>(rules: &'a [RuleEntry], query: &str) -> Result<&'a RuleEntry, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("rule `name` is required (see `tea_rules_list`)".into());
    }
    if let Some(r) = rules.iter().find(|r| r.id.eq_ignore_ascii_case(q)) {
        return Ok(r);
    }
    let norm = normalize_for_match(q);
    if let Some(r) = rules.iter().find(|r| normalize_for_match(&r.source) == norm) {
        return Ok(r);
    }
    let matches: Vec<&RuleEntry> =
        rules.iter().filter(|r| r.path.file_name().and_then(|n| n.to_str()).map(|n| n.eq_ignore_ascii_case(q)).unwrap_or(false)).collect();
    match matches.len() {
        0 => Err(format!("rule not found: {query}. Call `tea_rules_list` for available rule ids.")),
        1 => Ok(matches[0]),
        _ => {
            let ids: Vec<String> = matches.iter().map(|r| r.id.clone()).collect();
            Err(format!("`{query}` matches multiple rules ({}); pass one of those ids instead", ids.join(", ")))
        }
    }
}

// ---------------------------------------------------------------------------
// Plugins / commands
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CommandEntry {
    pub name: String,
    pub plugin: String,
    pub description: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct PluginSummary {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub path: String,
    pub skills: Vec<String>,
    pub commands: Vec<CommandEntry>,
    pub hooks: Vec<Value>,
    pub mcp_servers: Vec<String>,
}

fn plugin_manifest(dir: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(dir.join("plugin.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Markdown instruction files under `<plugin>/commands/*.md` (if a plugin ships
/// the loose Claude-style commands layout). Tea's own plugins usually import
/// commands as skills instead, which are listed under `skills`.
fn plugin_commands(plugin: &str, dir: &Path) -> Vec<CommandEntry> {
    let root = dir.join("commands");
    let Ok(entries) = std::fs::read_dir(&root) else { return Vec::new() };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()).map(|x| x.eq_ignore_ascii_case("md")).unwrap_or(false))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let Some(name) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
        let description = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| text.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| l.trim_start_matches('#').trim().to_string()))
            .unwrap_or_default();
        out.push(CommandEntry { name, plugin: plugin.to_string(), description, path });
    }
    out
}

/// Enabled installed Tea plugins under `<config_dir>/plugins` with their skills,
/// commands, hooks and MCP server names.
pub fn list_plugins(cfg: &BridgeConfig) -> Vec<PluginSummary> {
    let skills = effective_skills(cfg);
    let infos = tea_workspace::plugins::list(&cfg.cwd, &cfg.config_dir);
    let mut out = Vec::new();
    for info in infos.into_iter().filter(|p| p.enabled) {
        let dir = PathBuf::from(&info.path);
        let manifest = plugin_manifest(&dir);
        let mut hooks = Vec::new();
        let mut mcp_servers = Vec::new();
        if let Some(m) = &manifest {
            if let Some(arr) = m.get("hooks").and_then(|v| v.as_array()) {
                for h in arr {
                    let event = h.get("event").and_then(|v| v.as_str()).unwrap_or("");
                    let command = h.get("command").and_then(|v| v.as_str()).unwrap_or("");
                    if event.is_empty() || command.trim().is_empty() {
                        continue;
                    }
                    hooks.push(json!({
                        "event": event,
                        "command": command,
                        "matcher": h.get("matcher").cloned().unwrap_or(Value::Null),
                        "timeout_ms": h.get("timeout_ms").cloned().unwrap_or(Value::Null),
                    }));
                }
            }
            if let Some(arr) = m.get("mcp").and_then(|v| v.as_array()) {
                for srv in arr {
                    if let Some(name) = srv.get("name").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                        mcp_servers.push(name.to_string());
                    }
                }
            }
        }
        let plugin_skills: Vec<String> = skills.iter().filter(|s| s.plugin.as_deref() == Some(info.name.as_str())).map(|s| s.name.clone()).collect();
        out.push(PluginSummary {
            name: info.name.clone(),
            version: info.version.clone(),
            description: info.description.clone(),
            author: info.author.clone(),
            path: info.path.clone(),
            skills: plugin_skills,
            commands: plugin_commands(&info.name, &dir),
            hooks,
            mcp_servers,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn all_commands(cfg: &BridgeConfig) -> Vec<CommandEntry> {
    let mut out: Vec<CommandEntry> = Vec::new();
    for p in list_plugins(cfg) {
        out.extend(p.commands);
    }
    out.sort_by(|a, b| a.plugin.cmp(&b.plugin).then_with(|| a.name.cmp(&b.name)));
    out
}

fn plugin_root(cfg: &BridgeConfig, plugin: &str) -> PathBuf {
    cfg.config_dir.join("plugins").join(plugin)
}

/// Load one plugin command's instruction content (only enabled plugins).
fn load_command(cfg: &BridgeConfig, query: &str) -> Result<(CommandEntry, String, usize, bool), String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("command `name` is required (see `tea_commands_list`)".into());
    }
    let commands = all_commands(cfg);
    let (plugin_filter, name_filter) = match q.split_once(':') {
        Some((plugin, name)) => (Some(plugin), name),
        None => (None, q),
    };
    let matches: Vec<&CommandEntry> = commands
        .iter()
        .filter(|c| c.name.eq_ignore_ascii_case(name_filter) && plugin_filter.map(|p| c.plugin.eq_ignore_ascii_case(p)).unwrap_or(true))
        .collect();
    let entry = match matches.len() {
        0 => return Err(format!("command not found: {query}. Call `tea_commands_list` for available commands.")),
        1 => matches[0].clone(),
        _ => {
            let names: Vec<String> = matches.iter().map(|c| format!("{}:{}", c.plugin, c.name)).collect();
            return Err(format!("`{query}` matches multiple commands ({}); qualify it as <plugin>:<command>", names.join(", ")));
        }
    };
    // Re-derive the path from the enabled plugin's commands dir and verify it stays there.
    let root = plugin_root(cfg, &entry.plugin).join("commands");
    let file_name = entry.path.file_name().ok_or_else(|| "invalid command path".to_string())?;
    let path = root.join(file_name);
    let canon_root = std::fs::canonicalize(&root).unwrap_or(root.clone());
    let canon_path = std::fs::canonicalize(&path).map_err(|_| format!("command not readable: {}", entry.name))?;
    if !canon_path.starts_with(&canon_root) {
        return Err("command path escapes the plugin commands directory".into());
    }
    let (content, chars, truncated) = read_capped(&canon_path, MAX_LOAD_CHARS).ok_or_else(|| format!("command not readable: {}", entry.name))?;
    Ok((entry, content, chars, truncated))
}

// ---------------------------------------------------------------------------
// Tool catalog
// ---------------------------------------------------------------------------

fn skills_index_hint(skills: &[SkillEntry]) -> String {
    if skills.is_empty() {
        return "No Tea harness skills are currently available for this workspace.".to_string();
    }
    let mut out = String::from("Available Tea skills (call `tea_skill_load` with the name to read SKILL.md before using it):");
    let mut shown = 0usize;
    for s in skills.iter().take(MAX_INDEX_ITEMS) {
        let desc = s.description.lines().next().unwrap_or("").trim();
        let line = if desc.is_empty() { format!("\n- {}", s.name) } else { format!("\n- {}: {}", s.name, crate::util::truncate_chars(desc, 100)) };
        if out.chars().count() + line.chars().count() > MAX_INDEX_CHARS {
            break;
        }
        out.push_str(&line);
        shown += 1;
    }
    if shown < skills.len() {
        out.push_str(&format!("\n… and {} more (use tea_skills_list / tea_skills_search).", skills.len() - shown));
    }
    out
}

/// MCP `tools/list` payload.
pub fn list_tools(cfg: &BridgeConfig) -> Value {
    let skills = effective_skills(cfg);
    let skill_list_desc = format!(
        "List the effective Tea harness skills for this workspace (read-only, hidden skills already filtered). \
         Call `tea_skill_load` with a skill name to read its full SKILL.md instructions before acting on it. {}",
        skills_index_hint(&skills)
    );
    let no_args = json!({"type": "object", "properties": {}, "additionalProperties": false});
    let tools = vec![
        json!({
            "name": "tea_harness_info",
            "description": "Describe the Tea harness capabilities bridged into this Tea-managed session: workspace, effective skills, rules/memory and enabled plugins. The bridge is read-only and lives only while the session is running.",
            "inputSchema": no_args.clone(),
        }),
        json!({
            "name": "tea_skills_list",
            "description": skill_list_desc,
            "inputSchema": no_args.clone(),
        }),
        json!({
            "name": "tea_skills_search",
            "description": "Search Tea harness skills by case-insensitive keyword match over name, description, origin and ecosystem.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Whitespace-separated keywords (all must match)"},
                    "limit": {"type": "integer", "description": "Maximum results (default 20, max 200)"}
                },
                "required": ["query"],
                "additionalProperties": false
            },
        }),
        json!({
            "name": "tea_skill_load",
            "description": "Load the full SKILL.md instructions of one Tea harness skill by name (from tea_skills_list / tea_skills_search).",
            "inputSchema": {
                "type": "object",
                "properties": {"name": {"type": "string", "description": "Skill name"}},
                "required": ["name"],
                "additionalProperties": false
            },
        }),
        json!({
            "name": "tea_rules_list",
            "description": "List effective project and global rules (AGENTS.md / CLAUDE.md) and curated memory (MEMORY.md) available through the Tea harness.",
            "inputSchema": no_args.clone(),
        }),
        json!({
            "name": "tea_rules_load",
            "description": "Load the full text of one rules/memory entry by id (from tea_rules_list), source path, or file name.",
            "inputSchema": {
                "type": "object",
                "properties": {"name": {"type": "string", "description": "Rule id (e.g. agents:project), source path, or file name"}},
                "required": ["name"],
                "additionalProperties": false
            },
        }),
        json!({
            "name": "tea_plugins_list",
            "description": "List enabled Tea harness plugins with their contributed skills, commands, hooks and MCP server names (read-only).",
            "inputSchema": no_args.clone(),
        }),
        json!({
            "name": "tea_commands_list",
            "description": "List loadable command/instruction resources shipped by enabled Tea plugins (`<plugin>/commands/*.md`). Skills contributed by plugins are listed by tea_skills_list.",
            "inputSchema": no_args.clone(),
        }),
        json!({
            "name": "tea_command_load",
            "description": "Load the instruction content of one plugin command (plain name or `<plugin>:<command>`).",
            "inputSchema": {
                "type": "object",
                "properties": {"name": {"type": "string", "description": "Command name or <plugin>:<command>"}},
                "required": ["name"],
                "additionalProperties": false
            },
        }),
    ];
    let mut tools = tools;
    if cfg.team {
        tools.extend(tea_team::tools::tool_defs());
        tools.extend(tea_bus::tools::tool_defs());
    }
    json!({ "tools": tools })
}

// ---------------------------------------------------------------------------
// tools/call
// ---------------------------------------------------------------------------

struct ToolOutcome {
    text: String,
    is_error: bool,
    structured: Option<Value>,
}

impl ToolOutcome {
    fn ok(text: String, structured: Option<Value>) -> Self {
        Self { text, is_error: false, structured }
    }
    fn err(text: String) -> Self {
        Self { text, is_error: true, structured: None }
    }
    fn into_json(self) -> Value {
        let mut obj = json!({
            "content": [{"type": "text", "text": self.text}],
            "isError": self.is_error,
        });
        if let Some(s) = self.structured {
            obj["structuredContent"] = s;
        }
        obj
    }
}

enum CallError {
    UnknownTool(String),
    InvalidParams(String),
}

impl CallError {
    fn rpc(self) -> (i64, String) {
        match self {
            CallError::UnknownTool(name) => (-32602, format!("Unknown tool: {name}")),
            CallError::InvalidParams(msg) => (-32602, format!("Invalid params: {msg}")),
        }
    }
}

fn required_string(args: &Value, key: &str) -> Result<String, CallError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CallError::InvalidParams(format!("missing required string argument `{key}`")))
}

fn call_team_tool(cfg: &BridgeConfig, name: &str, args: &Value) -> ToolOutcome {
    let (board, member) = ensure_team_member(cfg);
    match tea_team::tools::call_tool(&board, &member, name, args) {
        Ok(value) => {
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            ToolOutcome::ok(text, Some(value))
        }
        Err(e) => ToolOutcome::err(e),
    }
}

fn call_bus_tool(cfg: &BridgeConfig, name: &str, args: &Value) -> ToolOutcome {
    let bus = tea_bus::Bus::discover(&cfg.cwd, &cfg.config_dir);
    let (member, _) = resolve_team_member(cfg);
    match tea_bus::tools::call_tool(&bus, &member, name, args) {
        Ok(value) => {
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            ToolOutcome::ok(text, Some(value))
        }
        Err(e) => ToolOutcome::err(e),
    }
}

fn call_tool(cfg: &BridgeConfig, name: &str, args: &Value) -> Result<ToolOutcome, CallError> {
    let empty = Value::Null;
    let args = if args.is_null() { &empty } else { args };
    if cfg.team && tea_team::tools::is_tool(name) {
        return Ok(call_team_tool(cfg, name, args));
    }
    if cfg.team && tea_bus::tools::is_tool(name) {
        return Ok(call_bus_tool(cfg, name, args));
    }
    match name {
        "tea_harness_info" => {
            let skills = effective_skills(cfg);
            let rules = effective_rules(cfg);
            let plugins = list_plugins(cfg);
            let commands = all_commands(cfg);
            let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
            let value = json!({
                "server": BRIDGE_SERVER_NAME,
                "session": cfg.session,
                "workspace": cfg.cwd.display().to_string(),
                "config_dir": cfg.config_dir.display().to_string(),
                "read_only": true,
                "ephemeral": "This bridge only lives while the Tea-managed session is running; it is not a persistent endpoint.",
                "counts": {
                    "skills": skills.len(),
                    "rules": rules.iter().filter(|r| r.kind == "rule").count(),
                    "memory": rules.iter().filter(|r| r.kind == "memory").count(),
                    "plugins": plugins.len(),
                    "commands": commands.len(),
                },
                "skills": names,
                "rules": rules.iter().map(rule_json).collect::<Vec<_>>(),
                "plugins": plugins.iter().map(|p| json!({
                    "name": p.name,
                    "version": p.version,
                    "description": p.description,
                    "skills": p.skills,
                    "commands": p.commands.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
                    "mcp_servers": p.mcp_servers,
                })).collect::<Vec<_>>(),
                "tools": ["tea_harness_info", "tea_skills_list", "tea_skills_search", "tea_skill_load", "tea_rules_list", "tea_rules_load", "tea_plugins_list", "tea_commands_list", "tea_command_load"],
                "how_to_use": "Before acting on a task, check `tea_skills_list` / `tea_skills_search` and read matching skills with `tea_skill_load`; consult `tea_rules_list` / `tea_rules_load` for project rules and memory.",
            });
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            Ok(ToolOutcome::ok(text, Some(value)))
        }
        "tea_skills_list" => {
            let skills = effective_skills(cfg);
            let value = json!({
                "count": skills.len(),
                "skills": skills.iter().map(skill_json).collect::<Vec<_>>(),
            });
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            Ok(ToolOutcome::ok(text, Some(value)))
        }
        "tea_skills_search" => {
            let query = required_string(args, "query")?;
            let limit = args.get("limit").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(DEFAULT_SEARCH_LIMIT).clamp(1, MAX_SEARCH_LIMIT);
            let tokens: Vec<String> = query.split_whitespace().map(|t| t.to_ascii_lowercase()).collect();
            let skills = effective_skills(cfg);
            let mut matched: Vec<SkillEntry> = skills
                .into_iter()
                .filter(|s| {
                    let hay = format!("{} {} {} {}", s.name, s.description, s.origin, s.ecosystem).to_ascii_lowercase();
                    tokens.iter().all(|t| hay.contains(t.as_str()))
                })
                .collect();
            matched.sort_by(|a, b| {
                let al = a.name.to_ascii_lowercase();
                let bl = b.name.to_ascii_lowercase();
                let q = query.to_ascii_lowercase();
                let a_rank = if al == q {
                    0
                } else if al.contains(&q) {
                    1
                } else {
                    2
                };
                let b_rank = if bl == q {
                    0
                } else if bl.contains(&q) {
                    1
                } else {
                    2
                };
                a_rank.cmp(&b_rank).then_with(|| a.name.cmp(&b.name))
            });
            let total = matched.len();
            matched.truncate(limit);
            let value = json!({
                "query": query,
                "total": total,
                "count": matched.len(),
                "skills": matched.iter().map(skill_json).collect::<Vec<_>>(),
            });
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            Ok(ToolOutcome::ok(text, Some(value)))
        }
        "tea_skill_load" => {
            let name = required_string(args, "name")?;
            let skills = effective_skills(cfg);
            let Some(skill) = skills.iter().find(|s| s.name == name) else {
                return Ok(ToolOutcome::err(format!(
                    "skill `{name}` not found in the effective Tea harness skills (hidden skills and disabled plugins are excluded). Call `tea_skills_list` to see what is available."
                )));
            };
            // Defense in depth: the path comes from our own scan, but verify the file
            // is a regular SKILL.md that canonicalizes inside its own skill directory.
            let skill_dir = skill.path.parent().ok_or_else(|| CallError::InvalidParams("invalid skill path".into()))?;
            let canon_dir = std::fs::canonicalize(skill_dir).unwrap_or_else(|_| skill_dir.to_path_buf());
            let canon_file = std::fs::canonicalize(&skill.path).map_err(|e| CallError::InvalidParams(format!("skill file unreadable: {e}")))?;
            if !canon_file.starts_with(&canon_dir)
                || canon_file.file_name().and_then(|n| n.to_str()).map(|n| !n.eq_ignore_ascii_case("SKILL.md")).unwrap_or(true)
            {
                return Err(CallError::InvalidParams("skill path failed validation".into()));
            }
            let Some((content, chars, truncated)) = read_capped(&canon_file, MAX_LOAD_CHARS) else {
                return Ok(ToolOutcome::err(format!("skill `{name}` could not be read")));
            };
            let meta = json!({
                "name": skill.name,
                "description": skill.description,
                "scope": skill.scope,
                "origin": skill.origin,
                "ecosystem": skill.ecosystem,
                "plugin": skill.plugin,
                "chars": chars,
                "truncated": truncated,
            });
            Ok(ToolOutcome::ok(content, Some(meta)))
        }
        "tea_rules_list" => {
            let rules = effective_rules(cfg);
            let value = json!({
                "count": rules.len(),
                "rules": rules.iter().map(rule_json).collect::<Vec<_>>(),
            });
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            Ok(ToolOutcome::ok(text, Some(value)))
        }
        "tea_rules_load" => {
            let name = required_string(args, "name")?;
            let rules = effective_rules(cfg);
            match find_rule(&rules, &name) {
                Ok(rule) => {
                    let meta = json!({
                        "id": rule.id,
                        "title": rule.title,
                        "source": rule.source,
                        "scope": rule.scope,
                        "kind": rule.kind,
                        "chars": rule.chars,
                        "truncated": rule.truncated,
                    });
                    Ok(ToolOutcome::ok(rule.content.clone(), Some(meta)))
                }
                Err(e) => Ok(ToolOutcome::err(e)),
            }
        }
        "tea_plugins_list" => {
            let plugins = list_plugins(cfg);
            let value = json!({
                "count": plugins.len(),
                "plugins": plugins.iter().map(|p| json!({
                    "name": p.name,
                    "version": p.version,
                    "description": p.description,
                    "author": p.author,
                    "path": p.path,
                    "skills": p.skills,
                    "commands": p.commands.iter().map(|c| json!({"name": c.name, "description": c.description})).collect::<Vec<_>>(),
                    "hooks": p.hooks,
                    "mcp_servers": p.mcp_servers,
                })).collect::<Vec<_>>(),
            });
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            Ok(ToolOutcome::ok(text, Some(value)))
        }
        "tea_commands_list" => {
            let commands = all_commands(cfg);
            let value = json!({
                "count": commands.len(),
                "commands": commands.iter().map(|c| json!({
                    "name": c.name,
                    "plugin": c.plugin,
                    "qualified": format!("{}:{}", c.plugin, c.name),
                    "description": c.description,
                })).collect::<Vec<_>>(),
            });
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            Ok(ToolOutcome::ok(text, Some(value)))
        }
        "tea_command_load" => {
            let name = required_string(args, "name")?;
            match load_command(cfg, &name) {
                Ok((entry, content, chars, truncated)) => {
                    let meta = json!({
                        "name": entry.name,
                        "plugin": entry.plugin,
                        "description": entry.description,
                        "chars": chars,
                        "truncated": truncated,
                    });
                    Ok(ToolOutcome::ok(content, Some(meta)))
                }
                Err(e) => Ok(ToolOutcome::err(e)),
            }
        }
        other => Err(CallError::UnknownTool(other.to_string())),
    }
}

// ---------------------------------------------------------------------------
// JSON-RPC dispatch
// ---------------------------------------------------------------------------

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

/// Handle one decoded JSON-RPC message. Returns the response for requests and
/// `None` for notifications (notably `notifications/initialized`).
pub fn handle_request(cfg: &BridgeConfig, req: &Value) -> Option<Value> {
    let obj = req.as_object()?;
    let method = obj.get("method").and_then(Value::as_str)?;
    let id = obj.get("id").cloned()?;
    if id.is_null() {
        return None;
    }
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => {
            let version = params.get("protocolVersion").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let mut instructions = String::from(
                "Read-only Tea harness bridge for this managed session. Use tea_harness_info, tea_skills_list / tea_skills_search / tea_skill_load, tea_rules_list / tea_rules_load and tea_plugins_list / tea_commands_list / tea_command_load to discover and load Tea skills, rules and plugin instructions. Capabilities vanish when the session ends.",
            );
            if cfg.team {
                instructions.push(' ');
                instructions.push_str(TEAM_INSTRUCTIONS);
            }
            Some(rpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {
                        "name": "tea-mcp-bridge",
                        "title": "Tea Harness Bridge",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": instructions,
                }),
            ))
        }
        "ping" => Some(rpc_result(id, json!({}))),
        "tools/list" => Some(rpc_result(id, list_tools(cfg))),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                return Some(rpc_error(id, -32602, "Invalid params: missing tool `name`"));
            }
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            match call_tool(cfg, name, &args) {
                Ok(outcome) => Some(rpc_result(id, outcome.into_json())),
                Err(e) => {
                    let (code, message) = e.rpc();
                    Some(rpc_error(id, code, message))
                }
            }
        }
        other => Some(rpc_error(id, -32601, format!("Method not found: {other}"))),
    }
}

/// Run the newline-delimited JSON-RPC loop until stdin reaches EOF. Returns the
/// process exit code (0 on clean EOF). In team mode the acting member joins the
/// workspace Team board before the loop and leaves ("bridge closed") on exit.
pub fn serve(cfg: &BridgeConfig) -> i32 {
    let team = if cfg.team { Some(ensure_team_member(cfg)) } else { None };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = std::io::BufReader::new(stdin.lock());
    let mut out = std::io::BufWriter::new(stdout.lock());
    let code = serve_loop(cfg, &mut reader, &mut out);
    if let Some((board, member)) = team {
        let _ = board.leave_member(&member, "bridge closed");
    }
    code
}

fn serve_loop<R: BufRead, W: Write>(cfg: &BridgeConfig, reader: &mut R, out: &mut W) -> i32 {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let line = String::from_utf8_lossy(&buf);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => handle_request(cfg, &req),
            Err(e) => Some(rpc_error(Value::Null, -32700, format!("Parse error: {e}"))),
        };
        if let Some(resp) = response {
            if serde_json::to_writer(&mut *out, &resp).is_err() {
                return 1;
            }
            if out.write_all(b"\n").and_then(|_| out.flush()).is_err() {
                return 1;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tea-mcp-bridge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn skill_md(name: &str, desc: &str, body: &str) -> String {
        format!("---\nname: {name}\ndescription: {desc}\n---\n\n{body}\n")
    }

    struct Fixture {
        root: PathBuf,
        cfg: BridgeConfig,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn fixture(name: &str) -> Fixture {
        let root = tmp(name);
        let ws = root.join("ws");
        let tea = root.join(".tea");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&tea).unwrap();
        // project skills
        write(&ws.join(".tea/skills/proj-skill/SKILL.md"), &skill_md("proj-skill", "Project skill for testing", "PROJECT BODY"));
        write(&ws.join(".claude/skills/ghost-skill/SKILL.md"), &skill_md("ghost-skill", "Hidden project skill", "GHOST BODY"));
        // global skills
        write(&tea.join("skills/global-skill/SKILL.md"), &skill_md("global-skill", "Global Tea skill", "GLOBAL BODY"));
        // plugin skill + command
        write(
            &tea.join("plugins/demo/plugin.json"),
            &json!({
                "name": "demo",
                "version": "1.0.0",
                "description": "Demo plugin",
                "author": "Tea",
                "hooks": [{"event": "pre_tool", "command": "echo pre", "matcher": "shell*"}],
                "mcp": [{"name": "demo_mcp", "command": "demo-mcp"}]
            })
            .to_string(),
        );
        write(&tea.join("plugins/demo/skills/demo-skill/SKILL.md"), &skill_md("demo-skill", "Skill from the demo plugin", "DEMO BODY"));
        write(&tea.join("plugins/demo/commands/review.md"), "# Review command\nReview the diff carefully.\n");
        // disabled plugin: must not be listed or loadable
        write(&tea.join("plugins/off/plugin.json"), &json!({"name": "off"}).to_string());
        write(&tea.join("plugins/off/skills/off-skill/SKILL.md"), &skill_md("off-skill", "Disabled plugin skill", "OFF BODY"));
        write(&tea.join("plugins/state.json"), &json!({"demo": true, "off": false}).to_string());
        // hidden registry hides ghost-skill
        write(
            &tea.join("hidden_config.json"),
            &json!({"version": 1, "skills": [{"name": "ghost-skill", "ecosystem": "claude", "origin": ".claude/skills", "path": ws.join(".claude/skills/ghost-skill/SKILL.md").display().to_string(), "scope": "project"}], "plugins": []}).to_string(),
        );
        // external skill under home/.claude/skills
        write(&root.join(".claude/skills/ext-skill/SKILL.md"), &skill_md("ext-skill", "External Claude skill", "EXT BODY"));
        // rules + memory
        write(&tea.join("AGENTS.md"), "GLOBAL RULES\n");
        write(&tea.join("MEMORY.md"), "GLOBAL MEMORY\n");
        write(&ws.join("AGENTS.md"), "PROJECT RULES\n");
        write(&ws.join("CLAUDE.md"), "PROJECT CLAUDE RULES\n");
        write(&ws.join(".tea/MEMORY.md"), "PROJECT MEMORY\n");
        let cfg = BridgeConfig { cwd: ws, config_dir: tea, session: Some("claude:test-session".into()), home: Some(root.clone()), ..BridgeConfig::default() };
        Fixture { root, cfg }
    }

    fn call(cfg: &BridgeConfig, tool: &str, args: Value) -> Value {
        handle_request(cfg, &json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": tool, "arguments": args}})).unwrap()
    }

    fn result_text(resp: &Value) -> String {
        resp.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or("").to_string()
    }

    #[test]
    fn initialize_notification_ping_and_errors() {
        let f = fixture("init");
        let init = handle_request(&f.cfg, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "tea-mcp-bridge");
        assert!(init["result"]["capabilities"]["tools"].is_object());
        assert!(handle_request(&f.cfg, &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let ping = handle_request(&f.cfg, &json!({"jsonrpc":"2.0","id":2,"method":"ping"})).unwrap();
        assert_eq!(ping["result"], json!({}));
        let unknown = handle_request(&f.cfg, &json!({"jsonrpc":"2.0","id":3,"method":"nope"})).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
        let unknown_tool = call(&f.cfg, "no_such_tool", json!({}));
        assert_eq!(unknown_tool["error"]["code"], -32602);
    }

    #[test]
    fn tools_list_covers_harness_tools_and_indexes_skills() {
        let f = fixture("tools");
        let resp = handle_request(&f.cfg, &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).unwrap();
        let tools = resp["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().filter_map(|t| t.get("name").and_then(Value::as_str)).collect();
        for expected in [
            "tea_harness_info",
            "tea_skills_list",
            "tea_skills_search",
            "tea_skill_load",
            "tea_rules_list",
            "tea_rules_load",
            "tea_plugins_list",
            "tea_commands_list",
            "tea_command_load",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}: {names:?}");
        }
        let list_desc = tools.iter().find(|t| t["name"] == "tea_skills_list").unwrap()["description"].as_str().unwrap();
        assert!(list_desc.contains("proj-skill"), "skill index should be discoverable from the tool description: {list_desc}");
        assert!(list_desc.contains("demo-skill"));
        assert!(!list_desc.contains("ghost-skill"), "hidden skill must not be indexed");
        assert!(!list_desc.contains("off-skill"), "disabled plugin skill must not be indexed");
    }

    #[test]
    fn skills_list_search_and_load_respect_hidden_and_disabled() {
        let f = fixture("skills");
        let list = call(&f.cfg, "tea_skills_list", json!({}));
        assert_eq!(list["result"]["isError"], false);
        let text = result_text(&list);
        for name in ["proj-skill", "global-skill", "demo-skill", "ext-skill"] {
            assert!(text.contains(name), "missing {name}: {text}");
        }
        assert!(!text.contains("ghost-skill"), "hidden project skill leaked: {text}");
        assert!(!text.contains("off-skill"), "disabled plugin skill leaked: {text}");

        let search = call(&f.cfg, "tea_skills_search", json!({"query": "plugin"}));
        let s = result_text(&search);
        assert!(s.contains("demo-skill"), "{s}");
        assert!(!s.contains("proj-skill"), "{s}");
        assert_eq!(search["result"]["structuredContent"]["count"], 1);

        let load = call(&f.cfg, "tea_skill_load", json!({"name": "proj-skill"}));
        assert_eq!(load["result"]["isError"], false);
        assert!(result_text(&load).contains("PROJECT BODY"));
        assert_eq!(load["result"]["structuredContent"]["scope"], "project");
        assert_eq!(load["result"]["structuredContent"]["origin"], ".tea/skills");

        let load_global = call(&f.cfg, "tea_skill_load", json!({"name": "global-skill"}));
        assert!(result_text(&load_global).contains("GLOBAL BODY"));
        let load_ext = call(&f.cfg, "tea_skill_load", json!({"name": "ext-skill"}));
        assert!(result_text(&load_ext).contains("EXT BODY"));
        assert_eq!(load_ext["result"]["structuredContent"]["scope"], "external");

        let missing = call(&f.cfg, "tea_skill_load", json!({"name": "ghost-skill"}));
        assert_eq!(missing["result"]["isError"], true);
        assert!(result_text(&missing).contains("not found"), "{}", result_text(&missing));
        let missing = call(&f.cfg, "tea_skill_load", json!({"name": "off-skill"}));
        assert_eq!(missing["result"]["isError"], true);
        let traversal = call(&f.cfg, "tea_skill_load", json!({"name": "../AGENTS.md"}));
        assert_eq!(traversal["result"]["isError"], true);
        let missing_arg = call(&f.cfg, "tea_skill_load", json!({}));
        assert_eq!(missing_arg["error"]["code"], -32602);
    }

    #[test]
    fn rules_list_and_load_cover_project_global_and_memory() {
        let f = fixture("rules");
        let list = call(&f.cfg, "tea_rules_list", json!({}));
        let rules = list["result"]["structuredContent"]["rules"].as_array().unwrap();
        let ids: Vec<&str> = rules.iter().filter_map(|r| r["id"].as_str()).collect();
        for id in ["agents:global", "memory:global", "agents:project", "claude:project", "memory:project"] {
            assert!(ids.contains(&id), "missing rule id {id}: {ids:?}");
        }
        let by_id = call(&f.cfg, "tea_rules_load", json!({"name": "agents:project"}));
        assert_eq!(result_text(&by_id), "PROJECT RULES\n");
        let by_basename = call(&f.cfg, "tea_rules_load", json!({"name": "MEMORY.md"}));
        assert_eq!(by_basename["result"]["isError"], true, "ambiguous basename must error: {}", result_text(&by_basename));
        let by_id_mem = call(&f.cfg, "tea_rules_load", json!({"name": "memory:project"}));
        assert_eq!(result_text(&by_id_mem), "PROJECT MEMORY\n");
        let global = call(&f.cfg, "tea_rules_load", json!({"name": "agents:global"}));
        assert_eq!(result_text(&global), "GLOBAL RULES\n");
        let missing = call(&f.cfg, "tea_rules_load", json!({"name": "nope"}));
        assert_eq!(missing["result"]["isError"], true);
    }

    #[test]
    fn plugins_and_commands_are_listed_and_loadable() {
        let f = fixture("plugins");
        let plugins = call(&f.cfg, "tea_plugins_list", json!({}));
        let sc = &plugins["result"]["structuredContent"];
        assert_eq!(sc["count"], 1, "{sc}");
        let demo = &sc["plugins"][0];
        assert_eq!(demo["name"], "demo");
        assert_eq!(demo["skills"], json!(["demo-skill"]));
        assert_eq!(demo["mcp_servers"], json!(["demo_mcp"]));
        assert_eq!(demo["hooks"][0]["event"], "pre_tool");
        assert_eq!(demo["commands"][0]["name"], "review");
        let text = result_text(&plugins);
        assert!(!text.contains("\"off\""), "disabled plugin leaked: {text}");

        let cmds = call(&f.cfg, "tea_commands_list", json!({}));
        assert_eq!(cmds["result"]["structuredContent"]["count"], 1);
        let load = call(&f.cfg, "tea_command_load", json!({"name": "review"}));
        assert_eq!(load["result"]["isError"], false);
        assert!(result_text(&load).contains("Review the diff carefully."));
        let qualified = call(&f.cfg, "tea_command_load", json!({"name": "demo:review"}));
        assert!(result_text(&qualified).contains("Review the diff carefully."));
        let missing = call(&f.cfg, "tea_command_load", json!({"name": "nope"}));
        assert_eq!(missing["result"]["isError"], true);
    }

    #[test]
    fn harness_info_and_large_skill_truncation() {
        let f = fixture("info");
        let body = "x".repeat(MAX_LOAD_CHARS + 500);
        write(&f.cfg.cwd.join(".tea/skills/big-skill/SKILL.md"), &skill_md("big-skill", "Big skill", &body));
        let info = call(&f.cfg, "tea_harness_info", json!({}));
        let sc = &info["result"]["structuredContent"];
        assert_eq!(sc["session"], "claude:test-session");
        assert_eq!(sc["read_only"], true);
        assert!(sc["counts"]["skills"].as_u64().unwrap() >= 5, "{sc}");
        assert!(sc["rules"].as_array().unwrap().iter().any(|r| r["id"] == "agents:project"));
        let load = call(&f.cfg, "tea_skill_load", json!({"name": "big-skill"}));
        assert_eq!(load["result"]["isError"], false);
        assert_eq!(load["result"]["structuredContent"]["truncated"], true);
        assert!(result_text(&load).contains("[... truncated ...]"));
        assert!(result_text(&load).chars().count() <= MAX_LOAD_CHARS + 32);
    }

    #[test]
    fn unknown_flags_and_args_parse_with_defaults() {
        let _guard = TEAM_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = EnvGuard::set(&[("TEA_TEAM_MODE", ""), ("TEA_TEAM_MEMBER", ""), ("TEA_TEAM_VENDOR", ""), ("TEA_TEAM_NAME", "")]);
        let cfg = BridgeConfig::parse_args(vec![
            "--cwd=/tmp/ws".into(),
            "--config-dir".into(),
            "/tmp/tea-home".into(),
            "--session".into(),
            "codex:t1".into(),
            "--unknown".into(),
            "x".into(),
        ])
        .unwrap();
        assert!(cfg.cwd.ends_with("ws"));
        assert!(cfg.config_dir.ends_with("tea-home"));
        assert_eq!(cfg.session.as_deref(), Some("codex:t1"));
        assert!(!cfg.team);
        assert!(BridgeConfig::parse_args(vec!["--cwd".into()]).is_err());
    }

    /// Serializes the tests that read or mutate the process-wide `TEA_TEAM_*`
    /// environment variables so they cannot race each other.
    static TEAM_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct EnvGuard {
        saved: Vec<(&'static str, Option<String>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&'static str, &str)]) -> Self {
            let mut saved = Vec::new();
            for (key, value) in vars {
                saved.push((*key, std::env::var(key).ok()));
                std::env::set_var(key, value);
            }
            Self { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, old) in &self.saved {
                match old {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn parse_args_positional_team_and_flags() {
        let _guard = TEAM_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = EnvGuard::set(&[("TEA_TEAM_MODE", ""), ("TEA_TEAM_MEMBER", ""), ("TEA_TEAM_VENDOR", ""), ("TEA_TEAM_NAME", "")]);

        let cfg = BridgeConfig::parse_args(vec![
            "team".into(),
            "--cwd".into(),
            "/tmp/ws".into(),
            "--config-dir".into(),
            "/tmp/tea-home".into(),
            "--vendor".into(),
            "claude".into(),
            "--member".into(),
            "claude:abc".into(),
            "--name".into(),
            "Claude".into(),
        ])
        .unwrap();
        assert!(cfg.team);
        assert_eq!(cfg.team_vendor.as_deref(), Some("claude"));
        assert_eq!(cfg.team_member.as_deref(), Some("claude:abc"));
        assert_eq!(cfg.team_name.as_deref(), Some("Claude"));
        assert!(cfg.cwd.ends_with("ws"));

        let mode_team = BridgeConfig::parse_args(vec!["--mode".into(), "team".into(), "--cwd=/tmp/ws".into()]).unwrap();
        assert!(mode_team.team);
        let mode_bridge = BridgeConfig::parse_args(vec!["--mode=bridge".into()]).unwrap();
        assert!(!mode_bridge.team);
        assert!(BridgeConfig::parse_args(vec!["--mode".into(), "other".into()]).is_err());

        let plain = BridgeConfig::parse_args(vec!["--cwd".into(), "/tmp/ws".into()]).unwrap();
        assert!(!plain.team);
        assert!(plain.team_member.is_none() && plain.team_vendor.is_none() && plain.team_name.is_none());
    }

    #[test]
    fn parse_args_reads_team_env_defaults() {
        let _guard = TEAM_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        {
            let _env =
                EnvGuard::set(&[("TEA_TEAM_MODE", "team"), ("TEA_TEAM_MEMBER", "claude:env"), ("TEA_TEAM_VENDOR", "claude"), ("TEA_TEAM_NAME", "Env Agent")]);
            let cfg = BridgeConfig::parse_args(vec!["--cwd".into(), "/tmp/ws".into()]).unwrap();
            assert!(cfg.team);
            assert_eq!(cfg.team_member.as_deref(), Some("claude:env"));
            assert_eq!(cfg.team_vendor.as_deref(), Some("claude"));
            assert_eq!(cfg.team_name.as_deref(), Some("Env Agent"));

            // An explicit member alone implies team mode; flags win over env.
            let member_only = BridgeConfig::parse_args(vec!["--member".into(), "codex:flag".into()]).unwrap();
            assert!(member_only.team);
            assert_eq!(member_only.team_member.as_deref(), Some("codex:flag"));
        }
        {
            let _env = EnvGuard::set(&[("TEA_TEAM_MODE", ""), ("TEA_TEAM_MEMBER", "codex:auto"), ("TEA_TEAM_VENDOR", ""), ("TEA_TEAM_NAME", "")]);
            let cfg = BridgeConfig::parse_args(Vec::<String>::new()).unwrap();
            assert!(cfg.team, "non-empty TEA_TEAM_MEMBER must enable team mode");
            assert_eq!(cfg.team_member.as_deref(), Some("codex:auto"));
        }
    }

    #[test]
    fn resolve_team_member_explicit_prefix_and_stable_auto() {
        let explicit = BridgeConfig { team_member: Some("claude:abc".into()), ..Default::default() };
        assert_eq!(resolve_team_member(&explicit), ("claude:abc".to_string(), "claude".to_string()));

        let explicit_vendor = BridgeConfig { team_member: Some("claude:abc".into()), team_vendor: Some("codex".into()), ..Default::default() };
        assert_eq!(resolve_team_member(&explicit_vendor), ("claude:abc".to_string(), "codex".to_string()));

        let auto_claude = BridgeConfig { team: true, team_vendor: Some("claude".into()), ..Default::default() };
        let (id1, vendor1) = resolve_team_member(&auto_claude);
        let (id2, _) = resolve_team_member(&auto_claude);
        assert_eq!(id1, id2, "auto member id must be stable within the process");
        assert!(id1.starts_with("ext:claude:"), "{id1}");
        assert!(id1.len() > "ext:claude:".len());
        assert_eq!(vendor1, "claude");
        let (id3, _) = resolve_team_member(&BridgeConfig { team: true, ..Default::default() });
        assert!(id3.starts_with("ext:ext:"), "{id3}");

        let unnamed = BridgeConfig { team_member: Some("plain".into()), ..Default::default() };
        assert_eq!(resolve_team_member(&unnamed), ("plain".to_string(), DEFAULT_TEAM_VENDOR.to_string()));
    }

    #[test]
    fn team_mode_exposes_and_executes_team_tools_on_the_workspace_board() {
        let root = tmp("team-mode");
        let ws = root.join("ws");
        let home = root.join(".tea");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let cfg = BridgeConfig {
            cwd: ws.clone(),
            config_dir: home.clone(),
            session: Some("claude:team-session".into()),
            team: true,
            team_member: Some("ext:test:1".into()),
            team_vendor: Some("claude".into()),
            team_name: Some("Test Agent".into()),
            ..BridgeConfig::default()
        };

        // initialize advertises team coordination instructions.
        let init = handle_request(&cfg, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap();
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("team_status") && instructions.contains("team_inbox"), "{instructions}");
        assert!(instructions.contains("Team board"), "{instructions}");

        // tools/list contains the harness tools plus every team tool.
        let list = handle_request(&cfg, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"tea_harness_info"), "{names:?}");
        assert!(names.contains(&"team_status"), "{names:?}");
        assert!(names.contains(&"team_task_create"), "{names:?}");
        assert!(names.contains(&"team_member_read"), "{names:?}");
        for agent_tool in tea_bus::tools::TOOL_NAMES {
            assert!(names.contains(&agent_tool), "team mode must list {agent_tool}: {names:?}");
        }
        assert!(instructions.contains("agent_transcript") && instructions.contains("agent_list"), "{instructions}");

        // tools/call creates a task on the workspace board as ext:test:1.
        let created = call(&cfg, "team_task_create", json!({"title": "Wire search", "description": "x"}));
        assert_eq!(created["result"]["isError"], false, "{created}");
        let text = result_text(&created);
        assert!(text.contains("T-1"), "{text}");
        assert_eq!(created["result"]["structuredContent"]["task"]["id"], "T-1");

        let status = call(&cfg, "team_status", json!({}));
        assert_eq!(status["result"]["isError"], false, "{status}");
        let status_text = result_text(&status);
        assert!(status_text.contains("ext:test:1"), "{status_text}");
        assert!(status_text.contains("claude"), "{status_text}");

        // Claim + in_progress via team_task_update persists on the same board.
        let updated = call(&cfg, "team_task_update", json!({"id": "T-1", "rev": 1, "claim": true, "status": "in_progress"}));
        assert_eq!(updated["result"]["isError"], false, "{updated}");
        assert_eq!(updated["result"]["structuredContent"]["task"]["owner"], "ext:test:1");
        assert_eq!(updated["result"]["structuredContent"]["task"]["status"], "in_progress");
        assert_eq!(updated["result"]["structuredContent"]["task"]["rev"], 2);

        // The board itself (discovered for ws/home) holds the member and task.
        let board = tea_team::Board::discover(&ws, &home);
        let state = board.snapshot().unwrap();
        let member = state.members.get("ext:test:1").expect("member joined by bridge");
        assert_eq!(member.vendor, "claude");
        assert_eq!(member.name, "Test Agent");
        assert!(member.attached);
        assert_eq!(member.session_key.as_deref(), Some("claude:team-session"));
        assert!(state.tasks.contains_key("T-1"));

        // Domain errors surface as tool errors, not JSON-RPC errors.
        let bad = call(&cfg, "team_task_update", json!({"id": "T-99", "rev": 1, "claim": true}));
        assert_eq!(bad["result"]["isError"], true, "{bad}");
        assert!(result_text(&bad).contains("T-99"), "{}", result_text(&bad));

        // A read-only team tool works without mutating.
        let inbox = call(&cfg, "team_inbox", json!({}));
        assert_eq!(inbox["result"]["isError"], false, "{inbox}");

        // Interop bus tools route through the shared tea_bus::tools implementation
        // with the bridge's team member id as the actor.
        let listed = call(&cfg, "agent_list", json!({}));
        assert_eq!(listed["result"]["isError"], false, "{listed}");
        assert!(listed["result"]["structuredContent"].is_array(), "{listed}");
        let sent = call(&cfg, "agent_send", json!({"to": "tea:other", "text": "ping from bridge", "kind": "question"}));
        assert_eq!(sent["result"]["isError"], false, "{sent}");
        assert_eq!(sent["result"]["structuredContent"]["from"], "ext:test:1");
        assert_eq!(sent["result"]["structuredContent"]["to"], "tea:other");
        let bus_inbox = call(&cfg, "agent_inbox", json!({"peer": "tea:other"}));
        assert_eq!(bus_inbox["result"]["isError"], false, "{bus_inbox}");
        let msgs = bus_inbox["result"]["structuredContent"]["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["text"], "ping from bridge");
        // Bus errors surface as tool errors, not JSON-RPC errors.
        let missing = call(&cfg, "agent_status", json!({"peer": "ghost:none"}));
        assert_eq!(missing["result"]["isError"], true, "{missing}");
        assert!(result_text(&missing).contains("ghost:none"), "{}", result_text(&missing));

        // Non-team config exposes no team tools and cannot call them.
        let plain = BridgeConfig { cwd: ws.clone(), config_dir: home.clone(), session: Some("claude:plain".into()), ..BridgeConfig::default() };
        let plain_init = handle_request(&plain, &json!({"jsonrpc":"2.0","id":1,"method":"initialize"})).unwrap();
        assert!(!plain_init["result"]["instructions"].as_str().unwrap().contains("team_status"));
        let plain_list = list_tools(&plain);
        assert!(plain_list["tools"].as_array().unwrap().iter().all(|t| {
            let name = t["name"].as_str().unwrap_or("");
            !name.starts_with("team_") && !name.starts_with("agent_")
        }));
        let plain_call = call(&plain, "team_status", json!({}));
        assert_eq!(plain_call["error"]["code"], -32602, "{plain_call}");
        let plain_agent = call(&plain, "agent_list", json!({}));
        assert_eq!(plain_agent["error"]["code"], -32602, "{plain_agent}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn agent_bus_tools_are_listed_in_team_mode_only() {
        let root = tmp("agent-tools-mode");
        let ws = root.join("ws");
        let home = root.join(".tea");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let team = BridgeConfig { cwd: ws.clone(), config_dir: home.clone(), team: true, team_member: Some("claude:test".into()), ..BridgeConfig::default() };
        let plain = BridgeConfig { cwd: ws, config_dir: home, ..BridgeConfig::default() };

        let names_of = |cfg: &BridgeConfig| -> Vec<String> {
            list_tools(cfg)["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect()
        };
        let team_names = names_of(&team);
        for expected in tea_bus::tools::TOOL_NAMES {
            assert!(team_names.contains(&expected.to_string()), "{expected} missing from team mode: {team_names:?}");
        }
        let plain_names = names_of(&plain);
        assert!(plain_names.iter().all(|name| !name.starts_with("agent_")), "plain mode must not list agent tools: {plain_names:?}");
        // The harness tools themselves remain in both modes.
        assert!(team_names.contains(&"tea_harness_info".to_string()));
        assert!(plain_names.contains(&"tea_harness_info".to_string()));

        // Team mode initialize instructions mention the interop bus tools.
        let init = handle_request(&team, &json!({"jsonrpc":"2.0","id":1,"method":"initialize"})).unwrap();
        let instructions = init["result"]["instructions"].as_str().unwrap();
        for needle in ["agent_list", "agent_status", "agent_transcript", "agent_tasks", "agent_send", "agent_inbox", "agent_handoff"] {
            assert!(instructions.contains(needle), "instructions missing {needle}: {instructions}");
        }
        let plain_init = handle_request(&plain, &json!({"jsonrpc":"2.0","id":1,"method":"initialize"})).unwrap();
        // Plain mode still completes initialize; its instructions never mention bus tools.
        assert!(!plain_init["result"]["instructions"].as_str().unwrap().contains("agent_transcript"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
