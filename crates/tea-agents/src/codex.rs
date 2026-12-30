//! Codex adapter: rollout discovery/parsing plus a small client for `codex app-server`.
//!
//! Discovery reads `~/.codex/sessions/**/rollout-*.jsonl` (no daemon required, so the
//! fleet list appears immediately). Control uses the official `codex app-server` JSON-RPC
//! protocol (verified against codex-cli 0.180.0):
//! `initialize` → `initialized` → `thread/resume` / `thread/fork` / `thread/start` →
//! `turn/start` / `turn/steer` / `turn/interrupt`, with server approval requests
//! (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`) surfaced
//! to Tea instead of auto-approved.
//!
//! Safety: two Codex processes do not lock threads and concurrent writers diverge. The
//! hub therefore forks external threads into a Tea-managed continuation unless the hub
//! itself owns/resumed the thread. `thread/resume` is only used for threads this hub has
//! already adopted (or for idle history when explicitly requested).

use crate::cli::{env_non_empty, resolve_bin, spawn_long_lived, CAPTURE_CODEX_BASE_URL_ENV};
use crate::paths::AgentPaths;
use crate::types::{AgentEvent, AgentEventKind, AgentTimeline, PendingApproval};
use crate::util::{collapse_ws, parse_epoch_value, parse_jsonl_tail, read_head_text, title_from_text, truncate_chars};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TIMELINE_TAIL_BYTES: u64 = 8 * 1024 * 1024;
const DISCOVERY_HEAD_BYTES: u64 = 128 * 1024;
const DISCOVERY_TAIL_BYTES: u64 = 512 * 1024;
const INIT_TIMEOUT: Duration = Duration::from_secs(90);

/// Metadata extracted from a Codex rollout for the fleet list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodexThreadInfo {
    pub id: String,
    pub cwd: Option<String>,
    pub title: String,
    pub preview: String,
    pub last_assistant: String,
    pub model: Option<String>,
    pub source: String,
    pub updated_at: i64,
    pub started_at: Option<i64>,
    pub turn_open: bool,
    #[serde(skip)]
    pub path: Option<PathBuf>,
}

/// Strip the Windows `\\?\` verbatim prefix that Codex writes into rollout paths.
pub fn clean_path(raw: &str) -> PathBuf {
    let s = raw.trim();
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    PathBuf::from(s)
}

pub fn parse_meta(obj: &Value) -> Option<(String, Option<String>, Option<String>, Option<i64>, String)> {
    if obj.get("type").and_then(|v| v.as_str()) != Some("session_meta") {
        return None;
    }
    let p = obj.get("payload")?;
    let id = p.get("id").and_then(|v| v.as_str()).or_else(|| p.get("session_id").and_then(|v| v.as_str()))?.to_string();
    let cwd = p.get("cwd").and_then(|v| v.as_str()).map(str::to_string);
    let model = p.get("model").and_then(|v| v.as_str()).map(str::to_string);
    let started = p.get("timestamp").and_then(parse_epoch_value).or_else(|| obj.get("timestamp").and_then(parse_epoch_value));
    let source = p
        .get("source")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .or_else(|| p.get("originator").and_then(|v| v.as_str()).map(str::to_string))
        .unwrap_or_else(|| "codex".into());
    Some((id, cwd, model, started, source))
}

