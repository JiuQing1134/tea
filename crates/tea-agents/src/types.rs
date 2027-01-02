//! Shared data model for the multi-agent hub. Everything here is plain serde data so
//! the CLI (`te agents --json`), the native UI and the worker thread share one shape.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Canonical agent lifecycle state shared with the interop bus and team board
/// (defined in `tea-bus`, re-exported here for hub consumers).
pub use tea_bus::{AgentState, PauseReason};

/// Which agent runtime owns a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Tea,
    Claude,
    Codex,
    /// Any ACP-speaking CLI from the agent catalog (Gemini CLI, OpenCode, Goose, …).
    Acp,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Tea => "tea",
            Provider::Claude => "claude",
            Provider::Codex => "codex",
            Provider::Acp => "acp",
        }
    }
    pub fn display_name(self) -> &'static str {
        match self {
            Provider::Tea => "Tea",
            Provider::Claude => "Claude Code",
            Provider::Codex => "Codex",
            Provider::Acp => "ACP",
        }
    }
    pub fn badge(self) -> &'static str {
        match self {
            Provider::Tea => "TEA",
            Provider::Claude => "CLAUDE",
            Provider::Codex => "CODEX",
            Provider::Acp => "ACP",
        }
    }
    pub fn from_key(key: &str) -> Option<Self> {
        match key.split(':').next()? {
            "tea" => Some(Provider::Tea),
            "claude" => Some(Provider::Claude),
            "codex" => Some(Provider::Codex),
            "acp" => Some(Provider::Acp),
            _ => None,
        }
    }
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "tea" => Ok(Provider::Tea),
            "claude" | "claude-code" | "claude_code" => Ok(Provider::Claude),
            "codex" => Ok(Provider::Codex),
            "acp" | "acp-agent" => Ok(Provider::Acp),
            other => Err(format!("unknown agent provider: {other} (expected tea|claude|codex|acp)")),
        }
    }
}

/// Composite hub key: `<provider>:<native id>` (session id, thread id or Tea session id).
pub fn agent_key(provider: Provider, native_id: &str) -> String {
    format!("{}:{}", provider.as_str(), native_id)
}

/// Coarse lifecycle state shown in the fleet list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Working,
    Idle,
    WaitingApproval,
    WaitingInput,
    Stopped,
    Failed,
    /// Known from history only; no live process or control channel.
    Offline,
    #[default]
    Unknown,
}

impl AgentStatus {
    pub fn label(self) -> &'static str {
        match self {
            AgentStatus::Working => "Working",
            AgentStatus::Idle => "Idle",
            AgentStatus::WaitingApproval => "Needs approval",
            AgentStatus::WaitingInput => "Needs input",
            AgentStatus::Stopped => "Stopped",
            AgentStatus::Failed => "Failed",
            AgentStatus::Offline => "Offline",
            AgentStatus::Unknown => "Unknown",
        }
    }
    /// It is at work, or waits for the user in the middle of it.
    pub fn is_occupied(self) -> bool {
        self.is_busy() || matches!(self, AgentStatus::WaitingApproval | AgentStatus::WaitingInput)
    }

    pub fn is_busy(self) -> bool {
        matches!(self, AgentStatus::Working)
    }
    pub fn is_live(self) -> bool {
        matches!(self, AgentStatus::Working | AgentStatus::Idle | AgentStatus::WaitingApproval | AgentStatus::WaitingInput)
    }
    pub fn needs_attention(self) -> bool {
        matches!(self, AgentStatus::WaitingApproval | AgentStatus::WaitingInput | AgentStatus::Failed)
    }
    /// Sort order: attention-needing and working agents first, history last.
    pub fn priority(self) -> u8 {
        match self {
            AgentStatus::WaitingApproval | AgentStatus::WaitingInput => 0,
            AgentStatus::Failed => 1,
            AgentStatus::Working => 2,
            AgentStatus::Idle => 3,
            AgentStatus::Stopped => 4,
            AgentStatus::Unknown => 5,
            AgentStatus::Offline => 6,
        }
    }
}

