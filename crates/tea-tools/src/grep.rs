use crate::glob::{display_root, relative_display, walk_files};
use crate::text_file::{decode, is_binary, Encoding};
use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use std::io::Read;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// How much of a file is looked at to tell whether it is binary.
const BINARY_CHECK_BYTES: u64 = 8192;
const MAX_LINE_CHARS: usize = 500;
const MAX_WALK_FILES: usize = 20_000;

pub struct GrepTool;

/// ASCII lowercase mapping used by the allocation-free case-insensitive
/// literal fast path (identical to `char::to_ascii_lowercase` per byte).
static ASCII_LOWER: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        t[i] = if i >= b'A' as usize && i <= b'Z' as usize { (i + 32) as u8 } else { i as u8 };
        i += 1;
    }
    t
};

/// How a grep query is matched against lines.
enum Matcher {
    /// Literal substring. Case-insensitive mode compares Unicode-lowercased
    /// text (with an ASCII fast path that is byte-identical for ASCII).
    Literal { needle: String, case_sensitive: bool },
    /// Regular expression in Rust `regex` syntax (linear-time engine).
    Regex(regex::Regex),
}

/// Allocation-free ASCII case-insensitive substring test. `needle` must
/// already be ASCII-lowercase (as produced by `str::to_lowercase` on an ASCII
/// query); for ASCII text this is identical to
/// `haystack.to_lowercase().contains(&needle)`.
fn ascii_ci_contains(haystack: &[u8], needle: &[u8]) -> bool {
    let n = needle.len();
    if n == 0 {
        return true;
    }
    if n > haystack.len() {
        return false;
    }
    let first = needle[0];
    let rest = &needle[1..];
    let last = haystack.len() - n;
    let mut i = 0usize;
    while i <= last {
        if ASCII_LOWER[haystack[i] as usize] == first && haystack[i + 1..i + n].iter().zip(rest).all(|(&b, &nb)| ASCII_LOWER[b as usize] == nb) {
            return true;
        }
        i += 1;
    }
    false
}

/// Approximate rarity score for a byte, used to anchor the case-insensitive
/// search on the rarest byte of the needle.
fn byte_rarity(b: u8) -> u8 {
    if !b.is_ascii_alphanumeric() {
        0
    } else if b.is_ascii_digit() {
        1
    } else {
        let l = b.to_ascii_lowercase();
        let rank = b"etaoinshrdlucmfwypvbgkjqxz".iter().position(|&c| c == l).unwrap_or(12) as u8;
        2 + rank
    }
}

/// Allocation-free ASCII case-insensitive substring search (needle must be
/// ASCII-lowercase). Anchors on the rarest needle byte and scans the haystack
/// 16 bytes at a time with SSE2 on x86_64, verifying each candidate in full.
fn find_ascii_ci(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let m = needle.len();
    if m == 0 {
        return Some(from);
    }
    let n = hay.len();
    if from + m > n {
        return None;
    }
    let mut anchor = 0usize;
    let mut best = 255u8;
    for (i, &b) in needle.iter().enumerate() {
        let r = byte_rarity(b);
        if r < best {
            best = r;
            anchor = i;
        }
    }
    let ab = needle[anchor];
    let ab_up = if ab.is_ascii_lowercase() { ab - 32 } else { ab };
    let mut i = from + anchor;
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is part of the x86_64 baseline target; loads stay within hay.
        unsafe {
            use core::arch::x86_64::*;
            let lo = _mm_set1_epi8(ab as i8);
            let up = _mm_set1_epi8(ab_up as i8);
            while i + 16 <= n {
                let v = _mm_loadu_si128(hay.as_ptr().add(i) as *const __m128i);
                let eq = if ab == ab_up { _mm_cmpeq_epi8(v, lo) } else { _mm_or_si128(_mm_cmpeq_epi8(v, lo), _mm_cmpeq_epi8(v, up)) };
                let mut bits = _mm_movemask_epi8(eq) as u32;
                while bits != 0 {
                    let q = i + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let start = q - anchor;
                    if candidate_ascii_ci(hay, needle, start) {
                        return Some(start);
                    }
                }
                i += 16;
            }
        }
    }
    while i < n {
        let b = hay[i];
        if (b == ab || b == ab_up) && candidate_ascii_ci(hay, needle, i - anchor) {
            return Some(i - anchor);
        }
        i += 1;
    }
    None
}

