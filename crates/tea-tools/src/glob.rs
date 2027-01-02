#![allow(clippy::missing_const_for_thread_local)]
use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use std::borrow::Cow;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

pub const WALK_SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".tea", ".venv", "__pycache__"];
const MAX_WALK_FILES: usize = 20_000;

pub struct GlobTool;

impl GlobTool {
    /// Implementation of the tool with an injectable walk cap (the public
    /// `execute` uses [`MAX_WALK_FILES`]; tests use a small cap).
    #[cfg(test)]
    async fn run(&self, call: &ToolCall, ctx: &ToolCtx, max_walk_files: usize) -> ToolResult {
        self.run_blocking(call, ctx, max_walk_files)
    }

    fn run_blocking(&self, call: &ToolCall, ctx: &ToolCtx, max_walk_files: usize) -> ToolResult {
        let Some(pattern) = arg_str(&call.arguments, "pattern") else {
            return missing_arg_error(&call.id, "glob", "pattern");
        };
        let base = arg_str(&call.arguments, "path").unwrap_or_else(|| ".".to_string());
        let max_results = call.arguments.get("max_results").and_then(|v| v.as_u64()).unwrap_or(200).clamp(1, 5000) as usize;
        let base_path = ctx.resolve(&base);
        let Ok(cwd_canon) = std::fs::canonicalize(ctx.cwd.as_path()) else {
            return ToolResult::error(&call.id, "workspace root is not accessible");
        };
        let Ok(base_canon) = std::fs::canonicalize(&base_path) else {
            return ToolResult::error(&call.id, format!("path not found: {base}"));
        };
        if ctx.workspace_contained && !base_canon.starts_with(&cwd_canon) {
            return ToolResult::error(&call.id, format!("path escapes workspace: {base}"));
        }
        let display_root = display_root(&cwd_canon, &base_canon);
        // Compile the pattern once for the whole walk (no per-path parsing).
        let compiled = Arc::new(CompiledGlob::compile(&pattern));
        let filter_compiled = Arc::clone(&compiled);
        let rel_root = display_root.to_path_buf();
        let (files, walk_truncated) = walk_filtered(&base_canon, max_walk_files, 500_000, move |full: &Path| {
            let rel = relative_display(&rel_root, full);
            filter_compiled.matches(&rel)
        });
        let mut matches: Vec<String> = Vec::new();
        for f in files {
            let rel = relative_display(display_root, &f);
            matches.push(rel);
        }
        matches.sort();
        matches.dedup();
        let total = matches.len();
        let truncated = total > max_results;
        matches.truncate(max_results);
        let mut out = if matches.is_empty() { format!("no files matched pattern `{pattern}` under {base}") } else { matches.join("\n") };
        if truncated {
            out.push_str(&format!("\n[truncated: showing {max_results} of {total} matches; narrow the pattern or path]"));
        }
        if walk_truncated {
            out.push_str(&format!("\n[walk truncated at {max_walk_files} files; results may be incomplete — narrow the path]"));
        }
        let mut r = ToolResult::ok(&call.id, out);
        r.truncated = truncated || walk_truncated;
        r
    }
}

#[async_trait]
impl Tool for GlobTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "glob".into(),
            description: "List files under the workspace matching a glob pattern (*, **, ?). Skips .git/target/node_modules/.tea. Prefer this over shell find/ls for locating files.".into(),
            schema: schema_object(
                json!({
                    "pattern": {"type": "string", "description": "glob pattern, e.g. **/*.rs or src/*.toml"},
                    "path": {"type": "string", "description": "base directory relative to workspace (default .)"},
                    "max_results": {"type": "integer", "description": "default 200, max 5000"}
                }),
                &["pattern"],
            ),
            read_only: true,
            parallel_safe: true,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let call = call.clone();
        let ctx = ctx.clone();
        let call_id = call.id.clone();
        match tokio::task::spawn_blocking(move || GlobTool.run_blocking(&call, &ctx, MAX_WALK_FILES)).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(&call_id, format!("glob task failed: {error}")),
        }
    }
}

