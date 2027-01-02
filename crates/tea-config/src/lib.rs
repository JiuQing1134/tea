//! Layered configuration + workspace trust (Phase 1 / §16.5).
//!
//! Precedence: built-in defaults < user config (`~/.tea/tea_config.toml`,
//! legacy `config.toml` fallback) < trusted project config
//! (`.tea/tea_config.toml`, legacy `.tea/config.toml` fallback) < env vars
//! (`TEA_*`, handled by CLI) < CLI flags.
//!
//! MCP servers live in their own files: user `~/.tea/mcp_config.toml` and
//! trusted project `.tea/mcp_config.toml` (top-level `[[servers]]`). The legacy
//! `[mcp]` section in the general config is still read and migrated into
//! `mcp_config.toml` on load. Untrusted workspaces never contribute project
//! config. Secrets are NOT accepted in the general config files (env/keyring
//! only); unknown keys make that config file invalid and are reported as
//! warnings instead of being silently used.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub mod cua;
mod lock;
pub mod mcp_config;
pub mod secret;

pub use lock::ConfigLock;

pub use mcp_config::{
    configured_servers, delete_mcp_server, get_mcp_server, load_project_mcp_config, load_user_mcp_config, save_user_mcp_config, set_mcp_server_enabled,
    upsert_mcp_server, validate_server as validate_mcp_server, McpServerInfo, McpServerSource,
};

/// File names of the user general config and its legacy predecessor.
pub const USER_CONFIG_FILE: &str = "tea_config.toml";
pub const LEGACY_USER_CONFIG_FILE: &str = "config.toml";
/// Dedicated MCP server configuration file (`<config dir>/mcp_config.toml`).
pub const MCP_CONFIG_FILE: &str = "mcp_config.toml";
/// Persisted approval grants file and its legacy predecessor.
pub const APPROVALS_FILE: &str = "approvals_config.toml";
pub const LEGACY_APPROVALS_FILE: &str = "approvals.toml";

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
    // The counter keeps threads apart; the clock keeps apart what a crashed
    // process with a recycled id left behind.
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = parent.join(format!(".{stem}.{}.{nanos}.{}.tmp", std::process::id(), WRITES.fetch_add(1, Ordering::Relaxed)));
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

/// OAuth 2.1 settings for a Streamable-HTTP MCP server (`[servers.oauth]` in
/// `mcp_config.toml`, legacy `[mcp.servers.oauth]`).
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

fn default_true() -> bool {
    true
}

fn default_enabled() -> bool {
    default_true()
}

/// One MCP server (`[[servers]]` in `mcp_config.toml`; legacy `[[mcp.servers]]`
/// in the general config). User config servers are always available unless
/// `enabled = false`; project-config servers load only for trusted workspaces
/// and can never redefine a user-configured server with the same name.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct McpServerEntry {
    pub name: String,
    /// Whether the server is active (default `true`; configs without the field
    /// keep working). Disabled servers stay in the config and are listed by
    /// management UIs but are never connected/attached.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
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
    /// Extra HTTP headers sent with every Streamable HTTP request (ignored for
    /// stdio servers). Stored under `[servers.headers]` in `mcp_config.toml`.
    /// Values may hold bearer tokens/secrets: diagnostics and `Debug` output
    /// print header names only (or `<redacted>`), never values.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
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

impl Default for McpServerEntry {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            command: String::new(),
            args: Vec::new(),
            url: None,
            headers: BTreeMap::new(),
            oauth: None,
            timeout_ms: None,
            allow_tools: None,
            env: BTreeMap::new(),
            inherit_env: false,
            pass_env: Vec::new(),
            cwd: None,
        }
    }
}

/// Debug helper that prints header names with `<redacted>` values so secrets
/// in `McpServerEntry.headers` never leak through `{:?}` formatting.
struct RedactedHeaders<'a>(&'a BTreeMap<String, String>);

impl std::fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.0.keys().map(|k| (k, "<redacted>"))).finish()
    }
}

impl std::fmt::Debug for McpServerEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerEntry")
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("url", &self.url)
            .field("headers", &RedactedHeaders(&self.headers))
            .field("oauth", &self.oauth)
            .field("timeout_ms", &self.timeout_ms)
            .field("allow_tools", &self.allow_tools)
            .field("env", &self.env)
            .field("inherit_env", &self.inherit_env)
            .field("pass_env", &self.pass_env)
            .field("cwd", &self.cwd)
            .finish()
    }
}

/// Top-level `mcp_config.toml` document (`[[servers]]`).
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

/// Compaction tuning (`[compaction]`). Merged field-by-field from user config
/// then trusted project config; an unset option keeps the kernel default
/// (threshold ratio 0.9, headroom 32 768 tokens, summary 2048 tokens). The CLI
/// clamps values before applying them to `RunConfig`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CompactionSettings {
    /// Proactive-compaction threshold as a fraction of the context window
    /// (`RunConfig::compaction_threshold_ratio`; clamped to 0.5..=0.95).
    #[serde(default)]
    pub threshold_ratio: Option<f64>,
    /// Tokens kept free above the compaction threshold
    /// (`RunConfig::compaction_headroom_tokens`; clamped to 1024..=1 000 000).
    #[serde(default)]
    pub headroom_tokens: Option<u64>,
    /// Maximum output tokens requested from the summarizer LLM during
    /// compaction (`RunConfig::compaction_summary_max_tokens`; clamped to
    /// 256..=16 384).
    #[serde(default)]
    pub summary_max_tokens: Option<u64>,
}

/// PTC (Programmatic Tool Calling) mode (`[ptc]`). All fields are optional; an
/// unset option keeps the kernel default (mode off, 120 s timeout, 200
/// sub-calls per program, 8 overlapping read-only sub-calls, 24 000 output
/// characters). The CLI clamps values before applying them to `RunConfig`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PtcSettings {
    /// Enable PTC mode: the model sees only `run_code` plus a generated
    /// TypeScript SDK (`RunConfig::ptc`).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Per-program wall-clock timeout in milliseconds (`RunConfig::ptc_limits.timeout_ms`;
    /// clamped 1 000..=600 000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Maximum tool calls per program (clamped 1..=10 000).
    #[serde(default)]
    pub max_subcalls: Option<u32>,
    /// Maximum read-only sub-calls that may overlap (clamped 1..=64).
    #[serde(default)]
    pub max_parallel: Option<u32>,
    /// Maximum captured program output returned to the model, in characters
    /// (clamped 256..=1 000 000).
    #[serde(default)]
    pub max_output_chars: Option<u32>,
}

/// Workspace layout & naming convention (`[layout]`). The built-in default is
/// `enforce` (see `tea-layout`); project-level rules live in
/// `<workspace>/.tea/layout.toml` and are read only for trusted workspaces.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LayoutSettings {
    /// Default enforcement mode: `off | warn | enforce | fix` (unset → `enforce`).
    #[serde(default)]
    pub mode: Option<String>,
    /// Remove the workspace scratch directory (`.tea/scratch`) after a
    /// one-shot CLI run finishes (best effort; default false).
    #[serde(default)]
    pub auto_clean_scratch: Option<bool>,
}

/// Team board integration (`[team]`). Both switches default to `true`, which
/// preserves the historical behavior when no `[team]` section is present.
///
/// Merge note: because both fields have serde defaults, a project config that
/// omits `[team]` (or omits one key) deserializes to the same values as an
/// explicit `true`. `load_effective_in` therefore inspects the raw project
/// TOML for keys actually present in `[team]` and only overlays those keys
/// onto the user layer (see [`TeamKeyPresence`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TeamSettings {
    /// Publish this session on the shared Team board and receive inbox
    /// messages (`RunConfig::team_enabled`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Automatically nudge active teammates when they go idle. Parsed and
    /// merged now for forward compatibility; the current CLI `RunConfig` has
    /// no field for it yet.
    #[serde(default = "default_true")]
    pub auto_nudge: bool,
}

