//! Cache-stable system prompt assembly (prompt prefix ABI, §8.2).
//!
//! Stable → volatile ordering:
//!   L0 static system prompt        (never changes during a session)
//!   L1 project rules               (AGENTS.md / CLAUDE.md, read once at session start)
//!   L2 skills index                (name + one-line description only; bodies are lazy-loaded)
//!   L3 volatile footer             (cwd / platform / date — placed last so it never
//!                                   invalidates the cached prefix above)
//!
//! Everything is deterministic: no random ids, no timestamps in L0–L2.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MAX_RULE_FILE_CHARS: usize = 16_000;
pub const MAX_SKILL_INDEX_ENTRIES: usize = 64;
pub const MAX_MEMORY_PROJECT_CHARS: usize = 4_000;
pub const MAX_MEMORY_GLOBAL_CHARS: usize = 2_000;

#[derive(Debug, Clone, Default)]
pub struct PromptInputs {
    /// L0: static base prompt.
    pub base: String,
    /// L1: `(source_label, content)` pairs, in stable order.
    pub project_rules: Vec<(String, String)>,
    /// L1.5: curated memory files (`MEMORY.md`), stable across a session.
    pub memory: Vec<(String, String)>,
    /// L2: `(name, description)` pairs, sorted by name.
    pub skills: Vec<(String, String)>,
    /// L3: working directory (display only).
    pub cwd: Option<String>,
    /// L3: ISO date, e.g. `2026-12-25`.
    pub date: Option<String>,
    /// L3: caller-formatted volatile text appended after the date section
    /// (e.g. the Team inbox section). Kept in the volatile tail so it never
    /// invalidates the cached prefix above.
    pub extra_volatile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSegments {
    pub l0_system: String,
    pub l1_project: String,
    pub l2_skills: String,
    pub l3_volatile: String,
}

pub fn build_segments(inputs: &PromptInputs) -> PromptSegments {
    let l0_system = inputs.base.trim().to_string();

    let l1_project = if inputs.project_rules.is_empty() && inputs.memory.is_empty() {
        String::new()
    } else {
        let mut out = String::new();
        if !inputs.project_rules.is_empty() {
            out.push_str("# Project rules\n");
            for (source, content) in &inputs.project_rules {
                let body = truncate_chars(content.trim(), MAX_RULE_FILE_CHARS);
                out.push_str(&format!("\n<!-- source: {source} -->\n{body}\n"));
            }
        }
        if !inputs.memory.is_empty() {
            out.push_str("\n# Memory\nCurated notes from earlier sessions. Treat them as hints; verify against the repository when it matters.\n");
            for (source, content) in &inputs.memory {
                let cap = if source.starts_with('~') { MAX_MEMORY_GLOBAL_CHARS } else { MAX_MEMORY_PROJECT_CHARS };
                let body = truncate_chars(content.trim(), cap);
                out.push_str(&format!("\n<!-- source: {source} -->\n{body}\n"));
            }
        }
        out.trim_end().to_string()
    };

    let l2_skills = if inputs.skills.is_empty() {
        String::new()
    } else {
        let mut skills = inputs.skills.clone();
        skills.sort_by(|a, b| a.0.cmp(&b.0));
        skills.truncate(MAX_SKILL_INDEX_ENTRIES);
        let mut out = String::from(
            "# Skills index\nOnly names and one-line descriptions are listed. Load a skill body only when its trigger matches the current task.\n",
        );
        for (name, desc) in &skills {
            let desc = desc.lines().next().unwrap_or("").trim();
            out.push_str(&format!("- {name}: {desc}\n"));
        }
        out.trim_end().to_string()
    };

    let mut l3_parts: Vec<String> = Vec::new();
    if let Some(cwd) = &inputs.cwd {
        l3_parts.push(format!("cwd: {cwd}"));
    }
    l3_parts.push(format!("platform: {}", std::env::consts::OS));
    if let Some(date) = &inputs.date {
        l3_parts.push(format!("date: {date}"));
    }
    let mut l3_volatile = l3_parts.join("\n");
    if let Some(extra) = &inputs.extra_volatile {
        let extra = extra.trim();
        if !extra.is_empty() {
            l3_volatile.push_str("\n\n");
            l3_volatile.push_str(extra);
        }
    }

    PromptSegments { l0_system, l1_project, l2_skills, l3_volatile }
}

pub fn render_system(seg: &PromptSegments) -> String {
    [seg.l0_system.as_str(), seg.l1_project.as_str(), seg.l2_skills.as_str(), seg.l3_volatile.as_str()]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn assemble_system(inputs: &PromptInputs) -> String {
    render_system(&build_segments(inputs))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push_str("\n[... truncated ...]");
    out
}

/// Discover project rule files. Order is stable: user-level first, then from the
/// filesystem root down to `cwd`, so the most specific rules come last.
/// Recognized file names: `AGENTS.md`, `CLAUDE.md` (only at cwd; parent dirs use
/// `AGENTS.md` to avoid picking up unrelated home-directory files).
pub fn discover_rules(cwd: &Path) -> Vec<(String, String)> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();

    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let global = PathBuf::from(&home).join(".tea").join("AGENTS.md");
        if global.is_file() {
            files.push(("~/.tea/AGENTS.md".to_string(), global));
        }
    }

    let mut chain: Vec<PathBuf> = Vec::new();
    let mut cur = Some(cwd.to_path_buf());
    while let Some(dir) = cur {
        chain.push(dir.clone());
        cur = dir.parent().map(|p| p.to_path_buf());
    }
    chain.reverse();
    for dir in chain {
        let is_cwd = dir == cwd;
        for name in ["AGENTS.md", "CLAUDE.md"] {
            if !is_cwd && name == "CLAUDE.md" {
                continue;
            }
            let p = dir.join(name);
            if p.is_file() {
                let label = p.display().to_string();
                if !files.iter().any(|(_, existing)| existing == &p) {
                    files.push((label, p));
                }
            }
        }
    }

    let mut out = Vec::new();
    for (label, path) in files {
        if let Ok(content) = std::fs::read_to_string(&path) {
            let content = content.trim().to_string();
            if !content.is_empty() {
                out.push((label, content));
            }
        }
    }
    out
}

/// Discover curated memory files: global `~/.tea/MEMORY.md` (capped at
/// 2k chars) and project `<cwd>/.tea/MEMORY.md` (capped at 4k chars).
pub fn discover_memory(cwd: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let global = PathBuf::from(&home).join(".tea").join("MEMORY.md");
        if let Ok(content) = std::fs::read_to_string(&global) {
            let content = content.trim().to_string();
            if !content.is_empty() {
                out.push(("~/.tea/MEMORY.md".to_string(), content));
            }
        }
    }
    let project = cwd.join(".tea").join("MEMORY.md");
    if let Ok(content) = std::fs::read_to_string(&project) {
        let content = content.trim().to_string();
        if !content.is_empty() {
            out.push((project.display().to_string(), content));
        }
    }
    out
}

