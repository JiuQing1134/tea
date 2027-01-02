use crate::config::AppConfig;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tea_core::{ApprovalRequest, Budget, GrantSink, RunConfig, RunOutcome, Runner};
use tea_policy::{Effect, Rule, Scope};
use tea_protocol::EventLog;
use tea_tools::tool::ToolCtx;
use tokio_util::sync::CancellationToken;

/// Build policy rules from the effective config (`[[permissions]]`) and the
/// persisted "always allow" grants for this workspace.
///
/// Project-config rules are present only when the workspace is trusted (decided
/// by `load_effective`). Persisted grants become exact-match allow rules: a
/// granted resource string containing `*` can never widen into a glob, and an
/// exact allow outranks built-in asks (test files, destructive commands) but
/// never built-in denies (privileged commands, workspace escape).
pub fn build_policy_rules(cwd: &std::path::Path, config_dir: &std::path::Path, eff: &tea_config::EffectiveConfig) -> Vec<Rule> {
    let mut rules = Vec::new();
    // `overlay` appends project rules after user rules, so the first
    // `user_rules` entries came from the user config.
    let user_rules = tea_config::load_user_config(config_dir).0.permissions.len();
    for (i, pr) in eff.config.permissions.iter().enumerate() {
        let effect = match pr.effect.to_ascii_lowercase().as_str() {
            "allow" => Effect::Allow,
            "ask" => Effect::Ask,
            "deny" => Effect::Deny,
            other => {
                eprintln!("config warning: permissions[{i}]: unknown effect `{other}` (expected allow|ask|deny) — rule ignored");
                continue;
            }
        };
        if pr.action.trim().is_empty() || pr.resource.is_empty() {
            eprintln!("config warning: permissions[{i}]: empty action/resource — rule ignored");
            continue;
        }
        rules.push(Rule {
            action: pr.action.clone(),
            resource: pr.resource.clone(),
            effect,
            scope: if i < user_rules { Scope::User } else { Scope::Project },
            reason: pr.reason.clone().or_else(|| Some(format!("config permissions[{i}]"))),
            exact: pr.exact,
        });
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    for g in tea_config::grants_for_workspace(config_dir, cwd) {
        if g.action.trim().is_empty() || g.resource.is_empty() || g.is_expired(now) {
            continue;
        }
        rules.push(Rule {
            action: g.action.clone(),
            resource: g.resource.clone(),
            effect: Effect::Allow,
            scope: Scope::User,
            reason: Some(format!("persisted grant ({} {})", g.tool, g.created_at)),
            exact: true,
        });
    }
    rules
}

/// Persists `AllowAlways` approvals to `<config dir>/approvals_config.toml`.
pub struct FileGrantSink {
    pub config_dir: PathBuf,
    pub workspace: PathBuf,
    /// Optional lifetime in days for newly recorded grants (`None` = forever).
    pub ttl_days: Option<u32>,
}

impl GrantSink for FileGrantSink {
    fn record_always(&self, request: &ApprovalRequest) {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let record = tea_config::GrantRecord {
            workspace: tea_config::normalize_workspace(&self.workspace),
            action: request.action.clone(),
            resource: request.resource.clone(),
            tool: request.tool.clone(),
            created_at: format!("unix:{secs}"),
            expires_at: self.ttl_days.map(|d| secs.saturating_add(d as u64 * 86_400)),
        };
        if let Err(e) = tea_config::add_grant(&self.config_dir, &record) {
            eprintln!("warning: failed to persist approval grant: {e}");
        }
    }
}

/// Register the `subagent` tool (isolated read-only research child) unless a
/// tool with that name is already present.
pub(crate) fn register_subagent(
    registry: &mut tea_tools::ToolRegistry,
    provider: Arc<dyn tea_llm::provider::Provider>,
    policy: &Arc<tea_policy::PolicyEngine>,
    model: &str,
    config: tea_core::SubagentConfig,
) {
    if registry.get("subagent").is_some() {
        return;
    }
    let child_tools: Vec<Arc<dyn tea_tools::tool::Tool>> = registry.tools().into_iter().filter(|t| t.spec().name != "subagent").collect();
    let layout = Arc::new(tea_layout::resolve_for(policy.workspace_root()));
    registry.register(tea_core::SubagentTool::new(provider, child_tools, policy.clone(), model, config).with_layout(Some(layout)).into_arc());
}

/// Validated wiring contributed by installed, enabled plugins (hooks + MCP).
#[derive(Debug, Default)]
pub(crate) struct PluginWiring {
    pub hooks: Vec<tea_core::HookSpec>,
    pub hook_labels: Vec<String>,
    pub hook_warnings: Vec<String>,
    pub mcp: Vec<tea_mcp::McpServerConfig>,
    pub mcp_labels: Vec<String>,
    pub mcp_warnings: Vec<String>,
}

/// Same rule as `tea_config`'s MCP env validation: non-empty key, no `=`
/// in the key, no NUL bytes in key or value.
fn plugin_mcp_env_entry_valid(key: &str, value: &str) -> bool {
    plugin_mcp_env_key_valid(key) && !value.contains('\0')
}

/// Valid environment variable *name* (for `env` keys and `pass_env` entries).
fn plugin_mcp_env_key_valid(key: &str) -> bool {
    !key.is_empty() && !key.contains('=') && !key.contains('\0')
}

#[derive(serde::Deserialize)]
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
    timeout_ms: Option<u64>,
    #[serde(default)]
    allow_tools: Option<Vec<String>>,
    #[serde(default)]
    oauth: Option<PluginMcpOAuth>,
    /// Extra environment variables for the spawned stdio server.
    #[serde(default)]
    env: std::collections::BTreeMap<String, String>,
    /// Inherit the full parent environment (default `false`: only a baseline
    /// allowlist + `pass_env` + `env` reach the server).
    #[serde(default)]
    inherit_env: bool,
    /// Parent environment variable names to forward when `inherit_env` is false.
    #[serde(default)]
    pass_env: Vec<String>,
    /// Working directory for the spawned stdio server; a relative path is
    /// resolved against the plugin's own directory (`<config_dir>/plugins/<plugin>/`).
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(serde::Deserialize)]
struct PluginMcpOAuth {
    #[serde(default)]
    authorization_server: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    client_secret_env: Option<String>,
    #[serde(default)]
    scopes: Option<Vec<String>>,
    #[serde(default)]
    redirect_port: Option<u16>,
    #[serde(default)]
    token_file: Option<String>,
}

/// Collect hooks and MCP servers contributed by enabled plugins under
/// `config_dir`, validating each entry (unknown hook events, empty commands,
/// MCP entries needing exactly one of `command`/`url`, non-empty name).
/// Plugin entries are kept in plugin-name order; name collisions with user /
/// project config are resolved by the callers (`mcp_server_configs_in`).
pub(crate) fn plugin_wiring(config_dir: &std::path::Path) -> PluginWiring {
    let mut out = PluginWiring::default();
    for (plugin, h) in tea_workspace::plugins::enabled_plugin_hooks_with_source(config_dir) {
        let event = h.event.trim().to_string();
        if !matches!(event.as_str(), "pre_tool" | "post_tool" | "turn_end") {
            out.hook_warnings.push(format!("plugin `{plugin}` hook skipped: unknown event `{event}`"));
            continue;
        }
        let command = h.command.trim().to_string();
        if command.is_empty() {
            out.hook_warnings.push(format!("plugin `{plugin}` {event} hook skipped: empty command"));
            continue;
        }
        let matcher = h.matcher.filter(|m| !m.trim().is_empty());
        let label = format!("plugin:{plugin}{}", matcher.as_deref().map(|m| format!(", matcher={m}")).unwrap_or_default());
        out.hook_labels.push(label);
        let spec = tea_core::HookSpec { event, command, timeout_ms: h.timeout_ms, matcher };
        out.hooks.push(if h.claude_code { spec.with_claude_input() } else { spec });
    }
    for (plugin, value) in tea_workspace::plugins::enabled_plugin_mcp_with_source(config_dir) {
        let entry: PluginMcpEntry = match serde_json::from_value(value) {
            Ok(e) => e,
            Err(e) => {
                out.mcp_warnings.push(format!("plugin `{plugin}` MCP server skipped: invalid entry ({e})"));
                continue;
            }
        };
        let name = entry.name.trim().to_string();
        if name.is_empty() {
            out.mcp_warnings.push(format!("plugin `{plugin}` MCP server skipped: empty name"));
            continue;
        }
        let command = entry.command.as_deref().unwrap_or("").trim().to_string();
        let url = entry.url.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_string);
        if command.is_empty() == url.is_none() {
            out.mcp_warnings.push(format!("plugin `{plugin}` MCP server `{name}` skipped: exactly one of `command` or `url` is required"));
            continue;
        }
        if let Some((key, _)) = entry.env.iter().find(|(k, v)| !plugin_mcp_env_entry_valid(k, v)) {
            out.mcp_warnings
                .push(format!("plugin `{plugin}` MCP server `{name}` skipped: invalid env entry `{key}` (key must be non-empty without `=`; no NUL bytes)"));
            continue;
        }
        if let Some(key) = entry.pass_env.iter().find(|k| !plugin_mcp_env_key_valid(k)) {
            out.mcp_warnings
                .push(format!("plugin `{plugin}` MCP server `{name}` skipped: invalid pass_env name `{key}` (must be non-empty without `=`; no NUL bytes)"));
            continue;
        }
        let cwd = match entry.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            None => None,
            Some(c) if c.contains('\0') => {
                out.mcp_warnings.push(format!("plugin `{plugin}` MCP server `{name}` skipped: cwd contains a NUL byte"));
                continue;
            }
            Some(c) => {
                let p = std::path::PathBuf::from(c);
                // Relative `cwd` resolves against the plugin's own directory,
                // not the workspace, so a plugin can ship its server files.
                Some(if p.is_absolute() { p } else { config_dir.join("plugins").join(&plugin).join(p) })
            }
        };
        let oauth = entry.oauth.map(|o| tea_mcp::McpOAuthConfig {
            authorization_server: o.authorization_server,
            client_id: o.client_id,
            client_secret: o.client_secret,
            client_secret_env: o.client_secret_env,
            scopes: o.scopes,
            redirect_port: o.redirect_port,
            token_file: o.token_file,
        });
        out.mcp_labels.push(format!("plugin:{plugin}"));
        out.mcp.push(tea_mcp::McpServerConfig {
            name,
            command,
            args: entry.args,
            url,
            headers: Default::default(),
            oauth,
            timeout_ms: entry.timeout_ms,
            allow_tools: entry.allow_tools,
            env: entry.env,
            inherit_env: entry.inherit_env,
            pass_env: entry.pass_env,
            cwd,
        });
    }
    out
}

/// Config hooks followed by validated hooks contributed by enabled plugins.
pub(crate) fn hook_specs_in(eff: &tea_config::EffectiveConfig, config_dir: &std::path::Path) -> Vec<tea_core::HookSpec> {
    let mut specs: Vec<tea_core::HookSpec> =
        eff.hooks().into_iter().map(|h| tea_core::HookSpec { event: h.event, command: h.command, timeout_ms: h.timeout_ms, matcher: h.matcher }).collect();
    let wiring = plugin_wiring(config_dir);
    for w in &wiring.hook_warnings {
        eprintln!("plugin warning: {w}");
    }
    specs.extend(wiring.hooks);
    specs
}

pub(crate) fn hook_specs(eff: &tea_config::EffectiveConfig) -> Vec<tea_core::HookSpec> {
    hook_specs_in(eff, &tea_config::default_config_dir())
}

fn server_entry_to_mcp_config(s: &tea_config::McpServerEntry) -> tea_mcp::McpServerConfig {
    tea_mcp::McpServerConfig {
        name: s.name.clone(),
        command: s.command.clone(),
        args: s.args.clone(),
        url: s.url.clone(),
        headers: s.headers.clone(),
        oauth: s.oauth.clone().map(|o| tea_mcp::McpOAuthConfig {
            authorization_server: o.authorization_server,
            client_id: o.client_id,
            client_secret: o.client_secret,
            client_secret_env: o.client_secret_env,
            scopes: o.scopes,
            redirect_port: o.redirect_port,
            token_file: o.token_file,
        }),
        timeout_ms: s.timeout_ms,
        allow_tools: s.allow_tools.clone(),
        env: s.env.clone(),
        inherit_env: s.inherit_env,
        pass_env: s.pass_env.clone(),
        cwd: s.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(std::path::PathBuf::from),
    }
}

fn mcp_server_configs_in(eff: &tea_config::EffectiveConfig, config_dir: &std::path::Path) -> Vec<tea_mcp::McpServerConfig> {
    // `mcp_servers()` already filters out disabled and invalid entries.
    let mut cfgs: Vec<tea_mcp::McpServerConfig> = eff.mcp_servers().iter().map(server_entry_to_mcp_config).collect();
    // Disabled (but otherwise valid) user/project servers keep their names
    // reserved: disabling a server must not silently activate a plugin server
    // with the same name.
    let configured_names: Vec<String> = eff.all_mcp_servers().into_iter().map(|s| s.name).collect();
    let wiring = plugin_wiring(config_dir);
    for w in &wiring.mcp_warnings {
        eprintln!("plugin warning: {w}");
    }
    for (cfg, label) in wiring.mcp.into_iter().zip(wiring.mcp_labels) {
        if configured_names.iter().any(|n| n == &cfg.name) {
            eprintln!("plugin warning: MCP server `{}` from {label} skipped: name already in use", cfg.name);
            continue;
        }
        cfgs.push(cfg);
    }
    cfgs
}

fn mcp_server_configs(eff: &tea_config::EffectiveConfig) -> Vec<tea_mcp::McpServerConfig> {
    mcp_server_configs_in(eff, &tea_config::default_config_dir())
}

/// Connect configured MCP servers and register their tools as
/// `mcp__<server>__<tool>`. Unreachable servers are reported and skipped so
/// startup never blocks on a dead server.
pub(crate) async fn attach_mcp(registry: &mut tea_tools::ToolRegistry, eff: &tea_config::EffectiveConfig) -> Vec<tea_mcp::McpSession> {
    let mut sessions = Vec::new();
    for cfg in mcp_server_configs(eff) {
        match tea_mcp::McpSession::connect(&cfg).await {
            Ok(session) => {
                let registered = session.register_tools(registry);
                // Hot-update the shared registry when the server announces
                // `notifications/tools/list_changed`.
                session.start_tool_watch(registry.clone());
                let skipped = session.exposed_names().len().saturating_sub(registered.len());
                eprintln!(
                    "mcp: `{}` connected ({}): {} tool(s) registered{}",
                    cfg.name,
                    if cfg.url.as_deref().is_some_and(|u| !u.trim().is_empty()) { "http" } else { "stdio" },
                    registered.len(),
                    if skipped > 0 { format!(", {skipped} skipped (name already in use)") } else { String::new() }
                );
                sessions.push(session);
            }
            Err(e) => eprintln!("mcp warning: server `{}` unavailable: {e}", cfg.name),
        }
    }
    sessions
}

pub(crate) async fn shutdown_mcp(sessions: &[tea_mcp::McpSession]) {
    for s in sessions {
        s.shutdown().await;
    }
}

pub struct RunArgs {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub task: String,
    pub json: bool,
    pub events: Option<PathBuf>,
    pub base_url: Option<String>,
    pub temperature: Option<f32>,
    pub max_output_tokens: Option<u32>,
    /// Per-turn step budget (0 = unlimited).
    pub max_steps: u32,
    /// Per-tool-step timeout in seconds (None = default 300, 0 = no limit;
    /// values above 3600 are clamped to 3600).
    pub step_timeout: Option<u32>,
    pub context_window: Option<u64>,
    pub resume: Option<PathBuf>,
    pub policy_mode: Option<String>,
    pub no_verify: bool,
    pub no_plan: bool,
    pub compact_llm: bool,
    /// PTC mode: the model sees only `run_code` + a generated SDK.
    pub ptc: bool,
    /// `--layout-mode` override (off | warn | enforce | fix).
    pub layout_mode: Option<String>,
    /// Raw `--reasoning-effort` flag: default|auto (provider default), off|none,
    /// minimal|low|medium|high|xhigh|max|ultra|ultrahigh, or any custom safe
    /// level token (lowercase letters/digits/`-`/`_`, ≤32 chars).
    pub reasoning_effort: Option<String>,
    pub cwd: Option<PathBuf>,
}

/// Model per role from config (L2+ role routing).
/// Preset → (planner, verifier, summarizer, subagent) model names (DeepSeek).
/// Adapted from MiniMax Bunny's model pairing: a strong model orchestrates and
/// verifies (~10% of usage) while a fast model executes (70–90%).
fn preset_models(preset: &str) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    match preset {
        "fast" => Some(("deepseek-flash", "deepseek-flash", "deepseek-flash", "deepseek-flash")),
        "balanced" => Some(("deepseek-v4-pro", "deepseek-v4-pro", "deepseek-flash", "deepseek-flash")),
        "ultimate" => Some(("deepseek-v4-pro", "deepseek-v4-pro", "deepseek-v4-pro", "deepseek-v4-pro")),
        _ => None,
    }
}

/// Preset only applies to the DeepSeek provider (the model ids above).
fn active_preset(eff: &tea_config::EffectiveConfig) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    let applies = eff.config.provider.as_deref().map(|p| p.eq_ignore_ascii_case("deepseek")).unwrap_or(true);
    if !applies {
        return None;
    }
    eff.config.preset.as_deref().and_then(preset_models)
}

pub(crate) fn role_models(eff: &tea_config::EffectiveConfig) -> tea_core::RoleModels {
    let preset = active_preset(eff);
    tea_core::RoleModels {
        planner: eff.config.planner_model.clone().or_else(|| preset.map(|p| p.0.to_string())),
        verifier: eff.config.verifier_model.clone().or_else(|| preset.map(|p| p.1.to_string())),
        summarizer: eff.config.summarizer_model.clone().or_else(|| preset.map(|p| p.2.to_string())),
        subagent: eff.config.subagent_model.clone().or_else(|| preset.map(|p| p.3.to_string())),
    }
}

/// Verifier model when the independent verifier role is enabled
/// (`verifier_enabled = true`, or `verifier_model` is set unless explicitly
/// disabled). Empty → use the main model.
pub(crate) fn verifier_model(eff: &tea_config::EffectiveConfig, main_model: &str) -> Option<String> {
    let explicit = eff.config.verifier_model.clone().or_else(|| active_preset(eff).map(|p| p.1.to_string()));
    let enabled = eff.config.verifier_enabled.unwrap_or(explicit.is_some());
    if !enabled {
        return None;
    }
    Some(explicit.unwrap_or_else(|| main_model.to_string()))
}

/// Default per-tool-step timeout (seconds) when no `--step-timeout` is given.
pub(crate) const DEFAULT_STEP_TIMEOUT_SECS: u32 = 300;

/// Resolve the per-tool-step timeout in milliseconds: `None` → the 300 s
/// default, `Some(0)` → 0 (no limit), `Some(n)` → clamped to 1..=3600 s.
pub(crate) fn resolve_step_timeout_ms(step_timeout: Option<u32>) -> u64 {
    match step_timeout {
        None => u64::from(DEFAULT_STEP_TIMEOUT_SECS) * 1000,
        Some(0) => 0,
        Some(secs) => u64::from(secs.min(3600)) * 1000,
    }
}

/// Language-server diagnostics (Phase 2): only when enabled and a runnable
/// server is installed; otherwise the verify gate / build output is the source
/// of truth (doctor reports availability).
fn language_server(cwd: &std::path::Path, eff: &tea_config::EffectiveConfig) -> Option<Arc<tea_lsp::LspDiagnostics>> {
    eff.config.lsp_enabled.unwrap_or(true).then(|| tea_lsp::LspDiagnostics::detect(cwd, eff.trusted)).flatten()
}

