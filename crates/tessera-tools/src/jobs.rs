//! Background shell jobs (Phase 6): `shell` with `background: true` returns a
//! `job_N` id immediately; the `job` tool lists, reads output, waits for or
//! kills running jobs.
//!
//! Design:
//! - A supervisor task owns the child process, reads stdout/stderr into bounded
//!   in-memory buffers (128 KiB per stream; the rest is drained and counted),
//!   enforces the job timeout and cancellation, and publishes state through a
//!   `watch` channel.
//! - The child stays inside its OS sandbox (Windows Job Object); `kill` and
//!   timeout terminate the whole process tree. Killing is flagged first so the
//!   final status is `killed`, not `exited`.
//! - Output is memory-only, redacted (`redact_secrets`) and CR-collapsed when
//!   read; large `output`/`wait` responses are truncated inline and spilled to
//!   an artifact handle.
//! - Jobs live in the session's `ToolCtx.jobs` registry (shared across turns
//!   of one RPC session); they are not persisted across process restarts.

use crate::artifact::ArtifactStore;
use crate::sandbox::ProcessSandbox;
use crate::tool::*;
use crate::truncate::{collapse_carriage_returns, truncate_middle};
use async_trait::async_trait;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tessera_protocol::{redact_secrets, ToolCall, ToolResult, ToolSpec, ToolStatus};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{watch, Notify};
use tokio_util::sync::CancellationToken;

pub const MAX_INLINE_CHARS: usize = 12_000;
/// Captured bytes kept per stream (stdout / stderr); further output is drained
/// and counted but not stored.
pub const MAX_CAPTURE_PER_STREAM: usize = 128 * 1024;
pub const DEFAULT_BG_TIMEOUT_MS: u64 = 600_000;
pub const MAX_BG_TIMEOUT_MS: u64 = 3_600_000;
const MAX_WAIT_MS: u64 = 300_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Exited,
    TimedOut,
    Killed,
    Failed,
}

impl JobStatus {
    pub fn is_running(self) -> bool {
        self == JobStatus::Running
    }
    pub fn as_str(self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Exited => "exited",
            JobStatus::TimedOut => "timed_out",
            JobStatus::Killed => "killed",
            JobStatus::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct JobState {
    pub status: JobStatus,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: Option<u64>,
}

#[derive(Default)]
struct JobOutput {
    stdout: String,
    stderr: String,
    stdout_bytes: usize,
    stderr_bytes: usize,
    truncated: bool,
}

pub struct OutputSnapshot {
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
}

pub struct JobHandle {
    pub id: String,
    pub command: String,
    pub cwd: String,
    pub pid: Option<u32>,
    pub started: Instant,
    state_rx: watch::Receiver<JobState>,
    output: Arc<Mutex<JobOutput>>,
    sandbox: Arc<ProcessSandbox>,
    killed: Arc<AtomicBool>,
    kill_notify: Arc<Notify>,
}

impl JobHandle {
    pub fn state(&self) -> JobState {
        self.state_rx.borrow().clone()
    }

    /// Redacted, CR-collapsed snapshot of captured output so far.
    pub fn snapshot_output(&self) -> OutputSnapshot {
        let (stdout, stderr, truncated, stdout_bytes, stderr_bytes) = {
            let o = self.output.lock().unwrap_or_else(|e| e.into_inner());
            (o.stdout.clone(), o.stderr.clone(), o.truncated, o.stdout_bytes, o.stderr_bytes)
        };
        OutputSnapshot {
            stdout: redact_secrets(&collapse_carriage_returns(&stdout)),
            stderr: redact_secrets(&collapse_carriage_returns(&stderr)),
            truncated,
            stdout_bytes,
            stderr_bytes,
        }
    }

    /// Terminate the whole process tree; the supervisor marks the job `killed`.
    /// The OS sandbox kills the tree where supported (Windows Job Object);
    /// the supervisor is also woken directly so kill works on platforms
    /// without an OS sandbox handle (Linux/macOS: kill the shell/bwrap child).
    pub fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        self.sandbox.terminate();
        self.kill_notify.notify_one();
    }

    /// Wait until the job leaves `running` or `timeout` elapses.
    pub async fn wait(&self, timeout: Duration) -> JobState {
        let mut rx = self.state_rx.clone();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let st = rx.borrow_and_update().clone();
            if !st.status.is_running() {
                return st;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return st;
            }
            match tokio::time::timeout(remaining, rx.changed()).await {
                Ok(Ok(())) => continue,
                Ok(Err(_)) => return rx.borrow().clone(),
                Err(_) => return rx.borrow().clone(),
            }
        }
    }
}