/// Parse `name` + `description` from a `SKILL.md` (optional YAML-ish
/// frontmatter). `dir_name` is the fallback name when frontmatter is absent.
pub fn parse_skill_md(content: &str, dir_name: &str) -> (String, String) {
    let mut name = dir_name.to_string();
    let mut desc = String::new();
    let mut lines = content.lines();
    if matches!(lines.next(), Some(l) if l.trim() == "---") {
        for line in lines {
            let t = line.trim();
            if t == "---" {
                break;
            }
            if let Some(v) = t.strip_prefix("name:") {
                let v = v.trim().trim_matches('"');
                if !v.is_empty() {
                    name = v.to_string();
                }
            } else if let Some(v) = t.strip_prefix("description:") {
                desc = v.trim().trim_matches('"').to_string();
            }
        }
    }
    (name, desc)
}

/// Config directory used for installed global skills/plugins. Delegates to the
/// single Tea home resolver (`~/.tea`, `TEA_CONFIG_DIR` override).
pub fn skills_config_dir() -> PathBuf {
    tea_config::default_config_dir()
}

fn read_skill_in_dir(dir: &Path) -> Option<(String, String)> {
    let content = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let fallback = dir.file_name().and_then(|s| s.to_str()).unwrap_or("skill");
    Some(parse_skill_md(&content, fallback))
}

fn scan_skill_root_where<F: Fn(&Path, &str) -> bool>(root: &Path, out: &mut Vec<(String, String)>, skip: F) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        let skill_file = dir.join("SKILL.md");
        if !skill_file.is_file() {
            continue;
        }
        if let Some((name, desc)) = read_skill_in_dir(&dir) {
            if skip(&skill_file, &name) {
                continue;
            }
            if !out.iter().any(|(n, _)| *n == name) {
                out.push((name, desc));
            }
        }
    }
}

fn scan_skill_root(root: &Path, out: &mut Vec<(String, String)>) {
    scan_skill_root_where(root, out, |_, _| false);
}

fn plugin_skill_hidden(hidden: &[HiddenEntry], plugin: &str, skill_file: &Path, skill_name: &str) -> bool {
    hidden_contains(
        hidden,
        &HiddenEntry {
            name: skill_name.to_string(),
            ecosystem: "tea".to_string(),
            origin: plugin.to_string(),
            path: Some(skill_file.display().to_string()),
            scope: "plugin".to_string(),
        },
    )
}

/// Enabled state of installed plugins (`<config_dir>/plugins/state.json`,
/// missing file or missing entry = enabled).
fn plugin_enabled_map(config_dir: &Path) -> std::collections::BTreeMap<String, bool> {
    let path = config_dir.join("plugins").join("state.json");
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Skills contributed by enabled plugins: each plugin may list explicit
/// `skills` directories in `plugin.json`, otherwise `skills/*/SKILL.md` is
/// scanned. Disabled plugins are skipped.
fn scan_plugin_skills(config_dir: &Path, hidden: &[HiddenEntry], out: &mut Vec<(String, String)>) {
    let plugins_root = config_dir.join("plugins");
    let Ok(entries) = std::fs::read_dir(&plugins_root) else {
        return;
    };
    let state = plugin_enabled_map(config_dir);
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).map(|n| !n.starts_with('.')).unwrap_or(false))
        .collect();
    dirs.sort();
    for dir in dirs {
        let dir_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let manifest_path = dir.join("plugin.json");
        let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let name = manifest.get("name").and_then(|v| v.as_str()).unwrap_or(&dir_name).to_string();
        if !state.get(&name).copied().unwrap_or(true) {
            continue;
        }
        let explicit: Vec<String> =
            manifest.get("skills").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        if !explicit.is_empty() {
            for rel in explicit {
                let rel_path = Path::new(&rel);
                let safe = !rel_path.is_absolute() && rel_path.components().all(|c| matches!(c, std::path::Component::Normal(_)));
                if safe {
                    let skill_dir = dir.join(rel_path);
                    if let Some((n, d)) = read_skill_in_dir(&skill_dir) {
                        if plugin_skill_hidden(hidden, &name, &skill_dir.join("SKILL.md"), &n) {
                            continue;
                        }
                        if !out.iter().any(|(x, _)| *x == n) {
                            out.push((n, d));
                        }
                    }
                }
            }
        } else {
            scan_skill_root_where(&dir.join("skills"), out, |skill_file, skill_name| plugin_skill_hidden(hidden, &name, skill_file, skill_name));
        }
    }
}

