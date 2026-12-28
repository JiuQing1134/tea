//! Skills catalog: list installed skills (project / global / enabled plugin),
//! search the bundled + installed catalog, install (bundled name, local path,
//! or git URL) and remove global skills.
//!
//! Layout:
//! - project: `<cwd>/.tessera/skills/<name>/SKILL.md`, `<cwd>/.claude/skills/...`
//! - global (installed here): `<config_dir>/skills/<name>/SKILL.md`
//! - plugins (read-only here): `<config_dir>/plugins/<plugin>/skills/<name>/SKILL.md`
//!   (or explicit dirs listed in the plugin manifest; disabled plugins skipped)

use crate::is_valid_name;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    /// `project` | `global` | `plugin`
    pub source: String,
    pub path: Option<String>,
    /// Plugin name, project skills dir label, or config dir for global skills.
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogEntry {
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    /// `builtin` for bundled catalog entries, `installed` for installed
    /// skills that are not part of the bundled catalog, `external` for skills
    /// installed by Claude Code / Codex / DeepSeek Harness on this machine,
    /// `repo` for skills offered by a connected repository.
    pub source: &'static str,
    pub installed: bool,
    /// True when Tessera manages the installed copy (bundled, tunneled via
    /// local path, connected repo) and `remove` may delete it. External skills
    /// owned by other agents are listed read-only with `managed: false`.
    #[serde(default = "default_true")]
    pub managed: bool,
    /// Ecosystem the skill comes from (`claude` | `codex` | `deepseek` | ...).
    #[serde(default)]
    pub ecosystem: String,
    pub origin: Option<String>,
    /// Full `SKILL.md` content for the detail view (when readable).
    pub content: Option<String>,
}

fn default_true() -> bool {
    true
}

struct BundledSkill {
    name: &'static str,
    description: &'static str,
    tags: &'static [&'static str],
    content: &'static str,
}

