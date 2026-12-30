//! Lifecycle hooks (Phase 6 / D13, D24): user-configured shell commands run
//! on agent events.
//!
//! Hooks come only from the user config or a *trusted* project config (same
//! trust level as `[[permissions]]` and `[[mcp.servers]]`). Events:
//!
//! - `pre_tool`: runs before an allowed tool call executes. `cmd /C` on
//!   Windows, `sh -c` elsewhere, in the workspace root with the parent
//!   environment plus:
//!   `TEA_HOOK_EVENT`, `TEA_CALL_ID`, `TEA_TOOL_NAME`,
//!   `TEA_TOOL_ARGS` (JSON).
//!   Blocking convention: exit code `2` blocks the call (the last non-empty
//!   stdout line, else stderr line, becomes the reason), or exit `0` with
//!   `{"decision":"block","reason":"..."}` on stdout. Exit `0` allows. Any
//!   other exit code, spawn error or timeout is a **non-blocking** error
//!   recorded in `hook/result` (`error` set) so a broken hook never bricks
//!   the agent.
//! - `post_tool`: observational, runs after each tool result is recorded.
//!   Adds `TEA_TOOL_STATUS` and `TEA_TOOL_PREVIEW` (truncated).
//! - `turn_end`: runs once when the turn ends. Adds `TEA_OUTCOME`
//!   (`finished` | `max_steps` | `cancelled` | `error`).
//!
//! Default timeout 5000 ms (clamped 100..=60000), enforced with the OS process
//! sandbox (Windows Job Object) so a hanging hook and its children are killed.
//! stdout/stderr are captured (64 KiB cap, 300-char head in events) and pass
//! through the event log's secret redaction.

use async_trait::async_trait;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tea_tools::sandbox::ProcessSandbox;
use tokio::io::{AsyncRead, AsyncReadExt};

pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 5_000;
pub const MAX_HOOK_TIMEOUT_MS: u64 = 60_000;
const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const HEAD_CHARS: usize = 300;

/// One configured hook: `event` is `pre_tool` | `post_tool` | `turn_end`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookSpec {
    pub event: String,
    pub command: String,
    pub timeout_ms: Option<u64>,
    /// Optional glob matcher on the tool name for `pre_tool` / `post_tool`
    /// hooks (`*` wildcard, e.g. `shell` or `mcp__*`). `None` = every tool.
    /// Ignored for `turn_end`.
    pub matcher: Option<String>,
}

#[derive(Debug, Clone)]
pub enum HookEvent {
    PreTool { call_id: String, tool: String, args: Value },
    PostTool { call_id: String, tool: String, args: Value, status: String, preview: String },
    TurnEnd { outcome: String },
}

impl HookEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            HookEvent::PreTool { .. } => "pre_tool",
            HookEvent::PostTool { .. } => "post_tool",
            HookEvent::TurnEnd { .. } => "turn_end",
        }
    }

    fn env_vars(&self) -> Vec<(String, String)> {
        let mut v = vec![("TEA_HOOK_EVENT".to_string(), self.kind().to_string())];
        match self {
            HookEvent::PreTool { call_id, tool, args } => {
                v.push(("TEA_CALL_ID".into(), call_id.clone()));
                v.push(("TEA_TOOL_NAME".into(), tool.clone()));
                v.push(("TEA_TOOL_ARGS".into(), args.to_string()));
            }
            HookEvent::PostTool { call_id, tool, args, status, preview } => {
                v.push(("TEA_CALL_ID".into(), call_id.clone()));
                v.push(("TEA_TOOL_NAME".into(), tool.clone()));
                v.push(("TEA_TOOL_ARGS".into(), args.to_string()));
                v.push(("TEA_TOOL_STATUS".into(), status.clone()));
                v.push(("TEA_TOOL_PREVIEW".into(), preview.chars().take(500).collect()));
            }
            HookEvent::TurnEnd { outcome } => {
                v.push(("TEA_OUTCOME".into(), outcome.clone()));
            }
        }
        v
    }
}

#[derive(Debug, Clone)]
pub struct HookOutcome {
    pub event: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub stdout_head: String,
    pub stderr_head: String,
    pub error: Option<String>,
    /// `pre_tool` only: when set, the tool call is blocked with this reason.
    pub block: Option<String>,
}