fn item_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|b| b.get("text").and_then(|v| v.as_str()).or_else(|| b.get("content").and_then(|v| v.as_str())))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn item_events(item: &Value, idx: usize, ts: Option<i64>) -> Vec<AgentEvent> {
    let ty = item.get("type").and_then(|v| v.as_str()).unwrap_or("Item");
    let id = item.get("id").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| format!("x-{idx}"));
    let mut out = Vec::new();
    match ty {
        "UserMessage" => {
            let text = item_text(item.get("content").unwrap_or(&Value::Null));
            if !text.trim().is_empty() {
                out.push(AgentEvent::new(format!("x-{idx}-{id}-u"), AgentEventKind::User, text).with_ts(ts));
            }
        }
        "AgentMessage" => {
            let text = item_text(item.get("content").unwrap_or(&Value::Null));
            if !text.trim().is_empty() {
                let mut ev = AgentEvent::new(format!("x-{idx}-{id}-a"), AgentEventKind::Assistant, text).with_ts(ts);
                if let Some(phase) = item.get("phase").and_then(|v| v.as_str()) {
                    if phase == "commentary" {
                        ev.title = Some("commentary".into());
                    }
                }
                out.push(ev);
            }
        }
        "Reasoning" => {
            let mut parts: Vec<String> = Vec::new();
            for key in ["summary_text", "raw_content", "summary"] {
                match item.get(key) {
                    Some(Value::Array(items)) => parts.extend(items.iter().filter_map(|v| v.as_str()).map(str::to_string)),
                    Some(Value::String(s)) => parts.push(s.clone()),
                    _ => {}
                }
            }
            let text = parts.join("\n");
            if !text.trim().is_empty() {
                out.push(AgentEvent::new(format!("x-{idx}-{id}-t"), AgentEventKind::Reasoning, truncate_chars(&text, 6000)).with_ts(ts));
            }
        }
        "CommandExecution" => {
            let cmd = match item.get("command") {
                Some(Value::Array(parts)) => {
                    parts.iter().map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).collect::<Vec<_>>().join(" ")
                }
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let exit_code = item.get("exit_code").and_then(|v| v.as_i64());
            let output = item.get("aggregated_output").and_then(|v| v.as_str()).unwrap_or("");
            let is_error = status == "failed" || exit_code.map(|c| c != 0).unwrap_or(false);
            let detail = if output.is_empty() {
                item.get("parsed_cmd").map(|v| truncate_chars(&v.to_string(), 4000)).unwrap_or_default()
            } else {
                truncate_chars(output.trim_end(), 6000)
            };
            let mut ev = AgentEvent::new(format!("x-{idx}-{id}-c"), AgentEventKind::ToolCall, truncate_chars(&collapse_ws(&cmd), 500))
                .with_title(if status.is_empty() { "Shell".to_string() } else { format!("Shell · {status}") })
                .with_detail(detail)
                .with_ts(ts);
            ev.is_error = is_error;
            out.push(ev);
        }
        "FileChange" => {
            let mut paths = Vec::new();
            let mut detail_parts = Vec::new();
            if let Some(changes) = item.get("changes").and_then(|v| v.as_object()) {
                for (path, change) in changes {
                    let kind = change.get("type").and_then(|v| v.as_str()).unwrap_or("update");
                    paths.push(format!("{kind} {path}"));
                    let diff = change.get("diff").and_then(|v| v.as_str()).or_else(|| change.get("content").and_then(|v| v.as_str())).unwrap_or("");
                    detail_parts.push(format!("{path} ({kind})\n{}", truncate_chars(diff, 1500)));
                }
            }
            let mut ev = AgentEvent::new(format!("x-{idx}-{id}-f"), AgentEventKind::ToolCall, truncate_chars(&paths.join(", "), 500))
                .with_title("File changes")
                .with_detail(detail_parts.join("\n\n"))
                .with_ts(ts);
            ev.is_error = item.get("status").and_then(|v| v.as_str()) == Some("failed");
            out.push(ev);
        }
        "McpToolCall" => {
            let server = item.get("server").and_then(|v| v.as_str()).unwrap_or("mcp");
            let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("call");
            let args = item.get("arguments").map(|v| truncate_chars(&v.to_string(), 500)).unwrap_or_default();
            let result_text =
                item.get("result").and_then(|r| r.get("content")).map(item_text).or_else(|| item.get("result").map(|r| r.to_string())).unwrap_or_default();
            let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let mut ev = AgentEvent::new(format!("x-{idx}-{id}-m"), AgentEventKind::ToolCall, args)
                .with_title(format!("{server}.{tool}{}", if status.is_empty() { String::new() } else { format!(" · {status}") }))
                .with_detail(truncate_chars(&result_text, 5000))
                .with_ts(ts);
            ev.is_error = status == "failed";
            out.push(ev);
        }
        "WebSearch" => {
            let query = item.get("query").and_then(|v| v.as_str()).unwrap_or("").to_string();
            out.push(AgentEvent::new(format!("x-{idx}-{id}-w"), AgentEventKind::ToolCall, query).with_title("Web search").with_ts(ts));
        }
        "ContextCompaction" => {
            out.push(AgentEvent::new(format!("x-{idx}-{id}-n"), AgentEventKind::Notice, "Context compacted").with_ts(ts));
        }
        "PlanUpdate" | "TodoList" => {
            let text = item.get("items").or_else(|| item.get("plan")).map(|v| v.to_string()).unwrap_or_default();
            out.push(AgentEvent::new(format!("x-{idx}-{id}-p"), AgentEventKind::Notice, truncate_chars(&text, 2000)).with_title("Plan").with_ts(ts));
        }
        other => {
            let text = item
                .get("text")
                .and_then(|v| v.as_str())
                .or_else(|| item.get("message").and_then(|v| v.as_str()))
                .map(str::to_string)
                .unwrap_or_else(|| truncate_chars(&item.to_string(), 400));
            if !text.trim().is_empty() && text != "{}" {
                out.push(AgentEvent::new(format!("x-{idx}-{id}-o"), AgentEventKind::Notice, text).with_title(other).with_ts(ts));
            }
        }
    }
    out
}

/// Fallback mapping for older rollouts that only contain `response_item` records.
fn response_item_events(payload: &Value, idx: usize, ts: Option<i64>) -> Vec<AgentEvent> {
    let ty = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let id = payload.get("call_id").or_else(|| payload.get("id")).and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| format!("r-{idx}"));
    let mut out = Vec::new();
    match ty {
        "message" => {
            let role = payload.get("role").and_then(|v| v.as_str()).unwrap_or("");
            let text = item_text(payload.get("content").unwrap_or(&Value::Null));
            if text.trim().is_empty() {
                return out;
            }
            match role {
                "user" => out.push(AgentEvent::new(format!("r-{idx}-{id}-u"), AgentEventKind::User, text).with_ts(ts)),
                "assistant" => out.push(AgentEvent::new(format!("r-{idx}-{id}-a"), AgentEventKind::Assistant, text).with_ts(ts)),
                _ => {}
            }
        }
        "function_call" | "custom_tool_call" => {
            let name = payload.get("name").and_then(|v| v.as_str()).unwrap_or("tool");
            let args = payload
                .get("arguments")
                .or_else(|| payload.get("input"))
                .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
                .unwrap_or_default();
            out.push(
                AgentEvent::new(format!("r-{idx}-{id}-c"), AgentEventKind::ToolCall, truncate_chars(&collapse_ws(&args), 500)).with_title(name).with_ts(ts),
            );
        }
        "function_call_output" | "custom_tool_call_output" => {
            let content = payload.get("output").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_default();
            out.push(AgentEvent::new(format!("r-{idx}-{id}-r"), AgentEventKind::ToolResult, truncate_chars(&content, 6000)).with_ts(ts));
        }
        "reasoning" => {
            let text = item_text(payload.get("summary").unwrap_or(&Value::Null)) + &item_text(payload.get("content").unwrap_or(&Value::Null));
            if !text.trim().is_empty() {
                out.push(AgentEvent::new(format!("r-{idx}-{id}-t"), AgentEventKind::Reasoning, truncate_chars(&text, 6000)).with_ts(ts));
            }
        }
        _ => {}
    }
    out
}

