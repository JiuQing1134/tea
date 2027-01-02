//! The [`Bus`] handle: append-only JSONL storage, cross-process locking,
//! projection and the public read/write API.
//!
//! Locking order: a process-global in-process permit per canonical bus
//! directory, then the exclusive `fs2` OS lock on `bus.lock`. The OS lock
//! covers other processes (and is released automatically if a process
//! crashes); the in-process permit makes same-process threads safe regardless
//! of platform-specific same-process file-lock semantics. Every mutation
//! reloads `bus.jsonl` while holding both locks, validates the change,
//! appends its event(s), calls `sync_data()` and releases the locks on drop.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::events::{self, kinds, Envelope, PendingEvent, Projection, TranscriptBatch, SYSTEM_ACTOR};
use crate::project;
use crate::types::*;
use crate::validate::*;

const BUS_LOG: &str = "bus.jsonl";
const BUS_LOCK: &str = "bus.lock";
const BUS_FORMAT_VERSION: u32 = 1;
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(5);
const LOCK_RETRY_TIMEOUT: Duration = Duration::from_secs(5);

/// Handle to one workspace's interop bus directory.
///
/// Cheap to clone and safe to share across threads and processes. Clones share
/// an advisory projection cache that is revalidated under the exclusive lock
/// from its last applied byte offset; concurrent handles still observe each other.
#[derive(Debug, Clone)]
pub struct Bus {
    dir: PathBuf,
    cache: Arc<Mutex<ProjectionCache>>,
}

#[derive(Debug)]
struct ProjectionCache {
    proj: Projection,
    offset: u64,
    next_line_no: usize,
    initialized: bool,
    file_modified: Option<SystemTime>,
}

impl Default for ProjectionCache {
    fn default() -> Self {
        Self { proj: Projection::default(), offset: 0, next_line_no: 1, initialized: false, file_modified: None }
    }
}

