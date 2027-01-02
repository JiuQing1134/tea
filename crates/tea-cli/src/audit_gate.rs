//! CLI integration for the opt-in `tea-audit` plugin.
//!
//! The audit engine is **not compiled into Tea**: its source lives in the
//! standalone `plugins/tea-audit` crate, is built on demand when the user
//! installs the plugin (Settings → Plugins → Security audit plugin) and runs as
//! the `tea-audit-plugin` binary spoken to over JSON
//! (`tea_workspace::plugins::call_audit_plugin`). This module keeps the CLI-side
//! helpers:
//!
//! * [`resolve_audit_target`] / [`is_mock_provider`] — resolve the provider and
//!   model the same way `te run` does (explicit arg → env → effective config →
//!   `mock`), preferring the summarizer-role model when configured. Used both
//!   to skip audits for the offline `mock` provider and by `te __llm_complete`.
//! * [`run_llm_complete`] — the hidden `te __llm_complete` command the plugin
//!   engine invokes for every model call (it inherits Tea's provider stack, so
//!   the plugin needs no HTTP client or provider configuration of its own).
//! * [`gate_install`] / [`gate_install_mcp`] — run the plugin gate for an
//!   installed skill/plugin directory or MCP entry. Dormant
//!   ([`InstallGateOutcome::SkippedDisabled`]) unless the plugin is installed,
//!   its engine compiled and it is enabled; skipped for the mock provider;
//!   fail-closed on any engine error.
//! * [`report_install_gate`] — print the outcome and return the exit code
//!   (0 = continue, 2 = blocked). `TEA_AUDIT_ALLOW_ONCE=1` is the CLI equivalent
//!   of choosing "允许本次".

use crate::config::AppConfig;
use futures_util::StreamExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tea_llm::claude;
use tea_llm::provider::{ModelRequest, Provider, StreamEvent};
use tea_protocol::Message;
use tokio_util::sync::CancellationToken;

/// Audit ledger file inside the Tea config directory.
pub const AUDIT_LEDGER_FILE: &str = "audit_config.json";

/// Source label recorded on MCP artifacts built from `mcp_config.toml` entries.
/// Kept constant so `te mcp add` and `te audit rescan mcp` hash identically.
pub const MCP_CONFIG_SOURCE: &str = "mcp_config";

/// Timeout for one audit model call.
const AUDIT_CALL_TIMEOUT_SECS: u64 = 30;

/// Maximum output tokens requested from the audit model.
const AUDIT_MAX_OUTPUT_TOKENS: u32 = 1024;

/// Path of the audit ledger under the active Tea config dir.
pub fn audit_ledger_path() -> PathBuf {
    tea_config::default_config_dir().join(AUDIT_LEDGER_FILE)
}

// ---------------------------------------------------------------------------
// Provider / model resolution
// ---------------------------------------------------------------------------

/// Resolved provider/model used for audit model calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditModelTarget {
    pub provider: String,
    pub model: String,
    pub base_url: Option<String>,
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Resolve the audit provider/model: explicit argument → `TEA_PROVIDER` /
/// `TEA_MODEL` env → effective config (`summarizer_model` first, else the main
/// model; role presets apply like `te run`) → default `mock`.
pub fn resolve_audit_target(provider: Option<String>, model: Option<String>, base_url: Option<String>) -> AuditModelTarget {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let eff = tea_config::load_effective(&cwd);
    let provider = provider
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .or_else(|| non_empty_env("TEA_PROVIDER"))
        .or_else(|| eff.config.provider.clone().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()))
        .unwrap_or_else(|| "mock".to_string());
    let summarizer = crate::run::role_models(&eff).summarizer;
    let model = model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .or_else(|| non_empty_env("TEA_MODEL"))
        .or(summarizer)
        .or_else(|| eff.config.model.clone().map(|m| m.trim().to_string()).filter(|m| !m.is_empty()));
    let cfg = AppConfig::resolve(provider, model, base_url, Some(0.0), None);
    AuditModelTarget { provider: cfg.provider, model: cfg.model, base_url: cfg.base_url }
}

/// True when the resolved provider is the offline `mock` provider.
pub fn is_mock_provider(provider: &str) -> bool {
    provider.trim().eq_ignore_ascii_case("mock")
}

