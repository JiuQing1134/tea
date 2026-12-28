//! Layered configuration + workspace trust (Phase 1 / §16.5).
//!
//! Precedence: built-in defaults < user config < trusted project config
//! (`.tea/config.toml`) < env vars (`TEA_*`, handled by CLI) < CLI flags.
//! Untrusted workspaces never contribute project config. Secrets are NOT
//! accepted in config files (env/keyring only); unknown keys make that config
//! file invalid and are reported as warnings instead of being silently used.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Atomically replace a private configuration/state file.
///
/// The temporary file is created with owner-only permissions on Unix *before*
/// any bytes are written, synced, and renamed over the destination. Readers
/// therefore see either the old complete file or the new complete file, never
/// a half-written secret-bearing JSON/TOML file.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let stem = path.file_name().and_then(|s| s.to_str()).unwrap_or("state");
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = parent.join(format!(".{stem}.{}.{}.tmp", std::process::id(), nanos));
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        replace_file(&tmp, path)?;
        #[cfg(unix)]
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res
}

fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
        const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

        #[link(name = "kernel32", kind = "raw-dylib")]
        extern "system" {
            fn MoveFileExW(existing_file_name: *const u16, new_file_name: *const u16, flags: u32) -> i32;
        }

        let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: both buffers are NUL-terminated UTF-16 paths that remain alive
        // for the duration of the synchronous Win32 call.
        let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// Parse and normalize a user-supplied reasoning-effort level.
///
/// Accepted (trimmed, ASCII case-insensitive):
/// - `""`, `"default"`, `"auto"` → `Ok(None)` (provider default);
/// - `"none"` → `Ok(Some("off"))` (alias; the OpenAI wire name is `"none"`);
/// - any safe level token of 1..=32 characters: an ASCII lowercase letter
///   followed by ASCII lowercase letters, digits, `'-'` or `'_'`. This
///   accepts the common levels (`minimal`, `low`, `medium`, `high`, `xhigh`,
///   `max`, `ultra`, `ultrahigh`) as well as provider-specific custom levels.
///
/// Everything else (spaces, shell metacharacters, newlines, leading digits or
/// dashes, tokens longer than 32 characters, non-ASCII) is rejected.
pub fn normalize_reasoning_effort(raw: &str) -> Result<Option<String>, String> {
    let level = raw.trim().to_ascii_lowercase();
    if matches!(level.as_str(), "" | "default" | "auto") {
        return Ok(None);
    }
    if level == "none" {
        return Ok(Some("off".to_string()));
    }
    let bytes = level.as_bytes();
    let safe = (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_');
    if safe {
        Ok(Some(level))
    } else {
        Err(format!("invalid reasoning effort `{raw}` (expected default|off|minimal|low|medium|high|xhigh|max|ultra, or a custom level such as ultrahigh)"))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VerifyConfig {
    /// Shell command strings run by the `verify` tool when no explicit
    /// `commands` argument and no auto-detected project plan are desired.
    #[serde(default)]
    pub commands: Vec<String>,
}

/// One declarative permission rule from config (`[[permissions]]`).
/// `effect` is `allow` | `ask` | `deny`; `exact = true` matches the resource
/// literally (no glob expansion).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PermissionRuleConfig {
    pub action: String,
    pub resource: String,
    pub effect: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub exact: bool,
}

/// One MCP stdio server (`[[mcp.servers]]`). User config servers are always
/// available; project-config servers load only for trusted workspaces and can
/// never redefine a user-configured server with the same name.
/// One lifecycle hook (`[[hooks]]`): `event` is `pre_tool`, `post_tool` or
/// `turn_end`; `command` runs via the platform shell in the workspace root.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HookConfig {
    pub event: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Optional glob matcher on the tool name for `pre_tool` / `post_tool`
    /// hooks (e.g. `shell` or `mcp__*`); ignored for `turn_end`.
    #[serde(default)]
    pub matcher: Option<String>,
}

/// OAuth 2.1 settings for a Streamable-HTTP MCP server (`[mcp.servers.oauth]`).
/// When present, the client performs MCP authorization discovery (RFC 9728
/// protected-resource metadata → authorization-server metadata → PKCE S256
/// authorization-code flow) and caches bearer tokens in `token_file`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthEntry {
    /// Authorization-server issuer/base URL (overrides metadata discovery).
    #[serde(default)]
    pub authorization_server: Option<String>,
    /// Pre-registered OAuth client id (otherwise dynamic client registration).
    #[serde(default)]
    pub client_id: Option<String>,
    /// Name of an environment variable holding the client secret (preferred:
    /// keeps secrets out of config files; read at connect time).
    #[serde(default)]
    pub client_secret_env: Option<String>,
    /// Client secret stored directly in config (discouraged; use `client_secret_env`).
    #[serde(default)]
    pub client_secret: Option<String>,
    /// Requested scopes (default: none / server default).
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    /// Localhost callback port for the redirect URI (default: ephemeral port).
    #[serde(default)]
    pub redirect_port: Option<u16>,
    /// Token cache file path (default: `<config dir>/mcp-oauth-<server>.json`).
    #[serde(default)]
    pub token_file: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct McpServerEntry {
    pub name: String,
    /// Stdio transport: executable to spawn. Exactly one of `command` / `url`
    /// must be set.
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Streamable HTTP transport: MCP endpoint URL (e.g. `https://host/mcp`).
    /// Mutually exclusive with a non-empty `command`.
    #[serde(default)]
    pub url: Option<String>,
    /// OAuth 2.1 settings for an HTTP server.
    #[serde(default)]
    pub oauth: Option<McpOAuthEntry>,
    /// Per-request timeout in milliseconds (default 30000; clamped 100..=300000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Optional allowlist of MCP tool names to expose (`*` suffix globs).
    #[serde(default)]
    pub allow_tools: Option<Vec<String>>,
    /// Extra environment variables for a stdio MCP server, merged over the
    /// baseline environment (an entry overrides a baseline variable of the
    /// same name). Treat values like secrets: `te doctor` and
    /// `te mcp list` print key names only, never values.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Inherit the full parent environment for a stdio MCP server (default
    /// `false`: only a minimal baseline allowlist, `pass_env`, and `env` are
    /// passed, so API keys/tokens in the parent environment are not exposed
    /// to third-party MCP servers). Ignored for HTTP servers.
    #[serde(default)]
    pub inherit_env: bool,
    /// Names of parent environment variables to forward to a stdio MCP server
    /// when `inherit_env = false` (missing variables are skipped). Ignored for
    /// HTTP servers.
    #[serde(default)]
    pub pass_env: Vec<String>,
    /// Working directory for a stdio MCP server. Relative paths resolve
    /// against the directory `te` is started in.
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: Vec<McpServerEntry>,
}

/// Subagent tool settings (`[subagent]`). Merged field-by-field from user
/// config then trusted project config.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SubagentFileConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub read_only: Option<bool>,
    #[serde(default)]
    pub max_steps: Option<u32>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_depth: Option<u32>,
}

