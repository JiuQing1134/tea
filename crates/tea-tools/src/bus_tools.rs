//! Model-facing interop bus tools for Tea's [`ToolRegistry`].
//!
//! Thin adapter over [`tea_bus::tools`] (the one shared implementation used by
//! Tea, the MCP bridge and the `te bus` CLI): each [`BusTool`] wraps one
//! definition from [`tea_bus::tools::tool_defs`] and executes it against the
//! bus discovered for the current [`ToolCtx`] (`ctx.cwd` + `ctx.team_home`,
//! defaulting to the user's Tea config dir; `TEA_BUS_DIR` is honored by
//! [`tea_bus::Bus::discover`]).

use crate::tool::{Tool, ToolCtx};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

/// Maximum characters of serialized tool output returned to the model.
pub const MAX_BUS_TOOL_RESULT_CHARS: usize = 12_000;

/// Fallback peer id used when the kernel did not attach one to the context.
pub const DEFAULT_BUS_ACTOR: &str = "tea:local";

/// User's Tea home directory (`tea_config::default_config_dir()`).
pub fn default_bus_home() -> PathBuf {
    tea_config::default_config_dir()
}

/// Bus for the tool context: `ctx.team_home` when set, otherwise the user's
/// Tea config dir; workspace is `ctx.cwd`.
pub fn bus_for(ctx: &ToolCtx) -> tea_bus::Bus {
    let home = ctx.team_home.clone().unwrap_or_else(default_bus_home);
    tea_bus::Bus::discover(ctx.cwd.as_ref(), &home)
}

/// Peer id of the calling Tea agent (`tea:...`), defaulting to `tea:local`.
pub fn bus_actor(ctx: &ToolCtx) -> String {
    ctx.team_member.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| DEFAULT_BUS_ACTOR.to_string())
}

/// Best-effort bus handle for kernel background publishing. Resolves the bus
/// under `home` (defaulting to [`default_bus_home`]) for `cwd`; returns `None`
/// when the bus directory could not be created/opened. `TEA_BUS_DIR` is
/// honored by [`tea_bus::Bus::discover`].
pub fn bus_at(home: Option<&Path>, cwd: &Path) -> Option<tea_bus::Bus> {
    let home = home.map(Path::to_path_buf).unwrap_or_else(default_bus_home);
    plant_bus(&home, cwd)
}

fn plant_bus(home: &Path, cwd: &Path) -> Option<tea_bus::Bus> {
    let bus = tea_bus::Bus::discover(cwd, home);
    if bus.dir().is_dir() {
        Some(bus)
    } else {
        None
    }
}

/// One registered interop bus tool backed by a shared `tea_bus::tools`
/// definition.
pub struct BusTool {
    name: String,
    description: String,
    schema: Value,
    read_only: bool,
}

impl BusTool {
    fn from_def(def: &Value) -> Option<Self> {
        let name = def.get("name")?.as_str()?.to_string();
        let description = def.get("description").and_then(Value::as_str).unwrap_or("").to_string();
        let schema = def.get("inputSchema").cloned().unwrap_or_else(|| json!({"type": "object", "properties": {}, "required": []}));
        let read_only = tea_bus::tools::is_read_only_tool(&name);
        Some(Self { name, description, schema, read_only })
    }

    /// Tool name (`agent_...`).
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
impl Tool for BusTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: self.description.clone(),
            schema: self.schema.clone(),
            read_only: self.read_only,
            parallel_safe: self.read_only,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let bus = bus_for(ctx);
        let actor = bus_actor(ctx);
        match tea_bus::tools::call_tool(&bus, &actor, &self.name, &call.arguments) {
            Ok(value) => {
                let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string());
                ToolResult::ok(&call.id, cap_result_text(text, MAX_BUS_TOOL_RESULT_CHARS))
            }
            Err(e) => ToolResult::error(&call.id, format!("{}: {e}", self.name)),
        }
    }
}

/// Build one [`BusTool`] per shared interop bus tool definition.
pub fn bus_tools() -> Vec<Arc<dyn Tool>> {
    tea_bus::tools::tool_defs().iter().filter_map(BusTool::from_def).map(|tool| Arc::new(tool) as Arc<dyn Tool>).collect()
}

