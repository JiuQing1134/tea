use crate::artifact::ArtifactStore;
use crate::sandbox::ProcessSandbox;
use crate::shell::{apply_restricted_env, wait_for_foreground};
use crate::tool::*;
use crate::truncate::{collapse_carriage_returns, truncate_middle};
use async_trait::async_trait;
use serde_json::json;
use std::time::Instant;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};
use tokio_util::sync::CancellationToken;

const MAX_PREVIEW_CHARS: usize = 12_000;
const PER_COMMAND_PREVIEW_CHARS: usize = 2_500;

/// Default per-command timeout (ms) for non-cargo verify commands.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// Default per-command timeout (ms) for the auto-detected Rust plan
/// (`cargo check --workspace --all-targets` / `cargo test --workspace`):
/// compiling a workspace's tests from cold can exceed 120s.
const RUST_PLAN_TIMEOUT_MS: u64 = 300_000;
/// Maximum timeout accepted via `timeout_ms` (kept for schema compatibility).
const MAX_TIMEOUT_MS: u64 = 600_000;
/// Maximum timeout accepted via `timeout_secs` or the env override.
const MAX_TIMEOUT_SECS: u64 = 3_600;
/// Environment override: per-command timeout in whole seconds
/// (`TEA_VERIFY_TIMEOUT_SECS=600`). Explicit tool arguments win over it.
pub const ENV_VERIFY_TIMEOUT_SECS: &str = "TEA_VERIFY_TIMEOUT_SECS";

/// Parse a `TEA_VERIFY_TIMEOUT_SECS` value (or `timeout_secs` argument):
/// whole seconds clamped to `1..=MAX_TIMEOUT_SECS`, returned as milliseconds.
/// Empty / non-numeric / zero values return `None` so the default applies.
fn parse_timeout_secs(raw: &str) -> Option<u64> {
    let secs: u64 = raw.trim().parse().ok()?;
    if secs == 0 {
        return None;
    }
    Some(secs.min(MAX_TIMEOUT_SECS) * 1000)
}

/// Read the `TEA_VERIFY_TIMEOUT_SECS` override, if set and valid.
fn env_timeout_override() -> Option<u64> {
    std::env::var(ENV_VERIFY_TIMEOUT_SECS).ok().and_then(|v| parse_timeout_secs(&v))
}

/// Per-command default timeout (ms) before explicit/env overrides: cargo
/// commands (Rust auto plan) get 300s, everything else 120s.
fn default_timeout_ms(spec: &CmdSpec) -> u64 {
    let prog = spec.program.replace('\\', "/");
    let base = prog.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    if base == "cargo" || base == "cargo.exe" {
        RUST_PLAN_TIMEOUT_MS
    } else {
        DEFAULT_TIMEOUT_MS
    }
}

/// Resolve the timeout (ms) for one command. Precedence:
/// 1. explicit `timeout_secs` tool argument (1..=3600s),
/// 2. explicit `timeout_ms` tool argument (1..=600000ms, legacy),
/// 3. `TEA_VERIFY_TIMEOUT_SECS` environment override,
/// 4. per-command default (300s cargo / 120s other).
fn resolve_timeout_ms(args: &serde_json::Value, spec: &CmdSpec, env_override_ms: Option<u64>) -> u64 {
    if let Some(ms) = args.get("timeout_secs").and_then(|v| v.as_u64()) {
        return ms.clamp(1, MAX_TIMEOUT_SECS) * 1000;
    }
    if let Some(ms) = args.get("timeout_ms").and_then(|v| v.as_u64()) {
        return ms.clamp(1, MAX_TIMEOUT_MS);
    }
    if let Some(ms) = env_override_ms {
        return ms;
    }
    default_timeout_ms(spec)
}

/// `verify`: runs the project's build/test suite (auto-detected or explicit
/// shell commands) and returns a compact structured summary. A successful
/// `verify` is what the completion gate looks for after file edits.
pub struct VerifyTool;

struct CmdSpec {
    name: String,
    program: String,
    args: Vec<String>,
    shell: bool,
}

fn display(spec: &CmdSpec) -> String {
    if spec.shell {
        spec.args.join(" ")
    } else if spec.args.is_empty() {
        spec.program.clone()
    } else {
        format!("{} {}", spec.program, spec.args.join(" "))
    }
}