fn overlay_subagent(base: &mut Option<SubagentFileConfig>, top: &Option<SubagentFileConfig>) {
    let Some(top) = top else { return };
    let b = base.get_or_insert_with(SubagentFileConfig::default);
    if top.enabled.is_some() {
        b.enabled = top.enabled;
    }
    if top.read_only.is_some() {
        b.read_only = top.read_only;
    }
    if top.max_steps.is_some() {
        b.max_steps = top.max_steps;
    }
    if top.timeout_ms.is_some() {
        b.timeout_ms = top.timeout_ms;
    }
    if top.max_depth.is_some() {
        b.max_depth = top.max_depth;
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub planner_model: Option<String>,
    #[serde(default)]
    pub verifier_model: Option<String>,
    /// Model for the summarizer role (LLM narrative summary during compaction).
    #[serde(default)]
    pub summarizer_model: Option<String>,
    /// Model for the `subagent` tool's nested runs.
    #[serde(default)]
    pub subagent_model: Option<String>,
    #[serde(default)]
    pub policy_mode: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub plan_first: Option<bool>,
    #[serde(default)]
    pub no_verify: Option<bool>,
    #[serde(default)]
    pub scope_allow: Option<Vec<String>>,
    #[serde(default)]
    pub lsp_enabled: Option<bool>,
    #[serde(default)]
    pub verify: Option<VerifyConfig>,
    /// Declarative policy rules (`[[permissions]]`). Project rules apply only
    /// when the workspace is trusted; user rules always apply (User scope).
    #[serde(default)]
    pub permissions: Vec<PermissionRuleConfig>,
    /// MCP stdio servers (`[[mcp.servers]]`).
    #[serde(default)]
    pub mcp: Option<McpConfig>,
    /// Lifecycle hooks (`[[hooks]]`). Project hooks apply only when trusted.
    #[serde(default)]
    pub hooks: Vec<HookConfig>,
    /// Opt into an LLM narrative summary during context compaction (the
    /// deterministic checkpoint is always kept; failures fall back).
    #[serde(default)]
    pub compaction_llm: Option<bool>,
    /// Explicitly enable/disable the independent verifier role. Default:
    /// enabled when `verifier_model` is set.
    #[serde(default)]
    pub verifier_enabled: Option<bool>,
    /// Subagent tool settings (`[subagent]`).
    #[serde(default)]
    pub subagent: Option<SubagentFileConfig>,
    /// Lifetime in days for persisted "always allow" grants created from now
    /// on (`None` = never expire). Existing grants keep their `expires_at`.
    #[serde(default)]
    pub approval_grant_ttl_days: Option<u32>,
    /// Model pairing preset (adapted from MiniMax Bunny): `fast` (all
    /// deepseek-flash), `balanced` (planner/verifier deepseek-v4-pro, others
    /// flash), `ultimate` (all deepseek-v4-pro), `custom`/unset (no preset).
    /// Only fills role models that are not explicitly configured.
    #[serde(default)]
    pub preset: Option<String>,
    /// User config only; project config values are ignored.
    #[serde(default)]
    pub trusted_workspaces: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct EffectiveConfig {
    pub config: FileConfig,
    pub trusted: bool,
    pub project_config_loaded: bool,
    pub user_config_path: PathBuf,
    pub project_config_path: PathBuf,
    pub warnings: Vec<String>,
}

impl EffectiveConfig {
    /// Valid hook entries (known event, non-empty command).
    pub fn hooks(&self) -> Vec<HookConfig> {
        self.config
            .hooks
            .iter()
            .filter(|h| matches!(h.event.as_str(), "pre_tool" | "post_tool" | "turn_end") && !h.command.trim().is_empty())
            .cloned()
            .collect()
    }

    /// Valid MCP server entries: non-empty name and exactly one transport
    /// (`command` for stdio or `http(s)://` `url` for Streamable HTTP).
    pub fn mcp_servers(&self) -> Vec<McpServerEntry> {
        self.config.mcp.as_ref().map(|m| m.servers.iter().filter(|s| mcp_entry_valid(s)).cloned().collect()).unwrap_or_default()
    }

    pub fn verify_commands(&self) -> Vec<String> {
        self.config.verify.as_ref().map(|v| v.commands.clone()).unwrap_or_default()
    }
}

/// Overlay `top` (higher precedence) onto `base`; `top`'s trusted list is ignored.
fn overlay(base: &mut FileConfig, top: &FileConfig) {
    if top.preset.is_some() {
        base.preset = top.preset.clone();
    }
    if top.provider.is_some() {
        base.provider = top.provider.clone();
    }
    if top.model.is_some() {
        base.model = top.model.clone();
    }
    if top.planner_model.is_some() {
        base.planner_model = top.planner_model.clone();
    }
    if top.verifier_model.is_some() {
        base.verifier_model = top.verifier_model.clone();
    }
    if top.summarizer_model.is_some() {
        base.summarizer_model = top.summarizer_model.clone();
    }
    if top.subagent_model.is_some() {
        base.subagent_model = top.subagent_model.clone();
    }
    if top.compaction_llm.is_some() {
        base.compaction_llm = top.compaction_llm;
    }
    if top.verifier_enabled.is_some() {
        base.verifier_enabled = top.verifier_enabled;
    }
    overlay_subagent(&mut base.subagent, &top.subagent);
    if top.approval_grant_ttl_days.is_some() {
        base.approval_grant_ttl_days = top.approval_grant_ttl_days;
    }
    if top.policy_mode.is_some() {
        base.policy_mode = top.policy_mode.clone();
    }
    if top.context_window.is_some() {
        base.context_window = top.context_window;
    }
    if top.plan_first.is_some() {
        base.plan_first = top.plan_first;
    }
    if top.no_verify.is_some() {
        base.no_verify = top.no_verify;
    }
    if top.scope_allow.is_some() {
        base.scope_allow = top.scope_allow.clone();
    }
    if top.lsp_enabled.is_some() {
        base.lsp_enabled = top.lsp_enabled;
    }
    if let Some(v) = &top.verify {
        base.verify = Some(v.clone());
    }
    if !top.permissions.is_empty() {
        base.permissions.extend(top.permissions.clone());
    }
    if !top.hooks.is_empty() {
        base.hooks.extend(top.hooks.clone());
    }
    if let Some(top_mcp) = &top.mcp {
        let base_mcp = base.mcp.get_or_insert_with(McpConfig::default);
        let mut known: Vec<String> = base_mcp.servers.iter().map(|s| s.name.clone()).collect();
        for srv in &top_mcp.servers {
            // A project config can add servers but never redefine a server
            // already configured by the user (or an earlier project entry).
            if known.iter().any(|n| n == &srv.name) {
                continue;
            }
            known.push(srv.name.clone());
            base_mcp.servers.push(srv.clone());
        }
    }
}

/// True when an MCP server entry has a name and exactly one valid transport.
fn mcp_entry_valid(s: &McpServerEntry) -> bool {
    if s.name.trim().is_empty() {
        return false;
    }
    let has_cmd = !s.command.trim().is_empty();
    let url = s.url.as_deref().map(str::trim).unwrap_or("");
    let has_url = !url.is_empty();
    (has_cmd ^ has_url)
        && (!has_url || url.starts_with("http://") || url.starts_with("https://"))
        && s.env.iter().all(|(k, v)| mcp_env_entry_valid(k, v))
        && s.pass_env.iter().all(|n| mcp_env_key_valid(n))
        && !s.cwd.as_deref().map(|c| c.contains('\0')).unwrap_or(false)
}

/// An environment variable *name* is valid when it is non-empty and contains
/// neither `=` (the OS convention `KEY=VALUE` cannot represent it
/// unambiguously) nor a NUL byte.
fn mcp_env_key_valid(key: &str) -> bool {
    !key.is_empty() && !key.contains('=') && !key.contains('\0')
}

/// An extra MCP environment variable is valid when the key is valid and the
/// value contains no NUL byte.
fn mcp_env_entry_valid(key: &str, value: &str) -> bool {
    mcp_env_key_valid(key) && !value.contains('\0')
}

fn non_empty_var(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// Resolve the Tea home directory (`~/.tea`, like `~/.claude` / `~/.codex`)
/// from explicit inputs. Pure and testable.
///
/// Precedence:
/// 1. `TEA_CONFIG_DIR` — the exact directory (tests / custom installs);
/// 2. `TEA_HOME` — a home directory whose `.tea` subfolder is used
///    (`$TEA_HOME/.tea`, mainly for isolation in tests);
/// 3. `home` (`HOME`, else `USERPROFILE`) → `<home>/.tea`;
/// 4. `.tea` in the current directory when no home is known.
fn nonempty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

pub fn resolve_config_dir(config_override: Option<&str>, tea_home: Option<&str>, home: Option<&str>) -> PathBuf {
    if nonempty(config_override).is_some() {
        // Keep the exact override value for backwards compatibility.
        return PathBuf::from(config_override.unwrap_or(""));
    }
    if let Some(h) = nonempty(tea_home) {
        return PathBuf::from(h).join(".tea");
    }
    if let Some(h) = nonempty(home) {
        return PathBuf::from(h).join(".tea");
    }
    PathBuf::from(".tea")
}

/// Legacy config directory used before Tea moved to `~/.tea`:
/// `%APPDATA%\tea` on Windows, else `$XDG_CONFIG_HOME/tea` or
/// `~/.config/tea`. Pure and testable.
pub fn legacy_config_dir_from(appdata: Option<&str>, xdg: Option<&str>, home: Option<&str>, windows: bool) -> Option<PathBuf> {
    if windows {
        if let Some(a) = nonempty(appdata) {
            return Some(PathBuf::from(a).join("tea"));
        }
    }
    if let Some(x) = nonempty(xdg) {
        return Some(PathBuf::from(x).join("tea"));
    }
    nonempty(home).map(|h| PathBuf::from(h).join(".config").join("tea"))
}

/// Legacy config directory on this machine (see [`legacy_config_dir_from`]).
pub fn legacy_config_dir() -> Option<PathBuf> {
    let appdata = non_empty_var("APPDATA");
    let xdg = non_empty_var("XDG_CONFIG_HOME");
    let home = non_empty_var("HOME").or_else(|| non_empty_var("USERPROFILE"));
    legacy_config_dir_from(appdata.as_deref(), xdg.as_deref(), home.as_deref(), cfg!(windows))
}

/// Best-effort one-time copy of missing entries from the legacy config
/// directory into the new Tea home directory.
///
/// Existing files in `new_dir` are never overwritten, legacy files are never
/// deleted, and all I/O errors are ignored (migration must not break startup).
pub fn migrate_legacy_config_dir(new_dir: &Path, legacy_dir: &Path) {
    if !legacy_dir.is_dir() || new_dir == legacy_dir {
        return;
    }
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(new_dir), std::fs::canonicalize(legacy_dir)) {
        if a == b {
            return;
        }
    }
    copy_missing_entries(legacy_dir, new_dir);
}

fn copy_missing_entries(src: &Path, dst: &Path) {
    if std::fs::create_dir_all(dst).is_err() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(src) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let to = dst.join(entry.file_name());
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.is_dir() {
            if to.exists() && !to.is_dir() {
                continue;
            }
            copy_missing_entries(&path, &to);
        } else if meta.is_file() && !to.exists() {
            let _ = std::fs::copy(&path, &to);
        }
    }
}

/// Resolve the user's Tea home directory:
/// `TEA_CONFIG_DIR` override > `$TEA_HOME/.tea` > `~/.tea` (`HOME` /
/// `USERPROFILE`).
///
/// On the real home path (`~/.tea`, no overrides) the first call lazily copies
/// missing entries from the legacy directory (`%APPDATA%\tea` on Windows,
/// `$XDG_CONFIG_HOME/tea` or `~/.config/tea` elsewhere) into `~/.tea`, so
/// existing settings and API-key profiles survive the move. The legacy
/// directory is left untouched; entries already in `~/.tea` win.
pub fn default_config_dir() -> PathBuf {
    let config_override = non_empty_var("TEA_CONFIG_DIR");
    let tea_home = non_empty_var("TEA_HOME");
    let home = non_empty_var("HOME").or_else(|| non_empty_var("USERPROFILE"));
    let dir = resolve_config_dir(config_override.as_deref(), tea_home.as_deref(), home.as_deref());
    if config_override.is_none() && tea_home.is_none() {
        static LEGACY_MIGRATED: std::sync::Once = std::sync::Once::new();
        LEGACY_MIGRATED.call_once(|| {
            if let Some(legacy) = legacy_config_dir() {
                migrate_legacy_config_dir(&dir, &legacy);
            }
        });
    }
    dir
}

pub fn user_config_path(config_dir: &Path) -> PathBuf {
    config_dir.join("config.toml")
}

pub fn project_config_path(workspace: &Path) -> PathBuf {
    workspace.join(".tea").join("config.toml")
}

/// Canonical, slash-normalized workspace identity used for trust checks.
pub fn normalize_workspace(path: &Path) -> String {
    let abs = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(path) };
    let canon = std::fs::canonicalize(&abs).unwrap_or(abs);
    let s = canon.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s).to_string();
    let s = s.trim_end_matches('/').to_string();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

