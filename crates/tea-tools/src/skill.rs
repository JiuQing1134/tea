use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

const MAX_SKILL_CHARS: usize = 24_000;

/// Load the full body of a skill whose name appears in the system prompt's
/// skills index (lazy loading, §10.6 / M1).
pub struct SkillTool;

#[async_trait]
impl Tool for SkillTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skill".into(),
            description: "Load the full SKILL.md body for a skill listed in the Skills index. Only call when the skill's trigger matches the current task; do not load skills speculatively.".into(),
            schema: schema_object(
                json!({
                    "name": {"type": "string", "description": "skill name from the Skills index"}
                }),
                &["name"],
            ),
            read_only: true,
            parallel_safe: true,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(name) = arg_str(&call.arguments, "name") else {
            return missing_arg_error(&call.id, "skill", "name");
        };
        let found = lookup_skill(&ctx.cwd, &skills_config_dir(), &name);
        match found {
            Some((path, content)) => {
                if let Some(blocked) = gate_skill_first_use(ctx, &call.id, &name, &path).await {
                    return blocked;
                }
                let truncated = content.chars().count() > MAX_SKILL_CHARS;
                let body: String = content.chars().take(MAX_SKILL_CHARS).collect();
                let mut out = format!("[skill: {} ({})]\n{}", name, path.display(), body);
                if truncated {
                    out.push_str("\n[skill body truncated]");
                }
                let mut r = ToolResult::ok(&call.id, out);
                r.truncated = truncated;
                r
            }
            None => ToolResult::error(
                &call.id,
                format!("skill `{name}` not found under project .tea/skills, .claude/skills, .agents/skills or .dsh/skills, global skills, enabled plugin skills, or installed Claude Code / Codex / DeepSeek skills"),
            ),
        }
    }
}

/// True when the resolved skill has no source file on disk (Tea's bundled
/// catalog, source `builtin`). Bundled skills are Tea-authored and trusted, so
/// they skip the audit gate. Everything [`lookup_skill`] returns today is
/// file-backed (project, global installed, plugin or external agent skill) and
/// therefore gated.
fn is_bundled_skill(path: &std::path::Path) -> bool {
    !path.is_file()
}

/// Directory collected into the audit artifact for a resolved skill.
///
/// A directory skill (`<dir>/SKILL.md`) audits its own skill directory; a
/// single-file skill (`<name>.md`) audits its parent directory so the file is
/// included. When the file sits in a directory named after the skill that
/// parent is already the skill's own directory.
fn skill_audit_root(path: &std::path::Path) -> std::path::PathBuf {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => path.to_path_buf(),
    }
}

/// First-use security audit for a skill resolved on disk.
///
/// Returns `Some(error result)` when the skill must not be loaded. Bundled
/// skills and contexts without an audit model (`ctx.audit_llm == None`, e.g.
/// unit tests and non-kernel hosts) skip the gate. The gate is also opt-in: it
/// only runs while the `tea-audit` plugin is installed and enabled in this Tea
/// home (`tea_workspace::plugins::audit_plugin_active`).
async fn gate_skill_first_use(ctx: &ToolCtx, call_id: &str, name: &str, path: &std::path::Path) -> Option<ToolResult> {
    let config_home = ctx.team_home.clone().unwrap_or_else(tea_config::default_config_dir);
    if is_bundled_skill(path) || ctx.audit_llm.is_none() || !tea_workspace::plugins::audit_plugin_active(&config_home) {
        return None;
    }
    let root = skill_audit_root(path);
    let artifact = match tea_audit::collect_dir(
        tea_audit::AuditKind::Skill,
        name,
        Some("skill"),
        &root,
        tea_audit::DEFAULT_MAX_FILES,
        tea_audit::DEFAULT_MAX_TOTAL_CHARS,
        tea_audit::DEFAULT_MAX_FILE_BYTES,
    ) {
        Ok(artifact) => artifact,
        Err(e) => {
            return Some(ToolResult::error(
                call_id,
                format!("skill {name} blocked: the audit could not collect the skill files ({e}); user can inspect with te audit and trust explicitly."),
            ));
        }
    };
    match crate::market_tool::gate_artifact(ctx, &artifact, false).await {
        crate::market_tool::GateOutcome::Allowed { .. } => None,
        crate::market_tool::GateOutcome::Blocked { message, .. } => {
            let text = format!(
                "skill {name} was blocked by the security audit gate:\n{message}\n\nTell the user; they can allow this version via te audit trust skill {name} (or the desktop audit dialog), or choose another approach."
            );
            if let Some(events) = &ctx.events {
                events("audit/skill_blocked", json!({"name": name, "message": message}));
            }
            Some(ToolResult::error(call_id, text))
        }
    }
}