pub(crate) fn walk_builder(root: &Path) -> ignore::WalkBuilder {
    let mut builder = ignore::WalkBuilder::new(root);
    builder.hidden(false).git_ignore(true).git_global(false).git_exclude(true).parents(true).ignore(true).require_git(false).follow_links(false).filter_entry(
        |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
            if is_dir {
                if let Some(name) = entry.file_name().to_str() {
                    return !WALK_SKIP_DIRS.contains(&name);
                }
            }
            true
        },
    );
    builder
}

struct WalkShared {
    out: Mutex<Vec<PathBuf>>,
    visited: AtomicUsize,
    limited: std::sync::atomic::AtomicBool,
}

/// Parallel `ignore` walker for predicate-filtered matches. It respects
/// `.gitignore` (even without `.git`), skips VCS/vendor dirs, never follows
/// symlinks, and applies `predicate` during traversal so nonmatching files do
/// not consume `match_cap`. Matching paths are collected up to `visited_cap`,
/// sorted, then truncated to `match_cap` so the returned subset is deterministic
/// regardless of worker scheduling.
fn walk_filtered<F>(root: &Path, match_cap: usize, visited_cap: usize, predicate: F) -> (Vec<PathBuf>, bool)
where
    F: Fn(&Path) -> bool + Send + Sync + 'static,
{
    let shared = Arc::new(WalkShared { out: Mutex::new(Vec::new()), visited: AtomicUsize::new(0), limited: std::sync::atomic::AtomicBool::new(false) });
    let predicate = Arc::new(predicate);
    let builder = walk_builder(root);
    builder.build_parallel().run(|| {
        let shared = shared.clone();
        let predicate = predicate.clone();
        Box::new(move |result| {
            let Ok(entry) = result else { return ignore::WalkState::Continue };
            let is_file = entry.file_type().map(|ft| ft.is_file()).unwrap_or(false);
            if !is_file {
                return ignore::WalkState::Continue;
            }
            let visited = shared.visited.fetch_add(1, Ordering::Relaxed) + 1;
            if visited > visited_cap {
                shared.limited.store(true, Ordering::Relaxed);
                return ignore::WalkState::Quit;
            }
            if !predicate(entry.path()) {
                return ignore::WalkState::Continue;
            }
            if let Ok(mut out) = shared.out.lock() {
                out.push(entry.path().to_path_buf());
            }
            ignore::WalkState::Continue
        })
    });
    let mut files = shared.out.lock().map(|mut guard| std::mem::take(&mut *guard)).unwrap_or_default();
    let visited_limited = shared.limited.load(Ordering::Relaxed);
    files.sort();
    let match_limited = files.len() > match_cap;
    files.truncate(match_cap);
    let limited = visited_limited || match_limited;
    (files, limited)
}

/// Deterministically walk files under `root`, skipping vendored/VCS/gitignored
/// dirs. Stops after visiting `max_files + 1` files so large trees are bounded.
///
/// Returns `(files, truncated)`: `files` holds at most `max_files` paths in
/// sorted order, and `truncated` is `true` only when the tree contains at
/// least one more file beyond the cap (i.e. the listing is incomplete).
pub fn walk_files(root: &Path, max_files: usize) -> (Vec<PathBuf>, bool) {
    let mut builder = walk_builder(root);
    builder.sort_by_file_name(|a, b| a.cmp(b));
    let mut out = Vec::new();
    let mut truncated = false;
    for entry in builder.build() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        if out.len() >= max_files {
            truncated = true;
            break;
        }
        out.push(entry.into_path());
    }
    out.sort();
    (out, truncated)
}

