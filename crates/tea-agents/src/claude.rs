//! Claude Code adapter.
//!
//! Discovery:
//! - `claude agents --json --all` lists every running interactive/background session
//!   (verified against Claude Code 2.1.x). `.claude/sessions/<pid>.json` is only a
//!   fallback when the CLI is missing.
//! - `~/.claude/projects/<project>/<session>.jsonl` holds the transcripts; history-only
//!   sessions are discovered from these files.
//!
//! Control (all through the official CLI, never key injection):
//! - new background session: `claude --bg [flags] -- <prompt>`
//! - continue an idle/stopped background session: `claude stop <short>` then
//!   `claude --bg --resume <session-id> -- <prompt>` **without flags** (passing flags
//!   makes Claude start a copy, verified on 2.1.358).
//! - adopt a running session: `claude --bg --resume <session-id> [--fork-session] [flags] -- <prompt>`;
//!   Claude itself starts a copy when the session is still running, so Tea never
//!   attaches a second writer to a live transcript.
//! - stop: `claude stop <short>` (the conversation is kept and can be woken again).

use crate::cli::{claude_env, env_pairs, resolve_bin, run_command, CommandOutput};
use crate::paths::AgentPaths;
use crate::types::{AgentEvent, AgentEventKind, AgentTimeline};
use crate::util::{collapse_ws, parse_epoch_value, parse_jsonl_tail, read_head_text, strip_ansi, strip_system_reminders, title_from_text, truncate_chars};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const SPAWN_TIMEOUT: Duration = Duration::from_secs(90);
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
const TIMELINE_TAIL_BYTES: u64 = 8 * 1024 * 1024;
const DISCOVERY_HEAD_BYTES: u64 = 192 * 1024;
const DISCOVERY_TAIL_BYTES: u64 = 384 * 1024;

/// One entry from `claude agents --json --all`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaudeLiveAgent {
    pub pid: Option<u32>,
    /// Short background id (`backgrounded · c1eca46f`).
    pub id: Option<String>,
    pub cwd: Option<String>,
    /// `interactive` | `background`.
    pub kind: String,
    #[serde(rename = "sessionId", alias = "session_id")]
    pub session_id: String,
    pub name: Option<String>,
    /// `busy` | `idle` | `failed` | `stopped` (interactive sessions only report busy/idle).
    pub status: Option<String>,
    /// `working` | `stopped` (background sessions keep this stale after finishing).
    pub state: Option<String>,
    #[serde(rename = "startedAt", alias = "started_at")]
    pub started_at: Option<i64>,
}

impl ClaudeLiveAgent {
    pub fn is_background(&self) -> bool {
        self.kind.eq_ignore_ascii_case("background")
    }
    pub fn is_interactive(&self) -> bool {
        self.kind.eq_ignore_ascii_case("interactive")
    }
    /// True while the background process is still alive (idle background sessions keep
    /// holding the conversation until `claude stop`).
    pub fn holds_background(&self) -> bool {
        self.is_background()
            && !self.state.as_deref().unwrap_or("").eq_ignore_ascii_case("stopped")
            && !self.status.as_deref().unwrap_or("").eq_ignore_ascii_case("stopped")
    }
    pub fn is_busy(&self) -> bool {
        self.status.as_deref().unwrap_or("").eq_ignore_ascii_case("busy")
    }
    pub fn is_failed(&self) -> bool {
        let s = self.status.as_deref().unwrap_or("");
        let st = self.state.as_deref().unwrap_or("");
        s.eq_ignore_ascii_case("failed") || st.eq_ignore_ascii_case("failed") || s.eq_ignore_ascii_case("error")
    }
}

/// Metadata extracted from a Claude Code transcript for the fleet list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClaudeTranscript {
    pub session_id: String,
    pub path: PathBuf,
    pub cwd: Option<String>,
    pub title: String,
    pub preview: String,
    pub last_assistant: String,
    pub updated_at: i64,
    pub started_at: Option<i64>,
    pub turn_open: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpawnResult {
    pub short_id: Option<String>,
    pub session_id: Option<String>,
    pub note: String,
}

/// Session-scoped capability injection for one Claude Code background launch.
/// Every path lives inside the hub's `~/.tea/agent-sessions/<key>/` temp dir and
/// is removed when the managed session stops or the hub exits; nothing is ever
/// written to `~/.claude` or the workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeInjection {
    /// Temp `{"mcpServers": {...}}` JSON passed as `--mcp-config=<path>`
    /// (single token: the CLI flag is variadic and would swallow the next arg).
    pub mcp_config: Option<PathBuf>,
    /// Temp settings JSON carrying effective Tea/plugin hooks, passed as `--settings=<path>`.
    pub settings: Option<PathBuf>,
    /// Ephemeral plugin dir(s) with Tea skills/commands, passed as `--plugin-dir=<dir>`.
    pub plugin_dirs: Vec<PathBuf>,
}

impl ClaudeInjection {
    pub fn is_empty(&self) -> bool {
        self.mcp_config.is_none() && self.settings.is_none() && self.plugin_dirs.is_empty()
    }
}

pub struct ClaudeAdapter {
    paths: AgentPaths,
}

impl ClaudeAdapter {
    pub fn new(paths: AgentPaths) -> Self {
        Self { paths }
    }

    pub fn paths(&self) -> &AgentPaths {
        &self.paths
    }