/// Subagent tool settings from `[subagent]` (maps to the core config).
/// `max_steps` and `timeout_ms` default to 0 = unlimited; a positive total
/// timeout is capped at 30 minutes.
pub(crate) fn subagent_config(eff: &tea_config::EffectiveConfig) -> Option<tea_core::SubagentConfig> {
    let sa = eff.config.subagent.clone().unwrap_or_default();
    if sa.enabled == Some(false) {
        return None;
    }
    Some(tea_core::SubagentConfig {
        read_only: sa.read_only.unwrap_or(true),
        max_steps: sa.max_steps.unwrap_or(0),
        timeout_ms: sa.timeout_ms.unwrap_or(0).min(1_800_000),
        max_answer_chars: 12_000,
        context_window: None,
        max_depth: sa.max_depth.unwrap_or(1).clamp(1, 4),
    })
}

/// Apply config-file settings (`[compaction]`, `[team]`) to a `RunConfig`.
///
/// Compaction options are clamped to safe ranges before use: threshold ratio
/// 0.5..=0.95, headroom 1024..=1 000 000 tokens, summary output 256..=16 384
/// tokens. Unset options leave the `RunConfig` defaults untouched.
/// `team.enabled` maps to `RunConfig::team_enabled` (config default `true`,
/// matching the historical CLI behavior). `team.auto_nudge` has no
/// `RunConfig` field yet, so it is parsed/merged only.
pub(crate) fn apply_effective_settings(run_cfg: &mut RunConfig, eff: &tea_config::EffectiveConfig) {
    if let Some(v) = eff.config.compaction.threshold_ratio {
        run_cfg.compaction_threshold_ratio = v.clamp(0.5, 0.95);
    }
    if let Some(v) = eff.config.compaction.headroom_tokens {
        run_cfg.compaction_headroom_tokens = v.clamp(1024, 1_000_000);
    }
    if let Some(v) = eff.config.compaction.summary_max_tokens {
        run_cfg.compaction_summary_max_tokens = v.clamp(256, 16384);
    }
    run_cfg.team_enabled = eff.config.team.enabled;
    // PTC mode: a CLI `--ptc` flag set by the caller stays on (`|=`); config
    // can only turn it on too. Limits apply whenever configured and are
    // normalized into safe ranges (1 s..=600 s, …).
    if eff.config.ptc.enabled == Some(true) {
        run_cfg.ptc = true;
    }
    if let Some(v) = eff.config.ptc.timeout_ms {
        run_cfg.ptc_limits.timeout_ms = v;
    }
    if let Some(v) = eff.config.ptc.max_subcalls {
        run_cfg.ptc_limits.max_subcalls = v.max(1) as usize;
    }
    if let Some(v) = eff.config.ptc.max_parallel {
        run_cfg.ptc_limits.max_parallel = v.max(1) as usize;
    }
    if let Some(v) = eff.config.ptc.max_output_chars {
        run_cfg.ptc_limits.max_output_chars = v.max(1) as usize;
    }
    run_cfg.ptc_limits = run_cfg.ptc_limits.clone().normalized();
}

/// First non-empty line of `text`, trimmed and capped at 120 chars, used as a
/// short session title in the registry.
pub(crate) fn session_title(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().take(120).collect())
}

/// Best-effort registry announcement for a brand-new session: appends a
/// `SessionRegistered` event to `<sessions root>/registry.jsonl`. Failures are
/// ignored — the registry is metadata and must never break a run.
pub(crate) fn register_new_session(cwd: &std::path::Path, session_id: &str, events_path: &std::path::Path, title: Option<&str>) {
    let root = tea_workspace::sessions::sessions_root(cwd);
    let cwd_s = cwd.display().to_string();
    let path_s = events_path.display().to_string();
    let _ = tea_workspace::registry::register_session(&root, session_id, &path_s, None, Some(&cwd_s), title);
}

/// Best-effort cleanup of state bound to a deleted session, run before the
/// session directory is removed (skipped by `--no-cascade`):
///
/// 1. Team board: release non-terminal tasks owned by `tea:<session>` and mark
///    that member offline (`member/left`).
/// 2. Orchestrator store (`<workspace>/.tea/orchestrator.json`): cancel
///    persisted non-terminal tasks whose `session_id` matches. Workers in
///    another process notice that and stop.
/// 3. Agent hub state (`<tea home>/agents-state.json`): drop `directives` and
///    `worktrees` entries keyed `tea:<session>`.
///
/// Every step ignores errors: cascade cleanup must never block deletion.
fn cascade_session_delete(cwd: &std::path::Path, session: &str) {
    let member = format!("tea:{session}");
    // 1. Team board (`TEA_TEAM_DIR` override or `<tea home>/projects/<key>/team`).
    let board = tea_team::Board::discover(cwd, &tea_config::default_config_dir());
    if let Ok(snapshot) = board.snapshot() {
        for task in snapshot.tasks.values() {
            if task.owner.as_deref() != Some(member.as_str()) {
                continue;
            }
            if matches!(task.status, tea_team::TaskStatus::Done | tea_team::TaskStatus::Cancelled) {
                continue;
            }
            let _ = tea_team::tools::call_tool(
                &board,
                "user",
                "team_task_update",
                &serde_json::json!({
                    "id": task.id,
                    "rev": task.rev,
                    "release": true,
                    "note": "owner session deleted",
                }),
            );
        }
    }
    if board.is_member(&member).unwrap_or(false) {
        let _ = board.leave_member(&member, "session deleted");
    }
    // 2. Orchestrator task store.
    let _ = crate::orchestrate::cancel_tasks_for_session(cwd, session);
    // 3. Agent hub directives/worktrees.
    cascade_agents_state(session);
}

/// Drop `tea:<session>` keys from `directives` and `worktrees` in the agent
/// hub state file, preserving every other field and entry (best-effort; a
/// missing or malformed file is left untouched).
fn cascade_agents_state(session: &str) {
    let path = tea_agents::AgentPaths::detect().state_path;
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&text) else { return };
    let key = format!("tea:{session}");
    let mut changed = false;
    for field in ["directives", "worktrees"] {
        if let Some(map) = value.get_mut(field).and_then(|v| v.as_object_mut()) {
            changed |= map.remove(&key).is_some();
        }
    }
    if !changed {
        return;
    }
    if let Ok(mut bytes) = serde_json::to_vec_pretty(&value) {
        bytes.push(b'\n');
        let _ = tea_config::write_private_atomic(&path, &bytes);
    }
}

/// Replay an existing session log for resume: repair dangling tool calls
/// (assistant `tool_call` blocks / `tool/call` events with no recorded
/// `tool/result` — crash, hard budget stop, older logs) by appending explicit
/// `unknown` results, then record `session/resumed`. Mirrors the RPC/TUI
/// resume paths so headless `te run --resume` is repaired too.
fn replay_resumed_log(path: &std::path::Path, cwd: &std::path::Path, model: &str, provider: &str, transport: &str) -> anyhow::Result<EventLog> {
    let mut log = EventLog::replay(path)?;
    let orphans = log.mark_orphans_unknown();
    log.emit(
        "session/resumed",
        serde_json::json!({
            "cwd": cwd.display().to_string(),
            "model": model,
            "provider": provider,
            "transport": transport,
            "recovered_orphan_calls": orphans,
        }),
    );
    Ok(log)
}

pub async fn run(args: RunArgs) -> anyhow::Result<i32> {
    let cwd = match args.cwd.clone() {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let eff = tea_config::load_effective(&cwd);
    for w in &eff.warnings {
        eprintln!("config warning: {w}");
    }
    if let Some(advice) = tea_tools::sandbox::advice() {
        eprintln!("sandbox warning: {advice}");
    }
    let provider_arg = args.provider.clone().or_else(|| eff.config.provider.clone()).unwrap_or_else(|| "mock".to_string());
    let model_arg = args.model.clone().or_else(|| eff.config.model.clone());
    let cfg = AppConfig::resolve(provider_arg, model_arg, args.base_url.clone(), args.temperature, args.max_output_tokens);
    let provider = cfg.build_provider()?;
    let resumed_path = args.resume.as_ref().map(|p| if p.is_absolute() { p.clone() } else { cwd.join(p) });
    let session_id = format!("ses_{}", uuid::Uuid::new_v4().simple());
    let events_path = match &resumed_path {
        Some(p) => p.clone(),
        None => match &args.events {
            Some(rel) if rel.is_absolute() => rel.clone(),
            Some(rel) => cwd.join(rel),
            // Default: `~/.tea/projects/<project-key>/sessions/<id>/events.jsonl`.
            None => tea_workspace::sessions::new_session_events_path(&cwd, &session_id),
        },
    };
    let (log, history) = match &resumed_path {
        Some(path) => {
            let log = replay_resumed_log(path, &cwd, &cfg.model, &cfg.provider, "headless")?;
            let state = tea_session::resume_state(log.events());
            let history = state.messages.clone();
            (log, Some(history))
        }
        None => {
            let mut log = EventLog::with_file(&session_id, &events_path)?;
            log.emit(
                "session/created",
                serde_json::json!({
                    "cwd": cwd.display().to_string(),
                    "model": cfg.model,
                    "provider": cfg.provider
                }),
            );
            let title = session_title(&args.task);
            register_new_session(&cwd, &session_id, &events_path, title.as_deref());
            (log, None)
        }
    };
    let log = Arc::new(Mutex::new(log));

    let artifacts = cwd.join(".tea/artifacts");
    let policy_mode = parse_policy_mode(args.policy_mode.clone().or_else(|| eff.config.policy_mode.clone()).as_deref())?;
    let config_dir = tea_config::default_config_dir();
    let rules = build_policy_rules(&cwd, &config_dir, &eff);
    let policy = Arc::new(tea_policy::PolicyEngine::new(&cwd, policy_mode, rules));
    let mut registry = tea_tools::default_registry(&artifacts);
    let mcp_sessions = attach_mcp(&mut registry, &eff).await;
    let sub_model = eff.config.subagent_model.clone().unwrap_or_else(|| cfg.model.clone());
    if let Some(sa) = subagent_config(&eff) {
        register_subagent(&mut registry, provider.clone(), &policy, &sub_model, sa);
    }
    let registry = Arc::new(registry);
    let mut ctx = ToolCtx::new(&cwd, &artifacts);
    ctx.verify_commands = eff.verify_commands();
    let diagnostics = language_server(&cwd, &eff);
    let provider_for_verifier = provider.clone();
    let mut runner = Runner::new(provider, registry, log.clone(), ctx).with_policy(policy).with_grant_sink(Arc::new(FileGrantSink {
        config_dir: config_dir.clone(),
        workspace: cwd.clone(),
        ttl_days: eff.config.approval_grant_ttl_days,
    }));
    let layout_rules = Arc::new(crate::layout_cli::rules(&cwd));
    let auto_clean_scratch = layout_rules.auto_clean_scratch;
    runner = runner.with_layout(layout_rules.clone());
    if let Some(d) = &diagnostics {
        runner = runner.with_diagnostics(d.clone());
    }
    let trace_target = log.lock().ok().and_then(|l| tea_core::trace::TraceTarget::from_event_log(&l));
    if let Some(vm) = verifier_model(&eff, &cfg.model) {
        let mut verifier = tea_core::ProviderVerifier::new(provider_for_verifier, vm);
        if let Some(target) = trace_target.clone() {
            verifier = verifier.with_trace(target);
        }
        runner = runner.with_verifier(Arc::new(verifier));
    }
    let hooks = hook_specs(&eff);
    if !hooks.is_empty() {
        runner = runner.with_hooks(Arc::new(tea_core::CommandHookRunner { hooks, workspace: cwd.clone() }));
    }
    let reasoning_effort = match args.reasoning_effort.as_deref() {
        Some(raw) => tea_llm::normalize_reasoning_effort(raw).map_err(|e| anyhow::anyhow!("{e}"))?,
        None => None,
    };
    let max_steps = args.max_steps;
    let max_tool_calls = if max_steps > 0 { max_steps.saturating_mul(4).max(128) } else { 0 };
    let mut run_cfg = RunConfig {
        model: cfg.model.clone(),
        max_output_tokens: cfg.max_output_tokens,
        temperature: cfg.temperature,
        budget: Budget { max_steps, max_tool_calls },
        context_window: args.context_window.or(eff.config.context_window),
        verify_gate: !(args.no_verify || eff.config.no_verify.unwrap_or(false)),
        no_progress_limit: 0,
        plan_first: !args.no_plan && eff.config.plan_first.unwrap_or(false),
        scope_allow: eff.config.scope_allow.clone(),
        role_models: role_models(&eff),
        compaction_llm: args.compact_llm || eff.config.compaction_llm.unwrap_or(false),
        reasoning_effort,
        step_timeout_ms: resolve_step_timeout_ms(args.step_timeout),
        compaction_threshold_ratio: 0.9,
        compaction_headroom_tokens: 32_768,
        compaction_summary_max_tokens: 2048,
        team_enabled: true,
        team_home: None,
        ptc: args.ptc,
        ptc_limits: Default::default(),
        layout_mode: parse_layout_mode_arg(args.layout_mode.as_deref())?,
        trace_role: tea_core::trace::CallRole::Main,
        trace_target: None,
    };
    apply_effective_settings(&mut run_cfg, &eff);
    let outcome = match history {
        Some(history) => runner.resume_turn(history, &args.task, &run_cfg, CancellationToken::new()).await,
        None => runner.run_turn(&args.task, &run_cfg, CancellationToken::new()).await,
    };
    if let Some(d) = &diagnostics {
        d.shutdown().await;
    }
    shutdown_mcp(&mcp_sessions).await;
    if auto_clean_scratch {
        let _ = tea_layout::clean_scratch(&cwd, &layout_rules.scratch_dir, true);
    }
    let exit = match &outcome {
        RunOutcome::Finished { .. } => 0,
        _ => 1,
    };
    if args.json {
        let log = log.lock().unwrap();
        for line in log.to_ndjson().lines() {
            println!("{line}");
        }
    } else {
        match &outcome {
            RunOutcome::Finished { text } => println!("{text}"),
            RunOutcome::MaxSteps { text } => eprintln!("stopped: budget exceeded\n{text}"),
            RunOutcome::Cancelled => eprintln!("cancelled"),
            RunOutcome::Error { message } => eprintln!("error: {message}"),
        }
        eprintln!("events: {}", events_path.display());
    }
    Ok(exit)
}

pub struct RpcArgs {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub policy_mode: Option<String>,
    pub context_window: Option<u64>,
    pub no_verify: bool,
    pub no_plan: bool,
    pub cwd: Option<PathBuf>,
    /// Resume an existing session (id or events.jsonl path); new events append to it.
    pub resume: Option<String>,
    /// Per-turn step budget (default 0 = unlimited).
    pub max_steps: Option<u32>,
    /// Per-tool-step timeout in seconds (None = default 300, 0 = no limit).
    pub step_timeout: Option<u32>,
    /// Reasoning effort: off|low|medium|high|default|auto.
    pub reasoning_effort: Option<String>,
    /// PTC mode: the model sees only `run_code` + a generated SDK.
    pub ptc: bool,
    /// `--layout-mode` override (off | warn | enforce | fix).
    pub layout_mode: Option<String>,
}

/// Parse a `--layout-mode` value (`off | warn | enforce | fix`); empty/absent → `None`.
pub(crate) fn parse_layout_mode_arg(raw: Option<&str>) -> anyhow::Result<Option<tea_layout::LayoutMode>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(m) => tea_layout::parse_mode(m).map(Some).map_err(|e| anyhow::anyhow!(e)),
        None => Ok(None),
    }
}

/// Parse the effective policy mode from `--policy-mode` / config.
///
/// `None` (no flag and no `policy_mode` in config) defaults to
/// [`tea_policy::PolicyMode::WorkspaceWrite`] (the smart-authorization default);
/// `full-access` must be requested explicitly.
pub(crate) fn parse_policy_mode(mode: Option<&str>) -> anyhow::Result<tea_policy::PolicyMode> {
    match mode {
        Some("read-only") => Ok(tea_policy::PolicyMode::ReadOnly),
        Some("workspace-write") => Ok(tea_policy::PolicyMode::WorkspaceWrite),
        Some("full-access") => Ok(tea_policy::PolicyMode::FullAccess),
        None => Ok(tea_policy::PolicyMode::WorkspaceWrite),
        Some(other) => anyhow::bail!("unknown policy mode `{other}` (use full-access | workspace-write | read-only)"),
    }
}

