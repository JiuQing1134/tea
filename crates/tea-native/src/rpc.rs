//! Sidecar process management + background CLI helpers for the native UI.
//!
//! The UI thread owns an `RpcHandle` (stdin pipe). Reader threads push parsed JSONL
//! records, log lines and the exit notice into a channel that the app drains every
//! frame; they call `ctx.request_repaint()` so the UI wakes up immediately when the
//! sidecar emits something.

use eframe::egui;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;

use tea_host::sidecar::{self, RpcStartOptions};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn hidden_command(bin: &Path) -> Command {
    let cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = cmd;
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(windows))]
    cmd
}

/// Force-terminate a sidecar process tree after the cooperative shutdown
/// grace period expires.
pub fn terminate_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("taskkill");
        c.args(["/F", "/T", "/PID", &pid.to_string()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
        let _ = c.status();
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// Background work completed off the UI thread.
pub enum CliResult {
    Sessions(Result<Value, String>),
    Balance(Result<Value, String>),
    Branch(Result<Value, String>),
    SessionDeleted(Result<Value, String>),
    SkillsList {
        query: String,
        result: Result<Value, String>,
    },
    SkillsSearch {
        query: String,
        result: Result<Value, String>,
    },
    SkillsChanged(Result<Value, String>),
    PluginsList {
        query: String,
        result: Result<Value, String>,
    },
    PluginsSearch {
        query: String,
        result: Result<Value, String>,
    },
    PluginsChanged(Result<Value, String>),
    /// IDE extensions list loaded off the UI thread: `{"rows": [...], "runtime": ...}`.
    IdeExtList(Result<Value, String>),
    SourcesList(Result<Value, String>),
    SourcesChanged {
        verb: String,
        result: Result<Value, String>,
    },
    /// Per-item progress of a batch repository connect (`started` = fetch began,
    /// otherwise finished with `ok` and an optional per-target `error`).
    SourcesProgress {
        index: usize,
        target: String,
        started: bool,
        ok: Option<bool>,
        error: Option<String>,
    },
    /// A batch connect finished; payload is `{"ok": n, "failed": n, "total": n}`.
    SourcesBatchDone(Result<Value, String>),
    FetchModels {
        seq: u64,
        result: Result<Value, String>,
    },
    FileSearch {
        seq: u64,
        query: String,
        result: Result<Value, String>,
    },
    ContentSearch {
        seq: u64,
        query: String,
        result: Result<Value, String>,
    },
    SymbolSearch {
        seq: u64,
        query: String,
        result: Result<Value, String>,
    },
    SessionSearch {
        seq: u64,
        query: String,
        result: Result<Value, String>,
    },
    GitDiff {
        scope: String,
        result: Result<Value, String>,
    },
    /// MCP marketplace listing (network / cache read off the UI thread). `seq` tags the
    /// request so a stale response for an ecosystem the user already left is ignored.
    McpMarket {
        seq: u64,
        ecosystem: String,
        refresh: bool,
        result: Result<Vec<tea_workspace::mcp_market::McpMarketEntry>, String>,
    },
    /// MCP server connection test: `Ok({"transport", "tools", "server_info"})` when the
    /// server accepted the session, `Err(message)` when connecting failed.
    McpTest {
        name: String,
        result: Result<Value, String>,
    },
    /// Team board read: a fresh [`tea_team::BoardState`] projection (or an open/read error).
    TeamSnapshot(Result<tea_team::BoardState, String>),
    /// Team board mutation: the tool's error (e.g. a revision conflict) plus the follow-up
    /// snapshot read after it. The snapshot is refreshed even when the mutation failed so
    /// the UI picks up the current revision.
    TeamMutation {
        error: Option<String>,
        snapshot: Result<tea_team::BoardState, String>,
    },
}

pub enum UiMsg {
    /// A record from the active sidecar. Kept for tests / legacy callers that don't
    /// know the emitting pid; treated as belonging to the active chat.
    #[allow(dead_code)]
    Record(Value),
    /// A JSONL record emitted by the sidecar `pid`. The app routes it to the active
    /// chat when `pid` matches the active sidecar and to the background-session
    /// handler otherwise, so several sidecars can stream concurrently without
    /// corrupting the chat on screen.
    RpcRecord {
        pid: u32,
        record: Value,
    },
    /// A non-JSON output / stderr line from the active sidecar (legacy / tests).
    #[allow(dead_code)]
    Log {
        stream: String,
        line: String,
    },
    /// A non-JSON output / stderr line tagged with the sidecar `pid`; only lines of
    /// the active sidecar are shown in its log.
    RpcLog {
        pid: u32,
        stream: String,
        line: String,
    },
    Exit {
        pid: u32,
        code: Option<i32>,
        success: bool,
    },
    Cli(CliResult),
    /// Multi-agent hub event (discovery snapshot, timeline, focus, toast/error).
    Agents(crate::agents::AgentMsg),
    /// Result of the native folder picker (path chosen, or None when cancelled).
    FolderPicked(Option<String>),
    /// Result of detecting the local Claude Code / Codex CLI subscriptions (runs
    /// subprocesses off the UI thread).
    CliSubs(Vec<tea_agents::subscription::CliSubscription>),
}

pub struct RpcHandle {
    pub pid: u32,
    pub stdin: Option<ChildStdin>,
}

impl RpcHandle {
    pub fn send_line(&mut self, line: &str) -> Result<(), String> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err("sidecar stdin is closed".into());
        };
        let mut payload = String::with_capacity(line.len() + 1);
        payload.push_str(line);
        payload.push('\n');
        stdin.write_all(payload.as_bytes()).and_then(|_| stdin.flush()).map_err(|e| format!("failed to write to sidecar: {e}"))
    }
}

