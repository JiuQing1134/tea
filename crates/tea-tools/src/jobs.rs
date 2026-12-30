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
use tea_protocol::{redact_secrets, ToolCall, ToolResult, ToolSpec, ToolStatus};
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
        let (tx, rx) = watch::channel(JobState { status: JobStatus::Running, exit_code: None, timed_out: false, duration_ms: None });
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
                // POSIX: shell children are spawned in their own process group
                // (`process_group(0)`, pgid == pid). Kill the whole group while
                // the child is still unreaped so grandchildren (`sh -c "sleep
                // 1000 & ..."`, background jobs) cannot outlive the timeout,
                // cancel or `job kill`. `Child::start_kill` alone signals only
                // the direct child.
                #[cfg(unix)]
                if let Some(pid) = pid {
                    kill_process_group(pid);
                }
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
                exit_code: if status == JobStatus::Exited || status == JobStatus::Failed { exit_code } else { None },
                timed_out,
                duration_ms: Some(started.elapsed().as_millis() as u64),
            });
        });
        handle
    }

    pub fn get(&self, id: &str) -> Option<Arc<JobHandle>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|j| j.id == id).cloned()
    }

    pub fn list(&self) -> Vec<Arc<JobHandle>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Forget a finished job. Used by `shell` when a foreground command that
    /// was run through the job supervisor completes within its step timeout,
    /// so it is reported once as a normal foreground result and does not show
    /// up as a completed background job afterwards. Never call this for a
    /// still-running job.
    pub fn remove(&self, id: &str) {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).retain(|j| j.id != id);
    }
}

