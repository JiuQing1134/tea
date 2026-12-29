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
