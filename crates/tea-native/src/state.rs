//! Chat / session state for the native UI: folds JSONL RPC records and session events
//! into a timeline of items (user prompts, assistant turns, tool cards, notices),
//! following the same rules as the agent kernel's event log.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const MAX_EVENTS: usize = 5000;
pub const MAX_ITEMS: usize = 2000;
pub const MAX_LOG: usize = 500;
pub const MAX_STREAM_CHARS: usize = 400_000;
pub const MAX_TASK_STREAM_CHARS: usize = 120_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Connection {
    Disconnected,
    Starting,
    Connected,
    Exited,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub requests: u64,
}

#[derive(Clone, Debug, Default)]
pub struct StreamBuf {
    pub text: String,
    pub reasoning: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoticeLevel {
    Info,
    Success,
    Warn,
    Error,
}

/// Image attachment reference shown in a user timeline item (from `turn/started.images`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserImage {
    pub path: String,
    pub media_type: String,
}

#[derive(Clone, Debug)]
// Sequence/time/stop metadata is retained for replay-sensitive timeline
// inspection even where the compact renderer currently shows only text.
#[allow(dead_code)]
pub enum Item {
    User { seq: u64, text: String, ts: Option<String>, images: Vec<UserImage> },
    Assistant { seq: u64, text: String, reasoning: String, usage: Option<Value>, stop_reason: Option<String>, elapsed_ms: u64 },
    Tool { call_id: String, name: String, args: Value, status: String, preview: String, exit_code: Option<i64>, duration_ms: u64, seq: u64, result_seq: u64 },
    Notice { seq: u64, level: NoticeLevel, title: String, detail: String },
}

#[derive(Clone, Debug)]
pub struct ApprovalRequest {
    pub id: String,
    pub call_id: String,
    pub tool: String,
    pub action: String,
    pub resource: String,
    pub reason: String,
    pub preview: String,
    pub rememberable: bool,
    pub task_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub goal: String,
    pub done_criteria: Vec<String>,
    pub steps: Vec<String>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)] // child event sequence is useful when diagnosing resumed runs
pub struct SubEvent {
    pub seq: u64,
    pub kind: String,
    pub summary: String,
}

#[derive(Clone, Debug, Default)]
pub struct Subagent {
    pub call_id: String,
    pub task: String,
    pub model: String,
    pub status: String,
    pub outcome: String,
    pub steps: u64,
    pub duration_ms: u64,
    /// Subagent ran with a read-only tool registry (`subagent/started.read_only`).
    pub read_only: bool,
    /// Token totals from `subagent/ended` (for cost / speed footnotes).
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub requests: u64,
    pub events: Vec<SubEvent>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)] // LSP source is retained for future problem grouping/filtering
pub struct Problem {
    pub file: String,
    pub line: u64,
    pub character: u64,
    pub severity: String,
    pub message: String,
    pub code: Option<String>,
    pub source: Option<String>,
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub stream: String,
    pub line: String,
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub id: u64,
    pub level: String,
    pub text: String,
    pub at: std::time::Instant,
}

#[derive(Clone, Debug, Default)]
pub struct OrchState {
    pub items: Vec<Value>,
    pub tasks: Vec<Value>,
    pub streams: HashMap<String, String>,
}

fn jstr(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn jnum(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)).unwrap_or(0)
}

fn jnum_opt(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_u64().map(|u| u as i64))
}

fn str_array(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn upsert_task(orch: &mut OrchState, task: &Value) {
    let Some(id) = task.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) else { return };
    let status = jstr(task.get("status").unwrap_or(&Value::Null));
    let terminal = matches!(status.as_str(), "done" | "failed" | "cancelled" | "paused");
    if let Some(slot) = orch.tasks.iter_mut().find(|t| t.get("id").and_then(|v| v.as_str()) == Some(id)) {
        let prev_status = jstr(slot.get("status").unwrap_or(&Value::Null));
        *slot = task.clone();
        if terminal || (status == "running" && prev_status != "running" && prev_status != "waiting_approval") {
            orch.streams.remove(id);
        }
    } else {
        orch.tasks.push(task.clone());
    }
}

pub struct ChatState {
    pub connection: Connection,
    pub session: Option<Value>,
    pub session_id: Option<String>,
    pub workspace: String,
    pub provider_name: String,
    pub model_name: String,
    pub policy_mode: String,
    /// Session-persistent untrusted-content gate (derived from the event log).
    pub tainted: bool,
    pub taint_reason: Option<String>,
    pub busy: bool,
    pub step: u64,
    pub items: Vec<Item>,
    pub events: Vec<Value>,
    pub event_seqs: HashSet<u64>,
    pub last_seq: u64,
    /// Event seq of the latest `turn/started` (gives each turn's stream a unique UI id).
    pub turn_seq: u64,
    /// True when the hydrated timeline is only the newest window of a longer
    /// session (older events exist on the sidecar and can be paged in with
    /// `get_events` + `before_seq`). Drives the "older events omitted" strip.
    pub has_older: bool,
    pub stream: HashMap<String, StreamBuf>,
    pub pending_approvals: Vec<ApprovalRequest>,
    pub approval_history: Vec<Value>,
    pub plan: Option<Plan>,
    pub verify: Option<Value>,
    pub usage: Usage,
    pub context: Option<Value>,
    pub subagents: Vec<Subagent>,
    pub outcome: Option<Value>,
    pub tool_names: HashMap<String, String>,
    pub problems: Vec<Problem>,
    pub problem_info: Option<Value>,
    pub problem_unavailable: Option<String>,
    pub log: Vec<LogEntry>,
    pub orch: OrchState,
    pub toasts: Vec<Toast>,
    toast_seq: u64,
    /// Wall-clock instant of the last timeline item (for per-answer elapsed time).
    last_item_at: Option<std::time::Instant>,
}

