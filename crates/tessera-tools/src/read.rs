use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tessera_protocol::{ToolCall, ToolResult, ToolSpec};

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
        let limit = call
            .arguments
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(2000)
            .clamp(1, 2000) as usize;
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
        let mut last_line = start;
        for (i, line) in lines[start..end].iter().enumerate() {
            let n = start + i + 1;
            let mut l = line.chars().take(2000).collect::<String>();
            if line.chars().count() > 2000 {
                l.push_str(" ...[line truncated]");
            }
            let row = format!("{n:>5}| {l}\n");
            if out.len() + row.len() > MAX_READ_BYTES {
                byte_limited = true;
                break;
            }
            out.push_str(&row);
            last_line = n;
        }
        let full_read = full_requested && !byte_limited && last_line == end;
        let range = if full_read { None } else { Some((start + 1, last_line.max(start + 1))) };
        if let Ok(mut ledger) = ctx.ledger.lock() {
            ledger.record_read(&path, fp, full_read, range);
        }
        let mut result = ToolResult::ok(&call.id, out.trim_end_matches('\n').to_string());
        let more_lines = last_line < end;
        if more_lines || end < total || byte_limited {
            result.truncated = true;
            let next = if last_line == 0 { offset } else { last_line + 1 };
            result.preview.push_str(&format!(
                "\n[truncated: showing lines {}..{} of {}; next offset={next}]",
                offset.min(total.max(1)),
                last_line,
                total
            ));
        }
        result
    }
}