const BUNDLED_SKILLS: &[BundledSkill] = &[
    BundledSkill {
        name: "commit-message",
        description: "Write a clear conventional commit message from the staged diff",
        tags: &["git", "commit", "workflow"],
        content: r#"---
name: commit-message
description: Write a clear conventional commit message from the staged diff
---

# Writing a commit message

Use this when the user asks for a commit message or before preparing a commit.

1. Inspect what changed: `git status --short` and `git diff --staged --stat` (fall back to `git diff --stat` when nothing is staged). Read the actual diff for non-trivial changes instead of guessing from file names.
2. Subject line: `<type>(<scope>): <imperative summary>`
   - types: `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `build`, `chore`, `ci`
   - imperative mood, lowercase, no trailing period, at most 72 characters; scope is optional (`fix(parser): ...`).
3. Body (only when the "why" is not obvious): one blank line after the subject, wrapped at 72 columns; explain motivation and behaviour changes, not a file-by-file list.
4. Footers: reference issues (`Closes #123`) and breaking changes (`BREAKING CHANGE: ...`) at the end.
5. Rules: one logical change per commit; never claim a change was tested unless a test/build command actually ran; if a change touches tests and implementation together, mention both in the subject (`test:` prefix only when tests are the whole change).
"#,
    },
    BundledSkill {
        name: "code-review-checklist",
        description: "Review a diff or pull request for correctness, security, performance and tests",
        tags: &["review", "quality", "security", "diff"],
        content: r#"---
name: code-review-checklist
description: Review a diff or pull request for correctness, security, performance and tests
---

# Code review checklist

Review the diff first (`git diff`), then read the surrounding code for every changed hunk before judging.

## Correctness
- Edge cases: empty inputs, zero/negative numbers, Unicode, off-by-one, error paths.
- Error handling: no swallowed errors, no `unwrap()`/`panic!` on user input or I/O.
- Concurrency: shared state guarded; locks not held across `.await`/I/O; cancellation respected.
- Backwards compatibility: public API/serialization/config changes called out.

## Security
- Untrusted input validated at boundaries; no shell interpolation of user text (use argv arrays).
- Secrets never logged, committed, or written to files; paths cannot escape the workspace (`..`, absolute paths, symlinks).
- Prompt-injection surfaces (web/MCP/tool output) treated as data; side-effect tools gated.

## Performance
- Avoid accidental O(n^2) scans, repeated I/O, or full-file reads in hot paths; check allocations in loops.
- Large repos/files: stream or cap instead of unbounded memory.

## Tests & verification
- New behaviour has a test; bug fixes include a regression test that fails without the fix.
- Run the relevant test/verify command and report the actual result; list anything not verified as a risk.
- Report findings ordered by severity with `file:line` references and concrete failure scenarios.
"#,
    },
    BundledSkill {
        name: "systematic-debugging",
        description: "Reproduce, isolate and fix a bug from root cause instead of guessing",
        tags: &["debug", "bug", "root-cause"],
        content: r#"---
name: systematic-debugging
description: Reproduce, isolate and fix a bug from root cause instead of guessing
---

# Systematic debugging

1. **Reproduce**: capture the exact failing command, inputs and full error output. If it does not reproduce, list what differs (env, version, cwd, data).
2. **Locate**: find the smallest code path involved (stack trace, logs, `git bisect` / recent diff, grep for the error text). Read the code; do not guess from names.
3. **Hypothesise one cause at a time**: state the hypothesis and the cheapest observation that would falsify it (print, inspect, small test).
4. **Fix the root cause**, not the symptom: avoid catch-and-ignore, blind retry loops, or weakening tests/assertions.
5. **Verify**: rerun the original failing command plus the closest related tests and show the output. If the fix is partial, say what remains.
6. **Record**: summarise root cause -> change -> verification in one short paragraph; leave a regression test when practical.
"#,
    },
    BundledSkill {
        name: "docx-report",
        description: "Build and validate Word/PowerPoint/Excel deliverables with the office tools",
        tags: &["office", "docx", "pptx", "xlsx", "report"],
        content: r#"---
name: docx-report
description: Build and validate Word/PowerPoint/Excel deliverables with the office tools
---

# Building office documents (docx / pptx / xlsx)

Prefer the native `office_*` tools over shelling out; they validate the OOXML structure.

1. **Inspect first**: `office_read` on an existing file to see its headings, paragraphs, tables, slides or sheets before editing.
2. **Create**: `office_create` with `kind` = `docx` | `pptx` | `xlsx` and a path inside the workspace.
   - docx: title + headings + paragraphs + tables; one idea per paragraph.
   - pptx: one message per slide; short bullet lists (at most 6 bullets).
   - xlsx: header row first, then rows; avoid merged cells unless required.
3. **Edit**: `office_edit` to append/replace sections instead of recreating the file; preserve existing styles.
4. **Validate**: always run `office_check` (and `verify` when configured) before claiming the deliverable is ready; report the check result.
5. **Report**: list the output paths and a one-line summary of contents; mention anything that could not be verified visually.
"#,
    },
];

/// Look up a bundled skill's full `SKILL.md` content.
pub(crate) fn bundled_skill_content(name: &str) -> Option<&'static str> {
    BUNDLED_SKILLS.iter().find(|s| s.name == name).map(|s| s.content)
}

fn read_skill_file(path: &Path, fallback_name: &str) -> Option<(String, String)> {
    let content = std::fs::read_to_string(path).ok()?;
    Some(tessera_context::prompt::parse_skill_md(&content, fallback_name))
}

fn list_dir_sorted(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs
}

