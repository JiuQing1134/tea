use crate::artifact::ArtifactStore;
use crate::jobs::{JobHandle, JobState, JobStatus, DEFAULT_BG_TIMEOUT_MS, MAX_BG_TIMEOUT_MS};
use crate::sandbox::ProcessSandbox;
use crate::tool::*;
use crate::truncate::{collapse_carriage_returns, truncate_middle, Truncated};
use async_trait::async_trait;
use serde_json::json;
use std::borrow::Cow;
use std::time::{Duration, Instant};
use tea_protocol::{redact_secrets_cow, ToolCall, ToolResult, ToolSpec, ToolStatus};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_util::sync::CancellationToken;

const MAX_INLINE_CHARS: usize = 12_000;
/// Foreground output is drained continuously but only this many bytes per
/// stream are retained in memory. This prevents noisy builds from OOMing the
/// harness before the existing preview/artifact truncation can run.
pub(crate) const MAX_FOREGROUND_CAPTURE_PER_STREAM: usize = 2 * 1024 * 1024;

/// Environment variables passed through to shell commands (allowlist). Anything
/// else — API keys, tokens, credentials, custom secrets — is dropped so a shell
/// command cannot read provider keys from the harness environment.
///
/// Besides the basic process/locale variables this deliberately carries the
/// non-secret network plumbing needed behind corporate proxies and private
/// package indexes: proxy URLs (both cases — tools disagree on spelling and
/// Unix env vars are case-sensitive), CA-bundle paths, and index URLs.
/// Credential-bearing names (`*_API_KEY`, `*_TOKEN`, `*_AUTH_TOKEN`,
/// `*_SECRET`, `*_PASSWORD`, …) must never be added here.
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
    // Corporate proxy configuration (upper- and lowercase spellings).
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    // Custom / corporate CA bundles.
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    // Private package indexes / trusted hosts (URLs and host names only).
    "PIP_INDEX_URL",
    "PIP_EXTRA_INDEX_URL",
    "PIP_TRUSTED_HOST",
    "PIP_CERT",
    "UV_INDEX_URL",
    // Git transport and commit identity. These point at programs or plain
    // identity strings; never GIT_ASKPASS-style secrets (tokens live in
    // credential helpers, which are not passed through).
    "GIT_SSL_CAINFO",
    "GIT_PROXY_COMMAND",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// Whether `key` is on the shell environment allowlist. Windows environment
/// variable names are case-insensitive, POSIX ones are not.
fn env_is_allowed(key: &str) -> bool {
    ENV_ALLOWLIST.iter().any(|a| if cfg!(windows) { a.eq_ignore_ascii_case(key) } else { *a == key })
}

/// Keep only allowlisted variables from `vars`. Split out from
/// [`apply_restricted_env`] so the filtering rules can be unit-tested without
/// mutating the process environment.
fn filtered_env<I>(vars: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
{
    vars.into_iter().filter(|(k, _)| env_is_allowed(k)).collect()
}

pub fn apply_restricted_env(cmd: &mut tokio::process::Command) {
    cmd.env_clear();
    for (k, v) in filtered_env(std::env::vars()) {
        cmd.env(&k, &v);
    }
}

/// Decode a captured child-process output buffer into text.
///
/// Valid UTF-8 is returned unchanged. On Windows, non-UTF-8 output from
/// `cmd.exe` and native console tools is normally encoded in the active
/// console/OEM code page (e.g. GBK / CP936 on Chinese systems) because piped
/// stdout keeps that code page. We retry with the console output code page,
/// then the OEM and ANSI code pages; if the result looks mis-decoded (see
/// [`looks_misdecoded`]) or the API fails, we fall back to lossy UTF-8.
/// Non-Windows platforms always use lossy UTF-8.
pub(crate) fn decode_console_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        let mut tried: Vec<u32> = Vec::new();
        for cp in windows_console_codepages() {
            // 0 = no console attached; 65001 = UTF-8, already ruled out above.
            if cp == 0 || cp == 65001 || tried.contains(&cp) {
                continue;
            }
            tried.push(cp);
            if let Some(text) = decode_with_codepage(bytes, cp) {
                if !looks_misdecoded(&text) {
                    return text;
                }
            }
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Heuristic for a failed legacy-code-page decode: the text contains Unicode
/// replacement characters (`U+FFFD`) or Private Use Area code points. Windows
/// legacy code pages never emit `U+FFFD`; they map bytes that are undefined in
/// the code page into the PUA instead (e.g. CP936 maps a stray `0xFF` to
/// `U+F8F5`, undefined GBK pairs to `U+E000..`). Such a buffer was not really
/// encoded in that code page, so the caller should try the next candidate.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn looks_misdecoded(text: &str) -> bool {
    text.chars().any(|c| c == '\u{FFFD}' || ('\u{E000}'..='\u{F8FF}').contains(&c))
}

/// Code pages to try for non-UTF-8 Windows console output, in preference order:
/// the console output code page, the OEM code page, then the ANSI code page.
#[cfg(windows)]
pub(crate) fn windows_console_codepages() -> Vec<u32> {
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetConsoleOutputCP() -> u32;
        fn GetOEMCP() -> u32;
        fn GetACP() -> u32;
    }
    // SAFETY: argument-free queries of the calling process's code page
    // configuration; no preconditions, 0 means "not available".
    unsafe { vec![GetConsoleOutputCP(), GetOEMCP(), GetACP()] }
}

