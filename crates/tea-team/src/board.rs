//! The [`Board`] handle: append-only JSONL storage, cross-process locking,
//! projection and the mutation API.
//!
//! Locking order: a process-global in-process permit per canonical board
//! directory, then the exclusive `fs2` OS lock on `board.lock`. The OS lock
//! covers other processes (and is released automatically if a process
//! crashes); the in-process permit makes same-process threads safe regardless
//! of platform-specific same-process file-lock semantics. Every mutation
//! reloads `board.jsonl` while holding both locks, validates the change,
//! appends its event(s), calls `sync_data()` and releases the locks on drop.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::events::{self, kinds, Envelope, PendingEvent};
use crate::project;
use crate::types::*;
use crate::validate::*;
use crate::{OBSERVED_VENDOR, USER_MEMBER};

const BOARD_LOG: &str = "board.jsonl";
const BOARD_LOCK: &str = "board.lock";
const BOARD_FORMAT_VERSION: u32 = 1;
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(5);
const LOCK_RETRY_TIMEOUT: Duration = Duration::from_secs(5);

/// Handle to one workspace's Team board directory.
///
/// Cheap to clone and safe to share across threads and processes. Clones share
/// an advisory projection cache revalidated from its last applied byte offset
/// under the exclusive lock, so concurrent handles still observe each other.
#[derive(Debug, Clone)]
pub struct Board {
    dir: PathBuf,
    cache: Arc<Mutex<BoardCache>>,
}

#[derive(Debug)]
struct BoardCache {
    state: BoardState,
    offset: u64,
    next_line_no: usize,
    initialized: bool,
    file_modified: Option<SystemTime>,
}

impl Default for BoardCache {
    fn default() -> Self {
        Self { state: BoardState::default(), offset: 0, next_line_no: 1, initialized: false, file_modified: None }
    }
}