/// Path relative to the workspace root with forward slashes.
pub fn relative_display(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

/// Root used to display result paths: normally the workspace root, but when
/// the requested base lies outside it (FullAccess with containment disabled)
/// display relative to that base so match paths stay relative and usable. For
/// a single-file base (grep) display relative to its parent directory.
pub fn display_root<'a>(cwd_canon: &'a Path, base_canon: &'a Path) -> &'a Path {
    if base_canon.starts_with(cwd_canon) {
        cwd_canon
    } else if base_canon.is_file() {
        base_canon.parent().unwrap_or(base_canon)
    } else {
        base_canon
    }
}

// ------------------------------------------------------------------ compiled glob matcher

/// One `/`-separated pattern segment, compiled once.
#[derive(Debug, Clone)]
enum SegPat {
    /// `**`: matches zero or more whole path segments.
    DoubleStar,
    /// Literal segment without wildcards (fast equality compare).
    Literal(String),
    /// Segment with `*` / `?` wildcards (matched char-by-char, no allocation).
    Wildcard(String),
}

/// A glob pattern compiled once and matched against many paths with no
/// per-path heap allocations and linear (non-backtracking-exponential) time.
///
/// Semantics are identical to the historical recursive implementation:
/// `*` and `?` match within a segment (Unicode scalar values), `**` matches
/// zero or more whole segments, backslashes are normalized to `/`, leading
/// `./` and `/` are trimmed, and a pattern without `/` also matches the
/// basename at any depth.
#[derive(Debug, Clone)]
pub struct CompiledGlob {
    segs: Vec<SegPat>,
    /// Whole trimmed pattern for the basename fallback (only set when the
    /// pattern contains no `/`).
    basename: Option<SegPat>,
}

impl CompiledGlob {
    /// Compile `pattern` once for repeated [`CompiledGlob::matches`] calls.
    pub fn compile(pattern: &str) -> Self {
        let normalized = pattern.replace('\\', "/");
        let pat = normalized.trim_start_matches("./").trim_start_matches('/');
        let segs: Vec<SegPat> = pat.split('/').filter(|s| !s.is_empty()).map(compile_segment).collect();
        let basename = if pat.contains('/') { None } else { Some(compile_segment(pat)) };
        Self { segs, basename }
    }

    /// Whether `path` matches this pattern.
    pub fn matches(&self, path: &str) -> bool {
        // Backslashes are normalized to `/` without allocating for the common
        // already-forward-slash case.
        let norm: Cow<'_, str> = if path.contains('\\') { Cow::Owned(path.replace('\\', "/")) } else { Cow::Borrowed(path) };
        let p = norm.trim_start_matches("./").trim_start_matches('/');
        fn last_segment(p: &str) -> Option<&str> {
            let mut last: Option<&str> = None;
            let it = SegIter { rest: p };
            for seg in it {
                last = Some(seg);
            }
            last
        }
        // Fast paths for the overwhelmingly common pattern shapes:
        if self.basename.is_some() {
            // Pattern has no '/': `match_segments` only adds the single-segment
            // case, so the result is "the last path segment matches" (with the
            // empty-pattern / `**` edge cases handled exactly).
            return match self.segs.len() {
                0 => last_segment(p).is_none(),
                1 if matches!(self.segs[0], SegPat::DoubleStar) => true,
                1 => last_segment(p).map(|s| self.segs[0].matches(s)).unwrap_or(false),
                _ => {
                    let mut last: Option<&str> = None;
                    match_segments(&self.segs, p, &mut last) || (self.basename.as_ref().zip(last)).map(|(b, n)| b.matches(n)).unwrap_or(false)
                }
            };
        }
        if self.segs.len() == 2 && matches!(self.segs[0], SegPat::DoubleStar) {
            return match &self.segs[1] {
                // `**/**` matches every path (including the empty one).
                SegPat::DoubleStar => true,
                tail => last_segment(p).map(|s| tail.matches(s)).unwrap_or(false),
            };
        }
        let mut last: Option<&str> = None;
        if match_segments(&self.segs, p, &mut last) {
            return true;
        }
        if let (Some(base), Some(name)) = (&self.basename, last) {
            return base.matches(name);
        }
        false
    }

    /// Alias for [`CompiledGlob::matches`].
    pub fn is_match(&self, path: &str) -> bool {
        self.matches(path)
    }
}

fn compile_segment(seg: &str) -> SegPat {
    if seg == "**" {
        SegPat::DoubleStar
    } else if seg.as_bytes().iter().any(|&b| b == b'*' || b == b'?') {
        SegPat::Wildcard(seg.to_string())
    } else {
        SegPat::Literal(seg.to_string())
    }
}

impl SegPat {
    #[inline]
    fn matches(&self, s: &str) -> bool {
        match self {
            SegPat::DoubleStar => false, // handled by the segment DP
            SegPat::Literal(p) => p == s,
            SegPat::Wildcard(p) => match_segment_wild(p, s),
        }
    }
}

/// Iterator over the non-empty `/`-separated segments of a normalized path.
#[derive(Clone, Copy)]
struct SegIter<'a> {
    rest: &'a str,
}

