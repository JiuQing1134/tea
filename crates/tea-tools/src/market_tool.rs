//! `plugin_market` and `workspace_dependencies` model-facing tools.
//!
//! `plugin_market` wraps [`tea_market::dispatch`] and adds Tea's poison-
//! detection audit gate around third-party installs / enables: a clean audit
//! (or a version the user already trusted) lets the artifact through; a
//! blocked audit returns the explanation and the user's choices (允许本次 /
//! 信任并记录 / 取消) without pretending the install was trusted.
//!
//! The audit engine is **not compiled into Tea**: the gate is a thin JSON
//! bridge to the standalone `tea-audit` plugin engine
//! ([`tea_workspace::plugins::call_audit_plugin`]) and is dormant unless the
//! user installed the plugin, its engine was compiled and it is enabled.
//!
//! `workspace_dependencies` is a read-only environment probe: executable paths
//! and versions only, never environment variable values.

use crate::tool::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

/// Maximum characters returned by either tool.
pub const MAX_RESULT_CHARS: usize = 12_000;

fn config_home(ctx: &ToolCtx) -> PathBuf {
    // `team_home` is the generic Tea-home override carried by ToolCtx (tests
    // set it to a temp dir; production leaves it None -> default config dir).
    ctx.team_home.clone().unwrap_or_else(tea_config::default_config_dir)
}

fn capped(value: &Value) -> String {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    if text.chars().count() > MAX_RESULT_CHARS {
        let mut out: String = text.chars().take(MAX_RESULT_CHARS).collect();
        out.push_str("\n[... truncated: result exceeded 12000 chars ...]");
        out
    } else {
        text
    }
}

/// Build one `gate` request for the standalone audit plugin engine. The engine
/// collects the artifact, runs the deterministic scan, calls the audit model
/// (through `te __llm_complete`) and persists the ledger record.
fn audit_request(kind: &str, id: &str, source: Option<&str>, root: Option<&str>, mcp: Option<Value>, allow_once: bool, home: &Path) -> Value {
    let mut req = json!({
        "op": "gate",
        "kind": kind,
        "id": id,
        "source": source,
        "ledger": home.join("audit_config.json").display().to_string(),
        "allow_once": allow_once,
        "config_dir": home.display().to_string(),
    });
    if let Some(root) = root {
        req["root"] = json!(root);
    }
    if let Some(mcp) = mcp {
        req["mcp"] = mcp;
    }
    if let Ok(exe) = std::env::current_exe() {
        req["te_bin"] = json!(exe.display().to_string());
    }
    req
}

/// MCP artifact payload for one configured server entry. Only environment
/// variable NAMES are included — secret values never leave Tea.
fn mcp_payload(name: &str, server: &tea_config::McpServerEntry) -> Value {
    let command = server.command.trim();
    let url = server.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    json!({
        "name": name,
        "command": (!command.is_empty()).then(|| command.to_string()),
        "args": server.args,
        "url": url,
        "env_names": server.env.keys().collect::<Vec<_>>(),
        "source": "user mcp_config.toml",
    })
}

/// Run one gate request against the plugin engine. Any engine failure (spawn
/// error, invalid reply) fails closed with the standard "审计未完成 … 按默认
/// 阻止处理" shape used before.
fn run_plugin_gate(home: &Path, request: &Value, kind: &str, id: &str) -> Value {
    match tea_workspace::plugins::call_audit_plugin(home, request) {
        Ok(decision) => decision,
        Err(e) => json!({
            "blocked": true,
            "from_cache": false,
            "verdict": "suspicious",
            "summary": "",
            "message": format!(
                "审计未完成（{e}）；按默认阻止处理。可选项：允许本次 / 信任并记录 / 取消。（命令行：te audit trust {kind} {id}）"
            ),
        }),
    }
}

/// `plugin_market` tool: discover / install / enable / disable / remove skills,
/// plugins and MCP servers, with the audit gate on installs and enables.
pub struct PluginMarketTool;

