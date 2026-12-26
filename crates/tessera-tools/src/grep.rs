use crate::glob::{relative_display, walk_files};
use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tessera_protocol::{ToolCall, ToolResult, ToolSpec};

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 500;
const MAX_WALK_FILES: usize = 20_000;

pub struct GrepTool;

#[async_trait]
impl Tool for GrepTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "grep".into(),
            description: "Search file contents for a literal string (not regex). Returns path:line: text, capped at 100 matches by default; lines truncated to 500 chars. Skips binary files and .git/target/node_modules/.tessera.".into(),
            schema: schema_object(
                json!({
                    "query": {"type": "string"},
                    "path": {"type": "string", "description": "file or directory relative to workspace (default .)"},
                    "case_sensitive": {"type": "boolean", "description": "default true"},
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
        let Some(query) = arg_str(&call.arguments, "query") else {
            return missing_arg_error(&call.id, "grep", "query");
        };
        if query.is_empty() {
            return ToolResult::error(&call.id, "query must not be empty");
        }
        let case_sensitive = call
            .arguments
            .get("case_sensitive")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let max_matches = call
            .arguments
            .get("max_matches")
            .and_then(|v| v.as_u64())
            .unwrap_or(100)
            .clamp(1, 1000) as usize;
        let base = arg_str(&call.arguments, "path").unwrap_or_else(|| ".".to_string());
        let base_path = ctx.resolve(&base);
        let Ok(cwd_canon) = std::fs::canonicalize(ctx.cwd.as_path()) else {
            return ToolResult::error(&call.id, "workspace root is not accessible");
        };
        let Ok(base_canon) = std::fs::canonicalize(&base_path) else {
            return ToolResult::error(&call.id, format!("path not found: {base}"));
        };
        if !base_canon.starts_with(&cwd_canon) {
            return ToolResult::error(&call.id, format!("path escapes workspace: {base}"));
        }

        let files: Vec<std::path::PathBuf> = if base_canon.is_file() {
            vec![base_canon.clone()]
        } else {
            walk_files(&base_canon, MAX_WALK_FILES)
        };
        let needle = if case_sensitive { query.clone() } else { query.to_lowercase() };
        let mut matches: Vec<String> = Vec::new();
        let mut hit_cap = false;
        'files: for f in files {
            let Ok(meta) = std::fs::metadata(&f) else {
                continue;
            };
            if meta.len() > MAX_FILE_BYTES {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&f) else {
                continue; // binary or non-UTF8
            };
            let rel = relative_display(&cwd_canon, &f);
            for (i, line) in content.lines().enumerate() {
                let hay = if case_sensitive { line.to_string() } else { line.to_lowercase() };
                if hay.contains(&needle) {
                    if matches.len() >= max_matches {
                        hit_cap = true;
                        break 'files;
                    }
                    let snippet: String = line.chars().take(MAX_LINE_CHARS).collect();
                    matches.push(format!("{rel}:{}: {snippet}", i + 1));
                }
            }
        }
        let mut out = if matches.is_empty() {
            format!("no matches for `{query}` under {base}")
        } else {
            matches.join("\n")
        };
        if hit_cap {
            out.push_str(&format!(
                "\n[truncated: stopped at {max_matches} matches; narrow path or query]"
            ));
        }
        let mut r = ToolResult::ok(&call.id, out);
        r.truncated = hit_cap;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn greps_case_sensitivity_and_cap() {
        let dir = std::env::temp_dir().join(format!("tessera_grep_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn Needle() {}\nlet x = 1;\nneedle again\n").unwrap();
        std::fs::write(dir.join("b.txt"), "nothing here\n").unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let call = ToolCall {
            id: "c1".into(),
            name: "grep".into(),
            arguments: json!({"query": "Needle"}),
        };
        let r = GrepTool.execute(&call, &ctx).await;
        assert_eq!(r.status, tessera_protocol::ToolStatus::Ok);
        assert!(r.preview.contains("src/a.rs:1"));
        assert!(!r.preview.contains("src/a.rs:3"));
        let ci = ToolCall {
            id: "c2".into(),
            name: "grep".into(),
            arguments: json!({"query": "needle", "case_sensitive": false}),
        };
        let r = GrepTool.execute(&ci, &ctx).await;
        assert!(r.preview.contains("src/a.rs:1") && r.preview.contains("src/a.rs:3"));
        let capped = ToolCall {
            id: "c3".into(),
            name: "grep".into(),
            arguments: json!({"query": "needle", "case_sensitive": false, "max_matches": 1}),
        };
        let r = GrepTool.execute(&capped, &ctx).await;
        assert!(r.truncated);
        assert!(r.preview.contains("stopped at 1 matches"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