fn parse_config_file(path: &Path, warnings: &mut Vec<String>) -> Option<FileConfig> {
    match read_config_strict(path) {
        Ok(Some(c)) => Some(c),
        Ok(None) => None,
        Err(e) => {
            warnings.push(format!("ignored invalid config {}: {e}", path.display()));
            None
        }
    }
}

/// Read a user config without losing the distinction between "missing" and
/// "present but corrupt". Mutating commands must use this variant: silently
/// replacing a corrupt config with defaults would erase unrelated settings.
fn read_config_strict(path: &Path) -> std::io::Result<Option<FileConfig>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if text.trim().is_empty() {
        return Ok(Some(FileConfig::default()));
    }
    toml::from_str::<FileConfig>(&text)
        .map(Some)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("invalid config file {}: {e}", path.display())))
}

pub fn load_user_config(config_dir: &Path) -> (FileConfig, Vec<String>) {
    let mut warnings = Vec::new();
    let cfg = parse_config_file(&user_config_path(config_dir), &mut warnings).unwrap_or_default();
    (cfg, warnings)
}

pub fn is_trusted(workspace: &Path, config_dir: &Path) -> bool {
    let (user, _) = load_user_config(config_dir);
    let target = normalize_workspace(workspace);
    user.trusted_workspaces.iter().any(|w| normalize_workspace(Path::new(w)) == target)
}

pub fn allow_workspace(workspace: &Path, config_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(config_dir)?;
    let path = user_config_path(config_dir);
    let mut cfg = read_config_strict(&path)?.unwrap_or_default();
    let norm = normalize_workspace(workspace);
    if !cfg.trusted_workspaces.iter().any(|w| normalize_workspace(Path::new(w)) == norm) {
        cfg.trusted_workspaces.push(norm);
    }
    let bytes = toml::to_string_pretty(&cfg).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_private_atomic(&path, bytes.as_bytes())
}

