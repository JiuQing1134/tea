//! Connected skill / plugin repositories ("sources").
//!
//! Tea can connect to the skill and plugin ecosystems of Claude Code
//! (`.claude-plugin/marketplace.json`, `.claude-plugin/plugin.json`), Codex
//! (`.agents/plugins/marketplace.json`, `.codex-plugin/plugin.json`) and
//! DeepSeek Harness (`.dsh/skills`, `.agents/skills`), plus any repository that
//! ships `SKILL.md` files.
//!
//! Connections are **scoped**: every record belongs either to the `skills`
//! scope (connected from the Skills view) or to the `plugins` scope (connected
//! from the Plugins view). A skills-scoped repository only contributes to the
//! Skills catalog; a plugins-scoped repository only contributes to the Plugins
//! catalog. The same URL may be connected once in each scope as two independent
//! records.
//!
//! A connected source is either a local directory (scanned in place) or a
//! remote GitHub repository (connected by URL only: nothing is cloned or
//! downloaded at connect time). Remote repositories are browsed lazily through
//! the GitHub REST API: only a small metadata catalog (tree + parsed skill /
//! plugin metadata, cached under `<config_dir>/sources-meta/`) is kept. When a
//! skill or plugin is installed, only the selected entry's files are downloaded
//! (via `raw.githubusercontent.com`) into Tea's store:
//! - installing a skill writes `<config_dir>/skills/<name>/` (usable right away
//!   by the `skill` tool);
//! - installing a plugin converts it into Tea's native plugin layout
//!   `<config_dir>/plugins/<name>/` (normalized `plugin.json`, skills copied,
//!   Claude/Codex `commands/*.md` and `agents/*.md` turned into skills, hooks
//!   mapped to `pre_tool` / `post_tool` / `turn_end`, MCP servers mapped to
//!   Tea MCP entries). Converted plugins start disabled, like every other
//!   third-party plugin, and are enabled explicitly after review.
//!
//! Uninstalled entries stay remote and take no local disk space beyond the
//! small metadata cache. No git subprocess is spawned for repository
//! connections, browsing, refresh or installation.

use crate::plugins::{PluginHook, PluginInfo};
use crate::skills::{run_git_clone, SkillInfo};
use crate::text_file::{decode, read_text};
use crate::{is_valid_name, normalize_rel_path, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_COPY_FILES: usize = 800;
const MAX_COPY_BYTES: u64 = 40 * 1024 * 1024;
const MAX_SCAN_DIRS: usize = 20_000;
const MAX_SCAN_DEPTH: usize = 6;
const MAX_SKILL_FILES: usize = 200;
const MAX_SKILL_BYTES: u64 = 10 * 1024 * 1024;

/// Canonical scope of a repository connected from the Skills view.
pub const SCOPE_SKILLS: &str = "skills";
/// Canonical scope of a repository connected from the Plugins view.
pub const SCOPE_PLUGINS: &str = "plugins";
/// Valid repository scopes.
pub const SCOPES: &[&str] = &[SCOPE_SKILLS, SCOPE_PLUGINS];

/// Normalize a user-supplied scope (`skills`/`plugins`, singular accepted) to
/// its canonical value. Returns `None` for anything else.
pub fn normalize_scope(scope: &str) -> Option<&'static str> {
    match scope.trim().to_ascii_lowercase().as_str() {
        "skills" | "skill" => Some(SCOPE_SKILLS),
        "plugins" | "plugin" => Some(SCOPE_PLUGINS),
        _ => None,
    }
}

/// Legacy records written before scopes existed have an empty `scope`.
/// Migration rule: `kind == "skills"` → `skills`; every other kind
/// (`claude-marketplace`, `codex-marketplace`, `plugin`, `dsh-plugin`,
/// `unknown`) → `plugins`. This keeps the old `codex-skills` record (kind
/// `skills`) in the Skills scope.
fn legacy_scope_for_kind(kind: &str) -> &'static str {
    if kind.trim().eq_ignore_ascii_case("skills") {
        SCOPE_SKILLS
    } else {
        SCOPE_PLUGINS
    }
}

/// Build a `git` command that never flashes a console window on Windows and
/// never waits for stdin input. Used by the remaining direct-URL install
/// fallback (`run_git_clone`); connected repositories never spawn git.
#[allow(unused_mut)]
pub(crate) fn git_command() -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.stdin(std::process::Stdio::null());
    cmd
}

/// Normalize a loaded record: canonical scope, inferring legacy records.
fn normalize_record(mut rec: SourceRecord) -> SourceRecord {
    rec.scope = match normalize_scope(&rec.scope) {
        Some(s) => s.to_string(),
        None => legacy_scope_for_kind(&rec.kind).to_string(),
    };
    rec
}

/// Counts stored on a record only describe what its scope contributes:
/// a skills-scoped source reports its skills, a plugins-scoped source its
/// plugins.
fn scoped_counts(scope: &str, skills: usize, plugins: usize) -> (usize, usize) {
    if scope == SCOPE_SKILLS {
        (skills, 0)
    } else {
        (0, plugins)
    }
}

/// Serializes registry mutations (`add_sources` / `remove_source` / `refresh_source`) so
/// concurrent batch workers never lose a `sources_config.json` update.
static REGISTRY_LOCK: Mutex<()> = Mutex::new(());
/// Remote repositories fetched at once during a batch connect.
const MAX_PARALLEL_FETCH: usize = 4;
/// GitHub repositories above this packed size skip the full tarball and use the sparse
/// skill-directory download instead.
const BIG_REPO_KB: u64 = 150_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceRecord {
    pub id: String,
    pub name: String,
    /// Git URL or local directory path given when connecting.
    #[serde(default)]
    pub url: String,
    /// Directory holding the repository for local-folder sources; empty for
    /// remote (URL-only) sources, which keep no clone on disk.
    #[serde(default)]
    pub path: String,
    /// `claude-marketplace` | `codex-marketplace` | `plugin` | `skills` | `dsh-plugin` | `github` | `unknown`
    #[serde(default)]
    pub kind: String,
    /// `claude` | `codex` | `deepseek` | `generic`
    #[serde(default)]
    pub ecosystem: String,
    /// Repository scope: `skills` or `plugins`. Legacy records without a scope
    /// are normalized on load (see module docs / `legacy_scope_for_kind`).
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub added_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    /// Skills contributed to the Skills catalog (0 for plugins-scope records).
    #[serde(default)]
    pub skills: usize,
    /// Plugins contributed to the Plugins catalog (0 for skills-scope records).
    #[serde(default)]
    pub plugins: usize,
    /// True for remote (URL-only) sources; false for local directories.
    #[serde(default)]
    pub remote: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PresetInfo {
    pub id: String,
    pub name: String,
    pub url: String,
    pub ecosystem: String,
    pub description: String,
    /// `skills` or `plugins`: the scope this preset connects into.
    #[serde(default)]
    pub scope: String,
    pub connected: bool,
}

/// One-click repositories of the three agent ecosystems:
/// `(id, name, url, ecosystem, description, scope, kind)`.
pub const PRESETS: &[(&str, &str, &str, &str, &str, &str, &str)] = &[
    (
        "claude-plugins-official",
        "Claude Code plugins",
        "https://github.com/anthropics/claude-plugins-official",
        "claude",
        "Anthropic's official Claude Code plugin marketplace (commands, agents, skills, hooks, MCP)",
        SCOPE_PLUGINS,
        "claude-marketplace",
    ),
    (
        "codex-plugins",
        "Codex plugins",
        "https://github.com/openai/plugins",
        "codex",
        "OpenAI's official Codex plugin marketplace (skills, MCP servers, apps)",
        SCOPE_PLUGINS,
        "codex-marketplace",
    ),
    (
        "claude-skills",
        "Claude Code skills",
        "https://github.com/anthropics/skills",
        "claude",
        "Anthropic's official Agent Skills collection (documents, design, MCP, web)",
        SCOPE_SKILLS,
        "skills",
    ),
    (
        "codex-skills",
        "Codex skills",
        "https://github.com/openai/skills",
        "codex",
        "OpenAI's Codex skills repository (skills/.curated, .agents/skills layout)",
        SCOPE_SKILLS,
        "skills",
    ),
    (
        "deepseek-harness",
        "DeepSeek Harness skills",
        "https://github.com/deepseek-ai/deepseek-harness",
        "deepseek",
        "DeepSeek Harness repository (.agents/skills, .dsh/skills)",
        SCOPE_SKILLS,
        "skills",
    ),
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceSkill {
    pub name: String,
    pub description: String,
    /// Unique key inside the source catalog (`<source_id>::<rel_dir>`).
    pub entry_id: String,
    pub source_id: String,
    pub source_name: String,
    pub ecosystem: String,
    /// Directory containing `SKILL.md`.
    pub dir: String,
    /// Relative directory inside the source (forward slashes; "." for the root).
    pub rel_dir: String,
    /// Plugin that ships this skill, when it came from a marketplace entry.
    #[serde(default)]
    pub plugin: Option<String>,
    /// True when the skill lives at the source repository root (copy only SKILL.md + companion dirs).
    #[serde(default)]
    pub root_skill: bool,
    /// Repository URL when the skill lives in a remote repository (None for
    /// local-folder sources). The skill's files are downloaded on demand when
    /// installed; nothing is cached on disk.
    #[serde(default)]
    pub remote_url: Option<String>,
    /// Directory of the skill inside `remote_url` (forward slashes; empty =
    /// repository root).
    #[serde(default)]
    pub remote_dir: Option<String>,
    /// Already installed into Tea's global `<config_dir>/skills/<name>/`.
    #[serde(default)]
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourcePlugin {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub entry_id: String,
    pub source_id: String,
    pub source_name: String,
    pub ecosystem: String,
    /// Local plugin root directory (may be empty for remote-only marketplace entries).
    pub dir: String,
    /// Explicit skill dirs relative to `dir` declared by the marketplace entry.
    #[serde(default)]
    pub extra_skills: Vec<String>,
    /// Marketplace plugin whose files live in another git repository.
    #[serde(default)]
    pub remote_url: Option<String>,
    #[serde(default)]
    pub remote_path: Option<String>,
    /// True when the plugin root is the whole repository (only the listed skills are copied).
    #[serde(default)]
    pub scoped_to_repo_root: bool,
    pub skills: usize,
    pub hooks: usize,
    pub mcp: usize,
    #[serde(default)]
    pub installed: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SourceCatalog {
    pub skills: Vec<SourceSkill>,
    pub plugins: Vec<SourcePlugin>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

fn sources_root(config_dir: &Path) -> PathBuf {
    config_dir.join("sources")
}

/// Directory holding the small metadata caches of remote repositories.
fn remote_meta_root(config_dir: &Path) -> PathBuf {
    config_dir.join("sources-meta")
}

fn remote_meta_path(config_dir: &Path, scope: &str, id: &str) -> PathBuf {
    remote_meta_root(config_dir).join(scope).join(format!("{id}.json"))
}

/// Canonical sources registry file name (`<config dir>/sources_config.json`).
const SOURCES_CONFIG_FILE: &str = "sources_config.json";
/// Legacy sources registry file name (`<config dir>/sources.json`).
const LEGACY_SOURCES_CONFIG_FILE: &str = "sources.json";

fn registry_path(config_dir: &Path) -> PathBuf {
    config_dir.join(SOURCES_CONFIG_FILE)
}

fn legacy_registry_path(config_dir: &Path) -> PathBuf {
    config_dir.join(LEGACY_SOURCES_CONFIG_FILE)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// All connected sources (registry order), with scopes normalized and legacy
/// records migrated in memory (persisted on the next registry write).
/// Remote records overlay the counts from their small metadata cache when
/// available, so lists reflect the last browse / refresh.
///
/// Reads `<config dir>/sources_config.json`; when that file is missing the
/// legacy `<config dir>/sources.json` is read and copied to the new name (best
/// effort, legacy kept). If both exist the new file wins.
pub fn list_sources(config_dir: &Path) -> Vec<SourceRecord> {
    let path = registry_path(config_dir);
    let legacy = legacy_registry_path(config_dir);
    let (read_path, from_legacy) = if path.is_file() {
        (path.clone(), false)
    } else if legacy.is_file() {
        (legacy.clone(), true)
    } else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(&read_path) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let parsed: Vec<SourceRecord> = v.get("sources").cloned().and_then(|s| serde_json::from_value(s).ok()).unwrap_or_default();
    if from_legacy {
        // Best-effort copy of the valid legacy registry to the new file name;
        // the legacy file is kept untouched.
        let _ = tea_config::migrate_config_file(config_dir, SOURCES_CONFIG_FILE, LEGACY_SOURCES_CONFIG_FILE);
    }
    let mut out: Vec<SourceRecord> = parsed.into_iter().map(normalize_record).collect();
    for rec in &mut out {
        if rec.remote {
            if let Some(cache) = read_remote_disk_cache(config_dir, rec) {
                let (skills, plugins) = scoped_counts(&rec.scope, cache.skills.len(), cache.plugins.len());
                rec.skills = skills;
                rec.plugins = plugins;
            }
        }
    }
    out
}

/// Connected sources of one scope (`skills` or `plugins`), registry order.
/// Legacy records without a stored scope are included per the migration rule.
pub fn list_sources_scoped(config_dir: &Path, scope: &str) -> Vec<SourceRecord> {
    let Some(scope) = normalize_scope(scope) else {
        return Vec::new();
    };
    list_sources(config_dir).into_iter().filter(|s| s.scope == scope).collect()
}

fn save_sources(config_dir: &Path, sources: &[SourceRecord]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(&json!({ "sources": sources })).map_err(|e| format!("serialize sources: {e}"))?;
    write_atomic(&registry_path(config_dir), json.as_bytes())
}

fn build_presets(config_dir: &Path, scope_filter: Option<&'static str>) -> Vec<PresetInfo> {
    let existing = list_sources(config_dir);
    PRESETS
        .iter()
        .filter(|p| scope_filter.map(|s| p.5 == s).unwrap_or(true))
        .map(|(id, name, url, ecosystem, description, scope, _kind)| PresetInfo {
            id: id.to_string(),
            name: name.to_string(),
            url: url.to_string(),
            ecosystem: ecosystem.to_string(),
            description: description.to_string(),
            scope: scope.to_string(),
            connected: existing.iter().any(|s| s.scope == *scope && same_repo(&s.url, url)),
        })
        .collect()
}

/// Presets with their connected state (matched by URL inside the preset's scope).
pub fn presets(config_dir: &Path) -> Vec<PresetInfo> {
    build_presets(config_dir, None)
}

/// Presets of one scope (`skills` or `plugins`) with connected state that only
/// considers records in that same scope.
pub fn presets_scoped(config_dir: &Path, scope: &str) -> Vec<PresetInfo> {
    match normalize_scope(scope) {
        Some(s) => build_presets(config_dir, Some(s)),
        None => Vec::new(),
    }
}

fn strip_repo_url(url: &str) -> String {
    let mut s = url.trim().to_ascii_lowercase();
    for prefix in ["https://", "http://", "git@", "ssh://git@", "git://"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }
    if let Some((host, path)) = s.split_once(':') {
        if host.ends_with("github.com") && !path.is_empty() {
            s = format!("{host}/{path}");
        }
    }
    if let Some(rest) = s.strip_prefix("github.com/") {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("www.github.com/") {
        s = rest.to_string();
    }
    s = s.trim_end_matches('/').trim_end_matches(".git").to_string();
    s
}

/// True when two repository URLs point at the same repository.
pub fn same_repo(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && strip_repo_url(a) == strip_repo_url(b)
}

fn slug(input: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in input.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.push(c);
            last_dash = c == '-';
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "source".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Normalize an arbitrary name into a valid Tea identifier (`[a-z0-9][a-z0-9_-]*`, ≤ 64 chars).
pub fn sanitize_name(input: &str) -> String {
    let s = slug(input);
    let mut out: String = s.chars().take(64).collect();
    if !out.chars().next().map(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).unwrap_or(false) {
        out = format!("s-{out}");
        out.truncate(64);
    }
    out
}

fn ecosystem_from_url(url: &str) -> &'static str {
    let l = url.to_ascii_lowercase();
    if l.contains("anthropic") || l.contains("claude") {
        "claude"
    } else if l.contains("openai") || l.contains("codex") {
        "codex"
    } else if l.contains("deepseek") || l.contains("dsh") {
        "deepseek"
    } else {
        "generic"
    }
}

fn normalize_ecosystem(s: Option<&str>) -> Option<&'static str> {
    match s?.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude_code" => Some("claude"),
        "codex" | "openai" => Some("codex"),
        "deepseek" | "dsh" | "deepseek-harness" => Some("deepseek"),
        "generic" => Some("generic"),
        _ => None,
    }
}

/// Turn user input (git URL, `owner/repo` shorthand, preset id) into a clone URL.
fn normalize_remote(input: &str) -> Result<String, String> {
    let s = input.trim();
    if let Some((_, _, url, _, _, _, _)) = PRESETS.iter().find(|(id, _, _, _, _, _, _)| *id == s) {
        return Ok(url.to_string());
    }
    if s.starts_with("https://") || s.starts_with("git@") {
        return Ok(s.trim_end_matches('/').to_string());
    }
    if s.starts_with("http://") {
        return Err("only https:// git URLs are allowed".into());
    }
    if let Some(rest) = s.strip_prefix("github.com/") {
        return Ok(format!("https://{}", rest.trim_end_matches('/')));
    }
    // `owner/repo` shorthand (exactly one slash, no spaces, no drive letter).
    let parts: Vec<&str> = s.split('/').collect();
    if parts.len() == 2 && parts.iter().all(|p| !p.is_empty() && !p.contains(' ') && !p.contains('\\') && !p.contains(':')) {
        return Ok(format!("https://github.com/{}/{}", parts[0], parts[1]));
    }
    Err("enter an https:// or git@ git URL, an owner/repo shorthand, or an existing local folder".into())
}

// ------------------------------------------------------------------ copy helpers

#[derive(Default)]
struct CopyBudget {
    files: usize,
    bytes: u64,
    max_files: usize,
    max_bytes: u64,
}

impl CopyBudget {
    fn new(max_files: usize, max_bytes: u64) -> Self {
        Self { files: 0, bytes: 0, max_files, max_bytes }
    }
}

/// Recursively copy `src` into `dst`, skipping hidden entries (`.git`, `.claude-plugin`, …)
/// and rejecting symlinks. Fails when the file/byte budget is exceeded.
fn copy_tree(src: &Path, dst: &Path, budget: &mut CopyBudget) -> Result<(), String> {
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
            return Err(format!("contains a symlink (not allowed): {}", path.display()));
        }
        let target = dst.join(name);
        if meta.is_dir() {
            copy_tree(&path, &target, budget)?;
        } else if meta.is_file() {
            budget.files += 1;
            budget.bytes += meta.len();
            if budget.files > budget.max_files {
                return Err(format!("too many files (max {})", budget.max_files));
            }
            if budget.bytes > budget.max_bytes {
                return Err(format!("too large (max {} MiB)", budget.max_bytes / (1024 * 1024)));
            }
            std::fs::copy(&path, &target).map_err(|e| format!("copy {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

fn tmp_dir_name(prefix: &str) -> String {
    format!(".{prefix}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0))
}

// ------------------------------------------------------------------ fetching remote repositories

/// `(owner, repo)` for a github.com repository URL.
fn github_owner_repo(url: &str) -> Option<(String, String)> {
    let norm = strip_repo_url(url);
    let mut parts = norm.split('/');
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.to_string();
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return None;
    }
    Some((owner, repo))
}

fn cstr_field(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

/// Maximum decompressed bytes accepted from a source tarball, and maximum
/// regular-file entries extracted. Bounds memory/Disk against gzip bombs (the
/// compressed download itself is capped at 300 MiB in `download_github_tarball`).
const MAX_TAR_DECOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TAR_FILES: usize = 50_000;

/// Extract a gzip-compressed tar archive into `dest`, stripping the leading
/// `<repo>-<branch>/` directory. Unsafe paths (`..`, absolute) are skipped.
fn extract_tar_gz(gz: &[u8], dest: &Path) -> Result<usize, String> {
    extract_tar_gz_with_limits(gz, dest, MAX_TAR_DECOMPRESSED_BYTES, MAX_TAR_FILES)
}

fn extract_tar_gz_with_limits(gz: &[u8], dest: &Path, max_bytes: u64, max_files: usize) -> Result<usize, String> {
    use std::io::Read;
    // Stream the decompressed tar through a hard byte cap: a small compressed
    // payload can otherwise inflate without bound (gzip bomb).
    let mut data = Vec::new();
    let decoder = flate2::read::GzDecoder::new(gz);
    decoder.take(max_bytes.saturating_add(1)).read_to_end(&mut data).map_err(|e| format!("gzip: {e}"))?;
    if data.len() as u64 > max_bytes {
        return Err(format!("archive expands beyond the {max_bytes}-byte decompression limit"));
    }
    std::fs::create_dir_all(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    let mut off = 0usize;
    let mut files = 0usize;
    while off + 512 <= data.len() {
        let header = &data[off..off + 512];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let name = cstr_field(&header[0..100]);
        let prefix = cstr_field(&header[345..500]);
        let full = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        let size_raw = String::from_utf8_lossy(&header[124..136]);
        let size_raw = size_raw.trim_matches(|c: char| c == '\0' || c == ' ');
        let size_raw = size_raw.trim_start_matches('0');
        let size = usize::from_str_radix(if size_raw.is_empty() { "0" } else { size_raw }, 8).unwrap_or(0);
        let typeflag = header[156] as char;
        let data_start = off + 512;
        let data_end = data_start.saturating_add(size);
        if data_end > data.len() {
            return Err("truncated tar archive".into());
        }
        // Strip the top-level `<repo>-<branch>/` component added by codeload.
        let rel = full.split_once('/').map(|(_, r)| r).unwrap_or("");
        if !rel.is_empty() {
            let clean = rel.trim_start_matches("./").trim_end_matches('/');
            let p = Path::new(clean);
            let safe = !clean.is_empty() && !p.is_absolute() && p.components().all(|c| matches!(c, std::path::Component::Normal(_)));
            if safe {
                let target = dest.join(p);
                if typeflag == '5' {
                    std::fs::create_dir_all(&target).map_err(|e| format!("mkdir {}: {e}", target.display()))?;
                } else if typeflag == '0' || typeflag == '\0' {
                    if files >= max_files {
                        return Err(format!("archive contains more than {max_files} files"));
                    }
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
                    }
                    std::fs::write(&target, &data[data_start..data_end]).map_err(|e| format!("write {}: {e}", target.display()))?;
                    files += 1;
                }
            }
        }
        off = data_start + size.div_ceil(512) * 512;
    }
    Ok(files)
}

/// Branch probes for the codeload tarball: the repository's real default branch first
/// (when known), then the conventional `main` / `master`, without duplicates.
fn tarball_branches(preferred: Option<&str>) -> Vec<String> {
    let mut branches: Vec<String> = Vec::new();
    for branch in preferred.into_iter().chain(["main", "master"]) {
        let branch = branch.trim();
        if !branch.is_empty() && !branches.iter().any(|b| b == branch) {
            branches.push(branch.to_string());
        }
    }
    branches
}

/// Download a GitHub repository tarball (works where `git clone` over
/// github.com:443 is blocked: codeload.github.com / api.github.com stay reachable).
/// `preferred_branch` (the repository's default branch) is tried before `main` / `master`.
fn download_github_tarball(url: &str, dest: &Path, preferred_branch: Option<&str>) -> Result<(), String> {
    let (owner, repo) = github_owner_repo(url).ok_or_else(|| "not a github.com repository URL".to_string())?;
    let branches = tarball_branches(preferred_branch);
    const MAX_TARBALL_BYTES: u64 = 300 * 1024 * 1024;
    // Download on a dedicated thread with its own current-thread runtime: callers may
    // already be inside a tokio runtime (CLI) or on a plain worker thread (desktop).
    let bytes = std::thread::spawn(move || -> Result<Vec<u8>, String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(async move {
            let client = reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(20))
                .timeout(std::time::Duration::from_secs(300))
                .user_agent("tea")
                .build()
                .map_err(|e| format!("http client: {e}"))?;
            let mut last_err = String::new();
            for branch in &branches {
                let tarball_url = format!("https://codeload.github.com/{owner}/{repo}/tar.gz/refs/heads/{branch}");
                match client.get(&tarball_url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        if let Some(len) = resp.content_length() {
                            if len > MAX_TARBALL_BYTES {
                                return Err(format!("repository archive is too large ({} MiB)", len / (1024 * 1024)));
                            }
                        }
                        // Stream with a hard cap: codeload often omits Content-Length, and a
                        // huge repository must not be downloaded into memory just to be rejected.
                        use futures_util::StreamExt;
                        let mut stream = resp.bytes_stream();
                        let mut buf: Vec<u8> = Vec::new();
                        while let Some(chunk) = stream.next().await {
                            let chunk = chunk.map_err(|e| format!("download failed: {}", error_chain(&e)))?;
                            if (buf.len() + chunk.len()) as u64 > MAX_TARBALL_BYTES {
                                return Err(format!("repository archive is too large (over {} MiB)", MAX_TARBALL_BYTES / (1024 * 1024)));
                            }
                            buf.extend_from_slice(&chunk);
                        }
                        return Ok::<Vec<u8>, String>(buf);
                    }
                    Ok(resp) => last_err = format!("{tarball_url}: HTTP {}", resp.status()),
                    Err(e) => last_err = format!("{tarball_url}: {}", error_chain(&e)),
                }
            }
            Err(last_err)
        })
    })
    .join()
    .map_err(|_| "download thread panicked".to_string())??;
    let staging = PathBuf::from(format!("{}-part", dest.display()));
    let _ = std::fs::remove_dir_all(&staging);
    let res = extract_tar_gz(&bytes, &staging);
    match res {
        Ok(n) if n > 0 => {
            let _ = std::fs::remove_dir_all(dest);
            std::fs::rename(&staging, dest).map_err(|e| format!("move downloaded archive: {e}"))?;
            Ok(())
        }
        Ok(_) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err("downloaded archive was empty".into())
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(e)
        }
    }
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(src) = cur {
        out.push_str(": ");
        out.push_str(&src.to_string());
        cur = src.source();
    }
    out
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

/// Sparse download for GitHub repositories that are too large for a full
/// tarball (e.g. deepseek-ai/deepseek-harness): use the GitHub Trees API to
/// find every directory containing `SKILL.md`, then download only those
/// directories' files from raw.githubusercontent.com.
/// `branch` skips the extra repo-info API call when the default branch is already known.
fn download_github_sparse(url: &str, dest: &Path, branch: Option<&str>) -> Result<(), String> {
    let (owner, repo) = github_owner_repo(url).ok_or_else(|| "not a github.com repository URL".to_string())?;
    let known_branch: Option<String> = branch.map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
    const MAX_FILES: usize = 4000;
    const MAX_TOTAL_BYTES: usize = 120 * 1024 * 1024;
    const MAX_SKILL_DIRS: usize = 400;
    let downloaded: Vec<(String, Vec<u8>)> = std::thread::spawn(move || -> Result<Vec<(String, Vec<u8>)>, String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(async move {
            let client = reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(20))
                .timeout(std::time::Duration::from_secs(120))
                .user_agent("tea")
                .build()
                .map_err(|e| format!("http client: {e}"))?;
            // 1) Default branch (already supplied by `fetch_repo` when known).
            let branch = match known_branch {
                Some(b) => b,
                None => {
                    let info: Value = client
                        .get(format!("https://api.github.com/repos/{owner}/{repo}"))
                        .send()
                        .await
                        .map_err(|e| format!("repo info: {}", error_chain(&e)))?
                        .json()
                        .await
                        .map_err(|e| format!("repo info json: {e}"))?;
                    info.get("default_branch").and_then(|b| b.as_str()).map(str::trim).filter(|b| !b.is_empty()).unwrap_or("main").to_string()
                }
            };
            // 2) Recursive tree.
            let tree: Value = client
                .get(format!("https://api.github.com/repos/{owner}/{repo}/git/trees/{branch}?recursive=1"))
                .send()
                .await
                .map_err(|e| format!("tree: {}", error_chain(&e)))?
                .json()
                .await
                .map_err(|e| format!("tree json: {e}"))?;
            let entries = tree.get("tree").and_then(|t| t.as_array()).cloned().unwrap_or_default();
            // 3) Skill directories (parents of every SKILL.md blob).
            let mut skill_dirs: Vec<String> = Vec::new();
            for e in &entries {
                if e.get("type").and_then(|t| t.as_str()) != Some("blob") {
                    continue;
                }
                let Some(path) = e.get("path").and_then(|p| p.as_str()) else { continue };
                if path == "SKILL.md" || path.ends_with("/SKILL.md") {
                    let dir = path.strip_suffix("SKILL.md").unwrap_or("").trim_end_matches('/').to_string();
                    if !skill_dirs.contains(&dir) {
                        skill_dirs.push(dir);
                    }
                }
            }
            if skill_dirs.is_empty() {
                return Err("repository has no SKILL.md files".into());
            }
            skill_dirs.sort_by_key(|d| d.len());
            skill_dirs.truncate(MAX_SKILL_DIRS);
            // 4) Files belonging to those skill directories.
            let mut files: Vec<String> = Vec::new();
            for e in &entries {
                if e.get("type").and_then(|t| t.as_str()) != Some("blob") {
                    continue;
                }
                if e.get("mode").and_then(|m| m.as_str()) == Some("120000") {
                    continue; // symlink
                }
                let Some(path) = e.get("path").and_then(|p| p.as_str()) else { continue };
                let inside = skill_dirs.iter().any(|d| {
                    if d.is_empty() {
                        !path.contains('/')
                    } else {
                        path.starts_with(d.as_str()) && path.as_bytes().get(d.len()) == Some(&b'/')
                    }
                });
                if inside {
                    files.push(path.to_string());
                }
            }
            files.sort();
            files.dedup();
            if files.len() > MAX_FILES {
                return Err(format!("repository has too many skill files ({} > {MAX_FILES})", files.len()));
            }
            // 5) Download raw files (24 at a time).
            use futures_util::StreamExt;
            const RAW_CONCURRENCY: usize = 24;
            let results: Vec<Result<(String, Vec<u8>), String>> = futures_util::stream::iter(files.into_iter().map(|path| {
                let client = client.clone();
                let raw_url = format!("https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{}", percent_encode_path(&path));
                async move {
                    let resp = client.get(&raw_url).send().await.map_err(|e| format!("{path}: {}", error_chain(&e)))?;
                    if !resp.status().is_success() {
                        return Err(format!("{path}: HTTP {}", resp.status()));
                    }
                    let bytes = resp.bytes().await.map_err(|e| format!("{path}: {}", error_chain(&e)))?;
                    Ok((path, bytes.to_vec()))
                }
            }))
            .buffer_unordered(RAW_CONCURRENCY)
            .collect()
            .await;
            let mut out = Vec::new();
            let mut total = 0usize;
            for r in results {
                let (path, bytes) = r?;
                total += bytes.len();
                if total > MAX_TOTAL_BYTES {
                    return Err(format!("skill files are too large (max {} MiB)", MAX_TOTAL_BYTES / (1024 * 1024)));
                }
                out.push((path, bytes));
            }
            Ok(out)
        })
    })
    .join()
    .map_err(|_| "download thread panicked".to_string())??;
    let staging = PathBuf::from(format!("{}-sparse", dest.display()));
    let _ = std::fs::remove_dir_all(&staging);
    for (rel, bytes) in &downloaded {
        let clean = rel.trim_start_matches('/');
        let p = Path::new(clean);
        if p.is_absolute() || !p.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            continue;
        }
        let target = staging.join(p);
        if let Some(parent) = target.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(format!("mkdir {}: {e}", parent.display()));
            }
        }
        if let Err(e) = std::fs::write(&target, bytes) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!("write {}: {e}", target.display()));
        }
    }
    let _ = std::fs::remove_dir_all(dest);
    std::fs::rename(&staging, dest).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staging);
        format!("move sparse download: {e}")
    })?;
    Ok(())
}