    fn bin(&self) -> Result<PathBuf, String> {
        resolve_bin(self.paths.claude_bin.as_deref(), "claude").map_err(|e| format!("{e}. Install Claude Code or set TEA_CLAUDE_BIN."))
    }

    /// Run `claude agents --json --all`. Retries without `--all` for older CLIs.
    pub fn list_live(&self) -> Result<Vec<ClaudeLiveAgent>, String> {
        let bin = self.bin()?;
        let owned = claude_env();
        let env = env_pairs(&owned);
        let cwd = self.paths.claude_home.parent().filter(|p| p.is_dir());
        let first = run_command(&bin, &["agents".into(), "--json".into(), "--all".into()], cwd, &env, LIST_TIMEOUT)?;
        let out = if first.success { first } else { run_command(&bin, &["agents".into(), "--json".into()], cwd, &env, LIST_TIMEOUT)? };
        if !out.success {
            return Err(format!("claude agents failed: {}", out.error_summary()));
        }
        parse_agents_json(&out.stdout)
    }

    /// Start a brand-new background session in `cwd`.
    pub fn start_new(&self, prompt: &str, cwd: &Path, model: Option<&str>, permission: Option<&str>) -> Result<SpawnResult, String> {
        self.start_new_with_injection(prompt, cwd, model, permission, None)
    }

    /// Start a new background session with session-scoped harness injection
    /// (`--mcp-config`, `--settings`, `--plugin-dir` before `--`).
    pub fn start_new_with_injection(
        &self,
        prompt: &str,
        cwd: &Path,
        model: Option<&str>,
        permission: Option<&str>,
        injection: Option<&ClaudeInjection>,
    ) -> Result<SpawnResult, String> {
        let mut args = build_bg_args_with_injection(None, false, model, permission, injection);
        args.push(prompt.to_string());
        self.run_bg(args, cwd)
    }

    /// Continue an idle/stopped background session in place. No flags are passed so
    /// Claude wakes the same conversation (verified; flags would create a copy).
    pub fn wake_existing(&self, session_id: &str, prompt: &str, cwd: Option<&Path>) -> Result<SpawnResult, String> {
        self.wake_existing_with_injection(session_id, prompt, cwd, None)
    }

    /// Wake a background session. `injection` is `None` when the session already
    /// carries saved injection flags (its temp files stay alive while managed);
    /// passing flags to a wake makes Claude start a copy, which the hub handles.
    pub fn wake_existing_with_injection(
        &self,
        session_id: &str,
        prompt: &str,
        cwd: Option<&Path>,
        injection: Option<&ClaudeInjection>,
    ) -> Result<SpawnResult, String> {
        let mut args = build_bg_args_with_injection(Some(session_id), false, None, None, injection);
        args.push(prompt.to_string());
        self.run_bg(args, cwd.unwrap_or(&self.paths.claude_home))
    }

    /// Adopt / fork an external session into a background continuation. Passing model or
    /// permission flags, or `--fork-session`, makes Claude start a copy; when the session
    /// is still running Claude copies it even without `--fork-session`.
    pub fn adopt(
        &self,
        session_id: &str,
        prompt: &str,
        cwd: Option<&Path>,
        model: Option<&str>,
        permission: Option<&str>,
        fork: bool,
    ) -> Result<SpawnResult, String> {
        self.adopt_with_injection(session_id, prompt, cwd, model, permission, fork, None)
    }

    /// Adopt / fork an external session with session-scoped harness injection.
    /// A running interactive session is copied by Claude (original untouched);
    /// the injected config only applies to the Tea-controlled copy.
    pub fn adopt_with_injection(
        &self,
        session_id: &str,
        prompt: &str,
        cwd: Option<&Path>,
        model: Option<&str>,
        permission: Option<&str>,
        fork: bool,
        injection: Option<&ClaudeInjection>,
    ) -> Result<SpawnResult, String> {
        let mut args = build_bg_args_with_injection(Some(session_id), fork, model, permission, injection);
        args.push(prompt.to_string());
        let fallback = cwd.filter(|p| p.is_dir()).unwrap_or(&self.paths.claude_home);
        self.run_bg(args, fallback)
    }

    fn run_bg(&self, args: Vec<String>, cwd: &Path) -> Result<SpawnResult, String> {
        let bin = self.bin()?;
        let owned = claude_env();
        let env = env_pairs(&owned);
        let cwd = if cwd.is_dir() { cwd } else { &self.paths.claude_home };
        let out = run_command(&bin, &args, Some(cwd), &env, SPAWN_TIMEOUT)?;
        parse_spawn_output(&out)
    }

    pub fn stop_bg(&self, short_id: &str) -> Result<String, String> {
        let bin = self.bin()?;
        let owned = claude_env();
        let env = env_pairs(&owned);
        let out = run_command(&bin, &["stop".into(), short_id.to_string()], None, &env, STOP_TIMEOUT)?;
        if out.success {
            Ok(out.clean_stdout())
        } else {
            Err(format!("claude stop {short_id} failed: {}", out.error_summary()))
        }
    }

    pub fn remove_bg(&self, short_id: &str) -> Result<String, String> {
        let bin = self.bin()?;
        let owned = claude_env();
        let env = env_pairs(&owned);
        let out = run_command(&bin, &["rm".into(), short_id.to_string()], None, &env, STOP_TIMEOUT)?;
        if out.success {
            Ok(out.clean_stdout())
        } else {
            Err(format!("claude rm {short_id} failed: {}", out.error_summary()))
        }
    }