/// Build the model closure backed by the configured provider.
///
/// `mock` (or no configured provider) yields a closure that always fails with
/// `no audit model configured (mock provider)` — install callers check
/// [`is_mock_provider`] first and skip the audit instead of pretending the
/// deterministic scan was a full model audit.
pub type AuditLlmFn = Box<dyn FnMut(&str, &str) -> Result<String, String> + Send>;

/// Build the model closure from an already-resolved [`AuditModelTarget`].
pub fn llm_for_target(target: &AuditModelTarget) -> AuditLlmFn {
    if is_mock_provider(&target.provider) {
        return Box::new(|_system: &str, _user: &str| Err("no audit model configured (mock provider)".to_string()));
    }
    let app = AppConfig::resolve(target.provider.clone(), Some(target.model.clone()), target.base_url.clone(), Some(0.0), Some(AUDIT_MAX_OUTPUT_TOKENS));
    // A configuration error (missing API key, bad base URL, unknown provider)
    // is returned from the closure on each call so the audit engine records an
    // `audit_failed` suspicious verdict and the gate blocks with an explanation.
    let built = app.build_provider().map_err(|e| format!("{e:#}"));
    let mut state = CliAuditLlm { provider: built, model: target.model.clone(), runtime: OnceLock::new() };
    Box::new(move |system: &str, user: &str| state.call(system, user))
}

struct CliAuditLlm {
    provider: Result<Arc<dyn Provider>, String>,
    model: String,
    runtime: OnceLock<tokio::runtime::Runtime>,
}

impl CliAuditLlm {
    fn runtime(&self) -> Result<&tokio::runtime::Runtime, String> {
        if let Some(rt) = self.runtime.get() {
            return Ok(rt);
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("failed to start audit runtime: {e}"))?;
        let _ = self.runtime.set(rt);
        self.runtime.get().ok_or_else(|| "failed to start audit runtime".to_string())
    }

    fn call(&mut self, system: &str, user: &str) -> Result<String, String> {
        let provider = match &self.provider {
            Ok(p) => p.clone(),
            Err(e) => return Err(e.clone()),
        };
        let model = self.model.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if matches!(handle.runtime_flavor(), tokio::runtime::RuntimeFlavor::MultiThread) => {
                // `te`'s `#[tokio::main]` is a multi-thread runtime. `block_in_place`
                // exits the runtime context on this thread so the nested `block_on`
                // runs the request without a "cannot start a runtime from within a
                // runtime" panic.
                tokio::task::block_in_place(|| handle.block_on(call_audit_model(provider, model, system, user)))
            }
            Ok(_) => {
                // A current-thread runtime cannot block its driver thread; run this
                // one call on a helper thread with its own current-thread runtime.
                let sys = system.to_string();
                let usr = user.to_string();
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("failed to start audit runtime: {e}"))?;
                    rt.block_on(call_audit_model(provider, model, &sys, &usr))
                })
                .join()
                .map_err(|_| "audit model worker thread panicked".to_string())?
            }
            Err(_) => {
                let rt = self.runtime()?;
                rt.block_on(call_audit_model(provider, model, system, user))
            }
        }
    }
}

async fn call_audit_model(provider: Arc<dyn Provider>, model: String, system: &str, user: &str) -> Result<String, String> {
    let effort = claude::effort_for_short_answer(&model, None);
    let req = ModelRequest {
        max_output_tokens: Some(claude::max_tokens_for_answer(&model, effort.as_deref(), AUDIT_MAX_OUTPUT_TOKENS)),
        model,
        messages: vec![Message::system(system), Message::user(user)],
        tools: Vec::new(),
        temperature: Some(0.0),
        reasoning_effort: effort,
    };
    let fut = async {
        let mut stream = provider.stream(req, CancellationToken::new()).await.map_err(|e| format!("audit model call failed: {e}"))?;
        let mut text = String::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(StreamEvent::TextDelta { text: t }) => text.push_str(&t),
                Ok(_) => {}
                Err(e) => return Err(format!("audit model stream failed: {e}")),
            }
        }
        Ok::<String, String>(text)
    };
    match tokio::time::timeout(std::time::Duration::from_secs(AUDIT_CALL_TIMEOUT_SECS), fut).await {
        Ok(res) => res,
        Err(_) => Err(format!("audit model timed out after {AUDIT_CALL_TIMEOUT_SECS}s")),
    }
}

// ---------------------------------------------------------------------------
// Hidden `te __llm_complete` helper (model calls for the plugin engine)
// ---------------------------------------------------------------------------