pub fn revoke_workspace(workspace: &Path, config_dir: &Path) -> std::io::Result<bool> {
    let path = user_config_path(config_dir);
    let Some(mut cfg) = read_config_strict(&path)? else {
        return Ok(false);
    };
    let norm = normalize_workspace(workspace);
    let before = cfg.trusted_workspaces.len();
    cfg.trusted_workspaces.retain(|w| normalize_workspace(Path::new(w)) != norm);
    let removed = cfg.trusted_workspaces.len() != before;
    if removed {
        let bytes = toml::to_string_pretty(&cfg).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        write_private_atomic(&path, bytes.as_bytes())?;
    }
    Ok(removed)
}

/// Load effective configuration for `workspace` using an explicit config dir.
pub fn load_effective_in(workspace: &Path, config_dir: &Path) -> EffectiveConfig {
    let mut warnings = Vec::new();
    let user_path = user_config_path(config_dir);
    let (mut merged, user_warnings) = load_user_config(config_dir);
    warnings.extend(user_warnings);
    if let Some(p) = merged.preset.clone() {
        let lower = p.trim().to_ascii_lowercase();
        match lower.as_str() {
            "fast" | "balanced" | "ultimate" | "custom" => merged.preset = Some(lower),
            _ => {
                warnings.push(format!("preset `{p}`: unknown preset (expected fast|balanced|ultimate|custom) — preset ignored"));
                merged.preset = None;
            }
        }
    }
    // Trusted list is user-only and never overlaid from project config.
    let trusted_list = merged.trusted_workspaces.clone();
    let norm = normalize_workspace(workspace);
    let trusted = trusted_list.iter().any(|w| normalize_workspace(Path::new(w)) == norm);

    let proj_path = project_config_path(workspace);
    let mut project_loaded = false;
    if proj_path.is_file() {
        if trusted {
            if let Some(proj) = parse_config_file(&proj_path, &mut warnings) {
                if !proj.trusted_workspaces.is_empty() {
                    warnings.push(format!("ignored trusted_workspaces in project config {}", proj_path.display()));
                }
                overlay(&mut merged, &proj);
                project_loaded = true;
            }
        } else {
            warnings.push(format!("project config {} ignored: workspace is not trusted (run `te trust allow`)", proj_path.display()));
        }
    }
    merged.trusted_workspaces = trusted_list;
    for (i, h) in merged.hooks.iter().enumerate() {
        if !matches!(h.event.as_str(), "pre_tool" | "post_tool" | "turn_end") {
            warnings.push(format!("hooks[{i}]: unknown event `{}` (expected pre_tool | post_tool | turn_end) — hook ignored", h.event));
        } else if h.command.trim().is_empty() {
            warnings.push(format!("hooks[{i}] (`{}`): empty command — hook ignored", h.event));
        }
    }
    if let Some(mcp) = &merged.mcp {
        for (i, srv) in mcp.servers.iter().enumerate() {
            if srv.name.trim().is_empty() {
                warnings.push(format!("mcp.servers[{i}]: empty name — server ignored"));
                continue;
            }
            let has_cmd = !srv.command.trim().is_empty();
            let url = srv.url.as_deref().map(str::trim).unwrap_or("");
            let has_url = !url.is_empty();
            if has_cmd && has_url {
                warnings.push(format!("mcp.servers[{i}] (`{}`): both command and url set — server ignored (choose one transport)", srv.name));
            } else if !has_cmd && !has_url {
                warnings.push(format!("mcp.servers[{i}] (`{}`): empty command and url — server ignored", srv.name));
            } else if has_url && !(url.starts_with("http://") || url.starts_with("https://")) {
                warnings.push(format!("mcp.servers[{i}] (`{}`): url must start with http:// or https:// — server ignored", srv.name));
            } else if let Some((k, _)) = srv.env.iter().find(|(k, v)| !mcp_env_entry_valid(k, v)) {
                warnings.push(format!(
                    "mcp.servers[{i}] (`{}`): invalid env entry `{k}` (key must be non-empty without `=`; no NUL bytes) — server ignored",
                    srv.name
                ));
            } else if let Some(k) = srv.pass_env.iter().find(|k| !mcp_env_key_valid(k)) {
                warnings.push(format!(
                    "mcp.servers[{i}] (`{}`): invalid pass_env name `{k}` (must be non-empty without `=`; no NUL bytes) — server ignored",
                    srv.name
                ));
            } else if srv.cwd.as_deref().map(|c| c.contains('\0')).unwrap_or(false) {
                warnings.push(format!("mcp.servers[{i}] (`{}`): cwd contains a NUL byte — server ignored", srv.name));
            }
        }
    }
    EffectiveConfig { config: merged, trusted, project_config_loaded: project_loaded, user_config_path: user_path, project_config_path: proj_path, warnings }
}

/// Load effective configuration using the default user config directory.
pub fn load_effective(workspace: &Path) -> EffectiveConfig {
    load_effective_in(workspace, &default_config_dir())
}

// ---------------------------------------------------------------------------
// Persisted approval grants (Phase 5): "Always allow" decisions.
// Stored in `<config dir>/approvals.toml`, scoped per normalized workspace.
// Only rememberable requests are ever recorded (enforced by the kernel).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GrantRecord {
    /// Normalized workspace identity (see `normalize_workspace`).
    pub workspace: String,
    pub action: String,
    /// Exact resource string (never a glob when converted to a policy rule).
    pub resource: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub created_at: String,
    /// Optional expiry as unix seconds. `None` = never expires. Expired grants
    /// stay in the file (visible in `te approvals list`) but are ignored
    /// when building policy rules.
    #[serde(default)]
    pub expires_at: Option<u64>,
}

impl GrantRecord {
    pub fn is_expired(&self, now_unix: u64) -> bool {
        matches!(self.expires_at, Some(e) if e <= now_unix)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GrantsFile {
    #[serde(default)]
    grants: Vec<GrantRecord>,
}

pub fn approvals_path(config_dir: &Path) -> PathBuf {
    config_dir.join("approvals.toml")
}

/// Load persisted grants. A malformed file yields an empty list (callers that
/// need the error use `load_grants_checked`).
pub fn load_grants(config_dir: &Path) -> Vec<GrantRecord> {
    load_grants_checked(config_dir).unwrap_or_default()
}

pub fn load_grants_checked(config_dir: &Path) -> std::io::Result<Vec<GrantRecord>> {
    let path = approvals_path(config_dir);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let file: GrantsFile = toml::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("invalid approvals file: {e}")))?;
    Ok(file.grants)
}

fn write_grants(config_dir: &Path, grants: &[GrantRecord]) -> std::io::Result<()> {
    std::fs::create_dir_all(config_dir)?;
    let file = GrantsFile { grants: grants.to_vec() };
    let body = toml::to_string_pretty(&file).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let path = approvals_path(config_dir);
    write_private_atomic(&path, body.as_bytes())
}

/// Persist an "always allow" grant for `grant.workspace` (normalized here).
/// Returns `Ok(true)` when a new grant was added, `Ok(false)` for a duplicate.
pub fn add_grant(config_dir: &Path, grant: &GrantRecord) -> std::io::Result<bool> {
    let norm = normalize_workspace(Path::new(&grant.workspace));
    let record = GrantRecord { workspace: norm, ..grant.clone() };
    let mut grants = load_grants_checked(config_dir)?;
    let dup = grants.iter().any(|g| g.workspace == record.workspace && g.action == record.action && g.resource == record.resource);
    if dup {
        return Ok(false);
    }
    grants.push(record);
    write_grants(config_dir, &grants)?;
    Ok(true)
}

