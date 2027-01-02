//! What tools and turns must not do to files, whatever goes wrong meanwhile.
//! The cases were found in a review by gpt6.3 astra on 2027-01-02.
mod common;
use common::TempDir;
use serde_json::{json, Value};
use std::{
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};
use tea_core::{dispatch::execute_with_step_timeout, RunConfig, Runner};
use tea_llm::{mock::MockProvider as Mock, provider::StreamEvent};
use tea_protocol::{EventLog, ToolCall, ToolResult, ToolStatus};
use tea_tools::{lock::acquire_workspace_lock, tool::ToolCtx};
use tokio_util::sync::CancellationToken;

struct Workspace {
    folder: TempDir,
    ctx: ToolCtx,
    log: Arc<Mutex<EventLog>>,
}
impl Workspace {
    fn new() -> Self {
        let folder = TempDir::new("file_safety");
        let ctx = ToolCtx::new(folder.path(), folder.path().join(".tea/artifacts"));
        Self { folder, ctx, log: Arc::new(Mutex::new(EventLog::new("demo"))) }
    }
    fn put(&self, path: &str, content: impl AsRef<[u8]>) {
        fs::write(self.folder.path().join(path), content).unwrap();
    }
    fn get(&self, path: &str) -> String {
        fs::read_to_string(self.folder.path().join(path)).unwrap()
    }
    async fn tool(&self, name: &str, args: Value) -> ToolResult {
        let tool = tea_tools::default_registry(&self.ctx.artifact_dir).get(name).unwrap();
        let call = ToolCall { id: format!("t-{name}"), name: name.into(), arguments: args };
        let result = execute_with_step_timeout(tool.as_ref(), &call, &self.ctx).await;
        eprintln!("{name}: {:?} {}", result.status, result.preview);
        result
    }
    async fn ok(&self, name: &str, args: Value) -> ToolResult {
        let result = self.tool(name, args).await;
        assert_eq!(result.status, ToolStatus::Ok, "{}", result.preview);
        result
    }
    async fn run(&self, script: Vec<Vec<StreamEvent>>, task: &str) {
        let registry = Arc::new(tea_tools::default_registry(&self.ctx.artifact_dir));
        let runner = Runner::new(Arc::new(Mock::new(script)), registry, self.log.clone(), self.ctx.clone());
        let runner = runner.with_layout(Arc::new(tea_layout::LayoutRules::build(self.folder.path(), None, None, None, false)));
        let mut cfg = RunConfig::new("mock");
        cfg.verify_gate = !self.ctx.verify_commands.is_empty();
        let outcome = runner.run_turn(task, &cfg, CancellationToken::new()).await;
        eprintln!("outcome {outcome:?}");
        for e in
            self.log.lock().unwrap().events().iter().filter(|e| {
                matches!(e.kind.as_str(), "tool/result" | "layout/violation" | "workspace/changed" | "file/changed" | "verify/result" | "turn/ended")
            })
        {
            eprintln!("{} {}", e.kind, e.data);
        }
    }
    #[cfg(unix)]
    fn verified(&self) -> String {
        self.log.lock().unwrap().events().iter().rev().find(|e| e.kind == "turn/ended").unwrap().data["verified"].as_str().unwrap().to_string()
    }
    #[cfg(unix)]
    fn git(&self, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(self.folder.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}

#[tokio::test]
async fn short_file_does_not_disable_future_edits() {
    let w = Workspace::new();
    w.put("a.txt", "one\n");
    w.ok("read", json!({"path":"a.txt"})).await;
    let fail = w.tool("apply_patch", json!({"patch":"*** Begin Patch\n*** Update File: a.txt\n@@\n-one\n-two\n+ok\n*** End Patch"})).await;
    assert_ne!(fail.status, ToolStatus::Ok);
    assert_eq!(w.get("a.txt"), "one\n");
    w.ok("write", json!({"path":"other.txt","content":"second call"})).await;
}

#[tokio::test]
async fn timed_out_write_does_not_appear_later() {
    let mut w = Workspace::new();
    w.ctx.step_timeout_ms = 80;
    let p = w.ctx.resolve("new.txt");
    let lock = acquire_workspace_lock(&w.ctx.cwd, &p, "test-holder", "edit", Duration::from_secs(2)).unwrap();
    let result = w.tool("write", json!({"path":"new.txt","content":"late write"})).await;
    assert_eq!(result.status, ToolStatus::Timeout);
    assert!(!p.exists());
    drop(lock);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!p.exists(), "after Timeout: {}", w.get("new.txt"));
}

#[cfg(unix)]
#[tokio::test]
async fn move_preserves_executable() {
    use std::os::unix::fs::PermissionsExt;
    let w = Workspace::new();
    w.put("run.sh", "#!/bin/sh\nexit 0\n");
    fs::set_permissions(w.ctx.resolve("run.sh"), fs::Permissions::from_mode(0o750)).unwrap();
    w.ok("read", json!({"path":"run.sh"})).await;
    w.ok("apply_patch", json!({"patch":"*** Begin Patch\n*** Update File: run.sh\n*** Move to: start.sh\n*** End Patch"})).await;
    let mode = fs::metadata(w.ctx.resolve("start.sh")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o750, "original 0750, moved {mode:o}");
}

#[tokio::test]
async fn undo_conversion_restores_readable_text() {
    let w = Workspace::new();
    let text = "中文\n";
    w.put("a.txt", text);
    let first = w.ok("read", json!({"path":"a.txt"})).await;
    assert!(first.preview.contains(text.trim()));
    let change = w.ok("write", json!({"path":"a.txt","encoding":"gbk","content":"其他\n"})).await;
    let handle = change.pre_images[0].handle.as_deref().unwrap();
    w.ok("revert", json!({"path":"a.txt","handle":handle})).await;
    assert_eq!(w.get("a.txt"), text);
    let read = w.ok("read", json!({"path":"a.txt"})).await;
    assert!(read.preview.contains(text.trim()), "{}", read.preview);
}

#[cfg(unix)]
#[tokio::test]
async fn git_mv_must_count_as_edit() {
    let mut w = Workspace::new();
    w.put("app.py", "print(1)\n");
    w.git(&["init", "-q"]);
    w.git(&["add", "app.py"]);
    w.git(&["commit", "-qm", "base"]);
    w.ctx.verify_commands = vec!["test -f app.py".into()];
    w.run(vec![Mock::tool_call("s", "shell", json!({"command":"git mv app.py renamed.py"})), Mock::text("done")], "rename").await;
    assert_eq!(w.get("renamed.py"), "print(1)\n");
    assert_eq!(w.verified(), "failed");
}

#[cfg(unix)]
#[tokio::test]
async fn later_verify_command_can_change_tested_source() {
    let mut w = Workspace::new();
    w.ctx.verify_commands = vec!["grep -q good app.py".into()];
    w.run(
        vec![
            Mock::tool_call("w", "write", json!({"path":"app.py","content":"# good\n"})),
            Mock::tool_call("project", "verify", json!({})),
            Mock::tool_call("format", "verify", json!({"commands":["echo '# changed' > app.py"]})),
            Mock::text("done"),
        ],
        "create app.py",
    )
    .await;
    assert_eq!(w.get("app.py"), "# changed\n");
    assert_eq!(w.verified(), "failed");
}

#[tokio::test]
async fn user_named_full_path_is_respected() {
    let w = Workspace::new();
    w.put("Cargo.toml", "[package]\nname=\"demo\"\n");
    w.run(vec![Mock::tool_call("w", "write", json!({"path":"src/untitled.rs","content":"// test\n"})), Mock::text("done")], "Please create src/untitled.rs")
        .await;
    assert!(w.ctx.resolve("src/untitled.rs").is_file());
}

#[tokio::test]
async fn large_utf8_with_bom_is_streamed() {
    use std::io::Write;
    let w = Workspace::new();
    let mut f = fs::File::create(w.ctx.resolve("large.txt")).unwrap();
    f.write_all(b"\xef\xbb\xbfheader\n").unwrap();
    let chunk = "example\n".repeat(131072);
    for _ in 0..64 {
        f.write_all(chunk.as_bytes()).unwrap();
    }
    drop(f);
    let auto = w.tool("read", json!({"path":"large.txt","limit":1})).await;
    let explicit = w.ok("read", json!({"path":"large.txt","limit":1,"encoding":"utf-8"})).await;
    assert!(explicit.preview.contains("header"));
    assert_eq!(auto.status, ToolStatus::Ok, "{}", auto.preview);
    assert!(auto.preview.contains("header"));
}

/// A call that is already changing files when its time is up reports what it did.
#[tokio::test]
async fn a_change_that_has_begun_is_reported() {
    struct SlowWrite;
    #[async_trait::async_trait]
    impl tea_tools::tool::Tool for SlowWrite {
        fn spec(&self) -> tea_protocol::ToolSpec {
            tea_tools::WriteTool.spec()
        }
        async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
            let _lock = ctx.lock_for_change(&[ctx.resolve("new.txt")], "write", &call.id).unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            fs::write(ctx.resolve("new.txt"), "done").unwrap();
            ToolResult::ok(&call.id, "wrote new.txt")
        }
    }
    let mut w = Workspace::new();
    w.ctx.step_timeout_ms = 50;
    let call = ToolCall { id: "slow".into(), name: "write".into(), arguments: json!({}) };
    let result = execute_with_step_timeout(&SlowWrite, &call, &w.ctx).await;
    assert_eq!((result.status, result.preview.as_str()), (ToolStatus::Ok, "wrote new.txt"));
    assert_eq!(w.get("new.txt"), "done");
}