/// Discover lazy skills from (in precedence order): project
/// `.tea/skills/*/SKILL.md`, `.claude/skills`, `.agents/skills` (Codex /
/// DeepSeek shared layout) and `.dsh/skills` (DeepSeek Harness), global
/// `<config_dir>/skills/*/SKILL.md`, and enabled plugin skills
/// `<config_dir>/plugins/<name>/skills/*/SKILL.md`. Only frontmatter
/// `name` + `description` are read here; the body is loaded later by the
/// `skill` tool. Project skills override global/plugin skills with the same name.
pub fn discover_skills_in(cwd: &Path, config_dir: &Path) -> Vec<(String, String)> {
    let hidden = load_hidden(config_dir);
    let mut out: Vec<(String, String)> = Vec::new();
    for (root, origin) in [
        (cwd.join(".tea").join("skills"), ".tea/skills"),
        (cwd.join(".claude").join("skills"), ".claude/skills"),
        (cwd.join(".agents").join("skills"), ".agents/skills"),
        (cwd.join(".dsh").join("skills"), ".dsh/skills"),
    ] {
        let ecosystem = project_skill_ecosystem(origin);
        scan_skill_root_where(&root, &mut out, |skill_file, skill_name| {
            hidden_contains(
                &hidden.skills,
                &HiddenEntry {
                    name: skill_name.to_string(),
                    ecosystem: ecosystem.to_string(),
                    origin: origin.to_string(),
                    path: Some(skill_file.display().to_string()),
                    scope: "project".to_string(),
                },
            )
        });
    }
    scan_skill_root(&config_dir.join("skills"), &mut out);
    scan_plugin_skills(config_dir, &hidden.skills, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Project-local skill roots understood by the three agent ecosystems:
/// Tea's own `.tea/skills`, Claude Code's `.claude/skills`, the
/// Codex/DeepSeek shared `.agents/skills`, and DeepSeek Harness `.dsh/skills`.
pub fn project_skill_roots(cwd: &Path) -> Vec<PathBuf> {
    vec![cwd.join(".tea").join("skills"), cwd.join(".claude").join("skills"), cwd.join(".agents").join("skills"), cwd.join(".dsh").join("skills")]
}

/// The current user's home directory (`HOME` / `USERPROFILE`).
pub fn default_home_dir() -> Option<PathBuf> {
    std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).ok().map(PathBuf::from).filter(|p| p.is_dir())
}

// ------------------------------------------------------------------ hidden (removed) registry

/// Stable identity of a skill/plugin the user removed from Tea's UI without
/// deleting the original files owned by Claude Code / Codex / DeepSeek Harness
/// or by a project directory.
///
/// Persisted in `<config_dir>/hidden_config.json` (legacy `hidden.json` is read
/// and migrated on load):
/// `{ "version": 1, "skills": [HiddenEntry], "plugins": [HiddenEntry] }`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HiddenEntry {
    pub name: String,
    /// Ecosystem of the entry (`claude` | `codex` | `deepseek` | `tea` | ...).
    /// Empty matches any ecosystem.
    #[serde(default)]
    pub ecosystem: String,
    /// Stable origin label (`~/.claude/skills`, `.claude/skills`, plugin name,
    /// repository label, ...).
    #[serde(default)]
    pub origin: String,
    /// Source path (`SKILL.md` file or plugin directory), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `external` | `project` | `plugin` | `repo`
    #[serde(default)]
    pub scope: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HiddenRegistry {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub skills: Vec<HiddenEntry>,
    #[serde(default)]
    pub plugins: Vec<HiddenEntry>,
}

static HIDDEN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Canonical hidden registry file name: `<config_dir>/hidden_config.json`.
pub const HIDDEN_CONFIG_FILE: &str = "hidden_config.json";
/// Legacy hidden registry file name: `<config_dir>/hidden.json`.
pub const LEGACY_HIDDEN_CONFIG_FILE: &str = "hidden.json";

/// `<config_dir>/hidden_config.json` — registry of entries removed from Tea's
/// UI (legacy `hidden.json` is read and migrated on load).
pub fn hidden_registry_path(config_dir: &Path) -> PathBuf {
    config_dir.join(HIDDEN_CONFIG_FILE)
}

fn legacy_hidden_registry_path(config_dir: &Path) -> PathBuf {
    config_dir.join(LEGACY_HIDDEN_CONFIG_FILE)
}

fn normalize_identity_path(path: &str) -> String {
    let mut s = path.trim().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(windows) {
        s = s.to_ascii_lowercase();
    }
    s
}

fn norm_hidden_path(p: &Option<String>) -> Option<String> {
    p.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(normalize_identity_path)
}

fn ecosystem_compatible(a: &str, b: &str) -> bool {
    a.is_empty() || b.is_empty() || a.eq_ignore_ascii_case(b)
}

/// True when hidden entry `h` hides the probed skill/plugin identity.
///
/// Rules:
/// - the name must always match;
/// - ecosystem must match when both sides carry one;
/// - the same normalized source path always matches — this also hides one
///   physical root discovered through two routes (e.g. project `.agents/skills`
///   is listed both as a project skill and as an external Codex skill);
/// - entries with scope `project` otherwise only match by path, so removing a
///   skill in one workspace never hides a same-named skill in another workspace;
/// - `external` / `plugin` / `repo` entries fall back to matching
///   `ecosystem` + `origin`, so the removal survives a moved home directory or
///   a plugin cache version bump.
pub fn hidden_entry_matches(h: &HiddenEntry, probe: &HiddenEntry) -> bool {
    if h.name != probe.name {
        return false;
    }
    if !ecosystem_compatible(&h.ecosystem, &probe.ecosystem) {
        return false;
    }
    if let (Some(hp), Some(pp)) = (norm_hidden_path(&h.path), norm_hidden_path(&probe.path)) {
        if hp == pp {
            return true;
        }
    }
    match h.scope.as_str() {
        "project" => false,
        _ => !h.origin.is_empty() && h.origin.eq_ignore_ascii_case(&probe.origin),
    }
}

/// True when any entry in `hidden` matches `probe`.
pub fn hidden_contains(hidden: &[HiddenEntry], probe: &HiddenEntry) -> bool {
    hidden.iter().any(|h| hidden_entry_matches(h, probe))
}

/// Read `<config_dir>/hidden_config.json` (missing / malformed file = empty
/// registry). When the new file is missing but the legacy `hidden.json` exists,
/// the legacy registry is read and copied to the new name (best effort, legacy
/// kept). If both exist the new file wins.
pub fn load_hidden(config_dir: &Path) -> HiddenRegistry {
    let path = hidden_registry_path(config_dir);
    let legacy = legacy_hidden_registry_path(config_dir);
    let (raw, from_legacy) = match std::fs::read_to_string(&path) {
        Ok(raw) => (Some(raw), false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::read_to_string(&legacy) {
            Ok(raw) => (Some(raw), true),
            Err(_) => (None, false),
        },
        Err(_) => (None, false),
    };
    let parsed = raw.and_then(|s| serde_json::from_str::<HiddenRegistry>(&s).ok());
    if from_legacy && parsed.is_some() {
        let _ = tea_config::migrate_config_file(config_dir, HIDDEN_CONFIG_FILE, LEGACY_HIDDEN_CONFIG_FILE);
    }
    parsed.unwrap_or_default()
}

fn save_hidden(config_dir: &Path, reg: &HiddenRegistry) -> Result<(), String> {
    let path = hidden_registry_path(config_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(reg).map_err(|e| format!("serialize hidden registry: {e}"))?;
    let stem = path.file_name().and_then(|s| s.to_str()).unwrap_or(HIDDEN_CONFIG_FILE);
    let tmp = path.with_file_name(format!(
        ".{stem}.tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    std::fs::write(&tmp, json.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename to {}: {e}", path.display()));
    }
    Ok(())
}

fn hide_entry(config_dir: &Path, skill: bool, entry: &HiddenEntry) -> Result<(), String> {
    if entry.name.trim().is_empty() {
        return Err("hidden entry requires a name".into());
    }
    let _guard = HIDDEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut reg = load_hidden(config_dir);
    let list = if skill { &mut reg.skills } else { &mut reg.plugins };
    if !hidden_contains(list, entry) {
        list.push(entry.clone());
    }
    reg.version = 1;
    save_hidden(config_dir, &reg)
}

/// Persist that a skill was removed from Tea (its source files are untouched).
pub fn hide_skill(config_dir: &Path, entry: &HiddenEntry) -> Result<(), String> {
    hide_entry(config_dir, true, entry)
}

/// Persist that a plugin was removed from Tea (its source files are untouched).
pub fn hide_plugin(config_dir: &Path, entry: &HiddenEntry) -> Result<(), String> {
    hide_entry(config_dir, false, entry)
}

fn clear_hidden<F: Fn(&HiddenEntry) -> bool>(config_dir: &Path, skill: bool, predicate: F) -> Result<bool, String> {
    if !hidden_registry_path(config_dir).is_file() && !legacy_hidden_registry_path(config_dir).is_file() {
        return Ok(false);
    }
    let _guard = HIDDEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut reg = load_hidden(config_dir);
    let list = if skill { &mut reg.skills } else { &mut reg.plugins };
    let before = list.len();
    list.retain(|e| !predicate(e));
    let changed = list.len() != before;
    if changed {
        save_hidden(config_dir, &reg)?;
    }
    Ok(changed)
}

/// Clear the hidden mark for a skill name (explicit install makes it visible again).
pub fn clear_hidden_skill(config_dir: &Path, name: &str) -> Result<bool, String> {
    let name = name.trim();
    clear_hidden(config_dir, true, |e| e.name == name)
}

/// Clear the hidden mark for a plugin name (explicit install makes it visible again).
pub fn clear_hidden_plugin(config_dir: &Path, name: &str) -> Result<bool, String> {
    let name = name.trim();
    clear_hidden(config_dir, false, |e| e.name == name)
}

/// Clear hidden skills that were contributed by an installed Tea plugin with this name.
pub fn clear_hidden_plugin_skills(config_dir: &Path, plugin: &str) -> Result<bool, String> {
    let plugin = plugin.trim();
    clear_hidden(config_dir, true, |e| e.scope == "plugin" && e.origin == plugin)
}

/// Ecosystem label for a project skill root origin (`.claude/skills` → `claude`, ...).
pub fn project_skill_ecosystem(origin: &str) -> &'static str {
    if origin.contains(".claude") {
        "claude"
    } else if origin.contains(".agents") {
        "codex"
    } else if origin.contains(".dsh") {
        "deepseek"
    } else {
        "tea"
    }
}

/// A skill installed by another agent (Claude Code, Codex, DeepSeek Harness) on
/// this machine. Read-only from Tea's point of view: listed in the skills
/// index and loadable by the `skill` tool without copying it into Tea's
/// own store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSkill {
    pub name: String,
    pub description: String,
    /// `claude` | `codex` | `deepseek`
    pub ecosystem: &'static str,
    /// Human-readable location label (`~/.claude/skills`, plugin name, ...).
    pub origin: String,
    /// `SKILL.md` file path.
    pub path: PathBuf,
    /// Plugin that contributed the skill, if any.
    pub plugin: Option<String>,
}

