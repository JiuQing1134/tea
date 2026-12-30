//! Public bus data types, validation limits and [`BusError`].

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Maximum length of a peer id in Unicode scalar values.
pub const MAX_PEER_ID_CHARS: usize = 200;
/// Maximum length of a peer display name in Unicode scalar values; longer
/// names are truncated.
pub const MAX_PEER_NAME_CHARS: usize = 200;
/// Maximum length of a provider string in Unicode scalar values; longer
/// providers are truncated.
pub const MAX_PROVIDER_CHARS: usize = 200;
/// Maximum length of the free-form `current_task` field in bytes (16 KiB).
pub const MAX_STATE_TEXT_BYTES: usize = 16 * 1024;
/// Maximum length of a progress step in Unicode scalar values; longer steps
/// are truncated.
pub const MAX_PROGRESS_STEP_CHARS: usize = 200;
/// Maximum length of `operation.tool` in Unicode scalar values; longer tool
/// names are truncated.
pub const MAX_OPERATION_TOOL_CHARS: usize = 200;
/// Maximum length of `operation.summary` in Unicode scalar values; longer
/// summaries are truncated.
pub const MAX_OPERATION_SUMMARY_CHARS: usize = 500;
/// Maximum length of `operation.resource` in Unicode scalar values; longer
/// resources are truncated.
pub const MAX_OPERATION_RESOURCE_CHARS: usize = 400;
/// Maximum number of tasks carried by one peer state.
pub const MAX_TASKS_PER_STATE: usize = 64;
/// Maximum length of a bus task id in Unicode scalar values.
pub const MAX_TASK_ID_CHARS: usize = 200;
/// Maximum length of a bus task title in Unicode scalar values; longer
/// titles are truncated.
pub const MAX_TASK_TITLE_CHARS: usize = 200;
/// Maximum length of a bus task status in Unicode scalar values; longer
/// statuses are truncated.
pub const MAX_TASK_STATUS_CHARS: usize = 64;
/// Maximum length of a message body in bytes (8 KiB).
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024;
/// Maximum length of a message kind in Unicode scalar values.
pub const MAX_MESSAGE_KIND_CHARS: usize = 32;
/// Maximum length of a transcript entry text in bytes (16 KiB); longer text
/// is truncated on a char boundary and ends with `…`.
pub const MAX_TRANSCRIPT_TEXT_BYTES: usize = 16 * 1024;
/// Maximum length of a transcript tool name in Unicode scalar values; longer
/// names are truncated.
pub const MAX_TOOL_NAME_CHARS: usize = 200;
/// Maximum number of recent transcript entries carried by one handoff (when
/// more are supplied, the most recent ones are kept).
pub const MAX_HANDOFF_RECENT: usize = 50;
/// Maximum number of file paths carried by one handoff.
pub const MAX_HANDOFF_FILES: usize = 64;
/// Maximum length of one handoff file path in Unicode scalar values.
pub const MAX_HANDOFF_FILE_CHARS: usize = 400;
/// Maximum length of a handoff task label in Unicode scalar values.
pub const MAX_HANDOFF_TASK_CHARS: usize = 200;
/// Maximum length of a handoff summary in bytes (16 KiB).
pub const MAX_HANDOFF_SUMMARY_BYTES: usize = 16 * 1024;
/// Maximum length of a handoff policy string in Unicode scalar values.
pub const MAX_POLICY_CHARS: usize = 200;
/// Recipient value meaning "broadcast to every peer".
pub const BROADCAST: &str = "*";
/// Default message kind when a caller leaves `kind` empty.
pub const DEFAULT_MESSAGE_KIND: &str = "note";
/// Kind of the message delivered to the target inbox by [`Bus::handoff`](crate::Bus::handoff).
pub const HANDOFF_MESSAGE_KIND: &str = "handoff";
/// Default peer lease in milliseconds (2 minutes): a peer that has not
/// published or heartbeated within this window is no longer considered live.
pub const DEFAULT_LEASE_MS: u64 = 120_000;

