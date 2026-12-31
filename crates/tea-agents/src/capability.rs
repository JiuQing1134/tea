//! Session-scoped harness capability injection for Tea-managed external agents.
//!
//! For every managed Claude Code / Codex / ACP session the hub builds one
//! [`CapabilityBundle`]:
//!
//! - **MCP servers**: the effective Tea MCP servers for the workspace (user
//!   `mcp_config.toml` + trusted project `.tea/mcp_config.toml`, via
//!   [`tea_config::EffectiveConfig::mcp_servers`]) plus validated MCP servers
//!   contributed by enabled plugins, plus the ephemeral `tea_harness` stdio bridge
//!   (`tea-mcp-bridge`) that exposes skills, rules/memory, plugins and commands.
//! - **Hooks**: effective `[[hooks]]` (user + trusted project) and plugin hooks,
//!   injected natively where the target supports session-scoped hooks (Claude Code
//!   `--settings`).
//! - **Temp dir**: `<tea_home>/agent-sessions/<sanitized-key>-<pid>-<n>/` holding
//!   only session-scoped files (Claude `claude-mcp.json` / `claude-settings.json`,
//!   `meta.json`, `capabilities.json`). Nothing is ever written to `~/.claude`,
//!   `~/.codex`, the workspace `.claude/` / `.agents/` / `.dsh/` directories or
//!   any native agent config.
//!
//! The bundle is owned by the hub and removed when the session stops, exits,
//! fails or when the hub is dropped ([`Drop`]); [`cleanup_stale_sessions`] sweeps
//! leftovers from crashed/unclean previous runs at hub start.

use crate::claude::ClaudeInjection;
use crate::paths::AgentPaths;
use crate::util::now_secs;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// MCP key of the Tea harness bridge server (may get a suffix on collision).
pub const HARNESS_BRIDGE_SERVER: &str = crate::bridge::BRIDGE_SERVER_NAME;
/// MCP key of the Team board bridge server (may get a suffix on collision).
pub const TEAM_BRIDGE_SERVER: &str = "tea_team";
/// Directory under the Tea home that holds per-session capability dirs.
pub const AGENT_SESSIONS_DIR: &str = "agent-sessions";
const STALE_AFTER_ALIVE_SECS: u64 = 24 * 60 * 60;
const STALE_AFTER_ORPHAN_SECS: u64 = 60 * 60;

/// Transport of one injected MCP server. `env` already contains explicit `env`
/// plus values forwarded from the parent process via `pass_env` (secrets are
/// written only to private session files / in-memory thread config and removed
/// when the session ends).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InjectedTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<String>,
    },
    /// Streamable HTTP. `headers` are forwarded verbatim to the target agent's
    /// native MCP config (never written to `capabilities.json`).
    Http {
        url: String,
        headers: BTreeMap<String, String>,
        oauth: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectedMcpServer {
    pub name: String,
    /// `tea` (user/trusted project config), `plugin:<name>`, or `tea-bridge`.
    pub source: String,
    pub transport: InjectedTransport,
    pub timeout_ms: Option<u64>,
    pub allow_tools: Option<Vec<String>>,
    pub inherit_env: bool,
}

impl InjectedMcpServer {
    pub fn is_bridge(&self) -> bool {
        self.source == "tea-bridge"
    }
    pub fn transport_kind(&self) -> &'static str {
        match self.transport {
            InjectedTransport::Stdio { .. } => "stdio",
            InjectedTransport::Http { .. } => "http",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectedHook {
    /// `pre_tool` | `post_tool` | `turn_end`
    pub event: String,
    pub command: String,
    pub matcher: Option<String>,
    pub timeout_ms: Option<u64>,
    /// `tea` or `plugin:<name>`
    pub source: String,
}

/// Serialisable description of what was injected into a session (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CapabilityInfo {
    pub session_key: String,
    pub workspace: String,
    pub dir: String,
    pub servers: Vec<String>,
    pub server_sources: Vec<String>,
    pub bridge: bool,
    pub bridge_server: Option<String>,
    pub hooks: usize,
    pub plugins: Vec<String>,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Effective server / hook collection
// ---------------------------------------------------------------------------

fn valid_env_key(key: &str) -> bool {
    !key.is_empty() && !key.contains('=') && !key.contains('\0')
}

fn valid_env_entry(key: &str, value: &str) -> bool {
    valid_env_key(key) && !value.contains('\0')
}

fn clean_headers(raw: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    raw.iter()
        .filter(|(k, v)| {
            !k.trim().is_empty()
                && !k.contains('\0')
                && !k.contains(':')
                && !k.contains('\r')
                && !k.contains('\n')
                && !v.contains('\0')
                && !v.contains('\r')
                && !v.contains('\n')
        })
        .map(|(k, v)| (k.trim().to_string(), v.clone()))
        .collect()
}

fn resolved_env(explicit: &BTreeMap<String, String>, pass_env: &[String]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (k, v) in explicit {
        if valid_env_entry(k, v) {
            env.insert(k.clone(), v.clone());
        }
    }
    for k in pass_env {
        if env.contains_key(k) || !valid_env_key(k) {
            continue;
        }
        if let Ok(v) = std::env::var(k) {
            env.insert(k.clone(), v);
        }
    }
    env
}

/// Minimal replica of `tea-cli`'s `PluginMcpEntry` + validation (`plugin_wiring`).
#[derive(Debug, Deserialize)]
struct PluginMcpEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    allow_tools: Option<Vec<String>>,
    #[serde(default)]
    oauth: Option<Value>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    inherit_env: bool,
    #[serde(default)]
    pass_env: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
}

/// Convert validated plugin manifest MCP entries into [`InjectedMcpServer`]s.
/// Mirrors `tea-cli`'s `plugin_wiring`: exactly one of `command` / `url`, valid
/// env keys, relative `cwd` resolved against the plugin's own directory, and name
/// collisions with already-collected servers skipped with a warning.
pub fn plugin_mcp_servers(paths: &AgentPaths, existing_names: &[String]) -> (Vec<InjectedMcpServer>, Vec<String>) {
    let mut out: Vec<InjectedMcpServer> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut names: Vec<String> = existing_names.to_vec();
    for (plugin, value) in tea_workspace::plugins::enabled_plugin_mcp_with_source(&paths.tea_home) {
        let entry: PluginMcpEntry = match serde_json::from_value(value) {
            Ok(e) => e,
            Err(e) => {
                warnings.push(format!("plugin `{plugin}` MCP server skipped: invalid entry ({e})"));
                continue;
            }
        };
        let name = entry.name.trim().to_string();
        if name.is_empty() {
            warnings.push(format!("plugin `{plugin}` MCP server skipped: empty name"));
            continue;
        }
        let command = entry.command.as_deref().unwrap_or("").trim().to_string();
        let url = entry.url.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_string);
        if command.is_empty() == url.is_none() {
            warnings.push(format!("plugin `{plugin}` MCP server `{name}` skipped: exactly one of `command` or `url` is required"));
            continue;
        }
        if let Some((key, _)) = entry.env.iter().find(|(k, v)| !valid_env_entry(k, v)) {
            warnings.push(format!("plugin `{plugin}` MCP server `{name}` skipped: invalid env entry `{key}`"));
            continue;
        }
        if let Some(key) = entry.pass_env.iter().find(|k| !valid_env_key(k)) {
            warnings.push(format!("plugin `{plugin}` MCP server `{name}` skipped: invalid pass_env name `{key}`"));
            continue;
        }
        let cwd = match entry.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            None => None,
            Some(c) if c.contains('\0') => {
                warnings.push(format!("plugin `{plugin}` MCP server `{name}` skipped: cwd contains a NUL byte"));
                continue;
            }
            Some(c) => {
                let p = PathBuf::from(c);
                // Relative cwd resolves against the plugin's own directory.
                let resolved = if p.is_absolute() { p } else { paths.tea_home.join("plugins").join(&plugin).join(p) };
                Some(resolved.to_string_lossy().into_owned())
            }
        };
        if let Some(url) = &url {
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                warnings.push(format!("plugin `{plugin}` MCP server `{name}` skipped: url must start with http:// or https://"));
                continue;
            }
        }
        if names.iter().any(|n| n == &name) {
            warnings.push(format!("plugin `{plugin}` MCP server `{name}` skipped: name already in use"));
            continue;
        }
        names.push(name.clone());
        let transport = match url {
            Some(url) => {
                InjectedTransport::Http { url, headers: clean_headers(&entry.headers), oauth: entry.oauth.as_ref().map(|v| !v.is_null()).unwrap_or(false) }
            }
            None => InjectedTransport::Stdio { command, args: entry.args, env: resolved_env(&entry.env, &entry.pass_env), cwd },
        };
        out.push(InjectedMcpServer {
            name,
            source: format!("plugin:{plugin}"),
            transport,
            timeout_ms: entry.timeout_ms,
            allow_tools: entry.allow_tools,
            inherit_env: entry.inherit_env,
        });
    }
    (out, warnings)
}