impl HookOutcome {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "event": self.event,
            "exit_code": self.exit_code,
            "duration_ms": self.duration_ms,
            "timed_out": self.timed_out,
            "blocked": self.block.is_some(),
            "reason": self.block,
            "stdout_head": self.stdout_head,
            "stderr_head": self.stderr_head,
            "error": self.error,
        })
    }
}

#[async_trait]
pub trait HookRunner: Send + Sync {
    /// Run every hook registered for `event.kind()`, in configuration order.
    async fn run(&self, event: &HookEvent) -> Vec<HookOutcome>;
}

/// Runs hooks as shell commands in `workspace` with the same minimal
/// environment allowlist as shell commands, plus `TEA_*` variables.
pub struct CommandHookRunner {
    pub hooks: Vec<HookSpec>,
    pub workspace: PathBuf,
}

#[async_trait]
impl HookRunner for CommandHookRunner {
    async fn run(&self, event: &HookEvent) -> Vec<HookOutcome> {
        let mut out = Vec::new();
        let tool_name = match event {
            HookEvent::PreTool { tool, .. } | HookEvent::PostTool { tool, .. } => Some(tool.as_str()),
            HookEvent::TurnEnd { .. } => None,
        };
        for spec in &self.hooks {
            if spec.event != event.kind() || spec.command.trim().is_empty() {
                continue;
            }
            if let (Some(m), Some(t)) = (&spec.matcher, tool_name) {
                let m = m.trim();
                if !m.is_empty() && !tea_policy::glob_match(m, t) {
                    continue;
                }
            }
            out.push(run_one(spec, event, &self.workspace).await);
        }
        out
    }
}

/// Build the shell invocation for a hook command. On Windows the command is
/// appended with `raw_arg` so cmd.exe receives it verbatim (no MSVC-style
/// backslash escaping of quotes).
fn build_hook_command(command: &str) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut c = tokio::process::Command::new("cmd");
        c.raw_arg("/C");
        c.raw_arg(command);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    }
}

async fn read_capped<R: AsyncRead + Unpin>(mut r: R) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < MAX_CAPTURE_BYTES {
                    let room = MAX_CAPTURE_BYTES - kept.len();
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        }
    }
    kept
}

fn head(s: &str) -> String {
    s.trim().chars().take(HEAD_CHARS).collect()
}

