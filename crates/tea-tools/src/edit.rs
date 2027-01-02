use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tea_protocol::{PreImage, ToolCall, ToolResult, ToolSpec};

pub struct EditTool;

const MAX_DIFF_CHARS: usize = 3000;

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit".into(),
            description: "Replace exact text in a file. `old_string` must match uniquely (or set replace_all=true). Must read the file first (read-before-edit). Returns a unified-style diff."
                .into(),
            schema: schema_object(
                json!({
                    "path": {"type": "string"},
                    "old_string": {"type": "string"},
                    "new_string": {"type": "string"},
                    "replace_all": {"type": "boolean", "description": "Replace every occurrence (default false)"}
                }),
                &["path", "old_string", "new_string"],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: true,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let call = call.clone();
        let ctx = ctx.clone();
        let call_id = call.id.clone();
        match tokio::task::spawn_blocking(move || EditTool.run_blocking(&call, &ctx)).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(&call_id, format!("edit task failed: {error}")),
        }
    }
}

impl EditTool {
    /// Synchronous critical section (workspace file lock, read, ledger check,
    /// write and ledger update) run on a blocking thread so lock waits and
    /// file IO never stall a Tokio worker.
    fn run_blocking(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(path_str) = arg_str(&call.arguments, "path") else {
            return missing_arg_error(&call.id, "edit", "path");
        };
        let Some(old_string) = arg_str(&call.arguments, "old_string") else {
            return missing_arg_error(&call.id, "edit", "old_string");
        };
        let Some(new_string) = arg_str(&call.arguments, "new_string") else {
            return missing_arg_error(&call.id, "edit", "new_string");
        };
        if old_string.is_empty() {
            return ToolResult::error(&call.id, "old_string must not be empty");
        }
        let replace_all = call.arguments.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false);
        let path = ctx.resolve(&path_str);
        if let Err(e) = ctx.reject_unsafe_write_path(&path) {
            return ToolResult::error(&call.id, e);
        }
        // Cross-process workspace lock: held from before reading the file until
        // after the write and ledger update.
        let _lock = match ctx.lock_for_change(std::slice::from_ref(&path), "edit", &call.id) {
            Ok(lock) => lock,
            Err(e) => return ToolResult::error(&call.id, e),
        };

        let doc = match crate::text_file::TextFile::read(&path, ctx.named_encoding(&path)) {
            Ok(doc) => doc,
            Err(e) => return ToolResult::error(&call.id, format!("read failed: {path_str}: {e}")),
        };
        let current_fp = FileFingerprint::from_bytes(&path, &doc.bytes);
        let EditPlan { updated: new_content, line_ranges } = match plan_edit(&doc.text, &path_str, &old_string, &new_string, replace_all) {
            Ok(plan) => plan,
            Err(e) => return ToolResult::error(&call.id, e),
        };
        let encoded = match doc.with_text(&new_content) {
            Ok(bytes) => bytes,
            Err(e) => return ToolResult::error(&call.id, format!("edit: {path_str}: {e}")),
        };
        {
            let mut ledger = match ctx.ledger.lock() {
                Ok(l) => l,
                Err(_) => return ToolResult::error(&call.id, "internal ledger error"),
            };
            let decision = ledger.decide_edit_ranges(&path, &current_fp, &line_ranges, &call.id);
            if !decision.is_ok() {
                return ToolResult::error(&call.id, decision.message(&path_str, "edit"));
            }
            if let Err(d) = ledger.claim(&path, &call.id) {
                return ToolResult::error(&call.id, d.message(&path_str, "edit"));
            }
        }