fn initial_transcript_seq() -> u64 {
    1
}

fn default_message_kind() -> String {
    DEFAULT_MESSAGE_KIND.to_string()
}

/// Lifecycle / activity status of a peer on the bus (wire format: snake_case).
///
/// Mirrors the canonical [`AgentState`](crate::AgentState) one-to-one (except
/// `Unknown`, which is published as `Offline`); see the `From` adapters in
/// `state.rs`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PeerStatus {
    /// Starting up, not yet available.
    Starting,
    /// Available, not currently executing work.
    #[default]
    Idle,
    /// Actively executing a task.
    Working,
    /// Blocked on an approval prompt.
    WaitingApproval,
    /// Blocked on a user question.
    WaitingInput,
    /// Paused (e.g. by the conflict coordinator), not executing work.
    Paused,
    /// Blocked on a dependency or external condition.
    Blocked,
    /// Finished its current assignment.
    Done,
    /// The last run failed.
    Failed,
    /// Stopped; the session may still be resumable.
    Stopped,
    /// Disconnected, removed, or no longer reporting.
    Offline,
}

impl PeerStatus {
    /// Canonical snake_case wire string.
    pub fn as_str(self) -> &'static str {
        match self {
            PeerStatus::Starting => "starting",
            PeerStatus::Idle => "idle",
            PeerStatus::Working => "working",
            PeerStatus::WaitingApproval => "waiting_approval",
            PeerStatus::WaitingInput => "waiting_input",
            PeerStatus::Paused => "paused",
            PeerStatus::Blocked => "blocked",
            PeerStatus::Done => "done",
            PeerStatus::Failed => "failed",
            PeerStatus::Stopped => "stopped",
            PeerStatus::Offline => "offline",
        }
    }

    /// Parse a canonical snake_case status; `None` for unknown strings.
    #[allow(clippy::should_implement_trait)] // inherent Option-returning helper requested by the API surface
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "starting" => Some(PeerStatus::Starting),
            "idle" => Some(PeerStatus::Idle),
            "working" => Some(PeerStatus::Working),
            "waiting_approval" => Some(PeerStatus::WaitingApproval),
            "waiting_input" => Some(PeerStatus::WaitingInput),
            "paused" => Some(PeerStatus::Paused),
            "blocked" => Some(PeerStatus::Blocked),
            "done" => Some(PeerStatus::Done),
            "failed" => Some(PeerStatus::Failed),
            "stopped" => Some(PeerStatus::Stopped),
            "offline" => Some(PeerStatus::Offline),
            _ => None,
        }
    }

    /// Whether this status refers to a reachable / reporting peer: every
    /// status except [`PeerStatus::Offline`].
    pub fn is_online(self) -> bool {
        self != PeerStatus::Offline
    }
}

/// Lenient deserializer for the `status` field of persisted [`PeerState`]
/// records: unknown wire strings (a newer writer, a hand-edited log, a
/// corrupted status) become [`PeerStatus::Offline`] instead of failing the
/// whole replay, and an unknown status is never treated as online.
fn deserialize_peer_status_lenient<'de, D>(deserializer: D) -> Result<PeerStatus, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.as_deref().and_then(PeerStatus::from_str).unwrap_or(PeerStatus::Offline))
}

impl fmt::Display for PeerStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for PeerStatus {
    type Err = BusError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        PeerStatus::from_str(s).ok_or_else(|| BusError::Invalid(format!("unknown peer status `{s}`")))
    }
}

/// Role of one chat transcript entry (wire format: snake_case).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptRole {
    /// Human (or agent acting as the user) input.
    #[default]
    User,
    /// Assistant text output.
    Assistant,
    /// Model reasoning / thinking trace.
    Reasoning,
    /// A tool invocation requested by the agent.
    ToolCall,
    /// The result returned by a tool invocation.
    ToolResult,
    /// Out-of-band notice (status change, system note, ...).
    Notice,
}

