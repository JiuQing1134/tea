//! A request to the model and its reply: how large the request may be, trying
//! again after errors, and replies that are cut off or empty.

use super::compaction::{compaction_threshold, output_reserve_tokens, Pressure, MAX_OVERFLOW_COMPACTIONS};
use super::turn::{Flow, Turn};
use super::*;

const MAX_MODEL_RETRIES: u32 = 5;
const RETRY_BASE_MS: u64 = 500;
/// Maximum retries of a stream that broke mid-way (retryable error, no tool
/// call executed yet in the turn). Kept short: each retry re-streams the step.
pub(super) const MAX_STREAM_RETRIES: u32 = 2;
/// Base backoff for mid-stream retries (exponential: 250ms, 500ms).
const STREAM_RETRY_BASE_MS: u64 = 250;

/// How many tokens fit into a request, and how many it will have.
#[derive(Default)]
pub(super) struct Window {
    pub(super) context_window: Option<u64>,
    /// Same reserve/safety formula as the compaction check; surfaced in
    /// `context/usage`.
    reserve_tokens: Option<u64>,
    safety_tokens: Option<u64>,
    /// Proactive compaction trigger (see `compaction_threshold`): ratio of
    /// the window capped by the headroom, or the legacy usable-input budget
    /// for small windows.
    compaction_threshold: Option<u64>,
    meter: TokenMeter,
    system: SystemPromptBreakdown,
}

/// What the model has answered in this turn.
#[derive(Default)]
pub(super) struct Replies {
    /// The text of the last reply, which may be empty.
    pub(super) last_text: String,
    last_assistant_text: String,
    repeated_output: u32,
    length_continuations: u32,
    retried_empty: bool,
}

pub(super) struct Request {
    model: ModelRequest,
    tools_tokens: u64,
    tools_mcp_tokens: u64,
    tools_builtin_tokens: u64,
    estimated_prompt_tokens: u64,
}

/// Attempts at the same request.
#[derive(Default)]
struct Attempts {
    connections: u32,
    overflow_compactions: u32,
    streams: u32,
}

impl Runner {
    pub(super) fn window(&self, cfg: &RunConfig, prompt_discovery: &PromptDiscovery) -> Window {
        // Load the session's calibration (persisted on the Runner across turns).
        let meter = self.token_meter.lock().map(|m| *m).unwrap_or_default();
        let context_window = resolve_context_window(cfg, self.provider.as_ref());
        let system = self.system_prompt_breakdown_with(cfg, prompt_discovery);
        let (reserve_tokens, safety_tokens) = match context_window {
            Some(window) => (Some(output_reserve_tokens(cfg, window)), Some((window / 10).min(2048))),
            None => (None, None),
        };
        let compaction_threshold = match (context_window, reserve_tokens, safety_tokens) {
            (Some(window), Some(reserve), Some(safety)) => {
                Some(compaction_threshold(window, reserve, safety, cfg.compaction_threshold_ratio, cfg.compaction_headroom_tokens))
            }
            _ => None,
        };
        Window { context_window, reserve_tokens, safety_tokens, compaction_threshold, meter, system }
    }

    /// Build the next request, after folding a history that is too long for it.
    pub(super) async fn prepare_request(&self, turn: &mut Turn<'_>) -> Request {
        let cfg = turn.cfg;
        // PTC mode: the model sees only `run_code`; the other registered
        // tools remain dispatchable as program bindings inside `run_code`
        // (and through the same guarded sub-call pipeline).
        let (tools, tools_tokens, tools_mcp_tokens, tools_builtin_tokens) = if cfg.ptc {
            let specs = vec![tea_ptc::run_code_spec()];
            let tokens = estimate_tool_specs_tokens(&specs);
            (specs, tokens, 0u64, tokens)
        } else {
            let (specs, all, mcp, builtin) = self.registry.spec_bundle();
            (specs.as_ref().clone(), all, mcp, builtin)
        };
        if let Some(threshold) = turn.window.compaction_threshold {
            let meter = turn.window.meter;
            if meter.estimate_prompt(&turn.messages, tools_tokens) > threshold {
                let pressure = Pressure::threshold(&turn.messages, tools_tokens, threshold, &meter);
                self.compact_history(&mut turn.messages, turn.input, cfg, pressure, &turn.cancel).await;
            }
        }
        let estimated_prompt_tokens = turn.window.meter.estimate_prompt(&turn.messages, tools_tokens);
        let model = ModelRequest {
            model: cfg.model.clone(),
            messages: turn.messages.clone(),
            tools,
            max_output_tokens: cfg.max_output_tokens,
            temperature: cfg.temperature,
            reasoning_effort: cfg.reasoning_effort.clone(),
        };
        Request { model, tools_tokens, tools_mcp_tokens, tools_builtin_tokens, estimated_prompt_tokens }
    }

