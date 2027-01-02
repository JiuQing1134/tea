//! Fast workspace file index + fuzzy path search + content search.
//!
//! Design goals (Everything / Telescope inspired):
//! - **Index once, search instantly**: `FileIndex` keeps only relative paths
//!   plus a parallel lowercase cache (two `Vec<String>`), so a query is a
//!   linear scan over pre-lowercased bytes with no regex compilation and no
//!   per-candidate allocation. Matched byte indices are computed only for the
//!   final top-N results (used by the UI to highlight characters).
//! - **Parallel walk, low memory**: uses the `ignore` crate's parallel walker
//!   with gitignore/hidden rules and a fixed skip list (`.git`, `node_modules`,
//!   `target`, `dist`, `.tea`, ...), capped at [`MAX_INDEXED_FILES`].
//! - **Auto refresh**: [`SharedIndex`] rebuilds the index outside the lock when
//!   it is older than [`REFRESH_INTERVAL`] (5 s) or empty.
//! - **Content search**: literal fast path via `memchr::memmem` for
//!   case-sensitive plain queries, and `regex::bytes` for everything else
//!   (case-insensitive plain or regex mode). Skips binary files and files over
//!   2 MiB; returns 1-based line/char-column and a trimmed preview.

use crate::normalize_rel_path;
use crate::text_file::{decode, is_binary};
use ignore::{WalkBuilder, WalkState};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Upper bound on files kept in one index (protects memory on huge trees).
pub const MAX_INDEXED_FILES: usize = 500_000;
/// Content search reads files up to this size only.
pub const MAX_CONTENT_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Preview lines are trimmed and capped to this many characters.
pub const PREVIEW_MAX_CHARS: usize = 240;
/// `SharedIndex` auto-refreshes when the snapshot is older than this.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Coalesce file-system events for this long before applying them.
pub const WATCH_DEBOUNCE: Duration = Duration::from_millis(250);

const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", "dist", ".tea", ".next", "vendor", "__pycache__", ".venv", "venv"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileMatch {
    /// Workspace-relative path with forward slashes.
    pub path: String,
    pub score: i64,
    /// Byte offsets into `path` of matched characters (always UTF-8 char
    /// boundaries for ASCII queries; empty for an empty query). Useful for
    /// highlighting the match in the UI.
    pub matched_indices: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContentMatch {
    pub path: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based character column of the match start.
    pub col: usize,
    /// Trimmed line text (capped to [`PREVIEW_MAX_CHARS`] characters).
    pub preview: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ContentSearchResult {
    pub matches: Vec<ContentMatch>,
    pub truncated: bool,
    pub files_scanned: usize,
}

/// True when a workspace-relative path lives under a skipped or hidden directory
/// (e.g. `.tea/...`, `node_modules/...`, `target/...`).
fn is_ignored_rel(rel: &str) -> bool {
    rel.split('/').any(|c| c.is_empty() || c.starts_with('.') || SKIP_DIRS.contains(&c))
}

fn want_entry(entry: &ignore::DirEntry) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
    if is_dir {
        let name = entry.file_name().to_string_lossy();
        return !SKIP_DIRS.contains(&name.as_ref());
    }
    true
}

fn build_walker(root: &Path) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder.hidden(true).git_ignore(true).git_global(false).git_exclude(true).parents(true).follow_links(false).filter_entry(want_entry);
    builder
}

/// Parallel workspace walk → sorted relative forward-slash file paths.
/// Returns `(files, truncated)`; stops at `cap` files when exceeded.
pub(crate) fn walk_files_capped(root: &Path, cap: usize) -> (Vec<String>, bool) {
    if !root.is_dir() {
        return (Vec::new(), false);
    }
    let collected: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let count = Arc::new(AtomicUsize::new(0));
    let truncated = Arc::new(AtomicBool::new(false));
    let root_owned = root.to_path_buf();
    let walker = build_walker(root);
    walker.build_parallel().run(|| {
        let collected = collected.clone();
        let count = count.clone();
        let truncated = truncated.clone();
        let root = root_owned.clone();
        Box::new(move |result| {
            let Ok(entry) = result else { return WalkState::Continue };
            let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
            if !is_file {
                return WalkState::Continue;
            }
            if count.load(Ordering::Relaxed) >= cap {
                truncated.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            if let Ok(rel) = entry.path().strip_prefix(&root) {
                let p = crate::normalize_rel_path(rel);
                if !p.is_empty() {
                    count.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut g) = collected.lock() {
                        g.push(p);
                    }
                }
            }
            WalkState::Continue
        })
    });
    let mut files =
        Arc::try_unwrap(collected).map(|m| m.into_inner().unwrap_or_default()).unwrap_or_else(|arc| arc.lock().map(|g| g.clone()).unwrap_or_default());
    files.sort();
    let trunc = truncated.load(Ordering::Relaxed);
    (files, trunc)
}

/// An immutable snapshot of the workspace file list plus a lowercase cache.
pub struct FileIndex {
    root: PathBuf,
    /// Sorted workspace-relative paths (forward slashes).
    files: Vec<String>,
    /// `to_lowercase()` of `files`, index-aligned.
    lowered: Vec<String>,
    built_at: Instant,
    gen: u64,
    truncated: bool,
}

