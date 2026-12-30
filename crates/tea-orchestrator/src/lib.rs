//! Orchestration layer adapted from MiniMax "Bunny": persistent **Items**
//! (durable work themes), **Tasks** (concrete executions, each in its own
//! session/event log), a bounded parallel dispatcher and a verification
//! **report** per task.
//!
//! Adapted to Tea's reliability core:
//! - every task runs through the full `Runner` (policy/approval gate, verify
//!   gate, ledger, taint, hooks, etc.);
//! - the report is derived from the append-only event log (`file/changed`,
//!   `verify/result`, `usage/reported`) and explicitly lists risks such as
//!   "files changed without passing verify evidence";
//! - concurrency is bounded by a semaphore (default 3, configurable) and tasks
//!   share the workspace (advisory: parallel write tasks on the same files can
//!   conflict — cancel/pause or raise less concurrency for write-heavy work);
//! - not included (deliberately): IM/remote channels, SSH hosts, recurring
//!   schedules, computer-use, 20-way concurrency.
//!
//! Storage: `<workspace>/.tea/orchestrator.json` (atomic save; each
//! operation re-reads the file so a CLI process and an RPC/desktop process see
//! each other's items/tasks). Each task's conversation lives in its own
//! session log in the user's Tea home:
//! `~/.tea/projects/<project-key>/sessions/<session_id>/events.jsonl`
//! (see the `tea_workspace::sessions` module).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tea_core::{ApprovalDecision, ApprovalHandler, ApprovalRequest, DeltaHook, GrantSink, HookRunner, ProviderVerifier, RunConfig, RunOutcome, Runner};
use tea_llm::provider::Provider;
use tea_policy::{PolicyEngine, PolicyMode, Rule};
use tea_protocol::{Event, EventLog};
use tea_tools::tool::{ToolCtx, ToolRegistry};
use tokio::sync::{broadcast, Notify, Semaphore};
use tokio_util::sync::CancellationToken;

