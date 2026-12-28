//! Session storage helpers and full-text search across headless/desktop/TUI
//! session event logs, inspired by Orca's `orca search` session search: find
//! earlier user prompts, assistant answers and tool calls/results without an
//! external index.
//!
//! Session logs live in the user's Tea home (`~/.tea`, like `~/.claude` /
//! `~/.codex`), one folder per workspace:
//!
//! ```text
//! ~/.tea/projects/<project-key>/
//!   project.json                       { "workspace": "<normalized path>", "key": "..." }
//!   sessions/<session-id>/events.jsonl
//! ```
//!
//! The home root is [`tea_config::default_config_dir`] (`TEA_CONFIG_DIR`
//! override > `$TEA_HOME/.tea` > `~/.tea`). `<project-key>` is a deterministic
//! readable key: the sanitized workspace folder name plus 8 hex digits of a
//! stable FNV-1a hash of the normalized (canonical, slash-separated,
//! lowercased on Windows) workspace path, e.g. `tea-a1b2c3d4`.
//!
//! Older sessions stored in `<workspace>/.tea/sessions/<id>/events.jsonl`
//! remain visible and resumable. They are migrated best-effort (copy, then
//! remove the legacy directory) into the home root on first list/resolve; if
//! migration fails (e.g. read-only workspace or home) the legacy copy is used.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Max snippet length (characters).
pub const SNIPPET_MAX_CHARS: usize = 240;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionHit {
    pub session_id: String,
    pub seq: u64,
    /// user | assistant | tool | other
    pub kind: String,
    pub snippet: String,
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// Searchable text + kind for one event payload.
fn event_text(kind: &str, data: &serde_json::Value) -> Option<(String, &'static str)> {
    match kind {
        "message/user" | "turn/started" => {
            let text = data.get("content").and_then(|v| v.as_str()).or_else(|| data.get("input").and_then(|v| v.as_str())).unwrap_or("");
            if text.trim().is_empty() {
                None
            } else {
                Some((text.to_string(), "user"))
            }
        }
        "message/assistant" => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(blocks) = data.get("blocks").and_then(|b| b.as_array()) {
                for b in blocks {
                    if let Some(t) = b.get("text").and_then(|t| t.as_str()) {
                        if !t.trim().is_empty() {
                            parts.push(t.to_string());
                        }
                    }
                }
            }
            if let Some(t) = data.get("text").and_then(|t| t.as_str()) {
                if parts.is_empty() && !t.trim().is_empty() {
                    parts.push(t.to_string());
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some((parts.join(" "), "assistant"))
            }
        }
        "turn/ended" => {
            let t = data.get("text").and_then(|t| t.as_str()).unwrap_or("");
            if let Some(c) = data.get("checkpoint").and_then(|c| c.get("summary")).and_then(|s| s.as_str()) {
                let mut s = c.to_string();
                if !t.trim().is_empty() {
                    s.push(' ');
                    s.push_str(t);
                }
                if !s.trim().is_empty() {
                    return Some((s, "assistant"));
                }
            }
            if t.trim().is_empty() {
                None
            } else {
                Some((t.to_string(), "assistant"))
            }
        }
        "tool/call" => {
            let name = data.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
            let args = data.get("args").map(|a| a.to_string()).unwrap_or_default();
            Some((format!("{name} {args}"), "tool"))
        }
        "tool/result" => {
            let mut s = String::new();
            if let Some(p) = data.get("preview").and_then(|p| p.as_str()) {
                s.push_str(p);
            }
            if let Some(e) = data.get("stderr_head").and_then(|e| e.as_str()) {
                if !e.trim().is_empty() {
                    s.push(' ');
                    s.push_str(e);
                }
            }
            if s.trim().is_empty() {
                None
            } else {
                Some((s, "tool"))
            }
        }
        _ => None,
    }
}

fn make_snippet(text: &str, token: &str) -> Option<String> {
    let normalized = collapse_ws(text);
    if normalized.is_empty() {
        return None;
    }
    let lower = normalized.to_lowercase();
    let display = if lower.len() == normalized.len() { normalized.as_str() } else { lower.as_str() };
    let pos = lower.find(token)?;
    let char_pos = lower[..pos].chars().count();
    let chars: Vec<char> = display.chars().collect();
    let before = 80usize;
    let start = char_pos.saturating_sub(before);
    let end = (char_pos + token.chars().count() + 100).min(chars.len());
    let mut snip = String::new();
    if start > 0 {
        snip.push('…');
    }
    snip.extend(&chars[start..end]);
    if end < chars.len() {
        snip.push('…');
    }
    if snip.chars().count() > SNIPPET_MAX_CHARS {
        snip = snip.chars().take(SNIPPET_MAX_CHARS - 1).collect::<String>() + "…";
    }
    Some(snip)
}

fn search_session_file(path: &Path, session_id: &str, tokens: &[String], lower_tokens: &[String], out: &mut Vec<SessionHit>, limit: usize) {
    let Ok(content) = std::fs::read_to_string(path) else { return };
    for (idx, line) in content.lines().enumerate() {
        if out.len() >= limit {
            return;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let kind = v.get("type").or_else(|| v.get("kind")).and_then(|k| k.as_str()).unwrap_or("");
        let Some(data) = v.get("data") else { continue };
        let Some((text, display_kind)) = event_text(kind, data) else { continue };
        let lowered = text.to_lowercase();
        if !tokens.iter().all(|t| lowered.contains(t.as_str())) {
            continue;
        }
        let _ = lower_tokens;
        if let Some(snippet) = make_snippet(&text, &tokens[0]) {
            let seq = v.get("seq").and_then(|s| s.as_u64()).unwrap_or((idx + 1) as u64);
            out.push(SessionHit { session_id: session_id.to_string(), seq, kind: display_kind.to_string(), snippet });
        }
    }
}

// ---------------------------------------------------------------------------
// Session storage layout (per-user home `~/.tea/projects/<project-key>/...`)
// ---------------------------------------------------------------------------

/// Legacy workspace-scoped session root: `<workspace>/.tea/sessions`.
pub fn legacy_sessions_root(workspace: &Path) -> PathBuf {
    workspace.join(".tea").join("sessions")
}

fn stable_path_hash(normalized: &str) -> u32 {
    // FNV-1a 64-bit, folded to 32 bits (stable across platforms/Rust versions).
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in normalized.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    ((h >> 32) ^ h) as u32
}

fn sanitize_project_name(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        let keep = ch.is_ascii_alphanumeric() || ch == '_' || ch == '-';
        if keep {
            out.push(ch.to_ascii_lowercase());
            last_dash = ch == '-';
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "workspace".to_string()
    } else {
        trimmed
    }
}

/// Deterministic, readable per-workspace folder key:
/// `<sanitized-folder-name>-<8 hex hash of normalized workspace path>`
/// (e.g. `tea-a1b2c3d4`). The identity is the canonical, slash-normalized
/// workspace path (lowercased on Windows so path case does not split history).
pub fn project_key(workspace: &Path) -> String {
    let normalized = tea_config::normalize_workspace(workspace);
    let raw_name = workspace.file_name().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).or_else(|| normalized.rsplit('/').next()).unwrap_or("workspace");
    format!("{}-{:08x}", sanitize_project_name(raw_name), stable_path_hash(&normalized))
}

/// Project folder for `workspace` under an explicit Tea home/config root:
/// `<config_root>/projects/<project-key>`.
pub fn project_dir_in(config_root: &Path, workspace: &Path) -> PathBuf {
    config_root.join("projects").join(project_key(workspace))
}

/// Sessions root for `workspace` under an explicit Tea home/config root:
/// `<config_root>/projects/<project-key>/sessions`.
pub fn sessions_root_in(config_root: &Path, workspace: &Path) -> PathBuf {
    project_dir_in(config_root, workspace).join("sessions")
}

/// Sessions root for `workspace` in the user's Tea home (`~/.tea` or overrides).
pub fn sessions_root(workspace: &Path) -> PathBuf {
    sessions_root_in(&tea_config::default_config_dir(), workspace)
}

/// Directory for one session: `<sessions root>/<id>`.
pub fn session_dir(workspace: &Path, id: &str) -> PathBuf {
    sessions_root(workspace).join(id)
}

/// Event-log path for one session: `<sessions root>/<id>/events.jsonl`.
pub fn session_events_path(workspace: &Path, id: &str) -> PathBuf {
    session_dir(workspace, id).join("events.jsonl")
}

fn write_project_metadata(workspace: &Path, sessions_root: &Path) {
    let Some(project_dir) = sessions_root.parent() else { return };
    let meta = project_dir.join("project.json");
    if meta.is_file() {
        return;
    }
    let body = serde_json::json!({
        "workspace": tea_config::normalize_workspace(workspace),
        "key": project_key(workspace),
    });
    let text = serde_json::to_string_pretty(&body).unwrap_or_default();
    let _ = std::fs::write(&meta, text + "\n");
}

/// Event-log path for a brand-new session under an explicit Tea home/config
/// root. Creates the project/sessions directory and writes `project.json`
/// metadata (best effort) before returning
/// `<config_root>/projects/<key>/sessions/<id>/events.jsonl`.
pub fn new_session_events_path_in(config_root: &Path, workspace: &Path, id: &str) -> PathBuf {
    let root = sessions_root_in(config_root, workspace);
    let _ = std::fs::create_dir_all(&root);
    write_project_metadata(workspace, &root);
    root.join(id).join("events.jsonl")
}

/// Event-log path for a brand-new session in the user's Tea home. See
/// [`new_session_events_path_in`].
pub fn new_session_events_path(workspace: &Path, id: &str) -> PathBuf {
    new_session_events_path_in(&tea_config::default_config_dir(), workspace, id)
}

/// One session directory discovered on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDir {
    pub id: String,
    pub dir: PathBuf,
    pub events: PathBuf,
    /// True when the session still lives in `<workspace>/.tea/sessions`.
    pub legacy: bool,
}