impl From<AgentStatus> for AgentState {
    /// Exhaustive hub status -> canonical state mapping. Every existing hub
    /// status maps faithfully: `WaitingInput` is preserved (not folded into
    /// `WaitingApproval`), and `Unknown` stays `Unknown` (which the bus
    /// adapter projects to `Offline`, never an online `Idle`).
    fn from(status: AgentStatus) -> Self {
        match status {
            AgentStatus::Working => AgentState::Working,
            AgentStatus::Idle => AgentState::Idle,
            AgentStatus::WaitingApproval => AgentState::WaitingApproval,
            AgentStatus::WaitingInput => AgentState::WaitingInput,
            AgentStatus::Stopped => AgentState::Stopped,
            AgentStatus::Failed => AgentState::Failed,
            AgentStatus::Offline => AgentState::Offline,
            AgentStatus::Unknown => AgentState::Unknown,
        }
    }
}

/// What the hub is allowed to do with a discovered agent. Derived from live discovery
/// and the adapter's safety rules, never guessed by the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Capabilities {
    /// Can send a follow-up prompt (new turn).
    pub follow_up: bool,
    /// Can send while a turn is running. `steer_interrupts` tells whether this stops
    /// the current turn first (Claude background) or injects mid-turn (Codex).
    pub steer: bool,
    pub steer_interrupts: bool,
    /// Can interrupt / stop the current run.
    pub interrupt: bool,
    /// Can stop a managed background process (conversation is kept).
    pub stop: bool,
    /// Can fork / copy the conversation into a Tea-managed continuation.
    pub fork: bool,
    /// Sending a prompt creates a new (managed) session instead of continuing the
    /// original id. Set for sessions that may still be written by another process.
    pub fork_required: bool,
    /// Follow-ups continue the same native session id.
    pub same_session: bool,
}

impl Capabilities {
    pub fn read_only() -> Self {
        Self::default()
    }
    pub fn any_control(&self) -> bool {
        self.follow_up || self.steer || self.interrupt || self.stop || self.fork
    }
}

/// Git worktree allocated to a hub-spawned agent for isolated edits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WorktreeInfo {
    pub id: String,
    /// Main repository root (the workspace the user opened).
    pub repo_root: String,
    /// Worktree directory the agent runs in (`<repo>/.tea/worktrees/agents/<id>`).
    pub path: String,
    /// Branch checked out in the worktree (`tea/agent-<id>`).
    pub branch: String,
    /// Commit the worktree branched from.
    pub base_ref: String,
    pub created_at: i64,
}

/// Overlap detected by the hub's merge coordinator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ConflictInfo {
    /// Repository-relative (worktree) or workspace-relative (shared) path.
    pub path: String,
    /// Agents that changed the same path.
    pub agents: Vec<String>,
    /// `shared_write` (same working directory, later writer paused) or `merge_risk`
    /// (isolated worktrees; merging both changes will conflict).
    pub kind: String,
    /// The later writer, when it could be identified.
    pub later: Option<String>,
    /// True while a `shared_write` later writer is paused.
    pub paused: bool,
    pub message: String,
}

impl ConflictInfo {
    pub fn key(&self) -> String {
        format!("{}|{}", self.kind, self.path)
    }
}

/// One agent row in the fleet list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgentSummary {
    pub key: String,
    pub provider: Provider,
    /// Session id / thread id / Tea session id.
    pub native_id: String,
    /// Catalog id for ACP agents (`gemini`, `opencode`, `goose`, …); `None` otherwise.
    pub agent_id: Option<String>,
    /// Claude background short id (`backgrounded · abc12345`), used by `stop`/`rm`.
    pub short_id: Option<String>,
    pub title: String,
    /// First user prompt / preview text.
    pub preview: String,
    /// Workspace / process cwd.
    pub workspace: Option<String>,
    pub model: Option<String>,
    pub status: AgentStatus,
    /// Raw status detail from the adapter (`working`, `idle`, `stopped`, `vscode`, …).
    pub state_detail: Option<String>,
    pub started_at: Option<i64>,
    pub updated_at: Option<i64>,
    /// Seen through a live control plane (Claude agents JSON, Codex runtime, Tea log).
    pub live: bool,
    /// Spawned or adopted by this Tea hub (persisted across refreshes).
    pub managed: bool,
    /// `interactive`, `background`, `vscode`, `cli`, `tea`, `transcript`, …
    pub source: String,
    pub capabilities: Capabilities,
    pub last_assistant: String,
    pub pending_approvals: u32,
    /// Isolated git worktree assigned at spawn (None for shared-workspace agents).
    pub worktree: Option<WorktreeInfo>,
    /// True while the conflict coordinator has paused this agent's future prompts.
    pub paused: bool,
    /// Human-readable pause/conflict reason.
    pub conflict_note: Option<String>,
    /// Structured pause reason when the conflict coordinator paused this agent.
    pub pause_reason: Option<PauseReason>,
    #[serde(skip)]
    pub transcript_path: Option<PathBuf>,
}