        // Pre-image is the exact original bytes on disk (including CRLF), so
        // `revert` restores the file byte-for-byte.
        let handle = match ctx.save_pre_image(&doc.bytes, &path) {
            Ok(h) => h,
            Err(e) => {
                if let Ok(mut ledger) = ctx.ledger.lock() {
                    ledger.release(&path, &call.id);
                }
                return ToolResult::error(&call.id, format!("edit: save pre-image: {e}"));
            }
        };
        if let Err(e) = std::fs::write(&path, &encoded) {
            if let Ok(mut ledger) = ctx.ledger.lock() {
                ledger.release(&path, &call.id);
            }
            return ToolResult::error(&call.id, format!("write failed: {path_str}: {e}"));
        }
        let new_fp = FileFingerprint::from_bytes(&path, &encoded);
        if let Ok(mut ledger) = ctx.ledger.lock() {
            ledger.release(&path, &call.id);
            ledger.record_written(&path, new_fp);
        }
        let diff = make_diff(&doc.text, &new_content);
        let mut result = ToolResult::ok(&call.id, diff);
        result.truncated = result.preview.chars().count() > MAX_DIFF_CHARS;
        if result.truncated {
            let cut: String = result.preview.chars().take(MAX_DIFF_CHARS).collect();
            result.preview = format!("{cut}\n...[diff truncated]");
        }
        result.preview.push_str(&format!("\n[pre-image: {handle}; use revert(path=\"{path_str}\", handle=\"{handle}\") to undo]"));
        result.pre_images.push(PreImage { path: path_str, handle: Some(handle.clone()), existed: true });
        result.artifact = Some(handle);
        result
    }
}

struct EditPlan {
    updated: String,
    line_ranges: Vec<(usize, usize)>,
}

/// Use identical matching, multiplicity and EOL handling for approval and execution.
pub fn preview_edit(content: &str, path_str: &str, old_string: &str, new_string: &str, replace_all: bool) -> Option<String> {
    let plan = plan_edit(content, path_str, old_string, new_string, replace_all).ok()?;
    Some(make_diff(content, &plan.updated))
}

fn plan_edit(content: &str, path_str: &str, old_string: &str, new_string: &str, replace_all: bool) -> Result<EditPlan, String> {
    if old_string.is_empty() {
        return Err("old_string must not be empty".into());
    }
    // Newline-style handling: `read` displays LF text, so match against an
    // LF-normalized view of the file and splice the replacement back into
    // the original bytes using the matched region's / file's own EOL style.
    let (norm, norm_map) = normalize_for_match(content);
    let old_norm = normalize_newlines(old_string);
    let new_norm = normalize_newlines(new_string);
    let file_eol = detect_eol(content);
    let matches = norm.matches(&old_norm).count();
    if matches == 0 {
        let hint = closest_line_hint(&norm, &old_norm).map(|h| format!(" Closest line: {h}.")).unwrap_or_default();
        return Err(format!("old_string not found in {path_str} ({} lines).{hint} Read the file again and copy the exact text.", norm.lines().count()));
    }
    if matches > 1 && !replace_all {
        return Err(format!("old_string matched {matches} times in {path_str}; provide more context or set replace_all=true"));
    }

    // Match positions are byte offsets into the LF-normalized view; line
    // numbers are identical to the raw file (CRLF->LF keeps every '\n').
    let positions: Vec<usize> = if replace_all { norm.match_indices(&old_norm).map(|(i, _)| i).collect() } else { vec![norm.find(&old_norm).unwrap_or(0)] };
    // read-before-edit v2: fingerprint + full/partial range + writer claim.
    // Every occurrence modified by `replace_all` must lie inside a read
    // range — checking only the first match lets an edit reach unread lines.
    let span_lines = old_norm.lines().count().max(1);
    let line_ranges: Vec<(usize, usize)> = positions
        .iter()
        .map(|&pos| {
            let start_line = norm[..pos].bytes().filter(|b| *b == b'\n').count() + 1;
            (start_line, start_line + span_lines - 1)
        })
        .collect();
    let updated = splice_replacements(content, &norm_map, &positions, old_norm.len(), &new_norm, file_eol);
    Ok(EditPlan { updated, line_ranges })
}

/// Line-ending style of a text file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eol {
    Lf,
    Crlf,
}

impl Eol {
    pub fn as_str(self) -> &'static str {
        match self {
            Eol::Lf => "\n",
            Eol::Crlf => "\r\n",
        }
    }
}

/// Detect a file's dominant newline style by counting CRLF vs bare-LF line
/// endings. Files with no newline (or a tie) count as LF.
pub fn detect_eol(content: &str) -> Eol {
    let bytes = content.as_bytes();
    let mut crlf = 0usize;
    let mut lf = 0usize;
    for i in 0..bytes.len() {
        if bytes[i] == b'\n' {
            if i > 0 && bytes[i - 1] == b'\r' {
                crlf += 1;
            } else {
                lf += 1;
            }
        }
    }
    if crlf > lf {
        Eol::Crlf
    } else {
        Eol::Lf
    }
}