fn collect_session_dirs(root: &Path, legacy: bool, out: &mut Vec<SessionDir>) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let mut found: Vec<SessionDir> = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let events = p.join("events.jsonl");
        if !events.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
        if out.iter().any(|d| d.id == name) || found.iter().any(|d| d.id == name) {
            continue;
        }
        found.push(SessionDir { id: name.to_string(), dir: p, events, legacy });
    }
    out.extend(found);
}

/// List sessions from the new home root and the legacy workspace root, merged
/// and sorted by session id. When the same id exists in both, the new-root
/// entry wins.
pub fn list_session_dirs_in(new_root: &Path, legacy_root: &Path) -> Vec<SessionDir> {
    let mut out = Vec::new();
    collect_session_dirs(new_root, false, &mut out);
    collect_session_dirs(legacy_root, true, &mut out);
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// List sessions for `workspace` (new home root + legacy workspace root).
pub fn list_session_dirs(workspace: &Path) -> Vec<SessionDir> {
    list_session_dirs_in(&sessions_root(workspace), &legacy_sessions_root(workspace))
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_all(&entry.path(), &to)?;
        } else if ft.is_file() {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Best-effort migration of a single legacy session directory
/// `<legacy_root>/<session>` into `<new_root>/<session>`.
///
/// The directory is copied into a temporary sibling first, then renamed into
/// place, so a failed copy never shadows the legacy session. After a complete
/// copy exists in the new root, the legacy directory is removed (silently
/// ignored if that fails, e.g. read-only workspace). Returns `true` when the
/// session now exists under `new_root` with an `events.jsonl`.
pub fn migrate_session_in(workspace: &Path, new_root: &Path, legacy_root: &Path, session: &str) -> bool {
    if validate_session_id(session).is_err() {
        return false;
    }
    let src = legacy_root.join(session);
    if !src.is_dir() {
        return false;
    }
    let dst = new_root.join(session);
    if src == dst {
        return dst.join("events.jsonl").is_file();
    }
    if !dst.join("events.jsonl").is_file() {
        if std::fs::create_dir_all(new_root).is_err() {
            return false;
        }
        write_project_metadata(workspace, new_root);
        let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let tmp = new_root.join(format!(".{session}.migrating-{}-{nanos}", std::process::id()));
        let ok = copy_dir_all(&src, &tmp).is_ok() && std::fs::rename(&tmp, &dst).is_ok();
        if !ok {
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }
    if dst.join("events.jsonl").is_file() {
        // A complete copy exists in the home root; drop the legacy duplicate.
        let _ = std::fs::remove_dir_all(&src);
        true
    } else {
        false
    }
}

/// Best-effort migration of every legacy session under `legacy_root` into
/// `new_root`. Returns the ids that are now available (and cleaned) in the new
/// root. Existing new-root sessions win and invalid entries are skipped.
pub fn migrate_legacy_sessions_in(workspace: &Path, new_root: &Path, legacy_root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(legacy_root) else { return Vec::new() };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if validate_session_id(&name).is_err() || !e.path().is_dir() {
                return None;
            }
            Some(name)
        })
        .collect();
    ids.sort();
    let mut migrated = Vec::new();
    for id in ids {
        if !legacy_root.join(&id).join("events.jsonl").is_file() {
            continue;
        }
        if migrate_session_in(workspace, new_root, legacy_root, &id) {
            migrated.push(id);
        }
    }
    migrated
}

/// Migrate all legacy workspace sessions for `workspace` into the Tea home
/// (best effort; see [`migrate_legacy_sessions_in`]).
pub fn migrate_legacy_sessions(workspace: &Path) -> Vec<String> {
    migrate_legacy_sessions_in(workspace, &sessions_root(workspace), &legacy_sessions_root(workspace))
}

/// Resolve a session id under explicit roots: the new home root first, then
/// the legacy workspace root. A legacy-only session is migrated best-effort
/// into the new root; if migration fails the legacy path is returned.
pub fn resolve_session_path_in(workspace: &Path, new_root: &Path, legacy_root: &Path, session: &str) -> Option<PathBuf> {
    let new_events = new_root.join(session).join("events.jsonl");
    if new_events.is_file() {
        return Some(new_events);
    }
    let legacy_events = legacy_root.join(session).join("events.jsonl");
    if !legacy_events.is_file() {
        return None;
    }
    if migrate_session_in(workspace, new_root, legacy_root, session) && new_events.is_file() {
        Some(new_events)
    } else {
        Some(legacy_events)
    }
}

/// Resolve a session id for `workspace`: new home root first, then legacy
/// `<workspace>/.tea/sessions` (migrated best-effort when only legacy exists).
pub fn resolve_session_path(workspace: &Path, session: &str) -> Option<PathBuf> {
    resolve_session_path_in(workspace, &sessions_root(workspace), &legacy_sessions_root(workspace), session)
}

/// Most recently modified `events.jsonl` among explicit roots (new + legacy).
pub fn most_recent_session_in(new_root: &Path, legacy_root: &Path) -> Option<PathBuf> {
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for s in list_session_dirs_in(new_root, legacy_root) {
        let Ok(meta) = std::fs::metadata(&s.events) else { continue };
        let t = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().map(|(bt, _)| t > *bt).unwrap_or(true) {
            best = Some((t, s.events));
        }
    }
    best.map(|(_, p)| p)
}

/// Most recently modified session event log for `workspace`, after a
/// best-effort migration of legacy sessions into the home root.
pub fn most_recent_session(workspace: &Path) -> Option<PathBuf> {
    let _ = migrate_legacy_sessions(workspace);
    most_recent_session_in(&sessions_root(workspace), &legacy_sessions_root(workspace))
}

/// Search session event logs under explicit new + legacy roots.
/// See [`search_sessions`] for query semantics.
pub fn search_sessions_in(new_root: &Path, legacy_root: &Path, query: &str, limit: usize) -> Vec<SessionHit> {
    let limit = limit.clamp(1, 500);
    let tokens: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    // (mtime, session_id, events_path)
    let mut sessions: Vec<(SystemTime, String, PathBuf)> = list_session_dirs_in(new_root, legacy_root)
        .into_iter()
        .map(|s| {
            let mtime = std::fs::metadata(&s.events).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            (mtime, s.id, s.events)
        })
        .collect();
    sessions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut out: Vec<SessionHit> = Vec::new();
    for (_, sid, events) in sessions {
        if out.len() >= limit {
            break;
        }
        let mut hits: Vec<SessionHit> = Vec::new();
        search_session_file(&events, &sid, &tokens, &tokens, &mut hits, limit - out.len());
        hits.sort_by_key(|h| h.seq);
        out.extend(hits);
    }
    out
}

/// Search all sessions for `workspace` under the home root
/// (`~/.tea/projects/<project-key>/sessions/<id>/events.jsonl`) plus the
/// legacy `<workspace>/.tea/sessions/*/events.jsonl` (new root wins duplicate
/// ids). Query tokens are whitespace-separated and ANDed, case-insensitive.
/// Sessions are ordered newest-first (by events.jsonl mtime); hits within a
/// session by ascending `seq`. An empty query returns no hits.
pub fn search_sessions(workspace: &Path, query: &str, limit: usize) -> Vec<SessionHit> {
    search_sessions_in(&sessions_root(workspace), &legacy_sessions_root(workspace), query, limit)
}

/// Validate a session id for destructive operations.
///
/// Session directories live directly under a sessions root
/// (`<home>/projects/<project-key>/sessions/<id>` or the legacy
/// `<workspace>/.tea/sessions/<id>`), so the id must be a single normal path
/// component: non-empty, only ASCII letters, digits, `.`, `_` and `-`, must
/// not start with `.` (this also rejects `.` and `..` as well as hidden
/// entries), and at most 255 bytes.
pub fn validate_session_id(session: &str) -> Result<(), String> {
    if session.is_empty() {
        return Err("invalid session id: empty".to_string());
    }
    if session.len() > 255 {
        return Err(format!("invalid session id `{session}`: too long (max 255 bytes)"));
    }
    if session.starts_with('.') || !session.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.') {
        return Err(format!(
            "invalid session id `{session}`: must be a single directory name using only letters, digits, `.`, `_` and `-`, and must not start with `.`"
        ));
    }
    Ok(())
}

