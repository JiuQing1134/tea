//! Connected skill / plugin repositories ("sources").
//!
//! Tessera can connect to the skill and plugin ecosystems of Claude Code
//! (`.claude-plugin/marketplace.json`, `.claude-plugin/plugin.json`), Codex
//! (`.agents/plugins/marketplace.json`, `.codex-plugin/plugin.json`) and
//! DeepSeek Harness (`.dsh/skills`, `.agents/skills`), plus any repository that
//! ships `SKILL.md` files. A connected source is either a local directory or a
//! shallow git clone cached under `<config_dir>/sources/<id>/`.
//!
//! From a connected source Tessera lists *skills* and *plugins*:
//! - installing a skill copies the whole skill directory into
//!   `<config_dir>/skills/<name>/` (usable right away by the `skill` tool);
//! - installing a plugin converts it into Tessera's native plugin layout
//!   `<config_dir>/plugins/<name>/` (normalized `plugin.json`, skills copied,
//!   Claude/Codex `commands/*.md` and `agents/*.md` turned into skills, hooks
//!   mapped to `pre_tool` / `post_tool` / `turn_end`, MCP servers mapped to
//!   Tessera MCP entries). Converted plugins start disabled, like every other
//!   third-party plugin, and are enabled explicitly after review.

use crate::plugins::{PluginHook, PluginInfo};
use crate::skills::{run_git_clone, SkillInfo};
use crate::{is_valid_name, normalize_rel_path, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_COPY_FILES: usize = 800;
const MAX_COPY_BYTES: u64 = 40 * 1024 * 1024;
const MAX_SCAN_DIRS: usize = 20_000;
const MAX_SCAN_DEPTH: usize = 6;
const MAX_SKILL_FILES: usize = 200;
const MAX_SKILL_BYTES: u64 = 10 * 1024 * 1024;

/// Serializes registry mutations (`add_sources` / `remove_source` / `refresh_source`) so
/// concurrent batch workers never lose a `sources.json` update.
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
    /// Directory holding the repository (cached clone or the local folder).
    pub path: String,
    /// `claude-marketplace` | `codex-marketplace` | `plugin` | `skills` | `dsh-plugin` | `unknown`
    #[serde(default)]
    pub kind: String,
    /// `claude` | `codex` | `deepseek` | `generic`
    #[serde(default)]
    pub ecosystem: String,
    #[serde(default)]
    pub added_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub skills: usize,
    #[serde(default)]
    pub plugins: usize,
    /// True for git-cloned (remote) sources; false for local directories.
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
    pub connected: bool,
}

