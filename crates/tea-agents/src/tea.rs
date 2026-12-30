//! Read-only adapter for Tea's own sessions (`~/.tea/projects/<key>/sessions/<id>/events.jsonl`).
//! Tea sessions stay controlled through Tea Chats / `te rpc`; the hub only mirrors them
//! into the fleet list and timeline so one view covers every agent.

use crate::paths::AgentPaths;
use crate::types::{AgentEvent, AgentEventKind, AgentStatus, AgentSummary, AgentTimeline, Capabilities, Provider};
use crate::util::{collapse_ws, parse_epoch_value, parse_jsonl_tail, title_from_text, truncate_chars};
use serde_json::Value;
use std::path::Path;

const DISCOVERY_TAIL_BYTES: u64 = 640 * 1024;
const TIMELINE_TAIL_BYTES: u64 = 8 * 1024 * 1024;

fn ts_of(obj: &Value) -> Option<i64> {
    obj.get("ts").and_then(parse_epoch_value).or_else(|| obj.get("timestamp").and_then(parse_epoch_value))
}

fn data_text(data: &Value, key: &str) -> String {
    data.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

/// Concatenate text blocks of a Tea `message/assistant` data blob (ignores tool_call blocks).
fn assistant_texts(data: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(blocks) = data.get("blocks").and_then(|v| v.as_array()) {
        for b in blocks {
            if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                    if !t.trim().is_empty() {
                        out.push(t.to_string());
                    }
                }
            }
        }
    }
    if out.is_empty() {
        if let Some(t) = data.get("text").and_then(|v| v.as_str()) {
            if !t.trim().is_empty() {
                out.push(t.to_string());
            }
        }
    }
    out
}

fn turn_end_text(data: &Value) -> String {
    data.get("text").or_else(|| data.get("output")).or_else(|| data.get("summary")).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

/// One session summary parsed from `events.jsonl`.
pub fn scan_session_file(events_path: &Path, workspace_hint: Option<&str>, now: i64) -> Option<AgentSummary> {
    let id = events_path.parent()?.file_name()?.to_str()?.to_string();
    let (records, _) = parse_jsonl_tail(events_path, DISCOVERY_TAIL_BYTES).ok()?;
    if records.is_empty() {
        return None;
    }
    let mut cwd: Option<String> = workspace_hint.map(str::to_string);
    let mut model: Option<String> = None;
    let mut title = String::new();
    let mut preview = String::new();
    let mut last_assistant = String::new();
    let mut turn_open = false;
    let mut started_at: Option<i64> = None;
    let mut updated_at = crate::util::mtime_secs(events_path);
    for obj in &records {
        let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let data = obj.get("data").unwrap_or(&Value::Null);
        if let Some(ts) = ts_of(obj) {
            if started_at.is_none() {
                started_at = Some(ts);
            }
            updated_at = updated_at.max(ts);
        }
        match ty {
            "session/created" | "session/resumed" => {
                if let Some(c) = data.get("cwd").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                    cwd = Some(c.to_string());
                }
                if let Some(m) = data.get("model").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                    model = Some(m.to_string());
                }
            }
            "turn/started" => {
                turn_open = true;
                let input = data_text(data, "input");
                if title.is_empty() && !input.trim().is_empty() {
                    title = title_from_text(&input, 80);
                    preview = truncate_chars(&collapse_ws(&input), 240);
                }
            }
            "turn/ended" => {
                turn_open = false;
                let text = turn_end_text(data);
                if !text.trim().is_empty() {
                    last_assistant = truncate_chars(&collapse_ws(&text), 240);
                }
            }
            "message/user" => {
                let content = data_text(data, "content");
                if title.is_empty() && !content.trim().is_empty() {
                    title = title_from_text(&content, 80);
                    preview = truncate_chars(&collapse_ws(&content), 240);
                }
            }
            "message/assistant" => {
                let texts = assistant_texts(data);
                if !texts.is_empty() {
                    last_assistant = truncate_chars(&collapse_ws(&texts.join("\n")), 240);
                }
            }
            _ => {}
        }
    }
    if title.is_empty() && !preview.is_empty() {
        title = title_from_text(&preview, 80);
    }
    let fresh = now.saturating_sub(updated_at) <= 1800;
    let status = if turn_open && fresh {
        AgentStatus::Working
    } else if turn_open {
        AgentStatus::Unknown
    } else {
        AgentStatus::Offline
    };
    Some(AgentSummary {
        key: format!("tea:{id}"),
        provider: Provider::Tea,
        native_id: id,
        agent_id: None,
        short_id: None,
        title,
        preview,
        workspace: cwd,
        model,
        status,
        state_detail: Some("tea session".into()),
        started_at,
        updated_at: Some(updated_at),
        live: false,
        managed: false,
        source: "tea".into(),
        capabilities: Capabilities::read_only(),
        last_assistant,
        pending_approvals: 0,
        worktree: None,
        paused: false,
        conflict_note: None,
        pause_reason: None,
        transcript_path: Some(events_path.to_path_buf()),
    })
}