/// The other tools wait for the same lock, and a call may also be dropped.
#[tokio::test]
async fn no_tool_changes_files_after_it_was_given_up() {
    let mut w = Workspace::new();
    w.put("a.txt", "one\n");
    w.put("gone.txt", "old\n");
    w.ok("read", json!({"path": "a.txt"})).await;
    w.ok("read", json!({"path": "gone.txt"})).await;
    let handle = w.ok("write", json!({"path": "gone.txt", "content": "new\n"})).await.artifact.unwrap();
    w.ctx.step_timeout_ms = 80;
    let paths = ["a.txt", "gone.txt", "b.docx", ".tea/MEMORY.md"].map(|path| w.ctx.resolve(path));
    let locks = tea_tools::lock::acquire_workspace_locks(&w.ctx.cwd, &paths, "test-holder", "edit", Duration::from_secs(2)).unwrap();
    for (tool, args) in [
        ("edit", json!({"path": "a.txt", "old_string": "one", "new_string": "two"})),
        ("apply_patch", json!({"patch": "*** Begin Patch\n*** Update File: a.txt\n@@\n-one\n+two\n*** End Patch"})),
        ("revert", json!({"path": "gone.txt", "handle": handle})),
        ("office_create", json!({"path": "b.docx", "content": "# Title"})),
        ("memory", json!({"action": "add", "content": "late entry"})),
    ] {
        assert_eq!(w.tool(tool, args).await.status, ToolStatus::Timeout, "{tool}");
    }
    w.ctx.step_timeout_ms = 0;
    let dropped = tokio::time::timeout(Duration::from_millis(80), w.tool("write", json!({"path": "a.txt", "content": "late"}))).await;
    assert!(dropped.is_err());
    drop(locks);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!((w.get("a.txt"), w.get("gone.txt")), ("one\n".to_string(), "new\n".to_string()));
    assert!(!paths[2].exists() && !paths[3].exists());
}