/// Repository metadata from a single `api.github.com/repos/{owner}/{repo}` request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GithubRepoInfo {
    /// Packed repository size in KiB (`size` field).
    size_kb: u64,
    /// Default branch name (`default_branch` field, `main` when absent).
    default_branch: String,
}

fn parse_github_repo_info(v: &Value) -> Option<GithubRepoInfo> {
    let size_kb = v.get("size").and_then(|s| s.as_u64())?;
    let default_branch = v.get("default_branch").and_then(|b| b.as_str()).map(str::trim).filter(|b| !b.is_empty()).unwrap_or("main").to_string();
    Some(GithubRepoInfo { size_kb, default_branch })
}

/// Size (KiB) and default branch from the GitHub API; `None` when unavailable.
fn github_repo_info(owner: &str, repo: &str) -> Option<GithubRepoInfo> {
    let (owner, repo) = (owner.to_string(), repo.to_string());
    std::thread::spawn(move || -> Option<GithubRepoInfo> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
        rt.block_on(async move {
            let client = reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(15))
                .user_agent("tea")
                .build()
                .ok()?;
            let resp = client.get(format!("https://api.github.com/repos/{owner}/{repo}")).send().await.ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let v: Value = resp.json().await.ok()?;
            parse_github_repo_info(&v)
        })
    })
    .join()
    .ok()
    .flatten()
}

/// Fetch a remote repository into `dest`. For github.com URLs:
/// 1. one repo-info API call supplies size + default branch (avoiding a wasted 404
///    probe on the wrong branch),
/// 2. repos up to ~150 MiB packed: the codeload tarball (works where github.com:443
///    is blocked; faster than a clone),
/// 3. large repositories (e.g. deepseek-ai/deepseek-harness): sparse download of the
///    skill directories via the GitHub Trees API + raw.githubusercontent.com,
/// 4. `git clone --depth 1` as the final fallback (private repos, non-GitHub hosts).
pub(crate) fn fetch_repo(url: &str, dest: &Path) -> Result<(), String> {
    if let Some((owner, repo)) = github_owner_repo(url) {
        let mut errors: Vec<String> = Vec::new();
        let info = github_repo_info(&owner, &repo);
        let big = info.as_ref().map(|i| i.size_kb > BIG_REPO_KB).unwrap_or(false);
        let default_branch = info.as_ref().map(|i| i.default_branch.as_str());
        if big {
            let size_kb = info.as_ref().map(|i| i.size_kb).unwrap_or(0);
            errors.push(format!("repository is too large for a full tarball ({size_kb} KiB)"));
        } else {
            match download_github_tarball(url, dest, default_branch) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    errors.push(format!("tarball: {e}"));
                    let _ = std::fs::remove_dir_all(dest);
                }
            }
        }
        if big || errors.iter().any(|e| e.contains("too large")) {
            match download_github_sparse(url, dest, default_branch) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    errors.push(format!("sparse skills: {e}"));
                    let _ = std::fs::remove_dir_all(dest);
                }
            }
        }
        let _ = std::fs::remove_dir_all(dest);
        return run_git_clone(url, dest).map_err(|git_err| format!("{}; git clone failed: {git_err}", errors.join("; ")));
    }
    run_git_clone(url, dest)
}

// ------------------------------------------------------------------ remote repositories (lazy GitHub API)

const GITHUB_API_DEFAULT: &str = "https://api.github.com";
const GITHUB_RAW_DEFAULT: &str = "https://raw.githubusercontent.com";
const REMOTE_FETCH_CONCURRENCY: usize = 12;
const MAX_REMOTE_API_BYTES: usize = 16 * 1024 * 1024;
const MAX_REMOTE_JSON_BYTES: usize = 2 * 1024 * 1024;
const MAX_REMOTE_SKILL_MD_BYTES: usize = 512 * 1024;
const MAX_REMOTE_TREE_ENTRIES: usize = 100_000;
const MAX_REMOTE_SKILLS: usize = 500;
const MAX_REMOTE_PLUGINS: usize = 300;
const MAX_REMOTE_WARNINGS: usize = 50;
const MAX_REMOTE_TEXT: usize = 2000;
/// Remote metadata is reused for 6 hours; `refresh` forces a refetch.
const REMOTE_META_TTL_SECS: u64 = 6 * 60 * 60;
/// After a failed remote fetch the stale cache is served (and retried after this delay)
/// instead of hitting the network on every keystroke.
const REMOTE_RETRY_SECS: u64 = 60;
const COMPANION_DIRS: &[&str] = &["references", "scripts", "assets", "examples", "templates", "resources"];

/// GitHub endpoints. `TEA_GITHUB_API_BASE` / `TEA_GITHUB_RAW_BASE` override the
/// defaults (used by tests with a local mock GitHub server, and usable behind a
/// proxy/mirror).
#[derive(Debug, Clone, PartialEq, Eq)]
struct GitHubEndpoints {
    api: String,
    raw: String,
}

impl GitHubEndpoints {
    fn resolve() -> Self {
        let api = std::env::var("TEA_GITHUB_API_BASE").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| GITHUB_API_DEFAULT.to_string());
        let raw = std::env::var("TEA_GITHUB_RAW_BASE").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| GITHUB_RAW_DEFAULT.to_string());
        Self { api: api.trim().trim_end_matches('/').to_string(), raw: raw.trim().trim_end_matches('/').to_string() }
    }

    fn is_custom(&self) -> bool {
        self.api != GITHUB_API_DEFAULT || self.raw != GITHUB_RAW_DEFAULT
    }
}

/// Small metadata catalog of one remote repository, cached under
/// `<config_dir>/sources-meta/<scope>/<id>.json` (never repo files).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct RemoteMetaCache {
    #[serde(default)]
    url: String,
    #[serde(default)]
    fetched_at: u64,
    #[serde(default)]
    branch: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    ecosystem: String,
    #[serde(default)]
    skills: Vec<SourceSkill>,
    #[serde(default)]
    plugins: Vec<SourcePlugin>,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct RemoteBlob {
    path: String,
    size: Option<u64>,
    symlink: bool,
}

/// Index over a GitHub `git/trees/...?recursive=1` response.
#[derive(Debug, Clone, Default)]
struct RemoteTree {
    blobs: Vec<RemoteBlob>,
    file_set: HashSet<String>,
    dir_set: HashSet<String>,
    truncated: bool,
}

fn safe_tree_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('/') && path.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

fn parse_remote_tree(v: &Value) -> RemoteTree {
    let mut tree = RemoteTree { truncated: v.get("truncated").and_then(|t| t.as_bool()).unwrap_or(false), ..Default::default() };
    let entries = v.get("tree").and_then(|t| t.as_array()).cloned().unwrap_or_default();
    let mut blobs: Vec<RemoteBlob> = Vec::new();
    for e in entries {
        if e.get("type").and_then(|t| t.as_str()) != Some("blob") {
            continue;
        }
        let Some(path) = e.get("path").and_then(|p| p.as_str()) else { continue };
        let path = path.trim();
        if !safe_tree_path(path) {
            continue;
        }
        let symlink = e.get("mode").and_then(|m| m.as_str()) == Some("120000");
        let size = e.get("size").and_then(|s| s.as_u64());
        blobs.push(RemoteBlob { path: path.to_string(), size, symlink });
        if blobs.len() >= MAX_REMOTE_TREE_ENTRIES {
            tree.truncated = true;
            break;
        }
    }
    blobs.sort_by(|a, b| a.path.cmp(&b.path));
    blobs.dedup_by(|a, b| a.path == b.path);
    for b in &blobs {
        tree.file_set.insert(b.path.clone());
        let mut cur = b.path.as_str();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if !tree.dir_set.insert(parent.to_string()) {
                break;
            }
            cur = parent;
        }
    }
    tree.blobs = blobs;
    tree
}

impl RemoteTree {
    fn has_file(&self, path: &str) -> bool {
        self.file_set.contains(path)
    }

    fn dir_exists(&self, dir: &str) -> bool {
        if dir.is_empty() || dir == "." {
            return true;
        }
        self.dir_set.contains(dir)
    }

    fn blobs_under(&self, prefix: &str) -> Vec<&RemoteBlob> {
        let prefix = prefix.trim_matches('/');
        if prefix.is_empty() {
            self.blobs.iter().collect()
        } else {
            let with_slash = format!("{prefix}/");
            self.blobs.iter().filter(|b| b.path.starts_with(&with_slash)).collect()
        }
    }
}

/// Join a repository-relative directory and a relative path (both `/` separated).
fn join_repo_path(prefix: &str, rel: &str) -> String {
    let p = prefix.trim_matches('/');
    let r = rel.trim_matches('/');
    if p.is_empty() {
        r.to_string()
    } else if r.is_empty() {
        p.to_string()
    } else {
        format!("{p}/{r}")
    }
}

/// Normalize a marketplace `path` value to a repo-relative directory (`""` =
/// repository root, `None` = unsafe path).
fn norm_repo_rel(raw: &str) -> Option<String> {
    let clean = raw.trim();
    if clean == "." || clean == "./" || clean == "./." {
        return Some(String::new());
    }
    let clean = clean.trim_start_matches("./").trim_end_matches('/');
    if clean.is_empty() {
        return None;
    }
    let p = Path::new(clean);
    if p.is_absolute() || !p.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    Some(clean.to_string())
}

fn raw_url(endpoints: &GitHubEndpoints, owner: &str, repo: &str, branch: &str, path: &str) -> String {
    format!(
        "{}/{}/{}/{}/{}",
        endpoints.raw.trim_end_matches('/'),
        owner,
        repo,
        percent_encode_path(branch.trim_matches('/')),
        percent_encode_path(path.trim_start_matches('/'))
    )
}

fn api_url(endpoints: &GitHubEndpoints, path: &str) -> String {
    format!("{}/{}", endpoints.api.trim_end_matches('/'), path.trim_start_matches('/'))
}

fn http_client_for(endpoints: &GitHubEndpoints) -> Result<reqwest::Client, String> {
    let mut builder =
        reqwest::Client::builder().connect_timeout(std::time::Duration::from_secs(15)).timeout(std::time::Duration::from_secs(60)).user_agent("tea");
    if endpoints.is_custom() {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|e| format!("http client: {e}"))
}

async fn get_bytes_with(client: &reqwest::Client, url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    use futures_util::StreamExt;
    let resp = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|e| format!("request {url}: {}", error_chain(&e)))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        let snippet: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
        return Err(if snippet.is_empty() { format!("HTTP {status} for {url}") } else { format!("HTTP {status} for {url}: {snippet}") });
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("download failed from {url}: {}", error_chain(&e)))?;
        if buf.len() + chunk.len() > max_bytes {
            return Err(format!("response too large (max {} KiB): {url}", max_bytes / 1024));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn fetch_raw_batch(
    client: &reqwest::Client,
    endpoints: &GitHubEndpoints,
    owner: &str,
    repo: &str,
    branch: &str,
    paths: &[String],
    max_bytes: usize,
) -> HashMap<String, Result<Vec<u8>, String>> {
    use futures_util::StreamExt;
    let mut unique: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for p in paths {
        if seen.insert(p.clone()) {
            unique.push(p.clone());
        }
    }
    let futs = unique.into_iter().map(|path| {
        let client = client.clone();
        let url = raw_url(endpoints, owner, repo, branch, &path);
        async move {
            let res = get_bytes_with(&client, &url, max_bytes).await;
            (path, res)
        }
    });
    futures_util::stream::iter(futs).buffer_unordered(REMOTE_FETCH_CONCURRENCY).collect::<Vec<_>>().await.into_iter().collect()
}

async fn fetch_remote_tree_async(client: &reqwest::Client, endpoints: &GitHubEndpoints, owner: &str, repo: &str) -> Result<(String, RemoteTree), String> {
    fetch_remote_tree_async_at(client, endpoints, owner, repo, None).await
}

/// Like [`fetch_remote_tree_async`], but when `git_ref` is `Some(r)` the tree
/// (and the raw file fetches using the returned ref) is pinned to `r` — a tag,
/// branch or commit — instead of asking the repository info endpoint for
/// `default_branch`. Pinning a tag keeps an install independent of later
/// pushes to the default branch.
async fn fetch_remote_tree_async_at(
    client: &reqwest::Client,
    endpoints: &GitHubEndpoints,
    owner: &str,
    repo: &str,
    git_ref: Option<&str>,
) -> Result<(String, RemoteTree), String> {
    let pinned = git_ref.map(str::trim).filter(|r| !r.is_empty());
    let branch = match pinned {
        Some(r) => r.to_string(),
        None => {
            let info_url = api_url(endpoints, &format!("repos/{owner}/{repo}"));
            let info_bytes = get_bytes_with(client, &info_url, MAX_REMOTE_API_BYTES).await.map_err(|e| format!("GitHub repository info failed: {e}"))?;
            let info: Value = serde_json::from_slice(&info_bytes).map_err(|e| format!("GitHub repository info is not valid JSON: {e}"))?;
            info.get("default_branch").and_then(|b| b.as_str()).map(str::trim).filter(|b| !b.is_empty()).unwrap_or("main").to_string()
        }
    };
    let tree_url = api_url(endpoints, &format!("repos/{owner}/{repo}/git/trees/{}?recursive=1", percent_encode_path(&branch)));
    let tree_bytes = get_bytes_with(client, &tree_url, MAX_REMOTE_API_BYTES).await.map_err(|e| format!("GitHub tree failed: {e}"))?;
    let tree_json: Value = serde_json::from_slice(&tree_bytes).map_err(|e| format!("GitHub tree is not valid JSON: {e}"))?;
    Ok((branch, parse_remote_tree(&tree_json)))
}

fn json_from_raw(cache: &HashMap<String, Result<Vec<u8>, String>>, path: &str) -> Option<Value> {
    cache.get(path).and_then(|r| r.as_ref().ok()).and_then(|b| serde_json::from_slice::<Value>(b).ok())
}

fn remote_ecosystem_from_file(eco_from_file: &str, source_eco: &str) -> String {
    if eco_from_file == "generic" || eco_from_file == "cursor" {
        source_eco.to_string()
    } else {
        eco_from_file.to_string()
    }
}

/// Directories containing `SKILL.md` in a remote repository tree, mirroring
/// `visit_skill_dirs` (bounded depth 6, skip list, no descent below a skill dir).
fn remote_repo_skill_dirs(tree: &RemoteTree) -> Vec<String> {
    const SKIP: &[&str] = &[".git", "node_modules", "target", "dist", "build", "__pycache__", ".venv", "venv"];
    let mut dirs: Vec<String> = Vec::new();
    for blob in &tree.blobs {
        if blob.symlink {
            continue;
        }
        let dir = if blob.path == "SKILL.md" {
            ""
        } else if let Some(prefix) = blob.path.strip_suffix("/SKILL.md") {
            prefix
        } else {
            continue;
        };
        if dir.is_empty() {
            dirs.push(String::new());
            continue;
        }
        let comps: Vec<&str> = dir.split('/').collect();
        if comps.len() > MAX_SCAN_DEPTH || comps.iter().any(|c| SKIP.contains(c)) {
            continue;
        }
        dirs.push(dir.to_string());
    }
    let has_root = dirs.iter().any(|d| d.is_empty());
    let set: HashSet<String> = dirs.iter().cloned().collect();
    dirs.retain(|d| {
        if d.is_empty() {
            return true;
        }
        if has_root {
            return false;
        }
        let mut cur = d.as_str();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if set.contains(parent) {
                return false;
            }
            cur = parent;
        }
        true
    });
    dirs.sort();
    dirs.dedup();
    dirs
}

/// Mirror `expand_skill_rel` against a remote tree (plugin-relative path → 0..n dirs).
fn remote_expand_skill_rel(tree: &RemoteTree, plugin_dir: &str, rel: &str, out: &mut Vec<String>) {
    let Some(clean) = safe_rel(rel) else { return };
    let p = if clean == "." { plugin_dir.trim_matches('/').to_string() } else { join_repo_path(plugin_dir, clean) };
    if tree.has_file(&join_repo_path(&p, "SKILL.md")) {
        out.push(p);
        return;
    }
    if !tree.dir_exists(&p) {
        return;
    }
    let prefix = if p.is_empty() { String::new() } else { format!("{p}/") };
    let mut kids: Vec<String> = Vec::new();
    for blob in &tree.blobs {
        if blob.symlink {
            continue;
        }
        let Some(rest) = blob.path.strip_prefix(&prefix) else { continue };
        let Some(kid) = rest.strip_suffix("/SKILL.md") else { continue };
        if !kid.is_empty() && !kid.contains('/') {
            kids.push(kid.to_string());
        }
    }
    kids.sort();
    kids.dedup();
    for kid in kids {
        out.push(join_repo_path(&p, &kid));
    }
}

/// Mirror `default_plugin_skill_dirs` / `visit_skill_kids` against a remote tree.
fn remote_default_plugin_skill_dirs(tree: &RemoteTree, plugin_dir: &str) -> Vec<String> {
    let skills_root = join_repo_path(plugin_dir, "skills");
    if skills_root.is_empty() {
        return Vec::new();
    }
    let prefix = format!("{skills_root}/");
    let mut direct: Vec<String> = Vec::new();
    let mut nested: Vec<(String, String)> = Vec::new();
    for blob in &tree.blobs {
        if blob.symlink {
            continue;
        }
        let Some(rest) = blob.path.strip_prefix(&prefix) else { continue };
        let Some(dir_part) = rest.strip_suffix("/SKILL.md") else { continue };
        let comps: Vec<&str> = dir_part.split('/').collect();
        if comps.is_empty() || comps.iter().any(|c| c.is_empty() || c.starts_with('.')) {
            continue;
        }
        if comps.len() == 1 {
            direct.push(comps[0].to_string());
        } else if comps.len() == 2 {
            nested.push((comps[0].to_string(), comps[1].to_string()));
        }
    }
    direct.sort();
    direct.dedup();
    let mut out: Vec<String> = Vec::new();
    for kid in &direct {
        out.push(join_repo_path(&skills_root, kid));
    }
    nested.sort();
    nested.dedup();
    for (cat, kid) in nested {
        if direct.contains(&cat) {
            continue;
        }
        out.push(join_repo_path(&skills_root, &format!("{cat}/{kid}")));
    }
    out
}

fn remote_count_markdown(tree: &RemoteTree, dir_path: &str) -> usize {
    if dir_path.is_empty() {
        return 0;
    }
    let prefix = format!("{dir_path}/");
    let mut names: Vec<&str> = Vec::new();
    for blob in &tree.blobs {
        if blob.symlink {
            continue;
        }
        let Some(rest) = blob.path.strip_prefix(&prefix) else { continue };
        if rest.contains('/') {
            continue;
        }
        let lower = rest.to_ascii_lowercase();
        if lower.ends_with(".md") && rest.len() > 3 {
            names.push(rest);
        }
    }
    names.sort();
    names.dedup();
    names.len()
}

