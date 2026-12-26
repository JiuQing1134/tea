#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Tessera desktop host (Tauri 2).
//!
//! The host is a thin, privileged bridge for the bundled web UI:
//! - manages the `tessera rpc` sidecar process and forwards its JSONL records
//!   to the webview as `rpc-record` / `rpc-log` / `rpc-exit` events;
//! - exposes workspace-contained file operations (`fs_list` / `fs_read` /
//!   `fs_write`), structural office previews (`office_preview`), session
//!   listing/branching (delegating to the `tessera sessions` CLI with `--json`)
//!   and workspace trust (`trust_status` / `trust_set`).

mod fsops;
mod office_view;
mod sidecar;

use fsops::{DirEntryInfo, ReadOut, WriteOut};
use serde_json::{json, Value};
use sidecar::RpcStartOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct RunningRpc {
    stdin: ChildStdin,
    pid: u32,
    bin: String,
    cwd: String,
    args: Vec<String>,
}

struct AppState {
    rpc: Mutex<Option<RunningRpc>>,
    workspace: Mutex<Option<PathBuf>>,
    /// Single global DAP debug session (Debug panel). Async because debug
    /// commands await adapter responses while holding the slot.
    debug: tauri::async_runtime::Mutex<Option<HostDebugSession>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            rpc: Mutex::new(None),
            workspace: Mutex::new(None),
            debug: tauri::async_runtime::Mutex::new(None),
        }
    }
}

/// Strip the Windows verbatim prefix (`\\?\`) for display.
fn display_path(p: &Path) -> String {
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn hidden_command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn ws_root(state: &AppState) -> Result<PathBuf, String> {
    state
        .workspace
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "no workspace is open".to_string())
}

fn run_cli_json(bin: &Path, args: &[String]) -> Result<Value, String> {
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
    serde_json::from_slice::<Value>(&out.stdout).map_err(|e| {
        format!(
            "tessera returned invalid JSON: {e}: {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

/// Like `run_cli_json`, but accepts a JSON body on stdout even when the CLI
/// exits non-zero (e.g. `balance --json` for an unsupported provider or an
/// authentication error — the JSON carries `supported`/`error`).
fn run_cli_json_lenient(bin: &Path, args: &[String]) -> Result<Value, String> {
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
    Err(format!(
        "tessera returned invalid JSON: {}",
        String::from_utf8_lossy(&out.stdout)
    ))
}

fn trust_view(root: &Path) -> Value {
    let config_dir = tessera_config::default_config_dir();
    let eff = tessera_config::load_effective_in(root, &config_dir);
    json!({
        "root": display_path(root),
        "config_dir": config_dir.display().to_string(),
        "user_config_path": eff.user_config_path.display().to_string(),
        "project_config_path": eff.project_config_path.display().to_string(),
        "trusted": eff.trusted,
        "project_config_loaded": eff.project_config_loaded,
        "warnings": eff.warnings,
        "effective": {
            "provider": eff.config.provider,
            "model": eff.config.model,
            "planner_model": eff.config.planner_model,
            "verifier_model": eff.config.verifier_model,
            "policy_mode": eff.config.policy_mode,
            "context_window": eff.config.context_window,
            "plan_first": eff.config.plan_first,
            "no_verify": eff.config.no_verify,
            "scope_allow": eff.config.scope_allow,
            "verify_commands": eff.verify_commands(),
            "lsp_enabled": eff.config.lsp_enabled,
        },
    })
}

// ---------------------------------------------------------------------------
// App / workspace
// ---------------------------------------------------------------------------

#[tauri::command]
fn app_info() -> Value {
    let bin = sidecar::resolve_tessera_bin();
    json!({
        "name": "Tessera",
        "version": env!("CARGO_PKG_VERSION"),
        "host": "tauri",
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "tessera_bin": bin.as_ref().ok().map(|p| p.display().to_string()),
        "tessera_bin_error": bin.err(),
        "soffice": sidecar::find_on_path("soffice").map(|p| p.display().to_string()),
        "rpc_running": false,
    })
}

#[tauri::command]
fn ws_set_root(state: State<'_, AppState>, path: String) -> Result<Value, String> {
    let p = PathBuf::from(path.trim());
    if !p.is_dir() {
        return Err(format!("not a directory: {}", p.display()));
    }
    let canon = p.canonicalize().map_err(|e| format!("{}: {e}", p.display()))?;
    *state.workspace.lock().unwrap() = Some(canon.clone());
    Ok(json!({ "root": display_path(&canon) }))
}

#[tauri::command]
fn ws_get_root(state: State<'_, AppState>) -> Option<String> {
    state.workspace.lock().unwrap().as_ref().map(|p| display_path(p))
}

#[tauri::command]
fn fs_list(state: State<'_, AppState>, path: Option<String>) -> Result<Vec<DirEntryInfo>, String> {
    let root = ws_root(&state)?;
    fsops::list_dir(&root, path.as_deref())
}

#[tauri::command]
fn fs_read(state: State<'_, AppState>, path: String) -> Result<ReadOut, String> {
    let root = ws_root(&state)?;
    fsops::read_text(&root, &path)
}

#[tauri::command]
fn fs_write(state: State<'_, AppState>, path: String, content: String) -> Result<WriteOut, String> {
    let root = ws_root(&state)?;
    fsops::write_text(&root, &path, &content)
}

#[tauri::command]
fn office_preview(state: State<'_, AppState>, path: String) -> Result<Value, String> {
    let root = ws_root(&state)?;
    office_view::preview(&root, &path)
}

// ---------------------------------------------------------------------------
// RPC sidecar
// ---------------------------------------------------------------------------

#[tauri::command]
fn rpc_start(
    app: AppHandle,
    state: State<'_, AppState>,
    opts: RpcStartOptions,
) -> Result<Value, String> {
    if state.rpc.lock().unwrap().is_some() {
        return Err("an rpc session is already running; stop it first".into());
    }
    let bin = sidecar::resolve_tessera_bin()?;
    let cwd_path = PathBuf::from(opts.cwd.trim());
    let canon = cwd_path
        .canonicalize()
        .map_err(|e| format!("workspace {}: {e}", opts.cwd))?;
    if !canon.is_dir() {
        return Err(format!("workspace is not a directory: {}", opts.cwd));
    }
    let mut opts = opts;
    opts.cwd = display_path(&canon);
    let args = sidecar::build_rpc_args(&opts)?;

    let mut cmd = hidden_command(&bin);
    cmd.args(&args)
        .current_dir(&canon)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start {}: {e}", bin.display()))?;
    let pid = child.id();
    let stdin = child.stdin.take().ok_or("sidecar stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("sidecar stdout unavailable")?;
    let stderr = child.stderr.take().ok_or("sidecar stderr unavailable")?;

    *state.workspace.lock().unwrap() = Some(canon.clone());
    *state.rpc.lock().unwrap() = Some(RunningRpc {
        stdin,
        pid,
        bin: bin.display().to_string(),
        cwd: display_path(&canon),
        args: args.clone(),
    });

    // stdout: one JSON record per line -> `rpc-record`; non-JSON -> `rpc-log`.
    let app_out = app.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(v) => {
                    let _ = app_out.emit("rpc-record", v);
                }
                Err(_) => {
                    let _ = app_out.emit("rpc-log", json!({ "stream": "stdout", "line": trimmed }));
                }
            }
        }
    });
    // stderr: diagnostics/log lines -> `rpc-log`.
    let app_err = app.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = app_err.emit("rpc-log", json!({ "stream": "stderr", "line": line }));
        }
    });
    // wait: process exit -> clear state (if still the registered process) -> `rpc-exit`.
    let app_exit = app.clone();
    std::thread::spawn(move || {
        let status = child.wait();
        let (code, success) = match status {
            Ok(s) => (s.code(), s.success()),
            Err(_) => (None, false),
        };
        let st = app_exit.state::<AppState>();
        {
            let mut guard = st.rpc.lock().unwrap();
            if guard.as_ref().map(|r| r.pid) == Some(pid) {
                *guard = None;
            }
        }
        let _ = app_exit.emit("rpc-exit", json!({ "pid": pid, "code": code, "success": success }));
    });

    Ok(json!({
        "pid": pid,
        "bin": bin.display().to_string(),
        "cwd": display_path(&canon),
        "args": args,
    }))
}

#[tauri::command]
fn rpc_send(state: State<'_, AppState>, line: String) -> Result<Value, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty command".into());
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return Err("command must be a single JSON line".into());
    }
    let mut guard = state.rpc.lock().unwrap();
    let running = guard.as_mut().ok_or_else(|| "no rpc session is running".to_string())?;
    let mut payload = String::with_capacity(trimmed.len() + 1);
    payload.push_str(trimmed);
    payload.push('\n');
    running
        .stdin
        .write_all(payload.as_bytes())
        .and_then(|_| running.stdin.flush())
        .map_err(|e| format!("failed to write to sidecar: {e}"))?;
    Ok(json!({ "sent": true }))
}