/// Delete `<session>` directly inside one sessions root. Returns `Ok(None)`
/// when the root does not exist or the session is not in it.
fn delete_session_in_root(root: &Path, session: &str) -> Result<Option<PathBuf>, String> {
    if !root.exists() {
        return Ok(None);
    }
    let root_canon = std::fs::canonicalize(root).map_err(|_| format!("sessions directory not found: {}", root.display()))?;
    let target = root.join(session);
    let meta = match std::fs::symlink_metadata(&target) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("inspect session `{session}` at {}: {e}", target.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to delete session `{session}`: {} is a symlink", target.display()));
    }
    if !meta.is_dir() {
        return Err(format!("session `{session}` is not a directory: {}", target.display()));
    }
    // Resolve the target and require it to be a direct child of the canonical
    // sessions root, so a symlinked/junctioned entry can never escape it.
    let target_canon = std::fs::canonicalize(&target).map_err(|e| format!("resolve session `{session}`: {e}"))?;
    if target_canon.parent() != Some(root_canon.as_path()) {
        return Err(format!("refusing to delete session `{session}`: {} is outside {}", target.display(), root_canon.display()));
    }
    std::fs::remove_dir_all(&target_canon).map_err(|e| format!("delete session `{session}` at {}: {e}", target.display()))?;
    Ok(Some(target))
}

