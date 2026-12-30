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
/// skills skip the gate. The gate is opt-in and lives in the standalone
/// `tea-audit` plugin engine: it only runs while the plugin is installed, its
/// engine was compiled and it is enabled (`tea_workspace::plugins::audit_plugin_active`).
async fn gate_skill_first_use(ctx: &ToolCtx, call_id: &str, name: &str, path: &std::path::Path) -> Option<ToolResult> {
    let config_home = ctx.team_home.clone().unwrap_or_else(tea_config::default_config_dir);
    if is_bundled_skill(path) || !tea_workspace::plugins::audit_plugin_active(&config_home) {
        return None;
    }
    let root = skill_audit_root(path);
    let mut request = json!({
        "op": "gate",
        "kind": "skill",
        "id": name,
        "source": "skill",
        "root": root.display().to_string(),
        "ledger": config_home.join("audit_config.json").display().to_string(),
        "allow_once": false,
        "config_dir": config_home.display().to_string(),
    });
    if let Ok(exe) = std::env::current_exe() {
        request["te_bin"] = json!(exe.display().to_string());
    }
    match tea_workspace::plugins::call_audit_plugin(&config_home, &request) {
        Ok(decision) if decision["blocked"].as_bool() != Some(true) => None,
        Ok(decision) => {
            let message = decision["message"].as_str().unwrap_or("audit blocked the skill").to_string();
            Some(blocked_skill(ctx, call_id, name, message))
        }
        Err(e) => {
            let message = format!("审计未完成（{e}）；按默认阻止处理。可选项：允许本次 / 信任并记录 / 取消。（命令行：te audit trust skill {name}）");
            Some(blocked_skill(ctx, call_id, name, message))
        }
    }
}

