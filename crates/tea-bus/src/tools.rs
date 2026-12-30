//! Model-facing shared interop bus tools over [`Bus`].
//!
//! One shared implementation serves Tea's `ToolRegistry` (through
//! `tea-tools::bus_tools`), the MCP bridge (`tea-mcp-bridge`) and the `te bus`
//! CLI: [`tool_defs`] returns MCP-style JSON definitions (`name` /
//! `description` / `inputSchema`) and [`call_tool`] executes a named tool
//! against a [`Bus`] on behalf of an `actor` (peer id such as `tea:ses_123`,
//! `claude:abc` or `user`).
//!
//! These tools let every agent on the bus (Tea harness sessions, Claude Code,
//! Codex, ACP) discover each other and read each other's status, tasks,
//! progress, current operation and chat transcript, send messages and hand off
//! work with recent transcript context. Every failure is returned as a plain
//! `String` suitable for a tool result.

use crate::types::{BusError, BusMessage, Handoff, PeerState, BROADCAST, DEFAULT_LEASE_MS, MAX_PEER_ID_CHARS};
use crate::Bus;
use serde_json::{json, Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

/// Names of all model-facing interop bus tools, in definition order.
pub const TOOL_NAMES: [&str; 7] = ["agent_list", "agent_status", "agent_transcript", "agent_tasks", "agent_send", "agent_inbox", "agent_handoff"];

/// Maximum number of peers returned by `agent_list`.
pub const MAX_LIST_PEERS: usize = 100;
/// Default number of transcript entries returned by `agent_transcript`.
pub const DEFAULT_TRANSCRIPT_LIMIT: usize = 100;
/// Maximum number of transcript entries returned by `agent_transcript`.
pub const MAX_TRANSCRIPT_LIMIT: usize = 500;
/// Number of most recent transcript entries carried by `agent_handoff`.
pub const HANDOFF_RECENT_ENTRIES: usize = 20;

/// Whether `name` is one of the interop bus tools.
pub fn is_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

/// Whether `name` is one of the read-only interop bus tools (no bus
/// mutation other than `agent_inbox` with `ack: true` advancing the caller's
/// read cursor).
pub fn is_read_only_tool(name: &str) -> bool {
    matches!(name, "agent_list" | "agent_status" | "agent_transcript" | "agent_tasks" | "agent_inbox")
}

/// MCP-style definitions for every interop bus tool:
/// `{ "name": "agent_...", "description": "...", "inputSchema": { ... } }`.
pub fn tool_defs() -> Vec<Value> {
    vec![
        json!({
            "name": "agent_list",
            "description": "List every agent peer on the shared interop bus (Tea harness sessions, Claude Code, Codex, ACP agents): peer id, provider, display name, status, live/stale lease flags, current task, current operation and progress. Use agent_status for full details.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "required": []
            }
        }),
        json!({
            "name": "agent_status",
            "description": "Read one peer's full state from the interop bus: status, current_task, current operation (tool, summary, resource, since_ms), progress, task list, token usage, timestamps and live/stale lease flags.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "peer": {"type": "string", "description": "Peer id as returned by agent_list (e.g. tea:ses_123, claude:abc)."}
                },
                "required": ["peer"]
            }
        }),
        json!({
            "name": "agent_transcript",
            "description": "Read another agent's chat transcript (user, assistant, reasoning, tool_call, tool_result, notice entries). Pass peer \"*\" to merge every peer's transcript in global sequence order. Use since_seq to poll for new entries.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "peer": {"type": "string", "description": "Peer id to read, or \"*\" for all peers merged in sequence order."},
                    "since_seq": {"type": "integer", "minimum": 0, "description": "Only return entries with seq greater than this value (default 0)."},
                    "limit": {"type": "integer", "minimum": 0, "maximum": 500, "description": "Maximum entries to return (default 100, max 500)."}
                },
                "required": ["peer"]
            }
        }),
        json!({
            "name": "agent_tasks",
            "description": "List agent tasks and progress from the interop bus. Without `peer`, returns every peer that has tasks; with `peer`, returns that peer even when its task list is empty.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "peer": {"type": "string", "description": "Optional peer id to inspect."}
                },
                "required": []
            }
        }),
        json!({
            "name": "agent_send",
            "description": "Send a direct message to another agent peer (or \"*\" to broadcast to every peer) on the interop bus. The message appears in the target's agent_inbox.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": {"type": "string", "description": "Recipient peer id, or \"*\" to broadcast."},
                    "text": {"type": "string", "description": "Message body (non-empty)."},
                    "kind": {"type": "string", "description": "Free-form message kind (default note, e.g. question, answer, status, nudge)."}
                },
                "required": ["to", "text"]
            }
        }),
        json!({
            "name": "agent_inbox",
            "description": "Read unread interop bus messages addressed to you (default peer) or to another peer. With ack=true, advances the read cursor to the last returned message so they are not returned again.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "peer": {"type": "string", "description": "Peer whose inbox to read (default: the calling actor)."},
                    "ack": {"type": "boolean", "description": "Mark the returned messages as read (default false)."}
                },
                "required": []
            }
        }),
        json!({
            "name": "agent_handoff",
            "description": "Hand off a task to another agent peer (must be a specific peer, not \"*\") with a summary, optional budget/files/policy and your last 20 transcript entries as context. Also delivers a handoff message to the target's inbox.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": {"type": "string", "description": "Target peer id (specific peer, not \"*\")."},
                    "task": {"type": "string", "description": "Short task label being handed over."},
                    "summary": {"type": "string", "description": "Summary of the work so far and what remains."},
                    "budget_tokens": {"type": "integer", "minimum": 0, "description": "Optional token budget granted to the receiving agent."},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "Optional related workspace file paths."},
                    "policy": {"type": "string", "description": "Optional permission/policy hint (e.g. read-only, workspace-write)."}
                },
                "required": ["to", "task", "summary"]
            }
        }),
    ]
}

