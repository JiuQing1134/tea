use serde_json::{json, Value};
use std::fs;
use tea_protocol::ToolCall;
use tea_tools::{ApplyPatchTool, EditTool, GrepTool, ReadTool, RevertTool, Tool, ToolCtx, WriteTool};

fn call(id: &str, arguments: Value) -> ToolCall {
    ToolCall { id: id.into(), name: id.into(), arguments }
}

fn fixture(name: &str, bytes: &[u8]) -> ToolCtx {
    let root = std::env::temp_dir().join(format!("tea_encoding_{}_{name}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("sample.txt"), bytes).unwrap();
    ToolCtx::new(&root, root.join("artifacts"))
}

#[tokio::test]
async fn gbk_read_search_edit_and_revert_use_the_same_bytes() {
    let original = b"// \xd6\xd0\xce\xc4\r\n\xc4\xe3\xba\xc3\r\n";
    let ctx = fixture("gbk", original);
    let path = ctx.resolve("sample.txt");
    let found = GrepTool.execute(&call("grep", json!({"query":"中文"})), &ctx).await;
    assert!(found.preview.contains("sample.txt:1: // 中文"), "{}", found.preview);
    let read = ReadTool.execute(&call("read", json!({"path":"sample.txt"})), &ctx).await;
    assert!(read.preview.contains("你好"), "{}", read.preview);
    let edit = EditTool.execute(&call("edit", json!({"path":"sample.txt", "old_string":"你好","new_string":"世界"})), &ctx).await;
    assert!(!edit.status.is_error(), "{}", edit.preview);
    assert_eq!(fs::read(&path).unwrap(), b"// \xd6\xd0\xce\xc4\r\n\xca\xc0\xbd\xe7\r\n");
    let revert = RevertTool.execute(&call("revert", json!({"path":"sample.txt", "handle":edit.artifact.unwrap()})), &ctx).await;
    assert!(!revert.status.is_error(), "{}", revert.preview);
    assert_eq!(fs::read(path).unwrap(), original);
    fs::remove_dir_all(ctx.cwd.as_path()).unwrap();
}

#[tokio::test]
async fn utf8_bom_is_not_text_and_survives_first_line_patch_and_write() {
    let ctx = fixture("bom", b"\xef\xbb\xbfusing Test;\r\n");
    let path = ctx.resolve("sample.txt");
    let found = GrepTool.execute(&call("grep", json!({"query":"^using","regex":true})), &ctx).await;
    assert!(found.preview.contains("sample.txt:1: using Test;"), "{}", found.preview);
    let read = ReadTool.execute(&call("read", json!({"path":"sample.txt"})), &ctx).await;
    assert!(!read.preview.contains('\u{feff}'));
    let patch = "*** Begin Patch\n*** Update File: sample.txt\n@@\n-using Test;\n+using Tea;\n*** End Patch";
    let updated = ApplyPatchTool.execute(&call("apply_patch", json!({"patch":patch})), &ctx).await;
    assert!(!updated.status.is_error(), "{}", updated.preview);
    assert_eq!(fs::read(&path).unwrap(), b"\xef\xbb\xbfusing Tea;\r\n");
    let written = WriteTool.execute(&call("write", json!({"path":"sample.txt","content":"中文"})), &ctx).await;
    assert!(!written.status.is_error(), "{}", written.preview);
    assert_eq!(fs::read(path).unwrap(), "\u{feff}中文".as_bytes());
    fs::remove_dir_all(ctx.cwd.as_path()).unwrap();
}

#[tokio::test]
async fn grep_reports_undecodable_paths() {
    let ctx = fixture("unknown", b"\xe4\xb8\xad\xe6\x96\x87\n\xe4\xb8");
    let found = GrepTool.execute(&call("grep", json!({"query":"example"})), &ctx).await;
    assert!(found.preview.contains("sample.txt") && found.preview.contains("encoding"), "{}", found.preview);
    fs::remove_dir_all(ctx.cwd.as_path()).unwrap();
}