impl Default for ChatState {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatState {
    pub fn new() -> Self {
        Self {
            connection: Connection::Disconnected,
            session: None,
            session_id: None,
            workspace: String::new(),
            provider_name: String::new(),
            model_name: String::new(),
            policy_mode: String::new(),
            tainted: false,
            taint_reason: None,
            busy: false,
            step: 0,
            items: Vec::new(),
            events: Vec::new(),
            event_seqs: HashSet::new(),
            last_seq: 0,
            turn_seq: 0,
            has_older: false,
            stream: HashMap::new(),
            pending_approvals: Vec::new(),
            approval_history: Vec::new(),
            plan: None,
            verify: None,
            usage: Usage::default(),
            context: None,
            subagents: Vec::new(),
            outcome: None,
            tool_names: HashMap::new(),
            problems: Vec::new(),
            problem_info: None,
            problem_unavailable: None,
            log: Vec::new(),
            orch: OrchState::default(),
            toasts: Vec::new(),
            toast_seq: 0,
            last_item_at: None,
        }
    }

    pub fn toast(&mut self, level: &str, text: impl Into<String>) {
        self.toast_seq += 1;
        let id = self.toast_seq;
        self.toasts.push(Toast { id, level: level.to_string(), text: text.into(), at: std::time::Instant::now() });
        if self.toasts.len() > 5 {
            let cut = self.toasts.len() - 5;
            self.toasts.drain(..cut);
        }
    }

    pub fn dismiss_toast(&mut self, id: u64) {
        self.toasts.retain(|t| t.id != id);
    }

    pub fn is_busy(&self) -> bool {
        self.busy || self.session.as_ref().and_then(|s| s.get("active_turn")).and_then(|v| v.as_bool()).unwrap_or(false)
    }

    fn push_item(&mut self, item: Item) {
        self.items.push(item);
        if self.items.len() > MAX_ITEMS {
            let cut = self.items.len() - MAX_ITEMS;
            self.items.drain(..cut);
        }
    }

    fn push_notice(&mut self, seq: u64, level: NoticeLevel, title: &str, detail: impl Into<String>) {
        self.push_item(Item::Notice { seq, level, title: title.to_string(), detail: detail.into() });
    }

    /// Clear the timeline but keep connection / workspace / provider metadata.
    pub fn reset_timeline(&mut self) {
        let conn = self.connection;
        let workspace = std::mem::take(&mut self.workspace);
        let provider = std::mem::take(&mut self.provider_name);
        let model = std::mem::take(&mut self.model_name);
        let policy = std::mem::take(&mut self.policy_mode);
        let log = std::mem::take(&mut self.log);
        let orch_items = std::mem::take(&mut self.orch.items);
        let orch_tasks = std::mem::take(&mut self.orch.tasks);
        let toasts = std::mem::take(&mut self.toasts);
        let ts = self.toast_seq;
        *self = Self::new();
        self.connection = conn;
        self.workspace = workspace;
        self.provider_name = provider;
        self.model_name = model;
        self.policy_mode = policy;
        self.log = log;
        self.orch.items = orch_items;
        self.orch.tasks = orch_tasks;
        self.toasts = toasts;
        self.toast_seq = ts;
    }