/// Decode `bytes` with an explicit Windows code page via `MultiByteToWideChar`.
/// Returns `None` when the API fails or the result is not valid UTF-16.
#[cfg(windows)]
pub(crate) fn decode_with_codepage(bytes: &[u8], codepage: u32) -> Option<String> {
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            dw_flags: u32,
            lp_multi_byte_str: *const u8,
            cb_multi_byte: i32,
            lp_wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }
    let len = i32::try_from(bytes.len()).ok()?;
    if len == 0 {
        return Some(String::new());
    }
    // Flags must be 0 for legacy (non-UTF-8) code pages: MB_ERR_INVALID_CHARS
    // is rejected with ERROR_INVALID_FLAGS there. Invalid sequences are mapped
    // to U+FFFD by the API, which the caller detects and treats as a miss.
    let flags = 0u32;
    // SAFETY: a null output buffer with cch=0 asks for the required length.
    let needed = unsafe { MultiByteToWideChar(codepage, flags, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: `wide` has room for exactly `needed` UTF-16 code units as
    // reported by the sizing call above; `bytes` is read for `len` bytes.
    let written = unsafe { MultiByteToWideChar(codepage, flags, bytes.as_ptr(), len, wide.as_mut_ptr(), needed) };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    String::from_utf16(&wide).ok()
}

/// Build the platform shell invocation. On Windows the command is appended
/// with `raw_arg` so cmd.exe receives it verbatim (no MSVC-style escaping of
/// quotes or operators); with `TEA_SANDBOX=lowbox` it is instead routed
/// through the hidden `__sandbox-exec` helper that launches cmd.exe under a
/// Low-integrity restricted token (write jail bounded to `workspace`). On Unix
/// the sandbox is chosen by `TEA_SANDBOX` (see
/// [`crate::sandbox::sandbox_mode_from_env`]):
/// - Linux: `bwrap` when installed (read-only root + rw workspace bind), else
///   Landlock filesystem confinement via `pre_exec` (read+execute everywhere,
///   write only workspace + temp dirs + `/dev` char devices).
/// - macOS: `/usr/bin/sandbox-exec` with a Seatbelt profile when available.
fn build_shell_command_with(command: &str, cwd: &std::path::Path, workspace: &std::path::Path, mode: crate::sandbox::SandboxMode) -> tokio::process::Command {
    // `workspace` is only consumed by the Windows lowbox helper; Unix sandboxes derive
    // their write jail from `cwd` (bwrap/Landlock/Seatbelt).
    #[cfg(not(windows))]
    let _ = workspace;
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
        if matches!(mode, SandboxMode::Auto | SandboxMode::Seatbelt) && std::path::Path::new("/usr/bin/sandbox-exec").exists() {
            if let LaunchPlan::Wrapped { program, args } = seatbelt_launch("sh", &["-c".to_string(), command.to_string()], cwd) {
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

#[derive(Debug)]
pub(crate) struct ForegroundCapture {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub duration_ms: u64,
}

async fn read_capped_stream<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> (Vec<u8>, u64, bool) {
    let mut kept = Vec::new();
    let mut total = 0u64;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                total = total.saturating_add(n as u64);
                if kept.len() < cap {
                    let room = cap - kept.len();
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        }
    }
    (kept, total, total > cap as u64)
}

async fn collect_reader(task: Option<tokio::task::JoinHandle<(Vec<u8>, u64, bool)>>) -> (Vec<u8>, u64, bool) {
    let Some(mut task) = task else {
        return (Vec::new(), 0, false);
    };
    match tokio::time::timeout(Duration::from_secs(1), &mut task).await {
        Ok(Ok(v)) => v,
        _ => {
            task.abort();
            (Vec::new(), 0, true)
        }
    }
}

async fn fallback_kill(pid: Option<u32>, sandbox_active: bool) {
    let Some(pid) = pid else { return };
    if sandbox_active {
        return;
    }
    #[cfg(windows)]
    {
        let _ = tokio::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
    }
    #[cfg(unix)]
    {
        // Shell/verify children are put in their own process group (pgid=pid).
        // Kill the whole group so grandchildren cannot outlive the tool.
        let _ = tokio::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
    }
}

/// Wait for a already-spawned foreground child while enforcing timeout,
/// cancellation, and bounded capture. The caller must take no pipes before
/// calling; this function owns them and drains both continuously.
pub(crate) async fn wait_for_foreground(
    mut child: tokio::process::Child,
    sandbox: ProcessSandbox,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> Result<ForegroundCapture, String> {
    let started = Instant::now();
    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_task = stdout.map(|r| tokio::spawn(read_capped_stream(r, MAX_FOREGROUND_CAPTURE_PER_STREAM)));
    let err_task = stderr.map(|r| tokio::spawn(read_capped_stream(r, MAX_FOREGROUND_CAPTURE_PER_STREAM)));

    enum End {
        Exited(std::io::Result<std::process::ExitStatus>),
        TimedOut,
        Cancelled,
    }
    let end = tokio::select! {
        biased;
        _ = cancel.cancelled() => End::Cancelled,
        _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => End::TimedOut,
        status = child.wait() => End::Exited(status),
    };

    let (mut exit_code, timed_out, cancelled) = match end {
        End::Exited(Ok(status)) => (status.code(), false, false),
        End::Exited(Err(_e)) => {
            sandbox.terminate();
            fallback_kill(pid, sandbox.active()).await;
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
            let (stdout, stdout_bytes, stdout_truncated) = collect_reader(out_task).await;
            let (stderr, stderr_bytes, stderr_truncated) = collect_reader(err_task).await;
            return Ok(ForegroundCapture {
                exit_code: None,
                stdout,
                stderr,
                stdout_bytes,
                stderr_bytes,
                truncated: stdout_truncated || stderr_truncated,
                timed_out: false,
                cancelled: false,
                duration_ms: started.elapsed().as_millis() as u64,
            });
        }
        End::TimedOut => {
            sandbox.terminate();
            fallback_kill(pid, sandbox.active()).await;
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
            (None, true, false)
        }
        End::Cancelled => {
            sandbox.terminate();
            fallback_kill(pid, sandbox.active()).await;
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
            (None, false, true)
        }
    };

    // Once the process has exited or been killed, reader tasks normally finish
    // immediately. The short bound protects against a detached grandchild that
    // inherited a pipe and escaped the process tree.
    let (stdout, stdout_bytes, stdout_truncated) = collect_reader(out_task).await;
    let (stderr, stderr_bytes, stderr_truncated) = collect_reader(err_task).await;
    if timed_out || cancelled {
        exit_code = None;
    }
    Ok(ForegroundCapture {
        exit_code,
        stdout,
        stderr,
        stdout_bytes,
        stderr_bytes,
        truncated: stdout_truncated || stderr_truncated,
        timed_out,
        cancelled,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

pub struct ShellTool {
    pub default_timeout_ms: u64,
    pub max_timeout_ms: u64,
}

impl Default for ShellTool {
    fn default() -> Self {
        // Aligned with the default per-step timeout (300 s): a foreground
        // command that runs past the deadline is adopted as a background job
        // (partial output + job id) instead of being killed.
        Self { default_timeout_ms: 300_000, max_timeout_ms: 600_000 }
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

    fn handles_step_timeout(&self) -> bool {
        // `shell` enforces the per-step timeout itself: a foreground command
        // that is still running when the step deadline arrives is handed to
        // the background job registry instead of being dropped/killed.
        true
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(command) = arg_str(&call.arguments, "command") else {
            return missing_arg_error(&call.id, "shell", "command");
        };
        let background = call.arguments.get("background").and_then(|v| v.as_bool()).unwrap_or(false);
        let timeout_ms = if background {
            call.arguments.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_BG_TIMEOUT_MS).clamp(100, MAX_BG_TIMEOUT_MS)
        } else {
            call.arguments.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(self.default_timeout_ms).clamp(1, self.max_timeout_ms)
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
        // An explicitly requested backend must never be silently ignored: if
        // `TEA_SANDBOX` asks for a sandbox this host cannot provide, fail
        // closed instead of running the command unsandboxed.
        if !crate::sandbox::mode_supported(mode) {
            return ToolResult::error(
                &call.id,
                format!("requested sandbox mode {mode:?} (TEA_SANDBOX) is not available on this host; refusing to run the command unsandboxed"),
            );
        }

        let mut cmd = build_shell_command_with(&command, &cwd, &ctx.cwd, mode);
        cmd.current_dir(&cwd).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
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
            let job = ctx.jobs.spawn(command.clone(), cwd.display().to_string(), pid, child, sandbox, timeout_ms, ctx.cancel.clone());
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

        if ctx.step_timeout_ms > 0 {
            // Per-step timeout enabled: supervise the foreground command
            // through the job registry so that, when the step deadline hits
            // first, the process keeps running as a background job and its
            // partial output + job id are returned to the model.
            return run_foreground_with_step_timeout(call, ctx, command, cwd, pid, child, sandbox, timeout_ms, started).await;
        }

        let capture = match wait_for_foreground(child, sandbox, timeout_ms, &ctx.cancel).await {
            Ok(c) => c,
            Err(e) => return ToolResult::error(&call.id, format!("wait failed: {e}")),
        };
        if capture.cancelled {
            let mut r = ToolResult::error(&call.id, "command cancelled; process tree terminated");
            r.duration_ms = capture.duration_ms;
            return r;
        }
        if capture.timed_out {
            let mut r = ToolResult::error(&call.id, format!("command timed out after {timeout_ms} ms (process tree killed)"));
            r.status = ToolStatus::Timeout;
            r.duration_ms = capture.duration_ms;
            return r;
        }

        let exit_code = capture.exit_code;
        // Redact secrets before the output is shown, spilled to an artifact,
        // or written to events.
        let assembled = assemble_foreground_output(&capture.stdout, &capture.stderr, capture.truncated, capture.stdout_bytes, capture.stderr_bytes);
        let stderr_head = assembled.stderr_head;
        let mut preview = assembled.preview;
        let mut handle = None;
        if assembled.truncated {
            let store = ArtifactStore::new(&ctx.artifact_dir);
            if let Ok(h) = store.save(&assembled.combined) {
                preview.push_str(&format!("\n[captured output saved: handle={h}. Use read_handle to inspect ranges.]"));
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
            truncated: assembled.truncated,
            artifact: None,
            duration_ms: capture.duration_ms,
            changed_paths: Vec::new(),
            pre_images: Vec::new(),
        };
        if !ok && r.preview.is_empty() {
            r.preview = format!("command failed with exit_code={exit_code:?}");
        }
        r
    }
}

/// Fully processed foreground output: the redacted, CR-collapsed combined text
/// (spilled to an artifact when truncated), the bounded inline preview and the
/// first non-empty redacted stderr line.
struct AssembledForegroundOutput {
    combined: String,
    preview: String,
    truncated: bool,
    stderr_head: Option<String>,
}

/// Decode captured bytes without copying when they are already valid UTF-8
/// (the common case for native tools); legacy code pages fall back to
/// [`decode_console_output`].
fn decode_console_cow<'a>(bytes: &'a [u8]) -> Cow<'a, str> {
    if bytes.is_empty() {
        return Cow::Borrowed("");
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => Cow::Owned(decode_console_output(bytes)),
    }
}

/// True when every `\r` is either the last byte of the input or immediately
/// followed by `\n` (the CRLF-only case where collapse is plain CR removal).
#[inline]
fn crlf_only(s: &str) -> bool {
    let b = s.as_bytes();
    let n = b.len();
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is part of the x86_64 baseline target and the loop only
        // loads 16-byte windows while `i + 17 <= n`.
        unsafe {
            use core::arch::x86_64::*;
            let cr = _mm_set1_epi8(b'\r' as i8);
            let nl = _mm_set1_epi8(b'\n' as i8);
            let mut i = 0usize;
            while i + 17 <= n {
                let v0 = _mm_loadu_si128(b.as_ptr().add(i) as *const __m128i);
                let v1 = _mm_loadu_si128(b.as_ptr().add(i + 1) as *const __m128i);
                let crs = _mm_movemask_epi8(_mm_cmpeq_epi8(v0, cr)) as u32;
                if crs != 0 {
                    let nls = _mm_movemask_epi8(_mm_cmpeq_epi8(v1, nl)) as u32;
                    if (crs & nls) != crs {
                        return false;
                    }
                }
                i += 16;
            }
            while i < n {
                if b[i] == b'\r' && !(i + 1 == n || b[i + 1] == b'\n') {
                    return false;
                }
                i += 1;
            }
            return true;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        for (i, &c) in b.iter().enumerate() {
            if c == b'\r' && !(i + 1 == n || b[i + 1] == b'\n') {
                return false;
            }
        }
        true
    }
}

/// Copy `s` without its `\r` bytes (valid UTF-8 is preserved: 0x0D can only
/// appear as a standalone ASCII character).
fn remove_cr(s: &str) -> String {
    let b = s.as_bytes();
    let n = b.len();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    let mut last = 0usize;
    let mut i = 0usize;
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 baseline; 16-byte loads stay inside `b` (`i + 16 <= n`).
        unsafe {
            use core::arch::x86_64::*;
            let cr = _mm_set1_epi8(b'\r' as i8);
            while i + 16 <= n {
                let v = _mm_loadu_si128(b.as_ptr().add(i) as *const __m128i);
                let mut m = _mm_movemask_epi8(_mm_cmpeq_epi8(v, cr)) as u32;
                while m != 0 {
                    let k = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let pos = i + k;
                    out.extend_from_slice(&b[last..pos]);
                    last = pos + 1;
                }
                i += 16;
            }
        }
    }
    while i < n {
        if b[i] == b'\r' {
            out.extend_from_slice(&b[last..i]);
            last = i + 1;
        }
        i += 1;
    }
    out.extend_from_slice(&b[last..]);
    // SAFETY: removing ASCII 0x0D bytes from valid UTF-8 cannot break a
    // multi-byte sequence (continuation bytes are >= 0x80).
    unsafe { String::from_utf8_unchecked(out) }
}

/// Borrow-returning equivalent of
/// [`crate::truncate::collapse_carriage_returns`]: per line keep only the text
/// after the last `\r` (progress-bar frames) after stripping one trailing
/// CRLF `\r`. Byte-identical to the original; borrows when there is no `\r`,
/// and uses a vectorised CR-removal fast path for CRLF-only output (the
/// common Windows case).
fn collapse_carriage_returns_cow(s: &str) -> Cow<'_, str> {
    if !s.as_bytes().contains(&b'\r') {
        return Cow::Borrowed(s);
    }
    if crlf_only(s) {
        return Cow::Owned(remove_cr(s));
    }
    // Progress-bar frames / stray CRs: use the exact reference implementation.
    Cow::Owned(collapse_carriage_returns(s))
}

/// Returns `(is_ascii, newline_count)` in one vectorised pass (x86_64 SSE2).
fn ascii_and_newlines(bytes: &[u8]) -> (bool, usize) {
    let n = bytes.len();
    let mut ascii = true;
    let mut newlines = 0usize;
    let mut i = 0usize;
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 baseline; loads stay inside `bytes`.
        unsafe {
            use core::arch::x86_64::*;
            let nl = _mm_set1_epi8(b'\n' as i8);
            while i + 16 <= n {
                let v = _mm_loadu_si128(bytes.as_ptr().add(i) as *const __m128i);
                if _mm_movemask_epi8(v) != 0 {
                    ascii = false;
                }
                newlines += (_mm_movemask_epi8(_mm_cmpeq_epi8(v, nl)) as u32).count_ones() as usize;
                i += 16;
            }
        }
    }
    while i < n {
        let b = bytes[i];
        if b >= 0x80 {
            ascii = false;
        }
        if b == b'\n' {
            newlines += 1;
        }
        i += 1;
    }
    (ascii, newlines)
}

/// Byte offset of char index `idx` (or `s.len()` when past the end), walking
/// from the start (only used for the head boundary: a few thousand chars).
fn byte_at_char_idx_forward(s: &str, idx: usize) -> usize {
    s.char_indices().nth(idx).map(|(b, _)| b).unwrap_or(s.len())
}

/// Byte offset of char index `idx`, walking backwards from the end (used for
/// the tail boundary: bounded by the tail budget, not the text length).
fn byte_at_char_idx_from_end(s: &str, idx: usize, total: usize) -> usize {
    if idx >= total {
        return s.len();
    }
    let from_end = total - 1 - idx;
    s.char_indices().rev().nth(from_end).map(|(b, _)| b).unwrap_or(0)
}

/// Equivalent of [`crate::truncate::truncate_middle`] without O(n) random
/// `char_indices().nth()` walks from the start for the tail boundary. Produces
/// byte-identical output and metadata.
fn truncate_middle_fast(s: &str, max_chars: usize) -> Truncated {
    let (is_ascii, nl_total) = ascii_and_newlines(s.as_bytes());
    let total = if is_ascii { s.len() } else { s.chars().count() };
    if total <= max_chars || max_chars < 32 {
        return Truncated { text: s.to_string(), truncated: false, omitted_chars: 0, omitted_lines: 0 };
    }
    let head_budget = max_chars / 3;
    let tail_budget = max_chars - head_budget;

    let head_bytes = byte_at_char_idx_forward(s, head_budget);
    let head_end = match s[..head_bytes].rfind('\n') {
        Some(i) if i > 0 => i + 1,
        _ => head_bytes,
    };
    let head = &s[..head_end];

    let start_char = total - tail_budget;
    let tail_bytes = byte_at_char_idx_from_end(s, start_char, total);
    let tail_start = match s[tail_bytes..].find('\n') {
        Some(i) => tail_bytes + i + 1,
        None => tail_bytes,
    };
    let tail = &s[tail_start..];

    let omitted = total.saturating_sub(head.chars().count()).saturating_sub(tail.chars().count());
    let omitted_lines = if is_ascii {
        // `lines().count()` over a str equals its newline count, plus one when
        // the slice is non-empty and does not end with a newline.
        let (_, head_nl) = ascii_and_newlines(&s.as_bytes()[..head_end]);
        let (_, tail_nl) = ascii_and_newlines(&s.as_bytes()[tail_start..]);
        let nl_mid = nl_total.saturating_sub(head_nl).saturating_sub(tail_nl);
        let unterminated = tail_start > head_end && s.as_bytes()[tail_start - 1] != b'\n';
        nl_mid + usize::from(unterminated)
    } else {
        s[head_end..tail_start].lines().count()
    };
    let marker = format!("\n[... {omitted} chars / {omitted_lines} lines omitted ...]\n");
    let mut text = String::with_capacity(head.len() + tail.len() + marker.len());
    text.push_str(head);
    text.push_str(&marker);
    text.push_str(tail);
    Truncated { text, truncated: true, omitted_chars: omitted, omitted_lines }
}

/// Pure foreground-output pipeline: decode both captured streams, collapse
/// progress-bar carriage returns, redact secrets, combine stdout with the
/// `[stderr]` section and capture-limit notice, and truncate to the inline
/// preview budget. No I/O happens here; artifacts are saved by the caller from
/// `combined`, so the full spilled text is always redacted.
fn assemble_foreground_output(
    stdout_raw: &[u8],
    stderr_raw: &[u8],
    capture_truncated: bool,
    stdout_bytes: u64,
    stderr_bytes: u64,
) -> AssembledForegroundOutput {
    // Decode + CR-collapse borrow the captured buffers when nothing changes;
    // redaction borrows the collapsed text when no secret matches, so benign
    // output is copied into `combined` exactly once.
    let stdout_decoded = decode_console_cow(stdout_raw);
    let stderr_decoded = decode_console_cow(stderr_raw);
    let stdout_collapsed = collapse_carriage_returns_cow(&stdout_decoded);
    let stderr_collapsed = collapse_carriage_returns_cow(&stderr_decoded);
    let stdout_red = redact_secrets_cow(&stdout_collapsed);
    let stderr_red = redact_secrets_cow(&stderr_collapsed);
    let stderr_head = stderr_red.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim_end().chars().take(300).collect::<String>());

    let stderr_section = !stderr_red.trim().is_empty();
    let need_nl = stderr_section && !stdout_red.is_empty() && !stdout_red.ends_with('\n');
    let notice_len = if capture_truncated {
        format!(
            "\n[foreground capture limit reached: retained at most {} bytes per stream; {} stdout / {} stderr bytes were drained]\n",
            MAX_FOREGROUND_CAPTURE_PER_STREAM, stdout_bytes, stderr_bytes
        )
        .len()
    } else {
        0
    };
    let extra = (need_nl as usize) + if stderr_section { "[stderr]\n".len() + stderr_red.len() } else { 0 } + notice_len;
    let mut combined = match stdout_red {
        Cow::Owned(s) => s,
        Cow::Borrowed(s) if s.is_empty() => String::with_capacity(extra),
        Cow::Borrowed(s) => {
            let mut o = String::with_capacity(s.len() + extra);
            o.push_str(s);
            o
        }
    };
    if stderr_section {
        if need_nl {
            combined.push('\n');
        }
        combined.push_str("[stderr]\n");
        combined.push_str(&stderr_red);
    }
    if capture_truncated {
        combined.push_str(&format!(
            "\n[foreground capture limit reached: retained at most {} bytes per stream; {} stdout / {} stderr bytes were drained]\n",
            MAX_FOREGROUND_CAPTURE_PER_STREAM, stdout_bytes, stderr_bytes
        ));
    }
    let truncated = truncate_middle_fast(&combined, MAX_INLINE_CHARS);
    AssembledForegroundOutput { combined, preview: truncated.text, truncated: truncated.truncated || capture_truncated, stderr_head }
}

/// Format a millisecond budget as a compact seconds label ("120s", "0.3s").
fn fmt_ms_as_secs(ms: u64) -> String {
    if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        let secs = format!("{:.3}", ms as f64 / 1000.0);
        format!("{}s", secs.trim_end_matches('0').trim_end_matches('.'))
    }
}

/// Convert a finished supervised job back into the same `ToolResult` shape the
/// classic foreground path produces (stdout/stderr preview, artifact spill on
/// truncation, exit code, stderr head). `Killed` maps to cancellation and
/// `TimedOut` to the existing hard-timeout kill message.
fn foreground_result_from_job(call: &ToolCall, ctx: &ToolCtx, job: &JobHandle, st: &JobState, hard_timeout_ms: u64) -> ToolResult {
    let duration_ms = st.duration_ms.unwrap_or_else(|| job.started.elapsed().as_millis() as u64);
    match st.status {
        JobStatus::TimedOut => {
            let mut r = ToolResult::error(&call.id, format!("command timed out after {hard_timeout_ms} ms (process tree killed)"));
            r.status = ToolStatus::Timeout;
            r.duration_ms = duration_ms;
            return r;
        }
        JobStatus::Killed => {
            let mut r = ToolResult::error(&call.id, "command cancelled; process tree terminated");
            r.duration_ms = duration_ms;
            return r;
        }
        _ => {}
    }
    let snap = job.snapshot_output();
    let stdout = snap.stdout;
    let stderr = snap.stderr;
    let stderr_head = stderr.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim_end().chars().take(300).collect::<String>());
    let mut combined = String::new();
    combined.push_str(&stdout);
    if !stderr.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("[stderr]\n");
        combined.push_str(&stderr);
    }
    if snap.truncated {
        combined.push_str(&format!(
            "\n[foreground capture limit reached: retained at most {} bytes per stream; {} stdout / {} stderr bytes were drained]\n",
            crate::jobs::MAX_CAPTURE_PER_STREAM,
            snap.stdout_bytes,
            snap.stderr_bytes
        ));
    }
    let truncated = truncate_middle(&combined, MAX_INLINE_CHARS);
    let mut preview = truncated.text;
    let mut handle = None;
    if truncated.truncated || snap.truncated {
        let store = ArtifactStore::new(&ctx.artifact_dir);
        if let Ok(h) = store.save(&combined) {
            preview.push_str(&format!("\n[captured output saved: handle={h}. Use read_handle to inspect ranges.]"));
            handle = Some(h);
        }
    }
    let exit_code = st.exit_code;
    let ok = st.status == JobStatus::Exited && exit_code == Some(0);
    let mut r = ToolResult {
        call_id: call.id.clone(),
        status: if ok { ToolStatus::Ok } else { ToolStatus::Error },
        exit_code,
        preview: if preview.trim().is_empty() { format!("exit_code={exit_code:?}") } else { preview },
        stdout_handle: handle,
        stderr_head,
        truncated: truncated.truncated || snap.truncated,
        artifact: None,
        duration_ms,
        changed_paths: Vec::new(),
        pre_images: Vec::new(),
    };
    if !ok && r.preview.is_empty() {
        r.preview = format!("command failed with exit_code={exit_code:?}");
    }
    r
}

