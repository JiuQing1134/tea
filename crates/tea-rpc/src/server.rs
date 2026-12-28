use crate::protocol::{CommandFrame, RpcCommand, RpcOut};
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tea_core::{ApprovalDecision, ApprovalHandler, ApprovalRequest, DeltaHook, RunConfig, RunOutcome, Runner};
use tea_llm::provider::Provider;
use tea_orchestrator::{Orchestrator, OrchestratorConfig, OrchestratorEvent, TaskApprovalHandler};
use tea_policy::{PolicyEngine, PolicyMode, Rule};
use tea_protocol::{Event, EventLog};
use tea_tools::tool::{ToolCtx, ToolRegistry};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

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

/// Bridges core policy `Ask` decisions to RPC `approval_request` records and
/// waits for the matching `approval_response` command (fail-closed on timeout
/// or client disconnect).
struct RpcApprovalHandler {
    out_tx: mpsc::UnboundedSender<RpcOut>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    next_id: Arc<AtomicU64>,
}

#[async_trait::async_trait]
impl ApprovalHandler for RpcApprovalHandler {
    async fn approve(&self, req: ApprovalRequest) -> ApprovalDecision {
        let n = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("apr-{n}");
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        let out = RpcOut::ApprovalRequest {
            id: id.clone(),
            call_id: req.call_id,
            tool: req.tool,
            action: req.action,
            resource: req.resource,
            reason: req.reason,
            preview: req.preview,
            rememberable: req.rememberable,
            task_id: None,
        };
        if self.out_tx.send(out).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return ApprovalDecision::Deny { feedback: Some("client disconnected".into()) };
        }
        match tokio::time::timeout(Duration::from_secs(300), rx).await {
            Ok(Ok(dec)) => dec,
            _ => {
                self.pending.lock().unwrap().remove(&id);
                ApprovalDecision::Deny { feedback: Some("approval timed out or client disconnected (fail-closed)".into()) }
            }
        }
    }
}

/// JSONL RPC server over an async reader/writer pair (stdio in the CLI).
/// Bridges orchestrated-task approvals to the same pending map / request
/// stream as main-session approvals (ids prefixed `tapr-`, `task_id` set).
struct RpcTaskApprovalHandler {
    out_tx: mpsc::UnboundedSender<RpcOut>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    next_id: Arc<AtomicU64>,
}

#[async_trait::async_trait]
impl TaskApprovalHandler for RpcTaskApprovalHandler {
    async fn approve_task(&self, task_id: &str, req: ApprovalRequest) -> ApprovalDecision {
        let n = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("tapr-{n}");
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        let out = RpcOut::ApprovalRequest {
            id: id.clone(),
            call_id: req.call_id,
            tool: req.tool,
            action: req.action,
            resource: req.resource,
            reason: req.reason,
            preview: req.preview,
            rememberable: req.rememberable,
            task_id: Some(task_id.to_string()),
        };
        if self.out_tx.send(out).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return ApprovalDecision::Deny { feedback: Some("client disconnected".into()) };
        }
        match tokio::time::timeout(Duration::from_secs(300), rx).await {
            Ok(Ok(dec)) => dec,
            _ => {
                self.pending.lock().unwrap().remove(&id);
                ApprovalDecision::Deny { feedback: Some("approval timed out or client disconnected (fail-closed)".into()) }
            }
        }
    }
}