#[inline]
fn candidate_ascii_ci(hay: &[u8], needle: &[u8], start: usize) -> bool {
    let m = needle.len();
    if start + m > hay.len() {
        return false;
    }
    let mut j = 0usize;
    while j < m {
        if ASCII_LOWER[hay[start + j] as usize] != needle[j] {
            return false;
        }
        j += 1;
    }
    true
}

/// Count `\n` bytes in `bytes` (used for line numbers between matches):
/// SSE2 on x86_64, otherwise a byte loop.
#[inline]
fn count_newlines(bytes: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is part of the x86_64 baseline target.
        unsafe {
            use core::arch::x86_64::*;
            let nl = _mm_set1_epi8(b'\n' as i8);
            let n = bytes.len();
            let mut i = 0usize;
            let mut count = 0usize;
            while i + 16 <= n {
                let v = _mm_loadu_si128(bytes.as_ptr().add(i) as *const __m128i);
                let m = _mm_movemask_epi8(_mm_cmpeq_epi8(v, nl)) as u32;
                count += m.count_ones() as usize;
                i += 16;
            }
            while i < n {
                count += (bytes[i] == b'\n') as usize;
                i += 1;
            }
            count
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        bytes.iter().filter(|&&b| b == b'\n').count()
    }
}

/// Line text for the byte range `line_start..line_end`, stripping the `\r` of
/// a CRLF terminator exactly like `str::lines()` (a `\r` at EOF is kept).
fn line_text(content: &str, line_start: usize, nl: Option<usize>) -> &str {
    match nl {
        Some(nl) => {
            let line = &content[line_start..nl];
            line.strip_suffix('\r').unwrap_or(line)
        }
        None => &content[line_start..],
    }
}

/// Visit each matching line in `content` (0-based index, line text without the
/// line terminator). Stops and returns `true` as soon as `on_match` returns
/// `false`; returns `false` when the whole content was scanned.
fn scan_lines<F: FnMut(usize, &str) -> bool>(content: &str, matcher: &Matcher, mut on_match: F) -> bool {
    if content.is_empty() {
        // `str::lines()` yields nothing for empty input (not even one empty line).
        return false;
    }
    match matcher {
        Matcher::Regex(re) => {
            for (i, line) in content.lines().enumerate() {
                if re.is_match(line) && !on_match(i, line) {
                    return true;
                }
            }
            false
        }
        Matcher::Literal { needle, case_sensitive } => {
            // A needle containing a line terminator can never match a single
            // line (or must respect CRLF stripping): use the per-line path.
            if needle.contains(['\n', '\r']) {
                for (i, line) in content.lines().enumerate() {
                    let hit = if *case_sensitive { line.contains(needle.as_str()) } else { line.to_lowercase().contains(needle.as_str()) };
                    if hit && !on_match(i, line) {
                        return true;
                    }
                }
                return false;
            }
            let content_ascii = content.is_ascii();
            let needle_ascii = needle.is_ascii();
            if *case_sensitive || (content_ascii && needle_ascii) {
                // Whole-file, single-pass search. A needle without line
                // terminators cannot cross a line boundary; ASCII lowering is
                // offset-preserving and matches `str::to_lowercase` for ASCII.
                let len = content.len();
                let mut search_from = 0usize;
                let mut counted_to = 0usize;
                let mut line_idx = 0usize;
                loop {
                    let found = if *case_sensitive {
                        content[search_from..].find(needle.as_str()).map(|rel| search_from + rel)
                    } else {
                        find_ascii_ci(content.as_bytes(), needle.as_bytes(), search_from)
                    };
                    let Some(pos) = found else { return false };
                    line_idx += count_newlines(&content.as_bytes()[counted_to..pos]);
                    counted_to = pos;
                    let line_start = content[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
                    let nl = content[pos..].find('\n').map(|i| pos + i);
                    let line = line_text(content, line_start, nl);
                    if !on_match(line_idx, line) {
                        return true;
                    }
                    match nl {
                        Some(nl) => {
                            search_from = nl + 1;
                            if search_from >= len {
                                return false;
                            }
                        }
                        None => return false,
                    }
                }
            }
            if content_ascii && !needle_ascii {
                // ASCII text can never contain a non-ASCII lowered needle.
                return false;
            }
            // Non-ASCII content: ASCII lines use the allocation-free compare;
            // lines with non-ASCII characters use full Unicode `to_lowercase`
            // so exotic case mappings stay identical.
            for (i, line) in content.lines().enumerate() {
                let hit = if line.is_ascii() { ascii_ci_contains(line.as_bytes(), needle.as_bytes()) } else { line.to_lowercase().contains(needle.as_str()) };
                if hit && !on_match(i, line) {
                    return true;
                }
            }
            false
        }
    }
}

/// What a search found in one file.
#[derive(Default)]
struct Scanned {
    /// As `path:line: text`.
    matches: Vec<String>,
    /// The file has more matches than asked for.
    capped: bool,
    not_searched: Option<NotSearched>,
}

/// Why a file that seems to hold text was not searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotSearched {
    UnknownEncoding,
    TooLarge,
}

