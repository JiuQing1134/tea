use crate::artifact::ArtifactStore;
use crate::edit::make_diff;

use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tea_protocol::{PreImage, ToolCall, ToolResult, ToolSpec};

const MAX_REVERT_DIFF_CHARS: usize = 2000;

/// Restore a file from a pre-edit snapshot handle returned by write/edit
/// (`ToolResult.artifact`). Enables undo of bad edits (D22).
pub struct RevertTool;

#[async_trait]
impl Tool for RevertTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "revert".into(),
            description: "Restore a file from a pre-edit snapshot handle (artifact handle returned by edit/write as `pre-image`). Use to undo a bad change; returns a diff.".into(),
            schema: schema_object(
                json!({
                    "path": {"type": "string"},
                    "handle": {"type": "string", "description": "artifact handle of the pre-image snapshot"}
                }),
                &["path", "handle"],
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
        match tokio::task::spawn_blocking(move || RevertTool.run_blocking(&call, &ctx)).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(&call_id, format!("revert task failed: {error}")),
        }
    }
}

impl RevertTool {
    /// Synchronous critical section (workspace file lock, read, ledger check,
    /// write and ledger update) run on a blocking thread so lock waits and
    /// file IO never stall a Tokio worker.
    fn run_blocking(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(path_str) = arg_str(&call.arguments, "path") else {
            return missing_arg_error(&call.id, "revert", "path");
        };
        let Some(handle) = arg_str(&call.arguments, "handle") else {
            return missing_arg_error(&call.id, "revert", "handle");
        };
        let store = ArtifactStore::new(&ctx.artifact_dir);
        let path = ctx.resolve(&path_str);
        if let Err(e) = ctx.reject_unsafe_write_path(&path) {
            return ToolResult::error(&call.id, e);
        }
        // A handle can only restore the file it was snapshotted from (INV-B-23).
        // A path-bound handle may also restore a currently missing target (revert
        // of a delete/move), whereas an unbound handle is always refused.
        let snapshot = match store.load_bytes_for_path(&handle, &path) {
            Ok(s) => s,
            Err(e) => return ToolResult::error(&call.id, format!("revert failed: {e}")),
        };
        // Cross-process workspace lock: held from before reading the current
        // content until after the restore and ledger update.
        let _lock = match ctx.lock_for_change(std::slice::from_ref(&path), "revert", &call.id) {
            Ok(lock) => lock,
            Err(e) => return ToolResult::error(&call.id, e),
        };
        let existed = path.exists();
        let old = if existed {
            match std::fs::read(&path) {
                Ok(s) => s,
                Err(e) => return ToolResult::error(&call.id, format!("revert failed: cannot read {path_str}: {e}")),
            }
        } else {
            Vec::new()
        };
        let pre_image = if existed {
            match ctx.save_pre_image(&old, &path) {
                Ok(handle) => Some(handle),
                Err(e) => return ToolResult::error(&call.id, format!("cannot save original {path_str}: {e}")),
            }
        } else {
            None
        };
        {
            let mut ledger = match ctx.ledger.lock() {
                Ok(l) => l,
                Err(_) => return ToolResult::error(&call.id, "internal ledger error"),
            };
            if let Err(d) = ledger.claim(&path, &call.id) {
                return ToolResult::error(&call.id, d.message(&path_str, "revert"));
            }
        }
        let write_res: Result<(), String> = (|| {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
            }
            std::fs::write(&path, &snapshot).map_err(|e| format!("write failed: {path_str}: {e}"))
        })();
        if let Err(e) = write_res {
            if let Ok(mut ledger) = ctx.ledger.lock() {
                ledger.release(&path, &call.id);
            }
            return ToolResult::error(&call.id, e);
        }
        let fp = FileFingerprint::from_bytes(&path, &snapshot);
        let old_encoding = ctx.named_encoding(&path);
        if let Ok(mut ledger) = ctx.ledger.lock() {
            ledger.release(&path, &call.id);
            ledger.record_written(&path, fp);
            ledger.snapshot_restored(&path, &handle);
        }
        let mut diff = match (crate::text_file::decode(&old, old_encoding), crate::text_file::decode(&snapshot, ctx.named_encoding(&path))) {
            (Ok((before, _)), Ok((after, _))) => make_diff(&before, &after),
            _ => format!("[binary content: {} -> {} bytes]", old.len(), snapshot.len()),
        };
        let mut truncated = false;
        if diff.chars().count() > MAX_REVERT_DIFF_CHARS {
            diff = diff.chars().take(MAX_REVERT_DIFF_CHARS).collect::<String>() + "\n...[diff truncated]";
            truncated = true;
        }
        let mut result = ToolResult::ok(&call.id, format!("reverted {path_str} from snapshot {handle} ({} bytes)\n{diff}", snapshot.len()));
        result.truncated = truncated;
        if let Some(h) = pre_image {
            result.pre_images.push(PreImage { path: path_str.clone(), handle: Some(h), existed: true });
        } else if !existed {
            result.pre_images.push(PreImage { path: path_str.clone(), handle: None, existed: false });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::EditTool;
    use crate::read::ReadTool;
    use crate::write::WriteTool;

    fn setup(name: &str, content: &str) -> (ToolCtx, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tea_revert_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("file.txt");
        std::fs::write(&path, content).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        (ctx, path)
    }

    #[tokio::test]
    async fn edit_snapshot_then_revert_restores_original() {
        let (ctx, path) = setup("edit", "alpha\nbeta\n");
        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        ReadTool.execute(&read, &ctx).await;
        let edit = ToolCall { id: "e1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "beta", "new_string": "gamma"}) };
        let res = EditTool.execute(&edit, &ctx).await;
        assert!(!res.status.is_error(), "{}", res.preview);
        let handle = res.artifact.clone().expect("edit must return a pre-image handle");
        assert!(res.preview.contains(&handle));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "alpha\ngamma\n");

        let revert = ToolCall { id: "v1".into(), name: "revert".into(), arguments: json!({"path": "file.txt", "handle": handle}) };
        let rr = RevertTool.execute(&revert, &ctx).await;
        assert!(!rr.status.is_error(), "{}", rr.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "alpha\nbeta\n");
        assert!(rr.preview.contains("reverted file.txt"));
    }

    #[tokio::test]
    async fn revert_reports_new_pre_image_of_post_edit_content() {
        let (ctx, path) = setup("revert_preimage", "alpha\nbeta\n");
        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        ReadTool.execute(&read, &ctx).await;
        let edit = ToolCall { id: "e1".into(), name: "edit".into(), arguments: json!({"path": "file.txt", "old_string": "beta", "new_string": "gamma"}) };
        let res = EditTool.execute(&edit, &ctx).await;
        assert!(!res.status.is_error(), "{}", res.preview);
        let edit_handle = res.artifact.clone().expect("edit must return a pre-image handle");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "alpha\ngamma\n");

        let revert = ToolCall { id: "v1".into(), name: "revert".into(), arguments: json!({"path": "file.txt", "handle": edit_handle}) };
        let rr = RevertTool.execute(&revert, &ctx).await;
        assert!(!rr.status.is_error(), "{}", rr.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "alpha\nbeta\n");
        assert!(rr.artifact.is_none(), "revert keeps the legacy artifact field empty");
        assert_eq!(rr.pre_images.len(), 1);
        let pre = &rr.pre_images[0];
        assert_eq!(pre.path, "file.txt");
        assert!(pre.existed);
        let new_handle = pre.handle.clone().expect("revert must report a new pre-image handle");
        // The new pre-image holds the content before the revert (post-edit content).
        let saved = ArtifactStore::new(&ctx.artifact_dir).load(&new_handle).unwrap();
        assert_eq!(saved, "alpha\ngamma\n");

        // A revert can itself be reverted back to the edited content.
        let again = ToolCall { id: "v2".into(), name: "revert".into(), arguments: json!({"path": "file.txt", "handle": new_handle}) };
        let rr2 = RevertTool.execute(&again, &ctx).await;
        assert!(!rr2.status.is_error(), "{}", rr2.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "alpha\ngamma\n");
    }