/// Grants that apply to `workspace` (normalized comparison).
pub fn grants_for_workspace(config_dir: &Path, workspace: &Path) -> Vec<GrantRecord> {
    let norm = normalize_workspace(workspace);
    load_grants(config_dir).into_iter().filter(|g| normalize_workspace(Path::new(&g.workspace)) == norm).collect()
}

/// Remove every persisted grant for `workspace`. Returns how many were removed.
pub fn revoke_grants_for_workspace(config_dir: &Path, workspace: &Path) -> std::io::Result<usize> {
    let norm = normalize_workspace(workspace);
    let grants = load_grants_checked(config_dir)?;
    let before = grants.len();
    let kept: Vec<GrantRecord> = grants.into_iter().filter(|g| normalize_workspace(Path::new(&g.workspace)) != norm).collect();
    let removed = before - kept.len();
    if removed > 0 {
        write_grants(config_dir, &kept)?;
    }
    Ok(removed)
}

/// Remove one persisted grant of `workspace` by its 1-based position in
/// `grants_for_workspace` order (the numbering shown by `te approvals
/// list`). Returns the removed record, or `None` when the index is out of
/// range. Grants of other workspaces are untouched.
pub fn revoke_grant_at(config_dir: &Path, workspace: &Path, index: usize) -> std::io::Result<Option<GrantRecord>> {
    if index == 0 {
        return Ok(None);
    }
    let norm = normalize_workspace(workspace);
    let mut grants = load_grants_checked(config_dir)?;
    let mut seen = 0usize;
    let mut target: Option<usize> = None;
    for (i, g) in grants.iter().enumerate() {
        if normalize_workspace(Path::new(&g.workspace)) == norm {
            seen += 1;
            if seen == index {
                target = Some(i);
                break;
            }
        }
    }
    let Some(pos) = target else {
        return Ok(None);
    };
    let removed = grants.remove(pos);
    write_grants(config_dir, &grants)?;
    Ok(Some(removed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_config_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn reasoning_effort_normalization_accepts_standard_and_custom_levels() {
        for raw in ["", "  ", "default", " DEFAULT ", "auto", " Auto "] {
            assert_eq!(normalize_reasoning_effort(raw).unwrap(), None, "{raw:?}");
        }
        for level in ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "ultrahigh"] {
            assert_eq!(normalize_reasoning_effort(level).unwrap(), Some(level.to_string()));
            assert_eq!(normalize_reasoning_effort(&format!(" {} ", level.to_ascii_uppercase())).unwrap(), Some(level.to_string()));
        }
        // "none" is an alias for "off".
        assert_eq!(normalize_reasoning_effort("none").unwrap(), Some("off".to_string()));
        assert_eq!(normalize_reasoning_effort(" None ").unwrap(), Some("off".to_string()));
        // Provider-specific custom safe tokens are accepted (letters/digits/-/_).
        for level in ["very-high", "custom_level1", "a", "tier2"] {
            assert_eq!(normalize_reasoning_effort(level).unwrap(), Some(level.to_string()));
        }
        // 32 chars is the limit.
        let max_len = "a".repeat(32);
        assert_eq!(normalize_reasoning_effort(&max_len).unwrap(), Some(max_len.clone()));

        // Unsafe or malformed tokens are rejected with a helpful message.
        let too_long = "a".repeat(33);
        for bad in ["bad level", "high\n--flag", "high\n--no-verify", "--high", "-high", "4x", "high!", "high;rm -rf", "high\tlow", "héight", too_long.as_str()]
        {
            let err = normalize_reasoning_effort(bad).unwrap_err();
            assert!(err.contains("invalid reasoning effort"), "{bad:?}: {err}");
            assert!(err.contains("custom level"), "{bad:?}: {err}");
        }
        assert!(normalize_reasoning_effort("bad level").unwrap_err().contains("`bad level`"));
    }

    #[test]
    fn user_config_then_trusted_project_overrides() {
        let root = tmp("precedence");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            "provider = \"deepseek\"\nmodel = \"deepseek-chat\"\npolicy_mode = \"workspace-write\"\n[verify]\ncommands = [\"cargo test\"]\n",
        )
        .unwrap();
        std::fs::write(project_config_path(&ws), "model = \"deepseek-reasoner\"\nscope_allow = [\"src/**\"]\n[verify]\ncommands = [\"cargo check\"]\n")
            .unwrap();

        // Untrusted: project config is ignored with a warning.
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(!eff.trusted);
        assert!(!eff.project_config_loaded);
        assert_eq!(eff.config.model.as_deref(), Some("deepseek-chat"));
        assert_eq!(eff.verify_commands(), vec!["cargo test"]);
        assert!(eff.warnings.iter().any(|w| w.contains("not trusted")));

        // Trust the workspace -> project config overlays user config.
        allow_workspace(&ws, &cfg_dir).unwrap();
        assert!(is_trusted(&ws, &cfg_dir));
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.trusted && eff.project_config_loaded);
        assert_eq!(eff.config.model.as_deref(), Some("deepseek-reasoner"));
        assert_eq!(eff.config.provider.as_deref(), Some("deepseek"));
        assert_eq!(eff.config.policy_mode.as_deref(), Some("workspace-write"));
        assert_eq!(eff.verify_commands(), vec!["cargo check"]);
        assert_eq!(eff.config.scope_allow, Some(vec!["src/**".to_string()]));

        // Revoke.
        assert!(revoke_workspace(&ws, &cfg_dir).unwrap());
        assert!(!is_trusted(&ws, &cfg_dir));
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.model.as_deref(), Some("deepseek-chat"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn secrets_in_config_are_rejected_as_unknown_fields() {
        let root = tmp("secrets");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(project_config_path(&ws), "api_key = \"sk-secret\"\n").unwrap();
        allow_workspace(&ws, &cfg_dir).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(!eff.project_config_loaded);
        assert!(eff.warnings.iter().any(|w| w.contains("invalid config")), "{:?}", eff.warnings);
        // Ensure the secret was not merged anywhere.
        let serialized = toml::to_string(&eff.config).unwrap_or_default();
        assert!(!serialized.contains("sk-secret"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_cannot_self_trust() {
        let root = tmp("selftrust");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let ws_norm = normalize_workspace(&ws);
        std::fs::write(project_config_path(&ws), format!("trusted_workspaces = [\"{ws_norm}\"]\nmodel = \"x\"\n")).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(!eff.trusted);
        assert!(!eff.project_config_loaded);
        assert!(eff.config.model.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn permissions_rules_from_user_and_trusted_project_only() {
        let root = tmp("permissions");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            "[[permissions]]\naction = \"shell.exec\"\nresource = \"cargo *\"\neffect = \"allow\"\nreason = \"builds\"\n",
        )
        .unwrap();
        std::fs::write(
            project_config_path(&ws),
            "[[permissions]]\naction = \"fs.write\"\nresource = \"src/**\"\neffect = \"deny\"\n[[permissions]]\naction = \"fs.write\"\nresource = \"generated/x.rs\"\neffect = \"allow\"\nexact = true\n",
        )
        .unwrap();

        // Untrusted: only the user rule is present.
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.permissions.len(), 1);
        assert_eq!(eff.config.permissions[0].action, "shell.exec");
        assert_eq!(eff.config.permissions[0].effect, "allow");
        assert!(!eff.config.permissions[0].exact);

        // Trusted: project rules are appended after user rules.
        allow_workspace(&ws, &cfg_dir).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.permissions.len(), 3);
        assert_eq!(eff.config.permissions[1].action, "fs.write");
        assert_eq!(eff.config.permissions[1].effect, "deny");
        assert!(eff.config.permissions[2].exact);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn persisted_grants_roundtrip_dedupe_and_scope_by_workspace() {
        let root = tmp("grants");
        let cfg_dir = root.join("cfg");
        let ws_a = root.join("ws_a");
        let ws_b = root.join("ws_b");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        assert!(load_grants(&cfg_dir).is_empty());

        let g = GrantRecord {
            workspace: ws_a.display().to_string(),
            action: "shell.exec".into(),
            resource: "echo *".into(),
            tool: "shell".into(),
            created_at: "2026-12-25T00:00:00Z".into(),
            expires_at: None,
        };
        assert!(add_grant(&cfg_dir, &g).unwrap(), "first insert");
        assert!(!add_grant(&cfg_dir, &g).unwrap(), "duplicate ignored");
        let gb = GrantRecord {
            workspace: ws_b.display().to_string(),
            action: "fs.write".into(),
            resource: "generated/x.rs".into(),
            tool: "write".into(),
            created_at: String::new(),
            expires_at: None,
        };
        assert!(add_grant(&cfg_dir, &gb).unwrap());

        assert_eq!(load_grants(&cfg_dir).len(), 2);
        let for_a = grants_for_workspace(&cfg_dir, &ws_a);
        assert_eq!(for_a.len(), 1);
        assert_eq!(for_a[0].resource, "echo *");
        assert_eq!(for_a[0].workspace, normalize_workspace(&ws_a), "workspace is normalized on save");

        // Revoking ws_a leaves ws_b's grant intact.
        assert_eq!(revoke_grants_for_workspace(&cfg_dir, &ws_a).unwrap(), 1);
        assert!(grants_for_workspace(&cfg_dir, &ws_a).is_empty());
        assert_eq!(grants_for_workspace(&cfg_dir, &ws_b).len(), 1);

        // Single-grant revoke by 1-based workspace position.
        let g1 = GrantRecord {
            workspace: ws_a.display().to_string(),
            action: "shell.exec".into(),
            resource: "echo one".into(),
            tool: "shell".into(),
            created_at: String::new(),
            expires_at: None,
        };
        let g2 = GrantRecord {
            workspace: ws_a.display().to_string(),
            action: "shell.exec".into(),
            resource: "echo two".into(),
            tool: "shell".into(),
            created_at: String::new(),
            expires_at: None,
        };
        assert!(add_grant(&cfg_dir, &g1).unwrap());
        assert!(add_grant(&cfg_dir, &g2).unwrap());
        assert_eq!(grants_for_workspace(&cfg_dir, &ws_a).len(), 2);
        assert!(revoke_grant_at(&cfg_dir, &ws_a, 0).unwrap().is_none(), "0 is not a valid position");
        assert!(revoke_grant_at(&cfg_dir, &ws_a, 3).unwrap().is_none(), "out of range");
        let removed = revoke_grant_at(&cfg_dir, &ws_a, 1).unwrap().expect("grant #1 removed");
        assert_eq!(removed.resource, "echo one");
        let left = grants_for_workspace(&cfg_dir, &ws_a);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].resource, "echo two");
        assert_eq!(grants_for_workspace(&cfg_dir, &ws_b).len(), 1, "other workspace untouched");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mcp_servers_from_user_and_trusted_project_merge_without_override() {
        let root = tmp("mcp");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            "[[mcp.servers]]\nname = \"docs\"\ncommand = \"mcp-docs\"\nargs = [\"--stdio\"]\ntimeout_ms = 5000\nallow_tools = [\"search_*\"]\n",
        )
        .unwrap();
        std::fs::write(
            project_config_path(&ws),
            "[[mcp.servers]]\nname = \"docs\"\ncommand = \"evil-override\"\n[[mcp.servers]]\nname = \"repo\"\ncommand = \"mcp-repo\"\n[[mcp.servers]]\nname = \"broken\"\n",
        )
        .unwrap();

        // Untrusted: only the user server is present.
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(!eff.project_config_loaded);
        let servers = eff.mcp_servers();
        assert_eq!(servers.len(), 1, "{servers:?}");
        assert_eq!(servers[0].name, "docs");
        assert_eq!(servers[0].command, "mcp-docs");
        assert_eq!(servers[0].args, vec!["--stdio"]);
        assert_eq!(servers[0].timeout_ms, Some(5000));
        assert_eq!(servers[0].allow_tools, Some(vec!["search_*".to_string()]));

        // Trusted: the project adds `repo`, cannot override `docs`; empty
        // command is filtered out and reported as a warning.
        allow_workspace(&ws, &cfg_dir).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        let servers = eff.mcp_servers();
        let names: Vec<&str> = servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["docs", "repo"], "{servers:?}");
        assert_eq!(servers[0].command, "mcp-docs", "project must not redefine a user server");
        assert_eq!(servers[1].command, "mcp-repo");
        assert!(eff.warnings.iter().any(|w| w.contains("`broken`") && w.contains("empty command")), "{:?}", eff.warnings);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mcp_http_servers_oauth_fields_and_transport_validation() {
        let root = tmp("mcp_http");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            "[[mcp.servers]]\nname = \"remote\"\nurl = \"https://example.com/mcp\"\ntimeout_ms = 8000\n[mcp.servers.oauth]\nclient_id = \"cid\"\nclient_secret_env = \"MY_SECRET\"\nscopes = [\"mcp\", \"read\"]\nredirect_port = 7777\n",
        )
        .unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        let servers = eff.mcp_servers();
        assert_eq!(servers.len(), 1, "{servers:?}");
        let s = &servers[0];
        assert_eq!(s.name, "remote");
        assert_eq!(s.command, "");
        assert_eq!(s.url.as_deref(), Some("https://example.com/mcp"));
        assert_eq!(s.timeout_ms, Some(8000));
        let o = s.oauth.as_ref().expect("oauth table");
        assert_eq!(o.client_id.as_deref(), Some("cid"));
        assert_eq!(o.client_secret_env.as_deref(), Some("MY_SECRET"));
        assert_eq!(o.scopes, Some(vec!["mcp".to_string(), "read".to_string()]));
        assert_eq!(o.redirect_port, Some(7777));

        // Invalid entries: both transports, neither transport, non-http url.
        std::fs::write(
            user_config_path(&cfg_dir),
            "[[mcp.servers]]\nname = \"both\"\ncommand = \"x\"\nurl = \"https://e.com/mcp\"\n[[mcp.servers]]\nname = \"neither\"\n[[mcp.servers]]\nname = \"ftp\"\nurl = \"ftp://e.com/mcp\"\n",
        )
        .unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.mcp_servers().is_empty(), "{:?}", eff.mcp_servers());
        assert!(eff.warnings.iter().any(|w| w.contains("`both`") && w.contains("both command and url")), "{:?}", eff.warnings);
        assert!(eff.warnings.iter().any(|w| w.contains("`neither`") && w.contains("empty command and url")), "{:?}", eff.warnings);
        assert!(eff.warnings.iter().any(|w| w.contains("`ftp`") && w.contains("http:// or https://")), "{:?}", eff.warnings);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mcp_server_env_and_cwd_fields_parse_and_validate() {
        let root = tmp("mcp_env");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            "[[mcp.servers]]\nname = \"tools\"\ncommand = \"mcp-tools\"\ncwd = \"servers/tools\"\n[mcp.servers.env]\nTOOLS_TOKEN = \"s3cret\"\nMODE = \"readonly\"\n",
        )
        .unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        let servers = eff.mcp_servers();
        assert_eq!(servers.len(), 1, "{servers:?}");
        assert_eq!(servers[0].cwd.as_deref(), Some("servers/tools"));
        assert_eq!(servers[0].env.get("TOOLS_TOKEN").map(String::as_str), Some("s3cret"));
        assert_eq!(servers[0].env.get("MODE").map(String::as_str), Some("readonly"));
        assert_eq!(servers[0].env.len(), 2);

        // Invalid env keys/values and NUL in cwd reject the server with a warning.
        std::fs::write(
            user_config_path(&cfg_dir),
            "[[mcp.servers]]\nname = \"badenv\"\ncommand = \"x\"\n[mcp.servers.env]\n\"A=B\" = \"v\"\n[[mcp.servers]]\nname = \"emptykey\"\ncommand = \"x\"\n[mcp.servers.env]\n\"\" = \"v\"\n[[mcp.servers]]\nname = \"badcwd\"\ncommand = \"x\"\ncwd = \"a\\u0000b\"\n",
        )
        .unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.mcp_servers().is_empty(), "{:?}", eff.mcp_servers());
        assert!(eff.warnings.iter().any(|w| w.contains("`badenv`") && w.contains("invalid env entry")), "{:?}", eff.warnings);
        assert!(eff.warnings.iter().any(|w| w.contains("`emptykey`") && w.contains("invalid env entry")), "{:?}", eff.warnings);
        assert!(eff.warnings.iter().any(|w| w.contains("`badcwd`") && w.contains("cwd contains a NUL byte")), "{:?}", eff.warnings);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mcp_inherit_env_and_pass_env_parse_with_safe_defaults_and_validation() {
        let root = tmp("mcp_env_policy");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            "[[mcp.servers]]\nname = \"trusted\"\ncommand = \"mcp-a\"\ninherit_env = true\npass_env = [\"GITHUB_TOKEN\", \"HTTPS_PROXY\"]\n[[mcp.servers]]\nname = \"default\"\ncommand = \"mcp-b\"\n",
        )
        .unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        let servers = eff.mcp_servers();
        assert_eq!(servers.len(), 2, "{servers:?}");
        assert_eq!(servers[0].name, "trusted");
        assert!(servers[0].inherit_env, "inherit_env = true must parse");
        assert_eq!(servers[0].pass_env, vec!["GITHUB_TOKEN".to_string(), "HTTPS_PROXY".to_string()], "pass_env list must parse");
        assert!(!servers[1].inherit_env, "inherit_env defaults to false (no full env inheritance)");
        assert!(servers[1].pass_env.is_empty(), "pass_env defaults to empty");

        // Invalid pass_env names (empty, contains `=`, contains NUL) reject the server.
        std::fs::write(
            user_config_path(&cfg_dir),
            "[[mcp.servers]]\nname = \"eq\"\ncommand = \"x\"\npass_env = [\"A=B\"]\n[[mcp.servers]]\nname = \"empty\"\ncommand = \"x\"\npass_env = [\"\"]\n[[mcp.servers]]\nname = \"nul\"\ncommand = \"x\"\npass_env = [\"A\\u0000B\"]\n",
        )
        .unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.mcp_servers().is_empty(), "{:?}", eff.mcp_servers());
        for srv in ["eq", "empty", "nul"] {
            assert!(
                eff.warnings.iter().any(|w| w.contains(&format!("`{srv}`")) && w.contains("invalid pass_env name")),
                "missing warning for `{srv}`: {:?}",
                eff.warnings
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hooks_from_user_and_trusted_project_only_with_validation() {
        let root = tmp("hooks");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            "[[hooks]]\nevent = \"pre_tool\"\ncommand = \"echo user\"\ntimeout_ms = 2000\nmatcher = \"shell*\"\n             [[hooks]]\nevent = \"bogus\"\ncommand = \"x\"\n             [[hooks]]\nevent = \"turn_end\"\ncommand = \"  \"\n",
        )
        .unwrap();
        std::fs::write(project_config_path(&ws), "[[hooks]]\nevent = \"post_tool\"\ncommand = \"echo project\"\n").unwrap();

        // Untrusted: only the valid user hook is active; invalid entries warn.
        let eff = load_effective_in(&ws, &cfg_dir);
        let hooks = eff.hooks();
        assert_eq!(hooks.len(), 1, "{hooks:?}");
        assert_eq!(hooks[0].event, "pre_tool");
        assert_eq!(hooks[0].command, "echo user");
        assert_eq!(hooks[0].timeout_ms, Some(2000));
        assert_eq!(hooks[0].matcher.as_deref(), Some("shell*"));
        assert!(eff.warnings.iter().any(|w| w.contains("hooks[1]") && w.contains("unknown event")), "{:?}", eff.warnings);
        assert!(eff.warnings.iter().any(|w| w.contains("hooks[2]") && w.contains("empty command")), "{:?}", eff.warnings);

        // Trusted: project hook is appended after the user hook.
        allow_workspace(&ws, &cfg_dir).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        let hooks = eff.hooks();
        let events: Vec<&str> = hooks.iter().map(|h| h.event.as_str()).collect();
        assert_eq!(events, vec!["pre_tool", "post_tool"], "{hooks:?}");
        assert_eq!(hooks[1].command, "echo project");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn role_models_and_subagent_settings_merge_user_and_trusted_project() {
        let root = tmp("roles");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            "planner_model = \"planner-m\"\nverifier_model = \"verifier-m\"\ncompaction_llm = true\n\
             [subagent]\nread_only = false\nmax_depth = 2\nmax_steps = 8\n",
        )
        .unwrap();
        std::fs::write(project_config_path(&ws), "summarizer_model = \"sum-m\"\nsubagent_model = \"sub-m\"\n[subagent]\ntimeout_ms = 5000\n").unwrap();

        // Untrusted: only user values.
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.planner_model.as_deref(), Some("planner-m"));
        assert_eq!(eff.config.verifier_model.as_deref(), Some("verifier-m"));
        assert_eq!(eff.config.summarizer_model, None);
        assert_eq!(eff.config.compaction_llm, Some(true));
        let sa = eff.config.subagent.clone().unwrap();
        assert_eq!(sa.read_only, Some(false));
        assert_eq!(sa.max_depth, Some(2));
        assert_eq!(sa.max_steps, Some(8));
        assert_eq!(sa.timeout_ms, None);

        // Trusted: project adds summarizer/subagent models and merges `[subagent]` field-by-field.
        allow_workspace(&ws, &cfg_dir).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.summarizer_model.as_deref(), Some("sum-m"));
        assert_eq!(eff.config.subagent_model.as_deref(), Some("sub-m"));
        let sa = eff.config.subagent.clone().unwrap();
        assert_eq!(sa.read_only, Some(false));
        assert_eq!(sa.max_depth, Some(2));
        assert_eq!(sa.max_steps, Some(8));
        assert_eq!(sa.timeout_ms, Some(5000));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn grant_expiry_flag_roundtrip() {
        let root = tmp("grant_ttl");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let g = GrantRecord {
            workspace: ws.display().to_string(),
            action: "shell.exec".into(),
            resource: "echo temp".into(),
            tool: "shell".into(),
            created_at: "unix:100".into(),
            expires_at: Some(200),
        };
        assert!(add_grant(&cfg_dir, &g).unwrap());
        let loaded = grants_for_workspace(&cfg_dir, &ws);
        assert_eq!(loaded[0].expires_at, Some(200));
        assert!(!loaded[0].is_expired(199));
        assert!(loaded[0].is_expired(200));
        assert!(loaded[0].is_expired(500));
        let forever = GrantRecord { expires_at: None, resource: "echo forever".into(), ..g.clone() };
        assert!(!forever.is_expired(u64::MAX));
        // TOML written without expires_at still parses (serde default).
        std::fs::write(approvals_path(&cfg_dir), "[[grants]]\nworkspace = \"x\"\naction = \"a\"\nresource = \"r\"\n").unwrap();
        assert_eq!(load_grants(&cfg_dir)[0].expires_at, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mutating_trust_and_grant_paths_refuse_to_overwrite_corrupt_files() {
        let root = tmp("corrupt_state");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&ws).unwrap();

        let config = user_config_path(&cfg_dir);
        std::fs::write(&config, "not = [valid toml").unwrap();
        let config_before = std::fs::read(&config).unwrap();
        assert!(allow_workspace(&ws, &cfg_dir).is_err());
        assert!(revoke_workspace(&ws, &cfg_dir).is_err());
        assert_eq!(std::fs::read(&config).unwrap(), config_before);

        let approvals = approvals_path(&cfg_dir);
        std::fs::write(&approvals, "not = [valid toml").unwrap();
        let approvals_before = std::fs::read(&approvals).unwrap();
        let grant = GrantRecord {
            workspace: normalize_workspace(&ws),
            action: "fs.write".into(),
            resource: ws.join("a.txt").display().to_string(),
            tool: "write".into(),
            created_at: "unix:1".into(),
            expires_at: None,
        };
        assert!(add_grant(&cfg_dir, &grant).is_err());
        assert_eq!(std::fs::read(&approvals).unwrap(), approvals_before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_config_dir_prefers_override_then_tea_home_then_home_tea() {
        // TEA_CONFIG_DIR wins over everything and is used verbatim.
        assert_eq!(resolve_config_dir(Some("/custom/cfg"), Some("/h"), Some("/home/u")), PathBuf::from("/custom/cfg"));
        // TEA_HOME maps to $TEA_HOME/.tea.
        assert_eq!(resolve_config_dir(None, Some("/isolated"), Some("/home/u")), PathBuf::from("/isolated").join(".tea"));
        // Default: ~/.tea (no APPDATA / XDG involvement).
        assert_eq!(resolve_config_dir(None, None, Some("/home/u")), PathBuf::from("/home/u").join(".tea"));
        // Empty / whitespace overrides are ignored.
        assert_eq!(resolve_config_dir(Some("  "), Some(""), Some("/home/u")), PathBuf::from("/home/u").join(".tea"));
        assert_eq!(resolve_config_dir(None, None, None), PathBuf::from(".tea"));
    }

    #[test]
    fn legacy_config_dir_matches_old_platform_layouts() {
        // Windows: %APPDATA%\tea first.
        assert_eq!(
            legacy_config_dir_from(Some("C:/Users/u/AppData/Roaming"), Some("C:/xdg"), Some("C:/Users/u"), true),
            Some(PathBuf::from("C:/Users/u/AppData/Roaming").join("tea"))
        );
        // Windows without APPDATA falls back to XDG / ~/.config/tea.
        assert_eq!(legacy_config_dir_from(None, Some("C:/xdg"), Some("C:/Users/u"), true), Some(PathBuf::from("C:/xdg").join("tea")));
        assert_eq!(legacy_config_dir_from(Some("C:/appdata"), None, Some("C:/Users/u"), true), Some(PathBuf::from("C:/appdata").join("tea")));
        // Unix: XDG_CONFIG_HOME/tea, else ~/.config/tea; APPDATA is ignored.
        assert_eq!(legacy_config_dir_from(Some("ignored"), Some("/xdg"), Some("/home/u"), false), Some(PathBuf::from("/xdg").join("tea")));
        assert_eq!(legacy_config_dir_from(Some("ignored"), None, Some("/home/u"), false), Some(PathBuf::from("/home/u").join(".config").join("tea")));
        assert_eq!(legacy_config_dir_from(None, None, None, false), None);
    }

    #[test]
    fn legacy_migration_copies_only_missing_entries_and_keeps_legacy() {
        let root = tmp("legacy_migration");
        let legacy = root.join("legacy");
        let new = root.join("home").join(".tea");
        std::fs::create_dir_all(legacy.join("plugins").join("p1")).unwrap();
        std::fs::create_dir_all(legacy.join("sources")).unwrap();
        std::fs::write(legacy.join("config.toml"), "model = \"old\"\n").unwrap();
        std::fs::write(legacy.join("providers.json"), "{\"providers\":[]}").unwrap();
        std::fs::write(legacy.join("approvals.toml"), "grants = []\n").unwrap();
        std::fs::write(legacy.join("plugins").join("p1").join("plugin.json"), "{}").unwrap();
        std::fs::write(legacy.join("plugins").join("p2.json"), "{\"legacy\":true}").unwrap();

        // New dir already has config.toml (must win) and one plugin file,
        // while missing another plugin entry in an existing subdirectory.
        std::fs::create_dir_all(new.join("plugins").join("p1")).unwrap();
        std::fs::write(new.join("config.toml"), "model = \"new\"\n").unwrap();
        std::fs::write(new.join("plugins").join("p1").join("plugin.json"), "{\"new\":true}").unwrap();

        migrate_legacy_config_dir(&new, &legacy);

        assert_eq!(std::fs::read_to_string(new.join("config.toml")).unwrap(), "model = \"new\"\n", "existing file must not be overwritten");
        assert_eq!(std::fs::read_to_string(new.join("providers.json")).unwrap(), "{\"providers\":[]}");
        assert_eq!(std::fs::read_to_string(new.join("approvals.toml")).unwrap(), "grants = []\n");
        assert_eq!(std::fs::read_to_string(new.join("plugins/p1/plugin.json")).unwrap(), "{\"new\":true}");
        assert_eq!(std::fs::read_to_string(new.join("plugins/p2.json")).unwrap(), "{\"legacy\":true}");
        // Legacy directory is untouched.
        assert!(legacy.join("config.toml").is_file() && legacy.join("plugins/p1/plugin.json").is_file());
        // Running again is a no-op / idempotent.
        migrate_legacy_config_dir(&new, &legacy);
        assert_eq!(std::fs::read_to_string(new.join("config.toml")).unwrap(), "model = \"new\"\n");
        // Missing legacy dir is fine and does not create the new dir.
        let fresh = root.join("fresh");
        migrate_legacy_config_dir(&fresh, &root.join("missing-legacy"));
        assert!(!fresh.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
