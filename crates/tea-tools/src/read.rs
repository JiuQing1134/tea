use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

pub struct ReadTool;

const MAX_READ_BYTES: usize = 50_000;

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read".into(),
            description: "Read a text file. Returns numbered lines (max 2000 lines / 50KB). Use offset/limit for large files. Always read before editing."
                .into(),
            schema: schema_object(
                json!({
                    "path": {"type": "string", "description": "File path (relative to cwd or absolute)"},
                    "offset": {"type": "integer", "description": "1-based first line (default 1)"},
                    "limit": {"type": "integer", "description": "Max lines to return (default 2000)"}
                }),
                &["path"],
            ),
            read_only: true,
            parallel_safe: true,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(path_str) = arg_str(&call.arguments, "path") else {
            return missing_arg_error(&call.id, "read", "path");
        };
        let path = ctx.resolve(&path_str);
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => return ToolResult::error(&call.id, format!("read failed: {path_str}: {e}")),
        };
        let fp = FileFingerprint::from_bytes(&path, content.as_bytes());
        let offset = call.arguments.get("offset").and_then(|v| v.as_u64()).unwrap_or(1).max(1) as usize;
        let limit = call.arguments.get("limit").and_then(|v| v.as_u64()).unwrap_or(2000).clamp(1, 2000) as usize;
        // Display convention: lines are shown LF-normalized (`lines()` strips
        // `\r\n` and any trailing `\r`), so text copied from read output is LF.
        // `edit` and `apply_patch` normalize the other way and preserve each
        // file's on-disk newline style, so LF old_strings work on CRLF files.
        let lines: Vec<&str> = content.lines().collect();
        let total = lines.len();
        let start = (offset - 1).min(total);
        let end = (start + limit).min(total);
        let full_requested = start == 0 && end == total;

        // D16: avoid re-injecting an unchanged file that was already fully read.
        if full_requested {
            if let Ok(ledger) = ctx.ledger.lock() {
                if ledger.is_full_read_unchanged(&path, &fp) {
                    return ToolResult::ok(
                        &call.id,
                        format!(
                            "[unchanged] {path_str} has not changed since your last full read ({} bytes, sha256 {}…). Reuse the earlier content or request specific offset/limit.",
                            fp.size,
                            fp.short_hash()
                        ),
                    );
                }
            }
        }

        let mut out = String::new();
        let mut byte_limited = false;
        let mut any_line_truncated = false;
        let mut last_line = start;
        for (i, line) in lines[start..end].iter().enumerate() {
            let n = start + i + 1;
            let mut l = line.chars().take(2000).collect::<String>();
            if line.chars().count() > 2000 {
                l.push_str(" ...[line truncated]");
                any_line_truncated = true;
            }
            let row = format!("{n:>5}| {l}\n");
            if out.len() + row.len() > MAX_READ_BYTES {
                byte_limited = true;
                break;
            }
            out.push_str(&row);
            last_line = n;
        }
        // A line cut at 2000 chars was NOT shown in full: the model must not
        // get `full_read` credit for it (nor the "[unchanged]" shortcut).
        let full_read = full_requested && !byte_limited && !any_line_truncated && last_line == end;
        let range = if full_read { None } else { Some((start + 1, last_line.max(start + 1))) };
        if start < end || full_read {
            if let Ok(mut ledger) = ctx.ledger.lock() {
                ledger.record_read(&path, fp, full_read, range);
            }
        }
        let mut result = ToolResult::ok(&call.id, out.trim_end_matches('\n').to_string());
        let more_lines = last_line < end;
        if more_lines || end < total || byte_limited || any_line_truncated {
            result.truncated = true;
            if more_lines || end < total || byte_limited {
                let next = if last_line == 0 { offset } else { last_line + 1 };
                result
                    .preview
                    .push_str(&format!("\n[truncated: showing lines {}..{} of {}; next offset={next}]", offset.min(total.max(1)), last_line, total));
            }
            if any_line_truncated {
                result
                    .preview
                    .push_str("\n[note: at least one line exceeded 2000 chars and was display-truncated; the file was NOT recorded as fully read]");
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str, content: &str) -> (ToolCtx, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tea_read_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("file.txt");
        std::fs::write(&path, content).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        (ctx, path)
    }

    fn read_call(args: serde_json::Value) -> ToolCall {
        ToolCall { id: "r1".into(), name: "read".into(), arguments: args }
    }

    /// INV-B-16: a line cut at 2000 chars for display must NOT mark the file as
    /// fully read (and must set `truncated` and say so).
    #[tokio::test]
    async fn regression_inv_b16_display_truncated_line_is_not_a_full_read() {
        let long = "x".repeat(2500);
        let (ctx, path) = setup("inv_b16", &format!("{long}\n"));
        let r = ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx).await;
        assert!(r.preview.contains("[line truncated]"), "{}", r.preview);
        assert!(r.truncated, "display-truncated line must set truncated: {}", r.preview);
        {
            let ledger = ctx.ledger.lock().unwrap();
            let fp = FileFingerprint::read(&path);
            assert!(!ledger.is_full_read_unchanged(&path, &fp), "display-truncated content must not be recorded as a full read");
            // The recorded range covers the shown line so partial-read edits of
            // line 1 remain possible.
            assert_eq!(ledger.decide_edit(&path, &fp, 2, 2, "w"), LedgerDecision::Partial);
            assert_eq!(ledger.decide_edit(&path, &fp, 1, 1, "w"), LedgerDecision::Ok);
        }
        // A second read does not answer with the "[unchanged]" shortcut.
        let r2 = ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx).await;
        assert!(!r2.preview.starts_with("[unchanged]"), "{}", r2.preview);

        // A short file still records a full read.
        let (ctx2, path2) = setup("inv_b16_short", "a\nb\n");
        let r = ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx2).await;
        assert!(!r.truncated, "{}", r.preview);
        let fp2 = FileFingerprint::read(&path2);
        assert!(ctx2.ledger.lock().unwrap().is_full_read_unchanged(&path2, &fp2));
    }

    /// A read whose offset is past EOF shows nothing and must not record a
    /// bogus `(total+1, total+1)` range.
    #[tokio::test]
    async fn regression_inv_b16_read_past_eof_records_no_range() {
        let (ctx, path) = setup("inv_b16_eof", "a\nb\n");
        let r = ReadTool.execute(&read_call(json!({"path": "file.txt", "offset": 99})), &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        let fp = FileFingerprint::read(&path);
        let ledger = ctx.ledger.lock().unwrap();
        assert_eq!(ledger.decide_edit(&path, &fp, 1, 1, "w"), LedgerDecision::Unseen);
    }
}
