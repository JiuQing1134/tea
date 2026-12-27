//! Structured `git diff` for the native Changes view (port of the Tauri host's
//! `git_diff_in` / `parse_unified_diff`).

use crate::rpc::git_capture;
use serde_json::{json, Value};
use std::path::Path;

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
                .and_then(|o| {
                    if o.status.success() {
                        Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
                    } else {
                        None
                    }
                })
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
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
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
            text = String::from(
                "diff --git a/zh.txt b/zh.txt\n--- a/zh.txt\n+++ b/zh.txt\n@@ -1,1 +1,999999 @@\n",
            );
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
}
