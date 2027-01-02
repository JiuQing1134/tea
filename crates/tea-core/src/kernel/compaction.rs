//! When and how the kernel compacts a conversation.
//!
//! The folding itself is a pure function (`tea_context::compact`). This module
//! decides how much to fold, asks for the optional written summary, and records
//! the result between `context/compaction_started` and
//! `context/compaction_finished`, so an interrupted compaction can be recognized.

use super::*;
use crate::aux_model::Question;
use tea_context::compact::{compact_with, CompactionPlan, CompactionResult, DEFAULT_KEEP_RECENT, MAX_SUMMARY_TOKENS};

const SUMMARIZER_SYSTEM_PROMPT: &str = "You condense the earlier part of an AI coding-agent session so work can continue after context compaction. \
Write a compact plain-text narrative (<= 350 words) covering: the goal, what was done and verified, key decisions, discovered constraints, important file paths/symbols/commands (keep identifiers exact), open questions, and what remains. \
When the transcript starts with a summary of everything before it, write one summary that covers both and keep the facts that still matter. \
Prefer facts proven by tool results. Never invent results; mark uncertain items as unverified. Do not output JSON or markdown tables.";

const TRANSCRIPT_MAX_CHARS: usize = 24_000;
/// How long the turn waits for a written summary before it goes on without.
const SUMMARY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
/// Compactions tried for one request the provider keeps refusing as too long.
pub(super) const MAX_OVERFLOW_COMPACTIONS: u32 = 3;
/// Least room for messages worth cutting tool results for. A window that cannot
/// even hold the tools and the system prompt is not helped by that.
const MIN_MESSAGE_ROOM: u64 = 2_000;

/// Compaction trigger threshold in tokens for a context `window`.
///
/// Triggers at `ratio * window` (default 0.9) capped by `window - headroom`
/// (default 32 768 tokens of headroom) so compaction starts earlier on large
/// windows and leaves room for the compaction work itself. For small windows
/// where `headroom + reserve + safety + 1024` does not fit, falls back to the
/// usable-input budget (`window - reserve - safety`).
pub(super) fn compaction_threshold(window: u64, reserve: u64, safety: u64, ratio: f64, headroom: u64) -> u64 {
    // The room kept free above the threshold must cover BOTH the configured
    // headroom and the actual output reservation (input + max_tokens must stay
    // <= window, or the provider rejects the request with a context-limit 400).
    let min_room = reserve.saturating_add(safety).saturating_add(1024);
    let room = headroom.max(min_room);
    if window > room {
        let by_ratio = ((window as f64) * ratio).floor() as u64;
        by_ratio.min(window - room)
    } else {
        input_budget(window, reserve, safety)
    }
}

/// Output tokens reserved for the next request: the explicit
/// `max_output_tokens` when configured, otherwise the default for the model and
/// the active reasoning-effort tier, capped at half the context window.
pub(super) fn output_reserve_tokens(cfg: &RunConfig, window: u64) -> u64 {
    let requested = cfg.max_output_tokens.unwrap_or_else(|| tea_llm::claude::default_max_tokens(&cfg.model, cfg.reasoning_effort.as_deref()));
    u64::from(requested).min(window / 2)
}

/// Model + reasoning effort for the compaction summarizer call. A configured
/// summarizer role model overrides the model and keeps the provider-default
/// effort (`None`); without one the main model is used and inherits the
/// turn's reasoning effort.
pub(super) fn summarizer_model_and_effort(cfg: &RunConfig) -> (String, Option<String>) {
    match &cfg.role_models.summarizer {
        Some(model) => (model.clone(), None),
        None => (cfg.model.clone(), cfg.reasoning_effort.clone()),
    }
}

/// What makes a compaction necessary in the middle of a turn.
pub(super) struct Pressure {
    reason: &'static str,
    /// Size to reach, in estimated tokens of the messages alone.
    fit_tokens: Option<u64>,
    summary_tokens: u64,
    /// Added to the `context/compacted` event.
    details: serde_json::Value,
}

