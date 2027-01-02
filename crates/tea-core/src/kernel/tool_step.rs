//! The tool calls of one reply: which of them may run, running them, and what
//! their results mean for the turn.

use super::turn::{Flow, Turn};
use super::*;

/// Files changed by programs that get a language-server pass, per step.
const MAX_DIAGNOSED_PROGRAM_CHANGES: usize = 20;

/// What a turn remembers about its calls.
#[derive(Default)]
pub(super) struct CallHistory {
    pub(super) repeats: RepeatGuard,
    ledger: AttemptLedger,
    escalation_levels: HashMap<String, u32>,
    pub(super) pending_root_cause: Option<String>,
}

/// The calls of one reply.
#[derive(Default)]
struct CallStep {
    /// Tool and arguments by call id, as they ran.
    names: HashMap<String, (String, serde_json::Value)>,
    /// How often the same call has been made.
    call_repeat: HashMap<String, u32>,
    /// Rejection preview for calls that are protocol-invalid (bad JSON
    /// arguments, or a duplicated id) and must never execute.
    protocol_invalid: HashMap<String, String>,
    /// Calls that do not run, with the reason.
    denied: HashMap<String, ToolResult>,
    layout: LayoutStep,
    cycle: Option<usize>,
    /// Edited files that the language server should look at.
    mutated_paths: Vec<String>,
    taint: Option<serde_json::Value>,
}

impl CallStep {
    fn tool(&self, call_id: &str) -> &str {
        self.names.get(call_id).map(|(name, _)| name.as_str()).unwrap_or("tool")
    }

    fn repeat(&self, call_id: &str) -> u32 {
        self.call_repeat.get(call_id).copied().unwrap_or(1)
    }
}

fn in_scope(cfg: &RunConfig, path: &str) -> bool {
    cfg.scope_allow.as_ref().is_none_or(|allow| allow.iter().any(|glob| tea_tools::glob::glob_match(glob, path)))
}

/// Secret redaction (Phase 5): tool output is shown to the model and
/// written to the event log; credential-looking strings are scrubbed
/// once here so both consumers never see the raw value.
pub(super) fn redact_result(r: &mut ToolResult) {
    if let std::borrow::Cow::Owned(redacted) = tea_protocol::redact_secrets_cow(&r.preview) {
        r.preview = redacted;
    }
    if let Some(s) = &mut r.stderr_head {
        if let std::borrow::Cow::Owned(redacted) = tea_protocol::redact_secrets_cow(s) {
            *s = redacted;
        }
    }
}