    /// Retry/upgrade ladder (§16.3): transient errors retry with backoff;
    /// context overflow compacts and retries; auth/bad-request never
    /// retry. A stream that breaks mid-way (retryable error, no tool call
    /// executed yet in this turn, not cancelled) is re-requested up to
    /// MAX_STREAM_RETRIES times; the failed attempt's partial output is
    /// discarded before retrying.
    pub(super) async fn receive_reply(&self, turn: &mut Turn<'_>, request: &mut Request) -> Flow<Reply> {
        let cancel = turn.cancel.clone();
        let mut attempts = Attempts::default();
        loop {
            let mut stream = self.open_stream(turn, request, &mut attempts).await?;
            let mut reply = Reply::default();
            let mut stream_err: Option<LlmError> = None;
            loop {
                tokio::select! {
                    biased;
                    // Stop wins over a pending item: end the turn now and
                    // keep whatever was streamed so far.
                    _ = cancel.cancelled() => break,
                    item = stream.next() => match item {
                        None => break,
                        Some(Ok(event)) => {
                            match (&self.delta_hook, &event) {
                                (Some(hook), StreamEvent::TextDelta { text }) => hook(turn.budget.steps, "text", text),
                                (Some(hook), StreamEvent::ReasoningDelta { text }) => hook(turn.budget.steps, "reasoning", text),
                                _ => {}
                            }
                            reply.add(event);
                        }
                        Some(Err(e)) => {
                            stream_err = Some(e);
                            break;
                        }
                    }
                }
            }
            // Account for each attempt before a cancellation, retry or
            // error can discard it. Successful streams are reported by
            // `record_reply`.
            if stream_err.is_some() || cancel.is_cancelled() {
                if let Some(u) = reply.usage.take() {
                    self.emit("usage/reported", serde_json::json!(u));
                }
                if cancel.is_cancelled() {
                    return self.finish_cancelled(turn, reply);
                }
            }
            let Some(e) = stream_err else { return ControlFlow::Continue(reply) };
            // A provider-reported cancel is a cancelled turn, not an error.
            if cancel.is_cancelled() || tea_llm::is_cancelled_error(&e) {
                return self.finish_cancelled(turn, reply);
            }
            // Mid-stream break (e.g. a long DeepSeek stream disconnecting):
            // retry the same request while no tool call has run yet in
            // this turn. Cancellation is never retried (handled above).
            // No tool from this in-flight stream has been dispatched:
            // calls are only released after the stream completes.
            // Re-requesting this model step therefore cannot duplicate
            // a side effect from a completed earlier step.
            if e.retryable() && attempts.streams < MAX_STREAM_RETRIES {
                attempts.streams += 1;
                let delay_ms = (STREAM_RETRY_BASE_MS * (1u64 << (attempts.streams - 1))).min(4_000);
                self.emit(
                    "model/retry",
                    serde_json::json!({
                        "attempt": attempts.streams,
                        "code": e.class_name(),
                        "message": e.to_string(),
                        "delay_ms": delay_ms,
                        "mid_stream": true,
                        "discarded_chars": reply.text().chars().count() + reply.reasoning().chars().count(),
                    }),
                );
                // Discard this attempt's partial output. Its deltas were
                // already pushed through the delta hook to live clients,
                // whose transient stream buffer is cleared by a
                // `message/assistant` event. An empty one is that stream
                // boundary (history projection and the chat item list
                // ignore empty blocks), so the retry's deltas never
                // append after the abandoned partial text.
                if !reply.blocks.is_empty() {
                    self.emit(
                        "message/assistant",
                        serde_json::json!({
                            "blocks": [],
                            "usage": null,
                            "stop_reason": "discarded",
                            "reason": "stream_retry",
                        }),
                    );
                }
                self.wait_to_retry(turn, delay_ms).await?;
                continue;
            }
            let err = e.to_string();
            self.emit("error", serde_json::json!({"scope": "model_stream", "code": "stream_error", "message": err}));
            turn.guard.end(TurnTerminal::Error, serde_json::json!({"message": err}));
            return ControlFlow::Break(RunOutcome::Error { message: err });
        }
    }

