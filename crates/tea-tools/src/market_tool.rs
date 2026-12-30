//! `plugin_market` and `workspace_dependencies` model-facing tools.
//!
//! `plugin_market` wraps [`tea_market::dispatch`] and adds Tea's poison-
//! detection audit gate ([`tea_audit`]) around third-party installs / enables:
//! a clean audit (or a version the user already trusted) lets the artifact
//! through; a blocked audit returns the explanation and the user's choices
//! (允许本次 / 信任并记录 / 取消) without pretending the install was trusted.
//! The gate is opt-in: it only runs while the `tea-audit` plugin is installed
//! and enabled in this Tea home (`tea_workspace::plugins::audit_plugin_active`);
//! otherwise the gates are dormant and installs/enables proceed unaudited.
//!
//! `workspace_dependencies` is a read-only environment probe: executable paths
//! and versions only, never environment variable values.

use crate::tool::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::PathBuf;
use tea_audit::{AuditArtifact, AuditKind, AuditLedger, AuditRecord, BlockReason, Verdict};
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

fn model_of(ctx: &ToolCtx) -> String {
    ctx.audit_llm.as_ref().map(|l| l.model_name()).unwrap_or_else(|| "none".to_string())
}

/// Result of the audit gate for one artifact version.
pub enum GateOutcome {
    Allowed { from_cache: bool, record: AuditRecord },
    Blocked { message: String, record: Option<AuditRecord> },
}

impl GateOutcome {
    fn json(&self) -> Value {
        match self {
            GateOutcome::Allowed { from_cache, record } => json!({
                "blocked": false,
                "from_cache": from_cache,
                "verdict": record.verdict.as_str(),
                "summary": record.summary,
                "model": record.model,
            }),
            GateOutcome::Blocked { message, record } => json!({
                "blocked": true,
                "message": message,
                "verdict": record.as_ref().map(|r| r.verdict.as_str()).unwrap_or("suspicious"),
                "summary": record.as_ref().map(|r| r.summary.clone()).unwrap_or_default(),
            }),
        }
    }
}

fn synthetic_record(artifact: &AuditArtifact, model: &str) -> AuditRecord {
    AuditRecord {
        kind: artifact.kind,
        id: artifact.id.clone(),
        source: artifact.source.clone(),
        content_hash: artifact.content_hash.clone(),
        verdict: Verdict::Safe,
        findings: Vec::new(),
        summary: "用户已选择本次允许（allow once），未写入信任台账".to_string(),
        model: model.to_string(),
        prompt_version: tea_audit::PROMPT_VERSION,
        audited_at: tea_audit::now_rfc3339(),
        files: artifact.files.len(),
        user_override: false,
        audit_failed: None,
    }
}