fn remote_resolve_skill_dirs(tree: &RemoteTree, plugin_dir: &str, manifest: &Value, extra_skills: &[String]) -> Vec<String> {
    let mut declared = string_or_list(manifest.get("skills"));
    declared.extend(extra_skills.iter().cloned());
    let mut dirs: Vec<String> = Vec::new();
    for rel in &declared {
        remote_expand_skill_rel(tree, plugin_dir, rel, &mut dirs);
    }
    if dirs.is_empty() {
        dirs = remote_default_plugin_skill_dirs(tree, plugin_dir);
    }
    let mut seen: HashSet<String> = HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

fn rel_from_plugin_root(plugin_dir: &str, full: &str) -> String {
    let p = plugin_dir.trim_matches('/');
    let rel = if p.is_empty() { full.trim_matches('/') } else { full.strip_prefix(&format!("{p}/")).unwrap_or(full.trim_matches('/')) };
    if rel.is_empty() {
        ".".to_string()
    } else {
        rel.to_string()
    }
}

fn remote_manifest_extra_paths(tree: &RemoteTree, plugin_dir: &str, manifest: &Value, out: &mut Vec<String>) {
    for key in ["hooks", "mcpServers"] {
        if let Some(Value::String(rel)) = manifest.get(key) {
            if let Some(clean) = safe_rel(rel) {
                let p = if clean == "." { plugin_dir.trim_matches('/').to_string() } else { join_repo_path(plugin_dir, clean) };
                if tree.has_file(&p) {
                    out.push(p);
                }
            }
        }
    }
    let hooks_default = join_repo_path(plugin_dir, "hooks/hooks.json");
    if tree.has_file(&hooks_default) {
        out.push(hooks_default);
    }
    let mcp_default = join_repo_path(plugin_dir, ".mcp.json");
    if tree.has_file(&mcp_default) {
        out.push(mcp_default);
    }
}

fn remote_plugin_hooks_count(
    manifest: &Value,
    raw_cache: &HashMap<String, Result<Vec<u8>, String>>,
    tree: &RemoteTree,
    plugin_dir: &str,
    placeholder_root: &str,
) -> usize {
    let mut hooks: Vec<PluginHook> = Vec::new();
    let mut parsed = false;
    if let Some(h) = manifest.get("hooks") {
        match h {
            Value::String(rel) => {
                if let Some(clean) = safe_rel(rel) {
                    let p = if clean == "." { plugin_dir.trim_matches('/').to_string() } else { join_repo_path(plugin_dir, clean) };
                    if let Some(doc) = json_from_raw(raw_cache, &p) {
                        hooks = parse_hooks_doc(&doc, placeholder_root);
                        parsed = true;
                    }
                }
            }
            Value::Object(_) => {
                hooks = parse_hooks_doc(h, placeholder_root);
                parsed = true;
            }
            _ => {}
        }
    }
    if !parsed {
        let p = join_repo_path(plugin_dir, "hooks/hooks.json");
        if tree.has_file(&p) {
            if let Some(doc) = json_from_raw(raw_cache, &p) {
                hooks = parse_hooks_doc(&doc, placeholder_root);
            }
        }
    }
    hooks.len()
}

fn remote_plugin_mcp_count(manifest: &Value, raw_cache: &HashMap<String, Result<Vec<u8>, String>>, tree: &RemoteTree, plugin_dir: &str) -> usize {
    let mut mcp: Vec<Value> = Vec::new();
    let mut parsed = false;
    if let Some(m) = manifest.get("mcpServers") {
        match m {
            Value::String(rel) => {
                if let Some(clean) = safe_rel(rel) {
                    let p = if clean == "." { plugin_dir.trim_matches('/').to_string() } else { join_repo_path(plugin_dir, clean) };
                    if let Some(doc) = json_from_raw(raw_cache, &p) {
                        mcp = parse_mcp_doc(&doc);
                        parsed = true;
                    }
                }
            }
            Value::Object(_) => {
                mcp = parse_mcp_doc(m);
                parsed = true;
            }
            _ => {}
        }
    }
    if !parsed {
        let p = join_repo_path(plugin_dir, ".mcp.json");
        if tree.has_file(&p) {
            if let Some(doc) = json_from_raw(raw_cache, &p) {
                mcp = parse_mcp_doc(&doc);
            }
        }
    }
    mcp.len()
}

/// A skill discovered in a remote tree before its `SKILL.md` frontmatter is parsed.
#[derive(Debug, Clone)]
struct PendingSkill {
    /// Directory path in the repository tree (`""` = repository root).
    full_dir: String,
    /// Directory shown to callers (relative to the plugin root, or repository root; `.` for root).
    rel_dir: String,
    plugin: Option<String>,
    ecosystem: String,
    remote_url: String,
    remote_dir: String,
}

async fn fetch_remote_catalog_async(record: &SourceRecord, scope: &str, endpoints: &GitHubEndpoints) -> Result<RemoteMetaCache, String> {
    let (owner, repo) = github_owner_repo(&record.url).ok_or_else(|| format!("only GitHub repositories can be browsed remotely: {}", record.url))?;
    let client = http_client_for(endpoints)?;
    let (branch, tree) = fetch_remote_tree_async(&client, endpoints, &owner, &repo).await?;
    let want_skills = scope == SCOPE_SKILLS;
    let want_plugins = scope == SCOPE_PLUGINS;
    let source_eco = if record.ecosystem.is_empty() { "generic".to_string() } else { record.ecosystem.clone() };
    let mut warnings: Vec<String> = Vec::new();
    if tree.truncated {
        warnings.push(format!("repository tree for `{}` is truncated; some entries may be missing", record.name));
    }

    let mut raw_cache: HashMap<String, Result<Vec<u8>, String>> = HashMap::new();
    let marketplace_specs: [(&'static str, &'static str, &'static str); 3] = [
        (".claude-plugin/marketplace.json", "claude-marketplace", "claude"),
        (".agents/plugins/marketplace.json", "codex-marketplace", "codex"),
        (".cursor-plugin/marketplace.json", "codex-marketplace", "cursor"),
    ];
    let market_paths: Vec<String> = marketplace_specs.iter().filter(|entry| tree.has_file(entry.0)).map(|entry| entry.0.to_string()).collect();
    if !market_paths.is_empty() {
        raw_cache.extend(fetch_raw_batch(&client, endpoints, &owner, &repo, &branch, &market_paths, MAX_REMOTE_JSON_BYTES).await);
    }

    #[derive(Clone)]
    struct Draft {
        name: String,
        description: String,
        version: String,
        author: String,
        ecosystem: String,
        extra_skills: Vec<String>,
        plugin_dir: String,
        same_tree: bool,
        external_url: Option<String>,
        external_path: Option<String>,
        scoped_to_repo_root: bool,
    }

    let mut drafts: Vec<Draft> = Vec::new();
    let mut marketplace_kind: Option<(&'static str, &'static str)> = None;
    let null = Value::Null;
    for (mpath, mkind, meco) in marketplace_specs {
        if !tree.has_file(mpath) {
            continue;
        }
        if marketplace_kind.is_none() {
            marketplace_kind = Some((mkind, meco));
        }
        let Some(doc) = json_from_raw(&raw_cache, mpath) else {
            if let Some(Err(e)) = raw_cache.get(mpath) {
                warnings.push(format!("marketplace `{mpath}` could not be loaded: {e}"));
            }
            continue;
        };
        let plugin_ecosystem = remote_ecosystem_from_file(meco, &source_eco);
        let entries = doc.get("plugins").and_then(|p| p.as_array()).cloned().unwrap_or_default();
        for entry in entries {
            let Some(obj) = entry.as_object() else { continue };
            let name = obj.get("name").and_then(|n| n.as_str()).map(str::trim).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let description = obj.get("description").and_then(|d| d.as_str()).map(str::trim).unwrap_or("").to_string();
            let version = obj.get("version").and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
            let author = parse_author(obj.get("author"));
            let extra_skills = string_or_list(obj.get("skills"));
            let src = obj.get("source");
            let draft: Option<Draft>;
            match src {
                Some(Value::String(s)) => match safe_rel(s) {
                    Some(clean) => {
                        let dir = if clean == "." { String::new() } else { clean.to_string() };
                        if !tree.dir_exists(&dir) {
                            warnings.push(format!("plugin `{name}`: source path `{s}` not found"));
                            continue;
                        }
                        let scoped = dir.is_empty() && !extra_skills.is_empty();
                        draft = Some(Draft {
                            name: name.to_string(),
                            description: description.clone(),
                            version: version.clone(),
                            author: author.clone(),
                            ecosystem: plugin_ecosystem.clone(),
                            extra_skills: extra_skills.clone(),
                            plugin_dir: dir,
                            same_tree: true,
                            external_url: None,
                            external_path: None,
                            scoped_to_repo_root: scoped,
                        });
                    }
                    None => {
                        warnings.push(format!("plugin `{name}`: unsafe source path `{s}`"));
                        continue;
                    }
                },
                Some(Value::Object(o)) => {
                    let kind = o.get("source").and_then(|s| s.as_str()).unwrap_or("");
                    let path = o
                        .get("path")
                        .and_then(|p| p.as_str())
                        .map(|p| p.trim().trim_start_matches("./").trim_end_matches('/').to_string())
                        .filter(|p| !p.is_empty());
                    if kind == "local" {
                        // Codex marketplace entries point into the marketplace repo with
                        // `{"source":"local","path":"./plugins/<name>"}`.
                        let dir = match &path {
                            Some(p) => match norm_repo_rel(p) {
                                Some(d) => d,
                                None => {
                                    warnings.push(format!("plugin `{name}`: unsafe source path `{p}`"));
                                    continue;
                                }
                            },
                            None => String::new(),
                        };
                        if !tree.dir_exists(&dir) {
                            warnings.push(format!("plugin `{name}`: path `{}` not found in source", path.clone().unwrap_or_default()));
                            continue;
                        }
                        let scoped = dir.is_empty() && !extra_skills.is_empty();
                        draft = Some(Draft {
                            name: name.to_string(),
                            description: description.clone(),
                            version: version.clone(),
                            author: author.clone(),
                            ecosystem: plugin_ecosystem.clone(),
                            extra_skills: extra_skills.clone(),
                            plugin_dir: dir,
                            same_tree: true,
                            external_url: None,
                            external_path: None,
                            scoped_to_repo_root: scoped,
                        });
                    } else if kind == "github" {
                        match o.get("repo").and_then(|r| r.as_str()) {
                            Some(repo_str) if !repo_str.trim().is_empty() => {
                                draft = Some(Draft {
                                    name: name.to_string(),
                                    description: description.clone(),
                                    version: version.clone(),
                                    author: author.clone(),
                                    ecosystem: plugin_ecosystem.clone(),
                                    extra_skills: extra_skills.clone(),
                                    plugin_dir: String::new(),
                                    same_tree: false,
                                    external_url: Some(format!("https://github.com/{}.git", repo_str.trim())),
                                    external_path: path.clone(),
                                    scoped_to_repo_root: false,
                                });
                            }
                            _ => {
                                warnings.push(format!("plugin `{name}`: github source without repo"));
                                continue;
                            }
                        }
                    } else if let Some(url) = o.get("url").and_then(|u| u.as_str()) {
                        if same_repo(url, &record.url) {
                            let dir = match &path {
                                Some(p) => match norm_repo_rel(p) {
                                    Some(d) => d,
                                    None => {
                                        warnings.push(format!("plugin `{name}`: unsafe source path `{p}`"));
                                        continue;
                                    }
                                },
                                None => String::new(),
                            };
                            if !tree.dir_exists(&dir) {
                                warnings.push(format!("plugin `{name}`: path `{}` not found in source", path.clone().unwrap_or_default()));
                                continue;
                            }
                            let scoped = dir.is_empty() && !extra_skills.is_empty();
                            draft = Some(Draft {
                                name: name.to_string(),
                                description: description.clone(),
                                version: version.clone(),
                                author: author.clone(),
                                ecosystem: plugin_ecosystem.clone(),
                                extra_skills: extra_skills.clone(),
                                plugin_dir: dir,
                                same_tree: true,
                                external_url: None,
                                external_path: None,
                                scoped_to_repo_root: scoped,
                            });
                        } else {
                            draft = Some(Draft {
                                name: name.to_string(),
                                description: description.clone(),
                                version: version.clone(),
                                author: author.clone(),
                                ecosystem: plugin_ecosystem.clone(),
                                extra_skills: extra_skills.clone(),
                                plugin_dir: String::new(),
                                same_tree: false,
                                external_url: Some(url.to_string()),
                                external_path: path.clone(),
                                scoped_to_repo_root: false,
                            });
                        }
                    } else {
                        warnings.push(format!("plugin `{name}`: unsupported source object"));
                        continue;
                    }
                }
                _ => {
                    warnings.push(format!("plugin `{name}`: missing source"));
                    continue;
                }
            }
            if let Some(d) = draft {
                drafts.push(d);
            }
        }
    }

    // Manifests for same-tree plugins (and the root manifest when there are no
    // marketplace plugins at all, mirroring scan_source step 2).
    let mut manifest_paths: Vec<Option<String>> = Vec::new();
    let mut to_fetch: Vec<String> = Vec::new();
    for d in &drafts {
        if !d.same_tree {
            manifest_paths.push(None);
            continue;
        }
        let mp = PLUGIN_MANIFEST_CANDIDATES.iter().map(|c| join_repo_path(&d.plugin_dir, c)).find(|p| tree.has_file(p));
        if let Some(p) = &mp {
            to_fetch.push(p.clone());
        }
        manifest_paths.push(mp);
    }
    let root_manifest_path: Option<String> =
        if drafts.is_empty() { PLUGIN_MANIFEST_CANDIDATES.iter().map(|c| c.to_string()).find(|p| tree.has_file(p)) } else { None };
    if let Some(p) = &root_manifest_path {
        to_fetch.push(p.clone());
    }
    if !to_fetch.is_empty() {
        raw_cache.extend(fetch_raw_batch(&client, endpoints, &owner, &repo, &branch, &to_fetch, MAX_REMOTE_JSON_BYTES).await);
    }

    let mut manifest_vals: Vec<Option<Value>> = Vec::new();
    for (d, mp) in drafts.iter().zip(manifest_paths.iter()) {
        if !d.same_tree {
            manifest_vals.push(None);
            continue;
        }
        let val = mp.as_ref().and_then(|p| json_from_raw(&raw_cache, p));
        if mp.is_some() && val.is_none() {
            if let Some(Err(e)) = mp.as_ref().and_then(|p| raw_cache.get(p)) {
                warnings.push(format!("plugin `{}`: manifest could not be loaded: {e}", d.name));
            }
        }
        manifest_vals.push(val);
    }
    let root_manifest_val: Option<Value> = root_manifest_path.as_ref().map(|p| json_from_raw(&raw_cache, p).unwrap_or(Value::Null));

    let mut extra_json_paths: Vec<String> = Vec::new();
    for (d, val) in drafts.iter().zip(manifest_vals.iter()) {
        if !d.same_tree {
            continue;
        }
        remote_manifest_extra_paths(&tree, &d.plugin_dir, val.as_ref().unwrap_or(&null), &mut extra_json_paths);
    }
    if let Some(val) = &root_manifest_val {
        remote_manifest_extra_paths(&tree, "", val, &mut extra_json_paths);
    }
    if want_plugins && !extra_json_paths.is_empty() {
        raw_cache.extend(fetch_raw_batch(&client, endpoints, &owner, &repo, &branch, &extra_json_paths, MAX_REMOTE_JSON_BYTES).await);
    }

    let mut pending_skills: Vec<PendingSkill> = Vec::new();
    let mut plugins: Vec<SourcePlugin> = Vec::new();
    for (idx, d) in drafts.iter().enumerate() {
        if d.same_tree {
            let manifest_val = manifest_vals[idx].clone().unwrap_or(Value::Null);
            let mut version = d.version.clone();
            let mut description = d.description.clone();
            let mut author = d.author.clone();
            if version.is_empty() {
                version = manifest_val.get("version").and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
            }
            if description.is_empty() {
                description = manifest_val.get("description").and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
            }
            if author.is_empty() {
                author = parse_author(manifest_val.get("author"));
            }
            let skill_dirs = remote_resolve_skill_dirs(&tree, &d.plugin_dir, &manifest_val, &d.extra_skills);
            let commands_n = remote_count_markdown(&tree, &join_repo_path(&d.plugin_dir, "commands"));
            let agents_n = remote_count_markdown(&tree, &join_repo_path(&d.plugin_dir, "agents"));
            let placeholder = format!("<plugin:{}>", sanitize_name(&d.name));
            let hooks_n = if want_plugins { remote_plugin_hooks_count(&manifest_val, &raw_cache, &tree, &d.plugin_dir, &placeholder) } else { 0 };
            let mcp_n = if want_plugins { remote_plugin_mcp_count(&manifest_val, &raw_cache, &tree, &d.plugin_dir) } else { 0 };
            if want_skills {
                for sdir in &skill_dirs {
                    pending_skills.push(PendingSkill {
                        full_dir: sdir.clone(),
                        rel_dir: rel_from_plugin_root(&d.plugin_dir, sdir),
                        plugin: Some(d.name.clone()),
                        ecosystem: d.ecosystem.clone(),
                        remote_url: record.url.clone(),
                        remote_dir: sdir.clone(),
                    });
                }
            }
            plugins.push(SourcePlugin {
                name: d.name.clone(),
                version,
                description: description.chars().take(MAX_REMOTE_TEXT).collect(),
                author,
                entry_id: format!("{}::plugin::{}", record.id, sanitize_name(&d.name)),
                source_id: record.id.clone(),
                source_name: record.name.clone(),
                ecosystem: d.ecosystem.clone(),
                dir: String::new(),
                extra_skills: d.extra_skills.clone(),
                remote_url: Some(record.url.clone()),
                remote_path: if d.plugin_dir.is_empty() { None } else { Some(d.plugin_dir.clone()) },
                scoped_to_repo_root: d.scoped_to_repo_root,
                skills: skill_dirs.len() + commands_n + agents_n,
                hooks: hooks_n,
                mcp: mcp_n,
                installed: false,
            });
        } else {
            plugins.push(SourcePlugin {
                name: d.name.clone(),
                version: d.version.clone(),
                description: d.description.chars().take(MAX_REMOTE_TEXT).collect(),
                author: d.author.clone(),
                entry_id: format!("{}::plugin::{}", record.id, sanitize_name(&d.name)),
                source_id: record.id.clone(),
                source_name: record.name.clone(),
                ecosystem: d.ecosystem.clone(),
                dir: String::new(),
                extra_skills: d.extra_skills.clone(),
                remote_url: d.external_url.clone(),
                remote_path: d.external_path.clone(),
                scoped_to_repo_root: false,
                skills: d.extra_skills.len(),
                hooks: 0,
                mcp: 0,
                installed: false,
            });
        }
    }

    // Standalone plugin manifest at the repository root.
    if plugins.is_empty() {
        if let Some(val) = &root_manifest_val {
            let meta_name = val.get("name").and_then(|n| n.as_str()).map(str::trim).filter(|n| !n.is_empty()).unwrap_or(record.name.as_str());
            let plugin_name = sanitize_name(meta_name);
            let version = val.get("version").and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
            let description = val.get("description").and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
            let author = parse_author(val.get("author"));
            let skill_dirs = remote_resolve_skill_dirs(&tree, "", val, &[]);
            let commands_n = remote_count_markdown(&tree, "commands");
            let agents_n = remote_count_markdown(&tree, "agents");
            let placeholder = format!("<plugin:{}>", sanitize_name(&record.name));
            let hooks_n = if want_plugins { remote_plugin_hooks_count(val, &raw_cache, &tree, "", &placeholder) } else { 0 };
            let mcp_n = if want_plugins { remote_plugin_mcp_count(val, &raw_cache, &tree, "") } else { 0 };
            if want_skills {
                for sdir in &skill_dirs {
                    pending_skills.push(PendingSkill {
                        full_dir: sdir.clone(),
                        rel_dir: if sdir.is_empty() { ".".to_string() } else { sdir.clone() },
                        plugin: Some(plugin_name.clone()),
                        ecosystem: source_eco.clone(),
                        remote_url: record.url.clone(),
                        remote_dir: sdir.clone(),
                    });
                }
            }
            plugins.push(SourcePlugin {
                name: plugin_name.clone(),
                version,
                description: description.chars().take(MAX_REMOTE_TEXT).collect(),
                author,
                entry_id: format!("{}::plugin::{}", record.id, plugin_name),
                source_id: record.id.clone(),
                source_name: record.name.clone(),
                ecosystem: source_eco.clone(),
                dir: String::new(),
                extra_skills: Vec::new(),
                remote_url: Some(record.url.clone()),
                remote_path: None,
                scoped_to_repo_root: false,
                skills: skill_dirs.len() + commands_n + agents_n,
                hooks: hooks_n,
                mcp: mcp_n,
                installed: false,
            });
        }
    }

    // Repository-wide skill scan, skipping directories already linked to plugins.
    if want_skills {
        let mut seen_dirs: HashSet<String> = pending_skills.iter().map(|p| p.full_dir.clone()).collect();
        for dir in remote_repo_skill_dirs(&tree) {
            if !seen_dirs.insert(dir.clone()) {
                continue;
            }
            pending_skills.push(PendingSkill {
                full_dir: dir.clone(),
                rel_dir: if dir.is_empty() { ".".to_string() } else { dir.clone() },
                plugin: None,
                ecosystem: source_eco.clone(),
                remote_url: record.url.clone(),
                remote_dir: dir,
            });
        }
    }
    if pending_skills.len() > MAX_REMOTE_SKILLS {
        pending_skills.truncate(MAX_REMOTE_SKILLS);
        warnings.push(format!("repository has more than {MAX_REMOTE_SKILLS} skills; only the first {MAX_REMOTE_SKILLS} are listed"));
    }
    if plugins.len() > MAX_REMOTE_PLUGINS {
        plugins.truncate(MAX_REMOTE_PLUGINS);
        warnings.push(format!("repository has more than {MAX_REMOTE_PLUGINS} plugins; only the first {MAX_REMOTE_PLUGINS} are listed"));
    }

    let skill_md_paths: Vec<String> = pending_skills.iter().map(|p| join_repo_path(&p.full_dir, "SKILL.md")).collect();
    if !skill_md_paths.is_empty() {
        raw_cache.extend(fetch_raw_batch(&client, endpoints, &owner, &repo, &branch, &skill_md_paths, MAX_REMOTE_SKILL_MD_BYTES).await);
    }
    let mut skills: Vec<SourceSkill> = Vec::new();
    for p in pending_skills {
        let md_path = join_repo_path(&p.full_dir, "SKILL.md");
        let Some(Ok(bytes)) = raw_cache.get(&md_path) else { continue };
        let content = decode(bytes, None).map_or_else(|_| String::from_utf8_lossy(bytes), |(text, _)| text);
        let fallback = p.full_dir.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("skill");
        let (name, description) = tea_context::prompt::parse_skill_md(&content, fallback);
        let description: String = description.chars().take(MAX_REMOTE_TEXT).collect();
        let entry_id = match &p.plugin {
            Some(plugin) => format!("{}::{}::{}", record.id, sanitize_name(plugin), p.rel_dir),
            None => format!("{}::{}", record.id, p.rel_dir),
        };
        let root_skill = p.plugin.is_none() && p.full_dir.is_empty();
        skills.push(SourceSkill {
            name,
            description,
            entry_id,
            source_id: record.id.clone(),
            source_name: record.name.clone(),
            ecosystem: p.ecosystem,
            dir: String::new(),
            rel_dir: p.rel_dir,
            plugin: p.plugin,
            root_skill,
            remote_url: Some(p.remote_url),
            remote_dir: Some(p.remote_dir),
            installed: false,
        });
    }

    skills.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.entry_id.cmp(&b.entry_id)));
    skills.dedup_by(|a, b| a.entry_id == b.entry_id);
    plugins.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.entry_id.cmp(&b.entry_id)));
    plugins.dedup_by(|a, b| a.entry_id == b.entry_id);

    let (kind, eco_detected) = if let Some((k, e)) = marketplace_kind {
        (k.to_string(), remote_ecosystem_from_file(e, &source_eco))
    } else if tree.has_file(".claude-plugin/plugin.json") {
        ("plugin".to_string(), "claude".to_string())
    } else if tree.has_file(".codex-plugin/plugin.json") {
        ("plugin".to_string(), "codex".to_string())
    } else if tree.has_file(".cursor-plugin/plugin.json") {
        ("plugin".to_string(), remote_ecosystem_from_file("cursor", &source_eco))
    } else if tree.has_file("plugin.json") {
        ("plugin".to_string(), source_eco.clone())
    } else if !skills.is_empty() || tree.blobs.iter().any(|b| !b.symlink && (b.path == "SKILL.md" || b.path.ends_with("/SKILL.md"))) {
        ("skills".to_string(), source_eco.clone())
    } else {
        ("unknown".to_string(), source_eco.clone())
    };
    let ecosystem = if eco_detected == "generic" && source_eco != "generic" { source_eco.clone() } else { eco_detected };
    if warnings.len() > MAX_REMOTE_WARNINGS {
        warnings.truncate(MAX_REMOTE_WARNINGS);
    }
    // Metadata caches are scope-specific: only keep what this scope surfaces.
    if !want_skills {
        skills.clear();
    }
    if !want_plugins {
        plugins.clear();
    }
    Ok(RemoteMetaCache { url: record.url.clone(), fetched_at: now_secs(), branch, kind, ecosystem, skills, plugins, warnings })
}

fn fetch_remote_catalog_with(record: &SourceRecord, scope: &str, endpoints: &GitHubEndpoints) -> Result<RemoteMetaCache, String> {
    let record = record.clone();
    let scope = scope.to_string();
    let endpoints = endpoints.clone();
    std::thread::spawn(move || -> Result<RemoteMetaCache, String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(fetch_remote_catalog_async(&record, &scope, &endpoints))
    })
    .join()
    .map_err(|_| "remote metadata thread panicked".to_string())?
}

fn remote_cache() -> &'static Mutex<HashMap<String, RemoteMetaCache>> {
    static CACHE: OnceLock<Mutex<HashMap<String, RemoteMetaCache>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remote_mem_key(rec: &SourceRecord) -> String {
    format!("{}|{}|{}", rec.scope, rec.id, rec.url)
}

fn read_remote_disk_cache(config_dir: &Path, rec: &SourceRecord) -> Option<RemoteMetaCache> {
    let raw = std::fs::read_to_string(remote_meta_path(config_dir, &rec.scope, &rec.id)).ok()?;
    let cache: RemoteMetaCache = serde_json::from_str(&raw).ok()?;
    if cache.url != rec.url {
        return None;
    }
    Some(cache)
}

fn write_remote_disk_cache(config_dir: &Path, rec: &SourceRecord, cache: &RemoteMetaCache) {
    if let Ok(json) = serde_json::to_string_pretty(cache) {
        let _ = write_atomic(&remote_meta_path(config_dir, &rec.scope, &rec.id), json.as_bytes());
    }
}

/// Load the metadata catalog of a remote source: fresh memory cache → fresh
/// disk cache → GitHub API fetch (bounded, small metadata only). When a
/// non-forced refresh fails and a stale disk cache exists, the stale metadata
/// is returned with a warning.
fn remote_catalog_for(config_dir: &Path, rec: &SourceRecord, force: bool) -> Result<RemoteMetaCache, String> {
    let key = remote_mem_key(rec);
    let now = now_secs();
    if !force {
        {
            let cache = remote_cache().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = cache.get(&key) {
                if hit.url == rec.url && now.saturating_sub(hit.fetched_at) < REMOTE_META_TTL_SECS {
                    return Ok(hit.clone());
                }
            }
        }
        if let Some(disk) = read_remote_disk_cache(config_dir, rec) {
            if now.saturating_sub(disk.fetched_at) < REMOTE_META_TTL_SECS {
                remote_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key, disk.clone());
                return Ok(disk);
            }
        }
    }
    match fetch_remote_catalog_with(rec, &rec.scope, &GitHubEndpoints::resolve()) {
        Ok(mut cache) => {
            cache.url = rec.url.clone();
            cache.fetched_at = now;
            write_remote_disk_cache(config_dir, rec, &cache);
            remote_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key, cache.clone());
            Ok(cache)
        }
        Err(e) => {
            if !force {
                if let Some(mut stale) = read_remote_disk_cache(config_dir, rec) {
                    stale.warnings.push(format!("could not refresh remote metadata for `{}`: {e}; showing cached metadata", rec.name));
                    let mut mem = stale.clone();
                    mem.fetched_at = now.saturating_sub(REMOTE_META_TTL_SECS).saturating_add(REMOTE_RETRY_SECS);
                    remote_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key, mem);
                    return Ok(stale);
                }
            }
            Err(e)
        }
    }
}

#[derive(Debug, Clone)]
struct RemoteDownloadedFile {
    /// Path relative to the destination root (skill directory or plugin root).
    rel: String,
    bytes: Vec<u8>,
}

/// Source-verification callback for plugin downloads: receives the downloaded
/// `(relative path, bytes)` pairs and returns the verified tree digest, or an
/// error to abort the install before anything is staged.
pub type PluginSourceVerifier<'a> = &'a dyn Fn(&[(String, Vec<u8>)]) -> Result<String, String>;

/// Options for downloading a remote plugin's files.
///
/// `git_ref` pins the download to a tag/branch/commit (`None` = repository
/// default branch). `verify` runs on the calling thread after all files have
/// been downloaded and before anything is staged or installed; an `Err` aborts
/// the install with nothing written to Tea's store.
#[derive(Default, Clone, Copy)]
struct RemotePluginDownloadOptions<'a> {
    git_ref: Option<&'a str>,
    verify: Option<PluginSourceVerifier<'a>>,
}

async fn download_remote_skill_files_async(
    owner: String,
    repo: String,
    skill_dir: String,
    root_skill: bool,
    endpoints: GitHubEndpoints,
) -> Result<Vec<RemoteDownloadedFile>, String> {
    let client = http_client_for(&endpoints)?;
    let (branch, tree) = fetch_remote_tree_async(&client, &endpoints, &owner, &repo).await?;
    let prefix = skill_dir.trim_matches('/').to_string();
    let skill_md = join_repo_path(&prefix, "SKILL.md");
    if !tree.has_file(&skill_md) {
        return Err(format!("skill directory has no SKILL.md in {owner}/{repo}: {}", if prefix.is_empty() { "." } else { prefix.as_str() }));
    }
    let mut known_bytes: u64 = tree.blobs.iter().find(|b| b.path == skill_md).and_then(|b| b.size).unwrap_or(0);
    let mut selected: Vec<(String, String)> = vec![(skill_md.clone(), "SKILL.md".to_string())];
    for blob in tree.blobs_under(&prefix) {
        let rel = if prefix.is_empty() { blob.path.clone() } else { blob.path.strip_prefix(&format!("{prefix}/")).unwrap_or("").to_string() };
        if rel.is_empty() || rel == "SKILL.md" {
            continue;
        }
        if rel.split('/').any(|c| c.starts_with('.')) {
            continue;
        }
        if blob.symlink {
            if rel.contains('/') {
                return Err(format!("skill contains a symlink (not allowed): {}", blob.path));
            }
            continue;
        }
        if root_skill {
            let first = rel.split('/').next().unwrap_or("");
            if rel.contains('/') {
                if !COMPANION_DIRS.contains(&first) {
                    continue;
                }
            } else if !rel.to_ascii_lowercase().ends_with(".md") {
                continue;
            }
        }
        known_bytes = known_bytes.saturating_add(blob.size.unwrap_or(0));
        selected.push((blob.path.clone(), rel));
    }
    if selected.len() > MAX_SKILL_FILES || known_bytes > MAX_SKILL_BYTES {
        return Err(format!("skill is too large (max {MAX_SKILL_FILES} files / {} MiB)", MAX_SKILL_BYTES / (1024 * 1024)));
    }
    let paths: Vec<String> = selected.iter().map(|(full, _)| full.clone()).collect();
    let fetched = fetch_raw_batch(&client, &endpoints, &owner, &repo, &branch, &paths, MAX_SKILL_BYTES as usize).await;
    let mut out: Vec<RemoteDownloadedFile> = Vec::new();
    let mut total: u64 = 0;
    for (full, rel) in selected {
        match fetched.get(&full) {
            Some(Ok(bytes)) => {
                total += bytes.len() as u64;
                if total > MAX_SKILL_BYTES {
                    return Err(format!("skill is too large (max {MAX_SKILL_FILES} files / {} MiB)", MAX_SKILL_BYTES / (1024 * 1024)));
                }
                out.push(RemoteDownloadedFile { rel, bytes: bytes.clone() });
            }
            Some(Err(e)) => return Err(format!("download `{full}` failed: {e}")),
            None => return Err(format!("download `{full}` failed: missing response")),
        }
    }
    Ok(out)
}

fn download_remote_skill_files(
    owner: &str,
    repo: &str,
    skill_dir: &str,
    root_skill: bool,
    endpoints: &GitHubEndpoints,
) -> Result<Vec<RemoteDownloadedFile>, String> {
    let owner = owner.to_string();
    let repo = repo.to_string();
    let skill_dir = skill_dir.to_string();
    let endpoints = endpoints.clone();
    std::thread::spawn(move || -> Result<Vec<RemoteDownloadedFile>, String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(download_remote_skill_files_async(owner, repo, skill_dir, root_skill, endpoints))
    })
    .join()
    .map_err(|_| "remote download thread panicked".to_string())?
}

/// True when a downloaded repository-relative path is safe to join under a
/// staging directory on every platform. Git repositories on Linux can contain
/// file names with backslashes (`a\..\..\evil.txt`) or drive/UNC prefixes
/// (`D:/evil.txt`); on Windows those are traversal or absolute paths. Reject
/// anything that is not a plain relative path of `Normal` components.
fn safe_download_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\\') || rel.contains(':') || rel.starts_with('/') {
        return false;
    }
    if rel.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return false;
    }
    let p = Path::new(rel);
    !p.is_absolute() && p.components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Download only the selected skill's files and install them into
/// `<config_dir>/skills/<name>/`.
fn install_remote_skill_with(config_dir: &Path, skill: &SourceSkill, remote_url: &str, name: &str, endpoints: &GitHubEndpoints) -> Result<PathBuf, String> {
    let (owner, repo) = github_owner_repo(remote_url).ok_or_else(|| format!("only GitHub repositories can be downloaded without git: {remote_url}"))?;
    let skill_dir = skill.remote_dir.clone().unwrap_or_else(|| if skill.rel_dir == "." { String::new() } else { skill.rel_dir.clone() });
    let files = download_remote_skill_files(&owner, &repo, &skill_dir, skill.root_skill, endpoints)?;
    let skills_root = config_dir.join("skills");
    let staging = skills_root.join(tmp_dir_name("tmp-skill"));
    let write_res: Result<(), String> = (|| {
        for f in &files {
            if !safe_download_rel_path(&f.rel) {
                return Err(format!("remote skill contains an unsafe path: {}", f.rel));
            }
            let target = staging.join(&f.rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            std::fs::write(&target, &f.bytes).map_err(|e| format!("write {}: {e}", target.display()))?;
        }
        if !staging.join("SKILL.md").is_file() {
            return Err("downloaded skill has no SKILL.md".into());
        }
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let dest = skills_root.join(name);
    if dest.exists() {
        if let Err(e) = std::fs::remove_dir_all(&dest) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!("replace {}: {e}", dest.display()));
        }
    }
    if let Err(e) = std::fs::rename(&staging, &dest) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("install to {}: {e}", dest.display()));
    }
    Ok(dest.join("SKILL.md"))
}

async fn download_remote_plugin_files_async(
    owner: String,
    repo: String,
    plugin_dir: String,
    scoped_to_repo_root: bool,
    extra_skills: Vec<String>,
    endpoints: GitHubEndpoints,
    git_ref: Option<String>,
) -> Result<Vec<RemoteDownloadedFile>, String> {
    let client = http_client_for(&endpoints)?;
    let (branch, tree) = fetch_remote_tree_async_at(&client, &endpoints, &owner, &repo, git_ref.as_deref()).await?;
    let mut prefix = plugin_dir.trim().trim_matches('/').trim_start_matches("./").trim_end_matches('/').to_string();
    if prefix == "." {
        prefix.clear();
    }
    if !tree.dir_exists(&prefix) {
        return Err(format!("plugin directory `{}` not found in {owner}/{repo}", if prefix.is_empty() { "." } else { prefix.as_str() }));
    }
    let mut selected: Vec<String> = Vec::new();
    if scoped_to_repo_root {
        let manifest_path = PLUGIN_MANIFEST_CANDIDATES.iter().map(|c| join_repo_path(&prefix, c)).find(|p| tree.has_file(p));
        let mut manifest_val = Value::Null;
        if let Some(mp) = &manifest_path {
            let fetched = fetch_raw_batch(&client, &endpoints, &owner, &repo, &branch, std::slice::from_ref(mp), MAX_REMOTE_JSON_BYTES).await;
            if let Some(Ok(bytes)) = fetched.get(mp) {
                manifest_val = serde_json::from_slice::<Value>(bytes).unwrap_or(Value::Null);
            }
        }
        let mut declared = string_or_list(manifest_val.get("skills"));
        declared.extend(extra_skills);
        let mut dirs: Vec<String> = Vec::new();
        for rel in &declared {
            remote_expand_skill_rel(&tree, &prefix, rel, &mut dirs);
        }
        if dirs.is_empty() {
            dirs = remote_default_plugin_skill_dirs(&tree, &prefix);
        }
        let mut seen_dirs: HashSet<String> = HashSet::new();
        dirs.retain(|d| seen_dirs.insert(d.clone()));
        let mut exact: HashSet<String> = HashSet::new();
        for c in PLUGIN_MANIFEST_CANDIDATES {
            let p = join_repo_path(&prefix, c);
            if tree.has_file(&p) {
                exact.insert(p);
            }
        }
        for c in [".mcp.json", "hooks/hooks.json"] {
            let p = join_repo_path(&prefix, c);
            if tree.has_file(&p) {
                exact.insert(p);
            }
        }
        for key in ["hooks", "mcpServers"] {
            if let Some(Value::String(rel)) = manifest_val.get(key) {
                if let Some(clean) = safe_rel(rel) {
                    let p = if clean == "." { prefix.clone() } else { join_repo_path(&prefix, clean) };
                    if tree.has_file(&p) {
                        exact.insert(p);
                    }
                }
            }
        }
        let runtime_dirs: Vec<String> = ["commands", "agents", "hooks", "hooks-handlers", "scripts", "core", "lib"]
            .iter()
            .map(|d| join_repo_path(&prefix, d))
            .filter(|p| !p.is_empty())
            .collect();
        for blob in &tree.blobs {
            if blob.symlink {
                continue;
            }
            let in_skill = dirs.iter().any(|d| !d.is_empty() && blob.path.starts_with(&format!("{d}/")));
            let in_runtime = runtime_dirs.iter().any(|d| blob.path.starts_with(&format!("{d}/")));
            if in_skill || in_runtime || exact.contains(&blob.path) {
                selected.push(blob.path.clone());
            }
        }
    } else {
        selected = tree.blobs_under(&prefix).into_iter().filter(|b| !b.symlink).map(|b| b.path.clone()).collect();
    }
    selected.sort();
    selected.dedup();
    if selected.is_empty() {
        return Err(format!("plugin has no downloadable files in {owner}/{repo}"));
    }
    if selected.len() > MAX_COPY_FILES {
        return Err(format!("too many files (max {MAX_COPY_FILES})"));
    }
    let selected_set: HashSet<String> = selected.iter().cloned().collect();
    let known_bytes: u64 = tree.blobs.iter().filter(|b| selected_set.contains(&b.path)).filter_map(|b| b.size).sum();
    if known_bytes > MAX_COPY_BYTES {
        return Err(format!("too large (max {} MiB)", MAX_COPY_BYTES / (1024 * 1024)));
    }
    let fetched = fetch_raw_batch(&client, &endpoints, &owner, &repo, &branch, &selected, MAX_COPY_BYTES as usize).await;
    let prefix_slash = if prefix.is_empty() { String::new() } else { format!("{prefix}/") };
    let mut out: Vec<RemoteDownloadedFile> = Vec::new();
    let mut total: u64 = 0;
    for full in selected {
        let rel = if prefix_slash.is_empty() { full.clone() } else { full.strip_prefix(&prefix_slash).unwrap_or("").to_string() };
        if rel.is_empty() {
            continue;
        }
        match fetched.get(&full) {
            Some(Ok(bytes)) => {
                total += bytes.len() as u64;
                if total > MAX_COPY_BYTES {
                    return Err(format!("too large (max {} MiB)", MAX_COPY_BYTES / (1024 * 1024)));
                }
                out.push(RemoteDownloadedFile { rel, bytes: bytes.clone() });
            }
            Some(Err(e)) => return Err(format!("download `{full}` failed: {e}")),
            None => return Err(format!("download `{full}` failed: missing response")),
        }
    }
    Ok(out)
}

fn download_remote_plugin_files(
    owner: &str,
    repo: &str,
    plugin_dir: &str,
    scoped_to_repo_root: bool,
    extra_skills: Vec<String>,
    endpoints: &GitHubEndpoints,
) -> Result<Vec<RemoteDownloadedFile>, String> {
    download_remote_plugin_files_at(owner, repo, plugin_dir, scoped_to_repo_root, extra_skills, endpoints, RemotePluginDownloadOptions::default())
}

fn download_remote_plugin_files_at(
    owner: &str,
    repo: &str,
    plugin_dir: &str,
    scoped_to_repo_root: bool,
    extra_skills: Vec<String>,
    endpoints: &GitHubEndpoints,
    opts: RemotePluginDownloadOptions<'_>,
) -> Result<Vec<RemoteDownloadedFile>, String> {
    let owner = owner.to_string();
    let repo = repo.to_string();
    let plugin_dir = plugin_dir.to_string();
    let endpoints = endpoints.clone();
    let git_ref = opts.git_ref.map(str::to_string);
    let mut files = std::thread::spawn(move || -> Result<Vec<RemoteDownloadedFile>, String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(download_remote_plugin_files_async(owner, repo, plugin_dir, scoped_to_repo_root, extra_skills, endpoints, git_ref))
    })
    .join()
    .map_err(|_| "remote download thread panicked".to_string())??;
    if let Some(verify) = opts.verify {
        let pairs: Vec<(String, Vec<u8>)> = files.into_iter().map(|f| (f.rel, f.bytes)).collect();
        verify(&pairs).map_err(|e| format!("plugin source verification failed: {e}"))?;
        files = pairs.into_iter().map(|(rel, bytes)| RemoteDownloadedFile { rel, bytes }).collect();
    }
    Ok(files)
}

/// Download only the selected plugin's files into a temporary folder and
/// convert them into Tea's plugin store, then remove the temporary folder.
fn install_remote_plugin_with(config_dir: &Path, plugin: &SourcePlugin, remote_url: &str, endpoints: &GitHubEndpoints) -> Result<PluginInfo, String> {
    let (owner, repo) = github_owner_repo(remote_url).ok_or_else(|| {
        format!("plugin `{}` lives in a non-GitHub repository (`{remote_url}`); only GitHub repositories can be downloaded without git", plugin.name)
    })?;
    let plugin_dir = plugin.remote_path.clone().unwrap_or_default();
    let files = download_remote_plugin_files(&owner, &repo, &plugin_dir, plugin.scoped_to_repo_root, plugin.extra_skills.clone(), endpoints)?;
    install_remote_plugin_files(config_dir, plugin, &files)
}

