use crate::protocol::{CommandFrame, RpcCommand, RpcOut};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tea_core::trace::{CallRole, TraceResponse, TraceSource, TraceTarget};
use tea_core::{ApprovalDecision, ApprovalHandler, ApprovalRequest, DeltaHook, RunConfig, RunOutcome, Runner};
use tea_llm::provider::{ModelRequest, Provider, StreamEvent};
use tea_orchestrator::{Orchestrator, OrchestratorConfig, OrchestratorEvent, TaskApprovalHandler};
use tea_policy::{PolicyEngine, PolicyMode, Rule};
use tea_protocol::{Block, Event, EventLog, Message, Role};
use tea_tools::consent::{ConsentDecision, ConsentHandler, ConsentRequest};
use tea_tools::question::{QuestionAnswer, QuestionHandler, QuestionRequest};
use tea_tools::tool::{ToolCtx, ToolRegistry};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Explicit lifecycle phase of the main RPC turn, surfaced by
/// `get_state.phase`.
///
/// Priority while a turn is active: a requested cancellation wins
/// ([`SessionPhase::Cancelling`]); otherwise pending interactions win in the
/// order approvals → consents → questions, then the turn is
/// [`SessionPhase::Running`]. With no active turn the phase is
/// [`SessionPhase::Idle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Idle,
    Running,
    WaitingApproval,
    WaitingInput,
    WaitingConsent,
    Cancelling,
}

impl SessionPhase {
    /// Stable snake_case wire name used by `get_state.phase`.
    pub fn key(self) -> &'static str {
        match self {
            SessionPhase::Idle => "idle",
            SessionPhase::Running => "running",
            SessionPhase::WaitingApproval => "waiting_approval",
            SessionPhase::WaitingInput => "waiting_input",
            SessionPhase::WaitingConsent => "waiting_consent",
            SessionPhase::Cancelling => "cancelling",
        }
    }
}

#[derive(Clone)]
pub struct RpcConfig {
    pub workspace: PathBuf,
    /// Owner-private configuration directory containing `approvals.toml`.
    /// Kept explicit so tests and embedded hosts never touch the user's real
    /// settings.
    pub config_dir: PathBuf,
    pub provider_name: String,
    pub policy_mode: PolicyMode,
    pub run_cfg: RunConfig,
    /// Trusted project verify commands (`[verify] commands`).
    pub verify_commands: Vec<String>,
    /// Optional language-server diagnostics provider (Phase 2).
    pub diagnostics: Option<Arc<dyn tea_protocol::DiagnosticsProvider>>,
    /// Declarative policy rules (user config, trusted project config and
    /// persisted approval grants) layered on top of the built-in protections.
    pub policy_rules: Vec<Rule>,
    /// Persistence hook for `AllowAlways` approval decisions.
    pub grant_sink: Option<Arc<dyn tea_core::GrantSink>>,
    /// Lifecycle hooks (`pre_tool` / `post_tool` / `turn_end`).
    pub hooks: Option<Arc<dyn tea_core::HookRunner>>,
    /// Verifier role model (`Some` enables the independent verifier with
    /// that model; `None` disables it).
    pub verifier_model: Option<String>,
    /// Subagent tool settings (`None` disables the `subagent` tool unless the
    /// host registered one itself).
    pub subagent: Option<tea_core::SubagentConfig>,
    /// Maximum number of orchestrated tasks running concurrently (default 3).
    pub task_max_concurrent: usize,
}

fn policy_mode_label(mode: PolicyMode) -> &'static str {
    match mode {
        PolicyMode::ReadOnly => "read-only",
        PolicyMode::WorkspaceWrite => "workspace-write",
        PolicyMode::FullAccess => "full-access",
    }
}

fn outcome_label(outcome: &RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::Finished { .. } => "finished",
        RunOutcome::MaxSteps { .. } => "max_steps",
        RunOutcome::Cancelled => "cancelled",
        RunOutcome::Error { .. } => "error",
    }
}

fn drain_events(log: &Arc<Mutex<EventLog>>, sent_seq: &mut u64, out_tx: &mpsc::UnboundedSender<RpcOut>) {
    let events: Vec<Event> = {
        let Ok(log) = log.lock() else {
            return;
        };
        log.events().iter().filter(|e| e.seq > *sent_seq).cloned().collect()
    };
    for ev in events {
        *sent_seq = ev.seq;
        let _ = out_tx.send(RpcOut::Event { event: ev });
    }
}

/// Maximum artifact content returned by `artifact_read` (bytes).
const MAX_ARTIFACT_READ_BYTES: usize = 512 * 1024;

/// Normalize a path for change-event matching: forward slashes and no leading `./`.
fn normalize_change_path(path: &str) -> String {
    let slashed = path.replace('\\', "/");
    let mut s = slashed.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.to_string()
}

/// Resolve a client-supplied path relative to the workspace. Rejects absolute
/// paths, drive/UNC prefixes, any `..` component and symlink escapes.
fn resolve_workspace_relative(workspace: &Path, path: &str) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err("path must not be empty".to_string());
    }
    let normalized = path.replace('\\', "/");
    let rel = Path::new(&normalized);
    if rel.is_absolute() {
        return Err(format!("path must be relative to the workspace: {path}"));
    }
    for component in rel.components() {
        match component {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            _ => return Err(format!("path escapes the workspace: {path}")),
        }
    }
    let root = tea_policy::normalize_path(workspace);
    let target = tea_policy::normalize_path(&workspace.join(rel));
    if target == root || !target.starts_with(&root) {
        return Err(format!("path escapes the workspace: {path}"));
    }
    Ok(target)
}

struct ChangePreImage {
    handle: Option<String>,
    existed: bool,
}

/// Latest `file/changed` pre-image recorded for `path` (comparison normalizes
/// slashes and leading `./`).
fn latest_change_pre_image(log: &EventLog, path: &str) -> Option<ChangePreImage> {
    let target = normalize_change_path(path);
    log.events().iter().rev().find_map(|event| {
        if event.kind != "file/changed" {
            return None;
        }
        let event_path = event.data.get("path").and_then(|v| v.as_str())?;
        if normalize_change_path(event_path) != target {
            return None;
        }
        let handle = event
            .data
            .get("handle")
            .and_then(|v| v.as_str())
            .filter(|h| !h.is_empty())
            .or_else(|| event.data.get("artifact").and_then(|v| v.as_str()).filter(|h| !h.is_empty()))
            .map(str::to_string);
        let existed = event.data.get("existed").and_then(|v| v.as_bool()).unwrap_or(true);
        Some(ChangePreImage { handle, existed })
    })
}

struct ChangeRevertOutcome {
    existed: bool,
    new_artifact: Option<String>,
    event_write_error: Option<String>,
}

/// Revert the latest AI change to `path` using its recorded pre-image. A file
/// that did not exist before the change is deleted; otherwise the pre-image is
/// restored and the content being replaced is snapshotted for redo.
fn revert_change(workspace: &Path, log: &Arc<Mutex<EventLog>>, path: &str) -> Result<ChangeRevertOutcome, String> {
    let pre = {
        let log = log.lock().map_err(|_| "event log lock poisoned".to_string())?;
        latest_change_pre_image(&log, path).ok_or_else(|| format!("no AI file change recorded for `{path}`"))?
    };
    let target = resolve_workspace_relative(workspace, path)?;
    let store = tea_tools::artifact::ArtifactStore::new(workspace.join(".tea/artifacts"));
    let (existed, new_artifact, event_data) = if !pre.existed && pre.handle.is_none() {
        match std::fs::remove_file(&target) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("failed to remove {path}: {e}")),
        }
        (false, None, serde_json::json!({"path": path, "existed": false}))
    } else {
        let handle = pre.handle.ok_or_else(|| format!("no pre-image snapshot is available for `{path}`"))?;
        let snapshot = store.load(&handle)?;
        let owner = format!("{}:change_revert:{}", std::process::id(), path);
        let _lock = tea_tools::lock::acquire_workspace_lock(workspace, &target, &owner, "change_revert", tea_tools::lock::default_lock_timeout())?;
        // Snapshot the content being replaced so this revert can be redone.
        let current = std::fs::read_to_string(&target).ok();
        let new_artifact = current.and_then(|content| store.save(&content).ok());
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("failed to create directory for {path}: {e}"))?;
        }
        std::fs::write(&target, snapshot.as_bytes()).map_err(|e| format!("failed to restore {path}: {e}"))?;
        (true, new_artifact.clone(), serde_json::json!({"path": path, "existed": true, "artifact": handle, "new_artifact": new_artifact}))
    };
    let event_write_error = {
        let mut log = log.lock().map_err(|_| "event log lock poisoned".to_string())?;
        log.emit("change/reverted", event_data);
        log.write_error().map(str::to_string)
    };
    Ok(ChangeRevertOutcome { existed, new_artifact, event_write_error })
}

/// Truncate artifact content to `max_bytes` on a UTF-8 char boundary.
fn truncate_artifact_content(content: String, max_bytes: usize) -> (String, bool) {
    if content.len() <= max_bytes {
        return (content, false);
    }
    let mut cut = max_bytes;
    while cut > 0 && !content.is_char_boundary(cut) {
        cut -= 1;
    }
    (content[..cut].to_string(), true)
}

/// Kind of an interaction waiting for an RPC client response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingKind {
    Approval,
    Question,
    Consent,
}

/// Lifecycle state of a pending interaction.
///
/// Every interaction is created [`PendingState::Pending`] and reaches exactly
/// one terminal state:
/// - [`PendingState::Resolved`]: the client answered it;
/// - [`PendingState::Expired`]: its waiter timed out;
/// - [`PendingState::Abandoned`]: it was never answered (dropped waiter,
///   cancelled turn, EOF or shutdown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingState {
    Pending,
    Resolved,
    Expired,
    Abandoned,
}

impl PendingState {
    /// Stable snake_case wire name (matches the serde representation).
    pub fn key(self) -> &'static str {
        match self {
            PendingState::Pending => "pending",
            PendingState::Resolved => "resolved",
            PendingState::Expired => "expired",
            PendingState::Abandoned => "abandoned",
        }
    }
}

/// Session counts of pending interactions by state, exposed by
/// `get_state.pending_state_counts`.
///
/// `pending` is the number of interactions currently awaiting an answer. The
/// terminal counters are cumulative for the session and never reset; every
/// interaction registered this session is counted in `pending` while live and
/// later moves into exactly one terminal counter, so
/// `created == pending + resolved + expired + abandoned`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PendingStateCounts {
    pub pending: u64,
    pub resolved: u64,
    pub expired: u64,
    pub abandoned: u64,
}

/// Sender half of the oneshot channel that wakes the waiting handler. The
/// variant is the interaction's [`PendingKind`].
enum PendingSender {
    Approval(oneshot::Sender<ApprovalDecision>),
    Question(oneshot::Sender<QuestionAnswer>),
    Consent(oneshot::Sender<ConsentDecision>),
}

impl PendingSender {
    fn kind(&self) -> PendingKind {
        match self {
            PendingSender::Approval(_) => PendingKind::Approval,
            PendingSender::Question(_) => PendingKind::Question,
            PendingSender::Consent(_) => PendingKind::Consent,
        }
    }
}

/// One registered interaction: its kind, the request metadata exposed by
/// `get_state`, its lifecycle state and the channel that resolves the waiter.
struct PendingInteraction {
    id: String,
    kind: PendingKind,
    info: serde_json::Value,
    state: PendingState,
    tx: PendingSender,
}

impl PendingInteraction {
    /// Main-turn interactions are cancelled with the main turn: main-session
    /// approvals (`apr-*`), questions and consents. Orchestrated-task approvals
    /// (`tapr-*`) belong to background tasks and are left untouched.
    fn is_main_turn(&self) -> bool {
        match self.kind {
            PendingKind::Approval => self.id.starts_with("apr-"),
            PendingKind::Question | PendingKind::Consent => true,
        }
    }

    /// Wake the waiting handler with the fail-closed decision for its kind when
    /// EOF / shutdown / turn cancel abandons a still-pending interaction.
    fn notify_abandoned(self, feedback: &str) {
        debug_assert_eq!(self.state, PendingState::Abandoned);
        match self.tx {
            PendingSender::Approval(tx) => {
                let _ = tx.send(ApprovalDecision::Deny { feedback: Some(feedback.to_string()) });
            }
            PendingSender::Question(tx) => {
                let _ = tx.send(QuestionAnswer::Cancelled);
            }
            PendingSender::Consent(tx) => {
                let _ = tx.send(ConsentDecision::Deny);
            }
        }
    }
}

