use crate::text_file::{decode, Encoding};
use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tea_protocol::{PreImage, ToolCall, ToolResult, ToolSpec};

pub struct WriteTool;

#[async_trait]
impl Tool for WriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write".into(),
            description: "Write a file (creates parent directories). Creates new files freely; overwriting an existing file requires a prior full read (read-before-edit). Returns bytes/lines written."
                .into(),
            schema: schema_object(
                json!({
                    "path": {"type": "string"},
                    "content": {"type": "string"},
                    "encoding": {"type": "string", "description": "Only if the user wants a certain encoding, e.g. utf-8, utf-8-bom, gbk (default: an existing file keeps its encoding, a new one is UTF-8)"}
                }),
                &["path", "content"],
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
        match tokio::task::spawn_blocking(move || WriteTool.run_blocking(&call, &ctx)).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(&call_id, format!("write task failed: {error}")),
        }
    }
}

impl WriteTool {
    /// Synchronous critical section (workspace file lock, fingerprint/ledger
    /// check, write and ledger update). Runs on a blocking thread via
    /// `spawn_blocking`, so lock waits and file IO never stall a Tokio worker.
    fn run_blocking(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(path_str) = arg_str(&call.arguments, "path") else {
            return missing_arg_error(&call.id, "write", "path");
        };
        let Some(content) = arg_str(&call.arguments, "content") else {
            return missing_arg_error(&call.id, "write", "content");
        };
        let requested = match arg_str(&call.arguments, "encoding").map(|name| Encoding::named(&name)).transpose() {
            Ok(requested) => requested,
            Err(e) => return ToolResult::error(&call.id, format!("write failed: {path_str}: {e}")),
        };
        let path = ctx.resolve(&path_str);
        if let Err(e) = ctx.reject_unsafe_write_path(&path) {
            return ToolResult::error(&call.id, e);
        }
        // Cross-process workspace lock: held from before the fingerprint/ledger
        // check until after the write and ledger update (closes the TOCTOU window).
        let _lock = match ctx.lock_for_change(std::slice::from_ref(&path), "write", &call.id) {
            Ok(lock) => lock,
            Err(e) => return ToolResult::error(&call.id, e),
        };
        let old = match std::fs::read(&path) {
            Ok(old) => Some(old),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return ToolResult::error(&call.id, format!("read failed: {path_str}: {e}")),
        };
        let current_fp = FileFingerprint::from_bytes(&path, old.as_deref().unwrap_or_default());
        let encoding = match (requested, old.as_deref()) {
            (Some(encoding), _) => encoding,
            (None, Some(bytes)) => match decode(bytes, ctx.named_encoding(&path)) {
                Ok((_, encoding)) => encoding,
                Err(e) => return ToolResult::error(&call.id, format!("write failed: {path_str}: {e}. Specify encoding to replace the file.")),
            },
            (None, None) => Encoding::default(),
        };
        let bytes = match encoding.encode(&content) {
            Ok(bytes) => bytes,
            Err(e) => return ToolResult::error(&call.id, format!("write failed: {path_str}: {e}")),
        };
        let pre_image = match old.map(|old| ctx.save_pre_image(&old, &path)).transpose() {
            Ok(handle) => handle,
            Err(e) => return ToolResult::error(&call.id, format!("write failed: cannot save pre-image of {path_str}: {e}")),
        };
        {
            let mut ledger = match ctx.ledger.lock() {
                Ok(l) => l,
                Err(_) => return ToolResult::error(&call.id, "internal ledger error"),
            };
            let decision = ledger.decide_write(&path, &current_fp, &call.id);
            if !decision.is_ok() {
                return ToolResult::error(&call.id, decision.message(&path_str, "write"));
            }
            if let Err(d) = ledger.claim(&path, &call.id) {
                return ToolResult::error(&call.id, d.message(&path_str, "write"));
            }
        }

        let write_result: Result<(), String> = (|| {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
            }
            std::fs::write(&path, &bytes).map_err(|e| format!("write failed: {path_str}: {e}"))
        })();