#[cfg(windows)]
fn windows_quote(s: &str) -> String {
    if !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c == '"') {
        return s.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in s.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                out.push(c);
                backslashes = 0;
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(windows)]
fn build_verify_command(spec: &CmdSpec, workspace: &std::path::Path, mode: crate::sandbox::SandboxMode) -> tokio::process::Command {
    use crate::sandbox::{lowbox_helper_args, lowbox_helper_exe, SandboxMode};
    if matches!(mode, SandboxMode::Lowbox) {
        let raw = if spec.shell {
            format!("cmd.exe /C {}", spec.args.join(" "))
        } else {
            let mut raw = windows_quote(&spec.program);
            for a in &spec.args {
                raw.push(' ');
                raw.push_str(&windows_quote(a));
            }
            raw
        };
        let mut c = tokio::process::Command::new(lowbox_helper_exe());
        c.args(lowbox_helper_args(workspace, &raw));
        return c;
    }
    if spec.shell {
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/C").arg(spec.args.join(" "));
        c
    } else {
        let mut c = tokio::process::Command::new(&spec.program);
        c.args(&spec.args);
        c
    }
}

#[cfg(not(windows))]
fn verify_program_args(spec: &CmdSpec) -> (String, Vec<String>) {
    if spec.shell {
        ("sh".to_string(), vec!["-c".to_string(), spec.args.join(" ")])
    } else {
        (spec.program.clone(), spec.args.clone())
    }
}

#[cfg(target_os = "linux")]
fn build_verify_command(spec: &CmdSpec, workspace: &std::path::Path, mode: crate::sandbox::SandboxMode) -> tokio::process::Command {
    use crate::sandbox::{bwrap_launch_argv, find_bwrap, landlock_restrict_fs, landlock_supported, LaunchPlan, SandboxMode};
    let (program, args) = verify_program_args(spec);
    if matches!(mode, SandboxMode::Auto | SandboxMode::Bwrap) && find_bwrap().is_some() {
        if let LaunchPlan::Wrapped { program, args } = bwrap_launch_argv(&program, &args, workspace) {
            let mut c = tokio::process::Command::new(program);
            c.args(args);
            return c;
        }
    }
    let mut c = tokio::process::Command::new(&program);
    c.args(&args);
    if matches!(mode, SandboxMode::Auto | SandboxMode::Landlock) && landlock_supported() {
        #[cfg(unix)]
        c.process_group(0);
        let ws = workspace.to_path_buf();
        // SAFETY: this closure runs in the forked child before exec and applies
        // the same irreversible Landlock ruleset used by the shell tool.
        unsafe {
            c.pre_exec(move || landlock_restrict_fs(&ws));
        }
    }
    #[cfg(unix)]
    c.process_group(0);
    c
}

#[cfg(target_os = "macos")]
fn build_verify_command(spec: &CmdSpec, workspace: &std::path::Path, mode: crate::sandbox::SandboxMode) -> tokio::process::Command {
    use crate::sandbox::{seatbelt_launch, LaunchPlan, SandboxMode};
    let (program, args) = verify_program_args(spec);
    let mut c = if matches!(mode, SandboxMode::Auto | SandboxMode::Seatbelt) && std::path::Path::new("/usr/bin/sandbox-exec").exists() {
        match seatbelt_launch(&program, &args, workspace) {
            LaunchPlan::Wrapped { program, args } => {
                let mut c = tokio::process::Command::new(program);
                c.args(args);
                c
            }
            LaunchPlan::Direct => {
                let mut c = tokio::process::Command::new(&program);
                c.args(&args);
                c
            }
        }
    } else {
        let mut c = tokio::process::Command::new(&program);
        c.args(&args);
        c
    };
    #[cfg(unix)]
    c.process_group(0);
    c
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn build_verify_command(spec: &CmdSpec, _workspace: &std::path::Path, _mode: crate::sandbox::SandboxMode) -> tokio::process::Command {
    let (program, args) = verify_program_args(spec);
    let mut c = tokio::process::Command::new(&program);
    c.args(&args);
    c
}

async fn run_one(
    spec: &CmdSpec,
    cwd: &std::path::Path,
    workspace: &std::path::Path,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> (Option<i32>, String, u64, bool, bool) {
    let started = Instant::now();
    let mode = crate::sandbox::sandbox_mode_from_env();
    if !crate::sandbox::mode_supported(mode) {
        return (
            None,
            format!("requested sandbox mode {mode:?} (TEA_SANDBOX) is not available on this host; refusing to run verify unsandboxed"),
            started.elapsed().as_millis() as u64,
            false,
            false,
        );
    }
    let mut cmd = build_verify_command(spec, workspace, mode);
    cmd.current_dir(cwd).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    // Same secret-scrubbing environment allowlist as the shell tool: verify
    // commands (and build scripts/tests they launch) must not see provider keys.
    apply_restricted_env(&mut cmd);
    #[cfg(windows)]
    if mode == crate::sandbox::SandboxMode::Lowbox {
        let tmp = crate::sandbox::lowbox_tmp_dir(workspace);
        cmd.env("TEMP", &tmp).env("TMP", &tmp);
    }
    #[cfg(not(windows))]
    let _ = (mode, workspace);
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (None, format!("spawn failed: {e}"), started.elapsed().as_millis() as u64, false, false),
    };
    let sandbox = ProcessSandbox::attach(&child);
    let cap = match wait_for_foreground(child, sandbox, timeout_ms, cancel).await {
        Ok(c) => c,
        Err(e) => return (None, format!("wait failed: {e}"), started.elapsed().as_millis() as u64, false, false),
    };
    if cap.cancelled {
        return (None, "verify cancelled; process tree terminated".to_string(), cap.duration_ms, false, true);
    }
    if cap.timed_out {
        return (None, format!("timed out after {timeout_ms} ms (process tree killed)"), cap.duration_ms, true, false);
    }
    // Same console-code-page aware decoding as the shell tool (GBK/OEM
    // output from `cmd /C` built-ins and native test runners on Windows).
    let stdout = collapse_carriage_returns(&crate::shell::decode_console_output(&cap.stdout));
    let stderr = collapse_carriage_returns(&crate::shell::decode_console_output(&cap.stderr));
    let mut combined = stdout;
    if !stderr.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("[stderr]\n");
        combined.push_str(&stderr);
    }
    if cap.truncated {
        combined.push_str(&format!("\n[verify capture limit reached: {} stdout / {} stderr bytes were drained]\n", cap.stdout_bytes, cap.stderr_bytes));
    }
    (cap.exit_code, combined, cap.duration_ms, false, false)
}