impl Pressure {
    /// The estimated prompt passed the threshold. Going well below it keeps the
    /// next steps from triggering a compaction each.
    pub(super) fn threshold(messages: &[Message], tools_tokens: u64, threshold: u64, meter: &TokenMeter) -> Self {
        let target = (threshold as f64 * 0.75 / meter.correction()) as u64;
        let for_messages = target.saturating_sub(tools_tokens);
        let prompt: u64 = messages.iter().take_while(|m| m.role == Role::System).map(|m| estimate_messages_tokens(std::slice::from_ref(m))).sum();
        Self {
            reason: "auto",
            fit_tokens: (for_messages >= prompt + MIN_MESSAGE_ROOM).then_some(for_messages),
            summary_tokens: (threshold / 12).clamp(500, MAX_SUMMARY_TOKENS),
            details: serde_json::json!({"estimated_tokens_before": meter.estimate_prompt(messages, tools_tokens), "input_budget_tokens": threshold}),
        }
    }

    /// The provider refused the request as too long. Its real limit is not
    /// known, so every attempt halves the conversation.
    pub(super) fn overflow(messages: &[Message]) -> Self {
        let size = estimate_messages_tokens(messages);
        Self {
            reason: "overflow",
            fit_tokens: Some(size / 2),
            summary_tokens: (size / 12).clamp(500, MAX_SUMMARY_TOKENS),
            details: serde_json::json!({"reason": "context_overflow"}),
        }
    }
}

/// RAII compaction guard and `context/compaction_started` /
/// `context/compaction_finished` bracket. Acquiring it flips the Runner's
/// `compacting` flag (a second concurrent attempt gets `None`); the bracket is
/// only announced (and always closed, even when the awaiting future is dropped
/// mid-compaction) once a fold is actually going ahead.
struct CompactionGuard<'a> {
    runner: &'a Runner,
    compaction_id: String,
    started: bool,
    closed: bool,
}

impl<'a> CompactionGuard<'a> {
    fn acquire(runner: &'a Runner) -> Option<Self> {
        if runner.compacting.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return None;
        }
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        Some(Self { runner, compaction_id: format!("cmp_{nanos}"), started: false, closed: false })
    }

    /// Emit `context/compaction_started` (idempotent) once the fold is known to
    /// change the history.
    fn announce(&mut self, reason: &str) {
        if self.started {
            return;
        }
        self.started = true;
        self.runner
            .emit("context/compaction_started", serde_json::json!({"compaction_id": self.compaction_id, "turn": serde_json::Value::Null, "reason": reason}));
    }

    /// Close the bracket with an explicit outcome (idempotent).
    fn close(&mut self, ok: bool, dropped_messages: usize, error: Option<String>) {
        if self.closed || !self.started {
            return;
        }
        self.closed = true;
        self.runner.emit(
            "context/compaction_finished",
            serde_json::json!({
                "compaction_id": self.compaction_id,
                "ok": ok,
                "dropped_messages": dropped_messages,
                "error": error,
            }),
        );
    }
}

impl Drop for CompactionGuard<'_> {
    fn drop(&mut self) {
        if self.started && !self.closed {
            self.close(false, 0, Some("compaction did not complete".to_string()));
        }
        self.runner.compacting.store(false, Ordering::SeqCst);
    }
}

impl Runner {
    /// Crash recovery for compaction brackets. Inspects the tail of the event
    /// log (last ~50 events) for the last `context/compaction_started` that has
    /// no matching `context/compaction_finished` (same `compaction_id`), no
    /// later `context/snapshot`, and no later `context/compaction_recovered`
    /// for the same id; if so, emits `context/compaction_recovered`. Called at
    /// the start of every turn so a process that died mid-compaction is
    /// surfaced to the UI / event log on resume.
    pub(super) fn recover_orphaned_compaction(&self) {
        let orphan = {
            let Ok(log) = self.events.lock() else {
                return;
            };
            let events = log.events();
            let tail = &events[events.len().saturating_sub(50)..];
            let Some(start_idx) = tail.iter().rposition(|e| e.kind == "context/compaction_started") else {
                return;
            };
            let Some(id) = tail[start_idx].data.get("compaction_id").and_then(|v| v.as_str()) else {
                return;
            };
            let later = &tail[start_idx + 1..];
            let has_id_event = |kind: &str| later.iter().any(|e| e.kind == kind && e.data.get("compaction_id").and_then(|v| v.as_str()) == Some(id));
            let snapshot_after = later.iter().any(|e| e.kind == "context/snapshot");
            if has_id_event("context/compaction_finished") || snapshot_after || has_id_event("context/compaction_recovered") {
                return;
            }
            id.to_string()
        };
        self.emit("context/compaction_recovered", serde_json::json!({"compaction_id": orphan}));
    }