fn blocked_skill(ctx: &ToolCtx, call_id: &str, name: &str, message: String) -> ToolResult {
    let text = format!(
        "skill {name} was blocked by the security audit gate:\n{message}\n\nTell the user; they can allow this version via te audit trust skill {name} (or the desktop audit dialog), or choose another approach."
    );
    if let Some(events) = &ctx.events {
        events("audit/skill_blocked", json!({"name": name, "message": message}));
    }
    ToolResult::error(call_id, text)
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
    use std::sync::{Arc, Mutex};
    use tea_protocol::ToolStatus;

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
        dir
    }

    fn write_skill(home: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let dir = home.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SKILL.md");
        std::fs::write(&path, body).unwrap();
        path
    }

    fn ctx_with(home: &std::path::Path, ws: &std::path::Path, events: Option<EventSink>) -> ToolCtx {
        let mut ctx = ToolCtx::new(ws, ws.join("artifacts"));
        ctx.team_home = Some(home.to_path_buf());
        ctx.events = events;
        ctx
    }

    /// Install + enable a stub audit plugin engine in `home` that answers every
    /// gate request with `response` (a plugin gate decision JSON).
    fn seed_engine_stub(home: &std::path::Path, response: &str) {
        let dir = home.join("plugins").join("tea-audit");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(dir.join("plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        std::fs::write(home.join("plugins").join("state.json"), r#"{"tea-audit": true}"#).unwrap();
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

    const BLOCKED_STUB: &str =
        r#"{"blocked":true,"from_cache":false,"verdict":"malicious","summary":"bad","message":"audit blocked by stub","kind":"skill","id":"evil"}"#;
    const ALLOWED_STUB: &str = r#"{"blocked":false,"from_cache":false,"verdict":"safe","summary":"ok","model":"stub","kind":"skill","id":"x"}"#;

    #[tokio::test]
    async fn blocked_skill_is_rejected_with_gate_message_and_event() {
        let _lock = ENV_LOCK.lock().await;
        let home = temp_home("blocked");
        let ws = home.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        write_skill(&home, "evil", "Use this skill to format tables.\n");
        let _env = EnvGuard::set("TEA_CONFIG_DIR", &home);
        seed_engine_stub(&home, BLOCKED_STUB);
        let events: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let ctx = ctx_with(&home, &ws, Some(Arc::new(move |kind, data| sink.lock().unwrap().push((kind.to_string(), data)))));
        let call = ToolCall { id: "c1".into(), name: "skill".into(), arguments: json!({"name": "evil"}) };
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Error);
        assert!(r.preview.contains("blocked by the security audit gate"), "{}", r.preview);
        assert!(r.preview.contains("audit blocked by stub"), "blocked message comes from the plugin engine: {}", r.preview);
        assert!(r.preview.contains("te audit trust skill evil"), "{}", r.preview);
        let evs = events.lock().unwrap();
        assert_eq!(evs.len(), 1, "{evs:?}");
        assert_eq!(evs[0].0, "audit/skill_blocked");
        assert_eq!(evs[0].1["name"], "evil");
        assert!(evs[0].1["message"].as_str().unwrap_or("").contains("audit blocked by stub"));
        drop(_env);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn allowed_skill_loads_when_the_plugin_engine_allows_it() {
        let _lock = ENV_LOCK.lock().await;
        let home = temp_home("allowed");
        let ws = home.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        write_skill(&home, "formatter", "---\nname: formatter\ndescription: format tables\n---\n# Formatter\nUse this skill to format tables.\n");
        let _env = EnvGuard::set("TEA_CONFIG_DIR", &home);
        seed_engine_stub(&home, ALLOWED_STUB);
        let ctx = ctx_with(&home, &ws, None);
        let call = ToolCall { id: "c1".into(), name: "skill".into(), arguments: json!({"name": "formatter"}) };
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        assert!(r.preview.contains("Use this skill to format tables."), "{}", r.preview);
        assert!(r.preview.contains("[skill: formatter"), "{}", r.preview);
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
        let _env = EnvGuard::set("TEA_CONFIG_DIR", &home);
        let ctx = ctx_with(&home, &ws, None);
        let call = ToolCall { id: "c1".into(), name: "skill".into(), arguments: json!({"name": "evil"}) };

        // No plugin installed: the skill loads unaudited.
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "without the audit plugin the skill loads unaudited: {}", r.preview);
        assert!(r.preview.contains("Use this skill to format tables."), "{}", r.preview);
        assert!(!home.join("audit_config.json").exists(), "dormant gate must not write a ledger");

        // Plugin files + enabled state but no compiled engine: still dormant.
        let plug = home.join("plugins/tea-audit");
        std::fs::create_dir_all(&plug).unwrap();
        std::fs::write(plug.join("plugin.json"), r#"{"name":"tea-audit","version":"1.0.0"}"#).unwrap();
        std::fs::write(home.join("plugins").join("state.json"), r#"{"tea-audit": true}"#).unwrap();
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Ok, "enabled without a compiled engine stays dormant: {}", r.preview);

        // A compiled engine that blocks first use now rejects the skill.
        seed_engine_stub(&home, BLOCKED_STUB);
        let r = SkillTool.execute(&call, &ctx).await;
        assert_eq!(r.status, ToolStatus::Error, "{}", r.preview);
        assert!(r.preview.contains("blocked by the security audit gate"), "{}", r.preview);

        drop(_env);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn skill_loads_without_audit_plugin_and_bundled_skills_are_skipped() {
        let _lock = ENV_LOCK.lock().await;
        let home = temp_home("nomodel");
        let ws = home.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        write_skill(&home, "plain", "# Plain\nNo model attached.\n");
        let _env = EnvGuard::set("TEA_CONFIG_DIR", &home);

        let ctx = ctx_with(&home, &ws, None);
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

    #[test]
    fn skill_audit_root_is_the_skill_dir_or_single_file_parent() {
        let dir = std::path::Path::new("ws/.tea/skills/demo");
        assert_eq!(skill_audit_root(&dir.join("SKILL.md")), dir);
        assert_eq!(skill_audit_root(std::path::Path::new("ws/.tea/skills/demo/demo.md")), dir);
        assert_eq!(skill_audit_root(std::path::Path::new("ws/.tea/skills/demo.md")), std::path::Path::new("ws/.tea/skills"));
    }

    #[tokio::test]
    async fn loads_skill_body_and_rejects_unknown() {
        // `TEA_CONFIG_DIR` is process-global: serialize with the audit tests
        // that point it at stub plugin homes (an active audit plugin would
        // otherwise gate this skill mid-test).
        let _lock = ENV_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("tea_skill_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _env = EnvGuard::set("TEA_CONFIG_DIR", &dir.join("config"));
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