#[tauri::command]
fn rpc_stop(state: State<'_, AppState>) -> Result<Value, String> {
    let running = state.rpc.lock().unwrap().take();
    match running {
        Some(r) => {
            // Dropping the child's stdin closes the pipe: the server finishes
            // draining events and exits on EOF.
            let pid = r.pid;
            drop(r);
            Ok(json!({ "stopping": true, "pid": pid }))
        }
        None => Ok(json!({ "stopping": false })),
    }
}

#[tauri::command]
fn rpc_status(state: State<'_, AppState>) -> Value {
    match state.rpc.lock().unwrap().as_ref() {
        Some(r) => json!({
            "running": true, "pid": r.pid, "bin": r.bin, "cwd": r.cwd, "args": r.args
        }),
        None => json!({ "running": false }),
    }
}

// ---------------------------------------------------------------------------
// Sessions / trust
// ---------------------------------------------------------------------------

#[tauri::command]
fn sessions_list(state: State<'_, AppState>) -> Result<Value, String> {
    let root = ws_root(&state)?;
    let bin = sidecar::resolve_tessera_bin()?;
    let args: Vec<String> = vec![
        "sessions".into(),
        "list".into(),
        "--json".into(),
        "--cwd".into(),
        display_path(&root),
    ];
    run_cli_json(&bin, &args)
}

#[tauri::command]
fn session_branch(
    state: State<'_, AppState>,
    session: String,
    upto: u64,
    mode: String,
) -> Result<Value, String> {
    let root = ws_root(&state)?;
    let bin = sidecar::resolve_tessera_bin()?;
    let mut args: Vec<String> = vec!["sessions".into()];
    match mode.as_str() {
        "fork" => {
            args.extend(["fork".into(), session, "--upto".into(), upto.to_string()]);
        }
        "rewind" => {
            args.extend(["rewind".into(), session, "--to".into(), upto.to_string()]);
        }
        other => return Err(format!("unknown mode `{other}` (use fork | rewind)")),
    }
    args.extend(["--json".into(), "--cwd".into(), display_path(&root)]);
    run_cli_json(&bin, &args)
}

#[tauri::command]
fn trust_status(state: State<'_, AppState>) -> Result<Value, String> {
    let root = ws_root(&state)?;
    Ok(trust_view(&root))
}

/// Query the provider account balance (delegates to `tessera balance --json`;
/// the API key stays in the CLI process environment, never crosses IPC).
#[tauri::command]
fn provider_balance(state: State<'_, AppState>) -> Result<Value, String> {
    let root = ws_root(&state)?;
    let bin = sidecar::resolve_tessera_bin()?;
    let args: Vec<String> = vec![
        "balance".into(),
        "--json".into(),
        "--cwd".into(),
        display_path(&root),
    ];
    run_cli_json_lenient(&bin, &args)
}

#[tauri::command]
fn trust_set(state: State<'_, AppState>, trusted: bool) -> Result<Value, String> {
    let root = ws_root(&state)?;
    let config_dir = tessera_config::default_config_dir();
    if trusted {
        tessera_config::allow_workspace(&root, &config_dir)
            .map_err(|e| format!("failed to trust workspace: {e}"))?;
    } else {
        tessera_config::revoke_workspace(&root, &config_dir)
            .map_err(|e| format!("failed to revoke trust: {e}"))?;
    }
    Ok(trust_view(&root))
}

// ---------------------------------------------------------------------------
// Search, skills and plugins (tessera-workspace)
// ---------------------------------------------------------------------------

/// Process-global file index cache keyed by workspace root. A new root
/// replaces the cached index; the same root reuses it (auto-refreshed by
/// `SharedIndex` after 5 s).
static SHARED_INDEX: OnceLock<Mutex<Option<(PathBuf, Arc<tessera_workspace::index::SharedIndex>)>>> =
    OnceLock::new();

fn shared_index_for(root: &Path) -> Arc<tessera_workspace::index::SharedIndex> {
    let cell = SHARED_INDEX.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock().unwrap();
    if let Some((cached_root, idx)) = guard.as_ref() {
        if cached_root == root {
            return idx.clone();
        }
    }
    // Start a recursive filesystem watcher so new/removed files appear without
    // waiting for the 5 s TTL fallback (falls back silently if watching fails).
    let idx = Arc::new(tessera_workspace::index::SharedIndex::with_watch(root));
    *guard = Some((root.to_path_buf(), idx.clone()));
    idx
}