impl Board {
    /// Open the board stored in `dir`, creating the directory if needed.
    ///
    /// No log file or event is written until the first mutation; an empty
    /// board projects to [`BoardState::default()`] (`last_seq == 0`).
    pub fn open(dir: impl Into<PathBuf>) -> Result<Board, TeamError> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| io_err(&format!("create board dir {}", dir.display()), &e))?;
        Ok(Board { dir, cache: Arc::new(Mutex::new(BoardCache::default())) })
    }

    /// Directory holding `board.jsonl` and `board.lock`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Discover the board for `cwd`:
    ///
    /// - if `TEA_TEAM_DIR` is set and non-empty, use that directory directly;
    /// - otherwise `<tea_home>/projects/<project_key(main_repo_root(cwd))>/team`,
    ///   where linked git worktrees resolve to their main repository root.
    ///
    /// Calls [`Board::open`] to create the directory. If creating the
    /// directory fails (e.g. read-only parent), the handle is still returned
    /// and the failure surfaces as [`TeamError::Io`] on later mutations.
    pub fn discover(cwd: &Path, tea_home: &Path) -> Board {
        let dir = project::board_dir(cwd, tea_home);
        Board::open(dir.clone()).unwrap_or_else(|_| Board { dir, cache: Arc::new(Mutex::new(BoardCache::default())) })
    }

    /// Deterministic project key for `workspace` (git-worktree aware). Same
    /// algorithm as `tea_workspace::sessions::project_key` after resolving the
    /// main repository root.
    pub fn project_key_for(workspace: &Path) -> String {
        project::project_key_for(workspace)
    }

    /// Replay the log and return the full board projection.
    ///
    /// Ignores an incomplete last line (torn write); a malformed complete line
    /// returns [`TeamError::Json`].
    pub fn snapshot(&self) -> Result<BoardState, TeamError> {
        self.read_state()
    }

    /// Return raw event envelope JSON values with `seq > since_seq`, in log
    /// order, at most `limit` events (`limit == 0` returns an empty vector).
    /// An incomplete last line is ignored.
    pub fn tail_events(&self, since_seq: u64, limit: usize) -> Result<Vec<Value>, TeamError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let path = self.log_path();
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io_err(&format!("read {}", path.display()), &e)),
        };
        let valid_len = complete_prefix_len(&bytes);
        let mut out = Vec::new();
        for (idx, line) in bytes[..valid_len].split(|&b| b == b'\n').enumerate() {
            if line.is_empty() {
                continue;
            }
            let line_no = idx + 1;
            let value: Value = serde_json::from_slice(line).map_err(|e| TeamError::Json(format!("board.jsonl line {line_no}: invalid JSON: {e}")))?;
            let seq = value
                .get("seq")
                .and_then(Value::as_u64)
                .ok_or_else(|| TeamError::Json(format!("board.jsonl line {line_no}: event is missing a numeric `seq`")))?;
            if seq > since_seq {
                out.push(value);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Join (or re-join) a member. Idempotent upsert:
    ///
    /// - new member: emits `member/joined`, status starts as `idle`;
    /// - existing member: updates name / session fields (and fills branch,
    ///   worktree when provided), upgrades an observed `attached = false`
    ///   member to `attached = true` when `join.attached` is true, never
    ///   resets `status` and never downgrades `attached`. Emits
    ///   `member/updated` only when something actually changed; an identical
    ///   re-join appends nothing.
    pub fn join_member(&self, join: &MemberJoin) -> Result<Member, TeamError> {
        let member_id = clean_member_id(&join.member_id)?;
        let name = normalize_name(&join.name, Some(&member_id))?;
        let vendor = normalize_vendor(&join.vendor);
        for (field, value) in [("session_key", &join.session_key), ("session_id", &join.session_id), ("branch", &join.branch), ("worktree", &join.worktree)] {
            if let Some(v) = value {
                validate_member_text(field, v)?;
            }
        }
        self.mutate(|b| {
            if let Some(existing) = b.state.members.get(&member_id).cloned() {
                let mut updated = existing.clone();
                let mut changed = false;
                if updated.name != name {
                    updated.name = name.clone();
                    changed = true;
                }
                if updated.session_key != join.session_key {
                    updated.session_key = join.session_key.clone();
                    changed = true;
                }
                if updated.session_id != join.session_id {
                    updated.session_id = join.session_id.clone();
                    changed = true;
                }
                if join.branch.is_some() && updated.branch != join.branch {
                    updated.branch = join.branch.clone();
                    changed = true;
                }
                if join.worktree.is_some() && updated.worktree != join.worktree {
                    updated.worktree = join.worktree.clone();
                    changed = true;
                }
                if !updated.attached && join.attached {
                    updated.attached = true;
                    if updated.vendor != vendor {
                        updated.vendor = vendor.clone();
                    }
                    changed = true;
                }
                if !changed {
                    return Ok(existing);
                }
                updated.last_activity_at = Some(b.ts.clone());
                let data = to_value(&updated, kinds::MEMBER_UPDATED)?;
                b.push(&member_id, kinds::MEMBER_UPDATED, data);
                return Ok(updated);
            }
            let seq = b.next_seq();
            let member = Member {
                member_id: member_id.clone(),
                vendor,
                name,
                attached: join.attached,
                status: MemberStatus::Idle,
                current_task: None,
                note: None,
                context_summary: None,
                branch: join.branch.clone(),
                worktree: join.worktree.clone(),
                session_key: join.session_key.clone(),
                session_id: join.session_id.clone(),
                last_activity_at: Some(b.ts.clone()),
                joined_seq: seq,
            };
            let data = to_value(&member, kinds::MEMBER_JOINED)?;
            b.push(&member_id, kinds::MEMBER_JOINED, data);
            Ok(member)
        })
    }

    /// Patch an existing member. Unknown member -> [`TeamError::NotFound`].
    /// `Some(None)` clears `current_task` / `note` / `context_summary` /
    /// `branch` / `worktree`; `None` keeps the current value.
    pub fn update_member(&self, member_id: &str, patch: &MemberPatch) -> Result<Member, TeamError> {
        let member_id = clean_member_id(member_id)?;
        let name = match &patch.name {
            Some(n) => Some(normalize_name(n, None)?),
            None => None,
        };
        let current_task = validate_double_text("current_task", &patch.current_task, MAX_MEMBER_FIELD_BYTES)?;
        let note = validate_double_text("note", &patch.note, MAX_MEMBER_FIELD_BYTES)?;
        let context_summary = validate_double_text("context_summary", &patch.context_summary, MAX_MEMBER_FIELD_BYTES)?;
        let branch = validate_double_text("branch", &patch.branch, MAX_MEMBER_FIELD_BYTES)?;
        let worktree = validate_double_text("worktree", &patch.worktree, MAX_MEMBER_FIELD_BYTES)?;
        self.mutate(|b| {
            let mut member = b.state.members.get(&member_id).cloned().ok_or_else(|| TeamError::NotFound(format!("member {member_id}")))?;
            if let Some(status) = patch.status {
                member.status = status;
            }
            if let Some(v) = current_task {
                member.current_task = v;
            }
            if let Some(v) = note {
                member.note = v;
            }
            if let Some(v) = context_summary {
                member.context_summary = v;
            }
            if let Some(v) = branch {
                member.branch = v;
            }
            if let Some(v) = worktree {
                member.worktree = v;
            }
            if let Some(n) = name {
                member.name = n;
            }
            member.last_activity_at = Some(b.ts.clone());
            let data = to_value(&member, kinds::MEMBER_UPDATED)?;
            b.push(&member_id, kinds::MEMBER_UPDATED, data);
            Ok(member)
        })
    }

    /// Mark a member as offline and emit `member/left`. Unknown member ->
    /// [`TeamError::NotFound`]. The member record is kept so history and
    /// cursors survive.
    pub fn leave_member(&self, member_id: &str, reason: &str) -> Result<(), TeamError> {
        let member_id = clean_member_id(member_id)?;
        if reason.len() > MAX_TEXT_BYTES {
            return Err(TeamError::Invalid(format!("reason exceeds {MAX_TEXT_BYTES} bytes ({} bytes)", reason.len())));
        }
        let reason = reason.to_string();
        self.mutate(|b| {
            if !b.state.members.contains_key(&member_id) {
                return Err(TeamError::NotFound(format!("member {member_id}")));
            }
            let data = json!({ "member_id": &member_id, "reason": &reason });
            b.push(&member_id, kinds::MEMBER_LEFT, data);
            Ok(())
        })
    }

    /// Create a task (`T-<n>`, `rev = 1`, status `todo`, priority `normal`
    /// unless overridden). Validates all fields before appending; every id in
    /// `deps` must refer to an existing task (duplicates are allowed) or
    /// [`TeamError::NotFound`] is returned.
    pub fn task_create(&self, actor: &str, new: &NewTask) -> Result<Task, TeamError> {
        let actor = clean_member_id(actor)?;
        let valid = validate_new_task(new)?;
        self.mutate(|b| {
            b.ensure_actor(&actor)?;
            validate_dependencies(&b.state.tasks, None, &valid.deps)?;
            let seq = b.next_seq();
            let n = b.state.task_counter.checked_add(1).ok_or_else(|| TeamError::Invalid("task id counter overflow".into()))?;
            let task = Task {
                id: format!("T-{n}"),
                title: valid.title.clone(),
                description: valid.description.clone(),
                status: TaskStatus::Todo,
                owner: None,
                deps: valid.deps.clone(),
                priority: valid.priority.clone(),
                tags: valid.tags.clone(),
                files: valid.files.clone(),
                result: None,
                created_by: actor.clone(),
                created_seq: seq,
                rev: 1,
                comments: Vec::new(),
            };
            let data = to_value(&task, kinds::TASK_CREATED)?;
            b.push(&actor, kinds::TASK_CREATED, data);
            Ok(task)
        })
    }

    /// Update a task with optimistic revision checking.
    ///
    /// `expected_rev` must equal the task's current `rev`, otherwise
    /// [`TeamError::RevConflict`] is returned with the up-to-date task and
    /// nothing is appended. On success the patch is validated and applied,
    /// `rev` is incremented by one and `task/updated` carries the full
    /// resulting task. Claim ownership with `owner: Some(Some(actor))`; clear
    /// it with `owner: Some(None)`. A non-blank `note` is appended as a
    /// [`Comment`] in the same update (its `seq` is the update event's seq).
    ///
    /// Transition rules (checked after the revision check, before anything is
    /// appended; violations return [`TeamError::Invalid`], except unknown
    /// dependencies which return [`TeamError::NotFound`]):
    ///
    /// - **Ownership**: a non-[`USER_MEMBER`] actor can claim only an unowned
    ///   task (or re-claim one they already own) and cannot assign ownership
    ///   to another member. Releasing the owner requires being the current
    ///   owner or [`USER_MEMBER`]. [`USER_MEMBER`] may assign or clear the
    ///   owner freely.
    /// - **Dependencies**: a replacement `deps` list must reference existing
    ///   tasks and cannot include the task itself (duplicates are allowed).
    /// - **Completion**: transitioning to [`TaskStatus::Done`] requires the
    ///   resulting task to have an owner (for every actor, including
    ///   [`USER_MEMBER`]), requires the actor to be that owner unless it is
    ///   [`USER_MEMBER`], and requires every dependency to already be
    ///   [`TaskStatus::Done`].
    /// - **Terminal lock**: once a task is [`TaskStatus::Done`] or
    ///   [`TaskStatus::Cancelled`], normal actors cannot update it (comments
    ///   via [`Board::task_comment`] still work). [`USER_MEMBER`] may edit
    ///   fields and reopen it by setting `status` to `todo` or `in_progress`;
    ///   other status changes out of a terminal state are rejected.
    pub fn task_update(&self, actor: &str, id: &str, expected_rev: u64, patch: &TaskPatch) -> Result<Task, TeamError> {
        let actor = clean_member_id(actor)?;
        let id = id.trim().to_string();
        if id.is_empty() {
            return Err(TeamError::Invalid("task id must not be empty".into()));
        }
        let valid = validate_task_patch(patch)?;
        self.mutate(|b| {
            let current = b.state.tasks.get(&id).cloned().ok_or_else(|| TeamError::NotFound(format!("task {id}")))?;
            if current.rev != expected_rev {
                return Err(TeamError::RevConflict { task_id: current.id.clone(), expected_rev, current_rev: current.rev, current: Box::new(current) });
            }
            b.ensure_actor(&actor)?;
            let new_status = patch.status.unwrap_or(current.status);
            check_task_update_rules(&b.state.tasks, &actor, &current, new_status, valid.owner.as_ref(), valid.deps.as_deref())?;
            let seq = b.next_seq();
            let mut task = current;
            if let Some(title) = &valid.title {
                task.title = title.clone();
            }
            if let Some(desc) = &valid.description {
                task.description = desc.clone();
            }
            if let Some(status) = patch.status {
                task.status = status;
            }
            if let Some(owner) = &valid.owner {
                task.owner = owner.clone();
            }
            if let Some(deps) = &valid.deps {
                task.deps = deps.clone();
            }
            if let Some(priority) = &valid.priority {
                task.priority = priority.clone();
            }
            if let Some(tags) = &valid.tags {
                task.tags = tags.clone();
            }
            if let Some(files) = &valid.files {
                task.files = files.clone();
            }
            if let Some(result) = &valid.result {
                task.result = result.clone();
            }
            task.rev += 1;
            if let Some(note) = &valid.note {
                task.comments.push(Comment { actor: actor.clone(), text: note.clone(), ts: b.ts.clone(), seq });
            }
            let data = to_value(&task, kinds::TASK_UPDATED)?;
            b.push(&actor, kinds::TASK_UPDATED, data);
            Ok(task)
        })
    }

    /// Append a comment to a task. Does not bump `rev` (comments are additive
    /// and do not invalidate concurrent field updates). The comment's `seq` is
    /// the `task/comment` event's seq. Unknown task -> [`TeamError::NotFound`];
    /// blank or > 8 KiB text -> [`TeamError::Invalid`].
    pub fn task_comment(&self, actor: &str, id: &str, text: &str) -> Result<Task, TeamError> {
        let actor = clean_member_id(actor)?;
        let id = id.trim().to_string();
        if id.is_empty() {
            return Err(TeamError::Invalid("task id must not be empty".into()));
        }
        validate_text("comment", text)?;
        let text = text.to_string();
        self.mutate(|b| {
            let mut task = b.state.tasks.get(&id).cloned().ok_or_else(|| TeamError::NotFound(format!("task {id}")))?;
            b.ensure_actor(&actor)?;
            let seq = b.next_seq();
            task.comments.push(Comment { actor: actor.clone(), text: text.clone(), ts: b.ts.clone(), seq });
            let data = to_value(&task, kinds::TASK_COMMENT)?;
            b.push(&actor, kinds::TASK_COMMENT, data);
            Ok(task)
        })
    }

    /// Send a message. `to = None` (or a blank string) broadcasts to everyone;
    /// `kind` defaults to `"note"` when empty and must be one of
    /// [`MESSAGE_KINDS`]. Blank or > 8 KiB text is rejected. An unknown `from`
    /// is auto-joined as an observed member first.
    pub fn message_send(&self, from: &str, to: Option<&str>, text: &str, kind: &str, refs: &[String]) -> Result<BoardMessage, TeamError> {
        let from = clean_member_id(from)?;
        let to = match to {
            Some(t) if !t.trim().is_empty() => Some(clean_member_id(t)?),
            _ => None,
        };
        validate_text("message", text)?;
        let kind = normalize_message_kind(kind)?;
        let text = text.to_string();
        let refs = refs.to_vec();
        self.mutate(|b| {
            b.ensure_actor(&from)?;
            let seq = b.next_seq();
            let n = b.state.message_counter.checked_add(1).ok_or_else(|| TeamError::Invalid("message id counter overflow".into()))?;
            let message = BoardMessage {
                id: format!("M-{n}"),
                from: from.clone(),
                to: to.clone(),
                text: text.clone(),
                kind: kind.clone(),
                refs: refs.clone(),
                ts: b.ts.clone(),
                seq,
            };
            let data = to_value(&message, kinds::MESSAGE_SENT)?;
            b.push(&from, kinds::MESSAGE_SENT, data);
            Ok(message)
        })
    }

    /// Messages addressed to `member_id` (direct or broadcast), excluding its
    /// own messages, with `seq` greater than the read cursor (or `since` when
    /// provided), sorted by `seq`.
    pub fn inbox(&self, member_id: &str, since: Option<u64>) -> Result<Vec<BoardMessage>, TeamError> {
        let member_id = clean_member_id(member_id)?;
        let state = self.read_state()?;
        let cursor = since.unwrap_or_else(|| state.read_cursors.get(&member_id).copied().unwrap_or(0));
        let member = member_id.as_str();
        Ok(state.messages.into_iter().filter(|m| m.from != member && (m.to.is_none() || m.to.as_deref() == Some(member)) && m.seq > cursor).collect())
    }

    /// Advance (never rewind) `member_id`'s read cursor to `last_seq`, clamped
    /// to the board's current `last_seq`. No-op (no event) when the cursor
    /// would not advance.
    pub fn mark_read(&self, member_id: &str, last_seq: u64) -> Result<(), TeamError> {
        let member_id = clean_member_id(member_id)?;
        self.mutate(|b| {
            let effective = last_seq.min(b.state.last_seq);
            let current = b.state.read_cursors.get(&member_id).copied().unwrap_or(0);
            if effective <= current {
                return Ok(());
            }
            let data = json!({ "member_id": &member_id, "last_seq": effective });
            b.push(&member_id, kinds::MESSAGE_READ, data);
            Ok(())
        })
    }

    /// Whether `member_id` is a known member (including observed and offline
    /// members). [`USER_MEMBER`] is only a member if it was explicitly joined.
    pub fn is_member(&self, member_id: &str) -> Result<bool, TeamError> {
        let member_id = clean_member_id(member_id)?;
        Ok(self.read_state()?.members.contains_key(&member_id))
    }

    // --- internals ---------------------------------------------------------

    fn log_path(&self) -> PathBuf {
        self.dir.join(BOARD_LOG)
    }

    /// Projection read (no lock): ignores an incomplete last line and reuses
    /// the validated cache offset across calls.
    fn read_state(&self) -> Result<BoardState, TeamError> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_cache(&mut cache, false)?;
        Ok(cache.state.clone())
    }

    fn reload_cache(&self, cache: &mut BoardCache, repair: bool) -> Result<(), TeamError> {
        let path = self.log_path();
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *cache = BoardCache { initialized: true, ..Default::default() };
                return Ok(());
            }
            Err(e) => return Err(io_err(&format!("read {}", path.display()), &e)),
        };
        let valid_len = complete_prefix_len(&bytes);
        let state = events::replay(&bytes[..valid_len])?;
        if repair && valid_len < bytes.len() {
            truncate_board_log(&path, valid_len as u64)?;
        }
        let line_count = bytes[..valid_len].iter().filter(|&&b| b == b'\n').count();
        let file_modified = fs::metadata(&path).ok().and_then(|m| m.modified().ok());
        *cache = BoardCache { state, offset: valid_len as u64, next_line_no: line_count + 1, initialized: true, file_modified };
        Ok(())
    }

    fn apply_new_bytes(&self, cache: &mut BoardCache, bytes: &[u8]) -> Result<usize, TeamError> {
        let valid_len = complete_prefix_len(bytes);
        let mut pos = 0usize;
        while pos < valid_len {
            let end = bytes[pos..valid_len]
                .iter()
                .position(|&b| b == b'\n')
                .map(|rel| pos + rel)
                .ok_or_else(|| TeamError::Json("missing newline inside complete prefix".into()))?;
            let line = &bytes[pos..end];
            if !line.iter().all(|b| b.is_ascii_whitespace()) {
                let env: Envelope = serde_json::from_slice(line)
                    .map_err(|e| TeamError::Json(format!("board.jsonl line {}: invalid event envelope: {e}", cache.next_line_no)))?;
                events::apply(&mut cache.state, env, cache.next_line_no)?;
            }
            cache.offset = cache.offset.saturating_add((end + 1 - pos) as u64);
            cache.next_line_no += 1;
            pos = end + 1;
        }
        Ok(valid_len)
    }

    fn refresh_cache(&self, cache: &mut BoardCache, repair: bool) -> Result<(), TeamError> {
        let path = self.log_path();
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !cache.initialized || cache.offset != 0 {
                    return self.reload_cache(cache, false);
                }
                cache.file_modified = None;
                return Ok(());
            }
            Err(e) => return Err(io_err(&format!("stat {}", path.display()), &e)),
        };
        let len = meta.len();
        let modified = meta.modified().ok();
        if !cache.initialized
            || len < cache.offset
            || (len == cache.offset && cache.file_modified != modified && (cache.offset > 0 || cache.file_modified.is_some()))
        {
            return self.reload_cache(cache, repair);
        }
        if len == cache.offset {
            cache.file_modified = modified;
            return Ok(());
        }
        let mut file = File::open(&path).map_err(|e| io_err(&format!("open {} for incremental read", path.display()), &e))?;
        file.seek(SeekFrom::Start(cache.offset)).map_err(|e| io_err(&format!("seek {} for incremental read", path.display()), &e))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail).map_err(|e| io_err(&format!("read tail {}", path.display()), &e))?;
        match self.apply_new_bytes(cache, &tail) {
            Ok(valid_len) => {
                if repair && valid_len < tail.len() {
                    truncate_board_log(&path, cache.offset)?;
                }
                cache.file_modified = fs::metadata(&path).ok().and_then(|m| m.modified().ok());
                Ok(())
            }
            Err(_) => {
                *cache = BoardCache::default();
                self.reload_cache(cache, repair)
            }
        }
    }

    /// Run one locked read-modify-append transaction. The closure sees the
    /// current projection (immutable) and a [`Batch`] to queue events; queued
    /// events get consecutive sequence numbers starting at `state.last_seq + 1`
    /// and are written with a single `write_all` + `sync_data`.
    fn mutate<T>(&self, f: impl FnOnce(&mut Batch<'_>) -> Result<T, TeamError>) -> Result<T, TeamError> {
        let _lock = acquire_lock(&self.dir)?;
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_cache(&mut cache, true)?;
        let (pending, out) = {
            let mut batch = Batch::new(&cache.state, now_rfc3339());
            let out = f(&mut batch)?;
            (batch.finish(), out)
        };
        if pending.is_empty() {
            return Ok(out);
        }
        let base_seq = cache.state.last_seq;
        let (envelopes, written_bytes) = self.append_events(base_seq, &pending)?;
        let env_count = envelopes.len();
        let first_line_no = cache.next_line_no;
        cache.offset = cache.offset.saturating_add(written_bytes as u64);
        let mut apply_failed = false;
        for (i, env) in envelopes.into_iter().enumerate() {
            if events::apply(&mut cache.state, env, first_line_no + i).is_err() {
                apply_failed = true;
                break;
            }
        }
        cache.next_line_no = first_line_no.saturating_add(env_count);
        cache.file_modified = fs::metadata(self.log_path()).ok().and_then(|m| m.modified().ok());
        if apply_failed {
            *cache = BoardCache::default();
        }
        Ok(out)
    }

    fn append_events(&self, base_seq: u64, pending: &[PendingEvent]) -> Result<(Vec<Envelope>, usize), TeamError> {
        let mut buf = String::new();
        let mut envelopes = Vec::with_capacity(pending.len());
        for (i, ev) in pending.iter().enumerate() {
            let envelope =
                Envelope { seq: base_seq + 1 + i as u64, ts: ev.ts.clone(), actor: ev.actor.clone(), kind: ev.kind.to_string(), data: ev.data.clone() };
            let line = serde_json::to_string(&envelope).map_err(|e| TeamError::Json(format!("serialize event: {e}")))?;
            buf.push_str(&line);
            buf.push('\n');
            envelopes.push(envelope);
        }
        let written = buf.len();
        let path = self.log_path();
        let mut file = OpenOptions::new().create(true).append(true).open(&path).map_err(|e| io_err(&format!("open {} for append", path.display()), &e))?;
        file.write_all(buf.as_bytes()).map_err(|e| io_err(&format!("append {}", path.display()), &e))?;
        file.sync_data().map_err(|e| io_err(&format!("sync {}", path.display()), &e))?;
        Ok((envelopes, written))
    }
}