    /// Recent terminal output of a background session (debug/fallback when no transcript
    /// is available yet).
    pub fn logs(&self, short_id: &str) -> Result<String, String> {
        let bin = self.bin()?;
        let owned = claude_env();
        let env = env_pairs(&owned);
        let out = run_command(&bin, &["logs".into(), short_id.to_string()], None, &env, STOP_TIMEOUT)?;
        if out.success {
            Ok(out.clean_stdout())
        } else {
            Err(format!("claude logs {short_id} failed: {}", out.error_summary()))
        }
    }

    /// Scan all project transcripts (top-level `<session-id>.jsonl` only; subagent files
    /// under `<session-id>/subagents` are intentionally skipped).
    pub fn scan_transcripts(&self) -> Vec<ClaudeTranscript> {
        let root = self.paths.claude_projects_dir();
        let mut out = Vec::new();
        let Ok(projects) = std::fs::read_dir(&root) else { return out };
        for project in projects.flatten() {
            let project_path = project.path();
            if !project_path.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&project_path) else { continue };
            for file in files.flatten() {
                let path = file.path();
                if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                if stem.starts_with("agent-") {
                    continue;
                }
                if let Some(info) = scan_transcript_file(&path, stem) {
                    out.push(info);
                }
            }
        }
        out
    }

    /// Parse the visible window of one transcript. Never mutates the file.
    pub fn read_timeline(&self, key: &str, path: &Path, limit: usize) -> AgentTimeline {
        read_claude_timeline(key, path, limit)
    }
}

/// Normalized key Claude Code uses in `~/.claude.json` (`projects.<key>`): canonical
/// path with forward slashes (Claude 2.1.63+ keys linked worktrees on the main checkout).
fn claude_trust_key(path: &Path) -> String {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canon.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s).trim_end_matches('/').to_string();
    s
}

fn claude_global_config_file(paths: &AgentPaths) -> PathBuf {
    let home = paths.claude_home.parent().map(Path::to_path_buf).unwrap_or_else(|| crate::paths::home_dir().unwrap_or_default());
    let env_dir = std::env::var("CLAUDE_CONFIG_DIR").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(PathBuf::from);
    let legacy_dir = env_dir.clone().unwrap_or_else(|| paths.claude_home.clone());
    let legacy = legacy_dir.join(".config.json");
    if legacy.is_file() && std::fs::metadata(&legacy).map(|m| m.len() > 0).unwrap_or(false) {
        return legacy;
    }
    env_dir.unwrap_or(home).join(".claude.json")
}

struct ConfigLockGuard(PathBuf);
impl Drop for ConfigLockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// Record workspace trust for `workspace_root` (the main git checkout for linked worktrees)
/// in Claude Code's global config, using the same `${config}.lock` directory convention
/// Claude uses, so a freshly created Tea worktree can start a Claude session without an
/// interactive trust prompt (Orca does the same before launching Claude in a worktree).
/// Returns `Ok(true)` when an entry was added, `Ok(false)` when already trusted.
pub fn grant_claude_workspace_trust(paths: &AgentPaths, workspace_root: &Path) -> Result<bool, String> {
    if std::env::var("TEA_CLAUDE_AUTO_TRUST").map(|v| v.trim() == "0").unwrap_or(false) {
        return Ok(false);
    }
    if !workspace_root.is_dir() {
        return Err(format!("workspace is not a directory: {}", workspace_root.display()));
    }
    let config_file = claude_global_config_file(paths);
    let mut lock_os = config_file.as_os_str().to_os_string();
    lock_os.push(".lock");
    let lock_dir = PathBuf::from(lock_os);
    if let Some(parent) = config_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let deadline = std::time::Instant::now() + Duration::from_millis(1500);
    loop {
        match std::fs::create_dir(&lock_dir) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::time::Instant::now() >= deadline {
                    return Err(format!("Claude config is locked ({}); leave it unlocked or run `claude` there manually", lock_dir.display()));
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) => return Err(format!("cannot lock Claude config ({}): {e}", lock_dir.display())),
        }
    }
    let _lock = ConfigLockGuard(lock_dir);
    let mut config: Value = if config_file.is_file() {
        let bytes = std::fs::read(&config_file).map_err(|e| format!("read {}: {e}", config_file.display()))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("parse {}: {e}", config_file.display()))?
    } else {
        json!({})
    };
    if !config.is_object() {
        return Err(format!("{} is not a JSON object; not modifying it", config_file.display()));
    }
    let key = claude_trust_key(workspace_root);
    if config.get("projects").is_some_and(|p| !p.is_object()) {
        return Err(format!("`projects` in {} is not an object; not modifying it", config_file.display()));
    }
    let already =
        config.pointer("/projects").and_then(|p| p.get(&key)).and_then(|e| e.get("hasTrustDialogAccepted")).and_then(|v| v.as_bool()).unwrap_or(false);
    if already {
        return Ok(false);
    }
    if config.get("projects").is_none() {
        config["projects"] = json!({});
    }
    let projects = config["projects"].as_object_mut().ok_or_else(|| "`projects` is not an object".to_string())?;
    match projects.get_mut(&key) {
        Some(Value::Object(entry)) => {
            entry.insert("hasTrustDialogAccepted".into(), Value::Bool(true));
        }
        Some(_) => {
            projects.insert(key, json!({"hasTrustDialogAccepted": true}));
        }
        None => {
            projects.insert(key, json!({"hasTrustDialogAccepted": true}));
        }
    }
    let mut bytes = serde_json::to_vec_pretty(&config).map_err(|e| format!("encode Claude config: {e}"))?;
    bytes.push(b'\n');
    tea_config::write_private_atomic(&config_file, &bytes).map_err(|e| format!("write {}: {e}", config_file.display()))?;
    Ok(true)
}