/// The text of a file, or why it is not searched. `None` if it is binary or
/// cannot be opened, which needs no mention.
fn searchable_text(path: &std::path::Path, named: Option<Encoding>) -> Option<Result<String, NotSearched>> {
    let too_large = std::fs::metadata(path).ok()?.len() > MAX_FILE_BYTES;
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(if too_large { BINARY_CHECK_BYTES } else { MAX_FILE_BYTES }).read_to_end(&mut bytes).ok()?;
    if !too_large {
        if let Ok((text, _)) = decode(&bytes, named) {
            return Some(Ok(text.into_owned()));
        }
    }
    bytes.truncate(BINARY_CHECK_BYTES as usize);
    (!is_binary(&bytes)).then_some(Err(if too_large { NotSearched::TooLarge } else { NotSearched::UnknownEncoding }))
}

/// Search one file for at most `max_matches` lines.
fn scan_file_bounded(f: &std::path::Path, named: Option<Encoding>, display_root: &std::path::Path, matcher: &Matcher, max_matches: usize) -> Scanned {
    let mut found = Scanned::default();
    let content = match searchable_text(f, named) {
        Some(Ok(content)) => content,
        Some(Err(why)) => {
            found.not_searched = Some(why);
            return found;
        }
        None => return found,
    };
    let rel = relative_display(display_root, f);
    scan_lines(&content, matcher, |i, line| {
        if found.matches.len() >= max_matches {
            found.capped = true;
            return false;
        }
        let snippet: String = line.chars().take(MAX_LINE_CHARS).collect();
        found.matches.push(format!("{rel}:{}: {snippet}", i + 1));
        true
    });
    found
}

