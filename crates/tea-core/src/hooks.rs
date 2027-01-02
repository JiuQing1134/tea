//! Lifecycle hooks (Phase 6 / D13, D24): user-configured shell commands run
//! on agent events.
//!
//! Hooks come only from the user config or a *trusted* project config (same
//! trust level as `[[permissions]]` and `[[mcp.servers]]`). They run with
//! `cmd /C` on Windows and `sh -c` elsewhere, in the workspace root, with the
//! environment allowlist of shell commands. Programs are looked up on PATH
//! first and in the workspace last.
//!
//! Every hook gets the event as one JSON object on stdin. The field names are
//! those of Claude Code hooks: `hook_event_name`, `cwd`, and for tool events
//! `tool_name`, `tool_input` and `tool_use_id`. Short commands can use `TEA_*`
//! variables instead. Events:
//!
//! - `pre_tool`: runs before an allowed tool call executes, with
//!   `TEA_HOOK_EVENT`, `TEA_CALL_ID`, `TEA_TOOL_NAME`,
//!   `TEA_TOOL_ARGS` (JSON).
//!   Blocking convention: exit code `2` blocks the call (the last non-empty
//!   stdout line, else stderr line, becomes the reason), or exit `0` with
//!   `{"decision":"block","reason":"..."}` on stdout; a Claude Code
//!   `permissionDecision` of `deny` or `ask` blocks too. Exit `0` allows. Any
//!   other exit code, spawn error or timeout is a **non-blocking** error
//!   recorded in `hook/result` (`error` set) so a broken hook never bricks
//!   the agent.
//! - `post_tool`: observational, runs after each tool result is recorded.
//!   Adds `tool_status` / `TEA_TOOL_STATUS` and `tool_preview` /
//!   `TEA_TOOL_PREVIEW` (truncated).
//! - `turn_end`: runs once when the turn ends. Adds `outcome` / `TEA_OUTCOME`
//!   (`finished` | `max_steps` | `cancelled` | `error`).
//!
//! `TEA_TOOL_ARGS` is not set when the arguments are too long for a variable.
//! A `pre_tool` hook whose command names it then blocks the call, since it has
//! no way to check it. On Windows, characters that `cmd.exe` would act on are
//! written as `\u0026` in `TEA_TOOL_ARGS` and as spaces in the other variables.
//!
//! Default timeout 5000 ms (clamped 100..=60000); a hanging hook and everything
//! it started are killed. stdout/stderr are captured (64 KiB cap, 300-char head
//! in events) and pass through the event log's secret redaction.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 5_000;
pub const MAX_HOOK_TIMEOUT_MS: u64 = 60_000;
const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const HEAD_CHARS: usize = 300;
const ARGS_VAR: &str = "TEA_TOOL_ARGS";

/// One configured hook. The event name also selects the stdin dialect:
/// native Tea (`pre_tool`, `post_tool`, `turn_end`) or imported Claude Code.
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

fn claude_event(event: &str) -> &str {
    match event {
        "pre_tool" => "PreToolUse",
        "post_tool" => "PostToolUse",
        "turn_end" => "Stop",
        other => other,
    }
}

impl HookSpec {
    /// Keep the Tea matcher and command, but deliver Claude Code's JSON to the command.
    pub fn with_claude_input(mut self) -> Self {
        self.event = claude_event(&self.event).to_owned();
        self
    }
}

fn claude_tool(tool: &str, args: &mut Value) -> String {
    let (name, renames): (&str, &[(&str, &str)]) = match tool {
        "shell" => ("Bash", &[("timeout_ms", "timeout"), ("background", "run_in_background")]),
        "read" => ("Read", &[("path", "file_path")]),
        "write" => ("Write", &[("path", "file_path")]),
        "edit" => ("Edit", &[("path", "file_path")]),
        "glob" => ("Glob", &[]),
        "grep" => ("Grep", &[]),
        "web_fetch" => ("WebFetch", &[]),
        "subagent" => ("Agent", &[("task", "prompt"), ("role", "subagent_type")]),
        other => (other, &[]),
    };
    if let Some(fields) = args.as_object_mut() {
        for &(from, to) in renames {
            if let Some(value) = fields.remove(from) {
                fields.insert(to.to_owned(), value);
            }
        }
    }
    name.to_owned()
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

    /// The event as the hook reads it on stdin.
    fn input(&self, workspace: &Path, event: &str) -> Value {
        let cwd = workspace.to_string_lossy();
        let mut input = match self {
            HookEvent::PreTool { call_id, tool, args } => {
                json!({"hook_event_name": event, "cwd": cwd, "tool_name": tool, "tool_input": args, "tool_use_id": call_id})
            }
            HookEvent::PostTool { call_id, tool, args, status, preview } => json!({
                "hook_event_name": event, "cwd": cwd, "tool_name": tool, "tool_input": args, "tool_use_id": call_id,
                "tool_status": status, "tool_preview": preview,
            }),
            HookEvent::TurnEnd { outcome } => json!({"hook_event_name": event, "cwd": cwd, "outcome": outcome}),
        };
        if event != self.kind() {
            match self {
                HookEvent::PreTool { tool, .. } | HookEvent::PostTool { tool, .. } => {
                    input["tool_name"] = Value::String(claude_tool(tool, &mut input["tool_input"]));
                    if let HookEvent::PostTool { preview, .. } = self {
                        input["tool_response"] = json!(preview);
                    }
                }
                HookEvent::TurnEnd { .. } => input["stop_hook_active"] = Value::Bool(false),
            }
        }
        input
    }
}