fn install_remote_plugin_with_at(
    config_dir: &Path,
    plugin: &SourcePlugin,
    remote_url: &str,
    endpoints: &GitHubEndpoints,
    opts: RemotePluginDownloadOptions<'_>,
) -> Result<PluginInfo, String> {
    let (owner, repo) = github_owner_repo(remote_url).ok_or_else(|| {
        format!("plugin `{}` lives in a non-GitHub repository (`{remote_url}`); only GitHub repositories can be downloaded without git", plugin.name)
    })?;
    let plugin_dir = plugin.remote_path.clone().unwrap_or_default();
    let files = download_remote_plugin_files_at(&owner, &repo, &plugin_dir, plugin.scoped_to_repo_root, plugin.extra_skills.clone(), endpoints, opts)?;
    install_remote_plugin_files(config_dir, plugin, &files)
}

/// Write already-downloaded (and optionally verified) plugin files into a
/// temporary folder, convert them into Tea's plugin store, then remove the folder.
fn install_remote_plugin_files(config_dir: &Path, plugin: &SourcePlugin, files: &[RemoteDownloadedFile]) -> Result<PluginInfo, String> {
    let tmp = config_dir.join("sources").join(tmp_dir_name("tmp-remote"));
    let _ = std::fs::remove_dir_all(&tmp);
    let res = (|| -> Result<PluginInfo, String> {
        if let Some(parent) = tmp.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        std::fs::create_dir_all(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        for f in files {
            let rel_path = Path::new(&f.rel);
            if rel_path.is_absolute() || !rel_path.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
                return Err(format!("unsafe downloaded path: {}", f.rel));
            }
            let target = tmp.join(rel_path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            std::fs::write(&target, &f.bytes).map_err(|e| format!("write {}: {e}", target.display()))?;
        }
        convert_plugin_install(config_dir, &tmp, &plugin.name, &plugin.extra_skills, plugin.scoped_to_repo_root)
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    res
}

// ------------------------------------------------------------------ layout detection

fn read_json(path: &Path) -> Option<Value> {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok())
}

fn any_skill_md(root: &Path) -> bool {
    let mut found = false;
    visit_skill_dirs(root, &mut |_| {
        found = true;
        false // stop at the first hit
    });
    found
}

/// Walk `root` recursively looking for directories that contain `SKILL.md`.
/// Hidden directories are visited (`.curated`, `.agents`, `.claude`, `.dsh` hold
/// skills) except `.git`; a skill directory is not descended into further.
fn visit_skill_dirs(root: &Path, f: &mut dyn FnMut(PathBuf) -> bool) {
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_SCAN_DIRS {
            return;
        }
        if dir.join("SKILL.md").is_file() {
            if !f(dir) {
                return;
            }
            continue;
        }
        if depth >= MAX_SCAN_DEPTH {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut kids: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
        kids.sort();
        kids.reverse(); // stack → visit in sorted order
        for kid in kids {
            let name = kid.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.is_empty() || matches!(name, ".git" | "node_modules" | "target" | "dist" | "build" | "__pycache__" | ".venv" | "venv") {
                continue;
            }
            if std::fs::symlink_metadata(&kid).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
                continue;
            }
            stack.push((kid, depth + 1));
        }
    }
}

fn detect_kind(root: &Path, ecosystem_hint: Option<&str>) -> (String, String) {
    let hint = normalize_ecosystem(ecosystem_hint).unwrap_or("generic");
    if root.join(".claude-plugin").join("marketplace.json").is_file() {
        return ("claude-marketplace".into(), "claude".into());
    }
    if root.join(".agents").join("plugins").join("marketplace.json").is_file() {
        return ("codex-marketplace".into(), "codex".into());
    }
    if root.join(".cursor-plugin").join("marketplace.json").is_file() {
        return ("codex-marketplace".into(), if hint == "generic" { "generic".into() } else { hint.into() });
    }
    if root.join(".claude-plugin").join("plugin.json").is_file() {
        return ("plugin".into(), "claude".into());
    }
    if root.join(".codex-plugin").join("plugin.json").is_file() {
        return ("plugin".into(), "codex".into());
    }
    if root.join(".cursor-plugin").join("plugin.json").is_file() {
        return ("plugin".into(), if hint == "generic" { "generic".into() } else { hint.into() });
    }
    if root.join("plugin.json").is_file() {
        return ("plugin".into(), hint.into());
    }
    if let Some(pkg) = read_json(&root.join("package.json")) {
        let keywords: Vec<String> =
            pkg.get("keywords").and_then(|k| k.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let name = pkg.get("name").and_then(|n| n.as_str()).unwrap_or("");
        if keywords.iter().any(|k| k.contains("dsh")) || name.starts_with("@deepseek-ai/") || pkg.get("cordis").is_some() {
            return ("dsh-plugin".into(), "deepseek".into());
        }
    }
    if any_skill_md(root) {
        return ("skills".into(), hint.into());
    }
    ("unknown".into(), hint.into())
}

// ------------------------------------------------------------------ plugin metadata (Claude / Codex / generic)

fn parse_author(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Object(o)) => o.get("name").and_then(|n| n.as_str()).unwrap_or("").trim().to_string(),
        _ => String::new(),
    }
}

fn string_or_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    }
}

fn safe_rel(rel: &str) -> Option<&str> {
    let raw = rel.trim();
    if raw == "." || raw == "./" || raw == "./." {
        return Some(".");
    }
    let clean = raw.trim_start_matches("./").trim_end_matches('/');
    if clean.is_empty() {
        return None;
    }
    let p = Path::new(clean);
    if p.is_absolute() || !p.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    Some(clean)
}

fn visit_skill_kids(sub: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(sub) else { return };
    let mut kids: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    kids.sort();
    for kid in kids {
        let hidden = kid.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false);
        if hidden {
            continue;
        }
        if kid.join("SKILL.md").is_file() {
            out.push(kid);
        } else if depth < 2 {
            visit_skill_kids(&kid, depth + 1, out);
        }
    }
}

/// Collect every directory containing `SKILL.md` under `dir/skills` (≤ 2 levels deep).
fn default_plugin_skill_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let skills_root = dir.join("skills");
    if skills_root.is_dir() {
        visit_skill_kids(&skills_root, 0, &mut out);
    }
    out
}

fn expand_skill_rel(dir: &Path, rel: &str, out: &mut Vec<PathBuf>) {
    let Some(clean) = safe_rel(rel) else { return };
    let p = dir.join(clean);
    if p.join("SKILL.md").is_file() {
        out.push(p);
    } else if p.is_dir() {
        let mut kids: Vec<PathBuf> = std::fs::read_dir(&p).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
        kids.sort();
        for kid in kids {
            if kid.join("SKILL.md").is_file() {
                out.push(kid);
            }
        }
    }
}

struct PluginMeta {
    name: String,
    version: String,
    description: String,
    author: String,
    skill_dirs: Vec<PathBuf>,
    commands: Vec<(String, String)>,
    agents: Vec<(String, String)>,
    hooks: Vec<PluginHook>,
    mcp: Vec<Value>,
}

const PLUGIN_MANIFEST_CANDIDATES: &[&str] = &[".claude-plugin/plugin.json", ".codex-plugin/plugin.json", ".cursor-plugin/plugin.json", "plugin.json"];

fn find_plugin_manifest(dir: &Path) -> Option<PathBuf> {
    PLUGIN_MANIFEST_CANDIDATES.iter().map(|rel| dir.join(rel)).find(|p| p.is_file())
}

/// External-format plugin manifest (Claude Code / Codex / Cursor) — i.e. one that does
/// NOT live at `plugin.json` in the root (which would be a native Tea plugin).
pub(crate) fn find_external_manifest(dir: &Path) -> Option<PathBuf> {
    [".claude-plugin/plugin.json", ".codex-plugin/plugin.json", ".cursor-plugin/plugin.json"].iter().map(|rel| dir.join(rel)).find(|p| p.is_file())
}

fn read_markdown_dir(dir: &Path) -> Vec<(String, String)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("md")).unwrap_or(false))
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|p| {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let content = read_text(&p).ok()?;
            if stem.is_empty() {
                None
            } else {
                Some((stem, content))
            }
        })
        .collect()
}

fn read_plugin_meta(dir: &Path, name_hint: &str, extra_skills: &[String], final_plugin_root: &str) -> PluginMeta {
    let manifest_path = find_plugin_manifest(dir);
    let manifest = manifest_path.as_ref().and_then(|p| read_json(p)).unwrap_or(Value::Null);

    let name = manifest.get("name").and_then(|n| n.as_str()).map(str::trim).filter(|n| !n.is_empty()).unwrap_or(name_hint).to_string();
    let version = manifest.get("version").and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
    let description = manifest.get("description").and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
    let author = parse_author(manifest.get("author"));

    // Skill directories: explicit manifest `skills` + marketplace entry `skills`, else `skills/**`.
    let mut declared = string_or_list(manifest.get("skills"));
    declared.extend(extra_skills.iter().cloned());
    let mut skill_dirs: Vec<PathBuf> = Vec::new();
    for rel in &declared {
        expand_skill_rel(dir, rel, &mut skill_dirs);
    }
    if skill_dirs.is_empty() {
        skill_dirs = default_plugin_skill_dirs(dir);
    }
    let mut seen = std::collections::HashSet::new();
    skill_dirs.retain(|p| seen.insert(p.clone()));

    // Commands and agents (Claude Code markdown files) → converted into skills at install time.
    let commands = read_markdown_dir(&dir.join("commands"));
    let agents = read_markdown_dir(&dir.join("agents"));

    // Hooks: inline manifest object, manifest path string, or `hooks/hooks.json`.
    let mut hooks: Vec<PluginHook> = Vec::new();
    let mut parsed_hooks = false;
    if let Some(h) = manifest.get("hooks") {
        match h {
            Value::String(rel) => {
                if let Some(clean) = safe_rel(rel) {
                    if let Some(doc) = read_json(&dir.join(clean)) {
                        hooks = parse_hooks_doc(&doc, final_plugin_root);
                        parsed_hooks = true;
                    }
                }
            }
            Value::Object(_) => {
                hooks = parse_hooks_doc(h, final_plugin_root);
                parsed_hooks = true;
            }
            _ => {}
        }
    }
    if !parsed_hooks {
        if let Some(doc) = read_json(&dir.join("hooks").join("hooks.json")) {
            hooks = parse_hooks_doc(&doc, final_plugin_root);
        }
    }

    // A Claude marketplace entry can omit its manifest and provide only hooks/hooks.json.
    if manifest_path.as_ref().is_none_or(|p| p.ends_with(".claude-plugin/plugin.json")) {
        for hook in &mut hooks {
            hook.claude_code = true;
        }
    }

    // MCP servers: inline manifest `mcpServers` object / path string, or `.mcp.json`.
    let mut mcp: Vec<Value> = Vec::new();
    let mut parsed_mcp = false;
    if let Some(m) = manifest.get("mcpServers") {
        match m {
            Value::String(rel) => {
                if let Some(clean) = safe_rel(rel) {
                    if let Some(doc) = read_json(&dir.join(clean)) {
                        mcp = parse_mcp_doc(&doc);
                        parsed_mcp = true;
                    }
                }
            }
            Value::Object(_) => {
                mcp = parse_mcp_doc(m);
                parsed_mcp = true;
            }
            _ => {}
        }
    }
    if !parsed_mcp {
        if let Some(doc) = read_json(&dir.join(".mcp.json")) {
            mcp = parse_mcp_doc(&doc);
        }
    }

    PluginMeta { name, version, description, author, skill_dirs, commands, agents, hooks, mcp }
}

/// Map a Claude Code tool matcher (e.g. `Bash`, `Bash|Write`, `*`) onto Tea tool names.
fn map_matcher(raw: &str) -> Option<String> {
    let m = raw.trim();
    if m.is_empty() || m == "*" || m == ".*" {
        return None;
    }
    let parts: Vec<&str> = m.split(['|', ',']).map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.len() == 1 {
        let name = map_tool_name(parts[0]);
        if name.contains('*') || name == "*" {
            None
        } else {
            Some(name)
        }
    } else {
        // A matcher listing several concrete tools cannot be expressed as a single Tea
        // glob without brace support: run the hook for all tools (the hook itself can
        // inspect TEA_TOOL_NAME).
        None
    }
}

fn map_tool_name(name: &str) -> String {
    let mapped = match name {
        "Bash" => "shell",
        "Read" => "read",
        "Write" => "write",
        "Edit" | "MultiEdit" | "NotebookEdit" => "edit",
        "Glob" => "glob",
        "Grep" => "grep",
        "WebFetch" | "WebSearch" => "web_fetch",
        "Task" | "Agent" => "subagent",
        _ => "",
    };
    if mapped.is_empty() {
        name.to_string()
    } else {
        mapped.to_string()
    }
}

fn substitute_plugin_root(command: &str, plugin_root: &str) -> String {
    let root = plugin_root.replace('\\', "/");
    let mut out = command.to_string();
    for token in ["${CLAUDE_PLUGIN_ROOT}", "$CLAUDE_PLUGIN_ROOT", "${CODEX_PLUGIN_ROOT}", "$CODEX_PLUGIN_ROOT", "${CURSOR_PLUGIN_ROOT}", "$CURSOR_PLUGIN_ROOT"]
    {
        out = out.replace(token, &root);
    }
    out
}

/// Parse a Claude Code / Codex `hooks.json` document (or inline manifest `hooks` object)
/// into Tea [`PluginHook`]s. Only `PreToolUse` → `pre_tool`, `PostToolUse` →
/// `post_tool` and `Stop` → `turn_end` are supported; other events are skipped.
fn parse_hooks_doc(doc: &Value, plugin_root: &str) -> Vec<PluginHook> {
    let map = doc.get("hooks").and_then(|h| h.as_object()).or_else(|| doc.as_object());
    let Some(map) = map else { return Vec::new() };
    let mut out = Vec::new();
    for (event, groups) in map {
        let tea_event = match event.as_str() {
            "PreToolUse" => "pre_tool",
            "PostToolUse" => "post_tool",
            "Stop" => "turn_end",
            _ => continue,
        };
        let Some(arr) = groups.as_array() else { continue };
        for group in arr {
            // Group-level matcher (pre_tool / post_tool only).
            let matcher = if tea_event == "turn_end" { None } else { group.get("matcher").and_then(|m| m.as_str()).and_then(map_matcher) };
            let mut handlers: Vec<Value> = group.get("hooks").and_then(|h| h.as_array()).cloned().unwrap_or_default();
            // Tolerate a flat `{ "type": "command", "command": "…" }` group without nested hooks.
            if handlers.is_empty() && group.get("command").is_some() {
                handlers.push(group.clone());
            }
            for h in handlers {
                let kind = h.get("type").and_then(|t| t.as_str()).unwrap_or("command");
                if !kind.eq_ignore_ascii_case("command") {
                    continue;
                }
                let raw_cmd = h.get("command").and_then(|c| c.as_str()).map(str::trim).unwrap_or("");
                if raw_cmd.is_empty() {
                    continue;
                }
                let command = substitute_plugin_root(raw_cmd, plugin_root);
                let timeout_ms = h.get("timeout").and_then(|t| t.as_u64()).map(|secs| secs.saturating_mul(1000).clamp(1000, 300_000));
                out.push(PluginHook {
                    event: tea_event.to_string(),
                    claude_code: false,
                    command,
                    matcher: if tea_event == "turn_end" { None } else { matcher.clone() },
                    timeout_ms,
                });
            }
        }
    }
    out
}

/// Parse `.mcp.json` / `mcpServers` (either `{ "mcpServers": {...} }` or a direct map) into
/// Tea plugin MCP entries (`{name, command, args, env}` or `{name, url}`).
fn parse_mcp_doc(doc: &Value) -> Vec<Value> {
    let map = doc.get("mcpServers").and_then(|m| m.as_object()).or_else(|| doc.as_object());
    let Some(map) = map else { return Vec::new() };
    let mut out = Vec::new();
    for (name, cfg) in map {
        let Some(cfg) = cfg.as_object() else { continue };
        if cfg.get("disabled").and_then(|d| d.as_bool()) == Some(true) {
            continue;
        }
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let command = cfg.get("command").and_then(|c| c.as_str()).map(str::trim).filter(|c| !c.is_empty());
        let url = cfg.get("url").and_then(|u| u.as_str()).map(str::trim).filter(|u| !u.is_empty());
        let mut entry = serde_json::Map::new();
        entry.insert("name".into(), json!(name));
        match (command, url) {
            (Some(cmd), _) => {
                entry.insert("command".into(), json!(cmd));
                let args: Vec<String> =
                    cfg.get("args").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
                if !args.is_empty() {
                    entry.insert("args".into(), json!(args));
                }
                if let Some(env) = cfg.get("env").and_then(|e| e.as_object()) {
                    let env: BTreeMap<String, String> = env.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect();
                    if !env.is_empty() {
                        entry.insert("env".into(), serde_json::to_value(env).unwrap_or(Value::Null));
                    }
                }
            }
            (None, Some(u)) => {
                entry.insert("url".into(), json!(u));
            }
            (None, None) => continue,
        }
        out.push(Value::Object(entry));
    }
    out
}

// ------------------------------------------------------------------ catalog scanning

fn parse_marketplace_root(rel: &str) -> Option<(&'static str, &'static str)> {
    match rel {
        ".claude-plugin/marketplace.json" => Some(("claude-marketplace", "claude")),
        ".agents/plugins/marketplace.json" => Some(("codex-marketplace", "codex")),
        ".cursor-plugin/marketplace.json" => Some(("codex-marketplace", "generic")),
        _ => None,
    }
}

fn rel_dir_string(root: &Path, dir: &Path) -> String {
    match dir.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
        Ok(rel) => normalize_rel_path(rel),
        Err(_) => ".".to_string(),
    }
}

/// Separator-insensitive path key for deduplicating the same directory reached
/// through different joins (manifest relative path vs directory walk).
fn path_key(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string()
}

fn is_same_or_inside(parent: &Path, child: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string();
        if cfg!(windows) {
            s.to_ascii_lowercase()
        } else {
            s
        }
    };
    let p = norm(parent);
    let c = norm(child);
    c == p || c.starts_with(&format!("{p}/"))
}

fn scan_source(record: &SourceRecord) -> (Vec<SourcePlugin>, Vec<SourceSkill>, Vec<String>) {
    let mut plugins: Vec<SourcePlugin> = Vec::new();
    let mut skills: Vec<SourceSkill> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let root = PathBuf::from(&record.path);
    if !root.is_dir() {
        warnings.push(format!("source `{}` directory is missing: {}", record.name, record.path));
        return (plugins, skills, warnings);
    }
    let installed_skill_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let source_eco = if record.ecosystem.is_empty() { "generic".to_string() } else { record.ecosystem.clone() };

    // 1) Plugins from marketplace manifests.
    for rel in [".claude-plugin/marketplace.json", ".agents/plugins/marketplace.json", ".cursor-plugin/marketplace.json"] {
        let path = root.join(rel);
        let Some(doc) = read_json(&path) else { continue };
        let Some((_kind, eco_from_file)) = parse_marketplace_root(rel) else { continue };
        let entries = doc.get("plugins").and_then(|p| p.as_array()).cloned().unwrap_or_default();
        for entry in entries {
            let Some(obj) = entry.as_object() else { continue };
            let name = obj.get("name").and_then(|n| n.as_str()).map(str::trim).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let mut description = obj.get("description").and_then(|d| d.as_str()).map(str::trim).unwrap_or("").to_string();
            let mut version = obj.get("version").and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
            let mut author = parse_author(obj.get("author"));
            let extra_skills = string_or_list(obj.get("skills"));
            let ecosystem = if eco_from_file != "generic" { eco_from_file.to_string() } else { source_eco.clone() };

            // Resolve the plugin source: relative path inside this repo, or another git repo.
            let src = obj.get("source");
            let (local_dir, remote_url, remote_path): (Option<PathBuf>, Option<String>, Option<String>) = match src {
                Some(Value::String(s)) => match safe_rel(s) {
                    Some(clean) => {
                        let dir = if clean == "." { root.clone() } else { root.join(clean) };
                        if dir.is_dir() {
                            (Some(dir), None, None)
                        } else {
                            warnings.push(format!("plugin `{name}`: source path `{s}` not found"));
                            continue;
                        }
                    }
                    None => {
                        warnings.push(format!("plugin `{name}`: unsafe source path `{s}`"));
                        continue;
                    }
                },
                Some(Value::Object(o)) => {
                    let kind = o.get("source").and_then(|s| s.as_str()).unwrap_or("");
                    let path = o
                        .get("path")
                        .and_then(|p| p.as_str())
                        .map(|p| p.trim().trim_start_matches("./").trim_end_matches('/').to_string())
                        .filter(|p| !p.is_empty());
                    if kind == "local" {
                        // Codex marketplace entries: `{"source":"local","path":"./plugins/<name>"}`
                        // resolves to a directory inside this repository.
                        let dir = match &path {
                            Some(p) => root.join(p),
                            None => root.clone(),
                        };
                        if dir.is_dir() {
                            (Some(dir), None, None)
                        } else {
                            warnings.push(format!("plugin `{name}`: path `{}` not found in source", path.unwrap_or_default()));
                            continue;
                        }
                    } else if kind == "github" {
                        match o.get("repo").and_then(|r| r.as_str()) {
                            Some(repo) if !repo.trim().is_empty() => (None, Some(format!("https://github.com/{}.git", repo.trim())), path),
                            _ => {
                                warnings.push(format!("plugin `{name}`: github source without repo"));
                                continue;
                            }
                        }
                    } else if let Some(url) = o.get("url").and_then(|u| u.as_str()) {
                        if same_repo(url, &record.url) {
                            let dir = match &path {
                                Some(p) => root.join(p),
                                None => root.clone(),
                            };
                            if dir.is_dir() {
                                (Some(dir), None, None)
                            } else {
                                warnings.push(format!("plugin `{name}`: path `{}` not found in source", path.unwrap_or_default()));
                                continue;
                            }
                        } else {
                            (None, Some(url.to_string()), path)
                        }
                    } else {
                        warnings.push(format!("plugin `{name}`: unsupported source object"));
                        continue;
                    }
                }
                _ => {
                    warnings.push(format!("plugin `{name}`: missing source"));
                    continue;
                }
            };

            let scoped_to_repo_root = local_dir.as_ref().map(|d| is_same_or_inside(&root, d) && *d == root && !extra_skills.is_empty()).unwrap_or(false);
            let mut plugin_skills: Vec<SourceSkill> = Vec::new();
            let (skills_n, hooks_n, mcp_n) = if let Some(dir) = &local_dir {
                let final_root = format!("<plugin:{}>", sanitize_name(name));
                let meta = read_plugin_meta(dir, name, &extra_skills, &final_root);
                if version.is_empty() {
                    version = meta.version.clone();
                }
                if description.is_empty() {
                    description = meta.description.clone();
                }
                if author.is_empty() {
                    author = meta.author.clone();
                }
                // Skills from this plugin.
                for sdir in &meta.skill_dirs {
                    let rel_s = rel_dir_string(dir, sdir);
                    let Some((sname, sdesc)) = read_skill_dir(sdir) else { continue };
                    let entry_id = format!("{}::{}::{}", record.id, sanitize_name(name), rel_s);
                    plugin_skills.push(SourceSkill {
                        name: sname,
                        description: sdesc,
                        entry_id,
                        source_id: record.id.clone(),
                        source_name: record.name.clone(),
                        ecosystem: ecosystem.clone(),
                        dir: sdir.display().to_string(),
                        rel_dir: rel_s,
                        plugin: Some(name.to_string()),
                        root_skill: false,
                        remote_url: None,
                        remote_dir: None,
                        installed: installed_skill_names.contains(&sname_for_marker(sdir)),
                    });
                }
                (meta.skill_dirs.len() + meta.commands.len() + meta.agents.len(), meta.hooks.len(), meta.mcp.len())
            } else {
                (extra_skills.len(), 0, 0)
            };
            let entry_id = format!("{}::plugin::{}", record.id, sanitize_name(name));
            let dir_str = local_dir.as_ref().map(|d| d.display().to_string()).unwrap_or_default();
            plugins.push(SourcePlugin {
                name: name.to_string(),
                version,
                description,
                author,
                entry_id: entry_id.clone(),
                source_id: record.id.clone(),
                source_name: record.name.clone(),
                ecosystem: ecosystem.clone(),
                dir: dir_str,
                extra_skills: extra_skills.clone(),
                remote_url,
                remote_path,
                scoped_to_repo_root,
                skills: skills_n,
                hooks: hooks_n,
                mcp: mcp_n,
                installed: false,
            });
            skills.extend(plugin_skills);
        }
    }

    // 2) Standalone plugin manifest at the repository root (no marketplace entries).
    if plugins.is_empty() {
        if let Some(manifest_path) = find_plugin_manifest(&root) {
            // A root `plugin.json` belonging to a Tea plugin also counts.
            let _ = manifest_path;
            let final_root = format!("<plugin:{}>", sanitize_name(&record.name));
            let meta = read_plugin_meta(&root, &record.name, &[], &final_root);
            let plugin_name = sanitize_name(&meta.name);
            let mut plugin_skills = Vec::new();
            for sdir in &meta.skill_dirs {
                let rel_s = rel_dir_string(&root, sdir);
                let Some((sname, sdesc)) = read_skill_dir(sdir) else { continue };
                plugin_skills.push(SourceSkill {
                    name: sname,
                    description: sdesc,
                    entry_id: format!("{}::{}::{}", record.id, plugin_name, rel_s),
                    source_id: record.id.clone(),
                    source_name: record.name.clone(),
                    ecosystem: source_eco.clone(),
                    dir: sdir.display().to_string(),
                    rel_dir: rel_s,
                    plugin: Some(plugin_name.clone()),
                    root_skill: false,
                    remote_url: None,
                    remote_dir: None,
                    installed: installed_skill_names.contains(&sname_for_marker(sdir)),
                });
            }
            plugins.push(SourcePlugin {
                name: plugin_name.clone(),
                version: meta.version.clone(),
                description: meta.description.clone(),
                author: meta.author.clone(),
                entry_id: format!("{}::plugin::{}", record.id, plugin_name),
                source_id: record.id.clone(),
                source_name: record.name.clone(),
                ecosystem: source_eco.clone(),
                dir: root.display().to_string(),
                extra_skills: Vec::new(),
                remote_url: None,
                remote_path: None,
                scoped_to_repo_root: false,
                skills: meta.skill_dirs.len() + meta.commands.len() + meta.agents.len(),
                hooks: meta.hooks.len(),
                mcp: meta.mcp.len(),
                installed: false,
            });
            skills.extend(plugin_skills);
        }
    }

    // 3) Repository-wide skill scan (every SKILL.md directory), merging plugin links.
    let mut seen_dirs: std::collections::HashSet<String> = skills.iter().map(|s| path_key(Path::new(&s.dir))).collect();
    let mut found: Vec<PathBuf> = Vec::new();
    visit_skill_dirs(&root, &mut |dir| {
        found.push(dir);
        true
    });
    for dir in found {
        let key = dir.display().to_string();
        if !seen_dirs.insert(path_key(&dir)) {
            // Already listed through a plugin entry: nothing else to add.
            continue;
        }
        let Some((name, description)) = read_skill_dir(&dir) else { continue };
        let rel = rel_dir_string(&root, &dir);
        let root_skill = rel == ".";
        skills.push(SourceSkill {
            name,
            description,
            entry_id: format!("{}::{}", record.id, rel),
            source_id: record.id.clone(),
            source_name: record.name.clone(),
            ecosystem: source_eco.clone(),
            dir: key,
            rel_dir: rel,
            plugin: None,
            root_skill,
            remote_url: None,
            remote_dir: None,
            installed: installed_skill_names.contains(&sname_for_marker(&dir)),
        });
    }

    // Dedupe by entry_id and sort deterministically.
    skills.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.entry_id.cmp(&b.entry_id)));
    skills.dedup_by(|a, b| a.entry_id == b.entry_id);
    plugins.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.entry_id.cmp(&b.entry_id)));
    plugins.dedup_by(|a, b| a.entry_id == b.entry_id);

    (plugins, skills, warnings)
}

/// The directory name that will hold a skill after installation (frontmatter name).
fn sname_for_marker(dir: &Path) -> String {
    read_skill_dir(dir).map(|(n, _)| n).unwrap_or_else(|| dir.file_name().and_then(|n| n.to_str()).unwrap_or("skill").to_string())
}

fn read_skill_dir(dir: &Path) -> Option<(String, String)> {
    let content = read_text(&dir.join("SKILL.md")).ok()?;
    let fallback = dir.file_name().and_then(|n| n.to_str()).unwrap_or("skill");
    Some(tea_context::prompt::parse_skill_md(&content, fallback))
}

/// Raw scan result of one source directory, cached in-process so repeated `catalog()`
/// calls (search on every keystroke, list reloads) do not re-read every `SKILL.md`,
/// plugin manifest and marketplace file from disk.
struct CachedScan {
    /// Source-root directory mtime observed when the scan ran.
    stamp: Option<std::time::SystemTime>,
    plugins: Vec<SourcePlugin>,
    skills: Vec<SourceSkill>,
    warnings: Vec<String>,
}

fn scan_cache() -> &'static Mutex<HashMap<String, CachedScan>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedScan>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop every cached local scan and remote metadata memory entry (called after
/// add / remove / refresh mutations).
fn clear_scan_cache() {
    scan_cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
    remote_cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn scan_cache_key(rec: &SourceRecord) -> String {
    format!("{}|{}|{}|{}|{}", rec.scope, rec.id, rec.path, rec.updated_at, rec.remote)
}

fn source_root_stamp(path: &str) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Catalog of the connected sources in one scope: skills for `skills`, plugins
/// for `plugins`. Local folders are scanned in place (cached by root mtime);
/// remote repositories load their small metadata catalog (cached, fetched
/// lazily through the GitHub API only when missing/stale or forced).
fn catalog_scoped(config_dir: &Path, scope: &'static str) -> SourceCatalog {
    let mut out = SourceCatalog::default();
    let sources = list_sources_scoped(config_dir, scope);
    let skills_dir = config_dir.join("skills");
    let plugins_dir = config_dir.join("plugins");
    for rec in &sources {
        let (mut plugins, mut skills, warnings) = if rec.remote {
            match remote_catalog_for(config_dir, rec, false) {
                Ok(cache) => (cache.plugins, cache.skills, cache.warnings),
                Err(e) => (Vec::new(), Vec::new(), vec![format!("source `{}`: {e}", rec.name)]),
            }
        } else {
            let key = scan_cache_key(rec);
            let stamp = source_root_stamp(&rec.path);
            let cached = {
                let cache = scan_cache().lock().unwrap_or_else(|e| e.into_inner());
                cache.get(&key).filter(|c| c.stamp == stamp).map(|c| (c.plugins.clone(), c.skills.clone(), c.warnings.clone()))
            };
            match cached {
                Some(hit) => hit,
                None => {
                    // Scan without holding the cache mutex so concurrent catalog calls overlap.
                    let (plugins, skills, warnings) = scan_source(rec);
                    let mut cache = scan_cache().lock().unwrap_or_else(|e| e.into_inner());
                    cache.insert(key, CachedScan { stamp, plugins: plugins.clone(), skills: skills.clone(), warnings: warnings.clone() });
                    (plugins, skills, warnings)
                }
            }
        };
        if scope == SCOPE_SKILLS {
            // Recompute installed state against this config dir's store.
            for s in &mut skills {
                s.installed = skills_dir.join(&s.name).join("SKILL.md").is_file();
            }
            out.skills.extend(skills);
        } else {
            for p in &mut plugins {
                p.installed = plugins_dir.join(&p.name).join("plugin.json").is_file();
            }
            out.plugins.extend(plugins);
        }
        out.warnings.extend(warnings);
    }
    if scope == SCOPE_SKILLS {
        out.skills.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.source_id.cmp(&b.source_id)));
        // The same local directory can be reached through a marketplace plugin entry and
        // the repository-wide SKILL.md scan: keep one catalog entry. Remote entries have
        // no local dir and are deduplicated by their unique entry id.
        let mut seen_skills: HashSet<String> = HashSet::new();
        out.skills.retain(|s| {
            let key = if s.remote_url.is_some() { format!("entry:{}", s.entry_id) } else { format!("dir:{}", path_key(Path::new(&s.dir))) };
            seen_skills.insert(key)
        });
    } else {
        out.plugins.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.source_id.cmp(&b.source_id)));
    }
    out
}

