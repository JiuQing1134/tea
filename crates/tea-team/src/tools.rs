//! Model-facing Team tools over [`Board`].
//!
//! One shared implementation serves both Tea's `ToolRegistry` (through
//! `tea-tools::team_tools`) and the MCP bridge: [`tool_defs`] returns
//! MCP-style JSON definitions (`name` / `description` / `inputSchema`) and
//! [`call_tool`] executes a named tool against a [`Board`] on behalf of an
//! `actor` (member id such as `tea:ses_123`, `claude:abc` or [`USER_MEMBER`]).
//!
//! The actor layer is intentionally forgiving: write tools auto-join a
//! non-user actor on first use (as an attached member), member updates retry
//! after a `NotFound` join, and every error is a plain `String` suitable for a
//! tool result.

use crate::{Board, BoardMessage, Member, MemberJoin, MemberPatch, MemberStatus, NewTask, Task, TaskPatch, TaskStatus, TeamError, USER_MEMBER};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;

/// Maximum length (Unicode scalar values) of a `team_publish_context` summary.
pub const MAX_CONTEXT_SUMMARY_CHARS: usize = 2000;
/// Maximum number of recent comments returned by `team_member_read`.
pub const MEMBER_READ_COMMENT_LIMIT: usize = 20;

/// Names of all model-facing team tools, in definition order.
pub const TOOL_NAMES: [&str; 13] = [
    "team_join",
    "team_status",
    "team_set_status",
    "team_publish_context",
    "team_task_list",
    "team_task_get",
    "team_task_create",
    "team_task_update",
    "team_task_comment",
    "team_message_send",
    "team_inbox",
    "team_read",
    "team_member_read",
];

/// Whether `name` is one of the read-only team tools (no board mutation and
/// no membership requirement).
pub fn is_read_only_tool(name: &str) -> bool {
    matches!(name, "team_status" | "team_task_list" | "team_task_get" | "team_inbox" | "team_member_read")
}

/// Whether `name` is a known team tool.
pub fn is_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

/// MCP-style definitions for every team tool:
/// `{ "name": "team_...", "description": "...", "inputSchema": { ... } }`.
pub fn tool_defs() -> Vec<Value> {
    vec![
        json!({
            "name": "team_join",
            "description": "Register or update yourself on the shared team board. Most agents are auto-registered on first use; call this to set a friendly display name and vendor so teammates can recognize you.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Friendly display name shown to teammates."},
                    "vendor": {"type": "string", "description": "Agent vendor/kind (e.g. tea, claude, codex)."}
                },
                "required": []
            }
        }),
        json!({
            "name": "team_status",
            "description": "Show your identity and a team overview: members (member_id, vendor, name, status, current_task, last_activity_at), task counts by status, and the number of unread messages addressed to you.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "required": []
            }
        }),
        json!({
            "name": "team_set_status",
            "description": "Update your own board status, current task, and/or scratch note. Pass null to clear current_task or note.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": {"type": "string", "enum": ["idle", "working", "waiting_approval", "blocked", "offline"], "description": "Your current activity status."},
                    "note": {"type": ["string", "null"], "description": "Free-form note for teammates; null clears it."},
                    "current_task": {"type": ["string", "null"], "description": "Task id or short description you are working on; null clears it."}
                },
                "required": []
            }
        }),
        json!({
            "name": "team_publish_context",
            "description": "Publish a short summary (at most 2000 characters) of what you are working on so teammates can read it with team_member_read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "summary": {"type": "string", "description": "Compact summary of your current working context (<= 2000 characters)."},
                    "current_task": {"type": ["string", "null"], "description": "Optional task id or short description you are working on; null clears it."}
                },
                "required": ["summary"]
            }
        }),
        json!({
            "name": "team_task_list",
            "description": "List team tasks, optionally filtered by status, owner, ownership by you (`mine`), or tag. Sorted by priority (high > normal > low), then task id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": {"type": "string", "enum": ["todo", "in_progress", "blocked", "review", "done", "cancelled"]},
                    "owner": {"type": "string", "description": "Only tasks owned by this member id."},
                    "mine": {"type": "boolean", "description": "Only tasks owned by you."},
                    "tag": {"type": "string", "description": "Only tasks carrying this tag."}
                },
                "required": []
            }
        }),
        json!({
            "name": "team_task_get",
            "description": "Read one team task, including its current rev and all comments.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Task id, e.g. T-1."}
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "team_task_create",
            "description": "Create a team task (status todo, owner unset). `deps` must reference existing task ids. Returns the new task with its id and rev.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": "Short task title (required, <= 200 characters)."},
                    "description": {"type": "string", "description": "Longer task description (required, may be empty)."},
                    "deps": {"type": "array", "items": {"type": "string"}, "description": "Dependency task ids (must already exist on the board)."},
                    "priority": {"type": "string", "enum": ["normal", "high", "low"], "description": "Task priority (default normal)."},
                    "tags": {"type": "array", "items": {"type": "string"}, "description": "Free-form tags."},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "Related workspace file paths."}
                },
                "required": ["title", "description"]
            }
        }),
        json!({
            "name": "team_task_update",
            "description": "Update a team task using optimistic concurrency: pass the task's current `rev`. `claim` sets owner to you (only for unowned or already-yours tasks), `release` clears the owner (current owner or `user` only), `note` is appended as a comment, and `result` sets the completion summary. Marking `done` requires an owner and every dependency to be done. Done/cancelled tasks are locked: only `user` can reopen them (to todo or in_progress). On a rev mismatch, call team_task_get first and retry with the current rev.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Task id, e.g. T-1."},
                    "rev": {"type": "integer", "minimum": 1, "description": "Expected current revision of the task."},
                    "status": {"type": "string", "enum": ["todo", "in_progress", "blocked", "review", "done", "cancelled"]},
                    "claim": {"type": "boolean", "description": "Set owner to you; fails if another member already owns the task."},
                    "release": {"type": "boolean", "description": "Clear the owner; only the current owner or `user` may release."},
                    "owner": {"type": ["string", "null"], "description": "Explicit owner member id; null clears the owner. Only `user` may assign ownership to another member."},
                    "note": {"type": "string", "description": "Progress note appended as a comment atomically with the update."},
                    "result": {"type": ["string", "null"], "description": "Completion summary; null clears it."}
                },
                "required": ["id", "rev"]
            }
        }),
        json!({
            "name": "team_task_comment",
            "description": "Append a progress comment to a team task without changing its revision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Task id, e.g. T-1."},
                    "text": {"type": "string", "description": "Comment body."}
                },
                "required": ["id", "text"]
            }
        }),
        json!({
            "name": "team_message_send",
            "description": "Send a direct message (to = member id) or broadcast (omit `to` or pass \"*\") to the team.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": {"type": "string", "description": "Recipient member id; omit or pass \"*\" to broadcast."},
                    "text": {"type": "string", "description": "Message body."},
                    "kind": {"type": "string", "enum": ["note", "question", "answer", "status", "nudge"], "description": "Message kind (default note)."},
                    "refs": {"type": "array", "items": {"type": "string"}, "description": "Referenced task/message ids or free-form references."}
                },
                "required": ["text"]
            }
        }),
        json!({
            "name": "team_inbox",
            "description": "Read unread messages addressed to you (direct or broadcast), ordered by sequence number. Pass the returned last_seq to team_read after processing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "since": {"type": "integer", "minimum": 0, "description": "Optional sequence watermark; defaults to your read cursor."}
                },
                "required": []
            }
        }),
        json!({
            "name": "team_read",
            "description": "Advance your read cursor to last_seq (the last_seq returned by team_inbox) after processing your inbox.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "last_seq": {"type": "integer", "minimum": 0, "description": "Sequence number up to which messages have been processed."}
                },
                "required": ["last_seq"]
            }
        }),
        json!({
            "name": "team_member_read",
            "description": "Read a teammate: their board record (status, current_task, note, context_summary, branch, worktree, last_activity_at), the tasks they own, and their recent task comments.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "member_id": {"type": "string", "description": "Member id of the teammate to read."}
                },
                "required": ["member_id"]
            }
        }),
    ]
}

