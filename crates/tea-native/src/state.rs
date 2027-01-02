//! Chat / session state for the native UI: folds JSONL RPC records and session events
//! into a timeline of items (user prompts, assistant turns, tool cards, notices),
//! following the same rules as the agent kernel's event log.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use tea_team::{BoardState, USER_MEMBER};

pub const MAX_EVENTS: usize = 5000;
pub const MAX_ITEMS: usize = 2000;
pub const MAX_LOG: usize = 500;
pub const MAX_STREAM_CHARS: usize = 400_000;
pub const MAX_TASK_STREAM_CHARS: usize = 120_000;
/// Maximum length (in Unicode scalar values) of a quote captured from the chat into the
/// composer or the side-question input.
pub const MAX_QUOTE_CHARS: usize = 4000;
/// Upper bound for a streamed side-question answer (deltas beyond it are dropped).
pub const MAX_SIDE_ANSWER_CHARS: usize = 200_000;
/// Default / minimum / maximum width in logical px of the docked side-question panel.
pub const SIDE_PANEL_DEFAULT_W: f32 = 360.0;
pub const SIDE_PANEL_MIN_W: f32 = 260.0;
pub const SIDE_PANEL_MAX_W: f32 = 560.0;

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

/// Cached character count for a streamed buffer. Validated against the current
/// byte lengths before use, so buffers replaced or cleared directly by other
/// code are reconciled on the next delta.
#[derive(Clone, Copy, Debug, Default)]
struct StreamCount {
    chars: usize,
    text_len: usize,
    reasoning_len: usize,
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
    /// False when "always" would last for this session only.
    pub persistable: bool,
    pub task_id: Option<String>,
    /// Optional risk level of the requested action: `"low"` | `"medium"` | `"high"` | `"critical"`.
    pub risk: Option<String>,
    /// Optional unified diff of the pending change (shown below the preview).
    pub diff: Option<String>,
}

#[derive(Clone, Debug)]
pub struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
}

/// Pending `ask_user_question` request awaiting an answer in the UI.
#[derive(Clone, Debug)]
pub struct PendingQuestion {
    pub id: String,
    pub question: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
    pub mode: String,
    pub timeout_secs: Option<u32>,
}

/// Pending Computer Use per-application consent request (`consent_request`
/// RPC record) awaiting a decision in the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingConsent {
    pub request_id: String,
    pub app_id: String,
    pub app_name: String,
    pub exe_path: String,
    pub reason: String,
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

/// UI-only state for the shared Team board view (crate `tea-team`). Kept on `NativeApp`
/// as `pub team: TeamState`; the projection is loaded / refreshed by background workers
/// and every mutation re-snapshots the board.
pub struct TeamState {
    /// Latest board projection replayed from `board.jsonl` (`None` until the first load).
    pub loaded: Option<BoardState>,
    /// True while a snapshot or mutation worker is in flight.
    pub loading: bool,
    /// Last board / tool error (e.g. a task revision conflict); cleared on the next action.
    pub error: Option<String>,
    /// Selected task id for the detail panel.
    pub selected_task: Option<String>,
    /// Selected member id for the member detail card.
    pub selected_member: Option<String>,
    /// Whether the inline "New task" form is shown in the main column.
    pub new_task_open: bool,
    pub new_task_title: String,
    pub new_task_description: String,
    /// `"normal"` (default), `"high"` or `"low"`.
    pub new_task_priority: String,
    /// Draft comment for the selected task.
    pub comment_draft: String,
    /// Draft completion result for the selected task (sent with Complete).
    pub result_draft: String,
    /// Draft direct / broadcast message.
    pub message_draft: String,
    /// Message recipient member id; `""` or `"*"` broadcasts to everyone.
    pub message_to: String,
    /// Whether the compact inbox section in the sidebar is expanded.
    pub inbox_open: bool,
}

impl Default for TeamState {
    fn default() -> Self {
        Self {
            loaded: None,
            loading: false,
            error: None,
            selected_task: None,
            selected_member: None,
            new_task_open: false,
            new_task_title: String::new(),
            new_task_description: String::new(),
            new_task_priority: "normal".into(),
            comment_draft: String::new(),
            result_draft: String::new(),
            message_draft: String::new(),
            message_to: String::new(),
            inbox_open: true,
        }
    }
}