/// User home directory paired with `paths.claude_home` for external skill
/// discovery in the bridge: `<home>/.claude` → `<home>` (hermetic roots in tests,
/// real home in production), otherwise the OS home directory.
fn paths_home(paths: &AgentPaths) -> Option<PathBuf> {
    if paths.claude_home.file_name().and_then(|n| n.to_str()) == Some(".claude") {
        paths.claude_home.parent().map(Path::to_path_buf)
    } else {
        crate::paths::home_dir()
    }
}

fn unique_server_name(servers: &[InjectedMcpServer], base: &str) -> String {
    let mut candidate = base.to_string();
    let mut n = 0;
    while servers.iter().any(|s| s.name == candidate) {
        n += 1;
        candidate = if n == 1 { format!("{base}_bridge") } else { format!("{base}_bridge{n}") };
    }
    candidate
}

fn unique_bridge_name(servers: &[InjectedMcpServer]) -> String {
    unique_server_name(servers, HARNESS_BRIDGE_SERVER)
}

/// Team bridge member id for a session key: `<provider>:<id>` is already a
/// member id; anything without a provider prefix is namespaced under `ext:`.
fn team_bridge_member_id(session_key: &str) -> String {
    if session_key.contains(':') {
        session_key.to_string()
    } else {
        format!("ext:{session_key}")
    }
}

/// Vendor for the team bridge entry: the session key prefix before `:` when
/// present and non-empty, otherwise `ext`.
fn team_bridge_vendor(session_key: &str) -> String {
    let prefix = session_key.split(':').next().unwrap_or("").trim();
    if prefix.is_empty() {
        crate::bridge::DEFAULT_TEAM_VENDOR.to_string()
    } else {
        prefix.to_string()
    }
}