/// Execute an interop bus tool by name on `bus` as `actor`.
///
/// `actor` is the peer id of the calling agent (e.g. `tea:ses_123`,
/// `claude:abc`, `user`). All errors (unknown tool, missing/invalid argument,
/// bus failure) are returned as `Err(String)`.
pub fn call_tool(bus: &Bus, actor: &str, name: &str, args: &Value) -> Result<Value, String> {
    let actor = actor.trim();
    if actor.is_empty() {
        return Err("agent: actor (peer id) must not be empty".into());
    }
    let null_obj = Value::Object(Map::new());
    let args = match args {
        Value::Null => &null_obj,
        Value::Object(_) => args,
        _ => return Err("agent: arguments must be a JSON object".into()),
    };
    match name {
        "agent_list" => cmd_list(bus),
        "agent_status" => cmd_status(bus, args),
        "agent_transcript" => cmd_transcript(bus, args),
        "agent_tasks" => cmd_tasks(bus, args),
        "agent_send" => cmd_send(bus, actor, args),
        "agent_inbox" => cmd_inbox(bus, actor, args),
        "agent_handoff" => cmd_handoff(bus, actor, args),
        other => Err(format!("unknown agent tool `{other}`")),
    }
}

// --- argument helpers ------------------------------------------------------

fn require_str(args: &Value, key: &str) -> Result<String, String> {
    match args.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Null) | None => Err(format!("missing required argument `{key}`")),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

fn optional_str(args: &Value, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

fn optional_u64(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| format!("`{key}` must be a non-negative integer")),
        Some(_) => Err(format!("`{key}` must be a non-negative integer")),
    }
}

fn optional_bool(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("`{key}` must be a boolean")),
    }
}

fn optional_str_list(args: &Value, key: &str) -> Result<Option<Vec<String>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                match item {
                    Value::String(s) => out.push(s.clone()),
                    _ => return Err(format!("`{key}[{i}]` must be a string")),
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(format!("`{key}` must be an array of strings")),
    }
}

fn bus_err(e: BusError) -> String {
    e.to_string()
}

fn validate_peer_arg(peer: &str, allow_broadcast: bool) -> Result<String, String> {
    let peer = peer.trim();
    if peer.is_empty() {
        return Err("`peer` must not be empty".into());
    }
    if peer == BROADCAST {
        return if allow_broadcast { Ok(peer.to_string()) } else { Err("`peer` must be a specific peer, not `*`".into()) };
    }
    if peer.chars().count() > MAX_PEER_ID_CHARS {
        return Err(format!("`peer` exceeds {MAX_PEER_ID_CHARS} characters"));
    }
    if peer.chars().any(|c| c.is_control()) {
        return Err("`peer` must not contain control characters".into());
    }
    Ok(peer.to_string())
}

// --- tool implementations --------------------------------------------------

/// Current Unix epoch milliseconds (the bus clock used for liveness checks).
fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// `(live, stale)` for a peer at `now_ms` under [`DEFAULT_LEASE_MS`]: a peer
/// is stale when it is still marked online but its lease has lapsed.
fn peer_liveness(peer: &PeerState, now_ms: u64) -> (bool, bool) {
    let live = peer.is_live(now_ms, DEFAULT_LEASE_MS);
    (live, peer.online && !live)
}

fn cmd_list(bus: &Bus) -> Result<Value, String> {
    let state = bus.snapshot().map_err(bus_err)?;
    let now = now_ms();
    let peers: Vec<Value> = state
        .peers
        .into_values()
        .take(MAX_LIST_PEERS)
        .map(|p| {
            let (live, stale) = peer_liveness(&p, now);
            json!({
                "peer": p.peer,
                "provider": p.provider,
                "name": p.name,
                "status": p.status,
                "live": live,
                "stale": stale,
                "current_task": p.current_task,
                "operation": p.operation,
                "progress": p.progress,
                "updated_ms": p.updated_ms,
            })
        })
        .collect();
    Ok(Value::Array(peers))
}