/// Default number of tasks allowed to execute concurrently.
pub const DEFAULT_MAX_CONCURRENT: usize = 3;
/// Name of the git branch created for an isolated task (`tea/<task_id>`).
pub const WORKTREE_BRANCH_PREFIX: &str = "tea/";
/// Maximum characters kept in a task title derived from the prompt.
const MAX_TITLE_CHARS: usize = 48;
/// Maximum characters kept in `TaskReport.summary`.
const MAX_SUMMARY_CHARS: usize = 4000;

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub brief: String,
    #[serde(default)]
    pub projects: Vec<String>,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    WaitingApproval,
    Paused,
    Done,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Queued => "queued",
            TaskStatus::Running => "running",
            TaskStatus::WaitingApproval => "waiting_approval",
            TaskStatus::Paused => "paused",
            TaskStatus::Done => "done",
            TaskStatus::Failed => "failed",
            TaskStatus::Cancelled => "cancelled",
        }
    }
    pub fn is_terminal(self) -> bool {
        matches!(self, TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled)
    }

    /// Single transition table for the task lifecycle. Control operations
    /// validate against it before acting: `pause` needs `-> Paused`, `resume`
    /// needs `-> Queued` (from `Paused`), `cancel` needs `-> Cancelled`
    /// (any non-terminal state), and a worker claim needs `Queued -> Running`.
    /// `Cancelled` never moves again. `Done` and `Failed` only move via the
    /// explicit user-initiated follow-up re-open (`-> Queued`, see
    /// [`Orchestrator::follow_up`]); `steer`/`pause`/`resume`/`cancel` still
    /// reject them.
    ///
    /// `Paused -> Done/Failed` and `Queued -> Done/Failed` cover a pause or
    /// resume that raced with a turn which had already finished on its own:
    /// the worker still settles the real outcome instead of leaving a paused
    /// shell with nothing left to run.
    pub fn can_transition(self, to: TaskStatus) -> bool {
        use TaskStatus::*;
        matches!(
            (self, to),
            (Queued, Running)
                | (Queued, Paused)
                | (Queued, Done)
                | (Queued, Failed)
                | (Queued, Cancelled)
                | (Running, WaitingApproval)
                | (Running, Paused)
                | (Running, Done)
                | (Running, Failed)
                | (Running, Cancelled)
                | (WaitingApproval, Running)
                | (WaitingApproval, Paused)
                | (WaitingApproval, Done)
                | (WaitingApproval, Failed)
                | (WaitingApproval, Cancelled)
                | (Paused, Queued)
                | (Paused, Done)
                | (Paused, Failed)
                | (Paused, Cancelled)
                | (Done, Queued)
                | (Failed, Queued)
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskReport {
    #[serde(default)]
    pub summary: String,
    /// Workspace-relative paths changed by successful mutating tool calls
    /// (`file/changed` events; falls back to write/edit/apply_patch tool calls).
    #[serde(default)]
    pub files: Vec<String>,
    /// One line per `verify/result` (or `office_check`) event, e.g. `PASS verify: ok (exit_code=0)`.
    #[serde(default)]
    pub verification: Vec<String>,
    /// Honest caveats: unverified changes, failed last verification, unclean turn.
    #[serde(default)]
    pub risks: Vec<String>,
}

/// Per-task git worktree created when a task runs isolated (Orca-style
/// parallel worktrees). The worktree lives at `<workspace>/.tea/worktrees/<task_id>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskWorktree {
    /// Absolute path of the task's worktree (its working directory).
    pub path: String,
    /// Branch checked out in the worktree (`tea/<task_id>`).
    pub branch: String,
    /// Commit the worktree branched from (HEAD at dispatch time).
    #[serde(default)]
    pub base_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub item_id: String,
    pub title: String,
    pub prompt: String,
    pub status: TaskStatus,
    pub session_id: String,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub started_at: Option<u64>,
    #[serde(default)]
    pub finished_at: Option<u64>,
    pub model: String,
    #[serde(default)]
    pub steps: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub report: Option<TaskReport>,
    /// Whether the task runs in its own git worktree (auto-enabled when the
    /// workspace is a git repository with at least one commit).
    #[serde(default)]
    pub isolate: bool,
    /// The worktree created for an isolated task (kept for review after the
    /// task finishes; removed by `cleanup`).
    #[serde(default)]
    pub worktree: Option<TaskWorktree>,
    /// Inputs accepted for the task that have not completed yet: the
    /// interrupted turn's input plus any queued steers preserved when the task
    /// was paused. The next worker claim after [`Orchestrator::resume`] drains
    /// these and runs them in order on the same session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_inputs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OrchestratorData {
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub tasks: Vec<Task>,
}

/// File-backed item/task store (`<workspace>/.tea/orchestrator.json`).
pub struct Store {
    path: PathBuf,
    data: OrchestratorData,
    /// Held for the lifetime of this read-modify-write transaction. Dropping
    /// the Store closes the handle and releases the cross-thread/process lock.
    _lock: std::fs::File,
}

impl Store {
    /// Open the store for `workspace`. A missing (or empty) file yields an
    /// empty store; a corrupt file is reported as an error, never wiped.
    pub fn open(workspace: &Path) -> Result<Store, String> {
        let path = workspace.join(".tea").join("orchestrator.json");
        let dir = workspace.join(".tea");
        std::fs::create_dir_all(&dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
        let lock_path = dir.join("orchestrator.lock");
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("open orchestrator lock {}: {e}", lock_path.display()))?;
        fs2::FileExt::lock_exclusive(&lock).map_err(|e| format!("lock orchestrator store {}: {e}", lock_path.display()))?;
        if !path.exists() {
            return Ok(Store { path, data: OrchestratorData::default(), _lock: lock });
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if text.trim().is_empty() {
            return Ok(Store { path, data: OrchestratorData::default(), _lock: lock });
        }
        let data: OrchestratorData = serde_json::from_str(&text).map_err(|e| format!("corrupt orchestrator store {}: {e}", path.display()))?;
        Ok(Store { path, data, _lock: lock })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn data(&self) -> &OrchestratorData {
        &self.data
    }

    /// Atomic write (tmp + rename).
    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let body = serde_json::to_string_pretty(&self.data).map_err(|e| format!("serialize store: {e}"))?;
        let tmp = self.path.with_file_name(format!("orchestrator.{}.{}.tmp", std::process::id(), uuid::Uuid::new_v4().simple()));
        let res = (|| -> Result<(), String> {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp).map_err(|e| format!("write {}: {e}", tmp.display()))?;
            f.write_all(body.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
            f.sync_all().map_err(|e| format!("sync {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &self.path).map_err(|e| format!("rename store: {e}"))
        })();
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        res?;
        #[cfg(unix)]
        if let Some(parent) = self.path.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }
}

/// Notifications emitted by the orchestrator (task snapshots + streamed text).
#[derive(Debug, Clone)]
pub enum OrchestratorEvent {
    TaskUpdate { task: Box<Task> },
    TaskDelta { task_id: String, kind: String, delta: String },
}

/// Host-supplied approval bridge for task tools (RPC emits an approval request
/// with `task_id`, CLI answers inline or fails closed).
#[async_trait]
pub trait TaskApprovalHandler: Send + Sync {
    async fn approve_task(&self, task_id: &str, req: ApprovalRequest) -> ApprovalDecision;
}

/// Fail-closed approver that denies every request (useful for non-interactive
/// callers that do not implement approvals).
pub struct DenyAllApprover;

#[async_trait]
impl TaskApprovalHandler for DenyAllApprover {
    async fn approve_task(&self, _task_id: &str, _req: ApprovalRequest) -> ApprovalDecision {
        ApprovalDecision::Deny { feedback: Some("no approver available for task (fail-closed)".into()) }
    }
}

/// Construction parameters for [`Orchestrator`].
pub struct OrchestratorConfig {
    pub workspace: PathBuf,
    pub provider: Arc<dyn Provider>,
    pub registry: Arc<ToolRegistry>,
    /// Policy for the shared workspace (used by non-isolated tasks).
    pub policy: Arc<PolicyEngine>,
    /// Kept for API compatibility only. The live shared `policy` is
    /// authoritative: isolated worktree tasks build their per-worktree policy
    /// from `policy.active_mode()` / `policy.rules()` so live switches (RPC
    /// `set_policy_mode`, `approval_revoke`) apply to worktree tasks too.
    pub policy_mode: PolicyMode,
    pub policy_rules: Vec<Rule>,
    pub grant_sink: Option<Arc<dyn GrantSink>>,
    pub hooks: Option<Arc<dyn HookRunner>>,
    pub verifier_model: Option<String>,
    pub verify_commands: Vec<String>,
    pub run_cfg: RunConfig,
    pub max_concurrent: usize,
    pub approver: Arc<dyn TaskApprovalHandler>,
}

struct TaskHandle {
    cancel: CancellationToken,
    paused: AtomicBool,
    steers: Mutex<VecDeque<String>>,
    /// Worker has acquired a slot and is (or was) running a turn.
    active: AtomicBool,
}

impl TaskHandle {
    fn new() -> Self {
        Self { cancel: CancellationToken::new(), paused: AtomicBool::new(false), steers: Mutex::new(VecDeque::new()), active: AtomicBool::new(false) }
    }
}

struct Inner {
    workspace: PathBuf,
    provider: Arc<dyn Provider>,
    registry: Arc<ToolRegistry>,
    policy: Arc<PolicyEngine>,
    grant_sink: Option<Arc<dyn GrantSink>>,
    hooks: Option<Arc<dyn HookRunner>>,
    verifier_model: Option<String>,
    verify_commands: Vec<String>,
    run_cfg: RunConfig,
    approver: Arc<dyn TaskApprovalHandler>,
    events: broadcast::Sender<OrchestratorEvent>,
    sem: Arc<Semaphore>,
    max_concurrent: usize,
    /// Serializes task lifecycle transitions (claim/spawn, steer, pause,
    /// resume, cancel, shutdown and worker finalization) so the persisted
    /// status, the handle map and queued steer text never disagree.
    control: Mutex<()>,
    handles: Mutex<HashMap<String, Arc<TaskHandle>>>,
    /// Signalled when a worker releases its handle; `resume` waits on it when
    /// a paused task's worker is still unwinding before claiming a new one.
    handle_exit: Notify,
    /// Runtime captured at construction so sync callers on non-runtime threads
    /// can still spawn workers.
    rt: Option<tokio::runtime::Handle>,
    /// Workspace layout convention (resolved once from the workspace; tasks in
    /// isolated worktrees build their own rules per worktree path).
    layout: Arc<tea_layout::LayoutRules>,
}

#[derive(Clone)]
pub struct Orchestrator {
    inner: Arc<Inner>,
}

impl Orchestrator {
    pub fn new(cfg: OrchestratorConfig) -> Self {
        let (events, _) = broadcast::channel(1024);
        let max_concurrent = cfg.max_concurrent.max(1);
        let layout = Arc::new(tea_layout::resolve_for(&cfg.workspace));
        Orchestrator {
            inner: Arc::new(Inner {
                workspace: cfg.workspace,
                provider: cfg.provider,
                registry: cfg.registry,
                policy: cfg.policy,
                grant_sink: cfg.grant_sink,
                hooks: cfg.hooks,
                verifier_model: cfg.verifier_model,
                verify_commands: cfg.verify_commands,
                run_cfg: cfg.run_cfg,
                approver: cfg.approver,
                events,
                sem: Arc::new(Semaphore::new(max_concurrent)),
                max_concurrent,
                control: Mutex::new(()),
                handles: Mutex::new(HashMap::new()),
                handle_exit: Notify::new(),
                rt: tokio::runtime::Handle::try_current().ok(),
                layout,
            }),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<OrchestratorEvent> {
        self.inner.events.subscribe()
    }

    pub fn workspace(&self) -> &Path {
        &self.inner.workspace
    }

    pub fn max_concurrent(&self) -> usize {
        self.inner.max_concurrent
    }

    pub fn store(&self) -> Result<Store, String> {
        Store::open(&self.inner.workspace)
    }

    // ------------------------------------------------------------------ items

    pub fn list_items(&self) -> Result<Vec<Item>, String> {
        Ok(Store::open(&self.inner.workspace)?.data.items)
    }

    pub fn get_item(&self, item_id: &str) -> Result<Item, String> {
        Store::open(&self.inner.workspace)?.data.items.into_iter().find(|i| i.id == item_id).ok_or_else(|| format!("item not found: {item_id}"))
    }

    pub fn create_item(&self, title: &str, goal: &str, brief: &str, projects: Vec<String>) -> Result<Item, String> {
        let title = title.trim();
        if title.is_empty() {
            return Err("item title must not be empty".into());
        }
        let now = now_unix();
        let item = Item {
            id: format!("item_{}", uuid::Uuid::new_v4().simple()),
            title: title.to_string(),
            goal: goal.trim().to_string(),
            brief: brief.to_string(),
            projects: projects.into_iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect(),
            created_at: now,
            updated_at: now,
        };
        let mut store = Store::open(&self.inner.workspace)?;
        store.data.items.push(item.clone());
        store.save()?;
        Ok(item)
    }

    pub fn update_item(
        &self,
        item_id: &str,
        title: Option<String>,
        goal: Option<String>,
        brief: Option<String>,
        projects: Option<Vec<String>>,
    ) -> Result<Item, String> {
        let mut store = Store::open(&self.inner.workspace)?;
        let item = store.data.items.iter_mut().find(|i| i.id == item_id).ok_or_else(|| format!("item not found: {item_id}"))?;
        if let Some(t) = title {
            let t = t.trim();
            if t.is_empty() {
                return Err("item title must not be empty".into());
            }
            item.title = t.to_string();
        }
        if let Some(g) = goal {
            item.goal = g.trim().to_string();
        }
        if let Some(b) = brief {
            item.brief = b;
        }
        if let Some(p) = projects {
            item.projects = p.into_iter().map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
        }
        item.updated_at = now_unix();
        let out = item.clone();
        store.save()?;
        Ok(out)
    }

    /// Delete an item and its tasks. Refuses while any task of the item is
    /// still queued/running/waiting for approval.
    pub fn delete_item(&self, item_id: &str) -> Result<(), String> {
        let mut store = Store::open(&self.inner.workspace)?;
        if !store.data.items.iter().any(|i| i.id == item_id) {
            return Err(format!("item not found: {item_id}"));
        }
        let live: Vec<String> =
            store.data.tasks.iter().filter(|t| t.item_id == item_id && !t.status.is_terminal()).map(|t| format!("{} ({})", t.id, t.status.as_str())).collect();
        if !live.is_empty() {
            return Err(format!("item `{item_id}` still has active task(s): {} — cancel them first", live.join(", ")));
        }
        store.data.items.retain(|i| i.id != item_id);
        store.data.tasks.retain(|t| t.item_id != item_id);
        store.save()?;
        Ok(())
    }

    // ------------------------------------------------------------------ tasks

    pub fn list_tasks(&self, item_id: Option<&str>) -> Result<Vec<Task>, String> {
        let store = Store::open(&self.inner.workspace)?;
        Ok(store.data.tasks.into_iter().filter(|t| item_id.map(|id| t.item_id == id).unwrap_or(true)).collect())
    }

    pub fn get_task(&self, task_id: &str) -> Result<Task, String> {
        Store::open(&self.inner.workspace)?.data.tasks.into_iter().find(|t| t.id == task_id).ok_or_else(|| format!("task not found: {task_id}"))
    }

    /// Dispatch a new task. Without `item_id`, uses the existing item titled
    /// `item_title` (created if missing) or the `"Inbox"` item (created on
    /// demand). Runs asynchronously: the new record is created `queued`, then
    /// atomically claimed (`queued -> running`) for its worker before this
    /// returns. The returned snapshot is the pre-claim record (`queued`).
    pub fn dispatch(&self, item_id: Option<&str>, item_title: Option<&str>, prompt: &str, title: Option<&str>) -> Result<Task, String> {
        self.dispatch_with_isolation(item_id, item_title, prompt, title, None)
    }

    /// Like [`Orchestrator::dispatch`], with explicit worktree isolation
    /// control: `Some(true)` requires a git repository with a commit,
    /// `Some(false)` disables isolation, `None` auto-enables it when the
    /// workspace is a git repository (HEAD exists).
    pub fn dispatch_with_isolation(
        &self,
        item_id: Option<&str>,
        item_title: Option<&str>,
        prompt: &str,
        title: Option<&str>,
        isolate: Option<bool>,
    ) -> Result<Task, String> {
        let task = self.create_task_record(item_id, item_title, prompt, title, isolate)?;
        // Atomically claim the queued record and start exactly one worker; a
        // concurrent claim (double dispatch / resume_queued race) is refused.
        self.inner.claim_and_spawn(&task.id, false)?;
        Ok(task)
    }

    /// Create a `queued` task record in the store (item, session log, initial
    /// event) WITHOUT spawning a worker. Used by a short-lived CLI process:
    /// the task is picked up by `resume_queued` in the next long-lived
    /// RPC/desktop process.
    pub fn enqueue_deferred(&self, item_id: Option<&str>, item_title: Option<&str>, prompt: &str, title: Option<&str>) -> Result<Task, String> {
        self.enqueue_deferred_with_isolation(item_id, item_title, prompt, title, None)
    }

    pub fn enqueue_deferred_with_isolation(
        &self,
        item_id: Option<&str>,
        item_title: Option<&str>,
        prompt: &str,
        title: Option<&str>,
        isolate: Option<bool>,
    ) -> Result<Task, String> {
        self.create_task_record(item_id, item_title, prompt, title, isolate)
    }

    fn create_task_record(
        &self,
        item_id: Option<&str>,
        item_title: Option<&str>,
        prompt: &str,
        title: Option<&str>,
        isolate: Option<bool>,
    ) -> Result<Task, String> {
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            return Err("task prompt must not be empty".into());
        }
        let now = now_unix();
        let mut store = Store::open(&self.inner.workspace)?;
        let item_idx = if let Some(id) = item_id {
            store.data.items.iter().position(|i| i.id == id).ok_or_else(|| format!("item not found: {id}"))?
        } else {
            let wanted = item_title.map(str::trim).filter(|t| !t.is_empty()).unwrap_or("Inbox");
            if let Some(idx) = store.data.items.iter().position(|i| i.title.eq_ignore_ascii_case(wanted)) {
                idx
            } else {
                store.data.items.push(Item {
                    id: format!("item_{}", uuid::Uuid::new_v4().simple()),
                    title: wanted.to_string(),
                    goal: String::new(),
                    brief: String::new(),
                    projects: Vec::new(),
                    created_at: now,
                    updated_at: now,
                });
                store.data.items.len() - 1
            }
        };
        let item = store.data.items[item_idx].clone();
        let task_title = title.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).unwrap_or_else(|| make_title(&prompt));
        let task_id = format!("task_{}", uuid::Uuid::new_v4().simple());
        let ws_abs = abs_path(&self.inner.workspace);
        let supported = git_worktree_supported(&ws_abs);
        let do_isolate = match isolate {
            Some(true) => {
                if !supported {
                    return Err("worktree isolation requires a git repository with at least one commit".into());
                }
                true
            }
            Some(false) => false,
            None => supported,
        };
        let worktree = if do_isolate { Some(create_task_worktree(&ws_abs, &task_id)?) } else { None };
        let task = Task {
            id: task_id,
            item_id: item.id.clone(),
            title: task_title,
            prompt: prompt.clone(),
            status: TaskStatus::Queued,
            session_id: format!("ses_{}", uuid::Uuid::new_v4().simple()),
            created_at: now,
            updated_at: now,
            started_at: None,
            finished_at: None,
            model: self.inner.run_cfg.model.clone(),
            steps: 0,
            tool_calls: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            duration_ms: None,
            summary: None,
            error: None,
            report: None,
            isolate: do_isolate,
            worktree: worktree.clone(),
            pending_inputs: Vec::new(),
        };
        store.data.tasks.push(task.clone());
        store.save()?;
        // Create the task's own session log (independent context).
        let events_path = self.inner.session_events_path(&task.session_id);
        if let Ok(mut log) = EventLog::with_file(&task.session_id, &events_path) {
            let cwd = task.worktree.as_ref().map(|w| w.path.clone()).unwrap_or_else(|| self.inner.workspace.display().to_string());
            log.emit(
                "session/created",
                json!({
                    "cwd": cwd,
                    "model": task.model,
                    "provider": "orchestrator",
                    "transport": "task",
                    "task_id": task.id,
                    "item_id": task.item_id,
                    "worktree": task.worktree.as_ref().map(|w| w.path.clone()),
                }),
            );
        }
        self.inner.emit_task(&task);
        Ok(task)
    }

    /// Pick up tasks that were left `queued` (e.g. created by the CLI without
    /// `--wait`) and start their workers; tasks left `running` /
    /// `waiting_approval` by a previous process (no live worker) are marked
    /// `paused` so they can be resumed with [`Orchestrator::resume`]. Each
    /// queued task is claimed (`queued -> running`) atomically before its
    /// worker is spawned, so concurrent callers never start two workers.
    /// Returns the number of tasks whose work was started. Call once at
    /// RPC/desktop startup.
    pub fn resume_queued(&self) -> usize {
        let _control = self.inner.control.lock().unwrap();
        let live: Vec<String> = self.inner.handles.lock().unwrap().keys().cloned().collect();
        let (to_start, stale) = {
            let Ok(mut store) = Store::open(&self.inner.workspace) else { return 0 };
            let mut to_start: Vec<String> = Vec::new();
            let mut stale: Vec<Task> = Vec::new();
            let now = now_unix();
            for t in store.data.tasks.iter_mut() {
                let has_live = live.iter().any(|id| id == &t.id);
                match t.status {
                    TaskStatus::Queued if !has_live => to_start.push(t.id.clone()),
                    TaskStatus::Running | TaskStatus::WaitingApproval if !has_live => {
                        t.status = TaskStatus::Paused;
                        t.updated_at = now;
                        stale.push(t.clone());
                    }
                    _ => {}
                }
            }
            if to_start.is_empty() && stale.is_empty() {
                return 0;
            }
            if let Err(e) = store.save() {
                eprintln!("orchestrator: {e}");
                return 0;
            }
            (to_start, stale)
        };
        for t in stale {
            self.inner.emit_task(&t);
        }
        let mut started = 0;
        for task_id in to_start {
            if self.inner.claim_and_spawn_locked(&task_id, false).is_ok() {
                started += 1;
            }
        }
        started
    }

    /// Cancel a task (token + persisted `cancelled`). Terminal tasks
    /// (`done`/`failed`/`cancelled`) reject the transition with an error.
    pub fn cancel(&self, task_id: &str) -> Result<Task, String> {
        let _control = self.inner.control.lock().unwrap();
        let task = self.get_task(task_id)?;
        if !task.status.can_transition(TaskStatus::Cancelled) {
            return Err(format!("task {} is {} and cannot be cancelled", task.id, task.status.as_str()));
        }
        let handle = self.inner.handles.lock().unwrap().get(task_id).cloned();
        if let Some(h) = &handle {
            h.paused.store(false, Ordering::SeqCst);
            h.cancel.cancel();
        }
        let now = now_unix();
        let updated = self.inner.update_task(task_id, |t| {
            if t.status.can_transition(TaskStatus::Cancelled) {
                t.status = TaskStatus::Cancelled;
                t.finished_at = Some(now);
                t.error = None;
                t.pending_inputs.clear();
            }
        });
        updated.ok_or_else(|| format!("task not found: {task_id}"))
    }

    /// Pause a task: only `queued`/`running`/`waiting_approval` tasks can be
    /// paused. Interrupts the current turn (if any) and keeps the task
    /// resumable via [`Orchestrator::resume`], preserving queued steers.
    pub fn pause(&self, task_id: &str) -> Result<Task, String> {
        let _control = self.inner.control.lock().unwrap();
        let task = self.get_task(task_id)?;
        if !task.status.can_transition(TaskStatus::Paused) {
            return Err(format!("task {} is {} and cannot be paused", task.id, task.status.as_str()));
        }
        let handle = self.inner.handles.lock().unwrap().get(task_id).cloned();
        if let Some(h) = &handle {
            h.paused.store(true, Ordering::SeqCst);
            h.cancel.cancel();
        }
        let updated = self.inner.update_task(task_id, |t| {
            if t.status.can_transition(TaskStatus::Paused) {
                t.status = TaskStatus::Paused;
                t.finished_at = None;
                t.error = None;
            }
        });
        updated.ok_or_else(|| format!("task not found: {task_id}"))
    }

    /// Resume a paused task (`paused -> queued` only). The next worker claim
    /// (`queued -> running`) drains the inputs preserved at pause time — the
    /// interrupted turn's input first, then any queued steers — and runs them
    /// on the same session. If the paused task's previous worker is still
    /// unwinding, the claim waits for it to release its handle before spawning,
    /// so a resume never runs two workers for one task.
    pub fn resume(&self, task_id: &str) -> Result<Task, String> {
        let _control = self.inner.control.lock().unwrap();
        self.resume_locked(task_id)
    }

    /// [`Orchestrator::resume`] with the control lock already held.
    fn resume_locked(&self, task_id: &str) -> Result<Task, String> {
        let task = self.get_task(task_id)?;
        // `resume` is only legal from `Paused`; `Done`/`Failed` may move to
        // `Queued` only through the explicit follow-up re-open
        // (`Orchestrator::follow_up`), never through resume.
        if task.status != TaskStatus::Paused {
            return Err(match task.status {
                TaskStatus::Queued => format!("task {} is already queued", task.id),
                TaskStatus::Running | TaskStatus::WaitingApproval => format!("task {} is already {}", task.id, task.status.as_str()),
                TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled => {
                    format!("task {} already finished ({}) and cannot be resumed", task.id, task.status.as_str())
                }
                TaskStatus::Paused => format!("task {} cannot be resumed", task.id),
            });
        }
        let queued = self
            .inner
            .update_task(task_id, |t| {
                if t.status == TaskStatus::Paused {
                    t.status = TaskStatus::Queued;
                    t.finished_at = None;
                    t.error = None;
                }
            })
            .ok_or_else(|| format!("task not found: {task_id}"))?;
        self.start_queued_locked(task_id, queued).inspect_err(|_| {
            self.inner.update_task(task_id, |t| {
                if t.status == TaskStatus::Queued {
                    t.status = TaskStatus::Paused;
                }
            });
        })
    }

    /// Claim and spawn a task whose persisted status is already `Queued`
    /// (with its `pending_inputs` set), or — when the previous worker is
    /// still unwinding — wait for it to release its handle and then claim.
    /// The control lock must be held.
    fn start_queued_locked(&self, task_id: &str, queued: Task) -> Result<Task, String> {
        let spawning = self.inner.handles.lock().unwrap().contains_key(task_id);
        if !spawning {
            // No old worker: claim and spawn right away under this lock.
            return self.inner.claim_and_spawn_locked(task_id, true);
        }
        // The old worker is still unwinding. Wait until it has handed over
        // its pending inputs and released the handle, then claim.
        let inner = self.inner.clone();
        let tid = task_id.to_string();
        self.inner.spawn_task(async move {
            loop {
                let notified = inner.handle_exit.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !inner.handles.lock().unwrap().contains_key(&tid) {
                    break;
                }
                notified.await;
            }
            if let Err(e) = inner.claim_and_spawn(&tid, true) {
                eprintln!("orchestrator: resume {tid}: {e}");
            }
        });
        Ok(queued)
    }

    /// Best-effort cleanup for process shutdown: cancel live workers and mark
    /// their tasks `paused` (resumable later via [`Orchestrator::resume`]).
    pub fn shutdown(&self) {
        let _control = self.inner.control.lock().unwrap();
        let handles: Vec<(String, Arc<TaskHandle>)> = self.inner.handles.lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (_, h) in &handles {
            h.paused.store(true, Ordering::SeqCst);
            h.cancel.cancel();
        }
        let Ok(mut store) = Store::open(&self.inner.workspace) else { return };
        let mut changed = Vec::new();
        let now = now_unix();
        for t in store.data.tasks.iter_mut() {
            if matches!(t.status, TaskStatus::Running | TaskStatus::WaitingApproval | TaskStatus::Queued)
                && t.status.can_transition(TaskStatus::Paused)
                && handles.iter().any(|(id, _)| id == &t.id)
            {
                t.status = TaskStatus::Paused;
                t.updated_at = now;
                changed.push(t.clone());
            }
        }
        if !changed.is_empty() {
            if let Err(e) = store.save() {
                eprintln!("orchestrator: {e}");
            }
            for t in changed {
                self.inner.emit_task(&t);
            }
        }
    }

    /// Steer a task with follow-up text.
    ///
    /// Accepted only while the task is actively `running` or `waiting_approval`
    /// in this process (a live worker handle whose `active` flag is set). The
    /// text is appended to the worker's follow-up queue and runs as the next
    /// turn of the same session once the current turn ends (queued steers are
    /// preserved across pause/resume).
    ///
    /// Errors instead of silently dropping text: `queued` ("not started"),
    /// `paused` ("resume it before steering"), `done`/`failed`/`cancelled`
    /// ("already finished"), a task running in another process, or a worker
    /// that is stopping.
    pub fn steer(&self, task_id: &str, text: &str) -> Result<Task, String> {
        let _control = self.inner.control.lock().unwrap();
        self.steer_locked(task_id, text)
    }

    /// [`Orchestrator::steer`] with the control lock already held.
    fn steer_locked(&self, task_id: &str, text: &str) -> Result<Task, String> {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err("steer text must not be empty".into());
        }
        let task = self.get_task(task_id)?;
        match task.status {
            TaskStatus::Queued => return Err("task has not started yet; wait until it is running before steering".into()),
            TaskStatus::Paused => return Err("task is paused; resume it before steering".into()),
            TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled => {
                return Err(format!("task already finished ({}); it cannot be steered", task.status.as_str()));
            }
            TaskStatus::Running | TaskStatus::WaitingApproval => {}
        }
        let handle = self.inner.handles.lock().unwrap().get(task_id).cloned();
        let Some(handle) = handle else {
            return Err("task is running in another process; use desktop/RPC to steer it".into());
        };
        if handle.cancel.is_cancelled() || handle.paused.load(Ordering::SeqCst) {
            return Err("task is stopping; wait for it to pause or finish before steering".into());
        }
        if !handle.active.load(Ordering::SeqCst) {
            return Err("task has not started yet; wait until it is running before steering".into());
        }
        handle.steers.lock().unwrap().push_back(text);
        Ok(self.get_task(task_id).unwrap_or(task))
    }

    /// Give a task follow-up input when it is not actively running.
    ///
    /// [`Orchestrator::steer`] is strict: it only accepts text while a live
    /// worker is running the task and errors otherwise. `follow_up` is the
    /// explicit "run another turn on this task's session" operation for a
    /// stopped task:
    /// - `paused`: the text is queued behind any inputs preserved by the pause
    ///   and the task is resumed (`paused -> queued`), like
    ///   [`Orchestrator::resume`];
    /// - `done` / `failed`: the task is re-opened (`-> queued`, the only way a
    ///   terminal task moves again) with the text as its next input. `steps`
    ///   and the session id carry over, so the follow-up runs as a new turn on
    ///   the same session;
    /// - `running` / `waiting_approval`: same as [`Orchestrator::steer`]
    ///   (accepted only with a live worker in this process);
    /// - `queued`, `cancelled`, or a task running in another process: `Err`.
    pub fn follow_up(&self, task_id: &str, text: &str) -> Result<Task, String> {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err("follow-up text must not be empty".into());
        }
        let _control = self.inner.control.lock().unwrap();
        let task = self.get_task(task_id)?;
        match task.status {
            TaskStatus::Cancelled => return Err("cancelled task cannot be resumed".into()),
            TaskStatus::Queued => return Err("task has not started yet; wait until it is running before steering".into()),
            TaskStatus::Running | TaskStatus::WaitingApproval => return self.steer_locked(task_id, &text),
            TaskStatus::Paused | TaskStatus::Done | TaskStatus::Failed => {}
        }
        let previous = task.status;
        let queued = self
            .inner
            .update_task(task_id, |t| {
                if t.status == previous && t.status.can_transition(TaskStatus::Queued) {
                    t.status = TaskStatus::Queued;
                    t.finished_at = None;
                    t.error = None;
                    t.pending_inputs.push(text.clone());
                }
            })
            .ok_or_else(|| format!("task not found: {task_id}"))?;
        if queued.status != TaskStatus::Queued || queued.pending_inputs.last().map(String::as_str) != Some(text.as_str()) {
            return Err(format!("task {} changed state; follow-up was not queued", queued.id));
        }
        self.start_queued_locked(task_id, queued).inspect_err(|_| {
            self.inner.update_task(task_id, |t| {
                if t.status == TaskStatus::Queued {
                    t.status = previous;
                    if t.pending_inputs.last().map(String::as_str) == Some(text.as_str()) {
                        t.pending_inputs.pop();
                    }
                }
            });
        })
    }

    /// Remove the git worktree created for an isolated task and optionally
    /// delete its branch. Refuses active tasks unless `force` (which cancels
    /// first and waits briefly for the worker to stop).
    pub fn cleanup(&self, task_id: &str, force: bool, delete_branch: bool) -> Result<Task, String> {
        let task = self.get_task(task_id)?;
        let Some(wt) = task.worktree.clone() else {
            return Err("task has no worktree to clean up".into());
        };
        if matches!(task.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
            if !force {
                return Err(format!("task is {:?}; pass force to cancel it and clean up the worktree", task.status));
            }
            let _ = self.cancel(task_id);
            for _ in 0..50 {
                if !self.inner.handles.lock().unwrap().contains_key(task_id) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        let ws = abs_path(&self.inner.workspace);
        let wt_path = Path::new(&wt.path);
        if wt_path.exists() {
            let mut args: Vec<&str> = vec!["worktree", "remove"];
            if force {
                args.push("--force");
            }
            args.push(&wt.path);
            let out = git_run(&ws, &args)?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                if err.contains("modified") || err.contains("untracked") {
                    return Err(format!("worktree has uncommitted changes (use force, or inspect `te task diff {}`): {}", task_id, err.trim()));
                }
                return Err(format!("git worktree remove failed: {}", err.trim()));
            }
        } else {
            let _ = git_run(&ws, &["worktree", "prune"]);
        }
        if delete_branch {
            let out = git_run(&ws, &["branch", "-D", &wt.branch])?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                if !err.contains("not found") {
                    return Err(format!("git branch -D failed: {}", err.trim()));
                }
            }
        }
        self.inner
            .update_task(task_id, |t| {
                t.worktree = None;
            })
            .ok_or_else(|| format!("task not found after cleanup: {task_id}"))
    }

    /// Unified diff of a task's worktree (or the main workspace when the task
    /// is not isolated): `git diff HEAD` (falls back to `git diff`). Capped at
    /// ~200 KB.
    pub fn task_diff(&self, task_id: &str) -> Result<String, String> {
        let task = self.get_task(task_id)?;
        let dir = task.worktree.as_ref().map(|w| PathBuf::from(&w.path)).unwrap_or_else(|| abs_path(&self.inner.workspace));
        if !dir.exists() {
            return Err(format!("diff directory does not exist: {}", dir.display()));
        }
        let out = match git_run(&dir, &["diff", "--no-color", "HEAD"]) {
            Ok(o) if o.status.success() => o,
            _ => git_run(&dir, &["diff", "--no-color"])?,
        };
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("git diff failed: {}", err.trim()));
        }
        let mut text = String::from_utf8_lossy(&out.stdout).to_string();
        if text.len() > 200_000 {
            let mut cut = 200_000;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push_str("\n[... diff truncated ...]\n");
        }
        Ok(text)
    }

    /// Apply an isolated task's complete worktree delta (including new and
    /// binary files) to the main workspace as an unstaged patch.
    ///
    /// The main workspace must have no staged or unstaged tracked changes. The
    /// patch is checked before application, so a conflict leaves both sides
    /// untouched. The worktree and branch remain available for review/cleanup.
    pub fn apply(&self, task_id: &str) -> Result<Task, String> {
        let task = self.get_task(task_id)?;
        let Some(wt) = task.worktree.clone() else {
            return Err("task has no isolated worktree to apply".into());
        };
        if self.inner.handles.lock().unwrap().contains_key(task_id) {
            return Err("task worker is still active; wait for completion or pause/cancel it first".into());
        }
        let wt_path = PathBuf::from(&wt.path);
        if !wt_path.is_dir() {
            return Err(format!("task worktree does not exist: {}", wt_path.display()));
        }
        let ws = abs_path(&self.inner.workspace);
        for args in [["diff", "--quiet"].as_slice(), ["diff", "--cached", "--quiet"].as_slice()] {
            let clean = git_run(&ws, args)?;
            if clean.status.code() == Some(1) {
                return Err("main workspace has tracked staged or unstaged changes; commit/stash them before applying a task".into());
            }
            if !clean.status.success() && clean.status.code() != Some(0) {
                return Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&clean.stderr).trim()));
            }
        }

        let added = git_run(&wt_path, &["add", "-A"])?;
        if !added.status.success() {
            return Err(format!("git add in task worktree failed: {}", String::from_utf8_lossy(&added.stderr).trim()));
        }
        let diff = git_run(&wt_path, &["diff", "--cached", "--binary", "--no-ext-diff", "--no-color", "HEAD"])?;
        if !diff.status.success() {
            return Err(format!("git diff in task worktree failed: {}", String::from_utf8_lossy(&diff.stderr).trim()));
        }
        if diff.stdout.is_empty() {
            return Err("task worktree has no changes to apply".into());
        }
        if diff.stdout.len() > 20 * 1024 * 1024 {
            return Err(format!("task patch is too large to apply safely ({} bytes; limit 20 MiB)", diff.stdout.len()));
        }
        let checked = git_run_with_input(&ws, &["apply", "--check", "--binary", "-"], &diff.stdout)?;
        if !checked.status.success() {
            return Err(format!("task patch does not apply cleanly: {}", String::from_utf8_lossy(&checked.stderr).trim()));
        }
        let applied = git_run_with_input(&ws, &["apply", "--binary", "-"], &diff.stdout)?;
        if !applied.status.success() {
            return Err(format!("task patch application failed: {}", String::from_utf8_lossy(&applied.stderr).trim()));
        }
        Ok(task)
    }
}