/// Parse one rollout file into a normalized timeline (last `limit` events).
pub fn read_codex_timeline(key: &str, path: &Path, limit: usize) -> AgentTimeline {
    let mut tl = AgentTimeline { key: key.to_string(), updated_at: crate::util::mtime_secs(path), ..Default::default() };
    let Ok((records, tail_truncated)) = parse_jsonl_tail(path, TIMELINE_TAIL_BYTES) else {
        return tl;
    };
    let has_completed = records
        .iter()
        .any(|r| r.get("type").and_then(|v| v.as_str()) == Some("event_msg") && r.pointer("/payload/type").and_then(|v| v.as_str()) == Some("item_completed"));
    let mut events = Vec::new();
    let mut turn_open = false;
    for (i, obj) in records.iter().enumerate() {
        let ts = obj.get("timestamp").and_then(parse_epoch_value);
        if let Some(ts) = ts {
            tl.updated_at = tl.updated_at.max(ts);
        }
        let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = obj.get("payload").unwrap_or(&Value::Null);
        match ty {
            "event_msg" => {
                let pty = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match pty {
                    "task_started" => turn_open = true,
                    "task_complete" | "turn_aborted" => {
                        turn_open = false;
                        let reason = payload.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                        let text = if pty == "turn_aborted" {
                            if reason.is_empty() {
                                "Turn interrupted".to_string()
                            } else {
                                format!("Turn interrupted: {reason}")
                            }
                        } else {
                            "Turn finished".to_string()
                        };
                        events.push(AgentEvent::new(format!("x-{i}-n"), AgentEventKind::Notice, text).with_ts(ts));
                    }
                    "item_completed" => {
                        if let Some(item) = payload.get("item") {
                            events.extend(item_events(item, i, ts));
                        }
                    }
                    "error" => {
                        let msg = payload.get("message").and_then(|v| v.as_str()).unwrap_or("Codex error");
                        events.push(AgentEvent::new(format!("x-{i}-e"), AgentEventKind::Error, msg).with_ts(ts).error());
                    }
                    _ => {}
                }
            }
            "response_item" if !has_completed => {
                events.extend(response_item_events(payload, i, ts));
                let pty = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if pty == "message" {
                    turn_open = payload.get("role").and_then(|v| v.as_str()) == Some("user");
                }
            }
            "session_meta" => {
                if let Some((_, _, _, started, _)) = parse_meta(obj) {
                    tl.updated_at = tl.updated_at.max(started.unwrap_or(0));
                }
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

/// Scan every rollout under the Codex home (active sessions + archived sessions).
pub fn scan_rollouts(paths: &AgentPaths) -> Vec<CodexThreadInfo> {
    let mut files = Vec::new();
    collect_jsonl(&paths.codex_sessions_dir(), 6, &mut files);
    collect_jsonl(&paths.codex_archived_dir(), 2, &mut files);
    let mut out = Vec::new();
    for path in files {
        if let Some(info) = scan_rollout_file(&path) {
            out.push(info);
        }
    }
    out
}

fn collect_jsonl(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_jsonl(&p, depth - 1, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            out.push(p);
        }
    }
}

pub fn scan_rollout_file(path: &Path) -> Option<CodexThreadInfo> {
    let head = read_head_text(path, DISCOVERY_HEAD_BYTES).ok()?;
    let mut id = String::new();
    let mut cwd = None;
    let mut model = None;
    let mut source = String::from("codex");
    let mut started_at = None;
    let mut preview = String::new();
    let mut title = String::new();
    let mut last_assistant = String::new();
    for line in head.lines() {
        let Ok(obj) = serde_json::from_str::<Value>(line) else { continue };
        if let Some((mid, mcwd, mmodel, mstarted, msource)) = parse_meta(&obj) {
            id = mid;
            cwd = mcwd;
            model = mmodel;
            started_at = mstarted;
            source = msource;
            continue;
        }
        // The first user prompt can sit beyond the tail window in long rollouts; read it
        // from the head window too so the fleet list has a real title immediately.
        let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = obj.get("payload").unwrap_or(&Value::Null);
        match ty {
            "event_msg" if payload.get("type").and_then(|v| v.as_str()) == Some("item_completed") => {
                let Some(item) = payload.get("item") else { continue };
                match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "UserMessage" if title.is_empty() => {
                        let text = item_text(item.get("content").unwrap_or(&Value::Null));
                        if !text.trim().is_empty() {
                            title = title_from_text(&text, 80);
                            preview = truncate_chars(&collapse_ws(&text), 240);
                        }
                    }
                    "AgentMessage" if last_assistant.is_empty() => {
                        let text = item_text(item.get("content").unwrap_or(&Value::Null));
                        if !text.trim().is_empty() {
                            last_assistant = truncate_chars(&collapse_ws(&text), 240);
                        }
                    }
                    _ => {}
                }
            }
            "response_item" if payload.get("type").and_then(|v| v.as_str()) == Some("message") => {
                let role = payload.get("role").and_then(|v| v.as_str()).unwrap_or("");
                let text = item_text(payload.get("content").unwrap_or(&Value::Null));
                if role == "user" && title.is_empty() && !text.trim().is_empty() {
                    title = title_from_text(&text, 80);
                    preview = truncate_chars(&collapse_ws(&text), 240);
                } else if role == "assistant" && last_assistant.is_empty() && !text.trim().is_empty() {
                    last_assistant = truncate_chars(&collapse_ws(&text), 240);
                }
            }
            _ => {}
        }
        if !id.is_empty() && !title.is_empty() && !last_assistant.is_empty() {
            break;
        }
    }
    if id.is_empty() {
        // Fallback: the UUID at the end of `rollout-YYYY-MM-DDTHH-MM-SS-<uuid>.jsonl`.
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if stem.len() >= 36 {
            id = stem[stem.len() - 36..].to_string();
        } else {
            id = stem.to_string();
        }
    }
    let mut updated_at = crate::util::mtime_secs(path);
    let mut turn_open = false;
    if let Ok((tail, _)) = parse_jsonl_tail(path, DISCOVERY_TAIL_BYTES) {
        for obj in &tail {
            let ts = obj.get("timestamp").and_then(parse_epoch_value);
            if let Some(ts) = ts {
                updated_at = updated_at.max(ts);
            }
            let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let payload = obj.get("payload").unwrap_or(&Value::Null);
            match ty {
                "turn_context" => {
                    if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                        model = Some(m.to_string());
                    }
                }
                "event_msg" => match payload.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "task_started" => turn_open = true,
                    "task_complete" | "turn_aborted" => turn_open = false,
                    "item_completed" => {
                        let Some(item) = payload.get("item") else { continue };
                        match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                            "UserMessage" => {
                                let text = item_text(item.get("content").unwrap_or(&Value::Null));
                                if title.is_empty() && !text.trim().is_empty() {
                                    title = title_from_text(&text, 80);
                                    preview = truncate_chars(&collapse_ws(&text), 240);
                                }
                            }
                            "AgentMessage" => {
                                let text = item_text(item.get("content").unwrap_or(&Value::Null));
                                if !text.trim().is_empty() {
                                    last_assistant = truncate_chars(&collapse_ws(&text), 240);
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                },
                "response_item" => {
                    let pty = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if pty == "message" {
                        let role = payload.get("role").and_then(|v| v.as_str()).unwrap_or("");
                        let text = item_text(payload.get("content").unwrap_or(&Value::Null));
                        if role == "user" && title.is_empty() && !text.trim().is_empty() {
                            title = title_from_text(&text, 80);
                            preview = truncate_chars(&collapse_ws(&text), 240);
                        } else if role == "assistant" && !text.trim().is_empty() {
                            last_assistant = truncate_chars(&collapse_ws(&text), 240);
                            turn_open = false;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Some(CodexThreadInfo { id, cwd, title, preview, last_assistant, model, source, updated_at, started_at, turn_open, path: Some(path.to_path_buf()) })
}

/// Find a rollout path by thread id under the Codex sessions home.
pub fn find_rollout_path(paths: &AgentPaths, thread_id: &str) -> Option<PathBuf> {
    let mut files = Vec::new();
    collect_jsonl(&paths.codex_sessions_dir(), 6, &mut files);
    collect_jsonl(&paths.codex_archived_dir(), 2, &mut files);
    let suffix = format!("{thread_id}.jsonl");
    files.into_iter().find(|p| p.file_name().and_then(|s| s.to_str()).map(|n| n.ends_with(&suffix)).unwrap_or(false))
}

#[derive(Debug, Clone, PartialEq)]
pub enum RpcReply {
    Result(Value),
    Error(String),
}

/// Long-lived `codex app-server` child with a reader thread and a buffered inbox.
pub struct CodexRuntime {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
    inbox: VecDeque<Value>,
    next_id: u64,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    pub codex_home: Option<String>,
    /// Set when Tea had to start Codex with an isolated `CODEX_HOME` (without stale
    /// ChatGPT credentials) after the real home failed to load its cloud config bundle.
    pub home_override: Option<PathBuf>,
    pub initialized: bool,
}

pub fn needs_isolated_home(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("cloud config") || e.contains("config bundle") || e.contains("configuration server") || e.contains("config_server")
}

/// Copy only `config.toml` into Tea's isolated Codex home; deliberately no `auth.json`
/// (stale ChatGPT tokens make Codex block on an unreachable cloud-config fetch).
fn prepare_isolated_codex_home(source: &Path, target: &Path) -> Result<(), String> {
    std::fs::create_dir_all(target).map_err(|e| format!("create {}: {e}", target.display()))?;
    let src = source.join("config.toml");
    if src.is_file() {
        let bytes = std::fs::read(&src).map_err(|e| format!("read {}: {e}", src.display()))?;
        let dst = target.join("config.toml");
        tea_config::write_private_atomic(&dst, &bytes).map_err(|e| format!("write {}: {e}", dst.display()))?;
    }
    Ok(())
}

/// Extract the top-level `model_provider = "name"` value from Codex `config.toml` text.
///
/// Minimal line-based parse: only keys before the first `[table]` header are top-level
/// (TOML root keys precede tables); blank lines, comments and other keys are skipped.
/// Returns `None` when the key is absent, empty, malformed, or not a plain provider
/// key (`[A-Za-z0-9_-]+`), because Codex splits the `-c` dotted override path on `.`.
/// Only this one field is extracted; the config text is never logged.
pub fn codex_model_provider_name(config_toml: &str) -> Option<String> {
    let config_toml = config_toml.strip_prefix('\u{feff}').unwrap_or(config_toml);
    for raw in config_toml.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            break; // first table header: everything after belongs to a table, not the root
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        if key.trim() != "model_provider" {
            continue;
        }
        let name = parse_toml_string_value(value)?;
        let safe = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        return safe.then_some(name);
    }
    None
}

/// Parse a single-line TOML string value: `"basic"` (with `\` escapes), `'literal'`,
/// or a bare word. Stops at a trailing `#` comment; `None` for unterminated quotes.
fn parse_toml_string_value(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => out.push(chars.next()?),
                '"' => return Some(out),
                other => out.push(other),
            }
        }
        return None;
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let end = rest.find('\'')?;
        return Some(rest[..end].to_string());
    }
    let bare: String = raw.chars().take_while(|c| !c.is_whitespace() && *c != '#').collect();
    (!bare.is_empty()).then_some(bare)
}

fn escape_toml_basic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Build the argv for spawning `codex app-server`.
///
/// When `capture_url` is set (non-empty after trimming), the active provider's
/// `base_url` is overridden through Codex's global `-c key=value` flag placed before
/// the subcommand:
///
/// ```text
/// ["-c", "model_providers.<provider>.base_url=\"<url>\"", ...base_args]
/// ```
///
/// Verified against the Codex CLI source (`codex-rs`): `-c`/`--config` is declared
/// `global = true` with `ArgAction::Append`, so clap accepts it before `app-server`;
/// its value is parsed as TOML first (the quoted URL is therefore a TOML string);
/// keys are dotted paths split on `.` and merged as the highest-precedence config
/// layer; and `model_providers.*.base_url` is part of the accepted override-key
/// vocabulary used by `app-server`'s startup validation. The provider name comes from
/// top-level `model_provider` in `config_toml` (default `"openai"`; profiles and
/// per-project config are intentionally not parsed). Without a capture URL the base
/// args are returned unchanged (`["app-server"]`).
pub fn codex_capture_args(capture_url: Option<&str>, config_toml: Option<&str>, base_args: &[String]) -> Vec<String> {
    let Some(url) = capture_url.map(str::trim).filter(|u| !u.is_empty()) else {
        return base_args.to_vec();
    };
    let provider = config_toml.and_then(codex_model_provider_name).unwrap_or_else(|| "openai".to_string());
    let mut args = Vec::with_capacity(base_args.len() + 2);
    args.push("-c".to_string());
    args.push(format!("model_providers.{provider}.base_url=\"{}\"", escape_toml_basic(url)));
    args.extend(base_args.iter().cloned());
    args
}

/// Codex home whose `config.toml` describes the child being launched: an explicit
/// `CODEX_HOME` in `envs` (Tea's isolated home) wins, otherwise the paths' `codex_home`
/// (already resolved from `TEA_CODEX_HOME` / `CODEX_HOME` / `<home>/.codex`).
fn codex_config_home(paths: &AgentPaths, envs: &[(&str, &str)]) -> PathBuf {
    envs.iter().rev().find(|(k, v)| *k == "CODEX_HOME" && !v.trim().is_empty()).map(|(_, v)| PathBuf::from(*v)).unwrap_or_else(|| paths.codex_home.clone())
}

/// Read the Codex `config.toml` text for a spawn, if present and readable. Only the
/// provider name is extracted from it; the text is never logged.
fn codex_config_toml(paths: &AgentPaths, envs: &[(&str, &str)]) -> Option<String> {
    std::fs::read_to_string(codex_config_home(paths, envs).join("config.toml")).ok()
}

impl CodexRuntime {
    pub fn spawn(paths: &AgentPaths, cwd: Option<&Path>) -> Result<Self, String> {
        match Self::spawn_with_env(paths, cwd, &[]) {
            Ok(rt) => Ok(rt),
            Err(first) if needs_isolated_home(&first) => Self::spawn_isolated(paths, cwd).map_err(|e| format!("{e} (after cloud-config failure: {first})")),
            Err(e) => Err(e),
        }
    }

    /// Spawn with an isolated Tea-managed `CODEX_HOME` (`<tea_home>/codex-home`) that
    /// contains only a copy of `config.toml` and no stale ChatGPT credentials. Used when
    /// the real home blocks on an unreachable cloud-config bundle.
    pub fn spawn_isolated(paths: &AgentPaths, cwd: Option<&Path>) -> Result<Self, String> {
        let isolated = paths.tea_home.join("codex-home");
        prepare_isolated_codex_home(&paths.codex_home, &isolated)?;
        let iso = isolated.to_string_lossy().to_string();
        let mut rt =
            Self::spawn_with_env(paths, cwd, &[("CODEX_HOME", iso.as_str())]).map_err(|e| format!("{e} (isolated CODEX_HOME at {})", isolated.display()))?;
        rt.home_override = Some(isolated);
        Ok(rt)
    }

    fn spawn_with_env(paths: &AgentPaths, cwd: Option<&Path>, envs: &[(&str, &str)]) -> Result<Self, String> {
        let bin = resolve_bin(paths.codex_bin.as_deref(), "codex").map_err(|e| format!("{e}. Install Codex CLI or set TEA_CODEX_BIN."))?;
        let base_args = vec!["app-server".to_string()];
        let capture_url = env_non_empty(CAPTURE_CODEX_BASE_URL_ENV);
        // Only read config.toml when capture is active; `envs` may override CODEX_HOME
        // (isolated home) and is still passed through to the child untouched.
        let config_toml = capture_url.as_ref().and_then(|_| codex_config_toml(paths, envs));
        let args = codex_capture_args(capture_url.as_deref(), config_toml.as_deref(), &base_args);
        let mut child = spawn_long_lived(&bin, &args, cwd, envs)?;
        let stdin = child.stdin.take().ok_or_else(|| "codex app-server stdin unavailable".to_string())?;
        let stdout = child.stdout.take().ok_or_else(|| "codex app-server stdout unavailable".to_string())?;
        let stderr = child.stderr.take().ok_or_else(|| "codex app-server stderr unavailable".to_string())?;
        let (tx, rx) = mpsc::channel::<Value>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(line) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        {
            let tail = stderr_tail.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if let Ok(mut t) = tail.lock() {
                        t.push_back(truncate_chars(&crate::util::strip_ansi(&line), 300));
                        while t.len() > 20 {
                            t.pop_front();
                        }
                    }
                }
            });
        }
        let mut rt =
            Self { child, stdin: Some(stdin), rx, inbox: VecDeque::new(), next_id: 1, stderr_tail, codex_home: None, home_override: None, initialized: false };
        let init = rt.request(
            "initialize",
            json!({
                "clientInfo": {"name": "tea", "title": "Tea", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi": true}
            }),
            INIT_TIMEOUT,
        )?;
        rt.codex_home = init.get("codexHome").and_then(|v| v.as_str()).map(str::to_string);
        rt.notify("initialized", None)?;
        rt.initialized = true;
        Ok(rt)
    }

    fn send_value(&mut self, value: &Value) -> Result<(), String> {
        let stdin = self.stdin.as_mut().ok_or_else(|| "codex app-server stdin closed".to_string())?;
        let mut line = serde_json::to_string(value).map_err(|e| format!("encode codex request: {e}"))?;
        line.push('\n');
        stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).map_err(|e| format!("write to codex app-server failed: {e}"))
    }

    pub fn notify(&mut self, method: &str, params: Option<Value>) -> Result<(), String> {
        let mut obj = json!({"jsonrpc": "2.0", "method": method});
        if let Some(p) = params {
            obj["params"] = p;
        }
        self.send_value(&obj)
    }

    /// Answer a server-initiated JSON-RPC request.
    pub fn respond(&mut self, raw_id: &Value, result: Value) -> Result<(), String> {
        self.send_value(&json!({"jsonrpc": "2.0", "id": raw_id, "result": result}))
    }

    pub fn respond_error(&mut self, raw_id: &Value, code: i64, message: &str) -> Result<(), String> {
        self.send_value(&json!({"jsonrpc": "2.0", "id": raw_id, "error": {"code": code, "message": message}}))
    }

    /// Send a request and wait for its response. Unsolicited notifications and server
    /// requests seen while waiting are buffered in `inbox` for [`CodexRuntime::poll`].
    pub fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send_value(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(format!("codex app-server `{method}` timed out after {}s {}", timeout.as_secs(), self.stderr_hint()));
            }
            let remaining = deadline.saturating_duration_since(now);
            match self.rx.recv_timeout(remaining) {
                Ok(v) => {
                    let is_response = v.get("id").and_then(|x| x.as_u64()) == Some(id) && v.get("method").is_none();
                    if is_response {
                        if let Some(err) = v.get("error") {
                            let msg = err.get("message").and_then(|m| m.as_str()).map(str::to_string).unwrap_or_else(|| err.to_string());
                            let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
                            return Err(format!("codex `{method}` error {code}: {msg}"));
                        }
                        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                    }
                    self.inbox.push_back(v);
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("codex app-server `{method}` timed out after {}s {}", timeout.as_secs(), self.stderr_hint()));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!("codex app-server closed while waiting for `{method}` {}", self.stderr_hint()));
                }
            }
        }
    }

    fn stderr_hint(&self) -> String {
        let tail = self.stderr_tail.lock().map(|t| t.iter().rev().find(|l| !l.trim().is_empty()).cloned()).unwrap_or(None);
        match tail {
            Some(line) => format!("(stderr: {line})"),
            None => String::new(),
        }
    }

    /// Drain buffered + newly arrived notifications and server requests without blocking.
    pub fn poll(&mut self) -> Vec<Value> {
        let mut out: Vec<Value> = self.inbox.drain(..).collect();
        while let Ok(v) = self.rx.try_recv() {
            out.push(v);
        }
        out
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn shutdown(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for CodexRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Turn a server approval request into the payload shown in Tea's UI.
pub fn approval_from_request(key: &str, request: &Value) -> Option<PendingApproval> {
    let method = request.get("method").and_then(|v| v.as_str())?;
    let id = request.get("id")?;
    let request_id = id.as_str().map(str::to_string).unwrap_or_else(|| id.to_string());
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "item/commandExecution/requestApproval" => {
            let command = params.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let cwd = params.get("cwd").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let reason = params.get("reason").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let detail = [command, if cwd.is_empty() { String::new() } else { format!("cwd: {cwd}") }, reason]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            Some(PendingApproval { key: key.to_string(), request_id, method: method.to_string(), title: "Run command".into(), detail: detail.clone() })
        }
        "item/fileChange/requestApproval" => {
            let reason = params.get("reason").and_then(|v| v.as_str()).unwrap_or("").to_string();
            Some(PendingApproval { key: key.to_string(), request_id, method: method.to_string(), title: "Apply file changes".into(), detail: reason })
        }
        "item/tool/requestUserInput" | "mcpServer/elicitation/request" => {
            let detail = truncate_chars(&params.to_string(), 800);
            Some(PendingApproval { key: key.to_string(), request_id, method: method.to_string(), title: "Agent needs input".into(), detail })
        }
        _ => None,
    }
}

/// Build the JSON-RPC result for an approval decision. Unknown decisions default to decline.
pub fn approval_response_value(method: &str, decision: &str) -> Value {
    let decision = match decision.trim().to_ascii_lowercase().as_str() {
        "accept" | "approve" | "allow" | "allow_once" | "yes" => "accept",
        "acceptforsession" | "allow_session" | "always" => "acceptForSession",
        "cancel" | "abort" => "cancel",
        _ => "decline",
    };
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => json!({"decision": decision}),
        "item/tool/requestUserInput" | "mcpServer/elicitation/request" => {
            json!({"action": if decision == "decline" { "decline" } else { "accept" }, "content": {}})
        }
        _ => json!({"decision": decision}),
    }
}