#[async_trait]
impl Tool for PluginMarketTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "plugin_market".into(),
            description: "Search and install Tea skills, plugins and MCP servers (bundled catalog, connected repositories from `te sources`, and the Claude Code / Codex / DeepSeek MCP marketplaces). Read actions: list_sources, search, show, installed. Write actions: install (kind skill|plugin|mcp), enable/disable (plugin|mcp), remove (skill|plugin|mcp). When the opt-in security audit plugin (`tea-audit`, installed and enabled by the user in Settings → Plugins) is active, installing or enabling a third-party artifact runs Tea's security audit gate: a clean audit (or a version the user already trusted) succeeds without extra approval; a blocked audit returns the reason (evidence) and the user's options (允许本次 / 信任并记录 / 取消) — relay that message to the user. Pass allow_once=true ONLY after the user explicitly chose 允许本次 for this exact version; it is not persisted. When the audit plugin is not installed/enabled the gate is dormant and the result carries `audit.enabled=false`.".into(),
            schema: schema_object(
                json!({
                    "action": {"type": "string", "enum": ["list_sources", "search", "show", "installed", "install", "enable", "disable", "remove"], "description": "Operation to perform"},
                    "kind": {"type": "string", "enum": ["skill", "plugin", "mcp", "all"], "description": "Artifact kind (default all for reads; required for install / enable / disable / remove)"},
                    "query": {"type": "string", "description": "Search keywords; for install/show may be the item name"},
                    "id": {"type": "string", "description": "Item name: skill/plugin name, MCP server name or market entry id"},
                    "ecosystem": {"type": "string", "description": "MCP marketplace filter: claude | codex | deepseek (default all)"},
                    "path": {"type": "string", "description": "Local directory for installing a skill/plugin"},
                    "url": {"type": "string", "description": "Git URL or repository selector for installing a skill/plugin"},
                    "env": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Environment values required by an MCP marketplace entry (only values the user supplied)"},
                    "refresh": {"type": "boolean", "description": "Bypass the MCP marketplace cache"},
                    "replace": {"type": "boolean", "description": "Replace an existing MCP server with the same name"},
                    "limit": {"type": "integer", "description": "Maximum results per catalog (default 20, max 100)"},
                    "allow_once": {"type": "boolean", "description": "Only after the user explicitly chose 允许本次 for this exact version: allow this version once without writing a trust record"}
                }),
                &["action"],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let action = match arg_str(&call.arguments, "action") {
            Some(a) => a.trim().to_ascii_lowercase(),
            None => return missing_arg_error(&call.id, "plugin_market", "action"),
        };
        let req: tea_market::MarketRequest = match serde_json::from_value(call.arguments.clone()) {
            Ok(r) => r,
            Err(e) => return ToolResult::error(&call.id, format!("plugin_market: invalid arguments: {e}")),
        };
        let allow_once = call.arguments.get("allow_once").and_then(|v| v.as_bool()).unwrap_or(false);
        let home = config_home(ctx);
        let cwd = ctx.cwd.as_path();

        // Read actions and safe management actions go straight to the backend.
        if matches!(action.as_str(), "list_sources" | "search" | "show" | "installed" | "disable" | "remove") {
            return match tea_market::dispatch(cwd, &home, &req) {
                Ok(v) => ToolResult::ok(&call.id, capped(&v)),
                Err(e) => ToolResult::error(&call.id, format!("plugin_market: {e}")),
            };
        }

        if action == "install" {
            let kind = req.kind.as_deref().unwrap_or("all").trim().to_ascii_lowercase();
            if kind == "all" || kind.is_empty() {
                return ToolResult::error(&call.id, "plugin_market: kind is required for install (skill | plugin | mcp)");
            }
            let out = match tea_market::dispatch(cwd, &home, &req) {
                Ok(v) => v,
                Err(e) => return ToolResult::error(&call.id, format!("plugin_market: {e}")),
            };
            let name = out["name"].as_str().unwrap_or("").to_string();
            // The audit gate is opt-in and lives in the `tea-audit` plugin engine:
            // it only runs while the plugin is installed, compiled and enabled.
            if !tea_workspace::plugins::audit_plugin_active(&home) {
                let mut result = out.clone();
                if let Some(map) = result.as_object_mut() {
                    map.insert("audit".into(), json!({"enabled": false, "skipped": true, "reason": "tea-audit plugin is not installed/enabled"}));
                }
                return ToolResult::ok(&call.id, capped(&result));
            }
            let (request, collect_error) = match kind.as_str() {
                "skill" => match out["path"].as_str().filter(|p| !p.trim().is_empty()) {
                    Some(p) => (audit_request("skill", &name, Some("installed"), Some(p), None, allow_once, &home), None),
                    None => (Value::Null, Some("installed skill directory could not be located for the audit".to_string())),
                },
                "plugin" => match out["path"].as_str().filter(|p| !p.trim().is_empty()) {
                    Some(p) => (audit_request("plugin", &name, Some("installed"), Some(p), None, allow_once, &home), None),
                    None => (Value::Null, Some("installed plugin directory could not be located for the audit".to_string())),
                },
                _ => match tea_config::mcp_config::get_mcp_server(&home, &name) {
                    Ok(Some(server)) => (audit_request("mcp", &name, None, None, Some(mcp_payload(&name, &server)), allow_once, &home), None),
                    Ok(None) => (Value::Null, Some(format!("installed MCP server `{name}` not found for the audit"))),
                    Err(e) => (Value::Null, Some(e)),
                },
            };
            let audit = match collect_error {
                Some(e) => json!({
                    "blocked": true,
                    "from_cache": false,
                    "verdict": "suspicious",
                    "summary": "",
                    "message": format!(
                        "审计未完成（无法收集安装文件：{e}）；按默认阻止处理。可选项：允许本次 / 信任并记录 / 取消。（命令行：te audit trust {kind} {name}）"
                    ),
                }),
                None => run_plugin_gate(&home, &request, &kind, &name),
            };
            let blocked = audit["blocked"].as_bool().unwrap_or(true);
            if blocked && kind == "mcp" {
                // Isolate a blocked MCP server: keep the entry but disable it until the user decides.
                let _ = tea_config::mcp_config::set_mcp_server_enabled(&home, &name, false);
            }
            let mut result = out.clone();
            if let Some(map) = result.as_object_mut() {
                map.insert("trusted".into(), json!(!blocked));
                map.insert("audit".into(), audit);
            }
            return ToolResult::ok(&call.id, capped(&result));
        }

        if action == "enable" {
            let kind = req.kind.as_deref().unwrap_or("all").trim().to_ascii_lowercase();
            let name = req.id.clone().unwrap_or_default();
            if name.trim().is_empty() {
                return ToolResult::error(&call.id, "plugin_market: id is required for enable");
            }
            if !tea_workspace::plugins::audit_plugin_active(&home) {
                return match tea_market::dispatch(cwd, &home, &req) {
                    Ok(mut v) => {
                        if let Some(map) = v.as_object_mut() {
                            map.insert("audit".into(), json!({"enabled": false, "skipped": true, "reason": "tea-audit plugin is not installed/enabled"}));
                        }
                        ToolResult::ok(&call.id, capped(&v))
                    }
                    Err(e) => ToolResult::error(&call.id, format!("plugin_market: {e}")),
                };
            }
            let request = match kind.as_str() {
                "plugin" => {
                    let plugins = tea_workspace::plugins::list(cwd, &home);
                    match plugins.into_iter().find(|p| p.name == name) {
                        Some(p) if !p.path.trim().is_empty() => {
                            audit_request("plugin", &name, Some("installed"), Some(&p.path), None, allow_once, &home)
                        }
                        _ => return ToolResult::error(&call.id, format!("plugin_market: plugin not found: {name}")),
                    }
                }
                "mcp" => match tea_config::mcp_config::get_mcp_server(&home, &name) {
                    Ok(Some(server)) => audit_request("mcp", &name, None, None, Some(mcp_payload(&name, &server)), allow_once, &home),
                    Ok(None) => return ToolResult::error(&call.id, format!("plugin_market: MCP server not found: {name}")),
                    Err(e) => return ToolResult::error(&call.id, format!("plugin_market: {e}")),
                },
                other => return ToolResult::error(&call.id, format!("plugin_market: kind `{other}` cannot be enabled (use plugin | mcp)")),
            };
            let audit = run_plugin_gate(&home, &request, &kind, &name);
            if audit["blocked"].as_bool().unwrap_or(true) {
                return ToolResult::ok(&call.id, capped(&json!({"enabled": false, "name": name, "audit": audit})));
            }
            match tea_market::dispatch(cwd, &home, &req) {
                Ok(mut v) => {
                    if let Some(map) = v.as_object_mut() {
                        map.insert("audit".into(), audit);
                    }
                    ToolResult::ok(&call.id, capped(&v))
                }
                Err(e) => ToolResult::error(&call.id, format!("plugin_market: {e}")),
            }
        } else {
            ToolResult::error(&call.id, format!("plugin_market: unknown action `{action}`"))
        }
    }
}