fn abs_path(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|c| c.join(p)).unwrap_or_else(|_| p.to_path_buf())
    }
}

fn git_run(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    std::process::Command::new("git").arg("-C").arg(dir).args(args).output().map_err(|e| format!("failed to run git: {e}"))
}

fn git_run_with_input(dir: &Path, args: &[&str], input: &[u8]) -> Result<std::process::Output, String> {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).map_err(|e| format!("write git stdin: {e}"))?;
    }
    child.wait_with_output().map_err(|e| format!("wait for git: {e}"))
}

fn git_ok_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let out = git_run(dir, args).ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

/// True when `workspace` is inside a git work tree with at least one commit.
pub fn git_worktree_supported(workspace: &Path) -> bool {
    if git_ok_stdout(workspace, &["rev-parse", "--is-inside-work-tree"]).as_deref() != Some("true") {
        return false;
    }
    git_ok_stdout(workspace, &["rev-parse", "--verify", "HEAD"]).is_some()
}

fn create_task_worktree(workspace: &Path, task_id: &str) -> Result<TaskWorktree, String> {
    let base_ref = git_ok_stdout(workspace, &["rev-parse", "HEAD"]);
    let path = workspace.join(".tea").join("worktrees").join(task_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create worktree dir: {e}"))?;
    }
    let branch = format!("{WORKTREE_BRANCH_PREFIX}{task_id}");
    let path_s = path.to_string_lossy().to_string();
    let out = git_run(workspace, &["worktree", "add", "-b", &branch, &path_s, "HEAD"])?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.trim();
        return Err(format!("git worktree add failed: {}", if msg.is_empty() { "unknown error" } else { msg }));
    }
    Ok(TaskWorktree { path: path_s, branch, base_ref })
}

