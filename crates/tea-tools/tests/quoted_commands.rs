//! `shell` and `verify` run a command line exactly as it was written.

use serde_json::json;
use tea_protocol::{ToolCall, ToolResult};
use tea_tools::tool::ToolCtx;

async fn run(ctx: &ToolCtx, tool: &str, args: serde_json::Value) -> ToolResult {
    let registry = tea_tools::default_registry(ctx.artifact_dir.clone());
    registry.get(tool).unwrap().execute(&ToolCall { id: "t".into(), name: tool.into(), arguments: args }, ctx).await
}

#[tokio::test]
async fn a_program_and_an_argument_with_spaces_need_quotes_in_both_tools() {
    let root = std::env::temp_dir().join(format!("tea_quoted_commands_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("my tools")).unwrap();
    // Fails unless its first argument arrives in one piece.
    let command = if cfg!(windows) {
        std::fs::write(root.join("my tools/check.cmd"), "@if not \"%~1\"==\"two words\" exit /b 3\r\n@echo got [%~1]\r\n").unwrap();
        r#""my tools\check.cmd" "two words""#
    } else {
        std::fs::write(root.join("my tools/check"), "test \"$1\" = 'two words' || exit 3\necho \"got [$1]\"\n").unwrap();
        r#"sh "my tools/check" "two words""#
    };
    let ctx = ToolCtx::new(&root, root.join("artifacts"));
    let shell = run(&ctx, "shell", json!({"command": command})).await;
    assert!(shell.preview.contains("got [two words]"), "{}", shell.preview);
    let verify = run(&ctx, "verify", json!({"commands": [command]})).await;
    assert!(verify.preview.contains("PASSED"), "{}", verify.preview);
    let _ = std::fs::remove_dir_all(&root);
}
