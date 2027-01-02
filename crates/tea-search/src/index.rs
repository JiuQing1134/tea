//! [`SessionSearch`]: persistent per-session full-text index with incremental
//! sync, streaming search and a scan fallback.
//!
//! # On-disk layout
//!
//! ```text
//! <index_dir>/
//!   manifest.json                      { version, sessions: { id: { path, size, mtime_ns, cursor, pending_calls, docs, title, updated_at, last_seq } } }
//!   seg-<safe_session_id>.bin          append-only frames; see `crate::segment`
//! ```
//!
//! `sync` is single-writer: calls on one [`SessionSearch`] instance (and
//! across processes) must not overlap; within a process the manifest and
//! segment files are guarded by a `Mutex`. [`SessionSearch::search`] performs
//! a best-effort incremental sync of stale sessions before reading.
//!
//! The segment never stores doc text: candidate docs are verified by
//! re-reading their event log (`events.jsonl`) for that session, cached per
//! search call.

use crate::events::{extract_doc_map, parse_events, read_events};
use crate::extract::{extract_batch, Doc, Extracted};
use crate::hash::index_dir_in;
use crate::manifest::{load_manifest, write_manifest, Manifest, SessionEntry};
use crate::output::{elapsed_ms, emit_results, DocMatch, SessionAccum};
use crate::scoring::score_and_snippet;
use crate::segment::{encode_frame, read_segment, segment_file_name, Chunk, ChunkDoc, SegmentRead};
use crate::timeutil::{format_rfc3339_secs, mtime_ns, mtime_secs, now_unix_secs};
use crate::tokenize::{query_tokens, text_terms, token_terms};
use crate::types::{Field, SearchError, SearchFrame, SearchRequest, SessionSource, SyncStats};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

/// Maximum candidate docs verified per session for one query. When more docs
/// match the index keys, the `MAX_CANDIDATE_DOCS` most recent (highest doc id)
/// are verified and the search reports `truncated = true`.
pub const MAX_CANDIDATE_DOCS: usize = 4000;

/// Docs per chunk when rebuilding a session from scratch (bounds chunk JSON
/// size for very long sessions).
const REBUILD_CHUNK_DOCS: usize = 64;

/// Default index directory for a workspace under a Tea home:
/// `<tea_home>/projects/<project_key>/search-index`.
///
/// `project_key` matches `tea_workspace::sessions::project_key`: the
/// sanitized workspace folder name plus 8 hex digits of the folded FNV-1a
/// 64-bit hash of `tea_config::normalize_workspace(workspace)`.
pub fn default_index_dir(tea_home: &Path, workspace: &Path) -> PathBuf {
    index_dir_in(tea_home, workspace)
}

/// Indexed session search engine bound to one index directory.
///
/// Cheap to construct with [`SessionSearch::open`]; `&self` methods are
/// synchronized internally so one instance can be shared behind an `Arc`.
pub struct SessionSearch {
    index_dir: PathBuf,
    state: Mutex<Manifest>,
    verified: Mutex<HashMap<String, SegmentStamp>>,
}

/// Fingerprint of a fully validated segment plus the source metadata it
/// indexed. Lets repeated `sync` calls skip decoding unchanged segment JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SegmentStamp {
    source_size: u64,
    source_mtime_ns: u64,
    segment_len: u64,
    segment_mtime_ns: u64,
    docs: usize,
}

fn segment_stamp(source_meta: &std::fs::Metadata, seg_path: &Path, docs: usize) -> Option<SegmentStamp> {
    let seg_meta = std::fs::metadata(seg_path).ok().filter(|m| m.is_file())?;
    Some(SegmentStamp {
        source_size: source_meta.len(),
        source_mtime_ns: mtime_ns(source_meta),
        segment_len: seg_meta.len(),
        segment_mtime_ns: mtime_ns(&seg_meta),
        docs,
    })
}

impl SessionSearch {
    /// Open (creating if needed) the index directory and load its manifest.
    /// A missing or corrupt manifest is treated as an empty index; the next
    /// [`sync`](Self::sync) rebuilds it.
    pub fn open(index_dir: impl Into<PathBuf>) -> Result<SessionSearch, SearchError> {
        let index_dir = index_dir.into();
        std::fs::create_dir_all(&index_dir)?;
        let manifest = load_manifest(&index_dir);
        Ok(SessionSearch { index_dir, state: Mutex::new(manifest), verified: Mutex::new(HashMap::new()) })
    }

    /// The index directory this instance manages.
    pub fn index_dir(&self) -> &Path {
        &self.index_dir
    }

    fn lock(&self) -> MutexGuard<'_, Manifest> {
        // A panic while holding the lock cannot leave the manifest half
        // updated (all mutations happen after the filesystem work succeeds),
        // so recovering from poisoning is safe.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Incrementally index `sessions`.
    ///
    /// For every [`SessionSource`]:
    /// - missing event log + manifest entry -> evict (segment + manifest entry);
    /// - unknown session, changed event path, file shrink, or same-size rewrite
    ///   -> rebuild the session's segment from scratch;
    /// - unchanged size and mtime -> skip;
    /// - otherwise read complete (`\n`-terminated) new lines from the cursor,
    ///   append one chunk, then atomically rewrite `manifest.json`.
    ///
    /// Malformed JSONL lines are skipped (but still consumed); an incomplete
    /// trailing line is left unconsumed for the next sync.
    pub fn sync(&self, sessions: &[SessionSource]) -> Result<SyncStats, SearchError> {
        let mut guard = self.lock();
        let mut stats = SyncStats::default();
        for src in sessions {
            stats.sessions_scanned += 1;
            sync_one(&self.index_dir, &mut guard, src, &mut stats, &self.verified)?;
        }
        stats.docs_total = guard.sessions.values().map(|e| e.docs).sum();
        Ok(stats)
    }