/// Normalize CRLF to LF (the convention `read` displays).
pub fn normalize_newlines(s: &str) -> String {
    if s.contains("\r\n") {
        s.replace("\r\n", "\n")
    } else {
        s.to_string()
    }
}

/// Re-encode LF-normalized text using `eol`.
pub fn apply_eol(lf_text: &str, eol: Eol) -> String {
    match eol {
        Eol::Lf => lf_text.to_string(),
        Eol::Crlf => lf_text.replace('\n', "\r\n"),
    }
}

/// Build an LF-normalized copy of `raw` plus a boundary map: `map[i]` is the
/// raw byte offset where the normalized byte/char starting at offset `i`
/// begins (for a `\r\n` pair the `\n` maps to the `\r` byte, so a normalized
/// range always covers whole raw line endings); `map[norm.len()] == raw.len()`.
fn normalize_for_match(raw: &str) -> (String, Vec<usize>) {
    let bytes = raw.as_bytes();
    let mut text = String::with_capacity(raw.len());
    let mut map: Vec<usize> = Vec::with_capacity(raw.len() + 1);
    let mut i = 0usize;
    while i < bytes.len() {
        let raw_start = i;
        let ch = if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 1; // drop the '\r'; the '\n' stands for the CRLF pair
            '\n'
        } else {
            raw[i..].chars().next().unwrap()
        };
        let len = raw[i..].chars().next().unwrap().len_utf8();
        for _ in 0..len {
            map.push(raw_start);
        }
        text.push(ch);
        i += len;
    }
    map.push(raw.len());
    (text, map)
}

/// The EOL the replacement text should use: the EOL of the replaced region if
/// it contains a line break, otherwise the file's dominant EOL.
fn replacement_eol(raw_matched: &str, file_eol: Eol) -> Eol {
    match raw_matched.find('\n') {
        Some(i) if i > 0 && raw_matched.as_bytes()[i - 1] == b'\r' => Eol::Crlf,
        Some(_) => Eol::Lf,
        None => file_eol,
    }
}

/// Splice `replacement` (LF-normalized) into `raw` at each normalized match
/// position, preserving all bytes outside the matched regions.
fn splice_replacements(raw: &str, norm_map: &[usize], positions: &[usize], old_len: usize, replacement: &str, file_eol: Eol) -> String {
    let mut out = String::with_capacity(raw.len() + replacement.len());
    let mut raw_cursor = 0usize;
    for &pos in positions {
        let raw_start = norm_map[pos];
        let raw_end = norm_map[pos + old_len];
        out.push_str(&raw[raw_cursor..raw_start]);
        let eol = replacement_eol(&raw[raw_start..raw_end], file_eol);
        out.push_str(&apply_eol(replacement, eol));
        raw_cursor = raw_end;
    }
    out.push_str(&raw[raw_cursor..]);
    out
}

/// For a missing old_string, point at the most similar line (D5 helpful error).
fn closest_line_hint(content: &str, needle: &str) -> Option<String> {
    let target = needle.lines().next()?.trim();
    if target.is_empty() {
        return None;
    }
    let target_chars: Vec<char> = target.chars().collect();
    let mut best: Option<(f64, usize, &str)> = None;
    for (i, line) in content.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let l_chars: Vec<char> = l.chars().collect();
        let prefix = l_chars.iter().zip(target_chars.iter()).take_while(|(a, b)| a == b).count();
        let suffix = l_chars.iter().rev().zip(target_chars.iter().rev()).take_while(|(a, b)| a == b).count();
        let ratio = (prefix + suffix) as f64 / target_chars.len().max(1) as f64;
        if best.map(|(b, _, _)| ratio > b).unwrap_or(true) {
            best = Some((ratio, i, line));
        }
    }
    best.filter(|(ratio, _, _)| *ratio >= 0.3).map(|(_, i, line)| format!("line {}: {}", i + 1, line.chars().take(120).collect::<String>()))
}