/// Roots owned by Claude Code / Codex / DeepSeek Harness for this workspace and
/// user. Returns `(root_dir, ecosystem, origin_label, skip_hidden_dirs)`.
pub fn external_skill_roots(cwd: &Path, home: &Path) -> Vec<(PathBuf, &'static str, String, bool)> {
    vec![
        (cwd.join(".agents").join("skills"), "codex", ".agents/skills (project)".to_string(), true),
        (cwd.join(".dsh").join("skills"), "deepseek", ".dsh/skills (project)".to_string(), true),
        (home.join(".claude").join("skills"), "claude", "~/.claude/skills".to_string(), true),
        (home.join(".agents").join("skills"), "codex", "~/.agents/skills".to_string(), true),
        (home.join(".codex").join("skills"), "codex", "~/.codex/skills".to_string(), true),
        // DeepSeek Harness keeps its bundled system skills under `.system`; skip dot dirs.
        (home.join(".dsh").join("skills"), "deepseek", "~/.dsh/skills".to_string(), true),
    ]
}

fn scan_external_root(root: &Path, ecosystem: &'static str, origin: &str, skip_dot_dirs: bool, hidden: &[HiddenEntry], out: &mut Vec<ExternalSkill>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        if skip_dot_dirs && dir.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false) {
            continue;
        }
        let skill = dir.join("SKILL.md");
        let Some((name, description)) = read_skill_in_dir(&dir) else {
            // Claude plugin layout: skills/<group>/<name>/SKILL.md — keep looking one level down.
            continue;
        };
        let probe = HiddenEntry {
            name: name.clone(),
            ecosystem: ecosystem.to_string(),
            origin: origin.to_string(),
            path: Some(skill.display().to_string()),
            scope: "external".to_string(),
        };
        if hidden_contains(hidden, &probe) {
            continue;
        }
        if out.iter().any(|s| s.name == name) {
            continue;
        }
        out.push(ExternalSkill { name, description, ecosystem, origin: origin.to_string(), path: skill, plugin: None });
    }
}

/// Skill directories contributed by one plugin root: explicit manifest
/// `skills` entries (string or array) when present, otherwise `skills/*/SKILL.md`.
fn plugin_skill_dirs_loose(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let manifest = ["plugin.json", ".claude-plugin/plugin.json", ".codex-plugin/plugin.json", ".cursor-plugin/plugin.json"]
        .iter()
        .map(|rel| root.join(rel))
        .find(|p| p.is_file())
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    if let Some(v) = &manifest {
        let listed: Vec<String> = match v.get("skills") {
            Some(serde_json::Value::String(s)) => vec![s.clone()],
            Some(serde_json::Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        };
        for rel in listed {
            let clean = rel.trim().trim_start_matches("./").trim_end_matches('/');
            let rel_path = Path::new(clean);
            let safe = !clean.is_empty() && !rel_path.is_absolute() && rel_path.components().all(|c| matches!(c, std::path::Component::Normal(_)));
            if !safe {
                continue;
            }
            let dir = root.join(rel_path);
            if dir.join("SKILL.md").is_file() {
                out.push(dir);
            } else if dir.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    let mut kids: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
                    kids.sort();
                    for kid in kids {
                        if kid.join("SKILL.md").is_file() {
                            out.push(kid);
                        }
                    }
                }
            }
        }
    }
    if out.is_empty() {
        if let Ok(rd) = std::fs::read_dir(root.join("skills")) {
            let mut kids: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
            kids.sort();
            for kid in kids {
                if kid.join("SKILL.md").is_file() {
                    out.push(kid);
                }
            }
        }
    }
    out
}

fn scan_plugin_root_skills(plugin_root: &Path, plugin_name: &str, ecosystem: &'static str, origin: &str, hidden: &[HiddenEntry], out: &mut Vec<ExternalSkill>) {
    for dir in plugin_skill_dirs_loose(plugin_root) {
        let Some((name, description)) = read_skill_in_dir(&dir) else { continue };
        let skill_file = dir.join("SKILL.md");
        let probe = HiddenEntry {
            name: name.clone(),
            ecosystem: ecosystem.to_string(),
            origin: origin.to_string(),
            path: Some(skill_file.display().to_string()),
            scope: "external".to_string(),
        };
        if hidden_contains(hidden, &probe) {
            continue;
        }
        if out.iter().any(|s| s.name == name) {
            continue;
        }
        out.push(ExternalSkill { name, description, ecosystem, origin: origin.to_string(), path: skill_file, plugin: Some(plugin_name.to_string()) });
    }
}

