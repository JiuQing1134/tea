//! Model-facing Team board tools for Tea's [`ToolRegistry`].
//!
//! Thin adapter over [`tea_team::tools`] (the one shared implementation used
//! by Tea and the MCP bridge): each [`TeamTool`] wraps one definition from
//! [`tea_team::tools::tool_defs`] and executes it against the board discovered
//! for the current [`ToolCtx`] (`ctx.cwd` + `ctx.team_home`, defaulting to the
//! user's Tea config dir).

use crate::tool::{Tool, ToolCtx};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

/// Maximum characters of serialized tool output returned to the model.
pub const MAX_TEAM_TOOL_RESULT_CHARS: usize = 12_000;

/// Fallback member id used when the kernel did not attach one to the context.
pub const DEFAULT_TEAM_ACTOR: &str = "tea:local";

/// User's Tea home directory (`tea_config::default_config_dir()`).
pub fn default_team_home() -> PathBuf {
    tea_config::default_config_dir()
}

/// Board for the tool context: `ctx.team_home` when set, otherwise the user's
/// Tea config dir; workspace is `ctx.cwd`.
pub fn team_board_for(ctx: &ToolCtx) -> Result<tea_team::Board, String> {
    let home = ctx.team_home.clone().unwrap_or_else(default_team_home);
    Ok(tea_team::Board::discover(ctx.cwd.as_ref(), &home))
}

/// Member id of the calling Tea agent (`tea:...`), defaulting to `tea:local`.
pub fn team_actor(ctx: &ToolCtx) -> String {
    ctx.team_member.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| DEFAULT_TEAM_ACTOR.to_string())
}

/// Best-effort board handle for kernel background publishing. Resolves the
/// board under `home` (defaulting to [`default_team_home`]) for `cwd`; returns
/// `None` when the board directory could not be created/opened.
pub fn team_board_at(home: Option<&Path>, cwd: &Path) -> Option<tea_team::Board> {
    let home = home.map(Path::to_path_buf).unwrap_or_else(default_team_home);
    plant_board(&home, cwd)
}

/// Like [`team_board_at`] with an explicit tea home directory.
pub fn board_at(home: &Path, cwd: &Path) -> Option<tea_team::Board> {
    plant_board(home, cwd)
}

fn plant_board(home: &Path, cwd: &Path) -> Option<tea_team::Board> {
    let board = tea_team::Board::discover(cwd, home);
    if board.dir().is_dir() {
        Some(board)
    } else {
        None
    }
}

/// One registered team tool backed by a shared `tea_team::tools` definition.
pub struct TeamTool {
    name: String,
    description: String,
    schema: Value,
    read_only: bool,
}

impl TeamTool {
    fn from_def(def: &Value) -> Option<Self> {
        let name = def.get("name")?.as_str()?.to_string();
        let description = def.get("description").and_then(Value::as_str).unwrap_or("").to_string();
        let schema = def.get("inputSchema").cloned().unwrap_or_else(|| json!({"type": "object", "properties": {}, "required": []}));
        let read_only = tea_team::tools::is_read_only_tool(&name);
        Some(Self { name, description, schema, read_only })
    }

    /// Tool name (`team_...`).
    pub fn name(&self) -> &str {
        &self.name
    }
}

fn cap_result_text(text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text;
    }
    let marker = "\n... [truncated]";
    let keep = max_chars.saturating_sub(marker.chars().count());
    let mut out: String = text.chars().take(keep).collect();
    out.push_str(marker);
    out
}

#[async_trait]
impl Tool for TeamTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: self.description.clone(),
            schema: self.schema.clone(),
            read_only: self.read_only,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let board = match team_board_for(ctx) {
            Ok(board) => board,
            Err(e) => return ToolResult::error(&call.id, format!("{}: {e}", self.name)),
        };
        let actor = team_actor(ctx);
        match tea_team::tools::call_tool(&board, &actor, &self.name, &call.arguments) {
            Ok(value) => {
                let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string());
                ToolResult::ok(&call.id, cap_result_text(text, MAX_TEAM_TOOL_RESULT_CHARS))
            }
            Err(e) => ToolResult::error(&call.id, format!("{}: {e}", self.name)),
        }
    }
}