#[derive(Debug, Clone, Default)]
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
            if (spec.event != event.kind() && spec.event != claude_event(event.kind())) || spec.command.trim().is_empty() {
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
        c.raw_arg(tea_runner::launch::cmd_line(command));
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    }
}

/// How long `TEA_TOOL_ARGS` may be for a hook. Linux takes 128 KiB for one
/// variable, Windows 32,767 characters, and `cmd.exe` 8,191 for a command line
/// after it has filled in the variables.
fn room_for_args(command: &str) -> usize {
    match (cfg!(windows), names_args(command)) {
        (false, _) => 128_000,
        (true, false) => 32_000,
        (true, true) => 8_000usize.saturating_sub(command.len()),
    }
}

fn names_args(command: &str) -> bool {
    command.to_ascii_uppercase().contains(ARGS_VAR)
}

/// `cmd.exe` fills in `%NAME%` first and looks for operators afterwards, so a
/// `&` in a variable starts another command. The arguments come from the model
/// and the preview may come from a web page.
fn for_cmd(name: &str, value: &str) -> String {
    let operators = ['&', '|', '<', '>', '^', '%', '!', '(', ')'];
    if name != ARGS_VAR {
        return value.replace(operators, " ").replace('"', " ");
    }
    // The same JSON: these characters only occur inside its strings.
    let json = value.replace(r"\\", r"\u005c").replace(r#"\""#, r"\u0022");
    operators.iter().fold(json, |json, c| json.replace(*c, &format!("\\u{:04x}", *c as u32)))
}

fn head(s: &str) -> String {
    s.trim().chars().take(HEAD_CHARS).collect()
}

/// Why a `pre_tool` hook refuses the call, if it does.
fn refusal(exit_code: Option<i32>, stdout: &str, stderr: &str) -> Option<String> {
    let reason = match exit_code? {
        2 => {
            let last_line = |text: &str| text.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(String::from);
            last_line(stdout).or_else(|| last_line(stderr)).unwrap_or_else(|| "blocked by pre_tool hook (exit 2)".into())
        }
        0 => {
            let answer: Value = serde_json::from_str(stdout.trim()).ok()?;
            let claude = &answer["hookSpecificOutput"];
            let reason = if answer["decision"] == "block" {
                &answer["reason"]
            } else if claude["permissionDecision"] == "deny" || claude["permissionDecision"] == "ask" {
                &claude["permissionDecisionReason"]
            } else {
                return None;
            };
            reason.as_str().unwrap_or("blocked by pre_tool hook").to_string()
        }
        _ => return None,
    };
    Some(reason.chars().take(300).collect())
}

async fn run_one(spec: &HookSpec, event: &HookEvent, workspace: &Path) -> HookOutcome {
    let pre_tool = event.kind() == "pre_tool";
    let mut outcome = HookOutcome { event: event.kind().to_string(), ..HookOutcome::default() };
    let mut cmd = build_hook_command(&spec.command);
    cmd.current_dir(workspace).stdin(Stdio::piped());
    tea_tools::shell::apply_restricted_env(&mut cmd);
    tea_runner::launch::path_before_cwd(cmd.as_std_mut());
    for (name, value) in event.env_vars() {
        let value = if cfg!(windows) { for_cmd(&name, &value) } else { value };
        if name == ARGS_VAR && value.len() > room_for_args(&spec.command) {
            if pre_tool && names_args(&spec.command) {
                outcome.block =
                    Some(format!("the arguments ({} bytes) are too long for {ARGS_VAR}, which this hook reads; it can read them from stdin", value.len()));
                return outcome;
            }
            continue;
        }
        cmd.env(name, value.replace('\0', " "));
    }
    let (mut child, sandbox) = match tea_tools::child::spawn(&mut cmd) {
        Ok(started) => started,
        Err(e) => {
            outcome.error = Some(format!("spawn failed: {e}"));
            return outcome;
        }
    };
    let (stdin, input) = (child.stdin.take(), event.input(workspace, &spec.event).to_string());
    let writer = tokio::spawn(async move {
        if let Some(mut stdin) = stdin {
            // This fails when the hook ends without reading its input.
            let _ = stdin.write_all(input.as_bytes()).await;
        }
    });
    let timeout_ms = spec.timeout_ms.unwrap_or(DEFAULT_HOOK_TIMEOUT_MS).clamp(100, MAX_HOOK_TIMEOUT_MS);
    let done = tea_tools::child::wait(child, sandbox, timeout_ms, MAX_CAPTURE_BYTES, &CancellationToken::new()).await;
    writer.abort();

    let stdout = done.stdout.text(tea_tools::shell::decode_console_output);
    let stderr = done.stderr.text(tea_tools::shell::decode_console_output);
    outcome.exit_code = done.exit_code;
    outcome.duration_ms = done.duration_ms;
    outcome.timed_out = done.timed_out;
    outcome.stdout_head = head(&stdout);
    outcome.stderr_head = head(&stderr);
    if pre_tool {
        outcome.block = refusal(done.exit_code, &stdout, &stderr);
    }
    outcome.error = match done.exit_code {
        _ if done.timed_out => Some(format!("hook timed out after {timeout_ms} ms")),
        None => Some("hook ended without an exit code".into()),
        Some(code) if pre_tool && code != 0 && code != 2 => Some(format!("hook failed with exit code {code}; only 2 blocks the call")),
        Some(_) => None,
    };
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_hooks_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pre(tool: &str) -> HookEvent {
        HookEvent::PreTool { call_id: "c1".into(), tool: tool.into(), args: json!({"x": 1}) }
    }

    #[test]
    fn claude_inputs_translate_only_the_imported_hooks() {
        let cwd = Path::new("work");
        let shell = HookEvent::PreTool { call_id: "1".into(), tool: "shell".into(), args: json!({"command":"echo ok","timeout_ms":1500,"background":true}) };
        let input = shell.input(cwd, claude_event(shell.kind()));
        assert_eq!(input["hook_event_name"], "PreToolUse");
        assert_eq!(input["tool_name"], "Bash");
        assert_eq!(input["tool_input"], json!({"command":"echo ok","timeout":1500,"run_in_background":true}));
        for (tool, name) in [("read", "Read"), ("write", "Write"), ("edit", "Edit"), ("grep", "Grep")] {
            let event =
                HookEvent::PostTool { call_id: "2".into(), tool: tool.into(), args: json!({"path":"src/lib.rs"}), status: "ok".into(), preview: "done".into() };
            let input = event.input(cwd, claude_event(event.kind()));
            assert_eq!(input["hook_event_name"], "PostToolUse");
            assert_eq!(input["tool_name"], name);
            let key = if tool == "grep" { "path" } else { "file_path" };
            assert_eq!(input["tool_input"][key], "src/lib.rs");
            assert_eq!(input["tool_response"], "done");
            let native = event.input(cwd, event.kind());
            assert_eq!(native["tool_name"], tool);
            assert_eq!(native["tool_input"], json!({"path":"src/lib.rs"}));
        }
        let stop = HookEvent::TurnEnd { outcome: "finished".into() };
        assert_eq!(stop.input(cwd, claude_event(stop.kind()))["hook_event_name"], "Stop");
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

    #[test]
    fn a_refusal_in_the_claude_code_format_blocks() {
        let answer = |decision: &str| {
            json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": decision, "permissionDecisionReason": "not here"}}).to_string()
        };
        assert_eq!(refusal(Some(0), &answer("deny"), "").as_deref(), Some("not here"));
        assert_eq!(refusal(Some(0), &answer("ask"), "").as_deref(), Some("not here"));
        assert_eq!(refusal(Some(0), &answer("allow"), ""), None);
        assert_eq!(refusal(Some(1), &answer("deny"), ""), None);
        assert_eq!(refusal(Some(0), "[1]", ""), None);
    }

    #[test]
    fn values_for_cmd_hold_no_operators_and_the_arguments_stay_the_same_json() {
        let args = json!({"path": r#"a" & calc & "\"#, "content": "%PATH% !x! (1 < 2 | 3 > 2) ^\n\\\"& 中文"});
        let safe = for_cmd(ARGS_VAR, &args.to_string());
        assert!(!safe.contains(['&', '|', '<', '>', '^', '%', '!', '(', ')']), "{safe}");
        assert!(!safe.contains(r#"\""#), "a quote inside a string would end it for cmd.exe: {safe}");
        assert_eq!(serde_json::from_str::<Value>(&safe).unwrap(), args);
        assert_eq!(for_cmd("TEA_TOOL_PREVIEW", r#"a"&b|c 100%"#), "a  b c 100 ");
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