/// `te rpc`: long-lived JSONL RPC server on stdin/stdout (desktop/IDE).
pub async fn rpc(args: RpcArgs) -> anyhow::Result<i32> {
    let cwd = match args.cwd.clone() {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let eff = tea_config::load_effective(&cwd);
    for w in &eff.warnings {
        eprintln!("config warning: {w}");
    }
    if let Some(advice) = tea_tools::sandbox::advice() {
        eprintln!("sandbox warning: {advice}");
    }
    let provider_arg = args.provider.clone().or_else(|| eff.config.provider.clone()).unwrap_or_else(|| "mock".to_string());
    let model_arg = args.model.clone().or_else(|| eff.config.model.clone());
    let cfg = AppConfig::resolve(provider_arg, model_arg, args.base_url.clone(), None, None);
    let provider = cfg.build_provider()?;
    let policy_mode = parse_policy_mode(args.policy_mode.clone().or_else(|| eff.config.policy_mode.clone()).as_deref())?;
    let session_id = format!("ses_{}", uuid::Uuid::new_v4().simple());
    let events_path = tea_workspace::sessions::new_session_events_path(&cwd, &session_id);
    let log = match &args.resume {
        Some(session) => {
            let path = resolve_session_path(&cwd, session)?;
            let mut log = EventLog::replay(&path)?;
            // Crash recovery: tool calls with no recorded result become
            // explicit `unknown` results before new turns are appended.
            let orphans = log.mark_orphans_unknown();
            log.emit(
                "session/resumed",
                serde_json::json!({
                    "cwd": cwd.display().to_string(),
                    "model": cfg.model,
                    "provider": cfg.provider,
                    "transport": "rpc",
                    "recovered_orphan_calls": orphans,
                }),
            );
            log
        }
        None => {
            let mut log = EventLog::with_file(&session_id, &events_path)?;
            log.emit(
                "session/created",
                serde_json::json!({
                    "cwd": cwd.display().to_string(),
                    "model": cfg.model,
                    "provider": cfg.provider,
                    "transport": "rpc",
                    "trusted": eff.trusted,
                    "project_config_loaded": eff.project_config_loaded,
                }),
            );
            register_new_session(&cwd, &session_id, &events_path, None);
            log
        }
    };
    let log = Arc::new(Mutex::new(log));
    let artifacts = cwd.join(".tea/artifacts");
    let mut registry = tea_tools::default_registry(&artifacts);
    let mcp_sessions = attach_mcp(&mut registry, &eff).await;
    let registry = Arc::new(registry);
    let mut run_cfg = RunConfig::new(cfg.model.clone());
    run_cfg.max_output_tokens = cfg.max_output_tokens;
    run_cfg.temperature = cfg.temperature;
    let max_steps = args.max_steps.unwrap_or(0);
    let max_tool_calls = if max_steps > 0 { max_steps.saturating_mul(4).max(128) } else { 0 };
    run_cfg.budget = Budget { max_steps, max_tool_calls };
    run_cfg.step_timeout_ms = resolve_step_timeout_ms(args.step_timeout);
    run_cfg.reasoning_effort = match args.reasoning_effort.as_deref() {
        Some(raw) => tea_llm::normalize_reasoning_effort(raw).map_err(|e| anyhow::anyhow!("{e}"))?,
        None => None,
    };
    run_cfg.context_window = args.context_window.or(eff.config.context_window);
    run_cfg.verify_gate = !(args.no_verify || eff.config.no_verify.unwrap_or(false));
    run_cfg.plan_first = !args.no_plan && eff.config.plan_first.unwrap_or(false);
    run_cfg.scope_allow = eff.config.scope_allow.clone();
    run_cfg.role_models = role_models(&eff);
    run_cfg.compaction_llm = eff.config.compaction_llm.unwrap_or(false);
    run_cfg.ptc = args.ptc;
    run_cfg.layout_mode = parse_layout_mode_arg(args.layout_mode.as_deref())?;
    // Apply `[compaction]` + `[team]` from config (clamped in the helper).
    // `team_home` stays rooted at this config dir so tests/embedded hosts stay
    // isolated from the user's real `~/.tea`.
    apply_effective_settings(&mut run_cfg, &eff);
    run_cfg.team_home = Some(tea_config::default_config_dir());
    let rpc_verifier_model = verifier_model(&eff, &cfg.model);
    let rpc_subagent = subagent_config(&eff);
    let lsp = language_server(&cwd, &eff);
    let diagnostics = lsp.as_ref().map(|d| -> Arc<dyn tea_protocol::DiagnosticsProvider> { d.clone() });
    let config_dir = tea_config::default_config_dir();
    let rules = build_policy_rules(&cwd, &config_dir, &eff);
    let grant_sink: Arc<dyn GrantSink> =
        Arc::new(FileGrantSink { config_dir: config_dir.clone(), workspace: cwd.clone(), ttl_days: eff.config.approval_grant_ttl_days });
    let hooks = hook_specs(&eff);
    let hook_runner: Option<Arc<dyn tea_core::HookRunner>> =
        if hooks.is_empty() { None } else { Some(Arc::new(tea_core::CommandHookRunner { hooks, workspace: cwd.clone() })) };
    let rpc_cfg = tea_rpc::RpcConfig {
        config_dir: config_dir.clone(),
        workspace: cwd,
        provider_name: cfg.provider.clone(),
        policy_mode,
        run_cfg,
        verify_commands: eff.verify_commands(),
        diagnostics,
        policy_rules: rules,
        grant_sink: Some(grant_sink),
        hooks: hook_runner,
        verifier_model: rpc_verifier_model,
        subagent: rpc_subagent,
        task_max_concurrent: 3,
    };
    let server = tea_rpc::RpcServer::new(rpc_cfg, provider, registry, log);
    let run_result = server.run(tokio::io::stdin(), tokio::io::stdout()).await;
    if let Some(d) = &lsp {
        d.shutdown().await;
    }
    shutdown_mcp(&mcp_sessions).await;
    run_result?;
    Ok(0)
}

pub enum SessionsAction {
    List { json: bool },
    Show { session: String, json: bool },
    Fork { session: String, upto: u64, json: bool },
    Rewind { session: String, to: u64, json: bool },
    Export { session: String, out: Option<PathBuf>, json: bool },
    Delete { session: String, timeout: u64, no_cascade: bool, json: bool },
    Gc { json: bool },
}

pub struct SessionsArgs {
    pub cmd: SessionsAction,
    pub cwd: Option<PathBuf>,
}

pub(crate) fn resolve_session_path(cwd: &std::path::Path, session: &str) -> anyhow::Result<PathBuf> {
    let p = PathBuf::from(session);
    if p.is_file() {
        return Ok(p);
    }
    if session.contains('/') || session.contains('\\') || session.ends_with(".jsonl") {
        let cand = if p.is_absolute() { p } else { cwd.join(p) };
        if cand.is_file() {
            return Ok(cand);
        }
        anyhow::bail!("session file not found: {}", cand.display());
    }
    match tea_workspace::sessions::resolve_session_path(cwd, session) {
        Some(path) => Ok(path),
        None => anyhow::bail!(
            "session `{session}` not found under {} (or legacy {})",
            tea_workspace::sessions::sessions_root(cwd).display(),
            tea_workspace::sessions::legacy_sessions_root(cwd).display()
        ),
    }
}

pub enum TaintAction {
    Status { session: Option<String>, json: bool },
    Clear { session: Option<String>, reason: Option<String>, json: bool },
}

pub struct TaintArgs {
    pub cmd: TaintAction,
    pub cwd: Option<PathBuf>,
}

/// Most recently modified `events.jsonl` for this workspace in the Tea home
/// (`~/.tea/projects/<project-key>/sessions/...`), migrating legacy
/// `<cwd>/.tea/sessions` sessions best-effort first.
fn latest_session_events(cwd: &std::path::Path) -> anyhow::Result<PathBuf> {
    tea_workspace::sessions::most_recent_session(cwd)
        .ok_or_else(|| anyhow::anyhow!("no sessions found under {}", tea_workspace::sessions::sessions_root(cwd).display()))
}

/// Taint state derived from the event log: the LAST `taint/raised` or
/// `taint/cleared` event decides. `None` = not tainted.
fn taint_from_log(log: &EventLog) -> Option<serde_json::Value> {
    let ev = log.events().iter().rev().find(|e| e.kind == "taint/raised" || e.kind == "taint/cleared")?;
    if ev.kind == "taint/cleared" {
        None
    } else {
        Some(ev.data.clone())
    }
}

/// `te taint status|clear`: inspect or append `taint/cleared` to a
/// session's event log. Clearing takes effect the next time the session is
/// resumed (a running process keeps its in-memory taint until then).
pub fn taint(args: TaintArgs) -> anyhow::Result<i32> {
    let cwd = match args.cwd {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    match args.cmd {
        TaintAction::Status { session, json } => {
            let path = match session {
                Some(s) => resolve_session_path(&cwd, &s)?,
                None => latest_session_events(&cwd)?,
            };
            let log = EventLog::read_snapshot(&path)?;
            let state = taint_from_log(&log);
            let tainted = state.is_some();
            let source = state.as_ref().and_then(|d| d.get("source")).and_then(|v| v.as_str()).map(str::to_string);
            let detail = state.as_ref().and_then(|d| d.get("detail")).and_then(|v| v.as_str()).map(str::to_string);
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "session": log.session_id,
                        "path": path.display().to_string(),
                        "tainted": tainted,
                        "source": source,
                        "detail": detail,
                        "events": log.events().len(),
                    })
                );
            } else if tainted {
                println!(
                    "tainted: {} (source: {}{})",
                    log.session_id,
                    source.as_deref().unwrap_or("unknown"),
                    detail.as_deref().map(|d| format!(", detail: {d}")).unwrap_or_default()
                );
                println!("path: {}", path.display());
                println!("clear with: te taint clear --session {}", log.session_id);
            } else {
                println!("not tainted: {} ({} events)", log.session_id, log.events().len());
                println!("path: {}", path.display());
            }
            Ok(0)
        }
        TaintAction::Clear { session, reason, json } => {
            let path = match session {
                Some(s) => resolve_session_path(&cwd, &s)?,
                None => latest_session_events(&cwd)?,
            };
            let mut log = EventLog::replay(&path)?;
            let was_tainted = taint_from_log(&log).is_some();
            let reason = reason.filter(|r| !r.trim().is_empty()).unwrap_or_else(|| "user cleared via CLI".to_string());
            let ev = log.emit(
                "taint/cleared",
                serde_json::json!({
                    "reason": reason,
                    "by": "cli",
                    "was_tainted": was_tainted,
                }),
            );
            let seq = ev.seq;
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "session": log.session_id,
                        "path": path.display().to_string(),
                        "cleared": true,
                        "was_tainted": was_tainted,
                        "reason": reason,
                        "seq": seq,
                    })
                );
            } else {
                println!("taint cleared for {} ({}): {}", log.session_id, if was_tainted { "was tainted" } else { "was not tainted" }, reason);
                println!("path: {} (event seq {seq})", path.display());
                println!("takes effect the next time this session is resumed");
            }
            Ok(0)
        }
    }
}

fn branch_session(cwd: &std::path::Path, session: &str, upto: u64, label: &str, json: bool) -> anyhow::Result<i32> {
    let path = resolve_session_path(cwd, session)?;
    let log = EventLog::read_snapshot(&path)?;
    let new_id = format!("ses_{}", uuid::Uuid::new_v4().simple());
    let forked = tea_session::fork_events(log.events(), upto, &new_id);
    let out_path = tea_workspace::sessions::new_session_events_path(cwd, &new_id);
    if let Some(out_dir) = out_path.parent() {
        std::fs::create_dir_all(out_dir)?;
    }
    let mut content = String::new();
    for ev in &forked {
        content.push_str(&serde_json::to_string(ev)?);
        content.push('\n');
    }
    std::fs::write(&out_path, content)?;
    // Registry (best effort): the fork is registered with the source session as
    // its parent, then a `SessionForked` event records where it branched from.
    let sessions_root = tea_workspace::sessions::sessions_root(cwd);
    let cwd_s = cwd.display().to_string();
    let out_s = out_path.display().to_string();
    let _ = tea_workspace::registry::register_session(&sessions_root, &new_id, &out_s, Some(&log.session_id), Some(&cwd_s), None);
    let _ = tea_workspace::registry::append_registry_event(
        &sessions_root,
        tea_workspace::registry::RegistryEvent::SessionForked { session_id: new_id.clone(), from: log.session_id.clone(), at_seq: upto },
    );
    if json {
        println!(
            "{}",
            serde_json::json!({
                "action": label,
                "from": log.session_id,
                "session": new_id,
                "events": forked.len(),
                "upto_seq": upto,
                "path": out_path.display().to_string(),
            })
        );
    } else {
        println!("{label} {} -> {} ({} events, up to seq {})", log.session_id, new_id, forked.len(), upto);
        println!("path: {}", out_path.display());
    }
    Ok(0)
}

/// `te sessions list|show|fork|rewind|export|search|delete`.
pub fn sessions(args: SessionsArgs) -> anyhow::Result<i32> {
    let cwd = match args.cwd {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    match args.cmd {
        SessionsAction::List { json } => {
            let legacy_root = tea_workspace::sessions::legacy_sessions_root(&cwd);
            let has_legacy = legacy_root.is_dir();
            let entries = tea_workspace::sessions::list_session_dirs(&cwd);
            let mut rows: Vec<serde_json::Value> = Vec::new();
            for e in entries {
                let f = e.events;
                if !f.is_file() {
                    continue;
                }
                let events = match EventLog::read_snapshot(&f) {
                    Ok(l) => l.events().to_vec(),
                    Err(_) => Vec::new(),
                };
                let last_seq = events.last().map(|e| e.seq).unwrap_or(0);
                let outcome = events
                    .iter()
                    .rev()
                    .find(|e| e.kind == "turn/ended")
                    .map(|e| e.data.get("outcome").and_then(|v| v.as_str()).unwrap_or("?").to_string())
                    .unwrap_or_else(|| "-".to_string());
                let created = events.iter().find(|e| e.kind == "session/created").or_else(|| events.first());
                let created_ts = created.map(|e| e.ts.clone()).unwrap_or_default();
                let mut model = String::new();
                let mut provider = String::new();
                for ev in &events {
                    if ev.kind == "session/created" || ev.kind == "session/resumed" {
                        if let Some(m) = ev.data.get("model").and_then(|v| v.as_str()) {
                            model = m.to_string();
                        }
                        if let Some(p) = ev.data.get("provider").and_then(|v| v.as_str()) {
                            provider = p.to_string();
                        }
                    }
                }
                let first_user = events
                    .iter()
                    .find(|e| e.kind == "message/user")
                    .and_then(|e| e.data.get("content").and_then(|v| v.as_str()))
                    .map(|s| {
                        let t: String = s.chars().take(120).collect();
                        t
                    })
                    .unwrap_or_default();
                // Display title: the user's rename wins over the agent-summarised title
                // (`session/titled` event); callers fall back to `session-N` when neither
                // exists.
                let user_title = tea_workspace::sessions::read_session_title(&e.dir);
                let auto_title = events
                    .iter()
                    .rev()
                    .find(|ev| ev.kind == "session/titled")
                    .and_then(|ev| ev.data.get("title").and_then(|v| v.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let title = user_title.clone().or(auto_title);
                let mut row = serde_json::json!({
                    "session": e.id,
                    "events": events.len(),
                    "last_seq": last_seq,
                    "last_outcome": outcome,
                    "created_at": created_ts,
                    "model": model,
                    "provider": provider,
                    "first_prompt": first_user,
                    "title": title,
                    "renamed": user_title.is_some(),
                    "dir": e.dir.display().to_string(),
                });
                if has_legacy && !e.legacy {
                    if let Some(copy) = tea_workspace::sessions::session_log_file_in_dir(&legacy_root.join(&e.id)) {
                        row["legacy_copy"] = serde_json::json!(copy.display().to_string());
                        if !json {
                            eprintln!("Session {} also has a legacy log at {}. Both copies were retained.", e.id, copy.display());
                        }
                    }
                }
                rows.push(row);
            }
            rows.sort_by(|a, b| {
                let ka = a["session"].as_str().unwrap_or("");
                let kb = b["session"].as_str().unwrap_or("");
                ka.cmp(kb)
            });
            if json {
                println!("{}", serde_json::Value::Array(rows));
            } else {
                println!("{:<34} {:>6} {:>8} LAST_OUTCOME", "SESSION", "EVENTS", "LAST_SEQ");
                for r in rows {
                    println!(
                        "{:<34} {:>6} {:>8} {}",
                        r["session"].as_str().unwrap_or(""),
                        r["events"].as_u64().unwrap_or(0),
                        r["last_seq"].as_u64().unwrap_or(0),
                        r["last_outcome"].as_str().unwrap_or("-"),
                    );
                }
            }
            Ok(0)
        }
        SessionsAction::Show { session, json } => {
            let path = resolve_session_path(&cwd, &session)?;
            let log = EventLog::read_snapshot(&path)?;
            if json {
                for line in log.to_ndjson().lines() {
                    println!("{line}");
                }
                return Ok(0);
            }
            println!("session: {}", log.session_id);
            println!("path: {}", path.display());
            println!("events: {} last_seq: {}", log.len(), log.events().last().map(|e| e.seq).unwrap_or(0));
            println!("orphan tool calls: {:?}", log.orphan_calls());
            let mut counts: std::collections::BTreeMap<&str, usize> = Default::default();
            for e in log.events() {
                *counts.entry(e.kind.as_str()).or_default() += 1;
            }
            for (kind, n) in counts {
                println!("  {kind}: {n}");
            }
            Ok(0)
        }
        SessionsAction::Fork { session, upto, json } => branch_session(&cwd, &session, upto, "forked", json),
        SessionsAction::Rewind { session, to, json } => branch_session(&cwd, &session, to, "rewound", json),
        SessionsAction::Export { session, out, json } => {
            let path = resolve_session_path(&cwd, &session)?;
            let log = EventLog::read_snapshot(&path)?;
            let html = crate::export::render_session_html(&log.session_id, log.events());
            let out_path = match out {
                Some(p) if p.is_absolute() => p,
                Some(p) => cwd.join(p),
                None => cwd.join(".tea/exports").join(format!("{}.html", crate::export::safe_export_name(&log.session_id, &session))),
            };
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&out_path, &html)?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "session": log.session_id,
                        "events": log.events().len(),
                        "out": out_path.display().to_string(),
                        "bytes": html.len(),
                    })
                );
            } else {
                println!("exported session {} ({} events) -> {} ({} bytes)", log.session_id, log.events().len(), out_path.display(), html.len());
            }
            Ok(0)
        }
        SessionsAction::Delete { session, timeout, no_cascade, json } => {
            // Capture the removed path before deletion (kept in the `deleted` output field).
            // Validate the id first so the joins below can never traverse outside the roots.
            tea_workspace::sessions::validate_session_id(&session).map_err(|e| anyhow::anyhow!("{e}"))?;
            let new_root = tea_workspace::sessions::sessions_root(&cwd);
            let legacy_root = tea_workspace::sessions::legacy_sessions_root(&cwd);
            let new_path = new_root.join(&session);
            let legacy_path = legacy_root.join(&session);
            let deleted = if std::fs::symlink_metadata(&new_path).is_ok() {
                new_path
            } else if std::fs::symlink_metadata(&legacy_path).is_ok() {
                legacy_path
            } else {
                new_path
            };
            let opts = tea_workspace::sessions::DeleteOptions { cleanup_timeout_ms: timeout, cascade: !no_cascade };
            // Cascade cleanup (team board, orchestrator store, agent hub state)
            // runs before the session is tombstoned/removed; `--no-cascade`
            // skips it. All steps are best-effort.
            let mut cascade = |sid: &str| cascade_session_delete(&cwd, sid);
            let evict_cwd = cwd.clone();
            let mut evict = move |sid: &str| {
                let index_dir = tea_search::default_index_dir(&tea_config::default_config_dir(), &evict_cwd);
                if let Ok(engine) = tea_search::SessionSearch::open(&index_dir) {
                    let _ = engine.evict(sid);
                }
            };
            let report = tea_workspace::sessions::delete_session_ex(&cwd, &session, "user", opts, &mut cascade, &mut evict).map_err(|e| match e {
                tea_workspace::sessions::DeleteError::Busy { waited_ms } => {
                    anyhow::anyhow!("session is busy (a writer holds the lock after {waited_ms} ms); a tombstone remains, retry or run te sessions gc")
                }
                other => anyhow::anyhow!("{other}"),
            })?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "ok": true,
                        "session": session,
                        "deleted": deleted.display().to_string(),
                        "reclaimed_bytes": report.reclaimed_bytes,
                        "waited_ms": report.waited_ms,
                    })
                );
            } else {
                println!("deleted session {session}");
                println!("path: {}", deleted.display());
                println!("reclaimed: {} bytes (waited {} ms)", report.reclaimed_bytes, report.waited_ms);
            }
            Ok(0)
        }
        SessionsAction::Gc { json } => {
            let finished = tea_workspace::sessions::gc_tombstones(&cwd, "user");
            if !finished.is_empty() {
                // Best-effort: drop the finished sessions from the search index too.
                let index_dir = tea_search::default_index_dir(&tea_config::default_config_dir(), &cwd);
                if let Ok(engine) = tea_search::SessionSearch::open(&index_dir) {
                    for sid in &finished {
                        let _ = engine.evict(sid);
                    }
                }
            }
            if json {
                println!("{}", serde_json::json!({"finished": finished}));
            } else if finished.is_empty() {
                println!("no tombstones to collect");
            } else {
                for sid in &finished {
                    println!("{sid}");
                }
            }
            Ok(0)
        }
    }
}

pub enum TrustAction {
    Status,
    Allow { path: Option<PathBuf> },
    Revoke { path: Option<PathBuf> },
}

pub struct TrustArgs {
    pub cmd: TrustAction,
    pub cwd: Option<PathBuf>,
}