impl TeamState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The human user's read cursor for messages (0 when nothing was marked read yet).
    pub fn user_cursor(&self) -> u64 {
        self.loaded.as_ref().and_then(|s| s.read_cursors.get(USER_MEMBER).copied()).unwrap_or(0)
    }

    /// Messages addressed to the user (direct or broadcast, not from the user) newer
    /// than the user's read cursor.
    pub fn user_unread(&self) -> usize {
        let Some(state) = &self.loaded else { return 0 };
        unread_addressed_to(state, USER_MEMBER)
    }

    /// Unread messages from `member_id` addressed to the user (badge on a member row).
    pub fn unread_from(&self, member_id: &str) -> usize {
        let Some(state) = &self.loaded else { return 0 };
        unread_from_member(state, member_id)
    }

    /// Tasks not in a terminal state (`done` / `cancelled`).
    pub fn open_task_count(&self) -> usize {
        self.loaded
            .as_ref()
            .map(|s| s.tasks.values().filter(|t| !matches!(t.status, tea_team::TaskStatus::Done | tea_team::TaskStatus::Cancelled)).count())
            .unwrap_or(0)
    }
}

/// Messages addressed to `member_id` (direct or broadcast) excluding its own messages
/// with a sequence number above its read cursor.
pub fn unread_addressed_to(state: &BoardState, member_id: &str) -> usize {
    let cursor = state.read_cursors.get(member_id).copied().unwrap_or(0);
    state.messages.iter().filter(|m| m.seq > cursor && m.from != member_id && (m.to.is_none() || m.to.as_deref() == Some(member_id))).count()
}

/// Messages from `from_member` addressed to the human user (direct or broadcast) that are
/// newer than the user's read cursor.
pub fn unread_from_member(state: &BoardState, from_member: &str) -> usize {
    let cursor = state.read_cursors.get(USER_MEMBER).copied().unwrap_or(0);
    state
        .messages
        .iter()
        .filter(|m| m.seq > cursor && m.from == from_member && m.from != USER_MEMBER && (m.to.is_none() || m.to.as_deref() == Some(USER_MEMBER)))
        .count()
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

/// One question/answer exchange in the side-question panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SideMessage {
    /// The question sent to the sidecar (may start with a `> ` blockquote of selected text).
    pub question: String,
    /// Streamed answer; replaced by the authoritative `answer` from the final response.
    pub answer: String,
    /// Streamed reasoning text (when the server emits `kind: "reasoning"` deltas).
    pub reasoning: String,
    /// True while this message is still receiving deltas.
    pub streaming: bool,
    /// The server reported the answer as cancelled (`data.cancelled`).
    pub cancelled: bool,
    /// Failure message when the command could not be sent or the server returned an error.
    pub error: Option<String>,
}

/// State of the side-question panel: a right-hand mini chat that asks about the main
/// conversation (pre-quoted selected text) without touching the main chat's history or turn.
#[derive(Clone, Debug)]
pub struct SideChatState {
    pub open: bool,
    pub messages: Vec<SideMessage>,
    pub draft: String,
    pub streaming: bool,
    /// Id of the in-flight side question (`side_q_<n>`); its final response matches it.
    pub pending_id: Option<String>,
    /// Monotonic per-app counter behind `side_q_<n>` ids.
    pub next_seq: u64,
    /// Request keyboard focus on the side composer on the next draw.
    pub focus: bool,
    /// An IME preedit is active in the side composer (plain Enter then confirms the
    /// composition instead of sending).
    pub ime_active: bool,
    /// User-resized panel width in logical px.
    pub width: f32,
}

impl Default for SideChatState {
    fn default() -> Self {
        Self {
            open: false,
            messages: Vec::new(),
            draft: String::new(),
            streaming: false,
            pending_id: None,
            next_seq: 0,
            focus: false,
            ime_active: false,
            width: SIDE_PANEL_DEFAULT_W,
        }
    }
}

impl SideChatState {
    /// Fold one side-question RPC record (`side_question`, `side_question_delta`,
    /// `side_question_cancel`, `side_question_reset`). Returns true when the record belongs
    /// to the side-question protocol (whether or not it mutated anything) so the caller can
    /// keep it away from the main chat.
    pub fn handle_record(&mut self, record: &Value) -> bool {
        let Some(obj) = record.as_object() else { return false };
        if obj.get("type").and_then(|v| v.as_str()) != Some("response") {
            return false;
        }
        let cmd = obj.get("command").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(cmd, "side_question" | "side_question_delta" | "side_question_cancel" | "side_question_reset") {
            return false;
        }
        let success = obj.get("success").and_then(|v| v.as_bool()).unwrap_or(false);
        let data = obj.get("data").cloned().unwrap_or(Value::Null);
        match cmd {
            "side_question_delta" => {
                if success {
                    let kind = data.get("kind").and_then(|v| v.as_str()).unwrap_or("text");
                    let delta = data.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                    self.apply_delta(kind, delta);
                }
            }
            "side_question" => {
                let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty() || self.pending_id.as_deref() != Some(id) {
                    // Stale response for an id that was reset/superseded: drop it.
                    return true;
                }
                if let Some(msg) = self.messages.iter_mut().rev().find(|m| m.streaming) {
                    msg.streaming = false;
                    if success {
                        if let Some(answer) = data.get("answer").and_then(|v| v.as_str()) {
                            msg.answer = answer.to_string();
                        }
                        msg.cancelled = data.get("cancelled").and_then(|v| v.as_bool()).unwrap_or(false);
                        msg.error = None;
                    } else {
                        let err = obj.get("error").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("unknown error");
                        msg.error = Some(err.to_string());
                    }
                }
                self.streaming = false;
                self.pending_id = None;
            }
            // Cancel / reset acknowledgements carry no state of their own: `reset` clears the
            // panel immediately and a cancel resolves through the final `side_question`
            // response (`cancelled: true`).
            _ => {}
        }
        true
    }