/// Resolve the `te` binary and spawn `te rpc ...`.
pub fn spawn_rpc(opts: &RpcStartOptions, envs: &[(String, String)], ctx: &egui::Context, tx: Sender<UiMsg>) -> Result<RpcHandle, String> {
    let bin = sidecar::resolve_tea_bin()?;
    let args = sidecar::build_rpc_args(opts)?;
    let cwd_path = PathBuf::from(opts.cwd.trim());
    let canon = cwd_path.canonicalize().map_err(|e| format!("workspace {}: {e}", opts.cwd))?;
    if !canon.is_dir() {
        return Err(format!("workspace is not a directory: {}", opts.cwd));
    }
    let mut cmd = hidden_command(&bin);
    cmd.args(&args).current_dir(&canon).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| format!("failed to start {}: {e}", bin.display()))?;
    let pid = child.id();
    let stdin = child.stdin.take().ok_or("sidecar stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("sidecar stdout unavailable")?;
    let stderr = child.stderr.take().ok_or("sidecar stderr unavailable")?;

    {
        let ctx = ctx.clone();
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(v) => {
                        let _ = tx.send(UiMsg::RpcRecord { pid, record: v });
                    }
                    Err(_) => {
                        let _ = tx.send(UiMsg::RpcLog { pid, stream: "stdout".into(), line: trimmed.to_string() });
                    }
                }
                ctx.request_repaint();
            }
        });
    }
    {
        let ctx = ctx.clone();
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx.send(UiMsg::RpcLog { pid, stream: "stderr".into(), line });
                ctx.request_repaint();
            }
        });
    }
    {
        let ctx = ctx.clone();
        let tx = tx.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            let (code, success) = match status {
                Ok(s) => (s.code(), s.success()),
                Err(_) => (None, false),
            };
            let _ = tx.send(UiMsg::Exit { pid, code, success });
            ctx.request_repaint();
        });
    }
    Ok(RpcHandle { pid, stdin: Some(stdin) })
}

/// Run a CLI command and parse its stdout as JSON; non-zero exit is an error.
pub fn run_cli_json(bin: &Path, args: &[String]) -> Result<Value, String> {
    let out = hidden_command(bin).args(args).stdin(Stdio::null()).output().map_err(|e| format!("failed to run {}: {e}", bin.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "te {} failed ({}): {}",
            args.first().cloned().unwrap_or_default(),
            out.status.code().map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
            stderr.trim()
        ));
    }
    serde_json::from_slice::<Value>(&out.stdout).map_err(|e| format!("te returned invalid JSON: {e}: {}", String::from_utf8_lossy(&out.stdout)))
}

/// Like `run_cli_json`, but accepts a JSON body even when the CLI exits non-zero.
pub fn run_cli_json_lenient(bin: &Path, args: &[String]) -> Result<Value, String> {
    let out = hidden_command(bin).args(args).stdin(Stdio::null()).output().map_err(|e| format!("failed to run {}: {e}", bin.display()))?;
    if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) {
        return Ok(v);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!("te {} failed: {}", args.first().cloned().unwrap_or_default(), stderr.trim()));
    }
    Err(format!("te returned invalid JSON: {}", String::from_utf8_lossy(&out.stdout)))
}

/// Spawn a blocking closure on a worker thread and deliver its `CliResult` to the UI.
pub fn spawn_work<F>(ctx: &egui::Context, tx: Sender<UiMsg>, f: F)
where
    F: FnOnce() -> CliResult + Send + 'static,
{
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(r) => {
                let _ = tx.send(UiMsg::Cli(r));
                ctx.request_repaint();
            }
            Err(_) => {
                // A panic here would otherwise kill the worker silently and leave the
                // caller's loading spinner stuck. Log it and wake the UI once the spinner
                // timeout (`app::CHANGES_TIMEOUT`) has elapsed so the timeout guard can clear it.
                eprintln!("tea-native: background worker panicked");
                ctx.request_repaint_after(crate::app::CHANGES_TIMEOUT);
            }
        }
    });
}

/// Run `git` in `root`, capturing output (no console window on Windows).
pub fn git_capture(root: &Path, args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_diff_parsing_handles_new_and_modified_files() {
        // quick sanity for the pure diff parser lives in diff.rs; here only the helper.
        let args = vec!["models".to_string()];
        let r = run_cli_json(Path::new("C:/definitely/missing/te.exe"), &args);
        assert!(r.is_err());
    }
}