/// Events queued by one mutation. Sequence numbers are previewed from
/// `state.last_seq + events.len() + 1` so payloads that embed their own seq
/// (`Member::joined_seq`, `Task::created_seq`, `Comment::seq`,
/// `BoardMessage::seq`) match the envelopes written by `append_events`.
struct Batch<'a> {
    state: &'a BoardState,
    ts: String,
    events: Vec<PendingEvent>,
    synthetic_created: bool,
}

impl<'a> Batch<'a> {
    fn new(state: &'a BoardState, ts: String) -> Self {
        let mut batch = Batch { state, ts, events: Vec::new(), synthetic_created: false };
        if state.last_seq == 0 {
            // First mutation on an empty log records `team/created` as seq 1.
            batch.synthetic_created = true;
            batch.push(USER_MEMBER, kinds::TEAM_CREATED, json!({ "version": BOARD_FORMAT_VERSION }));
        }
        batch
    }

    fn next_seq(&self) -> u64 {
        self.state.last_seq + self.events.len() as u64 + 1
    }

    fn push(&mut self, actor: &str, kind: &'static str, data: Value) {
        self.events.push(PendingEvent { actor: actor.to_string(), kind, ts: self.ts.clone(), data });
    }

    /// Drop the synthetic `team/created` marker when the mutation turned out
    /// to be a no-op (nothing else was queued).
    fn finish(mut self) -> Vec<PendingEvent> {
        if self.synthetic_created && self.events.len() == 1 {
            self.events.clear();
        }
        self.events
    }