    /// Append a streamed delta to the newest streaming answer (or its reasoning buffer).
    fn apply_delta(&mut self, kind: &str, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let Some(msg) = self.messages.iter_mut().rev().find(|m| m.streaming) else { return };
        let reasoning = kind == "reasoning";
        let field = if reasoning { &mut msg.reasoning } else { &mut msg.answer };
        let room = MAX_SIDE_ANSWER_CHARS.saturating_sub(field.chars().count());
        field.extend(delta.chars().take(room));
    }

    /// Hide the panel and drop the whole side conversation (session switch / new chat).
    /// The id counter and the chosen panel width survive.
    pub fn reset_session(&mut self) {
        let next_seq = self.next_seq;
        let width = self.width;
        *self = SideChatState { next_seq, width, ..SideChatState::default() };
    }
}

/// Trim quoted text and cap it at [`MAX_QUOTE_CHARS`] characters on a safe char boundary.
pub fn clamp_quote(text: &str) -> String {
    text.trim().chars().take(MAX_QUOTE_CHARS).collect()
}

/// Markdown blockquote lines: every line of `text` prefixed with `"> "`.
pub fn blockquote_lines(text: &str) -> String {
    text.trim().lines().map(|line| format!("> {line}")).collect::<Vec<_>>().join("\n")
}

/// Prompt text actually sent for a chat message: the optional quote as a Markdown
/// blockquote block, a blank line, then the typed draft. An empty draft sends the quote
/// alone; without a quote the draft is returned unchanged (trimmed).
pub fn compose_prompt_text(quote: Option<&str>, draft: &str) -> String {
    let draft = draft.trim();
    match quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => {
            let quoted = blockquote_lines(q);
            if draft.is_empty() {
                quoted
            } else {
                format!("{quoted}\n\n{draft}")
            }
        }
        None => draft.to_string(),
    }
}