fn team_bridge_entry(paths: &AgentPaths, session_key: &str, workspace: &Path, name: &str, bin: &Path) -> InjectedMcpServer {
    let abs_ws = std::path::absolute(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let abs_tea = std::path::absolute(&paths.tea_home).unwrap_or_else(|_| paths.tea_home.clone());
    let member_id = team_bridge_member_id(session_key);
    let vendor = team_bridge_vendor(session_key);
    let args: Vec<String> = vec![
        "team".into(),
        "--cwd".into(),
        abs_ws.to_string_lossy().into_owned(),
        "--config-dir".into(),
        abs_tea.to_string_lossy().into_owned(),
        "--session".into(),
        session_key.to_string(),
        "--member".into(),
        member_id.clone(),
        "--vendor".into(),
        vendor,
    ];
    let mut env = BTreeMap::new();
    env.insert("TEA_TEAM_MEMBER".to_string(), member_id);
    InjectedMcpServer {
        name: name.to_string(),
        source: "tea-bridge".into(),
        transport: InjectedTransport::Stdio { command: bin.to_string_lossy().into_owned(), args, env, cwd: None },
        timeout_ms: None,
        allow_tools: None,
        inherit_env: false,
    }
}

fn bridge_server_entry(paths: &AgentPaths, session_key: &str, workspace: &Path, name: &str, bin: &Path) -> InjectedMcpServer {
    let abs_ws = std::path::absolute(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let abs_tea = std::path::absolute(&paths.tea_home).unwrap_or_else(|_| paths.tea_home.clone());
    let mut args: Vec<String> = vec![
        "--cwd".into(),
        abs_ws.to_string_lossy().into_owned(),
        "--config-dir".into(),
        abs_tea.to_string_lossy().into_owned(),
        "--session".into(),
        session_key.to_string(),
    ];
    if let Some(home) = paths_home(paths).filter(|p| !p.as_os_str().is_empty()) {
        args.push("--home".into());
        args.push(home.to_string_lossy().into_owned());
    }
    InjectedMcpServer {
        name: name.to_string(),
        source: "tea-bridge".into(),
        transport: InjectedTransport::Stdio { command: bin.to_string_lossy().into_owned(), args, env: BTreeMap::new(), cwd: None },
        timeout_ms: None,
        allow_tools: None,
        inherit_env: false,
    }
}

/// Collect every MCP server that must be visible inside a Tea-managed session:
/// effective user/trusted-project config servers, validated enabled-plugin
/// servers, the ephemeral Tea harness bridge, and the Team board bridge.
pub fn collect_servers(paths: &AgentPaths, session_key: &str, workspace: &Path) -> (Vec<InjectedMcpServer>, Option<PathBuf>, Option<String>, Vec<String>) {
    let mut servers: Vec<InjectedMcpServer> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    let eff = tea_config::load_effective_in(workspace, &paths.tea_home);
    for s in eff.mcp_servers() {
        let name = s.name.trim().to_string();
        if name.is_empty() {
            continue;
        }
        let command = s.command.trim().to_string();
        let url = s.url.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_string);
        let transport = if !command.is_empty() && url.is_none() {
            InjectedTransport::Stdio {
                command,
                args: s.args.clone(),
                env: resolved_env(&s.env, &s.pass_env),
                cwd: s.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(str::to_string),
            }
        } else if let Some(url) = url {
            InjectedTransport::Http { url, headers: clean_headers(&s.headers), oauth: s.oauth.is_some() }
        } else {
            continue;
        };
        servers.push(InjectedMcpServer {
            name,
            source: "tea".into(),
            transport,
            timeout_ms: s.timeout_ms,
            allow_tools: s.allow_tools.clone(),
            inherit_env: s.inherit_env,
        });
    }

    let existing: Vec<String> = servers.iter().map(|s| s.name.clone()).collect();
    let (plugin_servers, plugin_warnings) = plugin_mcp_servers(paths, &existing);
    servers.extend(plugin_servers);
    warnings.extend(plugin_warnings);

    let bridge_bin = paths.resolve_bridge_bin();
    let bridge_server = match &bridge_bin {
        Some(bin) => {
            let name = unique_bridge_name(&servers);
            servers.push(bridge_server_entry(paths, session_key, workspace, &name, bin));
            let team_name = unique_server_name(&servers, TEAM_BRIDGE_SERVER);
            servers.push(team_bridge_entry(paths, session_key, workspace, &team_name, bin));
            Some(name)
        }
        None => {
            warnings.push(format!(
                "{} binary not found: Tea skills/rules/plugins are not bridged into this session (set TEA_BRIDGE_BIN or install {} next to te)",
                crate::bridge::BRIDGE_BIN_NAME,
                crate::bridge::BRIDGE_BIN_NAME
            ));
            None
        }
    };
    (servers, bridge_bin, bridge_server, warnings)
}

/// Effective hooks (user + trusted project config, then enabled plugins).
pub fn collect_hooks(paths: &AgentPaths, workspace: &Path) -> (Vec<InjectedHook>, Vec<String>) {
    let mut hooks: Vec<InjectedHook> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let eff = tea_config::load_effective_in(workspace, &paths.tea_home);
    for h in eff.hooks() {
        hooks.push(InjectedHook {
            event: h.event.trim().to_string(),
            command: h.command.trim().to_string(),
            matcher: h.matcher.map(|m| m.trim().to_string()).filter(|m| !m.is_empty()),
            timeout_ms: h.timeout_ms,
            source: "tea".into(),
        });
    }
    for (plugin, h) in tea_workspace::plugins::enabled_plugin_hooks_with_source(&paths.tea_home) {
        let event = h.event.trim().to_string();
        if !matches!(event.as_str(), "pre_tool" | "post_tool" | "turn_end") {
            warnings.push(format!("plugin `{plugin}` hook skipped: unknown event `{event}`"));
            continue;
        }
        let command = h.command.trim().to_string();
        if command.is_empty() {
            warnings.push(format!("plugin `{plugin}` {event} hook skipped: empty command"));
            continue;
        }
        hooks.push(InjectedHook {
            event,
            command,
            matcher: h.matcher.map(|m| m.trim().to_string()).filter(|m| !m.is_empty()),
            timeout_ms: h.timeout_ms,
            source: format!("plugin:{plugin}"),
        });
    }
    (hooks, warnings)
}

fn enabled_plugin_names(paths: &AgentPaths, workspace: &Path) -> Vec<String> {
    tea_workspace::plugins::list(workspace, &paths.tea_home).into_iter().filter(|p| p.enabled).map(|p| p.name).collect()
}

// ---------------------------------------------------------------------------
// Temp directory bookkeeping
// ---------------------------------------------------------------------------

static ACTIVE_DIRS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn active_dirs() -> &'static Mutex<HashSet<String>> {
    ACTIVE_DIRS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn dir_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let s = s.trim_end_matches('/').to_string();
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn register_active(dir: &Path) {
    if let Ok(mut set) = active_dirs().lock() {
        set.insert(dir_key(dir));
    }
}

fn unregister_active(dir: &Path) {
    if let Ok(mut set) = active_dirs().lock() {
        set.remove(&dir_key(dir));
    }
}

/// `<tea_home>/agent-sessions`.
pub fn sessions_root(tea_home: &Path) -> PathBuf {
    tea_home.join(AGENT_SESSIONS_DIR)
}

/// Turn a session key (`claude:abc`, `acp:gemini:s1`, ...) into a safe directory
/// name component.
pub fn sanitize_session_key(key: &str) -> String {
    let mut out = String::new();
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '.').to_string();
    if trimmed.is_empty() {
        "session".into()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn create_unique_dir(root: &Path, session_key: &str) -> Result<PathBuf, String> {
    let base = sanitize_session_key(session_key);
    for _ in 0..1000 {
        let seq = DIR_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = root.join(format!("{base}-{}-{seq}", std::process::id()));
        if dir.exists() {
            continue;
        }
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create {}: {e}", dir.display())),
        }
    }
    Err(format!("could not allocate a session capability directory under {}", root.display()))
}

fn process_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let filter = format!("PID eq {pid}");
        match Command::new("tasklist")
            .args(["/FI", filter.as_str(), "/NH", "/FO", "CSV"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            Ok(out) => String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\"")),
            Err(_) => true,
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // POSIX probe: signal 0 checks existence without delivering a signal. EPERM means
        // the process exists but belongs to another user. Out-of-range pids cannot be alive.
        if pid > i32::MAX as u32 {
            return false;
        }
        #[link(name = "c")]
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let rc = unsafe { kill(pid as i32, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(1)
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

fn dir_age_secs(dir: &Path, now: SystemTime) -> u64 {
    let meta = dir.join("meta.json");
    if let Ok(bytes) = std::fs::read(&meta) {
        if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(created) = v.get("created_at").and_then(Value::as_i64).filter(|c| *c > 0) {
                let now_secs = now.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                return now_secs.saturating_sub(created).max(0) as u64;
            }
        }
    }
    let modified = std::fs::metadata(&meta).and_then(|m| m.modified()).or_else(|_| std::fs::metadata(dir).and_then(|m| m.modified())).unwrap_or(now);
    now.duration_since(modified).map(|d| d.as_secs()).unwrap_or(0)
}

fn is_stale_dir(dir: &Path, now: SystemTime) -> bool {
    let meta_path = dir.join("meta.json");
    let meta: Option<Value> = std::fs::read(&meta_path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let age = dir_age_secs(dir, now);
    match meta.as_ref().and_then(|m| m.get("pid")).and_then(Value::as_u64).map(|p| p as u32) {
        // Active dirs of this process are registered in ACTIVE_DIRS and were
        // already skipped, so an unregistered dir with our own pid is a leftover
        // from a previous Hub instance in this process.
        Some(pid) if pid == std::process::id() => true,
        Some(pid) => !process_is_alive(pid) || age > STALE_AFTER_ALIVE_SECS,
        None => age > STALE_AFTER_ORPHAN_SECS,
    }
}

/// Remove leftover `<tea_home>/agent-sessions/*` directories from crashed or
/// unclean previous runs. Directories of live sessions in this process are never
/// touched; directories owned by other processes are only removed when the owner
/// pid is gone, when they are >24h old, or (missing/corrupt metadata) >1h old.
pub fn cleanup_stale_sessions(tea_home: &Path) -> usize {
    let root = sessions_root(tea_home);
    let Ok(entries) = std::fs::read_dir(&root) else { return 0 };
    let now = SystemTime::now();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let active = active_dirs().lock().map(|set| set.contains(&dir_key(&path))).unwrap_or(false);
        if active {
            continue;
        }
        if is_stale_dir(&path, now) {
            let _ = std::fs::remove_dir_all(&path);
            removed += 1;
        }
    }
    removed
}

// ---------------------------------------------------------------------------
// CapabilityBundle
// ---------------------------------------------------------------------------

/// Session-scoped harness capability injection owned by the hub. Dropping the
/// bundle removes its temp directory.
pub struct CapabilityBundle {
    paths: AgentPaths,
    session_key: String,
    workspace: PathBuf,
    dir: PathBuf,
    servers: Vec<InjectedMcpServer>,
    hooks: Vec<InjectedHook>,
    plugins: Vec<String>,
    bridge: Option<PathBuf>,
    bridge_server: Option<String>,
    warnings: Vec<String>,
    claude_mcp_path: Option<PathBuf>,
    claude_settings_path: Option<PathBuf>,
    claude_plugin_dir: Option<PathBuf>,
}

const CLAUDE_PLUGIN_MAX_FILES: usize = 400;
const CLAUDE_PLUGIN_MAX_BYTES: u64 = 8 * 1024 * 1024;

fn copy_file_bounded(src: &Path, dst: &Path, budget: &mut (usize, u64)) -> bool {
    let Ok(meta) = std::fs::metadata(src) else { return false };
    if !meta.is_file() || budget.0 == 0 || meta.len() > budget.1 {
        return false;
    }
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::copy(src, dst).is_err() {
        return false;
    }
    budget.0 -= 1;
    budget.1 -= meta.len();
    true
}

fn copy_dir_bounded(src: &Path, dst: &Path, budget: &mut (usize, u64), depth: usize) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(src) else { return };
    let mut items: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    items.sort();
    for p in items {
        if budget.0 == 0 {
            return;
        }
        let Some(name) = p.file_name().map(|n| n.to_os_string()) else { continue };
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        let target = dst.join(&name);
        if meta.is_dir() {
            copy_dir_bounded(&p, &target, budget, depth + 1);
        } else if meta.is_file() {
            copy_file_bounded(&p, &target, budget);
        }
    }
}

impl CapabilityBundle {
    /// Create the session temp dir and collect the current effective capabilities.
    pub fn build(paths: &AgentPaths, session_key: &str, workspace: &Path) -> Result<Self, String> {
        let workspace = if workspace.is_dir() {
            std::path::absolute(workspace).unwrap_or_else(|_| workspace.to_path_buf())
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        };
        // All injected command lines / config paths must be absolute so the target
        // agent can use them regardless of its own working directory.
        let mut paths = paths.clone();
        let abs = |p: &PathBuf| std::path::absolute(p).unwrap_or_else(|_| p.clone());
        paths.tea_home = abs(&paths.tea_home);
        paths.claude_home = abs(&paths.claude_home);
        paths.codex_home = abs(&paths.codex_home);
        paths.state_path = paths.tea_home.join("agents-state.json");
        let root = sessions_root(&paths.tea_home);
        std::fs::create_dir_all(&root).map_err(|e| format!("create {}: {e}", root.display()))?;
        let dir = create_unique_dir(&root, session_key)?;
        register_active(&dir);
        let mut bundle = Self {
            paths: paths.clone(),
            session_key: session_key.to_string(),
            workspace,
            dir,
            servers: Vec::new(),
            hooks: Vec::new(),
            plugins: Vec::new(),
            bridge: None,
            bridge_server: None,
            warnings: Vec::new(),
            claude_mcp_path: None,
            claude_settings_path: None,
            claude_plugin_dir: None,
        };
        bundle.recompute()?;
        Ok(bundle)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
    pub fn session_key(&self) -> &str {
        &self.session_key
    }
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }
    pub fn servers(&self) -> &[InjectedMcpServer] {
        &self.servers
    }
    pub fn hooks(&self) -> &[InjectedHook] {
        &self.hooks
    }
    pub fn plugins(&self) -> &[String] {
        &self.plugins
    }
    pub fn bridge_bin(&self) -> Option<&Path> {
        self.bridge.as_deref()
    }
    pub fn bridge_server(&self) -> Option<&str> {
        self.bridge_server.as_deref()
    }
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
    pub fn claude_mcp_path(&self) -> Option<&Path> {
        self.claude_mcp_path.as_deref()
    }
    pub fn claude_settings_path(&self) -> Option<&Path> {
        self.claude_settings_path.as_deref()
    }
    pub fn claude_plugin_dir(&self) -> Option<&Path> {
        self.claude_plugin_dir.as_deref()
    }

    pub fn info(&self) -> CapabilityInfo {
        CapabilityInfo {
            session_key: self.session_key.clone(),
            workspace: self.workspace.display().to_string(),
            dir: self.dir.display().to_string(),
            servers: self.servers.iter().map(|s| s.name.clone()).collect(),
            server_sources: self.servers.iter().map(|s| s.source.clone()).collect(),
            bridge: self.bridge.is_some(),
            bridge_server: self.bridge_server.clone(),
            hooks: self.hooks.len(),
            plugins: self.plugins.clone(),
            warnings: self.warnings.clone(),
        }
    }

    /// Re-read effective servers/hooks/plugins and rewrite metadata (and any
    /// already-materialised Claude files) in place. Called at every session
    /// start/wake/resume so capability changes take effect on new turns.
    pub fn refresh(&mut self) -> Result<(), String> {
        self.recompute()?;
        if self.claude_mcp_path.is_some() || self.claude_settings_path.is_some() {
            self.write_claude_payloads()?;
        }
        Ok(())
    }

    /// Re-key the bundle (e.g. after spawn resolved the native session id) and
    /// rewrite session metadata / Claude files with the final session key.
    pub fn rebind(&mut self, new_key: &str) -> Result<(), String> {
        if self.session_key != new_key {
            self.session_key = new_key.to_string();
            self.refresh()?;
        }
        Ok(())
    }

    fn recompute(&mut self) -> Result<(), String> {
        let (servers, bridge, bridge_server, mut warnings) = collect_servers(&self.paths, &self.session_key, &self.workspace);
        let (hooks, hook_warnings) = collect_hooks(&self.paths, &self.workspace);
        warnings.extend(hook_warnings);
        let plugins = enabled_plugin_names(&self.paths, &self.workspace);
        self.plugins = plugins;
        self.servers = servers;
        self.hooks = hooks;
        self.bridge = bridge;
        self.bridge_server = bridge_server;
        self.warnings = warnings;
        self.write_meta()?;
        Ok(())
    }

    fn write_json_private(path: &Path, value: &Value) -> Result<(), String> {
        let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| format!("encode {}: {e}", path.display()))?;
        bytes.push(b'\n');
        tea_config::write_private_atomic(path, &bytes).map_err(|e| format!("write {}: {e}", path.display()))
    }

    fn write_meta(&self) -> Result<(), String> {
        let meta = json!({
            "version": 1,
            "session_key": self.session_key,
            "pid": std::process::id(),
            "created_at": now_secs(),
            "workspace": self.workspace.display().to_string(),
            "tea_home": self.paths.tea_home.display().to_string(),
        });
        Self::write_json_private(&self.dir.join("meta.json"), &meta)?;
        let caps = self.info();
        let value = serde_json::to_value(&caps).map_err(|e| format!("encode capabilities: {e}"))?;
        Self::write_json_private(&self.dir.join("capabilities.json"), &value)
    }

    // ----- Claude Code -----------------------------------------------------------

    fn claude_mcp_json(&self) -> Value {
        let mut servers = serde_json::Map::new();
        for s in &self.servers {
            let entry = match &s.transport {
                InjectedTransport::Stdio { command, args, env, .. } => {
                    let mut e = json!({"type": "stdio", "command": command, "args": args});
                    if !env.is_empty() {
                        e["env"] = json!(env);
                    }
                    e
                }
                InjectedTransport::Http { url, headers, .. } => {
                    let mut e = json!({"type": "http", "url": url});
                    if !headers.is_empty() {
                        e["headers"] = json!(headers);
                    } else {
                        e["headers"] = json!({});
                    }
                    e
                }
            };
            servers.insert(s.name.clone(), entry);
        }
        json!({ "mcpServers": servers })
    }

    fn claude_settings_json(&self) -> Option<Value> {
        if self.hooks.is_empty() {
            return None;
        }
        let mut pre: Vec<Value> = Vec::new();
        let mut post: Vec<Value> = Vec::new();
        let mut stop: Vec<Value> = Vec::new();
        for h in &self.hooks {
            let mut handler = json!({"type": "command", "command": h.command});
            if let Some(ms) = h.timeout_ms {
                handler["timeout"] = json!(ms.saturating_add(999) / 1000);
            }
            let mut group = json!({"hooks": [handler]});
            match h.event.as_str() {
                "pre_tool" => {
                    if let Some(m) = h.matcher.as_deref().filter(|m| !m.is_empty()) {
                        group["matcher"] = json!(claude_matcher(m));
                    }
                    pre.push(group);
                }
                "post_tool" => {
                    if let Some(m) = h.matcher.as_deref().filter(|m| !m.is_empty()) {
                        group["matcher"] = json!(claude_matcher(m));
                    }
                    post.push(group);
                }
                "turn_end" => stop.push(group),
                _ => {}
            }
        }
        let mut hooks = serde_json::Map::new();
        if !pre.is_empty() {
            hooks.insert("PreToolUse".into(), Value::Array(pre));
        }
        if !post.is_empty() {
            hooks.insert("PostToolUse".into(), Value::Array(post));
        }
        if !stop.is_empty() {
            hooks.insert("Stop".into(), Value::Array(stop));
        }
        if hooks.is_empty() {
            return None;
        }
        Some(json!({ "hooks": hooks }))
    }

    /// Build an ephemeral Claude Code plugin directory under this bundle (`--plugin-dir`,
    /// session-scoped, deleted with the bundle). It contains Tea-owned skills
    /// (project `.tea/skills`, global `<tea_home>/skills`, enabled plugin skills —
    /// never external `~/.claude` skills Claude already loads natively) and loose
    /// plugin `commands/*.md` as Claude commands, so Claude's native skill/command
    /// pickers see the Tea harness without touching `~/.claude` or the workspace.
    fn write_tea_plugin_dir(&self) -> Option<PathBuf> {
        let bridge_cfg = crate::bridge::BridgeConfig {
            cwd: self.workspace.clone(),
            config_dir: self.paths.tea_home.clone(),
            session: Some(self.session_key.clone()),
            home: paths_home(&self.paths),
            ..crate::bridge::BridgeConfig::default()
        };
        let skills = crate::bridge::effective_skills(&bridge_cfg);
        let chosen: Vec<&crate::bridge::SkillEntry> = skills
            .iter()
            .filter(|s| match s.scope.as_str() {
                "global" | "plugin" => true,
                "project" => s.origin == ".tea/skills",
                _ => false,
            })
            .collect();
        let plugins = crate::bridge::list_plugins(&bridge_cfg);
        let has_commands = plugins.iter().any(|p| !p.commands.is_empty());
        if chosen.is_empty() && !has_commands {
            return None;
        }
        let root = self.dir.join("claude-plugin");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".claude-plugin")).ok()?;
        let manifest = json!({
            "name": "tea-harness",
            "version": "0.1.0",
            "description": "Ephemeral Tea harness skills and commands for this managed session",
        });
        let mut bytes = serde_json::to_vec_pretty(&manifest).ok()?;
        bytes.push(b'\n');
        let _ = tea_config::write_private_atomic(&root.join("plugin.json"), &bytes);
        let _ = tea_config::write_private_atomic(&root.join(".claude-plugin").join("plugin.json"), &bytes);

        let mut budget = (CLAUDE_PLUGIN_MAX_FILES, CLAUDE_PLUGIN_MAX_BYTES);
        let mut used_names: Vec<String> = Vec::new();
        for s in chosen {
            let base = sanitize_session_key(&s.name);
            let mut dir_name = base.clone();
            let mut n = 2;
            while used_names.contains(&dir_name) {
                dir_name = format!("{base}-{n}");
                n += 1;
            }
            used_names.push(dir_name.clone());
            if let Some(src_dir) = s.path.parent() {
                copy_dir_bounded(src_dir, &root.join("skills").join(&dir_name), &mut budget, 0);
            }
        }
        let mut cmd_names: Vec<String> = Vec::new();
        for plugin in &plugins {
            for cmd in &plugin.commands {
                let fname = format!("{}-{}.md", sanitize_session_key(&cmd.plugin), sanitize_session_key(&cmd.name));
                if cmd_names.contains(&fname) {
                    continue;
                }
                if copy_file_bounded(&cmd.path, &root.join("commands").join(&fname), &mut budget) {
                    cmd_names.push(fname);
                }
            }
        }
        Some(root)
    }

    fn write_claude_payloads(&mut self) -> Result<(), String> {
        let mcp_path = self.dir.join("claude-mcp.json");
        let mcp = self.claude_mcp_json();
        Self::write_json_private(&mcp_path, &mcp)?;
        self.claude_mcp_path = Some(mcp_path);

        let settings_path = self.dir.join("claude-settings.json");
        match self.claude_settings_json() {
            Some(settings) => {
                Self::write_json_private(&settings_path, &settings)?;
                self.claude_settings_path = Some(settings_path);
            }
            None => {
                if settings_path.exists() {
                    let _ = std::fs::remove_file(&settings_path);
                }
                self.claude_settings_path = None;
            }
        }
        let plugin_dir = self.write_tea_plugin_dir();
        self.claude_plugin_dir = plugin_dir;
        Ok(())
    }

    /// Materialise the session-scoped Claude Code injection flags inside this
    /// bundle's temp dir: `--mcp-config` (Tea MCP + bridge), `--settings` (hooks,
    /// when effective hooks exist) and `--plugin-dir` (Tea skills + commands).
    pub fn claude_injection(&mut self) -> Result<ClaudeInjection, String> {
        self.recompute()?;
        self.write_claude_payloads()?;
        Ok(ClaudeInjection {
            mcp_config: self.claude_mcp_path.clone(),
            settings: self.claude_settings_path.clone(),
            plugin_dirs: self.claude_plugin_dir.iter().cloned().collect(),
        })
    }

    // ----- Codex -----------------------------------------------------------------

    /// Per-thread `config` overrides for `thread/start`, `thread/resume` and
    /// `thread/fork` (`codex app-server` applies these as session-scoped TOML
    /// overrides on top of the user's config without writing `~/.codex`).
    pub fn codex_thread_config(&self) -> Value {
        let mut cfg = serde_json::Map::new();
        let mut used: Vec<String> = Vec::new();
        for s in &self.servers {
            let name = unique_codex_name(&mut used, &s.name);
            match &s.transport {
                InjectedTransport::Stdio { command, args, env, cwd } => {
                    cfg.insert(format!("mcp_servers.{name}.command"), json!(command));
                    cfg.insert(format!("mcp_servers.{name}.args"), json!(args));
                    if !env.is_empty() {
                        cfg.insert(format!("mcp_servers.{name}.env"), json!(env));
                    }
                    if let Some(c) = cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                        cfg.insert(format!("mcp_servers.{name}.cwd"), json!(c));
                    }
                }
                InjectedTransport::Http { url, headers, .. } => {
                    cfg.insert(format!("mcp_servers.{name}.url"), json!(url));
                    if !headers.is_empty() {
                        cfg.insert(format!("mcp_servers.{name}.http_headers"), json!(headers));
                    }
                }
            }
            if let Some(ms) = s.timeout_ms {
                cfg.insert(format!("mcp_servers.{name}.tool_timeout_sec"), json!(ms.max(100) as f64 / 1000.0));
            }
            if let Some(allow) = &s.allow_tools {
                // Codex `enabled_tools` is an exact-name allowlist; Tea globs cannot be expressed.
                if !allow.is_empty() && allow.iter().all(|p| !p.contains('*') && !p.contains('?')) {
                    cfg.insert(format!("mcp_servers.{name}.enabled_tools"), json!(allow));
                }
            }
        }
        Value::Object(cfg)
    }

    // ----- ACP -------------------------------------------------------------------

    /// ACP `mcpServers` payload for `session/new` / `session/load`: stdio entries
    /// carry `{name, command, args, env: [{name, value}]}`; HTTP entries carry
    /// `{type: "http", name, url, headers: []}` (ACP schema).
    pub fn acp_mcp_servers(&self) -> Vec<Value> {
        self.servers
            .iter()
            .map(|s| match &s.transport {
                InjectedTransport::Stdio { command, args, env, .. } => {
                    let env_arr: Vec<Value> = env.iter().map(|(k, v)| json!({"name": k, "value": v})).collect();
                    json!({"name": s.name, "command": command, "args": args, "env": env_arr})
                }
                InjectedTransport::Http { url, headers, .. } => {
                    let headers_arr: Vec<Value> = headers.iter().map(|(k, v)| json!({"name": k, "value": v})).collect();
                    json!({"type": "http", "name": s.name, "url": url, "headers": headers_arr})
                }
            })
            .collect()
    }
}