/// Live (`Pending`) interactions keyed by their final id, plus the session
/// counters for terminal transitions.
struct PendingRegistryInner {
    entries: HashMap<String, PendingInteraction>,
    resolved: u64,
    expired: u64,
    abandoned: u64,
}

impl PendingRegistryInner {
    /// `base_id`, or `base_id_1`, `base_id_2`, ... when the id is already live.
    fn unique_id(&self, base_id: &str) -> String {
        if !self.entries.contains_key(base_id) {
            return base_id.to_string();
        }
        let mut n = 1u32;
        loop {
            let candidate = format!("{base_id}_{n}");
            if !self.entries.contains_key(&candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    /// Remove an interaction only while it is still `Pending` and of `kind`.
    /// Unknown, wrong-kind and already-terminal ids return `None`, so a
    /// duplicate or stale response can never resolve anything twice.
    fn take_pending(&mut self, kind: PendingKind, id: &str) -> Option<PendingInteraction> {
        let entry = self.entries.get(id)?;
        if entry.kind != kind || entry.state != PendingState::Pending {
            return None;
        }
        let entry = self.entries.remove(id).expect("entry checked above");
        debug_assert_eq!(entry.id, id);
        Some(entry)
    }

    /// Record one terminal transition for the state counters.
    fn record(&mut self, state: PendingState) {
        debug_assert!(state != PendingState::Pending, "only terminal transitions are recorded");
        match state {
            PendingState::Resolved => self.resolved += 1,
            PendingState::Expired => self.expired += 1,
            PendingState::Abandoned => self.abandoned += 1,
            PendingState::Pending => {}
        }
    }
}

/// Snapshot of the registry for `get_state`.
#[derive(Debug)]
struct PendingSnapshot {
    approvals: Vec<serde_json::Value>,
    questions: Vec<serde_json::Value>,
    consents: Vec<serde_json::Value>,
    counts: PendingStateCounts,
}

fn sorted_infos(mut items: Vec<(String, serde_json::Value)>) -> Vec<serde_json::Value> {
    items.sort_by(|a, b| a.0.cmp(&b.0));
    items.into_iter().map(|(_, info)| info).collect()
}

/// Single registry for every interaction waiting on an RPC client answer
/// (policy approvals, user questions and Computer Use consents).
///
/// Every insert, answer, timeout, drain and drop-guard site goes through this
/// type so the lifecycle state, the `get_state` snapshot and the per-state
/// counters can never drift apart.
struct PendingRegistry {
    inner: Mutex<PendingRegistryInner>,
}

impl PendingRegistry {
    fn new() -> Self {
        Self { inner: Mutex::new(PendingRegistryInner { entries: HashMap::new(), resolved: 0, expired: 0, abandoned: 0 }) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PendingRegistryInner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Register a new `Pending` interaction. The final id (`base_id`, or a
    /// numeric suffix when it is already live) is allocated and passed to
    /// `build_info` under the same lock, so the registry key, the request
    /// metadata and the emitted request record always carry the same id.
    fn register_unique(&self, base_id: &str, build_info: impl FnOnce(&str) -> serde_json::Value, tx: PendingSender) -> String {
        let kind = tx.kind();
        let mut inner = self.lock();
        let id = inner.unique_id(base_id);
        let info = build_info(&id);
        inner.entries.insert(id.clone(), PendingInteraction { id: id.clone(), kind, info, state: PendingState::Pending, tx });
        id
    }

    /// Answer a pending approval (`Pending` -> `Resolved`). Returns `false`
    /// when the id is unknown, belongs to another kind, or is already terminal
    /// (duplicate / stale response).
    fn answer_approval(&self, id: &str, decision: ApprovalDecision) -> bool {
        let mut inner = self.lock();
        let Some(entry) = inner.take_pending(PendingKind::Approval, id) else {
            return false;
        };
        let PendingSender::Approval(tx) = entry.tx else {
            unreachable!("PendingKind::Approval entries hold an approval sender");
        };
        let state = if tx.send(decision).is_ok() { PendingState::Resolved } else { PendingState::Abandoned };
        inner.record(state);
        true
    }

    /// Answer a pending consent (`Pending` -> `Resolved`). Returns `false` when
    /// the id is unknown, belongs to another kind, or is already terminal.
    fn answer_consent(&self, id: &str, decision: ConsentDecision) -> bool {
        let mut inner = self.lock();
        let Some(entry) = inner.take_pending(PendingKind::Consent, id) else {
            return false;
        };
        let PendingSender::Consent(tx) = entry.tx else {
            unreachable!("PendingKind::Consent entries hold a consent sender");
        };
        let state = if tx.send(decision).is_ok() { PendingState::Resolved } else { PendingState::Abandoned };
        inner.record(state);
        true
    }

    /// Answer a pending question (`Pending` -> `Resolved`). An absent or
    /// already-terminal id returns the answer back so the caller can use the
    /// documented late-answer path.
    fn answer_question(&self, id: &str, answer: QuestionAnswer) -> Result<(), QuestionAnswer> {
        let mut inner = self.lock();
        let Some(entry) = inner.take_pending(PendingKind::Question, id) else {
            return Err(answer);
        };
        let PendingSender::Question(tx) = entry.tx else {
            unreachable!("PendingKind::Question entries hold a question sender");
        };
        match tx.send(answer) {
            Ok(()) => {
                inner.record(PendingState::Resolved);
                Ok(())
            }
            Err(answer) => {
                inner.record(PendingState::Abandoned);
                Err(answer)
            }
        }
    }

    /// The waiter timed out: remove the still-pending entry and record
    /// `Expired` (dropping the sender, so a late response is rejected).
    fn expire(&self, kind: PendingKind, id: &str) -> bool {
        self.terminate_dropping(kind, id, PendingState::Expired)
    }

    /// The waiter was dropped, the turn was cancelled, or the session ended:
    /// remove the still-pending entry and record `Abandoned`.
    fn abandon(&self, kind: PendingKind, id: &str) -> bool {
        self.terminate_dropping(kind, id, PendingState::Abandoned)
    }

    fn terminate_dropping(&self, kind: PendingKind, id: &str, terminal: PendingState) -> bool {
        debug_assert!(matches!(terminal, PendingState::Expired | PendingState::Abandoned));
        let mut inner = self.lock();
        let Some(mut entry) = inner.take_pending(kind, id) else {
            return false;
        };
        entry.state = terminal;
        drop(entry);
        inner.record(terminal);
        true
    }

    /// Abandon every pending interaction (EOF / shutdown), waking each waiter
    /// with the fail-closed decision for its kind. Returns how many were
    /// abandoned.
    fn abandon_all(&self, feedback: &str) -> usize {
        self.abandon_where(feedback, |_| true)
    }

    /// Abandon only the interactions owned by the main turn (`apr-*` approvals,
    /// questions and consents); orchestrated-task approvals (`tapr-*`) stay.
    fn abandon_main_turn(&self, feedback: &str) -> usize {
        self.abandon_where(feedback, PendingInteraction::is_main_turn)
    }

    fn abandon_where(&self, feedback: &str, predicate: impl Fn(&PendingInteraction) -> bool) -> usize {
        let mut inner = self.lock();
        let ids: Vec<String> =
            inner.entries.values().filter(|entry| entry.state == PendingState::Pending && predicate(entry)).map(|entry| entry.id.clone()).collect();
        let mut abandoned = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(mut entry) = inner.entries.remove(&id) {
                entry.state = PendingState::Abandoned;
                abandoned.push(entry);
            }
        }
        let count = abandoned.len();
        inner.abandoned += count as u64;
        drop(inner);
        for entry in abandoned {
            entry.notify_abandoned(feedback);
        }
        count
    }

    /// Snapshot for `get_state`: the currently `Pending` entries per kind (each
    /// tagged with `"state": "pending"`) plus the session state counts.
    fn snapshot(&self) -> PendingSnapshot {
        let inner = self.lock();
        let mut approvals: Vec<(String, serde_json::Value)> = Vec::new();
        let mut questions: Vec<(String, serde_json::Value)> = Vec::new();
        let mut consents: Vec<(String, serde_json::Value)> = Vec::new();
        let mut pending = 0u64;
        for entry in inner.entries.values() {
            if entry.state != PendingState::Pending {
                continue;
            }
            pending += 1;
            let mut info = entry.info.clone();
            if let Some(obj) = info.as_object_mut() {
                obj.insert("state".to_string(), serde_json::Value::String(entry.state.key().to_string()));
            }
            match entry.kind {
                PendingKind::Approval => approvals.push((entry.id.clone(), info)),
                PendingKind::Question => questions.push((entry.id.clone(), info)),
                PendingKind::Consent => consents.push((entry.id.clone(), info)),
            }
        }
        PendingSnapshot {
            approvals: sorted_infos(approvals),
            questions: sorted_infos(questions),
            consents: sorted_infos(consents),
            counts: PendingStateCounts { pending, resolved: inner.resolved, expired: inner.expired, abandoned: inner.abandoned },
        }
    }
}

/// Marks a still-pending interaction `Abandoned` when a waiter future is
/// dropped before an answer arrives (turn cancelled, waiter timeout, task
/// abort), so no stale interaction stays visible in `get_state`.
struct PendingGuard<'a> {
    pending: &'a PendingRegistry,
    kind: PendingKind,
    id: Option<String>,
}

impl<'a> PendingGuard<'a> {
    fn new(pending: &'a PendingRegistry, kind: PendingKind, id: String) -> Self {
        Self { pending, kind, id: Some(id) }
    }

    /// Disarm after the interaction already reached a terminal state.
    fn disarm(&mut self) {
        self.id = None;
    }
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.pending.abandon(self.kind, &id);
        }
    }
}

/// Metadata for `get_state.pending_approvals` for one request.
fn approval_info(id: &str, task_id: Option<&str>, req: &ApprovalRequest) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "call_id": &req.call_id,
        "tool": &req.tool,
        "action": &req.action,
        "resource": &req.resource,
        "reason": &req.reason,
        "risk": &req.risk,
        "rememberable": req.rememberable,
        "task_id": task_id,
    })
}

/// Bridges core policy `Ask` decisions to RPC `approval_request` records and
/// waits for the matching `approval_response` command (fail-closed on timeout
/// or client disconnect).
struct RpcApprovalHandler {
    out_tx: mpsc::UnboundedSender<RpcOut>,
    pending: Arc<PendingRegistry>,
    next_id: Arc<AtomicU64>,
}

#[async_trait::async_trait]
impl ApprovalHandler for RpcApprovalHandler {
    async fn approve(&self, req: ApprovalRequest) -> ApprovalDecision {
        let n = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let base_id = format!("apr-{n}");
        let (tx, rx) = oneshot::channel();
        let id = self.pending.register_unique(&base_id, |id| approval_info(id, None, &req), PendingSender::Approval(tx));
        let mut guard = PendingGuard::new(&self.pending, PendingKind::Approval, id.clone());
        let out = RpcOut::ApprovalRequest {
            id: id.clone(),
            call_id: req.call_id,
            tool: req.tool,
            action: req.action,
            resource: req.resource,
            reason: req.reason,
            preview: req.preview,
            rememberable: req.rememberable,
            risk: req.risk,
            diff: req.diff,
            task_id: None,
        };
        if self.out_tx.send(out).is_err() {
            guard.disarm();
            self.pending.abandon(PendingKind::Approval, &id);
            return ApprovalDecision::Deny { feedback: Some("client disconnected".into()) };
        }
        match tokio::time::timeout(Duration::from_secs(300), rx).await {
            Ok(Ok(dec)) => {
                // The responder already resolved the entry.
                guard.disarm();
                dec
            }
            Ok(Err(_)) => {
                // The sender was dropped (EOF / shutdown / cancel abandoned the
                // entry); the entry is already terminal.
                guard.disarm();
                ApprovalDecision::Deny { feedback: Some("approval timed out or client disconnected (fail-closed)".into()) }
            }
            Err(_) => {
                // Timed out waiting for the client: record the entry Expired.
                guard.disarm();
                self.pending.expire(PendingKind::Approval, &id);
                ApprovalDecision::Deny { feedback: Some("approval timed out or client disconnected (fail-closed)".into()) }
            }
        }
    }
}

/// Bridges Computer Use per-application consent prompts (`computer` /
/// `computer_act` tools) to `consent_request` records and waits for the
/// matching `consent_response` command. Fail-closed: a dropped waiter, a
/// disconnected client or a closed channel all yield [`ConsentDecision::Deny`].
struct RpcConsentHandler {
    out_tx: mpsc::UnboundedSender<RpcOut>,
    pending: Arc<PendingRegistry>,
}