impl GrepTool {
    /// Implementation of the tool with an injectable walk cap (the public
    /// `execute` uses [`MAX_WALK_FILES`]; tests use a small cap).
    fn run(&self, call: &ToolCall, ctx: &ToolCtx, max_walk_files: usize) -> ToolResult {
        let Some(query) = arg_str(&call.arguments, "query") else {
            return missing_arg_error(&call.id, "grep", "query");
        };
        if query.is_empty() {
            return ToolResult::error(&call.id, "query must not be empty");
        }
        let case_sensitive = call.arguments.get("case_sensitive").and_then(|v| v.as_bool()).unwrap_or(true);
        let regex_mode = call.arguments.get("regex").and_then(|v| v.as_bool()).unwrap_or(false);
        let matcher = if regex_mode {
            match regex::RegexBuilder::new(&query).case_insensitive(!case_sensitive).build() {
                Ok(re) => Matcher::Regex(re),
                Err(e) => {
                    return ToolResult::error(&call.id, format!("invalid regex `{query}`: {e}"));
                }
            }
        } else if case_sensitive {
            Matcher::Literal { needle: query.clone(), case_sensitive: true }
        } else {
            Matcher::Literal { needle: query.to_lowercase(), case_sensitive: false }
        };
        let max_matches = call.arguments.get("max_matches").and_then(|v| v.as_u64()).unwrap_or(100).clamp(1, 1000) as usize;
        let base = arg_str(&call.arguments, "path").unwrap_or_else(|| ".".to_string());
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

        let (mut scan_files, walk_truncated): (Vec<std::path::PathBuf>, bool) =
            if base_canon.is_file() { (vec![base_canon.clone()], false) } else { walk_files(&base_canon, max_walk_files) };
        let withheld = if ctx.workspace_contained { withhold_credentials(&mut scan_files, &cwd_canon, &base_canon) } else { Vec::new() };
        let named = ctx.ledger.lock().map(|ledger| ledger.named_encodings().clone()).unwrap_or_default();
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).clamp(1, 8);
        let chunk_size = if scan_files.is_empty() { 1 } else { scan_files.len().div_ceil(workers) };
        let scanned: Vec<(&std::path::PathBuf, Scanned)> = std::thread::scope(|scope| {
            let handles: Vec<_> = scan_files
                .chunks(chunk_size)
                .map(|chunk| {
                    let (matcher, named) = (&matcher, &named);
                    scope.spawn(move || {
                        chunk.iter().map(|f| (f, scan_file_bounded(f, named.get(f).copied(), display_root, matcher, max_matches))).collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        let not_searched =
            |why: NotSearched| scanned.iter().filter(|(_, found)| found.not_searched == Some(why)).map(|(f, _)| f.to_path_buf()).collect::<Vec<_>>();
        let (unknown, too_large) = (not_searched(NotSearched::UnknownEncoding), not_searched(NotSearched::TooLarge));
        let mut matches: Vec<String> = Vec::new();
        let mut hit_cap = false;
        for (_, found) in scanned {
            let room = max_matches.saturating_sub(matches.len());
            hit_cap = found.capped || found.matches.len() > room;
            matches.extend(found.matches.into_iter().take(room));
            if hit_cap {
                break;
            }
        }
        let mut out = if matches.is_empty() { format!("no matches for `{query}` under {base}") } else { matches.join("\n") };
        if hit_cap {
            out.push_str(&format!("\n[truncated: stopped at {max_matches} matches; narrow path or query]"));
        }
        if walk_truncated {
            out.push_str(&format!("\n[walk truncated at {max_walk_files} files; results may be incomplete — narrow path]"));
        }
        for (files, why, advice) in [
            (withheld, "may hold credentials", "pass one as `path` to ask for access"),
            (unknown, "encoding not recognised", "they may still hold text"),
            (too_large, "larger than 4 MB", "use a shell command for them"),
        ] {
            if !files.is_empty() {
                let names = files.iter().take(5).map(|f| relative_display(display_root, f)).collect::<Vec<_>>().join(", ");
                out.push_str(&format!("\n[not searched, {why}: {} file(s) such as {names}; {advice}]", files.len()));
            }
        }
        let mut r = ToolResult::ok(&call.id, out);
        r.truncated = hit_cap || walk_truncated;
        r
    }
}

/// Take files such as `.env` or `*.pem` out of a folder search. Opening them
/// needs an approval, which the user gave only if `base` itself is such a path.
fn withhold_credentials(files: &mut Vec<std::path::PathBuf>, workspace: &std::path::Path, base: &std::path::Path) -> Vec<std::path::PathBuf> {
    let secret = |path: &std::path::Path, root: &std::path::Path| {
        path.strip_prefix(root).is_ok_and(|rel| rel.components().any(|c| tea_policy::holds_credentials(&c.as_os_str().to_string_lossy())))
    };
    if secret(base, workspace) {
        return Vec::new();
    }
    let (withheld, searched) = std::mem::take(files).into_iter().partition(|file| secret(file, base));
    *files = searched;
    withheld
}

#[async_trait]
impl Tool for GrepTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "grep".into(),
            description: "Search file contents line by line. By default `query` is a literal string; pass `regex: true` to treat `query` as a regular expression (Rust regex syntax: \\d, \\w, (a|b), [..], ^, $, etc.; `case_sensitive` applies to both modes). Returns path:line: text, capped at 100 matches by default; lines truncated to 500 chars. Skips binary files and .git/target/node_modules/.tea.".into(),
            schema: schema_object(
                json!({
                    "query": {"type": "string", "description": "literal substring, or a regular expression when `regex` is true"},
                    "path": {"type": "string", "description": "file or directory relative to workspace (default .)"},
                    "case_sensitive": {"type": "boolean", "description": "default true"},
                    "regex": {"type": "boolean", "description": "treat `query` as a regular expression (default false: literal substring search)"},
                    "max_matches": {"type": "integer", "description": "default 100, max 1000"}
                }),
                &["query"],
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
        match tokio::task::spawn_blocking(move || GrepTool.run(&call, &ctx, MAX_WALK_FILES)).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(&call_id, format!("grep task failed: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn grep_outside_workspace_only_when_not_contained() {
        let base = std::env::temp_dir().join(format!("tea_grep_outside_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ws = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let file = outside.join("notes.txt");
        std::fs::write(&file, "needle here\n").unwrap();
        let file_call = ToolCall { id: "g-file".into(), name: "grep".into(), arguments: json!({"query": "needle", "path": file.to_string_lossy()}) };

        let contained = ToolCtx::new(&ws, ws.join("artifacts"));
        let r = GrepTool.execute(&file_call, &contained).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error, "{}", r.preview);
        assert!(r.preview.contains("path escapes workspace"), "{}", r.preview);

        // FullAccess context searches the outside file and displays it relative
        // to its parent directory.
        let mut free = ToolCtx::new(&ws, ws.join("artifacts"));
        free.workspace_contained = false;
        let r = GrepTool.execute(&file_call, &free).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("notes.txt:1: needle here"), "{}", r.preview);

        // Directory base outside the workspace also works and lists relative paths.
        let dir_call = ToolCall { id: "g-dir".into(), name: "grep".into(), arguments: json!({"query": "needle", "path": outside.to_string_lossy()}) };
        let r = GrepTool.execute(&dir_call, &free).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("notes.txt:1: needle here"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn folder_searches_leave_out_files_with_credentials() {
        let dir = std::env::temp_dir().join(format!("tea_grep_secrets_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("keys")).unwrap();
        for file in [".env", ".env.example", "keys/server.pem", "notes.txt"] {
            std::fs::write(dir.join(file), format!("TOKEN in {file}\n")).unwrap();
        }
        let grep = |path: &str| ToolCall { id: "g".into(), name: "grep".into(), arguments: json!({"query": "TOKEN", "path": path}) };
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let r = GrepTool.execute(&grep("."), &ctx).await;
        assert!(r.preview.contains("notes.txt:1") && r.preview.contains(".env.example:1"), "{}", r.preview);
        assert!(!r.preview.contains(".env:1") && !r.preview.contains("server.pem:1"), "{}", r.preview);
        assert!(r.preview.contains("2 file(s) such as .env, keys/server.pem"), "{}", r.preview);
        // Named directly, the policy has already asked; full access never does.
        let r = GrepTool.execute(&grep(".env"), &ctx).await;
        assert!(r.preview.contains(".env:1: TOKEN"), "{}", r.preview);
        let free = ToolCtx { workspace_contained: false, ..ctx };
        let r = GrepTool.execute(&grep("."), &free).await;
        assert!(r.preview.contains("keys/server.pem:1: TOKEN"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn greps_case_sensitivity_and_cap() {
        let dir = std::env::temp_dir().join(format!("tea_grep_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn Needle() {}\nlet x = 1;\nneedle again\n").unwrap();
        std::fs::write(dir.join("b.txt"), "nothing here\n").unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let call = ToolCall { id: "c1".into(), name: "grep".into(), arguments: json!({"query": "Needle"}) };
        let r = GrepTool.execute(&call, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok);
        assert!(r.preview.contains("src/a.rs:1"));
        assert!(!r.preview.contains("src/a.rs:3"));
        let ci = ToolCall { id: "c2".into(), name: "grep".into(), arguments: json!({"query": "needle", "case_sensitive": false}) };
        let r = GrepTool.execute(&ci, &ctx).await;
        assert!(r.preview.contains("src/a.rs:1") && r.preview.contains("src/a.rs:3"));
        let capped = ToolCall { id: "c3".into(), name: "grep".into(), arguments: json!({"query": "needle", "case_sensitive": false, "max_matches": 1}) };
        let r = GrepTool.execute(&capped, &ctx).await;
        assert!(r.truncated);
        assert!(r.preview.contains("stopped at 1 matches"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn grep_regex_mode_and_invalid_regex() {
        let dir = std::env::temp_dir().join(format!("tea_grep_regex_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn Needle() {}\nlet x = 1;\nfoo123bar\n").unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));

        // Default (literal) mode: regex metacharacters are plain text, no match.
        let lit = ToolCall { id: "c1".into(), name: "grep".into(), arguments: json!({"query": "foo\\d+bar"}) };
        let r = GrepTool.execute(&lit, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("no matches"), "{}", r.preview);
        assert!(!r.truncated);

        // Regex mode: \d+ matches the digits.
        let rx = ToolCall { id: "c2".into(), name: "grep".into(), arguments: json!({"query": "foo\\d+bar", "regex": true}) };
        let r = GrepTool.execute(&rx, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("src/a.rs:3"), "{}", r.preview);
        assert!(!r.preview.contains("src/a.rs:2"), "{}", r.preview);

        // case_sensitive=false applies to regex mode too.
        let rx_ci = ToolCall { id: "c3".into(), name: "grep".into(), arguments: json!({"query": "^FN\\s+needle", "regex": true, "case_sensitive": false}) };
        let r = GrepTool.execute(&rx_ci, &ctx).await;
        assert!(r.preview.contains("src/a.rs:1"), "{}", r.preview);

        // Regex mode respects max_matches.
        let rx_cap = ToolCall { id: "c4".into(), name: "grep".into(), arguments: json!({"query": "^(fn|let|foo)", "regex": true, "max_matches": 2}) };
        let r = GrepTool.execute(&rx_cap, &ctx).await;
        assert!(r.truncated, "{}", r.preview);
        assert!(r.preview.contains("stopped at 2 matches"), "{}", r.preview);

        // Invalid regex is a clear error, not a panic or a silent literal fallback.
        let bad = ToolCall { id: "c5".into(), name: "grep".into(), arguments: json!({"query": "foo(", "regex": true}) };
        let r = GrepTool.execute(&bad, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.contains("invalid regex"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn grep_reports_walk_truncation() {
        let dir = std::env::temp_dir().join(format!("tea_grep_walk_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(dir.join(name), format!("needle in {name}\n")).unwrap();
        }
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let call = ToolCall { id: "c1".into(), name: "grep".into(), arguments: json!({"query": "needle"}) };
        // Generous walk cap: all three files are searched, nothing truncated.
        let full = GrepTool.run(&call, &ctx, 100);
        assert_eq!(full.status, tea_protocol::ToolStatus::Ok, "{}", full.preview);
        assert!(!full.truncated, "{}", full.preview);
        assert!(!full.preview.contains("walk truncated"), "{}", full.preview);
        assert!(full.preview.contains("a.txt:1") && full.preview.contains("c.txt:1"), "{}", full.preview);

        // Walk cap below the file count: flag + notice surface the partial scan.
        let capped = GrepTool.run(&call, &ctx, 2);
        assert_eq!(capped.status, tea_protocol::ToolStatus::Ok, "{}", capped.preview);
        assert!(capped.truncated, "walk truncation must set ToolResult.truncated: {}", capped.preview);
        assert!(capped.preview.contains("walk truncated at 2 files"), "{}", capped.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "perf bench: run explicitly"]
    fn perf_bench_grep_case_insensitive_2mb() {
        use std::hint::black_box;
        use std::time::Instant;
        let dir = std::env::temp_dir().join(format!("tea_grep_bench_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut text = String::with_capacity(2 * 1024 * 1024 + 4096);
        let mut lines = 0usize;
        while lines < 50_000 {
            if lines.is_multiple_of(1000) {
                text.push_str(&format!("fn f_{lines:05}() {{ let x = NEEDLE_VALUE; }}\n"));
            } else {
                text.push_str(&format!("fn f_{lines:05}(c: &Ctx) -> Res {{ compute(c) }}\n"));
            }
            lines += 1;
        }
        std::fs::write(dir.join("big.rs"), &text).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        for (label, query, expect_matches) in [("no-match", "zzneedle_absent_zz", 0usize), ("50-matches", "needle_value", 50usize)] {
            let call = ToolCall { id: "g1".into(), name: "grep".into(), arguments: json!({"query": query, "case_sensitive": false, "max_matches": 1000}) };
            let first = GrepTool.run(&call, &ctx, 20_000);
            assert_eq!(first.status, tea_protocol::ToolStatus::Ok, "{}", first.preview);
            let found = if first.preview.starts_with("no matches") { 0 } else { first.preview.lines().count() };
            assert_eq!(found, expect_matches, "unexpected match count for {label}");
            let mut samples: Vec<std::time::Duration> = Vec::new();
            for _ in 0..7 {
                let t = Instant::now();
                let r = GrepTool.run(black_box(&call), &ctx, 20_000);
                samples.push(t.elapsed());
                black_box(r.preview.len());
            }
            samples.sort();
            let median = samples[samples.len() / 2];
            println!("grep ci {label}: file_bytes={} lines={} median={:.3} ms n={}", text.len(), lines, median.as_secs_f64() * 1e3, samples.len());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// Pre-optimization per-line matcher used as the differential oracle.
    fn reference_grep_lines(content: &str, query: &str, case_sensitive: bool) -> Vec<(usize, String)> {
        let needle = if case_sensitive { query.to_string() } else { query.to_lowercase() };
        let mut out = Vec::new();
        for (i, line) in content.lines().enumerate() {
            let hit = if case_sensitive { line.contains(query) } else { line.to_lowercase().contains(&needle) };
            if hit {
                out.push((i, line.to_string()));
            }
        }
        out
    }

    fn scan_collect(content: &str, matcher: &Matcher) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        scan_lines(content, matcher, |i, line| {
            out.push((i, line.to_string()));
            true
        });
        out
    }

    #[test]
    fn fast_literal_scan_matches_reference_on_corpus_and_generated_inputs() {
        let contents = [
            "fn Needle() {}\nlet x = 1;\nneedle again\n",
            "a\r\nb\r\nNEEDLE\r\n",
            "trail\r",
            "no newline needle",
            "line1\n\n\nneedle\n",
            "",
            "\n",
            "\r\n",
            "mixed é Needle 中\nKELVIN K\nİstanbul\nＡＢＣ needle\n",
            "needle\rCR inside\r\nnext",
            "a\rb\nneedle\r\n",
        ];
        let queries = ["needle", "Needle", "NEEDLE", "zzz", "é", "İ", "k", "K", "Ａ", "abc", "line", "\n", "needle\r", "\r", "中", "a", " ", ""];
        for content in contents {
            for q in queries {
                for cs in [true, false] {
                    let needle = if cs { q.to_string() } else { q.to_lowercase() };
                    let matcher = Matcher::Literal { needle, case_sensitive: cs };
                    let want = reference_grep_lines(content, q, cs);
                    let got = scan_collect(content, &matcher);
                    assert_eq!(got, want, "content={content:?} query={q:?} cs={cs}");
                }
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
        let mut rng = Rng(0x6EED_1234_ABCD_0001);
        let content_frags = ["a", "b", "Needle", "needle", "NEEDLE", "é", "É", "İ", "i", "K", "Ａ", "中", "\r\n", "\n", "\r", " ", ".", "0", "_"];
        let query_frags = ["a", "b", "needle", "Needle", "é", "İ", "k", "Ａ", "中", "\n", "\r", " ", ".", "_", "0"];
        for case in 0..3000 {
            let mut content = String::new();
            for _ in 0..(1 + rng.below(12)) {
                content.push_str(content_frags[rng.below(content_frags.len())]);
            }
            let mut query = String::new();
            for _ in 0..(1 + rng.below(3)) {
                query.push_str(query_frags[rng.below(query_frags.len())]);
            }
            for cs in [true, false] {
                let needle = if cs { query.clone() } else { query.to_lowercase() };
                let matcher = Matcher::Literal { needle, case_sensitive: cs };
                let got = scan_collect(&content, &matcher);
                let want = reference_grep_lines(&content, &query, cs);
                assert_eq!(got, want, "generated case {case}: content={content:?} query={query:?} cs={cs}");
            }
        }
    }

    #[test]
    fn scan_lines_stops_at_limit_and_reports_more() {
        let content = "needle 1\nmiss\nneedle 2\nneedle 3\n";
        let matcher = Matcher::Literal { needle: "needle".into(), case_sensitive: true };
        let mut seen = Vec::new();
        let stopped = scan_lines(content, &matcher, |i, l| {
            if seen.len() >= 2 {
                return false;
            }
            seen.push((i, l.to_string()));
            true
        });
        assert!(stopped, "a further match beyond the limit must stop the scan");
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, 0);
        assert_eq!(seen[1].0, 2);
        // Exactly the limit with no further match: scan completes normally.
        let exact = "needle 1\nneedle 2\n";
        let mut seen2 = Vec::new();
        let stopped2 = scan_lines(exact, &matcher, |i, l| {
            if seen2.len() >= 2 {
                return false;
            }
            seen2.push((i, l.to_string()));
            true
        });
        assert!(!stopped2, "no match beyond the limit means not truncated");
        assert_eq!(seen2.len(), 2);
    }

    #[tokio::test]
    async fn grep_cap_is_not_truncated_at_exact_match_count() {
        let dir = std::env::temp_dir().join(format!("tea_grep_cap_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "needle one\nmiss\nneedle two\nneedle three\n").unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let exact = ToolCall { id: "g1".into(), name: "grep".into(), arguments: json!({"query": "needle", "max_matches": 3}) };
        let r = GrepTool.execute(&exact, &ctx).await;
        assert_eq!(r.preview.lines().count(), 3, "{}", r.preview);
        assert!(!r.truncated, "exactly max_matches matches is not truncated: {}", r.preview);
        let capped = ToolCall { id: "g2".into(), name: "grep".into(), arguments: json!({"query": "needle", "max_matches": 2}) };
        let r = GrepTool.execute(&capped, &ctx).await;
        assert!(r.truncated, "{}", r.preview);
        assert!(r.preview.contains("stopped at 2 matches"), "{}", r.preview);
        assert!(r.preview.contains("a.txt:1: needle one") && r.preview.contains("a.txt:3: needle two"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "grep_props.rs"]
mod props;