pub struct RpcServer {
    config: RpcConfig,
    runner: Arc<Runner>,
    /// Shared permission policy handed to the runner (and orchestrator).
    /// Kept here so `set_policy_mode` can switch the live mode between turns.
    policy: Arc<PolicyEngine>,
    log: Arc<Mutex<EventLog>>,
    out_tx: mpsc::UnboundedSender<RpcOut>,
    out_rx: Mutex<Option<mpsc::UnboundedReceiver<RpcOut>>>,
    pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    orchestrator: Orchestrator,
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

impl RpcServer {
    pub fn new(config: RpcConfig, provider: Arc<dyn Provider>, registry: Arc<ToolRegistry>, log: Arc<Mutex<EventLog>>) -> Self {
        let artifacts = config.workspace.join(".tea/artifacts");
        let mut ctx = ToolCtx::new(&config.workspace, &artifacts);
        ctx.verify_commands = config.verify_commands.clone();
        let policy = Arc::new(PolicyEngine::new(&config.workspace, config.policy_mode, config.policy_rules.clone()));
        let policy_handle = policy.clone();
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
                reg.register(tea_core::SubagentTool::new(provider.clone(), child_tools, policy.clone(), model, sa.clone()).into_arc());
                Arc::new(reg)
            }
            _ => registry,
        };
        let (out_tx, out_rx) = mpsc::unbounded_channel::<RpcOut>();
        let pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>> = Arc::new(Mutex::new(HashMap::new()));
        let next_id = Arc::new(AtomicU64::new(0));
        let approver = Arc::new(RpcApprovalHandler { out_tx: out_tx.clone(), pending: pending_approvals.clone(), next_id: next_id.clone() });
        let out_tx_delta = out_tx.clone();
        let delta_hook: DeltaHook = Arc::new(move |step, kind, delta| {
            let _ = out_tx_delta.send(RpcOut::StreamDelta { item_id: format!("step-{step}"), kind: kind.to_string(), delta: delta.to_string() });
        });
        let mut runner =
            Runner::new(provider.clone(), registry.clone(), log.clone(), ctx).with_policy(policy.clone()).with_approver(approver).with_delta_hook(delta_hook);
        if let Some(vm) = &config.verifier_model {
            runner = runner.with_verifier(Arc::new(tea_core::ProviderVerifier::new(provider.clone(), vm.clone())));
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
        let task_approver = Arc::new(RpcTaskApprovalHandler { out_tx: out_tx.clone(), pending: pending_approvals.clone(), next_id: next_id.clone() });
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
        Self { config, runner, policy: policy_handle, log, out_tx, out_rx: Mutex::new(Some(out_rx)), pending_approvals, orchestrator }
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
                            let data = serde_json::json!({
                                "session_id": session_id,
                                "workspace": self.config.workspace.display().to_string(),
                                "provider": self.config.provider_name,
                                "model": self.config.run_cfg.model,
                                "reasoning_effort": self.config.run_cfg.reasoning_effort,
                                "max_steps": self.config.run_cfg.budget.max_steps,
                                "step_timeout_secs": self.config.run_cfg.step_timeout_ms / 1000,
                                "policy_mode": policy_mode_label(self.policy.active_mode()),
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
                            if let Some(err) = images.iter().find_map(|img| {
                                let path = std::path::Path::new(&img.path);
                                if !path.is_file() {
                                    Some(format!("image not found: {}", img.path))
                                } else {
                                    match std::fs::metadata(path) {
                                        Ok(m) if m.len() as usize > tea_protocol::MAX_IMAGE_BYTES => {
                                            Some(format!("image is larger than {} MiB: {}", tea_protocol::MAX_IMAGE_BYTES / (1024 * 1024), img.path))
                                        }
                                        Ok(m) if m.len() == 0 => Some(format!("image is empty: {}", img.path)),
                                        _ => None,
                                    }
                                }
                            }) {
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
                            msgs.push(tea_protocol::Message::system(self.runner.build_system_prompt()));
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
                            // Manual "Compact now" keeps only the last 4 messages
                            // verbatim (automatic compaction keeps 8), so it still
                            // folds a short history such as one left right after an
                            // auto-compaction.
                            match self.runner.compact_messages_with_keep_recent(&msgs, &task, &cfg, 4).await {
                                Some((new_messages, result)) => {
                                    let snapshot: Vec<tea_protocol::Message> = new_messages
                                        .into_iter()
                                        .filter(|m| m.role != tea_protocol::Role::System)
                                        .collect();
                                    let after = snapshot.len();
                                    let summary_chars = result.summary.chars().count();
                                    {
                                        let mut log = self.log.lock().unwrap();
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
                                        log.emit(
                                            "context/snapshot",
                                            serde_json::json!({"messages": snapshot, "reason": "manual"}),
                                        );
                                    }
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
                                true
                            } else {
                                false
                            };
                            let _ = out_tx.send(RpcOut::ok(
                                id,
                                "cancel",
                                Some(serde_json::json!({"cancelled": cancelled})),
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
                                    let sender = self
                                        .pending_approvals
                                        .lock()
                                        .unwrap()
                                        .remove(&request_id);
                                    match sender {
                                        Some(tx) => {
                                            let _ = tx.send(d);
                                            let _ = out_tx.send(RpcOut::ok(
                                                id,
                                                "approval_response",
                                                Some(serde_json::json!({
                                                    "accepted": true,
                                                    "request_id": request_id,
                                                })),
                                            ));
                                        }
                                        None => {
                                            let _ = out_tx.send(RpcOut::err(
                                                id,
                                                "approval_response",
                                                format!("no pending approval for `{request_id}`"),
                                            ));
                                        }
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
                            let n = max_steps.clamp(1, 2000);
                            let max_tool_calls = n.saturating_mul(4).max(128);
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
                        RpcCommand::TaskSteer { task_id, text } => match self.orchestrator.steer(&task_id, &text) {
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
                        RpcCommand::Shutdown => {
                            self.orchestrator.shutdown();
                            if let Some(c) = &active_cancel {
                                c.cancel();
                            }
                            for (_, tx) in self.pending_approvals.lock().unwrap().drain() {
                                let _ = tx.send(ApprovalDecision::Deny {
                                    feedback: Some("shutdown".into()),
                                });
                            }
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
        assert_eq!(s0["data"]["step_timeout_secs"], 0, "RunConfig::new defaults to no step limit: {s0}");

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