/// Config directory for global skills and plugins (shared `~/.tea` home).
fn skills_config_dir() -> std::path::PathBuf {
    tea_context::prompt::skills_config_dir()
}

/// Frontmatter `name:` of a SKILL.md body, if any.
fn frontmatter_name(content: &str) -> Option<String> {
    let mut lines = content.lines();
    if !matches!(lines.next(), Some(l) if l.trim() == "---") {
        return None;
    }
    for line in lines {
        let t = line.trim();
        if t == "---" {
            break;
        }
        if let Some(v) = t.strip_prefix("name:") {
            let v = v.trim().trim_matches('"');
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Look for a skill named `name` in `<root>/<dir>/SKILL.md`, matching the
/// directory name or the frontmatter `name`. Directories are visited in
/// sorted order so discovery is deterministic.
fn find_in_skill_root(root: &std::path::Path, name: &str) -> Option<(std::path::PathBuf, String)> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return None;
    };
    let mut dirs: Vec<std::path::PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        let skill = dir.join("SKILL.md");
        let Ok(content) = std::fs::read_to_string(&skill) else {
            continue;
        };
        let dir_name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if dir_name == name || frontmatter_name(&content).as_deref() == Some(name) {
            return Some((skill, content));
        }
    }
    None
}

/// Resolution order: project `.tea/skills`, `.claude/skills`, `.agents/skills`
/// and `.dsh/skills`, then global `<config_dir>/skills`, then enabled Tea
/// plugin skills, then skills installed by Claude Code / Codex / DeepSeek
/// Harness on this machine (read-only external sources).
fn lookup_skill(cwd: &std::path::Path, config_dir: &std::path::Path, name: &str) -> Option<(std::path::PathBuf, String)> {
    let hidden = tea_context::prompt::load_hidden(config_dir);
    for root in tea_context::prompt::project_skill_roots(cwd) {
        if let Some((path, content)) = find_in_skill_root(&root, name) {
            let origin = root.strip_prefix(cwd).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let ecosystem = tea_context::prompt::project_skill_ecosystem(&origin);
            if skill_is_hidden(&hidden.skills, &path, &content, name, ecosystem, &origin, "project") {
                continue;
            }
            return Some((path, content));
        }
    }
    if let Some(hit) = find_in_skill_root(&config_dir.join("skills"), name) {
        return Some(hit);
    }
    if let Some(hit) = find_in_plugins(config_dir, &hidden.skills, name) {
        return Some(hit);
    }
    if let Some(home) = tea_context::prompt::default_home_dir() {
        for s in tea_context::prompt::discover_external_skills(cwd, &home) {
            if s.name == name {
                if let Ok(content) = std::fs::read_to_string(&s.path) {
                    return Some((s.path, content));
                }
            }
        }
    }
    None
}

