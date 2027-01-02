//! A command can leave processes behind, on purpose or because it was stopped.
#![cfg(unix)]

use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tea_protocol::{ToolCall, ToolResult};
use tea_tools::tool::ToolCtx;

struct Workspace(PathBuf);

impl Workspace {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tea_children_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    async fn run(&self, tool: &str, args: serde_json::Value) -> ToolResult {
        let registry = tea_tools::default_registry(self.0.join("artifacts"));
        let mut ctx = ToolCtx::new(&self.0, self.0.join("artifacts"));
        // No step timeout: the command is waited for, not moved to the background.
        ctx.step_timeout_ms = 0;
        let call = ToolCall { id: "c".into(), name: tool.into(), arguments: args };
        registry.get(tool).unwrap().execute(&call, &ctx).await
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn a_command_that_times_out_is_stopped_with_everything_it_started() {
    for tool in ["shell", "verify"] {
        let ws = Workspace::new(tool);
        let command = "(sleep 1; echo late > late.txt) & sleep 20";
        let args = if tool == "shell" { json!({"command": command, "timeout_ms": 300}) } else { json!({"commands": [command], "timeout_ms": 300}) };
        let result = ws.run(tool, args).await;
        assert!(result.preview.contains("timed out"), "{tool}: {}", result.preview);
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert!(!ws.0.join("late.txt").exists(), "{tool}: a process started by the command outlived it");
    }
}

/// `make start` prints something and leaves a server running that inherited
/// its output.
#[tokio::test]
async fn output_is_kept_when_a_command_leaves_a_process_running() {
    for tool in ["shell", "verify"] {
        let ws = Workspace::new(&format!("server_{tool}"));
        let command = "echo started; echo a warning >&2; sleep 5 &";
        let args = if tool == "shell" { json!({"command": command}) } else { json!({"commands": [command]}) };
        let started = Instant::now();
        let result = ws.run(tool, args).await;
        assert!(result.preview.contains("started") && result.preview.contains("a warning"), "{tool}: {}", result.preview);
        assert!(started.elapsed() < Duration::from_secs(4), "{tool} waited for the server");
    }
}

/// The kernel gives up on a step by dropping the call.
#[tokio::test]
async fn a_call_that_is_given_up_stops_everything_it_started() {
    let ws = Workspace::new("dropped");
    let call = ws.run("verify", json!({"commands": ["(sleep 1; echo late > late.txt) & sleep 20"]}));
    assert!(tokio::time::timeout(Duration::from_millis(300), call).await.is_err());
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(!ws.0.join("late.txt").exists());
}
