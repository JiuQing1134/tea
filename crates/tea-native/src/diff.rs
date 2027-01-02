//! Structured `git diff` for the native Changes view (port of the Tauri host's
//! `git_diff_in` / `parse_unified_diff`).

use crate::rpc::git_capture;
use serde_json::{json, Value};
use std::path::Path;
use tea_workspace::text_file::diff_text;

#[derive(Default)]
struct DiffHunkAcc {
    header: String,
    old_start: u64,
    old_lines: u64,
    new_start: u64,
    new_lines: u64,
    lines: Vec<Value>,
}

#[derive(Default)]
struct DiffFileAcc {
    path: String,
    old_path: Option<String>,
    status: String,
    additions: u64,
    deletions: u64,
    hunks: Vec<Value>,
    hunk: Option<DiffHunkAcc>,
}

fn parse_hunk_header(raw: &str) -> Option<DiffHunkAcc> {
    let inner = raw.strip_prefix("@@ ")?;
    let end = inner.find(" @@")?;
    let specs: Vec<&str> = inner[..end].split_whitespace().collect();
    if specs.len() < 2 {
        return None;
    }
    let parse_spec = |s: &str| -> Option<(u64, u64)> {
        let s = s.strip_prefix('-').or_else(|| s.strip_prefix('+'))?;
        let (a, b) = match s.split_once(',') {
            Some((a, b)) => (a, b),
            None => (s, "1"),
        };
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    let (old_start, old_lines) = parse_spec(specs[0])?;
    let (new_start, new_lines) = parse_spec(specs[1])?;
    Some(DiffHunkAcc { header: raw.to_string(), old_start, old_lines, new_start, new_lines, lines: Vec::new() })
}

fn hunk_json(h: DiffHunkAcc) -> Value {
    json!({
        "header": h.header,
        "old_start": h.old_start, "old_lines": h.old_lines,
        "new_start": h.new_start, "new_lines": h.new_lines,
        "lines": h.lines,
    })
}

fn finish_file(f: &mut DiffFileAcc, out: &mut Vec<Value>) {
    if let Some(h) = f.hunk.take() {
        f.hunks.push(hunk_json(h));
    }
    if f.path.is_empty() {
        return;
    }
    let status = if f.status.is_empty() { "modified" } else { f.status.as_str() };
    out.push(json!({
        "path": f.path,
        "old_path": f.old_path,
        "status": status,
        "additions": f.additions,
        "deletions": f.deletions,
        "hunks": f.hunks,
    }));
}

/// Parse a unified `git diff --no-color` into `files → hunks → lines`.
pub fn parse_unified_diff(text: &str) -> Vec<Value> {
    let mut files: Vec<Value> = Vec::new();
    let mut cur: Option<DiffFileAcc> = None;
    let mut in_hunk = false;
    let mut old_no: u64 = 0;
    let mut new_no: u64 = 0;
    for raw in text.lines() {
        let raw = raw.trim_end_matches('\r');
        if let Some(rest) = raw.strip_prefix("diff --git ") {
            if let Some(mut f) = cur.take() {
                finish_file(&mut f, &mut files);
            }
            let mut acc = DiffFileAcc { status: "modified".into(), ..Default::default() };
            if let Some(pos) = rest.rfind(" b/") {
                acc.old_path = Some(rest[..pos].trim_start_matches("a/").to_string());
                acc.path = rest[pos + 3..].to_string();
            } else {
                acc.path = rest.to_string();
            }
            cur = Some(acc);
            in_hunk = false;
            continue;
        }
        let Some(f) = cur.as_mut() else { continue };
        if raw.starts_with("new file mode") {
            f.status = "added".into();
            continue;
        }
        if raw.starts_with("deleted file mode") {
            f.status = "deleted".into();
            continue;
        }
        if let Some(p) = raw.strip_prefix("rename from ") {
            f.old_path = Some(p.to_string());
            if f.status == "modified" {
                f.status = "renamed".into();
            }
            continue;
        }
        if let Some(p) = raw.strip_prefix("rename to ") {
            f.path = p.to_string();
            if f.status == "modified" {
                f.status = "renamed".into();
            }
            continue;
        }
        if in_hunk {
            if raw.starts_with('\\') {
                continue;
            }
            let (kind, t) = if let Some(t) = raw.strip_prefix('+') {
                ("add", t)
            } else if let Some(t) = raw.strip_prefix('-') {
                ("del", t)
            } else if let Some(t) = raw.strip_prefix(' ') {
                ("ctx", t)
            } else if raw.is_empty() {
                ("ctx", "")
            } else {
                continue;
            };
            if let Some(h) = f.hunk.as_mut() {
                match kind {
                    "add" => {
                        h.lines.push(json!({"kind": "add", "old_line": null, "new_line": new_no, "text": t}));
                        f.additions += 1;
                        new_no += 1;
                    }
                    "del" => {
                        h.lines.push(json!({"kind": "del", "old_line": old_no, "new_line": null, "text": t}));
                        f.deletions += 1;
                        old_no += 1;
                    }
                    _ => {
                        h.lines.push(json!({"kind": "ctx", "old_line": old_no, "new_line": new_no, "text": t}));
                        old_no += 1;
                        new_no += 1;
                    }
                }
            }
            continue;
        }
        if let Some(p) = raw.strip_prefix("--- ") {
            if p == "/dev/null" {
                f.old_path = None;
                if f.status == "modified" {
                    f.status = "added".into();
                }
            } else {
                f.old_path = Some(p.trim_start_matches("a/").to_string());
            }
            continue;
        }
        if let Some(p) = raw.strip_prefix("+++ ") {
            if p == "/dev/null" {
                if f.status == "modified" {
                    f.status = "deleted".into();
                }
            } else {
                f.path = p.trim_start_matches("b/").to_string();
            }
            continue;
        }
        if raw.starts_with("@@ ") {
            if let Some(h) = f.hunk.take() {
                f.hunks.push(hunk_json(h));
            }
            if let Some(h) = parse_hunk_header(raw) {
                old_no = h.old_start;
                new_no = h.new_start;
                f.hunk = Some(h);
                in_hunk = true;
            }
        }
    }
    if let Some(mut f) = cur.take() {
        finish_file(&mut f, &mut files);
    }
    files
}

/// Structured diff for the working tree (default), staged index, or the current branch
/// against its upstream/base. Not a git repo → empty `files`.
pub fn git_diff_in(root: &Path, scope: Option<&str>) -> Value {
    let scope = match scope.unwrap_or("working").trim() {
        "staged" => "staged",
        "branch" => "branch",
        _ => "working",
    };
    let empty = json!({"scope": scope, "files": [], "truncated": false});
    if !root.is_dir() {
        return empty;
    }
    let inside = git_capture(root, &["rev-parse", "--is-inside-work-tree"])
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false);
    if !inside {
        return empty;
    }
    let out = match scope {
        "staged" => git_capture(root, &["diff", "--cached", "--no-color"]),
        "branch" => {
            let base = git_capture(root, &["merge-base", "HEAD", "@{u}"])
                .and_then(|o| if o.status.success() { Some(String::from_utf8_lossy(&o.stdout).trim().to_string()) } else { None })
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    ["origin/HEAD", "origin/main", "main", "master"].iter().find_map(|r| {
                        let o = git_capture(root, &["rev-parse", "--verify", r])?;
                        if o.status.success() {
                            Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
                        } else {
                            None
                        }
                    })
                });
            match base {
                Some(b) => git_capture(root, &["diff", "--no-color", &format!("{b}...HEAD")]),
                None => git_capture(root, &["diff", "--no-color", "HEAD"]),
            }
        }
        _ => git_capture(root, &["diff", "--no-color"]),
    };
    let Some(out) = out else { return empty };
    if !out.status.success() {
        return empty;
    }
    let mut text = diff_text(&out.stdout);
    let truncated = truncate_diff_text(&mut text, MAX_DIFF_BYTES);
    let files = parse_unified_diff(&text);
    json!({"scope": scope, "files": files, "truncated": truncated})
}