fn make_title(prompt: &str) -> String {
    let flat: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = flat.chars().count();
    if n <= MAX_TITLE_CHARS {
        flat
    } else {
        let mut t: String = flat.chars().take(MAX_TITLE_CHARS).collect();
        t.push('…');
        t
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Totals {
    steps: u64,
    tool_calls: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
}

fn totals_from(events: &[Event]) -> Totals {
    let mut t = Totals::default();
    for e in events {
        match e.kind.as_str() {
            "step/started" => t.steps += 1,
            "tool/call" => t.tool_calls += 1,
            "usage/reported" => {
                t.input_tokens += e.data["input_tokens"].as_u64().unwrap_or(0);
                t.output_tokens += e.data["output_tokens"].as_u64().unwrap_or(0);
                t.cache_read_tokens += e.data["cache_read_tokens"].as_u64().unwrap_or(0);
            }
            _ => {}
        }
    }
    t
}

fn apply_totals(task: &mut Task, t: &Totals) {
    task.steps = t.steps;
    task.tool_calls = t.tool_calls;
    task.input_tokens = t.input_tokens;
    task.output_tokens = t.output_tokens;
    task.cache_read_tokens = t.cache_read_tokens;
}

/// Build the verification report for a task from its append-only event log.
fn build_report(events: &[Event], outcome: &RunOutcome) -> TaskReport {
    let mut files: Vec<String> = Vec::new();
    for e in events {
        if e.kind == "file/changed" && e.data["scope_violation"] != true {
            if let Some(p) = e.data["path"].as_str() {
                if !p.is_empty() && !files.iter().any(|x| x == p) {
                    files.push(p.to_string());
                }
            }
        }
    }
    if files.is_empty() {
        // Fallback: mutating tool calls (e.g. events predating file/changed).
        for e in events {
            if e.kind != "tool/call" {
                continue;
            }
            let name = e.data["name"].as_str().unwrap_or("");
            if matches!(name, "write" | "edit" | "apply_patch" | "revert" | "office_create" | "office_edit") {
                if let Some(p) = e.data["args"]["path"].as_str() {
                    if !p.is_empty() && !files.iter().any(|x| x == p) {
                        files.push(p.to_string());
                    }
                }
            }
        }
    }
    let mut verification: Vec<String> = Vec::new();
    let mut last_verify: Option<bool> = None;
    for e in events {
        if e.kind != "verify/result" {
            continue;
        }
        let passed = e.data["passed"].as_bool().unwrap_or(false);
        last_verify = Some(passed);
        let kind = e.data["kind"].as_str().filter(|k| *k == "office_check").unwrap_or("verify");
        let head: String = e.data["summary"].as_str().unwrap_or("").lines().next().unwrap_or("").chars().take(200).collect();
        let exit = e.data["exit_code"].as_i64().map(|c| format!(" exit_code={c}")).unwrap_or_default();
        verification.push(format!("{} {}: {}{}", if passed { "PASS" } else { "FAIL" }, kind, head.trim(), exit));
    }
    let summary = match outcome {
        RunOutcome::Finished { text } => text.chars().take(MAX_SUMMARY_CHARS).collect(),
        _ => String::new(),
    };
    let mut risks: Vec<String> = Vec::new();
    if !files.is_empty() && last_verify != Some(true) {
        risks.push("unverified: files changed without passing verify evidence".to_string());
    }
    if last_verify == Some(false) {
        risks.push("last verification failed".to_string());
    }
    if !matches!(outcome, RunOutcome::Finished { .. }) {
        risks.push("turn did not finish cleanly".to_string());
    }
    TaskReport { summary, files, verification, risks }
}

struct TaskApprover {
    inner: Arc<Inner>,
    task_id: String,
    handle: Arc<TaskHandle>,
}

#[async_trait]
impl ApprovalHandler for TaskApprover {
    async fn approve(&self, req: ApprovalRequest) -> ApprovalDecision {
        if !self.handle.cancel.is_cancelled() && !self.handle.paused.load(Ordering::SeqCst) {
            self.inner.set_status(&self.task_id, TaskStatus::WaitingApproval);
        }
        // Stop waiting promptly when the task is paused or cancelled; dropping
        // the approver future also clears its pending request (RAII guard).
        let dec = tokio::select! {
            biased;
            _ = self.handle.cancel.cancelled() => ApprovalDecision::Deny { feedback: Some("task was paused or cancelled while waiting for approval".into()) },
            dec = self.inner.approver.approve_task(&self.task_id, req) => dec,
        };
        if !self.handle.cancel.is_cancelled() && !self.handle.paused.load(Ordering::SeqCst) {
            self.inner.set_status(&self.task_id, TaskStatus::Running);
        }
        dec
    }
}

impl Inner {
    fn session_events_path(&self, session_id: &str) -> PathBuf {
        tea_workspace::sessions::new_session_events_path(&self.workspace, session_id)
    }

    fn emit_task(&self, task: &Task) {
        let _ = self.events.send(OrchestratorEvent::TaskUpdate { task: Box::new(task.clone()) });
    }

    /// Spawn a background task on the runtime captured at construction (or the
    /// ambient one when the orchestrator was created outside a runtime).
    fn spawn_task<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        match &self.rt {
            Some(rt) => {
                rt.spawn(fut);
            }
            None => {
                tokio::spawn(fut);
            }
        }
    }

    /// Current persisted snapshot of one task.
    fn task_snapshot(&self, task_id: &str) -> Option<Task> {
        Store::open(&self.workspace).ok()?.data.tasks.into_iter().find(|t| t.id == task_id)
    }

    /// Re-read the store, mutate one task in place, persist and emit
    /// `TaskUpdate`. Returns the updated task (or `None` if it vanished).
    fn update_task(&self, task_id: &str, f: impl FnOnce(&mut Task)) -> Option<Task> {
        let mut store = match Store::open(&self.workspace) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("orchestrator: {e}");
                return None;
            }
        };
        let task = store.data.tasks.iter_mut().find(|t| t.id == task_id)?;
        f(task);
        task.updated_at = now_unix();
        let out = task.clone();
        if let Err(e) = store.save() {
            eprintln!("orchestrator: {e}");
        }
        self.emit_task(&out);
        Some(out)
    }

    /// Apply one FSM-checked status transition (`to` must be legal from the
    /// current state, see [`TaskStatus::can_transition`]); refused transitions
    /// leave the task untouched.
    fn set_status(&self, task_id: &str, to: TaskStatus) -> Option<Task> {
        let _control = self.control.lock().unwrap();
        self.update_task(task_id, |t| {
            if t.status.can_transition(to) {
                t.status = to;
            }
        })
    }

    /// Atomically claim a `queued` task and spawn its worker (`queued ->
    /// running`). Refuses when the task already has a live handle or is not
    /// queued, so two callers can never start two workers for one task.
    fn claim_and_spawn(self: &Arc<Self>, task_id: &str, resume: bool) -> Result<Task, String> {
        let _control = self.control.lock().unwrap();
        self.claim_and_spawn_locked(task_id, resume)
    }

    /// [`Inner::claim_and_spawn`] with the control lock already held.
    fn claim_and_spawn_locked(self: &Arc<Self>, task_id: &str, resume: bool) -> Result<Task, String> {
        if self.handles.lock().unwrap().contains_key(task_id) {
            return Err(format!("task {task_id} already has a live worker"));
        }
        let mut store = Store::open(&self.workspace)?;
        let idx = store.data.tasks.iter().position(|t| t.id == task_id).ok_or_else(|| format!("task not found: {task_id}"))?;
        let task = &mut store.data.tasks[idx];
        if task.status != TaskStatus::Queued || !task.status.can_transition(TaskStatus::Running) {
            return Err(format!("task {task_id} is {} and cannot be started", task.status.as_str()));
        }
        task.status = TaskStatus::Running;
        task.error = None;
        task.finished_at = None;
        task.updated_at = now_unix();
        let pending: Vec<String> = std::mem::take(&mut task.pending_inputs);
        let resumed = resume || !pending.is_empty();
        let inputs: VecDeque<String> = if pending.is_empty() { VecDeque::from([task.prompt.clone()]) } else { pending.into() };
        let snapshot = task.clone();
        let handle = Arc::new(TaskHandle::new());
        store.save()?;
        drop(store);
        self.handles.lock().unwrap().insert(task_id.to_string(), handle.clone());
        self.emit_task(&snapshot);
        let inner = self.clone();
        let tid = task_id.to_string();
        self.spawn_task(async move {
            inner.worker_loop(tid, inputs, resumed, handle).await;
        });
        Ok(snapshot)
    }

    /// Release a worker's handle (clear `active`, remove the map entry) and
    /// wake any `resume` waiter. Callers must hold the control lock.
    fn cleanup_handle_locked(&self, task_id: &str, handle: &Arc<TaskHandle>) {
        handle.active.store(false, Ordering::SeqCst);
        {
            let mut g = self.handles.lock().unwrap();
            if let Some(existing) = g.get(task_id) {
                if Arc::ptr_eq(existing, handle) {
                    g.remove(task_id);
                }
            }
        }
        self.handle_exit.notify_waiters();
    }

    /// Worker exit for the semaphore-closed / vanished-task paths: just release
    /// the handle.
    fn release_worker(&self, task_id: &str, handle: &Arc<TaskHandle>) {
        let _control = self.control.lock().unwrap();
        self.cleanup_handle_locked(task_id, handle);
    }

    /// Stop a worker whose turn was interrupted (`Cancelled` outcome or a
    /// cancel observed before starting). Under the control lock:
    /// - paused: keep/restore `Paused` (or leave `Queued` when `resume` already
    ///   raced in) and preserve the interrupted input plus remaining queued
    ///   steers in `Task.pending_inputs` so nothing is lost;
    /// - cancelled: clear pending inputs and settle `Cancelled`.
    ///
    /// Always releases the handle so a pending resume can claim the task.
    fn stop_worker(&self, task_id: &str, handle: &Arc<TaskHandle>, interrupted: Option<String>, pending: &mut VecDeque<String>) {
        let _control = self.control.lock().unwrap();
        let paused = handle.paused.load(Ordering::SeqCst);
        let mut replay: Vec<String> = Vec::new();
        if let Some(text) = interrupted {
            replay.push(text);
        }
        replay.extend(pending.drain(..));
        replay.extend(handle.steers.lock().unwrap().drain(..));
        if paused {
            self.update_task(task_id, |t| {
                // `resume` may have already flipped Paused -> Queued while this
                // worker was stopping: keep Queued so its pending claim starts
                // the replacement worker with the inputs handed over below.
                if t.status != TaskStatus::Queued && t.status.can_transition(TaskStatus::Paused) {
                    t.status = TaskStatus::Paused;
                    t.finished_at = None;
                    t.error = None;
                }
                if !t.status.is_terminal() && !replay.is_empty() {
                    let mut merged = replay;
                    merged.extend(std::mem::take(&mut t.pending_inputs));
                    t.pending_inputs = merged;
                }
            });
        } else {
            self.update_task(task_id, |t| {
                t.pending_inputs.clear();
                if t.status.can_transition(TaskStatus::Cancelled) {
                    t.status = TaskStatus::Cancelled;
                    t.finished_at = Some(now_unix());
                    t.error = None;
                }
            });
        }
        self.cleanup_handle_locked(task_id, handle);
    }

    /// Settle a cleanly `Finished` turn. Returns the next input to run (queued
    /// steers on the live handle or preserved pending inputs) or `None` when
    /// the task settled (done / paused / cancelled) and the worker should exit.
    fn finish_turn(&self, task_id: &str, handle: &Arc<TaskHandle>, pending: &mut VecDeque<String>) -> Option<String> {
        let _control = self.control.lock().unwrap();
        let now = now_unix();
        if handle.paused.load(Ordering::SeqCst) {
            let mut rest: Vec<String> = pending.drain(..).collect();
            rest.extend(handle.steers.lock().unwrap().drain(..));
            self.update_task(task_id, |t| {
                if t.status.is_terminal() {
                    return;
                }
                if rest.is_empty() {
                    // The turn finished before the pause took effect (or resume
                    // raced in while finishing) and nothing else is queued:
                    // settle to Done instead of leaving an unresumable shell.
                    if t.status == TaskStatus::Queued || t.status.can_transition(TaskStatus::Done) {
                        t.status = TaskStatus::Done;
                        t.error = None;
                        t.finished_at = Some(now);
                        if let Some(st) = t.started_at {
                            t.duration_ms = Some(now.saturating_sub(st).saturating_mul(1000));
                        }
                    }
                    t.pending_inputs.clear();
                    return;
                }
                if t.status != TaskStatus::Queued && t.status.can_transition(TaskStatus::Paused) {
                    t.status = TaskStatus::Paused;
                    t.finished_at = None;
                    t.error = None;
                }
                let mut merged = rest;
                merged.extend(std::mem::take(&mut t.pending_inputs));
                t.pending_inputs = merged;
            });
            return None;
        }
        // Not paused: a cancel that raced with the finish wins; don't run more.
        match self.task_snapshot(task_id).map(|t| t.status) {
            Some(TaskStatus::Running) | Some(TaskStatus::WaitingApproval) => {}
            _ => return None,
        }
        let next = pending.pop_front().or_else(|| handle.steers.lock().unwrap().pop_front());
        match next {
            Some(text) => {
                self.update_task(task_id, |t| {
                    if t.status == TaskStatus::Running || t.status == TaskStatus::WaitingApproval {
                        t.status = TaskStatus::Running;
                        t.finished_at = None;
                        t.error = None;
                    }
                });
                Some(text)
            }
            None => {
                self.update_task(task_id, |t| {
                    if t.status.can_transition(TaskStatus::Done) {
                        t.status = TaskStatus::Done;
                        t.error = None;
                        t.finished_at = Some(now);
                        if let Some(st) = t.started_at {
                            t.duration_ms = Some(now.saturating_sub(st).saturating_mul(1000));
                        }
                    }
                    t.pending_inputs.clear();
                });
                None
            }
        }
    }

    /// Settle a turn that did not finish cleanly (`Error`/`MaxSteps`). A
    /// cancelled task stays cancelled; otherwise the failure is terminal.
    fn finish_failed_turn(&self, task_id: &str, error_msg: Option<String>) {
        let _control = self.control.lock().unwrap();
        let now = now_unix();
        self.update_task(task_id, |t| {
            t.pending_inputs.clear();
            if t.status.can_transition(TaskStatus::Failed) {
                t.status = TaskStatus::Failed;
                t.error = error_msg.clone();
                t.finished_at = Some(now);
                if let Some(st) = t.started_at {
                    t.duration_ms = Some(now.saturating_sub(st).saturating_mul(1000));
                }
            }
        });
    }

    async fn worker_loop(self: Arc<Self>, task_id: String, mut pending: VecDeque<String>, resume: bool, handle: Arc<TaskHandle>) {
        // Wait for a concurrency slot, unless cancelled/paused before starting.
        let permit = tokio::select! {
            biased;
            _ = handle.cancel.cancelled() => {
                self.stop_worker(&task_id, &handle, None, &mut pending);
                return;
            }
            p = self.sem.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => {
                    self.release_worker(&task_id, &handle);
                    return;
                }
            },
        };
        handle.active.store(true, Ordering::SeqCst);
        // Re-check under the control lock: the task may have been paused or
        // cancelled between the claim and acquiring a slot.
        let ready = {
            let _control = self.control.lock().unwrap();
            match self.task_snapshot(&task_id) {
                Some(t) if t.status == TaskStatus::Running && !handle.cancel.is_cancelled() => {
                    if t.started_at.is_none() {
                        let started = now_unix();
                        self.update_task(&task_id, |t| {
                            if t.status == TaskStatus::Running && t.started_at.is_none() {
                                t.started_at = Some(started);
                            }
                        });
                    }
                    true
                }
                _ => false,
            }
        };
        if !ready {
            self.stop_worker(&task_id, &handle, None, &mut pending);
            return;
        }
        let Some(task_snapshot) = self.task_snapshot(&task_id) else {
            self.stop_worker(&task_id, &handle, None, &mut pending);
            return;
        };
        // Isolated tasks run with their worktree as the working directory and
        // a policy engine rooted there; everything else uses the main workspace.
        let task_cwd = task_snapshot.worktree.as_ref().map(|w| PathBuf::from(&w.path)).unwrap_or_else(|| self.workspace.clone());
        let task_policy = if task_snapshot.worktree.is_some() {
            // Root the per-worktree engine at the worktree, but take the live
            // mode/rules from the shared policy so UI mode switches and grant
            // revocations made after startup apply to isolated tasks too.
            Arc::new(PolicyEngine::new(&task_cwd, self.policy.active_mode(), self.policy.rules()))
        } else {
            self.policy.clone()
        };
        let events_path = self.session_events_path(&task_snapshot.session_id);
        // A session log that cannot be replayed (or created) fails the task
        // loudly. Silently falling back to an in-memory log would drop all
        // persistence for the task and, on resume, restart the conversation
        // from an empty history while the on-disk log stays stale.
        let fail_log = |message: String| {
            let now = now_unix();
            self.update_task(&task_id, |t| {
                t.status = TaskStatus::Failed;
                t.error = Some(message.clone());
                t.finished_at = Some(now);
                if let Some(st) = t.started_at {
                    t.duration_ms = Some(now.saturating_sub(st).saturating_mul(1000));
                }
            });
            self.release_worker(&task_id, &handle);
        };
        let log = if events_path.exists() {
            match EventLog::replay(&events_path) {
                Ok(l) => l,
                Err(error) => {
                    fail_log(format!("cannot replay session log {}: {error}", events_path.display()));
                    drop(permit);
                    return;
                }
            }
        } else {
            let mut l = match EventLog::with_file(&task_snapshot.session_id, &events_path) {
                Ok(l) => l,
                Err(error) => {
                    fail_log(format!("cannot create session log {}: {error}", events_path.display()));
                    drop(permit);
                    return;
                }
            };
            l.emit(
                "session/created",
                json!({
                    "cwd": self.workspace.display().to_string(),
                    "model": task_snapshot.model,
                    "provider": "orchestrator",
                    "transport": "task",
                    "task_id": task_id,
                    "item_id": task_snapshot.item_id,
                }),
            );
            l
        };
        let log = Arc::new(Mutex::new(log));
        let model = task_snapshot.model.clone();
        let mut first_turn = true;
        let mut current = pending.pop_front();
        while let Some(input) = current.take() {
            if handle.cancel.is_cancelled() {
                self.stop_worker(&task_id, &handle, Some(input), &mut pending);
                return;
            }
            let mut ctx = ToolCtx::new(&task_cwd, self.workspace.join(".tea/artifacts"));
            ctx.verify_commands = self.verify_commands.clone();
            let mut cfg = self.run_cfg.clone();
            cfg.model = model.clone();
            let approver = Arc::new(TaskApprover { inner: self.clone(), task_id: task_id.clone(), handle: handle.clone() });
            let events_tx = self.events.clone();
            let tid = task_id.clone();
            let delta_hook: DeltaHook = Arc::new(move |_step, kind, delta| {
                let _ = events_tx.send(OrchestratorEvent::TaskDelta { task_id: tid.clone(), kind: kind.to_string(), delta: delta.to_string() });
            });
            let mut runner = Runner::new(self.provider.clone(), self.registry.clone(), log.clone(), ctx)
                .with_policy(task_policy.clone())
                .with_layout(self.layout.clone())
                .with_approver(approver)
                .with_delta_hook(delta_hook);
            if let Some(g) = &self.grant_sink {
                runner = runner.with_grant_sink(g.clone());
            }
            if let Some(h) = &self.hooks {
                runner = runner.with_hooks(h.clone());
            }
            if let Some(vm) = &self.verifier_model {
                let mut verifier = ProviderVerifier::new(self.provider.clone(), vm.clone());
                if let Some(target) = tea_core::trace::TraceTarget::from_event_log(&log.lock().unwrap()) {
                    verifier = verifier.with_trace(target);
                }
                runner = runner.with_verifier(Arc::new(verifier));
            }
            let history = if first_turn && !resume {
                Vec::new()
            } else {
                let l = log.lock().unwrap();
                tea_session::resume_state(l.events()).messages
            };
            first_turn = false;
            let outcome = if history.is_empty() {
                runner.run_turn(&input, &cfg, handle.cancel.clone()).await
            } else {
                runner.resume_turn(history, &input, &cfg, handle.cancel.clone()).await
            };
            let events_snapshot: Vec<Event> = { log.lock().unwrap().events().to_vec() };
            let totals = totals_from(&events_snapshot);
            if matches!(outcome, RunOutcome::Cancelled) {
                self.update_task(&task_id, |t| apply_totals(t, &totals));
                self.stop_worker(&task_id, &handle, Some(input), &mut pending);
                return;
            }
            let report = build_report(&events_snapshot, &outcome);
            let finished = matches!(outcome, RunOutcome::Finished { .. });
            let error_msg = match &outcome {
                RunOutcome::Error { message } => Some(message.clone()),
                RunOutcome::MaxSteps { .. } => Some("max steps reached before finishing".to_string()),
                _ => None,
            };
            let summary = report.summary.clone();
            self.update_task(&task_id, |t| {
                apply_totals(t, &totals);
                if !summary.is_empty() {
                    t.summary = Some(summary.clone());
                }
                t.report = Some(report.clone());
            });
            if !finished {
                self.finish_failed_turn(&task_id, error_msg);
                break;
            }
            // Turn finished cleanly: run queued steers as follow-up turns on
            // the same session, otherwise mark done (pause/cancel races are
            // settled under the control lock).
            current = self.finish_turn(&task_id, &handle, &mut pending);
        }
        self.release_worker(&task_id, &handle);
        drop(permit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;
    use serde_json::Value;
    use std::sync::atomic::AtomicU32;
    use std::time::Duration;
    use tea_llm::mock::MockProvider;
    use tea_llm::provider::{EventStream, LlmError, ModelRequest, StreamEvent};
    use tea_policy::PolicyMode;

    /// Isolated Tea home for this test binary: session logs are written under
    /// `projects/<key>/sessions/...` here instead of the real `~/.tea`.
    fn test_config_root() -> PathBuf {
        static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        DIR.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("tea_orch_cfg_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("TEA_CONFIG_DIR", &dir);
            dir
        })
        .clone()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let _ = test_config_root();
        let dir = std::env::temp_dir().join(format!(
            "tea_orch_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn verify_cmd() -> Vec<String> {
        vec![if cfg!(windows) { "cmd /C exit 0".to_string() } else { "true".to_string() }]
    }

    fn build(dir: &Path, provider: Arc<dyn Provider>, policy_mode: PolicyMode, max_concurrent: usize, approver: Arc<dyn TaskApprovalHandler>) -> Orchestrator {
        build_with_verify(dir, provider, policy_mode, max_concurrent, approver, verify_cmd())
    }

    fn build_with_verify(
        dir: &Path,
        provider: Arc<dyn Provider>,
        policy_mode: PolicyMode,
        max_concurrent: usize,
        approver: Arc<dyn TaskApprovalHandler>,
        verify_commands: Vec<String>,
    ) -> Orchestrator {
        let registry = Arc::new(tea_tools::default_registry(dir.join(".tea/artifacts")));
        let policy = Arc::new(PolicyEngine::new(dir, policy_mode, vec![]));
        let mut run_cfg = RunConfig::new("mock");
        run_cfg.verify_gate = true;
        run_cfg.plan_first = false;
        Orchestrator::new(OrchestratorConfig {
            workspace: dir.to_path_buf(),
            provider,
            registry,
            policy,
            policy_mode,
            policy_rules: vec![],
            grant_sink: None,
            hooks: None,
            verifier_model: None,
            verify_commands,
            run_cfg,
            max_concurrent,
            approver,
        })
    }

    async fn wait_for<F: Fn(&Task) -> bool>(orch: &Orchestrator, task_id: &str, label: &str, pred: F) -> Task {
        let start = std::time::Instant::now();
        loop {
            let t = orch.get_task(task_id).unwrap();
            if pred(&t) {
                return t;
            }
            if start.elapsed() > Duration::from_secs(10) {
                panic!("timeout waiting for {label}; last task: {t:?}");
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    #[test]
    fn item_crud_and_store_persistence_roundtrip() {
        let dir = temp_dir("items");
        let orch = build(&dir, Arc::new(MockProvider::new(vec![])), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let a = orch.create_item("Quarterly report", "ship the Q4 brief", "Use official sources", vec!["/proj/a".into()]).unwrap();
        assert!(a.id.starts_with("item_"));
        let b = orch.create_item("API refactor", "", "", vec![]).unwrap();
        assert_eq!(orch.list_items().unwrap().len(), 2);
        // A second Orchestrator over the same workspace reads the persisted file.
        let orch2 = build(&dir, Arc::new(MockProvider::new(vec![])), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let got = orch2.get_item(&a.id).unwrap();
        assert_eq!(got.title, "Quarterly report");
        assert_eq!(got.projects, vec!["/proj/a".to_string()]);
        let upd = orch2.update_item(&b.id, Some("API refactor v2".into()), Some("rename endpoints".into()), None, Some(vec!["/proj/b".into()])).unwrap();
        assert_eq!(upd.title, "API refactor v2");
        assert_eq!(upd.goal, "rename endpoints");
        assert_eq!(upd.projects, vec!["/proj/b".to_string()]);
        assert!(orch.update_item(&b.id, Some("  ".into()), None, None, None).is_err());
        assert!(orch.create_item(" ", "", "", vec![]).is_err());
        orch.delete_item(&a.id).unwrap();
        assert!(orch.get_item(&a.id).is_err());
        assert_eq!(orch.list_items().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_reports_corrupt_file_instead_of_wiping() {
        let dir = temp_dir("corrupt");
        std::fs::create_dir_all(dir.join(".tea")).unwrap();
        std::fs::write(dir.join(".tea/orchestrator.json"), "{not json").unwrap();
        let err = Store::open(&dir).err().unwrap();
        assert!(err.contains("corrupt orchestrator store"), "{err}");
        let orch = build(&dir, Arc::new(MockProvider::new(vec![])), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        assert!(orch.list_items().is_err());
        assert_eq!(std::fs::read_to_string(dir.join(".tea/orchestrator.json")).unwrap(), "{not json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dispatch_runs_scripted_read_edit_verify_and_builds_report() {
        let dir = temp_dir("dispatch");
        std::fs::write(dir.join("note.txt"), "hello world\n").unwrap();
        let script = vec![
            MockProvider::tool_call("c1", "read", json!({"path": "note.txt"})),
            MockProvider::tool_call("c2", "edit", json!({"path": "note.txt", "old_string": "hello", "new_string": "hi"})),
            MockProvider::tool_call("c3", "verify", json!({})),
            MockProvider::text("updated note.txt and verified"),
        ];
        let orch = build(&dir, Arc::new(MockProvider::new(script)), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let mut sub = orch.subscribe();
        let task = orch.dispatch(None, None, "Change hello to hi in note.txt and verify.", Some("Edit note")).unwrap();
        assert_eq!(task.status, TaskStatus::Queued);
        assert_eq!(task.title, "Edit note");
        // Auto-filed under Inbox.
        let item = orch.get_item(&task.item_id).unwrap();
        assert_eq!(item.title, "Inbox");
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        assert!(done.session_id.starts_with("ses_"));
        assert!(done.started_at.is_some() && done.finished_at.is_some());
        assert_eq!(done.steps, 4);
        assert_eq!(done.tool_calls, 3);
        assert_eq!(done.summary.as_deref(), Some("updated note.txt and verified"));
        let report = done.report.expect("report");
        assert_eq!(report.summary, "updated note.txt and verified");
        assert!(report.files.iter().any(|f| f.ends_with("note.txt")), "{:?}", report.files);
        assert!(report.verification.iter().any(|v| v.starts_with("PASS verify:")), "{:?}", report.verification);
        assert!(report.risks.is_empty(), "{:?}", report.risks);
        // Session events were written to the task's own session log under the
        // Tea home (`~/.tea/projects/<key>/sessions/<id>/events.jsonl`).
        let sid = done.session_id.clone();
        let events_path = tea_workspace::sessions::session_events_path(&dir, &sid);
        let log = EventLog::replay(&events_path).unwrap();
        assert!(log.events().iter().any(|e| e.kind == "session/created"));
        assert!(log.events().iter().any(|e| e.kind == "file/changed"));
        assert_eq!(std::fs::read_to_string(dir.join("note.txt")).unwrap(), "hi world\n");
        // Collect events seen on the broadcast channel: TaskUpdate transitions + TaskDelta text.
        let mut saw_running = false;
        let mut saw_done = false;
        let mut deltas = String::new();
        while let Ok(ev) = sub.try_recv() {
            match ev {
                OrchestratorEvent::TaskUpdate { task } => {
                    if task.id == done.id && task.status == TaskStatus::Running {
                        saw_running = true;
                    }
                    if task.id == done.id && task.status == TaskStatus::Done {
                        saw_done = true;
                    }
                }
                OrchestratorEvent::TaskDelta { task_id, kind, delta } => {
                    if task_id == done.id && kind == "text" {
                        deltas.push_str(&delta);
                    }
                }
            }
        }
        assert!(saw_running && saw_done, "running={saw_running} done={saw_done}");
        assert!(deltas.contains("updated note.txt and verified"), "{deltas:?}");
        assert_eq!(orch.list_tasks(Some(&item.id)).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unverified_change_is_reported_as_risk() {
        let dir = temp_dir("unverified");
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        // Round 10: the harness itself runs `verify` after edits (up to twice)
        // and feeds failures back; here the configured verify command fails,
        // the model keeps claiming done, the generic gate intercepts once more,
        // the model still refuses to verify, and the task finishes with FAIL
        // evidence + explicit unverified/failed risks in the report.
        let script = vec![
            MockProvider::tool_call("c1", "read", json!({"path": "a.txt"})),
            MockProvider::tool_call("c2", "write", json!({"path": "a.txt", "content": "two\n"})),
            MockProvider::text("done without verify"),
            MockProvider::text("still done"),
            MockProvider::text("final without verify"),
            MockProvider::text("refusing to verify"),
        ];
        let failing_verify = vec![if cfg!(windows) { "cmd /C exit 3".to_string() } else { "exit 3".to_string() }];
        let orch = build_with_verify(&dir, Arc::new(MockProvider::new(script)), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover), failing_verify);
        let task = orch.dispatch(None, Some("Notes"), "Rewrite a.txt", None).unwrap();
        assert_eq!(orch.get_item(&task.item_id).unwrap().title, "Notes");
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        let report = done.report.unwrap();
        assert!(report.files.iter().any(|f| f.ends_with("a.txt")));
        assert_eq!(report.verification.len(), 2, "two auto-verify failures expected: {:?}", report.verification);
        assert!(report.verification.iter().all(|v| v.starts_with("FAIL verify:")), "{:?}", report.verification);
        assert!(report.risks.iter().any(|r| r.contains("unverified")), "{:?}", report.risks);
        assert!(report.risks.iter().any(|r| r.contains("last verification failed")), "{:?}", report.risks);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failing_task_marks_failed_with_error_and_risks() {
        let dir = temp_dir("failed");
        std::fs::write(dir.join("note.txt"), "x\n").unwrap();
        let script = vec![MockProvider::tool_call("c1", "read", json!({"path": "note.txt"}))];
        let registry = Arc::new(tea_tools::default_registry(dir.join(".tea/artifacts")));
        let policy = Arc::new(PolicyEngine::new(&dir, PolicyMode::FullAccess, vec![]));
        let mut run_cfg = RunConfig::new("mock");
        run_cfg.verify_gate = false;
        run_cfg.plan_first = false;
        run_cfg.budget.max_steps = 1;
        let orch = Orchestrator::new(OrchestratorConfig {
            workspace: dir.clone(),
            provider: Arc::new(MockProvider::new(script)),
            registry,
            policy,
            policy_mode: PolicyMode::FullAccess,
            policy_rules: vec![],
            grant_sink: None,
            hooks: None,
            verifier_model: None,
            verify_commands: vec![],
            run_cfg,
            max_concurrent: 1,
            approver: Arc::new(DenyAllApprover),
        });
        let task = orch.dispatch(None, Some("Run 1"), "read the file", None).unwrap();
        let failed = wait_for(&orch, &task.id, "failed", |t| t.status == TaskStatus::Failed).await;
        assert!(failed.error.as_deref().unwrap_or("").contains("max steps"), "{:?}", failed.error);
        let report = failed.report.unwrap();
        assert!(report.risks.iter().any(|r| r.contains("did not finish cleanly")), "{:?}", report.risks);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Provider that blocks the first call until `release` is notified, then
    /// behaves like a normal text-only MockProvider. Used to hold the single
    /// concurrency slot deterministically.
    struct GatedProvider {
        release: Arc<tokio::sync::Notify>,
        started: Arc<tokio::sync::Notify>,
        calls: AtomicBool,
    }

    #[async_trait]
    impl Provider for GatedProvider {
        async fn stream(&self, _req: ModelRequest, _cancel: CancellationToken) -> Result<EventStream, LlmError> {
            let first = !self.calls.swap(true, Ordering::SeqCst);
            if first {
                self.started.notify_one();
                self.release.notified().await;
            }
            let events: Vec<Result<StreamEvent, LlmError>> = vec![Ok(StreamEvent::TextDelta { text: "ok".into() })];
            Ok(Box::pin(stream::iter(events)))
        }
    }

    /// Provider whose first call blocks until `release`, returning `first` and
    /// then `second` on subsequent calls; records how many calls it received.
    struct GatedTextProvider {
        release: Arc<tokio::sync::Notify>,
        started: Arc<tokio::sync::Notify>,
        calls: Arc<AtomicU32>,
    }

    #[async_trait]
    impl Provider for GatedTextProvider {
        async fn stream(&self, _req: ModelRequest, _cancel: CancellationToken) -> Result<EventStream, LlmError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                self.started.notify_one();
                self.release.notified().await;
            }
            let text = if n == 0 { "first answer" } else { "second answer" };
            let events: Vec<Result<StreamEvent, LlmError>> = vec![Ok(StreamEvent::TextDelta { text: text.into() })];
            Ok(Box::pin(stream::iter(events)))
        }
    }

    #[tokio::test]
    async fn queued_task_can_be_cancelled_before_it_acquires_a_slot() {
        let dir = temp_dir("queued_cancel");
        let release = Arc::new(tokio::sync::Notify::new());
        let started = Arc::new(tokio::sync::Notify::new());
        let provider: Arc<dyn Provider> = Arc::new(GatedProvider { release: release.clone(), started: started.clone(), calls: AtomicBool::new(false) });
        let orch = build(&dir, provider, PolicyMode::FullAccess, 1, Arc::new(DenyAllApprover));
        let t1 = orch.dispatch(None, Some("Queue"), "first task", None).unwrap();
        started.notified().await;
        // t1 holds the only slot; t2 is already claimed (queued -> running) by
        // its worker but has not started a turn because the slot is busy.
        let t2 = orch.dispatch(None, Some("Queue"), "second task", None).unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(orch.get_task(&t2.id).unwrap().status, TaskStatus::Running, "claimed before spawning; waiting for a slot");
        // Steering a claimed-but-not-started task is refused: the handle is not active yet.
        let err = orch.steer(&t2.id, "too early").unwrap_err();
        assert!(err.contains("not started"), "{err}");
        let cancelled = orch.cancel(&t2.id).unwrap();
        assert_eq!(cancelled.status, TaskStatus::Cancelled);
        // Let t1 finish; t2 must stay cancelled and never run.
        release.notify_one();
        let done = wait_for(&orch, &t1.id, "t1 done", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.steps, 1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let t2_now = orch.get_task(&t2.id).unwrap();
        assert_eq!(t2_now.status, TaskStatus::Cancelled);
        assert_eq!(t2_now.steps, 0);
        // A cancelled task rejects steering and every other transition.
        let err = orch.steer(&t2.id, "try again").unwrap_err();
        assert!(err.contains("already finished") && err.contains("cancelled"), "{err}");
        assert!(orch.cancel(&t2.id).is_err());
        assert!(orch.pause(&t2.id).is_err());
        assert!(orch.resume(&t2.id).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn steered_text_runs_as_follow_up_turn_on_same_session() {
        let dir = temp_dir("steer_followup");
        let release = Arc::new(tokio::sync::Notify::new());
        let started = Arc::new(tokio::sync::Notify::new());
        let calls = Arc::new(AtomicU32::new(0));
        let provider: Arc<dyn Provider> = Arc::new(GatedTextProvider { release: release.clone(), started: started.clone(), calls: calls.clone() });
        let orch = build(&dir, provider, PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.dispatch(None, Some("Steer"), "start work", None).unwrap();
        tokio::time::timeout(Duration::from_secs(5), started.notified()).await.expect("provider did not start");
        let running = wait_for(&orch, &task.id, "running", |t| t.status == TaskStatus::Running).await;
        // Steer while actively running: appended to the live handle's follow-up queue.
        let steered = orch.steer(&task.id, "now refine it").unwrap();
        assert_eq!(steered.status, TaskStatus::Running);
        release.notify_one();
        let done = wait_for(&orch, &task.id, "done after follow-up", |t| t.status == TaskStatus::Done && t.steps == 2).await;
        assert_eq!(done.summary.as_deref(), Some("second answer"));
        assert_eq!(done.session_id, running.session_id);
        assert_eq!(calls.load(Ordering::SeqCst), 2, "first turn + steered follow-up");
        let events = EventLog::replay(tea_workspace::sessions::session_events_path(&dir, &done.session_id)).unwrap();
        // Two turns were started in one session log.
        assert_eq!(events.events().iter().filter(|e| e.kind == "turn/started").count(), 2);
        // A finished task rejects further steering and does not enqueue it.
        let err = orch.steer(&task.id, "too late").unwrap_err();
        assert!(err.contains("already finished"), "{err}");
        let after = orch.get_task(&task.id).unwrap();
        assert_eq!(after.status, TaskStatus::Done);
        assert!(after.pending_inputs.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 2, "rejected steer must not start a turn");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Approver that announces its first request and waits for a permit, then
    /// allows it; later requests (e.g. the harness auto-verify gate, which also
    /// asks in WorkspaceWrite) are allowed immediately so the test never blocks
    /// on an unrelated approval.
    struct GatedApprover {
        entered: Arc<tokio::sync::Notify>,
        proceed: Arc<tokio::sync::Notify>,
        calls: Mutex<Vec<String>>,
        gated: AtomicBool,
    }

    #[async_trait]
    impl TaskApprovalHandler for GatedApprover {
        async fn approve_task(&self, task_id: &str, _req: ApprovalRequest) -> ApprovalDecision {
            self.calls.lock().unwrap().push(task_id.to_string());
            if self.gated.swap(true, Ordering::SeqCst) {
                return ApprovalDecision::AllowOnce;
            }
            self.entered.notify_one();
            self.proceed.notified().await;
            ApprovalDecision::AllowOnce
        }
    }

    #[tokio::test]
    async fn approval_moves_task_to_waiting_approval_then_back_to_running() {
        let dir = temp_dir("approval");
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("tests/demo.rs"), "fn a() {}\n").unwrap();
        let script = vec![
            MockProvider::tool_call("c1", "read", json!({"path": "tests/demo.rs"})),
            MockProvider::tool_call("c2", "edit", json!({"path": "tests/demo.rs", "old_string": "fn a() {}", "new_string": "fn a() { let _ = 1; }"})),
            MockProvider::text("done"),
            MockProvider::text("after approval answer"),
        ];
        let entered = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        let approver = Arc::new(GatedApprover { entered: entered.clone(), proceed: proceed.clone(), calls: Mutex::new(vec![]), gated: AtomicBool::new(false) });
        // WorkspaceWrite escalates test-file edits to Ask → TaskApprover.
        let orch = build(&dir, Arc::new(MockProvider::new(script)), PolicyMode::WorkspaceWrite, 2, approver.clone());
        let mut sub = orch.subscribe();
        let task = orch.dispatch(None, Some("Tests"), "Tweak the test fixture", None).unwrap();
        tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.expect("approver was not called");
        let waiting = wait_for(&orch, &task.id, "waiting_approval", |t| t.status == TaskStatus::WaitingApproval).await;
        assert_eq!(waiting.status, TaskStatus::WaitingApproval);
        // Steering is accepted while waiting for approval: queued as the next
        // turn after the approved turn finishes.
        let steered = orch.steer(&task.id, "after approval").unwrap();
        assert_eq!(steered.status, TaskStatus::WaitingApproval);
        proceed.notify_one();
        let done = wait_for(&orch, &task.id, "done with follow-up", |t| t.status == TaskStatus::Done && t.steps == 4).await;
        assert_eq!(done.summary.as_deref(), Some("after approval answer"));
        // First approval gated the edit; any later request (the harness
        // auto-verify gate) was auto-allowed by GatedApprover for this task.
        let calls = approver.calls.lock().unwrap().clone();
        assert!(!calls.is_empty() && calls.iter().all(|c| c == &task.id), "{calls:?}");
        // Observed WaitingApproval then Running then Done updates on the bus.
        let mut seen: Vec<TaskStatus> = Vec::new();
        while let Ok(ev) = sub.try_recv() {
            if let OrchestratorEvent::TaskUpdate { task } = ev {
                if task.id == done.id {
                    seen.push(task.status);
                }
            }
        }
        assert!(seen.contains(&TaskStatus::WaitingApproval), "{seen:?}");
        assert!(seen.contains(&TaskStatus::Running), "{seen:?}");
        assert_eq!(seen.last(), Some(&TaskStatus::Done), "{seen:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pause_interrupts_turn_and_resume_continues_same_session() {
        // First call announces itself and waits for cancellation (models
        // "thinking"); the resumed turn answers normally.
        struct CancelAwareProvider {
            calls: Arc<AtomicU32>,
            started: Arc<tokio::sync::Notify>,
        }
        #[async_trait]
        impl Provider for CancelAwareProvider {
            async fn stream(&self, _req: ModelRequest, cancel: CancellationToken) -> Result<EventStream, LlmError> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    self.started.notify_one();
                    cancel.cancelled().await;
                    let events: Vec<Result<StreamEvent, LlmError>> = vec![Ok(StreamEvent::TextDelta { text: "partial".into() })];
                    return Ok(Box::pin(stream::iter(events)));
                }
                let events: Vec<Result<StreamEvent, LlmError>> = vec![Ok(StreamEvent::TextDelta { text: "resumed done".into() })];
                Ok(Box::pin(stream::iter(events)))
            }
        }
        let dir = temp_dir("pause_resume");
        let calls = Arc::new(AtomicU32::new(0));
        let started = Arc::new(tokio::sync::Notify::new());
        let provider: Arc<dyn Provider> = Arc::new(CancelAwareProvider { calls: calls.clone(), started: started.clone() });
        let orch = build(&dir, provider, PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.dispatch(None, Some("Pause"), "long running work", None).unwrap();
        tokio::time::timeout(Duration::from_secs(5), started.notified()).await.expect("provider did not start");
        let paused = orch.pause(&task.id).unwrap();
        assert_eq!(paused.status, TaskStatus::Paused);
        // The worker preserves the interrupted turn's input for resume.
        let paused_task =
            wait_for(&orch, &task.id, "paused inputs saved", |t| t.status == TaskStatus::Paused && t.pending_inputs == vec!["long running work".to_string()])
                .await;
        // Pausing again is an illegal transition; steering a paused task is
        // refused (resume it first) and enqueues nothing.
        let err = orch.pause(&task.id).unwrap_err();
        assert!(err.contains("paused") && err.contains("cannot be paused"), "{err}");
        let err = orch.steer(&task.id, "continue please").unwrap_err();
        assert!(err.contains("paused") && err.contains("resume"), "{err}");
        assert_eq!(orch.get_task(&task.id).unwrap().pending_inputs, paused_task.pending_inputs);
        // resume() continues the same session; no second worker is spawned.
        let resumed = orch.resume(&task.id).unwrap();
        assert!(matches!(resumed.status, TaskStatus::Queued | TaskStatus::Running), "{:?}", resumed.status);
        assert!(orch.resume(&task.id).is_err(), "a second resume must be refused");
        let done = wait_for(&orch, &task.id, "done after resume", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.summary.as_deref(), Some("resumed done"));
        assert_eq!(done.session_id, paused_task.session_id);
        assert_eq!(calls.load(Ordering::SeqCst), 2, "paused turn + resumed turn (no duplicate worker)");
        // Terminal tasks reject every control transition.
        assert!(orch.pause(&task.id).is_err(), "done task must not be pausable");
        assert!(orch.resume(&task.id).is_err());
        assert!(orch.cancel(&task.id).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Provider for pause/resume: call 0 announces itself and waits for
    /// cancellation, later calls record their input and answer with that call's
    /// text.
    struct ResumeScriptProvider {
        calls: Arc<AtomicU32>,
        inputs: Arc<Mutex<Vec<String>>>,
        started: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl Provider for ResumeScriptProvider {
        async fn stream(&self, req: ModelRequest, cancel: CancellationToken) -> Result<EventStream, LlmError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(last) = req.messages.last() {
                self.inputs.lock().unwrap().push(last.text());
            }
            if n == 0 {
                self.started.notify_one();
                cancel.cancelled().await;
            }
            let text = match n {
                0 => "partial".to_string(),
                1 => "resumed prompt".to_string(),
                2 => "resumed steer 1".to_string(),
                3 => "resumed steer 2".to_string(),
                other => format!("unexpected call {other}"),
            };
            let events: Vec<Result<StreamEvent, LlmError>> = vec![Ok(StreamEvent::TextDelta { text })];
            Ok(Box::pin(stream::iter(events)))
        }
    }

    #[tokio::test]
    async fn resume_after_pause_preserves_queued_steers_and_runs_once() {
        let dir = temp_dir("pause_steers");
        let calls = Arc::new(AtomicU32::new(0));
        let inputs = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(tokio::sync::Notify::new());
        let provider: Arc<dyn Provider> = Arc::new(ResumeScriptProvider { calls: calls.clone(), inputs: inputs.clone(), started: started.clone() });
        let orch = build(&dir, provider, PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.dispatch(None, Some("PauseSteer"), "work A", None).unwrap();
        tokio::time::timeout(Duration::from_secs(5), started.notified()).await.expect("provider did not start");
        // Two steers accepted while running, still queued when pause hits.
        orch.steer(&task.id, "steer S1").unwrap();
        orch.steer(&task.id, "steer S2").unwrap();
        let paused = orch.pause(&task.id).unwrap();
        assert_eq!(paused.status, TaskStatus::Paused);
        let preserved = vec!["work A".to_string(), "steer S1".to_string(), "steer S2".to_string()];
        wait_for(&orch, &task.id, "paused with preserved inputs", |t| t.status == TaskStatus::Paused && t.pending_inputs == preserved).await;
        // Steering a paused task is an error and enqueues nothing.
        let err = orch.steer(&task.id, "rejected while paused").unwrap_err();
        assert!(err.contains("paused"), "{err}");
        assert_eq!(orch.get_task(&task.id).unwrap().pending_inputs, preserved);
        // Resume immediately, possibly before the old worker finishes
        // unwinding: exactly one replacement worker claims the task and runs
        // the interrupted input followed by both queued steers.
        let resumed = orch.resume(&task.id).unwrap();
        assert!(matches!(resumed.status, TaskStatus::Queued | TaskStatus::Running), "{:?}", resumed.status);
        assert!(orch.resume(&task.id).is_err(), "a second resume must be refused");
        let done = wait_for(&orch, &task.id, "done after resumed steers", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.summary.as_deref(), Some("resumed steer 2"));
        assert!(done.pending_inputs.is_empty(), "pending inputs are drained on resume");
        assert_eq!(calls.load(Ordering::SeqCst), 4, "1 cancelled turn + 3 resumed turns, no duplicate worker");
        let seen = inputs.lock().unwrap().clone();
        assert_eq!(seen, vec!["work A", "work A", "steer S1", "steer S2"], "interrupted input first, then queued steers in order");
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 4, "no duplicate worker may start after resume");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn resume_before_the_paused_worker_unwinds_waits_and_spawns_one_worker() {
        // On a single-threaded runtime the paused worker cannot run between the
        // two synchronous calls, so `resume` deterministically sees the old
        // handle still present and must wait for it before claiming.
        let dir = temp_dir("pause_resume_race");
        let calls = Arc::new(AtomicU32::new(0));
        let inputs = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(tokio::sync::Notify::new());
        let provider: Arc<dyn Provider> = Arc::new(ResumeScriptProvider { calls: calls.clone(), inputs: inputs.clone(), started: started.clone() });
        let orch = build(&dir, provider, PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.dispatch(None, Some("PauseRace"), "work A", None).unwrap();
        tokio::time::timeout(Duration::from_secs(5), started.notified()).await.expect("provider did not start");
        orch.steer(&task.id, "steer S1").unwrap();
        // Pause and resume back-to-back: the old worker has not unwound yet.
        let paused = orch.pause(&task.id).unwrap();
        assert_eq!(paused.status, TaskStatus::Paused);
        let resumed = orch.resume(&task.id).unwrap();
        assert_eq!(resumed.status, TaskStatus::Queued, "old worker still holds the handle: the claim waits for it");
        assert!(orch.resume(&task.id).is_err(), "a second resume while queued must be refused");
        let done = wait_for(&orch, &task.id, "done after waited resume", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.summary.as_deref(), Some("resumed steer 1"));
        assert_eq!(calls.load(Ordering::SeqCst), 3, "cancelled turn + interrupted input + preserved steer, one worker");
        assert_eq!(inputs.lock().unwrap().clone(), vec!["work A", "work A", "steer S1"]);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 3, "no duplicate worker may start");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pause_from_waiting_approval_is_supported_and_resume_continues() {
        let dir = temp_dir("pause_approval");
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("tests/demo.rs"), "fn a() {}\n").unwrap();
        let script = vec![
            MockProvider::tool_call("c1", "read", json!({"path": "tests/demo.rs"})),
            MockProvider::tool_call("c2", "edit", json!({"path": "tests/demo.rs", "old_string": "fn a() {}", "new_string": "fn a() { let _ = 1; }"})),
            MockProvider::text("done after approval"),
        ];
        let entered = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        let approver = Arc::new(GatedApprover { entered: entered.clone(), proceed: proceed.clone(), calls: Mutex::new(vec![]), gated: AtomicBool::new(false) });
        let orch = build(&dir, Arc::new(MockProvider::new(script)), PolicyMode::WorkspaceWrite, 2, approver.clone());
        let task = orch.dispatch(None, Some("Tests"), "Tweak the test fixture", None).unwrap();
        tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.expect("approver was not called");
        let _ = wait_for(&orch, &task.id, "waiting_approval", |t| t.status == TaskStatus::WaitingApproval).await;
        let paused = orch.pause(&task.id).unwrap();
        assert_eq!(paused.status, TaskStatus::Paused);
        // Pause interrupts the approval wait and preserves the turn's input.
        wait_for(&orch, &task.id, "paused with input", |t| t.status == TaskStatus::Paused && t.pending_inputs == vec!["Tweak the test fixture".to_string()])
            .await;
        let resumed = orch.resume(&task.id).unwrap();
        assert!(matches!(resumed.status, TaskStatus::Queued | TaskStatus::Running), "{:?}", resumed.status);
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.summary.as_deref(), Some("done after approval"));
        assert_eq!(approver.calls.lock().unwrap().len(), 1, "resume continues from projected history without re-asking");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn steer_rejects_queued_done_failed_and_cancelled_tasks() {
        // Queued (deferred, not started).
        let dir = temp_dir("steer_queued");
        let orch = build(&dir, Arc::new(MockProvider::new(vec![MockProvider::text("unused")])), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let deferred = orch.enqueue_deferred(None, Some("Inbox"), "deferred work", None).unwrap();
        let err = orch.steer(&deferred.id, "too early").unwrap_err();
        assert!(err.contains("not started"), "{err}");
        assert!(orch.get_task(&deferred.id).unwrap().pending_inputs.is_empty());
        // Cancelled (terminal).
        let cancelled = orch.cancel(&deferred.id).unwrap();
        assert_eq!(cancelled.status, TaskStatus::Cancelled);
        let err = orch.steer(&deferred.id, "again").unwrap_err();
        assert!(err.contains("already finished") && err.contains("cancelled"), "{err}");
        assert!(orch.get_task(&deferred.id).unwrap().pending_inputs.is_empty());
        let _ = std::fs::remove_dir_all(&dir);

        // Done (terminal).
        let dir = temp_dir("steer_done");
        let orch = build(&dir, Arc::new(MockProvider::new(vec![MockProvider::text("only answer")])), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.dispatch(None, Some("Done"), "do it", None).unwrap();
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        let err = orch.steer(&task.id, "late text").unwrap_err();
        assert!(err.contains("already finished") && err.contains("done"), "{err}");
        tokio::time::sleep(Duration::from_millis(30)).await;
        let after = orch.get_task(&task.id).unwrap();
        assert_eq!(after.status, TaskStatus::Done);
        assert!(after.pending_inputs.is_empty());
        assert_eq!(after.steps, done.steps, "rejected steer must not start a turn");
        let _ = std::fs::remove_dir_all(&dir);

        // Failed (terminal).
        let dir = temp_dir("steer_failed");
        std::fs::write(dir.join("note.txt"), "x\n").unwrap();
        let script = vec![MockProvider::tool_call("c1", "read", json!({"path": "note.txt"}))];
        let registry = Arc::new(tea_tools::default_registry(dir.join(".tea/artifacts")));
        let policy = Arc::new(PolicyEngine::new(&dir, PolicyMode::FullAccess, vec![]));
        let mut run_cfg = RunConfig::new("mock");
        run_cfg.verify_gate = false;
        run_cfg.plan_first = false;
        run_cfg.budget.max_steps = 1;
        let orch = Orchestrator::new(OrchestratorConfig {
            workspace: dir.clone(),
            provider: Arc::new(MockProvider::new(script)),
            registry,
            policy,
            policy_mode: PolicyMode::FullAccess,
            policy_rules: vec![],
            grant_sink: None,
            hooks: None,
            verifier_model: None,
            verify_commands: vec![],
            run_cfg,
            max_concurrent: 1,
            approver: Arc::new(DenyAllApprover),
        });
        let task = orch.dispatch(None, Some("Fail"), "read the file", None).unwrap();
        let failed = wait_for(&orch, &task.id, "failed", |t| t.status == TaskStatus::Failed).await;
        let err = orch.steer(&task.id, "retry").unwrap_err();
        assert!(err.contains("already finished") && err.contains("failed"), "{err}");
        let after = orch.get_task(&task.id).unwrap();
        assert!(after.pending_inputs.is_empty());
        assert_eq!(after.steps, failed.steps, "rejected steer must not start a turn");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn follow_up_reopens_done_and_resumes_paused_tasks() {
        // Done task: follow_up re-opens and runs a second turn on the same session.
        let dir = temp_dir("follow_up_done");
        let script = vec![MockProvider::text("first answer"), MockProvider::text("second answer")];
        let orch = build(&dir, Arc::new(MockProvider::new(script)), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.dispatch(None, Some("Follow"), "do it", None).unwrap();
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.steps, 1);
        let queued = orch.follow_up(&task.id, "one more thing").unwrap();
        assert!(matches!(queued.status, TaskStatus::Queued | TaskStatus::Running), "{:?}", queued.status);
        let again = wait_for(&orch, &task.id, "done after follow-up", |t| t.status == TaskStatus::Done && t.steps == 2).await;
        assert_eq!(again.summary.as_deref(), Some("second answer"));
        assert_eq!(again.session_id, done.session_id);
        assert!(again.pending_inputs.is_empty());
        let events = EventLog::replay(tea_workspace::sessions::session_events_path(&dir, &again.session_id)).unwrap();
        assert_eq!(events.events().iter().filter(|e| e.kind == "turn/started").count(), 2);
        // Cancelled stays final; queued tasks have not started yet.
        let cancelled = orch.enqueue_deferred(None, Some("Inbox"), "later", None).unwrap();
        let _ = orch.cancel(&cancelled.id).unwrap();
        let err = orch.follow_up(&cancelled.id, "again").unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        let waiting = orch.enqueue_deferred(None, Some("Inbox"), "waiting", None).unwrap();
        let err = orch.follow_up(&waiting.id, "too early").unwrap_err();
        assert!(err.contains("not started"), "{err}");
        assert!(orch.get_task(&waiting.id).unwrap().pending_inputs.is_empty());
        let _ = std::fs::remove_dir_all(&dir);

        // Paused task: follow_up resumes it with the text as the next input.
        let dir = temp_dir("follow_up_paused");
        let orch =
            build(&dir, Arc::new(MockProvider::new(vec![MockProvider::text("paused follow-up answer")])), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.enqueue_deferred(None, Some("Paused"), "original", None).unwrap();
        assert_eq!(orch.pause(&task.id).unwrap().status, TaskStatus::Paused);
        let resumed = orch.follow_up(&task.id, "extra instruction").unwrap();
        assert!(matches!(resumed.status, TaskStatus::Queued | TaskStatus::Running), "{:?}", resumed.status);
        let done = wait_for(&orch, &task.id, "done after paused follow-up", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.summary.as_deref(), Some("paused follow-up answer"));
        assert!(done.pending_inputs.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_status_transition_table_rejects_invalid_and_terminal_moves() {
        use TaskStatus::*;
        for from in [Queued, Running, WaitingApproval, Paused, Done, Failed, Cancelled] {
            assert!(!from.can_transition(from), "{from:?} -> {from:?} must be illegal");
        }
        // Cancelled is final for every move.
        for to in [Queued, Running, WaitingApproval, Paused, Done, Failed, Cancelled] {
            assert!(!Cancelled.can_transition(to), "cancelled -> {to:?} must be illegal");
        }
        // Done/Failed only move via the explicit follow-up re-open to Queued.
        for settled in [Done, Failed] {
            assert!(settled.can_transition(Queued), "re-open {settled:?} -> Queued");
            for to in [Running, WaitingApproval, Paused, Done, Failed, Cancelled] {
                assert!(!settled.can_transition(to), "{settled:?} -> {to:?} must be illegal");
            }
        }
        for from in [Queued, Running, WaitingApproval] {
            assert!(from.can_transition(Paused), "pause {from:?}");
            assert!(from.can_transition(Cancelled), "cancel {from:?}");
        }
        assert!(Paused.can_transition(Queued), "resume Paused -> Queued");
        assert!(Paused.can_transition(Cancelled), "cancel Paused");
        assert!(Paused.can_transition(Done), "pause raced with a finished turn");
        assert!(Paused.can_transition(Failed), "pause raced with a failed turn");
        assert!(!Paused.can_transition(Running), "resume must go through Queued");
        assert!(!Paused.can_transition(WaitingApproval));
        assert!(Queued.can_transition(Running), "claim Queued -> Running");
        assert!(!Running.can_transition(Queued), "running cannot be re-claimed");
        assert!(Running.can_transition(WaitingApproval));
        assert!(WaitingApproval.can_transition(Running));
    }

    #[tokio::test]
    async fn illegal_control_transitions_are_rejected() {
        // Queued deferred task: resume is only legal from paused.
        let dir = temp_dir("illegal_queued");
        let orch = build(&dir, Arc::new(MockProvider::new(vec![MockProvider::text("resumed queued")])), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.enqueue_deferred(None, Some("Inbox"), "deferred", None).unwrap();
        let err = orch.resume(&task.id).unwrap_err();
        assert!(err.contains("already queued"), "{err}");
        assert!(orch.steer(&task.id, "x").is_err());
        let paused = orch.pause(&task.id).unwrap();
        assert_eq!(paused.status, TaskStatus::Paused);
        let err = orch.pause(&task.id).unwrap_err();
        assert!(err.contains("cannot be paused"), "{err}");
        assert!(orch.resume(&task.id).is_ok());
        let err = orch.resume(&task.id).unwrap_err();
        assert!(err.contains("already") || err.contains("finished"), "{err}");
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.summary.as_deref(), Some("resumed queued"));
        let err = orch.resume(&task.id).unwrap_err();
        assert!(err.contains("finished"), "{err}");
        let err = orch.pause(&task.id).unwrap_err();
        assert!(err.contains("done") && err.contains("cannot be paused"), "{err}");
        let err = orch.cancel(&task.id).unwrap_err();
        assert!(err.contains("done") && err.contains("cannot be cancelled"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);

        // Running task: resume is refused; cancel is allowed once, then refused.
        let dir = temp_dir("illegal_running");
        let release = Arc::new(tokio::sync::Notify::new());
        let started = Arc::new(tokio::sync::Notify::new());
        let provider: Arc<dyn Provider> = Arc::new(GatedProvider { release: release.clone(), started: started.clone(), calls: AtomicBool::new(false) });
        let orch = build(&dir, provider, PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.dispatch(None, Some("Run"), "running task", None).unwrap();
        tokio::time::timeout(Duration::from_secs(5), started.notified()).await.expect("provider did not start");
        let err = orch.resume(&task.id).unwrap_err();
        assert!(err.contains("already running"), "{err}");
        let cancelled = orch.cancel(&task.id).unwrap();
        assert_eq!(cancelled.status, TaskStatus::Cancelled);
        let err = orch.cancel(&task.id).unwrap_err();
        assert!(err.contains("cancelled") && err.contains("cannot be cancelled"), "{err}");
        assert!(orch.pause(&task.id).is_err());
        assert!(orch.resume(&task.id).is_err());
        // Let the cancelled worker unwind cleanly.
        release.notify_one();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(orch.get_task(&task.id).unwrap().status, TaskStatus::Cancelled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct CountingTextProvider {
        calls: Arc<AtomicU32>,
        text: &'static str,
    }

    #[async_trait]
    impl Provider for CountingTextProvider {
        async fn stream(&self, _req: ModelRequest, _cancel: CancellationToken) -> Result<EventStream, LlmError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let events: Vec<Result<StreamEvent, LlmError>> = vec![Ok(StreamEvent::TextDelta { text: self.text.into() })];
            Ok(Box::pin(stream::iter(events)))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_claims_never_spawn_two_workers_for_one_task() {
        let dir = temp_dir("double_claim");
        let calls = Arc::new(AtomicU32::new(0));
        let provider: Arc<dyn Provider> = Arc::new(CountingTextProvider { calls: calls.clone(), text: "once" });
        let orch = build(&dir, provider, PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.enqueue_deferred(None, Some("Inbox"), "only once", None).unwrap();
        assert_eq!(task.status, TaskStatus::Queued);
        // Two concurrent callers race to start the same queued task.
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let mut threads = Vec::new();
        for _ in 0..2 {
            let o = orch.clone();
            let b = barrier.clone();
            threads.push(std::thread::spawn(move || {
                b.wait();
                o.resume_queued()
            }));
        }
        let started: usize = threads.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(started, 1, "exactly one caller may claim the queued task");
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.summary.as_deref(), Some("once"));
        assert_eq!(orch.resume_queued(), 0, "a terminal task is never re-claimed");
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the worker must run exactly once");
        // An explicit second claim for the same task is refused as well.
        let err = orch.inner.claim_and_spawn(&task.id, false).unwrap_err();
        assert!(err.contains("cannot be started") || err.contains("live worker"), "{err}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deferred_task_stays_queued_until_resume_queued_runs_it() {
        let dir = temp_dir("deferred");
        let orch = build(&dir, Arc::new(MockProvider::new(vec![MockProvider::text("picked up")])), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.enqueue_deferred(None, Some("Inbox"), "work later", None).unwrap();
        assert_eq!(task.status, TaskStatus::Queued);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(orch.get_task(&task.id).unwrap().status, TaskStatus::Queued, "no worker must run for deferred tasks");
        // Simulate a task left `running` by a previous process (crash recovery → paused).
        let stale = orch.enqueue_deferred(None, Some("Inbox"), "stale work", None).unwrap();
        let mut store = Store::open(&dir).unwrap();
        for t in store.data.tasks.iter_mut() {
            if t.id == stale.id {
                t.status = TaskStatus::Running;
            }
        }
        store.data.tasks.push(Task {
            id: "task_ghost".into(),
            item_id: task.item_id.clone(),
            title: "ghost".into(),
            prompt: "ghost".into(),
            status: TaskStatus::Running,
            session_id: "ses_ghost".into(),
            created_at: 0,
            updated_at: 0,
            started_at: Some(0),
            finished_at: None,
            model: "mock".into(),
            steps: 0,
            tool_calls: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            duration_ms: None,
            summary: None,
            error: None,
            report: None,
            isolate: false,
            worktree: None,
            pending_inputs: Vec::new(),
        });
        store.save().unwrap();
        drop(store); // release the transaction lock before another API call opens it
        let started = orch.resume_queued();
        assert_eq!(started, 1, "only the queued task starts");
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.summary.as_deref(), Some("picked up"));
        // Tasks left `running` by a previous process (no live worker) become
        // paused instead of being executed; the ghost task is the same.
        assert_eq!(orch.get_task(&stale.id).unwrap().status, TaskStatus::Paused);
        assert_eq!(orch.get_task("task_ghost").unwrap().status, TaskStatus::Paused);
        // Second resume_queued is a no-op.
        assert_eq!(orch.resume_queued(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_report_handles_missing_verify_and_failed_verify() {
        let mut log = EventLog::new("ses_t");
        log.emit("file/changed", json!({"path": "a.rs", "scope_violation": false}));
        let r = build_report(log.events(), &RunOutcome::Finished { text: "done".into() });
        assert_eq!(r.files, vec!["a.rs".to_string()]);
        assert!(r.verification.is_empty());
        assert!(r.risks.iter().any(|x| x.contains("unverified")));

        log.emit("verify/result", json!({"passed": false, "summary": "cargo test failed", "exit_code": 101}));
        let r = build_report(log.events(), &RunOutcome::Finished { text: "done".into() });
        assert_eq!(r.verification[0], "FAIL verify: cargo test failed exit_code=101");
        assert!(r.risks.iter().any(|x| x.contains("last verification failed")));
        assert!(r.risks.iter().any(|x| x.contains("unverified")));

        log.emit("verify/result", json!({"passed": true, "summary": "ok\nmore", "exit_code": 0}));
        let r = build_report(log.events(), &RunOutcome::Finished { text: "done".into() });
        assert_eq!(r.verification.last().unwrap(), "PASS verify: ok exit_code=0");
        assert!(r.risks.is_empty(), "{:?}", r.risks);
        let _: Value = serde_json::to_value(&r).unwrap();
    }
    fn git(dir: &Path, args: &[&str]) -> bool {
        match std::process::Command::new("git").arg("-C").arg(dir).args(args).output() {
            Ok(o) => o.status.success(),
            Err(_) => false,
        }
    }

    fn init_git_repo(dir: &Path) {
        assert!(git(dir, &["init", "-q"]), "git init failed (is git installed?)");
        let _ = git(dir, &["config", "user.email", "tea@test.local"]);
        let _ = git(dir, &["config", "user.name", "Tea Test"]);
        let _ = git(dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("note.txt"), "hello\n").unwrap();
        assert!(git(dir, &["add", "-A"]));
        assert!(git(dir, &["commit", "-q", "-m", "init"]));
    }

    fn isolated_orch(dir: &Path, script: Vec<Vec<StreamEvent>>) -> Orchestrator {
        let registry = Arc::new(tea_tools::default_registry(dir.join(".tea/artifacts")));
        let policy = Arc::new(PolicyEngine::new(dir, PolicyMode::FullAccess, vec![]));
        let mut run_cfg = RunConfig::new("mock");
        run_cfg.verify_gate = false;
        run_cfg.plan_first = false;
        Orchestrator::new(OrchestratorConfig {
            workspace: dir.to_path_buf(),
            provider: Arc::new(MockProvider::new(script)),
            registry,
            policy,
            policy_mode: PolicyMode::FullAccess,
            policy_rules: vec![],
            grant_sink: None,
            hooks: None,
            verifier_model: None,
            verify_commands: vec![],
            run_cfg,
            max_concurrent: 1,
            approver: Arc::new(DenyAllApprover),
        })
    }

    #[tokio::test]
    async fn worktree_isolation_keeps_main_workspace_clean_and_cleans_up() {
        if !git(Path::new("."), &["--version"]) {
            eprintln!("git not available, skipping worktree isolation test");
            return;
        }
        let dir = temp_dir("worktree");
        init_git_repo(&dir);
        let script = vec![
            MockProvider::tool_call("r1", "read", json!({"path": "note.txt"})),
            MockProvider::tool_call("e1", "edit", json!({"path": "note.txt", "old_string": "hello", "new_string": "hi"})),
            MockProvider::text("edited note.txt"),
        ];
        let orch = isolated_orch(&dir, script);
        let task = orch.dispatch(None, Some("Isolated"), "Change hello to hi in note.txt", None).unwrap();
        let wt = task.worktree.clone().expect("git repo should auto-isolate");
        assert!(task.isolate);
        assert_eq!(wt.branch, format!("tea/{}", task.id));
        assert!(wt.path.replace('\\', "/").contains(".tea/worktrees/"));
        assert!(wt.base_ref.as_deref().map(|r| r.len() == 40).unwrap_or(false));
        let wt_path = PathBuf::from(&wt.path);
        assert!(wt_path.join("note.txt").is_file());
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        // The edit landed in the worktree, not in the main workspace.
        assert_eq!(std::fs::read_to_string(wt_path.join("note.txt")).unwrap().trim(), "hi");
        assert_eq!(std::fs::read_to_string(dir.join("note.txt")).unwrap().trim(), "hello");
        let status = std::process::Command::new("git").arg("-C").arg(&dir).args(["status", "--porcelain"]).output().unwrap();
        let status_text = String::from_utf8_lossy(&status.stdout).to_string();
        assert!(!status_text.contains("note.txt"), "main workspace must stay clean: {status_text}");
        let report = done.report.unwrap();
        assert!(report.files.iter().any(|f| f == "note.txt"), "{:?}", report.files);
        // Diff of the task worktree shows the change.
        let diff = match orch.task_diff(&task.id) {
            Ok(d) => d,
            Err(e) => panic!("task_diff failed: {e}"),
        };
        assert!(diff.contains("-hello"), "{diff}");
        assert!(diff.contains("+hi"), "{diff}");
        // Apply the complete worktree patch to the clean main workspace. It is
        // left unstaged for explicit review/commit and a second apply refuses
        // because the main workspace is now dirty.
        orch.apply(&task.id).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("note.txt")).unwrap().trim(), "hi");
        assert!(orch.apply(&task.id).unwrap_err().contains("tracked staged or unstaged changes"));
        // Cleanup without force refuses a dirty worktree (clear error), then
        // forced cleanup removes the worktree and (optionally) the branch.
        let refused = orch.cleanup(&task.id, false, true).unwrap_err();
        assert!(refused.contains("uncommitted"), "{refused}");
        let cleaned = orch.cleanup(&task.id, true, true).unwrap();
        assert!(cleaned.worktree.is_none());
        assert!(!wt_path.exists());
        let branches = std::process::Command::new("git").arg("-C").arg(&dir).args(["branch", "--list", &wt.branch]).output().unwrap();
        assert!(String::from_utf8_lossy(&branches.stdout).trim().is_empty());
        // A second cleanup reports there is no worktree.
        assert!(orch.cleanup(&task.id, false, false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn non_git_workspace_never_isolates_and_explicit_isolate_errors() {
        let dir = temp_dir("nongit_iso");
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        let orch = isolated_orch(&dir, vec![MockProvider::text("done")]);
        // Explicit isolation on a non-git workspace is an error and creates nothing.
        let err = orch.dispatch_with_isolation(None, None, "do it", None, Some(true)).unwrap_err();
        assert!(err.contains("requires a git repository"), "{err}");
        assert!(orch.list_tasks(None).unwrap().is_empty());
        // Auto mode on a non-git workspace runs without a worktree.
        let script = vec![MockProvider::text("plain done")];
        let orch2 = isolated_orch(&dir, script);
        let task = orch2.dispatch(None, Some("Plain"), "do it", None).unwrap();
        assert!(!task.isolate);
        assert!(task.worktree.is_none());
        let done = wait_for(&orch2, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        assert!(done.worktree.is_none());
        assert!(orch2.cleanup(&task.id, false, false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Approver that records every request and allows once (so a regression
    /// fails the assertion instead of deadlocking the test).
    struct RecordingApprover {
        calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl TaskApprovalHandler for RecordingApprover {
        async fn approve_task(&self, task_id: &str, _req: ApprovalRequest) -> ApprovalDecision {
            self.calls.lock().unwrap().push(task_id.to_string());
            ApprovalDecision::AllowOnce
        }
    }

    fn orchestrator_with_policy(dir: &Path, script: Vec<Vec<StreamEvent>>, policy: Arc<PolicyEngine>, approver: Arc<dyn TaskApprovalHandler>) -> Orchestrator {
        let registry = Arc::new(tea_tools::default_registry(dir.join(".tea/artifacts")));
        let mut run_cfg = RunConfig::new("mock");
        run_cfg.verify_gate = false;
        run_cfg.plan_first = false;
        Orchestrator::new(OrchestratorConfig {
            workspace: dir.to_path_buf(),
            provider: Arc::new(MockProvider::new(script)),
            registry,
            policy,
            // Config snapshots are intentionally WorkspaceWrite: only the live
            // shared `policy` (active_mode/rules) may drive worktree tasks.
            policy_mode: PolicyMode::WorkspaceWrite,
            policy_rules: vec![],
            grant_sink: None,
            hooks: None,
            verifier_model: None,
            verify_commands: vec![],
            run_cfg,
            max_concurrent: 1,
            approver,
        })
    }

    #[tokio::test]
    async fn worktree_task_follows_live_policy_mode_switch() {
        if !git(Path::new("."), &["--version"]) {
            eprintln!("git not available, skipping worktree live policy test");
            return;
        }
        let dir = temp_dir("worktree_live_policy");
        init_git_repo(&dir);
        let script_for = || {
            vec![
                MockProvider::tool_call("w1", "write", json!({"path": "tests/live.rs", "content": "fn live() {}\n"})),
                MockProvider::text("wrote tests/live.rs"),
            ]
        };

        // Live switch to FullAccess AFTER construction: the isolated worktree
        // task must follow it (no TaskApprover call) and write the test file.
        let policy = Arc::new(PolicyEngine::new(&dir, PolicyMode::WorkspaceWrite, vec![]));
        let approver = Arc::new(RecordingApprover { calls: Mutex::new(vec![]) });
        let orch = orchestrator_with_policy(&dir, script_for(), policy.clone(), approver.clone());
        policy.set_mode(PolicyMode::FullAccess);
        let task = orch.dispatch(None, Some("Isolated"), "Add a test file in the worktree", None).unwrap();
        let wt = task.worktree.clone().expect("git repo should auto-isolate");
        let wt_path = PathBuf::from(&wt.path);
        let done = tokio::time::timeout(Duration::from_secs(15), wait_for(&orch, &task.id, "done", |t| t.status.is_terminal()))
            .await
            .expect("worktree task did not become terminal");
        assert_eq!(done.status, TaskStatus::Done, "task: {done:?}");
        assert!(approver.calls.lock().unwrap().is_empty(), "FullAccess worktree task must not ask for approval: {:?}", approver.calls.lock().unwrap());
        assert_eq!(std::fs::read_to_string(wt_path.join("tests/live.rs")).unwrap(), "fn live() {}\n");
        let _ = orch.cleanup(&task.id, true, true);

        // The same script with WorkspaceWrite still active must ask the
        // TaskApprover for the test-file write in the worktree.
        let policy_ww = Arc::new(PolicyEngine::new(&dir, PolicyMode::WorkspaceWrite, vec![]));
        let approver_ww = Arc::new(RecordingApprover { calls: Mutex::new(vec![]) });
        let orch_ww = orchestrator_with_policy(&dir, script_for(), policy_ww, approver_ww.clone());
        let task_ww = orch_ww.dispatch(None, Some("Isolated"), "Add a test file in the worktree", None).unwrap();
        let done_ww = tokio::time::timeout(Duration::from_secs(15), wait_for(&orch_ww, &task_ww.id, "done ww", |t| t.status.is_terminal()))
            .await
            .expect("worktree task did not become terminal");
        assert_eq!(done_ww.status, TaskStatus::Done, "task: {done_ww:?}");
        assert_eq!(approver_ww.calls.lock().unwrap().as_slice(), std::slice::from_ref(&task_ww.id));
        let wt_ww = task_ww.worktree.clone().expect("git repo should auto-isolate");
        assert!(PathBuf::from(&wt_ww.path).join("tests/live.rs").is_file());
        let _ = orch_ww.cleanup(&task_ww.id, true, true);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn inv_r_40_unreplayable_session_log_fails_task_instead_of_silent_in_memory_fallback() {
        let dir = temp_dir("inv_r_40");
        let script = vec![MockProvider::text("first answer"), MockProvider::text("second answer")];
        let orch = build(&dir, Arc::new(MockProvider::new(script)), PolicyMode::FullAccess, 2, Arc::new(DenyAllApprover));
        let task = orch.dispatch(None, Some("Replay"), "start work", None).unwrap();
        let done = wait_for(&orch, &task.id, "done", |t| t.status == TaskStatus::Done).await;
        assert_eq!(done.summary.as_deref(), Some("first answer"));

        // Make the session log unreadable for `EventLog::replay` (a directory
        // at the events path fails the file read on every OS).
        let events_path = tea_workspace::sessions::session_events_path(&dir, &done.session_id);
        std::fs::remove_file(&events_path).unwrap();
        std::fs::create_dir_all(&events_path).unwrap();

        // A terminal task is reopened through `follow_up` (T3 FSM: `steer` only accepts
        // Running/WaitingApproval); reopening must fail on the unreadable session log.
        orch.follow_up(&task.id, "continue after corruption").unwrap();
        let failed = wait_for(&orch, &task.id, "failed", |t| matches!(t.status, TaskStatus::Failed | TaskStatus::Done)).await;
        assert_eq!(failed.status, TaskStatus::Failed, "a replay failure must fail the task, not run an in-memory fallback: {failed:?}");
        let err = failed.error.clone().unwrap_or_default();
        assert!(err.contains("cannot replay session log"), "{err}");
        assert_ne!(failed.summary.as_deref(), Some("second answer"), "the model must not run on a fresh in-memory history: {failed:?}");
        assert!(events_path.is_dir(), "the unreadable session log must not be silently replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
