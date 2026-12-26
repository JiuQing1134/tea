use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use std::path::{Path, PathBuf};
use tessera_protocol::{ToolCall, ToolResult, ToolSpec};

pub const WALK_SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".tessera", ".venv", "__pycache__"];
const MAX_WALK_FILES: usize = 20_000;

pub struct GlobTool;

#[async_trait]
impl Tool for GlobTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "glob".into(),
            description: "List files under the workspace matching a glob pattern (*, **, ?). Skips .git/target/node_modules/.tessera. Prefer this over shell find/ls for locating files.".into(),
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
        let Some(pattern) = arg_str(&call.arguments, "pattern") else {
            return missing_arg_error(&call.id, "glob", "pattern");
        };
        let base = arg_str(&call.arguments, "path").unwrap_or_else(|| ".".to_string());
        let max_results = call
            .arguments
            .get("max_results")
            .and_then(|v| v.as_u64())
            .unwrap_or(200)
            .clamp(1, 5000) as usize;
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
        let files = walk_files(&base_canon, MAX_WALK_FILES);
        let mut matches: Vec<String> = Vec::new();
        for f in files {
            let rel = relative_display(&cwd_canon, &f);
            if glob_match(&pattern, &rel) {
                matches.push(rel);
            }
        }
        matches.sort();
        matches.dedup();
        let total = matches.len();
        let truncated = total > max_results;
        matches.truncate(max_results);
        let mut out = if matches.is_empty() {
            format!("no files matched pattern `{pattern}` under {base}")
        } else {
            matches.join("\n")
        };
        if truncated {
            out.push_str(&format!(
                "\n[truncated: showing {max_results} of {total} matches; narrow the pattern or path]"
            ));
        }
        let mut r = ToolResult::ok(&call.id, out);
        r.truncated = truncated;
        r
    }
}

/// Deterministically walk files under `root`, skipping vendored/VCS dirs.
pub fn walk_files(root: &Path, max_files: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for p in entries {
            if out.len() >= max_files {
                return out;
            }
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if p.is_dir() {
                if WALK_SKIP_DIRS.contains(&name) {
                    continue;
                }
                stack.push(p);
            } else if p.is_file() {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Path relative to the workspace root with forward slashes.
pub fn relative_display(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

/// Supports `*`, `?`, `**` across path segments. A pattern without `/` also
/// matches the basename at any depth (e.g. `*.rs`).
pub fn glob_match(pattern: &str, path: &str) -> bool {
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

fn match_segments(pat: &[&str], seg: &[&str]) -> bool {
    match (pat.first(), seg.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            match_segments(&pat[1..], seg)
                || (!seg.is_empty() && match_segments(pat, &seg[1..]))
        }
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
    async fn glob_tool_lists_and_restricts_workspace() {
        let dir = std::env::temp_dir().join(format!("tessera_glob_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "").unwrap();
        std::fs::write(dir.join("README.md"), "hi").unwrap();
        std::fs::write(dir.join(".git/config"), "x").unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let call = ToolCall {
            id: "c1".into(),
            name: "glob".into(),
            arguments: json!({"pattern": "**/*.rs"}),
        };
        let r = GlobTool.execute(&call, &ctx).await;
        assert_eq!(r.status, tessera_protocol::ToolStatus::Ok);
        assert!(r.preview.contains("src/main.rs"));
        assert!(r.preview.contains("src/lib.rs"));
        assert!(!r.preview.contains("README.md"));
        let escape = ToolCall {
            id: "c2".into(),
            name: "glob".into(),
            arguments: json!({"pattern": "*.rs", "path": "../../"}),
        };
        let r = GlobTool.execute(&escape, &ctx).await;
        assert!(r.preview.contains("escapes workspace") || r.preview.contains("path not found"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