    /// Stream search results as [`SearchFrame`]s.
    ///
    /// Sessions whose event log differs from the manifest are synced first
    /// (best-effort). Single-char tokens are resolved through indexed posting
    /// candidates (`w:<c>` plus every `b:` bigram containing `<c>`) only when
    /// every selected existing source is already indexed and fresh — such a
    /// query never syncs; unsynced or stale sources keep the raw
    /// [`scan_search`](crate::scan_search) fallback so no-manifest behavior is
    /// unchanged. Syncing / reading the index failing also falls back to scan
    /// over the selected sessions. An empty query — or one with no matching
    /// session — emits only `Done` (no empty `SessionHits` batch).
    pub fn search(&self, req: &SearchRequest, sessions: &[SessionSource], out: &mut dyn FnMut(SearchFrame)) -> Result<(), SearchError> {
        let start = Instant::now();
        let tokens = query_tokens(&req.query);
        if tokens.is_empty() {
            out(SearchFrame::Done { elapsed_ms: elapsed_ms(start), truncated: false });
            return Ok(());
        }
        let selected: Vec<SessionSource> = {
            // Filter by session_filter and ignore duplicate session ids (first wins).
            let mut seen: HashSet<&str> = HashSet::new();
            sessions
                .iter()
                .filter(|s| req.session_filter.as_deref().is_none_or(|f| f == s.session_id))
                .filter(|s| seen.insert(s.session_id.as_str()))
                .cloned()
                .collect()
        };
        let limit = req.effective_limit();

        // Single-char tokens: serve from the index only when every selected
        // existing source is already indexed and fresh (this query never
        // syncs). Anything unsynced/stale falls back to the raw scan so the
        // pre-index behavior is unchanged.
        if tokens.iter().any(|t| t.chars().count() == 1) {
            let fresh = {
                let guard = self.lock();
                selected.iter().all(|s| match std::fs::metadata(&s.events_path) {
                    Ok(_) => !needs_sync(&guard, s),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => !guard.sessions.contains_key(&s.session_id),
                    Err(_) => false,
                })
            };
            if !fresh {
                return crate::scan::scan_search(&selected, req, out);
            }
        }

        // Best-effort sync of sessions that changed since the last sync.
        let stale: Vec<SessionSource> = {
            let guard = self.lock();
            selected.iter().filter(|s| needs_sync(&guard, s)).cloned().collect()
        };
        if !stale.is_empty() && self.sync(&stale).is_err() {
            return crate::scan::scan_search(&selected, req, out);
        }

        // Snapshot manifest entries and segment contents under the lock, so a
        // concurrent sync cannot rewrite files while they are being read.
        let mut uncommitted = Vec::new();
        let snapshot: Option<Vec<SessionSnapshot>> = {
            let guard = self.lock();
            let mut list: Vec<SessionSnapshot> = Vec::new();
            let mut ok = true;
            for src in &selected {
                let Some(entry) = guard.sessions.get(&src.session_id).cloned() else {
                    // Not indexed: fine when the file is gone, otherwise scan.
                    if src.events_path.exists() {
                        ok = false;
                    }
                    if !ok {
                        break;
                    }
                    continue;
                };
                match std::fs::metadata(&src.events_path) {
                    Ok(meta) => {
                        if entry.path != path_string(&src.events_path) || entry.size != meta.len() || entry.mtime_ns != mtime_ns(&meta) {
                            ok = false;
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
                // A final JSON value can be valid before its newline arrives.
                // Keep the commit cursor conservative and scan just this source.
                if entry.cursor < entry.size {
                    uncommitted.push(src);
                    continue;
                }
                let seg_path = self.index_dir.join(segment_file_name(&src.session_id));
                match read_segment(&seg_path) {
                    Ok(seg) if seg.total_docs == entry.docs => list.push(SessionSnapshot { source: src.clone(), entry, chunks: seg.chunks }),
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            ok.then_some(list)
        };
        let Some(snapshot) = snapshot else {
            return crate::scan::scan_search(&selected, req, out);
        };

        let fields: Option<HashSet<Field>> = req.fields.as_ref().map(|v| v.iter().copied().collect());
        let now_secs = now_unix_secs();
        let plans: Vec<TokenPlan> = tokens.iter().map(|t| TokenPlan::for_token(t)).collect();
        let mut truncated = false;
        let mut accums: Vec<SessionAccum> =
            uncommitted.into_iter().filter_map(|src| crate::scan::scan_session(src, &tokens, fields.as_ref(), now_secs)).collect();
        // Session events are read and extracted at most once per search call.
        let mut doc_cache: HashMap<String, Option<HashMap<(u64, Field), String>>> = HashMap::new();

        for snap in snapshot {
            let raw_candidates = candidate_docs(&snap.chunks, &plans);
            if raw_candidates.is_empty() {
                continue;
            }
            // Only materialize/clone doc metadata for sessions that have at
            // least one posting candidate.
            let flat = flatten_docs(&snap.chunks);
            // Field filtering happens before the candidate cap so a
            // field-restricted query is not truncated by docs in other fields.
            let mut candidates: Vec<u32> = raw_candidates
                .into_iter()
                .filter(|doc_id| match flat.get(*doc_id as usize) {
                    Some(meta) => fields.as_ref().is_none_or(|f| f.contains(&meta.field)),
                    None => false,
                })
                .collect();
            if candidates.is_empty() {
                continue;
            }
            if candidates.len() > MAX_CANDIDATE_DOCS {
                truncated = true;
                candidates.drain(..candidates.len() - MAX_CANDIDATE_DOCS);
            }
            let map_opt =
                doc_cache.entry(snap.source.session_id.clone()).or_insert_with(|| read_events(&snap.source.events_path).map(|evs| extract_doc_map(&evs)));
            let Some(map) = map_opt.as_ref() else { continue };
            let mut matches: Vec<DocMatch> = Vec::new();
            for doc_id in candidates {
                let Some(meta) = flat.get(doc_id as usize) else { continue };
                let Some(text) = map.get(&(meta.seq, meta.field)) else { continue };
                let Some(core) = score_and_snippet(text, &tokens, meta.field, snap.entry.updated_at.as_deref(), now_secs) else { continue };
                matches.push(DocMatch {
                    doc_order: doc_id,
                    seq: meta.seq,
                    field: meta.field,
                    kind: meta.kind.clone(),
                    score: core.score,
                    snippet: core.snippet,
                    snippet_start: core.snippet_start,
                    spans: core.spans,
                });
            }
            if !matches.is_empty() {
                accums.push(SessionAccum {
                    session_id: snap.source.session_id.clone(),
                    title: snap.entry.title.clone(),
                    updated_at: snap.entry.updated_at.clone(),
                    docs: matches,
                });
            }
        }
        emit_results(accums, limit, req.include_within, truncated, start, out);
        Ok(())
    }

    /// Collect all frames of [`search`](Self::search) into a `Vec`.
    pub fn search_blocking(&self, req: &SearchRequest, sessions: &[SessionSource]) -> Result<Vec<SearchFrame>, SearchError> {
        let mut frames = Vec::new();
        self.search(req, sessions, &mut |frame| frames.push(frame))?;
        Ok(frames)
    }

    /// Remove a session's segment file and manifest entry (atomic manifest
    /// write). Also drops manifest entries whose event log has vanished from
    /// disk. Evicting an unknown session is a no-op.
    pub fn evict(&self, session_id: &str) -> Result<(), SearchError> {
        let mut guard = self.lock();
        let mut next = guard.clone();
        let mut changed = false;
        if next.sessions.contains_key(session_id) {
            let seg = self.index_dir.join(segment_file_name(session_id));
            match std::fs::remove_file(&seg) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(SearchError::new(format!("remove segment {}: {e}", seg.display()))),
            }
            next.sessions.remove(session_id);
            changed = true;
        }
        // Clean up manifest entries whose event log no longer exists.
        let vanished: Vec<String> = next.sessions.iter().filter(|(_, e)| !Path::new(&e.path).exists()).map(|(id, _)| id.clone()).collect();
        for id in vanished {
            next.sessions.remove(&id);
            remove_segment_best_effort(&self.index_dir.join(segment_file_name(&id)));
            changed = true;
        }
        if changed {
            write_manifest(&self.index_dir, &next)?;
            *guard = next;
        }
        Ok(())
    }
}

struct SessionSnapshot {
    source: SessionSource,
    entry: SessionEntry,
    chunks: Vec<Chunk>,
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// True when the manifest entry for `src` is missing or stale relative to the
/// current event log file.
fn needs_sync(manifest: &Manifest, src: &SessionSource) -> bool {
    let entry = manifest.sessions.get(&src.session_id);
    match std::fs::metadata(&src.events_path) {
        Ok(meta) => match entry {
            None => true,
            Some(e) => {
                if e.path != path_string(&src.events_path) || meta.len() < e.cursor {
                    return true;
                }
                // Unchanged snapshot (an unchanged torn tail also counts as unchanged).
                !(meta.len() == e.size && mtime_ns(&meta) == e.mtime_ns)
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => entry.is_some(),
        Err(_) => true,
    }
}

/// One query token's posting-key plan.
enum TokenPlan {
    /// 1-char token: the exact one-char whole word `w:<c>` plus every char
    /// bigram containing `<c>` (`b:<c>?` and `b:?<c>`), i.e. every occurrence
    /// of the character inside a lexeme.
    SingleChar(char),
    /// 2-char token: union of `w:<token>` and `b:<token>`.
    Union(Vec<String>),
    /// 3+ char token: intersection of its `t:` trigram keys.
    Intersect(Vec<String>),
}

impl TokenPlan {
    fn for_token(token: &str) -> Self {
        let mut chars = token.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return TokenPlan::SingleChar(c);
        }
        let keys = token_terms(token);
        if token.chars().count() == 2 {
            TokenPlan::Union(keys)
        } else {
            TokenPlan::Intersect(keys)
        }
    }
}

fn postings_docs(chunks: &[Chunk], key: &str) -> HashSet<u32> {
    let mut set = HashSet::new();
    for chunk in chunks {
        if let Some(list) = chunk.postings.get(key) {
            set.extend(list.iter().copied());
        }
    }
    set
}

/// Docs with a posting for the single character `c`: the exact one-char whole
/// word (`w:<c>`) plus every char bigram containing `c` (`b:<c>?` / `b:?<c>`).
/// Every occurrence of `c` inside a lexeme of length >= 2 belongs to at least
/// one of its bigrams, and a 1-char lexeme emits `w:<c>`, so the union is a
/// complete candidate set for a single-char substring query.
fn single_char_docs(chunks: &[Chunk], c: char) -> HashSet<u32> {
    let mut set = HashSet::new();
    let whole = format!("w:{c}");
    for chunk in chunks {
        if let Some(ids) = chunk.postings.get(&whole) {
            set.extend(ids.iter().copied());
        }
        // `b:` bigram keys are contiguous at the start of the `>= "b:"` range.
        for (key, ids) in chunk.postings.range::<str, _>((std::ops::Bound::Included("b:"), std::ops::Bound::Unbounded)) {
            let Some(rest) = key.strip_prefix("b:") else { break };
            let mut chars = rest.chars();
            if chars.next() == Some(c) || chars.next() == Some(c) {
                set.extend(ids.iter().copied());
            }
        }
    }
    set
}

/// Candidate session docs: intersection (AND) across query tokens of each
/// token's union/intersection posting keys. Returns sorted doc ids.
fn candidate_docs(chunks: &[Chunk], plans: &[TokenPlan]) -> Vec<u32> {
    let mut acc: Option<HashSet<u32>> = None;
    for plan in plans {
        let token_docs: HashSet<u32> = match plan {
            TokenPlan::SingleChar(c) => single_char_docs(chunks, *c),
            TokenPlan::Union(keys) => {
                let mut set = HashSet::new();
                for key in keys {
                    set.extend(postings_docs(chunks, key));
                }
                set
            }
            TokenPlan::Intersect(keys) => {
                let mut iter = keys.iter();
                match iter.next() {
                    None => HashSet::new(),
                    Some(first) => {
                        let mut set = postings_docs(chunks, first);
                        for key in iter {
                            if set.is_empty() {
                                break;
                            }
                            let other = postings_docs(chunks, key);
                            set.retain(|d| other.contains(d));
                        }
                        set
                    }
                }
            }
        };
        let merged = match acc {
            None => token_docs,
            Some(mut prev) => {
                prev.retain(|d| token_docs.contains(d));
                prev
            }
        };
        let empty = merged.is_empty();
        acc = Some(merged);
        if empty {
            break;
        }
    }
    let mut ids: Vec<u32> = acc.unwrap_or_default().into_iter().collect();
    ids.sort_unstable();
    ids
}

fn flatten_docs(chunks: &[Chunk]) -> Vec<ChunkDoc> {
    chunks.iter().flat_map(|c| c.docs.iter().cloned()).collect()
}

/// End offset (bytes) of the segment prefix whose chunks contain exactly
/// `docs` docs. `None` when the segment does not line up with the manifest
/// (fewer docs than committed, or a chunk crosses the committed boundary):
/// callers must rebuild.
fn committed_end(seg: &SegmentRead, docs: usize) -> Option<u64> {
    let mut cum = 0usize;
    let mut end = 0u64;
    for (chunk, &chunk_end) in seg.chunks.iter().zip(seg.ends.iter()) {
        if cum == docs {
            return Some(end);
        }
        cum += chunk.docs.len();
        if cum > docs {
            return None;
        }
        end = chunk_end;
    }
    if cum == docs {
        Some(end)
    } else {
        None
    }
}

/// True when the segment file exists, parses to valid frames containing
/// exactly `docs` docs, and has no torn/corrupt tail.
fn segment_consistent(seg_path: &Path, docs: usize) -> bool {
    match read_segment(seg_path) {
        Ok(seg) => seg.total_docs == docs && committed_end(&seg, docs).is_some(),
        Err(_) => false,
    }
}

fn remove_segment_best_effort(path: &Path) {
    let _ = std::fs::remove_file(path);
}

fn read_from(path: &Path, offset: u64) -> Result<Vec<u8>, SearchError> {
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Split bytes into the complete-line prefix and its cursor offset. Bytes
/// after the last `\n` belong to an incomplete trailing line and are left for
/// a later sync.
fn complete_lines_prefix(bytes: &[u8]) -> (&[u8], u64) {
    match bytes.iter().rposition(|&b| b == b'\n') {
        Some(i) => (&bytes[..=i], i as u64 + 1),
        None => (&[], 0),
    }
}

fn build_chunk(base_doc: u32, cursor_after: u64, docs: &[(Doc, bool)]) -> Chunk {
    let mut chunk = Chunk { cursor_after, docs: Vec::with_capacity(docs.len()), postings: BTreeMap::new() };
    for (i, (doc, truncated)) in docs.iter().enumerate() {
        let doc_id = base_doc + i as u32;
        chunk.docs.push(ChunkDoc { seq: doc.seq, field: doc.field, kind: doc.kind.clone(), char_len: doc.text.chars().count() as u32, truncated: *truncated });
        for occ in text_terms(&doc.text) {
            chunk.postings.entry(occ.term).or_default().push(doc_id);
        }
    }
    for ids in chunk.postings.values_mut() {
        ids.sort_unstable();
        ids.dedup();
    }
    chunk
}

/// Title/doc selection for an incremental batch: an explicit
/// `session/created` / `session/titled` title always applies; the synthetic
/// title derived from a first user message is only kept while the session has
/// no recorded title yet. Returns `(docs, title_to_store, batch_max_seq)`.
fn prepare_batch(extracted: Extracted, had_title: bool) -> (Vec<(Doc, bool)>, Option<String>, u64) {
    let Extracted { mut docs, title, title_explicit, max_seq } = extracted;
    if title_explicit || !had_title {
        (docs, title, max_seq)
    } else {
        docs.retain(|(d, _)| d.field != Field::Title);
        (docs, None, max_seq)
    }
}

fn sync_one(
    index_dir: &Path,
    manifest: &mut Manifest,
    src: &SessionSource,
    stats: &mut SyncStats,
    verified: &Mutex<HashMap<String, SegmentStamp>>,
) -> Result<(), SearchError> {
    let seg_path = index_dir.join(segment_file_name(&src.session_id));
    let path_str = path_string(&src.events_path);
    let meta = match std::fs::metadata(&src.events_path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Ok(mut map) = verified.lock() {
                map.remove(&src.session_id);
            }
            // Vanished event log: evict the indexed entry.
            if let Some(removed) = manifest.sessions.remove(&src.session_id) {
                match write_manifest(index_dir, manifest) {
                    Ok(n) => {
                        remove_segment_best_effort(&seg_path);
                        stats.sessions_removed += 1;
                        stats.bytes_written += n;
                    }
                    Err(err) => {
                        manifest.sessions.insert(src.session_id.clone(), removed);
                        return Err(err);
                    }
                }
            }
            return Ok(());
        }
        Err(_) => return Ok(()),
    };
    let size = meta.len();
    let mtime = mtime_ns(&meta);
    let updated_at = format_rfc3339_secs(mtime_secs(&meta));

    let existing = manifest.sessions.get(&src.session_id).cloned();
    let need_rebuild = match &existing {
        None => true,
        Some(e) => e.path != path_str || size < e.cursor || size < e.size || (size == e.size && mtime != e.mtime_ns),
    };
    if need_rebuild {
        if let Ok(mut map) = verified.lock() {
            map.remove(&src.session_id);
        }
        return rebuild_one(index_dir, manifest, src, &seg_path, &path_str, size, mtime, &updated_at, stats);
    }
    let e = existing.expect("need_rebuild handled None");
    if size == e.size && mtime == e.mtime_ns && seg_path.is_file() {
        let current_stamp = segment_stamp(&meta, &seg_path, e.docs);
        let cached_stamp = verified.lock().ok().and_then(|map| map.get(&src.session_id).copied());
        if current_stamp.is_some() && cached_stamp == current_stamp {
            return Ok(()); // unchanged and already fully verified for this exact file fingerprint
        }
        if segment_consistent(&seg_path, e.docs) {
            if let (Some(stamp), Ok(mut map)) = (current_stamp, verified.lock()) {
                if map.len() > 4096 {
                    map.clear();
                }
                map.insert(src.session_id.clone(), stamp);
            }
            return Ok(()); // unchanged and the segment still decodes to the committed doc count
        }
    }
    if let Ok(mut map) = verified.lock() {
        map.remove(&src.session_id);
    }
    if !seg_path.is_file() {
        // Segment file lost: rebuild it from the event log.
        return rebuild_one(index_dir, manifest, src, &seg_path, &path_str, size, mtime, &updated_at, stats);
    }

    // Incremental append: read bytes after the cursor.
    let new_bytes = match read_from(&src.events_path, e.cursor) {
        Ok(b) => b,
        Err(_) => return Ok(()), // raced with a deletion/rebuild: next sync retries
    };
    let Some(last_nl) = new_bytes.iter().rposition(|&b| b == b'\n') else {
        // Only an incomplete trailing line so far: leave the cursor before it.
        // A corrupt segment is rebuilt; otherwise record the new size/mtime so
        // unchanged torn tails are skipped next time.
        if !segment_consistent(&seg_path, e.docs) {
            return rebuild_one(index_dir, manifest, src, &seg_path, &path_str, size, mtime, &updated_at, stats);
        }
        if e.size != size || e.mtime_ns != mtime {
            let prev = e.clone();
            let mut refreshed = e;
            refreshed.size = size.max(refreshed.cursor);
            refreshed.mtime_ns = mtime;
            refreshed.updated_at = Some(updated_at);
            manifest.sessions.insert(src.session_id.clone(), refreshed);
            match write_manifest(index_dir, manifest) {
                Ok(n) => stats.bytes_written += n,
                Err(err) => {
                    manifest.sessions.insert(src.session_id.clone(), prev);
                    return Err(err);
                }
            }
        }
        return Ok(());
    };
    let new_cursor = e.cursor + last_nl as u64 + 1;
    let complete = &new_bytes[..=last_nl];
    let events = parse_events(&String::from_utf8_lossy(complete));
    let mut pending_calls = e.pending_calls.clone();
    let extracted = extract_batch(&events, &mut pending_calls);
    // An explicit title change replaces the session's title doc; rebuild so
    // there is exactly one Title doc (the latest explicit title).
    if extracted.title_explicit {
        return rebuild_one(index_dir, manifest, src, &seg_path, &path_str, size, mtime, &updated_at, stats);
    }
    let (docs, new_title, batch_max_seq) = prepare_batch(extracted, e.title.is_some());

    // Make sure the segment prefix matches the committed doc count; drop any
    // torn tail or uncommitted chunk left by a crash before appending.
    let seg = match read_segment(&seg_path) {
        Ok(s) => s,
        Err(_) => return rebuild_one(index_dir, manifest, src, &seg_path, &path_str, size, mtime, &updated_at, stats),
    };
    let Some(valid_end) = committed_end(&seg, e.docs) else {
        return rebuild_one(index_dir, manifest, src, &seg_path, &path_str, size, mtime, &updated_at, stats);
    };
    let file_len = std::fs::metadata(&seg_path).map(|m| m.len()).unwrap_or(valid_end);
    if file_len != valid_end || seg.valid_end != valid_end || seg.torn || seg.total_docs != e.docs {
        if let Ok(f) = OpenOptions::new().write(true).open(&seg_path) {
            let _ = f.set_len(valid_end);
        }
    }

    // Build and append one chunk.
    let chunk = build_chunk(e.docs as u32, new_cursor, &docs);
    let frame = encode_frame(&chunk)?;
    {
        let mut f = OpenOptions::new().create(true).append(true).open(&seg_path)?;
        f.write_all(&frame)?;
        let _ = f.sync_data();
    }
    stats.bytes_written += frame.len() as u64;

    let recorded_size = size.max(new_cursor);
    let new_entry = SessionEntry {
        path: path_str,
        size: recorded_size,
        mtime_ns: mtime,
        cursor: new_cursor,
        pending_calls,
        docs: e.docs + docs.len(),
        title: new_title.or_else(|| e.title.clone()),
        updated_at: Some(updated_at),
        last_seq: e.last_seq.max(batch_max_seq),
    };
    manifest.sessions.insert(src.session_id.clone(), new_entry);
    match write_manifest(index_dir, manifest) {
        Ok(n) => {
            stats.bytes_written += n;
            stats.sessions_updated += 1;
            Ok(())
        }
        Err(err) => {
            // Roll back in-memory state and drop the uncommitted chunk.
            manifest.sessions.insert(src.session_id.clone(), e);
            if let Ok(f) = OpenOptions::new().write(true).open(&seg_path) {
                let _ = f.set_len(valid_end);
            }
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rebuild_one(
    index_dir: &Path,
    manifest: &mut Manifest,
    src: &SessionSource,
    seg_path: &Path,
    path_str: &str,
    size: u64,
    mtime: u64,
    updated_at: &str,
    stats: &mut SyncStats,
) -> Result<(), SearchError> {
    let bytes = std::fs::read(&src.events_path)?;
    let (complete, cursor) = complete_lines_prefix(&bytes);
    let events = parse_events(&String::from_utf8_lossy(complete));
    let mut pending_calls = Default::default();
    let extracted = extract_batch(&events, &mut pending_calls);
    let Extracted { docs, title, title_explicit: _, max_seq } = extracted;

    // Rebuild chunks from scratch.
    let mut out_bytes: Vec<u8> = Vec::new();
    let mut base = 0usize;
    for group in docs.chunks(REBUILD_CHUNK_DOCS) {
        let chunk = build_chunk(base as u32, cursor, group);
        out_bytes.extend_from_slice(&encode_frame(&chunk)?);
        base += group.len();
    }
    {
        let mut f = OpenOptions::new().create(true).write(true).truncate(true).open(seg_path)?;
        f.write_all(&out_bytes)?;
        let _ = f.sync_data();
    }

    let prev = manifest.sessions.get(&src.session_id).cloned();
    let entry = SessionEntry {
        path: path_str.to_string(),
        size: size.max(cursor),
        mtime_ns: mtime,
        cursor,
        pending_calls,
        docs: docs.len(),
        title,
        updated_at: Some(updated_at.to_string()),
        last_seq: max_seq,
    };
    manifest.sessions.insert(src.session_id.clone(), entry);
    match write_manifest(index_dir, manifest) {
        Ok(n) => {
            stats.bytes_written += out_bytes.len() as u64 + n;
            stats.sessions_rebuilt += 1;
            Ok(())
        }
        Err(err) => {
            match prev {
                Some(p) => {
                    manifest.sessions.insert(src.session_id.clone(), p);
                }
                None => {
                    manifest.sessions.remove(&src.session_id);
                }
            }
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SearchRequest;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tea_protocol::Event;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_search_index_{name}_{}_{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ev_line(session: &str, seq: u64, kind: &str, data: serde_json::Value) -> String {
        let ev = Event {
            v: 1,
            id: format!("evt_{session}_{seq}"),
            seq,
            ts: "2026-01-01T00:00:00Z".into(),
            session_id: session.into(),
            parent_id: None,
            kind: kind.into(),
            data,
        };
        serde_json::to_string(&ev).unwrap()
    }

    /// Write a session event log from full Event lines.
    fn write_session(dir: &Path, session: &str, lines: &[String]) -> SessionSource {
        let session_dir = dir.join(session);
        std::fs::create_dir_all(&session_dir).unwrap();
        let path = session_dir.join("events.jsonl");
        let mut content = lines.join("\n");
        content.push('\n');
        std::fs::write(&path, content).unwrap();
        SessionSource { session_id: session.to_string(), events_path: path }
    }

    #[test]
    fn committed_end_handles_prefixes_and_inconsistencies() {
        let mut postings = BTreeMap::new();
        postings.insert("x".to_string(), vec![]);
        let c1 = Chunk {
            cursor_after: 10,
            docs: vec![ChunkDoc { seq: 1, field: Field::User, kind: "user".into(), char_len: 1, truncated: false }],
            postings: postings.clone(),
        };
        let c2 = Chunk { cursor_after: 20, docs: vec![], postings };
        let mut bytes = encode_frame(&c1).unwrap();
        let e1 = bytes.len() as u64;
        bytes.extend_from_slice(&encode_frame(&c2).unwrap());
        let seg = read_segment_from(&bytes);
        assert_eq!(committed_end(&seg, 0), Some(0));
        assert_eq!(committed_end(&seg, 1), Some(e1));
        assert_eq!(committed_end(&seg, 2), None, "more docs than chunks");
        // Split chunk that crosses the committed boundary -> rebuild signal.
        let mut big = c1.clone();
        big.docs.push(ChunkDoc { seq: 2, field: Field::User, kind: "user".into(), char_len: 1, truncated: false });
        let seg_big = read_segment_from(&encode_frame(&big).unwrap());
        assert_eq!(committed_end(&seg_big, 1), None, "a 2-doc chunk cannot satisfy a 1-doc commit");
        assert_eq!(committed_end(&seg_big, 2), Some(seg_big.ends[0]));
        assert_eq!(committed_end(&read_segment_from(&[]), 0), Some(0));
    }

    #[test]
    fn build_chunk_deduplicates_and_sorts_posting_doc_ids() {
        let docs = vec![
            (Doc { seq: 1, field: Field::User, kind: "user".into(), text: "cache cache cache cache layer".into() }, false),
            (Doc { seq: 2, field: Field::User, kind: "user".into(), text: "cache cache layer".into() }, false),
        ];
        let chunk = build_chunk(10, 100, &docs);
        assert!(chunk.postings.values().all(|ids| ids.windows(2).all(|pair| pair[0] < pair[1])), "postings must be strictly increasing");
        assert_eq!(postings_docs(&[chunk], "w:cache").len(), 2);
    }

    fn read_segment_from(bytes: &[u8]) -> SegmentRead {
        let dir = tmp("segbytes");
        let p = dir.join("s.bin");
        std::fs::write(&p, bytes).unwrap();
        let out = read_segment(&p).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    #[test]
    fn torn_segment_tail_is_tolerated_by_search_and_truncated_on_next_sync() {
        let root = tmp("torn");
        let events_dir = root.join("sessions");
        let index_dir = root.join("index");
        let lines1 = vec![
            ev_line("ses_t", 1, "message/user", json!({"content": "needle alpha"})),
            ev_line("ses_t", 2, "message/assistant", json!({"blocks": [{"type": "text", "text": "needle beta"}]})),
        ];
        let src = write_session(&events_dir, "ses_t", &lines1);
        let idx = SessionSearch::open(&index_dir).unwrap();
        let stats = idx.sync(std::slice::from_ref(&src)).unwrap();
        assert_eq!(stats.sessions_rebuilt, 1);
        assert!(stats.bytes_written > 0);

        // Search works before corruption. (Title doc derived from the first
        // user message also contains "needle": title + user + assistant = 3.)
        let frames = idx.search_blocking(&SearchRequest::new("needle"), std::slice::from_ref(&src)).unwrap();
        let hits = first_hits(&frames);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].match_count, 3);

        // Append garbage to the segment (simulates a torn write).
        let seg_path = index_dir.join(segment_file_name("ses_t"));
        {
            let mut f = OpenOptions::new().append(true).open(&seg_path).unwrap();
            f.write_all(&[0xAA, 0xBB, 0xCC, 0xDD, 0x01]).unwrap();
        }
        // Search still uses the valid prefix (no scan fallback needed).
        let frames = idx.search_blocking(&SearchRequest::new("needle"), std::slice::from_ref(&src)).unwrap();
        assert_eq!(first_hits(&frames).len(), 1);

        // Appending a new event makes the next sync truncate the torn tail and
        // append a fresh chunk after it.
        let mut lines = lines1.clone();
        lines.push(ev_line("ses_t", 3, "message/user", json!({"content": "needle gamma"})));
        {
            let mut f = OpenOptions::new().append(true).open(&src.events_path).unwrap();
            f.write_all(format!("{}\n", lines[2]).as_bytes()).unwrap();
        }
        let stats = idx.sync(std::slice::from_ref(&src)).unwrap();
        assert_eq!(stats.sessions_updated, 1);
        assert_eq!(stats.sessions_rebuilt, 0);
        let frames = idx.search_blocking(&SearchRequest::new("needle"), std::slice::from_ref(&src)).unwrap();
        let hits = first_hits(&frames);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].match_count, 4, "all four docs searchable after torn-tail truncation");
        // Segment length is back to a clean frame boundary (no garbage left).
        let seg = read_segment(&seg_path).unwrap();
        assert!(!seg.torn);
        assert_eq!(seg.total_docs, 4);
        assert_eq!(seg.chunks.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn truncated_doc_flag_is_recorded_in_chunk_metadata() {
        let root = tmp("truncflag");
        let events_dir = root.join("sessions");
        let index_dir = root.join("index");
        let big = "字".repeat(crate::extract::DOC_MAX_CHARS + 10);
        let src = write_session(&events_dir, "ses_big", &[ev_line("ses_big", 1, "message/user", json!({"content": big}))]);
        let idx = SessionSearch::open(&index_dir).unwrap();
        idx.sync(std::slice::from_ref(&src)).unwrap();
        let seg = read_segment(&index_dir.join(segment_file_name("ses_big"))).unwrap();
        let docs: Vec<&ChunkDoc> = seg.chunks.iter().flat_map(|c| c.docs.iter()).collect();
        let user = docs.iter().find(|d| d.field == Field::User).unwrap();
        assert_eq!(user.char_len as usize, crate::extract::DOC_MAX_CHARS);
        assert!(user.truncated);
        let title = docs.iter().find(|d| d.field == Field::Title).unwrap();
        assert_eq!(title.char_len as usize, crate::extract::TITLE_MAX_CHARS);
        assert!(!title.truncated);
        // The index never stores doc text: a known payload phrase is absent
        // (frames have binary length/CRC headers, so decode lossily).
        let raw = String::from_utf8_lossy(&std::fs::read(index_dir.join(segment_file_name("ses_big"))).unwrap()).into_owned();
        assert!(!raw.contains("\"content\""));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// INV-B-14: a corrupt segment whose event log is unchanged must be
    /// detected and rebuilt by `sync` (previously the size/mtime fast path
    /// returned Ok forever and search fell back to a full scan).
    #[test]
    fn regression_inv_b14_corrupt_segment_with_unchanged_log_is_healed_by_sync() {
        let root = tmp("inv_b14");
        let events_dir = root.join("sessions");
        let index_dir = root.join("index");
        let lines = vec![
            ev_line("ses_h", 1, "message/user", json!({"content": "needle alpha"})),
            ev_line("ses_h", 2, "message/assistant", json!({"blocks": [{"type": "text", "text": "needle beta"}]})),
        ];
        let src = write_session(&events_dir, "ses_h", &lines);
        let idx = SessionSearch::open(&index_dir).unwrap();
        idx.sync(std::slice::from_ref(&src)).unwrap();
        let seg_path = index_dir.join(segment_file_name("ses_h"));
        let original = std::fs::read(&seg_path).unwrap();
        assert!(original.len() > 16, "segment has a frame");
        // Flip a byte inside the frame payload (CRC mismatch) without touching
        // the event log, so its size and mtime are unchanged.
        let mut corrupt = original.clone();
        let mid = 8 + (corrupt.len() - 8) / 2;
        corrupt[mid] ^= 0xFF;
        std::fs::write(&seg_path, &corrupt).unwrap();
        // Search results stay correct via the full-scan fallback.
        let frames = idx.search_blocking(&SearchRequest::new("needle"), std::slice::from_ref(&src)).unwrap();
        assert_eq!(first_hits(&frames).len(), 1);
        // A sync with an unchanged event log must detect the inconsistency and
        // rebuild the segment.
        let stats = idx.sync(std::slice::from_ref(&src)).unwrap();
        assert_eq!(stats.sessions_rebuilt, 1, "corrupt segment must be rebuilt even when log size/mtime are unchanged");
        let healed = std::fs::read(&seg_path).unwrap();
        assert_eq!(healed, original, "rebuilt segment is byte-identical to the healthy one");
        let seg = read_segment(&seg_path).unwrap();
        assert!(!seg.torn);
        assert_eq!(seg.total_docs, 3);
        // Idempotent: the next sync with no changes is a no-op.
        let stats = idx.sync(std::slice::from_ref(&src)).unwrap();
        assert_eq!(stats.sessions_rebuilt, 0);
        assert_eq!(stats.sessions_updated, 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn first_hits(frames: &[SearchFrame]) -> Vec<crate::types::SessionHit> {
        let mut out = Vec::new();
        for f in frames {
            if let SearchFrame::SessionHits { hits, .. } = f {
                out.extend(hits.iter().cloned());
            }
        }
        out
    }

    /// INV-B-36: incremental sync keeps `cursor` monotonic and pinned to the
    /// last complete newline, is idempotent, and ends in the same state as a
    /// fresh index (docs count and search hits == scan fallback).
    mod inv_b36_sync_props {
        use super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 12, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            #[test]
            fn prop_inv_b36_sync_cursor_monotonic_idempotent_and_fresh_equal(
                event_kinds in prop::collection::vec(any::<u8>(), 1..10),
                cut in prop::collection::vec(any::<u8>(), 1..5),
            ) {
                let root = tmp("inv_b36_sync");
                let events_dir = root.join("sessions");
                let index_dir = root.join("index");
                let session_dir = events_dir.join("ses_p");
                std::fs::create_dir_all(&session_dir).unwrap();
                let events_path = session_dir.join("events.jsonl");
                std::fs::write(&events_path, b"").unwrap();
                let src = SessionSource { session_id: "ses_p".to_string(), events_path: events_path.clone() };
                let idx = SessionSearch::open(&index_dir).unwrap();

                let all_lines: Vec<String> = event_kinds
                    .iter()
                    .enumerate()
                    .map(|(i, k)| match k % 3 {
                        0 => ev_line("ses_p", i as u64 + 1, "message/user", json!({"content": format!("needle alpha {i}")})),
                        1 => ev_line("ses_p", i as u64 + 1, "message/assistant", json!({"blocks": [{"type": "text", "text": format!("needle beta {i}")}]})),
                        _ => ev_line("ses_p", i as u64 + 1, "tool/result", json!({"content": format!("other {i}")})),
                    })
                    .collect();

                let mut last_cursor = 0u64;
                let mut next_line = 0usize;
                let mut expected_cursor = 0u64;
                for step in 0..=cut.len() {
                    let take = cut.get(step).map(|c| (*c as usize) % 3).unwrap_or(0);
                    let end = (next_line + take).min(all_lines.len());
                    if end > next_line {
                        let mut add = String::new();
                        for line in &all_lines[next_line..end] {
                            add.push_str(line);
                            add.push('\n');
                        }
                        expected_cursor += add.len() as u64;
                        let mut f = OpenOptions::new().append(true).open(&events_path).unwrap();
                        f.write_all(add.as_bytes()).unwrap();
                        drop(f);
                        next_line = end;
                    }
                    // On odd steps append a torn (half-written, no newline) copy
                    // of the next event line, then truncate it after syncing.
                    let torn_len: u64 = if step % 2 == 1 && next_line < all_lines.len() {
                        let half: String = all_lines[next_line].chars().take(all_lines[next_line].chars().count() / 2).collect();
                        let mut f = OpenOptions::new().append(true).open(&events_path).unwrap();
                        f.write_all(half.as_bytes()).unwrap();
                        half.len() as u64
                    } else {
                        0
                    };
                    idx.sync(std::slice::from_ref(&src)).unwrap();
                    let m = load_manifest(&index_dir);
                    let e = m.sessions.get("ses_p").expect("manifest entry present");
                    prop_assert!(e.cursor >= last_cursor, "cursor must be monotonic");
                    prop_assert_eq!(e.cursor, expected_cursor, "cursor stops at the last complete newline");
                    last_cursor = e.cursor;

                    // Idempotent: an immediate second sync changes nothing.
                    let stats2 = idx.sync(std::slice::from_ref(&src)).unwrap();
                    prop_assert_eq!(stats2.sessions_updated, 0, "idempotent sync must not update");
                    prop_assert_eq!(stats2.sessions_rebuilt, 0, "idempotent sync must not rebuild");
                    prop_assert_eq!(stats2.sessions_removed, 0);
                    prop_assert_eq!(stats2.bytes_written, 0, "idempotent sync writes nothing");

                    if torn_len > 0 {
                        let f = OpenOptions::new().write(true).open(&events_path).unwrap();
                        f.set_len(expected_cursor).unwrap();
                    }
                }
                if next_line < all_lines.len() {
                    let mut add = String::new();
                    for line in &all_lines[next_line..] {
                        add.push_str(line);
                        add.push('\n');
                    }
                    expected_cursor += add.len() as u64;
                    let mut f = OpenOptions::new().append(true).open(&events_path).unwrap();
                    f.write_all(add.as_bytes()).unwrap();
                    drop(f);
                    idx.sync(std::slice::from_ref(&src)).unwrap();
                }
                // Fresh index from the same final log must agree.
                let fresh = SessionSearch::open(root.join("index_fresh")).unwrap();
                let fresh_stats = fresh.sync(std::slice::from_ref(&src)).unwrap();
                let m_inc = load_manifest(&index_dir);
                let inc_entry = m_inc.sessions.get("ses_p").unwrap();
                prop_assert_eq!(inc_entry.cursor, expected_cursor);
                prop_assert_eq!(inc_entry.docs, fresh_stats.docs_total);
                let req = SearchRequest::new("needle");
                let inc_hits = first_hits(&idx.search_blocking(&req, std::slice::from_ref(&src)).unwrap());
                let fresh_hits = first_hits(&fresh.search_blocking(&req, std::slice::from_ref(&src)).unwrap());
                prop_assert_eq!(inc_hits.len(), fresh_hits.len());
                if let (Some(a), Some(b)) = (inc_hits.first(), fresh_hits.first()) {
                    prop_assert_eq!(a.match_count, b.match_count);
                }
                // Indexed search agrees with the pure scan path.
                let mut scan_frames = Vec::new();
                crate::scan_search(std::slice::from_ref(&src), &req, &mut |f| scan_frames.push(f)).unwrap();
                let scan_hits = first_hits(&scan_frames);
                prop_assert_eq!(inc_hits.len(), scan_hits.len());
                if let (Some(a), Some(b)) = (inc_hits.first(), scan_hits.first()) {
                    prop_assert_eq!(a.match_count, b.match_count);
                }
                let _ = std::fs::remove_dir_all(&root);
            }
        }
    }
    #[test]
    fn single_char_candidates_cover_single_char_lexeme_and_containing_bigrams() {
        let docs = vec![
            (Doc { seq: 1, field: Field::User, kind: "user".into(), text: "alpha beta gamma".into() }, false),
            (Doc { seq: 2, field: Field::User, kind: "user".into(), text: "xyz".into() }, false),
            (Doc { seq: 3, field: Field::User, kind: "user".into(), text: "a".into() }, false),
            (Doc { seq: 4, field: Field::User, kind: "user".into(), text: "xay".into() }, false),
            (Doc { seq: 5, field: Field::User, kind: "user".into(), text: "zzz".into() }, false),
        ];
        let chunk = build_chunk(0, 100, &docs);
        assert!(chunk.postings.contains_key("w:a"), "single-char lexeme emits the whole-word key");
        assert!(!chunk.postings.keys().any(|k| k == "b:a"), "no bigram exists for a 1-char lexeme");
        // doc ids 0 (alpha), 2 (single-char 'a' via w:a), 3 (xay); docs 1 and 4 have no 'a'.
        let plan = [TokenPlan::for_token("a")];
        assert_eq!(candidate_docs(std::slice::from_ref(&chunk), &plan), vec![0, 2, 3]);
        // AND across a single-char plan and a word plan narrows to the doc with both.
        let plans = [TokenPlan::for_token("a"), TokenPlan::for_token("beta")];
        assert_eq!(candidate_docs(std::slice::from_ref(&chunk), &plans), vec![0]);

        // CJK: chars inside a longer lexeme (bigrams) and a 1-char lexeme (w:).
        let zh_docs = vec![
            (Doc { seq: 1, field: Field::User, kind: "user".into(), text: "全文搜索".into() }, false),
            (Doc { seq: 2, field: Field::User, kind: "user".into(), text: "搜".into() }, false),
            (Doc { seq: 3, field: Field::User, kind: "user".into(), text: "文字".into() }, false),
        ];
        let zh_chunk = build_chunk(0, 100, &zh_docs);
        assert_eq!(candidate_docs(std::slice::from_ref(&zh_chunk), &[TokenPlan::for_token("搜")]), vec![0, 1]);
        assert_eq!(candidate_docs(std::slice::from_ref(&zh_chunk), &[TokenPlan::for_token("文")]), vec![0, 2]);
    }
}