impl Bus {
    /// Open the bus stored in `dir`, creating the directory if needed.
    ///
    /// No log file or event is written until the first mutation; an empty bus
    /// projects to [`BusState::default()`] (`next_transcript_seq == 1`).
    pub fn open(dir: impl Into<PathBuf>) -> Result<Bus, BusError> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| io_err(&format!("create bus dir {}", dir.display()), &e))?;
        Ok(Bus { dir, cache: Arc::new(Mutex::new(ProjectionCache::default())) })
    }

    /// Directory holding `bus.jsonl` and `bus.lock`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Discover the bus for `cwd`:
    ///
    /// - if `TEA_BUS_DIR` is set and non-empty, use that directory directly;
    /// - otherwise `<tea_home>/projects/<project_key(cwd)>/bus`, where the
    ///   project key is [`tea_team::project_key_for`] (git-worktree aware,
    ///   the same key used by session logs and Team boards).
    ///
    /// Calls [`Bus::open`] to create the directory. If creating the directory
    /// fails (e.g. read-only parent), the handle is still returned and the
    /// failure surfaces as [`BusError::Io`] on later mutations.
    pub fn discover(cwd: &Path, tea_home: &Path) -> Bus {
        let dir = project::bus_dir(cwd, tea_home);
        Bus::open(dir.clone()).unwrap_or_else(|_| Bus { dir, cache: Arc::new(Mutex::new(ProjectionCache::default())) })
    }

    /// Discover the bus for `cwd` using the default Tea home directory
    /// ([`tea_config::default_config_dir`]: `TEA_CONFIG_DIR` override >
    /// `$TEA_HOME/.tea` > `~/.tea`). Equivalent to
    /// `Bus::discover(cwd, &tea_config::default_config_dir())`.
    pub fn for_workspace(cwd: &Path) -> Bus {
        Bus::discover(cwd, &tea_config::default_config_dir())
    }

    /// Deterministic project key for `workspace` (git-worktree aware); same
    /// value as [`tea_team::project_key_for`].
    pub fn project_key_for(workspace: &Path) -> String {
        tea_team::project_key_for(workspace)
    }

    /// Replay the log and return the full public bus projection.
    ///
    /// Ignores an incomplete last line (torn write); a malformed complete line
    /// returns [`BusError::Json`].
    pub fn snapshot(&self) -> Result<BusState, BusError> {
        Ok(self.read_projection()?.state)
    }

    /// Return raw event envelope JSON values with `seq > since_seq`, in log
    /// order, at most `limit` events (`limit == 0` returns an empty vector).
    /// An incomplete last line is ignored.
    pub fn tail_events(&self, since_seq: u64, limit: usize) -> Result<Vec<Value>, BusError> {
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
            let value: Value = serde_json::from_slice(line).map_err(|e| BusError::Json(format!("bus.jsonl line {line_no}: invalid JSON: {e}")))?;
            let seq = value
                .get("seq")
                .and_then(Value::as_u64)
                .ok_or_else(|| BusError::Json(format!("bus.jsonl line {line_no}: event is missing a numeric `seq`")))?;
            if seq > since_seq {
                out.push(value);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    // --- peer state --------------------------------------------------------

    /// Publish (upsert) a peer's full state snapshot and emit `peer/state`.
    ///
    /// The bus fills/normalizes the record before storing it:
    /// - `peer` is trimmed and must be a valid peer id;
    /// - a blank `name` falls back to the peer id, a blank `provider` to
    ///   `"unknown"`;
    /// - zero timestamps (`updated_ms`, `operation.since_ms`, task
    ///   `updated_ms`) become the bus clock, and `last_seen_ms` is always set
    ///   to the bus clock;
    /// - `online` is derived from `status` (any status other than
    ///   [`PeerStatus::Offline`] is online);
    /// - `current_task`, `operation`, progress and task strings are capped as
    ///   documented on the types; more than [`MAX_TASKS_PER_STATE`] tasks is
    ///   rejected.
    ///
    /// Every successful call appends one `peer/state` event.
    pub fn publish_state(&self, state: &PeerState) -> Result<PeerState, BusError> {
        self.mutate(|b| {
            let published = normalize_peer_state(state, b.now_ms())?;
            let data = to_value(&published, kinds::PEER_STATE)?;
            b.push(&published.peer, kinds::PEER_STATE, data);
            Ok(published)
        })
    }

    /// Refresh a known peer's liveness (`last_seen_ms`) without changing its
    /// status or `updated_ms`.
    ///
    /// `now_ms` is the caller's Unix epoch milliseconds (`0` means the bus
    /// clock); `last_seen_ms` never moves backwards. A peer that had been
    /// marked offline is revived: `online` becomes `true` and status
    /// `offline` returns to `idle` (with `updated_ms = last_seen_ms`). A
    /// heartbeat that changes nothing appends no event. Unknown peer ->
    /// [`BusError::NotFound`].
    pub fn heartbeat(&self, peer: &str, now_ms: u64) -> Result<PeerState, BusError> {
        let peer = clean_peer_id(peer)?;
        self.mutate(|b| {
            let existing = b.state().peers.get(&peer).cloned().ok_or_else(|| BusError::NotFound(format!("peer {peer}")))?;
            let ts = if now_ms == 0 { b.now_ms() } else { now_ms };
            let mut updated = existing.clone();
            updated.last_seen_ms = existing.last_seen_ms.max(ts);
            if !updated.online {
                updated.online = true;
                if updated.status == PeerStatus::Offline {
                    updated.status = PeerStatus::Idle;
                    updated.updated_ms = ts;
                }
            }
            if updated == existing {
                return Ok(existing);
            }
            let data = to_value(&updated, kinds::PEER_STATE)?;
            b.push(&peer, kinds::PEER_STATE, data);
            Ok(updated)
        })
    }

    /// Expire peers whose lease has lapsed at `now_ms` and emit one
    /// `peer/state` event per expired peer.
    ///
    /// Every peer that is `online` but not live at `now_ms` with duration
    /// `ttl_ms` (see [`PeerState::is_live`]) is marked
    /// `status = offline, online = false`; its other fields (including
    /// `last_seen_ms`) are preserved and `updated_ms` becomes `now_ms`. The
    /// expired peer ids are returned sorted by peer id. Already-offline or
    /// still-live peers are untouched, so calling this again with the same
    /// arguments is a no-op returning an empty vector.
    pub fn expire_stale(&self, now_ms: u64, ttl_ms: u64) -> Result<Vec<String>, BusError> {
        self.expire_stale_except(now_ms, ttl_ms, |_| false)
    }

    /// Like [`Bus::expire_stale`], but never expires peers for which `keep`
    /// returns `true` (e.g. peers whose lifecycle is owned by another writer,
    /// such as the Tea kernel publishing `provider == "tea"` itself).
    pub fn expire_stale_except(&self, now_ms: u64, ttl_ms: u64, keep: impl Fn(&PeerState) -> bool) -> Result<Vec<String>, BusError> {
        self.mutate(|b| {
            let expired: Vec<(String, PeerState)> = b
                .state()
                .peers
                .iter()
                .filter(|(_, p)| p.online && !p.is_live(now_ms, ttl_ms) && !keep(p))
                .map(|(id, p)| {
                    let mut updated = p.clone();
                    updated.status = PeerStatus::Offline;
                    updated.online = false;
                    updated.updated_ms = now_ms;
                    (id.clone(), updated)
                })
                .collect();
            let ids: Vec<String> = expired.iter().map(|(id, _)| id.clone()).collect();
            for (id, updated) in &expired {
                let data = to_value(updated, kinds::PEER_STATE)?;
                b.push(id, kinds::PEER_STATE, data);
            }
            Ok(ids)
        })
    }

    /// Mark a peer offline and emit `peer/state` with
    /// `status = offline, online = false`. The record is kept so history and
    /// last-seen time survive. Removing an already-offline peer is a no-op
    /// (no event). Unknown peer -> [`BusError::NotFound`].
    pub fn remove_peer(&self, peer: &str) -> Result<PeerState, BusError> {
        let peer = clean_peer_id(peer)?;
        self.mutate(|b| {
            let existing = b.state().peers.get(&peer).cloned().ok_or_else(|| BusError::NotFound(format!("peer {peer}")))?;
            if existing.status == PeerStatus::Offline && !existing.online {
                return Ok(existing);
            }
            let mut updated = existing;
            updated.status = PeerStatus::Offline;
            updated.online = false;
            updated.updated_ms = b.now_ms();
            let data = to_value(&updated, kinds::PEER_STATE)?;
            b.push(&peer, kinds::PEER_STATE, data);
            Ok(updated)
        })
    }

    /// All known peers (including offline ones), sorted by peer id. Best
    /// effort: I/O or corrupt-log errors yield an empty vector; use
    /// [`Bus::snapshot`] for explicit error reporting.
    pub fn peers(&self) -> Vec<PeerState> {
        self.snapshot().map(|s| s.peers.into_values().collect()).unwrap_or_default()
    }

    /// The current state of one peer (`None` when unknown). Best effort like
    /// [`Bus::peers`].
    pub fn peer(&self, id: &str) -> Option<PeerState> {
        self.snapshot().ok().and_then(|mut s| s.peers.remove(id.trim()))
    }

    // --- transcripts -------------------------------------------------------

    /// Append one or more transcript entries for `peer` in a single atomic
    /// `peer/transcript` event and return them with assigned sequence numbers.
    ///
    /// - `seq` is a single global sequence shared by all peers, starting at 1
    ///   (`BusState::next_transcript_seq` is the next value to assign); any
    ///   `seq` supplied in the input entries is ignored;
    /// - `peer` on every stored entry is set to the `peer` argument;
    /// - zero `ts_ms` values become the bus clock;
    /// - `text` longer than [`MAX_TRANSCRIPT_TEXT_BYTES`] is truncated on a
    ///   char boundary and ends with `…`; `tool` is trimmed, blank becomes
    ///   `None` and long names are truncated to [`MAX_TOOL_NAME_CHARS`].
    ///
    /// An empty `entries` slice is a no-op returning an empty vector (no
    /// event is appended).
    pub fn append_transcript(&self, peer: &str, entries: &[TranscriptEntry]) -> Result<Vec<TranscriptEntry>, BusError> {
        let peer = clean_peer_id(peer)?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        self.mutate(|b| {
            let now = b.now_ms();
            let mut next = b.state().next_transcript_seq;
            let mut out = Vec::with_capacity(entries.len());
            for entry in entries {
                let seq = next;
                next = next.checked_add(1).ok_or_else(|| BusError::Invalid("transcript sequence overflow".into()))?;
                out.push(normalize_transcript_entry(&peer, entry, seq, now));
            }
            let data = to_value(&TranscriptBatch { peer: peer.clone(), entries: out.clone() }, kinds::PEER_TRANSCRIPT)?;
            b.push(&peer, kinds::PEER_TRANSCRIPT, data);
            Ok(out)
        })
    }

    /// Publish transcript entries and/or the latest peer state in ONE locked
    /// read-modify-append transaction (one `write_all` + one `sync_data`).
    pub fn observe_peer(&self, peer: &str, entries: &[TranscriptEntry], state: Option<&PeerState>) -> Result<(), BusError> {
        if entries.is_empty() && state.is_none() {
            return Ok(());
        }
        let clean_peer = if entries.is_empty() { peer.to_string() } else { clean_peer_id(peer)? };
        self.mutate(|b| {
            if !entries.is_empty() {
                let now = b.now_ms();
                let mut next = b.state().next_transcript_seq;
                let mut out = Vec::with_capacity(entries.len());
                for entry in entries {
                    let seq = next;
                    next = next.checked_add(1).ok_or_else(|| BusError::Invalid("transcript sequence overflow".into()))?;
                    out.push(normalize_transcript_entry(&clean_peer, entry, seq, now));
                }
                let data = to_value(&TranscriptBatch { peer: clean_peer.clone(), entries: out }, kinds::PEER_TRANSCRIPT)?;
                b.push(&clean_peer, kinds::PEER_TRANSCRIPT, data);
            }
            if let Some(state) = state {
                let published = normalize_peer_state(state, b.now_ms())?;
                let data = to_value(&published, kinds::PEER_STATE)?;
                b.push(&published.peer, kinds::PEER_STATE, data);
            }
            Ok(())
        })
    }

    /// Read transcript entries with `seq > since_seq` in ascending sequence
    /// order, at most `limit` entries (`limit == 0` returns empty).
    ///
    /// `peer` selects one peer's transcript; `peer == "*"` merges every
    /// peer's transcript in global sequence order. Best effort: I/O or
    /// corrupt-log errors (or an invalid peer id) yield an empty vector.
    pub fn transcript(&self, peer: &str, since_seq: u64, limit: usize) -> Vec<TranscriptEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let Ok(proj) = self.read_projection() else { return Vec::new() };
        let key = peer.trim();
        if key == BROADCAST {
            let mut all: Vec<TranscriptEntry> = proj.transcripts.values().flatten().filter(|e| e.seq > since_seq).cloned().collect();
            all.sort_by_key(|e| e.seq);
            all.truncate(limit);
            return all;
        }
        let Ok(peer) = clean_peer_id(key) else { return Vec::new() };
        proj.transcripts.get(&peer).map(|list| list.iter().filter(|e| e.seq > since_seq).take(limit).cloned().collect()).unwrap_or_default()
    }

    // --- messages ----------------------------------------------------------

    /// Send a message and emit `peer/message`.
    ///
    /// The bus assigns the next id `M-<n>` (any input `id` is ignored), fills
    /// a zero `ts_ms` from the bus clock, normalizes a blank `kind` to
    /// [`DEFAULT_MESSAGE_KIND`] (`"note"`), and normalizes a blank or `*`
    /// recipient `to` to [`BROADCAST`] (`"*"`). `from` must be a valid peer
    /// id; `to` (when not broadcast) must be a valid peer id; `text` must be
    /// non-blank and at most [`MAX_MESSAGE_BYTES`] bytes.
    pub fn send(&self, message: BusMessage) -> Result<BusMessage, BusError> {
        let from = clean_peer_id(&message.from)?;
        let to = normalize_recipient(&message.to)?;
        validate_message_text(&message.text)?;
        let kind = normalize_message_kind(&message.kind)?;
        self.mutate(|b| {
            let n = b.message_counter().checked_add(1).ok_or_else(|| BusError::Invalid("message id counter overflow".into()))?;
            let ts_ms = if message.ts_ms == 0 { b.now_ms() } else { message.ts_ms };
            let sent = BusMessage { id: format!("M-{n}"), from: from.clone(), to: to.clone(), text: message.text.clone(), ts_ms, kind: kind.clone() };
            let data = to_value(&sent, kinds::PEER_MESSAGE)?;
            b.push(&from, kinds::PEER_MESSAGE, data);
            Ok(sent)
        })
    }

    /// Unread messages addressed to `peer` (direct messages to `peer` plus
    /// broadcasts to `*`), excluding messages sent by `peer` itself, ordered
    /// by message id. A message counts as read once `peer`'s cursor (set by
    /// [`Bus::mark_read`]) has reached its message number. Best effort:
    /// errors or an invalid peer id yield an empty vector.
    pub fn inbox(&self, peer: &str) -> Vec<BusMessage> {
        let Ok(peer) = clean_peer_id(peer) else { return Vec::new() };
        let Ok(proj) = self.read_projection() else { return Vec::new() };
        let cursor = proj.read_cursors.get(&peer).copied().unwrap_or(0);
        proj.state
            .messages
            .iter()
            .filter(|m| {
                let unread = events::id_counter(&m.id, "M-").map_or(cursor == 0, |n| n > cursor);
                unread && m.from != peer && (m.to == BROADCAST || m.to == peer)
            })
            .cloned()
            .collect()
    }

    /// Advance (never rewind) `peer`'s read cursor up to and including the
    /// message with id `up_to_id` (`M-<n>`), emitting `peer/message_read`.
    ///
    /// The cursor is clamped to the highest message number on the bus (so a
    /// future id reads everything). Advancing to a cursor that is not higher
    /// than the current one is a no-op (no event). `up_to_id` must look like
    /// `M-<n>`, otherwise [`BusError::Invalid`]; `peer` must be a valid peer
    /// id (it need not be a published peer).
    pub fn mark_read(&self, peer: &str, up_to_id: &str) -> Result<(), BusError> {
        let peer = clean_peer_id(peer)?;
        let raw = up_to_id.trim();
        let target = events::id_counter(raw, "M-").ok_or_else(|| BusError::Invalid(format!("message id must look like M-<n>, got `{raw}`")))?;
        self.mutate(|b| {
            let effective = target.min(b.message_counter());
            if effective <= b.read_cursor(&peer) {
                return Ok(());
            }
            let data = json!({ "peer": &peer, "cursor": effective });
            b.push(&peer, kinds::PEER_MESSAGE_READ, data);
            Ok(())
        })
    }

    // --- handoffs ----------------------------------------------------------

    /// Create a handoff package and emit `peer/handoff`, also delivering a
    /// message (kind [`HANDOFF_MESSAGE_KIND`], id `M-<n>`, `peer/message`
    /// event) to the target peer's inbox in the same atomic mutation.
    ///
    /// The bus assigns `H-<n>` (any input `id` is ignored), fills a zero
    /// `ts_ms` from the bus clock, and validates: `from` and `to` are valid
    /// peer ids and `to` must be a specific peer (not `*`); `task` is
    /// non-blank and at most [`MAX_HANDOFF_TASK_CHARS`] chars; `summary` is
    /// non-blank and at most [`MAX_HANDOFF_SUMMARY_BYTES`] bytes; `files` has
    /// at most [`MAX_HANDOFF_FILES`] non-blank entries of at most
    /// [`MAX_HANDOFF_FILE_CHARS`] chars; `policy` is at most
    /// [`MAX_POLICY_CHARS`] chars. `recent` keeps the most recent
    /// [`MAX_HANDOFF_RECENT`] entries (already-valid transcript entries keep
    /// their `seq`; blank entry peers default to `from`; long text is
    /// truncated like transcript text; zero `ts_ms` becomes the bus clock).
    /// The delivered inbox message text is `handoff H-<n>: <task>` followed by
    /// the summary on a new line, truncated to [`MAX_MESSAGE_BYTES`].
    pub fn handoff(&self, handoff: Handoff) -> Result<Handoff, BusError> {
        self.mutate(|b| {
            let valid = normalize_handoff(&handoff, b.now_ms())?;
            let hn = b.handoff_counter().checked_add(1).ok_or_else(|| BusError::Invalid("handoff id counter overflow".into()))?;
            let mn = b.message_counter().checked_add(1).ok_or_else(|| BusError::Invalid("message id counter overflow".into()))?;
            let hid = format!("H-{hn}");
            let msg = BusMessage {
                id: format!("M-{mn}"),
                from: valid.from.clone(),
                to: valid.to.clone(),
                text: handoff_message_text(&hid, &valid.task, &valid.summary),
                ts_ms: valid.ts_ms,
                kind: HANDOFF_MESSAGE_KIND.to_string(),
            };
            let msg_data = to_value(&msg, kinds::PEER_MESSAGE)?;
            b.push(&valid.from, kinds::PEER_MESSAGE, msg_data);
            let stored = Handoff { id: hid, ..valid };
            let data = to_value(&stored, kinds::PEER_HANDOFF)?;
            b.push(&stored.from, kinds::PEER_HANDOFF, data);
            Ok(stored)
        })
    }

    /// Handoffs addressed to `peer`, ordered by handoff id. Best effort:
    /// errors or an invalid peer id yield an empty vector.
    pub fn handoffs_to(&self, peer: &str) -> Vec<Handoff> {
        let Ok(peer) = clean_peer_id(peer) else { return Vec::new() };
        self.read_projection().map(|p| p.state.handoffs.into_iter().filter(|h| h.to == peer).collect()).unwrap_or_default()
    }

    // --- internals ---------------------------------------------------------

    fn log_path(&self) -> PathBuf {
        self.dir.join(BUS_LOG)
    }

    /// Projection read (no lock): ignores an incomplete last line and reuses
    /// the validated cache offset across calls.
    fn read_projection(&self) -> Result<Projection, BusError> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_cache(&mut cache, false)?;
        Ok(cache.proj.clone())
    }

    fn reload_cache(&self, cache: &mut ProjectionCache, repair: bool) -> Result<(), BusError> {
        let path = self.log_path();
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *cache = ProjectionCache { initialized: true, ..Default::default() };
                return Ok(());
            }
            Err(e) => return Err(io_err(&format!("read {}", path.display()), &e)),
        };
        let valid_len = complete_prefix_len(&bytes);
        let proj = events::replay(&bytes[..valid_len])?;
        if repair && valid_len < bytes.len() {
            truncate_file(&path, valid_len as u64)?;
        }
        let line_count = bytes[..valid_len].iter().filter(|&&b| b == b'\n').count();
        let file_modified = fs::metadata(&path).ok().and_then(|m| m.modified().ok());
        *cache = ProjectionCache { proj, offset: valid_len as u64, next_line_no: line_count + 1, initialized: true, file_modified };
        Ok(())
    }

    fn apply_new_bytes(&self, cache: &mut ProjectionCache, bytes: &[u8]) -> Result<usize, BusError> {
        let valid_len = complete_prefix_len(bytes);
        let mut pos = 0usize;
        while pos < valid_len {
            let end = bytes[pos..valid_len]
                .iter()
                .position(|&b| b == b'\n')
                .map(|rel| pos + rel)
                .ok_or_else(|| BusError::Json("missing newline inside complete prefix".into()))?;
            let line = &bytes[pos..end];
            if !line.iter().all(|b| b.is_ascii_whitespace()) {
                let env: Envelope =
                    serde_json::from_slice(line).map_err(|e| BusError::Json(format!("bus.jsonl line {}: invalid event envelope: {e}", cache.next_line_no)))?;
                events::apply(&mut cache.proj, env, cache.next_line_no)?;
            }
            cache.offset = cache.offset.saturating_add((end + 1 - pos) as u64);
            cache.next_line_no += 1;
            pos = end + 1;
        }
        Ok(valid_len)
    }

    fn refresh_cache(&self, cache: &mut ProjectionCache, repair: bool) -> Result<(), BusError> {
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
                    truncate_file(&path, cache.offset)?;
                }
                cache.file_modified = fs::metadata(&path).ok().and_then(|m| m.modified().ok());
                Ok(())
            }
            Err(_) => {
                *cache = ProjectionCache::default();
                self.reload_cache(cache, repair)
            }
        }
    }

    /// Run one locked read-modify-append transaction. The closure sees the
    /// current projection (immutable) and a [`Batch`] to queue events; queued
    /// events get consecutive sequence numbers starting at `last_seq + 1` and
    /// are written with a single `write_all` + `sync_data`.
    fn mutate<T>(&self, f: impl FnOnce(&mut Batch<'_>) -> Result<T, BusError>) -> Result<T, BusError> {
        let _lock = acquire_lock(&self.dir)?;
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_cache(&mut cache, true)?;
        let (pending, out) = {
            let (ts, now_ms) = clock_now();
            let mut batch = Batch::new(&cache.proj, ts, now_ms);
            let out = f(&mut batch)?;
            (batch.finish(), out)
        };
        if pending.is_empty() {
            return Ok(out);
        }
        let base_seq = cache.proj.last_seq;
        let (envelopes, written_bytes) = self.append_events(base_seq, &pending)?;
        let env_count = envelopes.len();
        let first_line_no = cache.next_line_no;
        cache.offset = cache.offset.saturating_add(written_bytes as u64);
        let mut apply_failed = false;
        for (i, env) in envelopes.into_iter().enumerate() {
            if events::apply(&mut cache.proj, env, first_line_no + i).is_err() {
                apply_failed = true;
                break;
            }
        }
        cache.next_line_no = first_line_no.saturating_add(env_count);
        cache.file_modified = fs::metadata(self.log_path()).ok().and_then(|m| m.modified().ok());
        if apply_failed {
            // Disk commit already succeeded; never report Err (caller would
            // retry and duplicate the mutation). Drop cache for next read.
            *cache = ProjectionCache::default();
        }
        Ok(out)
    }

    fn append_events(&self, base_seq: u64, pending: &[PendingEvent]) -> Result<(Vec<Envelope>, usize), BusError> {
        let mut buf = String::new();
        let mut envelopes = Vec::with_capacity(pending.len());
        for (i, ev) in pending.iter().enumerate() {
            let envelope =
                Envelope { seq: base_seq + 1 + i as u64, ts: ev.ts.clone(), actor: ev.actor.clone(), kind: ev.kind.to_string(), data: ev.data.clone() };
            let line = serde_json::to_string(&envelope).map_err(|e| BusError::Json(format!("serialize event: {e}")))?;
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

/// Events queued by one mutation. Sequence numbers are assigned in
/// `append_events` from `proj.last_seq + 1`; none of the bus payloads embed
/// their carrying event sequence number.
struct Batch<'a> {
    proj: &'a Projection,
    ts: String,
    now_ms: u64,
    events: Vec<PendingEvent>,
    synthetic_created: bool,
}

impl<'a> Batch<'a> {
    fn new(proj: &'a Projection, ts: String, now_ms: u64) -> Self {
        let mut batch = Batch { proj, ts, now_ms, events: Vec::new(), synthetic_created: false };
        if proj.last_seq == 0 {
            // First mutation on an empty log records `bus/created` as seq 1.
            batch.synthetic_created = true;
            batch.push(SYSTEM_ACTOR, kinds::BUS_CREATED, json!({ "version": BUS_FORMAT_VERSION }));
        }
        batch
    }

    fn now_ms(&self) -> u64 {
        self.now_ms
    }

    fn state(&self) -> &BusState {
        &self.proj.state
    }

    fn read_cursor(&self, peer: &str) -> u64 {
        self.proj.read_cursors.get(peer).copied().unwrap_or(0)
    }

    fn message_counter(&self) -> u64 {
        self.proj.message_counter
    }

    fn handoff_counter(&self) -> u64 {
        self.proj.handoff_counter
    }

    fn push(&mut self, actor: &str, kind: &'static str, data: Value) {
        self.events.push(PendingEvent { actor: actor.to_string(), kind, ts: self.ts.clone(), data });
    }

    /// Drop the synthetic `bus/created` marker when the mutation turned out
    /// to be a no-op (nothing else was queued).
    fn finish(mut self) -> Vec<PendingEvent> {
        if self.synthetic_created && self.events.len() == 1 {
            self.events.clear();
        }
        self.events
    }
}

/// Length of the prefix of `bytes` ending at the last `\n` (0 when there is
/// no newline). Anything after it is an incomplete / torn final line.
fn complete_prefix_len(bytes: &[u8]) -> usize {
    bytes.iter().rposition(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0)
}

fn truncate_file(path: &Path, len: u64) -> Result<(), BusError> {
    let file = OpenOptions::new().write(true).open(path).map_err(|e| io_err(&format!("open {} to repair torn tail", path.display()), &e))?;
    file.set_len(len).map_err(|e| io_err(&format!("truncate torn tail of {}", path.display()), &e))?;
    file.sync_data().map_err(|e| io_err(&format!("sync repaired {}", path.display()), &e))?;
    Ok(())
}

/// Current UTC time as (RFC3339 envelope timestamp, Unix epoch milliseconds).
fn clock_now() -> (String, u64) {
    let ts = OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string());
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    (ts, ms)
}

fn io_err(context: &str, err: &std::io::Error) -> BusError {
    BusError::Io(format!("{context}: {err}"))
}

fn to_value<T: serde::Serialize>(value: &T, what: &str) -> Result<Value, BusError> {
    serde_json::to_value(value).map_err(|e| BusError::Json(format!("serialize {what}: {e}")))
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
struct BusLock {
    file: File,
    key: PathBuf,
}

impl Drop for BusLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
        release_in_process(&self.key);
    }
}

