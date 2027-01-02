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
//! remain visible and resumable. Listing is read-only. Resolution tries to
//! move an idle, legacy-only directory into the home root. If the move is
//! unavailable (e.g. across volumes), the legacy location remains usable.
//!
//! Format version 1 keeps the canonical `events.jsonl` name; newer generations
//! live in `session.v<N>.jsonl` next to it (see [`tea_session::format`]) and
//! [`session_log_file_in_dir`] resolves the newest one. Deletions are tracked
//! through an append-only `registry.jsonl` + `.registry.lock` in the sessions
//! root (see [`crate::registry`]): a session with a pending deletion tombstone
//! is hidden from listings and resolution until cleanup completes.

use crate::registry::{self, RegistryEvent};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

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

/// Event-log path for one session: `<sessions root>/<id>/<current log file>`
/// (format v1 keeps the canonical `events.jsonl`).
pub fn session_events_path(workspace: &Path, id: &str) -> PathBuf {
    session_dir(workspace, id).join(tea_session::format::generation_filename(tea_session::format::CURRENT_FORMAT))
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
    root.join(id).join(tea_session::format::generation_filename(tea_session::format::CURRENT_FORMAT))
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

/// Event-log file inside one session directory, generation-aware: the highest
/// `session.v<N>.jsonl` generation if present, otherwise `events.jsonl`
/// (format version 1). Returns `None` when the directory has no session log.
pub fn session_log_file_in_dir(dir: &Path) -> Option<PathBuf> {
    if let Ok(Some((_, path))) = tea_session::format::resolve_generation(dir) {
        return Some(path);
    }
    let legacy = dir.join(tea_session::format::LEGACY_FILENAME);
    legacy.is_file().then_some(legacy)
}

/// File inside a session directory holding the user-chosen display title. It overrides
/// the agent-generated title (a `session/titled` event) and the `session-N` fallback.
pub const SESSION_TITLE_FILE: &str = "title.json";

/// User-chosen session title from `<session dir>/title.json`, if any.
pub fn read_session_title(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join(SESSION_TITLE_FILE)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let t = v.get("title").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty())?;
    Some(t.to_string())
}

/// Set the user-chosen session title. A blank title clears the override (the agent title
/// or `session-N` fallback applies again).
pub fn write_session_title(dir: &Path, title: &str) -> Result<(), String> {
    let path = dir.join(SESSION_TITLE_FILE);
    let t = title.trim();
    if t.is_empty() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("remove {}: {e}", path.display())),
        };
    }
    if !dir.is_dir() {
        return Err(format!("session directory not found: {}", dir.display()));
    }
    let body = serde_json::to_string_pretty(&serde_json::json!({"title": t})).map_err(|e| e.to_string())?;
    crate::write_atomic(&path, body.as_bytes())
}

fn collect_session_dirs(root: &Path, legacy: bool, out: &mut Vec<SessionDir>) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let mut found: Vec<SessionDir> = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let Some(events) = session_log_file_in_dir(&p) else { continue };
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
        if out.iter().any(|d| d.id == name) || found.iter().any(|d| d.id == name) {
            continue;
        }
        found.push(SessionDir { id: name.to_string(), dir: p, events, legacy });
    }
    out.extend(found);
}