    #[tokio::test]
    async fn write_overwrite_snapshot_then_revert() {
        let (ctx, path) = setup("write", "original\n");
        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        ReadTool.execute(&read, &ctx).await;
        let write = ToolCall { id: "w1".into(), name: "write".into(), arguments: json!({"path": "file.txt", "content": "replaced\n"}) };
        let res = WriteTool.execute(&write, &ctx).await;
        assert!(!res.status.is_error(), "{}", res.preview);
        let handle = res.artifact.clone().expect("overwrite must return pre-image handle");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replaced\n");
        let revert = ToolCall { id: "v1".into(), name: "revert".into(), arguments: json!({"path": "file.txt", "handle": handle}) };
        let rr = RevertTool.execute(&revert, &ctx).await;
        assert!(!rr.status.is_error(), "{}", rr.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original\n");
    }

    /// Only a file that exists has a canonical path, and it may differ from the
    /// path in use: on Windows it always does, elsewhere below a link.
    #[tokio::test]
    async fn a_deleted_file_can_be_restored() {
        let (_, path) = setup("deleted", "alpha\n");
        let workspace = path.parent().unwrap();
        #[cfg(unix)]
        let link = workspace.with_extension("link");
        #[cfg(unix)]
        let workspace = {
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(workspace, &link).unwrap();
            link.as_path()
        };
        let ctx = ToolCtx::new(workspace, workspace.join("artifacts"));
        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        ReadTool.execute(&read, &ctx).await;
        let patch = "*** Begin Patch\n*** Delete File: file.txt\n*** End Patch";
        let delete = ToolCall { id: "d1".into(), name: "apply_patch".into(), arguments: json!({"patch": patch}) };
        let deleted = crate::ApplyPatchTool.execute(&delete, &ctx).await;
        assert!(!path.exists(), "{}", deleted.preview);
        let revert = ToolCall { id: "v1".into(), name: "revert".into(), arguments: json!({"path": "file.txt", "handle": deleted.pre_images[0].handle}) };
        let restored = RevertTool.execute(&revert, &ctx).await;
        assert!(!restored.status.is_error(), "{}", restored.preview);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "alpha\n");
    }

