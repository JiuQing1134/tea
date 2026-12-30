//! Artifact collection: walk a skill/plugin directory (or build an MCP config
//! artifact) into an [`AuditArtifact`] with a deterministic content hash.
//!
//! Hashing covers EVERY file in the tree (except `.git`), including binaries and
//! files that are not included as text, so any content change invalidates a
//! cached audit. The hash stream for each sorted file is:
//! `rel_path bytes | 0x00 | u64 LE length | content bytes` (for symlinks the
//! link target string takes the place of the content).

use crate::types::{AuditArtifact, AuditError, AuditFile, AuditKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Maximum number of text files included in one artifact.
pub const DEFAULT_MAX_FILES: usize = 200;
/// Maximum total characters kept across all included text files.
pub const DEFAULT_MAX_TOTAL_CHARS: usize = 2_000_000;
/// Maximum size of a single file considered readable text (512 KiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 512 * 1024;
/// Maximum characters kept per individual text file.
pub const MAX_FILE_CHARS: usize = 100_000;

/// Walk `root` recursively and build an audit artifact.
///
/// * `.git` entries (directories or worktree link files) are skipped.
/// * Symlinks are never followed; they are recorded in `unread_binaries`.
/// * Files are visited in sorted relative-path order (forward slashes).
/// * Binary files (NUL byte or invalid UTF-8), files larger than
///   `max_file_bytes`, symlinks, and files beyond `max_files` or the
///   `max_total_chars` budget are listed in `unread_binaries` instead of
///   `files`; the content hash still covers all of them.
/// * Text files are capped at [`MAX_FILE_CHARS`] characters (and at the
///   remaining total budget); `AuditFile::truncated` records any cut.
/// * A leading UTF-8 BOM is stripped from text.
pub fn collect_dir(
    kind: AuditKind,
    id: &str,
    source: Option<&str>,
    root: &Path,
    max_files: usize,
    max_total_chars: usize,
    max_file_bytes: u64,
) -> Result<AuditArtifact, AuditError> {
    let meta = fs::metadata(root).map_err(|e| AuditError::io(root, e))?;
    if !meta.is_dir() {
        return Err(AuditError::NotADirectory(root.to_path_buf()));
    }

    let entries = walk(root)?;

    // 1. Content hash over ALL files, in sorted relative-path order.
    let mut hasher = Sha256::new();
    for entry in &entries {
        hash_entry(&mut hasher, entry)?;
    }
    let content_hash = hex_encode(&hasher.finalize());

    // 2. Collect inspectable text within the configured budgets.
    let mut files: Vec<AuditFile> = Vec::new();
    let mut unread: Vec<String> = Vec::new();
    let mut total_chars = 0usize;

    for entry in &entries {
        if entry.symlink {
            // Untrusted link target outside the artifact; never follow, never auto-safe.
            unread.push(entry.rel.clone());
            continue;
        }
        if files.len() >= max_files {
            unread.push(entry.rel.clone());
            continue;
        }
        let size = fs::metadata(&entry.abs).map_err(|e| AuditError::io(&entry.abs, e))?.len();
        if size > max_file_bytes {
            unread.push(entry.rel.clone());
            continue;
        }
        let bytes = fs::read(&entry.abs).map_err(|e| AuditError::io(&entry.abs, e))?;
        if bytes.contains(&0) {
            unread.push(entry.rel.clone());
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            unread.push(entry.rel.clone());
            continue;
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);

        let mut truncated = false;
        let mut kept = take_chars(text, MAX_FILE_CHARS);
        if kept.len() != text.len() {
            truncated = true;
        }
        let remaining = max_total_chars.saturating_sub(total_chars);
        if remaining == 0 && !kept.is_empty() {
            unread.push(entry.rel.clone());
            continue;
        }
        let kept_chars = kept.chars().count();
        if kept_chars > remaining {
            kept = take_chars(&kept, remaining);
            truncated = true;
        }
        total_chars += kept.chars().count();
        files.push(AuditFile { rel_path: entry.rel.clone(), text: kept, truncated });
    }

    Ok(AuditArtifact { kind, id: id.to_string(), source: source.map(str::to_string), files, unread_binaries: unread, pre_findings: Vec::new(), content_hash })
}

struct WalkEntry {
    rel: String,
    abs: PathBuf,
    symlink: bool,
}

fn walk(root: &Path) -> Result<Vec<WalkEntry>, AuditError> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = fs::read_dir(&dir).map_err(|e| AuditError::io(&dir, e))?;
        let mut entries = Vec::new();
        for ent in rd {
            entries.push(ent.map_err(|e| AuditError::io(&dir, e))?);
        }
        entries.sort_by_key(|e| e.file_name());
        for ent in entries {
            let name = ent.file_name();
            if name == ".git" {
                continue;
            }
            let abs = ent.path();
            let ft = ent.file_type().map_err(|e| AuditError::io(&abs, e))?;
            if ft.is_dir() {
                stack.push(abs);
            } else if ft.is_file() {
                out.push(WalkEntry { rel: rel_path(root, &abs), abs, symlink: false });
            } else if ft.is_symlink() {
                out.push(WalkEntry { rel: rel_path(root, &abs), abs, symlink: true });
            }
            // Sockets / devices / other special files are ignored.
        }
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel).then_with(|| a.abs.cmp(&b.abs)));
    Ok(out)
}