impl<'a> Iterator for SegIter<'a> {
    type Item = &'a str;

    #[inline]
    fn next(&mut self) -> Option<&'a str> {
        loop {
            if self.rest.is_empty() {
                return None;
            }
            match self.rest.as_bytes().iter().position(|&b| b == b'/') {
                Some(i) => {
                    let seg = &self.rest[..i];
                    self.rest = &self.rest[i + 1..];
                    if !seg.is_empty() {
                        return Some(seg);
                    }
                }
                None => {
                    let seg = self.rest;
                    self.rest = "";
                    if !seg.is_empty() {
                        return Some(seg);
                    }
                }
            }
        }
    }
}

/// Segment-level `**` DP: bit `k` of `dp` = first `k` pattern segments match
/// the path prefix consumed so far. Linear in (pattern segments × path
/// segments); bit-parallel for the common case of < 64 pattern segments.
fn match_segments<'a>(segs: &[SegPat], path: &'a str, last_seg: &mut Option<&'a str>) -> bool {
    let m = segs.len();
    if m < 64 {
        let mut dp: u64 = 1;
        for k in 1..=m {
            if matches!(segs[k - 1], SegPat::DoubleStar) && (dp >> (k - 1)) & 1 == 1 {
                dp |= 1u64 << k;
            }
        }
        let it = SegIter { rest: path };
        for seg in it {
            *last_seg = Some(seg);
            let mut new: u64 = 0;
            let mut k = 1usize;
            while k <= m {
                let bit = match &segs[k - 1] {
                    SegPat::DoubleStar => ((new >> (k - 1)) & 1) | ((dp >> k) & 1),
                    pat => ((dp >> (k - 1)) & 1) & (pat.matches(seg) as u64),
                };
                new |= bit << k;
                k += 1;
            }
            dp = new;
        }
        return (dp >> m) & 1 == 1;
    }
    // Rare path for patterns with 64+ segments: bool-array DP.
    let mut dp = vec![false; m + 1];
    let mut new = vec![false; m + 1];
    dp[0] = true;
    for k in 1..=m {
        dp[k] = matches!(segs[k - 1], SegPat::DoubleStar) && dp[k - 1];
    }
    let it = SegIter { rest: path };
    for seg in it {
        *last_seg = Some(seg);
        new[0] = false;
        for k in 1..=m {
            new[k] = match &segs[k - 1] {
                SegPat::DoubleStar => new[k - 1] || dp[k],
                pat => dp[k - 1] && pat.matches(seg),
            };
        }
        dp.copy_from_slice(&new);
    }
    dp[m]
}

#[inline]
fn next_char(s: &str, i: usize) -> (char, usize) {
    let b = s.as_bytes()[i];
    if b < 0x80 {
        (b as char, i + 1)
    } else {
        let c = s[i..].chars().next().unwrap_or('\u{FFFD}');
        (c, i + c.len_utf8())
    }
}

/// Match one path segment against a pattern segment containing `*` (any run
/// of chars) and `?` (one char). Greedy with single-star backtrack, O(n·m)
/// worst case, no allocation; equivalent to the classic DP.
fn match_segment_wild(pattern: &str, text: &str) -> bool {
    let pb = pattern.as_bytes();
    let sb = text.as_bytes();
    let mut pi = 0usize;
    let mut si = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_si = 0usize;
    loop {
        if pi < pb.len() {
            let (pc, next_pi) = next_char(pattern, pi);
            if pc == '*' {
                // Collapse consecutive stars.
                let mut np = next_pi;
                while np < pb.len() && pb[np] == b'*' {
                    np += 1;
                }
                star_pi = Some(np);
                star_si = si;
                pi = np;
                continue;
            }
            if si < sb.len() {
                let (sc, next_si) = next_char(text, si);
                if pc == '?' || pc == sc {
                    pi = next_pi;
                    si = next_si;
                    continue;
                }
            }
        } else if si >= sb.len() {
            return true;
        }
        // Mismatch (or pattern ended with text remaining): let the last `*`
        // absorb one more character and retry.
        match star_pi {
            Some(sp) if si < sb.len() => {
                let (_, next_si) = next_char(text, star_si);
                star_si = next_si;
                si = next_si;
                pi = sp;
            }
            _ => return false,
        }
    }
}