impl Runner {
    pub(super) async fn run_calls(&self, turn: &mut Turn<'_>, calls: Vec<ToolCall>) -> Flow {
        if !turn.budget.check_tools(&turn.cfg.budget, calls.len() as u32) {
            // The assistant message carrying these tool_calls is already in
            // the log; record a result for every skipped call so the log
            // and any resumed history never contain dangling tool_calls.
            for c in &calls {
                let r = ToolResult::error(&c.id, "not executed: max tool calls budget reached");
                self.emit("tool/result", serde_json::to_value(r).unwrap_or_else(|_| serde_json::json!({})));
            }
            self.emit("error", serde_json::json!({"scope": "budget", "code": "max_tool_calls", "message": "max tool calls reached"}));
            let text = std::mem::take(&mut turn.replies.last_text);
            turn.guard.end(TurnTerminal::MaxSteps, serde_json::json!({"text": text}));
            return ControlFlow::Break(RunOutcome::MaxSteps { text });
        }
        let mut step = self.log_calls(turn, &calls);
        self.check_storage(turn)?;
        step.cycle = turn.history.repeats.cycle();
        if let Some(p) = step.cycle {
            self.emit(
                "loop/detected",
                serde_json::json!({
                    "reason": "cycle",
                    "period": p,
                    "action": "steer",
                }),
            );
        }

        // Round 16: attach a fresh view of the conversation window and an
        // edit queue for the `context` tool (model-managed context).
        let context_ops: Arc<Mutex<Vec<ContextOp>>> = Arc::new(Mutex::new(Vec::new()));
        let ctx = self.step_ctx(turn, context_ops.clone());
        // Mark the event-log position before any tool in this step runs so
        // `cua/screenshot` side-channel events emitted during execution can be
        // attributed to this step's tool results (the `ToolResult` struct itself
        // stays unchanged; see `screenshots_since`).
        let screenshot_mark = self.events.lock().map(|l| l.events().last().map(|e| e.seq).unwrap_or(0)).unwrap_or(0);
        let ran = self.run_allowed_calls(turn, &calls, &mut step, &ctx).await?;
        let results = self.complete_results(turn, &calls, &mut step, ran);
        let screenshots = self.screenshots_since(screenshot_mark);

        let mut tool_blocks: Vec<Block> = Vec::new();
        turn.changes.idle_steps += 1;
        for (call, r) in calls.iter().zip(&results) {
            let first = calls.first().is_some_and(|c| c.id == r.call_id);
            let text = self.record_result(turn, &mut step, call, r, first).await?;
            let mut content_blocks = vec![Block::text(text)];
            // Unreadable/missing screenshots are skipped silently: the
            // text preview already tells the model what happened.
            content_blocks.extend(screenshots.get(&r.call_id).into_iter().flatten().filter_map(|path| Block::image_from_file(path).ok()));
            tool_blocks.push(Block::ToolResult { call_id: r.call_id.clone(), content: content_blocks, is_error: r.status.is_error() });
        }
        if let Some(data) = step.taint.filter(|_| !turn.taint.is_tainted()) {
            turn.taint = self.raise_taint_event(data);
        }
        turn.messages.push(Message::user_blocks(tool_blocks));

        // Model-managed context (round 16, FreeHand borrow): see `apply_context_ops`.
        self.apply_context_ops(&mut turn.messages, turn.window.context_window, &context_ops);
        if !step.mutated_paths.is_empty() {
            self.diagnose_changed_files(turn).await;
        }
        ControlFlow::Continue(())
    }

    /// Log the calls, and find those that break the protocol.
    fn log_calls(&self, turn: &mut Turn<'_>, calls: &[ToolCall]) -> CallStep {
        let mut step = CallStep::default();
        let mut id_counts: HashMap<&str, usize> = HashMap::new();
        for c in calls {
            *id_counts.entry(c.id.as_str()).or_insert(0) += 1;
        }
        for c in calls {
            step.names.insert(c.id.clone(), (c.name.clone(), c.arguments.clone()));
            if let Some(error) = c.arguments.get(tea_llm::sse::INVALID_TOOL_ARGUMENTS_KEY).and_then(|v| v.as_str()) {
                step.protocol_invalid.insert(
                    c.id.clone(),
                    format!("[protocol] tool call rejected without execution: invalid or truncated JSON arguments ({error}). Reissue the complete call."),
                );
            }
            step.call_repeat.insert(c.id.clone(), turn.history.repeats.count(c));
            self.emit("tool/call", serde_json::json!({"call_id": c.id, "name": c.name, "args": c.arguments}));
        }
        // Tool-call ids must be unique within one assistant message: every
        // per-step map, the result correlation, and `tool/result` history
        // are keyed by id. A relay that reuses or blanks an id would
        // otherwise execute two calls under one key and drop one outcome,
        // attributing the survivor to the wrong call. Fail all calls
        // sharing an id closed without executing any of them.
        for (id, _) in id_counts.into_iter().filter(|(_, n)| *n > 1) {
            step.protocol_invalid.insert(
                id.to_string(),
                format!("[protocol] tool call rejected without execution: duplicate tool call id `{id}` in one assistant message. Give every tool call a distinct id."),
            );
        }
        step
    }