/// Build the argv for a background Claude invocation. The prompt is appended by the
/// caller as the final positional argument after `--`.
pub fn build_bg_args(resume: Option<&str>, fork: bool, model: Option<&str>, permission: Option<&str>) -> Vec<String> {
    build_bg_args_with_injection(resume, fork, model, permission, None)
}

/// Like [`build_bg_args`], plus session-scoped harness injection flags placed
/// before `--`: `--mcp-config=<file>`, `--settings=<file>`, `--plugin-dir=<dir>`.
/// All three use the single-token `=` form so a variadic flag such as
/// `--mcp-config <configs...>` can never swallow the following argument.
pub fn build_bg_args_with_injection(
    resume: Option<&str>,
    fork: bool,
    model: Option<&str>,
    permission: Option<&str>,
    injection: Option<&ClaudeInjection>,
) -> Vec<String> {
    let mut args: Vec<String> = vec!["--bg".into()];
    if let Some(id) = resume {
        args.push("--resume".into());
        args.push(id.to_string());
        if fork {
            args.push("--fork-session".into());
        }
    }
    if let Some(mode) = permission.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--permission-mode".into());
        args.push(mode.to_string());
    }
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".into());
        args.push(m.to_string());
    }
    if let Some(inj) = injection {
        if let Some(path) = &inj.mcp_config {
            args.push(format!("--mcp-config={}", path.display()));
        }
        if let Some(path) = &inj.settings {
            args.push(format!("--settings={}", path.display()));
        }
        for dir in &inj.plugin_dirs {
            args.push(format!("--plugin-dir={}", dir.display()));
        }
    }
    args.push("--".into());
    args
}

pub fn parse_agents_json(stdout: &str) -> Result<Vec<ClaudeLiveAgent>, String> {
    let text = stdout.trim();
    let start = text.find('[').ok_or_else(|| format!("unexpected `claude agents --json` output: {}", truncate_chars(&collapse_ws(text), 200)))?;
    let end = text.rfind(']').ok_or_else(|| "unterminated JSON array from claude agents".to_string())?;
    let value: Value = serde_json::from_str(&text[start..=end]).map_err(|e| format!("invalid `claude agents --json` output: {e}"))?;
    let arr = value.as_array().ok_or_else(|| "claude agents did not return a JSON array".to_string())?;
    let mut out = Vec::new();
    for mut item in arr.iter().cloned() {
        if let Some(obj) = item.as_object_mut() {
            if let Some(v) = obj.get("startedAt").cloned() {
                if let Some(secs) = parse_epoch_value(&v) {
                    obj.insert("startedAt".into(), Value::from(secs));
                }
            }
        }
        if let Ok(a) = serde_json::from_value::<ClaudeLiveAgent>(item) {
            if !a.session_id.is_empty() {
                out.push(a);
            }
        }
    }
    Ok(out)
}

pub fn parse_spawn_output(out: &CommandOutput) -> Result<SpawnResult, String> {
    let text = format!("{}\n{}", strip_ansi(&out.stdout), strip_ansi(&out.stderr));
    let clean = text.trim().to_string();
    if !out.success {
        return Err(format!("claude background launch failed: {}", out.error_summary()));
    }
    if clean.contains("Workspace not trusted") {
        return Err(
            "Claude Code does not trust this workspace yet. Run `claude` there once and accept the trust prompt, or launch from a trusted workspace.".into()
        );
    }
    if clean.contains("requires accepting the disclaimer") {
        return Err("Claude Code requires accepting the bypassPermissions disclaimer once in an interactive terminal (or pick another permission mode).".into());
    }
    if clean.contains("billing") && clean.to_ascii_lowercase().contains("error") {
        return Err(format!("claude background launch failed: {}", truncate_chars(&clean, 500)));
    }
    let short_id = parse_background_id(&clean);
    if short_id.is_none() && !clean.to_ascii_lowercase().contains("backgrounded") && !clean.to_ascii_lowercase().contains("woke session") {
        return Err(format!("claude did not confirm a background session: {}", truncate_chars(&clean, 500)));
    }
    let note = clean.lines().map(str::trim).find(|l| l.starts_with("note:")).unwrap_or("").to_string();
    Ok(SpawnResult { short_id, session_id: None, note })
}

/// Extract the short id from lines such as `backgrounded · c1eca46f` or
/// `note: session X ... started a copy as 1b7ac86a`.
pub fn parse_background_id(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for (marker, pick_next) in [("backgrounded · ", false), ("started a copy as ", true), ("woke session ", true)] {
        if let Some(pos) = lower.find(marker) {
            let rest = &text[pos + marker.len()..];
            let token: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
            let token = token.trim_end_matches('-').to_string();
            if !token.is_empty() && token.len() <= 64 {
                let _ = pick_next;
                return Some(token);
            }
        }
    }
    None
}