const MAX_DIFF_BYTES: usize = 512 * 1024;

/// Truncate `text` to at most `max_bytes` bytes without ever slicing inside a
/// multi-byte UTF-8 character: first walk back from `max_bytes` to a char
/// boundary (so the slice for `rfind` is valid), then prefer the last newline
/// at or before that boundary. Returns `true` when anything was cut.
fn truncate_diff_text(text: &mut String, max_bytes: usize) -> bool {
    if text.len() <= max_bytes {
        return false;
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    if let Some(nl) = text[..cut].rfind('\n') {
        cut = nl;
    }
    text.truncate(cut);
    true
}

// ---------------------------------------------------------------------------
// Side-by-side (two-column) diff data for the native Changes view.
//
// Pure, UI-independent API exercised by the unit tests below. This is a binary
// crate, so the `#[allow(dead_code)]` markers keep the bin target warning-free
// until the Changes view calls `side_by_side` / `side_stats`.
// ---------------------------------------------------------------------------

/// Classification of one aligned row in a side-by-side diff.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideKind {
    /// The line is identical in `before` and `after`.
    Context,
    /// The line exists only in `after`.
    Added,
    /// The line exists only in `before`.
    Removed,
    /// A removed line paired row-by-row with an added line at the same position.
    Changed,
}