#[async_trait::async_trait]
impl ConsentHandler for RpcConsentHandler {
    async fn request_consent(&self, request: ConsentRequest) -> ConsentDecision {
        // Keep the request id (`consent_<tool call id>`); if a request with the
        // same id is already pending, the registry appends a numeric suffix so
        // both waiters can be resolved independently. The registry key, the
        // `get_state` info and the emitted `consent_request` record all carry
        // the same final id.
        let (tx, rx) = oneshot::channel();
        let id = self.pending.register_unique(&request.id, |id| serde_json::json!({"id": id, "app": &request.app_name}), PendingSender::Consent(tx));
        let mut guard = PendingGuard::new(&self.pending, PendingKind::Consent, id.clone());
        let data = serde_json::json!({
            "request_id": &id,
            "app_id": request.app_id,
            "app_name": request.app_name,
            "exe_path": request.exe_path,
            "reason": request.reason,
        });
        if self.out_tx.send(RpcOut::ok(None, "consent_request", Some(data))).is_err() {
            guard.disarm();
            self.pending.abandon(PendingKind::Consent, &id);
            return ConsentDecision::Deny;
        }
        match rx.await {
            Ok(decision) => {
                guard.disarm();
                decision
            }
            // The sender was dropped (shutdown / cancelled turn): fail closed.
            Err(_) => {
                guard.disarm();
                ConsentDecision::Deny
            }
        }
    }
}

/// Wire name of a consent decision → [`ConsentDecision`]. Unknown or malformed
/// strings fail closed to [`ConsentDecision::Deny`].
fn consent_decision_from_str(decision: &str) -> ConsentDecision {
    match decision.trim().to_ascii_lowercase().as_str() {
        "allow_once" => ConsentDecision::AllowOnce,
        "allow_session" => ConsentDecision::AllowSession,
        "allow_always" => ConsentDecision::AllowAlways,
        _ => ConsentDecision::Deny,
    }
}

/// Bridges `ask_user_question` to `user_question_request` records and waits
/// for `user_question_response` / `user_question_cancel`. A response that
/// arrives after the tool's timed timeout (or with no pending entry) is kept
/// in `late` and drained by the kernel on the next model step.
struct RpcQuestionHandler {
    out_tx: mpsc::UnboundedSender<RpcOut>,
    pending: Arc<PendingRegistry>,
    late: Arc<Mutex<Vec<(String, QuestionAnswer)>>>,
}

#[async_trait::async_trait]
impl QuestionHandler for RpcQuestionHandler {
    async fn ask(&self, mut request: QuestionRequest) -> QuestionAnswer {
        // Keep the request id (derived from the tool call id) unless it is
        // already pending, in which case the registry appends a numeric suffix.
        // The registry key, the `get_state` info and the emitted
        // `user_question_request` record all carry the same final id.
        let (tx, rx) = oneshot::channel();
        let id = self.pending.register_unique(&request.id, |id| serde_json::json!({"id": id, "question": &request.question}), PendingSender::Question(tx));
        request.id = id.clone();
        let mut guard = PendingGuard::new(&self.pending, PendingKind::Question, id.clone());
        let data = serde_json::to_value(&request).unwrap_or(serde_json::Value::Null);
        if self.out_tx.send(RpcOut::ok(None, "user_question_request", Some(data))).is_err() {
            guard.disarm();
            self.pending.abandon(PendingKind::Question, &id);
            return QuestionAnswer::Cancelled;
        }
        match rx.await {
            Ok(answer) => {
                guard.disarm();
                answer
            }
            Err(_) => {
                guard.disarm();
                QuestionAnswer::Cancelled
            }
        }
    }

    fn take_late_answers(&self) -> Vec<(String, QuestionAnswer)> {
        self.late.lock().map(|mut late| std::mem::take(&mut *late)).unwrap_or_default()
    }
}

fn deliver_question_answer(
    pending: &PendingRegistry,
    late: &Arc<Mutex<Vec<(String, QuestionAnswer)>>>,
    out_tx: &mpsc::UnboundedSender<RpcOut>,
    req_id: Option<String>,
    qid: &str,
    command: &str,
    answer: QuestionAnswer,
) {
    match pending.answer_question(qid, answer) {
        Ok(()) => {
            let _ = out_tx.send(RpcOut::ok(req_id, command, Some(serde_json::json!({"accepted": true, "id": qid, "pending": false}))));
        }
        Err(answer) => {
            // No live waiter: the entry is absent or already terminal (e.g. the
            // tool's timed timeout dropped it). Keep the answer for the kernel's
            // next model step, as before.
            late.lock().unwrap().push((qid.to_string(), answer));
            let _ = out_tx.send(RpcOut::ok(req_id, command, Some(serde_json::json!({"accepted": true, "id": qid, "late": true}))));
        }
    }
}

/// JSONL RPC server over an async reader/writer pair (stdio in the CLI).
/// Bridges orchestrated-task approvals to the same pending registry / request
/// stream as main-session approvals (ids prefixed `tapr-`, `task_id` set).
struct RpcTaskApprovalHandler {
    out_tx: mpsc::UnboundedSender<RpcOut>,
    pending: Arc<PendingRegistry>,
    next_id: Arc<AtomicU64>,
}

#[async_trait::async_trait]
impl TaskApprovalHandler for RpcTaskApprovalHandler {
    async fn approve_task(&self, task_id: &str, req: ApprovalRequest) -> ApprovalDecision {
        let n = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let base_id = format!("tapr-{n}");
        let (tx, rx) = oneshot::channel();
        let id = self.pending.register_unique(&base_id, |id| approval_info(id, Some(task_id), &req), PendingSender::Approval(tx));
        let mut guard = PendingGuard::new(&self.pending, PendingKind::Approval, id.clone());
        let out = RpcOut::ApprovalRequest {
            id: id.clone(),
            call_id: req.call_id,
            tool: req.tool,
            action: req.action,
            resource: req.resource,
            reason: req.reason,
            preview: req.preview,
            rememberable: req.rememberable,
            risk: req.risk,
            diff: req.diff,
            task_id: Some(task_id.to_string()),
        };
        if self.out_tx.send(out).is_err() {
            guard.disarm();
            self.pending.abandon(PendingKind::Approval, &id);
            return ApprovalDecision::Deny { feedback: Some("client disconnected".into()) };
        }
        match tokio::time::timeout(Duration::from_secs(300), rx).await {
            Ok(Ok(dec)) => {
                // The responder already resolved the entry.
                guard.disarm();
                dec
            }
            Ok(Err(_)) => {
                // The sender was dropped (EOF / shutdown / cancel abandoned the
                // entry); the entry is already terminal.
                guard.disarm();
                ApprovalDecision::Deny { feedback: Some("approval timed out or client disconnected (fail-closed)".into()) }
            }
            Err(_) => {
                // Timed out waiting for the client: record the entry Expired.
                guard.disarm();
                self.pending.expire(PendingKind::Approval, &id);
                ApprovalDecision::Deny { feedback: Some("approval timed out or client disconnected (fail-closed)".into()) }
            }
        }
    }
}

pub struct RpcServer {
    config: RpcConfig,
    runner: Arc<Runner>,
    /// Provider used for side questions (the runner's provider; side questions
    /// are a direct, tool-free model call outside the turn machinery).
    provider: Arc<dyn Provider>,
    /// Shared permission policy handed to the runner (and orchestrator).
    /// Kept here so `set_policy_mode` can switch the live mode between turns.
    policy: Arc<PolicyEngine>,
    log: Arc<Mutex<EventLog>>,
    out_tx: mpsc::UnboundedSender<RpcOut>,
    out_rx: Mutex<Option<mpsc::UnboundedReceiver<RpcOut>>>,
    /// Unified pending-interaction registry (approvals, questions, consents).
    pending: Arc<PendingRegistry>,
    late_answers: Arc<Mutex<Vec<(String, QuestionAnswer)>>>,
    orchestrator: Orchestrator,
    /// Resolved workspace layout convention (shared by the runner, the
    /// subagent tool and `get_state.layout_mode`).
    layout_rules: Arc<tea_layout::LayoutRules>,
}

/// System prompt for side questions: the main conversation is read-only
/// context and the side answer must not act on the workspace.
const SIDE_SYSTEM_PROMPT: &str = "You are answering a side question about the conversation shown above. Use the conversation as context; answer the question concisely and directly. This side conversation is separate from the main conversation: do not modify files, run tools, or claim to have changed anything.";

/// In-memory state for the side-question panel. Side Q/A turns live only here
/// (never in the session event log), so follow-ups see prior side turns while
/// the main conversation stays untouched.
#[derive(Default)]
struct SideState {
    /// Prior side-question exchanges (`Message::user`, `Message::assistant`).
    messages: Vec<Message>,
    /// Cancellation token of the in-flight side question; `Some` means busy.
    cancel: Option<CancellationToken>,
    /// Monotonic id of the latest side request. A finishing request only
    /// releases the slot / appends history while it is still the current
    /// generation (a reset bumps it and clears the slot itself).
    generation: u64,
}

/// Final `side_question` record for a finished (or failed) side request.
fn side_question_response(id: Option<String>, outcome: Result<(String, bool), String>) -> RpcOut {
    match outcome {
        Ok((answer, cancelled)) => RpcOut::ok(id, "side_question", Some(serde_json::json!({"answer": answer, "cancelled": cancelled}))),
        Err(message) => RpcOut::err(id, "side_question", message),
    }
}

/// Cancel the in-flight side question, if any, without touching the history.
/// The running task still delivers its own final response (with the partial
/// answer and `cancelled: true`).
fn cancel_side_question(side: &Arc<Mutex<SideState>>) {
    let token = side.lock().ok().and_then(|state| state.cancel.clone());
    if let Some(token) = token {
        token.cancel();
    }
}

/// Answer text and reasoning accumulated from a side-question stream. Owned
/// by the caller so the reply (even a partial, cancelled one) can be written to
/// the session trace after the stream ends.
#[derive(Debug, Default)]
struct SideReply {
    text: String,
    reasoning: String,
}

/// Stream a side-question answer from `provider`, forwarding text/reasoning
/// deltas as `side_question_delta` records and honouring `cancel`. Streamed
/// text and reasoning are appended to `reply`.
///
/// Returns `Ok((answer, cancelled))` on completion or cancellation (with the
/// partial answer streamed so far) and `Err(message)` on a provider error.
/// No tools are offered or run and nothing is written to the session log.
async fn stream_side_answer(
    provider: Arc<dyn Provider>,
    req: ModelRequest,
    cancel: CancellationToken,
    out_tx: &mpsc::UnboundedSender<RpcOut>,
    reply: &mut SideReply,
) -> Result<(String, bool), String> {
    // Race stream establishment with cancellation so cancel/reset/shutdown take
    // effect immediately even if the provider has not connected yet.
    let established = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok((String::new(), true)),
        r = provider.stream(req, cancel.clone()) => r,
    };
    let mut stream = match established {
        Ok(stream) => stream,
        Err(e) => {
            if cancel.is_cancelled() || tea_llm::is_cancelled_error(&e) {
                return Ok((String::new(), true));
            }
            return Err(format!("side question failed: {e}"));
        }
    };
    loop {
        tokio::select! {
            biased;
            // Cancellation wins over a pending item: stop now and keep the
            // partial answer already streamed.
            _ = cancel.cancelled() => return Ok((reply.text.clone(), true)),
            item = stream.next() => match item {
                None => return Ok((reply.text.clone(), false)),
                Some(Ok(StreamEvent::TextDelta { text })) => {
                    reply.text.push_str(&text);
                    let _ = out_tx.send(RpcOut::ok(None, "side_question_delta", Some(serde_json::json!({"kind": "text", "delta": text}))));
                }
                Some(Ok(StreamEvent::ReasoningDelta { text })) => {
                    reply.reasoning.push_str(&text);
                    let _ = out_tx.send(RpcOut::ok(None, "side_question_delta", Some(serde_json::json!({"kind": "reasoning", "delta": text}))));
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    if cancel.is_cancelled() || tea_llm::is_cancelled_error(&e) {
                        return Ok((reply.text.clone(), true));
                    }
                    return Err(format!("side question failed: {e}"));
                }
            }
        }
    }
}

fn taint_state(log: &EventLog) -> Option<String> {
    if log.write_error().is_some() {
        return Some("event log is not durable; fail closed because taint state cannot be verified".to_string());
    }
    log.events().iter().rev().find(|event| event.kind == "taint/raised" || event.kind == "taint/cleared").and_then(|event| {
        (event.kind == "taint/raised").then(|| {
            event.data.get("reason").or_else(|| event.data.get("source")).and_then(|value| value.as_str()).unwrap_or("untrusted external content").to_string()
        })
    })
}