/// Workspace root for skills/plugins commands: falls back to the process cwd
/// so the global catalog works even before a workspace is opened.
fn cwd_or_current(state: &AppState) -> PathBuf {
    ws_root(state).unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn search_files_in(root: &Path, query: &str, limit: Option<usize>) -> Result<Value, String> {
    let limit = limit.unwrap_or(50).clamp(1, 500);
    let idx = shared_index_for(root);
    let (matches, indexed) = idx.search(query, limit);
    let files: Vec<Value> = matches
        .iter()
        .map(|m| json!({ "path": m.path, "score": m.score, "indices": m.matched_indices }))
        .collect();
    Ok(json!({ "files": files, "indexed": indexed }))
}

fn search_content_in(
    root: &Path,
    query: &str,
    case_sensitive: Option<bool>,
    regex: Option<bool>,
    max_results: Option<usize>,
) -> Result<Value, String> {
    let max_results = max_results.unwrap_or(200).clamp(1, 1000);
    let r = tessera_workspace::index::search_content(
        root,
        query,
        case_sensitive.unwrap_or(false),
        regex.unwrap_or(false),
        max_results,
    )?;
    let matches: Vec<Value> = r
        .matches
        .iter()
        .map(|m| json!({ "path": m.path, "line": m.line, "col": m.col, "preview": m.preview }))
        .collect();
    Ok(json!({
        "matches": matches,
        "truncated": r.truncated,
        "files_scanned": r.files_scanned,
    }))
}

fn skills_list_in(cwd: &Path, config_dir: &Path) -> Result<Value, String> {
    let skills = tessera_workspace::skills::list_installed(cwd, config_dir);
    Ok(json!({ "skills": skills }))
}

fn skills_search_in(cwd: &Path, config_dir: &Path, query: &str) -> Result<Value, String> {
    let results = tessera_workspace::skills::search(cwd, config_dir, query);
    Ok(json!({ "results": results }))
}

fn skills_install_in(
    cwd: &Path,
    config_dir: &Path,
    name: Option<String>,
    path: Option<String>,
    url: Option<String>,
) -> Result<Value, String> {
    let installed = tessera_workspace::skills::install(
        cwd,
        config_dir,
        name.as_deref(),
        path.as_deref(),
        url.as_deref(),
    )?;
    Ok(json!({ "installed": installed }))
}

fn skills_remove_in(cwd: &Path, config_dir: &Path, name: &str) -> Result<Value, String> {
    let removed = tessera_workspace::skills::remove(cwd, config_dir, name)?;
    Ok(json!({ "removed": removed }))
}

fn plugins_list_in(cwd: &Path, config_dir: &Path) -> Result<Value, String> {
    let plugins = tessera_workspace::plugins::list(cwd, config_dir);
    Ok(json!({ "plugins": plugins }))
}

fn plugins_search_in(cwd: &Path, config_dir: &Path, query: &str) -> Result<Value, String> {
    let results = tessera_workspace::plugins::search(cwd, config_dir, query);
    Ok(json!({ "results": results }))
}

fn plugins_install_in(
    cwd: &Path,
    config_dir: &Path,
    name: Option<String>,
    path: Option<String>,
    url: Option<String>,
) -> Result<Value, String> {
    let installed = tessera_workspace::plugins::install(
        cwd,
        config_dir,
        name.as_deref(),
        path.as_deref(),
        url.as_deref(),
    )?;
    Ok(json!({ "installed": installed }))
}

fn plugins_remove_in(cwd: &Path, config_dir: &Path, name: &str) -> Result<Value, String> {
    let removed = tessera_workspace::plugins::remove(cwd, config_dir, name)?;
    Ok(json!({ "removed": removed }))
}

fn plugins_set_enabled_in(config_dir: &Path, name: &str, enabled: bool) -> Result<Value, String> {
    let plugin = tessera_workspace::plugins::set_enabled(config_dir, name, enabled)?;
    Ok(json!({ "plugin": plugin }))
}

/// Fast fuzzy file search over a lazily built, in-memory workspace index.
/// Returns `{ files: [{ path, score, indices }], indexed }`.
#[tauri::command]
fn search_files(state: State<'_, AppState>, query: String, limit: Option<usize>) -> Result<Value, String> {
    let root = ws_root(&state)?;
    search_files_in(&root, &query, limit)
}

/// Full-text / regex search across workspace files (skips binary + ignored
/// dirs). Returns `{ matches: [{ path, line, col, preview }], truncated, files_scanned }`.
#[tauri::command(rename_all = "snake_case")]
fn search_content(
    state: State<'_, AppState>,
    query: String,
    case_sensitive: Option<bool>,
    regex: Option<bool>,
    max_results: Option<usize>,
) -> Result<Value, String> {
    let root = ws_root(&state)?;
    search_content_in(&root, &query, case_sensitive, regex, max_results)
}

#[tauri::command]
fn skills_list(state: State<'_, AppState>) -> Result<Value, String> {
    let cwd = cwd_or_current(&state);
    skills_list_in(&cwd, &tessera_workspace::config_dir())
}

#[tauri::command]
fn skills_search(state: State<'_, AppState>, query: String) -> Result<Value, String> {
    let cwd = cwd_or_current(&state);
    skills_search_in(&cwd, &tessera_workspace::config_dir(), &query)
}

#[tauri::command]
fn skills_install(
    state: State<'_, AppState>,
    name: Option<String>,
    path: Option<String>,
    url: Option<String>,
) -> Result<Value, String> {
    let cwd = cwd_or_current(&state);
    skills_install_in(&cwd, &tessera_workspace::config_dir(), name, path, url)
}

#[tauri::command]
fn skills_remove(state: State<'_, AppState>, name: String) -> Result<Value, String> {
    let cwd = cwd_or_current(&state);
    skills_remove_in(&cwd, &tessera_workspace::config_dir(), &name)
}

#[tauri::command]
fn plugins_list(state: State<'_, AppState>) -> Result<Value, String> {
    let cwd = cwd_or_current(&state);
    plugins_list_in(&cwd, &tessera_workspace::config_dir())
}

#[tauri::command]
fn plugins_search(state: State<'_, AppState>, query: String) -> Result<Value, String> {
    let cwd = cwd_or_current(&state);
    plugins_search_in(&cwd, &tessera_workspace::config_dir(), &query)
}

#[tauri::command]
fn plugins_install(
    state: State<'_, AppState>,
    name: Option<String>,
    path: Option<String>,
    url: Option<String>,
) -> Result<Value, String> {
    let cwd = cwd_or_current(&state);
    plugins_install_in(&cwd, &tessera_workspace::config_dir(), name, path, url)
}

#[tauri::command]
fn plugins_remove(state: State<'_, AppState>, name: String) -> Result<Value, String> {
    let cwd = cwd_or_current(&state);
    plugins_remove_in(&cwd, &tessera_workspace::config_dir(), &name)
}

#[tauri::command]
fn plugins_set_enabled(state: State<'_, AppState>, name: String, enabled: bool) -> Result<Value, String> {
    let _ = &state;
    plugins_set_enabled_in(&tessera_workspace::config_dir(), &name, enabled)
}

// ---------------------------------------------------------------------------
// Symbols, git diff and session search
// ---------------------------------------------------------------------------

/// Process-global symbol index cache keyed by workspace root (watched + 5 s TTL).
static SHARED_SYMBOLS: OnceLock<Mutex<Option<(PathBuf, Arc<tessera_workspace::symbols::SharedSymbolIndex>)>>> =
    OnceLock::new();

fn shared_symbols_for(root: &Path) -> Arc<tessera_workspace::symbols::SharedSymbolIndex> {
    let cell = SHARED_SYMBOLS.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock().unwrap();
    if let Some((cached_root, idx)) = guard.as_ref() {
        if cached_root == root {
            return idx.clone();
        }
    }
    let idx = Arc::new(tessera_workspace::symbols::SharedSymbolIndex::with_watch(root));
    *guard = Some((root.to_path_buf(), idx.clone()));
    idx
}

fn search_symbols_in(root: &Path, query: &str, limit: Option<usize>) -> Value {
    let limit = limit.unwrap_or(50).clamp(1, 500);
    let idx = shared_symbols_for(root);
    let (symbols, indexed) = idx.search(query, limit);
    json!({ "symbols": symbols, "indexed": indexed })
}

fn git_capture(root: &Path, args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output().ok()
}

#[derive(Default)]
struct DiffHunkAcc {
    header: String,
    old_start: u64,
    old_lines: u64,
    new_start: u64,
    new_lines: u64,
    lines: Vec<Value>,
}

#[derive(Default)]
struct DiffFileAcc {
    path: String,
    old_path: Option<String>,
    status: String,
    additions: u64,
    deletions: u64,
    hunks: Vec<Value>,
    hunk: Option<DiffHunkAcc>,
}

fn parse_hunk_header(raw: &str) -> Option<DiffHunkAcc> {
    let inner = raw.strip_prefix("@@ ")?;
    let end = inner.find(" @@")?;
    let specs: Vec<&str> = inner[..end].split_whitespace().collect();
    if specs.len() < 2 {
        return None;
    }
    let parse_spec = |s: &str| -> Option<(u64, u64)> {
        let s = s.strip_prefix('-').or_else(|| s.strip_prefix('+'))?;
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (old_start, old_lines) = parse_spec(specs[0])?;
    let (new_start, new_lines) = parse_spec(specs[1])?;
    Some(DiffHunkAcc {
        header: raw.to_string(),
        old_start,
        old_lines,
        new_start,
        new_lines,
        lines: Vec::new(),
    })
}

fn hunk_json(h: DiffHunkAcc) -> Value {
    json!({
        "header": h.header,
        "old_start": h.old_start,
        "old_lines": h.old_lines,
        "new_start": h.new_start,
        "new_lines": h.new_lines,
        "lines": h.lines,
    })
}

fn finish_file(f: &mut DiffFileAcc, out: &mut Vec<Value>) {
    if let Some(h) = f.hunk.take() {
        f.hunks.push(hunk_json(h));
    }
    if f.path.is_empty() {
        return;
    }
    let status = if f.status.is_empty() { "modified" } else { f.status.as_str() };
    out.push(json!({
        "path": f.path,
        "old_path": f.old_path,
        "status": status,
        "additions": f.additions,
        "deletions": f.deletions,
        "hunks": f.hunks,
    }));
}

/// Parse a unified `git diff --no-color` into structured JSON (files → hunks → lines).
fn parse_unified_diff(text: &str) -> Vec<Value> {
    let mut files: Vec<Value> = Vec::new();
    let mut cur: Option<DiffFileAcc> = None;
    let mut in_hunk = false;
    let mut old_no: u64 = 0;
    let mut new_no: u64 = 0;
    for raw in text.lines() {
        let raw = raw.trim_end_matches('\r');
        if let Some(rest) = raw.strip_prefix("diff --git ") {
            if let Some(mut f) = cur.take() {
                finish_file(&mut f, &mut files);
            }
            let mut acc = DiffFileAcc { status: "modified".into(), ..Default::default() };
            if let Some(pos) = rest.rfind(" b/") {
                acc.old_path = Some(rest[..pos].trim_start_matches("a/").to_string());
                acc.path = rest[pos + 3..].to_string();
            } else {
                acc.path = rest.to_string();
            }
            cur = Some(acc);
            in_hunk = false;
            continue;
        }
        let Some(f) = cur.as_mut() else { continue };
        if raw.starts_with("new file mode") {
            f.status = "added".into();
            continue;
        }
        if raw.starts_with("deleted file mode") {
            f.status = "deleted".into();
            continue;
        }
        if let Some(p) = raw.strip_prefix("rename from ") {
            f.old_path = Some(p.to_string());
            if f.status == "modified" {
                f.status = "renamed".into();
            }
            continue;
        }
        if let Some(p) = raw.strip_prefix("rename to ") {
            f.path = p.to_string();
            if f.status == "modified" {
                f.status = "renamed".into();
            }
            continue;
        }
        if in_hunk {
            if raw.starts_with('\\') {
                continue;
            }
            let (kind, text) = if let Some(t) = raw.strip_prefix('+') {
                ("add", t)
            } else if let Some(t) = raw.strip_prefix('-') {
                ("del", t)
            } else if let Some(t) = raw.strip_prefix(' ') {
                ("ctx", t)
            } else if raw.is_empty() {
                ("ctx", "")
            } else {
                continue;
            };
            if let Some(h) = f.hunk.as_mut() {
                match kind {
                    "add" => {
                        h.lines.push(json!({"kind": "add", "old_line": null, "new_line": new_no, "text": text}));
                        f.additions += 1;
                        new_no += 1;
                    }
                    "del" => {
                        h.lines.push(json!({"kind": "del", "old_line": old_no, "new_line": null, "text": text}));
                        f.deletions += 1;
                        old_no += 1;
                    }
                    _ => {
                        h.lines.push(json!({"kind": "ctx", "old_line": old_no, "new_line": new_no, "text": text}));
                        old_no += 1;
                        new_no += 1;
                    }
                }
            }
            continue;
        }
        if let Some(p) = raw.strip_prefix("--- ") {
            if p == "/dev/null" {
                f.old_path = None;
                if f.status == "modified" {
                    f.status = "added".into();
                }
            } else {
                f.old_path = Some(p.trim_start_matches("a/").to_string());
            }
            continue;
        }
        if let Some(p) = raw.strip_prefix("+++ ") {
            if p == "/dev/null" {
                if f.status == "modified" {
                    f.status = "deleted".into();
                }
            } else {
                f.path = p.trim_start_matches("b/").to_string();
            }
            continue;
        }
        if raw.starts_with("@@ ") {
            if let Some(h) = f.hunk.take() {
                f.hunks.push(hunk_json(h));
            }
            if let Some(h) = parse_hunk_header(raw) {
                old_no = h.old_start;
                new_no = h.new_start;
                f.hunk = Some(h);
                in_hunk = true;
            }
        }
    }
    if let Some(mut f) = cur.take() {
        finish_file(&mut f, &mut files);
    }
    files
}

/// Structured `git diff` for the working tree (default), staged index, or the
/// current branch against its upstream/base. Not a git repo → empty `files`.
fn git_diff_in(root: &Path, scope: Option<&str>) -> Value {
    let scope = match scope.unwrap_or("working").trim() {
        "staged" => "staged",
        "branch" => "branch",
        _ => "working",
    };
    let empty = json!({"scope": scope, "files": [], "truncated": false});
    if !root.is_dir() {
        return empty;
    }
    let inside = git_capture(root, &["rev-parse", "--is-inside-work-tree"])
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false);
    if !inside {
        return empty;
    }
    let out = match scope {
        "staged" => git_capture(root, &["diff", "--cached", "--no-color"]),
        "branch" => {
            let base = git_capture(root, &["merge-base", "HEAD", "@{u}"])
                .and_then(|o| {
                    if o.status.success() {
                        Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
                    } else {
                        None
                    }
                })
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    ["origin/HEAD", "origin/main", "main", "master"].iter().find_map(|r| {
                        let o = git_capture(root, &["rev-parse", "--verify", r])?;
                        if o.status.success() {
                            Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
                        } else {
                            None
                        }
                    })
                });
            match base {
                Some(b) => git_capture(root, &["diff", "--no-color", &format!("{b}...HEAD")]),
                None => git_capture(root, &["diff", "--no-color", "HEAD"]),
            }
        }
        _ => git_capture(root, &["diff", "--no-color"]),
    };
    let Some(out) = out else { return empty };
    if !out.status.success() {
        return empty;
    }
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    let mut truncated = false;
    const MAX_DIFF_BYTES: usize = 512 * 1024;
    if text.len() > MAX_DIFF_BYTES {
        // Cut at the last complete line before the cap so parsing stays clean.
        let mut cut = text[..MAX_DIFF_BYTES].rfind('\n').unwrap_or(MAX_DIFF_BYTES);
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        truncated = true;
    }
    let files = parse_unified_diff(&text);
    json!({"scope": scope, "files": files, "truncated": truncated})
}