/// One aligned row of a side-by-side diff. `old` is the `before` cell and `new`
/// is the `after` cell; a side without a line has `None` line number and empty text.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideRow {
    pub old_no: Option<u32>,
    pub old: String,
    pub new_no: Option<u32>,
    pub new: String,
    pub kind: SideKind,
}

/// Largest LCS table (`old_lines * new_lines` cells) the DP path will allocate.
/// Larger inputs use the linear-time fallback instead.
#[allow(dead_code)]
const SIDE_MAX_LCS_CELLS: usize = 4_000_000;

/// Split text into display lines: empty input has zero lines, a trailing newline
/// does not start an extra line, and a trailing `\r` (CRLF input) is stripped.
#[allow(dead_code)]
fn split_diff_lines(text: &str) -> Vec<&str> {
    text.lines().map(|line| line.trim_end_matches('\r')).collect()
}

/// 1-based line number for a 0-based line index.
#[allow(dead_code)]
fn side_line_no(index: usize) -> Option<u32> {
    u32::try_from(index + 1).ok()
}

/// True while an `n × m` LCS table fits the cell budget; `checked_mul` keeps
/// absurd dimensions from overflowing into a bogus "fits".
#[allow(dead_code)]
fn lcs_within_budget(n: usize, m: usize) -> bool {
    n.checked_mul(m).is_some_and(|cells| cells <= SIDE_MAX_LCS_CELLS)
}

/// Rows without pairing: every old line `Removed`, then every new line `Added`.
/// Used for empty sides and for the oversized-input fallback.
#[allow(dead_code)]
fn unpaired_side_rows(old: &[&str], new: &[&str]) -> Vec<SideRow> {
    let mut rows = Vec::with_capacity(old.len() + new.len());
    for (idx, line) in old.iter().enumerate() {
        rows.push(SideRow { old_no: side_line_no(idx), old: (*line).to_string(), new_no: None, new: String::new(), kind: SideKind::Removed });
    }
    for (idx, line) in new.iter().enumerate() {
        rows.push(SideRow { old_no: None, old: String::new(), new_no: side_line_no(idx), new: (*line).to_string(), kind: SideKind::Added });
    }
    rows
}

/// Longest common subsequence of lines via suffix DP, returned as the matched
/// `(old_index, new_index)` pairs in ascending order.
#[allow(dead_code)]
fn lcs_match_pairs(old: &[&str], new: &[&str]) -> Vec<(usize, usize)> {
    let (n, m) = (old.len(), new.len());
    let width = m + 1;
    // dp[i * width + j] = LCS length of old[i..] and new[j..].
    let mut dp = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        let row = i * width;
        let next = row + width;
        for j in (0..m).rev() {
            dp[row + j] = if old[i] == new[j] { dp[next + j + 1] + 1 } else { dp[next + j].max(dp[row + j + 1]) };
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * width + j] >= dp[i * width + j + 1] {
            i += 1; // drop the old line
        } else {
            j += 1; // skip the new line
        }
    }
    pairs
}