/// Vendor derived from a member id prefix (`tea:ses_1` -> `tea`); the id
/// itself is used when there is no `prefix:` form.
pub fn vendor_from_prefix(member_id: &str) -> String {
    let id = member_id.trim();
    match id.split_once(':') {
        Some((prefix, rest)) if !prefix.is_empty() && !rest.is_empty() => prefix.to_string(),
        _ if !id.is_empty() => id.to_string(),
        _ => "unknown".to_string(),
    }
}

/// Execute a team tool by name on `board` as `actor`.
///
/// `actor` is the member id string (e.g. `tea:ses_123`, `claude:abc`, `user`).
/// Write tools auto-join a non-`user` actor that is not yet a member.
pub fn call_tool(board: &Board, actor: &str, name: &str, args: &Value) -> Result<Value, String> {
    let actor = actor.trim();
    if actor.is_empty() {
        return Err("team: actor (member id) must not be empty".into());
    }
    let null_obj = Value::Object(Map::new());
    let args = match args {
        Value::Null => &null_obj,
        Value::Object(_) => args,
        _ => return Err("team: arguments must be a JSON object".into()),
    };
    match name {
        "team_join" => cmd_join(board, actor, args),
        "team_status" => cmd_status(board, actor, args),
        "team_set_status" => {
            ensure_member(board, actor)?;
            cmd_set_status(board, actor, args)
        }
        "team_publish_context" => {
            ensure_member(board, actor)?;
            cmd_publish_context(board, actor, args)
        }
        "team_task_list" => cmd_task_list(board, actor, args),
        "team_task_get" => cmd_task_get(board, args),
        "team_task_create" => {
            ensure_member(board, actor)?;
            cmd_task_create(board, actor, args)
        }
        "team_task_update" => {
            ensure_member(board, actor)?;
            cmd_task_update(board, actor, args)
        }
        "team_task_comment" => {
            ensure_member(board, actor)?;
            cmd_task_comment(board, actor, args)
        }
        "team_message_send" => {
            ensure_member(board, actor)?;
            cmd_message_send(board, actor, args)
        }
        "team_inbox" => cmd_inbox(board, actor, args),
        "team_read" => {
            ensure_member(board, actor)?;
            cmd_read(board, actor, args)
        }
        "team_member_read" => cmd_member_read(board, args),
        other => Err(format!("unknown team tool `{other}`")),
    }
}

// --- membership helpers ----------------------------------------------------

fn team_err(e: TeamError) -> String {
    e.to_string()
}

fn join_self(board: &Board, actor: &str) -> Result<Member, TeamError> {
    board.join_member(&MemberJoin {
        member_id: actor.to_string(),
        vendor: vendor_from_prefix(actor),
        name: actor.to_string(),
        attached: true,
        session_key: None,
        session_id: None,
        cwd: None,
        branch: None,
        worktree: None,
    })
}

