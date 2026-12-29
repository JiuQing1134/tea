//! Resolving and running external agent CLIs without a shell string.
//!
//! Arguments are always passed as an argv array. On Windows the npm shims are `.cmd`
//! files; Rust's `Command` runs those directly, and we can resolve them explicitly by
//! scanning `PATH` for `name.exe` / `name.cmd` / `name.bat`. Child processes never open
//! a console window (`CREATE_NO_WINDOW`).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub stdout: String,
    pub stderr: String,
    pub status: Option<i32>,
    pub success: bool,
}

impl CommandOutput {
    /// stdout + stderr, ANSI stripped, for error messages / human logs.
    pub fn clean_text(&self) -> String {
        let mut s = crate::util::strip_ansi(&self.stdout);
        let err = crate::util::strip_ansi(&self.stderr);
        if !err.trim().is_empty() {
            if !s.trim().is_empty() {
                s.push('\n');
            }
            s.push_str(&err);
        }
        s.trim().to_string()
    }
    pub fn clean_stdout(&self) -> String {
        crate::util::strip_ansi(&self.stdout).trim().to_string()
    }
    pub fn error_summary(&self) -> String {
        let text = self.clean_text();
        if text.is_empty() {
            format!("command failed (exit {:?})", self.status)
        } else {
            crate::util::truncate_chars(&text, 600)
        }
    }
}

/// Find an executable on `PATH`. On Windows `PATHEXT`-style suffixes are tried.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.components().count() > 1 || p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    // Windows npm shims install an extensionless POSIX shell script (`claude`) next to
    // the real `claude.cmd`; CreateProcess can only launch the `.exe`/`.cmd`/`.bat`, so
    // never pick the extensionless file on Windows.
    #[cfg(windows)]
    let suffixes: &[&str] = &[".exe", ".cmd", ".bat", ".com"];
    #[cfg(not(windows))]
    let suffixes: &[&str] = &[""];
    for dir in std::env::split_paths(&path_var) {
        for suffix in suffixes {
            let candidate = dir.join(format!("{name}{suffix}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolve a configured binary (explicit path or a bare command name).
pub fn resolve_bin(custom: Option<&Path>, name: &str) -> Result<PathBuf, String> {
    if let Some(p) = custom {
        if p.components().count() > 1 || p.is_absolute() {
            if p.is_file() {
                return Ok(p.to_path_buf());
            }
            return Err(format!("configured binary not found: {}", p.display()));
        }
        if let Some(found) = find_on_path(&p.to_string_lossy()) {
            return Ok(found);
        }
        return Err(format!("configured binary not found on PATH: {}", p.display()));
    }
    find_on_path(name).ok_or_else(|| format!("`{name}` was not found on PATH"))
}

fn hidden(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

fn kill_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Run a short-lived CLI command, capturing stdout/stderr with a wall-clock timeout.
/// The child process tree is killed when the timeout expires.
pub fn run_command(program: &Path, args: &[String], cwd: Option<&Path>, envs: &[(&str, &str)], timeout: Duration) -> Result<CommandOutput, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    hidden(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("failed to start {}: {e}", program.display()))?;
    let mut stdout_pipe = child.stdout.take().ok_or_else(|| "stdout unavailable".to_string())?;
    let mut stderr_pipe = child.stderr.take().ok_or_else(|| "stderr unavailable".to_string())?;
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    kill_tree(&mut child);
                    break None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                kill_tree(&mut child);
                break None;
            }
        }
    };
    let out = out_handle.join().unwrap_or_default();
    let err = err_handle.join().unwrap_or_default();
    let Some(status) = status else {
        return Err(format!("command timed out after {}s: {} {}", timeout.as_secs(), program.display(), args.first().cloned().unwrap_or_default()));
    };
    Ok(CommandOutput {
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
        status: status.code(),
        success: status.success(),
    })
}

/// Spawn a long-lived process (Codex app-server) with piped stdio and no console window.
/// The caller owns the pipes and lifetime.
pub fn spawn_long_lived(program: &Path, args: &[String], cwd: Option<&Path>, envs: &[(&str, &str)]) -> Result<std::process::Child, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    hidden(&mut cmd);
    cmd.spawn().map_err(|e| format!("failed to start {}: {e}", program.display()))
}

/// Environment overlay passed to Claude Code subprocesses so Tea never triggers the
/// CLI's self-updater while a session is being controlled.
pub fn claude_env_without_autoupdate() -> [(&'static str, &'static str); 1] {
    [("DISABLE_AUTOUPDATER", "1")]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_missing_binary_is_reported() {
        let err = resolve_bin(Some(Path::new("C:/definitely/missing/agent-cli.exe")), "claude").unwrap_err();
        assert!(err.contains("configured binary not found"));
    }
}
