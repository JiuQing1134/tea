//! Deterministic auto-verification (round 10): after file changes the harness
//! itself runs the project's verify suite before accepting a final answer,
//! instead of only asking the model to call `verify`. A failure is fed back to
//! the model as an `[auto-verify]` message (at most twice per turn); a pass
//! satisfies the gate without an extra model call.

use super::turn::{Flow, Turn};
use super::*;

/// Maximum harness-initiated `verify` runs when the model tries to finish
/// after changing files without passing verification.
const AUTO_VERIFY_MAX_ATTEMPTS: u32 = 2;

impl Runner {
    /// `true`: the checks failed, and the model has been asked to go on.
    pub(super) async fn auto_verify(&self, turn: &mut Turn<'_>) -> Flow<bool> {
        let wanted = turn.cfg.verify_gate && turn.changes.edited && turn.changes.verification.needs_project_check();
        if !wanted || turn.checks.auto_verify_attempts >= AUTO_VERIFY_MAX_ATTEMPTS {
            return ControlFlow::Continue(false);
        }
        let Some(tool) = self.registry.get("verify") else { return ControlFlow::Continue(false) };
        self.check_storage(turn)?;
        let attempt_no = turn.checks.auto_verify_attempts + 1;
        let call = ToolCall { id: format!("auto_verify_{attempt_no}"), name: "verify".to_string(), arguments: serde_json::json!({}) };
        // Security: auto-verify is a harness-initiated `verify`
        // call, so it must pass the exact same gate as a model-
        // issued tool call in the main dispatch loop: policy +
        // approval (`guard_call`) then `pre_tool` hooks
        // (`run_pre_tool_hooks`), evaluated with the turn's taint
        // flag. Otherwise `verify` (which runs shell commands)
        // would execute in WorkspaceWrite without the one-time
        // approval a manual `verify` call needs, and pre_tool
        // hooks could not block it.
        let gate: Result<(), Box<ToolResult>> = match self.guard_call(&call, turn.taint.is_tainted(), &turn.cancel).await {
            Ok(()) => self.run_pre_tool_hooks(&call).await,
            Err(r) => Err(r),
        };
        self.check_storage(turn)?;
        let gate_blocked = gate.is_err();
        let mut r = match gate {
            // Denied or blocked: never execute. The denied result
            // flows through the auto-verify failure feedback path
            // below (counts toward the per-turn retry cap).
            Err(denied) => *denied,
            Ok(()) => {
                let verify_ctx = ToolCtx {
                    cancel: turn.cancel.clone(),
                    events: Some({
                        let log = self.events.clone();
                        Arc::new(move |kind: &str, data: serde_json::Value| {
                            if let Ok(mut l) = log.lock() {
                                l.emit(kind, data);
                            }
                        })
                    }),
                    workspace_contained: self.workspace_contained(),
                    step_timeout_ms: turn.cfg.step_timeout_ms,
                    team_member: self.team_member_id(),
                    team_home: turn.cfg.team_home.clone(),
                    trace_dir: turn.trace_dir.clone(),
                    session_id: turn.session_id.clone(),
                    ..self.ctx.clone()
                };
                // Same per-step timeout as normal dispatch so a
                // hung verify cannot stall the turn; on timeout
                // the model receives the Timeout preview through
                // the existing auto-verify failure feedback path
                // below.
                turn.watch.before(&verify_ctx).await;
                let result = crate::dispatch::execute_with_step_timeout(tool.as_ref(), &call, &verify_ctx).await;
                turn.watch.after(&call, &verify_ctx).await;
                result
            }
        };
        // Checks may format or generate sources. Their verdict is about the result.
        if let Some(found) = turn.watch.take(&call.id) {
            turn.changes.program(&found);
            self.emit_program_changes(Some(&call.id), "verify", &found);
        }
        // Same redaction as the normal tool-result path.
        redact_result(&mut r);
        // Environment triage: append a deterministic `[env hint]`
        // when the auto-verify output shows a known environment
        // breakage, so the failure feedback below carries it too.
        // A call blocked before execution produced no tool output.
        if !gate_blocked {
            if let Some(hint) = crate::env_triage::triage_tool_failure("verify", &r.preview) {
                r.preview.push('\n');
                r.preview.push_str(&hint);
            }
        }
        let summary_text: String = r.preview.chars().take(300).collect();
        if r.status != ToolStatus::Ok && is_no_verify_plan(&r.preview) {
            // No supported project to verify: terminal
            // `not_applicable` state, not a failure. Do not
            // mark the turn failed, do not fire the verify
            // gate, and do not retry auto-verify this turn.
            turn.changes.verification.checked_project(VerificationStatus::Skipped);
            self.emit(
                "verify/auto",
                serde_json::json!({
                    "attempt": attempt_no,
                    "skipped": true,
                    "not_applicable": true,
                    "reason": "no_verify_plan",
                }),
            );
            return ControlFlow::Continue(false);
        }
        let status = VerificationStatus::from_tool_result(&r, false);
        turn.changes.verification.checked_project(status);
        let verdict = if status.passed() { "PASS" } else { "FAIL" };
        turn.checks.verify_summaries.push(format!("AUTO-VERIFY {verdict} exit_code={:?}: {summary_text}", r.exit_code));
        self.emit(
            "verify/result",
            serde_json::json!({
                "call_id": call.id,
                "passed": status.passed(),
                "status": status.as_str(),
                "exit_code": r.exit_code,
                "summary": r.preview.chars().take(600).collect::<String>(),
                "auto": true,
            }),
        );
        self.emit(
            "verify/auto",
            serde_json::json!({
                "attempt": attempt_no,
                "passed": status.passed(),
                "exit_code": r.exit_code,
                "summary": summary_text,
            }),
        );
        if status.passed() {
            return ControlFlow::Continue(false);
        }
        // A suite that is too slow would only time out again.
        let timed_out = r.status == ToolStatus::Timeout;
        let declined = gate_blocked || r.status == ToolStatus::Denied;
        turn.checks.auto_verify_attempts = if timed_out || declined { AUTO_VERIFY_MAX_ATTEMPTS } else { attempt_no };
        if declined {
            // Do not prompt the model to repeat a check the user just declined.
            turn.checks.verify_intercepts = 1;
        }
        let detail: String = r.preview.chars().take(2000).collect();
        let note = if gate_blocked {
            // The verify call was denied by policy/approval
            // or blocked by a pre_tool hook, so it never
            // ran: tell the model why instead of reporting a
            // fabricated exit code.
            format!(
                "[auto-verify] The harness tried to run `verify` after your changes but the call was blocked before execution:\n{detail}\nVerification did not run; do not claim the changes are verified. Explain what was blocked and what the user needs to approve or unblock, then finish."
            )
        } else if timed_out {
            format!(
                "[auto-verify] The harness ran `verify` after your changes, but it did not finish in time:\n{detail}\nThe harness will not start it again. Check the parts you changed with narrower commands, and say in your final answer that the full checks did not complete."
            )
        } else {
            format!(
                "[auto-verify] The harness ran `verify` after your changes and it FAILED (exit code {:?}):\n{detail}\nFix the failure(s), then finish again.",
                r.exit_code
            )
        };
        self.inject_user_message(&mut turn.messages, note);
        ControlFlow::Continue(true)
    }
}