fn list_session_dirs_impl(new_root: &Path, legacy_root: &Path, include_tombstoned: bool) -> Vec<SessionDir> {
    let mut out = Vec::new();
    collect_session_dirs(new_root, false, &mut out);
    collect_session_dirs(legacy_root, true, &mut out);
    if !include_tombstoned {
        let state = registry::project_registry(new_root);
        out.retain(|d| !state.is_tombstoned(&d.id));
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// List sessions from the new home root and the legacy workspace root, merged
/// and sorted by session id. When the same id exists in both, the new-root
/// entry wins. Tombstoned sessions (deletion started but not finished) are
/// hidden; see [`list_session_dirs_including_deleted_in`].
pub fn list_session_dirs_in(new_root: &Path, legacy_root: &Path) -> Vec<SessionDir> {
    list_session_dirs_impl(new_root, legacy_root, false)
}

/// Like [`list_session_dirs_in`], but also includes tombstoned sessions.
pub fn list_session_dirs_including_deleted_in(new_root: &Path, legacy_root: &Path) -> Vec<SessionDir> {
    list_session_dirs_impl(new_root, legacy_root, true)
}

/// List sessions for `workspace` (new home root + legacy workspace root).
/// Tombstoned sessions are hidden; see [`list_session_dirs_including_deleted`].
pub fn list_session_dirs(workspace: &Path) -> Vec<SessionDir> {
    list_session_dirs_in(&sessions_root(workspace), &legacy_sessions_root(workspace))
}

/// Like [`list_session_dirs`], but also includes tombstoned sessions.
pub fn list_session_dirs_including_deleted(workspace: &Path) -> Vec<SessionDir> {
    list_session_dirs_including_deleted_in(&sessions_root(workspace), &legacy_sessions_root(workspace))
}

/// Only a successful directory rename transfers ownership of the history and
/// its attachments. A matching session id at the destination proves nothing
/// about the completeness of either copy. Preserve both on every collision.
pub fn migrate_session_in(workspace: &Path, new_root: &Path, legacy_root: &Path, session: &str) -> bool {
    if validate_session_id(session).is_err() || registry::is_tombstoned(new_root, session) {
        return false;
    }
    let Ok(Some((src, _))) = checked_session_dir(legacy_root, session) else { return false };
    let dst = new_root.join(session);
    let Some(log) = session_log_file_in_dir(&src) else { return false };
    if !matches!(dst.try_exists(), Ok(false)) || src.join(DELETING_MARKER).exists() {
        return false;
    }

    // Reserve the main lease path even when this log predates execution
    // leases, so a concurrent resume cannot acquire the first lease mid-move.
    let mut lease = log.into_os_string();
    lease.push(SESSION_EXEC_LOCK_SUFFIX);
    if OpenOptions::new().write(true).create(true).truncate(false).open(lease).is_err() {
        return false;
    }
    let Ok(locks) = acquire_session_locks(&src, 0) else { return false };
    if src.join(DELETING_MARKER).exists() || registry::is_tombstoned(new_root, session) || std::fs::create_dir_all(new_root).is_err() {
        return false;
    }
    write_project_metadata(workspace, new_root);
    // Windows does not move a folder while a file in it is open, and the locks are such
    // files. It is safe to give them up here: if somebody starts to use the session now,
    // it is their open file that stops the move.
    if cfg!(windows) {
        drop(locks);
    }
    matches!(dst.try_exists(), Ok(false)) && std::fs::rename(src, dst).is_ok()
}

/// Best-effort migration of every legacy session under `legacy_root` into
/// `new_root`. Returns only the ids actually moved. Existing new-root sessions
/// win lookup precedence while their legacy counterparts remain intact.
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
        if session_log_file_in_dir(&legacy_root.join(&id)).is_none() {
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
/// Tombstoned sessions (pending deletion) resolve to `None`. The returned path
/// is the highest log generation present (`session.v<N>.jsonl` or
/// `events.jsonl`).
pub fn resolve_session_path_in(workspace: &Path, new_root: &Path, legacy_root: &Path, session: &str) -> Option<PathBuf> {
    if registry::is_tombstoned(new_root, session) {
        return None;
    }
    let new_dir = new_root.join(session);
    if let Some(events) = session_log_file_in_dir(&new_dir) {
        return Some(events);
    }
    let legacy_events = session_log_file_in_dir(&legacy_root.join(session))?;
    if migrate_session_in(workspace, new_root, legacy_root, session) {
        if let Some(events) = session_log_file_in_dir(&new_dir) {
            return Some(events);
        }
    }
    Some(legacy_events)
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

/// Writer lock file kept by [`tea_protocol::EventLog`] inside a session dir.
const SESSION_WRITER_LOCK: &str = ".writer.lock";
/// Marker written inside a session dir while its deletion is in progress.
const DELETING_MARKER: &str = ".deleting.json";
/// Poll interval while waiting for a live writer to release the session.
const WRITER_LOCK_POLL: Duration = Duration::from_millis(50);

/// Options for [`delete_session_ex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteOptions {
    /// How long to wait for a live writer holding `.writer.lock` before
    /// failing with [`DeleteError::Busy`], in milliseconds.
    pub cleanup_timeout_ms: u64,
    /// When true, the `cascade` callback runs before anything is tombstoned or
    /// deleted.
    pub cascade: bool,
}

impl Default for DeleteOptions {
    fn default() -> Self {
        Self { cleanup_timeout_ms: 5000, cascade: true }
    }
}

/// Outcome of a successful [`delete_session_ex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteReport {
    pub session_id: String,
    /// Sum of the bytes reclaimed from every removed session directory.
    pub reclaimed_bytes: u64,
    /// Total time spent waiting for live writers to release the session.
    pub waited_ms: u64,
}

/// Errors from [`delete_session_ex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteError {
    /// No session directory exists under either root and no tombstone is
    /// pending.
    NotFound(String),
    /// A live writer still held `.writer.lock` after the cleanup timeout; the
    /// tombstone and `.deleting.json` marker are left in place.
    Busy { waited_ms: u64 },
    /// Invalid session id or unsafe target (symlink, outside the sessions
    /// root, or not a directory).
    Invalid(String),
    /// Filesystem or registry failure.
    Io(String),
}

impl fmt::Display for DeleteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeleteError::NotFound(msg) => write!(f, "{msg}"),
            DeleteError::Busy { waited_ms } => write!(f, "session is busy: writer lock still held after {waited_ms} ms"),
            DeleteError::Invalid(msg) => write!(f, "{msg}"),
            DeleteError::Io(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for DeleteError {}

/// Resolve and safety-check one session directory inside `root`.
///
/// Returns `Ok(None)` when the root or the session entry does not exist.
/// Refuses symlinks, non-directories and anything that resolves outside the
/// canonical sessions root (so a symlinked/junctioned entry can never escape).
/// On success returns `(requested path, canonical path)`.
fn checked_session_dir(root: &Path, session: &str) -> Result<Option<(PathBuf, PathBuf)>, String> {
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
    // sessions root.
    let target_canon = std::fs::canonicalize(&target).map_err(|e| format!("resolve session `{session}`: {e}"))?;
    if target_canon.parent() != Some(root_canon.as_path()) {
        return Err(format!("refusing to delete session `{session}`: {} is outside {}", target.display(), root_canon.display()));
    }
    Ok(Some((target, target_canon)))
}

fn classify_delete_error(message: String) -> DeleteError {
    if message.starts_with("sessions directory not found") {
        DeleteError::NotFound(message)
    } else if message.starts_with("refusing to delete") || message.contains("is not a directory") {
        DeleteError::Invalid(message)
    } else {
        DeleteError::Io(message)
    }
}

/// Delete `<session>` directly inside one sessions root. Returns `Ok(None)`
/// when the root does not exist or the session is not in it.
fn delete_session_in_root(root: &Path, session: &str) -> Result<Option<PathBuf>, String> {
    let Some((target, target_canon)) = checked_session_dir(root, session)? else {
        return Ok(None);
    };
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

fn is_lock_contended(error: &std::io::Error, contended_code: Option<i32>) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock || (contended_code.is_some() && error.raw_os_error() == contended_code)
}

const SESSION_EXEC_LOCK_SUFFIX: &str = ".session.lock";

/// Nonblocking attempt on every currently present `<log>.session.lock` file in
/// `dir`. `None` means at least one is still held (all acquired guards in this
/// attempt are dropped by the caller before sleeping).
fn try_acquire_session_exec_locks(dir: &Path, contended_code: Option<i32>) -> Result<Option<Vec<std::fs::File>>, DeleteError> {
    let mut lock_paths: Vec<PathBuf> = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(DeleteError::Io(format!("read session dir {} for session locks: {e}", dir.display()))),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(SESSION_EXEC_LOCK_SUFFIX) {
            continue;
        }
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        lock_paths.push(entry.path());
    }
    lock_paths.sort();
    let mut files = Vec::with_capacity(lock_paths.len());
    for path in lock_paths {
        // Never create new lock files during deletion: only lock ones already
        // created by live/recent Runner leases.
        let file = match OpenOptions::new().read(true).write(true).create(false).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(DeleteError::Io(format!("open session exec lock {}: {e}", path.display()))),
        };
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => files.push(file),
            Err(error) if is_lock_contended(&error, contended_code) => return Ok(None),
            Err(e) => return Err(DeleteError::Io(format!("lock session exec lock {}: {e}", path.display()))),
        }
    }
    Ok(Some(files))
}