    /// Actor normalization: auto-join an unknown non-[`USER_MEMBER`] actor as
    /// an observed (`attached = false`) member before its event.
    fn ensure_actor(&mut self, actor: &str) -> Result<(), TeamError> {
        if actor == USER_MEMBER || self.state.members.contains_key(actor) {
            return Ok(());
        }
        let seq = self.next_seq();
        let member = Member {
            member_id: actor.to_string(),
            vendor: OBSERVED_VENDOR.to_string(),
            name: actor.to_string(),
            attached: false,
            status: MemberStatus::Idle,
            current_task: None,
            note: None,
            context_summary: None,
            branch: None,
            worktree: None,
            session_key: None,
            session_id: None,
            last_activity_at: Some(self.ts.clone()),
            joined_seq: seq,
        };
        let data = to_value(&member, kinds::MEMBER_JOINED)?;
        self.push(actor, kinds::MEMBER_JOINED, data);
        Ok(())
    }
}

/// Length of the prefix of `bytes` ending at the last `\n` (0 when there is
/// no newline). Anything after it is an incomplete / torn final line.
fn complete_prefix_len(bytes: &[u8]) -> usize {
    bytes.iter().rposition(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0)
}

fn truncate_board_log(path: &Path, len: u64) -> Result<(), TeamError> {
    let file = OpenOptions::new().write(true).open(path).map_err(|e| io_err(&format!("open {} to repair torn tail", path.display()), &e))?;
    file.set_len(len).map_err(|e| io_err(&format!("truncate torn tail of {}", path.display()), &e))?;
    file.sync_data().map_err(|e| io_err(&format!("sync repaired {}", path.display()), &e))?;
    Ok(())
}