impl Drop for CapabilityBundle {
    fn drop(&mut self) {
        unregister_active(&self.dir);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Claude Code hook matcher: Tea uses globs (`mcp__*`, `shell?`); Claude treats the
/// matcher as a regex/tool name. Translate globs into an anchored regex; leave
/// plain names untouched.
pub fn claude_matcher(glob: &str) -> String {
    if !glob.contains('*') && !glob.contains('?') {
        return glob.to_string();
    }
    let mut out = String::from("^");
    for ch in glob.chars() {
        match ch {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            c => {
                if matches!(c, '\\' | '.' | '^' | '$' | '+' | '(' | ')' | '[' | ']' | '{' | '}' | '|') {
                    out.push('\\');
                }
                out.push(c);
            }
        }
    }
    out.push('$');
    out
}

/// Codex per-thread config keys are dotted TOML paths split on `.`, so server
/// names are reduced to `[A-Za-z0-9_-]` and de-duplicated. Returns the name
/// segment after pushing it into `used`.
pub fn unique_codex_name(used: &mut Vec<String>, raw: &str) -> String {
    let mut base = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            base.push(ch);
        } else if !base.ends_with('_') {
            base.push('_');
        }
    }
    let base = base.trim_matches('_').to_string();
    let base = if base.is_empty() { "server".to_string() } else { base };
    let mut candidate = base.clone();
    let mut n = 2;
    while used.iter().any(|u| u == &candidate) {
        candidate = format!("{base}_{n}");
        n += 1;
    }
    used.push(candidate.clone());
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `TEA_TEST_CAP_PASS` is process-global: serialize the test that sets it
    /// with the bundle test that asserts `pass_env` was NOT forwarded.
    static CAP_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tea-agents-caps-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn setup_plugin(tea: &Path) {
        write(
            &tea.join("plugins/demo/plugin.json"),
            &json!({
                "name": "demo",
                "version": "1.0.0",
                "description": "Demo",
                "hooks": [{"event": "pre_tool", "command": "echo pre", "matcher": "mcp__*", "timeout_ms": 1500}],
                "mcp": [
                    {"name": "demo.stdio", "command": "demo-mcp", "args": ["--stdio"], "env": {"DEMO_TOKEN": "s3cret"}, "pass_env": ["TEA_TEST_CAP_PASS"], "cwd": "srv"},
                    {"name": "demo-http", "url": "https://example.invalid/mcp", "headers": {"Authorization": "Bearer hdr-token"}}
                ]
            })
            .to_string(),
        );
        write(&tea.join("plugins/state.json"), &json!({"demo": true}).to_string());
        write(&tea.join("plugins/demo/skills/demo-skill/SKILL.md"), "---\nname: demo-skill\ndescription: Demo plugin skill\n---\n\nDEMO BODY\n");
        write(&tea.join("plugins/demo/commands/review.md"), "# Review\nReview the diff.\n");
    }