async fn run_one(spec: &HookSpec, event: &HookEvent, workspace: &Path) -> HookOutcome {
    let timeout_ms = spec.timeout_ms.unwrap_or(DEFAULT_HOOK_TIMEOUT_MS).clamp(100, MAX_HOOK_TIMEOUT_MS);
    let started = Instant::now();
    let mut cmd = build_hook_command(&spec.command);
    cmd.current_dir(workspace).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    tea_tools::shell::apply_restricted_env(&mut cmd);
    for (k, v) in event.env_vars() {
        cmd.env(k, v);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return HookOutcome {
                event: event.kind().to_string(),
                exit_code: None,
                duration_ms: started.elapsed().as_millis() as u64,
                timed_out: false,
                stdout_head: String::new(),
                stderr_head: String::new(),
                error: Some(format!("spawn failed: {e}")),
                block: None,
            }
        }
    };
    let sandbox = ProcessSandbox::attach(&child);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_task = tokio::spawn(async move {
        match stdout {
            Some(s) => read_capped(s).await,
            None => Vec::new(),
        }
    });
    let err_task = tokio::spawn(async move {
        match stderr {
            Some(s) => read_capped(s).await,
            None => Vec::new(),
        }
    });
    let (status, timed_out, error) = match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()).await {
        Ok(Ok(st)) => (Some(st), false, None),
        Ok(Err(e)) => (None, false, Some(format!("wait failed: {e}"))),
        Err(_) => {
            sandbox.terminate();
            let _ = child.start_kill();
            let _ = child.wait().await;
            (None, true, Some(format!("hook timed out after {timeout_ms} ms")))
        }
    };
    let stdout_bytes = tokio::time::timeout(Duration::from_millis(1000), out_task).await.ok().and_then(|r| r.ok()).unwrap_or_default();
    let stderr_bytes = tokio::time::timeout(Duration::from_millis(1000), err_task).await.ok().and_then(|r| r.ok()).unwrap_or_default();
    let stdout_text = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr_text = String::from_utf8_lossy(&stderr_bytes).into_owned();
    let exit_code = status.and_then(|s| s.code());
    // Pre-tool block convention: exit code 2, or exit 0 with
    // {"decision":"block","reason":"..."} on stdout.
    let mut block = None;
    if event.kind() == "pre_tool" && !timed_out {
        if exit_code == Some(2) {
            let reason = stdout_text
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().to_string())
                .or_else(|| stderr_text.lines().rev().find(|l| !l.trim().is_empty()).map(|l| l.trim().to_string()))
                .unwrap_or_else(|| "blocked by pre_tool hook (exit 2)".to_string());
            block = Some(reason.chars().take(300).collect());
        } else if exit_code == Some(0) {
            if let Ok(v) = serde_json::from_str::<Value>(stdout_text.trim()) {
                if v.get("decision").and_then(|d| d.as_str()) == Some("block") {
                    let reason = v.get("reason").and_then(|r| r.as_str()).unwrap_or("blocked by pre_tool hook");
                    block = Some(reason.chars().take(300).collect());
                }
            }
        }
    }
    HookOutcome {
        event: event.kind().to_string(),
        exit_code,
        duration_ms: started.elapsed().as_millis() as u64,
        timed_out,
        stdout_head: head(&stdout_text),
        stderr_head: head(&stderr_text),
        error,
        block,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_hooks_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pre(tool: &str) -> HookEvent {
        HookEvent::PreTool { call_id: "c1".into(), tool: tool.into(), args: json!({"x": 1}) }
    }

    #[tokio::test]
    async fn command_hook_exit_2_blocks_json_block_blocks_and_exit_0_allows() {
        let dir = tmp("block");
        let runner = CommandHookRunner {
            hooks: vec![
                HookSpec {
                    event: "pre_tool".into(),
                    command: "if [ \"$TEA_TOOL_NAME\" = \"bad\" ]; then echo nope; exit 2; fi".into(),
                    timeout_ms: Some(3000),
                    matcher: None,
                },
                HookSpec {
                    event: "pre_tool".into(),
                    command: "if [ \"$TEA_TOOL_NAME\" = \"json\" ]; then echo '{\"decision\":\"block\",\"reason\":\"json says no\"}'; fi".into(),
                    timeout_ms: Some(3000),
                    matcher: None,
                },
                HookSpec { event: "post_tool".into(), command: "exit 2".into(), timeout_ms: Some(3000), matcher: None },
            ],
            workspace: dir.clone(),
        };
        // Non-Windows commands above use POSIX shell; adapt for Windows cmd.
        let runner = if cfg!(windows) {
            CommandHookRunner {
                hooks: vec![
                    HookSpec {
                        event: "pre_tool".into(),
                        command: "if \"%TEA_TOOL_NAME%\"==\"bad\" (echo nope& exit /b 2)".into(),
                        timeout_ms: Some(3000),
                        matcher: None,
                    },
                    HookSpec {
                        event: "pre_tool".into(),
                        command: "if \"%TEA_TOOL_NAME%\"==\"json\" echo {\"decision\":\"block\",\"reason\":\"json says no\"}".into(),
                        timeout_ms: Some(3000),
                        matcher: None,
                    },
                    HookSpec { event: "post_tool".into(), command: "exit /b 2".into(), timeout_ms: Some(3000), matcher: None },
                ],
                ..runner
            }
        } else {
            runner
        };

        let ok = runner.run(&pre("good")).await;
        assert!(ok.iter().all(|o| o.block.is_none()), "{ok:?}");
        assert_eq!(ok.len(), 2, "both pre_tool hooks run");

        let blocked = runner.run(&pre("bad")).await;
        let b: Vec<_> = blocked.iter().filter_map(|o| o.block.as_deref()).collect();
        assert_eq!(b, vec!["nope"], "{blocked:?}");
        assert_eq!(blocked[0].exit_code, Some(2));

        let blocked_json = runner.run(&pre("json")).await;
        let b: Vec<_> = blocked_json.iter().filter_map(|o| o.block.as_deref()).collect();
        assert_eq!(b, vec!["json says no"], "{blocked_json:?}");

        // post_tool hooks never block (exit 2 is just an exit code there).
        let post =
            runner.run(&HookEvent::PostTool { call_id: "c1".into(), tool: "bad".into(), args: json!({}), status: "ok".into(), preview: "p".into() }).await;
        assert_eq!(post.len(), 1);
        assert!(post[0].block.is_none());
        assert_eq!(post[0].exit_code, Some(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn matcher_limits_pre_and_post_tool_hooks_to_matching_tools() {
        let dir = tmp("matcher");
        let runner = CommandHookRunner {
            hooks: vec![
                // exit 2 only ever triggers for tools matching `shell*`
                HookSpec { event: "pre_tool".into(), command: "exit 2".into(), timeout_ms: Some(3000), matcher: Some("shell*".into()) },
                // mcp__* matcher, should not fire for plain tools
                HookSpec { event: "pre_tool".into(), command: "exit 2".into(), timeout_ms: Some(3000), matcher: Some("mcp__*".into()) },
                // matcher is ignored for turn_end
                HookSpec { event: "turn_end".into(), command: "echo ok".into(), timeout_ms: Some(3000), matcher: Some("shell".into()) },
            ],
            workspace: dir.clone(),
        };
        // shell / shell_bg match `shell*` -> one blocked outcome (the mcp__* hook does not fire)
        let shell_out = runner.run(&pre("shell")).await;
        assert_eq!(shell_out.len(), 1, "{shell_out:?}");
        assert_eq!(shell_out[0].block.as_deref(), Some("blocked by pre_tool hook (exit 2)"));
        // read does not match either matcher -> no hooks run
        let read_out = runner.run(&pre("read")).await;
        assert!(read_out.is_empty(), "{read_out:?}");
        // mcp__foo matches `mcp__*`
        let mcp_out = runner.run(&pre("mcp__foo__bar")).await;
        assert_eq!(mcp_out.len(), 1, "{mcp_out:?}");
        assert!(mcp_out[0].block.is_some());
        // turn_end ignores matcher
        let end = runner.run(&HookEvent::TurnEnd { outcome: "finished".into() }).await;
        assert_eq!(end.len(), 1, "{end:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hanging_hook_times_out_non_blocking_and_env_is_passed() {
        let dir = tmp("timeout");
        let secret_key = "TEA_HOOK_SECRET_LEAK_TEST";
        std::env::set_var(secret_key, "TopSecret-hook-value-9271");
        // Long enough that a broken timeout (waiting for the command) clearly shows,
        // while the prompt-timeout bound below still tolerates a heavily loaded machine.
        let slow = if cfg!(windows) { "ping -n 20 127.0.0.1 >nul" } else { "sleep 20" };
        let env_dump = if cfg!(windows) {
            "echo %TEA_HOOK_EVENT%:%TEA_TOOL_NAME%:%TEA_HOOK_SECRET_LEAK_TEST%>env.txt"
        } else {
            "echo \"$TEA_HOOK_EVENT:$TEA_TOOL_NAME:$TEA_HOOK_SECRET_LEAK_TEST\" > env.txt"
        };
        let runner = CommandHookRunner {
            hooks: vec![
                HookSpec { event: "pre_tool".into(), command: slow.into(), timeout_ms: Some(150), matcher: None },
                HookSpec { event: "pre_tool".into(), command: env_dump.into(), timeout_ms: Some(3000), matcher: None },
            ],
            workspace: dir.clone(),
        };
        let t0 = Instant::now();
        let out = runner.run(&pre("demo")).await;
        // The configured hook timeout is 150 ms. On a loaded machine timer delivery can be
        // delayed by seconds; the broken-timeout failure mode waits ~20 s for the slow
        // command, so an 8 s bound still distinguishes prompt timeout from no timeout.
        assert!(t0.elapsed().as_millis() < 8000, "timeout must fire promptly: {:?}", t0.elapsed());
        assert!(out[0].timed_out, "{out:?}");
        assert!(out[0].block.is_none(), "timeout is non-blocking");
        assert!(out[0].error.as_deref().unwrap_or("").contains("timed out"), "{out:?}");
        assert!(!out[1].timed_out);
        let dumped = std::fs::read_to_string(dir.join("env.txt")).unwrap_or_default();
        assert!(dumped.trim().starts_with("pre_tool:demo"), "env vars passed to hook: {dumped:?}");
        assert!(!dumped.contains("TopSecret-hook-value-9271"), "hook inherited a secret: {dumped:?}");
        std::env::remove_var(secret_key);

        // Events without configured hooks produce no outcomes.
        let none = runner.run(&HookEvent::TurnEnd { outcome: "finished".into() }).await;
        assert!(none.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "hooks_props.rs"]
mod props;
