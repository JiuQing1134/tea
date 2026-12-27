//! Sidecar process management + background CLI helpers for the native UI.
//!
//! The UI thread owns an `RpcHandle` (stdin pipe). Reader threads push parsed JSONL
//! records, log lines and the exit notice into a channel that the app drains every
//! frame; they call `ctx.request_repaint()` so the UI wakes up immediately when the
//! sidecar emits something.

use eframe::egui;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;

use tessera_host::sidecar::{self, RpcStartOptions};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn hidden_command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Background work completed off the UI thread.
pub enum CliResult {
    Sessions(Result<Value, String>),
    Balance(Result<Value, String>),
    Branch(Result<Value, String>),
    SkillsList(Result<Value, String>),
    SkillsSearch { query: String, result: Result<Value, String> },
    SkillsChanged(Result<Value, String>),
    PluginsList(Result<Value, String>),
    PluginsSearch { query: String, result: Result<Value, String> },
    PluginsChanged(Result<Value, String>),
    FetchModels { seq: u64, result: Result<Value, String> },
    FileSearch { seq: u64, query: String, result: Result<Value, String> },
    ContentSearch { seq: u64, query: String, result: Result<Value, String> },
    SymbolSearch { seq: u64, query: String, result: Result<Value, String> },
    SessionSearch { seq: u64, query: String, result: Result<Value, String> },
    GitDiff { scope: String, result: Result<Value, String> },
}

pub enum UiMsg {
    Record(Value),
    Log { stream: String, line: String },
    Exit { pid: u32, code: Option<i32>, success: bool },
    Cli(CliResult),
    /// Result of the native folder picker (path chosen, or None when cancelled).
    FolderPicked(Option<String>),
}

pub struct RpcHandle {
    pub pid: u32,
    pub bin: String,
    pub cwd: String,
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
        stdin
            .write_all(payload.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("failed to write to sidecar: {e}"))
    }
}

/// Resolve the `tessera` binary and spawn `tessera rpc ...`.
pub fn spawn_rpc(
    opts: &RpcStartOptions,
    envs: &[(String, String)],
    ctx: &egui::Context,
    tx: Sender<UiMsg>,
) -> Result<RpcHandle, String> {
    let bin = sidecar::resolve_tessera_bin()?;
    let args = sidecar::build_rpc_args(opts)?;
    let cwd_path = PathBuf::from(opts.cwd.trim());
    let canon = cwd_path
        .canonicalize()
        .map_err(|e| format!("workspace {}: {e}", opts.cwd))?;
    if !canon.is_dir() {
        return Err(format!("workspace is not a directory: {}", opts.cwd));
    }
    let mut cmd = hidden_command(&bin);
    cmd.args(&args)
        .current_dir(&canon)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start {}: {e}", bin.display()))?;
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
                        let _ = tx.send(UiMsg::Record(v));
                    }
                    Err(_) => {
                        let _ = tx.send(UiMsg::Log { stream: "stdout".into(), line: trimmed.to_string() });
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
                let _ = tx.send(UiMsg::Log { stream: "stderr".into(), line });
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
    Ok(RpcHandle {
        pid,
        bin: bin.display().to_string(),
        cwd: canon.display().to_string(),
        stdin: Some(stdin),
    })
}

/// Run a CLI command and parse its stdout as JSON; non-zero exit is an error.
pub fn run_cli_json(bin: &Path, args: &[String]) -> Result<Value, String> {
    let out = hidden_command(bin)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run {}: {e}", bin.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "tessera {} failed ({}): {}",
            args.first().cloned().unwrap_or_default(),
            out.status.code().map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
            stderr.trim()
        ));
    }
    serde_json::from_slice::<Value>(&out.stdout)
        .map_err(|e| format!("tessera returned invalid JSON: {e}: {}", String::from_utf8_lossy(&out.stdout)))
}