    fn step_ctx(&self, turn: &Turn<'_>, context_ops: Arc<Mutex<Vec<ContextOp>>>) -> ToolCtx {
        ToolCtx {
            cancel: turn.cancel.clone(),
            events: Some({
                let log = self.events.clone();
                let bus = self.bus_session.clone();
                let todos = self.ctx.todos.clone();
                Arc::new(move |kind: &str, data: serde_json::Value| {
                    let bus_needed = bus_observes_kind(kind) && bus.lock().map(|g| g.is_some()).unwrap_or(false);
                    let retained = if bus_needed { Some(data.clone()) } else { None };
                    if let Ok(mut l) = log.lock() {
                        l.emit(kind, data);
                    }
                    if let Some(retained) = &retained {
                        bus_observe(&bus, &todos, kind, retained);
                    }
                })
            }),
            context_state: Some(Arc::new(Mutex::new(context_view_for(&turn.messages, turn.window.context_window)))),
            context_ops: Some(context_ops),
            workspace_contained: self.workspace_contained(),
            step_timeout_ms: turn.cfg.step_timeout_ms,
            team_member: self.team_member_id(),
            team_home: turn.cfg.team_home.clone(),
            trace_dir: turn.trace_dir.clone(),
            session_id: turn.session_id.clone(),
            ..self.ctx.clone()
        }
    }

    /// Policy gate (fail-closed): Deny and Ask both become a `Denied`
    /// tool result until an interactive approval UI exists.
    ///
    /// Same-step taint ordering (round 10): if a batch mixes taint-
    /// capable tools (file content / external content) with side-effect
    /// tools and nothing is tainted yet, execute calls sequentially in
    /// call order and re-evaluate later calls after each result is
    /// scanned for taint — a sibling `write` cannot run on a policy
    /// decision made before the injected `read` result was inspected.
    async fn run_allowed_calls(&self, turn: &mut Turn<'_>, calls: &[ToolCall], step: &mut CallStep, ctx: &ToolCtx) -> Flow<Vec<ToolResult>> {
        let cfg = turn.cfg;
        step.denied = step.protocol_invalid.iter().map(|(id, preview)| (id.clone(), ToolResult::error(id, preview.clone()))).collect();
        let mixed_taint_batch =
            !turn.taint.is_tainted() && calls.len() > 1 && calls.iter().any(|c| can_taint(&c.name)) && calls.iter().any(|c| is_taint_side_effect_tool(&c.name));
        let layout_mode = self.layout_mode(cfg);
        let mut allowed: Vec<ToolCall> = Vec::new();
        let mut results: Vec<ToolResult> = Vec::new();
        for c in calls {
            if step.denied.contains_key(&c.id) {
                continue;
            }
            if let Some(refused) = self.refuse_by_rule(cfg, c, step.repeat(&c.id)) {
                step.denied.insert(c.id.clone(), refused);
                continue;
            }
            if let Err(r) = self.guard_call(c, turn.taint.is_tainted(), &turn.cancel).await {
                step.denied.insert(c.id.clone(), *r);
                continue;
            }
            // pre_tool hooks: exit code 2 (or JSON `{"decision":"block"}`)
            // blocks the call; other failures are non-blocking.
            self.check_storage(turn)?;
            if let Err(r) = self.run_pre_tool_hooks(c).await {
                step.denied.insert(c.id.clone(), *r);
                continue;
            }
            self.check_storage(turn)?;
            let dispatched = match self.layout_gate(c, layout_mode, &mut step.layout) {
                Ok(Some(better)) => {
                    step.names.insert(better.id.clone(), (better.name.clone(), better.arguments.clone()));
                    better
                }
                Ok(None) => c.clone(),
                Err(r) => {
                    step.denied.insert(c.id.clone(), *r);
                    continue;
                }
            };
            if !mixed_taint_batch {
                allowed.push(dispatched);
                continue;
            }
            // Sequential mixed-batch path: run this call now and scan
            // its result for taint before evaluating the next call.
            // Flushes layout/guard events emitted after the previous
            // barrier before this tool's side effect.
            self.check_storage(turn)?;
            self.before_commands(std::slice::from_ref(&dispatched), layout_mode, &mut step.layout);
            let one = self.dispatch_allowed(vec![dispatched], ctx, cfg, &mut turn.taint, &mut turn.watch).await;
            for r in &one {
                if !turn.taint.is_tainted() {
                    if let Some(data) = screen_result(&c.name, &c.arguments, r).1 {
                        turn.taint = self.raise_taint_event(data);
                    }
                }
            }
            results.extend(one);
            self.check_storage(turn)?;
        }
        self.check_storage(turn)?;
        if !allowed.is_empty() {
            self.before_commands(&allowed, layout_mode, &mut step.layout);
            results = self.dispatch_allowed(allowed, ctx, cfg, &mut turn.taint, &mut turn.watch).await;
        }
        ControlFlow::Continue(results)
    }