/// Auto-join a non-`user` actor that is missing or only observed
/// (`attached = false`) on the board.
fn ensure_member(board: &Board, actor: &str) -> Result<(), String> {
    if actor == USER_MEMBER {
        return Ok(());
    }
    let attached = board.snapshot().map_err(team_err)?.members.get(actor).map(|m| m.attached).unwrap_or(false);
    if attached {
        return Ok(());
    }
    join_self(board, actor).map_err(team_err)?;
    Ok(())
}

fn update_member_or_join(board: &Board, actor: &str, patch: &MemberPatch) -> Result<Member, String> {
    match board.update_member(actor, patch) {
        Ok(member) => Ok(member),
        Err(TeamError::NotFound(_)) if actor != USER_MEMBER => {
            join_self(board, actor).map_err(team_err)?;
            board.update_member(actor, patch).map_err(team_err)
        }
        Err(e) => Err(team_err(e)),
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

fn require_nonempty_str(args: &Value, key: &str) -> Result<String, String> {
    let s = require_str(args, key)?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(format!("`{key}` must not be empty"));
    }
    Ok(trimmed.to_string())
}

fn optional_str(args: &Value, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

/// Optional string where an explicit `null` or blank/empty string clears
/// (`Some(None)`), a non-empty string sets (`Some(Some(v))`), and a missing
/// key keeps (`None`).
fn optional_double_text(args: &Value, key: &str) -> Result<Option<Option<String>>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Ok(Some(None))
            } else {
                Ok(Some(Some(s.clone())))
            }
        }
        Some(_) => Err(format!("`{key}` must be a string or null")),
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