fn now_rfc3339() -> String {
    OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

fn io_err(context: &str, err: &std::io::Error) -> TeamError {
    TeamError::Io(format!("{context}: {err}"))
}

fn to_value<T: serde::Serialize>(value: &T, what: &str) -> Result<Value, TeamError> {
    serde_json::to_value(value).map_err(|e| TeamError::Json(format!("serialize {what}: {e}")))
}

// ---------------------------------------------------------------------------
// Locking: process-global in-process permit + fs2 exclusive file lock
// ---------------------------------------------------------------------------

struct ProcessLockTable {
    claimed: Mutex<HashSet<PathBuf>>,
    cv: Condvar,
}

static PROCESS_LOCKS: OnceLock<ProcessLockTable> = OnceLock::new();

fn process_locks() -> &'static ProcessLockTable {
    PROCESS_LOCKS.get_or_init(|| ProcessLockTable { claimed: Mutex::new(HashSet::new()), cv: Condvar::new() })
}

/// Block until this process holds the permit for `key`.
fn claim_in_process(key: &Path) {
    let table = process_locks();
    let mut claimed = table.claimed.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if claimed.insert(key.to_path_buf()) {
            return;
        }
        claimed = table.cv.wait(claimed).unwrap_or_else(|e| e.into_inner());
    }
}