fn sessions_search_in(root: &Path, query: &str, limit: Option<usize>) -> Value {
    let hits = tessera_workspace::sessions::search_sessions(root, query, limit.unwrap_or(50));
    json!({ "hits": hits })
}

/// Fuzzy workspace symbol search (functions/types/classes/... across the repo).
/// Returns `{ symbols: [{ name, kind, path, line, col }], indexed }`.
#[tauri::command]
fn search_symbols(state: State<'_, AppState>, query: String, limit: Option<usize>) -> Result<Value, String> {
    let root = ws_root(&state)?;
    Ok(search_symbols_in(&root, &query, limit))
}

/// Parsed git diff (`scope`: working | staged | branch). `root` must be inside
/// the workspace (used for task worktrees); defaults to the workspace root.
#[tauri::command]
fn git_diff(state: State<'_, AppState>, scope: Option<String>, root: Option<String>) -> Result<Value, String> {
    let ws = ws_root(&state)?;
    let target = match root.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => {
            let cand = PathBuf::from(r);
            let ws_c = std::fs::canonicalize(&ws).unwrap_or_else(|_| ws.clone());
            let cand_c = std::fs::canonicalize(&cand).unwrap_or_else(|_| cand.clone());
            if !cand_c.starts_with(&ws_c) {
                return Err(format!("root must be inside the workspace: {}", ws.display()));
            }
            cand_c
        }
        None => ws,
    };
    Ok(git_diff_in(&target, scope.as_deref()))
}

/// Full-text search across `.tessera/sessions/*/events.jsonl`.
/// Returns `{ hits: [{ session_id, seq, kind, snippet }] }`.
#[tauri::command]
fn sessions_search(state: State<'_, AppState>, query: String, limit: Option<usize>) -> Result<Value, String> {
    let root = ws_root(&state)?;
    Ok(sessions_search_in(&root, &query, limit))
}

// ---------------------------------------------------------------------------
// Debug adapter (DAP) session — powers the desktop UI Debug panel.
//
// One global session lives in `AppState.debug`. The host owns the adapter child
// process (via tessera-dap) and mirrors the CLI's `debug_program` flow:
// spawn adapter -> initialize -> launch (pending) -> setBreakpoints ->
// setExceptionBreakpoints -> configurationDone -> finish_launch -> waitStopped.
// The frontend drives stepping / evaluation through `debug_action`.
// ---------------------------------------------------------------------------

const DEBUG_LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);
const DEBUG_ACTION_TIMEOUT_MS: u64 = 15_000;
const DEBUG_MAX_VARS: usize = 40;

/// Active debug session (one at a time). `state` is "running" | "stopped" |
/// "exited"; `last_stopped` is the most recent stop summary (null while
/// running or after exit).
struct HostDebugSession {
    client: tessera_dap::DapClient,
    adapter: String,
    program: String,
    breakpoints: Value,
    thread_id: i64,
    frame_id: i64,
    last_stopped: Value,
    state: &'static str,
    exited: Option<Value>,
}

#[derive(serde::Deserialize)]
struct DebugBreakpointInput {
    path: String,
    line: u32,
}

struct DebugLaunchParams {
    program: String,
    args: Vec<String>,
    cwd: Option<String>,
    adapter: Option<String>,
    breakpoints: Vec<(String, u32)>,
    stop_on_entry: bool,
}

/// Same adapter-id heuristic as `tessera_dap::debug_program`.
fn debug_adapter_id(program: &str, args: &[String]) -> String {
    let joined = format!("{program} {}", args.join(" ")).to_lowercase();
    if joined.contains("debugpy") {
        "debugpy".to_string()
    } else if joined.contains("lldb-dap") {
        "lldb-dap".to_string()
    } else if joined.contains("fake-dap") {
        "tessera-fake-dap".to_string()
    } else {
        "dap".to_string()
    }
}

fn debug_resolve_path(root: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw.trim());
    if p.is_absolute() {
        p
    } else {
        root.join(p)
    }
}

fn debug_frame_json(frame: &Value) -> Value {
    json!({
        "id": frame.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
        "name": frame.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
        "path": frame.pointer("/source/path").and_then(|v| v.as_str()).unwrap_or(""),
        "line": frame.get("line").and_then(|v| v.as_i64()).unwrap_or(0),
        "column": frame.get("column").and_then(|v| v.as_i64()).unwrap_or(0),
    })
}

/// `wait_stopped` errors that mean the debuggee (or its adapter) ended.
fn debug_is_exit_error(e: &str) -> bool {
    e == "program terminated" || e.starts_with("program exited") || e == "debug adapter exited"
}

/// Stop summary shaped for the Debug panel: like `tessera_dap::describe_stop`
/// but `frames` is the full frame array (not a count) and `frame` is its top.
async fn debug_stop_info(client: &tessera_dap::DapClient, stop: &tessera_dap::StoppedEvent, fallback_thread: i64) -> Value {
    let thread_id = stop.thread_id.unwrap_or(fallback_thread);
    let mut info = tessera_dap::describe_stop(client, stop, DEBUG_MAX_VARS).await;
    info["thread_id"] = json!(thread_id);
    let frames: Vec<Value> = client
        .stack_trace(thread_id)
        .await
        .unwrap_or_default()
        .iter()
        .map(debug_frame_json)
        .collect();
    if let Some(top) = frames.first() {
        info["frame"] = top.clone();
    }
    info["frames"] = Value::Array(frames);
    info
}

/// Locals from the "Locals" scope (or the first scope) of `frame_id`.
async fn debug_locals(client: &tessera_dap::DapClient, frame_id: i64) -> Result<Vec<Value>, String> {
    let scopes = client.scopes(frame_id).await?;
    let scope = scopes
        .iter()
        .find(|s| {
            s.get("name")
                .and_then(|n| n.as_str())
                .map(|n| n.eq_ignore_ascii_case("locals"))
                .unwrap_or(false)
        })
        .or_else(|| scopes.first());
    let Some(reference) = scope.and_then(|s| s.get("variablesReference")).and_then(|v| v.as_i64()) else {
        return Ok(Vec::new());
    };
    let vars = client.variables(reference).await?;
    Ok(vars
        .iter()
        .take(200)
        .map(|v| {
            json!({
                "name": v.get("name").and_then(|n| n.as_str()).unwrap_or(""),
                "value": v.get("value").and_then(|n| n.as_str()).unwrap_or(""),
                "type": v.get("type").and_then(|n| n.as_str()).unwrap_or(""),
            })
        })
        .collect())
}