    /// Results of earlier `read` calls may no longer be in the conversation:
    /// reading those files again has to return their text.
    pub(super) fn forget_shown_files(&self) {
        if let Ok(mut ledger) = self.ctx.ledger.lock() {
            ledger.forget_shown();
        }
    }

    /// Make room in the history of the running turn. Returns false when there is
    /// nothing left to remove.
    pub(super) async fn compact_history(
        &self,
        messages: &mut Vec<Message>,
        input: &str,
        cfg: &RunConfig,
        pressure: Pressure,
        cancel: &CancellationToken,
    ) -> bool {
        let before = messages.len();
        let Pressure { reason, fit_tokens, summary_tokens, mut details } = pressure;
        let plan = CompactionPlan { keep_recent: DEFAULT_KEEP_RECENT, request: Some(input), summary_tokens, fit_tokens };
        let record = |result: &CompactionResult| {
            let snapshot: Vec<&Message> = result.messages.iter().filter(|m| m.role != Role::System).collect();
            details["before_messages"] = serde_json::json!(before);
            details["dropped_messages"] = serde_json::json!(result.dropped_messages);
            details["shortened_results"] = serde_json::json!(result.shortened_results);
            details["evidence_records"] = serde_json::json!(result.evidence.len());
            details["llm_summary"] = serde_json::json!(cfg.compaction_llm);
            self.emit("context/compacted", details);
            if result.dropped_messages > 0 {
                self.emit("context/checkpoint", serde_json::json!(result.checkpoint));
            }
            self.emit("context/snapshot", serde_json::json!({"messages": snapshot, "reason": reason}));
        };
        let Some(result) = self.run_compaction(messages, input, cfg, &plan, reason, Some(cancel), record).await else {
            return false;
        };
        *messages = result.messages;
        self.forget_shown_files();
        true
    }