        match write_result {
            Ok(()) => {
                let new_fp = FileFingerprint::from_bytes(&path, &bytes);
                if let Ok(mut ledger) = ctx.ledger.lock() {
                    ledger.release(&path, &call.id);
                    ledger.record_written(&path, new_fp);
                    match requested {
                        Some(requested) => ledger.name_encoding(&path, requested),
                        None if !current_fp.exists => ledger.forget_encoding(&path),
                        None => {}
                    }
                }
                let lines = content.lines().count();
                let existed = current_fp.exists;
                let mut out = format!("wrote {} bytes ({} lines) to {path_str}", bytes.len(), lines);
                if requested.is_some() {
                    out.push_str(&format!(" in {}", encoding.name()));
                } else if !encoding.is_utf8() {
                    out.push_str(&format!(" in {}, the encoding that it had", encoding.name()));
                }
                let mut result = ToolResult::ok(&call.id, String::new());
                if let Some(h) = pre_image {
                    out.push_str(&format!("\n[pre-image: {h}; use revert(path=\"{path_str}\", handle=\"{h}\") to undo]"));
                    result.pre_images.push(PreImage { path: path_str.clone(), handle: Some(h.clone()), existed: true });
                    result.artifact = Some(h);
                } else {
                    // Brand-new file: no snapshot exists, but still report the
                    // path (with existed=false) as an AI change.
                    result.pre_images.push(PreImage { path: path_str.clone(), handle: None, existed });
                }
                result.preview = out;
                result
            }
            Err(e) => {
                if let Ok(mut ledger) = ctx.ledger.lock() {
                    ledger.release(&path, &call.id);
                }
                ToolResult::error(&call.id, e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::ArtifactStore;
    use crate::lock::acquire_workspace_lock;
    use crate::read::ReadTool;

    fn setup(name: &str, content: &str) -> (ToolCtx, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tea_write_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("file.txt");
        std::fs::write(&path, content).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        (ctx, path)
    }

    fn write_call(content: &str) -> ToolCall {
        ToolCall { id: "w1".into(), name: "write".into(), arguments: json!({"path": "file.txt", "content": content}) }
    }

    #[tokio::test]
    async fn overwrite_requires_full_read() {
        let (ctx, path) = setup("unseen", "old\n");
        let r = WriteTool.execute(&write_call("new\n"), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("read-before-edit"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old\n");
    }

    #[tokio::test]
    async fn creates_new_file_without_read() {
        let (ctx, _path) = setup("newfile", "x\n");
        let call = ToolCall { id: "w1".into(), name: "write".into(), arguments: json!({"path": "created.txt", "content": "hello\n"}) };
        let r = WriteTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(ctx.cwd.join("created.txt")).unwrap(), "hello\n");
    }

    #[tokio::test]
    async fn new_file_reports_pre_image_not_existed() {
        let (ctx, _path) = setup("preimage_new", "x\n");
        let call = ToolCall { id: "w1".into(), name: "write".into(), arguments: json!({"path": "created.txt", "content": "hello\n"}) };
        let r = WriteTool.execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert!(r.artifact.is_none());
        assert_eq!(r.pre_images, vec![PreImage { path: "created.txt".into(), handle: None, existed: false }]);
    }

    #[tokio::test]
    async fn overwrite_reports_pre_image_handle_and_existed() {
        let (ctx, _path) = setup("preimage_overwrite", "original\n");
        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        ReadTool.execute(&read, &ctx).await;
        let r = WriteTool.execute(&write_call("replaced\n"), &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        let handle = r.artifact.clone().expect("overwrite must still return a pre-image handle");
        assert_eq!(r.pre_images, vec![PreImage { path: "file.txt".into(), handle: Some(handle.clone()), existed: true }]);
        assert_eq!(ArtifactStore::new(&ctx.artifact_dir).load(&handle).unwrap(), "original\n");
    }

    #[tokio::test]
    async fn full_read_then_overwrite_ok_but_partial_read_rejected() {
        let (ctx, path) = setup("partial", "a\nb\nc\n");
        let partial = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt", "offset": 1, "limit": 1}) };
        ReadTool.execute(&partial, &ctx).await;
        let r = WriteTool.execute(&write_call("new\n"), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("partially read"), "{}", r.preview);

        let full = ToolCall { id: "r2".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        ReadTool.execute(&full, &ctx).await;
        let r = WriteTool.execute(&write_call("new\n"), &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
    }

    #[tokio::test]
    async fn external_change_after_read_is_detected() {
        let (ctx, path) = setup("changed", "one\n");
        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        ReadTool.execute(&read, &ctx).await;
        std::fs::write(&path, "one\nexternal\n").unwrap();
        let r = WriteTool.execute(&write_call("new\n"), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("changed since last read"), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\nexternal\n");
    }

    #[tokio::test]
    async fn sibling_writer_claim_is_rejected() {
        let (ctx, _path) = setup("claim", "x\n");
        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        ReadTool.execute(&read, &ctx).await;
        ctx.ledger.lock().unwrap().claim(&ctx.resolve("file.txt"), "other-writer").unwrap();
        let r = WriteTool.execute(&write_call("new\n"), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("claimed by another writer"), "{}", r.preview);
    }

    #[tokio::test]
    async fn full_access_ctx_writes_outside_workspace_while_default_still_rejects() {
        let base = std::env::temp_dir().join(format!("tea_write_outside_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ws = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let outside_file = outside.join("notes.md");
        let call =
            ToolCall { id: "w-outside".into(), name: "write".into(), arguments: json!({"path": outside_file.to_string_lossy(), "content": "outside\n"}) };

        // Default (contained, e.g. WorkspaceWrite/ReadOnly) still rejects.
        let contained = ToolCtx::new(&ws, ws.join("artifacts"));
        let r = WriteTool.execute(&call, &contained).await;
        assert!(r.status.is_error(), "{}", r.preview);
        assert!(r.preview.contains("path escapes workspace"), "{}", r.preview);
        assert!(!outside_file.exists(), "contained write must not create an outside file");

        // FullAccess disables tool-layer containment.
        let mut free = ToolCtx::new(&ws, ws.join("artifacts"));
        free.workspace_contained = false;
        let r = WriteTool.execute(&call, &free).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "outside\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn write_waits_for_workspace_lock_held_by_another_writer() {
        let (ctx, _path) = setup("lockwait", "x\n");
        let target = ctx.resolve("created.txt");
        let guard = acquire_workspace_lock(&ctx.cwd, &target, "other-agent:9", "edit", std::time::Duration::from_secs(2)).unwrap();
        let call = ToolCall { id: "w-lock".into(), name: "write".into(), arguments: json!({"path": "created.txt", "content": "hello\n"}) };
        let ctx2 = ctx.clone();
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            rt.block_on(WriteTool.execute(&call, &ctx2))
        });
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert!(!target.exists(), "write must wait while another writer holds the workspace file lock");
        drop(guard);
        let r = handle.join().unwrap();
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_symlink_target_is_rejected_without_creating_outside_file() {
        // `setup` returns the workspace file; the workspace root is its parent directory.
        let (ctx, file) = setup("dangling_link", "seed\n");
        let root = file.parent().unwrap().to_path_buf();
        let outside = root.parent().unwrap().join(format!("tea_write_escape_{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&outside);
        std::os::unix::fs::symlink(&outside, root.join("escape.txt")).unwrap();
        let call = ToolCall { id: "w-link".into(), name: "write".into(), arguments: json!({"path": "escape.txt", "content": "escaped\n"}) };
        let r = WriteTool.execute(&call, &ctx).await;
        assert!(r.status.is_error(), "{}", r.preview);
        assert!(r.preview.contains("symlink"), "{}", r.preview);
        assert!(!outside.exists(), "write followed a dangling symlink outside workspace");
        let _ = std::fs::remove_file(&outside);
    }
}