/// `te __llm_complete`: one-shot model call for the standalone audit plugin
/// engine. Reads one JSON request from stdin:
/// `{"system", "user", "provider"?, "model"?, "base_url"?, "resolve_only"?}`;
/// prints one JSON reply: `{"ok": true, "model": "...", "text": "..."}` or
/// `{"ok": false, "model": "...", "error": "..."}`. `resolve_only` only resolves
/// the target model name (no network request).
pub fn run_llm_complete() -> anyhow::Result<i32> {
    use std::io::Read;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).map_err(|e| anyhow::anyhow!("read __llm_complete request: {e}"))?;
    let req: serde_json::Value = serde_json::from_str(&input).map_err(|e| anyhow::anyhow!("invalid __llm_complete request: {e}"))?;
    let provider = req.get("provider").and_then(|v| v.as_str()).map(str::to_string);
    let model = req.get("model").and_then(|v| v.as_str()).map(str::to_string);
    let base_url = req.get("base_url").and_then(|v| v.as_str()).map(str::to_string);
    let target = resolve_audit_target(provider, model, base_url);
    if req.get("resolve_only").and_then(|v| v.as_bool()).unwrap_or(false) {
        println!("{}", serde_json::json!({"ok": true, "model": target.model}));
        return Ok(0);
    }
    if is_mock_provider(&target.provider) {
        println!("{}", serde_json::json!({"ok": false, "model": target.model, "error": "no audit model configured (mock provider)"}));
        return Ok(0);
    }
    let system = req.get("system").and_then(|v| v.as_str()).unwrap_or("");
    let user = req.get("user").and_then(|v| v.as_str()).unwrap_or("");
    let mut llm = llm_for_target(&target);
    match llm(system, user) {
        Ok(text) => println!("{}", serde_json::json!({"ok": true, "model": target.model, "text": text})),
        Err(e) => println!("{}", serde_json::json!({"ok": false, "model": target.model, "error": e})),
    }
    Ok(0)
}

// ---------------------------------------------------------------------------
// Gate helpers
// ---------------------------------------------------------------------------

/// Result of the install-time audit gate.
#[derive(Debug, Clone)]
pub enum InstallGateOutcome {
    /// The opt-in `tea-audit` plugin is not installed, its engine is not
    /// compiled, or it is not enabled: the gate is dormant and the install
    /// proceeds without an audit.
    SkippedDisabled,
    /// The provider resolves to `mock` (offline / tests): the audit is skipped.
    SkippedMock,
    /// The audit (fresh or cached) allowed the artifact.
    Allowed { from_cache: bool, kind: String, id: String, verdict: String },
    /// The audit blocked the artifact, but `TEA_AUDIT_ALLOW_ONCE=1` allowed this
    /// one install (the CLI equivalent of choosing "允许本次").
    AllowedOnce { message: String },
    /// The audit blocked the artifact: the command must not claim success.
    Blocked { message: String, next_steps: String },
}

impl InstallGateOutcome {
    /// True when the install may continue (allowed, allowed once, or skipped).
    #[allow(dead_code)] // exercised by tests; callers branch on the variant
    pub fn is_success(&self) -> bool {
        !matches!(self, InstallGateOutcome::Blocked { .. })
    }
}