    /// Deterministic compaction; when `cfg.compaction_llm` is set, also ask the
    /// summarizer role for a narrative summary and put it into the checkpoint
    /// message. Any failure falls back to the deterministic summary (event
    /// `context/llm_summary` records `ok: false`).
    ///
    /// `record` emits what the caller has to say about the result, inside the
    /// compaction bracket. Returns `None` when another compaction is already in
    /// flight, or when nothing could be removed (no events in both cases).
    async fn run_compaction(
        &self,
        messages: &[Message],
        task: &str,
        cfg: &RunConfig,
        plan: &CompactionPlan<'_>,
        reason: &str,
        cancel: Option<&CancellationToken>,
        record: impl FnOnce(&CompactionResult),
    ) -> Option<CompactionResult> {
        let mut guard = CompactionGuard::acquire(self)?;
        let mut result = compact_with(messages, plan);
        // The checkpoint of a few short messages is longer than they are. Only
        // somebody who asks for a compaction gets that.
        let saves = estimate_messages_tokens(&result.messages) < estimate_messages_tokens(messages);
        if !result.changed || (!saves && reason != "manual") {
            return None;
        }
        guard.announce(reason);
        if cfg.compaction_llm && result.dropped_messages > 0 {
            self.summarize(messages, task, cfg, &mut result, cancel).await;
        }
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            guard.close(false, 0, Some("cancelled".into()));
            return None;
        }
        record(&result);
        guard.close(true, result.dropped_messages, None);
        Some(result)
    }

    /// Ask for a written summary of the folded messages and add it to the result.
    async fn summarize(&self, messages: &[Message], task: &str, cfg: &RunConfig, result: &mut CompactionResult, cancel: Option<&CancellationToken>) {
        let (model, effort) = summarizer_model_and_effort(cfg);
        let transcript = result.transcript(messages, TRANSCRIPT_MAX_CHARS);
        let cancel = cancel.cloned().unwrap_or_default();
        match self.call_summarizer(&model, effort, task, &transcript, cfg, &cancel).await {
            Ok(text) if text.trim().chars().count() >= 20 => {
                result.set_narrative(&text);
                self.emit(
                    "context/llm_summary",
                    serde_json::json!({
                        "ok": true,
                        "role": "summarizer",
                        "model": model,
                        "chars": text.trim().chars().count(),
                    }),
                );
                if model != cfg.model {
                    self.emit("role/switched", serde_json::json!({"role": "summarizer", "model": model, "main_model": cfg.model}));
                }
            }
            Ok(_) => {
                self.emit(
                    "context/llm_summary",
                    serde_json::json!({"ok": false, "model": model, "error": "summarizer returned an empty/short summary; deterministic fallback used"}),
                );
            }
            Err(e) => {
                self.emit("context/llm_summary", serde_json::json!({"ok": false, "model": model, "error": e}));
            }
        }
    }

    /// Manual compaction entry point (RPC `compact`): deterministic compaction with
    /// the optional LLM narrative summary. `Some((new_messages, result))` when
    /// something was folded; `None` when the history is already short enough.
    pub async fn compact_messages(&self, messages: &[Message], task: &str, cfg: &RunConfig) -> Option<(Vec<Message>, CompactionResult)> {
        self.compact_messages_with_keep_recent_and_events(messages, task, cfg, DEFAULT_KEEP_RECENT, |_, _| {}).await
    }

    /// Manual compaction with an explicit number of recent messages kept
    /// verbatim. The RPC `compact` command passes a small value (e.g. 4) so
    /// "Compact now" still folds a short history that automatic compaction
    /// (which keeps `DEFAULT_KEEP_RECENT` messages) would leave unchanged.
    pub async fn compact_messages_with_keep_recent(
        &self,
        messages: &[Message],
        task: &str,
        cfg: &RunConfig,
        keep_recent: usize,
    ) -> Option<(Vec<Message>, CompactionResult)> {
        self.compact_messages_with_keep_recent_and_events(messages, task, cfg, keep_recent, |_, _| {}).await
    }

    /// Like [`Runner::compact_messages_with_keep_recent`], but runs `emit_events`
    /// after a successful fold and before `context/compaction_finished`, so a
    /// host can record its `context/compacted` / `context/checkpoint` /
    /// `context/snapshot` events inside the compaction bracket.
    pub async fn compact_messages_with_keep_recent_and_events(
        &self,
        messages: &[Message],
        task: &str,
        cfg: &RunConfig,
        keep_recent: usize,
        emit_events: impl FnOnce(&[Message], &CompactionResult),
    ) -> Option<(Vec<Message>, CompactionResult)> {
        self.compact_cancellable(messages, task, cfg, keep_recent, &CancellationToken::new(), emit_events).await
    }

    /// Manual compaction with cancellation. No checkpoint is recorded on cancellation.
    pub async fn compact_cancellable(
        &self,
        messages: &[Message],
        task: &str,
        cfg: &RunConfig,
        keep_recent: usize,
        cancel: &CancellationToken,
        emit_events: impl FnOnce(&[Message], &CompactionResult),
    ) -> Option<(Vec<Message>, CompactionResult)> {
        let _lease_reservation = self.reserve_session_lease().ok()?;
        let plan = CompactionPlan { keep_recent, request: Some(task), ..CompactionPlan::default() };
        let result = self.run_compaction(messages, task, cfg, &plan, "manual", Some(cancel), |result| emit_events(&result.messages, result)).await?;
        if self.event_storage_error().is_some() {
            return None;
        }
        Some((result.messages.clone(), result))
    }

    /// Ask the summarizer model for a narrative compaction summary. Model,
    /// effort and length come from the RunConfig / role selection (see
    /// [`summarizer_model_and_effort`]).
    pub(super) async fn call_summarizer(
        &self,
        model: &str,
        effort: Option<String>,
        task: &str,
        transcript: &str,
        cfg: &RunConfig,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        self.emit("aux_model/started", serde_json::json!({"role": "summarizer", "model": model}));
        if let Some(error) = self.event_storage_error() {
            return Err(format!("event log not durable before summarizer call: {error}"));
        }
        let trace_target = self.trace_target(cfg);
        let question = Question {
            who: "summarizer",
            model,
            messages: vec![
                Message::system(SUMMARIZER_SYSTEM_PROMPT),
                Message::user(format!(
                    "TASK:\n{}\n\nTRANSCRIPT TO SUMMARIZE (older part of the session that is being dropped):\n{transcript}\n\nWrite the summary now.",
                    task.chars().take(2000).collect::<String>()
                )),
            ],
            temperature: 0.2,
            effort,
            max_tokens: Some(cfg.compaction_summary_max_tokens).filter(|limit| *limit > 0).map(|limit| limit.try_into().unwrap_or(u32::MAX)),
            trace: trace_target.as_ref().map(|target| (target, CallRole::Compaction, task)),
            on_usage: Some(self.role_usage_callback("summarizer")),
        };
        question.ask_within(SUMMARY_TIMEOUT, self.provider.as_ref(), cancel).await
    }
}