/// Build one [`TeamTool`] per shared team tool definition.
pub fn team_tools() -> Vec<Arc<dyn Tool>> {
    tea_team::tools::tool_defs().iter().filter_map(TeamTool::from_def).map(|tool| Arc::new(tool) as Arc<dyn Tool>).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tea_protocol::ToolStatus;

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tea-tools-team-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tool_by_name(name: &str) -> Arc<dyn Tool> {
        team_tools().into_iter().find(|t| t.spec().name == name).unwrap_or_else(|| panic!("missing team tool {name}"))
    }

    #[test]
    fn team_tools_cover_all_definitions_with_expected_specs() {
        let tools = team_tools();
        assert_eq!(tools.len(), tea_team::tools::TOOL_NAMES.len());
        let mut names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
        names.sort();
        let mut expected: Vec<String> = tea_team::tools::TOOL_NAMES.iter().map(|s| s.to_string()).collect();
        expected.sort();
        assert_eq!(names, expected);
        for tool in &tools {
            let spec = tool.spec();
            assert!(!spec.description.is_empty(), "{} description", spec.name);
            assert_eq!(spec.schema["type"], "object", "{} schema", spec.name);
            assert!(!spec.parallel_safe, "{} parallel_safe", spec.name);
            assert!(!spec.irreversible, "{} irreversible", spec.name);
            let expected_ro = matches!(spec.name.as_str(), "team_status" | "team_task_list" | "team_task_get" | "team_inbox" | "team_member_read");
            assert_eq!(spec.read_only, expected_ro, "{} read_only", spec.name);
        }
    }

    #[test]
    fn team_tools_are_registered_in_default_registry() {
        let dir = temp_dir("registry");
        let reg = crate::default_registry(dir.join("artifacts"));
        for name in tea_team::tools::TOOL_NAMES {
            let tool = reg.get(name).unwrap_or_else(|| panic!("{name} missing from default_registry"));
            assert_eq!(tool.spec().name, name);
        }
        let mut registered = 0;
        for name in reg.names() {
            if name.starts_with("team_") {
                registered += 1;
            }
        }
        assert_eq!(registered, tea_team::tools::TOOL_NAMES.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn team_task_create_and_list_use_actor_and_temp_team_home() {
        let root = temp_dir("create");
        let ws = root.join("ws");
        let home = root.join("team_home");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        let mut ctx = ToolCtx::new(&ws, ws.join("artifacts"));
        ctx.team_member = Some("tea:test".to_string());
        ctx.team_home = Some(home.clone());
        assert_eq!(team_actor(&ctx), "tea:test");

        let create = tool_by_name("team_task_create");
        let res = create
            .execute(
                &ToolCall {
                    id: "c1".into(),
                    name: "team_task_create".into(),
                    arguments: json!({"title": "Wire the board", "description": "Integration test"}),
                },
                &ctx,
            )
            .await;
        assert_eq!(res.status, ToolStatus::Ok, "{}", res.preview);
        let created: Value = serde_json::from_str(&res.preview).expect("create returns JSON");
        assert_eq!(created["task"]["id"], "T-1");
        assert_eq!(created["task"]["created_by"], "tea:test");

        let list = tool_by_name("team_task_list");
        let res = list.execute(&ToolCall { id: "c2".into(), name: "team_task_list".into(), arguments: json!({}) }, &ctx).await;
        assert_eq!(res.status, ToolStatus::Ok, "{}", res.preview);
        let listed: Value = serde_json::from_str(&res.preview).expect("list returns JSON");
        let tasks = listed["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["title"], "Wire the board");

        // The board lives under the explicit team_home, and the actor is the
        // context's team_member id.
        let board = board_at(&home, &ws).expect("board created under team_home");
        let state = board.snapshot().unwrap();
        assert_eq!(state.tasks.len(), 1);
        let member = state.members.get("tea:test").expect("auto-joined actor");
        assert_eq!(member.vendor, "tea");
        assert!(member.attached);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn team_actor_defaults_to_tea_local_and_errors_are_reported() {
        let root = temp_dir("defaults");
        let mut ctx = ToolCtx::new(&root, root.join("artifacts"));
        ctx.team_home = Some(root.join("home"));
        assert_eq!(team_actor(&ctx), "tea:local");

        let get = tool_by_name("team_task_get");
        let res = get.execute(&ToolCall { id: "g1".into(), name: "team_task_get".into(), arguments: json!({"id": "T-404"}) }, &ctx).await;
        assert_eq!(res.status, ToolStatus::Error);
        assert!(res.preview.starts_with("team_task_get: "), "{}", res.preview);
        assert!(res.preview.contains("T-404"), "{}", res.preview);

        let create = tool_by_name("team_task_create");
        let res = create
            .execute(&ToolCall { id: "c1".into(), name: "team_task_create".into(), arguments: json!({"title": "by local", "description": ""}) }, &ctx)
            .await;
        assert_eq!(res.status, ToolStatus::Ok, "{}", res.preview);
        let board = board_at(&root.join("home"), &root).unwrap();
        assert!(board.snapshot().unwrap().members.contains_key("tea:local"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
