//! A turn from its start to its end: what it keeps track of, and the order of
//! its steps. What happens in a step is in `model_reply`, `tool_step` and
//! `finish`.

use super::diagnostics::StepDiagnostics;
use super::finish::EndChecks;
use super::model_reply::{Replies, Window};
use super::tool_step::CallHistory;
use super::*;

/// Go on with the turn, or end it with an outcome.
pub(super) type Flow<T = ()> = ControlFlow<RunOutcome, T>;

pub(super) struct Turn<'a> {
    pub(super) cfg: &'a RunConfig,
    /// What the user has asked for.
    pub(super) input: &'a str,
    pub(super) cancel: CancellationToken,
    pub(super) messages: Vec<Message>,
    pub(super) taint: TaintState,
    pub(super) budget: BudgetState,
    pub(super) window: Window,
    pub(super) replies: Replies,
    pub(super) history: CallHistory,
    pub(super) changes: TurnChanges,
    pub(super) watch: WorkspaceWatch,
    pub(super) checks: EndChecks,
    pub(super) diagnostics: StepDiagnostics,
    pub(super) trace: Option<TraceTarget>,
    /// Where tools find the trace of this session.
    pub(super) trace_dir: Option<PathBuf>,
    pub(super) session_id: String,
    /// The last field, because dropping it ends the turn in the log.
    pub(super) guard: TurnGuard<'a>,
}

/// Open-turn guard for one `run_loop_inner` invocation. It owns the single
/// matching `turn/ended` for its `turn/started`: [`TurnGuard::end`] routes
/// every explicit terminal path through [`TurnTerminal`], and `Drop` closes a
/// turn whose future was dropped before reaching a terminal state (aborted or
/// panicked task) as [`TurnTerminal::Interrupted`], so the log never keeps an
/// unmatched `turn/started` from an in-process failure.
pub(super) struct TurnGuard<'a> {
    runner: &'a Runner,
    closed: bool,
}

impl<'a> TurnGuard<'a> {
    /// Emit `turn/started` and open the guard for this turn.
    fn start(runner: &'a Runner, started: serde_json::Value) -> Self {
        runner.emit("turn/started", started);
        Self { runner, closed: false }
    }

    /// Emit the one matching `turn/ended` with `outcome` taken from `terminal`
    /// (idempotent: a second call is a no-op).
    pub(super) fn end(&mut self, terminal: TurnTerminal, mut extra: serde_json::Value) {
        if self.closed {
            return;
        }
        self.closed = true;
        match extra.as_object_mut() {
            Some(obj) => {
                obj.insert("outcome".to_string(), serde_json::Value::String(terminal.as_str().to_string()));
            }
            None => {
                extra = serde_json::json!({ "outcome": terminal.as_str() });
            }
        }
        self.runner.emit("turn/ended", extra);
        // Ensure deferred events (including `turn/ended`) are durable before
        // callers publish Team/Bus completion or run turn-end side effects.
        let _ = self.runner.event_storage_error();
    }
}

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        if !self.closed {
            self.end(TurnTerminal::Interrupted, serde_json::json!({ "reason": "turn was dropped before it reached a terminal state" }));
        }
    }
}

impl Runner {
    pub(super) async fn run_loop_inner(
        &self,
        messages: Vec<Message>,
        input: &str,
        images: &[ImageRef],
        cfg: &RunConfig,
        cancel: CancellationToken,
        prompt_discovery: PromptDiscovery,
    ) -> RunOutcome {
        let mut turn = match self.start_turn(messages, input, images, cfg, cancel, &prompt_discovery).await {
            ControlFlow::Continue(turn) => turn,
            ControlFlow::Break(outcome) => return outcome,
        };
        loop {
            if let ControlFlow::Break(outcome) = self.step(&mut turn).await {
                return outcome;
            }
        }
    }