/// Emit one change block (the lines between two aligned anchors): pair deletions
/// and insertions row-by-row as `Changed`, then emit excess old lines as
/// `Removed` and excess new lines as `Added`. `old_start` / `new_start` are the
/// 0-based indices of the slices in their original inputs.
#[allow(dead_code)]
fn push_side_block(rows: &mut Vec<SideRow>, old: &[&str], new: &[&str], old_start: usize, new_start: usize) {
    let paired = old.len().min(new.len());
    for (k, (old_line, new_line)) in old.iter().zip(new).enumerate() {
        rows.push(SideRow {
            old_no: side_line_no(old_start + k),
            old: (*old_line).to_string(),
            new_no: side_line_no(new_start + k),
            new: (*new_line).to_string(),
            kind: SideKind::Changed,
        });
    }
    for (k, line) in old[paired..].iter().enumerate() {
        rows.push(SideRow {
            old_no: side_line_no(old_start + paired + k),
            old: (*line).to_string(),
            new_no: None,
            new: String::new(),
            kind: SideKind::Removed,
        });
    }
    for (k, line) in new[paired..].iter().enumerate() {
        rows.push(SideRow { old_no: None, old: String::new(), new_no: side_line_no(new_start + paired + k), new: (*line).to_string(), kind: SideKind::Added });
    }
}

/// Align `before` and `after` line-by-line into side-by-side rows.
///
/// Equal lines become [`SideKind::Context`] rows (both line numbers set). Between
/// two equal lines, the deleted block and the inserted block pair up row-by-row
/// as [`SideKind::Changed`]; excess old lines become [`SideKind::Removed`] and
/// excess new lines [`SideKind::Added`]. Line numbers are 1-based per side; empty
/// input has zero lines; trailing `\r` is stripped for comparison and display.
/// When `old_lines * new_lines` exceeds the LCS budget the input falls back to an
/// O(n + m) result (all old lines removed, then all new lines added) rather than
/// allocating a huge DP table.
#[allow(dead_code)]
pub fn side_by_side(before: &str, after: &str) -> Vec<SideRow> {
    let old = split_diff_lines(before);
    let new = split_diff_lines(after);
    let (n, m) = (old.len(), new.len());
    if n == 0 || m == 0 || !lcs_within_budget(n, m) {
        return unpaired_side_rows(&old, &new);
    }
    let pairs = lcs_match_pairs(&old, &new);
    let mut rows = Vec::with_capacity(n.max(m));
    let (mut old_pos, mut new_pos) = (0usize, 0usize);
    // The trailing sentinel flushes the change block after the last anchor.
    for (old_match, new_match) in pairs.into_iter().chain(std::iter::once((n, m))) {
        push_side_block(&mut rows, &old[old_pos..old_match], &new[new_pos..new_match], old_pos, new_pos);
        if old_match < n {
            rows.push(SideRow {
                old_no: side_line_no(old_match),
                old: old[old_match].to_string(),
                new_no: side_line_no(new_match),
                new: new[new_match].to_string(),
                kind: SideKind::Context,
            });
        }
        old_pos = old_match + 1;
        new_pos = new_match + 1;
    }
    rows
}

