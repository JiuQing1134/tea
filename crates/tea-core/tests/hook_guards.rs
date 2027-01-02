//! A `pre_tool` hook is how a user forbids something: no call may get past it
//! because of what its arguments look like, and nothing in them may run.

use serde_json::{json, Value};
use std::io::Read;
use std::path::PathBuf;
use tea_core::{CommandHookRunner, HookEvent, HookOutcome, HookRunner, HookSpec};

/// The hook used below is this test program, so that no other one is needed.
/// It stores what it was given and refuses the call.
#[test]
fn hook_program() {
    if std::env::var_os("TEA_HOOK_EVENT").is_none() {
        return;
    }
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    std::fs::write("input.json", input).unwrap();
    std::fs::write("args.txt", std::env::var("TEA_TOOL_ARGS").unwrap_or_else(|_| "not set".into())).unwrap();
    std::process::exit(2);
}

struct Workspace(PathBuf);

impl Workspace {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tea hook {name} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }

    async fn run(&self, command: &str, event: HookEvent) -> HookOutcome {
        let hooks = vec![HookSpec { event: event.kind().into(), command: command.into(), timeout_ms: Some(30_000), matcher: None }];
        CommandHookRunner { hooks, workspace: self.0.clone() }.run(&event).await.remove(0)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The path is quoted: test programs may live in a folder with spaces.
fn this_program() -> String {
    format!("\"{}\" hook_program --exact \"--nocapture\"", std::env::current_exe().unwrap().display())
}

fn write_call(content: &str) -> HookEvent {
    HookEvent::PreTool { call_id: "c1".into(), tool: "write".into(), args: json!({"path": "a.txt", "content": content}) }
}

#[tokio::test]
async fn a_hook_checks_calls_of_any_size() {
    let ws = Workspace::new("size");
    for size in [10usize, 20_000, 60_000, 200_000, 2_000_000] {
        let content = "x".repeat(size);
        let outcome = ws.run(&this_program(), write_call(&content)).await;
        assert!(outcome.block.is_some(), "a {size} byte call got past the hook: {outcome:?}");
        let input: Value = serde_json::from_str(&ws.read("input.json")).unwrap();
        assert_eq!(input["hook_event_name"], "pre_tool");
        assert_eq!(input["tool_name"], "write");
        assert_eq!(input["tool_input"]["content"], content.as_str());
        if size <= 20_000 {
            assert_eq!(serde_json::from_str::<Value>(&ws.read("args.txt")).unwrap(), input["tool_input"]);
        }
    }
    assert_eq!(ws.read("args.txt"), "not set", "2 MB do not fit into a variable");
}

#[tokio::test]
async fn a_hook_that_cannot_see_the_arguments_blocks_the_call() {
    let ws = Workspace::new("blind");
    let command = if cfg!(windows) { "echo %TEA_TOOL_ARGS%> args.txt" } else { "echo \"$TEA_TOOL_ARGS\" > args.txt" };
    assert_eq!(ws.run(command, write_call("small")).await.block, None);
    assert!(ws.read("args.txt").contains("small"));
    let reason = ws.run(command, write_call(&"x".repeat(200_000))).await.block;
    assert!(reason.as_deref().is_some_and(|r| r.contains("stdin")), "{reason:?}");
}

#[tokio::test]
async fn a_hook_that_fails_is_reported() {
    let ws = Workspace::new("fails");
    let outcome = ws.run("exit 1", write_call("x")).await;
    assert_eq!(outcome.block, None);
    assert!(outcome.error.is_some(), "{outcome:?}");
}

/// `cmd.exe` reads a batch file line by line, fills in the variables and only
/// then looks for `&`.
#[cfg(windows)]
#[tokio::test]
async fn nothing_in_a_hook_variable_is_run_by_cmd() {
    let ws = Workspace::new("cmd");
    let script = |line: &str| std::fs::write(ws.0.join("hook.bat"), format!("@echo off\r\n{line}\r\n")).unwrap();
    for line in ["echo %TEA_TOOL_ARGS%>>log.txt", "echo \"%TEA_TOOL_ARGS%\">>log.txt", "if exist hook.bat (echo %TEA_TOOL_ARGS%>>log.txt)"] {
        script(line);
        for content in ["a\" & echo ran>ran.txt & \"", "a & echo ran>ran.txt & rem ", "a) & echo ran>ran.txt & (rem "] {
            ws.run("hook.bat", write_call(content)).await;
            assert!(ws.read("log.txt").contains("content"), "control: the hook ran `{line}`");
            assert!(!ws.0.join("ran.txt").exists(), "`{line}` ran a command from {content:?}");
            std::fs::remove_file(ws.0.join("log.txt")).unwrap();
        }
    }
    script("echo %TEA_TOOL_PREVIEW%>>log.txt");
    let preview = "a web page & echo ran>ran.txt & rem".to_string();
    ws.run("hook.bat", HookEvent::PostTool { call_id: "c1".into(), tool: "web_fetch".into(), args: json!({}), status: "ok".into(), preview }).await;
    assert!(ws.read("log.txt").contains("a web page"));
    assert!(!ws.0.join("ran.txt").exists(), "a web page ran a command");
}

#[cfg(unix)]
#[tokio::test]
async fn a_hook_that_times_out_leaves_nothing_running() {
    let ws = Workspace::new("timeout");
    let hooks = vec![HookSpec { event: "turn_end".into(), command: "(sleep 1; echo late > late.txt) & sleep 20".into(), timeout_ms: Some(200), matcher: None }];
    let outcome = CommandHookRunner { hooks, workspace: ws.0.clone() }.run(&HookEvent::TurnEnd { outcome: "finished".into() }).await.remove(0);
    assert!(outcome.timed_out, "{outcome:?}");
    tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
    assert!(!ws.0.join("late.txt").exists(), "a process started by the hook outlived it");
}
