//! What the model gets to see of a command that prints a lot, or that never
//! finishes.

use serde_json::{json, Value};
use std::path::PathBuf;
use tea_protocol::{ToolCall, ToolResult, ToolStatus};
use tea_tools::output::{MAX_CAPTURE_PER_STREAM, MAX_INLINE_CHARS};
use tea_tools::{default_registry, ArtifactStore, ToolCtx};

/// Writes `text` to a file that [`print`] can show.
struct Project {
    dir: PathBuf,
    ctx: ToolCtx,
}

impl Project {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tea_command_output_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { ctx: ToolCtx::new(&dir, dir.join("artifacts")), dir }
    }

    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).unwrap();
    }

    async fn run(&self, tool: &str, arguments: Value) -> ToolResult {
        let call = ToolCall { id: "c1".into(), name: tool.into(), arguments };
        default_registry(self.dir.join("artifacts")).get(tool).unwrap().execute(&call, &self.ctx).await
    }

    fn saved(&self, result: &ToolResult) -> String {
        let handle = result.stdout_handle.as_deref().expect("the output is saved");
        assert!(result.preview.contains(handle), "the handle is not mentioned: {}", result.preview);
        ArtifactStore::new(self.dir.join("artifacts")).load(handle).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn print(file: &str) -> String {
    if cfg!(windows) {
        format!("type {file}")
    } else {
        format!("cat {file}")
    }
}

fn exit(code: i32) -> String {
    if cfg!(windows) {
        format!("exit /b {code}")
    } else {
        format!("exit {code}")
    }
}

fn then(commands: &[&str]) -> String {
    commands.join(if cfg!(windows) { " & " } else { "; " })
}

/// Test output with the reason for a failure at its end.
fn test_log(bytes: usize) -> String {
    let passed = "test module::case_with_a_long_name ... ok\n";
    format!("running many tests\n{}test_refund FAILED: expected 3, got -1\n1 failed, 2999 passed\n", passed.repeat(bytes / passed.len()))
}

#[tokio::test]
async fn the_end_of_long_output_is_shown_and_saved() {
    let mut project = Project::new("long");
    let log = test_log(3 * MAX_CAPTURE_PER_STREAM / 2);
    project.file("log.txt", &log);
    let command = then(&[&print("log.txt"), &exit(1)]);
    // Without and with the supervisor that turns a slow command into a job.
    for step_timeout_ms in [0, 300_000] {
        project.ctx.step_timeout_ms = step_timeout_ms;
        let result = project.run("shell", json!({"command": command})).await;
        assert_eq!((result.status, result.exit_code, result.truncated), (ToolStatus::Error, Some(1), true));
        assert!(result.preview.chars().count() < MAX_INLINE_CHARS + 500);

        let saved = project.saved(&result);
        for text in [&result.preview, &saved] {
            assert!(text.starts_with("running many tests"), "the beginning is missing: {}", &text[..200]);
            assert!(text.contains("test_refund FAILED: expected 3, got -1\n1 failed, 2999 passed\n"), "the end is missing with step timeout {step_timeout_ms}");
        }
        assert!(saved.contains("bytes of output are missing here"), "nothing says that the saved text is incomplete");
        assert!(result.preview.contains("to get the rest, send the output to a file"), "{}", result.preview);
    }
}

#[tokio::test]
async fn a_failure_on_stdout_is_not_crowded_out_by_progress_on_stderr() {
    let mut project = Project::new("streams");
    project.file("log.txt", &test_log(20_000));
    project.file("progress.txt", &"   Compiling some-crate v0.1.0\n".repeat(700));
    let command = then(&[&print("log.txt"), &format!("{} 1>&2", print("progress.txt")), &exit(101)]);
    project.ctx.verify_commands = vec![command.clone()];
    for (tool, arguments) in [("shell", json!({"command": command})), ("verify", json!({}))] {
        let result = project.run(tool, arguments).await;
        assert_eq!(result.exit_code, Some(101), "{}", result.preview);
        assert!(result.preview.contains("test_refund FAILED"), "{tool} does not show what failed:\n{}", result.preview);
        assert!(result.preview.contains("Compiling some-crate"), "{tool}:\n{}", result.preview);
        assert!(project.saved(&result).contains(&test_log(20_000)), "{tool} did not save everything");
    }
}

#[tokio::test]
async fn verify_shows_why_one_of_many_commands_failed() {
    let mut project = Project::new("many");
    project.file("log.txt", &test_log(20_000));
    project.file("fine.txt", &"all good\n".repeat(600));
    let fine = print("fine.txt");
    project.ctx.verify_commands = vec![fine.clone(); 9];
    project.ctx.verify_commands[4] = then(&[&print("log.txt"), &exit(1)]);
    let result = project.run("verify", json!({})).await;
    assert!(result.preview.starts_with("verify FAILED: 8/9 passed"), "{}", result.preview);
    assert!(result.preview.contains("test_refund FAILED"), "the reason is missing:\n{}", result.preview);
    for n in 1..=9 {
        assert!(result.preview.contains(&format!("[{n}/9] ")), "the result of command {n} is missing:\n{}", result.preview);
    }
    assert!(result.truncated);
    assert!(project.saved(&result).contains(&test_log(20_000)));
}

#[tokio::test]
async fn a_command_that_hangs_shows_what_it_printed() {
    let mut project = Project::new("hang");
    let wait = if cfg!(windows) { "ping -n 20 127.0.0.1 >nul" } else { "sleep 20" };
    let command = then(&["echo waiting for the database", wait]);
    for step_timeout_ms in [0, 300_000] {
        project.ctx.step_timeout_ms = step_timeout_ms;
        let result = project.run("shell", json!({"command": command, "timeout_ms": 1_500})).await;
        assert_eq!(result.status, ToolStatus::Timeout);
        assert!(result.preview.contains("timed out after 1500 ms"), "{}", result.preview);
        assert!(result.preview.contains("waiting for the database"), "the output is lost: {}", result.preview);
    }
    let result = project.run("verify", json!({"commands": [command], "timeout_ms": 1_500})).await;
    assert_eq!(result.status, ToolStatus::Timeout);
    assert!(result.preview.contains("timed out after 1500 ms"), "{}", result.preview);
    assert!(result.preview.contains("waiting for the database"), "the output is lost: {}", result.preview);
}

#[tokio::test]
async fn a_job_keeps_one_saved_copy_of_its_output() {
    let project = Project::new("job");
    project.file("log.txt", &test_log(40_000));
    let started = project.run("shell", json!({"command": print("log.txt"), "background": true})).await;
    assert_eq!(started.status, ToolStatus::Ok, "{}", started.preview);
    let done = project.run("job", json!({"action": "wait", "id": "job_1", "timeout_ms": 20_000})).await;
    assert!(done.preview.contains("1 failed, 2999 passed"), "{}", done.preview);
    assert_eq!(project.saved(&done), test_log(40_000));
    let again = project.run("job", json!({"action": "output", "id": "job_1"})).await;
    assert_eq!(again.stdout_handle, done.stdout_handle);
    assert_eq!(std::fs::read_dir(project.dir.join("artifacts")).unwrap().count(), 1);
}