fn is_ignored_record(obj: &Value) -> bool {
    let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if matches!(
        ty,
        "api-request"
            | "api-request-route"
            | "api-request-shape"
            | "api-request-blob"
            | "queue-operation"
            | "attachment"
            | "progress"
            | "file-history-snapshot"
            | "mode"
            | "permission-mode"
            | "atis-latch"
            | "last-prompt"
            | "summary"
    ) {
        return true;
    }
    obj.get("isSidechain").and_then(|v| v.as_bool()).unwrap_or(false)
}

fn record_ts(obj: &Value) -> Option<i64> {
    obj.get("timestamp").and_then(parse_epoch_value)
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().filter_map(|b| b.get("text").and_then(|v| v.as_str())).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn tool_call_summary(input: &Value) -> String {
    for key in ["command", "cmd", "path", "file_path", "filePath", "pattern", "query", "url", "description"] {
        if let Some(v) = input.get(key) {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if !s.trim().is_empty() {
                return collapse_ws(&s);
            }
        }
    }
    collapse_ws(&input.to_string())
}

/// Extract agenda events from one parsed transcript record. Returns 0..n normalized events.
fn events_from_record(obj: &Value, idx: usize, out: &mut Vec<AgentEvent>) {
    if is_ignored_record(obj) {
        return;
    }
    let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let ts = record_ts(obj);
    let uuid = obj.get("uuid").and_then(|v| v.as_str()).unwrap_or("");
    let base_id = if uuid.is_empty() { format!("c-{idx}") } else { format!("c-{idx}-{uuid}") };
    match ty {
        "user" => {
            if obj.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false) {
                return;
            }
            let msg = obj.get("message").cloned().unwrap_or(Value::Null);
            match msg.get("content") {
                Some(Value::String(s)) => {
                    let text = strip_system_reminders(s);
                    if !text.is_empty() && !text.starts_with("<local-command") {
                        out.push(AgentEvent::new(format!("{base_id}-u"), AgentEventKind::User, text).with_ts(ts));
                    }
                }
                Some(Value::Array(blocks)) => {
                    let mut text_parts = Vec::new();
                    for (bi, b) in blocks.iter().enumerate() {
                        match b.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                            "text" => {
                                let text = strip_system_reminders(b.get("text").and_then(|v| v.as_str()).unwrap_or(""));
                                if !text.is_empty() {
                                    text_parts.push(text);
                                }
                            }
                            "tool_result" => {
                                let content = b.get("content").map(content_text).unwrap_or_default();
                                let is_err = b.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
                                let tool_id = b.get("tool_use_id").and_then(|v| v.as_str()).unwrap_or("tool").to_string();
                                let mut ev = AgentEvent::new(format!("{base_id}-r{bi}"), AgentEventKind::ToolResult, truncate_chars(content.trim(), 6000))
                                    .with_title(format!("Result · {}", truncate_chars(&tool_id, 24)))
                                    .with_ts(ts);
                                ev.is_error = is_err;
                                out.push(ev);
                            }
                            _ => {}
                        }
                    }
                    let joined = text_parts.join("\n");
                    if !joined.trim().is_empty() {
                        out.push(AgentEvent::new(format!("{base_id}-u"), AgentEventKind::User, joined).with_ts(ts));
                    }
                }
                _ => {}
            }
        }
        "assistant" => {
            let msg = obj.get("message").cloned().unwrap_or(Value::Null);
            let Some(blocks) = msg.get("content").and_then(|v| v.as_array()) else {
                if let Some(s) = msg.get("content").and_then(|v| v.as_str()) {
                    if !s.trim().is_empty() {
                        out.push(AgentEvent::new(format!("{base_id}-a"), AgentEventKind::Assistant, s).with_ts(ts));
                    }
                }
                return;
            };
            let mut text_parts = Vec::new();
            for (bi, b) in blocks.iter().enumerate() {
                match b.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "text" => {
                        let t = b.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        if !t.trim().is_empty() {
                            text_parts.push(t.to_string());
                        }
                    }
                    "thinking" => {
                        let t = b.get("thinking").or_else(|| b.get("text")).and_then(|v| v.as_str()).unwrap_or("");
                        if !t.trim().is_empty() {
                            out.push(AgentEvent::new(format!("{base_id}-t{bi}"), AgentEventKind::Reasoning, truncate_chars(t, 6000)).with_ts(ts));
                        }
                    }
                    "tool_use" => {
                        let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("tool");
                        let input = b.get("input").cloned().unwrap_or(Value::Null);
                        let summary = tool_call_summary(&input);
                        out.push(
                            AgentEvent::new(format!("{base_id}-c{bi}"), AgentEventKind::ToolCall, truncate_chars(&summary, 500))
                                .with_title(name)
                                .with_detail(truncate_chars(&serde_json::to_string_pretty(&input).unwrap_or_default(), 4000))
                                .with_ts(ts),
                        );
                    }
                    _ => {}
                }
            }
            if !text_parts.is_empty() {
                out.push(AgentEvent::new(format!("{base_id}-a"), AgentEventKind::Assistant, text_parts.join("\n")).with_ts(ts));
            }
        }
        "system" => {
            let subtype = obj.get("subtype").and_then(|v| v.as_str()).unwrap_or("");
            if subtype == "turn_duration" {
                let ms = obj.get("durationMs").and_then(|v| v.as_u64()).unwrap_or(0);
                let text = if ms > 0 { format!("Turn finished in {:.1}s", ms as f64 / 1000.0) } else { "Turn finished".to_string() };
                out.push(AgentEvent::new(format!("{base_id}-n"), AgentEventKind::Notice, text).with_ts(ts));
            } else if subtype.contains("error") || obj.get("level").and_then(|v| v.as_str()) == Some("error") {
                let text = obj.get("error").or_else(|| obj.get("message")).map(content_text).unwrap_or_else(|| subtype.to_string());
                out.push(AgentEvent::new(format!("{base_id}-e"), AgentEventKind::Error, text).with_ts(ts).error());
            }
        }
        "result" => {
            let is_err = obj.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
            let text = obj.get("result").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if is_err {
                out.push(AgentEvent::new(format!("{base_id}-e"), AgentEventKind::Error, text).with_ts(ts).error());
            }
        }
        _ => {}
    }
}

