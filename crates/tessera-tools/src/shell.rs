use crate::artifact::ArtifactStore;
use crate::jobs::{DEFAULT_BG_TIMEOUT_MS, MAX_BG_TIMEOUT_MS};
use crate::sandbox::ProcessSandbox;
use crate::tool::*;
use crate::truncate::{collapse_carriage_returns, truncate_middle};
use async_trait::async_trait;
use serde_json::json;
use std::time::{Duration, Instant};
use tessera_protocol::{redact_secrets, ToolCall, ToolResult, ToolStatus, ToolSpec};

const MAX_INLINE_CHARS: usize = 12_000;

/// Environment variables passed through to shell commands (allowlist). Anything
/// else — API keys, tokens, credentials, custom secrets — is dropped so a shell
/// command cannot read provider keys from the harness environment.
const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "PATHEXT",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TZ",
    "TMPDIR",
    "SystemRoot",
    "windir",
    "ComSpec",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramData",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "CARGO_TARGET_DIR",
];

pub(crate) fn apply_restricted_env(cmd: &mut tokio::process::Command) {
    cmd.env_clear();
    for (k, v) in std::env::vars() {
        let keep = ENV_ALLOWLIST.iter().any(|a| {
            if cfg!(windows) {
                a.eq_ignore_ascii_case(&k)
            } else {
                *a == k
            }
        });
        if keep {
            cmd.env(&k, &v);
        }
    }
}

/// Build the platform shell invocation. On Windows the command is appended
/// with `raw_arg` so cmd.exe receives it verbatim (no MSVC-style escaping of
/// quotes or operators); with `TESSERA_SANDBOX=lowbox` it is instead routed
/// through the hidden `__sandbox-exec` helper that launches cmd.exe under a
/// Low-integrity restricted token (write jail bounded to `workspace`). On Unix
/// the sandbox is chosen by `TESSERA_SANDBOX` (see
/// [`crate::sandbox::sandbox_mode_from_env`]):
/// - Linux: `bwrap` when installed (read-only root + rw workspace bind), else
///   Landlock filesystem confinement via `pre_exec` (read+execute everywhere,
///   write only workspace + temp dirs + `/dev` char devices).
/// - macOS: `/usr/bin/sandbox-exec` with a Seatbelt profile when available.
fn build_shell_command_with(
    command: &str,
    cwd: &std::path::Path,
    workspace: &std::path::Path,
    mode: crate::sandbox::SandboxMode,
) -> tokio::process::Command {
    #[cfg(windows)]
    {
        use crate::sandbox::{lowbox_helper_args, lowbox_helper_exe, SandboxMode};
        let _ = cwd;
        if matches!(mode, SandboxMode::Lowbox) {
            let raw = format!("cmd.exe /C {command}");
            let mut c = tokio::process::Command::new(lowbox_helper_exe());
            c.args(lowbox_helper_args(workspace, &raw));
            return c;
        }
        let mut c = tokio::process::Command::new("cmd");
        c.raw_arg("/C");
        c.raw_arg(command);
        c
    }
    #[cfg(target_os = "linux")]
    {
        use crate::sandbox::{bwrap_launch, find_bwrap, landlock_restrict_fs, landlock_supported, LaunchPlan, SandboxMode};
        if matches!(mode, SandboxMode::Auto | SandboxMode::Bwrap) && find_bwrap().is_some() {
            if let LaunchPlan::Wrapped { program, args } = bwrap_launch(command, cwd) {
                let mut c = tokio::process::Command::new(program);
                c.args(args);
                return c;
            }
        }
        if matches!(mode, SandboxMode::Auto | SandboxMode::Landlock) && landlock_supported() {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c").arg(command);
            let ws = cwd.to_path_buf();
            // SAFETY: the closure runs in the forked child before exec and only
            // creates/restricts a Landlock ruleset (no shared-state mutation).
            unsafe {
                c.pre_exec(move || landlock_restrict_fs(&ws));
            }
            return c;
        }
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    }
    #[cfg(target_os = "macos")]
    {
        use crate::sandbox::{seatbelt_launch, LaunchPlan, SandboxMode};
        if matches!(mode, SandboxMode::Auto | SandboxMode::Seatbelt)
            && std::path::Path::new("/usr/bin/sandbox-exec").exists()
        {
            if let LaunchPlan::Wrapped { program, args } =
                seatbelt_launch("sh", &["-c".to_string(), command.to_string()], cwd)
            {
                let mut c = tokio::process::Command::new(program);
                c.args(args);
                return c;
            }
        }
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = mode;
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    }
}

