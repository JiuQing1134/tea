//! Waiting for a child process: its output up to a size limit, a time limit,
//! and stopping everything it has started.

use crate::output::{HeadTail, Printed};
use crate::sandbox::ProcessSandbox;
use crate::shell::decode_console_output;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub struct Finished {
    /// `None` when the child was stopped, or killed by a signal.
    pub exit_code: Option<i32>,
    pub stdout: HeadTail,
    pub stderr: HeadTail,
    pub timed_out: bool,
    pub cancelled: bool,
    pub duration_ms: u64,
}

impl Finished {
    pub fn printed(&self) -> Printed {
        Printed::new(&self.stdout, &self.stderr, self.stdout.total() + self.stderr.total(), decode_console_output)
    }
}

/// Start `cmd` with both output pipes, so that it can be stopped together with
/// everything it starts: in a Windows Job Object, or as the leader of its own
/// process group.
pub fn spawn(cmd: &mut Command) -> std::io::Result<(Child, ProcessSandbox)> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let child = cmd.spawn()?;
    let sandbox = ProcessSandbox::attach(&child);
    Ok((child, sandbox))
}

/// Wait for a child from [`spawn`] and keep up to `limit` bytes of each output
/// stream, from its beginning and its end. Both are read to the end, so that
/// the child never blocks on them.
pub async fn wait(mut child: Child, sandbox: ProcessSandbox, timeout_ms: u64, limit: usize, cancel: &CancellationToken) -> Finished {
    let started = Instant::now();
    let stdout = Capture::start(child.stdout.take(), limit);
    let stderr = Capture::start(child.stderr.take(), limit);

    let (mut timed_out, mut cancelled) = (false, false);
    #[cfg(unix)]
    let mut group = GroupGuard(child.id());
    let status = tokio::select! {
        biased;
        _ = cancel.cancelled() => { cancelled = true; None }
        _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => { timed_out = true; None }
        status = child.wait() => status.ok(),
    };
    if status.is_none() {
        stop_tree(&mut child, &sandbox).await;
    }
    #[cfg(unix)]
    group.0.take();

    Finished {
        exit_code: status.and_then(|s| s.code()),
        stdout: stdout.finish().await,
        stderr: stderr.finish().await,
        timed_out,
        cancelled,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

/// Stops the process group when nobody waits for the child any more, for
/// example because its step ran out of time. Windows does the same when the
/// Job Object is closed.
#[cfg(unix)]
struct GroupGuard(Option<u32>);

#[cfg(unix)]
impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            tea_runner::launch::kill_group(pid);
        }
    }
}

async fn stop_tree(child: &mut Child, sandbox: &ProcessSandbox) {
    sandbox.terminate();
    if let Some(pid) = child.id().filter(|_| !sandbox.active()) {
        #[cfg(windows)]
        let _ = Command::new("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status().await;
        #[cfg(unix)]
        kill_group_tree(pid).await;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
}

/// Kill the process group led by `pid` (see [`spawn`]) in a few short rounds.
/// A single signal can miss a child that is being forked at that exact
/// instant (seen on macOS: cancelling a `verify` command while `sh -c` was
/// forking its background subshell let the subshell survive the first
/// SIGKILL). Once a round lands no surviving member can fork again, so the
/// spaced repeats also reach the generations that were in flight.
/// Call while the leader is not yet reaped, so its id (the group id) stays
/// reserved.
#[cfg(unix)]
pub(crate) async fn kill_group_tree(pid: u32) {
    for round in 0..3 {
        tea_runner::launch::kill_group(pid);
        if round < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Reads a pipe in the background.
struct Capture {
    captured: Arc<Mutex<HeadTail>>,
    reader: JoinHandle<()>,
}

impl Capture {
    fn start<R: AsyncRead + Unpin + Send + 'static>(pipe: Option<R>, limit: usize) -> Self {
        let captured = Arc::new(Mutex::new(HeadTail::new(limit)));
        let sink = captured.clone();
        let reader = tokio::spawn(async move {
            let Some(mut pipe) = pipe else { return };
            let mut buf = [0u8; 8192];
            while let Ok(n @ 1..) = pipe.read(&mut buf).await {
                sink.lock().unwrap_or_else(|e| e.into_inner()).push(&buf[..n]);
            }
        });
        Self { captured, reader }
    }

    /// Call this when the child has exited. A pipe normally closes at once, but
    /// a background process that the child left behind can keep it open; then
    /// what has been read so far counts.
    async fn finish(mut self) -> HeadTail {
        if tokio::time::timeout(Duration::from_secs(1), &mut self.reader).await.is_err() {
            self.reader.abort();
        }
        std::mem::replace(&mut *self.captured.lock().unwrap_or_else(|e| e.into_inner()), HeadTail::new(0))
    }
}