fn rel_path(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts.join("/")
}

fn hash_entry(hasher: &mut Sha256, entry: &WalkEntry) -> Result<(), AuditError> {
    hasher.update(entry.rel.as_bytes());
    hasher.update([0u8]);
    if entry.symlink {
        let target = fs::read_link(&entry.abs).map_err(|e| AuditError::io(&entry.abs, e))?;
        let target = target.to_string_lossy();
        hasher.update((target.len() as u64).to_le_bytes());
        hasher.update(target.as_bytes());
        return Ok(());
    }
    let meta = fs::metadata(&entry.abs).map_err(|e| AuditError::io(&entry.abs, e))?;
    hasher.update(meta.len().to_le_bytes());
    let mut file = fs::File::open(&entry.abs).map_err(|e| AuditError::io(&entry.abs, e))?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| AuditError::io(&entry.abs, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(())
}

fn take_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Input for auditing a single MCP server definition. Only environment variable
/// NAMES are accepted — secret values are never part of the input or the artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuditInput {
    pub name: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// Names of environment variables passed to the server (never values).
    #[serde(default)]
    pub env_names: Vec<String>,
    #[serde(default)]
    pub source: Option<String>,
}

/// Build an MCP artifact from a config entry.
///
/// The artifact contains a single synthetic `mcp.json` file with the
/// canonical, secret-free config, and `content_hash` is the SHA-256 of the
/// canonical JSON (sorted keys, sorted/deduped env names) — so environment
/// values can never influence or leak into the hash.
pub fn collect_mcp(input: &McpAuditInput) -> AuditArtifact {
    let mut env_names: Vec<String> = input.env_names.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    env_names.sort();
    env_names.dedup();

    let mut canon: BTreeMap<&str, serde_json::Value> = BTreeMap::new();
    canon.insert("name", serde_json::Value::String(input.name.clone()));
    canon.insert("command", input.command.as_ref().map(|c| serde_json::Value::String(c.clone())).unwrap_or(serde_json::Value::Null));
    canon.insert("args", serde_json::Value::Array(input.args.iter().map(|a| serde_json::Value::String(a.clone())).collect()));
    canon.insert("url", input.url.as_ref().map(|u| serde_json::Value::String(u.clone())).unwrap_or(serde_json::Value::Null));
    canon.insert("env_names", serde_json::Value::Array(env_names.into_iter().map(serde_json::Value::String).collect()));
    canon.insert("source", input.source.as_ref().map(|s| serde_json::Value::String(s.clone())).unwrap_or(serde_json::Value::Null));

    let canonical = serde_json::to_string(&canon).unwrap_or_default();
    let content_hash = hex_encode(&Sha256::digest(canonical.as_bytes()));
    let file_text = serde_json::to_string_pretty(&canon).unwrap_or_default();

    AuditArtifact {
        kind: AuditKind::Mcp,
        id: input.name.clone(),
        source: input.source.clone(),
        files: vec![AuditFile { rel_path: "mcp.json".to_string(), text: file_text, truncated: false }],
        unread_binaries: Vec::new(),
        pre_findings: Vec::new(),
        content_hash,
    }
}