/// Wait up to `timeout_ms` for both `<dir>/.writer.lock` and every existing
/// `<log>.session.lock` execution lease. The caller has already written
/// `.deleting.json`, which stops `EventLog` from granting NEW leases (checked
/// before and after lock acquisition), so no new lease can appear behind our
/// back. Returns all held lock files to keep alive through directory removal.
fn acquire_session_locks(dir: &Path, timeout_ms: u64) -> Result<Vec<std::fs::File>, DeleteError> {
    let lock_path = dir.join(SESSION_WRITER_LOCK);
    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms);
    let contended = fs2::lock_contended_error().raw_os_error();
    loop {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| DeleteError::Io(format!("open writer lock {}: {e}", lock_path.display())))?;
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => {
                if let Some(mut exec_locks) = try_acquire_session_exec_locks(dir, contended)? {
                    let mut all = Vec::with_capacity(1 + exec_locks.len());
                    all.push(file);
                    all.append(&mut exec_locks);
                    return Ok(all);
                }
            }
            Err(error) if is_lock_contended(&error, contended) => {}
            Err(error) => return Err(DeleteError::Io(format!("lock writer lock {}: {error}", lock_path.display()))),
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(DeleteError::Busy { waited_ms: started.elapsed().as_millis() as u64 });
        }
        std::thread::sleep(WRITER_LOCK_POLL.min(deadline - now));
    }
}

fn write_deleting_marker(dir: &Path, actor: &str) -> Result<(), DeleteError> {
    let marker = serde_json::json!({
        "actor": actor,
        "reason": "delete",
        "ts": registry::now_rfc3339(),
    });
    let path = dir.join(DELETING_MARKER);
    std::fs::write(&path, marker.to_string()).map_err(|e| DeleteError::Io(format!("write {}: {e}", path.display())))
}