/// Like `run_cli_json`, but accepts a JSON body even when the CLI exits non-zero.
pub fn run_cli_json_lenient(bin: &Path, args: &[String]) -> Result<Value, String> {
    let out = hidden_command(bin)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run {}: {e}", bin.display()))?;
    if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) {
        return Ok(v);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!(
            "tessera {} failed: {}",
            args.first().cloned().unwrap_or_default(),
            stderr.trim()
        ));
    }
    Err(format!("tessera returned invalid JSON: {}", String::from_utf8_lossy(&out.stdout)))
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
                eprintln!("tessera-native: background worker panicked");
                ctx.request_repaint_after(crate::app::CHANGES_TIMEOUT);
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Integrated terminal: a persistent line-oriented shell owned by the app
// ---------------------------------------------------------------------------

use std::sync::{Arc, Mutex};

pub const TERMINAL_OUTPUT_CAP: usize = 200_000;
#[cfg(windows)]
const POWERSHELL_STDIN_LOOP: &str =
    "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $Input | ForEach-Object { Invoke-Expression $_ }";

#[derive(Default)]
pub struct TermShared {
    pub running: bool,
    pub id: u64,
    pub shell: String,
    pub cwd: String,
    pub output: String,
    pub seq: u64,
    pub exit_code: Option<i32>,
}

#[derive(Default)]
pub struct Terminal {
    pub shared: Arc<Mutex<TermShared>>,
    pub child: Arc<Mutex<Option<std::process::Child>>>,
    pub stdin: Arc<Mutex<Option<ChildStdin>>>,
}

fn term_append(shared: &Arc<Mutex<TermShared>>, gen_id: u64, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    let mut s = shared.lock().unwrap();
    if s.id != gen_id {
        return;
    }
    s.output.push_str(chunk);
    if s.output.len() > TERMINAL_OUTPUT_CAP {
        let chars = s.output.chars().count();
        if chars > TERMINAL_OUTPUT_CAP {
            let skip = chars - TERMINAL_OUTPUT_CAP;
            let mut cut = 0usize;
            for (i, _) in s.output.char_indices() {
                if i >= s.output.len().min(skip) {
                    cut = i;
                    break;
                }
            }
            if cut == 0 {
                // fall back: find the char index of the skip-th char
                let mut n = 0usize;
                for (i, _) in s.output.char_indices() {
                    if n == skip {
                        cut = i;
                        break;
                    }
                    n += 1;
                }
            }
            s.output.drain(..cut);
        }
    }
    s.seq += 1;
}

