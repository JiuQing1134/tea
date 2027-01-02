use crate::artifact::ArtifactStore;
use crate::output::{Printed, MAX_CAPTURE_PER_STREAM};
use crate::shell::apply_restricted_env;
use crate::tool::*;
use crate::truncate::truncate_middle;
use async_trait::async_trait;
use serde_json::json;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};
use tokio_util::sync::CancellationToken;

const MAX_PREVIEW_CHARS: usize = 12_000;
/// What all failed commands together may show of their output.
const FAILED_PREVIEW_CHARS: usize = 8_000;
/// What a command that passed may show of its output.
const PASSED_PREVIEW_CHARS: usize = 2_500;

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

/// Whether a `verify` call runs at least the project's own checks. The model
/// may pass `commands` of its choice instead.
pub fn runs_project_checks(args: &serde_json::Value, ctx: &ToolCtx) -> bool {
    let words = |command: &str| command.split_whitespace().collect::<Vec<_>>().join(" ");
    let chosen: Vec<String> = args["commands"].as_array().into_iter().flatten().filter_map(|command| command.as_str()).map(words).collect();
    if chosen.is_empty() {
        return true;
    }
    let mut own = ctx.verify_commands.clone();
    if own.is_empty() {
        own = tea_runner::detect_verify_plan(&ctx.cwd).commands.iter().map(|command| command.display()).collect();
    }
    !own.is_empty() && own.iter().all(|command| chosen.contains(&words(command)))
}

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
            format!("cmd.exe {}", tea_runner::launch::cmd_line(&spec.args.join(" ")))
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
        c.raw_arg(tea_runner::launch::cmd_line(&spec.args.join(" ")));
        c
    } else {
        let mut c = tokio::process::Command::new(tea_runner::launch::program(&spec.program));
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

/// Runs in the same sandbox as the commands of the `shell` tool.
#[cfg(unix)]
fn build_verify_command(spec: &CmdSpec, workspace: &std::path::Path, mode: crate::sandbox::SandboxMode) -> tokio::process::Command {
    let (program, args) = verify_program_args(spec);
    crate::sandbox::command(&program, &args, workspace, workspace, mode)
}

/// A command that has run, or that could not be started.
#[derive(Debug, Default)]
struct Ran {
    exit_code: Option<i32>,
    /// Why it did not run to its end.
    note: Option<String>,
    output: Printed,
    duration_ms: u64,
    timed_out: bool,
    cancelled: bool,
}

async fn run_one(spec: &CmdSpec, cwd: &std::path::Path, workspace: &std::path::Path, timeout_ms: u64, cancel: &CancellationToken) -> Ran {
    let mode = crate::sandbox::sandbox_mode_from_env();
    if !crate::sandbox::mode_supported(mode) {
        let note = format!("requested sandbox mode {mode:?} (TEA_SANDBOX) is not available on this host; refusing to run verify unsandboxed");
        return Ran { note: Some(note), ..Default::default() };
    }
    let mut cmd = build_verify_command(spec, workspace, mode);
    cmd.current_dir(cwd).stdin(std::process::Stdio::null());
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
    let (child, sandbox) = match crate::child::spawn(&mut cmd) {
        Ok(started) => started,
        Err(e) => return Ran { note: Some(format!("spawn failed: {e}")), ..Default::default() },
    };
    let done = crate::child::wait(child, sandbox, timeout_ms, MAX_CAPTURE_PER_STREAM, cancel).await;
    Ran {
        exit_code: done.exit_code,
        note: done.timed_out.then(|| format!("timed out after {timeout_ms} ms (process tree killed)")),
        output: done.printed(),
        duration_ms: done.duration_ms,
        timed_out: done.timed_out,
        cancelled: done.cancelled,
    }
}

/// How many characters each command may show of its output, if it passed and
/// if it failed. What failed matters most; a command that passed has little to
/// say, and nothing if there are too many of them.
fn preview_shares(passed: usize, failed: usize) -> (usize, usize) {
    let for_passed = if failed > 0 { PASSED_PREVIEW_CHARS } else { MAX_PREVIEW_CHARS - PASSED_PREVIEW_CHARS };
    let share = (for_passed / passed.max(1)).min(PASSED_PREVIEW_CHARS);
    (if share < 200 { 0 } else { share }, FAILED_PREVIEW_CHARS / failed.max(1))
}

#[async_trait]
impl Tool for VerifyTool {
    fn handles_step_timeout_for(&self, call: &ToolCall) -> bool {
        call.arguments["timeout_secs"].as_u64().is_some()
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "verify".into(),
            description: "Run the project's verification suite (build/test/lint). Auto-detects Rust (cargo check + cargo test), Python (pytest or unittest), C/C++ (cmake/make + ctest). After editing files, run this before claiming completion. Optionally pass `commands` (shell strings) to run other checks instead; they only count as verification if the project has no checks of its own, or if they include all of them.".into(),
            schema: schema_object(
                json!({
                    "commands": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "optional explicit shell commands; when present, auto-detection is skipped"
                    },
                    "timeout_secs": {"type": "integer", "description": "per-command timeout in seconds (overrides the step timeout, timeout_ms and TEA_VERIFY_TIMEOUT_SECS; default 120, 300 for cargo check/test; max 3600)"},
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
        let mut done: Vec<(bool, String, Ran)> = Vec::new();
        let mut first_fail_code: Option<i32> = None;
        let mut any_timeout = false;

        for (i, spec) in specs.iter().enumerate() {
            let timeout_ms = resolve_timeout_ms(&call.arguments, spec, env_timeout);
            let ran = run_one(spec, &ctx.cwd, &ctx.cwd, timeout_ms, &ctx.cancel).await;
            if ran.cancelled {
                let mut r = ToolResult::error(&call.id, format!("verify cancelled while running `{}`; process tree terminated", display(spec)));
                r.duration_ms = ran.duration_ms;
                return r;
            }
            // Python versions before 3.12 report exit 0 for empty discovery.
            // Apply this only to our own plan, never to arbitrary shell output.
            let collected_nothing = |text: &str| text.lines().any(|line| line.trim_start().starts_with("Ran 0 tests in "));
            let empty_suite = !spec.shell && spec.name == "unittest" && (collected_nothing(&ran.output.stdout) || collected_nothing(&ran.output.stderr));
            let ok = ran.exit_code == Some(0) && !ran.timed_out && !empty_suite;
            if !ok && first_fail_code.is_none() {
                first_fail_code = ran.exit_code.filter(|code| *code != 0).or(Some(-1));
            }
            any_timeout |= ran.timed_out;
            let status = if ok {
                "PASS".to_string()
            } else if empty_suite {
                "NO TESTS COLLECTED (check discovery or configure verify.commands)".to_string()
            } else if ran.timed_out {
                "TIMEOUT".to_string()
            } else {
                format!("FAIL(exit={})", ran.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "none".into()))
            };
            let line = format!("[{}/{}] {} `{}` -> {} ({} ms)", i + 1, total, spec.name, display(spec), status, ran.duration_ms);
            done.push((ok, line, ran));
        }

        let passed = done.iter().filter(|(ok, ..)| *ok).count();
        let (passed_chars, failed_chars) = preview_shares(passed, total - passed);
        let mut lines: Vec<String> = Vec::new();
        let mut full_log = String::new();
        let mut cut = false;
        for (ok, line, ran) in &done {
            let note = ran.note.as_ref().map(|note| format!("{note}\n")).unwrap_or_default();
            full_log.push_str(&format!("===== {line} =====\n{note}{}\n", ran.output.full()));
            lines.push(line.clone());
            let chars = if *ok { passed_chars } else { failed_chars };
            let (text, shortened) = if chars > 0 { ran.output.preview(chars) } else { (String::new(), !ran.output.is_blank()) };
            cut |= shortened || ran.output.shortened_from.is_some();
            let text = format!("{note}{text}");
            if !text.trim().is_empty() {
                lines.push(text.trim_end().to_string());
            }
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

        // The shares leave room for the lines around the output; this is for
        // command lines that are very long.
        let shortened = truncate_middle(&preview, MAX_PREVIEW_CHARS);
        let (mut preview, cut) = (shortened.text, cut || shortened.truncated);
        let mut stored: Option<String> = None;
        if cut {
            let store = ArtifactStore::new(&ctx.artifact_dir);
            if let Ok(handle) = store.save(&full_log) {
                let note: String = done.iter().map(|(_, _, ran)| ran.output.shortened_note()).find(|note| !note.is_empty()).unwrap_or_default();
                preview.push_str(&format!("\n[full verify log saved: handle={handle}; use read_handle to inspect.{note}]"));
                stored = Some(handle);
            }
        }
        let mut result = if all_ok {
            ToolResult::ok(&call.id, preview)
        } else {
            let mut r = ToolResult::error(&call.id, preview);
            r.exit_code = first_fail_code;
            if any_timeout {
                r.status = tea_protocol::ToolStatus::Timeout;
            }
            r
        };
        result.truncated = cut;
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
    use std::time::Instant;

    #[test]
    fn what_all_commands_show_fits_into_the_result() {
        for passed in 0..80 {
            for failed in 0..80 {
                let (for_passed, for_failed) = preview_shares(passed, failed);
                assert!(passed * for_passed + failed * for_failed < MAX_PREVIEW_CHARS - 1_000, "{passed} passed, {failed} failed");
            }
        }
        assert_eq!(preview_shares(1, 1), (2_500, 8_000));
        assert_eq!(preview_shares(3, 0).0, 2_500);
    }

    #[test]
    fn chosen_commands_replace_the_project_checks_only_when_they_include_them() {
        let (mut ctx, dir) = ctx("own_checks");
        assert!(runs_project_checks(&json!({}), &ctx));
        assert!(runs_project_checks(&json!({"commands": []}), &ctx));
        // Nothing is known about this project, so nothing can be included.
        assert!(!runs_project_checks(&json!({"commands": ["make test"]}), &ctx));

        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let (check, test) = ("cargo check --workspace --all-targets", "cargo  test --workspace");
        assert!(runs_project_checks(&json!({"commands": [test, "cargo clippy", check]}), &ctx));
        assert!(!runs_project_checks(&json!({"commands": [test]}), &ctx));

        ctx.verify_commands = vec!["make check".into()];
        assert!(runs_project_checks(&json!({"commands": ["make check"]}), &ctx));
        assert!(!runs_project_checks(&json!({"commands": ["true"]}), &ctx));
        let _ = std::fs::remove_dir_all(dir);
    }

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

    #[cfg(unix)]
    #[tokio::test]
    async fn empty_unittest_suite_does_not_count_as_verification() {
        let (ctx, dir) = ctx("zero_tests");
        let python = dir.join(".venv/bin/python");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(dir.join("pyproject.toml"), "").unwrap();
        crate::write_script(&python, "#!/bin/sh\necho 'Ran 0 tests in 0.000s' >&2\n");
        let call = ToolCall { id: "empty".into(), name: "verify".into(), arguments: json!({}) };
        let result = VerifyTool.execute(&call, &ctx).await;
        assert_eq!(result.status, tea_protocol::ToolStatus::Error);
        assert!(result.preview.contains("NO TESTS COLLECTED"), "{}", result.preview);
        std::fs::remove_dir_all(dir).unwrap();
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