pub struct ShellTool {
    pub default_timeout_ms: u64,
    pub max_timeout_ms: u64,
}

impl Default for ShellTool {
    fn default() -> Self {
        Self { default_timeout_ms: 120_000, max_timeout_ms: 600_000 }
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "shell".into(),
            description: format!(
                "Run a shell command ({shell}). Output is captured; non-zero exit codes are reported as errors (exit_code preserved). Default timeout {}s (max {}s). Large output is spilled to an artifact handle. With background=true the command starts immediately and a job id is returned; use the `job` tool (list/output/wait/kill) to manage it (background default timeout {}s, max {}s).",
                self.default_timeout_ms / 1000,
                self.max_timeout_ms / 1000,
                DEFAULT_BG_TIMEOUT_MS / 1000,
                MAX_BG_TIMEOUT_MS / 1000,
                shell = if cfg!(windows) { "cmd /C" } else { "sh -c" }
            ),
            schema: schema_object(
                json!({
                    "command": {"type": "string"},
                    "timeout_ms": {"type": "integer", "description": "timeout in ms"},
                    "cwd": {"type": "string", "description": "working directory (default: session cwd)"},
                    "background": {"type": "boolean", "description": "run in the background and return a job id immediately (use job(list|output|wait|kill))"}
                }),
                &["command"],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: true,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(command) = arg_str(&call.arguments, "command") else {
            return missing_arg_error(&call.id, "shell", "command");
        };
        let background = call
            .arguments
            .get("background")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let timeout_ms = if background {
            call.arguments
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_BG_TIMEOUT_MS)
                .clamp(100, MAX_BG_TIMEOUT_MS)
        } else {
            call.arguments
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(self.default_timeout_ms)
                .clamp(1, self.max_timeout_ms)
        };
        let cwd = match arg_str(&call.arguments, "cwd") {
            Some(c) => {
                let resolved = ctx.resolve(&c);
                // Resolve symlinks and `..` so the working directory actually
                // used matches the canonical path the policy gate compares
                // against the workspace root (an outside cwd is escalated to
                // Ask/Deny there; kernel.rs evaluates `cwd` with the policy).
                std::fs::canonicalize(&resolved).unwrap_or(resolved)
            }
            None => ctx.cwd.as_ref().clone(),
        };
        let started = Instant::now();
        let mode = crate::sandbox::sandbox_mode_from_env();

        let mut cmd = build_shell_command_with(&command, &cwd, &ctx.cwd, mode);
        cmd.current_dir(&cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        apply_restricted_env(&mut cmd);
        #[cfg(windows)]
        if mode == crate::sandbox::SandboxMode::Lowbox {
            // Low-integrity children cannot write to the user's %TEMP%: hand
            // them a Low-labeled per-workspace temp dir instead.
            let tmp = crate::sandbox::lowbox_tmp_dir(&ctx.cwd);
            cmd.env("TEMP", &tmp).env("TMP", &tmp);
        }
        #[cfg(not(windows))]
        let _ = mode;

        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return ToolResult::error(&call.id, format!("spawn failed: {e}"));
            }
        };
        let pid = child.id();
        // Phase 5: put the child in an OS sandbox (Windows Job Object with
        // KILL_ON_JOB_CLOSE) so the whole process tree dies with the tool.
        let sandbox = ProcessSandbox::attach(&child);