#[async_trait]
impl Tool for VerifyTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "verify".into(),
            description: "Run the project's verification suite (build/test/lint). Auto-detects Rust (cargo check + cargo test), Python (pytest or unittest), C/C++ (cmake/make + ctest). Optionally pass `commands` (shell strings) to run explicit checks instead. After editing files, run this before claiming completion.".into(),
            schema: schema_object(
                json!({
                    "commands": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "optional explicit shell commands; when present, auto-detection is skipped"
                    },
                    "timeout_secs": {"type": "integer", "description": "per-command timeout in seconds (overrides timeout_ms and TEA_VERIFY_TIMEOUT_SECS; default 120, 300 for cargo check/test; max 3600)"},
                    "timeout_ms": {"type": "integer", "description": "per-command timeout in ms (default 120000, 300000 for cargo check/test; max 600000)"}
                }),
                &[],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let env_timeout = env_timeout_override();
        let mut specs: Vec<CmdSpec> = Vec::new();
        let mut header_note: Option<String> = None;
        if let Some(arr) = call.arguments.get("commands") {
            let Some(list) = arr.as_array() else {
                return ToolResult::error(&call.id, "`commands` must be an array of strings");
            };
            for (i, v) in list.iter().enumerate() {
                let Some(s) = v.as_str() else {
                    return ToolResult::error(&call.id, format!("commands[{i}] must be a string"));
                };
                if s.trim().is_empty() {
                    return ToolResult::error(&call.id, format!("commands[{i}] must not be empty"));
                }
                specs.push(CmdSpec { name: format!("cmd{}", i + 1), program: String::new(), args: vec![s.to_string()], shell: true });
            }
        }
        if specs.is_empty() && !ctx.verify_commands.is_empty() {
            for (i, s) in ctx.verify_commands.iter().enumerate() {
                specs.push(CmdSpec { name: format!("cfg{}", i + 1), program: String::new(), args: vec![s.clone()], shell: true });
            }
            header_note = Some("source=config verify.commands".to_string());
        }
        if specs.is_empty() {
            let plan = tea_runner::detect_verify_plan(&ctx.cwd);
            if plan.commands.is_empty() {
                let notes = if plan.notes.is_empty() { String::new() } else { format!(" ({})", plan.notes.join("; ")) };
                return ToolResult::error(
                    &call.id,
                    format!(
                        "no verify plan: no supported project detected{notes}. Pass `commands` explicitly or configure a project file (Cargo.toml / pyproject.toml / CMakeLists.txt / Makefile)."
                    ),
                );
            }
            header_note = Some(format!("language={} notes={}", plan.language, if plan.notes.is_empty() { "-".to_string() } else { plan.notes.join(" | ") }));
            for c in plan.commands {
                specs.push(CmdSpec { name: c.name, program: c.program, args: c.args, shell: false });
            }
        }

        let total = specs.len();
        let mut lines: Vec<String> = Vec::new();
        let mut full_log = String::new();
        let mut passed = 0usize;
        let mut first_fail_code: Option<i32> = None;
        let mut any_timeout = false;

        for (i, spec) in specs.iter().enumerate() {
            let timeout_ms = resolve_timeout_ms(&call.arguments, spec, env_timeout);
            let (code, output, ms, timed_out, cancelled) = run_one(spec, &ctx.cwd, &ctx.cwd, timeout_ms, &ctx.cancel).await;
            if cancelled {
                let mut r = ToolResult::error(&call.id, format!("verify cancelled while running `{}`; process tree terminated", display(spec)));
                r.duration_ms = ms;
                return r;
            }
            let ok = code == Some(0) && !timed_out;
            if ok {
                passed += 1;
            } else if first_fail_code.is_none() {
                first_fail_code = code.or(Some(-1));
            }
            any_timeout |= timed_out;
            let status = if ok {
                "PASS".to_string()
            } else if timed_out {
                "TIMEOUT".to_string()
            } else {
                format!("FAIL(exit={})", code.map(|c| c.to_string()).unwrap_or_else(|| "none".into()))
            };
            let cmdline = display(spec);
            lines.push(format!("[{}/{}] {} `{}` -> {} ({} ms)", i + 1, total, spec.name, cmdline, status, ms));
            let snippet = truncate_middle(&output, PER_COMMAND_PREVIEW_CHARS);
            if !snippet.text.trim().is_empty() {
                lines.push(snippet.text.trim_end().to_string());
            }
            full_log.push_str(&format!("===== [{}/{}] {}: {} ({}, {} ms) =====\n{}\n", i + 1, total, spec.name, cmdline, status, ms, output));
        }

        let all_ok = passed == total;
        let mut preview = String::new();
        preview.push_str(&format!(
            "verify {}: {}/{} passed{}",
            if all_ok { "PASSED" } else { "FAILED" },
            passed,
            total,
            header_note.map(|n| format!(" ({n})")).unwrap_or_default()
        ));
        preview.push_str("\n---\n");
        preview.push_str(&lines.join("\n"));

        let mut stored: Option<String> = None;
        if full_log.len() > MAX_PREVIEW_CHARS {
            let store = ArtifactStore::new(&ctx.artifact_dir);
            if let Ok(handle) = store.save(&full_log) {
                preview.push_str(&format!("\n[full verify log saved: handle={handle}; use read_handle to inspect]"));
                stored = Some(handle);
            }
        }
        let truncated = truncate_middle(&preview, MAX_PREVIEW_CHARS);
        let mut result = if all_ok {
            ToolResult::ok(&call.id, truncated.text)
        } else {
            let mut r = ToolResult::error(&call.id, truncated.text);
            r.exit_code = first_fail_code;
            if any_timeout {
                r.status = tea_protocol::ToolStatus::Timeout;
            }
            r
        };
        if truncated.truncated {
            result.truncated = true;
        }
        if let Some(h) = stored {
            result.artifact = Some(h.clone());
            result.stdout_handle = Some(h);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(name: &str) -> (ToolCtx, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tea_verify_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (ToolCtx::new(&dir, dir.join("artifacts")), dir)
    }

    #[tokio::test]
    async fn explicit_commands_pass_and_fail() {
        let (ctx, dir) = ctx("explicit");
        let ok = ToolCall { id: "c1".into(), name: "verify".into(), arguments: json!({"commands": ["echo verify-ok"]}) };
        let r = VerifyTool.execute(&ok, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("verify PASSED: 1/1 passed"));
        assert!(r.preview.contains("verify-ok"));

        let fail_cmd = if cfg!(windows) { "echo boom & exit /b 3" } else { "echo boom; exit 3" };
        let bad = ToolCall { id: "c2".into(), name: "verify".into(), arguments: json!({"commands": [fail_cmd]}) };
        let r = VerifyTool.execute(&bad, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert_eq!(r.exit_code, Some(3));
        assert!(r.preview.contains("verify FAILED: 0/1 passed"));
        assert!(r.preview.contains("boom"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn no_project_is_explicit_error() {
        let (ctx, dir) = ctx("noproj");
        let call = ToolCall { id: "c1".into(), name: "verify".into(), arguments: json!({}) };
        let r = VerifyTool.execute(&call, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.contains("no verify plan"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn spec(program: &str) -> CmdSpec {
        CmdSpec { name: "cmd".into(), program: program.into(), args: vec![], shell: false }
    }

    #[test]
    fn parses_timeout_seconds_override() {
        assert_eq!(parse_timeout_secs("45"), Some(45_000));
        assert_eq!(parse_timeout_secs("  300 "), Some(300_000));
        assert_eq!(parse_timeout_secs("0"), None);
        assert_eq!(parse_timeout_secs("-5"), None);
        assert_eq!(parse_timeout_secs("abc"), None);
        assert_eq!(parse_timeout_secs(""), None);
        // Clamped to the 1-hour maximum.
        assert_eq!(parse_timeout_secs("999999"), Some(3_600_000));
    }

    #[test]
    fn resolve_timeout_precedence_and_cargo_default() {
        let cargo = spec("cargo");
        let cargo_exe = spec("C:\\rust\\bin\\cargo.exe");
        let python = spec("python");
        let shell = CmdSpec { name: "cmd1".into(), program: String::new(), args: vec!["echo ok".into()], shell: true };
        // Defaults: 300s for cargo (Rust plan: cargo check / cargo test), 120s otherwise.
        assert_eq!(resolve_timeout_ms(&json!({}), &cargo, None), 300_000);
        assert_eq!(resolve_timeout_ms(&json!({}), &cargo_exe, None), 300_000);
        assert_eq!(resolve_timeout_ms(&json!({}), &python, None), 120_000);
        assert_eq!(resolve_timeout_ms(&json!({}), &shell, None), 120_000);
        // Env override (already parsed to ms) applies when no explicit arg is given.
        assert_eq!(resolve_timeout_ms(&json!({}), &cargo, Some(600_000)), 600_000);
        assert_eq!(resolve_timeout_ms(&json!({}), &python, Some(45_000)), 45_000);
        // timeout_ms argument beats the env override.
        assert_eq!(resolve_timeout_ms(&json!({"timeout_ms": 250}), &cargo, Some(600_000)), 250);
        // timeout_secs argument beats timeout_ms and the env override.
        assert_eq!(resolve_timeout_ms(&json!({"timeout_secs": 2, "timeout_ms": 250}), &cargo, Some(600_000)), 2_000);
        // Clamps: timeout_secs >= 1s, timeout_ms <= 600000.
        assert_eq!(resolve_timeout_ms(&json!({"timeout_secs": 0}), &cargo, None), 1_000);
        assert_eq!(resolve_timeout_ms(&json!({"timeout_ms": 999_999_999}), &cargo, None), 600_000);
    }

    #[test]
    fn schema_advertises_timeout_overrides() {
        let s = VerifyTool.spec();
        let props = s.schema["properties"].as_object().expect("schema properties");
        assert!(props.contains_key("timeout_secs"), "{:?}", s.schema);
        assert!(props.contains_key("timeout_ms"), "{:?}", s.schema);
        let desc = props["timeout_secs"]["description"].as_str().unwrap_or("");
        assert!(desc.contains("TEA_VERIFY_TIMEOUT_SECS"), "{desc}");
    }

    #[tokio::test]
    async fn timeout_is_reported_and_killed() {
        let (ctx, dir) = ctx("timeout");
        let slow = if cfg!(windows) { "ping -n 6 127.0.0.1 >nul" } else { "sleep 5" };
        let call = ToolCall { id: "c1".into(), name: "verify".into(), arguments: json!({"commands": [slow], "timeout_ms": 250}) };
        let r = VerifyTool.execute(&call, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Timeout);
        assert!(r.preview.contains("TIMEOUT"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancellation_stops_verify_command_promptly() {
        let (ctx, _dir) = ctx("cancel");
        let cancel = ctx.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            cancel.cancel();
        });
        let long = if cfg!(windows) { "ping -n 20 127.0.0.1 >nul" } else { "sleep 20" };
        let call = ToolCall { id: "cancel-verify".into(), name: "verify".into(), arguments: json!({"commands": [long], "timeout_secs": 20}) };
        let started = Instant::now();
        let r = VerifyTool.execute(&call, &ctx).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "cancel took {:?}", started.elapsed());
        assert!(r.status.is_error());
        assert!(r.preview.contains("cancelled"), "{}", r.preview);
    }
}

#[cfg(test)]
#[path = "verify_props.rs"]
mod props;