impl Default for TeamSettings {
    fn default() -> Self {
        Self { enabled: true, auto_nudge: true }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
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
    /// Legacy MCP servers (`[mcp]` / `[[mcp.servers]]`). Still parsed for
    /// backwards compatibility in user and project configs; user entries are
    /// migrated to `mcp_config.toml` on load and new code reads/writes MCP
    /// through that dedicated file.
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
    /// Compaction tuning (`[compaction]`).
    #[serde(default)]
    pub compaction: CompactionSettings,
    /// Team board integration (`[team]`).
    #[serde(default)]
    pub team: TeamSettings,
    /// PTC (Programmatic Tool Calling) mode settings (`[ptc]`).
    #[serde(default)]
    pub ptc: PtcSettings,
    /// Workspace layout & naming convention settings (`[layout]`).
    #[serde(default)]
    pub layout: LayoutSettings,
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
    /// Whether provider API keys and MCP OAuth tokens are protected at rest
    /// (Windows DPAPI, `dpapi:v1:` format; Unix file mode 0600). Defaults to
    /// `true`. Read from the user config only (a project config can never
    /// disable encryption); the `TEA_SECRETS` environment variable overrides
    /// both. See [`secrets_encryption_enabled`].
    #[serde(default)]
    pub encrypt_secrets: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct EffectiveConfig {
    pub config: FileConfig,
    pub trusted: bool,
    /// True when the project general config (`.tea/tea_config.toml` or legacy
    /// `.tea/config.toml`) was parsed and merged (trusted workspace only).
    pub project_config_loaded: bool,
    /// True when the dedicated project MCP file (`.tea/mcp_config.toml`) was
    /// parsed and merged (trusted workspace only).
    pub project_mcp_config_loaded: bool,
    /// User general config file that was read (`tea_config.toml`, or legacy
    /// `config.toml` if the migration copy could not be written).
    pub user_config_path: PathBuf,
    /// Project general config file that was read (`.tea/tea_config.toml`, or
    /// legacy `.tea/config.toml`; canonical new path when none exists).
    pub project_config_path: PathBuf,
    /// Canonical user MCP config path (`<config dir>/mcp_config.toml`).
    pub user_mcp_config_path: PathBuf,
    /// Canonical project MCP config path (`<workspace>/.tea/mcp_config.toml`).
    pub project_mcp_config_path: PathBuf,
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

    /// Valid, enabled MCP server entries: non-empty name and exactly one
    /// transport (`command` for stdio or `http(s)://` `url` for Streamable
    /// HTTP), merged from user config then trusted project config without
    /// overriding user names. Disabled servers (`enabled = false`) are
    /// excluded — this is the set that is connected/attached.
    pub fn mcp_servers(&self) -> Vec<McpServerEntry> {
        self.config.mcp.as_ref().map(|m| m.servers.iter().filter(|s| s.enabled && mcp_entry_valid(s)).cloned().collect()).unwrap_or_default()
    }

    /// Valid MCP server entries regardless of `enabled` (management views and
    /// diagnostics). Disabled entries are included; invalid entries are not.
    pub fn all_mcp_servers(&self) -> Vec<McpServerEntry> {
        self.config.mcp.as_ref().map(|m| m.servers.iter().filter(|s| mcp_entry_valid(s)).cloned().collect()).unwrap_or_default()
    }

    pub fn verify_commands(&self) -> Vec<String> {
        self.config.verify.as_ref().map(|v| v.commands.clone()).unwrap_or_default()
    }
}

/// Which `[team]` keys a config file explicitly sets.
///
/// `TeamSettings` defaults both booleans to `true`, so after deserializing
/// into `FileConfig` an omitted key is indistinguishable from an explicit
/// `true`. The overlay probes the raw TOML of the project config to honor
/// "project layer wins when the key is present" in both directions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TeamKeyPresence {
    pub enabled: bool,
    pub auto_nudge: bool,
}

/// Inspect the raw TOML of a config file for keys explicitly present under
/// `[team]`. Unreadable/unparsable files report no keys.
fn team_key_presence(path: &Path) -> TeamKeyPresence {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        team: Option<TeamProbe>,
    }
    #[derive(Deserialize)]
    struct TeamProbe {
        #[serde(default)]
        enabled: Option<toml::Value>,
        #[serde(default)]
        auto_nudge: Option<toml::Value>,
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return TeamKeyPresence::default();
    };
    let Ok(probe) = toml::from_str::<Probe>(&text) else {
        return TeamKeyPresence::default();
    };
    match probe.team {
        Some(t) => TeamKeyPresence { enabled: t.enabled.is_some(), auto_nudge: t.auto_nudge.is_some() },
        None => TeamKeyPresence::default(),
    }
}

/// Overlay `top` (higher precedence) onto `base`; `top`'s trusted list is ignored.
///
/// Compaction options merge field-by-field (`Some` overrides, `None` keeps
/// the lower layer). Team booleans override only for keys listed in
/// `top_team_presence`; a `[team]` section that is absent (or a key omitted)
/// leaves the user layer untouched.
fn overlay(base: &mut FileConfig, top: &FileConfig, top_team_presence: TeamKeyPresence) {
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
    if top.compaction.threshold_ratio.is_some() {
        base.compaction.threshold_ratio = top.compaction.threshold_ratio;
    }
    if top.compaction.headroom_tokens.is_some() {
        base.compaction.headroom_tokens = top.compaction.headroom_tokens;
    }
    if top.compaction.summary_max_tokens.is_some() {
        base.compaction.summary_max_tokens = top.compaction.summary_max_tokens;
    }
    if top.ptc.enabled.is_some() {
        base.ptc.enabled = top.ptc.enabled;
    }
    if top.ptc.timeout_ms.is_some() {
        base.ptc.timeout_ms = top.ptc.timeout_ms;
    }
    if top.ptc.max_subcalls.is_some() {
        base.ptc.max_subcalls = top.ptc.max_subcalls;
    }
    if top.ptc.max_parallel.is_some() {
        base.ptc.max_parallel = top.ptc.max_parallel;
    }
    if top.ptc.max_output_chars.is_some() {
        base.ptc.max_output_chars = top.ptc.max_output_chars;
    }
    if top.layout.mode.is_some() {
        base.layout.mode = top.layout.mode.clone();
    }
    if top.layout.auto_clean_scratch.is_some() {
        base.layout.auto_clean_scratch = top.layout.auto_clean_scratch;
    }
    if top_team_presence.enabled {
        base.team.enabled = top.team.enabled;
    }
    if top_team_presence.auto_nudge {
        base.team.auto_nudge = top.team.auto_nudge;
    }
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
    mcp_config::validate_server(s).is_ok()
}

/// An environment variable *name* is valid when it is non-empty and contains
/// neither `=` (the OS convention `KEY=VALUE` cannot represent it
/// unambiguously) nor a NUL byte.
pub(crate) fn mcp_env_key_valid(key: &str) -> bool {
    !key.is_empty() && !key.contains('=') && !key.contains('\0')
}

/// An extra MCP environment variable is valid when the key is valid and the
/// value contains no NUL byte.
pub(crate) fn mcp_env_entry_valid(key: &str, value: &str) -> bool {
    mcp_env_key_valid(key) && !value.contains('\0')
}

/// An HTTP header name is valid when it is a non-empty RFC 9110 token
/// (`tchar` only; no whitespace, colon, separators, or non-ASCII bytes).
pub(crate) fn mcp_header_name_valid(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~')
        })
}