/// Minimal line diff: common prefix/suffix trimmed, changed block shown with line numbers.
pub fn make_diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix && suffix < b.len() - prefix && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    let old_end = a.len() - suffix;
    let new_end = b.len() - suffix;
    let mut out = String::new();
    out.push_str(&format!("@@ -{},{} +{},{} @@\n", prefix + 1, old_end - prefix, prefix + 1, new_end - prefix));
    for (i, line) in a[prefix..old_end].iter().enumerate() {
        out.push_str(&format!("-{:>5}| {line}\n", prefix + i + 1));
    }
    for (i, line) in b[prefix..new_end].iter().enumerate() {
        out.push_str(&format!("+{:>5}| {line}\n", prefix + i + 1));
    }
    out.trim_end_matches('\n').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str, content: &str) -> (ToolCtx, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tea_edit_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("file.txt");
        std::fs::write(&path, content).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        (ctx, path)
    }

    #[tokio::test]
    async fn requires_read_before_edit() {
        let (ctx, _path) = setup("noread", "hello world\n");
        let call = ToolCall { id: "c1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "world", "new_string": "tea"}) };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("read-before-edit"));
    }

    #[tokio::test]
    async fn exact_unique_replace_and_diff() {
        let (ctx, path) = setup("unique", "line1\nhello world\nline3\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let call = ToolCall { id: "c1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "world", "new_string": "tea"}) };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert!(r.preview.contains("+    2| hello tea"));
        assert!(r.preview.contains("-    2| hello world"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "line1\nhello tea\nline3\n");
    }

    #[tokio::test]
    async fn edit_reports_pre_image_handle_and_existed() {
        let (ctx, _path) = setup("preimage", "line1\nhello world\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let call = ToolCall { id: "c1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "world", "new_string": "tea"}) };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(r.pre_images.len(), 1);
        let pre = &r.pre_images[0];
        assert_eq!(pre.path, "file.txt");
        assert!(pre.existed);
        let handle = pre.handle.clone().expect("edit must report a pre-image handle");
        assert_eq!(r.artifact.as_deref(), Some(handle.as_str()), "legacy artifact field stays in sync");
        let saved = crate::artifact::ArtifactStore::new(&ctx.artifact_dir).load(&handle).unwrap();
        assert_eq!(saved, "line1\nhello world\n");
        assert_eq!(r.pre_images, vec![PreImage { path: "file.txt".into(), handle: Some(handle), existed: true }]);
    }

    #[tokio::test]
    async fn ambiguous_match_is_rejected() {
        let (ctx, _p) = setup("ambig", "a\na\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let call = ToolCall { id: "c1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "a", "new_string": "b"}) };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("matched 2 times"));
    }

    #[tokio::test]
    async fn replace_all_works() {
        let (ctx, path) = setup("all", "a\na\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let call = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": "a", "new_string": "b", "replace_all": true}),
        };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "b\nb\n");
    }

    #[tokio::test]
    async fn partial_read_allows_only_in_range_edit() {
        let (ctx, path) = setup("partial_range", "l1\nl2\nl3\nl4\nl5\n");
        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt", "offset": 1, "limit": 2}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let outside = ToolCall { id: "c1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "l4", "new_string": "X"}) };
        let r = EditTool.execute(&outside, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("partially read"), "{}", r.preview);
        let inside = ToolCall { id: "c2".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "l2", "new_string": "L2"}) };
        let r = EditTool.execute(&inside, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "l1\nL2\nl3\nl4\nl5\n");
    }

    #[tokio::test]
    async fn external_change_after_read_rejects_edit_and_read_dedupes() {
        let (ctx, path) = setup("external_change", "alpha\nbeta\n");
        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        let first = crate::read::ReadTool.execute(&read, &ctx).await;
        assert!(first.preview.contains("alpha"));
        // D16: reading an unchanged file again does not re-inject the full content.
        let second = crate::read::ReadTool.execute(&read, &ctx).await;
        assert!(second.preview.contains("[unchanged]"), "{}", second.preview);
        // External modification invalidates the ledger.
        std::fs::write(&path, "alpha\ngamma\n").unwrap();
        let edit = ToolCall { id: "c1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "gamma", "new_string": "delta"}) };
        let r = EditTool.execute(&edit, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("changed since last read"), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "alpha\ngamma\n");
    }

    #[tokio::test]
    async fn missing_old_string_reports_closest_line() {
        let (ctx, _path) = setup("closest", "line one\nhello world\nline three\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let call = ToolCall { id: "c1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "hello wrld", "new_string": "x"}) };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("Closest line: line 2: hello world"), "{}", r.preview);
    }

    #[tokio::test]
    async fn crlf_multiline_edit_from_read_output_preserves_crlf() {
        let original = "fn main() {\r\n    one();\r\n    two();\r\n}\r\n";
        let (ctx, path) = setup("crlf_multiline", original);
        // read displays LF text (no \r), so the model copies LF old_string.
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        let rr = crate::read::ReadTool.execute(&read, &ctx).await;
        assert!(!rr.status.is_error(), "{}", rr.preview);
        assert!(!rr.preview.contains('\r'), "read output must stay LF: {:?}", rr.preview);
        assert!(rr.preview.contains("    2|     one();"), "{}", rr.preview);

        let call = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({
                "path": "file.txt",
                "old_string": "    one();\n    two();",
                "new_string": "    one();\n    three();\n    four();"
            }),
        };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        let expected = "fn main() {\r\n    one();\r\n    three();\r\n    four();\r\n}\r\n";
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        // Diff output stays LF-clean.
        assert!(!r.preview.contains('\r'), "diff must stay LF: {:?}", r.preview);
        assert!(r.preview.contains("+    3|     three();"), "{}", r.preview);

        // Pre-image stored for revert is the exact original CRLF bytes.
        let handle = r.artifact.clone().expect("edit must return a pre-image handle");
        let saved = crate::artifact::ArtifactStore::new(&ctx.artifact_dir).load(&handle).unwrap();
        assert_eq!(saved, original);

        // Single-line edit on the same CRLF file still works and keeps CRLF.
        let single =
            ToolCall { id: "c2".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "fn main()", "new_string": "fn start()"}) };
        let r2 = EditTool.execute(&single, &ctx).await;
        assert!(!r2.status.is_error(), "{}", r2.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fn start() {\r\n    one();\r\n    three();\r\n    four();\r\n}\r\n");
    }

    #[tokio::test]
    async fn crlf_replace_all_and_crlf_old_string_normalization() {
        let (ctx, path) = setup("crlf_replace_all", "a\r\nb\r\na\r\nb\r\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        crate::read::ReadTool.execute(&read, &ctx).await;

        // Model supplies old_string with CRLF line endings; replacement stays CRLF.
        let call = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({
                "path": "file.txt",
                "old_string": "a\r\nb",
                "new_string": "x\ny",
                "replace_all": true
            }),
        };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x\r\ny\r\nx\r\ny\r\n");
    }

    #[tokio::test]
    async fn lf_file_with_crlf_old_string_keeps_lf() {
        // Existing LF behavior: LF files stay LF even if the model sends CRLF text.
        let (ctx, path) = setup("lf_crlf_old", "l1\nl2\nl3\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let call =
            ToolCall { id: "c1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "l1\r\nl2", "new_string": "L1\r\nL2"}) };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "L1\nL2\nl3\n");
    }

    /// INV-B-11: with `replace_all`, EVERY modified line range must lie inside
    /// the recorded partial-read range; matching only the first occurrence let
    /// an edit rewrite unread lines.
    #[tokio::test]
    async fn regression_inv_b11_replace_all_requires_all_matches_to_be_read() {
        let (ctx, path) = setup("inv_b11", "head\nneedle\nmiddle\nmiddle2\nneedle\ntail\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt", "offset": 1, "limit": 2}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let call = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": "needle", "new_string": "X", "replace_all": true}),
        };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(r.status.is_error(), "second match on line 5 was never read: {}", r.preview);
        assert!(r.preview.contains("read-before-edit"), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "head\nneedle\nmiddle\nmiddle2\nneedle\ntail\n");

        // Once the unread region is read too, replace_all succeeds.
        let read2 = ToolCall { id: "r2".into(), name: "read".into(), arguments: json!({"path": "file.txt", "offset": 3, "limit": 4}) };
        crate::read::ReadTool.execute(&read2, &ctx).await;
        let r = EditTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "head\nX\nmiddle\nmiddle2\nX\ntail\n");
    }

    /// INV-B-28: `splice_replacements` over the LF-normalized view must
    /// produce exactly `raw[..start] + apply_eol(new) + raw[end..]` for every
    /// occurrence, keep all bytes outside matches untouched, and its
    /// normalized view must equal `norm.replace(old, new)`.
    mod inv_b28_props {
        use super::super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        fn chars_strategy() -> impl Strategy<Value = String> {
            prop::collection::vec(prop_oneof![Just('a'), Just('b'), Just(' '), Just('\n'), Just('\r'), Just('中'), Just('😀'), Just('\t')], 0..30)
                .prop_map(|v| v.into_iter().collect())
        }

        fn lf_strategy() -> impl Strategy<Value = String> {
            prop::collection::vec(prop_oneof![Just('a'), Just('b'), Just(' '), Just('\n'), Just('中'), Just('😀'), Just('\t')], 0..10)
                .prop_map(|v| v.into_iter().collect())
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            #[test]
            fn prop_inv_b28_splice_preserves_bytes_and_matches_normalized_replace(
                raw in chars_strategy(),
                start_frac in 0usize..100,
                len_frac in 1usize..30,
                replacement in lf_strategy(),
            ) {
                let (norm, map) = normalize_for_match(&raw);
                let total_chars = norm.chars().count();
                prop_assume!(total_chars > 0);
                let start_char = start_frac % total_chars;
                let old_chars = (len_frac % (total_chars - start_char).max(1)).max(1).min(total_chars - start_char);
                let byte_start = norm.char_indices().nth(start_char).map(|(b, _)| b).unwrap_or(norm.len());
                let byte_end = norm.char_indices().nth(start_char + old_chars).map(|(b, _)| b).unwrap_or(norm.len());
                prop_assume!(byte_start < byte_end);
                let old = &norm[byte_start..byte_end];
                let positions: Vec<usize> = norm.match_indices(old).map(|(i, _)| i).collect();
                prop_assume!(!positions.is_empty());
                let file_eol = detect_eol(&raw);
                let out = splice_replacements(&raw, &map, &positions, old.len(), &replacement, file_eol);

                // 1. Independent byte-exact reconstruction from the match ranges.
                let mut expected = String::new();
                let mut cursor = 0usize;
                for &pos in &positions {
                    let raw_start = map[pos];
                    let raw_end = map[pos + old.len()];
                    prop_assert!(raw_start >= cursor && raw_end >= raw_start && raw_end <= raw.len());
                    prop_assert!(raw.is_char_boundary(raw_start) && raw.is_char_boundary(raw_end));
                    expected.push_str(&raw[cursor..raw_start]);
                    let eol = replacement_eol(&raw[raw_start..raw_end], file_eol);
                    expected.push_str(&apply_eol(&replacement, eol));
                    cursor = raw_end;
                }
                expected.push_str(&raw[cursor..]);
                prop_assert_eq!(&out, &expected);

                // 2. On the normalized view the splice is a plain replace_all.
                //    Exception: a lone `\r` immediately before an inserted `\n`
                //    forms a new CRLF that normalize_newlines then collapses.
                let no_lone_cr = raw.char_indices().all(|(i, c)| c != '\r' || raw[i + 1..].starts_with('\n'));
                if no_lone_cr {
                    let expected_norm = norm.replace(old, &replacement);
                    prop_assert_eq!(normalize_newlines(&out), expected_norm);
                }

                // 3. Prefix before the first match and suffix after the last
                // match are byte-identical to the original raw bytes.
                let first = map[positions[0]];
                let last = map[positions[positions.len() - 1] + old.len()];
                prop_assert_eq!(&out[..first], &raw[..first]);
                prop_assert!(out.ends_with(&raw[last..]));

                // 4. `old`→`old` with identical text is the identity on
                //    uniform-EOL files. (Documented caveat: a match spanning
                //    mixed EOLs is re-encoded in the EOL of its first newline.)
                let crlf_count = raw.matches("\r\n").count();
                let bare_lf = raw.replace("\r\n", "").matches('\n').count();
                if crlf_count == 0 || bare_lf == 0 {
                    let ident = splice_replacements(&raw, &map, &positions, old.len(), old, file_eol);
                    prop_assert_eq!(&ident, &raw);
                }

            }

            #[test]
            fn prop_inv_b28_normalize_for_match_map_is_bounded_monotone(raw in chars_strategy()) {
                let (norm, map) = normalize_for_match(&raw);
                prop_assert_eq!(map.len(), norm.len() + 1);
                prop_assert_eq!(*map.last().unwrap(), raw.len());
                prop_assert!(map.windows(2).all(|w| w[0] <= w[1]));
                for &m in &map {
                    prop_assert!(m <= raw.len());
                    prop_assert!(raw.is_char_boundary(m));
                }
                prop_assert_eq!(normalize_newlines(&raw), norm);
            }
        }
    }
}

#[cfg(test)]
#[path = "edit_props.rs"]
mod props;