fn policy_rules_with_current_grants(config: &RpcConfig) -> Result<Vec<Rule>, String> {
    let mut rules = config.policy_rules.clone();
    // Persisted grants are the only exact Allow rules whose reason is emitted
    // by the host's FileGrantSink. User/project config rules remain untouched.
    rules.retain(|rule| !rule.reason.as_deref().is_some_and(|reason| reason.starts_with("persisted grant")));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|duration| duration.as_secs()).unwrap_or(0);
    let workspace = tea_config::normalize_workspace(&config.workspace);
    let grants = tea_config::load_grants_checked(&config.config_dir).map_err(|error| format!("cannot read persisted approvals: {error}"))?;
    for grant in grants {
        if tea_config::normalize_workspace(Path::new(&grant.workspace)) != workspace
            || grant.action.trim().is_empty()
            || grant.resource.is_empty()
            || grant.is_expired(now)
        {
            continue;
        }
        rules.push(Rule {
            action: grant.action.clone(),
            resource: grant.resource.clone(),
            effect: tea_policy::Effect::Allow,
            scope: tea_policy::Scope::User,
            reason: Some(format!("persisted grant ({} {})", grant.tool, grant.created_at)),
            exact: true,
        });
    }
    Ok(rules)
}

/// JSON shape of a session search hit: a superset of the legacy
/// `tea_workspace::sessions::SessionHit` key set (`session_id`, `seq`, `kind`,
/// `snippet`) so existing consumers keep working.
fn session_search_hit_json(hit: &tea_search::SessionHit) -> serde_json::Value {
    serde_json::json!({
        "session_id": hit.session_id,
        "seq": hit.best_seq,
        "kind": hit.kind,
        "snippet": hit.snippet,
        "score": hit.score,
        "title": hit.title,
        "updated_at": hit.updated_at,
        "spans": hit.spans,
        "snippet_start": hit.snippet_start,
        "best_seq": hit.best_seq,
        "match_count": hit.match_count,
    })
}

fn parse_session_search_fields(raw: Option<&[String]>) -> Result<Option<Vec<tea_search::Field>>, String> {
    let Some(raw) = raw else { return Ok(None) };
    let mut fields: Vec<tea_search::Field> = Vec::new();
    for name in raw {
        for part in name.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let field = tea_search::Field::from_str(part)
                .ok_or_else(|| format!("unknown search field `{part}` (expected title, user, assistant, thinking, tool_name, tool_args)"))?;
            if !fields.contains(&field) {
                fields.push(field);
            }
        }
    }
    Ok((!fields.is_empty()).then_some(fields))
}

/// Run `search_sessions` against the session logs of `config.workspace`.
///
/// Uses the explicit RPC config roots (`config.config_dir`) rather than the
/// process-wide default so embedded hosts and tests stay isolated.
fn search_sessions_data(
    config: &RpcConfig,
    query: &str,
    session: Option<&str>,
    fields: Option<&[String]>,
    limit: Option<usize>,
    include_within: bool,
) -> Result<serde_json::Value, String> {
    let fields = parse_session_search_fields(fields)?;
    let new_root = tea_workspace::sessions::sessions_root_in(&config.config_dir, &config.workspace);
    let legacy_root = tea_workspace::sessions::legacy_sessions_root(&config.workspace);
    let sources: Vec<tea_search::SessionSource> = tea_workspace::sessions::list_session_dirs_in(&new_root, &legacy_root)
        .into_iter()
        .map(|s| tea_search::SessionSource { session_id: s.id, events_path: s.events })
        .collect();
    let mut req = tea_search::SearchRequest::new(query);
    req.session_filter = session.map(str::to_string).filter(|s| !s.is_empty());
    req.fields = fields;
    req.limit = limit.unwrap_or(tea_search::DEFAULT_LIMIT);
    req.include_within = include_within;
    let index_dir = tea_search::default_index_dir(&config.config_dir, &config.workspace);
    let frames = match tea_search::SessionSearch::open(&index_dir) {
        Ok(engine) => {
            // Best-effort incremental sync before searching.
            let _ = engine.sync(&sources);
            engine.search_blocking(&req, &sources)
        }
        Err(_) => {
            let mut frames = Vec::new();
            tea_search::scan_search(&sources, &req, &mut |frame| frames.push(frame)).map(|_| frames)
        }
    }
    .map_err(|e| e.to_string())?;

    let mut hits: Vec<tea_search::SessionHit> = Vec::new();
    let mut within = serde_json::Map::new();
    for frame in frames {
        match frame {
            tea_search::SearchFrame::SessionHits { hits: batch, .. } => hits.extend(batch),
            tea_search::SearchFrame::WithinSession { session_id, hits: docs } => {
                within.insert(session_id, serde_json::to_value(docs).unwrap_or(serde_json::Value::Null));
            }
            tea_search::SearchFrame::Done { .. } => {}
        }
    }
    Ok(serde_json::json!({
        "hits": hits.iter().map(session_search_hit_json).collect::<Vec<_>>(),
        "within": serde_json::Value::Object(within),
    }))
}

/// Board discovered for this RPC server's workspace and `config_dir`.
fn rpc_team_board(config: &RpcConfig) -> tea_team::Board {
    tea_team::Board::discover(&config.workspace, &config.config_dir)
}

/// Execute a Team tool as the human `user` member and send the matching
/// `team_*` response (tool errors become `RpcOut::err`, not disconnects).
fn send_team_tool(out_tx: &mpsc::UnboundedSender<RpcOut>, id: Option<String>, command: &str, board: &tea_team::Board, tool: &str, args: serde_json::Value) {
    let out = match tea_team::tools::call_tool(board, "user", tool, &args) {
        Ok(value) => RpcOut::ok(id, command, Some(value)),
        Err(e) => RpcOut::err(id, command, e),
    };
    let _ = out_tx.send(out);
}

impl RpcServer {
    pub fn new(mut config: RpcConfig, provider: Arc<dyn Provider>, registry: Arc<ToolRegistry>, log: Arc<Mutex<EventLog>>) -> Self {
        // Honor `[team] enabled` from config (the CLI's RPC path applies the
        // effective settings before constructing RpcConfig). Root the Team
        // board at this RpcConfig's `config_dir` when no explicit home is set
        // so tests/embedded hosts stay isolated from the user's real `~/.tea`.
        if config.run_cfg.team_home.is_none() {
            config.run_cfg.team_home = Some(config.config_dir.clone());
        }
        // Register a file-backed session in the workspace project registry (best
        // effort) so session pickers and search discover RPC-started sessions.
        // In-memory logs (tests) have no file path and are skipped.
        if let Ok(log_guard) = log.lock() {
            if let Some(events_path) = log_guard.file_path() {
                let sessions_root = tea_workspace::sessions::sessions_root_in(&config.config_dir, &config.workspace);
                let cwd = config.workspace.to_string_lossy().into_owned();
                let _ =
                    tea_workspace::registry::register_session(&sessions_root, &log_guard.session_id, &events_path.to_string_lossy(), None, Some(&cwd), None);
            }
        }
        let artifacts = config.workspace.join(".tea/artifacts");
        // Trace target for the verifier: the server's event log is fixed for
        // the lifetime of this `RpcServer`, so the verifier records into the
        // session that was active at startup. In-memory logs yield `None` and
        // verifier calls are simply not traced.
        let trace_target = log.lock().ok().and_then(|log| TraceTarget::from_event_log(&log));
        let mut ctx = ToolCtx::new(&config.workspace, &artifacts);
        ctx.verify_commands = config.verify_commands.clone();
        let policy = Arc::new(PolicyEngine::new(&config.workspace, config.policy_mode, config.policy_rules.clone()));
        let policy_handle = policy.clone();
        let layout_rules = Arc::new(tea_layout::resolve_for_in(&config.workspace, &config.config_dir));
        // Register the isolated read-only `subagent` tool unless the host
        // (or a test) already provided one. Tools are re-registered into a new
        // registry so the child tool list can exclude `subagent` itself.
        let registry = match (&config.subagent, registry.get("subagent")) {
            (Some(sa), None) => {
                let child_tools: Vec<Arc<dyn tea_tools::tool::Tool>> = registry.tools().into_iter().filter(|t| t.spec().name != "subagent").collect();
                let mut reg = tea_tools::tool::ToolRegistry::new();
                for t in registry.tools() {
                    reg.register(t);
                }
                let model = config.run_cfg.role_models.subagent.clone().unwrap_or_else(|| config.run_cfg.model.clone());
                reg.register(
                    tea_core::SubagentTool::new(provider.clone(), child_tools, policy.clone(), model, sa.clone())
                        .with_layout(Some(layout_rules.clone()))
                        .into_arc(),
                );
                Arc::new(reg)
            }
            _ => registry,
        };
        let (out_tx, out_rx) = mpsc::unbounded_channel::<RpcOut>();
        let pending = Arc::new(PendingRegistry::new());
        let next_id = Arc::new(AtomicU64::new(0));
        let approver = Arc::new(RpcApprovalHandler { out_tx: out_tx.clone(), pending: pending.clone(), next_id: next_id.clone() });
        let late_answers: Arc<Mutex<Vec<(String, QuestionAnswer)>>> = Arc::new(Mutex::new(Vec::new()));
        let questioner = Arc::new(RpcQuestionHandler { out_tx: out_tx.clone(), pending: pending.clone(), late: late_answers.clone() });
        let consent_handler = Arc::new(RpcConsentHandler { out_tx: out_tx.clone(), pending: pending.clone() });
        let out_tx_delta = out_tx.clone();
        let delta_hook: DeltaHook = Arc::new(move |step, kind, delta| {
            let _ = out_tx_delta.send(RpcOut::StreamDelta { item_id: format!("step-{step}"), kind: kind.to_string(), delta: delta.to_string() });
        });
        let mut runner = Runner::new(provider.clone(), registry.clone(), log.clone(), ctx)
            .with_policy(policy.clone())
            .with_layout(layout_rules.clone())
            .with_approver(approver)
            .with_questioner(questioner)
            .with_consent(consent_handler.clone())
            .with_delta_hook(delta_hook);
        if let Some(vm) = &config.verifier_model {
            let verifier = tea_core::ProviderVerifier::new(provider.clone(), vm.clone());
            let verifier = match trace_target {
                Some(target) => verifier.with_trace(target),
                None => verifier,
            };
            runner = runner.with_verifier(Arc::new(verifier));
        }
        if let Some(diag) = &config.diagnostics {
            runner = runner.with_diagnostics(diag.clone());
        }
        if let Some(sink) = &config.grant_sink {
            runner = runner.with_grant_sink(sink.clone());
        }
        if let Some(hooks) = &config.hooks {
            runner = runner.with_hooks(hooks.clone());
        }
        let runner = Arc::new(runner);
        let task_approver = Arc::new(RpcTaskApprovalHandler { out_tx: out_tx.clone(), pending: pending.clone(), next_id: next_id.clone() });
        let orchestrator = Orchestrator::new(OrchestratorConfig {
            workspace: config.workspace.clone(),
            provider: provider.clone(),
            registry: registry.clone(),
            policy,
            policy_mode: config.policy_mode,
            policy_rules: config.policy_rules.clone(),
            grant_sink: config.grant_sink.clone(),
            hooks: config.hooks.clone(),
            verifier_model: config.verifier_model.clone(),
            verify_commands: config.verify_commands.clone(),
            run_cfg: config.run_cfg.clone(),
            max_concurrent: config.task_max_concurrent.max(1),
            approver: task_approver,
        });
        Self {
            config,
            runner,
            provider,
            policy: policy_handle,
            log,
            out_tx,
            out_rx: Mutex::new(Some(out_rx)),
            pending,
            late_answers,
            orchestrator,
            layout_rules,
        }
    }

    /// Abandon all pending interactions (EOF / shutdown), waking every waiting
    /// handler with a fail-closed decision and recording the entries
    /// `Abandoned`.
    fn drain_pending_interactions(&self, feedback: &str) {
        self.pending.abandon_all(feedback);
    }

    /// Abandon interactions belonging to the main turn when its cancel is
    /// requested: main-session approvals (`apr-*`) plus consents/questions.
    /// Orchestrated-task approvals (`tapr-*`) belong to background tasks and are
    /// left untouched.
    fn cancel_main_pending_interactions(&self) {
        self.pending.abandon_main_turn("turn cancelled");
    }