fn cmd_status(bus: &Bus, args: &Value) -> Result<Value, String> {
    let peer = validate_peer_arg(&require_str(args, "peer")?, false)?;
    let state = bus.snapshot().map_err(bus_err)?;
    let found = state.peers.into_values().find(|p| p.peer == peer).ok_or_else(|| format!("peer `{peer}` not found on the bus"))?;
    let (live, stale) = peer_liveness(&found, now_ms());
    let mut value = serde_json::to_value(&found).map_err(|e| format!("serialize peer state: {e}"))?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert("live".to_string(), Value::Bool(live));
        obj.insert("stale".to_string(), Value::Bool(stale));
    }
    Ok(value)
}

fn cmd_transcript(bus: &Bus, args: &Value) -> Result<Value, String> {
    let peer = validate_peer_arg(&require_str(args, "peer")?, true)?;
    let since_seq = optional_u64(args, "since_seq")?.unwrap_or(0);
    let limit = match optional_u64(args, "limit")? {
        Some(n) => n.min(MAX_TRANSCRIPT_LIMIT as u64) as usize,
        None => DEFAULT_TRANSCRIPT_LIMIT,
    };
    // Surface corrupt-log / I/O errors instead of silently returning an empty transcript.
    bus.snapshot().map_err(bus_err)?;
    let entries = bus.transcript(&peer, since_seq, limit);
    serde_json::to_value(&entries).map_err(|e| format!("serialize transcript: {e}"))
}

fn cmd_tasks(bus: &Bus, args: &Value) -> Result<Value, String> {
    let filter = optional_str(args, "peer")?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let filter = match filter {
        Some(peer) => Some(validate_peer_arg(&peer, false)?),
        None => None,
    };
    let state = bus.snapshot().map_err(bus_err)?;
    let peers: Vec<PeerState> = match filter {
        Some(peer) => {
            let found = state.peers.into_values().find(|p| p.peer == peer).ok_or_else(|| format!("peer `{peer}` not found on the bus"))?;
            vec![found]
        }
        None => state.peers.into_values().filter(|p| !p.tasks.is_empty()).collect(),
    };
    let out: Vec<Value> = peers
        .into_iter()
        .map(|p| {
            json!({
                "peer": p.peer,
                "name": p.name,
                "status": p.status,
                "current_task": p.current_task,
                "progress": p.progress,
                "tasks": p.tasks,
            })
        })
        .collect();
    Ok(Value::Array(out))
}

fn cmd_send(bus: &Bus, actor: &str, args: &Value) -> Result<Value, String> {
    let to = require_str(args, "to")?;
    let text = require_str(args, "text")?;
    let kind = optional_str(args, "kind")?.unwrap_or_default();
    let message = BusMessage { from: actor.to_string(), to, text, kind, ..Default::default() };
    let sent = bus.send(message).map_err(bus_err)?;
    Ok(json!({ "id": sent.id, "to": sent.to, "from": sent.from, "kind": sent.kind }))
}

fn cmd_inbox(bus: &Bus, actor: &str, args: &Value) -> Result<Value, String> {
    let peer = match optional_str(args, "peer")? {
        Some(p) if !p.trim().is_empty() => validate_peer_arg(&p, false)?,
        _ => actor.to_string(),
    };
    let ack = optional_bool(args, "ack")?.unwrap_or(false);
    bus.snapshot().map_err(bus_err)?;
    let messages = bus.inbox(&peer);
    if ack {
        if let Some(last) = messages.last() {
            bus.mark_read(&peer, &last.id).map_err(bus_err)?;
        }
    }
    Ok(json!({ "peer": peer, "messages": messages }))
}

