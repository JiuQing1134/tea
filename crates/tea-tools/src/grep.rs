use crate::glob::{display_root, relative_display, walk_files};
use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 500;
const MAX_WALK_FILES: usize = 20_000;

pub struct GrepTool;

/// How a grep query is matched against each line.
enum Matcher {
    /// Literal substring. Case-insensitive mode lowercases both sides.
    Literal { needle: String, case_sensitive: bool },
    /// Regular expression in Rust `regex` syntax (linear-time engine).
    Regex(regex::Regex),
}

impl Matcher {
    fn is_match(&self, line: &str) -> bool {
        match self {
            Matcher::Literal { needle, case_sensitive } => {
                if *case_sensitive {
                    line.contains(needle)
                } else {
                    line.to_lowercase().contains(needle)
                }
            }
            Matcher::Regex(re) => re.is_match(line),
        }
    }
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

        let (files, walk_truncated): (Vec<std::path::PathBuf>, bool) =
            if base_canon.is_file() { (vec![base_canon.clone()], false) } else { walk_files(&base_canon, max_walk_files) };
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
            let rel = relative_display(display_root, &f);
            for (i, line) in content.lines().enumerate() {
                if matcher.is_match(line) {
                    if matches.len() >= max_matches {
                        hit_cap = true;
                        break 'files;
                    }
                    let snippet: String = line.chars().take(MAX_LINE_CHARS).collect();
                    matches.push(format!("{rel}:{}: {snippet}", i + 1));
                }
            }
        }
        let mut out = if matches.is_empty() { format!("no matches for `{query}` under {base}") } else { matches.join("\n") };
        if hit_cap {
            out.push_str(&format!("\n[truncated: stopped at {max_matches} matches; narrow path or query]"));
        }
        if walk_truncated {
            out.push_str(&format!("\n[walk truncated at {max_walk_files} files; results may be incomplete — narrow path]"));
        }
        let mut r = ToolResult::ok(&call.id, out);
        r.truncated = hit_cap || walk_truncated;
        r
    }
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
        self.run(call, ctx, MAX_WALK_FILES)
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
}

#[cfg(test)]
#[path = "grep_props.rs"]
mod props;