    /// Log the start of the turn and make its plan.
    async fn start_turn<'a>(
        &'a self,
        messages: Vec<Message>,
        input: &'a str,
        images: &[ImageRef],
        cfg: &'a RunConfig,
        cancel: CancellationToken,
        prompt_discovery: &PromptDiscovery,
    ) -> Flow<Turn<'a>> {
        // Crash recovery before the new turn writes events: close any turn left
        // open by an earlier process (synthetic interrupted `turn/ended`), then
        // surface a compaction that was interrupted mid-bracket.
        self.recover_orphaned_turn();
        self.recover_orphaned_compaction();
        // The history may come from another session or from a compacted snapshot.
        self.forget_shown_files();
        let trace = self.trace_target(cfg);
        let trace_dir = trace.as_ref().map(|t| t.dir.clone());
        let session_id =
            trace.as_ref().map(|t| t.session_id.clone()).unwrap_or_else(|| self.events.lock().map(|log| log.session_id.clone()).unwrap_or_default());
        let mut started = serde_json::json!({"input": input});
        let mut user_evt = serde_json::json!({"content": input});
        if !images.is_empty() {
            started["images"] = serde_json::json!(images);
            user_evt["images"] = serde_json::json!(images);
            // Snapshot the live user blocks (including uploaded image base64) so
            // replay/derive does not depend on mutable files on disk (INV-R-05b).
            if let Some(msg) = messages.iter().rev().find(|m| m.role == Role::User) {
                if let Ok(blocks) = serde_json::to_value(&msg.content) {
                    user_evt["blocks"] = blocks;
                }
            }
        }
        let mut turn = Turn {
            cfg,
            input,
            cancel,
            messages,
            taint: TaintState::Clean,
            budget: BudgetState::default(),
            window: Window::default(),
            replies: Replies::default(),
            history: CallHistory::default(),
            changes: TurnChanges::default(),
            watch: WorkspaceWatch::default(),
            checks: EndChecks::default(),
            diagnostics: StepDiagnostics::default(),
            trace,
            trace_dir,
            session_id,
            guard: TurnGuard::start(self, started),
        };
        self.emit("message/user", user_evt);
        self.check_storage(&mut turn)?;
        // Taint (Phase 5): see `initialize_turn_taint`.
        turn.taint = self.initialize_turn_taint(&turn.messages);
        // Planner pre-pass (Phase 0 / D4/D19): see `run_planner_prepass`.
        self.run_planner_prepass(&mut turn).await?;
        self.check_storage(&mut turn)?;
        turn.window = self.window(cfg, prompt_discovery);
        ControlFlow::Continue(turn)
    }

    /// One request to the model, and what follows from its reply.
    async fn step(&self, turn: &mut Turn<'_>) -> Flow {
        self.begin_step(turn)?;
        let mut request = self.prepare_request(turn).await;
        let reply = self.receive_reply(turn, &mut request).await?;
        match self.record_reply(turn, &request, reply)? {
            None => ControlFlow::Continue(()),
            Some((text, calls)) if calls.is_empty() => self.finish(turn, text).await,
            Some((_, calls)) => self.run_calls(turn, calls).await,
        }
    }

    /// Whether there may be another step, and what has come in since the last.
    fn begin_step(&self, turn: &mut Turn<'_>) -> Flow {
        self.check_storage(turn)?;
        if turn.cancel.is_cancelled() {
            // Caller asked to stop: a cancelled turn is not an error.
            return self.finish_cancelled(turn, Reply::default());
        }
        self.drain_step_diagnostics(turn);
        let cfg = turn.cfg;
        if !turn.budget.check_step(&cfg.budget) {
            self.emit("error", serde_json::json!({"scope": "budget", "code": "max_steps", "message": "max steps reached"}));
            let text = std::mem::take(&mut turn.replies.last_text);
            turn.guard.end(TurnTerminal::MaxSteps, serde_json::json!({"text": text}));
            return ControlFlow::Break(RunOutcome::MaxSteps { text });
        }
        let idle_steps = turn.changes.idle_steps;
        if cfg.no_progress_limit > 0 && idle_steps >= cfg.no_progress_limit {
            let message = format!("no file changes for {idle_steps} consecutive steps");
            self.emit(
                "loop/detected",
                serde_json::json!({
                    "reason": "no_progress",
                    "steps_without_file_change": idle_steps,
                    "action": "block",
                }),
            );
            self.emit("error", serde_json::json!({"scope": "loop", "code": "no_progress", "message": &message}));
            let text = std::mem::take(&mut turn.replies.last_text);
            turn.guard.end(
                TurnTerminal::MaxSteps,
                serde_json::json!({
                    "reason": "no_progress",
                    "blockers": [message],
                    "text": text,
                }),
            );
            return ControlFlow::Break(RunOutcome::MaxSteps { text });
        }
        // Late answers to timed `ask_user_question` calls: append as a new
        // user message after the previous step's tool results so the model
        // can act on them before the next request is built.
        if let Some(q) = &self.questioner {
            for (id, ans) in q.take_late_answers() {
                self.emit("user_question/answered", serde_json::json!({"id": id, "answer": &ans, "late": true}));
                self.inject_user_message(&mut turn.messages, format!("[late answer to question {id}] {}", tea_tools::question::format_answer(&ans)));
            }
        }
        self.emit("step/started", serde_json::json!({"step": turn.budget.steps, "model": cfg.model}));
        self.check_storage(turn)
    }

    /// Stop the turn before another external side effect when the append-only
    /// log has lost durability. The two diagnostic events stay in memory (the
    /// log's write-error flag is sticky), so live clients can explain why.
    pub(super) fn check_storage(&self, turn: &mut Turn<'_>) -> Flow {
        let Some(error) = self.event_storage_error() else { return ControlFlow::Continue(()) };
        let message = format!("refusing to continue because the event log is not durable: {error}");
        self.emit(
            "error",
            serde_json::json!({
                "scope": "storage",
                "code": "event_log_write_failed",
                "message": message,
            }),
        );
        turn.guard.end(TurnTerminal::Error, serde_json::json!({"message": message}));
        ControlFlow::Break(RunOutcome::Error { message })
    }

    /// Terminal path for a turn cancelled by the caller (Stop). Emits no
    /// `error` event — a cancelled turn is not a failure — and keeps any
    /// assistant text/reasoning streamed before the cancel as a durable partial
    /// `message/assistant` event (plus `turn/ended` carrying the partial text).
    /// The UI drops its transient stream buffer on those events, so this is
    /// what preserves the partial answer in the transcript and resumed history.
    pub(super) fn finish_cancelled<T>(&self, turn: &mut Turn<'_>, mut reply: Reply) -> Flow<T> {
        reply.drop_calls();
        let partial = !reply.blocks.is_empty();
        if partial {
            self.emit(
                "message/assistant",
                serde_json::json!({
                    "blocks": reply.blocks,
                    "usage": null,
                    "stop_reason": "cancelled",
                    "partial": true,
                }),
            );
        }
        turn.guard.end(TurnTerminal::Cancelled, serde_json::json!({"text": reply.text(), "partial": partial}));
        ControlFlow::Break(RunOutcome::Cancelled)
    }

    /// Planner pre-pass (Phase 0 / D4/D19): on-demand only. It runs on the
    /// first turn of a session (no prior assistant messages) and on
    /// follow-up turns only when the request looks complex; simple
    /// follow-ups skip the extra model call. The call honors the caller's
    /// cancellation token and is bounded by `PLANNER_TIMEOUT_SECS` (or the
    /// Runner override): a timeout/error emits `plan/fallback` and the turn
    /// continues without a plan; cancellation ends the turn as cancelled.
    async fn run_planner_prepass(&self, turn: &mut Turn<'_>) -> Flow {
        let (cfg, input) = (turn.cfg, turn.input);
        if !cfg.plan_first {
            return ControlFlow::Continue(());
        }
        let has_prior_assistant = turn.messages.iter().any(|m| m.role == Role::Assistant);
        if crate::planner::should_plan(has_prior_assistant, input) {
            let planner_model = cfg.role_models.planner.clone().unwrap_or_else(|| cfg.model.clone());
            self.emit("aux_model/started", serde_json::json!({"role": "planner", "model": planner_model}));
            self.check_storage(turn)?;
            if planner_model != cfg.model {
                self.emit("role/switched", serde_json::json!({"role": "planner", "model": planner_model, "main_model": cfg.model}));
            }
            let planner = crate::planner::Planner::new(self.provider.clone(), planner_model.clone());
            let planner = match self.trace_target(cfg) {
                Some(target) => planner.with_trace(target, input),
                None => planner,
            };
            let timeout = self.planner_timeout.unwrap_or_else(|| std::time::Duration::from_secs(crate::planner::PLANNER_TIMEOUT_SECS));
            let usage_hook = self.role_usage_callback("planner");
            match planner.plan_with_timeout_metered(input, turn.cancel.clone(), timeout, Some(usage_hook)).await {
                Ok(plan) => {
                    self.emit("plan/updated", serde_json::to_value(&plan).unwrap_or_else(|_| serde_json::json!({})));
                    self.inject_user_message(&mut turn.messages, crate::planner::render_plan_message(&plan));
                }
                Err(e) => {
                    if turn.cancel.is_cancelled() {
                        // Caller cancelled while the planner was running.
                        return self.finish_cancelled(turn, Reply::default());
                    }
                    self.emit("plan/fallback", serde_json::json!({"error": e}));
                }
            }
        } else {
            self.emit(
                "plan/skipped",
                serde_json::json!({
                    "reason": "simple_follow_up",
                    "has_prior_assistant": true,
                    "chars": input.chars().count(),
                }),
            );
        }
        ControlFlow::Continue(())
    }
}