/// A file that moves keeps its encoding, and a new one does not take over the
/// encoding of the one that was there before.
#[tokio::test]
async fn a_named_encoding_belongs_to_the_file() {
    let w = Workspace::new();
    w.ok("write", json!({"path": "a.txt", "encoding": "gbk", "content": "其他\n"})).await;
    w.ok("read", json!({"path": "a.txt"})).await;
    w.ok("apply_patch", json!({"patch": "*** Begin Patch\n*** Update File: a.txt\n*** Move to: b.txt\n*** End Patch"})).await;
    assert!(w.ok("read", json!({"path": "b.txt"})).await.preview.contains("其他"));
    w.ok("write", json!({"path": "a.txt", "content": "中文\n"})).await;
    assert_eq!(w.get("a.txt"), "中文\n");
    assert!(w.ok("read", json!({"path": "a.txt"})).await.preview.contains("中文"));
}

#[cfg(unix)]
#[tokio::test]
async fn checks_that_change_files_count_for_what_they_leave() {
    let mut w = Workspace::new();
    // The project's own check formats the file, and then it is fine.
    w.ctx.verify_commands = vec!["echo '# good' > app.py".into(), "grep -q good app.py".into()];
    w.run(
        vec![Mock::tool_call("w", "write", json!({"path": "app.py", "content": "# bad\n"})), Mock::tool_call("v", "verify", json!({})), Mock::text("done")],
        "create app.py",
    )
    .await;
    assert_eq!(w.verified(), "passed");

    // With one more command of the model's choice the check says nothing about the result.
    let w2 = Workspace { ctx: ToolCtx { verify_commands: vec!["grep -q good app.py".into()], ..w.ctx.clone() }, ..Workspace::new() };
    let w2 = Workspace { ctx: ToolCtx { cwd: Arc::new(w2.folder.path().to_path_buf()), ..w2.ctx }, ..w2 };
    w2.run(
        vec![
            Mock::tool_call("w", "write", json!({"path": "app.py", "content": "# good\n"})),
            Mock::tool_call("v", "verify", json!({"commands": ["grep -q good app.py", "echo '# changed' > app.py"]})),
            Mock::text("done"),
        ],
        "create app.py",
    )
    .await;
    assert_eq!(w2.verified(), "failed");
}