/// `te trust status|allow|revoke`: manage workspace trust in user config.
pub fn trust(args: TrustArgs) -> anyhow::Result<i32> {
    let cwd = match args.cwd {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let config_dir = tea_config::default_config_dir();
    let target = match &args.cmd {
        TrustAction::Status => cwd.clone(),
        TrustAction::Allow { path } | TrustAction::Revoke { path } => path.clone().unwrap_or_else(|| cwd.clone()),
    };
    match args.cmd {
        TrustAction::Status => {
            let eff = tea_config::load_effective(&cwd);
            let (user, _) = tea_config::load_user_config(&config_dir);
            println!("config dir: {}", config_dir.display());
            println!("workspace: {}", tea_config::normalize_workspace(&cwd));
            println!("trusted: {}", if eff.trusted { "yes" } else { "no" });
            println!("user config: {} ({})", eff.user_config_path.display(), if eff.user_config_path.is_file() { "present" } else { "missing" });
            println!("user mcp config: {} ({})", eff.user_mcp_config_path.display(), if eff.user_mcp_config_path.is_file() { "present" } else { "missing" });
            println!("project config: {} ({})", eff.project_config_path.display(), if eff.project_config_path.is_file() { "present" } else { "missing" });
            println!(
                "project mcp config: {} ({})",
                eff.project_mcp_config_path.display(),
                if eff.project_mcp_config_path.is_file() { "present" } else { "missing" }
            );
            println!("project config loaded: {}", eff.project_config_loaded);
            for w in &eff.warnings {
                println!("warning: {w}");
            }
            println!("trusted workspaces: {:?}", user.trusted_workspaces);
            Ok(0)
        }
        TrustAction::Allow { .. } => {
            tea_config::allow_workspace(&target, &config_dir)?;
            println!("trusted workspace: {}", tea_config::normalize_workspace(&target));
            Ok(0)
        }
        TrustAction::Revoke { .. } => {
            let removed = tea_config::revoke_workspace(&target, &config_dir)?;
            println!("{} workspace: {}", if removed { "revoked" } else { "was not trusted:" }, tea_config::normalize_workspace(&target));
            Ok(0)
        }
    }
}

pub enum ApprovalsAction {
    List { json: bool, all: bool },
    Revoke { index: usize },
    Clear,
}

pub struct ApprovalsArgs {
    pub cmd: ApprovalsAction,
    pub cwd: Option<PathBuf>,
}

/// `te approvals list|clear`: inspect or revoke persisted "always allow"
/// grants stored in `<config dir>/approvals_config.toml`.
pub fn approvals(args: ApprovalsArgs) -> anyhow::Result<i32> {
    let cwd = match args.cwd {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let config_dir = tea_config::default_config_dir();
    match args.cmd {
        ApprovalsAction::List { json, all } => {
            let grants = if all { tea_config::load_grants_checked(&config_dir)? } else { tea_config::grants_for_workspace(&config_dir, &cwd) };
            if json {
                println!("{}", serde_json::to_string(&grants)?);
            } else {
                println!("approvals file: {}", tea_config::approvals_path(&config_dir).display());
                println!("workspace: {}", tea_config::normalize_workspace(&cwd));
                if grants.is_empty() {
                    println!("no persisted grants");
                } else {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    for (i, g) in grants.iter().enumerate() {
                        if all {
                            println!("  {}  {}  {}  [{}]  ({})", g.workspace, g.action, g.resource, g.tool, g.created_at);
                        } else {
                            println!(
                                "  [{}] {}  {}  [{}]  ({}){}",
                                i + 1,
                                g.action,
                                g.resource,
                                g.tool,
                                g.created_at,
                                if g.is_expired(now) { "  (expired)" } else { "" }
                            );
                        }
                    }
                }
            }
            Ok(0)
        }
        ApprovalsAction::Revoke { index } => match tea_config::revoke_grant_at(&config_dir, &cwd, index)? {
            Some(g) => {
                println!("revoked grant [{index}]: {}  {}  [{}]", g.action, g.resource, g.tool);
                Ok(0)
            }
            None => {
                eprintln!("no grant #{index} for {} (see `te approvals list`)", tea_config::normalize_workspace(&cwd));
                Ok(1)
            }
        },
        ApprovalsAction::Clear => {
            let removed = tea_config::revoke_grants_for_workspace(&config_dir, &cwd)?;
            println!("cleared {removed} persisted grant(s) for {}", tea_config::normalize_workspace(&cwd));
            Ok(0)
        }
    }
}

pub struct TuiArgs {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub policy_mode: Option<String>,
    pub context_window: Option<u64>,
    pub no_verify: bool,
    pub no_plan: bool,
    pub compact_llm: bool,
    /// PTC mode: the model sees only `run_code` + a generated SDK.
    pub ptc: bool,
    /// `--layout-mode` override (off | warn | enforce | fix).
    pub layout_mode: Option<String>,
    pub cwd: Option<PathBuf>,
    pub resume: Option<String>,
}

/// Parse an approval answer typed at the TUI prompt:
/// `o`/once/`y` → AllowOnce, `s`/session → AllowSession (AllowOnce when the
/// request is not rememberable), `a`/always → AllowAlways (AllowOnce when not
/// rememberable), `d [feedback]`/deny/`n` → Deny with optional feedback.
pub fn parse_approval_answer(line: &str, rememberable: bool) -> Option<tea_core::ApprovalDecision> {
    use tea_core::ApprovalDecision;
    let t = line.trim();
    let (cmd, rest) = match t.split_once(char::is_whitespace) {
        Some((a, b)) => (a, b.trim()),
        None => (t, ""),
    };
    match cmd.to_ascii_lowercase().as_str() {
        "o" | "once" | "y" | "yes" => Some(ApprovalDecision::AllowOnce),
        "s" | "session" => Some(if rememberable { ApprovalDecision::AllowSession } else { ApprovalDecision::AllowOnce }),
        "a" | "always" => Some(if rememberable { ApprovalDecision::AllowAlways } else { ApprovalDecision::AllowOnce }),
        "d" | "deny" | "n" | "no" => Some(ApprovalDecision::Deny { feedback: if rest.is_empty() { None } else { Some(rest.to_string()) } }),
        _ => None,
    }
}

type SharedLines = Arc<tokio::sync::Mutex<tokio::io::Lines<tokio::io::BufReader<tokio::io::Stdin>>>>;

struct TuiApprover {
    input: SharedLines,
}

#[async_trait::async_trait]
impl tea_core::ApprovalHandler for TuiApprover {
    async fn approve(&self, req: tea_core::ApprovalRequest) -> tea_core::ApprovalDecision {
        use std::io::Write;
        println!();
        println!("── approval required ──");
        println!("tool: {}  action: {}  resource: {}", req.tool, req.action, req.resource);
        if !req.reason.is_empty() {
            println!("reason: {}", req.reason);
        }
        println!("preview: {}", req.preview.chars().take(400).collect::<String>());
        if !req.rememberable {
            println!("(non-rememberable request: session/always answers are treated as allow once)");
        } else if !req.persistable {
            println!("(runs code from the repository: an always answer lasts for this session only)");
        }
        loop {
            print!("[o] allow once  [s] allow for session  [a] always allow  [d] deny  (d <feedback>) > ");
            let _ = std::io::stdout().flush();
            match self.input.lock().await.next_line().await {
                Ok(Some(line)) => {
                    if let Some(dec) = parse_approval_answer(&line, req.rememberable) {
                        return req.granted_by(dec);
                    }
                    println!("invalid answer; type o, s, a or d [feedback]");
                }
                _ => return tea_core::ApprovalDecision::Deny { feedback: Some("input closed (fail-closed)".into()) },
            }
        }
    }
}

/// `te tui`: interactive line-oriented terminal session sharing the same
/// core engine as `run`/`rpc`: streaming text deltas, inline approval prompts
/// (`o`/`s`/`a`/`d [feedback]`), tool summary + token status line per turn,
/// multi-turn history projected from the session event log, slash commands.
pub async fn tui(args: TuiArgs) -> anyhow::Result<i32> {
    // Interactive terminal → full-screen ratatui TUI; piped/non-TTY input (tests,
    // scripts) or TEA_TUI_PLAIN=1 → the line-oriented fallback below.
    if std::env::var_os("TEA_TUI_PLAIN").is_none()
        && std::io::IsTerminal::is_terminal(&std::io::stdin())
        && std::io::IsTerminal::is_terminal(&std::io::stdout())
    {
        return crate::tui::run(args).await;
    }
    use std::io::Write;
    use tokio::io::AsyncBufReadExt;
    let cwd = match args.cwd.clone() {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let eff = tea_config::load_effective(&cwd);
    for w in &eff.warnings {
        eprintln!("config warning: {w}");
    }
    let provider_arg = args.provider.clone().or_else(|| eff.config.provider.clone()).unwrap_or_else(|| "mock".to_string());
    let model_arg = args.model.clone().or_else(|| eff.config.model.clone());
    let cfg = AppConfig::resolve(provider_arg, model_arg, args.base_url.clone(), None, None);
    let provider = cfg.build_provider()?;
    let policy_mode = parse_policy_mode(args.policy_mode.clone().or_else(|| eff.config.policy_mode.clone()).as_deref())?;
    let config_dir = tea_config::default_config_dir();
    let rules = build_policy_rules(&cwd, &config_dir, &eff);
    let policy = Arc::new(tea_policy::PolicyEngine::new(&cwd, policy_mode, rules));
    let session_id = format!("ses_{}", uuid::Uuid::new_v4().simple());
    let events_path = tea_workspace::sessions::new_session_events_path(&cwd, &session_id);
    let (log, has_history) = match &args.resume {
        Some(session) => {
            let path = resolve_session_path(&cwd, session)?;
            let mut log = EventLog::replay(&path)?;
            let orphans = log.mark_orphans_unknown();
            log.emit(
                "session/resumed",
                serde_json::json!({"cwd": cwd.display().to_string(), "model": cfg.model, "provider": cfg.provider, "transport": "tui", "recovered_orphan_calls": orphans}),
            );
            (log, true)
        }
        None => {
            let mut log = EventLog::with_file(&session_id, &events_path)?;
            log.emit(
                "session/created",
                serde_json::json!({"cwd": cwd.display().to_string(), "model": cfg.model, "provider": cfg.provider, "transport": "tui", "trusted": eff.trusted}),
            );
            register_new_session(&cwd, &session_id, &events_path, None);
            (log, false)
        }
    };
    let log = Arc::new(Mutex::new(log));
    let artifacts = cwd.join(".tea/artifacts");
    let mut registry = tea_tools::default_registry(&artifacts);
    let mcp_sessions = attach_mcp(&mut registry, &eff).await;
    let sub_model = eff.config.subagent_model.clone().unwrap_or_else(|| cfg.model.clone());
    if let Some(sa) = subagent_config(&eff) {
        register_subagent(&mut registry, provider.clone(), &policy, &sub_model, sa);
    }
    let registry = Arc::new(registry);
    let mut ctx = ToolCtx::new(&cwd, &artifacts);
    ctx.verify_commands = eff.verify_commands();
    let diagnostics = language_server(&cwd, &eff);
    let input: SharedLines = Arc::new(tokio::sync::Mutex::new(tokio::io::BufReader::new(tokio::io::stdin()).lines()));
    let provider_for_verifier = provider.clone();
    let mut runner = Runner::new(provider, registry, log.clone(), ctx)
        .with_policy(policy)
        .with_layout(Arc::new(crate::layout_cli::rules(&cwd)))
        .with_approver(Arc::new(TuiApprover { input: input.clone() }))
        .with_delta_hook(Arc::new(|_step, kind, delta| {
            if kind == "text" {
                print!("{delta}");
                let _ = std::io::stdout().flush();
            }
        }))
        .with_grant_sink(Arc::new(FileGrantSink { config_dir: config_dir.clone(), workspace: cwd.clone(), ttl_days: eff.config.approval_grant_ttl_days }));
    if let Some(d) = &diagnostics {
        runner = runner.with_diagnostics(d.clone());
    }
    let trace_target = log.lock().ok().and_then(|l| tea_core::trace::TraceTarget::from_event_log(&l));
    if let Some(vm) = verifier_model(&eff, &cfg.model) {
        let mut verifier = tea_core::ProviderVerifier::new(provider_for_verifier, vm);
        if let Some(target) = trace_target.clone() {
            verifier = verifier.with_trace(target);
        }
        runner = runner.with_verifier(Arc::new(verifier));
    }
    let hooks = hook_specs(&eff);
    if !hooks.is_empty() {
        runner = runner.with_hooks(Arc::new(tea_core::CommandHookRunner { hooks, workspace: cwd.clone() }));
    }
    let mut run_cfg = RunConfig {
        model: cfg.model.clone(),
        max_output_tokens: cfg.max_output_tokens,
        temperature: cfg.temperature,
        budget: Budget { max_steps: 0, max_tool_calls: 0 },
        context_window: args.context_window.or(eff.config.context_window),
        verify_gate: !(args.no_verify || eff.config.no_verify.unwrap_or(false)),
        no_progress_limit: 0,
        plan_first: !args.no_plan && eff.config.plan_first.unwrap_or(false),
        scope_allow: eff.config.scope_allow.clone(),
        role_models: role_models(&eff),
        compaction_llm: args.compact_llm || eff.config.compaction_llm.unwrap_or(false),
        reasoning_effort: None,
        step_timeout_ms: resolve_step_timeout_ms(None),
        compaction_threshold_ratio: 0.9,
        compaction_headroom_tokens: 32_768,
        compaction_summary_max_tokens: 2048,
        team_enabled: true,
        team_home: None,
        ptc: args.ptc,
        ptc_limits: Default::default(),
        layout_mode: parse_layout_mode_arg(args.layout_mode.as_deref())?,
        trace_role: tea_core::trace::CallRole::Main,
        trace_target: None,
    };
    apply_effective_settings(&mut run_cfg, &eff);
    println!("Tea TUI · provider {} · model {} · policy {:?}", cfg.provider, cfg.model, policy_mode);
    println!("Type a task and press Enter. /help for commands, /quit to exit.");
    let mut first_turn = !has_history;
    loop {
        print!("te> ");
        let _ = std::io::stdout().flush();
        let line = {
            let mut guard = input.lock().await;
            match guard.next_line().await {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("input error: {e}");
                    break;
                }
            }
        };
        let Some(line) = line else { break };
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(cmd) = text.strip_prefix('/') {
            let (name, rest) = match cmd.split_once(char::is_whitespace) {
                Some((a, b)) => (a, b.trim()),
                None => (cmd, ""),
            };
            match name {
                "quit" | "exit" | "q" => break,
                "help" | "h" | "?" => {
                    println!("commands:");
                    println!("  /help              show this help");
                    println!("  /status            session id, model, policy mode, event count, events path");
                    println!("  /mode <m>          show policy mode (mode is fixed at startup: use --policy-mode)");
                    println!("  /plugin ... (alias /plugins)  Claude /plugin & Codex plugin marketplaces (/plugin marketplace add <source>, /plugin help)");
                    println!("  /quit              exit");
                    println!("anything else is sent to the agent as a task. Approvals: o=once s=session a=always d [feedback]=deny");
                }
                "status" => {
                    let (n, sid) = {
                        let l = log.lock().unwrap();
                        (l.len(), l.session_id.clone())
                    };
                    println!("session: {sid}");
                    println!("provider: {}  model: {}", cfg.provider, cfg.model);
                    println!("policy mode: {:?}  verify gate: {}  planner: {}", policy_mode, run_cfg.verify_gate, run_cfg.plan_first);
                    println!("events: {n}  path: {}", events_path.display());
                }
                "mode" => {
                    let _ = rest;
                    println!("policy mode is fixed for this session ({policy_mode:?}); restart with --policy-mode to change it");
                }
                "plugin" | "plugins" => {
                    let out = crate::plugin_cli::run_plugin_command(&cwd, &tea_workspace::config_dir(), tea_workspace::home_dir().as_deref(), rest);
                    println!("{out}");
                }
                other => println!("unknown command `/{other}` — /help lists commands"),
            }
            continue;
        }
        let before_len = log.lock().unwrap().len();
        let history = if first_turn {
            None
        } else {
            let l = log.lock().unwrap();
            Some(tea_session::resume_state(l.events()).messages)
        };
        let outcome = match history {
            Some(h) => runner.resume_turn(h, text, &run_cfg, CancellationToken::new()).await,
            None => runner.run_turn(text, &run_cfg, CancellationToken::new()).await,
        };
        first_turn = false;
        println!();
        // Per-turn status line derived from the events written during the turn.
        let (steps, mut tool_counts, input_tok, output_tok, cache_tok) = {
            let l = log.lock().unwrap();
            let new_events = &l.events()[before_len.min(l.len())..];
            let mut steps = 0u64;
            let mut tools: Vec<(String, u64)> = Vec::new();
            let (mut pin, mut pout, mut pcache) = (0u64, 0u64, 0u64);
            for e in new_events {
                match e.kind.as_str() {
                    "step/started" => steps += 1,
                    "tool/call" => {
                        let name = e.data["name"].as_str().unwrap_or("?").to_string();
                        match tools.iter_mut().find(|(n, _)| *n == name) {
                            Some((_, c)) => *c += 1,
                            None => tools.push((name, 1)),
                        }
                    }
                    "usage/reported" | "subagent/ended" => {
                        pin += e.data["input_tokens"].as_u64().unwrap_or(0);
                        pout += e.data["output_tokens"].as_u64().unwrap_or(0);
                        pcache += e.data["cache_read_tokens"].as_u64().unwrap_or(0);
                    }
                    _ => {}
                }
            }
            (steps, tools, pin, pout, pcache)
        };
        let tools_str = if tool_counts.is_empty() {
            String::new()
        } else {
            tool_counts.sort();
            format!(" · tools={}", tool_counts.iter().map(|(n, c)| format!("{n}×{c}")).collect::<Vec<_>>().join(","))
        };
        let label = match &outcome {
            RunOutcome::Finished { .. } => "finished",
            RunOutcome::MaxSteps { .. } => "max_steps",
            RunOutcome::Cancelled => "cancelled",
            RunOutcome::Error { .. } => "error",
        };
        println!("[{label} · steps={steps}{tools_str} · tokens in={input_tok} out={output_tok} cache_read={cache_tok}]");
        if let RunOutcome::Error { message } = &outcome {
            println!("error: {message}");
        }
    }
    shutdown_mcp(&mcp_sessions).await;
    println!("bye");
    Ok(0)
}

/// Server fields shared by `te mcp add` and `te mcp update`.
#[derive(Debug, Clone, Default)]
pub struct McpServerFields {
    pub json_config: Option<String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env: Vec<String>,
    pub pass_env: Vec<String>,
    pub inherit_env: bool,
    pub no_inherit_env: bool,
    pub cwd: Option<String>,
    pub timeout_ms: Option<u64>,
    pub allow_tools: Vec<String>,
}

impl McpServerFields {
    fn has_flags(&self) -> bool {
        self.command.is_some()
            || !self.args.is_empty()
            || self.url.is_some()
            || !self.env.is_empty()
            || !self.pass_env.is_empty()
            || self.inherit_env
            || self.no_inherit_env
            || self.cwd.is_some()
            || self.timeout_ms.is_some()
            || !self.allow_tools.is_empty()
    }
}

pub enum McpAction {
    List { json: bool },
    Servers { json: bool },
    Add { name: Option<String>, fields: McpServerFields, disabled: bool, json: bool },
    Update { name: String, fields: McpServerFields, json: bool },
    Remove { name: String, json: bool },
    Enable { name: String, json: bool },
    Disable { name: String, json: bool },
    Test { name: String, json: bool },
}

pub struct McpArgs {
    pub cmd: McpAction,
    pub cwd: Option<PathBuf>,
}

/// `te mcp ...`: manage MCP servers and test connectivity.
///
/// `list` connects to the effective enabled servers (user `mcp_config.toml` +
/// trusted project `.tea/mcp_config.toml` + enabled plugins) and reports their
/// tools; `servers` lists all configured metadata (no secrets); `add`/`update`/
/// `remove`/`enable`/`disable` edit the user `mcp_config.toml`; `test` connects
/// to one configured server by name (even when disabled).
pub async fn mcp(args: McpArgs) -> anyhow::Result<i32> {
    let cwd = match args.cwd.clone() {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let config_dir = tea_config::default_config_dir();
    match args.cmd {
        McpAction::List { json } => mcp_list(&cwd, &config_dir, json).await,
        McpAction::Servers { json } => mcp_servers(&cwd, &config_dir, json),
        McpAction::Add { name, fields, disabled, json } => mcp_add(&config_dir, name.as_deref(), &fields, disabled, json),
        McpAction::Update { name, fields, json } => mcp_update(&config_dir, &name, &fields, json),
        McpAction::Remove { name, json } => mcp_remove(&config_dir, &name, json),
        McpAction::Enable { name, json } => mcp_set_enabled(&config_dir, &name, true, json),
        McpAction::Disable { name, json } => mcp_set_enabled(&config_dir, &name, false, json),
        McpAction::Test { name, json } => mcp_test(&cwd, &config_dir, &name, json).await,
    }
}

fn mcp_tool_rows(session: &tea_mcp::McpSession) -> Vec<serde_json::Value> {
    session
        .tools()
        .iter()
        .map(|t| {
            serde_json::json!({
                "name": t.name,
                "full_name": session.tool_name(&t.name),
                "exposed": session.tool_allowed(&t.name),
                "description": t.description,
            })
        })
        .collect()
}

fn print_mcp_tool_lines(server: &str, tools: &[serde_json::Value]) {
    println!("server `{server}` connected ({} tool(s))", tools.len());
    for t in tools {
        let desc: String = t["description"].as_str().unwrap_or("").chars().take(80).collect();
        let filtered = if t["exposed"] == true { "" } else { " (filtered by allow_tools)" };
        println!("  {}  —  {}{}", t["full_name"].as_str().unwrap_or(""), desc, filtered);
    }
}

async fn mcp_list(cwd: &std::path::Path, config_dir: &std::path::Path, json: bool) -> anyhow::Result<i32> {
    let eff = tea_config::load_effective_in(cwd, config_dir);
    for w in &eff.warnings {
        eprintln!("config warning: {w}");
    }
    // `mcp_servers()` / `mcp_server_configs_in` exclude disabled servers.
    let cfgs = mcp_server_configs_in(&eff, config_dir);
    let mut rows: Vec<serde_json::Value> = Vec::new();
    let mut failed = 0usize;
    for cfg in &cfgs {
        match tea_mcp::McpSession::connect(cfg).await {
            Ok(session) => {
                let tools = mcp_tool_rows(&session);
                rows.push(serde_json::json!({
                    "server": session.name,
                    "connected": true,
                    "server_info": session.server_info,
                    "inherit_env": cfg.inherit_env,
                    "pass_env": cfg.pass_env,
                    "env_keys": cfg.env.keys().cloned().collect::<Vec<_>>(),
                    "tools": tools,
                }));
                session.shutdown().await;
            }
            Err(e) => {
                failed += 1;
                rows.push(serde_json::json!({
                    "server": cfg.name,
                    "connected": false,
                    "error": e,
                    "inherit_env": cfg.inherit_env,
                    "pass_env": cfg.pass_env,
                    "env_keys": cfg.env.keys().cloned().collect::<Vec<_>>(),
                    "tools": [],
                }));
            }
        }
    }
    if json {
        println!("{}", serde_json::Value::Array(rows));
    } else if cfgs.is_empty() {
        println!("no enabled MCP servers configured (add [[servers]] to {})", tea_config::user_mcp_config_path(config_dir).display());
    } else {
        for r in &rows {
            if r["connected"] == true {
                let tools = r["tools"].as_array().cloned().unwrap_or_default();
                print_mcp_tool_lines(r["server"].as_str().unwrap_or(""), &tools);
            } else {
                println!("server `{}` FAILED: {}", r["server"].as_str().unwrap_or(""), r["error"].as_str().unwrap_or(""));
            }
        }
    }
    Ok(if failed == 0 { 0 } else { 1 })
}

/// Metadata view of one MCP server (never includes env values or OAuth secrets).
fn mcp_server_meta_json(server: &tea_config::McpServerEntry, source: &str, readonly: bool, enabled: bool, active: bool) -> serde_json::Value {
    let url = server.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    let transport = if url.is_some() { "http" } else { "stdio" };
    let valid = tea_config::mcp_config::validate_server(server);
    let error = valid.as_ref().err().cloned();
    serde_json::json!({
        "name": server.name.trim(),
        "source": source,
        "readonly": readonly,
        "enabled": enabled,
        "active": active && valid.is_ok(),
        "valid": valid.is_ok(),
        "error": error,
        "transport": transport,
        "command": &server.command,
        "args": &server.args,
        "url": url,
        "cwd": &server.cwd,
        "timeout_ms": server.timeout_ms,
        "allow_tools": &server.allow_tools,
        "env_keys": server.env.keys().cloned().collect::<Vec<_>>(),
        "header_keys": server.headers.keys().cloned().collect::<Vec<_>>(),
        "pass_env": &server.pass_env,
        "inherit_env": server.inherit_env,
        "has_oauth": server.oauth.is_some(),
    })
}

fn plugin_mcp_entry(value: &serde_json::Value) -> Option<tea_config::McpServerEntry> {
    let entry: PluginMcpEntry = serde_json::from_value(value.clone()).ok()?;
    Some(tea_config::McpServerEntry {
        name: entry.name,
        command: entry.command.unwrap_or_default(),
        args: entry.args,
        url: entry.url.filter(|u| !u.trim().is_empty()),
        headers: Default::default(),
        oauth: entry.oauth.map(|o| tea_config::McpOAuthEntry {
            authorization_server: o.authorization_server,
            client_id: o.client_id,
            client_secret: o.client_secret,
            client_secret_env: o.client_secret_env,
            scopes: o.scopes,
            redirect_port: o.redirect_port,
            token_file: o.token_file,
        }),
        timeout_ms: entry.timeout_ms,
        allow_tools: entry.allow_tools,
        env: entry.env,
        inherit_env: entry.inherit_env,
        pass_env: entry.pass_env,
        cwd: entry.cwd,
        enabled: true,
    })
}

fn mcp_servers(cwd: &std::path::Path, config_dir: &std::path::Path, json: bool) -> anyhow::Result<i32> {
    let eff = tea_config::load_effective_in(cwd, config_dir);
    for w in &eff.warnings {
        eprintln!("config warning: {w}");
    }
    let configured = tea_config::mcp_config::configured_servers(cwd, config_dir);
    let mut rows: Vec<serde_json::Value> = Vec::new();
    // Structurally valid user/project names reserve their name from plugins,
    // matching runtime (`mcp_server_configs_in`), including disabled entries.
    let mut reserved: Vec<String> = Vec::new();
    for info in &configured {
        let source = info.source.as_str();
        let readonly = info.source != tea_config::McpServerSource::User;
        let valid = tea_config::mcp_config::validate_server(&info.server).is_ok();
        if valid {
            reserved.push(info.server.name.trim().to_string());
        }
        let active = info.server.enabled && valid;
        rows.push(mcp_server_meta_json(&info.server, source, readonly, info.server.enabled, active));
    }
    // Plugin-contributed MCP servers (read-only; follow plugin enable/disable).
    for (plugin, value) in tea_workspace::plugins::enabled_plugin_mcp_with_source(config_dir) {
        let source = format!("plugin:{plugin}");
        let Some(entry) = plugin_mcp_entry(&value) else {
            rows.push(serde_json::json!({
                "name": "",
                "source": source,
                "readonly": true,
                "enabled": true,
                "active": false,
                "valid": false,
                "error": "invalid plugin MCP entry",
                "transport": "stdio",
                "command": "",
                "args": [],
                "url": null,
                "cwd": null,
                "timeout_ms": null,
                "allow_tools": null,
                "env_keys": [],
                "header_keys": [],
                "pass_env": [],
                "inherit_env": false,
                "has_oauth": false,
            }));
            continue;
        };
        let name = entry.name.trim().to_string();
        let valid = tea_config::mcp_config::validate_server(&entry);
        let taken = !name.is_empty() && reserved.iter().any(|n| n == &name);
        let active = valid.is_ok() && !name.is_empty() && !taken;
        let mut row = mcp_server_meta_json(&entry, &source, true, true, active);
        if taken && valid.is_ok() {
            row["error"] = serde_json::json!("name already in use by another MCP server");
        }
        if valid.is_ok() && !name.is_empty() {
            reserved.push(name);
        }
        rows.push(row);
    }
    if json {
        println!(
            "{}",
            serde_json::json!({
                "config_dir": config_dir.display().to_string(),
                "user_mcp_config_path": eff.user_mcp_config_path.display().to_string(),
                "project_mcp_config_path": eff.project_mcp_config_path.display().to_string(),
                "trusted": eff.trusted,
                "warnings": eff.warnings.clone(),
                "servers": rows,
            })
        );
    } else {
        println!("config dir: {}", config_dir.display());
        println!("user mcp config: {}", eff.user_mcp_config_path.display());
        println!("project mcp config: {} (workspace trusted: {})", eff.project_mcp_config_path.display(), eff.trusted);
        if rows.is_empty() {
            println!("no MCP servers configured");
        }
        for r in &rows {
            let name = r["name"].as_str().unwrap_or("");
            let source = r["source"].as_str().unwrap_or("");
            let state = if r["active"] == true {
                "active"
            } else if r["valid"] != true {
                "invalid"
            } else if r["enabled"] != true {
                "disabled"
            } else {
                "inactive"
            };
            let transport = r["transport"].as_str().unwrap_or("");
            let target = if transport == "http" {
                r["url"].as_str().unwrap_or("").to_string()
            } else {
                let args: Vec<&str> = r["args"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
                format!("{} {}", r["command"].as_str().unwrap_or(""), args.join(" ")).trim().to_string()
            };
            let env_keys: Vec<&str> = r["env_keys"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
            let env_part = if env_keys.is_empty() { String::new() } else { format!(" [env keys: {}]", env_keys.join(", ")) };
            let readonly = if r["readonly"] == true { " readonly" } else { "" };
            let err = r["error"].as_str().map(|e| format!(" — {e}")).unwrap_or_default();
            println!("server `{name}` [{source}{readonly}] {state} {transport}{env_part}: {target}{err}");
        }
    }
    Ok(0)
}

fn read_json_config_arg(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if let Some(path) = t.strip_prefix('@') {
        let path = path.trim();
        if path.is_empty() {
            return Err("--json-config @file requires a file path".to_string());
        }
        let file = tea_workspace::text_file::TextFile::read(std::path::Path::new(path), None).map_err(|e| format!("cannot read {path}: {e}"))?;
        return Ok(file.text);
    }
    Ok(t.to_string())
}

fn parse_server_entry_json(raw: &str, name_override: Option<&str>) -> Result<tea_config::McpServerEntry, String> {
    let text = read_json_config_arg(raw)?;
    let mut value: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("invalid --json-config JSON: {e}"))?;
    let obj = value.as_object_mut().ok_or_else(|| "--json-config must be a JSON object describing one MCP server".to_string())?;
    if let Some(name) = name_override {
        obj.insert("name".to_string(), serde_json::Value::String(name.to_string()));
    }
    serde_json::from_value::<tea_config::McpServerEntry>(value).map_err(|e| format!("invalid MCP server definition: {e}"))
}

fn parse_env_flags(flags: &[String]) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut env = std::collections::BTreeMap::new();
    for raw in flags {
        // Error messages deliberately never echo the raw flag: it may contain a secret.
        let Some((k, v)) = raw.split_once('=') else {
            return Err("invalid --env entry (expected KEY=VALUE)".to_string());
        };
        let key = k.trim();
        if key.is_empty() {
            return Err("invalid --env entry (empty key before `=`)".to_string());
        }
        env.insert(key.to_string(), v.to_string());
    }
    Ok(env)
}

fn server_entry_from_fields(name: &str, fields: &McpServerFields, enabled: bool) -> Result<tea_config::McpServerEntry, String> {
    let url = fields.url.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_string);
    Ok(tea_config::McpServerEntry {
        name: name.trim().to_string(),
        enabled,
        command: fields.command.clone().unwrap_or_default(),
        args: fields.args.clone(),
        url,
        headers: Default::default(),
        oauth: None,
        timeout_ms: fields.timeout_ms,
        allow_tools: if fields.allow_tools.is_empty() { None } else { Some(fields.allow_tools.clone()) },
        env: parse_env_flags(&fields.env)?,
        inherit_env: fields.inherit_env,
        pass_env: fields.pass_env.clone(),
        cwd: fields.cwd.clone().map(|c| c.trim().to_string()).filter(|c| !c.is_empty()),
    })
}

fn print_saved_mcp_server(action: &str, entry: &tea_config::McpServerEntry, config_dir: &std::path::Path, count: usize, json: bool) {
    let path = tea_config::user_mcp_config_path(config_dir);
    if json {
        let meta = mcp_server_meta_json(entry, "user", false, entry.enabled, entry.enabled);
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "action": action,
                "path": path.display().to_string(),
                "server": meta,
                "count": count,
            })
        );
    } else {
        let state = if entry.enabled || action == "disabled" { "" } else { " (disabled)" };
        println!("{action} MCP server `{}`{state} in {} ({count} configured)", entry.name, path.display());
    }
}

