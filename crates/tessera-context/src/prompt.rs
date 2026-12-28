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
    let l3_volatile = l3_parts.join("\n");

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
        let global = PathBuf::from(&home).join(".tessera").join("AGENTS.md");
        if global.is_file() {
            files.push(("~/.tessera/AGENTS.md".to_string(), global));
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

/// Discover curated memory files: global `~/.tessera/MEMORY.md` (capped at
/// 2k chars) and project `<cwd>/.tessera/MEMORY.md` (capped at 4k chars).
pub fn discover_memory(cwd: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let global = PathBuf::from(&home).join(".tessera").join("MEMORY.md");
        if let Ok(content) = std::fs::read_to_string(&global) {
            let content = content.trim().to_string();
            if !content.is_empty() {
                out.push(("~/.tessera/MEMORY.md".to_string(), content));
            }
        }
    }
    let project = cwd.join(".tessera").join("MEMORY.md");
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

/// Config directory used for installed global skills/plugins. Mirrors
/// `tessera_config::default_config_dir` (kept local to avoid a crate cycle).
fn skills_config_dir() -> PathBuf {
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

fn read_skill_in_dir(dir: &Path) -> Option<(String, String)> {
    let content = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let fallback = dir.file_name().and_then(|s| s.to_str()).unwrap_or("skill");
    Some(parse_skill_md(&content, fallback))
}

fn scan_skill_root(root: &Path, out: &mut Vec<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        if let Some((name, desc)) = read_skill_in_dir(&dir) {
            if !out.iter().any(|(n, _)| *n == name) {
                out.push((name, desc));
            }
        }
    }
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
fn scan_plugin_skills(config_dir: &Path, out: &mut Vec<(String, String)>) {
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
                    if let Some((n, d)) = read_skill_in_dir(&dir.join(rel_path)) {
                        if !out.iter().any(|(x, _)| *x == n) {
                            out.push((n, d));
                        }
                    }
                }
            }
        } else {
            scan_skill_root(&dir.join("skills"), out);
        }
    }
}

/// Discover lazy skills from (in precedence order): project
/// `.tessera/skills/*/SKILL.md`, `.claude/skills`, `.agents/skills` (Codex /
/// DeepSeek shared layout) and `.dsh/skills` (DeepSeek Harness), global
/// `<config_dir>/skills/*/SKILL.md`, and enabled plugin skills
/// `<config_dir>/plugins/<name>/skills/*/SKILL.md`. Only frontmatter
/// `name` + `description` are read here; the body is loaded later by the
/// `skill` tool. Project skills override global/plugin skills with the same name.
pub fn discover_skills_in(cwd: &Path, config_dir: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for root in project_skill_roots(cwd) {
        scan_skill_root(&root, &mut out);
    }
    scan_skill_root(&config_dir.join("skills"), &mut out);
    scan_plugin_skills(config_dir, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Project-local skill roots understood by the three agent ecosystems:
/// Tessera's own `.tessera/skills`, Claude Code's `.claude/skills`, the
/// Codex/DeepSeek shared `.agents/skills`, and DeepSeek Harness `.dsh/skills`.
pub fn project_skill_roots(cwd: &Path) -> Vec<PathBuf> {
    vec![cwd.join(".tessera").join("skills"), cwd.join(".claude").join("skills"), cwd.join(".agents").join("skills"), cwd.join(".dsh").join("skills")]
}

/// The current user's home directory (`HOME` / `USERPROFILE`).
pub fn default_home_dir() -> Option<PathBuf> {
    std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).ok().map(PathBuf::from).filter(|p| p.is_dir())
}

/// A skill installed by another agent (Claude Code, Codex, DeepSeek Harness) on
/// this machine. Read-only from Tessera's point of view: listed in the skills
/// index and loadable by the `skill` tool without copying it into Tessera's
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

fn scan_external_root(root: &Path, ecosystem: &'static str, origin: &str, skip_hidden: bool, out: &mut Vec<ExternalSkill>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        if skip_hidden && dir.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false) {
            continue;
        }
        let skill = dir.join("SKILL.md");
        let Some((name, description)) = read_skill_in_dir(&dir) else {
            // Claude plugin layout: skills/<group>/<name>/SKILL.md — keep looking one level down.
            continue;
        };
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

fn scan_plugin_root_skills(plugin_root: &Path, plugin_name: &str, ecosystem: &'static str, origin: &str, out: &mut Vec<ExternalSkill>) {
    for dir in plugin_skill_dirs_loose(plugin_root) {
        let Some((name, description)) = read_skill_in_dir(&dir) else { continue };
        if out.iter().any(|s| s.name == name) {
            continue;
        }
        out.push(ExternalSkill { name, description, ecosystem, origin: origin.to_string(), path: dir.join("SKILL.md"), plugin: Some(plugin_name.to_string()) });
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
/// DeepSeek; duplicate names keep the first.
pub fn discover_external_skills(cwd: &Path, home: &Path) -> Vec<ExternalSkill> {
    let mut out: Vec<ExternalSkill> = Vec::new();
    // User + project roots, ordered Claude → Codex → DeepSeek.
    let mut roots = external_skill_roots(cwd, home);
    roots.sort_by_key(|(_, eco, _, _)| match *eco {
        "claude" => 0,
        "codex" => 1,
        _ => 2,
    });
    for (root, eco, origin, skip_hidden) in &roots {
        scan_external_root(root, eco, origin, *skip_hidden, &mut out);
    }
    // Claude Code installed plugins.
    for (name, dir) in claude_installed_plugin_dirs(home) {
        scan_plugin_root_skills(&dir, &name, "claude", &format!("Claude Code plugin: {name}"), &mut out);
    }
    // Codex installed plugins (~/.codex/plugins/<...>).
    let mut codex_roots = Vec::new();
    walk_plugin_roots(&home.join(".codex").join("plugins"), 4, &mut codex_roots);
    for dir in codex_roots {
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("plugin").to_string();
        scan_plugin_root_skills(&dir, &name, "codex", &format!("Codex plugin: {name}"), &mut out);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Discover skills using the default config dir (`TESSERA_CONFIG_DIR` /
/// `%APPDATA%`/tessera / `~/.config/tessera`), plus the skills installed by
/// Claude Code, Codex and DeepSeek Harness on this machine (read-only:
/// Tessera-owned skills win on name conflicts).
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
        let dir = std::env::temp_dir().join(format!("tessera_prompt_test_{name}_{}", std::process::id()));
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
            }))
        );
    }

    #[test]
    fn memory_is_rendered_and_capped() {
        let inputs = PromptInputs {
            base: "BASE".into(),
            project_rules: vec![],
            memory: vec![("~/.tessera/MEMORY.md".into(), "global note".into()), ("MEMORY.md".into(), "x".repeat(MAX_MEMORY_PROJECT_CHARS + 100))],
            skills: vec![],
            cwd: None,
            date: None,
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
        let mem_dir = root.join(".tessera");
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

        let skill_dir = sub.join(".tessera/skills/my-skill");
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
        write(&cwd.join(".tessera/skills/shared/SKILL.md"), "---\nname: shared\ndescription: project version\n---\nbody");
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
}