fn acquire_lock(dir: &Path) -> Result<BusLock, BusError> {
    fs::create_dir_all(dir).map_err(|e| io_err(&format!("create bus dir {}", dir.display()), &e))?;
    let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    claim_in_process(&key);
    // Every error path below must release the in-process permit.
    let lock_path = dir.join(BUS_LOCK);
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
    Ok(BusLock { file, key })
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
        let dir = std::env::temp_dir().join(format!("tea_bus_cache_{name}_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cached_handles_observe_each_other_and_external_appends() {
        let dir = temp_dir("handles");
        let a = Bus::open(&dir).unwrap();
        let b = a.clone();
        let external = Bus::open(&dir).unwrap();
        let state = |peer: &str| PeerState { peer: peer.into(), provider: "tea".into(), status: PeerStatus::Working, ..Default::default() };
        a.publish_state(&state("one")).unwrap();
        b.publish_state(&state("two")).unwrap();
        assert!(a.peer("two").is_some());
        assert_eq!(a.snapshot().unwrap(), external.snapshot().unwrap());

        // Append a valid envelope without going through this Bus handle.
        let last_seq = a.tail_events(0, 1000).unwrap().iter().filter_map(|v| v.get("seq").and_then(Value::as_u64)).max().unwrap_or(0);
        let env = serde_json::json!({"seq": last_seq + 1, "ts": "2026-12-31T00:00:00Z", "actor": "external", "kind": "peer/state", "data": state("external")});
        use std::io::Write as _;
        let mut f = OpenOptions::new().append(true).open(dir.join(BUS_LOG)).unwrap();
        writeln!(f, "{}", serde_json::to_string(&env).unwrap()).unwrap();
        drop(f);
        assert!(a.peer("external").is_some(), "cached handle must absorb external append");
        assert_eq!(a.snapshot().unwrap(), Bus::open(&dir).unwrap().snapshot().unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn observe_peer_commits_one_batch_and_next_write_repairs_torn_tail() {
        let dir = temp_dir("observe");
        let bus = Bus::open(&dir).unwrap();
        let state = PeerState { peer: "p1".into(), provider: "tea".into(), status: PeerStatus::Working, ..Default::default() };
        let entry = TranscriptEntry { role: TranscriptRole::ToolResult, text: "ok".into(), ..Default::default() };
        bus.observe_peer("p1", &[entry], Some(&state)).unwrap();
        let snap1 = bus.snapshot().unwrap();
        assert!(snap1.peers.contains_key("p1"));
        assert_eq!(bus.transcript("p1", 0, 10).len(), 1);

        // Write a torn partial line at EOF; next mutation must truncate it before appending.
        use std::io::Write as _;
        let mut f = OpenOptions::new().append(true).open(dir.join(BUS_LOG)).unwrap();
        f.write_all(b"{\"seq\":999,\"kind\":").unwrap();
        drop(f);
        let mut state2 = state.clone();
        state2.status = PeerStatus::Idle;
        bus.observe_peer("p1", &[], Some(&state2)).unwrap();

        let fresh = Bus::open(&dir).unwrap();
        assert_eq!(fresh.snapshot().unwrap(), bus.snapshot().unwrap());
        assert_eq!(fresh.transcript("p1", 0, 10).len(), 1);
        let last_seq = fresh.tail_events(0, 100).unwrap().iter().filter_map(|v| v.get("seq").and_then(Value::as_u64)).max().unwrap();
        assert!(last_seq < 100, "seq 999 from torn line must not leak into applied seq");
        let _ = fs::remove_dir_all(&dir);
    }
}