impl FileIndex {
    /// Walk `root` (in parallel) and build a fresh snapshot.
    pub fn build(root: &Path) -> FileIndex {
        let (files, truncated) = walk_files_capped(root, MAX_INDEXED_FILES);
        let lowered: Vec<String> = files.iter().map(|s| s.to_lowercase()).collect();
        static GEN: AtomicUsize = AtomicUsize::new(0);
        FileIndex { root: root.to_path_buf(), files, lowered, built_at: Instant::now(), gen: GEN.fetch_add(1, Ordering::Relaxed) as u64 + 1, truncated }
    }

    pub fn refresh(&mut self) {
        *self = FileIndex::build(&self.root.clone());
    }

    /// Incrementally apply changed filesystem paths (from a watcher) without a
    /// full re-walk: existing files are inserted, missing paths are removed
    /// (including everything under a removed directory). Unknown/ignored paths
    /// are skipped. Keeps `files`/`lowered` sorted and bumps `gen` when changed.
    pub fn apply_changes(&mut self, changed: &[PathBuf]) {
        let mut dirty = false;
        for p in changed {
            let Ok(stripped) = p.strip_prefix(&self.root) else { continue };
            let rel = normalize_rel_path(stripped);
            if rel.is_empty() || is_ignored_rel(&rel) {
                continue;
            }
            if p.is_file() {
                if let Err(pos) = self.files.binary_search(&rel) {
                    self.files.insert(pos, rel.clone());
                    self.lowered.insert(pos, rel.to_lowercase());
                    dirty = true;
                }
            } else {
                if let Ok(pos) = self.files.binary_search(&rel) {
                    self.files.remove(pos);
                    self.lowered.remove(pos);
                    dirty = true;
                }
                let prefix = format!("{rel}/");
                let before = self.files.len();
                let mut i = 0;
                while i < self.files.len() {
                    if self.files[i].starts_with(&prefix) {
                        self.files.remove(i);
                        self.lowered.remove(i);
                    } else {
                        i += 1;
                    }
                }
                if self.files.len() != before {
                    dirty = true;
                }
            }
        }
        if dirty {
            self.built_at = Instant::now();
            self.gen += 1;
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn built_at(&self) -> Instant {
        self.built_at
    }

    pub fn gen(&self) -> u64 {
        self.gen
    }

    /// All indexed paths (sorted). Mainly for tests / callers that want to
    /// implement their own filtering.
    pub fn files(&self) -> &[String] {
        &self.files
    }

    /// Fuzzy-find files matching `query` (case-insensitive subsequence over
    /// the workspace-relative path, with basename matches ranked far above
    /// path matches). An empty query returns the first `limit` files.
    pub fn search(&self, query: &str, limit: usize) -> Vec<FileMatch> {
        let limit = limit.max(1);
        let q = query.trim();
        if q.is_empty() {
            return self.files.iter().take(limit).map(|p| FileMatch { path: p.clone(), score: 0, matched_indices: Vec::new() }).collect();
        }
        let q_lower = q.to_lowercase();
        let ascii = q_lower.is_ascii();
        let q_bytes = q_lower.as_bytes();
        let q_chars: Vec<char> = q_lower.chars().collect();

        // Pass 1: score only (no allocation per candidate).
        let mut scored: Vec<(i64, usize)> = Vec::new();
        for (i, lower) in self.lowered.iter().enumerate() {
            let score = if ascii { score_bytes(lower.as_bytes(), self.files[i].as_bytes(), q_bytes) } else { score_chars(lower, &self.files[i], &q_chars) };
            if let Some(s) = score {
                scored.push((s, i));
            }
        }
        // Highest score first, deterministic tie-break by path.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| self.files[a.1].cmp(&self.files[b.1])));
        scored.truncate(limit);

        // Pass 2: compute highlight indices only for the selected results.
        scored
            .into_iter()
            .map(|(score, i)| {
                let path = &self.files[i];
                let indices = if ascii && path.is_ascii() { match_indices_bytes(path, q_bytes) } else { match_indices_chars(path, &q_chars) };
                FileMatch { path: path.clone(), score, matched_indices: indices }
            })
            .collect()
    }
}

const SCORE_BASENAME: i64 = 1000;
const SCORE_MATCH: i64 = 16;
const SCORE_CONTIGUOUS: i64 = 24;
const SCORE_BOUNDARY: i64 = 18;
const SCORE_CAMEL: i64 = 12;
const SCORE_BASENAME_START: i64 = 20;
const SCORE_EXACT_BASENAME: i64 = 500;
const SCORE_PREFIX_BASENAME: i64 = 150;

#[inline]
fn is_boundary_byte(b: u8) -> bool {
    matches!(b, b'/' | b'\\' | b'_' | b'-' | b'.' | b' ' | b':')
}

/// Score an ASCII query against a lowercased path. `raw` is the original path
/// (used to detect camelCase boundaries). Returns `None` if `q` is not a
/// subsequence.
fn score_bytes(lower: &[u8], raw: &[u8], q: &[u8]) -> Option<i64> {
    if q.is_empty() {
        return Some(0);
    }
    let name_start = lower.iter().rposition(|&b| b == b'/').map(|p| p + 1).unwrap_or(0);
    let name = &lower[name_start..];
    // Lowercasing can change byte length (`İ` U+0130 -> `i` + U+0307), so byte
    // offsets computed on `lower` are not valid indices into `raw`. Only use
    // `raw` for camelCase boundary detection when both have the same length;
    // otherwise score against `lower` itself (no camel bonus, never panics).
    let raw_aligned: &[u8] = if raw.len() == lower.len() { raw } else { lower };
    let matched_in_name = subsequence_score(name, &raw_aligned[name_start..], q, true);
    let (base, score) = match matched_in_name {
        Some(s) => (SCORE_BASENAME, s),
        None => (0, subsequence_score(lower, raw_aligned, q, false)?),
    };
    let mut total = base + score;
    if name == q {
        total += SCORE_EXACT_BASENAME;
    } else if name.starts_with(q) {
        total += SCORE_PREFIX_BASENAME;
    }
    // Shorter paths win slightly when scores are otherwise equal.
    total -= (lower.len() as i64 / 16).min(40);
    Some(total)
}

/// Greedy subsequence scoring over bytes.
fn subsequence_score(hay: &[u8], raw: &[u8], q: &[u8], is_basename: bool) -> Option<i64> {
    let mut qi = 0usize;
    let mut prev: Option<usize> = None;
    let mut run = 0i64;
    let mut score = 0i64;
    let mut pos = 0usize;
    while qi < q.len() {
        let qb = q[qi];
        let mut found = None;
        while pos < hay.len() {
            if hay[pos] == qb {
                found = Some(pos);
                break;
            }
            pos += 1;
        }
        let p = found?;
        score += SCORE_MATCH;
        if let Some(pr) = prev {
            if p == pr + 1 {
                run += 1;
                score += SCORE_CONTIGUOUS + (run.min(5)) * 4;
            } else {
                run = 0;
                let gap = p - pr - 1;
                score -= (gap.min(8)) as i64;
            }
        } else if is_basename && p == 0 {
            score += SCORE_BASENAME_START;
        }
        if p == 0 || is_boundary_byte(hay[p - 1]) {
            score += SCORE_BOUNDARY;
        } else if raw.get(p).map(|b| b.is_ascii_uppercase()).unwrap_or(false) && hay[p].is_ascii_lowercase() {
            score += SCORE_CAMEL;
        }
        // Earlier first match is slightly better.
        if prev.is_none() {
            score -= (p as i64 / 4).min(12);
        }
        prev = Some(p);
        pos = p + 1;
        qi += 1;
    }
    Some(score)
}

/// Char-based scoring fallback for non-ASCII queries.
fn score_chars(lower: &str, raw: &str, q: &[char]) -> Option<i64> {
    if q.is_empty() {
        return Some(0);
    }
    let name_start = lower.rfind('/').map(|p| p + 1).unwrap_or(0);
    let lower_chars: Vec<char> = lower.chars().collect();
    let raw_chars: Vec<char> = raw.chars().collect();
    let name_char_start = lower[..name_start].chars().count();
    let name_chars = &lower_chars[name_char_start..];
    let raw_name = &raw_chars[name_char_start.min(raw_chars.len())..];
    let in_name = subsequence_score_chars(name_chars, raw_name, q, true);
    let (base, score) = match in_name {
        Some(s) => (SCORE_BASENAME, s),
        None => (0, subsequence_score_chars(&lower_chars, &raw_chars, q, false)?),
    };
    let mut total = base + score;
    if name_chars == q {
        total += SCORE_EXACT_BASENAME;
    } else if name_chars.starts_with(q) {
        total += SCORE_PREFIX_BASENAME;
    }
    total -= (lower_chars.len() as i64 / 16).min(40);
    Some(total)
}

fn subsequence_score_chars(hay: &[char], raw: &[char], q: &[char], is_basename: bool) -> Option<i64> {
    let mut qi = 0usize;
    let mut prev: Option<usize> = None;
    let mut run = 0i64;
    let mut score = 0i64;
    let mut pos = 0usize;
    while qi < q.len() {
        let qc = q[qi];
        let mut found = None;
        while pos < hay.len() {
            if hay[pos] == qc {
                found = Some(pos);
                break;
            }
            pos += 1;
        }
        let p = found?;
        score += SCORE_MATCH;
        if let Some(pr) = prev {
            if p == pr + 1 {
                run += 1;
                score += SCORE_CONTIGUOUS + (run.min(5)) * 4;
            } else {
                run = 0;
                score -= ((p - pr - 1).min(8)) as i64;
            }
        } else if is_basename && p == 0 {
            score += SCORE_BASENAME_START;
        }
        if p == 0 || matches!(hay[p - 1], '/' | '\\' | '_' | '-' | '.' | ' ' | ':') {
            score += SCORE_BOUNDARY;
        } else if raw.get(p).map(|c| c.is_uppercase()).unwrap_or(false) && hay[p].is_lowercase() {
            score += SCORE_CAMEL;
        }
        if prev.is_none() {
            score -= (p as i64 / 4).min(12);
        }
        prev = Some(p);
        pos = p + 1;
        qi += 1;
    }
    Some(score)
}

/// Byte offsets of a greedy ASCII subsequence match in `path`.
fn match_indices_bytes(path: &str, q: &[u8]) -> Vec<usize> {
    // Caller guarantees `path` is ASCII, so lowercase preserves byte indices.
    let lower = path.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    // Prefer a basename-only match if one exists (mirrors scoring).
    let name_start = bytes.iter().rposition(|&b| b == b'/').map(|p| p + 1).unwrap_or(0);
    let name = &bytes[name_start..];
    let mut name_out = Vec::with_capacity(q.len());
    let mut p = 0usize;
    for &qb in q {
        let mut found = None;
        while p < name.len() {
            if name[p] == qb {
                found = Some(p);
                break;
            }
            p += 1;
        }
        let Some(fp) = found else {
            name_out.clear();
            break;
        };
        name_out.push(name_start + fp);
        p = fp + 1;
    }
    if name_out.len() == q.len() {
        return name_out;
    }
    // Whole-path match.
    let mut out = Vec::with_capacity(q.len());
    let mut p = 0usize;
    for &qb in q {
        let mut found = None;
        while p < bytes.len() {
            if bytes[p] == qb {
                found = Some(p);
                break;
            }
            p += 1;
        }
        let Some(fp) = found else { return Vec::new() };
        out.push(fp);
        p = fp + 1;
    }
    out
}

/// Byte offsets of a greedy char subsequence match in `path`.
fn match_indices_chars(path: &str, q: &[char]) -> Vec<usize> {
    // Lowercase per char while keeping the original byte offset, so every
    // returned index is a valid char boundary in `path`.
    let mut lchars: Vec<(usize, char)> = Vec::new();
    for (b, c) in path.char_indices() {
        for lc in c.to_lowercase() {
            lchars.push((b, lc));
        }
    }
    let mut out = Vec::with_capacity(q.len());
    let mut pos = 0usize;
    for &qc in q {
        let mut found = None;
        while pos < lchars.len() {
            if lchars[pos].1 == qc {
                found = Some(pos);
                break;
            }
            pos += 1;
        }
        let Some(fp) = found else { return Vec::new() };
        out.push(lchars[fp].0);
        pos = fp + 1;
    }
    out
}

/// Search file contents under `root`.
///
/// - `regex = false` + `case_sensitive = true`: literal fast path via `memchr::memmem`.
/// - otherwise: `regex::bytes` (the query is escaped when `regex = false`),
///   case-insensitive when `case_sensitive = false`.
/// - Skips hidden/ignored dirs, binary files (NUL in the first 8 KiB) and
///   files larger than [`MAX_CONTENT_FILE_BYTES`].
/// - Collects at most `max_results` matches (0 → default 200, capped at 1000);
///   `truncated` is set when more matches exist.
pub fn search_content(root: &Path, query: &str, case_sensitive: bool, regex: bool, max_results: usize) -> Result<ContentSearchResult, String> {
    if query.trim().is_empty() {
        return Err("search query must not be empty".into());
    }
    let max_results = if max_results == 0 { 200 } else { max_results.min(1000) };
    let (files, _) = walk_files_capped(root, MAX_INDEXED_FILES);

    enum Engine {
        Literal(Box<memchr::memmem::Finder<'static>>),
        Regex(regex::bytes::Regex),
    }
    // Validates regex syntax up-front even when there are no files.
    let engine = if !regex && case_sensitive {
        Engine::Literal(Box::new(memchr::memmem::Finder::new(query.as_bytes()).into_owned()))
    } else {
        let pattern = if regex { query.to_string() } else { regex::escape(query) };
        let re = regex::bytes::RegexBuilder::new(&pattern)
            .case_insensitive(!case_sensitive)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| format!("invalid regex: {e}"))?;
        Engine::Regex(re)
    };

    let mut out = ContentSearchResult::default();
    for rel in &files {
        if out.matches.len() > max_results {
            out.truncated = true;
            break;
        }
        let full = root.join(rel);
        let Ok(meta) = std::fs::metadata(&full) else { continue };
        if !meta.is_file() || meta.len() > MAX_CONTENT_FILE_BYTES {
            continue;
        }
        let Ok(data) = std::fs::read(&full) else { continue };
        if is_binary(&data[..data.len().min(8192)]) {
            continue;
        }
        let data = decode(&data, None).map(|(text, _)| text.into_owned().into_bytes()).unwrap_or(data);
        out.files_scanned += 1;
        let mut offsets: Vec<usize> = Vec::new();
        let mut lengths: Vec<usize> = Vec::new();
        match &engine {
            Engine::Literal(finder) => {
                for m in finder.find_iter(&data) {
                    offsets.push(m);
                    lengths.push(query.len());
                    if out.matches.len() + offsets.len() > max_results + 1 {
                        break;
                    }
                }
            }
            Engine::Regex(re) => {
                for m in re.find_iter(&data) {
                    if m.start() == m.end() {
                        continue; // ignore empty matches
                    }
                    offsets.push(m.start());
                    lengths.push(m.end() - m.start());
                    if out.matches.len() + offsets.len() > max_results + 1 {
                        break;
                    }
                }
            }
        }
        if offsets.is_empty() {
            continue;
        }
        // Compute line/col/preview incrementally (matches are ascending).
        let mut line = 1usize;
        let mut line_start = 0usize;
        let mut cursor = 0usize;
        for (off, _len) in offsets.iter().zip(lengths.iter()) {
            let off = *off;
            while cursor < off {
                if data[cursor] == b'\n' {
                    line += 1;
                    line_start = cursor + 1;
                }
                cursor += 1;
            }
            let col = String::from_utf8_lossy(&data[line_start..off]).chars().count() + 1;
            let line_end = data[line_start..].iter().position(|&b| b == b'\n').map(|p| line_start + p).unwrap_or(data.len());
            let raw_line = &data[line_start..line_end];
            let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            let preview_full = String::from_utf8_lossy(raw_line).trim().to_string();
            let preview: String = preview_full.chars().take(PREVIEW_MAX_CHARS).collect();
            out.matches.push(ContentMatch { path: rel.clone(), line, col, preview });
            if out.matches.len() > max_results {
                out.truncated = true;
                break;
            }
        }
        if out.matches.len() > max_results {
            out.truncated = true;
            break;
        }
    }
    if out.matches.len() > max_results {
        out.matches.truncate(max_results);
        out.truncated = true;
    }
    Ok(out)
}

/// Thread-safe wrapper around [`FileIndex`] with periodic auto-refresh. The
/// index is rebuilt outside the write lock only when it is older than `ttl`
/// (or empty), so concurrent searches never block on a stale rebuild for long.
/// Handle to a running file-system watcher; the watcher thread stops when
/// this is dropped.
pub struct WatchHandle {
    stop: Arc<AtomicBool>,
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl WatchHandle {
    /// Construct a handle whose `stop` flag is shared with another watcher
    /// implementation (e.g. the symbol-index watcher).
    pub(crate) fn from_stop_flag(stop: Arc<AtomicBool>) -> Self {
        Self { stop }
    }
}

fn spawn_watch(root: PathBuf, inner: Arc<RwLock<FileIndex>>) -> Result<WatchHandle, String> {
    let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
    let mut watcher: RecommendedWatcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })
    .map_err(|e| format!("file watcher: {e}"))?;
    watcher.watch(&root, RecursiveMode::Recursive).map_err(|e| format!("watch {}: {e}", root.display()))?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    std::thread::Builder::new()
        .name("tea-index-watch".into())
        .spawn(move || {
            let _watcher = watcher; // keep alive until the thread ends
            let mut pending: Vec<PathBuf> = Vec::new();
            loop {
                if stop_thread.load(Ordering::SeqCst) {
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(Ok(ev)) => {
                        pending.extend(ev.paths);
                        // Coalesce the burst of events a single save produces.
                        while let Ok(Ok(more)) = rx.recv_timeout(WATCH_DEBOUNCE) {
                            pending.extend(more.paths);
                            if stop_thread.load(Ordering::SeqCst) {
                                break;
                            }
                        }
                    }
                    Ok(Err(_)) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if pending.is_empty() {
                            continue;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                if !pending.is_empty() && !stop_thread.load(Ordering::SeqCst) {
                    let batch = std::mem::take(&mut pending);
                    if let Ok(mut g) = inner.write() {
                        g.apply_changes(&batch);
                    }
                }
            }
        })
        .map_err(|e| format!("file watcher thread: {e}"))?;
    Ok(WatchHandle { stop })
}

pub struct SharedIndex {
    root: PathBuf,
    inner: Arc<RwLock<FileIndex>>,
    ttl: Duration,
    watch: Mutex<Option<WatchHandle>>,
}

impl SharedIndex {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let idx = FileIndex::build(&root);
        Self { root, inner: Arc::new(RwLock::new(idx)), ttl: REFRESH_INTERVAL, watch: Mutex::new(None) }
    }

    /// Create a shared index and immediately start watching for changes
    /// (falls back silently to TTL auto-refresh if the watcher cannot start).
    pub fn with_watch(root: impl Into<PathBuf>) -> Self {
        let s = Self::new(root);
        let _ = s.start_watch();
        s
    }

    /// Start the recursive file-system watcher (idempotent). Changes are
    /// coalesced for [`WATCH_DEBOUNCE`] and applied incrementally to the index;
    /// the TTL rebuild remains as a fallback.
    pub fn start_watch(&self) -> Result<(), String> {
        let mut g = self.watch.lock().unwrap();
        if g.is_some() {
            return Ok(());
        }
        let handle = spawn_watch(self.root.clone(), self.inner.clone())?;
        *g = Some(handle);
        Ok(())
    }

    pub fn is_watching(&self) -> bool {
        self.watch.lock().unwrap().is_some()
    }

    pub fn stop_watch(&self) {
        *self.watch.lock().unwrap() = None;
    }

    pub fn with_ttl(root: impl Into<PathBuf>, ttl: Duration) -> Self {
        let mut s = Self::new(root);
        s.ttl = ttl;
        s
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Rebuild the index if the snapshot is stale (older than TTL or empty).
    pub fn ensure_fresh(&self) -> bool {
        let (stale, before_gen) = {
            let g = self.inner.read().unwrap();
            (g.files.is_empty() || g.built_at.elapsed() >= self.ttl, g.gen)
        };
        if !stale {
            return false;
        }
        let fresh = FileIndex::build(&self.root);
        let mut g = self.inner.write().unwrap();
        // Another thread may have refreshed while we were building.
        if g.gen != before_gen {
            return false;
        }
        *g = fresh;
        true
    }

    pub fn search(&self, query: &str, limit: usize) -> (Vec<FileMatch>, usize) {
        self.ensure_fresh();
        let g = self.inner.read().unwrap();
        let matches = g.search(query, limit);
        (matches, g.file_count())
    }

    /// Force a synchronous rebuild; returns the new file count.
    pub fn refresh(&self) -> usize {
        let fresh = FileIndex::build(&self.root);
        let n = fresh.file_count();
        *self.inner.write().unwrap() = fresh;
        n
    }

    pub fn count(&self) -> usize {
        self.ensure_fresh();
        self.inner.read().unwrap().file_count()
    }

    pub fn snapshot(&self) -> (usize, Instant) {
        let g = self.inner.read().unwrap();
        (g.file_count(), g.built_at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_workspace_index_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    #[test]
    fn builds_index_skipping_ignored_and_hidden_dirs() {
        let root = tmp("build");
        write(&root, "src/main.rs", "fn main() {}\n");
        write(&root, "src/lib.rs", "pub fn lib() {}\n");
        write(&root, "README.md", "# demo\n");
        write(&root, "docs/Guide.md", "guide\n");
        write(&root, "node_modules/pkg/index.js", "x");
        write(&root, "target/debug/out.txt", "x");
        write(&root, "dist/bundle.js", "x");
        write(&root, ".tea/sessions/a/events.jsonl", "x");
        write(&root, ".hidden/secret.txt", "x");
        write(&root, ".git/config", "x");
        let idx = FileIndex::build(&root);
        let files = idx.files();
        assert_eq!(files, &vec!["README.md".to_string(), "docs/Guide.md".to_string(), "src/lib.rs".to_string(), "src/main.rs".to_string(),]);
        assert_eq!(idx.file_count(), 4);
        assert!(!idx.is_truncated());
        assert_eq!(idx.root(), root.as_path());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fuzzy_search_ranks_basename_matches_and_returns_indices() {
        let root = tmp("fuzzy");
        write(&root, "src/main.rs", "fn main() {}\n");
        write(&root, "src/main_helper.rs", "// helper\n");
        write(&root, "crates/core/src/lib.rs", "pub fn x() {}\n");
        write(&root, "README.md", "# readme\n");
        write(&root, "docs/Guide.md", "# guide\n");
        let idx = FileIndex::build(&root);

        let r = idx.search("main", 10);
        assert_eq!(r[0].path, "src/main.rs", "{r:?}");
        assert!(r.iter().any(|m| m.path == "src/main_helper.rs"));
        // Highlight indices point into the original path string.
        let m = r.iter().find(|m| m.path == "src/main.rs").unwrap();
        let chars: Vec<char> = m.path.chars().collect();
        let matched: String = m.matched_indices.iter().map(|&i| chars[i]).collect();
        assert_eq!(matched, "main");

        // Subsequence across directories.
        let r = idx.search("ccl", 10);
        assert!(r.iter().any(|m| m.path == "crates/core/src/lib.rs"), "{r:?}");

        // Case-insensitive basename match.
        let r = idx.search("README", 10);
        assert_eq!(r[0].path, "README.md");

        // Exact basename beats prefix and path-only matches.
        let r = idx.search("main.rs", 10);
        assert_eq!(r[0].path, "src/main.rs");
        assert!(r[0].matched_indices.len() == "main.rs".len());

        // Limit and empty query (sorted order).
        let all = idx.search("", 2);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].path, "README.md");
        assert!(all[0].matched_indices.is_empty());

        // Non-matching query → empty.
        assert!(idx.search("zzzzq", 10).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn non_ascii_query_and_paths_do_not_panic() {
        let root = tmp("unicode");
        write(&root, "文档/说明_笔记.md", "hello 世界\n");
        let idx = FileIndex::build(&root);
        let r = idx.search("笔记", 10);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].path, "文档/说明_笔记.md");
        // Indices are byte offsets at UTF-8 char boundaries.
        let matched: String = r[0]
            .matched_indices
            .iter()
            .map(|&i| {
                assert!(r[0].path.is_char_boundary(i));
                r[0].path[i..].chars().next().unwrap()
            })
            .collect();
        assert_eq!(matched, "笔记");
        assert_eq!(r[0].matched_indices, vec![r[0].path.find('笔').unwrap(), r[0].path.find('记').unwrap()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn refresh_picks_up_new_files() {
        let root = tmp("refresh");
        write(&root, "a.txt", "a");
        let mut idx = FileIndex::build(&root);
        assert_eq!(idx.file_count(), 1);
        write(&root, "b.txt", "b");
        idx.refresh();
        assert_eq!(idx.file_count(), 2);
        assert!(idx.search("b.txt", 5).iter().any(|m| m.path == "b.txt"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn content_search_looks_into_other_encodings() {
        let root = tmp("encodings");
        std::fs::write(root.join("old.c"), b"int a;\r\n// \xD6\xD0\xCE\xC4 total\r\n").unwrap();
        for query in ["total", "中文"] {
            let found = search_content(&root, query, true, false, 10).unwrap().matches;
            let col = if query == "total" { 7 } else { 4 };
            assert_eq!(found, vec![ContentMatch { path: "old.c".into(), line: 2, col, preview: "// 中文 total".into() }]);
        }
        assert_eq!(crate::symbols::extract_file_symbols(&root, "old.c").len(), crate::symbols::extract_symbols(Path::new("old.c"), "int a;\n").len());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn content_search_plain_case_and_regex() {
        let root = tmp("content");
        write(&root, "src/a.rs", "fn first() {}\n// TODO: fix the thing\nlet x = 1;\n");
        write(&root, "src/b.rs", "// todo: another one\nTODO again\n");
        write(&root, "bin.dat", "TODO\0binary");
        write(&root, "ignored/target/x.rs", "TODO");

        // Case-sensitive literal.
        let r = search_content(&root, "TODO", true, false, 100).unwrap();
        assert_eq!(r.matches.len(), 2, "{r:?}");
        assert_eq!(r.matches[0].path, "src/a.rs");
        assert_eq!(r.matches[0].line, 2);
        assert_eq!(r.matches[0].col, 4);
        assert!(r.matches[0].preview.contains("TODO: fix the thing"));
        assert!(!r.truncated);
        assert_eq!(r.files_scanned, 2);

        // Case-insensitive by default.
        let r = search_content(&root, "todo", false, false, 100).unwrap();
        assert_eq!(r.matches.len(), 3, "{r:?}");

        // Regex mode.
        let r = search_content(&root, r"fix\s+the\s+\w+", false, true, 100).unwrap();
        assert_eq!(r.matches.len(), 1);
        assert_eq!((r.matches[0].path.as_str(), r.matches[0].line), ("src/a.rs", 2));

        // Invalid regex is an error; empty query is an error.
        assert!(search_content(&root, "(", false, true, 10).is_err());
        assert!(search_content(&root, "  ", false, false, 10).is_err());

        // Truncation.
        let r = search_content(&root, "TODO", false, false, 2).unwrap();
        assert_eq!(r.matches.len(), 2);
        assert!(r.truncated);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_index_refreshes_explicitly_and_tracks_root() {
        let root = tmp("shared");
        write(&root, "one.txt", "alpha");
        let shared = SharedIndex::new(&root);
        let (m, n) = shared.search("one", 5);
        assert_eq!(n, 1);
        assert_eq!(m[0].path, "one.txt");
        write(&root, "two.txt", "beta");
        // Explicit refresh sees the new file (TTL not elapsed yet).
        assert_eq!(shared.refresh(), 2);
        let (m, n) = shared.search("two", 5);
        assert_eq!(n, 2);
        assert_eq!(m[0].path, "two.txt");
        assert_eq!(shared.count(), 2);
        assert_eq!(shared.root(), root.as_path());
        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn apply_changes_adds_removes_and_prunes_dirs_incrementally() {
        let root = tmp("apply");
        write(&root, "src/a.rs", "fn a() {}\n");
        write(&root, "src/b.rs", "fn b() {}\n");
        let mut idx = FileIndex::build(&root);
        assert_eq!(idx.file_count(), 2);
        let gen = idx.gen();
        // New file appears.
        write(&root, "docs/readme.md", "hi\n");
        idx.apply_changes(&[root.join("docs/readme.md")]);
        assert_eq!(idx.files(), &vec!["docs/readme.md".to_string(), "src/a.rs".to_string(), "src/b.rs".to_string()]);
        assert!(idx.gen() > gen);
        // Ignored / hidden paths are skipped.
        write(&root, "node_modules/x/index.js", "x");
        write(&root, ".hidden/secret.txt", "x");
        idx.apply_changes(&[root.join("node_modules/x/index.js"), root.join(".hidden/secret.txt")]);
        assert_eq!(idx.file_count(), 3);
        // Removing a directory prunes entries under it.
        std::fs::remove_dir_all(root.join("src")).unwrap();
        idx.apply_changes(&[root.join("src")]);
        assert_eq!(idx.files(), &vec!["docs/readme.md".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn watcher_applies_created_and_removed_files_without_ttl() {
        if cfg!(target_os = "macos") {
            // Hosted macOS runners do not deliver FSEvents notifications to `notify`; the
            // watcher path is covered on Windows/Linux and macOS reads use the 5 s TTL.
            eprintln!("skipping watcher test on macOS (FSEvents unavailable on hosted runners)");
            return;
        }
        let root = tmp("watch");
        write(&root, "src/main.rs", "fn main() {}\n");
        // Long TTL: only the watcher can make new files visible.
        let idx = SharedIndex::with_ttl(&root, Duration::from_secs(3600));
        if let Err(e) = idx.start_watch() {
            eprintln!("watcher unavailable, skipping: {e}");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        assert!(idx.is_watching());
        // macOS FSEvents can take a few seconds to start streaming / coalesce events on a
        // loaded host, so re-write the file periodically until the watcher sees it (real
        // builds rely on the TTL fallback or later events, not one write at t=0).
        let settle = if cfg!(target_os = "macos") { Duration::from_secs(15) } else { Duration::from_secs(4) };
        write(&root, "src/fresh_widget.rs", "pub fn fresh() {}\n");
        let deadline = Instant::now() + settle;
        let mut last_touch = Instant::now();
        let mut attempt = 0u32;
        loop {
            let (hits, _) = idx.search("fresh_widget", 5);
            if !hits.is_empty() {
                assert_eq!(hits[0].path, "src/fresh_widget.rs");
                break;
            }
            if Instant::now() >= deadline {
                idx.stop_watch();
                let _ = std::fs::remove_dir_all(&root);
                panic!("watcher did not pick up src/fresh_widget.rs in time");
            }
            if last_touch.elapsed() >= Duration::from_millis(400) {
                attempt += 1;
                write(&root, "src/fresh_widget.rs", &format!("pub fn fresh() {{}} // {attempt}\n"));
                last_touch = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::fs::remove_file(root.join("src/fresh_widget.rs")).unwrap();
        let deadline = Instant::now() + settle;
        let mut last_remove = Instant::now();
        loop {
            let (hits, _) = idx.search("fresh_widget", 5);
            if hits.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                idx.stop_watch();
                let _ = std::fs::remove_dir_all(&root);
                panic!("watcher did not drop removed file in time");
            }
            // If the delete event was coalesced away, recreate + delete to emit fresh events.
            if last_remove.elapsed() >= Duration::from_millis(800) && !root.join("src/fresh_widget.rs").exists() {
                write(&root, "src/fresh_widget.rs", "pub fn fresh() {}\n");
                let _ = std::fs::remove_file(root.join("src/fresh_widget.rs"));
                last_remove = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        idx.stop_watch();
        assert!(!idx.is_watching());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// INV-B-12: `score_bytes` must not index `raw` with byte offsets derived
    /// from the lowercased string when `to_lowercase()` changes byte length
    /// (`İ` U+0130 is 2 bytes -> `i` + U+0307 is 3 bytes).
    #[test]
    fn regression_inv_b12_search_handles_byte_expanding_lowercase() {
        // Direct scorer check: raw = "İİ/x" (6 bytes), lower = "i\u{307}i\u{307}/x" (8 bytes).
        let raw = "İİ/x";
        let lower = raw.to_lowercase();
        assert!(lower.len() > raw.len());
        assert!(score_bytes(lower.as_bytes(), raw.as_bytes(), b"a").is_none());
        assert!(score_bytes(lower.as_bytes(), raw.as_bytes(), b"x").is_some());

        // End-to-end FileIndex::search with an ASCII query used to panic:
        // `&raw[name_start..]` with name_start=7 > raw.len()=6.
        let root = tmp("inv_b12");
        std::fs::create_dir_all(root.join("İİ")).unwrap();
        std::fs::write(root.join("İİ").join("x"), "").unwrap();
        std::fs::write(root.join("plain.txt"), "").unwrap();
        let idx = FileIndex::build(&root);
        let hits = idx.search("a", 10);
        assert!(hits.len() <= 2);
        // Camel-case scoring on an aligned ASCII path still works.
        let ascii = idx.search("pt", 10);
        assert!(ascii.iter().any(|m| m.path == "plain.txt"), "{:?}", ascii.iter().map(|m| &m.path).collect::<Vec<_>>());
        let _ = std::fs::remove_dir_all(&root);
    }

    mod inv_b12_props {
        use super::super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            /// INV-B-12: scoring arbitrary Unicode paths with arbitrary Unicode
            /// queries never panics and returns highlight indices that are
            /// valid char boundaries of the path.
            #[test]
            fn prop_inv_b12_scoring_never_panics(
                path in prop::collection::vec(
                    prop_oneof![
                        Just('/'), Just('.'), Just('_'), Just('-'),
                        any::<char>(),
                    ],
                    0..16,
                ).prop_map(|v| v.into_iter().collect::<String>()),
                query in prop::collection::vec(any::<char>(), 0..5).prop_map(|v| v.into_iter().collect::<String>()),
            ) {
                let q = query.trim().to_lowercase();
                prop_assume!(!q.is_empty());
                let lower = path.to_lowercase();
                if q.is_ascii() {
                    let _ = score_bytes(lower.as_bytes(), path.as_bytes(), q.as_bytes());
                    if path.is_ascii() {
                        for i in match_indices_bytes(&path, q.as_bytes()) {
                            prop_assert!(i < path.len());
                        }
                    }
                } else {
                    let qc: Vec<char> = q.chars().collect();
                    let _ = score_chars(&lower, &path, &qc);
                }
                if !q.is_ascii() || !path.is_ascii() {
                    let qc: Vec<char> = q.chars().collect();
                    for i in match_indices_chars(&path, &qc) {
                        prop_assert!(i < path.len());
                        prop_assert!(path.is_char_boundary(i));
                    }
                }
            }
        }
    }
}