/// Build the step-timeout result for a foreground command that is still
/// running when the step deadline arrives: its partial output (redacted and
/// bounded) plus the job id and explicit next-step options for the model.
fn step_timeout_job_result(call: &ToolCall, ctx: &ToolCtx, job: &JobHandle, step_timeout_ms: u64, duration_ms: u64) -> ToolResult {
    let snap = job.snapshot_output();
    let mut body = String::new();
    if !snap.stdout.is_empty() {
        body.push_str(&snap.stdout);
    }
    if !snap.stderr.is_empty() {
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str("[stderr]\n");
        body.push_str(&snap.stderr);
    }
    let mut partial = String::new();
    let mut handle = None;
    let mut truncated = false;
    if body.trim().is_empty() {
        partial.push_str("(no output captured yet)");
    } else {
        let cut = truncate_middle(&body, MAX_INLINE_CHARS);
        partial.push_str(&cut.text);
        truncated = cut.truncated || snap.truncated;
        if truncated {
            let store = ArtifactStore::new(&ctx.artifact_dir);
            if let Ok(h) = store.save(&body) {
                partial.push_str(&format!("\n[full captured output saved: handle={h}. Use read_handle to inspect ranges.]"));
                handle = Some(h);
            }
            if snap.truncated {
                partial.push_str("\n[capture limit reached: further output was drained but not stored]");
            }
        }
    }
    let id = &job.id;
    let label = fmt_ms_as_secs(step_timeout_ms);
    let preview = format!(
        "[step timeout] `shell` exceeded the {label} step timeout (time limit reached); the foreground command timed out and is still running as job {id} (the process was not killed).\nDecide what to do next: call job(action=\"wait\", id=\"{id}\") to keep waiting, job(action=\"output\", id=\"{id}\") to read more output, job(action=\"kill\", id=\"{id}\") to stop it and continue with what you have, or skip it and finish with what you have.\nPartial output so far:\n{partial}"
    );
    let mut r = ToolResult::error(&call.id, preview);
    r.status = ToolStatus::Timeout;
    r.duration_ms = duration_ms;
    r.truncated = truncated;
    r.stdout_handle = handle;
    r
}