    async fn open_stream(&self, turn: &mut Turn<'_>, request: &mut Request, attempts: &mut Attempts) -> Flow<EventStream> {
        let cancel = turn.cancel.clone();
        loop {
            if cancel.is_cancelled() {
                return self.finish_cancelled(turn, Reply::default());
            }
            // Race stream establishment with cancellation so Stop takes
            // effect immediately even if the provider ignores its token.
            let established = tokio::select! {
                biased;
                _ = cancel.cancelled() => return self.finish_cancelled(turn, Reply::default()),
                r = self.provider.stream(request.model.clone(), cancel.clone()) => r,
            };
            let e = match established {
                Ok(s) => return ControlFlow::Continue(s),
                Err(e) => e,
            };
            // Cancellation is neither an error nor retryable.
            if cancel.is_cancelled() || tea_llm::is_cancelled_error(&e) {
                return self.finish_cancelled(turn, Reply::default());
            }
            if matches!(e, LlmError::ContextOverflow(_)) && attempts.overflow_compactions < MAX_OVERFLOW_COMPACTIONS {
                attempts.overflow_compactions += 1;
                let pressure = Pressure::overflow(&turn.messages);
                if self.compact_history(&mut turn.messages, turn.input, turn.cfg, pressure, &cancel).await {
                    request.model.messages = turn.messages.clone();
                    request.estimated_prompt_tokens = turn.window.meter.estimate_prompt(&turn.messages, request.tools_tokens);
                    continue;
                }
            }
            if e.retryable() && attempts.connections < MAX_MODEL_RETRIES && !cancel.is_cancelled() {
                attempts.connections += 1;
                let delay_ms = (RETRY_BASE_MS * (1u64 << (attempts.connections - 1))).min(8_000);
                self.emit(
                    "model/retry",
                    serde_json::json!({
                        "attempt": attempts.connections,
                        "code": e.class_name(),
                        "message": e.to_string(),
                        "delay_ms": delay_ms,
                    }),
                );
                self.wait_to_retry(turn, delay_ms).await?;
                continue;
            }
            let msg = e.to_string();
            self.emit("error", serde_json::json!({"scope": "model", "code": e.class_name(), "message": msg}));
            turn.guard.end(TurnTerminal::Error, serde_json::json!({"message": msg}));
            return ControlFlow::Break(RunOutcome::Error { message: msg });
        }
    }