impl TranscriptRole {
    /// Canonical snake_case wire string.
    pub fn as_str(self) -> &'static str {
        match self {
            TranscriptRole::User => "user",
            TranscriptRole::Assistant => "assistant",
            TranscriptRole::Reasoning => "reasoning",
            TranscriptRole::ToolCall => "tool_call",
            TranscriptRole::ToolResult => "tool_result",
            TranscriptRole::Notice => "notice",
        }
    }

    /// Parse a canonical snake_case role; `None` for unknown strings.
    #[allow(clippy::should_implement_trait)] // inherent Option-returning helper requested by the API surface
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "user" => Some(TranscriptRole::User),
            "assistant" => Some(TranscriptRole::Assistant),
            "reasoning" => Some(TranscriptRole::Reasoning),
            "tool_call" => Some(TranscriptRole::ToolCall),
            "tool_result" => Some(TranscriptRole::ToolResult),
            "notice" => Some(TranscriptRole::Notice),
            _ => None,
        }
    }
}

impl fmt::Display for TranscriptRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for TranscriptRole {
    type Err = BusError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        TranscriptRole::from_str(s).ok_or_else(|| BusError::Invalid(format!("unknown transcript role `{s}`")))
    }
}

/// Progress of the current task reported by a peer.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Progress {
    /// Completed steps / units.
    #[serde(default)]
    pub done: u32,
    /// Total steps / units (`0` when unknown).
    #[serde(default)]
    pub total: u32,
    /// Human-readable description of the current step.
    #[serde(default)]
    pub step: Option<String>,
}

/// The tool operation a peer is currently executing.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Operation {
    /// Tool name (e.g. `bash`, `edit`, `Read`); must not be blank.
    #[serde(default)]
    pub tool: String,
    /// One-line human-readable summary of what the operation does.
    #[serde(default)]
    pub summary: String,
    /// Primary resource touched (path, URL, command target).
    #[serde(default)]
    pub resource: Option<String>,
    /// Unix epoch milliseconds when the operation started (`0` in input means
    /// "the bus clock").
    #[serde(default)]
    pub since_ms: u64,
}

/// A task as reported by a peer's own task list.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BusTask {
    /// Task id (unique within the peer's list, e.g. `T-3` or `todo-1`).
    #[serde(default)]
    pub id: String,
    /// Short title.
    #[serde(default)]
    pub title: String,
    /// Free-form status string (e.g. `todo`, `in_progress`, `done`).
    #[serde(default)]
    pub status: String,
    /// Peer id owning the task, if any.
    #[serde(default)]
    pub owner: Option<String>,
    /// Unix epoch milliseconds of the last update (`0` in input means "the
    /// bus clock").
    #[serde(default)]
    pub updated_ms: u64,
}

/// Aggregated token usage / cost reported by a peer.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UsageSummary {
    /// Input tokens consumed.
    #[serde(default)]
    pub tokens_in: u64,
    /// Output tokens produced.
    #[serde(default)]
    pub tokens_out: u64,
    /// Estimated cost in CNY, if known (must be finite and non-negative).
    #[serde(default)]
    pub cost_cny: Option<f64>,
}