    /// The reasons to refuse a call that need no user: PTC mode, an argument of
    /// nothing but whitespace, and the same call over and over.
    fn refuse_by_rule(&self, cfg: &RunConfig, c: &ToolCall, count: u32) -> Option<ToolResult> {
        if cfg.ptc && c.name != tea_ptc::RUN_CODE_NAME {
            // PTC mode: only `run_code` is directly callable. Anything
            // else the model emits is rejected without execution; the
            // tool is still reachable as `await tools.<name>(args)`.
            return Some(ToolResult::error(
                &c.id,
                format!("[ptc] `{}` is not directly callable in PTC mode; call it inside run_code as `await tools.{}(args)`", c.name, c.name),
            ));
        }
        if let Some(field) = degenerate_argument(&c.arguments) {
            self.emit(
                "loop/detected",
                serde_json::json!({
                    "reason": "degenerate_args",
                    "call_id": c.id,
                    "tool": c.name,
                    "field": field,
                    "action": "block",
                }),
            );
            return Some(ToolResult::error(&c.id, format!("[loop guard] degenerate whitespace-only argument in `{}` (field {field}) rejected", c.name)));
        }
        if count >= REMIND_AT {
            let action = if count >= BLOCK_AT { "block" } else { "remind" };
            self.emit(
                "loop/detected",
                serde_json::json!({
                    "call_id": c.id,
                    "tool": c.name,
                    "repeat": count,
                    "action": action,
                }),
            );
        }
        (count >= BLOCK_AT).then(|| {
            ToolResult::error(
                &c.id,
                format!(
                    "[loop guard] identical call ({}(same arguments)) repeated {count} times; blocked. Change the arguments/tool or finish with what you have.",
                    c.name
                ),
            )
        })
    }

    /// One result for each call, as the log and the model get it.
    fn complete_results(&self, turn: &Turn<'_>, calls: &[ToolCall], step: &mut CallStep, ran: Vec<ToolResult>) -> Vec<ToolResult> {
        let mut by_id: HashMap<String, ToolResult> = ran.into_iter().map(|r| (r.call_id.clone(), r)).collect();
        let mut results: Vec<ToolResult> = Vec::with_capacity(calls.len());
        for c in calls {
            if let Some(r) = step.denied.remove(&c.id) {
                results.push(r);
            } else if let Some(r) = by_id.remove(&c.id) {
                results.push(r);
            } else if let Some(preview) = step.protocol_invalid.get(&c.id) {
                // A second call sharing a rejected id (duplicate-id
                // protocol error) still gets the same explicit rejection
                // instead of losing its result slot.
                results.push(ToolResult::error(&c.id, preview.clone()));
            } else {
                results.push(ToolResult::error(&c.id, "no result produced for tool call"));
            }
        }
        results.iter_mut().for_each(redact_result);
        let names = &step.names;
        let reported = results.iter().filter_map(|r| names.get(&r.call_id).map(|(name, args)| reported_paths(name, args, r, &self.ctx.cwd)));
        self.check_command_files(&turn.watch, &reported.flatten().collect::<Vec<_>>(), &mut step.layout);
        self.finish_layout(&step.layout, |call_id| names.get(call_id).map(|(name, _)| name.clone()).unwrap_or_default(), &mut results);
        // Environment triage: when a tool result shows a known environment
        // breakage (incomplete Rust toolchain, missing linker, unknown
        // command), append a deterministic `[env hint]` to the preview before
        // `tool/result` is emitted and before the result text is put into the
        // `Block::ToolResult` the model sees. Triage is idempotent: a preview
        // that already contains `[env hint]` is left untouched.
        for r in results.iter_mut() {
            if let Some(hint) = crate::env_triage::triage_tool_failure(step.tool(&r.call_id), &r.preview) {
                r.preview.push('\n');
                r.preview.push_str(&hint);
            }
        }
        results
    }