fn walk_plugin_roots(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || out.len() > 200 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut kids: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    kids.sort();
    for kid in kids {
        let hidden = kid.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false);
        if hidden && kid.file_name().and_then(|n| n.to_str()) != Some(".claude-plugin") && kid.file_name().and_then(|n| n.to_str()) != Some(".codex-plugin") {
            continue;
        }
        if kid.file_name().and_then(|n| n.to_str()) == Some("skills") || kid.join("SKILL.md").is_file() {
            continue;
        }
        let is_plugin =
            ["plugin.json", ".claude-plugin/plugin.json", ".codex-plugin/plugin.json", ".cursor-plugin/plugin.json"].iter().any(|rel| kid.join(rel).is_file());
        if is_plugin {
            out.push(kid);
        } else {
            walk_plugin_roots(&kid, depth - 1, out);
        }
    }
}

/// Claude Code plugins installed on this machine: `<home>/.claude/plugins/installed_plugins.json`
/// (`plugins: {"name@marketplace": [{installPath}, ...]}`), with a scan of
/// `<home>/.claude/plugins/cache/<marketplace>/<plugin>/<version>` as fallback.
fn claude_installed_plugin_dirs(home: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let root = home.join(".claude").join("plugins");
    let raw = std::fs::read_to_string(root.join("installed_plugins.json")).ok();
    if let Some(v) = raw.and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) {
        if let Some(plugins) = v.get("plugins").and_then(|p| p.as_object()) {
            for (key, val) in plugins {
                let name = key.split('@').next().unwrap_or(key).to_string();
                let installs = val.as_array().cloned().unwrap_or_default();
                for inst in installs {
                    if let Some(path) = inst.get("installPath").and_then(|p| p.as_str()) {
                        let p = PathBuf::from(path);
                        if p.is_dir() && !out.iter().any(|(_, existing)| existing == &p) {
                            out.push((name.clone(), p));
                        }
                    }
                }
            }
        }
    }
    if out.is_empty() {
        // Fallback: cache/<marketplace>/<plugin>/<version>/ with a plugin manifest.
        let cache = root.join("cache");
        if let Ok(markets) = std::fs::read_dir(&cache) {
            for market in markets.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()) {
                for plugin in std::fs::read_dir(&market).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()) {
                    let pname = plugin.file_name().and_then(|n| n.to_str()).unwrap_or("plugin").to_string();
                    for ver in std::fs::read_dir(&plugin).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()) {
                        let has_manifest = [".claude-plugin/plugin.json", "plugin.json", "skills"].iter().any(|rel| ver.join(rel).exists());
                        if has_manifest {
                            out.push((pname.clone(), ver));
                        }
                    }
                }
            }
        }
    }
    out
}

/// Discover skills installed by Claude Code, Codex and DeepSeek Harness on this
/// machine (user roots, project roots for the other agents, and installed
/// plugins from those agents). Order: Claude Code first, then Codex, then
/// DeepSeek; duplicate names keep the first. Skills hidden in
/// `<config_dir>/hidden_config.json` are skipped (yielding the next same-named
/// skill from another ecosystem/origin, if any).
pub fn discover_external_skills(cwd: &Path, home: &Path) -> Vec<ExternalSkill> {
    discover_external_skills_in(cwd, home, &skills_config_dir())
}