/// Full state snapshot published by one peer.
///
/// [`Bus::publish_state`](crate::Bus::publish_state) upserts this record,
/// fills zero timestamps from the bus clock and derives `online` from `status`
/// (every status except [`PeerStatus::Offline`] is online).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PeerState {
    /// Unique peer id (also used as the event `actor`).
    #[serde(default)]
    pub peer: String,
    /// Agent vendor / kind (e.g. `tea`, `claude`, `codex`, `acp`); blank
    /// defaults to `"unknown"`.
    #[serde(default)]
    pub provider: String,
    /// Display name; blank defaults to the peer id.
    #[serde(default)]
    pub name: String,
    /// Current activity status. Deserialized leniently from persisted logs:
    /// unknown wire strings become [`PeerStatus::Offline`].
    #[serde(default, deserialize_with = "deserialize_peer_status_lenient")]
    pub status: PeerStatus,
    /// Task id or short description the peer is currently working on.
    #[serde(default)]
    pub current_task: Option<String>,
    /// Progress of the current task.
    #[serde(default)]
    pub progress: Option<Progress>,
    /// Operation currently being executed by the peer.
    #[serde(default)]
    pub operation: Option<Operation>,
    /// The peer's own task list (at most [`MAX_TASKS_PER_STATE`] tasks).
    #[serde(default)]
    pub tasks: Vec<BusTask>,
    /// Token usage / cost summary.
    #[serde(default)]
    pub usage: Option<UsageSummary>,
    /// Whether the peer is online (derived from `status` on publish).
    #[serde(default)]
    pub online: bool,
    /// Unix epoch milliseconds of the last state change (`0` in input means
    /// "the bus clock").
    #[serde(default)]
    pub updated_ms: u64,
    /// Unix epoch milliseconds when the peer last published or heartbeated.
    #[serde(default)]
    pub last_seen_ms: u64,
}

impl PeerState {
    /// Whether this peer holds a live lease at `now_ms` with duration `ttl_ms`.
    ///
    /// A peer is live when it is `online`, its status is not
    /// [`PeerStatus::Offline`], and its last report is at most `ttl_ms` old:
    /// `now_ms.saturating_sub(last_seen_ms) <= ttl_ms`. When `last_seen_ms` is
    /// zero, `updated_ms` is used as the fallback timestamp; when both are
    /// zero the peer is not live.
    pub fn is_live(&self, now_ms: u64, ttl_ms: u64) -> bool {
        if !self.online || self.status == PeerStatus::Offline {
            return false;
        }
        let seen = if self.last_seen_ms != 0 { self.last_seen_ms } else { self.updated_ms };
        seen != 0 && now_ms.saturating_sub(seen) <= ttl_ms
    }
}

/// One chat transcript entry.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TranscriptEntry {
    /// Globally increasing sequence number assigned by the bus on append
    /// (`0` in input, ignored).
    #[serde(default)]
    pub seq: u64,
    /// Peer that produced the entry (filled from the `peer` argument on append).
    #[serde(default)]
    pub peer: String,
    /// Unix epoch milliseconds (`0` in input means "the bus clock").
    #[serde(default)]
    pub ts_ms: u64,
    /// Entry role.
    #[serde(default)]
    pub role: TranscriptRole,
    /// Entry text (at most [`MAX_TRANSCRIPT_TEXT_BYTES`]; longer text is
    /// truncated on a char boundary and ends with `…`).
    #[serde(default)]
    pub text: String,
    /// Tool name for `tool_call` / `tool_result` entries.
    #[serde(default)]
    pub tool: Option<String>,
}

/// A direct (`to = peer`) or broadcast (`to = "*"`) message on the bus.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BusMessage {
    /// Sequential id `M-1`, `M-2`, ... (assigned by the bus on send).
    #[serde(default)]
    pub id: String,
    /// Sender peer id.
    #[serde(default)]
    pub from: String,
    /// Recipient peer id, or `*` for a broadcast. An empty `to` in input is
    /// normalized to `*`.
    #[serde(default)]
    pub to: String,
    /// Message body (non-blank, at most [`MAX_MESSAGE_BYTES`]).
    #[serde(default)]
    pub text: String,
    /// Unix epoch milliseconds (`0` in input means "the bus clock").
    #[serde(default)]
    pub ts_ms: u64,
    /// Free-form kind (`note` when empty; `handoff` is used by handoffs).
    #[serde(default = "default_message_kind")]
    pub kind: String,
}