/// Session-scoped registry of background jobs (shared via `ToolCtx.jobs`).
#[derive(Default)]
pub struct JobRegistry {
    jobs: Mutex<Vec<Arc<JobHandle>>>,
    next_id: AtomicU64,
}

impl JobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take ownership of a spawned child and supervise it in the background.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        &self,
        command: String,
        cwd: String,
        pid: Option<u32>,
        mut child: tokio::process::Child,
        sandbox: ProcessSandbox,
        timeout_ms: u64,
        cancel: CancellationToken,
    ) -> Arc<JobHandle> {
        let id = format!("job_{}", self.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        let started = Instant::now();
        let (tx, rx) = watch::channel(JobState {
            status: JobStatus::Running,
            exit_code: None,
            timed_out: false,
            duration_ms: None,
        });
        let output = Arc::new(Mutex::new(JobOutput::default()));
        let sandbox = Arc::new(sandbox);
        let killed = Arc::new(AtomicBool::new(false));
        let kill_notify = Arc::new(Notify::new());
        let notify_for_sup = kill_notify.clone();
        let handle = Arc::new(JobHandle {
            id: id.clone(),
            command,
            cwd,
            pid,
            started,
            state_rx: rx,
            output: output.clone(),
            sandbox: sandbox.clone(),
            killed: killed.clone(),
            kill_notify,
        });
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).push(handle.clone());

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let out_task = output.clone();
        tokio::spawn(async move {
            let out_reader = tokio::spawn(read_loop(stdout, out_task.clone(), true));
            let err_reader = tokio::spawn(read_loop(stderr, out_task, false));
            let mut timed_out = false;
            let mut cancelled = false;
            let mut exit_res: Option<std::io::Result<std::process::ExitStatus>> = None;
            let why = {
                let wait = child.wait();
                tokio::pin!(wait);
                tokio::select! {
                    st = &mut wait => { exit_res = Some(st); 0u8 }
                    _ = tokio::time::sleep(Duration::from_millis(timeout_ms.max(1))) => 1u8,
                    _ = cancel.cancelled() => 2u8,
                    _ = notify_for_sup.notified() => 3u8,
                }
            };
            if why != 0 {
                if why == 1 {
                    timed_out = true;
                } else {
                    cancelled = true;
                }
                sandbox.terminate();
                let _ = child.start_kill();
                exit_res = Some(child.wait().await);
            }
            // Give the readers a moment to drain what is left in the pipes.
            let _ = tokio::time::timeout(Duration::from_millis(500), out_reader).await;
            let _ = tokio::time::timeout(Duration::from_millis(500), err_reader).await;
            let (exit_code, failed) = match exit_res {
                Some(Ok(st)) => (st.code(), false),
                Some(Err(_)) => (None, true),
                None => (None, true),
            };
            let was_killed = killed.load(Ordering::SeqCst);
            let status = if was_killed || cancelled {
                JobStatus::Killed
            } else if timed_out {
                JobStatus::TimedOut
            } else if failed {
                JobStatus::Failed
            } else {
                JobStatus::Exited
            };
            let _ = tx.send(JobState {
                status,
                exit_code: if status == JobStatus::Exited || status == JobStatus::Failed {
                    exit_code
                } else {
                    None
                },
                timed_out,
                duration_ms: Some(started.elapsed().as_millis() as u64),
            });
        });
        handle
    }

    pub fn get(&self, id: &str) -> Option<Arc<JobHandle>> {
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|j| j.id == id)
            .cloned()
    }

    pub fn list(&self) -> Vec<Arc<JobHandle>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Incremental UTF-8 decoder for pipe reads: a multi-byte character (e.g. a
/// Chinese character) can straddle two `read` calls, so keep up to 3 trailing
/// incomplete bytes for the next chunk instead of lossily decoding each chunk
/// independently (which would turn the split character into U+FFFD).
#[derive(Default)]
struct IncrementalUtf8 {
    pending: Vec<u8>,
}

impl IncrementalUtf8 {
    fn push(&mut self, chunk: &[u8]) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        if self.pending.is_empty() {
            if let Ok(s) = std::str::from_utf8(chunk) {
                return s.to_string();
            }
        }
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(chunk);
        let mut out = String::with_capacity(buf.len());
        let mut rest = buf.as_slice();
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    out.push_str(s);
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if let Ok(s) = std::str::from_utf8(&rest[..valid]) {
                        out.push_str(s);
                    }
                    let tail = &rest[valid..];
                    match e.error_len() {
                        Some(bad) => {
                            out.push(char::REPLACEMENT_CHARACTER);
                            rest = &tail[bad..];
                        }
                        None => {
                            self.pending.extend_from_slice(tail);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    fn finish(self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        String::from_utf8_lossy(&self.pending).into_owned()
    }
}

/// Append decoded text to the bounded per-stream capture buffer, counting
/// `raw_bytes` new bytes against the total even when the capture is full.
fn append_captured(output: &Mutex<JobOutput>, is_stdout: bool, chunk: &str, raw_bytes: usize) {
    if let Ok(mut guard) = output.lock() {
        let o = &mut *guard;
        let (text, bytes) = if is_stdout {
            (&mut o.stdout, &mut o.stdout_bytes)
        } else {
            (&mut o.stderr, &mut o.stderr_bytes)
        };
        *bytes += raw_bytes;
        if text.len() < MAX_CAPTURE_PER_STREAM {
            let room = MAX_CAPTURE_PER_STREAM - text.len();
            let mut take = chunk.len().min(room);
            while take > 0 && !chunk.is_char_boundary(take) {
                take -= 1;
            }
            text.push_str(&chunk[..take]);
            if take < chunk.len() {
                o.truncated = true;
            }
        } else {
            o.truncated = true;
        }
    }
}

async fn read_loop<R: AsyncRead + Unpin>(reader: Option<R>, output: Arc<Mutex<JobOutput>>, is_stdout: bool) {
    let Some(mut r) = reader else {
        return;
    };
    let mut buf = [0u8; 8192];
    let mut utf8 = IncrementalUtf8::default();
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let chunk = utf8.push(&buf[..n]);
                append_captured(&output, is_stdout, &chunk, n);
            }
        }
    }
    // Flush a truncated trailing sequence lossily at end-of-stream; its raw
    // bytes were already counted when they were read.
    let tail = utf8.finish();
    if !tail.is_empty() {
        append_captured(&output, is_stdout, &tail, 0);
    }
}