    pub fn session_from_state(&mut self, data: &Value) {
        self.session = Some(data.clone());
        if let Some(s) = data.get("session_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            self.session_id = Some(s.to_string());
        }
        if let Some(s) = data.get("workspace").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            self.workspace = s.to_string();
        }
        if let Some(s) = data.get("provider").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            self.provider_name = s.to_string();
        }
        if let Some(s) = data.get("model").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            self.model_name = s.to_string();
        }
        if let Some(s) = data.get("policy_mode").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            self.policy_mode = s.to_string();
        }
        if let Some(tainted) = data.get("tainted").and_then(|v| v.as_bool()) {
            self.tainted = tainted;
            self.taint_reason = data.get("taint_reason").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
        }
    }

    pub fn rpc_exit(&mut self) {
        self.connection = Connection::Exited;
        self.busy = false;
        self.stream.clear();
        self.pending_approvals.clear();
        if let Some(s) = self.session.as_mut() {
            if let Some(o) = s.as_object_mut() {
                o.insert("active_turn".into(), Value::Bool(false));
            }
        }
    }

    pub fn push_log(&mut self, stream: &str, line: &str) {
        self.log.push(LogEntry { stream: stream.to_string(), line: line.to_string() });
        if self.log.len() > MAX_LOG {
            let cut = self.log.len() - MAX_LOG;
            self.log.drain(..cut);
        }
    }

    pub fn answer_approval(&mut self, id: &str, decision: &str, feedback: Option<&str>) {
        if let Some(pos) = self.pending_approvals.iter().position(|a| a.id == id) {
            let req = self.pending_approvals.remove(pos);
            self.approval_history.push(json!({
                "id": req.id, "call_id": req.call_id, "tool": req.tool, "action": req.action,
                "resource": req.resource, "decision": decision, "feedback": feedback,
            }));
        } else {
            self.pending_approvals.retain(|a| a.id != id);
        }
    }

    /// Fold one JSONL record emitted by the sidecar.
    pub fn apply_record(&mut self, record: &Value) {
        let Some(obj) = record.as_object() else { return };
        let rtype = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match rtype {
            "stream_delta" => {
                let Some(delta) = obj.get("delta").and_then(|v| v.as_str()) else { return };
                let item_id = obj.get("item_id").and_then(|v| v.as_str()).unwrap_or("stream").to_string();
                let reasoning = obj.get("kind").and_then(|v| v.as_str()) == Some("reasoning");
                let entry = self.stream.entry(item_id).or_default();
                let used = entry.text.chars().count() + entry.reasoning.chars().count();
                if used >= MAX_STREAM_CHARS {
                    return;
                }
                let room = MAX_STREAM_CHARS - used;
                let chunk: String = delta.chars().take(room).collect();
                if reasoning {
                    entry.reasoning.push_str(&chunk);
                } else {
                    entry.text.push_str(&chunk);
                }
            }
            "approval_request" => {
                let Some(id) = obj.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else { return };
                if self.pending_approvals.iter().any(|a| a.id == id) {
                    return;
                }
                self.pending_approvals.push(ApprovalRequest {
                    id: id.to_string(),
                    call_id: obj.get("call_id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    tool: obj.get("tool").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    action: obj.get("action").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    resource: obj.get("resource").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    reason: obj.get("reason").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    preview: obj.get("preview").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    rememberable: obj.get("rememberable").and_then(|v| v.as_bool()).unwrap_or(true),
                    task_id: obj.get("task_id").and_then(|v| v.as_str()).map(str::to_string),
                });
            }
            "task_update" => {
                if let Some(task) = obj.get("task") {
                    upsert_task(&mut self.orch, task);
                }
            }
            "task_delta" => {
                if let (Some(delta), Some(tid)) = (obj.get("delta").and_then(|v| v.as_str()), obj.get("task_id").and_then(|v| v.as_str())) {
                    let entry = self.orch.streams.entry(tid.to_string()).or_default();
                    let room = MAX_TASK_STREAM_CHARS.saturating_sub(entry.chars().count());
                    let chunk: String = delta.chars().take(room).collect();
                    entry.push_str(&chunk);
                }
            }
            "event" => {
                if let Some(ev) = obj.get("event") {
                    self.apply_event(ev);
                }
            }
            "response" => {
                // Only failures are folded here; success responses are handled by the app
                // through the pending-request table.
                if obj.get("success").and_then(|v| v.as_bool()) != Some(false) {
                    return;
                }
                let cmd = obj.get("command").and_then(|v| v.as_str()).unwrap_or("");
                let msg = obj.get("error").and_then(|v| v.as_str()).unwrap_or("");
                let lower = msg.to_ascii_lowercase();
                if (cmd.starts_with("item_") || cmd.starts_with("task_"))
                    && (lower.contains("unknown type")
                        || lower.contains("invalid command")
                        || lower.contains("not supported")
                        || lower.contains("unknown command"))
                {
                    return;
                }
                self.toast("error", format!("{}: {}", if cmd.is_empty() { "unknown" } else { cmd }, if msg.is_empty() { "unknown error" } else { msg }));
            }
            _ => {}
        }
    }

    pub fn apply_event(&mut self, ev: &Value) {
        let Some(obj) = ev.as_object() else { return };
        let Some(etype) = obj.get("type").and_then(|v| v.as_str()) else { return };
        let Some(seq) = obj.get("seq").and_then(|v| v.as_u64()) else { return };
        if self.event_seqs.contains(&seq) {
            return;
        }
        self.event_seqs.insert(seq);
        self.events.push(ev.clone());
        if self.events.len() > MAX_EVENTS {
            let cut = self.events.len() - MAX_EVENTS;
            self.events.drain(..cut);
        }
        self.last_seq = self.last_seq.max(seq);
        let empty = serde_json::Map::new();
        let d = obj.get("data").and_then(|v| v.as_object()).unwrap_or(&empty);
        let get = |k: &str| d.get(k).map(|v| v.as_str().unwrap_or("").to_string()).unwrap_or_default();
        let ts = obj.get("ts").and_then(|v| v.as_str()).map(str::to_string);
        let _ = &empty;
        match etype {
            "taint/raised" => {
                self.tainted = true;
                self.taint_reason =
                    Some(d.get("reason").or_else(|| d.get("source")).and_then(|v| v.as_str()).unwrap_or("untrusted external content").to_string());
            }
            "taint/cleared" => {
                self.tainted = false;
                self.taint_reason = None;
            }
            "turn/started" => {
                self.busy = true;
                // Keep the last `get_state` snapshot in sync so `is_busy()` (which also
                // reads `session.active_turn`) never stays latched after the turn ends.
                if let Some(s) = self.session.as_mut().and_then(|v| v.as_object_mut()) {
                    s.insert("active_turn".into(), Value::Bool(true));
                }
                self.turn_seq = seq;
                self.step = 0;
                self.outcome = None;
                self.verify = None;
                self.stream.clear();
                self.last_item_at = Some(std::time::Instant::now());
                let images: Vec<UserImage> = d
                    .get("images")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|img| {
                                let path = img.get("path").and_then(|p| p.as_str()).filter(|p| !p.is_empty())?.to_string();
                                let media_type = img.get("media_type").and_then(|m| m.as_str()).unwrap_or("image/png").to_string();
                                Some(UserImage { path, media_type })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.push_item(Item::User { seq, text: get("input"), ts, images });
            }
            "plan/updated" => {
                self.plan = Some(Plan {
                    goal: get("goal"),
                    done_criteria: d.get("done_criteria").map(str_array).unwrap_or_default(),
                    steps: d.get("steps").map(str_array).unwrap_or_default(),
                });
            }
            "plan/fallback" => {
                self.push_notice(seq, NoticeLevel::Info, "Plan skipped", get("error"));
            }
            "step/started" => {
                if let Some(n) = d.get("step").and_then(jnum_pub) {
                    self.step = n;
                }
            }
            "message/assistant" => {
                let blocks = d.get("blocks").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                let mut text = String::new();
                let mut reasoning = String::new();
                for b in &blocks {
                    match b.get("type").and_then(|v| v.as_str()) {
                        Some("text") => text.push_str(&jstr(b.get("text").unwrap_or(&Value::Null))),
                        Some("reasoning") => reasoning.push_str(&jstr(b.get("text").unwrap_or(&Value::Null))),
                        Some("tool_call") => {
                            if let Some(id) = b.get("id").and_then(|v| v.as_str()) {
                                let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("tool").to_string();
                                self.tool_names.insert(id.to_string(), name);
                            }
                        }
                        _ => {}
                    }
                }
                if !text.trim().is_empty() || !reasoning.trim().is_empty() {
                    let now = std::time::Instant::now();
                    let elapsed_ms = self.last_item_at.map(|t| now.duration_since(t).as_millis() as u64).unwrap_or(0);
                    self.last_item_at = Some(now);
                    self.push_item(Item::Assistant {
                        seq,
                        text,
                        reasoning,
                        usage: d.get("usage").cloned().filter(|v| !v.is_null()),
                        stop_reason: d.get("stop_reason").and_then(|v| v.as_str()).map(str::to_string),
                        elapsed_ms,
                    });
                }
                self.stream.clear();
            }
            "tool/call" => {
                let call_id = get("call_id");
                if call_id.is_empty() {
                    return;
                }
                let name = d.get("name").map(jstr).unwrap_or_else(|| "tool".into());
                self.tool_names.insert(call_id.clone(), name.clone());
                if self.items.iter().any(|it| matches!(it, Item::Tool { call_id: c, .. } if *c == call_id)) {
                    return;
                }
                let args = d.get("args").or_else(|| d.get("arguments")).cloned().unwrap_or(json!({}));
                self.push_item(Item::Tool {
                    call_id,
                    name,
                    args,
                    status: "running".into(),
                    preview: String::new(),
                    exit_code: None,
                    duration_ms: 0,
                    seq,
                    result_seq: 0,
                });
            }
            "tool/result" => {
                let call_id = get("call_id");
                let status = d.get("status").map(jstr).unwrap_or_else(|| "unknown".into());
                let exit_code = d.get("exit_code").and_then(jnum_opt);
                let preview = get("preview");
                let duration_ms = d.get("duration_ms").map(jnum).unwrap_or(0);
                if let Some(slot) = self.items.iter_mut().find(|it| matches!(it, Item::Tool { call_id: c, .. } if *c == call_id && !call_id.is_empty())) {
                    if let Item::Tool { status: s, preview: p, exit_code: e, duration_ms: dm, result_seq, .. } = slot {
                        *s = status;
                        *p = preview;
                        *e = exit_code;
                        *dm = duration_ms;
                        *result_seq = seq;
                    }
                } else {
                    let name = self.tool_names.get(&call_id).cloned().unwrap_or_else(|| "tool".into());
                    let id_ok = !call_id.is_empty();
                    self.push_item(Item::Tool {
                        call_id: if id_ok { call_id } else { format!("#{seq}") },
                        name,
                        args: json!({}),
                        status,
                        preview,
                        exit_code,
                        duration_ms,
                        seq,
                        result_seq: seq,
                    });
                }
            }
            "verify/required" => {
                self.verify = Some(json!({"status": "required", "hint": get("hint"), "attempt": d.get("attempt").cloned().unwrap_or(json!(1))}));
                let hint = get("hint");
                let detail = if hint.is_empty() { "run verify before finishing".to_string() } else { hint };
                self.push_notice(seq, NoticeLevel::Info, "Verification required", detail);
            }
            "verify/result" => {
                let passed = d.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
                let kind = d.get("kind").and_then(|v| v.as_str()).unwrap_or("verify").to_string();
                let summary = get("summary");
                let mut v = self.verify.clone().unwrap_or(json!({}));
                if let Some(o) = v.as_object_mut() {
                    o.insert("status".into(), json!(if passed { "passed" } else { "failed" }));
                    o.insert("passed".into(), json!(passed));
                    o.insert("kind".into(), json!(kind));
                    o.insert("summary".into(), json!(summary));
                    o.insert("exit_code".into(), d.get("exit_code").cloned().unwrap_or(Value::Null));
                    o.insert("call_id".into(), d.get("call_id").cloned().unwrap_or(Value::Null));
                }
                self.verify = Some(v);
                let title = format!("Verification {}{}", if passed { "passed" } else { "failed" }, if kind == "office_check" { " (office check)" } else { "" });
                self.push_notice(seq, if passed { NoticeLevel::Success } else { NoticeLevel::Error }, &title, summary);
            }
            "verifier/verdict" => {
                let pass = d.get("pass").and_then(|v| v.as_bool()).unwrap_or(false);
                let failures = d.get("failures").map(str_array).unwrap_or_default();
                let evidence = d.get("evidence").map(str_array).unwrap_or_default();
                let mut v = self.verify.clone().unwrap_or(json!({}));
                if let Some(o) = v.as_object_mut() {
                    o.insert("verifier".into(), json!({"pass": pass, "failures": failures, "evidence": evidence}));
                }
                self.verify = Some(v);
                let title = if pass { "Independent verifier: pass" } else { "Independent verifier: rejected" };
                self.push_notice(seq, if pass { NoticeLevel::Success } else { NoticeLevel::Warn }, title, failures.join("; "));
            }
            "usage/reported" => {
                self.usage.input += d.get("input_tokens").map(jnum).unwrap_or(0);
                self.usage.output += d.get("output_tokens").map(jnum).unwrap_or(0);
                self.usage.cache_read += d.get("cache_read_tokens").map(jnum).unwrap_or(0);
                self.usage.cache_write += d.get("cache_creation_tokens").map(jnum).unwrap_or(0);
                self.usage.requests += 1;
            }
            "context/usage" => {
                let mut c = Value::Object(d.clone());
                if let Some(o) = c.as_object_mut() {
                    o.insert("seq".into(), json!(seq));
                    o.insert("ts".into(), json!(ts));
                }
                self.context = Some(c);
            }
            "subagent/started" => {
                let id = get("call_id");
                if id.is_empty() {
                    return;
                }
                let entry = self.subagents.iter_mut().find(|x| x.call_id == id);
                let s = match entry {
                    Some(existing) => existing,
                    None => {
                        self.subagents.push(Subagent { call_id: id.clone(), status: "running".into(), ..Default::default() });
                        self.subagents.last_mut().unwrap()
                    }
                };
                s.task = get("task");
                s.model = get("model");
                s.read_only = d.get("read_only").and_then(|v| v.as_bool()).unwrap_or(false);
                s.status = "running".into();
            }
            "subagent/event" => {
                let id = get("call_id");
                if id.is_empty() {
                    return;
                }
                let item = SubEvent { seq: d.get("seq").map(jnum).unwrap_or(0), kind: get("kind"), summary: get("summary") };
                if let Some(s) = self.subagents.iter_mut().find(|x| x.call_id == id) {
                    s.events.push(item);
                    if s.events.len() > 200 {
                        let cut = s.events.len() - 200;
                        s.events.drain(..cut);
                    }
                } else {
                    self.subagents.push(Subagent { call_id: id, status: "running".into(), events: vec![item], ..Default::default() });
                }
            }
            "subagent/ended" => {
                let id = get("call_id");
                if id.is_empty() {
                    return;
                }
                let outcome = get("outcome");
                let steps = d.get("steps").map(jnum).unwrap_or(0);
                let duration_ms = d.get("duration_ms").map(jnum).unwrap_or(0);
                let input_tokens = d.get("input_tokens").map(jnum).unwrap_or(0);
                let output_tokens = d.get("output_tokens").map(jnum).unwrap_or(0);
                let cache_read_tokens = d.get("cache_read_tokens").map(jnum).unwrap_or(0);
                let cache_creation_tokens = d.get("cache_creation_tokens").map(jnum).unwrap_or(0);
                let requests = d.get("requests").map(jnum).unwrap_or(0);
                if let Some(s) = self.subagents.iter_mut().find(|x| x.call_id == id) {
                    s.status = if outcome.is_empty() { "finished".into() } else { outcome.clone() };
                    s.outcome = outcome;
                    s.steps = steps;
                    s.duration_ms = duration_ms;
                    s.input_tokens = input_tokens;
                    s.output_tokens = output_tokens;
                    s.cache_read_tokens = cache_read_tokens;
                    s.cache_creation_tokens = cache_creation_tokens;
                    s.requests = requests;
                } else {
                    self.subagents.push(Subagent {
                        call_id: id,
                        status: if outcome.is_empty() { "finished".into() } else { outcome.clone() },
                        outcome,
                        steps,
                        duration_ms,
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        cache_creation_tokens,
                        requests,
                        ..Default::default()
                    });
                }
            }
            "turn/ended" => {
                self.busy = false;
                if let Some(s) = self.session.as_mut().and_then(|v| v.as_object_mut()) {
                    s.insert("active_turn".into(), Value::Bool(false));
                }
                self.stream.clear();
                self.pending_approvals.clear();
                self.outcome = Some(json!({
                    "outcome": get("outcome"),
                    "text": d.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                    "verified": d.get("verified").cloned().unwrap_or(Value::Null),
                    "verifier": d.get("verifier").cloned().unwrap_or(Value::Null),
                    "message": d.get("message").cloned().unwrap_or(Value::Null),
                    "seq": seq,
                }));
            }
            "loop/detected" => {
                let detail = d
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .or_else(|| d.get("message").and_then(|v| v.as_str()).map(str::to_string))
                    .unwrap_or_else(|| d.get("kind").map(|v| v.to_string()).unwrap_or_default());
                self.push_notice(seq, NoticeLevel::Warn, "Loop guard", detail);
            }
            "attempt/escalated" => {
                let detail =
                    format!("{} level={} action={}", get("signature"), d.get("level").map(|v| v.to_string()).unwrap_or_else(|| "?".into()), get("action"));
                self.push_notice(seq, NoticeLevel::Warn, "Attempt escalated", detail.trim().to_string());
            }
            "root_cause/recorded" => {
                let detail = if !get("root_cause").is_empty() { get("root_cause") } else { get("signature") };
                self.push_notice(seq, NoticeLevel::Info, "Root cause recorded", detail);
            }
            "scope/violation" => {
                let allowed = d.get("allowed").map(str_array).unwrap_or_default();
                let allowed_s = if allowed.is_empty() { "none".to_string() } else { allowed.join(", ") };
                self.push_notice(seq, NoticeLevel::Error, "Scope violation", format!("{} (allowed: {})", get("path"), allowed_s));
            }
            "citation/invalid" => {
                let refs = d.get("refs").map(str_array).unwrap_or_default();
                let detail = if !refs.is_empty() {
                    refs.join(", ")
                } else if !get("message").is_empty() {
                    get("message")
                } else {
                    Value::Object(d.clone()).to_string()
                };
                self.push_notice(seq, NoticeLevel::Warn, "Citation check", detail);
            }
            "context/compacted" => {
                let detail = if let Some(b) = d.get("before_tokens") {
                    format!("{} → {} tokens", b, d.get("after_tokens").map(|v| v.to_string()).unwrap_or_default())
                } else if let Some(b) = d.get("before_messages") {
                    let dropped = d.get("dropped_messages").map(jnum).unwrap_or(0);
                    let after = d.get("after_messages").map(jnum).unwrap_or_else(|| jnum(b).saturating_sub(dropped));
                    format!(
                        "{} → {} messages · {} folded{}",
                        jnum(b),
                        after,
                        dropped,
                        if d.get("manual").and_then(|v| v.as_bool()).unwrap_or(false) { " · manual" } else { "" }
                    )
                } else {
                    Value::Object(d.clone()).to_string()
                };
                self.push_notice(seq, NoticeLevel::Info, "Context compacted", detail);
            }
            "context/edit" => {
                let from = d.get("from").map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                let to = d.get("to").map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                let n = d.get("messages").map(jnum).unwrap_or(0);
                let saved = d.get("tokens_saved_est").map(jnum).unwrap_or(0);
                let detail = if get("action") == "replace" {
                    format!(
                        "#{}–#{} ({} message(s)) replaced by a {}-char summary · ~{} tokens saved",
                        from,
                        to,
                        n,
                        d.get("summary_chars").map(jnum).unwrap_or(0),
                        saved
                    )
                } else {
                    format!("#{}–#{} ({} message(s)) dropped · ~{} tokens saved", from, to, n, saved)
                };
                self.push_notice(seq, NoticeLevel::Info, "Context edited by model", detail);
            }
            "model/retry" => {
                let err = if !get("error").is_empty() { get("error") } else { get("reason") };
                let detail = format!("attempt {}: {}", d.get("attempt").map(|v| v.to_string()).unwrap_or_else(|| "?".into()), err);
                self.push_notice(seq, NoticeLevel::Info, "Model retry", detail);
            }
            "error" => {
                let code = get("code");
                let title = if code.is_empty() { "Error".to_string() } else { format!("Error · {code}") };
                self.push_notice(seq, NoticeLevel::Error, &title, get("message"));
            }
            "diagnostics/published" => {
                let raw = d.get("diagnostics").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                let mut problems: Vec<Problem> = Vec::new();
                for x in raw.iter().filter_map(|x| x.as_object()).take(500) {
                    let sev = x.get("severity").and_then(|v| v.as_str()).unwrap_or("info");
                    let sev = if matches!(sev, "error" | "warning" | "info" | "hint") { sev } else { "info" };
                    problems.push(Problem {
                        file: x.get("file").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        line: x.get("line").map(jnum).unwrap_or(1).max(1),
                        character: x.get("character").map(jnum).unwrap_or(0),
                        severity: sev.to_string(),
                        message: x.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        code: x.get("code").and_then(|v| if v.is_null() { None } else { Some(v.to_string()) }),
                        source: x.get("source").and_then(|v| if v.is_null() { None } else { Some(v.to_string()) }),
                    });
                }
                let errs = problems.iter().filter(|p| p.severity == "error").count() as u64;
                let warns = problems.iter().filter(|p| p.severity == "warning").count() as u64;
                let info = json!({
                    "source": d.get("source").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("lsp"),
                    "round": d.get("round").cloned().unwrap_or(Value::Null),
                    "errors": d.get("errors").and_then(jnum_pub).unwrap_or(errs),
                    "warnings": d.get("warnings").and_then(jnum_pub).unwrap_or(warns),
                    "total": d.get("total").and_then(jnum_pub).unwrap_or(problems.len() as u64),
                    "note": d.get("note").and_then(|v| v.as_str()).filter(|s| !s.is_empty()),
                    "files": d.get("files").map(str_array).unwrap_or_default(),
                    "seq": seq,
                });
                let errors_n = info.get("errors").and_then(|v| v.as_u64()).unwrap_or(0);
                let detail = problems
                    .iter()
                    .filter(|p| p.severity == "error")
                    .take(4)
                    .map(|p| format!("{}:{}:{} {}", p.file, p.line, p.character, p.message))
                    .collect::<Vec<_>>()
                    .join("\n");
                self.problems = problems;
                self.problem_info = Some(info);
                self.problem_unavailable = None;
                if errors_n > 0 {
                    self.push_notice(seq, NoticeLevel::Error, &format!("LSP diagnostics: {errors_n} error(s)"), detail);
                }
            }
            "diagnostics/required" => {
                let errs = d.get("errors").map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                self.push_notice(
                    seq,
                    NoticeLevel::Warn,
                    "Diagnostics gate",
                    format!("{errs} language-server error(s) remain in changed files — fix them before finishing"),
                );
            }
            "diagnostics/unavailable" => {
                let reason = if get("reason").is_empty() { "language server unavailable".to_string() } else { get("reason") };
                self.problem_unavailable = Some(reason.clone());
                self.push_notice(
                    seq,
                    NoticeLevel::Info,
                    "LSP diagnostics unavailable",
                    if get("reason").is_empty() { "degraded to build/test verification".to_string() } else { reason },
                );
            }
            "session/created" | "session/resumed" if self.session_id.is_none() => {
                if let Some(sid) = obj.get("session_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    self.session_id = Some(sid.to_string());
                }
            }
            _ => {}
        }
    }

    /// Rebuild the timeline from a historical event window (resume / reconnect),
    /// remembering whether the sidecar reported older events before this window.
    pub fn hydrate_window(&mut self, events: &[Value], has_older: bool) {
        self.hydrate(events);
        self.has_older = has_older;
    }

    /// Rebuild the timeline from a historical event log window (resume / reconnect).
    pub fn hydrate(&mut self, events: &[Value]) {
        let saved_conn = self.connection;
        let saved_session = self.session.clone();
        let saved_session_id = self.session_id.clone();
        let saved_workspace = self.workspace.clone();
        let saved_provider = self.provider_name.clone();
        let saved_model = self.model_name.clone();
        let saved_policy = self.policy_mode.clone();
        let saved_tainted = self.tainted;
        let saved_taint_reason = self.taint_reason.clone();
        let saved_has_older = self.has_older;
        let log = std::mem::take(&mut self.log);
        let toasts = std::mem::take(&mut self.toasts);
        let ts = self.toast_seq;
        let orch_items = std::mem::take(&mut self.orch.items);
        let orch_tasks = std::mem::take(&mut self.orch.tasks);
        *self = Self::new();
        self.connection = saved_conn;
        self.log = log;
        self.toasts = toasts;
        self.toast_seq = ts;
        self.orch.items = orch_items;
        self.orch.tasks = orch_tasks;
        let mut sorted: Vec<&Value> = events.iter().collect();
        sorted.sort_by_key(|e| e.get("seq").and_then(|v| v.as_u64()).unwrap_or(0));
        for ev in sorted {
            self.apply_event(ev);
        }
        // The newest history page may start after the taint transition. Keep
        // the server-reported session state unless this page contains a newer
        // `taint/*` event that explicitly changed it.
        let page_has_taint_transition =
            events.iter().any(|event| matches!(event.get("type").and_then(|value| value.as_str()), Some("taint/raised" | "taint/cleared")));
        if !page_has_taint_transition {
            self.tainted = saved_tainted;
            self.taint_reason = saved_taint_reason;
        }
        self.session = saved_session.or_else(|| self.session.take());
        self.session_id = saved_session_id.or_else(|| self.session_id.take());
        if !saved_workspace.is_empty() {
            self.workspace = saved_workspace;
        }
        if !saved_provider.is_empty() {
            self.provider_name = saved_provider;
        }
        if !saved_model.is_empty() {
            self.model_name = saved_model;
        }
        if !saved_policy.is_empty() {
            self.policy_mode = saved_policy;
        }
        self.has_older = saved_has_older;
    }
}

fn jnum_pub(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)).or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(seq: u64, t: &str, data: Value) -> Value {
        json!({"seq": seq, "ts": "2026-01-01T00:00:00Z", "session_id": "ses_t", "type": t, "data": data})
    }

    #[test]
    fn folds_a_basic_turn_into_items() {
        let mut s = ChatState::new();
        s.apply_event(&ev(1, "turn/started", json!({"input": "hello"})));
        assert!(s.busy);
        s.apply_record(&json!({"type": "stream_delta", "item_id": "a1", "kind": "text", "delta": "Hi "}));
        s.apply_record(&json!({"type": "stream_delta", "item_id": "a1", "kind": "text", "delta": "there"}));
        assert_eq!(s.stream["a1"].text, "Hi there");
        s.apply_event(&ev(2, "tool/call", json!({"call_id": "c1", "name": "read", "args": {"path": "a.rs"}})));
        s.apply_event(&ev(3, "tool/result", json!({"call_id": "c1", "status": "ok", "preview": "fn main", "duration_ms": 12})));
        s.apply_event(&ev(4, "message/assistant", json!({"blocks": [{"type": "text", "text": "Done"}]})));
        assert!(s.stream.is_empty(), "completed assistant message clears the stream buffer");
        s.apply_event(&ev(5, "usage/reported", json!({"input_tokens": 10, "output_tokens": 5, "cache_read_tokens": 2})));
        s.apply_event(&ev(6, "turn/ended", json!({"outcome": "finished"})));
        assert!(!s.busy);
        assert_eq!(s.items.len(), 3);
        assert!(matches!(&s.items[0], Item::User { text, .. } if text == "hello"));
        assert!(matches!(&s.items[1], Item::Tool { name, status, preview, .. } if name == "read" && status == "ok" && preview == "fn main"));
        assert!(matches!(&s.items[2], Item::Assistant { text, .. } if text == "Done"));
        assert_eq!(s.usage.input, 10);
        assert_eq!(s.usage.requests, 1);
        // Duplicate seq is ignored.
        s.apply_event(&ev(6, "turn/ended", json!({"outcome": "finished"})));
        assert_eq!(s.events.len(), 6);
    }

    #[test]
    fn approvals_and_errors_surface_toasts() {
        let mut s = ChatState::new();
        s.apply_record(&json!({"type": "approval_request", "id": "req1", "tool": "shell", "action": "run", "resource": "rm -rf x", "rememberable": false}));
        assert_eq!(s.pending_approvals.len(), 1);
        assert!(!s.pending_approvals[0].rememberable);
        s.answer_approval("req1", "deny", None);
        assert!(s.pending_approvals.is_empty());
        assert_eq!(s.approval_history.len(), 1);
        s.apply_record(&json!({"type": "response", "type2": 1, "success": false, "command": "prompt", "error": "turn already running"}));
        assert_eq!(s.toasts.len(), 1);
        assert!(s.toasts[0].text.contains("turn already running"));
        // Unknown orchestrator commands stay quiet.
        s.apply_record(&json!({"type": "response", "success": false, "command": "task_list", "error": "unknown command"}));
        assert_eq!(s.toasts.len(), 1);
    }

    #[test]
    fn hydrate_rebuilds_from_history() {
        let mut s = ChatState::new();
        s.workspace = "/w".into();
        s.provider_name = "mock".into();
        s.hydrate(&[
            ev(2, "message/assistant", json!({"blocks": [{"type": "text", "text": "b"}]})),
            ev(1, "turn/started", json!({"input": "a"})),
            ev(3, "turn/ended", json!({"outcome": "finished"})),
        ]);
        assert_eq!(s.items.len(), 2);
        assert!(matches!(&s.items[0], Item::User { text, .. } if text == "a"));
        assert_eq!(s.workspace, "/w");
        assert_eq!(s.provider_name, "mock");
        assert_eq!(s.last_seq, 3);
    }

    #[test]
    fn hydrate_window_tracks_omitted_older_events() {
        let mut s = ChatState::new();
        // Only the newest window of a long session was fetched: seq 8..=9 of 9,
        // so the UI must show the "older events omitted" marker.
        s.hydrate_window(&[ev(8, "turn/started", json!({"input": "newest"})), ev(9, "turn/ended", json!({"outcome": "finished"}))], true);
        assert!(s.has_older, "has_more from the sidecar sets the omitted marker");
        assert_eq!(s.last_seq, 9);
        assert_eq!(s.items.len(), 1, "the newest user turn is visible");

        // Re-hydrating with the marker preserved keeps it until the page load
        // reports there is nothing older left.
        s.hydrate(&[ev(8, "turn/started", json!({"input": "newest"}))]);
        assert!(s.has_older);
        s.hydrate_window(&[ev(1, "turn/started", json!({"input": "oldest"}))], false);
        assert!(!s.has_older);
        assert!(matches!(&s.items[0], Item::User { text, .. } if text == "oldest"));

        // A new session resets the marker.
        s.hydrate_window(&[ev(5, "turn/started", json!({"input": "x"}))], true);
        assert!(s.has_older);
        s.reset_timeline();
        assert!(!s.has_older, "reset_timeline clears the omitted marker");
    }
}