/// Catalog of the connected **skills-scoped** repositories. Only `skills` is
/// populated; plugins-scoped repositories never appear here.
pub fn catalog_skills(config_dir: &Path) -> SourceCatalog {
    catalog_scoped(config_dir, SCOPE_SKILLS)
}

/// Catalog of the connected **plugins-scoped** repositories. Only `plugins` is
/// populated; skills-scoped repositories never appear here.
pub fn catalog_plugins(config_dir: &Path) -> SourceCatalog {
    catalog_scoped(config_dir, SCOPE_PLUGINS)
}

/// Legacy union catalog: skills from skills-scoped sources plus plugins from
/// plugins-scoped sources. Each scope still contributes only its own kind.
pub fn catalog(config_dir: &Path) -> SourceCatalog {
    let mut out = catalog_skills(config_dir);
    let plugins = catalog_plugins(config_dir);
    out.plugins.extend(plugins.plugins);
    out.warnings.extend(plugins.warnings);
    out.plugins.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.source_id.cmp(&b.source_id)));
    out
}

// ------------------------------------------------------------------ source management

/// Find the unique record with `id` across every scope (legacy callers).
fn find_record(config_dir: &Path, id: &str) -> Result<(Vec<SourceRecord>, usize), String> {
    let sources = list_sources(config_dir);
    let mut matches = sources.iter().enumerate().filter(|(_, s)| s.id == id);
    let Some((idx, _)) = matches.next() else {
        return Err(format!("source `{id}` is not connected"));
    };
    if matches.next().is_some() {
        return Err(format!("source `{id}` is connected in more than one scope; pass the scope (`{SCOPE_SKILLS}` or `{SCOPE_PLUGINS}`)"));
    }
    Ok((sources, idx))
}

fn find_record_scoped(sources: &[SourceRecord], scope: &str, id: &str) -> Result<usize, String> {
    let Some(scope) = normalize_scope(scope) else {
        return Err(format!("invalid scope `{scope}` (use `{SCOPE_SKILLS}` or `{SCOPE_PLUGINS}`)"));
    };
    sources.iter().position(|s| s.scope == scope && s.id == id).ok_or_else(|| format!("source `{id}` is not connected in the {scope} list"))
}

fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Progress event emitted by [`add_sources`] / [`add_sources_scoped`] from its
/// worker threads (and from the sequential planning phase for invalid inputs,
/// which only emit `Finished`).
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum SourceBatchEvent {
    Started { index: usize, target: String },
    Finished { index: usize, target: String, result: Result<SourceRecord, String> },
}

/// A validated connect request with its reserved id and destination path.
struct PlannedJob {
    index: usize,
    target: String,
    url: String,
    path: PathBuf,
    remote: bool,
    eco_hint: Option<&'static str>,
    id: String,
    name: String,
    scope: &'static str,
    preset_kind: Option<&'static str>,
}

/// Build the `SourceRecord` for one planned job. Remote jobs only store the
/// URL/scope/metadata (no clone, no network); local jobs scan the folder in place.
fn run_planned_job(job: &PlannedJob) -> Result<SourceRecord, String> {
    let now = now_secs();
    if job.remote {
        let ecosystem = job.eco_hint.unwrap_or("generic").to_string();
        let kind = job.preset_kind.unwrap_or("github").to_string();
        return Ok(SourceRecord {
            id: job.id.clone(),
            name: job.name.clone(),
            url: job.url.clone(),
            path: String::new(),
            kind,
            ecosystem,
            scope: job.scope.to_string(),
            added_at: now,
            updated_at: now,
            skills: 0,
            plugins: 0,
            remote: true,
        });
    }
    let path = job.path.clone();
    if !path.is_dir() {
        return Err(format!("local folder does not exist: {}", path.display()));
    }
    let (kind, detected_eco) = detect_kind(&path, job.eco_hint);
    let ecosystem = if detected_eco != "generic" { detected_eco } else { job.eco_hint.unwrap_or("generic").to_string() };
    let mut record = SourceRecord {
        id: job.id.clone(),
        name: job.name.clone(),
        url: job.url.clone(),
        path: path.display().to_string(),
        kind,
        ecosystem,
        scope: job.scope.to_string(),
        added_at: now,
        updated_at: now,
        skills: 0,
        plugins: 0,
        remote: false,
    };
    // Scan once to record counts (catalog() recomputes installed state later).
    let (plugins, skills, _) = scan_source(&record);
    let (skills_n, plugins_n) = scoped_counts(job.scope, skills.len(), plugins.len());
    record.skills = skills_n;
    record.plugins = plugins_n;
    Ok(record)
}

fn add_sources_inner(
    config_dir: &Path,
    inputs: &[String],
    ecosystem_hint: Option<&str>,
    fixed_scope: Option<&'static str>,
    on_event: &(dyn Fn(SourceBatchEvent) + Sync),
) -> Vec<Result<SourceRecord, String>> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = inputs.len();
    let mut results: Vec<Option<Result<SourceRecord, String>>> = vec![None; n];
    let mut planned: Vec<bool> = vec![false; n];
    let mut sources = list_sources(config_dir);
    let mut jobs: Vec<PlannedJob> = Vec::new();
    let mut planned_urls: Vec<(&'static str, String)> = Vec::new();
    let mut planned_paths: Vec<(&'static str, PathBuf)> = Vec::new();
    let mut used_ids: Vec<String> = sources.iter().map(|s| s.id.clone()).collect();

    // Phase 1 — sequential planning (duplicate checks + id reservation) under the lock.
    for (index, raw) in inputs.iter().enumerate() {
        let target = raw.trim().to_string();
        let outcome: Result<PlannedJob, String> = (|| {
            if target.is_empty() {
                return Err("enter a repository URL or a local folder path".into());
            }
            let (url, local_path, remote, eco_hint): (String, Option<PathBuf>, bool, Option<&'static str>) = if Path::new(&target).is_dir() {
                let p = std::fs::canonicalize(&target).unwrap_or_else(|_| PathBuf::from(&target));
                (p.display().to_string(), Some(p), false, normalize_ecosystem(ecosystem_hint))
            } else {
                let url = normalize_remote(&target)?;
                if github_owner_repo(&url).is_none() {
                    return Err("only GitHub repositories (https://github.com/owner/repo or owner/repo) can be connected; for other repositories, clone or copy them locally and connect the folder".into());
                }
                let base_eco = normalize_ecosystem(ecosystem_hint).unwrap_or_else(|| ecosystem_from_url(&url));
                (url, None, true, Some(if base_eco == "generic" { "generic" } else { base_eco }))
            };
            let preset_match = if remote { PRESETS.iter().find(|(pid, _, purl, _, _, _, _)| *pid == target || same_repo(purl, &url)) } else { None };
            let scope: &'static str = match fixed_scope {
                Some(s) => s,
                None => {
                    if let Some(p) = preset_match {
                        p.5
                    } else if let Some(path) = &local_path {
                        legacy_scope_for_kind(&detect_kind(path, eco_hint).0)
                    } else {
                        SCOPE_SKILLS
                    }
                }
            };
            if remote {
                if sources.iter().any(|s| s.scope == scope && same_repo(&s.url, &url)) {
                    return Err(format!("this repository is already connected in the {scope} list"));
                }
                if planned_urls.iter().any(|(sc, u)| *sc == scope && same_repo(u, &url)) {
                    return Err("duplicate target in this batch".into());
                }
            } else {
                let path = local_path.as_ref().unwrap();
                let path_str = path.display().to_string();
                if sources.iter().any(|s| s.scope == scope && (same_repo(&s.path, &path_str) || s.path == path_str)) {
                    return Err(format!("this repository is already connected in the {scope} list"));
                }
                if planned_paths.iter().any(|(sc, p)| *sc == scope && p == path) {
                    return Err("duplicate target in this batch".into());
                }
            }
            let base_id = if remote {
                strip_repo_url(&url).rsplit('/').next().unwrap_or("source").to_string()
            } else {
                local_path.as_ref().unwrap().file_name().and_then(|n| n.to_str()).unwrap_or("source").to_string()
            };
            // A preset repository keeps its preset id (and friendly name) as the source id, so
            // `te sources refresh claude-skills` and the UI match what the user clicked.
            let id_base = preset_match.map(|p| p.0.to_string()).unwrap_or_else(|| base_id.clone());
            let display_name = preset_match.map(|p| p.1.to_string()).unwrap_or_else(|| base_id.clone());
            let mut id = slug(&id_base);
            let mut k = 2;
            while used_ids.iter().any(|existing| existing == &id) {
                id = format!("{}-{k}", slug(&id_base));
                k += 1;
            }
            used_ids.push(id.clone());
            let path = if remote { PathBuf::new() } else { local_path.unwrap() };
            Ok(PlannedJob { index, target: target.clone(), url, path, remote, eco_hint, id, name: display_name, scope, preset_kind: preset_match.map(|p| p.6) })
        })();
        match outcome {
            Ok(job) => {
                if job.remote {
                    planned_urls.push((job.scope, job.url.clone()));
                } else {
                    planned_paths.push((job.scope, job.path.clone()));
                }
                planned[index] = true;
                jobs.push(job);
            }
            Err(e) => {
                results[index] = Some(Err(e.clone()));
                on_event(SourceBatchEvent::Finished { index, target, result: Err(e) });
            }
        }
    }

    // Phase 2 — parallel fetch + scan, bounded by MAX_PARALLEL_FETCH worker threads.
    if !jobs.is_empty() {
        let worker_count = MAX_PARALLEL_FETCH.min(jobs.len()).max(1);
        let queue: Mutex<Vec<PlannedJob>> = Mutex::new(jobs);
        let outcomes: Mutex<Vec<Option<Result<SourceRecord, String>>>> = Mutex::new(results);
        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| loop {
                    let job = {
                        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                        q.pop()
                    };
                    let Some(job) = job else { break };
                    let index = job.index;
                    let target = job.target.clone();
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        on_event(SourceBatchEvent::Started { index, target: target.clone() });
                    }));
                    let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_planned_job(&job))) {
                        Ok(r) => r,
                        Err(_) => Err(format!("internal error while connecting `{target}`")),
                    };
                    // `Finished` is emitted by the registration phase (in input order);
                    // workers only announce that they picked up the job.
                    let mut out = outcomes.lock().unwrap_or_else(|e| e.into_inner());
                    out[index] = Some(res);
                });
            }
        });
        results = outcomes.into_inner().unwrap_or_else(|e| e.into_inner());
    }

    // Phase 3 — register everything that succeeded with a single registry write.
    let mut final_results: Vec<Result<SourceRecord, String>> =
        results.into_iter().map(|r| r.unwrap_or_else(|| Err("internal error: this input was not processed".into()))).collect();
    if final_results.iter().any(|r| r.is_ok()) {
        for rec in final_results.iter().filter_map(|r| r.as_ref().ok()) {
            sources.push(rec.clone());
        }
        match save_sources(config_dir, &sources) {
            Ok(()) => clear_scan_cache(),
            Err(e) => {
                // Roll back: drop any fresh local cache and tell callers saving failed.
                let msg = format!("save sources: {e}");
                for r in final_results.iter_mut() {
                    if let Ok(rec) = r {
                        if rec.remote && !rec.path.is_empty() && is_same_or_inside(&sources_root(config_dir), Path::new(&rec.path)) {
                            let _ = std::fs::remove_dir_all(&rec.path);
                        }
                        *r = Err(msg.clone());
                    }
                }
            }
        }
    }
    for (index, was_planned) in planned.iter().enumerate() {
        if !*was_planned {
            continue;
        }
        let target = inputs[index].trim().to_string();
        on_event(SourceBatchEvent::Finished { index, target, result: final_results[index].clone() });
    }
    final_results
}

/// Connect several repositories into one explicit scope (`skills` or `plugins`).
///
/// Returns one result per input, in input order. Inputs that are invalid or
/// already connected **in the same scope** yield `Err` in place; the same URL may
/// be connected once in each scope as two independent records. Remote URLs are
/// stored immediately (URL/scope/metadata only, no clone, no download); local
/// folders are scanned in place. `on_event` reports `Started` / `Finished` per input.
pub fn add_sources_scoped(
    config_dir: &Path,
    targets: &[String],
    ecosystem_hint: Option<&str>,
    scope: &str,
    on_event: &(dyn Fn(SourceBatchEvent) + Sync),
) -> Vec<Result<SourceRecord, String>> {
    match normalize_scope(scope) {
        Some(s) => add_sources_inner(config_dir, targets, ecosystem_hint, Some(s), on_event),
        None => {
            let msg = format!("invalid scope `{scope}` (use `{SCOPE_SKILLS}` or `{SCOPE_PLUGINS}`)");
            let mut out = Vec::with_capacity(targets.len());
            for (index, raw) in targets.iter().enumerate() {
                let target = raw.trim().to_string();
                let result = Err(msg.clone());
                on_event(SourceBatchEvent::Finished { index, target, result: result.clone() });
                out.push(result);
            }
            out
        }
    }
}

/// Connect several repositories at once ("batch connect") without an explicit
/// scope. Backwards-compatible wrapper around [`add_sources_scoped`]: presets
/// use their own scope, local folders are classified by detected kind (`skills`
/// repos → skills, plugin/marketplace repos → plugins), other remote URLs
/// default to the `skills` scope.
pub fn add_sources(
    config_dir: &Path,
    inputs: &[String],
    ecosystem_hint: Option<&str>,
    on_event: &(dyn Fn(SourceBatchEvent) + Sync),
) -> Vec<Result<SourceRecord, String>> {
    add_sources_inner(config_dir, inputs, ecosystem_hint, None, on_event)
}

/// Connect a repository into an explicit scope (`skills` or `plugins`).
/// Accepts an https/git GitHub URL, `owner/repo`, a preset id, or a local folder.
pub fn add_source_scoped(config_dir: &Path, input: &str, ecosystem_hint: Option<&str>, scope: &str) -> Result<SourceRecord, String> {
    add_sources_scoped(config_dir, &[input.to_string()], ecosystem_hint, scope, &|_| {})
        .into_iter()
        .next()
        .unwrap_or_else(|| Err("enter a repository URL or a local folder path".into()))
}

/// Connect a repository (GitHub URL, `owner/repo`, preset id, or local folder)
/// with automatic scope selection (see [`add_sources`]).
pub fn add_source(config_dir: &Path, input: &str, ecosystem_hint: Option<&str>) -> Result<SourceRecord, String> {
    add_sources(config_dir, &[input.to_string()], ecosystem_hint, &|_| {})
        .into_iter()
        .next()
        .unwrap_or_else(|| Err("enter a repository URL or a local folder path".into()))
}

fn remove_record_at(config_dir: &Path, mut sources: Vec<SourceRecord>, idx: usize) -> Result<(), String> {
    let rec = sources.remove(idx);
    if rec.remote {
        // Remove the small metadata cache and any legacy cached clone from the old
        // clone-based backend; local folders are never touched.
        let _ = std::fs::remove_file(remote_meta_path(config_dir, &rec.scope, &rec.id));
        remote_cache().lock().unwrap_or_else(|e| e.into_inner()).remove(&remote_mem_key(&rec));
        if !rec.path.is_empty() && is_same_or_inside(&sources_root(config_dir), Path::new(&rec.path)) {
            let shared = sources.iter().any(|s| !s.path.is_empty() && same_path(&s.path, &rec.path));
            if !shared {
                let _ = std::fs::remove_dir_all(&rec.path);
            }
        }
    }
    save_sources(config_dir, &sources)?;
    clear_scan_cache();
    Ok(())
}

/// Disconnect a source of one scope (`skills` or `plugins`). Only that scope's
/// record is removed; a same-URL record in the other scope stays intact and
/// usable. Remote metadata caches / legacy clones are deleted; local folders
/// are left untouched. Already-installed skills/plugins stay installed.
pub fn remove_source_scoped(config_dir: &Path, scope: &str, id: &str) -> Result<(), String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sources = list_sources(config_dir);
    let idx = find_record_scoped(&sources, scope, id)?;
    remove_record_at(config_dir, sources, idx)
}

/// Legacy disconnect by id (ids are unique across scopes; a corrupted registry
/// with the same id in both scopes returns an ambiguity error).
pub fn remove_source(config_dir: &Path, id: &str) -> Result<(), String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (sources, idx) = find_record(config_dir, id)?;
    remove_record_at(config_dir, sources, idx)
}

fn refresh_record_at(config_dir: &Path, mut sources: Vec<SourceRecord>, idx: usize) -> Result<SourceRecord, String> {
    let rec = sources[idx].clone();
    let updated = if rec.remote {
        // Remote refresh refetches only the small metadata catalog through the
        // GitHub API (no git pull, no repo download) and updates counts/kind.
        let mut cache = fetch_remote_catalog_with(&rec, &rec.scope, &GitHubEndpoints::resolve())?;
        let now = now_secs();
        cache.url = rec.url.clone();
        cache.fetched_at = now;
        write_remote_disk_cache(config_dir, &rec, &cache);
        let (skills_n, plugins_n) = scoped_counts(&rec.scope, cache.skills.len(), cache.plugins.len());
        let kind = if cache.kind.is_empty() { rec.kind.clone() } else { cache.kind.clone() };
        let ecosystem = if cache.ecosystem.is_empty() { rec.ecosystem.clone() } else { cache.ecosystem.clone() };
        let mut path = rec.path.clone();
        if !path.is_empty() && is_same_or_inside(&sources_root(config_dir), Path::new(&path)) {
            // Legacy cached clone from the old clone-based backend: reclaim the space.
            let shared = sources.iter().enumerate().any(|(i, s)| i != idx && !s.path.is_empty() && same_path(&s.path, &path));
            if !shared {
                let _ = std::fs::remove_dir_all(&path);
            }
            path.clear();
        }
        SourceRecord { kind, ecosystem, path, skills: skills_n, plugins: plugins_n, updated_at: now, ..rec }
    } else {
        // Local folders are rescanned in place.
        let (plugins, skills, _) = scan_source(&rec);
        let (skills_n, plugins_n) = scoped_counts(&rec.scope, skills.len(), plugins.len());
        SourceRecord { skills: skills_n, plugins: plugins_n, updated_at: now_secs(), ..rec }
    };
    sources[idx] = updated.clone();
    save_sources(config_dir, &sources)?;
    clear_scan_cache();
    Ok(updated)
}

/// Refresh one source of one scope: remote repositories refetch their small
/// metadata catalog (no git pull/download); local folders are rescanned. The
/// same-URL record in the other scope is not touched.
pub fn refresh_source_scoped(config_dir: &Path, scope: &str, id: &str) -> Result<SourceRecord, String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sources = list_sources(config_dir);
    let idx = find_record_scoped(&sources, scope, id)?;
    refresh_record_at(config_dir, sources, idx)
}

/// Legacy refresh by id (ids are unique across scopes).
pub fn refresh_source(config_dir: &Path, id: &str) -> Result<SourceRecord, String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (sources, idx) = find_record(config_dir, id)?;
    refresh_record_at(config_dir, sources, idx)
}

// ------------------------------------------------------------------ installing from sources

/// Copy one skill directory into `dst_dir` (which must not exist yet), enforcing the
/// skill size limits. Full skill directories keep their `references/`, `scripts/`,
/// `assets/` companions; a skill at a repository root (`root_skill`) only copies
/// `SKILL.md`, other markdown docs and the usual companion folders.
pub(crate) fn copy_skill_dir(src_dir: &Path, dst_dir: &Path, root_skill: bool) -> Result<(), String> {
    if !src_dir.join("SKILL.md").is_file() {
        return Err(format!("no SKILL.md found in {}", src_dir.display()));
    }
    std::fs::create_dir_all(dst_dir).map_err(|e| format!("create {}: {e}", dst_dir.display()))?;
    let mut budget = CopyBudget::new(MAX_SKILL_FILES, MAX_SKILL_BYTES);
    std::fs::copy(src_dir.join("SKILL.md"), dst_dir.join("SKILL.md")).map_err(|e| format!("copy SKILL.md: {e}"))?;
    budget.files += 1;
    budget.bytes += std::fs::metadata(src_dir.join("SKILL.md")).map(|m| m.len()).unwrap_or(0);
    let companion_dirs: &[&str] = &["references", "scripts", "assets", "examples", "templates", "resources"];
    let mut entries: Vec<PathBuf> =
        std::fs::read_dir(src_dir).map_err(|e| format!("read {}: {e}", src_dir.display()))?.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for path in entries {
        let Some(ename) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if root_skill && !companion_dirs.contains(&ename) {
                continue;
            }
            if ename.starts_with('.') {
                continue;
            }
            copy_tree(&path, &dst_dir.join(ename), &mut budget)?;
        } else if meta.is_file() && !ename.starts_with('.') && ename != "SKILL.md" {
            if root_skill && !ename.to_ascii_lowercase().ends_with(".md") {
                // Root skills: keep other markdown docs (referenced by SKILL.md) but skip code/config.
                continue;
            }
            budget.files += 1;
            budget.bytes += meta.len();
            if budget.files > budget.max_files || budget.bytes > budget.max_bytes {
                return Err(format!("skill is too large (max {} files / {} MiB)", budget.max_files, budget.max_bytes / (1024 * 1024)));
            }
            std::fs::copy(&path, dst_dir.join(ename)).map_err(|e| format!("copy {ename}: {e}"))?;
        }
    }
    Ok(())
}

/// Copy a skill directory into `<config_dir>/skills/<name>/` (replacing an existing copy).
fn copy_skill_to_store(config_dir: &Path, src_dir: &Path, name: &str, root_skill: bool) -> Result<PathBuf, String> {
    if !is_valid_name(name) {
        return Err(format!("invalid skill name `{name}` (use [a-z0-9][a-z0-9_-]*)"));
    }
    let skills_root = config_dir.join("skills");
    let staging = skills_root.join(tmp_dir_name("tmp-skill"));
    if let Err(e) = copy_skill_dir(src_dir, &staging, root_skill) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let dest = skills_root.join(name);
    if dest.exists() {
        if let Err(e) = std::fs::remove_dir_all(&dest) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!("replace {}: {e}", dest.display()));
        }
    }
    if let Err(e) = std::fs::rename(&staging, &dest) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("install to {}: {e}", dest.display()));
    }
    Ok(dest.join("SKILL.md"))
}

/// Install one catalog skill (by `entry_id` or by unique name) into the global
/// skill store. Only skills-scoped repositories are searched. Remote skills
/// download only that skill's files (no clone, no unrelated repository files).
pub fn install_source_skill(config_dir: &Path, selector: &str) -> Result<SkillInfo, String> {
    let cat = catalog_skills(config_dir);
    let skill = cat
        .skills
        .iter()
        .find(|s| s.entry_id == selector)
        .or_else(|| cat.skills.iter().find(|s| s.name == selector))
        .ok_or_else(|| format!("no skill named `{selector}` in the connected repositories"))?
        .clone();
    let name = if is_valid_name(&skill.name) { skill.name.clone() } else { sanitize_name(&skill.name) };
    let path = if let Some(url) = skill.remote_url.as_deref().filter(|u| !u.is_empty()) {
        install_remote_skill_with(config_dir, &skill, url, &name, &GitHubEndpoints::resolve())?
    } else {
        let src = PathBuf::from(&skill.dir);
        if !src.join("SKILL.md").is_file() {
            return Err(format!("skill directory is missing SKILL.md: {}", skill.dir));
        }
        copy_skill_to_store(config_dir, &src, &name, skill.root_skill)?
    };
    let _ = tea_context::prompt::clear_hidden_skill(config_dir, &name);
    Ok(SkillInfo {
        name,
        description: skill.description,
        source: "global".into(),
        path: Some(path.display().to_string()),
        origin: Some(format!("{} · {}", skill.ecosystem, skill.source_name)),
    })
}

fn markdown_description(content: &str) -> String {
    // Frontmatter `description:` line, if any.
    let mut lines = content.lines();
    if matches!(lines.next(), Some(l) if l.trim() == "---") {
        for line in lines {
            let t = line.trim();
            if t == "---" {
                break;
            }
            if let Some(v) = t.strip_prefix("description:") {
                let v = v.trim().trim_matches('"').trim_matches('\'').trim();
                if !v.is_empty() {
                    return v.split_whitespace().collect::<Vec<_>>().join(" ");
                }
            }
        }
    }
    String::new()
}

fn strip_frontmatter(content: &str) -> &str {
    let mut lines = content.split_inclusive('\n');
    let Some(first) = lines.next() else { return content };
    if first.trim() != "---" {
        return content;
    }
    let mut offset = first.len();
    for l in lines {
        offset += l.len();
        if l.trim() == "---" {
            return &content[offset.min(content.len())..];
        }
    }
    content
}

/// Convert a Claude Code `commands/*.md` or `agents/*.md` file into a `SKILL.md` body.
fn converted_markdown_skill(skill_name: &str, description: &str, fallback_desc: String, content: &str) -> String {
    let desc = if description.trim().is_empty() { fallback_desc } else { description.trim().chars().take(300).collect() };
    let body = strip_frontmatter(content).trim();
    format!("---\nname: {skill_name}\ndescription: {}\n---\n\n{body}\n", desc.replace('\n', " "))
}

fn unique_skill_name(base: &str, used: &mut std::collections::HashSet<String>) -> String {
    let base = sanitize_name(base);
    let mut name = base.clone();
    let mut n = 2;
    while used.contains(&name) {
        let suffix = format!("-{n}");
        let mut prefix: String = base.chars().take(64 - suffix.len()).collect();
        prefix.push_str(&suffix);
        name = prefix;
        n += 1;
    }
    used.insert(name.clone());
    name
}