/// Foreground `shell` execution when a per-step timeout is configured. The
/// child is supervised by the background job registry from the start:
/// - if it finishes before the step deadline, the usual foreground result is
///   returned and the job entry is removed;
/// - if the step deadline arrives first (and it is not later than the shell's
///   own hard `timeout_ms`), the process is left running as `job_N`, and a
///   `Timeout` result carrying the partial output, the job id and guidance is
///   returned to the model;
/// - if the shell's explicit hard timeout is shorter than the step timeout,
///   the supervisor still kills the process tree at `timeout_ms` (existing
///   behavior).
#[allow(clippy::too_many_arguments)]
async fn run_foreground_with_step_timeout(
    call: &ToolCall,
    ctx: &ToolCtx,
    command: String,
    cwd: std::path::PathBuf,
    pid: Option<u32>,
    child: tokio::process::Child,
    sandbox: ProcessSandbox,
    hard_timeout_ms: u64,
    started: Instant,
) -> ToolResult {
    let step_ms = ctx.step_timeout_ms;
    // A tie (step == hard timeout) lets the step deadline win so the process
    // is adopted instead of killed; the supervisor gets a background budget
    // (never shorter than the hard timeout) so it does not kill at the same
    // instant the handoff happens.
    let step_wins = step_ms <= hard_timeout_ms;
    let job_timeout_ms =
        if step_wins { hard_timeout_ms.max(DEFAULT_BG_TIMEOUT_MS).max(step_ms.saturating_add(1_000)).min(MAX_BG_TIMEOUT_MS) } else { hard_timeout_ms };
    let job = ctx.jobs.spawn(command, cwd.display().to_string(), pid, child, sandbox, job_timeout_ms, ctx.cancel.clone());
    let wait_ms = if step_wins { step_ms } else { hard_timeout_ms.saturating_add(2_000) };
    let st = job.wait(Duration::from_millis(wait_ms)).await;
    if st.status.is_running() {
        if step_wins {
            // Leave the job running; the model decides whether to wait, read
            // output, kill it, or skip it.
            return step_timeout_job_result(call, ctx, &job, step_ms, started.elapsed().as_millis() as u64);
        }
        // Hard timeout should already have been published by the supervisor;
        // if its bookkeeping lagged past the grace window, stop the tree and
        // report the hard timeout.
        job.kill();
        let _ = job.wait(Duration::from_millis(1_000)).await;
        ctx.jobs.remove(&job.id);
        let mut r = ToolResult::error(&call.id, format!("command timed out after {hard_timeout_ms} ms (process tree killed)"));
        r.status = ToolStatus::Timeout;
        r.duration_ms = started.elapsed().as_millis() as u64;
        return r;
    }
    let result = foreground_result_from_job(call, ctx, &job, &st, hard_timeout_ms);
    // Finished within the step window: report via the normal foreground
    // result and do not leave a duplicate entry in the job list.
    ctx.jobs.remove(&job.id);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tea_protocol::redact_secrets;

    fn ctx() -> ToolCtx {
        let dir = std::env::temp_dir().join(format!("tea_shell_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        ToolCtx::new(&dir, dir.join("artifacts"))
    }

    #[tokio::test]
    async fn exit_code_and_stderr_preserved() {
        let cmd = if cfg!(windows) { "echo before & echo boom 1>&2 & exit /b 7" } else { "echo before; echo boom 1>&2; exit 7" };
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd}) };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        assert_eq!(r.status, ToolStatus::Error);
        assert_eq!(r.exit_code, Some(7));
        assert!(r.preview.contains("before"));
        assert_eq!(r.stderr_head.as_deref(), Some("boom"));
    }

    #[tokio::test]
    async fn explicit_in_workspace_cwd_is_used() {
        let dir = std::env::temp_dir().join(format!("tea_shell_cwd_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let cmd = if cfg!(windows) { "cd" } else { "pwd" };
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd, "cwd": "sub"}) };
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.to_lowercase().contains("sub"), "cwd subdir should be used: {}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn timeout_kills() {
        let cmd = if cfg!(windows) { "ping -n 6 127.0.0.1 >nul" } else { "sleep 5" };
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd, "timeout_ms": 300}) };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        assert_eq!(r.status, ToolStatus::Timeout);
        assert!(r.preview.contains("timed out"));
    }

    #[tokio::test]
    async fn step_timeout_returns_normal_result_for_fast_command() {
        let mut ctx = bg_dir("step_fast");
        ctx.step_timeout_ms = 5_000;
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": "echo quick-ok"}) };
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("quick-ok"), "{}", r.preview);
        assert_eq!(r.exit_code, Some(0));
        assert!(ctx.jobs.list().is_empty(), "a fast foreground command must not linger as a background job");
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[tokio::test]
    async fn hard_timeout_still_kills_when_shorter_than_step_timeout() {
        let mut ctx = bg_dir("step_hard");
        ctx.step_timeout_ms = 10_000;
        let cmd = if cfg!(windows) { "ping -n 8 127.0.0.1 >nul" } else { "sleep 8" };
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd, "timeout_ms": 300}) };
        let started = Instant::now();
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Timeout, "{}", r.preview);
        assert!(r.preview.contains("timed out after 300 ms (process tree killed)"), "{}", r.preview);
        assert!(!r.preview.contains("job_"), "hard timeout must not adopt a job: {}", r.preview);
        assert!(ctx.jobs.list().is_empty(), "hard-timed-out command must not stay in the job registry");
        assert!(started.elapsed() < Duration::from_secs(5), "hard timeout should return promptly, took {:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[tokio::test]
    async fn step_timeout_adopts_running_command_and_exposes_partial_output_then_kill() {
        let mut ctx = bg_dir("step_adopt");
        ctx.step_timeout_ms = 1_000;
        let secret = "sk-abcdef0123456789ABCDEF";
        let cmd = if cfg!(windows) {
            format!("echo partial-marker token={secret} & ping -n 30 127.0.0.1 >nul")
        } else {
            format!("echo partial-marker token={secret}; sleep 30")
        };
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd}) };
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Timeout, "{}", r.preview);
        let p = &r.preview;
        assert!(p.contains("[step timeout] `shell` exceeded the"), "{p}");
        assert!(p.contains("still running as job job_"), "{p}");
        assert!(p.contains("Partial output so far:"), "{p}");
        assert!(p.contains("partial-marker"), "partial stdout should be included: {p}");
        assert!(p.contains("[REDACTED]") && !p.contains(secret), "partial output must be redacted: {p}");
        assert!(p.contains("job(action=\"wait\", id=\"job_") && p.contains("to keep waiting"), "{p}");
        assert!(p.contains("job(action=\"output\", id=\"job_") && p.contains("to read more output"), "{p}");
        assert!(p.contains("job(action=\"kill\", id=\"job_") && p.contains("continue with what you have"), "{p}");
        assert!(p.contains("or skip it"), "{p}");

        let jobs = ctx.jobs.list();
        assert_eq!(jobs.len(), 1, "the adopted command must still be tracked as a job");
        let jid = jobs[0].id.clone();
        assert!(p.contains(&jid), "preview mentions {jid}: {p}");
        assert_eq!(jobs[0].state().status, JobStatus::Running, "process must still be alive after the step timeout");

        // Read partial output through the job tool while still running.
        let out = job(&ctx, "o1", json!({"action": "output", "id": jid})).await;
        assert_eq!(out.status, ToolStatus::Ok, "{}", out.preview);
        assert!(out.preview.contains("status=running"), "{}", out.preview);
        assert!(out.preview.contains("partial-marker"), "{}", out.preview);
        assert!(!out.preview.contains(secret), "job output must stay redacted: {}", out.preview);

        // Waiting briefly reports that it is still running.
        let w = job(&ctx, "w1", json!({"action": "wait", "id": jid, "timeout_ms": 300})).await;
        assert!(w.preview.contains("still running"), "{}", w.preview);

        // Killing stops the process tree and keeps the output captured so far.
        let k = job(&ctx, "k1", json!({"action": "kill", "id": jid})).await;
        assert!(k.preview.contains("status=killed"), "{}", k.preview);
        assert!(k.preview.contains("partial-marker"), "{}", k.preview);
        assert_eq!(ctx.jobs.get(&jid).unwrap().state().status, JobStatus::Killed);
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[tokio::test]
    async fn adopted_step_timeout_job_can_be_waited_to_completion() {
        let mut ctx = bg_dir("step_adopt_wait");
        ctx.step_timeout_ms = 400;
        // Prints a marker, then keeps running for ~2 s so the step deadline
        // arrives while the process is still alive; it then finishes on its own.
        let cmd = if cfg!(windows) { "echo step-done-marker & ping -n 3 127.0.0.1 >nul" } else { "echo step-done-marker; sleep 2" };
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd}) };
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Timeout, "{}", r.preview);
        let jobs = ctx.jobs.list();
        assert_eq!(jobs.len(), 1, "{}", r.preview);
        let jid = jobs[0].id.clone();
        assert!(r.preview.contains(&jid), "{}", r.preview);

        let w = job(&ctx, "w1", json!({"action": "wait", "id": jid, "timeout_ms": 15000})).await;
        assert_eq!(w.status, ToolStatus::Ok, "adopted job should finish with exit 0: {}", w.preview);
        assert_eq!(w.exit_code, Some(0), "{}", w.preview);
        assert!(w.preview.contains("status=exited"), "{}", w.preview);
        assert!(w.preview.contains("step-done-marker"), "{}", w.preview);

        let out = job(&ctx, "o1", json!({"action": "output", "id": jid})).await;
        assert!(out.preview.contains("step-done-marker"), "{}", out.preview);
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[tokio::test]
    async fn foreground_cancellation_stops_promptly_and_kills_child() {
        let ctx = ctx();
        let cancel = ctx.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            cancel.cancel();
        });
        let cmd = if cfg!(windows) { "ping -n 20 127.0.0.1 >nul" } else { "sleep 20" };
        let call = ToolCall { id: "cancel-shell".into(), name: "shell".into(), arguments: json!({"command": cmd, "timeout_ms": 20000}) };
        let started = Instant::now();
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert!(started.elapsed() < Duration::from_secs(3), "cancel took {:?}", started.elapsed());
        assert!(r.status.is_error());
        assert!(r.preview.contains("cancelled"), "{}", r.preview);
    }

    #[tokio::test]
    async fn large_output_spills() {
        let cmd =
            if cfg!(windows) { "for /L %i in (1,1,3000) do @echo line %i 0123456789" } else { "for i in $(seq 1 3000); do echo line $i 0123456789; done" };
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd}) };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        assert_eq!(r.status, ToolStatus::Ok);
        assert!(r.truncated);
        assert!(r.stdout_handle.is_some());
        assert!(r.preview.contains("read_handle"));
    }

    #[tokio::test]
    async fn env_is_restricted_to_allowlist() {
        let key = "TEA_SHELL_ENV_TEST_SECRET";
        let value = "TopSecretEnvValue-4242";
        std::env::set_var(key, value);
        let cmd = if cfg!(windows) { "echo [%TEA_SHELL_ENV_TEST_SECRET%]" } else { "echo [$TEA_SHELL_ENV_TEST_SECRET]" };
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

    #[test]
    fn env_allowlist_passes_proxy_ca_and_index_vars_but_not_secrets() {
        let allowed = [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "NODE_EXTRA_CA_CERTS",
            "REQUESTS_CA_BUNDLE",
            "CURL_CA_BUNDLE",
            "PIP_INDEX_URL",
            "PIP_EXTRA_INDEX_URL",
            "PIP_TRUSTED_HOST",
            "PIP_CERT",
            "UV_INDEX_URL",
            "GIT_SSL_CAINFO",
            "GIT_PROXY_COMMAND",
            "GIT_SSH_COMMAND",
            "GIT_ASKPASS",
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
        ];
        for k in allowed {
            assert!(env_is_allowed(k), "{k} must pass through the shell env allowlist");
        }
        let denied = [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "DEEPSEEK_API_KEY",
            "TEA_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "NPM_TOKEN",
            "HF_TOKEN",
            "SSH_AUTH_SOCK",
            "TEA_SHELL_ENV_TEST_SECRET",
            "TEA_PROXY_TEST_SECRET",
        ];
        for k in denied {
            assert!(!env_is_allowed(k), "{k} must stay out of the shell env allowlist");
        }
        // Guard rail: no credential-looking name may ever be added to the list.
        for name in ENV_ALLOWLIST {
            let up = name.to_ascii_uppercase();
            for banned in ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL", "PASSWD"] {
                assert!(!up.contains(banned), "credential-like allowlist entry {name}");
            }
        }
    }

    #[test]
    fn filtered_env_keeps_proxy_vars_and_drops_secrets() {
        let vars = vec![
            ("HTTPS_PROXY".to_string(), "http://proxy.corp.example:8080".to_string()),
            ("https_proxy".to_string(), "http://proxy.corp.example:8080".to_string()),
            ("http_proxy".to_string(), "http://proxy.corp.example:8080".to_string()),
            ("no_proxy".to_string(), "localhost,127.0.0.1,.corp.example".to_string()),
            ("SSL_CERT_FILE".to_string(), "/etc/ssl/corp-ca.pem".to_string()),
            ("PIP_INDEX_URL".to_string(), "https://pypi.corp.example/simple".to_string()),
            ("GIT_SSH_COMMAND".to_string(), "ssh -i ~/.ssh/corp".to_string()),
            ("OPENAI_API_KEY".to_string(), "sk-secret".to_string()),
            ("ANTHROPIC_AUTH_TOKEN".to_string(), "tok-secret".to_string()),
            ("TEA_API_KEY".to_string(), "tk-secret".to_string()),
            ("AWS_SECRET_ACCESS_KEY".to_string(), "aws-secret".to_string()),
        ];
        let kept = filtered_env(vars);
        let keys: Vec<&str> = kept.iter().map(|(k, _)| k.as_str()).collect();
        for expected in ["HTTPS_PROXY", "https_proxy", "http_proxy", "no_proxy", "SSL_CERT_FILE", "PIP_INDEX_URL", "GIT_SSH_COMMAND"] {
            assert!(keys.contains(&expected), "{expected} missing from filtered env: {keys:?}");
        }
        for secret in ["OPENAI_API_KEY", "ANTHROPIC_AUTH_TOKEN", "TEA_API_KEY", "AWS_SECRET_ACCESS_KEY"] {
            assert!(!keys.contains(&secret), "secret {secret} leaked into filtered env: {keys:?}");
        }
    }

    #[tokio::test]
    async fn proxy_and_index_env_pass_through_to_shell() {
        let key = "PIP_INDEX_URL";
        let prev = std::env::var_os(key);
        let value = "https://pypi.corp.example/simple";
        let secret_key = "TEA_PROXY_TEST_SECRET";
        let secret_value = "TopSecretEnvValue-9001";
        std::env::set_var(key, value);
        std::env::set_var(secret_key, secret_value);
        let cmd = if cfg!(windows) { "echo [%PIP_INDEX_URL%][%TEA_PROXY_TEST_SECRET%]" } else { "echo [$PIP_INDEX_URL][$TEA_PROXY_TEST_SECRET]" };
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd}) };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        match prev {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
        std::env::remove_var(secret_key);
        assert_eq!(r.status, ToolStatus::Ok, "{:?}", r.preview);
        assert!(r.preview.contains(value), "PIP_INDEX_URL should pass through: {}", r.preview);
        assert!(!r.preview.contains(secret_value), "secret env var leaked into shell: {}", r.preview);
    }

    #[test]
    fn decode_console_output_keeps_valid_utf8_and_never_panics() {
        assert_eq!(decode_console_output(b""), "");
        assert_eq!(decode_console_output("中文 ok".as_bytes()), "中文 ok");
        assert_eq!(decode_console_output("plain ascii\n".as_bytes()), "plain ascii\n");
        // Invalid bytes must be handled without panicking and stay non-empty.
        let garbage = [0xFFu8, 0xFE, 0x80, 0x00, b'a'];
        let out = decode_console_output(&garbage);
        assert!(out.contains('a'), "{out:?}");
    }

    #[cfg(windows)]
    #[test]
    fn decode_console_output_decodes_gbk_and_falls_back() {
        // "中文" in GBK / CP936, the console code page on Chinese Windows.
        let gbk = [0xD6u8, 0xD0, 0xCE, 0xC4];
        assert_eq!(decode_with_codepage(&gbk, 936).as_deref(), Some("中文"));
        let cps = windows_console_codepages();
        if cps.contains(&936) {
            assert_eq!(decode_console_output(&gbk), "中文");
            let mut mixed = b"echo: ".to_vec();
            mixed.extend_from_slice(&gbk);
            mixed.extend_from_slice(b" ok");
            assert_eq!(decode_console_output(&mixed), "echo: 中文 ok");
        }
        // Bytes that are undefined in the console code page decode to Private
        // Use Area code points (CP936 maps 0xFF to U+F8F5), which
        // `looks_misdecoded` rejects so the buffer falls back to lossy UTF-8.
        let invalid = [0xFFu8, 0xFF, 0xFF];
        assert_eq!(decode_with_codepage(&invalid, 936).as_deref(), Some("\u{F8F5}\u{F8F5}\u{F8F5}"));
        assert!(looks_misdecoded("\u{F8F5}"));
        assert!(looks_misdecoded("\u{FFFD}"));
        assert!(!looks_misdecoded("中文 ok"));
        let out = decode_console_output(&invalid);
        if cps.contains(&936) {
            assert_eq!(out, String::from_utf8_lossy(&invalid));
            assert!(!out.contains('\u{F8F5}'));
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn shell_output_decodes_gbk_console_text_on_windows() {
        // cmd.exe built-ins write piped stdout in the console code page (GBK /
        // CP936 on a Chinese system); the tool must surface readable text, not
        // U+FFFD garbage.
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": "echo 中文测试"}) };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        assert_eq!(r.status, ToolStatus::Ok, "{:?}", r.preview);
        assert!(r.preview.contains("中文测试"), "console text was not decoded: {:?}", r.preview);
        assert!(!r.preview.contains('\u{FFFD}'), "unexpected replacement chars: {:?}", r.preview);
    }

    #[tokio::test]
    async fn secret_output_is_redacted_in_preview() {
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": "echo token=sk-abcdef0123456789ABCDEF"}) };
        let r = ShellTool::default().execute(&call, &ctx()).await;
        assert!(!r.preview.contains("sk-abcdef0123456789ABCDEF"), "{}", r.preview);
        assert!(r.preview.contains("[REDACTED]"), "{}", r.preview);
    }

    fn bg_dir(name: &str) -> ToolCtx {
        let dir = std::env::temp_dir().join(format!("tea_shell_bg_{name}_{}", std::process::id()));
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
        r.preview.split("started: ").nth(1).and_then(|s| s.split(' ').next()).expect("job id in preview").to_string()
    }

    async fn job(ctx: &ToolCtx, id: &str, args: serde_json::Value) -> ToolResult {
        let call = ToolCall { id: id.into(), name: "job".into(), arguments: args };
        crate::jobs::JobTool.execute(&call, ctx).await
    }

    #[tokio::test]
    async fn background_job_output_wait_list_and_redaction() {
        let ctx = bg_dir("basic");
        // `cmd` uses `&` as a sequential separator while POSIX sh backgrounds it (the
        // background echo could be cut off when the shell exits); use `;` on Unix.
        let cmd = if cfg!(windows) { "echo bg-done & echo token=sk-abcdef0123456789ABCDEF" } else { "echo bg-done; echo token=sk-abcdef0123456789ABCDEF" };
        let jid = bg(&ctx, "s1", cmd, json!({})).await;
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

    #[cfg(windows)]
    #[tokio::test]
    async fn background_job_output_decodes_gbk_console_text_on_windows() {
        let ctx = bg_dir("gbk_console");
        // cmd.exe built-ins write piped stdout in the console code page (GBK /
        // CP936 on a Chinese system); background job output must be readable
        // text, not U+FFFD garbage.
        let jid = bg(&ctx, "s1", "echo 中文测试", json!({})).await;
        let r = job(&ctx, "j1", json!({"action": "wait", "id": jid, "timeout_ms": 15000})).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("status=exited"), "{}", r.preview);
        assert!(r.preview.contains("中文测试"), "background console text was not decoded: {:?}", r.preview);
        assert!(!r.preview.contains('\u{FFFD}'), "unexpected replacement chars: {:?}", r.preview);
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn background_job_output_decodes_powershell_console_text_on_windows() {
        // PowerShell writes its output in the active console code page (GBK on
        // a Chinese system); its background job output must decode too.
        if std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "exit 0"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            eprintln!("skipping: powershell.exe not available");
            return;
        }
        let ctx = bg_dir("ps_console");
        // `-NonInteractive` avoids a prompt wait on fresh CI runners, and the first
        // PowerShell launch there can take well over 30 s (AMSI/Defender scan).
        let cmd = "powershell -NoLogo -NoProfile -NonInteractive -Command \"Write-Output 中文测试\"";
        let jid = bg(&ctx, "s1", cmd, json!({})).await;
        let r = job(&ctx, "j1", json!({"action": "wait", "id": jid, "timeout_ms": 90000})).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("中文测试"), "PowerShell background output was not decoded: {:?}", r.preview);
        assert!(!r.preview.contains('\u{FFFD}'), "unexpected replacement chars: {:?}", r.preview);
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[tokio::test]
    async fn background_job_streams_output_kills_and_times_out() {
        let ctx = bg_dir("stream");
        let long_cmd = if cfg!(windows) { "echo line1 & ping -n 30 127.0.0.1 >nul" } else { "echo line1; sleep 30" };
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
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": "echo \"hi there\" & echo done"}) };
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
            .execute(&ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": "echo ok > inside.txt"}) }, &ctx)
            .await;
        assert_eq!(inside.status, ToolStatus::Ok, "{}", inside.preview);
        assert!(ctx.cwd.join("inside.txt").is_file());

        // $HOME lives on the read-only root bind; writing there must fail.
        let escape = ShellTool::default()
            .execute(
                &ToolCall { id: "c2".into(), name: "shell".into(), arguments: json!({"command": "echo escaped > \"$HOME/tea_bwrap_escape_probe.txt\""}) },
                &ctx,
            )
            .await;
        assert_eq!(escape.status, ToolStatus::Error, "write outside the workspace must fail under bwrap: {}", escape.preview);
        let home = std::env::var("HOME").unwrap_or_default();
        assert!(!home.is_empty());
        assert!(!std::path::Path::new(&home).join("tea_bwrap_escape_probe.txt").exists());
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
            "cat /etc/hostname > host.txt && echo ok > inside.txt && echo devnull > /dev/null && echo escaped > \"$HOME/tea_landlock_escape_probe.txt\"",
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
        assert!(ctx.cwd.join("inside.txt").is_file(), "workspace write must succeed under Landlock: status={:?} stderr={stderr}", out.status);
        assert!(
            ctx.cwd.join("host.txt").is_file() && !std::fs::read_to_string(ctx.cwd.join("host.txt")).unwrap_or_default().is_empty(),
            "read-only files outside the workspace must stay readable: stderr={stderr}"
        );
        assert!(!out.status.success(), "write outside the workspace ($HOME) must fail under Landlock; stderr={stderr}");
        let home = std::env::var("HOME").unwrap_or_default();
        assert!(!home.is_empty(), "HOME must be set for this test");
        assert!(!std::path::Path::new(&home).join("tea_landlock_escape_probe.txt").exists(), "escaped file was created in $HOME despite Landlock");
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn timeout_kills_the_whole_process_tree_via_job_object() {
        let dir = std::env::temp_dir().join(format!("tea_shell_job_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        // The inner command waits ~3 s and then writes `marker.txt`; the outer
        // command keeps running. With a 500 ms timeout the Job Object must kill
        // the grandchild before it can write the marker.
        let cmd = "start /b cmd /C \"ping -n 4 127.0.0.1 >nul & echo leaked > marker.txt\" & ping -n 9 127.0.0.1 >nul";
        let call = ToolCall { id: "c1".into(), name: "shell".into(), arguments: json!({"command": cmd, "timeout_ms": 500}) };
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Timeout, "{}", r.preview);
        tokio::time::sleep(Duration::from_millis(3600)).await;
        assert!(!dir.join("marker.txt").exists(), "grandchild process survived the timeout (process tree was not killed)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reference foreground pipeline (pre-optimization composition) used to
    /// prove `assemble_foreground_output` stays byte-identical.
    fn reference_foreground_output(
        stdout_raw: &[u8],
        stderr_raw: &[u8],
        capture_truncated: bool,
        stdout_bytes: u64,
        stderr_bytes: u64,
    ) -> (String, String, bool, Option<String>) {
        let stdout = redact_secrets(&collapse_carriage_returns(&decode_console_output(stdout_raw)));
        let stderr = redact_secrets(&collapse_carriage_returns(&decode_console_output(stderr_raw)));
        let stderr_head = stderr.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim_end().chars().take(300).collect::<String>());
        let mut combined = String::new();
        combined.push_str(&stdout);
        if !stderr.trim().is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str("[stderr]\n");
            combined.push_str(&stderr);
        }
        if capture_truncated {
            combined.push_str(&format!(
                "\n[foreground capture limit reached: retained at most {} bytes per stream; {} stdout / {} stderr bytes were drained]\n",
                MAX_FOREGROUND_CAPTURE_PER_STREAM, stdout_bytes, stderr_bytes
            ));
        }
        let truncated = truncate_middle(&combined, MAX_INLINE_CHARS);
        (combined, truncated.text, truncated.truncated || capture_truncated, stderr_head)
    }

    #[test]
    fn collapse_and_truncate_fast_paths_match_reference() {
        let samples = [
            "",
            "plain ascii text\nwith lines\n",
            "a\r\nb\r\nc\r\n",
            "10%\r20%\r100%\ndone\n50%\r75%\n",
            "before \r\nboom  \r\n",
            "lone\rcr\rinside\nand trail\r",
            "cr at eof\r",
            "\r",
            "\r\n",
            "\n\n\n",
            "a\r\r\nb\r\r\n",
            "中文\r\n日本語\r\nпрогресс 50%\r100%\r\n",
            "emoji 😀\r\nline\rsecond\r\n",
            "mixed\r\n\rprogress\r\nendd",
        ];
        for s in samples {
            assert_eq!(collapse_carriage_returns_cow(s).as_ref(), collapse_carriage_returns(s).as_str(), "collapse mismatch for {s:?}");
        }
        // Truncation equivalence over short/medium/unicode/many-line inputs and budgets.
        let mut long_lines = String::new();
        for i in 0..400 {
            long_lines.push_str(&format!("line {i:03} content with some words here\n"));
        }
        let one_line = "x".repeat(30_000);
        let unicode = "中文行内容测试abc😀".repeat(500);
        let mixed = format!("{long_lines}{unicode}\r\n{one_line}\n{unicode}");
        for (name, text) in [("lines", &long_lines), ("one", &one_line), ("unicode", &unicode), ("mixed", &mixed), ("short", &"hello".to_string())] {
            for budget in [0usize, 31, 32, 33, 100, 120, 1000, 5000, 12000, 50_000] {
                let got = truncate_middle_fast(text, budget);
                let want = truncate_middle(text, budget);
                assert_eq!(got, want, "truncate mismatch for {name} budget={budget}");
            }
        }
    }

    #[test]
    fn assemble_foreground_output_matches_reference_pipeline() {
        let cases: Vec<(Vec<u8>, Vec<u8>, bool, u64, u64)> = vec![
            (b"hello\n".to_vec(), b"".to_vec(), false, 6, 0),
            (b"".to_vec(), b"warn: something\n".to_vec(), false, 0, 16),
            (b"no newline".to_vec(), b"err line\n".to_vec(), false, 11, 9),
            (b"out\r\nwith crlf\r\n".to_vec(), b"err\r\n".to_vec(), false, 18, 5),
            (b"10%\r20%\r100%\ndone\n".to_vec(), b"".to_vec(), false, 19, 0),
            (b"api_key=sk-abcdef0123456789ABCDEF\nok\n".to_vec(), b"Authorization: Bearer abcdef1234567890\n".to_vec(), false, 40, 37),
            (b"\xff\xfe invalid utf8 bytes \x80".to_vec(), b"ok\n".to_vec(), false, 26, 3),
            (b"line\n".repeat(4000), b"err\n".repeat(50), false, 20_000, 200),
            (b"out\n".repeat(100), b"err\n".to_vec(), true, 2 * 1024 * 1024 + 5, 7),
            (b"progress\rfinal\r\n".repeat(3000), b"e\rf\r\n".to_vec(), false, 100_000, 30),
            (b"x".repeat(40_000), b"y".repeat(40_000), false, 40_000, 40_000),
            (vec![], vec![], false, 0, 0),
        ];
        for (i, (stdout, stderr, cap, sb, eb)) in cases.iter().enumerate() {
            let got = assemble_foreground_output(stdout, stderr, *cap, *sb, *eb);
            let (combined, preview, truncated, stderr_head) = reference_foreground_output(stdout, stderr, *cap, *sb, *eb);
            assert_eq!(got.combined, combined, "case {i} combined mismatch");
            assert_eq!(got.preview, preview, "case {i} preview mismatch");
            assert_eq!(got.truncated, truncated, "case {i} truncated mismatch");
            assert_eq!(got.stderr_head, stderr_head, "case {i} stderr_head mismatch");
        }
    }

    #[test]
    #[ignore = "perf bench: run explicitly"]
    fn perf_bench_shell_phases() {
        use std::hint::black_box;
        use std::time::Instant;
        let line = "stdout: src/module_042/file_017.rs:128:5: warning: unused variable `config_value` in function `handle_request` [warn(unused)]\r\n";
        let mut out = String::new();
        let mut i = 0usize;
        while out.len() < 2 * 1024 * 1024 {
            if i % 20_000 == 0 {
                out.push_str("  env: OPENAI_API_KEY=sk-abcdef0123456789ABCDEF0000 token=Zx9Qw8Er7Ty6Ui5Op4As3Df2\r\n");
            } else {
                out.push_str(line);
            }
            i += 1;
        }
        let bytes = out.into_bytes();
        let time = |name: &str, iters: u32, mut f: Box<dyn FnMut() -> usize>| {
            for _ in 0..2 {
                black_box(f());
            }
            let mut samples = Vec::new();
            for _ in 0..5 {
                let t = Instant::now();
                let mut acc = 0usize;
                for _ in 0..iters {
                    acc = acc.wrapping_add(black_box(f()));
                }
                samples.push(t.elapsed() / iters);
                black_box(acc);
            }
            samples.sort();
            println!("{name:38} median={:?}", samples[samples.len() / 2]);
        };
        time("decode valid utf8 borrow", 5, Box::new(|| decode_console_cow(&bytes).len()));
        time("decode owned (from_utf8+to_string)", 5, Box::new(|| decode_console_output(&bytes).len()));
        let decoded = decode_console_cow(&bytes);
        time("collapse_cr cow", 5, Box::new(|| collapse_carriage_returns_cow(&decoded).len()));
        time("collapse_cr old", 5, Box::new(|| collapse_carriage_returns(&decoded).len()));
        let collapsed = collapse_carriage_returns_cow(&decoded);
        time("redact_secrets_cow (2MB)", 5, Box::new(|| redact_secrets_cow(&collapsed).len()));
        time("redact_secrets (2MB String)", 5, Box::new(|| redact_secrets(&collapsed).len()));
        let red = redact_secrets_cow(&collapsed);
        let mut combined = String::new();
        combined.push_str(&red);
        combined.push_str(red.as_ref());
        time("truncate_middle_fast (4MB)", 5, Box::new(|| truncate_middle_fast(&combined, MAX_INLINE_CHARS).text.len()));
        time("truncate_middle old (4MB)", 5, Box::new(|| truncate_middle(&combined, MAX_INLINE_CHARS).text.len()));
        time("full assemble (4MB)", 5, Box::new(|| assemble_foreground_output(&bytes, &bytes, false, 0, 0).preview.len()));
    }

    #[test]
    #[ignore = "perf bench: run explicitly"]
    fn perf_bench_foreground_output() {
        use std::hint::black_box;
        use std::time::Instant;
        fn make_stream(prefix: &str, bytes: usize, secret_every: usize) -> Vec<u8> {
            let line =
                format!("{prefix}: src/module_042/file_017.rs:128:5: warning: unused variable `config_value` in function `handle_request` [warn(unused)]\r\n");
            let mut out = String::with_capacity(bytes + 512);
            let mut i = 0usize;
            while out.len() < bytes {
                if secret_every > 0 && i % secret_every == 0 {
                    out.push_str(&format!("  env: OPENAI_API_KEY=sk-abcdef0123456789ABCDEF{i:04} token=Zx9Qw8Er7Ty6Ui5Op4As3Df2\r\n"));
                } else {
                    out.push_str(&line);
                }
                i += 1;
            }
            out.into_bytes()
        }
        // 2 MiB stdout + 2 MiB stderr (CRLF build-log style, a few fake secrets).
        let stdout = make_stream("stdout", 2 * 1024 * 1024, 20_000);
        let stderr = make_stream("stderr", 2 * 1024 * 1024, 50_000);
        let first = assemble_foreground_output(&stdout, &stderr, false, 0, 0);
        println!(
            "shell-output 4MB: combined_bytes={} preview_chars={} truncated={} stderr_head_len={}",
            first.combined.len(),
            first.preview.chars().count(),
            first.truncated,
            first.stderr_head.as_deref().map(|s| s.len()).unwrap_or(0)
        );
        let mut samples: Vec<Duration> = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            let r = assemble_foreground_output(black_box(&stdout), black_box(&stderr), false, 0, 0);
            samples.push(t.elapsed());
            black_box(r.combined.len());
        }
        samples.sort();
        let median = samples[samples.len() / 2];
        println!("shell-output 4MB input: median={:.3} ms n={}", median.as_secs_f64() * 1e3, samples.len());

        // Representative small command output (6 KiB stdout + 2 KiB stderr).
        let small_out = make_stream("stdout", 6 * 1024, 0);
        let small_err = make_stream("stderr", 2 * 1024, 0);
        for _ in 0..3 {
            black_box(assemble_foreground_output(&small_out, &small_err, false, 0, 0).combined.len());
        }
        let reps = 50u32;
        let t = Instant::now();
        for _ in 0..reps {
            let r = assemble_foreground_output(black_box(&small_out), black_box(&small_err), false, 0, 0);
            black_box(r.combined.len());
        }
        println!("shell-output 8KB input: median={:.4} ms", t.elapsed().as_secs_f64() * 1e3 / f64::from(reps));
    }

    /// INV-B-07 (Unix): killing a background job / timing out must terminate
    /// the entire process group, not just the direct `sh` child. Not runnable
    /// on Windows hosts (`cfg(unix)`).
    #[cfg(unix)]
    #[tokio::test]
    async fn regression_inv_b07_unix_job_kill_kills_process_group_grandchildren() {
        let dir = std::env::temp_dir().join(format!(
            "tea_shell_unix_pg_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        // The subshell (grandchild) writes a marker after ~0.8 s.
        let call = ToolCall {
            id: "c1".into(),
            name: "shell".into(),
            arguments: json!({"command": "(sleep 0.8; echo leaked > marker.txt) & wait", "background": true}),
        };
        let r = ShellTool::default().execute(&call, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        let job = ctx.jobs.list().into_iter().find(|j| j.command.contains("marker.txt")).expect("background job registered");
        tokio::time::sleep(Duration::from_millis(250)).await;
        job.kill();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while job.state().status.is_running() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!job.state().status.is_running(), "job did not stop after kill");
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!dir.join("marker.txt").exists(), "grandchild survived `job kill` (process group was not killed)");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "shell_props.rs"]
mod props;
