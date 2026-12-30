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
    #[cfg(not(windows))]
    let _ = cmd;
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

/// Process env var set by the native app while Tea's loopback capture proxy is running:
/// `http://127.0.0.1:<port>/a/claude`. Spawned Claude Code children are pointed at it
/// through `ANTHROPIC_BASE_URL`.
pub const CAPTURE_CLAUDE_BASE_URL_ENV: &str = "TEA_CAPTURE_CLAUDE_BASE_URL";

/// Process env var set by the native app while Tea's loopback capture proxy is running:
/// `http://127.0.0.1:<port>/a/codex`. The spawned Codex app-server gets a
/// `-c model_providers.<name>.base_url=...` override (see [`crate::codex::codex_capture_args`]).
pub const CAPTURE_CODEX_BASE_URL_ENV: &str = "TEA_CAPTURE_CODEX_BASE_URL";

/// Trimmed value of a process env var, or `None` when unset / empty / whitespace-only.
pub fn env_non_empty(var: &str) -> Option<String> {
    std::env::var(var).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Claude Code environment overlay for the loopback capture proxy:
/// `[("ANTHROPIC_BASE_URL", url)]` when `TEA_CAPTURE_CLAUDE_BASE_URL` is set and
/// non-empty, otherwise empty. Only Claude Code and Codex are captured — ACP agents
/// keep their plain launch env (see `acp.rs`).
pub fn env_capture_overrides() -> Vec<(&'static str, String)> {
    env_non_empty(CAPTURE_CLAUDE_BASE_URL_ENV).map(|url| vec![("ANTHROPIC_BASE_URL", url)]).unwrap_or_default()
}

/// Environment overlay passed to every Claude Code subprocess: disables the CLI's
/// self-updater so Tea never triggers it while controlling a session, and — when the
/// native app has enabled capture — sets `ANTHROPIC_BASE_URL` to the loopback capture
/// proxy (overriding any inherited value).
pub fn claude_env() -> Vec<(String, String)> {
    claude_env_for(env_non_empty(CAPTURE_CLAUDE_BASE_URL_ENV).as_deref())
}

/// Pure core of [`claude_env`], parameterized on the capture URL for tests.
pub fn claude_env_for(capture_base_url: Option<&str>) -> Vec<(String, String)> {
    let mut env = vec![("DISABLE_AUTOUPDATER".to_string(), "1".to_string())];
    if let Some(url) = capture_base_url.map(str::trim).filter(|u| !u.is_empty()) {
        env.push(("ANTHROPIC_BASE_URL".to_string(), url.to_string()));
    }
    env
}

/// Borrow owned `(key, value)` env pairs as the `(&str, &str)` slice shape expected by
/// [`run_command`] / [`spawn_long_lived`].
pub fn env_pairs(env: &[(String, String)]) -> Vec<(&str, &str)> {
    env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serializes the one test that mutates process env in this binary.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn explicit_missing_binary_is_reported() {
        let err = resolve_bin(Some(Path::new("C:/definitely/missing/agent-cli.exe")), "claude").unwrap_err();
        assert!(err.contains("configured binary not found"));
    }

    #[test]
    fn claude_env_disables_autoupdate_and_adds_capture_only_when_set() {
        let base = claude_env_for(None);
        assert_eq!(base, vec![("DISABLE_AUTOUPDATER".to_string(), "1".to_string())]);
        assert_eq!(claude_env_for(Some("")), base);
        assert_eq!(claude_env_for(Some("   ")), base);

        let captured = claude_env_for(Some(" http://127.0.0.1:9999/a/claude "));
        assert_eq!(
            captured,
            vec![("DISABLE_AUTOUPDATER".to_string(), "1".to_string()), ("ANTHROPIC_BASE_URL".to_string(), "http://127.0.0.1:9999/a/claude".to_string()),]
        );
        let pairs = env_pairs(&captured);
        assert_eq!(pairs[0], ("DISABLE_AUTOUPDATER", "1"));
        assert_eq!(pairs[1], ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9999/a/claude"));
    }

    #[test]
    fn claude_env_reads_capture_env_var() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = std::env::var_os(CAPTURE_CLAUDE_BASE_URL_ENV);
        std::env::remove_var(CAPTURE_CLAUDE_BASE_URL_ENV);
        assert_eq!(claude_env(), vec![("DISABLE_AUTOUPDATER".to_string(), "1".to_string())]);
        assert!(env_capture_overrides().is_empty());

        std::env::set_var(CAPTURE_CLAUDE_BASE_URL_ENV, "http://127.0.0.1:4200/a/claude");
        let env = claude_env();
        assert_eq!(env[0].0, "DISABLE_AUTOUPDATER");
        assert_eq!(env.iter().find(|(k, _)| k == "ANTHROPIC_BASE_URL").map(|(_, v)| v.as_str()), Some("http://127.0.0.1:4200/a/claude"));
        assert_eq!(env_capture_overrides(), vec![("ANTHROPIC_BASE_URL", "http://127.0.0.1:4200/a/claude".to_string())]);

        std::env::set_var(CAPTURE_CLAUDE_BASE_URL_ENV, "   ");
        assert_eq!(claude_env(), vec![("DISABLE_AUTOUPDATER".to_string(), "1".to_string())]);

        match saved {
            Some(v) => std::env::set_var(CAPTURE_CLAUDE_BASE_URL_ENV, v),
            None => std::env::remove_var(CAPTURE_CLAUDE_BASE_URL_ENV),
        }
    }
}