    /// Computer Use screenshots are carried out-of-band as `cua/screenshot`
    /// events (emitted by the tool through `ctx.events` while executing this
    /// step's calls). Gather the ones recorded after the mark, by call id.
    fn screenshots_since(&self, mark: u64) -> HashMap<String, Vec<PathBuf>> {
        let mut screenshots_by_call: HashMap<String, Vec<PathBuf>> = HashMap::new();
        if let Ok(log) = self.events.lock() {
            for e in log.events().iter().filter(|e| e.seq > mark && e.kind == "cua/screenshot") {
                let (Some(call_id), Some(path)) = (e.data.get("call_id").and_then(|v| v.as_str()), e.data.get("path").and_then(|v| v.as_str())) else {
                    continue;
                };
                screenshots_by_call.entry(call_id.to_string()).or_default().push(PathBuf::from(path));
            }
        }
        screenshots_by_call
    }

    /// Log a result and draw the conclusions from it. Returns what the model
    /// gets to read.
    async fn record_result(&self, turn: &mut Turn<'_>, step: &mut CallStep, call: &ToolCall, r: &ToolResult, first: bool) -> Flow<String> {
        self.emit("tool/result", serde_json::to_value(r).unwrap_or_else(|_| serde_json::json!({})));
        self.check_storage(turn)?;
        let tool_name = step.tool(&r.call_id).to_string();
        // post_tool hooks: observational, run after the result is logged.
        if let Some(hooks) = &self.hooks {
            let (_, args) = step.names.get(&r.call_id).cloned().unwrap_or_else(|| (tool_name.clone(), serde_json::json!({})));
            let event = HookEvent::PostTool {
                call_id: r.call_id.clone(),
                tool: tool_name.clone(),
                args,
                status: format!("{:?}", r.status).to_lowercase(),
                preview: r.preview.chars().take(1500).collect(),
            };
            for o in hooks.run(&event).await {
                self.emit_hook_outcome(&o, serde_json::json!({"call_id": r.call_id, "tool": tool_name, "phase": "post_tool"}));
            }
        }
        let escalated_now = self.record_attempt(turn, step, r);
        let mut out_of_scope: Vec<String> = Vec::new();
        match tool_name.as_str() {
            "verify" => {
                // What the checks changed comes first: they vouch for the files as they left them.
                let changed = self.record_program_changes(turn, step, r, &tool_name, &mut out_of_scope);
                self.record_verification(turn, call, r, changed);
            }
            "office_check" => self.record_office_check(turn, step, r),
            _ => {}
        }
        self.record_edits(turn, step, r, &tool_name, &mut out_of_scope);
        self.record_program_changes(turn, step, r, &tool_name, &mut out_of_scope);
        let count = step.repeat(&r.call_id);
        if count < BLOCK_AT {
            turn.history.repeats.ran(call, r);
        }
        let no_args = serde_json::Value::Null;
        let args = step.names.get(&r.call_id).map(|(_, args)| args).unwrap_or(&no_args);
        let (mut content_text, raised) = screen_result(&tool_name, args, r);
        step.taint = step.taint.take().or(raised);
        if (REMIND_AT..BLOCK_AT).contains(&count) && r.status == ToolStatus::Ok {
            content_text.push_str(&format!("\n[loop guard] this identical call has been made {count} times; stop repeating it and change approach or finish."));
        }
        if escalated_now {
            content_text.push_str(
                "\n[escalation] this failure signature has repeated at least twice; stop retrying the same call — state the root cause in your next message and change parameters/tool or replan.",
            );
        }
        if !out_of_scope.is_empty() {
            content_text.push_str(&format!(
                "\n[scope audit] changed `{}` outside the declared write scope; explain why in the final answer or revert it.",
                out_of_scope.join("`, `")
            ));
        }
        if let Some(period) = step.cycle.filter(|_| first) {
            content_text.push_str(&format!("\n[loop guard] detected an alternating call cycle (period {period}); change strategy or finish."));
        }
        ControlFlow::Continue(content_text)
    }