fn fmt_duration(d: Duration) -> String {
    format!("{:.1}s", d.as_secs_f64())
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

fn render_job(call_id: &str, job: &JobHandle, st: &JobState, note: &str, ctx: &ToolCtx) -> ToolResult {
    let snap = job.snapshot_output();
    let mut header = format!(
        "{} status={} exit_code={:?} elapsed={}",
        job.id,
        st.status.as_str(),
        st.exit_code,
        fmt_duration(job.started.elapsed())
    );
    if !note.is_empty() {
        header.push_str(&format!(" ({note})"));
    }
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
    if body.trim().is_empty() {
        body = if st.status.is_running() {
            "(no output yet)".to_string()
        } else {
            "(no output)".to_string()
        };
    }
    let cut = truncate_middle(&body, MAX_INLINE_CHARS);
    let mut text = cut.text;
    let mut handle = None;
    if cut.truncated || snap.truncated {
        let store = ArtifactStore::new(&ctx.artifact_dir);
        if let Ok(h) = store.save(&body) {
            text.push_str(&format!(
                "\n[full captured output saved: handle={h}. Use read_handle to inspect ranges.]"
            ));
            handle = Some(h);
        }
        if snap.truncated {
            text.push_str("\n[capture limit reached: further output was drained but not stored]");
        }
    }
    let preview = format!("{header}\n{text}");
    let mut r = ToolResult::ok(call_id, preview);
    r.exit_code = st.exit_code;
    r.truncated = cut.truncated || snap.truncated;
    r.stdout_handle = handle;
    match st.status {
        JobStatus::Exited if st.exit_code.is_some() && st.exit_code != Some(0) => {
            r.status = ToolStatus::Error;
        }
        JobStatus::Failed | JobStatus::TimedOut => {
            r.status = ToolStatus::Error;
        }
        _ => {}
    }
    r
}

/// `job`: list / output / wait / kill background shell jobs.
pub struct JobTool;

#[async_trait]
impl Tool for JobTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "job".into(),
            description: "Manage background shell jobs started with shell(background=true). Actions: `list` (all jobs with status), `output` (redacted stdout/stderr so far; large output spills to an artifact handle), `wait` (wait up to timeout_ms for the job to finish, default 30000, max 300000, then show its output), `kill` (terminate the whole process tree). Jobs live for the current session only.".into(),
            schema: schema_object(
                json!({
                    "action": {"type": "string", "enum": ["list", "output", "wait", "kill"]},
                    "id": {"type": "string", "description": "job id, e.g. job_1 (required for output/wait/kill)"},
                    "timeout_ms": {"type": "integer", "description": "wait timeout in ms (default 30000, max 300000)"}
                }),
                &["action"],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let action = arg_str(&call.arguments, "action").unwrap_or_else(|| "list".to_string());
        match action.as_str() {
            "list" => {
                let jobs = ctx.jobs.list();
                if jobs.is_empty() {
                    return ToolResult::ok(&call.id, "(no background jobs)");
                }
                let mut lines = Vec::new();
                for j in jobs {
                    let st = j.state();
                    let exit = st
                        .exit_code
                        .map(|c| format!("exit={c}"))
                        .unwrap_or_default();
                    lines.push(format!(
                        "{}  {}  {}  {}  {}",
                        j.id,
                        st.status.as_str(),
                        fmt_duration(j.started.elapsed()),
                        exit,
                        truncate_chars(&j.command, 100)
                    ));
                }
                ToolResult::ok(&call.id, lines.join("\n"))
            }
            "output" | "wait" | "kill" => {
                let Some(id) = arg_str(&call.arguments, "id") else {
                    return missing_arg_error(&call.id, "job", "id");
                };
                let Some(job) = ctx.jobs.get(&id) else {
                    let known: Vec<String> = ctx.jobs.list().iter().map(|j| j.id.clone()).collect();
                    return ToolResult::error(
                        &call.id,
                        format!("unknown job id `{id}` (known jobs: {})", if known.is_empty() { "none".into() } else { known.join(", ") }),
                    );
                };
                match action.as_str() {
                    "kill" => {
                        let before = job.state();
                        if before.status.is_running() {
                            job.kill();
                            let after = job.wait(Duration::from_millis(2000)).await;
                            let note = if after.status.is_running() {
                                "kill sent; process did not exit within 2s"
                            } else {
                                "killed"
                            };
                            render_job(&call.id, &job, &after, note, ctx)
                        } else {
                            render_job(&call.id, &job, &before, "already finished; nothing to kill", ctx)
                        }
                    }
                    "wait" => {
                        let timeout = call
                            .arguments
                            .get("timeout_ms")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(30_000)
                            .clamp(100, MAX_WAIT_MS);
                        let st = job.wait(Duration::from_millis(timeout)).await;
                        let note = if st.status.is_running() {
                            format!("still running after waiting {timeout} ms")
                        } else {
                            "finished".to_string()
                        };
                        render_job(&call.id, &job, &st, &note, ctx)
                    }
                    _ => {
                        let st = job.state();
                        render_job(&call.id, &job, &st, "", ctx)
                    }
                }
            }
            other => ToolResult::error(
                &call.id,
                format!("unknown job action `{other}` (use list | output | wait | kill)"),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::ReadBuf;

    /// AsyncRead that yields the preconfigured byte chunks one poll at a time.
    struct ChunkedReader {
        chunks: Vec<Vec<u8>>,
        idx: usize,
        off: usize,
    }

    impl ChunkedReader {
        fn new(chunks: Vec<Vec<u8>>) -> Self {
            Self { chunks, idx: 0, off: 0 }
        }
    }

    impl AsyncRead for ChunkedReader {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let this = self.get_mut();
            if this.idx >= this.chunks.len() {
                return Poll::Ready(Ok(()));
            }
            let chunk = &this.chunks[this.idx];
            let remaining = &chunk[this.off..];
            let n = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..n]);
            this.off += n;
            if this.off >= this.chunks[this.idx].len() {
                this.idx += 1;
                this.off = 0;
            }
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn read_loop_decodes_multibyte_chars_split_across_reads() {
        let text = "后台任务输出：你好，世界！😀";
        let bytes = text.as_bytes();
        // One byte per read: every 2/3/4-byte character is split across reads.
        let chunks: Vec<Vec<u8>> = bytes.iter().map(|b| vec![*b]).collect();
        let output = Arc::new(Mutex::new(JobOutput::default()));
        read_loop(Some(ChunkedReader::new(chunks)), output.clone(), true).await;
        let o = output.lock().unwrap();
        assert_eq!(o.stdout, text);
        assert!(!o.stdout.contains('\u{FFFD}'));
        assert_eq!(o.stdout_bytes, text.len());
        assert!(!o.truncated);
    }

    #[tokio::test]
    async fn read_loop_flushes_truncated_tail_lossily() {
        let mut chunks: Vec<Vec<u8>> = "ok中".as_bytes().iter().map(|b| vec![*b]).collect();
        chunks.push(vec![0xE4, 0xB8]); // truncated 3-byte sequence at EOF
        let output = Arc::new(Mutex::new(JobOutput::default()));
        read_loop(Some(ChunkedReader::new(chunks)), output.clone(), false).await;
        let o = output.lock().unwrap();
        assert_eq!(o.stderr, "ok中\u{FFFD}");
        assert_eq!(o.stderr_bytes, "ok中".len() + 2);
    }

    #[tokio::test]
    async fn read_loop_splits_stdout_and_stderr() {
        let out_chunks: Vec<Vec<u8>> = "标准输出".as_bytes().chunks(2).map(|c| c.to_vec()).collect();
        let err_chunks: Vec<Vec<u8>> = "错误输出".as_bytes().chunks(2).map(|c| c.to_vec()).collect();
        let output = Arc::new(Mutex::new(JobOutput::default()));
        read_loop(Some(ChunkedReader::new(out_chunks)), output.clone(), true).await;
        read_loop(Some(ChunkedReader::new(err_chunks)), output.clone(), false).await;
        let o = output.lock().unwrap();
        assert_eq!(o.stdout, "标准输出");
        assert_eq!(o.stderr, "错误输出");
    }
}