/// Send `SIGKILL` to the process group led by `pid` (POSIX). The caller must
/// ensure the child has not been reaped yet so the pid/pgid cannot have been
/// recycled.
#[cfg(unix)]
fn kill_process_group(pid: u32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    if let Ok(p) = i32::try_from(pid) {
        // SAFETY: plain libc syscall; killing a non-existent group is a harmless error.
        unsafe {
            let _ = kill(-p, SIGKILL);
        }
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

/// Length in bytes of the UTF-8 sequence starting with `lead`, if `lead` can
/// start one (0x80..=0xC1 and 0xF5..=0xFF never do).
#[cfg(windows)]
fn utf8_seq_len(lead: u8) -> Option<usize> {
    match lead {
        0xC2..=0xDF => Some(2),
        0xE0..=0xEF => Some(3),
        0xF0..=0xF4 => Some(4),
        _ => None,
    }
}

#[cfg(windows)]
enum Probe {
    /// Not enough bytes yet; a continuation byte could still complete a valid
    /// UTF-8 sequence.
    Incomplete,
    /// The stream starts with a valid, unambiguous UTF-8 sequence.
    Utf8,
    /// The stream should be decoded with the legacy console code page.
    Legacy,
}

/// Classify the first non-ASCII bytes of a stream when the active console code
/// page is a legacy Windows code page.
///
/// A 3- or 4-byte UTF-8 sequence is accepted as UTF-8: GBK/CP936 text (lead
/// 0x81–0xFE, trail 0x40–0xFE) practically never lines up as a valid 3/4-byte
/// UTF-8 sequence because the next GBK lead byte is not a UTF-8 continuation
/// byte. A 2-byte UTF-8 sequence is ambiguous — GBK `一` (D2 BB) is also valid
/// UTF-8 (U+04BB) — so the legacy console code page wins there, matching what
/// `cmd.exe` built-ins emit. Invalid UTF-8 also selects the legacy code page.
#[cfg(windows)]
fn probe_utf8(bytes: &[u8]) -> Probe {
    debug_assert!(!bytes.is_empty() && bytes[0] >= 0x80);
    let Some(len) = utf8_seq_len(bytes[0]) else {
        return Probe::Legacy;
    };
    let avail = bytes.len().min(len);
    for idx in 1..avail {
        let b = bytes[idx];
        let ok = if idx == 1 {
            match bytes[0] {
                0xE0 => (0xA0..=0xBF).contains(&b),
                0xED => (0x80..=0x9F).contains(&b),
                0xF0 => (0x90..=0xBF).contains(&b),
                0xF4 => (0x80..=0x8F).contains(&b),
                _ => (0x80..=0xBF).contains(&b),
            }
        } else {
            (0x80..=0xBF).contains(&b)
        };
        if !ok {
            return Probe::Legacy;
        }
    }
    if bytes.len() < len {
        Probe::Incomplete
    } else if len == 2 {
        // Ambiguous with a legacy DBCS character; the caller only probes when
        // the active code page is not 65001, so prefer the legacy code page.
        Probe::Legacy
    } else {
        Probe::Utf8
    }
}

/// DBCS code pages whose double-byte characters can straddle two pipe reads
/// (CP932 Shift-JIS, CP936 GBK, CP949, CP950, CP1361 Johab).
#[cfg(windows)]
const DBCS_CODEPAGES: &[u32] = &[932, 936, 949, 950, 1361];

/// Lead-byte range for the DBCS code pages above (a superset for CP932/CP1361;
/// over-buffering an undefined byte until the next read is harmless).
#[cfg(windows)]
fn is_dbcs_lead(b: u8) -> bool {
    (0x81..=0xFE).contains(&b)
}

/// Index of a trailing unpaired DBCS lead byte in `buf`, if any.
#[cfg(windows)]
fn trailing_lead_index(buf: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < buf.len() {
        if is_dbcs_lead(buf[i]) {
            if i + 1 >= buf.len() {
                return Some(i);
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    None
}

/// Incremental decoder for Windows legacy (OEM/console) code pages.
///
/// For DBCS code pages (CP936/GBK, CP932, CP949, CP950, …) a trailing lead
/// byte is held back until the next chunk arrives so a double-byte character
/// split across reads is not mangled. Complete bytes are converted with
/// `MultiByteToWideChar`; when the API fails or yields replacement / Private
/// Use Area code points (see [`crate::shell::looks_misdecoded`]) the affected
/// bytes fall back to lossy UTF-8, matching `decode_console_output`.
#[cfg(windows)]
struct IncrementalDbcs {
    codepage: u32,
    dbcs: bool,
    pending: Vec<u8>,
}

#[cfg(windows)]
impl IncrementalDbcs {
    fn new(codepage: u32) -> Self {
        Self { codepage, dbcs: DBCS_CODEPAGES.contains(&codepage), pending: Vec::new() }
    }

    fn push(&mut self, chunk: &[u8]) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(chunk);
        if self.dbcs {
            if let Some(cut) = trailing_lead_index(&buf) {
                self.pending = buf[cut..].to_vec();
                buf.truncate(cut);
            }
        }
        self.decode_complete(&buf)
    }

    fn decode_complete(&self, buf: &[u8]) -> String {
        if buf.is_empty() {
            return String::new();
        }
        if let Some(text) = crate::shell::decode_with_codepage(buf, self.codepage) {
            if !crate::shell::looks_misdecoded(&text) {
                return text;
            }
        }
        self.decode_units_lossy(buf)
    }

    /// Fallback for a buffer the code page could not cleanly decode: decode one
    /// character at a time so valid neighbours survive and bad bytes become
    /// U+FFFD (never Private Use Area code points).
    fn decode_units_lossy(&self, buf: &[u8]) -> String {
        let mut out = String::new();
        let mut i = 0;
        while i < buf.len() {
            let width = if self.dbcs && is_dbcs_lead(buf[i]) && i + 1 < buf.len() { 2 } else { 1 };
            let unit = &buf[i..i + width];
            match crate::shell::decode_with_codepage(unit, self.codepage) {
                Some(text) if !crate::shell::looks_misdecoded(&text) => out.push_str(&text),
                _ => out.push_str(&String::from_utf8_lossy(unit)),
            }
            i += width;
        }
        out
    }

    fn finish(self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        // A lone trailing lead byte at end of stream is incomplete; keep the
        // existing lossy fallback.
        String::from_utf8_lossy(&self.pending).into_owned()
    }
}

/// Active code page for child console output: the console output code page
/// when attached to a console, else the OEM code page (e.g. 936 on Chinese
/// Windows). 65001 means UTF-8.
#[cfg(windows)]
fn active_console_codepage() -> u32 {
    crate::shell::windows_console_codepages().into_iter().find(|&cp| cp != 0).unwrap_or(65001)
}

/// Incremental decoder for a background job's stdout/stderr pipe.
///
/// Non-Windows (and Windows consoles already on code page 65001) decode UTF-8
/// incrementally, exactly as before. On Windows with a legacy console/OEM code
/// page (e.g. CP936 / GBK on Chinese systems) `cmd.exe` built-ins and console
/// programs keep writing that code page when stdout is a pipe, so the stream is
/// decoded incrementally in that code page while still accepting streams whose
/// first non-ASCII bytes are clearly UTF-8 (see [`probe_utf8`]).
///
/// Note: prefixing the shell command with `chcp 65001` does not help here —
/// `cmd.exe` snapshots the console code page at startup, so built-ins such as
/// `echo` keep emitting the original code page (and `chcp` would also mutate
/// the shared console code page for every other process).
struct IncrementalConsoleDecoder {
    #[cfg(windows)]
    codepage: u32,
    mode: DecoderMode,
}

enum DecoderMode {
    Utf8(IncrementalUtf8),
    #[cfg(windows)]
    Undecided {
        pending: Vec<u8>,
    },
    #[cfg(windows)]
    Legacy(IncrementalDbcs),
}

#[cfg(windows)]
impl IncrementalConsoleDecoder {
    fn new() -> Self {
        let codepage = active_console_codepage();
        let mode = if codepage == 65001 { DecoderMode::Utf8(IncrementalUtf8::default()) } else { DecoderMode::Undecided { pending: Vec::new() } };
        Self { codepage, mode }
    }

    fn push(&mut self, chunk: &[u8]) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        match &mut self.mode {
            DecoderMode::Utf8(d) => return d.push(chunk),
            DecoderMode::Legacy(d) => return d.push(chunk),
            DecoderMode::Undecided { pending } => pending.extend_from_slice(chunk),
        }
        self.resolve_undecided(false)
    }

    /// Decide between UTF-8 and the console code page once the first non-ASCII
    /// bytes are known, then replay the buffered bytes through that decoder.
    /// ASCII prefixes are emitted immediately because they mean the same in
    /// every code page.
    fn resolve_undecided(&mut self, eof: bool) -> String {
        let mut pending = match std::mem::replace(&mut self.mode, DecoderMode::Utf8(IncrementalUtf8::default())) {
            DecoderMode::Undecided { pending } => pending,
            other => {
                self.mode = other;
                return String::new();
            }
        };
        let mut out = String::new();
        let ascii_end = pending.iter().position(|&b| b >= 0x80).unwrap_or(pending.len());
        if ascii_end > 0 {
            out.push_str(&String::from_utf8_lossy(&pending[..ascii_end]));
            pending.drain(..ascii_end);
        }
        if pending.is_empty() {
            self.mode = DecoderMode::Undecided { pending };
            return out;
        }
        let probe = match probe_utf8(&pending) {
            // A truncated UTF-8 sequence at end of stream keeps the old lossy
            // U+FFFD behaviour.
            Probe::Incomplete if eof => Probe::Utf8,
            other => other,
        };
        match probe {
            Probe::Incomplete => {
                self.mode = DecoderMode::Undecided { pending };
            }
            Probe::Utf8 => {
                let mut d = IncrementalUtf8::default();
                out.push_str(&d.push(&pending));
                self.mode = DecoderMode::Utf8(d);
            }
            Probe::Legacy => {
                let mut d = IncrementalDbcs::new(self.codepage);
                out.push_str(&d.push(&pending));
                self.mode = DecoderMode::Legacy(d);
            }
        }
        out
    }

    fn finish(mut self) -> String {
        let mut out = String::new();
        if matches!(self.mode, DecoderMode::Undecided { .. }) {
            out.push_str(&self.resolve_undecided(true));
        }
        let tail = match self.mode {
            DecoderMode::Utf8(d) => d.finish(),
            DecoderMode::Legacy(d) => d.finish(),
            DecoderMode::Undecided { .. } => String::new(),
        };
        out.push_str(&tail);
        out
    }
}

#[cfg(not(windows))]
impl IncrementalConsoleDecoder {
    fn new() -> Self {
        Self { mode: DecoderMode::Utf8(IncrementalUtf8::default()) }
    }

    fn push(&mut self, chunk: &[u8]) -> String {
        match &mut self.mode {
            DecoderMode::Utf8(d) => d.push(chunk),
        }
    }

    fn finish(self) -> String {
        match self.mode {
            DecoderMode::Utf8(d) => d.finish(),
        }
    }
}

/// Append decoded text to the bounded per-stream capture buffer, counting
/// `raw_bytes` new bytes against the total even when the capture is full.
fn append_captured(output: &Mutex<JobOutput>, is_stdout: bool, chunk: &str, raw_bytes: usize) {
    if let Ok(mut guard) = output.lock() {
        let o = &mut *guard;
        let (text, bytes) = if is_stdout { (&mut o.stdout, &mut o.stdout_bytes) } else { (&mut o.stderr, &mut o.stderr_bytes) };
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
    let mut decoder = IncrementalConsoleDecoder::new();
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let chunk = decoder.push(&buf[..n]);
                append_captured(&output, is_stdout, &chunk, n);
            }
        }
    }
    // Flush a truncated trailing sequence lossily at end-of-stream; its raw
    // bytes were already counted when they were read.
    let tail = decoder.finish();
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
    let mut header = format!("{} status={} exit_code={:?} elapsed={}", job.id, st.status.as_str(), st.exit_code, fmt_duration(job.started.elapsed()));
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
        body = if st.status.is_running() { "(no output yet)".to_string() } else { "(no output)".to_string() };
    }
    let cut = truncate_middle(&body, MAX_INLINE_CHARS);
    let mut text = cut.text;
    let mut handle = None;
    if cut.truncated || snap.truncated {
        let store = ArtifactStore::new(&ctx.artifact_dir);
        if let Ok(h) = store.save(&body) {
            text.push_str(&format!("\n[full captured output saved: handle={h}. Use read_handle to inspect ranges.]"));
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
                    let exit = st.exit_code.map(|c| format!("exit={c}")).unwrap_or_default();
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
                            let note = if after.status.is_running() { "kill sent; process did not exit within 2s" } else { "killed" };
                            render_job(&call.id, &job, &after, note, ctx)
                        } else {
                            render_job(&call.id, &job, &before, "already finished; nothing to kill", ctx)
                        }
                    }
                    "wait" => {
                        let timeout = call.arguments.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(30_000).clamp(100, MAX_WAIT_MS);
                        let st = job.wait(Duration::from_millis(timeout)).await;
                        let note = if st.status.is_running() { format!("still running after waiting {timeout} ms") } else { "finished".to_string() };
                        render_job(&call.id, &job, &st, &note, ctx)
                    }
                    _ => {
                        let st = job.state();
                        render_job(&call.id, &job, &st, "", ctx)
                    }
                }
            }
            other => ToolResult::error(&call.id, format!("unknown job action `{other}` (use list | output | wait | kill)")),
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
        fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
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

    async fn read_stdout_chunks(chunks: Vec<Vec<u8>>) -> (String, usize, bool) {
        let output = Arc::new(Mutex::new(JobOutput::default()));
        read_loop(Some(ChunkedReader::new(chunks)), output.clone(), true).await;
        let o = output.lock().unwrap();
        (o.stdout.clone(), o.stdout_bytes, o.truncated)
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn read_loop_decodes_gbk_console_bytes_across_chunk_boundaries() {
        if super::active_console_codepage() != 936 {
            eprintln!("skipping: active console code page is not CP936 (GBK)");
            return;
        }
        // "中文测试" in GBK / CP936 — what `cmd.exe` built-ins write to a pipe.
        let gbk = vec![0xD6u8, 0xD0, 0xCE, 0xC4, 0xB2, 0xE2, 0xCA, 0xD4];
        for size in [1usize, 2, 3, 5, 8] {
            let chunks: Vec<Vec<u8>> = gbk.chunks(size).map(|c| c.to_vec()).collect();
            let (text, bytes, truncated) = read_stdout_chunks(chunks).await;
            assert_eq!(text, "中文测试", "chunk size {size}");
            assert!(!text.contains('\u{FFFD}'), "chunk size {size}");
            assert_eq!(bytes, gbk.len(), "raw byte accounting, chunk size {size}");
            assert!(!truncated);
        }
        // Mixed ASCII + GBK, starting with the ambiguous pair "一" (D2 BB),
        // which is also valid 2-byte UTF-8 but must decode with the console
        // code page. One byte per read splits every double-byte character.
        let mut mixed = b"echo: ".to_vec();
        mixed.extend_from_slice(&[0xD2, 0xBB]); // 一
        mixed.extend_from_slice(&gbk);
        mixed.extend_from_slice(b" ok\r\n");
        let chunks: Vec<Vec<u8>> = mixed.iter().map(|b| vec![*b]).collect();
        let (text, bytes, truncated) = read_stdout_chunks(chunks).await;
        assert_eq!(text, "echo: 一中文测试 ok\r\n");
        assert_eq!(bytes, mixed.len());
        assert!(!truncated);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn read_loop_gbk_fallback_never_emits_pua_on_invalid_bytes() {
        if super::active_console_codepage() != 936 {
            eprintln!("skipping: active console code page is not CP936 (GBK)");
            return;
        }
        // "中" is valid GBK; the two 0xFF bytes are undefined in CP936 and
        // would map to U+F8F5 without the fallback.
        let chunks = vec![vec![0xD6, 0xD0, 0xFF, 0xFF]];
        let (text, bytes, _) = read_stdout_chunks(chunks).await;
        assert_eq!(text, "中\u{FFFD}\u{FFFD}");
        assert!(!text.contains('\u{F8F5}'));
        assert!(!text.chars().any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)));
        assert_eq!(bytes, 4);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn read_loop_utf8_only_on_unix() {
        let chunks: Vec<Vec<u8>> = "后台任务：中文测试".as_bytes().chunks(3).map(|c| c.to_vec()).collect();
        let (text, bytes, truncated) = read_stdout_chunks(chunks).await;
        assert_eq!(text, "后台任务：中文测试");
        assert_eq!(bytes, "后台任务：中文测试".len());
        assert!(!truncated);
    }

    /// INV-B-43: stream capture is bounded by MAX_CAPTURE_PER_STREAM while the
    /// raw byte accounting still counts every byte drained.
    #[tokio::test]
    async fn inv_b43_capture_is_bounded_and_byte_accounting_exact() {
        let data = vec![b'x'; MAX_CAPTURE_PER_STREAM + 1234];
        let chunks: Vec<Vec<u8>> = data.chunks(4096).map(|c| c.to_vec()).collect();
        let output = Arc::new(Mutex::new(JobOutput::default()));
        read_loop(Some(ChunkedReader::new(chunks)), output.clone(), true).await;
        let o = output.lock().unwrap();
        assert!(o.truncated, "overflowing the capture buffer must set truncated");
        assert_eq!(o.stdout.len(), MAX_CAPTURE_PER_STREAM);
        assert_eq!(o.stdout_bytes, data.len(), "raw byte counter counts drained bytes, not retained bytes");
        assert!(!o.stderr.contains('x'));
    }

    /// INV-B-43: incremental UTF-8 decoding is split-invariant — feeding any
    /// valid UTF-8 stream in arbitrary byte-sized chunks yields the exact text
    /// (no U+FFFD); arbitrary bytes never panic and always produce valid UTF-8.
    mod inv_b43_props {
        use super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            #[test]
            fn prop_inv_b43_incremental_utf8_split_invariant(
                text in ".*",
                splits in prop::collection::vec(1usize..8, 0..8),
            ) {
                let bytes = text.as_bytes();
                let mut pos = 0usize;
                let mut si = 0usize;
                let mut dec = IncrementalUtf8::default();
                let mut out = String::new();
                while pos < bytes.len() {
                    let step = splits.get(si).copied().unwrap_or(3);
                    si += 1;
                    let end = (pos + step).min(bytes.len());
                    out.push_str(&dec.push(&bytes[pos..end]));
                    pos = end;
                }
                out.push_str(&dec.finish());
                prop_assert_eq!(out, text);
            }

            #[test]
            fn prop_inv_b43_incremental_utf8_arbitrary_bytes_never_panic(
                data in prop::collection::vec(any::<u8>(), 0..96),
                chunk in 1usize..9,
            ) {
                let mut dec = IncrementalUtf8::default();
                let mut out = String::new();
                for c in data.chunks(chunk) {
                    out.push_str(&dec.push(c));
                }
                out.push_str(&dec.finish());
                // Every input byte yields at most one output char (replacement
                // chars are single-char), so output is bounded and valid UTF-8.
                prop_assert!(out.chars().count() <= data.len() + 1, "{} chars from {} bytes", out.chars().count(), data.len());
            }
        }
    }
}

#[cfg(test)]
#[path = "jobs_props.rs"]
mod props;