fn release_in_process(key: &Path) {
    let table = process_locks();
    let mut claimed = table.claimed.lock().unwrap_or_else(|e| e.into_inner());
    claimed.remove(key);
    table.cv.notify_one();
}

/// Holds both locks for one mutation; released in reverse order on drop (also
/// on unwind). The lock file itself is kept on disk.
struct BoardLock {
    file: File,
    key: PathBuf,
}

impl Drop for BoardLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
        release_in_process(&self.key);
    }
}

fn acquire_lock(dir: &Path) -> Result<BoardLock, TeamError> {
    fs::create_dir_all(dir).map_err(|e| io_err(&format!("create board dir {}", dir.display()), &e))?;
    let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    claim_in_process(&key);
    // Every error path below must release the in-process permit.
    let lock_path = dir.join(BOARD_LOCK);
    let file = match OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            release_in_process(&key);
            return Err(io_err(&format!("open lock file {}", lock_path.display()), &e));
        }
    };
    if let Err(e) = lock_file_with_retry(&file) {
        release_in_process(&key);
        return Err(io_err(&format!("lock {}", lock_path.display()), &e));
    }
    Ok(BoardLock { file, key })
}

/// `fs2::FileExt::lock_exclusive` with a brief retry loop for transient lock
/// errors (notably `ERROR_LOCK_VIOLATION` on Windows).
fn lock_file_with_retry(file: &File) -> std::io::Result<()> {
    let contended = fs2::lock_contended_error().raw_os_error();
    let deadline = Instant::now() + LOCK_RETRY_TIMEOUT;
    loop {
        match fs2::FileExt::lock_exclusive(file) {
            Ok(()) => return Ok(()),
            Err(e) if is_lock_contention(&e, contended) && Instant::now() < deadline => {
                std::thread::sleep(LOCK_POLL_INTERVAL);
            }
            Err(e) => return Err(e),
        }
    }
}