/// An HTTP header entry is valid when its name is a valid header token and its
/// value contains no CR, LF, or NUL byte (header-injection safe). Values are
/// never echoed by callers' error messages.
pub(crate) fn mcp_header_entry_valid(name: &str, value: &str) -> bool {
    mcp_header_name_valid(name) && !value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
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

/// User general harness config: `<config dir>/tea_config.toml` (legacy
/// `<config dir>/config.toml` is read and copied on first load).
pub fn user_config_path(config_dir: &Path) -> PathBuf {
    config_dir.join(USER_CONFIG_FILE)
}

/// Legacy user general config name (`<config dir>/config.toml`).
pub fn legacy_user_config_path(config_dir: &Path) -> PathBuf {
    config_dir.join(LEGACY_USER_CONFIG_FILE)
}

/// Canonical user MCP config: `<config dir>/mcp_config.toml`.
pub fn user_mcp_config_path(config_dir: &Path) -> PathBuf {
    config_dir.join(MCP_CONFIG_FILE)
}

/// Project general harness config: `<workspace>/.tea/tea_config.toml` (legacy
/// `.tea/config.toml` is still read when the new file is absent).
pub fn project_config_path(workspace: &Path) -> PathBuf {
    workspace.join(".tea").join(USER_CONFIG_FILE)
}

/// Legacy project general config name (`<workspace>/.tea/config.toml`).
pub fn legacy_project_config_path(workspace: &Path) -> PathBuf {
    workspace.join(".tea").join(LEGACY_USER_CONFIG_FILE)
}

/// Canonical project MCP config: `<workspace>/.tea/mcp_config.toml` (legacy
/// `[mcp]` in the project general config is still read when absent).
pub fn project_mcp_config_path(workspace: &Path) -> PathBuf {
    workspace.join(".tea").join(MCP_CONFIG_FILE)
}

/// Best-effort one-time copy of `legacy_path` to `new_path` when the new file
/// is missing. The copy is atomic (owner-private on Unix), the legacy file is
/// left in place, and all I/O errors are swallowed so migration never breaks
/// startup. Returns `true` when the new file was written.
pub fn migrate_file_if_missing(new_path: &Path, legacy_path: &Path) -> bool {
    if new_path.exists() {
        return false;
    }
    let Ok(bytes) = std::fs::read(legacy_path) else {
        return false;
    };
    write_private_atomic(new_path, &bytes).is_ok()
}

/// Best-effort file-name migration inside `config_dir`: when `new_name` is
/// missing and `legacy_name` exists, copies the legacy bytes to the new file
/// (the legacy file is kept for safety). Returns `true` when the new file was
/// written. Callers still fall back to reading the legacy file if this returns
/// `false` (e.g. read-only directory).
pub fn migrate_config_file(config_dir: &Path, new_name: &str, legacy_name: &str) -> bool {
    migrate_file_if_missing(&config_dir.join(new_name), &config_dir.join(legacy_name))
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
pub(crate) fn read_config_strict(path: &Path) -> std::io::Result<Option<FileConfig>> {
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

/// Strictly read the user general config: `tea_config.toml` when present,
/// else legacy `config.toml` (new file wins when both exist; no migration copy
/// is performed here). `Ok(None)` when neither file exists.
pub(crate) fn read_user_general_strict(config_dir: &Path) -> std::io::Result<Option<FileConfig>> {
    let new = user_config_path(config_dir);
    let legacy = legacy_user_config_path(config_dir);
    let path = if new.is_file() {
        new
    } else if legacy.is_file() {
        legacy
    } else {
        return Ok(None);
    };
    read_config_strict(&path)
}

/// Existing general config path to read: the new `tea_config.toml` when
/// present, else the legacy `config.toml` (best-effort copied to the new name
/// after validating it; a corrupt legacy file is never copied and is reported
/// by the normal parse/warning path instead).
fn user_general_read_path(config_dir: &Path) -> Option<PathBuf> {
    let new = user_config_path(config_dir);
    if new.is_file() {
        return Some(new);
    }
    let legacy = legacy_user_config_path(config_dir);
    if !legacy.is_file() {
        return None;
    }
    match read_config_strict(&legacy) {
        Ok(Some(_)) => {
            let migrated = migrate_config_file(config_dir, USER_CONFIG_FILE, LEGACY_USER_CONFIG_FILE);
            Some(if migrated { new } else { legacy })
        }
        _ => Some(legacy),
    }
}

/// Resolve the user MCP config leniently into `general.mcp`:
/// - `mcp_config.toml` present: it wins (corrupt → warning, ignored);
/// - absent: the legacy `[mcp]` section of the general config is used and
///   copied to `mcp_config.toml` (best effort) so later writes target the new
///   file and the legacy section is no longer needed.
fn resolve_user_mcp_lenient(config_dir: &Path, general: &mut FileConfig, warnings: &mut Vec<String>) {
    let mcp_path = user_mcp_config_path(config_dir);
    let resolved = if mcp_path.is_file() {
        match mcp_config::read_mcp_config_strict(&mcp_path) {
            Ok(Some(m)) => Some(m),
            Ok(None) => None,
            Err(e) => {
                warnings.push(format!("ignored invalid config {}: {e}", mcp_path.display()));
                None
            }
        }
    } else if let Some(legacy) = general.mcp.take() {
        if let Ok(bytes) = toml::to_string_pretty(&legacy) {
            let _ = write_private_atomic(&mcp_path, bytes.as_bytes());
        }
        Some(legacy)
    } else {
        None
    };
    general.mcp = resolved;
}

/// Load the user general config and its MCP config. Returns
/// `(config, warnings, general_file_actually_read)`.
fn load_user_config_internal(config_dir: &Path) -> (FileConfig, Vec<String>, Option<PathBuf>) {
    let mut warnings = Vec::new();
    let mut read_path = None;
    let mut cfg = match user_general_read_path(config_dir) {
        Some(path) => {
            let parsed = parse_config_file(&path, &mut warnings).unwrap_or_default();
            read_path = Some(path);
            parsed
        }
        None => FileConfig::default(),
    };
    resolve_user_mcp_lenient(config_dir, &mut cfg, &mut warnings);
    (cfg, warnings, read_path)
}

/// Load the user config: `tea_config.toml` (legacy `config.toml` fallback +
/// best-effort migration) with user MCP servers resolved from
/// `mcp_config.toml` (legacy `[mcp]` fallback + migration).
pub fn load_user_config(config_dir: &Path) -> (FileConfig, Vec<String>) {
    let (cfg, warnings, _) = load_user_config_internal(config_dir);
    (cfg, warnings)
}

/// Environment variable overriding the `encrypt_secrets` config option.
pub const SECRETS_ENV: &str = "TEA_SECRETS";

/// Parse a `TEA_SECRETS` value: `Some(false)` disables protection,
/// `Some(true)` enables it, and `None` means the value is not recognized.
fn parse_secrets_env(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "plaintext" | "off" | "none" | "0" | "false" => Some(false),
        "encrypt" | "on" | "dpapi" | "1" | "true" => Some(true),
        _ => None,
    }
}

/// Whether API keys and MCP OAuth tokens should be protected at rest
/// (DPAPI on Windows; owner-private files on Unix).
///
/// Precedence:
/// 1. `TEA_SECRETS` environment variable (trimmed, ASCII case-insensitive):
///    `plaintext|off|none|0|false` disables protection;
///    `encrypt|on|dpapi|1|true` enables it; any other value (including empty)
///    falls back to the enabled default. The env var always wins over config.
/// 2. User config `<config dir>/tea_config.toml` top-level
///    `encrypt_secrets = false` opts out (default: `true`). Project config
///    values are never consulted.
pub fn secrets_encryption_enabled(config_dir: &Path) -> bool {
    if let Some(raw) = std::env::var_os(SECRETS_ENV) {
        return parse_secrets_env(&raw.to_string_lossy()).unwrap_or(true);
    }
    load_user_config(config_dir).0.encrypt_secrets.unwrap_or(true)
}

/// Read the user general config for a mutating command. Prefers
/// `tea_config.toml`, falls back to legacy `config.toml`; refuses to proceed
/// on a corrupt file (new or legacy) so it is never silently overwritten. A
/// legacy `[mcp]` section is moved to `mcp_config.toml` when possible so the
/// written `tea_config.toml` stays MCP-free.
fn read_user_config_for_write(config_dir: &Path) -> std::io::Result<FileConfig> {
    let new = user_config_path(config_dir);
    let legacy = legacy_user_config_path(config_dir);
    let read_path = if new.is_file() {
        new
    } else if legacy.is_file() {
        legacy
    } else {
        return Ok(FileConfig::default());
    };
    let mut cfg = read_config_strict(&read_path)?.unwrap_or_default();
    if let Some(mcp) = cfg.mcp.take() {
        let mcp_path = user_mcp_config_path(config_dir);
        let keep_in_general = if mcp_path.is_file() {
            // The dedicated file wins; only keep the legacy section when the
            // new file is unreadable (so no data is lost).
            mcp_config::read_mcp_config_strict(&mcp_path).is_err()
        } else {
            match toml::to_string_pretty(&mcp) {
                Ok(body) => write_private_atomic(&mcp_path, body.as_bytes()).is_err(),
                Err(_) => true,
            }
        };
        if keep_in_general {
            cfg.mcp = Some(mcp);
        }
    }
    Ok(cfg)
}

pub fn is_trusted(workspace: &Path, config_dir: &Path) -> bool {
    let (user, _) = load_user_config(config_dir);
    let target = normalize_workspace(workspace);
    user.trusted_workspaces.iter().any(|w| normalize_workspace(Path::new(w)) == target)
}

pub fn allow_workspace(workspace: &Path, config_dir: &Path) -> std::io::Result<()> {
    let _lock = lock::ConfigLock::acquire(config_dir)?;
    std::fs::create_dir_all(config_dir)?;
    let path = user_config_path(config_dir);
    let mut cfg = read_user_config_for_write(config_dir)?;
    let norm = normalize_workspace(workspace);
    if !cfg.trusted_workspaces.iter().any(|w| normalize_workspace(Path::new(w)) == norm) {
        cfg.trusted_workspaces.push(norm);
    }
    let bytes = toml::to_string_pretty(&cfg).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_private_atomic(&path, bytes.as_bytes())
}

pub fn revoke_workspace(workspace: &Path, config_dir: &Path) -> std::io::Result<bool> {
    let _lock = lock::ConfigLock::acquire(config_dir)?;
    let path = user_config_path(config_dir);
    let mut cfg = read_user_config_for_write(config_dir)?;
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
///
/// User general config: `tea_config.toml` (legacy `config.toml` fallback +
/// best-effort migration). User MCP: `mcp_config.toml` (legacy `[mcp]` in the
/// general config fallback + migration). Project general config:
/// `.tea/tea_config.toml` (legacy `.tea/config.toml` fallback, read-only).
/// Project MCP: `.tea/mcp_config.toml` (legacy `[mcp]` in the project general
/// config fallback, read-only). Project layers only apply to trusted
/// workspaces and never redefine a user-configured MCP server.
pub fn load_effective_in(workspace: &Path, config_dir: &Path) -> EffectiveConfig {
    let mut warnings = Vec::new();
    let canonical_user_path = user_config_path(config_dir);
    let canonical_project_path = project_config_path(workspace);
    let user_mcp_path = user_mcp_config_path(config_dir);
    let project_mcp_file = project_mcp_config_path(workspace);
    let (mut merged, user_warnings, user_read_path) = load_user_config_internal(config_dir);
    let user_path = if canonical_user_path.is_file() { canonical_user_path.clone() } else { user_read_path.unwrap_or(canonical_user_path) };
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
    // Trusted list and encrypt_secrets are user-only and never overlaid from
    // project config (a trusted repository must not be able to turn off
    // at-rest secret protection for the user).
    let trusted_list = merged.trusted_workspaces.clone();
    let user_encrypt_secrets = merged.encrypt_secrets;
    let norm = normalize_workspace(workspace);
    let trusted = trusted_list.iter().any(|w| normalize_workspace(Path::new(w)) == norm);

    // Project general config: prefer `.tea/tea_config.toml`, fall back to
    // legacy `.tea/config.toml`. Project files are never written by load.
    let proj_new = canonical_project_path.clone();
    let proj_legacy = legacy_project_config_path(workspace);
    let proj_found = if proj_new.is_file() {
        Some(proj_new.clone())
    } else if proj_legacy.is_file() {
        Some(proj_legacy)
    } else {
        None
    };
    let proj_path = proj_found.clone().unwrap_or(proj_new);
    let project_mcp_file_exists = project_mcp_file.is_file();
    let mut project_loaded = false;
    let mut project_mcp_loaded = false;
    if trusted {
        let mut proj_cfg: Option<FileConfig> = None;
        let mut proj_team_presence = TeamKeyPresence::default();
        if let Some(path) = &proj_found {
            if let Some(proj) = parse_config_file(path, &mut warnings) {
                if !proj.trusted_workspaces.is_empty() {
                    warnings.push(format!("ignored trusted_workspaces in project config {}", path.display()));
                }
                if proj.encrypt_secrets.is_some() {
                    warnings.push(format!("ignored encrypt_secrets in project config {} (user config / TEA_SECRETS only)", path.display()));
                }
                project_loaded = true;
                proj_team_presence = team_key_presence(path);
                proj_cfg = Some(proj);
            }
        }
        // `.tea/mcp_config.toml` wins over legacy `[mcp]` in the project
        // general config when present.
        let project_mcp: Option<McpConfig> = if project_mcp_file_exists {
            match mcp_config::read_mcp_config_strict(&project_mcp_file) {
                Ok(Some(m)) => {
                    project_mcp_loaded = true;
                    Some(m)
                }
                Ok(None) => None,
                Err(e) => {
                    warnings.push(format!("ignored invalid config {}: {e}", project_mcp_file.display()));
                    None
                }
            }
        } else {
            proj_cfg.as_ref().and_then(|c| c.mcp.clone())
        };
        match proj_cfg {
            Some(mut proj) => {
                proj.mcp = project_mcp;
                overlay(&mut merged, &proj, proj_team_presence);
            }
            None => {
                if let Some(mcp) = project_mcp {
                    let proj = FileConfig { mcp: Some(mcp), ..Default::default() };
                    overlay(&mut merged, &proj, TeamKeyPresence::default());
                }
            }
        }
    } else {
        if let Some(path) = &proj_found {
            warnings.push(format!("project config {} ignored: workspace is not trusted (run `te trust allow`)", path.display()));
        }
        if project_mcp_file_exists {
            warnings.push(format!("project config {} ignored: workspace is not trusted (run `te trust allow`)", project_mcp_file.display()));
        }
    }
    merged.trusted_workspaces = trusted_list;
    merged.encrypt_secrets = user_encrypt_secrets;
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
            } else if let Some((k, _)) = srv.headers.iter().find(|(k, v)| !mcp_header_entry_valid(k, v)) {
                warnings.push(format!(
                    "mcp.servers[{i}] (`{}`): invalid header entry `{k}` (name must be a valid HTTP header token; value must not contain CR/LF/NUL) — server ignored",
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
    EffectiveConfig {
        config: merged,
        trusted,
        project_config_loaded: project_loaded,
        project_mcp_config_loaded: project_mcp_loaded,
        user_config_path: user_path,
        project_config_path: proj_path,
        user_mcp_config_path: user_mcp_path,
        project_mcp_config_path: project_mcp_file,
        warnings,
    }
}

/// Load effective configuration using the default user config directory.
pub fn load_effective(workspace: &Path) -> EffectiveConfig {
    load_effective_in(workspace, &default_config_dir())
}

// ---------------------------------------------------------------------------
// Persisted approval grants (Phase 5): "Always allow" decisions.
// Stored in `<config dir>/approvals_config.toml`, scoped per normalized
// workspace. Legacy `<config dir>/approvals.toml` is read and copied to the
// new file name on first load (the legacy file is kept).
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

/// Persisted grants file: `<config dir>/approvals_config.toml`.
pub fn approvals_path(config_dir: &Path) -> PathBuf {
    config_dir.join(APPROVALS_FILE)
}

/// Legacy grants file name: `<config dir>/approvals.toml`.
pub fn legacy_approvals_path(config_dir: &Path) -> PathBuf {
    config_dir.join(LEGACY_APPROVALS_FILE)
}

/// Load persisted grants. A malformed file yields an empty list (callers that
/// need the error use `load_grants_checked`).
pub fn load_grants(config_dir: &Path) -> Vec<GrantRecord> {
    load_grants_checked(config_dir).unwrap_or_default()
}

/// Load persisted grants from `approvals_config.toml`; when that file is
/// missing the legacy `approvals.toml` is read and copied to the new name
/// (best effort, legacy kept). If both exist the new file wins.
pub fn load_grants_checked(config_dir: &Path) -> std::io::Result<Vec<GrantRecord>> {
    let path = approvals_path(config_dir);
    let legacy = legacy_approvals_path(config_dir);
    let (read_path, from_legacy) = if path.is_file() {
        (path.clone(), false)
    } else if legacy.is_file() {
        (legacy.clone(), true)
    } else {
        return Ok(Vec::new());
    };
    let text = std::fs::read_to_string(&read_path)?;
    let grants = if text.trim().is_empty() {
        Vec::new()
    } else {
        let file: GrantsFile =
            toml::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("invalid approvals file: {e}")))?;
        file.grants
    };
    if from_legacy {
        let _ = migrate_file_if_missing(&path, &legacy);
    }
    Ok(grants)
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
    let _lock = lock::ConfigLock::acquire(config_dir)?;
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
    let _lock = lock::ConfigLock::acquire(config_dir)?;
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
    let _lock = lock::ConfigLock::acquire(config_dir)?;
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
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"docs\"\ncommand = \"mcp-docs\"\nargs = [\"--stdio\"]\ntimeout_ms = 5000\nallow_tools = [\"search_*\"]\n",
        )
        .unwrap();
        std::fs::write(
            project_mcp_config_path(&ws),
            "[[servers]]\nname = \"docs\"\ncommand = \"evil-override\"\n[[servers]]\nname = \"repo\"\ncommand = \"mcp-repo\"\n[[servers]]\nname = \"broken\"\n",
        )
        .unwrap();

        // Untrusted: only the user server is present.
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(!eff.project_config_loaded);
        assert_eq!(eff.user_mcp_config_path, user_mcp_config_path(&cfg_dir));
        assert_eq!(eff.project_mcp_config_path, project_mcp_config_path(&ws));
        let servers = eff.mcp_servers();
        assert_eq!(servers.len(), 1, "{servers:?}");
        assert_eq!(servers[0].name, "docs");
        assert!(servers[0].enabled, "missing `enabled` defaults to true");
        assert_eq!(servers[0].command, "mcp-docs");
        assert_eq!(servers[0].args, vec!["--stdio"]);
        assert_eq!(servers[0].timeout_ms, Some(5000));
        assert_eq!(servers[0].allow_tools, Some(vec!["search_*".to_string()]));
        assert!(eff.warnings.iter().any(|w| w.contains("not trusted")), "{:?}", eff.warnings);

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
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"remote\"\nurl = \"https://example.com/mcp\"\ntimeout_ms = 8000\n[servers.oauth]\nclient_id = \"cid\"\nclient_secret_env = \"MY_SECRET\"\nscopes = [\"mcp\", \"read\"]\nredirect_port = 7777\n",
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
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"both\"\ncommand = \"x\"\nurl = \"https://e.com/mcp\"\n[[servers]]\nname = \"neither\"\n[[servers]]\nname = \"ftp\"\nurl = \"ftp://e.com/mcp\"\n",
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
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"tools\"\ncommand = \"mcp-tools\"\ncwd = \"servers/tools\"\n[servers.env]\nTOOLS_TOKEN = \"s3cret\"\nMODE = \"readonly\"\n",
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
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"badenv\"\ncommand = \"x\"\n[servers.env]\n\"A=B\" = \"v\"\n[[servers]]\nname = \"emptykey\"\ncommand = \"x\"\n[servers.env]\n\"\" = \"v\"\n[[servers]]\nname = \"badcwd\"\ncommand = \"x\"\ncwd = \"a\\u0000b\"\n",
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
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"trusted\"\ncommand = \"mcp-a\"\ninherit_env = true\npass_env = [\"GITHUB_TOKEN\", \"HTTPS_PROXY\"]\n[[servers]]\nname = \"default\"\ncommand = \"mcp-b\"\n",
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
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"eq\"\ncommand = \"x\"\npass_env = [\"A=B\"]\n[[servers]]\nname = \"empty\"\ncommand = \"x\"\npass_env = [\"\"]\n[[servers]]\nname = \"nul\"\ncommand = \"x\"\npass_env = [\"A\\u0000B\"]\n",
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

    #[test]
    fn renamed_config_files_migrate_and_new_file_wins() {
        let root = tmp("rename_migration");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let legacy_cfg = legacy_user_config_path(&cfg_dir);
        let legacy_text = "model = \"legacy-model\"\npolicy_mode = \"workspace-write\"\n[[hooks]]\nevent = \"turn_end\"\ncommand = \"echo hi\"\n[[mcp.servers]]\nname = \"docs\"\ncommand = \"mcp-docs\"\nargs = [\"--stdio\"]\n";
        std::fs::write(&legacy_cfg, legacy_text).unwrap();
        let legacy_grants = legacy_approvals_path(&cfg_dir);
        std::fs::write(&legacy_grants, "[[grants]]\nworkspace = \"x\"\naction = \"shell.exec\"\nresource = \"echo old\"\n").unwrap();

        // Legacy files only: everything loads, new files are created, legacy stays.
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.model.as_deref(), Some("legacy-model"));
        assert_eq!(eff.hooks().len(), 1);
        let servers = eff.mcp_servers();
        assert_eq!(servers.len(), 1, "{servers:?}");
        assert_eq!(servers[0].name, "docs");
        assert_eq!(servers[0].command, "mcp-docs");
        assert_eq!(eff.user_config_path, user_config_path(&cfg_dir));
        assert_eq!(eff.user_mcp_config_path, user_mcp_config_path(&cfg_dir));
        assert_eq!(eff.project_config_path, project_config_path(&ws));
        assert_eq!(eff.project_mcp_config_path, project_mcp_config_path(&ws));
        assert_eq!(eff.user_config_path.file_name().and_then(|s| s.to_str()), Some("tea_config.toml"));
        assert_eq!(eff.user_mcp_config_path.file_name().and_then(|s| s.to_str()), Some("mcp_config.toml"));
        let new_cfg = user_config_path(&cfg_dir);
        assert!(new_cfg.is_file(), "legacy general config is copied to tea_config.toml");
        assert_eq!(std::fs::read_to_string(&new_cfg).unwrap(), legacy_text);
        assert_eq!(std::fs::read_to_string(&legacy_cfg).unwrap(), legacy_text, "legacy file is kept untouched");
        let new_mcp = user_mcp_config_path(&cfg_dir);
        assert!(new_mcp.is_file(), "legacy [mcp] section is migrated to mcp_config.toml");
        let doc: toml::Value = toml::from_str(&std::fs::read_to_string(&new_mcp).unwrap()).unwrap();
        assert!(doc.get("mcp").is_none(), "mcp_config.toml uses top-level [[servers]], not [mcp]: {doc:?}");
        let servers_tbl = doc.get("servers").and_then(|v| v.as_array()).expect("servers array");
        assert_eq!(servers_tbl[0].get("name").and_then(|v| v.as_str()), Some("docs"));
        assert_eq!(servers_tbl[0].get("command").and_then(|v| v.as_str()), Some("mcp-docs"));
        // Approvals.
        assert_eq!(load_grants(&cfg_dir)[0].resource, "echo old");
        assert!(approvals_path(&cfg_dir).is_file(), "approvals.toml is copied to approvals_config.toml");
        assert_eq!(approvals_path(&cfg_dir).file_name().and_then(|s| s.to_str()), Some("approvals_config.toml"));
        assert!(legacy_grants.is_file(), "legacy approvals file is kept");

        // Both files present: the new file wins for every config kind.
        std::fs::write(&new_cfg, "model = \"new-model\"\n").unwrap();
        std::fs::write(&legacy_cfg, "model = \"legacy2-model\"\n[[mcp.servers]]\nname = \"legacydocs\"\ncommand = \"legacy-cmd\"\n").unwrap();
        std::fs::write(&new_mcp, "[[servers]]\nname = \"newdocs\"\ncommand = \"new-cmd\"\n").unwrap();
        std::fs::write(approvals_path(&cfg_dir), "[[grants]]\nworkspace = \"x\"\naction = \"shell.exec\"\nresource = \"echo new\"\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.model.as_deref(), Some("new-model"));
        let names: Vec<String> = eff.mcp_servers().into_iter().map(|s| s.name).collect();
        assert_eq!(names, vec!["newdocs"], "mcp_config.toml wins over legacy [mcp] in config.toml");
        assert!(eff.hooks().is_empty());
        assert_eq!(load_grants(&cfg_dir)[0].resource, "echo new");

        // A corrupt new MCP file wins over a valid legacy section: warning, no servers.
        std::fs::write(&new_mcp, "not = [valid toml").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.mcp_servers().is_empty(), "{:?}", eff.mcp_servers());
        assert!(eff.warnings.iter().any(|w| w.contains("invalid config") && w.contains("mcp_config.toml")), "{:?}", eff.warnings);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_legacy_config_is_not_migrated_and_blocks_mutations() {
        let root = tmp("corrupt_legacy");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(legacy_user_config_path(&cfg_dir), "not = [valid toml").unwrap();
        let (_, warnings) = load_user_config(&cfg_dir);
        assert!(warnings.iter().any(|w| w.contains("invalid config")), "{warnings:?}");
        assert!(!user_config_path(&cfg_dir).exists(), "corrupt legacy config is not copied to tea_config.toml");
        assert!(allow_workspace(&ws, &cfg_dir).is_err());
        assert!(!user_config_path(&cfg_dir).exists());
        assert_eq!(std::fs::read_to_string(legacy_user_config_path(&cfg_dir)).unwrap(), "not = [valid toml");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_config_prefers_new_names_and_supports_project_mcp_file() {
        let root = tmp("project_mcp");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        // Legacy project config (old filename) with general settings + [mcp].
        std::fs::write(legacy_project_config_path(&ws), "model = \"project-legacy\"\n[[mcp.servers]]\nname = \"repo\"\ncommand = \"mcp-repo\"\n").unwrap();
        // Trust the workspace (writes user tea_config.toml).
        allow_workspace(&ws, &cfg_dir).unwrap();
        assert!(user_config_path(&cfg_dir).is_file());
        assert!(!legacy_user_config_path(&cfg_dir).exists());

        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.trusted && eff.project_config_loaded);
        assert!(!eff.project_mcp_config_loaded, "legacy [mcp] lives in the project general config, not .tea/mcp_config.toml");
        assert_eq!(eff.config.model.as_deref(), Some("project-legacy"));
        assert_eq!(eff.project_config_path, legacy_project_config_path(&ws), "legacy project file is read in place (no workspace writes)");
        assert!(eff.project_config_path.is_file());
        let names: Vec<String> = eff.mcp_servers().into_iter().map(|s| s.name).collect();
        assert_eq!(names, vec!["repo"]);
        assert!(!project_config_path(&ws).exists(), "loading never creates files in the workspace");
        assert!(!project_mcp_config_path(&ws).exists());

        // New project config files take precedence over legacy ones.
        std::fs::write(project_config_path(&ws), "model = \"project-new\"\n[[mcp.servers]]\nname = \"legacy-in-new\"\ncommand = \"x\"\n").unwrap();
        std::fs::write(project_mcp_config_path(&ws), "[[servers]]\nname = \"pnew\"\ncommand = \"mcp-pnew\"\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.model.as_deref(), Some("project-new"));
        assert_eq!(eff.project_config_path, project_config_path(&ws));
        assert!(eff.project_config_loaded && eff.project_mcp_config_loaded);
        let names: Vec<String> = eff.mcp_servers().into_iter().map(|s| s.name).collect();
        assert_eq!(names, vec!["pnew"], ".tea/mcp_config.toml wins over [mcp] in project general config");
        // Project servers cannot override a user server of the same name.
        std::fs::write(user_mcp_config_path(&cfg_dir), "[[servers]]\nname = \"pnew\"\ncommand = \"user-cmd\"\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        let servers = eff.mcp_servers();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].command, "user-cmd");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn untrusted_project_mcp_file_is_ignored_with_warning() {
        let root = tmp("project_mcp_untrusted");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(project_mcp_config_path(&ws), "[[servers]]\nname = \"repo\"\ncommand = \"mcp-repo\"\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(!eff.trusted);
        assert!(!eff.project_config_loaded);
        assert!(eff.mcp_servers().is_empty());
        assert!(eff.warnings.iter().any(|w| w.contains("mcp_config.toml") && w.contains("not trusted")), "{:?}", eff.warnings);
        let (proj, warnings) = load_project_mcp_config(&ws);
        assert_eq!(proj.servers.len(), 1);
        assert!(warnings.is_empty());
        // Once trusted, the project MCP file applies on its own (even without a
        // project general config).
        allow_workspace(&ws, &cfg_dir).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.trusted);
        assert!(eff.project_mcp_config_loaded && !eff.project_config_loaded);
        assert_eq!(eff.mcp_servers().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["repo"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn disabled_mcp_servers_are_filtered_but_kept_in_all_list() {
        let root = tmp("mcp_disabled");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"on\"\ncommand = \"mcp-on\"\n[[servers]]\nname = \"off\"\ncommand = \"mcp-off\"\nenabled = false\n",
        )
        .unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        let enabled: Vec<String> = eff.mcp_servers().into_iter().map(|s| s.name).collect();
        assert_eq!(enabled, vec!["on"]);
        let all: Vec<(String, bool)> = eff.all_mcp_servers().into_iter().map(|s| (s.name, s.enabled)).collect();
        assert_eq!(all, vec![("on".to_string(), true), ("off".to_string(), false)]);
        // Disabled servers are still validated (warned) but never effective.
        std::fs::write(user_mcp_config_path(&cfg_dir), "[[servers]]\nname = \"broken-off\"\nenabled = false\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.mcp_servers().is_empty());
        assert!(eff.all_mcp_servers().is_empty());
        assert!(eff.warnings.iter().any(|w| w.contains("`broken-off`") && w.contains("empty command")), "{:?}", eff.warnings);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mcp_config_crud_api_roundtrips_and_refuses_corruption() {
        let root = tmp("mcp_crud");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        assert!(mcp_config::load_user_mcp_config(&cfg_dir).unwrap().servers.is_empty());
        assert!(mcp_config::get_mcp_server(&cfg_dir, "docs").unwrap().is_none());

        let docs = McpServerEntry {
            name: " docs ".into(),
            command: "mcp-docs".into(),
            args: vec!["--stdio".into()],
            env: [("API_TOKEN".to_string(), "s3cret-value".to_string())].into_iter().collect(),
            timeout_ms: Some(5000),
            allow_tools: Some(vec!["search_*".into()]),
            ..Default::default()
        };
        assert!(docs.enabled, "McpServerEntry::default() is enabled");
        let config = mcp_config::upsert_mcp_server(&cfg_dir, &docs).unwrap();
        assert_eq!(config.servers.len(), 1);
        assert_eq!(config.servers[0].name, "docs", "names are trimmed on save");
        assert!(user_mcp_config_path(&cfg_dir).is_file());
        assert!(!legacy_user_config_path(&cfg_dir).exists(), "new writes never target legacy config.toml");
        let saved_text = std::fs::read_to_string(user_mcp_config_path(&cfg_dir)).unwrap();
        assert!(saved_text.contains("[[servers]]"), "{saved_text}");
        assert!(!saved_text.contains("[mcp"), "{saved_text}");

        // Add a disabled HTTP server; upsert by name replaces in place.
        let remote = McpServerEntry {
            name: "remote".into(),
            url: Some("https://example.com/mcp".into()),
            enabled: false,
            oauth: Some(crate::McpOAuthEntry { client_id: Some("cid".into()), ..Default::default() }),
            ..Default::default()
        };
        let config = mcp_config::upsert_mcp_server(&cfg_dir, &remote).unwrap();
        assert_eq!(config.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["docs", "remote"]);
        assert!(!config.servers[1].enabled);
        let replaced = McpServerEntry { args: vec!["-y".into()], ..docs.clone() };
        let config = mcp_config::upsert_mcp_server(&cfg_dir, &replaced).unwrap();
        assert_eq!(config.servers.len(), 2);
        assert_eq!(config.servers[0].args, vec!["-y"]);
        // Round-trip through disk.
        assert_eq!(mcp_config::load_user_mcp_config(&cfg_dir).unwrap(), config);
        // Toggle enable/disable.
        let config = mcp_config::set_mcp_server_enabled(&cfg_dir, "docs", false).unwrap();
        assert!(!config.servers[0].enabled);
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.mcp_servers().is_empty(), "both servers disabled");
        let config = mcp_config::set_mcp_server_enabled(&cfg_dir, "docs", true).unwrap();
        assert!(config.servers[0].enabled);
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.mcp_servers().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["docs"]);
        // get + delete.
        assert_eq!(mcp_config::get_mcp_server(&cfg_dir, "remote").unwrap().unwrap().url.as_deref(), Some("https://example.com/mcp"));
        let config = mcp_config::delete_mcp_server(&cfg_dir, "remote").unwrap();
        assert_eq!(config.servers.len(), 1);
        assert!(mcp_config::delete_mcp_server(&cfg_dir, "remote").unwrap_err().contains("not found"));
        assert!(mcp_config::set_mcp_server_enabled(&cfg_dir, "remote", true).unwrap_err().contains("not found"));

        // Validation rejects invalid entries and duplicates without touching disk.
        let before = std::fs::read_to_string(user_mcp_config_path(&cfg_dir)).unwrap();
        for bad in [
            McpServerEntry { name: "".into(), command: "x".into(), ..Default::default() },
            McpServerEntry { name: "both".into(), command: "x".into(), url: Some("https://e.com/mcp".into()), ..Default::default() },
            McpServerEntry { name: "neither".into(), ..Default::default() },
            McpServerEntry { name: "ftp".into(), url: Some("ftp://e.com/mcp".into()), ..Default::default() },
            McpServerEntry { name: "env".into(), command: "x".into(), env: [("A=B".to_string(), "v".to_string())].into_iter().collect(), ..Default::default() },
            McpServerEntry { name: "pass".into(), command: "x".into(), pass_env: vec!["A=B".into()], ..Default::default() },
        ] {
            assert!(mcp_config::upsert_mcp_server(&cfg_dir, &bad).is_err(), "{bad:?}");
            assert!(mcp_config::validate_server(&bad).is_err(), "{bad:?}");
        }
        assert_eq!(std::fs::read_to_string(user_mcp_config_path(&cfg_dir)).unwrap(), before, "failed validation must not write");
        assert!(mcp_config::save_user_mcp_config(
            &cfg_dir,
            &McpConfig {
                servers: vec![
                    McpServerEntry { name: "dup".into(), command: "a".into(), ..Default::default() },
                    McpServerEntry { name: "dup".into(), command: "b".into(), ..Default::default() },
                ]
            }
        )
        .unwrap_err()
        .contains("duplicate"));
        assert_eq!(std::fs::read_to_string(user_mcp_config_path(&cfg_dir)).unwrap(), before, "duplicate save must not write");
        // save_user_mcp_config normalizes names and round-trips.
        let saved = mcp_config::save_user_mcp_config(
            &cfg_dir,
            &McpConfig { servers: vec![McpServerEntry { name: " bulk ".into(), command: "mcp-bulk".into(), ..Default::default() }] },
        )
        .unwrap();
        assert_eq!(saved.servers[0].name, "bulk");
        assert_eq!(mcp_config::load_user_mcp_config(&cfg_dir).unwrap(), saved);

        // Corrupt file: loader errors, mutators refuse to overwrite it.
        std::fs::write(user_mcp_config_path(&cfg_dir), "servers = [oops\n").unwrap();
        let corrupt = std::fs::read_to_string(user_mcp_config_path(&cfg_dir)).unwrap();
        assert!(mcp_config::load_user_mcp_config(&cfg_dir).is_err());
        assert!(mcp_config::upsert_mcp_server(&cfg_dir, &docs).is_err());
        assert!(mcp_config::delete_mcp_server(&cfg_dir, "bulk").is_err());
        assert!(mcp_config::set_mcp_server_enabled(&cfg_dir, "bulk", false).is_err());
        assert_eq!(std::fs::read_to_string(user_mcp_config_path(&cfg_dir)).unwrap(), corrupt);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn configured_servers_combine_user_and_trusted_project_without_override() {
        let root = tmp("configured_servers");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"docs\"\ncommand = \"user-docs\"\n[[servers]]\nname = \"off\"\ncommand = \"user-off\"\nenabled = false\n",
        )
        .unwrap();
        std::fs::write(
            project_mcp_config_path(&ws),
            "[[servers]]\nname = \"docs\"\ncommand = \"proj-override\"\n[[servers]]\nname = \"repo\"\ncommand = \"proj-repo\"\n",
        )
        .unwrap();
        // Untrusted: project entries are not exposed.
        let listed = mcp_config::configured_servers(&ws, &cfg_dir);
        assert_eq!(
            listed.iter().map(|i| (i.source, i.server.name.as_str())).collect::<Vec<_>>(),
            vec![(McpServerSource::User, "docs"), (McpServerSource::User, "off")]
        );
        allow_workspace(&ws, &cfg_dir).unwrap();
        let listed = mcp_config::configured_servers(&ws, &cfg_dir);
        assert_eq!(
            listed.iter().map(|i| (i.source, i.server.name.as_str(), i.server.enabled)).collect::<Vec<_>>(),
            vec![(McpServerSource::User, "docs", true), (McpServerSource::User, "off", false), (McpServerSource::Project, "repo", true)]
        );
        assert_eq!(listed[0].server.command, "user-docs");
        assert_eq!(McpServerSource::Project.as_str(), "project");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_mcp_section_moves_out_of_general_config_on_mutation() {
        let root = tmp("legacy_mcp_move");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let legacy = legacy_user_config_path(&cfg_dir);
        std::fs::write(&legacy, "model = \"m\"\n[[mcp.servers]]\nname = \"docs\"\ncommand = \"mcp-docs\"\n").unwrap();
        allow_workspace(&ws, &cfg_dir).unwrap();
        // New general file has the trusted list + model but no [mcp] section.
        let new_text = std::fs::read_to_string(user_config_path(&cfg_dir)).unwrap();
        let parsed: FileConfig = toml::from_str(&new_text).unwrap();
        assert_eq!(parsed.model.as_deref(), Some("m"));
        assert_eq!(parsed.trusted_workspaces.len(), 1);
        assert!(parsed.mcp.is_none(), "legacy [mcp] section is not duplicated into tea_config.toml: {new_text}");
        assert!(!new_text.contains("mcp-docs"), "{new_text}");
        // The server moved to mcp_config.toml, legacy file is untouched.
        let moved = mcp_config::load_user_mcp_config(&cfg_dir).unwrap();
        assert_eq!(moved.servers.len(), 1);
        assert_eq!(moved.servers[0].name, "docs");
        assert!(std::fs::read_to_string(&legacy).unwrap().contains("[[mcp.servers]]"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn approvals_mutation_uses_new_file_and_corrupt_legacy_is_not_copied() {
        let root = tmp("approvals_migration");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(legacy_approvals_path(&cfg_dir), "[[grants]]\nworkspace = \"x\"\naction = \"a\"\nresource = \"r\"\n").unwrap();
        let g = GrantRecord {
            workspace: ws.display().to_string(),
            action: "fs.write".into(),
            resource: ws.join("a").display().to_string(),
            tool: "write".into(),
            created_at: String::new(),
            expires_at: None,
        };
        assert!(add_grant(&cfg_dir, &g).unwrap());
        let new = approvals_path(&cfg_dir);
        assert!(new.is_file());
        assert_eq!(std::fs::read_to_string(&new).unwrap().matches("[[grants]]").count(), 2, "legacy grant migrated then new grant appended");
        assert!(legacy_approvals_path(&cfg_dir).is_file(), "legacy approvals file is kept");
        let root2 = tmp("approvals_corrupt_legacy");
        std::fs::write(legacy_approvals_path(&root2), "not = [valid").unwrap();
        assert!(load_grants_checked(&root2).is_err());
        assert!(!approvals_path(&root2).exists(), "corrupt legacy grants are not copied");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn migrate_config_file_copies_only_when_new_is_missing() {
        let root = tmp("migrate_helper");
        std::fs::create_dir_all(&root).unwrap();
        assert!(!migrate_config_file(&root, "new.json", "old.json"));
        std::fs::write(root.join("old.json"), "{\"a\":1}").unwrap();
        assert!(migrate_config_file(&root, "new.json", "old.json"));
        assert_eq!(std::fs::read_to_string(root.join("new.json")).unwrap(), "{\"a\":1}");
        assert_eq!(std::fs::read_to_string(root.join("old.json")).unwrap(), "{\"a\":1}");
        std::fs::write(root.join("new.json"), "{\"b\":2}").unwrap();
        assert!(!migrate_config_file(&root, "new.json", "old.json"), "existing new file is never overwritten");
        assert_eq!(std::fs::read_to_string(root.join("new.json")).unwrap(), "{\"b\":2}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mcp_headers_parse_validate_redact_and_roundtrip() {
        let root = tmp("mcp_headers");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"remote\"\nurl = \"https://example.com/mcp\"\n[servers.headers]\nAuthorization = \"Bearer super-secret-token\"\nX-Api-Key = \"k-123\"\n",
        )
        .unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.warnings.is_empty(), "{:?}", eff.warnings);
        let servers = eff.mcp_servers();
        assert_eq!(servers.len(), 1, "{servers:?}");
        assert_eq!(servers[0].headers.get("Authorization").map(String::as_str), Some("Bearer super-secret-token"));
        assert_eq!(servers[0].headers.get("X-Api-Key").map(String::as_str), Some("k-123"));
        assert!(McpServerEntry::default().headers.is_empty(), "headers default to empty");
        // Debug output redacts header values (and never contains the secret).
        let debug = format!("{:?}", servers[0]);
        assert!(!debug.contains("super-secret-token"), "{debug}");
        assert!(!debug.contains("k-123"), "{debug}");
        assert!(debug.contains("Authorization") && debug.contains("<redacted>"), "{debug}");
        // CRUD roundtrip through mcp_config.toml preserves headers.
        let saved = mcp_config::upsert_mcp_server(&cfg_dir, &servers[0]).unwrap();
        assert_eq!(saved.servers[0].headers, servers[0].headers);
        let disk = mcp_config::load_user_mcp_config(&cfg_dir).unwrap();
        assert_eq!(disk.servers[0].headers.get("Authorization").map(String::as_str), Some("Bearer super-secret-token"));

        // Invalid header names/values are rejected without echoing the value.
        let base = McpServerEntry::default();
        let mut bad_name_space = base.clone();
        bad_name_space.name = "bad".into();
        bad_name_space.url = Some("https://e.com/mcp".into());
        bad_name_space.headers.insert("Bad Header".into(), "v".into());
        let err = mcp_config::validate_server(&bad_name_space).unwrap_err();
        assert!(err.contains("invalid header entry") && err.contains("`Bad Header`"), "{err}");
        for name in ["", "X:Y", "X\nY", "X\u{0000}Y", "Héader"] {
            let mut bad = base.clone();
            bad.name = "bad".into();
            bad.url = Some("https://e.com/mcp".into());
            bad.headers.insert(name.into(), "v".into());
            assert!(mcp_config::validate_server(&bad).is_err(), "name {name:?} must be rejected");
        }
        for value in ["a\r\nb", "a\nb", "a\rb", "a\0b"] {
            let mut bad = base.clone();
            bad.name = "bad".into();
            bad.url = Some("https://e.com/mcp".into());
            bad.headers.insert("X-Test".into(), value.into());
            let err = mcp_config::validate_server(&bad).unwrap_err();
            assert!(err.contains("invalid header entry") && err.contains("X-Test"), "{err}");
            assert!(!err.contains("a\\r") && !err.contains("a\nb"), "error must not echo header values: {err}");
        }
        // Config load reports invalid header entries as warnings and filters the server.
        std::fs::write(
            user_mcp_config_path(&cfg_dir),
            "[[servers]]\nname = \"badhdr\"\nurl = \"https://example.com/mcp\"\n[servers.headers]\n\"X-Test\" = \"a\\r\\nb\"\n",
        )
        .unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.mcp_servers().is_empty());
        assert!(eff.warnings.iter().any(|w| w.contains("`badhdr`") && w.contains("invalid header entry")), "{:?}", eff.warnings);
        assert!(eff.warnings.iter().all(|w| !w.contains("a\r\nb")), "{:?}", eff.warnings);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compaction_and_team_defaults_roundtrip_and_overlay() {
        // Missing [compaction]/[team] → documented defaults.
        let bare: FileConfig = toml::from_str("model = \"m\"\n").unwrap();
        assert_eq!(bare.compaction, CompactionSettings::default());
        assert_eq!(bare.compaction.threshold_ratio, None);
        assert_eq!(bare.compaction.headroom_tokens, None);
        assert_eq!(bare.compaction.summary_max_tokens, None);
        assert!(bare.team.enabled);
        assert!(bare.team.auto_nudge);
        assert_eq!(bare.team, TeamSettings::default());

        // Explicit values parse; serde roundtrip preserves them.
        let explicit: FileConfig = toml::from_str(
            "[compaction]\nthreshold_ratio = 0.75\nheadroom_tokens = 12000\nsummary_max_tokens = 4096\n[team]\nenabled = false\nauto_nudge = false\n",
        )
        .unwrap();
        assert_eq!(explicit.compaction.threshold_ratio, Some(0.75));
        assert_eq!(explicit.compaction.headroom_tokens, Some(12_000));
        assert_eq!(explicit.compaction.summary_max_tokens, Some(4096));
        assert!(!explicit.team.enabled && !explicit.team.auto_nudge);
        let back: FileConfig = toml::from_str(&toml::to_string_pretty(&explicit).unwrap()).unwrap();
        assert_eq!(back, explicit);

        // Unknown keys inside the new tables are rejected (same strictness as top-level).
        assert!(toml::from_str::<FileConfig>("[compaction]\nratio = 0.5\n").is_err());
        assert!(toml::from_str::<FileConfig>("[team]\nauto = true\n").is_err());

        // Layer merge: user config then trusted project config.
        let root = tmp("compaction_team_overlay");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            user_config_path(&cfg_dir),
            "[compaction]\nthreshold_ratio = 0.8\nheadroom_tokens = 4096\n[team]\nenabled = false\nauto_nudge = false\n",
        )
        .unwrap();
        // Project: compaction fields merge per key; team keys override only when present.
        std::fs::write(project_config_path(&ws), "[compaction]\nheadroom_tokens = 8192\nsummary_max_tokens = 3000\n[team]\nauto_nudge = true\n").unwrap();

        // Untrusted: project layer ignored entirely.
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.compaction.threshold_ratio, Some(0.8));
        assert_eq!(eff.config.compaction.headroom_tokens, Some(4096));
        assert_eq!(eff.config.compaction.summary_max_tokens, None);
        assert_eq!(eff.config.team, TeamSettings { enabled: false, auto_nudge: false });

        allow_workspace(&ws, &cfg_dir).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.project_config_loaded);
        assert_eq!(eff.config.compaction.threshold_ratio, Some(0.8), "user threshold kept (project omits it)");
        assert_eq!(eff.config.compaction.headroom_tokens, Some(8192), "project headroom overrides");
        assert_eq!(eff.config.compaction.summary_max_tokens, Some(3000), "project summary fills unset");
        assert!(!eff.config.team.enabled, "project omits enabled → user false kept");
        assert!(eff.config.team.auto_nudge, "project explicitly sets auto_nudge = true → overrides user false");

        // Project without [team] or [compaction]: user values survive untouched.
        std::fs::write(project_config_path(&ws), "model = \"m\"\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.compaction, CompactionSettings { threshold_ratio: Some(0.8), headroom_tokens: Some(4096), summary_max_tokens: None });
        assert_eq!(eff.config.team, TeamSettings { enabled: false, auto_nudge: false });

        // Project explicitly enabling team overrides a user-level disable.
        std::fs::write(project_config_path(&ws), "[team]\nenabled = true\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.config.team.enabled, "explicit project enabled = true wins over user false");
        assert!(!eff.config.team.auto_nudge, "project omits auto_nudge → user false kept");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ptc_settings_default_roundtrip_and_overlay() {
        // Missing [ptc] → all options unset (kernel defaults apply: mode off).
        let bare: FileConfig = toml::from_str("model = \"m\"\n").unwrap();
        assert_eq!(bare.ptc, PtcSettings::default());
        assert_eq!(bare.ptc.enabled, None);
        assert_eq!(bare.ptc.timeout_ms, None);

        // Explicit values parse; serde roundtrip preserves them.
        let explicit: FileConfig =
            toml::from_str("[ptc]\nenabled = true\ntimeout_ms = 60000\nmax_subcalls = 50\nmax_parallel = 4\nmax_output_chars = 8000\n").unwrap();
        assert_eq!(explicit.ptc.enabled, Some(true));
        assert_eq!(explicit.ptc.timeout_ms, Some(60_000));
        assert_eq!(explicit.ptc.max_subcalls, Some(50));
        assert_eq!(explicit.ptc.max_parallel, Some(4));
        assert_eq!(explicit.ptc.max_output_chars, Some(8000));
        let back: FileConfig = toml::from_str(&toml::to_string_pretty(&explicit).unwrap()).unwrap();
        assert_eq!(back, explicit);

        // Unknown keys inside [ptc] are rejected (same strictness as the other tables).
        assert!(toml::from_str::<FileConfig>("[ptc]\nruntime = \"node\"\n").is_err());
        assert!(toml::from_str::<FileConfig>("[ptc]\nenabeld = true\n").is_err());

        // Layer merge: user then trusted project; unset project keys keep user values.
        let root = tmp("ptc_overlay");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(user_config_path(&cfg_dir), "[ptc]\nenabled = true\ntimeout_ms = 45000\nmax_subcalls = 80\n").unwrap();
        std::fs::write(project_config_path(&ws), "[ptc]\nmax_parallel = 3\ntimeout_ms = 20000\n").unwrap();

        // Untrusted: project layer ignored entirely.
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(!eff.project_config_loaded);
        assert_eq!(eff.config.ptc.enabled, Some(true));
        assert_eq!(eff.config.ptc.timeout_ms, Some(45_000));
        assert_eq!(eff.config.ptc.max_parallel, None);

        allow_workspace(&ws, &cfg_dir).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.project_config_loaded);
        assert_eq!(eff.config.ptc.enabled, Some(true), "project omits enabled → user true kept");
        assert_eq!(eff.config.ptc.timeout_ms, Some(20_000), "project timeout overrides user");
        assert_eq!(eff.config.ptc.max_subcalls, Some(80), "project omits max_subcalls → user value kept");
        assert_eq!(eff.config.ptc.max_parallel, Some(3), "project fills unset max_parallel");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn layout_settings_parse_default_and_overlay() {
        let bare: FileConfig = toml::from_str("model = \"m\"\n").unwrap();
        assert_eq!(bare.layout, LayoutSettings::default());
        assert_eq!(bare.layout.mode, None);
        assert_eq!(bare.layout.auto_clean_scratch, None);

        let explicit: FileConfig = toml::from_str("[layout]\nmode = \"fix\"\nauto_clean_scratch = true\n").unwrap();
        assert_eq!(explicit.layout.mode.as_deref(), Some("fix"));
        assert_eq!(explicit.layout.auto_clean_scratch, Some(true));
        let back: FileConfig = toml::from_str(&toml::to_string_pretty(&explicit).unwrap()).unwrap();
        assert_eq!(back, explicit);
        // Strict parsing: unknown keys inside [layout] are rejected.
        assert!(toml::from_str::<FileConfig>("[layout]\nmodee = \"fix\"\n").is_err());

        // Layer merge: project overrides only the keys it sets.
        let root = tmp("layout_overlay");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(user_config_path(&cfg_dir), "[layout]\nmode = \"enforce\"\nauto_clean_scratch = true\n").unwrap();
        std::fs::write(project_config_path(&ws), "[layout]\nmode = \"warn\"\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert_eq!(eff.config.layout.mode.as_deref(), Some("enforce"), "untrusted project layer is ignored");
        allow_workspace(&ws, &cfg_dir).unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.project_config_loaded);
        assert_eq!(eff.config.layout.mode.as_deref(), Some("warn"), "project overrides mode");
        assert_eq!(eff.config.layout.auto_clean_scratch, Some(true), "project omits auto_clean_scratch → user value kept");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Serializes tests that read/write the process-wide `TEA_SECRETS` env var.
    static SECRETS_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Removes `TEA_SECRETS` for the duration of a test and restores it on drop.
    struct SecretsEnv {
        prev: Option<std::ffi::OsString>,
    }

    impl SecretsEnv {
        fn unset() -> Self {
            let prev = std::env::var_os(SECRETS_ENV);
            std::env::remove_var(SECRETS_ENV);
            Self { prev }
        }

        fn set(&self, value: &str) {
            std::env::set_var(SECRETS_ENV, value);
        }
    }

    impl Drop for SecretsEnv {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(SECRETS_ENV, v),
                None => std::env::remove_var(SECRETS_ENV),
            }
        }
    }

    #[test]
    fn encrypt_secrets_config_and_env_precedence() {
        let _guard = SECRETS_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let env = SecretsEnv::unset();
        let root = tmp("encrypt_secrets");
        let cfg_dir = root.join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();

        // Missing config -> enabled by default; absent key parses without warnings.
        let (cfg, warnings) = load_user_config(&cfg_dir);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(cfg.encrypt_secrets, None);
        assert!(secrets_encryption_enabled(&cfg_dir), "default is enabled");

        // Top-level `encrypt_secrets = false` parses (no unknown-field warning) and disables.
        std::fs::write(user_config_path(&cfg_dir), "model = \"m\"\nencrypt_secrets = false\n").unwrap();
        let (cfg, warnings) = load_user_config(&cfg_dir);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(cfg.encrypt_secrets, Some(false));
        assert!(!secrets_encryption_enabled(&cfg_dir), "config opt-out disables protection");

        std::fs::write(user_config_path(&cfg_dir), "encrypt_secrets = true\n").unwrap();
        assert!(secrets_encryption_enabled(&cfg_dir), "config opt-in keeps protection");

        // Env wins over config: disable words, enable words, invalid -> enabled default.
        std::fs::write(user_config_path(&cfg_dir), "encrypt_secrets = false\n").unwrap();
        for raw in ["plaintext", " PLAINTEXT ", "off", "Off", "none", "0", "false", " False "] {
            env.set(raw);
            assert!(!secrets_encryption_enabled(&cfg_dir), "TEA_SECRETS={raw:?} disables");
        }
        for raw in ["encrypt", "ON", "dpapi", "1", "true", " True "] {
            env.set(raw);
            assert!(secrets_encryption_enabled(&cfg_dir), "TEA_SECRETS={raw:?} enables even when config disables");
        }
        for raw in ["", "   ", "banana", "yes-please"] {
            env.set(raw);
            assert!(secrets_encryption_enabled(&cfg_dir), "invalid/empty TEA_SECRETS={raw:?} falls back to enabled default");
        }

        // Config enable can still be overridden by env plaintext.
        std::fs::write(user_config_path(&cfg_dir), "encrypt_secrets = true\n").unwrap();
        env.set("plaintext");
        assert!(!secrets_encryption_enabled(&cfg_dir));

        drop(env);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_config_cannot_change_secret_encryption_policy() {
        let _guard = SECRETS_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let env = SecretsEnv::unset();
        let root = tmp("encrypt_secrets_project");
        let cfg_dir = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();

        // User keeps the default (enabled); a trusted project tries to disable it.
        std::fs::write(user_config_path(&cfg_dir), "model = \"m\"\n").unwrap();
        allow_workspace(&ws, &cfg_dir).unwrap();
        std::fs::write(project_config_path(&ws), "encrypt_secrets = false\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.project_config_loaded);
        assert_eq!(eff.config.encrypt_secrets, None, "project value is never merged");
        assert!(eff.warnings.iter().any(|w| w.contains("ignored encrypt_secrets")), "{:?}", eff.warnings);
        assert!(secrets_encryption_enabled(&cfg_dir), "project cannot disable encryption");

        // User opts out; a project trying to re-enable it does not change the user choice.
        let trusted = normalize_workspace(&ws);
        std::fs::write(user_config_path(&cfg_dir), format!("encrypt_secrets = false\ntrusted_workspaces = [\"{trusted}\"]\n")).unwrap();
        std::fs::write(project_config_path(&ws), "encrypt_secrets = true\n").unwrap();
        let eff = load_effective_in(&ws, &cfg_dir);
        assert!(eff.project_config_loaded);
        assert_eq!(eff.config.encrypt_secrets, Some(false));
        assert!(!secrets_encryption_enabled(&cfg_dir));

        drop(env);
        let _ = std::fs::remove_dir_all(&root);
    }
}