    async fn wait_to_retry(&self, turn: &mut Turn<'_>, delay_ms: u64) -> Flow {
        let cancel = turn.cancel.clone();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => self.finish_cancelled(turn, Reply::default()),
            _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => ControlFlow::Continue(()),
        }
    }

    /// Put the reply into the log and the history. `None`: it was cut off or
    /// empty, and the model has been asked to go on.
    pub(super) fn record_reply(&self, turn: &mut Turn<'_>, request: &Request, mut reply: Reply) -> Flow<Option<(String, Vec<ToolCall>)>> {
        // A response cut off by the output-token limit may have streamed a
        // partial tool call before the stop reason arrived (Anthropic emits
        // `content_block_stop` for the tool_use block before `message_delta`
        // carries `max_tokens`). The continuation prompt states that partial
        // tool calls are discarded, and a `tool_call` without a matching
        // `tool_result` in the next request is rejected by the provider APIs,
        // so drop those calls before the assistant message is recorded.
        if matches!(reply.finish_reason, Some(FinishReason::Length | FinishReason::Error | FinishReason::ContentFilter)) {
            reply.drop_calls();
        }
        // Trace every completed model step (one record per request; tool
        // rounds produce multiple records per turn). Best-effort: trace
        // errors never fail the turn and in-memory logs record nothing.
        let trace_response = TraceResponse::from(&reply);
        crate::trace::record_if_enabled(turn.trace.as_ref(), TraceSource::Tea, turn.cfg.trace_role, None, Some(turn.input), &request.model, &trace_response);
        let (text, calls) = (reply.text(), reply.calls());
        let Reply { blocks, usage, finish_reason, .. } = reply;
        turn.replies.last_text = text.clone();
        if let Some(sig) = turn.history.pending_root_cause.clone() {
            if !text.trim().is_empty() {
                self.emit(
                    "root_cause/recorded",
                    serde_json::json!({
                        "signature": sig,
                        "text": text.chars().take(500).collect::<String>(),
                    }),
                );
                turn.history.pending_root_cause = None;
            }
        }

        self.emit("message/assistant", serde_json::json!({"blocks": blocks, "usage": usage, "stop_reason": finish_reason}));
        if let Some(u) = &usage {
            turn.window.meter.observe(request.estimated_prompt_tokens, u.total_input());
            if let Ok(mut stored) = self.token_meter.lock() {
                *stored = turn.window.meter;
            }
            self.emit("usage/reported", serde_json::json!(u));
            self.emit_context_usage(turn, request, u);
        }
        if !blocks.is_empty() {
            turn.messages.push(Message { role: Role::Assistant, content: blocks, usage });
        }
        self.check_storage(turn)?;
        if self.continue_reply(turn, finish_reason, text.trim().is_empty() && calls.is_empty())? {
            return ControlFlow::Continue(None);
        }
        if !text.is_empty() {
            let replies = &mut turn.replies;
            if text == replies.last_assistant_text {
                replies.repeated_output += 1;
            } else {
                replies.repeated_output = 1;
                replies.last_assistant_text = text.clone();
            }
            if replies.repeated_output >= 3 {
                self.emit(
                    "loop/detected",
                    serde_json::json!({
                        "reason": "repeated_output",
                        "repeat": replies.repeated_output,
                        "action": "warn",
                    }),
                );
            }
        }
        ControlFlow::Continue(Some((text, calls)))
    }

    /// Context-usage breakdown for the UI. `reported_*` come from the
    /// provider's usage block (exact billing tokens); `estimated.*` are
    /// raw estimator values per prompt part (`messages` = conversation
    /// messages as sent, excluding the leading system message).
    fn emit_context_usage(&self, turn: &Turn<'_>, request: &Request, usage: &Usage) {
        let (window, system) = (&turn.window, &turn.window.system);
        let messages_estimate = if turn.messages.len() > 1 { estimate_messages_tokens(&turn.messages[1..]) } else { 0 };
        self.emit(
            "context/usage",
            serde_json::json!({
                "context_window": window.context_window,
                "reported_input_tokens": usage.total_input(),
                "reported_output_tokens": usage.output_tokens,
                "cache_read_tokens": usage.cache_read_tokens,
                "cache_creation_tokens": usage.cache_creation_tokens,
                "estimated": {
                    "system": system.system,
                    "rules": system.rules,
                    "memory": system.memory,
                    "skills": system.skills,
                    "volatile": system.volatile,
                    "tools_builtin": request.tools_builtin_tokens,
                    "tools_mcp": request.tools_mcp_tokens,
                    "messages": messages_estimate,
                    "total": request.estimated_prompt_tokens,
                },
                "reserve_tokens": window.reserve_tokens,
                "safety_tokens": window.safety_tokens,
                "compaction_threshold": window.compaction_threshold,
            }),
        );
    }

    /// A provider stop reason is authoritative. In particular,
    /// `length` must never fall through as a completed answer (and its
    /// partial tool calls have already been discarded by the provider).
    /// `true`: the model has been asked to go on.
    fn continue_reply(&self, turn: &mut Turn<'_>, finish_reason: Option<FinishReason>, empty: bool) -> Flow<bool> {
        match finish_reason {
            Some(FinishReason::Error) => {
                let msg = "provider terminated the model stream with an error".to_string();
                self.emit("error", serde_json::json!({"scope": "model_stream", "code": "provider_error", "message": msg}));
                turn.guard.end(TurnTerminal::Error, serde_json::json!({"message": msg}));
                return ControlFlow::Break(RunOutcome::Error { message: msg });
            }
            Some(FinishReason::ContentFilter) => {
                let msg = "model response was blocked by the provider content filter".to_string();
                self.emit("error", serde_json::json!({"scope": "model_stream", "code": "content_filter", "message": msg}));
                turn.guard.end(TurnTerminal::Blocked, serde_json::json!({"reason": "content_filter"}));
                return ControlFlow::Break(RunOutcome::Error { message: msg });
            }
            Some(FinishReason::Length) => {
                if turn.replies.length_continuations < 2 {
                    turn.replies.length_continuations += 1;
                    self.emit(
                        "model/continuation",
                        serde_json::json!({
                            "attempt": turn.replies.length_continuations,
                            "reason": "finish_reason_length",
                        }),
                    );
                    self.inject_user_message(
                        &mut turn.messages,
                        "[harness continuation] Your previous response hit the output-token limit and any partial tool call was discarded. Continue from the last complete point. Do not repeat completed work; if the task is finished, provide the final answer without another truncated tool call.",
                    );
                    return ControlFlow::Continue(true);
                }
                let msg = "model response exceeded the output limit three times; refusing to accept a truncated result".to_string();
                self.emit("error", serde_json::json!({"scope": "model_stream", "code": "length_limit", "message": msg}));
                turn.guard.end(TurnTerminal::Error, serde_json::json!({"message": msg}));
                return ControlFlow::Break(RunOutcome::Error { message: msg });
            }
            _ => {}
        }
        if empty {
            if turn.replies.retried_empty {
                let msg = "model returned two empty replies without text or tool calls".to_string();
                self.emit("error", serde_json::json!({"scope": "model_stream", "code": "empty_reply", "message": msg}));
                turn.guard.end(TurnTerminal::Error, serde_json::json!({"message": msg}));
                return ControlFlow::Break(RunOutcome::Error { message: msg });
            }
            turn.replies.retried_empty = true;
            self.emit("model/continuation", serde_json::json!({"attempt": 1, "reason": "empty_reply"}));
            self.inject_user_message(
                &mut turn.messages,
                "[harness continuation] Your response was empty. Continue with a tool call or provide the final answer.",
            );
            return ControlFlow::Continue(true);
        }
        turn.replies.retried_empty = false;
        turn.replies.length_continuations = 0;
        ControlFlow::Continue(false)
    }
}