impl Default for BusMessage {
    fn default() -> Self {
        BusMessage { id: String::new(), from: String::new(), to: String::new(), text: String::new(), ts_ms: 0, kind: default_message_kind() }
    }
}

/// A handoff package: a task plus recent context, files, token budget and
/// policy handed from one peer to another.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Handoff {
    /// Sequential id `H-1`, `H-2`, ... (assigned by the bus on handoff).
    #[serde(default)]
    pub id: String,
    /// Sender peer id.
    #[serde(default)]
    pub from: String,
    /// Target peer id (must be a specific peer, never `*`).
    #[serde(default)]
    pub to: String,
    /// Task label being handed over (non-blank, <= 200 chars).
    #[serde(default)]
    pub task: String,
    /// Summary of the work so far (non-blank, <= 16 KiB).
    #[serde(default)]
    pub summary: String,
    /// Recent transcript entries carried as context (capped to the most
    /// recent [`MAX_HANDOFF_RECENT`] entries; entry `seq` values are kept).
    #[serde(default)]
    pub recent: Vec<TranscriptEntry>,
    /// Related workspace files (<= 64 entries, each <= 400 chars).
    #[serde(default)]
    pub files: Vec<String>,
    /// Token budget granted to the receiving agent, if any.
    #[serde(default)]
    pub budget_tokens: Option<u64>,
    /// Permission / policy hint (e.g. `read-only`, `workspace-write`).
    #[serde(default)]
    pub policy: Option<String>,
    /// Unix epoch milliseconds (`0` in input means "the bus clock").
    #[serde(default)]
    pub ts_ms: u64,
}

/// Full bus projection, deterministically replayed from `bus.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BusState {
    /// Known peers keyed by peer id (offline peers are kept).
    #[serde(default)]
    pub peers: BTreeMap<String, PeerState>,
    /// All messages ordered by message id (`M-1`, `M-2`, ...).
    #[serde(default)]
    pub messages: Vec<BusMessage>,
    /// All handoffs ordered by handoff id (`H-1`, `H-2`, ...).
    #[serde(default)]
    pub handoffs: Vec<Handoff>,
    /// Next transcript sequence number to assign (`1` for an empty bus).
    #[serde(default = "initial_transcript_seq")]
    pub next_transcript_seq: u64,
}

impl Default for BusState {
    fn default() -> Self {
        BusState { peers: BTreeMap::new(), messages: Vec::new(), handoffs: Vec::new(), next_transcript_seq: initial_transcript_seq() }
    }
}

/// Errors returned by bus operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum BusError {
    /// Filesystem failure (message includes the path and OS error).
    Io(String),
    /// Malformed log line or event payload / serialization failure.
    Json(String),
    /// Input failed validation.
    Invalid(String),
    /// The referenced peer does not exist.
    NotFound(String),
}

impl fmt::Display for BusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BusError::Io(msg) => write!(f, "bus I/O error: {msg}"),
            BusError::Json(msg) => write!(f, "bus JSON error: {msg}"),
            BusError::Invalid(msg) => write!(f, "invalid bus input: {msg}"),
            BusError::NotFound(msg) => write!(f, "bus: not found: {msg}"),
        }
    }
}