/// One-click repositories of the three agent ecosystems.
pub const PRESETS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "claude-plugins-official",
        "Claude Code plugins",
        "https://github.com/anthropics/claude-plugins-official",
        "claude",
        "Anthropic's official Claude Code plugin marketplace (commands, agents, skills, hooks, MCP)",
    ),
    (
        "claude-skills",
        "Claude Code skills",
        "https://github.com/anthropics/skills",
        "claude",
        "Anthropic's official Agent Skills collection (documents, design, MCP, web)",
    ),
    ("codex-skills", "Codex skills", "https://github.com/openai/skills", "codex", "OpenAI's Codex skills repository (skills/.curated, .agents/skills layout)"),
    (
        "deepseek-harness",
        "DeepSeek Harness skills",
        "https://github.com/deepseek-ai/deepseek-harness",
        "deepseek",
        "DeepSeek Harness repository (.agents/skills, .dsh/skills)",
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
    /// Already installed into Tessera's global `<config_dir>/skills/<name>/`.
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

fn registry_path(config_dir: &Path) -> PathBuf {
    config_dir.join("sources.json")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// All connected sources (registry order).
pub fn list_sources(config_dir: &Path) -> Vec<SourceRecord> {
    let Ok(raw) = std::fs::read_to_string(registry_path(config_dir)) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    v.get("sources").cloned().and_then(|s| serde_json::from_value(s).ok()).unwrap_or_default()
}

fn save_sources(config_dir: &Path, sources: &[SourceRecord]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(&json!({ "sources": sources })).map_err(|e| format!("serialize sources: {e}"))?;
    write_atomic(&registry_path(config_dir), json.as_bytes())
}

/// Presets with their connected state (matched by URL).
pub fn presets(config_dir: &Path) -> Vec<PresetInfo> {
    let existing = list_sources(config_dir);
    PRESETS
        .iter()
        .map(|(id, name, url, ecosystem, description)| PresetInfo {
            id: id.to_string(),
            name: name.to_string(),
            url: url.to_string(),
            ecosystem: ecosystem.to_string(),
            description: description.to_string(),
            connected: existing.iter().any(|s| same_repo(&s.url, url)),
        })
        .collect()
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

/// Normalize an arbitrary name into a valid Tessera identifier (`[a-z0-9][a-z0-9_-]*`, ≤ 64 chars).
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
    if let Some((_, _, url, _, _)) = PRESETS.iter().find(|(id, _, _, _, _)| *id == s) {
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

/// Extract a gzip-compressed tar archive into `dest`, stripping the leading
/// `<repo>-<branch>/` directory. Unsafe paths (`..`, absolute) are skipped.
fn extract_tar_gz(gz: &[u8], dest: &Path) -> Result<usize, String> {
    use std::io::Read;
    let mut data = Vec::new();
    flate2::read::GzDecoder::new(gz).read_to_end(&mut data).map_err(|e| format!("gzip: {e}"))?;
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
                .user_agent("tessera")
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
                .user_agent("tessera")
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
                .user_agent("tessera")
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
/// NOT live at `plugin.json` in the root (which would be a native Tessera plugin).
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
            let content = std::fs::read_to_string(&p).ok()?;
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

/// Map a Claude Code tool matcher (e.g. `Bash`, `Bash|Write`, `*`) onto Tessera tool names.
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
        // A matcher listing several concrete tools cannot be expressed as a single Tessera
        // glob without brace support: run the hook for all tools (the hook itself can
        // inspect TESSERA_TOOL_NAME).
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
/// into Tessera [`PluginHook`]s. Only `PreToolUse` → `pre_tool`, `PostToolUse` →
/// `post_tool` and `Stop` → `turn_end` are supported; other events are skipped.
fn parse_hooks_doc(doc: &Value, plugin_root: &str) -> Vec<PluginHook> {
    let map = doc.get("hooks").and_then(|h| h.as_object()).or_else(|| doc.as_object());
    let Some(map) = map else { return Vec::new() };
    let mut out = Vec::new();
    for (event, groups) in map {
        let tessera_event = match event.as_str() {
            "PreToolUse" => "pre_tool",
            "PostToolUse" => "post_tool",
            "Stop" => "turn_end",
            _ => continue,
        };
        let Some(arr) = groups.as_array() else { continue };
        for group in arr {
            // Group-level matcher (pre_tool / post_tool only).
            let matcher = if tessera_event == "turn_end" { None } else { group.get("matcher").and_then(|m| m.as_str()).and_then(map_matcher) };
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
                    event: tessera_event.to_string(),
                    command,
                    matcher: if tessera_event == "turn_end" { None } else { matcher.clone() },
                    timeout_ms,
                });
            }
        }
    }
    out
}

/// Parse `.mcp.json` / `mcpServers` (either `{ "mcpServers": {...} }` or a direct map) into
/// Tessera plugin MCP entries (`{name, command, args, env}` or `{name, url}`).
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
                    if kind == "github" {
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
            // A root `plugin.json` belonging to a Tessera plugin also counts.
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
    let content = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let fallback = dir.file_name().and_then(|n| n.to_str()).unwrap_or("skill");
    Some(tessera_context::prompt::parse_skill_md(&content, fallback))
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

/// Drop every cached source scan (called after add / remove / refresh mutations).
fn clear_scan_cache() {
    let mut cache = scan_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.clear();
}

fn scan_cache_key(rec: &SourceRecord) -> String {
    format!("{}|{}|{}|{}", rec.id, rec.path, rec.updated_at, rec.remote)
}

fn source_root_stamp(path: &str) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Catalog of everything available from the connected sources.
pub fn catalog(config_dir: &Path) -> SourceCatalog {
    let mut out = SourceCatalog::default();
    let sources = list_sources(config_dir);
    for rec in &sources {
        let key = scan_cache_key(rec);
        let stamp = source_root_stamp(&rec.path);
        let cached = {
            let cache = scan_cache().lock().unwrap_or_else(|e| e.into_inner());
            cache.get(&key).filter(|c| c.stamp == stamp).map(|c| (c.plugins.clone(), c.skills.clone(), c.warnings.clone()))
        };
        let (mut plugins, mut skills, warnings) = match cached {
            Some(hit) => hit,
            None => {
                // Scan without holding the cache mutex so concurrent catalog calls overlap.
                let (plugins, skills, warnings) = scan_source(rec);
                let mut cache = scan_cache().lock().unwrap_or_else(|e| e.into_inner());
                cache.insert(key, CachedScan { stamp, plugins: plugins.clone(), skills: skills.clone(), warnings: warnings.clone() });
                (plugins, skills, warnings)
            }
        };
        // Recompute installed state against this config dir's store.
        let skills_dir = config_dir.join("skills");
        for s in &mut skills {
            s.installed = skills_dir.join(&s.name).join("SKILL.md").is_file();
        }
        let plugins_dir = config_dir.join("plugins");
        for p in &mut plugins {
            p.installed = plugins_dir.join(&p.name).join("plugin.json").is_file();
        }
        out.skills.extend(skills);
        out.plugins.extend(plugins);
        out.warnings.extend(warnings);
    }
    out.skills.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.source_id.cmp(&b.source_id)));
    // The same directory can be reached through a marketplace plugin entry and the
    // repository-wide SKILL.md scan (or two marketplace entries): keep one catalog entry.
    let mut seen_dirs: std::collections::HashSet<String> = std::collections::HashSet::new();
    out.skills.retain(|s| seen_dirs.insert(path_key(Path::new(&s.dir))));
    out.plugins.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.source_id.cmp(&b.source_id)));
    out
}