fn mcp_add(config_dir: &std::path::Path, name: Option<&str>, fields: &McpServerFields, disabled: bool, json: bool) -> anyhow::Result<i32> {
    let mut entry = if let Some(raw) = &fields.json_config {
        if fields.has_flags() {
            anyhow::bail!("use either --json-config or individual server flags, not both");
        }
        parse_server_entry_json(raw, name).map_err(anyhow::Error::msg)?
    } else {
        let Some(name) = name else {
            anyhow::bail!("MCP server name is required (pass <name> or use --json-config)");
        };
        server_entry_from_fields(name, fields, true).map_err(anyhow::Error::msg)?
    };
    if disabled {
        entry.enabled = false;
    }
    entry.name = entry.name.trim().to_string();
    tea_config::mcp_config::validate_server(&entry).map_err(anyhow::Error::msg)?;
    let existing = tea_config::mcp_config::load_user_mcp_config(config_dir).map_err(anyhow::Error::msg)?;
    if existing.servers.iter().any(|s| s.name.trim() == entry.name) {
        anyhow::bail!(
            "MCP server `{}` already exists in {} (use `te mcp update` or `te mcp remove` first)",
            entry.name,
            tea_config::user_mcp_config_path(config_dir).display()
        );
    }
    let saved = tea_config::mcp_config::upsert_mcp_server(config_dir, &entry).map_err(anyhow::Error::msg)?;
    // Audit gate for the newly added MCP server definition (skipped for the
    // offline mock provider; `TEA_AUDIT_ALLOW_ONCE=1` allows a blocked add once).
    let gate = crate::audit_gate::gate_install_mcp(&entry);
    let gate_code = crate::audit_gate::report_install_gate(&gate, json);
    if gate_code != 0 {
        if json {
            let meta = mcp_server_meta_json(&entry, "user", false, entry.enabled, entry.enabled);
            println!(
                "{}",
                serde_json::json!({
                    "ok": false,
                    "blocked": true,
                    "action": "blocked",
                    "path": tea_config::user_mcp_config_path(config_dir).display().to_string(),
                    "server": meta,
                    "error": "audit blocked the MCP server definition",
                })
            );
        }
        return Ok(gate_code);
    }
    print_saved_mcp_server("added", &entry, config_dir, saved.servers.len(), json);
    Ok(0)
}

fn mcp_update(config_dir: &std::path::Path, name: &str, fields: &McpServerFields, json: bool) -> anyhow::Result<i32> {
    let name = name.trim();
    if name.is_empty() {
        anyhow::bail!("MCP server name is required");
    }
    let current = tea_config::mcp_config::load_user_mcp_config(config_dir).map_err(anyhow::Error::msg)?;
    let Some(existing) = current.servers.iter().find(|s| s.name.trim() == name).cloned() else {
        anyhow::bail!("MCP server `{name}` not found in {}", tea_config::user_mcp_config_path(config_dir).display());
    };
    let mut updated = if let Some(raw) = &fields.json_config {
        if fields.has_flags() {
            anyhow::bail!("use either --json-config or individual server flags, not both");
        }
        // Full replacement: omitted fields take their defaults (`enabled`
        // defaults to true unless the JSON says otherwise).
        parse_server_entry_json(raw, Some(name)).map_err(anyhow::Error::msg)?
    } else {
        if !fields.has_flags() {
            anyhow::bail!("nothing to update: pass --json-config or at least one server flag");
        }
        let mut e = existing;
        if let Some(cmd) = &fields.command {
            e.command = cmd.clone();
        }
        if !fields.args.is_empty() {
            e.args = fields.args.clone();
        }
        if let Some(url) = &fields.url {
            let t = url.trim();
            e.url = if t.is_empty() { None } else { Some(t.to_string()) };
        }
        if !fields.env.is_empty() {
            e.env = parse_env_flags(&fields.env).map_err(anyhow::Error::msg)?;
        }
        if !fields.pass_env.is_empty() {
            e.pass_env = fields.pass_env.clone();
        }
        if fields.inherit_env {
            e.inherit_env = true;
        }
        if fields.no_inherit_env {
            e.inherit_env = false;
        }
        if let Some(cwd) = &fields.cwd {
            let t = cwd.trim();
            e.cwd = if t.is_empty() { None } else { Some(t.to_string()) };
        }
        if let Some(t) = fields.timeout_ms {
            e.timeout_ms = Some(t);
        }
        if !fields.allow_tools.is_empty() {
            e.allow_tools = Some(fields.allow_tools.clone());
        }
        e
    };
    updated.name = name.to_string();
    tea_config::mcp_config::validate_server(&updated).map_err(anyhow::Error::msg)?;
    let saved = tea_config::mcp_config::upsert_mcp_server(config_dir, &updated).map_err(anyhow::Error::msg)?;
    print_saved_mcp_server("updated", &updated, config_dir, saved.servers.len(), json);
    Ok(0)
}

fn mcp_remove(config_dir: &std::path::Path, name: &str, json: bool) -> anyhow::Result<i32> {
    let name = name.trim();
    let saved = tea_config::mcp_config::delete_mcp_server(config_dir, name).map_err(anyhow::Error::msg)?;
    let path = tea_config::user_mcp_config_path(config_dir);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "action": "removed",
                "path": path.display().to_string(),
                "removed": name,
                "count": saved.servers.len(),
            })
        );
    } else {
        println!("removed MCP server `{name}` from {} ({} configured)", path.display(), saved.servers.len());
    }
    Ok(0)
}

fn mcp_set_enabled(config_dir: &std::path::Path, name: &str, enabled: bool, json: bool) -> anyhow::Result<i32> {
    let name = name.trim();
    let saved = tea_config::mcp_config::set_mcp_server_enabled(config_dir, name, enabled).map_err(anyhow::Error::msg)?;
    let entry = saved.servers.iter().find(|s| s.name.trim() == name).cloned().unwrap_or_default();
    print_saved_mcp_server(if enabled { "enabled" } else { "disabled" }, &entry, config_dir, saved.servers.len(), json);
    Ok(0)
}

async fn mcp_test(cwd: &std::path::Path, config_dir: &std::path::Path, name: &str, json: bool) -> anyhow::Result<i32> {
    let eff = tea_config::load_effective_in(cwd, config_dir);
    for w in &eff.warnings {
        eprintln!("config warning: {w}");
    }
    let target = name.trim();
    // Candidates: configured valid user/trusted-project servers (including
    // disabled ones: `test` is an explicit action) plus enabled plugin MCP
    // servers, with the same name precedence as runtime.
    let mut candidates: Vec<(tea_mcp::McpServerConfig, String)> = Vec::new();
    for info in tea_config::mcp_config::configured_servers(cwd, config_dir) {
        if tea_config::mcp_config::validate_server(&info.server).is_err() {
            continue;
        }
        let cfg = server_entry_to_mcp_config(&info.server);
        if candidates.iter().any(|(c, _)| c.name == cfg.name) {
            continue;
        }
        candidates.push((cfg, info.source.as_str().to_string()));
    }
    let wiring = plugin_wiring(config_dir);
    for w in &wiring.mcp_warnings {
        eprintln!("plugin warning: {w}");
    }
    for (cfg, label) in wiring.mcp.into_iter().zip(wiring.mcp_labels) {
        if candidates.iter().any(|(c, _)| c.name == cfg.name) {
            continue;
        }
        candidates.push((cfg, label));
    }
    let Some((cfg, source)) = candidates.into_iter().find(|(c, _)| c.name.trim() == target) else {
        let err = format!("MCP server `{target}` not found (configured servers: run `te mcp servers`)");
        if json {
            println!("{}", serde_json::json!({"server": target, "source": null, "connected": false, "tools": [], "error": err}));
        } else {
            eprintln!("{err}");
        }
        return Ok(1);
    };
    let transport = if cfg.url.as_deref().is_some_and(|u| !u.trim().is_empty()) { "http" } else { "stdio" };
    match tea_mcp::McpSession::connect(&cfg).await {
        Ok(session) => {
            let tools = mcp_tool_rows(&session);
            let row = serde_json::json!({
                "server": session.name,
                "source": source,
                "connected": true,
                "transport": transport,
                "server_info": session.server_info,
                "tools": tools,
                "error": serde_json::Value::Null,
            });
            session.shutdown().await;
            if json {
                println!("{row}");
            } else {
                let tools = row["tools"].as_array().cloned().unwrap_or_default();
                println!("server `{}` ({source})", cfg.name);
                print_mcp_tool_lines(&cfg.name, &tools);
            }
            Ok(0)
        }
        Err(e) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "server": cfg.name,
                        "source": source,
                        "connected": false,
                        "transport": transport,
                        "server_info": null,
                        "tools": [],
                        "error": e,
                    })
                );
            } else {
                println!("server `{}` FAILED: {e}", cfg.name);
            }
            Ok(1)
        }
    }
}

