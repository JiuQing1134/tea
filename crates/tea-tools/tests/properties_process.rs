//! Process-level property tests for cancellation / process-tree killing:
//! - BUG-030 verify cancellation (and its command runs under the same
//!   process-group/Job-Object supervision as shell)
//! - BUG-031 foreground shell cancellation at random delays kills the tree
//! - BUG-124 background job kill at random delays stops the job promptly
//!
//! Commands are bounded fake sleepers (`ping` on Windows, `sleep` on Unix);
//! every assertion uses generous bounds so the tests do not depend on exact
//! scheduling. Windows kills the whole tree for background jobs via the Job
//! Object; Unix foreground/verify kills the process group, while a plain Unix
//! background job only signals the shell child (documented limitation), so the
//! grandchild marker assertion is Windows-only there.

use proptest::prelude::*;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tea_protocol::{ToolCall, ToolStatus};
use tea_tools::tool::{Tool, ToolCtx};
use tea_tools::{JobStatus, JobTool, ShellTool, VerifyTool};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-prop-proc-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime")
}

/// (startup delay of the tree command's grandchild marker, command writing `marker` after that delay and then sleeping ~30s)
fn tree_command(marker: &str) -> (String, Duration) {
    if cfg!(windows) {
        // ping -n 3 takes about two seconds before `echo leaked > marker` runs.
        let cmd = format!("start /b cmd /C \"ping -n 3 127.0.0.1 >nul & echo leaked > {marker}\" & ping -n 30 127.0.0.1 >nul");
        (cmd, Duration::from_millis(2_050))
    } else {
        let cmd = format!("(sleep 1.2; echo leaked > {marker}) & sleep 30");
        (cmd, Duration::from_millis(1_200))
    }
}

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 2, max_shrink_iters: 64, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn cancel_delay() -> impl Strategy<Value = u64> {
    20u64..=100
}

/// Wait until `since + at` has elapsed, then give the OS a little slack for a
/// leaked grandchild to write its marker.
fn wait_past(since: Instant, at: Duration, slack_ms: u64) {
    let target = at + Duration::from_millis(slack_ms);
    let elapsed = since.elapsed();
    if target > elapsed {
        std::thread::sleep(target - elapsed);
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_031_foreground_cancel_kills_process_tree(delay_ms in cancel_delay()) {
        let dir = TempDir::new("fgcancel");
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let (cmd, marker_at) = tree_command("leaked_fg.txt");
        let cancel = ctx.cancel.clone();
        let cancel_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let cancel_at_thread = cancel_at.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            *cancel_at_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            cancel.cancel();
        });
        let started = Instant::now();
        let call = ToolCall { id: "fg".into(), name: "shell".into(), arguments: json!({"command": cmd, "timeout_ms": 20_000}) };
        let rt = runtime();
        let r = rt.block_on(ShellTool::default().execute(&call, &ctx));
        let returned = Instant::now();
        prop_assert!(r.status.is_error(), "cancelled shell must be an error result: {}", r.preview);
        prop_assert!(r.preview.contains("cancelled"), "preview must report cancellation: {}", r.preview);
        let cancelled_at = cancel_at.lock().unwrap_or_else(|e| e.into_inner()).expect("cancel thread ran");
        let latency = returned.saturating_duration_since(cancelled_at);
        prop_assert!(latency < Duration::from_secs(5), "cancellation took {:?} after cancel (delay={}ms)", latency, delay_ms);
        prop_assert!(started.elapsed() < Duration::from_millis(delay_ms + 6_000), "tool did not return promptly: {:?}", started.elapsed());

        // Neither the child nor its grandchild may survive to write the marker.
        wait_past(started, marker_at, 700);
        prop_assert!(!dir.path.join("leaked_fg.txt").exists(), "grandchild process survived foreground cancellation (delay={}ms)", delay_ms);
    }

    #[test]
    fn prop_bug_030_verify_cancel_stops_command_tree(delay_ms in cancel_delay()) {
        let dir = TempDir::new("verifycancel");
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let (cmd, marker_at) = tree_command("leaked_verify.txt");
        let cancel = ctx.cancel.clone();
        let cancel_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let cancel_at_thread = cancel_at.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            *cancel_at_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            cancel.cancel();
        });
        let started = Instant::now();
        let call = ToolCall { id: "v".into(), name: "verify".into(), arguments: json!({"commands": [cmd], "timeout_secs": 20}) };
        let rt = runtime();
        let r = rt.block_on(VerifyTool.execute(&call, &ctx));
        let returned = Instant::now();
        prop_assert!(r.status.is_error(), "cancelled verify must be an error result: {}", r.preview);
        prop_assert!(r.preview.contains("cancelled"), "preview must report cancellation: {}", r.preview);
        let cancelled_at = cancel_at.lock().unwrap_or_else(|e| e.into_inner()).expect("cancel thread ran");
        let latency = returned.saturating_duration_since(cancelled_at);
        prop_assert!(latency < Duration::from_secs(5), "verify cancel took {:?} after cancel (delay={}ms)", latency, delay_ms);
        prop_assert!(started.elapsed() < Duration::from_millis(delay_ms + 6_000), "verify did not return promptly: {:?}", started.elapsed());

        wait_past(started, marker_at, 700);
        prop_assert!(!dir.path.join("leaked_verify.txt").exists(), "grandchild process survived verify cancellation (delay={}ms)", delay_ms);
    }

    #[test]
    fn prop_bug_124_background_kill_stops_job_at_random_delay(delay_ms in cancel_delay()) {
        let dir = TempDir::new("bgkill");
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        // Plain long-running sleep for the kill-status part (cheap to start,
        // deterministic to kill), plus a grandchild marker command (Windows Job
        // Object must take the whole tree down).
        let (cmd, marker_at) = tree_command("leaked_bg.txt");
        let rt = runtime();
        let started = Instant::now();
        let shell_call = ToolCall { id: "bg".into(), name: "shell".into(), arguments: json!({"command": cmd, "background": true, "timeout_ms": 600_000}) };
        let r = rt.block_on(ShellTool::default().execute(&shell_call, &ctx));
        prop_assert_eq!(r.status, ToolStatus::Ok, "background spawn failed: {}", r.preview);
        let jobs = ctx.jobs.list();
        prop_assert_eq!(jobs.len(), 1, "expected one background job");
        let jid = jobs[0].id.clone();
        prop_assert_eq!(jobs[0].state().status, JobStatus::Running);

        std::thread::sleep(Duration::from_millis(delay_ms));
        let kill_call = ToolCall { id: "k".into(), name: "job".into(), arguments: json!({"action": "kill", "id": jid}) };
        let kill_started = Instant::now();
        let kr = rt.block_on(JobTool.execute(&kill_call, &ctx));
        prop_assert!(kr.preview.contains("status=killed"), "kill result must report status=killed: {}", kr.preview);
        prop_assert!(kill_started.elapsed() < Duration::from_secs(5), "job kill took {:?}", kill_started.elapsed());
        prop_assert_eq!(ctx.jobs.get(&jid).unwrap().state().status, JobStatus::Killed);

        if cfg!(windows) {
            // Windows Job Object terminates the whole process tree.
            wait_past(started, marker_at, 700);
            prop_assert!(!dir.path.join("leaked_bg.txt").exists(), "grandchild survived background job kill (delay={}ms)", delay_ms);
        }
    }
}
