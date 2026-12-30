use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use std::path::{Path, PathBuf};
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

pub const WALK_SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".tea", ".venv", "__pycache__"];
const MAX_WALK_FILES: usize = 20_000;

pub struct GlobTool;

impl GlobTool {
    /// Implementation of the tool with an injectable walk cap (the public
    /// `execute` uses [`MAX_WALK_FILES`]; tests use a small cap).
    async fn run(&self, call: &ToolCall, ctx: &ToolCtx, max_walk_files: usize) -> ToolResult {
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
        let (files, walk_truncated) = walk_files(&base_canon, max_walk_files);
        let mut matches: Vec<String> = Vec::new();
        for f in files {
            let rel = relative_display(display_root, &f);
            if glob_match(&pattern, &rel) {
                matches.push(rel);
            }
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
        self.run(call, ctx, MAX_WALK_FILES).await
    }
}

/// Deterministically walk files under `root`, skipping vendored/VCS dirs.
///
/// Returns `(files, truncated)`: `files` holds at most `max_files` paths in
/// sorted order, and `truncated` is `true` only when the tree contains at
/// least one more file beyond the cap (i.e. the listing is incomplete).
pub fn walk_files(root: &Path, max_files: usize) -> (Vec<PathBuf>, bool) {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut truncated = false;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for p in entries {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            // Never follow symlinks (or Windows junctions): a workspace can
            // contain `docs -> /home/user/.ssh` or `loop -> .`, which would
            // otherwise leak files outside the workspace or loop forever.
            // `symlink_metadata` does not follow the final component.
            let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if WALK_SKIP_DIRS.contains(&name) {
                    continue;
                }
                stack.push(p);
            } else if ft.is_file() {
                if out.len() >= max_files {
                    truncated = true;
                    break;
                }
                out.push(p);
            }
        }
        if truncated {
            break;
        }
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