fn require_u64(args: &Value, key: &str) -> Result<u64, String> {
    match args.get(key) {
        Some(Value::Number(n)) => n.as_u64().ok_or_else(|| format!("`{key}` must be a non-negative integer")),
        Some(Value::Null) | None => Err(format!("missing required argument `{key}`")),
        Some(_) => Err(format!("`{key}` must be a non-negative integer")),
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

fn parse_member_status(raw: &str) -> Result<MemberStatus, String> {
    MemberStatus::from_str(raw.trim()).ok_or_else(|| format!("invalid member status `{raw}`; expected one of idle|working|waiting_approval|blocked|offline"))
}

fn parse_task_status(raw: &str) -> Result<TaskStatus, String> {
    TaskStatus::from_str(raw.trim()).ok_or_else(|| format!("invalid task status `{raw}`; expected one of todo|in_progress|blocked|review|done|cancelled"))
}

// --- task ordering ---------------------------------------------------------

fn priority_rank(priority: &str) -> u8 {
    match priority {
        "high" => 0,
        "normal" => 1,
        "low" => 2,
        _ => 1,
    }
}

fn compare_task_ids(a: &str, b: &str) -> Ordering {
    let num = |id: &str| id.strip_prefix("T-").and_then(|s| s.parse::<u64>().ok());
    match (num(a), num(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        _ => a.cmp(b),
    }
}

fn sort_tasks(tasks: &mut [Task]) {
    tasks.sort_by(|a, b| priority_rank(&a.priority).cmp(&priority_rank(&b.priority)).then_with(|| compare_task_ids(&a.id, &b.id)));
}

// --- tool implementations --------------------------------------------------

fn cmd_join(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let existing = board.snapshot().map_err(team_err)?.members.get(actor).cloned();
    let name = match optional_str(args, "name")? {
        Some(n) if !n.trim().is_empty() => n,
        _ => existing.as_ref().map(|m| m.name.clone()).unwrap_or_else(|| actor.to_string()),
    };
    let vendor = match optional_str(args, "vendor")? {
        Some(v) if !v.trim().is_empty() => v,
        _ => existing.as_ref().map(|m| m.vendor.clone()).unwrap_or_else(|| vendor_from_prefix(actor)),
    };
    let join = MemberJoin {
        member_id: actor.to_string(),
        vendor,
        name,
        attached: true,
        session_key: existing.as_ref().and_then(|m| m.session_key.clone()),
        session_id: existing.as_ref().and_then(|m| m.session_id.clone()),
        cwd: None,
        branch: existing.as_ref().and_then(|m| m.branch.clone()),
        worktree: existing.as_ref().and_then(|m| m.worktree.clone()),
    };
    let member = board.join_member(&join).map_err(team_err)?;
    Ok(json!({ "member": member }))
}

fn cmd_status(board: &Board, actor: &str, _args: &Value) -> Result<Value, String> {
    let state = board.snapshot().map_err(team_err)?;
    let members: Vec<Value> = state
        .members
        .values()
        .map(|m| {
            json!({
                "member_id": m.member_id,
                "vendor": m.vendor,
                "name": m.name,
                "status": m.status.as_str(),
                "current_task": m.current_task,
                "last_activity_at": m.last_activity_at,
            })
        })
        .collect();
    let mut tasks = Map::new();
    tasks.insert("total".to_string(), json!(state.tasks.len()));
    for status in [TaskStatus::Todo, TaskStatus::InProgress, TaskStatus::Blocked, TaskStatus::Review, TaskStatus::Done, TaskStatus::Cancelled] {
        let count = state.tasks.values().filter(|t| t.status == status).count();
        tasks.insert(status.as_str().to_string(), json!(count));
    }
    let unread = board.inbox(actor, None).map_err(team_err)?.len();
    Ok(json!({
        "you": actor,
        "members": members,
        "tasks": Value::Object(tasks),
        "unread": unread,
    }))
}

fn cmd_set_status(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let mut patch = MemberPatch::default();
    if let Some(raw) = optional_str(args, "status")? {
        patch.status = Some(parse_member_status(&raw)?);
    }
    patch.note = optional_double_text(args, "note")?;
    patch.current_task = optional_double_text(args, "current_task")?;
    let member = update_member_or_join(board, actor, &patch)?;
    Ok(json!({ "member": member }))
}

fn cmd_publish_context(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let summary = require_str(args, "summary")?;
    if summary.trim().is_empty() {
        return Err("`summary` must not be empty".into());
    }
    let chars = summary.chars().count();
    if chars > MAX_CONTEXT_SUMMARY_CHARS {
        return Err(format!("`summary` is too long ({chars} characters; maximum {MAX_CONTEXT_SUMMARY_CHARS})"));
    }
    let mut patch = MemberPatch { context_summary: Some(Some(summary)), ..Default::default() };
    if let Some(current_task) = optional_double_text(args, "current_task")? {
        patch.current_task = Some(current_task);
    }
    let member = update_member_or_join(board, actor, &patch)?;
    Ok(json!({ "member": member }))
}

fn cmd_task_list(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let status = match optional_str(args, "status")? {
        Some(raw) if !raw.trim().is_empty() => Some(parse_task_status(&raw)?),
        _ => None,
    };
    let owner = optional_str(args, "owner")?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mine = optional_bool(args, "mine")?.unwrap_or(false);
    let tag = optional_str(args, "tag")?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

    let state = board.snapshot().map_err(team_err)?;
    let mut tasks: Vec<Task> = state
        .tasks
        .values()
        .filter(|t| {
            if let Some(s) = status {
                if t.status != s {
                    return false;
                }
            }
            if mine && t.owner.as_deref() != Some(actor) {
                return false;
            }
            if let Some(o) = &owner {
                if t.owner.as_deref() != Some(o.as_str()) {
                    return false;
                }
            }
            if let Some(tag) = &tag {
                if !t.tags.iter().any(|x| x == tag) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();
    sort_tasks(&mut tasks);
    Ok(json!({ "tasks": tasks }))
}

fn cmd_task_get(board: &Board, args: &Value) -> Result<Value, String> {
    let id = require_nonempty_str(args, "id")?;
    let state = board.snapshot().map_err(team_err)?;
    let task = state.tasks.get(&id).cloned().ok_or_else(|| format!("task `{id}` not found; call team_task_list to see available tasks"))?;
    Ok(json!({ "task": task }))
}

fn cmd_task_create(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let title = require_str(args, "title")?;
    if title.trim().is_empty() {
        return Err("`title` must not be empty".into());
    }
    let description = require_str(args, "description")?;
    let deps = optional_str_list(args, "deps")?.unwrap_or_default();
    let tags = optional_str_list(args, "tags")?.unwrap_or_default();
    let files = optional_str_list(args, "files")?.unwrap_or_default();
    let priority = optional_str(args, "priority")?.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
    let new = NewTask { title, description, deps, priority, tags, files };
    let task = board.task_create(actor, &new).map_err(team_err)?;
    Ok(json!({ "task": task }))
}

fn cmd_task_update(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let id = require_nonempty_str(args, "id")?;
    let rev = require_u64(args, "rev")?;
    let mut patch = TaskPatch::default();
    if let Some(raw) = optional_str(args, "status")? {
        if !raw.trim().is_empty() {
            patch.status = Some(parse_task_status(&raw)?);
        }
    }
    let claim = optional_bool(args, "claim")?.unwrap_or(false);
    let release = optional_bool(args, "release")?.unwrap_or(false);
    if claim && release {
        return Err("`claim` and `release` cannot both be true".into());
    }
    if claim {
        patch.owner = Some(Some(actor.to_string()));
    } else if release {
        patch.owner = Some(None);
    } else {
        match args.get("owner") {
            None => {}
            Some(Value::Null) => patch.owner = Some(None),
            Some(Value::String(s)) if s.trim().is_empty() => patch.owner = Some(None),
            Some(Value::String(s)) => patch.owner = Some(Some(s.clone())),
            Some(_) => return Err("`owner` must be a string or null".into()),
        }
    }
    if let Some(note) = optional_str(args, "note")? {
        patch.note = Some(note);
    }
    match args.get("result") {
        None => {}
        Some(Value::Null) => patch.result = Some(None),
        Some(Value::String(s)) => patch.result = Some(Some(s.clone())),
        Some(_) => return Err("`result` must be a string or null".into()),
    }
    let task = board.task_update(actor, &id, rev, &patch).map_err(|e| match e {
        TeamError::RevConflict { task_id, expected_rev, current_rev, .. } => format!(
            "task {task_id} revision conflict: expected rev {expected_rev}, current rev {current_rev}. Call team_task_get first to read the current task and rev, then retry with the current rev."
        ),
        other => team_err(other),
    })?;
    Ok(json!({ "task": task }))
}

fn cmd_task_comment(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let id = require_nonempty_str(args, "id")?;
    let text = require_str(args, "text")?;
    let task = board.task_comment(actor, &id, &text).map_err(team_err)?;
    Ok(json!({ "task": task }))
}

fn cmd_message_send(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let text = require_str(args, "text")?;
    let to = optional_str(args, "to")?.and_then(|t| {
        let trimmed = t.trim();
        if trimmed.is_empty() || trimmed == "*" {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let kind = optional_str(args, "kind")?.unwrap_or_default();
    let refs = optional_str_list(args, "refs")?.unwrap_or_default();
    let message: BoardMessage = board.message_send(actor, to.as_deref(), &text, &kind, &refs).map_err(team_err)?;
    Ok(json!({ "message": message }))
}

fn cmd_inbox(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let since = optional_u64(args, "since")?;
    let messages = board.inbox(actor, since).map_err(team_err)?;
    let state = board.snapshot().map_err(team_err)?;
    let cursor = since.unwrap_or_else(|| state.read_cursors.get(actor).copied().unwrap_or(0));
    let last_seq = messages.last().map(|m| m.seq).unwrap_or(cursor);
    Ok(json!({ "messages": messages, "last_seq": last_seq }))
}

fn cmd_read(board: &Board, actor: &str, args: &Value) -> Result<Value, String> {
    let last_seq = require_u64(args, "last_seq")?;
    board.mark_read(actor, last_seq).map_err(team_err)?;
    let state = board.snapshot().map_err(team_err)?;
    let cursor = state.read_cursors.get(actor).copied().unwrap_or(0);
    Ok(json!({ "ok": true, "last_seq": cursor }))
}

fn cmd_member_read(board: &Board, args: &Value) -> Result<Value, String> {
    let member_id = require_nonempty_str(args, "member_id")?;
    let state = board.snapshot().map_err(team_err)?;
    let member = state.members.get(&member_id).cloned().ok_or_else(|| format!("member `{member_id}` not found on the team board"))?;
    let mut tasks: Vec<Task> = state.tasks.values().filter(|t| t.owner.as_deref() == Some(member_id.as_str())).cloned().collect();
    sort_tasks(&mut tasks);
    let mut comments: Vec<(u64, Value)> = Vec::new();
    for task in state.tasks.values() {
        for comment in &task.comments {
            if comment.actor == member_id {
                comments.push((
                    comment.seq,
                    json!({
                        "task_id": task.id,
                        "task_title": task.title,
                        "actor": comment.actor,
                        "text": comment.text,
                        "ts": comment.ts,
                        "seq": comment.seq,
                    }),
                ));
            }
        }
    }
    // Most recent first, capped.
    comments.sort_by_key(|c| std::cmp::Reverse(c.0));
    comments.truncate(MEMBER_READ_COMMENT_LIMIT);
    let comments: Vec<Value> = comments.into_iter().map(|(_, v)| v).collect();
    Ok(json!({ "member": member, "tasks": tasks, "comments": comments }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_board(tag: &str) -> (PathBuf, Board) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tea-team-tools-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let board = Board::open(dir.join("team")).expect("open board");
        (dir, board)
    }

    fn call(board: &Board, actor: &str, name: &str, args: Value) -> Value {
        call_tool(board, actor, name, &args).unwrap_or_else(|e| panic!("{name} failed: {e}"))
    }

    #[test]
    fn tool_defs_cover_all_tools_with_object_schemas() {
        let defs = tool_defs();
        assert_eq!(defs.len(), TOOL_NAMES.len());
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
        assert!(!is_tool("team_nope"));
    }

    #[test]
    fn read_only_classification_and_auto_join() {
        for ro in ["team_status", "team_task_list", "team_task_get", "team_inbox", "team_member_read"] {
            assert!(is_read_only_tool(ro), "{ro} should be read-only");
        }
        for rw in [
            "team_join",
            "team_set_status",
            "team_publish_context",
            "team_task_create",
            "team_task_update",
            "team_task_comment",
            "team_message_send",
            "team_read",
        ] {
            assert!(!is_read_only_tool(rw), "{rw} should be a write tool");
        }

        let (dir, board) = temp_board("autojoin");
        // Read tools do not join the actor.
        let status = call(&board, "claude:abc", "team_status", json!({}));
        assert_eq!(status["you"], "claude:abc");
        assert!(status["members"].as_array().unwrap().is_empty());
        assert_eq!(status["unread"], 0);
        assert!(board.snapshot().unwrap().members.is_empty());

        // A write tool auto-joins a non-user actor as an attached member.
        let created = call(&board, "codex:xyz", "team_task_create", json!({"title": "auto", "description": ""}));
        assert_eq!(created["task"]["id"], "T-1");
        let state = board.snapshot().unwrap();
        let m = state.members.get("codex:xyz").expect("auto-joined member");
        assert_eq!(m.vendor, "codex");
        assert_eq!(m.name, "codex:xyz");
        assert!(m.attached);

        // The reserved user id is never auto-joined.
        let created = call(&board, "user", "team_task_create", json!({"title": "by user", "description": ""}));
        assert_eq!(created["task"]["created_by"], "user");
        assert!(!board.snapshot().unwrap().members.contains_key("user"));

        // team_join sets a friendly name / vendor and is idempotent.
        let joined = call(&board, "claude:abc", "team_join", json!({"name": "Claude", "vendor": "claude"}));
        assert_eq!(joined["member"]["name"], "Claude");
        assert_eq!(joined["member"]["vendor"], "claude");
        let joined_again = call(&board, "claude:abc", "team_join", json!({}));
        assert_eq!(joined_again["member"]["name"], "Claude");
        assert_eq!(joined_again["member"]["vendor"], "claude");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_lifecycle_claim_release_comments_and_rev_conflict() {
        let (dir, board) = temp_board("tasks");
        let actor = "tea:ses_1";

        let high = call(
            &board,
            actor,
            "team_task_create",
            json!({
                "title": "Fix the bug",
                "description": "Detailed description",
                "priority": "high",
                "tags": ["bug", "urgent"],
                "files": ["src/lib.rs"],
                "deps": []
            }),
        );
        let t1 = &high["task"];
        assert_eq!(t1["id"], "T-1");
        assert_eq!(t1["rev"], 1);
        assert_eq!(t1["status"], "todo");
        assert!(t1["owner"].is_null());
        assert_eq!(t1["priority"], "high");
        assert_eq!(t1["created_by"], actor);

        let normal = call(&board, actor, "team_task_create", json!({"title": "Second", "description": ""}));
        assert_eq!(normal["task"]["id"], "T-2");
        let low = call(&board, actor, "team_task_create", json!({"title": "Third", "description": "", "priority": "low"}));
        assert_eq!(low["task"]["id"], "T-3");

        // Sorted by priority high > normal > low, then id.
        let list = call(&board, actor, "team_task_list", json!({}));
        let ids: Vec<&str> = list["tasks"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["T-1", "T-2", "T-3"]);
        let list = call(&board, actor, "team_task_list", json!({"status": "todo", "tag": "bug"}));
        assert_eq!(list["tasks"].as_array().unwrap().len(), 1);
        let list = call(&board, actor, "team_task_list", json!({"status": "done"}));
        assert!(list["tasks"].as_array().unwrap().is_empty());
        assert!(call_tool(&board, actor, "team_task_list", &json!({"status": "doing"})).is_err());

        // get by id
        let got = call(&board, actor, "team_task_get", json!({"id": "T-1"}));
        assert_eq!(got["task"]["title"], "Fix the bug");
        assert_eq!(got["task"]["comments"].as_array().unwrap().len(), 0);
        assert!(call_tool(&board, actor, "team_task_get", &json!({"id": "T-99"})).is_err());

        // claim at rev 1 -> rev 2, owner = actor
        let claimed = call(&board, actor, "team_task_update", json!({"id": "T-1", "rev": 1, "claim": true}));
        assert_eq!(claimed["task"]["rev"], 2);
        assert_eq!(claimed["task"]["owner"], actor);
        let mine = call(&board, actor, "team_task_list", json!({"mine": true}));
        assert_eq!(mine["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(mine["tasks"][0]["id"], "T-1");

        // stale rev -> explicit conflict message pointing at the current rev and team_task_get
        let err = call_tool(&board, actor, "team_task_update", &json!({"id": "T-1", "rev": 1, "status": "in_progress"})).unwrap_err();
        assert!(err.contains("current rev 2"), "{err}");
        assert!(err.contains("team_task_get first"), "{err}");

        // status + note at rev 2 -> rev 3, note appended as a comment
        let updated = call(&board, actor, "team_task_update", json!({"id": "T-1", "rev": 2, "status": "in_progress", "note": "started"}));
        assert_eq!(updated["task"]["rev"], 3);
        assert_eq!(updated["task"]["status"], "in_progress");
        let comments = updated["task"]["comments"].as_array().unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0]["text"], "started");
        assert_eq!(comments[0]["actor"], actor);

        // conflict checks claim/release mutual exclusion
        assert!(call_tool(&board, actor, "team_task_update", &json!({"id": "T-1", "rev": 3, "claim": true, "release": true})).is_err());

        // release at rev 3 -> rev 4, owner cleared
        let released = call(&board, actor, "team_task_update", json!({"id": "T-1", "rev": 3, "release": true}));
        assert_eq!(released["task"]["rev"], 4);
        assert!(released["task"]["owner"].is_null());

        // comments do not bump rev
        let commented = call(&board, actor, "team_task_comment", json!({"id": "T-1", "text": "progress note"}));
        assert_eq!(commented["task"]["rev"], 4);
        assert_eq!(commented["task"]["comments"].as_array().unwrap().len(), 2);

        // completing an unowned task is rejected (an owner is required)
        let err = call_tool(&board, actor, "team_task_update", &json!({"id": "T-1", "rev": 4, "status": "done", "result": "fixed"})).unwrap_err();
        assert!(err.contains("owner"), "{err}");

        // claim again at rev 4 -> rev 5, then result + done at rev 5 -> rev 6
        let reclaimed = call(&board, actor, "team_task_update", json!({"id": "T-1", "rev": 4, "claim": true}));
        assert_eq!(reclaimed["task"]["rev"], 5);
        assert_eq!(reclaimed["task"]["owner"], actor);
        let done = call(&board, actor, "team_task_update", json!({"id": "T-1", "rev": 5, "status": "done", "result": "fixed"}));
        assert_eq!(done["task"]["rev"], 6);
        assert_eq!(done["task"]["status"], "done");
        assert_eq!(done["task"]["result"], "fixed");

        let list = call(&board, actor, "team_task_list", json!({"status": "done"}));
        assert_eq!(list["tasks"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn messages_direct_broadcast_inbox_and_read_cursor() {
        let (dir, board) = temp_board("messages");
        let sender = "claude:abc";
        let me = "tea:ses_1";
        let other = "codex:def";
        for id in [sender, me, other] {
            call(&board, id, "team_join", json!({}));
        }

        let direct = call(&board, sender, "team_message_send", json!({"to": me, "text": "please check src/lib.rs", "kind": "question", "refs": ["T-1"]}));
        assert_eq!(direct["message"]["from"], sender);
        assert_eq!(direct["message"]["to"], me);
        assert_eq!(direct["message"]["kind"], "question");
        assert_eq!(direct["message"]["refs"], json!(["T-1"]));
        assert_eq!(direct["message"]["id"], "M-1");

        // Omitted `to` broadcasts.
        let bcast = call(&board, sender, "team_message_send", json!({"text": "team broadcast"}));
        assert!(bcast["message"]["to"].is_null());
        assert_eq!(bcast["message"]["id"], "M-2");

        // `to: "*"` also broadcasts.
        let bcast2 = call(&board, sender, "team_message_send", json!({"to": "*", "text": "star broadcast"}));
        assert!(bcast2["message"]["to"].is_null());

        // bad kind rejected
        assert!(call_tool(&board, sender, "team_message_send", &json!({"text": "x", "kind": "shout"})).is_err());

        // Direct + broadcast messages reach the recipient, ordered by seq.
        let inbox = call(&board, me, "team_inbox", json!({}));
        let msgs = inbox["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["text"], "please check src/lib.rs");
        assert_eq!(msgs[1]["text"], "team broadcast");
        assert_eq!(msgs[2]["text"], "star broadcast");
        assert!(msgs[0]["seq"].as_u64().unwrap() < msgs[1]["seq"].as_u64().unwrap());
        let last_seq = inbox["last_seq"].as_u64().unwrap();
        assert_eq!(last_seq, msgs[2]["seq"].as_u64().unwrap());

        // Another member only sees broadcasts, not the direct message.
        let other_inbox = call(&board, other, "team_inbox", json!({}));
        let other_msgs = other_inbox["messages"].as_array().unwrap();
        assert_eq!(other_msgs.len(), 2);
        assert!(other_msgs.iter().all(|m| m["to"].is_null()));

        // The sender never sees its own messages.
        let sender_inbox = call(&board, sender, "team_inbox", json!({}));
        assert!(sender_inbox["messages"].as_array().unwrap().is_empty());

        // Marking read advances the cursor and empties the inbox.
        let read = call(&board, me, "team_read", json!({"last_seq": last_seq}));
        assert_eq!(read["ok"], true);
        assert_eq!(read["last_seq"], last_seq);
        let after = call(&board, me, "team_inbox", json!({}));
        assert!(after["messages"].as_array().unwrap().is_empty());
        assert_eq!(after["last_seq"], last_seq);

        // Cursor never rewinds.
        let read_back = call(&board, me, "team_read", json!({"last_seq": 1}));
        assert_eq!(read_back["last_seq"], last_seq);

        // `since` overrides the stored cursor.
        let since = call(&board, me, "team_inbox", json!({"since": 0}));
        assert_eq!(since["messages"].as_array().unwrap().len(), 3);
        assert!(call_tool(&board, me, "team_inbox", &json!({"since": -1})).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn member_read_status_publish_context_and_validation() {
        let (dir, board) = temp_board("member");
        let me = "claude:abc";
        let reader = "tea:ses_2";

        // set_status before any join auto-joins then retries.
        let st = call(&board, me, "team_set_status", json!({"status": "working", "note": "busy", "current_task": "T-1"}));
        assert_eq!(st["member"]["status"], "working");
        assert_eq!(st["member"]["note"], "busy");
        assert_eq!(st["member"]["current_task"], "T-1");

        let bad = call_tool(&board, me, "team_set_status", &json!({"status": "napping"})).unwrap_err();
        assert!(bad.contains("invalid member status"), "{bad}");

        // Clearing via null.
        let cleared = call(&board, me, "team_set_status", json!({"note": null, "current_task": null}));
        assert!(cleared["member"]["note"].is_null());
        assert!(cleared["member"]["current_task"].is_null());

        // publish_context sets context_summary and optional current_task.
        let published = call(&board, me, "team_publish_context", json!({"summary": "Reviewing the parser", "current_task": "T-1"}));
        assert_eq!(published["member"]["context_summary"], "Reviewing the parser");
        assert_eq!(published["member"]["current_task"], "T-1");
        // Preserves current_task when omitted.
        let republished = call(&board, me, "team_publish_context", json!({"summary": "Second summary"}));
        assert_eq!(republished["member"]["current_task"], "T-1");

        let too_long = "x".repeat(MAX_CONTEXT_SUMMARY_CHARS + 1);
        let err = call_tool(&board, me, "team_publish_context", &json!({"summary": too_long})).unwrap_err();
        assert!(err.contains("too long"), "{err}");
        assert!(call_tool(&board, me, "team_publish_context", &json!({"summary": "   "})).is_err());
        assert!(call_tool(&board, me, "team_publish_context", &json!({})).is_err());

        // Create + claim + comment as `me`.
        let created = call(&board, me, "team_task_create", json!({"title": "Owned task", "description": "", "priority": "low"}));
        let tid = created["task"]["id"].as_str().unwrap().to_string();
        call(&board, me, "team_task_update", json!({"id": tid, "rev": 1, "claim": true, "status": "in_progress"}));
        call(&board, me, "team_task_comment", json!({"id": tid, "text": "working on it"}));

        // Reader sees record, owned tasks and comments.
        let view = call(&board, reader, "team_member_read", json!({"member_id": me}));
        assert_eq!(view["member"]["member_id"], me);
        assert_eq!(view["member"]["status"], "working");
        assert_eq!(view["member"]["context_summary"], "Second summary");
        assert_eq!(view["member"]["current_task"], "T-1");
        assert!(view["member"]["last_activity_at"].is_string());
        let tasks = view["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["id"], tid);
        let comments = view["comments"].as_array().unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0]["task_id"], tid);
        assert_eq!(comments[0]["text"], "working on it");
        assert_eq!(comments[0]["actor"], me);

        let missing = call_tool(&board, reader, "team_member_read", &json!({"member_id": "ghost:none"})).unwrap_err();
        assert!(missing.contains("not found"), "{missing}");

        // team_status overview reflects members, task counts and unread.
        let status = call(&board, reader, "team_status", json!({}));
        assert_eq!(status["you"], reader);
        let members = status["members"].as_array().unwrap();
        assert!(members.iter().any(|m| m["member_id"] == me && m["status"] == "working" && m["current_task"] == "T-1"));
        let member_keys: Vec<&str> = members[0].as_object().unwrap().keys().map(|s| s.as_str()).collect();
        for key in ["member_id", "vendor", "name", "status", "current_task", "last_activity_at"] {
            assert!(member_keys.contains(&key), "status member missing `{key}`: {member_keys:?}");
        }
        assert_eq!(status["tasks"]["total"], 1);
        assert_eq!(status["tasks"]["in_progress"], 1);
        assert_eq!(status["tasks"]["todo"], 0);
        assert_eq!(status["tasks"]["done"], 0);
        assert_eq!(status["unread"], 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_arguments_and_unknown_tools_return_clear_errors() {
        let (dir, board) = temp_board("badargs");
        let actor = "tea:ses_3";
        assert!(call_tool(&board, actor, "team_nope", &json!({})).unwrap_err().contains("unknown team tool"));
        assert!(call_tool(&board, "", "team_status", &json!({})).unwrap_err().contains("actor"));
        assert!(call_tool(&board, actor, "team_status", &json!(["not", "an", "object"])).unwrap_err().contains("JSON object"));
        assert!(call_tool(&board, actor, "team_task_create", &json!({"description": ""})).unwrap_err().contains("title"));
        assert!(call_tool(&board, actor, "team_task_create", &json!({"title": "  ", "description": ""})).unwrap_err().contains("title"));
        assert!(call_tool(&board, actor, "team_task_create", &json!({"title": "t", "description": 5})).unwrap_err().contains("description"));
        assert!(call_tool(&board, actor, "team_task_get", &json!({})).unwrap_err().contains("id"));
        assert!(call_tool(&board, actor, "team_task_update", &json!({"id": "T-1", "rev": "one"})).unwrap_err().contains("rev"));
        assert!(call_tool(&board, actor, "team_task_update", &json!({"id": "T-1", "rev": -1})).unwrap_err().contains("rev"));
        assert!(call_tool(&board, actor, "team_task_comment", &json!({"id": "T-1", "text": ""})).is_err());
        assert!(call_tool(&board, actor, "team_message_send", &json!({})).unwrap_err().contains("text"));
        assert!(call_tool(&board, actor, "team_read", &json!({})).unwrap_err().contains("last_seq"));
        assert!(call_tool(&board, actor, "team_join", &json!({"name": "a"})).is_ok());
        // Null arguments are treated as an empty object for zero-arg tools.
        let status = call_tool(&board, actor, "team_status", &Value::Null).unwrap();
        assert_eq!(status["you"], actor);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_transition_rules_surface_through_tools() {
        let (dir, board) = temp_board("transitions");
        let alice = "claude:alice";
        let bob = "codex:bob";

        // bob creates and claims T-1; alice cannot steal it through team_task_update.
        let created = call(&board, bob, "team_task_create", json!({"title": "Owned", "description": ""}));
        assert_eq!(created["task"]["id"], "T-1");
        call(&board, bob, "team_task_update", json!({"id": "T-1", "rev": 1, "claim": true}));
        let err = call_tool(&board, alice, "team_task_update", &json!({"id": "T-1", "rev": 2, "claim": true})).unwrap_err();
        assert!(err.contains("already owned by"), "{err}");
        let err = call_tool(&board, alice, "team_task_update", &json!({"id": "T-1", "rev": 2, "release": true})).unwrap_err();
        assert!(err.contains("only the owner"), "{err}");

        // Creating with a nonexistent dependency is rejected.
        let err = call_tool(&board, alice, "team_task_create", &json!({"title": "Dep", "description": "", "deps": ["T-42"]})).unwrap_err();
        assert!(err.contains("T-42"), "{err}");

        // A dependent task cannot be completed before its dependency is done.
        let created = call(&board, alice, "team_task_create", json!({"title": "Dependent", "description": "", "deps": ["T-1"]}));
        assert_eq!(created["task"]["id"], "T-2");
        call(&board, alice, "team_task_update", json!({"id": "T-2", "rev": 1, "claim": true, "status": "in_progress"}));
        let err = call_tool(&board, alice, "team_task_update", &json!({"id": "T-2", "rev": 2, "status": "done"})).unwrap_err();
        assert!(err.contains("dependency T-1"), "{err}");

        // Finish T-1, then T-2 can be completed.
        let done = call(&board, bob, "team_task_update", json!({"id": "T-1", "rev": 2, "status": "done"}));
        assert_eq!(done["task"]["status"], "done");
        let done = call(&board, alice, "team_task_update", json!({"id": "T-2", "rev": 2, "status": "done"}));
        assert_eq!(done["task"]["status"], "done");
        assert_eq!(done["task"]["rev"], 3);

        // Terminal tasks are locked for agents...
        let err = call_tool(&board, alice, "team_task_update", &json!({"id": "T-2", "rev": 3, "status": "todo"})).unwrap_err();
        assert!(err.contains("locked"), "{err}");
        // ...but the human `user` may reopen.
        let reopened = call(&board, "user", "team_task_update", json!({"id": "T-2", "rev": 3, "status": "in_progress"}));
        assert_eq!(reopened["task"]["status"], "in_progress");
        assert_eq!(reopened["task"]["rev"], 4);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