impl std::error::Error for BusError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_status_wire_strings_and_roundtrip() {
        let cases = [
            (PeerStatus::Starting, "starting"),
            (PeerStatus::Idle, "idle"),
            (PeerStatus::Working, "working"),
            (PeerStatus::WaitingApproval, "waiting_approval"),
            (PeerStatus::WaitingInput, "waiting_input"),
            (PeerStatus::Paused, "paused"),
            (PeerStatus::Blocked, "blocked"),
            (PeerStatus::Done, "done"),
            (PeerStatus::Failed, "failed"),
            (PeerStatus::Stopped, "stopped"),
            (PeerStatus::Offline, "offline"),
        ];
        for (status, wire) in cases {
            assert_eq!(status.as_str(), wire);
            assert_eq!(PeerStatus::from_str(wire), Some(status));
            assert_eq!(status.is_online(), status != PeerStatus::Offline);
            assert_eq!(serde_json::to_string(&status).unwrap(), format!("\"{wire}\""));
            assert_eq!(serde_json::from_str::<PeerStatus>(&format!("\"{wire}\"")).unwrap(), status);
            assert_eq!(wire.parse::<PeerStatus>().unwrap(), status);
        }
        assert_eq!(PeerStatus::default(), PeerStatus::Idle);
        assert_eq!(PeerStatus::from_str("waiting"), None);
        assert!(serde_json::from_str::<PeerStatus>("\"waiting\"").is_err());
        assert!("waiting".parse::<PeerStatus>().is_err());
    }

    #[test]
    fn peer_state_status_deserializes_leniently_but_never_as_online() {
        // Old logs keep parsing with the exact same variants.
        for wire in ["starting", "idle", "working", "waiting_approval", "waiting_input", "paused", "blocked", "done", "failed", "stopped", "offline"] {
            let state: PeerState = serde_json::from_str(&format!(r#"{{"peer":"p","status":"{wire}"}}"#)).unwrap();
            assert_eq!(state.status.as_str(), wire);
        }
        // Unknown wire strings (a newer writer or a corrupted line) fall back
        // to Offline instead of failing the replay, and never stay online.
        for raw in ["\"waiting\"", "\"cancelled\"", "\"future_state\"", "\"\"", "null"] {
            let state: PeerState = serde_json::from_str(&format!(r#"{{"peer":"p","status":{raw},"online":true}}"#)).unwrap();
            assert_eq!(state.status, PeerStatus::Offline, "{raw}");
            assert_eq!(crate::AgentState::from(state.status), crate::AgentState::Offline);
        }
        // A missing status field still defaults to Idle.
        let state: PeerState = serde_json::from_str(r#"{"peer":"p"}"#).unwrap();
        assert_eq!(state.status, PeerStatus::Idle);
    }

    #[test]
    fn transcript_role_wire_strings_and_roundtrip() {
        let cases = [
            (TranscriptRole::User, "user"),
            (TranscriptRole::Assistant, "assistant"),
            (TranscriptRole::Reasoning, "reasoning"),
            (TranscriptRole::ToolCall, "tool_call"),
            (TranscriptRole::ToolResult, "tool_result"),
            (TranscriptRole::Notice, "notice"),
        ];
        for (role, wire) in cases {
            assert_eq!(role.as_str(), wire);
            assert_eq!(TranscriptRole::from_str(wire), Some(role));
            assert_eq!(serde_json::to_string(&role).unwrap(), format!("\"{wire}\""));
            assert_eq!(serde_json::from_str::<TranscriptRole>(&format!("\"{wire}\"")).unwrap(), role);
            assert_eq!(wire.parse::<TranscriptRole>().unwrap(), role);
        }
        assert_eq!(TranscriptRole::from_str("tool-call"), None);
        assert!(serde_json::from_str::<TranscriptRole>("\"system\"").is_err());
        assert!("system".parse::<TranscriptRole>().is_err());
    }

    #[test]
    fn defaults_and_partial_json_deserialization() {
        let empty = BusState::default();
        assert_eq!(empty.next_transcript_seq, 1);
        assert!(empty.peers.is_empty() && empty.messages.is_empty() && empty.handoffs.is_empty());
        let parsed: BusState = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, BusState::default());

        let msg: BusMessage = serde_json::from_str(r#"{"from":"a","text":"hi"}"#).unwrap();
        assert_eq!(msg.kind, "note");
        assert_eq!(msg.to, "");
        assert_eq!(msg.id, "");
        assert_eq!(msg.ts_ms, 0);
        assert_eq!(BusMessage::default().kind, "note");
        let custom: BusMessage = serde_json::from_str(r#"{"from":"a","to":"b","text":"hi","kind":"question"}"#).unwrap();
        assert_eq!(custom.kind, "question");

        let partial: PeerState = serde_json::from_str(r#"{"peer":"p","status":"waiting_input"}"#).unwrap();
        assert_eq!(partial.status, PeerStatus::WaitingInput);
        assert_eq!(partial.provider, "");
        assert!(!partial.online);
        assert!(partial.tasks.is_empty() && partial.current_task.is_none());

        let entry: TranscriptEntry = serde_json::from_str(r#"{"role":"tool_call","text":"ls","tool":"bash"}"#).unwrap();
        assert_eq!(entry.role, TranscriptRole::ToolCall);
        assert_eq!(entry.seq, 0);
        assert_eq!(entry.tool.as_deref(), Some("bash"));

        let handoff: Handoff = serde_json::from_str(r#"{"from":"a","to":"b","task":"t","summary":"s"}"#).unwrap();
        assert!(handoff.recent.is_empty() && handoff.files.is_empty());
        assert_eq!(handoff.budget_tokens, None);

        let state: BusState = serde_json::from_str(r#"{"next_transcript_seq":7}"#).unwrap();
        assert_eq!(state.next_transcript_seq, 7);
    }

    #[test]
    fn peer_state_is_live_boundaries() {
        assert_eq!(DEFAULT_LEASE_MS, 120_000);
        let mut state = PeerState { peer: "p".into(), status: PeerStatus::Working, online: true, last_seen_ms: 1_000, updated_ms: 900, ..Default::default() };
        assert!(state.is_live(1_000, 500), "fresh peer is live");
        assert!(state.is_live(1_200, 500), "peer within the ttl is live");
        assert!(state.is_live(1_500, 500), "exactly at the ttl boundary is still live");
        assert!(!state.is_live(1_501, 500), "one ms past the ttl is expired");
        assert!(state.is_live(0, 500), "a clock before last_seen saturates to zero");
        assert!(state.is_live(1_000, 0), "zero ttl is live only at the same instant");
        assert!(!state.is_live(1_001, 0), "zero ttl expires one ms later");

        // Zero last_seen_ms falls back to updated_ms.
        state.last_seen_ms = 0;
        assert!(state.is_live(1_400, 500), "fallback to updated_ms");
        assert!(!state.is_live(1_401, 500), "fallback boundary");

        // Both timestamps zero -> never live.
        state.updated_ms = 0;
        assert!(!state.is_live(0, u64::MAX));
        assert!(!state.is_live(u64::MAX, 500));

        // Offline / non-online peers are never live, even with a fresh timestamp.
        state.last_seen_ms = 1_000;
        state.updated_ms = 1_000;
        state.status = PeerStatus::Offline;
        assert!(!state.is_live(1_000, 500));
        state.status = PeerStatus::Idle;
        state.online = false;
        assert!(!state.is_live(1_000, 500));

        // Every non-offline status is live while online and within the ttl.
        state.online = true;
        for status in [
            PeerStatus::Starting,
            PeerStatus::Idle,
            PeerStatus::Working,
            PeerStatus::WaitingApproval,
            PeerStatus::WaitingInput,
            PeerStatus::Paused,
            PeerStatus::Blocked,
            PeerStatus::Done,
            PeerStatus::Failed,
            PeerStatus::Stopped,
        ] {
            state.status = status;
            assert!(state.is_live(1_500, 500), "{status}");
            assert!(!state.is_live(1_501, 500), "{status}");
        }
    }

    #[test]
    fn error_display_is_prefixed() {
        assert_eq!(BusError::Io("x".into()).to_string(), "bus I/O error: x");
        assert_eq!(BusError::Json("x".into()).to_string(), "bus JSON error: x");
        assert_eq!(BusError::Invalid("x".into()).to_string(), "invalid bus input: x");
        assert_eq!(BusError::NotFound("x".into()).to_string(), "bus: not found: x");
    }
}