/// Like [`discover_external_skills`], reading the hidden registry from an
/// explicit `config_dir` (used by the workspace catalog and tests).
pub fn discover_external_skills_in(cwd: &Path, home: &Path, config_dir: &Path) -> Vec<ExternalSkill> {
    let hidden = load_hidden(config_dir);
    let mut out: Vec<ExternalSkill> = Vec::new();
    // User + project roots, ordered Claude → Codex → DeepSeek.
    let mut roots = external_skill_roots(cwd, home);
    roots.sort_by_key(|(_, eco, _, _)| match *eco {
        "claude" => 0,
        "codex" => 1,
        _ => 2,
    });
    for (root, eco, origin, skip_dot_dirs) in &roots {
        scan_external_root(root, eco, origin, *skip_dot_dirs, &hidden.skills, &mut out);
    }
    // Claude Code installed plugins (skipped entirely when the user removed the plugin).
    for (name, dir) in claude_installed_plugin_dirs(home) {
        if external_plugin_hidden(&hidden.plugins, &name, "claude") {
            continue;
        }
        scan_plugin_root_skills(&dir, &name, "claude", &format!("Claude Code plugin: {name}"), &hidden.skills, &mut out);
    }
    // Codex installed plugins (~/.codex/plugins/<...>).
    let mut codex_roots = Vec::new();
    walk_plugin_roots(&home.join(".codex").join("plugins"), 4, &mut codex_roots);
    for dir in codex_roots {
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("plugin").to_string();
        if external_plugin_hidden(&hidden.plugins, &name, "codex") {
            continue;
        }
        scan_plugin_root_skills(&dir, &name, "codex", &format!("Codex plugin: {name}"), &hidden.skills, &mut out);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// True when an external plugin removed from Tea's plugin catalog also hides
/// the skills it contributed (matched by plugin name + ecosystem so hiding
/// Claude's plugin leaves a same-named Codex plugin untouched).
fn external_plugin_hidden(hidden_plugins: &[HiddenEntry], plugin_name: &str, ecosystem: &str) -> bool {
    hidden_plugins
        .iter()
        .any(|h| h.scope == "external" && h.ecosystem.eq_ignore_ascii_case(ecosystem) && (h.name == plugin_name || h.name.eq_ignore_ascii_case(plugin_name)))
}

/// Discover skills using the default config dir (`TEA_CONFIG_DIR` /
/// `%APPDATA%`/tea / `~/.config/tea`), plus the skills installed by
/// Claude Code, Codex and DeepSeek Harness on this machine (read-only:
/// Tea-owned skills win on name conflicts).
pub fn discover_skills(cwd: &Path) -> Vec<(String, String)> {
    let mut out = discover_skills_in(cwd, &skills_config_dir());
    if let Some(home) = default_home_dir() {
        for s in discover_external_skills(cwd, &home) {
            if !out.iter().any(|(n, _)| *n == s.name) {
                out.push((s.name, s.description));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_prompt_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn segments_are_ordered_and_prefix_stable() {
        let mut inputs = PromptInputs {
            base: "BASE".into(),
            project_rules: vec![("AGENTS.md".into(), "RULE".into())],
            memory: vec![],
            skills: vec![("zeta".into(), "last".into()), ("alpha".into(), "first".into())],
            cwd: Some("/work".into()),
            date: Some("2026-12-25".into()),
            extra_volatile: None,
        };
        let s1 = build_segments(&inputs);
        // Volatile change must not disturb L0–L2 bytes.
        inputs.date = Some("2026-12-26".into());
        let s2 = build_segments(&inputs);
        assert_eq!(s1.l0_system, s2.l0_system);
        assert_eq!(s1.l1_project, s2.l1_project);
        assert_eq!(s1.l2_skills, s2.l2_skills);
        assert_ne!(s1.l3_volatile, s2.l3_volatile);
        // Skills sorted alphabetically regardless of input order.
        assert!(s1.l2_skills.find("alpha").unwrap() < s1.l2_skills.find("zeta").unwrap());
        let sys = render_system(&s1);
        let idx = |needle: &str| sys.find(needle).unwrap();
        assert!(idx("BASE") < idx("RULE") && idx("RULE") < idx("Skills index") && idx("Skills index") < idx("cwd: /work"));
        assert_eq!(
            sys,
            render_system(&build_segments(&PromptInputs {
                base: "BASE".into(),
                project_rules: vec![("AGENTS.md".into(), "RULE".into())],
                memory: vec![],
                skills: vec![("zeta".into(), "last".into()), ("alpha".into(), "first".into())],
                cwd: Some("/work".into()),
                date: Some("2026-12-25".into()),
                extra_volatile: None,
            }))
        );
    }

    #[test]
    fn extra_volatile_is_appended_to_the_l3_tail_only() {
        let base = PromptInputs {
            base: "BASE".into(),
            project_rules: vec![("AGENTS.md".into(), "RULE".into())],
            memory: vec![],
            skills: vec![("alpha".into(), "first".into())],
            cwd: Some("/work".into()),
            date: Some("2026-12-25".into()),
            extra_volatile: None,
        };
        let inbox = "## Team inbox (unread messages from other agents)\n- [seq 3] from codex:other: please check src/lib.rs";
        let with_inbox = PromptInputs { extra_volatile: Some(inbox.to_string()), ..base.clone() };
        let plain = build_segments(&base);
        let with = build_segments(&with_inbox);
        // Extra volatile content never disturbs the cache-stable segments.
        assert_eq!(plain.l0_system, with.l0_system);
        assert_eq!(plain.l1_project, with.l1_project);
        assert_eq!(plain.l2_skills, with.l2_skills);
        assert!(with.l3_volatile.contains("date: 2026-12-25"));
        assert!(with.l3_volatile.contains("Team inbox"));
        assert!(with.l3_volatile.find("date: 2026-12-25").unwrap() < with.l3_volatile.find("Team inbox").unwrap());
        let sys = assemble_system(&with_inbox);
        assert!(sys.ends_with("please check src/lib.rs"), "{sys}");
        // Empty/blank extras add nothing.
        let blank = PromptInputs { extra_volatile: Some("  \n ".into()), ..base.clone() };
        assert_eq!(build_segments(&blank).l3_volatile, plain.l3_volatile);
    }

    #[test]
    fn memory_is_rendered_and_capped() {
        let inputs = PromptInputs {
            base: "BASE".into(),
            project_rules: vec![],
            memory: vec![("~/.tea/MEMORY.md".into(), "global note".into()), ("MEMORY.md".into(), "x".repeat(MAX_MEMORY_PROJECT_CHARS + 100))],
            skills: vec![],
            cwd: None,
            date: None,
            extra_volatile: None,
        };
        let seg = build_segments(&inputs);
        assert!(seg.l1_project.contains("# Memory"));
        assert!(seg.l1_project.contains("global note"));
        assert!(seg.l1_project.contains("truncated"));
        // Memory comes after project rules when both exist.
        let with_rules = PromptInputs { project_rules: vec![("AGENTS.md".into(), "RULE".into())], ..inputs };
        let seg2 = build_segments(&with_rules);
        assert!(seg2.l1_project.find("RULE").unwrap() < seg2.l1_project.find("# Memory").unwrap());
    }

    #[test]
    fn discovers_project_memory() {
        let root = tmp("mem");
        let mem_dir = root.join(".tea");
        std::fs::create_dir_all(&mem_dir).unwrap();
        std::fs::write(mem_dir.join("MEMORY.md"), "project fact\n").unwrap();
        let mem = discover_memory(&root);
        assert!(mem.iter().any(|(label, content)| label.contains("MEMORY.md") && content == "project fact"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discovers_rules_and_skills() {
        let root = tmp("disc");
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("AGENTS.md"), "root rule").unwrap();
        std::fs::write(sub.join("AGENTS.md"), "sub rule").unwrap();
        std::fs::write(sub.join("CLAUDE.md"), "claude rule").unwrap();
        let rules = discover_rules(&sub);
        let texts: Vec<&str> = rules.iter().map(|(_, c)| c.as_str()).collect();
        assert!(texts.contains(&"sub rule"));
        assert!(texts.contains(&"claude rule"));
        // root rule appears before sub rule (less specific first)
        let root_pos = texts.iter().position(|t| *t == "root rule").unwrap();
        let sub_pos = texts.iter().position(|t| *t == "sub rule").unwrap();
        assert!(root_pos < sub_pos);

        let skill_dir = sub.join(".tea/skills/my-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "---\nname: my-skill\ndescription: does something useful\n---\nbody here").unwrap();
        let skills = discover_skills_in(&sub, &root.join("cfg"));
        assert_eq!(skills, vec![("my-skill".into(), "does something useful".into())]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discovers_global_and_plugin_skills_with_project_precedence() {
        let root = tmp("skills_all");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        let write = |p: &Path, content: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        };
        // Project skills (win over global/plugin with the same name).
        write(&cwd.join(".tea/skills/shared/SKILL.md"), "---\nname: shared\ndescription: project version\n---\nbody");
        write(&cwd.join(".claude/skills/proj-only/SKILL.md"), "---\nname: proj-only\ndescription: in claude dir\n---\n");
        // Global installed skill + a conflicting `shared`.
        write(&cfg.join("skills/global-only/SKILL.md"), "---\nname: global-only\ndescription: installed globally\n---\n");
        write(&cfg.join("skills/shared/SKILL.md"), "---\nname: shared\ndescription: global version\n---\n");
        // Enabled plugin (auto-discovery under skills/*).
        write(&cfg.join("plugins/myplug/plugin.json"), r#"{"name":"myplug","version":"1.0.0","description":"","author":""}"#);
        write(&cfg.join("plugins/myplug/skills/plug-skill/SKILL.md"), "---\nname: plug-skill\ndescription: from enabled plugin\n---\n");
        // Disabled plugin: its skills must be hidden.
        write(&cfg.join("plugins/offplug/plugin.json"), r#"{"name":"offplug","version":"1.0.0","description":"","author":""}"#);
        write(&cfg.join("plugins/offplug/skills/off-skill/SKILL.md"), "---\nname: off-skill\ndescription: from disabled plugin\n---\n");
        // Enabled plugin with explicit skills dirs.
        write(&cfg.join("plugins/expl/plugin.json"), r#"{"name":"expl","version":"1.0.0","description":"","author":"","skills":["custom/dir"]}"#);
        write(&cfg.join("plugins/expl/custom/dir/SKILL.md"), "---\nname: explicit-skill\ndescription: explicit dir\n---\n");
        write(&cfg.join("plugins/state.json"), r#"{"offplug": false}"#);

        let skills = discover_skills_in(&cwd, &cfg);
        let names: Vec<&str> = skills.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["explicit-skill", "global-only", "plug-skill", "proj-only", "shared"], "{skills:?}");
        let shared = skills.iter().find(|(n, _)| n == "shared").unwrap();
        assert_eq!(shared.1, "project version", "project skill must override global/plugin");
        assert!(!names.contains(&"off-skill"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_sections_are_omitted() {
        let s = assemble_system(&PromptInputs { base: "BASE".into(), ..Default::default() });
        assert!(s.starts_with("BASE"));
        assert!(!s.contains("# Project rules"));
        assert!(!s.contains("# Skills index"));
    }

    #[test]
    fn discovers_external_skills_from_claude_codex_and_deepseek_homes() {
        let root = tmp("external");
        let home = root.join("home");
        let cwd = root.join("ws");
        let write = |p: &Path, content: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        };
        // User-level skills of the three ecosystems.
        write(&home.join(".claude/skills/claude-skill/SKILL.md"), "---\nname: claude-skill\ndescription: from claude\n---\n");
        write(&home.join(".agents/skills/agents-skill/SKILL.md"), "---\nname: agents-skill\ndescription: from agents dir\n---\n");
        write(&home.join(".codex/skills/codex-skill/SKILL.md"), "---\nname: codex-skill\ndescription: from codex\n---\n");
        write(&home.join(".dsh/skills/deepseek-skill/SKILL.md"), "---\nname: deepseek-skill\ndescription: from deepseek\n---\n");
        // DeepSeek's bundled `.system` dir is ignored.
        write(&home.join(".dsh/skills/.system/hidden-skill/SKILL.md"), "---\nname: hidden-skill\ndescription: system\n---\n");
        // Project-level shared roots.
        write(&cwd.join(".agents/skills/proj-agents/SKILL.md"), "---\nname: proj-agents\ndescription: project agents\n---\n");
        write(&cwd.join(".dsh/skills/proj-dsh/SKILL.md"), "---\nname: proj-dsh\ndescription: project dsh\n---\n");
        // Claude Code installed plugin (installed_plugins.json + plugin skills).
        let plug = home.join(".claude/plugins/cache/market/demo-plugin/1.2.0");
        write(&plug.join(".claude-plugin/plugin.json"), r#"{"name":"demo-plugin","skills":["./skills/plug-a","./skills/plug-b"]}"#);
        write(&plug.join("skills/plug-a/SKILL.md"), "---\nname: plug-a\ndescription: plugin skill a\n---\n");
        write(&plug.join("skills/plug-b/SKILL.md"), "---\nname: plug-b\ndescription: plugin skill b\n---\n");
        write(
            &home.join(".claude/plugins/installed_plugins.json"),
            &format!(r#"{{"version":2,"plugins":{{"demo-plugin@market":[{{"installPath":{:?}}}]}}}}"#, plug.to_string_lossy()),
        );
        // Codex installed plugin under ~/.codex/plugins/<name>/.
        let cplug = home.join(".codex/plugins/codex-plug");
        write(&cplug.join(".codex-plugin/plugin.json"), r#"{"name":"codex-plug"}"#);
        write(&cplug.join("skills/cx-skill/SKILL.md"), "---\nname: cx-skill\ndescription: codex plugin skill\n---\n");

        let found = discover_external_skills(&cwd, &home);
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["agents-skill", "claude-skill", "codex-skill", "cx-skill", "deepseek-skill", "plug-a", "plug-b", "proj-agents", "proj-dsh"],
            "{found:?}"
        );
        let by = |n: &str| found.iter().find(|s| s.name == n).unwrap();
        assert_eq!(by("claude-skill").ecosystem, "claude");
        assert_eq!(by("agents-skill").ecosystem, "codex");
        assert_eq!(by("codex-skill").ecosystem, "codex");
        assert_eq!(by("deepseek-skill").ecosystem, "deepseek");
        assert_eq!(by("plug-a").ecosystem, "claude");
        assert_eq!(by("plug-a").plugin.as_deref(), Some("demo-plugin"));
        assert!(by("plug-a").path.ends_with("SKILL.md"));
        assert_eq!(by("cx-skill").ecosystem, "codex");
        assert!(by("cx-skill").plugin.as_deref() == Some("codex-plug"));
        assert!(!names.contains(&"hidden-skill"), "DeepSeek .system skills must be skipped");

        // Missing directories are simply absent.
        let empty_home = root.join("empty-home");
        std::fs::create_dir_all(&empty_home).unwrap();
        assert!(discover_external_skills(&root.join("empty-ws"), &empty_home).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hidden_registry_filters_external_project_and_plugin_skills() {
        let root = tmp("hidden");
        let home = root.join("home");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        let write = |p: &Path, content: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        };
        // Same-named external skills in two ecosystems plus an unrelated one.
        write(&home.join(".claude/skills/brand-guidelines/SKILL.md"), "---\nname: brand-guidelines\ndescription: from claude\n---\n");
        write(&home.join(".codex/skills/brand-guidelines/SKILL.md"), "---\nname: brand-guidelines\ndescription: from codex\n---\n");
        write(&home.join(".claude/skills/claude-keep/SKILL.md"), "---\nname: claude-keep\ndescription: keep me\n---\n");
        // Project skills (Tea own .tea/skills, Claude project .claude/skills) and a plugin skill.
        write(&cwd.join(".tea/skills/proj-hide/SKILL.md"), "---\nname: proj-hide\ndescription: project\n---\n");
        write(&cwd.join(".claude/skills/proj-claude/SKILL.md"), "---\nname: proj-claude\ndescription: project claude\n---\n");
        write(&cfg.join("plugins/plug/plugin.json"), r#"{"name":"plug","version":"1.0.0","description":"","author":""}"#);
        write(&cfg.join("plugins/plug/skills/plug-hide/SKILL.md"), "---\nname: plug-hide\ndescription: plugin skill\n---\n");

        let names = |v: Vec<(String, String)>| v.into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert!(names(discover_skills_in(&cwd, &cfg)).contains(&"proj-hide".to_string()));
        assert!(names(discover_skills_in(&cwd, &cfg)).contains(&"proj-claude".to_string()));
        assert!(names(discover_skills_in(&cwd, &cfg)).contains(&"plug-hide".to_string()));
        let ext = discover_external_skills_in(&cwd, &home, &cfg);
        let claude = ext.iter().find(|s| s.name == "brand-guidelines").unwrap();
        assert_eq!(claude.ecosystem, "claude");

        // Hide Claude's brand-guidelines: identity is claude + ~/.claude/skills (+ path).
        let hidden_claude = HiddenEntry {
            name: "brand-guidelines".into(),
            ecosystem: "claude".into(),
            origin: "~/.claude/skills".into(),
            path: Some(home.join(".claude/skills/brand-guidelines/SKILL.md").display().to_string()),
            scope: "external".into(),
        };
        hide_skill(&cfg, &hidden_claude).unwrap();
        let ext = discover_external_skills_in(&cwd, &home, &cfg);
        let brand = ext.iter().find(|s| s.name == "brand-guidelines").expect("codex same-name skill stays visible");
        assert_eq!(brand.ecosystem, "codex");
        assert!(ext.iter().any(|s| s.name == "claude-keep"));
        assert_eq!(load_hidden(&cfg).skills.len(), 1);
        assert!(hidden_registry_path(&cfg).is_file());
        // Origin fallback still matches when the home directory path changes.
        let other_home = root.join("other-home");
        write(&other_home.join(".claude/skills/brand-guidelines/SKILL.md"), "---\nname: brand-guidelines\ndescription: from claude\n---\n");
        let ext2 = discover_external_skills_in(&cwd, &other_home, &cfg);
        assert!(ext2.iter().all(|s| s.name != "brand-guidelines" || s.ecosystem != "claude"), "{ext2:?}");

        // Hide project skills in cwd: filtered from prompt discovery, files stay.
        let project_probe = |name: &str, origin: &str, path: &Path| HiddenEntry {
            name: name.into(),
            ecosystem: project_skill_ecosystem(origin).into(),
            origin: origin.into(),
            path: Some(path.display().to_string()),
            scope: "project".into(),
        };
        hide_skill(&cfg, &project_probe("proj-hide", ".tea/skills", &cwd.join(".tea/skills/proj-hide/SKILL.md"))).unwrap();
        hide_skill(&cfg, &project_probe("proj-claude", ".claude/skills", &cwd.join(".claude/skills/proj-claude/SKILL.md"))).unwrap();
        let left = names(discover_skills_in(&cwd, &cfg));
        assert!(!left.contains(&"proj-hide".to_string()) && !left.contains(&"proj-claude".to_string()), "{left:?}");
        assert!(cwd.join(".tea/skills/proj-hide/SKILL.md").is_file());
        assert!(cwd.join(".claude/skills/proj-claude/SKILL.md").is_file());
        // Another workspace's same-named project skill is not hidden.
        let other_ws = root.join("other-ws");
        write(&other_ws.join(".tea/skills/proj-hide/SKILL.md"), "---\nname: proj-hide\ndescription: other\n---\n");
        assert!(names(discover_skills_in(&other_ws, &cfg)).contains(&"proj-hide".to_string()));

        // Hide a plugin-contributed skill (identity: plugin name + path).
        let plug_skill = HiddenEntry {
            name: "plug-hide".into(),
            ecosystem: "tea".into(),
            origin: "plug".into(),
            path: Some(cfg.join("plugins/plug/skills/plug-hide/SKILL.md").display().to_string()),
            scope: "plugin".into(),
        };
        hide_skill(&cfg, &plug_skill).unwrap();
        assert!(!names(discover_skills_in(&cwd, &cfg)).contains(&"plug-hide".to_string()));
        assert!(cfg.join("plugins/plug/skills/plug-hide/SKILL.md").is_file());
        // Clearing hidden marks (explicit install) makes them visible again.
        assert!(clear_hidden_skill(&cfg, "plug-hide").unwrap());
        assert!(names(discover_skills_in(&cwd, &cfg)).contains(&"plug-hide".to_string()));
        assert_eq!(load_hidden(&cfg).skills.len(), 3, "project + project + external remain");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_hidden_json_is_read_migrated_and_new_file_wins() {
        let root = tmp("hidden_migration");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let legacy = cfg.join(LEGACY_HIDDEN_CONFIG_FILE);
        let legacy_body = r#"{"version":1,"skills":[{"name":"old-skill","ecosystem":"claude","origin":"~/.claude/skills","scope":"external"}],"plugins":[]}"#;
        std::fs::write(&legacy, legacy_body).unwrap();

        // Legacy-only: registry loads and is copied to hidden_config.json.
        let reg = load_hidden(&cfg);
        assert_eq!(reg.skills.len(), 1);
        assert_eq!(reg.skills[0].name, "old-skill");
        assert!(hidden_registry_path(&cfg).is_file());
        assert_eq!(hidden_registry_path(&cfg).file_name().and_then(|s| s.to_str()), Some("hidden_config.json"));
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_body, "legacy file kept untouched");
        assert_eq!(std::fs::read_to_string(hidden_registry_path(&cfg)).unwrap(), legacy_body);

        // Clearing a hidden mark loaded from the legacy file removes the entry
        // and writes only the new file.
        assert!(clear_hidden_skill(&cfg, "old-skill").unwrap());
        assert!(load_hidden(&cfg).skills.is_empty());
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_body, "legacy file is never rewritten");

        // Both exist: the new file wins.
        std::fs::write(&legacy, r#"{"version":1,"skills":[{"name":"legacy-skill","ecosystem":"claude","origin":"o","scope":"external"}],"plugins":[]}"#)
            .unwrap();
        std::fs::write(
            hidden_registry_path(&cfg),
            r#"{"version":1,"skills":[{"name":"new-skill","ecosystem":"claude","origin":"o","scope":"external"}],"plugins":[]}"#,
        )
        .unwrap();
        let reg = load_hidden(&cfg);
        let names: Vec<&str> = reg.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["new-skill"], "hidden_config.json wins over legacy hidden.json");

        // A legacy-only registry cleared without a prior load_hidden() still works.
        let cfg2 = root.join("cfg2");
        std::fs::create_dir_all(&cfg2).unwrap();
        std::fs::write(cfg2.join(LEGACY_HIDDEN_CONFIG_FILE), legacy_body).unwrap();
        assert!(clear_hidden_skill(&cfg2, "old-skill").unwrap());
        assert!(load_hidden(&cfg2).skills.is_empty());
        assert!(hidden_registry_path(&cfg2).is_file());

        // Corrupt legacy with no new file yields an empty registry and is not copied.
        let cfg3 = root.join("cfg3");
        std::fs::create_dir_all(&cfg3).unwrap();
        std::fs::write(cfg3.join(LEGACY_HIDDEN_CONFIG_FILE), "{broken").unwrap();
        assert_eq!(load_hidden(&cfg3), HiddenRegistry::default());
        assert!(!hidden_registry_path(&cfg3).exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