// ------------------------------------------------------------------ source management

fn find_record(config_dir: &Path, id: &str) -> Result<(Vec<SourceRecord>, usize), String> {
    let sources = list_sources(config_dir);
    let idx = sources.iter().position(|s| s.id == id).ok_or_else(|| format!("source `{id}` is not connected"))?;
    Ok((sources, idx))
}

/// Progress event emitted by [`add_sources`] from its worker threads (and from the
/// sequential planning phase for invalid inputs, which only emit `Finished`).
#[derive(Debug, Clone)]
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
}

/// Fetch (remote) or inspect (local) one planned job and build its `SourceRecord`.
/// Runs on a batch worker thread; never panics on normal filesystem/network errors.
fn run_planned_job(job: &PlannedJob) -> Result<SourceRecord, String> {
    let path = if job.remote {
        let dest = &job.path;
        if dest.exists() {
            let _ = std::fs::remove_dir_all(dest);
        }
        if let Err(e) = fetch_repo(&job.url, dest) {
            let _ = std::fs::remove_dir_all(dest);
            return Err(e);
        }
        dest.clone()
    } else {
        if !job.path.is_dir() {
            return Err(format!("local folder does not exist: {}", job.path.display()));
        }
        job.path.clone()
    };
    let (kind, detected_eco) = detect_kind(&path, job.eco_hint);
    let ecosystem = if detected_eco != "generic" { detected_eco } else { job.eco_hint.unwrap_or("generic").to_string() };
    let now = now_secs();
    let mut record = SourceRecord {
        id: job.id.clone(),
        name: job.name.clone(),
        url: job.url.clone(),
        path: path.display().to_string(),
        kind,
        ecosystem,
        added_at: now,
        updated_at: now,
        skills: 0,
        plugins: 0,
        remote: job.remote,
    };
    // Scan once to record counts (catalog() recomputes installed state later).
    let (plugins, skills, _) = scan_source(&record);
    record.skills = skills.len();
    record.plugins = plugins.len();
    Ok(record)
}