/// Scan every Tea project under `<tea_home>/projects`, newest first, capped at 120.
pub fn scan_tea_sessions(paths: &AgentPaths, now: i64) -> Vec<AgentSummary> {
    let root = paths.tea_projects_dir();
    let Ok(projects) = std::fs::read_dir(&root) else { return Vec::new() };
    let mut out = Vec::new();
    for project in projects.flatten() {
        let project_dir = project.path();
        if !project_dir.is_dir() {
            continue;
        }
        let workspace = crate::util::read_json(&project_dir.join("project.json")).and_then(|v| v.get("workspace").and_then(|w| w.as_str()).map(str::to_string));
        let sessions_dir = project_dir.join("sessions");
        let Ok(sessions) = std::fs::read_dir(&sessions_dir) else { continue };
        for session in sessions.flatten() {
            let events = session.path().join("events.jsonl");
            if events.is_file() {
                if let Some(summary) = scan_session_file(&events, workspace.as_deref(), now) {
                    out.push(summary);
                }
            }
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.updated_at.unwrap_or(0)));
    out.truncate(120);
    out
}

/// Parse a Tea event log into the normalized timeline (last `limit` events).
pub fn read_tea_timeline(key: &str, path: &Path, limit: usize) -> AgentTimeline {
    let mut tl = AgentTimeline { key: key.to_string(), updated_at: crate::util::mtime_secs(path), ..Default::default() };
    let Ok((records, tail_truncated)) = parse_jsonl_tail(path, TIMELINE_TAIL_BYTES) else {
        return tl;
    };
    let has_user_messages = records.iter().any(|r| r.get("type").and_then(|v| v.as_str()) == Some("message/user"));
    let mut events = Vec::new();
    let mut turn_open = false;
    let mut last_user_text = String::new();
    let mut saw_assistant_this_turn = false;
    for (i, obj) in records.iter().enumerate() {
        let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let data = obj.get("data").unwrap_or(&Value::Null);
        let ts = ts_of(obj);
        if let Some(ts) = ts {
            tl.updated_at = tl.updated_at.max(ts);
        }
        match ty {
            "turn/started" => {
                turn_open = true;
                saw_assistant_this_turn = false;
                if !has_user_messages {
                    let input = data_text(data, "input");
                    if !input.trim().is_empty() {
                        last_user_text = input.clone();
                        events.push(AgentEvent::new(format!("tea-{i}-u"), AgentEventKind::User, input).with_ts(ts));
                    }
                }
            }
            "turn/ended" => {
                turn_open = false;
                let outcome = data_text(data, "outcome");
                let text = turn_end_text(data);
                if !saw_assistant_this_turn && !text.trim().is_empty() {
                    events.push(AgentEvent::new(format!("tea-{i}-a"), AgentEventKind::Assistant, text).with_ts(ts));
                }
                let label = if outcome.is_empty() { "Turn finished".to_string() } else { format!("Turn finished · {outcome}") };
                events.push(AgentEvent::new(format!("tea-{i}-n"), AgentEventKind::Notice, label).with_ts(ts));
            }
            "message/user" => {
                let content = data_text(data, "content");
                if !content.trim().is_empty() && content != last_user_text {
                    last_user_text = content.clone();
                    events.push(AgentEvent::new(format!("tea-{i}-u"), AgentEventKind::User, content).with_ts(ts));
                }
            }
            "message/assistant" => {
                let texts = assistant_texts(data);
                if !texts.is_empty() {
                    saw_assistant_this_turn = true;
                    events.push(AgentEvent::new(format!("tea-{i}-a"), AgentEventKind::Assistant, texts.join("\n")).with_ts(ts));
                }
            }
            "tool/call" => {
                let name = data_text(data, "name");
                let args = data.get("args").map(|v| truncate_chars(&v.to_string(), 500)).unwrap_or_default();
                if !name.is_empty() {
                    events.push(AgentEvent::new(format!("tea-{i}-c"), AgentEventKind::ToolCall, args).with_title(name).with_ts(ts));
                }
            }
            "tool/result" => {
                let preview = data.get("preview").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let status = data_text(data, "status");
                let mut ev = AgentEvent::new(format!("tea-{i}-r"), AgentEventKind::ToolResult, truncate_chars(&preview, 6000)).with_ts(ts);
                ev.is_error = matches!(status.as_str(), "error" | "failed" | "denied");
                ev.title = Some(if status.is_empty() { "Result".into() } else { format!("Result · {status}") });
                events.push(ev);
            }
            "context/compacted" => {
                let before = data.get("before_messages").and_then(|v| v.as_u64()).unwrap_or(0);
                let after = data.get("after_messages").and_then(|v| v.as_u64()).unwrap_or(0);
                events.push(
                    AgentEvent::new(format!("tea-{i}-n"), AgentEventKind::Notice, format!("Context compacted · {before} → {after} messages")).with_ts(ts),
                );
            }
            "error" => {
                let msg = data_text(data, "message");
                events
                    .push(AgentEvent::new(format!("tea-{i}-e"), AgentEventKind::Error, if msg.is_empty() { "Error".into() } else { msg }).with_ts(ts).error());
            }
            _ => {}
        }
    }
    tl.total_events = events.len();
    tl.truncated = tail_truncated;
    if limit > 0 && events.len() > limit {
        let drop = events.len() - limit;
        events.drain(..drop);
        tl.truncated = true;
    }
    tl.events = events;
    tl.turn_open = turn_open;
    tl
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::parse_iso_ts;
    use serde_json::json;

    fn tmp(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("tea-agents-tea-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_events(root: &std::path::Path, project: &str, sid: &str, lines: &[Value]) -> std::path::PathBuf {
        let dir = root.join("projects").join(project).join("sessions").join(sid);
        std::fs::create_dir_all(&dir).unwrap();
        let body = lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
        let path = dir.join("events.jsonl");
        std::fs::write(&path, body + "\n").unwrap();
        path
    }

    #[test]
    fn scan_reads_created_turn_and_title() {
        let root = tmp("scan");
        let paths = AgentPaths::for_root(&root);
        std::fs::create_dir_all(root.join(".tea/projects/p1")).unwrap();
        std::fs::write(root.join(".tea/projects/p1/project.json"), r#"{"workspace":"D:/ws"}"#).unwrap();
        let now = parse_iso_ts("2026-12-29T03:10:00Z").unwrap();
        let events = write_events(
            &root.join(".tea"),
            "p1",
            "ses_abc",
            &[
                json!({"v":1,"seq":1,"ts":"2026-12-29T03:00:00Z","type":"session/created","data":{"cwd":"D:/ws","model":"deepseek-flash"}}),
                json!({"v":1,"seq":2,"ts":"2026-12-29T03:00:01Z","type":"turn/started","data":{"input":"Build the feature"}}),
                json!({"v":1,"seq":3,"ts":"2026-12-29T03:00:05Z","type":"message/assistant","data":{"blocks":[{"type":"text","text":"Working on it"}]}}),
            ],
        );
        let list = scan_tea_sessions(&paths, now);
        assert_eq!(list.len(), 1);
        let s = &list[0];
        assert_eq!(s.key, "tea:ses_abc");
        assert_eq!(s.title, "Build the feature");
        assert_eq!(s.workspace.as_deref(), Some("D:/ws"));
        assert_eq!(s.status, AgentStatus::Working);
        assert_eq!(s.transcript_path.as_deref(), Some(events.as_path()));
    }

    #[test]
    fn timeline_dedupes_user_and_renders_tools() {
        let root = tmp("timeline");
        let path = write_events(
            &root,
            "p1",
            "ses_abc",
            &[
                json!({"seq":1,"ts":"2026-12-29T03:00:00Z","type":"turn/started","data":{"input":"Do it"}}),
                json!({"seq":2,"ts":"2026-12-29T03:00:00Z","type":"message/user","data":{"content":"Do it"}}),
                json!({"seq":3,"ts":"2026-12-29T03:00:01Z","type":"message/assistant","data":{"blocks":[{"type":"text","text":"Sure"},{"type":"tool_call","id":"c1","name":"shell","arguments":{"cmd":"ls"}}]}}),
                json!({"seq":4,"ts":"2026-12-29T03:00:01Z","type":"tool/call","data":{"call_id":"c1","name":"shell","args":{"cmd":"ls"}}}),
                json!({"seq":5,"ts":"2026-12-29T03:00:02Z","type":"tool/result","data":{"call_id":"c1","status":"ok","preview":"a.txt"}}),
                json!({"seq":6,"ts":"2026-12-29T03:00:03Z","type":"turn/ended","data":{"outcome":"finished","text":"Sure"}}),
            ],
        );
        let tl = read_tea_timeline("tea:ses_abc", &path, 50);
        let kinds: Vec<_> = tl.events.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![AgentEventKind::User, AgentEventKind::Assistant, AgentEventKind::ToolCall, AgentEventKind::ToolResult, AgentEventKind::Notice]);
        assert_eq!(tl.events.iter().filter(|e| e.kind == AgentEventKind::User).count(), 1);
        assert_eq!(tl.events[2].title.as_deref(), Some("shell"));
        assert!(!tl.turn_open);
    }
}