fn is_lock_contention(e: &std::io::Error, contended: Option<i32>) -> bool {
    if e.kind() == std::io::ErrorKind::WouldBlock {
        return true;
    }
    match (e.raw_os_error(), contended) {
        (Some(code), Some(c)) if code == c => true,
        // ERROR_LOCK_VIOLATION (Windows), EAGAIN/EWOULDBLOCK (Unix).
        (Some(code), _) => code == 33 || code == 11 || code == 35,
        _ => false,
    }
}

#[cfg(test)]
mod incremental_cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let dir = std::env::temp_dir().join(format!("tea_board_cache_{name}_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn join(member_id: &str) -> MemberJoin {
        MemberJoin {
            member_id: member_id.into(),
            vendor: "tea".into(),
            name: member_id.into(),
            attached: true,
            session_key: None,
            session_id: None,
            cwd: None,
            branch: None,
            worktree: None,
        }
    }

    #[test]
    fn cached_boards_stay_consistent_across_handles_external_writes_and_torn_tail() {
        let dir = temp_dir("coherent");
        let a = Board::open(&dir).unwrap();
        let b = Board::open(&dir).unwrap();
        a.join_member(&join("m1")).unwrap();
        b.join_member(&join("m2")).unwrap();
        assert!(a.is_member("m2").unwrap());
        assert_eq!(a.read_state().unwrap(), Board::open(&dir).unwrap().read_state().unwrap());

        let last_seq = a.read_state().unwrap().last_seq;
        let env = serde_json::json!({"seq": last_seq + 1, "ts": "2026-12-31T00:00:00Z", "actor": "m2", "kind": "message/read", "data": {"member_id":"m2","last_seq":0}});
        use std::io::Write as _;
        let mut f = OpenOptions::new().append(true).open(dir.join(BOARD_LOG)).unwrap();
        writeln!(f, "{}", serde_json::to_string(&env).unwrap()).unwrap();
        f.write_all(b"{\"seq\":999").unwrap();
        drop(f);
        a.join_member(&join("m3")).unwrap();
        assert!(a.is_member("m3").unwrap());
        assert_eq!(a.read_state().unwrap(), Board::open(&dir).unwrap().read_state().unwrap());
        assert!(a.read_state().unwrap().last_seq < 100);
        let _ = fs::remove_dir_all(&dir);
    }
}