/// Prepend a blockquote block to a side-question draft, replacing an existing leading
/// quote block while keeping whatever question the user already typed after it.
pub fn prefix_quote_block(draft: &str, quoted: &str) -> String {
    let rest = if draft.trim_start().starts_with('>') { draft.find("\n\n").map(|i| draft[i + 2..].trim_start()).unwrap_or("") } else { draft.trim() };
    if rest.is_empty() {
        format!("{quoted}\n\n")
    } else {
        format!("{quoted}\n\n{rest}")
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
    /// O(1) character counters for `stream` and `orch.streams` (incremental
    /// deltas must not re-scan the whole accumulated stream per chunk).
    stream_counts: HashMap<String, StreamCount>,
    task_stream_counts: HashMap<String, StreamCount>,
    pub pending_approvals: Vec<ApprovalRequest>,
    pub approval_history: Vec<Value>,
    /// Pending `ask_user_question` requests (drawn as a question card).
    pub pending_questions: Vec<PendingQuestion>,
    /// Pending Computer Use app-consent requests (drawn as a consent card).
    pub pending_consents: Vec<PendingConsent>,
    /// Accumulated labels while multi-selecting answers to the first pending question.
    pub question_selected: Vec<String>,
    /// Free-text answer draft for the first pending question.
    pub question_text: String,
    /// Text quoted from the chat ("引用") waiting to be sent with the next prompt; shown
    /// above the composer input and prefixed as a Markdown blockquote when sending.
    pub composer_quote: Option<String>,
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
            stream_counts: HashMap::new(),
            task_stream_counts: HashMap::new(),
            pending_approvals: Vec::new(),
            approval_history: Vec::new(),
            pending_questions: Vec::new(),
            pending_consents: Vec::new(),
            question_selected: Vec::new(),
            question_text: String::new(),
            composer_quote: None,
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
        self.stream_counts.clear();
        self.pending_approvals.clear();
        self.pending_questions.clear();
        self.pending_consents.clear();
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

    pub fn answer_question(&mut self, id: &str) {
        self.pending_questions.retain(|q| q.id != id);
        self.question_selected.clear();
        self.question_text.clear();
    }

    /// Remove a pending Computer Use consent request after the user answered it.
    pub fn answer_consent(&mut self, request_id: &str) {
        self.pending_consents.retain(|c| c.request_id != request_id);
    }

    fn apply_consent_request(&mut self, data: &Value) {
        let Some(request_id) = data.get("request_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else { return };
        if self.pending_consents.iter().any(|c| c.request_id == request_id) {
            return;
        }
        let app_id = data.get("app_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let exe_path = data.get("exe_path").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| app_id.clone());
        self.pending_consents.push(PendingConsent {
            request_id: request_id.to_string(),
            app_id,
            app_name: data.get("app_name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            exe_path,
            reason: data.get("reason").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        });
    }

    fn apply_question_request(&mut self, data: &Value) {
        let Some(id) = data.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else { return };
        if self.pending_questions.iter().any(|q| q.id == id) {
            return;
        }
        let options = data
            .get("options")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|o| {
                        let label = o.get("label").and_then(|v| v.as_str())?.trim().to_string();
                        if label.is_empty() {
                            return None;
                        }
                        let description = o.get("description").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                        Some(QuestionOption { label, description })
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.pending_questions.push(PendingQuestion {
            id: id.to_string(),
            question: data.get("question").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            options,
            multi_select: data.get("multi_select").and_then(|v| v.as_bool()).unwrap_or(false),
            mode: data.get("mode").and_then(|v| v.as_str()).unwrap_or("blocking").to_string(),
            timeout_secs: data.get("timeout_secs").and_then(|v| v.as_u64()).map(|n| n.min(u64::from(u32::MAX)) as u32),
        });
        self.question_selected.clear();
        self.question_text.clear();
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
                let item_id = obj.get("item_id").and_then(|v| v.as_str()).unwrap_or("stream");
                let reasoning = obj.get("kind").and_then(|v| v.as_str()) == Some("reasoning");
                if !self.stream.contains_key(item_id) {
                    self.stream.insert(item_id.to_string(), StreamBuf::default());
                }
                let entry = self.stream.get_mut(item_id).expect("stream entry present");
                // Cached per-stream char count, reconciled when the buffer was
                // replaced/cleared outside this loop (byte lengths differ).
                let mut used = match self.stream_counts.get(item_id) {
                    Some(c) if c.text_len == entry.text.len() && c.reasoning_len == entry.reasoning.len() => c.chars,
                    _ => entry.text.chars().count() + entry.reasoning.chars().count(),
                };
                if used >= MAX_STREAM_CHARS {
                    return;
                }
                let room = MAX_STREAM_CHARS - used;
                let delta_chars = delta.chars().count();
                if delta_chars <= room {
                    // Common case: the whole chunk fits; no per-delta allocation.
                    if reasoning {
                        entry.reasoning.push_str(delta);
                    } else {
                        entry.text.push_str(delta);
                    }
                    used += delta_chars;
                } else {
                    let chunk: String = delta.chars().take(room).collect();
                    let added = chunk.chars().count();
                    if reasoning {
                        entry.reasoning.push_str(&chunk);
                    } else {
                        entry.text.push_str(&chunk);
                    }
                    used += added;
                }
                let text_len = entry.text.len();
                let reasoning_len = entry.reasoning.len();
                match self.stream_counts.get_mut(item_id) {
                    Some(c) => {
                        c.chars = used;
                        c.text_len = text_len;
                        c.reasoning_len = reasoning_len;
                    }
                    None => {
                        self.stream_counts.insert(item_id.to_string(), StreamCount { chars: used, text_len, reasoning_len });
                    }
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
                    persistable: obj.get("persistable").and_then(|v| v.as_bool()).unwrap_or(true),
                    task_id: obj.get("task_id").and_then(|v| v.as_str()).map(str::to_string),
                    risk: obj.get("risk").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string),
                    diff: obj.get("diff").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string),
                });
            }
            "task_update" => {
                if let Some(task) = obj.get("task") {
                    upsert_task(&mut self.orch, task);
                    if let Some(id) = task.get("id").and_then(|v| v.as_str()) {
                        if !self.orch.streams.contains_key(id) {
                            self.task_stream_counts.remove(id);
                        }
                    }
                }
            }
            "task_delta" => {
                if let (Some(delta), Some(tid)) = (obj.get("delta").and_then(|v| v.as_str()), obj.get("task_id").and_then(|v| v.as_str())) {
                    if !self.orch.streams.contains_key(tid) {
                        self.orch.streams.insert(tid.to_string(), String::new());
                    }
                    let entry = self.orch.streams.get_mut(tid).expect("task stream present");
                    let mut used = match self.task_stream_counts.get(tid) {
                        Some(c) if c.text_len == entry.len() => c.chars,
                        _ => entry.chars().count(),
                    };
                    let room = MAX_TASK_STREAM_CHARS.saturating_sub(used);
                    let delta_chars = delta.chars().count();
                    if delta_chars <= room {
                        entry.push_str(delta);
                        used += delta_chars;
                    } else {
                        let chunk: String = delta.chars().take(room).collect();
                        let added = chunk.chars().count();
                        entry.push_str(&chunk);
                        used += added;
                    }
                    let len = entry.len();
                    match self.task_stream_counts.get_mut(tid) {
                        Some(c) => {
                            c.chars = used;
                            c.text_len = len;
                            c.reasoning_len = 0;
                        }
                        None => {
                            self.task_stream_counts.insert(tid.to_string(), StreamCount { chars: used, text_len: len, reasoning_len: 0 });
                        }
                    }
                }
            }
            "event" => {
                if let Some(ev) = obj.get("event") {
                    self.apply_event(ev);
                }
            }
            "response" => {
                // Successful `user_question_request` / `consent_request` records
                // carry the pending request (sent with no outer request id).
                let cmd = obj.get("command").and_then(|v| v.as_str()).unwrap_or("");
                // Side-question records drive the separate side panel
                // (`NativeApp::handle_side_record`); they never toast in the main chat.
                if cmd.starts_with("side_question") {
                    return;
                }
                if obj.get("success").and_then(|v| v.as_bool()) != Some(false) {
                    match cmd {
                        "user_question_request" => {
                            if let Some(data) = obj.get("data") {
                                self.apply_question_request(data);
                            }
                        }
                        "consent_request" => {
                            if let Some(data) = obj.get("data") {
                                self.apply_consent_request(data);
                            }
                        }
                        _ => {}
                    }
                    return;
                }
                // `NativeApp` tells about these, or asks.
                if matches!(cmd, "change_revert" | "compact") {
                    return;
                }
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
                self.stream_counts.clear();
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
                // A reply may think and speak several times.
                let paragraphs = |kind: &str| {
                    let parts = blocks.iter().filter(|b| b["type"] == kind).filter_map(|b| b["text"].as_str());
                    parts.filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n\n")
                };
                let (text, reasoning) = (paragraphs("text"), paragraphs("reasoning"));
                for b in blocks.iter().filter(|b| b["type"] == "tool_call") {
                    if let Some(id) = b.get("id").and_then(|v| v.as_str()) {
                        let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("tool").to_string();
                        self.tool_names.insert(id.to_string(), name);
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
                self.stream_counts.clear();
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
                self.stream_counts.clear();
                self.pending_approvals.clear();
                self.pending_questions.clear();
                self.pending_consents.clear();
                self.question_selected.clear();
                self.question_text.clear();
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
            // PTC nested tool calls: surface denials/failures as a notice so a
            // blocked sub-call is visible in the timeline (successful sub-calls
            // stay in the Events tab; the outer run_code card shows the result).
            "ptc/dispatch" => {
                let status = d.get("result").and_then(|r| r.get("status")).and_then(|v| v.as_str()).unwrap_or("unknown");
                if status != "ok" {
                    let tool = get("tool");
                    let call_id = get("call_id");
                    let preview = d.get("result").and_then(|r| r.get("preview")).and_then(|v| v.as_str()).unwrap_or("").trim();
                    let reason = preview.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim().chars().take(200).collect::<String>()).unwrap_or_default();
                    let detail = if reason.is_empty() {
                        format!("tools.{tool} · {call_id} · {status}")
                    } else {
                        format!("tools.{tool} · {call_id} · {status} — {reason}")
                    };
                    self.push_notice(seq, if status == "denied" { NoticeLevel::Warn } else { NoticeLevel::Error }, "PTC sub-call failed", detail);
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
        assert!(s.pending_approvals[0].persistable, "a host that does not send the field allows both grants");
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
    fn approval_request_carries_optional_risk_and_diff() {
        let mut s = ChatState::new();
        s.apply_record(&json!({
            "type": "approval_request",
            "id": "req2",
            "call_id": "c2",
            "tool": "write",
            "action": "write",
            "resource": "a.rs",
            "rememberable": true,
            "risk": "high",
            "diff": "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n",
        }));
        let req = &s.pending_approvals[0];
        assert_eq!(req.risk.as_deref(), Some("high"));
        assert!(req.diff.as_deref().unwrap_or("").contains("+new"));
        // Absent fields stay None.
        s.apply_record(
            &json!({"type": "approval_request", "id": "req3", "call_id": "c3", "tool": "shell", "action": "run", "resource": "ls", "rememberable": true}),
        );
        let plain = &s.pending_approvals[1];
        assert!(plain.risk.is_none());
        assert!(plain.diff.is_none());
    }

    #[test]
    fn question_request_response_record_populates_pending_question() {
        let mut s = ChatState::new();
        s.apply_record(&json!({
            "type": "response",
            "command": "user_question_request",
            "success": true,
            "data": {
                "id": "q_c1",
                "question": "Pick one?",
                "options": [{"label": "A", "description": "first"}, {"label": "B"}],
                "multi_select": true,
                "mode": "blocking",
                "timeout_secs": 60
            }
        }));
        assert_eq!(s.pending_questions.len(), 1);
        let q = &s.pending_questions[0];
        assert_eq!(q.id, "q_c1");
        assert_eq!(q.question, "Pick one?");
        assert_eq!(q.options.len(), 2);
        assert_eq!(q.options[0].description.as_deref(), Some("first"));
        assert!(q.multi_select);
        assert_eq!(q.mode, "blocking");
        assert_eq!(q.timeout_secs, Some(60));
        // Duplicate delivery is deduped.
        s.apply_record(&json!({
            "type": "response",
            "command": "user_question_request",
            "success": true,
            "data": {"id": "q_c1", "question": "Pick one?"}
        }));
        assert_eq!(s.pending_questions.len(), 1);
        s.question_selected.push("A".into());
        s.question_text = "draft".into();
        s.answer_question("q_c1");
        assert!(s.pending_questions.is_empty());
        assert!(s.question_selected.is_empty());
        assert!(s.question_text.is_empty());
    }

    #[test]
    fn consent_request_record_populates_pending_consent() {
        let mut s = ChatState::new();
        let rec = json!({
            "type": "response",
            "command": "consent_request",
            "success": true,
            "data": {
                "request_id": "consent_c1",
                "app_id": "c:\\apps\\demo.exe",
                "app_name": "demo",
                "exe_path": "c:\\apps\\demo.exe",
                "reason": "click Save"
            }
        });
        s.apply_record(&rec);
        assert_eq!(s.pending_consents.len(), 1);
        let c = &s.pending_consents[0];
        assert_eq!(c.request_id, "consent_c1");
        assert_eq!(c.app_id, "c:\\apps\\demo.exe");
        assert_eq!(c.app_name, "demo");
        assert_eq!(c.exe_path, "c:\\apps\\demo.exe");
        assert_eq!(c.reason, "click Save");
        // Duplicate delivery is deduped by request id.
        s.apply_record(&rec);
        assert_eq!(s.pending_consents.len(), 1);
        // A missing `exe_path` falls back to `app_id`; a request without an id is ignored.
        s.apply_record(&json!({
            "type": "response", "command": "consent_request", "success": true,
            "data": {"request_id": "consent_c2", "app_id": "d:\\x.exe", "app_name": "x", "reason": "r"}
        }));
        assert_eq!(s.pending_consents[1].exe_path, "d:\\x.exe");
        s.apply_record(&json!({"type": "response", "command": "consent_request", "success": true, "data": {"app_id": "no-id"}}));
        assert_eq!(s.pending_consents.len(), 2);
        s.answer_consent("consent_c1");
        assert_eq!(s.pending_consents.len(), 1);
        assert_eq!(s.pending_consents[0].request_id, "consent_c2");
        // `turn/ended` clears any unanswered consent requests.
        s.apply_event(&ev(1, "turn/ended", json!({"outcome": "finished"})));
        assert!(s.pending_consents.is_empty());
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

    #[test]
    fn team_state_computes_unread_badges_and_open_tasks() {
        let mut s = TeamState::new();
        assert!(s.inbox_open, "the compact inbox is expanded by default");
        assert_eq!(s.user_unread(), 0);
        assert_eq!(s.unread_from("claude:a"), 0);
        assert_eq!(s.open_task_count(), 0);

        let msg = |id: &str, from: &str, to: Option<&str>, seq: u64| tea_team::BoardMessage {
            id: id.into(),
            from: from.into(),
            to: to.map(str::to_string),
            text: "hi".into(),
            kind: "note".into(),
            refs: vec![],
            ts: "2026-01-01T00:00:00Z".into(),
            seq,
        };
        let task = |id: &str, status: &str| -> tea_team::Task {
            serde_json::from_value(json!({
                "id": id, "title": "t", "description": "", "status": status, "owner": null,
                "deps": [], "priority": "normal", "tags": [], "files": [], "result": null,
                "created_by": "user", "created_seq": 1, "rev": 1, "comments": []
            }))
            .unwrap()
        };
        let mut state = tea_team::BoardState {
            messages: vec![
                msg("M-1", "claude:a", None, 2),            // broadcast from claude:a
                msg("M-2", "claude:a", Some("user"), 3),    // direct to user
                msg("M-3", "user", Some("claude:a"), 4),    // the user's own message
                msg("M-4", "codex:b", Some("claude:a"), 5), // direct to another member
            ],
            last_seq: 5,
            ..Default::default()
        };
        state.tasks.insert("T-1".into(), task("T-1", "todo"));
        state.tasks.insert("T-2".into(), task("T-2", "done"));
        s.loaded = Some(state);

        assert_eq!(s.user_unread(), 2, "broadcast + direct to the user; the user's own message is excluded");
        assert_eq!(s.unread_from("claude:a"), 2);
        assert_eq!(s.unread_from("codex:b"), 0, "codex:b wrote to claude:a, not the user");
        assert_eq!(unread_addressed_to(s.loaded.as_ref().unwrap(), "claude:a"), 2, "M-3 and M-4 are addressed to claude:a");
        assert_eq!(s.open_task_count(), 1, "done tasks are not open");

        s.loaded.as_mut().unwrap().read_cursors.insert("user".into(), 3);
        assert_eq!(s.user_unread(), 0, "messages up to the user's cursor are read");
        assert_eq!(s.unread_from("claude:a"), 0);
        assert_eq!(s.user_cursor(), 3);
    }

    #[test]
    fn quote_helpers_compose_blockquote_prefix_and_cap() {
        assert_eq!(blockquote_lines("one\ntwo"), "> one\n> two");
        assert_eq!(blockquote_lines("  padded  "), "> padded");
        assert_eq!(compose_prompt_text(None, "  hello "), "hello");
        assert_eq!(compose_prompt_text(Some("   "), "hello"), "hello", "a blank quote is ignored");
        assert_eq!(compose_prompt_text(Some("ref line"), "  my take "), "> ref line\n\nmy take");
        assert_eq!(compose_prompt_text(Some("a\nb"), ""), "> a\n> b", "an empty draft sends the quote alone");
        // The cap counts characters, never splitting a multi-byte scalar.
        let long = "界".repeat(MAX_QUOTE_CHARS + 25);
        let capped = clamp_quote(&long);
        assert_eq!(capped.chars().count(), MAX_QUOTE_CHARS);
        assert!(capped.chars().all(|c| c == '界'));
        assert_eq!(clamp_quote("   \n "), "");
        // Side-input quote prefixing replaces a leading quote but keeps a typed question.
        assert_eq!(prefix_quote_block("", "> new"), "> new\n\n");
        assert_eq!(prefix_quote_block("my question", "> new"), "> new\n\nmy question");
        assert_eq!(prefix_quote_block("> old\n\nmy question", "> new"), "> new\n\nmy question");
        assert_eq!(prefix_quote_block("> old", "> new"), "> new\n\n");
    }

    #[test]
    fn side_chat_streams_deltas_and_resolves_final_response() {
        let mut s = SideChatState::default();
        // Records from the main chat protocol are not claimed.
        assert!(!s.handle_record(&json!({"type": "response", "command": "prompt", "success": true})));
        assert!(!s.handle_record(&json!({"type": "event", "event": {}})));

        s.messages.push(SideMessage { question: "why?".into(), streaming: true, ..Default::default() });
        s.streaming = true;
        s.pending_id = Some("side_q_1".into());
        // Text and reasoning deltas append to the streaming message.
        assert!(s.handle_record(&json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "text", "delta": "Because "}})));
        assert!(s.handle_record(&json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "text", "delta": "it is."}})));
        assert!(s.handle_record(
            &json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "reasoning", "delta": "thinking"}})
        ));
        assert_eq!(s.messages[0].answer, "Because it is.");
        assert_eq!(s.messages[0].reasoning, "thinking");
        assert!(s.messages[0].streaming);
        // A response for another id is ignored, and cancel/reset acks are consumed silently.
        assert!(s.handle_record(
            &json!({"type": "response", "command": "side_question", "success": true, "id": "side_q_9", "data": {"answer": "nope", "cancelled": false}})
        ));
        assert!(s.messages[0].streaming, "mismatched id leaves the stream intact");
        assert_eq!(s.pending_id.as_deref(), Some("side_q_1"));
        assert!(s.handle_record(&json!({"type": "response", "command": "side_question_cancel", "success": true})));
        assert!(s.handle_record(&json!({"type": "response", "command": "side_question_reset", "success": true})));
        assert!(s.streaming && s.pending_id.is_some(), "acks alone do not resolve the stream");
        // Final response: the authoritative answer replaces the streamed text.
        assert!(s.handle_record(&json!({"type": "response", "command": "side_question", "success": true, "id": "side_q_1", "data": {"answer": "Because it is final.", "cancelled": false}})));
        assert_eq!(s.messages[0].answer, "Because it is final.");
        assert!(!s.messages[0].streaming);
        assert!(!s.messages[0].cancelled);
        assert!(!s.streaming);
        assert!(s.pending_id.is_none());

        // Cancelled response sets cancelled and keeps the partial answer.
        s.messages.push(SideMessage { question: "q2".into(), streaming: true, answer: "partial".into(), ..Default::default() });
        s.streaming = true;
        s.pending_id = Some("side_q_2".into());
        assert!(s.handle_record(
            &json!({"type": "response", "command": "side_question", "success": true, "id": "side_q_2", "data": {"answer": "partial", "cancelled": true}})
        ));
        assert!(s.messages[1].cancelled);
        assert!(!s.streaming);
        assert!(s.pending_id.is_none());

        // Failure response records the error.
        s.messages.push(SideMessage { question: "q3".into(), streaming: true, ..Default::default() });
        s.streaming = true;
        s.pending_id = Some("side_q_3".into());
        assert!(s.handle_record(&json!({"type": "response", "command": "side_question", "success": false, "id": "side_q_3", "error": "model unavailable"})));
        assert_eq!(s.messages[2].error.as_deref(), Some("model unavailable"));
        assert!(!s.messages[2].streaming);
        assert!(!s.streaming);
        assert!(s.pending_id.is_none());
        // A late delta with no streaming message is dropped.
        assert!(s.handle_record(&json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "text", "delta": "late"}})));
        assert_eq!(s.messages[2].answer, "", "late delta after the final response is dropped");
    }

    #[test]
    fn side_chat_reset_session_hides_panel_and_keeps_counter() {
        let mut s = SideChatState {
            open: true,
            next_seq: 4,
            width: 420.0,
            draft: "draft".into(),
            streaming: true,
            pending_id: Some("side_q_4".into()),
            ..Default::default()
        };
        s.messages.push(SideMessage { question: "q".into(), streaming: true, ..Default::default() });
        s.reset_session();
        assert!(!s.open, "a session switch hides the panel");
        assert!(s.messages.is_empty());
        assert!(s.draft.is_empty());
        assert!(!s.streaming);
        assert!(s.pending_id.is_none());
        assert_eq!(s.next_seq, 4, "question ids keep incrementing per app");
        assert_eq!(s.width, 420.0, "the chosen panel width survives a session switch");
    }

    #[test]
    fn side_question_records_never_toast_or_touch_the_main_chat() {
        let mut s = ChatState::new();
        s.apply_record(&json!({"type": "response", "command": "side_question", "success": false, "id": "side_q_1", "error": "boom"}));
        assert!(s.toasts.is_empty(), "a failed side question is shown in the side panel, not as a chat toast");
        s.apply_record(&json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "text", "delta": "x"}}));
        assert!(s.stream.is_empty());
        // Normal command failures still toast.
        s.apply_record(&json!({"type": "response", "command": "prompt", "success": false, "error": "turn already running"}));
        assert_eq!(s.toasts.len(), 1);
    }

    #[test]
    #[ignore = "perf bench: run explicitly"]
    fn perf_bench_stream_delta_quadratic() {
        use std::hint::black_box;
        use std::time::Instant;
        let delta = "0123456789";
        let rounds = 5usize;
        // 5000 stream deltas x 10 chars = 50k accumulated chars.
        let records: Vec<Value> = (0..5000)
            .map(|i| json!({"type": "stream_delta", "item_id": "a1", "kind": if i % 5 == 4 { "reasoning" } else { "text" }, "delta": delta}))
            .collect();
        let mut stream_times: Vec<std::time::Duration> = Vec::new();
        let mut chars = 0usize;
        for _ in 0..rounds {
            let mut s = ChatState::new();
            let t = Instant::now();
            for r in &records {
                s.apply_record(black_box(r));
            }
            stream_times.push(t.elapsed());
            let buf = &s.stream["a1"];
            chars = buf.text.chars().count() + buf.reasoning.chars().count();
        }
        stream_times.sort();
        println!("stream_delta 5000x10 chars: total_chars={} median={:.3} ms n={}", chars, stream_times[rounds / 2].as_secs_f64() * 1e3, rounds);
        // 5000 task deltas x 10 chars = 50k accumulated chars (cap 120k).
        let trecords: Vec<Value> = (0..5000).map(|_| json!({"type": "task_delta", "task_id": "t1", "delta": delta})).collect();
        let mut task_times: Vec<std::time::Duration> = Vec::new();
        let mut tchars = 0usize;
        for _ in 0..rounds {
            let mut s = ChatState::new();
            let t = Instant::now();
            for r in &trecords {
                s.apply_record(black_box(r));
            }
            task_times.push(t.elapsed());
            tchars = s.orch.streams.get("t1").map(|x| x.chars().count()).unwrap_or(0);
        }
        task_times.sort();
        println!("task_delta 5000x10 chars: total_chars={} median={:.3} ms n={}", tchars, task_times[rounds / 2].as_secs_f64() * 1e3, rounds);
    }
}