    #[tokio::test]
    async fn new_file_has_no_preimage() {
        let (ctx, _path) = setup("new", "x\n");
        let write = ToolCall { id: "w1".into(), name: "write".into(), arguments: json!({"path": "created.txt", "content": "hello\n"}) };
        let res = WriteTool.execute(&write, &ctx).await;
        assert!(!res.status.is_error(), "{}", res.preview);
        assert!(res.artifact.is_none());
    }

    /// INV-B-23: pre-image handles are bound to the path they were snapshotted
    /// from, so a pre-image of file A cannot be written over file B.
    #[tokio::test]
    async fn counterexample_inv_b23_revert_handle_from_other_file_is_rejected() {
        let (ctx, b) = setup("inv_b23_other", "BBB\n");
        let store = ArtifactStore::new(&ctx.artifact_dir);
        let handle_a = store.save("AAA\n").unwrap();
        let call = ToolCall { id: "v1".into(), name: "revert".into(), arguments: json!({"path": "file.txt", "handle": handle_a}) };
        let r = RevertTool.execute(&call, &ctx).await;
        assert!(r.status.is_error(), "a handle produced for another file must be refused: {}", r.preview);
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "BBB\n");
    }

    /// INV-B-23: reverting an unbound handle onto a missing target is refused
    /// and does not create the file. (A path-bound handle produced by a tool on
    /// an existing file may still restore a deleted target.)
    #[tokio::test]
    async fn counterexample_inv_b23_revert_missing_target_is_rejected() {
        let (ctx, existing) = setup("inv_b23_missing", "unused\n");
        let store = ArtifactStore::new(&ctx.artifact_dir);
        let handle = store.save("restored\n").unwrap();
        let target = existing.parent().expect("temp dir").join("does_not_exist.txt");
        let call = ToolCall { id: "v1".into(), name: "revert".into(), arguments: json!({"path": "does_not_exist.txt", "handle": handle}) };
        let r = RevertTool.execute(&call, &ctx).await;
        assert!(r.status.is_error(), "revert of a missing/unknown target must fail: {}", r.preview);
        assert!(!target.exists());
    }
}