/// Recursive sum of regular-file sizes under `dir` (best effort; symlinks are
/// not followed).
fn dir_size_best_effort(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_dir() {
            total = total.saturating_add(dir_size_best_effort(&path));
        } else if meta.file_type().is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Delete a session with registry tombstone, cascade, writer-lock handshake
/// and index eviction.
///
/// Steps:
/// 1. Validate `session` ([`validate_session_id`]); invalid ids return
///    [`DeleteError::Invalid`].
/// 2. Inspect both roots (new home root, legacy workspace root). If neither
///    contains the session and it is not tombstoned, return
///    [`DeleteError::NotFound`].
/// 3. When `opts.cascade` is set, call `cascade(session)` before touching
///    anything.
/// 4. Append `SessionDeleting` to `<new_root>/registry.jsonl` (unless the
///    session is already tombstoned).
/// 5. For each root containing the session directory: write `.deleting.json`,
///    wait up to `opts.cleanup_timeout_ms` for `.writer.lock` and all existing
///    `<log>.session.lock` execution leases (`.deleting.json` blocks new
///    leases), measure the directory size, delete the directory and release
///    the locks. On timeout return [`DeleteError::Busy`] and leave the
///    tombstone + marker for [`gc_tombstones`].
/// 6. Call `evict_index(session)`.
/// 7. Append `SessionDeleted` with the reclaimed byte count.
///
/// The old generation files inside the session dir are deleted with the dir;
/// regeneration happens only on read (see [`tea_session::format`]).
pub fn delete_session_ex(
    workspace: &Path,
    session: &str,
    actor: &str,
    opts: DeleteOptions,
    cascade: &mut dyn FnMut(&str),
    evict_index: &mut dyn FnMut(&str),
) -> Result<DeleteReport, DeleteError> {
    validate_session_id(session).map_err(DeleteError::Invalid)?;
    let new_root = sessions_root(workspace);
    let legacy_root = legacy_sessions_root(workspace);

    let mut targets: Vec<(PathBuf, PathBuf)> = Vec::new();
    for root in [&new_root, &legacy_root] {
        if let Some(found) = checked_session_dir(root, session).map_err(classify_delete_error)? {
            targets.push(found);
        }
    }
    let tombstoned = registry::is_tombstoned(&new_root, session);
    if targets.is_empty() && !tombstoned {
        if !new_root.exists() && !legacy_root.exists() {
            return Err(DeleteError::NotFound(format!("sessions directory not found: {}", new_root.display())));
        }
        return Err(DeleteError::NotFound(format!("session `{session}` not found under {} or {}", new_root.display(), legacy_root.display())));
    }

    if opts.cascade {
        cascade(session);
    }

    if !tombstoned {
        registry::append_registry_event(
            &new_root,
            RegistryEvent::SessionDeleting { session_id: session.to_string(), actor: actor.to_string(), reason: Some("delete".to_string()) },
        )
        .map_err(DeleteError::Io)?;
    }

    let mut reclaimed_bytes = 0u64;
    let mut waited_ms = 0u64;
    for (target, target_canon) in targets {
        write_deleting_marker(&target, actor)?;
        let lock_started = Instant::now();
        let lock_files = acquire_session_locks(&target, opts.cleanup_timeout_ms)?;
        waited_ms = waited_ms.saturating_add(lock_started.elapsed().as_millis() as u64);
        let bytes = dir_size_best_effort(&target);
        if let Err(error) = std::fs::remove_dir_all(&target_canon) {
            drop(lock_files);
            return Err(DeleteError::Io(format!("delete session `{session}` at {}: {error}", target.display())));
        }
        drop(lock_files);
        reclaimed_bytes = reclaimed_bytes.saturating_add(bytes);
    }

    evict_index(session);

    registry::append_registry_event(&new_root, RegistryEvent::SessionDeleted { session_id: session.to_string(), actor: actor.to_string(), reclaimed_bytes })
        .map_err(DeleteError::Io)?;

    Ok(DeleteReport { session_id: session.to_string(), reclaimed_bytes, waited_ms })
}

/// Delete a session directory under the Tea home
/// (`<home>/projects/<project-key>/sessions/<session>`) or the legacy
/// `<workspace>/.tea/sessions/<session>`.
///
/// Compatibility wrapper over [`delete_session_ex`] with
/// [`DeleteOptions::default`] and no-op callbacks; returns the removed session
/// directory path (the new-root path when both existed).
pub fn delete_session(workspace: &Path, session: &str) -> Result<PathBuf, String> {
    let new_root = sessions_root(workspace);
    let legacy_root = legacy_sessions_root(workspace);
    let had_new = std::fs::symlink_metadata(new_root.join(session)).is_ok();
    let had_legacy = std::fs::symlink_metadata(legacy_root.join(session)).is_ok();
    let mut no_cascade = |_: &str| {};
    let mut no_evict = |_: &str| {};
    delete_session_ex(workspace, session, "local", DeleteOptions::default(), &mut no_cascade, &mut no_evict).map_err(|e| e.to_string())?;
    if had_new {
        Ok(new_root.join(session))
    } else if had_legacy {
        Ok(legacy_root.join(session))
    } else {
        Ok(new_root.join(session))
    }
}

/// Best-effort finish deletion for tombstoned sessions under both roots.
///
/// Iterates ids with a pending `SessionDeleting` tombstone and calls
/// [`delete_session_ex`] with `cleanup_timeout_ms: 500` and no cascade/evict
/// callbacks. Returns the ids whose deletion completed during this pass
/// (sorted by id); sessions whose writer is still busy are skipped and stay
/// tombstoned for the next run.
pub fn gc_tombstones(workspace: &Path, actor: &str) -> Vec<String> {
    let new_root = sessions_root(workspace);
    let state = registry::project_registry(&new_root);
    let opts = DeleteOptions { cleanup_timeout_ms: 500, cascade: false };
    let mut finished = Vec::new();
    for id in state.deleting {
        if state.deleted.contains(&id) {
            continue;
        }
        let mut no_cascade = |_: &str| {};
        let mut no_evict = |_: &str| {};
        if delete_session_ex(workspace, &id, actor, opts, &mut no_cascade, &mut no_evict).is_ok() {
            finished.push(id);
        }
    }
    finished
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
    fn migrate_legacy_sessions_moves_only_uncontested_sessions() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("bulk_migrate");
        write_session(&ws, "ses_a", &[r#"{"seq":1,"type":"message/user","data":{"content":"legacy a"}}"#]);
        write_session(&ws, "ses_b", &[r#"{"seq":1,"type":"message/user","data":{"content":"legacy b"}}"#]);
        write_new_session(&new_root, "ses_b", &[r#"{"seq":1,"type":"message/user","data":{"content":"new b"}}"#]);
        write_events(&legacy_root.join(".hidden"), &[r#"{"seq":1,"type":"message/user","data":{"content":"hidden"}}"#]);
        std::fs::create_dir_all(legacy_root.join("ses_no_events")).unwrap();
        std::fs::write(legacy_root.join("not_a_dir"), "x").unwrap();

        let moved = migrate_legacy_sessions_in(&ws, &new_root, &legacy_root);
        assert_eq!(moved, vec!["ses_a".to_string()]);
        assert!(!legacy_root.join("ses_a").exists());
        assert!(std::fs::read_to_string(legacy_root.join("ses_b/events.jsonl")).unwrap().contains("legacy b"));
        assert!(legacy_root.join(".hidden").exists(), "invalid ids are not migrated");
        assert!(legacy_root.join("ses_no_events").exists(), "dirs without events.jsonl are skipped");
        let a = std::fs::read_to_string(new_root.join("ses_a/events.jsonl")).unwrap();
        assert!(a.contains("legacy a"));
        let b = std::fs::read_to_string(new_root.join("ses_b/events.jsonl")).unwrap();
        assert!(b.contains("new b"), "existing new-root session must win: {b}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migration_keeps_legacy_history_and_attachments_on_any_destination_collision() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("collision");
        let old = legacy_root.join("ses_one");
        let new = new_root.join("ses_one");
        write_events(&old, &[r#"{"seq":1}"#, r#"{"seq":2}"#]);
        std::fs::write(old.join("attachment"), "original").unwrap();
        std::fs::create_dir_all(&new).unwrap();
        let history = std::fs::read(old.join("events.jsonl")).unwrap();
        for target in [&b""[..], b"{\"seq\":1}\n", history.as_slice()] {
            std::fs::write(new.join("events.jsonl"), target).unwrap();
            assert!(!migrate_session_in(&ws, &new_root, &legacy_root, "ses_one"));
            assert_eq!(std::fs::read(old.join("events.jsonl")).unwrap(), history);
            assert_eq!(std::fs::read_to_string(old.join("attachment")).unwrap(), "original");
            assert_eq!(std::fs::read(new.join("events.jsonl")).unwrap(), target);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn migration_skips_live_writers_and_execution_leases() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("migration_active");
        let old = legacy_root.join("ses_one");
        write_events(&old, &[r#"{"seq":1}"#]);
        for name in [SESSION_WRITER_LOCK, "events.jsonl.session.lock"] {
            let lock = std::fs::File::create(old.join(name)).unwrap();
            fs2::FileExt::lock_exclusive(&lock).unwrap();
            assert!(!migrate_session_in(&ws, &new_root, &legacy_root, "ses_one"));
            assert!(old.join("events.jsonl").exists());
            assert!(!new_root.join("ses_one").exists());
        }
        assert!(migrate_session_in(&ws, &new_root, &legacy_root, "ses_one"));
        assert!(new_root.join("ses_one/events.jsonl").exists());
        std::fs::remove_dir_all(root).unwrap();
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
        // Agent Trace files live inside the session directory and must be
        // deleted together with the chat record (no orphan trace left behind).
        std::fs::write(new_root.join("ses_keep/trace.jsonl"), "{\"seq\":1}\n").unwrap();
        std::fs::write(new_root.join("ses_del/trace.jsonl"), "{\"seq\":1}\n").unwrap();
        std::fs::write(legacy_only.join("trace.jsonl"), "{\"seq\":1}\n").unwrap();

        let deleted = delete_session_in(&new_root, &legacy_root, "ses_del").unwrap();
        assert_eq!(deleted, new_root.join("ses_del"));
        assert!(!new_root.join("ses_del").exists(), "session dir must be removed recursively");
        assert!(!new_root.join("ses_del/trace.jsonl").exists(), "trace file is deleted with the session");
        assert!(!stale.exists(), "legacy duplicate must be removed too");
        assert!(new_root.join("ses_keep/events.jsonl").is_file(), "other sessions must stay intact");
        assert!(new_root.join("ses_keep/trace.jsonl").is_file(), "other sessions keep their trace");

        let deleted = delete_session_in(&new_root, &legacy_root, "ses_legacy").unwrap();
        assert_eq!(deleted, legacy_root.join("ses_legacy"));
        assert!(!legacy_only.exists(), "legacy-only session is deleted via fallback");
        assert!(!legacy_only.join("trace.jsonl").exists(), "legacy session trace is deleted too");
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

    // ---------------------------------------------------------- generation-aware logs

    #[test]
    fn session_log_file_in_dir_picks_highest_generation_and_resolve_returns_it() {
        let (root, ws, _cfg, new_root, legacy_root) = fixture("generation");
        let v1_line = r#"{"v":1,"seq":1,"session_id":"ses_gen","id":"e1","ts":"t","type":"message/user","data":{"content":"v1"}}"#;
        let gen_dir = new_root.join("ses_gen");
        write_events(&gen_dir, &[v1_line]);
        assert_eq!(session_log_file_in_dir(&gen_dir), Some(gen_dir.join("events.jsonl")));
        let v2 = gen_dir.join("session.v2.jsonl");
        std::fs::write(&v2, v1_line).unwrap();
        assert_eq!(session_log_file_in_dir(&gen_dir), Some(v2.clone()), "session.v2.jsonl wins over events.jsonl");
        let v3 = gen_dir.join("session.v3.jsonl");
        std::fs::write(&v3, v1_line).unwrap();
        assert_eq!(session_log_file_in_dir(&gen_dir), Some(v3.clone()));

        // A directory containing only session.vN.jsonl (no events.jsonl) is listed.
        let gen_only = new_root.join("ses_gen_only");
        std::fs::create_dir_all(&gen_only).unwrap();
        std::fs::write(gen_only.join("session.v2.jsonl"), v1_line).unwrap();
        let entries = list_session_dirs_in(&new_root, &legacy_root);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["ses_gen", "ses_gen_only"]);
        let listed = entries.iter().find(|e| e.id == "ses_gen_only").unwrap();
        assert_eq!(listed.events, gen_only.join("session.v2.jsonl"));

        // resolve_session_path_in returns the generation file.
        assert_eq!(resolve_session_path_in(&ws, &new_root, &legacy_root, "ses_gen"), Some(v3));
        assert_eq!(resolve_session_path_in(&ws, &new_root, &legacy_root, "ses_gen_only"), Some(gen_only.join("session.v2.jsonl")));

        // Empty dirs and missing dirs have no log and are not listed.
        let empty = new_root.join("ses_empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(session_log_file_in_dir(&empty), None);
        assert_eq!(session_log_file_in_dir(&new_root.join("nope")), None);
        assert!(!ids.contains(&"ses_empty"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tombstoned_session_is_hidden_from_list_resolve_search_and_migration() {
        let (root, ws, cfg, new_root, legacy_root) = fixture("tombstone");
        let _lock = CONFIG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConfigDirGuard::set(&cfg);
        write_new_session(&new_root, "ses_gone", &[r#"{"seq":1,"type":"message/user","data":{"content":"needle gone"}}"#]);
        write_new_session(&new_root, "ses_live", &[r#"{"seq":1,"type":"message/user","data":{"content":"live"}}"#]);
        write_session(&ws, "ses_gone", &[r#"{"seq":1,"type":"message/user","data":{"content":"needle legacy copy"}}"#]);
        // A pending SessionDeleting tombstone (no SessionDeleted yet).
        registry::append_registry_event(
            &new_root,
            RegistryEvent::SessionDeleting { session_id: "ses_gone".into(), actor: "t".into(), reason: Some("delete".into()) },
        )
        .unwrap();
        assert!(registry::is_tombstoned(&new_root, "ses_gone"));

        let ids = |list: Vec<SessionDir>| list.into_iter().map(|d| d.id).collect::<Vec<_>>();
        assert_eq!(ids(list_session_dirs_in(&new_root, &legacy_root)), vec!["ses_live"]);
        assert_eq!(ids(list_session_dirs_including_deleted_in(&new_root, &legacy_root)), vec!["ses_gone", "ses_live"]);
        assert_eq!(ids(list_session_dirs(&ws)), vec!["ses_live"]);
        assert_eq!(ids(list_session_dirs_including_deleted(&ws)), vec!["ses_gone", "ses_live"]);
        assert_eq!(resolve_session_path_in(&ws, &new_root, &legacy_root, "ses_gone"), None);
        assert_eq!(resolve_session_path(&ws, "ses_gone"), None);
        assert_eq!(resolve_session_path(&ws, "ses_live"), Some(new_root.join("ses_live").join("events.jsonl")));

        // Tombstoned legacy session is not resurrected by migration.
        assert!(!migrate_session_in(&ws, &new_root, &legacy_root, "ses_gone"));
        assert!(legacy_root.join("ses_gone").exists(), "the refused migration leaves the legacy copy in place");
        assert!(search_sessions_in(&new_root, &legacy_root, "needle", 10).is_empty(), "search skips tombstoned sessions");
        assert_eq!(most_recent_session_in(&new_root, &legacy_root), Some(new_root.join("ses_live").join("events.jsonl")));
        assert_eq!(migrate_legacy_sessions_in(&ws, &new_root, &legacy_root), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------------------------------------------------------- delete_session_ex / registry / gc

    static CONFIG_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ConfigDirGuard {
        previous: Option<std::ffi::OsString>,
    }

    impl ConfigDirGuard {
        fn set(cfg: &Path) -> Self {
            let previous = std::env::var_os("TEA_CONFIG_DIR");
            std::env::set_var("TEA_CONFIG_DIR", cfg);
            Self { previous }
        }
    }

    impl Drop for ConfigDirGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("TEA_CONFIG_DIR", value),
                None => std::env::remove_var("TEA_CONFIG_DIR"),
            }
        }
    }

    #[test]
    fn delete_session_ex_waits_for_session_execution_lease_without_writer_lock() {
        use tea_protocol::EventLog;
        let (_root, ws, cfg, new_root, _legacy_root) = fixture("delete_exec_lease");
        let _lock = CONFIG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConfigDirGuard::set(&cfg);
        let sid = "ses_exec_lease";
        let events = new_session_events_path_in(&cfg, &ws, sid);
        {
            let mut log = EventLog::with_file(sid, &events).unwrap();
            log.emit("session/created", serde_json::json!({"cwd": "/w"}));
        }
        // Simulate a second EventLog's live Runner lease holding <log>.session.lock
        // while no EventLog holds directory `.writer.lock`.
        let mut lock_name = events.file_name().unwrap().to_os_string();
        lock_name.push(".session.lock");
        let exec_lock_path = events.with_file_name(lock_name);
        let exec_lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&exec_lock_path).unwrap();
        fs2::FileExt::lock_exclusive(&exec_lock).unwrap();
        let dir = new_root.join(sid);
        assert!(dir.is_dir());

        let mut no_cascade = |_: &str| {};
        let mut no_evict = |_: &str| {};
        let busy = delete_session_ex(&ws, sid, "tester", DeleteOptions { cleanup_timeout_ms: 80, cascade: false }, &mut no_cascade, &mut no_evict).unwrap_err();
        assert!(matches!(busy, DeleteError::Busy { .. }), "active exec lease must block delete even without .writer.lock: {busy:?}");
        assert!(dir.is_dir(), "session directory must survive while execution lease is held");

        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let _ = fs2::FileExt::unlock(&exec_lock);
            drop(exec_lock);
        });
        let report = delete_session_ex(&ws, sid, "tester", DeleteOptions { cleanup_timeout_ms: 2000, cascade: false }, &mut no_cascade, &mut no_evict)
            .expect("delete succeeds once execution lease is released");
        release.join().unwrap();
        assert_eq!(report.session_id, sid);
        assert!(!dir.exists(), "session directory removed after lease release");
    }

    #[test]
    fn delete_session_ex_waits_for_writer_lock_busy_then_succeeds() {
        use tea_protocol::EventLog;
        let (root, ws, cfg, new_root, legacy_root) = fixture("delete_busy");
        let _lock = CONFIG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConfigDirGuard::set(&cfg);
        let sid = "ses_locked";
        let events = new_session_events_path_in(&cfg, &ws, sid);
        // Hold the writer lock through a live EventLog, as a running turn would.
        let mut log = EventLog::with_file(sid, &events).unwrap();
        log.emit("session/created", serde_json::json!({"cwd": "/w"}));
        assert!(log.holds_writer_lock());
        let dir = new_root.join(sid);
        assert!(dir.is_dir());

        let mut cascaded: Vec<String> = Vec::new();
        let mut evicted: Vec<String> = Vec::new();
        let busy = delete_session_ex(
            &ws,
            sid,
            "tester",
            DeleteOptions { cleanup_timeout_ms: 80, cascade: true },
            &mut |id| cascaded.push(id.to_string()),
            &mut |id| evicted.push(id.to_string()),
        )
        .unwrap_err();
        assert!(matches!(busy, DeleteError::Busy { .. }), "{busy:?}");
        assert!(busy.to_string().contains("busy"), "{busy}");
        assert_eq!(cascaded, vec![sid.to_string()], "cascade runs before deletion");
        assert!(evicted.is_empty(), "index is not evicted while the delete is pending");
        // Tombstone, marker and dir stay in place for a retry / gc.
        assert!(dir.is_dir());
        let marker: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".deleting.json")).unwrap()).unwrap();
        assert_eq!(marker["actor"], "tester");
        assert_eq!(marker["reason"], "delete");
        assert!(marker["ts"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(registry::is_tombstoned(&new_root, sid));
        assert!(list_session_dirs_in(&new_root, &legacy_root).is_empty());
        assert_eq!(resolve_session_path_in(&ws, &new_root, &legacy_root, sid), None);
        assert_eq!(list_session_dirs_including_deleted_in(&new_root, &legacy_root).len(), 1);

        // Release the writer lock after ~300 ms; the retry waits and succeeds.
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(log);
        });
        let report = delete_session_ex(
            &ws,
            sid,
            "tester",
            DeleteOptions { cleanup_timeout_ms: 2000, cascade: true },
            &mut |id| cascaded.push(id.to_string()),
            &mut |id| evicted.push(id.to_string()),
        )
        .expect("delete succeeds once the writer releases the lock");
        release.join().unwrap();
        assert_eq!(report.session_id, sid);
        assert!(report.reclaimed_bytes > 0, "events + marker bytes are reclaimed");
        assert!(report.waited_ms >= 100, "waited for the writer: {} ms", report.waited_ms);
        assert!(!dir.exists(), "session dir is removed");
        assert_eq!(evicted, vec![sid.to_string()]);
        assert_eq!(cascaded, vec![sid.to_string(), sid.to_string()]);
        assert!(!registry::is_tombstoned(&new_root, sid));
        let state = registry::project_registry(&new_root);
        assert!(state.deleted.contains(sid));
        assert!(!state.deleting.contains(sid));
        let registry_text = std::fs::read_to_string(new_root.join(registry::REGISTRY_FILENAME)).unwrap();
        assert_eq!(registry_text.lines().filter(|l| l.contains("\"session_deleting\"")).count(), 1, "the retry reuses the existing tombstone");
        let deleted_line = registry_text.lines().find(|l| l.contains("\"session_deleted\"")).unwrap();
        let record: registry::RegistryRecord = serde_json::from_str(deleted_line).unwrap();
        match record.event {
            RegistryEvent::SessionDeleted { session_id, actor, reclaimed_bytes } => {
                assert_eq!(session_id, sid);
                assert_eq!(actor, "tester");
                assert_eq!(reclaimed_bytes, report.reclaimed_bytes);
            }
            other => panic!("unexpected record {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_session_ex_cascade_order_and_zero_timeout_busy() {
        use tea_protocol::EventLog;
        let (root, ws, cfg, new_root, _legacy_root) = fixture("cascade_order");
        let _lock = CONFIG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConfigDirGuard::set(&cfg);
        write_new_session(&new_root, "ses_a", &[r#"{"seq":1,"type":"message/user","data":{"content":"a"}}"#]);
        write_new_session(&new_root, "ses_b", &[r#"{"seq":1,"type":"message/user","data":{"content":"b"}}"#]);

        // cascade: false never invokes the callback.
        let mut calls = 0usize;
        let report =
            delete_session_ex(&ws, "ses_a", "tester", DeleteOptions { cleanup_timeout_ms: 500, cascade: false }, &mut |_| calls += 1, &mut |_| {}).unwrap();
        assert_eq!(calls, 0);
        assert_eq!(report.session_id, "ses_a");
        assert!(report.reclaimed_bytes > 0);

        // With cascade: true the callback runs while the directory still exists.
        let target = new_root.join("ses_b");
        let mut saw_dir_during_cascade = false;
        let report = delete_session_ex(
            &ws,
            "ses_b",
            "tester",
            DeleteOptions::default(),
            &mut |id| saw_dir_during_cascade = id == "ses_b" && target.join("events.jsonl").is_file(),
            &mut |_| {},
        )
        .unwrap();
        assert!(saw_dir_during_cascade, "cascade runs before the directory is deleted");
        assert!(report.reclaimed_bytes > 0);

        // cleanup_timeout_ms: 0 returns Busy immediately while a writer holds the lock.
        write_new_session(&new_root, "ses_zero", &[r#"{"seq":1,"type":"message/user","data":{"content":"z"}}"#]);
        let log = EventLog::with_file("ses_zero", new_root.join("ses_zero").join("events.jsonl")).unwrap();
        let err = delete_session_ex(&ws, "ses_zero", "tester", DeleteOptions { cleanup_timeout_ms: 0, cascade: false }, &mut |_| {}, &mut |_| {}).unwrap_err();
        assert!(matches!(err, DeleteError::Busy { .. }), "{err:?}");
        assert!(new_root.join("ses_zero").is_dir());
        drop(log);
        let report = delete_session_ex(&ws, "ses_zero", "tester", DeleteOptions::default(), &mut |_| {}, &mut |_| {}).unwrap();
        assert!(report.waited_ms < 1000, "uncontended delete should not wait: {} ms", report.waited_ms);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gc_tombstones_finishes_pending_deletions_under_both_roots() {
        let (root, ws, cfg, new_root, legacy_root) = fixture("gc");
        let _lock = CONFIG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConfigDirGuard::set(&cfg);
        // Tombstoned session with both a new-root dir and a stale legacy copy.
        write_new_session(&new_root, "ses_t1", &[r#"{"seq":1,"type":"message/user","data":{"content":"t1"}}"#]);
        write_session(&ws, "ses_t1", &[r#"{"seq":1,"type":"message/user","data":{"content":"legacy t1"}}"#]);
        registry::append_registry_event(
            &new_root,
            RegistryEvent::SessionDeleting { session_id: "ses_t1".into(), actor: "crash".into(), reason: Some("delete".into()) },
        )
        .unwrap();
        // Tombstoned session whose directory is already gone.
        registry::append_registry_event(&new_root, RegistryEvent::SessionDeleting { session_id: "ses_ghost".into(), actor: "crash".into(), reason: None })
            .unwrap();
        // Live session must not be touched.
        write_new_session(&new_root, "ses_live", &[r#"{"seq":1,"type":"message/user","data":{"content":"live"}}"#]);
        registry::register_session(&new_root, "ses_live", &new_root.join("ses_live").to_string_lossy(), None, None, None).unwrap();

        assert_eq!(gc_tombstones(&ws, "gc"), vec!["ses_ghost".to_string(), "ses_t1".to_string()]);
        assert!(!new_root.join("ses_t1").exists());
        assert!(!legacy_root.join("ses_t1").exists());
        assert!(new_root.join("ses_live").join("events.jsonl").is_file());
        let state = registry::project_registry(&new_root);
        assert!(state.deleting.is_empty());
        assert!(state.deleted.contains("ses_t1") && state.deleted.contains("ses_ghost"));
        assert!(gc_tombstones(&ws, "gc").is_empty(), "idempotent once finished");
        assert_eq!(list_session_dirs_in(&new_root, &legacy_root).iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), vec!["ses_live"]);
        // The ghost tombstone resolved to a SessionDeleted with 0 reclaimed bytes.
        let text = std::fs::read_to_string(new_root.join(registry::REGISTRY_FILENAME)).unwrap();
        let ghost_deleted = text
            .lines()
            .filter_map(|l| serde_json::from_str::<registry::RegistryRecord>(l).ok())
            .find(|r| matches!(&r.event, RegistryEvent::SessionDeleted { session_id, .. } if session_id == "ses_ghost"))
            .unwrap();
        assert!(matches!(ghost_deleted.event, RegistryEvent::SessionDeleted { reclaimed_bytes: 0, .. }));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_session_ex_rejects_invalid_missing_and_unsafe_targets() {
        let (root, ws, cfg, new_root, _legacy_root) = fixture("delete_ex_guards");
        let _lock = CONFIG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConfigDirGuard::set(&cfg);
        let opts = DeleteOptions { cleanup_timeout_ms: 200, cascade: false };

        for id in ["", "..", "../ses_keep", "foo/bar", ".hidden", "ses keep"] {
            let err = delete_session_ex(&ws, id, "tester", opts, &mut |_| {}, &mut |_| {}).unwrap_err();
            assert!(matches!(err, DeleteError::Invalid(_)), "{id:?}: {err:?}");
            assert!(err.to_string().contains("invalid session id"), "{id:?}: {err}");
        }
        // Missing roots -> NotFound with the legacy message shape.
        let missing = delete_session_ex(&ws, "ses_missing", "tester", opts, &mut |_| {}, &mut |_| {}).unwrap_err();
        assert!(matches!(missing, DeleteError::NotFound(_)), "{missing:?}");
        assert!(missing.to_string().contains("sessions directory not found"), "{missing}");
        assert!(!new_root.exists(), "a refused delete must not create the registry root");

        write_new_session(&new_root, "ses_keep", &[r#"{"seq":1,"type":"message/user","data":{"content":"keep"}}"#]);
        let missing = delete_session_ex(&ws, "ses_missing", "tester", opts, &mut |_| {}, &mut |_| {}).unwrap_err();
        assert!(matches!(missing, DeleteError::NotFound(_)), "{missing:?}");
        assert!(missing.to_string().contains("not found"), "{missing}");
        assert!(!registry::is_tombstoned(&new_root, "ses_missing"), "not-found must not tombstone");

        // A plain file in a sessions root is not a session directory.
        std::fs::write(new_root.join("not_a_dir"), "keep").unwrap();
        let err = delete_session_ex(&ws, "not_a_dir", "tester", opts, &mut |_| {}, &mut |_| {}).unwrap_err();
        assert!(matches!(err, DeleteError::Invalid(_)), "{err:?}");
        assert!(err.to_string().contains("not a directory"), "{err}");
        assert!(new_root.join("not_a_dir").is_file());

        // A symlinked entry is refused and never followed (when the platform
        // allows creating symlinks; on Windows this needs Developer Mode/admin).
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("precious.txt"), "precious").unwrap();
        let link = new_root.join("ses_link");
        let linked = {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&outside, &link).is_ok()
            }
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_dir(&outside, &link).is_ok()
            }
            #[cfg(not(any(unix, windows)))]
            {
                false
            }
        };
        if linked {
            let err = delete_session_ex(&ws, "ses_link", "tester", opts, &mut |_| {}, &mut |_| {}).unwrap_err();
            assert!(matches!(err, DeleteError::Invalid(_)), "{err:?}");
            assert!(err.to_string().contains("symlink"), "{err}");
            assert!(outside.join("precious.txt").is_file(), "symlink target must survive");
            assert!(std::fs::symlink_metadata(&link).is_ok(), "the link itself is left for manual cleanup");
            assert!(!registry::is_tombstoned(&new_root, "ses_link"), "refused target must not be tombstoned");
        }
        assert!(new_root.join("ses_keep").join("events.jsonl").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_session_compat_api_uses_default_options_and_removes_duplicates() {
        let (root, ws, cfg, new_root, legacy_root) = fixture("cascade_and_old");
        let _lock = CONFIG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ConfigDirGuard::set(&cfg);
        write_new_session(&new_root, "ses_a", &[r#"{"seq":1,"type":"message/user","data":{"content":"a"}}"#]);
        write_session(&ws, "ses_c", &[r#"{"seq":1,"type":"message/user","data":{"content":"legacy c"}}"#]);

        // Legacy-only session via the compatibility wrapper.
        let removed = delete_session(&ws, "ses_c").unwrap();
        assert_eq!(removed, legacy_root.join("ses_c"));
        assert!(!legacy_root.join("ses_c").exists());
        assert!(registry::project_registry(&new_root).deleted.contains("ses_c"));

        // Duplicate id in both roots: both removed, new-root path returned.
        write_new_session(&new_root, "ses_dup", &[r#"{"seq":1,"type":"message/user","data":{"content":"dup"}}"#]);
        write_session(&ws, "ses_dup", &[r#"{"seq":1,"type":"message/user","data":{"content":"dup legacy"}}"#]);
        let removed = delete_session(&ws, "ses_dup").unwrap();
        assert_eq!(removed, new_root.join("ses_dup"));
        assert!(!new_root.join("ses_dup").exists());
        assert!(!legacy_root.join("ses_dup").exists());
        assert!(!registry::is_tombstoned(&new_root, "ses_dup"));

        // Missing session via the old wrapper still errors with "not found".
        let err = delete_session(&ws, "ses_dup").unwrap_err();
        assert!(err.contains("not found"), "{err}");

        // A new-root-only session is removed and reports the new-root path.
        let removed = delete_session(&ws, "ses_a").unwrap();
        assert_eq!(removed, new_root.join("ses_a"));
        assert!(!new_root.join("ses_a").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn session_title_file_roundtrips_and_clears() {
        let root = std::env::temp_dir().join(format!("tea_session_title_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(read_session_title(&root).is_none());
        write_session_title(&root, "  My chat  ").unwrap();
        assert_eq!(read_session_title(&root).as_deref(), Some("My chat"));
        // Blank clears the override.
        write_session_title(&root, "   ").unwrap();
        assert!(read_session_title(&root).is_none());
        // Clearing an already missing title is fine; a missing directory errors for a real title.
        write_session_title(&root, "").unwrap();
        assert!(write_session_title(&root.join("missing"), "x").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