/// Parse the `TEA_AUDIT_ALLOW_ONCE` value (`1` / `true` / `yes` / `on`).
pub fn parse_allow_once_value(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// True when `TEA_AUDIT_ALLOW_ONCE` is set to a truthy value.
pub fn allow_once_env() -> bool {
    std::env::var("TEA_AUDIT_ALLOW_ONCE").map(|v| parse_allow_once_value(&v)).unwrap_or(false)
}

fn next_steps_for(kind: &str, id: &str) -> String {
    let mut out = format!("To allow this version: te audit trust {kind} {id}\nTo inspect: te audit list");
    match kind {
        "skill" => out.push_str(&format!("\nSkill `{id}` is not yet trusted for first use (it stays gated at use time until you trust this version).")),
        "plugin" => out.push_str(&format!("\nPlugin `{id}` remains disabled until you review and enable it.")),
        "mcp" => out.push_str(&format!("\nMCP server `{id}` stays in the config; remove it with `te mcp remove {id}` if you do not want it.")),
        _ => {}
    }
    out.push_str("\nSet TEA_AUDIT_ALLOW_ONCE=1 to allow this install once.");
    out
}

fn finish_blocked(kind: &str, id: &str, message: String) -> InstallGateOutcome {
    if allow_once_env() {
        InstallGateOutcome::AllowedOnce { message }
    } else {
        InstallGateOutcome::Blocked { next_steps: next_steps_for(kind, id), message }
    }
}

fn outcome_from_decision(kind: &str, id: &str, decision: &serde_json::Value) -> InstallGateOutcome {
    if decision.get("blocked").and_then(|v| v.as_bool()) == Some(false) {
        InstallGateOutcome::Allowed {
            from_cache: decision.get("from_cache").and_then(|v| v.as_bool()).unwrap_or(false),
            kind: decision.get("kind").and_then(|v| v.as_str()).unwrap_or(kind).to_string(),
            id: decision.get("id").and_then(|v| v.as_str()).unwrap_or(id).to_string(),
            verdict: decision.get("verdict").and_then(|v| v.as_str()).unwrap_or("safe").to_string(),
        }
    } else {
        let message = decision
            .get("message")
            .and_then(|v| v.as_str())
            .filter(|m| !m.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("审计未通过 — 审计失败（audit failed）：{decision}"));
        finish_blocked(kind, id, message)
    }
}

fn engine_unavailable_outcome(kind: &str, id: &str, error: &str) -> InstallGateOutcome {
    let message = format!("审计未完成（{error}）；按默认阻止处理。可选项：允许本次 / 信任并记录 / 取消。（命令行：te audit trust {kind} {id}）");
    finish_blocked(kind, id, message)
}

/// MCP artifact payload for one configured server entry. Only environment
/// variable *names* (server `env` keys and `pass_env` names) are included —
/// secret values never are.
pub fn mcp_payload(entry: &tea_config::McpServerEntry) -> serde_json::Value {
    let command = entry.command.trim();
    let url = entry.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    let mut env_names: Vec<String> = entry.env.keys().cloned().collect();
    env_names.extend(entry.pass_env.iter().cloned());
    serde_json::json!({
        "name": entry.name.trim(),
        "command": (!command.is_empty()).then(|| command.to_string()),
        "args": entry.args,
        "url": url,
        "env_names": env_names,
        "source": MCP_CONFIG_SOURCE,
    })
}

fn gate_request(kind: &str, id: &str, source: Option<&str>, root: Option<&str>, mcp: Option<serde_json::Value>) -> serde_json::Value {
    let cfg_dir = tea_config::default_config_dir();
    let mut req = serde_json::json!({
        "op": "gate",
        "kind": kind,
        "id": id,
        "source": source,
        "ledger": audit_ledger_path().display().to_string(),
        "allow_once": false,
        "config_dir": cfg_dir.display().to_string(),
    });
    if let Some(r) = root {
        req["root"] = serde_json::json!(r);
    }
    if let Some(m) = mcp {
        req["mcp"] = m;
    }
    if let Ok(exe) = std::env::current_exe() {
        req["te_bin"] = serde_json::json!(exe.display().to_string());
    }
    req
}

fn run_gate(kind: &str, id: &str, request: &serde_json::Value) -> InstallGateOutcome {
    match tea_workspace::plugins::call_audit_plugin(&tea_config::default_config_dir(), request) {
        Ok(decision) => outcome_from_decision(kind, id, &decision),
        Err(e) => engine_unavailable_outcome(kind, id, &e),
    }
}

/// Gate an installed directory (skill / plugin) before the CLI reports success.
///
/// * the opt-in `tea-audit` plugin is not installed / compiled / enabled →
///   [`InstallGateOutcome::SkippedDisabled`] (the gate is dormant);
/// * provider resolves to `mock` → [`InstallGateOutcome::SkippedMock`];
/// * otherwise runs the plugin engine gate; any engine error is fail-closed.
pub fn gate_install(kind: &str, id: &str, source: Option<&str>, dir: &Path) -> InstallGateOutcome {
    if !tea_workspace::plugins::audit_plugin_active(&tea_config::default_config_dir()) {
        return InstallGateOutcome::SkippedDisabled;
    }
    let target = resolve_audit_target(None, None, None);
    if is_mock_provider(&target.provider) {
        return InstallGateOutcome::SkippedMock;
    }
    let request = gate_request(kind, id, source, Some(&dir.display().to_string()), None);
    run_gate(kind, id, &request)
}

/// Gate a configured MCP server definition before the CLI reports success.
/// Dormant unless the opt-in `tea-audit` plugin is installed, compiled and
/// enabled (see [`gate_install`]).
pub fn gate_install_mcp(entry: &tea_config::McpServerEntry) -> InstallGateOutcome {
    let id = entry.name.trim().to_string();
    if !tea_workspace::plugins::audit_plugin_active(&tea_config::default_config_dir()) {
        return InstallGateOutcome::SkippedDisabled;
    }
    let target = resolve_audit_target(None, None, None);
    if is_mock_provider(&target.provider) {
        return InstallGateOutcome::SkippedMock;
    }
    let request = gate_request("mcp", &id, Some(MCP_CONFIG_SOURCE), None, Some(mcp_payload(entry)));
    run_gate("mcp", &id, &request)
}

/// Print the gate outcome for a CLI command and return the exit code the
/// command should use (0 = continue success, 2 = blocked).
///
/// In `--json` mode human-facing lines go to stderr so stdout stays valid JSON
/// for the caller (`print_saved_mcp_server`, `{"installed": ...}`).
pub fn report_install_gate(outcome: &InstallGateOutcome, json: bool) -> i32 {
    match outcome {
        InstallGateOutcome::SkippedDisabled => {
            eprintln!("audit skipped (tea-audit plugin is not installed/enabled — install and enable it in Settings → Plugins)");
            0
        }
        InstallGateOutcome::SkippedMock => {
            eprintln!("audit skipped (mock provider)");
            0
        }
        InstallGateOutcome::Allowed { from_cache, kind, id, verdict } => {
            eprintln!("audit: {kind} {verdict} `{id}` ({})", if *from_cache { "cached" } else { "fresh" });
            0
        }
        InstallGateOutcome::AllowedOnce { message } => {
            if json {
                eprintln!("{message}");
                eprintln!("audit blocked but allowed once via TEA_AUDIT_ALLOW_ONCE");
            } else {
                println!("{message}");
                println!("audit blocked but allowed once via TEA_AUDIT_ALLOW_ONCE");
            }
            0
        }
        InstallGateOutcome::Blocked { message, next_steps } => {
            if json {
                eprintln!("{message}");
                eprintln!("{next_steps}");
            } else {
                println!("{message}");
                println!("{next_steps}");
            }
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_cli_audit_gate_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Restores process-wide environment variables when dropped.
    struct EnvRestore(Vec<(&'static str, Option<OsString>)>);

    impl EnvRestore {
        fn set(pairs: &[(&'static str, Option<&str>)]) -> Self {
            let mut old = Vec::new();
            for (key, value) in pairs {
                old.push((*key, std::env::var_os(key)));
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
            Self(old)
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn benign_skill_dir(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), "---\nname: demo\ndescription: demo skill\n---\n\n# Demo\n\nFollow these steps.\nRun the tests.\n").unwrap();
        dir
    }

    /// Write a plugin engine stub at `<cfg>/plugins/tea-audit/bin/` that ignores
    /// its stdin request and echoes one canned gate decision JSON.
    fn seed_engine_stub(cfg: &Path, response: &str) {
        let dir = cfg.join("plugins").join("tea-audit");
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(dir.join("plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        fs::write(cfg.join("plugins").join("state.json"), r#"{"tea-audit": true}"#).unwrap();
        #[cfg(windows)]
        fs::write(bin.join("tea-audit-plugin.cmd"), format!("@echo off\r\nmore >nul\r\necho {response}\r\n")).unwrap();
        #[cfg(unix)]
        {
            // A shell writes it, because a process that another test starts
            // meanwhile would inherit our descriptor, and Linux does not run a
            // file that anyone has open for writing.
            let script = format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{response}'\n");
            let write = "printf %s \"$1\" > \"$0\" && chmod 755 \"$0\"";
            let shell = std::process::Command::new("sh").args(["-c", write]).arg(bin.join("tea-audit-plugin")).arg(script).status();
            assert!(shell.unwrap().success());
        }
    }

    fn setup_env(root: &Path) -> (PathBuf, PathBuf, EnvRestore) {
        let cfg = root.join("cfg");
        let skill = benign_skill_dir(root, "skill");
        fs::create_dir_all(&cfg).unwrap();
        let cfg_s = cfg.to_string_lossy().to_string();
        let env = EnvRestore::set(&[
            ("TEA_CONFIG_DIR", Some(cfg_s.as_str())),
            ("TEA_PROVIDER", None),
            ("TEA_MODEL", None),
            ("TEA_AUDIT_ALLOW_ONCE", None),
            ("TEA_API_KEY", None),
            ("DEEPSEEK_API_KEY", None),
            ("OPENAI_API_KEY", None),
            ("ANTHROPIC_API_KEY", None),
        ]);
        (cfg, skill, env)
    }

    #[test]
    fn install_gate_is_dormant_without_the_plugin_engine() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp_dir("dormant");
        let (cfg, skill, _env) = setup_env(&root);
        let _no_key = EnvRestore::set(&[("TEA_PROVIDER", Some("openai-compatible")), ("TEA_MODEL", Some("audit-test-model"))]);

        // No plugin installed → dormant.
        let outcome = gate_install("skill", "demo", Some("bundled"), &skill);
        assert!(matches!(outcome, InstallGateOutcome::SkippedDisabled), "expected SkippedDisabled, got {outcome:?}");
        assert!(outcome.is_success());
        assert_eq!(report_install_gate(&outcome, false), 0);
        assert!(!cfg.join(AUDIT_LEDGER_FILE).exists(), "dormant gate must not write a ledger");

        // Plugin files + enabled state but no compiled engine → still dormant.
        let plug = cfg.join("plugins").join(tea_workspace::plugins::AUDIT_PLUGIN_NAME);
        fs::create_dir_all(&plug).unwrap();
        fs::write(plug.join("plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        fs::write(cfg.join("plugins").join("state.json"), r#"{"tea-audit": true}"#).unwrap();
        let outcome = gate_install("skill", "demo", Some("bundled"), &skill);
        assert!(matches!(outcome, InstallGateOutcome::SkippedDisabled), "expected SkippedDisabled, got {outcome:?}");

        // Compiled engine stub returning a blocked decision → fail closed with exit 2.
        seed_engine_stub(
            &cfg,
            r#"{"blocked":true,"from_cache":false,"verdict":"suspicious","summary":"bad","message":"audit failed by stub","kind":"skill","id":"demo"}"#,
        );
        let outcome = gate_install("skill", "demo", Some("bundled"), &skill);
        match &outcome {
            InstallGateOutcome::Blocked { message, next_steps } => {
                assert!(message.contains("audit failed by stub"), "{message}");
                assert!(next_steps.contains("te audit trust skill demo"), "{next_steps}");
                assert!(next_steps.contains("te audit list"), "{next_steps}");
                assert!(next_steps.contains("not yet trusted for first use"), "{next_steps}");
            }
            other => panic!("expected Blocked, got {other:?}"),
        }
        assert!(!outcome.is_success());
        assert_eq!(report_install_gate(&outcome, false), 2);

        // TEA_AUDIT_ALLOW_ONCE=1 allows a blocked install once.
        let _allow = EnvRestore::set(&[("TEA_AUDIT_ALLOW_ONCE", Some("1"))]);
        let outcome = gate_install("skill", "demo", Some("bundled"), &skill);
        assert!(matches!(outcome, InstallGateOutcome::AllowedOnce { .. }), "expected AllowedOnce, got {outcome:?}");
        assert!(outcome.is_success());
        assert_eq!(report_install_gate(&outcome, false), 0);
        assert_eq!(report_install_gate(&outcome, true), 0);
    }

    #[test]
    fn install_gate_reports_engine_decisions_and_mock_skip() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp_dir("decisions");
        let (cfg, skill, _env) = setup_env(&root);
        let _no_key = EnvRestore::set(&[("TEA_PROVIDER", Some("openai-compatible")), ("TEA_MODEL", Some("audit-test-model"))]);

        // Allowed decision (cached) from the engine stub.
        seed_engine_stub(&cfg, r#"{"blocked":false,"from_cache":true,"verdict":"safe","summary":"ok","model":"stub","kind":"skill","id":"demo"}"#);
        let outcome = gate_install("skill", "demo", Some("bundled"), &skill);
        match &outcome {
            InstallGateOutcome::Allowed { from_cache, kind, id, verdict } => {
                assert!(*from_cache);
                assert_eq!((kind.as_str(), id.as_str(), verdict.as_str()), ("skill", "demo", "safe"));
            }
            other => panic!("expected Allowed, got {other:?}"),
        }
        assert_eq!(report_install_gate(&outcome, false), 0);

        // Mock provider skips the audit even with an active plugin.
        {
            let _mock = EnvRestore::set(&[("TEA_PROVIDER", Some("mock")), ("TEA_MODEL", Some("mock"))]);
            let outcome = gate_install("skill", "demo", Some("bundled"), &skill);
            assert!(matches!(outcome, InstallGateOutcome::SkippedMock), "expected SkippedMock, got {outcome:?}");
        }

        // Engine that crashes / replies garbage fails closed.
        fs::write(cfg.join("plugins/tea-audit/bin").join(if cfg!(windows) { "tea-audit-plugin.cmd" } else { "tea-audit-plugin" }), "not a json reply").unwrap();
        let outcome = gate_install("skill", "demo", Some("bundled"), &skill);
        match &outcome {
            InstallGateOutcome::Blocked { message, .. } => assert!(message.contains("审计未完成"), "{message}"),
            other => panic!("expected Blocked for a broken engine, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn allow_once_value_parsing() {
        for raw in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(parse_allow_once_value(raw), "{raw:?}");
        }
        for raw in ["", "0", "false", "no", "off", "2", "allow"] {
            assert!(!parse_allow_once_value(raw), "{raw:?}");
        }
    }

    /// Minimal deterministic provider for exercising the CLI LLM bridge without
    /// network access.
    struct StubProvider;

    #[async_trait::async_trait]
    impl Provider for StubProvider {
        async fn stream(&self, _req: ModelRequest, _cancel: CancellationToken) -> Result<tea_llm::provider::EventStream, tea_llm::LlmError> {
            let events = vec![Ok(StreamEvent::text("{\"verdict\":\"safe\"}"))];
            Ok(Box::pin(futures_util::stream::iter(events)))
        }
    }

    #[test]
    fn cli_llm_bridge_runs_in_sync_and_nested_multi_thread_runtime() {
        // Sync context (plain #[test], no Tokio runtime): lazily builds a
        // current-thread runtime once and blocks on the model call.
        let mut sync_state = CliAuditLlm { provider: Ok(Arc::new(StubProvider)), model: "stub".to_string(), runtime: OnceLock::new() };
        assert_eq!(sync_state.call("system", "user").expect("sync stub call"), "{\"verdict\":\"safe\"}");
        assert!(sync_state.runtime.get().is_some(), "runtime created once and cached in closure state");
        assert_eq!(sync_state.call("system", "user").expect("second sync stub call"), "{\"verdict\":\"safe\"}");

        // Multi-thread runtime context (like `te`'s `#[tokio::main]`): the
        // blocking call must not panic with "cannot start a runtime from within
        // a runtime".
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("multi-thread runtime");
        let out = rt.block_on(async {
            let mut state = CliAuditLlm { provider: Ok(Arc::new(StubProvider)), model: "stub".to_string(), runtime: OnceLock::new() };
            state.call("system", "user")
        });
        assert_eq!(out.expect("nested multi-thread stub call"), "{\"verdict\":\"safe\"}");

        // Provider construction failure is returned per call without panicking.
        let mut failed = CliAuditLlm { provider: Err("missing API key".to_string()), model: "stub".to_string(), runtime: OnceLock::new() };
        let err = failed.call("system", "user").unwrap_err();
        assert!(err.contains("missing API key"), "{err}");
    }

    #[test]
    fn resolve_audit_target_prefers_env_and_defaults_to_mock() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp_dir("resolve");
        let (_cfg, _skill, _env) = setup_env(&root);
        let t = resolve_audit_target(None, None, None);
        assert_eq!(t.provider, "mock");
        assert!(is_mock_provider(&t.provider));
        let _env2 = EnvRestore::set(&[("TEA_PROVIDER", Some("openai-compatible")), ("TEA_MODEL", Some("audit-test-model"))]);
        let t = resolve_audit_target(None, None, None);
        assert_eq!(t.provider, "openai-compatible");
        assert_eq!(t.model, "audit-test-model");
        assert!(!is_mock_provider(&t.provider));
        // Explicit arguments win over env.
        let t = resolve_audit_target(Some("mock".into()), Some("m".into()), None);
        assert_eq!(t.provider, "mock");
        assert_eq!(t.model, "m");
        let _ = fs::remove_dir_all(&root);
    }
}
