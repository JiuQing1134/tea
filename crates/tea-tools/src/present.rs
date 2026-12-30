use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use std::path::{Path, PathBuf};
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

const MAX_PATHS: usize = 20;

/// Hand deliverables (generated files / reports) to the user and record a
/// `deliverable/presented` session event.
pub struct PresentTool;

fn display_path(canon: &Path, cwd_canon: &Path, resolved: &Path) -> String {
    if let Ok(rel) = canon.strip_prefix(cwd_canon) {
        if !rel.as_os_str().is_empty() {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    resolved.to_string_lossy().to_string()
}

#[async_trait]
impl Tool for PresentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "present".into(),
            description: "Present deliverables (generated files/reports) to the user. Use this after finishing work to hand over the files that matter. Paths are relative to the workspace.".into(),
            schema: schema_object(
                json!({
                    "paths": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "maxItems": MAX_PATHS
                    },
                    "summary": {"type": "string"},
                    "kind": {"type": "string", "enum": ["files", "report", "diff"], "default": "files"}
                }),
                &["paths"],
            ),
            read_only: true,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let raw_paths = match call.arguments.get("paths") {
            Some(serde_json::Value::Array(arr)) => arr,
            Some(_) => return ToolResult::error(&call.id, "`paths` must be an array of strings"),
            None => return ToolResult::error(&call.id, "missing required parameter `paths`: provide at least one file path"),
        };
        if raw_paths.is_empty() {
            return ToolResult::error(&call.id, "`paths` must contain at least one file path");
        }
        if raw_paths.len() > MAX_PATHS {
            return ToolResult::error(&call.id, format!("too many paths: {} (max {MAX_PATHS})", raw_paths.len()));
        }
        let kind = call.arguments.get("kind").and_then(|v| v.as_str()).unwrap_or("files");
        if !matches!(kind, "files" | "report" | "diff") {
            return ToolResult::error(&call.id, format!("invalid `kind` `{kind}` (use files | report | diff)"));
        }
        let summary = arg_str(&call.arguments, "summary").unwrap_or_default();
        let cwd_canon: PathBuf = std::fs::canonicalize(ctx.cwd.as_path()).unwrap_or_else(|_| ctx.cwd.as_path().to_path_buf());

        let mut entries: Vec<serde_json::Value> = Vec::with_capacity(raw_paths.len());
        let mut preview = String::new();
        for (i, raw) in raw_paths.iter().enumerate() {
            let Some(raw) = raw.as_str().filter(|s| !s.trim().is_empty()) else {
                return ToolResult::error(&call.id, format!("paths[{i}] must be a non-empty string"));
            };
            let resolved = ctx.resolve(raw);
            let canon = match std::fs::canonicalize(&resolved) {
                Ok(p) => p,
                Err(_) => return ToolResult::error(&call.id, format!("file not found: {raw}")),
            };
            if ctx.workspace_contained && !canon.starts_with(&cwd_canon) {
                return ToolResult::error(&call.id, format!("path escapes workspace: {raw}"));
            }
            let bytes = match std::fs::metadata(&canon) {
                Ok(meta) => meta.len(),
                Err(_) => return ToolResult::error(&call.id, format!("file not found: {raw}")),
            };
            let display = display_path(&canon, &cwd_canon, &resolved);
            let title = canon.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| display.clone());
            if preview.is_empty() {
                preview.push_str(&format!("presented {} deliverable(s):", raw_paths.len()));
            }
            preview.push_str(&format!("\n- {} ({bytes} bytes)", display));
            entries.push(json!({"path": display, "title": title, "bytes": bytes}));
        }
        if !summary.trim().is_empty() {
            preview.push_str(&format!("\nSummary: {}", summary.trim()));
        }
        let id = format!("dlv_{}", call.id);
        if let Some(events) = &ctx.events {
            events(
                "deliverable/presented",
                json!({
                    "id": id,
                    "paths": entries,
                    "summary": summary,
                    "kind": kind,
                }),
            );
        }
        ToolResult::ok(&call.id, preview)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Recorded = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

    fn setup(name: &str) -> (ToolCtx, PathBuf, Recorded) {
        let base = std::env::temp_dir().join(format!("tea_present_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = recorded.clone();
        let mut ctx = ToolCtx::new(&ws, ws.join("artifacts"));
        ctx.events = Some(Arc::new(move |kind, data| {
            sink.lock().unwrap().push((kind.to_string(), data));
        }));
        (ctx, base, recorded)
    }

    fn call(args: serde_json::Value) -> ToolCall {
        ToolCall { id: "c1".into(), name: "present".into(), arguments: args }
    }

    #[tokio::test]
    async fn presents_existing_file_and_emits_event() {
        let (ctx, _base, recorded) = setup("ok");
        std::fs::write(ctx.cwd.join("report.md"), "hello world").unwrap();
        let r = PresentTool.execute(&call(json!({"paths": ["report.md"], "summary": "final report", "kind": "report"})), &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert!(r.preview.contains("presented 1 deliverable(s):"), "{}", r.preview);
        assert!(r.preview.contains("- report.md (11 bytes)"), "{}", r.preview);
        assert!(r.preview.contains("Summary: final report"), "{}", r.preview);
        let evs = recorded.lock().unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].0, "deliverable/presented");
        let d = &evs[0].1;
        assert_eq!(d["id"], "dlv_c1");
        assert_eq!(d["kind"], "report");
        assert_eq!(d["summary"], "final report");
        assert_eq!(d["paths"][0]["path"], "report.md");
        assert_eq!(d["paths"][0]["title"], "report.md");
        assert_eq!(d["paths"][0]["bytes"], 11);
    }

    #[tokio::test]
    async fn rejects_missing_file() {
        let (ctx, _base, recorded) = setup("missing");
        let r = PresentTool.execute(&call(json!({"paths": ["nope.md"]})), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("file not found: nope.md"), "{}", r.preview);
        assert!(recorded.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rejects_workspace_escape() {
        let (ctx, base, _recorded) = setup("escape");
        std::fs::write(base.join("outside.txt"), "secret").unwrap();
        let r = PresentTool.execute(&call(json!({"paths": ["../outside.txt"]})), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("path escapes workspace"), "{}", r.preview);
    }

    #[tokio::test]
    async fn rejects_too_many_paths() {
        let (ctx, _base, _recorded) = setup("toomany");
        let paths: Vec<String> = (0..21).map(|i| format!("f{i}.txt")).collect();
        let r = PresentTool.execute(&call(json!({"paths": paths})), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("too many paths"), "{}", r.preview);
        let empty = PresentTool.execute(&call(json!({"paths": []})), &ctx).await;
        assert!(empty.status.is_error());
        let missing = PresentTool.execute(&call(json!({})), &ctx).await;
        assert!(missing.status.is_error());
    }
}