fn cmd_handoff(bus: &Bus, actor: &str, args: &Value) -> Result<Value, String> {
    let to = validate_peer_arg(&require_str(args, "to")?, false)?;
    let task = require_str(args, "task")?;
    let summary = require_str(args, "summary")?;
    let budget_tokens = optional_u64(args, "budget_tokens")?;
    let files = optional_str_list(args, "files")?.unwrap_or_default();
    let policy = optional_str(args, "policy")?;
    let all = bus.transcript(actor, 0, usize::MAX);
    let start = all.len().saturating_sub(HANDOFF_RECENT_ENTRIES);
    let recent = all[start..].to_vec();
    let handoff = Handoff { from: actor.to_string(), to, task, summary, recent, files, budget_tokens, policy, ..Default::default() };
    let stored = bus.handoff(handoff).map_err(bus_err)?;
    Ok(json!({ "id": stored.id, "to": stored.to, "task": stored.task }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{BusTask, PeerStatus, Progress, TranscriptEntry, TranscriptRole};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_bus(tag: &str) -> (PathBuf, Bus) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tea-bus-tools-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bus = Bus::open(dir.join("bus")).expect("open bus");
        (dir, bus)
    }

    fn call(bus: &Bus, actor: &str, name: &str, args: Value) -> Value {
        call_tool(bus, actor, name, &args).unwrap_or_else(|e| panic!("{name} failed: {e}"))
    }

    fn peer(peer: &str, provider: &str, name: &str, status: PeerStatus) -> PeerState {
        PeerState { peer: peer.into(), provider: provider.into(), name: name.into(), status, ..Default::default() }
    }

    #[test]
    fn tool_defs_cover_all_tools_with_object_schemas() {
        let defs = tool_defs();
        assert_eq!(defs.len(), TOOL_NAMES.len());
        assert_eq!(defs.len(), 7);
        let mut seen = std::collections::BTreeSet::new();
        for (def, expected) in defs.iter().zip(TOOL_NAMES.iter()) {
            let name = def["name"].as_str().expect("name");
            assert_eq!(name, *expected);
            assert!(seen.insert(name.to_string()), "duplicate tool {name}");
            assert!(!def["description"].as_str().unwrap_or("").is_empty(), "{name} description");
            let schema = &def["inputSchema"];
            assert_eq!(schema["type"], "object", "{name} inputSchema type");
            let props = schema["properties"].as_object().unwrap_or_else(|| panic!("{name} properties"));
            let required = schema["required"].as_array().unwrap_or_else(|| panic!("{name} required"));
            for r in required {
                let r = r.as_str().expect("required entry string");
                assert!(props.contains_key(r), "{name}: required `{r}` missing from properties");
            }
        }
        for expected in TOOL_NAMES {
            assert!(is_tool(expected));
        }
        assert!(!is_tool("agent_nope"));
        for ro in ["agent_list", "agent_status", "agent_transcript", "agent_tasks", "agent_inbox"] {
            assert!(is_read_only_tool(ro), "{ro} should be read-only");
        }
        for rw in ["agent_send", "agent_handoff"] {
            assert!(!is_read_only_tool(rw), "{rw} should be a write tool");
        }
    }

    #[test]
    fn agent_list_status_transcript_and_tasks() {
        let (dir, bus) = temp_bus("read");
        let claude = PeerState {
            peer: "claude:abc".into(),
            provider: "claude".into(),
            name: "Claude Code".into(),
            status: crate::PeerStatus::Working,
            current_task: Some("fix the parser".into()),
            progress: Some(Progress { done: 1, total: 3, step: Some("run tests".into()) }),
            operation: Some(crate::Operation {
                tool: "bash".into(),
                summary: "cargo test".into(),
                resource: Some("cargo test".into()),
                since_ms: 1_700_000_000_000,
            }),
            tasks: vec![BusTask {
                id: "T-1".into(),
                title: "Fix parser".into(),
                status: "in_progress".into(),
                owner: Some("claude:abc".into()),
                updated_ms: 1_700_000_000_000,
            }],
            usage: Some(crate::UsageSummary { tokens_in: 100, tokens_out: 20, cost_cny: None }),
            ..Default::default()
        };
        let published = bus.publish_state(&claude).unwrap();
        bus.publish_state(&peer("codex:xyz", "codex", "Codex", crate::PeerStatus::Idle)).unwrap();
        bus.append_transcript(
            "claude:abc",
            &[
                TranscriptEntry { role: TranscriptRole::User, text: "fix it".into(), ..Default::default() },
                TranscriptEntry { role: TranscriptRole::Assistant, text: "on it".into(), ..Default::default() },
                TranscriptEntry { role: TranscriptRole::ToolCall, tool: Some("bash".into()), text: "cargo test".into(), ..Default::default() },
                TranscriptEntry { role: TranscriptRole::ToolResult, tool: Some("bash".into()), text: "ok".into(), ..Default::default() },
            ],
        )
        .unwrap();
        bus.append_transcript("codex:xyz", &[TranscriptEntry { role: TranscriptRole::User, text: "hello".into(), ..Default::default() }]).unwrap();

        // agent_list: capped list with the summary fields.
        let list = call(&bus, "tea:ses_1", "agent_list", json!({}));
        let arr = list.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["peer"], "claude:abc");
        assert_eq!(arr[0]["provider"], "claude");
        assert_eq!(arr[0]["name"], "Claude Code");
        assert_eq!(arr[0]["status"], "working");
        assert_eq!(arr[0]["current_task"], "fix the parser");
        assert_eq!(arr[0]["operation"]["tool"], "bash");
        assert_eq!(arr[0]["progress"]["done"], 1);
        assert_eq!(arr[0]["progress"]["total"], 3);
        assert!(arr[0]["updated_ms"].as_u64().unwrap() > 0);
        assert_eq!(arr[0]["live"], true);
        assert_eq!(arr[0]["stale"], false);
        assert_eq!(arr[1]["peer"], "codex:xyz");
        assert_eq!(arr[1]["status"], "idle");
        assert_eq!(arr[1]["live"], true);
        assert_eq!(arr[1]["stale"], false);
        // Null args behave like an empty object.
        assert_eq!(call(&bus, "tea:ses_1", "agent_list", Value::Null).as_array().unwrap().len(), 2);

        // agent_status: full state plus live/stale lease flags.
        let status = call(&bus, "tea:ses_1", "agent_status", json!({"peer": "claude:abc"}));
        let mut expected = serde_json::to_value(&published).unwrap();
        expected["live"] = json!(true);
        expected["stale"] = json!(false);
        assert_eq!(status, expected);
        assert_eq!(status["tasks"][0]["title"], "Fix parser");
        assert_eq!(status["usage"]["tokens_in"], 100);
        let err = call_tool(&bus, "tea:ses_1", "agent_status", &json!({"peer": "ghost:none"})).unwrap_err();
        assert!(err.contains("not found") && err.contains("ghost:none"), "{err}");

        // agent_transcript: one peer, since_seq, limit and merged "*".
        let entries = call(&bus, "tea:ses_1", "agent_transcript", json!({"peer": "claude:abc"}));
        let entries = entries.as_array().unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0]["role"], "user");
        assert_eq!(entries[0]["text"], "fix it");
        assert_eq!(entries[2]["role"], "tool_call");
        assert_eq!(entries[2]["tool"], "bash");
        let seqs: Vec<u64> = entries.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
        assert!(seqs.windows(2).all(|w| w[0] < w[1]), "seq order: {seqs:?}");
        let since = call(&bus, "tea:ses_1", "agent_transcript", json!({"peer": "claude:abc", "since_seq": seqs[1]}));
        let since = since.as_array().unwrap();
        assert_eq!(since.len(), 2);
        assert!(since.iter().all(|e| e["seq"].as_u64().unwrap() > seqs[1]));
        let limited = call(&bus, "tea:ses_1", "agent_transcript", json!({"peer": "claude:abc", "limit": 1}));
        assert_eq!(limited.as_array().unwrap().len(), 1);
        assert_eq!(limited[0]["seq"], seqs[0]);
        let all = call(&bus, "tea:ses_1", "agent_transcript", json!({"peer": "*"}));
        let all = all.as_array().unwrap();
        assert_eq!(all.len(), 5);
        assert_eq!(all[4]["peer"], "codex:xyz");
        assert_eq!(all[4]["text"], "hello");
        let merged_limit = call(&bus, "tea:ses_1", "agent_transcript", json!({"peer": "*", "limit": 2}));
        assert_eq!(merged_limit.as_array().unwrap().len(), 2);
        assert_eq!(merged_limit[0]["seq"], seqs[0]);
        assert_eq!(merged_limit[1]["seq"], seqs[1]);
        // limit above the cap is clamped rather than rejected.
        let over = call(&bus, "tea:ses_1", "agent_transcript", json!({"peer": "*", "limit": 9999}));
        assert_eq!(over.as_array().unwrap().len(), 5);

        // agent_tasks: default only peers that have tasks; explicit peer even when empty.
        let tasks = call(&bus, "tea:ses_1", "agent_tasks", json!({}));
        let tasks = tasks.as_array().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["peer"], "claude:abc");
        assert_eq!(tasks[0]["name"], "Claude Code");
        assert_eq!(tasks[0]["status"], "working");
        assert_eq!(tasks[0]["current_task"], "fix the parser");
        assert_eq!(tasks[0]["progress"]["step"], "run tests");
        assert_eq!(tasks[0]["tasks"][0]["id"], "T-1");
        let one = call(&bus, "tea:ses_1", "agent_tasks", json!({"peer": "codex:xyz"}));
        let one = one.as_array().unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0]["peer"], "codex:xyz");
        assert!(one[0]["tasks"].as_array().unwrap().is_empty());
        assert!(call_tool(&bus, "tea:ses_1", "agent_tasks", &json!({"peer": "ghost"})).is_err());

        // agent_tasks default with no tasks at all is an empty array.
        let (empty_dir, empty_bus) = temp_bus("read-empty");
        assert_eq!(call(&empty_bus, "tea:ses_1", "agent_tasks", Value::Null), json!([]));
        let _ = std::fs::remove_dir_all(&empty_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_list_and_status_expose_live_and_stale_leases() {
        let (dir, bus) = temp_bus("liveness");
        let now = now_ms();
        let old = now.saturating_sub(DEFAULT_LEASE_MS + 60_000);
        let stale = PeerState {
            peer: "claude:stale".into(),
            provider: "claude".into(),
            name: "Stale Claude".into(),
            status: PeerStatus::Working,
            current_task: Some("crashed mid-task".into()),
            online: true,
            updated_ms: old,
            last_seen_ms: old,
            ..Default::default()
        };
        let offline = PeerState {
            peer: "claude:offline".into(),
            provider: "claude".into(),
            name: "Offline Claude".into(),
            status: PeerStatus::Offline,
            updated_ms: old,
            last_seen_ms: old,
            ..Default::default()
        };
        // Seed the log directly so last_seen_ms is older than the lease.
        let mut log = String::new();
        log.push_str(
            &serde_json::to_string(&json!({"seq": 1, "ts": "2026-01-01T00:00:00Z", "actor": "bus", "kind": "bus/created", "data": {"version": 1}})).unwrap(),
        );
        log.push('\n');
        for (i, state) in [&stale, &offline].into_iter().enumerate() {
            let event = json!({
                "seq": i as u64 + 2,
                "ts": "2026-01-01T00:00:00Z",
                "actor": state.peer,
                "kind": "peer/state",
                "data": state,
            });
            log.push_str(&serde_json::to_string(&event).unwrap());
            log.push('\n');
        }
        std::fs::write(bus.dir().join("bus.jsonl"), log).unwrap();

        let list = call(&bus, "tea:ses_1", "agent_list", json!({}));
        let arr = list.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["peer"], "claude:offline");
        assert_eq!(arr[0]["live"], false);
        assert_eq!(arr[0]["stale"], false, "offline peers are not stale");
        assert_eq!(arr[1]["peer"], "claude:stale");
        assert_eq!(arr[1]["live"], false);
        assert_eq!(arr[1]["stale"], true, "online peer past its lease is stale");
        assert_eq!(arr[1]["status"], "working", "raw stored status is shown as-is");

        let status = call(&bus, "tea:ses_1", "agent_status", json!({"peer": "claude:stale"}));
        assert_eq!(status["live"], false);
        assert_eq!(status["stale"], true);
        assert_eq!(status["status"], "working");
        assert_eq!(status["current_task"], "crashed mid-task");
        assert_eq!(status["last_seen_ms"], json!(old));
        let offline_status = call(&bus, "tea:ses_1", "agent_status", json!({"peer": "claude:offline"}));
        assert_eq!(offline_status["live"], false);
        assert_eq!(offline_status["stale"], false);

        // Freshly published peers are live and not stale.
        let fresh = bus.publish_state(&peer("claude:fresh", "claude", "Fresh Claude", PeerStatus::Working)).unwrap();
        let list = call(&bus, "tea:ses_1", "agent_list", json!({}));
        let fresh_entry = list.as_array().unwrap().iter().find(|p| p["peer"] == "claude:fresh").expect("fresh entry");
        assert_eq!(fresh_entry["live"], true);
        assert_eq!(fresh_entry["stale"], false);
        let fresh_status = call(&bus, "tea:ses_1", "agent_status", json!({"peer": "claude:fresh"}));
        assert_eq!(fresh_status["live"], true);
        assert_eq!(fresh_status["stale"], false);
        assert_eq!(fresh_status["last_seen_ms"], json!(fresh.last_seen_ms));

        // Expiring the stale peer marks it offline, so it is neither live nor stale.
        let expired = bus.expire_stale(now, DEFAULT_LEASE_MS).unwrap();
        assert_eq!(expired, vec!["claude:stale".to_string()]);
        let after = call(&bus, "tea:ses_1", "agent_status", json!({"peer": "claude:stale"}));
        assert_eq!(after["status"], "offline");
        assert_eq!(after["online"], false);
        assert_eq!(after["live"], false);
        assert_eq!(after["stale"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_transcript_default_limit_is_100() {
        let (dir, bus) = temp_bus("limit");
        let entries: Vec<TranscriptEntry> =
            (0..150).map(|i| TranscriptEntry { role: TranscriptRole::Notice, text: format!("n{i}"), ..Default::default() }).collect();
        bus.append_transcript("tea:ses_1", &entries).unwrap();
        let default = call(&bus, "tea:ses_1", "agent_transcript", json!({"peer": "tea:ses_1"}));
        assert_eq!(default.as_array().unwrap().len(), DEFAULT_TRANSCRIPT_LIMIT);
        let max = call(&bus, "tea:ses_1", "agent_transcript", json!({"peer": "tea:ses_1", "limit": 1000}));
        assert_eq!(max.as_array().unwrap().len(), 150);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_send_inbox_ack_and_self_exclusion() {
        let (dir, bus) = temp_bus("messages");
        let claude = "claude:abc";
        let codex = "codex:xyz";

        let direct = call(&bus, claude, "agent_send", json!({"to": codex, "text": "please check src/lib.rs", "kind": "question"}));
        assert_eq!(direct, json!({"id": "M-1", "to": codex, "from": claude, "kind": "question"}));
        let bcast = call(&bus, claude, "agent_send", json!({"to": "*", "text": "broadcast"}));
        assert_eq!(bcast, json!({"id": "M-2", "to": "*", "from": claude, "kind": "note"}));
        // Self-addressed and self-broadcast messages never show up in your own inbox.
        let self_msg = call(&bus, claude, "agent_send", json!({"to": claude, "text": "note to self"}));
        assert_eq!(self_msg["id"], "M-3");
        let from_codex = call(&bus, codex, "agent_send", json!({"to": "*", "text": "codex broadcast"}));
        assert_eq!(from_codex["id"], "M-4");

        let inbox = call(&bus, claude, "agent_inbox", json!({}));
        assert_eq!(inbox["peer"], claude);
        let messages = inbox["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "only the other peer's broadcast: {messages:?}");
        assert_eq!(messages[0]["id"], "M-4");
        assert_eq!(messages[0]["from"], codex);
        assert_eq!(messages[0]["text"], "codex broadcast");

        let codex_inbox = call(&bus, codex, "agent_inbox", json!({}));
        let messages = codex_inbox["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["id"], "M-1");
        assert_eq!(messages[1]["id"], "M-2");

        // Reading another peer's inbox via `peer`.
        let peek = call(&bus, claude, "agent_inbox", json!({"peer": codex}));
        assert_eq!(peek["peer"], codex);
        assert_eq!(peek["messages"].as_array().unwrap().len(), 2);

        // ack advances the read cursor up to the last returned message.
        let acked = call(&bus, codex, "agent_inbox", json!({"ack": true}));
        assert_eq!(acked["messages"].as_array().unwrap().len(), 2);
        let after = call(&bus, codex, "agent_inbox", json!({}));
        assert!(after["messages"].as_array().unwrap().is_empty());

        // A new message is visible, and the sender still doesn't see its own.
        let newer = call(&bus, claude, "agent_send", json!({"to": codex, "text": "follow up"}));
        assert_eq!(newer["id"], "M-5");
        let next = call(&bus, codex, "agent_inbox", json!({}));
        let next = next["messages"].as_array().unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0]["id"], "M-5");

        // ack drains claude's remaining broadcast; ack with an empty inbox is a no-op.
        let acked_claude = call(&bus, claude, "agent_inbox", json!({"ack": true}));
        assert_eq!(acked_claude["messages"].as_array().unwrap().len(), 1);
        assert_eq!(acked_claude["messages"][0]["id"], "M-4");
        let empty = call(&bus, claude, "agent_inbox", json!({"ack": true}));
        assert!(empty["messages"].as_array().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_handoff_carries_recent_transcript_and_delivers_inbox_message() {
        let (dir, bus) = temp_bus("handoff");
        let actor = "tea:ses_1";
        let entries: Vec<TranscriptEntry> =
            (0..25).map(|i| TranscriptEntry { role: TranscriptRole::Assistant, text: format!("entry {i}"), ..Default::default() }).collect();
        bus.append_transcript(actor, &entries).unwrap();

        let res = call(
            &bus,
            actor,
            "agent_handoff",
            json!({
                "to": "claude:abc",
                "task": "finish the parser",
                "summary": "half done; tests fail on unicode input",
                "budget_tokens": 4096,
                "files": ["src/parser.rs", "tests/parser.rs"],
                "policy": "read-only"
            }),
        );
        assert_eq!(res, json!({"id": "H-1", "to": "claude:abc", "task": "finish the parser"}));

        let handoffs = bus.handoffs_to("claude:abc");
        assert_eq!(handoffs.len(), 1);
        let h = &handoffs[0];
        assert_eq!(h.id, "H-1");
        assert_eq!(h.from, actor);
        assert_eq!(h.to, "claude:abc");
        assert_eq!(h.task, "finish the parser");
        assert_eq!(h.summary, "half done; tests fail on unicode input");
        assert_eq!(h.budget_tokens, Some(4096));
        assert_eq!(h.files, vec!["src/parser.rs".to_string(), "tests/parser.rs".to_string()]);
        assert_eq!(h.policy.as_deref(), Some("read-only"));
        assert_eq!(h.recent.len(), HANDOFF_RECENT_ENTRIES);
        assert_eq!(h.recent.first().unwrap().text, "entry 5", "last 20 entries only");
        assert_eq!(h.recent.last().unwrap().text, "entry 24");
        assert_eq!(h.recent[0].peer, actor);

        // The target's inbox receives the handoff message.
        let inbox = call(&bus, "claude:abc", "agent_inbox", json!({}));
        let msgs = inbox["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["kind"], "handoff");
        assert_eq!(msgs[0]["from"], actor);
        assert!(msgs[0]["text"].as_str().unwrap().starts_with("handoff H-1: finish the parser"), "{}", msgs[0]["text"]);
        assert!(msgs[0]["text"].as_str().unwrap().contains("half done; tests fail on unicode input"));

        // Broadcast targets are rejected.
        let err = call_tool(&bus, actor, "agent_handoff", &json!({"to": "*", "task": "t", "summary": "s"})).unwrap_err();
        assert!(err.contains("specific peer"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_args_unknown_tools_and_bus_errors_are_err() {
        let (dir, bus) = temp_bus("errors");
        let actor = "tea:ses_1";
        assert!(call_tool(&bus, actor, "agent_nope", &json!({})).unwrap_err().contains("unknown agent tool"));
        assert!(call_tool(&bus, "  ", "agent_list", &json!({})).unwrap_err().contains("actor"));
        assert!(call_tool(&bus, actor, "agent_list", &json!(["x"])).unwrap_err().contains("JSON object"));
        assert!(call_tool(&bus, actor, "agent_status", &json!({})).unwrap_err().contains("peer"));
        assert!(call_tool(&bus, actor, "agent_status", &json!({"peer": 5})).unwrap_err().contains("string"));
        assert!(call_tool(&bus, actor, "agent_transcript", &json!({})).unwrap_err().contains("peer"));
        assert!(call_tool(&bus, actor, "agent_transcript", &json!({"peer": "a", "since_seq": -1})).unwrap_err().contains("since_seq"));
        assert!(call_tool(&bus, actor, "agent_transcript", &json!({"peer": "a", "limit": "many"})).unwrap_err().contains("limit"));
        assert!(call_tool(&bus, actor, "agent_send", &json!({})).unwrap_err().contains("to"));
        assert!(call_tool(&bus, actor, "agent_send", &json!({"to": "x"})).unwrap_err().contains("text"));
        assert!(call_tool(&bus, actor, "agent_send", &json!({"to": "x", "text": "   "})).is_err());
        assert!(call_tool(&bus, actor, "agent_send", &json!({"to": "x", "text": "hi", "kind": 1})).unwrap_err().contains("kind"));
        assert!(call_tool(&bus, actor, "agent_inbox", &json!({"ack": "yes"})).unwrap_err().contains("ack"));
        assert!(call_tool(&bus, actor, "agent_inbox", &json!({"peer": 1})).unwrap_err().contains("peer"));
        assert!(call_tool(&bus, actor, "agent_handoff", &json!({})).unwrap_err().contains("to"));
        assert!(call_tool(&bus, actor, "agent_handoff", &json!({"to": "x"})).unwrap_err().contains("task"));
        assert!(call_tool(&bus, actor, "agent_handoff", &json!({"to": "x", "task": "t"})).unwrap_err().contains("summary"));
        assert!(call_tool(&bus, actor, "agent_handoff", &json!({"to": "x", "task": "t", "summary": "s", "budget_tokens": -5}))
            .unwrap_err()
            .contains("budget_tokens"));
        assert!(call_tool(&bus, actor, "agent_handoff", &json!({"to": "x", "task": "t", "summary": "s", "files": ["ok", 7]}))
            .unwrap_err()
            .contains("files[1]"));

        // A corrupt bus log surfaces as a bus error rather than being swallowed.
        std::fs::write(bus.dir().join("bus.jsonl"), "{not json}\n").unwrap();
        let err = call_tool(&bus, actor, "agent_list", &json!({})).unwrap_err();
        assert!(err.contains("bus JSON error"), "{err}");
        let err = call_tool(&bus, actor, "agent_send", &json!({"to": "x", "text": "hi"})).unwrap_err();
        assert!(err.contains("bus JSON error"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn peer_arguments_reject_broadcast_and_bad_ids() {
        let (dir, bus) = temp_bus("peers");
        assert!(call_tool(&bus, "tea:ses_1", "agent_status", &json!({"peer": "*"})).unwrap_err().contains("specific peer"));
        assert!(call_tool(&bus, "tea:ses_1", "agent_status", &json!({"peer": "a\nb"})).unwrap_err().contains("control"));
        assert!(call_tool(&bus, "tea:ses_1", "agent_transcript", &json!({"peer": "a\nb"})).unwrap_err().contains("control"));
        assert!(call_tool(&bus, "tea:ses_1", "agent_tasks", &json!({"peer": "*"})).unwrap_err().contains("specific peer"));
        assert!(call_tool(&bus, "tea:ses_1", "agent_inbox", &json!({"peer": "*"})).unwrap_err().contains("specific peer"));
        // Broadcast is accepted for transcript.
        assert_eq!(call(&bus, "tea:ses_1", "agent_transcript", json!({"peer": "*"})), json!([]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