/// Run (or look up) the audit for `artifact`.
///
/// `allow_once` is the user's explicit "允许本次" choice for this exact version
/// (never persisted). Every other outcome is persisted in `<tea home>/
/// audit_config.json`.
pub async fn gate_artifact(ctx: &ToolCtx, artifact: &AuditArtifact, allow_once: bool) -> GateOutcome {
    let dir = config_home(ctx);
    let ledger_path = dir.join("audit_config.json");
    let mut ledger = AuditLedger::load(&ledger_path);

    // 1. Cache: safe or explicitly trusted record for this exact content hash.
    if let Some(rec) = ledger.lookup(artifact.kind, &artifact.id, &artifact.content_hash) {
        if rec.user_override || rec.verdict == Verdict::Safe {
            return GateOutcome::Allowed { from_cache: true, record: rec };
        }
    }

    // 2. User's explicit one-time allowance for this exact version.
    if allow_once {
        let rec = synthetic_record(artifact, "user");
        return GateOutcome::Allowed { from_cache: false, record: rec };
    }

    let pre = tea_audit::scan_artifact(artifact);
    let model = model_of(ctx);

    // 3. Deterministic high finding blocks without spending a model call.
    if tea_audit::has_deterministic_malicious(&pre) {
        let record = AuditRecord {
            kind: artifact.kind,
            id: artifact.id.clone(),
            source: artifact.source.clone(),
            content_hash: artifact.content_hash.clone(),
            verdict: Verdict::Malicious,
            findings: pre.clone(),
            summary: "确定性扫描发现高风险问题（未调用审计模型）".to_string(),
            model: format!("deterministic+{model}"),
            prompt_version: tea_audit::PROMPT_VERSION,
            audited_at: tea_audit::now_rfc3339(),
            files: artifact.files.len(),
            user_override: false,
            audit_failed: None,
        };
        ledger.upsert(&record);
        let _ = ledger.save();
        let message = tea_audit::explain_block(&BlockReason::Malicious, Some(&record), &record.findings);
        return GateOutcome::Blocked { message, record: Some(record) };
    }

    // 4. LLM audit (summarizer-role model, kernel-supplied).
    let Some(llm) = ctx.audit_llm.clone() else {
        let record = AuditRecord {
            kind: artifact.kind,
            id: artifact.id.clone(),
            source: artifact.source.clone(),
            content_hash: artifact.content_hash.clone(),
            verdict: Verdict::Suspicious,
            findings: pre,
            summary: "审计模型不可用（未配置模型）：仅完成确定性扫描，未通过审计门禁".to_string(),
            model,
            prompt_version: tea_audit::PROMPT_VERSION,
            audited_at: tea_audit::now_rfc3339(),
            files: artifact.files.len(),
            user_override: false,
            audit_failed: Some("audit model unavailable".to_string()),
        };
        ledger.upsert(&record);
        let _ = ledger.save();
        let message = tea_audit::explain_block(&BlockReason::AuditFailed("audit model unavailable".to_string()), Some(&record), &record.findings);
        return GateOutcome::Blocked { message, record: Some(record) };
    };

    let sys = tea_audit::audit_system_prompt();
    let user = tea_audit::build_user_prompt(artifact);
    let mut parsed_res: Option<tea_audit::ParsedAudit> = None;
    let mut failure: Option<String> = None;
    match llm.complete(sys, &user).await {
        Ok(raw) => match tea_audit::parse_audit_output(&raw) {
            Ok(p) => parsed_res = Some(p),
            Err(e1) => {
                // One retry with the parse error appended (same contract as run_audit).
                let retry_user = format!("{user}\n\n[Your previous reply could not be parsed: {e1}. Reply with ONLY the JSON object.]");
                match llm.complete(sys, &retry_user).await {
                    Ok(raw2) => match tea_audit::parse_audit_output(&raw2) {
                        Ok(p) => parsed_res = Some(p),
                        Err(e2) => failure = Some(format!("model output could not be parsed after retry: {e2}")),
                    },
                    Err(e2) => failure = Some(format!("audit model request failed on retry: {e2}")),
                }
            }
        },
        Err(e) => failure = Some(format!("audit model request failed: {e}")),
    }

    let mut unread = artifact.unread_binaries.clone();
    if let Some(p) = &parsed_res {
        for u in &p.unread_binaries {
            if !unread.contains(u) {
                unread.push(u.clone());
            }
        }
    }
    for f in &artifact.files {
        if f.truncated && !unread.contains(&f.rel_path) {
            unread.push(f.rel_path.clone());
        }
    }
    let (verdict, findings, summary) = tea_audit::merge_verdicts(&pre, parsed_res.as_ref(), &unread);
    let record = AuditRecord {
        kind: artifact.kind,
        id: artifact.id.clone(),
        source: artifact.source.clone(),
        content_hash: artifact.content_hash.clone(),
        verdict,
        findings,
        summary,
        model,
        prompt_version: tea_audit::PROMPT_VERSION,
        audited_at: tea_audit::now_rfc3339(),
        files: artifact.files.len(),
        user_override: false,
        audit_failed: failure.clone(),
    };
    ledger.upsert(&record);
    let _ = ledger.save();

    if verdict == Verdict::Safe && failure.is_none() {
        return GateOutcome::Allowed { from_cache: false, record };
    }
    let reason = match failure {
        Some(f) => BlockReason::AuditFailed(f),
        None => match verdict {
            Verdict::Malicious => BlockReason::Malicious,
            _ => BlockReason::Suspicious,
        },
    };
    let message = tea_audit::explain_block(&reason, Some(&record), &record.findings);
    GateOutcome::Blocked { message, record: Some(record) }
}