/// Connect several repositories at once ("batch connect").
///
/// Returns one result per input, in input order. Inputs that are invalid or already
/// connected yield `Err` in place; the remaining inputs are fetched and scanned in
/// parallel (at most [`MAX_PARALLEL_FETCH`] at a time) and registered together with a
/// single `sources.json` write. `on_event` reports `Started` / `Finished` per input.
pub fn add_sources(
    config_dir: &Path,
    inputs: &[String],
    ecosystem_hint: Option<&str>,
    on_event: &(dyn Fn(SourceBatchEvent) + Sync),
) -> Vec<Result<SourceRecord, String>> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = inputs.len();
    let mut results: Vec<Option<Result<SourceRecord, String>>> = vec![None; n];
    let mut planned: Vec<bool> = vec![false; n];
    let mut sources = list_sources(config_dir);
    let mut jobs: Vec<PlannedJob> = Vec::new();
    let mut planned_urls: Vec<String> = Vec::new();
    let mut planned_paths: Vec<PathBuf> = Vec::new();
    let mut used_ids: Vec<String> = sources.iter().map(|s| s.id.clone()).collect();

    // Phase 1 — sequential planning (duplicate checks + id reservation) under the lock.
    for (index, raw) in inputs.iter().enumerate() {
        let target = raw.trim().to_string();
        let outcome: Result<PlannedJob, String> = (|| {
            if target.is_empty() {
                return Err("enter a repository URL or a local folder path".into());
            }
            let (url, path, remote, eco_hint): (String, PathBuf, bool, Option<&'static str>) = if Path::new(&target).is_dir() {
                let p = std::fs::canonicalize(&target).unwrap_or_else(|_| PathBuf::from(&target));
                (p.display().to_string(), p, false, normalize_ecosystem(ecosystem_hint))
            } else {
                let url = normalize_remote(&target)?;
                let base_eco = normalize_ecosystem(ecosystem_hint).unwrap_or_else(|| ecosystem_from_url(&url));
                (url, PathBuf::new(), true, Some(if base_eco == "generic" { "generic" } else { base_eco }))
            };
            if remote {
                if sources.iter().any(|s| same_repo(&s.url, &url)) {
                    return Err("this repository is already connected".into());
                }
                if planned_urls.iter().any(|u| same_repo(u, &url)) {
                    return Err("duplicate target in this batch".into());
                }
            } else {
                let path_str = path.display().to_string();
                if sources.iter().any(|s| same_repo(&s.path, &path_str) || s.path == path_str) {
                    return Err("this repository is already connected".into());
                }
                if planned_paths.iter().any(|p| p == &path) {
                    return Err("duplicate target in this batch".into());
                }
            }
            let base_id = if remote {
                strip_repo_url(&url).rsplit('/').next().unwrap_or("source").to_string()
            } else {
                path.file_name().and_then(|n| n.to_str()).unwrap_or("source").to_string()
            };
            // A preset repository keeps its preset id (and friendly name) as the source id, so
            // `tessera sources refresh claude-skills` and the UI match what the user clicked.
            let preset_match = PRESETS.iter().find(|(pid, _, purl, _, _)| *pid == target || (remote && same_repo(purl, &url)));
            let id_base = preset_match.map(|p| p.0.to_string()).unwrap_or_else(|| base_id.clone());
            let display_name = preset_match.map(|p| p.1.to_string()).unwrap_or_else(|| base_id.clone());
            let mut id = slug(&id_base);
            let mut k = 2;
            while used_ids.iter().any(|existing| existing == &id) {
                id = format!("{}-{k}", slug(&id_base));
                k += 1;
            }
            used_ids.push(id.clone());
            let dest = if remote { sources_root(config_dir).join(&id) } else { path.clone() };
            Ok(PlannedJob { index, target: target.clone(), url, path: dest, remote, eco_hint, id, name: display_name })
        })();
        match outcome {
            Ok(job) => {
                if job.remote {
                    planned_urls.push(job.url.clone());
                } else {
                    planned_paths.push(job.path.clone());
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
                // Roll back: drop the fresh clones and tell callers saving failed.
                let msg = format!("save sources: {e}");
                for r in final_results.iter_mut() {
                    if let Ok(rec) = r {
                        if rec.remote && is_same_or_inside(&sources_root(config_dir), Path::new(&rec.path)) {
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

/// Connect a repository (git URL, `owner/repo`, preset id, or local folder).
pub fn add_source(config_dir: &Path, input: &str, ecosystem_hint: Option<&str>) -> Result<SourceRecord, String> {
    add_sources(config_dir, &[input.to_string()], ecosystem_hint, &|_| {})
        .into_iter()
        .next()
        .unwrap_or_else(|| Err("enter a repository URL or a local folder path".into()))
}

/// Disconnect a source. Remote clones cached under `<config_dir>/sources/` are deleted;
/// local folders are left untouched. Already-installed skills/plugins stay installed.
pub fn remove_source(config_dir: &Path, id: &str) -> Result<(), String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (mut sources, idx) = find_record(config_dir, id)?;
    let rec = sources.remove(idx);
    if rec.remote && is_same_or_inside(&sources_root(config_dir), Path::new(&rec.path)) {
        let _ = std::fs::remove_dir_all(&rec.path);
    }
    save_sources(config_dir, &sources)?;
    clear_scan_cache();
    Ok(())
}

/// Refresh a source: `git pull --ff-only` for remote clones, re-scan for local folders.
pub fn refresh_source(config_dir: &Path, id: &str) -> Result<SourceRecord, String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (mut sources, idx) = find_record(config_dir, id)?;
    let rec = sources[idx].clone();
    if rec.remote {
        let path = Path::new(&rec.path);
        if path.join(".git").is_dir() {
            let out = std::process::Command::new("git")
                .args(["-C", &rec.path, "pull", "--ff-only", "--quiet"])
                .output()
                .map_err(|e| format!("failed to run git: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let git_err = format!("git pull failed: {}", stderr.trim().chars().take(400).collect::<String>());
                // A git clone that cannot pull (blocked github.com, diverged shallow clone)
                // can still be refreshed from the GitHub tarball / sparse download.
                let _ = std::fs::remove_dir_all(path);
                fetch_repo(&rec.url, path).map_err(|e| format!("{git_err}; re-download failed: {e}"))?;
            }
        } else {
            // Source was connected through the tarball / sparse download (no `.git`):
            // re-fetch it the same way (tarball when small, sparse skills when large).
            fetch_repo(&rec.url, path)?;
        }
    }
    let (plugins, skills, _) = scan_source(&rec);
    let updated = SourceRecord { skills: skills.len(), plugins: plugins.len(), updated_at: now_secs(), ..rec };
    sources[idx] = updated.clone();
    save_sources(config_dir, &sources)?;
    clear_scan_cache();
    Ok(updated)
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

/// Install one catalog skill (by `entry_id` or by unique name) into the global skill store.
pub fn install_source_skill(config_dir: &Path, selector: &str) -> Result<SkillInfo, String> {
    let cat = catalog(config_dir);
    let skill = cat
        .skills
        .iter()
        .find(|s| s.entry_id == selector)
        .or_else(|| cat.skills.iter().find(|s| s.name == selector))
        .ok_or_else(|| format!("no skill named `{selector}` in the connected repositories"))?
        .clone();
    let src = PathBuf::from(&skill.dir);
    if !src.join("SKILL.md").is_file() {
        return Err(format!("skill directory is missing SKILL.md: {}", skill.dir));
    }
    let name = if is_valid_name(&skill.name) { skill.name.clone() } else { sanitize_name(&skill.name) };
    let path = copy_skill_to_store(config_dir, &src, &name, skill.root_skill)?;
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

/// Convert a Claude Code / Codex / generic plugin directory into Tessera's plugin layout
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

        // Normalize and write the Tessera plugin manifest.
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
        let state_path = plugins_root.join("state.json");
        let mut state: BTreeMap<String, bool> = std::fs::read_to_string(&state_path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        state.insert(name.clone(), false);
        let state_json = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
        write_atomic(&state_path, state_json.as_bytes())?;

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

/// Install a catalog plugin (by `entry_id` or by unique name).
pub fn install_source_plugin(config_dir: &Path, selector: &str) -> Result<PluginInfo, String> {
    let cat = catalog(config_dir);
    let plugin = cat
        .plugins
        .iter()
        .find(|p| p.entry_id == selector)
        .or_else(|| cat.plugins.iter().find(|p| p.name == selector))
        .ok_or_else(|| format!("no plugin named `{selector}` in the connected repositories"))?
        .clone();
    if let Some(url) = &plugin.remote_url {
        // The plugin files live in another repository: clone it to a temporary folder.
        let tmp = config_dir.join("sources").join(tmp_dir_name("tmp-remote"));
        let res = (|| -> Result<PluginInfo, String> {
            fetch_repo(url, &tmp)?;
            let root = match &plugin.remote_path {
                Some(p) if !p.is_empty() => {
                    let clean = safe_rel(p).ok_or_else(|| format!("unsafe remote path `{p}`"))?;
                    tmp.join(clean)
                }
                _ => tmp.clone(),
            };
            if !root.is_dir() {
                return Err(format!("plugin path `{}` not found in {}", plugin.remote_path.clone().unwrap_or_default(), url));
            }
            convert_plugin_install(config_dir, &root, &plugin.name, &plugin.extra_skills, false)
        })();
        let _ = std::fs::remove_dir_all(&tmp);
        return res;
    }
    let root = PathBuf::from(&plugin.dir);
    if !root.is_dir() {
        return Err(format!("plugin directory is missing: {}", plugin.dir));
    }
    convert_plugin_install(config_dir, &root, &plugin.name, &plugin.extra_skills, plugin.scoped_to_repo_root)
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

/// Plugins installed by Claude Code (`~/.claude/plugins`) and Codex (`~/.codex/plugins`)
/// on this machine. They are listed in Tessera's plugin catalog and can be imported
/// (converted) into Tessera's own plugin store with one click.
pub fn external_local_plugins(home: &Path) -> Vec<ExternalLocalPlugin> {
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
        if out.iter().any(|p| p.name == name) {
            continue;
        }
        let (description, version, author, skills, hooks, mcp) = meta_of(&dir, &raw_name);
        out.push(ExternalLocalPlugin {
            name,
            dir: dir.display().to_string(),
            ecosystem: "claude".into(),
            origin: if market.is_empty() { "Claude Code".into() } else { format!("Claude Code · {market}") },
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

/// Import (convert) a plugin installed by Claude Code / Codex into Tessera's own store.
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

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tessera_sources_{tag}_{}_{}",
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
        let rec = add_source(&cfg, repo.to_str().unwrap(), None).unwrap();
        assert_eq!(rec.kind, "claude-marketplace");
        assert_eq!(rec.ecosystem, "claude");
        assert!(!rec.remote);
        assert_eq!(rec.plugins, 2, "{rec:?}");
        assert_eq!(rec.skills, 3, "{rec:?}"); // alpha-skill, explicit-one, loose-skill (plugin-linked copies dedupe by directory)
        assert_eq!(list_sources(&cfg).len(), 1);
        // Duplicate connect is rejected.
        assert!(add_source(&cfg, repo.to_str().unwrap(), None).unwrap_err().contains("already connected"));

        let cat = catalog(&cfg);
        let pnames: Vec<&str> = cat.plugins.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(pnames, vec!["alpha", "doc-kit"], "{cat:?}");
        let alpha = cat.plugins.iter().find(|p| p.name == "alpha").unwrap();
        assert_eq!(alpha.version, "1.1.0");
        assert_eq!(alpha.author, "Demo Author");
        // 1 skill dir + 1 converted command + 1 converted agent = 3 skills the plugin will provide.
        assert_eq!((alpha.skills, alpha.hooks, alpha.mcp), (3, 3, 2), "{alpha:?}");
        let doc = cat.plugins.iter().find(|p| p.name == "doc-kit").unwrap();
        assert!(doc.scoped_to_repo_root);
        assert_eq!(doc.skills, 1);
        let snames: Vec<&str> = cat.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(snames, vec!["alpha-skill", "explicit-one", "loose-skill"], "{cat:?}");
        assert!(cat.skills.iter().all(|s| !s.installed));
        // Warnings are empty for a well-formed source.
        assert!(cat.warnings.is_empty(), "{:?}", cat.warnings);

        // Remove disconnects but leaves the local folder untouched.
        remove_source(&cfg, &rec.id).unwrap();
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
        add_source(&cfg, repo.to_str().unwrap(), None).unwrap();

        let info = install_source_skill(&cfg, "loose-skill").unwrap();
        assert_eq!(info.name, "loose-skill");
        assert_eq!(info.source, "global");
        assert!(cfg.join("skills/loose-skill/SKILL.md").is_file());
        let cat = catalog(&cfg);
        assert!(cat.skills.iter().find(|s| s.name == "loose-skill").unwrap().installed);

        // Install a skill with companion files: references/ is copied too.
        install_source_skill(&cfg, "alpha-skill").unwrap();
        assert_eq!(std::fs::read_to_string(cfg.join("skills/alpha-skill/references/notes.md")).unwrap(), "reference notes\n");
        // The installed skill is visible to Tessera's skill discovery.
        let found = tessera_context::discover_skills_in(&ws, &cfg);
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
        add_source(&cfg, repo.to_str().unwrap(), None).unwrap();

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
        assert!(tessera_context::discover_skills_in(&ws, &cfg).is_empty());
        crate::plugins::set_enabled(&cfg, "alpha", true).unwrap();
        let names: Vec<String> = tessera_context::discover_skills_in(&ws, &cfg).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, vec!["alpha-do-thing", "alpha-reviewer", "alpha-skill"], "{names:?}");
        assert_eq!(crate::plugins::enabled_plugin_hooks(&cfg).len(), 3);
        assert_eq!(crate::plugins::enabled_plugin_mcp(&cfg).len(), 2);
        // Catalog now marks the plugin installed.
        assert!(catalog(&cfg).plugins.iter().find(|p| p.name == "alpha").unwrap().installed);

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
        let rec = add_source(&cfg, repo.to_str().unwrap(), None).unwrap();
        assert_eq!(rec.kind, "codex-marketplace");
        assert_eq!(rec.ecosystem, "codex");
        let cat = catalog(&cfg);
        assert_eq!(cat.plugins.len(), 1);
        assert_eq!(cat.plugins[0].name, "cxplug");
        assert_eq!(cat.plugins[0].ecosystem, "codex");
        let snames: Vec<&str> = cat.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(snames, vec!["curated-skill", "cx-skill"], "{cat:?}");

        let info = install_source_plugin(&cfg, "cxplug").unwrap();
        assert_eq!(info.version, "0.3.0");
        assert_eq!(info.skills, 1);
        assert!(cfg.join("plugins/cxplug/skills/cx-skill/SKILL.md").is_file());
        install_source_skill(&cfg, "curated-skill").unwrap();
        assert!(cfg.join("skills/curated-skill/SKILL.md").is_file());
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
        assert_eq!((rec.kind.as_str(), rec.ecosystem.as_str(), rec.skills), ("skills", "generic", 1));
        write(&repo.join("skills/two/SKILL.md"), "---\nname: two\ndescription: second\n---\n");
        let refreshed = refresh_source(&cfg, &rec.id).unwrap();
        assert_eq!(refreshed.skills, 2);
        assert!(add_source(&cfg, "", None).is_err());
        assert!(add_source(&cfg, "http://insecure.example/x.git", None).is_err());
        assert!(add_source(&cfg, "not a repo at all", None).is_err());
        assert!(remove_source(&cfg, "missing").is_err());
        // URL normalization for shorthand / presets.
        assert_eq!(normalize_remote("openai/skills").unwrap(), "https://github.com/openai/skills");
        assert_eq!(normalize_remote("claude-skills").unwrap(), "https://github.com/anthropics/skills");
        assert!(same_repo("https://github.com/anthropics/skills.git", "https://github.com/anthropics/skills/"));
        assert!(!same_repo("https://github.com/a/b", "https://github.com/a/c"));
        // Presets cover all three ecosystems.
        let eco: Vec<&str> = PRESETS.iter().map(|p| p.3).collect();
        assert!(eco.contains(&"claude") && eco.contains(&"codex") && eco.contains(&"deepseek"));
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
}