fn debug_state_json(session: Option<&HostDebugSession>) -> Value {
    match session {
        None => json!({
            "running": false,
            "state": "idle",
            "adapter": Value::Null,
            "program": Value::Null,
            "breakpoints": {"verified": 0, "total": 0, "items": []},
            "stopped": Value::Null,
            "exited": Value::Null,
        }),
        Some(s) => json!({
            "running": s.state != "exited",
            "state": s.state,
            "adapter": s.adapter,
            "program": s.program,
            "breakpoints": s.breakpoints,
            "stopped": if s.last_stopped.is_null() { Value::Null } else { s.last_stopped.clone() },
            "exited": s.exited.clone().unwrap_or(Value::Null),
        }),
    }
}

async fn debug_launch_impl(
    slot: &tauri::async_runtime::Mutex<Option<HostDebugSession>>,
    root: &Path,
    params: DebugLaunchParams,
) -> Result<Value, String> {
    let program_raw = params.program.trim().to_string();
    if program_raw.is_empty() {
        return Err("program is required".into());
    }
    let program_path = debug_resolve_path(root, &program_raw);
    let cwd_path = match params.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => debug_resolve_path(root, c),
        None => root.to_path_buf(),
    };
    // Adapter precedence: explicit `adapter` > TESSERA_DAP_ADAPTER > by extension
    // (`adapter_command` already checks TESSERA_DAP_ADAPTER before the extension).
    let (adapter_prog, adapter_args) = match params.adapter.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => tessera_dap::split_command_line(a),
        None => tessera_dap::adapter_command(&program_path).ok_or_else(|| {
            format!(
                "no debug adapter configured for `{program_raw}` (install debugpy for Python or lldb-dap, or set TESSERA_DAP_ADAPTER)"
            )
        })?,
    };
    if adapter_prog.trim().is_empty() {
        return Err("empty debug adapter command".into());
    }
    let adapter_id = debug_adapter_id(&adapter_prog, &adapter_args);

    let mut guard = slot.lock().await;
    // Launching replaces any existing session.
    if let Some(old) = guard.take() {
        old.client.disconnect(true).await;
    }

    let client = tessera_dap::DapClient::spawn(&adapter_prog, &adapter_args)?;
    enum Launched {
        Stopped { stopped: Value, thread_id: i64, frame_id: i64 },
        Exited { exited: Value },
    }
    let run: Result<(Value, Launched), String> = async {
        client.initialize("tessera", &adapter_id, Some(&cwd_path)).await?;
        let pending = client
            .launch_begin(&program_path, &params.args, &cwd_path, Some(params.stop_on_entry))
            .await?;

        // Group breakpoints by resolved file path; keep the caller's order and
        // raw path strings in the items list so the UI can match them.
        let total = params.breakpoints.len();
        let mut items: Vec<Value> = params
            .breakpoints
            .iter()
            .map(|(path, line)| json!({"path": path, "line": line, "verified": false}))
            .collect();
        let mut groups: Vec<(PathBuf, Vec<usize>)> = Vec::new();
        for (i, (raw, _)) in params.breakpoints.iter().enumerate() {
            let abs = debug_resolve_path(root, raw);
            match groups.iter_mut().find(|(p, _)| *p == abs) {
                Some((_, idxs)) => idxs.push(i),
                None => groups.push((abs, vec![i])),
            }
        }
        let mut verified: u64 = 0;
        for (abs, idxs) in &groups {
            let lines: Vec<u32> = idxs.iter().map(|&i| params.breakpoints[i].1).collect();
            let res = client.set_breakpoints(abs, &lines).await?;
            for (j, &i) in idxs.iter().enumerate() {
                let ok = res
                    .get(j)
                    .and_then(|b| b.get("verified"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                items[i]["verified"] = json!(ok);
                if ok {
                    verified += 1;
                }
            }
        }
        let breakpoints = json!({"verified": verified, "total": total, "items": items});
        let _ = client.set_exception_breakpoints(vec![]).await;
        client.configuration_done().await?;
        tessera_dap::finish_launch(pending, Duration::from_millis(1500)).await?;
        match client.wait_stopped(DEBUG_LAUNCH_TIMEOUT).await {
            Ok(stop) => {
                let thread_id = stop.thread_id.unwrap_or(1);
                let info = debug_stop_info(&client, &stop, thread_id).await;
                let frame_id = info.pointer("/frame/id").and_then(|v| v.as_i64()).unwrap_or(0);
                Ok((breakpoints, Launched::Stopped { stopped: info, thread_id, frame_id }))
            }
            Err(e) if debug_is_exit_error(&e) => {
                let exited = json!({"detail": e, "code": client.exit_code()});
                Ok((breakpoints, Launched::Exited { exited }))
            }
            Err(e) => Err(e),
        }
    }
    .await;

    match run {
        Ok((breakpoints, Launched::Stopped { stopped, thread_id, frame_id })) => {
            let program_display = display_path(&program_path);
            let out = json!({
                "running": true,
                "state": "stopped",
                "adapter": adapter_id,
                "program": program_display,
                "breakpoints": breakpoints,
                "stopped": stopped.clone(),
            });
            *guard = Some(HostDebugSession {
                client,
                adapter: adapter_id,
                program: program_display,
                breakpoints,
                thread_id,
                frame_id,
                last_stopped: stopped,
                state: "stopped",
                exited: None,
            });
            Ok(out)
        }
        Ok((breakpoints, Launched::Exited { exited })) => {
            let program_display = display_path(&program_path);
            let out = json!({
                "running": false,
                "state": "exited",
                "adapter": adapter_id,
                "program": program_display,
                "breakpoints": breakpoints,
                "exited": exited.clone(),
            });
            *guard = Some(HostDebugSession {
                client,
                adapter: adapter_id,
                program: program_display,
                breakpoints,
                thread_id: 1,
                frame_id: 0,
                last_stopped: Value::Null,
                state: "exited",
                exited: Some(exited),
            });
            Ok(out)
        }
        Err(e) => {
            client.disconnect(true).await;
            Err(e)
        }
    }
}

async fn debug_action_impl(
    slot: &tauri::async_runtime::Mutex<Option<HostDebugSession>>,
    action: &str,
    expression: Option<&str>,
    frame_id: Option<i64>,
    thread_id: Option<i64>,
    timeout_ms: Option<u64>,
) -> Result<Value, String> {
    let action = action.trim();
    let mut guard = slot.lock().await;
    if action == "status" {
        return Ok(debug_state_json(guard.as_ref()));
    }
    if action == "terminate" {
        let Some(sess) = guard.take() else {
            return Err("no active debug session".into());
        };
        sess.client.disconnect(true).await;
        return Ok(json!({"running": false}));
    }
    let Some(sess) = guard.as_mut() else {
        return Err("no active debug session".into());
    };
    match action {
        "threads" => {
            let threads = sess.client.threads().await?;
            let list: Vec<Value> = threads
                .iter()
                .map(|t| {
                    json!({
                        "id": t.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                        "name": t.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                    })
                })
                .collect();
            Ok(json!({"threads": list}))
        }
        "stack" => {
            if sess.state != "stopped" {
                return Err(format!(
                    "cannot read the call stack while the debuggee is {}; pause or stop it first",
                    sess.state
                ));
            }
            let tid = thread_id.unwrap_or(sess.thread_id);
            let frames: Vec<Value> = sess
                .client
                .stack_trace(tid)
                .await?
                .iter()
                .map(debug_frame_json)
                .collect();
            Ok(json!({"frames": frames, "thread_id": tid}))
        }
        "locals" => {
            if sess.state != "stopped" {
                return Err(format!(
                    "cannot read variables while the debuggee is {}; pause or stop it first",
                    sess.state
                ));
            }
            let fid = frame_id.unwrap_or(sess.frame_id);
            if fid <= 0 {
                return Err("no stack frame selected".into());
            }
            let locals = debug_locals(&sess.client, fid).await?;
            Ok(json!({"locals": locals, "frame_id": fid}))
        }
        "eval" => {
            let expr = expression.unwrap_or("").trim().to_string();
            if expr.is_empty() {
                return Err("expression is required".into());
            }
            let fid = match frame_id {
                Some(f) if f > 0 => Some(f),
                _ if sess.state == "stopped" && sess.frame_id > 0 => Some(sess.frame_id),
                _ => None,
            };
            // Adapter evaluation errors are returned inline (Ok + `error`) so the
            // panel can show them next to the expression instead of as a toast.
            match sess.client.evaluate(&expr, fid, Some("repl")).await {
                Ok(result) => Ok(json!({"expression": expr, "result": result})),
                Err(e) => Ok(json!({"expression": expr, "error": e})),
            }
        }
        "continue" | "next" | "step_in" | "step_out" | "pause" => {
            if sess.state == "exited" {
                return Err("the debuggee has exited; launch the program again".into());
            }
            if action == "pause" {
                if sess.state != "running" {
                    return Err("cannot pause: the program is already stopped".into());
                }
            } else if sess.state != "stopped" {
                return Err(format!("cannot {action}: the program is running"));
            }
            let tid = thread_id.unwrap_or(sess.thread_id);
            match action {
                "continue" => sess.client.continue_(tid).await?,
                "next" => sess.client.next(tid).await?,
                "step_in" => sess.client.step_in(tid).await?,
                "step_out" => sess.client.step_out(tid).await?,
                "pause" => sess.client.pause(tid).await?,
                _ => unreachable!(),
            }
            let wait = Duration::from_millis(timeout_ms.unwrap_or(DEBUG_ACTION_TIMEOUT_MS).clamp(100, 120_000));
            match sess.client.wait_stopped(wait).await {
                Ok(stop) => {
                    let st_tid = stop.thread_id.unwrap_or(tid);
                    let info = debug_stop_info(&sess.client, &stop, st_tid).await;
                    let fid = info.pointer("/frame/id").and_then(|v| v.as_i64()).unwrap_or(0);
                    sess.state = "stopped";
                    sess.thread_id = st_tid;
                    sess.frame_id = fid;
                    sess.last_stopped = info.clone();
                    sess.exited = None;
                    Ok(json!({"running": true, "state": "stopped", "stopped": info}))
                }
                Err(e) if debug_is_exit_error(&e) => {
                    let exited = json!({"detail": e, "code": sess.client.exit_code()});
                    sess.state = "exited";
                    sess.last_stopped = Value::Null;
                    sess.exited = Some(exited.clone());
                    Ok(json!({"running": false, "state": "exited", "exited": exited}))
                }
                Err(e) if e.starts_with("timed out after") => {
                    sess.state = "running";
                    sess.last_stopped = Value::Null;
                    Ok(json!({"running": true, "state": "running", "note": e}))
                }
                Err(e) => Err(e),
            }
        }
        other => Err(format!(
            "unknown debug action `{other}` (expected continue|next|step_in|step_out|pause|stack|locals|eval|threads|terminate|status)"
        )),
    }
}

/// Start a DAP debug session on `program` (resolved against the workspace
/// root). `adapter` overrides TESSERA_DAP_ADAPTER / extension detection.
/// Replaces any previous session. Returns
/// `{running, state, adapter, program, breakpoints:{verified,total,items}, stopped?|exited?}`.
#[tauri::command(rename_all = "snake_case")]
async fn debug_launch(
    state: State<'_, AppState>,
    program: String,
    args: Option<Vec<String>>,
    cwd: Option<String>,
    adapter: Option<String>,
    breakpoints: Option<Vec<DebugBreakpointInput>>,
    stop_on_entry: Option<bool>,
) -> Result<Value, String> {
    let root = ws_root(&state)?;
    let params = DebugLaunchParams {
        program,
        args: args.unwrap_or_default(),
        cwd,
        adapter,
        breakpoints: breakpoints
            .unwrap_or_default()
            .into_iter()
            .map(|b| (b.path, b.line))
            .collect(),
        stop_on_entry: stop_on_entry.unwrap_or(false),
    };
    debug_launch_impl(&state.debug, &root, params).await
}

/// Drive the active debug session. `action` is one of
/// `continue | next | step_in | step_out | pause | stack | locals | eval |
/// threads | terminate | status`.
#[tauri::command(rename_all = "snake_case")]
async fn debug_action(
    state: State<'_, AppState>,
    action: String,
    expression: Option<String>,
    frame_id: Option<i64>,
    thread_id: Option<i64>,
    timeout_ms: Option<u64>,
) -> Result<Value, String> {
    debug_action_impl(
        &state.debug,
        &action,
        expression.as_deref(),
        frame_id,
        thread_id,
        timeout_ms,
    )
    .await
}

/// Snapshot of the current debug session (or `{running:false, state:"idle"}`
/// when none exists): `{running, state, adapter, program, breakpoints, stopped, exited}`.
#[tauri::command]
async fn debug_state(state: State<'_, AppState>) -> Result<Value, String> {
    let guard = state.debug.lock().await;
    Ok(debug_state_json(guard.as_ref()))
}

fn main() {
    tauri::Builder::default()
        .manage(AppState::default())
        .setup(|app| {
            // Size the first window to ~86% of the current monitor (capped 980..1560 x 640..980,
            // never above 92%/90% of the screen) and center it, so the first open is a balanced
            // wide window on any DPI/scale rather than a narrow full-height strip.
            if let Some(win) = app.get_webview_window("main") {
                if let Ok(Some(mon)) = win.current_monitor() {
                    let scale = mon.scale_factor();
                    let size = mon.size();
                    let lw = size.width as f64 / scale;
                    let lh = size.height as f64 / scale;
                    let w = (lw * 0.86).clamp(980.0, 1560.0).min(lw * 0.92);
                    let h = (lh * 0.86).clamp(640.0, 980.0).min(lh * 0.90);
                    let _ = win.set_size(tauri::LogicalSize::new(w.round(), h.round()));
                    let _ = win.center();
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            ws_set_root,
            ws_get_root,
            fs_list,
            fs_read,
            fs_write,
            office_preview,
            rpc_start,
            rpc_send,
            rpc_stop,
            rpc_status,
            sessions_list,
            session_branch,
            trust_status,
            trust_set,
            provider_balance,
            search_files,
            search_content,
            skills_list,
            skills_search,
            skills_install,
            skills_remove,
            plugins_list,
            plugins_search,
            plugins_install,
            plugins_remove,
            plugins_set_enabled,
            search_symbols,
            git_diff,
            sessions_search,
            debug_launch,
            debug_action,
            debug_state
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                let st = window.state::<AppState>();
                let taken = st.rpc.lock().unwrap().take();
                // closing stdin lets `tessera rpc` exit cleanly
                drop(taken);
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Tessera desktop");
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tessera_host_{tag}_{}_{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    #[test]
    fn search_files_and_content_commands_work() {
        let root = tmp_dir("search");
        write(&root, "src/main.rs", "fn main() {\n    // TODO fix me\n}\n");
        write(&root, "README.md", "hello world\n");
        write(&root, "target/ignored.txt", "TODO fix me");
        write(&root, "bin.dat", "TODO\0binary");

        let r = search_files_in(&root, "main", None).unwrap();
        let files = r["files"].as_array().unwrap();
        assert_eq!(files[0]["path"], "src/main.rs");
        assert!(files[0]["indices"].as_array().unwrap().len() == 4);
        // README.md + src/main.rs + bin.dat are indexed (target/ is ignored).
        assert_eq!(r["indexed"], 3);
        // Limit + empty query.
        let r = search_files_in(&root, "", Some(1)).unwrap();
        assert_eq!(r["files"].as_array().unwrap().len(), 1);
        // Unknown workspace root yields an empty index, not an error.
        let missing = root.join("does-not-exist");
        let r = search_files_in(&missing, "x", None).unwrap();
        assert_eq!(r["indexed"], 0);
        assert!(r["files"].as_array().unwrap().is_empty());

        let r = search_content_in(&root, "TODO", Some(true), Some(false), None).unwrap();
        let matches = r["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 1, "{r}");
        assert_eq!(matches[0]["path"], "src/main.rs");
        assert_eq!(matches[0]["line"], 2);
        assert_eq!(matches[0]["col"], 8);
        assert!(matches[0]["preview"].as_str().unwrap().contains("TODO fix me"));
        assert_eq!(r["truncated"], false);
        assert_eq!(r["files_scanned"], 2);

        // Default is case-insensitive.
        let r = search_content_in(&root, "todo", None, None, None).unwrap();
        assert_eq!(r["matches"].as_array().unwrap().len(), 1);

        // Regex mode.
        let r = search_content_in(&root, r"fix\s+me", Some(false), Some(true), Some(10)).unwrap();
        assert_eq!(r["matches"].as_array().unwrap().len(), 1);
        // Invalid regex and empty query surface as errors.
        assert!(search_content_in(&root, "(", None, Some(true), None).is_err());
        assert!(search_content_in(&root, "  ", None, None, None).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skills_commands_list_search_install_remove() {
        let root = tmp_dir("skills");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();

        let r = skills_list_in(&cwd, &cfg).unwrap();
        assert!(r["skills"].as_array().unwrap().is_empty());

        let r = skills_search_in(&cwd, &cfg, "").unwrap();
        let results = r["results"].as_array().unwrap();
        assert!(results.iter().any(|e| e["name"] == "commit-message" && e["installed"] == false));
        assert!(results.iter().all(|e| e["source"] == "builtin"));

        let r = skills_search_in(&cwd, &cfg, "debug").unwrap();
        assert_eq!(r["results"][0]["name"], "systematic-debugging");

        let r = skills_install_in(&cwd, &cfg, Some("commit-message".into()), None, None).unwrap();
        assert_eq!(r["installed"]["name"], "commit-message");
        assert_eq!(r["installed"]["source"], "global");

        let r = skills_list_in(&cwd, &cfg).unwrap();
        assert_eq!(r["skills"].as_array().unwrap().len(), 1);
        assert_eq!(r["skills"][0]["name"], "commit-message");

        let r = skills_search_in(&cwd, &cfg, "commit").unwrap();
        assert_eq!(r["results"][0]["name"], "commit-message");
        assert_eq!(r["results"][0]["installed"], true);

        // Exactly one source required; unknown names rejected.
        assert!(skills_install_in(&cwd, &cfg, None, None, None).is_err());
        assert!(skills_install_in(&cwd, &cfg, Some("nope".into()), None, None).is_err());

        let r = skills_remove_in(&cwd, &cfg, "commit-message").unwrap();
        assert_eq!(r["removed"], true);
        assert!(skills_list_in(&cwd, &cfg).unwrap()["skills"].as_array().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plugins_commands_search_install_toggle_remove() {
        let root = tmp_dir("plugins");
        let cwd = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();

        assert!(plugins_list_in(&cwd, &cfg).unwrap()["plugins"].as_array().unwrap().is_empty());
        let r = plugins_search_in(&cwd, &cfg, "").unwrap();
        let results = r["results"].as_array().unwrap();
        assert!(results.iter().any(|p| p["name"] == "review-kit" && p["installed"] == false));
        assert!(results.iter().any(|p| p["name"] == "office-kit" && p["skills"] == 1));

        let r = plugins_search_in(&cwd, &cfg, "review").unwrap();
        assert_eq!(r["results"][0]["name"], "review-kit");

        let r = plugins_install_in(&cwd, &cfg, Some("review-kit".into()), None, None).unwrap();
        assert_eq!(r["installed"]["name"], "review-kit");
        assert_eq!(r["installed"]["skills"], 2);
        assert_eq!(r["installed"]["hooks"], 0);
        assert_eq!(r["installed"]["enabled"], true);

        let r = plugins_list_in(&cwd, &cfg).unwrap();
        assert_eq!(r["plugins"].as_array().unwrap().len(), 1);
        assert_eq!(r["plugins"][0]["name"], "review-kit");

        let r = plugins_search_in(&cwd, &cfg, "review").unwrap();
        assert_eq!(r["results"][0]["installed"], true);
        assert_eq!(r["results"][0]["source"], "installed");
        assert!(r["results"][0]["content"].as_str().unwrap().contains("code-review-checklist"));

        let r = plugins_set_enabled_in(&cfg, "review-kit", false).unwrap();
        assert_eq!(r["plugin"]["enabled"], false);
        let r = plugins_search_in(&cwd, &cfg, "review").unwrap();
        assert_eq!(r["results"][0]["enabled"], false);
        let r = plugins_set_enabled_in(&cfg, "review-kit", true).unwrap();
        assert_eq!(r["plugin"]["enabled"], true);

        let r = plugins_remove_in(&cwd, &cfg, "review-kit").unwrap();
        assert_eq!(r["removed"], true);
        assert!(plugins_list_in(&cwd, &cfg).unwrap()["plugins"].as_array().unwrap().is_empty());
        assert!(plugins_remove_in(&cwd, &cfg, "review-kit").is_err());
        assert!(plugins_set_enabled_in(&cfg, "missing", true).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
    fn git_in(dir: &Path, args: &[&str]) -> bool {
        match Command::new("git").arg("-C").arg(dir).args(args).output() {
            Ok(o) => o.status.success(),
            Err(_) => false,
        }
    }

    #[test]
    fn search_symbols_command_works_and_skips_ignored_dirs() {
        let root = tmp_dir("symbols");
        write(&root, "src/engine.rs", "pub struct Engine;\npub fn start_engine() {}\n");
        write(&root, "scripts/tool.py", "class Worker:\n    def run(self):\n        pass\n");
        write(&root, "node_modules/x/index.js", "function ignoredThing() {}\n");
        let r = search_symbols_in(&root, "engine", None);
        let syms = r["symbols"].as_array().unwrap();
        assert_eq!(syms[0]["name"], "Engine");
        assert_eq!(syms[0]["kind"], "struct");
        assert_eq!(syms[0]["line"], 1);
        assert_eq!(syms[0]["col"], 12);
        assert!(syms.iter().any(|s| s["name"] == "start_engine" && s["kind"] == "function" && s["path"] == "src/engine.rs"));
        let r = search_symbols_in(&root, "run", None);
        assert_eq!(r["symbols"][0]["name"], "run");
        assert_eq!(r["symbols"][0]["kind"], "method");
        assert!(r["indexed"].as_u64().unwrap() >= 4);
        assert!(search_symbols_in(&root, "ignoredThing", None)["symbols"].as_array().unwrap().is_empty());
        assert_eq!(search_symbols_in(&root, "", Some(1))["symbols"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn git_diff_command_returns_structured_working_and_staged_diff() {
        let root = tmp_dir("gitdiff");
        if !git_in(&root, &["init", "-q"]) {
            eprintln!("git unavailable, skipping git_diff test");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let _ = git_in(&root, &["config", "user.email", "t@test.local"]);
        let _ = git_in(&root, &["config", "user.name", "T"]);
        let _ = git_in(&root, &["config", "commit.gpgsign", "false"]);
        write(&root, "src/lib.rs", "fn a() {}\nfn b() {}\n");
        assert!(git_in(&root, &["add", "-A"]));
        assert!(git_in(&root, &["commit", "-q", "-m", "base"]));
        // Unstaged modification: change fn b, add fn c.
        write(&root, "src/lib.rs", "fn a() {}\nfn b() { /* changed */ }\nfn c() {}\n");
        let r = git_diff_in(&root, None);
        assert_eq!(r["scope"], "working");
        assert_eq!(r["truncated"], false);
        let files = r["files"].as_array().unwrap();
        assert_eq!(files.len(), 1, "{r}");
        let f = &files[0];
        assert_eq!(f["path"], "src/lib.rs");
        assert_eq!(f["status"], "modified");
        assert_eq!(f["additions"], 2);
        assert_eq!(f["deletions"], 1);
        let hunks = f["hunks"].as_array().unwrap();
        assert_eq!(hunks.len(), 1);
        let lines = hunks[0]["lines"].as_array().unwrap();
        let kinds: Vec<&str> = lines.iter().map(|l| l["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, vec!["ctx", "del", "add", "add"]);
        assert_eq!(lines[1]["old_line"], 2);
        assert_eq!(lines[2]["new_line"], 2);
        assert!(lines[2]["text"].as_str().unwrap().contains("changed"));
        // Nothing staged yet; after `git add -A` the staged diff has the file.
        let staged = git_diff_in(&root, Some("staged"));
        assert!(staged["files"].as_array().unwrap().is_empty());
        assert!(git_in(&root, &["add", "-A"]));
        let staged = git_diff_in(&root, Some("staged"));
        assert_eq!(staged["files"].as_array().unwrap().len(), 1);
        assert_eq!(staged["files"][0]["path"], "src/lib.rs");
        // Non-git directory → empty diff, no error.
        let plain = tmp_dir("gitdiff_non");
        write(&plain, "a.txt", "x");
        let r = git_diff_in(&plain, None);
        assert!(r["files"].as_array().unwrap().is_empty());
        assert_eq!(r["scope"], "working");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&plain);
    }

    #[test]
    fn sessions_search_command_finds_events() {
        let root = tmp_dir("sess_search");
        write(
            &root,
            ".tessera/sessions/ses_one/events.jsonl",
            "{\"seq\":1,\"type\":\"message/user\",\"data\":{\"content\":\"refactor cache layer\"}}\n{\"seq\":2,\"type\":\"tool/call\",\"data\":{\"name\":\"shell\",\"args\":{\"command\":\"cargo test\"}}}\n",
        );
        let r = sessions_search_in(&root, "cache", None);
        let hits = r["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["session_id"], "ses_one");
        assert_eq!(hits[0]["kind"], "user");
        assert!(hits[0]["snippet"].as_str().unwrap().contains("cache"));
        assert_eq!(sessions_search_in(&root, "cargo", None)["hits"][0]["kind"], "tool");
        assert!(sessions_search_in(&root, "missing", None)["hits"].as_array().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn debug_session_commands_drive_fake_adapter() {
        let Some(fake) = tessera_dap::fake_adapter_exe() else {
            eprintln!("skipping debug test: tessera-fake-dap binary not found");
            return;
        };
        let root = tmp_dir("debug");
        write(&root, "examples/demo.py", "def add(a, b):\n    total = a + b\n    return total\n\nprint(add(2, 3))\n");
        let adapter = format!("\"{}\"", fake.display());
        let slot: tauri::async_runtime::Mutex<Option<HostDebugSession>> = tauri::async_runtime::Mutex::new(None);

        tauri::async_runtime::block_on(async {
            // No session yet: status/idle works, everything else errors.
            assert_eq!(debug_state_json(None)["state"], "idle");
            let st = debug_action_impl(&slot, "status", None, None, None, None).await.unwrap();
            assert_eq!(st["running"], false);
            assert_eq!(st["state"], "idle");
            for action in ["continue", "stack", "locals", "eval", "threads", "terminate"] {
                let err = debug_action_impl(&slot, action, Some("x"), None, None, None).await.unwrap_err();
                assert!(err.contains("no active debug session"), "{action}: {err}");
            }

            // Validation errors.
            let err = debug_launch_impl(
                &slot,
                &root,
                DebugLaunchParams {
                    program: "   ".into(),
                    args: vec![],
                    cwd: None,
                    adapter: Some(adapter.clone()),
                    breakpoints: vec![],
                    stop_on_entry: false,
                },
            )
            .await
            .unwrap_err();
            assert!(err.contains("program is required"), "{err}");
            if std::env::var("TESSERA_DAP_ADAPTER").map(|v| v.trim().is_empty()).unwrap_or(true) {
                let err = debug_launch_impl(
                    &slot,
                    &root,
                    DebugLaunchParams {
                        program: "notes.unknown".into(),
                        args: vec![],
                        cwd: None,
                        adapter: None,
                        breakpoints: vec![],
                        stop_on_entry: false,
                    },
                )
                .await
                .unwrap_err();
                assert!(err.contains("no debug adapter configured"), "{err}");
            }

            // Launch with a breakpoint: stops at the breakpoint with full frames + locals.
            let launched = debug_launch_impl(
                &slot,
                &root,
                DebugLaunchParams {
                    program: "examples/demo.py".into(),
                    args: vec!["--flag".into()],
                    cwd: None,
                    adapter: Some(adapter.clone()),
                    breakpoints: vec![("examples/demo.py".into(), 3)],
                    stop_on_entry: false,
                },
            )
            .await
            .unwrap();
            assert_eq!(launched["running"], true, "{launched}");
            assert_eq!(launched["state"], "stopped");
            assert_eq!(launched["adapter"], "tessera-fake-dap");
            assert!(launched["program"].as_str().unwrap().ends_with("examples/demo.py"), "{launched}");
            assert_eq!(launched["breakpoints"]["verified"], 1);
            assert_eq!(launched["breakpoints"]["total"], 1);
            assert_eq!(launched["breakpoints"]["items"][0]["path"], "examples/demo.py");
            assert_eq!(launched["breakpoints"]["items"][0]["line"], 3);
            assert_eq!(launched["breakpoints"]["items"][0]["verified"], true);
            let stopped = &launched["stopped"];
            assert_eq!(stopped["reason"], "breakpoint");
            assert_eq!(stopped["thread_id"], 1);
            assert_eq!(stopped["frame"]["id"], 1);
            assert_eq!(stopped["frame"]["name"], "main");
            assert!(stopped["frame"]["path"].as_str().unwrap().ends_with("demo.py"));
            assert_eq!(stopped["frame"]["line"], 3);
            assert_eq!(stopped["frame"]["column"], 1);
            let frames = stopped["frames"].as_array().unwrap();
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0]["line"], 3);
            let locals = stopped["locals"].as_array().unwrap();
            assert_eq!(locals.len(), 1);
            assert_eq!(locals[0]["name"], "x");
            assert_eq!(locals[0]["value"], "42");
            assert_eq!(locals[0]["type"], "int");

            // Evaluate: results and inline errors.
            let ev = debug_action_impl(&slot, "eval", Some("x+1"), None, None, None).await.unwrap();
            assert_eq!(ev["expression"], "x+1");
            assert_eq!(ev["result"], "43");
            let ev = debug_action_impl(&slot, "eval", Some("a*b"), None, None, None).await.unwrap();
            assert_eq!(ev["result"], "fake:a*b");
            let ev = debug_action_impl(&slot, "eval", Some("  "), None, None, None).await.unwrap_err();
            assert!(ev.contains("expression is required"), "{ev}");

            // next -> line 4; stack / locals / threads actions.
            let next = debug_action_impl(&slot, "next", None, None, None, None).await.unwrap();
            assert_eq!(next["running"], true);
            assert_eq!(next["state"], "stopped");
            assert_eq!(next["stopped"]["reason"], "step");
            assert_eq!(next["stopped"]["frame"]["line"], 4);
            assert_eq!(next["stopped"]["frames"][0]["line"], 4);
            let stack = debug_action_impl(&slot, "stack", None, None, None, None).await.unwrap();
            assert_eq!(stack["frames"].as_array().unwrap().len(), 1);
            assert_eq!(stack["frames"][0]["line"], 4);
            assert_eq!(stack["thread_id"], 1);
            let loc = debug_action_impl(&slot, "locals", None, Some(1), None, None).await.unwrap();
            assert_eq!(loc["locals"][0]["name"], "x");
            assert_eq!(loc["locals"][0]["value"], "42");
            let threads = debug_action_impl(&slot, "threads", None, None, None, None).await.unwrap();
            assert_eq!(threads["threads"][0]["id"], 1);
            assert_eq!(threads["threads"][0]["name"], "main");

            // debug_state reflects the stopped session.
            let state = debug_action_impl(&slot, "status", None, None, None, None).await.unwrap();
            assert_eq!(state["running"], true);
            assert_eq!(state["state"], "stopped");
            assert_eq!(state["adapter"], "tessera-fake-dap");
            assert!(state["program"].as_str().unwrap().ends_with("examples/demo.py"));
            assert_eq!(state["breakpoints"]["verified"], 1);
            assert_eq!(state["stopped"]["frame"]["line"], 4);

            // pause is rejected while already stopped; continue exits the program.
            let err = debug_action_impl(&slot, "pause", None, None, None, None).await.unwrap_err();
            assert!(err.contains("already stopped"), "{err}");
            let cont = debug_action_impl(&slot, "continue", None, None, None, None).await.unwrap();
            assert_eq!(cont["running"], false, "{cont}");
            assert_eq!(cont["state"], "exited");
            assert_eq!(cont["exited"]["code"], 0);
            assert_eq!(cont["exited"]["detail"], "program exited with code 0");
            let state = debug_action_impl(&slot, "status", None, None, None, None).await.unwrap();
            assert_eq!(state["running"], false);
            assert_eq!(state["state"], "exited");
            assert!(state["stopped"].is_null());
            assert_eq!(state["exited"]["code"], 0);
            let err = debug_action_impl(&slot, "next", None, None, None, None).await.unwrap_err();
            assert!(err.contains("exited"), "{err}");

            // terminate clears the slot.
            let term = debug_action_impl(&slot, "terminate", None, None, None, None).await.unwrap();
            assert_eq!(term, json!({"running": false}));
            let state = debug_action_impl(&slot, "status", None, None, None, None).await.unwrap();
            assert_eq!(state["state"], "idle");
            let err = debug_action_impl(&slot, "continue", None, None, None, None).await.unwrap_err();
            assert!(err.contains("no active debug session"), "{err}");

            // stop_on_entry with no breakpoints stops on entry (fake adapter line 10).
            let entry = debug_launch_impl(
                &slot,
                &root,
                DebugLaunchParams {
                    program: "examples/demo.py".into(),
                    args: vec![],
                    cwd: None,
                    adapter: Some(adapter.clone()),
                    breakpoints: vec![],
                    stop_on_entry: true,
                },
            )
            .await
            .unwrap();
            assert_eq!(entry["state"], "stopped", "{entry}");
            assert_eq!(entry["breakpoints"]["total"], 0);
            assert_eq!(entry["breakpoints"]["verified"], 0);
            assert_eq!(entry["stopped"]["reason"], "entry");
            assert_eq!(entry["stopped"]["frame"]["line"], 10);

            // Relaunching replaces the existing session; terminate cleans up.
            let again = debug_launch_impl(
                &slot,
                &root,
                DebugLaunchParams {
                    program: "examples/demo.py".into(),
                    args: vec![],
                    cwd: None,
                    adapter: Some(adapter.clone()),
                    breakpoints: vec![("examples/demo.py".into(), 2), ("examples/demo.py".into(), 5)],
                    stop_on_entry: false,
                },
            )
            .await
            .unwrap();
            assert_eq!(again["breakpoints"]["verified"], 2);
            assert_eq!(again["stopped"]["frame"]["line"], 2);
            debug_action_impl(&slot, "terminate", None, None, None, None).await.unwrap();
            assert!(slot.lock().await.is_none());
        });
        let _ = std::fs::remove_dir_all(&root);
    }

}