    #[test]
    fn sanitize_session_key_is_path_safe() {
        assert_eq!(sanitize_session_key("claude:abc-123"), "claude-abc-123");
        assert_eq!(sanitize_session_key("acp:gemini:fake-session-1"), "acp-gemini-fake-session-1");
        assert_eq!(sanitize_session_key("../..\\evil"), "evil");
        assert_eq!(sanitize_session_key(""), "session");
        assert!(!sanitize_session_key("a/b:c").contains('/'));
        assert!(!sanitize_session_key("a/b:c").contains('\\'));
    }

    #[test]
    fn collect_servers_merges_plugin_mcp_and_bridge_with_validation() {
        let _env_lock = CAP_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp("collect");
        let ws = root.join("ws");
        let tea = root.join(".tea");
        std::fs::create_dir_all(&ws).unwrap();
        setup_plugin(&tea);
        let bridge = root.join("bin").join("tea-mcp-bridge");
        let paths = AgentPaths::for_root(&root).with_bridge_bin(Some(bridge.clone()));
        std::env::set_var("TEA_TEST_CAP_PASS", "forwarded-value");
        let (servers, bridge_bin, bridge_server, warnings) = collect_servers(&paths, "claude:s1", &ws);
        assert_eq!(bridge_bin.as_deref(), Some(bridge.as_path()));
        assert_eq!(bridge_server.as_deref(), Some("tea_harness"));
        assert!(warnings.is_empty(), "{warnings:?}");
        let names: Vec<&str> = servers.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"demo.stdio") && names.contains(&"demo-http") && names.contains(&"tea_harness"), "{names:?}");
        let stdio = servers.iter().find(|s| s.name == "demo.stdio").unwrap();
        assert_eq!(stdio.source, "plugin:demo");
        match &stdio.transport {
            InjectedTransport::Stdio { command, args, env, cwd } => {
                assert_eq!(command, "demo-mcp");
                assert_eq!(args, &vec!["--stdio".to_string()]);
                assert_eq!(env.get("DEMO_TOKEN").map(String::as_str), Some("s3cret"));
                assert_eq!(env.get("TEA_TEST_CAP_PASS").map(String::as_str), Some("forwarded-value"));
                let cwd = cwd.as_deref().unwrap().replace('\\', "/");
                assert!(cwd.ends_with("plugins/demo/srv"), "{cwd}");
            }
            other => panic!("unexpected transport: {other:?}"),
        }
        let http = servers.iter().find(|s| s.name == "demo-http").unwrap();
        let mut expected_headers = BTreeMap::new();
        expected_headers.insert("Authorization".to_string(), "Bearer hdr-token".to_string());
        assert_eq!(http.transport, InjectedTransport::Http { url: "https://example.invalid/mcp".into(), headers: expected_headers, oauth: false });
        let br = servers.iter().find(|s| s.name == "tea_harness").unwrap();
        match &br.transport {
            InjectedTransport::Stdio { command, args, .. } => {
                assert_eq!(command, &bridge.to_string_lossy().to_string());
                assert!(args.windows(2).any(|w| w[0] == "--cwd" && w[1] == ws.to_string_lossy().as_ref()));
                assert!(args.windows(2).any(|w| w[0] == "--config-dir" && w[1] == tea.to_string_lossy().as_ref()));
                assert!(args.windows(2).any(|w| w[0] == "--session" && w[1] == "claude:s1"));
                assert!(args.windows(2).any(|w| w[0] == "--home"));
            }
            other => panic!("unexpected bridge transport: {other:?}"),
        }
        std::env::remove_var("TEA_TEST_CAP_PASS");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn collect_servers_injects_team_bridge_entry() {
        let root = tmp("team-bridge");
        let ws = root.join("ws");
        let tea = root.join(".tea");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&tea).unwrap();
        let bridge = root.join("bin").join("tea-mcp-bridge");
        let paths = AgentPaths::for_root(&root).with_bridge_bin(Some(bridge.clone()));
        let (servers, bridge_bin, bridge_server, warnings) = collect_servers(&paths, "claude:s1", &ws);
        assert_eq!(bridge_bin.as_deref(), Some(bridge.as_path()));
        assert_eq!(bridge_server.as_deref(), Some("tea_harness"));
        assert!(warnings.is_empty(), "{warnings:?}");
        let team = servers.iter().find(|s| s.name == "tea_team").expect("team bridge server injected");
        assert_eq!(team.source, "tea-bridge");
        assert!(team.is_bridge());
        assert!(!team.inherit_env && team.timeout_ms.is_none() && team.allow_tools.is_none());
        match &team.transport {
            InjectedTransport::Stdio { command, args, env, cwd } => {
                assert_eq!(command, &bridge.to_string_lossy().to_string());
                assert_eq!(args.first().map(String::as_str), Some("team"));
                assert!(args.windows(2).any(|w| w[0] == "--cwd" && w[1] == ws.to_string_lossy().as_ref()), "{args:?}");
                assert!(args.windows(2).any(|w| w[0] == "--config-dir" && w[1] == tea.to_string_lossy().as_ref()), "{args:?}");
                assert!(args.windows(2).any(|w| w[0] == "--session" && w[1] == "claude:s1"), "{args:?}");
                assert!(args.windows(2).any(|w| w[0] == "--member" && w[1] == "claude:s1"), "{args:?}");
                assert!(args.windows(2).any(|w| w[0] == "--vendor" && w[1] == "claude"), "{args:?}");
                assert_eq!(env.get("TEA_TEAM_MEMBER").map(String::as_str), Some("claude:s1"));
                assert_eq!(cwd, &None);
            }
            other => panic!("unexpected team transport: {other:?}"),
        }

        // A session key without a provider prefix is namespaced under `ext:`.
        let (servers, _, _, _) = collect_servers(&paths, "bare", &ws);
        let team = servers.iter().find(|s| s.name == "tea_team").expect("team bridge server injected");
        match &team.transport {
            InjectedTransport::Stdio { args, env, .. } => {
                assert!(args.windows(2).any(|w| w[0] == "--member" && w[1] == "ext:bare"), "{args:?}");
                assert!(args.windows(2).any(|w| w[0] == "--vendor" && w[1] == "bare"), "{args:?}");
                assert_eq!(env.get("TEA_TEAM_MEMBER").map(String::as_str), Some("ext:bare"));
            }
            other => panic!("unexpected team transport: {other:?}"),
        }
        assert_eq!(team_bridge_member_id("acp:gemini:s1"), "acp:gemini:s1");
        assert_eq!(team_bridge_vendor(""), "ext");

        // Existing user/plugin servers take precedence; the team entry gets a suffix.
        write(&tea.join("plugins/demo/plugin.json"), &json!({"name": "demo", "mcp": [{"name": "tea_team", "command": "user-team-mcp"}]}).to_string());
        write(&tea.join("plugins/state.json"), &json!({"demo": true}).to_string());
        let (servers, _, _, _) = collect_servers(&paths, "claude:s2", &ws);
        let names: Vec<&str> = servers.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"tea_team"), "plugin server keeps its name: {names:?}");
        assert!(names.contains(&"tea_team_bridge"), "team bridge is suffixed on collision: {names:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bridge_name_collision_is_suffixed_and_missing_bridge_warns() {
        let root = tmp("bridge-name");
        let ws = root.join("ws");
        let tea = root.join(".tea");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&tea).unwrap();
        let mut existing = vec![InjectedMcpServer {
            name: "tea_harness".into(),
            source: "tea".into(),
            transport: InjectedTransport::Http { url: "https://x.invalid".into(), headers: BTreeMap::new(), oauth: false },
            timeout_ms: None,
            allow_tools: None,
            inherit_env: false,
        }];
        let name = unique_bridge_name(&existing);
        assert_eq!(name, "tea_harness_bridge");
        existing.push(InjectedMcpServer { name: name.clone(), ..existing[0].clone() });
        assert_eq!(unique_bridge_name(&existing), "tea_harness_bridge2");
        assert_eq!(unique_server_name(&existing, "tea_team"), "tea_team");
        existing.push(InjectedMcpServer { name: "tea_team".into(), ..existing[0].clone() });
        assert_eq!(unique_server_name(&existing, "tea_team"), "tea_team_bridge");
        existing.push(InjectedMcpServer { name: "tea_team_bridge".into(), ..existing[0].clone() });
        assert_eq!(unique_server_name(&existing, "tea_team"), "tea_team_bridge2");

        // No explicit bridge + no sibling binary next to the test executable named tea-mcp-bridge:
        // simulate absence by checking warnings only when resolve returns None.
        let paths = AgentPaths::for_root(&root);
        if paths.resolve_bridge_bin().is_none() {
            let (servers, bin, server, warnings) = collect_servers(&paths, "claude:s", &ws);
            assert!(bin.is_none() && server.is_none());
            assert!(servers.is_empty());
            assert!(warnings.iter().any(|w| w.contains("tea-mcp-bridge")), "{warnings:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bundle_writes_session_scoped_claude_codex_and_acp_payloads_and_cleans_up() {
        let _env_lock = CAP_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp("bundle");
        let ws = root.join("ws");
        let tea = root.join(".tea");
        std::fs::create_dir_all(&ws).unwrap();
        setup_plugin(&tea);
        let bridge = root.join("bin").join("tea-mcp-bridge");
        let paths = AgentPaths::for_root(&root).with_bridge_bin(Some(bridge.clone()));
        let mut bundle = CapabilityBundle::build(&paths, "claude:sess-1", &ws).unwrap();
        let dir = bundle.dir().to_path_buf();
        // A Tea-owned project skill (.tea/skills) is also exported into the ephemeral Claude plugin dir.
        write(&ws.join(".tea/skills/proj-tea/SKILL.md"), "---\nname: proj-tea\ndescription: Tea project skill\n---\n\nBODY\n");
        assert!(dir.is_dir());
        assert!(dir.starts_with(sessions_root(&tea)));
        assert!(dir.join("meta.json").is_file());
        let caps: Value = serde_json::from_slice(&std::fs::read(dir.join("capabilities.json")).unwrap()).unwrap();
        assert_eq!(caps["session_key"], "claude:sess-1");
        assert!(caps["servers"].as_array().unwrap().iter().any(|s| s == "demo.stdio"));
        assert!(caps["servers"].as_array().unwrap().iter().any(|s| s == "tea_harness"));
        assert!(!caps.to_string().contains("s3cret"), "capabilities.json must not leak env secrets");
        assert!(!caps.to_string().contains("hdr-token"), "capabilities.json must not leak HTTP header secrets");
        assert!(!caps.to_string().contains("echo pre"), "capabilities.json must not embed hook commands");

        // Claude: --mcp-config + --settings hooks (globs translated) + --plugin-dir overlay.
        let injection = bundle.claude_injection().unwrap();
        let mcp_path = injection.mcp_config.clone().unwrap();
        let settings_path = injection.settings.clone().unwrap();
        assert!(mcp_path.starts_with(&dir) && settings_path.starts_with(&dir));
        assert_eq!(injection.plugin_dirs.len(), 1);
        let plugin_dir = &injection.plugin_dirs[0];
        assert!(plugin_dir.starts_with(&dir));
        let mcp: Value = serde_json::from_slice(&std::fs::read(&mcp_path).unwrap()).unwrap();
        let servers = mcp["mcpServers"].as_object().unwrap();
        assert_eq!(servers["demo.stdio"]["type"], "stdio");
        assert_eq!(servers["demo.stdio"]["command"], "demo-mcp");
        assert_eq!(servers["demo.stdio"]["env"]["DEMO_TOKEN"], "s3cret");
        assert_eq!(servers["demo-http"]["type"], "http");
        assert_eq!(servers["demo-http"]["url"], "https://example.invalid/mcp");
        assert_eq!(servers["demo-http"]["headers"], json!({"Authorization": "Bearer hdr-token"}));
        assert_eq!(servers["tea_harness"]["type"], "stdio");
        assert_eq!(servers["tea_harness"]["command"], bridge.to_string_lossy().as_ref());
        assert!(servers["tea_harness"]["args"].as_array().unwrap().iter().any(|a| a == "--session"));

        // Ephemeral Claude plugin dir: manifest + Tea-owned skill + plugin command.
        assert!(plugin_dir.join("plugin.json").is_file());
        assert!(plugin_dir.join(".claude-plugin/plugin.json").is_file());
        assert!(plugin_dir.join("skills/demo-skill/SKILL.md").is_file());
        let cmd = std::fs::read_to_string(plugin_dir.join("commands/demo-review.md")).unwrap();
        assert!(cmd.contains("Review the diff."));

        let settings: Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
        let pre = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 1, "{settings}");
        assert_eq!(pre[0]["matcher"], "^mcp__.*$");
        assert_eq!(pre[0]["hooks"][0]["type"], "command");
        assert_eq!(pre[0]["hooks"][0]["command"], "echo pre");
        assert_eq!(pre[0]["hooks"][0]["timeout"], 2);

        // Codex: dotted per-thread TOML overrides; dotted server names sanitized.
        let codex = bundle.codex_thread_config();
        let obj = codex.as_object().unwrap();
        assert_eq!(obj.get("mcp_servers.demo_stdio.command").and_then(Value::as_str), Some("demo-mcp"));
        assert_eq!(obj.get("mcp_servers.demo_stdio.args"), Some(&json!(["--stdio"])));
        assert_eq!(obj.get("mcp_servers.demo_stdio.env"), Some(&json!({"DEMO_TOKEN": "s3cret"})));
        assert!(obj.get("mcp_servers.demo_stdio.cwd").and_then(Value::as_str).unwrap().replace('\\', "/").ends_with("plugins/demo/srv"));
        assert_eq!(obj.get("mcp_servers.demo-http.url").and_then(Value::as_str), Some("https://example.invalid/mcp"));
        assert_eq!(obj.get("mcp_servers.demo-http.http_headers"), Some(&json!({"Authorization": "Bearer hdr-token"})));
        let bridge_key = obj.keys().find(|k| k.starts_with("mcp_servers.tea_harness.command")).expect("bridge command override");
        assert_eq!(obj.get(bridge_key.as_str()), Some(&json!(bridge.to_string_lossy().as_ref())));
        assert!(!obj.keys().any(|k| k.contains("demo.stdio")), "dotted raw name must not be used as a Codex key");
        // No hook keys injected into Codex (trust-gated by Codex itself).
        assert!(!obj.keys().any(|k| k.starts_with("hooks")));

        // ACP: stdio {name, command, args, env:[{name,value}]}; HTTP {type:http,...}.
        let acp = bundle.acp_mcp_servers();
        let ak = acp.iter().find(|v| v["name"] == "demo.stdio").unwrap();
        assert!(ak.get("type").is_none());
        assert_eq!(ak["command"], "demo-mcp");
        assert!(ak["env"].as_array().unwrap().iter().any(|e| e["name"] == "DEMO_TOKEN" && e["value"] == "s3cret"));
        let ah = acp.iter().find(|v| v["name"] == "demo-http").unwrap();
        assert_eq!(ah["type"], "http");
        assert_eq!(ah["url"], "https://example.invalid/mcp");
        assert_eq!(ah["headers"], json!([{"name": "Authorization", "value": "Bearer hdr-token"}]));
        let ab = acp.iter().find(|v| v["name"] == "tea_harness").unwrap();
        assert_eq!(ab["command"], bridge.to_string_lossy().as_ref());

        // Rebind rewrites session key in files.
        bundle.rebind("claude:sess-2").unwrap();
        let mcp2: Value = serde_json::from_slice(&std::fs::read(&mcp_path).unwrap()).unwrap();
        let args2 = mcp2["mcpServers"]["tea_harness"]["args"].as_array().unwrap();
        assert!(args2.windows(2).any(|w| w[0] == "--session" && w[1] == "claude:sess-2"), "{args2:?}");

        // Native config roots and workspace are untouched.
        assert!(!root.join(".claude").exists(), "no ~/.claude writes");
        assert!(!root.join(".codex").exists(), "no ~/.codex writes");
        assert!(!ws.join(".claude").exists() && !ws.join(".codex").exists());

        // Dropping removes the temp dir.
        drop(bundle);
        assert!(!dir.exists(), "capability temp dir is removed on drop");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_session_dirs_are_swept_but_active_bundles_survive() {
        let root = tmp("stale");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let paths = AgentPaths::for_root(&root).with_bridge_bin(Some(root.join("tea-mcp-bridge")));
        let live = CapabilityBundle::build(&paths, "claude:live", &ws).unwrap();
        let sroot = sessions_root(&paths.tea_home);
        // Dead owner pid -> stale.
        let dead = sroot.join("dead-owner");
        std::fs::create_dir_all(&dead).unwrap();
        write(&dead.join("meta.json"), &json!({"pid": 4_294_967_290u32, "created_at": now_secs()}).to_string());
        // Same-process leftover (not active) -> stale.
        let leftover = sroot.join("leftover");
        std::fs::create_dir_all(&leftover).unwrap();
        write(&leftover.join("meta.json"), &json!({"pid": std::process::id(), "created_at": now_secs()}).to_string());
        // Missing metadata, fresh -> kept (could be another process mid-create).
        let orphan = sroot.join("orphan");
        std::fs::create_dir_all(&orphan).unwrap();

        assert_eq!(cleanup_stale_sessions(&paths.tea_home), 2);
        assert!(!dead.exists(), "dead-owner dir removed");
        assert!(!leftover.exists(), "same-process leftover removed");
        assert!(orphan.exists(), "fresh orphan without metadata kept");
        assert!(live.dir().is_dir(), "active bundle must survive stale cleanup");
        assert!(live.dir().join("meta.json").is_file());
        let live_dir = live.dir().to_path_buf();
        drop(live);
        assert!(!live_dir.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn claude_matcher_translates_globs_and_keeps_plain_names() {
        assert_eq!(claude_matcher("mcp__*"), "^mcp__.*$");
        assert_eq!(claude_matcher("shell?"), "^shell.$");
        assert_eq!(claude_matcher("Bash"), "Bash");
        assert_eq!(claude_matcher("Edit|Write"), "Edit|Write");
    }

    #[test]
    fn unique_codex_name_sanitizes_and_dedupes() {
        let mut used = Vec::new();
        assert_eq!(unique_codex_name(&mut used, "demo.stdio"), "demo_stdio");
        assert_eq!(unique_codex_name(&mut used, "demo:stdio"), "demo_stdio_2");
        assert_eq!(unique_codex_name(&mut used, "!!!"), "server");
        assert_eq!(unique_codex_name(&mut used, "docs-mcp"), "docs-mcp");
    }
}