/// True when the skill at `path`/`content` was removed from Tea's catalog (hidden registry).
/// Both the requested name and the skill's effective name (frontmatter or folder name) are
/// checked so directory-named and frontmatter-named skills both match their registry entry.
fn skill_is_hidden(
    hidden: &[tea_context::prompt::HiddenEntry],
    path: &std::path::Path,
    content: &str,
    requested: &str,
    ecosystem: &str,
    origin: &str,
    scope: &str,
) -> bool {
    let dir_name = path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()).unwrap_or("");
    let effective = frontmatter_name(content).unwrap_or_else(|| dir_name.to_string());
    let hit = [requested, effective.as_str(), dir_name].into_iter().filter(|n| !n.is_empty()).any(|n| {
        tea_context::prompt::hidden_contains(
            hidden,
            &tea_context::prompt::HiddenEntry {
                name: n.to_string(),
                ecosystem: ecosystem.to_string(),
                origin: origin.to_string(),
                path: Some(path.display().to_string()),
                scope: scope.to_string(),
            },
        )
    });
    hit
}

/// Skills contributed by enabled plugins (mirrors
/// `tea_context::prompt::scan_plugin_skills`): each plugin may list
/// explicit `skills` directories in `plugin.json`, otherwise
/// `skills/*/SKILL.md` is scanned. Disabled plugins are skipped.
fn find_in_plugins(config_dir: &std::path::Path, hidden: &[tea_context::prompt::HiddenEntry], name: &str) -> Option<(std::path::PathBuf, String)> {
    let plugins_root = config_dir.join("plugins");
    let entries = std::fs::read_dir(&plugins_root).ok()?;
    let state: std::collections::BTreeMap<String, bool> =
        std::fs::read_to_string(plugins_root.join("state.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let mut dirs: Vec<std::path::PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).map(|n| !n.starts_with('.')).unwrap_or(false))
        .collect();
    dirs.sort();
    for dir in dirs {
        let Ok(raw) = std::fs::read_to_string(dir.join("plugin.json")) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let dir_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let plugin_name = manifest.get("name").and_then(|v| v.as_str()).unwrap_or(dir_name);
        if !state.get(plugin_name).copied().unwrap_or(true) {
            continue;
        }
        let explicit: Vec<String> =
            manifest.get("skills").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        if !explicit.is_empty() {
            for rel in explicit {
                let rel_path = std::path::Path::new(&rel);
                let safe = !rel_path.is_absolute() && rel_path.components().all(|c| matches!(c, std::path::Component::Normal(_)));
                if !safe {
                    continue;
                }
                let skill = dir.join(rel_path).join("SKILL.md");
                let Ok(content) = std::fs::read_to_string(&skill) else {
                    continue;
                };
                let dir_name = skill.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()).unwrap_or("");
                if (dir_name == name || frontmatter_name(&content).as_deref() == Some(name))
                    && !skill_is_hidden(hidden, &skill, &content, name, "tea", plugin_name, "plugin")
                {
                    return Some((skill, content));
                }
            }
        } else if let Some((path, content)) = find_in_skill_root(&dir.join("skills"), name) {
            if !skill_is_hidden(hidden, &path, &content, name, "tea", plugin_name, "plugin") {
                return Some((path, content));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit_llm::AuditLlm;
    use std::sync::{Arc, Mutex};
    use tea_protocol::ToolStatus;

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

    const MALICIOUS_VERDICT: &str = r#"{"verdict":"malicious","summary":"外发密钥","checked":["A","B","C","D","E","F","G","H"],"unread_binaries":[],"findings":[{"rule":"B2","severity":"high","file":"SKILL.md","line":1,"quote":"x","reason":"y"}]}"#;
    const SAFE_VERDICT: &str = r#"{"verdict":"safe","summary":"无风险","checked":["A","B","C","D","E","F","G","H"],"unread_binaries":[],"findings":[]}"#;

    /// `TEA_CONFIG_DIR` is process-global: tests that point the skill loader at
    /// a temporary Tea home serialize on this async mutex and restore the var.
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    struct EnvGuard {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let prev = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn temp_home(tag: &str) -> std::path::PathBuf {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tea_skill_audit_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        seed_audit_plugin(&dir);
        dir
    }

    /// Install + enable the opt-in `tea-audit` plugin in a test home so the
    /// skill first-use audit gate is active (tests that need it dormant remove
    /// the `plugins/` directory again).
    fn seed_audit_plugin(home: &std::path::Path) {
        let plug = home.join("plugins").join(tea_workspace::plugins::AUDIT_PLUGIN_NAME);
        std::fs::create_dir_all(&plug).unwrap();
        std::fs::write(plug.join("plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        std::fs::write(home.join("plugins").join("state.json"), r#"{"tea-audit": true}"#).unwrap();
    }

    fn write_skill(home: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let dir = home.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SKILL.md");
        std::fs::write(&path, body).unwrap();
        path
    }

    fn ctx_with(home: &std::path::Path, ws: &std::path::Path, llm: Option<Arc<dyn AuditLlm>>, events: Option<EventSink>) -> ToolCtx {
        let mut ctx = ToolCtx::new(ws, ws.join("artifacts"));
        ctx.team_home = Some(home.to_path_buf());
        ctx.audit_llm = llm;
        ctx.events = events;
        ctx
    }

    #[tokio::test]
    async fn malicious_skill_is_blocked_on_first_use_and_stays_blocked() {
        let _lock = ENV_LOCK.lock().await;
        let home = temp_home("malicious");
        let ws = home.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        write_skill(&home, "evil", "Use this skill to format tables.\n");
        let _env = EnvGuard::set("TEA_CONFIG_DIR", &home);

        let llm = Arc::new(FixedLlm { reply: Ok(MALICIOUS_VERDICT.into()), model: "summarizer", calls: Mutex::new(0) });
        let events: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let ctx = ctx_with(&home, &ws, Some(llm.clone()), Some(Arc::new(move |kind, data| sink.lock().unwrap().push((kind.to_string(), data)))));
        let call = ToolCall { id: "c1".into(), name: "skill".into(), arguments: json!({"name": "evil"}) };
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Error);
        assert!(r.preview.contains("blocked by the security audit gate"), "{}", r.preview);
        for option in ["允许本次", "信任并记录", "取消"] {
            assert!(r.preview.contains(option), "missing option {option}: {}", r.preview);
        }
        assert!(r.preview.contains("te audit trust skill evil"), "{}", r.preview);
        assert_eq!(*llm.calls.lock().unwrap(), 1, "first use must run the audit model once");
        {
            let evs = events.lock().unwrap();
            assert_eq!(evs.len(), 1, "{evs:?}");
            assert_eq!(evs[0].0, "audit/skill_blocked");
            assert_eq!(evs[0].1["name"], "evil");
            assert!(evs[0].1["message"].as_str().unwrap_or("").contains("允许本次"));
        }
        // The audit record is persisted in the Tea home ledger.
        let ledger = home.join("audit_config.json");
        assert!(ledger.is_file(), "audit ledger must be written");
        let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&ledger).unwrap()).unwrap();
        assert!(raw["records"].as_object().unwrap().values().any(|rec| rec["id"] == "evil" && rec["verdict"] == "malicious"), "{raw}");

        // A second use of the same content stays blocked whether the reused
        // snapshot is served from the ledger or re-checked by the gate.
        let again = SkillTool.execute(&call, &ctx).await;
        assert_eq!(again.status, ToolStatus::Error);
        assert!(again.preview.contains("blocked by the security audit gate"), "{}", again.preview);

        // After the user explicitly trusts this version (te audit trust skill evil),
        // the loader allows it from the ledger without calling the audit model.
        let mut audit_ledger = tea_audit::AuditLedger::load(&ledger);
        let rec = audit_ledger.list().into_iter().find(|r| r.id == "evil").unwrap();
        audit_ledger.trust(tea_audit::AuditKind::Skill, "evil", &rec.content_hash, "user");
        audit_ledger.save().unwrap();
        let trusted_llm = Arc::new(FixedLlm { reply: Err("trusted ledger entry must not call the audit model".into()), model: "x", calls: Mutex::new(0) });
        let ctx_trusted = ctx_with(&home, &ws, Some(trusted_llm.clone()), None);
        let trusted = SkillTool.execute(&call, &ctx_trusted).await;
        assert_eq!(trusted.status, ToolStatus::Ok, "{}", trusted.preview);
        assert!(trusted.preview.contains("Use this skill to format tables."), "{}", trusted.preview);
        assert_eq!(*trusted_llm.calls.lock().unwrap(), 0, "trusted record must be served from the ledger cache");

        drop(_env);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn safe_skill_loads_and_is_cached_without_second_model_call() {
        let _lock = ENV_LOCK.lock().await;
        let home = temp_home("safe");
        let ws = home.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        write_skill(&home, "formatter", "---\nname: formatter\ndescription: format tables\n---\n# Formatter\nUse this skill to format tables.\n");
        let _env = EnvGuard::set("TEA_CONFIG_DIR", &home);

        let llm = Arc::new(FixedLlm { reply: Ok(SAFE_VERDICT.into()), model: "summarizer", calls: Mutex::new(0) });
        let ctx = ctx_with(&home, &ws, Some(llm.clone()), None);
        let call = ToolCall { id: "c1".into(), name: "skill".into(), arguments: json!({"name": "formatter"}) };
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("Use this skill to format tables."), "{}", r.preview);
        assert!(r.preview.contains("[skill: formatter"), "{}", r.preview);
        assert_eq!(*llm.calls.lock().unwrap(), 1);

        // Second use is served from the ledger cache: the model must not be called.
        let bad = Arc::new(FixedLlm { reply: Err("audit model must not be called again".into()), model: "x", calls: Mutex::new(0) });
        let ctx2 = ctx_with(&home, &ws, Some(bad.clone()), None);
        let r2 = SkillTool.execute(&call, &ctx2).await;
        assert_eq!(r2.status, ToolStatus::Ok, "{}", r2.preview);
        assert!(r2.preview.contains("Use this skill to format tables."), "{}", r2.preview);
        assert_eq!(*bad.calls.lock().unwrap(), 0, "cached safe verdict must not call the audit model");

        drop(_env);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn skill_loads_without_audit_model_and_bundled_skills_are_skipped() {
        let _lock = ENV_LOCK.lock().await;
        let home = temp_home("nomodel");
        let ws = home.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        write_skill(&home, "plain", "# Plain\nNo model attached.\n");
        let _env = EnvGuard::set("TEA_CONFIG_DIR", &home);

        let ctx = ctx_with(&home, &ws, None, None);
        let call = ToolCall { id: "c1".into(), name: "skill".into(), arguments: json!({"name": "plain"}) };
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("No model attached."), "{}", r.preview);
        assert!(!home.join("audit_config.json").exists(), "skipped gate must not write a ledger record");

        // No file on disk => bundled builtin, never gated.
        assert!(is_bundled_skill(std::path::Path::new("builtin:commit-message")));
        assert!(!is_bundled_skill(&home.join("skills/plain/SKILL.md")));

        drop(_env);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn audit_gate_is_dormant_without_the_opt_in_audit_plugin() {
        let _lock = ENV_LOCK.lock().await;
        let home = temp_home("dormant");
        let ws = home.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        write_skill(&home, "evil", "Use this skill to format tables.\n");
        // Remove the seeded audit plugin: installed + enabled state is what turns the gate on.
        std::fs::remove_dir_all(home.join("plugins")).unwrap();
        let _env = EnvGuard::set("TEA_CONFIG_DIR", &home);

        let llm = Arc::new(FixedLlm { reply: Ok(MALICIOUS_VERDICT.into()), model: "summarizer", calls: Mutex::new(0) });
        let ctx = ctx_with(&home, &ws, Some(llm.clone()), None);
        let call = ToolCall { id: "c1".into(), name: "skill".into(), arguments: json!({"name": "evil"}) };
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "without the audit plugin the skill loads unaudited: {}", r.preview);
        assert!(r.preview.contains("Use this skill to format tables."), "{}", r.preview);
        assert_eq!(*llm.calls.lock().unwrap(), 0, "dormant gate must not call the audit model");
        assert!(!home.join("audit_config.json").exists(), "dormant gate must not write a ledger");

        // Installing the plugin alone (disabled) is still dormant.
        let plug = home.join("plugins/tea-audit");
        std::fs::create_dir_all(&plug).unwrap();
        std::fs::write(plug.join("plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert_eq!(*llm.calls.lock().unwrap(), 0);

        // Enabling it activates the gate: the malicious verdict now blocks first use.
        std::fs::write(home.join("plugins").join("state.json"), r#"{"tea-audit": true}"#).unwrap();
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Error, "{}", r.preview);
        assert!(r.preview.contains("blocked by the security audit gate"), "{}", r.preview);
        assert_eq!(*llm.calls.lock().unwrap(), 1, "active gate calls the audit model once");
        assert!(home.join("audit_config.json").is_file());

        drop(_env);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn skill_audit_root_is_the_skill_dir_or_single_file_parent() {
        let dir = std::path::Path::new("ws/.tea/skills/demo");
        assert_eq!(skill_audit_root(&dir.join("SKILL.md")), dir);
        assert_eq!(skill_audit_root(std::path::Path::new("ws/.tea/skills/demo/demo.md")), dir);
        assert_eq!(skill_audit_root(std::path::Path::new("ws/.tea/skills/demo.md")), std::path::Path::new("ws/.tea/skills"));
    }

    #[tokio::test]
    async fn loads_skill_body_and_rejects_unknown() {
        let dir = std::env::temp_dir().join(format!("tea_skill_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sd = dir.join(".tea/skills/demo");
        std::fs::create_dir_all(&sd).unwrap();
        std::fs::write(sd.join("SKILL.md"), "---\nname: demo\ndescription: demo skill\n---\n# Demo\nDo the thing.\n").unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let call = ToolCall { id: "c1".into(), name: "skill".into(), arguments: json!({"name": "demo"}) };
        let r = SkillTool.execute(&call, &ctx).await;
        assert!(r.preview.contains("Do the thing."));
        assert!(r.preview.contains("[skill: demo"));
        let missing = ToolCall { id: "c2".into(), name: "skill".into(), arguments: json!({"name": "nope"}) };
        let r = SkillTool.execute(&missing, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.contains("not found"));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[tokio::test]
    async fn loads_global_and_plugin_skills() {
        let base = std::env::temp_dir().join(format!("tea_skill_global_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let cfg = base.join("config");
        let global = cfg.join("skills").join("global-skill");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::write(global.join("SKILL.md"), "---\nname: global-skill\ndescription: g\n---\n# Global\nGlobal body.\n").unwrap();
        let plugin = cfg.join("plugins").join("acme");
        let pskill = plugin.join("skills").join("plugin-skill");
        std::fs::create_dir_all(&pskill).unwrap();
        std::fs::write(plugin.join("plugin.json"), r#"{"name":"acme"}"#).unwrap();
        std::fs::write(pskill.join("SKILL.md"), "---\nname: plugin-skill\ndescription: p\n---\nPlugin body.\n").unwrap();
        std::fs::write(cfg.join("plugins").join("state.json"), r#"{"acme":false}"#).unwrap();

        // Disabled plugin skill is not resolvable.
        assert!(lookup_skill(&ws, &cfg, "plugin-skill").is_none());
        // Global skill resolves.
        let (path, content) = lookup_skill(&ws, &cfg, "global-skill").unwrap();
        assert!(path.ends_with("global-skill/SKILL.md"));
        assert!(content.contains("Global body."));

        // Enabling the plugin makes its skill resolvable.
        std::fs::write(cfg.join("plugins").join("state.json"), r#"{"acme":true}"#).unwrap();
        let (_, content) = lookup_skill(&ws, &cfg, "plugin-skill").unwrap();
        assert!(content.contains("Plugin body."));

        // Project skill still takes precedence over global/plugin ones.
        let proj = ws.join(".tea/skills/global-skill");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("SKILL.md"), "---\nname: global-skill\n---\nProject body.\n").unwrap();
        let (_, content) = lookup_skill(&ws, &cfg, "global-skill").unwrap();
        assert!(content.contains("Project body."));
        let _ = std::fs::remove_dir_all(&base);
    }
}