const GLOB_CACHE_CAPACITY: usize = 16;

thread_local! {
    /// Per-thread cache of recently used compiled patterns. `glob_match` is a
    /// pure function of `(pattern, path)`, so caching compiled patterns is
    /// always valid; callers that match many paths against one pattern should
    /// compile once with [`CompiledGlob::compile`] instead.
    static GLOB_CACHE: RefCell<Vec<(String, Rc<CompiledGlob>)>> = const { RefCell::new(Vec::new()) };
    /// Most recently used pattern (one-entry fast path: no vector scan).
    static LAST_GLOB: RefCell<Option<(String, Rc<CompiledGlob>)>> = const { RefCell::new(None) };
}

/// Supports `*`, `?`, `**` across path segments. A pattern without `/` also
/// matches the basename at any depth (e.g. `*.rs`).
///
/// Compiles `pattern` once and caches it in a small per-thread table; hot
/// callers matching many paths against one pattern should call
/// [`CompiledGlob::compile`] directly.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let hit_last = LAST_GLOB.with(|last| {
        let cached = last.borrow();
        match cached.as_ref() {
            Some((p, compiled)) if p == pattern => Some(compiled.matches(path)),
            _ => None,
        }
    });
    if let Some(ok) = hit_last {
        return ok;
    }
    GLOB_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let (pstr, compiled) = match cache.iter().find(|(p, _)| p == pattern) {
            Some((p, c)) => (p.clone(), c.clone()),
            None => {
                let c = Rc::new(CompiledGlob::compile(pattern));
                let p = pattern.to_string();
                if cache.len() >= GLOB_CACHE_CAPACITY {
                    cache.remove(0);
                }
                cache.push((p.clone(), c.clone()));
                (p, c)
            }
        };
        let ok = compiled.matches(path);
        LAST_GLOB.with(|last| *last.borrow_mut() = Some((pstr, compiled)));
        ok
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_patterns() {
        assert!(glob_match("**/*.rs", "src/main.rs"));
        assert!(glob_match("**/*.rs", "main.rs"));
        assert!(!glob_match("**/*.rs", "src/main.ts"));
        assert!(glob_match("src/*.rs", "src/lib.rs"));
        assert!(!glob_match("src/*.rs", "src/a/lib.rs"));
        assert!(glob_match("*.rs", "src/a/lib.rs"));
        assert!(glob_match("a?c.txt", "abc.txt"));
        assert!(glob_match("src/**/test.rs", "src/a/b/test.rs"));
    }

    #[tokio::test]
    async fn glob_outside_workspace_only_when_not_contained() {
        let base = std::env::temp_dir().join(format!("tea_glob_outside_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ws = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(outside.join("sub")).unwrap();
        std::fs::write(outside.join("sub/note.rs"), "fn x() {}\n").unwrap();
        let call = ToolCall { id: "g-outside".into(), name: "glob".into(), arguments: json!({"pattern": "**/*.rs", "path": outside.to_string_lossy()}) };

        // Contained context (default) still refuses an outside base path.
        let contained = ToolCtx::new(&ws, ws.join("artifacts"));
        let r = GlobTool.execute(&call, &contained).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error, "{}", r.preview);
        assert!(r.preview.contains("path escapes workspace"), "{}", r.preview);

        // FullAccess context lists matches relative to the requested base.
        let mut free = ToolCtx::new(&ws, ws.join("artifacts"));
        free.workspace_contained = false;
        let r = GlobTool.execute(&call, &free).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("sub/note.rs"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn glob_tool_lists_and_restricts_workspace() {
        let dir = std::env::temp_dir().join(format!("tea_glob_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "").unwrap();
        std::fs::write(dir.join("README.md"), "hi").unwrap();
        std::fs::write(dir.join(".git/config"), "x").unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let call = ToolCall { id: "c1".into(), name: "glob".into(), arguments: json!({"pattern": "**/*.rs"}) };
        let r = GlobTool.execute(&call, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok);
        assert!(r.preview.contains("src/main.rs"));
        assert!(r.preview.contains("src/lib.rs"));
        assert!(!r.preview.contains("README.md"));
        let escape = ToolCall { id: "c2".into(), name: "glob".into(), arguments: json!({"pattern": "*.rs", "path": "../../"}) };
        let r = GlobTool.execute(&escape, &ctx).await;
        assert!(r.preview.contains("escapes workspace") || r.preview.contains("path not found"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn walk_files_reports_truncation_only_when_more_files_exist() {
        let dir = std::env::temp_dir().join(format!("tea_glob_walk_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "").unwrap();
        std::fs::write(dir.join("b.txt"), "").unwrap();
        std::fs::write(dir.join("sub/c.txt"), "").unwrap();

        // Cap above the file count: everything returned, not truncated.
        let (all, truncated) = walk_files(&dir, 10);
        assert_eq!(all.len(), 3, "{all:?}");
        assert!(!truncated);

        // Cap equal to the file count: still complete, so not truncated.
        let (exact, truncated) = walk_files(&dir, 3);
        assert_eq!(exact.len(), 3, "{exact:?}");
        assert!(!truncated, "exactly max_files files is not a truncated walk");
        let names: Vec<String> = exact.iter().map(|p| relative_display(&dir, p)).collect();
        assert_eq!(names, vec!["a.txt", "b.txt", "sub/c.txt"]);

        // Cap below the file count: capped, flagged, and still sorted.
        let (capped, truncated) = walk_files(&dir, 2);
        assert_eq!(capped.len(), 2, "{capped:?}");
        assert!(truncated);
        let names: Vec<String> = capped.iter().map(|p| relative_display(&dir, p)).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "capped results must still be deterministic");

        // Degenerate cap 0 with files present.
        let (none, truncated) = walk_files(&dir, 0);
        assert!(none.is_empty());
        assert!(truncated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn nonmatching_files_do_not_consume_walk_cap_and_gitignore_is_respected() {
        let dir = std::env::temp_dir().join(format!("tea_glob_gitignore_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::create_dir_all(dir.join("ignored_dir")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        // No `.git` directory: `.gitignore` must still apply.
        std::fs::write(dir.join(".gitignore"), "ignored_dir/\n").unwrap();
        for i in 0..40 {
            std::fs::write(dir.join("docs").join(format!("f{i:03}.txt")), "not rust").unwrap();
        }
        std::fs::write(dir.join("ignored_dir/secret.rs"), "fn secret() {}").unwrap();
        std::fs::write(dir.join("src/needle.rs"), "fn needle() {}").unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let call = ToolCall { id: "cap".into(), name: "glob".into(), arguments: json!({"pattern": "**/*.rs", "max_results": 50}) };
        let r = GlobTool.run(&call, &ctx, 5).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("src/needle.rs"), "target must be found beyond 40 nonmatching files: {}", r.preview);
        assert!(!r.preview.contains("secret.rs"), "gitignored directory must not be scanned: {}", r.preview);
        assert!(!r.truncated, "nonmatching .txt files must not trigger walk truncation: {}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn glob_reports_walk_truncation_and_match_cap() {
        let dir = std::env::temp_dir().join(format!("tea_glob_tool_walk_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "").unwrap();
        std::fs::write(dir.join("src/b.rs"), "").unwrap();
        std::fs::write(dir.join("src/c.rs"), "").unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let call = ToolCall { id: "c1".into(), name: "glob".into(), arguments: json!({"pattern": "**/*.rs"}) };

        // Generous walk cap: 3 files found, no truncation.
        let full = GlobTool.run(&call, &ctx, 100).await;
        assert_eq!(full.status, tea_protocol::ToolStatus::Ok, "{}", full.preview);
        assert!(!full.truncated, "{}", full.preview);
        assert!(!full.preview.contains("walk truncated"), "{}", full.preview);
        assert!(full.preview.contains("src/a.rs") && full.preview.contains("src/c.rs"), "{}", full.preview);

        // Walk cap below the file count: flagged even though the pattern
        // itself was not capped.
        let capped = GlobTool.run(&call, &ctx, 2).await;
        assert_eq!(capped.status, tea_protocol::ToolStatus::Ok, "{}", capped.preview);
        assert!(capped.truncated, "walk truncation must set ToolResult.truncated: {}", capped.preview);
        assert!(capped.preview.contains("walk truncated at 2 files"), "{}", capped.preview);
        assert!(capped.preview.contains("src/"), "files found before the cap are still listed: {}", capped.preview);

        // Pattern match cap still reported as before (independent of walk cap).
        let cap1 = ToolCall { id: "c2".into(), name: "glob".into(), arguments: json!({"pattern": "**/*.rs", "max_results": 1}) };
        let r = GlobTool.run(&cap1, &ctx, 100).await;
        assert!(r.truncated, "{}", r.preview);
        assert!(r.preview.contains("showing 1 of 3 matches"), "{}", r.preview);
        assert!(!r.preview.contains("walk truncated"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// Pre-optimization reference implementation (verbatim algorithm) used to
    /// prove `CompiledGlob`/`glob_match` are semantically identical.
    fn glob_match_reference(pattern: &str, path: &str) -> bool {
        fn match_segments(pat: &[&str], seg: &[&str]) -> bool {
            match (pat.first(), seg.first()) {
                (None, None) => true,
                (Some(&"**"), _) => match_segments(&pat[1..], seg) || (!seg.is_empty() && match_segments(pat, &seg[1..])),
                (Some(p), Some(s)) => match_segment(p, s) && match_segments(&pat[1..], &seg[1..]),
                _ => false,
            }
        }
        fn match_segment(p: &str, s: &str) -> bool {
            let p: Vec<char> = p.chars().collect();
            let s: Vec<char> = s.chars().collect();
            let (n, m) = (p.len(), s.len());
            let mut dp = vec![vec![false; m + 1]; n + 1];
            dp[0][0] = true;
            for i in 1..=n {
                if p[i - 1] == '*' {
                    dp[i][0] = dp[i - 1][0];
                }
                for j in 1..=m {
                    dp[i][j] = match p[i - 1] {
                        '*' => dp[i - 1][j] || dp[i][j - 1],
                        '?' => dp[i - 1][j - 1],
                        c => dp[i - 1][j - 1] && c == s[j - 1],
                    };
                }
            }
            dp[n][m]
        }
        let pattern = pattern.replace('\\', "/");
        let path = path.replace('\\', "/");
        let pat = pattern.trim_start_matches("./").trim_start_matches('/');
        let p = path.trim_start_matches("./").trim_start_matches('/');
        let pat_segs: Vec<&str> = pat.split('/').filter(|s| !s.is_empty()).collect();
        let path_segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
        if match_segments(&pat_segs, &path_segs) {
            return true;
        }
        if !pat.contains('/') {
            if let Some(name) = path_segs.last() {
                return match_segment(pat, name);
            }
        }
        false
    }

    #[test]
    fn compiled_glob_matches_reference_on_corpus_and_generated_patterns() {
        let patterns = [
            "**/*.rs",
            "src/*.rs",
            "*.rs",
            "src/**/test_*.rs",
            "a?c.txt",
            "",
            "/",
            "./",
            "**",
            "**/**",
            "a/**/b/**/c",
            "**/a/**",
            "src/",
            "src\\*.rs",
            "./src/*.rs",
            "a/*/b",
            "**/**/**/**/**/*.rs",
            "é?中*",
            "*.RS",
            "...",
            "**/../x",
            "a//b",
            "/a/b/",
            "?.txt",
            "***",
            "a**b",
            "*?*",
        ];
        let paths = [
            "src/main.rs",
            "main.rs",
            "src/a/test_x.rs",
            "src/test_a.rs",
            "abc.txt",
            "axc.txt",
            "a/b/c",
            "a/x/b/y/c",
            "é中中.txt",
            "src\\main.rs",
            "./src/main.rs",
            "/src/main.rs",
            "src//main.rs",
            "a/b",
            "",
            "/",
            "./",
            "a/b/c/d/e/f/g.rs",
            "SRC/main.RS",
            "src/module_1/test_1.rs",
            "x.rs",
            "foo/bar/x.rs",
            "中文/文件.rs",
            "a\\.rs",
            "..",
            "a/../x",
            "aabb",
            "a/bb",
            ".txt",
        ];
        for pat in patterns {
            for path in paths {
                let want = glob_match_reference(pat, path);
                assert_eq!(CompiledGlob::compile(pat).matches(path), want, "compiled mismatch pattern={pat:?} path={path:?}");
                assert_eq!(glob_match(pat, path), want, "glob_match mismatch pattern={pat:?} path={path:?}");
            }
        }
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = self.0;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^ (z >> 31)
            }
            fn below(&mut self, n: usize) -> usize {
                (self.next() % n as u64) as usize
            }
        }
        let mut rng = Rng(0x600D_5EED_1234_5678);
        let alpha: Vec<&str> = vec!["a", "b", "ab", "*", "?", "**", "/", "\\", ".", "./", "é", "中", "", "x", " ", "A"];
        let path_alpha: Vec<&str> = vec!["a", "b", "ab", "/", "\\", ".", "é", "中", "x", "", " ", "A", "src"];
        for _ in 0..3000 {
            let plen = 1 + rng.below(6);
            let mut pat = String::new();
            for _ in 0..plen {
                pat.push_str(alpha[rng.below(alpha.len())]);
            }
            let tlen = 1 + rng.below(6);
            let mut path = String::new();
            for _ in 0..tlen {
                path.push_str(path_alpha[rng.below(path_alpha.len())]);
            }
            let want = glob_match_reference(&pat, &path);
            assert_eq!(CompiledGlob::compile(&pat).matches(&path), want, "generated mismatch pattern={pat:?} path={path:?}");
            assert_eq!(glob_match(&pat, &path), want, "generated glob_match mismatch pattern={pat:?} path={path:?}");
        }
    }

    #[test]
    fn pathological_double_star_patterns_stay_linear() {
        // 14 `**` segments over a deep non-matching path: the recursive
        // backtracking algorithm explores C(depth+k, k) branches (~10^9 here);
        // the segment DP is O(k * depth).
        let pat = CompiledGlob::compile("**/**/**/**/**/**/**/**/**/**/**/**/**/**/*.rs");
        let path = (0..60).map(|i| format!("d{i}")).collect::<Vec<_>>().join("/") + "/file.txt";
        let t = std::time::Instant::now();
        for _ in 0..100 {
            assert!(!pat.matches(&path));
        }
        let elapsed = t.elapsed();
        assert!(elapsed.as_secs_f64() < 5.0, "pathological pattern took {elapsed:?} for 100 calls");
    }

    /// INV-B-06: glob/grep must not follow symlinks out of the workspace (or
    /// loop on a symlink cycle). Skipped when the host refuses symlink creation
    /// (e.g. unprivileged Windows).
    #[tokio::test]
    async fn regression_inv_b06_walk_and_grep_do_not_follow_symlinks() {
        let base = std::env::temp_dir().join(format!(
            "tea_glob_symlink_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let ws = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(ws.join("inside.txt"), "needle-inside\n").unwrap();
        std::fs::write(outside.join("secret.txt"), "needle-outside\n").unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(outside.as_path(), ws.join("outdir")).is_ok()
            && std::os::unix::fs::symlink(outside.join("secret.txt"), ws.join("link.txt")).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(outside.as_path(), ws.join("outdir")).is_ok()
            && std::os::windows::fs::symlink_file(outside.join("secret.txt"), ws.join("link.txt")).is_ok();
        #[cfg(not(any(unix, windows)))]
        let linked = false;
        if !linked {
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        // Self-referential loop: must not hang the walk either.
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(ws.as_path(), ws.join("loop"));
        let ctx = ToolCtx::new(&ws, ws.join("artifacts"));
        let g = GlobTool.execute(&ToolCall { id: "g".into(), name: "glob".into(), arguments: json!({"pattern": "**/*"}) }, &ctx).await;
        assert!(!g.status.is_error(), "{}", g.preview);
        assert!(g.preview.contains("inside.txt"), "{}", g.preview);
        assert!(!g.preview.contains("secret.txt"), "glob followed a symlink outside the workspace: {}", g.preview);
        let gr = crate::grep::GrepTool.execute(&ToolCall { id: "r".into(), name: "grep".into(), arguments: json!({"query": "needle"}) }, &ctx).await;
        assert!(!gr.status.is_error(), "{}", gr.preview);
        assert!(gr.preview.contains("needle-inside"), "{}", gr.preview);
        assert!(!gr.preview.contains("needle-outside"), "grep read a file through a symlink outside the workspace: {}", gr.preview);
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
#[path = "glob_props.rs"]
mod props;