    /// Count failures of the same kind. `true`: there have been so many that
    /// the model has to change its approach.
    fn record_attempt(&self, turn: &mut Turn<'_>, step: &CallStep, r: &ToolResult) -> bool {
        let Some((name, args)) = step.names.get(&r.call_id) else { return false };
        let history = &mut turn.history;
        let sig = AttemptLedger::signature(name, args, &format!("{:?}", r.status));
        if !r.status.is_error() {
            history.ledger.clear(&sig);
            return false;
        }
        let count = history.ledger.record_failure(&sig);
        let level = count / 2;
        let prev = history.escalation_levels.get(&sig).copied().unwrap_or(0);
        let escalate = history.ledger.should_escalate(&sig);
        let escalated_now = level > prev && level > 0;
        if escalated_now {
            history.escalation_levels.insert(sig.clone(), level);
            if level == 1 && history.pending_root_cause.is_none() {
                history.pending_root_cause = Some(sig.clone());
            }
            self.emit(
                "attempt/escalated",
                serde_json::json!({
                    "signature": sig,
                    "level": level,
                    "count": count,
                    "action": if level == 1 { "change_approach" } else { "replan_or_degrade" },
                }),
            );
        }
        self.emit("attempt/recorded", serde_json::json!({"signature": sig, "count": count, "escalated": escalate}));
        escalated_now
    }

    /// `changed`: the commands have changed files.
    fn record_verification(&self, turn: &mut Turn<'_>, call: &ToolCall, r: &ToolResult, changed: bool) {
        let summary_text: String = r.preview.chars().take(300).collect();
        let not_applicable = r.status != ToolStatus::Ok && is_no_verify_plan(&r.preview);
        turn.checks.verify_summaries.push(format!(
            "{} exit_code={:?}: {}",
            if r.status == ToolStatus::Ok {
                "PASS"
            } else if not_applicable {
                "NOT_APPLICABLE"
            } else {
                "FAIL"
            },
            r.exit_code,
            summary_text
        ));
        let status = VerificationStatus::from_tool_result(r, not_applicable);
        // Another command of the model's choice may have changed what the checks had tested.
        let own_list = call.arguments["commands"].as_array().is_some_and(|commands| !commands.is_empty());
        let project = !(changed && own_list) && tea_tools::verify::runs_project_checks(&call.arguments, &self.ctx);
        let mut result_data = serde_json::json!({
            "call_id": r.call_id,
            "passed": status.passed(),
            "status": status.as_str(),
            "exit_code": r.exit_code,
            "summary": r.preview.chars().take(600).collect::<String>(),
            "project": project,
        });
        if not_applicable {
            result_data["not_applicable"] = serde_json::json!(true);
            result_data["reason"] = serde_json::json!("no_verify_plan");
        }
        self.emit("verify/result", result_data);
        if project {
            turn.changes.verification.checked_project(status);
        } else {
            turn.changes.verification.checked_by_choice(status);
        }
    }