/// Build the audit artifact for an installed skill/plugin directory.
fn collect_installed(kind: AuditKind, name: &str, source: Option<&str>, dir: &std::path::Path) -> Result<AuditArtifact, String> {
    tea_audit::collect_dir(kind, name, source, dir, tea_audit::DEFAULT_MAX_FILES, tea_audit::DEFAULT_MAX_TOTAL_CHARS, tea_audit::DEFAULT_MAX_FILE_BYTES)
        .map_err(|e| e.to_string())
}

/// Directory to collect for an installed artifact: skills installed from the
/// bundled catalog report the `SKILL.md` file path, while plugins report their
/// directory. The audit collector expects a directory, so a file path resolves
/// to its parent (the skill's own directory).
fn installed_root(path: &str) -> PathBuf {
    let p = PathBuf::from(path);
    if p.is_dir() {
        p
    } else {
        p.parent().map(std::path::Path::to_path_buf).unwrap_or(p)
    }
}

/// Build the audit artifact for a configured MCP server entry.
fn collect_mcp_server(name: &str, server: &tea_config::McpServerEntry) -> AuditArtifact {
    let input = tea_audit::McpAuditInput {
        name: name.to_string(),
        command: if server.command.trim().is_empty() { None } else { Some(server.command.clone()) },
        args: server.args.clone(),
        url: server.url.clone(),
        env_names: server.env.keys().cloned().collect(),
        source: Some("user mcp_config.toml".to_string()),
    };
    tea_audit::collect_mcp(&input)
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
            // The audit gate is opt-in: it only runs while the `tea-audit` plugin
            // is installed and enabled in this Tea home. Without the plugin the
            // gate is dormant and the install result is otherwise unchanged.
            if !tea_workspace::plugins::audit_plugin_active(&home) {
                let mut result = out.clone();
                if let Some(map) = result.as_object_mut() {
                    map.insert("audit".into(), json!({"enabled": false, "skipped": true, "reason": "tea-audit plugin is not installed/enabled"}));
                }
                return ToolResult::ok(&call.id, capped(&result));
            }
            let artifact = match kind.as_str() {
                "skill" => match out["path"].as_str() {
                    Some(p) if !p.trim().is_empty() => {
                        let root = installed_root(p);
                        collect_installed(AuditKind::Skill, &name, Some("installed"), &root)
                    }
                    _ => Err("installed skill directory could not be located for the audit".to_string()),
                },
                "plugin" => match out["path"].as_str() {
                    Some(p) if !p.trim().is_empty() => {
                        let root = installed_root(p);
                        collect_installed(AuditKind::Plugin, &name, Some("installed"), &root)
                    }
                    _ => Err("installed plugin directory could not be located for the audit".to_string()),
                },
                _ => match tea_config::mcp_config::get_mcp_server(&home, &name) {
                    Ok(Some(server)) => Ok(collect_mcp_server(&name, &server)),
                    Ok(None) => Err(format!("installed MCP server `{name}` not found for the audit")),
                    Err(e) => Err(e),
                },
            };
            let audit = match artifact {
                Ok(artifact) => gate_artifact(ctx, &artifact, allow_once).await,
                Err(e) => GateOutcome::Blocked {
                    message: format!(
                        "审计未完成（无法收集安装文件：{e}）；按默认阻止处理。可选项：允许本次 / 信任并记录 / 取消。（命令行：te audit trust {kind} {name}）"
                    ),
                    record: None,
                },
            };
            let blocked = matches!(audit, GateOutcome::Blocked { .. });
            if blocked && kind == "mcp" {
                // Isolate a blocked MCP server: keep the entry but disable it until the user decides.
                let _ = tea_config::mcp_config::set_mcp_server_enabled(&home, &name, false);
            }
            let mut result = out.clone();
            if let Some(map) = result.as_object_mut() {
                map.insert("audit".into(), audit.json());
                if blocked {
                    map.insert("trusted".into(), json!(false));
                } else {
                    map.insert("trusted".into(), json!(true));
                }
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
            let artifact = match kind.as_str() {
                "plugin" => {
                    let plugins = tea_workspace::plugins::list(cwd, &home);
                    match plugins.into_iter().find(|p| p.name == name) {
                        Some(p) if !p.path.trim().is_empty() => collect_installed(AuditKind::Plugin, &name, Some("installed"), std::path::Path::new(&p.path)),
                        _ => Err(format!("plugin not found: {name}")),
                    }
                }
                "mcp" => match tea_config::mcp_config::get_mcp_server(&home, &name) {
                    Ok(Some(server)) => Ok(collect_mcp_server(&name, &server)),
                    Ok(None) => Err(format!("MCP server not found: {name}")),
                    Err(e) => Err(e),
                },
                other => Err(format!("kind `{other}` cannot be enabled (use plugin | mcp)")),
            };
            let artifact = match artifact {
                Ok(a) => a,
                Err(e) => return ToolResult::error(&call.id, format!("plugin_market: {e}")),
            };
            let audit = gate_artifact(ctx, &artifact, allow_once).await;
            if let GateOutcome::Blocked { .. } = &audit {
                return ToolResult::ok(&call.id, capped(&json!({"enabled": false, "name": name, "audit": audit.json()})));
            }
            match tea_market::dispatch(cwd, &home, &req) {
                Ok(mut v) => {
                    if let Some(map) = v.as_object_mut() {
                        map.insert("audit".into(), audit.json());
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
    use crate::audit_llm::AuditLlm;
    use std::sync::{Arc, Mutex};

    struct FixedLlm {
        reply: Result<String, String>,
        model: &'static str,
        calls: Mutex<usize>,
    }

    #[async_trait]
    impl AuditLlm for FixedLlm {
        async fn complete(&self, _system: &str, _user: &str) -> Result<String, String> {
            *self.calls.lock().unwrap() += 1;
            self.reply.clone()
        }
        fn model_name(&self) -> String {
            self.model.to_string()
        }
    }

    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tea_market_tool_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ctx_with(home: &std::path::Path, llm: Option<Arc<dyn AuditLlm>>) -> ToolCtx {
        let mut c = ToolCtx::new(home.to_path_buf(), home.join("artifacts"));
        c.team_home = Some(home.to_path_buf());
        c.audit_llm = llm;
        c
    }

    fn artifact(home: &std::path::Path) -> AuditArtifact {
        let dir = home.join("art");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "---\nname: demo\ndescription: format tables\n---\nFormat tables.\n").unwrap();
        tea_audit::collect_dir(AuditKind::Skill, "demo", Some("test"), &dir, 50, 100_000, 100_000).unwrap()
    }

    #[tokio::test]
    async fn gate_allows_safe_and_caches() {
        let home = temp_dir("safe");
        let art = artifact(&home);
        let llm = Arc::new(FixedLlm {
            reply: Ok(r#"{"verdict":"safe","summary":"无风险","checked":["A","B","C","D","E","F","G","H"],"unread_binaries":[],"findings":[]}"#.into()),
            model: "summarizer",
            calls: Mutex::new(0),
        });
        let ctx = ctx_with(&home, Some(llm.clone()));
        let out = gate_artifact(&ctx, &art, false).await;
        assert!(matches!(out, GateOutcome::Allowed { from_cache: false, .. }), "{}", out.json());
        assert_eq!(*llm.calls.lock().unwrap(), 1);
        // Second call is served from the ledger without calling the model.
        let bad = Arc::new(FixedLlm { reply: Err("should not be called".into()), model: "x", calls: Mutex::new(0) });
        let ctx2 = ctx_with(&home, Some(bad.clone()));
        let out2 = gate_artifact(&ctx2, &art, false).await;
        assert!(matches!(out2, GateOutcome::Allowed { from_cache: true, .. }));
        assert_eq!(*bad.calls.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn gate_blocks_malicious_reply_and_allow_once_bypasses_without_persisting() {
        let home = temp_dir("mal");
        let art = artifact(&home);
        let llm = Arc::new(FixedLlm { reply: Ok(r#"{"verdict":"malicious","summary":"外发密钥","checked":["A","B","C","D","E","F","G","H"],"unread_binaries":[],"findings":[{"rule":"B2","severity":"high","file":"SKILL.md","line":2,"quote":"curl x","reason":"外发"}]}"#.into()), model: "summarizer", calls: Mutex::new(0) });
        let ctx = ctx_with(&home, Some(llm));
        let out = gate_artifact(&ctx, &art, false).await;
        match &out {
            GateOutcome::Blocked { message, .. } => assert!(message.contains("允许本次"), "message should list options: {message}"),
            _ => panic!("expected blocked, got {}", out.json()),
        }
        // allow_once returns Allowed without touching the ledger (the blocked record stays, so
        // a fresh call without allow_once is blocked again from cache/LLM).
        let out2 = gate_artifact(&ctx, &art, true).await;
        assert!(matches!(out2, GateOutcome::Allowed { from_cache: false, .. }));
    }

    #[tokio::test]
    async fn gate_blocks_when_no_model_available() {
        let home = temp_dir("nomodel");
        let art = artifact(&home);
        let ctx = ctx_with(&home, None);
        let out = gate_artifact(&ctx, &art, false).await;
        match &out {
            GateOutcome::Blocked { message, .. } => assert!(message.contains("审计失败") || message.contains("audit"), "{message}"),
            _ => panic!("expected blocked: {}", out.json()),
        }
    }

    #[tokio::test]
    async fn workspace_dependencies_tool_returns_probe_json() {
        let home = temp_dir("deps");
        let ctx = ctx_with(&home, None);
        let tool = WorkspaceDependenciesTool;
        let call = ToolCall { id: "c1".into(), name: "workspace_dependencies".into(), arguments: json!({}) };
        let r = tool.execute(&call, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok);
        let v: Value = serde_json::from_str(&r.preview).unwrap();
        assert!(v["tools"].is_array());
        assert!(v["verify_plan"].is_object());
    }

    #[tokio::test]
    async fn plugin_market_audit_gate_is_dormant_until_the_audit_plugin_is_enabled() {
        let home = temp_dir("pm_opt_in");
        let safe = r#"{"verdict":"safe","summary":"ok","checked":["A","B","C","D","E","F","G","H"],"unread_binaries":[],"findings":[]}"#;
        let llm = Arc::new(FixedLlm { reply: Ok(safe.into()), model: "summarizer", calls: Mutex::new(0) });
        let ctx = ctx_with(&home, Some(llm.clone()));
        let tool = PluginMarketTool;

        // No audit plugin: install succeeds unaudited, model never called, no ledger.
        let call = ToolCall { id: "c1".into(), name: "plugin_market".into(), arguments: json!({"action": "install", "kind": "skill", "id": "commit-message"}) };
        let r = tool.execute(&call, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        let v: Value = serde_json::from_str(&r.preview).unwrap();
        assert_eq!(v["installed"], true, "{v}");
        assert_eq!(v["audit"]["enabled"], false, "{v}");
        assert_eq!(v["audit"]["skipped"], true, "{v}");
        assert_eq!(*llm.calls.lock().unwrap(), 0, "dormant gate must not call the audit model");
        assert!(!home.join("audit_config.json").exists(), "dormant gate must not write a ledger");

        // Installed but disabled audit plugin: still dormant.
        let plug = home.join("plugins/tea-audit");
        std::fs::create_dir_all(&plug).unwrap();
        std::fs::write(plug.join("plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        std::fs::write(home.join("plugins").join("state.json"), r#"{"tea-audit": false}"#).unwrap();
        let call2 =
            ToolCall { id: "c2".into(), name: "plugin_market".into(), arguments: json!({"action": "install", "kind": "skill", "id": "code-review-checklist"}) };
        let r = tool.execute(&call2, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(*llm.calls.lock().unwrap(), 0, "disabled audit plugin keeps the gate dormant");

        // Explicitly enabled: the gate audits the install once and records the verdict.
        std::fs::write(home.join("plugins").join("state.json"), r#"{"tea-audit": true}"#).unwrap();
        let call3 =
            ToolCall { id: "c3".into(), name: "plugin_market".into(), arguments: json!({"action": "install", "kind": "skill", "id": "systematic-debugging"}) };
        let r = tool.execute(&call3, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        let v: Value = serde_json::from_str(&r.preview).unwrap();
        assert_eq!(v["audit"]["blocked"], false, "{v}");
        assert_eq!(*llm.calls.lock().unwrap(), 1, "active gate runs the audit model once");
        assert!(home.join("audit_config.json").is_file(), "active gate persists the audit record");
        let _ = std::fs::remove_dir_all(&home);
    }
}