/// Plugin dirs from `<config_dir>/plugins` with their manifest `name` and
/// enabled flag (missing manifest / state entry = enabled).
fn installed_plugin_dirs(config_dir: &Path) -> Vec<(PathBuf, String, bool)> {
    let plugins_root = config_dir.join("plugins");
    let state: std::collections::BTreeMap<String, bool> =
        std::fs::read_to_string(plugins_root.join("state.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let mut out = Vec::new();
    for dir in list_dir_sorted(&plugins_root) {
        let Some(dir_name) = dir.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if dir_name.starts_with('.') {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(dir.join("plugin.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let name = v.get("name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).unwrap_or(&dir_name).to_string();
        let enabled = state.get(&name).copied().unwrap_or(true);
        out.push((dir, name, enabled));
    }
    out
}

/// Skill directories contributed by one plugin: explicit manifest `skills`
/// dirs, or `skills/*` when the manifest does not list any.
pub(crate) fn plugin_skill_dirs(plugin_dir: &Path, manifest_skills: &[String]) -> Vec<PathBuf> {
    if !manifest_skills.is_empty() {
        manifest_skills
            .iter()
            .filter_map(|rel| {
                let rel_path = Path::new(rel);
                let safe = !rel_path.is_absolute() && rel_path.components().all(|c| matches!(c, std::path::Component::Normal(_)));
                if !safe {
                    return None;
                }
                let dir = plugin_dir.join(rel_path);
                if dir.join("SKILL.md").is_file() {
                    Some(dir)
                } else {
                    None
                }
            })
            .collect()
    } else {
        list_dir_sorted(&plugin_dir.join("skills")).into_iter().filter(|d| d.join("SKILL.md").is_file()).collect()
    }
}

/// All installed skills visible from `cwd`: project first, then global
/// (config dir), then enabled plugin skills. Sorted by name; precedence on
/// duplicate names is project > global > plugin.
pub fn list_installed(cwd: &Path, config_dir: &Path) -> Vec<SkillInfo> {
    let mut out: Vec<SkillInfo> = Vec::new();
    let mut push = |info: SkillInfo| {
        if !out.iter().any(|s| s.name == info.name) {
            out.push(info);
        }
    };
    for (root, origin) in [
        (cwd.join(".tessera/skills"), ".tessera/skills"),
        (cwd.join(".claude/skills"), ".claude/skills"),
        (cwd.join(".agents/skills"), ".agents/skills"),
        (cwd.join(".dsh/skills"), ".dsh/skills"),
    ] {
        for dir in list_dir_sorted(&root) {
            let skill_file = dir.join("SKILL.md");
            let fallback = dir.file_name().and_then(|s| s.to_str()).unwrap_or("skill");
            if let Some((name, description)) = read_skill_file(&skill_file, fallback) {
                push(SkillInfo { name, description, source: "project".into(), path: Some(skill_file.display().to_string()), origin: Some(origin.to_string()) });
            }
        }
    }
    for dir in list_dir_sorted(&config_dir.join("skills")) {
        if dir.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false) {
            continue;
        }
        let skill_file = dir.join("SKILL.md");
        let fallback = dir.file_name().and_then(|s| s.to_str()).unwrap_or("skill");
        if let Some((name, description)) = read_skill_file(&skill_file, fallback) {
            push(SkillInfo {
                name,
                description,
                source: "global".into(),
                path: Some(skill_file.display().to_string()),
                origin: Some(config_dir.display().to_string()),
            });
        }
    }
    for (plugin_dir, plugin_name, enabled) in installed_plugin_dirs(config_dir) {
        if !enabled {
            continue;
        }
        let manifest_skills: Vec<String> = std::fs::read_to_string(plugin_dir.join("plugin.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.get("skills").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()))
            .unwrap_or_default();
        for dir in plugin_skill_dirs(&plugin_dir, &manifest_skills) {
            let skill_file = dir.join("SKILL.md");
            let fallback = dir.file_name().and_then(|s| s.to_str()).unwrap_or("skill");
            if let Some((name, description)) = read_skill_file(&skill_file, fallback) {
                push(SkillInfo { name, description, source: "plugin".into(), path: Some(skill_file.display().to_string()), origin: Some(plugin_name.clone()) });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Search the builtin + installed skill catalog. Matching is a case-insensitive
/// AND over whitespace-separated tokens against name, description and tags.
/// With an empty query installed skills come first, then the rest of the
/// bundled catalog (each group sorted by name).
pub fn search(cwd: &Path, config_dir: &Path, query: &str) -> Vec<CatalogEntry> {
    search_all(cwd, config_dir, query, None)
}

/// Like [`search`], additionally listing the skills installed by Claude Code,
/// Codex and DeepSeek Harness under `home` (read-only, `source: "external"`)
/// and the skills offered by connected repositories under `config_dir`
/// (`source: "repo"`). Pass `home = None` to skip the other agents' stores.
pub fn search_all(cwd: &Path, config_dir: &Path, query: &str, home: Option<&Path>) -> Vec<CatalogEntry> {
    let installed = list_installed(cwd, config_dir);
    let tokens: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
    let mut entries: Vec<(i64, CatalogEntry)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for b in BUNDLED_SKILLS {
        seen.push(b.name.to_string());
        let inst = installed.iter().find(|s| s.name == b.name);
        let hay = format!("{} {} {}", b.name, b.description, b.tags.join(" ")).to_lowercase();
        if !tokens.iter().all(|t| hay.contains(t)) {
            continue;
        }
        let score = score_skill(&tokens, b.name, b.description, &b.tags.join(" "));
        entries.push((
            score,
            CatalogEntry {
                name: b.name.to_string(),
                description: b.description.to_string(),
                tags: b.tags.iter().map(|t| t.to_string()).collect(),
                source: "builtin",
                installed: inst.is_some(),
                managed: true,
                ecosystem: String::new(),
                origin: inst.map(|s| format!("{} ({})", s.source, s.origin.clone().unwrap_or_default())),
                content: Some(b.content.to_string()),
            },
        ));
    }
    // Locally installed skills that are not part of the bundled catalog.
    for s in &installed {
        if seen.iter().any(|n| n == &s.name) {
            continue;
        }
        let hay = format!("{} {}", s.name, s.description).to_lowercase();
        if !tokens.iter().all(|t| hay.contains(t)) {
            continue;
        }
        seen.push(s.name.clone());
        let score = score_skill(&tokens, &s.name, &s.description, "");
        let content = s.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).map(|c| c.chars().take(32_000).collect());
        entries.push((
            score,
            CatalogEntry {
                name: s.name.clone(),
                description: s.description.clone(),
                tags: Vec::new(),
                source: "installed",
                installed: true,
                managed: true,
                ecosystem: String::new(),
                origin: Some(format!("{} ({})", s.source, s.origin.clone().unwrap_or_default())),
                content,
            },
        ));
    }
    // Skills installed by Claude Code / Codex / DeepSeek Harness on this machine.
    if let Some(home) = home {
        for ext in tessera_context::prompt::discover_external_skills(cwd, home) {
            if seen.iter().any(|n| n == &ext.name) {
                continue;
            }
            let hay = format!("{} {} {}", ext.name, ext.description, ext.ecosystem).to_lowercase();
            if !tokens.iter().all(|t| hay.contains(t)) {
                continue;
            }
            seen.push(ext.name.clone());
            let score = score_skill(&tokens, &ext.name, &ext.description, ext.ecosystem);
            let content = std::fs::read_to_string(&ext.path).ok().map(|c| c.chars().take(32_000).collect());
            entries.push((
                score,
                CatalogEntry {
                    name: ext.name,
                    description: ext.description,
                    tags: vec![ext.ecosystem.to_string()],
                    source: "external",
                    installed: true,
                    managed: false,
                    ecosystem: ext.ecosystem.to_string(),
                    origin: Some(format!("{} · {}", ext.ecosystem, ext.origin)),
                    content,
                },
            ));
        }
    }
    // Skills offered by connected repositories.
    for sk in crate::sources::catalog(config_dir).skills {
        if seen.iter().any(|n| n == &sk.name) {
            continue;
        }
        let hay = format!("{} {} {} {}", sk.name, sk.description, sk.ecosystem, sk.source_name).to_lowercase();
        if !tokens.iter().all(|t| hay.contains(t)) {
            continue;
        }
        seen.push(sk.name.clone());
        let score = score_skill(&tokens, &sk.name, &sk.description, &sk.ecosystem);
        let content = std::fs::read_to_string(Path::new(&sk.dir).join("SKILL.md")).ok().map(|c| c.chars().take(32_000).collect());
        let tags: Vec<String> = sk.plugin.clone().into_iter().collect();
        entries.push((
            score,
            CatalogEntry {
                name: sk.name,
                description: sk.description,
                tags,
                source: "repo",
                installed: sk.installed,
                managed: true,
                ecosystem: sk.ecosystem.clone(),
                origin: Some(format!("{} · {}", sk.ecosystem, sk.source_name)),
                content,
            },
        ));
    }
    if tokens.is_empty() {
        entries.sort_by(|a, b| b.1.installed.cmp(&a.1.installed).then_with(|| a.1.name.cmp(&b.1.name)));
    } else {
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    }
    entries.into_iter().map(|(_, e)| e).collect()
}

fn score_skill(tokens: &[String], name: &str, description: &str, tags: &str) -> i64 {
    if tokens.is_empty() {
        return 0;
    }
    let name = name.to_lowercase();
    let desc = description.to_lowercase();
    let tags = tags.to_lowercase();
    let mut score = 0;
    for t in tokens {
        if name == *t {
            score += 200;
        } else if name.contains(t.as_str()) {
            score += 120;
        }
        if desc.contains(t.as_str()) {
            score += 30;
        }
        if tags.contains(t.as_str()) {
            score += 40;
        }
    }
    score
}

fn skill_info_for(config_dir: &Path, name: &str, description: &str, path: &Path) -> SkillInfo {
    SkillInfo {
        name: name.to_string(),
        description: description.to_string(),
        source: "global".into(),
        path: Some(path.display().to_string()),
        origin: Some(config_dir.display().to_string()),
    }
}

/// Install a skill from exactly one source:
/// - `name`: a bundled catalog skill;
/// - `path`: a local directory containing `SKILL.md`, or a `SKILL.md` file;
/// - `url`: an `https://` or `git@` git repository (`git clone --depth 1`).
///
/// Global installed skills live in `<config_dir>/skills/<name>/SKILL.md` and
/// never overwrite project skills.
pub fn install(_cwd: &Path, config_dir: &Path, name: Option<&str>, path: Option<&str>, url: Option<&str>) -> Result<SkillInfo, String> {
    let name = name.map(str::trim).filter(|s| !s.is_empty());
    let path = path.map(str::trim).filter(|s| !s.is_empty());
    let url = url.map(str::trim).filter(|s| !s.is_empty());
    let sources = [name.is_some(), path.is_some(), url.is_some()].iter().filter(|b| **b).count();
    if sources != 1 {
        return Err("provide exactly one of `name`, `path` or `url`".into());
    }
    let skills_root = config_dir.join("skills");
    if let Some(name) = name {
        if !is_valid_name(name) {
            return Err(format!("invalid skill name `{name}` (use [a-z0-9][a-z0-9_-]*)"));
        }
        let Some(bundled) = BUNDLED_SKILLS.iter().find(|s| s.name == name) else {
            // Not a bundled skill: try the connected repositories (Claude Code / Codex /
            // DeepSeek skill repos etc.).
            return crate::sources::install_source_skill(config_dir, name).map_err(|_| {
                format!(
                    "no bundled skill named `{name}` (available: {}) and no connected repository provides it",
                    BUNDLED_SKILLS.iter().map(|s| s.name).collect::<Vec<_>>().join(", ")
                )
            });
        };
        let dir = skills_root.join(name);
        let file = dir.join("SKILL.md");
        crate::write_atomic(&file, bundled.content.as_bytes())?;
        return Ok(skill_info_for(config_dir, bundled.name, bundled.description, &file));
    }
    if let Some(path) = path {
        let p = PathBuf::from(path);
        let (file, src_dir) = if p.is_dir() { (p.join("SKILL.md"), Some(p.clone())) } else { (p.clone(), None) };
        if !file.is_file() {
            return Err(format!("no SKILL.md found at {}", file.display()));
        }
        let content = std::fs::read_to_string(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
        let fallback = file
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|n| n.to_str())
            .filter(|n| *n != "SKILL.md")
            .or_else(|| file.file_stem().and_then(|n| n.to_str()))
            .unwrap_or("skill");
        let (skill_name, description) = tessera_context::prompt::parse_skill_md(&content, fallback);
        if !is_valid_name(&skill_name) {
            return Err(format!("invalid skill name `{skill_name}` in {}", file.display()));
        }
        let dest = skills_root.join(&skill_name);
        if let Some(dir) = src_dir {
            // Copy the whole skill directory (references/scripts/assets companions included).
            let staging = skills_root.join(format!(
                ".tmp-skill-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
            ));
            let res = crate::sources::copy_skill_dir(&dir, &staging, false);
            if let Err(e) = res {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(e);
            }
            if dest.exists() {
                let _ = std::fs::remove_dir_all(&dest);
            }
            if let Err(e) = std::fs::rename(&staging, &dest) {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(format!("install to {}: {e}", dest.display()));
            }
        } else {
            crate::write_atomic(&dest.join("SKILL.md"), content.as_bytes())?;
        }
        let target = dest.join("SKILL.md");
        return Ok(skill_info_for(config_dir, &skill_name, &description, &target));
    }
    // url
    let url = url.unwrap();
    if !(url.starts_with("https://") || url.starts_with("git@")) {
        return Err("url must start with https:// or git@".into());
    }
    let tmp = skills_root.join(format!(
        ".tmp-clone-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let clone_res = crate::sources::fetch_repo(url, &tmp);
    let result = (|| -> Result<SkillInfo, String> {
        clone_res?;
        let (skill_file, dir_fallback) = find_skill_md(&tmp).ok_or_else(|| "repository does not contain a SKILL.md (root or one level deep)".to_string())?;
        let content = std::fs::read_to_string(&skill_file).map_err(|e| format!("read SKILL.md: {e}"))?;
        let (skill_name, description) = tessera_context::prompt::parse_skill_md(&content, &dir_fallback);
        if !is_valid_name(&skill_name) {
            return Err(format!("invalid skill name `{skill_name}` in repository SKILL.md"));
        }
        let src_dir = skill_file.parent().unwrap_or(&tmp);
        // A SKILL.md at the repository root: copy only SKILL.md + companion markdown/dirs.
        let root_skill = src_dir == tmp.as_path();
        let staging = skills_root.join(format!(
            ".tmp-skill-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        if let Err(e) = crate::sources::copy_skill_dir(src_dir, &staging, root_skill) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
        let dest = skills_root.join(&skill_name);
        if dest.exists() {
            let _ = std::fs::remove_dir_all(&dest);
        }
        if let Err(e) = std::fs::rename(&staging, &dest) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!("install to {}: {e}", dest.display()));
        }
        let target = dest.join("SKILL.md");
        Ok(skill_info_for(config_dir, &skill_name, &description, &target))
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

/// Remove a globally installed skill (`<config_dir>/skills/<name>`). Project
/// skills are never touched (clear error when only a project skill exists).
pub fn remove(cwd: &Path, config_dir: &Path, name: &str) -> Result<bool, String> {
    let name = name.trim();
    if !is_valid_name(name) {
        return Err(format!("invalid skill name `{name}`"));
    }
    let dir = config_dir.join("skills").join(name);
    if !dir.is_dir() {
        let project_only = list_installed(cwd, config_dir).iter().any(|s| s.name == name && s.source != "global");
        if project_only {
            return Err("project skill cannot be removed here".into());
        }
        return Err(format!("skill `{name}` is not installed"));
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
    Ok(true)
}

/// Run `git clone --depth 1 -- <url> <dest>` and return a readable error.
pub(crate) fn run_git_clone(url: &str, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let out = std::process::Command::new("git")
        .args(["clone", "--depth", "1", "--quiet", "--", url])
        .arg(dest)
        .output()
        .map_err(|e| format!("failed to run git (is git installed?): {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg: String = stderr.trim().chars().take(500).collect();
        return Err(format!("git clone failed: {msg}"));
    }
    Ok(())
}

/// Find `SKILL.md` at the repo root or one directory level deep.
pub(crate) fn find_skill_md(root: &Path) -> Option<(PathBuf, String)> {
    let direct = root.join("SKILL.md");
    if direct.is_file() {
        let fallback = root.file_name().and_then(|n| n.to_str()).unwrap_or("skill").to_string();
        return Some((direct, fallback));
    }
    for dir in list_dir_sorted(root) {
        if dir.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false) {
            continue;
        }
        let file = dir.join("SKILL.md");
        if file.is_file() {
            let fallback = dir.file_name().and_then(|n| n.to_str()).unwrap_or("skill").to_string();
            return Some((file, fallback));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tessera_workspace_skills_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bundled_catalog_search_and_install_remove() {
        let root = tmp("catalog");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();

        // Empty query returns the bundled catalog (all not installed).
        let all = search(&cwd, &cfg, "");
        let names: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"commit-message"));
        assert!(names.contains(&"systematic-debugging"));
        assert!(names.contains(&"docx-report"));
        assert!(all.iter().all(|e| !e.installed && e.source == "builtin"));
        assert!(all.iter().all(|e| e.content.as_deref().unwrap_or("").contains("SKILL.md") || e.content.is_some()));

        // Token search over name/description/tags.
        let hits = search(&cwd, &cfg, "debug bug");
        assert_eq!(hits[0].name, "systematic-debugging");
        let hits = search(&cwd, &cfg, "office");
        assert!(hits.iter().any(|e| e.name == "docx-report"));
        assert!(search(&cwd, &cfg, "nonexistent-xyz").is_empty());

        // Install by bundled name.
        let info = install(&cwd, &cfg, Some("commit-message"), None, None).unwrap();
        assert_eq!(info.name, "commit-message");
        assert_eq!(info.source, "global");
        assert!(Path::new(info.path.as_ref().unwrap()).is_file());
        assert!(cfg.join("skills/commit-message/SKILL.md").is_file());

        // Search now marks it installed and puts installed first for "".
        let all = search(&cwd, &cfg, "");
        assert_eq!(all[0].name, "commit-message");
        assert!(all[0].installed);
        assert!(all[0].content.as_deref().unwrap().contains("name: commit-message"));
        let list = list_installed(&cwd, &cfg);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].source, "global");
        assert_eq!(list[0].description, "Write a clear conventional commit message from the staged diff");

        // Validation errors.
        assert!(install(&cwd, &cfg, Some("no-such-skill"), None, None).is_err());
        assert!(install(&cwd, &cfg, Some("Bad Name!"), None, None).is_err());
        assert!(install(&cwd, &cfg, None, None, None).is_err());
        assert!(install(&cwd, &cfg, Some("commit-message"), Some("/x"), None).is_err());
        assert!(install(&cwd, &cfg, None, None, Some("http://insecure.example/x")).is_err());

        // Remove.
        assert!(remove(&cwd, &cfg, "commit-message").unwrap());
        assert!(list_installed(&cwd, &cfg).is_empty());
        assert!(remove(&cwd, &cfg, "commit-message").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_from_local_path_and_project_skill_protection() {
        let root = tmp("path");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        let src = root.join("my-skill-dir");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("SKILL.md"), "---\nname: local-skill\ndescription: installed from a folder\n---\n# body\n").unwrap();
        let info = install(&cwd, &cfg, None, Some(src.to_str().unwrap()), None).unwrap();
        assert_eq!(info.name, "local-skill");
        assert_eq!(info.description, "installed from a folder");
        assert!(cfg.join("skills/local-skill/SKILL.md").is_file());

        // Search non-bundled installed skill.
        let hits = search(&cwd, &cfg, "local-skill");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "installed");
        assert!(hits[0].installed);
        assert!(hits[0].content.as_deref().unwrap().contains("# body"));

        // Direct SKILL.md file path.
        let single = root.join("other").join("SKILL.md");
        std::fs::create_dir_all(single.parent().unwrap()).unwrap();
        std::fs::write(&single, "---\nname: single-skill\ndescription: single file\n---\n").unwrap();
        let info = install(&cwd, &cfg, None, Some(single.to_str().unwrap()), None).unwrap();
        assert_eq!(info.name, "single-skill");

        // Project skill cannot be removed via global remove.
        std::fs::create_dir_all(cwd.join(".tessera/skills/proj")).unwrap();
        std::fs::write(cwd.join(".tessera/skills/proj/SKILL.md"), "---\nname: proj-skill\ndescription: project skill\n---\n").unwrap();
        let err = remove(&cwd, &cfg, "proj-skill").unwrap_err();
        assert!(err.contains("project skill cannot be removed here"), "{err}");
        let list = list_installed(&cwd, &cfg);
        assert!(list.iter().any(|s| s.name == "proj-skill" && s.source == "project"));
        assert!(list.iter().any(|s| s.name == "local-skill" && s.source == "global"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn search_all_lists_external_agent_skills_and_connected_repo_skills() {
        let root = tmp("search_all");
        let cfg = root.join("cfg");
        let cwd = root.join("ws");
        let home = root.join("home");
        std::fs::create_dir_all(&cwd).unwrap();
        // External skill installed by Claude Code.
        let ext = home.join(".claude/skills/claude-only");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(ext.join("SKILL.md"), "---\nname: claude-only\ndescription: from claude code\n---\n# body\n").unwrap();
        // External skill from DeepSeek Harness.
        let dsh = home.join(".dsh/skills/dsh-only");
        std::fs::create_dir_all(&dsh).unwrap();
        std::fs::write(dsh.join("SKILL.md"), "---\nname: dsh-only\ndescription: from deepseek harness\n---\n").unwrap();
        // Connected local repo with a skill.
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("skills/repo-skill")).unwrap();
        std::fs::write(repo.join("skills/repo-skill/SKILL.md"), "---\nname: repo-skill\ndescription: from connected repo\n---\n").unwrap();
        crate::sources::add_source(&cfg, repo.to_str().unwrap(), None).unwrap();

        // Without home: only bundled + repo skills; external skills are absent.
        let plain = search(&cwd, &cfg, "");
        assert!(!plain.iter().any(|e| e.name == "claude-only" || e.name == "dsh-only"));
        let repo_entry = plain.iter().find(|e| e.name == "repo-skill").expect("repo skill listed");
        assert_eq!(repo_entry.source, "repo");
        assert_eq!(repo_entry.ecosystem, "generic");
        assert!(!repo_entry.installed);
        assert!(repo_entry.managed);

        let all = search_all(&cwd, &cfg, "", Some(&home));
        let claude = all.iter().find(|e| e.name == "claude-only").unwrap();
        assert_eq!(claude.source, "external");
        assert!(claude.installed && !claude.managed);
        assert_eq!(claude.ecosystem, "claude");
        assert!(claude.origin.as_deref().unwrap().contains("claude"));
        let dsh = all.iter().find(|e| e.name == "dsh-only").unwrap();
        assert_eq!(dsh.ecosystem, "deepseek");
        // Query filtering matches ecosystem / description too.
        let hits = search_all(&cwd, &cfg, "deepseek", Some(&home));
        assert!(hits.iter().any(|e| e.name == "dsh-only"));
        // Installing a repo skill by name works through the regular install path.
        let info = install(&cwd, &cfg, Some("repo-skill"), None, None).unwrap();
        assert_eq!(info.name, "repo-skill");
        assert!(cfg.join("skills/repo-skill/SKILL.md").is_file());
        let again = search_all(&cwd, &cfg, "", Some(&home));
        assert!(again.iter().find(|e| e.name == "repo-skill").unwrap().installed);
        // Removing the Tessera copy does not touch external stores.
        assert!(remove(&cwd, &cfg, "repo-skill").unwrap());
        assert!(ext.join("SKILL.md").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }
}