        if background {
            let job = ctx.jobs.spawn(
                command.clone(),
                cwd.display().to_string(),
                pid,
                child,
                sandbox,
                timeout_ms,
                ctx.cancel.clone(),
            );
            let preview = format!(
                "[background job started: {} (pid={:?})] {}\nUse job(action=\"output\"|\"wait\"|\"kill\", id=\"{}\") to inspect or stop it. Timeout: {}s.",
                job.id,
                pid,
                command,
                job.id,
                timeout_ms / 1000
            );
            let mut r = ToolResult::ok(&call.id, preview);
            r.duration_ms = started.elapsed().as_millis() as u64;
            return r;
        }

        let waited = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()).await;
        match waited {
            Err(_) => {
                // timeout: kill the whole process tree
                sandbox.terminate();
                if !sandbox.active() {
                    if let Some(pid) = pid {
                        #[cfg(windows)]
                        {
                            let _ = tokio::process::Command::new("taskkill")
                                .args(["/F", "/T", "/PID", &pid.to_string()])
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .status()
                                .await;
                        }
                        #[cfg(not(windows))]
                        {
                            let _ = std::process::Command::new("kill")
                                .args(["-TERM", &pid.to_string()])
                                .status();
                        }
                    }
                }
                let mut r = ToolResult::error(
                    &call.id,
                    format!("command timed out after {timeout_ms} ms (process tree killed)"),
                );
                r.status = ToolStatus::Timeout;
                r.duration_ms = started.elapsed().as_millis() as u64;
                r
            }
            Ok(Err(e)) => ToolResult::error(&call.id, format!("wait failed: {e}")),
            Ok(Ok(output)) => {
                let exit_code = output.status.code();
                // Redact secrets before the output is shown, spilled to an
                // artifact, or written to events.
                let stdout = redact_secrets(&collapse_carriage_returns(&String::from_utf8_lossy(&output.stdout)));
                let stderr = redact_secrets(&collapse_carriage_returns(&String::from_utf8_lossy(&output.stderr)));
                let stderr_head = stderr
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .map(|l| l.trim_end().chars().take(300).collect::<String>());
                let mut combined = String::new();
                combined.push_str(&stdout);
                if !stderr.trim().is_empty() {
                    if !combined.is_empty() && !combined.ends_with('\n') {
                        combined.push('\n');
                    }
                    combined.push_str("[stderr]\n");
                    combined.push_str(&stderr);
                }
                let truncated = truncate_middle(&combined, MAX_INLINE_CHARS);
                let mut preview = truncated.text;
                let mut handle = None;
                if truncated.truncated {
                    let store = ArtifactStore::new(&ctx.artifact_dir);
                    if let Ok(h) = store.save(&combined) {
                        preview.push_str(&format!(
                            "\n[full output saved: handle={h}. Use read_handle to inspect ranges.]"
                        ));
                        handle = Some(h);
                    }
                }
                let ok = exit_code == Some(0);
                let mut r = ToolResult {
                    call_id: call.id.clone(),
                    status: if ok { ToolStatus::Ok } else { ToolStatus::Error },
                    exit_code,
                    preview: if preview.trim().is_empty() { format!("exit_code={exit_code:?}") } else { preview },
                    stdout_handle: handle,
                    stderr_head,
                    truncated: truncated.truncated,
                    artifact: None,
                    duration_ms: started.elapsed().as_millis() as u64,
                    changed_paths: Vec::new(),
                };
                if !ok && r.preview.is_empty() {
                    r.preview = format!("command failed with exit_code={exit_code:?}");
                }
                r
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ToolCtx {
        let dir = std::env::temp_dir().join(format!("tessera_shell_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        ToolCtx::new(&dir, dir.join("artifacts"))
    }

    #[tokio::test]
    async fn exit_code_and_stderr_preserved() {
        let cmd = if cfg!(windows) {
            "echo before & echo boom 1>&2 & exit /b 7"
        } else {
            "echo before; echo boom 1>&2; exit 7"
        };
        let call = ToolCall {
            id: "c1".into(),
            name: "shell".into(),
            arguments: json!({"command": cmd}),
        };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        assert_eq!(r.status, ToolStatus::Error);
        assert_eq!(r.exit_code, Some(7));
        assert!(r.preview.contains("before"));
        assert_eq!(r.stderr_head.as_deref(), Some("boom"));
    }

    #[tokio::test]
    async fn explicit_in_workspace_cwd_is_used() {
        let dir = std::env::temp_dir().join(format!("tessera_shell_cwd_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let cmd = if cfg!(windows) { "cd" } else { "pwd" };
        let call = ToolCall {
            id: "c1".into(),
            name: "shell".into(),
            arguments: json!({"command": cmd, "cwd": "sub"}),
        };
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.to_lowercase().contains("sub"), "cwd subdir should be used: {}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn timeout_kills() {
        let cmd = if cfg!(windows) {
            "ping -n 6 127.0.0.1 >nul"
        } else {
            "sleep 5"
        };
        let call = ToolCall {
            id: "c1".into(),
            name: "shell".into(),
            arguments: json!({"command": cmd, "timeout_ms": 300}),
        };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        assert_eq!(r.status, ToolStatus::Timeout);
        assert!(r.preview.contains("timed out"));
    }

    #[tokio::test]
    async fn large_output_spills() {
        let cmd = if cfg!(windows) {
            "for /L %i in (1,1,3000) do @echo line %i 0123456789"
        } else {
            "for i in $(seq 1 3000); do echo line $i 0123456789; done"
        };
        let call = ToolCall {
            id: "c1".into(),
            name: "shell".into(),
            arguments: json!({"command": cmd}),
        };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        assert_eq!(r.status, ToolStatus::Ok);
        assert!(r.truncated);
        assert!(r.stdout_handle.is_some());
        assert!(r.preview.contains("read_handle"));
    }

    #[tokio::test]
    async fn env_is_restricted_to_allowlist() {
        let key = "TESSERA_SHELL_ENV_TEST_SECRET";
        let value = "TopSecretEnvValue-4242";
        std::env::set_var(key, value);
        let cmd = if cfg!(windows) { "echo [%TESSERA_SHELL_ENV_TEST_SECRET%]" } else { "echo [$TESSERA_SHELL_ENV_TEST_SECRET]" };
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd}) };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        std::env::remove_var(key);
        assert_eq!(r.status, ToolStatus::Ok, "{:?}", r.preview);
        assert!(!r.preview.contains(value), "secret env var leaked into shell: {}", r.preview);
        // PATH still works, so ordinary commands keep functioning.
        let call = ToolCall { id: "c2".into(), name: "shell".into(), arguments: json!({"command": "echo still-works"}) };
        let r2 = ShellTool::default().execute(&call, &ctx()).await;
        assert!(r2.preview.contains("still-works"), "{}", r2.preview);
    }

    #[tokio::test]
    async fn secret_output_is_redacted_in_preview() {
        let call = ToolCall {
            id: "c1".into(),
            name: "shell".into(),
            arguments: json!({"command": "echo token=sk-abcdef0123456789ABCDEF"}),
        };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        assert!(!r.preview.contains("sk-abcdef0123456789ABCDEF"), "{}", r.preview);
        assert!(r.preview.contains("[REDACTED]"), "{}", r.preview);
    }

    fn bg_dir(name: &str) -> ToolCtx {
        let dir = std::env::temp_dir().join(format!("tessera_shell_bg_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ToolCtx::new(&dir, dir.join("artifacts"))
    }

    async fn bg(ctx: &ToolCtx, id: &str, cmd: &str, extra: serde_json::Value) -> String {
        let mut args = json!({"command": cmd, "background": true});
        if let (Some(a), Some(e)) = (args.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                a.insert(k.clone(), v.clone());
            }
        }
        let call = ToolCall { id: id.into(), name: "shell".into(), arguments: args };
        let r = ShellTool::default().execute(&call, ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "background spawn failed: {}", r.preview);
        r.preview
            .split("started: ")
            .nth(1)
            .and_then(|s| s.split(' ').next())
            .expect("job id in preview")
            .to_string()
    }

    async fn job(ctx: &ToolCtx, id: &str, args: serde_json::Value) -> ToolResult {
        let call = ToolCall { id: id.into(), name: "job".into(), arguments: args };
        crate::jobs::JobTool.execute(&call, ctx).await
    }

    #[tokio::test]
    async fn background_job_output_wait_list_and_redaction() {
        let ctx = bg_dir("basic");
        let jid = bg(&ctx, "s1", "echo bg-done & echo token=sk-abcdef0123456789ABCDEF", json!({})).await;
        assert!(jid.starts_with("job_"), "{jid}");
        let r = job(&ctx, "j1", json!({"action": "wait", "id": jid, "timeout_ms": 8000})).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("status=exited"), "{}", r.preview);
        assert!(r.preview.contains("bg-done"), "{}", r.preview);
        assert!(!r.preview.contains("sk-abcdef0123456789ABCDEF"), "job output must be redacted: {}", r.preview);
        assert!(r.preview.contains("[REDACTED]"), "{}", r.preview);

        let list = job(&ctx, "j2", json!({"action": "list"})).await;
        assert!(list.preview.contains(&jid), "{}", list.preview);
        assert!(list.preview.contains("exited"), "{}", list.preview);
        assert!(list.preview.contains("echo bg-done"), "{}", list.preview);

        let out = job(&ctx, "j3", json!({"action": "output", "id": jid})).await;
        assert!(out.preview.contains("bg-done"), "{}", out.preview);

        let err = job(&ctx, "j4", json!({"action": "output", "id": "job_999"})).await;
        assert_eq!(err.status, ToolStatus::Error);
        assert!(err.preview.contains("unknown job id"), "{}", err.preview);

        // Non-zero exit surfaces as an error result carrying the exit code.
        let jid2 = bg(&ctx, "s2", "exit 3", json!({})).await;
        let r2 = job(&ctx, "j5", json!({"action": "wait", "id": jid2, "timeout_ms": 8000})).await;
        assert_eq!(r2.status, ToolStatus::Error, "{}", r2.preview);
        assert_eq!(r2.exit_code, Some(3), "{}", r2.preview);
        assert!(r2.preview.contains("status=exited"), "{}", r2.preview);
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[tokio::test]
    async fn background_job_streams_output_kills_and_times_out() {
        let ctx = bg_dir("stream");
        let long_cmd = if cfg!(windows) {
            "echo line1 & ping -n 30 127.0.0.1 >nul"
        } else {
            "echo line1; sleep 30"
        };
        let jid = bg(&ctx, "s1", long_cmd, json!({})).await;
        let mut seen = false;
        for _ in 0..40 {
            let out = job(&ctx, "o", json!({"action": "output", "id": jid})).await;
            assert_eq!(out.status, ToolStatus::Ok, "running job output: {}", out.preview);
            if out.preview.contains("line1") {
                assert!(out.preview.contains("status=running"), "{}", out.preview);
                seen = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(seen, "streamed output should be readable while the job is still running");
        let k = job(&ctx, "k", json!({"action": "kill", "id": jid})).await;
        assert!(k.preview.contains("status=killed"), "{}", k.preview);
        assert!(k.preview.contains("line1"), "output captured before kill is still returned: {}", k.preview);

        // Background timeout: the supervisor kills the tree and marks it timed_out.
        let slow_cmd = if cfg!(windows) { "ping -n 20 127.0.0.1 >nul" } else { "sleep 20" };
        let jid2 = bg(&ctx, "s2", slow_cmd, json!({"timeout_ms": 300})).await;
        let r = job(&ctx, "w2", json!({"action": "wait", "id": jid2, "timeout_ms": 8000})).await;
        assert_eq!(r.status, ToolStatus::Error, "{}", r.preview);
        assert!(r.preview.contains("status=timed_out"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn shell_command_with_quotes_is_passed_verbatim() {
        let ctx = bg_dir("quotes");
        let call = ToolCall {
            id: "c1".into(),
            name: "shell".into(),
            arguments: json!({"command": "echo \"hi there\" & echo done"}),
        };
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("\"hi there\""), "quotes must survive cmd /C: {}", r.preview);
        assert!(!r.preview.contains("\\\""), "no backslash-escaped quotes: {}", r.preview);
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn bwrap_confines_writes_outside_workspace_on_linux() {
        if crate::sandbox::find_bwrap().is_none() {
            eprintln!("skipping: bwrap not installed");
            return;
        }
        let ctx = bg_dir("bwrap_confine");
        let inside = ShellTool::default()
            .execute(
                &ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": "echo ok > inside.txt"}) },
                &ctx,
            )
            .await;
        assert_eq!(inside.status, ToolStatus::Ok, "{}", inside.preview);
        assert!(ctx.cwd.join("inside.txt").is_file());

        // $HOME lives on the read-only root bind; writing there must fail.
        let escape = ShellTool::default()
            .execute(
                &ToolCall {
                    id: "c2".into(),
                    name: "shell".into(),
                    arguments: json!({"command": "echo escaped > \"$HOME/tessera_bwrap_escape_probe.txt\""}),
                },
                &ctx,
            )
            .await;
        assert_eq!(escape.status, ToolStatus::Error, "write outside the workspace must fail under bwrap: {}", escape.preview);
        let home = std::env::var("HOME").unwrap_or_default();
        assert!(!home.is_empty());
        assert!(!std::path::Path::new(&home).join("tessera_bwrap_escape_probe.txt").exists());
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn landlock_confines_writes_outside_workspace_on_linux() {
        if !crate::sandbox::landlock_supported() {
            eprintln!("skipping: Landlock not supported by this kernel");
            return;
        }
        let ctx = bg_dir("landlock_confine");
        // Read /etc/hostname (must work), write inside the workspace (must
        // work), then try to write $HOME (must fail under Landlock).
        let mut cmd = build_shell_command_with(
            "cat /etc/hostname > host.txt && echo ok > inside.txt && echo devnull > /dev/null && echo escaped > \"$HOME/tessera_landlock_escape_probe.txt\"",
            ctx.cwd.as_path(),
            ctx.cwd.as_path(),
            crate::sandbox::SandboxMode::Landlock,
        );
        let out = cmd
            .current_dir(ctx.cwd.as_path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .await
            .expect("spawn landlock-confined shell");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            ctx.cwd.join("inside.txt").is_file(),
            "workspace write must succeed under Landlock: status={:?} stderr={stderr}",
            out.status
        );
        assert!(
            ctx.cwd.join("host.txt").is_file() && !std::fs::read_to_string(ctx.cwd.join("host.txt")).unwrap_or_default().is_empty(),
            "read-only files outside the workspace must stay readable: stderr={stderr}"
        );
        assert!(
            !out.status.success(),
            "write outside the workspace ($HOME) must fail under Landlock; stderr={stderr}"
        );
        let home = std::env::var("HOME").unwrap_or_default();
        assert!(!home.is_empty(), "HOME must be set for this test");
        assert!(
            !std::path::Path::new(&home).join("tessera_landlock_escape_probe.txt").exists(),
            "escaped file was created in $HOME despite Landlock"
        );
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn timeout_kills_the_whole_process_tree_via_job_object() {
        let dir = std::env::temp_dir().join(format!("tessera_shell_job_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        // The inner command waits ~3 s and then writes `marker.txt`; the outer
        // command keeps running. With a 500 ms timeout the Job Object must kill
        // the grandchild before it can write the marker.
        let cmd = "start /b cmd /C \"ping -n 4 127.0.0.1 >nul & echo leaked > marker.txt\" & ping -n 9 127.0.0.1 >nul";
        let call = ToolCall {
            id: "c1".into(),
            name: "shell".into(),
            arguments: json!({"command": cmd, "timeout_ms": 500}),
        };
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Timeout, "{}", r.preview);
        tokio::time::sleep(Duration::from_millis(3600)).await;
        assert!(
            !dir.join("marker.txt").exists(),
            "grandchild process survived the timeout (process tree was not killed)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