/// `(added_lines, removed_lines)` for side-by-side rows; [`SideKind::Changed`]
/// counts as one added and one removed line.
#[allow(dead_code)]
pub fn side_stats(rows: &[SideRow]) -> (u32, u32) {
    let mut added = 0u32;
    let mut removed = 0u32;
    for row in rows {
        match row.kind {
            SideKind::Added => added += 1,
            SideKind::Removed => removed += 1,
            SideKind::Changed => {
                added += 1;
                removed += 1;
            }
            SideKind::Context => {}
        }
    }
    (added, removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_added_lines_and_counts() {
        let text = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,3 @@\n fn a() {}\n-let x = 1;\n+let x = 2;\n+let y = 3;\n";
        let files = parse_unified_diff(text);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["path"], "src/a.rs");
        assert_eq!(files[0]["additions"], 2);
        assert_eq!(files[0]["deletions"], 1);
        let lines = files[0]["hunks"][0]["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1]["kind"], "del");
        assert_eq!(lines[1]["old_line"], 2);
        assert_eq!(lines[2]["new_line"], 2);
    }

    #[test]
    fn truncates_large_multibyte_diff_on_char_boundary() {
        // Build a >512 KiB diff made of Chinese lines such that byte 512*1024 lands
        // inside a multi-byte character (the old `text[..MAX]` slice would panic here).
        let mut text = String::new();
        for k in 4..64 {
            text = String::from("diff --git a/zh.txt b/zh.txt\n--- a/zh.txt\n+++ b/zh.txt\n@@ -1,1 +1,999999 @@\n");
            let line = format!("+{}\n", "中文字符".repeat(k));
            while text.len() <= MAX_DIFF_BYTES + 1024 {
                text.push_str(&line);
            }
            if !text.is_char_boundary(MAX_DIFF_BYTES) {
                break;
            }
        }
        assert!(!text.is_char_boundary(MAX_DIFF_BYTES), "fixture must cut inside a char");
        assert!(text.len() > MAX_DIFF_BYTES);

        let mut cut = text.clone();
        assert!(truncate_diff_text(&mut cut, MAX_DIFF_BYTES));
        assert!(cut.len() <= MAX_DIFF_BYTES);
        // Cut at the last newline before the limit, so the last kept line is whole.
        assert!(cut.len() > MAX_DIFF_BYTES - 256);
        assert!(!cut.ends_with('\n'));
        assert!(cut.ends_with("中文字符"), "last kept line should be intact");

        // The truncated text still parses into a structured diff.
        let files = parse_unified_diff(&cut);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["path"], "zh.txt");
        assert!(files[0]["additions"].as_u64().unwrap() > 1000);
    }

    #[test]
    fn truncates_multibyte_without_newline_and_small_input_untouched() {
        // No newline anywhere: cut must still land on a char boundary.
        let mut text = "汉".repeat(200_000); // 600 KB, no newline
        assert!(!text.is_char_boundary(MAX_DIFF_BYTES));
        assert!(truncate_diff_text(&mut text, MAX_DIFF_BYTES));
        assert_eq!(text.len(), MAX_DIFF_BYTES - 2); // 524288 % 3 == 2
        assert_eq!(text.chars().count(), (MAX_DIFF_BYTES - 2) / 3);

        let mut small = String::from("diff --git a/a b/a\n");
        assert!(!truncate_diff_text(&mut small, MAX_DIFF_BYTES));
        assert_eq!(small, "diff --git a/a b/a\n");
    }

    fn context(old_no: u32, new_no: u32, text: &str) -> SideRow {
        SideRow { old_no: Some(old_no), old: text.to_string(), new_no: Some(new_no), new: text.to_string(), kind: SideKind::Context }
    }

    fn added(new_no: u32, text: &str) -> SideRow {
        SideRow { old_no: None, old: String::new(), new_no: Some(new_no), new: text.to_string(), kind: SideKind::Added }
    }

    fn removed(old_no: u32, text: &str) -> SideRow {
        SideRow { old_no: Some(old_no), old: text.to_string(), new_no: None, new: String::new(), kind: SideKind::Removed }
    }

    fn changed(old_no: u32, old_text: &str, new_no: u32, new_text: &str) -> SideRow {
        SideRow { old_no: Some(old_no), old: old_text.to_string(), new_no: Some(new_no), new: new_text.to_string(), kind: SideKind::Changed }
    }

    #[test]
    fn side_by_side_identical_text_is_all_context() {
        let text = "fn a() {}\nlet x = 1;\n";
        let rows = side_by_side(text, text);
        assert_eq!(rows, vec![context(1, 1, "fn a() {}"), context(2, 2, "let x = 1;")]);
        assert_eq!(side_stats(&rows), (0, 0));
    }

    #[test]
    fn side_by_side_pure_addition() {
        let rows = side_by_side("a\nb\n", "a\nx\nb\n");
        assert_eq!(rows, vec![context(1, 1, "a"), added(2, "x"), context(2, 3, "b")]);
        assert_eq!(side_stats(&rows), (1, 0));
    }

    #[test]
    fn side_by_side_pure_deletion() {
        let rows = side_by_side("a\nx\nb\n", "a\nb\n");
        assert_eq!(rows, vec![context(1, 1, "a"), removed(2, "x"), context(3, 2, "b")]);
        assert_eq!(side_stats(&rows), (0, 1));
    }

    #[test]
    fn side_by_side_one_line_replace_is_changed() {
        let rows = side_by_side("let x = 1;\n", "let x = 2;\n");
        assert_eq!(rows, vec![changed(1, "let x = 1;", 1, "let x = 2;")]);
        assert_eq!(side_stats(&rows), (1, 1));
    }

    #[test]
    fn side_by_side_mixed_replace_add_and_delete() {
        let before = "line one\nold a\nold b\nold c\nkeep me\ndel only\ntail\n";
        let after = "line one\nnew a\nnew b\nkeep me\ntail\nadded only\n";
        let rows = side_by_side(before, after);
        assert_eq!(
            rows,
            vec![
                context(1, 1, "line one"),
                changed(2, "old a", 2, "new a"),
                changed(3, "old b", 3, "new b"),
                removed(4, "old c"),
                context(5, 4, "keep me"),
                removed(6, "del only"),
                context(7, 5, "tail"),
                added(6, "added only"),
            ]
        );
        assert_eq!(side_stats(&rows), (3, 4));
        // Applying the stats to the old line count yields the new line count.
        assert_eq!(before.lines().count() as u32 - 4 + 3, after.lines().count() as u32);
    }

    #[test]
    fn side_by_side_pairs_replace_block_then_appends_excess_new_lines() {
        let rows = side_by_side("same\nold1\nold2\ntail\n", "same\nnew1\nnew2\nnew3\ntail\n");
        assert_eq!(rows, vec![context(1, 1, "same"), changed(2, "old1", 2, "new1"), changed(3, "old2", 3, "new2"), added(4, "new3"), context(4, 5, "tail"),]);
        assert_eq!(side_stats(&rows), (3, 2));
    }

    #[test]
    fn side_by_side_empty_before_and_after() {
        // New file: empty before has zero lines, so every after line is Added.
        let rows = side_by_side("", "a\nb\n");
        assert_eq!(rows, vec![added(1, "a"), added(2, "b")]);
        assert_eq!(side_stats(&rows), (2, 0));

        // Deleted file: every before line is Removed.
        let rows = side_by_side("a\nb\n", "");
        assert_eq!(rows, vec![removed(1, "a"), removed(2, "b")]);
        assert_eq!(side_stats(&rows), (0, 2));

        // Empty on both sides is zero rows, not one empty Context row.
        assert_eq!(side_by_side("", ""), Vec::<SideRow>::new());

        // A lone newline is one empty line, so an empty before pairs nothing and
        // that line shows up as Added (proving empty input is not one empty line).
        assert_eq!(side_by_side("", "\n"), vec![added(1, "")]);
        assert_eq!(side_by_side("\n", ""), vec![removed(1, "")]);
        assert_eq!(side_by_side("\n", "\n"), vec![context(1, 1, "")]);
    }

    #[test]
    fn side_by_side_normalizes_crlf_line_endings() {
        let rows = side_by_side("a\r\nb\r\nc\r\n", "a\r\nB\r\nc\r\n");
        assert_eq!(rows, vec![context(1, 1, "a"), changed(2, "b", 2, "B"), context(3, 3, "c")]);
        assert!(rows.iter().all(|row| !row.old.contains('\r') && !row.new.contains('\r')));

        // Mixed endings compare equal once the trailing CR is stripped.
        let rows = side_by_side("a\r\nb\nc\r\n", "a\nb\r\nc\n");
        assert_eq!(rows, vec![context(1, 1, "a"), context(2, 2, "b"), context(3, 3, "c")]);
        assert_eq!(side_stats(&rows), (0, 0));

        // A lone trailing CR on the final line (no LF) is stripped for compare/display too.
        let rows = side_by_side("a\r\nb\r", "a\nb\n");
        assert_eq!(rows, vec![context(1, 1, "a"), context(2, 2, "b")]);
    }

    #[test]
    fn side_by_side_trailing_newline_is_a_terminator_not_a_line() {
        // Missing vs present final newline: still the same two lines.
        let rows = side_by_side("a\nb\n", "a\nb");
        assert_eq!(rows, vec![context(1, 1, "a"), context(2, 2, "b")]);

        // An extra blank line at the end is a real line on its side.
        let rows = side_by_side("a\nb\n\n", "a\nb\n");
        assert_eq!(rows, vec![context(1, 1, "a"), context(2, 2, "b"), removed(3, "")]);

        let rows = side_by_side("a\nb\n", "a\nb\n\n");
        assert_eq!(rows, vec![context(1, 1, "a"), context(2, 2, "b"), added(3, "")]);

        // A missing final newline does not shift line numbers or change row kinds.
        let rows = side_by_side("a\nb", "a\nc\n");
        assert_eq!(rows, vec![context(1, 1, "a"), changed(2, "b", 2, "c")]);
    }

    #[test]
    fn side_by_side_preserves_spaces_and_tabs() {
        // Only trailing CR is stripped; other whitespace is significant.
        let rows = side_by_side("a \n\tb\n", "a\n\tb \n");
        assert_eq!(rows, vec![changed(1, "a ", 1, "a"), changed(2, "\tb", 2, "\tb ")]);
    }

    #[test]
    fn side_by_side_line_numbers_track_each_side_independently() {
        let before = "alpha\nbeta\ngamma\ndelta\n";
        let after = "alpha\nBETA\ninserted\ngamma\ndelta\nomega\n";
        let rows = side_by_side(before, after);
        assert_eq!(
            rows,
            vec![
                context(1, 1, "alpha"),
                changed(2, "beta", 2, "BETA"),
                added(3, "inserted"),
                context(3, 4, "gamma"),
                context(4, 5, "delta"),
                added(6, "omega"),
            ]
        );
        // Every row only numbers the side(s) it actually has.
        for row in &rows {
            match row.kind {
                SideKind::Context | SideKind::Changed => assert!(row.old_no.is_some() && row.new_no.is_some(), "{row:?}"),
                SideKind::Added => assert!(row.old_no.is_none() && row.old.is_empty(), "{row:?}"),
                SideKind::Removed => assert!(row.new_no.is_none() && row.new.is_empty(), "{row:?}"),
            }
        }
    }

    #[test]
    fn side_by_side_rows_reconstruct_both_inputs_in_order() {
        let before = "one\ntwo\nthree\nfour\nfive\nsix\n";
        let after = "zero\none\n2\nthree\nFOUR\nfive\nsix\nseven\n";
        let rows = side_by_side(before, after);
        assert_eq!(
            rows,
            vec![
                added(1, "zero"),
                context(1, 2, "one"),
                changed(2, "two", 3, "2"),
                context(3, 4, "three"),
                changed(4, "four", 5, "FOUR"),
                context(5, 6, "five"),
                context(6, 7, "six"),
                added(8, "seven"),
            ]
        );
        // Reading the old cells (skipping Added) and new cells (skipping Removed)
        // must reproduce both inputs exactly.
        let old_side: Vec<&str> = rows.iter().filter(|r| r.kind != SideKind::Added).map(|r| r.old.as_str()).collect();
        let new_side: Vec<&str> = rows.iter().filter(|r| r.kind != SideKind::Removed).map(|r| r.new.as_str()).collect();
        assert_eq!(old_side, before.lines().collect::<Vec<_>>());
        assert_eq!(new_side, after.lines().collect::<Vec<_>>());
        // A paired `Changed` row never pairs two identical lines.
        assert!(rows.iter().all(|r| r.kind != SideKind::Changed || r.old != r.new));
    }

    #[test]
    fn side_by_side_lcs_budget_boundary() {
        assert!(lcs_within_budget(2000, 2000)); // 4_000_000 cells: the largest DP that runs
        assert!(!lcs_within_budget(2001, 2000)); // 4_002_000 cells: fallback
        assert!(!lcs_within_budget(2000, 2001));
        assert!(lcs_within_budget(4_000_000, 1));
        assert!(!lcs_within_budget(4_000_001, 1));
        assert!(!lcs_within_budget(usize::MAX, usize::MAX)); // overflow is over budget, not a panic
        assert!(!lcs_within_budget(usize::MAX, 2));
    }

    #[test]
    fn side_by_side_large_input_falls_back_without_panicking() {
        // 3000 × 3000 = 9_000_000 cells is over the 4_000_000 budget, so the O(n*m)
        // table is skipped even though the inputs are identical: the linear-time
        // fallback emits every old line as Removed, then every new line as Added.
        let text: String = (1..=3000).map(|i| format!("line {i}\n")).collect();
        let rows = side_by_side(&text, &text);
        assert_eq!(rows.len(), 6000);
        assert!(rows[..3000].iter().all(|r| r.kind == SideKind::Removed && r.new_no.is_none() && r.new.is_empty()));
        assert!(rows[3000..].iter().all(|r| r.kind == SideKind::Added && r.old_no.is_none() && r.old.is_empty()));
        assert_eq!(rows[0], removed(1, "line 1"));
        assert_eq!(rows[2999], removed(3000, "line 3000"));
        assert_eq!(rows[3000], added(1, "line 1"));
        assert_eq!(rows[5999], added(3000, "line 3000"));
        assert_eq!(side_stats(&rows), (3000, 3000));
    }

    #[test]
    fn side_stats_counts_changed_as_one_added_and_one_removed() {
        assert_eq!(side_stats(&[]), (0, 0));
        let rows = vec![context(1, 1, "same"), changed(2, "old", 2, "new"), removed(3, "gone"), added(3, "fresh"), changed(4, "old2", 4, "new2")];
        assert_eq!(side_stats(&rows), (3, 3));
        assert_eq!(side_stats(&rows[..1]), (0, 0));
        assert_eq!(side_stats(&[added(1, "a"), added(2, "b")]), (2, 0));
        assert_eq!(side_stats(&[removed(1, "a"), removed(2, "b")]), (0, 2));
        assert_eq!(side_stats(&[changed(1, "a", 1, "b")]), (1, 1));
    }

    /// INV-B-45 (truncation): `truncate_diff_text` never cuts inside a UTF-8
    /// character, always returns a prefix no longer than `max_bytes`, and when
    /// a newline exists at/before the char boundary cuts at the last newline.
    mod inv_b45_truncate_props {
        use super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            #[test]
            fn prop_inv_b45_truncate_diff_text_is_char_and_line_safe(
                text in prop::collection::vec(
                    prop_oneof![Just('a'), Just('\n'), Just('中'), Just('😀'), Just(' ')],
                    0..120,
                ).prop_map(|v| v.into_iter().collect::<String>()),
                max in 0usize..200,
            ) {
                let orig = text.clone();
                let mut out = text;
                let truncated = truncate_diff_text(&mut out, max);
                prop_assert_eq!(truncated, orig.len() > max);
                prop_assert!(out.len() <= max, "out.len()={} max={}", out.len(), max);
                prop_assert!(orig.starts_with(&out), "must be a prefix of the input");
                prop_assert!(orig.is_char_boundary(out.len()));
                if truncated {
                    let mut boundary = max;
                    while boundary > 0 && !orig.is_char_boundary(boundary) {
                        boundary -= 1;
                    }
                    match orig[..boundary].rfind('\n') {
                        Some(nl) => prop_assert_eq!(out.len(), nl),
                        None => prop_assert_eq!(out.len(), boundary),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "props_diff.rs"]
mod props;