    pub async fn run<R, W>(mut self, reader: R, writer: W) -> std::io::Result<()>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        // Reader task: strict line split on LF only (tokio's read_line stops at
        // '\n', unlike JS readline it does not split U+2028/U+2029).
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<String>(64);
        let reader_task = tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if cmd_tx.send(line).await.is_err() {
                    break;
                }
            }
        });

        // Writer task: one JSON record per LF-terminated line.
        let mut out_rx = self.out_rx.lock().unwrap().take().expect("RpcServer::run must only be called once");
        let out_tx = self.out_tx.clone();
        let writer_task = tokio::spawn(async move {
            let mut writer = writer;
            while let Some(out) = out_rx.recv().await {
                match serde_json::to_string(&out) {
                    Ok(mut line) => {
                        line.push('\n');
                        if writer.write_all(line.as_bytes()).await.is_err() {
                            break;
                        }
                        if writer.flush().await.is_err() {
                            break;
                        }
                    }
                    Err(e) => eprintln!("tea-rpc serialize error: {e}"),
                }
            }
        });

        // Orchestrator events → RPC records (task_update / task_delta).
        let mut orch_rx = self.orchestrator.subscribe();
        let out_tx_orch = out_tx.clone();
        let orch_task = tokio::spawn(async move {
            loop {
                match orch_rx.recv().await {
                    Ok(OrchestratorEvent::TaskUpdate { task }) => {
                        let task = serde_json::to_value(&task).unwrap_or(serde_json::Value::Null);
                        if out_tx_orch.send(RpcOut::TaskUpdate { task }).is_err() {
                            break;
                        }
                    }
                    Ok(OrchestratorEvent::TaskDelta { task_id, kind, delta }) => {
                        if out_tx_orch.send(RpcOut::TaskDelta { task_id, kind, delta }).is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
        // Pick up queued tasks (e.g. dispatched from the CLI without --wait) and
        // pause tasks left running by a previous interrupted process; run after
        // subscribing so their updates reach the client.
        self.orchestrator.resume_queued();
        let (done_tx, mut done_rx) = mpsc::unbounded_channel::<RunOutcome>();
        let mut active_cancel: Option<CancellationToken> = None;
        // True once `cancel` was requested for the current turn; cleared when
        // the turn finishes or a new prompt starts. Drives `Cancelling`.
        let mut cancel_requested = false;
        // Side-question panel state: in-memory only, independent of the main
        // turn machinery and the session EventLog.
        let side_state = Arc::new(Mutex::new(SideState::default()));
        // Events already present at startup (e.g. a resumed session) are history,
        // not live stream: clients load them explicitly via `get_events`. Only
        // events appended from now on are pushed as `event` records, so a client
        // never mistakes an old `turn/ended` for the turn it just started.
        let mut sent_seq: u64 = {
            let log = self.log.lock().unwrap();
            log.events().last().map(|e| e.seq).unwrap_or(0)
        };
        let mut last_outcome: Option<String> = None;
        let mut tick = tokio::time::interval(Duration::from_millis(10));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                maybe_raw = cmd_rx.recv() => {
                    let Some(raw) = maybe_raw else {
                        self.orchestrator.shutdown();
                        if let Some(c) = active_cancel.take() {
                            c.cancel();
                        }
                        cancel_side_question(&side_state);
                        // EOF behaves like shutdown for pending interactions:
                        // release every waiting handler (fail-closed) so no
                        // stale entry or blocked turn future survives.
                        self.drain_pending_interactions("client disconnected");
                        break;
                    };
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let value: serde_json::Value = match serde_json::from_str(trimmed) {
                        Ok(v) => v,
                        Err(e) => {
                            let _ = out_tx.send(RpcOut::err(None, "parse", format!("invalid JSON: {e}")));
                            continue;
                        }
                    };
                    let id = value.get("id").and_then(|v| v.as_str()).map(str::to_string);
                    let cmd_type = value
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    // Optional pagination fields for `get_events` that are not part of
                    // the typed `RpcCommand::GetEvents` variant (kept backwards
                    // compatible: absent → legacy "first N after after_seq" behavior).
                    //   latest: true      → the LAST `limit` events with seq > after_seq
                    //   before_seq: <seq> → the LAST `limit` events with seq < before_seq
                    // Both return events in ascending seq order.
                    let want_latest = value.get("latest").and_then(|v| v.as_bool()).unwrap_or(false)
                        || value.get("tail").and_then(|v| v.as_bool()).unwrap_or(false);
                    let before_seq = value.get("before_seq").and_then(|v| v.as_u64());
                    let frame = match serde_json::from_value::<CommandFrame>(value) {
                        Ok(f) => f,
                        Err(e) => {
                            let _ = out_tx.send(RpcOut::err(id, &cmd_type, format!("invalid command: {e}")));
                            continue;
                        }
                    };
                    match frame.command {
                        RpcCommand::GetState => {
                            let (last_seq, event_count, taint_reason) = {
                                let log = self.log.lock().unwrap();
                                (
                                    log.events().last().map(|e| e.seq).unwrap_or(0),
                                    log.events().len(),
                                    taint_state(&log),
                                )
                            };
                            let session_id = self.log.lock().unwrap().session_id.clone();
                            let PendingSnapshot {
                                approvals: pending_approvals,
                                questions: pending_questions,
                                consents: pending_consents,
                                counts: pending_state_counts,
                            } = self.pending.snapshot();
                            let phase = if active_cancel.is_none() {
                                SessionPhase::Idle
                            } else if cancel_requested {
                                SessionPhase::Cancelling
                            } else if !pending_approvals.is_empty() {
                                SessionPhase::WaitingApproval
                            } else if !pending_consents.is_empty() {
                                SessionPhase::WaitingConsent
                            } else if !pending_questions.is_empty() {
                                SessionPhase::WaitingInput
                            } else {
                                SessionPhase::Running
                            };
                            let data = serde_json::json!({
                                "session_id": session_id,
                                "workspace": self.config.workspace.display().to_string(),
                                "provider": self.config.provider_name,
                                "model": self.config.run_cfg.model,
                                "reasoning_effort": self.config.run_cfg.reasoning_effort,
                                "max_steps": self.config.run_cfg.budget.max_steps,
                                "step_timeout_secs": self.config.run_cfg.step_timeout_ms / 1000,
                                "ptc_mode": self.config.run_cfg.ptc,
                                "layout_mode": self.layout_rules.effective_mode(self.config.run_cfg.layout_mode).as_str(),
                                "policy_mode": policy_mode_label(self.policy.active_mode()),
                                "phase": phase.key(),
                                "pending_approvals": pending_approvals,
                                "pending_questions": pending_questions,
                                "pending_consents": pending_consents,
                                "pending_state_counts": pending_state_counts,
                                "active_turn": active_cancel.is_some(),
                                "last_seq": last_seq,
                                "event_count": event_count,
                                "last_outcome": last_outcome,
                                "tainted": taint_reason.is_some(),
                                "taint_reason": taint_reason,
                                "max_concurrent_tasks": self.orchestrator.max_concurrent(),
                            });
                            let _ = out_tx.send(RpcOut::ok(id, "get_state", Some(data)));
                        }
                        RpcCommand::GetEvents { after_seq, limit } => {
                            let limit = limit.unwrap_or(500).clamp(1, 5000);
                            let (events, last_seq, first_seq, has_more, omitted) = {
                                let log = self.log.lock().unwrap();
                                let all = log.events();
                                let last_seq = all.last().map(|e| e.seq).unwrap_or(0);
                                let matching: Vec<&Event> = all
                                    .iter()
                                    .filter(|e| {
                                        e.seq > after_seq
                                            && before_seq.is_none_or(|b| e.seq < b)
                                    })
                                    .collect();
                                let total = matching.len();
                                // `latest` / `before_seq` load the newest window
                                // (ascending seq) with `has_more` = older events remain;
                                // the legacy mode loads the first `limit` events with
                                // `has_more` = newer events remain.
                                let (slice, has_more, omitted) = if want_latest || before_seq.is_some() {
                                    let skip = total.saturating_sub(limit);
                                    (&matching[skip..], skip > 0, skip)
                                } else {
                                    let take = total.min(limit);
                                    (&matching[..take], total > take, 0)
                                };
                                let events: Vec<Event> = slice.iter().map(|e| (*e).clone()).collect();
                                let first_seq = events.first().map(|e| e.seq);
                                (events, last_seq, first_seq, has_more, omitted)
                            };
                            let count = events.len();
                            let data = serde_json::json!({
                                "events": events,
                                "last_seq": last_seq,
                                "count": count,
                                "first_seq": first_seq,
                                "has_more": has_more,
                                "omitted": omitted,
                            });
                            let _ = out_tx.send(RpcOut::ok(id, "get_events", Some(data)));
                        }
                        RpcCommand::Prompt { text, images } => {
                            if active_cancel.is_some() {
                                let _ = out_tx.send(RpcOut::err(id, "prompt", "turn already running"));
                                continue;
                            }
                            // Validate image attachments up front so the client gets a
                            // clear synchronous error instead of a failed turn.
                            if images.len() > tea_protocol::MAX_IMAGES_PER_PROMPT {
                                let _ = out_tx.send(RpcOut::err(
                                    id,
                                    "prompt",
                                    format!("too many images (max {} per prompt)", tea_protocol::MAX_IMAGES_PER_PROMPT),
                                ));
                                continue;
                            }
                            let mut total_image_bytes: u64 = 0;
                            let mut image_error: Option<String> = None;
                            for img in &images {
                                let path = std::path::Path::new(&img.path);
                                if !path.is_file() {
                                    image_error = Some(format!("image not found: {}", img.path));
                                    break;
                                }
                                match std::fs::metadata(path) {
                                    Ok(m) if m.len() as usize > tea_protocol::MAX_IMAGE_BYTES => {
                                        image_error = Some(format!(
                                            "image is larger than {} MiB: {}",
                                            tea_protocol::MAX_IMAGE_BYTES / (1024 * 1024),
                                            img.path
                                        ));
                                        break;
                                    }
                                    Ok(m) if m.len() == 0 => {
                                        image_error = Some(format!("image is empty: {}", img.path));
                                        break;
                                    }
                                    Ok(m) => {
                                        total_image_bytes = total_image_bytes.saturating_add(m.len());
                                        if total_image_bytes as usize > tea_protocol::MAX_TOTAL_IMAGE_BYTES {
                                            image_error = Some(format!(
                                                "images exceed the {} MiB total limit per prompt",
                                                tea_protocol::MAX_TOTAL_IMAGE_BYTES / (1024 * 1024)
                                            ));
                                            break;
                                        }
                                        // Reject unsupported/corrupt image bytes up front with a
                                        // synchronous error (PNG/JPEG/GIF/WebP only), like the UI.
                                        if let Err(err) = tea_protocol::probe_image_file(path) {
                                            image_error = Some(err);
                                            break;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(err) = image_error {
                                let _ = out_tx.send(RpcOut::err(id, "prompt", err));
                                continue;
                            }
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "prompt",
                                Some(serde_json::json!({"accepted": true})),
                            ));
                            // Multi-turn: project prior turns from the append-only
                            // event log so follow-up prompts (and resumed sessions)
                            // see the conversation history the model already had.
                            let prior = {
                                let log = self.log.lock().unwrap();
                                tea_session::resume_state(log.events()).messages
                            };
                            let runner = self.runner.clone();
                            let cfg = self.config.run_cfg.clone();
                            let cancel = CancellationToken::new();
                            let cancel_child = cancel.clone();
                            let done = done_tx.clone();
                            tokio::spawn(async move {
                                let outcome = if prior.is_empty() {
                                    runner.run_turn_with_images(&text, &images, &cfg, cancel_child).await
                                } else {
                                    runner.resume_turn_with_images(prior, &text, &images, &cfg, cancel_child).await
                                };
                                let _ = done.send(outcome);
                            });
                            cancel_requested = false;
                            active_cancel = Some(cancel);
                        }
                        RpcCommand::Compact => {
                            if active_cancel.is_some() {
                                let _ = out_tx.send(RpcOut::err(id, "compact", "turn already running"));
                                continue;
                            }
                            let prior = {
                                let log = self.log.lock().unwrap();
                                tea_session::resume_state(log.events()).messages
                            };
                            let mut msgs: Vec<tea_protocol::Message> = Vec::with_capacity(prior.len() + 1);
                            msgs.push(tea_protocol::Message::system(self.runner.build_system_prompt_for(&self.config.run_cfg)));
                            msgs.extend(prior.iter().cloned());
                            let task = prior
                                .iter()
                                .find(|m| {
                                    m.role == tea_protocol::Role::User
                                        && !m.content.iter().any(|b| matches!(b, tea_protocol::Block::ToolResult { .. }))
                                })
                                .map(|m| m.text())
                                .unwrap_or_default();
                            let before = msgs.len();
                            let cfg = self.config.run_cfg.clone();
                            let log = self.log.clone();
                            // Manual "Compact now" keeps only the last 4 messages
                            // verbatim (automatic compaction keeps 8), so it still
                            // folds a short history such as one left right after an
                            // auto-compaction. The events are written inside the
                            // compaction bracket (`compact_messages_with_keep_recent_and_events`).
                            match self
                                .runner
                                .compact_messages_with_keep_recent_and_events(&msgs, &task, &cfg, 4, |new_messages, result| {
                                    let snapshot: Vec<tea_protocol::Message> =
                                        new_messages.iter().filter(|m| m.role != tea_protocol::Role::System).cloned().collect();
                                    let summary_chars = result.summary.chars().count();
                                    if let Ok(mut log) = log.lock() {
                                        log.emit(
                                            "context/compacted",
                                            serde_json::json!({
                                                "manual": true,
                                                "before_messages": before,
                                                "after_messages": snapshot.len(),
                                                "dropped_messages": result.dropped_messages,
                                                "evidence_records": result.evidence.len(),
                                                "summary_chars": summary_chars,
                                                "llm_summary": cfg.compaction_llm,
                                            }),
                                        );
                                        let checkpoint = serde_json::to_value(&result.checkpoint).unwrap_or_default();
                                        log.emit("context/checkpoint", checkpoint);
                                        log.emit("context/snapshot", serde_json::json!({"messages": snapshot, "reason": "manual"}));
                                    }
                                })
                                .await
                            {
                                Some((new_messages, result)) => {
                                    let after = new_messages.iter().filter(|m| m.role != tea_protocol::Role::System).count();
                                    let summary_chars = result.summary.chars().count();
                                    let _ = out_tx.send(RpcOut::ok(
                                        id,
                                        "compact",
                                        Some(serde_json::json!({
                                            "compacted": true,
                                            "before_messages": before,
                                            "after_messages": after,
                                            "dropped_messages": result.dropped_messages,
                                            "evidence_records": result.evidence.len(),
                                            "summary_chars": summary_chars,
                                            "llm_summary": cfg.compaction_llm,
                                        })),
                                    ));
                                }
                                None => {
                                    let _ = out_tx.send(RpcOut::ok(
                                        id,
                                        "compact",
                                        Some(serde_json::json!({
                                            "compacted": false,
                                            "reason": "nothing to compact",
                                            "before_messages": before,
                                        })),
                                    ));
                                }
                            }
                        }
                        RpcCommand::Cancel => {
                            let cancelled = if let Some(c) = &active_cancel {
                                c.cancel();
                                cancel_requested = true;
                                true
                            } else {
                                false
                            };
                            if cancelled {
                                // Release any main-turn interaction waiters so the
                                // cancelled turn can wind down promptly and no
                                // stale pending entry stays visible in get_state.
                                self.cancel_main_pending_interactions();
                            }
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "cancel",
                                Some(serde_json::json!({"cancelled": cancelled})),
                            ));
                        }
                        RpcCommand::SideQuestion { text } => {
                            // One side question at a time; a request arriving
                            // while another is running is rejected immediately.
                            let started = {
                                let mut state = side_state.lock().unwrap();
                                if state.cancel.is_some() {
                                    None
                                } else {
                                    let token = CancellationToken::new();
                                    state.generation = state.generation.wrapping_add(1);
                                    state.cancel = Some(token.clone());
                                    Some((token, state.generation))
                                }
                            };
                            let Some((cancel, generation)) = started else {
                                let _ = out_tx.send(RpcOut::err(id, "side_question", "a side question is already running"));
                                continue;
                            };
                            let cfg = self.config.run_cfg.clone();
                            if cfg.model.trim().is_empty() {
                                let mut state = side_state.lock().unwrap();
                                if state.generation == generation {
                                    state.cancel = None;
                                }
                                drop(state);
                                let _ = out_tx.send(RpcOut::err(id, "side_question", "side question failed: no model is configured"));
                                continue;
                            }
                            // Context for the side question: the main conversation
                            // projected from the event log, without system messages
                            // (the side prompt replaces the main system prompt), plus
                            // the in-memory side history and the new question.
                            // The trace target follows the server's current
                            // session log file: the trace lands beside this
                            // session's events file. In-memory logs yield
                            // `None` and the side question runs untraced.
                            let (conversation, trace_target): (Vec<Message>, Option<TraceTarget>) = {
                                let log = self.log.lock().unwrap();
                                let conversation = tea_session::derive_messages(log.events()).into_iter().filter(|m| m.role != Role::System).collect();
                                let target = TraceTarget::from_event_log(&log);
                                (conversation, target)
                            };
                            let history: Vec<Message> = side_state.lock().unwrap().messages.clone();
                            let mut messages: Vec<Message> = Vec::with_capacity(conversation.len() + history.len() + 2);
                            messages.push(Message::system(SIDE_SYSTEM_PROMPT));
                            messages.extend(conversation);
                            messages.extend(history);
                            messages.push(Message::user(text.clone()));
                            let req = ModelRequest {
                                model: cfg.model.clone(),
                                messages,
                                tools: Vec::new(),
                                max_output_tokens: Some(cfg.max_output_tokens.unwrap_or(2048)),
                                temperature: cfg.temperature,
                                reasoning_effort: cfg.reasoning_effort.clone(),
                            };
                            let provider = self.provider.clone();
                            let out_tx_side = out_tx.clone();
                            let side = side_state.clone();
                            // Runs as its own task so the command loop keeps
                            // serving cancel/reset/shutdown meanwhile. Nothing here
                            // touches the runner, approvals or the event log.
                            tokio::spawn(async move {
                                let mut reply = SideReply::default();
                                // Clone the request: the stream consumes one
                                // copy, the session trace records the exact
                                // request that was sent.
                                let outcome = stream_side_answer(provider, req.clone(), cancel, &out_tx_side, &mut reply).await;
                                // Record this side-question model call in the
                                // session trace before answering the client.
                                // Best effort: a trace failure must never
                                // break the side question.
                                if let Some(target) = trace_target {
                                    let response = TraceResponse {
                                        text: reply.text,
                                        reasoning: (!reply.reasoning.is_empty()).then_some(reply.reasoning),
                                        ..TraceResponse::default()
                                    };
                                    let _ = tea_core::trace::record_call(
                                        &target,
                                        TraceSource::Tea,
                                        CallRole::SideQuery,
                                        None,
                                        Some(text.as_str()),
                                        &req,
                                        &response,
                                    );
                                }
                                {
                                    let mut state = side.lock().unwrap();
                                    // Only the current request may update the history
                                    // or release the busy slot (a reset bumps the
                                    // generation and clears both itself).
                                    if state.generation == generation {
                                        state.cancel = None;
                                        // Successful answers join the in-memory side
                                        // history so follow-ups see prior side turns.
                                        if let Ok((answer, false)) = &outcome {
                                            if !answer.trim().is_empty() {
                                                state.messages.push(Message::user(text));
                                                state.messages.push(Message::assistant(vec![Block::text(answer.clone())]));
                                            }
                                        }
                                    }
                                }
                                let _ = out_tx_side.send(side_question_response(id, outcome));
                            });
                        }
                        RpcCommand::SideQuestionCancel => {
                            cancel_side_question(&side_state);
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "side_question_cancel",
                                Some(serde_json::json!({"ok": true})),
                            ));
                        }
                        RpcCommand::SideQuestionReset => {
                            let running = {
                                let mut state = side_state.lock().unwrap();
                                state.messages.clear();
                                // Invalidate the in-flight generation so its task
                                // cannot repopulate the history or release the slot
                                // of a newer request.
                                state.generation = state.generation.wrapping_add(1);
                                state.cancel.take()
                            };
                            if let Some(token) = running {
                                token.cancel();
                            }
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "side_question_reset",
                                Some(serde_json::json!({"ok": true})),
                            ));
                        }
                        RpcCommand::ApprovalResponse { request_id, decision, feedback } => {
                            let dec = match decision.as_str() {
                                "allow_once" => Some(ApprovalDecision::AllowOnce),
                                "allow_session" => Some(ApprovalDecision::AllowSession),
                                "allow_always" => Some(ApprovalDecision::AllowAlways),
                                "deny" | "deny_with_feedback" => {
                                    Some(ApprovalDecision::Deny { feedback })
                                }
                                _ => None,
                            };
                            match dec {
                                Some(d) => {
                                    // Only a currently-Pending approval can be
                                    // resolved; a duplicate/stale id is rejected.
                                    if self.pending.answer_approval(&request_id, d) {
                                        let _ = out_tx.send(RpcOut::ok(
                                            id,
                                            "approval_response",
                                            Some(serde_json::json!({
                                                "accepted": true,
                                                "request_id": request_id,
                                            })),
                                        ));
                                    } else {
                                        let _ = out_tx.send(RpcOut::err(
                                            id,
                                            "approval_response",
                                            format!("no pending approval for `{request_id}`"),
                                        ));
                                    }
                                }
                                None => {
                                    let _ = out_tx.send(RpcOut::err(
                                        id,
                                        "approval_response",
                                        format!(
                                            "unknown decision `{decision}` (use allow_once|allow_session|allow_always|deny_with_feedback)"
                                        ),
                                    ));
                                }
                            }
                        }
                        RpcCommand::ConsentResponse { request_id, decision } => {
                            // Answer a pending Computer Use consent prompt. Unknown
                            // decision strings fail closed to Deny. Only a
                            // currently-Pending consent can be resolved; a missing,
                            // duplicate or already-terminal id is rejected with an
                            // error so a late answer never panics or gets silently
                            // dropped.
                            let dec = consent_decision_from_str(&decision);
                            if self.pending.answer_consent(&request_id, dec) {
                                let _ = out_tx.send(RpcOut::ok(
                                    id,
                                    "consent_response",
                                    Some(serde_json::json!({
                                        "accepted": true,
                                        "request_id": request_id,
                                        "decision": dec.as_str(),
                                    })),
                                ));
                            } else {
                                let _ = out_tx.send(RpcOut::err(
                                    id,
                                    "consent_response",
                                    format!("no pending consent for `{request_id}`"),
                                ));
                            }
                        }
                        RpcCommand::UserQuestionResponse { id: qid, selected, text, cancelled } => {
                            let answer = if cancelled {
                                QuestionAnswer::Cancelled
                            } else if !selected.is_empty() {
                                QuestionAnswer::Selected { selected }
                            } else if let Some(t) = text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                                QuestionAnswer::FreeText { text: t.to_string() }
                            } else {
                                QuestionAnswer::Cancelled
                            };
                            deliver_question_answer(&self.pending, &self.late_answers, &out_tx, id, &qid, "user_question_response", answer);
                        }
                        RpcCommand::UserQuestionCancel { id: qid } => {
                            deliver_question_answer(&self.pending, &self.late_answers, &out_tx, id, &qid, "user_question_cancel", QuestionAnswer::Cancelled);
                        }
                        RpcCommand::SetReasoningEffort { effort } => {
                            // Allowed while a turn is running: the active turn
                            // already cloned run_cfg, so the new level applies to
                            // the next prompt.
                            match tea_llm::normalize_reasoning_effort(effort.as_deref().unwrap_or("")) {
                                Ok(normalized) => {
                                    self.config.run_cfg.reasoning_effort = normalized.clone();
                                    let _ = out_tx.send(RpcOut::ok(
                                        id,
                                        "set_reasoning_effort",
                                        Some(serde_json::json!({"reasoning_effort": normalized})),
                                    ));
                                }
                                Err(msg) => {
                                    let _ = out_tx.send(RpcOut::err(id, "set_reasoning_effort", msg));
                                }
                            }
                        }
                        RpcCommand::SetMaxSteps { max_steps } => {
                            // `0` = unlimited; positive values scale the
                            // tool-call budget as `max_steps * 4`. No upper clamp.
                            let n = max_steps;
                            let max_tool_calls = if n == 0 { 0 } else { n.saturating_mul(4) };
                            self.config.run_cfg.budget.max_steps = n;
                            self.config.run_cfg.budget.max_tool_calls = max_tool_calls;
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "set_max_steps",
                                Some(serde_json::json!({
                                    "max_steps": n,
                                    "max_tool_calls": max_tool_calls,
                                })),
                            ));
                        }
                        RpcCommand::SetStepTimeout { secs } => {
                            // Allowed while a turn is running: the active turn
                            // already cloned run_cfg, so the new step timeout
                            // applies to the next prompt.
                            let n = secs.clamp(0, 3600);
                            self.config.run_cfg.step_timeout_ms = u64::from(n) * 1000;
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "set_step_timeout",
                                Some(serde_json::json!({"step_timeout_secs": n})),
                            ));
                        }
                        RpcCommand::SetPtcMode { enabled } => {
                            // Live switch for subsequent turns: the model tool
                            // list and system prompt are recomputed per turn
                            // from `run_cfg.ptc`. A running turn keeps its
                            // starting config.
                            self.config.run_cfg.ptc = enabled;
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "set_ptc_mode",
                                Some(serde_json::json!({"ptc_mode": enabled})),
                            ));
                        }
                        RpcCommand::SetLayoutMode { mode } => {
                            // Live switch for subsequent turns: the next turn's
                            // system prompt section and new-file gate read
                            // `run_cfg.layout_mode`.
                            match tea_layout::parse_mode(&mode) {
                                Ok(m) => {
                                    self.config.run_cfg.layout_mode = Some(m);
                                    let _ = out_tx.send(RpcOut::ok(
                                        id,
                                        "set_layout_mode",
                                        Some(serde_json::json!({"layout_mode": m.as_str()})),
                                    ));
                                }
                                Err(e) => {
                                    let _ = out_tx.send(RpcOut::err(id, "set_layout_mode", e));
                                }
                            }
                        }
                        RpcCommand::SetPolicyMode { mode } => {
                            let parsed = match mode.as_str() {
                                "read-only" => Some(PolicyMode::ReadOnly),
                                "workspace-write" => Some(PolicyMode::WorkspaceWrite),
                                "full-access" => Some(PolicyMode::FullAccess),
                                _ => None,
                            };
                            match parsed {
                                None => {
                                    let _ = out_tx.send(RpcOut::err(
                                        id,
                                        "set_policy_mode",
                                        format!(
                                            "unknown policy mode `{mode}` (use read-only|workspace-write|full-access)"
                                        ),
                                    ));
                                }
                                Some(m) => {
                                    // Switch the shared policy live: the runner, the
                                    // orchestrator's shared-workspace policy and the
                                    // subagent tool all hold the same `Arc<PolicyEngine>`,
                                    // so subsequent tool calls in this session (including
                                    // the remainder of a running turn) use the new mode.
                                    let changed = self.policy.active_mode() != m;
                                    self.policy.set_mode(m);
                                    self.config.policy_mode = m;
                                    let _ = out_tx.send(RpcOut::ok(
                                        id,
                                        "set_policy_mode",
                                        Some(serde_json::json!({
                                            "policy_mode": policy_mode_label(m),
                                            "changed": changed,
                                        })),
                                    ));
                                }
                            }
                        }
                        RpcCommand::ClearTaint => {
                            if active_cancel.is_some() {
                                let _ = out_tx.send(RpcOut::err(
                                    id,
                                    "clear_taint",
                                    "cannot clear taint while a turn is active",
                                ));
                                continue;
                            }
                            let (cleared, storage_error) = {
                                let mut log = self.log.lock().unwrap();
                                let was_tainted = taint_state(&log).is_some();
                                if was_tainted {
                                    log.emit(
                                        "taint/cleared",
                                        serde_json::json!({
                                            "reason": "user",
                                            "by": "desktop",
                                        }),
                                    );
                                }
                                (
                                    was_tainted,
                                    log.write_error().map(str::to_string),
                                )
                            };
                            if let Some(error) = storage_error {
                                let _ = out_tx.send(RpcOut::err(
                                    id,
                                    "clear_taint",
                                    format!(
                                        "taint was not cleared because the event log could not be written: {error}"
                                    ),
                                ));
                                continue;
                            }
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "clear_taint",
                                Some(serde_json::json!({
                                    "cleared": cleared,
                                    "tainted": false,
                                })),
                            ));
                        }
                        RpcCommand::ApprovalsList => {
                            let workspace =
                                tea_config::normalize_workspace(&self.config.workspace);
                            match tea_config::load_grants_checked(&self.config.config_dir) {
                                Ok(grants) => {
                                    let grants: Vec<_> = grants
                                        .into_iter()
                                        .filter(|grant| {
                                            tea_config::normalize_workspace(Path::new(
                                                &grant.workspace,
                                            )) == workspace
                                        })
                                        .collect();
                                    let _ = out_tx.send(RpcOut::ok(
                                        id,
                                        "approvals_list",
                                        Some(serde_json::json!({
                                            "workspace": workspace,
                                            "grants": grants,
                                            "config_dir": self.config.config_dir.display().to_string(),
                                        })),
                                    ));
                                }
                                Err(error) => {
                                    let _ = out_tx.send(RpcOut::err(
                                        id,
                                        "approvals_list",
                                        format!("cannot read persisted approvals: {error}"),
                                    ));
                                }
                            }
                        }
                        RpcCommand::ApprovalRevoke { index } => {
                            let result = match index {
                                Some(index) => tea_config::revoke_grant_at(
                                    &self.config.config_dir,
                                    &self.config.workspace,
                                    index,
                                )
                                .map(|removed| {
                                    (
                                        usize::from(removed.is_some()),
                                        removed.map(|grant| vec![grant]).unwrap_or_default(),
                                    )
                                })
                                .map_err(|error| {
                                    format!("cannot revoke persisted approval: {error}")
                                }),
                                None => tea_config::revoke_grants_for_workspace(
                                    &self.config.config_dir,
                                    &self.config.workspace,
                                )
                                .map(|removed| (removed, Vec::new()))
                                .map_err(|error| {
                                    format!("cannot clear persisted approvals: {error}")
                                }),
                            };
                            match result {
                                Ok((removed, revoked)) => {
                                    match policy_rules_with_current_grants(&self.config) {
                                        Ok(rules) => {
                                            self.config.policy_rules = rules.clone();
                                            self.policy.replace_rules(rules);
                                            self.runner.clear_session_grants();
                                            let _ = out_tx.send(RpcOut::ok(
                                                id,
                                                "approval_revoke",
                                                Some(serde_json::json!({
                                                    "removed": removed,
                                                    "revoked": revoked,
                                                    "session_grants_cleared": true,
                                                    "immediate": true,
                                                })),
                                            ));
                                        }
                                        Err(error) => {
                                            // The grant file is already revoked. Never
                                            // leave the old allow rule live merely
                                            // because reloading the refreshed file
                                            // failed: strip every persisted rule and
                                            // clear session grants as a fail-closed
                                            // fallback.
                                            let mut safe_rules = self.config.policy_rules.clone();
                                            safe_rules.retain(|rule| {
                                                !rule.reason.as_deref().is_some_and(|reason| {
                                                    reason.starts_with("persisted grant")
                                                })
                                            });
                                            self.config.policy_rules = safe_rules.clone();
                                            self.policy.replace_rules(safe_rules);
                                            self.runner.clear_session_grants();
                                            let _ = out_tx.send(RpcOut::ok(
                                                id,
                                                "approval_revoke",
                                                Some(serde_json::json!({
                                                    "removed": removed,
                                                    "revoked": revoked,
                                                    "session_grants_cleared": true,
                                                    "immediate": true,
                                                    "warning": format!(
                                                        "persisted grants were removed, but the refreshed file could not be read ({error}); all persisted grants are now disabled in the live policy"
                                                    ),
                                                })),
                                            ));
                                        }
                                    }
                                }
                                Err(error) => {
                                    let _ = out_tx.send(RpcOut::err(
                                        id,
                                        "approval_revoke",
                                        error,
                                    ));
                                }
                            }
                        }
                        RpcCommand::ChangeAccept { path } => {
                            let write_error = {
                                let mut log = self.log.lock().unwrap();
                                log.emit("change/accepted", serde_json::json!({"path": path}));
                                log.write_error().map(str::to_string)
                            };
                            let out = match write_error {
                                Some(error) => RpcOut::err(
                                    id,
                                    "change_accept",
                                    format!("change was not accepted because the event log could not be written: {error}"),
                                ),
                                None => RpcOut::ok(id, "change_accept", Some(serde_json::json!({"path": path, "accepted": true}))),
                            };
                            let _ = out_tx.send(out);
                            drain_events(&self.log, &mut sent_seq, &out_tx);
                        }
                        RpcCommand::ChangeRevert { path } => {
                            let out = match revert_change(&self.config.workspace, &self.log, &path) {
                                Ok(outcome) => {
                                    let mut data = serde_json::json!({
                                        "path": path,
                                        "reverted": true,
                                        "existed": outcome.existed,
                                    });
                                    if outcome.existed {
                                        data["new_artifact"] = serde_json::json!(outcome.new_artifact);
                                    }
                                    if let Some(error) = outcome.event_write_error {
                                        data["warning"] = serde_json::json!(format!(
                                            "change was reverted, but the change/reverted event could not be written: {error}"
                                        ));
                                    }
                                    RpcOut::ok(id, "change_revert", Some(data))
                                }
                                Err(error) => RpcOut::err(id, "change_revert", error),
                            };
                            let _ = out_tx.send(out);
                            drain_events(&self.log, &mut sent_seq, &out_tx);
                        }
                        RpcCommand::ArtifactRead { handle } => {
                            let store = tea_tools::artifact::ArtifactStore::new(self.config.workspace.join(".tea/artifacts"));
                            let out = match store.load(&handle) {
                                Ok(content) => {
                                    let bytes = content.len();
                                    let (text, truncated) = truncate_artifact_content(content, MAX_ARTIFACT_READ_BYTES);
                                    RpcOut::ok(
                                        id,
                                        "artifact_read",
                                        Some(serde_json::json!({
                                            "handle": handle,
                                            "content": text,
                                            "bytes": bytes,
                                            "truncated": truncated,
                                        })),
                                    )
                                }
                                Err(error) => RpcOut::err(id, "artifact_read", error),
                            };
                            let _ = out_tx.send(out);
                        }
                        RpcCommand::ItemList => match self.orchestrator.list_items() {
                            Ok(items) => {
                                let _ = out_tx.send(RpcOut::ok(id, "item_list", Some(serde_json::json!({"items": items}))));
                            }
                            Err(e) => {
                                let _ = out_tx.send(RpcOut::err(id, "item_list", e));
                            }
                        },
                        RpcCommand::ItemCreate { title, goal, brief, projects } => {
                            match self.orchestrator.create_item(&title, &goal, &brief, projects) {
                                Ok(item) => {
                                    let _ = out_tx.send(RpcOut::ok(id, "item_create", Some(serde_json::json!({"item": item}))));
                                }
                                Err(e) => {
                                    let _ = out_tx.send(RpcOut::err(id, "item_create", e));
                                }
                            }
                        }
                        RpcCommand::ItemUpdate { item_id, title, goal, brief, projects } => {
                            match self.orchestrator.update_item(&item_id, title, goal, brief, projects) {
                                Ok(item) => {
                                    let _ = out_tx.send(RpcOut::ok(id, "item_update", Some(serde_json::json!({"item": item}))));
                                }
                                Err(e) => {
                                    let _ = out_tx.send(RpcOut::err(id, "item_update", e));
                                }
                            }
                        }
                        RpcCommand::ItemDelete { item_id } => match self.orchestrator.delete_item(&item_id) {
                            Ok(()) => {
                                let _ = out_tx.send(RpcOut::ok(id, "item_delete", Some(serde_json::json!({"deleted": true}))));
                            }
                            Err(e) => {
                                let _ = out_tx.send(RpcOut::err(id, "item_delete", e));
                            }
                        },
                        RpcCommand::TaskList { item_id: filter } => {
                            match self.orchestrator.list_tasks(filter.as_deref()) {
                                Ok(tasks) => {
                                    let _ = out_tx.send(RpcOut::ok(id, "task_list", Some(serde_json::json!({"tasks": tasks}))));
                                }
                                Err(e) => {
                                    let _ = out_tx.send(RpcOut::err(id, "task_list", e));
                                }
                            }
                        }
                        RpcCommand::TaskGet { task_id } => match self.orchestrator.get_task(&task_id) {
                            Ok(task) => {
                                let _ = out_tx.send(RpcOut::ok(id, "task_get", Some(serde_json::json!({"task": task}))));
                            }
                            Err(e) => {
                                let _ = out_tx.send(RpcOut::err(id, "task_get", e));
                            }
                        },
                        RpcCommand::TaskDispatch { prompt, item_id, item_title, title, isolate } => {
                            match self.orchestrator.dispatch_with_isolation(item_id.as_deref(), item_title.as_deref(), &prompt, title.as_deref(), isolate) {
                                Ok(task) => {
                                    let item = self.orchestrator.get_item(&task.item_id).ok();
                                    let _ = out_tx.send(RpcOut::ok(
                                        id,
                                        "task_dispatch",
                                        Some(serde_json::json!({"task": task, "item": item})),
                                    ));
                                }
                                Err(e) => {
                                    let _ = out_tx.send(RpcOut::err(id, "task_dispatch", e));
                                }
                            }
                        }
                        RpcCommand::TaskCancel { task_id } => match self.orchestrator.cancel(&task_id) {
                            Ok(task) => {
                                let _ = out_tx.send(RpcOut::ok(id, "task_cancel", Some(serde_json::json!({"task": task}))));
                            }
                            Err(e) => {
                                let _ = out_tx.send(RpcOut::err(id, "task_cancel", e));
                            }
                        },
                        RpcCommand::TaskPause { task_id } => match self.orchestrator.pause(&task_id) {
                            Ok(task) => {
                                let _ = out_tx.send(RpcOut::ok(id, "task_pause", Some(serde_json::json!({"task": task}))));
                            }
                            Err(e) => {
                                let _ = out_tx.send(RpcOut::err(id, "task_pause", e));
                            }
                        },
                        // `task_steer` from desktop/CLI clients means "give this
                        // task more instructions": live steer while a worker is
                        // running, follow-up turn on the same session when the
                        // task is paused/done/failed (`Orchestrator::steer`
                        // itself stays strict; queued/cancelled reject).
                        RpcCommand::TaskSteer { task_id, text } => match self.orchestrator.follow_up(&task_id, &text) {
                            Ok(task) => {
                                let _ = out_tx.send(RpcOut::ok(id, "task_steer", Some(serde_json::json!({"task": task}))));
                            }
                            Err(e) => {
                                let _ = out_tx.send(RpcOut::err(id, "task_steer", e));
                            }
                        },
                        RpcCommand::TaskCleanup { task_id, force, delete_branch } => {
                            let orch = self.orchestrator.clone();
                            let tid = task_id.clone();
                            let res = tokio::task::spawn_blocking(move || orch.cleanup(&tid, force, delete_branch))
                                .await
                                .unwrap_or_else(|e| Err(format!("cleanup task join error: {e}")));
                            match res {
                                Ok(task) => {
                                    let _ = out_tx.send(RpcOut::ok(id, "task_cleanup", Some(serde_json::json!({"task": task}))));
                                }
                                Err(e) => {
                                    let _ = out_tx.send(RpcOut::err(id, "task_cleanup", e));
                                }
                            }
                        }
                        RpcCommand::TaskDiff { task_id } => match self.orchestrator.task_diff(&task_id) {
                            Ok(diff) => {
                                let _ = out_tx.send(RpcOut::ok(id, "task_diff", Some(serde_json::json!({"diff": diff}))));
                            }
                            Err(e) => {
                                let _ = out_tx.send(RpcOut::err(id, "task_diff", e));
                            }
                        },
                        RpcCommand::TaskApply { task_id } => match self.orchestrator.apply(&task_id) {
                            Ok(task) => {
                                let _ = out_tx.send(RpcOut::ok(
                                    id,
                                    "task_apply",
                                    Some(serde_json::json!({"applied": true, "task": task})),
                                ));
                            }
                            Err(e) => {
                                let _ = out_tx.send(RpcOut::err(id, "task_apply", e));
                            }
                        },
                        RpcCommand::SearchSessions { query, session, fields, limit, include_within } => {
                            match search_sessions_data(&self.config, &query, session.as_deref(), fields.as_deref(), limit, include_within) {
                                Ok(data) => {
                                    let _ = out_tx.send(RpcOut::ok(id, "search_sessions", Some(data)));
                                }
                                Err(e) => {
                                    let _ = out_tx.send(RpcOut::err(id, "search_sessions", e));
                                }
                            }
                        }
                        RpcCommand::TeamSnapshot => {
                            let board = rpc_team_board(&self.config);
                            let out = match board
                                .snapshot()
                                .map_err(|e| e.to_string())
                                .and_then(|state| serde_json::to_value(&state).map_err(|e| e.to_string()))
                            {
                                Ok(state) => RpcOut::ok(id, "team_snapshot", Some(state)),
                                Err(e) => RpcOut::err(id, "team_snapshot", e),
                            };
                            let _ = out_tx.send(out);
                        }
                        RpcCommand::TeamTaskCreate { title, description, deps, priority, tags, files } => {
                            let board = rpc_team_board(&self.config);
                            let mut args = serde_json::Map::new();
                            args.insert("title".into(), serde_json::Value::String(title));
                            args.insert("description".into(), serde_json::Value::String(description));
                            if !deps.is_empty() {
                                args.insert("deps".into(), serde_json::json!(deps));
                            }
                            if let Some(priority) = priority {
                                args.insert("priority".into(), serde_json::Value::String(priority));
                            }
                            if !tags.is_empty() {
                                args.insert("tags".into(), serde_json::json!(tags));
                            }
                            if !files.is_empty() {
                                args.insert("files".into(), serde_json::json!(files));
                            }
                            send_team_tool(&out_tx, id, "team_task_create", &board, "team_task_create", serde_json::Value::Object(args));
                        }
                        RpcCommand::TeamTaskUpdate { id: task_id, rev, status, claim, release, owner, note, result } => {
                            let board = rpc_team_board(&self.config);
                            let mut args = serde_json::Map::new();
                            args.insert("id".into(), serde_json::Value::String(task_id));
                            args.insert("rev".into(), serde_json::Value::from(rev));
                            if let Some(status) = status {
                                args.insert("status".into(), serde_json::Value::String(status));
                            }
                            if claim {
                                args.insert("claim".into(), serde_json::Value::Bool(true));
                            }
                            if release {
                                args.insert("release".into(), serde_json::Value::Bool(true));
                            }
                            if let Some(owner) = owner {
                                args.insert("owner".into(), serde_json::Value::String(owner));
                            }
                            if let Some(note) = note {
                                args.insert("note".into(), serde_json::Value::String(note));
                            }
                            if let Some(result) = result {
                                args.insert("result".into(), serde_json::Value::String(result));
                            }
                            send_team_tool(&out_tx, id, "team_task_update", &board, "team_task_update", serde_json::Value::Object(args));
                        }
                        RpcCommand::TeamTaskComment { id: task_id, text } => {
                            let board = rpc_team_board(&self.config);
                            send_team_tool(
                                &out_tx,
                                id,
                                "team_task_comment",
                                &board,
                                "team_task_comment",
                                serde_json::json!({"id": task_id, "text": text}),
                            );
                        }
                        RpcCommand::TeamMessageSend { to, text, kind, refs } => {
                            let board = rpc_team_board(&self.config);
                            let mut args = serde_json::Map::new();
                            if let Some(to) = to {
                                args.insert("to".into(), serde_json::Value::String(to));
                            }
                            args.insert("text".into(), serde_json::Value::String(text));
                            if let Some(kind) = kind {
                                args.insert("kind".into(), serde_json::Value::String(kind));
                            }
                            if !refs.is_empty() {
                                args.insert("refs".into(), serde_json::json!(refs));
                            }
                            send_team_tool(&out_tx, id, "team_message_send", &board, "team_message_send", serde_json::Value::Object(args));
                        }
                        RpcCommand::TeamMemberRead { member_id } => {
                            let board = rpc_team_board(&self.config);
                            send_team_tool(
                                &out_tx,
                                id,
                                "team_member_read",
                                &board,
                                "team_member_read",
                                serde_json::json!({"member_id": member_id}),
                            );
                        }
                        RpcCommand::TeamMarkRead { last_seq } => {
                            let board = rpc_team_board(&self.config);
                            send_team_tool(
                                &out_tx,
                                id,
                                "team_mark_read",
                                &board,
                                "team_read",
                                serde_json::json!({"last_seq": last_seq}),
                            );
                        }
                        RpcCommand::Shutdown => {
                            self.orchestrator.shutdown();
                            if let Some(c) = &active_cancel {
                                c.cancel();
                            }
                            cancel_side_question(&side_state);
                            self.drain_pending_interactions("shutdown");
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "shutdown",
                                Some(serde_json::json!({"bye": true})),
                            ));
                            break;
                        }
                    }
                }
                done = done_rx.recv(), if active_cancel.is_some() => {
                    if let Some(outcome) = done {
                        last_outcome = Some(outcome_label(&outcome).to_string());
                    }
                    active_cancel = None;
                    cancel_requested = false;
                    drain_events(&self.log, &mut sent_seq, &out_tx);
                }
                _ = tick.tick() => {
                    drain_events(&self.log, &mut sent_seq, &out_tx);
                }
            }
        }
        drain_events(&self.log, &mut sent_seq, &out_tx);
        orch_task.abort();
        drop(out_tx);
        drop(self);
        reader_task.abort();
        let _ = writer_task.await;
        Ok(())
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;