pub struct BalanceArgs {
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub json: bool,
    pub cwd: Option<PathBuf>,
}

/// `te balance`: query the provider account balance (DeepSeek only).
/// The API key stays in this process and is only sent to `api.deepseek.com`.
/// `te models --kind openai|anthropic --base-url URL [--bearer]`:
/// list the models an endpoint exposes (used by the desktop provider settings).
/// The API key comes from the environment (`TEA_API_KEY`, or the provider's
/// usual variable) and is never printed; errors go to stderr with exit code 2.
pub async fn models(kind: String, base_url: String, bearer: bool) -> anyhow::Result<i32> {
    let env_key = |names: &[&str]| -> String {
        for n in names {
            if let Ok(v) = std::env::var(n) {
                if !v.trim().is_empty() {
                    return v;
                }
            }
        }
        String::new()
    };
    let anthropic = matches!(kind.trim().to_ascii_lowercase().as_str(), "anthropic" | "claude");
    let key = if anthropic { env_key(&["TEA_API_KEY", "ANTHROPIC_API_KEY"]) } else { env_key(&["TEA_API_KEY", "OPENAI_API_KEY", "DEEPSEEK_API_KEY"]) };
    let kind_norm = if anthropic { "anthropic".to_string() } else { "openai".to_string() };
    match tea_llm::list_models(&kind_norm, &base_url, &key, bearer).await {
        Ok(models) => {
            println!(
                "{}",
                serde_json::json!({
                    "kind": kind_norm,
                    "base_url": base_url.trim().trim_end_matches('/'),
                    "models": models,
                })
            );
            Ok(0)
        }
        Err(e) => {
            eprintln!("{e}");
            Ok(2)
        }
    }
}

pub async fn balance(args: BalanceArgs) -> anyhow::Result<i32> {
    let cwd = match args.cwd.clone() {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let eff = tea_config::load_effective(&cwd);
    let provider = args.provider.clone().or_else(|| eff.config.provider.clone()).unwrap_or_else(|| "mock".to_string());
    let env_base = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let env_key = |names: &[&str]| -> String {
        for n in names {
            if let Ok(v) = std::env::var(n) {
                if !v.trim().is_empty() {
                    return v;
                }
            }
        }
        String::new()
    };
    let (base_url, key) = match provider.as_str() {
        "deepseek" => (
            args.base_url.clone().or_else(|| env_base("TEA_BASE_URL")).unwrap_or_else(|| "https://api.deepseek.com".to_string()),
            env_key(&["TEA_API_KEY", "DEEPSEEK_API_KEY", "OPENAI_API_KEY"]),
        ),
        "openai-compatible" | "openai" => {
            (args.base_url.clone().or_else(|| env_base("TEA_BASE_URL")).unwrap_or_default(), env_key(&["TEA_API_KEY", "DEEPSEEK_API_KEY", "OPENAI_API_KEY"]))
        }
        "anthropic" | "claude" => (
            args.base_url.clone().or_else(|| env_base("TEA_ANTHROPIC_BASE_URL")).unwrap_or_else(|| "https://api.anthropic.com".to_string()),
            env_key(&["TEA_API_KEY", "ANTHROPIC_API_KEY"]),
        ),
        _ => (args.base_url.clone().unwrap_or_default(), String::new()),
    };
    let report = tea_llm::balance::query_balance(&provider, &base_url, &key).await;
    if args.json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!("provider: {}", report.provider);
        if !report.base_url.is_empty() {
            println!("base_url: {}", report.base_url);
        }
        println!("supported: {}", report.supported);
        if let Some(available) = report.available {
            println!("available: {available}");
        }
        if let Some(err) = &report.error {
            println!("error: {err}");
        }
        for b in &report.balances {
            let total = b.total.map(|v| format!("{v:.2}")).unwrap_or_else(|| "?".into());
            let mut extra = Vec::new();
            if let Some(t) = b.topped_up {
                extra.push(format!("topped-up {t:.2}"));
            }
            if let Some(g) = b.granted {
                extra.push(format!("granted {g:.2}"));
            }
            if extra.is_empty() {
                println!("balance: {} {}", b.currency, total);
            } else {
                println!("balance: {} {} ({})", b.currency, total, extra.join(", "));
            }
        }
        if report.supported && report.error.is_none() && report.balances.is_empty() {
            println!("balance: (no wallet information returned)");
        }
    }
    Ok(if report.supported && report.error.is_none() {
        0
    } else if report.supported {
        1
    } else {
        2
    })
}

/// Diagnostic suffix for a stdio MCP server: env variable NAMES (never
/// values — they may hold secrets) and the configured working directory.
fn mcp_env_cwd_summary(env: &std::collections::BTreeMap<String, String>, inherit_env: bool, pass_env: &[String], cwd: Option<&std::path::Path>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if inherit_env {
        parts.push("inherits full parent env".to_string());
    } else {
        parts.push("env: baseline only".to_string());
    }
    if !pass_env.is_empty() {
        let names: Vec<&str> = pass_env.iter().map(String::as_str).collect();
        parts.push(format!("pass_env: {}", names.join(", ")));
    }
    if !env.is_empty() {
        let keys: Vec<&str> = env.keys().map(String::as_str).collect();
        parts.push(format!("env keys: {}", keys.join(", ")));
    }
    if let Some(dir) = cwd {
        parts.push(format!("cwd: {}", dir.display()));
    }
    format!(" [{}]", parts.join("; "))
}