/// Headless helpers used by the hub after `thread/resume`/`thread/fork` etc.
pub fn thread_from_result(result: &Value) -> Option<(String, Option<String>, Option<PathBuf>)> {
    let t = result.get("thread")?;
    let id = t.get("id").and_then(|v| v.as_str())?.to_string();
    let cwd = t.get("cwd").and_then(|v| v.as_str()).map(str::to_string);
    let path = t.get("path").and_then(|v| v.as_str()).map(clean_path);
    Some((id, cwd, path))
}

/// Domains of runtime state: one per thread loaded in this client sequence.
#[derive(Debug, Clone, Default)]
pub struct RuntimeThread {
    pub id: String,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub path: Option<PathBuf>,
    pub active_turn: Option<String>,
    pub owned: bool,
    pub started_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub last_error: Option<String>,
}

pub type RuntimeThreads = HashMap<String, RuntimeThread>;

/// Convert a Codex `thread/list`-shaped JSON thread into metadata (used by tests and CLI).
pub fn info_from_thread_json(thread: &Value) -> Option<CodexThreadInfo> {
    let id = thread.get("id").and_then(|v| v.as_str())?.to_string();
    let cwd = thread.get("cwd").and_then(|v| v.as_str()).map(str::to_string);
    let title = thread.get("name").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_default();
    let preview = thread.get("preview").and_then(|v| v.as_str()).map(|s| truncate_chars(&collapse_ws(s), 240)).unwrap_or_default();
    let model = thread.get("model").and_then(|v| v.as_str()).map(str::to_string);
    let source = thread.get("source").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_else(|| "codex".into());
    let updated_at = thread.get("updatedAt").and_then(parse_epoch_value).or_else(|| thread.get("recencyAt").and_then(parse_epoch_value)).unwrap_or(0);
    let started_at = thread.get("createdAt").and_then(parse_epoch_value);
    let path = thread.get("path").and_then(|v| v.as_str()).map(clean_path);
    Some(CodexThreadInfo { id, cwd, title, preview, last_assistant: String::new(), model, source, updated_at, started_at, turn_open: false, path })
}