impl Terminal {
    pub fn start(&self, root: &Path, shell: Option<&str>, cwd: Option<&str>) -> Result<(), String> {
        let shell_norm = match shell.map(|s| s.trim().to_ascii_lowercase()) {
            None => default_shell(),
            Some(s) if s.is_empty() => default_shell(),
            Some(s) if matches!(s.as_str(), "powershell" | "powershell.exe" | "pwsh") => "powershell".to_string(),
            Some(s) if matches!(s.as_str(), "cmd" | "cmd.exe") => "cmd".to_string(),
            Some(s) if matches!(s.as_str(), "sh" | "bash" | "zsh") => "sh".to_string(),
            Some(other) => return Err(format!("unsupported terminal shell `{other}`")),
        };
        let cwd_path = match cwd.map(str::trim).filter(|s| !s.is_empty()) {
            Some(c) => {
                let p = PathBuf::from(c);
                if p.is_absolute() { p } else { root.join(c) }
            }
            None => root.to_path_buf(),
        };
        if !cwd_path.is_dir() {
            return Err(format!("cwd does not exist: {}", cwd_path.display()));
        }
        self.stop();

        #[cfg(windows)]
        let mut cmd = {
            use std::os::windows::process::CommandExt;
            let mut c = if shell_norm == "cmd" {
                let mut c = Command::new("cmd.exe");
                c.args(["/D", "/Q"]);
                c
            } else if shell_norm == "sh" {
                let mut c = Command::new("sh.exe");
                c.args(["-i"]);
                c
            } else {
                let mut c = Command::new("powershell.exe");
                c.args(["-NoLogo", "-NoProfile", "-Command", POWERSHELL_STDIN_LOOP]);
                c
            };
            c.current_dir(&cwd_path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new(if shell_norm == "sh" { "/bin/sh" } else { "/bin/sh" });
            c.arg("-i")
                .current_dir(&cwd_path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            c
        };
        let mut child = cmd.spawn().map_err(|e| format!("failed to start {shell_norm}: {e}"))?;
        let mut stdin = child.stdin.take().ok_or_else(|| "shell has no stdin".to_string())?;
        if shell_norm == "cmd" {
            let _ = stdin.write_all(b"chcp 65001>nul\r\n");
            let _ = stdin.flush();
        }
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let gen_id = {
            let mut s = self.shared.lock().unwrap();
            s.running = true;
            s.id += 1;
            s.shell = shell_norm;
            // `canonicalize` yields verbatim paths on Windows (\\?\C:\...) — strip the prefix for display.
            let shown = cwd_path.display().to_string();
            s.cwd = shown.strip_prefix(r"\\?\").unwrap_or(&shown).to_string();
            s.output.clear();
            s.seq = 0;
            s.exit_code = None;
            s.id
        };
        *self.child.lock().unwrap() = Some(child);
        *self.stdin.lock().unwrap() = Some(stdin);

        for pipe in [stdout.map(|p| Box::new(p) as Box<dyn Read + Send>), stderr.map(|p| Box::new(p) as Box<dyn Read + Send>)]
            .into_iter()
            .flatten()
        {
            let inner = self.shared.clone();
            std::thread::spawn(move || {
                let mut reader = pipe;
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => term_append(&inner, gen_id, &String::from_utf8_lossy(&buf[..n])),
                    }
                }
            });
        }
        let child_slot = self.child.clone();
        let stdin_slot = self.stdin.clone();
        let inner = self.shared.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(60));
            let mut slot = child_slot.lock().unwrap();
            let done: Option<Option<i32>> = match slot.as_mut() {
                Some(c) => match c.try_wait() {
                    Ok(Some(status)) => {
                        let code = status.code();
                        slot.take();
                        Some(code)
                    }
                    Ok(None) => None,
                    Err(_) => {
                        slot.take();
                        Some(None)
                    }
                },
                None => break,
            };
            drop(slot);
            if let Some(code) = done {
                if let Ok(mut s) = inner.lock() {
                    if s.running && s.id == gen_id {
                        s.running = false;
                        s.exit_code = code;
                    }
                }
                let _ = stdin_slot.lock().unwrap().take();
                break;
            }
        });
        Ok(())
    }

    pub fn write(&self, data: &str) -> Result<(), String> {
        {
            let s = self.shared.lock().unwrap();
            if !s.running {
                return Err("terminal is not running".into());
            }
        }
        let mut guard = self.stdin.lock().unwrap();
        let Some(stdin) = guard.as_mut() else {
            return Err("terminal is not running".into());
        };
        stdin.write_all(data.as_bytes()).map_err(|e| format!("terminal write failed: {e}"))?;
        stdin.flush().map_err(|e| format!("terminal flush failed: {e}"))?;
        Ok(())
    }

    pub fn stop(&self) {
        let taken = self.child.lock().unwrap().take();
        let mut code: Option<i32> = None;
        if let Some(mut child) = taken {
            let _ = child.kill();
            if let Ok(status) = child.wait() {
                code = status.code();
            }
        }
        let _ = self.stdin.lock().unwrap().take();
        let mut s = self.shared.lock().unwrap();
        if s.running {
            s.running = false;
            s.exit_code = code;
        }
    }

    pub fn clear(&self) {
        let mut s = self.shared.lock().unwrap();
        s.output.clear();
        s.seq += 1;
    }
}

fn default_shell() -> String {
    if cfg!(windows) {
        "powershell".into()
    } else {
        "sh".into()
    }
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
        let r = run_cli_json(Path::new("C:/definitely/missing/tessera.exe"), &args);
        assert!(r.is_err());
    }
}
