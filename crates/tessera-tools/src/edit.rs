use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tessera_protocol::{ToolCall, ToolResult, ToolSpec};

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
        let replace_all = call
            .arguments
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let path = ctx.resolve(&path_str);

        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => return ToolResult::error(&call.id, format!("read failed: {path_str}: {e}")),
        };
        let current_fp = FileFingerprint::from_bytes(&path, content.as_bytes());
        let matches = content.matches(&old_string).count();
        if matches == 0 {
            let hint = closest_line_hint(&content, &old_string)
                .map(|h| format!(" Closest line: {h}."))
                .unwrap_or_default();
            return ToolResult::error(
                &call.id,
                format!(
                    "old_string not found in {path_str} ({} lines).{hint} Read the file again and copy the exact text.",
                    content.lines().count()
                ),
            );
        }
        if matches > 1 && !replace_all {
            return ToolResult::error(
                &call.id,
                format!(
                    "old_string matched {matches} times in {path_str}; provide more context or set replace_all=true"
                ),
            );
        }

        // read-before-edit v2: fingerprint + full/partial range + writer claim.
        let pos = content.find(&old_string).unwrap_or(0);
        let start_line = content[..pos].bytes().filter(|b| *b == b'\n').count() + 1;
        let end_line = start_line + old_string.lines().count().max(1) - 1;
        {
            let mut ledger = match ctx.ledger.lock() {
                Ok(l) => l,
                Err(_) => return ToolResult::error(&call.id, "internal ledger error"),
            };
            let decision = ledger.decide_edit(&path, &current_fp, start_line, end_line, &call.id);
            if !decision.is_ok() {
                return ToolResult::error(&call.id, decision.message(&path_str, "edit"));
            }
            if let Err(d) = ledger.claim(&path, &call.id) {
                return ToolResult::error(&call.id, d.message(&path_str, "edit"));
            }
        }

        let pre_image = crate::artifact::ArtifactStore::new(&ctx.artifact_dir)
            .save(&content)
            .ok();
        let new_content = if replace_all {
            content.replace(&old_string, &new_string)
        } else {
            content.replacen(&old_string, &new_string, 1)
        };
        if let Err(e) = std::fs::write(&path, &new_content) {
            if let Ok(mut ledger) = ctx.ledger.lock() {
                ledger.release(&path, &call.id);
            }
            return ToolResult::error(&call.id, format!("write failed: {path_str}: {e}"));
        }
        let new_fp = FileFingerprint::from_bytes(&path, new_content.as_bytes());
        if let Ok(mut ledger) = ctx.ledger.lock() {
            ledger.release(&path, &call.id);
            ledger.record_written(&path, new_fp);
        }
        let diff = make_diff(&content, &new_content);
        let mut result = ToolResult::ok(&call.id, diff);
        result.truncated = result.preview.chars().count() > MAX_DIFF_CHARS;
        if result.truncated {
            let cut: String = result.preview.chars().take(MAX_DIFF_CHARS).collect();
            result.preview = format!("{cut}\n...[diff truncated]");
        }
        if let Some(h) = pre_image {
            result.preview.push_str(&format!(
                "\n[pre-image: {h}; use revert(path=\"{path_str}\", handle=\"{h}\") to undo]"
            ));
            result.artifact = Some(h);
        }
        result
    }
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
        let prefix = l_chars
            .iter()
            .zip(target_chars.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = l_chars
            .iter()
            .rev()
            .zip(target_chars.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let ratio = (prefix + suffix) as f64 / target_chars.len().max(1) as f64;
        if best.map(|(b, _, _)| ratio > b).unwrap_or(true) {
            best = Some((ratio, i, line));
        }
    }
    best.filter(|(ratio, _, _)| *ratio >= 0.3)
        .map(|(_, i, line)| format!("line {}: {}", i + 1, line.chars().take(120).collect::<String>()))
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
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_end = a.len() - suffix;
    let new_end = b.len() - suffix;
    let mut out = String::new();
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        prefix + 1,
        old_end - prefix,
        prefix + 1,
        new_end - prefix
    ));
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
        let dir = std::env::temp_dir().join(format!("tessera_edit_test_{name}_{}", std::process::id()));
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
        let call = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": "world", "new_string": "tessera"}),
        };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("read-before-edit"));
    }

    #[tokio::test]
    async fn exact_unique_replace_and_diff() {
        let (ctx, path) = setup("unique", "line1\nhello world\nline3\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let call = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": "world", "new_string": "tessera"}),
        };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert!(r.preview.contains("+    2| hello tessera"));
        assert!(r.preview.contains("-    2| hello world"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "line1\nhello tessera\nline3\n");
    }

    #[tokio::test]
    async fn ambiguous_match_is_rejected() {
        let (ctx, _p) = setup("ambig", "a\na\n");
        let read = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let call = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": "a", "new_string": "b"}),
        };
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
        let read = ToolCall {
            id: "r1".into(),
            name: "read".into(),
            arguments: json!({"path": "file.txt", "offset": 1, "limit": 2}),
        };
        crate::read::ReadTool.execute(&read, &ctx).await;
        let outside = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": "l4", "new_string": "X"}),
        };
        let r = EditTool.execute(&outside, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("partially read"), "{}", r.preview);
        let inside = ToolCall {
            id: "c2".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": "l2", "new_string": "L2"}),
        };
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
        let edit = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": "gamma", "new_string": "delta"}),
        };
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
        let call = ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": "hello wrld", "new_string": "x"}),
        };
        let r = EditTool.execute(&call, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("Closest line: line 2: hello world"), "{}", r.preview);
    }
}