/// Delete a session directory from explicit new/legacy roots.
///
/// The id is validated with [`validate_session_id`]; the target must be an
/// existing real directory directly inside one of the sessions roots
/// (symlinks and directories that resolve outside the root are refused). Both
/// roots are checked so duplicate copies (e.g. after a partial migration) are
/// removed and cannot resurface. Returns the removed session directory path
/// (the new-root path when both existed).
pub fn delete_session_in(new_root: &Path, legacy_root: &Path, session: &str) -> Result<PathBuf, String> {
    validate_session_id(session)?;
    let mut deleted: Option<PathBuf> = None;
    let mut saw_root = false;
    for root in [new_root, legacy_root] {
        if !root.exists() {
            continue;
        }
        saw_root = true;
        if let Some(path) = delete_session_in_root(root, session)? {
            if deleted.is_none() {
                deleted = Some(path);
            }
        }
    }
    if let Some(path) = deleted {
        return Ok(path);
    }
    if !saw_root {
        return Err(format!("sessions directory not found: {}", new_root.display()));
    }
    Err(format!("session `{session}` not found under {} or {}", new_root.display(), legacy_root.display()))
}

/// Delete a session directory under the Tea home
/// (`<home>/projects/<project-key>/sessions/<session>`) or the legacy
/// `<workspace>/.tea/sessions/<session>` (see [`delete_session_in`]).
pub fn delete_session(workspace: &Path, session: &str) -> Result<PathBuf, String> {
    delete_session_in(&sessions_root(workspace), &legacy_sessions_root(workspace), session)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_session_search_{name}_{}_{}",
            std::process::id(),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// (root, workspace, config_root, new sessions root, legacy sessions root)
    fn fixture(name: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        let root = tmp(name);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        let new_root = sessions_root_in(&cfg, &ws);
        let legacy_root = legacy_sessions_root(&ws);
        (root, ws, cfg, new_root, legacy_root)
    }

    fn write_events(session_dir: &Path, lines: &[&str]) {
        std::fs::create_dir_all(session_dir).unwrap();
        std::fs::write(session_dir.join("events.jsonl"), lines.join("\n") + "\n").unwrap();
    }

    fn write_new_session(root: &Path, sid: &str, lines: &[&str]) {
        write_events(&root.join(sid), lines);
    }

    fn write_session(root: &Path, sid: &str, lines: &[&str]) {
        write_events(&legacy_sessions_root(root).join(sid), lines);
    }

    #[test]
    fn searches_user_assistant_and_tool_events_with_snippets() {
        let (root, _ws, _cfg, new_root, legacy_root) = fixture("basic");
        write_new_session(
            &new_root,
            "ses_alpha",
            &[
                r#"{"seq":1,"session_id":"ses_alpha","type":"session/created","data":{"cwd":"/w"}}"#,
                r#"{"seq":2,"session_id":"ses_alpha","type":"message/user","data":{"content":"Please refactor the cache layer and add tests"}}"#,
                r#"{"seq":3,"session_id":"ses_alpha","type":"message/assistant","data":{"blocks":[{"type":"text","text":"I will update the cache prefix logic and run cargo test."}]}}"#,
                r#"{"seq":4,"session_id":"ses_alpha","type":"tool/call","data":{"call_id":"c1","name":"shell","args":{"command":"cargo test cache"}}}"#,
                r#"{"seq":5,"session_id":"ses_alpha","type":"tool/result","data":{"call_id":"c1","preview":"test cache::prefix ... ok","status":"ok"}}"#,
                r#"not json at all"#,
            ],
        );
        let hits = search_sessions_in(&new_root, &legacy_root, "cache", 20);
        assert_eq!(hits.len(), 4, "{hits:?}");
        assert_eq!(hits[0].seq, 2);
        assert_eq!(hits[0].kind, "user");
        assert!(hits[0].snippet.contains("cache layer"), "{}", hits[0].snippet);
        assert_eq!(hits[1].seq, 3);
        assert_eq!(hits[1].kind, "assistant");
        assert_eq!(hits[2].kind, "tool");
        assert_eq!(hits[3].kind, "tool");
        // ANDed tokens.
        let hits = search_sessions_in(&new_root, &legacy_root, "cache prefix", 20);
        // assistant text (seq 3) and the tool result preview (seq 5) both match.
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].seq, 3);
        assert_eq!(hits[1].seq, 5);
        // Case-insensitive.
        assert_eq!(search_sessions_in(&new_root, &legacy_root, "CACHE", 20).len(), 4);
        // Empty query → no hits; limit respected.
        assert!(search_sessions_in(&new_root, &legacy_root, "  ", 20).is_empty());
        assert_eq!(search_sessions_in(&new_root, &legacy_root, "cache", 2).len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn orders_newest_session_first_and_ignores_missing_workspace() {
        let (root, _ws, _cfg, new_root, legacy_root) = fixture("order");
        write_new_session(&new_root, "ses_old", &[r#"{"seq":1,"type":"message/user","data":{"content":"needle in old session"}}"#]);
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_new_session(&new_root, "ses_new", &[r#"{"seq":1,"type":"message/user","data":{"content":"needle in new session"}}"#]);
        let hits = search_sessions_in(&new_root, &legacy_root, "needle", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].session_id, "ses_new");
        assert_eq!(hits[1].session_id, "ses_old");
        // Missing workspace is empty, not an error.
        let missing_new = root.join("does-not-exist/new");
        let missing_legacy = root.join("does-not-exist/legacy");
        assert!(search_sessions_in(&missing_new, &missing_legacy, "needle", 10).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn long_text_is_collapsed_and_capped() {
        let (root, _ws, _cfg, new_root, legacy_root) = fixture("snippet");
        let long = format!("start\n\n  some   whitespace   needle-in-the-middle {} end", "x".repeat(600));
        let line = serde_json::json!({"seq":7,"type":"message/user","data":{"content": long}}).to_string();
        write_new_session(&new_root, "ses_long", &[&line]);
        let hits = search_sessions_in(&new_root, &legacy_root, "needle-in-the-middle", 5);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.chars().count() <= SNIPPET_MAX_CHARS);
        assert!(hits[0].snippet.contains("needle-in-the-middle"));
        assert!(!hits[0].snippet.contains('\n'));
        assert!(hits[0].snippet.ends_with('…'));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_key_is_deterministic_readable_and_sanitized() {
        let root = tmp("keys");
        let ws_a = root.join("a").join("My Project");
        let ws_b = root.join("b").join("My Project");
        let weird = root.join("we ird@@dir");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        std::fs::create_dir_all(&weird).unwrap();
        let k = project_key(&ws_a);
        assert_eq!(k, project_key(&ws_a), "same workspace must map to the same key");
        assert!(k.starts_with("my-project-"), "{k}");
        let suffix = k.strip_prefix("my-project-").unwrap();
        assert_eq!(suffix.len(), 8, "{k}");
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()), "{k}");
        assert_ne!(k, project_key(&ws_b), "same folder name in a different path must differ");
        // Non-alphanumeric characters are collapsed into single dashes.
        let kw = project_key(&weird);
        assert!(kw.starts_with("we-ird-dir-"), "{kw}");
        assert!(kw.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sessions_root_layout_and_new_session_path_write_project_metadata() {
        let (root, ws, cfg, new_root, _legacy) = fixture("layout");
        assert_eq!(new_root, cfg.join("projects").join(project_key(&ws)).join("sessions"));
        let events = new_session_events_path_in(&cfg, &ws, "ses_new");
        assert_eq!(events, new_root.join("ses_new").join("events.jsonl"));
        assert!(new_root.is_dir(), "sessions root must be created");
        let meta_path = project_dir_in(&cfg, &ws).join("project.json");
        let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
        let normalized = tea_config::normalize_workspace(&ws);
        let key = project_key(&ws);
        assert_eq!(meta["workspace"].as_str(), Some(normalized.as_str()));
        assert_eq!(meta["key"].as_str(), Some(key.as_str()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_sessions_stay_visible_searched_and_new_root_wins_duplicates() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("legacy_visible");
        let needle = r#"{"seq":1,"type":"message/user","data":{"content":"needle legacy only"}}"#;
        let new_needle = r#"{"seq":1,"type":"message/user","data":{"content":"needle new only"}}"#;
        write_session(&ws, "ses_legacy", &[needle]);
        write_new_session(&new_root, "ses_new", &[new_needle]);
        write_session(&ws, "ses_dup", &[r#"{"seq":1,"type":"message/user","data":{"content":"needle old duplicate"}}"#]);
        write_new_session(&new_root, "ses_dup", &[r#"{"seq":1,"type":"message/user","data":{"content":"needle new duplicate"}}"#]);

        let entries = list_session_dirs_in(&new_root, &legacy_root);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["ses_dup", "ses_legacy", "ses_new"]);
        let dup = entries.iter().find(|e| e.id == "ses_dup").unwrap();
        assert!(!dup.legacy, "new root wins duplicate ids");
        assert_eq!(dup.events, new_root.join("ses_dup").join("events.jsonl"));
        let leg = entries.iter().find(|e| e.id == "ses_legacy").unwrap();
        assert!(leg.legacy);
        assert_eq!(leg.events, legacy_root.join("ses_legacy").join("events.jsonl"));

        let hits = search_sessions_in(&new_root, &legacy_root, "needle", 20);
        assert!(hits.iter().any(|h| h.session_id == "ses_legacy" && h.snippet.contains("legacy only")), "{hits:?}");
        assert!(hits.iter().any(|h| h.session_id == "ses_new"), "{hits:?}");
        let dup_hits: Vec<&SessionHit> = hits.iter().filter(|h| h.session_id == "ses_dup").collect();
        assert_eq!(dup_hits.len(), 1, "duplicate id must be searched once: {hits:?}");
        assert!(dup_hits[0].snippet.contains("new duplicate"), "{:?}", dup_hits[0]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_session_path_migrates_legacy_and_falls_back_when_home_unwritable() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("resolve");
        write_session(&ws, "ses_move", &[r#"{"seq":1,"type":"message/user","data":{"content":"move me"}}"#]);
        let artifact = legacy_root.join("ses_move").join("artifacts").join("out.txt");
        std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        std::fs::write(&artifact, "artifact").unwrap();

        let path = resolve_session_path_in(&ws, &new_root, &legacy_root, "ses_move").expect("legacy session resolves");
        assert_eq!(path, new_root.join("ses_move").join("events.jsonl"));
        assert!(path.is_file());
        assert!(new_root.join("ses_move").join("artifacts").join("out.txt").is_file(), "nested files are migrated");
        assert!(!legacy_root.join("ses_move").exists(), "legacy copy is removed after a complete copy");
        assert!(new_root.parent().unwrap().join("project.json").is_file(), "migration writes project metadata");
        assert!(resolve_session_path_in(&ws, &new_root, &legacy_root, "ses_missing").is_none());

        // A new-root session is returned directly.
        write_new_session(&new_root, "ses_here", &[r#"{"seq":1,"type":"message/user","data":{"content":"here"}}"#]);
        assert_eq!(resolve_session_path_in(&ws, &new_root, &legacy_root, "ses_here").unwrap(), new_root.join("ses_here").join("events.jsonl"));

        // When the home root cannot be created (blocker file in the way), the
        // legacy session stays resolvable in place.
        let leftover = legacy_root.join("ses_stay");
        write_events(&leftover, &[r#"{"seq":1,"type":"message/user","data":{"content":"stay"}}"#]);
        let blocker = root.join("blocked");
        std::fs::write(&blocker, "not a directory").unwrap();
        let bad_new_root = blocker.join("projects").join("key").join("sessions");
        let path = resolve_session_path_in(&ws, &bad_new_root, &legacy_root, "ses_stay").expect("legacy fallback resolves");
        assert_eq!(path, leftover.join("events.jsonl"));
        assert!(path.is_file(), "legacy session must remain readable");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrate_legacy_sessions_moves_valid_sessions_and_keeps_new_winners() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("bulk_migrate");
        write_session(&ws, "ses_a", &[r#"{"seq":1,"type":"message/user","data":{"content":"legacy a"}}"#]);
        write_session(&ws, "ses_b", &[r#"{"seq":1,"type":"message/user","data":{"content":"legacy b"}}"#]);
        write_new_session(&new_root, "ses_b", &[r#"{"seq":1,"type":"message/user","data":{"content":"new b"}}"#]);
        write_events(&legacy_root.join(".hidden"), &[r#"{"seq":1,"type":"message/user","data":{"content":"hidden"}}"#]);
        std::fs::create_dir_all(legacy_root.join("ses_no_events")).unwrap();
        std::fs::write(legacy_root.join("not_a_dir"), "x").unwrap();

        let moved = migrate_legacy_sessions_in(&ws, &new_root, &legacy_root);
        assert_eq!(moved, vec!["ses_a".to_string(), "ses_b".to_string()]);
        assert!(!legacy_root.join("ses_a").exists());
        assert!(!legacy_root.join("ses_b").exists());
        assert!(legacy_root.join(".hidden").exists(), "invalid ids are not migrated");
        assert!(legacy_root.join("ses_no_events").exists(), "dirs without events.jsonl are skipped");
        let a = std::fs::read_to_string(new_root.join("ses_a/events.jsonl")).unwrap();
        assert!(a.contains("legacy a"));
        let b = std::fs::read_to_string(new_root.join("ses_b/events.jsonl")).unwrap();
        assert!(b.contains("new b"), "existing new-root session must win: {b}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn most_recent_session_in_picks_newest_across_roots() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("recent");
        write_new_session(&new_root, "ses_old", &[r#"{"seq":1,"type":"message/user","data":{"content":"old"}}"#]);
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_session(&ws, "ses_legacy_new", &[r#"{"seq":1,"type":"message/user","data":{"content":"newer"}}"#]);
        let latest = most_recent_session_in(&new_root, &legacy_root).unwrap();
        assert_eq!(latest, legacy_root.join("ses_legacy_new/events.jsonl"));
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_new_session(&new_root, "ses_newest", &[r#"{"seq":1,"type":"message/user","data":{"content":"newest"}}"#]);
        let latest = most_recent_session_in(&new_root, &legacy_root).unwrap();
        assert_eq!(latest, new_root.join("ses_newest/events.jsonl"));
        assert!(most_recent_session_in(&root.join("none/new"), &root.join("none/legacy")).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_session_removes_from_new_root_and_legacy_fallback() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("delete");
        write_new_session(&new_root, "ses_keep", &[r#"{"seq":1,"type":"message/user","data":{"content":"keep me"}}"#]);
        write_new_session(&new_root, "ses_del", &[r#"{"seq":1,"type":"message/user","data":{"content":"delete me"}}"#]);
        let extra = new_root.join("ses_del/artifacts/out.txt");
        std::fs::create_dir_all(extra.parent().unwrap()).unwrap();
        std::fs::write(&extra, "artifact").unwrap();
        // A stale legacy duplicate must be removed too, so it cannot resurface.
        let stale = legacy_root.join("ses_del");
        write_events(&stale, &[r#"{"seq":1,"type":"message/user","data":{"content":"stale copy"}}"#]);
        // Legacy-only session.
        let legacy_only = legacy_root.join("ses_legacy");
        write_events(&legacy_only, &[r#"{"seq":1,"type":"message/user","data":{"content":"legacy"}}"#]);

        let deleted = delete_session_in(&new_root, &legacy_root, "ses_del").unwrap();
        assert_eq!(deleted, new_root.join("ses_del"));
        assert!(!new_root.join("ses_del").exists(), "session dir must be removed recursively");
        assert!(!stale.exists(), "legacy duplicate must be removed too");
        assert!(new_root.join("ses_keep/events.jsonl").is_file(), "other sessions must stay intact");

        let deleted = delete_session_in(&new_root, &legacy_root, "ses_legacy").unwrap();
        assert_eq!(deleted, legacy_root.join("ses_legacy"));
        assert!(!legacy_only.exists(), "legacy-only session is deleted via fallback");
        assert!(new_root.join("ses_keep/events.jsonl").is_file());

        // Deleting again reports the session as missing.
        let err = delete_session_in(&new_root, &legacy_root, "ses_del").unwrap_err();
        assert!(err.contains("not found"), "{err}");

        // Common session id shapes are accepted.
        for ok in ["ses_08f3abcd", "ses-alpha.1", "A_b-9"] {
            validate_session_id(ok).unwrap_or_else(|e| panic!("{ok} should be valid: {e}"));
        }
        // Silence unused ws warning in this test.
        let _ = ws;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_session_rejects_traversal_and_invalid_ids_without_touching_files() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("delete_guard");
        write_new_session(&new_root, "ses_keep", &[r#"{"seq":1,"type":"message/user","data":{"content":"keep"}}"#]);
        write_events(&legacy_root.join("ses_keep_legacy"), &[r#"{"seq":1,"type":"message/user","data":{"content":"keep legacy"}}"#]);
        let outside = root.join("outside.txt");
        std::fs::write(&outside, "precious").unwrap();
        let file_entry = new_root.join("not_a_dir");
        std::fs::write(&file_entry, "keep").unwrap();

        let bad = [
            "",
            ".",
            "..",
            "../ses_keep",
            "..\\ses_keep",
            "foo/bar",
            "foo\\bar",
            "/abs",
            "C:\\abs",
            "ses_keep/..",
            "ses_keep/sub",
            ".hidden",
            "ses keep",
            "ses_keep\0",
        ];
        for id in bad {
            let err = delete_session_in(&new_root, &legacy_root, id).expect_err(id);
            assert!(err.contains("invalid session id"), "{id:?}: {err}");
        }

        // Missing session: clear error, nothing removed.
        let err = delete_session_in(&new_root, &legacy_root, "ses_missing").unwrap_err();
        assert!(err.contains("not found"), "{err}");
        // A plain file under a sessions root is not a session directory.
        let err = delete_session_in(&new_root, &legacy_root, "not_a_dir").unwrap_err();
        assert!(err.contains("not a directory"), "{err}");
        // Missing sessions roots.
        let err = delete_session_in(&root.join("no-new-root"), &root.join("no-legacy-root"), "ses_keep").unwrap_err();
        assert!(err.contains("sessions directory not found"), "{err}");

        // Everything survived.
        assert!(new_root.join("ses_keep/events.jsonl").is_file());
        assert!(legacy_root.join("ses_keep_legacy/events.jsonl").is_file());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "precious");
        assert!(file_entry.is_file());
        let _ = ws;
        let _ = std::fs::remove_dir_all(&root);
    }
}