#[cfg(test)]
mod step_timeout_tests {
    use super::*;
    use tea_llm::mock::MockProvider;
    use tea_llm::provider::Provider;
    use tokio::io::{AsyncWriteExt, Lines};

    type Client = (tokio::io::WriteHalf<tokio::io::DuplexStream>, Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>, tokio::task::JoinHandle<()>);

    async fn start() -> Client {
        let dir = std::env::temp_dir().join(format!(
            "tea_rpc_step_timeout_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![MockProvider::text("ok")]));
        let registry = Arc::new(tea_tools::default_registry(dir.join("artifacts")));
        let log = Arc::new(Mutex::new(EventLog::new("ses_rpc_step_timeout")));
        let cfg = RpcConfig {
            config_dir: dir.join("config"),
            workspace: dir,
            provider_name: "mock".into(),
            policy_mode: PolicyMode::FullAccess,
            run_cfg: RunConfig::new("mock"),
            verify_commands: vec![],
            diagnostics: None,
            policy_rules: vec![],
            grant_sink: None,
            hooks: None,
            verifier_model: None,
            subagent: None,
            task_max_concurrent: 3,
        };
        let server = RpcServer::new(cfg, provider, registry, log);
        let (client, server_io) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server_io);
        let handle = tokio::spawn(async move {
            server.run(sr, sw).await.unwrap();
        });
        let (cr, cw) = tokio::io::split(client);
        (cw, BufReader::new(cr).lines(), handle)
    }

    async fn send(cw: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>, line: &str) {
        cw.write_all(line.as_bytes()).await.unwrap();
        cw.write_all(b"\n").await.unwrap();
        cw.flush().await.unwrap();
    }

    async fn wait_response(lines: &mut Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>, id: &str) -> serde_json::Value {
        loop {
            let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await.expect("rpc read timeout").unwrap().expect("rpc stream closed");
            let v: serde_json::Value = serde_json::from_str(&line).expect("rpc line must be JSON");
            if v["type"] == "response" && v["id"] == id {
                return v;
            }
        }
    }

    #[tokio::test]
    async fn set_step_timeout_clamps_and_is_visible_in_get_state() {
        let (mut cw, mut lines, handle) = start().await;

        send(&mut cw, r#"{"id":"g0","type":"get_state"}"#).await;
        let s0 = wait_response(&mut lines, "g0").await;
        assert_eq!(s0["success"], true, "{s0}");
        assert_eq!(s0["data"]["step_timeout_secs"], 300, "RunConfig::new defaults to the 300 s per-step timeout: {s0}");

        send(&mut cw, r#"{"id":"t1","type":"set_step_timeout","secs":120}"#).await;
        let t1 = wait_response(&mut lines, "t1").await;
        assert_eq!(t1["success"], true, "{t1}");
        assert_eq!(t1["data"]["step_timeout_secs"], 120, "{t1}");

        send(&mut cw, r#"{"id":"t2","type":"set_step_timeout","secs":99999}"#).await;
        let t2 = wait_response(&mut lines, "t2").await;
        assert_eq!(t2["success"], true, "{t2}");
        assert_eq!(t2["data"]["step_timeout_secs"], 3600, "clamped to 1h: {t2}");

        send(&mut cw, r#"{"id":"g1","type":"get_state"}"#).await;
        let s1 = wait_response(&mut lines, "g1").await;
        assert_eq!(s1["data"]["step_timeout_secs"], 3600, "{s1}");

        send(&mut cw, r#"{"id":"t3","type":"set_step_timeout","secs":0}"#).await;
        let t3 = wait_response(&mut lines, "t3").await;
        assert_eq!(t3["data"]["step_timeout_secs"], 0, "0 means no limit: {t3}");

        // Malformed command (missing `secs`) is rejected without killing the server.
        send(&mut cw, r#"{"id":"bad","type":"set_step_timeout"}"#).await;
        let bad = wait_response(&mut lines, "bad").await;
        assert_eq!(bad["success"], false, "{bad}");

        send(&mut cw, r#"{"id":"s1","type":"shutdown"}"#).await;
        let _ = wait_response(&mut lines, "s1").await;
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }
}