/// Register the seven interop bus tools on `reg`.
pub fn register(reg: &mut crate::tool::ToolRegistry) {
    for tool in bus_tools() {
        reg.register_shared(tool);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tea_protocol::ToolStatus;

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tea-tools-bus-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tool_by_name(name: &str) -> Arc<dyn Tool> {
        bus_tools().into_iter().find(|t| t.spec().name == name).unwrap_or_else(|| panic!("missing bus tool {name}"))
    }

    #[test]
    fn bus_tools_cover_all_definitions_with_expected_specs() {
        let tools = bus_tools();
        assert_eq!(tools.len(), tea_bus::tools::TOOL_NAMES.len());
        assert_eq!(tools.len(), 7);
        let mut names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
        names.sort();
        let mut expected: Vec<String> = tea_bus::tools::TOOL_NAMES.iter().map(|s| s.to_string()).collect();
        expected.sort();
        assert_eq!(names, expected);
        for tool in &tools {
            let spec = tool.spec();
            assert!(!spec.description.is_empty(), "{} description", spec.name);
            assert_eq!(spec.schema["type"], "object", "{} schema", spec.name);
            assert!(!spec.irreversible, "{} irreversible", spec.name);
            let expected_ro = matches!(spec.name.as_str(), "agent_list" | "agent_status" | "agent_transcript" | "agent_tasks" | "agent_inbox");
            assert_eq!(spec.read_only, expected_ro, "{} read_only", spec.name);
            assert_eq!(spec.parallel_safe, expected_ro, "{} parallel_safe", spec.name);
        }
    }

    #[test]
    fn bus_tools_are_registered_in_default_registry() {
        let dir = temp_dir("registry");
        let reg = crate::default_registry(dir.join("artifacts"));
        for name in tea_bus::tools::TOOL_NAMES {
            let tool = reg.get(name).unwrap_or_else(|| panic!("{name} missing from default_registry"));
            assert_eq!(tool.spec().name, name);
        }
        let mut registered = 0;
        for name in reg.names() {
            if name.starts_with("agent_") {
                registered += 1;
            }
        }
        assert_eq!(registered, tea_bus::tools::TOOL_NAMES.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bus_tool_executes_send_inbox_list_and_errors() {
        let root = temp_dir("execute");
        let ws = root.join("ws");
        let home = root.join("home");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        let mut ctx = ToolCtx::new(&ws, ws.join("artifacts"));
        ctx.team_member = Some("tea:test".to_string());
        ctx.team_home = Some(home.clone());
        assert_eq!(bus_actor(&ctx), "tea:test");

        // Send as tea:test through the registered BusTool.
        let send = tool_by_name("agent_send");
        let res = send
            .execute(&ToolCall { id: "s1".into(), name: "agent_send".into(), arguments: json!({"to": "*", "text": "hello from tool", "kind": "note"}) }, &ctx)
            .await;
        assert_eq!(res.status, ToolStatus::Ok, "{}", res.preview);
        let sent: Value = serde_json::from_str(&res.preview).expect("send returns JSON");
        assert_eq!(sent["id"], "M-1");
        assert_eq!(sent["from"], "tea:test");
        assert_eq!(sent["to"], "*");
        assert_eq!(sent["kind"], "note");

        // The bus under the explicit team_home carries the message and the peer.
        let bus = bus_at(Some(&home), &ws).expect("bus created under team_home");
        let state = bus.snapshot().unwrap();
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].from, "tea:test");

        // Another agent reads its inbox via the tool and acks.
        let mut other = ToolCtx::new(&ws, ws.join("artifacts"));
        other.team_member = Some("claude:abc".to_string());
        other.team_home = Some(home.clone());
        let inbox = tool_by_name("agent_inbox");
        let res = inbox.execute(&ToolCall { id: "i1".into(), name: "agent_inbox".into(), arguments: json!({}) }, &other).await;
        assert_eq!(res.status, ToolStatus::Ok, "{}", res.preview);
        let payload: Value = serde_json::from_str(&res.preview).expect("inbox returns JSON");
        assert_eq!(payload["peer"], "claude:abc");
        assert_eq!(payload["messages"].as_array().unwrap().len(), 1);
        assert_eq!(payload["messages"][0]["text"], "hello from tool");

        let res = inbox.execute(&ToolCall { id: "i2".into(), name: "agent_inbox".into(), arguments: json!({"ack": true}) }, &other).await;
        assert_eq!(res.status, ToolStatus::Ok, "{}", res.preview);
        let res = inbox.execute(&ToolCall { id: "i3".into(), name: "agent_inbox".into(), arguments: json!({}) }, &other).await;
        let after: Value = serde_json::from_str(&res.preview).unwrap();
        assert!(after["messages"].as_array().unwrap().is_empty());

        // agent_list sees the sender's bus state and the configured actor.
        let res = tool_by_name("agent_list").execute(&ToolCall { id: "l1".into(), name: "agent_list".into(), arguments: json!({}) }, &ctx).await;
        assert_eq!(res.status, ToolStatus::Ok, "{}", res.preview);
        let list: Value = serde_json::from_str(&res.preview).unwrap();
        assert!(list.is_array());

        // Domain errors come back as tool errors prefixed with the tool name.
        let res = tool_by_name("agent_status")
            .execute(&ToolCall { id: "g1".into(), name: "agent_status".into(), arguments: json!({"peer": "ghost:none"}) }, &ctx)
            .await;
        assert_eq!(res.status, ToolStatus::Error);
        assert!(res.preview.starts_with("agent_status: "), "{}", res.preview);
        assert!(res.preview.contains("ghost:none"), "{}", res.preview);

        // A missing required argument is an error too.
        let res = send.execute(&ToolCall { id: "s2".into(), name: "agent_send".into(), arguments: json!({"to": "x"}) }, &ctx).await;
        assert_eq!(res.status, ToolStatus::Error);
        assert!(res.preview.contains("text"), "{}", res.preview);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn actor_defaults_to_tea_local() {
        let root = temp_dir("defaults");
        let ctx = ToolCtx::new(&root, root.join("artifacts"));
        assert_eq!(bus_actor(&ctx), DEFAULT_BUS_ACTOR);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_tools_module_is_callable_directly() {
        // Function-level check of the shared tea_bus::tools implementation that
        // the adapter wraps (no process-wide env overrides needed).
        let dir = temp_dir("direct");
        let bus = tea_bus::Bus::open(dir.join("bus")).unwrap();
        tea_bus::tools::call_tool(&bus, "tea:direct", "agent_send", &json!({"to": "*", "text": "direct"})).unwrap();
        let bus = tea_bus::Bus::open(dir.join("bus")).unwrap();
        let inbox = tea_bus::tools::call_tool(&bus, "claude:direct", "agent_inbox", &json!({})).unwrap();
        assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
        assert_eq!(inbox["messages"][0]["text"], "direct");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