/// Try to get the title / cwd for a thread from the local rollout (after thread/start etc.).
pub fn info_for_thread(paths: &AgentPaths, thread_id: &str) -> Option<CodexThreadInfo> {
    find_rollout_path(paths, thread_id).and_then(|p| scan_rollout_file(&p))
}

/// Compute a rollout's status the way the hub does: active only when the rollout ends in an
/// open turn and is fresh enough that another process is plausibly still working.
pub fn rollout_status(info: &CodexThreadInfo, now: i64) -> crate::types::AgentStatus {
    if info.turn_open && now.saturating_sub(info.updated_at) <= 1800 {
        crate::types::AgentStatus::Working
    } else if info.turn_open {
        crate::types::AgentStatus::Unknown
    } else {
        crate::types::AgentStatus::Offline
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tea-agents-codex-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_jsonl(path: &Path, lines: &[Value]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let body = lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
        std::fs::write(path, body + "\n").unwrap();
    }

    #[test]
    fn rollout_scan_reads_meta_and_tracks_turn_state() {
        let root = tmp("scan");
        let path = root.join("sessions").join("2026").join("12").join("29").join("rollout-2026-12-29T03-00-00-01111111-2222-7333-8444-555555555555.jsonl");
        let id = "01111111-2222-7333-8444-555555555555";
        write_jsonl(
            &path,
            &[
                json!({"timestamp":"2026-12-29T03:00:00Z","type":"session_meta","payload":{"id":id,"cwd":"D:\\ws","timestamp":"2026-12-29T03:00:00Z","source":"vscode","originator":"codex-tui"}}),
                json!({"timestamp":"2026-12-29T03:00:01Z","type":"turn_context","payload":{"model":"deepseek-flash"}}),
                json!({"timestamp":"2026-12-29T03:00:01Z","type":"event_msg","payload":{"type":"task_started"}}),
                json!({"timestamp":"2026-12-29T03:00:02Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","id":"u1","content":[{"type":"text","text":"Fix the tests"}]}}}),
                json!({"timestamp":"2026-12-29T03:00:03Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","id":"a1","content":[{"type":"text","text":"I am on it"}]}}}),
            ],
        );
        let info = scan_rollout_file(&path).unwrap();
        assert_eq!(info.id, id);
        assert_eq!(info.cwd.as_deref(), Some("D:\\ws"));
        assert_eq!(info.title, "Fix the tests");
        assert_eq!(info.last_assistant, "I am on it");
        assert_eq!(info.model.as_deref(), Some("deepseek-flash"));
        assert!(info.turn_open);
        assert_eq!(rollout_status(&info, info.updated_at + 5), crate::types::AgentStatus::Working);
        assert_eq!(rollout_status(&info, info.updated_at + 4000), crate::types::AgentStatus::Unknown);
    }

    #[test]
    fn rollout_timeline_maps_items_and_ignores_raw_duplicates() {
        let root = tmp("timeline");
        let path = root.join("rollout.jsonl");
        write_jsonl(
            &path,
            &[
                json!({"timestamp":"2026-12-29T03:00:00Z","type":"session_meta","payload":{"id":"t1","cwd":"D:/ws"}}),
                json!({"timestamp":"2026-12-29T03:00:01Z","type":"event_msg","payload":{"type":"task_started"}}),
                json!({"timestamp":"2026-12-29T03:00:02Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","id":"u1","content":[{"type":"text","text":"Fix bug"}]}}}),
                json!({"timestamp":"2026-12-29T03:00:03Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"text","text":"raw duplicate"}]}}),
                json!({"timestamp":"2026-12-29T03:00:04Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"Reasoning","id":"r1","summary_text":["need to check tests"]}}}),
                json!({"timestamp":"2026-12-29T03:00:05Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","id":"c1","command":["cargo","test"],"status":"completed","aggregated_output":"3 passed","exit_code":0}}}),
                json!({"timestamp":"2026-12-29T03:00:06Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"FileChange","id":"f1","status":"completed","changes":{"src/lib.rs":{"type":"update","diff":"@@ +1 -1 @@"}}}}}),
                json!({"timestamp":"2026-12-29T03:00:07Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","id":"a1","content":[{"type":"text","text":"All tests pass."}],"phase":"final"}}}),
                json!({"timestamp":"2026-12-29T03:00:08Z","type":"event_msg","payload":{"type":"task_complete"}}),
            ],
        );
        let tl = read_codex_timeline("codex:t1", &path, 50);
        let kinds: Vec<_> = tl.events.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                AgentEventKind::User,
                AgentEventKind::Reasoning,
                AgentEventKind::ToolCall,
                AgentEventKind::ToolCall,
                AgentEventKind::Assistant,
                AgentEventKind::Notice
            ]
        );
        assert!(!tl.events.iter().any(|e| e.text.contains("raw duplicate")));
        assert_eq!(tl.events[2].title.as_deref(), Some("Shell · completed"));
        assert_eq!(tl.events[2].text, "cargo test");
        assert!(tl.events[2].detail.as_deref().unwrap_or("").contains("3 passed"));
        assert!(tl.events[3].text.contains("src/lib.rs"));
        assert!(!tl.turn_open);
        assert_eq!(tl.events[4].text, "All tests pass.");
    }

    #[test]
    fn approval_helpers_cover_command_and_file_requests() {
        let req = json!({"id": 7, "method": "item/commandExecution/requestApproval", "params": {"command": "rm -rf build", "cwd": "D:/ws", "reason": "clean"}});
        let a = approval_from_request("codex:t1", &req).unwrap();
        assert_eq!(a.request_id, "7");
        assert!(a.detail.contains("rm -rf build"));
        assert_eq!(approval_response_value(&a.method, "approve"), json!({"decision": "accept"}));
        assert_eq!(approval_response_value(&a.method, "nope"), json!({"decision": "decline"}));
        let f = approval_from_request("codex:t1", &json!({"id": "abc", "method": "item/fileChange/requestApproval", "params": {"reason": "write"}})).unwrap();
        assert_eq!(f.request_id, "abc");
        assert_eq!(approval_response_value(&f.method, "deny"), json!({"decision": "decline"}));
    }

    #[test]
    fn clean_path_strips_verbatim_prefix() {
        assert_eq!(clean_path(r"\\?\C:\Users\me\.codex\sessions\x.jsonl"), PathBuf::from(r"C:\Users\me\.codex\sessions\x.jsonl"));
        assert_eq!(clean_path("/tmp/a.jsonl"), PathBuf::from("/tmp/a.jsonl"));
    }

    #[test]
    fn codex_model_provider_name_parses_only_top_level_key() {
        assert_eq!(
            codex_model_provider_name("model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://example.invalid\"\n").as_deref(),
            Some("custom")
        );
        assert_eq!(codex_model_provider_name("# comment\nmodel = \"gpt-5\"\nmodel_provider = 'literal' # trailing\n").as_deref(), Some("literal"));
        assert_eq!(codex_model_provider_name("model_provider = \"my-provider_2\"").as_deref(), Some("my-provider_2"));
        assert_eq!(codex_model_provider_name("\u{feff}model_provider = \"bom\"\n").as_deref(), Some("bom"));
        // Table headers end the root table: a profile's model_provider is not top-level.
        assert_eq!(codex_model_provider_name("[profiles.work]\nmodel_provider = \"custom\"\n"), None);
        assert_eq!(codex_model_provider_name("model_provider = \"\"\n"), None);
        assert_eq!(codex_model_provider_name("model_provider = \"has.dot\"\n"), None);
        assert_eq!(codex_model_provider_name("model_provider = \"unterminated\n"), None);
        assert_eq!(codex_model_provider_name(""), None);
    }

    #[test]
    fn codex_capture_args_override_configured_provider_base_url() {
        let base = vec!["app-server".to_string()];
        let config = "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://example.invalid/v1\"\n";
        let args = codex_capture_args(Some("http://127.0.0.1:9999/a/codex"), Some(config), &base);
        assert_eq!(args, vec!["-c", "model_providers.custom.base_url=\"http://127.0.0.1:9999/a/codex\"", "app-server"]);
    }

    #[test]
    fn codex_capture_args_default_to_openai_when_config_missing() {
        let base = vec!["app-server".to_string()];
        let expected = vec!["-c", "model_providers.openai.base_url=\"http://127.0.0.1:9999/a/codex\"", "app-server"];
        assert_eq!(codex_capture_args(Some("http://127.0.0.1:9999/a/codex"), None, &base), expected);
        assert_eq!(codex_capture_args(Some("http://127.0.0.1:9999/a/codex"), Some("model = \"gpt-5\"\n"), &base), expected);
        // A non-plain provider name falls back to the default rather than emitting a bad dotted key.
        assert_eq!(codex_capture_args(Some("http://127.0.0.1:9999/a/codex"), Some("model_provider = \"a.b\"\n"), &base), expected);
    }

    #[test]
    fn codex_capture_args_empty_url_leaves_args_unchanged() {
        let base = vec!["app-server".to_string()];
        let config = "model_provider = \"custom\"\n";
        for url in [None, Some(""), Some("   ")] {
            assert_eq!(codex_capture_args(url, Some(config), &base), base);
            assert_eq!(codex_capture_args(url, Some(config), &[] as &[String]), Vec::<String>::new());
        }
    }

    #[test]
    fn codex_capture_args_escape_toml_string() {
        let args = codex_capture_args(Some("http://127.0.0.1:1/a\"b"), None, &["app-server".to_string()]);
        assert_eq!(args[1], "model_providers.openai.base_url=\"http://127.0.0.1:1/a\\\"b\"");
    }

    #[test]
    fn codex_config_home_prefers_isolated_envs_and_keeps_envs_intact() {
        let root = tmp("capture-home");
        let paths = AgentPaths::for_root(&root);
        std::fs::create_dir_all(&paths.codex_home).unwrap();
        std::fs::write(paths.codex_home.join("config.toml"), "model_provider = \"custom\"\n").unwrap();
        let isolated = paths.tea_home.join("codex-home");
        std::fs::create_dir_all(&isolated).unwrap();
        std::fs::write(isolated.join("config.toml"), "model_provider = \"isolated_provider\"\n").unwrap();

        // Isolated spawn: explicit CODEX_HOME (from spawn_isolated) wins, and the env
        // overlay passed to the child is preserved verbatim.
        let iso_str = isolated.to_string_lossy().to_string();
        let envs: Vec<(&str, &str)> = vec![("CODEX_HOME", iso_str.as_str()), ("OTHER", "1")];
        assert_eq!(codex_config_home(&paths, &envs), isolated);
        let config = codex_config_toml(&paths, &envs).unwrap();
        let args = codex_capture_args(Some("http://127.0.0.1:9999/a/codex"), Some(config.as_str()), &["app-server".to_string()]);
        assert_eq!(args[1], "model_providers.isolated_provider.base_url=\"http://127.0.0.1:9999/a/codex\"");
        assert_eq!(envs, vec![("CODEX_HOME", iso_str.as_str()), ("OTHER", "1")]);

        // Normal spawn: no env override -> paths.codex_home.
        assert_eq!(codex_config_home(&paths, &[]), paths.codex_home);
        let config = codex_config_toml(&paths, &[]).unwrap();
        assert_eq!(codex_model_provider_name(&config).as_deref(), Some("custom"));

        // Missing config.toml -> None, provider defaults to openai.
        let missing = AgentPaths::for_root(&root.join("missing"));
        assert_eq!(codex_config_toml(&missing, &[]), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