/// `workspace_dependencies` tool: read-only probe of the workspace + local
/// toolchain (paths and versions only).
pub struct WorkspaceDependenciesTool;

#[async_trait]
impl Tool for WorkspaceDependenciesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "workspace_dependencies".into(),
            description: "Report the workspace environment: cwd, git root/branch, detected toolchains (cargo, rustc, python, git, node, pnpm, rust-analyzer, pyright, clangd, lldb-dap, debugpy) with paths and versions, the auto-detected verify plan (build/test commands), and Tea's native Office tool availability. Paths and versions only; environment variable values are never read. Read-only.".into(),
            schema: schema_object(json!({}), &[]),
            read_only: true,
            parallel_safe: true,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let v = tea_market::workspace_dependencies(ctx.cwd.as_path());
        ToolResult::ok(&call.id, capped(&v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tea_protocol::ToolStatus;

    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tea_market_tool_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ctx_with(home: &std::path::Path) -> ToolCtx {
        let mut c = ToolCtx::new(home.to_path_buf(), home.join("artifacts"));
        c.team_home = Some(home.to_path_buf());
        c
    }

    /// Write a plugin engine stub at `<home>/plugins/tea-audit/bin/` that ignores
    /// its stdin request and echoes one canned gate decision JSON.
    fn seed_engine_stub(home: &std::path::Path, response: &str) {
        let dir = home.join("plugins").join("tea-audit");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(dir.join("plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        #[cfg(windows)]
        std::fs::write(bin.join("tea-audit-plugin.cmd"), format!("@echo off\r\nmore >nul\r\necho {response}\r\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = bin.join("tea-audit-plugin");
            std::fs::write(&p, format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{response}'\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[tokio::test]
    async fn workspace_dependencies_tool_returns_probe_json() {
        let home = temp_dir("deps");
        let ctx = ctx_with(&home);
        let tool = WorkspaceDependenciesTool;
        let call = ToolCall { id: "c1".into(), name: "workspace_dependencies".into(), arguments: json!({}) };
        let r = tool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok);
        let v: Value = serde_json::from_str(&r.preview).unwrap();
        assert!(v["tools"].is_array());
        assert!(v["verify_plan"].is_object());
    }

    #[tokio::test]
    async fn plugin_market_audit_gate_is_dormant_until_the_plugin_engine_is_ready() {
        let home = temp_dir("pm_opt_in");
        let ctx = ctx_with(&home);
        let tool = PluginMarketTool;

        // No audit plugin: install succeeds unaudited, no ledger.
        let call = ToolCall {
            id: "c1".into(),
            name: "plugin_market".into(),
            arguments: json!({"action": "install", "kind": "skill", "id": "commit-message"}),
        };
        let r = tool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        let v: Value = serde_json::from_str(&r.preview).unwrap();
        assert_eq!(v["installed"], true, "{v}");
        assert_eq!(v["audit"]["enabled"], false, "{v}");
        assert_eq!(v["audit"]["skipped"], true, "{v}");
        assert!(!home.join("audit_config.json").exists(), "dormant gate must not write a ledger");

        // Plugin files + enabled state but no compiled engine: still dormant.
        let plug = home.join("plugins/tea-audit");
        std::fs::create_dir_all(&plug).unwrap();
        std::fs::write(plug.join("plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        std::fs::write(home.join("plugins").join("state.json"), r#"{"tea-audit": true}"#).unwrap();
        let call2 = ToolCall {
            id: "c2".into(),
            name: "plugin_market".into(),
            arguments: json!({"action": "install", "kind": "skill", "id": "code-review-checklist"}),
        };
        let r = tool.execute(&call2, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        let v: Value = serde_json::from_str(&r.preview).unwrap();
        assert_eq!(v["audit"]["enabled"], false, "enabled without a compiled engine stays dormant: {v}");

        // Compiled engine stub returning a blocked decision.
        seed_engine_stub(&home, r#"{"blocked":true,"from_cache":false,"verdict":"malicious","summary":"bad","message":"blocked by stub","kind":"skill","id":"x"}"#);
        let call3 = ToolCall {
            id: "c3".into(),
            name: "plugin_market".into(),
            arguments: json!({"action": "install", "kind": "skill", "id": "systematic-debugging"}),
        };
        let r = tool.execute(&call3, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        let v: Value = serde_json::from_str(&r.preview).unwrap();
        assert_eq!(v["audit"]["blocked"], true, "{v}");
        assert_eq!(v["audit"]["message"], "blocked by stub", "{v}");
        assert_eq!(v["trusted"], false, "{v}");

        // Engine stub returning an allowed decision.
        seed_engine_stub(&home, r#"{"blocked":false,"from_cache":false,"verdict":"safe","summary":"ok","model":"stub","kind":"skill","id":"x"}"#);
        let call4 = ToolCall {
            id: "c4".into(),
            name: "plugin_market".into(),
            arguments: json!({"action": "install", "kind": "skill", "id": "docx-report"}),
        };
        let r = tool.execute(&call4, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        let v: Value = serde_json::from_str(&r.preview).unwrap();
        assert_eq!(v["audit"]["blocked"], false, "{v}");
        assert_eq!(v["trusted"], true, "{v}");
        let _ = std::fs::remove_dir_all(&home);
    }
}
