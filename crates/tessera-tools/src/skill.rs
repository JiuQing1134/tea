use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tessera_protocol::{ToolCall, ToolResult, ToolSpec};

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
        let mut found = None;
        for root in [
            ctx.cwd.join(".tessera").join("skills"),
            ctx.cwd.join(".claude").join("skills"),
        ] {
            let Ok(rd) = std::fs::read_dir(&root) else {
                continue;
            };
            let mut dirs: Vec<std::path::PathBuf> =
                rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
            dirs.sort();
            for dir in dirs {
                let skill = dir.join("SKILL.md");
                let Ok(content) = std::fs::read_to_string(&skill) else {
                    continue;
                };
                let dir_name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
                let fm_name = {
                    let mut lines = content.lines();
                    let mut parsed = None;
                    if matches!(lines.next(), Some(l) if l.trim() == "---") {
                        for line in lines {
                            let t = line.trim();
                            if t == "---" {
                                break;
                            }
                            if let Some(v) = t.strip_prefix("name:") {
                                parsed = Some(v.trim().trim_matches('"').to_string());
                            }
                        }
                    }
                    parsed
                };
                if dir_name == name || fm_name.as_deref() == Some(name.as_str()) {
                    found = Some((skill, content));
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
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
                format!("skill `{name}` not found under .tessera/skills or .claude/skills"),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn loads_skill_body_and_rejects_unknown() {
        let dir = std::env::temp_dir().join(format!("tessera_skill_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sd = dir.join(".tessera/skills/demo");
        std::fs::create_dir_all(&sd).unwrap();
        std::fs::write(
            sd.join("SKILL.md"),
            "---\nname: demo\ndescription: demo skill\n---\n# Demo\nDo the thing.\n",
        )
        .unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let call = ToolCall {
            id: "c1".into(),
            name: "skill".into(),
            arguments: json!({"name": "demo"}),
        };
        let r = SkillTool.execute(&call, &ctx).await;
        assert!(r.preview.contains("Do the thing."));
        assert!(r.preview.contains("[skill: demo"));
        let missing = ToolCall {
            id: "c2".into(),
            name: "skill".into(),
            arguments: json!({"name": "nope"}),
        };
        let r = SkillTool.execute(&missing, &ctx).await;
        assert_eq!(r.status, tessera_protocol::ToolStatus::Error);
        assert!(r.preview.contains("not found"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