fn is_turn_end_record(obj: &Value) -> bool {
    let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "system" => obj.get("subtype").and_then(|v| v.as_str()) == Some("turn_duration"),
        "result" => true,
        _ => false,
    }
}

fn is_turn_start_record(obj: &Value) -> bool {
    if is_ignored_record(obj) {
        return false;
    }
    matches!(obj.get("type").and_then(|v| v.as_str()).unwrap_or(""), "user" | "assistant")
}

/// Parse one transcript file into a normalized timeline (last `limit` events from the
/// tail window, never mutating the log).
pub fn read_claude_timeline(key: &str, path: &Path, limit: usize) -> AgentTimeline {
    let mut tl = AgentTimeline { key: key.to_string(), updated_at: crate::util::mtime_secs(path), ..Default::default() };
    let Ok((records, tail_truncated)) = parse_jsonl_tail(path, TIMELINE_TAIL_BYTES) else {
        return tl;
    };
    let mut events = Vec::new();
    let mut last_ts = None;
    let mut last_significant: Option<&Value> = None;
    for (i, obj) in records.iter().enumerate() {
        if let Some(ts) = record_ts(obj) {
            last_ts = Some(ts);
            tl.updated_at = ts.max(tl.updated_at);
        }
        if !is_ignored_record(obj) {
            let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(ty, "user" | "assistant" | "system" | "result") {
                last_significant = Some(obj);
            }
        }
        events_from_record(obj, i, &mut events);
    }
    tl.total_events = events.len();
    tl.truncated = tail_truncated;
    if limit > 0 && events.len() > limit {
        let drop = events.len() - limit;
        events.drain(..drop);
        tl.truncated = true;
    }
    tl.events = events;
    let _ = last_ts;
    tl.turn_open = last_significant.map(is_turn_start_record).unwrap_or(false);
    tl
}