pub fn doctor() -> anyhow::Result<i32> {
    println!("te {}", env!("CARGO_PKG_VERSION"));
    println!("os: {} {}", std::env::consts::OS, std::env::consts::ARCH);
    let cwd = std::env::current_dir()?;
    println!("cwd: {}", cwd.display());
    println!("shell: {}", if cfg!(windows) { "cmd /C" } else { "sh -c" });
    let eff = tea_config::load_effective(&cwd);
    println!("config dir: {}", tea_config::default_config_dir().display());
    println!("workspace trusted: {} (project config loaded: {})", eff.trusted, eff.project_config_loaded);
    for w in &eff.warnings {
        println!("config warning: {w}");
    }
    if let Some(p) = &eff.config.provider {
        println!("config provider: {p}");
    }
    if let Some(m) = &eff.config.model {
        println!("config model: {m}");
    }
    if let Some(pm) = eff.config.policy_mode.as_deref() {
        println!("config policy_mode: {pm}");
    }
    let config_dir = tea_config::default_config_dir();
    let grant_count = tea_config::grants_for_workspace(&config_dir, &cwd).len();
    println!(
        "permission rules: config {} + persisted grants {} ({})",
        eff.config.permissions.len(),
        grant_count,
        tea_config::approvals_path(&config_dir).display()
    );
    if !eff.verify_commands().is_empty() {
        println!("config verify commands: {}", eff.verify_commands().join(" | "));
    }
    let roles = role_models(&eff);
    let mut role_parts = Vec::new();
    if let Some(v) = &roles.planner {
        role_parts.push(format!("planner={v}"));
    }
    if let Some(v) = &roles.verifier {
        role_parts.push(format!("verifier={v}"));
    }
    if let Some(v) = &roles.summarizer {
        role_parts.push(format!("summarizer={v}"));
    }
    if let Some(v) = &roles.subagent {
        role_parts.push(format!("subagent={v}"));
    }
    if role_parts.is_empty() {
        println!("roles: single model (no per-role overrides)");
    } else {
        println!("roles: {}", role_parts.join(" "));
    }
    match verifier_model(&eff, eff.config.model.as_deref().unwrap_or("main")) {
        Some(m) => println!("verifier: enabled (model {m})"),
        None => println!("verifier: disabled"),
    }
    println!("compaction llm summary: {}", if eff.config.compaction_llm.unwrap_or(false) { "on" } else { "off" });
    {
        let layout = crate::layout_cli::rules(&cwd);
        let profiles = if layout.profiles.is_empty() { "generic".to_string() } else { layout.profiles.iter().map(|p| p.label()).collect::<Vec<_>>().join(",") };
        println!(
            "layout: mode={} profiles={} configured={} lenient={} scratch={}",
            layout.mode.as_str(),
            profiles,
            layout.configured,
            layout.lenient(),
            layout.scratch_dir
        );
    }
    match subagent_config(&eff) {
        Some(sa) => {
            let steps = if sa.max_steps == 0 { "unlimited".to_string() } else { sa.max_steps.to_string() };
            let timeout = if sa.timeout_ms == 0 { "unlimited".to_string() } else { format!("{}ms", sa.timeout_ms) };
            println!("subagent: enabled (read_only={} max_steps={} max_depth={} timeout_ms={})", sa.read_only, steps, sa.max_depth, timeout)
        }
        None => println!("subagent: disabled"),
    }
    if let Some(scope) = &eff.config.scope_allow {
        println!("config scope_allow: {}", scope.join(", "));
    }
    let kind = tea_runner::detect_project(&cwd);
    let plan = tea_runner::detect_verify_plan(&cwd);
    println!("project: {kind:?} verify_language: {}", plan.language);
    for c in &plan.commands {
        println!("  verify: {} ({:?})", c.display(), c.kind);
    }
    if plan.notes.is_empty() {
        println!("  verify notes: -");
    } else {
        println!("  verify notes: {}", plan.notes.join("; "));
    }
    let withheld = |s: &tea_lsp::LspSpec| !eff.trusted && tea_lsp::needs_trust(s);
    for s in tea_lsp::detect_lsp_specs(&cwd) {
        // `available` = found on PATH; `runnable` = `--version` actually works
        // (a rustup proxy without the component installed answers with an error).
        let runnable = if s.available && withheld(&s) { "untested".to_string() } else { (s.available && tea_lsp::spec_is_runnable(&s)).to_string() };
        println!("  lsp[{}]: {} {} available={} runnable={}", s.language, s.command, s.args.join(" "), s.available, runnable);
    }
    match tea_lsp::candidate_specs(&cwd).into_iter().find(|s| withheld(s) || tea_lsp::spec_is_runnable(s)) {
        Some(s) if withheld(&s) => {
            println!("lsp diagnostics: off — {} runs programs that the project chooses; trust this workspace first (`te trust allow`)", s.command)
        }
        Some(s) => println!("lsp diagnostics: enabled via {} ({}) — events `diagnostics/published`; override with TEA_LSP_CMD", s.command, s.language),
        None => println!("lsp diagnostics: no runnable language server — degrade to verify/build output (set TEA_LSP_CMD to override)"),
    }
    println!("tool soffice: {}", if tea_runner::find_on_path("soffice").is_some() { "available" } else { "missing" });
    for bin in ["rust-analyzer", "basedpyright-langserver", "pyright-langserver", "clangd", "cargo", "python", "python3", "cmake", "make"] {
        println!("  tool {bin}: {}", if tea_runner::find_on_path(bin).is_some() { "available" } else { "missing" });
    }
    for key in ["TEA_API_KEY", "DEEPSEEK_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY"] {
        let state = std::env::var(key).map(|v| !v.is_empty()).unwrap_or(false);
        println!("env {key}: {}", if state { "set" } else { "unset" });
    }
    println!("artifacts dir: {}", cwd.join(".tea/artifacts").display());
    let sb = tea_tools::sandbox::backend();
    println!("sandbox: {} — {}", sb.as_str(), tea_tools::sandbox::advice().unwrap_or_else(|| sb.note().to_string()));
    let web_private = std::env::var("TEA_WEB_FETCH_ALLOW_PRIVATE").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false);
    println!("web_fetch: http/https only; private/loopback hosts {}", if web_private { "ALLOWED (TEA_WEB_FETCH_ALLOW_PRIVATE set)" } else { "blocked" });
    let mcp_servers = eff.all_mcp_servers();
    if mcp_servers.is_empty() {
        println!("mcp servers: none configured");
    } else {
        for s in &mcp_servers {
            let state = if s.enabled { "" } else { " (disabled)" };
            if s.command.trim().is_empty() {
                println!("mcp server `{}`{state}: {} (http{})", s.name, s.url.as_deref().unwrap_or(""), if s.oauth.is_some() { ", oauth" } else { "" });
            } else {
                let cwd = s.cwd.as_deref().map(std::path::Path::new);
                println!("mcp server `{}`{state}: {} {}{}", s.name, s.command, s.args.join(" "), mcp_env_cwd_summary(&s.env, s.inherit_env, &s.pass_env, cwd));
            }
        }
    }
    let hooks = eff.hooks();
    if hooks.is_empty() {
        println!("hooks: none configured");
    } else {
        for h in &hooks {
            println!("hook `{}`: {} (timeout {} ms)", h.event, h.command.chars().take(80).collect::<String>(), h.timeout_ms.unwrap_or(5000));
        }
    }
    // Plugin-contributed hooks and MCP servers (installed + enabled plugins).
    let wiring = plugin_wiring(&config_dir);
    for w in wiring.hook_warnings.iter().chain(wiring.mcp_warnings.iter()) {
        println!("plugin warning: {w}");
    }
    if wiring.hooks.is_empty() {
        println!("plugin hooks: none");
    } else {
        for (h, label) in wiring.hooks.iter().zip(wiring.hook_labels.iter()) {
            println!("plugin hook `{}` ({label}): {} (timeout {} ms)", h.event, h.command.chars().take(80).collect::<String>(), h.timeout_ms.unwrap_or(5000));
        }
    }
    let mut seen_names: Vec<String> = mcp_servers.iter().map(|s| s.name.clone()).collect();
    let mut plugin_mcp_lines: Vec<String> = Vec::new();
    for (cfg, label) in wiring.mcp.iter().zip(wiring.mcp_labels.iter()) {
        if seen_names.iter().any(|n| n == &cfg.name) {
            plugin_mcp_lines.push(format!("plugin warning: MCP server `{}` from {label} skipped: name already in use", cfg.name));
            continue;
        }
        seen_names.push(cfg.name.clone());
        if cfg.command.trim().is_empty() {
            plugin_mcp_lines.push(format!(
                "plugin mcp server `{}` ({label}): {} (http{})",
                cfg.name,
                cfg.url.as_deref().unwrap_or(""),
                if cfg.oauth.is_some() { ", oauth" } else { "" }
            ));
        } else {
            plugin_mcp_lines.push(format!(
                "plugin mcp server `{}` ({label}): {} {}{}",
                cfg.name,
                cfg.command,
                cfg.args.join(" "),
                mcp_env_cwd_summary(&cfg.env, cfg.inherit_env, &cfg.pass_env, cfg.cwd.as_deref())
            ));
        }
    }
    if plugin_mcp_lines.is_empty() {
        println!("plugin mcp servers: none");
    } else {
        for line in plugin_mcp_lines {
            println!("{line}");
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_mode_defaults_to_workspace_write_and_full_access_is_explicit() {
        use tea_policy::PolicyMode;
        assert!(matches!(parse_policy_mode(None).unwrap(), PolicyMode::WorkspaceWrite), "unset --policy-mode must default to workspace-write");
        assert!(matches!(parse_policy_mode(Some("workspace-write")).unwrap(), PolicyMode::WorkspaceWrite));
        assert!(matches!(parse_policy_mode(Some("read-only")).unwrap(), PolicyMode::ReadOnly));
        assert!(matches!(parse_policy_mode(Some("full-access")).unwrap(), PolicyMode::FullAccess), "explicit full-access stays full-access");
        assert!(parse_policy_mode(Some("yolo")).unwrap_err().to_string().contains("unknown policy mode"));
    }

    #[test]
    fn policy_rules_merge_user_config_trusted_project_and_exact_grants() {
        let root = std::env::temp_dir().join(format!("tea_cli_rules_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(ws.join(".tea")).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("config.toml"),
            "[[permissions]]\naction = \"shell.exec\"\nresource = \"cargo *\"\neffect = \"allow\"\nreason = \"builds\"\n\
             [[permissions]]\naction = \"tool.x\"\nresource = \"y\"\neffect = \"nonsense\"\n",
        )
        .unwrap();
        std::fs::write(ws.join(".tea/config.toml"), "[[permissions]]\naction = \"fs.write\"\nresource = \"src/**\"\neffect = \"deny\"\n").unwrap();

        // Untrusted workspace: project rules are ignored, unknown effect skipped.
        let eff = tea_config::load_effective_in(&ws, &cfg);
        // Legacy `config.toml` was copied to `tea_config.toml` (legacy kept);
        // the legacy project `.tea/config.toml` is still read in place.
        assert!(cfg.join("tea_config.toml").is_file());
        assert!(cfg.join("config.toml").is_file());
        let rules = build_policy_rules(&ws, &cfg, &eff);
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(rules[0].scope, Scope::User);
        assert_eq!(rules[0].effect, Effect::Allow);
        assert_eq!(rules[0].reason.as_deref(), Some("builds"));

        // Trusted workspace: project rules are layered on top with Scope::Project.
        tea_config::allow_workspace(&ws, &cfg).unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let rules = build_policy_rules(&ws, &cfg, &eff);
        assert_eq!(rules.len(), 2, "{rules:?}");
        assert_eq!(rules[1].scope, Scope::Project);
        assert_eq!(rules[1].effect, Effect::Deny);
        let engine = tea_policy::PolicyEngine::new(&ws, tea_policy::PolicyMode::WorkspaceWrite, rules);
        let repo_code = engine.check_shell("cargo build");
        assert_eq!(repo_code.effect, Effect::Ask, "a wildcard rule does not cover repo-code execution");
        assert!(repo_code.rememberable && !repo_code.persistable, "{repo_code:?}");
        assert!(engine.check_path("fs.write", &ws.join("src/lib.rs")).is_denied(), "project deny applies");
        assert!(engine.check_path("fs.write", &ws.join("README.md")).is_allowed(), "mode default elsewhere");

        // Persisted grant -> exact-match allow: a literal `*` never globs.
        tea_config::add_grant(
            &cfg,
            &tea_config::GrantRecord {
                workspace: ws.display().to_string(),
                action: "shell.exec".into(),
                resource: "echo *".into(),
                tool: "shell".into(),
                created_at: "unix:1".into(),
                expires_at: None,
            },
        )
        .unwrap();
        let rules = build_policy_rules(&ws, &cfg, &eff);
        let grant = rules.iter().find(|r| r.resource == "echo *").expect("grant rule present");
        assert!(grant.exact);
        assert_eq!(grant.effect, Effect::Allow);
        let engine = tea_policy::PolicyEngine::new(&ws, tea_policy::PolicyMode::WorkspaceWrite, rules);
        assert!(engine.check_shell("echo hello").is_ask(), "literal-star grant must not widen into a glob");
        assert!(engine.check_shell("echo *").is_allowed(), "exact literal command matches grant");

        // FileGrantSink: a recorded AllowAlways lands in approvals_config.toml,
        // scoped to this workspace only.
        let sink = FileGrantSink { config_dir: cfg.clone(), workspace: ws.clone(), ttl_days: None };
        sink.record_always(&ApprovalRequest {
            call_id: "c1".into(),
            tool: "shell".into(),
            action: "shell.exec".into(),
            resource: "echo persisted".into(),
            reason: String::new(),
            preview: String::new(),
            rememberable: true,
            persistable: true,
            risk: None,
            diff: None,
        });
        assert!(cfg.join("approvals_config.toml").is_file());
        let saved = tea_config::grants_for_workspace(&cfg, &ws);
        assert!(saved.iter().any(|g| g.resource == "echo persisted" && g.tool == "shell"), "{saved:?}");
        assert!(tea_config::grants_for_workspace(&cfg, &root.join("other")).is_empty());

        // Single-grant revoke: the sink-recorded grant is #2 for this workspace
        // (after the hand-written `echo *` grant); revoking it leaves #1 usable.
        assert_eq!(saved.len(), 2);
        let removed = tea_config::revoke_grant_at(&cfg, &ws, 2).unwrap().expect("grant #2 removed");
        assert_eq!(removed.resource, "echo persisted");
        let rules = build_policy_rules(&ws, &cfg, &eff);
        let grants: Vec<&Rule> = rules.iter().filter(|r| r.exact).collect();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].resource, "echo *");
        assert!(tea_config::revoke_grant_at(&cfg, &ws, 5).unwrap().is_none());

        // Expired grants stay visible in the file but are ignored by build_policy_rules.
        tea_config::add_grant(
            &cfg,
            &tea_config::GrantRecord {
                workspace: ws.display().to_string(),
                action: "shell.exec".into(),
                resource: "echo expired".into(),
                tool: "shell".into(),
                created_at: "unix:1".into(),
                expires_at: Some(1),
            },
        )
        .unwrap();
        let rules = build_policy_rules(&ws, &cfg, &eff);
        assert!(rules.iter().all(|r| r.resource != "echo expired"), "expired grant must be ignored: {rules:?}");
        let raw = tea_config::grants_for_workspace(&cfg, &ws);
        assert!(raw.iter().any(|g| g.resource == "echo expired"), "expired grant still listed in the file");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn role_subagent_and_verifier_helpers_from_config() {
        let root = std::env::temp_dir().join(format!("tea_cli_roles_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("config.toml"),
            "planner_model = \"planner-x\"\nverifier_model = \"verifier-x\"\nsummarizer_model = \"sum-x\"\nsubagent_model = \"sub-x\"\ncompaction_llm = true\n\
             [subagent]\nread_only = false\nmax_depth = 9\nmax_steps = 0\ntimeout_ms = 5000\n",
        )
        .unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let roles = role_models(&eff);
        assert_eq!(roles.planner.as_deref(), Some("planner-x"));
        assert_eq!(roles.verifier.as_deref(), Some("verifier-x"));
        assert_eq!(roles.summarizer.as_deref(), Some("sum-x"));
        assert_eq!(roles.subagent.as_deref(), Some("sub-x"));
        assert_eq!(verifier_model(&eff, "main"), Some("verifier-x".to_string()));
        assert_eq!(eff.config.compaction_llm, Some(true));
        let sa = subagent_config(&eff).expect("subagent enabled");
        assert!(!sa.read_only);
        assert_eq!(sa.max_depth, 4, "max_depth clamped to 4");
        assert_eq!(sa.max_steps, 0, "max_steps 0 = unlimited");
        assert_eq!(sa.timeout_ms, 5000);

        // Explicit disable: verifier off, subagent off; default verifier follows verifier_model presence.
        std::fs::write(cfg.join("tea_config.toml"), "verifier_model = \"v\"\nverifier_enabled = false\n[subagent]\nenabled = false\n").unwrap();
        let eff2 = tea_config::load_effective_in(&ws, &cfg);
        assert_eq!(verifier_model(&eff2, "main"), None, "explicitly disabled");
        assert!(subagent_config(&eff2).is_none(), "subagent disabled");
        // verifier_enabled = true without verifier_model → main model is used.
        std::fs::write(cfg.join("tea_config.toml"), "verifier_enabled = true\n").unwrap();
        let eff3 = tea_config::load_effective_in(&ws, &cfg);
        assert_eq!(verifier_model(&eff3, "main"), Some("main".to_string()));
        // Default: no verifier when neither verifier_enabled nor verifier_model is set.
        std::fs::write(cfg.join("tea_config.toml"), "").unwrap();
        let eff4 = tea_config::load_effective_in(&ws, &cfg);
        assert_eq!(verifier_model(&eff4, "main"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn subagent_defaults_are_unlimited_steps_and_timeout() {
        let root = std::env::temp_dir().join(format!("tea_cli_subagent_defaults_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let sa = subagent_config(&eff).expect("subagent enabled by default");
        assert_eq!(sa.max_steps, 0, "default max_steps = 0 (unlimited)");
        assert_eq!(sa.timeout_ms, 0, "default timeout_ms = 0 (unlimited)");
        // A positive total timeout is capped at 30 minutes.
        std::fs::write(cfg.join("config.toml"), "[subagent]\ntimeout_ms = 99999999\n").unwrap();
        let eff2 = tea_config::load_effective_in(&ws, &cfg);
        assert_eq!(subagent_config(&eff2).unwrap().timeout_ms, 1_800_000);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_effective_settings_clamps_compaction_and_applies_team() {
        let root = std::env::temp_dir().join(format!("tea_cli_apply_settings_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();

        // Defaults (no [compaction]/[team]): RunConfig defaults kept, team enabled.
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let mut run_cfg = RunConfig::new("m");
        apply_effective_settings(&mut run_cfg, &eff);
        assert_eq!(run_cfg.compaction_threshold_ratio, 0.9);
        assert_eq!(run_cfg.compaction_headroom_tokens, 32_768);
        assert_eq!(run_cfg.compaction_summary_max_tokens, 2048);
        assert!(run_cfg.team_enabled, "team defaults to enabled");

        // Out-of-range values are clamped; team.enabled = false is applied.
        std::fs::write(
            cfg.join("tea_config.toml"),
            "[compaction]\nthreshold_ratio = 0.99\nheadroom_tokens = 100\nsummary_max_tokens = 99999\n[team]\nenabled = false\n",
        )
        .unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let mut run_cfg = RunConfig::new("m");
        apply_effective_settings(&mut run_cfg, &eff);
        assert_eq!(run_cfg.compaction_threshold_ratio, 0.95);
        assert_eq!(run_cfg.compaction_headroom_tokens, 1024);
        assert_eq!(run_cfg.compaction_summary_max_tokens, 16384);
        assert!(!run_cfg.team_enabled);

        // Low-side clamps too, and in-range values pass through unchanged.
        std::fs::write(cfg.join("tea_config.toml"), "[compaction]\nthreshold_ratio = 0.1\nheadroom_tokens = 9_999_999\nsummary_max_tokens = 1\n").unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let mut run_cfg = RunConfig::new("m");
        apply_effective_settings(&mut run_cfg, &eff);
        assert_eq!(run_cfg.compaction_threshold_ratio, 0.5);
        assert_eq!(run_cfg.compaction_headroom_tokens, 1_000_000);
        assert_eq!(run_cfg.compaction_summary_max_tokens, 256);
        assert!(run_cfg.team_enabled);

        std::fs::write(cfg.join("tea_config.toml"), "[compaction]\nthreshold_ratio = 0.75\nheadroom_tokens = 8192\nsummary_max_tokens = 1024\n").unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let mut run_cfg = RunConfig::new("m");
        apply_effective_settings(&mut run_cfg, &eff);
        assert_eq!(run_cfg.compaction_threshold_ratio, 0.75);
        assert_eq!(run_cfg.compaction_headroom_tokens, 8192);
        assert_eq!(run_cfg.compaction_summary_max_tokens, 1024);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_effective_settings_applies_ptc_config_and_clamps_limits() {
        let root = std::env::temp_dir().join(format!("tea_cli_apply_ptc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();

        // No [ptc]: PTC off, default limits untouched.
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let mut run_cfg = RunConfig::new("m");
        apply_effective_settings(&mut run_cfg, &eff);
        assert!(!run_cfg.ptc, "PTC defaults to off");
        assert_eq!(run_cfg.ptc_limits.timeout_ms, 120_000);
        assert_eq!(run_cfg.ptc_limits.max_subcalls, 200);
        assert_eq!(run_cfg.ptc_limits.max_parallel, 8);
        assert_eq!(run_cfg.ptc_limits.max_output_chars, 24_000);

        // Out-of-range limits are clamped into safe ranges; enabled = true turns it on.
        std::fs::write(
            cfg.join("tea_config.toml"),
            "[ptc]\nenabled = true\ntimeout_ms = 500\nmax_subcalls = 0\nmax_parallel = 1000\nmax_output_chars = 99999999\n",
        )
        .unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let mut run_cfg = RunConfig::new("m");
        apply_effective_settings(&mut run_cfg, &eff);
        assert!(run_cfg.ptc);
        assert_eq!(run_cfg.ptc_limits.timeout_ms, 1_000, "timeout clamps to >= 1s");
        assert_eq!(run_cfg.ptc_limits.max_subcalls, 1);
        assert_eq!(run_cfg.ptc_limits.max_parallel, 64);
        assert_eq!(run_cfg.ptc_limits.max_output_chars, 1_000_000);

        // In-range values pass through; a CLI --ptc (pre-set on run_cfg) wins
        // even when the config disables PTC.
        std::fs::write(
            cfg.join("tea_config.toml"),
            "[ptc]\nenabled = false\ntimeout_ms = 60000\nmax_subcalls = 40\nmax_parallel = 4\nmax_output_chars = 8000\n",
        )
        .unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let mut run_cfg = RunConfig::new("m");
        run_cfg.ptc = true; // simulates `--ptc` on the command line
        apply_effective_settings(&mut run_cfg, &eff);
        assert!(run_cfg.ptc, "CLI --ptc wins over config enabled = false");
        assert_eq!(run_cfg.ptc_limits.timeout_ms, 60_000);
        assert_eq!(run_cfg.ptc_limits.max_subcalls, 40);
        assert_eq!(run_cfg.ptc_limits.max_parallel, 4);
        assert_eq!(run_cfg.ptc_limits.max_output_chars, 8_000);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn step_timeout_defaults_to_300s_and_explicit_values_parse() {
        assert_eq!(resolve_step_timeout_ms(None), 300_000, "default per-step timeout is 300 s");
        assert_eq!(resolve_step_timeout_ms(Some(0)), 0, "explicit 0 disables the per-step limit");
        assert_eq!(resolve_step_timeout_ms(Some(45)), 45_000);
        assert_eq!(resolve_step_timeout_ms(Some(99_999)), 3_600_000, "clamped to 1 h");
    }

    #[test]
    fn preset_fills_unset_role_models_for_deepseek_only() {
        let root = std::env::temp_dir().join(format!("tea_cli_preset_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        // Balanced: planner/verifier → v4-pro, summarizer/subagent → flash.
        std::fs::write(cfg.join("config.toml"), "preset = \"balanced\"\n").unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        assert_eq!(eff.config.preset.as_deref(), Some("balanced"));
        let rm = role_models(&eff);
        assert_eq!(rm.planner.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(rm.verifier.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(rm.summarizer.as_deref(), Some("deepseek-flash"));
        assert_eq!(rm.subagent.as_deref(), Some("deepseek-flash"));
        assert_eq!(verifier_model(&eff, "deepseek-flash").as_deref(), Some("deepseek-v4-pro"));
        // Explicit role models override the preset; explicit verifier_enabled=false wins.
        std::fs::write(cfg.join("tea_config.toml"), "preset = \"balanced\"\nplanner_model = \"custom-p\"\nverifier_enabled = false\n").unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        assert_eq!(role_models(&eff).planner.as_deref(), Some("custom-p"));
        assert_eq!(verifier_model(&eff, "deepseek-flash"), None);
        // Ultimate: all v4-pro. Fast: all flash.
        std::fs::write(cfg.join("tea_config.toml"), "preset = \"ultimate\"\n").unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let rm = role_models(&eff);
        assert_eq!(rm.summarizer.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(role_models(&eff).subagent.as_deref(), Some("deepseek-v4-pro"));
        std::fs::write(cfg.join("tea_config.toml"), "preset = \"fast\"\n").unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        assert_eq!(role_models(&eff).planner.as_deref(), Some("deepseek-flash"));
        assert_eq!(verifier_model(&eff, "deepseek-flash").as_deref(), Some("deepseek-flash"));
        // Preset only applies to the DeepSeek provider.
        std::fs::write(cfg.join("tea_config.toml"), "preset = \"balanced\"\nprovider = \"mock\"\n").unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        assert_eq!(role_models(&eff).planner, None);
        assert_eq!(verifier_model(&eff, "mock"), None);
        // Unknown preset → warning + ignored.
        std::fs::write(cfg.join("tea_config.toml"), "preset = \"turbo\"\n").unwrap();
        let eff = tea_config::load_effective_in(&ws, &cfg);
        assert_eq!(eff.config.preset, None);
        assert!(eff.warnings.iter().any(|w| w.contains("preset `turbo`")), "{:?}", eff.warnings);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn approval_answers_parse_and_respect_rememberable() {
        use tea_core::ApprovalDecision as D;
        assert_eq!(parse_approval_answer("o", true), Some(D::AllowOnce));
        assert_eq!(parse_approval_answer("y", false), Some(D::AllowOnce));
        assert_eq!(parse_approval_answer("s", true), Some(D::AllowSession));
        assert_eq!(parse_approval_answer("session", false), Some(D::AllowOnce));
        assert_eq!(parse_approval_answer("a", true), Some(D::AllowAlways));
        assert_eq!(parse_approval_answer("ALWAYS", false), Some(D::AllowOnce));
        assert_eq!(parse_approval_answer("d", true), Some(D::Deny { feedback: None }));
        assert_eq!(parse_approval_answer("d use another file", true), Some(D::Deny { feedback: Some("use another file".into()) }));
        assert_eq!(parse_approval_answer("deny nope", true), Some(D::Deny { feedback: Some("nope".into()) }));
        assert_eq!(parse_approval_answer("maybe", true), None);
        assert_eq!(parse_approval_answer("", true), None);
    }

    fn plugin_wiring_root(name: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("tea_cli_plugin_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        (root, ws, cfg)
    }

    fn write_plugin(cfg: &std::path::Path, name: &str, manifest: &str) {
        let dir = cfg.join("plugins").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.json"), manifest).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn imported_claude_hook_blocks_shell_and_native_hook_keeps_tea_names() {
        use tea_core::{CommandHookRunner, HookEvent, HookRunner};
        use tea_workspace::plugins;
        let (root, ws, cfg) = plugin_wiring_root("claude_hook");
        let src = root.join("source");
        std::fs::create_dir_all(src.join(".claude-plugin")).unwrap();
        let guard = r#"if grep -q '"tool_name":"Bash"'; then echo blocked; exit 2; fi"#;
        let plugin = serde_json::json!({
            "name": "guard",
            "hooks": {"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":guard}]}]}
        });
        std::fs::write(src.join(".claude-plugin/plugin.json"), plugin.to_string()).unwrap();
        plugins::install(&ws, &cfg, None, src.to_str(), None).unwrap();
        plugins::set_enabled(&cfg, "guard", true).unwrap();
        write_plugin(&cfg, "native", r#"{"name":"native","hooks":[{"event":"pre_tool","command":"cat"}]}"#);
        plugins::set_enabled(&cfg, "native", true).unwrap();
        let runner = CommandHookRunner { workspace: ws, hooks: plugin_wiring(&cfg).hooks };
        let event = HookEvent::PreTool { call_id: "1".into(), tool: "shell".into(), args: serde_json::json!({"command":"echo ok"}) };
        let results = runner.run(&event).await;
        assert_eq!(results.len(), 2, "{results:?}");
        assert_eq!(results[0].block.as_deref(), Some("blocked"), "{results:?}");
        let native: serde_json::Value = serde_json::from_str(&results[1].stdout_head).unwrap();
        assert_eq!(native["hook_event_name"], "pre_tool");
        assert_eq!(native["tool_name"], "shell");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn plugin_hooks_and_mcp_are_wired_validated_and_disableable() {
        use tea_core::{CommandHookRunner, HookEvent, HookRunner};
        let (root, ws, cfg) = plugin_wiring_root("wire");
        std::fs::write(
            cfg.join("config.toml"),
            "[[hooks]]\nevent = \"turn_end\"\ncommand = \"echo cfg\"\n\n[[mcp.servers]]\nname = \"pfake\"\ncommand = \"user-pfake\"\n",
        )
        .unwrap();
        write_plugin(
            &cfg,
            "hookplug",
            r#"{
              "name": "hookplug", "version": "1.0.0", "description": "wiring test",
              "hooks": [
                {"event": "pre_tool", "command": "exit 2", "matcher": "shell", "timeout_ms": 1500},
                {"event": "bogus", "command": "echo nope"}
              ],
              "mcp": [
                {"name": "pfake", "command": "plugin-pfake"},
                {"name": "httpfake", "url": "http://127.0.0.1:1/mcp", "timeout_ms": 1000},
                {"name": "badboth", "command": "x", "url": "http://127.0.0.1:1/mcp"},
                {"name": "", "command": "x"},
                "not-an-object"
              ]
            }"#,
        );
        write_plugin(
            &cfg,
            "second",
            r#"{
              "name": "second", "version": "1.0.0", "description": "second plugin",
              "mcp": [{"name": "pfake2", "command": "plugin2-pfake", "args": ["--stdio"], "inherit_env": true, "pass_env": ["GITHUB_TOKEN", "HTTPS_PROXY"]}]
            }"#,
        );
        // An invalid pass_env name skips that plugin MCP entry with a warning.
        write_plugin(&cfg, "badpass", r#"{"name":"badpass","mcp":[{"name":"badenvpass","command":"x","pass_env":["A=B"]}]}"#);
        // A plugin whose manifest fails validation is skipped as a whole
        // (empty hook command) and contributes nothing.
        write_plugin(&cfg, "brokenplug", r#"{"name":"brokenplug","hooks":[{"event":"post_tool","command":"   "}]}"#);
        let eff = tea_config::load_effective_in(&ws, &cfg);

        let wiring = plugin_wiring(&cfg);
        assert_eq!(wiring.hooks.len(), 1, "{:?}", wiring.hooks);
        assert_eq!(wiring.hooks[0].event, "pre_tool");
        assert_eq!(wiring.hooks[0].command, "exit 2");
        assert_eq!(wiring.hooks[0].matcher.as_deref(), Some("shell"));
        assert_eq!(wiring.hooks[0].timeout_ms, Some(1500));
        assert_eq!(wiring.hook_labels, vec!["plugin:hookplug, matcher=shell".to_string()]);
        assert!(wiring.hook_warnings.iter().any(|w| w.contains("unknown event `bogus`")), "{:?}", wiring.hook_warnings);
        assert!(!wiring.hook_labels.iter().any(|l| l.contains("brokenplug")), "{:?}", wiring.hook_labels);

        let mcp_names: Vec<&str> = wiring.mcp.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(mcp_names, vec!["pfake", "httpfake", "pfake2"], "{mcp_names:?}");
        assert!(wiring.mcp[1].url.as_deref() == Some("http://127.0.0.1:1/mcp") && wiring.mcp[1].command.is_empty());
        assert_eq!(wiring.mcp[2].args, vec!["--stdio".to_string()]);
        assert!(!wiring.mcp[0].inherit_env && wiring.mcp[0].pass_env.is_empty(), "inherit_env defaults to false");
        assert!(wiring.mcp[2].inherit_env, "plugin inherit_env must pass through");
        assert_eq!(wiring.mcp[2].pass_env, vec!["GITHUB_TOKEN".to_string(), "HTTPS_PROXY".to_string()]);
        assert_eq!(wiring.mcp_warnings.len(), 4, "{:?}", wiring.mcp_warnings);
        assert!(wiring.mcp_warnings.iter().any(|w| w.contains("`badboth`") && w.contains("exactly one")));
        assert!(wiring.mcp_warnings.iter().any(|w| w.contains("empty name")));
        assert!(wiring.mcp_warnings.iter().any(|w| w.contains("invalid entry")));
        assert!(wiring.mcp_warnings.iter().any(|w| w.contains("invalid pass_env name `A=B`")), "{:?}", wiring.mcp_warnings);
        assert!(wiring.mcp_labels.iter().all(|l| l.starts_with("plugin:")));

        // Config hooks come first, then the plugin hook.
        let specs = hook_specs_in(&eff, &cfg);
        assert_eq!(specs.len(), 2, "{specs:?}");
        assert_eq!(specs[0].event, "turn_end");
        assert_eq!(specs[1].matcher.as_deref(), Some("shell"));

        // The user-level MCP server `pfake` wins over the plugin's `pfake`.
        let mcps = mcp_server_configs_in(&eff, &cfg);
        let names: Vec<&str> = mcps.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["pfake", "httpfake", "pfake2"], "{names:?}");
        assert_eq!(mcps[0].command, "user-pfake");
        assert!(!mcps[0].inherit_env && mcps[0].pass_env.is_empty());
        assert!(mcps[2].inherit_env && mcps[2].pass_env.len() == 2, "plugin env policy must reach McpServerConfig");

        // The plugin's pre_tool hook (matcher `shell`, command `exit 2`) really
        // blocks shell calls through the shared hook runner and ignores others.
        let runner = CommandHookRunner { hooks: specs.clone(), workspace: ws.clone() };
        let blocked = runner.run(&HookEvent::PreTool { call_id: "c1".into(), tool: "shell".into(), args: serde_json::json!({}) }).await;
        assert_eq!(blocked.len(), 1, "{blocked:?}");
        assert!(blocked[0].block.is_some(), "plugin pre_tool hook must block shell: {:?}", blocked[0]);
        let other = runner.run(&HookEvent::PreTool { call_id: "c2".into(), tool: "read".into(), args: serde_json::json!({}) }).await;
        assert!(other.is_empty(), "matcher must skip non-matching tools: {other:?}");

        // Disabling the plugins removes both their hooks and their MCP servers.
        std::fs::write(cfg.join("plugins").join("state.json"), r#"{"hookplug": false, "second": false}"#).unwrap();
        let disabled = plugin_wiring(&cfg);
        assert!(disabled.hooks.is_empty() && disabled.mcp.is_empty(), "{disabled:?}");
        assert_eq!(hook_specs_in(&eff, &cfg).len(), 1, "only the config hook remains");
        let mcps = mcp_server_configs_in(&eff, &cfg);
        assert_eq!(mcps.len(), 1, "{mcps:?}");
        assert_eq!(mcps[0].name, "pfake");
        assert_eq!(mcps[0].command, "user-pfake");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn headless_resume_repairs_orphaned_tool_calls() {
        let root = std::env::temp_dir().join(format!("tea_cli_resume_orphan_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let path = root.join("events.jsonl");
        {
            let mut log = EventLog::with_file("ses_orphan", &path).unwrap();
            log.emit("session/created", serde_json::json!({"cwd": ws.display().to_string(), "model": "mock", "provider": "mock"}));
            log.emit("message/user", serde_json::json!({"content": "run a command"}));
            // Crash right after the assistant message: no tool/call, no tool/result.
            log.emit(
                "message/assistant",
                serde_json::json!({
                    "blocks": [
                        {"type": "text", "text": "running"},
                        {"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "echo hi"}}
                    ]
                }),
            );
        }
        assert_eq!(EventLog::replay(&path).unwrap().orphan_calls(), vec!["c1".to_string()]);

        let log = replay_resumed_log(&path, &ws, "mock", "mock", "headless").unwrap();
        assert!(log.orphan_calls().is_empty(), "resume must repair orphaned tool calls");
        let repaired: Vec<_> = log.events().iter().filter(|e| e.kind == "tool/result").collect();
        assert_eq!(repaired.len(), 1);
        assert_eq!(repaired[0].data["call_id"], "c1");
        assert_eq!(repaired[0].data["status"], "unknown");
        let resumed = log.events().iter().find(|e| e.kind == "session/resumed").expect("session/resumed event");
        assert_eq!(resumed.data["transport"], "headless");
        assert_eq!(resumed.data["recovered_orphan_calls"], serde_json::json!(["c1"]));

        // Projected history is protocol-valid: the assistant tool_call is
        // followed by a matching (error) tool result block.
        let msgs = tea_session::resume_state(log.events()).messages;
        assert_eq!(msgs.len(), 3, "{msgs:?}");
        match &msgs[2].content[0] {
            tea_protocol::Block::ToolResult { call_id, is_error, .. } => {
                assert_eq!(call_id, "c1");
                assert!(*is_error);
            }
            other => panic!("expected tool result, got {other:?}"),
        }
        // The repair was persisted: replaying again finds no orphans left.
        assert!(EventLog::replay(&path).unwrap().orphan_calls().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_and_config_mcp_env_and_cwd_are_wired() {
        let (root, ws, cfg) = plugin_wiring_root("envcwd");
        std::fs::write(
            cfg.join("config.toml"),
            "[[mcp.servers]]\nname = \"cfgmcp\"\ncommand = \"cfg-cmd\"\ncwd = \"tools/server\"\ninherit_env = true\npass_env = [\"CFG_PASS\"]\n[mcp.servers.env]\nCFG_KEY = \"cfg-secret\"\n",
        )
        .unwrap();
        let abs_dir = std::env::temp_dir().join("tea_abs_mcp_dir");
        let manifest = serde_json::json!({
            "name": "envplug",
            "version": "1.0.0",
            "description": "env/cwd wiring test",
            "mcp": [
                {
                    "name": "psrv",
                    "command": "plugin-cmd",
                    "args": ["--env-tool"],
                    "env": {"PLUGIN_TOKEN": "s3cret-value", "PLUGIN_MODE": "readonly"},
                    "cwd": "server_dir"
                },
                {"name": "abs", "command": "plugin-cmd2", "cwd": abs_dir.display().to_string()},
                {"name": "badenv", "command": "x", "env": {"A=B": "v"}},
                {"name": "badcwd", "command": "x", "cwd": "a\u{0000}b"}
            ]
        });
        write_plugin(&cfg, "envplug", &manifest.to_string());

        let wiring = plugin_wiring(&cfg);
        let names: Vec<&str> = wiring.mcp.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["psrv", "abs"], "warnings: {:?}", wiring.mcp_warnings);
        let psrv = &wiring.mcp[0];
        assert_eq!(psrv.args, vec!["--env-tool"]);
        assert_eq!(psrv.env.get("PLUGIN_TOKEN").map(String::as_str), Some("s3cret-value"));
        assert_eq!(psrv.env.get("PLUGIN_MODE").map(String::as_str), Some("readonly"));
        let want_cwd = cfg.join("plugins").join("envplug").join("server_dir");
        assert_eq!(psrv.cwd.as_deref(), Some(want_cwd.as_path()), "relative plugin cwd resolves against the plugin dir");
        assert_eq!(wiring.mcp[1].cwd.as_deref(), Some(abs_dir.as_path()));
        assert!(wiring.mcp_warnings.iter().any(|w| w.contains("`badenv`") && w.contains("invalid env entry")), "{:?}", wiring.mcp_warnings);
        assert!(wiring.mcp_warnings.iter().any(|w| w.contains("`badcwd`") && w.contains("cwd contains a NUL byte")), "{:?}", wiring.mcp_warnings);

        // Config-level entries carry env/cwd straight through to the MCP config.
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let mcps = mcp_server_configs_in(&eff, &cfg);
        let cfgmcp = mcps.iter().find(|m| m.name == "cfgmcp").expect("cfgmcp");
        assert_eq!(cfgmcp.env.get("CFG_KEY").map(String::as_str), Some("cfg-secret"));
        assert_eq!(cfgmcp.cwd.as_deref(), Some(std::path::Path::new("tools/server")));
        assert!(cfgmcp.inherit_env, "config inherit_env must pass through");
        assert_eq!(cfgmcp.pass_env, vec!["CFG_PASS".to_string()]);
        let psrv2 = mcps.iter().find(|m| m.name == "psrv").expect("psrv in merged configs");
        assert_eq!(psrv2.cwd.as_deref(), Some(want_cwd.as_path()));
        assert_eq!(psrv2.env.get("PLUGIN_TOKEN").map(String::as_str), Some("s3cret-value"));
        assert!(!psrv2.inherit_env && psrv2.pass_env.is_empty(), "plugin defaults: no inheritance, no pass_env");

        // Doctor/`mcp list` summary shows the env policy, env key names only
        // (never values) and cwd.
        let summary = mcp_env_cwd_summary(&psrv.env, psrv.inherit_env, &psrv.pass_env, psrv.cwd.as_deref());
        assert!(summary.contains("env: baseline only"), "{summary}");
        assert!(summary.contains("env keys: PLUGIN_MODE, PLUGIN_TOKEN"), "{summary}");
        assert!(summary.contains("cwd:"), "{summary}");
        assert!(!summary.contains("s3cret-value"), "diagnostics must never print env values: {summary}");
        let cfg_summary = mcp_env_cwd_summary(&cfgmcp.env, cfgmcp.inherit_env, &cfgmcp.pass_env, cfgmcp.cwd.as_deref());
        assert!(cfg_summary.contains("inherits full parent env"), "{cfg_summary}");
        assert!(cfg_summary.contains("pass_env: CFG_PASS"), "{cfg_summary}");
        assert!(cfg_summary.contains("env keys: CFG_KEY"), "{cfg_summary}");
        assert!(!cfg_summary.contains("cfg-secret"), "diagnostics must never print env values: {cfg_summary}");
        assert_eq!(mcp_env_cwd_summary(&Default::default(), false, &[], None), " [env: baseline only]");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sessions_delete_removes_session_and_errors_on_missing_or_traversal() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("tea_cli_sessions_delete_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        // Isolate the Tea home so nothing touches the real `~/.tea`.
        std::env::set_var("TEA_CONFIG_DIR", &cfg);
        let new_root = tea_workspace::sessions::sessions_root_in(&cfg, &ws);
        let legacy_root = tea_workspace::sessions::legacy_sessions_root(&ws);
        assert_ne!(new_root, legacy_root);
        assert!(new_root.ends_with("sessions"));

        for sid in ["ses_keep", "ses_del_json", "ses_del_text"] {
            let dir = new_root.join(sid);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("events.jsonl"), "{}\n").unwrap();
        }
        std::fs::create_dir_all(new_root.join("ses_del_json/nested")).unwrap();
        std::fs::write(new_root.join("ses_del_json/nested/artifact.txt"), "x").unwrap();
        // A legacy-only session and a stale legacy duplicate.
        for sid in ["ses_del_legacy", "ses_keep"] {
            let dir = legacy_root.join(sid);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("events.jsonl"), "{}\n").unwrap();
        }

        // JSON mode: removes the directory tree from the Tea home and keeps other sessions.
        let code = sessions(SessionsArgs {
            cmd: SessionsAction::Delete { session: "ses_del_json".to_string(), timeout: 5000, no_cascade: false, json: true },
            cwd: Some(ws.clone()),
        })
        .unwrap();
        assert_eq!(code, 0);
        assert!(!new_root.join("ses_del_json").exists(), "delete must remove the session directory");
        assert!(new_root.join("ses_keep/events.jsonl").is_file(), "other sessions stay intact");

        // Human mode also succeeds.
        let code = sessions(SessionsArgs {
            cmd: SessionsAction::Delete { session: "ses_del_text".to_string(), timeout: 5000, no_cascade: false, json: false },
            cwd: Some(ws.clone()),
        })
        .unwrap();
        assert_eq!(code, 0);
        assert!(!new_root.join("ses_del_text").exists());

        // Legacy fallback: deletes the session from `<workspace>/.tea/sessions`.
        let code = sessions(SessionsArgs {
            cmd: SessionsAction::Delete { session: "ses_del_legacy".to_string(), timeout: 5000, no_cascade: false, json: true },
            cwd: Some(ws.clone()),
        })
        .unwrap();
        assert_eq!(code, 0);
        assert!(!legacy_root.join("ses_del_legacy").exists(), "legacy-only session must be deleted too");

        // Deleting a new-root session also clears a stale legacy duplicate.
        let code = sessions(SessionsArgs {
            cmd: SessionsAction::Delete { session: "ses_keep".to_string(), timeout: 5000, no_cascade: false, json: true },
            cwd: Some(ws.clone()),
        })
        .unwrap();
        assert_eq!(code, 0);
        assert!(!new_root.join("ses_keep").exists());
        assert!(!legacy_root.join("ses_keep").exists(), "stale legacy duplicate must not resurface");
        for dir in [&new_root, &legacy_root] {
            let dir = dir.join("ses_keep");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("events.jsonl"), "{}\n").unwrap();
        }

        // Missing and traversal ids surface as errors (main exits non-zero).
        let missing = sessions(SessionsArgs {
            cmd: SessionsAction::Delete { session: "ses_missing".to_string(), timeout: 5000, no_cascade: false, json: false },
            cwd: Some(ws.clone()),
        });
        assert!(missing.is_err());
        let traversal = sessions(SessionsArgs {
            cmd: SessionsAction::Delete { session: "../sessions/ses_keep".to_string(), timeout: 5000, no_cascade: false, json: true },
            cwd: Some(ws.clone()),
        });
        assert!(traversal.is_err());
        assert!(new_root.join("ses_keep/events.jsonl").is_file(), "failed deletes must not touch files");

        // `--no-cascade` / custom timeout still delete cleanly.
        let code = sessions(SessionsArgs {
            cmd: SessionsAction::Delete { session: "ses_keep".to_string(), timeout: 0, no_cascade: true, json: true },
            cwd: Some(ws.clone()),
        })
        .unwrap();
        assert_eq!(code, 0);
        assert!(!new_root.join("ses_keep").exists());
        let _ = std::fs::remove_dir_all(&root);
        std::env::remove_var("TEA_CONFIG_DIR");
    }

    #[test]
    fn resolve_session_path_reads_new_root_migrates_legacy_and_honors_explicit_paths() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("tea_cli_sessions_resolve_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::env::set_var("TEA_CONFIG_DIR", &cfg);
        let new_root = tea_workspace::sessions::sessions_root_in(&cfg, &ws);
        let legacy_root = tea_workspace::sessions::legacy_sessions_root(&ws);

        // New-root session.
        let new_events = new_root.join("ses_new").join("events.jsonl");
        std::fs::create_dir_all(new_events.parent().unwrap()).unwrap();
        std::fs::write(&new_events, "{}\n").unwrap();
        assert_eq!(resolve_session_path(&ws, "ses_new").unwrap(), new_events);

        // Legacy-only session resolves and is migrated into the Tea home.
        let legacy_dir = legacy_root.join("ses_legacy");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(legacy_dir.join("events.jsonl"), "{}\n").unwrap();
        let resolved = resolve_session_path(&ws, "ses_legacy").unwrap();
        assert_eq!(resolved, new_root.join("ses_legacy").join("events.jsonl"));
        assert!(resolved.is_file());
        assert!(!legacy_dir.exists(), "legacy session directory is moved to the home");

        // Explicit events.jsonl path (absolute or relative to cwd) still works.
        let explicit = root.join("explicit.jsonl");
        std::fs::write(&explicit, "{}\n").unwrap();
        assert_eq!(resolve_session_path(&ws, explicit.to_str().unwrap()).unwrap(), explicit);
        let rel = ws.join("sub/events.jsonl");
        std::fs::create_dir_all(rel.parent().unwrap()).unwrap();
        std::fs::write(&rel, "{}\n").unwrap();
        assert_eq!(resolve_session_path(&ws, "sub/events.jsonl").unwrap(), rel);

        let err = resolve_session_path(&ws, "ses_missing").unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
        std::env::remove_var("TEA_CONFIG_DIR");
    }

    #[test]
    fn mcp_server_configs_skip_disabled_servers_and_keep_reserved_names_from_plugins() {
        let (root, ws, cfg) = plugin_wiring_root("disabled");
        std::fs::write(
            cfg.join("mcp_config.toml"),
            "[[servers]]\nname = \"on\"\ncommand = \"user-on\"\n[[servers]]\nname = \"off\"\ncommand = \"user-off\"\nenabled = false\n[[servers]]\nname = \"broken\"\nenabled = false\n",
        )
        .unwrap();
        write_plugin(
            &cfg,
            "p1",
            r#"{
              "name": "p1", "version": "1.0.0", "description": "disabled-name reservation",
              "mcp": [
                {"name": "on", "command": "plugin-on"},
                {"name": "off", "command": "plugin-off"},
                {"name": "fresh", "command": "plugin-fresh"}
              ]
            }"#,
        );
        let eff = tea_config::load_effective_in(&ws, &cfg);
        let enabled: Vec<String> = eff.mcp_servers().into_iter().map(|s| s.name).collect();
        assert_eq!(enabled, vec!["on"], "disabled servers are excluded from mcp_servers()");
        let all: Vec<String> = eff.all_mcp_servers().into_iter().map(|s| s.name).collect();
        assert_eq!(all, vec!["on", "off"], "all_mcp_servers() keeps disabled valid entries only");
        assert!(eff.warnings.iter().any(|w| w.contains("`broken`") && w.contains("empty command")), "{:?}", eff.warnings);

        let mcps = mcp_server_configs_in(&eff, &cfg);
        let names: Vec<&str> = mcps.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["on", "fresh"], "disabled `off` stays disabled and still reserves its name from the plugin: {names:?}");
        assert_eq!(mcps[0].command, "user-on");
        assert_eq!(mcps[1].command, "plugin-fresh");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mcp_helpers_parse_env_flags_and_json_config() {
        let env = parse_env_flags(&["API_TOKEN=a=b".to_string(), "MODE=readonly".to_string()]).unwrap();
        assert_eq!(env.get("API_TOKEN").map(String::as_str), Some("a=b"));
        assert_eq!(env.get("MODE").map(String::as_str), Some("readonly"));
        assert!(parse_env_flags(&["NO_EQUALS".to_string()]).unwrap_err().contains("KEY=VALUE"));
        assert!(parse_env_flags(&["=value".to_string()]).unwrap_err().contains("empty key"));

        let parsed = parse_server_entry_json(r#"{"command":"npx","args":["-y","pkg"],"enabled":false}"#, Some("docs")).unwrap();
        assert_eq!(parsed.name, "docs");
        assert_eq!(parsed.command, "npx");
        assert_eq!(parsed.args, vec!["-y", "pkg"]);
        assert!(!parsed.enabled);
        let defaulted = parse_server_entry_json(r#"{"command":"x"}"#, Some("plain")).unwrap();
        assert!(defaulted.enabled, "enabled defaults to true when omitted from JSON");
        assert!(parse_server_entry_json(r#"{"command":"x","bogus":1}"#, Some("x")).unwrap_err().contains("bogus"));
        assert!(parse_server_entry_json(r#"[1,2]"#, None).unwrap_err().contains("JSON object"));

        // @file input reads the JSON from disk.
        let root = std::env::temp_dir().join(format!("tea_cli_mcp_json_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("server.json");
        let json = r#"{"name":"fromfile","url":"https://example.com/mcp"}"#;
        // Windows PowerShell writes UTF-16 with a byte order mark.
        let utf16: Vec<u8> = format!("\u{feff}{json}\r\n").encode_utf16().flat_map(u16::to_le_bytes).collect();
        for bytes in [json.as_bytes(), &utf16] {
            std::fs::write(&path, bytes).unwrap();
            let from_file = parse_server_entry_json(&format!("@{}", path.display()), None).unwrap();
            assert_eq!(from_file.name, "fromfile");
            assert_eq!(from_file.url.as_deref(), Some("https://example.com/mcp"));
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
#[path = "run_props.rs"]
mod props;