    fn record_office_check(&self, turn: &mut Turn<'_>, step: &CallStep, r: &ToolResult) {
        let head: String = r.preview.chars().take(200).collect();
        let status = VerificationStatus::from_tool_result(r, false);
        let passed = status.passed();
        if let Some(path) = step.names.get(&r.call_id).and_then(|(_, args)| args["path"].as_str()) {
            turn.changes.verification.checked_document(&self.ctx.resolve(path), status);
        }
        turn.checks.verify_summaries.push(format!("OFFICE_CHECK {}: {head}", if passed { "PASS" } else { "FAIL" }));
        self.emit(
            "verify/result",
            serde_json::json!({
                "call_id": r.call_id,
                "kind": "office_check",
                "passed": passed,
                "status": status.as_str(),
                "summary": head,
            }),
        );
    }

    /// The files that the tool itself reports as changed.
    fn record_edits(&self, turn: &mut Turn<'_>, step: &mut CallStep, r: &ToolResult, tool_name: &str, out_of_scope: &mut Vec<String>) {
        let paths = step.names.get(&r.call_id).map(|(name, args)| reported_paths(name, args, r, &self.ctx.cwd)).unwrap_or_default();
        if paths.is_empty() {
            return;
        }
        turn.changes.edit();
        if !edits_files(tool_name) {
            turn.history.repeats.edited();
        }
        for path in &paths {
            if matches!(tool_name, "office_create" | "office_edit") {
                turn.changes.verification.document_changed(self.ctx.resolve(path));
            } else {
                turn.changes.verification.project_changed();
            }
            let violated = !in_scope(turn.cfg, path);
            if violated {
                out_of_scope.push(path.clone());
            }
            // Only files the diagnostics provider handles (source
            // files) enter the language-server pass; office docs etc.
            // are skipped.
            if !path.is_empty() && self.diagnostics.as_ref().is_some_and(|d| d.handles(path)) {
                turn.diagnostics.file_changed(path);
                if !step.mutated_paths.contains(path) {
                    step.mutated_paths.push(path.clone());
                }
            }
            self.emit_file_changed(r, tool_name, path, violated, &mut turn.changes);
            if violated {
                self.emit_scope_violation(turn.cfg, r, tool_name, path);
            }
        }
        // A fresh mutation invalidates the previous diagnostics pass.
        turn.diagnostics.lsp_errors = 0;
    }

    /// The files that a command turned out to have changed. `true` if there are any.
    fn record_program_changes(&self, turn: &mut Turn<'_>, step: &mut CallStep, r: &ToolResult, tool_name: &str, out_of_scope: &mut Vec<String>) -> bool {
        let Some(found) = turn.watch.take(&r.call_id) else { return false };
        turn.history.repeats.edited();
        turn.changes.program(&found);
        self.emit_program_changes(Some(&r.call_id), tool_name, &found);
        for (path, kind) in found.files.iter().filter(|_| !found.from_git) {
            if !in_scope(turn.cfg, path) {
                self.emit_scope_violation(turn.cfg, r, tool_name, path);
                out_of_scope.push(path.clone());
            }
            // A formatter may touch every file; do not open them all.
            let handled = *kind != ChangeKind::Deleted && self.diagnostics.as_ref().is_some_and(|diagnostics| diagnostics.handles(path));
            if handled && step.mutated_paths.len() < MAX_DIAGNOSED_PROGRAM_CHANGES {
                step.mutated_paths.push(path.clone());
                turn.diagnostics.file_changed(path);
                turn.diagnostics.lsp_errors = 0;
            }
        }
        true
    }

    fn emit_scope_violation(&self, cfg: &RunConfig, r: &ToolResult, tool_name: &str, path: &str) {
        self.emit("scope/violation", serde_json::json!({"call_id": r.call_id, "tool": tool_name, "path": path, "allowed": cfg.scope_allow}));
    }
}