fn scan_transcript_file(path: &Path, stem: &str) -> Option<ClaudeTranscript> {
    let mtime = crate::util::mtime_secs(path);
    // The transcript filename is the authoritative session id: `--fork-session` copies
    // history records whose inner `sessionId` still names the original conversation.
    let session_id = stem.to_string();
    let mut cwd = None;
    let mut preview = String::new();
    let mut title = String::new();
    let mut started_at = None;
    if let Ok(head) = read_head_text(path, DISCOVERY_HEAD_BYTES) {
        for line in head.lines() {
            let Ok(obj) = serde_json::from_str::<Value>(line) else { continue };
            if cwd.is_none() {
                cwd = obj.get("cwd").and_then(|v| v.as_str()).map(str::to_string);
            }
            if started_at.is_none() {
                started_at = record_ts(&obj);
            }
            if title.is_empty()
                && obj.get("type").and_then(|v| v.as_str()) == Some("user")
                && !obj.get("isSidechain").and_then(|v| v.as_bool()).unwrap_or(false)
            {
                let msg = obj.get("message").cloned().unwrap_or(Value::Null);
                let raw = match msg.get("content") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(blocks)) => blocks
                        .iter()
                        .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                let text = strip_system_reminders(&raw);
                if !text.is_empty() && !text.starts_with("<local-command") {
                    title = title_from_text(&text, 80);
                    preview = truncate_chars(&collapse_ws(&text), 240);
                }
            }
            // The head window is enough for metadata; stop after the first user prompt + cwd.
            if !title.is_empty() && cwd.is_some() && started_at.is_some() {
                break;
            }
        }
    }
    let mut last_assistant = String::new();
    let mut updated_at = mtime;
    let mut last_turn_end = false;
    let mut saw_tail = false;
    if let Ok((tail, _)) = parse_jsonl_tail(path, DISCOVERY_TAIL_BYTES) {
        saw_tail = !tail.is_empty();
        for obj in &tail {
            let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(ts) = record_ts(obj) {
                updated_at = updated_at.max(ts);
            }
            if let Some(summary) = obj.get("summary").and_then(|v| v.as_str()) {
                if ty == "summary" && !summary.trim().is_empty() {
                    title = truncate_chars(&collapse_ws(summary), 80);
                }
            }
            if ty == "assistant" && !obj.get("isSidechain").and_then(|v| v.as_bool()).unwrap_or(false) {
                if let Some(blocks) = obj.get("message").and_then(|m| m.get("content")).and_then(|c| c.as_array()) {
                    let text: String = blocks
                        .iter()
                        .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !text.trim().is_empty() {
                        last_assistant = truncate_chars(&collapse_ws(&text), 240);
                    }
                }
            }
            if is_turn_end_record(obj) {
                last_turn_end = true;
            } else if is_turn_start_record(obj) {
                last_turn_end = false;
            }
        }
    }
    if title.is_empty() && !preview.is_empty() {
        title = title_from_text(&preview, 80);
    }
    let _ = saw_tail;
    Some(ClaudeTranscript { session_id, path: path.to_path_buf(), cwd, title, preview, last_assistant, updated_at, started_at, turn_open: !last_turn_end })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::parse_iso_ts;

    fn write_lines(dir: &Path, name: &str, lines: &[Value]) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        let body = lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
        std::fs::write(&path, body + "\n").unwrap();
        path
    }

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tea-agents-claude-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn agents_json_parses_live_and_background_sessions() {
        let raw = r#"[
            {"pid": 22668, "cwd": "d:\\My agent", "kind": "interactive", "startedAt": 1798511170201, "sessionId": "bf1518ac-4bf8-4fc3-b107-9b155cd89ba2", "name": "my-agent-29", "status": "busy"},
            {"pid": 27108, "id": "5fc76981", "cwd": "D:\\My agent", "kind": "background", "startedAt": 1798513800347, "sessionId": "5fc76981-3beb-417c-a060-49d967978844", "name": "Reply with exactly", "status": "idle", "state": "working"}
        ]"#;
        let list = parse_agents_json(raw).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[0].is_interactive() && list[0].is_busy());
        assert_eq!(list[0].started_at, Some(1_798_511_170));
        assert!(list[1].is_background() && list[1].holds_background());
        assert!(!list[1].is_busy());
        assert_eq!(list[1].id.as_deref(), Some("5fc76981"));
    }

    #[test]
    fn spawn_output_recognises_background_copy_and_wake() {
        let ok = |stdout: &str| CommandOutput { stdout: stdout.into(), stderr: String::new(), status: Some(0), success: true };
        let r = parse_spawn_output(&ok("backgrounded · c1eca46f\n  claude agents ...")).unwrap();
        assert_eq!(r.short_id.as_deref(), Some("c1eca46f"));
        let r = parse_spawn_output(&ok(
            "note: session 5fc76981 is already running in the background, so this started a copy as 1b7ac86a.\nbackgrounded · 1b7ac86a",
        ))
        .unwrap();
        assert_eq!(r.short_id.as_deref(), Some("1b7ac86a"));
        assert!(r.note.contains("already running"));
        let r = parse_spawn_output(&ok("note: woke session 1b7ac86a with its saved options (--permission-mode, --model).\nbackgrounded · 1b7ac86a")).unwrap();
        assert_eq!(r.short_id.as_deref(), Some("1b7ac86a"));
        let err = parse_spawn_output(&ok("Workspace not trusted. Run `claude` ...")).unwrap_err();
        assert!(err.contains("does not trust"));
        let err = parse_spawn_output(&ok("--bg with bypassPermissions requires accepting the disclaimer first.")).unwrap_err();
        assert!(err.contains("disclaimer"));
    }

    #[test]
    fn bg_args_put_flags_before_double_dash() {
        let a = build_bg_args(Some("sid"), true, Some("m"), Some("plan"));
        assert_eq!(a, vec!["--bg", "--resume", "sid", "--fork-session", "--permission-mode", "plan", "--model", "m", "--"]);
        let b = build_bg_args(Some("sid"), false, None, None);
        assert_eq!(b, vec!["--bg", "--resume", "sid", "--"]);
        assert!(!b.iter().any(|x| x == "--model" || x == "--permission-mode"), "follow-up must not pass flags or Claude copies instead of waking");
    }

    #[test]
    fn bg_args_with_injection_use_single_token_flags_before_double_dash() {
        let inj = ClaudeInjection {
            mcp_config: Some(PathBuf::from("/tmp/tea sessions/claude-mcp.json")),
            settings: Some(PathBuf::from("/tmp/tea sessions/claude-settings.json")),
            plugin_dirs: vec![PathBuf::from("/tmp/tea sessions/claude-plugin")],
        };
        let a = build_bg_args_with_injection(None, false, None, None, Some(&inj));
        assert_eq!(
            a,
            vec![
                "--bg",
                "--mcp-config=/tmp/tea sessions/claude-mcp.json",
                "--settings=/tmp/tea sessions/claude-settings.json",
                "--plugin-dir=/tmp/tea sessions/claude-plugin",
                "--",
            ]
        );
        // `--mcp-config` is variadic in the real CLI: never emit it as two tokens.
        assert!(!a.iter().any(|x| x == "--mcp-config"));
        assert_eq!(a.last().map(String::as_str), Some("--"));
        let empty = ClaudeInjection::default();
        assert!(empty.is_empty());
        assert_eq!(build_bg_args_with_injection(Some("sid"), false, None, None, Some(&empty)), build_bg_args(Some("sid"), false, None, None));
        let adopt = build_bg_args_with_injection(Some("sid"), true, Some("m"), Some("plan"), Some(&inj));
        let dash = adopt.iter().position(|x| x == "--").unwrap();
        for flag in ["--mcp-config=", "--settings=", "--plugin-dir="] {
            let idx = adopt.iter().position(|x| x.starts_with(flag)).unwrap();
            assert!(idx < dash, "{flag} must be before --: {adopt:?}");
        }
    }

    #[test]
    fn transcript_timeline_normalizes_blocks_and_skips_subagents() {
        let root = tmp("timeline");
        let path = write_lines(
            &root,
            "s1.jsonl",
            &[
                serde_json::json!({"type":"user","uuid":"u1","timestamp":"2026-12-29T03:00:00.000Z","sessionId":"s1","cwd":"D:/ws","message":{"role":"user","content":"<system-reminder>noise</system-reminder>\nFix the bug"}}),
                serde_json::json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-29T03:00:01.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"Let me look"},{"type":"text","text":"I will read the file."},{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"src/lib.rs"}}]}}),
                serde_json::json!({"type":"user","uuid":"u2","timestamp":"2026-12-29T03:00:02.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"fn main() {}","is_error":false}]}}),
                serde_json::json!({"type":"assistant","uuid":"a2","isSidechain":true,"message":{"role":"assistant","content":[{"type":"text","text":"subagent secret"}]}}),
                serde_json::json!({"type":"system","subtype":"turn_duration","durationMs":1500,"timestamp":"2026-12-29T03:00:03.000Z"}),
            ],
        );
        let tl = read_claude_timeline("claude:s1", &path, 50);
        assert!(!tl.truncated);
        assert!(!tl.turn_open);
        let kinds: Vec<_> = tl.events.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                AgentEventKind::User,
                AgentEventKind::Reasoning,
                AgentEventKind::ToolCall,
                AgentEventKind::Assistant,
                AgentEventKind::ToolResult,
                AgentEventKind::Notice
            ]
        );
        assert_eq!(tl.events[0].text, "Fix the bug");
        assert_eq!(tl.events[2].title.as_deref(), Some("Read"));
        assert!(tl.events[2].text.contains("src/lib.rs"));
        assert_eq!(tl.events[3].text, "I will read the file.");
        assert_eq!(tl.events[4].text, "fn main() {}");
        assert!(!tl.events.iter().any(|e| e.text.contains("subagent secret")));
        assert!(tl.updated_at >= parse_iso_ts("2026-12-29T03:00:03Z").unwrap());
    }

    #[test]
    fn workspace_trust_is_recorded_in_claude_global_config_without_clobbering() {
        let root = tmp("trust");
        let ws = root.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let cfg = root.join(".claude.json");
        std::fs::write(
            &cfg,
            serde_json::to_vec(&json!({"numStartups": 7, "projects": {"C:/other": {"hasTrustDialogAccepted": true, "lastCost": 1.5}}})).unwrap(),
        )
        .unwrap();
        let paths = AgentPaths::for_root(&root);
        // Isolate from a developer's CLAUDE_CONFIG_DIR / auto-trust env.
        let old_cfg = std::env::var_os("CLAUDE_CONFIG_DIR");
        let old_auto = std::env::var_os("TEA_CLAUDE_AUTO_TRUST");
        std::env::remove_var("CLAUDE_CONFIG_DIR");
        std::env::remove_var("TEA_CLAUDE_AUTO_TRUST");
        assert!(grant_claude_workspace_trust(&paths, &ws).unwrap(), "first grant records trust");
        let saved: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
        let key = claude_trust_key(&ws);
        assert_eq!(
            saved.pointer("/projects").and_then(|p| p.get(&key)).and_then(|e| e.get("hasTrustDialogAccepted")).and_then(|v| v.as_bool()),
            Some(true),
            "{saved}"
        );
        assert_eq!(saved.get("numStartups").and_then(|v| v.as_i64()), Some(7));
        assert_eq!(saved["projects"]["C:/other"]["lastCost"].as_f64(), Some(1.5));
        assert!(!grant_claude_workspace_trust(&paths, &ws).unwrap(), "second grant is a no-op");
        assert!(!root.join(".claude.json.lock").exists(), "config lock directory is released");
        match old_cfg {
            Some(v) => std::env::set_var("CLAUDE_CONFIG_DIR", v),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
        match old_auto {
            Some(v) => std::env::set_var("TEA_CLAUDE_AUTO_TRUST", v),
            None => std::env::remove_var("TEA_CLAUDE_AUTO_TRUST"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn transcript_scan_extracts_metadata_and_turn_state() {
        let root = tmp("scan");
        let project = root.join("D--ws");
        let path = write_lines(
            &project,
            "11111111-2222-3333-4444-555555555555.jsonl",
            &[
                serde_json::json!({"type":"user","uuid":"u1","timestamp":"2026-12-29T03:00:00Z","sessionId":"11111111-2222-3333-4444-555555555555","cwd":"D:/ws","message":{"role":"user","content":"Implement feature X"}}),
                serde_json::json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-29T03:00:05Z","message":{"role":"assistant","content":[{"type":"text","text":"Done with step one."}]}}),
            ],
        );
        let info = scan_transcript_file(&path, "11111111-2222-3333-4444-555555555555").unwrap();
        assert_eq!(info.session_id, "11111111-2222-3333-4444-555555555555");
        assert_eq!(info.cwd.as_deref(), Some("D:/ws"));
        assert_eq!(info.title, "Implement feature X");
        assert_eq!(info.last_assistant, "Done with step one.");
        assert!(info.turn_open);
        let paths = AgentPaths::for_root(&root);
        let adapter = ClaudeAdapter::new(paths);
        // scan_transcripts walks <claude_home>/projects/<project>/*.jsonl; our test root
        // differs, so assert the file scanner directly and guard the walk shape.
        assert!(scan_transcript_file(&path, "x").is_some());
        let _ = adapter;
    }
}