impl AgentSummary {
    pub fn display_title(&self) -> String {
        let t = self.title.trim();
        if !t.is_empty() {
            return t.to_string();
        }
        let p = self.preview.trim().lines().next().unwrap_or("").trim();
        if !p.is_empty() {
            return crate::util::truncate_chars(p, 80);
        }
        let id = if self.native_id.len() > 12 { &self.native_id[..12] } else { &self.native_id };
        format!("{} {id}", self.provider.display_name())
    }
    pub fn workspace_label(&self) -> String {
        let Some(ws) = self.workspace.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return String::new();
        };
        let ws = ws.replace('\\', "/");
        let trimmed = ws.trim_end_matches('/');
        trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
    }
    pub fn snippet(&self) -> String {
        let candidate = if !self.last_assistant.trim().is_empty() { &self.last_assistant } else { &self.preview };
        crate::util::truncate_chars(&crate::util::collapse_ws(candidate), 120)
    }
    /// Canonical lifecycle state: a conflict-paused agent is [`AgentState::Paused`]
    /// regardless of its coarse [`AgentStatus`]; otherwise the status maps
    /// one-to-one.
    pub fn canonical_state(&self) -> AgentState {
        if self.paused {
            AgentState::Paused
        } else {
            AgentState::from(self.status)
        }
    }
}

/// Normalized timeline event kinds rendered by the native UI and CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentEventKind {
    User,
    Assistant,
    Reasoning,
    ToolCall,
    ToolResult,
    Approval,
    Notice,
    Error,
}