/// Convert a Claude Code / Codex / generic plugin directory into Tea's plugin layout
/// under `<config_dir>/plugins/<name>/` (installed disabled, like every third-party plugin).
pub fn convert_plugin_install(
    config_dir: &Path,
    plugin_root: &Path,
    name_hint: &str,
    extra_skills: &[String],
    scoped_to_repo_root: bool,
) -> Result<PluginInfo, String> {
    let name = {
        let probe = read_plugin_meta(plugin_root, name_hint, extra_skills, "<plugin>");
        let raw = if probe.name.trim().is_empty() { name_hint } else { probe.name.trim() };
        sanitize_name(raw)
    };
    let plugins_root = config_dir.join("plugins");
    let dest = plugins_root.join(&name);
    let final_root = dest.display().to_string();
    let meta = read_plugin_meta(plugin_root, name_hint, extra_skills, &final_root);
    let staging = plugins_root.join(tmp_dir_name("tmp-convert"));
    let result = (|| -> Result<PluginInfo, String> {
        std::fs::create_dir_all(&staging).map_err(|e| format!("create staging: {e}"))?;
        let mut budget = CopyBudget::new(MAX_COPY_FILES, MAX_COPY_BYTES);
        let mut manifest_skills: Vec<String> = Vec::new();
        let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();

        if scoped_to_repo_root {
            // Marketplace entry pointing at the whole repository with explicit skill dirs
            // (e.g. anthropics/skills `document-skills`): copy only the listed skills.
            for sdir in &meta.skill_dirs {
                let Some((sname, _)) = read_skill_dir(sdir) else { continue };
                let dir_name = sanitize_name(sdir.file_name().and_then(|n| n.to_str()).unwrap_or(&sname));
                let dir_name = unique_skill_name(&dir_name, &mut used_names);
                let target = staging.join("skills").join(&dir_name);
                copy_tree(sdir, &target, &mut budget)?;
                manifest_skills.push(format!("skills/{dir_name}"));
            }
            // Hooks / commands / agents / helper dirs (same names as installed layout).
        } else {
            copy_tree(plugin_root, &staging, &mut budget)?;
            for sdir in &meta.skill_dirs {
                let rel = rel_dir_string(plugin_root, sdir);
                if rel == "." {
                    continue;
                }
                if staging.join(&rel).join("SKILL.md").is_file() {
                    manifest_skills.push(rel.clone());
                    if let Some(dn) = Path::new(&rel).file_name().and_then(|n| n.to_str()) {
                        used_names.insert(sanitize_name(dn));
                    }
                }
            }
        }
        // Names of existing skills (frontmatter) also count as taken.
        for sdir in &meta.skill_dirs {
            if let Some((sname, _)) = read_skill_dir(sdir) {
                used_names.insert(sanitize_name(&sname));
            }
        }
        // In selective mode, also preserve plugin-level runtime folders when they exist.
        if scoped_to_repo_root {
            for extra in ["commands", "agents", "hooks", "hooks-handlers", "scripts", "core", "lib"] {
                let src_extra = plugin_root.join(extra);
                if src_extra.is_dir() && !staging.join(extra).exists() {
                    let _ = copy_tree(&src_extra, &staging.join(extra), &mut budget);
                }
            }
        }

        // Convert `commands/*.md` and `agents/*.md` into skills so the agent can use them.
        for (kind_label, docs, fallback_prefix) in [("command", &meta.commands, "Command"), ("agent", &meta.agents, "Agent")] {
            for (stem, content) in docs {
                let base = format!("{}-{}", name, sanitize_name(stem));
                let skill_name = unique_skill_name(&base, &mut used_names);
                let desc = markdown_description(content);
                let fallback = format!("{fallback_prefix} `{stem}` from the {name} plugin");
                let skill_md = converted_markdown_skill(&skill_name, &desc, fallback, content);
                let target_dir = staging.join("skills").join(&skill_name);
                std::fs::create_dir_all(&target_dir).map_err(|e| format!("create {}: {e}", target_dir.display()))?;
                write_atomic(&target_dir.join("SKILL.md"), skill_md.as_bytes())?;
                manifest_skills.push(format!("skills/{skill_name}"));
                let _ = kind_label;
            }
        }

        // Normalize and write the Tea plugin manifest.
        let manifest = crate::plugins::PluginManifest {
            name: name.clone(),
            version: if meta.version.is_empty() { "0.0.0".into() } else { meta.version.clone() },
            description: meta.description.clone(),
            author: meta.author.clone(),
            skills: manifest_skills,
            hooks: meta.hooks.clone(),
            mcp: meta.mcp.clone(),
        };
        let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
        write_atomic(&staging.join("plugin.json"), manifest_json.as_bytes())?;

        // Replace any previously installed plugin of the same name.
        if dest.exists() {
            std::fs::remove_dir_all(&dest).map_err(|e| format!("replace {}: {e}", dest.display()))?;
        }
        std::fs::rename(&staging, &dest).map_err(|e| format!("install to {}: {e}", dest.display()))?;
        // Converted plugins start disabled: enable after reviewing skills/hooks/MCP.
        crate::plugins::update_state(config_dir, |state| {
            state.insert(name.clone(), false);
        })?;
        // An explicit import/install clears any previous "removed from Tea" mark.
        let _ = tea_context::prompt::clear_hidden_plugin(config_dir, &name);
        let _ = tea_context::prompt::clear_hidden_plugin_skills(config_dir, &name);

        Ok(PluginInfo {
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            author: manifest.author.clone(),
            source: "installed".into(),
            path: dest.display().to_string(),
            enabled: false,
            skills: manifest.skills.len(),
            hooks: manifest.hooks.len(),
            mcp: manifest.mcp.len(),
        })
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// Install a catalog plugin (by `entry_id` or by unique name). Only
/// plugins-scoped repositories are searched. Remote plugins download only that
/// plugin's files into a temporary folder, convert them, then delete the temp.
pub fn install_source_plugin(config_dir: &Path, selector: &str) -> Result<PluginInfo, String> {
    let cat = catalog_plugins(config_dir);
    let plugin = cat
        .plugins
        .iter()
        .find(|p| p.entry_id == selector)
        .or_else(|| cat.plugins.iter().find(|p| p.name == selector))
        .ok_or_else(|| format!("no plugin named `{selector}` in the connected repositories"))?
        .clone();
    if let Some(url) = plugin.remote_url.as_deref().filter(|u| !u.is_empty()) {
        return install_remote_plugin_with(config_dir, &plugin, url, &GitHubEndpoints::resolve());
    }
    let root = PathBuf::from(&plugin.dir);
    if !root.is_dir() {
        return Err(format!("plugin directory is missing: {}", plugin.dir));
    }
    convert_plugin_install(config_dir, &root, &plugin.name, &plugin.extra_skills, plugin.scoped_to_repo_root)
}

/// Download and install one plugin directory from a GitHub repository without
/// connecting the repository as a catalog source. Used by the opt-in
/// `tea-audit` plugin (`plugins/tea-audit/` in the Tea repository): only the
/// files under `plugin_dir` are fetched through the GitHub API / raw URLs, then
/// converted into Tea's plugin store and installed disabled.
///
/// Generic catalog installs keep the default-branch behavior; callers that
/// need a reproducible source use [`install_github_plugin_dir_at`].
pub fn install_github_plugin_dir(config_dir: &Path, repo_url: &str, plugin_dir: &str, name_hint: &str) -> Result<PluginInfo, String> {
    install_github_plugin_dir_at(config_dir, repo_url, plugin_dir, name_hint, None, None)
}

/// Like [`install_github_plugin_dir`], but downloads `plugin_dir` from the
/// pinned `git_ref` (a tag, branch or commit; `None` = repository default
/// branch) and, when `verify` is `Some`, calls it with the downloaded
/// `(relative path, bytes)` pairs **before** anything is staged or installed.
/// If `verify` returns `Err`, the install fails with nothing written to Tea's
/// store.
pub fn install_github_plugin_dir_at(
    config_dir: &Path,
    repo_url: &str,
    plugin_dir: &str,
    name_hint: &str,
    git_ref: Option<&str>,
    verify: Option<PluginSourceVerifier<'_>>,
) -> Result<PluginInfo, String> {
    let url = normalize_remote(repo_url)?;
    let clean = plugin_dir.trim().trim_matches('/').trim_start_matches("./").trim_end_matches('/').to_string();
    let plugin = SourcePlugin {
        name: name_hint.to_string(),
        version: String::new(),
        description: String::new(),
        author: String::new(),
        entry_id: format!("github::plugin::{name_hint}"),
        source_id: String::new(),
        source_name: String::new(),
        ecosystem: "generic".to_string(),
        dir: String::new(),
        extra_skills: Vec::new(),
        remote_url: Some(url.clone()),
        remote_path: if clean.is_empty() { None } else { Some(clean) },
        scoped_to_repo_root: false,
        skills: 0,
        hooks: 0,
        mcp: 0,
        installed: false,
    };
    install_remote_plugin_with_at(config_dir, &plugin, &url, &GitHubEndpoints::resolve(), RemotePluginDownloadOptions { git_ref, verify })
}

// ------------------------------------------------------------------ plugins installed by other agents

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalLocalPlugin {
    pub name: String,
    pub dir: String,
    /// `claude` | `codex`
    pub ecosystem: String,
    pub origin: String,
    pub description: String,
    pub version: String,
    pub author: String,
    pub skills: usize,
    pub hooks: usize,
    pub mcp: usize,
}

fn walk_external_plugin_dirs(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || out.len() > 200 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut kids: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    kids.sort();
    for kid in kids {
        let name = kid.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') || name == "skills" || kid.join("SKILL.md").is_file() {
            continue;
        }
        if find_plugin_manifest(&kid).is_some() {
            out.push(kid);
        } else {
            walk_external_plugin_dirs(&kid, depth - 1, out);
        }
    }
}

/// Identity probe used to hide an external local plugin in `<config_dir>/hidden.json`.
pub fn external_plugin_probe(p: &ExternalLocalPlugin) -> tea_context::prompt::HiddenEntry {
    tea_context::prompt::HiddenEntry {
        name: p.name.clone(),
        ecosystem: p.ecosystem.clone(),
        origin: p.origin.clone(),
        path: Some(p.dir.clone()),
        scope: "external".into(),
    }
}

fn external_plugin_hidden(name: &str, dir: &Path, ecosystem: &str, origin: &str, hidden: &[tea_context::prompt::HiddenEntry]) -> bool {
    tea_context::prompt::hidden_contains(
        hidden,
        &tea_context::prompt::HiddenEntry {
            name: name.to_string(),
            ecosystem: ecosystem.to_string(),
            origin: origin.to_string(),
            path: Some(dir.display().to_string()),
            scope: "external".into(),
        },
    )
}

/// Plugins installed by Claude Code (`~/.claude/plugins`) and Codex (`~/.codex/plugins`)
/// on this machine. They are listed in Tea's plugin catalog and can be imported
/// (converted) into Tea's own plugin store with one click.
pub fn external_local_plugins(home: &Path) -> Vec<ExternalLocalPlugin> {
    external_local_plugins_filtered(home, &[])
}

/// Like [`external_local_plugins`], but skips entries recorded as removed from
/// Tea (`hidden`) *before* deduplicating by name, so hiding a Claude Code
/// plugin reveals a same-named Codex plugin instead of suppressing it.
pub fn external_local_plugins_filtered(home: &Path, hidden: &[tea_context::prompt::HiddenEntry]) -> Vec<ExternalLocalPlugin> {
    let mut out: Vec<ExternalLocalPlugin> = Vec::new();
    let meta_of = |dir: &Path, name_hint: &str| {
        let meta = read_plugin_meta(dir, name_hint, &[], "<plugin>");
        (meta.description, meta.version, meta.author, meta.skill_dirs.len() + meta.commands.len() + meta.agents.len(), meta.hooks.len(), meta.mcp.len())
    };

    // Claude Code installed plugins.
    let plugins_root = home.join(".claude").join("plugins");
    let mut claude: Vec<(String, PathBuf, String)> = Vec::new();
    if let Some(v) = read_json(&plugins_root.join("installed_plugins.json")) {
        if let Some(map) = v.get("plugins").and_then(|p| p.as_object()) {
            for (key, val) in map {
                let (pname, market) = match key.split_once('@') {
                    Some((a, b)) => (a.to_string(), b.to_string()),
                    None => (key.clone(), String::new()),
                };
                for inst in val.as_array().cloned().unwrap_or_default() {
                    if let Some(p) = inst.get("installPath").and_then(|x| x.as_str()) {
                        let dir = PathBuf::from(p);
                        if dir.is_dir() && !claude.iter().any(|(n, d, _)| n == &pname && d == &dir) {
                            claude.push((pname.clone(), dir, market.clone()));
                        }
                    }
                }
            }
        }
    }
    if claude.is_empty() {
        // Fallback: cache/<marketplace>/<plugin>/<version>/ layout.
        let cache = plugins_root.join("cache");
        let mut markets: Vec<PathBuf> =
            std::fs::read_dir(&cache).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
        markets.sort();
        for market in markets {
            let market_name = market.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            let mut plug_dirs: Vec<PathBuf> =
                std::fs::read_dir(&market).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
            plug_dirs.sort();
            for plug in plug_dirs {
                let pname = plug.file_name().and_then(|n| n.to_str()).unwrap_or("plugin").to_string();
                let mut vers: Vec<PathBuf> =
                    std::fs::read_dir(&plug).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
                vers.sort();
                if let Some(ver) = vers.into_iter().rev().find(|v| find_plugin_manifest(v).is_some() || v.join("skills").is_dir()) {
                    claude.push((pname, ver, market_name.clone()));
                }
            }
        }
    }
    for (raw_name, dir, market) in claude {
        let name = sanitize_name(&raw_name);
        let origin = if market.is_empty() { "Claude Code".to_string() } else { format!("Claude Code · {market}") };
        if external_plugin_hidden(&name, &dir, "claude", &origin, hidden) {
            continue;
        }
        if out.iter().any(|p| p.name == name) {
            continue;
        }
        let (description, version, author, skills, hooks, mcp) = meta_of(&dir, &raw_name);
        out.push(ExternalLocalPlugin {
            name,
            dir: dir.display().to_string(),
            ecosystem: "claude".into(),
            origin,
            description,
            version,
            author,
            skills,
            hooks,
            mcp,
        });
    }

    // Codex installed plugins.
    let mut codex_dirs = Vec::new();
    walk_external_plugin_dirs(&home.join(".codex").join("plugins"), 4, &mut codex_dirs);
    for dir in codex_dirs {
        let raw_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("plugin").to_string();
        let name = sanitize_name(&raw_name);
        if external_plugin_hidden(&name, &dir, "codex", "Codex", hidden) {
            continue;
        }
        if out.iter().any(|p| p.name == name) {
            continue;
        }
        let (description, version, author, skills, hooks, mcp) = meta_of(&dir, &raw_name);
        out.push(ExternalLocalPlugin {
            name,
            dir: dir.display().to_string(),
            ecosystem: "codex".into(),
            origin: "Codex".into(),
            description,
            version,
            author,
            skills,
            hooks,
            mcp,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    out
}

/// Import (convert) a plugin installed by Claude Code / Codex into Tea's own store.
pub fn install_external_plugin(config_dir: &Path, selector: &str, home: &Path) -> Result<PluginInfo, String> {
    let list = external_local_plugins(home);
    let p = list
        .iter()
        .find(|p| p.name == selector)
        .or_else(|| list.iter().find(|p| sanitize_name(&p.name) == selector))
        .ok_or_else(|| format!("no plugin named `{selector}` installed by Claude Code or Codex"))?;
    convert_plugin_install(config_dir, Path::new(&p.dir), &p.name, &[], false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_sources_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// A Claude Code style marketplace source: one plugin with manifest/commands/agents/hooks/MCP,
    /// one whole-repo-scoped plugin listing explicit skills, plus a standalone skill.
    fn claude_source(root: &Path) {
        write(
            &root.join(".claude-plugin/marketplace.json"),
            r#"{
  "name": "demo-market",
  "owner": {"name": "Demo"},
  "plugins": [
    {"name": "alpha", "description": "Alpha plugin", "source": "./plugins/alpha"},
    {"name": "doc-kit", "description": "Explicit skills from the repo root", "source": "./", "skills": ["./skills/explicit-one"]}
  ]
}"#,
        );
        let alpha = root.join("plugins/alpha");
        write(&alpha.join(".claude-plugin/plugin.json"), r#"{"name":"alpha","version":"1.1.0","description":"Alpha plugin","author":{"name":"Demo Author"}}"#);
        write(&alpha.join("skills/alpha-skill/SKILL.md"), "---\nname: alpha-skill\ndescription: alpha skill body\n---\n# Alpha\n");
        write(&alpha.join("skills/alpha-skill/references/notes.md"), "reference notes\n");
        write(&alpha.join("commands/do-thing.md"), "---\ndescription: Run the thing\n---\nUse $ARGUMENTS wisely.\n");
        write(&alpha.join("agents/reviewer.md"), "---\nname: reviewer\ndescription: Reviews changes\n---\nYou review code.\n");
        write(
            &alpha.join("hooks/hooks.json"),
            r#"{"hooks":{
  "PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"python \"${CLAUDE_PLUGIN_ROOT}/hooks/guard.py\"","timeout":10}]}],
  "PostToolUse":[{"matcher":"Bash|Write","hooks":[{"type":"command","command":"echo post"}]}],
  "Stop":[{"hooks":[{"type":"command","command":"echo done"}]}],
  "UserPromptSubmit":[{"hooks":[{"type":"command","command":"echo skipped"}]}]
}}"#,
        );
        write(
            &alpha.join(".mcp.json"),
            r#"{"mcpServers":{"demo-stdio":{"command":"node","args":["server.js"],"env":{"DEMO_KEY":"1"}},"demo-http":{"type":"http","url":"https://mcp.example.test/sse"}}}"#,
        );
        write(&alpha.join("scripts/helper.txt"), "helper payload\n");
        // Whole-repo-scoped plugin skill at repo root level.
        write(&root.join("skills/explicit-one/SKILL.md"), "---\nname: explicit-one\ndescription: explicit skill\n---\n");
        write(&root.join("skills/explicit-one/scripts/tool.txt"), "x\n");
        // Standalone skill not referenced by the marketplace.
        write(&root.join("extra/loose-skill/SKILL.md"), "---\nname: loose-skill\ndescription: loose skill\n---\n");
    }

    #[test]
    fn connect_local_claude_marketplace_lists_skills_and_plugins() {
        let base = tmp("claude_list");
        let repo = base.join("repo");
        claude_source(&repo);
        let cfg = base.join("cfg");

        assert!(presets(&cfg).iter().any(|p| p.id == "claude-plugins-official" && !p.connected));
        assert!(presets_scoped(&cfg, "plugins").iter().any(|p| p.id == "claude-plugins-official" && !p.connected && p.scope == "plugins"));
        assert!(presets_scoped(&cfg, "skills").iter().all(|p| p.id != "claude-plugins-official"));
        // Plugins scope: only plugins are contributed.
        let rec_p = add_source_scoped(&cfg, repo.to_str().unwrap(), None, "plugins").unwrap();
        assert_eq!(rec_p.scope, "plugins");
        assert_eq!(rec_p.kind, "claude-marketplace");
        assert_eq!(rec_p.ecosystem, "claude");
        assert!(!rec_p.remote);
        assert_eq!(rec_p.plugins, 2, "{rec_p:?}");
        assert_eq!(rec_p.skills, 0, "plugins-scope records only count plugins");
        assert_eq!(list_sources_scoped(&cfg, "plugins").len(), 1);
        assert!(list_sources_scoped(&cfg, "skills").is_empty());
        // Duplicate connect in the SAME scope is rejected.
        assert!(add_source_scoped(&cfg, repo.to_str().unwrap(), None, "plugins").unwrap_err().contains("already connected"));

        // The same local repo can be connected independently in the skills scope.
        let rec_s = add_source_scoped(&cfg, repo.to_str().unwrap(), None, "skills").unwrap();
        assert_eq!(rec_s.scope, "skills");
        assert_eq!(rec_s.skills, 3, "{rec_s:?}"); // alpha-skill, explicit-one, loose-skill (plugin-linked copies dedupe by directory)
        assert_eq!(rec_s.plugins, 0);
        assert_ne!(rec_s.id, rec_p.id, "records keep distinct ids across scopes");
        assert_eq!(list_sources(&cfg).len(), 2);

        let pcat = catalog_plugins(&cfg);
        let pnames: Vec<&str> = pcat.plugins.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(pnames, vec!["alpha", "doc-kit"], "{pcat:?}");
        assert!(pcat.skills.is_empty(), "plugins catalog exposes no skills");
        let alpha = pcat.plugins.iter().find(|p| p.name == "alpha").unwrap();
        assert_eq!(alpha.version, "1.1.0");
        assert_eq!(alpha.author, "Demo Author");
        // 1 skill dir + 1 converted command + 1 converted agent = 3 skills the plugin will provide.
        assert_eq!((alpha.skills, alpha.hooks, alpha.mcp), (3, 3, 2), "{alpha:?}");
        let doc = pcat.plugins.iter().find(|p| p.name == "doc-kit").unwrap();
        assert!(doc.scoped_to_repo_root);
        assert_eq!(doc.skills, 1);
        assert!(pcat.warnings.is_empty(), "{:?}", pcat.warnings);

        let scat = catalog_skills(&cfg);
        let snames: Vec<&str> = scat.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(snames, vec!["alpha-skill", "explicit-one", "loose-skill"], "{scat:?}");
        assert!(scat.plugins.is_empty(), "skills catalog exposes no plugins");
        assert!(scat.skills.iter().all(|s| !s.installed));
        assert!(scat.warnings.is_empty(), "{:?}", scat.warnings);

        // Legacy union catalog contains both scopes' contributions.
        let union = catalog(&cfg);
        assert_eq!(union.plugins.len(), 2);
        assert_eq!(union.skills.len(), 3);

        // Removing the skills record leaves the plugins record usable and the local folder untouched.
        remove_source_scoped(&cfg, "skills", &rec_s.id).unwrap();
        assert!(list_sources_scoped(&cfg, "skills").is_empty());
        assert_eq!(list_sources_scoped(&cfg, "plugins").len(), 1);
        assert!(catalog_skills(&cfg).skills.is_empty());
        assert_eq!(catalog_plugins(&cfg).plugins.len(), 2);
        assert!(repo.join("extra/loose-skill/SKILL.md").is_file());
        remove_source_scoped(&cfg, "plugins", &rec_p.id).unwrap();
        assert!(list_sources(&cfg).is_empty());
        assert!(repo.join("extra/loose-skill/SKILL.md").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn install_skill_copies_whole_directory_and_is_usable() {
        let base = tmp("claude_skill");
        let repo = base.join("repo");
        claude_source(&repo);
        let cfg = base.join("cfg");
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        add_source_scoped(&cfg, repo.to_str().unwrap(), None, "skills").unwrap();

        let info = install_source_skill(&cfg, "loose-skill").unwrap();
        assert_eq!(info.name, "loose-skill");
        assert_eq!(info.source, "global");
        assert!(cfg.join("skills/loose-skill/SKILL.md").is_file());
        let cat = catalog_skills(&cfg);
        assert!(cat.skills.iter().find(|s| s.name == "loose-skill").unwrap().installed);

        // Install a skill with companion files: references/ is copied too.
        install_source_skill(&cfg, "alpha-skill").unwrap();
        assert_eq!(std::fs::read_to_string(cfg.join("skills/alpha-skill/references/notes.md")).unwrap(), "reference notes\n");
        // The installed skill is visible to Tea's skill discovery.
        let found = tea_context::discover_skills_in(&ws, &cfg);
        assert!(found.iter().any(|(n, d)| n == "alpha-skill" && d == "alpha skill body"), "{found:?}");
        // Root-scoped explicit skill copies only its own folder (scripts included).
        install_source_skill(&cfg, "explicit-one").unwrap();
        assert!(cfg.join("skills/explicit-one/scripts/tool.txt").is_file());
        assert!(install_source_skill(&cfg, "nope").is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn install_claude_plugin_converts_skills_commands_agents_hooks_and_mcp() {
        let base = tmp("claude_plugin");
        let repo = base.join("repo");
        claude_source(&repo);
        let cfg = base.join("cfg");
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        add_source_scoped(&cfg, repo.to_str().unwrap(), None, "plugins").unwrap();

        let info = install_source_plugin(&cfg, "alpha").unwrap();
        assert_eq!(info.name, "alpha");
        assert_eq!(info.version, "1.1.0");
        assert!(!info.enabled, "converted plugins start disabled");
        assert_eq!(info.hooks, 3);
        assert_eq!(info.mcp, 2);
        // Skills: alpha-skill + converted command + converted agent.
        assert_eq!(info.skills, 3, "{info:?}");
        let dest = cfg.join("plugins/alpha");
        assert!(dest.join("plugin.json").is_file());
        assert!(dest.join("skills/alpha-skill/references/notes.md").is_file());
        assert!(dest.join("skills/alpha-do-thing/SKILL.md").is_file());
        let cmd_skill = std::fs::read_to_string(dest.join("skills/alpha-do-thing/SKILL.md")).unwrap();
        assert!(cmd_skill.contains("name: alpha-do-thing"));
        assert!(cmd_skill.contains("description: Run the thing"));
        assert!(cmd_skill.contains("Use $ARGUMENTS wisely."));
        assert!(!cmd_skill.contains("description: Run the thing\n---\n---"), "frontmatter stripped: {cmd_skill}");
        assert!(dest.join("skills/alpha-reviewer/SKILL.md").is_file());
        // Hook commands have the plugin root substituted with the final install path.
        let manifest = read_json(&dest.join("plugin.json")).unwrap();
        let hooks = manifest["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 3, "{hooks:?}");
        let pre = hooks.iter().find(|h| h["event"] == "pre_tool").unwrap();
        let final_root = dest.display().to_string().replace('\\', "/");
        assert_eq!(pre["command"].as_str().unwrap(), format!("python \"{final_root}/hooks/guard.py\""));
        assert_eq!(pre["matcher"], "shell");
        assert!(hooks.iter().all(|hook| hook["claude_code"] == true));
        assert_eq!(pre["timeout_ms"], 10_000);
        let post = hooks.iter().find(|h| h["event"] == "post_tool").unwrap();
        assert!(post.get("matcher").map(|m| m.is_null()).unwrap_or(true), "multi-tool matcher falls back to all: {post}");
        let stop = hooks.iter().find(|h| h["event"] == "turn_end").unwrap();
        assert_eq!(stop["command"], "echo done");
        // Unsupported hook events were skipped.
        assert!(!hooks.iter().any(|h| h["command"] == "echo skipped"));
        // MCP entries converted (json maps are key-sorted: demo-http before demo-stdio).
        let mcp = manifest["mcp"].as_array().unwrap();
        let stdio = mcp.iter().find(|m| m["name"] == "demo-stdio").expect("stdio mcp entry");
        assert_eq!(stdio["command"], "node");
        assert_eq!(stdio["args"][0], "server.js");
        assert_eq!(stdio["env"]["DEMO_KEY"], "1");
        let http = mcp.iter().find(|m| m["name"] == "demo-http").expect("http mcp entry");
        assert_eq!(http["url"], "https://mcp.example.test/sse");

        // Disabled plugin: none of its skills are discovered yet.
        assert!(tea_context::discover_skills_in(&ws, &cfg).is_empty());
        crate::plugins::set_enabled(&cfg, "alpha", true).unwrap();
        let names: Vec<String> = tea_context::discover_skills_in(&ws, &cfg).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, vec!["alpha-do-thing", "alpha-reviewer", "alpha-skill"], "{names:?}");
        assert_eq!(crate::plugins::enabled_plugin_hooks(&cfg).len(), 3);
        assert_eq!(crate::plugins::enabled_plugin_mcp(&cfg).len(), 2);
        // Catalog now marks the plugin installed.
        assert!(catalog_plugins(&cfg).plugins.iter().find(|p| p.name == "alpha").unwrap().installed);

        // Whole-repo-scoped plugin ("doc-kit"): only its listed skill is copied, not the repo.
        let doc = install_source_plugin(&cfg, "doc-kit").unwrap();
        assert_eq!(doc.skills, 1, "{doc:?}");
        assert!(cfg.join("plugins/doc-kit/skills/explicit-one/SKILL.md").is_file());
        assert!(!cfg.join("plugins/doc-kit/skills/alpha-skill").exists(), "unrelated repo skills must not be copied");
        assert!(!cfg.join("plugins/doc-kit/extra").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn codex_marketplace_and_hidden_skill_dirs_are_supported() {
        let base = tmp("codex");
        let repo = base.join("codex-repo");
        write(
            &repo.join(".agents/plugins/marketplace.json"),
            r#"{"name":"codex-demo","plugins":[{"name":"cxplug","source":"./plugins/cxplug","description":"Codex plugin"}]}"#,
        );
        let plug = repo.join("plugins/cxplug");
        write(&plug.join(".codex-plugin/plugin.json"), r#"{"name":"cxplug","version":"0.3.0","description":"Codex plugin","author":"OpenAI"}"#);
        write(&plug.join("skills/cx-skill/SKILL.md"), "---\nname: cx-skill\ndescription: codex skill\n---\n");
        // Hidden .curated folder as used by openai/skills.
        write(&repo.join("skills/.curated/curated-skill/SKILL.md"), "---\nname: curated-skill\ndescription: curated\n---\n");
        let cfg = base.join("cfg");
        let rec = add_source_scoped(&cfg, repo.to_str().unwrap(), None, "plugins").unwrap();
        assert_eq!(rec.scope, "plugins");
        assert_eq!(rec.kind, "codex-marketplace");
        assert_eq!(rec.ecosystem, "codex");
        let cat = catalog_plugins(&cfg);
        assert_eq!(cat.plugins.len(), 1);
        assert_eq!(cat.plugins[0].name, "cxplug");
        assert_eq!(cat.plugins[0].ecosystem, "codex");
        assert!(cat.skills.is_empty());
        // A plugins-scoped repository contributes no skills, even if it ships SKILL.md files.
        assert!(catalog_skills(&cfg).skills.is_empty());

        let info = install_source_plugin(&cfg, "cxplug").unwrap();
        assert_eq!(info.version, "0.3.0");
        assert_eq!(info.skills, 1);
        assert!(cfg.join("plugins/cxplug/skills/cx-skill/SKILL.md").is_file());
        // Skills installed only when the same repo is also connected in the skills scope.
        assert!(install_source_skill(&cfg, "curated-skill").is_err());
        let rec_s = add_source_scoped(&cfg, repo.to_str().unwrap(), None, "skills").unwrap();
        assert_eq!(rec_s.scope, "skills");
        assert_ne!(rec_s.id, rec.id);
        let scat = catalog_skills(&cfg);
        let snames: Vec<&str> = scat.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(snames, vec!["curated-skill", "cx-skill"], "{scat:?}");
        assert!(scat.plugins.is_empty());
        install_source_skill(&cfg, "curated-skill").unwrap();
        assert!(cfg.join("skills/curated-skill/SKILL.md").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn codex_official_marketplace_local_source_entries_are_listed() {
        let base = tmp("codex_local_src");
        let repo = base.join("repo");
        write(
            &repo.join(".agents/plugins/marketplace.json"),
            r#"{"name":"openai-curated","interface":{"displayName":"Codex official"},"plugins":[{"name":"linear","source":{"source":"local","path":"./plugins/linear"},"policy":{"installation":"AVAILABLE"},"category":"Productivity"}]}"#,
        );
        let plug = repo.join("plugins/linear");
        write(
            &plug.join(".codex-plugin/plugin.json"),
            r#"{"name":"linear","version":"5.0.1","description":"Search, create and update Linear issues.","author":{"name":"Linear Orbit, Inc"},"mcpServers":"./.mcp.json"}"#,
        );
        write(&plug.join(".mcp.json"), r#"{"mcpServers":{"linear":{"command":"npx","args":["-y","mcp-remote","https://mcp.linear.app/mcp"]}}}"#);
        let cfg = base.join("cfg");
        let rec = add_source_scoped(&cfg, repo.to_str().unwrap(), None, "plugins").unwrap();
        assert_eq!(rec.kind, "codex-marketplace");
        assert_eq!(rec.ecosystem, "codex");
        let cat = catalog_plugins(&cfg);
        assert_eq!(cat.plugins.len(), 1, "{cat:?}");
        let p = &cat.plugins[0];
        assert_eq!(p.name, "linear");
        assert_eq!(p.version, "5.0.1");
        assert_eq!(p.description, "Search, create and update Linear issues.");
        assert_eq!(p.author, "Linear Orbit, Inc");
        assert_eq!(p.ecosystem, "codex");
        assert_eq!(p.mcp, 1);
        // The official Codex marketplace is offered as a one-click preset in the Plugins scope.
        let preset = presets_scoped(&cfg, "plugins").into_iter().find(|p| p.id == "codex-plugins").expect("codex-plugins preset");
        assert_eq!(preset.url, "https://github.com/openai/plugins");
        assert_eq!(preset.scope, "plugins");
        assert_eq!(preset.ecosystem, "codex");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Build a minimal ustar header + padded content block for a tar archive.
    fn tar_entry(name: &str, typeflag: u8, data: &[u8]) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..name.len().min(99)].copy_from_slice(&name.as_bytes()[..name.len().min(99)]);
        let size = format!("{:o}\0", data.len());
        h[124..124 + size.len()].copy_from_slice(size.as_bytes());
        h[156] = typeflag;
        // checksum: spaces during computation
        h[148..156].fill(b' ');
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        let chk = format!("{:06o}\0 ", sum);
        h[148..148 + chk.len()].copy_from_slice(chk.as_bytes());
        let mut out = h;
        out.extend_from_slice(data);
        let pad = (512 - data.len() % 512) % 512;
        out.extend(std::iter::repeat_n(0u8, pad));
        out
    }

    #[test]
    fn extract_tar_gz_strips_top_dir_and_rejects_traversal() {
        use std::io::Write;
        let mut tar = Vec::new();
        tar.extend(tar_entry("repo-main/", b'5', b""));
        tar.extend(tar_entry("repo-main/skills/demo/SKILL.md", b'0', b"---\nname: demo\ndescription: d\n---\n"));
        tar.extend(tar_entry("repo-main/../escape.txt", b'0', b"bad"));
        tar.extend(tar_entry("repo-main/README.md", b'0', b"hello"));
        tar.extend(vec![0u8; 1024]); // end-of-archive marker
        let mut gz = Vec::new();
        {
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
            enc.write_all(&tar).unwrap();
            enc.finish().unwrap();
        }
        let base = tmp("tarball");
        let dest = base.join("out");
        let n = extract_tar_gz(&gz, &dest).unwrap();
        assert_eq!(n, 2, "directory entries are not counted as files; traversal entry skipped");
        assert_eq!(std::fs::read_to_string(dest.join("skills/demo/SKILL.md")).unwrap(), "---\nname: demo\ndescription: d\n---\n");
        assert_eq!(std::fs::read_to_string(dest.join("README.md")).unwrap(), "hello");
        assert!(!base.join("escape.txt").exists(), "path traversal entries must be skipped");
        assert!(dest.join("skills/demo").is_dir());
        // Truncated / non-gzip input errors cleanly.
        assert!(extract_tar_gz(b"not gzip", &base.join("bad")).is_err());
        // github owner/repo parsing.
        assert_eq!(github_owner_repo("https://github.com/anthropics/skills.git"), Some(("anthropics".into(), "skills".into())));
        assert_eq!(github_owner_repo("git@github.com:openai/skills"), Some(("openai".into(), "skills".into())));
        assert_eq!(github_owner_repo("https://gitlab.com/a/b"), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn refresh_rescans_local_sources_and_url_validation_rejects_bad_input() {
        let base = tmp("refresh");
        let repo = base.join("repo");
        write(&repo.join("skills/one/SKILL.md"), "---\nname: one\ndescription: first\n---\n");
        let cfg = base.join("cfg");
        let rec = add_source(&cfg, repo.to_str().unwrap(), None).unwrap();
        assert_eq!(rec.scope, "skills", "a local skills-only repo defaults to the skills scope");
        assert_eq!((rec.kind.as_str(), rec.ecosystem.as_str(), rec.skills), ("skills", "generic", 1));
        write(&repo.join("skills/two/SKILL.md"), "---\nname: two\ndescription: second\n---\n");
        let refreshed = refresh_source(&cfg, &rec.id).unwrap();
        assert_eq!(refreshed.skills, 2);
        assert!(add_source(&cfg, "", None).is_err());
        assert!(add_source(&cfg, "http://insecure.example/x.git", None).is_err());
        assert!(add_source(&cfg, "not a repo at all", None).is_err());
        // Non-GitHub remote URLs are rejected with a clear error (remote repos are lazy GitHub API only).
        assert!(add_source_scoped(&cfg, "https://gitlab.com/a/b", None, "skills").unwrap_err().contains("only GitHub"));
        // Invalid scopes are rejected per input.
        let bad = add_sources_scoped(&cfg, &["https://github.com/a/b".to_string()], None, "nope", &|_| {});
        assert!(bad[0].as_ref().unwrap_err().contains("invalid scope"));
        assert!(remove_source(&cfg, "missing").is_err());
        assert!(remove_source_scoped(&cfg, "skills", "missing").is_err());
        assert!(remove_source_scoped(&cfg, "bogus", &rec.id).is_err());
        // URL normalization for shorthand / presets.
        assert_eq!(normalize_remote("openai/skills").unwrap(), "https://github.com/openai/skills");
        assert_eq!(normalize_remote("claude-skills").unwrap(), "https://github.com/anthropics/skills");
        assert!(same_repo("https://github.com/anthropics/skills.git", "https://github.com/anthropics/skills/"));
        assert!(!same_repo("https://github.com/a/b", "https://github.com/a/c"));
        // Presets cover all three ecosystems and are split into scopes.
        let eco: Vec<&str> = PRESETS.iter().map(|p| p.3).collect();
        assert!(eco.contains(&"claude") && eco.contains(&"codex") && eco.contains(&"deepseek"));
        let scoped_skill_presets = presets_scoped(&cfg, "skills");
        let skill_presets: Vec<&str> = scoped_skill_presets.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(skill_presets, vec!["claude-skills", "codex-skills", "deepseek-harness"]);
        let scoped_plugin_presets = presets_scoped(&cfg, "plugins");
        let plugin_presets: Vec<&str> = scoped_plugin_presets.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(plugin_presets, vec!["claude-plugins-official", "codex-plugins"]);
        assert!(scoped_skill_presets.iter().all(|p| p.scope == "skills"));
        assert!(scoped_plugin_presets.iter().all(|p| p.scope == "plugins" && !p.connected));
        assert!(presets_scoped(&cfg, "invalid").is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn add_sources_batches_local_repos_in_order_with_events() {
        let base = tmp("batch");
        let repo_a = base.join("a/repo");
        let repo_b = base.join("b/repo");
        write(&repo_a.join("skills/one/SKILL.md"), "---\nname: one\ndescription: first\n---\n");
        write(&repo_a.join("skills/two/SKILL.md"), "---\nname: two\ndescription: second\n---\n");
        write(&repo_b.join("skills/three/SKILL.md"), "---\nname: three\ndescription: third\n---\n");
        let cfg = base.join("cfg");

        let a = repo_a.to_string_lossy().to_string();
        let b = repo_b.to_string_lossy().to_string();
        let inputs = vec![
            a.clone(),
            "   ".to_string(),               // invalid: empty after trimming
            a.clone(),                       // duplicate inside this batch
            "not a repo at all".to_string(), // invalid: cannot be normalized
            b.clone(),
        ];
        let events: Mutex<Vec<SourceBatchEvent>> = Mutex::new(Vec::new());
        let results = add_sources(&cfg, &inputs, None, &|ev| {
            events.lock().unwrap_or_else(|e| e.into_inner()).push(ev);
        });
        assert_eq!(results.len(), inputs.len());
        let rec_a = results[0].as_ref().unwrap();
        assert_eq!(rec_a.id, "repo");
        assert_eq!((rec_a.kind.as_str(), rec_a.skills, rec_a.remote), ("skills", 2, false));
        assert!(results[1].as_ref().unwrap_err().contains("enter a repository URL"));
        assert!(results[2].as_ref().unwrap_err().contains("duplicate target in this batch"), "{:?}", results[2]);
        assert!(results[3].is_err());
        let rec_b = results[4].as_ref().unwrap();
        assert_eq!(rec_b.id, "repo-2", "id collision inside the batch gets a numeric suffix");
        assert_eq!((rec_b.kind.as_str(), rec_b.skills), ("skills", 1));

        // Both valid repos are registered once, in input order, with distinct ids.
        let registered = list_sources(&cfg);
        let ids: Vec<&str> = registered.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["repo", "repo-2"]);
        assert_eq!(registered[0].path, rec_a.path);
        assert_eq!(registered[1].path, rec_b.path);

        // Events: Started + Finished(Ok) for the two valid inputs, Finished(Err) for the rest.
        let events = events.into_inner().unwrap_or_else(|e| e.into_inner());
        let started: Vec<usize> = events
            .iter()
            .filter_map(|e| match e {
                SourceBatchEvent::Started { index, .. } => Some(*index),
                _ => None,
            })
            .collect();
        assert_eq!(started.len(), 2, "{started:?}");
        assert!(started.contains(&0) && started.contains(&4), "{started:?}");
        let mut finished_ok: Vec<usize> = events
            .iter()
            .filter_map(|e| match e {
                SourceBatchEvent::Finished { index, result: Ok(_), .. } => Some(*index),
                _ => None,
            })
            .collect();
        assert_eq!(finished_ok, vec![0, 4], "Finished events are emitted in input order");
        finished_ok.sort_unstable();
        assert_eq!(finished_ok, vec![0, 4]);
        for i in [0usize, 4] {
            let start_pos = events.iter().position(|e| matches!(e, SourceBatchEvent::Started { index, .. } if *index == i)).unwrap();
            let fin_pos = events.iter().position(|e| matches!(e, SourceBatchEvent::Finished { index, .. } if *index == i)).unwrap();
            assert!(start_pos < fin_pos, "Started must precede Finished for index {i}");
        }
        for i in [1usize, 2, 3] {
            assert!(
                events.iter().any(|e| matches!(e, SourceBatchEvent::Finished { index, result: Err(_), .. } if *index == i)),
                "missing Err Finished event for index {i}: {events:?}"
            );
            assert!(!started.contains(&i), "invalid input {i} must not emit Started");
        }

        // Connecting the same repositories again is rejected as already connected.
        assert!(add_source(&cfg, &a, None).unwrap_err().contains("already connected"));
        let again = add_sources(&cfg, &[b, a], None, &|_| {});
        assert_eq!(again.len(), 2);
        assert!(again.iter().all(|r| r.as_ref().unwrap_err().contains("already connected")), "{again:?}");
        assert_eq!(list_sources(&cfg).len(), 2);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn github_info_parsing_and_tarball_branch_order() {
        let info = parse_github_repo_info(&json!({"size": 123_456, "default_branch": "master"})).unwrap();
        assert_eq!(info, GithubRepoInfo { size_kb: 123_456, default_branch: "master".into() });
        assert!(info.size_kb <= BIG_REPO_KB);
        let big = parse_github_repo_info(&json!({"size": BIG_REPO_KB + 1, "default_branch": "main"})).unwrap();
        assert!(big.size_kb > BIG_REPO_KB);
        // Missing default_branch falls back to `main`; missing/invalid size means "unknown".
        assert_eq!(parse_github_repo_info(&json!({"size": 10})).unwrap().default_branch, "main");
        assert_eq!(parse_github_repo_info(&json!({"size": 10, "default_branch": "  "})).unwrap().default_branch, "main");
        assert!(parse_github_repo_info(&json!({"default_branch": "main"})).is_none());
        assert!(parse_github_repo_info(&json!({"size": "big"})).is_none());
        assert!(parse_github_repo_info(&Value::Null).is_none());

        // The default branch is probed first, then main / master, without duplicates.
        assert_eq!(tarball_branches(None), vec!["main", "master"]);
        assert_eq!(tarball_branches(Some("main")), vec!["main", "master"]);
        assert_eq!(tarball_branches(Some("master")), vec!["master", "main"]);
        assert_eq!(tarball_branches(Some("develop")), vec!["develop", "main", "master"]);
        assert_eq!(tarball_branches(Some("  ")), vec!["main", "master"]);
    }

    #[test]
    fn catalog_scan_cache_is_reused_and_invalidated_on_mutations() {
        let base = tmp("cache");
        let repo = base.join("repo");
        write(&repo.join("skills/one/SKILL.md"), "---\nname: one\ndescription: first\n---\n");
        let cfg = base.join("cfg");
        let rec = add_source(&cfg, repo.to_str().unwrap(), None).unwrap();
        let key = scan_cache_key(&rec);
        // add_source cleared the cache.
        assert!(!scan_cache().lock().unwrap_or_else(|e| e.into_inner()).contains_key(&key));

        let first = catalog(&cfg);
        assert_eq!(first.skills.len(), 1);
        assert!(scan_cache().lock().unwrap_or_else(|e| e.into_inner()).contains_key(&key));
        // Repeat calls reuse the cached raw scan and produce the same catalog.
        let second = catalog(&cfg);
        assert_eq!(second.skills, first.skills);
        assert_eq!(second.plugins, first.plugins);

        // A new nested skill changes nothing under the source root mtime, so the cached
        // scan is served until refresh_source() clears the cache and rescans.
        write(&repo.join("skills/two/SKILL.md"), "---\nname: two\ndescription: second\n---\n");
        assert_eq!(catalog(&cfg).skills.len(), 1, "cached scan is reused until invalidated");
        let refreshed = refresh_source(&cfg, &rec.id).unwrap();
        assert_eq!(refreshed.skills, 2);
        assert!(!scan_cache().lock().unwrap_or_else(|e| e.into_inner()).contains_key(&key), "refresh clears the cache");
        assert_eq!(catalog(&cfg).skills.len(), 2);

        // Removing the source clears its cached scan.
        remove_source(&cfg, &rec.id).unwrap();
        assert!(!scan_cache().lock().unwrap_or_else(|e| e.into_inner()).contains_key(&key), "remove clears the cache");
        assert!(catalog(&cfg).skills.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scoped_records_refresh_independently_and_preset_connected_state_is_scoped() {
        let base = tmp("scope_isolation");
        let repo = base.join("repo");
        claude_source(&repo);
        let cfg = base.join("cfg");

        let rec_p = add_source_scoped(&cfg, repo.to_str().unwrap(), None, "plugins").unwrap();
        let rec_s = add_source_scoped(&cfg, repo.to_str().unwrap(), None, "skills").unwrap();
        assert_eq!(rec_p.scope, "plugins");
        assert_eq!(rec_s.scope, "skills");
        assert_ne!(rec_p.id, rec_s.id);
        assert_eq!((rec_p.skills, rec_p.plugins), (0, 2));
        assert_eq!((rec_s.skills, rec_s.plugins), (3, 0));

        // Independent stored records: same local folder, different ids/scopes.
        let skills_ids: Vec<String> = list_sources_scoped(&cfg, "skills").iter().map(|s| s.id.clone()).collect();
        assert_eq!(skills_ids, vec![rec_s.id.clone()]);
        let plugins_ids: Vec<String> = list_sources_scoped(&cfg, "plugins").iter().map(|s| s.id.clone()).collect();
        assert_eq!(plugins_ids, vec![rec_p.id.clone()]);

        // Sentinels so we can tell which record a refresh touched.
        let mut all = list_sources(&cfg);
        for s in &mut all {
            s.updated_at = if s.scope == "skills" { 111 } else { 222 };
        }
        save_sources(&cfg, &all).unwrap();

        // Change the local repo: add a new skill and a new plugin.
        write(&repo.join("extra/second-skill/SKILL.md"), "---\nname: second-skill\ndescription: second\n---\n");
        write(
            &repo.join(".claude-plugin/marketplace.json"),
            r#"{
  "name": "demo-market",
  "owner": {"name": "Demo"},
  "plugins": [
    {"name": "alpha", "description": "Alpha plugin", "source": "./plugins/alpha"},
    {"name": "doc-kit", "description": "Explicit skills from the repo root", "source": "./", "skills": ["./skills/explicit-one"]},
    {"name": "beta", "description": "Beta plugin", "source": "./plugins/beta"}
  ]
}"#,
        );
        write(&repo.join("plugins/beta/.claude-plugin/plugin.json"), r#"{"name":"beta","version":"0.1.0","description":"Beta"}"#);
        write(&repo.join("plugins/beta/skills/beta-skill/SKILL.md"), "---\nname: beta-skill\ndescription: beta\n---\n");

        // Refreshing the plugins record only touches the plugins record.
        let refreshed_p = refresh_source_scoped(&cfg, "plugins", &rec_p.id).unwrap();
        assert_eq!(refreshed_p.scope, "plugins");
        assert_eq!((refreshed_p.skills, refreshed_p.plugins), (0, 3));
        assert_ne!(refreshed_p.updated_at, 222);
        let skills_after_p = list_sources_scoped(&cfg, "skills");
        assert_eq!(skills_after_p[0].updated_at, 111, "refreshing plugins must not refresh the skills record");
        assert_eq!(skills_after_p[0].skills, 3, "stored counts of the skills record are unchanged until it is refreshed");

        // Refreshing the skills record only touches the skills record.
        let refreshed_s = refresh_source_scoped(&cfg, "skills", &rec_s.id).unwrap();
        assert_eq!((refreshed_s.skills, refreshed_s.plugins), (5, 0), "alpha-skill, explicit-one, beta-skill, loose-skill, second-skill");
        let plugins_after_s = list_sources_scoped(&cfg, "plugins");
        assert_eq!(plugins_after_s[0].updated_at, refreshed_p.updated_at);
        assert_eq!(plugins_after_s[0].plugins, 3);
        assert!(catalog_plugins(&cfg).plugins.iter().any(|p| p.name == "beta"));
        assert!(catalog_skills(&cfg).skills.iter().any(|s| s.name == "second-skill"));

        // Preset connected state only considers records in the same scope.
        let wrong = add_source_scoped(&cfg, "claude-plugins-official", None, "skills").unwrap();
        assert_eq!(wrong.scope, "skills");
        assert!(wrong.remote && wrong.path.is_empty());
        assert!(!presets_scoped(&cfg, "plugins").iter().find(|p| p.id == "claude-plugins-official").unwrap().connected);
        let right = add_source_scoped(&cfg, "claude-plugins-official", None, "plugins").unwrap();
        assert_eq!(right.scope, "plugins");
        assert!(presets_scoped(&cfg, "plugins").iter().find(|p| p.id == "claude-plugins-official").unwrap().connected);
        remove_source_scoped(&cfg, "plugins", &right.id).unwrap();
        assert!(!presets_scoped(&cfg, "plugins").iter().find(|p| p.id == "claude-plugins-official").unwrap().connected);
        // The skills-scope record of the same URL is still there.
        assert!(list_sources_scoped(&cfg, "skills").iter().any(|s| s.id == wrong.id && s.scope == "skills"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_records_without_scope_are_inferred_from_kind() {
        let base = tmp("legacy_scope");
        let skill_repo = base.join("skill-repo");
        write(&skill_repo.join("skills/legacy-skill/SKILL.md"), "---\nname: legacy-skill\ndescription: legacy\n---\n");
        let market_repo = base.join("market-repo");
        claude_source(&market_repo);
        let cfg = base.join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let legacy = json!({
            "sources": [
                {"id": "legacy-skills", "name": "Legacy Skills", "url": skill_repo.display().to_string(), "path": skill_repo.display().to_string(), "kind": "skills", "ecosystem": "codex", "added_at": 1, "updated_at": 1, "skills": 1, "plugins": 0, "remote": false},
                {"id": "legacy-market", "name": "Legacy Market", "url": market_repo.display().to_string(), "path": market_repo.display().to_string(), "kind": "claude-marketplace", "ecosystem": "claude", "added_at": 1, "updated_at": 1, "skills": 0, "plugins": 2, "remote": false},
                {"id": "legacy-plugin", "name": "Legacy Plugin", "url": "", "path": "", "kind": "dsh-plugin", "ecosystem": "deepseek", "added_at": 1, "updated_at": 1, "skills": 0, "plugins": 0, "remote": false}
            ]
        });
        write(&registry_path(&cfg), &serde_json::to_string_pretty(&legacy).unwrap());

        let all = list_sources(&cfg);
        assert_eq!(all.len(), 3);
        assert_eq!(all.iter().find(|s| s.id == "legacy-skills").unwrap().scope, "skills");
        assert_eq!(all.iter().find(|s| s.id == "legacy-market").unwrap().scope, "plugins");
        assert_eq!(all.iter().find(|s| s.id == "legacy-plugin").unwrap().scope, "plugins", "dsh-plugin is a plugin kind");
        let skills_ids: Vec<String> = list_sources_scoped(&cfg, "skills").iter().map(|s| s.id.clone()).collect();
        assert_eq!(skills_ids, vec!["legacy-skills"]);
        let plugins_ids: Vec<String> = list_sources_scoped(&cfg, "plugins").iter().map(|s| s.id.clone()).collect();
        assert_eq!(plugins_ids, vec!["legacy-market", "legacy-plugin"]);

        let scat = catalog_skills(&cfg);
        let snames: Vec<&str> = scat.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(snames, vec!["legacy-skill"], "plugins-scope legacy marketplace must not leak skills: {scat:?}");
        assert!(scat.plugins.is_empty());
        let pcat = catalog_plugins(&cfg);
        let pnames: Vec<&str> = pcat.plugins.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(pnames, vec!["alpha", "doc-kit"], "{pcat:?}");
        assert!(pcat.skills.is_empty());

        // The inferred scope is persisted on the next registry write.
        remove_source_scoped(&cfg, "plugins", "legacy-market").unwrap();
        let raw: Value = serde_json::from_str(&std::fs::read_to_string(registry_path(&cfg)).unwrap()).unwrap();
        let saved = raw["sources"].as_array().unwrap();
        assert!(saved.iter().any(|s| s["id"] == "legacy-skills" && s["scope"] == "skills"));
        assert!(saved.iter().any(|s| s["id"] == "legacy-plugin" && s["scope"] == "plugins"));
        assert!(!saved.iter().any(|s| s["id"] == "legacy-market"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn remote_connect_is_lightweight_and_scoped_without_clone() {
        let base = tmp("remote_connect");
        let cfg = base.join("cfg");
        // Connect by URL only: no network, no clone, no downloaded repo files.
        let rec_s = add_source_scoped(&cfg, "https://github.com/example/demo-repo", None, "skills").unwrap();
        assert!(rec_s.remote);
        assert_eq!(rec_s.scope, "skills");
        assert_eq!(rec_s.url, "https://github.com/example/demo-repo");
        assert_eq!(rec_s.path, "", "remote sources keep no local clone path");
        assert_eq!(rec_s.kind, "github");
        assert_eq!(rec_s.ecosystem, "generic");
        assert_eq!((rec_s.skills, rec_s.plugins), (0, 0), "no metadata is fetched at connect time");
        assert!(!cfg.join("sources").exists(), "connecting must not create clone directories");
        assert!(!cfg.join("sources-meta").exists(), "connecting must not write metadata files");

        // Same URL independently connectable in the plugins scope.
        let rec_p = add_source_scoped(&cfg, "example/demo-repo", None, "plugins").unwrap();
        assert_eq!(rec_p.scope, "plugins");
        assert_eq!(rec_p.url, rec_s.url);
        assert!(rec_p.remote && rec_p.path.is_empty());
        assert_ne!(rec_p.id, rec_s.id);
        assert_eq!(list_sources_scoped(&cfg, "skills").len(), 1);
        assert_eq!(list_sources_scoped(&cfg, "plugins").len(), 1);
        assert!(add_source_scoped(&cfg, "https://github.com/example/demo-repo", None, "skills").unwrap_err().contains("already connected"));
        assert!(add_source_scoped(&cfg, "https://github.com/example/demo-repo", None, "plugins").unwrap_err().contains("already connected"));

        // Presets carry their scope and metadata without downloading anything.
        let preset = add_source_scoped(&cfg, "codex-skills", None, "skills").unwrap();
        assert_eq!(preset.url, "https://github.com/openai/skills");
        assert_eq!(preset.kind, "skills");
        assert_eq!(preset.ecosystem, "codex");
        assert_eq!(preset.name, "Codex skills");
        assert!(preset.remote && preset.path.is_empty());
        assert!(presets_scoped(&cfg, "skills").iter().find(|p| p.id == "codex-skills").unwrap().connected);
        assert!(presets_scoped(&cfg, "skills").iter().all(|p| p.id != "claude-plugins-official"));
        assert!(!presets_scoped(&cfg, "plugins").iter().find(|p| p.id == "claude-plugins-official").unwrap().connected);
        assert!(!cfg.join("sources").exists(), "no clone dir created for presets either");
        let _ = std::fs::remove_dir_all(&base);
    }

    // ---------------------------------------------------------------- remote GitHub (mock HTTP / pure parsers)

    static REMOTE_ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl EnvGuard {
        fn set(pairs: &[(&'static str, &str)]) -> Self {
            let mut old = Vec::new();
            for (k, v) in pairs {
                old.push((*k, std::env::var_os(k)));
                std::env::set_var(k, v);
            }
            Self(old)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (k, v) in &self.0 {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    /// Tiny blocking-free HTTP/1.1 mock server for `TEA_GITHUB_API_BASE` /
    /// `TEA_GITHUB_RAW_BASE` (one request per connection, `Connection: close`).
    struct MockHttp {
        base: String,
        routes: Arc<Mutex<HashMap<String, (u16, Vec<u8>)>>>,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl MockHttp {
        fn start() -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let routes: Arc<Mutex<HashMap<String, (u16, Vec<u8>)>>> = Arc::new(Mutex::new(HashMap::new()));
            let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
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
                            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                            let mut buf: Vec<u8> = Vec::new();
                            let mut tmp = [0u8; 4096];
                            loop {
                                match stream.read(&mut tmp) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        buf.extend_from_slice(&tmp[..n]);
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
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(std::time::Duration::from_millis(2)),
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
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    fn mock_tree_json(paths: &[&str]) -> String {
        let entries: Vec<Value> = paths.iter().map(|p| json!({"path": p, "type": "blob", "mode": "100644", "size": 32})).collect();
        json!({"sha": "tree", "tree": entries, "truncated": false}).to_string()
    }

    fn mock_claude_repo_files() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                ".claude-plugin/marketplace.json",
                r#"{
  "name": "demo-market",
  "owner": {"name": "Demo"},
  "plugins": [
    {"name": "alpha", "description": "Alpha plugin", "source": "./plugins/alpha"},
    {"name": "doc-kit", "description": "Explicit skills from the repo root", "source": "./", "skills": ["./skills/explicit-one"]}
  ]
}"#,
            ),
            ("plugins/alpha/.claude-plugin/plugin.json", r#"{"name":"alpha","version":"1.1.0","description":"Alpha plugin","author":{"name":"Demo Author"}}"#),
            ("plugins/alpha/skills/alpha-skill/SKILL.md", "---\nname: alpha-skill\ndescription: alpha skill body\n---\n# Alpha\n"),
            ("plugins/alpha/skills/alpha-skill/references/notes.md", "reference notes\n"),
            ("plugins/alpha/commands/do-thing.md", "---\ndescription: Run the thing\n---\nUse $ARGUMENTS wisely.\n"),
            ("plugins/alpha/agents/reviewer.md", "---\nname: reviewer\ndescription: Reviews changes\n---\nYou review code.\n"),
            (
                "plugins/alpha/hooks/hooks.json",
                r#"{"hooks":{
  "PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"python \"${CLAUDE_PLUGIN_ROOT}/hooks/guard.py\"","timeout":10}]}],
  "PostToolUse":[{"matcher":"Bash|Write","hooks":[{"type":"command","command":"echo post"}]}],
  "Stop":[{"hooks":[{"type":"command","command":"echo done"}]}],
  "UserPromptSubmit":[{"hooks":[{"type":"command","command":"echo skipped"}]}]
}}"#,
            ),
            (
                "plugins/alpha/.mcp.json",
                r#"{"mcpServers":{"demo-stdio":{"command":"node","args":["server.js"],"env":{"DEMO_KEY":"1"}},"demo-http":{"type":"http","url":"https://mcp.example.test/sse"}}}"#,
            ),
            ("plugins/alpha/scripts/helper.txt", "helper payload\n"),
            ("skills/explicit-one/SKILL.md", "---\nname: explicit-one\ndescription: explicit skill\n---\n"),
            ("skills/explicit-one/scripts/tool.txt", "x\n"),
            ("extra/loose-skill/SKILL.md", "---\nname: loose-skill\ndescription: loose skill\n---\n"),
            ("extra/loose-skill/references/notes.md", "loose notes\n"),
            ("extra/loose-skill/.hidden/secret.txt", "do not download\n"),
            ("extra/other-skill/SKILL.md", "---\nname: other-skill\ndescription: other\n---\n"),
        ]
    }

    fn mock_setup_repo(mock: &MockHttp, owner: &str, repo: &str, files: &[(&'static str, &'static str)]) {
        mock.route(&format!("/repos/{owner}/{repo}"), r#"{"default_branch":"main","size":1}"#);
        let paths: Vec<&str> = files.iter().map(|(p, _)| *p).collect();
        mock.route(&format!("/repos/{owner}/{repo}/git/trees/main?recursive=1"), &mock_tree_json(&paths));
        for (path, body) in files {
            mock.route(&format!("/{owner}/{repo}/main/{path}"), body);
        }
    }

    #[test]
    fn remote_tree_parsers_handle_truncation_symlinks_and_skill_layouts() {
        let tree_json = json!({
            "truncated": true,
            "tree": [
                {"path": "skills/a/SKILL.md", "type": "blob", "mode": "100644", "size": 10},
                {"path": "link", "type": "blob", "mode": "120000", "size": 3},
                {"path": "../escape", "type": "blob", "mode": "100644", "size": 3},
                {"path": "some/dir", "type": "tree", "mode": "040000"},
                {"path": "sub", "type": "commit", "mode": "160000"}
            ]
        });
        let tree = parse_remote_tree(&tree_json);
        assert!(tree.truncated);
        assert!(tree.has_file("skills/a/SKILL.md"));
        assert!(!tree.has_file("../escape"));
        assert!(tree.dir_exists("skills/a"));
        assert!(tree.dir_exists(""));
        assert!(!tree.dir_exists("missing"));
        assert!(tree.blobs.iter().find(|b| b.path == "link").unwrap().symlink);
        assert_eq!(remote_repo_skill_dirs(&tree), vec!["skills/a".to_string()]);

        let tree2 = parse_remote_tree(&json!({"tree": [
            {"path": "SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "skills/a/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "skills/a/inner/SKILL.md", "type": "blob", "mode": "100644"}
        ]}));
        assert_eq!(remote_repo_skill_dirs(&tree2), vec![String::new()], "a root SKILL.md stops the repository-wide scan at the root");

        let tree3 = parse_remote_tree(&json!({"tree": [
            {"path": "skills/a/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "skills/a/inner/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "skills/b/deep/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "node_modules/pkg/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": ".curated/c/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "a/b/c/d/e/f/g/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "docs/top/SKILL.md", "type": "blob", "mode": "120000"}
        ]}));
        assert_eq!(
            remote_repo_skill_dirs(&tree3),
            vec![".curated/c".to_string(), "skills/a".to_string(), "skills/b/deep".to_string()],
            "nested skill dirs, skip-listed dirs, too-deep dirs and symlinked SKILL.md are excluded"
        );
        assert_eq!(tree3.blobs_under("skills/a").len(), 2);
        assert_eq!(tree3.blobs_under("").len(), 7);

        // Plugin default skill layout: skills/<kid> and skills/<category>/<kid>, skipping hidden and nested.
        let tree4 = parse_remote_tree(&json!({"tree": [
            {"path": "plugins/p/skills/one/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "plugins/p/skills/one/nested/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "plugins/p/skills/cat/two/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "plugins/p/skills/.hidden/h/SKILL.md", "type": "blob", "mode": "100644"},
            {"path": "plugins/p/commands/cmd.md", "type": "blob", "mode": "100644"},
            {"path": "plugins/p/agents/ag.md", "type": "blob", "mode": "100644"}
        ]}));
        assert_eq!(remote_default_plugin_skill_dirs(&tree4, "plugins/p"), vec!["plugins/p/skills/one".to_string(), "plugins/p/skills/cat/two".to_string()]);
        assert_eq!(remote_count_markdown(&tree4, "plugins/p/commands"), 1);
        assert_eq!(remote_count_markdown(&tree4, "plugins/p/agents"), 1);
        let mut expanded = Vec::new();
        remote_expand_skill_rel(&tree4, "plugins/p", "skills/cat", &mut expanded);
        assert_eq!(expanded, vec!["plugins/p/skills/cat/two".to_string()]);
        expanded.clear();
        remote_expand_skill_rel(&tree4, "plugins/p", "skills/one", &mut expanded);
        assert_eq!(expanded, vec!["plugins/p/skills/one".to_string()]);
    }

    #[test]
    fn remote_repository_browses_and_installs_lazily_via_github_api() {
        let _env_guard = REMOTE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mock = MockHttp::start();
        let files = mock_claude_repo_files();
        mock_setup_repo(&mock, "acme", "demo", &files);
        let _env = EnvGuard::set(&[("TEA_GITHUB_API_BASE", mock.base.as_str()), ("TEA_GITHUB_RAW_BASE", mock.base.as_str())]);

        let base = tmp("remote_lazy");
        let cfg = base.join("cfg");
        let rec_s = add_source_scoped(&cfg, "https://github.com/acme/demo", None, "skills").unwrap();
        let rec_p = add_source_scoped(&cfg, "https://github.com/acme/demo", None, "plugins").unwrap();
        assert_ne!(rec_s.id, rec_p.id);
        assert!(mock.requests().is_empty(), "connecting must not touch the network");

        // ---- browse skills scope: metadata only ----
        let scat = catalog_skills(&cfg);
        let snames: Vec<&str> = scat.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(snames, vec!["alpha-skill", "explicit-one", "loose-skill", "other-skill"], "{scat:?}");
        assert!(scat.plugins.is_empty());
        assert!(scat.warnings.is_empty(), "{:?}", scat.warnings);
        assert!(scat.skills.iter().all(|s| s.dir.is_empty() && s.remote_url.as_deref() == Some("https://github.com/acme/demo")));
        let loose = scat.skills.iter().find(|s| s.name == "loose-skill").unwrap();
        assert_eq!(loose.remote_dir.as_deref(), Some("extra/loose-skill"));
        assert_eq!(loose.rel_dir, "extra/loose-skill");
        let alpha_sk = scat.skills.iter().find(|s| s.name == "alpha-skill").unwrap();
        assert_eq!(alpha_sk.plugin.as_deref(), Some("alpha"));
        assert_eq!(alpha_sk.remote_dir.as_deref(), Some("plugins/alpha/skills/alpha-skill"));
        // Only a small metadata cache exists on disk; no repository files were saved.
        let meta_s = remote_meta_path(&cfg, "skills", &rec_s.id);
        assert!(meta_s.is_file(), "metadata cache written under sources-meta");
        assert!(std::fs::metadata(&meta_s).unwrap().len() < 128 * 1024);
        assert!(!cfg.join("sources").exists(), "browsing must not create clone directories");
        let before = mock.requests().len();
        assert_eq!(catalog_skills(&cfg).skills.len(), 4);
        assert_eq!(mock.requests().len(), before, "cached metadata must not refetch");

        // ---- browse plugins scope ----
        let pcat = catalog_plugins(&cfg);
        let pnames: Vec<&str> = pcat.plugins.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(pnames, vec!["alpha", "doc-kit"], "{pcat:?}");
        assert!(pcat.skills.is_empty());
        assert!(pcat.warnings.is_empty(), "{:?}", pcat.warnings);
        let alpha = pcat.plugins.iter().find(|p| p.name == "alpha").unwrap();
        assert_eq!(alpha.version, "1.1.0");
        assert_eq!(alpha.author, "Demo Author");
        assert_eq!((alpha.skills, alpha.hooks, alpha.mcp), (3, 3, 2), "{alpha:?}");
        assert_eq!(alpha.remote_url.as_deref(), Some("https://github.com/acme/demo"));
        assert_eq!(alpha.remote_path.as_deref(), Some("plugins/alpha"));
        assert!(alpha.dir.is_empty());
        let doc = pcat.plugins.iter().find(|p| p.name == "doc-kit").unwrap();
        assert!(doc.scoped_to_repo_root);
        assert_eq!(doc.skills, 1);
        assert_eq!(doc.remote_path, None);
        assert!(cfg.join("sources-meta").is_dir());
        assert!(!cfg.join("sources").exists());

        // ---- install one remote skill: only its own files are downloaded ----
        let before_install = mock.requests().len();
        let info = install_source_skill(&cfg, "loose-skill").unwrap();
        assert_eq!(info.name, "loose-skill");
        assert_eq!(info.source, "global");
        assert!(cfg.join("skills/loose-skill/SKILL.md").is_file());
        assert_eq!(std::fs::read_to_string(cfg.join("skills/loose-skill/references/notes.md")).unwrap(), "loose notes\n");
        assert!(!cfg.join("skills/loose-skill/.hidden").exists(), "hidden files are not downloaded");
        assert!(!cfg.join("skills/other-skill").exists());
        let new_reqs: Vec<String> = mock.requests()[before_install..].to_vec();
        assert!(new_reqs.iter().any(|r| r.ends_with("/acme/demo/main/extra/loose-skill/SKILL.md")), "{new_reqs:?}");
        assert!(new_reqs.iter().any(|r| r.ends_with("/acme/demo/main/extra/loose-skill/references/notes.md")), "{new_reqs:?}");
        assert!(!new_reqs.iter().any(|r| r.contains("other-skill") || r.contains(".hidden")), "only the selected skill is fetched: {new_reqs:?}");
        assert!(catalog_skills(&cfg).skills.iter().find(|s| s.name == "loose-skill").unwrap().installed);

        // ---- install one remote plugin: only that plugin's subtree is downloaded ----
        let before_plugin = mock.requests().len();
        let pinfo = install_source_plugin(&cfg, "alpha").unwrap();
        assert_eq!(pinfo.name, "alpha");
        assert!(!pinfo.enabled);
        assert_eq!((pinfo.version.as_str(), pinfo.hooks, pinfo.mcp, pinfo.skills), ("1.1.0", 3, 2, 3), "{pinfo:?}");
        let dest = cfg.join("plugins/alpha");
        assert!(dest.join("plugin.json").is_file());
        assert!(dest.join("skills/alpha-skill/references/notes.md").is_file());
        assert!(dest.join("skills/alpha-do-thing/SKILL.md").is_file());
        assert!(dest.join("skills/alpha-reviewer/SKILL.md").is_file());
        let plugin_reqs: Vec<String> = mock.requests()[before_plugin..].to_vec();
        assert!(plugin_reqs.iter().any(|r| r.ends_with("/acme/demo/main/plugins/alpha/skills/alpha-skill/SKILL.md")), "{plugin_reqs:?}");
        assert!(
            plugin_reqs.iter().all(|r| !r.contains("other-skill") && !r.contains("extra/loose-skill") && !r.contains("skills/explicit-one")),
            "only the selected plugin is fetched: {plugin_reqs:?}"
        );
        let sources_dir_empty = !cfg.join("sources").exists() || std::fs::read_dir(cfg.join("sources")).unwrap().next().is_none();
        assert!(sources_dir_empty, "temporary download dir cleaned up");

        // Whole-repo-scoped plugin (doc-kit): only listed skill + runtime dirs are fetched.
        let before_doc = mock.requests().len();
        let docinfo = install_source_plugin(&cfg, "doc-kit").unwrap();
        assert_eq!(docinfo.skills, 1);
        assert!(cfg.join("plugins/doc-kit/skills/explicit-one/SKILL.md").is_file());
        assert!(!cfg.join("plugins/doc-kit/extra").exists());
        let doc_reqs: Vec<String> = mock.requests()[before_doc..].to_vec();
        assert!(doc_reqs.iter().any(|r| r.ends_with("/acme/demo/main/skills/explicit-one/SKILL.md")), "{doc_reqs:?}");
        assert!(doc_reqs.iter().all(|r| !r.contains("extra/loose-skill") && !r.contains("other-skill") && !r.contains("plugins/alpha")), "{doc_reqs:?}");

        // ---- refresh skills scope: metadata refetch, other scope untouched ----
        let mut all = list_sources(&cfg);
        for s in &mut all {
            if s.scope == "plugins" {
                s.updated_at = 222;
            }
        }
        save_sources(&cfg, &all).unwrap();
        let mut new_files = files.clone();
        new_files.push(("extra/new-skill/SKILL.md", "---\nname: new-skill\ndescription: new\n---\n"));
        let paths: Vec<&str> = new_files.iter().map(|(p, _)| *p).collect();
        mock.route("/repos/acme/demo/git/trees/main?recursive=1", &mock_tree_json(&paths));
        mock.route("/acme/demo/main/extra/new-skill/SKILL.md", "---\nname: new-skill\ndescription: new\n---\n");
        let refreshed = refresh_source_scoped(&cfg, "skills", &rec_s.id).unwrap();
        assert_eq!(refreshed.scope, "skills");
        assert_eq!(refreshed.skills, 5, "alpha-skill, explicit-one, loose-skill, other-skill, new-skill");
        assert_eq!(refreshed.plugins, 0);
        let plugins_rec = list_sources_scoped(&cfg, "plugins");
        assert_eq!(plugins_rec[0].updated_at, 222, "refreshing skills must not refresh the plugins record");
        let scat3 = catalog_skills(&cfg);
        assert!(scat3.skills.iter().any(|s| s.name == "new-skill"), "{scat3:?}");

        // ---- removing the skills record keeps the plugins record usable ----
        remove_source_scoped(&cfg, "skills", &rec_s.id).unwrap();
        assert!(!meta_s.exists(), "metadata cache of the removed record is deleted");
        assert!(catalog_skills(&cfg).skills.is_empty());
        let pcat2 = catalog_plugins(&cfg);
        assert_eq!(pcat2.plugins.len(), 2, "plugins-scope record and metadata cache stay intact");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn install_github_plugin_dir_downloads_only_the_plugin_directory() {
        let _env_guard = REMOTE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mock = MockHttp::start();
        let files: &[(&str, &str)] = &[
            ("README.md", "# tea\n"),
            ("crates/tea-cli/src/main.rs", "fn main() {}\n"),
            (
                "plugins/tea-audit/plugin.json",
                r#"{"name":"tea-audit","version":"1.0.0","description":"Security audit plugin","author":"Tea","skills":["skills/audit"]}"#,
            ),
            ("plugins/tea-audit/skills/audit/SKILL.md", "---\nname: audit\ndescription: audit\n---\n# Audit\n"),
            ("plugins/tea-audit/prompts/audit_system.md", "audit prompt\n"),
            ("plugins/other/plugin.json", r#"{"name":"other"}"#),
        ];
        mock_setup_repo(&mock, "acme", "tea", files);
        let _env = EnvGuard::set(&[("TEA_GITHUB_API_BASE", mock.base.as_str()), ("TEA_GITHUB_RAW_BASE", mock.base.as_str())]);

        let base = tmp("github_plugin_dir");
        let cfg = base.join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let info = install_github_plugin_dir(&cfg, "https://github.com/acme/tea", "plugins/tea-audit", "tea-audit").unwrap();
        assert_eq!(info.name, "tea-audit");
        assert!(!info.enabled, "downloaded plugins stay disabled until enabled");
        assert_eq!(info.skills, 1);
        let dir = cfg.join("plugins/tea-audit");
        assert!(dir.join("plugin.json").is_file());
        assert!(dir.join("skills/audit/SKILL.md").is_file());
        assert!(dir.join("prompts/audit_system.md").is_file(), "extra plugin files are kept");
        assert!(!cfg.join("plugins/other").exists(), "other plugin directories are not downloaded");
        let leftovers: Vec<_> = std::fs::read_dir(cfg.join("sources")).map(|rd| rd.filter_map(|e| e.ok()).collect()).unwrap_or_default();
        assert!(leftovers.is_empty(), "no repository source clone or temp files are left: {leftovers:?}");
        let raw = std::fs::read_to_string(dir.join("plugin.json")).unwrap();
        assert!(raw.contains("\"skills\"") && raw.contains("skills/audit"), "{raw}");
        // Files outside `plugins/tea-audit/` are never requested.
        let requested = mock.requests();
        assert!(!requested.iter().any(|r| r.contains("crates/tea-cli") || r.contains("plugins/other")), "{requested:?}");

        // Status helpers see the installed-but-disabled plugin; enabling alone is not
        // enough — the compiled engine binary must exist too.
        let st = crate::plugins::audit_plugin_status(&cfg);
        assert!(st.installed && !st.enabled && !st.ready, "{st:?}");
        assert!(!crate::plugins::audit_plugin_active(&cfg));
        crate::plugins::set_enabled(&cfg, "tea-audit", true).unwrap();
        assert!(!crate::plugins::audit_plugin_active(&cfg), "enabled without a compiled engine stays dormant");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        #[cfg(windows)]
        std::fs::write(dir.join("bin/tea-audit-plugin.cmd"), "@echo off\r\n").unwrap();
        #[cfg(unix)]
        std::fs::write(dir.join("bin/tea-audit-plugin"), "#!/bin/sh\n").unwrap();
        assert!(crate::plugins::audit_plugin_status(&cfg).ready);
        assert!(crate::plugins::audit_plugin_active(&cfg));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// `install_github_plugin_dir_at` with a pinned ref fetches the tree and raw
    /// files from that ref (never asking for the default branch), calls the
    /// verify callback on the downloaded files before anything is installed, and
    /// leaves nothing installed when verification fails.
    #[test]
    fn install_github_plugin_dir_at_pins_ref_and_verifies_before_installing() {
        let _env_guard = REMOTE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mock = MockHttp::start();
        let pinned: &[(&str, &str)] = &[
            (
                "plugins/tea-audit/plugin.json",
                r#"{"name":"tea-audit","version":"2.0.0-pinned","description":"Pinned audit plugin","author":"Tea","skills":["skills/audit"]}"#,
            ),
            ("plugins/tea-audit/skills/audit/SKILL.md", "---\nname: audit\ndescription: audit pinned\n---\n# Audit\n"),
            ("plugins/tea-audit/prompts/audit_system.md", "pinned prompt\n"),
        ];
        let default: &[(&str, &str)] = &[
            (
                "plugins/tea-audit/plugin.json",
                r#"{"name":"tea-audit","version":"1.0.0-default","description":"Default audit plugin","author":"Tea","skills":["skills/audit"]}"#,
            ),
            ("plugins/tea-audit/skills/audit/SKILL.md", "---\nname: audit\ndescription: audit default\n---\n# Audit\n"),
            ("plugins/tea-audit/prompts/audit_system.md", "default prompt\n"),
        ];
        // Default-branch routes exist too, so a fallback would install the wrong version.
        mock.route("/repos/acme/tea", r#"{"default_branch":"main","size":1}"#);
        let default_paths: Vec<&str> = default.iter().map(|(p, _)| *p).collect();
        mock.route("/repos/acme/tea/git/trees/main?recursive=1", &mock_tree_json(&default_paths));
        for (path, body) in default {
            mock.route(&format!("/acme/tea/main/{path}"), body);
        }
        let pinned_paths: Vec<&str> = pinned.iter().map(|(p, _)| *p).collect();
        mock.route("/repos/acme/tea/git/trees/pin-abc?recursive=1", &mock_tree_json(&pinned_paths));
        for (path, body) in pinned {
            mock.route(&format!("/acme/tea/pin-abc/{path}"), body);
        }
        let _env = EnvGuard::set(&[("TEA_GITHUB_API_BASE", mock.base.as_str()), ("TEA_GITHUB_RAW_BASE", mock.base.as_str())]);

        let base = tmp("github_plugin_pin");
        let cfg_fail = base.join("cfg-fail");
        std::fs::create_dir_all(&cfg_fail).unwrap();

        // Verification failure: callback sees the pinned files and aborts the install.
        let seen: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
        let verify_err = |files: &[(String, Vec<u8>)]| -> Result<String, String> {
            *seen.borrow_mut() = files.iter().map(|(p, _)| p.clone()).collect();
            let plugin = files.iter().find(|(p, _)| p == "plugin.json").expect("plugin.json downloaded");
            assert!(String::from_utf8_lossy(&plugin.1).contains("2.0.0-pinned"), "pinned content downloaded");
            Err("manifest mismatch".to_string())
        };
        let verify_err_ref: PluginSourceVerifier<'_> = &verify_err;
        let err =
            install_github_plugin_dir_at(&cfg_fail, "https://github.com/acme/tea", "plugins/tea-audit", "tea-audit", Some("pin-abc"), Some(verify_err_ref))
                .expect_err("verification error must fail the install");
        assert!(err.contains("plugin source verification failed") && err.contains("manifest mismatch"), "{err}");
        assert_eq!(*seen.borrow(), vec!["plugin.json", "prompts/audit_system.md", "skills/audit/SKILL.md"]);
        assert!(!cfg_fail.join("plugins").exists(), "nothing installed on verification failure");
        assert!(!cfg_fail.join("sources").exists(), "no staging leftovers on verification failure");
        let requests = mock.requests();
        assert!(!requests.is_empty());
        assert!(requests.iter().all(|r| r.contains("pin-abc")), "only pinned-ref requests: {requests:?}");
        assert!(!requests.iter().any(|r| r.contains("/main/") || r.contains("trees/main")), "default branch never requested: {requests:?}");
        assert!(!requests.iter().any(|r| r == "/repos/acme/tea"), "repo info (default_branch) never requested: {requests:?}");

        // Successful verification: installs the pinned version and reports the verified files.
        let cfg_ok = base.join("cfg-ok");
        let calls = std::cell::Cell::new(0usize);
        let verify_ok = |files: &[(String, Vec<u8>)]| -> Result<String, String> {
            calls.set(calls.get() + 1);
            assert_eq!(files.len(), 3);
            Ok("pinned-tree-digest".to_string())
        };
        let verify_ok_ref: PluginSourceVerifier<'_> = &verify_ok;
        let info = install_github_plugin_dir_at(&cfg_ok, "https://github.com/acme/tea", "plugins/tea-audit", "tea-audit", Some("pin-abc"), Some(verify_ok_ref))
            .expect("verified pinned install succeeds");
        assert_eq!(info.name, "tea-audit");
        assert_eq!(info.version, "2.0.0-pinned");
        assert!(!info.enabled, "downloaded plugins stay disabled until enabled");
        assert_eq!(calls.get(), 1, "verify callback runs exactly once");
        let dir = cfg_ok.join("plugins/tea-audit");
        assert!(std::fs::read_to_string(dir.join("plugin.json")).unwrap().contains("2.0.0-pinned"));
        assert_eq!(std::fs::read_to_string(dir.join("prompts/audit_system.md")).unwrap(), "pinned prompt\n");
        let after = mock.requests();
        assert!(after[requests.len()..].iter().all(|r| r.contains("pin-abc")), "successful install stays on pinned ref: {:?}", &after[requests.len()..]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The real `plugins/tea-audit/` directory and root `.claude-plugin/marketplace.json`
    /// in this repository are a valid plugin-repository entry: connecting the repo layout
    /// (copied to a temp folder here) lists `tea-audit`, installs it disabled, and its
    /// `audit` skill only becomes discoverable after explicit opt-in.
    #[test]
    fn repo_audit_plugin_marketplace_lists_and_installs_disabled() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let marketplace = repo.join(".claude-plugin").join("marketplace.json");
        let plugin_src = repo.join("plugins").join("tea-audit");
        if !marketplace.is_file() || !plugin_src.join("plugin.json").is_file() {
            return; // packaged crate without the repository plugin directory
        }
        fn copy_tree(src: &Path, dst: &Path) {
            std::fs::create_dir_all(dst).unwrap();
            for entry in std::fs::read_dir(src).unwrap().flatten() {
                let path = entry.path();
                let target = dst.join(entry.file_name());
                if path.is_dir() {
                    copy_tree(&path, &target);
                } else {
                    std::fs::copy(&path, &target).unwrap();
                }
            }
        }
        let base = tmp("repo_audit_plugin");
        let repo_copy = base.join("repo");
        std::fs::create_dir_all(repo_copy.join(".claude-plugin")).unwrap();
        std::fs::copy(&marketplace, repo_copy.join(".claude-plugin").join("marketplace.json")).unwrap();
        copy_tree(&plugin_src, &repo_copy.join("plugins").join("tea-audit"));
        let cfg = base.join("cfg");
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let rec = add_source_scoped(&cfg, repo_copy.to_str().unwrap(), None, "plugins").unwrap();
        assert_eq!(rec.kind, "claude-marketplace", "{rec:?}");
        let cat = catalog_plugins(&cfg);
        let p = cat.plugins.iter().find(|p| p.name == "tea-audit").unwrap_or_else(|| panic!("tea-audit missing from marketplace catalog: {:?}", cat.warnings));
        assert_eq!(p.version, "1.0.0");
        assert_eq!(p.author, "Tea");
        assert_eq!(p.skills, 1, "{p:?}");

        let info = install_source_plugin(&cfg, "tea-audit").unwrap();
        assert_eq!(info.name, "tea-audit");
        assert!(!info.enabled, "the audit plugin installs disabled");
        let dir = cfg.join("plugins").join("tea-audit");
        assert!(dir.join("plugin.json").is_file());
        assert!(dir.join("prompts/audit_system.md").is_file(), "prompt source travels with the plugin");
        assert!(dir.join("skills/audit/SKILL.md").is_file());
        let installed_json = std::fs::read_to_string(dir.join("plugin.json")).unwrap();
        assert!(installed_json.contains("skills/audit"), "{installed_json}");

        // Gate dormant + audit skill hidden until the user enables the plugin; a
        // source-only install has no compiled engine yet, so the gate stays dormant.
        let st = crate::plugins::audit_plugin_status(&cfg);
        assert!(st.installed && !st.enabled && !st.ready, "{st:?}");
        assert!(!crate::plugins::audit_plugin_active(&cfg));
        assert!(tea_context::discover_skills_in(&ws, &cfg).iter().all(|(n, _)| n != "audit"));
        crate::plugins::set_enabled(&cfg, "tea-audit", true).unwrap();
        assert!(!crate::plugins::audit_plugin_active(&cfg), "no compiled engine yet → gate dormant");
        assert!(tea_context::discover_skills_in(&ws, &cfg).iter().any(|(n, _)| n == "audit"), "audit skill discoverable after opt-in");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn remote_catalog_falls_back_to_stale_cache_on_fetch_failure() {
        let _env_guard = REMOTE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mock = MockHttp::start(); // no routes: every request is 404
        let _env = EnvGuard::set(&[("TEA_GITHUB_API_BASE", mock.base.as_str()), ("TEA_GITHUB_RAW_BASE", mock.base.as_str())]);
        let base = tmp("remote_stale");
        let cfg = base.join("cfg");
        let rec = add_source_scoped(&cfg, "https://github.com/acme/offline", None, "skills").unwrap();
        // Seed a stale metadata cache (fetched_at = 0) for the same URL.
        let stale = RemoteMetaCache {
            url: rec.url.clone(),
            fetched_at: 0,
            branch: "main".into(),
            kind: "skills".into(),
            ecosystem: "generic".into(),
            skills: vec![SourceSkill {
                name: "cached-skill".into(),
                description: "from cache".into(),
                entry_id: format!("{}::cached", rec.id),
                source_id: rec.id.clone(),
                source_name: rec.name.clone(),
                ecosystem: "generic".into(),
                dir: String::new(),
                rel_dir: "skills/cached-skill".into(),
                plugin: None,
                root_skill: false,
                remote_url: Some(rec.url.clone()),
                remote_dir: Some("skills/cached-skill".into()),
                installed: false,
            }],
            plugins: Vec::new(),
            warnings: Vec::new(),
        };
        write_remote_disk_cache(&cfg, &rec, &stale);
        let cat = catalog_skills(&cfg);
        assert_eq!(cat.skills.len(), 1, "stale cache is used when GitHub cannot be reached");
        assert_eq!(cat.skills[0].name, "cached-skill");
        assert!(cat.warnings.iter().any(|w| w.contains("showing cached metadata")), "{:?}", cat.warnings);
        // Explicit refresh reports the failure instead of silently using the stale cache.
        assert!(refresh_source_scoped(&cfg, "skills", &rec.id).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_sources_json_is_read_migrated_and_new_file_wins() {
        let base = tmp("sources_migration");
        let cfg = base.join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let legacy = legacy_registry_path(&cfg);
        let legacy_body = serde_json::to_string_pretty(&json!({
            "sources": [
                {"id": "legacy-one", "name": "Legacy One", "url": "https://github.com/example/one", "path": "", "kind": "skills", "ecosystem": "codex", "added_at": 1, "updated_at": 1, "skills": 1, "plugins": 0, "remote": true, "scope": "skills"}
            ]
        }))
        .unwrap();
        write(&legacy, &legacy_body);

        // Legacy-only: sources load and are copied to sources_config.json.
        let listed = list_sources(&cfg);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].id, "legacy-one");
        let new_path = registry_path(&cfg);
        assert_eq!(new_path.file_name().and_then(|f| f.to_str()), Some("sources_config.json"));
        assert!(new_path.is_file(), "legacy sources.json migrated to sources_config.json");
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_body, "legacy file kept untouched");
        assert_eq!(std::fs::read_to_string(&new_path).unwrap(), legacy_body);

        // Writes go to the new file; the legacy file is left alone.
        let added = add_source_scoped(&cfg, "https://github.com/example/two", None, "skills").unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&new_path).unwrap()).unwrap();
        assert!(saved["sources"].as_array().unwrap().iter().any(|s| s["id"] == added.id.as_str()));
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_body);

        // Both exist: the new file wins (legacy-only record is not resurrected).
        write(
            &legacy,
            &serde_json::to_string_pretty(&json!({
                "sources": [
                    {"id": "legacy-two", "name": "Legacy Two", "url": "https://github.com/example/two2", "path": "", "kind": "skills", "ecosystem": "codex", "added_at": 1, "updated_at": 1, "skills": 0, "plugins": 0, "remote": true, "scope": "skills"}
                ]
            }))
            .unwrap(),
        );
        let listed = list_sources(&cfg);
        assert!(listed.iter().any(|s| s.id == "legacy-one"), "{listed:?}");
        assert!(listed.iter().all(|s| s.id != "legacy-two"), "sources_config.json wins over legacy sources.json");

        // Corrupt legacy with no new file: ignored and not copied.
        let cfg2 = base.join("cfg2");
        std::fs::create_dir_all(&cfg2).unwrap();
        write(&legacy_registry_path(&cfg2), "{broken");
        assert!(list_sources(&cfg2).is_empty());
        assert!(!registry_path(&cfg2).exists(), "corrupt legacy registry is not copied");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// INV-B-09: downloaded repository-relative paths must be plain relative
    /// paths of `Normal` components on every platform; Windows-meaningful
    /// separators/prefixes in Linux git filenames (`a\..\..\x`, `D:/x`) are
    /// rejected before joining under the staging directory.
    #[test]
    fn regression_inv_b09_safe_download_rel_path_rejects_cross_platform_escapes() {
        for good in ["SKILL.md", "scripts/run.py", "references/my notes.md", "a/b/c.txt", ".hidden/ok.md"] {
            assert!(safe_download_rel_path(good), "{good:?} must be accepted");
        }
        for bad in [
            "",
            "/abs.txt",
            "\\abs.txt",
            "../escape.txt",
            "a/../../escape.txt",
            "a/./b.txt",
            "a\\..\\..\\evil.txt",
            "..\\..\\evil.txt",
            "D:/evil.txt",
            "c:\\evil.txt",
            "\\\\server\\share\\evil.txt",
            "a:b.txt",
        ] {
            assert!(!safe_download_rel_path(bad), "{bad:?} must be rejected");
        }
    }

    /// INV-B-09 end-to-end: a repository whose skill contains a backslash
    /// traversal or drive-prefixed file name is rejected at install time and
    /// nothing is written outside the staging directory.
    #[test]
    fn regression_inv_b09_remote_skill_install_rejects_unsafe_paths() {
        let _env_guard = REMOTE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mock = MockHttp::start();
        let evil_rel = "a\\..\\..\\payload.txt";
        let drive_rel = "D:/payload2.txt";
        let files: Vec<(&'static str, &'static str)> = vec![
            ("skills/evil/SKILL.md", "---\nname: evil\ndescription: evil\n---\n"),
            ("skills/evil/a\\..\\..\\payload.txt", "pwn"),
            ("skills/evil/D:/payload2.txt", "pwn"),
        ];
        mock_setup_repo(&mock, "acme", "evil", &files);
        // Register the percent-encoded raw routes for the two evil file names.
        for rel in [evil_rel, drive_rel] {
            let route = format!("/acme/evil/main/skills/evil/{}", percent_encode_path(rel));
            mock.route(&route, "pwn");
        }
        let _env = EnvGuard::set(&[("TEA_GITHUB_API_BASE", mock.base.as_str()), ("TEA_GITHUB_RAW_BASE", mock.base.as_str())]);
        let base = tmp("remote_skill_evil_path");
        let cfg = base.join("cfg");
        add_source_scoped(&cfg, "https://github.com/acme/evil", None, "skills").unwrap();
        let cat = catalog_skills(&cfg);
        assert!(cat.skills.iter().any(|s| s.name == "evil"), "{cat:?}");
        let err = install_source_skill(&cfg, "evil").unwrap_err();
        assert!(err.contains("unsafe path"), "{err}");
        // Nothing escaped into the skills root or the config dir.
        let skills_root = cfg.join("skills");
        assert!(!skills_root.join("payload.txt").exists(), "backslash traversal escaped staging");
        assert!(!skills_root.join("evil").exists(), "no skill may be installed");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// INV-B-15: tar extraction is bounded in decompressed bytes and file
    /// count (gzip bomb / archive with too many entries is rejected).
    #[test]
    fn regression_inv_b15_tar_extraction_is_bounded_in_bytes_and_files() {
        use std::io::Write;
        let mut tar = Vec::new();
        tar.extend(tar_entry("repo-main/big.bin", b'0', &[b'A'; 4096]));
        tar.extend(vec![0u8; 1024]);
        let mut gz = Vec::new();
        {
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
            enc.write_all(&tar).unwrap();
            enc.finish().unwrap();
        }
        assert!(gz.len() < 1024, "highly compressible payload stays small: {} bytes", gz.len());
        let base = tmp("tarball_bound");
        let err = extract_tar_gz_with_limits(&gz, &base.join("too_big"), 1024, 100).unwrap_err();
        assert!(err.contains("decompression limit"), "{err}");
        assert!(!base.join("too_big").join("big.bin").exists(), "no file may be written when the byte cap is hit");

        let mut tar = Vec::new();
        tar.extend(tar_entry("repo-main/a.txt", b'0', b"a"));
        tar.extend(tar_entry("repo-main/b.txt", b'0', b"b"));
        tar.extend(vec![0u8; 1024]);
        let mut gz = Vec::new();
        {
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
            enc.write_all(&tar).unwrap();
            enc.finish().unwrap();
        }
        let err = extract_tar_gz_with_limits(&gz, &base.join("too_many"), 1_000_000, 1).unwrap_err();
        assert!(err.contains("more than 1 files"), "{err}");
        // The production limits accept the small archive.
        let dest = base.join("ok");
        assert_eq!(extract_tar_gz(&gz, &dest).unwrap(), 2);
        assert_eq!(std::fs::read_to_string(dest.join("a.txt")).unwrap(), "a");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// INV-B-40: tar extraction never writes outside `dest`: traversal,
    /// absolute, drive-prefixed entries are skipped and symlink/hardlink/special
    /// typeflags are never materialised, for arbitrary entry names.
    mod inv_b40_props {
        use super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 24, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk_files(&p, out);
                } else {
                    out.push(p);
                }
            }
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            #[test]
            fn prop_inv_b40_tar_entries_never_escape_dest(
                comps in prop::collection::vec(
                    prop_oneof![Just("a"), Just("b"), Just("sub"), Just(".."), Just("."), Just(""), Just("C:"), Just("/etc")],
                    1..5,
                ),
                typeflag in prop_oneof![Just(b'0'), Just(b'5'), Just(b'2'), Just(b'1')],
                data in prop::collection::vec(any::<u8>(), 0..16),
            ) {
                use std::io::Write;
                let rel = comps.join("/");
                let name = format!("repo-main/{rel}");
                let mut tar = Vec::new();
                tar.extend(tar_entry(&name, typeflag, &data));
                tar.extend(vec![0u8; 1024]);
                let mut gz = Vec::new();
                {
                    let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
                    enc.write_all(&tar).unwrap();
                    enc.finish().unwrap();
                }
                let base = tmp("tar_prop_dest");
                let dest = base.join("dest");
                let res = extract_tar_gz(&gz, &dest);
                // Nothing outside `dest` was created inside `base` — on success
                // and also when extraction fails (e.g. Windows-invalid names
                // like a mid-path `C:` or reserved device names, which fail
                // cleanly with an OS error and abort the whole download).
                let mut base_entries: Vec<String> = std::fs::read_dir(&base).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
                base_entries.sort();
                prop_assert_eq!(base_entries, vec!["dest".to_string()], "extraction escaped dest");
                if let Ok(n) = res {
                    // Expected safe target: strip top component, trim ./ and trailing /,
                    // keep only Normal-component paths of regular files.
                    let mut expected: Vec<PathBuf> = Vec::new();
                    if let Some((_, r)) = name.split_once('/') {
                        let clean = r.trim_start_matches("./").trim_end_matches('/');
                        let p = Path::new(clean);
                        let safe = !clean.is_empty() && !p.is_absolute() && p.components().all(|c| matches!(c, std::path::Component::Normal(_)));
                        if safe && typeflag == b'0' {
                            expected.push(dest.join(p));
                        }
                    }
                    let mut found = Vec::new();
                    walk_files(&dest, &mut found);
                    found.sort();
                    expected.sort();
                    prop_assert_eq!(&found, &expected);
                    prop_assert_eq!(n, expected.len());
                    // Every extracted file has only Normal components relative to dest.
                    for f in &found {
                        let r = f.strip_prefix(&dest).unwrap();
                        prop_assert!(r.components().all(|c| matches!(c, std::path::Component::Normal(_))));
                    }
                }
                let _ = std::fs::remove_dir_all(&base);
            }
        }
    }
}

#[cfg(test)]
#[path = "sources_props.rs"]
mod props;