impl AgentEventKind {
    pub fn label(self) -> &'static str {
        match self {
            AgentEventKind::User => "User",
            AgentEventKind::Assistant => "Assistant",
            AgentEventKind::Reasoning => "Reasoning",
            AgentEventKind::ToolCall => "Tool",
            AgentEventKind::ToolResult => "Result",
            AgentEventKind::Approval => "Approval",
            AgentEventKind::Notice => "Notice",
            AgentEventKind::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentEvent {
    pub id: String,
    pub kind: AgentEventKind,
    /// Tool name / notice heading.
    pub title: Option<String>,
    pub text: String,
    /// Extra payload (tool input / output); may be multi-line.
    pub detail: Option<String>,
    pub is_error: bool,
    /// Unix seconds when known.
    pub timestamp: Option<i64>,
    /// Event still belongs to the in-flight turn.
    pub live: bool,
}

impl AgentEvent {
    pub fn new(id: impl Into<String>, kind: AgentEventKind, text: impl Into<String>) -> Self {
        Self { id: id.into(), kind, title: None, text: text.into(), detail: None, is_error: false, timestamp: None, live: false }
    }
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
    pub fn with_ts(mut self, ts: Option<i64>) -> Self {
        self.timestamp = ts;
        self
    }
    pub fn error(mut self) -> Self {
        self.is_error = true;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgentTimeline {
    pub key: String,
    pub events: Vec<AgentEvent>,
    /// Number of events parsed in the examined window (before the display cap).
    pub total_events: usize,
    /// Older content was omitted (tail window or display cap).
    pub truncated: bool,
    pub updated_at: i64,
    pub turn_open: bool,
}

/// A pending server-side approval request (currently Codex app-server only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub key: String,
    pub request_id: String,
    pub method: String,
    pub title: String,
    pub detail: String,
}

/// Supervisor directive: a goal Tea keeps the agent working toward until done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Directive {
    pub goal: String,
    pub auto_continue: bool,
    pub max_nudges: u32,
    pub nudges: u32,
    pub active: bool,
    pub completed: bool,
    #[serde(skip)]
    pub last_busy: bool,
}

impl Default for Directive {
    fn default() -> Self {
        Self { goal: String::new(), auto_continue: true, max_nudges: 8, nudges: 0, active: false, completed: false, last_busy: false }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HubSnapshot {
    pub agents: Vec<AgentSummary>,
    pub approvals: Vec<PendingApproval>,
    pub directives: Vec<(String, Directive)>,
    pub warnings: Vec<String>,
    /// File-level overlaps detected by the hub's merge coordinator.
    pub conflicts: Vec<ConflictInfo>,
}

/// Commands accepted by the hub worker thread.
#[derive(Debug, Clone)]
pub enum HubCommand {
    Refresh,
    LoadTimeline {
        key: String,
    },
    Send {
        key: String,
        text: String,
        force: bool,
    },
    Interrupt {
        key: String,
    },
    Stop {
        key: String,
    },
    Spawn {
        provider: Provider,
        agent_id: Option<String>,
        cwd: String,
        prompt: String,
        model: Option<String>,
        permission: Option<String>,
        /// Git worktree isolation: Some(true) requires a git repo with a commit,
        /// Some(false) disables, None = auto (isolate when the workspace is a git repo).
        isolate: Option<bool>,
    },
    SetDirective {
        key: String,
        goal: String,
        auto_continue: bool,
        max_nudges: u32,
    },
    ClearDirective {
        key: String,
    },
    AnswerApproval {
        key: String,
        request_id: String,
        decision: String,
    },
    /// Unified diff (`git diff HEAD`-equivalent) of an agent's isolated worktree.
    AgentDiff {
        key: String,
    },
    /// Apply an isolated worktree's full delta to the clean main workspace.
    AgentApply {
        key: String,
    },
    /// CI-verified merge: replay the patch in a temporary integration worktree, run checks,
    /// then land it on the main workspace (optionally committing).
    AgentMerge {
        key: String,
        checks: Vec<String>,
        commit: bool,
        timeout_secs: u64,
    },
    /// Remove an isolated worktree (and its branch).
    AgentCleanup {
        key: String,
        force: bool,
    },
    /// Merge main into an isolated agent branch so conflicts surface in its worktree
    /// (`abort` cancels an in-progress sync merge).
    SyncAgent {
        key: String,
        abort: bool,
    },
    /// Clear a conflict pause on an agent.
    ResumeAgent {
        key: String,
    },
    Shutdown,
}

impl HubCommand {
    pub fn kind(&self) -> &'static str {
        match self {
            HubCommand::Refresh => "refresh",
            HubCommand::LoadTimeline { .. } => "load_timeline",
            HubCommand::Send { .. } => "send",
            HubCommand::Interrupt { .. } => "interrupt",
            HubCommand::Stop { .. } => "stop",
            HubCommand::Spawn { .. } => "spawn",
            HubCommand::SetDirective { .. } => "set_directive",
            HubCommand::ClearDirective { .. } => "clear_directive",
            HubCommand::AnswerApproval { .. } => "answer_approval",
            HubCommand::AgentDiff { .. } => "agent_diff",
            HubCommand::AgentApply { .. } => "agent_apply",
            HubCommand::AgentMerge { .. } => "agent_merge",
            HubCommand::AgentCleanup { .. } => "agent_cleanup",
            HubCommand::SyncAgent { .. } => "agent_sync",
            HubCommand::ResumeAgent { .. } => "resume_agent",
            HubCommand::Shutdown => "shutdown",
        }
    }
}

/// Events emitted by [`Hub`] runs for the native UI / bridge.
#[derive(Debug, Clone)]
pub enum HubEvent {
    Snapshot(HubSnapshot),
    Timeline(AgentTimeline),
    /// Full diff of an isolated agent's worktree (response to `AgentDiff`).
    Diff {
        key: String,
        diff: String,
    },
    Directive {
        key: String,
        directive: Option<Directive>,
    },
    Focus {
        key: String,
    },
    Status {
        text: String,
    },
    Toast {
        level: String,
        text: String,
    },
    Error(String),
}

/// Result of a send / spawn request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SendOutcome {
    pub key: String,
    pub provider: Provider,
    pub queued: bool,
    pub forked: bool,
    pub short_id: Option<String>,
    /// Isolated worktree created for this spawn, when isolation was enabled.
    pub worktree: Option<WorktreeInfo>,
    pub message: String,
}

impl Default for SendOutcome {
    fn default() -> Self {
        Self { key: String::new(), provider: Provider::Tea, queued: false, forked: false, short_id: None, worktree: None, message: String::new() }
    }
}

/// Spawn request shared by the hub and CLI.
#[derive(Debug, Clone)]
pub struct SpawnRequest {
    pub provider: Provider,
    /// Catalog agent id; required for `Provider::Acp`, ignored otherwise.
    pub agent_id: Option<String>,
    pub cwd: String,
    pub prompt: String,
    pub model: Option<String>,
    pub permission: Option<String>,
    /// Git worktree isolation: None = auto (git repos with a commit), Some(false) = off.
    pub isolate: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_STATUSES: [AgentStatus; 8] = [
        AgentStatus::Working,
        AgentStatus::Idle,
        AgentStatus::WaitingApproval,
        AgentStatus::WaitingInput,
        AgentStatus::Stopped,
        AgentStatus::Failed,
        AgentStatus::Offline,
        AgentStatus::Unknown,
    ];

    #[test]
    fn agent_status_to_agent_state_is_exhaustive_and_faithful() {
        let cases = [
            (AgentStatus::Working, AgentState::Working),
            (AgentStatus::Idle, AgentState::Idle),
            (AgentStatus::WaitingApproval, AgentState::WaitingApproval),
            (AgentStatus::WaitingInput, AgentState::WaitingInput),
            (AgentStatus::Stopped, AgentState::Stopped),
            (AgentStatus::Failed, AgentState::Failed),
            (AgentStatus::Offline, AgentState::Offline),
            (AgentStatus::Unknown, AgentState::Unknown),
        ];
        assert_eq!(cases.len(), ALL_STATUSES.len());
        for (status, state) in cases {
            assert_eq!(AgentState::from(status), state, "{status:?}");
        }
        // No folding: WaitingInput keeps its own state, Unknown stays Unknown.
        assert_eq!(AgentState::from(AgentStatus::WaitingInput), AgentState::WaitingInput);
        assert_eq!(AgentState::from(AgentStatus::Unknown), AgentState::Unknown);
        assert_ne!(AgentState::from(AgentStatus::Unknown), AgentState::Idle);
    }

    #[test]
    fn agent_summary_canonical_state_reports_paused_and_structured_reason() {
        let mut summary = AgentSummary { status: AgentStatus::Working, ..Default::default() };
        assert_eq!(summary.canonical_state(), AgentState::Working);

        summary.paused = true;
        summary.pause_reason = Some(PauseReason::Conflict { path: "src/lib.rs".into(), other: "codex:xyz".into() });
        summary.conflict_note = Some("Paused: file conflict".into());
        assert_eq!(summary.canonical_state(), AgentState::Paused, "paused overrides the coarse status");

        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["pause_reason"]["kind"], "conflict");
        assert_eq!(json["pause_reason"]["path"], "src/lib.rs");
        assert_eq!(json["pause_reason"]["other"], "codex:xyz");
        let back: AgentSummary = serde_json::from_value(json).unwrap();
        assert_eq!(back.pause_reason, summary.pause_reason);
        assert!(back.paused);

        // Old snapshots without `pause_reason` still deserialize.
        let legacy: AgentSummary = serde_json::from_str(r#"{"key":"claude:abc","status":"idle","paused":true}"#).unwrap();
        assert_eq!(legacy.pause_reason, None);
        assert_eq!(legacy.canonical_state(), AgentState::Paused);

        // Every unpaused status maps through the canonical adapter.
        for status in ALL_STATUSES {
            let summary = AgentSummary { status, paused: false, ..Default::default() };
            assert_eq!(summary.canonical_state(), AgentState::from(status));
        }
    }
}
